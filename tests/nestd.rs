// Служба `nest serve` (nestd.rs) на живых процессах: у каждого теста своя папка (HOME, XDG_*), задачи — подставные
// команды через NEST_SERVE_TEST_TASKS (только для тестов).
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_nestra");

/// Папка теста; убирается в конце (объявлять до служб: Drop идёт в обратном порядке — сначала службы).
struct Root(PathBuf);
impl std::ops::Deref for Root {
    type Target = Path;
    fn deref(&self) -> &Path { &self.0 }
}
impl Drop for Root {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

fn root(name: &str) -> Root {
    let t = std::env::temp_dir().join(format!("nestd-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&t);
    for d in ["run", "home", "data", "state", "conf"] {
        std::fs::create_dir_all(t.join(d)).unwrap();
    }
    Root(t)
}

fn cmd(root: &Path, args: &[&str]) -> Command {
    // «-f …» — через setsid: свой процесс без предков-агентов (тест может идти внутри Claude Code)
    let mut c = if args.first() == Some(&"-f") { let mut c = Command::new("setsid"); c.arg("-f"); c } else { Command::new(BIN) };
    c.args(args).env_remove("NEST_WS").env_remove("NESTRA_WS").env("TMUX_TMPDIR", root.join("run")).env("HOME", root.join("home")).env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_DATA_HOME", root.join("data")).env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("conf")).env("NEST_BIN", BIN).stdin(Stdio::null());
    c
}

fn run(root: &Path, args: &[&str]) -> Output {
    cmd(root, args).output().unwrap()
}

/// Служба в фоне; убивается в конце теста.
struct Serve(Child);
impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() { return true; }
        std::thread::sleep(Duration::from_millis(100));
    }
    f()
}

fn serve(root: &Path, tasks: &Value) -> Serve {
    let c = cmd(root, &["serve"]).env("NEST_SERVE_TEST_TASKS", tasks.to_string())
        .stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let s = Serve(c);
    assert!(wait(5, || run(root, &["serve", "status"]).status.success()), "служба не поднялась");
    s
}

fn status(root: &Path) -> Value {
    let o = run(root, &["serve", "status", "--json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn lines(f: &Path) -> Vec<String> {
    std::fs::read_to_string(f).unwrap_or_default().lines().map(str::to_string).collect()
}

fn kill_pids(f: &Path) {
    for p in lines(f) {
        let _ = Command::new("kill").arg(p).status();
    }
}

fn state_file(root: &Path) -> PathBuf {
    root.join("state").join(nest::util::NAME).join("nestd-last.json")
}

#[test]
fn no_service() {
    let r = root("none");
    let o = run(&r, &["serve", "status"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("не запущена"), "{o:?}");
}

#[test]
fn second_instance_refused() {
    let r = root("second");
    let s = serve(&r, &json!([]));
    let o = run(&r, &["serve"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stderr).contains("уже работает"), "{o:?}");
    assert_eq!(status(&r)["pid"].as_u64(), Some(s.0.id() as u64));
}

#[test]
fn status_lists_tasks() {
    let r = root("status");
    let _s = serve(&r, &json!([
        {"id": "t-every", "every": 3600, "argv": ["true"]},
        {"id": "t-cal", "cal": "*-*-* 04:30", "argv": ["true"]},
    ]));
    let v = status(&r);
    let ids: Vec<&str> = v["tasks"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["t-every", "t-cal"]);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    for t in v["tasks"].as_array().unwrap() {
        let next = t["next"].as_u64().unwrap();
        assert!(next > now && next <= now + 86400, "{t}");
    }
    let text = String::from_utf8_lossy(&run(&r, &["serve", "status"]).stdout).into_owned();
    assert!(text.contains("t-every") && text.contains("t-cal"), "{text}");
}

#[test]
fn runs_and_records() {
    let r = root("runs");
    let f = r.join("out");
    let _s = serve(&r, &json!([{"id": "t-x", "every": 1, "argv": ["sh", "-c", format!("echo x >> {}", f.display())]}]));
    assert!(wait(5, || f.exists()), "задача не запустилась");
    let last: Value = serde_json::from_str(&std::fs::read_to_string(state_file(&r)).unwrap()).unwrap();
    assert!(last["t-x"].as_i64().unwrap() > 0, "{last}");
}

#[test]
fn timeout_kills() {
    let r = root("timeout");
    let f = r.join("pids");
    let _s = serve(&r, &json!([{"id": "t-slow", "every": 1, "limit": 2,
        "argv": ["sh", "-c", format!("echo $$ >> {}; exec sleep 60", f.display())]}]));
    assert!(wait(5, || !lines(&f).is_empty()));
    let first = lines(&f)[0].clone();
    std::thread::sleep(Duration::from_secs(6));
    let n = lines(&f).len();
    kill_pids(&f);
    assert!(!Path::new(&format!("/proc/{first}")).exists(), "задача не убита по пределу времени");
    // без «уже идёт» новый экземпляр шёл бы каждую секунду (~7)
    assert!((1..=3).contains(&n), "запусков: {n}");
}

#[test]
fn restart_no_double() {
    let r = root("restart");
    let f = r.join("pids");
    let st = state_file(&r);
    std::fs::create_dir_all(st.parent().unwrap()).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    std::fs::write(&st, json!({"t-r": now - 7200}).to_string()).unwrap();
    let tasks = json!([{"id": "t-r", "every": 3600, "argv": ["sh", "-c", format!("echo $$ >> {}; exec sleep 30", f.display())]}]);
    let mut s = serve(&r, &tasks);
    assert!(wait(5, || lines(&f).len() == 1), "задача не запустилась");
    let _ = Command::new("kill").args(["-9", &s.0.id().to_string()]).status();
    let _ = s.0.wait();
    let _s2 = serve(&r, &tasks);
    std::thread::sleep(Duration::from_secs(3));
    let n = lines(&f).len();
    kill_pids(&f);
    assert_eq!(n, 1, "после перезапуска службы задача пошла снова");
}

/// `nest serve watch` в фоне: строки событий — в канал.
fn watch(root: &Path) -> (Child, std::sync::mpsc::Receiver<Value>) {
    let mut c = cmd(root, &["serve", "watch"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let out = c.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for l in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&l) { if tx.send(v).is_err() { break; } }
        }
    });
    (c, rx)
}

#[test]
fn subscribe_gets_snapshot() {
    let r = root("watch");
    let _s = serve(&r, &json!([]));
    let (mut w, rx) = watch(&r);
    let v = rx.recv_timeout(Duration::from_secs(3)).expect("снимок сразу после подписки");
    let _ = w.kill();
    assert_eq!((v["v"].as_u64(), v["ev"].as_str()), (Some(1), Some("agents")), "{v}");
    assert!(v["list"].is_array(), "{v}");
}

#[test]
fn state_change_pushed() {
    let r = root("push");
    let reg = r.join("data").join(nest::util::NAME).join("workspaces");
    std::fs::create_dir_all(&reg).unwrap();
    std::fs::write(reg.join("w1.json"), json!({"name": "w1", "dir": "/", "agent": "claude"}).to_string()).unwrap();
    let _s = serve(&r, &json!([]));
    let (mut w, rx) = watch(&r);
    let st = |v: &Value| v["list"].as_array().and_then(|l| l.iter().find(|i| i["name"] == "w1")).map(|i| i["st"].clone());
    let first = rx.recv_timeout(Duration::from_secs(3)).expect("снимок");
    assert_eq!(st(&first), Some(json!("sleep")), "{first}");
    // агент «claude» пространства w1 (своя сессия: над ним нет агентов — хук не примет его за вложенного)
    // шлёт SessionStart тем же nest hook, что из хуков Claude Code
    let bin = r.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, format!("#!/bin/sh\necho '{{\"session_id\":\"s-push\",\"hook_event_name\":\"SessionStart\",\"cwd\":\"/\"}}' | {BIN} hook claude\nsleep 20\n")).unwrap();
    std::fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    cmd(&r, &["-f", claude.to_str().unwrap()]).env(nest::util::WS_VAR, "w1").status().unwrap();
    let got = (0..10).find_map(|_| rx.recv_timeout(Duration::from_secs(1)).ok().filter(|v| st(v) == Some(json!("idle"))));
    let _ = w.kill();
    let _ = Command::new("pkill").args(["-f", claude.to_str().unwrap()]).status();
    assert!(got.is_some(), "смена состояния не пришла");
}
