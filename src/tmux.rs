// tmux на своём сокете (-L nest): сессия = рабочее пространство, агент живёт в ней в фоне.
// У бота окно делится на три: слева навигация по профилю (`nest side --left`), в центре агент, справа
// панель бота (`nest side`) — side.rs. Поэтому всё, что пишет в агента или читает его экран (send,
// capture, накопленное боту), адресует ПАНЕЛЬ АГЕНТА явно (agent_pane, метка @nest_agent), а не сессию:
// цель «=имя:» — активная панель, а ею после клика или Ctrl+B ← → бывает и боковая.
use crate::util::state_dir;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const CONF: &str = include_str!("tmux.conf");

/// Имя сокета: nest; NEST_TMUX=<имя> — свой сервер для проверок (не трогать сессии владельца).
pub fn socket() -> String {
    std::env::var("NEST_TMUX").ok().filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or_else(|| crate::util::NAME.into())
}

/// Конфиг вшит в бинарник (@NEST@ — путь к nest, @SOCK@ — сокет: их зовут хуки tmux); пишем в
/// ~/.local/state/nest/tmux.conf, если отличается. Поменялся, а сервер уже работает — перечитать
/// (иначе новые хуки и клавиши появились бы только после того, как уснут все пространства).
fn conf_path() -> PathBuf {
    let p = state_dir().join("tmux.conf");
    let exe = crate::util::nest_bin();
    let text = CONF.replace("@NEST@", &exe).replace("@SOCK@", &socket());
    let text = colorize(&text);
    if std::fs::read_to_string(&p).map(|t| t != text).unwrap_or(true) {
        let _ = std::fs::create_dir_all(state_dir());
        if std::fs::write(&p, &text).is_ok() {
            let _ = Command::new("tmux").args(["-L", &socket(), "source-file"]).arg(&p)
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }
    p
}

/// Цвета темы в конфиг: неактивные панели чуть темнее и тише активной (фон — между bg темы и
/// чёрным, текст по умолчанию — между fg и bg), рамка активной — accent. Свои цвета программ
/// (Claude, Codex) не меняются: приглушается только «цвет по умолчанию».
/// Активная панель — явным bg темы, не default: фон терминала окна nest перекрашен в DIM_BG (attach_bg).
fn colorize(text: &str) -> String {
    let c = crate::util::Colors::load();
    let (bg, fg) = (c.rgb("bg"), c.rgb("fg"));
    text.replace("@DIM_BG@", &dim_bg(&c))
        .replace("@ACTIVE_BG@", &c.hex("bg"))
        .replace("@DIM_FG@", &mix(fg, bg, DIM_FG))
        .replace("@BORDER@", &c.hex("surface"))
        .replace("@BORDER_ON@", &c.hex("accent"))
}

fn mix(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> String {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    format!("#{:02x}{:02x}{:02x}", m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// Фон неактивной панели: bg темы ближе к чёрному.
fn dim_bg(c: &crate::util::Colors) -> String {
    let bg = c.rgb("bg");
    // светлая тема (таких пока нет): затемнять фон к чёрному нельзя — тёмный текст потеряется
    let light = bg.0 as u32 + bg.1 as u32 + bg.2 as u32 > 3 * 160;
    mix(bg, (0, 0, 0), if light { DIM_BG / 4.0 } else { DIM_BG })
}

/// OSC 11 — фон терминала (и отступ window.padding Alacritty) цвета неактивных панелей: окно nest
/// выглядит цельным, а не «куском» внутри светлой рамки. OSC 111 — вернуть фон терминала.
/// Шлётся терминалу до attach и после выхода из него (внутри tmux его съел бы tmux).
pub fn osc_bg(on: bool) -> String {
    if on { format!("\x1b]11;{}\x1b\\", dim_bg(&crate::util::Colors::load())) } else { "\x1b]111\x1b\\".into() }
}

/// Насколько темнее фон неактивной панели (доля к чёрному) и тише её текст (доля к фону).
const DIM_BG: f32 = 0.28;
const DIM_FG: f32 = 0.22;

fn tmux(args: &[&str]) -> Option<Output> {
    tmux_env(args, None)
}

/// path — PATH самому процессу tmux: new-session (tmux 3.6) игнорирует `-e PATH=…`
/// и даёт панели PATH клиента, т.е. nest (без этого агенты профиля не видели обёрток ssh).
fn tmux_env(args: &[&str], path: Option<&str>) -> Option<Output> {
    let conf = conf_path();
    let mut c = Command::new("tmux");
    c.args(["-L", &socket(), "-f", conf.to_str()?]).args(args).stdin(Stdio::null());
    if let Some(p) = path {
        c.env("PATH", p);
    }
    c.output().ok()
}

/// Аргументы для запуска клиента tmux в терминале (attach к сессии). Фон терминала не трогает —
/// это делают вызывающие (ws::open, nest attach) через osc_bg.
pub fn attach_argv(name: &str) -> Vec<String> {
    let conf = conf_path();
    vec![
        "tmux".into(), "-L".into(), socket(), "-f".into(),
        conf.to_string_lossy().into_owned(), "attach".into(), "-t".into(), format!("={name}"),
    ]
}

#[derive(Clone, Debug)]
pub struct Session {
    pub name: String,
    pub path: String,
    pub created: u64,
    pub attached: bool,
    pub activity: u64, // когда в окне последний раз что-то печаталось (для агентов без хуков)
}

pub fn sessions() -> Vec<Session> {
    let Some(out) = tmux(&["list-sessions", "-F",
        "#{session_name}\t#{session_path}\t#{session_created}\t#{session_attached}\t#{session_activity}"]) else {
        return vec![];
    };
    if !out.status.success() {
        return vec![]; // сервера нет — сессий нет
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() == 5).then(|| Session {
                name: f[0].into(),
                path: f[1].into(),
                created: f[2].parse().unwrap_or(0),
                attached: f[3] != "0",
                activity: f[4].parse().unwrap_or(0),
            })
        })
        .collect()
}

pub fn exists(name: &str) -> bool {
    tmux(&["has-session", "-t", &format!("={name}")]).map(|o| o.status.success()).unwrap_or(false)
}

pub fn attached(name: &str) -> bool {
    sessions().iter().any(|s| s.name == name && s.attached)
}

/// Новая сессия: в папке dir выполняется shell-команда cmd; NEST_WS=<имя> видят claude и хуки,
/// env — окружение профиля и аккаунта (CLAUDE_CONFIG_DIR / CODEX_HOME, GIT_CONFIG_GLOBAL…).
pub fn new_session(name: &str, dir: &str, cmd: &str, env: &[(String, String)]) -> Result<(), String> {
    let mut args: Vec<String> = ["new-session", "-d", "-s", name, "-c", dir, "-e"].map(String::from).to_vec();
    args.push(format!("{}={name}", crate::util::WS_VAR));
    for (k, v) in env {
        args.push("-e".into());
        args.push(format!("{k}={v}"));
    }
    // изолированный профиль — агент от имени ag-<профиль> (iso.rs); иначе команда как есть
    let cmd = crate::iso::wrap(name, dir, cmd, env)?.unwrap_or_else(|| cmd.to_string());
    args.extend(["-x".into(), "200".into(), "-y".into(), "50".into(), cmd]);
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let path = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.as_str());
    let out = tmux_env(&a, path).ok_or("tmux не запускается")?;
    if out.status.success() {
        mark_agent(&format!("={name}:"));
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn kill(name: &str) {
    // агенты изолированного профиля (ag-*) сами не получат SIGHUP — см. iso::agents_under
    let ag = if crate::iso::any() {
        let panes: Vec<u32> = run(&["list-panes", "-s", "-t", &format!("={name}"), "-F", "#{pane_pid}"])
            .map(|o| o.lines().filter_map(|l| l.trim().parse().ok()).collect()).unwrap_or_default();
        crate::iso::agents_under(&panes)
    } else { vec![] };
    let _ = tmux(&["kill-session", "-t", &format!("={name}")]);
    crate::iso::hangup(&ag);
}

/// Панель сессии. side: "" — не боковая, "left" — навигация, "right" — панель бота
/// (у сессий прошлой версии метка «1» — это правая).
pub struct Pane {
    pub id: String,
    pub agent: bool,
    pub side: String,
}

/// Панели сессии. Порядок — как у tmux (окна, потом панели).
pub fn panes(name: &str) -> Vec<Pane> {
    let Some(out) = tmux(&["list-panes", "-s", "-t", &format!("={name}"), "-F", "#{pane_id}\t#{@nest_agent}\t#{@nest_side}"]) else {
        return vec![];
    };
    if !out.status.success() {
        return vec![];
    }
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        (f.len() == 3).then(|| Pane {
            id: f[0].to_string(),
            agent: !f[1].is_empty(),
            side: match f[2] { "" => String::new(), "left" => "left".into(), _ => "right".into() },
        })
    }).collect()
}

/// Цель для send/capture: панель агента. Помеченная @nest_agent (её метит new_session и side перед
/// делением окна); у старых сессий — первая панель, которая не боковая; нет и такой — сессия (как раньше).
pub fn agent_pane(name: &str) -> String {
    let p = panes(name);
    p.iter().find(|x| x.agent).or_else(|| p.iter().find(|x| x.side.is_empty())).map(|x| x.id.clone())
        .unwrap_or_else(|| format!("={name}:"))
}

/// Пометить панель агента (до того, как рядом появится side).
pub fn mark_agent(pane: &str) {
    let _ = tmux(&["set-option", "-p", "-t", pane, "@nest_agent", "1"]);
}

/// Любая команда tmux на сокете nest (side.rs: split-window, kill-pane, select-pane…). Some(stdout) — успех.
pub fn run(args: &[&str]) -> Option<String> {
    tmux(args).filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Видимая часть окна агента (без цветов).
pub fn capture(name: &str) -> String {
    tmux(&["capture-pane", "-p", "-t", &agent_pane(name)])
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Напечатать текст в окно агента и нажать Enter.
pub fn send(name: &str, text: &str) {
    let t = agent_pane(name);
    // в PTY агента — без управляющих символов и переводов строки (перевод = «отправить»; аудит 2, Н1)
    let _ = tmux(&["send-keys", "-t", &t, "-l", &crate::util::safe_text(text, false)]);
    let _ = tmux(&["send-keys", "-t", &t, "Enter"]);
}
