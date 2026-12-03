// Реестр пространств: переживает перезагрузку (tmux — нет).
// ~/.local/share/nest/workspaces/<имя>.json: папка, последний разговор Claude, последняя задача.
// Пространство без tmux-сессии — «спит»: Enter поднимает его и продолжает тот же разговор.
use crate::util::{home, now};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Ws {
    pub name: String,
    pub dir: String,
    pub created: u64,
    pub agent: String,   // какой агент: claude | codex | cmd:<команда> (agents::Kind)
    pub session: String, // id разговора агента — чтобы продолжить его после перезагрузки
    pub task: String,    // последний запрос
    pub touched: u64,    // когда агент последний раз что-то делал
    pub title: String,   // название в списке (r); имя tmux-сессии и NEST_WS при этом не меняются
}

fn dir() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".local/share"));
    base.join("nest/workspaces")
}

fn path(name: &str) -> PathBuf {
    dir().join(format!("{name}.json"))
}

pub fn load(name: &str) -> Option<Ws> {
    let v: Value = serde_json::from_str(&fs::read_to_string(path(name)).ok()?).ok()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    Some(Ws { name: s("name"), dir: s("dir"), created: n("created"), agent: s("agent"), session: s("session"),
              task: s("task"), touched: n("touched"), title: s("title") })
}

pub fn save(w: &Ws) {
    let _ = fs::create_dir_all(dir());
    let v = json!({ "name": w.name, "dir": w.dir, "created": w.created, "agent": w.agent, "session": w.session,
                    "task": w.task, "touched": w.touched, "title": w.title });
    let p = path(&w.name);
    let tmp = p.with_extension("tmp");
    if fs::write(&tmp, v.to_string()).is_ok() {
        let _ = fs::rename(tmp, p);
    }
}

pub fn remove(name: &str) {
    let _ = fs::remove_file(path(name));
}

pub fn all() -> Vec<Ws> {
    let Ok(rd) = fs::read_dir(dir()) else { return vec![] };
    let mut out: Vec<Ws> = rd.flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension().and_then(|x| x.to_str()) == Some("json"))
                .then(|| p.file_stem().and_then(|s| s.to_str()).and_then(load))
                .flatten()
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Из хука: запомнить текущий разговор пространства и последнюю задачу.
pub fn note(name: &str, session: &str, task: Option<&str>) {
    let Some(mut w) = load(name) else { return };
    let mut changed = false;
    if !session.is_empty() && w.session != session {
        w.session = session.to_string(); // новый разговор (/clear) или первый запуск
        changed = true;
    }
    if let Some(t) = task {
        w.task = t.to_string();
        w.touched = now();
        changed = true;
    }
    if changed {
        save(&w);
    }
}
