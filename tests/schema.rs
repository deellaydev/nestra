// Версия данных на уровне бинарника: данные новее программы — хук молчит (код 0), пишущая команда — код 3.
// Песочница: свои HOME и XDG_* во временной папке, свой сокет tmux (NEST_TMUX), NEST_BIN — эта сборка.
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Обычная сборка DelyOS от пользователя агента (ag-*) уходит в клиентский режим — к настоящей службе владельца.
fn client_mode() -> bool {
    #[cfg(all(feature = "delyos", not(feature = "sandbox")))]
    if nest::iso::client_profile().is_some() {
        eprintln!("пропуск: пользователь агента, сборка без sandbox ушла бы к службе владельца (cargo test --features sandbox)");
        return true;
    }
    false
}

/// Песочница с данными версии SCHEMA+1; (папка, папка данных).
fn sandbox(name: &str) -> (PathBuf, PathBuf) {
    let t = std::env::temp_dir().join(format!("nest-schema-bin-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&t);
    let data = t.join("share").join(nest::util::NAME);
    fs::create_dir_all(data.join("workspaces")).unwrap();
    fs::write(data.join("workspaces/x.json"), r#"{"name":"x","dir":"/var/tmp"}"#).unwrap();
    fs::write(data.join("version"), format!("{}\n", nest::schema::SCHEMA + 1)).unwrap();
    fs::create_dir_all(t.join("run")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(t.join("run"), fs::Permissions::from_mode(0o700)).unwrap();
    (t, data)
}

fn nest(t: &Path, args: &[&str], stdin: &str) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nestra"));
    c.args(args).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", t)
        .env("XDG_DATA_HOME", t.join("share")).env("XDG_STATE_HOME", t.join("state")).env("XDG_CONFIG_HOME", t.join("config"))
        .env("XDG_CACHE_HOME", t.join("cache")).env("XDG_RUNTIME_DIR", t.join("run"))
        .env("NEST_TMUX", format!("nestschema{}", std::process::id())).env("NEST_BIN", env!("CARGO_BIN_EXE_nestra"))
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut ch = c.spawn().unwrap();
    let _ = ch.stdin.take().unwrap().write_all(stdin.as_bytes());
    ch.wait_with_output().unwrap()
}

fn snap(d: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut m = BTreeMap::new();
    for e in fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { m.insert(p.clone(), vec![]); m.extend(snap(&p)); } else { m.insert(p.clone(), fs::read(&p).unwrap()); }
    }
    m
}

#[test]
fn hook_quiet_on_too_new() {
    if client_mode() { return; }
    let (t, data) = sandbox("hook");
    let before = snap(&data);
    let o = nest(&t, &["hook", "claude"], r#"{"session_id":"s1","hook_event_name":"SessionStart","cwd":"/var/tmp"}"#);
    assert_eq!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty() && o.stderr.is_empty(), "{o:?}");
    assert_eq!(snap(&data), before);
    assert!(!t.join("state").join(nest::util::NAME).join("agents").exists(), "хук не записал состояние");
    let _ = fs::remove_dir_all(&t);
}

#[test]
fn writing_command_refuses_on_too_new() {
    if client_mode() { return; }
    let (t, data) = sandbox("ls");
    let before = snap(&data);
    let o = nest(&t, &["ls"], "");
    assert_eq!(o.status.code(), Some(3), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("обнови nest"), "{err}");
    assert!(o.stdout.is_empty());
    assert_eq!(snap(&data), before, "ничего не записано");
    let _ = fs::remove_dir_all(&t);
}
