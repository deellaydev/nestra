// Общее: пути, цвета темы, время, запуск команд.
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// Имя программы во всём, что видно снаружи: папки данных/конфига/кэша, файлы в XDG_RUNTIME_DIR, сокет tmux,
/// юниты systemd, метки хуков и блоков. Сборка DelyOS — «nest» (пути владельца прежние), для людей — «nestra»:
/// обе живут на одной машине, не видя друг друга.
pub const NAME: &str = if cfg!(feature = "delyos") { "nest" } else { "nestra" };
/// Переменная пространства в окружении агента (по ней хук узнаёт своего).
pub const WS_VAR: &str = if cfg!(feature = "delyos") { "NEST_WS" } else { "NESTRA_WS" };
/// Та же переменная другой сборки: агент с ней — чужой, хук его не трогает.
pub const FOREIGN_WS_VAR: &str = if cfg!(feature = "delyos") { "NESTRA_WS" } else { "NEST_WS" };

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

/// ~/.local/state/nest — состояние агентов и конфиг tmux
pub fn state_dir() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local/state"));
    base.join(NAME)
}

/// ~/.local/share/nest — реестр пространств, «Нужно тебе», профили, аккаунты
pub fn data_dir() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".local/share"));
    base.join(NAME)
}

/// ~/.config/nest — то, что пишет владелец (правила, скиллы, MCP, настройки, config).
pub fn conf_dir() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".config")).join(NAME)
}

/// ~/.cache/nest
pub fn cache_dir() -> PathBuf {
    std::env::var("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".cache")).join(NAME)
}

/// $XDG_RUNTIME_DIR (нет — папка состояния): файлы до перезагрузки.
pub fn runtime_dir() -> PathBuf {
    std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|_| state_dir())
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
    // /usr/local/bin/nest ставит только delyos-install; сборке для людей он чужой (cargo install кладёт свою
    // в ~/.cargo/bin и заменяет на месте — путь не «(deleted)»)
    const INSTALLED: &str = "/usr/local/bin/nest";
    if cfg!(feature = "delyos") && std::path::Path::new(INSTALLED).is_file() { return INSTALLED.into(); }
    std::env::args().next().filter(|p| p.starts_with('/'))
        .or_else(|| std::env::current_exe().ok().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| NAME.into())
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
    crate::procinfo::self_uid().unwrap_or(1000)
}

/// Цвета темы: ~/.config/nest/colors (ключ=#rrggbb), пишет themectl по шаблону.
pub struct Colors(HashMap<String, (u8, u8, u8)>);

impl Colors {
    pub fn load() -> Colors {
        let mut map = HashMap::new();
        let text = fs::read_to_string(home().join(".config").join(NAME).join("colors")).unwrap_or_default();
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

/// Текст, который мог написать агент (его ответ, вопрос, задача, файл, вывод Docker/ssh), — для экрана,
/// терминала и уведомлений (аудит 2, С3): ESC-последовательности (CSI, OSC 52/8, DCS, APC…) целиком,
/// C0 (кроме \n в многострочном; \t → пробел), DEL и C1 убраны; невидимые символы направления (bidi) — «�»,
/// нулевой ширины — убраны.
pub fn safe_text(s: &str, multiline: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\n' if multiline => out.push('\n'),
            '\n' | '\t' => out.push(' '),
            '\x1b' | '\u{9b}' | '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => skip_seq(c, &mut it),
            c if c.is_control() => {} // остальные C0, DEL, C1 (\r тоже: CRLF → LF)
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}' => out.push('�'),
            '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' => {}
            c => out.push(c),
        }
    }
    out
}

/// Пропустить управляющую последовательность после её начала c (ESC или C1-вводный).
fn skip_seq(c: char, it: &mut std::iter::Peekable<std::str::Chars>) {
    let kind = if c == '\x1b' {
        match it.peek() {
            Some('[') => { it.next(); '[' }
            Some(']' | 'P' | 'X' | '^' | '_') => { it.next(); ']' }
            _ => {
                // ESC, промежуточные 0x20–0x2F, финальный 0x30–0x7E (ESC c, ESC ( B, ESC 7…)
                while it.next_if(|c| ('\x20'..='\x2f').contains(c)).is_some() {}
                it.next_if(|c| ('\x30'..='\x7e').contains(c));
                return;
            }
        }
    } else if c == '\u{9b}' { '[' } else { ']' };
    if kind == '[' {
        while it.next_if(|c| ('\x20'..='\x3f').contains(c)).is_some() {}
        it.next_if(|c| ('\x40'..='\x7e').contains(c));
        return;
    }
    // строка (OSC, DCS, SOS, PM, APC) — до BEL, ESC \ или ST
    while let Some(c) = it.next() {
        match c {
            '\x07' | '\u{9c}' => return,
            '\x1b' => { it.next_if_eq(&'\\'); return; }
            _ => {}
        }
    }
}

/// Последняя защита экранов nest (Ratatui сам управляющие символы в ячейках не фильтрует): перед выводом
/// каждая ячейка с ними — очищена (ESC без продолжения уже ничего не начнёт).
pub fn scrub(buf: &mut ratatui::buffer::Buffer) {
    for cell in buf.content.iter_mut() {
        let sym = cell.symbol();
        if sym.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}' | '\u{061c}')) {
            let clean = safe_text(sym, false);
            cell.set_symbol(if clean.is_empty() { " " } else { &clean });
        }
    }
}

/// Аргументы notify-send: текст — очищен (safe_text), не длиннее 500 символов и без разметки dunst
/// (<a href>, <b>…: markup у dunst включён) — текст агента ссылкой не станет.
fn notify_args(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| {
        let t: String = safe_text(a, true).chars().take(500).collect();
        t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }).collect()
}

/// Не больше 12 уведомлений nest за минуту (агент не завалит экран — аудит 2, Н1): общий счётчик в
/// $XDG_RUNTIME_DIR (хук — каждый раз новый процесс).
fn notify_ok() -> bool {
    let f = std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|_| state_dir()).join(format!("{NAME}-notify-rate"));
    let now = now();
    let mut ts: Vec<u64> = fs::read_to_string(&f).unwrap_or_default().split_whitespace()
        .filter_map(|t| t.parse().ok()).filter(|t| now.saturating_sub(*t) < 60).collect();
    if ts.len() >= 12 { return false; }
    ts.push(now);
    let _ = fs::write(&f, ts.iter().map(u64::to_string).collect::<Vec<_>>().join(" "));
    true
}

pub enum Urg { Low, Normal, Critical }

/// Уведомление рабочего стола: заголовок, текст, срочность, значок и подсказка (-h, например dunst stack-tag).
pub struct Note<'a> { pub title: &'a str, pub body: &'a str, pub urg: Option<Urg>, pub icon: Option<&'a str>, pub tag: Option<&'a str> }

/// Аргументы notify-send для Note (уже очищенные, `-a nest` — первые).
fn note_args(n: &Note) -> Vec<String> {
    let mut a = vec!["-a", NAME];
    if let Some(i) = n.icon { a.extend(["-i", i]); }
    if let Some(u) = &n.urg { a.extend(["-u", match u { Urg::Low => "low", Urg::Normal => "normal", Urg::Critical => "critical" }]); }
    if let Some(t) = n.tag { a.extend(["-h", t]); }
    a.extend([n.title, n.body]);
    notify_args(&a)
}

/// Показать уведомление и не ждать: тот же лимит частоты и та же очистка текста, что у notify_cmd.
pub fn notify(n: &Note) {
    if !notify_ok() { return; }
    let _ = Command::new("notify-send").args(note_args(n))
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// Команда notify-send с очищенными аргументами (для -p: номер уведомления нужен обратно). None — превышена частота.
pub fn notify_cmd(args: &[&str]) -> Option<Command> {
    notify_ok().then(|| { let mut c = Command::new("notify-send"); c.args(notify_args(args)); c })
}

/// Обрезать до n символов, сохраняя пробелы и отступы (для кода) — clip их схлопывает.
pub fn trunc(s: &str, n: usize) -> String {
    let s = &safe_text(s, false);
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// Текст агента внутри фразы nest (аудит 2, Н1): одной строкой, очищен, не длиннее n, в «ёлочках»; свои «»
/// и «[nest]» у агента заменены — выдать свой текст за сообщение nest или закрыть цитату он не может.
pub fn quote(s: &str, n: usize) -> String {
    let t = clip(s, n).replace(['«', '»'], "\"").replace("[nest", "(nest");
    format!("«{t}»")
}

/// Обрезать до n символов (не байт) с «…»
pub fn clip(s: &str, n: usize) -> String {
    let one_line: String = safe_text(s, false).split_whitespace().collect::<Vec<_>>().join(" ");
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
    let (_, m, d) = ymd(l);
    format!("{d:02}.{m:02} {hm}")
}

/// Местная дата момента: «2026-12-09».
pub fn day(t: u64) -> String {
    let (y, m, d) = ymd(t as i64 + tz_offset());
    format!("{y}-{m:02}-{d:02}")
}

/// Год, месяц, день из местного времени в секундах (civil_from_days).
fn ymd(l: i64) -> (i64, i64, i64) {
    let z = l.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Файл nest, который пишется целиком из структуры: ключи `new` поверх `old`, ключи только из `old`
/// (их добавила более новая версия nest) сохраняются. Только верхний уровень; `old` не объект — как пустой.
pub fn merge_keep_unknown(old: &serde_json::Value, new: serde_json::Value) -> serde_json::Value {
    let mut out = if old.is_object() { old.clone() } else { serde_json::json!({}) };
    match (out.as_object_mut(), new) {
        (Some(o), serde_json::Value::Object(n)) => { o.extend(n); out }
        (_, n) => n,
    }
}

/// Прочитать JSON-файл как есть; нет файла или битый — `null` (для merge_keep_unknown это пустой объект).
pub fn read_json_value(p: &std::path::Path) -> serde_json::Value {
    fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(serde_json::Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn keeps_unknown() {
        use serde_json::json;
        let old = json!({"a":1,"future":{"x":2}}); let new = json!({"a":5,"b":3});
        assert_eq!(merge_keep_unknown(&old, new), json!({"a":5,"b":3,"future":{"x":2}}));
        assert_eq!(merge_keep_unknown(&json!("junk"), json!({"a":1})), json!({"a":1}));
    }
    #[test] fn note_args_match_old() {
        let n = Note { title: "t", body: "b", urg: Some(Urg::Critical), icon: Some("utilities-terminal"), tag: Some("x:y") };
        assert_eq!(note_args(&n), ["-a",NAME,"-i","utilities-terminal","-u","critical","-h","x:y","t","b"]);
        let m = Note { title: "t", body: "b", urg: None, icon: None, tag: None };
        assert_eq!(note_args(&m), ["-a",NAME,"t","b"]);
    }
    #[test]
    fn nest_bin_order() {
        // NEST_BIN читает только nest_bin — гонки с другими тестами нет
        std::env::set_var("NEST_BIN", "/x/nest");
        assert_eq!(super::nest_bin(), "/x/nest");
        std::env::remove_var("NEST_BIN");
        let p = super::nest_bin();
        if cfg!(feature = "delyos") && std::path::Path::new("/usr/local/bin/nest").is_file() { assert_eq!(p, "/usr/local/bin/nest") } else { assert!(!p.ends_with("(deleted)")) }
    }

    #[test]
    fn safe_text() {
        use super::safe_text;
        let evil = "a\x1b]52;c;ZWNobyBoaQ==\x07b\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\c\x1b[2J\x1b[31md\u{9b}1;2He\u{9d}0;t\u{9c}f\u{85}g\x7fh\u{202e}i\u{2066}j\u{200b}k\x1bcl\x00m\tn\r\no";
        assert_eq!(safe_text(evil, true), "ablinkcdefgh\u{fffd}i\u{fffd}jklm n\no");
        assert_eq!(safe_text(evil, false), "ablinkcdefgh\u{fffd}i\u{fffd}jklm n o");
        assert_eq!(safe_text("неоконч. \x1b]0;title", false), "неоконч. ");
        assert_eq!(super::clip("x\x1b[1mжирный\x1b[0m", 20), "xжирный");
        let mut b = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 3, 1));
        b.content[0].set_symbol("\x1b");
        b.content[1].set_symbol("\u{202e}");
        b.content[2].set_symbol("z");
        super::scrub(&mut b);
        assert_eq!(b.content.iter().map(|c| c.symbol()).collect::<String>(), " \u{fffd}z");
    }
}

/// Записать атомарно: временный файл рядом (600, только новый — подложенную ссылку не открываем) и rename.
pub(crate) fn write_atomic(p: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = p.with_file_name(format!(".{}.tmp-{}-{}", p.file_name().and_then(|s| s.to_str()).unwrap_or("x"),
                                       std::process::id(), random_hex().unwrap_or_default().get(..8).unwrap_or("0")));
    let r = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_data()?;
        fs::rename(&tmp, p)
    })();
    if r.is_err() { let _ = fs::remove_file(&tmp); }
    r.map_err(|e| format!("{}: {e}", p.display()))
}

/// 32 случайных байта hex.
pub(crate) fn random_hex() -> Result<String, String> {
    let mut b = [0u8; 32];
    fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| e.to_string())?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}
