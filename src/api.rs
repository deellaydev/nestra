// nest api — команды для приложения на телефоне (mobile/android): одна команда = один SSH exec, ответ — JSON.
// Телефон ходит по Tailscale SSH прямо на машину от имени владельца; сервера на машине нет (docs/mobile-app.md).
//   nest api agents                    {"host","ts","agents":[…как /api/agents PWA]}
//   nest api chat <ws> [--since M]     хвост транскрипта: {"messages","m"} | {"same":true,"m"} (M — прошлое "m")
//   nest api screen <ws> [--ansi]      экран агента: {"text","w","h","st"} (--ansi — с цветами SGR)
//   nest api keys <ws> <клавиша>…      только белый список KEYS (кнопки окна)
//   nest api text <ws> -               текст из stdin буквально, без Enter (в «ждёт тебя» — отказ)
//   nest api send <ws> -               сообщение из stdin + Enter, как «→ агенту» (ждёт тебя — отложит)
//   nest api wake|sleep <ws>
//   nest api watch                     поток JSON-строк: hello, agents (снимок), st (смена статуса), ping
// Ошибка: {"ok":false,"error":…} и код 1. Текст пользователя — только через stdin: в командной строке ssh его нет.
use crate::{boards, reg, tmux, util, ws};
use serde_json::{json, Value};
use std::io::{Read, Write};

/// Клавиши окна: имя в приложении → имя tmux. Больше ничего в PTY агента «кнопками» не уходит.
const KEYS: [(&str, &str); 22] = [
    ("Enter", "Enter"), ("Esc", "Escape"), ("Up", "Up"), ("Down", "Down"), ("Left", "Left"), ("Right", "Right"),
    ("Tab", "Tab"), ("BTab", "BTab"), ("BSpace", "BSpace"), ("Space", "Space"), ("C-c", "C-c"),
    ("0", "0"), ("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5"), ("6", "6"), ("7", "7"), ("8", "8"), ("9", "9"),
    ("PageUp", "PageUp"),
];
const TEXT_MAX: usize = 8000;

fn out(v: Value) -> i32 { println!("{v}"); 0 }
fn fail(e: impl Into<String>) -> i32 { println!("{}", json!({ "ok": false, "error": e.into() })); 1 }

fn ws_ok(name: &str) -> Result<reg::Ws, String> {
    if !ws::valid_name(name) { return Err("плохое имя пространства".into()); }
    reg::load(name).ok_or(format!("нет пространства «{name}»"))
}

/// В окно печатаем только живому агенту: в оболочке текст стал бы командой, своей команде (cmd:) — не пишем.
fn live_agent(w: &reg::Ws) -> Result<String, String> {
    if crate::agents::Kind::parse(&w.agent).proc_name().is_none() { return Err("своей команде (cmd:) с телефона не пишу".into()); }
    if !tmux::exists(&w.name) { return Err(format!("«{}» спит — сначала разбудить", w.name)); }
    if !boards::has_agent(&w.name) { return Err(format!("в окне «{}» нет агента (оболочка) — не печатаю", w.name)); }
    Ok(tmux::agent_pane(&w.name))
}

fn stdin_text() -> Result<String, String> {
    let mut s = String::new();
    std::io::stdin().take((TEXT_MAX * 4 + 1) as u64).read_to_string(&mut s).map_err(|_| "stdin — не UTF-8".to_string())?;
    let t = s.trim_end_matches(['\n', '\r']).to_string();
    if t.trim().is_empty() || t.chars().count() > TEXT_MAX { return Err(format!("пустое или длиннее {TEXT_MAX} символов")); }
    Ok(t)
}

fn key(k: &str) -> Option<&'static str> { KEYS.iter().find(|(a, _)| *a == k).map(|(_, b)| *b) }

fn status_of(name: &str) -> String {
    crate::mobile::agents().into_iter().find(|a| a["name"] == name).and_then(|a| a["st"].as_str().map(String::from)).unwrap_or_default()
}

fn screen(w: &reg::Ws, ansi: bool) -> Result<Value, String> {
    if !tmux::exists(&w.name) { return Err(format!("«{}» спит", w.name)); }
    let pane = tmux::agent_pane(&w.name);
    let mut a = vec!["capture-pane", "-p", "-t", &pane];
    if ansi { a.insert(2, "-e"); }
    let text = tmux::run(&a).ok_or("tmux не отдал экран")?;
    let size = tmux::run(&["display", "-p", "-t", &pane, "#{pane_width} #{pane_height}"]).unwrap_or_default();
    let mut it = size.split_whitespace().map(|x| x.parse::<u32>().unwrap_or(0));
    // ESC оставляем только у SGR (цвета): прочие последовательности телефону ни к чему
    let text = if ansi { sgr_only(&text) } else { util::safe_text(&text, true) };
    Ok(json!({ "text": text, "w": it.next().unwrap_or(0), "h": it.next().unwrap_or(0), "st": status_of(&w.name) }))
}

/// Из вывода capture-pane -e: ESC[…m оставить, остальные управляющие символы (кроме \n) — убрать.
fn sgr_only(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            match it.next() {
                Some('[') => {}
                // OSC (заголовок окна и т.п.) — до BEL или ESC \\
                Some(']') => { while let Some(d) = it.next() { if d == '\x07' || (d == '\x1b' && it.next().is_some()) { break; } } continue; }
                _ => continue,
            }
            let mut seq = String::new();
            while let Some(&d) = it.peek() {
                it.next();
                if ('\x40'..='\x7e').contains(&d) { if d == 'm' && seq.chars().all(|x| x.is_ascii_digit() || x == ';' || x == ':') { o.push_str("\x1b["); o.push_str(&seq); o.push('m'); } break; }
                seq.push(d);
            }
        } else if c == '\n' || !c.is_control() { o.push(c); }
    }
    o
}

/// Снимок статусов для watch: имя → (ключ статуса, запись агента).
fn snapshot() -> Vec<(String, String, Value)> {
    crate::mobile::agents().into_iter()
        .map(|a| (a["name"].as_str().unwrap_or("").to_string(), a["st"].as_str().unwrap_or("").to_string(), a)).collect()
}

/// Изменения статусов между снимками (новые пространства тоже; пропавшие — "gone"). «Ждёт тебя» со сменившимся
/// текстом — тоже событие: запрос другой (между снимками агент успел ответить на прошлый), телефону — новое уведомление.
fn diff(old: &[(String, String, Value)], new: &[(String, String, Value)]) -> Vec<Value> {
    let mut ev = vec![];
    for (n, st, a) in new {
        let was = old.iter().find(|(o, _, _)| o == n);
        let prev = was.map(|(_, s, _)| s.as_str());
        let other_ask = st == "waiting" && was.is_some_and(|(_, _, w)| w["msg"] != a["msg"]);
        if prev != Some(st.as_str()) || other_ask {
            ev.push(json!({ "ev": "st", "ws": n, "st": st, "prev": prev.unwrap_or(""), "ts": util::now(),
                            "label": a["label"], "title": a["title"], "bot": a["bot"], "parent": a["parent"],
                            "msg": util::clip(a["msg"].as_str().unwrap_or(""), 200) }));
        }
    }
    for (n, _, _) in old.iter().filter(|(o, _, _)| !new.iter().any(|(x, _, _)| x == o)) {
        ev.push(json!({ "ev": "st", "ws": n, "st": "gone", "ts": util::now() }));
    }
    ev
}

/// Поток для фонового соединения телефона. Опрос — только mtime папок состояния и реестра раз в секунду;
/// снимок (с tmux) — при изменении и раз в 15 с. ping раз в 25 с: телефон видит, что связь жива, а мы —
/// что телефона уже нет (запись в закрытый канал — ошибка → выход).
fn watch() -> i32 {
    let dirs = [util::state_dir().join("agents"), util::data_dir().join("workspaces")];
    let stamp = || dirs.iter().map(|d| crate::chain::mtime(d).unwrap_or(0)).collect::<Vec<_>>();
    let mut o = std::io::stdout().lock();
    let mut put = |v: Value| writeln!(o, "{v}").and_then(|_| o.flush()).is_ok();
    let mut snap = snapshot();
    let agents: Vec<Value> = snap.iter().map(|(_, _, a)| a.clone()).collect();
    if !put(json!({ "ev": "hello", "v": 1, "host": crate::remote::hostname(), "ts": util::now() })) { return 0; }
    if !put(json!({ "ev": "agents", "agents": agents })) { return 0; }
    let (mut last, mut full, mut ping) = (stamp(), util::now(), util::now());
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let now = util::now();
        let s = stamp();
        if s != last || now - full >= 15 {
            last = s;
            full = now;
            let new = snapshot();
            for e in diff(&snap, &new) { if !put(e) { return 0; } }
            snap = new;
        }
        if now - ping >= 25 {
            ping = now;
            if !put(json!({ "ev": "ping", "ts": now })) { return 0; }
        }
    }
}

pub fn cli(rest: &[&str]) -> i32 {
    let with = |name: &str, f: &dyn Fn(reg::Ws) -> Result<Value, String>| match ws_ok(name).and_then(f) {
        Ok(v) => out(v),
        Err(e) => fail(e),
    };
    match rest {
        ["agents"] => out(json!({ "host": crate::remote::hostname(), "ts": util::now(), "agents": crate::mobile::agents() })),
        ["chat", n] => with(n, &|w| crate::mobile::chat_value(&w.name, "").ok_or_default()),
        ["chat", n, "--since", m] => with(n, &|w| crate::mobile::chat_value(&w.name, m).ok_or_default()),
        ["screen", n] => with(n, &|w| screen(&w, false)),
        ["screen", n, "--ansi"] => with(n, &|w| screen(&w, true)),
        ["keys", n, keys @ ..] if !keys.is_empty() && keys.len() <= 16 => with(n, &|w| {
            let mapped: Vec<&str> = keys.iter().map(|k| key(k).ok_or(format!("клавиша «{}» не из списка", util::clip(k, 20)))).collect::<Result<_, _>>()?;
            let pane = live_agent(&w)?;
            let mut a = vec!["send-keys", "-t", &pane];
            a.extend(mapped);
            tmux::run(&a).ok_or("tmux не принял клавиши")?;
            Ok(json!({ "ok": true }))
        }),
        ["text", n, "-"] => with(n, &|w| {
            let t = stdin_text()?;
            let pane = live_agent(&w)?;
            // Enter = «да», цифра — вариант: в запросе текстом не отвечаем, только кнопками/nest answer
            if boards::waiting(&w.name) { return Err(format!("«{}» ждёт ответа на запрос — отвечай кнопками", w.name)); }
            tmux::run(&["send-keys", "-t", &pane, "-l", &util::safe_text(&t, false)]).ok_or("tmux не принял текст")?;
            Ok(json!({ "ok": true }))
        }),
        ["send", n, "-"] => with(n, &|w| {
            let t = stdin_text()?;
            if crate::agents::Kind::parse(&w.agent).proc_name().is_none() { return Err("своей команде (cmd:) с телефона не пишу".into()); }
            boards::send_to(&w.profile_name(), &w.name, &t).map(|m| json!({ "ok": true, "msg": m }))
        }),
        ["wake", n] => with(n, &|w| {
            if tmux::exists(&w.name) { return Ok(json!({ "ok": true, "msg": "уже не спит" })); }
            boards::spawn_nest(&["wake", &w.name]).map(|_| json!({ "ok": true, "msg": format!("поднимаю «{}»", w.name) }))
        }),
        ["sleep", n] => with(n, &|w| {
            ws::sleep(&w.name);
            crate::hook::bar_refresh();
            Ok(json!({ "ok": true, "msg": format!("«{}» усыплён", w.name) }))
        }),
        ["watch"] => watch(),
        _ => fail("nest api agents|chat|screen|keys|text|send|wake|sleep|watch (docs/mobile-app.md)"),
    }
}

trait OrDefault { fn ok_or_default(self) -> Result<Value, String>; }
impl OrDefault for Option<Value> {
    fn ok_or_default(self) -> Result<Value, String> { self.ok_or_else(|| "нет пространства".to_string()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_whitelist() {
        assert_eq!(key("Esc"), Some("Escape"));
        assert_eq!(key("7"), Some("7"));
        for bad in ["C-d", "q", "Enter;", "-l", "M-x", "F1", ""] { assert_eq!(key(bad), None, "{bad}"); }
    }

    #[test]
    fn sgr_kept_rest_dropped() {
        let s = "\x1b[1;38;5;208mhi\x1b[0m\x1b]0;title\x07x\x1b[2Jy\tz\n";
        assert_eq!(sgr_only(s), "\x1b[1;38;5;208mhi\x1b[0mxyz\n");
    }

    #[test]
    fn diff_reports_changes() {
        let a = |n: &str, s: &str| (n.to_string(), s.to_string(), json!({ "name": n, "st": s, "msg": "", "label": s }));
        let ev = diff(&[a("x", "working"), a("y", "idle")], &[a("x", "waiting"), a("y", "idle"), a("z", "done")]);
        let keys: Vec<String> = ev.iter().map(|e| format!("{}:{}", e["ws"].as_str().unwrap(), e["st"].as_str().unwrap())).collect();
        assert_eq!(keys, ["x:waiting", "z:done"]);
        assert_eq!(diff(&[a("q", "idle")], &[])[0]["st"], "gone");
        let w = |m: &str| ("x".to_string(), "waiting".to_string(), json!({ "name": "x", "st": "waiting", "msg": m }));
        assert_eq!(diff(&[w("Bash: ls")], &[w("Bash: rm")]).len(), 1); // другой запрос
        assert!(diff(&[w("Bash: ls")], &[w("Bash: ls")]).is_empty());
    }
}
