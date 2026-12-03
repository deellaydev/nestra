// `nest hook` — вызывается Claude Code на события (хуки в ~/.claude/settings.json).
// Только наблюдает: ничего не печатает в stdout и всегда выходит с кодом 0 —
// так хук не может ни заблокировать, ни изменить работу агента.
// Событие → состояние:
//   SessionStart → свободен · UserPromptSubmit → работает · PermissionRequest → ждёт тебя
//   PostToolUse → работает (разрешили, продолжил) · Stop → готово · SessionEnd → файл удалён
//   Notification: permission_prompt (не ответил ~6 с) / вопрос → уведомление
use crate::reg;
use crate::state::{self, Agent, St};
use crate::util::{clip, fire, now};
use crate::tmux;
use serde_json::Value;
use std::io::Read;

/// Ближайший предок с именем claude — по нему потом проверяем, жив ли агент.
fn claude_pid() -> u32 {
    let mut pid = std::os::unix::process::parent_id();
    for _ in 0..6 {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if comm.trim() == "claude" {
            return pid;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        // поля после «(comm)»: state ppid …
        let ppid = stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok()).unwrap_or(0);
        if ppid <= 1 {
            break;
        }
        pid = ppid;
    }
    0
}

fn notify(a: &Agent, title: &str, body: &str, urgent: bool) {
    let tag = format!("string:x-dunst-stack-tag:nest-{}", a.session);
    let t = format!("{}: {title}", a.name());
    fire("notify-send", &["-a", "nest", "-i", "utilities-terminal", "-u",
        if urgent { "critical" } else { "normal" }, "-h", &tag, &t, body]);
}

pub fn run() {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let Ok(v) = serde_json::from_str::<Value>(&input) else { return };
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let session = s("session_id");
    if session.is_empty() {
        return;
    }
    let event = s("hook_event_name");
    if event == "SessionEnd" {
        state::remove(&session);
        bar_refresh();
        return;
    }

    let mut a = state::load(&session).unwrap_or_else(|| Agent {
        session: session.clone(),
        ws: std::env::var("NEST_WS").ok().filter(|w| !w.is_empty()),
        // корень проекта, где запущена сессия (cwd меняется, когда агент ходит по папкам)
        cwd: std::env::var("CLAUDE_PROJECT_DIR").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| s("cwd")),
        pid: 0,
        state: St::Idle,
        since: now(),
        task: String::new(),
        msg: String::new(),
    });
    // Папка проекта — та, где лежит история разговора (её ищет claude --resume). Рабочая папка
    // сессии может уйти в подпапку, поэтому сверяем с каталогом истории:
    // ~/.claude/projects/<путь, где всё кроме букв и цифр заменено на «-»>/<id>.jsonl
    let start = std::env::var("CLAUDE_PROJECT_DIR").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| s("cwd"));
    a.cwd = project_dir(&s("transcript_path"), &start).unwrap_or(start);
    if a.pid == 0 || !a.alive() {
        a.pid = claude_pid();
    }
    let before = a.state;

    match event.as_str() {
        "SessionStart" => state::touch(&mut a, St::Idle),
        "UserPromptSubmit" => {
            a.task = clip(&s("prompt"), 300);
            a.msg.clear();
            state::touch(&mut a, St::Working);
        }
        "PermissionRequest" => {
            let tool = s("tool_name");
            let detail = v.get("tool_input").map(describe).unwrap_or_default();
            a.msg = clip(&format!("разрешить {tool}{detail}?"), 300);
            state::touch(&mut a, St::Waiting);
        }
        "PostToolUse" => {
            if a.state == St::Waiting {
                a.msg.clear(); // разрешили — вопрос снят
            }
            if a.state != St::Working {
                state::touch(&mut a, St::Working);
            }
        }
        "Notification" => {
            let kind = s("notification_type");
            let msg = s("message");
            match kind.as_str() {
                // разрешение висит без ответа ~6 с — тогда и беспокоим
                "permission_prompt" => notify(&a, "ждёт разрешения", &a.msg.clone(), true),
                "elicitation_dialog" | "agent_needs_input" => {
                    a.msg = clip(&msg, 300);
                    state::touch(&mut a, St::Waiting);
                    notify(&a, "ждёт ответа", &msg, true);
                }
                _ => {}
            }
        }
        "Stop" => {
            a.msg = clip(&s("last_assistant_message"), 600);
            state::touch(&mut a, St::Done);
            // агент в фоне (окно закрыто) — сообщить, что готово
            if let Some(ws) = &a.ws {
                if !tmux::attached(ws) {
                    notify(&a, "готово", &clip(&a.msg, 200), false);
                }
            }
        }
        _ => return,
    }
    state::save(&a);
    if let Some(ws) = &a.ws {
        let task = (event == "UserPromptSubmit").then_some(a.task.as_str());
        reg::note(ws, &session, task);
    }
    if a.state != before {
        bar_refresh();
    }
}

/// Из «текущей папки и её родителей» — та, чьё имя в кодировке Claude совпадает с каталогом истории.
fn project_dir(transcript: &str, start: &str) -> Option<String> {
    let key = std::path::Path::new(transcript).parent()?.file_name()?.to_str()?.to_string();
    let enc = |p: &str| -> String { p.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect() };
    std::path::Path::new(start).ancestors()
        .map(|p| p.to_string_lossy().into_owned())
        .find(|p| enc(p) == key)
}

/// Коротко, что именно просит инструмент: команда, файл…
fn describe(input: &Value) -> String {
    for k in ["command", "file_path", "path", "url", "pattern"] {
        if let Some(x) = input.get(k).and_then(Value::as_str) {
            return format!(": {}", clip(x, 120));
        }
    }
    String::new()
}

/// Обновить модуль nest на панели (polybar ipc), без опроса.
pub fn bar_refresh() {
    fire("polybar-msg", &["action", "#nest.hook.0"]);
}
