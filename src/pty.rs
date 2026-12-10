// Операции с агентом пространства — одна точка: у пространства есть живой держатель (holder.rs) — к нему,
// иначе — в tmux, как раньше. Держатель включает `nest config pty holder` (по умолчанию tmux — поведение прежнее);
// боты всегда в tmux (их окно — три панели side.rs). У агента в держателе tmux-сессия — только вид: одна панель
// с `nest attach <ws>` (ensure_view), поэтому боковые панели, вставка картинок и окна работают как раньше.
use crate::holder;
use crate::tmux::{self, Session};

/// Есть ли держатель: сначала файл сокета (дёшево, обычно его нет), потом ответ.
fn held(ws: &str) -> bool {
    crate::holdproto::sock_path(ws).exists() && holder::alive(ws)
}

/// Держатель включён настройкой.
pub fn holder_on() -> bool {
    crate::autosleep::get("pty").as_deref() == Some("holder")
}

pub fn alive(ws: &str) -> bool {
    held(ws) || tmux::exists(ws)
}

/// Окно открыто: к tmux-сессии (виду) подключён клиент или к держателю — `nest attach` помимо панели вида
/// (она сама клиент держателя, пока вид существует, — её не считаем: иначе «окно открыто» было бы всегда).
pub fn attached(ws: &str) -> bool {
    tmux::attached(ws) || (held(ws) && holder::status(ws).is_some_and(|s| s.clients > tmux::exists(ws) as u32))
}

/// Сессии tmux и держатели; одно имя — одна запись (у держателя — его папка, время запуска, активность).
pub fn list() -> Vec<Session> {
    let mut out = tmux::sessions();
    for ws in holder::list() {
        let Some(st) = holder::status(&ws) else { continue };
        let view = out.iter().position(|s| s.name == ws);
        let attached = st.clients > view.is_some() as u32 || view.is_some_and(|i| out[i].attached); // см. attached()
        let s = Session { name: ws, path: st.dir, created: st.started, attached, activity: st.activity };
        match view {
            Some(i) => out[i] = s,
            None => out.push(s),
        }
    }
    out
}

/// Запустить агента: держатель (настройка pty holder, не бот) или tmux-сессия.
pub fn spawn(ws: &str, dir: &str, cmd: &str, env: &[(String, String)], bot: bool) -> Result<(), String> {
    // переменная пространства другой сборки, унаследованная от запустившего (агент nest вызвал `nestra new`), —
    // у агента пустая: иначе хук своей сборки его пропустит, а хук другой — запишет в чужое пространство
    let env = &[env, &[(crate::util::FOREIGN_WS_VAR.to_string(), String::new())]].concat();
    if bot || !holder_on() {
        return tmux::new_session(ws, dir, cmd, env);
    }
    // изолированный профиль — агент от имени ag-<профиль> (iso.rs), как в tmux::new_session
    let cmd = crate::iso::wrap(ws, dir, cmd, env)?.unwrap_or_else(|| cmd.to_string());
    holder::spawn(ws, dir, &cmd, env)
}

/// У агента в держателе нет tmux-сессии (новый воркер, tmux-сервер убит) — создать вид: одна панель с `nest attach`.
pub fn ensure_view(ws: &str) -> Result<(), String> {
    if tmux::exists(ws) || !held(ws) {
        return Ok(());
    }
    let dir = holder::status(ws).map(|s| s.dir).filter(|d| std::path::Path::new(d).is_dir()).unwrap_or_else(|| "/".into());
    let q = crate::agents::sh_quote;
    tmux::new_session(ws, &dir, &format!("exec {} attach {}", q(&crate::util::nest_bin()), q(ws)), &[])
}

/// Закрыть агента. У держателя агенты ag-* ищутся до его выхода (их SIGHUP шлём от их имени, iso::hangup).
pub fn kill(ws: &str) {
    if held(ws) {
        let ag = match holder::status(ws) {
            Some(s) if crate::iso::any() => crate::iso::agents_under(&[s.pid]),
            _ => vec![],
        };
        holder::kill(ws);
        crate::iso::hangup(&ag);
    }
    if tmux::exists(ws) {
        tmux::kill(ws);
    }
}

/// Видимая часть окна агента (без цветов).
pub fn screen(ws: &str) -> String {
    if held(ws) {
        return holder::screen(ws).unwrap_or_default();
    }
    tmux::capture(ws)
}

/// Напечатать текст и нажать Enter (отдельно: одним куском Claude принял бы Enter за часть вставки).
pub fn send(ws: &str, text: &str) {
    if held(ws) {
        // в PTY агента — без управляющих символов и переводов строки (как tmux::send; аудит 2, Н1)
        let _ = holder::input(ws, crate::util::safe_text(text, false).as_bytes());
        let _ = holder::input(ws, b"\r");
        return;
    }
    tmux::send(ws, text)
}

/// Нажать клавишу (имя — как у tmux). Держателю — только из списка key_bytes.
pub fn key(ws: &str, key: &str) -> Result<(), String> {
    keys(ws, &[key])
}

/// Несколько клавиш подряд (телефон, api.rs): одним send-keys / одним вводом держателю.
pub fn keys(ws: &str, keys: &[&str]) -> Result<(), String> {
    if held(ws) {
        let b = keys.iter().map(|k| key_bytes(k).ok_or_else(|| format!("клавиша «{}» не из списка", crate::util::clip(k, 20))))
            .collect::<Result<String, String>>()?;
        return holder::input(ws, b.as_bytes());
    }
    let pane = tmux::agent_pane(ws);
    let mut a = vec!["send-keys", "-t", &pane];
    a.extend_from_slice(keys);
    tmux::run(&a).map(|_| ()).ok_or_else(|| "tmux не нажал клавишу".into())
}

/// Напечатать текст без Enter.
pub fn type_text(ws: &str, text: &str) -> Result<(), String> {
    let t = crate::util::safe_text(text, false);
    if held(ws) {
        return holder::input(ws, t.as_bytes());
    }
    tmux::run(&["send-keys", "-t", &tmux::agent_pane(ws), "-l", &t]).map(|_| ()).ok_or_else(|| "tmux не принял текст".into())
}

/// Экран для телефона (api.rs): текст (ansi — с цветами SGR, как capture-pane -e) и размер окна.
pub fn screen_sized(ws: &str, ansi: bool) -> Result<(String, u32, u32), String> {
    if held(ws) {
        // shortcut: у держателя экран без цветов (ansi не поддержан) — добавить кадр ScreenAnsi, если телефону понадобится
        let st = holder::status(ws).ok_or("держатель не ответил")?;
        return Ok((holder::screen(ws).unwrap_or_default(), st.cols as u32, st.rows as u32));
    }
    let pane = tmux::agent_pane(ws);
    let mut a = vec!["capture-pane", "-p", "-t", &pane];
    if ansi { a.insert(2, "-e"); }
    let text = tmux::run(&a).ok_or("tmux не отдал экран")?;
    let size = tmux::run(&["display", "-p", "-t", &pane, "#{pane_width} #{pane_height}"]).unwrap_or_default();
    let mut it = size.split_whitespace().map(|x| x.parse::<u32>().unwrap_or(0));
    Ok((text, it.next().unwrap_or(0), it.next().unwrap_or(0)))
}

/// Программа на переднем плане окна агента (bash — агент закрылся, осталась оболочка).
pub fn fg(ws: &str) -> String {
    if held(ws) {
        return holder::status(ws).map(|s| s.fg).unwrap_or_default();
    }
    tmux::run(&["display-message", "-p", "-t", &tmux::agent_pane(ws), "#{pane_current_command}"])
        .map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Байты клавиши по имени tmux; прочие имена держатель не принимает.
fn key_bytes(key: &str) -> Option<String> {
    let s = match key {
        "Enter" => "\r",
        "Escape" => "\x1b",
        "Up" => "\x1b[A",
        "Down" => "\x1b[B",
        "Right" => "\x1b[C",
        "Left" => "\x1b[D",
        "Tab" => "\t",
        "BTab" => "\x1b[Z",
        "BSpace" => "\x7f",
        "Space" => " ",
        "C-c" => "\x03",
        "C-v" => "\x16",
        "PageUp" => "\x1b[5~", // есть в клавишах телефона (api.rs KEYS)
        k if k.len() == 1 && k.bytes().all(|b| b.is_ascii_alphanumeric()) => k,
        _ => return None,
    };
    Some(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_table() {
        for (k, b) in [("Enter", "\r"), ("Escape", "\x1b"), ("Up", "\x1b[A"), ("Down", "\x1b[B"), ("Right", "\x1b[C"),
            ("Left", "\x1b[D"), ("Tab", "\t"), ("BTab", "\x1b[Z"), ("BSpace", "\x7f"), ("Space", " "), ("C-c", "\x03"),
            ("C-v", "\x16"), ("PageUp", "\x1b[5~"), ("1", "1"), ("y", "y"), ("Z", "Z")] {
            assert_eq!(key_bytes(k).as_deref(), Some(b), "{k}");
        }
        for k in ["M-x", "F1", "Enter;", "", "ab", ";", "\x1b", "C-x"] {
            assert_eq!(key_bytes(k), None, "{k:?}");
        }
    }
}
