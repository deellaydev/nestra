// Расписание ботов — переключатель: режим systemd — таймеры (nest-bot-<бот>-<n>.timer/.service), режим nestd — задача
// это только файл jobs/<n>.txt, запускает её служба `nest serve` (nestd.rs), время считает cal.rs.
// Разбор «будни 09:00» → OnCalendar остаётся в bots::calendar; сюда приходит уже OnCalendar.
use crate::util::NAME;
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Systemd,
    Nestd,
}

/// Режим по умолчанию: DelyOS — таймеры systemd (как было), сборка для людей — nestd.
const DEFAULT: Mode = if cfg!(feature = "delyos") { Mode::Systemd } else { Mode::Nestd };

/// `nest config scheduler systemd|nestd`, иначе по умолчанию.
pub fn mode() -> Mode {
    match crate::autosleep::get("scheduler").as_deref() {
        Some("systemd") => Mode::Systemd,
        Some("nestd") => Mode::Nestd,
        _ => DEFAULT,
    }
}

pub fn mode_name(m: Mode) -> &'static str {
    if m == Mode::Nestd { "nestd" } else { "systemd" }
}

pub fn units_dir() -> PathBuf {
    home().join(".config/systemd/user")
}

fn systemctl(args: &[&str]) {
    let _ = Command::new("systemctl").arg("--user").args(args).output();
}

/// OnCalendar проверяет systemd (nestd — cal.rs): так ошибка видна сразу, а не в молчащем таймере.
pub fn check_calendar(spec: &str) -> bool {
    if mode() == Mode::Nestd { return crate::cal::parse(spec).is_ok(); }
    Command::new("systemd-analyze").args(["calendar", spec]).output()
        .map(|o| o.status.success()).unwrap_or(false)
}

/// Таймер и служба задачи n (OnCalendar = spec). nestd — ничего: задача — это файл jobs/<n>.txt.
pub fn install(bot: &str, n: u32, spec: &str) -> Result<(), String> {
    if mode() == Mode::Nestd { return Ok(()); }
    timer_install(bot, n, spec)
}

fn timer_install(bot: &str, n: u32, spec: &str) -> Result<(), String> {
    let unit = unit_name(bot, n);
    let _ = fs::create_dir_all(units_dir());
    let exe = crate::util::nest_bin();
    fs::write(units_dir().join(format!("{unit}.service")), format!(
"# {NAME}: задача {n} бота «{bot}» ({spec}). Убрать: {NAME} bot off {bot} {n}
[Unit]
Description={NAME}: бот {bot}, задача {n}

[Service]
Type=oneshot
ExecStart={exe} run {bot} {n}
TimeoutStartSec=30min
MemoryHigh=2G
MemoryMax=2400M
")).map_err(|e| e.to_string())?;
    fs::write(units_dir().join(format!("{unit}.timer")), format!(
"[Unit]
Description={NAME}: бот {bot}, задача {n} — {spec}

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
    if mode() == Mode::Systemd { timer_remove(bot, n); }
}

fn timer_remove(bot: &str, n: u32) {
    let unit = unit_name(bot, n);
    systemctl(&["disable", "--now", &format!("{unit}.timer")]);
    // отметка Persistent=true: иначе таймер, поставленный снова (назад в режим systemd), сразу догонит то,
    // что за это время уже запускала nest serve
    systemctl(&["clean", "--what=state", &format!("{unit}.timer")]);
    let _ = fs::remove_file(units_dir().join(format!("{unit}.timer")));
    let _ = fs::remove_file(units_dir().join(format!("{unit}.service")));
    systemctl(&["daemon-reload"]);
}

/// Запустить задачу сейчас так же, как по расписанию: службой таймера (systemd) или просьбой nest serve (nestd).
/// Ни службы таймера, ни nest serve — `nest run` отдельным процессом. Err — служба отказала (задача уже идёт).
pub fn run_now(bot: &str, n: u32) -> Result<(), String> {
    let unit = format!("{}.service", unit_name(bot, n));
    match mode() {
        Mode::Systemd if units_dir().join(&unit).is_file() => {
            crate::util::fire("systemctl", &["--user", "start", "--no-block", &unit]);
            return Ok(());
        }
        Mode::Nestd if crate::nestd::alive() => return crate::nestd::run_now(bot, n),
        _ => {}
    }
    let exe = crate::util::nest_bin();
    Command::new("setsid").args([exe.as_str(), "run", bot, &n.to_string()])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Когда следующий запуск джоб бота (unix-время; нет таймера или он не запланирован — нет записи):
/// один вызов systemctl на все таймеры бота.
pub fn next_runs(bot: &str, ns: &[u32]) -> HashMap<u32, u64> {
    if ns.is_empty() { return HashMap::new(); }
    if mode() == Mode::Nestd {
        let (now, tz) = (jiff::Timestamp::now(), jiff::tz::TimeZone::system());
        return crate::bots::jobs(bot).into_iter().filter(|(n, _, _)| ns.contains(n))
            .filter_map(|(n, spec, _)| Some((n, crate::cal::next(&crate::cal::parse(&spec).ok()?, now, &tz)?.as_second() as u64)))
            .collect();
    }
    let units: Vec<String> = ns.iter().map(|n| format!("{}.timer", unit_name(bot, *n))).collect();
    let out = Command::new("systemctl").args(["--user", "show", "--timestamp=unix", "-p", "Id,NextElapseUSecRealtime"])
        .args(&units).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    parse_next(bot, &text)
}

/// Задачи, расписание которых понял бы systemd, но не nestd (cal.rs): переходить на nestd с ними нельзя — потерялись бы.
pub fn not_understood() -> Vec<String> {
    crate::reg::all().into_iter().filter(|w| w.bot)
        .flat_map(|w| crate::bots::jobs(&w.name).into_iter().filter(|(_, s, _)| crate::cal::parse(s).is_err())
            .map(move |(n, s, _)| format!("бот {}, задача {n}: «{s}»", w.name)))
        .collect()
}

const SVC_TIMERS: [&str; 4] = ["gc", "autosleep", "ci", "memtidy"];

fn serve_unit() -> String {
    format!("{}-serve.service", crate::util::NAME)
}

fn ok_systemctl(args: &[&str]) -> bool {
    Command::new("systemctl").arg("--user").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .status().is_ok_and(|s| s.success())
}

/// `nest config scheduler …` (режим уже записан): привести юниты к режиму `to`. Возвращает, что сделано.
/// nestd — таймеры задач ботов сняты (файлы задач остаются), служебные таймеры замаскированы, автозапуск nest serve;
/// systemd — всё обратно. Трогает только юниты со своим именем (util::NAME): nest и nestra друг друга не видят.
pub fn switch(to: Mode) -> Vec<String> {
    let name = crate::util::NAME;
    let mut out = vec![];
    let systemd = crate::nestd::under_systemd();
    match to {
        Mode::Nestd => {
            // записи прошлого периода nestd: за время таймеров они устарели — не догонять то, что те уже запускали
            let _ = fs::remove_file(crate::nestd::last_path());
            let pre = format!("{name}-bot-");
            for e in fs::read_dir(units_dir()).into_iter().flatten().flatten() {
                let f = e.file_name().to_string_lossy().into_owned();
                let Some((bot, n)) = f.strip_prefix(&pre).and_then(|r| r.strip_suffix(".timer")).and_then(|r| r.rsplit_once('-')) else { continue };
                let Ok(n) = n.parse::<u32>() else { continue };
                timer_remove(bot, n);
                out.push(format!("таймер снят: бот {bot}, задача {n} (задача остаётся — её запускает {name} serve)"));
            }
            for t in SVC_TIMERS {
                let unit = format!("{name}-{t}.timer");
                if ok_systemctl(&["cat", &unit]) {
                    systemctl(&["stop", &unit]);
                    systemctl(&["clean", "--what=state", &unit]);
                    systemctl(&["mask", &unit]);
                    out.push(format!("{unit} замаскирован"));
                }
            }
            if systemd {
                let _ = fs::create_dir_all(units_dir());
                let unit = serve_unit();
                let text = format!(
"# {name}: служба расписания ({NAME} config scheduler nestd). Откат: {name} config scheduler systemd
[Unit]
Description={name} serve: задачи ботов и служебные по расписанию

[Service]
ExecStart={} serve
Restart=on-failure
# 2 — уже работает другая копия (запущена из {name}): не перезапускать
RestartPreventExitStatus=2

[Install]
WantedBy=default.target
", crate::util::nest_bin());
                match fs::write(units_dir().join(&unit), text) {
                    Ok(()) => {
                        systemctl(&["daemon-reload"]);
                        systemctl(&["enable", "--now", &unit]);
                        out.push(format!("{unit} включён (автозапуск при входе)"));
                    }
                    Err(e) => out.push(format!("{unit} не записан: {e}")),
                }
            } else {
                crate::nestd::ensure();
                out.push(format!("автозапуска нет: {name} serve запускается из {name}"));
            }
        }
        Mode::Systemd => {
            let unit = serve_unit();
            if units_dir().join(&unit).is_file() {
                systemctl(&["disable", "--now", &unit]);
                out.push(format!("{unit} выключен"));
            }
            for t in SVC_TIMERS {
                let unit = format!("{name}-{t}.timer");
                systemctl(&["unmask", &unit]);
                if ok_systemctl(&["cat", &unit]) {
                    systemctl(&["start", &unit]);
                    out.push(format!("{unit} снова работает"));
                }
            }
            for w in crate::reg::all().into_iter().filter(|w| w.bot) {
                out.extend(crate::bots::sync_timers(&w.name));
            }
        }
    }
    out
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
