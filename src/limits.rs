// Лимиты подписок (5 часов / неделя): сколько израсходовано и когда сброс.
// Источники — только локальные и официальные, без токенов входа и закрытых API:
//   Claude — данные, которые Claude Code передаёт строке статуса (`nest statusline`):
//            rate_limits.five_hour / seven_day {used_percentage, resets_at}
//   Codex  — его история: события token_count → rate_limits.primary/secondary
//            {used_percent, window_minutes, resets_at} (пишет хук nest на Stop)
// Файл ~/.local/state/nest/limits — строки «агент⇥окно⇥процент⇥сброс⇥обновлено»: его читает
// дашборд (conky/Lua), поэтому формат простой, без JSON.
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

/// Заменить строки одного агента (остальных не трогаем).
fn save(agent: &str, wins: &[Window]) {
    if wins.is_empty() {
        return;
    }
    let old = fs::read_to_string(path()).unwrap_or_default();
    let mut out: Vec<String> = old.lines().filter(|l| !l.starts_with(&format!("{agent}\t"))).map(str::to_string).collect();
    for w in wins {
        out.push(format!("{agent}\t{}\t{:.1}\t{}\t{}", w.name, w.used, w.resets, now()));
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
pub fn from_claude_status(v: &Value) {
    let mut wins = Vec::new();
    for (key, name) in [("five_hour", "5 часов"), ("seven_day", "неделя")] {
        let w = &v["rate_limits"][key];
        if let (Some(used), Some(resets)) = (w["used_percentage"].as_f64(), w["resets_at"].as_u64()) {
            wins.push(Window { name: name.into(), used, resets });
        }
    }
    save("claude", &wins);
}

/// Codex: последние rate_limits из файла его разговора (читаем с конца — нужен самый свежий).
pub fn from_codex_transcript(path: &str) {
    let Ok(text) = fs::read_to_string(path) else { return };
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
    save("codex", &wins);
}

/// Строка статуса Claude Code (`statusLine` в ~/.claude/settings.json): запоминает лимиты и
/// печатает короткую строку внизу окна Claude: модель · контекст · лимиты. Должна быть быстрой.
pub fn statusline() {
    let mut input = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
    let Ok(v) = serde_json::from_str::<Value>(&input) else { return };
    from_claude_status(&v);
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
