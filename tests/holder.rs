// Держатель агента (`nest pty-hold`, holder.rs) на живых процессах: свой XDG_RUNTIME_DIR и данные во временной
// папке, NEST_BIN — эта сборка (не установленный /usr/local/bin/nest). Имена пространств у тестов разные —
// тесты идут параллельно в одной папке сокетов.
use nest::holder;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn setup() -> PathBuf {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // перезапущенный тестом бинарник (survives_launcher_group_kill) берёт папку родителя
    let inherited = std::env::var_os("HOLDER_TEST_ROOT").map(PathBuf::from);
    let t = inherited.clone().unwrap_or_else(|| std::env::temp_dir().join(format!("nest-holder-test-{}", std::process::id())));
    ONCE.call_once(|| {
        if inherited.is_none() { let _ = std::fs::remove_dir_all(&t); }
        std::env::set_var("HOLDER_TEST_ROOT", &t);
        for d in ["run", "home", "data", "state", "conf"] {
            std::fs::create_dir_all(t.join(d)).unwrap();
        }
        std::env::set_var("XDG_RUNTIME_DIR", t.join("run"));
        std::env::set_var("HOME", t.join("home"));
        std::env::set_var("XDG_DATA_HOME", t.join("data"));
        std::env::set_var("XDG_STATE_HOME", t.join("state"));
        std::env::set_var("XDG_CONFIG_HOME", t.join("conf"));
        std::env::set_var("NEST_BIN", env!("CARGO_BIN_EXE_nestra"));
    });
    t
}

/// Ждать условие до `secs` секунд.
fn wait(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() { return true; }
        std::thread::sleep(Duration::from_millis(50));
    }
    f()
}

fn screen_has(ws: &str, s: &str, secs: u64) -> bool {
    wait(secs, || holder::screen(ws).is_some_and(|x| x.contains(s)))
}

fn start(ws: &str, cmd: &str) -> PathBuf {
    let t = setup();
    holder::spawn(ws, t.to_str().unwrap(), cmd, &[]).unwrap();
    t
}

fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn screen_shows_output() {
    start("t1", "echo hello-holder; sleep 30");
    assert!(screen_has("t1", "hello-holder", 3), "{:?}", holder::screen("t1"));
    let s = holder::status("t1").unwrap();
    assert_eq!((s.cols, s.rows), (200, 50));
    assert!(pid_alive(s.pid));
    holder::kill("t1");
}

#[test]
fn input_reaches_agent() {
    start("t2", "cat");
    holder::input("t2", b"ping\r").unwrap();
    assert!(wait(3, || holder::screen("t2").is_some_and(|x| x.matches("ping").count() == 2)), "{:?}", holder::screen("t2"));
    holder::kill("t2");
}

#[test]
fn ws_var_set() {
    // WS_VAR сборки (NEST_WS/NESTRA_WS); другая переменная может прийти снаружи — из агента, где идут тесты
    start("t3", &format!("echo \"ws=${}\"; sleep 30", nest::util::WS_VAR));
    assert!(screen_has("t3", "ws=t3", 3), "{:?}", holder::screen("t3"));
    holder::kill("t3");
}

#[test]
fn kill_stops_agent() {
    start("t4", "sleep 30");
    let pid = holder::status("t4").unwrap().pid;
    holder::kill("t4");
    assert!(wait(5, || !holder::alive("t4") && !nest::holdproto::sock_path("t4").exists() && !pid_alive(pid)));
}

#[test]
fn child_exit_ends_holder() {
    let t = setup();
    // агент выходит сразу: spawn может и не застать сокет — важно, что держатель за собой убрал
    let _ = holder::spawn("t7", t.to_str().unwrap(), "true", &[]);
    assert!(wait(3, || !nest::holdproto::sock_path("t7").exists()));
    assert!(!holder::list().contains(&"t7".to_string()));
}

#[test]
fn second_spawn_refused() {
    let t = start("t5", "sleep 30");
    let pid = holder::status("t5").unwrap().pid;
    let e = holder::spawn("t5", t.to_str().unwrap(), "sleep 30", &[]).unwrap_err();
    assert!(e.contains("уже работает"), "{e}");
    assert_eq!(holder::status("t5").unwrap().pid, pid);
    holder::kill("t5");
}

#[test]
fn stale_socket_replaced() {
    let t = setup();
    std::fs::create_dir_all(nest::holdproto::sock_dir()).unwrap();
    std::fs::write(nest::holdproto::sock_path("t6"), "мусор").unwrap();
    holder::spawn("t6", t.to_str().unwrap(), "sleep 30", &[]).unwrap();
    assert!(holder::alive("t6"));
    assert!(holder::list().contains(&"t6".to_string()));
    holder::kill("t6");
}

#[test]
fn garbage_output() {
    // после мусора терминал бывает в открытой OSC-строке или в DEC-графике (как и настоящий) — CAN и сброс RIS,
    // иначе END-MARK не виден текстом; проверяем держатель, а не исход случайных байтов
    start("t8", "head -c 2000000 /dev/urandom; printf '\\030\\033c'; echo END-MARK; sleep 30");
    assert!(screen_has("t8", "END-MARK", 10), "{:?}", holder::screen("t8"));
    assert!(holder::alive("t8"));
    holder::kill("t8");
}

/// Запускающий (таймер бота, служба) умирает вместе со своей группой процессов — держатель живёт.
/// Запускающий — этот же тестовый бинарник, перезапущенный в своей группе (HOLDER_TEST_LAUNCH).
#[test]
fn survives_launcher_group_kill() {
    let t = setup();
    if std::env::var("HOLDER_TEST_LAUNCH").is_ok() {
        holder::spawn("t9", t.to_str().unwrap(), "sleep 30", &[]).unwrap();
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    use std::os::unix::process::CommandExt;
    let mut ch = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "survives_launcher_group_kill", "--nocapture"])
        .env("HOLDER_TEST_LAUNCH", "1").process_group(0)
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .spawn().unwrap();
    assert!(wait(5, || holder::alive("t9")));
    let pg = ch.id();
    std::process::Command::new("kill").args(["-TERM", "--", &format!("-{pg}")]).status().unwrap();
    let _ = ch.wait();
    std::thread::sleep(Duration::from_millis(300));
    assert!(holder::alive("t9"));
    holder::kill("t9");
}

fn relay_out(ws: &str, input: &'static [u8]) -> (holder::Relay, String) {
    let mut out = vec![];
    let r = holder::relay(ws, input, &mut out, || None);
    (r, String::from_utf8_lossy(&out).into_owned())
}

#[test]
fn attach_replays_screen() {
    start("a1", "echo before; cat");
    assert!(screen_has("a1", "before", 3));
    let (r, out) = relay_out("a1", b"");
    assert_eq!(r, holder::Relay::Detached);
    assert!(out.contains("before"), "{out:?}");
    holder::kill("a1");
}

/// Клиент оборвался (ssh упал, kill -9): держатель и агент живут, следующий attach видит экран.
#[test]
fn client_drop_keeps_agent() {
    use nest::holdproto::{read_frame, sock_path, write_frame, Kind};
    start("a2", "echo before; cat");
    assert!(screen_has("a2", "before", 3));
    {
        let mut s = std::os::unix::net::UnixStream::connect(sock_path("a2")).unwrap();
        write_frame(&mut s, Kind::Hello, b"{\"v\":1}").unwrap();
        read_frame(&mut s).unwrap();
        write_frame(&mut s, Kind::Attach, b"").unwrap();
        assert_eq!(read_frame(&mut s).unwrap().0, Kind::Output as u8);
    } // соединение закрыто без Kill
    holder::input("a2", b"x\r").unwrap(); // вывод пойдёт и в закрытый сокет — держатель не должен упасть
    assert!(holder::alive("a2"));
    let (_, out) = relay_out("a2", b"");
    assert!(out.contains("before"), "{out:?}");
    holder::kill("a2");
}

#[test]
fn detach_key() {
    start("a3", "cat");
    let (r, _) = relay_out("a3", b"abc\x1c");
    assert_eq!(r, holder::Relay::Detached);
    assert!(holder::alive("a3"));
    assert!(screen_has("a3", "abc", 3), "{:?}", holder::screen("a3"));
    // то же в режиме клавиатуры kitty (Claude Code его включает): Ctrl+\ = CSI 92;5u
    let (r, _) = relay_out("a3", b"\x1b[92;5u");
    assert_eq!(r, holder::Relay::Detached);
    assert!(holder::alive("a3"));
    holder::kill("a3");
}

#[test]
fn attach_sees_exit() {
    start("a4", "sleep 1");
    let mut out = vec![];
    // ввод не кончается — выйти может только по Exit от держателя
    let r = holder::relay("a4", Forever, &mut out, || Some((80, 24)));
    assert_eq!(r, holder::Relay::Exit(Some(0)));
}

use std::io::Read;
struct Forever;
impl Read for Forever {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        std::thread::sleep(Duration::from_secs(3600));
        Ok(0)
    }
}
