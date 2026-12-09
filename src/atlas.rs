// nest atlas — карта настроек агентов на весь экран: что на каком уровне стоит.
//   Слева дерево уровней: Общие (все профили) → профиль → его аккаунты (Claude/Codex) и папки (боты, проекты).
//   Справа — подробности выбранного узла по вкладкам: MCP, скиллы, плагины, правила, SSH·git·вход, джобы.
//   Сверху — сводка по уровням и предупреждения (конфликты имён, MCP ждёт одобрения, плагин не встал,
//   незакреплённые версии, нет секрета у профиля…).
// ТОЛЬКО ЧТЕНИЕ: ничего не ставит и не меняет (рядом с записью — команда nest, которой это меняется).
// Данные — из тех же функций, что `nest mcp` / `nest skills` / `nest plugins` / `nest rules` (mcp.rs,
// mcpsync.rs, skills.rs, rules.rs, profile.rs, accinfo.rs, bots.rs, side.rs). Значения env/headers, секреты
// и токены не читаются в вывод: только имена ключей; аргументы, похожие на секрет, скрыты. glab — только
// `glab auth status` (без -t), строки про токен отбрасываются.
// Docker (вкладка 7 и узел «Docker» у каждого профиля): демоны профилей и их контейнеры — ЕДИНСТВЕННОЕ, что
// atlas меняет: s/r/d (стоп, перезапуск, удалить) — только после y/N, w — разбудить демон, l/f — логи. Спящий
// демон не будим: смотрим активность юнита (docker::status), API — только у работающего. Опрос — фоном раз в
// 2.5 с и только пока вкладка открыта; размер папки данных — du раз в минуту (nice).
// Открывается: `nest atlas` (в этом терминале), `nest atlas open` (окно на весь экран; Win+Alt+O),
// A в экране nest. `nest atlas --dump` — то же текстом (проверка без экрана).
use crate::docker::{self, Container, Daemon};
use crate::mcp::{self, Server};
use crate::mcpsync;
use crate::profile::{self, Account, Profile};
use crate::reg::{self, Ws};
use crate::rules;
use crate::skills;
use crate::util::{age, expand, stamp, tilde, Colors};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use ratatui::Frame;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TABS: [&str; 7] = ["MCP", "Скиллы", "Плагины", "Правила", "SSH · git · вход", "Джобы", "Docker"];
const T_MCP: usize = 0;
const T_SKILLS: usize = 1;
const T_PLUG: usize = 2;
const T_RULES: usize = 3;
const T_ACCESS: usize = 4;
const T_JOBS: usize = 5;
const T_DOCKER: usize = 6;

// ───────────────────────── данные ─────────────────────────

#[derive(Clone)]
enum Kind {
    Warn,
    Common,
    Profile(Profile),
    Account,
    Place,
    Docker(String), // профиль
}

struct Node {
    depth: usize,
    label: String,
    sub: String,          // серым справа от названия
    color: &'static str,  // ключ цвета темы
    kind: Kind,
    tabs: Vec<Vec<Item>>, // по вкладкам
    file: Option<PathBuf>, // e на узле
}

#[derive(Clone, Default)]
struct Item {
    section: bool,                        // заголовок группы
    title: String,
    tcol: &'static str,                   // цвет названия ("" — обычный)
    cells: Vec<(String, &'static str)>,   // колонки
    body: Vec<(String, &'static str)>,    // строки подробностей (переносятся)
    hint: String,                         // чем это меняется
    file: Option<PathBuf>,                // e — открыть в $EDITOR
    jump: Option<usize>,                  // предупреждение → узел дерева
}

impl Item {
    fn new(title: impl Into<String>) -> Item { Item { title: title.into(), ..Default::default() } }
    fn sec(title: impl Into<String>) -> Item { Item { section: true, title: title.into(), ..Default::default() } }
    fn col(mut self, c: &'static str) -> Item { self.tcol = c; self }
    fn cell(mut self, t: impl Into<String>, c: &'static str) -> Item { self.cells.push((t.into(), c)); self }
    fn line(mut self, t: impl Into<String>, c: &'static str) -> Item { self.body.push((t.into(), c)); self }
    fn lines(mut self, text: &str, c: &'static str) -> Item {
        for l in text.lines() { self.body.push((l.to_string(), c)); }
        self
    }
    fn hint(mut self, h: impl Into<String>) -> Item { self.hint = h.into(); self }
    fn file(mut self, f: PathBuf) -> Item { self.file = Some(f); self }
    fn text(&self) -> String {
        let mut s = self.title.clone();
        for (c, _) in self.cells.iter().chain(self.body.iter()) { s.push('\n'); s.push_str(c); }
        s.push('\n');
        s.push_str(&self.hint);
        s
    }
}

struct Warn { text: String, node: usize, tab: usize }

struct Atlas {
    nodes: Vec<Node>,
    warns: Vec<Warn>,
    summary: Vec<Vec<(String, &'static str)>>,
    dock: Vec<Daemon>, // Docker профилей на момент сборки (без замера CPU) — пока не пришёл живой опрос
}

fn level_name(p: Option<&str>) -> String {
    match p { None => "общие".into(), Some(p) => format!("профиля {p}") }
}

/// «CLAUDE_CONFIG_DIR=… » для команд Claude у не-стандартного аккаунта.
fn cfg_env(a: &Account) -> String {
    if a.dir.is_some() { format!("CLAUDE_CONFIG_DIR={} ", tilde(&a.config_dir())) } else { String::new() }
}

fn agent_title(a: &Account) -> &'static str {
    if a.agent == "codex" { "Codex" } else { "Claude" }
}

/// Аргументы для показа: похожее на секрет — скрыто, и значение после флага вида --token / --api-key.
fn show_args(args: &[String]) -> String {
    let mut out = Vec::new();
    let mut hide_next = false;
    for a in args {
        if hide_next { out.push("«скрыто»".to_string()); hide_next = false; continue; }
        let l = a.to_lowercase();
        if a.starts_with('-') && !a.contains('=')
            && ["token", "secret", "password", "passwd", "key", "bearer", "auth"].iter().any(|k| l.contains(k)) {
            hide_next = true;
        }
        out.push(mcpsync::show_arg(a));
    }
    out.join(" ")
}

/// url для показа: без user:пароль@ и без ?параметров.
fn show_url(u: &str) -> String {
    let u = u.split('?').next().unwrap_or("");
    match u.split_once("://") {
        Some((sch, rest)) => {
            let (host, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, String::new()));
            let host = host.rsplit('@').next().unwrap_or(host);
            format!("{sch}://{host}{path}")
        }
        None => u.to_string(),
    }
}

fn server_cmd(s: &Server) -> String {
    if s.kind == "stdio" || (!s.cmd.contains("://") && !s.cmd.is_empty()) {
        let a = show_args(&s.args);
        if a.is_empty() { s.cmd.clone() } else { format!("{} {a}", s.cmd) }
    } else {
        show_url(&s.cmd)
    }
}

/// Незакреплённая версия пакета (npx/uvx/…): Some(пакет).
fn unpinned(cmd: &str, args: &[String]) -> Option<String> {
    match mcpsync::package(cmd, args) {
        Some((pkg, false)) => Some(pkg),
        _ => None,
    }
}

/// Файлы проектов и аккаунтов агента — от его имени (iso::read_text: только обычный файл, лимит, таймаут).
fn read(p: &Path) -> Option<String> {
    crate::iso::read_text(p, 64 << 20)
}

fn json(p: &Path) -> Option<Value> {
    serde_json::from_str(&read(p)?).ok()
}

/// Что видно у аккаунта: -s user и какие из них положил nest.
struct AccView {
    acc: Account,
    user: Vec<Server>,
    managed: BTreeSet<String>,
    skills: skills::Linked,
    exists: bool, // папка аккаунта есть
}

fn acc_view(a: &Account) -> AccView {
    let exists = a.config_dir().is_dir();
    AccView {
        user: mcp::user(a),
        managed: mcpsync::managed(a),
        skills: skills::status(a),
        exists,
        acc: a.clone(),
    }
}

struct Ctx {
    profiles: Vec<Profile>,
    accs: Vec<AccView>,
    ws: Vec<Ws>,
    inbox: Vec<crate::inbox::Item>,
    mcp_common: BTreeMap<String, Value>,
    mcp_prof: HashMap<String, BTreeMap<String, Value>>,
    bad: Vec<String>,
    dock: Vec<Daemon>,
    warns: Vec<(String, usize, usize)>, // (текст, узел, вкладка) — узел подставляется при сборке
}

impl Ctx {
    fn accs_of<'a>(&'a self, p: Option<&'a str>) -> impl Iterator<Item = &'a AccView> + 'a {
        self.accs.iter().filter(move |v| p.map(|p| v.acc.profile == p).unwrap_or(true))
    }
}

fn collect() -> Atlas {
    let profiles = profile::all();
    let accs: Vec<AccView> = profile::accounts().iter().map(acc_view).collect();
    let (mcp_common, mut bad) = mcpsync::list_checked(None);
    let mut mcp_prof = HashMap::new();
    for p in &profiles {
        let (l, b) = mcpsync::list_checked(Some(&p.name));
        bad.extend(b);
        mcp_prof.insert(p.name.clone(), l);
    }
    let names: Vec<String> = profiles.iter().map(|p| p.name.clone()).collect();
    let dock = docker::status(&names, false);
    let mut cx = Ctx { profiles, accs, ws: reg::all(), inbox: crate::inbox::all(), mcp_common, mcp_prof, bad, dock, warns: vec![] };
    let mut nodes: Vec<Node> = Vec::new();
    nodes.push(Node { depth: 0, label: "⚠ Предупреждения".into(), sub: String::new(), color: "yellow", kind: Kind::Warn,
                      tabs: empty_tabs(), file: None });
    // общие
    let i = nodes.len();
    let common = common_node(&mut cx, i);
    nodes.push(common);
    let profiles = cx.profiles.clone();
    for p in &profiles {
        let i = nodes.len();
        let n = profile_node(&mut cx, p, i);
        nodes.push(n);
        if cx.dock.iter().any(|d| d.profile == p.name && d.state != "none") {
            let i = nodes.len();
            let n = docker_node(&mut cx, p, i);
            nodes.push(n);
        }
        let mine: Vec<Account> = cx.accs_of(Some(&p.name)).map(|v| v.acc.clone()).collect();
        for a in &mine {
            let i = nodes.len();
            let n = account_node(&mut cx, p, a, i);
            nodes.push(n);
        }
        let cjs = mcp::account_jsons(&p.name);
        for (what, name, dir) in mcp::places(p, &cjs) {
            let i = nodes.len();
            let n = place_node(&mut cx, p, &cjs, &what, &name, &dir, i);
            nodes.push(n);
        }
    }
    for b in &cx.bad { cx.warns.push((format!("MCP: {b}"), 1, T_MCP)); }
    // узел предупреждений
    let mut wi = vec![Item::sec(format!("предупреждения: {}", cx.warns.len()))];
    if cx.warns.is_empty() { wi.push(Item::new("всё в порядке — конфликтов и неустановленного нет").col("green")); }
    for (t, node, tab) in &cx.warns {
        let mut it = Item::new(t.clone()).col("yellow").line(format!("где: {} · вкладка {}", nodes[*node].label, TABS[*tab]), "muted");
        it.jump = Some(*node);
        it.hint = "Enter — перейти к узлу".into();
        wi.push(it);
    }
    nodes[0].tabs[T_MCP] = wi.clone();
    for t in 1..TABS.len() { nodes[0].tabs[t] = wi.clone(); }
    nodes[0].sub = cx.warns.len().to_string();
    let warns: Vec<Warn> = cx.warns.iter().map(|(t, n, tab)| Warn { text: t.clone(), node: *n, tab: *tab }).collect();
    let summary = summary(&cx, &nodes);
    Atlas { nodes, warns, summary, dock: cx.dock }
}

fn summary(cx: &Ctx, _nodes: &[Node]) -> Vec<Vec<(String, &'static str)>> {
    let prof_mcp: usize = cx.mcp_prof.values().map(|m| m.len()).sum();
    let own_mcp: usize = cx.accs.iter().map(|v| v.user.iter().filter(|s| !v.managed.contains(&s.name)).count()).sum();
    let nest_mcp: usize = cx.accs.iter().map(|v| v.managed.len()).sum();
    let place_mcp: usize = cx.profiles.iter().map(|p| {
        let cjs = mcp::account_jsons(&p.name);
        mcp::places(p, &cjs).iter().map(|(_, _, d)| mcp::place_servers(d, &cjs).len()).sum::<usize>()
    }).sum();
    let sk_c = skills::list(None).len();
    let sk_p: usize = cx.profiles.iter().map(|p| skills::list(Some(&p.name)).len()).sum();
    let sk_own: usize = cx.accs.iter().map(|v| v.skills.own.len()).sum();
    let pl_c = skills::plugin_list(None).len();
    let pl_p: usize = cx.profiles.iter().map(|p| skills::plugin_list(Some(&p.name)).len()).sum();
    let pl_all: usize = cx.accs.iter().filter(|v| v.acc.agent == "claude").map(|v| skills::plugins_installed(&v.acc).len()).sum();
    let n = |x: usize| x.to_string();
    vec![
        vec![("MCP  ".into(), "accent"), (n(cx.mcp_common.len()), "fg"), (" общих · ".into(), "muted"), (n(prof_mcp), "fg"),
             (" профилей · ".into(), "muted"), (n(nest_mcp), "fg"), (" разложено nest по аккаунтам · ".into(), "muted"),
             (n(own_mcp), "fg"), (" своих у аккаунтов · ".into(), "muted"), (n(place_mcp), "fg"), (" project/local в папках".into(), "muted")],
        vec![("Скиллы  ".into(), "accent"), (n(sk_c), "fg"), (" общих · ".into(), "muted"), (n(sk_p), "fg"), (" профилей · ".into(), "muted"),
             (n(sk_own), "fg"), (" своих у аккаунтов     ".into(), "muted"),
             ("Плагины  ".into(), "accent"), (n(pl_c), "fg"), (" общих · ".into(), "muted"), (n(pl_p), "fg"), (" профилей · ".into(), "muted"),
             (n(pl_all), "fg"), (" стоит у аккаунтов     ".into(), "muted"),
             ("Профили  ".into(), "accent"), (n(cx.profiles.len()), "fg"), (" · аккаунтов ".into(), "muted"), (n(cx.accs.len()), "fg")],
    ]
}

// ───────────────────────── MCP ─────────────────────────

/// Как сервер уровня (общий/профиля) лёг в аккаунт.
fn mcp_in_acc(v: &AccView, name: &str, spec: &Value) -> (String, &'static str, bool) {
    if !v.exists { return ("папки нет".into(), "muted", false); }
    if v.acc.agent == "codex" {
        if let Some(why) = mcpsync::codex_skip(name, spec, &v.acc.profile, &v.acc.name) {
            return (format!("не подключается: {why}"), "muted", false);
        }
    }
    if v.managed.contains(name) { return ("✓ от nest".into(), "green", false); }
    if v.user.iter().any(|s| s.name == name) { return ("занято своим (свой побеждает)".into(), "yellow", true); }
    ("✗ не разложен — nest mcp sync".into(), "red", true)
}

fn mcp_level_item(cx: &mut Ctx, node: usize, name: &str, spec: &Value, lvl: Option<&str>) -> Item {
    let mut it = Item::new(name).col("fg").cell(mcpsync::kind(spec), "cyan").cell(level_name(lvl), "accent2");
    it.body.push((format!("команда: {}", describe(spec)), "fg"));
    let refs = mcpsync::refs(spec);
    if !refs.is_empty() {
        it.body.push((format!("ключи: {}", refs.iter().map(|(k, f, _)| format!("{k} ← {f}")).collect::<Vec<_>>().join(", ")), "fg"));
    }
    // секреты профилей (есть ли файл — только проверка, без чтения)
    let profs: Vec<String> = match lvl { None => cx.profiles.iter().map(|p| p.name.clone()).collect(), Some(p) => vec![p.to_string()] };
    for (_, _, sec) in &refs {
        let Some(sec) = sec else { continue };
        let missing: Vec<&String> = profs.iter().filter(|p| !mcpsync::secrets_dir(p).join(sec).is_file()).collect();
        if !missing.is_empty() {
            let m = missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
            it.body.push((format!("! секрета {sec} нет у профиля: {m} — nest mcp secret {sec} --profile <профиль>"), "yellow"));
            cx.warns.push((format!("MCP {name}: нет секрета {sec} у профиля {m}"), node, T_MCP));
        }
    }
    if mcpsync::kind(spec) == "stdio" {
        if let Some(pkg) = unpinned(spec["command"].as_str().unwrap_or(""), &mcpsync::args_of(spec)) {
            it.body.push((format!("! версия не закреплена: {pkg} — лучше pkg@x.y.z"), "yellow"));
            cx.warns.push((format!("MCP {name} ({}): версия не закреплена — {pkg}", level_name(lvl)), node, T_MCP));
        }
    }
    // по аккаунтам
    let mut parts = Vec::new();
    for v in cx.accs_of(lvl) {
        if lvl.is_none() && cx.mcp_prof.get(&v.acc.profile).map(|m| m.contains_key(name)).unwrap_or(false) {
            parts.push((format!("{}: у профиля {} свой", v.acc.name, v.acc.profile), "muted", false));
            continue;
        }
        let (t, c, w) = mcp_in_acc(v, name, spec);
        parts.push((format!("{}: {t}", v.acc.name), c, w));
    }
    for (t, c, w) in parts {
        if w { cx.warns.push((format!("MCP {name} — {t}"), node, T_MCP)); }
        it.body.push((format!("  {t}"), c));
    }
    it.hint = format!("убрать: nest mcp rm {name}{} · заменить: nest mcp add {name}{} … · по аккаунтам: nest mcp sync",
        lvl.map(|p| format!(" --profile {p}")).unwrap_or_default(), lvl.map(|p| format!(" --profile {p}")).unwrap_or_default());
    it.file = Some(mcpsync::store(lvl).join(format!("{name}.json")));
    it
}

fn describe(spec: &Value) -> String {
    match mcpsync::kind(spec) {
        "stdio" => {
            let a = show_args(&mcpsync::args_of(spec));
            let c = spec["command"].as_str().unwrap_or("");
            if a.is_empty() { c.to_string() } else { format!("{c} {a}") }
        }
        _ => show_url(spec["url"].as_str().unwrap_or("")),
    }
}

/// Сервер, найденный у аккаунта или в папке.
fn server_item(cx: &mut Ctx, node: usize, s: &Server, origin: &str, file: PathBuf, hint: String) -> Item {
    let (note, nc) = match s.note.as_str() {
        "" => ("включён".to_string(), "green"),
        n if n.contains("одобрения") => (n.to_string(), "yellow"),
        n if n.contains("выкл") => (n.to_string(), "muted"),
        n => (n.to_string(), "green"),
    };
    let mut it = Item::new(&s.name).col("fg").cell(&s.kind, "cyan").cell(origin, "accent2").cell(note.clone(), nc);
    if !s.cmd.is_empty() { it.body.push((format!("команда: {}", server_cmd(s)), "fg")); }
    if !s.keys.is_empty() { it.body.push((format!("ключи (только имена): {}", s.keys.join(", ")), "fg")); }
    if s.kind == "stdio" {
        if let Some(pkg) = unpinned(&s.cmd, &s.args) {
            it.body.push((format!("! версия не закреплена: {pkg}"), "yellow"));
            cx.warns.push((format!("MCP {} ({origin}): версия не закреплена — {pkg}", s.name), node, T_MCP));
        }
    }
    if note.contains("одобрения") {
        cx.warns.push((format!("MCP {} ({origin}) ждёт одобрения в Claude", s.name), node, T_MCP));
        it.body.push(("одобрить — запустить Claude в этой папке и ответить на вопрос (или /mcp)".into(), "muted"));
    }
    it.hint = hint;
    it.file = Some(file);
    it
}

// ───────────────────────── скиллы и плагины ─────────────────────────

fn skill_level_items(cx: &mut Ctx, node: usize, lvl: Option<&str>, out: &mut Vec<Item>) {
    let list = skills::list(lvl);
    out.push(Item::sec(format!("скиллы {} — {}", level_name(lvl), tilde(&skills::store(lvl)))).file(skills::store(lvl)));
    if list.is_empty() {
        out.push(Item::new("нет").col("muted").hint(format!("добавить: nest skills add <git-url|owner/repo> <путь|имя>{}",
            lvl.map(|p| format!(" --profile {p}")).unwrap_or_default())));
    }
    for (name, dir) in &list {
        let (src, srcf) = skills::origin(lvl, name);
        let mut it = Item::new(name).col("fg").cell(level_name(lvl), "accent2").cell(src, "muted");
        if srcf.is_file() { it.body.push((format!("источник: {}", tilde(&srcf)), "muted")); }
        let mut warns = Vec::new();
        for v in cx.accs_of(lvl).filter(|v| v.acc.agent == "claude") {
            if lvl.is_none() && skills::list(Some(&v.acc.profile)).contains_key(name) {
                it.body.push((format!("  {}: у профиля {} свой", v.acc.name, v.acc.profile), "muted"));
                continue;
            }
            let (t, c) = if !v.exists { ("папки нет".to_string(), "muted") }
                else if v.skills.conflicts.contains(name) {
                    warns.push(format!("скилл {name}: у аккаунта {} свой с тем же именем (свой побеждает)", v.acc.name));
                    ("занято своим (свой побеждает)".into(), "yellow")
                }
                else if v.skills.changed.iter().any(|c| c == &format!("+{name}")) {
                    warns.push(format!("скилл {name}: не подключён у {} — nest skills sync", v.acc.name));
                    ("✗ не подключён — nest skills sync".into(), "red")
                }
                else { ("✓ подключён".into(), "green") };
            it.body.push((format!("  {}: {t}", v.acc.name), c));
        }
        cx.warns.extend(warns.into_iter().map(|w| (w, node, T_SKILLS)));
        let pf = lvl.map(|p| format!(" --profile {p}")).unwrap_or_default();
        it.hint = format!("обновить: nest skills update {name}{pf} · убрать: nest skills rm {name}{pf}");
        it.file = Some(dir.join("SKILL.md"));
        out.push(it);
    }
}

fn plugin_level_items(cx: &mut Ctx, node: usize, lvl: Option<&str>, out: &mut Vec<Item>) {
    let f = skills::plugin_file(lvl);
    out.push(Item::sec(format!("плагины {} — {}", level_name(lvl), tilde(&f))).file(f.clone()));
    let list = skills::plugin_list(lvl);
    let pf = lvl.map(|p| format!(" --profile {p}")).unwrap_or_default();
    if list.is_empty() {
        out.push(Item::new("нет").col("muted").hint(format!("добавить: nest plugins add плагин@маркетплейс{pf}")));
    }
    for (id, src) in list {
        let mut it = Item::new(&id).col("fg").cell(level_name(lvl), "accent2");
        if !src.is_empty() { it = it.cell(format!("маркетплейс {src}"), "muted"); }
        let mut warns = Vec::new();
        for v in cx.accs_of(lvl).filter(|v| v.acc.agent == "claude") {
            if !v.exists { it.body.push((format!("  {}: папки нет", v.acc.name), "muted")); continue; }
            let (inst, off, ours) = skills::plugin_state(&v.acc, &id);
            let (t, c) = match (inst, off) {
                (false, _) => {
                    warns.push(format!("плагин {id} не встал у аккаунта {} — nest plugins sync", v.acc.name));
                    ("✗ не стоит — nest plugins sync".to_string(), "red")
                }
                (true, true) => ("выкл владельцем".into(), "muted"),
                (true, false) => (format!("✓ вкл{}", if ours { " · поставил nest" } else { " · стоял сам" }), "green"),
            };
            it.body.push((format!("  {}: {t}", v.acc.name), c));
        }
        cx.warns.extend(warns.into_iter().map(|w| (w, node, T_PLUG)));
        it.hint = format!("убрать: nest plugins rm {id}{pf}");
        it.file = Some(f.clone());
        out.push(it);
    }
}

// ───────────────────────── правила ─────────────────────────

fn rules_item(lvl: Option<&str>) -> Item {
    let f = rules::file(lvl);
    if lvl.is_none() {
        // общие: из delyos (только чтение) + дополнения этой машины (их и правит `nest rules`)
        let sys = rules::system_file();
        let mut it = Item::new("общие правила — из delyos, все агенты компьютера").col("accent").cell(tilde(&sys), "muted");
        match read(&sys) {
            Some(t) if !t.trim().is_empty() => { it = it.lines(t.trim_end(), "fg"); }
            _ => it.body.push(("файла нет — его ставит install.sh (files/nest/rules.md)".into(), "yellow")),
        }
        it.body.push((format!("дополнения этой машины — {}:", tilde(&f)), "accent"));
        match read(&f) {
            None => it.body.push(("нет".into(), "muted")),
            Some(t) if t.trim().is_empty() => it.body.push(("нет".into(), "muted")),
            Some(t) if t.trim_start().starts_with("## Общие правила") => it.body.push(("старая копия общих правил — не используется, файл можно удалить".into(), "yellow")),
            Some(t) => { it = it.lines(t.trim_end(), "fg"); }
        }
        it.hint = "общие — files/nest/rules.md в delyos (git) · дополнения: nest rules · что получат агенты: nest rules show".into();
        it.file = Some(f);
        return it;
    }
    let title = match lvl { None => "общие правила — все агенты компьютера".to_string(), Some(p) => format!("правила профиля {p}") };
    let mut it = Item::new(title).col("accent").cell(tilde(&f), "muted");
    match read(&f) {
        None => it.body.push(("файла нет — черновик положит `nest rules`".into(), "muted")),
        Some(t) if t.trim().is_empty() => it.body.push(("файл пустой — правил нет".into(), "muted")),
        Some(t) => { it = it.lines(t.trim_end(), "fg"); }
    }
    it.hint = format!("править: nest rules{} (потом соберётся во все аккаунты) · что получат агенты: nest rules show{}",
        lvl.map(|p| format!(" --profile {p}")).unwrap_or_default(), lvl.map(|p| format!(" --profile {p}")).unwrap_or_default());
    it.file = Some(f);
    it
}

/// Блок правил в глобальной памяти аккаунта: есть ли и что ещё в файле.
fn rules_target_item(cx: &mut Ctx, node: usize, a: &Account, full: bool) -> Item {
    let f = rules::target(a);
    let mut it = Item::new(format!("{} ({})", a.name, agent_title(a))).col("fg").cell(tilde(&f), "muted");
    match read(&f) {
        None if !a.config_dir().is_dir() => it = it.cell("папки аккаунта нет", "muted"),
        None => it = it.cell("файла нет — nest rules sync", "yellow"),
        Some(t) => {
            let has = t.contains("<!-- nest:rules begin");
            it = it.cell(if has { "блок nest есть" } else { "блока nest нет — nest rules sync" }, if has { "green" } else { "yellow" });
            let own = t.split("<!-- nest:rules end -->").last().filter(|_| has).unwrap_or(&t);
            let n = own.lines().filter(|l| !l.trim().is_empty()).count();
            if n > 0 { it.body.push((format!("своего текста вне блока: {n} строк"), "muted")); }
            if full { it = it.lines(t.trim_end(), "fg"); }
        }
    }
    if a.agent == "codex" {
        let o = a.config_dir().join("AGENTS.override.md");
        if o.is_file() {
            it.body.push((format!("! есть {} — Codex читает его вместо AGENTS.md", tilde(&o)), "yellow"));
            cx.warns.push((format!("{}: есть AGENTS.override.md — правила nest Codex не увидит", a.name), node, T_RULES));
        }
    }
    it.file = Some(f);
    it
}

// ───────────────────────── джобы ─────────────────────────

fn job_items(cx: &Ctx, bot: &str, out: &mut Vec<Item>) {
    let jobs = crate::bots::jobs(bot);
    out.push(Item::sec(format!("бот {bot}")));
    if jobs.is_empty() {
        out.push(Item::new("заданий нет").col("muted").hint(format!("добавить: nest bot every {bot} «будни 09:00» <задача>")));
        return;
    }
    let ns: Vec<u32> = jobs.iter().map(|j| j.0).collect();
    let next = crate::sched::next_runs(bot, &ns);
    let dir = reg::load(bot).map(|w| PathBuf::from(w.dir)).unwrap_or_default();
    for (n, spec, task) in jobs {
        let last = crate::bots::last(bot, n);
        let unread = cx.inbox.iter().any(|i| i.bot == bot && i.task == task);
        let (icon, word, c) = crate::side::mark(last.as_ref(), unread);
        let nx = next.get(&n).map(|t| format!("следующий {}", stamp(*t))).unwrap_or_else(|| "таймер не запланирован".into());
        let mut it = Item::new(format!("#{n}")).col("fg").cell(crate::side::human_spec(&spec), "cyan")
            .cell(format!("{icon} {word}"), c).cell(nx, "muted");
        it.body.push((format!("задача: {task}"), "fg"));
        it.body.push((format!("расписание (systemd): {spec}"), "muted"));
        if let Some((ts, _, answer)) = &last {
            it.body.push((format!("прошлый запуск: {} ({} назад)", stamp(*ts), age(*ts)), "muted"));
            if !answer.trim().is_empty() { it = it.lines(answer.trim(), "muted"); }
        }
        it.hint = format!("ответ: nest bot last {bot} {n} · сейчас: nest run {bot} {n} · убрать: nest bot off {bot} {n}");
        it.file = Some(dir.join("jobs").join(format!("{n}.txt")));
        out.push(it);
    }
}

fn bots_of<'a>(cx: &'a Ctx, f: impl Fn(&Ws) -> bool + 'a) -> Vec<String> {
    cx.ws.iter().filter(|w| w.bot && f(w)).map(|w| w.name.clone()).collect()
}

// ───────────────────────── SSH · git · glab ─────────────────────────

fn ssh_hosts(cfg: &Path) -> Vec<String> {
    read(cfg).unwrap_or_default().lines().filter_map(|l| {
        let t = l.trim();
        let (k, v) = t.split_once(char::is_whitespace)?;
        k.eq_ignore_ascii_case("host").then(|| v.trim().to_string())
    }).collect()
}

fn access_profile(p: &Profile) -> Vec<Item> {
    let mut out = vec![Item::sec(format!("git профиля {}", p.name))];
    let who = match (p.git_name.is_empty(), p.git_email.is_empty()) {
        (true, true) => "как в ~/.gitconfig".to_string(),
        _ => format!("{} <{}>", p.git_name, p.git_email),
    };
    out.push(Item::new("автор коммитов").cell(who, "fg").hint(format!("nest profile set {} --git-name … --git-email …", p.name)));
    let key = if p.ssh_key.is_empty() { ("нет (ключи ssh по умолчанию)".to_string(), "muted") }
        else if expand(&p.ssh_key).is_file() { (format!("{} (файл есть; не открываем)", p.ssh_key), "fg") }
        else { (format!("{} — нет файла ключа", p.ssh_key), "yellow") };
    out.push(Item::new("SSH-ключ").cell(key.0, key.1).hint(format!("nest profile set {} --ssh-key <путь> (ключ создаёт владелец)", p.name)));
    match profile::ssh_config(p) {
        Some(c) => {
            let hosts = ssh_hosts(&c);
            out.push(Item::new("ssh config").cell(tilde(&c), "fg")
                .line(format!("хосты: {}", if hosts.is_empty() { "—".into() } else { hosts.join(", ") }), "fg")
                .line("агенты профиля: ssh/scp/sftp — обёртки с -F этого файла впереди PATH", "muted")
                .hint(format!("nest profile set {} --ssh-config <файл>", p.name)).file(c));
        }
        None => out.push(Item::new("ssh config").cell(if p.ssh_config.is_empty() { "нет — обычный ~/.ssh".to_string() } else { format!("{} — файла нет", p.ssh_config) },
            if p.ssh_config.is_empty() { "muted" } else { "yellow" }).hint(format!("nest profile set {} --ssh-config <файл>", p.name))),
    }
    let mut r = Item::new("пуш только в").hint(format!("nest profile set {} --remotes «хост:группа/*, …»", p.name));
    if p.remotes.is_empty() { r = r.cell("без ограничений", "muted"); }
    else {
        r = r.cell(p.remotes.join(", "), "fg");
        r.body.push((format!("проверяет pre-push из {}", profile::hooks_dir().map(|d| tilde(&d)).unwrap_or_else(|| "— хуки не найдены (install.sh)".into())), "muted"));
    }
    out.push(r);
    match profile::gitconfig(&p.name) {
        Some(g) => out.push(Item::new("GIT_CONFIG_GLOBAL агентов").cell(tilde(&g), "fg").file(g)),
        None => out.push(Item::new("GIT_CONFIG_GLOBAL агентов").cell("нет — обычный ~/.gitconfig", "muted")),
    }
    out.push(Item::sec("glab"));
    let own = p.name == profile::DEFAULT && !profile::isolated(&p.name); // glab владельца, не агентов
    let gd = if own {
        std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| crate::util::home().join(".config")).join("glab-cli")
    } else { profile::glab_dir(&p.name) };
    let host = profile::glab_host(p);
    out.push(Item::new("папка glab").cell(tilde(&gd), "fg").cell(host.clone().map(|h| format!("хост {h}")).unwrap_or_else(|| "хост — все из конфига".into()), "muted")
        .hint(format!("войти: nest profile glab {}{}", p.name, host.map(|h| format!(" {h}")).unwrap_or_default())));
    out
}

/// Строки `glab auth status` профиля (в фоне): без строк про токен.
fn glab_status(p: &Profile) -> Vec<String> {
    let has = std::env::var_os("PATH").map(|ps| std::env::split_paths(&ps).any(|d| d.join("glab").is_file())).unwrap_or(false);
    if !has { return vec!["glab не установлен".into()]; }
    let mut c = Command::new("timeout");
    c.args(["20", "glab", "auth", "status"]);
    if let Some(h) = profile::glab_host(p) { c.args(["--hostname", &h]); }
    if p.name == profile::DEFAULT && !profile::isolated(&p.name) { c.env_remove("GLAB_CONFIG_DIR"); }
    else {
        let d = profile::glab_dir(&p.name);
        if !d.is_dir() { return vec!["вход не выполнен (папки glab профиля ещё нет)".into()]; }
        c.env("GLAB_CONFIG_DIR", d);
    }
    let o = match c.stdin(Stdio::null()).output() { Ok(o) => o, Err(e) => return vec![format!("glab: {e}")] };
    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let mut v: Vec<String> = text.lines().map(str::trim).filter(|l| !l.is_empty())
        .filter(|l| { let x = l.to_lowercase(); !x.contains("token") || x.contains("no token") || x.contains("not logged") })
        .filter(|l| !l.contains("glpat") && !l.contains("**"))
        .map(str::to_string).collect();
    if o.status.code() == Some(124) { v.push("glab не ответил за 20 с (сеть?)".into()); }
    if v.is_empty() { v.push(if o.status.success() { "вход есть".into() } else { "вход не выполнен".into() }); }
    v
}

fn access_account(a: &Account) -> Vec<Item> {
    let i = crate::accinfo::get(a);
    let (login, ok) = i.login_text();
    let mut it = Item::new(format!("{} ({})", a.name, agent_title(a))).col("accent").cell(i.who(), "fg")
        .line(login, if ok { "green" } else { "yellow" });
    if let Some(l) = i.limits_text() { it.body.push((format!("лимиты: {l}"), "fg")); }
    it.body.push((format!("папка: {}", tilde(&a.config_dir())), "muted"));
    it.body.push(("токены не показываются".into(), "muted"));
    it.hint = format!("войти заново: nest account login {}{}", a.name, if a.agent == "codex" { " [--device]" } else { "" });
    vec![Item::sec("вход"), it]
}

fn git_remotes(dir: &str) -> Vec<String> {
    let o = crate::iso::command(std::path::Path::new(dir), "git", &[]).args(["-C", dir, "remote", "-v"]).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let text = o.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut v: Vec<String> = text.lines().filter(|l| l.ends_with("(push)"))
        .map(|l| { let mut p = l.split_whitespace(); format!("{} {}", p.next().unwrap_or(""), show_url(p.next().unwrap_or(""))) }).collect();
    v.dedup();
    v
}

// ───────────────────────── узлы ─────────────────────────

fn empty_tabs() -> Vec<Vec<Item>> { vec![vec![]; TABS.len()] }

fn common_node(cx: &mut Ctx, node: usize) -> Node {
    let mut t = empty_tabs();
    // MCP
    let store = mcpsync::store(None);
    t[T_MCP].push(Item::sec(format!("общие MCP — все профили, все аккаунты — {}", tilde(&store))).file(store));
    let common = cx.mcp_common.clone();
    if common.is_empty() { t[T_MCP].push(Item::new("нет").col("muted").hint("добавить: nest mcp add <имя> -- <команда> … (или --url)")); }
    for (n, s) in &common { let it = mcp_level_item(cx, node, n, s, None); t[T_MCP].push(it); }
    for b in &cx.bad { t[T_MCP].push(Item::new("битый файл").col("red").line(b.clone(), "red")); }
    // скиллы, плагины
    let mut v = vec![]; skill_level_items(cx, node, None, &mut v); t[T_SKILLS] = v;
    let mut v = vec![]; plugin_level_items(cx, node, None, &mut v); t[T_PLUG] = v;
    // правила
    t[T_RULES].push(Item::sec("уровень 1 — общие"));
    t[T_RULES].push(rules_item(None));
    t[T_RULES].push(Item::sec("куда собираются (блок nest в глобальной памяти каждого аккаунта)"));
    let accs: Vec<Account> = cx.accs.iter().map(|v| v.acc.clone()).collect();
    for a in &accs { let it = rules_target_item(cx, node, a, false); t[T_RULES].push(it); }
    // доступ
    t[T_ACCESS].push(Item::sec("общее"));
    t[T_ACCESS].push(Item::new("хуки git (pre-push, chain)").cell(profile::hooks_dir().map(|d| tilde(&d)).unwrap_or_else(|| "не найдены".into()), "fg")
        .line("SSH, git и glab — у каждого профиля свои: выбери профиль слева", "muted"));
    for p in &cx.profiles {
        t[T_ACCESS].push(Item::new(format!("профиль {}", p.name)).col(color_key(&p.color))
            .cell(if p.remotes.is_empty() { "пуш куда угодно".to_string() } else { format!("пуш только в {}", p.remotes.join(", ")) }, "muted"));
    }
    // джобы
    for b in bots_of(cx, |_| true) { let mut v = vec![]; job_items(cx, &b, &mut v); t[T_JOBS].extend(v); }
    if t[T_JOBS].is_empty() { t[T_JOBS].push(Item::new("ботов нет").col("muted").hint("новый бот: b в экране nest или nest bot new <имя>")); }
    Node { depth: 0, label: "Общие".into(), sub: "все профили".into(), color: "accent", kind: Kind::Common, tabs: t, file: Some(rules::conf_dir()) }
}

fn color_key(c: &str) -> &'static str {
    profile::COLORS.iter().find(|k| **k == c).copied().unwrap_or("accent")
}

fn profile_node(cx: &mut Ctx, p: &Profile, node: usize) -> Node {
    let mut t = empty_tabs();
    let store = mcpsync::store(Some(&p.name));
    t[T_MCP].push(Item::sec(format!("MCP профиля — все аккаунты {} — {}", p.name, tilde(&store))).file(store));
    let mine = cx.mcp_prof.get(&p.name).cloned().unwrap_or_default();
    if mine.is_empty() { t[T_MCP].push(Item::new("нет").col("muted").hint(format!("добавить: nest mcp add <имя> --profile {} -- <команда> …", p.name))); }
    for (n, s) in &mine {
        let mut it = mcp_level_item(cx, node, n, s, Some(&p.name));
        if cx.mcp_common.contains_key(n) { it.body.insert(0, ("перекрывает общий с тем же именем".into(), "yellow")); }
        t[T_MCP].push(it);
    }
    let mut want: Vec<String> = cx.mcp_common.keys().chain(mine.keys()).cloned().collect();
    want.sort(); want.dedup();
    t[T_MCP].push(Item::sec("итого получают аккаунты профиля (общие + профиля)"));
    t[T_MCP].push(Item::new(if want.is_empty() { "—".into() } else { want.join(", ") }).col("fg").hint(format!("подробно по аккаунтам и папкам: nest mcp --profile {}", p.name)));
    let mut v = vec![]; skill_level_items(cx, node, Some(&p.name), &mut v); t[T_SKILLS] = v;
    t[T_SKILLS].push(Item::sec("итого у аккаунтов профиля"));
    t[T_SKILLS].push(Item::new(skills::summary(&p.name)).col("fg"));
    let mut v = vec![]; plugin_level_items(cx, node, Some(&p.name), &mut v); t[T_PLUG] = v;
    t[T_RULES].push(Item::sec("уровень 2 — профиля (каждый агент, бот и воркер профиля)"));
    t[T_RULES].push(rules_item(Some(&p.name)));
    t[T_RULES].push(Item::sec("поверх — общие (уровень 1), см. «Общие»; уровень 3 — AGENTS.md/SOUL.md в папке бота"));
    let accs: Vec<Account> = cx.accs_of(Some(&p.name)).map(|v| v.acc.clone()).collect();
    for a in &accs { let it = rules_target_item(cx, node, a, false); t[T_RULES].push(it); }
    t[T_ACCESS] = access_profile(p);
    for b in bots_of(cx, |w| w.profile_name() == p.name) { let mut v = vec![]; job_items(cx, &b, &mut v); t[T_JOBS].extend(v); }
    if t[T_JOBS].is_empty() { t[T_JOBS].push(Item::new("ботов у профиля нет").col("muted")); }
    let (ws, bots) = profile::usage(&p.name);
    Node { depth: 1, label: p.name.clone(), sub: format!("{ws} пр-в · {bots} ботов"), color: color_key(&p.color),
           kind: Kind::Profile(p.clone()), tabs: t, file: Some(rules::file(Some(&p.name))) }
}

fn account_node(cx: &mut Ctx, p: &Profile, a: &Account, node: usize) -> Node {
    let mut t = empty_tabs();
    let v_idx = cx.accs.iter().position(|v| v.acc.name == a.name).unwrap();
    let (user, managed, linked, exists) = {
        let v = &cx.accs[v_idx];
        (v.user.clone(), v.managed.clone(), skills::Linked { changed: v.skills.changed.clone(), conflicts: v.skills.conflicts.clone(),
            linked: v.skills.linked, own: v.skills.own.clone() }, v.exists)
    };
    let cfile = if a.agent == "codex" { a.config_dir().join("config.toml") } else { a.claude_json() };
    // MCP
    t[T_MCP].push(Item::sec(format!("{} — у всех агентов аккаунта — {}", if a.agent == "codex" { "config.toml" } else { "-s user" }, tilde(&cfile))).file(cfile.clone()));
    if !exists { t[T_MCP].push(Item::new("папки аккаунта нет — агент здесь ещё не запускался").col("muted")); }
    let prof_mcp = cx.mcp_prof.get(&p.name).cloned().unwrap_or_default();
    if exists && user.is_empty() { t[T_MCP].push(Item::new("нет").col("muted")); }
    for s in &user {
        let (origin, hint) = if managed.contains(&s.name) {
            let lvl = if prof_mcp.contains_key(&s.name) { format!("профиля {}", p.name) } else { "общие".into() };
            (format!("{lvl} · от nest"), format!("меняется на уровне «{lvl}»: nest mcp rm|add {}{}", s.name,
                if prof_mcp.contains_key(&s.name) { format!(" --profile {}", p.name) } else { String::new() }))
        } else if a.agent == "codex" {
            ("свой аккаунта".into(), format!("свой: правка {} (вне блока nest)", tilde(&cfile)))
        } else {
            ("свой аккаунта".into(), format!("свой: {}claude mcp remove -s user {}", cfg_env(a), s.name))
        };
        let it = server_item(cx, node, s, &origin, cfile.clone(), hint);
        t[T_MCP].push(it);
    }
    // MCP уровней, которых у аккаунта нет
    let want: BTreeMap<String, Value> = { let mut m = cx.mcp_common.clone(); m.extend(prof_mcp.clone()); m };
    let missing: Vec<(String, Value)> = want.into_iter().filter(|(n, _)| !managed.contains(n)).collect();
    if exists && !missing.is_empty() {
        t[T_MCP].push(Item::sec("должны прийти от nest (общие/профиля), но не стоят"));
        for (n, s) in missing {
            let (txt, c, _) = mcp_in_acc(&cx.accs[v_idx], &n, &s);
            t[T_MCP].push(Item::new(n).col("fg").cell(mcpsync::kind(&s), "cyan").cell(txt, c).hint("nest mcp sync"));
        }
    }
    // скиллы
    if a.agent == "claude" {
        let sk = a.config_dir().join("skills");
        t[T_SKILLS].push(Item::sec(format!("скиллы аккаунта — {}", tilde(&sk))).file(sk.clone()));
        let want = skills::wanted(&p.name);
        let own_prof = skills::list(Some(&p.name));
        for name in want.keys() {
            let lvl = if own_prof.contains_key(name) { format!("профиля {}", p.name) } else { "общие".into() };
            let (st, c) = if linked.conflicts.contains(name) { ("занято своим (свой побеждает)", "yellow") }
                else if linked.changed.iter().any(|x| x == &format!("+{name}")) { ("✗ не подключён — nest skills sync", "red") }
                else { ("✓ ссылка nest", "green") };
            let (src, _) = skills::origin(if own_prof.contains_key(name) { Some(p.name.as_str()) } else { None }, name);
            t[T_SKILLS].push(Item::new(name).col("fg").cell(lvl, "accent2").cell(st, c).line(format!("источник: {src}"), "muted")
                .file(want[name].join("SKILL.md")));
        }
        for name in &linked.own {
            let conflict = linked.conflicts.contains(name);
            t[T_SKILLS].push(Item::new(name).col("fg").cell("свой аккаунта", "accent2")
                .cell(if conflict { "перекрывает общий/профиля" } else { "" }, "yellow").file(sk.join(name).join("SKILL.md"))
                .hint(format!("свой: папка {}", tilde(&sk.join(name)))));
        }
        for x in linked.changed.iter().filter(|x| x.starts_with('−')) {
            t[T_SKILLS].push(Item::new(x.trim_start_matches('−')).col("muted").cell("лишняя ссылка nest — уберёт nest skills sync", "yellow"));
        }
        if want.is_empty() && linked.own.is_empty() { t[T_SKILLS].push(Item::new("нет").col("muted")); }
    } else {
        t[T_SKILLS].push(Item::new("у Codex скиллы nest пока не раскладывает").col("muted"));
    }
    // плагины
    if a.agent == "claude" {
        let st = a.config_dir().join("settings.json");
        t[T_PLUG].push(Item::sec(format!("плагины аккаунта — {}", tilde(&st))).file(st.clone()));
        let mut ids: Vec<(String, String)> = Vec::new(); // (id, уровень)
        for (id, _) in skills::plugin_list(None) { ids.push((id, "общие".into())); }
        for (id, _) in skills::plugin_list(Some(&p.name)) { if !ids.iter().any(|x| x.0 == id) { ids.push((id, format!("профиля {}", p.name))); } }
        for id in skills::plugins_installed(a) { if !ids.iter().any(|x| x.0 == id) { ids.push((id, "свой аккаунта".into())); } }
        if ids.is_empty() { t[T_PLUG].push(Item::new("нет").col("muted")); }
        for (id, lvl) in ids {
            let (inst, off, ours) = skills::plugin_state(a, &id);
            let (s, c) = match (inst, off) {
                (false, _) => ("✗ не стоит — nest plugins sync", "red"),
                (true, true) => ("выкл", "muted"),
                (true, false) => ("✓ вкл", "green"),
            };
            let mut it = Item::new(&id).col("fg").cell(lvl.clone(), "accent2").cell(s, c);
            if ours { it = it.cell("поставил nest", "muted"); }
            it.hint = if lvl == "свой аккаунта" { format!("свой: {}claude plugin disable|uninstall {id}", cfg_env(a)) }
                else { "nest plugins rm|add … (уровень — слева)".into() };
            it.file = Some(st.clone());
            t[T_PLUG].push(it);
        }
    } else {
        t[T_PLUG].push(Item::new("плагины — только у Claude").col("muted"));
    }
    // правила
    t[T_RULES].push(Item::sec("глобальная память аккаунта (блок nest: общие + профиля; вне блока — своё)"));
    let it = rules_target_item(cx, node, a, true);
    t[T_RULES].push(it);
    t[T_ACCESS] = access_account(a);
    for b in bots_of(cx, |w| w.account_name() == a.name) { let mut v = vec![]; job_items(cx, &b, &mut v); t[T_JOBS].extend(v); }
    if t[T_JOBS].is_empty() { t[T_JOBS].push(Item::new("у ботов этого аккаунта заданий нет").col("muted")); }
    let info = crate::accinfo::get(a);
    let (_, lvl) = info.login_short();
    Node { depth: 2, label: format!("{} · {}", a.name, agent_title(a)), sub: if lvl == "none" { "нет входа".into() } else { info.email.clone().unwrap_or_default() },
           color: if a.agent == "codex" { "cyan" } else { "accent2" }, kind: Kind::Account, tabs: t, file: Some(cfile) }
}

#[allow(clippy::too_many_arguments)]
fn place_node(cx: &mut Ctx, p: &Profile, cjs: &[(Account, Option<Value>)], what: &str, name: &str, dir: &str, node: usize) -> Node {
    let mut t = empty_tabs();
    let d = PathBuf::from(dir);
    let ws: Option<Ws> = cx.ws.iter().find(|w| w.dir.trim_end_matches('/') == dir).cloned();
    // MCP
    t[T_MCP].push(Item::sec(format!("project и local — {}", tilde(&d))));
    let list = mcp::place_servers(dir, cjs);
    if list.is_empty() { t[T_MCP].push(Item::new("своих нет").col("muted").hint("для этой папки: claude mcp add -s project … в ней (.mcp.json)")); }
    for (scope, s) in &list {
        let (file, hint) = if scope == "project" {
            if json(&d.join(".mcp.json")).map(|v| v["mcpServers"].get(&s.name).is_some()).unwrap_or(false) {
                (d.join(".mcp.json"), format!("убрать: claude mcp remove -s project {} (в папке)", s.name))
            } else { (d.join(".codex/config.toml"), "правка .codex/config.toml в папке".into()) }
        } else {
            let acc = scope.trim_start_matches("local·");
            let a = profile::account(acc);
            (a.as_ref().map(|a| a.claude_json()).unwrap_or_default(),
             format!("убрать: {}claude mcp remove -s local {} (в папке)", a.filter(|a| a.dir.is_some()).map(|a| format!("CLAUDE_CONFIG_DIR={} ", tilde(&a.config_dir()))).unwrap_or_default(), s.name))
        };
        let it = server_item(cx, node, s, scope, file, hint);
        t[T_MCP].push(it);
    }
    if let Some(w) = &ws {
        let all = mcp::for_ws(w);
        t[T_MCP].push(Item::sec(format!("итого видит агент {} (аккаунт {}): user + local + project", w.name, w.account_name())));
        t[T_MCP].push(Item::new(if all.is_empty() { "—".to_string() } else {
            all.iter().map(|(sc, s)| format!("{} ({sc}{})", s.name, if s.note.is_empty() { String::new() } else { format!(", {}", s.note) })).collect::<Vec<_>>().join(", ")
        }).col("fg"));
    }
    // скиллы папки
    let sk = d.join(".claude/skills");
    t[T_SKILLS].push(Item::sec(format!("скиллы папки — {}", tilde(&sk))).file(sk.clone()));
    let mut n = 0;
    if let Ok(rd) = fs::read_dir(&sk) {
        let mut names: Vec<String> = rd.flatten().filter(|e| e.path().join("SKILL.md").is_file()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        for nm in names { n += 1; t[T_SKILLS].push(Item::new(&nm).col("fg").cell("project", "accent2").file(sk.join(&nm).join("SKILL.md"))); }
    }
    if n == 0 { t[T_SKILLS].push(Item::new("нет (общие и профиля приходят через аккаунт — см. аккаунт слева)").col("muted")); }
    // плагины папки
    let st = d.join(".claude/settings.json");
    t[T_PLUG].push(Item::sec(format!("плагины папки — {}", tilde(&st))).file(st.clone()));
    let en = json(&st).map(|v| v["enabledPlugins"].clone()).unwrap_or(Value::Null);
    match en.as_object() {
        Some(o) if !o.is_empty() => for (id, on) in o {
            let on = on.as_bool().unwrap_or(false);
            t[T_PLUG].push(Item::new(id).col("fg").cell("project", "accent2").cell(if on { "вкл" } else { "выкл" }, if on { "green" } else { "muted" }).file(st.clone()));
        },
        _ => t[T_PLUG].push(Item::new("нет").col("muted")),
    }
    // правила: файлы папки
    t[T_RULES].push(Item::sec(if what == "бот" { "уровень 3 — правила бота (поверх общих и профиля)" } else { "память проекта" }));
    let files: &[&str] = if what == "бот" { &["AGENTS.md", "SOUL.md", "CLAUDE.md", "MEMORY.md"] } else { &["CLAUDE.md", "AGENTS.md", ".claude/CLAUDE.md"] };
    let mut any = false;
    for f in files {
        let fp = d.join(f);
        if let Some(text) = read(&fp) {
            any = true;
            t[T_RULES].push(Item::new(*f).col("accent").cell(tilde(&fp), "muted").lines(text.trim_end(), "fg").file(fp)
                .hint(if what == "бот" { "правит бот сам или владелец" } else { "правка — в репозитории проекта" }));
        }
    }
    if !any { t[T_RULES].push(Item::new("файлов памяти в папке нет").col("muted")); }
    // доступ
    t[T_ACCESS].push(Item::sec("git папки"));
    let br = crate::gitinfo::branch(dir);
    let rem = git_remotes(dir);
    let mut g = Item::new("ветка").cell(br.unwrap_or_else(|| "не git".into()), "fg");
    for r in &rem { g.body.push((format!("push → {r}"), "fg")); }
    if !p.remotes.is_empty() { g.body.push((format!("профиль {} разрешает пуш только в: {}", p.name, p.remotes.join(", ")), "muted")); }
    t[T_ACCESS].push(g);
    if let Some(w) = &ws {
        if let Some(a) = w.account() { t[T_ACCESS].extend(access_account(&a)); }
    }
    t[T_ACCESS].push(Item::new("ssh/git/glab — профиля").col("muted").cell(format!("см. профиль {}", p.name), "muted"));
    // джобы
    match ws.as_ref().filter(|w| w.bot) {
        Some(w) => { let mut v = vec![]; job_items(cx, &w.name, &mut v); t[T_JOBS] = v; }
        None => t[T_JOBS].push(Item::new(if what == "бот" { "бот не в реестре nest — заданий нет" } else { "джобы бывают только у ботов" }).col("muted")),
    }
    let sub = format!("{}{}", tilde(&d), if list.is_empty() { String::new() } else { format!(" · MCP {}", list.len()) });
    Node { depth: 2, label: format!("{what} {name}"), sub, color: if what == "бот" { "magenta" } else { "fg" },
           kind: Kind::Place, tabs: t, file: Some(d) }
}

// ───────────────────────── Docker ─────────────────────────

/// Как выглядит состояние контейнера: значок, цвет, текст, упал ли.
struct CSt { icon: &'static str, col: &'static str, text: String, bad: bool }

/// Упал — не «остановили»: код не 0/130/143 (SIGINT/SIGTERM от docker stop), 137 — только если OOM
/// (137 бывает и от docker stop, когда программа не вышла по SIGTERM за 10 с).
fn crashed(c: &Container) -> bool {
    match c.state.as_str() {
        "restarting" | "dead" => true,
        "exited" => c.oom || !matches!(c.exit, None | Some(0 | 130 | 137 | 143)),
        _ => false,
    }
}

fn ago_txt(t: u64) -> String {
    if t == 0 { String::new() } else { format!(" · {} назад", age(t)) }
}

fn cstate(c: &Container) -> CSt {
    let code = c.exit.map(|e| e.to_string()).unwrap_or_else(|| "?".into());
    let oom = if c.oom { " · OOM" } else { "" };
    match c.state.as_str() {
        "running" => match c.health.as_str() {
            "unhealthy" => CSt { icon: "▲", col: "yellow", text: "работает · unhealthy".into(), bad: true },
            "starting" => CSt { icon: "▲", col: "green", text: "работает · проверка…".into(), bad: false },
            _ => CSt { icon: "▲", col: "green", text: "работает".into(), bad: false },
        },
        "restarting" => CSt { icon: "↻", col: "red", text: format!("перезапускается · код {code}"), bad: true },
        "paused" => CSt { icon: "‖", col: "yellow", text: "на паузе".into(), bad: false },
        "created" => CSt { icon: "○", col: "muted", text: "создан, не запускался".into(), bad: false },
        "dead" => CSt { icon: "✗", col: "red", text: "dead".into(), bad: true },
        "exited" if crashed(c) => CSt { icon: "✗", col: "red", text: format!("упал · код {code}{oom}{}", ago_txt(c.since)), bad: true },
        "exited" => {
            let k = if c.exit.unwrap_or(0) == 0 { String::new() } else { format!(" · код {code}") };
            CSt { icon: "■", col: "muted", text: format!("остановлен{k}{}", ago_txt(c.since)), bad: false }
        }
        s => CSt { icon: "?", col: "muted", text: s.to_string(), bad: false },
    }
}

fn pct(a: u64, b: Option<u64>) -> Option<u64> {
    b.filter(|b| *b > 0).map(|b| a * 100 / b)
}

/// Предупреждения Docker: демон упал / не отвечает, близко к лимиту, упавшие и нездоровые контейнеры.
fn dock_warns(ds: &[Daemon]) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    for d in ds {
        let p = &d.profile;
        if d.state == "failed" {
            out.push((format!("{p}: демон упал — systemctl --user status {}", d.unit), "red"));
        }
        if d.running() && !d.err.is_empty() {
            out.push((format!("{p}: dockerd не ответил — {}", d.err), "red"));
        }
        if d.running() {
            if let (Some(x), Some(h)) = (pct(d.mem, d.high), d.high) {
                if x >= 85 {
                    out.push((format!("{p}: память {} из {} ({x}%) — близко к лимиту: дальше ядро отбирает память, всё медленнее",
                                      docker::size(d.mem), docker::size(h)), if x >= 100 { "red" } else { "yellow" }));
                }
            }
        }
        for c in &d.containers {
            let s = cstate(c);
            if s.bad { out.push((format!("{p}: {} — {}", c.name, s.text), s.col)); }
        }
    }
    out
}

/// Контейнеры демона в порядке показа: compose-проекты по имени (без проекта — последними), внутри —
/// работающие первыми, потом по имени.
fn sorted(d: &Daemon) -> Vec<Container> {
    let mut v = d.containers.clone();
    v.sort_by(|a, b| a.project.is_empty().cmp(&b.project.is_empty()).then(a.project.cmp(&b.project))
        .then((a.state != "running").cmp(&(b.state != "running"))).then(a.name.cmp(&b.name)));
    v
}

/// Строки, по которым ходит выбор: демон профиля (w — разбудить) и его контейнеры.
#[derive(Clone, PartialEq, Debug)]
enum DRow { Daemon(String), Cont(String, String) }

fn dock_rows(ds: &[Daemon]) -> Vec<DRow> {
    let mut v = Vec::new();
    for d in ds {
        v.push(DRow::Daemon(d.profile.clone()));
        for c in sorted(d) { v.push(DRow::Cont(d.profile.clone(), c.id.clone())); }
    }
    v
}

fn daemon_state(d: &Daemon) -> (&'static str, &'static str, String) {
    match d.state.as_str() {
        "active" if !d.err.is_empty() => ("●", "red", "работает, но API не ответил".into()),
        "active" => ("●", "green", "работает".into()),
        "activating" => ("◐", "yellow", "просыпается…".into()),
        "deactivating" => ("◐", "yellow", "засыпает…".into()),
        "failed" => ("✗", "red", "упал".into()),
        "missing" => ("✗", "yellow", "нет юнита (sudo ./install.sh)".into()),
        "none" => ("✗", "muted", "Docker не установлен".into()),
        _ if d.socket => ("○", "muted", "спит — поднимется при первой команде docker".into()),
        _ => ("○", "yellow", format!("выключен — {} не слушает (nest setup)", docker::socket_unit(&d.profile))),
    }
}

/// Узел «Docker» профиля в дереве: данные — на вкладке Docker (живые), здесь — предупреждения на момент сборки.
fn docker_node(cx: &mut Ctx, p: &Profile, node: usize) -> Node {
    let d = cx.dock.iter().find(|d| d.profile == p.name).cloned().unwrap_or_default();
    for (t, _) in dock_warns(std::slice::from_ref(&d)) { cx.warns.push((format!("Docker {t}"), node, T_DOCKER)); }
    let mut t = empty_tabs();
    for (i, tab) in t.iter_mut().enumerate() {
        if i != T_DOCKER {
            tab.push(Item::new(format!("Docker профиля {} — вкладка 7 «Docker»", p.name)).col("muted").hint("Tab или 7"));
        }
    }
    let f = docker::daemon_json(&p.name);
    Node { depth: 2, label: "Docker".into(), sub: docker::short(&d), color: "cyan", kind: Kind::Docker(p.name.clone()),
           tabs: t, file: f.is_file().then_some(f) }
}

/// Живое состояние для вкладки Docker: фоновые потоки опрашивают, только пока вкладка открыта (want).
#[derive(Default)]
struct DockLive {
    daemons: Vec<Daemon>,
    at: u64,                                // когда обновлено (0 — ещё ни разу)
    du: HashMap<String, (u64, bool, u64)>,  // профиль → (байт на диске, неполно, когда)
    msg: Option<String>,                    // итог действия — в строку состояния
}

#[derive(Default)]
struct Dock {
    live: Arc<Mutex<DockLive>>,
    want: Arc<AtomicBool>,
    kick: Arc<AtomicBool>,
    names: Arc<Mutex<Vec<String>>>,
}

/// Размер папки данных Docker профиля на диске (у изолированного — от имени агента). Часть файлов контейнеров
/// принадлежит subuid (rootless) и не читается — тогда du выходит с ошибкой, а число — нижняя граница.
fn du(p: &str) -> (u64, bool) {
    let o = docker::cmd(p, "nice").args(["-n", "19", "du", "-s", "-B1", "--one-file-system"]).arg(docker::data_root(p))
        .stderr(Stdio::null()).output();
    match o {
        Ok(o) => {
            let b = String::from_utf8_lossy(&o.stdout).split_whitespace().next().and_then(|x| x.parse().ok()).unwrap_or(0);
            (b, b > 0 && !o.status.success()) // нет папки — 0
        }
        Err(_) => (0, true),
    }
}

fn start_dock(d: &Dock) {
    let (live, want, kick, names) = (d.live.clone(), d.want.clone(), d.kick.clone(), d.names.clone());
    std::thread::spawn(move || loop {
        if want.load(Relaxed) {
            kick.store(false, Relaxed);
            let n = names.lock().map(|v| v.clone()).unwrap_or_default();
            let ds = docker::status(&n, true); // спящих не будит: API — только у active
            if let Ok(mut l) = live.lock() { l.daemons = ds; l.at = crate::util::now(); }
        }
        for _ in 0..10 {
            if kick.load(Relaxed) { break; }
            std::thread::sleep(Duration::from_millis(250));
        }
    });
    let (live, want, names) = (d.live.clone(), d.want.clone(), d.names.clone());
    std::thread::spawn(move || loop {
        if want.load(Relaxed) {
            for p in names.lock().map(|v| v.clone()).unwrap_or_default() {
                let old = live.lock().ok().and_then(|l| l.du.get(&p).map(|x| x.2)).unwrap_or(0);
                if crate::util::now().saturating_sub(old) < 60 { continue; }
                let (b, part) = du(&p);
                if let Ok(mut l) = live.lock() { l.du.insert(p, (b, part, crate::util::now())); }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    });
}

/// docker CLI на сокет профиля (через прокси — как обычный клиент: простой docker-idle считается верно).
fn docker_cmd(p: &str) -> Command {
    docker::cmd(p, "docker")
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum DAct { Stop, Restart, Remove }

struct Confirm { act: DAct, profile: String, id: String, name: String }

impl DAct {
    /// (команда docker, вопрос, идёт, готово)
    fn verb(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            DAct::Stop => ("stop", "Остановить", "останавливаю", "остановлен"),
            DAct::Restart => ("restart", "Перезапустить", "перезапускаю", "перезапущен"),
            DAct::Remove => ("rm", "Удалить", "удаляю", "удалён"),
        }
    }
}

/// Выполнить подтверждённое действие фоном; итог — в строку состояния, сразу новый опрос.
fn dock_do(d: &Dock, c: Confirm) {
    let (live, kick) = (d.live.clone(), d.kick.clone());
    std::thread::spawn(move || {
        let (cmd, _, _, done) = c.act.verb();
        let msg = match docker_cmd(&c.profile).args([cmd, "--", c.id.as_str()]).output() {
            Ok(o) if o.status.success() => format!("{} ({}): {done}", c.name, c.profile),
            Ok(o) => format!("{}: {}", c.name, crate::util::clip(String::from_utf8_lossy(&o.stderr).trim(), 200)),
            Err(e) => format!("docker: {e}"),
        };
        if let Ok(mut l) = live.lock() { l.msg = Some(msg); }
        kick.store(true, Relaxed);
    });
}

/// Явно разбудить демон профиля (сокет — тоже, если выключен).
fn dock_wake(d: &Dock, p: &str) -> String {
    let r = docker::cmd(p, "systemctl").args(["--user", "start", "--no-block"])
        .args([docker::socket_unit(p), docker::service(p)]).output();
    d.kick.store(true, Relaxed);
    match r {
        Ok(o) if o.status.success() => format!("бужу Docker {p}… (заснёт сам через ~10 мин без контейнеров)"),
        Ok(o) => format!("не вышло: {}", String::from_utf8_lossy(&o.stderr).trim()),
        Err(e) => format!("systemctl: {e}"),
    }
}

extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Логи контейнера в less: последние 200 строк (конец), follow — следить (less +F; Ctrl+C — перестать,
/// q — выйти). docker logs — в своей группе процессов (Ctrl+C в less его не трогает), nest на это время
/// игнорирует SIGINT; после выхода из less docker гасим.
fn show_logs(p: &str, id: &str, name: &str, follow: bool) -> String {
    let mut dk = docker::cmd(p, "sh");
    dk.args(["-c", "exec docker logs --tail 200 -t \"$@\" 2>&1", "sh"]);
    if follow { dk.arg("-f"); }
    if !docker::valid_id(id) { return format!("{id}: не id контейнера"); }
    dk.args(["--", id]).stdout(Stdio::piped()).stderr(Stdio::null());
    use std::os::unix::process::CommandExt;
    dk.process_group(0);
    let mut child = match dk.spawn() { Ok(c) => c, Err(e) => return format!("docker logs: {e}") };
    let esc: String = format!("логи {name} ({p}) · {} · q — выход",
                              if follow { "следим, Ctrl+C — стоп, F — снова" } else { "200 строк, F — следить за концом" })
        .chars().flat_map(|c| if "?:.%\\".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
    let out = child.stdout.take().map(Stdio::from).unwrap_or(Stdio::null());
    let old = unsafe { signal(2, 1) }; // SIGINT → SIG_IGN
    let r = Command::new("less").env("LESSSECURE", "1").args([if follow { "+F" } else { "+G" }, &format!("-Ps{esc}")]).stdin(out).status();
    unsafe { signal(2, old); }
    // SIGTERM группе: у изолированного профиля там sudo — он передаст его docker logs (SIGKILL передать не смог бы)
    unsafe { kill(-(child.id() as i32), 15); }
    let _ = child.wait();
    match r { Ok(_) => String::new(), Err(e) => format!("less: {e}") }
}

/// Отрисовка вкладки Docker: сводка (не прокручивается), демоны и контейнеры таблицей по compose-проектам.
fn draw_dock(f: &mut Frame, app: &App, area: Rect) {
    let ds = app.dock_view();
    let (at, du_map) = app.dock.live.lock().map(|l| (l.at, l.du.clone())).unwrap_or_default();
    let width = area.width as usize;
    let st = |c: &str| Style::new().fg(app.col(c));
    let bold = |c: &str| Style::new().fg(app.col(c)).add_modifier(Modifier::BOLD);
    let mut head: Vec<Line> = Vec::new();
    if ds.iter().all(|d| d.state == "none") {
        head.push(Line::styled("Docker не установлен (/usr/bin/dockerd) — его ставит install.sh", st("muted")));
        f.render_widget(Paragraph::new(head), area);
        return;
    }
    // сводка
    let mut s = vec![Span::styled("Работает  ", bold("accent"))];
    let (mut up, mut mem) = (0usize, 0u64);
    for (i, d) in ds.iter().enumerate() {
        if i > 0 { s.push(Span::styled(" · ", st("muted"))); }
        s.push(Span::styled(format!("{} ", d.profile), bold("fg")));
        if d.running() {
            s.push(Span::styled(format!("{} ▲", d.up()), st(if d.up() > 0 { "green" } else { "muted" })));
            s.push(Span::styled(format!(" {}", docker::size(d.mem)), st("fg")));
            up += d.up(); mem += d.mem;
        } else {
            s.push(Span::styled(docker::short(d), st("muted")));
        }
    }
    if ds.len() > 1 {
        s.push(Span::styled(format!("   всего {up} ▲ · {}", docker::size(mem)), st("accent")));
    }
    head.push(Line::from(s));
    let warns = dock_warns(&ds);
    if warns.is_empty() {
        head.push(Line::styled("✓ упавших контейнеров нет, до лимитов памяти далеко", st("green")));
    }
    for (t, c) in warns.iter().take(4) {
        head.push(Line::from(vec![Span::styled("⚠ ", st(c)), Span::styled(crate::util::clip(t, width.saturating_sub(3)), st(c))]));
    }
    if warns.len() > 4 { head.push(Line::styled(format!("  … и ещё {}", warns.len() - 4), st("muted"))); }
    head.push(Line::styled(if at == 0 { "обновляю… (опрос — только пока открыта эта вкладка)".to_string() }
                           else { format!("обновлено {} назад · раз в 2.5 с, пока открыта вкладка · спящие демоны не будим", age(at)) }, st("muted")));
    let [ha, ba] = Layout::vertical([Constraint::Length(head.len() as u16 + 1), Constraint::Min(1)]).areas(area);
    f.render_widget(Paragraph::new(head), ha);

    // колонки таблицы: по содержимому, сжимаются порты → образ → имя
    let all: Vec<(&Daemon, &Container)> = ds.iter().flat_map(|d| d.containers.iter().map(move |c| (d, c))).collect();
    let mem_txt = |d: &Daemon, c: &Container| -> String {
        if c.state != "running" { return "—".into(); }
        match pct(c.mem, d.high) { Some(x) => format!("{} · {x}%", docker::size(c.mem)), None => docker::size(c.mem) }
    };
    let cnt = |v: &str| v.chars().count();
    let mut w_name = all.iter().map(|(_, c)| cnt(&c.name)).max().unwrap_or(0).clamp(3, 32);
    let mut w_img = all.iter().map(|(_, c)| cnt(&c.image)).max().unwrap_or(0).clamp(5, 40);
    let mut w_st = all.iter().map(|(_, c)| cnt(&cstate(c).text) + 2).max().unwrap_or(0).clamp(9, 36);
    let w_up = 6;
    let w_cpu = 6;
    let w_mem = all.iter().map(|(d, c)| cnt(&mem_txt(d, c))).max().unwrap_or(0).max(6);
    let mut w_ports = all.iter().map(|(_, c)| cnt(&c.ports.join(" "))).max().unwrap_or(0).max(5);
    // узкое окно: сжимаем порты → образ → состояние → имя, не хватило — образ прячем
    let fixed = 4 + 2 * 6 + w_up + w_cpu + w_mem;
    let mut over = (fixed + w_name + w_img + w_st + w_ports).saturating_sub(width);
    let mut shrink = |w: &mut usize, min: usize| { let cut = over.min(w.saturating_sub(min)); *w -= cut; over -= cut; };
    shrink(&mut w_ports, 8);
    shrink(&mut w_img, 10);
    shrink(&mut w_st, 14);
    shrink(&mut w_name, 10);
    shrink(&mut w_img, 0);
    let pad = |t: &str, w: usize| -> String { let t = crate::util::clip(t, w); format!("{t}{}", " ".repeat(w.saturating_sub(t.chars().count()))) };
    let img = |t: &str| if w_img == 0 { String::new() } else { format!("  {}", pad(t, w_img)) };

    let rows = dock_rows(&ds);
    let sel = app.dock_sel(&rows);
    let focus = app.right;
    let mut lines: Vec<Line> = Vec::new();
    let mut sel_range = (0, 0);
    let mark = |on: bool| if on { Span::styled("▌", Style::new().fg(app.col("accent"))) } else { Span::raw(" ") };
    for d in &ds {
        if ds.len() > 1 {
            if !lines.is_empty() { lines.push(Line::raw("")); }
            lines.push(Line::styled(format!("── профиль {} ", d.profile), bold("accent2")));
        }
        // демон
        let on = sel.as_ref() == Some(&DRow::Daemon(d.profile.clone()));
        let begin = lines.len();
        let (icon, col, text) = daemon_state(d);
        let mut l1 = vec![mark(on), Span::styled(" демон   ", bold("fg")), Span::styled(format!("{icon} {text}"), bold(col)),
                          Span::styled(format!("   {}", d.unit), st("muted"))];
        if d.running() {
            l1.push(Span::styled(format!("   память {}", docker::size(d.mem)), st("fg")));
        }
        match (d.high, d.max) {
            (Some(h), m) => {
                let x = pct(d.mem, Some(h)).filter(|_| d.running());
                l1.push(Span::styled(format!("{} {}{}", if d.running() { " из" } else { "   лимит" }, docker::size(h),
                                             x.map(|x| format!(" ({x}%)")).unwrap_or_default()),
                                     st(match x { Some(x) if x >= 100 => "red", Some(x) if x >= 85 => "yellow", _ => "fg" })));
                if let Some(m) = m { l1.push(Span::styled(format!(", макс. {}", docker::size(m)), st("muted"))); }
            }
            (None, _) => l1.push(Span::styled("   без лимита", st("muted"))),
        }
        let mut ln = Line::from(l1);
        if on && focus { ln = ln.style(Style::new().bg(app.col("surface"))); }
        lines.push(ln);
        let lead = || vec![mark(on), Span::raw("         ")];
        lines.push(Line::from([lead(), vec![Span::styled("сокет ", st("muted")), Span::styled(format!("unix://{}", docker::sock(&d.profile).display()), st("fg")),
            Span::styled(if d.socket { " — слушает" } else { " — не слушает" }, st(if d.socket { "muted" } else { "yellow" }))]].concat()));
        let size = match du_map.get(&d.profile) {
            None => "размер считаю…".to_string(),
            Some((0, false, _)) => "папки нет".into(),
            Some((b, part, t)) => format!("{}{} на диске ({} назад{})", if *part { "≥ " } else { "" }, docker::size(*b), age(*t),
                                          if *part { "; часть файлов контейнеров не читается — rootless" } else { "" }),
        };
        lines.push(Line::from([lead(), vec![Span::styled("данные ", st("muted")), Span::styled(tilde(&docker::data_root(&d.profile)), st("fg")),
            Span::styled(format!(" — {size}"), st("muted"))]].concat()));
        if !d.running() {
            let why = if matches!(d.state.as_str(), "missing" | "none") { "" } else { "контейнеры не опрашиваем, чтобы не будить демон · w — разбудить" };
            if !why.is_empty() { lines.push(Line::from([lead(), vec![Span::styled(why, st("muted").add_modifier(Modifier::ITALIC))]].concat())); }
        } else if !d.err.is_empty() {
            lines.push(Line::from([lead(), vec![Span::styled(crate::util::clip(&d.err, width.saturating_sub(12)), st("red"))]].concat()));
        } else if d.containers.is_empty() {
            lines.push(Line::from([lead(), vec![Span::styled("контейнеров нет", st("muted"))]].concat()));
        }
        if on { sel_range = (begin, lines.len()); }
        if d.containers.is_empty() { continue; }
        // таблица
        lines.push(Line::raw(""));
        lines.push(Line::styled(format!("    {}{}  {}  {:>w_up$}  {:>w_cpu$}  {}  {}", pad("ИМЯ", w_name), img("ОБРАЗ"), pad("СОСТОЯНИЕ", w_st),
                                        "ВРЕМЯ", "CPU", pad("ПАМЯТЬ", w_mem), "ПОРТЫ"), st("muted").add_modifier(Modifier::BOLD)));
        let list = sorted(d);
        let grouped = list.iter().any(|c| !c.project.is_empty());
        let mut cur: Option<&str> = None;
        for c in &list {
            if grouped && cur != Some(c.project.as_str()) {
                cur = Some(c.project.as_str());
                let (n, r) = (list.iter().filter(|x| x.project == c.project).count(), list.iter().filter(|x| x.project == c.project && x.state == "running").count());
                let (t, col) = if c.project.is_empty() { ("без compose".to_string(), "muted") } else { (format!("compose: {}", c.project), "cyan") };
                lines.push(Line::from(vec![Span::raw("  "), Span::styled(format!("▾ {t}"), bold(col)), Span::styled(format!("  {r} ▲ из {n}"), st("muted"))]));
            }
            let on = sel.as_ref() == Some(&DRow::Cont(d.profile.clone(), c.id.clone()));
            let s = cstate(c);
            let up = if c.state == "running" && c.since > 0 { age(c.since) } else { "—".into() };
            let cpu = c.cpu.map(|v| format!("{v:.1}%")).unwrap_or_else(|| if c.state == "running" { "…".into() } else { "—".into() });
            let mx = pct(c.mem, d.high).filter(|_| c.state == "running");
            let row_bg = if on && focus { Style::new().bg(app.col("surface")) } else { Style::new() };
            let cell = |t: String, c: &str| Span::styled(t, st(c).patch(row_bg));
            let mut v = vec![mark(on), Span::styled(format!("   {}", pad(&c.name, w_name)), bold("fg").patch(row_bg)),
                cell(img(&c.image), "muted"),
                cell(format!("  {}", pad(&format!("{} {}", s.icon, s.text), w_st)), s.col),
                cell(format!("  {up:>w_up$}"), "fg"),
                cell(format!("  {cpu:>w_cpu$}"), if c.cpu.unwrap_or(0.0) >= 80.0 { "yellow" } else { "fg" }),
                cell(format!("  {}", pad(&mem_txt(d, c), w_mem)), match mx { Some(x) if x >= 85 => "red", Some(x) if x >= 60 => "yellow", _ => "fg" }),
                cell(format!("  {}", crate::util::clip(&c.ports.join(" "), w_ports.max(1))), "cyan")];
            if on && focus {
                let used: usize = v.iter().map(|s| s.content.chars().count()).sum();
                v.push(cell(" ".repeat(width.saturating_sub(used)), "fg"));
            }
            if on { sel_range = (lines.len(), lines.len() + 1); }
            lines.push(Line::from(v));
        }
    }
    // прокрутка: выбранная строка на экране
    let h = ba.height as usize;
    let mut top = app.dtop.get();
    if sel_range.0 < top { top = sel_range.0; }
    if sel_range.1 > top + h { top = (sel_range.1 - h).min(sel_range.0); }
    top = top.min(lines.len().saturating_sub(1));
    app.dtop.set(top);
    let more = lines.len() > top + h;
    f.render_widget(Paragraph::new(lines.into_iter().skip(top).take(h).collect::<Vec<_>>()), ba);
    if more && ba.height > 0 {
        let r = Rect { x: ba.x + ba.width.saturating_sub(10), y: ba.y + ba.height - 1, width: 10.min(ba.width), height: 1 };
        f.render_widget(Paragraph::new(Span::styled(" ↓ ещё ", Style::new().fg(app.col("bg")).bg(app.col("muted")))), r);
    }
}

/// Клавиши вкладки Docker. None — не наша, дальше общая обработка.
fn dock_key(app: &mut App, code: KeyCode) -> Option<Act> {
    let ds = app.dock_view();
    let rows = dock_rows(&ds);
    if rows.is_empty() { return None; }
    let cur = app.dock_sel(&rows);
    let pos = cur.as_ref().and_then(|c| rows.iter().position(|r| r == c)).unwrap_or(0);
    let cont = match &cur {
        Some(DRow::Cont(p, id)) => ds.iter().find(|d| &d.profile == p).and_then(|d| d.containers.iter().find(|c| &c.id == id)).map(|c| (p.clone(), c.clone())),
        _ => None,
    };
    let need = |app: &mut App| { app.status = "выбери контейнер (↑↓ справа)".into(); Some(Act::None) };
    match code {
        KeyCode::Down | KeyCode::Char('j') if app.right => { app.dsel = rows.get(pos + 1).or(rows.get(pos)).cloned(); Some(Act::None) }
        KeyCode::Up | KeyCode::Char('k') if app.right => { app.dsel = rows.get(pos.saturating_sub(1)).cloned(); Some(Act::None) }
        KeyCode::PageDown if app.right => { app.dsel = rows.get((pos + 10).min(rows.len() - 1)).cloned(); Some(Act::None) }
        KeyCode::PageUp if app.right => { app.dsel = rows.get(pos.saturating_sub(10)).cloned(); Some(Act::None) }
        KeyCode::Home | KeyCode::Char('g') if app.right => { app.dsel = rows.first().cloned(); Some(Act::None) }
        KeyCode::End | KeyCode::Char('G') if app.right => { app.dsel = rows.last().cloned(); Some(Act::None) }
        KeyCode::Char('l') | KeyCode::Char('f') | KeyCode::Enter if app.right || code != KeyCode::Enter => {
            let Some((p, c)) = cont else { return if code == KeyCode::Enter { Some(Act::None) } else { need(app) } };
            Some(Act::Logs(p, c.id, c.name, code == KeyCode::Char('f')))
        }
        KeyCode::Char(k @ ('s' | 'r' | 'd')) => {
            let Some((p, c)) = cont else { return need(app) };
            let act = match k { 's' => DAct::Stop, 'r' => DAct::Restart, _ => DAct::Remove };
            if act == DAct::Stop && c.state != "running" && c.state != "restarting" { app.status = format!("{} не работает — останавливать нечего", c.name); return Some(Act::None); }
            if act == DAct::Remove && (c.state == "running" || c.state == "restarting" || c.state == "paused") {
                app.status = format!("{} работает — удалить можно только остановленный (сначала s)", c.name);
                return Some(Act::None);
            }
            app.confirm = Some(Confirm { act, profile: p, id: c.id, name: c.name });
            Some(Act::None)
        }
        KeyCode::Char('w') => {
            let p = match &cur { Some(DRow::Daemon(p)) | Some(DRow::Cont(p, _)) => p.clone(), None => return Some(Act::None) };
            let d = ds.iter().find(|d| d.profile == p);
            app.status = match d {
                Some(d) if d.running() => format!("Docker {p} и так работает"),
                Some(d) if matches!(d.state.as_str(), "missing" | "none") => format!("Docker {p}: {}", daemon_state(d).2),
                _ => dock_wake(&app.dock, &p),
            };
            Some(Act::None)
        }
        _ => None,
    }
}

// ───────────────────────── текстом ─────────────────────────

/// Файл из дома агента — только просмотр (аудит 2, С2): прочитан от имени агента (iso::read_text), очищен
/// и показан в less без -R; редактор владельца по пути агента не открываем (ссылка, FIFO, конфиг редактора).
fn view(f: &Path) {
    let text = crate::iso::read_text(f, 4 << 20).unwrap_or_else(|| "(не прочитать: нет файла, не обычный файл или нет доступа)".into());
    let Ok(mut ch) = Command::new("less").env("LESSSECURE", "1").stdin(std::process::Stdio::piped()).spawn() else { return };
    if let Some(mut i) = ch.stdin.take() {
        let _ = std::io::Write::write_all(&mut i, format!("{}\n\n{}", tilde(f), crate::util::safe_text(&text, true)).as_bytes());
    }
    let _ = ch.wait();
}

/// `nest atlas --dump [узел]` — всё текстом (проверка без экрана). Узел — подстрока названия.
pub fn dump(only: Option<&str>) {
    // в выводе — тексты агентов (правила, MCP, Docker): только очищенными (аудит 2, С3)
    macro_rules! p { ($($t:tt)*) => { println!("{}", crate::util::safe_text(&format!($($t)*), true)) } }
    let a = collect();
    for l in &a.summary { p!("{}", l.iter().map(|x| x.0.as_str()).collect::<String>()); }
    p!("предупреждений: {}", a.warns.len());
    for w in &a.warns { p!("  ! {} [{} · {}]", w.text, a.nodes[w.node].label, TABS[w.tab]); }
    for n in &a.nodes {
        if let Some(o) = only { if !n.label.contains(o) { continue; } }
        if matches!(n.kind, Kind::Warn) { continue; }
        p!("\n{}■ {}  {}", "  ".repeat(n.depth), n.label, n.sub);
        if let Kind::Docker(p) = &n.kind {
            p!("  ── Docker ──");
            for (t, _) in dock_warns(&docker::status(&[p.clone()], false)) { p!("    ! {t}"); }
            docker::cli(&["--profile", p]);
            continue;
        }
        for (ti, tab) in n.tabs.iter().enumerate() {
            if ti == T_DOCKER && tab.is_empty() { continue; }
            p!("  ── {} ──", TABS[ti]);
            for it in tab {
                if it.section { p!("    [{}]", it.title); continue; }
                let cells: Vec<&str> = it.cells.iter().map(|c| c.0.as_str()).filter(|c| !c.is_empty()).collect();
                p!("    {}  {}", it.title, cells.join(" · "));
                for (b, _) in &it.body { p!("        {b}"); }
                if !it.hint.is_empty() { p!("        → {}", it.hint); }
            }
        }
    }
}

// ───────────────────────── экран ─────────────────────────

struct App {
    a: Atlas,
    c: Colors,
    sel: usize,            // узел (индекс в a.nodes)
    tab: usize,
    item: usize,           // выбранная запись справа
    right: bool,           // фокус справа
    folded: HashSet<usize>,
    search: Option<String>, // ввод поиска
    query: String,
    status: String,
    glab: Arc<Mutex<HashMap<String, Vec<String>>>>,
    top: std::cell::Cell<usize>, // первая строка справа (прокрутка)
    dock: Dock,
    dsel: Option<DRow>,            // выбор на вкладке Docker
    dtop: std::cell::Cell<usize>,
    confirm: Option<Confirm>,      // s/r/d ждут y/N
    last_node: usize,              // узел, на котором был reset_item (вход в узел Docker → вкладка Docker)
}

impl App {
    fn col(&self, k: &str) -> Color {
        if k.is_empty() { return Color::Reset; }
        let (r, g, b) = self.c.rgb(k);
        Color::Rgb(r, g, b)
    }
    fn visible(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut hide_below: Option<usize> = None;
        for (i, n) in self.a.nodes.iter().enumerate() {
            if let Some(d) = hide_below { if n.depth > d { continue; } hide_below = None; }
            out.push(i);
            if self.folded.contains(&i) { hide_below = Some(n.depth); }
        }
        out
    }
    fn has_kids(&self, i: usize) -> bool {
        self.a.nodes.get(i + 1).map(|n| n.depth > self.a.nodes[i].depth).unwrap_or(false)
    }
    fn items(&self) -> Vec<Item> {
        let n = &self.a.nodes[self.sel];
        let mut v = n.tabs[self.tab].clone();
        if let (Kind::Profile(p), T_ACCESS) = (&n.kind, self.tab) {
            let g = self.glab.lock().ok().and_then(|m| m.get(&p.name).cloned());
            let mut it = Item::new("glab auth status").col("fg");
            match g {
                None => it = it.cell("проверяю…", "muted"),
                Some(lines) => {
                    let ok = lines.iter().any(|l| l.contains("Logged in"));
                    it = it.cell(if ok { "вход есть" } else { "входа нет" }, if ok { "green" } else { "yellow" });
                    for l in lines { it.body.push((l, "fg")); }
                }
            }
            it.hint = "токен не читаем и не показываем (без -t)".into();
            v.push(it);
        }
        v
    }
    fn selectable(items: &[Item]) -> Vec<usize> {
        items.iter().enumerate().filter(|(_, i)| !i.section).map(|(i, _)| i).collect()
    }
    /// Профили, чей Docker показывает вкладка: узел Docker/профиль/аккаунт/папка — свой профиль, Общие — все.
    fn view_profiles(&self) -> Vec<String> {
        match &self.a.nodes[self.sel].kind {
            Kind::Docker(p) => vec![p.clone()],
            Kind::Profile(p) => vec![p.name.clone()],
            Kind::Account | Kind::Place => (0..self.sel).rev()
                .find_map(|i| if let Kind::Profile(p) = &self.a.nodes[i].kind { Some(vec![p.name.clone()]) } else { None })
                .unwrap_or_default(),
            _ => self.a.dock.iter().map(|d| d.profile.clone()).collect(),
        }
    }
    /// Docker этих профилей: живой опрос, а пока его нет — снимок на момент сборки.
    fn dock_view(&self) -> Vec<Daemon> {
        let names = self.view_profiles();
        let live = self.dock.live.lock().ok().filter(|l| l.at > 0).map(|l| l.daemons.clone());
        let src = live.as_ref().unwrap_or(&self.a.dock);
        names.iter().filter_map(|n| src.iter().find(|d| &d.profile == n).cloned()).collect()
    }
    /// Выбранная строка: прежняя, если есть; иначе первый контейнер; иначе первый демон.
    fn dock_sel(&self, rows: &[DRow]) -> Option<DRow> {
        if let Some(s) = self.dsel.as_ref().filter(|s| rows.contains(s)) { return Some(s.clone()); }
        rows.iter().find(|r| matches!(r, DRow::Cont(..))).or(rows.first()).cloned()
    }
    fn reset_item(&mut self) {
        if self.sel != self.last_node {
            self.last_node = self.sel;
            if matches!(self.a.nodes[self.sel].kind, Kind::Docker(_)) { self.tab = T_DOCKER; }
            self.dtop.set(0);
        }
        let items = self.items();
        self.item = Self::selectable(&items).first().copied().unwrap_or(0);
        self.top.set(0);
    }
    fn matches(&self, node: usize, q: &str) -> Option<(usize, usize)> {
        let n = &self.a.nodes[node];
        if matches!(n.kind, Kind::Warn) { return None; }
        let q = q.to_lowercase();
        if n.label.to_lowercase().contains(&q) {
            return Some((self.tab, 0));
        }
        for (ti, tab) in n.tabs.iter().enumerate() {
            if let Some(ii) = tab.iter().position(|it| !it.section && it.text().to_lowercase().contains(&q)) {
                return Some((ti, ii));
            }
        }
        None
    }
    fn find(&mut self, fwd: bool) {
        if self.query.is_empty() { return; }
        let n = self.a.nodes.len();
        let q = self.query.clone();
        // сначала — дальше в этом же узле и вкладке
        let items = self.items();
        let ql = q.to_lowercase();
        let here: Vec<usize> = items.iter().enumerate().filter(|(_, it)| !it.section && it.text().to_lowercase().contains(&ql)).map(|(i, _)| i).collect();
        let next_here = if fwd { here.iter().find(|&&i| i > self.item) } else { here.iter().rev().find(|&&i| i < self.item) };
        if let Some(&i) = next_here { self.item = i; self.right = true; return; }
        for k in 1..=n {
            let i = if fwd { (self.sel + k) % n } else { (self.sel + n - k) % n };
            if let Some((tab, item)) = self.matches(i, &q) {
                self.sel = i;
                self.folded.retain(|f| !(*f < i && self.a.nodes[*f].depth < self.a.nodes[i].depth));
                self.tab = tab;
                self.reset_item();
                if item > 0 || self.a.nodes[i].tabs[tab].get(item).map(|x| x.text().to_lowercase().contains(&ql)).unwrap_or(false) {
                    self.item = item;
                    self.right = true;
                }
                self.status = format!("найдено: {} · {}", self.a.nodes[i].label, TABS[tab]);
                return;
            }
        }
        self.status = format!("«{q}» не найдено");
    }
    fn reload(&mut self) {
        let label = self.a.nodes.get(self.sel).map(|n| n.label.clone());
        self.a = collect();
        self.sel = label.and_then(|l| self.a.nodes.iter().position(|n| n.label == l)).unwrap_or(1.min(self.a.nodes.len() - 1));
        self.item = self.item.min(self.items().len().saturating_sub(1));
        start_glab(&self.a, &self.glab);
        if let Ok(mut n) = self.dock.names.lock() { *n = self.a.dock.iter().map(|d| d.profile.clone()).collect(); }
        self.dock.kick.store(true, Relaxed);
    }
}

fn start_glab(a: &Atlas, store: &Arc<Mutex<HashMap<String, Vec<String>>>>) {
    if let Ok(mut m) = store.lock() { m.clear(); }
    for n in &a.nodes {
        if let Kind::Profile(p) = &n.kind {
            let (p, store) = (p.clone(), store.clone());
            std::thread::spawn(move || {
                let v = glab_status(&p);
                if let Ok(mut m) = store.lock() { m.insert(p.name.clone(), v); }
            });
        }
    }
}

enum Act { None, Quit, Edit(PathBuf), Logs(String, String, String, bool) }

pub fn run() -> std::io::Result<()> {
    let a = collect();
    let glab = Arc::new(Mutex::new(HashMap::new()));
    start_glab(&a, &glab);
    let dock = Dock::default();
    if let Ok(mut n) = dock.names.lock() { *n = a.dock.iter().map(|d| d.profile.clone()).collect(); }
    start_dock(&dock);
    let mut app = App { a, c: Colors::load(), sel: 1, tab: 0, item: 0, right: false, folded: HashSet::new(), search: None,
                        query: String::new(), status: String::new(), glab, top: std::cell::Cell::new(0),
                        dock, dsel: None, dtop: std::cell::Cell::new(0), confirm: None, last_node: 1 };
    if app.a.warns.is_empty() { app.status = "предупреждений нет".into(); }
    app.reset_item();
    let mut term = ratatui::init();
    let res = loop {
        // Docker опрашиваем, только пока открыта его вкладка; открыли — сразу
        let want = app.tab == T_DOCKER;
        if want && !app.dock.want.swap(true, Relaxed) { app.dock.kick.store(true, Relaxed); }
        if !want { app.dock.want.store(false, Relaxed); }
        if let Some(m) = app.dock.live.lock().ok().and_then(|mut l| l.msg.take()) { app.status = m; }
        if let Err(e) = term.draw(|f| { draw(f, &app); crate::util::scrub(f.buffer_mut()) }) { break Err(e); }
        if !event::poll(Duration::from_millis(500))? { continue; }
        let Event::Key(k) = event::read()? else { continue };
        if k.kind != KeyEventKind::Press { continue; }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') { break Ok(()); }
        match key(&mut app, k.code) {
            Act::None => {}
            Act::Quit => break Ok(()),
            Act::Edit(f) => {
                ratatui::restore();
                let agent = crate::iso::reader_of(&f).is_some();
                if agent { view(&f); } else {
                    let _ = Command::new("sh").args(["-c", "${VISUAL:-${EDITOR:-nano}} \"$1\"", "sh"]).arg(&f).status();
                }
                term = ratatui::init();
                app.reload();
                app.status = if agent { format!("{} — файл агента: только просмотр (правит сам агент)", tilde(&f)) }
                             else { format!("{} — закрыт, данные перечитаны", tilde(&f)) };
            }
            Act::Logs(p, id, name, follow) => {
                ratatui::restore();
                let e = show_logs(&p, &id, &name, follow);
                term = ratatui::init();
                app.status = e;
            }
        }
    };
    ratatui::restore();
    res
}

fn latin(c: char) -> char {
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбюЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭЯЧСМИТЬБЮ.";
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.QWERTYUIOP{}ASDFGHJKL:\"ZXCVBNM<>/";
    RU.chars().position(|r| r == c).and_then(|i| EN.chars().nth(i)).unwrap_or(c)
}

fn key(app: &mut App, code: KeyCode) -> Act {
    if let Some(s) = app.search.as_mut() {
        match code {
            KeyCode::Esc => { app.search = None; }
            KeyCode::Enter => { app.query = s.clone(); app.search = None; app.find(true); }
            KeyCode::Backspace => { s.pop(); }
            KeyCode::Char(c) => s.push(c),
            _ => {}
        }
        return Act::None;
    }
    let code = match code { KeyCode::Char(c) => KeyCode::Char(latin(c)), c => c };
    app.status.clear();
    if let Some(c) = app.confirm.take() {
        if matches!(code, KeyCode::Char('y') | KeyCode::Char('Y')) {
            let (_, _, doing, _) = c.act.verb();
            app.status = format!("{doing} {} ({})…", c.name, c.profile);
            dock_do(&app.dock, c);
        } else {
            app.status = "отменено".into();
        }
        return Act::None;
    }
    if app.tab == T_DOCKER {
        if let Some(a) = dock_key(app, code) { return a; }
    }
    let vis = app.visible();
    let pos = vis.iter().position(|&i| i == app.sel).unwrap_or(0);
    let items = app.items();
    let sel_items = App::selectable(&items);
    let ipos = sel_items.iter().position(|&i| i == app.item).unwrap_or(0);
    match code {
        KeyCode::Char('q') => return Act::Quit,
        KeyCode::Esc if !app.query.is_empty() => { app.query.clear(); }
        KeyCode::Esc if app.right => app.right = false,
        KeyCode::Esc => return Act::Quit,
        KeyCode::Char('/') => app.search = Some(String::new()),
        KeyCode::Char('n') => app.find(true),
        KeyCode::Char('N') => app.find(false),
        KeyCode::Char('r') => { app.reload(); app.status = "перечитано".into(); }
        KeyCode::Tab => { app.tab = (app.tab + 1) % TABS.len(); app.reset_item(); }
        KeyCode::BackTab => { app.tab = (app.tab + TABS.len() - 1) % TABS.len(); app.reset_item(); }
        KeyCode::Char(c @ '1'..='7') => { app.tab = c as usize - '1' as usize; app.reset_item(); }
        KeyCode::Left | KeyCode::Char('h') => {
            if app.right { app.right = false; }
            else if app.has_kids(app.sel) && !app.folded.contains(&app.sel) { app.folded.insert(app.sel); }
            else if let Some(p) = (0..app.sel).rev().find(|&i| app.a.nodes[i].depth < app.a.nodes[app.sel].depth) { app.sel = p; app.reset_item(); }
        }
        KeyCode::Right | KeyCode::Char('l') => {
            if !app.right && app.folded.contains(&app.sel) { app.folded.remove(&app.sel); }
            else { app.right = true; }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if app.right { if let Some(&i) = sel_items.get(ipos + 1) { app.item = i; } }
            else if let Some(&i) = vis.get(pos + 1) { app.sel = i; app.reset_item(); }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if app.right { if ipos > 0 { app.item = sel_items[ipos - 1]; } }
            else if pos > 0 { app.sel = vis[pos - 1]; app.reset_item(); }
        }
        KeyCode::PageDown => {
            if app.right { app.item = *sel_items.get((ipos + 5).min(sel_items.len().saturating_sub(1))).unwrap_or(&app.item); }
            else { app.sel = vis[(pos + 10).min(vis.len() - 1)]; app.reset_item(); }
        }
        KeyCode::PageUp => {
            if app.right { app.item = *sel_items.get(ipos.saturating_sub(5)).unwrap_or(&app.item); }
            else { app.sel = vis[pos.saturating_sub(10)]; app.reset_item(); }
        }
        KeyCode::Home | KeyCode::Char('g') => { if app.right { app.item = sel_items.first().copied().unwrap_or(0); } else { app.sel = vis[0]; app.reset_item(); } }
        KeyCode::End | KeyCode::Char('G') => { if app.right { app.item = sel_items.last().copied().unwrap_or(0); } else { app.sel = *vis.last().unwrap(); app.reset_item(); } }
        KeyCode::Enter => {
            if app.right {
                if let Some(j) = items.get(app.item).and_then(|i| i.jump) {
                    let tab = app.a.warns.iter().find(|w| w.node == j).map(|w| w.tab).unwrap_or(0);
                    app.sel = j; app.tab = tab; app.right = false; app.reset_item();
                    app.folded.retain(|f| *f >= j);
                }
            } else if app.has_kids(app.sel) {
                if !app.folded.remove(&app.sel) { app.folded.insert(app.sel); }
            } else { app.right = true; }
        }
        KeyCode::Char('e') => {
            let f = if app.right { items.get(app.item).and_then(|i| i.file.clone()) } else { None }
                .or_else(|| app.a.nodes[app.sel].file.clone());
            match f {
                Some(f) if f.is_dir() => app.status = format!("{} — папка; e открывает файлы", tilde(&f)),
                Some(f) => return Act::Edit(f),
                None => app.status = "у этой записи нет файла".into(),
            }
        }
        _ => {}
    }
    Act::None
}

// ───────────────────────── отрисовка ─────────────────────────

/// Перенос цветных кусков по словам: строки не длиннее width, продолжение — с отступом indent.
fn wrap(segs: Vec<(String, Style)>, width: usize, indent: usize, lead: Vec<Span<'static>>, cont: Vec<Span<'static>>) -> Vec<Line<'static>> {
    let width = width.max(indent + 10);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let lead_w: usize = lead.iter().map(|s| s.content.chars().count()).sum();
    let mut cur: Vec<Span<'static>> = lead;
    let mut w = lead_w;
    let start_w = lead_w;
    let new_line = |cur: &mut Vec<Span<'static>>, w: &mut usize, lines: &mut Vec<Line<'static>>| {
        lines.push(Line::from(std::mem::take(cur)));
        *cur = cont.clone();
        cur.push(Span::raw(" ".repeat(indent.saturating_sub(cont.iter().map(|s| s.content.chars().count()).sum()))));
        *w = indent;
    };
    for (text, st) in segs {
        // слова вместе с пробелами после них
        let mut tokens: Vec<String> = Vec::new();
        let mut t = String::new();
        for ch in text.chars() {
            if ch == ' ' && !t.ends_with(' ') && !t.is_empty() { t.push(ch); tokens.push(std::mem::take(&mut t)); continue; }
            t.push(ch);
        }
        if !t.is_empty() { tokens.push(t); }
        for tok in tokens {
            let tw = tok.chars().count();
            let trimmed = tok.trim_end().chars().count();
            if w + trimmed > width && w > start_w.max(indent) {
                new_line(&mut cur, &mut w, &mut lines);
                if tok.trim().is_empty() { continue; }
            }
            if indent + tw > width {
                // слово длиннее строки — режем по символам
                let mut rest: Vec<char> = tok.chars().collect();
                while !rest.is_empty() {
                    let room = width.saturating_sub(w).max(1);
                    let part: String = rest.iter().take(room).collect();
                    rest.drain(..part.chars().count());
                    w += part.chars().count();
                    cur.push(Span::styled(part, st));
                    if !rest.is_empty() { new_line(&mut cur, &mut w, &mut lines); }
                }
                continue;
            }
            w += tw;
            cur.push(Span::styled(tok, st));
        }
    }
    lines.push(Line::from(cur));
    lines
}

fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    f.render_widget(Block::new().style(Style::new().bg(app.col("bg")).fg(app.col("fg"))), area);
    let title = Style::new().fg(app.col("accent")).add_modifier(Modifier::BOLD);
    let warn_n = app.a.warns.len();
    let show_w = warn_n.min(3);
    let sum_h = 2 + app.a.summary.len() as u16 + 1 + show_w as u16;
    let [top, mid, bottom] = Layout::vertical([Constraint::Length(sum_h), Constraint::Min(5), Constraint::Length(1)]).areas(area);
    // сводка
    let b = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(app.col("surface")))
        .title(Span::styled(" nest atlas — карта настроек агентов (только чтение; Docker — s r d после y) ", title));
    let inner = b.inner(top);
    f.render_widget(b, top);
    let mut l: Vec<Line> = app.a.summary.iter().map(|row| Line::from(row.iter().map(|(t, c)| Span::styled(t.clone(), Style::new().fg(app.col(c)))).collect::<Vec<_>>())).collect();
    if warn_n == 0 {
        l.push(Line::styled("✓ предупреждений нет", Style::new().fg(app.col("green"))));
    } else {
        l.push(Line::from(vec![Span::styled(format!("⚠ предупреждений: {warn_n}"), Style::new().fg(app.col("yellow")).add_modifier(Modifier::BOLD)),
            Span::styled("  (все — узел «Предупреждения» слева, Enter на записи — перейти)", Style::new().fg(app.col("muted")))]));
        for w in app.a.warns.iter().take(show_w) {
            l.push(Line::from(vec![Span::styled("  • ", Style::new().fg(app.col("yellow"))), Span::raw(crate::util::clip(&w.text, inner.width as usize - 6))]));
        }
    }
    f.render_widget(Paragraph::new(l), inner);
    // дерево
    let tree_w = ((mid.width as u32 * 26 / 100) as u16).clamp(30.min(mid.width), 48);
    let [left, right] = Layout::horizontal([Constraint::Length(tree_w), Constraint::Min(20)]).areas(mid);
    let lb = Block::bordered().border_type(BorderType::Rounded)
        .border_style(Style::new().fg(app.col(if app.right { "surface" } else { "accent" })))
        .title(Span::styled(" уровни ", if app.right { Style::new().fg(app.col("muted")) } else { title }));
    let li = lb.inner(left);
    f.render_widget(lb, left);
    let vis = app.visible();
    let h = li.height as usize;
    let pos = vis.iter().position(|&i| i == app.sel).unwrap_or(0);
    let start = pos.saturating_sub(h.saturating_sub(1));
    let mut tl: Vec<Line> = Vec::new();
    for &i in vis.iter().skip(start).take(h) {
        let n = &app.a.nodes[i];
        let fold = if app.has_kids(i) { if app.folded.contains(&i) { "▸ " } else { "▾ " } } else { "  " };
        let mut st = Style::new().fg(app.col(n.color));
        if n.depth <= 1 { st = st.add_modifier(Modifier::BOLD); }
        let mut spans = vec![Span::raw(format!("{}{fold}", "  ".repeat(n.depth))), Span::styled(n.label.clone(), st)];
        let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
        let sub = match &n.kind {
            Kind::Docker(p) => app.dock.live.lock().ok().filter(|l| l.at > 0)
                .and_then(|l| l.daemons.iter().find(|d| &d.profile == p).map(docker::short)).unwrap_or_else(|| n.sub.clone()),
            _ => n.sub.clone(),
        };
        if !sub.is_empty() && used + 2 < li.width as usize {
            spans.push(Span::styled(format!("  {}", crate::util::clip(&sub, li.width as usize - used - 2)), Style::new().fg(app.col("muted"))));
        }
        let mut line = Line::from(spans);
        if i == app.sel {
            line = line.style(Style::new().bg(app.col(if app.right { "surface" } else { "overlay" })));
        }
        tl.push(line);
    }
    f.render_widget(Paragraph::new(tl), li);
    // вкладки + подробности
    let [tabs_a, det] = Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).areas(right);
    let mut ts: Vec<Span> = vec![Span::raw(" ")];
    let node = &app.a.nodes[app.sel];
    const SHORT: [&str; 7] = ["MCP", "Скиллы", "Плагины", "Правила", "SSH", "Джобы", "Docker"];
    const TINY: [&str; 7] = ["MCP", "Скил", "Плаг", "Прав", "SSH", "Джоб", "Dock"];
    let mut counts: Vec<usize> = node.tabs.iter().map(|t| if matches!(node.kind, Kind::Warn) { 0 } else { t.iter().filter(|x| !x.section).count() }).collect();
    counts[T_DOCKER] = app.dock_view().iter().map(|d| d.containers.len()).sum();
    // подписи вкладок: полные → короткие → без счётчиков → совсем короткие (узкое окно)
    let make = |names: &[&str; 7], cnt: bool| -> Vec<String> {
        names.iter().enumerate().map(|(i, t)| format!(" {} {t}{} ", i + 1, if cnt && counts[i] > 0 { format!(" ·{}", counts[i]) } else { String::new() })).collect()
    };
    let room = tabs_a.width as usize;
    let fits = |v: &Vec<String>| v.iter().map(|x| x.chars().count() + 1).sum::<usize>() + 1 <= room;
    let labels = [make(&TABS, true), make(&SHORT, true), make(&SHORT, false), make(&TINY, false)]
        .into_iter().find(|v| fits(v)).unwrap_or_else(|| (1..=7).map(|i| format!(" {i} ")).collect());
    for (i, label) in labels.into_iter().enumerate() {
        ts.push(if i == app.tab { Span::styled(label, Style::new().bg(app.col("accent")).fg(app.col("bg")).add_modifier(Modifier::BOLD)) }
                else { Span::styled(label, Style::new().fg(app.col("muted"))) });
        ts.push(Span::raw(" "));
    }
    f.render_widget(Paragraph::new(Line::from(ts)), tabs_a);
    let rb = Block::bordered().border_type(BorderType::Rounded)
        .border_style(Style::new().fg(app.col(if app.right { "accent" } else { "surface" })))
        .title(Span::styled(format!(" {} · {} ", match &node.kind { Kind::Docker(p) => format!("Docker {p}"), _ => node.label.clone() }, TABS[app.tab]), if app.right { title } else { Style::new().fg(app.col("fg")) }));
    let ri = rb.inner(det);
    f.render_widget(rb, det);
    if app.tab == T_DOCKER && !matches!(node.kind, Kind::Warn) { draw_dock(f, app, ri); } else { draw_items(f, app, ri); }
    draw_bottom(f, app, bottom);
}

fn draw_items(f: &mut Frame, app: &App, ri: Rect) {
    let acc = Style::new().fg(app.col("accent"));
    let items = app.items();
    let width = ri.width as usize;
    // ширина колонок: по содержимому, с потолком
    let tw = items.iter().filter(|i| !i.section).map(|i| i.title.chars().count()).max().unwrap_or(0).min(width / 4).clamp(4, 34);
    let ncol = items.iter().map(|i| i.cells.len()).max().unwrap_or(0);
    let mut cw = vec![0usize; ncol];
    for it in items.iter().filter(|i| !i.section) {
        for (k, (c, _)) in it.cells.iter().enumerate() {
            if k + 1 < it.cells.len() { cw[k] = cw[k].max(c.chars().count().min(28)); }
        }
    }
    let ql = app.query.to_lowercase();
    let mut lines: Vec<Line> = Vec::new();
    let mut sel_range = (0, 0);
    for (ii, it) in items.iter().enumerate() {
        if it.section {
            if !lines.is_empty() { lines.push(Line::raw("")); }
            lines.extend(wrap(vec![(format!("── {} ", it.title), Style::new().fg(app.col("accent2")).add_modifier(Modifier::BOLD))], width, 3, vec![], vec![]));
            continue;
        }
        let is_sel = ii == app.item;
        let hit = !ql.is_empty() && it.text().to_lowercase().contains(&ql);
        let mark = if is_sel { Span::styled("▌", acc) } else if hit { Span::styled("◆", Style::new().fg(app.col("yellow"))) } else { Span::raw(" ") };
        let begin = lines.len();
        let mut tst = Style::new().fg(app.col(if it.tcol.is_empty() { "fg" } else { it.tcol })).add_modifier(Modifier::BOLD);
        if is_sel && app.right { tst = tst.bg(app.col("surface")); }
        let mut segs = vec![(format!(" {:<tw$}", it.title), tst)];
        for (k, (c, col)) in it.cells.iter().enumerate() {
            if c.is_empty() { continue; }
            let pad = if k + 1 < it.cells.len() { cw[k] } else { 0 };
            segs.push(("  ".into(), Style::new()));
            segs.push((format!("{c:<pad$}"), Style::new().fg(app.col(col))));
        }
        let cont = vec![if is_sel { Span::styled("▌", acc) } else { Span::raw(" ") }];
        let ind = if it.cells.iter().all(|c| c.0.is_empty()) { 5 } else { tw + 4 };
        lines.extend(wrap(segs, width, ind, vec![mark.clone()], cont.clone()));
        for (b, col) in &it.body {
            let lead = vec![cont[0].clone(), Span::raw("    ")];
            lines.extend(wrap(vec![(b.clone(), Style::new().fg(app.col(col)))], width, 5, lead, cont.clone()));
        }
        if !it.hint.is_empty() {
            let lead = vec![cont[0].clone(), Span::raw("    ")];
            lines.extend(wrap(vec![("→ ".into(), Style::new().fg(app.col("cyan"))), (it.hint.clone(), Style::new().fg(app.col("muted")).add_modifier(Modifier::ITALIC))],
                width, 7, lead, cont.clone()));
        }
        if is_sel { sel_range = (begin, lines.len()); }
    }
    // прокрутка: выбранная запись на экране (длинная — с начала)
    let h = ri.height as usize;
    let mut top = app.top.get();
    if sel_range.0 < top { top = sel_range.0; }
    if sel_range.1 > top + h { top = (sel_range.1 - h).min(sel_range.0); }
    if app.item == App::selectable(&items).first().copied().unwrap_or(0) { top = 0; }
    top = top.min(lines.len().saturating_sub(1));
    app.top.set(top);
    let more_below = lines.len() > top + h;
    let view: Vec<Line> = lines.into_iter().skip(top).take(h).collect();
    f.render_widget(Paragraph::new(view), ri);
    if more_below && ri.height > 0 {
        let r = Rect { x: ri.x + ri.width.saturating_sub(10), y: ri.y + ri.height - 1, width: 10.min(ri.width), height: 1 };
        f.render_widget(Paragraph::new(Span::styled(" ↓ ещё ", Style::new().fg(app.col("bg")).bg(app.col("muted")))), r);
    }
}

fn draw_bottom(f: &mut Frame, app: &App, bottom: Rect) {
    let acc = Style::new().fg(app.col("accent"));
    let title = Style::new().fg(app.col("accent")).add_modifier(Modifier::BOLD);
    let k = |s: &str| Span::styled(s.to_string(), Style::new().fg(app.col("accent")).add_modifier(Modifier::BOLD));
    let t = |s: &str| Span::styled(s.to_string(), Style::new().fg(app.col("muted")));
    let bl = if let Some(c) = &app.confirm {
        let (_, q, _, _) = c.act.verb();
        let extra = match c.act { DAct::Remove => " (тома остаются)", DAct::Stop => " (SIGTERM, через 10 с — SIGKILL)", DAct::Restart => "" };
        Line::from(vec![Span::styled(format!(" {q} контейнер {} профиля {}{extra}? ", c.name, c.profile), Style::new().fg(app.col("bg")).bg(app.col("red")).add_modifier(Modifier::BOLD)),
                        k("  y"), t(" — да, "), k("любая другая"), t(" — нет")])
    } else if let Some(s) = &app.search {
        Line::from(vec![Span::styled(" / ", title), Span::raw(s.clone()), Span::styled("█", acc), Span::styled("   Enter — искать, Esc — отмена", Style::new().fg(app.col("muted")))])
    } else if !app.status.is_empty() {
        Line::styled(format!(" {}", app.status), Style::new().fg(app.col("yellow")))
    } else if app.tab == T_DOCKER && !matches!(app.a.nodes[app.sel].kind, Kind::Warn) {
        Line::from(vec![k(" ↑↓"), t(" выбор  "), k("←→"), t(" дерево/таблица  "), k("l"), t(" логи  "), k("f"), t(" следить  "),
                        k("s"), t(" остановить  "), k("r"), t(" перезапустить  "), k("d"), t(" удалить остановленный  "), k("w"), t(" разбудить демон  "),
                        k("Tab 1-7"), t(" вкладки  "), k("q"), t(" выход   "), t("(s r d — только после y)")])
    } else {
        let mut v = vec![k(" ↑↓ jk"), t(" выбор  "), k("←→ hl"), t(" дерево/подробности  "), k("Enter"), t(" раскрыть  "), k("Tab 1-7"), t(" вкладки  "),
                         k("/"), t(" поиск  "), k("n N"), t(" дальше  "), k("e"), t(" открыть файл в $EDITOR  "), k("r"), t(" перечитать  "), k("q"), t(" выход")];
        if !app.query.is_empty() { v.push(t(&format!("   поиск: «{}» (Esc — сбросить)", app.query))); }
        Line::from(v)
    };
    f.render_widget(Paragraph::new(bl), bottom);
}

/// `nest atlas open`: окно alacritty на весь экран (класс nest-atlas, i3 делает его полноэкранным).
/// Уже открыто и в фокусе — закрыть, открыто не в фокусе — перейти.
pub fn open() {
    crate::toggle_window("nest-atlas", &["atlas"]);
}

pub fn cli(rest: &[&str]) -> i32 {
    match rest {
        [] => match run() { Ok(()) => 0, Err(e) => { eprintln!("nest: {e}"); 1 } },
        ["open"] => { open(); 0 }
        ["--dump"] => { dump(None); 0 }
        ["--dump", n] => { dump(Some(n)); 0 }
        _ => { eprintln!("nest atlas [open | --dump [узел]]"); 2 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_hidden() {
        let a: Vec<String> = ["--api-key", "abc", "-y", "pkg@1.2.3", "--token=xyz"].iter().map(|s| s.to_string()).collect();
        let s = show_args(&a);
        assert!(!s.contains("abc") && !s.contains("xyz"), "{s}");
        assert!(s.contains("pkg@1.2.3"));
    }

    #[test]
    fn url_clean() {
        assert_eq!(show_url("https://u:p@host.io/mcp?key=1"), "https://host.io/mcp");
    }

    #[test]
    fn wrap_width() {
        let l = wrap(vec![("слово ".repeat(30), Style::new())], 40, 4, vec![], vec![]);
        assert!(l.len() > 3);
        for x in &l { assert!(x.width() <= 40, "{}", x.width()); }
    }
}
