// Формат `nest ls --json` (его читают другие машины, remote.rs): ключи статусов и пространство из него.
// Общий для обеих сборок: ls --json есть и без DelyOS.
use crate::style::{self, Mark};

/// Пространство на другой машине (из её `nest ls --json`).
#[derive(Clone, Debug, Default)]
pub struct Item {
    pub host: String,
    pub name: String,
    pub title: String,
    pub profile: String,
    pub account: String,
    pub agent: String,
    pub bot: bool,
    pub parent: String,
    pub dir: String,
    pub st: String, // ключ статуса — MARKS
    pub since: u64,
    pub task: String,
    pub msg: String,
}

/// Статусы `ls --json`: ключ ↔ значок nest. Ранг — как в панелях (side::status): срочное — меньше.
pub const MARKS: [(&str, Mark, u8); 8] = [
    ("waiting", style::WAITING, 0), ("crashed", style::CRASHED, 0), ("working", style::WORKING, 1),
    ("done", style::DONE, 2), ("idle", style::IDLE, 3), ("closed", style::CLOSED, 4), ("start", style::START, 4),
    ("sleep", style::SLEEP, 5),
];

/// Снимок пространств — `nest ls --json` и события nest serve (nestd.rs).
pub fn snapshot() -> serde_json::Value {
    use crate::{reg, side};
    let agents = crate::state::all();
    let live: Vec<String> = crate::pty::list().into_iter().map(|s| s.name).collect();
    let v: Vec<serde_json::Value> = reg::all().iter().filter(|w| crate::iso::shown(&w.profile_name())).map(|w| {
        let st = side::status(w, &agents, &live);
        let a = agents.iter().find(|a| a.ws.as_deref() == Some(w.name.as_str()));
        let mark = Mark { icon: st.icon, label: st.label, color: st.color };
        serde_json::json!({"name": w.name, "title": w.title, "profile": w.profile_name(), "account": w.account_name(), "agent": w.agent,
               "bot": side::is_bot(w), "parent": w.parent, "dir": w.dir, "st": key_of(&mark), "since": st.since,
               "task": a.map(|a| a.task.as_str()).filter(|t| !t.is_empty()).unwrap_or(&w.task),
               "msg": a.map(|a| a.msg.as_str()).unwrap_or(""), "model": reg::text(&w.name, "model")})
    }).collect();
    serde_json::Value::Array(v)
}

pub fn key_of(m: &Mark) -> &'static str {
    MARKS.iter().find(|(_, x, _)| x.label == m.label).map(|(k, _, _)| *k).unwrap_or("idle")
}

impl Item {
    pub fn mark(&self) -> Mark {
        MARKS.iter().find(|(k, _, _)| *k == self.st).map(|(_, m, _)| *m).unwrap_or(style::IDLE)
    }
    pub fn rank(&self) -> u8 {
        MARKS.iter().find(|(k, _, _)| *k == self.st).map(|(_, _, r)| *r).unwrap_or(3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks() {
        for (k, m, _) in MARKS { assert_eq!(key_of(&m), k); }
    }
}
