// nest — агенты и рабочие пространства DelyOS: экран в терминале поверх tmux и Claude Code.
// Ничего не держит в памяти: экран работает, пока открыт; статусы пишут хуки Claude Code.
//   nest                         — экран (Win+O)
//   nest new <имя> [папка] [--wt] [-- задача]  — новое пространство
//   nest open|wake|sleep|kill <имя> · nest ls
//   nest setup [--remove]        — подключить/убрать хуки в ~/.claude/settings.json
//   nest hook                    — вызывается Claude Code (не вручную)
//   nest bar                     — строка для polybar
mod agents;
mod bots;
mod inbox;
mod limits;
mod history;
mod hook;
mod reg;
mod review;
mod state;
mod tmux;
mod tui;
mod util;
mod ws;

use serde_json::{json, Value};
use state::St;
use util::{age, clip, home, Colors};

// Codex: те же имена событий, но без Notification (уведомление о разрешении шлём сами)
const CODEX_EVENTS: [&str; 6] =
    ["SessionStart", "UserPromptSubmit", "PermissionRequest", "PostToolUse", "Stop", "SessionEnd"];
const HOOK_EVENTS: [&str; 7] =
    ["SessionStart", "UserPromptSubmit", "PermissionRequest", "PostToolUse", "Notification", "Stop", "SessionEnd"];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let code = match a.as_slice() {
        [] => match tui::run() {
            Ok(()) => 0,
            Err(e) => { eprintln!("nest: {e}"); 1 }
        },
        ["hook"] => { hook::run("claude"); 0 }
        ["hook", kind] => { hook::run(kind); 0 }
        ["bar"] => { bar(); 0 }
        ["ls"] => { ls(); 0 }
        ["setup"] => setup(false),
        ["setup", "--remove"] => setup(true),
        ["open", name] => {
            if tmux::exists(name) || reg::load(name).is_some() { ws::open(name); 0 }
            else { eprintln!("nest: нет пространства «{name}»"); 1 }
        }
        ["wake", name] => match ws::wake(name) { Ok(()) => 0, Err(e) => { eprintln!("nest: {e}"); 1 } },
        ["sleep", name] => { ws::sleep(name); hook::bar_refresh(); 0 }
        ["kill", name] => { ws::forget(name); hook::bar_refresh(); 0 }
        ["new", name, rest @ ..] => new(name, rest),
        ["toggle"] => { toggle(); 0 }
        ["statusline"] => { limits::statusline(); 0 }
        ["quick", rest @ ..] => quick(rest),
        ["send", name, text @ ..] if !text.is_empty() => send(name, &text.join(" ")),
        ["wait", name] => wait(name, 3600),
        ["wait", name, "--timeout", t] => wait(name, t.parse().unwrap_or(3600)),
        ["last", name] => last(name),
        // боты
        ["bot", "new", name] => bot_new(name, "claude"),
        ["bot", "new", name, "--agent", a] => bot_new(name, a),
        ["bot", "every", bot, when, task @ ..] if !task.is_empty() => match bots::every(bot, when, &task.join(" ")) {
            Ok(m) => { println!("{m}"); 0 }
            Err(e) => { eprintln!("nest: {e}"); 1 }
        },
        ["bot", "jobs", bot] => {
            let j = bots::jobs(bot);
            if j.is_empty() { println!("у «{bot}» нет задач по расписанию"); }
            for (n, spec, task) in j { println!("{n}. {spec} — {task}"); }
            0
        }
        ["bot", "off", bot, n] => match n.parse().map_err(|_| "номер задачи — число".to_string()).and_then(|n| bots::off(bot, n)) {
            Ok(()) => { println!("задача {n} бота «{bot}» убрана"); 0 }
            Err(e) => { eprintln!("nest: {e}"); 1 }
        },
        ["bot", "list"] | ["bots"] => {
            for w in reg::all().into_iter().filter(|w| w.bot) {
                println!("{:<16} {:<8} задач: {}  {}", w.name, agents::Kind::parse(&w.agent).title(), bots::jobs(&w.name).len(), w.dir);
            }
            0
        }
        ["run", bot, job @ ..] if !job.is_empty() => match bots::run(bot, &job.join(" ")) {
            Ok(()) => 0,
            Err(e) => { eprintln!("nest: {e}"); 1 }
        },
        ["inbox"] => {
            for i in inbox::all() { println!("[{}] {} · {}
{}
", age(i.ts), i.bot, i.task, i.text); }
            0
        }
        ["help"] | ["-h"] | ["--help"] => { help(); 0 }
        _ => { help(); 2 }
    };
    std::process::exit(code);
}

fn help() {
    println!("nest — агенты и рабочие пространства (tmux + Claude Code)

  nest                              экран: список, превью, управление
  nest toggle                       Win+O: показать экран / спрятать, если он уже в фокусе
  nest quick [--agent codex] [папка] Win+C: агент сразу пространством nest, имя по времени
  nest new <имя> [папка] [--wt] [--agent claude|codex|«команда»] [-- задача]
                                    новое пространство: агент в tmux-сессии (по умолчанию Claude);
                                    --wt — в отдельном git worktree (ветка nest/<имя>)
  nest open <имя>                   окно пространства (спящее — поднять и продолжить разговор)
  nest wake <имя>                   поднять спящее в фоне, не открывая окно
  nest sleep <имя>                  усыпить: агент закрыт, память свободна, разговор сохранён
  nest kill <имя>                   удалить из списка (папка и worktree остаются)
  nest ls                           список и статусы
  nest setup [--remove]             подключить/убрать хуки статуса (Claude и Codex)

оркестрация (агент может раздавать задачи другим агентам):
  nest send <имя> <текст>           написать агенту пространства (как будто набрал в его окне)
  nest wait <имя> [--timeout сек]   дождаться, пока он закончит ход, и вывести его ответ;
                                    код 0 — готово, 2 — ждёт разрешения/ответа, 1 — таймаут
  nest last <имя>                   последний ответ агента

боты (папка ~/bots/<имя>: роль SOUL.md, память MEMORY.md, журнал, расписание):
  nest bot new <имя> [--agent codex]      новый бот; в первом разговоре он спросит, чем заниматься
  nest bot every <бот> «когда» <задача>   по расписанию: «будни 09:00», «ежедневно 21:00», «каждый час»
  nest bot jobs <бот> · nest bot off <бот> <номер> · nest bot list
  nest run <бот> <номер|задача>            запустить сейчас без окна (ответ — в журнал и «Нужно тебе»)
  nest inbox                               сообщения ботов («Нужно тебе»)");
}

/// Win+C: агент сразу как пространство nest (переживёт перезагрузку, есть история и ревью).
/// Имя — по времени: claude-0312-1650; переименовать — `r` в экране.
///   nest quick [--agent codex] [папка]   (папка по умолчанию ~/projects)
fn quick(rest: &[&str]) -> i32 {
    let mut agent = "claude".to_string();
    let mut dir = "~/projects".to_string();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--agent" && i + 1 < rest.len() { agent = rest[i + 1].to_string(); i += 1; } else { dir = rest[i].to_string(); }
        i += 1;
    }
    let kind = agents::Kind::parse(&agent);
    let stamp = String::from_utf8_lossy(&std::process::Command::new("date").arg("+%d%m-%H%M").output()
        .map(|o| o.stdout).unwrap_or_default()).trim().to_string();
    let base = format!("{}-{stamp}", kind.title().to_lowercase());
    let mut name = base.clone();
    let mut n = 2;
    while tmux::exists(&name) || reg::load(&name).is_some() {
        name = format!("{base}-{n}");
        n += 1;
    }
    match ws::create(&name, &dir, false, "", &kind) {
        Ok(_) => { ws::open(&name); 0 }
        Err(e) => { util::fire("notify-send", &["-a", "nest", "nest", &e]); eprintln!("nest: {e}"); 1 }
    }
}

fn bot_new(name: &str, agent: &str) -> i32 {
    match bots::create(name, &agents::Kind::parse(agent)) {
        Ok(dir) => { println!("бот «{name}» создан: {}\nпоговорить: nest open {name}", dir.display()); 0 }
        Err(e) => { eprintln!("nest: {e}"); 1 }
    }
}

fn agent_of(name: &str) -> Option<state::Agent> {
    state::all().into_iter().find(|a| a.ws.as_deref() == Some(name))
}

fn send(name: &str, text: &str) -> i32 {
    if !tmux::exists(name) {
        eprintln!("nest: пространство «{name}» не запущено (nest wake {name})");
        return 1;
    }
    tmux::send(name, text);
    0
}

/// Ждать конца хода: «готово» с отметкой времени позже начала ожидания (старое «готово» не считаем).
fn wait(name: &str, timeout: u64) -> i32 {
    if !tmux::exists(name) {
        eprintln!("nest: пространство «{name}» не запущено");
        return 1;
    }
    let start = util::now();
    loop {
        if let Some(a) = agent_of(name) {
            match a.state {
                St::Done if a.since >= start => { println!("{}", a.msg); return 0; }
                St::Waiting => { println!("ждёт: {}", a.msg); return 2; }
                _ => {}
            }
        }
        if util::now().saturating_sub(start) >= timeout {
            eprintln!("nest: «{name}» не закончил за {timeout} с");
            return 1;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

fn last(name: &str) -> i32 {
    match agent_of(name) {
        Some(a) => { println!("{}", a.msg); 0 }
        None => { eprintln!("nest: у «{name}» нет данных об агенте"); 1 }
    }
}

/// Win+O: экран nest в фокусе — спрятать (закрыть, он открывается мгновенно);
/// открыт, но не в фокусе — перейти к нему; нет — открыть.
fn toggle() {
    let tree = std::process::Command::new("i3-msg").args(["-t", "get_tree"]).output()
        .ok().and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok());
    // (есть окно nest, оно в фокусе)
    fn find(n: &Value) -> Option<bool> {
        if n["window_properties"]["class"].as_str() == Some("nest") {
            return Some(n["focused"].as_bool().unwrap_or(false));
        }
        for key in ["nodes", "floating_nodes"] {
            for c in n[key].as_array().into_iter().flatten() {
                if let Some(r) = find(c) {
                    return Some(r);
                }
            }
        }
        None
    }
    let i3 = |cmd: &str| { let _ = std::process::Command::new("i3-msg").args(["-q", cmd]).status(); };
    match tree.as_ref().and_then(find) {
        Some(true) => i3("[class=\"^nest$\"] kill"),
        Some(false) => i3("[class=\"^nest$\"] focus"),
        None => util::fire("setsid", &["-f", "alacritty", "--class", "nest", "--title", "nest", "-e", "nest"]),
    }
}

fn new(name: &str, rest: &[&str]) -> i32 {
    let mut dir = "~/projects".to_string();
    let mut wt = false;
    let mut prompt = String::new();
    let mut agent = "claude".to_string();
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            "--wt" | "--worktree" => wt = true,
            "--agent" if i + 1 < rest.len() => { agent = rest[i + 1].to_string(); i += 1; }
            "--" => { prompt = rest[i + 1..].join(" "); break; }
            d => dir = d.to_string(),
        }
        i += 1;
    }
    match ws::create(name, &dir, wt, &prompt, &agents::Kind::parse(&agent)) {
        Ok(path) => { println!("«{name}» создано: {path}\nоткрыть: nest open {name}"); 0 }
        Err(e) => { eprintln!("nest: {e}"); 1 }
    }
}

fn ls() {
    let sessions = tmux::sessions();
    let agents = state::all();
    for s in &sessions {
        let a = agents.iter().find(|a| a.ws.as_deref() == Some(s.name.as_str()));
        let st = a.map(|a| a.state.label()).unwrap_or("оболочка");
        let since = a.map(|a| a.since).unwrap_or(s.created);
        println!("{:<20} {:<10} {:>4}  {}", s.name, st, age(since), clip(&s.path, 60));
    }
    for w in reg::all().iter().filter(|w| !sessions.iter().any(|s| s.name == w.name)) {
        println!("{:<20} {:<10} {:>4}  {}", w.name, "спит", age(w.touched.max(w.created)), clip(&w.dir, 60));
    }
    for a in agents.iter().filter(|a| a.ws.as_ref().map(|w| !sessions.iter().any(|s| &s.name == w)).unwrap_or(true)) {
        println!("{:<20} {:<10} {:>4}  {} (обычный терминал)", clip(&a.name(), 20), a.state.label(), age(a.since), clip(&a.cwd, 60));
    }
}

/// Для polybar: «⌨ 2  ✋ 1» — сколько агентов работает и сколько ждут тебя; пусто, если никого.
fn bar() {
    let agents = state::all();
    let working = agents.iter().filter(|a| a.state == St::Working).count();
    let waiting = agents.iter().filter(|a| a.state == St::Waiting).count();
    let notes = inbox::all().len();
    if agents.is_empty() && notes == 0 {
        println!();
        return;
    }
    let c = Colors::load();
    let mut out = format!("%{{F{}}}\u{f120}%{{F-}} {}", c.hex("accent"), agents.len());
    if working > 0 {
        out.push_str(&format!("  %{{F{}}}\u{f110}%{{F-}} {working}", c.hex("accent")));
    }
    if waiting > 0 {
        out.push_str(&format!("  %{{F{}}}\u{f256} {waiting}%{{F-}}", c.hex("yellow")));
    }
    if notes > 0 {
        // конверт — сообщения ботов в «Нужно тебе»
        out.push_str(&format!("  %{{F{}}}\u{f0e0} {notes}%{{F-}}", c.hex("yellow")));
    }
    println!("{}", out.trim_start());
}

/// Хуки статуса в ~/.claude/settings.json. Наши записи узнаём по «nest hook» в команде;
/// повторный запуск заменяет их (путь мог поменяться), чужие хуки не трогает.
fn setup(remove: bool) -> i32 {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "nest".into());
    let mut code = setup_file(&home().join(".claude/settings.json"), &HOOK_EVENTS, &format!("{exe} hook"), 5, remove);
    claude_statusline(&exe, remove);
    // Codex: только если он установлен (иначе не создаём ~/.codex). При первом запуске Codex
    // сам попросит просмотреть и одобрить новые хуки — это его защита, обходить её не будем.
    let codex_home = home().join(".codex");
    let codex_bin = std::env::var("PATH").unwrap_or_default().split(':')
        .any(|d| std::path::Path::new(d).join("codex").is_file());
    if codex_bin || codex_home.is_dir() {
        // 3 с: больше Codex не даёт для SessionEnd и предупреждает при каждом запуске
        code |= setup_file(&codex_home.join("hooks.json"), &CODEX_EVENTS, &format!("{exe} hook codex"), 3, remove);
    }
    code
}

/// Строка статуса Claude Code = `nest statusline`: только через неё Claude отдаёт лимиты подписки
/// (5 часов / неделя). Свою строку статуса владельца не трогаем — ставим, только если её нет
/// или она уже наша (тогда обновляем путь); `--remove` убирает только нашу.
fn claude_statusline(exe: &str, remove: bool) {
    let path = home().join(".claude/settings.json");
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let Ok(mut v) = serde_json::from_str::<Value>(&text) else { return };
    let ours = v["statusLine"]["command"].as_str().map(|c| c.contains("nest statusline")).unwrap_or(false);
    let free = v.get("statusLine").map(Value::is_null).unwrap_or(true);
    if remove {
        if ours { if let Some(o) = v.as_object_mut() { o.remove("statusLine"); } } else { return; }
    } else if ours || free {
        v["statusLine"] = json!({ "type": "command", "command": format!("{exe} statusline"), "padding": 0 });
    } else {
        println!("у Claude уже своя строка статуса — лимиты Claude на дашборде не появятся (её не трогаю)");
        return;
    }
    let _ = std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n");
}

/// Хуки nest в одном файле настроек агента (у Claude и Codex формат одинаковый:
/// {"hooks": {"Событие": [{"hooks": [{"type": "command", "command": …}]}]}}).
/// Наши записи узнаём по «nest hook» в команде; повторный запуск заменяет их, чужие не трогает.
fn setup_file(path: &std::path::Path, events: &[&str], command: &str, timeout: u32, remove: bool) -> i32 {
    let text = std::fs::read_to_string(path).unwrap_or_else(|_| "{}".into());
    let mut v: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => { eprintln!("nest: {} не разобрать ({e}) — ничего не меняю", path.display()); return 1; }
    };
    let backup = path.with_extension("json.nest-bak");
    if path.exists() && !backup.exists() {
        let _ = std::fs::write(&backup, &text);
    }
    let ours = |g: &Value| g["hooks"].as_array().map(|hs| hs.iter().any(|h| {
        h["command"].as_str().map(|c| c.contains("nest hook")).unwrap_or(false)
    })).unwrap_or(false);

    if !v.is_object() { v = json!({}); }
    if !v["hooks"].is_object() { v["hooks"] = json!({}); }
    for ev in events {
        let mut groups: Vec<Value> = v["hooks"][*ev].as_array().cloned().unwrap_or_default();
        groups.retain(|g| !ours(g));
        if !remove {
            groups.push(json!({ "hooks": [{ "type": "command", "command": command, "timeout": timeout }] }));
        }
        if groups.is_empty() {
            if let Some(h) = v["hooks"].as_object_mut() { h.remove(*ev); }
        } else {
            v["hooks"][*ev] = Value::Array(groups);
        }
    }
    if v["hooks"].as_object().map(|h| h.is_empty()).unwrap_or(false) {
        if let Some(o) = v.as_object_mut() { o.remove("hooks"); }
    }
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    match std::fs::write(path, serde_json::to_string_pretty(&v).unwrap() + "\n") {
        Ok(()) => {
            println!("{} хуки nest: {}", if remove { "убраны" } else { "подключены" }, path.display());
            0
        }
        Err(e) => { eprintln!("nest: {e}"); 1 }
    }
}
