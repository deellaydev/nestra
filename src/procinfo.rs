// Чтения /proc (Linux) в одном месте: общие модули nest берут сведения о процессах только отсюда.
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

/// Имя процесса (/proc/<pid>/comm без перевода строки).
pub fn comm(pid: u32) -> Option<String> {
    let c = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(c.trim_end_matches('\n').to_string())
}

/// Родитель процесса — из /proc/<pid>/stat: поля после «(comm)»: state ppid …
pub fn ppid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1)).and_then(|s| s.parse().ok())
}

/// Время загрузки системы (btime из /proc/stat).
pub fn boot_time() -> Option<u64> {
    std::fs::read_to_string("/proc/stat").ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("btime ").and_then(|v| v.trim().parse().ok())))
}

/// Номера всех процессов.
pub fn pids() -> Vec<u32> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten()
        .filter_map(|e| e.file_name().to_string_lossy().parse().ok()).collect()
}

/// Рабочая папка процесса.
pub fn cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// uid самого процесса (без libc: владелец /proc/self).
pub fn self_uid() -> Option<u32> {
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

/// uid владельца TCP-сокета по /proc/net/tcp: local и rem в виде «АДРЕС:ПОРТ» (hex, как в файле).
pub fn tcp_uid(local: &str, rem: &str) -> Option<u32> {
    std::fs::read_to_string("/proc/net/tcp").ok()?.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 7 && f[1] == local && f[2] == rem).then(|| f[7].parse().ok()).flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_info() {
        let me = std::process::id();
        assert!(comm(me).is_some_and(|c| !c.is_empty() && !c.ends_with('\n')));
        assert!(ppid(me).is_some_and(|p| p > 0));
        assert!(boot_time().is_some_and(|t| t > 1_600_000_000));
        assert_eq!(comm(u32::MAX), None);
        assert!(pids().contains(&me));
        assert!(cwd(me).is_some());
        assert!(self_uid().is_some());
    }
}
