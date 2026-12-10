// Бот следит за своими агентами. Агент бота — полноценное пространство nest, заведённое `nest new`
// из сессии бота (в реестре parent = имя бота). Когда у него меняется статус (готово / ждёт /
// закрылся / упал), nest сообщает боту одной строкой «[nest] воркер <имя>: …».
// Печатать в окно бота (tmux send + Enter) можно ТОЛЬКО когда окно закрыто — к tmux-сессии бота
// не подключён ни один клиент: иначе владелец, может быть, как раз набирает боту сообщение, и его
// недописанный текст ушёл бы вместе с нашей строкой (так и случилось на живом боте).
//   окно закрыто, бот жив и не ждёт тебя — прямо в окно (вместе со всем, что накопилось);
//   окно открыто — запись в ~/.local/share/nest/pending/<бот>.txt и обычное уведомление владельцу;
//     запись бот получит вместе со СЛЕДУЮЩИМ сообщением владельца: хук UserPromptSubmit отдаёт её
//     как additionalContext (у Claude и у Codex формат одинаковый — hookSpecificOutput);
//   бот спит (или его агент закрыт) — запись + строка в «Нужно тебе» от имени бота;
//   бот сам ждёт разрешения/ответа — только запись: Enter в окне сейчас ответил бы на ЕГО вопрос.
// Накопленное отдаёт и хук бота, когда он свободен (SessionStart/Stop), — но тоже только при
// закрытом окне.
// Только смена статуса, не каждое событие хука: зовут из hook.rs при before != after.
use crate::util::NAME;
use crate::reg;
use crate::state::{self, St};
use crate::util::{clip, data_dir};
use std::fs;
use std::path::PathBuf;

const INBOX_TASK: &str = "агенты";

fn pending(bot: &str) -> PathBuf {
    data_dir().join("pending").join(format!("{bot}.txt"))
}

/// Бот-хозяин пространства (если он ещё есть).
pub fn parent_of(ws: &str) -> Option<String> {
    let p = reg::load(ws)?.parent;
    (!p.is_empty() && reg::load(&p).map(|b| b.bot).unwrap_or(false)).then_some(p)
}

/// Есть ли незабранное для пространства (строки воркеров, nest send при открытом окне).
pub fn has_pending(ws: &str) -> bool {
    fs::metadata(pending(ws)).map(|m| m.len() > 0).unwrap_or(false)
}

/// Сообщить боту-хозяину пространства ws, что с ним случилось.
pub fn report(ws: &str, what: &str) {
    if let Some(bot) = parent_of(ws) {
        event(ws, what);
        // what — фраза nest; текст агента в ней — только через util::quote (describe)
        let prof = reg::load(ws).map(|w| w.profile_name()).unwrap_or_default();
        tell(&bot, &format!("[{NAME}] воркер {ws} (профиль {prof}): {}", clip(what, 300)));
    }
}

/// Последнее событие воркера — панели бота (side.rs): живого агента уже нет, а «упал» или
/// «закрылся» видно только отсюда.
pub fn event(ws: &str, what: &str) {
    if parent_of(ws).is_none() { return; }
    let p = crate::util::state_dir().join("events").join(ws);
    let _ = fs::create_dir_all(p.parent().unwrap());
    let _ = fs::write(p, format!("{}\t{}", crate::util::now(), what.replace('\n', " ")));
}

pub fn tell(bot: &str, line: &str) {
    let agent = state::all().into_iter().find(|a| a.ws.as_deref() == Some(bot));
    match agent {
        Some(a) if crate::pty::alive(bot) => {
            keep(bot, line);
            if crate::pty::attached(bot) {
                // окно открыто — не печатаем (владелец может набирать текст); отдаст хук
                // UserPromptSubmit со следующим сообщением владельца
                crate::util::notify(&crate::util::Note { title: &format!("{bot}: от воркера"), body: &format!("{line}\nбот узнает со следующим твоим сообщением"),
                    urg: Some(crate::util::Urg::Normal), icon: Some("utilities-terminal"), tag: None });
            } else if a.state != St::Waiting {
                flush(bot); // окно закрыто и бот не ждёт тебя — можно печатать
            }
            // ждёт тебя — подождёт и сообщение
        }
        _ => {
            keep(bot, line);
            crate::inbox::append(bot, INBOX_TASK, line);
            crate::hook::bar_refresh();
        }
    }
}

/// Отложить строку для пространства: агент получит её с UserPromptSubmit или flush.
pub fn keep(bot: &str, line: &str) {
    let p = pending(bot);
    let _ = fs::create_dir_all(p.parent().unwrap());
    let mut t = fs::read_to_string(&p).unwrap_or_default();
    t.push_str(line);
    t.push('\n');
    let _ = fs::write(p, t);
}

/// Накопленное одной строкой — перевод строки в поле ввода агента означал бы «отправить» посреди текста.
fn joined(t: &str) -> Option<String> {
    let lines: Vec<&str> = t.lines().filter(|l| !l.trim().is_empty()).collect();
    match lines.len() {
        0 => None,
        1 => Some(lines[0].to_string()),
        _ => Some(format!("[{NAME}] пока тебя не было: {}",
            lines.iter().map(|l| l.trim_start_matches(&format!("[{NAME}] "))).collect::<Vec<_>>().join(" · "))),
    }
}

/// Из хука бота, когда он свободен (SessionStart после пробуждения, Stop), и из tell: напечатать
/// накопленное в окно — только если к сессии не подключён ни один клиент (окно закрыто).
pub fn flush(bot: &str) {
    let p = pending(bot);
    if !p.is_file() || !crate::pty::alive(bot) || crate::pty::attached(bot) {
        return; // окно открыто — отдаст UserPromptSubmit вместе с сообщением владельца
    }
    let Ok(t) = fs::read_to_string(&p) else { return };
    let _ = fs::remove_file(&p);
    if let Some(msg) = joined(&t) {
        crate::pty::send(bot, &msg);
    }
}

/// Из хука UserPromptSubmit бота: забрать накопленное, чтобы отдать агенту как additionalContext
/// вместе с сообщением владельца (None — ничего не накопилось).
pub fn take(bot: &str) -> Option<String> {
    let p = pending(bot);
    let t = fs::read_to_string(&p).ok()?;
    let _ = fs::remove_file(&p);
    joined(&t)
}

/// Подпись к смене статуса агента (None — об этом боту не сообщаем: «работает», «свободен»).
pub fn describe(ws: &str, st: St, msg: &str) -> Option<String> {
    match st {
        St::Done => Some(format!("готово — ответ: {NAME} last {ws}")),
        St::Waiting => Some(format!("ждёт тебя — текст агента: {}", crate::util::quote(msg, 100))),
        _ => None,
    }
}

/// Последнее событие воркера бота: (когда, что) — «упал (…)», «закрылся», «усыплён…», «готово…».
pub fn last_event(ws: &str) -> Option<(u64, String)> {
    let t = fs::read_to_string(crate::util::state_dir().join("events").join(ws)).ok()?;
    let (ts, what) = t.split_once('\t')?;
    Some((ts.parse().ok()?, what.to_string()))
}
