// Экран nest: слева рабочие пространства и агенты, справа — что происходит в выбранном.
// Данные перечитываются раз в секунду, только пока экран открыт.
// Профили работают все сразу; Tab меняет только вид (все → deellay → …), «Нужно тебе» видно всегда.
use crate::reg::{self, Ws};
use crate::state::{self, Agent, St};
use crate::tmux::{self, Session};
use crate::util::{age, clip, Colors};
use crate::ws;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use std::time::{Duration, Instant};

struct Row {
    name: String,
    dir: String,
    session: Option<Session>, // None — спит или агент в обычном терминале
    sleep: Option<Ws>,        // спящее пространство nest (нет tmux-сессии)
    agent: Option<Agent>,
    since: u64,
    kind: crate::agents::Kind, // какой агент — метка в списке; у своей команды статус по активности
    title: String,             // название (r); пусто — показываем имя
    bot: bool,                 // бот (~/bots/<имя>) — пурпурная плашка «бот»
    note: Option<crate::inbox::Item>, // сообщение бота в «Нужно тебе» (строка-сообщение, не пространство)
    profile: String,           // чьё: профиль (плашка его цвета)
    account: String,           // аккаунт агента (пусто — своя команда)
    parent: String,            // бот-хозяин (его агент — строкой под ним)
    depth: u8,                 // 1 — агент бота, рисуется под ботом с ├/└
    last: bool,                // последний агент бота (└)
    kids: [usize; 4],          // у бота: сколько его агентов ждут / работают / готовы / всего
}

impl Row {
    fn rank(&self) -> u8 {
        if self.note.is_some() {
            return 0; // «Нужно тебе» — всегда сверху
        }
        match self.agent.as_ref().map(|a| a.state) {
            Some(St::Waiting) => 1,
            Some(St::Working) => 2,
            Some(St::Done) => 3,
            Some(St::Idle) => 4,
            None if self.sleep.is_some() => 6,
            None => 5,
        }
    }
}

fn rows() -> Vec<Row> {
    let mut agents = state::all();
    let mut out = Vec::new();
    for s in tmux::sessions() {
        // свежайший агент этого пространства (state::all отсортирован по времени)
        let agent = agents.iter().position(|a| a.ws.as_deref() == Some(s.name.as_str())).map(|i| agents.remove(i));
        agents.retain(|a| a.ws.as_deref() != Some(s.name.as_str()));
        let w = reg::load(&s.name);
        let kind = w.as_ref().map(|w| crate::agents::Kind::parse(&w.agent)).unwrap_or(crate::agents::Kind::Claude);
        let bot = w.as_ref().map(|w| w.bot).unwrap_or(false);
        let (profile, account) = match (&w, &agent) {
            (Some(w), _) => (w.profile_name(), w.account_name()),
            (None, Some(a)) => (a.profile(), a.account_name()),
            _ => (crate::profile::DEFAULT.to_string(), String::new()),
        };
        let title = w.map(|w| w.title).unwrap_or_default();
        let since = agent.as_ref().map(|a| a.since).unwrap_or(s.created);
        let parent = reg::load(&s.name).map(|w| w.parent).unwrap_or_default();
        out.push(Row { name: s.name.clone(), dir: s.path.clone(), session: Some(s), sleep: None, agent, since, kind, title, bot, note: None, profile, account,
                       parent, depth: 0, last: false, kids: [0; 4] });
    }
    for w in reg::all() {
        if !out.iter().any(|r| r.name == w.name) {
            // взят под nest, но ещё открыт в обычном терминале — показываем его живой статус
            let agent = agents.iter().position(|a| !w.session.is_empty() && a.session == w.session).map(|i| agents.remove(i));
            let since = agent.as_ref().map(|a| a.since).unwrap_or(w.touched.max(w.created));
            let kind = crate::agents::Kind::parse(&w.agent);
            let title = w.title.clone();
            let bot = w.bot;
            let (profile, account) = (w.profile_name(), w.account_name());
            let parent = w.parent.clone();
            out.push(Row { name: w.name.clone(), dir: w.dir.clone(), session: None, since, agent, sleep: Some(w), kind, title, bot, note: None, profile, account,
                           parent, depth: 0, last: false, kids: [0; 4] });
        }
    }
    for a in agents {
        let kind = crate::agents::Kind::parse(&a.kind);
        let (profile, account) = (a.profile(), a.account_name());
        out.push(Row { name: a.name(), dir: a.cwd.clone(), session: None, sleep: None, since: a.since, agent: Some(a), kind, title: String::new(), bot: false, note: None, profile, account,
                       parent: String::new(), depth: 0, last: false, kids: [0; 4] });
    }
    for n in crate::inbox::all() {
        let w = reg::load(&n.bot);
        let w_bot = w.as_ref().map(|w| w.bot).unwrap_or(n.switch.is_none());
        let kind = w.as_ref().map(|w| crate::agents::Kind::parse(&w.agent)).unwrap_or(crate::agents::Kind::Claude);
        let profile = w.as_ref().map(|w| w.profile_name()).unwrap_or_else(|| crate::profile::DEFAULT.into());
        let account = w.map(|w| w.account_name()).unwrap_or_default();
        out.push(Row { name: n.bot.clone(), dir: String::new(), session: None, sleep: None, agent: None, since: n.ts,
                       kind, title: String::new(), bot: w_bot, note: Some(n), profile, account,
                       parent: String::new(), depth: 0, last: false, kids: [0; 4] });
    }
    out
}

/// Порядок и дерево: агенты бота — строками под ним (как в Orca), бот поднимается по самому срочному
/// из них (его агент ждёт тебя — бот наверху). Бота нет в списке (удалён, отфильтрован) — агент сам по себе.
fn tree(mut rows: Vec<Row>) -> Vec<Row> {
    let is_bot = |rows: &[Row], p: &str| rows.iter().any(|r| r.note.is_none() && r.bot && r.name == p);
    let (mut kids, mut top): (Vec<Row>, Vec<Row>) = (Vec::new(), Vec::new());
    for r in rows.drain(..) {
        if r.note.is_none() && !r.parent.is_empty() { kids.push(r) } else { top.push(r) }
    }
    // агент, чей бот не на экране, — обычная строка
    let (mine, orphans): (Vec<Row>, Vec<Row>) = kids.into_iter().partition(|k| is_bot(&top, &k.parent));
    top.extend(orphans);
    let mut mine = mine;
    mine.sort_by(|a, b| a.rank().cmp(&b.rank()).then(a.name.cmp(&b.name)));
    let eff = |r: &Row| -> u8 {
        let kid = if r.note.is_none() && r.bot { mine.iter().filter(|k| k.parent == r.name).map(Row::rank).min() } else { None };
        kid.map(|k| k.min(r.rank())).unwrap_or(r.rank())
    };
    top.sort_by(|a, b| eff(a).cmp(&eff(b)).then(a.name.cmp(&b.name)));
    let mut out = Vec::new();
    for mut r in top {
        let own: Vec<usize> = if r.note.is_none() && r.bot {
            mine.iter().enumerate().filter(|(_, k)| k.parent == r.name).map(|(i, _)| i).collect()
        } else { vec![] };
        for &i in &own {
            match mine[i].agent.as_ref().map(|a| a.state) {
                Some(St::Waiting) => r.kids[0] += 1,
                Some(St::Working) => r.kids[1] += 1,
                Some(St::Done) => r.kids[2] += 1,
                _ => {}
            }
        }
        r.kids[3] = own.len();
        out.push(r);
        let n = own.len();
        for (j, &i) in own.iter().enumerate() {
            let mut k = mine[i].clone_row();
            k.depth = 1;
            k.last = j + 1 == n;
            out.push(k);
        }
    }
    out
}

impl Row {
    fn clone_row(&self) -> Row {
        Row { name: self.name.clone(), dir: self.dir.clone(), session: self.session.clone(), sleep: self.sleep.clone(),
              agent: self.agent.clone(), since: self.since, kind: self.kind.clone(), title: self.title.clone(), bot: self.bot,
              note: self.note.clone(), profile: self.profile.clone(), account: self.account.clone(), parent: self.parent.clone(),
              depth: self.depth, last: self.last, kids: self.kids }
    }
}

enum Mode {
    List,
    // поля: 0 имя · 1 профиль · 2 агент (agents::CHOICES) · 3 аккаунт · 4 папка · 5 worktree · 6 задача / команда
    New { field: usize, name: String, profile: usize, agent: usize, account: usize, dir: String, wt: bool, prompt: String },
    Send(String),
    Kill,
    Search(String),                       // `/` — фильтр списка
    Rename(String),                       // `r` — название в списке
    History { items: Vec<crate::history::Item>, sel: usize, base: String, kind: crate::agents::Kind, dir: String, profile: String, account: String },
    Actions(usize),                       // `p` — быстрые поручения агенту
    Review(Box<crate::review::Review>),   // `d` — дифф, замечания к строкам → агенту
    // `b` — новый бот; поля: 0 имя · 1 профиль · 2 агент · 3 аккаунт
    NewBot { field: usize, name: String, profile: usize, codex: bool, account: usize },
    // `u` — профили: список; confirm — спрашиваем «удалить?»
    Profiles { sel: usize, confirm: bool, acc: usize }, // acc — выбранный аккаунт профиля (←→ / Tab)
    ProfileForm(Box<PForm>),
    // `a` в профилях — новый аккаунт: поля 0 имя · 1 агент
    AddAccount { profile: String, field: usize, name: String, codex: bool, device: bool, back: usize },
    Help, // `?` — все клавиши
    // `c` — сменить аккаунт пространства: аккаунты того же профиля и агента
    Switch { ws: String, accs: Vec<String>, sel: usize },
    // `m` в профилях — MCP профиля (mcp::report): аккаунты, боты, проекты; back — профиль для возврата
    Mcp { lines: Vec<String>, top: usize, back: usize },
}

/// Форма профиля (создать / поменять). Поля: 0 имя (только при создании) · 1 цвет · 2 проекты · 3 боты ·
/// 4 git: имя · 5 git: почта · 6 SSH-ключ. Проверка и запись — profile::store, как у CLI.
struct PForm {
    create: bool,
    field: usize,
    name: String,
    color: usize, // номер в colors
    colors: Vec<String>,
    projects: String,
    bots: String,
    git_name: String,
    git_email: String,
    ssh_key: String,
    ssh_config: String,
    remotes: String, // через запятую
    back: usize, // какой профиль выбрать в списке после формы
}

const PFORM_FIELDS: [&str; 9] = ["имя", "цвет", "проекты", "боты", "git: имя", "git: почта", "SSH-ключ", "ssh config", "пуш только в"];

impl PForm {
    fn new(p: &crate::profile::Profile, create: bool, back: usize) -> PForm {
        let mut colors: Vec<String> = crate::profile::COLORS.iter().map(|c| c.to_string()).collect();
        if !colors.contains(&p.color) { colors.push(p.color.clone()); } // свой цвет, заданный из CLI
        let color = colors.iter().position(|c| c == &p.color).unwrap_or(0);
        PForm { create, field: if create { 0 } else { 1 }, name: p.name.clone(), color, colors,
                projects: p.projects.clone(), bots: p.bots.clone(), git_name: p.git_name.clone(),
                git_email: p.git_email.clone(), ssh_key: p.ssh_key.clone(), ssh_config: p.ssh_config.clone(),
                remotes: p.remotes.join(", "), back }
    }
    fn text(&mut self) -> Option<&mut String> {
        match self.field {
            0 if self.create => Some(&mut self.name),
            2 => Some(&mut self.projects),
            3 => Some(&mut self.bots),
            4 => Some(&mut self.git_name),
            5 => Some(&mut self.git_email),
            6 => Some(&mut self.ssh_key),
            7 => Some(&mut self.ssh_config),
            8 => Some(&mut self.remotes),
            _ => None,
        }
    }
    fn profile(&self) -> crate::profile::Profile {
        crate::profile::Profile { name: self.name.trim().to_string(), color: self.colors[self.color].clone(),
            projects: self.projects.trim().to_string(), bots: self.bots.trim().to_string(),
            git_name: self.git_name.trim().to_string(), git_email: self.git_email.trim().to_string(),
            ssh_key: self.ssh_key.trim().to_string(), ssh_config: self.ssh_config.trim().to_string(), remotes: crate::profile::parse_remotes(&self.remotes) }
    }
}

/// Окно терминала с командой nest (вход в аккаунт): вывод виден, окно ждёт Enter, своя группа процессов
/// (как у ws::open — экран nest закрывается и не должен утащить его за собой SIGHUP).
fn nest_window(title: &str, args: &[&str]) {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "nest".into());
    let script = "\"$0\" \"$@\"; echo; printf '  Enter — закрыть окно '; read _";
    let mut a: Vec<String> = ["-f", "alacritty", "--class", "nest-ws", "--title", title, "-e", "sh", "-c", script, &exe]
        .iter().map(|s| s.to_string()).collect();
    a.extend(args.iter().map(|s| s.to_string()));
    let _ = std::process::Command::new("setsid").args(&a)
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .process_group(0).spawn();
}

/// Агент по номеру в форме `n` (своя команда — с текстом команды).
fn kind_at(i: usize, cmd: &str) -> crate::agents::Kind {
    match i {
        0 => crate::agents::Kind::Claude,
        1 => crate::agents::Kind::Codex,
        _ => crate::agents::Kind::Cmd(cmd.trim().to_string()),
    }
}

/// Имена аккаунтов профиля для агента (для выбора в формах).
fn acc_names(profile: &str, kind: &crate::agents::Kind) -> Vec<String> {
    crate::profile::of(profile, kind).into_iter().map(|a| a.name).collect()
}

/// Сдвиг выбора по кругу (n вариантов; пусто — 0).
fn step(i: &mut usize, n: usize, fwd: bool) {
    if n > 0 { *i = if fwd { (*i + 1) % n } else { (*i + n - 1) % n }; }
}

/// Быстрые поручения (`p`). Свои — в ~/.config/nest/actions: строки «Название | текст поручения».
fn actions() -> Vec<(String, String)> {
    let custom = std::fs::read_to_string(crate::util::home().join(".config/nest/actions")).unwrap_or_default();
    let mine: Vec<(String, String)> = custom.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('|').map(|(a, b)| (a.trim().to_string(), b.trim().to_string())))
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .collect();
    if !mine.is_empty() {
        return mine;
    }
    [
        ("Закоммитить", "Сделай коммит текущих изменений: посмотри git status и git diff, напиши понятное сообщение коммита по-русски. Не отправляй (без push)."),
        ("Отправить и MR", "Отправь текущую ветку в origin. Если это не main — создай merge request в GitLab: git push -o merge_request.create -o merge_request.title=\"<коротко, по-русски>\". Пришли ссылку на MR."),
        ("Прогнать тесты", "Найди, как в этом проекте запускаются тесты и сборка, запусти их и коротко доложи результат. Если что-то упало — объясни причину, но пока не чини."),
        ("Объяснить изменения", "Коротко объясни, что изменилось в рабочей копии (git diff): по файлам — что и зачем, и какие есть риски."),
        ("Ревью", "Сделай ревью текущих изменений (git diff): ошибки, упущенные случаи, что упростить. Списком, по важности."),
        ("Продолжай", "Продолжай."),
    ].into_iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

/// Русская раскладка: та же клавиша, что и латинская (ЙЦУКЕН ↔ QWERTY), чтобы экран слушался в любой.
fn latin(c: char) -> char {
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбю";
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.";
    RU.chars().position(|r| r == c).and_then(|i| EN.chars().nth(i)).unwrap_or(c)
}

struct App {
    rows: Vec<Row>,
    sel: usize,
    screen: String,
    mode: Mode,
    status: String,
    c: Colors,
    filter: String, // поиск: показываем только строки, где есть эта подстрока
    profiles: Vec<crate::profile::Profile>,
    view: Option<String>, // вид: только этот профиль; None — все
}

impl App {
    fn refresh(&mut self) {
        let keep = self.rows.get(self.sel).map(|r| r.name.clone());
        self.profiles = crate::profile::all();
        self.rows = rows();
        if let Some(v) = &self.view {
            self.rows.retain(|r| r.note.is_some() || &r.profile == v); // «Нужно тебе» — из всех профилей
        }
        if !self.filter.is_empty() {
            let f = self.filter.to_lowercase();
            self.rows.retain(|r| {
                let task = r.agent.as_ref().map(|a| a.task.as_str())
                    .or(r.sleep.as_ref().map(|w| w.task.as_str())).unwrap_or("");
                [r.name.as_str(), r.title.as_str(), r.dir.as_str(), task, r.kind.title(), r.profile.as_str(), r.account.as_str()]
                    .iter().any(|s| s.to_lowercase().contains(&f))
            });
        }
        let rows = std::mem::take(&mut self.rows);
        self.rows = tree(rows);
        if let Some(k) = keep {
            if let Some(i) = self.rows.iter().position(|r| r.name == k) {
                self.sel = i;
            }
        }
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
        self.screen = match self.rows.get(self.sel) {
            Some(Row { session: Some(s), .. }) => tmux::capture(&s.name),
            _ => String::new(),
        };
    }
    fn col(&self, k: &str) -> Color {
        let (r, g, b) = self.c.rgb(k);
        Color::Rgb(r, g, b)
    }
    fn current(&self) -> Option<&Row> {
        self.rows.get(self.sel)
    }
    /// Профиль для новых пространств и ботов: тот, что сейчас на виду (в виде «все» — deellay).
    fn view_index(&self) -> usize {
        self.view.as_ref().and_then(|v| self.profiles.iter().position(|p| &p.name == v)).unwrap_or(0)
    }
    fn profile_at(&self, i: usize) -> crate::profile::Profile {
        self.profiles.get(i).cloned().unwrap_or_else(|| crate::profile::get(crate::profile::DEFAULT))
    }
    fn profile_color(&self, name: &str) -> Color {
        let key = self.profiles.iter().find(|p| p.name == name).map(|p| p.color.clone()).unwrap_or_else(|| "accent".into());
        self.col(&key)
    }
}

pub fn run() -> std::io::Result<()> {
    let mut app = App { rows: vec![], sel: 0, screen: String::new(), mode: Mode::List, status: String::new(), c: Colors::load(),
                        filter: String::new(), profiles: vec![], view: None };
    app.refresh();
    let mut terminal = ratatui::init();
    let mut last = Instant::now();
    let result = loop {
        if let Err(e) = terminal.draw(|f| draw(f, &app)) {
            break Err(e);
        }
        if event::poll(Duration::from_millis(250))? {
            if let Event::Key(k) = event::read()? {
                if k.kind != KeyEventKind::Press {
                    continue;
                }
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                if ctrl && k.code == KeyCode::Char('c') {
                    break Ok(());
                }
                if key(&mut app, k.code) {
                    break Ok(());
                }
                app.refresh();
                last = Instant::now();
            }
        }
        if last.elapsed() >= Duration::from_secs(1) {
            app.refresh();
            last = Instant::now();
        }
    };
    ratatui::restore();
    result
}

/// true — выйти из программы
fn key(app: &mut App, code: KeyCode) -> bool {
    // в режимах-командах буквы русской раскладки = те же клавиши латиницы; в полях ввода — как есть
    let code = match (&app.mode, code) {
        (Mode::List | Mode::Kill | Mode::History { .. } | Mode::Actions(_) | Mode::Profiles { .. } | Mode::Help | Mode::Switch { .. } | Mode::Mcp { .. }, KeyCode::Char(c)) => KeyCode::Char(latin(c)),
        (Mode::AddAccount { field: 1 | 2, .. }, KeyCode::Char(c)) => KeyCode::Char(latin(c)),
        (Mode::Review(r), KeyCode::Char(c)) if r.input.is_none() => KeyCode::Char(latin(c)),
        (_, c) => c,
    };
    match &mut app.mode {
        Mode::List => match code {
            KeyCode::Esc if !app.filter.is_empty() => { app.filter.clear(); app.status.clear(); }
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Char('/') => app.mode = Mode::Search(app.filter.clone()),
            KeyCode::Tab | KeyCode::BackTab => {
                // вид: все → профиль → … → все (только вид — агенты других профилей работают дальше)
                let names: Vec<String> = app.profiles.iter().map(|p| p.name.clone()).collect();
                if names.len() < 2 {
                    app.status = "профиль один — новый: u (профили) → n".into();
                } else {
                    let cur = app.view.as_ref().and_then(|v| names.iter().position(|n| n == v));
                    let n = names.len() + 1; // + «все»
                    let i = cur.map(|i| i + 1).unwrap_or(0);
                    let next = if code == KeyCode::Tab { (i + 1) % n } else { (i + n - 1) % n };
                    app.view = (next > 0).then(|| names[next - 1].clone());
                    app.status.clear();
                }
            }
            KeyCode::Char('r') => match app.current() {
                Some(r) if r.session.is_some() || r.sleep.is_some() => {
                    let cur = if r.title.is_empty() { r.name.clone() } else { r.title.clone() };
                    app.mode = Mode::Rename(cur);
                }
                _ => app.status = "переименовать можно пространство nest (не агента из обычного терминала)".into(),
            },
            KeyCode::Char('h') => {
                let pick = app.current().map(|r| (r.name.clone(), r.kind.clone(), r.dir.clone(), r.profile.clone(), r.account.clone()));
                if let Some((base, kind, dir, profile, account)) = pick {
                    // история — из папки аккаунта этого агента
                    let items = crate::history::list(&kind, &dir, crate::profile::account(&account).as_ref());
                    if items.is_empty() {
                        app.status = format!("в {dir} нет прошлых разговоров {} ({account})", kind.title());
                    } else {
                        app.mode = Mode::History { items, sel: 0, base, kind, dir, profile, account };
                    }
                }
            }
            KeyCode::Char('p') if matches!(app.current(), Some(Row { session: Some(_), .. })) => app.mode = Mode::Actions(0),
            KeyCode::Char('d') => {
                let pick = app.current().map(|r| (r.name.clone(), r.dir.clone()));
                if let Some((name, dir)) = pick {
                    match crate::review::load(&name, &dir) {
                        Ok(rv) => app.mode = Mode::Review(Box::new(rv)),
                        Err(e) => app.status = e,
                    }
                }
            }
            KeyCode::Down | KeyCode::Char('j') => app.sel = (app.sel + 1).min(app.rows.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => app.sel = app.sel.saturating_sub(1),
            KeyCode::Enter if app.current().map(|r| r.note.is_some()).unwrap_or(false) => {
                // сообщение бота: открыть разговор с ним (окно, бот помнит контекст), сообщение — прочитано
                let (bot, id) = { let r = app.current().unwrap(); (r.name.clone(), r.note.as_ref().unwrap().id.clone()) };
                crate::inbox::remove(&id);
                crate::hook::bar_refresh();
                if reg::load(&bot).is_some() {
                    ws::open(&bot);
                    return true;
                }
                app.status = format!("бота «{bot}» уже нет — сообщение убрано");
            }
            KeyCode::Char('y') if app.current().and_then(|r| r.note.as_ref()).map(|n| n.switch.is_some()).unwrap_or(false) => {
                // «лимит исчерпан — продолжить на другом аккаунте?» — да
                let n = app.current().unwrap().note.clone().unwrap();
                let (w, a) = n.switch.clone().unwrap();
                app.status = match ws::switch_account(&w, &a) {
                    Ok(m) => { crate::inbox::remove(&n.id); m }
                    Err(e) => e,
                };
                crate::hook::bar_refresh();
            }
            KeyCode::Char('x') if app.current().map(|r| r.note.is_some()).unwrap_or(false) => {
                let id = app.current().unwrap().note.as_ref().unwrap().id.clone();
                crate::inbox::remove(&id);
                crate::hook::bar_refresh();
                app.status = "сообщение убрано".into();
            }
            KeyCode::Char('u') => {
                app.mode = Mode::Profiles { sel: app.view_index(), confirm: false, acc: 0 };
                app.status.clear();
            }
            KeyCode::Char('?') => app.mode = Mode::Help,
            KeyCode::Char('A') | KeyCode::Char('Ф') => {
                // карта настроек агентов — своё окно на весь экран; экран nest прячем (он плавает поверх)
                crate::atlas::open();
                return true;
            }
            KeyCode::Char('W') | KeyCode::Char('Ц') => {
                // доски профиля (Excalidraw в окне Chrome): вид профиля, иначе профиль выбранной строки
                let prof = app.view.clone().or_else(|| app.current().map(|r| r.profile.clone()))
                    .unwrap_or_else(|| crate::profile::DEFAULT.into());
                crate::boards::open_bg(&prof);
                return true;
            }
            KeyCode::Char('c') => {
                let pick = app.current().filter(|r| r.note.is_none() && (r.session.is_some() || r.sleep.is_some()))
                    .map(|r| (r.name.clone(), r.profile.clone(), r.kind.clone(), r.account.clone()));
                match pick {
                    Some((ws, profile, kind, cur)) if kind.has_hooks() => {
                        let accs = acc_names(&profile, &kind);
                        if accs.len() < 2 {
                            app.status = format!("у профиля «{profile}» один аккаунт {} — второй: u → a", kind.title());
                        } else {
                            let sel = accs.iter().position(|a| a != &cur).unwrap_or(0);
                            app.mode = Mode::Switch { ws, accs, sel };
                        }
                    }
                    Some(_) => app.status = "у своей команды нет аккаунта".into(),
                    None => app.status = "c — сменить аккаунт пространства nest".into(),
                }
            }
            KeyCode::Char('b') => app.mode = Mode::NewBot { field: 0, name: String::new(), profile: app.view_index(), codex: false, account: 0 },
            KeyCode::Enter => match app.current() {
                Some(Row { sleep: Some(_), agent: Some(_), name, .. }) => {
                    app.status = format!("«{name}» сейчас открыт в обычном терминале — после его закрытия Enter продолжит здесь");
                }
                Some(Row { session: Some(_), name, .. }) | Some(Row { sleep: Some(_), name, .. }) => {
                    ws::open(&name.clone());
                    return true;
                }
                Some(_) => app.status = "этот агент открыт в обычном терминале — nest им не управляет".into(),
                None => {}
            },
            KeyCode::Char('a') | KeyCode::Char('ф') => {
                let target = match app.current() {
                    Some(Row { session: None, sleep: None, agent: Some(a), .. }) => Some(a.clone()),
                    _ => None,
                };
                match target {
                    Some(a) => match ws::adopt(&a) {
                        Ok(n) => app.status = format!("взят под nest как «{n}»: после закрытия терминала или перезагрузки — Enter"),
                        Err(e) => app.status = e,
                    },
                    None => app.status = "«a» — для агента из обычного терминала (значок ↗)".into(),
                }
            }
            KeyCode::Char('n') => {
                let p = app.view_index();
                app.mode = Mode::New { field: 0, name: String::new(), profile: p, agent: 0, account: 0,
                                       dir: app.profile_at(p).projects, wt: false, prompt: String::new() };
                app.status.clear();
            }
            KeyCode::Char('i') if matches!(app.current(), Some(Row { session: Some(_), .. })) => app.mode = Mode::Send(String::new()),
            KeyCode::Char('y') => {
                if let Some(Row { session: Some(s), agent: Some(a), .. }) = app.current() {
                    if a.state == St::Waiting {
                        // в запросе разрешения Claude Code по умолчанию выделено «Да» — нажимаем Enter
                        tmux::send(&s.name.clone(), "");
                        app.status = format!("{}: разрешено", s.name);
                    }
                }
            }
            KeyCode::Char('x') if matches!(app.current(), Some(Row { session: Some(_), .. }) | Some(Row { sleep: Some(_), .. })) => app.mode = Mode::Kill,
            _ => {}
        },
        Mode::Search(q) => match code {
            KeyCode::Esc => { app.filter.clear(); app.mode = Mode::List; }
            KeyCode::Enter => { app.filter = q.clone(); app.mode = Mode::List; }
            KeyCode::Backspace => { q.pop(); app.filter = q.clone(); }
            KeyCode::Char(c) => { q.push(c); app.filter = q.clone(); }
            _ => {}
        },
        Mode::Rename(t) => match code {
            KeyCode::Esc => app.mode = Mode::List,
            KeyCode::Enter => {
                let new = t.trim().to_string();
                if let Some(r) = app.current() {
                    let name = r.name.clone();
                    if let Some(mut w) = reg::load(&name) {
                        // пусто или совпадает с именем — убрать название
                        w.title = if new == name { String::new() } else { new.clone() };
                        reg::save(&w);
                        app.status = if w.title.is_empty() { format!("«{name}»: название убрано") } else { format!("«{name}» теперь «{new}»") };
                    }
                }
                app.mode = Mode::List;
            }
            KeyCode::Backspace => { t.pop(); }
            KeyCode::Char(c) => t.push(c),
            _ => {}
        },
        Mode::History { items, sel, base, kind, dir, profile, account } => match code {
            KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::List,
            KeyCode::Down | KeyCode::Char('j') => *sel = (*sel + 1).min(items.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(1),
            KeyCode::Enter => {
                if let Some(it) = items.get(*sel) {
                    match ws::open_past(base, kind, dir, &it.id, profile, account) {
                        Ok(_) => return true,
                        Err(e) => { app.status = e; app.mode = Mode::List; }
                    }
                }
            }
            _ => {}
        },
        Mode::Actions(sel) => {
            let list = actions();
            match code {
                KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::List,
                KeyCode::Down | KeyCode::Char('j') => *sel = (*sel + 1).min(list.len().saturating_sub(1)),
                KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(1),
                KeyCode::Enter | KeyCode::Char('1'..='9') => {
                    let i = match code { KeyCode::Char(d) => d as usize - '1' as usize, _ => *sel };
                    if let (Some((label, text)), Some(Row { session: Some(s), .. })) = (list.get(i), app.current()) {
                        let n = s.name.clone();
                        tmux::send(&n, text);
                        app.status = format!("«{n}»: {label}");
                    }
                    app.mode = Mode::List;
                }
                _ => {}
            }
        }
        Mode::Review(rv) => {
            if let Some(t) = rv.input.as_mut() {
                // пишем замечание к выбранной строке
                match code {
                    KeyCode::Esc => rv.input = None,
                    KeyCode::Enter => {
                        let text = t.trim().to_string();
                        if !text.is_empty() {
                            let at = rv.sel;
                            rv.notes.retain(|n| n.at != at);
                            rv.notes.push(crate::review::Note { at, text });
                            rv.notes.sort_by_key(|n| n.at);
                        }
                        rv.input = None;
                    }
                    KeyCode::Backspace => { t.pop(); }
                    KeyCode::Char(c) => t.push(c),
                    _ => {}
                }
                return false;
            }
            let n = rv.lines.len();
            match code {
                KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::List,
                KeyCode::Down | KeyCode::Char('j') => rv.sel = (rv.sel + 1).min(n.saturating_sub(1)),
                KeyCode::Up | KeyCode::Char('k') => rv.sel = rv.sel.saturating_sub(1),
                KeyCode::PageDown | KeyCode::Char(' ') => rv.sel = (rv.sel + 20).min(n.saturating_sub(1)),
                KeyCode::PageUp | KeyCode::Char('b') => rv.sel = rv.sel.saturating_sub(20),
                KeyCode::Char('g') | KeyCode::Home => rv.sel = 0,
                KeyCode::Char('G') | KeyCode::End => rv.sel = n.saturating_sub(1),
                KeyCode::Char(']') | KeyCode::Char('n') => rv.next_file(true),
                KeyCode::Char('[') | KeyCode::Char('N') => rv.next_file(false),
                KeyCode::Char('c') | KeyCode::Enter if rv.can_note() => {
                    let at = rv.sel;
                    rv.input = Some(rv.notes.iter().find(|x| x.at == at).map(|x| x.text.clone()).unwrap_or_default());
                }
                KeyCode::Char('x') => { let at = rv.sel; rv.notes.retain(|x| x.at != at); }
                KeyCode::Char('s') => {
                    if rv.notes.is_empty() {
                        app.status = "замечаний нет — c на строке, чтобы написать".into();
                    } else if !tmux::exists(&rv.ws) {
                        app.status = format!("«{}» не запущено — подними его (Enter в списке), потом отправь", rv.ws);
                    } else {
                        let (ws, msg, k) = (rv.ws.clone(), rv.message(), rv.notes.len());
                        tmux::send(&ws, &msg);
                        app.status = format!("«{ws}»: отправлено замечаний — {k}");
                        app.mode = Mode::List;
                    }
                }
                _ => {}
            }
        }
        Mode::NewBot { field, name, profile, codex, account } => {
            let pname = app.profiles.get(*profile).map(|p| p.name.clone()).unwrap_or_else(|| crate::profile::DEFAULT.into());
            let kind = if *codex { crate::agents::Kind::Codex } else { crate::agents::Kind::Claude };
            let accs = acc_names(&pname, &kind);
            match code {
                KeyCode::Esc => app.mode = Mode::List,
                KeyCode::Tab | KeyCode::Down => *field = (*field + 1) % 4,
                KeyCode::BackTab | KeyCode::Up => *field = (*field + 3) % 4,
                KeyCode::Char(' ') | KeyCode::Right | KeyCode::Left if *field > 0 => {
                    let fwd = code != KeyCode::Left;
                    match *field {
                        1 => { step(profile, app.profiles.len(), fwd); *account = 0; }
                        2 => { *codex = !*codex; *account = 0; }
                        _ => step(account, accs.len(), fwd),
                    }
                }
                KeyCode::Enter => {
                    let n = name.trim().to_string();
                    let acc = accs.get(*account).cloned().unwrap_or_default();
                    match crate::bots::create(&n, &kind, &pname, &acc) {
                        Ok(dir) => {
                            app.status = format!("бот «{n}» создан в {} — Enter, чтобы поговорить: он спросит, чем заниматься", dir.display());
                            app.mode = Mode::List;
                            app.refresh();
                            if let Some(i) = app.rows.iter().position(|r| r.name == n && r.note.is_none()) { app.sel = i; }
                        }
                        Err(e) => app.status = e,
                    }
                }
                KeyCode::Backspace if *field == 0 => { name.pop(); }
                KeyCode::Char(c) if *field == 0 => name.push(c),
                _ => {}
            }
        }
        Mode::Help => app.mode = Mode::List,
        Mode::Mcp { lines, top, back } => match code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('m') => { let b = *back; app.mode = Mode::Profiles { sel: b, confirm: false, acc: 0 }; }
            KeyCode::Down | KeyCode::Char('j') => *top = (*top + 1).min(lines.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => *top = top.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => *top = (*top + 10).min(lines.len().saturating_sub(1)),
            KeyCode::PageUp | KeyCode::Char('b') => *top = top.saturating_sub(10),
            _ => {}
        },
        Mode::Switch { ws, accs, sel } => match code {
            KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::List,
            KeyCode::Down | KeyCode::Char('j') => *sel = (*sel + 1).min(accs.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(1),
            KeyCode::Enter => {
                let (w, a) = (ws.clone(), accs.get(*sel).cloned().unwrap_or_default());
                app.status = match ws::switch_account(&w, &a) { Ok(m) => m, Err(e) => e };
                crate::hook::bar_refresh();
                app.mode = Mode::List;
            }
            _ => {}
        },
        Mode::Profiles { sel, confirm, acc } => {
            let n = app.profiles.len();
            *sel = (*sel).min(n.saturating_sub(1));
            let p = app.profiles.get(*sel).cloned().unwrap_or_else(|| crate::profile::get(crate::profile::DEFAULT));
            let mine: Vec<crate::profile::Account> = crate::profile::accounts().into_iter().filter(|a| a.profile == p.name).collect();
            *acc = (*acc).min(mine.len().saturating_sub(1));
            let cur_acc = mine.get(*acc).cloned();
            if *confirm {
                // «удалить?» — да только y или Enter, всё остальное — нет
                if matches!(code, KeyCode::Char('y') | KeyCode::Enter) {
                    app.status = match crate::profile::remove(&p.name) {
                        Ok(m) => { if app.view.as_deref() == Some(p.name.as_str()) { app.view = None; } *sel = sel.saturating_sub(1); m }
                        Err(e) => e,
                    };
                } else {
                    app.status = "не удалён".into();
                }
                *confirm = false;
                return false;
            }
            match code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('u') => app.mode = Mode::List,
                KeyCode::Down | KeyCode::Char('j') => { *sel = (*sel + 1).min(n.saturating_sub(1)); *acc = 0; }
                KeyCode::Up | KeyCode::Char('k') => { *sel = sel.saturating_sub(1); *acc = 0; }
                KeyCode::Tab | KeyCode::Right => step(acc, mine.len(), true),
                KeyCode::BackTab | KeyCode::Left => step(acc, mine.len(), false),
                KeyCode::Char('l') | KeyCode::Char('L') => match cur_acc {
                    // войти заново: окно агента в папке аккаунта (Claude — /login, Codex — codex login;
                    // L у Codex — по коду на другом устройстве: codex login --device-auth)
                    Some(a) => {
                        let mut args = vec!["account", "login", a.name.as_str()];
                        if code == KeyCode::Char('L') && a.agent == "codex" { args.push("--device"); }
                        nest_window(&format!("nest: вход {}", a.name), &args);
                        return true;
                    }
                    None => app.status = "у профиля нет аккаунтов — a: добавить".into(),
                },
                KeyCode::Char('n') => {
                    let mut np = crate::profile::get("");
                    np.name = String::new();
                    np.color = crate::profile::next_color();
                    np.projects = String::new();
                    np.bots = String::new();
                    np.git_name.clear(); np.git_email.clear(); np.ssh_key.clear(); np.ssh_config.clear(); np.remotes.clear();
                    app.mode = Mode::ProfileForm(Box::new(PForm::new(&np, true, *sel)));
                    app.status.clear();
                }
                KeyCode::Char('r') | KeyCode::Char('g') => {
                    // правила: r — профиля, g — общие; окно с $EDITOR, потом nest собирает их во все аккаунты
                    let (title, args) = if code == KeyCode::Char('g') { ("nest: общие правила".to_string(), vec!["rules"]) }
                                        else { (format!("nest: правила {}", p.name), vec!["rules", "--profile", p.name.as_str()]) };
                    nest_window(&title, &args);
                    return true;
                }
                KeyCode::Char('e') | KeyCode::Enter => {
                    app.mode = Mode::ProfileForm(Box::new(PForm::new(&p, false, *sel)));
                    app.status.clear();
                }
                KeyCode::Char('m') => {
                    app.mode = Mode::Mcp { lines: crate::mcp::report(Some(&p.name)), top: 0, back: *sel };
                    app.status.clear();
                }
                KeyCode::Char('a') => {
                    app.mode = Mode::AddAccount { name: format!("{}-claude", p.name), profile: p.name, field: 0, codex: false, device: false, back: *sel };
                    app.status.clear();
                }
                KeyCode::Char('x') | KeyCode::Char('d') | KeyCode::Delete => {
                    // проверяем сразу, чтобы не спрашивать «удалить?» о том, что удалить нельзя
                    let (ws, bots) = crate::profile::usage(&p.name);
                    if p.name == crate::profile::DEFAULT {
                        app.status = format!("профиль {} удалить нельзя", crate::profile::DEFAULT);
                    } else if ws + bots > 0 {
                        app.status = format!("у «{}» есть пространства ({ws}) и боты ({bots}) — сначала удали их (x → d в списке)", p.name);
                    } else {
                        *confirm = true;
                    }
                }
                _ => {}
            }
        }
        Mode::ProfileForm(pf) => {
            let first = if pf.create { 0 } else { 1 }; // имя существующего профиля не меняется
            match code {
                KeyCode::Esc => { let back = pf.back; app.mode = Mode::Profiles { sel: back, confirm: false, acc: 0 }; }
                KeyCode::Tab | KeyCode::Down => pf.field = if pf.field >= 8 { first } else { pf.field + 1 },
                KeyCode::BackTab | KeyCode::Up => pf.field = if pf.field <= first { 8 } else { pf.field - 1 },
                KeyCode::Char(' ') | KeyCode::Right | KeyCode::Left if pf.field == 1 => {
                    let n = pf.colors.len();
                    step(&mut pf.color, n, code != KeyCode::Left);
                }
                KeyCode::Enter => {
                    let mut p = pf.profile();
                    // папки не вписали — по умолчанию ~/profiles/<имя>/{projects,bots}
                    if p.projects.is_empty() { p.projects = format!("~/profiles/{}/projects", p.name); }
                    if p.bots.is_empty() { p.bots = format!("~/profiles/{}/bots", p.name); }
                    match crate::profile::store(&p, pf.create) {
                        Ok(warn) => {
                            let done = if pf.create { format!("профиль «{}» создан — a: добавить аккаунт", p.name) }
                                       else { format!("профиль «{}» сохранён", p.name) };
                            app.status = std::iter::once(done).chain(warn.into_iter().map(|w| format!("внимание: {w}"))).collect::<Vec<_>>().join(" · ");
                            app.profiles = crate::profile::all();
                            let sel = app.profiles.iter().position(|x| x.name == p.name).unwrap_or(0);
                            app.mode = Mode::Profiles { sel, confirm: false, acc: 0 };
                        }
                        Err(e) => app.status = e,
                    }
                }
                KeyCode::Backspace => { if let Some(t) = pf.text() { t.pop(); } }
                KeyCode::Char(c) => { if let Some(t) = pf.text() { t.push(c); } }
                _ => {}
            }
        }
        Mode::AddAccount { profile, field, name, codex, device, back } => match code {
            KeyCode::Esc => { let b = *back; app.mode = Mode::Profiles { sel: b, confirm: false, acc: 0 }; }
            // поле «вход» (браузер / код устройства) — только у Codex
            KeyCode::Tab | KeyCode::Down => { let n = if *codex { 3 } else { 2 }; *field = (*field + 1) % n; }
            KeyCode::BackTab | KeyCode::Up => { let n = if *codex { 3 } else { 2 }; *field = (*field + n - 1) % n; }
            KeyCode::Char(' ') | KeyCode::Right | KeyCode::Left if *field == 2 => *device = !*device,
            KeyCode::Char(' ') | KeyCode::Right | KeyCode::Left if *field == 1 => {
                // имя по умолчанию следует за агентом, если его не меняли
                let (from, to) = if *codex { ("-codex", "-claude") } else { ("-claude", "-codex") };
                if *name == format!("{profile}{from}") { *name = format!("{profile}{to}"); }
                *codex = !*codex;
                if !*codex { *device = false; }
            }
            KeyCode::Enter => {
                let kind = if *codex { crate::agents::Kind::Codex } else { crate::agents::Kind::Claude };
                let n = name.trim().to_string();
                // проверка — та же, что у `nest account add`; само добавление и вход — им же, в отдельном окне
                match crate::profile::check_account(&n, &kind, profile) {
                    Ok(()) => {
                        let key = kind.key();
                        let mut args = vec!["account", "add", n.as_str(), "--agent", key.as_str(), "--profile", profile.as_str()];
                        if *codex && *device { args.push("--device"); }
                        nest_window(&format!("nest: вход {n}"), &args);
                        return true; // окно входа откроется поверх — экран nest не должен его закрывать
                    }
                    Err(e) => app.status = e,
                }
            }
            KeyCode::Backspace if *field == 0 => { name.pop(); }
            KeyCode::Char(c) if *field == 0 => name.push(c),
            _ => {}
        },
        Mode::Kill => {
            let row = app.current().map(|r| (r.name.clone(), r.session.is_some()));
            if let Some((n, live)) = row {
                match code {
                    // s/ы — та же клавиша в русской раскладке
                    KeyCode::Char('s') | KeyCode::Char('ы') if live => {
                        ws::sleep(&n);
                        app.status = format!("«{n}» спит — Enter продолжит разговор");
                    }
                    KeyCode::Char('d') | KeyCode::Char('в') => {
                        ws::forget(&n);
                        app.status = format!("«{n}» удалено из списка (папка осталась)");
                    }
                    _ => {}
                }
                crate::hook::bar_refresh();
            }
            app.mode = Mode::List;
        }
        Mode::Send(text) => match code {
            KeyCode::Esc => app.mode = Mode::List,
            KeyCode::Enter => {
                let t = text.clone();
                if let Some(Row { session: Some(s), .. }) = app.current() {
                    if !t.trim().is_empty() {
                        tmux::send(&s.name.clone(), &t);
                        app.status = format!("отправлено в «{}»", s.name);
                    }
                }
                app.mode = Mode::List;
            }
            KeyCode::Backspace => { text.pop(); }
            KeyCode::Char(ch) => text.push(ch),
            _ => {}
        },
        Mode::New { field, name, profile, agent, account, dir, wt, prompt } => {
            let pname = app.profiles.get(*profile).map(|p| p.name.clone()).unwrap_or_else(|| crate::profile::DEFAULT.into());
            let kind = kind_at(*agent, prompt);
            let accs = acc_names(&pname, &kind);
            match code {
                KeyCode::Esc => app.mode = Mode::List,
                KeyCode::Tab | KeyCode::Down => *field = (*field + 1) % 7,
                KeyCode::BackTab | KeyCode::Up => *field = (*field + 6) % 7,
                KeyCode::Enter => {
                    // своя команда — текст последнего поля и есть команда; иначе это первое сообщение
                    let first = if kind.has_hooks() { prompt.as_str() } else { "" };
                    let acc = accs.get(*account).cloned().unwrap_or_default();
                    match ws::create(name.trim(), dir, *wt, first, &kind, &pname, &acc, "") {
                        Ok(path) => {
                            app.status = format!("«{}» создано в {path} — Enter, чтобы открыть", name.trim());
                            let n = name.trim().to_string();
                            app.mode = Mode::List;
                            app.refresh();
                            if let Some(i) = app.rows.iter().position(|r| r.name == n) {
                                app.sel = i;
                            }
                        }
                        Err(e) => app.status = e,
                    }
                }
                KeyCode::Char(' ') | KeyCode::Right | KeyCode::Left if matches!(*field, 1 | 2 | 3) => {
                    let fwd = code != KeyCode::Left;
                    match *field {
                        1 => {
                            // папка — проектов нового профиля, если её не меняли руками
                            let old = app.profiles.get(*profile).map(|p| p.projects.clone()).unwrap_or_default();
                            step(profile, app.profiles.len(), fwd);
                            if *dir == old {
                                *dir = app.profiles.get(*profile).map(|p| p.projects.clone()).unwrap_or(old);
                            }
                            *account = 0;
                        }
                        2 => { step(agent, crate::agents::CHOICES.len(), fwd); *account = 0; }
                        _ => step(account, accs.len(), fwd),
                    }
                }
                KeyCode::Char(' ') if *field == 5 => *wt = !*wt,
                KeyCode::Backspace => {
                    match field { 0 => { name.pop(); } 4 => { dir.pop(); } 6 => { prompt.pop(); } _ => {} }
                }
                KeyCode::Char(ch) => match field { 0 => name.push(ch), 4 => dir.push(ch), 6 => prompt.push(ch), _ => {} },
                _ => {}
            }
        }
    }
    false
}

fn state_style(app: &App, st: Option<St>) -> (&'static str, Color) {
    match st {
        Some(St::Waiting) => ("●", app.col("yellow")),
        Some(St::Working) => ("◐", app.col("accent")),
        Some(St::Done) => ("✓", app.col("green")),
        Some(St::Idle) => ("○", app.col("muted")),
        None => ("·", app.col("muted")),
    }
}

fn draw(f: &mut Frame, app: &App) {
    let [main, help] = Layout::vertical([Constraint::Min(5), Constraint::Length(1)]).areas(f.area());
    let [left, right] = Layout::horizontal([Constraint::Percentage(38), Constraint::Percentage(62)]).areas(main);
    let border = Style::new().fg(app.col("surface"));
    let title = Style::new().fg(app.col("accent")).add_modifier(Modifier::BOLD);

    // --- список ---
    let w = left.width.saturating_sub(4) as usize;
    let many = app.profiles.len() > 1;
    let items: Vec<ListItem> = app.rows.iter().enumerate().map(|(idx, r)| {
        let st = r.agent.as_ref().map(|a| a.state);
        let (dot, color) = state_style(app, st);
        let asleep = r.sleep.is_some() && r.agent.is_none() && r.note.is_none();
        let (dot, color) = if asleep { ("☾", app.col("muted")) } else { (dot, color) };
        // своя команда (без хуков): печатала в последние 5 с — «работает», иначе «тихо»
        let busy = !r.kind.has_hooks() && r.session.as_ref()
            .map(|s| crate::util::now().saturating_sub(s.activity) < 5).unwrap_or(false);
        let (dot, color) = if busy { ("◐", app.col("accent")) } else { (dot, color) };
        let (dot, color) = if r.note.is_some() { ("✉", app.col("yellow")) } else { (dot, color) };
        let label = if r.note.is_some() { "сообщение" } else if asleep { "спит" }
            else if !r.kind.has_hooks() && r.agent.is_none() { if busy { "работает" } else { "тихо" } }
            else { st.map(|s| s.label()).unwrap_or("оболочка") };
        let tail = format!("{label} {:>3}", age(r.since));
        let ext = if r.session.is_none() && (r.sleep.is_none() || r.agent.is_some()) { " ↗" } else { "" };
        // плашка агента: цветной фон — Claude оранжевая, Codex бирюзовая, своя команда серая
        let tag = format!(" {} ", r.kind.title());
        let bot_tag = if r.bot { " бот " } else { "" };
        // плашка профиля — только когда профилей больше одного (иначе она ничего не говорит)
        let prof_tag = if many { format!(" {} ", clip(&r.profile, 10)) } else { String::new() };
        let shown = match &r.note {
            Some(n) => format!("{}: {}", r.name, n.task),
            None if r.title.is_empty() => r.name.clone(),
            None => r.title.clone(),
        };
        let sel = if idx == app.sel { Style::new().bg(app.col("surface")).add_modifier(Modifier::BOLD) } else { Style::new() };
        // агент бота — под ботом с линией; у бота — сколько его агентов и что с ними
        let branch = match (r.depth, r.last) { (0, _) => "", (_, true) => "└ ", _ => "├ " };
        let mut kid_spans: Vec<Span> = Vec::new();
        if r.kids[3] > 0 {
            kid_spans.push(Span::styled(format!(" ⑂{}", r.kids[3]), sel.fg(app.col("muted"))));
            for (n, mark, key) in [(r.kids[0], "●", "yellow"), (r.kids[1], "◐", "accent"), (r.kids[2], "✓", "green")] {
                if n > 0 { kid_spans.push(Span::styled(format!(" {mark}{n}"), sel.fg(app.col(key)))); }
            }
        }
        let kid_w: usize = kid_spans.iter().map(|s| s.content.chars().count()).sum();
        let badges = tag.chars().count() + bot_tag.chars().count() + prof_tag.chars().count() + branch.chars().count() + kid_w;
        let name = clip(&format!("{shown}{ext}"), w.saturating_sub(tail.chars().count() + badges + 4));
        let pad = w.saturating_sub(name.chars().count() + badges + tail.chars().count() + 3);
        // выбранную строку подсвечиваем сами, кроме плашки агента: подсветка List закрасила бы
        // и её фон (плашка Claude на выбранной строке пропадала)
        let mut spans = vec![
            Span::styled(branch, sel.fg(app.col("muted"))),
            Span::styled(format!("{dot} "), sel.fg(color)),
            Span::styled(name, sel),
        ];
        spans.extend(kid_spans);
        ListItem::new(Line::from([spans, vec![
            Span::styled(" ", sel),
            Span::styled(prof_tag, Style::new().fg(app.col("bg")).bg(app.profile_color(&r.profile))),
            Span::styled(bot_tag, Style::new().fg(app.col("bg")).bg(app.col("magenta")).add_modifier(Modifier::BOLD)),
            Span::styled(tag, Style::new().fg(app.col("bg")).bg(app.col(r.kind.color_key())).add_modifier(Modifier::BOLD)),
            Span::styled(" ".repeat(pad + 1), sel),
            Span::styled(tail, sel.fg(color)),
        ]].concat()))
    }).collect();
    let empty = app.rows.is_empty();
    // заголовок: какой профиль на виду (Tab — следующий)
    let list_title = match &app.view {
        Some(v) => Line::from(vec![Span::styled(" агенты и пространства · ", title),
                                   Span::styled(format!("{v} "), title.fg(app.profile_color(v)))]),
        None if many => Line::from(Span::styled(" агенты и пространства · все профили ", title)),
        None => Line::from(Span::styled(" агенты и пространства ", title)),
    };
    let list = List::new(items)
        .block(Block::bordered().border_type(BorderType::Rounded).border_style(border).title(list_title))
        .highlight_style(Style::new());
    let mut ls = ListState::default().with_selected((!empty).then_some(app.sel));
    f.render_stateful_widget(list, left, &mut ls);
    if empty {
        let p = Paragraph::new(vec![
            Line::raw(""),
            Line::styled("  пока пусто", Style::new().fg(app.col("muted"))),
            Line::styled("  n — новое пространство", Style::new().fg(app.col("muted"))),
        ]);
        f.render_widget(p, left.inner(ratatui::layout::Margin::new(1, 1)));
    }

    // --- справа: выбранное ---
    let mut lines: Vec<Line> = Vec::new();
    let mut head = String::from(" nest ");
    let mut full = false; // сообщение бота — на всю панель (экрана агента под ним нет)
    if let Some(n) = app.current().and_then(|r| r.note.as_ref()) {
        full = true;
        head = if n.switch.is_some() { format!(" сообщение · {} ", n.bot) } else { format!(" сообщение · бот {} ", n.bot) };
        lines.push(Line::from(vec![
            Span::styled(format!("{} назад · ", age(n.ts)), Style::new().fg(app.col("muted"))),
            Span::styled(format!("задача: {}", n.task), Style::new().fg(app.col("magenta"))),
        ]));
        lines.push(Line::raw(""));
        for l in n.text.lines() {
            lines.push(Line::raw(l.to_string()));
        }
        lines.push(Line::raw(""));
        let how = if n.switch.is_some() { "y — продолжить на другом аккаунте (тот же разговор) · Enter — открыть пространство · x — убрать" }
                  else { "Enter — открыть разговор с ботом (он помнит контекст) · x — убрать" };
        lines.push(Line::styled(how, Style::new().fg(app.col("muted"))));
    } else if let Some(r) = app.current() {
        let who = if r.account.is_empty() { r.profile.clone() } else { format!("{} / {}", r.profile, r.account) };
        head = format!(" {} · {} · {} · {} ", r.name, r.kind.title(), who, r.dir.replace(&crate::util::home().to_string_lossy().to_string(), "~"));
        if let Some(a) = &r.agent {
            let (_, color) = state_style(app, Some(a.state));
            lines.push(Line::from(vec![
                Span::styled(format!("{} ", a.state.label()), Style::new().fg(color).add_modifier(Modifier::BOLD)),
                Span::styled(format!("· {}", age(a.since)), Style::new().fg(app.col("muted"))),
            ]));
            if !a.task.is_empty() {
                lines.push(Line::from(vec![Span::styled("задача: ", Style::new().fg(app.col("muted"))), Span::raw(clip(&a.task, 400))]));
            }
            if !a.msg.is_empty() {
                let c = if a.state == St::Waiting { app.col("yellow") } else { app.col("fg") };
                lines.push(Line::styled(clip(&a.msg, 600), Style::new().fg(c)));
            }
        } else if r.session.is_some() {
            lines.push(Line::styled("агент не запущен (в окне обычный bash)", Style::new().fg(app.col("muted"))));
        }
        if let (Some(_), Some(_)) = (&r.sleep, &r.agent) {
            lines.push(Line::styled("взят под nest; сейчас открыт в обычном терминале — после его закрытия или перезагрузки Enter продолжит разговор здесь", Style::new().fg(app.col("muted"))));
        } else if let Some(w) = &r.sleep {
            lines.push(Line::styled(format!("спит · {}", age(r.since)), Style::new().fg(app.col("muted")).add_modifier(Modifier::BOLD)));
            if !w.task.is_empty() {
                lines.push(Line::from(vec![Span::styled("последняя задача: ", Style::new().fg(app.col("muted"))), Span::raw(clip(&w.task, 400))]));
            }
            let how = if w.session.is_empty() { "Enter — поднять (новый разговор)" } else { "Enter — поднять и продолжить тот же разговор" };
            lines.push(Line::styled(how, Style::new().fg(app.col("accent"))));
        } else if r.session.is_none() {
            lines.push(Line::styled("открыт в обычном терминале — здесь только статус · a — взять под nest (переживёт перезагрузку)", Style::new().fg(app.col("muted"))));
        }
    }
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(border).title(Span::styled(head, title));
    let inner = block.inner(right);
    f.render_widget(block, right);
    let info_h = if full { inner.height } else if lines.is_empty() { 0 } else { (lines.len() as u16 + 3).min(inner.height / 2) };
    let [info, screen] = Layout::vertical([Constraint::Length(info_h), Constraint::Min(0)]).areas(inner);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), info);
    if !app.screen.is_empty() && screen.height > 2 {
        // экран агента без пустых строк (у Claude между разговором и полем ввода — пустота),
        // последние строки, что влезают
        // Длинные строки переносим: набираем строки с конца, пока их перенесённая высота влезает.
        let h = screen.height as usize - 1;
        let w = (screen.width as usize).max(1);
        // окно агента шире превью: разделители «────» режем по ширине, у длинных строк убираем
        // отступ слева (Claude выравнивает часть строк по правому краю пробелами)
        let all: Vec<String> = app.screen.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let t = l.trim_end();
                if t.trim().chars().all(|c| c == '─' || c == '━') {
                    "─".repeat(w)
                } else if Line::raw(t).width() > w {
                    t.trim_start().to_string()
                } else {
                    t.to_string()
                }
            })
            .collect();
        let mut used = 0;
        let mut from = all.len();
        while from > 0 {
            let rows = Line::raw(all[from - 1].as_str()).width().div_ceil(w).max(1);
            if used + rows > h {
                break;
            }
            used += rows;
            from -= 1;
        }
        let mut sl = vec![Line::styled("─".repeat(screen.width as usize), border)];
        sl.extend(all[from..].iter().map(|l| Line::raw(l.clone())));
        f.render_widget(Paragraph::new(sl).wrap(Wrap { trim: false }), screen);
    }

    // --- подсказка / статус ---
    let hint = match app.mode {
        Mode::List if app.current().and_then(|r| r.note.as_ref()).map(|n| n.switch.is_some()).unwrap_or(false) =>
            "y — продолжить на другом аккаунте · Enter — открыть пространство · x — убрать · q спрятать",
        Mode::List if app.current().map(|r| r.note.is_some()).unwrap_or(false) =>
            "Enter — открыть разговор с ботом · x — убрать сообщение · b новый бот · q спрятать",
        Mode::List => "Enter открыть · n новое · b бот · Tab вид · u профили · d ревью · h история · p действия · / поиск · r имя · c аккаунт · i написать · y разрешить · x усыпить · ? все клавиши · q",
        Mode::Help => "любая клавиша — назад",
        Mode::Mcp { .. } => "↑↓/Пробел — прокрутка · Esc — назад · подключают агенты: claude mcp add -s project (бот/проект) или -s user (профиль)",
        Mode::Switch { .. } => "↑↓ — аккаунт · Enter — перейти (агент поднимется с тем же разговором) · Esc — отмена",
        Mode::Profiles { confirm: true, .. } => "y / Enter — удалить профиль · другая — отмена",
        Mode::Profiles { .. } => "↑↓ профиль · ←→/Tab аккаунт · l войти заново (Codex: L — кодом) · m MCP · n новый · Enter/e изменить · r правила профиля · g общие правила · a добавить аккаунт · x удалить (пустой) · Esc назад",
        Mode::ProfileForm(_) => "Tab — поле · Пробел/←→ — цвет · пустые папки = ~/profiles/<имя>/… · Enter — сохранить · Esc — отмена",
        Mode::AddAccount { .. } => "Tab — поле · Пробел/←→ — Claude/Codex, вход: браузер/код · Enter — создать и открыть окно входа · Esc — отмена",
        Mode::NewBot { .. } => "Tab — поле · Пробел/←→ — профиль, агент, аккаунт · Enter — создать · Esc — отмена",
        Mode::Search(_) => "печатай — список сужается · Enter — оставить фильтр · Esc — сбросить",
        Mode::Rename(_) => "Enter — сохранить название (пусто — вернуть имя) · Esc — отмена",
        Mode::History { .. } => "↑↓ — выбрать · Enter — открыть этот разговор в отдельном пространстве · Esc — назад",
        Mode::Actions(_) => "↑↓ или цифра — выбрать · Enter — поручить агенту · Esc — отмена · свои: ~/.config/nest/actions",
        Mode::Review(ref rv) if rv.input.is_some() => "пиши замечание · Enter — сохранить · Esc — отмена",
        Mode::Review(_) => "↑↓ строка · Пробел/b страница · ]/[ файл · c замечание · x убрать · s отправить агенту · Esc закрыть",
        Mode::New { .. } => "Tab — поле · Пробел/←→ — профиль, агент, аккаунт, worktree · Enter — создать · Esc — отмена",
        Mode::Send(_) => "Enter — отправить агенту · Esc — отмена",
        Mode::Kill if app.current().map(|r| r.sleep.is_some()).unwrap_or(false) =>
            "d — удалить из списка (папка останется) · другая — отмена",
        Mode::Kill => "s — усыпить (память свободна, разговор сохранится) · d — удалить из списка · другая — отмена",
    };
    let mut text = if app.status.is_empty() { hint.to_string() } else { format!("{} │ {hint}", app.status) };
    if !app.filter.is_empty() && matches!(app.mode, Mode::List) {
        text = format!("поиск «{}» (Esc — сбросить) │ {text}", app.filter);
    }
    f.render_widget(Paragraph::new(Span::styled(format!(" {text}"), Style::new().fg(app.col("muted")))), help);

    // --- окна поверх ---
    match &app.mode {
        Mode::New { field, name, profile, agent, account, dir, wt, prompt } => {
            let area = centered(f.area(), 74, 18);
            f.render_widget(Clear, area);
            let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent"))).title(Span::styled(" новое пространство ", title));
            let own = *agent == 2;
            let pr = app.profile_at(*profile);
            let accs = acc_names(&pr.name, &kind_at(*agent, prompt));
            let choice: String = crate::agents::CHOICES.iter().enumerate()
                .map(|(i, c)| if i == *agent { format!("[{c}]") } else { c.to_string() })
                .collect::<Vec<_>>().join("  ");
            let agent_color = app.col(match *agent { 0 => "accent2", 1 => "cyan", _ => "muted" });
            let acc_text = if own { "— (своя команда)".to_string() } else { pick_text(&accs, *account, "нет — nest account add") };
            let fields = [
                ("имя", name.clone(), Style::new()),
                ("профиль", pick_text(&app.profiles.iter().map(|p| p.name.clone()).collect::<Vec<_>>(), *profile, ""), Style::new().fg(app.col(&pr.color))),
                ("агент", choice, Style::new().fg(agent_color)),
                ("аккаунт", acc_text, Style::new()),
                ("папка", dir.clone(), Style::new()),
                ("worktree", if *wt { "да — отдельная копия репо и ветка nest/<имя>".into() } else { "нет — прямо в папке".into() }, Style::new()),
                (if own { "команда" } else { "задача" }, prompt.clone(), Style::new()),
            ];
            let mut l = vec![Line::raw("")];
            for (i, (k, v, st)) in fields.iter().enumerate() {
                let on = i == *field;
                let cursor = if on && matches!(i, 0 | 4 | 6) { "▏" } else { "" };
                l.push(Line::from(vec![
                    Span::styled(format!(" {:>9}  ", k), Style::new().fg(if on { app.col("accent") } else { app.col("muted") })),
                    Span::styled(format!("{v}{cursor}"), if on { st.add_modifier(Modifier::BOLD) } else { *st }),
                ]));
                l.push(Line::raw(""));
            }
            l.push(Line::styled(if own { " команда — что запустить в окне (например: aider, gemini)" }
                                else { " задача — первое сообщение агенту (можно пусто)" }, Style::new().fg(app.col("muted"))));
            f.render_widget(Paragraph::new(l).block(b).wrap(Wrap { trim: false }), area);
        }
        Mode::Search(q) | Mode::Rename(q) => {
            let what = if matches!(app.mode, Mode::Search(_)) { " поиск " } else { " название в списке " };
            let area = centered(f.area(), 60, 3);
            f.render_widget(Clear, area);
            let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent"))).title(Span::styled(what, title));
            f.render_widget(Paragraph::new(format!("{q}▏")).block(b), area);
        }
        Mode::History { items, sel, base, kind, .. } => {
            let cur = reg::load(base).map(|w| w.session).unwrap_or_default();
            let h = (items.len() as u16 + 4).min(f.area().height.saturating_sub(4));
            let area = centered(f.area(), 110, h);
            f.render_widget(Clear, area);
            let head = format!(" история {} · {} ", kind.title(), base);
            let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col(kind.color_key()))).title(Span::styled(head, title));
            let inner_w = area.width.saturating_sub(4) as usize;
            let visible = h.saturating_sub(3) as usize;
            let from = sel.saturating_sub(visible.saturating_sub(1));
            let mut l = vec![];
            for (i, it) in items.iter().enumerate().skip(from).take(visible) {
                let mark = if it.id == cur { "● сейчас " } else { "" };
                let size = if it.size >= 1 << 20 { format!("{:.1} МБ", it.size as f64 / 1048576.0) } else { format!("{} КБ", it.size / 1024) };
                let meta = format!("{:>4} назад  {:>8}  ", age(it.when), size);
                let t = clip(&format!("{mark}{}", it.title), inner_w.saturating_sub(meta.chars().count() + 2));
                let st = if i == *sel { Style::new().bg(app.col("surface")).add_modifier(Modifier::BOLD) } else { Style::new() };
                l.push(Line::from(vec![
                    Span::styled(meta, st.fg(app.col("muted"))),
                    Span::styled(t, if it.id == cur { st.fg(app.col("green")) } else { st }),
                ]));
            }
            f.render_widget(Paragraph::new(l).block(b), area);
        }
        Mode::Actions(sel) => {
            let list = actions();
            let area = centered(f.area(), 60, list.len() as u16 + 4);
            f.render_widget(Clear, area);
            let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent"))).title(Span::styled(" поручить агенту ", title));
            let l: Vec<Line> = std::iter::once(Line::raw("")).chain(list.iter().enumerate().map(|(i, (label, _))| {
                let st = if i == *sel { Style::new().bg(app.col("surface")).add_modifier(Modifier::BOLD) } else { Style::new() };
                Line::from(vec![Span::styled(format!(" {} ", i + 1), st.fg(app.col("accent"))), Span::styled(format!(" {label}"), st)])
            })).collect();
            f.render_widget(Paragraph::new(l).block(b), area);
        }
        Mode::Review(rv) => draw_review(f, app, rv, title),
        Mode::NewBot { field, name, profile, codex, account } => {
            let area = centered(f.area(), 66, 13);
            f.render_widget(Clear, area);
            let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("magenta"))).title(Span::styled(" новый бот ", title));
            let pr = app.profile_at(*profile);
            let (agent, ac, kind) = if *codex { ("Codex", "cyan", crate::agents::Kind::Codex) } else { ("Claude", "accent2", crate::agents::Kind::Claude) };
            let accs = acc_names(&pr.name, &kind);
            let names: Vec<String> = app.profiles.iter().map(|p| p.name.clone()).collect();
            let label = |i: usize, k: &str| Span::styled(format!(" {:>8}  ", k), Style::new().fg(if i == *field { app.col("accent") } else { app.col("muted") }));
            let bold = |i: usize| if i == *field { Modifier::BOLD } else { Modifier::empty() };
            let l = vec![
                Line::raw(""),
                Line::from(vec![label(0, "имя"), Span::styled(format!("{name}{}", if *field == 0 { "▏" } else { "" }), Style::new().add_modifier(bold(0)))]),
                Line::from(vec![label(1, "профиль"), Span::styled(pick_text(&names, *profile, ""), Style::new().fg(app.col(&pr.color)).add_modifier(bold(1)))]),
                Line::from(vec![label(2, "агент"), Span::styled(format!(" {agent} "), Style::new().fg(app.col("bg")).bg(app.col(ac)).add_modifier(bold(2)))]),
                Line::from(vec![label(3, "аккаунт"), Span::styled(pick_text(&accs, *account, "нет — nest account add"), Style::new().add_modifier(bold(3)))]),
                Line::raw(""),
                Line::styled(format!(" папка {}/<имя>: роль, память, журнал.", pr.bots), Style::new().fg(app.col("muted"))),
                Line::styled(" В первом разговоре бот спросит, чем ему заниматься,", Style::new().fg(app.col("muted"))),
                Line::styled(" и сам запишет свою роль.", Style::new().fg(app.col("muted"))),
            ];
            f.render_widget(Paragraph::new(l).block(b), area);
        }
        Mode::Profiles { sel, confirm, acc } => draw_profiles(f, app, *sel, *confirm, *acc, title),
        Mode::ProfileForm(pf) => draw_pform(f, app, pf, title),
        Mode::AddAccount { profile, field, name, codex, device, .. } => {
            let area = centered(f.area(), 70, if *codex { 11 } else { 10 });
            f.render_widget(Clear, area);
            let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.profile_color(profile)))
                .title(Span::styled(format!(" новый аккаунт · профиль {profile} "), title));
            let (agent, ac) = if *codex { ("Codex", "cyan") } else { ("Claude", "accent2") };
            let label = |i: usize, k: &str| Span::styled(format!(" {:>8}  ", k), Style::new().fg(if i == *field { app.col("accent") } else { app.col("muted") }));
            let mut l = vec![
                Line::raw(""),
                Line::from(vec![label(0, "имя"), Span::raw(format!("{name}{}", if *field == 0 { "▏" } else { "" }))]),
                Line::from(vec![label(1, "агент"), Span::styled(format!(" {agent} "), Style::new().fg(app.col("bg")).bg(app.col(ac)).add_modifier(Modifier::BOLD))]),
            ];
            if *codex {
                let way = if *device { "код на другом устройстве" } else { "ссылка в браузере" };
                l.push(Line::from(vec![label(2, "вход"), Span::raw(way)]));
            }
            l.extend([
                Line::raw(""),
                Line::styled(" Папка ~/.local/share/nest/accounts/<имя> (700), хуки nest в ней.", Style::new().fg(app.col("muted"))),
                Line::styled(" Потом откроется окно агента в этой папке — войди сам", Style::new().fg(app.col("muted"))),
                Line::styled(match (*codex, *device) {
                    (true, true) => " (codex login --device-auth).",
                    (true, false) => " (codex login).",
                    _ => " (Claude спросит тему и предложит войти; потом /exit).",
                }, Style::new().fg(app.col("muted"))),
            ]);
            f.render_widget(Paragraph::new(l).block(b), area);
        }
        Mode::Help => draw_help(f, app, title),
        Mode::Mcp { lines, top, back } => draw_mcp(f, app, lines, *top, *back, title),
        Mode::Switch { ws, accs, sel } => {
            let cur = reg::load(ws).map(|w| w.account_name()).unwrap_or_default();
            let area = centered(f.area(), 100, accs.len() as u16 * 3 + 5);
            f.render_widget(Clear, area);
            let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent")))
                .title(Span::styled(format!(" аккаунт для «{ws}» "), title));
            let iw = area.width.saturating_sub(8) as usize;
            let mut l = vec![Line::raw("")];
            for (i, a) in accs.iter().enumerate() {
                let info = crate::profile::account(a).map(|x| crate::accinfo::get(&x)).unwrap_or_default();
                let st = if i == *sel { Style::new().bg(app.col("surface")).add_modifier(Modifier::BOLD) } else { Style::new() };
                let mark = if *a == cur { "  ← сейчас" } else { "" };
                let full = crate::limits::exhausted(a).map(|w| format!("  лимит {} исчерпан до {}", w.name, crate::util::stamp(w.resets))).unwrap_or_default();
                l.push(Line::from(vec![Span::styled(format!(" {} {a} ", if i == *sel { "▸" } else { " " }), st),
                    Span::styled(clip(&info.who(), iw.saturating_sub(a.chars().count() + 14)), st.fg(app.col("muted"))),
                    Span::styled(mark, st.fg(app.col("green"))), Span::styled(full, st.fg(app.col("red")))]));
                let (login, ok) = info.login_text();
                l.push(Line::styled(format!("     {}", clip(&login, iw)), Style::new().fg(app.col(if ok { "muted" } else { "yellow" }))));
                l.push(Line::styled(format!("     {}", clip(&info.limits_text().unwrap_or_else(|| "лимиты: ещё не видел".into()), iw)), Style::new().fg(app.col("muted"))));
            }
            f.render_widget(Paragraph::new(l).block(b), area);
        }
        Mode::Send(t) => {
            let area = centered(f.area(), 70, 3);
            f.render_widget(Clear, area);
            let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent"))).title(Span::styled(" написать агенту ", title));
            f.render_widget(Paragraph::new(format!("{t}▏")).block(b), area);
        }
        _ => {}
    }
}

/// Профили: у каждого цвет, папки, git, аккаунты и сколько от них пространств и ботов.
fn draw_profiles(f: &mut Frame, app: &App, sel: usize, confirm: bool, acc: usize, title: Style) {
    let full = f.area();
    let area = Rect { x: full.x + 2, y: full.y + 1, width: full.width.saturating_sub(4), height: full.height.saturating_sub(3) };
    f.render_widget(Clear, area);
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent")))
        .title(Span::styled(format!(" профили · {} ", app.profiles.len()), title));
    let inner = b.inner(area);
    f.render_widget(b, area);
    let w = inner.width as usize;
    let muted = Style::new().fg(app.col("muted"));
    // реестр и аккаунты — один раз на кадр
    let all_ws = reg::all();
    let accs = crate::profile::accounts();
    let infos: Vec<(String, crate::accinfo::Info)> = accs.iter().map(|a| (a.name.clone(), crate::accinfo::get(a))).collect();
    let count = |f: &dyn Fn(&Ws) -> bool| -> (usize, usize) {
        let ws: Vec<&Ws> = all_ws.iter().filter(|w| f(w)).collect();
        let bots = ws.iter().filter(|w| w.bot).count();
        (ws.len() - bots, bots)
    };
    let short = |p: &str| p.replace(&crate::util::home().to_string_lossy().to_string(), "~");
    // (номер профиля, строка) — чтобы прокрутить к выбранному
    let mut rows: Vec<(usize, Line)> = Vec::new();
    for (i, p) in app.profiles.iter().enumerate() {
        let on = i == sel;
        let bg = if on { Style::new().bg(app.col("surface")) } else { Style::new() };
        let (ws, bots) = count(&|w: &Ws| w.profile_name() == p.name);
        let head = vec![
            Span::styled(if on { " ▸ " } else { "   " }, bg.fg(app.col("accent"))),
            Span::styled(format!(" {} ", p.name), Style::new().fg(app.col("bg")).bg(app.col(&p.color)).add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {}  · пространств {ws} · ботов {bots}{}", p.color,
                if p.name == crate::profile::DEFAULT { " · основной" } else { "" }), bg.fg(app.col("muted"))),
        ];
        let used: usize = head.iter().map(|s| s.content.chars().count()).sum();
        let mut head = head;
        head.push(Span::styled(" ".repeat(w.saturating_sub(used)), bg));
        rows.push((i, Line::from(head)));
        rows.push((i, Line::from(vec![Span::styled("      папки  ", muted),
            Span::raw(clip(&format!("проекты {} · боты {}", p.projects, p.bots), w.saturating_sub(13)))])));
        let git = if p.git_name.is_empty() && p.git_email.is_empty() && p.ssh_key.is_empty() {
            Span::styled("общий (~/.gitconfig)", muted)
        } else {
            let mut g = format!("{} <{}>", if p.git_name.is_empty() { "—" } else { &p.git_name }, if p.git_email.is_empty() { "—" } else { &p.git_email });
            if !p.ssh_key.is_empty() { g.push_str(&format!(" · ключ {}", p.ssh_key)); }
            Span::raw(clip(&g, w.saturating_sub(13)))
        };
        let mut gl = vec![Span::styled("        git  ", muted), git];
        if !p.remotes.is_empty() {
            gl.push(Span::styled(clip(&format!("  · пуш только в {}", p.remotes.join(", ")), w / 2), Style::new().fg(app.col("green"))));
        }
        if !p.ssh_key.is_empty() && !crate::util::expand(&p.ssh_key).is_file() {
            gl.push(Span::styled("  нет файла ключа", Style::new().fg(app.col("yellow"))));
        }
        rows.push((i, Line::from(gl)));
        let ssh = match crate::profile::ssh_config(p) {
            Some(c) => Span::raw(clip(&format!("{}{}", crate::util::tilde(&c), if p.ssh_config.is_empty() { " (найден сам)" } else { "" }), w.saturating_sub(13))),
            None if !p.ssh_config.is_empty() => Span::styled(clip(&format!("{} — нет файла", p.ssh_config), w.saturating_sub(13)), Style::new().fg(app.col("yellow"))),
            None => Span::styled("общий (~/.ssh)", muted),
        };
        rows.push((i, Line::from(vec![Span::styled("        ssh  ", muted), ssh])));
        let (rf, rn) = crate::rules::summary(&p.name);
        rows.push((i, Line::from(vec![Span::styled("    правила  ", muted),
            if rn == 0 { Span::styled("только общие — r: свои", muted) }
            else { Span::raw(clip(&format!("{rn} строк · {rf} · r: править", ), w.saturating_sub(13))) }])));
        rows.push((i, Line::from(vec![Span::styled("     скиллы  ", muted),
            Span::raw(clip(&format!("{} · {} · nest skills, nest mcp", crate::skills::summary(&p.name), crate::mcpsync::summary(&p.name)), w.saturating_sub(13)))])));
        let mine: Vec<&crate::profile::Account> = accs.iter().filter(|a| a.profile == p.name).collect();
        if mine.is_empty() {
            rows.push((i, Line::from(vec![Span::styled("   аккаунты  ", muted), Span::styled("нет — a: добавить", Style::new().fg(app.col("yellow")))])));
        }
        for (j, a) in mine.iter().enumerate() {
            let kind = crate::agents::Kind::parse(&a.agent);
            let (ws, bots) = count(&|w: &Ws| w.account_name() == a.name);
            let dir = short(&a.config_dir().to_string_lossy());
            let picked = on && j == acc;
            rows.push((i, Line::from(vec![
                Span::styled(if j == 0 { "   аккаунты " } else { "            " }, muted),
                Span::styled(if picked { "▸" } else { " " }, Style::new().fg(app.col("accent"))),
                Span::styled(format!(" {} ", kind.title()), Style::new().fg(app.col("bg")).bg(app.col(kind.color_key()))),
                Span::styled(format!(" {} ", a.name), if picked { Style::new().add_modifier(Modifier::BOLD) } else { Style::new() }),
                Span::styled(clip(&format!("· пространств {ws} · ботов {bots} · {dir}"), w.saturating_sub(24 + a.name.chars().count())), muted),
            ])));
            // почта, тариф, вход, лимиты — из файлов аккаунта (токены не показываются)
            let info = infos.iter().find(|(n, _)| n == &a.name).map(|(_, i)| i.clone()).unwrap_or_default();
            let pad = "                 ";
            rows.push((i, Line::from(vec![Span::styled(pad, muted), Span::raw(clip(&info.who(), w.saturating_sub(18)))])));
            let (login, ok) = info.login_text();
            rows.push((i, Line::from(vec![Span::styled(pad, muted),
                Span::styled(clip(&login, w.saturating_sub(18)), Style::new().fg(app.col(if ok { "green" } else { "yellow" })))])));
            let lim = info.limits_text().unwrap_or_else(|| "лимиты: ещё не видел".into());
            let full_lim = info.limits.iter().any(|l| l.used >= 100.0 && l.resets > crate::util::now());
            rows.push((i, Line::from(vec![Span::styled(pad, muted),
                Span::styled(clip(&lim, w.saturating_sub(18)), if full_lim { Style::new().fg(app.col("red")) } else { muted })])));
        }
        rows.push((i, Line::raw("")));
    }
    let mut h = inner.height as usize;
    if confirm {
        h = h.saturating_sub(2);
    }
    let first = rows.iter().position(|(i, _)| *i == sel).unwrap_or(0);
    let last = rows.iter().rposition(|(i, _)| *i == sel).unwrap_or(0);
    // выбранный профиль целиком на экране
    let from = if last + 1 > h { (last + 1 - h).min(first) } else { 0 };
    let view: Vec<Line> = rows.into_iter().skip(from).take(h).map(|(_, l)| l).collect();
    f.render_widget(Paragraph::new(view), Rect { height: h as u16, ..inner });
    if confirm {
        let p = app.profile_at(sel);
        let accs: Vec<String> = accs.iter().filter(|a| a.profile == p.name && a.dir.is_some()).map(|a| a.name.clone()).collect();
        let tail = if accs.is_empty() { String::new() } else { format!("; аккаунты {} отвяжутся (папки с входом останутся)", accs.join(", ")) };
        let q = Paragraph::new(vec![
            Line::styled(format!(" удалить профиль «{}»? Папки проектов и ботов на диске останутся{tail}.", p.name), Style::new().fg(app.col("yellow")).add_modifier(Modifier::BOLD)),
            Line::styled(" y / Enter — удалить · другая клавиша — отмена", muted),
        ]).wrap(Wrap { trim: false });
        f.render_widget(q, Rect { y: inner.y + h as u16, height: 2, ..inner });
    }
}

fn draw_pform(f: &mut Frame, app: &App, pf: &PForm, title: Style) {
    let area = centered(f.area(), 84, 28);
    f.render_widget(Clear, area);
    let color = pf.colors[pf.color].clone();
    let head = if pf.create { " новый профиль ".to_string() } else { format!(" профиль {} ", pf.name) };
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col(&color))).title(Span::styled(head, title));
    let palette: Vec<Span> = pf.colors.iter().enumerate().flat_map(|(i, c)| {
        let st = Style::new().fg(app.col("bg")).bg(app.col(c));
        let st = if i == pf.color { st.add_modifier(Modifier::BOLD) } else { st };
        [Span::styled(if i == pf.color { format!("[{c}]") } else { format!(" {c} ") }, st), Span::raw(" ")]
    }).collect();
    let def = |what: &str| format!("~/profiles/{}/{what}", if pf.name.trim().is_empty() { "<имя>" } else { pf.name.trim() });
    let mut l = vec![Line::raw("")];
    for (i, k) in PFORM_FIELDS.iter().enumerate() {
        let on = i == pf.field;
        let lab = Span::styled(format!(" {:>10}  ", k), Style::new().fg(if on { app.col("accent") } else { app.col("muted") }));
        let cursor = if on && i != 1 && (i != 0 || pf.create) { "▏" } else { "" };
        let bold = if on { Modifier::BOLD } else { Modifier::empty() };
        let val = |v: &str, hint: String| -> Vec<Span> {
            if v.is_empty() && !hint.is_empty() {
                vec![Span::raw(cursor.to_string()), Span::styled(hint, Style::new().fg(app.col("muted")))]
            } else {
                vec![Span::styled(format!("{v}{cursor}"), Style::new().add_modifier(bold))]
            }
        };
        let mut spans = vec![lab];
        match i {
            0 if !pf.create => spans.push(Span::styled(pf.name.clone(), Style::new().fg(app.col("muted")))),
            0 => spans.extend(val(&pf.name, "a-z, 0-9, «-»".into())),
            1 => spans.extend(palette.clone()),
            2 => spans.extend(val(&pf.projects, def("projects"))),
            3 => spans.extend(val(&pf.bots, def("bots"))),
            4 => spans.extend(val(&pf.git_name, "пусто — общий git".into())),
            5 => spans.extend(val(&pf.git_email, String::new())),
            7 => {
                let p = pf.profile();
                let found = crate::profile::ssh_config(&p);
                let hint = match &found {
                    Some(c) => format!("пусто — {} (найден)", crate::util::tilde(c)),
                    None if p.name == crate::profile::DEFAULT => "пусто — обычный ~/.ssh".into(),
                    None => format!("пусто — {}/.ssh/config, если появится", def("").trim_end_matches('/')),
                };
                spans.extend(val(&pf.ssh_config, hint));
                if !pf.ssh_config.trim().is_empty() && found.is_none() {
                    spans.push(Span::styled("  нет файла", Style::new().fg(app.col("yellow"))));
                }
            }
            8 => spans.extend(val(&pf.remotes, "gitlab.com:deellaydev/*, … — пусто: куда угодно".into())),
            _ => {
                spans.extend(val(&pf.ssh_key, "~/.ssh/<ключ> — только путь".into()));
                if !pf.ssh_key.trim().is_empty() && !crate::util::expand(pf.ssh_key.trim()).is_file() {
                    spans.push(Span::styled("  нет файла — создашь сам", Style::new().fg(app.col("yellow"))));
                }
            }
        }
        l.push(Line::from(spans));
        l.push(Line::raw(""));
    }
    l.push(Line::styled(" git профиля — у агентов nest и в обычном терминале внутри папки проектов.", Style::new().fg(app.col("muted"))));
    l.push(Line::styled(" Ключ создаёшь сам (ssh-keygen); здесь — только путь к нему.", Style::new().fg(app.col("muted"))));
    l.push(Line::styled(" ssh config — хосты профиля: ssh/scp/sftp его агентов и git (ssh -F).", Style::new().fg(app.col("muted"))));
    l.push(Line::styled(" «Пуш только в» — git откажет в push в другой репозиторий (хук pre-push).", Style::new().fg(app.col("muted"))));
    if !pf.create {
        l.push(Line::styled(" Имя не меняется: по нему пространства и аккаунты знают свой профиль.", Style::new().fg(app.col("muted"))));
    }
    f.render_widget(Paragraph::new(l).block(b).wrap(Wrap { trim: false }), area);
}

/// `?` — все клавиши экрана.
fn draw_help(f: &mut Frame, app: &App, title: Style) {
    const KEYS: &[(&str, &str)] = &[
        ("Enter", "открыть пространство в окне (спящее — поднять)"),
        ("↑↓ / j k", "выбор"),
        ("n", "новое пространство"),
        ("b", "новый бот"),
        ("i", "написать агенту"),
        ("y", "разрешить (Enter в запросе агента)"),
        ("p", "быстрые поручения: коммит, MR, тесты, ревью…"),
        ("d", "ревью изменений: c — замечание, s — отправить агенту"),
        ("h", "история разговоров в папке"),
        ("/", "поиск"),
        ("r", "название в списке"),
        ("c", "сменить аккаунт (тот же профиль и агент; разговор продолжится)"),
        ("a", "взять агента из обычного терминала под nest"),
        ("x", "закрыть: s — усыпить, d — удалить из списка"),
        ("Tab", "вид: все профили → один профиль → …"),
        ("u", "профили: список, n новый, Enter изменить,"),
        ("", "a аккаунт (окно входа), x удалить пустой,"),
        ("", "←→ аккаунт: почта, вход, лимиты; l войти заново,"),
        ("", "  Codex: l — браузер, L — код на другом устройстве,"),
        ("", "r правила профиля, g общие правила (всем агентам),"),
        ("", "m MCP профиля: аккаунты, боты, проекты (только имена)"),
        ("A", "nest atlas: карта настроек агентов на весь экран"),
        ("W", "доски профиля (Excalidraw): нарисовать и → агенту"),
        ("?", "эта подсказка"),
        ("", ""),
        ("", "Окно бота: слева боты и агенты профиля, справа воркеры,"),
        ("", "джобы (Enter — ответ, r — запустить сейчас) и аккаунт;"),
        ("", "у воркера — ветка и MR (o — открыть MR в браузере)."),
        ("Ctrl+B ←→", "между панелями; Esc в панели — назад в чат"),
        ("Ctrl+B B", "левая панель: убрать / вернуть"),
        ("Ctrl+B S", "правая панель: убрать / вернуть (q в панели — убрать)"),
        ("", ""),
        ("q / Esc", "спрятать экран"),
        ("", ""),
        ("", "Буквы работают и в русской раскладке."),
        ("", "Win+O — показать / спрятать nest."),
        ("", "Все клавиши системы — Win+/."),
    ];
    let area = centered(f.area(), 72, KEYS.len() as u16 + 4);
    f.render_widget(Clear, area);
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent"))).title(Span::styled(" клавиши nest ", title));
    let l: Vec<Line> = std::iter::once(Line::raw("")).chain(KEYS.iter().map(|(k, v)| Line::from(vec![
        Span::styled(format!(" {:>9}  ", k), Style::new().fg(app.col("accent")).add_modifier(Modifier::BOLD)),
        Span::raw(*v),
    ]))).collect();
    f.render_widget(Paragraph::new(l).block(b), area);
}

/// MCP профиля: строки mcp::report; заголовки профиля/аккаунта/папки — цветом, серверы — как есть.
fn draw_mcp(f: &mut Frame, app: &App, lines: &[String], top: usize, back: usize, title: Style) {
    let full = f.area();
    let area = Rect { x: full.x + 2, y: full.y + 1, width: full.width.saturating_sub(4), height: full.height.saturating_sub(3) };
    f.render_widget(Clear, area);
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent")))
        .title(Span::styled(format!(" MCP · {} ", app.profile_at(back).name), title));
    let inner = b.inner(area);
    f.render_widget(b, area);
    let w = inner.width as usize;
    let view: Vec<Line> = lines.iter().skip(top).take(inner.height as usize).map(|l| {
        let t = crate::util::trunc(l, w);
        if l.starts_with("профиль") { Line::styled(t, Style::new().fg(app.col("accent")).add_modifier(Modifier::BOLD)) }
        else if l.starts_with("  аккаунт") || l.starts_with("  бот") || l.starts_with("  проект") || l.starts_with("  папка") {
            Line::styled(t, Style::new().fg(app.col("accent2")))
        }
        else if l.contains("(выкл)") || l.contains("одобрения") { Line::styled(t, Style::new().fg(app.col("yellow"))) }
        else if l.starts_with("    ") { Line::raw(t) }
        else { Line::styled(t, Style::new().fg(app.col("muted"))) }
    }).collect();
    f.render_widget(Paragraph::new(view), inner);
}

/// Ревью: дифф почти на весь экран — номер строки, код в цветах, замечания под своими строками.
fn draw_review(f: &mut Frame, app: &App, rv: &crate::review::Review, title: Style) {
    use crate::review::K;
    let full = f.area();
    let area = Rect { x: full.x + 2, y: full.y + 1, width: full.width.saturating_sub(4), height: full.height.saturating_sub(3) };
    f.render_widget(Clear, area);
    let head = format!(" ревью · {} · замечаний: {} ", rv.ws, rv.notes.len());
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent"))).title(Span::styled(head, title));
    let inner = b.inner(area);
    f.render_widget(b, area);
    let w = inner.width as usize;
    // все строки экрана: (индекс строки диффа или None для замечания, Line)
    let mut rows: Vec<(Option<usize>, Line)> = Vec::new();
    for (i, l) in rv.lines.iter().enumerate() {
        let sel = i == rv.sel;
        let base = if sel { Style::new().bg(app.col("surface")) } else { Style::new() };
        let (fg, bold) = match l.kind {
            K::File => (app.col("accent"), true),
            K::Hunk => (app.col("cyan"), false),
            K::Add => (app.col("green"), false),
            K::Del => (app.col("red"), false),
            _ => (app.col("fg"), false),
        };
        let st = if bold { base.fg(fg).add_modifier(Modifier::BOLD) } else { base.fg(fg) };
        let gutter = match l.num { Some(n) => format!("{n:>5} "), None => "      ".into() };
        let text = if l.kind == K::File {
            format!("▸ {}", l.file.clone().unwrap_or_default())
        } else {
            l.text.clone()
        };
        let body = crate::util::trunc(&text.replace('\t', "    "), w.saturating_sub(7));
        let pad = w.saturating_sub(6 + body.chars().count());
        rows.push((Some(i), Line::from(vec![
            Span::styled(gutter, base.fg(app.col("muted"))),
            Span::styled(body, st),
            Span::styled(" ".repeat(pad), base),
        ])));
        if let Some(n) = rv.notes.iter().find(|n| n.at == i) {
            rows.push((None, Line::styled(crate::util::trunc(&format!("       » {}", n.text), w), Style::new().fg(app.col("yellow")).add_modifier(Modifier::BOLD))));
        }
        if sel {
            if let Some(t) = &rv.input {
                rows.push((None, Line::styled(crate::util::trunc(&format!("       » {t}▏"), w), Style::new().fg(app.col("yellow")).bg(app.col("surface")))));
            }
        }
    }
    // прокрутка: выбранная строка — примерно в трети экрана
    let h = inner.height as usize;
    let at = rows.iter().position(|(i, _)| *i == Some(rv.sel)).unwrap_or(0);
    let from = at.saturating_sub(h / 3).min(rows.len().saturating_sub(h));
    let view: Vec<Line> = rows.into_iter().skip(from).take(h).map(|(_, l)| l).collect();
    f.render_widget(Paragraph::new(view), inner);
}

/// Выбор из списка: «a  [b]  c»; пусто — подсказка.
fn pick_text(list: &[String], i: usize, empty: &str) -> String {
    if list.is_empty() {
        return empty.to_string();
    }
    list.iter().enumerate().map(|(j, x)| if j == i { format!("[{x}]") } else { x.clone() }).collect::<Vec<_>>().join("  ")
}

fn centered(r: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(r.width);
    let h = h.min(r.height);
    Rect { x: r.x + (r.width - w) / 2, y: r.y + (r.height - h) / 2, width: w, height: h }
}
