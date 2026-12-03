// Рабочие пространства: создать (в папке или в новом git worktree), открыть окно, закрыть.
use crate::reg::{self, Ws};
use crate::tmux;
use crate::util::{expand, fire, now};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

/// Имя пойдёт в tmux и в имя ветки: буквы, цифры, «-», «_».
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= 40
        && name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

fn git(dir: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Отдельная копия репозитория для задачи: <repo>.wt/<имя> на ветке nest/<имя>.
fn worktree(dir: &str, name: &str) -> Result<String, String> {
    let root = git(dir, &["rev-parse", "--show-toplevel"]).map_err(|_| format!("{dir} — не git-репозиторий"))?;
    let path = format!("{root}.wt/{name}");
    if std::path::Path::new(&path).exists() {
        return Ok(path); // уже есть — продолжаем в нём
    }
    let branch = format!("nest/{name}");
    let has_branch = git(&root, &["rev-parse", "--verify", "--quiet", &branch]).is_ok();
    if has_branch {
        git(&root, &["worktree", "add", &path, &branch])?;
    } else {
        git(&root, &["worktree", "add", "-b", &branch, &path])?;
    }
    Ok(path)
}

/// Строка для sh в одинарных кавычках.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Создать пространство: tmux-сессия, в ней Claude Code через ccs (лимит памяти),
/// после выхода из claude остаётся обычный bash в той же папке.
pub fn create(name: &str, dir: &str, use_worktree: bool, prompt: &str) -> Result<String, String> {
    if !valid_name(name) {
        return Err("имя: буквы, цифры, «-» и «_», до 40 символов".into());
    }
    if tmux::exists(name) || reg::load(name).is_some() {
        return Err(format!("пространство «{name}» уже есть"));
    }
    let dir = expand(dir.trim()).to_string_lossy().into_owned();
    if !std::path::Path::new(&dir).is_dir() {
        return Err(format!("нет папки {dir}"));
    }
    let dir = if use_worktree { worktree(&dir, name)? } else { dir };
    let mut cmd = String::from("ccs");
    if !prompt.trim().is_empty() {
        cmd.push(' ');
        cmd.push_str(&sh_quote(prompt.trim()));
    }
    cmd.push_str("; exec bash");
    tmux::new_session(name, &dir, &cmd)?;
    reg::save(&Ws { name: name.into(), dir: dir.clone(), created: now(), session: String::new(),
                    task: prompt.trim().into(), touched: now() });
    Ok(dir)
}

/// Поднять спящее пространство: та же папка, тот же разговор (claude --resume <id>).
/// Если разговор неизвестен (агент так и не ответил) — новый.
pub fn wake(name: &str) -> Result<(), String> {
    if tmux::exists(name) {
        return Ok(());
    }
    let w = reg::load(name).ok_or(format!("нет пространства «{name}»"))?;
    if running_elsewhere(&w.session) {
        return Err(format!("«{name}» сейчас открыт в обычном терминале — закрой его там, потом Enter"));
    }
    if !std::path::Path::new(&w.dir).is_dir() {
        return Err(format!("папки {} больше нет", w.dir));
    }
    let safe = w.session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let cmd = if !w.session.is_empty() && safe {
        // большая история грузится заметно долго — сразу сказать, что происходит
        format!("printf '\\n  Поднимаю разговор «%s»… большая история загружается несколько секунд.\\n' {}; \
                 ccs --resume {}; exec bash", sh_quote(name), w.session)
    } else {
        "ccs; exec bash".to_string()
    };
    tmux::new_session(name, &w.dir, &cmd)
}

/// Взять под nest агента из обычного терминала: записать его разговор в реестр.
/// Пока он открыт в терминале, nest его не трогает; когда терминал закроют (или после
/// перезагрузки), пространство «спит» и Enter продолжит тот же разговор уже в nest.
pub fn adopt(a: &crate::state::Agent) -> Result<String, String> {
    if let Some(w) = reg::all().into_iter().find(|w| w.session == a.session) {
        return Ok(w.name); // уже взят
    }
    let base: String = a.name().chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    let base = if base.is_empty() { "agent".to_string() } else { base.chars().take(32).collect() };
    let mut name = base.clone();
    let mut i = 2;
    while tmux::exists(&name) || reg::load(&name).is_some() {
        name = format!("{base}-{i}");
        i += 1;
    }
    reg::save(&Ws { name: name.clone(), dir: a.cwd.clone(), created: now(), session: a.session.clone(),
                    task: a.task.clone(), touched: now() });
    Ok(name)
}

/// Жив ли агент этого разговора где-то ещё (в обычном терминале).
pub fn running_elsewhere(session: &str) -> bool {
    !session.is_empty() && crate::state::all().iter().any(|a| a.session == session && a.ws.is_none())
}

/// Усыпить: агент и tmux-сессия закрываются (память свободна), пространство остаётся в списке.
pub fn sleep(name: &str) {
    tmux::kill(name);
}

/// Удалить из списка совсем. Папка и worktree на диске остаются.
pub fn forget(name: &str) {
    tmux::kill(name);
    reg::remove(name);
}

/// Показать окно пространства: если уже открыто — перейти к нему, иначе открыть терминал.
pub fn open(name: &str) {
    if !tmux::exists(name) {
        if let Err(e) = wake(name) {
            fire("notify-send", &["-a", "nest", "nest", &e]);
            return;
        }
    }
    let crit = format!("[class=\"^nest-ws$\" title=\"^nest: {name}$\"] focus");
    let focused = Command::new("i3-msg").arg("-q").arg(&crit)
        .stdout(Stdio::null()).stderr(Stdio::null()) // «No window matches» не сыпать в экран nest
        .status().map(|s| s.success()).unwrap_or(false);
    if focused {
        return;
    }
    let title = format!("nest: {name}");
    let mut args: Vec<String> = vec!["-f".into(), "alacritty".into(), "--class".into(), "nest-ws".into(),
        "--title".into(), title, "-e".into()];
    args.extend(tmux::attach_argv(name));
    // Своя группа процессов с первой же секунды. Экран nest закрывается сразу после Enter, его
    // терминал при этом шлёт SIGHUP своей группе — и успевал убить только что запущенный
    // `setsid`, пока тот не отцепился («Enter — и ничего»). Из своей группы сигнал не долетает.
    let _ = Command::new("setsid").args(&args)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .process_group(0)
        .spawn();
}
