// Реестр пространств: переживает перезагрузку (tmux — нет).
// ~/.local/share/nest/workspaces/<имя>.json: папка, последний разговор Claude, последняя задача.
// Пространство без tmux-сессии — «спит»: Enter поднимает его и продолжает тот же разговор.
// profile/account — чьё оно и от какого аккаунта агент; в старых записях их нет: профиль deellay,
// аккаунт стандартный (claude / codex) — см. profile_name(), account_name().
use crate::util::now;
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
    pub bot: bool,       // это бот (~/bots/<имя>): роль, память, расписание
    pub profile: String, // профиль (пусто — deellay)
    pub account: String, // аккаунт агента (пусто — стандартный для агента)
    pub parent: String,  // бот, который завёл это пространство (`nest new` из его сессии); пусто — ничей
    pub asked: u64,      // когда агенту последний раз поручили: nest new / nest send / его UserPromptSubmit.
                         // `nest wait` считает «готово» только новее этого (а не начала ожидания)
    pub side_off: bool,  // бот: панель nest side в его окне выключена (Ctrl+B S, q в панели, nest side off)
}

impl Ws {
    pub fn profile_name(&self) -> String {
        if self.profile.is_empty() { crate::profile::DEFAULT.into() } else { self.profile.clone() }
    }
    /// Аккаунт агента; у своей команды — пусто.
    pub fn account_name(&self) -> String {
        let kind = crate::agents::Kind::parse(&self.agent);
        if !kind.has_hooks() { return String::new(); }
        if self.account.is_empty() { crate::profile::default_for(&kind.key()).into() } else { self.account.clone() }
    }
    pub fn account(&self) -> Option<crate::profile::Account> {
        crate::profile::account(&self.account_name())
    }
    /// Окружение агента пространства (папка аккаунта, git профиля).
    pub fn env(&self) -> Vec<(String, String)> {
        crate::profile::env(&self.profile_name(), self.account().as_ref())
    }
}

fn dir() -> PathBuf {
    crate::util::data_dir().join("workspaces")
}

fn path(name: &str) -> PathBuf {
    dir().join(format!("{name}.json"))
}

pub fn load(name: &str) -> Option<Ws> {
    let v: Value = serde_json::from_str(&fs::read_to_string(path(name)).ok()?).ok()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    Some(Ws { name: s("name"), dir: s("dir"), created: n("created"), agent: s("agent"), session: s("session"),
              task: s("task"), touched: n("touched"), title: s("title"),
              bot: v.get("bot").and_then(Value::as_bool).unwrap_or(false), profile: s("profile"), account: s("account"),
              parent: s("parent"), asked: n("asked"), side_off: v.get("side_off").and_then(Value::as_bool).unwrap_or(false) })
}

pub fn save(w: &Ws) {
    let _ = fs::create_dir_all(dir());
    let p = path(&w.name);
    // Дописываем поверх того, что уже лежит в файле: поля, которых эта версия nest не знает
    // (их добавила более новая), сохраняются. Иначе старый хук молча выбрасывал, например, «bot».
    let mut v: Value = fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok())
        .filter(Value::is_object).unwrap_or_else(|| json!({}));
    for (k, x) in [("name", json!(w.name)), ("dir", json!(w.dir)), ("created", json!(w.created)),
                   ("agent", json!(w.agent)), ("session", json!(w.session)), ("task", json!(w.task)),
                   ("touched", json!(w.touched)), ("title", json!(w.title)), ("bot", json!(w.bot)),
                   ("profile", json!(w.profile)), ("account", json!(w.account)), ("parent", json!(w.parent)), ("asked", json!(w.asked)),
                   ("side_off", json!(w.side_off))] {
        v[k] = x;
    }
    let tmp = p.with_extension("tmp");
    if fs::write(&tmp, v.to_string()).is_ok() {
        let _ = fs::rename(tmp, p);
    }
}

/// Флаг в записи пространства, которого нет в Ws (поля добавляются без правки всех мест, где Ws
/// собирается): left_off — левая панель в окне бота выключена. save() его сохраняет (дописывает поверх файла).
pub fn flag(name: &str, key: &str) -> bool {
    fs::read_to_string(path(name)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get(key).and_then(Value::as_bool)).unwrap_or(false)
}

pub fn set_flag(name: &str, key: &str, on: bool) {
    set(name, key, json!(on));
}

/// Строковое поле вне Ws (как flag): model — модель агента (nest new --model), её же берёт wake.
pub fn text(name: &str, key: &str) -> String {
    fs::read_to_string(path(name)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get(key).and_then(Value::as_str).map(String::from)).unwrap_or_default()
}

pub fn set_text(name: &str, key: &str, val: &str) {
    set(name, key, json!(val));
}

fn set(name: &str, key: &str, x: Value) {
    let p = path(name);
    let Some(mut v) = fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(Value::is_object) else { return };
    v[key] = x;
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

/// Агенту только что поручили (nest send) — отметить, чтобы `nest wait` не принял прошлое «готово».
pub fn asked(name: &str) {
    if let Some(mut w) = load(name) {
        w.asked = now();
        save(&w);
    }
}

/// Из хука: запомнить текущий разговор пространства и последнюю задачу.
/// transcript — transcript_path события (у Claude): реестр не откатываем на разговор, чей транскрипт
/// старше записанного или уже продолжен в нём (chain::newer_or_same).
pub fn note(name: &str, session: &str, task: Option<&str>, transcript: &str) {
    let Some(mut w) = load(name) else { return };
    let mut changed = false;
    let forward = w.session.is_empty() || transcript.is_empty()
        || crate::chain::newer_or_same(transcript, &w.session);
    if !session.is_empty() && w.session != session && forward {
        w.session = session.to_string(); // новый разговор (/clear) или первый запуск
        changed = true;
    }
    if let Some(t) = task {
        w.task = t.to_string();
        w.touched = now();
        w.asked = w.asked.max(w.touched);
        changed = true;
    }
    if changed {
        save(&w);
    }
}
