// Общие скиллы и плагины Claude — как правила (rules.rs): одно место хранения, nest разносит по аккаунтам.
//   СИСТЕМНЫЕ скиллы — из репозитория delyos (files/nest/skills → install.sh → /usr/share/delyos/nest/skills):
//   во все аккаунты, ссылкой туда же; одноимённый скилл владельца (общий или профиля) побеждает.
//   СКИЛЛЫ: ~/.config/nest/skills/<имя>/ (все профили) и ~/.config/nest/skills-<профиль>/<имя>/ (профиль;
//   при одинаковом имени побеждает профиль). Рядом с папкой — <имя>.source: откуда взят (url, путь в репо,
//   коммит, когда). В каждом Claude-аккаунте — ссылка <CLAUDE_CONFIG_DIR>/skills/<имя> → папка хранения
//   (так же делает и `npx skills`). Свои скиллы аккаунта (не ссылка к нам) не трогаем: при совпадении
//   имени побеждает свой, nest предупреждает. Ссылки ставятся при `nest setup`, `nest account add`,
//   `nest skills …` и перед каждым запуском агента через nest (дёшево — только readlink).
//   ПЛАГИНЫ: строки «плагин@маркетплейс [источник маркетплейса]» в ~/.config/nest/plugins (все) и
//   ~/.config/nest/plugins-<профиль>. Ставит сам Claude Code (`claude plugin install --scope user` с
//   CLAUDE_CONFIG_DIR аккаунта; входа не нужно): он и клонирует, и пишет enabledPlugins/extraKnownMarketplaces
//   в settings.json аккаунта. Что поставил nest — ~/.local/state/nest/plugins/<аккаунт>; убирает только это.
//   Выключенный владельцем в аккаунте плагин (enabledPlugins = false) остаётся выключенным.
//   Плагины — при `nest setup`, `nest account add`, `nest plugins add|rm|sync` (не перед каждым запуском:
//   установка ходит в сеть).
// Перед установкой скилла nest печатает отчёт проверки (скрипты, сеть, установка пакетов, хуки,
// allowed-tools, `!`-команды, ссылки) и спрашивает. Сами файлы скилла — данные: nest их не исполняет.
use crate::util::NAME;
use crate::profile::{self, Account};
use crate::rules::conf_dir;
use crate::util::{now, stamp, state_dir, tilde};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// ───────────────────────── пути ─────────────────────────

/// Папка хранения скиллов: общих (None) или профиля.
pub fn store(profile: Option<&str>) -> PathBuf {
    match profile {
        None => conf_dir().join("skills"),
        Some(p) => conf_dir().join(format!("skills-{p}")),
    }
}

fn plugins_file(profile: Option<&str>) -> PathBuf {
    match profile {
        None => conf_dir().join("plugins"),
        Some(p) => conf_dir().join(format!("plugins-{p}")),
    }
}

/// Системные скиллы из delyos (root 644). NEST_SKILLS_SYSTEM — подмена для проверок.
pub fn system_store() -> PathBuf {
    // у сборки для людей системных скиллов нет (на DelyOS они — для nest)
    let sys = if cfg!(feature = "delyos") { "/usr/share/delyos/nest/skills" } else { "" };
    std::env::var_os("NEST_SKILLS_SYSTEM").map(PathBuf::from).unwrap_or_else(|| sys.into())
}

/// Клоны репозиториев скиллов (только читаем оттуда; можно удалить — склонируется заново).
fn cache_dir() -> PathBuf {
    crate::util::cache_dir().join("skills-src")
}

fn level(profile: Option<&str>) -> String {
    match profile { None => "общий (все профили)".into(), Some(p) => format!("профиля «{p}»") }
}

fn valid(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
}

// ───────────────────────── скиллы в хранилище ─────────────────────────

/// Скиллы уровня: имя → папка (только папки с SKILL.md).
pub fn list(profile: Option<&str>) -> BTreeMap<String, PathBuf> {
    scan(&store(profile))
}

fn scan(dir: &Path) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    let Ok(rd) = fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() && p.join("SKILL.md").is_file() && valid(&name) {
            out.insert(name, p);
        }
    }
    out
}

/// Что получают аккаунты профиля: системные, поверх — общие владельца, поверх — профиля.
pub fn wanted(profile: &str) -> BTreeMap<String, PathBuf> {
    let mut m = scan(&system_store());
    m.extend(list(None));
    m.extend(list(Some(profile)));
    m
}

/// Ссылка ведёт в наше хранилище (~/.config/nest/skills*/… или системные)?
fn ours(link: &Path) -> Option<PathBuf> {
    let t = fs::read_link(link).ok()?;
    let parent = t.parent()?;
    if parent == system_store() { return Some(t); }
    let base = parent.file_name()?.to_string_lossy().into_owned();
    (parent.parent()? == conf_dir() && (base == "skills" || base.starts_with("skills-"))).then_some(t)
}

#[derive(Default)]
pub struct Linked {
    pub changed: Vec<String>,  // что поменяли (для печати)
    pub conflicts: Vec<String>, // имя занято своим скиллом аккаунта — свой побеждает
    pub linked: usize,
    pub own: Vec<String>,      // свои скиллы аккаунта (не наши ссылки)
}

/// Разложить ссылки в папке skills Claude-аккаунта (remove — только убрать наши).
/// Папки аккаунта нет — ничего не создаём. У Codex — ничего (только Claude).
pub fn sync(acc: &Account, remove: bool) -> Linked {
    link(acc, remove, false)
}

/// dry — только посчитать (для `nest skills`), ничего не меняя.
fn link(acc: &Account, remove: bool, dry: bool) -> Linked {
    let mut r = Linked::default();
    let dir = acc.config_dir();
    if acc.agent != "claude" || !dir.is_dir() {
        return r;
    }
    let sk = dir.join("skills");
    let want = if remove { BTreeMap::new() } else { wanted(&acc.profile) };
    if crate::iso::owner_of(&sk).is_some() { return copy(&sk, &want, dry); }
    // наши ссылки, которых больше не должно быть (или ведут не туда)
    if let Ok(rd) = fs::read_dir(&sk) {
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            match ours(&p) {
                Some(t) if want.get(&name) == Some(&t) => {}
                Some(_) => {
                    if dry || fs::remove_file(&p).is_ok() { r.changed.push(format!("−{name}")); }
                }
                None => r.own.push(name),
            }
        }
    }
    for (name, target) in &want {
        let link = sk.join(name);
        match fs::symlink_metadata(&link) {
            Ok(_) if ours(&link).as_ref() == Some(target) => r.linked += 1,
            Ok(_) => r.conflicts.push(name.clone()),
            Err(_) if dry => r.changed.push(format!("+{name}")),
            Err(_) => {
                let _ = fs::create_dir_all(&sk);
                if std::os::unix::fs::symlink(target, &link).is_ok() {
                    r.linked += 1;
                    r.changed.push(format!("+{name}"));
                }
            }
        }
    }
    r.own.retain(|n| !n.starts_with('.'));
    r
}

/// Аккаунт в доме изолированного агента: ссылкой в ~/.config/nest он не пройдёт (дом владельца закрыт) —
/// там копии, от имени агента. Наша копия — папка с меткой `.nest-skill`: «источник\nсвежесть»; источник
/// поменялся (новее метки) — копия заново.
fn copy(sk: &Path, want: &BTreeMap<String, PathBuf>, dry: bool) -> Linked {
    let mut r = Linked::default();
    let mark = |p: &Path| fs::read_to_string(p.join(".nest-skill")).ok()
        .and_then(|t| t.split_once('\n').map(|(a, b)| (PathBuf::from(a), b.trim().to_string())));
    let fresh = |t: &Path| newest(t).to_string();
    let rm = |p: &Path| crate::iso::sh(p, "exec rm -rf -- \"$1\"", &[p], None).is_ok();
    if let Ok(rd) = fs::read_dir(sk) {
        for e in rd.flatten() {
            let (p, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            match mark(&p) {
                Some((t, f)) if want.get(&name) == Some(&t) && f == fresh(&t) => {}
                Some(_) => { if dry || rm(&p) { r.changed.push(format!("−{name}")); } }
                None => r.own.push(name),
            }
        }
    }
    for (name, target) in want {
        let dst = sk.join(name);
        match mark(&dst) {
            Some(_) if dry => r.linked += 1,
            Some(_) if dst.is_dir() => r.linked += 1, // свежая (несвежую убрали выше)
            None if fs::symlink_metadata(&dst).is_ok() => r.conflicts.push(name.clone()),
            _ if dry => r.changed.push(format!("+{name}")),
            _ => {
                let tar = Command::new("tar").args(["-C"]).arg(target).args(["-cf", "-", "--exclude=.git", "."]).output();
                let Ok(tar) = tar.map_err(|e| e.to_string()).and_then(|o| if o.status.success() { Ok(o.stdout) } else { Err(String::new()) }) else { continue };
                let stamp = format!("{}\n{}\n", target.display(), fresh(target));
                let script = "mkdir -p -- \"$1\" && tar -C \"$1\" --no-same-owner -xf - && printf '%s' \"$2\" > \"$1/.nest-skill\"";
                let st = PathBuf::from(&stamp);
                if crate::iso::sh(&dst, script, &[&dst, &st], Some(&tar)).is_ok() {
                    r.linked += 1;
                    r.changed.push(format!("+{name}"));
                }
            }
        }
    }
    r.own.retain(|n| !n.starts_with('.'));
    r
}

/// Самое новое время изменения в папке скилла (секунды) — по нему копия у агента понимает, что устарела.
fn newest(d: &Path) -> u64 {
    let mut m = 0;
    for e in fs::read_dir(d).into_iter().flatten().flatten() {
        let Ok(md) = e.metadata() else { continue };
        let t = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_secs());
        m = m.max(if md.is_dir() && e.file_name() != ".git" { t.max(newest(&e.path())) } else { t });
    }
    m
}

/// Что сейчас у аккаунта, ничего не меняя (для `nest skills` и nest atlas).
pub fn status(acc: &Account) -> Linked {
    link(acc, false, true)
}

/// Печать итогов sync для CLI (setup, account add, skills …).
pub fn sync_print(acc: &Account, remove: bool) {
    let r = sync(acc, remove);
    if !r.changed.is_empty() {
        println!("скиллы: {} ({}): {}", tilde(&acc.config_dir().join("skills")), acc.name, r.changed.join(" "));
    }
    for c in &r.conflicts {
        eprintln!("внимание: у аккаунта {} свой скилл «{c}» — он и остаётся (общий/профиля не подключён)", acc.name);
    }
}

// ───────────────────────── .source ─────────────────────────

#[derive(Default, Clone)]
struct Source { url: String, path: String, git_ref: String, commit: String, added: u64 }

fn source_file(profile: Option<&str>, name: &str) -> PathBuf {
    store(profile).join(format!("{name}.source"))
}

/// Откуда скилл одной строкой: «github.com/o/r path @abc1234 (дата)» или «положен руками»; и файл .source.
pub fn origin(profile: Option<&str>, name: &str) -> (String, PathBuf) {
    let s = read_source(profile, name).map(|s| format!("{} {} @{} ({})",
        s.url.trim_start_matches("https://").trim_end_matches(".git"), s.path, &s.commit[..s.commit.len().min(7)], stamp(s.added)))
        .unwrap_or_else(|| "положен руками".into());
    (s, source_file(profile, name))
}

fn read_source(profile: Option<&str>, name: &str) -> Option<Source> {
    let text = fs::read_to_string(source_file(profile, name)).ok()?;
    let mut s = Source::default();
    for l in text.lines() {
        let Some((k, v)) = l.split_once('=') else { continue };
        match k.trim() {
            "url" => s.url = v.trim().into(),
            "path" => s.path = v.trim().into(),
            "ref" => s.git_ref = v.trim().into(),
            "commit" => s.commit = v.trim().into(),
            "added" => s.added = v.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    Some(s)
}

fn write_source(profile: Option<&str>, name: &str, s: &Source) -> Result<(), String> {
    let text = format!("# откуда скилл ({NAME} skills update берёт отсюда)\nurl={}\npath={}\nref={}\ncommit={}\nadded={}\n",
        s.url, s.path, s.git_ref, s.commit, s.added);
    let f = source_file(profile, name);
    fs::write(&f, text).map_err(|e| format!("{}: {e}", f.display()))
}

// ───────────────────────── git ─────────────────────────

/// owner/repo → https://github.com/owner/repo.git; остальное — как есть (https:// или git@…).
fn normalize_url(u: &str) -> Result<String, String> {
    let u = u.trim().trim_end_matches('/');
    let short = u.split('/').count() == 2 && !u.contains(':')
        && u.chars().all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c));
    if short {
        return Ok(format!("https://github.com/{u}.git"));
    }
    if u.starts_with("https://") || (u.starts_with("git@") && u.contains(':')) || u.starts_with("ssh://") {
        return Ok(u.to_string());
    }
    Err(format!("«{u}»: нужен https://…, git@хост:путь или owner/repo (GitHub)"))
}

fn git(dir: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let mut c = Command::new("git");
    if let Some(d) = dir { c.arg("-C").arg(d); }
    // хуки и подмодули чужого репозитория не запускаем; спрашивать пароль некому
    c.args(["-c", "core.hooksPath=/dev/null", "-c", "protocol.file.allow=never", "-c", "submodule.recurse=false",
            "-c", "advice.detachedHead=false"])
        .args(args).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    let o = c.output().map_err(|e| format!("git: {e}"))?;
    if !o.status.success() {
        return Err(format!("git {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Свежая копия репозитория в кэше (только последний коммит). Возвращает папку и коммит.
fn fetch(url: &str, git_ref: &str) -> Result<(PathBuf, String), String> {
    let key: String = url.trim_end_matches(".git").chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect();
    let dir = cache_dir().join(key);
    let r = if git_ref.is_empty() { "HEAD" } else { git_ref };
    if dir.join(".git").is_dir() {
        git(Some(&dir), &["fetch", "-q", "--depth", "1", "origin", r])?;
        git(Some(&dir), &["checkout", "-q", "--force", "FETCH_HEAD"])?;
    } else {
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(cache_dir()).map_err(|e| e.to_string())?;
        let d = dir.to_string_lossy().into_owned();
        let mut a = vec!["clone", "-q", "--depth", "1", "--no-recurse-submodules"];
        if !git_ref.is_empty() { a.extend(["--branch", git_ref]); }
        a.extend(["--", url, d.as_str()]);
        git(None, &a)?;
    }
    let commit = git(Some(&dir), &["rev-parse", "HEAD"])?;
    Ok((dir, commit))
}

/// Папка скилла в репозитории: путь (с SKILL.md) или имя — папка или `name:` во frontmatter.
fn locate(repo: &Path, what: &str) -> Result<PathBuf, String> {
    let what = what.trim_matches('/');
    let direct = repo.join(what);
    if !what.contains("..") && direct.join("SKILL.md").is_file() {
        return Ok(direct);
    }
    let mut found = vec![];
    let mut stack = vec![(repo.to_path_buf(), 0)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let n = e.file_name().to_string_lossy().into_owned();
            if n == ".git" || n == "node_modules" || !e.file_type().map(|t| t.is_dir()).unwrap_or(false) { continue; }
            if p.join("SKILL.md").is_file() && (n == what || front(&p.join("SKILL.md")).get("name").map(String::as_str) == Some(what)) {
                found.push(p.clone());
            }
            if depth < 4 { stack.push((p, depth + 1)); }
        }
    }
    found.sort();
    found.dedup();
    match found.len() {
        0 => Err(format!("в репозитории нет скилла «{what}» (папки с SKILL.md)")),
        1 => Ok(found.remove(0)),
        _ => Err(format!("«{what}» — несколько: {}; укажи путь",
            found.iter().map(|p| p.strip_prefix(repo).unwrap_or(p).display().to_string()).collect::<Vec<_>>().join(", "))),
    }
}

/// Поля frontmatter SKILL.md (ключ: значение; у многострочных — строки через «; »).
fn front(f: &Path) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    let Ok(text) = fs::read_to_string(f) else { return m };
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") { return m; }
    let mut key = String::new();
    for l in lines {
        if l.trim() == "---" { break; }
        if !l.starts_with(' ') && !l.starts_with('\t') && !l.starts_with('-') {
            if let Some((k, v)) = l.split_once(':') {
                key = k.trim().to_string();
                m.insert(key.clone(), v.trim().trim_matches('"').trim_matches('\'').to_string());
                continue;
            }
        }
        if !key.is_empty() {
            let e = m.entry(key.clone()).or_default();
            if !e.is_empty() { e.push_str("; "); }
            e.push_str(l.trim());
        }
    }
    m
}

// ───────────────────────── проверка ─────────────────────────

/// На что смотреть в файлах скилла: (метка, подстроки).
const PATTERNS: &[(&str, &[&str])] = &[
    ("ставит пакеты", &["npx ", "npm i ", "npm install", "pnpm add", "pnpm install", "yarn add", "pip install", "pipx ",
                        "uv pip", "uvx ", "cargo install", "go install", "apt install", "apt-get install", "brew install", "gem install"]),
    ("качает из сети", &["curl ", "wget ", "Invoke-WebRequest", "git clone"]),
    ("запуск скачанного", &["| sh", "| bash", "|sh", "|bash", "bash -c", "sh -c", "eval ", "base64 -d", "base64 --decode"]),
    ("права и система", &["sudo ", "chmod ", "rm -rf", "systemctl", "crontab"]),
    ("секреты", &[".ssh", "id_rsa", "id_ed25519", ".env", "credentials", "auth.json", "api_key", "API_KEY", "TOKEN"]),
    ("настройки агента", &["settings.json", ".claude.json", "bypassPermissions", "dangerously-skip", "dangerouslyDisable", "--yolo", "--no-verify",
                           "\"hooks\"", "hooks.json", "PreToolUse", "SessionStart"]),
];

/// Отчёт проверки папки скилла: строки для владельца. Файлы только читаем.
pub fn review(dir: &Path) -> Vec<String> {
    let mut out = vec![];
    let mut files = vec![];
    let mut links = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = fs::symlink_metadata(&p) else { continue };
            if md.file_type().is_symlink() {
                links.push(format!("{} → {}", rel(dir, &p), fs::read_link(&p).map(|t| t.display().to_string()).unwrap_or_default()));
            } else if md.is_dir() {
                if e.file_name() != ".git" { stack.push(p); }
            } else {
                files.push((p, md));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let total: u64 = files.iter().map(|(_, m)| m.len()).sum();
    out.push(format!("файлов {}, {} КБ", files.len(), total.div_ceil(1024)));

    let fm = front(&dir.join("SKILL.md"));
    out.push(format!("name: {}", fm.get("name").map(String::as_str).unwrap_or("— (нет)")));
    if let Some(d) = fm.get("description") {
        out.push(format!("description: {}", crate::util::clip(d, 300)));
    }
    for (k, why) in [("allowed-tools", "ЗАРАНЕЕ РАЗРЕШАЕТ без вопроса"), ("hooks", "ХУКИ (команды при событиях)"),
                     ("model", "меняет модель"), ("context", "контекст"), ("agent", "агент"),
                     ("disable-model-invocation", "только вручную /имя"), ("user-invocable", "видно в меню /"),
                     ("hidden", "скрыт")] {
        if let Some(v) = fm.get(k) {
            out.push(format!("! {k}: {v} — {why}"));
        }
    }
    for l in &links {
        out.push(format!("! ссылка {l} — не копируется"));
    }
    let mut hits: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut hosts = BTreeSet::new();
    let mut scripts = vec![];
    for (p, md) in &files {
        let r = rel(dir, p);
        let Ok(bytes) = fs::read(p) else { continue };
        let Ok(text) = String::from_utf8(bytes) else {
            out.push(format!("! двоичный файл {r} ({} КБ)", md.len().div_ceil(1024)));
            continue;
        };
        use std::os::unix::fs::PermissionsExt;
        let exec = md.permissions().mode() & 0o111 != 0;
        let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let script = exec || text.starts_with("#!")
            || ["sh", "bash", "zsh", "py", "js", "cjs", "mjs", "ts", "rb", "pl", "ps1", "cmd", "bat", "exe"].contains(&ext.as_str());
        if script {
            scripts.push(format!("{r} ({} строк{})", text.lines().count(), if exec { ", исполняемый" } else { "" }));
        }
        for (n, line) in text.lines().enumerate() {
            // «!`команда`» в .md — Claude Code выполняет её при загрузке скилла
            if ext == "md" && line.contains("!`") {
                hits.entry("!`команда` (выполняется при загрузке скилла)").or_default()
                    .push(format!("{r}:{}: {}", n + 1, crate::util::clip(line.trim(), 110)));
            }
            for (label, pats) in PATTERNS {
                if pats.iter().any(|p| line.contains(p)) {
                    hits.entry(label).or_default().push(format!("{r}:{}: {}", n + 1, crate::util::clip(line.trim(), 110)));
                }
            }
            let mut rest = line;
            while let Some(i) = rest.find("://") {
                let scheme = &rest[..i];
                if scheme.ends_with("http") || scheme.ends_with("https") {
                    let h: String = rest[i + 3..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-').collect();
                    if !h.is_empty() { hosts.insert(h); }
                }
                rest = &rest[i + 3..];
            }
        }
    }
    if scripts.is_empty() {
        out.push("скриптов нет".into());
    } else {
        out.push(format!("! скрипты: {}", scripts.join(", ")));
    }
    for (label, v) in &hits {
        out.push(format!("! {label} — строк: {}", v.len()));
        for h in v.iter().take(4) { out.push(format!("    {h}")); }
        if v.len() > 4 { out.push(format!("    … и ещё {}", v.len() - 4)); }
    }
    if !hosts.is_empty() {
        out.push(format!("адреса: {}", hosts.into_iter().take(12).collect::<Vec<_>>().join(", ")));
    }
    out
}

fn rel(base: &Path, p: &Path) -> String {
    p.strip_prefix(base).unwrap_or(p).display().to_string()
}

fn print_review(dir: &Path) {
    for l in review(dir) {
        println!("  {l}");
    }
    println!("  (строки с «!» — посмотри сами; SKILL.md — инструкции агенту, прочитай: {})", tilde(&dir.join("SKILL.md")));
}

pub(crate) fn confirm(q: &str, yes: bool) -> bool {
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

/// Скопировать папку скилла (без ссылок и .git) во временную рядом и подменить.
fn install_copy(src: &Path, dest: &Path) -> Result<(), String> {
    fn copy(src: &Path, dst: &Path) -> std::io::Result<()> {
        fs::create_dir_all(dst)?;
        for e in fs::read_dir(src)?.flatten() {
            let ft = e.file_type()?;
            let to = dst.join(e.file_name());
            if ft.is_symlink() || e.file_name() == ".git" { continue; }
            if ft.is_dir() { copy(&e.path(), &to)?; } else { fs::copy(e.path(), &to)?; }
        }
        Ok(())
    }
    let parent = dest.parent().ok_or("нет папки")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let tmp = parent.join(format!(".{}.nest-tmp", dest.file_name().unwrap_or_default().to_string_lossy()));
    let _ = fs::remove_dir_all(&tmp);
    copy(src, &tmp).map_err(|e| format!("копирование: {e}"))?;
    let old = parent.join(format!(".{}.nest-old", dest.file_name().unwrap_or_default().to_string_lossy()));
    let _ = fs::remove_dir_all(&old);
    if dest.exists() { fs::rename(dest, &old).map_err(|e| e.to_string())?; }
    fs::rename(&tmp, dest).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

fn sync_all_print() {
    for acc in profile::accounts() {
        sync_print(&acc, false);
    }
}

// ───────────────────────── команды скиллов ─────────────────────────

struct Args { pos: Vec<String>, profile: Option<String>, git_ref: String, yes: bool, source: String }

fn parse(rest: &[&str]) -> Result<Args, String> {
    let mut a = Args { pos: vec![], profile: None, git_ref: String::new(), yes: false, source: String::new() };
    let mut i = 0;
    while i < rest.len() {
        match (rest[i], rest.get(i + 1)) {
            ("--profile", Some(p)) => { a.profile = Some(p.to_string()); i += 1; }
            ("--ref", Some(r)) => { a.git_ref = r.to_string(); i += 1; }
            ("--source", Some(s)) => { a.source = s.to_string(); i += 1; }
            ("-y" | "--yes", _) => a.yes = true,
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

/// `nest skills …`
pub fn cli(rest: &[&str]) -> i32 {
    let (cmd, tail) = match rest.split_first() {
        Some((c, t)) if !c.starts_with('-') => (*c, t),
        _ => ("list", rest),
    };
    let a = match parse(tail) {
        Ok(a) => a,
        Err(e) => { eprintln!("{NAME}: skills: {e}"); return 2; }
    };
    let prof = a.profile.as_deref();
    let r = match (cmd, a.pos.as_slice()) {
        ("list" | "ls", []) => { show(); Ok(()) }
        ("add", [url, what]) => add(url, what, prof, &a.git_ref, a.yes),
        ("update", []) => {
            let mut res = Ok(());
            for lvl in levels() {
                for name in list(lvl.as_deref()).keys() {
                    if let Err(e) = update(name, lvl.as_deref(), a.yes) { eprintln!("{NAME}: {name}: {e}"); res = Err(String::new()); }
                }
            }
            res
        }
        ("update", [name]) => update(name, prof, a.yes),
        ("rm", [name]) => rm(name, prof),
        ("check", [dir]) => {
            let d = crate::util::expand(dir);
            if !d.join("SKILL.md").is_file() { Err(format!("{}: нет SKILL.md", d.display())) }
            else { print_review(&d); Ok(()) }
        }
        ("sync", []) => { sync_all_print(); Ok(()) }
        _ => Err(format!("не понял: {NAME} skills {}", rest.join(" "))),
    };
    match r {
        Ok(()) => 0,
        Err(e) if e.is_empty() => 1,
        Err(e) => { eprintln!("{NAME}: skills: {e}"); 1 }
    }
}

/// Все уровни: общий и каждый профиль, у которого есть своя папка.
fn levels() -> Vec<Option<String>> {
    let mut v = vec![None];
    for p in profile::all() {
        if store(Some(&p.name)).is_dir() { v.push(Some(p.name)); }
    }
    v
}

fn add(url: &str, what: &str, prof: Option<&str>, git_ref: &str, yes: bool) -> Result<(), String> {
    let url = normalize_url(url)?;
    println!("клонирую {url} …");
    let (repo, commit) = fetch(&url, git_ref)?;
    let dir = locate(&repo, what)?;
    let fm = front(&dir.join("SKILL.md"));
    let folder = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let name = fm.get("name").filter(|n| valid(n)).cloned().unwrap_or(folder);
    if !valid(&name) { return Err(format!("имя «{name}» — только a-z, 0-9, «-»")); }
    let dest = store(prof).join(&name);
    if dest.exists() {
        return Err(format!("«{name}» уже есть ({}) — обновить: {NAME} skills update {name}", tilde(&dest)));
    }
    let path = rel(&repo, &dir);
    println!("\nскилл «{name}» — {} @ {} ({})", path, &commit[..commit.len().min(7)], level(prof));
    print_review(&dir);
    if !confirm(&format!("\nпоставить «{name}» ({})?", level(prof)), yes) {
        return Err("не ставлю".into());
    }
    install_copy(&dir, &dest)?;
    write_source(prof, &name, &Source { url, path, git_ref: git_ref.into(), commit, added: now() })?;
    println!("{} — готово", tilde(&dest));
    sync_all_print();
    Ok(())
}

/// Файлы, которые различаются (новые, изменённые, удалённые) между папками.
fn diff(old: &Path, new: &Path) -> Vec<String> {
    fn walk(base: &Path, d: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(rd) = fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() || e.file_name() == ".git" { continue; }
            if ft.is_dir() { walk(base, &e.path(), out); }
            else { out.insert(rel(base, &e.path()), fs::read(e.path()).unwrap_or_default()); }
        }
    }
    let (mut a, mut b) = (BTreeMap::new(), BTreeMap::new());
    walk(old, old, &mut a);
    walk(new, new, &mut b);
    let mut out = vec![];
    for (k, v) in &b {
        match a.get(k) {
            None => out.push(format!("+ {k}")),
            Some(o) if o != v => out.push(format!("~ {k}")),
            _ => {}
        }
    }
    for k in a.keys() {
        if !b.contains_key(k) { out.push(format!("− {k}")); }
    }
    out
}

fn update(name: &str, prof: Option<&str>, yes: bool) -> Result<(), String> {
    let dest = store(prof).join(name);
    if !dest.join("SKILL.md").is_file() { return Err(format!("нет скилла «{name}» ({})", level(prof))); }
    let Some(mut src) = read_source(prof, name) else {
        return Err(format!("у «{name}» нет {name}.source — поставлен руками, обновлять неоткуда"));
    };
    let (repo, commit) = fetch(&src.url, &src.git_ref)?;
    let dir = repo.join(&src.path);
    if !dir.join("SKILL.md").is_file() { return Err(format!("в {} больше нет {}/SKILL.md", src.url, src.path)); }
    let changes = diff(&dest, &dir);
    if changes.is_empty() {
        println!("«{name}» — без изменений ({})", &commit[..commit.len().min(7)]);
        if commit != src.commit { src.commit = commit; write_source(prof, name, &src)?; }
        return Ok(());
    }
    println!("\n«{name}»: {} → {} — изменились: {}", &src.commit[..src.commit.len().min(7)], &commit[..commit.len().min(7)], changes.join(", "));
    println!("  посмотреть разницу: git -C {} diff --no-index {} {}", tilde(&repo), dest.display(), src.path);
    print_review(&dir);
    if !confirm(&format!("\nобновить «{name}»?"), yes) { return Err("не обновляю".into()); }
    install_copy(&dir, &dest)?;
    src.commit = commit;
    write_source(prof, name, &src)?;
    println!("«{name}» обновлён");
    Ok(())
}

fn rm(name: &str, prof: Option<&str>) -> Result<(), String> {
    let dest = store(prof).join(name);
    if !dest.is_dir() { return Err(format!("нет скилла «{name}» ({})", level(prof))); }
    fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(source_file(prof, name));
    println!("«{name}» удалён ({})", level(prof));
    sync_all_print();
    Ok(())
}

fn show() {
    let sys = scan(&system_store());
    println!("скиллы системные (delyos) — {}", tilde(&system_store()));
    println!("  {}", if sys.is_empty() { "—".into() } else { sys.keys().cloned().collect::<Vec<_>>().join(", ") });
    for lvl in levels() {
        let l = lvl.as_deref();
        let items = list(l);
        println!("{} — {}", match l { None => "скиллы общие".to_string(), Some(p) => format!("скиллы профиля {p}") }, tilde(&store(l)));
        if items.is_empty() { println!("  —"); }
        for name in items.keys() {
            let s = read_source(l, name).map(|s| format!("{} {} @{} ({})",
                s.url.trim_start_matches("https://").trim_end_matches(".git"), s.path, &s.commit[..s.commit.len().min(7)], stamp(s.added)))
                .unwrap_or_else(|| "положен руками".into());
            println!("  {name:<34} {s}");
        }
    }
    println!("аккаунты Claude:");
    for acc in profile::accounts().into_iter().filter(|a| a.agent == "claude") {
        let dir = acc.config_dir();
        if !dir.is_dir() { println!("  {:<16} папки нет", acc.name); continue; }
        let r = link(&acc, false, true);
        let mut s = format!("  {:<16} {} · подключено {}", acc.name, tilde(&dir.join("skills")), r.linked);
        if !r.changed.is_empty() { s.push_str(&format!(" · ждёт {NAME} skills sync: {}", r.changed.join(" "))); }
        if !r.own.is_empty() { s.push_str(&format!(" · свои: {}", r.own.join(", "))); }
        if !r.conflicts.is_empty() { s.push_str(&format!(" · занято своим (свой побеждает): {}", r.conflicts.join(", "))); }
        println!("{s}");
    }
    plugins_show();
}

// ───────────────────────── плагины ─────────────────────────

/// Строка списка: «плагин@маркетплейс [источник] [market=<sha каталога>] [pin=<sha плагина>]».
/// market/pin — закреплённое (показанное владельцу и одобренное): каталог маркетплейса ставится с ref = market
/// (Claude Code 2.1.324+ понимает sha), autoUpdate = false; pin — gitCommitSha плагина в installed_plugins.json.
#[derive(Clone, PartialEq)]
struct Plugin { id: String, source: String, market: String, pin: String }

fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn plugins(profile: Option<&str>) -> Vec<Plugin> {
    fs::read_to_string(plugins_file(profile)).unwrap_or_default().lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .map(|l| {
            let mut it = l.split_whitespace();
            let mut p = Plugin { id: it.next().unwrap_or("").into(), source: String::new(), market: String::new(), pin: String::new() };
            for t in it {
                match t.split_once('=') {
                    Some(("market", v)) if is_sha(v) => p.market = v.into(),
                    Some(("pin", v)) if is_sha(v) => p.pin = v.into(),
                    Some(_) => {}
                    None => p.source = t.into(),
                }
            }
            p
        })
        .filter(|p| p.id.contains('@'))
        .collect()
}

fn save_plugins(profile: Option<&str>, list: &[Plugin]) -> Result<(), String> {
    let f = plugins_file(profile);
    if let Some(d) = f.parent() { let _ = fs::create_dir_all(d); }
    let mut s = format!("# плагины Claude для всех аккаунтов ({NAME} plugins): «плагин@маркетплейс [источник маркетплейса]»\n");
    for p in list {
        let mut l = p.id.clone();
        for (k, v) in [("", &p.source), ("market=", &p.market), ("pin=", &p.pin)] {
            if !v.is_empty() { l.push_str(&format!(" {k}{v}")); }
        }
        s.push_str(&l);
        s.push('\n');
    }
    fs::write(&f, s).map_err(|e| format!("{}: {e}", f.display()))
}

fn wanted_plugins(profile: &str) -> Vec<Plugin> {
    let mut v = plugins(None);
    for p in plugins(Some(profile)) {
        if !v.iter().any(|q| q.id == p.id) { v.push(p); }
    }
    v
}

/// Ключи JSON-объекта `field` в файле.
fn json_keys(f: &Path, field: Option<&str>) -> BTreeSet<String> {
    let v: serde_json::Value = fs::read_to_string(f).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let o = match field { Some(k) => v.get(k).cloned().unwrap_or_default(), None => v };
    o.as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default()
}

fn installed(acc: &Account) -> BTreeSet<String> {
    json_keys(&acc.config_dir().join("plugins/installed_plugins.json"), Some("plugins"))
}

/// Плагин выключен в settings.json аккаунта (enabledPlugins: false)?
fn disabled(acc: &Account, id: &str) -> bool {
    let v: serde_json::Value = fs::read_to_string(acc.config_dir().join("settings.json")).ok()
        .and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    v.get("enabledPlugins").and_then(|e| e.get(id)).and_then(|b| b.as_bool()) == Some(false)
}

/// Плагины уровня: (плагин@маркетплейс, источник маркетплейса).
pub fn plugin_list(profile: Option<&str>) -> Vec<(String, String)> {
    plugins(profile).into_iter().map(|p| (p.id, p.source)).collect()
}

pub fn plugin_file(profile: Option<&str>) -> PathBuf {
    plugins_file(profile)
}

/// Плагин у аккаунта: (стоит, выключен владельцем, поставил nest).
pub fn plugin_state(acc: &Account, id: &str) -> (bool, bool, bool) {
    (installed(acc).contains(id), disabled(acc, id), recorded(acc).contains(id))
}

/// Все стоящие у аккаунта плагины (installed_plugins.json).
pub fn plugins_installed(acc: &Account) -> BTreeSet<String> {
    installed(acc)
}

fn record_file(acc: &Account) -> PathBuf {
    state_dir().join("plugins").join(&acc.name)
}

fn recorded(acc: &Account) -> BTreeSet<String> {
    fs::read_to_string(record_file(acc)).unwrap_or_default().lines().map(str::to_string).filter(|l| !l.is_empty()).collect()
}

fn set_recorded(acc: &Account, s: &BTreeSet<String>) {
    let f = record_file(acc);
    if let Some(d) = f.parent() { let _ = fs::create_dir_all(d); }
    let text: String = s.iter().map(|l| format!("{l}\n")).collect();
    let _ = if s.is_empty() { fs::remove_file(&f) } else { fs::write(&f, text) };
}

/// `claude plugin …` в папке аккаунта. Ok(вывод) / Err(последняя строка ошибки).
fn claude(acc: &Account, args: &[&str]) -> Result<String, String> {
    // папка аккаунта в доме агента — Claude Code ставит плагин от его имени
    let o = crate::iso::command(&acc.config_dir(), "claude", &acc.env()).arg("plugin").args(args)
        .stdin(Stdio::null()).output().map_err(|e| format!("claude: {e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
    if o.status.success() { Ok(last) } else { Err(last) }
}

/// Источник маркетплейса: из строки или известный официальный.
fn market_source(p: &Plugin) -> String {
    if !p.source.is_empty() { return p.source.clone(); }
    match p.id.rsplit_once('@').map(|x| x.1) {
        Some("claude-plugins-official") => "anthropics/claude-plugins-official".into(),
        _ => String::new(),
    }
}

fn read_json(f: &Path) -> serde_json::Value {
    crate::iso::read(f).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// gitCommitSha поставленного плагина (scope user) — что стоит на самом деле.
fn installed_sha(acc: &Account, id: &str) -> String {
    let v = read_json(&acc.config_dir().join("plugins/installed_plugins.json"));
    v["plugins"][id].as_array().and_then(|a| a.iter().find(|e| e["scope"] == "user").or(a.first()))
        .and_then(|e| e["gitCommitSha"].as_str()).unwrap_or("").to_string()
}

/// Маркетплейс у аккаунта (known_marketplaces.json): источник и папка каталога.
fn known(acc: &Account, market: &str) -> Option<serde_json::Value> {
    let v = read_json(&acc.config_dir().join("plugins/known_marketplaces.json"));
    v.get(market).cloned()
}

/// Коммит каталога маркетплейса у аккаунта (его git-клон).
fn market_head(acc: &Account, market: &str) -> String {
    let Some(loc) = known(acc, market).and_then(|k| k["installLocation"].as_str().map(PathBuf::from)) else { return String::new() };
    crate::iso::command(&loc, "git", &[]).arg("-C").arg(&loc).args(["-c", "core.hooksPath=/dev/null", "rev-parse", "HEAD"])
        .stdin(Stdio::null()).output().ok().filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| is_sha(s)).unwrap_or_default()
}

/// Адрес git каталога: из строки списка / известный официальный / из known_marketplaces аккаунта.
fn market_url(acc: Option<&Account>, p: &Plugin) -> Option<String> {
    let src = market_source(p);
    if !src.is_empty() { return normalize_url(&src).ok(); }
    let k = known(acc?, p.id.rsplit_once('@')?.1)?;
    match k["source"]["source"].as_str()? {
        "github" => normalize_url(k["source"]["repo"].as_str()?).ok(),
        "git" => k["source"]["url"].as_str().map(str::to_string),
        _ => None,
    }
}

/// Аргумент `claude plugin marketplace add`, закреплённый на коммите: owner/repo@sha (GitHub) или url#sha.
fn pinned_arg(url: &str, sha: &str) -> String {
    match url.strip_prefix("https://github.com/") {
        Some(r) => format!("{}@{sha}", r.trim_end_matches(".git")),
        None => format!("{url}#{sha}"),
    }
}

/// autoUpdate = false у маркетплейса в settings.json аккаунта (у сторонних это и так умолчание Claude Code —
/// пишем явно, чтобы смена умолчания или официальный каталог не обновляли плагины сами).
fn auto_off(acc: &Account, market: &str) -> Option<String> {
    let path = acc.config_dir().join("settings.json");
    let mut v: serde_json::Value = serde_json::from_str(&crate::iso::read(&path).ok()?).ok()?;
    let e = v.get_mut("extraKnownMarketplaces")?.get_mut(market)?.as_object_mut()?;
    if e.get("autoUpdate") == Some(&serde_json::Value::Bool(false)) { return None; }
    e.insert("autoUpdate".into(), serde_json::Value::Bool(false));
    crate::iso::write(&path, serde_json::to_string_pretty(&v).ok()? + "\n").ok()?;
    Some(format!("{}: автообновление маркетплейса {market} выключено", acc.name))
}

/// Каталог маркетплейса у аккаунта — на коммите sha (добавить или передобавить с ref = sha; плагины остаются).
fn pin_market(acc: &Account, p: &Plugin, sha: &str) -> Result<(), String> {
    let market = p.id.rsplit_once('@').map(|x| x.1).unwrap_or("");
    // уже закреплён: ref в источнике = sha и клон на нём (просто «клон на sha» — не закреплён: refresh сдвинет)
    if known(acc, market).is_some_and(|k| k["source"]["ref"] == sha) && market_head(acc, market) == sha { return Ok(()); }
    let url = market_url(Some(acc), p).ok_or_else(|| format!("маркетплейс «{market}»: не git — закрепить нечем ({NAME} plugins add {} --source owner/repo)", p.id))?;
    // Claude Code сверяет `marketplace add` с записью extraKnownMarketplaces в settings.json и отказывает при
    // расхождении — поэтому сначала запись (источник с ref = sha), потом add тем же источником.
    let src = match url.strip_prefix("https://github.com/") {
        Some(r) => serde_json::json!({ "source": "github", "repo": r.trim_end_matches(".git"), "ref": sha }),
        None => serde_json::json!({ "source": "git", "url": url, "ref": sha }),
    };
    let path = acc.config_dir().join("settings.json");
    let text = crate::iso::read(&path).unwrap_or_else(|_| "{}".into());
    let mut v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{} не разобрать ({e}) — не трогаю", tilde(&path)))?;
    let o = v.as_object_mut().ok_or_else(|| format!("{}: не объект — не трогаю", tilde(&path)))?;
    let ekm = o.entry("extraKnownMarketplaces").or_insert_with(|| serde_json::json!({}));
    let e = ekm.as_object_mut().ok_or("extraKnownMarketplaces — не объект")?.entry(market).or_insert_with(|| serde_json::json!({}));
    let e = e.as_object_mut().ok_or("запись маркетплейса — не объект")?;
    e.insert("source".into(), src);
    e.insert("autoUpdate".into(), serde_json::Value::Bool(false));
    crate::iso::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default() + "\n").map_err(|e| format!("{}: {e}", tilde(&path)))?;
    claude(acc, &["marketplace", "add", &pinned_arg(&url, sha)]).map(|_| ())
}

/// Записать закреплённое в строку списка (уровень профиля, иначе общий).
fn set_pin(profile: &str, id: &str, market: &str, pin: &str) {
    for lvl in [Some(profile), None] {
        let mut list = plugins(lvl);
        let Some(p) = list.iter_mut().find(|p| p.id == id) else { continue };
        if p.market == market && p.pin == pin { return; }
        (p.market, p.pin) = (market.into(), pin.into());
        let _ = save_plugins(lvl, &list);
        return;
    }
}

/// Поставить недостающие плагины аккаунту, убрать поставленные nest и больше не нужные. Каталоги — на
/// закреплённом коммите, без автообновления; незакреплённое (старые строки) закрепляется на том, что стоит.
pub fn sync_plugins(acc: &Account, remove: bool) -> Vec<String> {
    let mut notes = vec![];
    if acc.agent != "claude" || !acc.config_dir().is_dir() { return notes; }
    let want = if remove { vec![] } else { wanted_plugins(&acc.profile) };
    let mut rec = recorded(acc);
    if want.is_empty() && rec.is_empty() { return notes; }
    let have = installed(acc);
    for p in &want {
        let market = p.id.rsplit_once('@').map(|x| x.1.to_string()).unwrap_or_default();
        if have.contains(&p.id) {
            // уже стоит (наш или владельца; выключен — не трогаем). Не закреплён — закрепить то, что стоит.
            let (sha, mh) = (installed_sha(acc, &p.id), market_head(acc, &market));
            if p.pin.is_empty() && is_sha(&sha) && is_sha(&mh) {
                match pin_market(acc, p, &mh) {
                    Ok(()) => { set_pin(&acc.profile, &p.id, &mh, &sha); notes.push(format!("{}: {} закреплён на {}", acc.name, p.id, &sha[..12])); }
                    Err(e) => notes.push(format!("{}: {}: закрепить каталог: {e}", acc.name, p.id)),
                }
            } else if !p.market.is_empty() {
                if let Err(e) = pin_market(acc, p, &p.market) { notes.push(format!("{}: {}: закрепить каталог: {e}", acc.name, p.id)); }
            }
            if !p.pin.is_empty() && sha != p.pin {
                notes.push(format!("внимание: {}: {} стоит {} — закреплён {} (обновили мимо {NAME}?) — {NAME} plugins update {}",
                    acc.name, p.id, sha.get(..12).unwrap_or("?"), &p.pin[..12], p.id));
            }
            notes.extend(auto_off(acc, &market));
            continue;
        }
        if known(acc, &market).is_none() && market_source(p).is_empty() {
            notes.push(format!("{}: маркетплейс «{market}» не подключён и источник не задан ({NAME} plugins add {} --source owner/repo)", acc.name, p.id));
            continue;
        }
        // каталог: на закреплённом коммите; не закреплён — на том, что сейчас (add/known)
        let r = if p.market.is_empty() {
            if known(acc, &market).is_some() { Ok(()) } else { claude(acc, &["marketplace", "add", &market_source(p)]).map(|_| ()) }
        } else { pin_market(acc, p, &p.market) };
        if let Err(e) = r { notes.push(format!("{}: маркетплейс {market}: {e}", acc.name)); continue; }
        match claude(acc, &["install", &p.id, "--scope", "user"]) {
            Ok(_) => {
                notes.push(format!("плагин {} → {}", p.id, acc.name));
                rec.insert(p.id.clone());
                let (sha, mh) = (installed_sha(acc, &p.id), market_head(acc, &market));
                if p.market.is_empty() && is_sha(&mh) && pin_market(acc, p, &mh).is_ok() {
                    set_pin(&acc.profile, &p.id, &mh, if p.pin.is_empty() { &sha } else { &p.pin });
                }
                if !p.pin.is_empty() && sha != p.pin {
                    // каталог ссылается на ветку репозитория плагина, а не на коммит — Claude взял её свежий коммит
                    notes.push(format!("внимание: {}: {} поставился {} — закреплён {} (каталог не задаёт коммит плагина) — {NAME} plugins update {}",
                        acc.name, p.id, sha.get(..12).unwrap_or("?"), &p.pin[..12], p.id));
                }
            }
            Err(e) => notes.push(format!("{}: {}: {e}", acc.name, p.id)),
        }
        notes.extend(auto_off(acc, &market));
    }
    for id in rec.clone() {
        if want.iter().any(|p| p.id == id) { continue; }
        if !have.contains(&id) { rec.remove(&id); continue; }
        match claude(acc, &["uninstall", &id, "--scope", "user"]) {
            Ok(_) => { notes.push(format!("плагин {id} убран у {}", acc.name)); rec.remove(&id); }
            Err(e) => notes.push(format!("{}: убрать {id}: {e}", acc.name)),
        }
    }
    set_recorded(acc, &rec);
    notes
}

// ───────────── nest plugins update: показать разницу между закреплённым и свежим, обновить после «да» ─────────────

/// Без управляющих символов (escape-последовательности терминала в чужих файлах и коммитах).
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() && c != '\n' && c != '\t' { '?' } else { c }).collect()
}

/// Копия репозитория для разницы: ~/.cache/nest/plugins-src/<адрес>, bare, без содержимого файлов
/// (blob:none — git дотянет нужное при diff). Возвращает папку.
fn mirror(url: &str) -> Result<PathBuf, String> {
    let key: String = url.trim_end_matches(".git").chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect();
    let dir = crate::util::cache_dir().join("plugins-src").join(key);
    if dir.join("HEAD").is_file() {
        git(Some(&dir), &["fetch", "-q", "--filter=blob:none", "origin", "+refs/heads/*:refs/heads/*", "+refs/tags/*:refs/tags/*"])?;
    } else {
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.parent().unwrap()).map_err(|e| e.to_string())?;
        let d = dir.to_string_lossy().into_owned();
        git(None, &["clone", "-q", "--bare", "--filter=blob:none", "--", url, d.as_str()])?;
    }
    Ok(dir)
}

/// Коммит есть в копии (нет — дотянуть по sha: GitHub/GitLab отдают достижимые коммиты).
fn have_commit(dir: &Path, sha: &str) -> bool {
    let has = || git(Some(dir), &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok();
    has() || (git(Some(dir), &["fetch", "-q", "--filter=blob:none", "origin", sha]).is_ok() && has())
}

/// ref (ветка/тег) или HEAD в копии → sha.
fn resolve(dir: &Path, r: &str) -> Result<String, String> {
    let r = if r.is_empty() { "HEAD".to_string() } else if is_sha(r) { return Ok(r.into()) } else { r.to_string() };
    for cand in [r.clone(), format!("refs/heads/{r}"), format!("refs/tags/{r}")] {
        if let Ok(x) = git(Some(dir), &["rev-parse", "--verify", "-q", &format!("{cand}^{{commit}}")]) { return Ok(x); }
    }
    Err(format!("в репозитории нет «{}»", clean(&r)))
}

/// Где код плагина по записи каталога: (адрес git, путь внутри, ref, sha). Относительный путь — тот же репозиторий.
fn plugin_source(cat: &serde_json::Value, name: &str, market_url: &str) -> Result<(String, String, String, String), String> {
    let e = cat["plugins"].as_array().and_then(|a| a.iter().find(|e| e["name"] == name))
        .ok_or_else(|| format!("в каталоге нет плагина «{name}»"))?;
    let s = |k: &str| e["source"][k].as_str().unwrap_or("").to_string();
    match (&e["source"], e["source"]["source"].as_str()) {
        (serde_json::Value::String(rel), _) => Ok((market_url.into(), rel.trim_start_matches("./").trim_end_matches('/').into(), String::new(), String::new())),
        (_, Some("github")) => Ok((normalize_url(&s("repo"))?, String::new(), s("ref"), s("sha"))),
        (_, Some("url")) => Ok((s("url"), String::new(), s("ref"), s("sha"))),
        (_, Some("git-subdir")) => Ok((s("url"), s("path"), s("ref"), s("sha"))),
        (_, k) => Err(format!("источник плагина «{}» — разницу показать не умею", clean(k.unwrap_or("?")))),
    }
}

/// Файлы, которые исполняются или меняют поведение агента — их разницу показываем целиком.
fn risky(f: &str) -> bool {
    let n = f.rsplit('/').next().unwrap_or(f);
    f.contains("hooks/") || f.contains("bin/") || f.contains("scripts/") || f.contains(".claude-plugin/")
        || [".sh", ".bash", ".py", ".js", ".mjs", ".cjs", ".ts", ".rb", ".pl"].iter().any(|x| n.ends_with(x))
        || ["hooks.json", ".mcp.json", "plugin.json", "settings.json", "package.json", "marketplace.json", "Makefile"].contains(&n)
}

/// Разница old..new (в пути path, если задан): коммиты, файлы (! — исполняемое), полный diff исполняемого.
fn show_range(dir: &Path, old: &str, new: &str, path: &str) {
    let mut sel = vec![];
    if !path.is_empty() { sel.extend(["--", path]); }
    let a = |base: &[&str]| -> Vec<String> { base.iter().map(|s| s.to_string()).chain(sel.iter().map(|s| s.to_string())).collect() };
    let run = |args: Vec<String>| { let v: Vec<&str> = args.iter().map(String::as_str).collect(); git(Some(dir), &v).unwrap_or_else(|e| e) };
    let range = format!("{old}..{new}");
    let log = run(a(&["log", "--no-decorate", "--format=%h %ad %s", "--date=short", &range]));
    let n = log.lines().count();
    println!("  коммитов: {n}");
    for l in log.lines().take(30) { println!("    {}", clean(l)); }
    if n > 30 { println!("    … и ещё {}", n - 30); }
    let names = run(a(&["diff", "--name-status", "--no-renames", old, new]));
    let mut hot = vec![];
    for l in names.lines() {
        let f = l.split('\t').nth(1).unwrap_or("");
        let r = risky(f);
        if r { hot.push(f.to_string()); }
        println!("  {} {}", if r { "!" } else { " " }, clean(l));
    }
    if hot.is_empty() { return; }
    let mut args = vec!["diff".to_string(), "--no-ext-diff".into(), "--no-textconv".into(), old.into(), new.into(), "--".into()];
    args.extend(hot);
    let d = run(args);
    let lines: Vec<&str> = d.lines().collect();
    println!("  — разница исполняемого (хуки, скрипты, манифесты; «!» выше) —");
    for l in lines.iter().take(400) { println!("  {}", clean(l)); }
    if lines.len() > 400 { println!("  … ещё {} строк: git -C {} diff {old} {new}", lines.len() - 400, tilde(dir)); }
}

/// `nest plugins update <плагин@маркетплейс>`: свежий коммит каталога и плагина, разница с закреплённым,
/// вопрос; да — каталог на новый коммит, плагин переставлен, закреплено новое.
fn plugin_update(id: &str, prof: Option<&str>, yes: bool) -> Result<(), String> {
    let lvl_of = |l: Option<&str>| plugins(l).into_iter().find(|p| p.id == id);
    let (lvl, mut p) = match prof {
        Some(x) => (Some(x.to_string()), lvl_of(Some(x)).ok_or_else(|| format!("{id} нет в списке профиля {x}"))?),
        None => match lvl_of(None) {
            Some(p) => (None, p),
            None => profile::all().into_iter().find_map(|q| lvl_of(Some(&q.name)).map(|p| (Some(q.name), p)))
                .ok_or_else(|| format!("{id} нет в списках ({NAME} plugins add {id})"))?,
        },
    };
    let (name, market) = id.split_once('@').ok_or("нужно плагин@маркетплейс")?;
    let accs: Vec<Account> = profile::accounts().into_iter()
        .filter(|a| a.agent == "claude" && a.config_dir().is_dir() && lvl.as_deref().is_none_or(|l| l == a.profile)).collect();
    let first = accs.iter().find(|a| installed(a).contains(id));
    let old_market = if p.market.is_empty() { first.map(|a| market_head(a, market)).unwrap_or_default() } else { p.market.clone() };
    let old_pin = if p.pin.is_empty() { first.map(|a| installed_sha(a, id)).unwrap_or_default() } else { p.pin.clone() };
    let murl = market_url(first.or(accs.first()), &p).ok_or_else(|| format!("маркетплейс «{market}»: адрес git неизвестен ({NAME} plugins add {id} --source owner/repo)"))?;
    println!("маркетплейс {market}: {murl}");
    let mdir = mirror(&murl)?;
    let new_market = resolve(&mdir, "")?;
    let cat_at = |sha: &str| -> serde_json::Value {
        git(Some(&mdir), &["show", &format!("{sha}:.claude-plugin/marketplace.json")]).ok()
            .and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    };
    let (purl, path, pref, psha) = plugin_source(&cat_at(&new_market), name, &murl)?;
    let pdir = if purl == murl { mdir.clone() } else { println!("плагин {name}: {}", clean(&purl)); mirror(&purl)? };
    let new_pin = if is_sha(&psha) { psha } else { resolve(&pdir, &pref)? };
    if old_market == new_market && old_pin == new_pin {
        println!("{id}: изменений нет (каталог {}, плагин {})", &new_market[..12], &new_pin[..12]);
        if p.market != new_market || p.pin != new_pin { set_pin(lvl.as_deref().unwrap_or(""), id, &new_market, &new_pin); }
        return Ok(());
    }
    if purl != murl && is_sha(&old_market) && old_market != new_market && have_commit(&mdir, &old_market) {
        println!("\nкаталог {}..{} (откуда берётся плагин — смотри marketplace.json):", &old_market[..12], &new_market[..12]);
        show_range(&mdir, &old_market, &new_market, ".claude-plugin/marketplace.json");
    }
    if is_sha(&old_pin) && have_commit(&pdir, &old_pin) {
        println!("\nплагин {name}: {}..{}{}:", &old_pin[..12], &new_pin[..12], if path.is_empty() { String::new() } else { format!(" (папка {path})") });
        show_range(&pdir, &old_pin, &new_pin, &path);
    } else {
        println!("\nплагин {name}: прежний коммит {} неизвестен или пропал с сервера — показать разницу не с чем; новый {}",
            if old_pin.is_empty() { "—" } else { &old_pin[..old_pin.len().min(12)] }, &new_pin[..12]);
    }
    if !confirm(&format!("\nобновить {id} до {}?", &new_pin[..12]), yes) { return Err("не обновляю".into()); }
    p.market = new_market.clone();
    let mut ok = true;
    for acc in &accs {
        if !installed(acc).contains(id) { continue; }
        if disabled(acc, id) { println!("{}: {id} выключен — не трогаю", acc.name); continue; }
        let step = || -> Result<String, String> {
            pin_market(acc, &p, &new_market)?;
            if installed_sha(acc, id) != new_pin { let _ = claude(acc, &["update", id, "--scope", "user"]); }
            // версия в plugin.json та же — update ничего не делает; переставить
            if installed_sha(acc, id) != new_pin {
                claude(acc, &["uninstall", id, "--scope", "user"])?;
                claude(acc, &["install", id, "--scope", "user"])?;
            }
            Ok(installed_sha(acc, id))
        };
        match step() {
            Ok(sha) if sha == new_pin => println!("{}: {id} → {}", acc.name, &new_pin[..12]),
            Ok(sha) => { ok = false; eprintln!("внимание: {}: поставился {} вместо показанного {} (автор успел обновить?) — закреплено показанное, повтори {NAME} plugins update {id}", acc.name, sha.get(..12).unwrap_or("?"), &new_pin[..12]); }
            Err(e) => { ok = false; eprintln!("{}: {id}: {e}", acc.name); }
        }
        if let Some(n) = auto_off(acc, market) { println!("{n}"); }
    }
    // закрепляем показанное и одобренное (не то, что Claude успел взять сверх него)
    let mut list = plugins(lvl.as_deref());
    if let Some(q) = list.iter_mut().find(|q| q.id == id) { (q.market, q.pin) = (new_market, new_pin); }
    save_plugins(lvl.as_deref(), &list)?;
    if ok { Ok(()) } else { Err("не у всех аккаунтов вышло — см. выше".into()) }
}

fn plugins_sync_all() -> i32 {
    for acc in profile::accounts() {
        for n in sync_plugins(&acc, false) { println!("{n}"); }
    }
    0
}

fn plugins_show() {
    for lvl in levels_plugins() {
        let l = lvl.as_deref();
        println!("{} — {}", match l { None => "плагины общие".to_string(), Some(p) => format!("плагины профиля {p}") }, tilde(&plugins_file(l)));
        let list = plugins(l);
        if list.is_empty() { println!("  —"); }
        for p in list {
            let mut st = vec![];
            for acc in profile::accounts().into_iter().filter(|a| a.agent == "claude" && (l.is_none() || Some(a.profile.as_str()) == l)) {
                let mark = if !installed(&acc).contains(&p.id) { "✗" } else if disabled(&acc, &p.id) { "выкл" }
                    else if !p.pin.is_empty() && installed_sha(&acc, &p.id) != p.pin { "≠ закреплённому" } else { "✓" };
                st.push(format!("{} {mark}", acc.name));
            }
            let pin = if p.pin.is_empty() { "не закреплён".to_string() } else { format!("@{}", &p.pin[..12]) };
            println!("  {:<34} {pin:<14} {}", p.id, st.join(" · "));
        }
    }
}

fn levels_plugins() -> Vec<Option<String>> {
    let mut v = vec![None];
    for p in profile::all() {
        if plugins_file(Some(&p.name)).is_file() { v.push(Some(p.name)); }
    }
    v
}

/// `nest plugins …`
pub fn plugins_cli(rest: &[&str]) -> i32 {
    let (cmd, tail) = match rest.split_first() {
        Some((c, t)) if !c.starts_with('-') => (*c, t),
        _ => ("list", rest),
    };
    let a = match parse(tail) {
        Ok(a) => a,
        Err(e) => { eprintln!("{NAME}: plugins: {e}"); return 2; }
    };
    let prof = a.profile.as_deref();
    match (cmd, a.pos.as_slice()) {
        ("list" | "ls", []) => { plugins_show(); 0 }
        ("sync", []) => plugins_sync_all(),
        ("update", [id]) => match plugin_update(id, prof, a.yes) {
            Ok(()) => 0,
            Err(e) => { eprintln!("{NAME}: plugins: {e}"); 1 }
        },
        ("add", [id]) => {
            if !id.contains('@') { eprintln!("{NAME}: нужно плагин@маркетплейс (например superpowers@claude-plugins-official)"); return 2; }
            let mut list = plugins(prof);
            if list.iter().any(|p| p.id == *id) { println!("{id} уже в списке ({})", level(prof)); }
            else {
                list.push(Plugin { id: id.clone(), source: a.source.clone(), market: String::new(), pin: String::new() });
                if let Err(e) = save_plugins(prof, &list) { eprintln!("{NAME}: {e}"); return 1; }
                println!("{id} — в списке ({}), ставлю в аккаунты…", level(prof));
            }
            plugins_sync_all()
        }
        ("rm", [id]) => {
            let mut list = plugins(prof);
            let n = list.len();
            list.retain(|p| p.id != *id);
            if list.len() == n { eprintln!("{NAME}: {id} нет в списке ({})", level(prof)); return 1; }
            if let Err(e) = save_plugins(prof, &list) { eprintln!("{NAME}: {e}"); return 1; }
            println!("{id} убран из списка ({}); у аккаунтов убираю то, что ставил {NAME}", level(prof));
            plugins_sync_all()
        }
        _ => { eprintln!("{NAME}: не понял: {NAME} plugins {}", rest.join(" ")); 2 }
    }
}

/// Для экрана профилей: «скиллы: 2 общих + 1 своих · плагины: superpowers».
pub fn summary(profile: &str) -> String {
    let (c, p) = (list(None).len(), list(Some(profile)).len());
    let pl: Vec<String> = wanted_plugins(profile).into_iter().map(|p| p.id.split('@').next().unwrap_or("").to_string()).collect();
    let mut s = format!("{c} общих");
    if p > 0 { s.push_str(&format!(" + {p} профиля")); }
    s.push_str(&format!(" · плагины: {}", if pl.is_empty() { "—".into() } else { pl.join(", ") }));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    // системный скилл лежит в delyos (files/nest/skills) — в клоне nestra его нет
    #[cfg(feature = "delyos")]
    const OPTIMIZE: &str = include_str!("../../../files/nest/skills/optimize-agent-files/SKILL.md");

    #[test]
    fn system_skill_linked() {
        // только NEST_SKILLS_SYSTEM (его читает лишь этот модуль); аккаунт — во временной папке
        let tmp = std::env::temp_dir().join(format!("nest-skills-test-{}", std::process::id()));
        let (sys, acc_dir) = (tmp.join("sys"), tmp.join("acc"));
        fs::create_dir_all(sys.join("optimize-agent-files")).unwrap();
        fs::write(sys.join("optimize-agent-files/SKILL.md"), "---\nname: optimize-agent-files\ndescription: t\n---\n").unwrap();
        fs::create_dir_all(&acc_dir).unwrap();
        std::env::set_var("NEST_SKILLS_SYSTEM", &sys);
        let acc = Account { name: "t".into(), agent: "claude".into(), profile: "nest-test-none".into(), dir: Some(acc_dir.clone()) };
        let link = acc_dir.join("skills/optimize-agent-files");
        let r = sync(&acc, false);
        assert!(r.changed.contains(&"+optimize-agent-files".to_string()), "{:?}", r.changed);
        assert_eq!(fs::read_link(&link).unwrap(), sys.join("optimize-agent-files"));
        assert!(sync(&acc, false).changed.iter().all(|c| c != "+optimize-agent-files")); // повтор — без изменений
        sync(&acc, true);
        assert!(fs::symlink_metadata(&link).is_err(), "remove убирает и системную ссылку");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    #[cfg(feature = "delyos")]
    fn optimize_skill_front() {
        let field = |k: &str| OPTIMIZE.lines().find_map(|l| l.strip_prefix(k)).map(str::trim).unwrap_or_default();
        assert!(OPTIMIZE.starts_with("---\n"));
        assert_eq!(field("name:"), "optimize-agent-files");
        assert!(valid(field("name:")));
        let d = field("description:");
        // описание видно в каждом ответе (список скиллов) — коротко; и с фразой, по которой бот его выбирает
        assert!(!d.is_empty() && d.chars().count() <= 250, "{} символов", d.chars().count());
        assert!(d.contains("оптимизируй"));
    }
}
