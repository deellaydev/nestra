// Агенты на других машинах (Tailscale). Каждый агент живёт там, где запущен; отсюда — видеть и управлять.
//   МАШИНЫ: ~/.config/nest/hosts.json {"pc": "desktop-o2t1sk4"} — имя → адрес в tailnet (имя MagicDNS или 100.x);
//     его переносит nest sync. Пользователь на той машине — тот же, что здесь. Сама эта машина (имя или
//     первая часть адреса = hostname) пропускается: hosts.json общий у всех машин.
//   ТРАНСПОРТ: ssh (на той стороне его принимает tailscaled — Tailscale SSH; openssh-server не нужен, портов
//     не открываем). Только к машинам из hosts.json и только `nest <подкоманда>` с аргументами в кавычках —
//     произвольный shell отсюда не уходит. NEST_SSH=<программа> — подмена ssh для проверок (tests/remote.sh).
//   СПИСОК: `nest ls --json` там → кэш $XDG_RUNTIME_DIR/nest-remote/<машина>.json; опрос — фоном, не чаще
//     раза в 5 с и только пока открыт экран nest или панель бота (они зовут poll), таймаут 3 с.
use crate::agents::sh_quote;
use crate::style::{self, Mark};
use crate::util::now;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn file() -> PathBuf {
    crate::rules::conf_dir().join("hosts.json")
}

fn load() -> Map<String, Value> {
    std::fs::read_to_string(file()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

pub fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Адрес уходит в argv ssh: только имя/IP, без пробелов, «@» и ведущего «-» (иначе это был бы ключ ssh).
fn valid_addr(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
}

/// Имя этой машины (hostname). NEST_HOSTNAME — подмена для проверок.
pub fn hostname() -> String {
    std::env::var("NEST_HOSTNAME").unwrap_or_else(|_| std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default())
        .trim().to_lowercase()
}

/// Имена этой машины: hostname и (один раз за процесс) имя и адреса в tailnet.
fn me() -> &'static [String] {
    static ME: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    ME.get_or_init(|| {
        if std::env::var_os("NEST_HOSTNAME").is_some() { return vec![hostname()]; }
        let mut v = vec![hostname()];
        let ts = Command::new("timeout").args(["2", "tailscale", "status", "--self", "--peers=false", "--json"])
            .stdin(Stdio::null()).stderr(Stdio::null()).output().ok()
            .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok());
        if let Some(s) = ts.as_ref().map(|t| &t["Self"]) {
            v.push(s["DNSName"].as_str().unwrap_or("").split('.').next().unwrap_or("").to_lowercase());
            v.extend(s["TailscaleIPs"].as_array().into_iter().flatten().filter_map(|i| i.as_str()).map(String::from));
        }
        v.retain(|x| !x.is_empty());
        v
    })
}

fn is_me(name: &str, addr: &str) -> bool {
    let first = addr.split('.').next().unwrap_or("").to_lowercase();
    me().iter().any(|m| m == name || m == &first || m == addr)
}

/// Другие машины: (имя, адрес) по имени.
pub fn hosts() -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = load().into_iter()
        .filter_map(|(k, a)| a.as_str().map(|a| (k, a.to_string())))
        .filter(|(k, a)| valid_name(k) && valid_addr(a))
        .filter(|(k, a)| !is_me(k, a))
        .collect();
    v.sort();
    v
}

fn addr(host: &str) -> Result<String, String> {
    hosts().into_iter().find(|(k, _)| k == host).map(|(_, a)| a)
        .ok_or_else(|| format!("нет машины «{host}» (nest host list; добавить — nest host add {host} <адрес>)"))
}

/// «имя@машина» → (имя, машина), если машина есть в hosts.json.
pub fn split(s: &str) -> Option<(&str, &str)> {
    let (n, h) = s.rsplit_once('@')?;
    hosts().iter().any(|(k, _)| k == h).then_some((n, h))
}

fn user() -> String {
    let u = std::env::var("USER").unwrap_or_default();
    let ok = !u.is_empty() && !u.starts_with('-') && u.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if ok { u } else { crate::util::home().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }
}

/// Команда для той стороны: только nest и аргументы в одинарных кавычках (ssh отдаёт строку shell'у там).
pub fn nest_cmd(args: &[&str]) -> String {
    let mut s = String::from("nest");
    for a in args { s.push(' '); s.push_str(&sh_quote(a)); }
    s
}

/// argv ssh к машине. tty — для окна (attach): без BatchMode, чтобы Tailscale SSH мог показать ссылку проверки.
fn ssh_argv(addr: &str, tty: bool, args: &[&str]) -> Vec<String> {
    let prog = std::env::var("NEST_SSH").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ssh".into());
    let mut v = vec![prog, "-o".into(), "ConnectTimeout=5".into()];
    if tty { v.push("-t".into()); } else { v.extend(["-n".into(), "-o".into(), "BatchMode=yes".into()]); }
    v.push(format!("{}@{addr}", user()));
    v.push(nest_cmd(&marked(crate::iso::forced().as_deref(), args)));
    v
}

/// Команда от агента изолированного профиля (служба nest → этот nest с NEST_FORCE_PROFILE): пометка в начало —
/// там её проверят как его (iso::from_remote). Ставит её только этот nest, агенту ssh недоступен.
fn marked<'a>(forced: Option<&'a str>, args: &[&'a str]) -> Vec<&'a str> {
    let mut a: Vec<&str> = forced.map(|p| vec!["--as-agent", p]).unwrap_or_default();
    a.extend_from_slice(args);
    a
}

pub struct Out { pub code: i32, pub out: String, pub err: String }

/// `nest <args>` на машине, не дольше secs. Ошибки связи — понятным текстом в err.
pub fn run(host: &str, args: &[&str], secs: u64) -> Out {
    let a = match addr(host) { Ok(a) => a, Err(e) => return Out { code: 2, out: String::new(), err: e } };
    let argv = ssh_argv(&a, false, args);
    let r = Command::new("timeout").arg(secs.to_string()).args(&argv)
        .stdin(Stdio::null()).output();
    let Ok(o) = r else { return Out { code: 1, out: String::new(), err: "нет программы timeout/ssh".into() } };
    let code = o.status.code().unwrap_or(1);
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
    let err = match code {
        124 => format!("«{host}» не ответила за {secs} с"),
        255 => format!("нет связи с «{host}» ({a}): {last} — Tailscale включён там и `tailscale up --ssh`?"),
        127 => format!("на «{host}» нет nest — DelyOS там не установлена (или nest не в PATH)"),
        _ => err.lines().map(|l| format!("@{host}: {l}")).collect::<Vec<_>>().join("\n"),
    };
    Out { code, out: String::from_utf8_lossy(&o.stdout).into_owned(), err }
}

/// CLI: выполнить там, вывод — сюда, код возврата — тот же.
pub fn cli(host: &str, args: &[&str], secs: u64) -> i32 {
    let o = run(host, args, secs);
    // вывод той машины мог собрать текст агента — в терминал только очищенным (аудит 2, С3)
    print!("{}", crate::util::safe_text(&o.out, true));
    if !o.err.is_empty() {
        eprintln!("{}", crate::util::safe_text(&o.err, true));
        if o.err.contains("нет профиля") {
            eprintln!("  профиль там — nest sync clone <адрес репозитория> (или nest profile new) на «{host}»");
        }
    }
    o.code
}

/// Окно агента на той машине: alacritty → ssh -t → `nest attach` (спящее поднимет там). Ресурсы — там.
pub fn open(host: &str, name: &str) -> Result<(), String> {
    if !crate::ws::valid_name(name) {
        return Err(format!("плохое имя «{name}»"));
    }
    let a = addr(host)?;
    let mut argv: Vec<String> = ["sh", "-c", "\"$@\" || { echo; printf '  Enter — закрыть окно '; read _; }", "sh"]
        .map(String::from).to_vec();
    argv.extend(ssh_argv(&a, true, &["attach", name]));
    crate::ws::window(&format!("nest: {name}@{host}"), argv);
    Ok(())
}

// ---------- удалённый список ----------

pub fn cache_dir() -> PathBuf {
    crate::docker::runtime().join("nest-remote")
}

/// Опросить машины фоном, если кэш старше 5 с (и опрос ещё не идёт). Зовут экран nest и панели бота.
pub fn poll() {
    let dir = cache_dir();
    let age = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok()
        .and_then(|t| t.elapsed().ok()).map(|d| d.as_secs()).unwrap_or(u64::MAX);
    for (h, _) in hosts() {
        let (cache, busy) = (dir.join(format!("{h}.json")), dir.join(format!("{h}.busy")));
        if age(&cache) < 5 || age(&busy) < 10 {
            continue;
        }
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&busy, "");
        std::thread::spawn(move || {
            let o = run(&h, &["ls", "--json"], 3);
            let items = serde_json::from_str::<Value>(&o.out).ok().filter(|v| v.is_array());
            let v = match (o.code, items) {
                (0, Some(items)) => json!({"ok": true, "ts": now(), "items": items}),
                (0, None) => json!({"ok": false, "ts": now(), "err": format!("«{h}»: старый nest (нет ls --json) — обнови DelyOS там")}),
                _ => json!({"ok": false, "ts": now(), "err": o.err}),
            };
            let tmp = cache.with_extension("tmp");
            if std::fs::write(&tmp, v.to_string()).is_ok() { let _ = std::fs::rename(&tmp, &cache); }
            let _ = std::fs::remove_file(&busy);
        });
    }
}

/// Пространство на другой машине (из её `nest ls --json`).
#[derive(Clone, Debug, Default)]
pub struct Item {
    pub host: String,
    pub name: String,
    pub title: String,
    pub profile: String,
    pub account: String,
    pub agent: String,
    pub bot: bool,
    pub parent: String,
    pub dir: String,
    pub st: String, // ключ статуса — MARKS
    pub since: u64,
    pub task: String,
    pub msg: String,
}

/// Статусы `ls --json`: ключ ↔ значок nest. Ранг — как в панелях (side::status): срочное — меньше.
pub const MARKS: [(&str, Mark, u8); 8] = [
    ("waiting", style::WAITING, 0), ("crashed", style::CRASHED, 0), ("working", style::WORKING, 1),
    ("done", style::DONE, 2), ("idle", style::IDLE, 3), ("closed", style::CLOSED, 4), ("start", style::START, 4),
    ("sleep", style::SLEEP, 5),
];

pub fn key_of(m: &Mark) -> &'static str {
    MARKS.iter().find(|(_, x, _)| x.label == m.label).map(|(k, _, _)| *k).unwrap_or("idle")
}

impl Item {
    pub fn mark(&self) -> Mark {
        MARKS.iter().find(|(k, _, _)| *k == self.st).map(|(_, m, _)| *m).unwrap_or(style::IDLE)
    }
    pub fn rank(&self) -> u8 {
        MARKS.iter().find(|(k, _, _)| *k == self.st).map(|(_, _, r)| *r).unwrap_or(3)
    }
    fn from(host: &str, v: &Value) -> Option<Item> {
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let name = s("name");
        crate::ws::valid_name(&name).then(|| Item {
            host: host.into(), name, title: s("title"), profile: s("profile"), account: s("account"), agent: s("agent"),
            bot: v["bot"].as_bool().unwrap_or(false), parent: s("parent"), dir: s("dir"), st: s("st"),
            since: v["since"].as_u64().unwrap_or(0), task: s("task"), msg: s("msg"),
        })
    }
}

/// По машинам: Ok(пространства) или Err(почему недоступна). Нет кэша — «опрашиваю…».
pub fn all() -> Vec<(String, Result<Vec<Item>, String>)> {
    hosts().into_iter().map(|(h, _)| {
        let v = std::fs::read_to_string(cache_dir().join(format!("{h}.json"))).ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let r = match v {
            None => Err("опрашиваю…".to_string()),
            Some(v) if v["ok"].as_bool() == Some(true) => Ok(v["items"].as_array().into_iter().flatten()
                .filter_map(|x| Item::from(&h, x)).collect()),
            Some(v) => Err(v["err"].as_str().unwrap_or("недоступна").to_string()),
        };
        (h, r)
    }).collect()
}

/// Только доступные пространства всех машин.
pub fn items() -> Vec<Item> {
    all().into_iter().filter_map(|(_, r)| r.ok()).flatten().collect()
}

// ---------- nest host ----------

pub fn host_cli(rest: &[&str]) -> i32 {
    let save = |m: &Map<String, Value>| -> Result<(), String> {
        let p = file();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        std::fs::write(&p, serde_json::to_string_pretty(&Value::Object(m.clone())).unwrap() + "\n").map_err(|e| e.to_string())
    };
    match rest {
        ["add", name] | ["add", name, _] => {
            let a = rest.get(2).unwrap_or(name);
            if !valid_name(name) { eprintln!("nest: имя машины — a-z, 0-9, «-»"); return 2; }
            if !valid_addr(a) { eprintln!("nest: адрес — имя в tailnet (MagicDNS) или 100.x"); return 2; }
            let mut m = load();
            m.insert(name.to_string(), json!(a));
            if let Err(e) = save(&m) { eprintln!("nest: {e}"); return 1; }
            println!("машина «{name}» → {}@{a}\nпроверить: nest host check {name}", user());
            if is_me(name, a) {
                println!("это эта же машина — здесь её не опрашиваем (запись нужна другим машинам через nest sync)");
            }
            0
        }
        ["rm", name] => {
            let mut m = load();
            if m.remove(*name).is_none() { eprintln!("nest: нет машины «{name}»"); return 1; }
            if let Err(e) = save(&m) { eprintln!("nest: {e}"); return 1; }
            let _ = std::fs::remove_file(cache_dir().join(format!("{name}.json")));
            println!("машина «{name}» убрана");
            0
        }
        ["check", name] => {
            let o = run(name, &["ls", "--json"], 10);
            match serde_json::from_str::<Value>(&o.out).ok().and_then(|v| v.as_array().map(|a| a.len())) {
                Some(n) if o.code == 0 => { println!("«{name}»: связь есть, пространств nest: {n}"); 0 }
                _ => { eprintln!("{}", if o.err.is_empty() { format!("«{name}»: ответ не разобран (старый nest?)") } else { o.err }); 1 }
            }
        }
        [] | ["list"] | ["ls"] => {
            let m = load();
            if m.is_empty() { println!("машин нет — nest host add <имя> [<имя в tailnet или 100.x>]"); }
            let live: Vec<String> = hosts().into_iter().map(|(h, _)| h).collect();
            let st = all();
            for (k, a) in m {
                let note = if !live.contains(&k) { "эта машина".to_string() } else {
                    match st.iter().find(|(h, _)| h == &k).map(|(_, r)| r) {
                        Some(Ok(v)) => format!("пространств: {}", v.len()),
                        Some(Err(e)) => e.clone(),
                        None => String::new(),
                    }
                };
                println!("{k:<12} {:<28} {note}", a.as_str().unwrap_or(""));
            }
            0
        }
        _ => { eprintln!("nest host add <имя> [<адрес>] | rm <имя> | list | check <имя>"); 2 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(nest_cmd(&["send", "w", "it's $(rm -rf ~); `x`"]), r#"nest 'send' 'w' 'it'\''s $(rm -rf ~); `x`'"#);
        // кавычки переживают sh: аргументы приходят теми же
        let out = Command::new("sh").arg("-c").arg(nest_cmd(&["a b", "it's", "$HOME;`id`"]).replacen("nest", "printf '%s|'", 1))
            .output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "a b|it's|$HOME;`id`|");
    }

    #[test]
    fn addrs() {
        assert!(valid_addr("desktop-o2t1sk4") && valid_addr("pc.tail1234.ts.net") && valid_addr("100.89.53.60"));
        assert!(!valid_addr("-oProxyCommand=x") && !valid_addr("a b") && !valid_addr("u@h") && !valid_addr(""));
        assert!(valid_name("pc") && !valid_name("PC") && !valid_name("a@b"));
    }

    #[test]
    fn agent_mark() {
        // команда от службы (агент профиля) — с пометкой, которую ставит этот nest; без службы — как была
        assert_eq!(nest_cmd(&marked(None, &["ls"])), "nest 'ls'");
        assert_eq!(nest_cmd(&marked(Some("neorbia"), &["send", "w", "x"])), "nest '--as-agent' 'neorbia' 'send' 'w' 'x'");
    }

    #[test]
    fn marks() {
        for (k, m, _) in MARKS { assert_eq!(key_of(&m), k); }
    }
}
