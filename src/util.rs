// Общее: пути, цвета темы, время, запуск команд.
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

/// ~/.local/state/nest — состояние агентов и конфиг tmux
pub fn state_dir() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local/state"));
    base.join("nest")
}

/// ~/.local/share/nest — реестр пространств, «Нужно тебе», профили, аккаунты
pub fn data_dir() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".local/share"));
    base.join("nest")
}

pub fn agents_dir() -> PathBuf {
    state_dir().join("agents")
}

/// «~/x» → «/home/user/x»
pub fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~") {
        Some(rest) => home().join(rest.trim_start_matches('/')),
        None => PathBuf::from(p),
    }
}

/// Путь для показа: домашняя папка — «~».
pub fn tilde(p: &std::path::Path) -> String {
    match p.strip_prefix(home()) {
        Ok(r) => format!("~/{}", r.display()),
        Err(_) => p.display().to_string(),
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// «40с», «12м», «3ч», «2д»
pub fn age(since: u64) -> String {
    let s = now().saturating_sub(since);
    match s {
        0..=59 => format!("{s}с"),
        60..=3599 => format!("{}м", s / 60),
        3600..=86399 => format!("{}ч", s / 3600),
        _ => format!("{}д", s / 86400),
    }
}

/// Строка с отметкой времени в журнал ~/.local/state/nest/<file>.
pub fn log(file: &str, line: &str) {
    use std::io::Write;
    let _ = fs::create_dir_all(state_dir());
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(state_dir().join(file)) {
        let _ = writeln!(f, "{}\t{line}", stamp(now()));
    }
}

/// Путь к nest для всего, что переживёт этот процесс (tmux.conf и его хуки, команды панелей, хуки агентов,
/// юниты, окна, фоновые запуски): NEST_BIN (песочницы тестов) → установленный /usr/local/bin/nest → argv[0]
/// (абсолютный) → текущий бинарник. Иначе тестовая сборка прописала бы туда себя, а после пересборки —
/// «…/nest (deleted)» и «returned 127».
pub fn nest_bin() -> String {
    if let Some(p) = std::env::var("NEST_BIN").ok().filter(|p| !p.is_empty()) { return p; }
    const INSTALLED: &str = "/usr/local/bin/nest";
    if std::path::Path::new(INSTALLED).is_file() { return INSTALLED.into(); }
    std::env::args().next().filter(|p| p.starts_with('/'))
        .or_else(|| std::env::current_exe().ok().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "nest".into())
}

/// Запустить и не ждать вывода; ошибки не важны (уведомления, polybar).
pub fn fire(cmd: &str, args: &[&str]) {
    let _ = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// i3-событие tick с текстом: его слушает autodash (значки рабочих столов). Пишем прямо в сокет
/// i3 — без i3-msg; хук бывает без DISPLAY и I3SOCK (tmux), поэтому ищем сокет в
/// $XDG_RUNTIME_DIR/i3/ipc-socket.*. Нет i3 — молча ничего.
pub fn i3_tick(payload: &str) {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    let mut socks: Vec<PathBuf> = std::env::var("I3SOCK").map(PathBuf::from).into_iter().collect();
    let run = std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(format!("/run/user/{}", current_uid())));
    if let Ok(rd) = fs::read_dir(run.join("i3")) {
        socks.extend(rd.flatten().map(|e| e.path()).filter(|p| {
            p.file_name().map(|n| n.to_string_lossy().starts_with("ipc-socket.")).unwrap_or(false)
        }));
    }
    let mut msg = b"i3-ipc".to_vec();
    msg.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    msg.extend_from_slice(&10u32.to_le_bytes()); // SEND_TICK
    msg.extend_from_slice(payload.as_bytes());
    // старые сокеты прошлых запусков i3 не отвечают — берём первый живой
    for p in socks {
        if let Ok(mut s) = UnixStream::connect(&p) {
            let _ = s.set_read_timeout(Some(std::time::Duration::from_millis(300)));
            if s.write_all(&msg).is_ok() {
                let mut head = [0u8; 14];
                let _ = s.read_exact(&mut head); // ответ i3 — дочитываем, чтобы не рвать сокет на полуслове
                let len = u32::from_le_bytes(head[6..10].try_into().unwrap()) as usize;
                let _ = s.read_exact(&mut vec![0u8; len.min(4096)]);
                return;
            }
        }
    }
}

fn current_uid() -> u32 {
    // uid без libc: владелец /proc/self
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(1000)
}

/// Цвета темы: ~/.config/nest/colors (ключ=#rrggbb), пишет themectl по шаблону.
pub struct Colors(HashMap<String, (u8, u8, u8)>);

impl Colors {
    pub fn load() -> Colors {
        let mut map = HashMap::new();
        let text = fs::read_to_string(home().join(".config/nest/colors")).unwrap_or_default();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                if let Some(rgb) = parse_hex(v.trim()) {
                    map.insert(k.trim().to_string(), rgb);
                }
            }
        }
        Colors(map)
    }
    pub fn rgb(&self, key: &str) -> (u8, u8, u8) {
        // запасные — нейтральная тёмная палитра, если шаблон ещё не отрендерен
        let fallback = match key {
            "bg" => (0x1e, 0x1e, 0x2e),
            "surface" => (0x31, 0x32, 0x44),
            "muted" => (0x93, 0x99, 0xb2),
            "accent" => (0x89, 0xb4, 0xfa),
            "accent2" => (0xfa, 0xb3, 0x87),
            "cyan" => (0x89, 0xdc, 0xeb),
            "magenta" => (0xcb, 0xa6, 0xf7),
            "green" => (0xa6, 0xe3, 0xa1),
            "yellow" => (0xf9, 0xe2, 0xaf),
            "red" => (0xf3, 0x8b, 0xa8),
            _ => (0xcd, 0xd6, 0xf4),
        };
        *self.0.get(key).unwrap_or(&fallback)
    }
    pub fn hex(&self, key: &str) -> String {
        let (r, g, b) = self.rgb(key);
        format!("#{r:02x}{g:02x}{b:02x}")
    }
}

fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let s = s.strip_prefix('#')?;
    if s.len() < 6 {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some((p(0)?, p(2)?, p(4)?))
}

/// Обрезать до n символов, сохраняя пробелы и отступы (для кода) — clip их схлопывает.
pub fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// Обрезать до n символов (не байт) с «…»
pub fn clip(s: &str, n: usize) -> String {
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= n {
        one_line
    } else {
        let mut t: String = one_line.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// Отметить папку доверенной для Claude Code в .claude.json аккаунта (стандартный — ~/.claude.json) (как claude-term делает с ~/projects),
/// иначе агент в окне tmux стоит на вопросе «Do you trust the files in this folder?», а nest видит
/// просто «оболочку». Только эта папка, не родительские. Папку выбрал сам владелец (или её создал nest:
/// бот, worktree его же репозитория). Битый или отсутствующий ~/.claude.json не трогаем — тогда
/// Claude просто спросит сам.
pub fn trust(dir: &str, acc: &crate::profile::Account) {
    use serde_json::{json, Value};
    if acc.agent != "claude" { return; }
    let path = acc.claude_json();
    // аккаунт в доме агента — его файл: читаем и пишем от его имени (iso; ссылкой он не направит запись к владельцу)
    if crate::iso::owner_of(&path).is_some() {
        let Ok(text) = crate::iso::read(&path) else { return };
        let Ok(mut v) = serde_json::from_str::<Value>(&text) else { return };
        if v["projects"][dir]["hasTrustDialogAccepted"] == json!(true) { return; }
        if !v["projects"].is_object() { v["projects"] = json!({}); }
        if !v["projects"][dir].is_object() { v["projects"][dir] = json!({}); }
        v["projects"][dir]["hasTrustDialogAccepted"] = json!(true);
        let _ = crate::iso::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default());
        return;
    }
    let Ok(text) = fs::read_to_string(&path) else { return };
    let Ok(mut v) = serde_json::from_str::<Value>(&text) else { return };
    if v["projects"][dir]["hasTrustDialogAccepted"] == json!(true) { return; }
    if !v["projects"].is_object() { v["projects"] = json!({}); }
    if !v["projects"][dir].is_object() { v["projects"][dir] = json!({}); }
    v["projects"][dir]["hasTrustDialogAccepted"] = json!(true);
    // права 600, как у оригинала: в файле данные аккаунта Claude (обычный fs::write дал бы 664)
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("json.nest-tmp");
    let written = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)
        .and_then(|mut f| f.write_all(serde_json::to_string_pretty(&v).unwrap_or_default().as_bytes()));
    if written.is_ok() {
        let _ = fs::rename(tmp, path);
    }
}

/// Сдвиг местного времени от UTC в секундах (один раз на запуск: `date +%z`).
fn tz_offset() -> i64 {
    static OFF: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| {
        let z = Command::new("date").arg("+%z").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        if z.len() != 5 { return 0; }
        let sign = if z.starts_with('-') { -1 } else { 1 };
        let h: i64 = z[1..3].parse().unwrap_or(0);
        let m: i64 = z[3..5].parse().unwrap_or(0);
        sign * (h * 3600 + m * 60)
    })
}

/// Момент по-человечески: сегодня — «15:30», иначе «09.12 15:30»; 0 — «?».
pub fn stamp(t: u64) -> String {
    if t == 0 { return "?".into(); }
    let local = |x: u64| x as i64 + tz_offset();
    let (l, n) = (local(t), local(now()));
    let hm = format!("{:02}:{:02}", l.rem_euclid(86400) / 3600, l.rem_euclid(86400) % 3600 / 60);
    if l.div_euclid(86400) == n.div_euclid(86400) { return hm; }
    // дата из числа дней (civil_from_days)
    let z = l.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{d:02}.{m:02} {hm}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn nest_bin_order() {
        // NEST_BIN читает только nest_bin — гонки с другими тестами нет
        std::env::set_var("NEST_BIN", "/x/nest");
        assert_eq!(super::nest_bin(), "/x/nest");
        std::env::remove_var("NEST_BIN");
        let p = super::nest_bin();
        if std::path::Path::new("/usr/local/bin/nest").is_file() { assert_eq!(p, "/usr/local/bin/nest") } else { assert!(!p.ends_with("(deleted)")) }
    }
}
