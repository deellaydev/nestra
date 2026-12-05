// Доски профиля: Excalidraw локально, по требованию.
//
//   nest board [имя] [--profile П]   открыть доски профиля (окно Chrome --app; уже открыто — перейти к нему
//                                    и переключить на доску «имя»)
//   nest board list|new|mv|dir …     то же из терминала
//   nest board serve                 сервер (его запускает systemd по сокету nest-boards.socket)
//
// Страница — статическая сборка Excalidraw (web/boards → /usr/share/delyos/boards, собирает install.sh),
// никаких CDN: шрифты и код лежат там же. Сервер — этот же бинарник: std::net, поток на соединение,
// Connection: close. Слушающий сокет 127.0.0.1:41733 держит systemd (nest-boards.socket); сервер
// запускается первым обращением и выходит после простоя (--idle, по умолчанию 120 с) — пока окна досок
// нет, в памяти ничего. Открытая страница опрашивает /api/poll раз в 2 с (спрятанная — реже) и тем держит
// сервер живым.
//
// Безопасность: только 127.0.0.1 и только владелец (uid собеседника — по /proc/net/tcp; агенты ag-* — отказ);
// Host — 127.0.0.1:<порт> или localhost:<порт>; вход — одноразовый код профиля ($XDG_RUNTIME_DIR/nest-boards/
// code-<профиль>, 600, живёт 120 с): `nest board` кладёт его и открывает /o/<профиль> (в argv Chrome секретов нет —
// argv всех процессов виден в /proc), сервер забирает код и ставит cookie профиля nest_board_<порт>_<профиль>
// (секрет sess-<профиль>, 600, до перезагрузки; HttpOnly, SameSite=Strict). API — только профилю, в который
// выдан вход (и «→ агенту» — только его пространствам). Все остальные запросы — только с cookie; API — ещё и с
// заголовком X-Nest (простой запрос с чужой страницы его не пошлёт), запись — только с Origin = наш адрес.
// CORS-заголовков нет. Имя доски — без «/», «\», управляющих символов и ведущей точки; файлы-ссылки не
// читаем и не пишем: всё — только внутри папки досок профиля.
use crate::{profile, reg, state, tmux, util};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

pub const PORT: u16 = 41733;
const EXT: &str = "excalidraw";
const MAX_BODY: usize = 64 << 20; // доска с вставленными картинками бывает большой
const MAX_HEAD: usize = 32 << 10;

pub fn port() -> u16 {
    std::env::var("NEST_BOARDS_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(PORT)
}

/// Папка досок профиля: поле boards; по умолчанию deellay — ~/boards, другие — ~/profiles/<п>/boards.
pub fn dir_spec(prof: &str) -> String {
    let f = profile::field(prof, "boards");
    if !f.is_empty() { f }
    else if prof == profile::DEFAULT { "~/boards".into() }
    else { format!("~/profiles/{prof}/boards") }
}

pub fn dir(prof: &str) -> PathBuf {
    util::expand(&dir_spec(prof))
}

fn ensure_dir(prof: &str) -> Result<PathBuf, String> {
    let d = dir(prof);
    if !d.is_dir() {
        fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
    }
    Ok(d)
}

/// Имя доски: 1–80 символов, без разделителей пути, управляющих символов, ведущей точки и «..».
pub fn valid_name(n: &str) -> bool {
    let n_chars = n.chars().count();
    (1..=80).contains(&n_chars)
        && !n.starts_with('.') && !n.contains("..") && n.trim() == n
        && !n.chars().any(|c| c == '/' || c == '\\' || c.is_control())
}

/// Путь файла доски (ext: excalidraw | png | mmd | mmd.done); файл-ссылка — отказ.
fn file(prof: &str, name: &str, ext: &str) -> Result<PathBuf, String> {
    if !valid_name(name) {
        return Err(format!("имя доски «{name}»: без / \\, ведущей точки и «..», до 80 символов"));
    }
    let p = dir(prof).join(format!("{name}.{ext}"));
    if fs::symlink_metadata(&p).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
        return Err(format!("{} — ссылка, не трогаю", p.display()));
    }
    Ok(p)
}

/// mtime в наносекундах строкой (JS сравнивает как строку); нет файла — пусто.
fn mtime(p: &Path) -> String {
    fs::metadata(p).ok().and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos().to_string()).unwrap_or_default()
}

/// Записать атомарно: временный файл рядом (600) и rename.
fn write_atomic(p: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = p.with_file_name(format!(".{}.tmp-{}", p.file_name().and_then(|s| s.to_str()).unwrap_or("x"), std::process::id()));
    let r = (|| {
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_data()?;
        fs::rename(&tmp, p)
    })();
    if r.is_err() { let _ = fs::remove_file(&tmp); }
    r.map_err(|e| format!("{}: {e}", p.display()))
}

pub struct Board { pub name: String, pub mtime: String, pub png: bool, pub size: u64 }

pub fn list(prof: &str) -> Vec<Board> {
    let d = dir(prof);
    let mut v: Vec<Board> = fs::read_dir(&d).into_iter().flatten().flatten().filter_map(|e| {
        let fname = e.file_name().into_string().ok()?;
        let name = fname.strip_suffix(&format!(".{EXT}"))?.to_string();
        let m = e.metadata().ok()?; // read_dir: metadata без перехода по ссылке
        if !m.is_file() || !valid_name(&name) { return None; }
        Some(Board { mtime: mtime(&e.path()), png: d.join(format!("{name}.png")).is_file(), size: m.len(), name })
    }).collect();
    v.sort_by(|a, b| b.mtime.cmp(&a.mtime).then(a.name.cmp(&b.name)));
    v
}

const EMPTY: &str = r##"{
  "type": "excalidraw",
  "version": 2,
  "source": "nest",
  "elements": [],
  "appState": { "viewBackgroundColor": "#ffffff", "gridSize": 20 },
  "files": {}
}
"##;

pub fn create(prof: &str, name: &str) -> Result<PathBuf, String> {
    ensure_dir(prof)?;
    let p = file(prof, name, EXT)?;
    if p.exists() { return Err(format!("доска «{name}» уже есть")); }
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p)
        .map_err(|e| format!("{}: {e}", p.display()))?;
    f.write_all(EMPTY.as_bytes()).map_err(|e| e.to_string())?;
    Ok(p)
}

/// Переименовать доску вместе с PNG и Mermaid рядом.
pub fn rename(prof: &str, from: &str, to: &str) -> Result<(), String> {
    let src = file(prof, from, EXT)?;
    let dst = file(prof, to, EXT)?;
    if !src.is_file() { return Err(format!("нет доски «{from}»")); }
    if dst.exists() { return Err(format!("доска «{to}» уже есть")); }
    fs::rename(&src, &dst).map_err(|e| e.to_string())?;
    for ext in ["png", "mmd", "mmd.done"] {
        if let (Ok(a), Ok(b)) = (file(prof, from, ext), file(prof, to, ext)) {
            if a.is_file() && !b.exists() { let _ = fs::rename(a, b); }
        }
    }
    Ok(())
}

// ---------- токен и адрес ----------

fn runtime() -> PathBuf {
    std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(format!("/run/user/{}", unsafe { getuid() })))
        .join("nest-boards")
}

extern "C" {
    fn getuid() -> u32;
    fn getpid() -> i32;
}

/// 32 случайных байта hex.
fn random_hex() -> Result<String, String> {
    let mut b = [0u8; 32];
    fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| e.to_string())?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn rt_dir() -> Result<PathBuf, String> {
    let d = runtime();
    fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
    Ok(d)
}

const GRANT_TTL: u64 = 120;

/// Одноразовый код входа в доски профиля: `nest board` кладёт его файлом 600 ($XDG_RUNTIME_DIR/nest-boards, 700) —
/// не в argv/окружение Chrome (их видно в /proc всем). Сервер забирает его при первом /o/<профиль> (rename: второй
/// раз не взять) и ставит cookie этого профиля; не забрали за GRANT_TTL секунд — гаснет.
fn grant(prof: &str) -> Result<(), String> {
    let p = rt_dir()?.join(format!("code-{prof}"));
    let tmp = p.with_file_name(format!(".code-{prof}-{}", std::process::id()));
    fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)
        .and_then(|mut f| f.write_all(format!("{} {}", util::now(), random_hex().unwrap_or_default()).as_bytes()))
        .and_then(|_| fs::rename(&tmp, &p)).map_err(|e| format!("{}: {e}", p.display()))
}

/// Забрать код входа профиля (только свежий); после этого его нет.
fn take_grant(prof: &str) -> bool {
    let Ok(d) = rt_dir() else { return false };
    let mine = d.join(format!(".taken-{prof}-{}-{:?}", std::process::id(), std::thread::current().id()));
    if fs::rename(d.join(format!("code-{prof}")), &mine).is_err() { return false; }
    let t = fs::read_to_string(&mine).unwrap_or_default();
    let _ = fs::remove_file(&mine);
    let at: u64 = t.split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
    util::now().saturating_sub(at) <= GRANT_TTL
}

/// Секрет сессии профиля (значение cookie): файл 600, до перезагрузки (tmpfs) — переживает выход сервера по простою.
fn session(prof: &str) -> Result<String, String> {
    let d = rt_dir()?;
    let p = d.join(format!("sess-{prof}"));
    if let Ok(t) = fs::read_to_string(&p) {
        let t = t.trim();
        if t.len() == 64 { return Ok(t.to_string()); }
    }
    let t = random_hex()?;
    let tmp = d.join(format!(".sess-{prof}-{}", std::process::id()));
    fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)
        .and_then(|mut f| f.write_all(t.as_bytes())).map_err(|e| e.to_string())?;
    // кто-то успел раньше — берём его
    if fs::hard_link(&tmp, &p).is_err() {
        let _ = fs::remove_file(&tmp);
        return fs::read_to_string(&p).map(|s| s.trim().to_string()).map_err(|e| e.to_string());
    }
    let _ = fs::remove_file(&tmp);
    Ok(t)
}

/// uid собеседника по TCP на 127.0.0.1 — из /proc/net/tcp (строка его сокета: local = его адрес, rem = наш).
/// Сервер слушает только loopback; агенты (ag-*) — другие uid: им отказ ещё до разбора запроса.
fn peer_uid(s: &TcpStream) -> Option<u32> {
    let hex = |a: SocketAddr| match a {
        SocketAddr::V4(v) => Some(format!("{:08X}:{:04X}", u32::from_ne_bytes(v.ip().octets()), v.port())),
        SocketAddr::V6(_) => None,
    };
    let (peer, me) = (hex(s.peer_addr().ok()?)?, hex(s.local_addr().ok()?)?);
    fs::read_to_string("/proc/net/tcp").ok()?.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 7 && f[1] == peer && f[2] == me).then(|| f[7].parse().ok()).flatten()
    })
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => { out.push(b' '); i += 1; }
            b'%' => {
                let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok())
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(x) => { out.push(x); i += 3; }
                    None => { out.push(b'%'); i += 1; }
                }
            }
            c => { out.push(c); i += 1; }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------- открыть окно ----------

/// Имя экземпляра окна Chrome --app: из адреса «хост_путь», «/» → «_» (так его считает Chrome).
fn instance(prof: &str) -> String {
    format!("127.0.0.1__o_{prof}")
}

fn find_window(inst: &str) -> Option<i64> {
    let out = std::process::Command::new("i3-msg").args(["-t", "get_tree"]).output().ok()?;
    let tree: Value = serde_json::from_slice(&out.stdout).ok()?;
    fn walk(n: &Value, inst: &str) -> Option<i64> {
        if n["window_properties"]["instance"].as_str() == Some(inst) { return n["id"].as_i64(); }
        for k in ["nodes", "floating_nodes"] {
            for c in n[k].as_array().into_iter().flatten() {
                if let Some(r) = walk(c, inst) { return Some(r); }
            }
        }
        None
    }
    walk(&tree, inst)
}

fn listening() -> bool {
    TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port())), Duration::from_millis(300)).is_ok()
}

/// Сокет слушает? Нет — systemd (nest-boards.socket), а без юнита (песочница) — сервер сам, в фоне.
fn ensure_server() -> Result<(), String> {
    if listening() { return Ok(()); }
    if port() == PORT {
        let _ = std::process::Command::new("systemctl").args(["--user", "start", "nest-boards.socket"])
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        if listening() { return Ok(()); }
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new("setsid").arg("-f").arg(exe).args(["board", "serve"])
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .status().map_err(|e| e.to_string())?;
    for _ in 0..20 {
        if listening() { return Ok(()); }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("сервер досок не поднялся на 127.0.0.1:{}", port()))
}

/// Открыть доски профиля. Окно уже есть — перейти к нему (и переключить доску через /api/poll).
pub fn open(prof: &str, name: &str) -> Result<(), String> {
    if !profile::exists(prof) { return Err(format!("нет профиля «{prof}»")); }
    if !name.is_empty() && !valid_name(name) { return Err(format!("имя доски «{name}» не годится")); }
    ensure_dir(prof)?;
    if !name.is_empty() && !file(prof, name, EXT)?.exists() { create(prof, name)?; }
    ensure_server()?;
    if let Some(id) = find_window(&instance(prof)) {
        if !name.is_empty() { let _ = fs::write(runtime().join(format!("goto-{prof}")), name); }
        let _ = std::process::Command::new("i3-msg").args(["-q", &format!("[con_id={id}] focus")]).status();
        return Ok(());
    }
    grant(prof)?;
    let mut url = format!("http://127.0.0.1:{}/o/{prof}", port());
    if !name.is_empty() { url.push_str(&format!("?b={}", enc(name))); }
    let browser = std::env::var("NEST_BOARDS_BROWSER").unwrap_or_else(|_| "google-chrome-stable".into());
    // в адресе секретов нет (argv виден всем в /proc): код входа — файлом, его заберёт сервер
    std::process::Command::new("setsid").arg("-f").arg(&browser).arg(format!("--app={url}"))
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .status().map_err(|e| format!("{browser}: {e}"))?;
    Ok(())
}

// ---------- агенты профиля ----------

fn agents(prof: &str) -> Vec<Value> {
    let sessions: Vec<String> = tmux::sessions().into_iter().map(|s| s.name).collect();
    let st = state::all();
    let mut v: Vec<(bool, String, Value)> = reg::all().into_iter().filter(|w| w.profile_name() == prof).map(|w| {
        let running = sessions.contains(&w.name);
        let a = st.iter().find(|a| a.ws.as_deref() == Some(w.name.as_str()));
        let label = if !running { "спит" } else { a.map(|a| a.state.label()).unwrap_or("оболочка") };
        let key = if !running { "sleep" } else { a.map(|a| a.state.key()).unwrap_or("shell") };
        (!w.bot, w.name.clone(), json!({
            "name": w.name, "title": w.title, "bot": w.bot, "parent": w.parent,
            "agent": crate::agents::Kind::parse(&w.agent).title(), "state": label, "key": key,
        }))
    }).collect();
    v.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1))); // боты первыми
    v.into_iter().map(|x| x.2).collect()
}

/// Текст агенту про доску (одной строкой: перевод строки в поле ввода агента = «отправить»).
fn message(prof: &str, name: &str, note: &str) -> Result<String, String> {
    let j = file(prof, name, EXT)?;
    let png = file(prof, name, "png")?;
    let mut s = format!("Владелец прислал доску «{name}»: {} (JSON: элементы, текст, связи стрелок)", j.display());
    if png.is_file() { s.push_str(&format!(" и {} (картинка)", png.display())); }
    s.push_str(" — посмотри и учти. Ответить можно на самой доске: правь этот .excalidraw (или положи рядом ");
    s.push_str(&format!("{name}.mmd с Mermaid) — страница подхватит."));
    let note: String = note.split_whitespace().collect::<Vec<_>>().join(" ");
    if !note.is_empty() { s.push_str(&format!(" Комментарий владельца: {}", note.chars().take(2000).collect::<String>())); }
    Ok(s)
}

/// Отправить агенту (спит — поднять, дождаться и отправить; в отдельном процессе — сервер не ждёт).
fn send_to(prof: &str, ws: &str, text: &str) -> Result<String, String> {
    let w = reg::load(ws).ok_or(format!("нет пространства «{ws}»"))?;
    if w.profile_name() != prof { return Err(format!("«{ws}» — не из профиля {prof}")); }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let running = tmux::exists(ws);
    // под systemd (nest-boards.service) — в своём scope: сервер выходит по простою, и systemd убил бы
    // вместе с ним и доставку, и tmux-сервер, если пробуждение агента его запустит
    let mut cmd = std::process::Command::new("setsid");
    cmd.arg("-f");
    if std::env::var_os("INVOCATION_ID").is_some() {
        cmd.args(["systemd-run", "--user", "--scope", "--quiet", "--collect", "--"]);
    }
    cmd.arg(exe).args(["board", "deliver", ws, text])
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .status().map_err(|e| e.to_string())?;
    Ok(if running { format!("отправлено «{ws}»") } else { format!("«{ws}» спал — поднимаю и отправлю") })
}

fn deliver(ws: &str, text: &str) -> i32 {
    if !tmux::exists(ws) {
        if let Err(e) = crate::ws::wake(ws) {
            util::fire("notify-send", &["-a", "nest", "Доска не отправлена", &e]);
            return 1;
        }
        // ждём, пока агент поднимется (хук SessionStart пишет файл состояния), потом ещё чуть-чуть
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(90)
            && !state::all().iter().any(|a| a.ws.as_deref() == Some(ws)) {
            std::thread::sleep(Duration::from_secs(1));
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "nest".into());
    match std::process::Command::new(exe).args(["send", ws, text]).status() {
        Ok(s) if s.success() => 0,
        _ => 1,
    }
}

// ---------- HTTP ----------

struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Req {
    fn q(&self, k: &str) -> &str { self.query.get(k).map(String::as_str).unwrap_or("") }
    fn h(&self, k: &str) -> &str { self.headers.get(k).map(String::as_str).unwrap_or("") }
}

struct Resp { code: u16, ctype: &'static str, headers: Vec<(String, String)>, body: Vec<u8> }

fn resp(code: u16, ctype: &'static str, body: impl Into<Vec<u8>>) -> Resp {
    Resp { code, ctype, headers: vec![], body: body.into() }
}
fn jresp(code: u16, v: Value) -> Resp { resp(code, "application/json; charset=utf-8", v.to_string()) }
fn err(code: u16, msg: impl AsRef<str>) -> Resp { jresp(code, json!({ "error": msg.as_ref() })) }

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK", 302 => "Found", 400 => "Bad Request", 403 => "Forbidden", 404 => "Not Found",
        405 => "Method Not Allowed", 409 => "Conflict", 413 => "Payload Too Large", _ => "Error",
    }
}

const CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; \
img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' data: blob:; worker-src 'self' blob:; \
manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

fn read_req(s: &mut TcpStream) -> Result<Req, u16> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") { break i; }
        if buf.len() > MAX_HEAD { return Err(413); }
        let n = s.read(&mut chunk).map_err(|_| 400u16)?;
        if n == 0 { return Err(400); }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = std::str::from_utf8(&buf[..head_end]).map_err(|_| 400u16)?.to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_string();
    let target = first.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') { headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string()); }
    }
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > MAX_BODY { return Err(413); }
    if headers.contains_key("transfer-encoding") { return Err(400); }
    let mut body = buf[head_end + 4..].to_vec();
    if body.len() > len { body.truncate(len); }
    while body.len() < len {
        let n = s.read(&mut chunk).map_err(|_| 400u16)?;
        if n == 0 { return Err(400); }
        body.extend_from_slice(&chunk[..n.min(len - body.len())]);
    }
    let (path, qs) = target.split_once('?').unwrap_or((&target, ""));
    let query = qs.split('&').filter(|x| !x.is_empty())
        .map(|kv| { let (k, v) = kv.split_once('=').unwrap_or((kv, "")); (dec(k), dec(v)) }).collect();
    Ok(Req { method, path: dec(path), query, headers, body })
}

fn write_resp(s: &mut TcpStream, r: Resp, api: bool) {
    let mut h = format!("HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\
        Content-Security-Policy: {CSP}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
        Cross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Resource-Policy: same-origin\r\nX-Frame-Options: DENY\r\n\
        Cache-Control: {}\r\n",
        r.code, reason(r.code), r.ctype, r.body.len(), if api { "no-store" } else { "no-cache" });
    for (k, v) in &r.headers { h.push_str(&format!("{k}: {v}\r\n")); }
    h.push_str("\r\n");
    let _ = s.write_all(h.as_bytes());
    let _ = s.write_all(&r.body);
    let _ = s.flush();
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Cookie входа профиля: nest_board_<порт>_<профиль> (cookie_name("") — общее начало).
fn cookie_name(prof: &str) -> String { format!("nest_board_{}_{prof}", port()) }

fn web_dir() -> PathBuf {
    if let Ok(d) = std::env::var("NEST_BOARDS_WEB") { return PathBuf::from(d); }
    for base in [std::env::var("DELYOS_DATA").ok().map(PathBuf::from), Some(util::home().join(".local/share/delyos")),
                 Some(PathBuf::from("/usr/share/delyos"))].into_iter().flatten() {
        let d = base.join("boards");
        if d.join("index.html").is_file() { return d; }
    }
    PathBuf::from("/usr/share/delyos/boards")
}

fn ctype(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn static_file(rel: &str) -> Resp {
    let rel = if rel.is_empty() || rel.ends_with('/') { format!("{rel}index.html") } else { rel.to_string() };
    let ok = rel.split('/').all(|c| !c.is_empty() && !c.starts_with('.')
        && c.chars().all(|ch| ch.is_ascii_alphanumeric() || "._-+@".contains(ch)));
    if !ok { return err(404, "нет такого файла"); }
    let p = web_dir().join(&rel);
    match fs::symlink_metadata(&p) {
        Ok(m) if m.is_file() => match fs::read(&p) {
            Ok(b) => resp(200, ctype(&p), b),
            Err(_) => err(404, "нет такого файла"),
        },
        _ => err(404, if rel == "index.html" { "страница досок не собрана (sudo install.sh — секция досок)" } else { "нет такого файла" }),
    }
}

fn handle(r: &Req, host_ok: &[String]) -> (Resp, bool) {
    let port = port();
    let host = r.h("host");
    if !host_ok.iter().any(|h| h == host) { return (err(403, "чужой Host"), true); }
    let origin = format!("http://{host}");
    let site = r.h("sec-fetch-site");

    // вход: /o/<профиль>[?b=…] → забрать код входа профиля (его положил nest board), cookie профиля и на страницу
    if let Some(prof) = r.path.strip_prefix("/o/") {
        if r.method != "GET" { return (err(405, "только GET"), true); }
        // окно открыл nest board (адрес из командной строки — Sec-Fetch-Site: none), а не ссылка с чужой страницы
        if !site.is_empty() && site != "none" { return (err(403, "чужой сайт"), true); }
        if !crate::ws::valid_name(prof) || !profile::exists(prof) { return (err(404, "нет такого профиля"), true); }
        if !take_grant(prof) { return (err(403, "код входа истёк или уже использован — открой заново: nest board"), true); }
        let sess = match session(prof) { Ok(t) => t, Err(e) => return (err(500, e), true) };
        let mut loc = format!("/board/?p={}", enc(prof));
        if !r.q("b").is_empty() { loc.push_str(&format!("&b={}", enc(r.q("b")))); }
        let mut x = resp(302, "text/plain; charset=utf-8", "");
        x.headers.push(("Location".into(), loc));
        x.headers.push(("Set-Cookie".into(), format!("{}={sess}; Path=/; HttpOnly; SameSite=Strict", cookie_name(prof))));
        return (x, true);
    }
    // профили, в которые есть вход (у каждого свой cookie и свой секрет)
    let authed: Vec<String> = r.h("cookie").split(';').filter_map(|c| c.trim().split_once('='))
        .filter_map(|(k, v)| {
            let p = k.strip_prefix(&cookie_name(""))?;
            (crate::ws::valid_name(p) && fs::read_to_string(runtime().join(format!("sess-{p}"))).is_ok_and(|t| ct_eq(t.trim(), v)))
                .then(|| p.to_string())
        }).collect();
    if authed.is_empty() {
        return (resp(403, "text/plain; charset=utf-8", "Нет входа: открой доски командой nest board (Win+O → W)."), true);
    }
    if !site.is_empty() && site != "same-origin" && site != "none" { return (err(403, "чужой сайт"), true); }

    if let Some(rel) = r.path.strip_prefix("/board/") {
        if r.method != "GET" { return (err(405, "только GET"), false); }
        return (static_file(rel), false);
    }
    if r.path == "/board" || r.path == "/" {
        let mut x = resp(302, "text/plain; charset=utf-8", "");
        x.headers.push(("Location".into(), "/board/".into()));
        return (x, true);
    }
    let Some(api) = r.path.strip_prefix("/api/") else { return (err(404, "нет такого адреса"), true) };
    if r.h("x-nest") != "1" { return (err(403, "нужен заголовок X-Nest"), true); }
    if r.method == "POST" && r.h("origin") != origin { return (err(403, "чужой Origin"), true); }
    let _ = port;
    // профиль запроса — только тот, в который выдан вход (доска и «→ агенту» — только его пространствам)
    let prof = if r.q("p").is_empty() { profile::DEFAULT } else { r.q("p") };
    if !authed.iter().any(|a| a == prof) { return (err(403, format!("нет входа в профиль «{prof}» — открой его доски: nest board --profile {prof}")), true); }
    (api_call(api, r), true)
}

fn api_call(api: &str, r: &Req) -> Resp {
    let prof = if r.q("p").is_empty() { profile::DEFAULT.to_string() } else { r.q("p").to_string() };
    if !profile::exists(&prof) { return err(404, format!("нет профиля «{prof}»")); }
    let name = r.q("b");
    let post = r.method == "POST";
    match (api, post) {
        ("state", false) => {
            let profs: Vec<Value> = profile::all().iter().map(|p| json!({ "name": p.name, "color": p.color })).collect();
            let boards: Vec<Value> = list(&prof).iter()
                .map(|b| json!({ "name": b.name, "mtime": b.mtime, "png": b.png, "size": b.size })).collect();
            jresp(200, json!({ "profile": prof, "profiles": profs, "boards": boards, "dir": dir(&prof).display().to_string() }))
        }
        ("board", false) => match file(&prof, name, EXT) {
            Ok(p) => match fs::read(&p) {
                Ok(b) => { let mut x = resp(200, "application/json; charset=utf-8", b); x.headers.push(("X-Mtime".into(), mtime(&p))); x }
                Err(_) => err(404, format!("нет доски «{name}»")),
            },
            Err(e) => err(400, e),
        },
        ("board", true) => {
            let p = match file(&prof, name, EXT) { Ok(p) => p, Err(e) => return err(400, e) };
            match serde_json::from_slice::<Value>(&r.body) {
                Ok(v) if v.get("type").and_then(Value::as_str) == Some("excalidraw") => {}
                _ => return err(400, "это не сцена Excalidraw"),
            }
            if let Err(e) = ensure_dir(&prof) { return err(500, e); }
            let cur = mtime(&p);
            // файл поменял кто-то другой (агент) после того, как страница его прочитала: страница сольёт и повторит
            if !cur.is_empty() && cur != r.q("base") { return jresp(409, json!({ "error": "файл изменился", "mtime": cur })); }
            match write_atomic(&p, &r.body) { Ok(()) => jresp(200, json!({ "mtime": mtime(&p) })), Err(e) => err(500, e) }
        }
        ("png", true) => {
            let p = match file(&prof, name, "png") { Ok(p) => p, Err(e) => return err(400, e) };
            if !r.body.starts_with(b"\x89PNG\r\n\x1a\n") { return err(400, "это не PNG"); }
            if !file(&prof, name, EXT).map(|j| j.is_file()).unwrap_or(false) { return err(404, format!("нет доски «{name}»")); }
            match write_atomic(&p, &r.body) { Ok(()) => jresp(200, json!({ "ok": true })), Err(e) => err(500, e) }
        }
        ("poll", false) => {
            let (j, m) = (file(&prof, name, EXT), file(&prof, name, "mmd"));
            let goto_f = runtime().join(format!("goto-{prof}"));
            let goto = fs::read_to_string(&goto_f).ok().map(|s| s.trim().to_string()).filter(|s| valid_name(s));
            if goto.is_some() { let _ = fs::remove_file(&goto_f); }
            jresp(200, json!({
                "mtime": j.map(|p| mtime(&p)).unwrap_or_default(),
                "mmd": m.map(|p| mtime(&p)).unwrap_or_default(),
                "dir": mtime(&dir(&prof)),
                "goto": goto,
            }))
        }
        ("new", true) => match create(&prof, name) {
            Ok(_) => jresp(200, json!({ "ok": true })),
            Err(e) => err(409, e),
        },
        ("rename", true) => match rename(&prof, name, r.q("to")) {
            Ok(()) => jresp(200, json!({ "ok": true })),
            Err(e) => err(409, e),
        },
        ("mmd", false) => match file(&prof, name, "mmd").and_then(|p| fs::read_to_string(&p).map_err(|e| e.to_string())) {
            Ok(t) => resp(200, "text/plain; charset=utf-8", t),
            Err(e) => err(404, e),
        },
        ("mmd-done", true) => match (file(&prof, name, "mmd"), file(&prof, name, "mmd.done")) {
            (Ok(a), Ok(b)) => { let _ = fs::rename(a, b); jresp(200, json!({ "ok": true })) }
            (Err(e), _) | (_, Err(e)) => err(400, e),
        },
        ("agents", false) => jresp(200, json!({ "agents": agents(&prof) })),
        ("send", true) => {
            let note = String::from_utf8_lossy(&r.body).to_string();
            match message(&prof, name, &note).and_then(|m| send_to(&prof, r.q("to"), &m)) {
                Ok(m) => jresp(200, json!({ "ok": true, "msg": m })),
                Err(e) => err(400, e),
            }
        }
        _ => err(404, "нет такого метода"),
    }
}

// ---------- сервер ----------

#[repr(C)]
struct PollFd { fd: i32, events: i16, revents: i16 }
extern "C" { fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32; }

fn listener() -> Result<TcpListener, String> {
    use std::os::unix::io::FromRawFd;
    let pid: i32 = std::env::var("LISTEN_PID").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let fds: i32 = std::env::var("LISTEN_FDS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if pid == unsafe { getpid() } && fds >= 1 {
        for k in ["LISTEN_PID", "LISTEN_FDS", "LISTEN_FDNAMES"] { std::env::remove_var(k); }
        // SAFETY: fd 3 отдал systemd
        let l = unsafe { TcpListener::from_raw_fd(3) };
        let a = l.local_addr().map_err(|e| format!("fd 3: {e}"))?;
        if !a.ip().is_loopback() { return Err(format!("сокет {a} — не 127.0.0.1, отказываюсь")); }
        return Ok(l);
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, port())).map_err(|e| format!("127.0.0.1:{}: {e}", port()))
}

fn serve(idle: u64) -> i32 {
    use std::os::unix::io::AsRawFd;
    let l = match listener() { Ok(l) => l, Err(e) => { eprintln!("nest board: {e}"); return 1; } };
    let port = l.local_addr().map(|a| a.port()).unwrap_or(port());
    let hosts = Arc::new(vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")]);
    let start = Instant::now();
    let active = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(AtomicU64::new(0));
    let fd = l.as_raw_fd();
    loop {
        let mut p = PollFd { fd, events: 1, revents: 0 };
        let n = unsafe { poll(&mut p, 1, 1000) };
        if n <= 0 {
            let quiet = start.elapsed().as_secs().saturating_sub(last.load(Ordering::Relaxed));
            if idle > 0 && active.load(Ordering::Relaxed) == 0 && quiet >= idle { return 0; }
            continue;
        }
        let Ok((mut s, _)) = l.accept() else { continue };
        last.store(start.elapsed().as_secs(), Ordering::Relaxed);
        active.fetch_add(1, Ordering::Relaxed);
        let (act, last2, hosts) = (active.clone(), last.clone(), hosts.clone());
        let spawned = std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
            let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
            if peer_uid(&s) != Some(unsafe { getuid() }) {
                write_resp(&mut s, err(403, "только владелец"), true);
            } else { match read_req(&mut s) {
                Ok(r) => { let (x, api) = handle(&r, &hosts); write_resp(&mut s, x, api); }
                Err(code) => write_resp(&mut s, err(code, "плохой запрос"), true),
            } }
            last2.store(start.elapsed().as_secs(), Ordering::Relaxed);
            act.fetch_sub(1, Ordering::Relaxed);
        });
        if spawned.is_err() { active.fetch_sub(1, Ordering::Relaxed); }
    }
}

// ---------- CLI ----------

pub fn cli(rest: &[&str]) -> i32 {
    let mut prof = profile::current();
    let mut args: Vec<&str> = vec![];
    let mut idle = 120u64;
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            "--profile" if i + 1 < rest.len() => { prof = rest[i + 1].to_string(); i += 2; }
            "--idle" if i + 1 < rest.len() => { idle = rest[i + 1].parse().unwrap_or(120); i += 2; }
            x => { args.push(x); i += 1; }
        }
    }
    let done = |r: Result<String, String>| match r {
        Ok(m) => { if !m.is_empty() { println!("{m}"); } 0 }
        Err(e) => { eprintln!("nest: {e}"); 1 }
    };
    match args.as_slice() {
        ["serve"] => serve(idle),
        ["deliver", ws, text] => deliver(ws, text),
        ["list"] | ["ls"] => {
            if !profile::exists(&prof) { eprintln!("nest: нет профиля «{prof}»"); return 1; }
            println!("доски профиля {prof}: {}", util::tilde(&dir(&prof)));
            for b in list(&prof) {
                let secs = b.mtime.get(..b.mtime.len().saturating_sub(9)).and_then(|s| s.parse().ok()).unwrap_or(0);
                println!("  {:<32} {:>5}  {:>7} КБ{}", b.name, util::age(secs), b.size / 1024, if b.png { "  +png" } else { "" });
            }
            0
        }
        ["dir"] => { println!("{}", dir(&prof).display()); 0 }
        ["new", name] => done(create(&prof, name).map(|p| format!("доска: {}", p.display()))),
        ["mv", from, to] => done(rename(&prof, from, to).map(|_| format!("«{from}» → «{to}»"))),
        ["help"] | ["-h"] | ["--help"] => { help(); 0 }
        [] => opened(open(&prof, "")),
        [name] if !name.starts_with('-') => opened(open(&prof, name)),
        _ => { help(); 2 }
    }
}

/// Итог открытия: из TUI/панели (W) терминала нет — ошибку видно только уведомлением.
fn opened(r: Result<(), String>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("nest: {e}");
            util::fire("notify-send", &["-a", "nest", "Доски не открылись", &e]);
            1
        }
    }
}

fn help() {
    println!("nest board — доски профиля (Excalidraw локально)
  nest board [имя] [--profile П]   открыть (окно Chrome; нет доски — создать)
  nest board list [--profile П]    доски профиля
  nest board new <имя> · mv <старое> <новое> · dir
  nest board serve [--idle с]      сервер на 127.0.0.1:{PORT} (его запускает systemd по сокету)
Папка досок — поле профиля boards (nest profile set П --boards ~/папка).");
}

/// Открыть из TUI/панели: свой процесс в фоне (окно nest может сразу закрыться).
pub fn open_bg(prof: &str) {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "nest".into());
    util::fire("setsid", &["-f", &exe, "board", "--profile", prof]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["план", "Схема сети", "a-b_c.v2", "x"] { assert!(valid_name(ok), "{ok}"); }
        for bad in ["", "../x", "a/b", ".hidden", "a..b", "a\\b", " x", "x ", "a\nb", &"я".repeat(81)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn peer_is_owner() {
        // uid собеседника по loopback — из /proc/net/tcp (агенту ag-* сервер по нему отказывает)
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let _c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        assert_eq!(peer_uid(&s), Some(unsafe { getuid() }));
    }

    #[test]
    fn decode() {
        assert_eq!(dec("%D0%BF%D0%BB+x"), "пл x");
        assert_eq!(dec("100%"), "100%");
        assert_eq!(dec("%2"), "%2");
        assert_eq!(dec(&enc("Схема / сети?&")), "Схема / сети?&");
    }
}
