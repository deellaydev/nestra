// Расписание ботов — всё, что знает про systemd-таймеры (nest-bot-<бот>-<n>.timer/.service), в одном месте.
// Разбор «будни 09:00» → OnCalendar остаётся в bots::calendar; сюда приходит уже OnCalendar.
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::util::home;

/// Имя юнита (без .timer/.service) задачи n бота.
pub fn unit_name(bot: &str, n: u32) -> String {
    format!("{}-bot-{bot}-{n}", crate::util::NAME)
}

/// Начало имён всех юнитов бота (для поиска таймеров в units_dir).
pub fn unit_prefix(bot: &str) -> String {
    format!("{}-bot-{bot}-", crate::util::NAME)
}

pub fn units_dir() -> PathBuf {
    home().join(".config/systemd/user")
}

fn systemctl(args: &[&str]) {
    let _ = Command::new("systemctl").arg("--user").args(args).output();
}

/// OnCalendar проверяет systemd: так ошибка видна сразу, а не в молчащем таймере.
pub fn check_calendar(spec: &str) -> bool {
    Command::new("systemd-analyze").args(["calendar", spec]).output()
        .map(|o| o.status.success()).unwrap_or(false)
}

/// Таймер и служба задачи n (OnCalendar = spec).
pub fn install(bot: &str, n: u32, spec: &str) -> Result<(), String> {
    let unit = unit_name(bot, n);
    let _ = fs::create_dir_all(units_dir());
    let exe = crate::util::nest_bin();
    fs::write(units_dir().join(format!("{unit}.service")), format!(
"# nest: задача {n} бота «{bot}» ({spec}). Убрать: nest bot off {bot} {n}
[Unit]
Description=nest: бот {bot}, задача {n}

[Service]
Type=oneshot
ExecStart={exe} run {bot} {n}
TimeoutStartSec=30min
MemoryHigh=2G
MemoryMax=2400M
")).map_err(|e| e.to_string())?;
    fs::write(units_dir().join(format!("{unit}.timer")), format!(
"[Unit]
Description=nest: бот {bot}, задача {n} — {spec}

[Timer]
OnCalendar={spec}
Persistent=true

[Install]
WantedBy=timers.target
")).map_err(|e| e.to_string())?;
    systemctl(&["daemon-reload"]);
    systemctl(&["enable", "--now", &format!("{unit}.timer")]);
    Ok(())
}

pub fn remove(bot: &str, n: u32) {
    let unit = unit_name(bot, n);
    systemctl(&["disable", "--now", &format!("{unit}.timer")]);
    let _ = fs::remove_file(units_dir().join(format!("{unit}.timer")));
    let _ = fs::remove_file(units_dir().join(format!("{unit}.service")));
    systemctl(&["daemon-reload"]);
}

/// Запустить задачу сейчас службой systemd (как по таймеру, с лимитом памяти); false — службы нет.
pub fn run_now(bot: &str, n: u32) -> bool {
    let unit = format!("{}.service", unit_name(bot, n));
    if !units_dir().join(&unit).is_file() { return false; }
    crate::util::fire("systemctl", &["--user", "start", "--no-block", &unit]);
    true
}

/// Когда следующий запуск джоб бота (unix-время; нет таймера или он не запланирован — нет записи):
/// один вызов systemctl на все таймеры бота.
pub fn next_runs(bot: &str, ns: &[u32]) -> HashMap<u32, u64> {
    if ns.is_empty() { return HashMap::new(); }
    let units: Vec<String> = ns.iter().map(|n| format!("{}.timer", unit_name(bot, *n))).collect();
    let out = Command::new("systemctl").args(["--user", "show", "--timestamp=unix", "-p", "Id,NextElapseUSecRealtime"])
        .args(&units).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    parse_next(bot, &text)
}

fn parse_next(bot: &str, text: &str) -> HashMap<u32, u64> {
    let mut m = HashMap::new();
    let pre = unit_prefix(bot);
    for block in text.split("\n\n") {
        let get = |k: &str| block.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("");
        let n = get("Id=").strip_prefix(pre.as_str()).and_then(|x| x.strip_suffix(".timer")).and_then(|x| x.parse::<u32>().ok());
        let t = get("NextElapseUSecRealtime=").trim_start_matches('@').parse::<u64>().ok();
        if let (Some(n), Some(t)) = (n, t) { m.insert(n, t); }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_next() {
        assert_eq!(unit_name("DelyOS", 2), format!("{}-bot-DelyOS-2", crate::util::NAME));
        let t = "Id=nest-bot-b-1.timer\nNextElapseUSecRealtime=@1796410800\n\nId=nest-bot-b-2.timer\nNextElapseUSecRealtime=\n"
            .replace("nest-", &format!("{}-", crate::util::NAME));
        let m = parse_next("b", &t);
        assert_eq!(m.get(&1), Some(&1796410800));
        assert_eq!(m.get(&2), None);
    }
}
