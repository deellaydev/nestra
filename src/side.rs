// Окно бота — три панели tmux: СЛЕВА навигация по профилю (`nest side --left <бот>`, nav.rs): боты
// профиля и его агенты без бота; В ЦЕНТРЕ чат агента бота; СПРАВА всё о боте (`nest side <бот>`):
// воркеры (пространства с parent = бот), джобы (задачи по расписанию: итог прошлого запуска, когда
// следующий), внизу аккаунт, лимиты и MCP. Enter или клик по боту / агенту / воркеру — открыть его окно,
// по джобе — её последний ответ (всплывающее окно tmux), r на джобе — запустить сейчас.
//
// Панели живут, только пока окно бота открыто: их ставит и убирает `nest side fit <сессия>` из хуков
// tmux (client-attached / -resized / -detached, pane-exited — tmux.conf). Чат главный: при узком окне
// сначала уходит левая, потом правая (plan). Выключить у бота: Ctrl+B B (левая) / Ctrl+B S (правая),
// q в самой панели, `nest side off [--left|--right] <бот>` — запоминается (реестр: left_off, side_off);
// возвращаются теми же клавишами или `nest side on`.
//
// Агентская панель помечена @nest_agent, боковые — @nest_side (left / right): send/capture адресуют
// агента явно (tmux::agent_pane), иначе текст мог бы уйти в боковую, если в фокусе она.
// Обновление: раз в 2 с сверяет время изменения файлов состояния (агенты, реестр, события воркеров,
// джобы, «Нужно тебе», лимиты, файлы MCP) и перечитывает данные, только если что-то поменялось (и раз
// в 30 с — на всякий случай). Время следующего запуска джоб — один `systemctl --user show` не чаще
// раза в 60 с. Агентов, сети и tmux на каждом шаге не зовёт.
use crate::reg::{self, Ws};
use crate::state::{self, St};
use crate::style;
use crate::tmux;
use crate::util::{age, now, stamp, Colors};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

/// Сколько колонок должно остаться чату: с правой панелью и с обеими (левая уходит первой).
const CHAT_MIN: u32 = 65;
const CHAT_MIN_LEFT: u32 = 80;

/// Бот: отмечен в реестре или лежит в папке ботов своего профиля.
pub fn is_bot(w: &Ws) -> bool {
    w.bot || (!w.dir.is_empty() && Path::new(&w.dir).starts_with(crate::bots::bots_dir(&w.profile_name())))
}

/// Ширина панелей (левая, правая) для окна шириной width.
fn widths(width: u32) -> (u32, u32) {
    ((width * 17 / 100).clamp(24, 30), (width * 28 / 100).clamp(34, 46))
}

/// Какие панели ставить (ширина или None): правая — если чату остаётся CHAT_MIN, левая — если после
/// неё и правой остаётся CHAT_MIN_LEFT. При 140×… — только правая, от ~150 — обе, уже 100 — ни одной.
fn plan(width: u32, left: bool, right: bool) -> (Option<u32>, Option<u32>) {
    let (lw, rw) = widths(width);
    let right = right && width >= rw + 1 + CHAT_MIN;
    let left = left && width >= lw + 1 + if right { rw + 1 } else { 0 } + CHAT_MIN_LEFT;
    (left.then_some(lw), right.then_some(rw))
}

pub fn cli(rest: &[&str]) -> i32 {
    match rest {
        ["fit", name] => { fit(name); 0 }
        [op @ ("on" | "off" | "toggle"), args @ ..] => {
            let left = args.contains(&"--left");
            let right = args.contains(&"--right");
            let names: Vec<&&str> = args.iter().filter(|a| !a.starts_with("--")).collect();
            let [name] = names.as_slice() else { return usage() };
            // без флага — обе
            let (l, r) = if left || right { (left, right) } else { (true, true) };
            switch(name, l, r, match *op { "on" => Some(true), "off" => Some(false), _ => None })
        }
        ["--left", bot] => report(crate::nav::run(bot)),
        ["--right", bot] | [bot] => report(run(bot)),
        _ => usage(),
    }
}

fn usage() -> i32 {
    eprintln!("nest side [--left] <бот>                        панель (их ставит tmux в окне бота)\n\
               nest side on|off|toggle [--left|--right] <бот>  панели в окне бота: включить / выключить\n\
                                                               (без флага — обе)");
    2
}

fn report(r: std::io::Result<()>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => { eprintln!("nest: {e}"); 1 }
    }
}

/// Включена ли панель у бота.
fn shown(w: &Ws, left: bool) -> bool {
    if left { !reg::flag(&w.name, "left_off") } else { !w.side_off }
}

/// Выключить или включить панель (левая и/или правая) у бота навсегда: q в панели, Ctrl+B B / S.
pub fn set_shown(name: &str, left: bool, on: bool) {
    if left {
        reg::set_flag(name, "left_off", !on);
    } else if let Some(mut w) = reg::load(name) {
        w.side_off = !on;
        reg::save(&w);
    }
}

/// Включить / выключить панели (None — наоборот; для двух сразу: хоть одна есть — убрать обе)
/// и сразу поправить открытое окно.
fn switch(name: &str, left: bool, right: bool, on: Option<bool>) -> i32 {
    let Some(w) = reg::load(name) else {
        eprintln!("nest: нет пространства «{name}»");
        return 1;
    };
    if !is_bot(&w) {
        eprintln!("nest: «{name}» — не бот, панелей у него нет");
        return 1;
    }
    let any = (left && shown(&w, true)) || (right && shown(&w, false));
    let on = on.unwrap_or(!any);
    if left { set_shown(name, true, on); }
    if right { set_shown(name, false, on); }
    // включил сам — защита «упала сразу после запуска» (5 с) не мешает вернуть только что убранную
    for t in ["@nest_left_t", "@nest_side_t"] {
        let _ = tmux::run(&["set-option", "-u", "-t", &format!("={name}"), t]);
    }
    fit(name);
    let w = reg::load(name).unwrap_or(w);
    let word = |b: bool| if b { "включена" } else { "выключена" };
    println!("бот «{name}»: левая панель {}, правая {}", word(shown(&w, true)), word(shown(&w, false)));
    0
}

/// Поставить или убрать панели по обстоятельствам. Зовут хуки tmux — бывает по два сразу
/// (attached + resized), поэтому под замком: иначе панелей стало бы две.
pub fn fit(name: &str) {
    let lock = crate::util::state_dir().join(format!("side-{name}.lock"));
    let _ = std::fs::create_dir_all(crate::util::state_dir());
    let Ok(f) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock) else { return };
    if f.lock().is_err() { return; }
    let panes = tmux::panes(name);
    if panes.is_empty() { return; }
    let of = |k: &str| panes.iter().filter(|p| p.side == k).map(|p| p.id.clone()).collect::<Vec<_>>();
    let (lefts, rights) = (of("left"), of("right"));
    let agents: Vec<&tmux::Pane> = panes.iter().filter(|p| p.side.is_empty()).collect();
    let kill = |ids: &[String]| for id in ids { let _ = tmux::run(&["kill-pane", "-t", id]); };
    if agents.is_empty() {
        // агент и его оболочка ушли — панели одни держали бы сессию «живой»
        kill(&lefts);
        kill(&rights);
        return;
    }
    let info = tmux::run(&["display-message", "-p", "-t", &format!("={name}:"),
                           "#{window_width}\t#{session_attached}\t#{@nest_side_t}\t#{@nest_left_t}"]).unwrap_or_default();
    let f: Vec<&str> = info.trim_end_matches('\n').split('\t').collect();
    let num = |i: usize| f.get(i).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
    let (width, attached, made_r, made_l) = (num(0) as u32, num(1), num(2), num(3));
    let w = reg::load(name).filter(is_bot);
    let (want_l, want_r) = match &w {
        Some(w) if attached > 0 => plan(width, shown(w, true), shown(w, false)),
        _ => (None, None),
    };
    // лишние — долой (и дубли, если их всё-таки стало две)
    for (have, want) in [(&lefts, want_l), (&rights, want_r)] {
        match want {
            None => kill(have),
            Some(_) if have.len() > 1 => kill(&have[1..]),
            _ => {}
        }
    }
    let agent = agents.iter().find(|p| p.agent).unwrap_or(&agents[0]);
    if (want_l.is_some() || want_r.is_some()) && !agent.agent {
        tmux::mark_agent(&agent.id); // старая сессия: пометить агента, пока он не боковой
    }
    let exe = crate::util::nest_bin();
    let sock = format!("NEST_TMUX={}", tmux::socket());
    // недостающие: сначала правая, потом левая (-b — слева от агента). -d: фокус остаётся у агента;
    // несколько аргументов — tmux запускает без shell. Поставили и она сразу закрылась (упала,
    // <5 с) — не по кругу.
    let add = |cols: u32, left: bool, made: u64| {
        if now().saturating_sub(made) < 5 { return; }
        let cols = cols.to_string();
        let mut a = vec!["split-window", "-d", "-h"];
        if left { a.push("-b"); }
        a.extend(["-l", &cols, "-t", &agent.id, "-e", &sock, "-P", "-F", "#{pane_id}", &exe, "side"]);
        if left { a.push("--left"); }
        a.push(name);
        if let Some(id) = tmux::run(&a) {
            let _ = tmux::run(&["set-option", "-p", "-t", id.trim(), "@nest_side", if left { "left" } else { "right" }]);
            let _ = tmux::run(&["set-option", "-t", &format!("={name}"), if left { "@nest_left_t" } else { "@nest_side_t" }, &now().to_string()]);
        }
    };
    if let (Some(c), true) = (want_r, rights.is_empty()) { add(c, false, made_r); }
    if let (Some(c), true) = (want_l, lefts.is_empty()) { add(c, true, made_l); }
    // размеры — заново под ширину окна (tmux при изменении окна делит место пропорционально)
    for (have, want) in [(&lefts, want_l), (&rights, want_r)] {
        if let (Some(c), Some(id)) = (want, have.first()) {
            let _ = tmux::run(&["resize-pane", "-t", id, "-x", &c.to_string()]);
        }
    }
}

// ---------- общее для обеих панелей ----------

/// Статус пространства для панелей: порядок (срочное — меньше), значок, слово, цвет темы, с какого времени.
/// Текста ответа/задачи нет: в панелях одна строка на пункт, подробности — в окне агента и в главном экране nest.
pub struct Status {
    pub rank: u8,
    pub icon: &'static str,
    pub label: &'static str,
    pub color: &'static str,
    pub since: u64,
}

pub fn status(x: &Ws, agents: &[state::Agent], live: &[String]) -> Status {
    let a = agents.iter().find(|a| a.ws.as_deref() == Some(x.name.as_str()));
    let st = |rank, mk: style::Mark, since| Status { rank, icon: mk.icon, label: mk.label, color: mk.color, since };
    match a {
        Some(a) => match a.state {
            St::Waiting => st(0, style::WAITING, a.since),
            St::Working => st(1, style::WORKING, a.since),
            St::Done => st(2, style::DONE, a.since),
            St::Idle => st(3, style::IDLE, a.since),
        },
        None => {
            let ev = crate::watch::last_event(&x.name);
            let (ts, what) = ev.unwrap_or((x.touched.max(x.created), String::new()));
            if what.starts_with("упал") { st(0, style::CRASHED, ts) }
            else if live.iter().any(|l| l == &x.name) && what.starts_with("закрылся") { st(4, style::CLOSED, ts) }
            else if live.iter().any(|l| l == &x.name) { st(4, style::START, x.touched.max(x.created)) }
            else { st(5, style::SLEEP, ts) }
        }
    }
}

/// Самое свежее время изменения среди файлов (и содержимого папок) — по нему панели решают, перечитывать ли.
pub fn stamp_of(files: &[PathBuf]) -> (SystemTime, usize) {
    let mut newest = SystemTime::UNIX_EPOCH;
    let mut n = 0;
    let mut see = |p: &Path| if let Ok(m) = std::fs::metadata(p).and_then(|m| m.modified()) { newest = newest.max(m); n += 1; };
    for f in files {
        see(f);
        if f.is_dir() {
            if let Ok(rd) = std::fs::read_dir(f) { for e in rd.flatten() { see(&e.path()); } }
        }
    }
    (newest, n)
}

/// Фокус — обратно в панель агента бота.
pub fn back(bot: &str) {
    let _ = tmux::run(&["select-pane", "-t", &tmux::agent_pane(bot)]);
}

pub fn col(c: &Colors, k: &str) -> Color {
    style::col(c, k)
}

/// Окно списка: с какой строки показывать, чтобы выбранный пункт (строки from..to) был виден.
pub fn scroll(from: usize, to: usize, height: usize, keep: usize) -> usize {
    if to > keep + height { to - height } else if from < keep { from } else { keep }
}

// ---------- правая панель: воркеры, джобы, аккаунт ----------

struct Item {
    ws: String,   // имя пространства — по нему открываем
    name: String, // что показываем: название (r) или имя
    st: Status,
    rec: Ws,      // запись реестра — для запроса MR (папка, окружение профиля)
    branch: Option<String>,
    mr: Option<crate::gitinfo::Mr>,
    model: String, // nest new --model; пусто — по умолчанию
}

struct Job {
    n: u32,
    spec: String,
    last: Option<(u64, String, String)>, // когда, quiet|answer|fail|run, ответ
    unread: bool,                        // ответ ещё лежит в «Нужно тебе»
}

#[derive(Default)]
struct Data {
    items: Vec<Item>,
    jobs: Vec<Job>,
    projects: Vec<(crate::bots::Project, bool)>, // projects.md бота; есть ли папка
    account: String,
    login: (String, &'static str),
    limits: Vec<crate::limits::Seen>,
    mcp: Vec<String>,
    context: String, // «контекст 180K / 1M · сжатие 200K» — разговор самого бота (state::context)
    memory: (usize, usize), // MEMORY.md бота: символы, порог уборки (bots::tidy_limit; 0 — выкл)
    docker: (String, bool), // Docker профиля бота: «3 ▲ · 1.2 ГБ» / «спит»; работает ли
    missing: bool, // бота нет в реестре
}

fn load(bot: &str) -> Data {
    let Some(w) = reg::load(bot) else { return Data { missing: true, ..Default::default() } };
    let agents = state::all();
    let live: Vec<String> = tmux::sessions().into_iter().map(|s| s.name).collect();
    let mut items: Vec<Item> = reg::all().into_iter().filter(|x| x.parent == bot).map(|x| {
        let branch = crate::gitinfo::branch(&x.dir);
        // MR из кэша — только если он про ту же ветку
        let mr = branch.as_ref().and_then(|b| crate::gitinfo::cached(&x.name).filter(|c| &c.1 == b)).and_then(|c| c.2);
        Item {
            name: if x.title.is_empty() { x.name.clone() } else { x.title.clone() },
            st: status(&x, &agents, &live),
            model: crate::util::safe_text(&reg::text(&x.name, "model"), false),
            ws: x.name.clone(),
            rec: x,
            branch,
            mr,
        }
    }).collect();
    items.sort_by(|a, b| a.st.rank.cmp(&b.st.rank).then(a.name.cmp(&b.name)));
    let inbox = crate::inbox::all();
    let jobs = crate::bots::jobs(bot).into_iter().map(|(n, spec, task)| Job {
        last: crate::bots::last(bot, n),
        unread: inbox.iter().any(|i| i.bot == bot && i.task == task),
        n, spec,
    }).collect();
    let projects_dir = crate::util::expand(&crate::profile::get(&w.profile_name()).projects);
    let projects = crate::bots::projects(Path::new(&w.dir)).into_iter().map(|p| {
        let at = if p.path.is_empty() { projects_dir.join(&p.name) } else { crate::util::expand(&p.path) };
        let ok = at.is_dir();
        (p, ok)
    }).collect();
    let memory = (crate::bots::memory_size(Path::new(&w.dir)), crate::bots::tidy_limit());
    let mut d = Data { items, jobs, projects, memory, ..Default::default() };
    let sid = agents.iter().find(|a| a.ws.as_deref() == Some(bot)).map(|a| a.session.clone()).unwrap_or_else(|| w.session.clone());
    if let Some((used, size)) = state::context(&sid) {
        d.context = format!("{}{}", state::tokens(used), if size > 0 { format!(" / {}", state::tokens(size)) } else { String::new() });
        let c = crate::agents::compact_for(true);
        if c > 0 { d.context.push_str(&format!(" · сжатие {}", state::tokens(c))); }
    }
    if let Some(acc) = w.account() {
        let i = crate::accinfo::get(&acc);
        d.account = acc.name.clone();
        d.login = i.login_short();
        d.limits = i.limits;
    }
    // Docker профиля: спящий демон не будим (systemctl show), у работающего — список контейнеров по API
    if let Some(dk) = crate::docker::status(&[w.profile_name()], false).pop() {
        d.docker = (crate::docker::short(&dk), dk.running());
    }
    d.mcp = crate::mcp::for_ws(&w).into_iter().map(|(_, s)| {
        if s.note.is_empty() { s.name } else { format!("{} ({})", s.name, s.note) }
    }).collect();
    d
}

fn files_of(bot: &str) -> Vec<PathBuf> {
    let mut v = vec![crate::util::agents_dir(), crate::util::data_dir().join("workspaces"),
                     crate::util::data_dir().join("inbox"), crate::gitinfo::cache_dir(),
                     crate::util::state_dir().join("events"), crate::util::state_dir().join("limits")];
    if let Some(w) = reg::load(bot) {
        let d = Path::new(&w.dir);
        v.extend([d.join("jobs"), d.join("MEMORY.md"), d.join(".mcp.json"), d.join(".claude/settings.local.json"), d.join(".codex/config.toml"), d.join("projects.md")]);
        v.push(crate::docker::pidfile(&w.profile_name())); // dockerd профиля поднялся / ушёл
        if let Some(a) = w.account() {
            v.push(a.claude_json());
            v.push(a.config_dir().join("config.toml"));
        }
    }
    v
}

/// Когда следующий запуск джоб бота (unix-время; нет таймера или он не запланирован — нет записи):
/// один вызов systemctl на все таймеры бота.
pub fn next_runs(bot: &str, ns: &[u32]) -> HashMap<u32, u64> {
    if ns.is_empty() { return HashMap::new(); }
    let units: Vec<String> = ns.iter().map(|n| format!("nest-bot-{bot}-{n}.timer")).collect();
    let out = Command::new("systemctl").args(["--user", "show", "--timestamp=unix", "-p", "Id,NextElapseUSecRealtime"])
        .args(&units).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    parse_next(bot, &text)
}

fn parse_next(bot: &str, text: &str) -> HashMap<u32, u64> {
    let mut m = HashMap::new();
    let pre = format!("nest-bot-{bot}-");
    for block in text.split("\n\n") {
        let get = |k: &str| block.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("");
        let n = get("Id=").strip_prefix(pre.as_str()).and_then(|x| x.strip_suffix(".timer")).and_then(|x| x.parse::<u32>().ok());
        let t = get("NextElapseUSecRealtime=").trim_start_matches('@').parse::<u64>().ok();
        if let (Some(n), Some(t)) = (n, t) { m.insert(n, t); }
    }
    m
}

/// «Mon..Fri *-*-* 09:00» → «будни 09:00» — как его задают в `nest bot every`.
/// Символы коротко: 850, 3,1K, 12K.
fn chars(n: usize) -> String {
    if n < 1000 { n.to_string() }
    else if n < 10_000 { format!("{:.1}K", n as f64 / 1000.0).replace(".0K", "K").replace('.', ",") }
    else { format!("{}K", (n + 500) / 1000) }
}

pub fn human_spec(spec: &str) -> String {
    let s = spec.trim();
    if s == "hourly" { return "каждый час".into(); }
    let time = s.split_whitespace().last().filter(|t| t.contains(':')).unwrap_or("");
    let days = s.split_whitespace().next().unwrap_or("");
    let ru = [("Mon", "пн"), ("Tue", "вт"), ("Wed", "ср"), ("Thu", "чт"), ("Fri", "пт"), ("Sat", "сб"), ("Sun", "вс")];
    let day = match days {
        "Mon..Fri" => Some("будни".to_string()),
        "Sat,Sun" => Some("выходные".to_string()),
        "*-*-*" => Some("ежедневно".to_string()),
        d => ru.iter().find(|(e, _)| *e == d).map(|(_, r)| r.to_string()),
    };
    match day {
        Some(d) if !time.is_empty() => format!("{d} {time}"),
        _ => s.to_string(),
    }
}

/// Итог джобы: значок, слово, цвет.
fn job_mark(j: &Job) -> (&'static str, &'static str, &'static str) {
    mark(j.last.as_ref(), j.unread)
}

/// Итог последнего запуска (bots::last) значком, словом и ключом цвета; unread — ответ ещё в «Нужно тебе».
pub fn mark(last: Option<&(u64, String, String)>, unread: bool) -> (&'static str, &'static str, &'static str) {
    match last.map(|l| l.1.as_str()) {
        Some("quiet") => ("✓", "тихо", "green"),
        Some("answer") if unread => ("◐", "ответ ждёт", "yellow"),
        Some("answer") => ("◐", "ответ", "accent"),
        Some("fail") => ("✗", "упал", "red"),
        // запуск идёт; дольше получаса — его оборвали (TimeoutStartSec службы — 30 мин)
        Some("run") if last.map(|l| now().saturating_sub(l.0) > 1800).unwrap_or(false) => ("✗", "прерван", "red"),
        Some("run") => ("…", "идёт", "yellow"),
        _ => ("·", "не было", "muted"),
    }
}

/// `nest bot last <бот> <n>` и окно по Enter на джобе: задача, итог и ответ последнего запуска.
pub fn job_report(bot: &str, n: u32) -> String {
    let Some((_, spec, task)) = crate::bots::jobs(bot).into_iter().find(|j| j.0 == n) else {
        return format!("у «{bot}» нет задачи {n}\n");
    };
    let mut s = format!("{bot} · задача {n} · {}\n{task}\n\n", human_spec(&spec));
    match crate::bots::last(bot, n) {
        None => s.push_str("ещё не запускалась (r в панели бота или nest run — запустить сейчас)\n"),
        Some((ts, st, answer)) => {
            let word = match st.as_str() {
                "quiet" => "тихо — сказать нечего",
                "answer" => "есть ответ (он же в «Нужно тебе»)",
                "fail" => "упал",
                "run" => "идёт сейчас",
                _ => "?",
            };
            s.push_str(&format!("последний запуск: {} ({} назад) — {word}\n\n{}\n", stamp(ts), age(ts), answer.trim()));
        }
    }
    s
}

/// Enter на джобе: ответ во всплывающем окне tmux поверх всего окна бота (панель узкая), q — закрыть.
fn show_job(bot: &str, n: u32) {
    let client = tmux::run(&["list-clients", "-t", &format!("={bot}"), "-F", "#{client_name}"])
        .and_then(|o| o.lines().next().map(str::to_string));
    let Some(client) = client else { return };
    let exe = crate::util::nest_bin();
    let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let cmd = format!("{} bot last {} {n} | less -R -Ps'q — закрыть'", q(&exe), q(bot));
    let title = format!(" {bot} · задача {n} ");
    // tmux-клиент команды ждёт, пока окно закроют, — не держим панель
    std::thread::spawn(move || {
        let _ = tmux::run(&["display-popup", "-c", &client, "-w", "80%", "-h", "70%", "-T", &title, "-E", &cmd]);
    });
}

/// r на джобе: запустить сейчас — той же службой systemd, что и по таймеру (с её лимитом памяти);
/// службы нет — `nest run` отдельным процессом. Итог появится в панели (jobs/<n>.last).
fn start_job(bot: &str, n: u32) {
    let unit = format!("nest-bot-{bot}-{n}.service");
    if crate::bots::units_dir().join(&unit).is_file() {
        crate::util::fire("systemctl", &["--user", "start", "--no-block", &unit]);
        return;
    }
    let exe = crate::util::nest_bin();
    let _ = Command::new("setsid").args([exe.as_str(), "run", bot, &n.to_string()])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn();
}

struct App {
    busy: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>, // MR спрашиваются сейчас
    bot: String,
    data: Data,
    sel: usize,  // воркеры, потом джобы
    keep: usize, // первая показанная строка списка (прокрутка)
    hits: Vec<(u16, usize)>, // (y, пункт) — строки, по которым можно кликнуть
    next: HashMap<u32, u64>,
    c: Colors,
}

impl App {
    fn col(&self, k: &str) -> Color {
        col(&self.c, k)
    }
    fn total(&self) -> usize {
        self.data.items.len() + self.data.jobs.len()
    }
    fn job(&self, i: usize) -> Option<&Job> {
        i.checked_sub(self.data.items.len()).and_then(|j| self.data.jobs.get(j))
    }
}

fn run(bot: &str) -> std::io::Result<()> {
    let mut app = App { busy: Default::default(), bot: bot.to_string(), data: load(bot), sel: 0, keep: 0, hits: vec![], next: HashMap::new(), c: Colors::load() };
    let files = files_of(bot);
    let mut seen = stamp_of(&files);
    let mut loaded = Instant::now();
    let jobs_of = |d: &Data| d.jobs.iter().map(|j| j.n).collect::<Vec<u32>>();
    app.next = next_runs(bot, &jobs_of(&app.data));
    let mut asked = Instant::now();
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), event::EnableMouseCapture);
    let result = loop {
        if let Err(e) = terminal.draw(|f| { draw(f, &mut app); crate::util::scrub(f.buffer_mut()) }) {
            break Err(e);
        }
        ask_mr(&app);
        if event::poll(Duration::from_secs(2))? {
            let last = app.total().saturating_sub(1);
            // (пункт, действие): 'o' — открыть / показать ответ, 'r' — запустить джобу, 'm' — MR в браузере
            let act: Option<(usize, char)> = match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                    KeyCode::Char('q') | KeyCode::Char('й') => {
                        // убрать у этого бота (вернуть — Ctrl+B S или nest side on --right)
                        set_shown(bot, false, false);
                        break Ok(());
                    }
                    KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('о') => { app.sel = (app.sel + 1).min(last); None }
                    KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('л') => { app.sel = app.sel.saturating_sub(1); None }
                    KeyCode::Home | KeyCode::Char('g') => { app.sel = 0; None }
                    KeyCode::End | KeyCode::Char('G') => { app.sel = last; None }
                    KeyCode::Enter => Some((app.sel, 'o')),
                    KeyCode::Char('r') | KeyCode::Char('к') => Some((app.sel, 'r')),
                    KeyCode::Char('o') | KeyCode::Char('щ') => Some((app.sel, 'm')),
                    KeyCode::Esc => { back(bot); None }
                    _ => None,
                },
                Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                    app.hits.iter().find(|(y, _)| *y == m.row).map(|(_, i)| (*i, 'o'))
                }
                Event::Mouse(m) if m.kind == MouseEventKind::ScrollDown => { app.sel = (app.sel + 1).min(last); None }
                Event::Mouse(m) if m.kind == MouseEventKind::ScrollUp => { app.sel = app.sel.saturating_sub(1); None }
                _ => None,
            };
            if let Some((i, what)) = act {
                app.sel = i;
                if let Some(j) = app.job(i) {
                    match what {
                        'r' => start_job(bot, j.n),
                        _ => show_job(bot, j.n),
                    }
                } else if what == 'm' {
                    if let Some(url) = app.data.items.get(i).and_then(|it| it.mr.as_ref()).map(|m| m.url.clone()).filter(|u| u.starts_with("https://")) {
                        crate::util::fire("xdg-open", &[&url]);
                    }
                } else if what == 'o' {
                    if let Some(it) = app.data.items.get(i) { crate::ws::open(&it.ws); }
                    back(bot); // клавиатура — снова агенту бота, не панели
                }
            }
        }
        let now_files = stamp_of(&files);
        if now_files != seen || loaded.elapsed() >= Duration::from_secs(30) {
            seen = now_files;
            let before = jobs_of(&app.data);
            app.data = load(bot);
            app.sel = app.sel.min(app.total().saturating_sub(1));
            loaded = Instant::now();
            // следующий запуск: раз в 60 с, сразу — если сменился список джоб или джоба только что отработала
            if before != jobs_of(&app.data) || asked.elapsed() >= Duration::from_secs(60) {
                app.next = next_runs(bot, &jobs_of(&app.data));
                asked = Instant::now();
            }
        }
    };
    let _ = execute!(std::io::stdout(), event::DisableMouseCapture);
    ratatui::restore();
    result
}

/// MR воркеров — фоном: у кого есть ветка и кэш устарел (MR_EVERY) или он про другую ветку, и кого не
/// спрашивают уже сейчас. Панель есть только пока окно бота открыто — значит, и спрашиваем только тогда.
fn ask_mr(app: &App) {
    for it in &app.data.items {
        let Some(b) = it.branch.clone() else { continue };
        if !crate::gitinfo::stale(&it.ws, &b) { continue; }
        let Ok(mut busy) = app.busy.lock() else { continue };
        if !busy.insert(it.ws.clone()) { continue; }
        let (w, set) = (it.rec.clone(), app.busy.clone());
        std::thread::spawn(move || {
            crate::gitinfo::fetch(&w, &b);
            if let Ok(mut s) = set.lock() { s.remove(&w.name); }
        });
    }
}

/// MR коротко: «!123», «!123 черн.», «!123 слит», «!123 закр.» + пайплайн ✓ ✗ ◐ + одобрения «+2».
fn mr_spans(m: &crate::gitinfo::Mr, app: &App, bg: Style) -> Vec<Span<'static>> {
    let (word, c) = match m.state.as_str() {
        "draft" => (" черн.", "muted"),
        "merged" => (" слит", "magenta"),
        "closed" => (" закр.", "muted"),
        _ => ("", "accent"),
    };
    let mut v = vec![Span::styled(format!("{}{word}", m.num), bg.fg(app.col(c)))];
    match m.pipe.as_str() {
        "ok" => v.push(Span::styled(" ✓", bg.fg(app.col("green")))),
        "fail" => v.push(Span::styled(" ✗", bg.fg(app.col("red")))),
        "run" => v.push(Span::styled(" ◐", bg.fg(app.col("yellow")))),
        _ => {}
    }
    if m.approvals > 0 {
        v.push(Span::styled(format!(" +{}", m.approvals), bg.fg(app.col("green"))));
    }
    v
}

fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let w = area.width as usize;
    let c = &app.c;
    let muted = style::muted(c);
    app.hits.clear();
    let d = &app.data;
    if d.missing {
        f.render_widget(Paragraph::new(Line::styled(format!(" бота «{}» нет в nest", app.bot), muted)), area);
        return;
    }
    // низ: аккаунт, лимиты, MCP, Docker, подсказка
    let lab = |t: &str| Span::styled(format!(" {t:<7}"), muted);
    let mut foot: Vec<Line> = vec![style::section(c, "аккаунт", vec![], w)];
    if !d.account.is_empty() {
        foot.push(Line::from(vec![Span::raw(" "), Span::styled(style::cut(&d.account, w.saturating_sub(2)), Style::new().add_modifier(Modifier::BOLD))]));
    }
    if !d.login.0.is_empty() {
        let k = match d.login.1 { "ok" => "green", "warn" => "yellow", _ => "red" };
        foot.push(Line::from(vec![lab("вход"), Span::styled(style::cut(d.login.0.trim_start_matches("вход · "), w.saturating_sub(9)), style::fg(c, k))]));
    }
    if d.limits.is_empty() && !d.account.is_empty() {
        foot.push(Line::from(vec![lab("лимиты"), Span::styled("ещё не видел", muted)]));
    }
    for l in &d.limits {
        let reset = l.resets != 0 && l.resets <= now();
        let used = if reset { 0.0 } else { l.used };
        let k = if used >= 85.0 { "red" } else if used >= 60.0 { "yellow" } else { "green" };
        let name = if l.name.starts_with('5') { "5ч" } else if l.name.starts_with("нед") { "неделя" } else { &l.name };
        let n = 8usize;
        let fill = ((used / 100.0 * n as f64).round() as usize).min(n);
        let when = if reset { "сброшен".to_string() } else if l.resets > 0 { format!("↻ {}", stamp(l.resets)) } else { String::new() };
        // узко — сначала уходит время сброса
        let right = if w >= 9 + n + 5 + when.chars().count() + 2 { vec![Span::styled(format!("{when} "), muted)] } else { vec![] };
        foot.push(style::spread(vec![
            lab(name),
            Span::styled("▰".repeat(fill), style::fg(c, k)),
            Span::styled("▱".repeat(n - fill), style::border(c)),
            Span::styled(format!(" {:>3.0}%", used), style::fg(c, k)),
        ], right, w, Style::new()));
    }
    if !d.context.is_empty() {
        foot.push(Line::from(vec![Span::styled(" контекст ", muted), Span::raw(style::cut(&d.context, w.saturating_sub(10)))]));
    }
    if d.memory.0 > 0 {
        // выше порога — ночью бот её уберёт (nest bot tidy — сейчас)
        let over = d.memory.1 > 0 && d.memory.0 > d.memory.1;
        foot.push(Line::from(vec![lab("память"), Span::styled(chars(d.memory.0), if over { style::fg(c, "yellow") } else { Style::new() })]));
    }
    let mcp = if d.mcp.is_empty() { "нет".to_string() } else { d.mcp.join(", ") };
    foot.push(Line::from(vec![lab("MCP"), Span::styled(style::cut(&mcp, w.saturating_sub(9)), if d.mcp.is_empty() { muted } else { Style::new() })]));
    if !d.docker.0.is_empty() {
        let st = if d.docker.1 { Style::new() } else { muted };
        foot.push(Line::from(vec![lab("Docker"), Span::styled(style::cut(&d.docker.0, w.saturating_sub(9)), st)]));
    }
    let has_mr = d.items.get(app.sel).map(|it| it.mr.is_some()).unwrap_or(false);
    let hint = if app.job(app.sel).is_some() { "Enter ответ · r запустить · q убрать" }
               else if has_mr { "Enter открыть · o MR · q убрать" } else { "Enter открыть · q убрать" };
    foot.push(Line::styled("─".repeat(w), style::border(c)));
    foot.push(style::hints(c, "", hint, w));

    // список: (строка, пункт) — воркеры, потом джобы
    let mut body: Vec<(Line, Option<usize>)> = vec![(Line::raw(""), None)];
    let cnt = |lab: &str| d.items.iter().filter(|i| i.st.label == lab).count();
    let sum = style::counts(c, &[(style::WAITING, cnt(style::WAITING.label) + cnt(style::CRASHED.label)),
                                 (style::WORKING, cnt(style::WORKING.label)), (style::DONE, cnt(style::DONE.label))]);
    let right = if sum.is_empty() { vec![Span::styled(d.items.len().to_string(), muted)] } else { sum };
    body.push((style::section(c, "воркеры", right, w), None));
    body.push((Line::raw(""), None));
    if d.items.is_empty() {
        body.push((Line::styled(" пока нет — бот заводит их", muted), None));
        body.push((Line::styled(" командой nest new <имя> -- задача", muted), None));
    }
    for (i, it) in d.items.iter().enumerate() {
        let on = i == app.sel;
        let bg = style::sel(c, on);
        let sc = bg.fg(col(c, it.st.color));
        let mut left = vec![style::bar(c, on), Span::styled(format!("{} ", it.st.icon), sc),
                        Span::styled(it.name.clone(), bg.add_modifier(Modifier::BOLD))];
        let name_w = style::width(&left);
        let time = Span::styled(format!("{:>3} ", age(it.st.since)), bg.patch(muted));
        // одна строка: значок, имя, ветка (muted, уходит первой), MR, время
        let mr = it.mr.as_ref().map(|m| mr_spans(m, app, bg)).unwrap_or_default();
        let mr_w = style::width(&mr);
        let mut right = Vec::new();
        if mr_w > 0 && w >= name_w + mr_w + 6 { right.extend(mr); right.push(Span::raw(" ")); }
        right.push(time);
        let mut room = w.saturating_sub(name_w + style::width(&right) + 3);
        // модель воркера (если задана) — перед веткой, уходит последней
        if !it.model.is_empty() && room >= 6 {
            let m = style::cut(&it.model, room - 2);
            room = room.saturating_sub(m.chars().count() + 2);
            left.push(Span::styled(format!("  {m}"), muted));
        }
        if let Some(b) = it.branch.as_ref().filter(|_| room >= 6) {
            left.push(Span::styled(format!("  {}", style::cut(b, room)), muted));
        }
        body.push((style::spread(left, right, w, bg), Some(i)));
    }
    body.push((Line::raw(""), None));
    body.push((Line::raw(""), None));
    body.push((style::section(c, "джобы", vec![Span::styled(d.jobs.len().to_string(), muted)], w), None));
    body.push((Line::raw(""), None));
    if d.jobs.is_empty() {
        body.push((Line::styled(" нет — бот ставит их сам:", muted), None));
        body.push((Line::styled(" nest bot every <бот> «когда» …", muted), None));
    }
    for (k, j) in d.jobs.iter().enumerate() {
        let i = d.items.len() + k;
        let on = i == app.sel;
        let bg = style::sel(c, on);
        let (icon, _, color) = job_mark(j);
        let next = app.next.get(&j.n).map(|t| format!("→ {} ", stamp(*t))).unwrap_or_else(|| "без таймера ".into());
        body.push((style::spread(vec![
            style::bar(c, on),
            Span::styled(format!("{icon} "), bg.fg(col(c, color))),
            Span::styled(format!("{} ", j.n), bg.patch(muted)),
            Span::styled(human_spec(&j.spec), bg.add_modifier(Modifier::BOLD)),
        ], vec![Span::styled(next, bg.patch(muted))], w, bg), Some(i)));
    }

    // проекты (projects.md) — только показать
    body.push((Line::raw(""), None));
    body.push((Line::raw(""), None));
    body.push((style::section(c, "проекты", vec![Span::styled(d.projects.len().to_string(), muted)], w), None));
    body.push((Line::raw(""), None));
    if d.projects.is_empty() {
        body.push((Line::styled(" нет — опиши боту проект, он", muted), None));
        body.push((Line::styled(" склонирует и впишет в projects.md", muted), None));
    }
    for (p, ok) in &d.projects {
        let mark = if *ok { Span::styled("", muted) } else { Span::styled("нет папки ", style::fg(c, "yellow")) };
        body.push((style::spread(vec![Span::raw("   "), Span::styled(p.name.clone(), Style::new().add_modifier(Modifier::BOLD))],
                                 vec![mark], w, Style::new()), None));
        let sub = if !p.note.is_empty() { &p.note } else { &p.remote };
        if !sub.is_empty() { body.push((Line::styled(format!("   {}", style::cut(sub, w.saturating_sub(4))), muted), None)); }
    }

    // прокрутка: выбранный пункт — на экране
    let body_h = (area.height as usize).saturating_sub(foot.len() + 1);
    let from = body.iter().position(|(_, i)| *i == Some(app.sel)).unwrap_or(0);
    let to = body.iter().rposition(|(_, i)| *i == Some(app.sel)).map(|x| x + 1).unwrap_or(0);
    app.keep = scroll(if from <= 3 { 0 } else { from }, to, body_h, app.keep).min(body.len().saturating_sub(body_h.min(body.len())));
    let shown: Vec<(Line, Option<usize>)> = body.into_iter().skip(app.keep).take(body_h).collect();
    for (y, (_, i)) in shown.iter().enumerate() {
        if let Some(i) = i { app.hits.push((area.y + y as u16, *i)); }
    }
    f.render_widget(Paragraph::new(shown.into_iter().map(|x| x.0).collect::<Vec<_>>()), Rect { height: body_h as u16, ..area });
    let fy = area.y + area.height.saturating_sub(foot.len() as u16);
    f.render_widget(Paragraph::new(foot), Rect { y: fy, height: area.height.saturating_sub(fy - area.y), ..area });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_chars() {
        assert_eq!([chars(850), chars(3100), chars(3000), chars(3149), chars(12_400)], ["850", "3,1K", "3K", "3,1K", "12K"]);
    }

    #[test]
    fn plan_widths() {
        // уже 100 колонок — ничего; 100–~146 — только правая; шире — обе; правая выключена — левая с ~105
        assert_eq!(plan(99, true, true), (None, None));
        assert_eq!(plan(100, true, true), (None, Some(34)));
        assert_eq!(plan(140, true, true), (None, Some(39)));
        assert_eq!(plan(160, true, true), (Some(27), Some(44)));
        assert_eq!(plan(110, true, false), (Some(24), None));
        assert_eq!(plan(200, false, true), (None, Some(46)));
    }

    #[test]
    fn spec_and_next() {
        assert_eq!(human_spec("Mon..Fri *-*-* 09:00"), "будни 09:00");
        assert_eq!(human_spec("*-*-* 21:00"), "ежедневно 21:00");
        assert_eq!(human_spec("Mon *-*-* 10:00"), "пн 10:00");
        assert_eq!(human_spec("hourly"), "каждый час");
        assert_eq!(human_spec("*:0/15"), "*:0/15");
        let t = "Id=nest-bot-b-1.timer\nNextElapseUSecRealtime=@1796410800\n\nId=nest-bot-b-2.timer\nNextElapseUSecRealtime=\n";
        let m = parse_next("b", t);
        assert_eq!(m.get(&1), Some(&1796410800));
        assert_eq!(m.get(&2), None);
    }
}
