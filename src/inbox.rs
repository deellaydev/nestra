// «Нужно тебе»: сообщения ботов владельцу. Файл на сообщение в ~/.local/share/nest/inbox/,
// в экране nest — сверху списка; Enter — открыть разговор с ботом, x — убрать.
use crate::util::now;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Item {
    pub id: String,
    pub bot: String,
    pub task: String,
    pub text: String,
    pub ts: u64,
    /// действие одной клавишей (y): Some((пространство, аккаунт)) — продолжить его на этом аккаунте
    pub switch: Option<(String, String)>,
}

fn dir() -> PathBuf {
    crate::util::data_dir().join("inbox")
}

/// Текст в «Нужно тебе» (в нём бывают ответы агентов): очищен, не длиннее TEXT_MAX символов.
fn cap(s: &str) -> String {
    let t = crate::util::safe_text(s, true);
    let n = t.chars().count();
    if n <= TEXT_MAX { t } else { t.chars().skip(n - TEXT_MAX).collect() } // дописывается в конец — оставить свежее
}
const TEXT_MAX: usize = 8000;

/// Записать сообщение; чужие (новой версии) поля уже лежащего файла сохраняются.
fn write_item(name: &str, v: serde_json::Value) {
    let p = dir().join(name);
    let _ = fs::write(&p, crate::util::merge_keep_unknown(&crate::util::read_json_value(&p), v).to_string());
}

pub fn add(bot: &str, task: &str, text: &str) {
    let (task, text) = (&crate::util::clip(task, 200), &cap(text));
    let _ = fs::create_dir_all(dir());
    let id = format!("{}-{bot}", now());
    let v = json!({ "bot": bot, "task": task, "text": text, "ts": now() });
    write_item(&format!("{id}.json"), v);
}

/// Сообщение с действием «продолжить пространство ws на аккаунте account» (y в экране nest).
/// От имени пространства: Enter открывает его, как сообщение бота. Такое же непрочитанное уже есть — заменяем.
pub fn add_switch(ws: &str, task: &str, text: &str, account: &str) {
    for i in all().into_iter().filter(|i| i.bot == ws && i.task == task) { remove(&i.id); }
    let _ = fs::create_dir_all(dir());
    let id = format!("{}-{ws}", now());
    let v = json!({ "bot": ws, "task": task, "text": text, "ts": now(), "action": "switch", "ws": ws, "account": account });
    write_item(&format!("{id}.json"), v);
}

/// Дописать к непрочитанному сообщению бота с той же задачей (одна строка в «Нужно тебе», а не
/// десяток), или новое.
pub fn append(bot: &str, task: &str, text: &str) {
    if let Some(i) = all().into_iter().find(|i| i.bot == bot && i.task == task) {
        let v = json!({ "bot": bot, "task": task, "text": cap(&format!("{}\n{text}", i.text)), "ts": now() });
        // запись без действия (как всегда): action/ws/account прежнего «лимит»-сообщения не должны пережить дописывание
        // (текст может говорить «запаса нет», а y переключил бы аккаунт); неизвестные будущие ключи сохраняются
        let p = dir().join(format!("{}.json", i.id));
        let mut old = crate::util::read_json_value(&p);
        if let Some(o) = old.as_object_mut() { for k in ["action", "ws", "account"] { o.remove(k); } }
        let _ = fs::write(&p, crate::util::merge_keep_unknown(&old, v).to_string());
    } else {
        add(bot, task, text);
    }
}

pub fn all() -> Vec<Item> {
    let mut out: Vec<Item> = fs::read_dir(dir()).into_iter().flatten().flatten().filter_map(|e| {
        let p = e.path();
        let id = p.file_stem()?.to_str()?.to_string();
        let v: Value = serde_json::from_str(&fs::read_to_string(&p).ok()?).ok()?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let switch = (s("action") == "switch").then(|| (s("ws"), s("account")));
        Some(Item { id, bot: s("bot"), task: s("task"), text: s("text"), ts: v.get("ts").and_then(Value::as_u64).unwrap_or(0), switch })
    }).collect();
    out.sort_by_key(|i| std::cmp::Reverse(i.ts));
    out
}

pub fn remove(id: &str) {
    let safe: String = id.chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_').collect();
    let _ = fs::remove_file(dir().join(format!("{safe}.json")));
}
