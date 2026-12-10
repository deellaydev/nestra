// Общие MCP-серверы — как правила и скиллы (rules.rs, skills.rs): одно место хранения, nest разносит по аккаунтам.
//   ХРАНЕНИЕ: ~/.config/nest/mcp/<имя>.json (все профили) и ~/.config/nest/mcp-<профиль>/<имя>.json (профиль;
//   при одинаковом имени побеждает профиль). Формат — сервер из .mcp.json:
//     {"type": "stdio", "command": "npx", "args": ["-y", "pkg@1.2.3", "mcp"], "env": {"TOKEN": "${secret:TOKEN}"}}
//     {"type": "http", "url": "https://…", "headers": {"Authorization": "${secret:API}"}}
//   Значения env/headers — только ссылки, не секреты:
//     ${VAR}          — переменная окружения агента;
//     ${secret:KEY}   — файл ~/.local/share/nest/profiles/<профиль>/secrets/KEY (600; кладёт владелец:
//                       `nest mcp secret KEY [--profile П]`) — у каждого профиля свой;
//     ${file:~/путь}  — первая строка файла (владелец держит его сам, права 600);
//     иначе           — обычное значение (не секрет: уровень логов и т.п.).
//   РАСКЛАДКА: Claude — mcpServers (user scope) в .claude.json аккаунта, правка на месте (атомарно, 600);
//   что записал nest — ~/.local/state/nest/mcp/<аккаунт>.json (имя → записанное значение): убираем и
//   обновляем только своё и только если владелец его не менял. Codex — [mcp_servers.<имя>] в
//   CODEX_HOME/config.toml блоком между метками «# nest:mcp begin/end» (текст вне блока не трогаем).
//   Своё имя у аккаунта (сервер, подключённый не nest) побеждает — nest предупреждает.
//   Ссылки на секреты и переменные в конфиг аккаунта не попадают ни значением, ни ссылкой: stdio-сервер с
//   ними запускается через `nest mcp run --profile П <имя>` (подставляет env и делает exec), заголовки http у
//   Claude — через headersHelper `nest mcp headers …`, у Codex — env_http_headers (только ${VAR}).
//   Когда: `nest setup`, `nest account add`, `nest mcp add|rm|sync` и перед каждым запуском агента через nest.
use crate::util::NAME;
use crate::profile::{self, Account};
use crate::rules::conf_dir;
use crate::util::{data_dir, state_dir, tilde};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

// у nestra свой блок в config.toml Codex (~/.codex делят обе сборки)
const BEGIN: &str = if cfg!(feature = "delyos") { "# nest:mcp begin" } else { "# nestra:mcp begin" };
const END: &str = if cfg!(feature = "delyos") { "# nest:mcp end" } else { "# nestra:mcp end" };

// ───────────────────────── хранилище ─────────────────────────

pub fn store(profile: Option<&str>) -> PathBuf {
    match profile {
        None => conf_dir().join("mcp"),
        Some(p) => conf_dir().join(format!("mcp-{p}")),
    }
}

fn valid(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_var(k: &str) -> bool {
    let mut cs = k.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_') && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn level(profile: Option<&str>) -> String {
    match profile { None => "общий (все профили)".into(), Some(p) => format!("профиля «{p}»") }
}

/// Серверы уровня: имя → описание (битые файлы — предупреждение в stderr и пропуск).
pub fn list(profile: Option<&str>) -> BTreeMap<String, Value> {
    let (out, bad) = list_checked(profile);
    for b in bad { eprintln!("{NAME}: {b}"); }
    out
}

/// То же, но битые файлы — списком строк (для экрана: stderr там не виден).
pub fn list_checked(profile: Option<&str>) -> (BTreeMap<String, Value>, Vec<String>) {
    let mut out = BTreeMap::new();
    let mut bad = Vec::new();
    let Ok(rd) = fs::read_dir(store(profile)) else { return (out, bad) };
    for e in rd.flatten() {
        let p = e.path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".json")) else { continue };
        if !valid(name) { continue; }
        match fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            Some(v) if check_spec(&v).is_ok() => { out.insert(name.to_string(), v); }
            Some(v) => bad.push(format!("{}: {} — пропускаю", tilde(&p), check_spec(&v).unwrap_err())),
            None => bad.push(format!("{}: не JSON — пропускаю", tilde(&p))),
        }
    }
    (out, bad)
}

/// Подключит ли nest сервер у Codex-аккаунта: None — да, Some(почему нет).
pub fn codex_skip(name: &str, spec: &Value, profile: &str, acc: &str) -> Option<String> {
    let mut notes = Vec::new();
    match codex_entry(name, spec, profile, &mut notes, acc) {
        Some(_) => None,
        None => Some(notes.join("; ").trim_start_matches("внимание: ").to_string()),
    }
}

/// Что получают аккаунты профиля: общие, поверх — профиля.
pub fn wanted(profile: &str) -> BTreeMap<String, Value> {
    let mut m = list(None);
    m.extend(list(Some(profile)));
    m
}

pub fn kind(spec: &Value) -> &str {
    match spec["type"].as_str() {
        Some(t) => t,
        None if spec.get("url").is_some() => "http",
        None => "stdio",
    }
}

/// Описание годится? (тип, команда/url, env и headers — строки, имена переменных — нормальные)
fn check_spec(v: &Value) -> Result<(), String> {
    if !v.is_object() { return Err("не объект".into()); }
    match kind(v) {
        "stdio" => {
            if v["command"].as_str().map(str::is_empty).unwrap_or(true) { return Err("нет command".into()); }
            if !v["args"].is_null() && !v["args"].as_array().map(|a| a.iter().all(Value::is_string)).unwrap_or(false) {
                return Err("args — не список строк".into());
            }
        }
        "http" | "sse" => if v["url"].as_str().map(str::is_empty).unwrap_or(true) { return Err("нет url".into()); },
        t => return Err(format!("тип «{t}» не знаю (stdio, http, sse)")),
    }
    for k in ["env", "headers"] {
        if v[k].is_null() { continue; }
        let Some(m) = v[k].as_object() else { return Err(format!("{k} — не объект")) };
        for (key, val) in m {
            if !val.is_string() { return Err(format!("{k}.{key} — не строка")); }
            if k == "env" && !valid_var(key) { return Err(format!("env: странное имя «{key}»")); }
            if let Ref::Bad(why) = parse_ref(val.as_str().unwrap_or("")) { return Err(format!("{k}.{key}: {why}")); }
        }
    }
    Ok(())
}

// ───────────────────────── ссылки на значения ─────────────────────────

enum Ref { Lit(String), Var(String), Secret(String), File(String), Bad(String) }

fn parse_ref(s: &str) -> Ref {
    let Some(inner) = s.strip_prefix("${").and_then(|r| r.strip_suffix('}')) else { return Ref::Lit(s.into()) };
    if let Some(k) = inner.strip_prefix("secret:") {
        return if valid_var(k) { Ref::Secret(k.into()) } else { Ref::Bad(format!("имя секрета «{k}»")) };
    }
    if let Some(f) = inner.strip_prefix("file:") {
        return if f.is_empty() { Ref::Bad("пустой путь file:".into()) } else { Ref::File(f.into()) };
    }
    if valid_var(inner) { Ref::Var(inner.into()) } else { Ref::Bad(format!("непонятная ссылка «{s}»")) }
}

/// Папка секретов профиля (700), файл на секрет (600).
pub fn secrets_dir(profile: &str) -> PathBuf {
    data_dir().join("profiles").join(profile).join("secrets")
}

fn first_line(p: &Path) -> Result<String, String> {
    let t = fs::read_to_string(p).map_err(|e| format!("{}: {e}", tilde(p)))?;
    Ok(t.lines().next().unwrap_or("").to_string())
}

/// Значение для запуска сервера (только в обёртке; никуда не печатается).
fn resolve(r: &Ref, profile: &str) -> Result<String, String> {
    match r {
        Ref::Lit(s) => Ok(s.clone()),
        Ref::Var(v) => std::env::var(v).map_err(|_| format!("нет переменной {v} в окружении агента")),
        Ref::Secret(k) => first_line(&secrets_dir(profile).join(k))
            .map_err(|_| format!("нет секрета {k} у профиля {profile} — владелец: {NAME} mcp secret {k} --profile {profile}")),
        Ref::File(f) => first_line(&crate::util::expand(f)),
        Ref::Bad(w) => Err(w.clone()),
    }
}

fn obj<'a>(spec: &'a Value, k: &str) -> Vec<(&'a String, Ref)> {
    spec[k].as_object().map(|m| m.iter().map(|(k, v)| (k, parse_ref(v.as_str().unwrap_or("")))).collect()).unwrap_or_default()
}

/// Ключи env/headers сервера для показа: (ключ, откуда значение: «секрет KEY» / «$VAR» / «файл» / «значение»,
/// имя секрета профиля, если ссылка на него). Значений не возвращает.
pub fn refs(spec: &Value) -> Vec<(String, String, Option<String>)> {
    ["env", "headers"].iter().flat_map(|k| obj(spec, k).into_iter().map(|(key, r)| match r {
        Ref::Secret(s) => (key.clone(), format!("секрет {s}"), Some(s)),
        Ref::Var(v) => (key.clone(), format!("${v}"), None),
        Ref::File(_) => (key.clone(), "файл".into(), None),
        _ => (key.clone(), "значение".into(), None),
    })).collect()
}

fn has_refs(spec: &Value, k: &str) -> bool {
    obj(spec, k).iter().any(|(_, r)| !matches!(r, Ref::Lit(_)))
}

fn literal(spec: &Value, k: &str) -> Map<String, Value> {
    obj(spec, k).into_iter().filter_map(|(k, r)| match r { Ref::Lit(s) => Some((k.clone(), json!(s))), _ => None }).collect()
}

fn exe() -> String {
    crate::util::nest_bin()
}

pub fn args_of(spec: &Value) -> Vec<String> {
    spec["args"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

fn runner(cmd: &str) -> bool {
    matches!(Path::new(cmd).file_name().and_then(|n| n.to_str()), Some("npx" | "bunx" | "uvx" | "pnpx" | "pipx" | "pnpm" | "docker"))
}

// ───────────────────────── Claude: .claude.json ─────────────────────────

/// Запись для mcpServers аккаунта Claude.
fn claude_entry(name: &str, spec: &Value, profile: &str) -> Value {
    match kind(spec) {
        "stdio" if has_refs(spec, "env") => json!({"type": "stdio", "command": exe(),
            "args": ["mcp", "run", "--profile", profile, name], "env": {}}),
        "stdio" => json!({"type": "stdio", "command": spec["command"], "args": args_of(spec), "env": literal(spec, "env")}),
        t => {
            let mut e = json!({"type": t, "url": spec["url"]});
            let lit = literal(spec, "headers");
            if !lit.is_empty() { e["headers"] = Value::Object(lit); }
            if has_refs(spec, "headers") {
                e["headersHelper"] = json!(format!("'{}' mcp headers --profile {profile} {name}", exe()));
            }
            e
        }
    }
}

fn record_file(acc: &Account) -> PathBuf {
    state_dir().join("mcp").join(format!("{}.json", acc.name))
}

fn read_record(acc: &Account) -> Map<String, Value> {
    fs::read_to_string(record_file(acc)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn save_record(acc: &Account, rec: &Map<String, Value>) {
    let f = record_file(acc);
    if rec.is_empty() { let _ = fs::remove_file(&f); return; }
    let _ = fs::create_dir_all(f.parent().unwrap());
    let _ = fs::write(&f, serde_json::to_string_pretty(rec).unwrap_or_default());
}

/// Записать файл атомарно: временный рядом (с правами mode) → rename.
pub fn write_atomic(path: &Path, text: &str, mode: u32) -> Result<(), String> {
    // в доме изолированного агента — от его имени (права — по umask агента, 660; секретов в этих файлах нет)
    if crate::iso::owner_of(path).is_some() { return crate::iso::write(path, text).map_err(|e| format!("{}: {e}", tilde(path))); }
    let tmp = path.with_extension("nest-tmp");
    fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("{}: {e}", tilde(&tmp)))?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode));
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", tilde(path)))
}

pub fn mtime(p: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn sync_claude(acc: &Account, remove: bool, notes: &mut Vec<String>) -> Result<(), String> {
    let want: BTreeMap<String, Value> = if remove { BTreeMap::new() } else {
        wanted(&acc.profile).iter().map(|(n, s)| (n.clone(), claude_entry(n, s, &acc.profile))).collect()
    };
    let mut rec = read_record(acc);
    if want.is_empty() && rec.is_empty() { return Ok(()); }
    if !acc.config_dir().is_dir() { return Ok(()); }
    let path = acc.claude_json();
    // Claude сам пишет этот файл, пока работает: если он поменялся между чтением и записью — ещё раз
    for _ in 0..3 {
        let before = mtime(&path);
        let text = crate::iso::read(&path).unwrap_or_else(|_| "{}".into());
        let mut v: Value = serde_json::from_str(&text).map_err(|e| format!("{} не разобрать ({e}) — MCP не трогаю", tilde(&path)))?;
        if !v.is_object() { return Err(format!("{}: не объект — MCP не трогаю", tilde(&path))); }
        if !v["mcpServers"].is_object() { v["mcpServers"] = json!({}); }
        let servers = v["mcpServers"].as_object_mut().unwrap();
        let mut new_rec = Map::new();
        let mut changed = Vec::new();
        let mut warn = Vec::new();
        for (name, was) in &rec {
            if want.contains_key(name) { continue; }
            match servers.get(name) {
                Some(cur) if cur == was => { servers.remove(name); changed.push(format!("−{name}")); }
                Some(_) => warn.push(format!("{name}: изменён в аккаунте вручную — оставлен как есть")),
                None => {}
            }
        }
        for (name, w) in &want {
            match servers.get(name) {
                None => { servers.insert(name.clone(), w.clone()); changed.push(format!("+{name}")); new_rec.insert(name.clone(), w.clone()); }
                Some(cur) if cur == w => { new_rec.insert(name.clone(), w.clone()); }
                Some(cur) if rec.get(name) == Some(cur) => {
                    servers.insert(name.clone(), w.clone()); changed.push(format!("~{name}")); new_rec.insert(name.clone(), w.clone());
                }
                Some(_) if rec.contains_key(name) => warn.push(format!("{name}: изменён в аккаунте вручную — {NAME} его больше не трогает")),
                Some(_) => warn.push(format!("{name}: у аккаунта свой сервер с этим именем — он и остаётся")),
            }
        }
        if !changed.is_empty() {
            if mtime(&path) != before { continue; }
            let mode = fs::metadata(&path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600) | 0o600;
            write_atomic(&path, &serde_json::to_string_pretty(&v).unwrap_or_default(), mode & 0o700 | 0o600)?;
            notes.push(format!("MCP: {} ({}): {}", tilde(&path), acc.name, changed.join(" ")));
        }
        for w in warn { notes.push(format!("внимание: MCP у аккаунта {}: {w}", acc.name)); }
        rec = new_rec;
        save_record(acc, &rec);
        return Ok(());
    }
    Err(format!("{}: Claude всё время его пишет — MCP разложу в следующий раз", tilde(&path)))
}

// ───────────────────────── Codex: config.toml ─────────────────────────

fn q(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => o.push_str(&format!("\\u{:04X}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn toml_list(v: &[String]) -> String {
    format!("[{}]", v.iter().map(|s| q(s)).collect::<Vec<_>>().join(", "))
}

fn toml_table(m: &[(String, String)]) -> String {
    format!("{{ {} }}", m.iter().map(|(k, v)| format!("{} = {}", q(k), q(v))).collect::<Vec<_>>().join(", "))
}

/// Таблица [mcp_servers.<имя>] для Codex; None — у Codex так нельзя (причина — в notes).
fn codex_entry(name: &str, spec: &Value, profile: &str, notes: &mut Vec<String>, acc: &str) -> Option<String> {
    let mut t = format!("[mcp_servers.{name}]\n");
    match kind(spec) {
        "stdio" => {
            if has_refs(spec, "env") {
                t.push_str(&format!("command = {}\nargs = {}\n", q(&exe()), toml_list(&["mcp".into(), "run".into(), "--profile".into(), profile.into(), name.into()])));
            } else {
                t.push_str(&format!("command = {}\n", q(spec["command"].as_str().unwrap_or(""))));
                let a = args_of(spec);
                if !a.is_empty() { t.push_str(&format!("args = {}\n", toml_list(&a))); }
            }
            let lit: Vec<(String, String)> = literal(spec, "env").into_iter().map(|(k, v)| (k, v.as_str().unwrap_or("").to_string())).collect();
            if !lit.is_empty() { t.push_str(&format!("env = {}\n", toml_table(&lit))); }
            // Codex даёт серверу урезанное окружение: переменные, на которые ссылается описание, — пропустить
            let vars: Vec<String> = obj(spec, "env").into_iter().filter_map(|(_, r)| match r { Ref::Var(v) => Some(v), _ => None }).collect();
            if !vars.is_empty() { t.push_str(&format!("env_vars = {}\n", toml_list(&vars))); }
            if runner(spec["command"].as_str().unwrap_or("")) { t.push_str("startup_timeout_sec = 60\n"); }
        }
        "http" => {
            t.push_str(&format!("url = {}\n", q(spec["url"].as_str().unwrap_or(""))));
            let mut lit = Vec::new();
            let mut envh = Vec::new();
            for (k, r) in obj(spec, "headers") {
                match r {
                    Ref::Lit(v) => lit.push((k.clone(), v)),
                    Ref::Var(v) => envh.push((k.clone(), v)),
                    _ => { notes.push(format!("внимание: MCP {name} у Codex-аккаунта {acc}: заголовок {k} из секрета Codex не умеет — только ${{ПЕРЕМЕННАЯ}}; сервер не подключён")); return None; }
                }
            }
            if !lit.is_empty() { t.push_str(&format!("http_headers = {}\n", toml_table(&lit))); }
            if !envh.is_empty() { t.push_str(&format!("env_http_headers = {}\n", toml_table(&envh))); }
        }
        _ => { notes.push(format!("внимание: MCP {name}: sse у Codex нет — у аккаунта {acc} не подключён")); return None; }
    }
    Some(t)
}

/// Текст config.toml → (до блока, блок без меток, после блока).
fn split_block(text: &str) -> (String, Option<String>, String) {
    let (mut pre, mut mid, mut post) = (String::new(), String::new(), String::new());
    let mut state = 0; // 0 до, 1 внутри, 2 после
    for l in text.split_inclusive('\n') {
        match state {
            0 if l.trim_end() .starts_with(BEGIN) => state = 1,
            0 => pre.push_str(l),
            1 if l.trim_end() == END => state = 2,
            1 => mid.push_str(l),
            _ => post.push_str(l),
        }
    }
    if state == 1 { return (text.to_string(), None, String::new()); } // нет конца — блок не наш, не трогаем
    if state == 0 { return (pre, None, post); }
    (pre, Some(mid), post)
}

fn sync_codex(acc: &Account, remove: bool, notes: &mut Vec<String>) -> Result<(), String> {
    let dir = acc.config_dir();
    if !dir.is_dir() { return Ok(()); }
    let path = dir.join("config.toml");
    let text = crate::iso::read(&path).unwrap_or_default();
    let want = if remove { BTreeMap::new() } else { wanted(&acc.profile) };
    let (pre, old, post) = split_block(&text);
    if old.is_none() && want.is_empty() { return Ok(()); }
    if text.contains(BEGIN) && old.is_none() { return Err(format!("{}: метка «{BEGIN}» без конца — MCP не трогаю", tilde(&path))); }
    let own: BTreeSet<String> = crate::mcp::codex_text(&format!("{pre}{post}")).into_iter().map(|s| s.name).collect();
    let mut block = String::new();
    for (name, spec) in &want {
        if own.contains(name) {
            notes.push(format!("внимание: MCP у аккаунта {}: {name} — свой сервер в config.toml, он и остаётся", acc.name));
            continue;
        }
        if let Some(t) = codex_entry(name, spec, &acc.profile, notes, &acc.name) {
            if !block.is_empty() { block.push('\n'); }
            block.push_str(&t);
        }
    }
    let old = old.unwrap_or_default();
    if old == block { return Ok(()); }
    let names = |s: &str| crate::mcp::codex_text(s).into_iter().map(|s| s.name).collect::<BTreeSet<_>>();
    let (was, now) = (names(&old), names(&block));
    let mut ch: Vec<String> = was.difference(&now).map(|n| format!("−{n}")).collect();
    ch.extend(now.difference(&was).map(|n| format!("+{n}")));
    if ch.is_empty() { ch.push("~".into()); }
    let mut out = pre;
    if !block.is_empty() {
        if !out.is_empty() && !out.ends_with("\n\n") { out.push_str(if out.ends_with('\n') { "\n" } else { "\n\n" }); }
        out.push_str(&format!("{BEGIN} — общие MCP-серверы {NAME} ({NAME} mcp); правит {NAME}, свои пиши вне блока\n{block}{END}\n"));
    } else {
        while out.ends_with("\n\n") { out.pop(); }
    }
    out.push_str(&post);
    let mode = fs::metadata(&path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600);
    write_atomic(&path, &out, mode)?;
    notes.push(format!("MCP: {} ({}): {}", tilde(&path), acc.name, ch.join(" ")));
    Ok(())
}

/// Имена серверов, которые у аккаунта поставил nest (для показа).
pub fn managed(acc: &Account) -> BTreeSet<String> {
    if acc.agent == "codex" {
        let text = fs::read_to_string(acc.config_dir().join("config.toml")).unwrap_or_default();
        return split_block(&text).1.map(|b| crate::mcp::codex_text(&b).into_iter().map(|s| s.name).collect()).unwrap_or_default();
    }
    read_record(acc).keys().cloned().collect()
}

// ───────────────────────── sync ─────────────────────────

/// Разложить общие и профильные MCP в аккаунт (remove — убрать всё, что ставил nest). Возвращает строки
/// для печати (что поменялось, предупреждения); ошибки — тоже строкой.
pub fn sync(acc: &Account, remove: bool) -> Vec<String> {
    let mut notes = Vec::new();
    let r = if acc.agent == "codex" { sync_codex(acc, remove, &mut notes) } else { sync_claude(acc, remove, &mut notes) };
    if let Err(e) = r { notes.push(format!("{NAME}: MCP: {e}")); }
    notes
}

pub fn sync_print(acc: &Account, remove: bool) {
    for n in sync(acc, remove) {
        if n.starts_with("внимание") || n.starts_with(&format!("{NAME}:")) { eprintln!("{n}"); } else { println!("{n}"); }
    }
}

fn sync_all() {
    for acc in profile::accounts() { sync_print(&acc, false); }
}

// ───────────────────────── проверка ─────────────────────────

/// Похоже на секрет прямо в аргументах? (длинная строка без пробелов из букв-цифр, или --token=…)
pub fn secretish(a: &str) -> bool {
    let l = a.to_lowercase();
    let flag = ["token", "secret", "password", "passwd", "api-key", "apikey", "api_key", "bearer"].iter().any(|k| l.contains(k));
    (flag && a.contains('=')) || (a.len() >= 24 && !a.contains('/') && !a.contains(' ') && a.chars().filter(|c| c.is_ascii_digit()).count() >= 4
        && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)))
}

/// Аргумент для показа: похожее на секрет — скрыто.
pub fn show_arg(a: &str) -> String {
    if secretish(a) { "«скрыто»".into() } else { a.to_string() }
}

/// Команда сервера одной строкой (для показа).
pub fn describe(spec: &Value) -> String {
    match kind(spec) {
        "stdio" => {
            let mut s = spec["command"].as_str().unwrap_or("").to_string();
            for a in args_of(spec) { s.push(' '); s.push_str(&show_arg(&a)); }
            s
        }
        t => format!("{t} {}", spec["url"].as_str().unwrap_or("").split('?').next().unwrap_or("")),
    }
}

/// Версия пакета закреплена точно (1.2.3, 1.2.3-beta.1; не latest, не ^1, не диапазон)?
fn exact(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// Пакет, который запустит npx/uvx/…, и закреплена ли версия.
pub fn package(cmd: &str, args: &[String]) -> Option<(String, bool)> {
    let base = Path::new(cmd).file_name()?.to_str()?;
    let mut it = args.iter().map(String::as_str).peekable();
    let mut pkg_flag = None;
    match base {
        "pnpm" | "pipx" => { if it.next()? != if base == "pnpm" { "dlx" } else { "run" } { return None; } }
        "npx" | "bunx" | "pnpx" | "uvx" => {}
        _ => return None,
    }
    let mut first = None;
    while let Some(a) = it.next() {
        if a == "-p" || a == "--package" || a == "--from" { pkg_flag = it.next().map(str::to_string); continue; }
        if let Some(p) = a.strip_prefix("--package=").or_else(|| a.strip_prefix("--from=")) { pkg_flag = Some(p.into()); continue; }
        if a.starts_with('-') { continue; }
        first = Some(a.to_string());
        break;
    }
    let pkg = pkg_flag.or(first)?;
    let ver = if base == "uvx" || base == "pipx" {
        pkg.split_once("==").map(|x| x.1.to_string()).or_else(|| pkg.rsplit_once('@').map(|x| x.1.to_string()))
    } else {
        pkg.get(1..).and_then(|r| r.rsplit_once('@')).map(|x| x.1.to_string())
    };
    let ok = ver.as_deref().map(exact).unwrap_or(false);
    Some((pkg, ok))
}

fn which(cmd: &str) -> Option<PathBuf> {
    if cmd.contains('/') { let p = crate::util::expand(cmd); return p.is_file().then_some(p); }
    std::env::var_os("PATH").and_then(|ps| std::env::split_paths(&ps).map(|d| d.join(cmd)).find(|p| p.is_file()))
}

/// Отчёт перед добавлением: строки, «!» — на что посмотреть.
pub fn review(name: &str, spec: &Value, prof: Option<&str>) -> Vec<String> {
    let mut out = vec![format!("сервер {name} ({}): {}", kind(spec), describe(spec))];
    match kind(spec) {
        "stdio" => {
            let cmd = spec["command"].as_str().unwrap_or("");
            let args = args_of(spec);
            match which(cmd) {
                Some(p) => out.push(format!("команда: {}", tilde(&p))),
                None => out.push(format!("! команды «{cmd}» нет (в PATH) — сервер не запустится, пока её не поставят")),
            }
            if let Some((pkg, ok)) = package(cmd, &args) {
                if ok { out.push(format!("пакет {pkg} — версия закреплена")); }
                else { out.push(format!("! пакет {pkg} — версия НЕ закреплена: каждый запуск может скачать новую (и чужую, если пакет угонят) — укажи @x.y.z")); }
                let base = Path::new(cmd).file_name().and_then(|n| n.to_str()).unwrap_or("");
                if base == "npx" && !args.iter().any(|a| a == "-y" || a == "--yes") {
                    out.push("! npx без -y спросит «Ok to proceed?» — сервер повиснет на старте".into());
                }
                out.push("пакет скачивается из сети при первом запуске (npm/PyPI) и исполняется с правами агента".into());
            }
            let base = Path::new(cmd).file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(base, "sh" | "bash" | "zsh" | "dash") { out.push("! команда через оболочку — прочитай, что именно она делает".into()); }
            if base == "docker" {
                let img = args.iter().find(|a| a.contains(':') || a.contains('@'));
                if !img.map(|i| i.contains("@sha256:") || !i.ends_with(":latest")).unwrap_or(false) {
                    out.push("! образ docker без закреплённого тега/дайджеста".into());
                }
            }
            if args.iter().any(|a| a.contains("curl") || a.contains("wget") || a.contains("| sh") || a.contains("|sh") || a == "sudo") {
                out.push("! в аргументах скачивание/sudo/| sh".into());
            }
            if args.iter().any(|a| secretish(a)) { out.push("! похоже, в аргументах секрет — вынеси в env: --env KEY=secret".into()); }
        }
        _ => {
            let url = spec["url"].as_str().unwrap_or("");
            let host = url.split("://").nth(1).unwrap_or("").split(['/', '?']).next().unwrap_or("");
            if url.starts_with("http://") && !host.starts_with("localhost") && !host.starts_with("127.") {
                out.push(format!("! {host} без TLS (http://) — заголовки и данные идут открытым текстом"));
            } else {
                out.push(format!("сервер в сети: {host} — ему уходят запросы агента и данные из них"));
            }
            if url.contains('?') { out.push("! в адресе есть параметры (?…) — не ключ ли там? Ключ — в заголовок".into()); }
            if kind(spec) == "sse" { out.push("sse у Codex нет — подключится только у Claude".into()); }
        }
    }
    let profiles: Vec<String> = match prof { Some(p) => vec![p.to_string()], None => profile::all().into_iter().map(|p| p.name).collect() };
    for k in ["env", "headers"] {
        for (key, r) in obj(spec, k) {
            let what = if k == "env" { "env" } else { "заголовок" };
            match r {
                Ref::Lit(_) => out.push(format!("{what} {key} — значение в файле открытым текстом (секрет? тогда {key}=secret)")),
                Ref::Var(v) => out.push(format!("{what} {key} ← переменная {v} из окружения агента")),
                Ref::File(f) => out.push(format!("{what} {key} ← файл {f}{}", file_note(&crate::util::expand(&f)))),
                Ref::Secret(s) => {
                    let missing: Vec<&String> = profiles.iter().filter(|p| !secrets_dir(p).join(&s).is_file()).collect();
                    out.push(format!("{what} {key} ← секрет профиля {s}{}", if missing.is_empty() { String::new() } else {
                        format!(" — ! нет у: {} ({NAME} mcp secret {s} --profile …)", missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")) }));
                    if k == "headers" { out.push("  (у Codex заголовок из секрета не подключить — только у Claude)".into()); }
                }
                Ref::Bad(w) => out.push(format!("! {what} {key}: {w}")),
            }
        }
    }
    out
}

fn file_note(p: &Path) -> String {
    match fs::metadata(p) {
        Err(_) => " — ! файла нет".into(),
        Ok(m) if m.permissions().mode() & 0o077 != 0 => format!(" — ! права {:o}: читают другие (chmod 600)", m.permissions().mode() & 0o777),
        Ok(_) => String::new(),
    }
}

fn confirm(q: &str, yes: bool) -> bool {
    if yes { return true; }
    if !std::io::stdin().is_terminal() {
        eprintln!("{NAME}: нужно подтверждение — запусти в терминале или с -y (после проверки)");
        return false;
    }
    print!("{q} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    let _ = std::io::stdin().lock().read_line(&mut s);
    matches!(s.trim(), "y" | "Y" | "д" | "Д" | "yes" | "да")
}

// ───────────────────────── обёртка запуска ─────────────────────────

/// `nest mcp run --profile П <имя>`: подставить env из ссылок и exec команды сервера. Сообщения — только в stderr
/// (stdout у stdio-сервера — протокол).
fn run(profile: &str, name: &str) -> i32 {
    let Some(spec) = wanted(profile).remove(name) else { eprintln!("{NAME} mcp run: нет сервера «{name}» у профиля {profile}"); return 1; };
    let mut cmd = std::process::Command::new(spec["command"].as_str().unwrap_or(""));
    cmd.args(args_of(&spec));
    for (k, r) in obj(&spec, "env") {
        match resolve(&r, profile) {
            Ok(v) => { cmd.env(k, v); }
            Err(e) => { eprintln!("{NAME} mcp run {name}: {k}: {e}"); return 1; }
        }
    }
    use std::os::unix::process::CommandExt;
    let e = cmd.exec();
    eprintln!("{NAME} mcp run {name}: {e}");
    127
}

/// `nest mcp headers --profile П <имя>` — headersHelper Claude: JSON заголовков в stdout (его читает Claude).
fn headers(profile: &str, name: &str) -> i32 {
    let Some(spec) = wanted(profile).remove(name) else { eprintln!("{NAME} mcp headers: нет сервера «{name}»"); return 1; };
    let mut m = Map::new();
    for (k, r) in obj(&spec, "headers") {
        match resolve(&r, profile) {
            Ok(v) => { m.insert(k.clone(), json!(v)); }
            Err(e) => { eprintln!("{NAME} mcp headers {name}: {k}: {e}"); return 1; }
        }
    }
    println!("{}", Value::Object(m));
    0
}

// ───────────────────────── секреты ─────────────────────────

/// Прочитать строку с терминала без эха (stty), иначе — из stdin (можно `… | nest mcp secret K`).
fn read_secret(prompt: &str) -> Result<String, String> {
    let mut s = String::new();
    if std::io::stdin().is_terminal() {
        eprint!("{prompt}");
        let stty = |a: &str| std::process::Command::new("stty").arg(a).stdin(std::process::Stdio::inherit()).status();
        let _ = stty("-echo");
        let r = std::io::stdin().lock().read_line(&mut s);
        let _ = stty("echo");
        eprintln!();
        r.map_err(|e| e.to_string())?;
    } else {
        std::io::stdin().read_to_string(&mut s).map_err(|e| e.to_string())?;
    }
    Ok(s.lines().next().unwrap_or("").to_string())
}

/// Только с терминала (токен входа): без терминала — отказ, из stdin не читаем.
pub fn read_secret_tty(prompt: &str) -> Result<String, String> {
    if !std::io::stdin().is_terminal() { return Err("нужен терминал: ввод скрытый, из stdin не читаю".into()); }
    read_secret(prompt)
}

fn secret(key: &str, prof: &str, rm: bool) -> Result<(), String> {
    if !valid_var(key) { return Err(format!("имя секрета «{key}»: латиница, цифры, _")); }
    let dir = secrets_dir(prof);
    let f = dir.join(key);
    if rm {
        fs::remove_file(&f).map_err(|e| format!("{}: {e}", tilde(&f)))?;
        println!("секрет {key} профиля {prof} удалён");
        return Ok(());
    }
    let v = read_secret(&format!("{key} для профиля {prof} (ввод не виден): "))?;
    if v.is_empty() { return Err("пусто — ничего не записал".into()); }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    write_atomic(&f, &format!("{v}\n"), 0o600)?;
    println!("секрет {key} профиля {prof} сохранён: {} (600; значение не показываю)", tilde(&f));
    Ok(())
}

// ───────────────────────── команды ─────────────────────────

struct Args { pos: Vec<String>, profile: Option<String>, yes: bool, rm: bool, url: String, typ: String,
              env: Vec<(String, String)>, headers: Vec<(String, String)>, cmd: Vec<String> }

fn parse(rest: &[&str]) -> Result<Args, String> {
    let mut a = Args { pos: vec![], profile: None, yes: false, rm: false, url: String::new(), typ: String::new(),
                       env: vec![], headers: vec![], cmd: vec![] };
    let mut i = 0;
    // значение ссылки: «secret» — ${secret:KEY}, без «=» — ${KEY} (переменная окружения)
    let kv = |s: &str| -> (String, String) {
        match s.split_once('=') {
            Some((k, "secret")) => (k.to_string(), format!("${{secret:{k}}}")),
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (s.to_string(), format!("${{{s}}}")),
        }
    };
    while i < rest.len() {
        match (rest[i], rest.get(i + 1)) {
            ("--", _) => { a.cmd = rest[i + 1..].iter().map(|s| s.to_string()).collect(); break; }
            ("--profile", Some(p)) => { a.profile = Some(p.to_string()); i += 1; }
            ("--url", Some(u)) => { a.url = u.to_string(); i += 1; }
            ("--type", Some(t)) => { a.typ = t.to_string(); i += 1; }
            ("--env", Some(e)) => { a.env.push(kv(e)); i += 1; }
            ("--header", Some(h)) => {
                let (k, v) = match h.split_once(['=', ':']) {
                    Some((k, "secret")) => (k.trim().to_string(), format!("${{secret:{}}}", k.trim().replace('-', "_").to_uppercase())),
                    Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
                    None => return Err(format!("--header {h}: нужно Имя=значение")),
                };
                a.headers.push((k, v)); i += 1;
            }
            ("-y" | "--yes", _) => a.yes = true,
            ("--rm", _) => a.rm = true,
            (k, _) if k.starts_with("--") => return Err(format!("не знаю «{k}»")),
            (k, _) => a.pos.push(k.to_string()),
        }
        i += 1;
    }
    if let Some(p) = &a.profile {
        if !profile::exists(p) { return Err(format!("нет профиля «{p}»")); }
    }
    Ok(a)
}

fn add(name: &str, a: &Args) -> Result<(), String> {
    if !valid(name) { return Err(format!("имя «{name}»: латиница, цифры, - и _")); }
    let prof = a.profile.as_deref();
    let mut spec = if !a.url.is_empty() {
        if !a.cmd.is_empty() { return Err("либо --url, либо -- команда".into()); }
        if !a.env.is_empty() { return Err("--env — для stdio; у http — --header".into()); }
        let t = if a.typ.is_empty() { "http" } else { a.typ.as_str() };
        json!({"type": t, "url": a.url})
    } else {
        let Some((c, args)) = a.cmd.split_first() else { return Err(format!("нужна команда: {NAME} mcp add <имя> -- <команда> <аргументы…> или --url")) };
        if !a.headers.is_empty() { return Err("--header — для http".into()); }
        json!({"type": "stdio", "command": c, "args": args})
    };
    if !a.env.is_empty() { spec["env"] = Value::Object(a.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect()); }
    if !a.headers.is_empty() { spec["headers"] = Value::Object(a.headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect()); }
    check_spec(&spec)?;
    println!("проверка — {}:", level(prof));
    for l in review(name, &spec, prof) { println!("  {l}"); }
    let f = store(prof).join(format!("{name}.json"));
    if let Some(old) = fs::read_to_string(&f).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        if old == spec { println!("уже так — раскладываю по аккаунтам"); sync_all(); return Ok(()); }
        println!("  заменит прежний: {}", describe(&old));
    }
    if prof.is_none() {
        for p in profile::all() {
            if store(Some(&p.name)).join(format!("{name}.json")).is_file() {
                println!("  у профиля {} свой {name} — там останется он", p.name);
            }
        }
    }
    if !confirm(&format!("добавить {name} ({}) во все аккаунты{}?", level(prof), prof.map(|p| format!(" профиля {p}")).unwrap_or_default()), a.yes) {
        return Err("не добавлен".into());
    }
    fs::create_dir_all(store(prof)).map_err(|e| e.to_string())?;
    write_atomic(&f, &format!("{}\n", serde_json::to_string_pretty(&spec).unwrap_or_default()), 0o644)?;
    println!("{}", tilde(&f));
    sync_all();
    Ok(())
}

fn rm(name: &str, prof: Option<&str>) -> Result<(), String> {
    let f = store(prof).join(format!("{name}.json"));
    if !f.is_file() { return Err(format!("нет {name} ({})", level(prof))); }
    fs::remove_file(&f).map_err(|e| e.to_string())?;
    println!("убран {name} ({})", level(prof));
    sync_all();
    Ok(())
}

/// Уровни «общие» и «профиля» для `nest mcp` и экрана в TUI.
pub fn levels_report(p: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (lvl, title) in [(None, "общие (все профили)"), (Some(p), "профиля")] {
        let l = list(lvl);
        out.push(format!("  {title} — {}{}", tilde(&store(lvl)), if l.is_empty() { ": нет" } else { "" }));
        for (n, s) in &l {
            let mut line = format!("    {NAME}     {n} {} · {}", kind(s), describe(s));
            let keys: Vec<String> = ["env", "headers"].iter().flat_map(|k| obj(s, k).into_iter().map(|(k, r)| match r {
                Ref::Secret(_) => format!("{k}←секрет"), Ref::Var(v) => format!("{k}←${v}"), Ref::File(_) => format!("{k}←файл"), _ => k.clone(),
            })).collect();
            if !keys.is_empty() { line.push_str(&format!(" · ключи: {}", keys.join(", "))); }
            if lvl.is_none() && store(Some(p)).join(format!("{n}.json")).is_file() { line.push_str(" (у профиля свой)"); }
            out.push(line);
        }
    }
    out
}

/// Для экрана профилей: «MCP: rea, obscura».
pub fn summary(profile: &str) -> String {
    let w = wanted(profile);
    if w.is_empty() { "MCP: —".into() } else { format!("MCP: {}", w.keys().cloned().collect::<Vec<_>>().join(", ")) }
}

/// `nest mcp add|rm|sync|secret|run|headers …` (показ — mcp::cli).
pub fn cli(cmd: &str, rest: &[&str]) -> i32 {
    let a = match parse(rest) {
        Ok(a) => a,
        Err(e) => { eprintln!("{NAME}: mcp: {e}"); return 2; }
    };
    let prof = a.profile.as_deref();
    let r = match (cmd, a.pos.as_slice()) {
        ("add", [name]) => add(name, &a),
        ("rm", [name]) => rm(name, prof),
        ("sync", []) => { sync_all(); Ok(()) }
        ("secret", [key]) => secret(key, prof.unwrap_or(profile::DEFAULT), a.rm),
        ("run", [name]) => return run(prof.unwrap_or(profile::DEFAULT), name),
        ("headers", [name]) => return headers(prof.unwrap_or(profile::DEFAULT), name),
        _ => Err(format!("не понял: {NAME} mcp {cmd} {}", rest.join(" "))),
    };
    match r {
        Ok(()) => 0,
        Err(e) => { eprintln!("{NAME}: mcp: {e}"); 1 }
    }
}
