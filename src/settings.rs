// Общие настройки Claude — как правила, скиллы и MCP: одно место хранения, nest разносит по аккаунтам.
//   ХРАНЕНИЕ: ~/.config/nest/settings.json (все профили) и ~/.config/nest/settings-<профиль>.json — фрагменты
//   settings.json Claude Code. Профиль сливается поверх общих (объекты — по ключам, массивы — объединение,
//   значение — профиль побеждает).
//   РАСКЛАДКА: в <аккаунт>/settings.json каждого Claude-аккаунта профиля. Свои значения аккаунта не стираем:
//   ключ уже есть со своим значением — остаётся (предупреждение), в массив только добавляем недостающее.
//   Что поставил nest — ~/.local/state/nest/settings/<аккаунт>.json (то же дерево: значение или элементы
//   массива); убрали из фрагмента — убираем только своё и только если владелец его не менял.
//   ЗАПРЕТНОЕ (не раскладываем, предупреждаем): всё, что ослабляет защиту или идёт своим путём в nest —
//   см. forbidden(). Codex: config.toml — другой формат, общие настройки для него пока не делаем.
//   Когда: `nest setup` (--remove убирает своё), `nest account add`, `nest settings set|rm|sync` и перед
//   запуском агента через nest — только если фрагмент новее записи аккаунта.
use crate::util::NAME;
use crate::mcpsync::{mtime, secretish, write_atomic};
use crate::profile::{self, Account};
use crate::rules::conf_dir;
use crate::util::{state_dir, tilde};
use serde_json::{Map, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

pub fn store(profile: Option<&str>) -> PathBuf {
    match profile {
        None => conf_dir().join("settings.json"),
        Some(p) => conf_dir().join(format!("settings-{p}.json")),
    }
}

/// Фрагмент уровня как есть (нет файла — пусто; битый — ошибка).
fn read_level(profile: Option<&str>) -> Result<Map<String, Value>, String> {
    let f = store(profile);
    let Ok(text) = fs::read_to_string(&f) else { return Ok(Map::new()) };
    if text.trim().is_empty() { return Ok(Map::new()); }
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(format!("{}: не объект JSON", tilde(&f))),
        Err(e) => Err(format!("{}: не разобрать ({e})", tilde(&f))),
    }
}

/// Слить b поверх a: объекты — по ключам, массивы — объединение, иначе — b.
fn overlay(a: &mut Map<String, Value>, b: &Map<String, Value>) {
    for (k, v) in b {
        match (a.get_mut(k), v) {
            (Some(Value::Object(x)), Value::Object(y)) => overlay(x, y),
            (Some(Value::Array(x)), Value::Array(y)) => for e in y { if !x.contains(e) { x.push(e.clone()); } },
            _ => { a.insert(k.clone(), v.clone()); }
        }
    }
}

/// Почему ключ нельзя раздавать (None — можно). path — «a.b», v — его значение.
fn forbidden(path: &str, v: &Value) -> Option<String> {
    let l = path.to_lowercase();
    if ["skip", "bypass", "dangerous"].iter().any(|w| l.contains(w)) {
        return Some("пропуск проверок — только вручную".into());
    }
    match path {
        "hooks" | "disableAllHooks" | "statusLine" => Some(format!("хуки и строку статуса ставит {NAME} setup")),
        "apiKeyHelper" | "awsAuthRefresh" | "awsCredentialExport" | "otelHeadersHelper" | "forceLoginMethod" | "forceLoginOrgUUID" =>
            Some("вход и ключи — только у аккаунта".into()),
        "enabledPlugins" | "extraKnownMarketplaces" => Some(format!("плагины — {NAME} plugins")),
        "enableAllProjectMcpServers" | "enabledMcpjsonServers" => Some("одобрять MCP проекта — владелец сам".into()),
        "permissions.allow" | "permissions.additionalDirectories" | "permissions.defaultMode" =>
            Some("расширять разрешения — только у аккаунта вручную".into()),
        "sandbox" if v.get("enabled") == Some(&Value::Bool(false)) => Some("выключение песочницы".into()),
        _ if l.starts_with("env.") => {
            let s = v.as_str().unwrap_or("");
            let named = ["token", "secret", "password", "passwd", "key", "auth", "credential"].iter().any(|w| l.contains(w));
            (named || secretish(s)).then(|| "секреты в env — нельзя (у MCP есть ${secret:…})".into())
        }
        _ => None,
    }
}

/// Убрать запретное: возвращает предупреждения «ключ: почему».
fn strip(m: &mut Map<String, Value>, prefix: &str, notes: &mut Vec<String>) {
    let keys: Vec<String> = m.keys().cloned().collect();
    for k in keys {
        let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        if let Some(why) = forbidden(&path, &m[&k]) {
            notes.push(format!("{path}: {why} — не раскладываю"));
            m.remove(&k);
        } else if let Some(Value::Object(sub)) = m.get_mut(&k) {
            strip(sub, &path, notes);
            if sub.is_empty() { m.remove(&k); }
        }
    }
}

/// Что получат аккаунты профиля (общие + профиля, без запретного) и предупреждения. Битый фрагмент —
/// ошибка: иначе раскладка сочла бы его ключи убранными и сняла бы их (например, запреты deny).
pub fn wanted(profile: &str) -> Result<(Map<String, Value>, Vec<String>), String> {
    let mut notes = Vec::new();
    let mut out = Map::new();
    for lvl in [None, Some(profile)] { overlay(&mut out, &read_level(lvl)?); }
    strip(&mut out, "", &mut notes);
    Ok((out, notes))
}

/// Слить want в cur с учётом записи rec (что ставил nest). Возвращает новую запись.
fn apply(cur: &mut Map<String, Value>, want: &Map<String, Value>, rec: &Map<String, Value>, path: &str,
         notes: &mut Vec<String>) -> Map<String, Value> {
    let mut out = Map::new();
    let keys: Vec<String> = want.keys().chain(rec.keys()).cloned().collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    for k in keys {
        let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
        let (w, r) = (want.get(&k), rec.get(&k));
        if matches!(w, Some(Value::Object(_))) || (w.is_none() && matches!(r, Some(Value::Object(_)))) {
            let empty = Map::new();
            let wm = w.and_then(Value::as_object).unwrap_or(&empty);
            let rm = r.and_then(Value::as_object).unwrap_or(&empty);
            if !cur.contains_key(&k) {
                if w.is_none() { continue; }
                cur.insert(k.clone(), Value::Object(Map::new()));
            }
            let Some(Value::Object(sub)) = cur.get_mut(&k) else {
                notes.push(format!("{p}: у аккаунта не объект — не трогаю")); continue;
            };
            let nr = apply(sub, wm, rm, &p, notes);
            if sub.is_empty() { cur.remove(&k); }
            if !nr.is_empty() { out.insert(k, Value::Object(nr)); }
        } else if matches!(w, Some(Value::Array(_))) || (w.is_none() && matches!(r, Some(Value::Array(_)))) {
            let wa = w.and_then(Value::as_array).cloned().unwrap_or_default();
            let owned = r.and_then(Value::as_array).cloned().unwrap_or_default();
            if !cur.contains_key(&k) {
                if wa.is_empty() { continue; }
                cur.insert(k.clone(), Value::Array(vec![]));
            }
            let Some(Value::Array(arr)) = cur.get_mut(&k) else {
                notes.push(format!("{p}: у аккаунта не массив — не трогаю")); continue;
            };
            for e in owned.iter().filter(|e| !wa.contains(e)) {
                if let Some(i) = arr.iter().position(|x| x == e) { arr.remove(i); }
            }
            let mut mine = Vec::new();
            for e in &wa {
                if !arr.contains(e) { arr.push(e.clone()); mine.push(e.clone()); }
                else if owned.contains(e) { mine.push(e.clone()); }
            }
            if arr.is_empty() { cur.remove(&k); }
            if !mine.is_empty() { out.insert(k, Value::Array(mine)); }
        } else {
            let c = cur.get(&k).cloned();
            match (w, c) {
                (Some(w), None) => { cur.insert(k.clone(), w.clone()); out.insert(k, w.clone()); }
                (Some(w), Some(c)) if c == *w => { if r == Some(&c) { out.insert(k, c); } }
                (Some(w), Some(c)) if r == Some(&c) => { cur.insert(k.clone(), w.clone()); out.insert(k, w.clone()); }
                (Some(_), Some(_)) => notes.push(format!("{p}: у аккаунта своё значение — оставлено")),
                (None, Some(c)) if r == Some(&c) => { cur.remove(&k); }
                (None, _) => {}
            }
        }
    }
    out
}

fn record_file(acc: &Account) -> PathBuf {
    state_dir().join("settings").join(format!("{}.json", acc.name))
}

fn read_record(acc: &Account) -> Map<String, Value> {
    fs::read_to_string(record_file(acc)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// Фрагменты новее записи аккаунта (или записи нет, а фрагмент есть / запись есть, а фрагментов нет)?
fn stale(acc: &Account) -> bool {
    let rec = mtime(&record_file(acc));
    let frags: Vec<_> = [store(None), store(Some(&acc.profile))].iter().filter_map(|f| mtime(f)).collect();
    match rec {
        None => !frags.is_empty(),
        Some(r) => frags.is_empty() || frags.iter().any(|f| *f > r),
    }
}

/// Разложить фрагменты в settings.json аккаунта (remove — убрать своё). Строки для печати.
pub fn sync(acc: &Account, remove: bool) -> Vec<String> {
    let mut notes = Vec::new();
    if let Err(e) = sync_inner(acc, remove, &mut notes) { notes.push(format!("{NAME}: настройки: {e}")); }
    notes
}

/// Перед запуском агента: только если фрагменты поменялись.
pub fn sync_if_stale(acc: &Account) {
    if acc.agent == "claude" && stale(acc) { let _ = sync(acc, false); }
}

fn sync_inner(acc: &Account, remove: bool, notes: &mut Vec<String>) -> Result<(), String> {
    if acc.agent != "claude" || !acc.config_dir().is_dir() { return Ok(()); }
    let (want, warn) = if remove { (Map::new(), vec![]) } else { wanted(&acc.profile).map_err(|e| format!("{e} — ничего не меняю"))? };
    for w in warn { notes.push(format!("внимание: настройки: {w}")); }
    let rec = read_record(acc);
    let rf = record_file(acc);
    if want.is_empty() && rec.is_empty() {
        let _ = fs::remove_file(&rf);
        return Ok(());
    }
    let path = acc.config_dir().join("settings.json");
    for _ in 0..3 {
        let before = mtime(&path);
        let text = crate::iso::read(&path).unwrap_or_else(|_| "{}".into());
        let mut v: Value = serde_json::from_str(&text).map_err(|e| format!("{} не разобрать ({e}) — не трогаю", tilde(&path)))?;
        let Some(cur) = v.as_object_mut() else { return Err(format!("{}: не объект — не трогаю", tilde(&path))) };
        let orig = cur.clone();
        let mut warn = Vec::new();
        let new_rec = apply(cur, &want, &rec, "", &mut warn);
        if *cur != orig {
            if mtime(&path) != before { continue; }
            let mode = fs::metadata(&path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600);
            write_atomic(&path, &(serde_json::to_string_pretty(&v).unwrap_or_default() + "\n"), mode)?;
            notes.push(format!("настройки: {} ({})", tilde(&path), acc.name));
        }
        for w in warn { notes.push(format!("внимание: настройки аккаунта {}: {w}", acc.name)); }
        if remove && new_rec.is_empty() { let _ = fs::remove_file(&rf); return Ok(()); }
        let _ = fs::create_dir_all(rf.parent().unwrap());
        // запись есть всегда, пока есть фрагменты: по её mtime — «фрагмент новее»
        let _ = fs::write(&rf, serde_json::to_string_pretty(&new_rec).unwrap_or_default());
        return Ok(());
    }
    Err(format!("{}: Claude всё время его пишет — разложу в следующий раз", tilde(&path)))
}

pub fn sync_print(acc: &Account, remove: bool) {
    for n in sync(acc, remove) {
        if n.starts_with("внимание") || n.starts_with(&format!("{NAME}:")) { eprintln!("{n}"); } else { println!("{n}"); }
    }
}

fn sync_for(prof: Option<&str>) {
    for acc in profile::accounts() {
        if prof.is_none_or(|p| p == acc.profile) { sync_print(&acc, false); }
    }
}

fn save_level(prof: Option<&str>, m: &Map<String, Value>) -> Result<(), String> {
    let f = store(prof);
    if m.is_empty() { let _ = fs::remove_file(&f); return Ok(()); }
    let _ = fs::create_dir_all(f.parent().unwrap());
    fs::write(&f, serde_json::to_string_pretty(m).unwrap_or_default() + "\n").map_err(|e| format!("{}: {e}", tilde(&f)))
}

fn set(key: &str, json: &str, prof: Option<&str>) -> Result<(), String> {
    let val: Value = serde_json::from_str(json).map_err(|e| format!("значение не JSON ({e}); строку — в кавычках: '\"…\"'"))?;
    let parts: Vec<&str> = key.split('.').collect();
    if parts.iter().any(|p| p.is_empty()) { return Err(format!("ключ «{key}»")); }
    // проверить, как оно ляжет: ключ целиком с вложенными
    let mut probe = Map::new();
    let mut leaf = val.clone();
    for p in parts.iter().rev() { let mut m = Map::new(); m.insert(p.to_string(), leaf); leaf = Value::Object(m); }
    if let Value::Object(m) = leaf { probe = m; }
    let mut notes = Vec::new();
    strip(&mut probe, "", &mut notes);
    if !notes.is_empty() { return Err(notes.join("; ")); }
    let mut m = read_level(prof)?;
    let mut node = &mut m;
    for p in &parts[..parts.len() - 1] {
        let e = node.entry(p.to_string()).or_insert_with(|| Value::Object(Map::new()));
        if !e.is_object() { *e = Value::Object(Map::new()); }
        node = e.as_object_mut().unwrap();
    }
    node.insert(parts[parts.len() - 1].to_string(), val);
    save_level(prof, &m)
}

fn rm(key: &str, prof: Option<&str>) -> Result<(), String> {
    let mut m = read_level(prof)?;
    let parts: Vec<&str> = key.split('.').collect();
    fn del(m: &mut Map<String, Value>, parts: &[&str]) -> bool {
        match parts {
            [k] => m.remove(*k).is_some(),
            [k, rest @ ..] => {
                let Some(Value::Object(sub)) = m.get_mut(*k) else { return false };
                let ok = del(sub, rest);
                if sub.is_empty() { m.remove(*k); }
                ok
            }
            [] => false,
        }
    }
    if !del(&mut m, &parts) { return Err(format!("нет ключа «{key}» в {}", tilde(&store(prof)))); }
    save_level(prof, &m)
}

fn show(prof: &str) {
    for (lvl, title) in [(None, "общие (все профили)"), (Some(prof), "профиля")] {
        let f = store(lvl);
        match read_level(lvl) {
            Ok(m) if m.is_empty() => println!("{title} — {}: нет", tilde(&f)),
            Ok(m) => println!("{title} — {}:\n{}", tilde(&f), serde_json::to_string_pretty(&m).unwrap_or_default()),
            Err(e) => println!("{title}: {e}"),
        }
    }
    let (want, warn) = match wanted(prof) { Ok(w) => w, Err(e) => { println!("ошибка: {e}"); return; } };
    for w in warn { println!("внимание: {w}"); }
    println!("\nполучат Claude-аккаунты профиля «{prof}»:\n{}", serde_json::to_string_pretty(&want).unwrap_or_default());
    for acc in profile::accounts().into_iter().filter(|a| a.profile == prof) {
        if acc.agent != "claude" { println!("  {} (codex): не раскладывается", acc.name); continue; }
        let rec = read_record(&acc);
        let keys: Vec<&String> = rec.keys().collect();
        println!("  {} — {}: от {NAME} {}", acc.name, tilde(&acc.config_dir().join("settings.json")),
            if keys.is_empty() { "ничего".into() } else { keys.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ") });
    }
}

/// `nest settings [show] | set <ключ> <json> | rm <ключ> | sync  [--profile П]`
pub fn cli(rest: &[&str]) -> i32 {
    let mut prof: Option<String> = None;
    let mut pos: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match (rest[i], rest.get(i + 1)) {
            ("--profile", Some(p)) => { prof = Some(p.to_string()); i += 1; }
            (a, _) => pos.push(a),
        }
        i += 1;
    }
    if let Some(p) = &prof {
        if !profile::exists(p) { eprintln!("{NAME}: нет профиля «{p}»"); return 1; }
    }
    let lvl = prof.as_deref();
    let r = match pos.as_slice() {
        [] | ["show"] => { show(&prof.clone().unwrap_or_else(profile::current)); Ok(()) }
        ["set", key, json] => set(key, json, lvl).map(|_| sync_for(lvl)),
        ["rm", key] => rm(key, lvl).map(|_| sync_for(lvl)),
        ["sync"] => { sync_for(None); Ok(()) }
        _ => Err(format!("не понял: {NAME} settings {}\n  {NAME} settings [--profile П] | set <ключ> <json> | rm <ключ> | sync", rest.join(" "))),
    };
    match r {
        Ok(()) => 0,
        Err(e) => { eprintln!("{NAME}: settings: {e}"); 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }

    #[test]
    fn merge_and_remove_only_own() {
        let mut cur = obj(json!({"disabledMcpjsonServers": ["mine"], "theme": "dark", "model": "x"}));
        let want = obj(json!({"disabledMcpjsonServers": ["mine", "rea"], "theme": "light", "permissions": {"deny": ["Bash(rm:*)"]}}));
        let mut n = vec![];
        let rec = apply(&mut cur, &want, &Map::new(), "", &mut n);
        assert_eq!(cur["disabledMcpjsonServers"], json!(["mine", "rea"]));
        assert_eq!(cur["theme"], json!("dark")); // своё значение аккаунта
        assert_eq!(n.len(), 1);
        assert_eq!(rec, obj(json!({"disabledMcpjsonServers": ["rea"], "permissions": {"deny": ["Bash(rm:*)"]}})));
        // фрагмент опустел — уходит только своё
        let rec2 = apply(&mut cur, &Map::new(), &rec, "", &mut n);
        assert!(rec2.is_empty());
        assert_eq!(cur, obj(json!({"disabledMcpjsonServers": ["mine"], "theme": "dark", "model": "x"})));
    }

    #[test]
    fn forbidden_keys() {
        let mut m = obj(json!({"permissions": {"defaultMode": "bypassPermissions", "deny": ["x"]},
            "skipDangerousModePermissionPrompt": true, "apiKeyHelper": "x", "hooks": {},
            "env": {"GITHUB_TOKEN": "abc", "LOG": "1"}, "disabledMcpjsonServers": ["rea"]}));
        let mut n = vec![];
        strip(&mut m, "", &mut n);
        assert_eq!(m, obj(json!({"permissions": {"deny": ["x"]}, "env": {"LOG": "1"}, "disabledMcpjsonServers": ["rea"]})));
        assert_eq!(n.len(), 5);
    }
}
