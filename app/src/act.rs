// Действия окна: новый воркер, сообщение, сон, удалить, вопрос агента. Логика — библиотека nest и команды nestra.
use nest::agents::Kind;
use nest::{profile, pty, reg, ws};
use serde_json::Value;

/// Есть ли программа в PATH.
fn in_path(prog: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
}

/// Новый воркер в своём worktree (`<repo>.wt/<имя>`, как `nestra new … --wt`). Ошибка — до того, как что-то создано.
pub fn new_worker(name: &str, dir: &str, task: &str, agent: &str) -> Result<String, String> {
    let kind = match agent { "claude" => Kind::Claude, "codex" => Kind::Codex, _ => return Err("агент: claude или codex".into()) };
    if !ws::valid_name(name) { return Err("имя: буквы, цифры, «-» и «_», до 40 символов".into()); }
    let bin = kind.proc_name().unwrap_or(agent);
    if !in_path(bin) {
        let what = if kind == Kind::Claude { "Claude Code" } else { "Codex" };
        return Err(format!("не найден {bin}: установи {what}"));
    }
    let d = nest::util::expand(dir.trim());
    let git = std::process::Command::new("git").arg("-C").arg(&d).args(["rev-parse", "--git-dir"])
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    if !git.is_ok_and(|s| s.success()) { return Err(format!("{}: не git-репозиторий — выбери папку с репозиторием", d.display())); }
    ws::create(name, &d.to_string_lossy(), true, task, &kind, &profile::current(), "", "", "")?;
    Ok(name.to_string())
}

/// Напечатать агенту и нажать Enter (как `nestra send`, но и при открытом терминале окна: пишет владелец, из окна).
pub fn send(name: &str, text: &str) -> Result<(), String> {
    if text.trim().is_empty() { return Err("пустое сообщение".into()); }
    if reg::load(name).is_none() { return Err(format!("нет агента «{name}»")); }
    if !pty::alive(name) { return Err("агент спит: разбуди".into()); }
    reg::asked(name);
    pty::send(name, text);
    Ok(())
}

/// `nestra <args…>` → JSON из stdout (dialog, answer печатают JSON при любом исходе).
fn cli_json(args: &[&str]) -> Result<Value, String> {
    let o = std::process::Command::new(nest::util::nest_bin()).args(args).output().map_err(|e| format!("nestra: {e}"))?;
    serde_json::from_slice(&o.stdout).map_err(|_| String::from_utf8_lossy(&o.stderr).trim().to_string())
}

/// Вопрос агента сейчас на экране: {dialog: {text, options: [{n, label}], …}, fp, can_answer} или null.
pub fn dialog(name: &str) -> Result<Value, String> {
    let v = cli_json(&["dialog", name, "--json"])?;
    if let Some(e) = v["error"].as_str() { return Err(e.into()); }
    Ok(if v["dialog"].is_null() { Value::Null } else { v })
}

pub fn answer(name: &str, fp: &str, n: u32) -> Result<(), String> {
    let v = cli_json(&["answer", name, fp, &n.to_string(), "--from", "Nestra"])?;
    if v["ok"] == true { Ok(()) } else { Err(v["error"].as_str().unwrap_or("не получилось").into()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::tests::sandbox;

    /// Папка для PATH: только git и подставной агент (настоящий claude из /usr/bin сюда не попадает).
    fn bin(t: &std::path::Path, agent: Option<&str>) -> std::path::PathBuf {
        let d = t.join("bin");
        std::fs::create_dir_all(&d).unwrap();
        std::os::unix::fs::symlink("/usr/bin/git", d.join("git")).unwrap();
        if let Some(a) = agent {
            let p = d.join(a);
            std::fs::write(&p, "#!/bin/sh\nexec cat\n").unwrap();
            std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
        d
    }

    fn with_path<T>(dirs: &[&std::path::Path], f: impl FnOnce() -> T) -> T {
        let old = std::env::var_os("PATH");
        std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
        let r = f();
        if let Some(o) = old { std::env::set_var("PATH", o); }
        r
    }

    #[test]
    fn new_worker_validates() {
        let s = sandbox();
        let t = &s.dir;
        let bin = bin(t, Some("claude"));
        let plain = t.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        with_path(&[&bin], || {
            let e = new_worker("плохое имя!", plain.to_str().unwrap(), "", "claude").unwrap_err();
            assert!(e.contains("имя"), "{e}");
            let e = new_worker("w1", plain.to_str().unwrap(), "", "claude").unwrap_err();
            assert!(e.contains("не git-репозиторий"), "{e}");
            let e = new_worker("w1", plain.to_str().unwrap(), "", "vim").unwrap_err();
            assert!(e.contains("claude или codex"), "{e}");
        });
        assert!(reg::load("w1").is_none(), "ничего не создано");
        assert!(!t.join("plain.wt").exists());
    }

    #[test]
    fn no_agent_binary() {
        let s = sandbox();
        let t = &s.dir;
        let repo = t.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&repo).status().unwrap().success());
        let bin = bin(t, None);
        let e = with_path(&[&bin], || new_worker("w2", repo.to_str().unwrap(), "задача", "claude")).unwrap_err();
        assert_eq!(e, "не найден claude: установи Claude Code");
        assert!(reg::load("w2").is_none());
    }

    #[test]
    fn send_to_sleeping() {
        let _s = sandbox();
        let d = nest::util::data_dir().join("workspaces");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("zz.json"), r#"{"name":"zz","dir":"/tmp","agent":"claude"}"#).unwrap();
        assert_eq!(send("zz", "привет").unwrap_err(), "агент спит: разбуди");
        assert!(send("нет", "x").unwrap_err().contains("нет агента"));
    }
}
