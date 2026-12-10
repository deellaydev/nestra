// Библиотека nest: все модули; бинарник (main.rs) — тонкая обёртка над ней.
use serde_json::Value;

pub mod access;
pub mod accinfo;
pub mod agents;
#[cfg(feature = "delyos")]
pub mod api;
#[cfg(feature = "delyos")]
pub mod atlas;
pub mod autosleep;
pub mod boards;
pub mod bots;
pub mod cal;
pub mod chain;
pub mod ci;
pub mod dialog;
#[cfg(feature = "delyos")]
pub mod clip;
#[cfg(feature = "delyos")]
pub mod docker;
pub mod gc;
pub mod inbox;
#[cfg(feature = "delyos")]
pub mod iso;
#[cfg(not(feature = "delyos"))]
#[path = "iso_plain.rs"]
pub mod iso;
pub mod limits;
pub mod lsjson;
pub mod mcp;
pub mod mcpsync;
#[cfg(feature = "delyos")]
pub mod migrate;
#[cfg(feature = "delyos")]
pub mod mobile;
pub mod nav;
pub mod nestd;
pub mod gitinfo;
pub mod history;
pub mod holder;
pub mod holdproto;
pub mod hook;
pub mod procinfo;
pub mod profile;
pub mod pty;
pub mod reg;
#[cfg(feature = "delyos")]
pub mod remote;
#[cfg(not(feature = "delyos"))]
#[path = "remote_plain.rs"]
pub mod remote;
pub mod review;
pub mod rules;
pub mod sched;
pub mod schema;
pub mod settings;
pub mod skills;
pub mod side;
pub mod state;
pub mod style;
#[cfg(feature = "delyos")]
pub mod sync;
pub mod tmux;
pub mod tui;
pub mod usage;
pub mod util;
pub mod watch;
pub mod ws;

/// Окно nest по классу: нет — открыть (alacritty с `nest <args>`), открыто и в фокусе — закрыть,
/// открыто не в фокусе — перейти к нему. Экран nest (Win+O) и nest atlas (Win+Alt+O).
pub fn toggle_window(class: &str, args: &[&str]) {
    let tree = std::process::Command::new("i3-msg").args(["-t", "get_tree"]).output()
        .ok().and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok());
    // (есть окно, оно в фокусе)
    fn find(n: &Value, class: &str) -> Option<bool> {
        if n["window_properties"]["class"].as_str() == Some(class) {
            return Some(n["focused"].as_bool().unwrap_or(false));
        }
        for key in ["nodes", "floating_nodes"] {
            for c in n[key].as_array().into_iter().flatten() {
                if let Some(r) = find(c, class) {
                    return Some(r);
                }
            }
        }
        None
    }
    let i3 = |cmd: &str| { let _ = std::process::Command::new("i3-msg").args(["-q", cmd]).status(); };
    match tree.as_ref().and_then(|t| find(t, class)) {
        Some(true) => i3(&format!("[class=\"^{class}$\"] kill")),
        Some(false) => i3(&format!("[class=\"^{class}$\"] focus")),
        None => {
            let exe = crate::util::nest_bin();
            let title = if args.is_empty() { util::NAME.to_string() } else { format!("{} {}", util::NAME, args.join(" ")) };
            let mut a: Vec<&str> = vec!["-f", "alacritty", "--class", class, "--title", &title, "-e", &exe];
            a.extend_from_slice(args);
            util::fire("setsid", &a);
        }
    }
}

/// Аргументы `nest new` для другой машины (там свои папки: пустая — проекты профиля там).
pub fn new_args(name: &str, dir: &str, wt: bool, agent: &str, profile: &str, account: &str, model: &str, prompt: &str) -> Vec<String> {
    let mut a: Vec<String> = vec!["new".into(), name.into()];
    if !dir.is_empty() { a.push(dir.into()); }
    if wt { a.push("--wt".into()); }
    for (k, v) in [("--agent", agent), ("--profile", profile), ("--account", account), ("--model", model)] {
        if !v.is_empty() { a.push(k.into()); a.push(v.into()); }
    }
    if !prompt.trim().is_empty() { a.push("--".into()); a.push(prompt.into()); }
    a
}
