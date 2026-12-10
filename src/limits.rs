// Лимиты подписок (5 часов / неделя): сколько израсходовано и когда сброс.
// Источники — только локальные и официальные, без токенов входа и закрытых API:
//   Claude — данные, которые Claude Code передаёт строке статуса (`nest statusline`):
//            rate_limits.five_hour / seven_day {used_percentage, resets_at}
//   Codex  — его история: события token_count → rate_limits.primary/secondary
//            {used_percent, window_minutes, resets_at} (пишет хук nest на Stop)
// Лимиты — у каждого аккаунта свои. Файл ~/.local/state/nest/limits — строки
// «профиль⇥аккаунт⇥агент⇥окно⇥процент⇥сброс⇥обновлено»: его читает дашборд (conky/Lua), поэтому
// формат простой, без JSON. Строки прежнего вида «агент⇥окно⇥…» (до профилей) заменяются при
// первом обновлении стандартного аккаунта.
use crate::util::NAME;
use crate::util::{now, state_dir};
use serde_json::Value;
use std::fs;

pub struct Window {
    pub name: String, // «5 часов», «неделя»
    pub used: f64,    // %
    pub resets: u64,  // epoch
}

fn path() -> std::path::PathBuf {
    state_dir().join("limits")
}

/// Заменить строки одного аккаунта (остальных не трогаем).
fn save(agent: &str, account: &str, wins: &[Window]) {
    if wins.is_empty() {
        return;
    }
    let profile = crate::profile::account(account).map(|a| a.profile).unwrap_or_else(|| crate::profile::DEFAULT.into());
    let default = crate::profile::default_for(agent) == account;
    let old = fs::read_to_string(path()).unwrap_or_default();
    let mut out: Vec<String> = old.lines().filter(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        let mine = (f.len() == 7 && f[1] == account) || (f.len() == 5 && default && f[0] == agent);
        !mine
    }).map(str::to_string).collect();
    for w in wins {
        out.push(format!("{profile}\t{account}\t{agent}\t{}\t{:.1}\t{}\t{}", w.name, w.used, w.resets, now()));
    }
    let _ = fs::create_dir_all(state_dir());
    let tmp = path().with_extension("tmp");
    if fs::write(&tmp, out.join("\n") + "\n").is_ok() {
        let _ = fs::rename(tmp, path());
    }
}

fn window_name(minutes: u64) -> String {
    match minutes {
        300 => "5 часов".into(),
        10080 => "неделя".into(),
        m if m % 1440 == 0 => format!("{} дн", m / 1440),
        m => format!("{} ч", m / 60),
    }
}

/// Claude: из JSON строки статуса.
pub fn from_claude_status(v: &Value, account: &str) {
    let mut wins = Vec::new();
    for (key, name) in [("five_hour", "5 часов"), ("seven_day", "неделя")] {
        let w = &v["rate_limits"][key];
        if let (Some(used), Some(resets)) = (w["used_percentage"].as_f64(), w["resets_at"].as_u64()) {
            wins.push(Window { name: name.into(), used, resets });
        }
    }
    save("claude", account, &wins);
}

/// Codex: последние rate_limits из файла его разговора (читаем с конца — нужен самый свежий).
pub fn from_codex_transcript(path: &str, account: &str) {
    // путь дал агент — читает сам агент (iso::read_tail), хвоста хватает: rate_limits пишутся каждый ход
    let Ok(b) = crate::iso::read_tail(std::path::Path::new(path), 4 << 20) else { return };
    let text = String::from_utf8_lossy(&b);
    let Some(v) = text.lines().rev().filter(|l| l.contains("\"rate_limits\""))
        .find_map(|l| serde_json::from_str::<Value>(l).ok()) else { return };
    let rl = v.pointer("/payload/rate_limits").or_else(|| v.pointer("/payload/info/rate_limits")).unwrap_or(&Value::Null);
    let mut wins = Vec::new();
    for key in ["primary", "secondary"] {
        let w = &rl[key];
        if let (Some(used), Some(mins), Some(resets)) = (w["used_percent"].as_f64(), w["window_minutes"].as_u64(), w["resets_at"].as_u64()) {
            wins.push(Window { name: window_name(mins), used, resets });
        }
    }
    wins.sort_by_key(|w| w.resets); // короткое окно — первым
    save("codex", account, &wins);
}

/// Строка статуса Claude Code (`statusLine` в settings.json аккаунта): запоминает лимиты и
/// печатает короткую строку внизу окна Claude: модель · контекст · лимиты. Должна быть быстрой.
pub fn statusline(account: &str) {
    let mut input = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
    let Ok(v) = serde_json::from_str::<Value>(&input) else { return };
    let acc = if account.is_empty() { "claude" } else { account };
    from_claude_status(&v, acc);
    if let (Some(sid), Some((used, size))) = (v["session_id"].as_str(), context_of(&v)) {
        crate::state::set_context(sid, used, size);
    }
    // чьё окно: агент этой сессии (в пространстве nest — тогда можно предложить другой аккаунт)
    let ws = || {
        let sid = v["session_id"].as_str().unwrap_or("");
        // чужой агент (команда от службы с подложенным session_id) — без пространства
        crate::state::load(sid).filter(|a| crate::iso::forced().is_none_or(|f| a.profile() == f)).and_then(|a| a.ws)
    };
    if let Some(w) = exhausted(acc) {
        alert(acc, ws().as_deref(), &format!("{} {:.0}%", w.name, w.used));
    } else {
        warn(acc, ws().as_deref());
    }
    let mut parts = Vec::new();
    if let Some(m) = v.pointer("/model/display_name").and_then(Value::as_str) {
        parts.push(m.to_string());
    }
    if let Some(c) = v.pointer("/context_window/used_percentage").and_then(Value::as_f64) {
        parts.push(format!("контекст {c:.0}%"));
    }
    for (key, name) in [("five_hour", "5ч"), ("seven_day", "неделя")] {
        if let Some(u) = v["rate_limits"][key]["used_percentage"].as_f64() {
            parts.push(format!("{name} {u:.0}%"));
        }
    }
    println!("{}", parts.join(" · "));
}

/// Сколько токенов сейчас в окне контекста (и размер окна) — из `context_window` строки статуса:
/// current_usage последнего запроса (input + запись и чтение кэша — как used_percentage у Claude Code);
/// до первого запроса его нет — тогда used_percentage от размера. total_input_tokens не берём: это сумма
/// за всю сессию, а не то, что перечитывается на каждом ответе.
pub fn context_of(v: &Value) -> Option<(u64, u64)> {
    let cw = &v["context_window"];
    let size = cw["context_window_size"].as_u64().unwrap_or(0);
    let cu = &cw["current_usage"];
    let used = if cu.is_object() {
        ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].iter().map(|k| cu[*k].as_u64().unwrap_or(0)).sum()
    } else {
        (cw["used_percentage"].as_f64()? * size as f64 / 100.0).round() as u64
    };
    Some((used, size))
}

/// Окно лимита аккаунта из файла: имя, %, сброс, когда обновлено.
#[derive(Clone, Debug)]
pub struct Seen {
    pub name: String,
    pub used: f64,
    pub resets: u64,
    pub updated: u64,
}

/// Лимиты аккаунта (последнее, что видел nest). Строки прежнего вида (5 полей, до профилей) —
/// стандартного аккаунта агента.
pub fn of(account: &str) -> Vec<Seen> {
    let agent = crate::profile::account(account).map(|a| a.agent).unwrap_or_default();
    let default = !agent.is_empty() && crate::profile::default_for(&agent) == account;
    let text = fs::read_to_string(path()).unwrap_or_default();
    let mut out: Vec<Seen> = text.lines().filter_map(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        let g = match f.len() {
            7 if f[1] == account => &f[3..],
            5 if default && f[0] == agent => &f[1..],
            _ => return None,
        };
        Some(Seen { name: g[0].to_string(), used: g[1].parse().ok()?, resets: g[2].parse().unwrap_or(0), updated: g[3].parse().unwrap_or(0) })
    }).collect();
    out.sort_by_key(|w| w.resets);
    out
}

/// Исчерпан ли лимит: какое-то окно ≥ 100 % и его сброс ещё не наступил. Some(окно, сброс).
pub fn exhausted(account: &str) -> Option<Seen> {
    of(account).into_iter().find(|w| w.used >= 100.0 && (w.resets == 0 || w.resets > now()))
}

/// Сколько осталось до упора (наименьший остаток по окнам, у которых сброс ещё не прошёл);
/// None — данных нет.
pub fn headroom(account: &str) -> Option<f64> {
    of(account).iter()
        .map(|w| if w.resets != 0 && w.resets <= now() { 100.0 } else { 100.0 - w.used })
        .reduce(f64::min)
}

/// Лимит аккаунта кончился (Claude: StopFailure с rate_limit или строка статуса ≥ 100 %; Codex: его
/// rate_limits ≥ 100 %). Владелец решил: СПРАШИВАТЬ, а не переключать самим — запись в «Нужно тебе»
/// «лимит <аккаунт> исчерпан — продолжить <пространство> на <другой>?», y — переключить.
/// Один раз на исчерпание: помним до сброса окна (нет сброса — час) в ~/.local/state/nest/limit-alerts/<аккаунт>.
pub fn alert(account: &str, ws: Option<&str>, why: &str) {
    let mark = state_dir().join("limit-alerts").join(account);
    let until: u64 = fs::read_to_string(&mark).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
    if until > now() { return; }
    let resets = exhausted(account).map(|w| w.resets).filter(|r| *r > now()).unwrap_or(now() + 3600);
    let _ = fs::create_dir_all(mark.parent().unwrap());
    let _ = fs::write(&mark, resets.to_string());
    let when = crate::util::stamp(resets);
    let Some(ws) = ws else {
        crate::util::notify(&crate::util::Note { title: &format!("лимит {account} исчерпан"), body: &format!("{why}\nсброс ≈ {when}"), urg: Some(crate::util::Urg::Normal), icon: None, tag: None });
        return;
    };
    let Some(w) = crate::reg::load(ws) else { return };
    let kind = crate::agents::Kind::parse(&w.agent);
    let next = best(&w.profile_name(), &kind, Some(account));
    let task = "лимит";
    match next {
        Some(other) => {
            let text = format!("лимит {account} исчерпан (агент: {}; сброс ≈ {when}) — продолжить {ws} на {other}? y — да, x — нет", crate::util::quote(why, 120));
            crate::inbox::add_switch(ws, task, &text, &other);
        }
        None => crate::inbox::append(ws, task, &format!("лимит {account} исчерпан (агент: {}; сброс ≈ {when}); других аккаунтов {} с запасом у профиля нет",
            crate::util::quote(why, 120), kind.title())),
    }
    crate::util::notify(&crate::util::Note { title: &format!("{ws}: лимит {account} исчерпан"), body: &format!("{NAME} → «Нужно тебе»"), urg: Some(crate::util::Urg::Normal), icon: Some("mail-unread"), tag: None });
    crate::hook::bar_refresh();
}

/// Порог предупреждения: израсходовано столько процентов окна (решение владельца 9 декабря).
const WARN: f64 = 80.0;

/// Окна, о которых пора предупредить: ≥ WARN, но < 100 (там — alert), сброс не прошёл, и по этому окну
/// (имя, пока не наступил его сброс) ещё не предупреждали. marks — строки «окно⇥до какого момента молчим».
fn to_warn<'a>(wins: &'a [Seen], marks: &str, now: u64) -> Vec<&'a Seen> {
    wins.iter().filter(|w| w.used >= WARN && w.used < 100.0 && (w.resets == 0 || w.resets > now))
        .filter(|w| !marks.lines().any(|l| l.split_once('\t').is_some_and(|(n, t)| n == w.name && t.parse::<u64>().unwrap_or(0) > now)))
        .collect()
}

/// Лимит аккаунта перешёл 80 %: один раз на окно — уведомление и строка в «Нужно тебе» (от пространства,
/// если знаем его, иначе от аккаунта). Помним до сброса окна (нет сброса — час) в
/// ~/.local/state/nest/limit-alerts/<аккаунт>.80.
pub fn warn(account: &str, ws: Option<&str>) {
    let mark = state_dir().join("limit-alerts").join(format!("{account}.80"));
    let marks = fs::read_to_string(&mark).unwrap_or_default();
    let wins = of(account);
    let fresh = to_warn(&wins, &marks, now());
    if fresh.is_empty() { return; }
    let mut keep: Vec<String> = marks.lines().filter(|l| l.split_once('\t').is_some_and(|(_, t)| t.parse::<u64>().unwrap_or(0) > now()))
        .map(str::to_string).collect();
    let mut text = Vec::new();
    for w in &fresh {
        keep.push(format!("{}\t{}", w.name, if w.resets > now() { w.resets } else { now() + 3600 }));
        text.push(format!("{} {:.0}% (сброс ≈ {})", w.name, w.used, crate::util::stamp(w.resets)));
    }
    let _ = fs::create_dir_all(mark.parent().unwrap());
    let _ = fs::write(&mark, keep.join("\n") + "\n");
    let text = format!("лимит {account}: {} — экономь ({NAME} usage — кто тратит)", text.join(", "));
    crate::inbox::append(ws.unwrap_or(account), "лимит 80%", &text);
    crate::util::notify(&crate::util::Note { title: &format!("лимит {account} ≥ 80%"), body: &text, urg: Some(crate::util::Urg::Normal), icon: None, tag: None });
    crate::hook::bar_refresh();
}

/// Аккаунт профиля для агента с наибольшим остатком лимита: с входом и не исчерпанный; без данных о
/// лимитах — после тех, у кого остаток известен (кроме except). None — подходящих нет.
pub fn best(profile: &str, kind: &crate::agents::Kind, except: Option<&str>) -> Option<String> {
    let mut list: Vec<(f64, String)> = crate::profile::of(profile, kind).into_iter()
        .filter(|a| Some(a.name.as_str()) != except)
        .filter(|a| crate::accinfo::get(a).logged && exhausted(&a.name).is_none())
        .map(|a| (headroom(&a.name).unwrap_or(-1.0), a.name))
        .collect();
    list.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    list.into_iter().next().map(|(_, n)| n)
}

#[cfg(test)]
mod tests {
    use super::{to_warn, Seen};
    #[test]
    fn warn_once_per_window() {
        let w = |name: &str, used: f64, resets: u64| Seen { name: name.into(), used, resets, updated: 0 };
        let now = 1_000;
        let wins = [w("5 часов", 81.0, 5_000), w("неделя", 79.9, 90_000)];
        // перешли 80 % — предупредить про 5 часов, неделю — нет
        assert_eq!(to_warn(&wins, "", now).iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["5 часов"]);
        // уже предупреждали про это окно — молчим, пока не сброс
        assert!(to_warn(&wins, "5 часов\t5000\n", now).is_empty());
        assert!(to_warn(&[w("5 часов", 95.0, 5_000)], "5 часов\t5000\n", 4_999).is_empty());
        // новое окно после сброса — снова
        assert_eq!(to_warn(&[w("5 часов", 85.0, 23_000)], "5 часов\t5000\n", 6_000).len(), 1);
        // исчерпан (≥ 100 — это alert) и прошедший сброс — не сюда
        assert!(to_warn(&[w("5 часов", 100.0, 5_000), w("неделя", 90.0, 500)], "", now).is_empty());
        // неделя перешла 80 позже — отдельно от 5 часов
        assert_eq!(to_warn(&[w("неделя", 80.0, 90_000)], "5 часов\t5000\n", now).len(), 1);
    }

    #[test]
    fn context_from_statusline() {
        let v: serde_json::Value = serde_json::from_str(r#"{"session_id":"s","context_window":{"total_input_tokens":900000,
            "total_output_tokens":5000,"context_window_size":1000000,"used_percentage":18,"remaining_percentage":82,
            "current_usage":{"input_tokens":400,"output_tokens":900,"cache_creation_input_tokens":5000,"cache_read_input_tokens":174600}}}"#).unwrap();
        assert_eq!(super::context_of(&v), Some((180_000, 1_000_000)));
        // до первого запроса current_usage = null — по проценту
        let v: serde_json::Value = serde_json::from_str(r#"{"context_window":{"context_window_size":200000,"used_percentage":10,"current_usage":null}}"#).unwrap();
        assert_eq!(super::context_of(&v), Some((20_000, 200_000)));
        assert_eq!(super::context_of(&serde_json::json!({"model":{}})), None);
    }
}
