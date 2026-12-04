// Панель бота: окно бота (tmux-сессия) делится — слева агент (~65%), справа `nest side <бот>`:
// его воркеры (пространства с parent = бот) со статусом, временем и строкой ответа/задачи, внизу
// лимиты аккаунта бота и его MCP. Enter или клик по воркеру — открыть его окно.
//
// Панель живёт, только пока окно бота открыто: её ставит и убирает `nest side fit <сессия>` из хуков
// tmux (client-attached / -resized / -detached, pane-exited — tmux.conf). Окно уже 100 колонок —
// панели нет. Выключить у бота: Ctrl+B S, q в самой панели или `nest side off <бот>` (поле side_off).
//
// Агентская панель помечена @nest_agent, панель side — @nest_side: send/capture адресуют агента
// явно (tmux::agent_pane), иначе текст мог бы уйти в панель side, если в фокусе она.
// Обновление: раз в 2 с сверяет время изменения файлов состояния (агенты, реестр, события воркеров,
// лимиты, файлы MCP) и перечитывает данные, только если что-то поменялось (и раз в 30 с — на всякий
// случай). Агентов, сети и tmux на каждом шаге не зовёт.
use crate::reg::{self, Ws};
use crate::state::{self, St};
use crate::tmux;
use crate::util::{age, clip, now, stamp, Colors};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Уже этого — без панели (чату агента нужно место).
const MIN_COLS: u32 = 100;
/// Доля окна под панель.
const SIDE_PCT: &str = "35%";

/// Бот: отмечен в реестре или лежит в папке ботов своего профиля.
pub fn is_bot(w: &Ws) -> bool {
    w.bot || (!w.dir.is_empty() && Path::new(&w.dir).starts_with(crate::bots::bots_dir(&w.profile_name())))
}

pub fn cli(rest: &[&str]) -> i32 {
    match rest {
        ["fit", name] => { fit(name); 0 }
        ["toggle", name] => switch(name, None),
        ["on", name] => switch(name, Some(true)),
        ["off", name] => switch(name, Some(false)),
        [bot] => match run(bot) {
            Ok(()) => 0,
            Err(e) => { eprintln!("nest: {e}"); 1 }
        },
        _ => {
            eprintln!("nest side <бот>                панель (её ставит tmux в окне бота)\n\
                       nest side on|off|toggle <бот>  панель в окне бота: включить / выключить");
            2
        }
    }
}

/// Включить / выключить панель у бота (None — наоборот) и сразу поправить открытое окно.
fn switch(name: &str, on: Option<bool>) -> i32 {
    let Some(mut w) = reg::load(name) else {
        eprintln!("nest: нет пространства «{name}»");
        return 1;
    };
    if !is_bot(&w) {
        eprintln!("nest: «{name}» — не бот, панели у него нет");
        return 1;
    }
    w.side_off = !on.unwrap_or(w.side_off);
    reg::save(&w);
    fit(name);
    println!("панель бота «{name}»: {}", if w.side_off { "выключена" } else { "включена" });
    0
}

/// Поставить или убрать панель по обстоятельствам. Зовут хуки tmux — бывает по два сразу
/// (attached + resized), поэтому под замком: иначе панелей стало бы две.
pub fn fit(name: &str) {
    let lock = crate::util::state_dir().join(format!("side-{name}.lock"));
    let _ = std::fs::create_dir_all(crate::util::state_dir());
    let Ok(f) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock) else { return };
    if f.lock().is_err() { return; }
    let panes = tmux::panes(name);
    let sides: Vec<&(String, bool, bool)> = panes.iter().filter(|p| p.2).collect();
    let agents: Vec<&(String, bool, bool)> = panes.iter().filter(|p| !p.2).collect();
    if panes.is_empty() { return; }
    let kill = |sides: &[&(String, bool, bool)]| for s in sides { let _ = tmux::run(&["kill-pane", "-t", &s.0]); };
    if agents.is_empty() {
        kill(&sides); // агент и его оболочка ушли — панель одна держала бы сессию «живой»
        return;
    }
    let info = tmux::run(&["display-message", "-p", "-t", &format!("={name}:"), "#{window_width}\t#{session_attached}\t#{@nest_side_t}"])
        .unwrap_or_default();
    let f: Vec<&str> = info.trim().split('\t').collect();
    let width: u32 = f.first().and_then(|x| x.parse().ok()).unwrap_or(0);
    let attached: u32 = f.get(1).and_then(|x| x.parse().ok()).unwrap_or(0);
    let made: u64 = f.get(2).and_then(|x| x.parse().ok()).unwrap_or(0);
    let want = reg::load(name).map(|w| is_bot(&w) && !w.side_off).unwrap_or(false) && attached > 0 && width >= MIN_COLS;
    if !want {
        kill(&sides);
        return;
    }
    // панель уже есть; или её только что поставили и она сразу закрылась (упала) — не по кругу
    if !sides.is_empty() || now().saturating_sub(made) < 5 {
        return;
    }
    let agent = agents.iter().find(|p| p.1).unwrap_or(&agents[0]);
    if !agent.1 { tmux::mark_agent(&agent.0); } // старая сессия: пометить агента, пока он один
    let exe = std::env::current_exe().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|_| "nest".into());
    let sock = format!("NEST_TMUX={}", tmux::socket());
    // -d: фокус остаётся у агента; несколько аргументов — tmux запускает без shell
    if let Some(id) = tmux::run(&["split-window", "-d", "-h", "-l", SIDE_PCT, "-t", &agent.0, "-e", &sock,
                                  "-P", "-F", "#{pane_id}", &exe, "side", name]) {
        let _ = tmux::run(&["set-option", "-p", "-t", id.trim(), "@nest_side", "1"]);
        let _ = tmux::run(&["set-option", "-t", &format!("={name}"), "@nest_side_t", &now().to_string()]);
    }
}

// ---------- сама панель ----------

struct Item {
    ws: String,   // имя пространства — по нему открываем
    name: String, // что показываем: название (r) или имя
    icon: &'static str,
    label: &'static str,
    color: &'static str,
    since: u64,
    line: String,
}

#[derive(Default)]
struct Data {
    items: Vec<Item>,
    account: String,
    login: (String, &'static str),
    limits: Vec<crate::limits::Seen>,
    mcp: Vec<String>,
    missing: bool, // бота нет в реестре
}

fn load(bot: &str) -> Data {
    let Some(w) = reg::load(bot) else { return Data { missing: true, ..Default::default() } };
    let agents = state::all();
    let live: Vec<String> = tmux::sessions().into_iter().map(|s| s.name).collect();
    let mut items: Vec<(u8, Item)> = reg::all().into_iter().filter(|x| x.parent == bot).map(|x| {
        let a = agents.iter().find(|a| a.ws.as_deref() == Some(x.name.as_str()));
        let ev = crate::watch::last_event(&x.name);
        let task = a.map(|a| a.task.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| x.task.clone());
        let first = |s: &str| s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();
        let (rank, icon, label, color, since, line) = match a {
            Some(a) => match a.state {
                St::Waiting => (0, "●", "ждёт тебя", "red", a.since, first(&a.msg)),
                St::Working => (1, "◐", "работает", "yellow", a.since, first(&task)),
                St::Done => (2, "✓", "готово", "green", a.since, first(if a.msg.is_empty() { &task } else { &a.msg })),
                St::Idle => (3, "○", "свободен", "muted", a.since, first(&task)),
            },
            None => {
                let (ts, what) = ev.clone().unwrap_or((x.touched.max(x.created), String::new()));
                if what.starts_with("упал") { (0, "✗", "упал", "red", ts, first(&task)) }
                else if live.contains(&x.name) && what.starts_with("закрылся") { (4, "■", "закрылся", "muted", ts, first(&task)) }
                else if live.contains(&x.name) { (4, "…", "запуск", "muted", x.touched.max(x.created), first(&task)) }
                else { (5, "☾", "спит", "muted", ts, first(&task)) }
            }
        };
        (rank, Item { ws: x.name.clone(), name: if x.title.is_empty() { x.name.clone() } else { x.title.clone() }, icon, label, color, since, line })
    }).collect();
    items.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.name.cmp(&b.1.name)));
    let mut d = Data { items: items.into_iter().map(|x| x.1).collect(), ..Default::default() };
    if let Some(acc) = w.account() {
        let i = crate::accinfo::get(&acc);
        d.account = acc.name.clone();
        d.login = i.login_short();
        d.limits = i.limits;
    }
    d.mcp = crate::mcp::for_ws(&w).into_iter().map(|(_, s)| {
        if s.note.is_empty() { s.name } else { format!("{} ({})", s.name, s.note) }
    }).collect();
    d
}

/// Что поменялось с прошлого раза: самое свежее время изменения среди файлов состояния.
fn files_of(bot: &str) -> Vec<PathBuf> {
    let mut v = vec![crate::util::agents_dir(), crate::util::data_dir().join("workspaces"),
                     crate::util::state_dir().join("events"), crate::util::state_dir().join("limits")];
    if let Some(w) = reg::load(bot) {
        let d = Path::new(&w.dir);
        v.extend([d.join(".mcp.json"), d.join(".claude/settings.local.json"), d.join(".codex/config.toml")]);
        if let Some(a) = w.account() {
            v.push(a.claude_json());
            v.push(a.config_dir().join("config.toml"));
        }
    }
    v
}

fn stamp_of(files: &[PathBuf]) -> (SystemTime, usize) {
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

struct App {
    bot: String,
    data: Data,
    sel: usize,
    top: u16,          // y первой строки списка (для клика)
    hits: Vec<(u16, usize)>, // (y, номер воркера) — строки, по которым можно кликнуть
    c: Colors,
}

impl App {
    fn col(&self, k: &str) -> Color {
        let (r, g, b) = self.c.rgb(k);
        Color::Rgb(r, g, b)
    }
}

fn run(bot: &str) -> std::io::Result<()> {
    let mut app = App { bot: bot.to_string(), data: load(bot), sel: 0, top: 0, hits: vec![], c: Colors::load() };
    let files = files_of(bot);
    let mut seen = stamp_of(&files);
    let mut loaded = Instant::now();
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), event::EnableMouseCapture);
    let result = loop {
        if let Err(e) = terminal.draw(|f| draw(f, &mut app)) {
            break Err(e);
        }
        if event::poll(Duration::from_secs(2))? {
            let open = match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                    KeyCode::Char('q') | KeyCode::Char('й') => {
                        // убрать насовсем у этого бота (вернуть — Ctrl+B S или nest side on)
                        if let Some(mut w) = reg::load(bot) { w.side_off = true; reg::save(&w); }
                        break Ok(());
                    }
                    KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('о') => { app.sel = (app.sel + 1).min(app.data.items.len().saturating_sub(1)); None }
                    KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('л') => { app.sel = app.sel.saturating_sub(1); None }
                    KeyCode::Enter => Some(app.sel),
                    KeyCode::Esc => { back(bot); None }
                    _ => None,
                },
                Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                    app.hits.iter().find(|(y, _)| *y == m.row).map(|(_, i)| *i)
                }
                Event::Mouse(m) if m.kind == MouseEventKind::ScrollDown => { app.sel = (app.sel + 1).min(app.data.items.len().saturating_sub(1)); None }
                Event::Mouse(m) if m.kind == MouseEventKind::ScrollUp => { app.sel = app.sel.saturating_sub(1); None }
                _ => None,
            };
            if let Some(i) = open {
                app.sel = i;
                if let Some(it) = app.data.items.get(i) { crate::ws::open(&it.ws); }
                back(bot); // клавиатура — снова агенту бота, не панели
            }
        }
        let now_files = stamp_of(&files);
        if now_files != seen || loaded.elapsed() >= Duration::from_secs(30) {
            seen = now_files;
            app.data = load(bot);
            app.sel = app.sel.min(app.data.items.len().saturating_sub(1));
            loaded = Instant::now();
        }
    };
    let _ = execute!(std::io::stdout(), event::DisableMouseCapture);
    ratatui::restore();
    result
}

/// Фокус — обратно в панель агента бота.
fn back(bot: &str) {
    let _ = tmux::run(&["select-pane", "-t", &tmux::agent_pane(bot)]);
}

fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let w = area.width as usize;
    let muted = Style::new().fg(app.col("muted"));
    let mut lines: Vec<Line> = Vec::new();
    app.hits.clear();
    let d = &app.data;
    if d.missing {
        f.render_widget(Paragraph::new(Line::styled(format!(" бота «{}» нет в nest", app.bot), muted)), area);
        return;
    }
    let busy = d.items.iter().filter(|i| i.label == "работает").count();
    let wait = d.items.iter().filter(|i| i.label == "ждёт тебя" || i.label == "упал").count();
    let mut head = vec![Span::styled(format!(" ⑂ воркеры · {}", d.items.len()), Style::new().fg(app.col("accent")).add_modifier(Modifier::BOLD))];
    if wait > 0 { head.push(Span::styled(format!("  ●{wait}"), Style::new().fg(app.col("red")))); }
    if busy > 0 { head.push(Span::styled(format!("  ◐{busy}"), Style::new().fg(app.col("yellow")))); }
    lines.push(Line::from(head));
    lines.push(Line::raw(""));
    // низ: аккаунт, лимиты, MCP, подсказка
    let mut foot: Vec<Line> = Vec::new();
    foot.push(Line::styled(clip(&format!(" ── {} ", if d.account.is_empty() { "аккаунт".into() } else { d.account.clone() }), w), muted));
    if !d.login.0.is_empty() {
        let c = match d.login.1 { "ok" => "green", "warn" => "yellow", _ => "red" };
        foot.push(Line::styled(clip(&format!(" {}", d.login.0), w), Style::new().fg(app.col(c))));
    }
    if d.limits.is_empty() && !d.account.is_empty() {
        foot.push(Line::styled(" лимиты: ещё не видел", muted));
    }
    for l in &d.limits {
        let reset = l.resets != 0 && l.resets <= now();
        let used = if reset { 0.0 } else { l.used };
        let c = if used >= 85.0 { "red" } else if used >= 60.0 { "yellow" } else { "green" };
        let name = if l.name.starts_with('5') { "5ч" } else if l.name.starts_with("нед") { "нед" } else { &l.name };
        let n = 8usize;
        let fill = ((used / 100.0 * n as f64).round() as usize).min(n);
        let when = if reset { "сброшен".to_string() } else if l.resets > 0 { format!("↻{}", stamp(l.resets)) } else { String::new() };
        foot.push(Line::from(vec![
            Span::styled(format!(" {name:<4}"), muted),
            Span::styled("▰".repeat(fill), Style::new().fg(app.col(c))),
            Span::styled("▱".repeat(n - fill), muted),
            Span::styled(format!(" {:>3.0}% ", used), Style::new().fg(app.col(c))),
            Span::styled(clip(&when, w.saturating_sub(19)), muted),
        ]));
    }
    let mcp = if d.mcp.is_empty() { "нет".to_string() } else { d.mcp.join(", ") };
    foot.push(Line::from(vec![Span::styled(" MCP ", muted), Span::raw(clip(&mcp, w.saturating_sub(6)))]));
    foot.push(Line::styled(clip(" Enter/клик открыть · q убрать", w), muted));
    // середина: воркеры по 2 строки, выбранный — на экране
    let room = (area.height as usize).saturating_sub(lines.len() + foot.len() + 1);
    let per = room / 2;
    if d.items.is_empty() {
        lines.push(Line::styled(" пока нет — бот заводит их", muted));
        lines.push(Line::styled(" командой nest new <имя> -- задача", muted));
    }
    let from = if per == 0 { app.sel } else if app.sel >= per { app.sel + 1 - per } else { 0 };
    app.top = lines.len() as u16;
    for (i, it) in d.items.iter().enumerate().skip(from).take(per.max(1)) {
        let on = i == app.sel;
        let bg = if on { Style::new().bg(app.col("surface")) } else { Style::new() };
        let c = Style::new().fg(app.col(it.color));
        let tail = format!(" {} {}", it.label, age(it.since));
        let name_w = w.saturating_sub(tail.chars().count() + 4);
        let mut l1 = vec![
            Span::styled(if on { "▸" } else { " " }, bg.fg(app.col("accent"))),
            Span::styled(format!("{} ", it.icon), bg.patch(c)),
            Span::styled(clip(&it.name, name_w), bg.add_modifier(Modifier::BOLD)),
            Span::styled(tail, bg.patch(c)),
        ];
        let used: usize = l1.iter().map(|s| s.content.chars().count()).sum();
        l1.push(Span::styled(" ".repeat(w.saturating_sub(used)), bg));
        let y = area.y + lines.len() as u16;
        app.hits.push((y, i));
        app.hits.push((y + 1, i));
        lines.push(Line::from(l1));
        lines.push(Line::styled(format!("   {}", clip(&it.line, w.saturating_sub(4))), muted));
    }
    let body_h = (area.height as usize).saturating_sub(foot.len());
    f.render_widget(Paragraph::new(lines), Rect { height: body_h as u16, ..area });
    let fy = area.y + body_h as u16;
    f.render_widget(Paragraph::new(foot), Rect { y: fy, height: area.height.saturating_sub(body_h as u16), ..area });
}
