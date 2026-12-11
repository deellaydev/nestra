// Данные окна: дерево агентов, «Нужно тебе», футер. Всё — из библиотеки nest, своей логики здесь нет.
// Список агентов приходит событиями: подписка на службу (nestd), без неё — опрос (feed).
use nest::{inbox, limits, lsjson, nestd, reg, state, usage};
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

/// Группа дерева: проект (основное дерево репозитория) с его воркерами, или «Боты».
#[derive(Serialize, Debug, PartialEq)]
pub struct Group {
    pub title: String,
    pub dir: String,
    pub bot: bool,
    pub items: Vec<Value>,
}

/// Проект воркера: «<repo>.wt/<имя>» → «<repo>», иначе сама папка.
fn project_of(dir: &str) -> String {
    match dir.find(".wt/") {
        Some(i) => dir[..i].to_string(),
        None => dir.trim_end_matches('/').to_string(),
    }
}

/// Снимок (`nestra ls --json`) → группы: проекты по алфавиту, «Боты» последней.
pub fn groups(list: &Value) -> Vec<Group> {
    let mut out: Vec<Group> = Vec::new();
    let mut bots = Group { title: "Боты".into(), dir: String::new(), bot: true, items: vec![] };
    for it in list.as_array().into_iter().flatten() {
        if it["bot"] == true { bots.items.push(it.clone()); continue; }
        let dir = project_of(it["dir"].as_str().unwrap_or(""));
        match out.iter_mut().find(|g| g.dir == dir) {
            Some(g) => g.items.push(it.clone()),
            None => {
                let title = std::path::Path::new(&dir).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.clone());
                out.push(Group { title, dir, bot: false, items: vec![it.clone()] });
            }
        }
    }
    out.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    if !bots.items.is_empty() { out.push(bots); }
    out
}

pub fn agents() -> Vec<Group> {
    groups(&lsjson::snapshot())
}

#[derive(Serialize, Debug)]
pub struct Need {
    pub id: String,
    pub from: String,
    pub task: String,
    pub text: String,
    pub ts: u64,
}

pub fn needs() -> Vec<Need> {
    inbox::all().into_iter().map(|i| Need { id: i.id, from: i.bot, task: i.task, text: i.text, ts: i.ts }).collect()
}

/// Низ окна у выбранного агента: лимит недели его аккаунта, контекст и цена разговора (эквивалент API).
#[derive(Serialize, Debug, Default, PartialEq)]
pub struct Footer {
    pub week_pct: Option<f64>,
    pub week_reset: Option<u64>,
    pub ctx: Option<(u64, u64)>,
    pub cost: Option<f64>,
}

pub fn footer(ws: Option<&str>) -> Footer {
    let Some(w) = ws.filter(|w| nest::ws::valid_name(w)).and_then(reg::load) else { return Footer::default() };
    let account = w.account_name();
    let week = limits::of(&account).into_iter().find(|s| s.name == "неделя");
    let session = state::all().into_iter().find(|a| a.ws.as_deref() == Some(w.name.as_str()))
        .map(|a| a.session).unwrap_or(w.session.clone());
    Footer {
        week_pct: week.as_ref().map(|s| s.used),
        week_reset: week.map(|s| s.resets).filter(|r| *r > 0),
        ctx: state::context(&session),
        cost: if w.agent == "codex" { None } else { w.account().and_then(|a| cost(&a.config_dir(), &session)) },
    }
}

/// Цена разговора Claude по ценам API: `<аккаунт>/projects/*/<id>.jsonl` (usage.rs считает так же). Журнал бывает
/// в десятки МБ, а футер просят на каждое событие — разбор только если файл изменился (длина, mtime).
fn cost(config_dir: &std::path::Path, session: &str) -> Option<f64> {
    type Seen = (std::path::PathBuf, u64, std::time::SystemTime, Option<f64>);
    static LAST: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);
    if session.is_empty() || session.contains('/') { return None; }
    let file = std::fs::read_dir(config_dir.join("projects")).ok()?.flatten()
        .map(|d| d.path().join(format!("{session}.jsonl"))).find(|p| p.is_file())?;
    let m = std::fs::metadata(&file).ok()?;
    let (len, mtime) = (m.len(), m.modified().ok()?);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((f, l, t, c)) = last.as_ref() {
        if *f == file && *l == len && *t == mtime { return *c; }
    }
    let p = usage::parse_claude(&std::fs::read_to_string(&file).ok()?, session);
    let costs: Vec<f64> = p.recs.iter().filter_map(|r| r.cost()).collect();
    let c = (!costs.is_empty()).then(|| costs.iter().sum());
    *last = Some((file, len, mtime, c));
    c
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Src { Sub, Poll }

/// Источник списка агентов: подписка на службу; её нет, связь оборвалась или служба зависла — опрос раз в `poll`
/// (только изменения), раз в `retry` — снова попытка подписаться. `emit` вернул false — конец.
/// Зависла: первое событие (снимок) не пришло за `retry`, или потом за `retry` тишины служба не ответила на `status`
/// (события идут только при изменениях — тишина сама по себе не сбой).
pub fn feed(poll: Duration, retry: Duration, emit: &mut dyn FnMut(Value, Src) -> bool) {
    let mut last: Option<Value> = None;
    loop {
        if let Ok(c) = UnixStream::connect(nestd::sock_path()) {
            let _ = c.set_read_timeout(Some(retry));
            let _ = c.set_write_timeout(Some(retry));
            if (&c).write_all(format!("{}\n", json!({"v": 1, "cmd": "subscribe"})).as_bytes()).is_ok() {
                let (mut r, mut l, mut got) = (BufReader::new(&c), String::new(), false);
                loop {
                    l.clear();
                    match r.read_line(&mut l) {
                        Ok(0) => break,
                        Ok(_) => {}
                        // shortcut: недочитанная строка при таймауте теряется — служба пишет строку целиком за раз
                        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
                            && got && answers(retry) => continue,
                        Err(_) => break,
                    }
                    let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                    if v["ev"] != "agents" { continue; }
                    got = true;
                    last = Some(v["list"].clone());
                    if !emit(v["list"].clone(), Src::Sub) { return; }
                }
            }
        }
        let until = Instant::now() + retry;
        while Instant::now() < until {
            let v = lsjson::snapshot();
            if last.as_ref() != Some(&v) {
                last = Some(v.clone());
                if !emit(v, Src::Poll) { return; }
            }
            std::thread::sleep(poll);
        }
    }
}

/// Служба отвечает на `status` за `t`.
fn answers(t: Duration) -> bool {
    let Ok(c) = UnixStream::connect(nestd::sock_path()) else { return false };
    let _ = c.set_read_timeout(Some(t));
    let _ = c.set_write_timeout(Some(t));
    let mut l = String::new();
    (&c).write_all(format!("{}\n", json!({"v": 1, "cmd": "status"})).as_bytes()).is_ok()
        && BufReader::new(&c).read_line(&mut l).is_ok_and(|n| n > 0)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    static ENV: Mutex<()> = Mutex::new(());

    /// Своя пустая песочница (HOME, XDG_*, сокет tmux) на время теста в /var/tmp; тесты с окружением идут по одному.
    pub struct Sandbox { _g: MutexGuard<'static, ()>, pub dir: std::path::PathBuf }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::process::Command::new("tmux").args(["-L", &std::env::var("NEST_TMUX").unwrap_or_default(), "kill-server"])
                .stderr(std::process::Stdio::null()).status();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
    pub fn sandbox() -> Sandbox {
        let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let t = std::path::PathBuf::from(format!("/var/tmp/nestra-app-test-{}-{n}", std::process::id()));
        for (k, d) in [("HOME", ""), ("XDG_CONFIG_HOME", ".config"), ("XDG_DATA_HOME", ".local/share"),
                       ("XDG_STATE_HOME", ".local/state"), ("XDG_CACHE_HOME", ".cache"), ("XDG_RUNTIME_DIR", "run")] {
            let p = t.join(d);
            std::fs::create_dir_all(&p).unwrap();
            std::env::set_var(k, &p);
        }
        std::env::set_var("NEST_TMUX", format!("nestra-app-test-{}-{}", std::process::id(), n % 1_000_000)); // не сервер владельца
        Sandbox { _g: g, dir: t }
    }

    #[test]
    fn groups_by_project() {
        let snap = json!([
            {"name": "a", "dir": "/h/p/delyos.wt/a", "bot": false},
            {"name": "b", "dir": "/h/p/delyos", "bot": false},
            {"name": "DelyOS", "dir": "/h/bots/DelyOS", "bot": true},
        ]);
        let g = groups(&snap);
        assert_eq!(g.len(), 2);
        assert_eq!((g[0].title.as_str(), g[0].dir.as_str(), g[0].items.len()), ("delyos", "/h/p/delyos", 2));
        assert!(g[1].bot);
        assert_eq!(g[1].items[0]["name"], "DelyOS");
    }

    #[test]
    fn footer_no_data() {
        let _s = sandbox();
        assert_eq!(footer(None), Footer::default());
        assert_eq!(footer(Some("нет-такого")), Footer::default());
        let d = nest::util::data_dir().join("workspaces");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("w.json"), r#"{"name":"w","dir":"/tmp","agent":"claude","session":"s1"}"#).unwrap();
        assert!(reg::load("w").is_some());
        assert_eq!(footer(Some("w")), Footer::default()); // нет лимитов, контекста, журнала — всё None, без ошибки
    }

    #[test]
    fn cost_follows_transcript() {
        let s = sandbox();
        let acc = s.dir.join("acc");
        let f = acc.join("projects/-k/s1.jsonl");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        let line = |id: &str, inp: u64, out: u64| format!(
            "{{\"type\":\"assistant\",\"message\":{{\"id\":\"{id}\",\"model\":\"claude-fable-5-2\",\"usage\":{{\"input_tokens\":{inp},\"output_tokens\":{out}}}}}}}\n");
        std::fs::write(&f, line("m1", 1_000_000, 0)).unwrap();
        assert_eq!(cost(&acc, "s1"), Some(8.0));
        assert_eq!(cost(&acc, "s1"), Some(8.0)); // из кэша
        let mut t = std::fs::read_to_string(&f).unwrap();
        t.push_str(&line("m2", 0, 1_000_000));
        std::fs::write(&f, t).unwrap();
        assert_eq!(cost(&acc, "s1"), Some(48.0), "дописанный журнал — новая цена");
        assert_eq!(cost(&acc, "нет"), None);
    }

    /// Служба зависла (сокет принимает, ответа нет — сразу или после первого события): список не замирает, а
    /// переходит на опрос.
    #[test]
    fn feed_hung_service() {
        let _s = sandbox();
        let l = std::os::unix::net::UnixListener::bind(nestd::sock_path()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || feed(Duration::from_millis(30), Duration::from_millis(150),
                                        &mut |v, s| tx.send((v, s)).is_ok()));
        let next = || rx.recv_timeout(Duration::from_secs(5)).expect("событие: список замер на зависшей службе");
        // приняла подписку и молчит
        let (c1, _) = l.accept().unwrap();
        assert_eq!(next(), (json!([]), Src::Poll));
        // снова подписка (через retry): первое событие пришло, дальше служба молчит и не отвечает на проверку
        let (c2, _) = l.accept().unwrap();
        (&c2).write_all(b"{\"v\":1,\"ev\":\"agents\",\"list\":[{\"name\":\"x\"}]}\n").unwrap();
        assert_eq!(next(), (json!([{"name": "x"}]), Src::Sub));
        assert_eq!(next(), (json!([]), Src::Poll));
        // остановить feed до уборки песочницы (как в feed_falls_back)
        drop((c1, c2, l, rx));
        let _ = std::fs::remove_file(nestd::sock_path());
        let d = nest::util::data_dir().join("workspaces");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("stop.json"), r#"{"name":"stop","dir":"/tmp","agent":"claude"}"#).unwrap();
        std::thread::sleep(Duration::from_millis(500));
    }

    #[test]
    fn feed_falls_back() {
        let _s = sandbox();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || feed(Duration::from_millis(30), Duration::from_millis(150),
                                        &mut |v, s| tx.send((v, s)).is_ok()));
        let next = || rx.recv_timeout(Duration::from_secs(5)).expect("событие");
        // службы нет — опрос: пустой снимок
        assert_eq!(next(), (json!([]), Src::Poll));
        // служба появилась — подписка (в пределах retry)
        let l = std::os::unix::net::UnixListener::bind(nestd::sock_path()).unwrap();
        let (c, _) = l.accept().unwrap();
        let mut req = String::new();
        BufReader::new(&c).read_line(&mut req).unwrap();
        assert!(req.contains("\"subscribe\""));
        (&c).write_all(b"{\"v\":1,\"ev\":\"agents\",\"list\":[{\"name\":\"x\"}]}\n").unwrap();
        assert_eq!(next(), (json!([{"name": "x"}]), Src::Sub));
        // служба упала — снова опрос (снимок отличается от последнего события)
        drop(c);
        drop(l);
        let _ = std::fs::remove_file(nestd::sock_path());
        assert_eq!(next(), (json!([]), Src::Poll));
        // остановить опрос до уборки песочницы: снимок меняется → emit → получателя нет → feed выходит
        drop(rx);
        let d = nest::util::data_dir().join("workspaces");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("stop.json"), r#"{"name":"stop","dir":"/tmp","agent":"claude"}"#).unwrap();
        std::thread::sleep(Duration::from_millis(300));
    }
}
