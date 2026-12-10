// Автосон: простаивающий агент держит память зря (Claude ~450 МБ + его MCP). `nest autosleep` (таймер
// nest-autosleep.timer, раз в 5 мин) усыпляет пространство, как nest sleep: агент и tmux-сессия
// закрываются, разговор продолжается по Enter (wake). Усыпляем, только если ВСЁ сразу:
//   агент «готово»/«свободен» дольше порога (since из файла состояния) и поручений за это время не было
//   (reg.asked); окно не открыто; не ждёт тебя и не работает (вопрос потерялся бы); нет незабранного
//   pending (watch.rs); у бота нет воркеров, которые работают или ждут тебя — их итог он должен получить
//   живым. Спящему боту итоги воркеров и так уходят в pending + «Нужно тебе»: при пробуждении их отдаёт
//   хук (SessionStart → flush при закрытом окне, иначе UserPromptSubmit).
// Без опроса агентов: только файлы состояния; tmux зовём лишь для кандидатов.
// Порог — `nest config sleep-after 30m` (~/.config/nest/config; 0 — выключено, по умолчанию 30m).
// Своя команда (cmd:…) файлов состояния не пишет — её не усыпляем (сервер/наблюдатель «тих», но нужен).
use crate::util::NAME;
use crate::reg;
use crate::state::{self, St};
use crate::util::now;
use std::fs;

const DEFAULT: u64 = 30 * 60;

fn conf_file() -> std::path::PathBuf {
    crate::rules::conf_dir().join("config")
}

pub fn get(key: &str) -> Option<String> {
    fs::read_to_string(conf_file()).ok()?.lines()
        .find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_string()))
}

/// Записать ключ в ~/.config/nest/config (пусто — убрать строку).
pub fn set(key: &str, val: &str) -> Result<(), String> {
    let f = conf_file();
    let mut lines: Vec<String> = fs::read_to_string(&f).unwrap_or_default().lines()
        .filter(|l| l.split_once('=').map(|(k, _)| k.trim()) != Some(key)).map(str::to_string).collect();
    if !val.is_empty() { lines.push(format!("{key} = {val}")); }
    let _ = fs::create_dir_all(f.parent().unwrap());
    fs::write(&f, lines.join("\n") + "\n").map_err(|e| e.to_string())
}

/// «30m», «1h», «90s», «45» (минуты), «0»/«off» → секунды.
fn parse(v: &str) -> Option<u64> {
    let v = v.trim();
    if v == "off" { return Some(0); }
    let (n, mul) = match v.char_indices().last()? {
        (i, 's') => (&v[..i], 1),
        (i, 'm') => (&v[..i], 60),
        (i, 'h') => (&v[..i], 3600),
        _ => (v, 60),
    };
    n.trim().parse::<u64>().ok().map(|n| n * mul)
}

/// Порог простоя в секундах; 0 — автосон выключен.
pub fn after() -> u64 {
    get("sleep-after").and_then(|v| parse(&v)).unwrap_or(DEFAULT)
}

fn human(s: u64) -> String {
    match s {
        0 => "выключено".into(),
        s if s % 3600 == 0 => format!("{}h", s / 3600),
        s if s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// Предел памяти окна Nestra (nestra-app): `<МБ>` (не меньше 200) или `off` → None (по умолчанию — выключено).
pub fn parse_app_memory(v: &str) -> Result<Option<u64>, String> {
    match v.trim() {
        "off" => Ok(None),
        n => match n.parse::<u64>() {
            Ok(mb) if (200..=1_000_000).contains(&mb) => Ok(Some(mb)),
            _ => Err("app-memory — мегабайты окна Nestra (не меньше 200, например 600) или off".into()),
        },
    }
}

/// Предел памяти окна из настройки; нет или непонятно — None.
pub fn app_memory() -> Option<u64> {
    get("app-memory").and_then(|v| parse_app_memory(&v).ok().flatten())
}

/// nest config [sleep-after [значение]]
pub fn config_cli(args: &[&str]) -> i32 {
    match args {
        [] | ["sleep-after"] => { println!("sleep-after = {}", human(after())); 0 }
        ["sleep-after", v] => {
            let Some(s) = parse(v) else { eprintln!("{NAME}: sleep-after — 30m, 1h, 90s, 0 (выкл)"); return 2 };
            if let Err(e) = set("sleep-after", &human(s).replace("выключено", "0")) { eprintln!("{NAME}: {e}"); return 1; }
            println!("sleep-after = {}", human(s));
            0
        }
        // телефон (mobile.rs): чей логин Tailscale пускать и имя машины в tailnet; auto — из tailscale status
        [k @ ("mobile-login" | "mobile-host")] => { println!("{k} = {}", get(k).unwrap_or_else(|| "auto".into())); 0 }
        [k @ ("mobile-login" | "mobile-host"), v] => {
            if v.is_empty() || v.contains(|c: char| c.is_whitespace() || c.is_control() || c == '=') {
                eprintln!("{NAME}: {k} — одно слово (или auto)"); return 2;
            }
            if let Err(e) = set(k, if *v == "auto" { "" } else { v }) { eprintln!("{NAME}: {e}"); return 1; }
            println!("{k} = {v}");
            0
        }
        // окно авто-сжатия разговора (agents::compact_for): ботам и остальным
        [k @ ("compact-bot" | "compact-worker")] => {
            let n = crate::agents::compact_for(*k == "compact-bot");
            println!("{k} = {}", if n == 0 { "off (стандарт агента)".into() } else { n.to_string() });
            0
        }
        [k @ ("compact-bot" | "compact-worker"), v] => {
            let Some(n) = crate::agents::parse_compact(v) else { eprintln!("{NAME}: {k} — токены ≥ 100000 (200000, 200k) или off"); return 2 };
            let val = if n == 0 { "off".to_string() } else { n.to_string() };
            if let Err(e) = set(k, &val) { eprintln!("{NAME}: {e}"); return 1; }
            println!("{k} = {val} (со следующего запуска или пробуждения агента)");
            0
        }
        // ночная уборка памяти ботов (bots::tidy_all): порог в символах MEMORY.md
        ["memory-tidy"] => { let n = crate::bots::tidy_limit(); println!("memory-tidy = {}", if n == 0 { "off".into() } else { n.to_string() }); 0 }
        ["memory-tidy", v] => {
            let Some(n) = crate::bots::parse_tidy(v) else { eprintln!("{NAME}: memory-tidy — символы MEMORY.md (4000, 4k) или off"); return 2 };
            let val = if n == 0 { "off".to_string() } else { n.to_string() };
            if let Err(e) = set("memory-tidy", &val) { eprintln!("{NAME}: {e}"); return 1; }
            println!("memory-tidy = {val}");
            0
        }
        // упавший CI и замечания к MR — сразу воркеру (ci.rs)
        ["ci-feedback"] => { println!("ci-feedback = {}", if crate::ci::enabled() { "on" } else { "off" }); 0 }
        ["ci-feedback", v @ ("on" | "off")] => {
            if let Err(e) = set("ci-feedback", if *v == "on" { "" } else { "off" }) { eprintln!("{NAME}: {e}"); return 1; }
            crate::ci::kick(); // on — снова следить (off таймер остановит сам)
            println!("ci-feedback = {v}");
            0
        }
        // где живут новые воркеры (pty.rs): holder — свой держатель (holder.rs, переживает tmux и обновление nest), tmux — как раньше
        ["pty"] => { println!("pty = {}", if crate::pty::holder_on() { "holder" } else { "tmux" }); 0 }
        ["pty", v @ ("holder" | "tmux")] => {
            if let Err(e) = set("pty", if *v == "holder" { "holder" } else { "" }) { eprintln!("{NAME}: {e}"); return 1; }
            println!("pty = {v} (для новых и разбуженных воркеров; боты — в tmux)");
            0
        }
        // предел памяти окна Nestra (nestra-app перезапускает себя в scope systemd с MemoryMax); по умолчанию выключено
        #[cfg(not(feature = "delyos"))] // окно — только у сборки для людей; DelyOS выводит прежнее
        ["app-memory"] => { println!("app-memory = {}", app_memory().map(|m| m.to_string()).unwrap_or_else(|| "off".into())); 0 }
        #[cfg(not(feature = "delyos"))]
        ["app-memory", v] => {
            let mb = match parse_app_memory(v) { Ok(m) => m, Err(e) => { eprintln!("{NAME}: {e}"); return 2; } };
            let val = mb.map(|m| m.to_string()).unwrap_or_default();
            if let Err(e) = set("app-memory", &val) { eprintln!("{NAME}: {e}"); return 1; }
            println!("app-memory = {} (со следующего запуска окна)", if val.is_empty() { "off" } else { &val });
            0
        }
        // кто запускает задачи по расписанию (sched.rs): таймеры systemd или служба nest serve (nestd.rs)
        ["scheduler"] => { println!("scheduler = {}", crate::sched::mode_name(crate::sched::mode())); 0 }
        ["scheduler", v @ ("systemd" | "nestd")] => {
            let to = if *v == "nestd" { crate::sched::Mode::Nestd } else { crate::sched::Mode::Systemd };
            let bad = if to == crate::sched::Mode::Nestd { crate::sched::not_understood() } else { vec![] };
            if !bad.is_empty() {
                eprintln!("{}: nestd не понимает расписание — поправь (bot off + bot every) и повтори:\n  {}", crate::util::NAME, bad.join("\n  "));
                return 1;
            }
            if let Err(e) = set("scheduler", v) { eprintln!("{}: {e}", crate::util::NAME); return 1; }
            for l in crate::sched::switch(to) { println!("{l}"); }
            println!("scheduler = {v}");
            0
        }
        _ => { eprintln!("{NAME} config [sleep-after <30m|1h|0>] · [mobile-login|mobile-host <значение|auto>] · [compact-bot|compact-worker <200k|off>] · [memory-tidy <4000|off>] · [ci-feedback on|off] · [pty holder|tmux] · [scheduler systemd|nestd]{}",
            if cfg!(feature = "delyos") { "" } else { " · [app-memory <МБ>|off]" }); 2 }
    }
}

/// Почему пространство не усыпить (None — можно). agents — живые агенты из state::all().
fn blocked(w: &reg::Ws, agents: &[state::Agent], limit: u64, t: u64) -> Option<String> {
    let mine: Vec<_> = agents.iter().filter(|a| a.ws.as_deref() == Some(w.name.as_str())).collect();
    if mine.is_empty() { return Some("нет агента".into()); }
    if let Some(a) = mine.iter().find(|a| !matches!(a.state, St::Done | St::Idle)) {
        return Some(format!("агент {}", a.state.label()));
    }
    let last = mine.iter().map(|a| a.since).max().unwrap_or(0).max(w.asked);
    if t.saturating_sub(last) < limit { return Some("простой меньше порога".into()); }
    if crate::watch::has_pending(&w.name) { return Some("есть незабранное для агента".into()); }
    let busy: Vec<_> = reg::all().into_iter().filter(|x| x.parent == w.name)
        .filter(|x| agents.iter().any(|a| a.ws.as_deref() == Some(x.name.as_str()) && matches!(a.state, St::Working | St::Waiting)))
        .map(|x| x.name).collect();
    if !busy.is_empty() { return Some(format!("воркеры заняты: {}", busy.join(", "))); }
    // tmux и держатели — только для прошедших проверки по файлам
    if !crate::pty::alive(&w.name) { return Some("уже спит".into()); }
    if crate::pty::attached(&w.name) { return Some("окно открыто".into()); }
    None
}

/// nest autosleep [--now] [--dry-run]. --now — без порога простоя (game-mode full, игровой набор):
/// усыпить всех «готово»/«свободен» сразу; остальные проверки blocked() — те же.
pub fn cli(args: &[&str]) -> i32 {
    let dry = args.iter().any(|a| matches!(*a, "--dry-run" | "-n"));
    let now_ = args.contains(&"--now");
    if args.iter().any(|a| !matches!(*a, "--dry-run" | "-n" | "--now")) { eprintln!("{NAME} autosleep [--now] [--dry-run]"); return 2; }
    let limit = if now_ { 1 } else { after() };
    if limit == 0 { if dry { println!("автосон выключен ({NAME} config sleep-after 30m)"); } return 0; }
    let agents = state::all();
    let t = now();
    // кандидаты — по файлам состояния: пространства, где хоть один агент готово/свободен дольше порога
    let mut names: Vec<String> = agents.iter()
        .filter(|a| matches!(a.state, St::Done | St::Idle) && t.saturating_sub(a.since) >= limit)
        .filter_map(|a| a.ws.clone()).collect();
    names.sort();
    names.dedup();
    let mut slept = Vec::new();
    for name in names {
        let Some(w) = reg::load(&name) else { continue };
        match blocked(&w, &agents, limit, t) {
            Some(why) => if dry { println!("  {name:<20} — не трогаю: {why}") },
            None if dry => println!("  {name:<20} — усыпил бы"),
            None => {
                crate::ws::sleep_quiet(&name);
                crate::util::log("autosleep.log", &format!("{name}\tусыплён: простой {}+", human(limit)));
                slept.push(name);
            }
        }
    }
    if !slept.is_empty() {
        let msg = if now_ { format!("усыпил: {}", slept.join(", ")) }
            else { format!("усыпил: {} (простой {}+ мин)", slept.join(", "), limit / 60) };
        crate::util::notify(&crate::util::Note { title: NAME, body: &msg, urg: Some(crate::util::Urg::Low), icon: Some("utilities-terminal"), tag: None });
        crate::hook::bar_refresh();
        println!("{msg}");
    }
    0
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse() {
        assert_eq!(super::parse("30m"), Some(1800));
        assert_eq!(super::parse("1h"), Some(3600));
        assert_eq!(super::parse("90s"), Some(90));
        assert_eq!(super::parse("45"), Some(2700));
        assert_eq!(super::parse("0"), Some(0));
        assert_eq!(super::parse("off"), Some(0));
        assert_eq!(super::parse("x"), None);
        assert_eq!(super::human(1800), "30m");
    }

    #[test]
    fn app_memory_value() {
        assert_eq!(super::parse_app_memory("512"), Ok(Some(512)));
        assert_eq!(super::parse_app_memory(" 1500 "), Ok(Some(1500)));
        assert_eq!(super::parse_app_memory("off"), Ok(None));
        for bad in ["", "мусор", "512M", "-1", "100", "99999999999999999999"] {
            assert!(super::parse_app_memory(bad).is_err(), "«{bad}» принят");
        }
    }
}
