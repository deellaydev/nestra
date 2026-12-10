// Вкладки «изменения» и «заметки»: diff воркера (review.rs nest, как `d` в TUI) с замечаниями к строкам
// и свободный текст владельца к воркеру (<data>/notes/<ws>.md).
use nest::review::{self, K};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

fn dir_of(ws: &str) -> Result<String, String> {
    nest::reg::load(crate::act::name(ws)?).map(|w| w.dir).ok_or(format!("нет агента «{ws}»"))
}

fn kind(k: K) -> &'static str {
    match k { K::File => "file", K::Hunk => "hunk", K::Add => "add", K::Del => "del", K::Ctx => "ctx", K::Meta => "meta" }
}

/// {files: [{path, lines: [{at, k, text, new}]}]}; `at` — номер строки диффа (по нему замечание).
pub fn diff(ws: &str) -> Result<Value, String> {
    let r = match review::load(ws, &dir_of(ws)?) {
        Ok(r) => r,
        Err(e) if e.starts_with("изменений нет") => return Ok(json!({"files": []})),
        Err(e) => return Err(e),
    };
    let mut files: Vec<Value> = Vec::new();
    for (at, l) in r.lines.iter().enumerate() {
        if l.kind == K::File || files.is_empty() {
            files.push(json!({"path": l.file.clone().unwrap_or_default(), "lines": []}));
            if l.kind == K::File { continue; }
        }
        let f = files.last_mut().unwrap();
        f["lines"].as_array_mut().unwrap().push(json!({"at": at, "k": kind(l.kind), "text": l.text, "new": l.num}));
    }
    Ok(json!({"files": files}))
}

#[derive(Deserialize, Serialize, Debug)]
pub struct NoteIn {
    pub at: usize,
    pub code: String, // строка диффа, как её видел владелец: diff мог измениться, пока он писал
    pub text: String,
}

/// Текст замечаний агенту — тот же, что `s` в ревью TUI (review::Review::message).
pub fn review_message(ws: &str, notes: &[NoteIn]) -> Result<String, String> {
    if notes.is_empty() { return Err("замечаний нет".into()); }
    let mut r = review::load(ws, &dir_of(ws)?)?;
    for n in notes {
        if r.lines.get(n.at).map(|l| l.text.as_str()) != Some(n.code.as_str()) {
            return Err("изменения обновились — открой вкладку заново и проверь замечания".into());
        }
        r.notes.push(review::Note { at: n.at, text: n.text.clone() });
    }
    Ok(r.message())
}

fn notes_path(ws: &str) -> Result<std::path::PathBuf, String> {
    if !nest::ws::valid_name(ws) { return Err("плохое имя агента".into()); }
    Ok(nest::util::data_dir().join("notes").join(format!("{ws}.md")))
}

pub fn notes_get(ws: &str) -> Result<String, String> {
    Ok(std::fs::read_to_string(notes_path(ws)?).unwrap_or_default())
}

/// Атомарно (tmp + rename); пустой текст — файл убрать.
pub fn notes_set(ws: &str, text: &str) -> Result<(), String> {
    let p = notes_path(ws)?;
    if text.trim().is_empty() {
        return match std::fs::remove_file(&p) { Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()), _ => Ok(()) };
    }
    std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
    let tmp = p.with_extension("md.tmp");
    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &p)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::tests::sandbox;

    /// Репозиторий с одним коммитом и воркер «w» на нём.
    fn repo(t: &std::path::Path) -> std::path::PathBuf {
        let r = t.join("repo");
        std::fs::create_dir_all(&r).unwrap();
        let git = |a: &[&str]| assert!(std::process::Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(a).current_dir(&r).status().unwrap().success());
        git(&["init", "-q"]);
        std::fs::write(r.join("a.txt"), "один\nдва\nтри\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "1"]);
        let d = nest::util::data_dir().join("workspaces");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("w.json"), json!({"name": "w", "dir": r, "agent": "claude"}).to_string()).unwrap();
        r
    }

    #[test]
    fn diff_shape() {
        let s = sandbox();
        let r = repo(&s.dir);
        assert_eq!(diff("w").unwrap(), json!({"files": []}));
        std::fs::write(r.join("a.txt"), "один\nДВА\nтри\n").unwrap();
        let v = diff("w").unwrap();
        let files = v["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["path"], "a.txt");
        let ks: Vec<&str> = files[0]["lines"].as_array().unwrap().iter().map(|l| l["k"].as_str().unwrap()).collect();
        assert_eq!(ks, ["hunk", "ctx", "del", "add", "ctx"]);
        let add = &files[0]["lines"][3];
        assert_eq!((add["text"].as_str(), add["new"].as_u64()), (Some("+ДВА"), Some(2)));
    }

    #[test]
    fn notes_roundtrip() {
        let _s = sandbox();
        assert_eq!(notes_get("w").unwrap(), "");
        notes_set("w", "проверить ёлку 🌲\nвторая строка").unwrap();
        assert_eq!(notes_get("w").unwrap(), "проверить ёлку 🌲\nвторая строка");
        notes_set("w", "  \n").unwrap();
        assert!(!nest::util::data_dir().join("notes/w.md").exists(), "пустой текст убирает файл");
        assert!(notes_set("../x", "a").is_err(), "имя — не путь");
    }

    #[test]
    fn review_message_same_as_tui() {
        let s = sandbox();
        let r = repo(&s.dir);
        std::fs::write(r.join("a.txt"), "один\nДВА\nтри\n").unwrap();
        let mut tui = review::load("w", r.to_str().unwrap()).unwrap();
        let at = tui.lines.iter().position(|l| l.text == "+ДВА").unwrap();
        tui.notes.push(review::Note { at, text: "почему капсом?".into() });
        let ours = review_message("w", &[NoteIn { at, code: "+ДВА".into(), text: "почему капсом?".into() }]).unwrap();
        assert_eq!(ours, tui.message());
        let stale = review_message("w", &[NoteIn { at, code: "+другое".into(), text: "x".into() }]);
        assert!(stale.unwrap_err().contains("обновились"));
    }
}
