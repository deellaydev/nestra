// История разговоров агента в папке: список прошлых сессий, чтобы открыть любую (`h` в экране).
// Читаем только начало каждого файла — до первого запроса пользователя, — так что даже история
// в десятки мегабайт открывается мгновенно.
// Папки — аккаунта (у стандартного ~/.claude и ~/.codex).
//   Claude: ~/.claude/projects/<путь, где всё кроме букв и цифр → «-»>/<id>.jsonl,
//           запрос — строка {"type":"user","message":{"content": "…" | [{"type":"text","text":"…"}]}}
//   Codex:  ~/.codex/sessions/ГГГГ/ММ/ДД/rollout-…-<id>.jsonl, первая строка session_meta
//           (payload.id, payload.cwd), запрос — response_item role=user, content[].text
use crate::agents::Kind;
use crate::profile::Account;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

pub struct Item {
    pub id: String,
    pub title: String, // первый запрос
    pub when: u64,     // время последнего изменения файла
    pub size: u64,
}

const SCAN_LINES: usize = 400;
/// Сколько читать с начала файла разговора (первый запрос и метаданные — в начале).
const HEAD_MAX: u64 = 4 << 20;

pub fn list(kind: &Kind, dir: &str, acc: Option<&Account>) -> Vec<Item> {
    let Some(acc) = acc else { return vec![] };
    let mut out = match kind {
        Kind::Claude => claude(dir, &acc.config_dir()),
        Kind::Codex => codex(dir, &acc.config_dir()),
        Kind::Cmd(_) => vec![],
    };
    out.sort_by_key(|i| std::cmp::Reverse(i.when));
    out
}

fn mtime(p: &Path) -> (u64, u64) {
    let m = fs::metadata(p).ok();
    let when = m.as_ref().and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    (when, m.map(|m| m.len()).unwrap_or(0))
}

/// Служебные вставки агентов (<environment_context>, <command-name> …) — не запрос человека.
fn human(text: &str) -> Option<String> {
    let t = text.trim();
    (!t.is_empty() && !t.starts_with('<')).then(|| t.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn text_of(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => human(s),
        Value::Array(parts) => parts.iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .find_map(human),
        _ => None,
    }
}

fn claude(dir: &str, conf: &Path) -> Vec<Item> {
    let key: String = dir.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let Ok(rd) = fs::read_dir(conf.join("projects").join(key)) else { return vec![] };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("jsonl"))
        .filter_map(|p| {
            let id = p.file_stem()?.to_str()?.to_string();
            let f = crate::iso::read_untrusted(&p, HEAD_MAX).ok()?; // в доме агента — от его имени
            let title = BufReader::new(&f[..]).lines().take(SCAN_LINES).map_while(Result::ok).find_map(|l| {
                let v: Value = serde_json::from_str(&l).ok()?;
                (v.get("type")?.as_str()? == "user").then_some(())?;
                text_of(v.pointer("/message/content")?)
            })?; // без единого запроса — пустой разговор, не показываем
            let (when, size) = mtime(&p);
            Some(Item { id, title, when, size })
        })
        .collect()
}

fn codex(dir: &str, conf: &Path) -> Vec<Item> {
    // свежие файлы — последние по дате папки; смотрим не больше 300, этого хватает с запасом
    let mut files: Vec<PathBuf> = Vec::new();
    walk(&conf.join("sessions"), &mut files, 0);
    files.sort();
    files.reverse();
    files.truncate(300);
    files.into_iter()
        .filter_map(|p| {
            let f = crate::iso::read_untrusted(&p, HEAD_MAX).ok()?;
            let mut lines = BufReader::new(&f[..]).lines().map_while(Result::ok);
            let meta: Value = serde_json::from_str(&lines.next()?).ok()?;
            let pl = meta.get("payload")?;
            (pl.get("cwd")?.as_str()? == dir).then_some(())?;
            let id = pl.get("id")?.as_str()?.to_string();
            let title = lines.take(SCAN_LINES).find_map(|l| {
                let v: Value = serde_json::from_str(&l).ok()?;
                let p = v.get("payload")?;
                (v.get("type")?.as_str()? == "response_item" && p.get("role")?.as_str()? == "user").then_some(())?;
                text_of(p.get("content")?)
            })?;
            let (when, size) = mtime(&p);
            Some(Item { id, title, when, size })
        })
        .collect()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: u8) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() && depth < 4 {
            walk(&p, out, depth + 1);
        } else if p.extension().and_then(|x| x.to_str()) == Some("jsonl") {
            out.push(p);
        }
    }
}
