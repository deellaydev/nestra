// iso без DelyOS (сборка без --features delyos, «для людей»): пользователей ag-* и службы нет — те же
// сигнатуры, что у iso.rs, с его поведением для владельца без изолированных профилей: обычные файлы и Command.
use crate::util::NAME;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct User { pub name: String, pub uid: u32, pub gid: u32, pub home: PathBuf }

/// Пользователей ag-* нет.
pub fn user(_name: &str) -> Option<User> { None }

/// Настоящий путь: ссылки раскрыты у самой длинной существующей части, остальное — как есть (как iso::real).
pub fn real(path: &Path) -> PathBuf {
    let (mut cur, mut tail) = (path.to_path_buf(), Vec::new());
    loop {
        if let Ok(mut r) = std::fs::canonicalize(&cur) {
            r.extend(tail.iter().rev());
            return r;
        }
        match (cur.file_name().map(|f| f.to_os_string()), cur.parent().map(Path::to_path_buf)) {
            (Some(f), Some(par)) => { tail.push(f); cur = par; }
            _ => return path.components().collect(),
        }
    }
}

pub fn under_agent(_path: &Path) -> bool { false }
pub fn owner_of(_path: &Path) -> Option<String> { None }
/// Службы нет — команды от неё тоже.
pub fn forced() -> Option<String> { None }
pub fn may_read(_path: &Path) -> bool { true }
pub fn own_path(s: String) -> String { s }
pub fn reader_of(_path: &Path) -> Option<String> { None }
pub fn shown(_profile: &str) -> bool { true }
pub fn any() -> bool { false }

pub fn command(_at: &Path, prog: &str, env: &[(String, String)]) -> Command {
    let mut c = Command::new(prog);
    c.envs(env.iter().cloned());
    c
}

pub fn command_of(_profile: &str, prog: &str, env: &[(String, String)]) -> Command {
    command(Path::new("/"), prog, env)
}

/// sh -c script с аргументами, stdin — data.
pub fn sh(_at: &Path, script: &str, args: &[&Path], data: Option<&[u8]>) -> std::io::Result<Vec<u8>> {
    let mut c = Command::new("sh");
    c.args(["-c", script, "sh"]).args(args);
    c.stdin(if data.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut ch = c.spawn()?;
    if let (Some(d), Some(mut i)) = (data, ch.stdin.take()) { i.write_all(d)?; }
    let o = ch.wait_with_output()?;
    if o.status.success() { return Ok(o.stdout); }
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    let kind = if err.contains("No such file") { std::io::ErrorKind::NotFound } else { std::io::ErrorKind::Other };
    Err(std::io::Error::new(kind, err))
}

pub fn mkdir(d: &Path) -> std::io::Result<()> { std::fs::create_dir_all(d) }

pub fn append(f: &Path, data: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new().create(true).append(true).open(f)?.write_all(data.as_bytes())
}

pub fn write(f: &Path, data: impl AsRef<[u8]>) -> std::io::Result<()> { std::fs::write(f, data) }
pub fn read(f: &Path) -> std::io::Result<String> { std::fs::read_to_string(f) }

/// Первые max байт.
pub fn read_untrusted(f: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    let mut b = Vec::new();
    std::fs::File::open(f)?.take(max).read_to_end(&mut b)?;
    Ok(b)
}

/// Последние max байт.
pub fn read_tail(f: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    let mut h = std::fs::File::open(f)?;
    let len = h.metadata()?.len();
    h.seek(SeekFrom::Start(len.saturating_sub(max)))?;
    let mut b = Vec::new();
    h.take(max).read_to_end(&mut b)?;
    Ok(b)
}

/// Текст (битый UTF-8 — заменой).
pub fn read_text(f: &Path, max: u64) -> Option<String> {
    read_untrusted(f, max).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

pub fn remove(f: &Path) -> std::io::Result<()> { std::fs::remove_file(f) }
pub fn symlink(target: &Path, link: &Path) -> std::io::Result<()> { std::os::unix::fs::symlink(target, link) }

/// Изолированных профилей нет — команда панели как есть.
pub fn wrap(_name: &str, _dir: &str, _cmd: &str, _env: &[(String, String)]) -> Result<Option<String>, String> { Ok(None) }
pub fn agents_under(_panes: &[u32]) -> Vec<(String, u32)> { vec![] }
pub fn hangup(_list: &[(String, u32)]) {}

/// `nest git …` — обычный git.
pub fn git_cli(args: &[&str]) -> i32 {
    match Command::new("git").args(args).status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => { eprintln!("{NAME} git: {e}"); 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_files() {
        let d = std::env::temp_dir().join(format!("nest-isoplain-{}", std::process::id()));
        mkdir(&d).unwrap();
        let f = d.join("a.txt");
        write(&f, "0123456789").unwrap();
        assert_eq!(read(&f).unwrap(), "0123456789");
        assert_eq!(read_tail(&f, 3).unwrap(), b"789");
        assert_eq!(read_tail(&f, 100).unwrap(), b"0123456789");
        assert_eq!(read_untrusted(&f, 4).unwrap(), b"0123");
        assert_eq!(read_text(&f, 2).as_deref(), Some("01"));
        append(&f, "ab").unwrap();
        assert_eq!(read(&f).unwrap(), "0123456789ab");
        assert_eq!(sh(&d, "cat \"$1\"", &[&f], None).unwrap(), b"0123456789ab");
        assert!(owner_of(&f).is_none() && !under_agent(&f) && may_read(&f) && !any());
        remove(&f).unwrap();
        assert!(read(&f).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
