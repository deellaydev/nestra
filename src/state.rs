// Состояние агентов: по файлу на сессию Claude Code в ~/.local/state/nest/agents/<session_id>.json.
// Пишет `nest hook` (его вызывает Claude Code), читают TUI и панель. Демона нет.
use crate::util::{agents_dir, now};
use serde_json::{json, Value};
use std::fs;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum St {
    Idle,    // сессия открыта, задачи нет
    Working, // думает / выполняет
    Waiting, // ждёт тебя: разрешение или вопрос
    Done,    // ответил, ход закончен
}

impl St {
    pub fn parse(s: &str) -> St {
        match s {
            "working" => St::Working,
            "waiting" => St::Waiting,
            "done" => St::Done,
            _ => St::Idle,
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            St::Idle => "idle",
            St::Working => "working",
            St::Waiting => "waiting",
            St::Done => "done",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            St::Idle => "свободен",
            St::Working => "работает",
            St::Waiting => "ждёт тебя",
            St::Done => "готово",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Agent {
    pub session: String,
    pub ws: Option<String>, // имя рабочего пространства nest (tmux-сессии), если запущен через nest
    pub cwd: String,
    pub kind: String, // claude | codex — кто прислал события
    pub pid: u32,     // процесс агента — по нему проверяем, жив ли он
    pub state: St,
    pub since: u64,
    pub task: String, // последний запрос пользователя
    pub msg: String,  // что ждёт / последний ответ
    pub nid: u32,     // номер уведомления «ждёт тебя» — закрыть, когда ожидание снято
    pub account: String, // аккаунт (его хук прислал событие); пусто — стандартный
}

impl Agent {
    pub fn alive(&self) -> bool {
        let want = crate::agents::Kind::parse(&self.kind).proc_name().unwrap_or("claude");
        self.pid > 0
            && crate::procinfo::comm(self.pid).is_some_and(|c| c.trim() == want)
    }
    pub fn account_name(&self) -> String {
        if self.account.is_empty() { crate::profile::default_for(&self.kind).into() } else { self.account.clone() }
    }
    /// Профиль — по аккаунту.
    pub fn profile(&self) -> String {
        crate::profile::account(&self.account_name()).map(|a| a.profile).unwrap_or_else(|| crate::profile::DEFAULT.into())
    }
    pub fn name(&self) -> String {
        self.ws.clone().unwrap_or_else(|| {
            std::path::Path::new(&self.cwd)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.cwd.clone())
        })
    }
}

fn path(session: &str) -> std::path::PathBuf {
    // id сессии — uuid; на всякий случай только безопасные символы в имени файла
    let safe: String = session.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    agents_dir().join(format!("{safe}.json"))
}

pub fn load(session: &str) -> Option<Agent> {
    let text = fs::read_to_string(path(session)).ok()?;
    from_json(&serde_json::from_str(&text).ok()?)
}

fn from_json(v: &Value) -> Option<Agent> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Some(Agent {
        session: v.get("session")?.as_str()?.to_string(),
        ws: v.get("ws").and_then(Value::as_str).map(str::to_string),
        cwd: s("cwd"),
        kind: s("kind"),
        pid: v.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32,
        state: St::parse(&s("state")),
        since: v.get("since").and_then(Value::as_u64).unwrap_or(0),
        task: s("task"),
        msg: s("msg"),
        nid: v.get("nid").and_then(Value::as_u64).unwrap_or(0) as u32,
        account: s("account"),
    })
}

pub fn save(a: &Agent) {
    let _ = fs::create_dir_all(agents_dir());
    save_at(&path(&a.session), a);
}

fn save_at(p: &std::path::Path, a: &Agent) {
    let v = json!({
        "session": a.session, "ws": a.ws, "cwd": a.cwd, "kind": a.kind, "pid": a.pid,
        "state": a.state.key(), "since": a.since, "task": a.task, "msg": a.msg, "nid": a.nid,
        // профиль — для дашборда (Lua не знает, чей аккаунт); parent — бот-хозяин: дашборд рисует под ним
        "account": a.account, "profile": a.profile(),
        "parent": a.ws.as_deref().and_then(crate::reg::load).map(|w| w.parent).unwrap_or_default(),
    });
    // атомарно: tmp → rename, чтобы TUI не прочитал половину файла
    let v = crate::util::merge_keep_unknown(&crate::util::read_json_value(p), v);
    let tmp = p.with_extension("tmp");
    if fs::write(&tmp, v.to_string()).is_ok() {
        let _ = fs::rename(tmp, p);
    }
}

pub fn remove(session: &str) {
    let _ = fs::remove_file(path(session));
}

// Контекст разговора — отдельным файлом <session_id>.ctx («занято окно»), не полем в .json: его пишет
// строка статуса на каждое обновление, а .json — хук; общий файл терял бы смену статуса в гонке.
// На SessionEnd не убираем (сон пространства — тоже SessionEnd, а спящему контекст показываем):
// state::all убирает .ctx, не менявшиеся 30 дней.
fn ctx_path(session: &str) -> std::path::PathBuf {
    path(session).with_extension("ctx")
}

/// Запомнить, сколько токенов в окне контекста (из `nest statusline`); пишет только если изменилось.
pub fn set_context(session: &str, used: u64, size: u64) {
    if session.is_empty() { return; }
    let p = ctx_path(session);
    let line = format!("{used} {size}\n");
    if fs::read_to_string(&p).ok().as_deref() == Some(line.as_str()) { return; }
    let _ = fs::create_dir_all(agents_dir());
    let tmp = p.with_extension("ctx-tmp");
    if fs::write(&tmp, line).is_ok() {
        let _ = fs::rename(tmp, p);
    }
}

/// Последний известный контекст разговора: (токенов занято, размер окна).
pub fn context(session: &str) -> Option<(u64, u64)> {
    if session.is_empty() { return None; }
    let t = fs::read_to_string(ctx_path(session)).ok()?;
    let mut it = t.split_whitespace().map(|x| x.parse::<u64>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0)))
}

/// 180000 → «180K», 1200000 → «1.2M».
pub fn tokens(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
        n if n >= 1_000 => format!("{}K", (n + 500) / 1000),
        n => n.to_string(),
    }
}

/// Все живые агенты; файлы умерших (claude закрыт без SessionEnd) убираем.
pub fn all() -> Vec<Agent> {
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir(agents_dir()) else { return out };
    for e in dir.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") {
            let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() > 30 * 86400);
            if old && p.extension().and_then(|x| x.to_str()) == Some("ctx") { let _ = fs::remove_file(&p); }
            continue;
        }
        let parsed = fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        match parsed.as_ref().and_then(from_json) {
            Some(a) if a.alive() => out.push(a),
            // мёртвый или битый: убираем, но не свежий (мог быть записан прямо сейчас)
            dead => {
                let mtime = e.metadata().ok().and_then(|m| m.modified().ok());
                let fresh = mtime.and_then(|t| t.elapsed().ok()).map(|d| d.as_secs() < 5).unwrap_or(true);
                if !fresh {
                    let _ = fs::remove_file(&p);
                    // агент бота пропал без SessionEnd — упал. Файлы с прошлой загрузки не в счёт:
                    // после перезагрузки «упали» бы все разом
                    let this_boot = mtime.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() >= boot_time()).unwrap_or(false);
                    if let (Some(a), true) = (dead, this_boot) {
                        if let Some(ws) = &a.ws { crate::watch::report(ws, "упал (процесс агента пропал)"); }
                    }
                }
            }
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.since));
    out
}

/// Время загрузки системы (btime из /proc/stat).
fn boot_time() -> u64 {
    crate::procinfo::boot_time().unwrap_or(0)
}

/// Убрать файлы агентов пространства сразу (усыпили или удалили): иначе до смерти процесса он
/// висел бы в списке «обычным терминалом».
pub fn forget_ws(ws: &str) {
    let Ok(dir) = fs::read_dir(agents_dir()) else { return };
    for e in dir.flatten() {
        let p = e.path();
        let parsed = fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        if parsed.as_ref().and_then(|v| v.get("ws")).and_then(Value::as_str) == Some(ws) {
            let _ = fs::remove_file(&p);
        }
    }
}

pub fn touch(a: &mut Agent, st: St) {
    if a.state != st {
        a.since = now();
    }
    a.state = st;
}

#[cfg(test)]
mod tests {
    #[test]
    fn save_keeps_unknown() {
        let d = std::env::temp_dir().join(format!("nest-state-keep-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("s.json");
        std::fs::write(&p, r#"{"session":"s","future":1}"#).unwrap();
        let a = super::Agent { session: "s".into(), ws: None, cwd: "/x".into(), kind: "claude".into(), pid: 0,
            state: super::St::Idle, since: 0, task: "t".into(), msg: String::new(), nid: 0, account: String::new() };
        super::save_at(&p, &a);
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["future"], 1);
        assert_eq!(v["cwd"], "/x");
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn tokens_short() {
        assert_eq!(super::tokens(180_400), "180K");
        assert_eq!(super::tokens(1_000_000), "1M");
        assert_eq!(super::tokens(1_250_000), "1.2M");
        assert_eq!(super::tokens(999), "999");
    }
}
