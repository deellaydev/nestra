// Левая панель окна бота (`nest side --left <бот>`, её ставит side::fit): навигация по профилю бота.
// Сверху БОТЫ профиля, ниже АГЕНТЫ профиля — пространства без бота (свои проекты владельца). Каждый —
// одна строка: значок, имя, время (и у выбранного тоже; подробности — в окне или в главном экране nest). Enter или клик — открыть окно бота / агента (ws::open: открытое — перейти,
// спящее — поднять), фокус возвращается агенту бота. q — убрать панель у этого бота (Ctrl+B B — вернуть).
// Обновление — как у правой панели: по времени изменения файлов состояния, раз в 2 с.
use crate::util::NAME;
use crate::reg;
use crate::side::{self, back, col, stamp_of, status, Status};
use crate::style;
use crate::util::{age, Colors};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use std::time::{Duration, Instant};

struct Row {
    ws: String,
    name: String,
    st: Status,
    bot: bool,
    host: String, // другая машина (имя — «…@машина»); Enter — окно там
}

#[derive(Default)]
struct Data {
    profile: String,
    color: String,
    rows: Vec<Row>, // боты, потом агенты
    bots: usize,
}

fn load(bot: &str) -> Data {
    let Some(me) = reg::load(bot) else { return Data::default() };
    let profile = me.profile_name();
    let all: Vec<reg::Ws> = reg::all().into_iter().filter(|w| w.profile_name() == profile).collect();
    let agents = crate::state::all();
    let live: Vec<String> = crate::pty::list().into_iter().map(|s| s.name).collect();
    let row = |w: &reg::Ws, is_bot: bool| Row {
        ws: w.name.clone(),
        name: if w.title.is_empty() { w.name.clone() } else { w.title.clone() },
        st: status(w, &agents, &live),
        bot: is_bot,
        host: String::new(),
    };
    let mut bots: Vec<Row> = all.iter().filter(|w| side::is_bot(w)).map(|w| row(w, true)).collect();
    bots.sort_by(|a, b| a.name.cmp(&b.name));
    // агенты без бота: воркеры видны в правой панели своего бота, здесь не повторяем
    let mut free: Vec<Row> = all.iter().filter(|w| !side::is_bot(w) && w.parent.is_empty()).map(|w| row(w, false)).collect();
    free.sort_by(|a, b| a.st.rank.cmp(&b.st.rank).then(b.st.since.cmp(&a.st.since)));
    // того же профиля на других машинах — с @машина, после своих
    for x in crate::remote::items().into_iter().filter(|x| x.profile == profile && (x.bot || x.parent.is_empty())) {
        let m = x.mark();
        let r = Row { ws: x.name.clone(), name: format!("{}@{}", if x.title.is_empty() { &x.name } else { &x.title }, x.host),
                      st: Status { rank: x.rank(), icon: m.icon, label: m.label, color: m.color, since: x.since }, bot: x.bot, host: x.host };
        if r.bot { bots.push(r) } else { free.push(r) }
    }
    let n = bots.len();
    bots.extend(free);
    Data { color: crate::profile::get(&profile).color, profile, rows: bots, bots: n }
}

struct App {
    bot: String,
    data: Data,
    sel: usize,
    keep: usize,
    hits: Vec<(u16, usize)>,
    c: Colors,
}

pub fn run(bot: &str) -> std::io::Result<()> {
    let data = load(bot);
    let sel = data.rows.iter().position(|r| r.ws == bot).unwrap_or(0);
    let mut app = App { bot: bot.to_string(), data, sel, keep: 0, hits: vec![], c: Colors::load() };
    let files = vec![crate::util::agents_dir(), crate::util::data_dir().join("workspaces"), crate::util::state_dir().join("events"),
                     crate::remote::cache_dir()];
    let mut seen = stamp_of(&files);
    let mut loaded = Instant::now();
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), event::EnableMouseCapture);
    let result = loop {
        if let Err(e) = terminal.draw(|f| { draw(f, &mut app); crate::util::scrub(f.buffer_mut()) }) {
            break Err(e);
        }
        if event::poll(Duration::from_secs(2))? {
            let last = app.data.rows.len().saturating_sub(1);
            let open = match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                    KeyCode::Char('q') | KeyCode::Char('й') => {
                        side::set_shown(bot, true, false); // вернуть — Ctrl+B B или nest side on --left
                        break Ok(());
                    }
                    KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('о') => { app.sel = (app.sel + 1).min(last); None }
                    KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('л') => { app.sel = app.sel.saturating_sub(1); None }
                    KeyCode::Home | KeyCode::Char('g') => { app.sel = 0; None }
                    KeyCode::End | KeyCode::Char('G') => { app.sel = last; None }
                    KeyCode::Enter => Some(app.sel),
                    KeyCode::Char('w') | KeyCode::Char('ц') => {
                        crate::boards::open_bg(&app.data.profile, &format!("{bot}/")); // доски этого бота
                        None
                    }
                    KeyCode::Char('W') | KeyCode::Char('Ц') => {
                        crate::boards::open_bg(&app.data.profile, ""); // все доски профиля
                        None
                    }
                    KeyCode::Esc => { back(bot); None }
                    _ => None,
                },
                Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                    app.hits.iter().find(|(y, _)| *y == m.row).map(|(_, i)| *i)
                }
                Event::Mouse(m) if m.kind == MouseEventKind::ScrollDown => { app.sel = (app.sel + 1).min(last); None }
                Event::Mouse(m) if m.kind == MouseEventKind::ScrollUp => { app.sel = app.sel.saturating_sub(1); None }
                _ => None,
            };
            if let Some(i) = open {
                app.sel = i;
                if let Some(r) = app.data.rows.get(i) {
                    if !r.host.is_empty() { let _ = crate::remote::open(&r.host, &r.ws); }
                    else if r.ws != bot { crate::ws::open(&r.ws); }
                }
                back(bot);
            }
        }
        crate::remote::poll();
        let now_files = stamp_of(&files);
        if now_files != seen || loaded.elapsed() >= Duration::from_secs(30) {
            seen = now_files;
            let cur = app.data.rows.get(app.sel).map(|r| r.name.clone());
            app.data = load(bot);
            // выбор держится за тот же пункт, даже если порядок поменялся
            app.sel = cur.and_then(|c| app.data.rows.iter().position(|r| r.name == c))
                .unwrap_or(app.sel).min(app.data.rows.len().saturating_sub(1));
            loaded = Instant::now();
        }
    };
    let _ = execute!(std::io::stdout(), event::DisableMouseCapture);
    ratatui::restore();
    result
}

fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let w = area.width as usize;
    let c = &app.c;
    let muted = style::muted(c);
    app.hits.clear();
    let d = &app.data;
    if d.profile.is_empty() {
        f.render_widget(Paragraph::new(Line::styled(format!(" бота «{}» нет в {NAME}", app.bot), muted)), area);
        return;
    }
    let pc = if d.color.is_empty() { "accent" } else { d.color.as_str() };
    let n_bots = d.bots;
    let n_free = d.rows.len() - d.bots;
    let mut body: Vec<(Line, Option<usize>)> = vec![
        (Line::raw(""), None),
        (Line::from(vec![Span::styled(" ◆ ", style::fg(c, pc)),
                         Span::styled(style::cut(&d.profile, w.saturating_sub(4)), style::fg(c, pc).add_modifier(Modifier::BOLD))]), None),
        (Line::raw(""), None),
        (style::section(c, "боты", vec![Span::styled(n_bots.to_string(), muted)], w), None),
        (Line::raw(""), None),
    ];
    for (i, r) in d.rows.iter().enumerate() {
        if i == d.bots {
            body.push((Line::raw(""), None));
            body.push((style::section(c, "агенты", vec![Span::styled(n_free.to_string(), muted)], w), None));
            body.push((Line::raw(""), None));
        }
        let on = i == app.sel;
        let me = r.ws == app.bot && r.host.is_empty();
        let bg = style::sel(c, on);
        let sc = bg.fg(col(c, r.st.color));
        // текущий бот (это окно) — имя цветом accent
        let name_style = if me { bg.fg(col(c, "accent")).add_modifier(Modifier::BOLD) }
                         else if r.bot { bg.add_modifier(Modifier::BOLD) } else { bg };
        body.push((style::spread(vec![
            style::bar(c, on),
            Span::styled(format!("{} ", r.st.icon), sc),
            Span::styled(r.name.clone(), name_style),
        ], vec![Span::styled(format!("{:>3} ", age(r.st.since)), bg.patch(muted))], w, bg), Some(i)));
    }
    if d.rows.len() == d.bots {
        body.push((Line::raw(""), None));
        body.push((style::section(c, "агенты", vec![Span::styled("0".to_string(), muted)], w), None));
        body.push((Line::raw(""), None));
        body.push((Line::styled(" нет пространств без бота", muted), None));
    }
    let foot = vec![Line::styled("─".repeat(w), style::border(c)), style::hints(c, "", "Enter открыть · w доски бота · W все · q убрать", w)];
    let body_h = (area.height as usize).saturating_sub(foot.len() + 1);
    let from = body.iter().position(|(_, i)| *i == Some(app.sel)).unwrap_or(0);
    let to = body.iter().rposition(|(_, i)| *i == Some(app.sel)).map(|x| x + 1).unwrap_or(0);
    app.keep = side::scroll(if from <= 5 { 0 } else { from }, to, body_h, app.keep).min(body.len().saturating_sub(body_h.min(body.len())));
    let shown: Vec<(Line, Option<usize>)> = body.into_iter().skip(app.keep).take(body_h).collect();
    for (y, (_, i)) in shown.iter().enumerate() {
        if let Some(i) = i { app.hits.push((area.y + y as u16, *i)); }
    }
    f.render_widget(Paragraph::new(shown.into_iter().map(|x| x.0).collect::<Vec<_>>()), Rect { height: body_h as u16, ..area });
    let fy = area.y + area.height.saturating_sub(foot.len() as u16);
    f.render_widget(Paragraph::new(foot), Rect { y: fy, height: area.height.saturating_sub(fy - area.y), ..area });
}
