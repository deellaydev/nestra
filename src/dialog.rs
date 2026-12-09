// Диалог запроса в окне Claude Code (разрешение инструмента, AskUserQuestion) — по снимку панели tmux.
// Зачем: статус «ждёт тебя» ставит хук PermissionRequest, а если запрос закрыли Esc или «Нет», Claude хуков
// не шлёт — статус залипает (проверено на claude 2.1.332). Окно — единственный надёжный источник.
// Признаки сняты с настоящего Claude Code 2.1.332 этой машины (образцы — tests/dialog/*.txt).
// Отвечать — `nest answer`: только конкретная клавиша (цифра варианта / Esc) и только если отпечаток
// показанного диалога совпал с тем, что сейчас на экране.

use crate::state::{self, St};
use crate::{reg, tmux, util};
use serde_json::{json, Value};

/// Сколько нижних строк экрана смотрим (диалог Claude рисует внизу, над ним — история).
const TAIL: usize = 30;
/// Строка-подвал диалога: любое из этого в последних строках = диалог есть (консервативно).
const MARKERS: [&str; 5] = ["Esc to cancel", "Enter to confirm", "Enter to select", "Tab to amend", "Do you want to"];
/// Подвал, по которому ищем границу диалога.
const FOOTERS: [&str; 3] = ["Esc to cancel", "Enter to confirm", "Enter to select"];
/// Статус «ждёт тебя» моложе этого — диалог мог ещё не нарисоваться: не считаем залипшим.
const FRESH: u64 = 5;

pub struct Dialog {
    pub kind: &'static str, // permission | question | other
    pub text: String,
    pub options: Vec<(u32, String, String)>, // номер, подпись, пояснение
    pub multi: bool,                          // несколько вопросов (вкладки) — только в окне
    pub fp: String,
}

fn tail(screen: &str) -> Vec<&str> {
    let mut l: Vec<&str> = screen.lines().map(str::trim_end).collect();
    while l.last().is_some_and(|x| x.is_empty()) { l.pop(); }
    l.split_off(l.len().saturating_sub(TAIL))
}

/// «❯ 1. Yes» / «  2. No» → (номер, подпись).
fn option(line: &str) -> Option<(u32, String)> {
    let t = line.trim_start();
    let t = t.strip_prefix('❯').map(str::trim_start).unwrap_or(t);
    let (n, rest) = t.split_once(". ")?;
    if n.is_empty() || n.len() > 2 || !n.chars().all(|c| c.is_ascii_digit()) { return None; }
    Some((n.parse().ok()?, rest.trim().to_string()))
}

/// Есть ли на экране что-то похожее на диалог. Любое совпадение = есть (тогда в окно не печатаем).
pub fn present(screen: &str) -> bool {
    tail(screen).iter().any(|l| MARKERS.iter().any(|m| l.contains(m))
        || (l.trim_start().starts_with('❯') && option(l).is_some()))
}

fn rule(l: &str) -> bool { let t = l.trim(); t.chars().count() > 10 && t.chars().all(|c| c == '─') }
fn dashed(l: &str) -> bool { let t = l.trim(); !t.is_empty() && t.chars().all(|c| c == '╌') }

/// Разобрать диалог: от черты «────» над первым вариантом до подвала «Esc to cancel…».
pub fn parse(screen: &str) -> Option<Dialog> {
    let l = tail(screen);
    let foot = l.iter().rposition(|x| FOOTERS.iter().any(|m| x.contains(m)))?;
    let first = (0..foot).rev().find(|&i| option(l[i]).is_some_and(|(n, _)| n == 1))?;
    let start = (0..first).rev().find(|&i| rule(l[i]))? + 1;
    let region = &l[start..=foot];
    let fp = format!("{:016x}", region.iter().fold(0xcbf29ce484222325u64, |h, x| {
        x.bytes().chain([b'\n']).fold(h, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
    }));
    let mut options: Vec<(u32, String, String)> = vec![];
    for x in &l[first..foot] {
        if rule(x) || dashed(x) { continue; }
        match option(x) {
            Some((n, s)) => options.push((n, s, String::new())),
            None => if let Some(o) = options.last_mut() {
                let t = x.trim();
                if !t.is_empty() { if !o.2.is_empty() { o.2.push(' '); } o.2.push_str(t); }
            },
        }
    }
    let text = l[start..first].iter().map(|x| x.trim()).filter(|x| !x.is_empty() && !dashed(x))
        .collect::<Vec<_>>().join("\n");
    let marks = |x: &str| x.chars().filter(|c| matches!(c, '☐' | '☒' | '✔')).count();
    let head = l[start].trim();
    let question = marks(head) > 0 || l[foot].contains("Enter to select");
    let multi = question && (head.starts_with('←') || marks(head) > 1);
    let kind = if question { "question" }
        else if options.iter().any(|o| o.1 == "Yes") && l[foot].contains("Esc to cancel") { "permission" }
        else { "other" };
    Some(Dialog { kind, text, options, multi, fp })
}

/// Подпись варианта «Нет» у разрешения (в старых версиях — «No, and tell Claude what to do differently»).
fn is_no(s: &str) -> bool { s == "No" || s.starts_with("No, and tell Claude") }
/// Варианты вопроса, которые открывают ввод/чат, а не отвечают.
fn is_free(s: &str) -> bool { s.starts_with("Type something") || s.starts_with("Chat about") }

/// Можно ли этот вариант нажать не из окна. «Да, и больше не спрашивать» и подобные — никогда.
fn allowed(d: &Dialog, label: &str) -> bool {
    match d.kind {
        "permission" => label == "Yes" || is_no(label),
        "question" => !d.multi && !is_free(label),
        _ => false,
    }
}

/// Клавиша для ответа: yes | no | N → (клавиша tmux, подпись, это «нет»).
fn key_for(d: &Dialog, ans: &str) -> Result<(String, String, bool), String> {
    if d.multi { return Err("несколько вопросов сразу — ответить можно только в окне".into()); }
    if d.kind == "other" { return Err("незнакомый диалог — ответить можно только в окне".into()); }
    let pick = |f: &dyn Fn(&str) -> bool| d.options.iter().find(|o| f(&o.1)).map(|o| (o.0.to_string(), o.1.clone()));
    let (k, label) = match (d.kind, ans) {
        ("permission", "yes") => pick(&|s| s == "Yes").ok_or("нет варианта «Yes»")?,
        ("permission", "no") => pick(&is_no).ok_or("нет варианта «No»")?,
        ("question", "no") => ("Escape".to_string(), "отмена".to_string()),
        (_, n) => {
            let n: u32 = n.parse().map_err(|_| format!("ответ «{n}»: нужно yes, no или номер варианта"))?;
            let o = d.options.iter().find(|o| o.0 == n).ok_or(format!("нет варианта {n}"))?;
            if !allowed(d, &o.1) { return Err(format!("вариант {n} («{}») — только в окне", o.1)); }
            (n.to_string(), o.1.clone())
        }
    };
    let no = k == "Escape" || (d.kind == "permission" && is_no(&label));
    Ok((k, label, no))
}

fn agent(ws: &str) -> Option<state::Agent> {
    state::all().into_iter().find(|a| a.ws.as_deref() == Some(ws))
}

/// Статус «ждёт тебя» залип (Claude, окна запроса нет, статус не свежий) — снять: «свободен», как после
/// Esc, и отдать накопленное (watch::flush). true — снят (можно печатать). Codex и прочих не трогаем.
pub fn unstick(ws: &str) -> bool {
    let Some(mut a) = agent(ws) else { return false };
    if a.state != St::Waiting || crate::agents::Kind::parse(&a.kind) != crate::agents::Kind::Claude { return false; }
    if util::now().saturating_sub(a.since) < FRESH || !tmux::exists(ws) { return false; }
    let screen = tmux::capture(ws);
    if screen.trim().is_empty() || present(&screen) { return false; }
    idle(&mut a, ws);
    true
}

fn idle(a: &mut state::Agent, ws: &str) {
    crate::hook::close_notice(a);
    a.msg.clear();
    state::touch(a, St::Idle);
    state::save(a);
    crate::hook::bar_refresh();
    crate::watch::flush(ws);
}

fn dialog_json(d: &Dialog) -> Value {
    let opts: Vec<Value> = d.options.iter()
        .map(|o| json!({ "n": o.0, "label": o.1, "hint": o.2, "allowed": allowed(d, &o.1) })).collect();
    json!({ "kind": d.kind, "text": d.text, "options": opts, "multi": d.multi, "fp": d.fp,
            "answerable": d.kind != "other" && !d.multi })
}

/// Почему у Codex кнопок нет.
const CODEX_WHY: &str = "Codex: экран его запроса не сверен (клавиши и варианты другие, среди них «всегда разрешать») — отвечать только в окне";

/// `nest dialog <ws> [--json]` — JSON: есть ли запрос, текст, варианты, отпечаток. Код: 0 — запрос есть,
/// 2 — нет, 1 — ошибка.
pub fn cli_dialog(ws: &str) -> i32 {
    let Some(w) = reg::load(ws) else { return out(1, json!({ "error": format!("нет пространства «{ws}»") })) };
    let kind = crate::agents::Kind::parse(&w.agent);
    let unstuck = kind == crate::agents::Kind::Claude && unstick(ws);
    let a = agent(ws);
    let mut v = json!({ "ws": ws, "agent": kind.key(), "state": a.as_ref().map(|a| a.state.key()).unwrap_or("none"),
                        "msg": a.as_ref().map(|a| util::safe_text(&a.msg, true)).unwrap_or_default(),
                        "unstuck": unstuck, "dialog": Value::Null, "can_answer": false });
    if !tmux::exists(ws) { return out(2, v); }
    let screen = tmux::capture(ws);
    match kind {
        crate::agents::Kind::Claude => {
            if let Some(d) = parse(&screen) {
                v["can_answer"] = json!(d.kind != "other" && !d.multi);
                v["dialog"] = dialog_json(&d);
                return out(0, v);
            }
            if present(&screen) {
                v["dialog"] = json!({ "kind": "unknown", "text": "", "options": [], "answerable": false });
                v["why"] = json!("похоже на запрос, но не разобран — ответить можно только в окне");
                return out(0, v);
            }
            out(2, v)
        }
        _ => {
            v["why"] = json!(CODEX_WHY);
            if a.is_some_and(|a| a.state == St::Waiting) { out(0, v) } else { out(2, v) }
        }
    }
}

fn out(code: i32, v: Value) -> i32 {
    println!("{v}");
    code
}

/// `nest answer <ws> <отпечаток> <yes|no|N> [--text …] [--from …]`. Коды: 0 — нажато, диалог ушёл;
/// 2 — запроса нет; 3 — запрос сменился (отпечаток); 4 — нажато, но диалог не ушёл; 1 — ошибка/нельзя.
pub fn cli_answer(ws: &str, fp: &str, ans: &str, text: &str, from: &str) -> i32 {
    let Some(w) = reg::load(ws) else { return out(1, json!({ "error": format!("нет пространства «{ws}»") })) };
    if crate::agents::Kind::parse(&w.agent) != crate::agents::Kind::Claude {
        return out(1, json!({ "error": CODEX_WHY }));
    }
    if !tmux::exists(ws) { return out(2, json!({ "error": "агент спит — запроса нет" })); }
    let screen = tmux::capture(ws);
    let Some(d) = parse(&screen) else {
        let e = if present(&screen) { "похоже на запрос, но не разобран — только в окне" } else { "запроса нет" };
        return out(2, json!({ "error": e }));
    };
    if d.fp != fp { return out(3, json!({ "error": "запрос сменился", "dialog": dialog_json(&d) })); }
    let (key, label, no) = match key_for(&d, ans) { Ok(k) => k, Err(e) => return out(1, json!({ "error": e })) };
    // что спрашивали: из хука («разрешить Bash: …?») — нагляднее первой строки диалога; до нажатия — потом хук сотрёт
    let what = agent(ws).map(|a| a.msg).filter(|m| !m.is_empty())
        .unwrap_or_else(|| d.text.lines().find(|l| !l.is_empty()).unwrap_or("").to_string());
    let pane = tmux::agent_pane(ws);
    if tmux::run(&["send-keys", "-t", &pane, &key]).is_none() { return out(1, json!({ "error": "tmux не нажал клавишу" })); }
    // диалог должен уйти (или смениться следующим) — до 3 с
    let t = std::time::Instant::now();
    let gone = loop {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let s = tmux::capture(ws);
        if parse(&s).is_none_or(|x| x.fp != d.fp) { break true; }
        if t.elapsed().as_secs() >= 3 { break false; }
    };
    let verb = match (d.kind, no) { ("permission", false) => "разрешено", ("permission", true) => "отказано", (_, true) => "вопрос отменён", _ => "ответ" };
    let summary = util::clip(&format!("{ws}: {verb} «{label}» — {}", util::safe_text(&what, false)), 200);
    util::log("answers.log", &format!("{}\t{summary}", util::safe_text(from, false)));
    util::notify(&util::Note { title: &format!("с {} {verb}", util::clip(&util::safe_text(from, false), 60)), body: &summary, urg: None, icon: None, tag: None });
    if !gone { return out(4, json!({ "error": "нажато, но запрос не ушёл", "pressed": key })); }
    // «нет»/Esc: Claude хуков не шлёт — статус снимаем сами («да» снимет его PostToolUse)
    if no { if let Some(mut a) = agent(ws) { if a.state == St::Waiting { idle(&mut a, ws); } } }
    let text = text.trim();
    let mut sent = false;
    if no && !text.is_empty() {
        let s = tmux::capture(ws);
        if !present(&s) { tmux::send(ws, text); sent = true; }
    }
    out(0, json!({ "ok": true, "pressed": key, "answer": label, "text_sent": sent }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(n: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/dialog/{n}.txt", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn plain_screens_have_no_dialog() {
        for n in ["after-esc", "after-no", "ask-after2"] {
            assert!(!present(&s(n)), "{n}");
            assert!(parse(&s(n)).is_none(), "{n}");
        }
    }

    #[test]
    fn permission() {
        for n in ["perm-write", "perm-bash"] {
            let d = parse(&s(n)).unwrap();
            assert!(present(&s(n)));
            assert_eq!(d.kind, "permission", "{n}");
            assert!(d.text.contains("Do you want to"));
            assert_eq!(key_for(&d, "yes").unwrap().0, "1");
            let no = key_for(&d, "no").unwrap();
            assert!(no.2 && no.1 == "No");
            assert!(key_for(&d, "2").is_err(), "«Yes, and …» не с телефона");
            assert!(key_for(&d, "1").is_ok());
        }
        assert_eq!(key_for(&parse(&s("perm-bash")).unwrap(), "no").unwrap().0, "4");
        assert!(parse(&s("perm-bash")).unwrap().text.contains("touch made-by-bash.txt"));
    }

    #[test]
    fn question() {
        let d = parse(&s("ask")).unwrap();
        assert_eq!((d.kind, d.multi), ("question", false));
        assert!(d.text.contains("Which color do you prefer?"));
        assert_eq!(d.options[1], (2, "Green".into(), "The color green".into()));
        assert_eq!(key_for(&d, "2").unwrap().0, "2");
        assert!(key_for(&d, "4").is_err() && key_for(&d, "5").is_err() && key_for(&d, "yes").is_err());
        assert_eq!(key_for(&d, "no").unwrap().0, "Escape");
        let m = parse(&s("ask-multi")).unwrap();
        assert!(m.multi && key_for(&m, "1").is_err());
    }

    #[test]
    fn trust_dialog_is_not_answerable() {
        // варианты без номеров («❯ No, exit») — не разобран, но виден: в окно не печатаем, кнопок нет
        assert!(present(&s("trust")) && parse(&s("trust")).is_none());
    }

    #[test]
    fn fingerprint_changes_with_dialog() {
        let a = parse(&s("perm-write")).unwrap().fp;
        assert_eq!(a, parse(&s("perm-write")).unwrap().fp);
        assert_ne!(a, parse(&s("perm-bash")).unwrap().fp);
        // история над диалогом не влияет на отпечаток
        let more = format!("старая строка\n{}", s("perm-write"));
        assert_eq!(a, parse(&more).unwrap().fp);
    }
}
