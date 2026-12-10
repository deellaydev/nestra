// nestd — служба `nest serve`: одна на пользователя (замок + сокет <runtime>/<NAME>d.sock), запускает задачи по
// расписанию без systemd-таймеров (cal.rs) и отвечает клиентам JSON-строками (каждая с "v":1).
// Время последних запусков — <state>/nestd-last.json, пишется ДО запуска: упавшая посреди задачи служба после
// перезапуска её не повторяет.
use crate::cal;
use crate::util::{now, NAME};
use jiff::tz::TimeZone;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
    pub when: When,
    pub argv: Vec<String>,
    /// МБ: MemoryHigh, MemoryMax (0 — без MemoryMax)
    pub mem: (u32, u32),
    pub limit: Duration,
    /// Nice=10 и IOSchedulingClass=idle — как у служебных юнитов
    pub idle: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum When {
    Cal(cal::Spec),
    Every(Duration),
}

pub fn sock_path() -> PathBuf {
    crate::util::runtime_dir().join(format!("{NAME}d.sock"))
}

pub(crate) fn last_path() -> PathBuf {
    crate::util::state_dir().join("nestd-last.json")
}

/// Какие задачи пора запускать. Cal: срок prev(now) позже последнего запуска — один раз, сколько бы сроков ни
/// пропущено; записи нет — не пора, запись = now (новая задача не догоняет прошлое). Every(p): с последнего запуска
/// (или со старта службы) прошло ≥ p. Идущая — не пора.
pub fn due(tasks: &[Task], last: &mut HashMap<String, i64>, running: &HashSet<String>, started: i64, now: i64, tz: &TimeZone) -> Vec<String> {
    let mut out = vec![];
    for t in tasks.iter().filter(|t| !running.contains(&t.id)) {
        let go = match &t.when {
            When::Cal(spec) => match last.get(&t.id) {
                None => { last.insert(t.id.clone(), now); false }
                Some(&l) => jiff::Timestamp::from_second(now).ok()
                    .and_then(|n| cal::prev(spec, n, tz)).is_some_and(|p| p.as_second() > l),
            },
            When::Every(p) => now - last.get(&t.id).copied().unwrap_or(started) >= p.as_secs() as i64,
        };
        if go { out.push(t.id.clone()); }
    }
    out
}

/// Когда следующий запуск (unix-время).
fn next_run(t: &Task, last: &HashMap<String, i64>, started: i64, now: i64, tz: &TimeZone) -> Option<i64> {
    match &t.when {
        When::Cal(spec) => cal::next(spec, jiff::Timestamp::from_second(now).ok()?, tz).map(|t| t.as_second()),
        When::Every(p) => Some((last.get(&t.id).copied().unwrap_or(started) + p.as_secs() as i64).max(now)),
    }
}

// ---------- задачи ----------

/// Список задач службы. NEST_SERVE_TEST_TASKS — только для тестов: JSON [{id, every|cal, argv, limit?}].
fn load_tasks() -> Vec<Task> {
    if let Ok(t) = std::env::var("NEST_SERVE_TEST_TASKS") {
        return test_tasks(&t);
    }
    if crate::sched::mode() != crate::sched::Mode::Nestd { return vec![]; }
    let exe = crate::util::nest_bin();
    let min = |m: u64| Duration::from_secs(m * 60);
    let mut v = vec![];
    // задачи ботов — как службы таймеров (sched::install): nest run, 2G/2400M, 30 мин
    for w in crate::reg::all().into_iter().filter(|w| w.bot) {
        for (n, spec, _) in crate::bots::jobs(&w.name) {
            let Ok(s) = cal::parse(&spec) else { continue };
            v.push(Task { id: format!("bot:{}:{n}", w.name), when: When::Cal(s), argv: vec![exe.clone(), "run".into(), w.name.clone(), n.to_string()],
                          mem: (2048, 2400), limit: min(30), idle: false });
        }
    }
    // служебные — как юниты files/systemd-user DelyOS (nest-{autosleep,ci,gc,memtidy}); 0 — без MemoryMax
    let svc = |id: &str, when: When, args: &[&str], mem: (u32, u32), limit: Duration| Task {
        id: format!("svc:{id}"), when, argv: std::iter::once(exe.clone()).chain(args.iter().map(|a| a.to_string())).collect(), mem, limit,
        idle: true };
    v.push(svc("autosleep", When::Every(min(5)), &["autosleep"], (100, 0), min(30)));
    if crate::ci::enabled() { v.push(svc("ci", When::Every(min(5)), &["ci"], (200, 0), min(10))); }
    v.push(svc("gc", When::Every(min(60)), &["gc"], (200, 0), min(30)));
    // tidy --all идёт по всем ботам по очереди — предел как у nest-memtidy.service (3 ч)
    v.push(svc("tidy", When::Cal(cal::parse("*-*-* 04:30").expect("04:30")), &["bot", "tidy", "--all"], (2048, 2400), min(180)));
    v
}

fn test_tasks(text: &str) -> Vec<Task> {
    let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    v.as_array().into_iter().flatten().filter_map(|t| {
        let when = match (t["every"].as_u64(), t["cal"].as_str()) {
            (Some(s), _) => When::Every(Duration::from_secs(s)),
            (_, Some(c)) => When::Cal(cal::parse(c).ok()?),
            _ => return None,
        };
        let argv: Vec<String> = t["argv"].as_array()?.iter().filter_map(|a| a.as_str().map(str::to_string)).collect();
        let id = t["id"].as_str()?.to_string();
        let limit = Duration::from_secs(t["limit"].as_u64().unwrap_or(1800));
        (!argv.is_empty()).then_some(Task { id, when, argv, mem: (200, 200), limit, idle: false })
    }).collect()
}

// ---------- служба ----------

struct Run {
    child: Child,
    since: Instant,
    term: Option<Instant>,
}

struct St {
    tasks: Vec<Task>,
    last: HashMap<String, i64>,
    running: HashMap<String, Run>,
    started: i64,
}

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn save_last(last: &HashMap<String, i64>) {
    let p = last_path();
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, json!(last).to_string()).is_ok() { let _ = std::fs::rename(&tmp, &p); }
}

pub(crate) fn under_systemd() -> bool {
    std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|r| PathBuf::from(r).join("systemd/private").exists())
}

/// Запустить задачу: под systemd — в своём scope с лимитом памяти (как служба таймера), своей группой процессов
/// (по пределу времени её убивают целиком).
fn launch(st: &mut St, id: &str) -> Result<(), String> {
    let t = st.tasks.iter().find(|t| t.id == id).cloned().ok_or(format!("задачи «{id}» нет"))?;
    if st.running.contains_key(id) { return Err(format!("«{id}» уже идёт")); }
    st.last.insert(id.to_string(), now() as i64);
    save_last(&st.last);
    let mut c = if under_systemd() {
        let mut c = Command::new("systemd-run");
        c.args(scope_args(&t)).arg("--").args(&t.argv);
        c
    } else {
        let mut c = Command::new(&t.argv[0]);
        c.args(&t.argv[1..]);
        c
    };
    let child = c.stdin(Stdio::null()).process_group(0).spawn().map_err(|e| format!("{}: {e}", t.argv[0]))?;
    st.running.insert(id.to_string(), Run { child, since: Instant::now(), term: None });
    Ok(())
}

/// Аргументы systemd-run для задачи (до «--»).
fn scope_args(t: &Task) -> Vec<String> {
    let mut a: Vec<String> = ["--user", "--scope", "--quiet", "--collect"].map(String::from).to_vec();
    a.extend(["-p".into(), format!("MemoryHigh={}M", t.mem.0)]);
    if t.mem.1 > 0 { a.extend(["-p".into(), format!("MemoryMax={}M", t.mem.1)]); }
    // имя scope — по задаче: пока идёт прежняя копия (служба перезапускалась и о ней не знает), вторая не стартует;
    // предел времени держит и systemd (на минуту позже службы — «превышено время» пишет служба)
    a.push(format!("--unit={}-task-{}", NAME, unit_escape(&t.id)));
    a.extend(["-p".into(), format!("RuntimeMaxSec={}", t.limit.as_secs() + 60)]);
    if t.idle { a.extend(["-p", "Nice=10", "-p", "IOSchedulingClass=idle"].map(String::from)); }
    a
}

/// Как systemd-escape: всё, кроме латиницы, цифр и «:_.-», — \xHH по байтам.
fn unit_escape(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b":_.-".contains(&b) { (b as char).to_string() } else { format!("\\x{b:02x}") })
        .collect()
}

/// Список задач перечитан: записи о запусках исчезнувших задач и задач с другим расписанием или командой — долой
/// (новая задача под старым номером не должна догонять прошлое за прежнюю).
fn reconcile(old: &[Task], new: &[Task], last: &mut HashMap<String, i64>) {
    last.retain(|id, _| match (old.iter().find(|t| &t.id == id), new.iter().find(|t| &t.id == id)) {
        (_, None) => false,
        (Some(o), Some(n)) => o.when == n.when && o.argv == n.argv,
        (None, Some(_)) => true,
    });
}

fn reload(st: &mut St) {
    let new = load_tasks();
    let before = st.last.len();
    reconcile(&st.tasks, &new, &mut st.last);
    if st.last.len() != before { save_last(&st.last); }
    st.tasks = new;
}

fn signal_group(pid: u32, sig: &str) {
    let _ = Command::new("kill").args(["-s", sig, "--", &format!("-{pid}")])
        .stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// Раз в секунду: собрать закончившиеся, снять превысившие предел (SIGTERM, через 10 с SIGKILL), запустить, что пора.
fn tick(st: &mut St, tz: &TimeZone) {
    let mut done = vec![];
    for (id, r) in st.running.iter_mut() {
        if !matches!(r.child.try_wait(), Ok(None)) { done.push(id.clone()); continue; }
        let limit = st.tasks.iter().find(|t| &t.id == id).map(|t| t.limit).unwrap_or(Duration::from_secs(1800));
        match r.term {
            None if r.since.elapsed() >= limit => {
                signal_group(r.child.id(), "TERM");
                r.term = Some(Instant::now());
                if let Some((bot, n)) = id.strip_prefix("bot:").and_then(|x| x.rsplit_once(':')) {
                    if let Ok(n) = n.parse() {
                        crate::bots::set_last(bot, n, "fail", &format!("превышено время ({} мин)", limit.as_secs() / 60));
                    }
                }
                eprintln!("{NAME} serve: {id} — превышено время, снимаю");
            }
            Some(t) if t.elapsed() >= Duration::from_secs(10) => signal_group(r.child.id(), "KILL"),
            _ => {}
        }
    }
    for id in done { st.running.remove(&id); }
    let running: HashSet<String> = st.running.keys().cloned().collect();
    let before = st.last.clone();
    let ids = due(&st.tasks, &mut st.last, &running, st.started, now() as i64, tz);
    if st.last != before { save_last(&st.last); }
    for id in ids {
        if let Err(e) = launch(st, &id) { eprintln!("{NAME} serve: {e}"); }
    }
}

/// `nest serve`: работать в переднем плане (так её запускает юнит). Вторая копия — «уже работает», код 2.
pub fn serve() -> i32 {
    let rt = crate::util::runtime_dir();
    let _ = std::fs::create_dir_all(&rt);
    let lock = match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(rt.join(format!("{NAME}d.lock"))) {
        Ok(f) => f,
        Err(e) => { eprintln!("{NAME} serve: {e}"); return 1; }
    };
    if lock.try_lock().is_err() {
        eprintln!("{NAME} serve: служба уже работает");
        return 2;
    }
    let sock = sock_path();
    let _ = std::fs::remove_file(&sock); // мёртвый сокет: живая служба держала бы замок
    let listener = match UnixListener::bind(&sock) {
        Ok(l) => l,
        Err(e) => { eprintln!("{NAME} serve: {}: {e}", sock.display()); return 1; }
    };
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600));
    }
    let last: HashMap<String, i64> = std::fs::read_to_string(last_path()).ok()
        .and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let st = Arc::new(Mutex::new(St { tasks: load_tasks(), last, running: HashMap::new(), started: now() as i64 }));
    let s2 = st.clone();
    let bus = Bus::default();
    let b2 = bus.clone();
    std::thread::spawn(move || bus_loop(b2));
    std::thread::spawn(move || {
        for c in listener.incoming().flatten() {
            let (s, b) = (s2.clone(), bus.clone());
            std::thread::spawn(move || conn(&s, &b, c));
        }
    });
    let mut loaded = Instant::now();
    loop {
        let tz = TimeZone::system();
        {
            let mut g = lk(&st);
            // задачи ботов меняются файлами — перечитываем раз в 30 с
            if loaded.elapsed() >= Duration::from_secs(30) {
                reload(&mut g);
                loaded = Instant::now();
            }
            tick(&mut g, &tz);
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

// ---------- шина событий ----------

/// Подписчики: у каждого свой поток записи и короткая очередь — медленный не задерживает остальных.
type Bus = Arc<Mutex<Vec<std::sync::mpsc::SyncSender<String>>>>;

/// Подписать соединение: сначала строка first, потом всё, что придёт в publish. Не принял строку за 5 с —
/// отключается (его поток закрывает соединение, publish убирает его из списка).
fn subscribe(bus: &Bus, c: UnixStream, first: String) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(8);
    let _ = tx.try_send(first);
    lk(bus).push(tx);
    std::thread::spawn(move || {
        let _ = c.set_write_timeout(Some(Duration::from_secs(5)));
        for line in rx {
            if (&c).write_all(line.as_bytes()).is_err() { break; }
        }
        let _ = c.shutdown(std::net::Shutdown::Both);
    });
}

fn publish(bus: &Bus, line: &str) {
    use std::sync::mpsc::TrySendError;
    // очередь полна — подписчик стоит: эту строку он пропустит, а по таймауту записи отключится
    lk(bus).retain(|tx| !matches!(tx.try_send(line.to_string()), Err(TrySendError::Disconnected(_))));
}

fn agents_line() -> String {
    format!("{}\n", json!({"v": 1, "ev": "agents", "list": crate::lsjson::snapshot()}))
}

/// Раз в 2 с, только пока есть подписчики: снимок агентов изменился — разослать.
fn bus_loop(bus: Bus) {
    let mut last = String::new();
    loop {
        std::thread::sleep(Duration::from_secs(2));
        if lk(&bus).is_empty() { last.clear(); continue; }
        let l = agents_line();
        if l != last { publish(&bus, &l); last = l; }
    }
}

fn status_json(st: &St) -> Value {
    let (now, tz) = (now() as i64, TimeZone::system());
    let tasks: Vec<Value> = st.tasks.iter().map(|t| json!({
        "id": t.id, "last": st.last.get(&t.id), "next": next_run(t, &st.last, st.started, now, &tz),
        "running": st.running.contains_key(&t.id),
    })).collect();
    json!({"v": 1, "ok": true, "pid": std::process::id(), "started": st.started, "tasks": tasks})
}

fn conn(st: &Mutex<St>, bus: &Bus, c: UnixStream) {
    let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = c.set_write_timeout(Some(Duration::from_secs(5)));
    let mut line = String::new();
    if BufReader::new(&c).read_line(&mut line).is_err() { return; }
    let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    let err = |e: String| json!({"v": 1, "ok": false, "error": e});
    let resp = if req["v"] != 1 {
        err("нужен \"v\":1".into())
    } else {
        match req["cmd"].as_str() {
            Some("status") => status_json(&lk(st)),
            // ответа нет: первая строка — сам снимок, дальше — изменения
            Some("subscribe") => return subscribe(bus, c, agents_line()),
            Some("run") => {
                let id = format!("bot:{}:{}", req["bot"].as_str().unwrap_or(""), req["n"].as_u64().unwrap_or(0));
                let mut g = lk(st);
                // задачу только что добавили, а список перечитывается раз в 30 с
                if !g.tasks.iter().any(|t| t.id == id) { reload(&mut g); }
                match launch(&mut g, &id) { Ok(()) => json!({"v": 1, "ok": true}), Err(e) => err(e) }
            }
            _ => err("не знаю команду".into()),
        }
    };
    let _ = (&c).write_all(format!("{resp}\n").as_bytes());
}

// ---------- клиент ----------

fn request(req: Value) -> Result<Value, String> {
    let c = UnixStream::connect(sock_path()).map_err(|_| format!("{NAME} serve не запущена"))?;
    let _ = c.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = c.set_write_timeout(Some(Duration::from_secs(3)));
    (&c).write_all(format!("{req}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(&c).read_line(&mut line).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&line).map_err(|_| format!("{NAME} serve не ответила"))?;
    if v["ok"] == true { Ok(v) } else { Err(v["error"].as_str().unwrap_or("ошибка").to_string()) }
}

pub fn alive() -> bool {
    UnixStream::connect(sock_path()).is_ok()
}

/// Не жива — запустить `nest serve` в фоне (своя сессия, под systemd — свой scope), не ждать.
pub fn ensure() {
    if alive() { return; }
    let rt = crate::util::runtime_dir();
    let _ = std::fs::create_dir_all(&rt);
    let log = std::fs::File::create(rt.join(format!("{NAME}d.log"))).map(Stdio::from).unwrap_or(Stdio::null());
    let mut c = Command::new("setsid");
    c.arg("-f");
    if under_systemd() { c.args(["systemd-run", "--user", "--scope", "--quiet", "--collect", "--"]); }
    let _ = c.arg(crate::util::nest_bin()).arg("serve").current_dir("/")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(log).status();
}

/// Просьба службе запустить задачу бота сейчас.
pub fn run_now(bot: &str, n: u32) -> Result<(), String> {
    request(json!({"v": 1, "cmd": "run", "bot": bot, "n": n})).map(|_| ())
}

/// `nest serve watch`: печатать события (отладка, тесты).
pub fn watch_cli() -> i32 {
    let c = match UnixStream::connect(sock_path()) {
        Ok(c) => c,
        Err(_) => { eprintln!("{NAME} serve не запущена"); return 1; }
    };
    if (&c).write_all(format!("{}\n", json!({"v": 1, "cmd": "subscribe"})).as_bytes()).is_err() { return 1; }
    let mut out = std::io::stdout();
    for l in BufReader::new(&c).lines().map_while(Result::ok) {
        if writeln!(out, "{l}").and_then(|_| out.flush()).is_err() { return 0; }
    }
    0
}

/// `nest serve status [--json]`
pub fn status_cli(as_json: bool) -> i32 {
    let v = match request(json!({"v": 1, "cmd": "status"})) {
        Ok(v) => v,
        Err(e) => { eprintln!("{e}"); return 1; }
    };
    if as_json { println!("{v}"); return 0; }
    println!("{NAME} serve работает, pid {}", v["pid"]);
    let when = |x: &Value| x.as_u64().map(crate::util::stamp).unwrap_or_else(|| "—".into());
    for t in v["tasks"].as_array().into_iter().flatten() {
        let run = if t["running"] == true { "  идёт" } else { "" };
        println!("  {:<24} последний {:<12} следующий {}{run}", t["id"].as_str().unwrap_or(""), when(&t["last"]), when(&t["next"]));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn tz() -> TimeZone { TimeZone::get("Europe/Berlin").unwrap() }
    fn at(h: i8, m: i8) -> i64 {
        tz().to_ambiguous_timestamp(date(2027, 3, 5).at(h, m, 0, 0)).compatible().unwrap().as_second()
    }
    fn task(when: When) -> Task {
        Task { id: "t".into(), when, argv: vec!["true".into()], mem: (100, 100), limit: Duration::from_secs(1800), idle: false }
    }
    fn none() -> HashSet<String> { HashSet::new() }

    #[test]
    fn catch_up_once() {
        let ts = [task(When::Cal(cal::parse("*-*-* 04:30").unwrap()))];
        let now = at(10, 0);
        let mut last = HashMap::from([("t".to_string(), now - 3 * 86400)]);
        assert_eq!(due(&ts, &mut last, &none(), now - 60, now, &tz()), ["t"]);
        last.insert("t".into(), now);
        assert!(due(&ts, &mut last, &none(), now - 60, now + 60, &tz()).is_empty());
    }

    #[test]
    fn new_job_not_retro() {
        let ts = [task(When::Cal(cal::parse("*-*-* 04:30").unwrap()))];
        let mut last = HashMap::new();
        assert!(due(&ts, &mut last, &none(), at(4, 0), at(5, 0), &tz()).is_empty());
        assert_eq!(last.get("t"), Some(&at(5, 0)));
    }

    #[test]
    fn every_interval() {
        let ts = [task(When::Every(Duration::from_secs(300)))];
        let now = at(10, 0);
        assert!(due(&ts, &mut HashMap::new(), &none(), now - 240, now, &tz()).is_empty());
        assert_eq!(due(&ts, &mut HashMap::new(), &none(), now - 300, now, &tz()), ["t"]);
        let mut last = HashMap::from([("t".to_string(), now - 100)]);
        assert!(due(&ts, &mut last, &none(), now - 9999, now, &tz()).is_empty());
    }

    #[test]
    fn slow_subscriber_dropped() {
        use std::io::Read;
        let bus = Bus::default();
        // медленный: буфер сокета уже полон — запись встанет
        let (slow, mut slow_peer) = UnixStream::pair().unwrap();
        slow.set_nonblocking(true).unwrap();
        while (&slow).write(&[b'.'; 4096]).is_ok() {}
        slow.set_nonblocking(false).unwrap();
        subscribe(&bus, slow, "first\n".into());
        let (fast, fast_peer) = UnixStream::pair().unwrap();
        subscribe(&bus, fast, "first\n".into());
        publish(&bus, "ev1\n");
        fast_peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut r = BufReader::new(&fast_peer);
        let line = |r: &mut BufReader<&UnixStream>| { let mut l = String::new(); r.read_line(&mut l).unwrap(); l };
        assert_eq!((line(&mut r), line(&mut r)), ("first\n".to_string(), "ev1\n".to_string()), "быстрому мешает медленный");
        std::thread::sleep(Duration::from_secs(6));
        publish(&bus, "ev2\n");
        assert_eq!(line(&mut r), "ev2\n");
        assert_eq!(lk(&bus).len(), 1, "медленный не отключён");
        // у медленного после накопленного — конец потока
        slow_peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut all = vec![];
        assert!(slow_peer.read_to_end(&mut all).is_ok(), "соединение медленного не закрыто");
    }

    #[test]
    fn reconcile_drops_changed_and_gone() {
        let a = |id: &str, spec: &str| Task { id: id.into(), ..task(When::Cal(cal::parse(spec).unwrap())) };
        let old = [a("bot:b:1", "*-*-* 09:00"), a("bot:b:2", "*-*-* 10:00"), a("bot:b:3", "*-*-* 11:00")];
        let new = [a("bot:b:1", "*-*-* 12:00"), a("bot:b:2", "*-*-* 10:00")];
        let mut last: HashMap<String, i64> = ["bot:b:1", "bot:b:2", "bot:b:3"].iter().map(|k| (k.to_string(), 5)).collect();
        reconcile(&old, &new, &mut last);
        assert_eq!(last, HashMap::from([("bot:b:2".to_string(), 5)]));
    }

    #[test]
    fn scope_args_like_units() {
        let bot = Task { id: "bot:бот:1".into(), mem: (2048, 2400), ..task(When::Every(Duration::from_secs(60))) };
        let a = scope_args(&bot).join(" ");
        let unit = format!("--unit={}-task-bot:\\xd0\\xb1\\xd0\\xbe\\xd1\\x82:1", NAME);
        assert!(a.contains(&unit), "{a}");
        assert!(a.contains("MemoryHigh=2048M") && a.contains("MemoryMax=2400M") && a.contains("RuntimeMaxSec=1860"), "{a}");
        assert!(!a.contains("Nice="), "{a}");
        let svc = Task { id: "svc:gc".into(), mem: (200, 0), idle: true, ..task(When::Every(Duration::from_secs(60))) };
        let a = scope_args(&svc).join(" ");
        assert!(a.contains("Nice=10") && a.contains("IOSchedulingClass=idle") && !a.contains("MemoryMax"), "{a}");
    }

    #[test]
    fn running_skipped() {
        let ts = [task(When::Every(Duration::from_secs(300)))];
        let now = at(10, 0);
        let running = HashSet::from(["t".to_string()]);
        assert!(due(&ts, &mut HashMap::new(), &running, now - 999, now, &tz()).is_empty());
    }
}
