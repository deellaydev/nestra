// `nest hook [claude|codex] [--account <имя>]` — вызывается агентом на события: Claude Code (хуки в
// settings.json аккаунта, стандартный — ~/.claude) или Codex (hooks.json аккаунта, стандартный — ~/.codex). У обоих одинаковые имена событий
// и поля (session_id, cwd, prompt, tool_name, last_assistant_message).
// Наблюдает: всегда выходит с кодом 0 и ничего не печатает в stdout — так хук не может ни
// заблокировать, ни изменить работу агента. ОДНО исключение: UserPromptSubmit у бота, для которого
// накопились строки «[nest] воркер …» (окно было открыто, печатать в него нельзя, см. watch.rs) —
// тогда в stdout JSON {"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
// "additionalContext": "…"}}: агент получает их вместе с сообщением владельца (Claude и Codex).
// Событие → состояние:
//   SessionStart → свободен · UserPromptSubmit → работает · PermissionRequest → ждёт тебя
//   PostToolUse → работает (разрешили, продолжил) · Stop → готово · StopFailure (ошибка API) → готово с
//   ошибкой, а лимит подписки — запись «лимит исчерпан» в «Нужно тебе» · SessionEnd → файл удалён
//   Notification: permission_prompt (не ответил ~6 с) / вопрос → уведомление
use crate::reg;
use crate::state::{self, Agent, St};
use crate::util::{clip, fire, now};
use crate::tmux;
use serde_json::Value;
use std::io::Read;

/// Ближайший предок с именем процесса агента — по нему потом проверяем, жив ли агент.
fn agent_pid(proc_name: &str) -> u32 {
    // через службу nest (изолированный агент, iso.rs) хук выполняет она — родитель клиента в NEST_PEER_PPID
    let mut pid = std::env::var("NEST_PEER_PPID").ok().and_then(|p| p.parse().ok())
        .unwrap_or_else(std::os::unix::process::parent_id);
    for _ in 0..6 {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if comm.trim() == proc_name {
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

/// Вложенный агент: у процесса агента есть предок — тоже агент (claude/codex). Так выглядят `claude -p`,
/// тесты, воркеры без nest, запущенные самим агентом пространства: они наследуют NEST_WS (а TMUX_PANE —
/// тоже), и их SessionStart/Stop/SessionEnd выдавали себя за агента пространства (бот получал «воркер
/// закрылся», хотя тот жив). Главная сессия пространства запущена оболочкой tmux — агентов над ней нет.
fn nested(pid: u32) -> bool {
    let mut p = pid;
    for _ in 0..64 {
        let stat = std::fs::read_to_string(format!("/proc/{p}/stat")).unwrap_or_default();
        let ppid: u32 = stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok()).unwrap_or(0);
        if ppid <= 1 {
            return false;
        }
        let comm = std::fs::read_to_string(format!("/proc/{ppid}/comm")).unwrap_or_default();
        if matches!(comm.trim(), "claude" | "codex") {
            return true;
        }
        p = ppid;
    }
    false
}

/// Уведомление; важное («ждёт тебя») запоминаем по номеру, чтобы потом закрыть самим:
/// critical в dunst сам не исчезает и висел бы, даже когда ответ уже дан.
fn notify(a: &mut Agent, title: &str, body: &str, urgent: bool) {
    let tag = format!("string:x-dunst-stack-tag:nest-{}", a.session);
    let t = format!("{} ({}): {title}", a.name(), a.profile());
    // body — текст агента: цитатой и коротко (elicitation_dialog раньше уходил целиком)
    let body = &format!("агент: {}", crate::util::quote(body, 300));
    if !urgent {
        fire("notify-send", &["-a", "nest", "-i", "utilities-terminal", "-u", "normal", "-h", &tag, &t, body]);
        return;
    }
    let Some(mut c) = crate::util::notify_cmd(&["-p", "-a", "nest", "-i", "utilities-terminal", "-u", "critical", "-h", &tag, &t, body]) else { return };
    let out = c.stderr(std::process::Stdio::null()).output();
    if let Some(id) = out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok()) {
        a.nid = id;
    }
}

/// Ожидание снято (разрешили, ответили, агент продолжил) — убрать его уведомление.
pub(crate) fn close_notice(a: &mut Agent) {
    if a.nid > 0 {
        let id = format!("uint32:{}", a.nid);
        fire("dbus-send", &["--session", "--type=method_call", "--dest=org.freedesktop.Notifications",
            "/org/freedesktop/Notifications", "org.freedesktop.Notifications.CloseNotification", &id]);
        a.nid = 0;
    }
}

/// account — чей хук: в settings.json каждого аккаунта своя команда `nest hook <агент> --account <имя>`
/// (у стандартных ~/.claude и ~/.codex — без него).
pub fn run(kind_arg: &str, account: &str) {
    let kind = crate::agents::Kind::parse(kind_arg);
    let account = if account.is_empty() { crate::profile::default_for(&kind.key()).to_string() } else { account.to_string() };
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let Ok(v) = serde_json::from_str::<Value>(&input) else { return };
    // путевые поля от агента изолированного профиля (команда от службы) — только внутри его дома
    // (служба их уже почистила; здесь — на случай обхода): по ним nest владельца читает файлы
    let s = |k: &str| {
        let x = v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        if k == "cwd" || k.ends_with("_path") { crate::iso::own_path(x) } else { x }
    };
    let project_env = || crate::iso::own_path(std::env::var("CLAUDE_PROJECT_DIR").unwrap_or_default());
    let forced = crate::iso::forced();
    let own_ws = |w: &str| forced.as_ref().is_none_or(|f| crate::reg::load(w).is_some_and(|r| &r.profile_name() == f));
    let session = s("session_id");
    if session.is_empty() {
        return;
    }
    let event = s("hook_event_name");
    let transcript = s("transcript_path");
    let claude = kind == crate::agents::Kind::Claude;
    // Фоновый воркер Claude (/background): потомок демона Claude, не tmux. NEST_WS у него нет или чужой
    // (унаследован демоном от того, кто его запустил) — пространство узнаём по цепочке continued-in
    // (chain.rs): его разговор — продолжение разговора пространства под новым id.
    let bg = claude && std::env::var("CLAUDE_CODE_SESSION_KIND").map(|k| k == "bg").unwrap_or(false);
    let mut env_ws = std::env::var("NEST_WS").ok().filter(|w| !w.is_empty());
    // NEST_WS унаследован вложенным агентом (его запустил агент пространства) — это не агент
    // пространства: молча пропускаем все его события (и в stdout ничего)
    let mut skip = false;
    if bg {
        env_ws = None;
    } else if env_ws.is_some() {
        let me = agent_pid(kind.proc_name().unwrap_or("claude"));
        if me > 0 && nested(me) {
            env_ws = None;
            skip = true;
        }
    }
    if claude && env_ws.is_none() && (bg || skip) {
        // уже знаем (первое событие записало) — из файла состояния; иначе — по цепочке
        env_ws = match state::load(&session) {
            Some(a) => a.ws,
            None => crate::chain::owner(&transcript, &session),
        };
        env_ws = env_ws.filter(|w| own_ws(w)); // по цепочке — только пространство своего профиля
        if env_ws.is_some() { skip = false; }
    }
    if skip {
        return;
    }
    if event == "SessionEnd" {
        if let Some(mut old) = state::load(&session) {
            close_notice(&mut old);
            // агент закрылся сам (/exit). Если его усыпили или удалили из nest — файла уже нет
            // (ws::sleep/forget убирают его сразу и сами сообщают боту)
            if let Some(ws) = &old.ws { crate::watch::report(ws, "закрылся"); }
        }
        state::remove(&session);
        // пространство с worktree, ветка влита — убрать (gc сам проверит, что агент правда закрыт, а не /clear)
        if let Some(ws) = &env_ws { crate::gc::spawn(ws); }
        bar_refresh();
        return;
    }

    let known = state::load(&session);
    // чужой агент (сессия другого профиля) — не трогаем: служба такое не пропускает, это защита в глубину
    if let (Some(f), Some(k)) = (&forced, &known) {
        if &k.profile() != f { return; }
    }
    // пространство только что усыпили/удалили (ws::sleep/forget убрали файл), а агент ещё успел
    // прислать событие — не возрождаем его: иначе висел бы в списке «обычным терминалом»
    // (фоновый воркер живёт и без tmux-сессии пространства — у него не проверяем)
    if known.is_none() && event != "SessionStart" && !bg {
        if let Some(ws) = &env_ws {
            if !tmux::exists(ws) { return; }
        }
    }
    let mut a = known.unwrap_or_else(|| Agent {
        session: session.clone(),
        ws: env_ws.clone(),
        // корень проекта, где запущена сессия (cwd меняется, когда агент ходит по папкам)
        cwd: Some(project_env()).filter(|d| !d.is_empty()).unwrap_or_else(|| s("cwd")),
        kind: kind.key(),
        pid: 0,
        state: St::Idle,
        since: now(),
        task: String::new(),
        msg: String::new(),
        nid: 0,
        account: account.clone(),
    });
    a.account = account.clone();
    // Папка проекта — та, где лежит история разговора (её ищет claude --resume). Рабочая папка
    // сессии может уйти в подпапку, поэтому сверяем с каталогом истории:
    // ~/.claude/projects/<путь, где всё кроме букв и цифр заменено на «-»>/<id>.jsonl
    // У Codex история лежит иначе (~/.codex/sessions), продолжение — по id из любой папки.
    if kind == crate::agents::Kind::Claude {
        let start = Some(project_env()).filter(|d| !d.is_empty()).unwrap_or_else(|| s("cwd"));
        a.cwd = project_dir(&s("transcript_path"), &start).unwrap_or(start);
    }
    if a.pid == 0 || !a.alive() {
        a.pid = agent_pid(kind.proc_name().unwrap_or("claude"));
    }
    let before = a.state;

    match event.as_str() {
        "SessionStart" => state::touch(&mut a, St::Idle),
        "UserPromptSubmit" => {
            // служебные вставки Claude (фоновая задача закончилась и т.п.) — не сообщение владельца
            if !is_service(&s("prompt")) {
                a.task = clip(&s("prompt"), 300);
            }
            a.msg.clear();
            state::touch(&mut a, St::Working);
        }
        "PermissionRequest" => {
            let tool = s("tool_name");
            a.msg = if tool == "AskUserQuestion" {
                // агент задаёт вопрос с вариантами — это не разрешение, а ожидание ответа
                let q = v.pointer("/tool_input/questions/0/question").and_then(Value::as_str).unwrap_or("");
                clip(&format!("вопрос: {q}"), 300)
            } else {
                let detail = v.get("tool_input").map(describe).unwrap_or_default();
                clip(&format!("разрешить {tool}{detail}?"), 300)
            };
            state::touch(&mut a, St::Waiting);
            a.since = now(); // новый запрос — свежий, даже если прошлый «ждёт тебя» залип (dialog::unstick)
            // У Codex нет «отложенного» уведомления (как Notification у Claude через ~6 с) —
            // сообщаем сразу, но только если окно агента сейчас не открыто
            if kind == crate::agents::Kind::Codex && !a.ws.as_deref().map(tmux::attached).unwrap_or(false) {
                let m = a.msg.clone();
                notify(&mut a, "ждёт разрешения", &m, true);
            }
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
                "permission_prompt" => {
                    let m = a.msg.clone();
                    let title = if m.starts_with("вопрос") { "ждёт ответа" } else { "ждёт разрешения" };
                    notify(&mut a, title, &m, true);
                }
                "elicitation_dialog" | "agent_needs_input" => {
                    a.msg = clip(&msg, 300);
                    state::touch(&mut a, St::Waiting);
                    notify(&mut a, "ждёт ответа", &msg, true);
                }
                _ => {}
            }
        }
        "Stop" => {
            // лимиты подписки Codex — из его истории (у Claude — через строку статуса)
            if kind == crate::agents::Kind::Codex {
                crate::limits::from_codex_transcript(&s("transcript_path"), &account);
            }
            a.msg = clip(&s("last_assistant_message"), 600);
            state::touch(&mut a, St::Done);
            if kind == crate::agents::Kind::Codex {
                if let Some(w) = crate::limits::exhausted(&account) {
                    crate::limits::alert(&account, a.ws.as_deref(), &format!("{} {:.0}%", w.name, w.used));
                } else {
                    crate::limits::warn(&account, a.ws.as_deref());
                }
            }
            // агент в фоне (окно закрыто) — сообщить, что готово
            if let Some(ws) = &a.ws {
                if !tmux::attached(ws) {
                    let m = clip(&a.msg, 200);
                    notify(&mut a, "готово", &m, false);
                }
            }
        }
        // Claude: ход оборвала ошибка API (вместо Stop). error = rate_limit, overloaded, authentication_failed…
        // Лимит подписки — rate_limit с текстом «You've hit your … limit» (просто 429 от перегрузки — не он)
        "StopFailure" => {
            let err = s("error");
            let text = s("last_assistant_message");
            a.msg = clip(&format!("ошибка: {err} — {text}"), 600);
            state::touch(&mut a, St::Done);
            if err == "rate_limit" && text.contains("hit your") && !text.contains("spend limit") {
                crate::limits::alert(&account, a.ws.as_deref(), &clip(&text, 120));
            }
        }
        _ => return,
    }
    if before == St::Waiting && a.state != St::Waiting {
        close_notice(&mut a);
    }
    state::save(&a);
    if let Some(ws) = &a.ws {
        let task = (event == "UserPromptSubmit" && !is_service(&s("prompt"))).then_some(a.task.as_str());
        reg::note(ws, &session, task, if claude { &transcript } else { "" });
        // единственный случай, когда хук пишет в stdout: строки от воркеров, накопленные, пока окно
        // бота было открыто, — вместе с этим сообщением владельца
        if event == "UserPromptSubmit" {
            if let Some(ctx) = crate::watch::take(ws) {
                let out = serde_json::json!({ "hookSpecificOutput": {
                    "hookEventName": "UserPromptSubmit", "additionalContext": ctx } });
                println!("{out}");
            }
        }
    }
    if a.state != before {
        bar_refresh();
        // бот следит за своими агентами — только смена статуса, не каждое событие
        if let Some(ws) = &a.ws {
            if let Some(what) = crate::watch::describe(ws, a.state, &a.msg) {
                crate::watch::report(ws, &what);
            }
            crate::mobile::on_state(ws, a.state); // телефон: «ждёт тебя» / «готово» (без текста)
        }
    }
    // агент свободен — отдать ему то, что накопилось (от воркеров, nest send), пока окно было открыто
    if matches!(a.state, St::Idle | St::Done) {
        if let Some(ws) = &a.ws { crate::watch::flush(ws); crate::ws::spawn_pending(ws); }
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
pub(crate) fn describe(input: &Value) -> String {
    for k in ["command", "file_path", "path", "url", "pattern"] {
        if let Some(x) = input.get(k).and_then(Value::as_str) {
            return format!(": {}", clip(x, 120));
        }
    }
    String::new()
}

/// Обновить модуль nest на панели (polybar ipc) и значки рабочих столов (autodash слушает
/// i3-событие tick «nest»), без опроса.
pub fn bar_refresh() {
    fire("polybar-msg", &["action", "#nest.hook.0"]);
    crate::util::i3_tick("nest");
}

/// Промпт — служебная вставка Claude Code, а не текст владельца.
pub(crate) fn is_service(prompt: &str) -> bool {
    const TAGS: [&str; 6] = ["task-notification", "system-reminder", "local-command-stdout",
        "local-command-caveat", "command-name", "bash-stdout"];
    prompt.trim_start().strip_prefix('<').is_some_and(|r| TAGS.iter().any(|t| r.starts_with(t)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn service_prompts() {
        assert!(super::is_service("<task-notification> <task-id>x</task-id>"));
        assert!(super::is_service("  \n<system-reminder>…"));
        assert!(!super::is_service("сделай <b>это</b>"));
        assert!(!super::is_service("<div> в html поправь"));
    }
}
