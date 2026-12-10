// MCP-серверы агентов: показать, у кого что подключено. Свои подключают сами агенты
// (`claude mcp add`, у Codex — config.toml), обычно бот по просьбе владельца. Общие (все аккаунты или профиль)
// хранит и раскладывает nest — mcpsync.rs; здесь они видны уровнями «общие»/«профиля» и пометкой «nest».
//   Claude, -s user    — mcpServers в .claude.json аккаунта (CLAUDE_CONFIG_DIR, у стандартного ~/.claude.json)
//   Claude, -s local   — projects["<папка>"].mcpServers там же (только этот аккаунт и эта папка)
//   Claude, -s project — <папка>/.mcp.json (всем, кто работает в папке; Claude спрашивает одобрения)
//   Codex              — [mcp_servers.<имя>] в CODEX_HOME/config.toml и <папка>/.codex/config.toml
// Значения env, headers, токены и аргументы не читаем в вывод — только имя сервера, тип (stdio/http/sse)
// и ИМЕНА ключей env/headers (чтобы было видно, что серверу нужно).
use crate::util::NAME;
use crate::profile::Account;
use crate::reg;
use crate::util::{expand, tilde};
use serde_json::Value;
use std::fs;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Server {
    pub name: String,
    pub kind: String,      // stdio | http | sse | ?
    pub keys: Vec<String>, // имена ключей env / headers — без значений
    pub note: String,      // «выкл», «ждёт одобрения» (.mcp.json, который Claude ещё не разрешил)
    pub cmd: String,       // команда (stdio) или url без параметров — для показа (nest atlas)
    pub args: Vec<String>, // аргументы команды — показывать только через mcpsync::show_arg (похожее на секрет скрыто)
}

impl Server {
    /// «github http · env: GITHUB_TOKEN (ждёт одобрения)»
    pub fn line(&self) -> String {
        let mut s = format!("{} {}", self.name, self.kind);
        if !self.keys.is_empty() { s.push_str(&format!(" · ключи: {}", self.keys.join(", "))); }
        if !self.note.is_empty() { s.push_str(&format!(" ({})", self.note)); }
        s
    }
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_str(&crate::iso::read_text(p, 64 << 20)?).ok() // .claude.json аккаунта бывает большим
}

/// mcpServers Claude: {"имя": {"type"?, "command"?, "url"?, "env"?, "headers"?}}. Значения не трогаем.
fn claude_servers(v: &Value) -> Vec<Server> {
    let Some(o) = v.as_object() else { return vec![] };
    o.iter().map(|(name, s)| {
        let kind = match s["type"].as_str() {
            Some(t) => t.to_string(),
            None if s.get("command").is_some() => "stdio".into(),
            None if s.get("url").is_some() => "http".into(),
            None => "?".into(),
        };
        let mut keys: Vec<String> = Vec::new();
        for k in ["env", "headers"] {
            if let Some(m) = s[k].as_object() { keys.extend(m.keys().cloned()); }
        }
        let cmd = s["command"].as_str().map(str::to_string)
            .or_else(|| s["url"].as_str().map(|u| u.split('?').next().unwrap_or("").to_string())).unwrap_or_default();
        let args = s["args"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
        Server { name: name.clone(), kind, keys, note: String::new(), cmd, args }
    }).collect()
}

/// Ключи встроенной таблицы TOML «{ A = "…", B = "…" }» — без значений.
fn inline_keys(s: &str) -> Vec<String> {
    let Some(start) = s.find('{') else { return vec![] };
    let mut out = Vec::new();
    let mut key = String::new();
    let mut want_key = true;
    let mut quote: Option<char> = None;
    for c in s[start + 1..].chars() {
        if let Some(q) = quote {
            if c == q { quote = None; } else if want_key { key.push(c); }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '=' if want_key => { out.push(key.trim().to_string()); key.clear(); want_key = false; }
            ',' => want_key = true,
            '}' => break,
            _ if want_key => key.push(c),
            _ => {}
        }
    }
    out.retain(|k| !k.is_empty());
    out
}

/// Части заголовка таблицы TOML: mcp_servers."a.b".env → [mcp_servers, a.b, env].
fn toml_path(h: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut quote: Option<char> = None;
    for c in h.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => parts.last_mut().unwrap().push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, '.') => parts.push(String::new()),
            (None, c) if !c.is_whitespace() => parts.last_mut().unwrap().push(c),
            _ => {}
        }
    }
    parts
}

/// Строка TOML «"…"» / «'…'» → текст (экранирование — только \" и \\; для показа хватает).
fn toml_str(v: &str) -> String {
    let v = v.trim();
    let q = v.chars().next().unwrap_or(' ');
    if q != '"' && q != '\'' { return v.split('#').next().unwrap_or("").trim().to_string(); }
    let mut out = String::new();
    let mut esc = false;
    for c in v[1..].chars() {
        if esc { out.push(c); esc = false; continue; }
        if c == '\\' && q == '"' { esc = true; continue; }
        if c == q { break; }
        out.push(c);
    }
    out
}

/// Массив строк TOML в одну строку: ["-y", "pkg@1"] → [-y, pkg@1].
fn toml_strs(v: &str) -> Vec<String> {
    let v = v.trim();
    let Some(inner) = v.strip_prefix('[') else { return vec![] };
    let mut out = Vec::new();
    let mut rest = inner;
    loop {
        rest = rest.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
        if rest.is_empty() || rest.starts_with(']') { break; }
        let q = rest.chars().next().unwrap();
        if q != '"' && q != '\'' { break; }
        let item = toml_str(rest);
        // пропустить строку целиком (с учётом экранирования)
        let mut esc = false;
        let mut end = rest.len();
        for (i, c) in rest.char_indices().skip(1) {
            if esc { esc = false; continue; }
            if c == '\\' && q == '"' { esc = true; continue; }
            if c == q { end = i + 1; break; }
        }
        out.push(item);
        rest = &rest[end..];
    }
    out
}

/// [mcp_servers.<имя>] из config.toml Codex: command → stdio, url → http; env / http_headers /
/// env_http_headers — только имена ключей; enabled = false — «выкл». Свой маленький разбор, без зависимостей.
fn codex_servers(p: &Path) -> Vec<Server> {
    crate::iso::read_text(p, 4 << 20).map(|t| codex_text(&t)).unwrap_or_default()
}

pub fn codex_text(text: &str) -> Vec<Server> {
    let mut out: Vec<Server> = Vec::new();
    let mut cur: Option<(usize, bool)> = None; // (номер сервера, это подтаблица ключей)
    for raw in text.lines() {
        let l = raw.trim();
        if l.starts_with('[') {
            cur = None;
            if l.starts_with("[[") { continue; }
            let h = l.trim_start_matches('[').split(']').next().unwrap_or("");
            let parts = toml_path(h);
            if parts.len() >= 2 && parts[0] == "mcp_servers" {
                let i = match out.iter().position(|s| s.name == parts[1]) {
                    Some(i) => i,
                    None => { out.push(Server { name: parts[1].clone(), kind: "?".into(), keys: vec![], note: String::new(), cmd: String::new(), args: vec![] }); out.len() - 1 }
                };
                let sub = parts.get(2).map(|s| matches!(s.as_str(), "env" | "http_headers" | "env_http_headers")).unwrap_or(false);
                if parts.len() == 2 || sub { cur = Some((i, sub)); }
            }
            continue;
        }
        let Some((i, sub)) = cur else { continue };
        let Some((k, v)) = l.split_once('=') else { continue };
        let k = k.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
        if k.is_empty() || k.starts_with('#') { continue; }
        let s = &mut out[i];
        if sub {
            s.keys.push(k);
            continue;
        }
        match k.as_str() {
            "command" => { s.kind = "stdio".into(); s.cmd = toml_str(v); }
            "url" => { if s.kind == "?" { s.kind = "http".into() } if s.cmd.is_empty() { s.cmd = toml_str(v).split('?').next().unwrap_or("").to_string(); } }
            "args" => s.args = toml_strs(v),
            "env" | "http_headers" | "env_http_headers" => s.keys.extend(inline_keys(v)),
            "enabled" if v.trim().starts_with("false") => s.note = "выкл".into(),
            _ => {}
        }
    }
    out
}

/// .claude.json аккаунта (только чтобы достать mcpServers; остальное в нём не показываем).
fn claude_json(acc: &Account) -> Option<Value> {
    read_json(&acc.claude_json())
}

fn norm(dir: &str) -> String {
    let d = expand(dir).to_string_lossy().into_owned();
    if d.len() > 1 { d.trim_end_matches('/').to_string() } else { d }
}

/// -s user: у всех агентов аккаунта.
pub fn user(acc: &Account) -> Vec<Server> {
    if acc.agent == "codex" {
        return codex_servers(&acc.config_dir().join("config.toml"));
    }
    claude_json(acc).map(|v| claude_servers(&v["mcpServers"])).unwrap_or_default()
}

/// -s local: этот аккаунт в этой папке (Claude).
fn local_in(cj: &Value, dir: &str) -> Vec<Server> {
    claude_servers(&cj["projects"][norm(dir).as_str()]["mcpServers"])
}

/// Папки, где у аккаунта есть local-серверы.
fn local_dirs(cj: &Value) -> Vec<String> {
    cj["projects"].as_object().map(|o| o.iter()
        .filter(|(_, p)| p["mcpServers"].as_object().map(|m| !m.is_empty()).unwrap_or(false))
        .map(|(d, _)| d.clone()).collect()).unwrap_or_default()
}

/// -s project: .mcp.json в папке (Claude) и .codex/config.toml (Codex). cj — .claude.json аккаунта,
/// по нему видно, одобрил ли Claude серверы .mcp.json для этой папки.
fn project(dir: &str, agent: &str, cj: Option<&Value>) -> Vec<Server> {
    let d = expand(dir);
    if agent == "codex" {
        return codex_servers(&d.join(".codex/config.toml"));
    }
    let Some(v) = read_json(&d.join(".mcp.json")) else { return vec![] };
    let mut out = claude_servers(&v["mcpServers"]);
    // одобрение: .claude.json аккаунта (projects[папка]) и настройки самой папки
    let mut enabled: Vec<String> = Vec::new();
    let mut disabled: Vec<String> = Vec::new();
    let mut all = false;
    let mut take = |x: &Value| {
        let names = |k: &str| x[k].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>()).unwrap_or_default();
        enabled.extend(names("enabledMcpjsonServers"));
        disabled.extend(names("disabledMcpjsonServers"));
        all |= x["enableAllProjectMcpServers"].as_bool().unwrap_or(false);
    };
    if let Some(cj) = cj { take(&cj["projects"][norm(dir).as_str()]); }
    for f in [".claude/settings.json", ".claude/settings.local.json"] {
        if let Some(x) = read_json(&d.join(f)) { take(&x); }
    }
    for s in out.iter_mut() {
        if disabled.contains(&s.name) { s.note = "выкл".into(); }
        else if !all && !enabled.contains(&s.name) { s.note = "ждёт одобрения в Claude".into(); }
    }
    out
}

/// Всё, что видит агент пространства (бота): user аккаунта + local папки + project папки.
pub fn for_ws(w: &reg::Ws) -> Vec<(&'static str, Server)> {
    let Some(acc) = w.account() else { return vec![] };
    let cj = if acc.agent == "codex" { None } else { claude_json(&acc) };
    let mut out: Vec<(&'static str, Server)> = user(&acc).into_iter().map(|s| ("user", s)).collect();
    if let Some(cj) = &cj { out.extend(local_in(cj, &w.dir).into_iter().map(|s| ("local", s))); }
    out.extend(project(&w.dir, &acc.agent, cj.as_ref()).into_iter().map(|s| ("project", s)));
    out
}

fn push(out: &mut Vec<String>, indent: &str, scope: &str, list: &[Server]) {
    for s in list {
        out.push(format!("{indent}{scope:<8} {}", s.line()));
    }
}

/// Аккаунты профиля с их .claude.json (у Codex — None): по ним видны local-серверы и одобрения .mcp.json.
pub fn account_jsons(profile: &str) -> Vec<(Account, Option<Value>)> {
    crate::profile::accounts().into_iter().filter(|a| a.profile == profile)
        .map(|a| { let cj = if a.agent == "codex" { None } else { claude_json(&a) }; (a, cj) }).collect()
}

/// Папки профиля, где могут быть свои MCP: боты профиля, пространства, подпапки проектов с .mcp.json или
/// .codex/config.toml, папки с local-серверами. (что: бот|проект|папка, имя, папка без «/» в конце)
pub fn places(p: &crate::profile::Profile, cjs: &[(Account, Option<Value>)]) -> Vec<(String, String, String)> {
    let all_ws = reg::all();
    let mut places: Vec<(String, String, String)> = Vec::new();
    let add = |what: &str, name: &str, dir: &str, places: &mut Vec<(String, String, String)>| {
        let d = norm(dir);
        if !d.is_empty() && !places.iter().any(|x| x.2 == d) { places.push((what.into(), name.into(), d)); }
    };
    for w in all_ws.iter().filter(|w| w.profile_name() == p.name && w.bot) { add("бот", &w.name, &w.dir, &mut places); }
    if let Ok(rd) = fs::read_dir(expand(&p.bots)) {
        for e in rd.flatten().filter(|e| e.path().is_dir()) {
            add("бот", &e.file_name().to_string_lossy(), &e.path().to_string_lossy(), &mut places);
        }
    }
    for w in all_ws.iter().filter(|w| w.profile_name() == p.name && !w.bot) { add("проект", &w.name, &w.dir, &mut places); }
    if let Ok(rd) = fs::read_dir(expand(&p.projects)) {
        for e in rd.flatten().filter(|e| e.path().join(".mcp.json").is_file() || e.path().join(".codex/config.toml").is_file()) {
            add("проект", &e.file_name().to_string_lossy(), &e.path().to_string_lossy(), &mut places);
        }
    }
    for (_, cj) in cjs {
        if let Some(cj) = cj {
            for d in local_dirs(cj) {
                let name = Path::new(&d).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                add("папка", &name, &d, &mut places);
            }
        }
    }
    places
}

/// Серверы папки: project (.mcp.json с одобрением, .codex/config.toml) и local каждого Claude-аккаунта.
/// Уровень — «project» или «local·<аккаунт>».
pub fn place_servers(dir: &str, cjs: &[(Account, Option<Value>)]) -> Vec<(String, Server)> {
    let mut out = Vec::new();
    if !project(dir, "claude", None).is_empty() {
        // одобрение — по первому Claude-аккаунту профиля, у которого есть запись об этой папке
        let cj = cjs.iter().filter_map(|(_, c)| c.as_ref()).find(|c| c["projects"][dir].is_object());
        out.extend(project(dir, "claude", cj).into_iter().map(|s| ("project".to_string(), s)));
    }
    out.extend(project(dir, "codex", None).into_iter().map(|s| ("project".to_string(), s)));
    for (a, cj) in cjs {
        if let Some(cj) = cj {
            out.extend(local_in(cj, dir).into_iter().map(|s| (format!("local·{}", a.name), s)));
        }
    }
    out
}

/// -s user аккаунта с пометкой «от nest» у тех, что разложил nest (mcpsync).
pub fn user_marked(a: &Account) -> Vec<Server> {
    let mut list = user(a);
    let ours = crate::mcpsync::managed(a);
    for s in list.iter_mut().filter(|s| ours.contains(&s.name)) {
        s.note = if s.note.is_empty() { format!("от {NAME}") } else { format!("{}, от {NAME}", s.note) };
    }
    list
}

/// `nest mcp [--profile П]` и экран в TUI: по профилю → аккаунты (user) → боты и проекты (project, local).
pub fn report(only: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    for p in crate::profile::all().into_iter().filter(|p| only.map(|o| o == p.name).unwrap_or(true)) {
        out.push(format!("профиль {}", p.name));
        let cjs = account_jsons(&p.name);
        if cjs.is_empty() { out.push("  аккаунтов нет".into()); }
        out.extend(crate::mcpsync::levels_report(&p.name));
        for (a, _) in &cjs {
            let list = user_marked(a);
            out.push(format!("  аккаунт {} ({}) — -s user, у всех его агентов: {}", a.name,
                crate::agents::Kind::parse(&a.agent).title(), if list.is_empty() { "нет" } else { "" }).trim_end().to_string());
            push(&mut out, "    ", "user", &list);
        }
        let mut shown = 0;
        for (what, name, dir) in places(&p, &cjs) {
            let mut lines = Vec::new();
            for (scope, s) in place_servers(&dir, &cjs) {
                push(&mut lines, "    ", &scope, std::slice::from_ref(&s));
            }
            if lines.is_empty() && what != "бот" { continue; }
            shown += 1;
            out.push(format!("  {what} {name}  {}{}", tilde(Path::new(&dir)), if lines.is_empty() { " — своих нет" } else { "" }));
            out.extend(lines);
        }
        if shown == 0 { out.push("  в папках ботов и проектов своих MCP нет".into()); }
        out.push(String::new());
    }
    if out.is_empty() {
        out.push(format!("нет профиля «{}»", only.unwrap_or("")));
    }
    out
}

pub fn cli(rest: &[&str]) -> i32 {
    if let Some((cmd, tail)) = rest.split_first() {
        if matches!(*cmd, "add" | "rm" | "sync" | "secret" | "run" | "headers") {
            return crate::mcpsync::cli(cmd, tail);
        }
    }
    let prof = match rest {
        [] => None,
        ["--profile", p] => Some(p.to_string()),
        _ => { eprintln!("{NAME} mcp [--profile П]"); return 2; }
    };
    if let Some(p) = &prof {
        if !crate::profile::exists(p) { eprintln!("{NAME}: нет профиля «{p}»"); return 1; }
    }
    for l in report(prof.as_deref()) { println!("{l}"); }
    println!("общий для всех аккаунтов: {NAME} mcp add <имя> [--profile П] -- <команда> <аргументы…> (или --url); \
              только бот или проект — claude mcp add -s project … в его папке. Значения ключей {NAME} не показывает.");
    0
}
