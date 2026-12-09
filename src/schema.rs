// Версия данных nest (<data>/version) и миграции N → N+1 (docs/nest-app-design.md «Данные и миграции»).
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SCHEMA: u32 = 1;

/// Шаг `from → from+1`. `touches` — пути относительно папки данных, их копия ложится в backup перед шагом.
/// Шаг обязан быть повторяемым: при сбое следующего шага version не сдвинется и он выполнится ещё раз.
pub struct Migration {
    pub from: u32,
    pub touches: &'static [&'static str],
    pub run: fn(&Path) -> Result<(), String>,
}

pub static MIGRATIONS: &[Migration] = &[
    // 0 → 1: файла version ещё не было, сами данные не меняются
    Migration { from: 0, touches: &[], run: |_| Ok(()) },
];

#[derive(Debug, PartialEq)]
pub enum Check { Ok, NeedsMigration(u32), TooNew(u32) }

/// Без блокировки и записи (для хука и строки состояния). Испорченный version — как «новее»: не трогать.
pub fn check(data: &Path) -> Check {
    match read(data) {
        Ok(v) => match v.unwrap_or(0) { v if v == SCHEMA => Check::Ok, v if v < SCHEMA => Check::NeedsMigration(v), v => Check::TooNew(v) },
        Err(_) => Check::TooNew(u32::MAX),
    }
}

pub fn ensure(data: &Path) -> Result<(), String> { ensure_with(data, MIGRATIONS, SCHEMA) }

/// Привести данные к версии `target`: первый запуск — просто записать её, старые — мигрировать, новее — отказ.
pub fn ensure_with(data: &Path, migs: &[Migration], target: u32) -> Result<(), String> {
    match read(data)? {
        Some(v) if v == target => return Ok(()),
        Some(v) if v > target => return Err(too_new(v, target)),
        _ => {}
    }
    fs::create_dir_all(data).map_err(|e| format!("{}: {e}", data.display()))?;
    let _lock = Lock::take(data)?;
    // пока ждали блокировку, другой nest мог уже всё сделать
    let start = match read(data)? {
        Some(v) if v == target => return Ok(()),
        Some(v) if v > target => return Err(too_new(v, target)),
        Some(v) => v,
        // первый запуск (в папке ничего, кроме нашей блокировки) — мигрировать нечего
        None if fs::read_dir(data).map_err(|e| e.to_string())?.flatten().all(|e| e.file_name() == "version.lock") => target,
        None => 0,
    };
    for v in start..target {
        let m = migs.iter().find(|m| m.from == v).ok_or_else(|| format!("нет миграции данных {v}→{}", v + 1))?;
        if !m.touches.is_empty() { backup(data, m)?; }
        (m.run)(data).map_err(|e| format!("миграция данных {v}→{}: {e}", v + 1))?;
    }
    // атомарно и только после всех шагов: сбой посередине — повтор с той же версии
    let tmp = data.join("version.tmp");
    fs::write(&tmp, format!("{target}\n")).and_then(|_| fs::rename(&tmp, data.join("version")))
        .map_err(|e| { let _ = fs::remove_file(&tmp); format!("{}/version: {e}", data.display()) })
}

fn read(data: &Path) -> Result<Option<u32>, String> {
    let p = data.join("version");
    match fs::read_to_string(&p) {
        Ok(s) => s.trim().parse().map(Some).map_err(|_| format!("{}: не число — испорчен файл версии данных", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

fn too_new(v: u32, schema: u32) -> String {
    format!("данные nest версии {v}, а эта программа знает только до {schema} — обнови nest (ничего не записано)")
}

/// <data>/version.lock: один мигрирующий nest; занято — ждём до 30 с, старше 10 мин — брошен. Снимается в Drop.
struct Lock(PathBuf);

impl Lock {
    fn take(data: &Path) -> Result<Lock, String> {
        let p = data.join("version.lock");
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            match fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                Ok(_) => return Ok(Lock(p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let old = fs::metadata(&p).and_then(|m| m.modified()).ok()
                        .and_then(|t| t.elapsed().ok()).is_some_and(|a| a > Duration::from_secs(600));
                    if old { let _ = fs::remove_file(&p); continue; }
                    if Instant::now() > until {
                        return Err(format!("{} занят больше 30 с — другой nest обновляет данные; если его нет, удали файл", p.display()));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(format!("{}: {e}", p.display())),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
}

/// Секреты в backup не копируем: accounts, glab, *credential*, *token*; и ничего вне папки данных.
fn secret(p: &Path) -> bool {
    p.components().any(|c| match c {
        Component::Normal(n) => {
            let n = n.to_string_lossy().to_lowercase();
            n == "accounts" || n == "glab" || n.contains("credential") || n.contains("token")
        }
        _ => true, // /, .., . — не путь внутри данных
    })
}

fn backup(data: &Path, m: &Migration) -> Result<(), String> {
    if let Some(t) = m.touches.iter().find(|t| secret(Path::new(t))) {
        return Err(format!("миграция данных {}→{}: «{t}» нельзя копировать в backup (секреты)", m.from, m.from + 1));
    }
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let dst = data.join("backup").join(format!("{}-{secs}", m.from));
    for t in m.touches {
        copy(&data.join(t), &dst.join(t)).map_err(|e| format!("backup {t}: {e}"))?;
    }
    Ok(())
}

/// Копия файла или папки. Ссылки пропускаем (не уводят из данных), секреты внутри папок — тоже.
fn copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    let Ok(md) = fs::symlink_metadata(src) else { return Ok(()) }; // нет пути — нечего копировать
    if md.is_dir() {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)? {
            let n = e?.file_name();
            if !secret(Path::new(&n)) { copy(&src.join(&n), &dst.join(&n))?; }
        }
    } else if md.is_file() {
        if let Some(d) = dst.parent() { fs::create_dir_all(d)?; }
        fs::copy(src, dst)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nest-schema-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }
    fn version(d: &Path) -> String { fs::read_to_string(d.join("version")).unwrap_or_default() }
    /// Всё содержимое папки: путь → байты (у папок — пусто).
    fn snap(d: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut m = BTreeMap::new();
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() { m.insert(p.clone(), vec![]); m.extend(snap(&p)); } else { m.insert(p.clone(), fs::read(&p).unwrap()); }
        }
        m
    }

    #[test]
    fn fresh_dir_gets_current() {
        let d = tmp("fresh");
        ensure(&d).unwrap();
        assert_eq!(version(&d), format!("{SCHEMA}\n"));
        assert!(!d.join("backup").exists() && !d.join("version.lock").exists());
        // пустая существующая папка — так же
        let e = tmp("fresh-empty");
        fs::create_dir_all(&e).unwrap();
        static N: AtomicUsize = AtomicUsize::new(0);
        let migs = [Migration { from: 0, touches: &[], run: |_| { N.fetch_add(1, Ordering::SeqCst); Ok(()) } }];
        ensure_with(&e, &migs, 1).unwrap();
        assert_eq!((version(&e), N.load(Ordering::SeqCst)), ("1\n".into(), 0), "первый запуск — без миграций");
        let _ = (fs::remove_dir_all(&d), fs::remove_dir_all(&e));
    }

    #[test]
    fn old_dir_migrates_once() {
        let d = tmp("old");
        fs::create_dir_all(d.join("workspaces")).unwrap();
        fs::write(d.join("workspaces/x.json"), "{}").unwrap();
        static N: AtomicUsize = AtomicUsize::new(0);
        let migs = [Migration { from: 0, touches: &[], run: |_| { N.fetch_add(1, Ordering::SeqCst); Ok(()) } }];
        assert_eq!(check(&d), Check::NeedsMigration(0));
        ensure_with(&d, &migs, 1).unwrap();
        assert_eq!((version(&d), N.load(Ordering::SeqCst)), ("1\n".into(), 1));
        let before = snap(&d);
        ensure_with(&d, &migs, 1).unwrap();
        assert_eq!(N.load(Ordering::SeqCst), 1, "повтор — без миграции");
        assert_eq!(snap(&d), before, "повтор ничего не меняет");
        // и настоящая цепочка
        let r = tmp("old-real");
        fs::create_dir_all(r.join("inbox")).unwrap();
        ensure(&r).unwrap();
        assert_eq!((version(&r), check(&r)), (format!("{SCHEMA}\n"), Check::Ok));
        let _ = (fs::remove_dir_all(&d), fs::remove_dir_all(&r));
    }

    #[test]
    fn too_new_refuses() {
        let d = tmp("new");
        fs::create_dir_all(d.join("workspaces")).unwrap();
        fs::write(d.join("workspaces/x.json"), "{}").unwrap();
        fs::write(d.join("version"), format!("{}\n", SCHEMA + 1)).unwrap();
        let before = snap(&d);
        assert_eq!(check(&d), Check::TooNew(SCHEMA + 1));
        let e = ensure(&d).unwrap_err();
        assert!(e.contains("обнови nest") && e.contains(&(SCHEMA + 1).to_string()) && e.contains(&SCHEMA.to_string()), "{e}");
        assert_eq!(snap(&d), before, "ничего не записано");
        // испорченный version — тоже отказ, а не миграция с нуля
        fs::write(d.join("version"), "мусор").unwrap();
        assert!(matches!(check(&d), Check::TooNew(_)));
        assert!(ensure(&d).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn failed_step_keeps_version() {
        let d = tmp("fail");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("a"), "x").unwrap();
        static FIRST: AtomicUsize = AtomicUsize::new(0);
        static BREAK: AtomicUsize = AtomicUsize::new(1);
        let migs = [
            Migration { from: 0, touches: &[], run: |_| { FIRST.fetch_add(1, Ordering::SeqCst); Ok(()) } },
            Migration { from: 1, touches: &[], run: |_| if BREAK.load(Ordering::SeqCst) == 1 { Err("нет места".into()) } else { Ok(()) } },
        ];
        let e = ensure_with(&d, &migs, 2).unwrap_err();
        assert!(e.contains("нет места"), "{e}");
        assert_eq!(version(&d), "", "version не записан");
        assert!(!d.join("version.lock").exists() && !d.join("version.tmp").exists());
        // с версии 1: сбой — остаётся 1, повтор после починки — с той же версии
        fs::write(d.join("version"), "1\n").unwrap();
        assert!(ensure_with(&d, &migs, 2).is_err());
        assert_eq!(version(&d), "1\n");
        BREAK.store(0, Ordering::SeqCst);
        let n = FIRST.load(Ordering::SeqCst);
        ensure_with(&d, &migs, 2).unwrap();
        assert_eq!((version(&d), FIRST.load(Ordering::SeqCst)), ("2\n".into(), n), "продолжил с 1, шаг 0→1 не повторён");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn backup_never_holds_secrets() {
        for m in MIGRATIONS {
            for t in m.touches { assert!(!secret(Path::new(t)), "миграция {}: {t} нельзя копировать в backup", m.from); }
        }
        for t in ["accounts", "accounts/a/x.json", "profiles/p/glab", "profiles/p/glab/config.yml", "x/.credentials.json",
                  "profiles/p/TOKEN", "a/oauth_token.json", "/etc/passwd", "../x"] {
            assert!(secret(Path::new(t)), "{t}");
        }
        assert!(!secret(Path::new("profiles/p.json")));
        // миграция с запрещённым путём — отказ, ничего не скопировано и не выполнено
        let d = tmp("secret");
        fs::create_dir_all(d.join("accounts/a")).unwrap();
        fs::write(d.join("accounts/a/.credentials.json"), "s").unwrap();
        static RAN: AtomicUsize = AtomicUsize::new(0);
        let bad = [Migration { from: 0, touches: &["accounts"], run: |_| { RAN.fetch_add(1, Ordering::SeqCst); Ok(()) } }];
        assert!(ensure_with(&d, &bad, 1).is_err());
        assert_eq!((RAN.load(Ordering::SeqCst), d.join("backup").exists(), version(&d)), (0, false, String::new()));
        // разрешённая папка: секреты внутри и ссылки наружу не копируются
        fs::create_dir_all(d.join("profiles/p/glab")).unwrap();
        fs::write(d.join("profiles/p.json"), "{}").unwrap();
        fs::write(d.join("profiles/p/glab/config.yml"), "s").unwrap();
        fs::write(d.join("profiles/p/api-token"), "s").unwrap();
        std::os::unix::fs::symlink(d.join("accounts"), d.join("profiles/p/acc")).unwrap();
        let ok = [Migration { from: 0, touches: &["profiles", "nothing-here"], run: |_| Ok(()) }];
        ensure_with(&d, &ok, 1).unwrap();
        let b: Vec<_> = fs::read_dir(d.join("backup")).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(b.len(), 1);
        assert!(b[0].file_name().unwrap().to_str().unwrap().starts_with("0-"));
        let got: Vec<String> = snap(&b[0]).keys().map(|p| p.strip_prefix(&b[0]).unwrap().display().to_string()).collect();
        assert_eq!(got, ["profiles", "profiles/p", "profiles/p.json"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn lock_serializes() {
        let d = tmp("lock");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("a"), "x").unwrap();
        static N: AtomicUsize = AtomicUsize::new(0);
        static MIGS: [Migration; 1] = [Migration { from: 0, touches: &[], run: |_| {
            N.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(300));
            Ok(())
        } }];
        let ts: Vec<_> = (0..2).map(|_| { let d = d.clone(); std::thread::spawn(move || ensure_with(&d, &MIGS, 1)) }).collect();
        for t in ts { t.join().unwrap().unwrap(); }
        assert_eq!((N.load(Ordering::SeqCst), version(&d)), (1, "1\n".into()));
        assert!(!d.join("version.lock").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn stale_lock_removed() {
        let d = tmp("stale");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("a"), "x").unwrap();
        let f = fs::File::create(d.join("version.lock")).unwrap();
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(11 * 60)).unwrap();
        drop(f);
        ensure_with(&d, &[Migration { from: 0, touches: &[], run: |_| Ok(()) }], 1).unwrap();
        assert_eq!(version(&d), "1\n");
        assert!(!d.join("version.lock").exists());
        let _ = fs::remove_dir_all(&d);
    }
}
