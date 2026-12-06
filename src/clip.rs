// Буфер обмена агентов изолированных профилей (docs/agent-users.md, «Буфер обмена»). У ag-* нет X (ни DISPLAY,
// ни куки) — так и остаётся. Копирование агент → владелец — OSC 52 через tmux (set-clipboard on, tmux.conf).
// Вставка — ТОЛЬКО картинки: Claude Code на Ctrl+V зовёт `xclip -selection clipboard -o -t TARGETS`, потом
// `… -t image/png` (2.1.332; DISPLAY перед этим не проверяет). Агентам первым в PATH стоит
// /usr/local/lib/nest/agent-bin/xclip (= `nest xclip "$@"`): на TARGETS отвечает «image/png» сам, за картинкой
// идёт в службу nest владельца (сокет профиля). Служба отдаёт PNG, только если в буфере владельца есть image/png,
// в фокусе i3 — окно nest ИМЕННО этого пространства (пространство — по дереву процессов клиента до панели tmux)
// и не чаще раза в секунду; каждую выдачу — уведомлением. Текст не отдаётся никогда (обёртка его не просит,
// служба читает только image/png). Codex читает буфер сам (arboard/x11rb) — у изолированных не работает.
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const MAX: usize = 20 << 20;
const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Запрос к службе (argv) — его перехватывает iso::handle, в nest как команда не уходит.
pub const REQ: &str = "clip-png";

#[derive(Debug, PartialEq)]
pub enum Want { Targets, Png }

/// Ровно те вызовы, которыми Claude Code читает картинку: выделение clipboard (явно), -o, -t TARGETS|image/png.
pub fn want(args: &[&str]) -> Option<Want> {
    let (mut sel, mut out, mut t) = (false, false, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "-selection" | "-sel" => sel = *it.next()? == "clipboard",
            "-o" | "-out" => out = true,
            "-t" | "-target" => t = Some(*it.next()?),
            _ => return None,
        }
    }
    match (sel && out, t) {
        (true, Some("TARGETS")) => Some(Want::Targets),
        (true, Some("image/png")) => Some(Want::Png),
        _ => None,
    }
}

/// `nest xclip …` (обёртка agent-bin/xclip). p — профиль клиента (None — не ag-*: ничего). Не тот вызов — код 1.
pub fn wrapper(p: Option<String>, args: &[String]) -> i32 {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match want(&a) {
        Some(Want::Targets) => { println!("TARGETS\nimage/png"); 0 }
        Some(Want::Png) => match p.and_then(|p| ask(&p)) {
            Some(b) => { let mut o = std::io::stdout(); if o.write_all(&b).and_then(|_| o.flush()).is_ok() { 0 } else { 1 } }
            None => 1, // «картинки нет» — Claude напишет «no image in clipboard»
        },
        None => { eprintln!("xclip (nest): у агентов изолированного профиля — только вставка картинки"); 1 }
    }
}

fn ask(p: &str) -> Option<Vec<u8>> {
    let mut s = std::os::unix::net::UnixStream::connect(crate::iso::run_dir().join(format!("{p}.sock"))).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(30))).ok()?;
    s.write_all(serde_json::json!({"argv": [REQ]}).to_string().as_bytes()).ok()?;
    s.shutdown(std::net::Shutdown::Write).ok()?;
    let mut b = Vec::new();
    s.take(MAX as u64 + 1).read_to_end(&mut b).ok()?;
    png_ok(&b).then_some(b)
}

pub fn png_ok(b: &[u8]) -> bool {
    b.len() <= MAX && b.starts_with(SIG)
}

// ---------- служба (от владельца) ----------

/// Картинка для клиента pid профиля p или None («картинки нет» — без объяснений агенту).
pub fn give(p: &str, pid: u32) -> Option<Vec<u8>> {
    if !rate_ok(p, Instant::now()) { return None; }
    let panes = crate::tmux::run(&["list-panes", "-a", "-F", "#{pane_pid}\t#{session_name}"]).unwrap_or_default();
    let name = space_of(pid, &panes, crate::iso::parent_of)?;
    if crate::reg::load(&name)?.profile_name() != p { return None; }
    let x = xenv();
    let tree = run(Command::new("i3-msg").args(["-t", "get_tree"]).envs(x.clone()), 1 << 24)?;
    if !focused_is(&serde_json::from_slice(&tree).ok()?, &name) { return None; }
    let t = run(Command::new("timeout").args(["3", "xclip", "-selection", "clipboard", "-o", "-t", "TARGETS"]).envs(x.clone()), 1 << 16)?;
    if !String::from_utf8_lossy(&t).lines().any(|l| l.trim() == "image/png") { return None; }
    let b = run(Command::new("timeout").args(["10", "xclip", "-selection", "clipboard", "-o", "-t", "image/png"]).envs(x), MAX)?;
    if !png_ok(&b) { return None; }
    // уведомления nest ограничены частотой (util::notify_ok): не уведомили — не отдаём
    let mut n = crate::util::notify_cmd(&["-a", "nest", "-i", "edit-paste", "nest",
                                          &format!("{name}: картинка из буфера ({} КБ)", b.len().div_ceil(1024))])?;
    n.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    Some(b)
}

/// Не чаще раза в секунду на профиль.
fn rate_ok(p: &str, now: Instant) -> bool {
    static LAST: std::sync::Mutex<Vec<(String, Instant)>> = std::sync::Mutex::new(Vec::new());
    let mut l = LAST.lock().unwrap_or_else(|e| e.into_inner());
    match l.iter_mut().find(|(x, _)| x == p) {
        Some((_, t)) if now.duration_since(*t) < Duration::from_secs(1) => false,
        Some((_, t)) => { *t = now; true }
        None => { l.push((p.into(), now)); true }
    }
}

/// Пространство клиента: первый предок pid, который — панель tmux nest («pid\tсессия» на строку).
fn space_of(pid: u32, panes: &str, parent: impl Fn(u32) -> u32) -> Option<String> {
    let mut cur = pid;
    for _ in 0..64 {
        if cur <= 1 { return None; }
        if let Some((_, s)) = panes.lines().filter_map(|l| l.split_once('\t')).find(|(p, _)| p.parse() == Ok(cur)) {
            return Some(s.to_string());
        }
        cur = parent(cur);
    }
    None
}

/// В фокусе i3 — окно nest этого пространства (ws::open: класс nest-ws, заголовок «nest: <имя>»).
fn focused_is(tree: &serde_json::Value, name: &str) -> bool {
    fn find(n: &serde_json::Value) -> Option<&serde_json::Value> {
        if n["focused"].as_bool() == Some(true) { return Some(n); }
        ["nodes", "floating_nodes"].iter().flat_map(|k| n[k].as_array().into_iter().flatten()).find_map(find)
    }
    find(tree).is_some_and(|n| n["window_properties"]["class"] == "nest-ws" && n["name"] == format!("nest: {name}").as_str())
}

/// DISPLAY и XAUTHORITY: служба стартует до входа в X — тогда берём из окружения systemd --user
/// (его наполняет Xsession: 95dbus_update-activation-env).
fn xenv() -> Vec<(String, String)> {
    if let Ok(d) = std::env::var("DISPLAY") {
        return [("DISPLAY".to_string(), d)].into_iter().chain(std::env::var("XAUTHORITY").ok().map(|a| ("XAUTHORITY".into(), a))).collect();
    }
    let o = Command::new("systemctl").args(["--user", "show-environment"]).stderr(Stdio::null()).output().ok();
    String::from_utf8_lossy(&o.map(|o| o.stdout).unwrap_or_default()).lines()
        .filter_map(|l| l.split_once('=')).filter(|(k, _)| matches!(*k, "DISPLAY" | "XAUTHORITY"))
        .map(|(k, v)| (k.into(), v.into())).collect()
}

/// stdout команды (успех, не больше max байт — больше: None).
fn run(c: &mut Command, max: usize) -> Option<Vec<u8>> {
    let mut ch = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut b = Vec::new();
    let _ = ch.stdout.take()?.take(max as u64 + 1).read_to_end(&mut b);
    if b.len() > max { let _ = ch.kill(); let _ = ch.wait(); return None; }
    ch.wait().ok()?.success().then_some(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn args() {
        let w = |s: &str| want(&s.split(' ').collect::<Vec<_>>());
        assert_eq!(w("-selection clipboard -o -t TARGETS"), Some(Want::Targets));
        assert_eq!(w("-selection clipboard -o -t image/png"), Some(Want::Png));
        assert_eq!(w("-t image/png -o -sel clipboard"), Some(Want::Png));
        for bad in ["-selection clipboard -o",                  // текст (запасной путь Claude)
                    "-selection clipboard -o -t UTF8_STRING", "-selection clipboard -o -t text/plain",
                    "-selection clipboard -o -t image/jpeg", "-selection primary -o -t image/png",
                    "-o -t image/png",                           // по умолчанию primary
                    "-selection clipboard -t image/png",         // без -o — запись (-i)
                    "-selection clipboard -i -t image/png", "-selection clipboard", "-selection clipboard -o -t",
                    "-selection clipboard -o -t image/png /etc/passwd", "-selection clipboard -o -t image/png -d :0"] {
            assert_eq!(w(bad), None, "{bad}");
        }
    }

    #[test]
    fn png_only() {
        assert!(png_ok(b"\x89PNG\r\n\x1a\nxxxx"));
        assert!(!png_ok(b"hello"));
        assert!(!png_ok(b""));
        let mut big = SIG.to_vec();
        big.resize(MAX + 1, 0);
        assert!(!png_ok(&big));
    }

    #[test]
    fn space_by_tree() {
        let panes = "100\tmine\n200\tother\n";
        let parent = |p: u32| match p { 500 => 400, 400 => 100, 600 => 1, 700 => 700, _ => 0 };
        assert_eq!(space_of(500, panes, parent).as_deref(), Some("mine"));
        assert_eq!(space_of(600, panes, parent), None); // не под панелью (systemd-run --user …)
        assert_eq!(space_of(700, panes, parent), None); // петля — не виснет
    }

    #[test]
    fn focus() {
        let win = |class: &str, title: &str, f: bool| json!({"focused": f, "name": title, "window_properties": {"class": class}});
        let tree = |w| json!({"focused": false, "nodes": [{"nodes": [win("Alacritty", "nest: mine", false)], "floating_nodes": [w]}]});
        assert!(focused_is(&tree(win("nest-ws", "nest: mine", true)), "mine"));
        assert!(!focused_is(&tree(win("nest-ws", "nest: mine", false)), "mine"));    // не в фокусе
        assert!(!focused_is(&tree(win("nest-ws", "nest: other", true)), "mine"));    // окно другого пространства
        assert!(!focused_is(&tree(win("nest-ws", "nest: mine@pc", true)), "mine"));  // другая машина
        assert!(!focused_is(&tree(win("Alacritty", "nest: mine", true)), "mine"));   // чужой класс
    }

    #[test]
    fn rate() {
        let t = Instant::now();
        assert!(rate_ok("rt-a", t));
        assert!(!rate_ok("rt-a", t + Duration::from_millis(500)));
        assert!(rate_ok("rt-b", t + Duration::from_millis(500)));
        assert!(rate_ok("rt-a", t + Duration::from_millis(1100)));
    }
}
