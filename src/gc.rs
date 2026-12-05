// nest gc — страховка к правилу агентов «убери свой worktree, когда ветка влита»: если агент забыл
// или его закрыли, отработавший worktree пространства убирает nest. Только строгие безопасные случаи:
//   папка пространства — git worktree (не основная папка репозитория), агент не работает и не ждёт
//   (готово / свободен / спит / закрылся), окно не открыто, в папке не работают другие процессы,
//   git status --porcelain пуст (с неотслеживаемыми), нет неотправленных коммитов, ветка влита в основную
//   (HEAD — предок origin/<default>; default — origin/HEAD) ИЛИ её MR в GitLab слит и его sha = HEAD
//   (squash-слияние: коммитов ветки в основной нет, но слито ровно то, что лежит локально).
// Действие: агент и tmux-сессия закрываются, `git worktree remove` (без --force), `git branch -d` (без -D;
// отказал — ветка остаётся, сказано в журнале), пространство уходит из списка; журнал
// ~/.local/state/nest/gc.log, уведомление, боту-хозяину — строка как о смене статуса.
// Всё остальное не трогаем — `nest gc` показывает «осталось: причина».
// Когда: таймер nest-gc.timer (раз в час), хук SessionEnd агента («закрылся») и nest sleep —
// `nest gc --only <имя>`. git fetch — не чаще раза в час на репозиторий; glab — только для кандидатов.
// Метки для экрана nest: ~/.local/state/nest/gc/<имя> — «можно убрать» (git готов, мешает агент/окно)
// или «убираю».
use crate::reg::{self, Ws};
use crate::state::{self, St};
use crate::util::state_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const FETCH_EVERY: u64 = 3600;

fn dir() -> PathBuf {
    state_dir().join("gc")
}

/// Метка пространства для экрана nest: «можно убрать» / «убираю» (None — нечего показать).
pub fn mark(ws: &str) -> Option<String> {
    fs::read_to_string(dir().join(ws)).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

fn set_mark(ws: &str, m: Option<&str>) {
    let p = dir().join(ws);
    match m {
        Some(m) => { let _ = fs::create_dir_all(dir()); let _ = fs::write(p, m); }
        None => { let _ = fs::remove_file(p); }
    }
}

fn git(dir: &str, args: &[&str], env: &[(String, String)]) -> Result<String, String> {
    let mut env = env.to_vec();
    env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
    let out = crate::iso::command(std::path::Path::new(dir), "git", &env).arg("-C").arg(dir).args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()) }
    else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Что выяснили о пространстве.
pub struct Check {
    pub ws: String,
    pub dir: String,
    pub root: String,   // основная папка репозитория
    pub branch: String,
    pub how: String,    // почему можно убрать: «влита в origin/main» / «MR !12 слит»
    pub block: String,  // пусто — можно убирать сейчас; иначе причина «осталось»
    pub git_ok: bool,   // git-условия выполнены (мешает только агент/окно/процесс) — «можно убрать»
}

/// Папка — worktree (не основная копия)? Тогда (её верх, основная папка репозитория).
fn worktree_of(dir: &str) -> Option<(String, String)> {
    if !Path::new(dir).join(".git").is_file() { return None; } // у основной копии .git — папка
    let top = git(dir, &["rev-parse", "--show-toplevel"], &[]).ok()?;
    if fs::canonicalize(&top).ok()? != fs::canonicalize(dir).ok()? { return None; } // папка внутри worktree
    let common = git(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"], &[]).ok()?;
    let gitdir = git(dir, &["rev-parse", "--path-format=absolute", "--git-dir"], &[]).ok()?;
    if common == gitdir { return None; }
    let root = Path::new(&common).parent()?.to_string_lossy().into_owned();
    // worktree в доме агента — и основная копия там же (иначе .git-файлом он отправил бы git владельца в чужой репозиторий)
    if crate::iso::under_agent(Path::new(dir)) && crate::iso::owner_of(Path::new(&root)) != crate::iso::owner_of(Path::new(dir)) {
        return None;
    }
    Some((top, root))
}

/// Основная ветка: origin/HEAD, иначе origin/main|master, иначе локальная main|master.
fn default_ref(root: &str) -> Option<String> {
    if let Ok(r) = git(root, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"], &[]) { return Some(r); }
    ["origin/main", "origin/master", "main", "master"].into_iter()
        .find(|r| git(root, &["rev-parse", "--verify", "--quiet", r], &[]).is_ok()).map(str::to_string)
}

/// git fetch origin — не чаще раза в час на репозиторий (метка — по пути основной папки).
fn fetch(root: &str, env: &[(String, String)]) {
    let key: String = root.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
    let stamp = dir().join(format!(".fetch-{key}"));
    let fresh = fs::metadata(&stamp).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok())
        .map(|d| d.as_secs() < FETCH_EVERY).unwrap_or(false);
    if fresh || git(root, &["remote", "get-url", "origin"], &[]).is_err() { return; }
    let _ = fs::create_dir_all(dir());
    let _ = fs::write(&stamp, "");
    let mut env = env.to_vec();
    env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
    let _ = crate::iso::command(Path::new(root), "timeout", &env).args(["60", "git", "-C", root, "fetch", "--quiet", "--prune", "origin"])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// Агент пространства не работает и не ждёт? Err — причина.
fn agent_idle(w: &Ws) -> Result<(), String> {
    if !crate::tmux::exists(&w.name) { return Ok(()); } // спит
    if crate::tmux::attached(&w.name) { return Err("окно открыто".into()); }
    let ag: Vec<_> = state::all().into_iter().filter(|a| a.ws.as_deref() == Some(&w.name)).collect();
    if let Some(a) = ag.iter().find(|a| matches!(a.state, St::Working | St::Waiting)) {
        return Err(format!("агент {}", a.state.label()));
    }
    if ag.is_empty() {
        // файла состояния нет: агент закрылся (в окне остался bash) — или это своя команда / /clear
        // между SessionEnd и SessionStart. Проверяем, что в панели агента — оболочка.
        let pane = crate::tmux::agent_pane(&w.name);
        let cur = crate::tmux::run(&["display-message", "-p", "-t", &pane, "#{pane_current_command}"]).unwrap_or_default();
        if !matches!(cur.trim(), "bash" | "sh" | "zsh" | "fish") {
            return Err(format!("в окне работает {}", cur.trim()));
        }
    }
    Ok(())
}

/// Процессы с рабочей папкой внутри dir (кроме нас). Пусто — никого.
fn procs_in(dir: &str) -> Vec<String> {
    let Ok(base) = fs::canonicalize(dir) else { return vec![] };
    let me = std::process::id().to_string();
    fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let pid = e.file_name().to_string_lossy().into_owned();
        if !pid.bytes().all(|b| b.is_ascii_digit()) || pid == me { return None; }
        let cwd = fs::read_link(e.path().join("cwd")).ok()?;
        cwd.starts_with(&base).then(|| {
            let comm = fs::read_to_string(e.path().join("comm")).unwrap_or_default();
            format!("{} ({pid})", comm.trim())
        })
    }).collect()
}

/// Проверить пространство. None — его папка не worktree (gc его не касается).
pub fn check(w: &Ws) -> Option<Check> {
    if w.bot { return None; }
    let (top, root) = worktree_of(&w.dir)?;
    let env = w.env();
    let branch = crate::gitinfo::branch(&top).unwrap_or_default();
    let mut c = Check { ws: w.name.clone(), dir: top.clone(), root: root.clone(), branch: branch.clone(),
                        how: String::new(), block: String::new(), git_ok: false };
    let fail = |mut c: Check, why: String| { c.block = why; Some(c) };
    if branch.is_empty() { return fail(c, "HEAD отсоединён — не на ветке".into()); }
    match git(&top, &["status", "--porcelain", "--untracked-files=all"], &[]) {
        Ok(s) if !s.is_empty() => return fail(c, format!("есть несохранённое ({} файлов)", s.lines().count())),
        Err(e) => return fail(c, format!("git status: {e}")),
        _ => {}
    }
    fetch(&root, &env);
    let ahead = git(&top, &["rev-list", "--count", "@{u}..HEAD"], &[]).ok().and_then(|n| n.parse::<u32>().ok());
    if let Some(n) = ahead.filter(|n| *n > 0) {
        return fail(c, format!("не отправлено коммитов: {n}"));
    }
    let Some(def) = default_ref(&root) else { return fail(c, "не нашёл основную ветку репозитория".into()) };
    if def.ends_with(&format!("/{branch}")) || def == branch { return fail(c, "это основная ветка".into()); }
    // основная — локальная (origin без main/HEAD): влитое в неё могло не уйти ни в один remote
    if !def.contains('/') && git(&root, &["remote"], &[]).is_ok_and(|r| !r.is_empty()) {
        let n = git(&top, &["rev-list", "--count", "HEAD", "--not", "--remotes"], &[]).unwrap_or_default();
        if n != "0" { return fail(c, format!("не отправлено коммитов: {n}")); }
    }
    // Ветка без единого своего коммита (HEAD = точка, где её создали, — первая запись reflog) «влита»
    // формально; но это, скорее всего, агент ещё не начал (ждёт ответа владельца) — не трогаем.
    let head = git(&top, &["rev-parse", "HEAD"], &[]).unwrap_or_default();
    let born = git(&top, &["rev-list", "-g", &format!("refs/heads/{branch}")], &[]).ok()
        .and_then(|t| t.lines().last().map(str::to_string));
    if born.as_deref() == Some(head.as_str()) { return fail(c, "в ветке ещё нет коммитов".into()); }
    if git(&top, &["merge-base", "--is-ancestor", "HEAD", &def], &[]).is_ok() {
        c.how = format!("ветка влита в {def}");
    } else if let Some((num, sha)) = crate::gitinfo::merged_mr(w, &branch) {
        if sha != head { return fail(c, format!("MR {num} слит, но локально другие коммиты")); }
        c.how = format!("MR {num} слит");
    } else {
        return fail(c, format!("не влита в {def}"));
    }
    c.git_ok = true;
    if let Err(why) = agent_idle(w) { return fail(c, why); }
    // с живым окном в папке сидят его же оболочка и агент — они закроются; остальное проверит remove
    let p = procs_in(&top);
    if !p.is_empty() && !crate::tmux::exists(&w.name) {
        return fail(c, format!("в папке работает {}", p.join(", ")));
    }
    Some(c)
}

/// Убрать: агент, worktree, ветку, запись. Err — что помешало (пространство тогда остаётся, может уснуть).
fn remove(c: &Check) -> Result<String, String> {
    set_mark(&c.ws, Some("убираю"));
    let live = crate::tmux::exists(&c.ws);
    crate::tmux::kill(&c.ws);
    state::forget_ws(&c.ws);
    if live {
        std::thread::sleep(std::time::Duration::from_millis(500)); // дать оболочке окна выйти
        let p = procs_in(&c.dir);
        if !p.is_empty() {
            set_mark(&c.ws, None);
            return Err(format!("в папке работает {} — пространство усыплено, worktree оставлен", p.join(", ")));
        }
    }
    if let Err(e) = git(&c.root, &["worktree", "remove", &c.dir], &[]) {
        set_mark(&c.ws, None);
        return Err(format!("git worktree remove: {e}"));
    }
    let br = match git(&c.root, &["branch", "-d", &c.branch], &[]) {
        Ok(_) => format!("ветка {} удалена", c.branch),
        Err(_) => format!("ветка {} осталась (git branch -d отказал)", c.branch),
    };
    crate::watch::report(&c.ws, &format!("worktree убран ({}) — пространство удалено", c.how));
    reg::remove(&c.ws);
    set_mark(&c.ws, None);
    Ok(br)
}

/// nest gc [--profile П] [--dry-run] [--only <имя>]
pub fn cli(args: &[&str]) -> i32 {
    let mut dry = false;
    let mut prof = String::new();
    let mut only = String::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "--dry-run" | "-n" => dry = true,
            "--profile" => prof = it.next().map(|s| s.to_string()).unwrap_or_default(),
            "--only" => only = it.next().map(|s| s.to_string()).unwrap_or_default(),
            _ => { eprintln!("nest gc [--profile П] [--dry-run] [--only <пространство>]"); return 2; }
        }
    }
    // один gc за раз (таймер и хук могут совпасть)
    let _ = fs::create_dir_all(dir());
    let Ok(lock) = fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir().join(".lock")) else { return 1 };
    if lock.lock().is_err() { return 1; }
    let list: Vec<Ws> = reg::all().into_iter()
        .filter(|w| prof.is_empty() || w.profile_name() == prof)
        .filter(|w| only.is_empty() || w.name == only).collect();
    let (mut done, mut left) = (Vec::new(), Vec::new());
    for w in &list {
        let Some(c) = check(w) else { set_mark(&w.name, None); continue };
        if !c.block.is_empty() {
            if !dry { set_mark(&c.ws, c.git_ok.then_some("можно убрать")); }
            left.push(format!("  {:<20} {} — осталось: {}{}", c.ws, c.branch, c.block,
                              if c.git_ok { format!(" ({})", c.how) } else { String::new() }));
        } else if dry {
            done.push(format!("  {:<20} {} — убрал бы: {}", c.ws, c.branch, c.how));
        } else {
            match remove(&c) {
                Ok(br) => {
                    let msg = format!("убрал worktree {} ({}); {br}", c.dir, c.how);
                    crate::util::log("gc.log", &format!("{}\t{msg}", c.ws));
                    crate::util::fire("notify-send", &["-a", "nest", "-i", "user-trash", &format!("nest: {}", c.ws), &msg]);
                    done.push(format!("  {:<20} {msg}", c.ws));
                }
                Err(e) => {
                    crate::util::log("gc.log", &format!("{}\tне убран: {e}", c.ws));
                    left.push(format!("  {:<20} {} — осталось: {e}", c.ws, c.branch));
                }
            }
        }
    }
    if !done.is_empty() {
        println!("{}", if dry { "убрал бы (--dry-run):" } else { "убрано:" });
        for l in &done { println!("{l}"); }
        if !dry { crate::hook::bar_refresh(); }
    }
    if !left.is_empty() {
        println!("не трогаю:");
        for l in &left { println!("{l}"); }
    }
    if done.is_empty() && left.is_empty() && only.is_empty() { println!("пространств с worktree нет"); }
    0
}

/// Из хука (агент закрылся) и nest sleep: проверить одно пространство в фоне.
pub fn spawn(ws: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new("setsid").arg("-f").arg(exe).args(["gc", "--only", ws])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    }
}
