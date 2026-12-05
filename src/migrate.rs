// Изоляция, этап 3 (docs/agent-users.md, «Переезд»): `nest migrate <профиль> [--dry-run] [--yes]` переносит данные
// профиля в дом его пользователя ag-<профиль>, `nest migrate --undo <профиль> [--yes]` возвращает.
//   Что едет (база B = /home/ag-<профиль>; NEST_MIGRATE_ROOT — подмена для проверок):
//     папки проектов и ботов профиля, папки его пространств вне них (git-репозиторий целиком + <репо>.wt рядом) → B/<имя>;
//     папки аккаунтов → B/.nest/accounts/<имя> (у deellay стандартные: ~/.claude, ~/.claude.json, ~/.codex → B/…);
//     ssh профиля: папка .ssh профиля целиком (или ssh config) и ключ с .pub → B/.ssh; known_hosts владельца — копия;
//     glab и общая история профиля (~/.local/share/nest/profiles/<п>/…) → B/.nest/…
//   На старом месте — ссылка (владелец открывает как раньше). Содержимое не читаем: rename. Перед chown —
//   правки путей от владельца: ссылки истории в папках аккаунтов, ssh config, ключи projects в .claude.json,
//   имена папок истории Claude (-home-…), git worktree repair. Потом `sudo delyos-agent-user adopt` (один пароль),
//   поля профиля/аккаунтов/реестра, "isolated": true и служба nest daemon.
//   Манифест — ~/.local/share/nest/migrate/<п>.json: по нему --undo (и откат, если adopt не удался).
use crate::profile;
use crate::util::{data_dir, expand, home, tilde};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone)]
struct Move { from: PathBuf, to: PathBuf, what: String, secret: bool }

#[derive(Default)]
struct Plan {
    base: PathBuf,
    moves: Vec<Move>,
    copies: Vec<(PathBuf, PathBuf)>, // (откуда, куда): known_hosts
    mkdirs: Vec<PathBuf>,            // папки, которые создаём в B (.nest, .ssh…)
    repos: Vec<(PathBuf, Vec<PathBuf>)>, // главная копия и её worktree (старые пути) — для git worktree repair
    blockers: Vec<String>,
    notes: Vec<String>,
}

fn manifest(p: &str) -> PathBuf {
    data_dir().join("migrate").join(format!("{p}.json"))
}

fn base_of(p: &str) -> Option<PathBuf> {
    if let Some(r) = std::env::var_os("NEST_MIGRATE_ROOT").filter(|s| !s.is_empty()) { return Some(PathBuf::from(r)); }
    crate::iso::user(&format!("ag-{p}")).map(|u| fs::canonicalize(&u.home).unwrap_or(u.home))
}

/// Путь path перенесён одним из moves (from — префикс по компонентам) → новый путь.
fn map(moves: &[(PathBuf, PathBuf)], path: &Path) -> Option<PathBuf> {
    moves.iter().filter(|(f, _)| path.starts_with(f)).max_by_key(|(f, _)| f.as_os_str().len())
        .map(|(f, t)| { let r = path.strip_prefix(f).unwrap(); if r.as_os_str().is_empty() { t.clone() } else { t.join(r) } })
}

fn pairs(moves: &[Move], back: bool) -> Vec<(PathBuf, PathBuf)> {
    moves.iter().map(|m| if back { (m.to.clone(), m.from.clone()) } else { (m.from.clone(), m.to.clone()) }).collect()
}

/// Главная копия git для папки (ищем .git вверх до дома владельца; worktree — по строке gitdir).
fn git_main(dir: &Path) -> Option<PathBuf> {
    let mut d = dir.to_path_buf();
    loop {
        let g = d.join(".git");
        if g.is_dir() { return Some(d); }
        if g.is_file() {
            let t = fs::read_to_string(&g).ok()?;
            let gd = t.trim().strip_prefix("gitdir:")?.trim().to_string();
            return gd.split_once("/.git/worktrees/").map(|(m, _)| PathBuf::from(m));
        }
        if d == home() || !d.pop() { return None; }
    }
}

/// Linked worktree репозитория — по .git/worktrees/*/gitdir (без процессов git).
fn worktrees(main: &Path) -> Vec<PathBuf> {
    fs::read_dir(main.join(".git/worktrees")).into_iter().flatten().flatten().filter_map(|e| {
        let t = fs::read_to_string(e.path().join("gitdir")).ok()?;
        Some(PathBuf::from(t.trim().trim_end_matches("/.git")))
    }).collect()
}

/// Процессы (видимые владельцу) с рабочей папкой внутри dir.
fn procs_in(dir: &Path) -> Vec<String> {
    fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let pid: u32 = e.file_name().to_str()?.parse().ok()?;
        let cwd = fs::read_link(e.path().join("cwd")).ok()?;
        cwd.starts_with(dir).then(|| format!("{pid} {}", fs::read_to_string(e.path().join("comm")).unwrap_or_default().trim()))
    }).collect()
}

fn dev(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(p).ok().map(|m| m.dev())
}

fn plan(p: &str) -> Plan {
    let mut pl = Plan::default();
    if !profile::exists(p) { pl.blockers.push(format!("нет профиля «{p}»")); return pl; }
    if crate::iso::user(&format!("ag-{p}")).is_none() {
        pl.blockers.push(format!("нет пользователя ag-{p}: {}", profile::agent_user_cmd(p)));
    }
    if profile::isolated(p) { pl.blockers.push(format!("профиль «{p}» уже перенесён (вернуть: nest migrate --undo {p})")); }
    let Some(b) = base_of(p) else { return pl };
    pl.base = b.clone();
    if !b.is_dir() { pl.blockers.push(format!("нет папки {}", b.display())); }
    let prof = profile::get(p);
    let h = home();
    let add = |pl: &mut Plan, from: PathBuf, to: PathBuf, what: &str, secret: bool| {
        if pl.moves.iter().any(|m| from.starts_with(&m.from)) { return; } // уже едет внутри другой папки
        pl.moves.push(Move { from, to, what: what.into(), secret });
    };
    // папки проектов и ботов, папки пространств вне них
    let ws: Vec<_> = crate::reg::all().into_iter().filter(|w| w.profile_name() == p).collect();
    for (what, d) in [("проекты", expand(&prof.projects)), ("боты", expand(&prof.bots))] {
        if d.is_dir() { let n = d.file_name().unwrap_or_default().to_owned(); add(&mut pl, d, b.join(n), what, false); }
    }
    for w in &ws {
        let d = PathBuf::from(&w.dir);
        if pl.moves.iter().any(|m| d.starts_with(&m.from)) || d.starts_with(&b) { continue; }
        if !d.is_dir() { pl.notes.push(format!("папки пространства «{}» нет ({}) — не переношу", w.name, w.dir)); continue; }
        let unit = git_main(&d).unwrap_or(d);
        let n = unit.file_name().unwrap_or_default().to_string_lossy().into_owned();
        add(&mut pl, unit.clone(), b.join(&n), &format!("пространство {}", w.name), false);
        let wt = unit.with_file_name(format!("{n}.wt"));
        if wt.is_dir() { add(&mut pl, wt, b.join(format!("{n}.wt")), &format!("worktree {n}"), false); }
    }
    // аккаунты
    for a in profile::accounts().into_iter().filter(|a| a.profile == p) {
        match &a.dir {
            Some(d) if d.starts_with(profile::accounts_dir()) && d.is_dir() =>
                add(&mut pl, d.clone(), b.join(".nest/accounts").join(&a.name), &format!("аккаунт {}", a.name), true),
            Some(_) => {}
            None => {
                let pairs: &[(&str, &str)] = if a.agent == "codex" { &[(".codex", ".codex")] } else { &[(".claude", ".claude"), (".claude.json", ".claude.json")] };
                for (f, t) in pairs {
                    let from = h.join(f);
                    if fs::symlink_metadata(&from).is_ok() { add(&mut pl, from, b.join(t), &format!("аккаунт {}", a.name), true); }
                }
            }
        }
    }
    // ssh профиля
    let cfg = (!prof.ssh_config.is_empty()).then(|| expand(&prof.ssh_config)).filter(|c| c.is_file());
    if let Some(c) = &cfg {
        match c.parent() {
            Some(d) if d.file_name().is_some_and(|n| n == ".ssh") && d != h.join(".ssh") => add(&mut pl, d.to_path_buf(), b.join(".ssh"), "ssh профиля", true),
            _ => add(&mut pl, c.clone(), b.join(".ssh/config"), "ssh config", true),
        }
    }
    if !prof.ssh_key.is_empty() {
        let k = expand(&prof.ssh_key);
        if k.is_file() {
            for f in [k.clone(), PathBuf::from(format!("{}.pub", k.display()))] {
                if f.is_file() { let n = f.file_name().unwrap().to_owned(); add(&mut pl, f, b.join(".ssh").join(n), "ssh-ключ", true); }
            }
            if k.starts_with(h.join(".ssh")) {
                pl.notes.push(format!("ключ {} уедет агенту: твой ssh в обычном терминале (~/.ssh/config с этим ключом) его больше не увидит", tilde(&k)));
            }
        } else { pl.notes.push(format!("ключа {} нет — не переношу", prof.ssh_key)); }
    }
    let ssh_dir = pl.moves.iter().any(|m| m.to == b.join(".ssh"));
    if !ssh_dir && pl.moves.iter().any(|m| m.to.starts_with(b.join(".ssh"))) {
        pl.mkdirs.push(b.join(".ssh"));
        let kh = h.join(".ssh/known_hosts");
        if kh.is_file() { pl.copies.push((kh, b.join(".ssh/known_hosts"))); }
    }
    // glab и общая история профиля (у deellay история — в ~/.claude/~/.codex, glab — личный владельца)
    pl.mkdirs.insert(0, b.join(".nest"));
    if pl.moves.iter().any(|m| m.to.starts_with(b.join(".nest/accounts"))) { pl.mkdirs.insert(1, b.join(".nest/accounts")); }
    let pd = data_dir().join("profiles").join(p);
    if p != profile::DEFAULT {
        for n in ["glab", "claude-history", "codex-history"] {
            if pd.join(n).is_dir() { add(&mut pl, pd.join(n), b.join(".nest").join(n), n, n == "glab"); }
        }
    }
    // проверки
    for m in &pl.moves {
        if !m.from.starts_with(&h) || m.from == h { pl.blockers.push(format!("{} — вне дома владельца, не переношу", m.from.display())); }
        if fs::symlink_metadata(&m.from).is_ok_and(|x| x.file_type().is_symlink()) {
            pl.blockers.push(format!("{} — ссылка, не переношу (перенеси то, куда она ведёт, сам)", tilde(&m.from)));
        }
        if fs::symlink_metadata(&m.to).is_ok() { pl.blockers.push(format!("{} уже есть", m.to.display())); }
        if dev(&m.from).is_some() && dev(&m.from) != dev(&b) {
            pl.blockers.push(format!("{} — на другом диске, чем {} (перенос — только переименованием)", tilde(&m.from), b.display()));
        }
    }
    for d in pl.mkdirs.iter().chain(pl.copies.iter().map(|(_, t)| t)) {
        if fs::symlink_metadata(d).is_ok() { pl.blockers.push(format!("{} уже есть", d.display())); }
    }
    let mut names: Vec<&PathBuf> = pl.moves.iter().map(|m| &m.to).collect();
    names.sort();
    if names.windows(2).any(|w| w[0] == w[1]) { pl.blockers.push("две папки с одним именем едут в одно место — переименуй одну".into()); }
    let awake: Vec<String> = ws.iter().filter(|w| crate::tmux::exists(&w.name)).map(|w| w.name.clone()).collect();
    if !awake.is_empty() { pl.blockers.push(format!("не спят: {} — усыпи: nest sleep {}", awake.join(", "), awake.join(" && nest sleep "))); }
    let accs: Vec<String> = profile::accounts().into_iter().filter(|a| a.profile == p).map(|a| a.name).collect();
    for a in crate::state::all().into_iter().filter(|a| a.alive() && accs.contains(&a.account_name())) {
        pl.blockers.push(format!("работает агент аккаунта {} (pid {}, {}) — закрой его", a.account_name(), a.pid, a.cwd));
    }
    // worktree репозиториев, которые едут: все — внутри переносимого, без живых процессов
    let mut mains: Vec<PathBuf> = Vec::new();
    for m in pl.moves.iter().filter(|m| !m.secret) {
        if m.from.join(".git").is_dir() { mains.push(m.from.clone()); }
        for e in fs::read_dir(&m.from).into_iter().flatten().flatten() {
            if e.path().join(".git").is_dir() { mains.push(e.path()); }
        }
    }
    let froms = pairs(&pl.moves, false);
    for main in mains {
        let wts = worktrees(&main);
        if wts.is_empty() { continue; }
        for wt in &wts {
            if map(&froms, wt).is_none() && wt.exists() {
                pl.blockers.push(format!("worktree {} репозитория {} — вне переносимого (убери: git worktree remove)", tilde(wt), tilde(&main)));
            }
            let ps = procs_in(wt);
            if !ps.is_empty() { pl.blockers.push(format!("в worktree {} живые процессы: {}", tilde(wt), ps.join(", "))); }
        }
        pl.repos.push((main, wts));
    }
    // что поменяется для владельца
    if p == profile::DEFAULT && pl.moves.iter().any(|m| m.what.starts_with("аккаунт claude") || m.what.starts_with("аккаунт codex")) {
        pl.notes.push("~/.claude, ~/.claude.json, ~/.codex станут агентскими: вход (600) — у ag-deellay, свой claude/codex в обычном терминале останется без входа — агентов запускай через nest".into());
    }
    pl.notes.push(format!("git владельца в перенесённых репозиториях откажет («dubious ownership»; доверять чужим репозиториям git владельца не будем): \
                           git там — через агента (nest) или sudo -u ag-{p} git …"));
    pl.notes.push(format!("glab агентов — свой, войти: nest profile glab {p}"));
    pl.notes.extend(crate::docker::migrate_plan(p, du));
    pl
}

fn du(p: &Path) -> String {
    let o = Command::new("du").args(["-sb", "--"]).arg(p).stderr(Stdio::null()).output();
    o.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().next()?.parse().ok())
        .map(crate::docker::size).unwrap_or_else(|| "?".into())
}

fn print_plan(p: &str, pl: &Plan) {
    println!("перенос профиля «{p}» → {}", pl.base.display());
    for m in &pl.moves {
        // папки входа и ssh не обходим (du читает имена файлов), только переименование
        let size = if m.secret && fs::metadata(&m.from).is_ok_and(|x| x.is_dir()) { "—".to_string() } else { du(&m.from) };
        println!("  {:<22} {} → {}  {size}", m.what, tilde(&m.from), m.to.display());
    }
    for (f, t) in &pl.copies { println!("  {:<22} {} → {} (копия)", "known_hosts", tilde(f), t.display()); }
    for d in &pl.mkdirs { println!("  {:<22} {}", "новая папка", d.display()); }
    for (m, w) in &pl.repos { println!("  git worktree repair    {} ({} шт.)", tilde(m), w.len()); }
    println!("  потом: sudo delyos-agent-user adopt {p} … (владелец файлов — ag-{p}), поля профиля, аккаунтов и реестра, \"isolated\": true, служба nest daemon");
    for n in &pl.notes { println!("  · {n}"); }
    for b in &pl.blockers { println!("  ✗ {b}"); }
}

fn confirm(q: &str) -> bool {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() { eprintln!("nest: без терминала — только с --yes"); return false; }
    print!("{q} Напиши «да»: ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    let _ = std::io::stdin().lock().read_line(&mut s);
    matches!(s.trim(), "да" | "yes")
}

// ---------- правки путей (от владельца, пока файлы его) ----------

/// Ссылки верхнего уровня в папках аккаунтов (общая история) — на новые места.
fn relink(dirs: &[PathBuf], mv: &[(PathBuf, PathBuf)]) {
    for d in dirs {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            let Ok(t) = fs::read_link(e.path()) else { continue };
            if let Some(n) = map(mv, &t) {
                let _ = fs::remove_file(e.path()).and_then(|_| std::os::unix::fs::symlink(&n, e.path()));
            }
        }
    }
}

/// Текст файла: старые пути (и ~/… для путей в доме владельца) → новые. Права и владелец остаются.
fn retext(f: &Path, mv: &[(PathBuf, PathBuf)]) {
    let Ok(mut t) = fs::read_to_string(f) else { return };
    let orig = t.clone();
    let mut mv = mv.to_vec();
    mv.sort_by_key(|(a, _)| std::cmp::Reverse(a.as_os_str().len()));
    for (a, b) in &mv {
        t = t.replace(&*a.to_string_lossy(), &b.to_string_lossy());
        if let Ok(r) = a.strip_prefix(home()) { t = t.replace(&format!("~/{}", r.display()), &b.to_string_lossy()); }
    }
    if t != orig { let _ = fs::write(f, t); }
}

/// Ключи projects в .claude.json (доверие папке, разрешения, local MCP) — на новые пути.
fn rekey(f: &Path, mv: &[(PathBuf, PathBuf)]) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(t) = fs::read_to_string(f) else { return };
    let Ok(mut v) = serde_json::from_str::<Value>(&t) else { return };
    let Some(pr) = v.get_mut("projects").and_then(Value::as_object_mut) else { return };
    let mut changed = false;
    for k in pr.keys().cloned().collect::<Vec<_>>() {
        if let Some(n) = map(mv, Path::new(&k)) {
            let n = n.to_string_lossy().into_owned();
            if pr.contains_key(&n) { continue; }
            let x = pr.remove(&k).unwrap();
            pr.insert(n, x);
            changed = true;
        }
    }
    if changed {
        let mode = fs::metadata(f).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600);
        let _ = crate::mcpsync::write_atomic(f, &serde_json::to_string_pretty(&v).unwrap_or_default(), mode);
    }
}

/// Имя папки истории Claude: путь, где всё кроме букв и цифр → «-».
fn esc(p: &Path) -> String {
    p.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Папки истории Claude (projects/-home-…) — под новые пути (иначе --resume не найдёт разговор).
/// shortcut: имя папки истории неоднозначно (и «.», и «-» → «-»): соседняя папка с тем же началом имени
/// (projects-old рядом с projects) переименуется тоже — без последствий, кроме имени.
fn rename_hist(dirs: &[PathBuf], mv: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, String, String)> {
    let mut mv: Vec<(String, String)> = mv.iter().map(|(a, b)| (esc(a), esc(b))).collect();
    mv.sort_by_key(|(a, _)| std::cmp::Reverse(a.len()));
    let mut done = Vec::new();
    for d in dirs {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let Some((a, b)) = mv.iter().find(|(a, _)| n == *a || n.starts_with(&format!("{a}-"))) else { continue };
            let new = format!("{b}{}", &n[a.len()..]);
            if d.join(&new).exists() { continue; }
            if fs::rename(e.path(), d.join(&new)).is_ok() { done.push((d.clone(), n, new)); }
        }
    }
    done
}

fn repair(repos: &[(PathBuf, Vec<PathBuf>)], mv: &[(PathBuf, PathBuf)]) {
    for (main, wts) in repos {
        let main = map(mv, main).unwrap_or(main.clone());
        let wts: Vec<PathBuf> = wts.iter().map(|w| map(mv, w).unwrap_or(w.clone())).collect();
        let _ = Command::new("git").arg("-C").arg(&main).args(["worktree", "repair"]).args(&wts)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// Папки аккаунтов профиля (где бы они сейчас ни лежали, по манифесту) и папки истории Claude в них.
fn acc_dirs(m: &[Move], back: bool) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>) {
    let at = |x: &Move| if back { x.from.clone() } else { x.to.clone() };
    let accs: Vec<PathBuf> = m.iter().filter(|x| x.what.starts_with("аккаунт") && !x.to.ends_with(".claude.json")).map(at).collect();
    let mut hist: Vec<PathBuf> = accs.iter().map(|d| crate::iso::real(&d.join("projects"))).filter(|d| d.is_dir()).collect();
    hist.extend(m.iter().filter(|x| x.what == "claude-history").map(|x| at(x).join("projects")).filter(|d| d.is_dir()));
    hist.sort();
    hist.dedup();
    let mut jsons: Vec<PathBuf> = accs.iter().map(|d| if d.ends_with(".claude") { d.with_file_name(".claude.json") } else { d.join(".claude.json") })
        .filter(|f| f.is_file()).collect();
    jsons.dedup();
    (accs, hist, jsons)
}

// ---------- adopt / return ----------

/// Что передать помощнику root: верхние папки в B (только прямые дети базы — см. delyos-agent-user).
fn tops(base: &Path, m: &[Move], extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = m.iter().map(|x| &x.to).chain(extra).filter_map(|t| {
        let r = t.strip_prefix(base).ok()?;
        Some(base.join(r.components().next()?))
    }).collect();
    v.sort();
    v.dedup();
    v
}

fn helper(verb: &str, p: &str, paths: &[PathBuf]) -> Result<(), String> {
    let pre = std::env::var("NEST_ADOPT").unwrap_or_else(|_| "sudo delyos-agent-user".into());
    let mut it = pre.split_whitespace();
    let mut c = Command::new(it.next().unwrap_or("sudo"));
    c.args(it).args([verb, p]).args(paths);
    println!("{}: {} {verb} {p} … ({} шт.)", if verb == "adopt" { "владелец файлов → агент" } else { "владелец файлов → ты" }, pre, paths.len());
    match c.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err(format!("{pre} {verb} не удался")),
        Err(e) => Err(format!("{pre}: {e}")),
    }
}

// ---------- перенос ----------

pub fn cli(args: &[&str]) -> i32 {
    let (mut dry, mut yes, mut undo, mut p) = (false, false, false, None);
    for a in args {
        match *a {
            "--dry-run" | "-n" => dry = true,
            "--yes" | "-y" => yes = true,
            "--undo" => undo = true,
            x if !x.starts_with('-') && p.is_none() => p = Some(x.to_string()),
            _ => { eprintln!("nest migrate <профиль> [--dry-run] [--yes] | nest migrate --undo <профиль> [--yes]"); return 2; }
        }
    }
    let Some(p) = p else { eprintln!("nest migrate <профиль> [--dry-run] [--yes] | nest migrate --undo <профиль> [--yes]"); return 2 };
    let r = if undo { undo_cli(&p, dry, yes) } else { migrate(&p, dry, yes) };
    match r {
        Ok(()) => 0,
        Err(e) => { eprintln!("nest: {e}"); 1 }
    }
}

fn migrate(p: &str, dry: bool, yes: bool) -> Result<(), String> {
    let pl = plan(p);
    print_plan(p, &pl);
    if !pl.blockers.is_empty() { return Err(format!("перенос «{p}» сейчас нельзя — см. ✗ выше")); }
    if dry { println!("(--dry-run: ничего не менял)"); return Ok(()); }
    if !yes && !confirm(&format!("Перенести профиль «{p}» к ag-{p}?")) { return Err("отменено".into()); }
    let b = pl.base.clone();
    let prof_file = data_dir().join("profiles").join(format!("{p}.json"));
    let accs: Vec<_> = profile::accounts().into_iter().filter(|a| a.profile == p && a.dir.is_some()).collect();
    let ws: Vec<_> = crate::reg::all().into_iter().filter(|w| w.profile_name() == p).collect();
    let mut man = json!({
        "profile": p, "base": b, "time": crate::util::now(), "done": false,
        "moves": pl.moves.iter().map(|m| json!({"from": m.from, "to": m.to, "what": m.what, "secret": m.secret})).collect::<Vec<_>>(),
        "copies": pl.copies.iter().map(|(_, t)| t).collect::<Vec<_>>(),
        "mkdirs": pl.mkdirs,
        "repos": pl.repos.iter().map(|(m, w)| json!({"main": m, "wts": w})).collect::<Vec<_>>(),
        "before": {
            "profile": fs::read_to_string(&prof_file).ok(),
            "accounts": accs.iter().map(|a| (a.name.clone(), json!(fs::read_to_string(profile::accounts_dir().join(format!("{}.json", a.name))).ok()))).collect::<serde_json::Map<_, _>>(),
            "ws": ws.iter().map(|w| (w.name.clone(), json!(w.dir))).collect::<serde_json::Map<_, _>>(),
        },
    });
    save_man(p, &man)?;
    // 1. переезд (rename) + ссылки на старых местах
    let r = (|| -> Result<(), String> {
        for d in &pl.mkdirs { fs::create_dir(d).map_err(|e| format!("{}: {e}", d.display()))?; }
        for m in &pl.moves {
            if let Some(par) = m.to.parent() { fs::create_dir_all(par).map_err(|e| format!("{}: {e}", par.display()))?; }
            fs::rename(&m.from, &m.to).map_err(|e| format!("{} → {}: {e}", m.from.display(), m.to.display()))?;
            std::os::unix::fs::symlink(&m.to, &m.from).map_err(|e| format!("ссылка {}: {e}", m.from.display()))?;
        }
        for (f, t) in &pl.copies { fs::copy(f, t).map_err(|e| format!("{}: {e}", t.display()))?; }
        Ok(())
    })();
    let fwd = pairs(&pl.moves, false);
    let fix = |m: &[Move]| {
        let (accs, hist, jsons) = acc_dirs(m, false);
        relink(&accs, &fwd);
        for f in &jsons { rekey(f, &fwd); }
        if let Some(c) = m.iter().find(|x| x.to == b.join(".ssh")).map(|x| x.to.join("config")).or_else(|| m.iter().find(|x| x.to == b.join(".ssh/config")).map(|x| x.to.clone())) {
            retext(&c, &fwd);
        }
        repair(&pl.repos, &fwd);
        rename_hist(&hist, &fwd)
    };
    let r = r.map(|_| fix(&pl.moves)).and_then(|hist| {
        man["hist"] = json!(hist.iter().map(|(d, a, b)| json!([d, a, b])).collect::<Vec<_>>());
        save_man(p, &man)?;
        // 2. владелец файлов — агент (root, один пароль)
        helper("adopt", p, &tops(&b, &pl.moves, &pl.mkdirs))
    });
    if let Err(e) = r {
        eprintln!("nest: {e} — возвращаю всё назад");
        let _ = revert(p, &man, false);
        return Err(format!("перенос «{p}» не сделан"));
    }
    // 3. поля: профиль (пути, isolated, agent_dir), аккаунты (dir), реестр (dir)
    let old_projects = profile::get(p).projects;
    profile::set_field(p, "agent_dir", &b.to_string_lossy())?;
    set_bool(&prof_file, "isolated", true)?;
    let mut prof = profile::get(p);
    let mp = |s: &str| map(&fwd, &expand(s)).map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|| s.to_string());
    prof.projects = mp(&prof.projects);
    prof.bots = mp(&prof.bots);
    if !prof.ssh_key.is_empty() { prof.ssh_key = mp(&prof.ssh_key); }
    if !prof.ssh_config.is_empty() { prof.ssh_config = mp(&prof.ssh_config); }
    for a in &accs {
        if let Some(n) = a.dir.as_ref().and_then(|d| map(&fwd, d)) {
            let f = profile::accounts_dir().join(format!("{}.json", a.name));
            let mut v: Value = fs::read_to_string(&f).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}));
            v["dir"] = json!(n);
            fs::write(&f, v.to_string() + "\n").map_err(|e| e.to_string())?;
        }
    }
    for w in &ws {
        if let (Some(mut x), Some(n)) = (crate::reg::load(&w.name), map(&fwd, Path::new(&w.dir))) {
            x.dir = n.to_string_lossy().into_owned();
            crate::reg::save(&x);
        }
    }
    let warn = profile::store(&prof, false)?; // git профиля: includeIf на новую папку, gitconfig агента — от его имени
    if old_projects != prof.projects { profile::unset_include(&old_projects); }
    for w in warn { println!("внимание: {w}"); }
    man["done"] = json!(true);
    save_man(p, &man)?;
    daemon();
    // Docker профиля — теперь у агента (свой демон с чистого листа), прежний сокет владельца выключается
    match crate::docker::enable(p) {
        Ok(v) => for l in v { println!("{l}"); },
        Err(e) => eprintln!("внимание: {e} — потом: nest setup"),
    }
    println!("готово: профиль «{p}» у ag-{p} ({}); вернуть — nest migrate --undo {p}", b.display());
    let bots: Vec<String> = ws.iter().filter(|w| w.bot).map(|w| w.name.clone()).collect();
    if !bots.is_empty() { println!("дальше: разбуди ботов — {}", bots.iter().map(|b| format!("nest wake {b}")).collect::<Vec<_>>().join("; ")); }
    Ok(())
}

fn set_bool(f: &Path, k: &str, v: bool) -> Result<(), String> {
    let mut j: Value = fs::read_to_string(f).ok().and_then(|t| serde_json::from_str(&t).ok()).filter(Value::is_object).unwrap_or(json!({}));
    if v { j[k] = json!(true); } else { j.as_object_mut().unwrap().remove(k); }
    fs::write(f, serde_json::to_string_pretty(&j).unwrap() + "\n").map_err(|e| e.to_string())
}

fn save_man(p: &str, v: &Value) -> Result<(), String> {
    let f = manifest(p);
    let _ = fs::create_dir_all(f.parent().unwrap());
    fs::write(&f, serde_json::to_string_pretty(v).unwrap() + "\n").map_err(|e| format!("{}: {e}", f.display()))
}

fn daemon() {
    for a in [&["enable", "nest-daemon.service"][..], &["restart", "nest-daemon.service"]] {
        let _ = Command::new("systemctl").arg("--user").args(a).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

fn moves_of(man: &Value) -> Vec<Move> {
    man["moves"].as_array().into_iter().flatten().map(|m| Move {
        from: m["from"].as_str().unwrap_or("").into(), to: m["to"].as_str().unwrap_or("").into(),
        what: m["what"].as_str().unwrap_or("").into(), secret: m["secret"].as_bool().unwrap_or(false),
    }).filter(|m| !m.from.as_os_str().is_empty() && !m.to.as_os_str().is_empty()).collect()
}

fn paths(man: &Value, k: &str) -> Vec<PathBuf> {
    man[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(PathBuf::from)).collect()
}

fn undo_cli(p: &str, dry: bool, yes: bool) -> Result<(), String> {
    let man: Value = fs::read_to_string(manifest(p)).ok().and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(|| format!("нет манифеста переноса {} — возвращать нечего", manifest(p).display()))?;
    let moves = moves_of(&man);
    println!("возврат профиля «{p}» из {}", man["base"].as_str().unwrap_or("?"));
    for m in &moves { println!("  {:<22} {} → {}", m.what, m.to.display(), tilde(&m.from)); }
    let ws: Vec<String> = crate::reg::all().into_iter().filter(|w| w.profile_name() == p && crate::tmux::exists(&w.name)).map(|w| w.name).collect();
    if !ws.is_empty() { return Err(format!("не спят: {} — усыпи: nest sleep {}", ws.join(", "), ws.join(" && nest sleep "))); }
    let accs: Vec<String> = profile::accounts().into_iter().filter(|a| a.profile == p).map(|a| a.name).collect();
    if let Some(a) = crate::state::all().into_iter().find(|a| a.alive() && accs.contains(&a.account_name())) {
        return Err(format!("работает агент аккаунта {} (pid {}) — закрой его", a.account_name(), a.pid));
    }
    println!("  · в возвращённых папках — то, что писали агенты: перед git владельца там глянь .git/config и .git/hooks");
    if dry { println!("(--dry-run: ничего не менял)"); return Ok(()); }
    if !yes && !confirm(&format!("Вернуть профиль «{p}» владельцу?")) { return Err("отменено".into()); }
    let _ = crate::docker::disable(p); // демон агента — остановить, пока профиль ещё изолирован (данные остаются у агента)
    revert(p, &man, true)?; // и после adopt, и после сбоя посередине: return своих файлов ничего не портит
    daemon();
    match crate::docker::enable(p) { // Docker профиля — снова у владельца (его прежние данные на месте)
        Ok(v) => for l in v { println!("{l}"); },
        Err(e) => eprintln!("внимание: {e} — потом: nest setup"),
    }
    println!("готово: профиль «{p}» снова у владельца");
    Ok(())
}

/// Назад по манифесту. returned — сначала помощник root отдаёт файлы владельцу (после adopt).
fn revert(p: &str, man: &Value, give_back: bool) -> Result<(), String> {
    let moves = moves_of(man);
    let base = PathBuf::from(man["base"].as_str().unwrap_or(""));
    let mkdirs = paths(man, "mkdirs");
    if give_back {
        let present: Vec<PathBuf> = tops(&base, &moves, &mkdirs).into_iter().filter(|t| fs::symlink_metadata(t).is_ok()).collect();
        if !present.is_empty() { helper("return", p, &present)?; }
    }
    // профиль — как был (без isolated: дальше всё от владельца), аккаунты и реестр — тоже
    let cur_projects = profile::get(p).projects;
    let prof_file = data_dir().join("profiles").join(format!("{p}.json"));
    match man["before"]["profile"].as_str() {
        Some(t) => fs::write(&prof_file, t).map_err(|e| e.to_string())?,
        None => { let _ = fs::remove_file(&prof_file); }
    }
    for (n, t) in man["before"]["accounts"].as_object().into_iter().flatten() {
        if let Some(t) = t.as_str() { let _ = fs::write(profile::accounts_dir().join(format!("{n}.json")), t); }
    }
    for (n, d) in man["before"]["ws"].as_object().into_iter().flatten() {
        if let (Some(mut w), Some(d)) = (crate::reg::load(n), d.as_str()) { w.dir = d.into(); crate::reg::save(&w); }
    }
    // файлы — назад (ссылку на старом месте убираем, только если она наша)
    let mut left = Vec::new();
    for m in moves.iter().rev() {
        if fs::symlink_metadata(&m.to).is_err() { continue; } // не доехало
        if fs::read_link(&m.from).is_ok_and(|t| t == m.to) { let _ = fs::remove_file(&m.from); }
        if fs::symlink_metadata(&m.from).is_ok() { left.push(format!("{} — на старом месте что-то есть, оставил в {}", tilde(&m.from), m.to.display())); continue; }
        if let Err(e) = fs::rename(&m.to, &m.from) { left.push(format!("{}: {e}", m.to.display())); }
    }
    let back = pairs(&moves, true);
    for (d, a, b) in man["hist"].as_array().into_iter().flatten().filter_map(|x| Some((x[0].as_str()?, x[1].as_str()?, x[2].as_str()?))) {
        let d = map(&back, Path::new(d)).unwrap_or_else(|| PathBuf::from(d));
        let _ = fs::rename(d.join(b), d.join(a));
    }
    let (accs, _, jsons) = acc_dirs(&moves, true);
    relink(&accs, &back);
    for f in &jsons { rekey(f, &back); }
    for m in moves.iter().filter(|m| m.to.ends_with(".ssh") || m.to.ends_with(".ssh/config")) {
        retext(&if m.to.ends_with(".ssh") { m.from.join("config") } else { m.from.clone() }, &back);
    }
    let repos: Vec<(PathBuf, Vec<PathBuf>)> = man["repos"].as_array().into_iter().flatten()
        .map(|r| (r["main"].as_str().unwrap_or("").into(), r["wts"].as_array().into_iter().flatten().filter_map(|w| w.as_str().map(PathBuf::from)).collect())).collect();
    repair(&repos, &[]);
    // glab и общая история, которых до переноса не было (их создал nest уже у агента) — тоже назад
    if p != profile::DEFAULT {
        let pd = data_dir().join("profiles").join(p);
        for n in ["glab", "claude-history", "codex-history"] {
            let src = base.join(".nest").join(n);
            if src.is_dir() && fs::symlink_metadata(pd.join(n)).is_err() {
                let _ = fs::create_dir_all(&pd);
                if let Err(e) = fs::rename(&src, pd.join(n)) { left.push(format!("{}: {e}", src.display())); }
            }
        }
    }
    for a in profile::accounts().into_iter().filter(|a| a.profile == p) {
        if let Err(e) = profile::share_history(&a) { left.push(e); } // ссылки истории — на прежнее место
    }
    for f in paths(man, "copies") { let _ = fs::remove_file(f); }
    let _ = fs::remove_file(base.join(".nest/gitconfig")); // gitconfig агента (его писал nest)
    for d in mkdirs.iter().rev() {
        let _ = fs::remove_dir(d.join("glab")); // пустая — создана nest, не входом
        if fs::remove_dir(d).is_err() && d.exists() { left.push(format!("{} — не пустая (новое после переноса), оставил", d.display())); }
    }
    // git профиля — от владельца: includeIf на старую папку проектов
    if let Err(e) = profile::sync_git(p) { left.push(format!("git профиля: {e}")); }
    if cur_projects != profile::get(p).projects { profile::unset_include(&cur_projects); }
    let _ = fs::rename(manifest(p), manifest(p).with_extension(format!("undone-{}.json", crate::util::now())));
    for l in &left { eprintln!("внимание: {l}"); }
    if left.is_empty() { Ok(()) } else { Err(format!("вернул не всё ({} шт.) — см. выше", left.len())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_paths() {
        let mv = vec![(PathBuf::from("/h/d/p"), PathBuf::from("/home/ag-x/p")), (PathBuf::from("/h/d/p/sub"), PathBuf::from("/home/ag-x/s"))];
        assert_eq!(map(&mv, Path::new("/h/d/p")), Some(PathBuf::from("/home/ag-x/p"))); // без «/» в конце
        assert_eq!(map(&mv, Path::new("/h/d/p/a/b")), Some(PathBuf::from("/home/ag-x/p/a/b")));
        assert_eq!(map(&mv, Path::new("/h/d/p/sub/x")), Some(PathBuf::from("/home/ag-x/s/x"))); // самый длинный
        assert_eq!(map(&mv, Path::new("/h/d/pp")), None); // по компонентам, не по буквам
        assert_eq!(esc(Path::new("/home/d/a.wt/x_y")), "-home-d-a-wt-x-y");
    }

    #[test]
    fn tops_direct_children() {
        let b = Path::new("/home/ag-x");
        let m = vec![Move { from: "/a".into(), to: b.join(".nest/accounts/n"), what: String::new(), secret: true },
                     Move { from: "/b".into(), to: b.join("projects"), what: String::new(), secret: false }];
        assert_eq!(tops(b, &m, &[b.join(".nest")]), vec![b.join(".nest"), b.join("projects")]);
    }
}
