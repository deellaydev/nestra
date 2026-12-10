// nest usage — кто сколько тратит токенов (решение владельца 9 декабря: экономия токенов).
// Источник — журналы самих агентов в папках аккаунтов профиля (общая история профиля — одна на всех):
//   Claude: <аккаунт>/projects/<ключ папки>/<id>.jsonl и …/<id>/subagents/*.jsonl; строки type=assistant →
//           message.usage {input_tokens, cache_creation_input_tokens (+ cache_creation.ephemeral_5m/1h),
//           cache_read_input_tokens, output_tokens, speed, inference_geo}, message.model, message.id.
//           Одно сообщение — несколько строк (по блоку), usage в них тот же: считаем id один раз. Копии разговора
//           (/background, fork — chain.rs) повторяют старые сообщения: id считаем один раз на все файлы.
//   Codex:  <аккаунт>/sessions/ГГГГ/ММ/ДД/rollout-*.jsonl: session_meta (id, cwd), turn_context.model,
//           event_msg token_count → info.last_token_usage {input_tokens (вместе с cached), cached_input_tokens,
//           cache_write_input_tokens, output_tokens}; одинаковый total подряд — повтор, не ответ.
// Папки агента изолированного профиля — от его имени (iso: find и чтение — как ag-<профиль>).
// Кэш — по файлу (путь, размер, mtime): ~/.cache/nest/usage-<профиль>.json; изменился — читаем файл заново.
// Пространство/бот — по id разговора в реестре, иначе по папке (cwd журнала внутри папки пространства).
use crate::util::NAME;
use crate::reg::Ws;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Цены Anthropic за 1M токенов: input, cache write 5m, cache write 1h, cache read, output.
/// Источник: https://platform.claude.com/docs/en/about-claude/pricing (Model pricing), проверено 2026-12-09.
/// fast mode (usage.speed = "fast") — ×2 по всем видам (Fable 5.2 $16/$80, Opus 5.5 $8/$40, Opus 5 $10/$50);
/// inference_geo = "us" — ×1.1. Haiku 5.5 — дороже (HAIKU_55_LONG), если запрос (input + cache) > 100 000.
/// Модели нет в таблице (gpt-* Codex, новая) — «?» без стоимости.
const PRICES: &[(&str, [f64; 5])] = &[
    ("claude-fable-5-2", [8.0, 10.0, 16.0, 0.20, 40.0]),
    ("claude-mythos-5-2", [8.0, 10.0, 16.0, 0.20, 40.0]),
    ("claude-fable-5-1", [10.0, 12.5, 20.0, 0.25, 50.0]),
    ("claude-mythos-5-1", [10.0, 12.5, 20.0, 0.25, 50.0]),
    ("claude-fable-5", [10.0, 12.5, 20.0, 1.0, 50.0]),
    ("claude-mythos-5", [10.0, 12.5, 20.0, 1.0, 50.0]),
    ("claude-opus-5-5", [4.0, 5.0, 8.0, 0.20, 20.0]),
    ("claude-opus-5", [5.0, 6.25, 10.0, 0.50, 25.0]),
    ("claude-opus-4-8", [5.0, 6.25, 10.0, 0.50, 25.0]),
    ("claude-opus-4-7", [5.0, 6.25, 10.0, 0.50, 25.0]),
    ("claude-opus-4-6", [5.0, 6.25, 10.0, 0.50, 25.0]),
    ("claude-opus-4-5", [5.0, 6.25, 10.0, 0.50, 25.0]),
    ("claude-opus-4-1", [15.0, 18.75, 30.0, 1.50, 75.0]),
    ("claude-opus-4", [15.0, 18.75, 30.0, 1.50, 75.0]),
    ("claude-sonnet-5-5", [2.0, 2.5, 4.0, 0.10, 10.0]),
    ("claude-sonnet-5", [2.0, 2.5, 4.0, 0.20, 10.0]),
    ("claude-sonnet-4-6", [3.0, 3.75, 6.0, 0.30, 15.0]),
    ("claude-sonnet-4-5", [3.0, 3.75, 6.0, 0.30, 15.0]),
    ("claude-sonnet-4", [3.0, 3.75, 6.0, 0.30, 15.0]),
    ("claude-haiku-5-5", [0.10, 0.125, 0.20, 0.01, 0.50]),
    ("claude-haiku-4-5", [1.0, 1.25, 2.0, 0.10, 5.0]),
];
const HAIKU_55_LONG: [f64; 5] = [0.50, 0.625, 1.0, 0.05, 2.50];

/// Один ответ модели.
#[derive(Clone, Debug, PartialEq)]
pub struct Rec {
    pub id: String,
    pub ts: u64,
    pub model: String,
    pub input: u64,
    pub cw5: u64, // запись в кэш на 5 минут
    pub cw1: u64, // на час
    pub cr: u64,  // чтение кэша
    pub out: u64,
    pub k: f64,   // множитель цены: fast ×2, us ×1.1
}

impl Rec {
    /// Контекст ответа: всё, что модель прочла.
    pub fn ctx(&self) -> u64 { self.input + self.cw5 + self.cw1 + self.cr }
    /// Стоимость по ценам API, $; None — цены модели нет.
    pub fn cost(&self) -> Option<f64> {
        let p = price(&self.model, self.ctx())?;
        let t = [self.input, self.cw5, self.cw1, self.cr, self.out];
        Some(t.iter().zip(p).map(|(n, x)| *n as f64 * x).sum::<f64>() / 1e6 * self.k)
    }
    fn to_json(&self) -> Value {
        json!([self.id, self.ts, self.model, self.input, self.cw5, self.cw1, self.cr, self.out, self.k])
    }
    fn from_json(v: &Value) -> Option<Rec> {
        let n = |i: usize| v.get(i).and_then(Value::as_u64);
        Some(Rec { id: v.get(0)?.as_str()?.into(), ts: n(1)?, model: v.get(2)?.as_str()?.into(), input: n(3)?, cw5: n(4)?,
                   cw1: n(5)?, cr: n(6)?, out: n(7)?, k: v.get(8)?.as_f64()? })
    }
}

/// «claude-opus-4-5-20251101», «claude-opus-5-5[1m]» → id из таблицы.
fn price(model: &str, prompt: u64) -> Option<[f64; 5]> {
    let mut m = model.split('[').next().unwrap_or("");
    if let Some((base, date)) = m.rsplit_once('-') {
        if date.len() == 8 && date.chars().all(|c| c.is_ascii_digit()) { m = base; }
    }
    if m == "claude-haiku-5-5" && prompt > 100_000 { return Some(HAIKU_55_LONG); }
    PRICES.iter().find(|(id, _)| *id == m).map(|(_, p)| *p)
}

/// Разобранный файл журнала.
#[derive(Clone, Debug, Default)]
pub struct Parsed {
    pub cwd: String,
    pub session: String,
    pub recs: Vec<Rec>,
}

fn num(v: &Value) -> u64 { v.as_u64().unwrap_or(0) }

pub fn parse_claude(text: &str, session: &str) -> Parsed {
    let mut p = Parsed { session: session.into(), ..Default::default() };
    let mut at: HashMap<String, usize> = HashMap::new();
    for l in text.lines() {
        if !p.cwd.is_empty() && !l.contains("\"assistant\"") { continue; }
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        if p.cwd.is_empty() { if let Some(c) = v["cwd"].as_str() { p.cwd = c.into(); } }
        if v["type"] != "assistant" { continue; }
        let (m, u) = (&v["message"], &v["message"]["usage"]);
        let model = m["model"].as_str().unwrap_or("");
        if !u.is_object() || model.starts_with('<') { continue; } // <synthetic> — не ответ API
        let cw = num(&u["cache_creation_input_tokens"]);
        let cw1 = num(&u["cache_creation"]["ephemeral_1h_input_tokens"]).min(cw);
        let mut k = if u["speed"] == "fast" { 2.0 } else { 1.0 };
        if u["inference_geo"] == "us" { k *= 1.1; }
        let id = m["id"].as_str().or(v["uuid"].as_str()).unwrap_or("").to_string();
        let r = Rec { ts: v["timestamp"].as_str().and_then(crate::accinfo::rfc3339).unwrap_or(0), model: model.into(),
                      input: num(&u["input_tokens"]), cw5: cw - cw1, cw1, cr: num(&u["cache_read_input_tokens"]),
                      out: num(&u["output_tokens"]), k, id: id.clone() };
        match at.get(&id) {
            Some(&i) => p.recs[i] = r, // та же реплика следующим блоком — usage не меньше
            None => { at.insert(id, p.recs.len()); p.recs.push(r); }
        }
    }
    p
}

pub fn parse_codex(text: &str) -> Parsed {
    let mut p = Parsed::default();
    let (mut model, mut last) = (String::new(), None);
    for l in text.lines() {
        if !["session_meta", "turn_context", "token_count"].iter().any(|k| l.contains(k)) { continue; }
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        let pl = &v["payload"];
        match (v["type"].as_str(), pl["type"].as_str()) {
            (Some("session_meta"), _) => {
                p.cwd = pl["cwd"].as_str().unwrap_or("").into();
                p.session = pl["id"].as_str().unwrap_or("").into();
            }
            (Some("turn_context"), _) => model = pl["model"].as_str().unwrap_or("").into(),
            (Some("event_msg"), Some("token_count")) => {
                let total = num(&pl["info"]["total_token_usage"]["total_tokens"]);
                let u = &pl["info"]["last_token_usage"];
                if !u.is_object() || last == Some(total) { continue; }
                last = Some(total);
                let input = num(&u["input_tokens"]);
                let cr = num(&u["cached_input_tokens"]).min(input);
                let cw = num(&u["cache_write_input_tokens"]).min(input - cr);
                p.recs.push(Rec { id: format!("{}#{total}", p.session), ts: v["timestamp"].as_str().and_then(crate::accinfo::rfc3339).unwrap_or(0),
                                  model: model.clone(), input: input - cr - cw, cw5: cw, cw1: 0, cr, out: num(&u["output_tokens"]), k: 1.0 });
            }
            _ => {}
        }
    }
    p
}

// ---------- файлы ----------

struct File {
    path: String,
    size: u64,
    mtime: String, // как печатает find (%T@) — только сравнивать
    codex: bool,
}

/// Журналы под папками roots одним find: от имени агента изолированного профиля или владельца. -H — сами
/// roots могут быть ссылками (общая история профиля), внутри ссылки не идём; один файл через разные
/// ссылки — один раз (устройство + inode).
fn list(roots: &[(PathBuf, bool)]) -> Vec<File> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut groups: HashMap<Option<String>, Vec<&(PathBuf, bool)>> = HashMap::new();
    for r in roots { groups.entry(crate::iso::reader_of(&r.0)).or_default().push(r); }
    for (who, rs) in groups {
        let mut c = match &who { Some(w) => crate::iso::command_of(w, "find", &[]), None => std::process::Command::new("find") };
        c.arg("-H").args(rs.iter().map(|r| &r.0)).args(["-maxdepth", "5", "-name", "*.jsonl", "-type", "f", "-printf", "%D:%i\\t%s\\t%T@\\t%p\\0"]);
        let Ok(o) = c.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output() else { continue };
        for e in o.stdout.split(|b| *b == 0) {
            let s = String::from_utf8_lossy(e);
            let f: Vec<&str> = s.splitn(4, '\t').collect();
            if f.len() != 4 || !seen.insert(f[0].to_string()) { continue; }
            let Some(r) = rs.iter().find(|r| Path::new(f[3]).starts_with(&r.0)) else { continue };
            out.push(File { size: f[1].parse().unwrap_or(0), mtime: f[2].into(), path: f[3].into(), codex: r.1 });
        }
    }
    out
}

fn cache_path(profile: &str) -> PathBuf {
    let base = std::env::var("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|_| crate::util::home().join(".cache"));
    base.join(crate::util::NAME).join(format!("usage-{profile}.json"))
}

/// Разобранные журналы профиля: из кэша, если файл не менялся; файлы, не менявшиеся с since, не читаем.
fn load(profile: &str, since: u64) -> Vec<(f64, Parsed)> {
    let mut roots: Vec<(PathBuf, bool)> = Vec::new();
    for a in crate::profile::accounts().into_iter().filter(|a| a.profile == profile) {
        let r = if a.agent == "codex" { (a.config_dir().join("sessions"), true) } else { (a.config_dir().join("projects"), false) };
        if !roots.contains(&r) { roots.push(r); }
    }
    let cp = cache_path(profile);
    let old: Value = std::fs::read_to_string(&cp).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let mut cache = serde_json::Map::new();
    let mut out = Vec::new();
    for f in list(&roots) {
        let mt: f64 = f.mtime.parse().unwrap_or(0.0);
        let c = &old[&f.path];
        let p = if c["size"] == f.size && c["mtime"] == f.mtime.as_str() {
            Parsed { cwd: c["cwd"].as_str().unwrap_or("").into(), session: c["session"].as_str().unwrap_or("").into(),
                     recs: c["recs"].as_array().into_iter().flatten().filter_map(Rec::from_json).collect() }
        } else if mt >= since as f64 {
            // shortcut: меняется — читаем весь файл заново (журналы только дописываются: можно читать хвост от
            // прошлого размера), если nest usage станет заметно медленным на больших разговорах
            let Ok(b) = crate::iso::read_untrusted(Path::new(&f.path), f.size + (1 << 20)) else { continue };
            let text = String::from_utf8_lossy(&b);
            if f.codex { parse_codex(&text) } else { parse_claude(&text, &session_of(&f.path)) }
        } else {
            continue;
        };
        cache.insert(f.path.clone(), json!({"size": f.size, "mtime": f.mtime, "cwd": p.cwd, "session": p.session,
                                             "recs": p.recs.iter().map(Rec::to_json).collect::<Vec<_>>()}));
        out.push((mt, p));
    }
    let _ = std::fs::create_dir_all(cp.parent().unwrap());
    let tmp = cp.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, Value::Object(cache).to_string()).is_ok() { let _ = std::fs::rename(&tmp, &cp); }
    out
}

/// id разговора Claude по пути: <id>.jsonl или <id>/subagents/agent-….jsonl (агенты разговора — его же).
fn session_of(path: &str) -> String {
    let p = Path::new(path);
    let name = |x: Option<&Path>| x.and_then(|x| x.file_name()).and_then(|x| x.to_str()).unwrap_or("").to_string();
    if name(p.parent()) == "subagents" { name(p.parent().and_then(Path::parent)) }
    else { p.file_stem().and_then(|x| x.to_str()).unwrap_or("").into() }
}

// ---------- отчёт ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By { Bot, Ws, Repo, Day, Model }

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Agg {
    pub n: u64,
    pub cr: u64,
    pub cw: u64,
    pub input: u64,
    pub out: u64,
    pub ctx_sum: u64,
    pub ctx_max: u64,
    pub start: u64,     // первый ответ
    pub cost: f64,      // по ценам API (только ответы с известной ценой)
    pub unknown: u64,   // ответов без цены
}

impl Agg {
    fn add(&mut self, r: &Rec) {
        self.n += 1;
        self.cr += r.cr;
        self.cw += r.cw5 + r.cw1;
        self.input += r.input;
        self.out += r.out;
        self.ctx_sum += r.ctx();
        self.ctx_max = self.ctx_max.max(r.ctx());
        if self.start == 0 || (r.ts > 0 && r.ts < self.start) { self.start = r.ts; }
        match r.cost() { Some(c) => self.cost += c, None => self.unknown += 1 }
    }
}

/// Пространство журнала: по id разговора, иначе самое глубокое пространство, в папке которого cwd
/// (несколько в одной папке — недавнее).
fn ws_of<'a>(p: &Parsed, list: &'a [Ws]) -> Option<&'a Ws> {
    if !p.session.is_empty() {
        if let Some(w) = list.iter().find(|w| w.session == p.session) { return Some(w); }
    }
    let cwd = Path::new(&p.cwd);
    list.iter().filter(|w| !w.dir.is_empty() && !p.cwd.is_empty() && cwd.starts_with(&w.dir))
        .max_by_key(|w| (w.dir.len(), w.touched))
}

/// Репозиторий по папке: «<repo>.wt/<имя>» → repo, иначе имя папки.
/// shortcut: только по написанию пути (в дом агента владелец не заходит) — подпапка репозитория даст своё имя.
fn repo_of(dir: &str) -> String {
    let comps: Vec<&str> = dir.split('/').filter(|c| !c.is_empty()).collect();
    match comps.iter().position(|c| c.ends_with(".wt")) {
        Some(i) => comps[i].trim_end_matches(".wt").to_string(),
        None => comps.last().copied().unwrap_or("?").to_string(),
    }
}

/// Сгруппировать: файлы — по возрастанию mtime (копия разговора новее исходного — сообщение остаётся за
/// исходным), id — один раз; только ответы не раньше since; фильтр — имя бота или пространства.
pub fn report(files: &mut [(f64, Parsed)], list: &[Ws], by: By, bot: Option<&str>, ws: Option<&str>, since: u64) -> Vec<(String, Agg)> {
    files.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen = HashSet::new();
    let mut groups: HashMap<String, Agg> = HashMap::new();
    for (_, p) in files.iter() {
        let w = ws_of(p, list);
        let bot_of = w.map(|w| if w.bot { w.name.clone() } else { w.parent.clone() }).unwrap_or_default();
        if bot.is_some_and(|b| b != bot_of) || ws.is_some_and(|n| Some(n) != w.map(|w| w.name.as_str())) { continue; }
        let place = w.map(|w| w.dir.as_str()).unwrap_or(&p.cwd);
        for r in &p.recs {
            if r.ts < since || !seen.insert(r.id.as_str()) { continue; }
            let key = match by {
                By::Ws => w.map(|w| w.name.clone()).unwrap_or_else(|| format!("({})", repo_of(&p.cwd))),
                By::Bot => if bot_of.is_empty() { "—".into() } else { bot_of.clone() },
                By::Repo => repo_of(place),
                By::Day => crate::util::day(r.ts),
                By::Model => if r.model.is_empty() { "?".into() } else { r.model.clone() },
            };
            groups.entry(key).or_default().add(r);
        }
    }
    let mut out: Vec<(String, Agg)> = groups.into_iter().collect();
    if by == By::Day { out.sort_by(|a, b| a.0.cmp(&b.0)); }
    else { out.sort_by(|a, b| b.1.cost.partial_cmp(&a.1.cost).unwrap_or(std::cmp::Ordering::Equal).then(b.1.n.cmp(&a.1.n))); }
    out
}

/// 1234 → «1.2K», 3 400 000 → «3.4M».
fn short(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}K", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.2}G", n as f64 / 1e9),
    }
}

fn money(a: &Agg) -> String {
    match (a.unknown, a.n) {
        (u, n) if u == n => "?".into(),
        (0, _) => format!("{:.2}", a.cost),
        _ => format!("{:.2}+?", a.cost),
    }
}

fn line(name: &str, a: &Agg) -> String {
    let avg = if a.n > 0 { a.ctx_sum / a.n } else { 0 };
    let start = if a.start > 0 { crate::util::stamp(a.start) } else { "?".into() };
    format!("{:<22} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>11} {:>9}", crate::util::clip(name, 22), a.n, short(a.cr),
            short(a.cw), short(a.input), short(a.out), short(avg), short(a.ctx_max), start, money(a))
}

pub fn cli(rest: &[&str]) -> i32 {
    let (mut profile, mut bot, mut ws, mut days, mut by) = (crate::profile::current(), None, None, 7u64, By::Ws);
    let mut it = rest.iter();
    while let Some(x) = it.next() {
        let v = it.next().copied();
        match (*x, v) {
            ("--profile", Some(p)) => profile = p.to_string(),
            ("--bot", Some(b)) => bot = Some(b.to_string()),
            ("--ws", Some(w)) => ws = Some(w.to_string()),
            ("--days", Some(d)) if d.parse::<u64>().is_ok() => days = d.parse().unwrap(),
            ("--by", Some(b)) => by = match b {
                "bot" => By::Bot, "ws" => By::Ws, "repo" => By::Repo, "day" => By::Day, "model" => By::Model,
                _ => return help(),
            },
            _ => return help(),
        }
    }
    // команда от службы (агент изолированного профиля) — только свой профиль, что бы ни пришло
    if let Some(f) = crate::iso::forced() { profile = f; }
    if !crate::profile::exists(&profile) { eprintln!("{NAME}: нет профиля «{profile}»"); return 1; }
    let since = if days == 0 { 0 } else { crate::util::now().saturating_sub(days * 86400) };
    let list: Vec<Ws> = crate::reg::all().into_iter().filter(|w| w.profile_name() == profile).collect();
    for n in bot.iter().chain(ws.iter()) {
        if !list.iter().any(|w| &w.name == n) { eprintln!("{NAME}: нет пространства «{n}» в профиле «{profile}»"); return 1; }
    }
    let mut files = load(&profile, since);
    let rows = report(&mut files, &list, by, bot.as_deref(), ws.as_deref(), since);
    let what = match by { By::Bot => "боту", By::Ws => "пространству", By::Repo => "репозиторию", By::Day => "дню", By::Model => "модели" };
    let period = if days == 0 { "всё время".into() } else { format!("{days} дн. (с {})", crate::util::day(since)) };
    let filter = bot.map(|b| format!(" · бот {b}")).or(ws.map(|w| format!(" · пространство {w}"))).unwrap_or_default();
    println!("расход профиля {profile}: {period} · по {what}{filter}\n");
    println!("{:<22} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>11} {:>9}", "", "ответов", "cache rd", "cache wr", "input",
             "output", "ср.ктх", "макс.ктх", "старт", "$ API");
    let mut total = Agg::default();
    for (k, a) in &rows {
        println!("{}", line(&crate::util::safe_text(k, false), a));
        total.n += a.n; total.cr += a.cr; total.cw += a.cw; total.input += a.input; total.out += a.out;
        total.ctx_sum += a.ctx_sum; total.ctx_max = total.ctx_max.max(a.ctx_max); total.cost += a.cost; total.unknown += a.unknown;
        if total.start == 0 || (a.start > 0 && a.start < total.start) { total.start = a.start; }
    }
    if rows.is_empty() { println!("(ответов нет)"); } else { println!("{}", line("всего", &total)); }
    // подписка (Max/Pro) платит не по токенам — стоимость только для сравнения
    let plan = crate::profile::accounts().iter().filter(|a| a.profile == profile && a.agent == "claude")
        .find_map(|a| crate::accinfo::get(a).plan);
    println!("\nктх — контекст ответа (input + cache); $ — оценка по ценам API Anthropic от 2026-12-09{}; «?» — цены модели нет (gpt-*, новая)",
             plan.map(|p| format!(" — у подписки ({}) это эквивалент API, не счёт", crate::util::safe_text(&p, false))).unwrap_or_default());
    0
}

fn help() -> i32 {
    eprintln!("{NAME} usage [--profile П] [--bot Б | --ws имя] [--days N (0 — всё)] [--by bot|ws|repo|day|model]");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE: &str = r#"{"type":"summary","summary":"x"}
{"type":"user","cwd":"/home/u/delyos.wt/usage","message":{"content":"привет"}}
{"type":"assistant","timestamp":"2026-12-09T10:00:00Z","message":{"id":"m1","model":"claude-opus-5-5","content":[{"type":"thinking"}],"usage":{"input_tokens":10,"cache_creation_input_tokens":1000,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":1000},"cache_read_input_tokens":100000,"output_tokens":50}}}
{"type":"assistant","timestamp":"2026-12-09T10:00:01Z","message":{"id":"m1","model":"claude-opus-5-5","content":[{"type":"tool_use"}],"usage":{"input_tokens":10,"cache_creation_input_tokens":1000,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":1000},"cache_read_input_tokens":100000,"output_tokens":500}}}
{"type":"assistant","timestamp":"2026-12-09T10:01:00Z","message":{"id":"m2","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0}}}
{"type":"assistant","timestamp":"2026-12-09T10:02:00Z","message":{"id":"m3","model":"claude-opus-5-5","usage":{"input_tokens":1000000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":1000000,"speed":"fast"}}}
не json
"#;

    #[test]
    fn claude_usage() {
        let p = parse_claude(CLAUDE, "s1");
        assert_eq!(p.cwd, "/home/u/delyos.wt/usage");
        assert_eq!(p.recs.len(), 2); // m1 один раз (последняя строка), <synthetic> — мимо
        let r = &p.recs[0];
        assert_eq!((r.id.as_str(), r.input, r.cw5, r.cw1, r.cr, r.out, r.ctx()), ("m1", 10, 0, 1000, 100000, 500, 101010));
        assert_eq!(r.ts, crate::accinfo::rfc3339("2026-12-09T10:00:01Z").unwrap());
        // Opus 5.5: 10×4 + 1000×8 + 100000×0.2 + 500×20 = 38 040 → $0.03804
        assert!((r.cost().unwrap() - 0.03804).abs() < 1e-9);
        // fast ×2: (1M×4 + 1M×20) × 2 = $48
        assert!((p.recs[1].cost().unwrap() - 48.0).abs() < 1e-9);
    }

    #[test]
    fn prices() {
        let r = |model: &str, input: u64, cr: u64| Rec { id: "x".into(), ts: 0, model: model.into(), input, cw5: 0, cw1: 0, cr, out: 0, k: 1.0 };
        assert_eq!(r("claude-opus-4-5-20251101", 1_000_000, 0).cost(), Some(5.0)); // дата в id
        assert_eq!(r("claude-opus-5-5[1m]", 1_000_000, 0).cost(), Some(4.0));
        assert_eq!(r("claude-opus-5", 0, 1_000_000).cost(), Some(0.5)); // не путать с opus-5-5
        assert_eq!(r("claude-haiku-5-5", 100_000, 0).cost(), Some(0.01)); // ≤ 100K
        assert_eq!(r("claude-haiku-5-5", 50_000, 60_000).cost(), Some(0.025 + 0.003)); // > 100K вместе с кэшем
        assert_eq!(r("gpt-6.2-sol", 1, 0).cost(), None);
        assert_eq!(r("claude-opus-9", 1, 0).cost(), None);
    }

    #[test]
    fn codex_usage() {
        let t = r#"{"timestamp":"2026-12-05T19:51:00Z","type":"session_meta","payload":{"id":"c1","cwd":"/p/x"}}
{"timestamp":"2026-12-05T19:51:01Z","type":"turn_context","payload":{"model":"gpt-6.2-sol"}}
{"timestamp":"2026-12-05T19:51:07Z","type":"event_msg","payload":{"type":"token_count","info":null}}
{"timestamp":"2026-12-05T19:51:08Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":19108},"last_token_usage":{"input_tokens":18950,"cached_input_tokens":13440,"cache_write_input_tokens":0,"output_tokens":158}}}}
{"timestamp":"2026-12-05T19:51:09Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":19108},"last_token_usage":{"input_tokens":18950,"cached_input_tokens":13440,"output_tokens":158}}}}
{"timestamp":"2026-12-05T19:51:12Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":47282},"last_token_usage":{"input_tokens":27994,"cached_input_tokens":19072,"cache_write_input_tokens":100,"output_tokens":180}}}}
"#;
        let p = parse_codex(t);
        assert_eq!((p.cwd.as_str(), p.session.as_str(), p.recs.len()), ("/p/x", "c1", 2));
        let r = &p.recs[1];
        assert_eq!((r.model.as_str(), r.input, r.cr, r.cw5, r.out, r.ctx()), ("gpt-6.2-sol", 8822, 19072, 100, 180, 27994));
        assert_eq!(r.cost(), None);
    }

    fn ws(name: &str, dir: &str, session: &str, bot: bool, parent: &str) -> Ws {
        Ws { name: name.into(), dir: dir.into(), created: 0, agent: "claude".into(), session: session.into(), task: String::new(),
             touched: 0, title: String::new(), bot, profile: String::new(), account: String::new(), parent: parent.into(),
             asked: 0, side_off: false }
    }

    #[test]
    fn grouping() {
        let rec = |id: &str, ts: u64, out: u64| Rec { id: id.into(), ts, model: "claude-sonnet-5-5".into(), input: 0, cw5: 0, cw1: 0, cr: 1000, out, k: 1.0 };
        let list = [ws("DelyOS", "/h/bots/DelyOS", "b1", true, ""), ws("w1", "/h/delyos.wt/w1", "", false, "DelyOS"),
                    ws("usage", "/h/delyos.wt/usage", "", false, "")];
        let p = |cwd: &str, session: &str, recs: Vec<Rec>| Parsed { cwd: cwd.into(), session: session.into(), recs };
        let mut files = vec![
            // копия разговора бота (fork) — новее, повторяет m1: считаем один раз, за исходным
            (30.0, p("/h/bots/DelyOS", "b2", vec![rec("m1", 100, 10), rec("m4", 300, 40)])),
            (10.0, p("/somewhere", "b1", vec![rec("m1", 100, 10), rec("old", 1, 99)])),
            (20.0, p("/h/delyos.wt/w1/sub", "x", vec![rec("m2", 200, 20)])),
            (25.0, p("/h/delyos.wt/usage", "y", vec![rec("m3", 250, 30)])),
            (26.0, p("/h/other", "z", vec![rec("m5", 260, 5)])),
        ];
        let get = |rows: &[(String, Agg)], k: &str| rows.iter().find(|r| r.0 == k).map(|r| (r.1.n, r.1.out)).unwrap_or((0, 0));
        let rows = report(&mut files, &list, By::Ws, None, None, 50);
        assert_eq!(get(&rows, "DelyOS"), (2, 50)); // m1 + m4; «old» — раньше since
        assert_eq!(get(&rows, "w1"), (1, 20)); // подпапка пространства
        assert_eq!(get(&rows, "(other)"), (1, 5)); // вне пространств — по папке
        let rows = report(&mut files, &list, By::Bot, None, None, 0);
        assert_eq!(get(&rows, "DelyOS"), (4, 169)); // бот + его воркер
        assert_eq!(get(&rows, "—"), (2, 35));
        let rows = report(&mut files, &list, By::Repo, None, None, 0);
        assert_eq!(get(&rows, "delyos"), (2, 50)); // worktree — имя репозитория
        let rows = report(&mut files, &list, By::Ws, Some("DelyOS"), None, 0);
        assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<HashSet<_>>(), HashSet::from(["DelyOS", "w1"]));
        let rows = report(&mut files, &list, By::Model, None, Some("usage"), 0);
        assert_eq!(rows.len(), 1);
        let a = &rows[0].1;
        assert_eq!((a.n, a.ctx_max, a.start), (1, 1000, 250));
        assert!((a.cost - (1000.0 * 0.10 + 30.0 * 10.0) / 1e6).abs() < 1e-12);
        assert_eq!(session_of("/a/projects/k/s1/subagents/agent-x.jsonl"), "s1");
        assert_eq!(session_of("/a/projects/k/s2.jsonl"), "s2");
    }

    #[test]
    fn money_and_short() {
        let mut a = Agg { n: 2, cost: 1.5, ..Default::default() };
        assert_eq!(money(&a), "1.50");
        a.unknown = 1;
        assert_eq!(money(&a), "1.50+?");
        a.unknown = 2;
        assert_eq!(money(&a), "?");
        assert_eq!((short(999), short(1234), short(3_400_000)), ("999".into(), "1.2K".into(), "3.4M".into()));
    }
}
