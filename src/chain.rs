// Продолжения разговора Claude под новым id.
// `/background` (и повторный --resume разговора, уже ушедшего в фон) переносит разговор в фоновый воркер
// демона Claude (~/.claude/daemon.log: «bg spawned <id> (slash)»): новая сессия — копия старой (fork),
// а в КОНЕЦ старого транскрипта Claude пишет строку
//   {"type":"continued-in","sessionId":"<старый>","continuedInSessionId":"<новый>"}
// Воркер — потомок демона, не tmux: NEST_WS у него нет (или чужой — от того, кто запустил демон), и
// его события раньше в реестр не попадали — после перезагрузки nest поднимал старый id (4 декабря:
// бот DelyOS потерял полтора часа разговора). Как и сам Claude, считаем продолжением только
// continued-in, после которого в старом файле больше не было сообщений (иначе разговор шёл и там).
// Только метаданные: строки с сообщениями не разбираем, читаем хвост файла.
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Сколько хвоста читать: continued-in пишется последним, дальше — несколько служебных строк.
const TAIL: u64 = 256 * 1024;
const HOPS: usize = 8;

/// Каталог истории папки: <аккаунт>/projects/<путь, где всё кроме букв и цифр → «-»>.
pub fn project_dir(conf: &Path, dir: &str) -> PathBuf {
    let key: String = dir.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    conf.join("projects").join(key)
}

fn file(proj: &Path, id: &str) -> PathBuf {
    proj.join(format!("{id}.jsonl"))
}

/// Куда ушёл разговор из этого транскрипта: continued-in без сообщений после него.
pub fn continued_in(path: &Path) -> Option<String> {
    if !crate::iso::may_read(path) { return None; } // транскрипт в доме агента — только если и по ссылкам там
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // первая строка обрезана
    }
    // хвост — не больше 256 КБ, разобрать каждую строку дёшево
    for l in lines.iter().rev() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else { continue };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("continued-in") => {
                return v.get("continuedInSessionId").and_then(|t| t.as_str())
                    .filter(|s| valid(s)).map(str::to_string);
            }
            // после ухода в фон разговор продолжался здесь же
            Some("user") | Some("assistant") => return None,
            _ => {}
        }
    }
    None
}

fn valid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Цепочка продолжений от id (сам id первым), пока файл продолжения существует.
pub fn chain(proj: &Path, id: &str) -> Vec<String> {
    let mut out = vec![id.to_string()];
    let mut cur = id.to_string();
    for _ in 0..HOPS {
        let Some(next) = continued_in(&file(proj, &cur)) else { break };
        if out.contains(&next) || !file(proj, &next).is_file() { break; }
        out.push(next.clone());
        cur = next;
    }
    out
}

/// Самое свежее продолжение разговора id в каталоге истории proj (или сам id).
pub fn latest(proj: &Path, id: &str) -> String {
    chain(proj, id).pop().unwrap_or_else(|| id.to_string())
}

/// Хук фонового воркера: чьё это продолжение — пространство, чей разговор (по цепочке) ушёл в session.
/// transcript — transcript_path из события (его каталог — каталог истории папки).
pub fn owner(transcript: &str, session: &str) -> Option<String> {
    let proj = Path::new(transcript).parent()?;
    crate::reg::all().into_iter()
        .filter(|w| !w.session.is_empty() && w.session != session)
        .filter(|w| crate::agents::Kind::parse(&w.agent) == crate::agents::Kind::Claude)
        .find(|w| chain(proj, &w.session).iter().skip(1).any(|s| s == session))
        .map(|w| w.name)
}

/// Время изменения транскрипта (секунды) или None.
pub fn mtime(path: &Path) -> Option<u64> {
    if !crate::iso::may_read(path) { return None; }
    fs::metadata(path).ok()?.modified().ok()?
        .duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// Не откатывать реестр: новый id old→new принимаем, если транскрипт new не старше транскрипта old
/// (оба в одном каталоге истории). Нет файла — принимаем: у свежего /clear его может ещё не быть,
/// а старые разговоры, на которые можно откатиться, файл имеют всегда.
/// Пример отката: событие со старым id от процесса, который остался жив, когда разговор ушёл дальше.
pub fn newer_or_same(transcript_new: &str, old: &str) -> bool {
    let p = Path::new(transcript_new);
    let (Some(proj), Some(new)) = (p.parent(), p.file_stem().and_then(|s| s.to_str())) else { return true };
    if chain(proj, old).iter().skip(1).any(|s| s == new) {
        return true; // new — продолжение old
    }
    if chain(proj, new).iter().skip(1).any(|s| s == old) {
        return false; // old уже продолжен (в фоне) — new его предок, это откат
    }
    let (Some(tn), Some(to)) = (mtime(p), mtime(&file(proj, old))) else { return true };
    tn + 2 >= to
}
