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
