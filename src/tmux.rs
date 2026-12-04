// tmux на своём сокете (-L nest): сессия = рабочее пространство, агент живёт в ней в фоне.
use crate::util::state_dir;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const CONF: &str = include_str!("tmux.conf");

/// Конфиг вшит в бинарник; пишем в ~/.local/state/nest/tmux.conf, если отличается.
fn conf_path() -> PathBuf {
    let p = state_dir().join("tmux.conf");
    if std::fs::read_to_string(&p).map(|t| t != CONF).unwrap_or(true) {
        let _ = std::fs::create_dir_all(state_dir());
        let _ = std::fs::write(&p, CONF);
    }
    p
}

fn tmux(args: &[&str]) -> Option<Output> {
    tmux_env(args, None)
}

/// path — PATH самому процессу tmux: new-session (tmux 3.6) игнорирует `-e PATH=…`
/// и даёт панели PATH клиента, т.е. nest (без этого агенты профиля не видели обёрток ssh).
fn tmux_env(args: &[&str], path: Option<&str>) -> Option<Output> {
    let conf = conf_path();
    let mut c = Command::new("tmux");
    c.args(["-L", "nest", "-f", conf.to_str()?]).args(args).stdin(Stdio::null());
    if let Some(p) = path {
        c.env("PATH", p);
    }
    c.output().ok()
}

/// Аргументы для запуска клиента tmux в терминале (attach к сессии).
pub fn attach_argv(name: &str) -> Vec<String> {
    let conf = conf_path();
    vec![
        "tmux".into(), "-L".into(), "nest".into(), "-f".into(),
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
    args.push(format!("NEST_WS={name}"));
    for (k, v) in env {
        args.push("-e".into());
        args.push(format!("{k}={v}"));
    }
    args.extend(["-x", "200", "-y", "50", cmd].map(String::from));
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let path = env.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.as_str());
    let out = tmux_env(&a, path).ok_or("tmux не запускается")?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn kill(name: &str) {
    let _ = tmux(&["kill-session", "-t", &format!("={name}")]);
}

/// Видимая часть окна агента (без цветов).
pub fn capture(name: &str) -> String {
    tmux(&["capture-pane", "-p", "-t", &format!("={name}:")])
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Напечатать текст в окно агента и нажать Enter.
pub fn send(name: &str, text: &str) {
    let t = format!("={name}:");
    let _ = tmux(&["send-keys", "-t", &t, "-l", text]);
    let _ = tmux(&["send-keys", "-t", &t, "Enter"]);
}
