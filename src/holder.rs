// Держатель агента: `nest pty-hold` владеет PTY и процессом агента, ведёт его экран (vt100) и слушает сокет
// <runtime>/<NAME>-pty/<ws>.sock (протокол — holdproto.rs). Живёт отдельно от tmux и nest: смерть tmux-сервера,
// выход nest и замена бинарника агента не трогают. tmux остаётся только видом: панель с `nest attach <ws>`.
// Здесь же клиентские функции (alive, status, screen, input, kill, list, attach) — ими пользуется pty.rs.
use crate::holdproto::{self as hp, Kind};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub struct Status {
    pub pid: u32,
    pub started: u64,
    pub dir: String,
    pub cols: u16,
    pub rows: u16,
    pub clients: u32,
    pub activity: u64,
    pub fg: String,
}

// ---------- клиент ----------

/// Соединение с держателем после Hello/HelloOk; None — держателя нет или он не ответил за 500 мс.
fn connect(ws: &str) -> Option<UnixStream> {
    let mut s = UnixStream::connect(hp::sock_path(ws)).ok()?;
    let t = Some(Duration::from_millis(500));
    s.set_read_timeout(t).ok()?;
    s.set_write_timeout(t).ok()?;
    hp::write_frame(&mut s, Kind::Hello, json!({ "v": hp::VERSION }).to_string().as_bytes()).ok()?;
    match hp::read_frame(&mut s).ok()? {
        (k, _) if k == Kind::HelloOk as u8 => Some(s),
        _ => None,
    }
}

fn ask(ws: &str, kind: Kind, want: Kind) -> Option<Vec<u8>> {
    let mut s = connect(ws)?;
    s.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    hp::write_frame(&mut s, kind, b"").ok()?;
    hp::read_frame(&mut s).ok().filter(|(k, _)| *k == want as u8).map(|(_, p)| p)
}

pub fn alive(ws: &str) -> bool {
    connect(ws).is_some()
}

pub fn status(ws: &str) -> Option<Status> {
    let v: Value = serde_json::from_slice(&ask(ws, Kind::Status, Kind::StatusJson)?).ok()?;
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    Some(Status {
        pid: n("pid") as u32, started: n("started"), dir: s("dir"), cols: n("cols") as u16, rows: n("rows") as u16,
        clients: n("clients") as u32, activity: n("activity"), fg: s("fg"),
    })
}

/// Видимый экран без цветов, строки через \n (как `tmux capture-pane -p`).
pub fn screen(ws: &str) -> Option<String> {
    ask(ws, Kind::Screen, Kind::ScreenText).map(|p| String::from_utf8_lossy(&p).into_owned())
}

/// Байты в PTY агента. Возвращается, когда держатель их записал (он закрывает соединение после нашего).
pub fn input(ws: &str, bytes: &[u8]) -> Result<(), String> {
    let mut s = connect(ws).ok_or_else(|| format!("«{ws}»: держателя нет"))?;
    hp::write_frame(&mut s, Kind::Input, bytes).map_err(|e| e.to_string())?;
    let _ = s.shutdown(std::net::Shutdown::Write);
    let _ = s.read_to_end(&mut vec![]);
    Ok(())
}

/// Закрыть агента: держатель шлёт SIGHUP его группе, через 3 с SIGKILL, и выходит. Ждём, пока уйдёт сокет.
pub fn kill(ws: &str) {
    let Some(mut s) = connect(ws) else { return };
    let _ = hp::write_frame(&mut s, Kind::Kill, b"");
    let end = Instant::now() + Duration::from_secs(5);
    while hp::sock_path(ws).exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Имена живых держателей; сокеты, к которым не подключиться, — удалить (держатель умер, не убрав за собой).
pub fn list() -> Vec<String> {
    let mut out = vec![];
    for e in std::fs::read_dir(hp::sock_dir()).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(ws) = name.strip_suffix(".sock") else { continue };
        if UnixStream::connect(e.path()).is_err() {
            let _ = std::fs::remove_file(e.path());
        } else if alive(ws) {
            out.push(ws.to_string());
        }
    }
    out.sort();
    out
}

#[derive(Debug, PartialEq)]
pub enum Relay {
    Detached,         // Ctrl+\ или конец ввода — агент живёт
    Exit(Option<i32>), // агент закрылся
    Lost,             // держатель пропал
}

/// Ctrl+\ — отключиться: байт 0x1c, а в режиме клавиатуры kitty (его включает Claude Code) — CSI 92;5u.
fn detach_at(b: &[u8]) -> Option<usize> {
    const KITTY: &[u8] = b"\x1b[92;5u";
    let a = b.iter().position(|&c| c == 0x1c);
    let k = b.windows(KITTY.len()).position(|w| w == KITTY);
    a.into_iter().chain(k).min()
}

/// Подключить ввод/вывод к агенту: снимок экрана, потом поток. size() — размер терминала (cols, rows): при старте
/// и при изменении (опрос раз в 250 мс) уходит держателю. Вынесено из attach, чтобы проверять без терминала.
pub fn relay(ws: &str, mut input: impl Read + Send + 'static, out: &mut impl Write,
             size: impl Fn() -> Option<(u16, u16)> + Send + 'static) -> Relay {
    let Some(mut s) = connect(ws) else { return Relay::Lost };
    if hp::write_frame(&mut s, Kind::Attach, b"").is_err() || s.set_read_timeout(None).is_err() { return Relay::Lost; }
    let Ok(w) = s.try_clone() else { return Relay::Lost };
    let w = Arc::new(Mutex::new(w));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // первый кадр — снимок экрана; до него ввод не читаем: конец ввода не должен его опередить
    match hp::read_frame(&mut s) {
        Ok((k, p)) if k == Kind::Output as u8 => { let _ = out.write_all(&p).and_then(|_| out.flush()); }
        _ => return Relay::Lost,
    }
    let (w2, d2) = (w.clone(), done.clone());
    std::thread::spawn(move || {
        let mut last = None;
        while !d2.load(std::sync::atomic::Ordering::Relaxed) {
            let now = size();
            if now.is_some() && now != last {
                let (cols, rows) = now.unwrap();
                let v = json!({ "cols": cols, "rows": rows }).to_string();
                if hp::write_frame(&mut *lk(&w2), Kind::Resize, v.as_bytes()).is_err() { break; }
                last = now;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    });
    let (w3, d3) = (w.clone(), done.clone());
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            let n = match input.read(&mut buf) {
                Ok(0) | Err(_) => 0,
                Ok(n) => n,
            };
            let cut = detach_at(&buf[..n]);
            let send = &buf[..cut.unwrap_or(n)];
            if !send.is_empty() && hp::write_frame(&mut *lk(&w3), Kind::Input, send).is_err() { break; }
            if n == 0 || cut.is_some() {
                d3.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = lk(&w3).shutdown(std::net::Shutdown::Both); // разбудить чтение ниже
                break;
            }
        }
    });
    let r = loop {
        match hp::read_frame(&mut s) {
            Ok((k, p)) if k == Kind::Output as u8 => { let _ = out.write_all(&p).and_then(|_| out.flush()); }
            Ok((k, p)) if k == Kind::Exit as u8 => {
                let v: Value = serde_json::from_slice(&p).unwrap_or_default();
                break Relay::Exit(v["code"].as_i64().map(|c| c as i32));
            }
            Ok(_) => {}
            Err(_) if done.load(std::sync::atomic::Ordering::Relaxed) => break Relay::Detached,
            Err(_) => break Relay::Lost,
        }
    };
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    r
}

/// Режимы, которые агент мог включить в терминале (мышь, вставка, kitty-клавиатура, альтернативный экран), —
/// вернуть при отключении, иначе оболочка после attach получала бы мусор вместо клавиш.
const RESET: &str = "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1004l\x1b[<u\x1b[?1049l\x1b[?25h\x1b[0m";

/// `nest attach <ws>` к держателю: терминал в raw-режиме, Ctrl+\ — отключиться (агент живёт).
pub fn attach(ws: &str) -> i32 {
    use ratatui::crossterm::terminal;
    struct Raw;
    impl Drop for Raw {
        fn drop(&mut self) { let _ = terminal::disable_raw_mode(); }
    }
    if let Err(e) = terminal::enable_raw_mode() {
        eprintln!("{}: attach: {e}", crate::util::NAME);
        return 1;
    }
    let raw = Raw;
    let r = relay(ws, std::io::stdin(), &mut std::io::stdout(), || terminal::size().ok());
    drop(raw);
    let (msg, code) = match r {
        Relay::Detached => ("отключено — агент работает", 0),
        Relay::Exit(_) => ("агент закрылся", 0),
        Relay::Lost => ("держатель не отвечает", 1),
    };
    print!("{RESET}\r\n{}: {msg}\r\n", crate::util::NAME);
    let _ = std::io::stdout().flush();
    code
}

/// Запустить держателя отдельным процессом: своя сессия (setsid -f), под systemd — свой scope, чтобы
/// остановка юнита запустившего (таймер бота, служба досок) не убила агента (как ws::spawn_pending).
/// Окружение — наше + env + WS_VAR; ждёт до 3 с живого сокета. Размер — 200×50, как у tmux-сессий.
pub fn spawn(ws: &str, dir: &str, cmd: &str, env: &[(String, String)]) -> Result<(), String> {
    if alive(ws) {
        return Err(format!("«{ws}» уже работает"));
    }
    let d = hp::sock_dir();
    mkdir_private(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    let log = d.join(format!("{ws}.log"));
    let err = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    let mut c = Command::new("setsid");
    c.arg("-f");
    let rt = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    if !rt.is_empty() && std::path::Path::new(&rt).join("systemd/private").exists() {
        c.args(["systemd-run", "--user", "--scope", "--quiet", "--collect", "--"]);
    }
    c.arg(crate::util::nest_bin()).args(["pty-hold", ws, dir, "200", "50", "--", cmd])
        .envs(env.iter().map(|(k, v)| (k, v))).env(crate::util::WS_VAR, ws).current_dir("/")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(err);
    c.status().map_err(|e| format!("setsid: {e}"))?;
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if alive(ws) { return Ok(()); }
        std::thread::sleep(Duration::from_millis(30));
    }
    let why = std::fs::read_to_string(&log).unwrap_or_default();
    Err(format!("держатель «{ws}» не запустился: {}", why.trim()))
}

fn mkdir_private(d: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(d)?;
    std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))
}

// ---------- сервер (nest pty-hold) ----------

struct Hold {
    parser: vt100::Parser,
    clients: Vec<(u64, UnixStream)>, // подключённые `nest attach`: им идёт вывод PTY
    activity: u64,
    cols: u16,
    rows: u16,
}

struct Shared {
    hold: Mutex<Hold>,
    master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    pid: u32,
    started: u64,
    dir: String,
}

/// Замок без «отравления»: паника одного потока не должна ронять держатель с живым агентом.
fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `nest pty-hold <ws> <dir> <cols> <rows> -- <cmd>`: код выхода процесса.
pub fn serve(ws: &str, dir: &str, cols: u16, rows: u16, cmd: &str) -> i32 {
    match serve_inner(ws, dir, cols.max(2), rows.max(2), cmd) {
        Ok(()) => 0,
        Err(e) => { eprintln!("{}: pty-hold {ws}: {e}", crate::util::NAME); 1 }
    }
}

fn serve_inner(ws: &str, dir: &str, cols: u16, rows: u16, cmd: &str) -> Result<(), String> {
    use portable_pty::{CommandBuilder, PtySize};
    let d = hp::sock_dir();
    mkdir_private(&d).map_err(|e| e.to_string())?;
    // одна копия на пространство: замок держится всю жизнь процесса (файл остаётся — так надёжнее, чем удалять)
    let lock = std::fs::File::create(d.join(format!("{ws}.lock"))).map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        return Err(format!("«{ws}» уже работает"));
    }
    let sock = hp::sock_path(ws);
    let _ = std::fs::remove_file(&sock); // мёртвый сокет или мусор: живой держатель держал бы замок
    let listener = UnixListener::bind(&sock).map_err(|e| e.to_string())?;

    let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
    let pair = portable_pty::native_pty_system().openpty(size).map_err(|e| e.to_string())?;
    let mut cb = CommandBuilder::new("sh");
    cb.args(["-c", cmd]);
    // папка агента ag-* владельцу может быть закрыта — туда переходит сама обёртка iso::wrap
    if std::fs::read_dir(dir).is_ok() { cb.cwd(dir); }
    cb.env("TERM", "xterm-256color");
    for k in ["TMUX", "TMUX_PANE"] { cb.env_remove(k); }
    let mut child = pair.slave.spawn_command(cb).map_err(|e| e.to_string())?;
    drop(pair.slave); // иначе чтение PTY не увидит конца, когда агент выйдет
    let pid = child.process_id().unwrap_or(0);
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let sh = Arc::new(Shared {
        hold: Mutex::new(Hold { parser: vt100::Parser::new(rows, cols, 2000), clients: vec![], activity: crate::util::now(), cols, rows }),
        master: Mutex::new(pair.master), writer: Mutex::new(writer), pid, started: crate::util::now(), dir: dir.to_string(),
    });

    // вывод агента → экран и подключённые клиенты; клиент, который не принял за 2 с, отключается
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let s2 = sh.clone();
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            let mut h = lk(&s2.hold);
            h.parser.process(&buf[..n]);
            h.activity = crate::util::now();
            h.clients.retain_mut(|(_, c)| hp::write_frame(c, Kind::Output, &buf[..n]).is_ok());
        }
        let _ = done_tx.send(());
    });

    let s3 = sh.clone();
    std::thread::spawn(move || {
        for (id, c) in listener.incoming().flatten().enumerate() {
            let s = s3.clone();
            std::thread::spawn(move || conn(&s, c, id as u64));
        }
    });

    let code = child.wait().ok().map(|s| s.exit_code() as i32);
    let _ = done_rx.recv_timeout(Duration::from_millis(500)); // дочитать последний вывод
    let _ = std::fs::remove_file(&sock);
    let exit = json!({ "code": code }).to_string();
    for (_, c) in lk(&sh.hold).clients.iter_mut() {
        let _ = hp::write_frame(c, Kind::Exit, exit.as_bytes());
    }
    Ok(())
}

/// Одно соединение клиента: кадры по очереди, до конца потока.
fn conn(sh: &Shared, mut s: UnixStream, id: u64) {
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
    while let Ok((k, p)) = hp::read_frame(&mut s) {
        let ok = match k {
            k if k == Kind::Hello as u8 => {
                let v = json!({ "v": hp::VERSION, "pid": sh.pid, "started": sh.started });
                hp::write_frame(&mut s, Kind::HelloOk, v.to_string().as_bytes()).is_ok()
            }
            k if k == Kind::Input as u8 => {
                let mut w = lk(&sh.writer);
                w.write_all(&p).and_then(|_| w.flush()).is_ok()
            }
            k if k == Kind::Resize as u8 => {
                let v: Value = serde_json::from_slice(&p).unwrap_or_default();
                let dim = |k: &str| v[k].as_u64().map(|n| n.clamp(2, 1000) as u16);
                if let (Some(cols), Some(rows)) = (dim("cols"), dim("rows")) {
                    let _ = lk(&sh.master).resize(portable_pty::PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
                    let mut h = lk(&sh.hold);
                    h.parser.set_size(rows, cols);
                    (h.cols, h.rows) = (cols, rows);
                }
                true
            }
            k if k == Kind::Screen as u8 => {
                let text = lk(&sh.hold).parser.screen().contents();
                hp::write_frame(&mut s, Kind::ScreenText, text.as_bytes()).is_ok()
            }
            k if k == Kind::Status as u8 => {
                let fg = lk(&sh.master).process_group_leader()
                    .and_then(|p| crate::procinfo::comm(p as u32)).unwrap_or_default();
                let h = lk(&sh.hold);
                let v = json!({ "pid": sh.pid, "started": sh.started, "dir": sh.dir, "cols": h.cols, "rows": h.rows,
                    "clients": h.clients.len(), "activity": h.activity, "fg": fg });
                drop(h);
                hp::write_frame(&mut s, Kind::StatusJson, v.to_string().as_bytes()).is_ok()
            }
            k if k == Kind::Attach as u8 => {
                // снимок экрана и запись в клиенты — под одним замком: между ними вывод не потеряется
                let mut h = lk(&sh.hold);
                let snap = h.parser.screen().state_formatted();
                match s.try_clone() {
                    Ok(c) if hp::write_frame(&mut s, Kind::Output, &snap).is_ok() => { h.clients.push((id, c)); true }
                    _ => false,
                }
            }
            k if k == Kind::Kill as u8 => { hangup(sh); true }
            _ => hp::write_frame(&mut s, Kind::Error, json!({ "error": "неизвестный кадр" }).to_string().as_bytes()).is_ok(),
        };
        if !ok { break; }
    }
    lk(&sh.hold).clients.retain(|(i, _)| *i != id);
}

/// SIGHUP группе агента (и группе переднего плана PTY, если она другая), через 3 с — SIGKILL им же.
/// Держатель выйдет сам, когда агент завершится (child.wait в serve_inner).
fn hangup(sh: &Shared) {
    let mut groups = vec![sh.pid];
    if let Some(fg) = lk(&sh.master).process_group_leader() {
        if fg as u32 != sh.pid && fg > 0 { groups.push(fg as u32); }
    }
    let sig = |s: &str, g: &[u32]| {
        for p in g.iter().filter(|p| **p > 1) {
            let _ = Command::new("kill").args(["-s", s, "--", &format!("-{p}")])
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    };
    sig("HUP", &groups);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        sig("KILL", &groups);
    });
}
