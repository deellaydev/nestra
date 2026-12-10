// Версия данных nest (<data>/version) и миграции N → N+1 (docs/nest-app-design.md «Данные и миграции»).
use crate::util::NAME;
use std::fs;
use std::path::{Component, Path};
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
        // первый запуск (в папке ничего, кроме блокировки и брошенного tmp версии) — мигрировать нечего
        None if fs::read_dir(data).map_err(|e| e.to_string())?.flatten()
            .all(|e| e.file_name() == "version.lock" || e.file_name().to_string_lossy().starts_with(".version.tmp-")) => target,
        None => 0,
    };
    for v in start..target {
        let m = migs.iter().find(|m| m.from == v).ok_or_else(|| format!("нет миграции данных {v}→{}", v + 1))?;
        if !m.touches.is_empty() { backup(data, m)?; }
        (m.run)(data).map_err(|e| format!("миграция данных {v}→{}: {e}", v + 1))?;
    }
    // атомарно и только после всех шагов: сбой посередине — повтор с той же версии
    crate::util::write_atomic(&data.join("version"), format!("{target}\n").as_bytes())
}

fn read(data: &Path) -> Result<Option<u32>, String> {
    let p = data.join("version");
    match fs::read_to_string(&p) {
        Ok(s) => s.trim().parse().map(Some).map_err(|_| format!("{}: не число — испорчен файл версии данных; если {NAME} не обновлялся — удали его", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

fn too_new(v: u32, schema: u32) -> String {
    format!("данные {NAME} версии {v}, а эта программа знает только до {schema} — обнови {NAME} (ничего не записано)")
}

/// <data>/version.lock под flock: один мигрирующий nest, занято — ждём до 30 с. Файл не удаляем; замок снимает
/// закрытие файла (Drop) или смерть процесса — брошенных замков не бывает.
struct Lock { _f: fs::File }

impl Lock {
    fn take(data: &Path) -> Result<Lock, String> {
        let p = data.join("version.lock");
        let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(Lock { _f: f }),
                Err(fs::TryLockError::WouldBlock) if Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
                Err(fs::TryLockError::WouldBlock) => return Err(format!("{} занят больше 30 с — другой {NAME} обновляет данные", p.display())),
                Err(fs::TryLockError::Error(e)) => return Err(format!("{}: {e}", p.display())),
            }
        }
    }
}

/// Секреты в backup не копируем: accounts, glab, secrets, keys, mobile; *credential*, *token*, *secret*, *.pem, id_*;
/// и ничего вне папки данных.
fn secret(p: &Path) -> bool {
    p.components().any(|c| match c {
        Component::Normal(n) => {
            let n = n.to_string_lossy().to_lowercase();
            ["accounts", "glab", "secrets", "keys", "mobile"].contains(&n.as_str())
                || ["credential", "token", "secret"].iter().any(|w| n.contains(w)) || n.ends_with(".pem") || n.starts_with("id_")
        }
        _ => true, // /, .., . — не путь внутри данных
    })
}

/// Путь из `touches`, который нельзя копировать: секрет, пустой, `.` или сам backup.
fn bad_touch(t: &str) -> bool {
    let p = Path::new(t);
    secret(p) || p.components().next().is_none_or(|c| c.as_os_str() == "backup")
}

fn mkdir(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(p)
}

fn backup(data: &Path, m: &Migration) -> Result<(), String> {
    if let Some(t) = m.touches.iter().find(|t| bad_touch(t)) {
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
        mkdir(dst)?;
        for e in fs::read_dir(src)? {
            let n = e?.file_name();
            if !secret(Path::new(&n)) { copy(&src.join(&n), &dst.join(&n))?; }
        }
    } else if md.is_file() {
        if let Some(d) = dst.parent() { mkdir(d)?; }
        fs::copy(src, dst)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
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
        assert!(!d.join("backup").exists());
        // пустая существующая папка — так же
        let e = tmp("fresh-empty");
        fs::create_dir_all(&e).unwrap();
        fs::write(e.join("version.lock"), "").unwrap(); // от прошлого запуска: не данные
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
        assert!(e.contains(&format!("обнови {NAME}")) && e.contains(&(SCHEMA + 1).to_string()) && e.contains(&SCHEMA.to_string()), "{e}");
        assert_eq!(snap(&d), before, "ничего не записано");
        // испорченный version — тоже отказ, а не миграция с нуля
        fs::write(d.join("version"), "мусор").unwrap();
        assert!(matches!(check(&d), Check::TooNew(_)));
        let e = ensure(&d).unwrap_err();
        assert!(e.contains("удали"), "{e}");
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
        assert!(fs::read_dir(&d).unwrap().flatten().all(|e| e.file_name() != "version" && !e.file_name().to_string_lossy().contains("tmp")));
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
            for t in m.touches { assert!(!bad_touch(t), "миграция {}: {t} нельзя копировать в backup", m.from); }
        }
        for t in ["accounts", "accounts/a/x.json", "profiles/p/glab", "profiles/p/glab/config.yml", "x/.credentials.json",
                  "profiles/p/TOKEN", "a/oauth_token.json", "profiles/p/secrets", "profiles/p/secrets/x", "sync/keys/id_ed25519",
                  "sync/id_rsa", "mobile", "mobile/devices.json", "mobile/vapid.pem", "x/client-Secret.json", "a.PEM",
                  "/etc/passwd", "../x", "", ".", "./", "backup", "backup/0-1/x"] {
            assert!(bad_touch(t), "{t:?}");
        }
        for t in ["profiles", "profiles/p.json", "workspaces", "inbox/1.json"] { assert!(!bad_touch(t), "{t}"); }
        // миграция с запрещённым путём — отказ, ничего не скопировано и не выполнено
        let d = tmp("secret");
        fs::create_dir_all(d.join("accounts/a")).unwrap();
        fs::write(d.join("accounts/a/.credentials.json"), "s").unwrap();
        static RAN: AtomicUsize = AtomicUsize::new(0);
        for t in [&["accounts"][..], &["backup"], &[""], &["workspaces", "sync/keys"]] {
            let bad = [Migration { from: 0, touches: t, run: |_| { RAN.fetch_add(1, Ordering::SeqCst); Ok(()) } }];
            assert!(ensure_with(&d, &bad, 1).is_err(), "{t:?}");
        }
        assert_eq!((RAN.load(Ordering::SeqCst), d.join("backup").exists(), version(&d)), (0, false, String::new()));
        // разрешённая папка profiles: секреты внутри и ссылки наружу не копируются
        for f in ["profiles/p.json", "profiles/p/glab/config.yml", "profiles/p/api-token", "profiles/p/secrets/mcp-x",
                  "profiles/p/keys/k", "profiles/p/id_ed25519", "profiles/p/x.pem", "profiles/p/rules.md"] {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), "s").unwrap();
        }
        std::os::unix::fs::symlink(d.join("accounts"), d.join("profiles/p/acc")).unwrap();
        let ok = [Migration { from: 0, touches: &["profiles", "nothing-here"], run: |_| Ok(()) }];
        ensure_with(&d, &ok, 1).unwrap();
        let b: Vec<_> = fs::read_dir(d.join("backup")).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(b.len(), 1);
        assert!(b[0].file_name().unwrap().to_str().unwrap().starts_with("0-"));
        let got: Vec<String> = snap(&b[0]).keys().map(|p| p.strip_prefix(&b[0]).unwrap().display().to_string()).collect();
        assert_eq!(got, ["profiles", "profiles/p", "profiles/p/rules.md", "profiles/p.json"]);
        use std::os::unix::fs::PermissionsExt;
        for p in [d.join("backup"), b[0].clone(), b[0].join("profiles/p")] {
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o700, "{}", p.display());
        }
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
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn held_lock_waits() {
        let d = tmp("held");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("a"), "x").unwrap();
        let held = fs::OpenOptions::new().create(true).truncate(false).write(true).open(d.join("version.lock")).unwrap();
        held.lock().unwrap();
        let t = { let d = d.clone(); std::thread::spawn(move || ensure_with(&d, &[Migration { from: 0, touches: &[], run: |_| Ok(()) }], 1)) };
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(version(&d), "", "ждёт, пока занято");
        drop(held); // как смерть процесса: ядро снимает flock
        t.join().unwrap().unwrap();
        assert_eq!(version(&d), "1\n");
        let _ = fs::remove_dir_all(&d);
    }
}
