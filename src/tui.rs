// Экран nest: слева рабочие пространства и агенты, справа — что происходит в выбранном.
// Данные перечитываются раз в секунду, только пока экран открыт.
// Профили работают все сразу; Tab меняет только вид (все → deellay → …), «Нужно тебе» видно всегда.
use crate::util::NAME;
use crate::reg::{self, Ws};
use crate::state::{self, Agent, St};
use crate::tmux::Session;
use crate::style;
use crate::util::{age, clip, Colors};
use crate::ws;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};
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
    remote: Option<crate::remote::Item>, // пространство другой машины: имя и бот-хозяин — «…@машина»
}

/// Группы среднего списка (и фильтр f): по ним же порядок — срочное сверху.
const GROUPS: [&str; 4] = ["ждут тебя", "работают", "готово", "свободны и спят"];
const GROUP_MARKS: [style::Mark; 4] = [style::WAITING, style::WORKING, style::DONE, style::SLEEP];

impl Row {
    /// Своя команда (без хуков): печатала в последние 5 с — «работает».
    fn busy(&self) -> bool {
        !self.kind.has_hooks() && self.session.as_ref().map(|s| crate::util::now().saturating_sub(s.activity) < 5).unwrap_or(false)
    }
    fn asleep(&self) -> bool {
        self.sleep.is_some() && self.agent.is_none() && self.note.is_none()
    }
    /// Значок, слово и цвет строки — из style (одни и те же во всех экранах nest).
    fn mark(&self) -> style::Mark {
        if let Some(x) = &self.remote { return x.mark(); }
        if self.note.is_some() { return style::MESSAGE; }
        if self.asleep() { return style::SLEEP; }
        if self.busy() { return style::WORKING; }
        if !self.kind.has_hooks() && self.agent.is_none() { return style::QUIET; }
        self.agent.as_ref().map(|a| style::of(a.state)).unwrap_or(style::SHELL)
    }
    /// 0 ждут тебя (и «Нужно тебе») · 1 работают · 2 готово · 3 свободны, спят, оболочка.
    fn group(&self) -> usize {
        if let Some(x) = &self.remote { return x.rank().min(3) as usize; }
        if self.note.is_some() { return 0; }
        if self.busy() { return 1; }
        match self.agent.as_ref().map(|a| a.state) {
            Some(St::Waiting) => 0,
            Some(St::Working) => 1,
            Some(St::Done) => 2,
            _ => 3,
        }
    }
    fn rank(&self) -> u8 {
        if let Some(x) = &self.remote { return x.rank() + 1; }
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
    for s in crate::pty::list() {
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
                       parent, depth: 0, last: false, kids: [0; 4], remote: None });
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
                           parent, depth: 0, last: false, kids: [0; 4], remote: None });
        }
    }
    for a in agents {
        let kind = crate::agents::Kind::parse(&a.kind);
        let (profile, account) = (a.profile(), a.account_name());
        out.push(Row { name: a.name(), dir: a.cwd.clone(), session: None, sleep: None, since: a.since, agent: Some(a), kind, title: String::new(), bot: false, note: None, profile, account,
                       parent: String::new(), depth: 0, last: false, kids: [0; 4], remote: None });
    }
    for x in crate::remote::items() {
        let at = |n: &str| if n.is_empty() { String::new() } else { format!("{n}@{}", x.host) };
        out.push(Row { name: at(&x.name), dir: x.dir.clone(), session: None, sleep: None, agent: None, since: x.since,
                       kind: crate::agents::Kind::parse(&x.agent), title: at(&x.title), bot: x.bot, note: None,
                       profile: x.profile.clone(), account: x.account.clone(), parent: at(&x.parent), depth: 0, last: false,
                       kids: [0; 4], remote: Some(x) });
    }
    for n in crate::inbox::all() {
        let w = reg::load(&n.bot);
        let w_bot = w.as_ref().map(|w| w.bot).unwrap_or(n.switch.is_none());
        let kind = w.as_ref().map(|w| crate::agents::Kind::parse(&w.agent)).unwrap_or(crate::agents::Kind::Claude);
        let profile = w.as_ref().map(|w| w.profile_name()).unwrap_or_else(|| crate::profile::DEFAULT.into());
        let account = w.map(|w| w.account_name()).unwrap_or_default();
        out.push(Row { name: n.bot.clone(), dir: String::new(), session: None, sleep: None, agent: None, since: n.ts,
                       kind, title: String::new(), bot: w_bot, note: Some(n), profile, account,
                       parent: String::new(), depth: 0, last: false, kids: [0; 4], remote: None });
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
            let g = mine[i].group();
            if g < 3 { r.kids[g] += 1; }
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
              depth: self.depth, last: self.last, kids: self.kids, remote: self.remote.clone() }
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
    // ask — у бота есть воркеры на другом аккаунте: «переключить и их? y/N» (после Enter на аккаунте)
    Switch { ws: String, accs: Vec<String>, sel: usize, ask: Vec<String> },
    // `m` в профилях — MCP профиля (mcp::report): аккаунты, боты, проекты; back — профиль для возврата
    Mcp { lines: Vec<String>, top: usize, back: usize },
    // Ctrl+Enter (или @) — где запустить: 0 — здесь, дальше машины remote::hosts; then — спящее или форма `n`
    Host { sel: usize, then: Then },
}

enum Then {
    Open(String),   // спящее пространство этой машины (там — то же имя из nest sync)
    New(Box<Mode>), // форма `n` как была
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
    let exe = crate::util::nest_bin();
    let script = "\"$0\" \"$@\"; echo; printf '  Enter — закрыть окно '; read _";
    let class = format!("{}-ws", crate::util::NAME);
    let mut a: Vec<String> = ["-f", "alacritty", "--class", &class, "--title", title, "-e", "sh", "-c", script, &exe]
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
    let custom = std::fs::read_to_string(crate::util::home().join(".config").join(crate::util::NAME).join("actions")).unwrap_or_default();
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
    stat: Option<usize>,  // f — только одна группа статуса (GROUPS); None — все
    nav: Nav,             // числа для левой панели
    keep: std::cell::Cell<usize>, // первая показанная строка среднего списка (прокрутка)
}

/// Левая панель главного экрана: сколько где (до фильтра статуса — чтобы видеть, что спрятано).
#[derive(Default)]
struct Nav {
    all: usize,
    profiles: Vec<usize>,     // по app.profiles
    groups: [usize; 4],       // в текущем виде, по GROUPS
    bots: Vec<(String, style::Mark, usize, u64)>, // имя, статус, сколько агентов, с какого времени
}

impl App {
    fn refresh(&mut self) {
        // сообщение бота и сам бот — с одним именем: помним и то, сообщение ли это
        let keep = self.rows.get(self.sel).map(|r| (r.name.clone(), r.note.is_some()));
        self.profiles = crate::profile::all();
        crate::remote::poll();
        self.rows = rows();
        let real = |r: &&Row| r.note.is_none();
        self.nav.all = self.rows.iter().filter(real).count();
        self.nav.profiles = self.profiles.iter().map(|p| self.rows.iter().filter(real).filter(|r| r.profile == p.name).count()).collect();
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
        self.nav.groups = [0; 4];
        for r in &self.rows { self.nav.groups[r.group()] += 1; }
        self.nav.bots = self.rows.iter().filter(|r| r.bot && r.note.is_none()).map(|r| (r.name.clone(), r.mark(), r.kids[3], r.since)).collect();
        if let Some(g) = self.stat {
            self.rows.retain(|r| r.group() == g);
        }
        // средний список — группами по статусу; внутри — порядок дерева (агенты бота — за ботом)
        self.rows.sort_by_key(|r| r.group());
        if let Some(k) = keep {
            if let Some(i) = self.rows.iter().position(|r| r.name == k.0 && r.note.is_some() == k.1) {
                self.sel = i;
            }
        }
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
        self.screen = match self.rows.get(self.sel) {
            Some(Row { session: Some(s), .. }) => crate::pty::screen(&s.name),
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
    // расписание без таймеров — служба nest serve должна работать (под systemd её держит юнит)
    if crate::sched::mode() == crate::sched::Mode::Nestd { crate::nestd::ensure(); }
    let mut app = App { rows: vec![], sel: 0, screen: String::new(), mode: Mode::List, status: String::new(), c: Colors::load(),
                        filter: String::new(), profiles: vec![], view: None, stat: None, nav: Nav::default(),
                        keep: std::cell::Cell::new(0) };
    app.refresh();
    let mut terminal = ratatui::init();
    // без этого терминал шлёт Ctrl+Enter как Enter; не умеет — останется @
    let _ = ratatui::crossterm::execute!(std::io::stdout(), PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES));
    let mut last = Instant::now();
    let result = loop {
        if let Err(e) = terminal.draw(|f| { draw(f, &app); crate::util::scrub(f.buffer_mut()) }) {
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
                let at = k.code == KeyCode::Char('@') && matches!(app.mode, Mode::List);
                if (ctrl && k.code == KeyCode::Enter && matches!(app.mode, Mode::List | Mode::New { .. })) || at {
                    if where_to(&mut app) { break Ok(()); }
                    app.refresh();
                    last = Instant::now();
                    continue;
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
    let _ = ratatui::crossterm::execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
    ratatui::restore();
    result
}

/// Ctrl+Enter: на спящем — где поднять, в форме `n` — где создать (по умолчанию — здесь). true — выйти.
fn where_to(app: &mut App) -> bool {
    if crate::remote::hosts().is_empty() {
        app.status = format!("других машин нет — {NAME} host add <имя> <имя в tailnet>");
        return false;
    }
    let then = match std::mem::replace(&mut app.mode, Mode::List) {
        f @ Mode::New { .. } => Then::New(Box::new(f)),
        _ => match app.current() {
            Some(r) if r.remote.is_some() => return key(app, KeyCode::Enter), // уже там — просто окно
            Some(r) if r.asleep() => Then::Open(r.name.clone()),
            Some(r) if r.note.is_none() && (r.session.is_some() || r.sleep.is_some()) => {
                app.status = format!("«{}» уже работает здесь — Ctrl+Enter: на спящем или в форме n", r.name);
                return false;
            }
            _ => { app.status = "Ctrl+Enter — на спящем пространстве или в форме нового (n)".into(); return false; }
        },
    };
    app.mode = Mode::Host { sel: 0, then };
    false
}

/// Выбрана машина в окне Ctrl+Enter. true — выйти.
fn host_go(app: &mut App, sel: usize, then: Then) -> bool {
    let host = if sel == 0 { None } else { crate::remote::hosts().get(sel - 1).map(|h| h.0.clone()) };
    match (then, host) {
        (Then::Open(name), None) => { ws::open(&name); true }
        (Then::New(form), None) => { app.mode = *form; key(app, KeyCode::Enter) }
        (Then::Open(name), Some(h)) => {
            // кэш свежий и там такого нет — не открываем окно с ошибкой
            let known = crate::remote::all().into_iter().find(|(x, _)| x == &h).and_then(|(_, r)| r.ok());
            if known.as_ref().is_some_and(|v| !v.iter().any(|x| x.name == name)) {
                app.status = format!("на «{h}» нет «{name}» — его разговор живёт здесь (бот появится там после {NAME} sync)");
                return false;
            }
            match crate::remote::open(&h, &name) { Ok(()) => true, Err(e) => { app.status = e; false } }
        }
        (Then::New(form), Some(h)) => {
            let Mode::New { name, profile, agent, account, dir, wt, prompt, .. } = *form else { return false };
            let pname = app.profiles.get(profile).map(|p| p.name.clone()).unwrap_or_else(|| crate::profile::DEFAULT.into());
            let kind = kind_at(agent, &prompt);
            let acc = acc_names(&pname, &kind).get(account).cloned().unwrap_or_default();
            // папка — этой машины; там своя: та же, если это папка проектов профиля, иначе как набрана
            let d = if app.profiles.get(profile).is_some_and(|p| p.projects == dir) { String::new() } else { dir.clone() };
            let first = if kind.has_hooks() { prompt.clone() } else { String::new() };
            let args = crate::new_args(name.trim(), &d, wt, &kind.key(), &pname, &acc, "", &first);
            let o = crate::remote::run(&h, &args.iter().map(String::as_str).collect::<Vec<_>>(), 90);
            if o.code == 0 {
                app.status = format!("«{}» создано на «{h}» — Enter на «{}@{h}», чтобы открыть", name.trim(), name.trim());
                app.mode = Mode::List;
            } else {
                app.status = o.err.replace('\n', " · ");
                app.mode = Mode::New { field: 0, name, profile, agent, account, dir, wt, prompt };
            }
            false
        }
    }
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
    let remote_row = app.current().is_some_and(|r| r.remote.is_some());
    match &mut app.mode {
        Mode::List if remote_row
            && matches!(code, KeyCode::Enter | KeyCode::Char('i' | 'r' | 'h' | 'p' | 'd' | 'c' | 'a' | 'y' | 'x')) => {
            // агент другой машины: окно (ssh туда) и сообщение; остальное — на той машине
            let x = app.current().unwrap().remote.clone().unwrap();
            match code {
                KeyCode::Enter => match crate::remote::open(&x.host, &x.name) {
                    Ok(()) => return true,
                    Err(e) => app.status = e,
                },
                KeyCode::Char('i') => app.mode = Mode::Send(String::new()),
                _ => app.status = format!("«{}» живёт на «{}»: Enter — окно там, i — написать; остальное — в {NAME} той машины", x.name, x.host),
            }
        }
        Mode::Host { sel, then } => match code {
            KeyCode::Esc | KeyCode::Char('q') => {
                app.mode = match std::mem::replace(then, Then::Open(String::new())) { Then::New(f) => *f, Then::Open(_) => Mode::List };
            }
            KeyCode::Down | KeyCode::Char('j') => *sel = (*sel + 1).min(crate::remote::hosts().len()),
            KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(1),
            KeyCode::Enter => {
                let (s, t) = (*sel, std::mem::replace(then, Then::Open(String::new())));
                app.mode = Mode::List;
                return host_go(app, s, t);
            }
            _ => {}
        },
        Mode::List => match code {
            KeyCode::Esc if !app.filter.is_empty() => { app.filter.clear(); app.status.clear(); }
            KeyCode::Esc if app.stat.is_some() => app.stat = None,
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
            KeyCode::Char('f') | KeyCode::Char('F') => {
                // фильтр статуса: все → ждут тебя → работают → готово → свободны и спят → все
                let i = app.stat.map(|g| g + 1).unwrap_or(0);
                let next = if code == KeyCode::Char('f') { (i + 1) % 5 } else { (i + 4) % 5 };
                app.stat = (next > 0).then(|| next - 1);
                app.status.clear();
            }
            KeyCode::Char('r') => match app.current() {
                Some(r) if r.session.is_some() || r.sleep.is_some() => {
                    let cur = if r.title.is_empty() { r.name.clone() } else { r.title.clone() };
                    app.mode = Mode::Rename(cur);
                }
                _ => app.status = format!("переименовать можно пространство {NAME} (не агента из обычного терминала)"),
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
            #[cfg(feature = "delyos")]
            KeyCode::Char('A') | KeyCode::Char('Ф') => {
                // карта настроек агентов — своё окно на весь экран; экран nest прячем (он плавает поверх)
                crate::atlas::open();
                return true;
            }
            KeyCode::Char('S') | KeyCode::Char('Ы') => {
                // синхронизировать профиль (вид, иначе deellay) — в окне терминала: сеть, вывод и конфликты видны
                let prof = app.view.clone().unwrap_or_else(|| crate::profile::DEFAULT.into());
                nest_window(&format!("{NAME} sync: {prof}"), &["sync", "--profile", &prof]);
                return true;
            }
            KeyCode::Char('W') | KeyCode::Char('Ц') => {
                // доски профиля (Excalidraw в окне Chrome): вид профиля, иначе профиль выбранной строки
                let prof = app.view.clone().or_else(|| app.current().map(|r| r.profile.clone()))
                    .unwrap_or_else(|| crate::profile::DEFAULT.into());
                crate::boards::open_bg(&prof, "");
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
                            app.mode = Mode::Switch { ws, accs, sel, ask: vec![] };
                        }
                    }
                    Some(_) => app.status = "у своей команды нет аккаунта".into(),
                    None => app.status = format!("c — сменить аккаунт пространства {NAME}"),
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
                Some(_) => app.status = format!("этот агент открыт в обычном терминале — {NAME} им не управляет"),
                None => {}
            },
            KeyCode::Char('a') | KeyCode::Char('ф') => {
                let target = match app.current() {
                    Some(Row { session: None, sleep: None, agent: Some(a), .. }) => Some(a.clone()),
                    _ => None,
                };
                match target {
                    Some(a) => match ws::adopt(&a) {
                        Ok(n) => app.status = format!("взят под {NAME} как «{n}»: после закрытия терминала или перезагрузки — Enter"),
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
                        crate::pty::send(&s.name.clone(), "");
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
                        crate::pty::send(&n, text);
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
                    } else if !crate::pty::alive(&rv.ws) {
                        app.status = format!("«{}» не запущено — подними его (Enter в списке), потом отправь", rv.ws);
                    } else {
                        let (ws, msg, k) = (rv.ws.clone(), rv.message(), rv.notes.len());
                        crate::pty::send(&ws, &msg);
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
        Mode::Switch { ws, accs, sel, ask } if !ask.is_empty() => {
            // y — бот и воркеры; n/Enter — только бот; Esc — ничего
            if code == KeyCode::Esc { app.mode = Mode::List; return false; }
            let (w, a) = (ws.clone(), accs.get(*sel).cloned().unwrap_or_default());
            let r = match code {
                KeyCode::Char('y') => ws::switch_with_workers(&w, &a),
                KeyCode::Char('n') | KeyCode::Enter => ws::switch_account(&w, &a),
                _ => return false,
            };
            app.status = r.unwrap_or_else(|e| e);
            crate::hook::bar_refresh();
            app.mode = Mode::List;
        }
        Mode::Switch { ws, accs, sel, ask } => match code {
            KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::List,
            KeyCode::Down | KeyCode::Char('j') => *sel = (*sel + 1).min(accs.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(1),
            KeyCode::Enter => {
                let (w, a) = (ws.clone(), accs.get(*sel).cloned().unwrap_or_default());
                let workers = ws::workers_off(&w, &a);
                if !workers.is_empty() {
                    *ask = workers;
                    return false;
                }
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
                KeyCode::Char('S') | KeyCode::Char('Ы') => {
                    nest_window(&format!("{NAME} sync: {}", p.name), &["sync", "--profile", &p.name]);
                    return true;
                }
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
                        nest_window(&format!("{NAME}: вход {}", a.name), &args);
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
                    let (title, args) = if code == KeyCode::Char('g') { (format!("{NAME}: общие правила"), vec!["rules"]) }
                                        else { (format!("{NAME}: правила {}", p.name), vec!["rules", "--profile", p.name.as_str()]) };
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
                            let done = if !pf.create { format!("профиль «{}» сохранён", p.name) }
                                       // пароля sudo в TUI не спросить — подсказка с командой
                                       else if !crate::profile::agent_user_exists(&p.name) {
                                           format!("профиль «{}» создан — пользователь агентов: {} · a: добавить аккаунт", p.name, crate::profile::agent_user_cmd(&p.name))
                                       } else { format!("профиль «{}» создан — a: добавить аккаунт", p.name) };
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
                        nest_window(&format!("{NAME}: вход {n}"), &args);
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
                if let Some(x) = app.current().and_then(|r| r.remote.clone()).filter(|_| !t.trim().is_empty()) {
                    let o = crate::remote::run(&x.host, &["send", &x.name, &t], 15);
                    app.status = if o.code == 0 { format!("отправлено в «{}@{}»", x.name, x.host) } else { o.err.replace('\n', " · ") };
                } else if let Some(Row { session: Some(s), .. }) = app.current() {
                    if !t.trim().is_empty() {
                        crate::pty::send(&s.name.clone(), &t);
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
                    match ws::create(name.trim(), dir, *wt, first, &kind, &pname, &acc, "", "") {
                        Ok((path, inc)) => {
                            let inc = if inc.is_empty() { inc } else { format!(" ({inc})") };
                            app.status = format!("«{}» создано в {path}{inc} — Enter, чтобы открыть", name.trim());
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

/// Что показать второй строкой / в раскрытой: сообщение бота, вопрос или ответ агента, задача.
fn row_text(r: &Row) -> (String, String) {
    if let Some(n) = &r.note {
        return (n.text.trim().to_string(), n.task.trim().to_string());
    }
    if let Some(x) = &r.remote {
        let msg = if matches!(x.st.as_str(), "waiting" | "done") { x.msg.trim() } else { "" };
        return (msg.to_string(), x.task.trim().to_string());
    }
    let task = r.agent.as_ref().map(|a| a.task.as_str()).filter(|t| !t.is_empty())
        .or(r.sleep.as_ref().map(|w| w.task.as_str())).unwrap_or("").trim().to_string();
    let msg = r.agent.as_ref().filter(|a| matches!(a.state, St::Waiting | St::Done)).map(|a| a.msg.trim().to_string()).unwrap_or_default();
    (msg, task)
}

/// Метка агента справа: «бот» (пурпурная) или Claude / Codex / команда — цветом агента.
fn kind_tag(app: &App, r: &Row, bg: Style) -> Span<'static> {
    if r.bot { Span::styled(format!("{:<7}", "бот"), bg.patch(style::fg(&app.c, "magenta"))) }
    else { Span::styled(format!("{:<7}", style::cut(r.kind.title(), 7)), bg.patch(style::fg(&app.c, r.kind.color_key()))) }
}

/// Левая панель: профили (Tab), статус (f), боты.
fn draw_nav(f: &mut Frame, app: &App, area: Rect) {
    let c = &app.c;
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(style::border(c)).title(Span::styled(format!(" {NAME} "), style::head(c)));
    let inner = b.inner(area);
    f.render_widget(b, area);
    let w = inner.width as usize;
    let muted = style::muted(c);
    let row = |on: bool, left: Vec<Span<'static>>, n: String| -> Line<'static> {
        let bg = style::sel(c, on);
        let mut l = vec![style::bar(c, on), Span::styled(" ", bg)];
        l.extend(left.into_iter().map(|s| { let st = bg.patch(s.style); s.style(st) }));
        style::spread(l, vec![Span::styled(format!("{n} "), bg.patch(muted))], w, bg)
    };
    let mut l: Vec<Line> = vec![Line::raw(""), style::section(c, "профили", vec![Span::styled("Tab", muted)], w), Line::raw("")];
    l.push(row(app.view.is_none(), vec![Span::raw("все")], app.nav.all.to_string()));
    for (i, p) in app.profiles.iter().enumerate() {
        let on = app.view.as_deref() == Some(p.name.as_str());
        l.push(row(on, vec![Span::styled("◆ ", style::fg(c, &p.color)), Span::raw(p.name.clone())],
                   app.nav.profiles.get(i).copied().unwrap_or(0).to_string()));
    }
    l.push(Line::raw(""));
    l.push(style::section(c, "статус", vec![Span::styled("f", muted)], w));
    l.push(Line::raw(""));
    for (g, name) in GROUPS.iter().enumerate() {
        let mk = GROUP_MARKS[g];
        let n = app.nav.groups[g];
        let st = if n == 0 { muted } else { Style::new() };
        l.push(row(app.stat == Some(g), vec![Span::styled(format!("{} ", mk.icon), style::fg(c, mk.color)), Span::styled(name.to_string(), st)], n.to_string()));
    }
    if !app.nav.bots.is_empty() {
        l.push(Line::raw(""));
        l.push(style::section(c, "боты", vec![], w));
        l.push(Line::raw(""));
        for (name, mk, kids, since) in &app.nav.bots {
            let kid = if *kids > 0 { format!("⑂{kids} ") } else { String::new() };
            l.push(row(false, vec![Span::styled(format!("{} ", mk.icon), style::fg(c, mk.color)), Span::raw(name.clone())],
                       format!("{kid}{:>3}", age(*since))));
        }
    }
    let hosts = crate::remote::all();
    if !hosts.is_empty() {
        l.push(Line::raw(""));
        l.push(style::section(c, "машины", vec![], w));
        l.push(Line::raw(""));
        for (h, r) in hosts {
            let (mk, n) = match r { Ok(v) => ("●", v.len().to_string()), Err(_) => ("○", "недоступна".into()) };
            l.push(row(false, vec![Span::styled(format!("{mk} "), style::fg(c, if mk == "●" { "green" } else { "muted" })), Span::raw(h)], n));
        }
    }
    f.render_widget(Paragraph::new(l), inner);
}

/// Средний список: группы по статусу; у каждого (и у выбранного) одна строка — значок, имя, агент,
/// время; агенты бота — веткой под ним. Подробности — только в правой карточке.
fn draw_list(f: &mut Frame, app: &App, area: Rect) {
    let c = &app.c;
    let muted = style::muted(c);
    let many = app.profiles.len() > 1;
    let mut title = vec![Span::styled(" ", style::head(c))];
    match &app.view {
        Some(v) => title.push(Span::styled(v.clone(), style::head(c).fg(app.profile_color(v)))),
        None => title.push(Span::styled(if many { "все профили" } else { "агенты" }, style::head(c))),
    }
    if let Some(g) = app.stat { title.push(Span::styled(format!(" · {}", GROUPS[g]), style::head(c))); }
    title.push(Span::styled(format!(" · {} ", app.rows.iter().filter(|r| r.note.is_none()).count()), muted));
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(style::border(c)).title(Line::from(title));
    let inner = b.inner(area);
    f.render_widget(b, area);
    let w = inner.width as usize;
    if app.rows.is_empty() {
        let mut l = vec![Line::raw(""), Line::styled("  пока пусто", muted)];
        if app.stat.is_some() || !app.filter.is_empty() { l.push(Line::styled("  f — все статусы · Esc — сбросить поиск", muted)); }
        else { l.push(Line::styled("  n — новое пространство · b — новый бот", muted)); }
        f.render_widget(Paragraph::new(l), inner);
        return;
    }
    let mut body: Vec<(Line, Option<usize>)> = vec![(Line::raw(""), None)];
    let mut last_group = usize::MAX;
    for (i, r) in app.rows.iter().enumerate() {
        let g = r.group();
        if g != last_group {
            if last_group != usize::MAX { body.push((Line::raw(""), None)); }
            let n = app.rows.iter().filter(|x| x.group() == g).count();
            body.push((style::section(c, GROUPS[g], vec![Span::styled(n.to_string(), muted)], w), None));
            body.push((Line::raw(""), None));
            last_group = g;
        }
        let on = i == app.sel;
        let bg = style::sel(c, on);
        let mk = r.mark();
        // агент бота сразу за своим ботом (в той же группе) — веткой; иначе имя бота во второй строке
        let under = r.depth > 0 && app.rows[..i].iter().rev().take_while(|x| x.group() == g)
            .take_while(|x| x.parent == r.parent || x.name == r.parent).any(|x| x.name == r.parent && x.note.is_none());
        let last = under && app.rows.get(i + 1).map(|x| x.group() != g || x.parent != r.parent).unwrap_or(true);
        let glyph = if under { if last { "└ " } else { "├ " } } else { "" };
        let ext = if r.session.is_none() && (r.sleep.is_none() || r.agent.is_some()) && r.note.is_none() && r.remote.is_none() { " ↗" } else { "" };
        let shown = match &r.note {
            Some(_) => format!("{} · сообщение", r.name),
            None if r.title.is_empty() => r.name.clone(),
            None => r.title.clone(),
        };
        let left = vec![
            style::bar(c, on),
            Span::styled(format!("{}  ", mk.icon), bg.fg(style::col(c, mk.color))),
            Span::styled(glyph, bg.patch(muted)),
            Span::styled(format!("{shown}{ext}"), bg.add_modifier(Modifier::BOLD)),
        ];
        let right = vec![kind_tag(app, r, bg), Span::styled(format!("{:>4} ", age(r.since)), bg.patch(muted))];
        body.push((style::spread(left, right, w, bg), Some(i)));
    }
    let h = inner.height as usize;
    let from = body.iter().position(|(_, x)| *x == Some(app.sel)).unwrap_or(0);
    let to = body.iter().rposition(|(_, x)| *x == Some(app.sel)).map(|x| x + 1).unwrap_or(0);
    // заголовок группы над выбранным — тоже на экране
    let from = from.saturating_sub(2);
    let keep = crate::side::scroll(if from <= 2 { 0 } else { from }, to, h, app.keep.get()).min(body.len().saturating_sub(h.min(body.len())));
    app.keep.set(keep);
    let shown: Vec<Line> = body.into_iter().skip(keep).take(h).map(|x| x.0).collect();
    f.render_widget(Paragraph::new(shown), inner);
}

/// Справа: карточка выбранного (поле — значение) и экран агента под ней.
fn draw_detail(f: &mut Frame, app: &App, right: Rect) {
    let c = &app.c;
    let muted = style::muted(c);
    let lw = 8;
    let kv = |k: &str, v: Vec<Span<'static>>| -> Line<'static> {
        let mut l = vec![Span::styled(format!(" {k:<lw$} "), muted)];
        l.extend(v);
        Line::from(l)
    };
    let mut lines: Vec<Line> = Vec::new();
    let mut head = format!(" {NAME} ");
    let mut full = false; // сообщение бота — на всю панель (экрана агента под ним нет)
    let tw = right.width.saturating_sub(lw as u16 + 5) as usize;
    let wrapped = |k: &str, text: &str, st: Style, max: usize, lines: &mut Vec<Line<'static>>| {
        for (j, t) in style::wrap(text, tw).into_iter().take(max).enumerate() {
            lines.push(kv(if j == 0 { k } else { "" }, vec![Span::styled(t, st)]));
        }
    };
    if let Some(n) = app.current().and_then(|r| r.note.as_ref()) {
        full = true;
        head = format!(" сообщение · {} ", n.bot);
        lines.push(Line::raw(""));
        lines.push(kv("от", vec![Span::styled(n.bot.clone(), style::fg(c, "magenta").add_modifier(Modifier::BOLD)),
                                 Span::styled(format!("   {} назад", age(n.ts)), muted)]));
        wrapped("задача", &n.task, Style::new(), 6, &mut lines);
        lines.push(Line::raw(""));
        for l in style::wrap(&n.text, right.width.saturating_sub(5) as usize) {
            lines.push(Line::raw(format!(" {l}")));
        }
    } else if let Some(r) = app.current() {
        head = format!(" {} ", if r.title.is_empty() { &r.name } else { &r.title });
        let mk = r.mark();
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![Span::styled(format!(" {} {}", mk.icon, mk.label), style::fg(c, mk.color).add_modifier(Modifier::BOLD)),
                                   Span::styled(format!("   {}", age(r.since)), muted)]));
        lines.push(Line::raw(""));
        let who = if r.account.is_empty() { r.profile.clone() } else { format!("{} / {}", r.profile, r.account) };
        lines.push(kv("агент", vec![Span::styled(r.kind.title().to_string(), style::fg(c, r.kind.color_key())),
                                    Span::styled(format!("   {who}"), muted)]));
        if !r.dir.is_empty() {
            lines.push(kv("папка", vec![Span::raw(r.dir.replace(&crate::util::home().to_string_lossy().to_string(), "~"))]));
        }
        if let Some(x) = &r.remote {
            lines.push(kv("машина", vec![Span::styled(x.host.clone(), style::fg(c, "cyan")), Span::styled("   живёт и тратит ресурсы там", muted)]));
        } else if let Some(br) = crate::gitinfo::branch(&r.dir) {
            lines.push(kv("ветка", vec![Span::styled(br, style::fg(c, "cyan"))]));
        }
        if let Some(m) = crate::gc::mark(&r.name) {
            lines.push(kv("worktree", vec![Span::styled(m, style::fg(c, "green")), Span::styled(format!("   ветка влита · {NAME} gc"), muted)]));
        }
        if !r.parent.is_empty() {
            lines.push(kv("бот", vec![Span::styled(r.parent.clone(), style::fg(c, "magenta"))]));
        }
        let (msg, task) = row_text(r);
        if !task.is_empty() {
            wrapped(if r.asleep() { "прошлая" } else { "задача" }, &task, Style::new(), 4, &mut lines);
        }
        if !msg.is_empty() {
            let (k, st) = if mk == style::WAITING { ("вопрос", style::fg(c, "red")) } else { ("ответ", Style::new()) };
            wrapped(k, &msg, st, 8, &mut lines);
        }
        // что можно сделать прямо сейчас
        let act = if let Some(x) = &r.remote {
            Some((format!("Enter — окно (ssh {} → tmux там{}) · i — написать", x.host, if x.st == "sleep" { ", спящее поднимется" } else { "" }), style::fg(c, "accent")))
        } else if let (Some(_), Some(_)) = (&r.sleep, &r.agent) {
            Some((format!("взят под {NAME}; открыт в обычном терминале — после его закрытия Enter продолжит разговор здесь"), muted))
        } else if let Some(w) = &r.sleep {
            let there = if crate::remote::hosts().is_empty() { "" } else { " · Ctrl+Enter — где поднять" };
            Some((format!("{}{there}", if w.session.is_empty() { "Enter — поднять (новый разговор)" } else { "Enter — поднять и продолжить тот же разговор" }), style::fg(c, "accent")))
        } else if r.session.is_none() {
            Some((format!("открыт в обычном терминале — здесь только статус · a — взять под {NAME}"), muted))
        } else if r.agent.is_none() && r.kind.has_hooks() {
            Some(("агент не запущен (в окне обычный bash)".to_string(), muted))
        } else if mk == style::WAITING {
            Some(("y — разрешить · Enter — открыть окно · i — написать".to_string(), style::fg(c, "red")))
        } else { None };
        if let Some((t, st)) = act {
            lines.push(Line::raw(""));
            for x in style::wrap(&t, right.width.saturating_sub(5) as usize) { lines.push(Line::styled(format!(" {x}"), st)); }
        }
    }
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(style::border(c)).title(Span::styled(head, style::head(c)));
    let inner = block.inner(right);
    f.render_widget(block, right);
    let info_h = if full { inner.height } else if lines.is_empty() { 0 } else { (lines.len() as u16 + 1).min(inner.height / 2) };
    let [info, screen] = Layout::vertical([Constraint::Length(info_h), Constraint::Min(0)]).areas(inner);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), info);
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
        let mut sl = vec![style::section(c, "экран агента", vec![], screen.width as usize)];
        sl.extend(all[from..].iter().map(|l| Line::raw(l.clone())));
        f.render_widget(Paragraph::new(sl).wrap(Wrap { trim: false }), screen);
    }
}

fn draw(f: &mut Frame, app: &App) {
    let [main, help] = Layout::vertical([Constraint::Min(5), Constraint::Length(1)]).areas(f.area());
    let title = style::head(&app.c);
    // три панели, как окно бота: навигация (уходит первой в узком окне), список, экран выбранного
    let nav_w = if main.width >= 140 { 30 } else { 0 };
    let rest = main.width - nav_w;
    let list_w = (rest * 2 / 5).clamp(40.min(rest), 72);
    let [nav, list, right] = Layout::horizontal([Constraint::Length(nav_w), Constraint::Length(list_w), Constraint::Min(0)]).areas(main);
    if nav_w > 0 { draw_nav(f, app, nav); }
    draw_list(f, app, list);
    draw_detail(f, app, right);

    // --- подсказка / статус ---
    let hint = match app.mode {
        Mode::List if app.current().and_then(|r| r.note.as_ref()).map(|n| n.switch.is_some()).unwrap_or(false) =>
            "y — продолжить на другом аккаунте · Enter — открыть пространство · x — убрать · q спрятать",
        Mode::List if app.current().map(|r| r.note.is_some()).unwrap_or(false) =>
            "Enter — открыть разговор с ботом · x — убрать сообщение · b новый бот · q спрятать",
        Mode::List => "Enter открыть · n новое · b бот · i написать · y разрешить · x усыпить · / поиск · Tab профиль · f статус · u профили · d ревью · h история · p поручения · r имя · c аккаунт · q спрятать · ? все клавиши",
        Mode::Help => "любая клавиша — назад",
        Mode::Host { .. } => "↑↓ — машина · Enter — запустить там (живёт и тратит ресурсы там) · Esc — отмена",
        Mode::Mcp { .. } => "↑↓/Пробел — прокрутка · Esc — назад · подключают агенты: claude mcp add -s project (бот/проект) или -s user (профиль)",
        Mode::Switch { ref ask, .. } if !ask.is_empty() => "y — бот и воркеры · n / Enter — только бот · Esc — отмена",
        Mode::Switch { .. } => "↑↓ — аккаунт · Enter — перейти (агент поднимется с тем же разговором) · Esc — отмена",
        Mode::Profiles { confirm: true, .. } => "y / Enter — удалить профиль · другая — отмена",
        Mode::Profiles { .. } => "↑↓ профиль · ←→/Tab аккаунт · l войти заново (Codex: L — кодом) · m MCP · S синхр. · n новый · Enter/e изменить · r правила профиля · g общие правила · a добавить аккаунт · x удалить (пустой) · Esc назад",
        Mode::ProfileForm(_) => "Tab — поле · Пробел/←→ — цвет · пустые папки = ~/profiles/<имя>/… · Enter — сохранить · Esc — отмена",
        Mode::AddAccount { .. } => "Tab — поле · Пробел/←→ — Claude/Codex, вход: браузер/код · Enter — создать и открыть окно входа · Esc — отмена",
        Mode::NewBot { .. } => "Tab — поле · Пробел/←→ — профиль, агент, аккаунт · Enter — создать · Esc — отмена",
        Mode::Search(_) => "печатай — список сужается · Enter — оставить фильтр · Esc — сбросить",
        Mode::Rename(_) => "Enter — сохранить название (пусто — вернуть имя) · Esc — отмена",
        Mode::History { .. } => "↑↓ — выбрать · Enter — открыть этот разговор в отдельном пространстве · Esc — назад",
        Mode::Actions(_) => "↑↓ или цифра — выбрать · Enter — поручить агенту · Esc — отмена · свои: ~/.config/nest/actions",
        Mode::Review(ref rv) if rv.input.is_some() => "пиши замечание · Enter — сохранить · Esc — отмена",
        Mode::Review(_) => "↑↓ строка · Пробел/b страница · ]/[ файл · c замечание · x убрать · s отправить агенту · Esc закрыть",
        Mode::New { .. } => "Tab — поле · Пробел/←→ — профиль, агент, аккаунт, worktree · Enter — создать · Ctrl+Enter — на другой машине · Esc — отмена",
        Mode::Send(_) => "Enter — отправить агенту · Esc — отмена",
        Mode::Kill if app.current().map(|r| r.sleep.is_some()).unwrap_or(false) =>
            "d — удалить из списка (папка останется) · другая — отмена",
        Mode::Kill => "s — усыпить (память свободна, разговор сохранится) · d — удалить из списка · другая — отмена",
    };
    let mut status = app.status.clone();
    if !app.filter.is_empty() && matches!(app.mode, Mode::List) {
        status = if status.is_empty() { format!("поиск «{}»", app.filter) } else { format!("поиск «{}» · {status}", app.filter) };
    }
    f.render_widget(Paragraph::new(style::hints(&app.c, &status, hint, help.width as usize)), help);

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
            let acc_text = if own { "— (своя команда)".to_string() } else { pick_text(&accs, *account, &format!("нет — {NAME} account add")) };
            let fields = [
                ("имя", name.clone(), Style::new()),
                ("профиль", pick_text(&app.profiles.iter().map(|p| p.name.clone()).collect::<Vec<_>>(), *profile, ""), Style::new().fg(app.col(&pr.color))),
                ("агент", choice, Style::new().fg(agent_color)),
                ("аккаунт", acc_text, Style::new()),
                ("папка", dir.clone(), Style::new()),
                ("worktree", if *wt { format!("да — отдельная копия репо и ветка {NAME}/<имя>") } else { "нет — прямо в папке".into() }, Style::new()),
                (if own { "команда" } else { "задача" }, prompt.clone(), Style::new()),
            ];
            let mut l = vec![Line::raw("")];
            for (i, (k, v, st)) in fields.iter().enumerate() {
                let on = i == *field;
                let cursor = if on && matches!(i, 0 | 4 | 6) { "▏" } else { "" };
                l.push(Line::from(vec![
                    style::label(&app.c, k, 9, on),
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
            let label = |i: usize, k: &str| style::label(&app.c, k, 8, i == *field);
            let bold = |i: usize| if i == *field { Modifier::BOLD } else { Modifier::empty() };
            let l = vec![
                Line::raw(""),
                Line::from(vec![label(0, "имя"), Span::styled(format!("{name}{}", if *field == 0 { "▏" } else { "" }), Style::new().add_modifier(bold(0)))]),
                Line::from(vec![label(1, "профиль"), Span::styled(pick_text(&names, *profile, ""), Style::new().fg(app.col(&pr.color)).add_modifier(bold(1)))]),
                Line::from(vec![label(2, "агент"), Span::styled(format!(" {agent} "), Style::new().fg(app.col("bg")).bg(app.col(ac)).add_modifier(bold(2)))]),
                Line::from(vec![label(3, "аккаунт"), Span::styled(pick_text(&accs, *account, &format!("нет — {NAME} account add")), Style::new().add_modifier(bold(3)))]),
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
            let label = |i: usize, k: &str| style::label(&app.c, k, 8, i == *field);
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
                Line::styled(format!(" Папка ~/.local/share/{NAME}/accounts/<имя> (700), хуки {NAME} в ней."), Style::new().fg(app.col("muted"))),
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
        Mode::Switch { ws, accs, sel, ask } => {
            let cur = reg::load(ws).map(|w| w.account_name()).unwrap_or_default();
            let extra = if ask.is_empty() { 0 } else { 3 };
            let area = centered(f.area(), 100, accs.len() as u16 * 3 + 5 + extra);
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
            if !ask.is_empty() {
                l.push(Line::raw(""));
                l.push(Line::styled(format!(" Переключить и его воркеров ({} шт.: {})? y/N", ask.len(), ask.join(", ")),
                    Style::new().fg(app.col("yellow")).add_modifier(Modifier::BOLD)));
                l.push(Line::styled(" работающий — после своего хода, ждущий тебя — не трогаем", Style::new().fg(app.col("muted"))));
            }
            f.render_widget(Paragraph::new(l).block(b), area);
        }
        Mode::Host { sel, then } => {
            let what = match then { Then::Open(n) => format!(" где поднять «{n}» "), Then::New(_) => " где создать ".to_string() };
            let st = crate::remote::all();
            let mut opts = vec![("здесь".to_string(), "эта машина".to_string(), true)];
            for (h, a) in crate::remote::hosts() {
                let note = match st.iter().find(|(x, _)| x == &h).map(|(_, r)| r) {
                    Some(Ok(v)) => format!("{a} · пространств: {}", v.len()),
                    Some(Err(e)) => e.clone(),
                    None => a,
                };
                let ok = st.iter().any(|(x, r)| x == &h && r.is_ok());
                opts.push((h, note, ok));
            }
            let area = centered(f.area(), 80, opts.len() as u16 + 4);
            f.render_widget(Clear, area);
            let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent"))).title(Span::styled(what, title));
            let iw = area.width.saturating_sub(20) as usize;
            let mut l = vec![Line::raw("")];
            for (i, (h, note, ok)) in opts.into_iter().enumerate() {
                let s = if i == *sel { Style::new().bg(app.col("surface")).add_modifier(Modifier::BOLD) } else { Style::new() };
                l.push(Line::from(vec![Span::styled(format!(" {} {h:<12} ", if i == *sel { "▸" } else { " " }), s),
                    Span::styled(clip(&note, iw), s.fg(app.col(if ok { "muted" } else { "yellow" })))]));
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
    let c = &app.c;
    let full = f.area();
    let area = Rect { x: full.x + 2, y: full.y + 1, width: full.width.saturating_sub(4), height: full.height.saturating_sub(3) };
    f.render_widget(Clear, area);
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(style::fg(c, "accent"))
        .title(Span::styled(format!(" профили · {} ", app.profiles.len()), title));
    let inner = b.inner(area);
    f.render_widget(b, area);
    let w = inner.width as usize;
    let muted = style::muted(c);
    let warn = style::fg(c, "yellow");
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
    const LW: usize = 9;
    let vw = w.saturating_sub(LW + 8);
    // строка «поле  значение» выбранного профиля (под чертой выделения)
    let field = |k: &str, v: Vec<Span<'static>>| -> Line<'static> {
        let mut l = vec![style::bar(c, true), Span::styled(format!("     {k:<LW$}  "), muted)];
        l.extend(v);
        Line::from(l)
    };
    // (номер профиля, строка) — чтобы прокрутить к выбранному
    let mut rows: Vec<(usize, Line)> = Vec::new();
    for (i, p) in app.profiles.iter().enumerate() {
        let on = i == sel;
        let bg = style::sel(c, on);
        let (ws, bots) = count(&|w: &Ws| w.profile_name() == p.name);
        let mine: Vec<&crate::profile::Account> = accs.iter().filter(|a| a.profile == p.name).collect();
        let mut head = vec![
            style::bar(c, on), Span::styled(" ", bg),
            Span::styled(format!(" {} ", p.name), Style::new().fg(style::col(c, "bg")).bg(style::col(c, &p.color)).add_modifier(Modifier::BOLD)),
        ];
        if p.name == crate::profile::DEFAULT { head.push(Span::styled("  основной", bg.patch(muted))); }
        let nums = format!("пространств {ws:>2}   ботов {bots:>2}   аккаунтов {:>2} ", mine.len());
        rows.push((i, style::spread(head, vec![Span::styled(nums, bg.patch(muted))], w, bg)));
        if !on {
            rows.push((i, Line::raw("")));
            continue;
        }
        rows.push((i, Line::from(style::bar(c, true))));
        rows.push((i, field("папки", vec![Span::raw(style::cut(&format!("{}   {}", short(&p.projects), short(&p.bots)), vw))])));
        let mut gl = if p.git_name.is_empty() && p.git_email.is_empty() && p.ssh_key.is_empty() {
            vec![Span::styled("общий (~/.gitconfig)", muted)]
        } else {
            let mut g = format!("{} <{}>", if p.git_name.is_empty() { "—" } else { &p.git_name }, if p.git_email.is_empty() { "—" } else { &p.git_email });
            if !p.ssh_key.is_empty() { g.push_str(&format!("   ключ {}", p.ssh_key)); }
            vec![Span::raw(style::cut(&g, vw))]
        };
        if !p.ssh_key.is_empty() && !crate::util::expand(&p.ssh_key).is_file() {
            gl.push(Span::styled("   нет файла ключа", warn));
        }
        rows.push((i, field("git", gl)));
        if !p.remotes.is_empty() {
            rows.push((i, field("пуш", vec![Span::styled(style::cut(&format!("только в {}", p.remotes.join(", ")), vw), style::fg(c, "green"))])));
        }
        let ssh = match crate::profile::ssh_config(p) {
            Some(x) => vec![Span::raw(style::cut(&crate::util::tilde(&x), vw)), Span::styled(if p.ssh_config.is_empty() { "   найден сам" } else { "" }, muted)],
            None if !p.ssh_config.is_empty() => vec![Span::raw(style::cut(&p.ssh_config, vw)), Span::styled("   нет файла", warn)],
            None => vec![Span::styled("общий (~/.ssh)", muted)],
        };
        rows.push((i, field("ssh", ssh)));
        let (rf, rn) = crate::rules::summary(&p.name);
        rows.push((i, field("правила", if rn == 0 { vec![Span::styled("только общие", muted), Span::styled("   r — свои", muted)] }
            else { vec![Span::raw(style::cut(&format!("{rn} строк · {rf}"), vw)), Span::styled("   r — править", muted)] })));
        rows.push((i, field("скиллы", vec![Span::raw(style::cut(&crate::skills::summary(&p.name), vw))])));
        rows.push((i, field("MCP", vec![Span::raw(style::cut(&crate::mcpsync::summary(&p.name).trim_start_matches("MCP: "), vw)), Span::styled("   m — подробно", muted)])));
        #[cfg(feature = "delyos")]
        rows.push((i, field("синхр.", vec![Span::raw(style::cut(&crate::sync::summary_cached(&p.name), vw)), Span::styled("   S — синхронизировать", muted)])));
        rows.push((i, Line::from(style::bar(c, true))));
        if mine.is_empty() {
            rows.push((i, field("аккаунты", vec![Span::styled("нет — a: добавить", warn)])));
        } else {
            rows.push((i, Line::from(vec![style::bar(c, true), Span::styled("     АККАУНТЫ", muted), Span::styled("   ←→ выбрать", muted)])));
        }
        for (j, a) in mine.iter().enumerate() {
            let kind = crate::agents::Kind::parse(&a.agent);
            let (aws, abots) = count(&|w: &Ws| w.account_name() == a.name);
            let picked = j == acc;
            let pb = style::sel(c, false);
            // почта, тариф, вход, лимиты — из файлов аккаунта (токены не показываются)
            let info = infos.iter().find(|(n, _)| n == &a.name).map(|(_, i)| i.clone()).unwrap_or_default();
            let (_, lk) = info.login_short();
            let (li, lc) = match lk { "ok" => ("✓", "green"), "warn" => ("!", "yellow"), _ => ("✗", "red") };
            let mut right: Vec<Span<'static>> = vec![Span::styled(format!("{li} вход"), style::fg(c, lc))];
            for l in &info.limits {
                let reset = l.resets != 0 && l.resets <= crate::util::now();
                let used = if reset { 0.0 } else { l.used };
                let k = if used >= 100.0 { "red" } else if used >= 85.0 { "yellow" } else { "muted" };
                let n = if l.name.starts_with('5') { "5ч" } else if l.name.starts_with("нед") { "неделя" } else { &l.name };
                right.push(Span::styled(format!("   {n} {used:>3.0}%"), style::fg(c, k)));
            }
            right.push(Span::raw(" "));
            rows.push((i, style::spread(vec![
                style::bar(c, true),
                Span::styled(if picked { "   ▸ " } else { "     " }, style::fg(c, "accent")),
                Span::styled(format!("{:<8}", kind.title()), style::fg(c, kind.color_key())),
                Span::styled(format!("{:<14}", a.name), if picked { Style::new().add_modifier(Modifier::BOLD) } else { Style::new() }),
                Span::styled(info.who(), pb.patch(muted)),
            ], right, w, pb)));
            if picked {
                // выбранный аккаунт — подробно: папка, вход, лимиты со сбросом
                let pad = |t: String, st: Style| Line::from(vec![style::bar(c, true), Span::styled(format!("{:26}{t}", ""), st)]);
                rows.push((i, pad(style::cut(&format!("{}   пространств {aws}   ботов {abots}", short(&a.config_dir().to_string_lossy())), w.saturating_sub(28)), muted)));
                let (lt, ok) = info.login_text();
                rows.push((i, pad(style::cut(&lt, w.saturating_sub(28)), if ok { muted } else { warn })));
                if let Some(t) = info.limits_text() { rows.push((i, pad(style::cut(&t, w.saturating_sub(28)), muted))); }
            }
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
    let view: Vec<Line> = std::iter::once(Line::raw("")).chain(rows.into_iter().skip(from).map(|(_, l)| l)).take(h).collect();
    f.render_widget(Paragraph::new(view), Rect { height: h as u16, ..inner });
    if confirm {
        let p = app.profile_at(sel);
        let accs: Vec<String> = accs.iter().filter(|a| a.profile == p.name && a.dir.is_some()).map(|a| a.name.clone()).collect();
        let tail = if accs.is_empty() { String::new() } else { format!("; аккаунты {} отвяжутся (папки с входом останутся)", accs.join(", ")) };
        let q = Paragraph::new(vec![
            Line::styled(format!(" удалить профиль «{}»? Папки проектов и ботов на диске останутся{tail}.", p.name), warn.add_modifier(Modifier::BOLD)),
            Line::styled(" y / Enter — удалить · другая клавиша — отмена", muted),
        ]).wrap(Wrap { trim: false });
        f.render_widget(q, Rect { y: inner.y + h as u16, height: 2, ..inner });
    }
}

fn draw_pform(f: &mut Frame, app: &App, pf: &PForm, title: Style) {
    let area = centered(f.area(), 92, 24);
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
        let lab = style::label(&app.c, k, 12, on);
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
            8 => spans.extend(val(&pf.remotes, if cfg!(feature = "delyos") { "gitlab.com:deellaydev/*, … — пусто: куда угодно" } else { "gitlab.com:me/*, … — пусто: куда угодно" }.into())),
            _ => {
                spans.extend(val(&pf.ssh_key, "~/.ssh/<ключ> — только путь".into()));
                if !pf.ssh_key.trim().is_empty() && !crate::util::expand(pf.ssh_key.trim()).is_file() {
                    spans.push(Span::styled("  нет файла — создашь сам", Style::new().fg(app.col("yellow"))));
                }
            }
        }
        l.push(Line::from(spans));
        // подсказка — одной строкой под активным полем
        let tip = match i {
            0 if pf.create => "латиница, цифры и «-»; потом не меняется",
            1 => "Пробел / ←→ — цвет из темы",
            2 | 3 => "пусто — папка в ~/profiles/<имя>/",
            4 | 5 => "git профиля: у агентов nest и в терминале внутри папки проектов",
            6 => "ключ создаёшь сам (ssh-keygen); здесь — только путь к нему",
            7 => "хосты профиля: ssh/scp/sftp его агентов и git (ssh -F)",
            8 => "git откажет в push в другой репозиторий (хук pre-push)",
            _ => "",
        };
        l.push(if on && !tip.is_empty() { Line::styled(format!("{:15}{}", "", tip.replace("nest", NAME)), style::muted(&app.c)) } else { Line::raw("") });
    }
    if !pf.create {
        l.push(Line::styled(" Имя не меняется: по нему пространства и аккаунты знают свой профиль.", style::muted(&app.c)));
    }
    f.render_widget(Paragraph::new(l).block(b).wrap(Wrap { trim: false }), area);
}

/// `?` — все клавиши экрана.
fn draw_help(f: &mut Frame, app: &App, title: Style) {
    const KEYS: &[(&str, &str)] = &[
        ("Enter", "открыть пространство в окне (спящее — поднять)"),
        ("Ctrl+Enter", "где запустить: здесь или другая машина (на спящем и в форме n; или @)"),
        ("имя@машина", "агент другой машины: Enter — окно там (ssh), i — написать"),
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
        ("c", "сменить аккаунт (разговор продолжится); у бота — и его воркеров"),
        ("a", "взять агента из обычного терминала под nest"),
        ("x", "закрыть: s — усыпить, d — удалить из списка"),
        ("Tab", "вид: все профили → один профиль → …"),
        ("f / F", "статус: ждут тебя → работают → готово → спят → все"),
        ("u", "профили: список, n новый, Enter изменить,"),
        ("", "a аккаунт (окно входа), x удалить пустой,"),
        ("", "←→ аккаунт: почта, вход, лимиты; l войти заново,"),
        ("", "  Codex: l — браузер, L — код на другом устройстве,"),
        ("", "r правила профиля, g общие правила (всем агентам),"),
        ("", "m MCP профиля: аккаунты, боты, проекты (только имена)"),
        ("A", "nest atlas: карта настроек агентов на весь экран"),
        ("W", "доски профиля (Excalidraw): общие и ботов; нарисовать и → агенту"),
        ("S", "синхронизировать профиль между машинами (nest sync, окно с выводом)"),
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
    // Win-клавиши (две последние строки) — только в DelyOS
    let keys = if cfg!(feature = "delyos") { KEYS } else { &KEYS[..KEYS.len() - 2] };
    let area = centered(f.area(), 84, keys.len() as u16 + 4);
    f.render_widget(Clear, area);
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("accent"))).title(Span::styled(format!(" клавиши {NAME} "), title));
    let l: Vec<Line> = std::iter::once(Line::raw("")).chain(keys.iter().map(|(k, v)| Line::from(vec![
        Span::styled(format!(" {:>10}  ", k), Style::new().fg(app.col("accent")).add_modifier(Modifier::BOLD)),
        Span::raw(v.replace("nest", NAME)), // KEYS — const: имя программы подставляется при выводе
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
