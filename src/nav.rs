// Левая панель окна бота (`nest side --left <бот>`, её ставит side::fit): навигация по профилю бота.
// Сверху БОТЫ профиля — значок и слово статуса (работает / ждёт тебя / готово / спит…), сколько времени;
// текущий выделен. Ниже АГЕНТЫ профиля — пространства без бота (свои проекты владельца), кратко:
// значок, имя, время. Enter или клик — открыть окно бота / агента (ws::open: открытое — перейти,
// спящее — поднять), фокус возвращается агенту бота. q — убрать панель у этого бота (Ctrl+B B — вернуть).
// Обновление — как у правой панели: по времени изменения файлов состояния, раз в 2 с.
use crate::reg;
use crate::side::{self, back, col, section, stamp_of, status, Status};
use crate::tmux;
use crate::util::{age, clip, Colors};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use std::time::{Duration, Instant};

struct Row {
    ws: String,
    name: String,
    st: Status,
    bot: bool,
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
    let live: Vec<String> = tmux::sessions().into_iter().map(|s| s.name).collect();
    let row = |w: &reg::Ws, is_bot: bool| Row {
        ws: w.name.clone(),
        name: if w.title.is_empty() { w.name.clone() } else { w.title.clone() },
        st: status(w, &agents, &live),
        bot: is_bot,
    };
    let mut bots: Vec<Row> = all.iter().filter(|w| side::is_bot(w)).map(|w| row(w, true)).collect();
    bots.sort_by(|a, b| a.name.cmp(&b.name));
    // агенты без бота: воркеры видны в правой панели своего бота, здесь не повторяем
    let mut free: Vec<Row> = all.iter().filter(|w| !side::is_bot(w) && w.parent.is_empty()).map(|w| row(w, false)).collect();
    free.sort_by(|a, b| a.st.rank.cmp(&b.st.rank).then(b.st.since.cmp(&a.st.since)));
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
    let files = vec![crate::util::agents_dir(), crate::util::data_dir().join("workspaces"), crate::util::state_dir().join("events")];
    let mut seen = stamp_of(&files);
    let mut loaded = Instant::now();
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), event::EnableMouseCapture);
    let result = loop {
        if let Err(e) = terminal.draw(|f| draw(f, &mut app)) {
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
                    KeyCode::Char('W') | KeyCode::Char('w') | KeyCode::Char('ц') | KeyCode::Char('Ц') => {
                        crate::boards::open_bg(&app.data.profile); // доски профиля бота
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
                    if r.ws != bot { crate::ws::open(&r.ws); }
                }
                back(bot);
            }
        }
        let now_files = stamp_of(&files);
        if now_files != seen || loaded.elapsed() >= Duration::from_secs(30) {
            seen = now_files;
            let cur = app.data.rows.get(app.sel).map(|r| r.ws.clone());
            app.data = load(bot);
            // выбор держится за тот же пункт, даже если порядок поменялся
            app.sel = cur.and_then(|c| app.data.rows.iter().position(|r| r.ws == c))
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
    let muted = Style::new().fg(col(c, "muted"));
    app.hits.clear();
    let d = &app.data;
    if d.profile.is_empty() {
        f.render_widget(Paragraph::new(Line::styled(format!(" бота «{}» нет в nest", app.bot), muted)), area);
        return;
    }
    let pc = if d.color.is_empty() { "accent" } else { d.color.as_str() };
    let mut body: Vec<(Line, Option<usize>)> = vec![
        (Line::from(vec![Span::styled(" ◆ ", Style::new().fg(col(c, pc))),
                         Span::styled(clip(&d.profile, w.saturating_sub(4)), Style::new().fg(col(c, pc)).add_modifier(Modifier::BOLD))]), None),
        (Line::raw(""), None),
        (section(c, &format!("боты · {}", d.bots), w), None),
    ];
    for (i, r) in d.rows.iter().enumerate() {
        if i == d.bots {
            body.push((Line::raw(""), None));
            body.push((section(c, &format!("агенты · {}", d.rows.len() - d.bots), w), None));
        }
        let on = i == app.sel;
        let me = r.ws == app.bot;
        let bg = if on { Style::new().bg(col(c, "surface")) } else { Style::new() };
        let sc = Style::new().fg(col(c, r.st.color));
        let mark = if me { "▌" } else if on { "▸" } else { " " };
        let name_style = if me { bg.fg(col(c, "accent")).add_modifier(Modifier::BOLD) } else { bg.add_modifier(Modifier::BOLD) };
        let fill = |l: &mut Vec<Span<'static>>| {
            let used: usize = l.iter().map(|s| s.content.chars().count()).sum();
            l.push(Span::styled(" ".repeat(w.saturating_sub(used)), bg));
        };
        if r.bot {
            // бот — две строки: имя; статус словом и время
            let mut l1 = vec![
                Span::styled(mark, bg.fg(col(c, "accent"))),
                Span::styled(format!("{} ", r.st.icon), bg.patch(sc)),
                Span::styled(clip(&r.name, w.saturating_sub(4)), name_style),
            ];
            fill(&mut l1);
            let mut l2 = vec![
                Span::styled(if me { "▌  " } else { "   " }, bg.fg(col(c, "accent"))),
                Span::styled(clip(&format!("{} · {}", r.st.label, age(r.st.since)), w.saturating_sub(4)), bg.patch(sc)),
            ];
            fill(&mut l2);
            body.push((Line::from(l1), Some(i)));
            body.push((Line::from(l2), Some(i)));
        } else {
            // агент — одна строка: значок, имя, время
            let t = format!(" {}", age(r.st.since));
            let name = clip(&r.name, w.saturating_sub(4 + t.chars().count()));
            let gap = w.saturating_sub(3 + name.chars().count() + t.chars().count());
            let mut l = vec![
                Span::styled(mark, bg.fg(col(c, "accent"))),
                Span::styled(format!("{} ", r.st.icon), bg.patch(sc)),
                Span::styled(name, bg),
                Span::styled(" ".repeat(gap), bg),
                Span::styled(t, bg.patch(muted)),
            ];
            fill(&mut l);
            body.push((Line::from(l), Some(i)));
        }
    }
    if d.rows.len() == d.bots {
        body.push((Line::raw(""), None));
        body.push((section(c, "агенты · 0", w), None));
        body.push((Line::styled(" нет пространств без бота", muted), None));
    }
    let foot = vec![Line::styled(format!(" {}", clip("Enter/клик открыть · w доски · q убрать", w.saturating_sub(1))), muted)];
    let body_h = (area.height as usize).saturating_sub(foot.len() + 1);
    let from = body.iter().position(|(_, i)| *i == Some(app.sel)).unwrap_or(0);
    let to = body.iter().rposition(|(_, i)| *i == Some(app.sel)).map(|x| x + 1).unwrap_or(0);
    app.keep = side::scroll(if from <= 3 { 0 } else { from }, to, body_h, app.keep).min(body.len().saturating_sub(body_h.min(body.len())));
    let shown: Vec<(Line, Option<usize>)> = body.into_iter().skip(app.keep).take(body_h).collect();
    for (y, (_, i)) in shown.iter().enumerate() {
        if let Some(i) = i { app.hits.push((area.y + y as u16, *i)); }
    }
    f.render_widget(Paragraph::new(shown.into_iter().map(|x| x.0).collect::<Vec<_>>()), Rect { height: body_h as u16, ..area });
    let fy = area.y + area.height.saturating_sub(foot.len() as u16);
    f.render_widget(Paragraph::new(foot), Rect { y: fy, height: area.height.saturating_sub(fy - area.y), ..area });
}
