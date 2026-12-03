// Бот следит за своими агентами. Агент бота — полноценное пространство nest, заведённое `nest new`
// из сессии бота (в реестре parent = имя бота). Когда у него меняется статус (готово / ждёт /
// закрылся / упал), nest сообщает боту одной строкой «[nest] воркер <имя>: …»:
//   бот жив и не ждёт тебя — прямо в его окно (tmux send; если он занят, Claude/Codex поставят
//     сообщение в очередь);
//   бот спит (или его агент закрыт) — запись в ~/.local/share/nest/pending/<бот>.txt (её отдаст
//     хук бота при его следующем SessionStart/Stop) и строка в «Нужно тебе» от имени бота;
//   бот сам ждёт разрешения/ответа — только запись: Enter в окне сейчас ответил бы на ЕГО вопрос
//     (а разрешение по умолчанию — «да»), так что в окно не печатаем.
// Только смена статуса, не каждое событие хука: зовут из hook.rs при before != after.
use crate::reg;
use crate::state::{self, St};
use crate::tmux;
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

/// Сообщить боту-хозяину пространства ws, что с ним случилось.
pub fn report(ws: &str, what: &str) {
    if let Some(bot) = parent_of(ws) {
        tell(&bot, &format!("[nest] воркер {ws}: {}", clip(what, 160)));
    }
}

fn tell(bot: &str, line: &str) {
    let agent = state::all().into_iter().find(|a| a.ws.as_deref() == Some(bot));
    match agent {
        Some(a) if tmux::exists(bot) && a.state != St::Waiting => tmux::send(bot, line),
        Some(_) => keep(bot, line), // ждёт тебя — подождёт и сообщение
        None => {
            keep(bot, line);
            crate::inbox::append(bot, INBOX_TASK, line);
            crate::hook::bar_refresh();
        }
    }
}

fn keep(bot: &str, line: &str) {
    let p = pending(bot);
    let _ = fs::create_dir_all(p.parent().unwrap());
    let mut t = fs::read_to_string(&p).unwrap_or_default();
    t.push_str(line);
    t.push('\n');
    let _ = fs::write(p, t);
}

/// Из хука бота, когда он свободен (SessionStart после пробуждения, Stop): отдать накопленное
/// одной строкой — перевод строки в поле ввода агента означал бы «отправить» посреди текста.
pub fn flush(bot: &str) {
    let p = pending(bot);
    let Ok(t) = fs::read_to_string(&p) else { return };
    let _ = fs::remove_file(&p);
    let lines: Vec<&str> = t.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() || !tmux::exists(bot) {
        return;
    }
    let msg = if lines.len() == 1 { lines[0].to_string() } else {
        format!("[nest] пока тебя не было: {}", lines.iter().map(|l| l.trim_start_matches("[nest] ")).collect::<Vec<_>>().join(" · "))
    };
    tmux::send(bot, &msg);
}

/// Подпись к смене статуса агента (None — об этом боту не сообщаем: «работает», «свободен»).
pub fn describe(ws: &str, st: St, msg: &str) -> Option<String> {
    match st {
        St::Done => Some(format!("готово — ответ: nest last {ws}")),
        St::Waiting => Some(format!("ждёт тебя — {}", clip(msg, 100))),
        _ => None,
    }
}
