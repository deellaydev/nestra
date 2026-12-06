// Буфер обмена агентов изолированных профилей (docs/agent-users.md, «Буфер обмена»). У ag-* нет X (ни DISPLAY,
// ни куки) — так и остаётся. Копирование агент → владелец — OSC 52 через tmux (set-clipboard on, tmux.conf).
// Вставка картинки — Ctrl+V в окне агента: tmux nest (он у владельца) привязкой `bind -n C-v` зовёт
// `nest paste-image <панель> <сессия> <клиент>` (только в панели агента, @nest_agent). Пространство изолированного
// профиля и в буфере владельца есть image/png → PNG (≤20 МБ, сигнатура) пишется ОТ ИМЕНИ АГЕНТА в
// <agent_dir>/.nest/paste/<мс>.png (папка 700; старше суток и сверх 20 — удаляются), а в панель вставляется ПУТЬ —
// bracketed paste (paste-buffer -p): Claude Code и Codex делают из вставленного пути к картинке вложение.
// Иначе (не изолирован, картинки нет, клиент без X — ssh, любая ошибка) — в панель уходит обычный Ctrl+V.
// Текст из буфера этим путём не передаётся никогда: читаются только TARGETS и image/png. Агент ничего не запрашивает.
use std::io::Read;
use std::process::{Command, Stdio};

const MAX: usize = 20 << 20;
const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
/// От имени агента: папка 700, старые картинки убрать, новую записать через временный файл, оставить 20 свежих.
const SAVE: &str = r#"umask 077; d="$1"; f="$2"
mkdir -p -- "$d" && chmod 700 -- "$d" || exit 1
find "$d" -maxdepth 1 -type f -name '*.png' -mmin +1440 -delete
cat > "$f.tmp" && mv -f -- "$f.tmp" "$f" || { rm -f -- "$f.tmp"; exit 1; }
ls -1t -- "$d" | grep '\.png$' | tail -n +21 | while IFS= read -r n; do rm -f -- "$d/$n"; done
exit 0"#;

/// Привязка Ctrl+V (tmux.conf). Код всегда 0: вывод run-shell tmux показал бы поверх окна.
pub fn paste_image(pane: &str, session: &str, client: &str) -> i32 {
    if image(pane, session, client).is_err() {
        let _ = crate::tmux::run(&["send-keys", "-t", pane, "C-v"]);
    }
    0
}

fn image(pane: &str, session: &str, client: &str) -> Result<(), ()> {
    let p = crate::reg::load(session).ok_or(())?.profile_name();
    let dir = crate::profile::agent_dir(&p).ok_or(())?.join(".nest/paste");
    // писать — только от имени агента этого профиля (папка в его доме)
    if crate::iso::owner_of(&dir).as_deref() != Some(p.as_str()) { return Err(()); }
    // экран — того клиента tmux, где нажали (окно alacritty от i3); по ssh DISPLAY нет — картинки нет
    let x = x_env(&std::fs::read(format!("/proc/{}/environ", client.parse::<u32>().map_err(|_| ())?)).map_err(|_| ())?);
    if x.is_empty() { return Err(()); }
    let xclip = |t: &str, secs: &str, max: usize| run(Command::new("timeout")
        .args([secs, "xclip", "-selection", "clipboard", "-o", "-t", t])
        .env_remove("DISPLAY").env_remove("XAUTHORITY").envs(x.iter().cloned()), max);
    if !has_png(&xclip("TARGETS", "2", 1 << 16).ok_or(())?) { return Err(()); }
    let b = xclip("image/png", "5", MAX).filter(|b| png_ok(b)).ok_or(())?;
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_| ())?.as_millis();
    let f = dir.join(format!("{ms}.png"));
    let fs = f.to_str().filter(|s| plain(s)).ok_or(())?;
    crate::iso::sh(&dir, SAVE, &[&dir, &f], Some(&b)).map_err(|_| ())?;
    let buf = format!("nest-paste-{}", std::process::id());
    crate::tmux::run(&["set-buffer", "-b", &buf, "--", fs]).ok_or(())?;
    crate::tmux::run(&["paste-buffer", "-p", "-d", "-b", &buf, "-t", pane]).map(|_| ()).ok_or(())
}

/// DISPLAY и XAUTHORITY из окружения процесса (/proc/<pid>/environ).
fn x_env(environ: &[u8]) -> Vec<(String, String)> {
    environ.split(|b| *b == 0).filter_map(|v| std::str::from_utf8(v).ok()?.split_once('='))
        .filter(|(k, v)| matches!(*k, "DISPLAY" | "XAUTHORITY") && !v.is_empty())
        .map(|(k, v)| (k.into(), v.into())).collect()
}

fn has_png(targets: &[u8]) -> bool {
    String::from_utf8_lossy(targets).lines().any(|l| l.trim() == "image/png")
}

fn png_ok(b: &[u8]) -> bool {
    b.len() <= MAX && b.starts_with(SIG)
}

/// Путь без пробелов и кавычек: Claude Code и Codex узнают его как путь целиком, без экранирования.
fn plain(s: &str) -> bool {
    s.starts_with('/') && s.ends_with(".png") && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
}

/// stdout команды (успех, не больше max байт — больше: None).
fn run(c: &mut Command, max: usize) -> Option<Vec<u8>> {
    let mut ch = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut b = Vec::new();
    let _ = ch.stdout.take()?.take(max as u64 + 1).read_to_end(&mut b);
    if b.len() > max { let _ = ch.kill(); let _ = ch.wait(); return None; }
    ch.wait().ok()?.success().then_some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide() {
        assert!(has_png(b"TARGETS\nimage/png\ntext/plain\n"));
        assert!(!has_png(b"TARGETS\nUTF8_STRING\ntext/plain\n")); // текст — не наш случай: обычный Ctrl+V
        assert!(!has_png(b"image/jpeg\nimage/png-x\n"));
        assert!(png_ok(b"\x89PNG\r\n\x1a\nxxxx"));
        assert!(!png_ok(b"hello"));
        let mut big = SIG.to_vec();
        big.resize(MAX + 1, 0);
        assert!(!png_ok(&big));
    }

    #[test]
    fn env() {
        let e = b"PATH=/bin\0DISPLAY=:0\0XAUTHORITY=/home/u/.Xauthority\0DISPLAYX=1\0";
        assert_eq!(x_env(e), [("DISPLAY".into(), ":0".into()), ("XAUTHORITY".into(), "/home/u/.Xauthority".into())]);
        assert!(x_env(b"SSH_CONNECTION=1 2 3 4\0TERM=xterm\0DISPLAY=\0").is_empty()); // ssh: экрана нет
    }

    #[test]
    fn names() {
        assert!(plain("/home/ag-neorbia/.nest/paste/1765020000123.png"));
        for bad in ["home/x.png", "/home/a b/x.png", "/home/x'y.png", "/home/x.txt", "/home/x\n.png", "/home/ж.png"] {
            assert!(!plain(bad), "{bad}");
        }
    }

    #[test]
    fn cleanup() {
        let t = std::env::temp_dir().join(format!("nest-paste-test-{}", std::process::id()));
        let d = t.join("paste");
        std::fs::create_dir_all(&d).unwrap();
        // 25 свежих (разное время), одна позавчерашняя и чужой файл — он остаётся
        for i in 0..25 {
            let f = d.join(format!("{i:02}.png"));
            std::fs::write(&f, b"x").unwrap();
            Command::new("touch").args(["-d", &format!("-{} min", 30 - i)]).arg(&f).status().unwrap();
        }
        std::fs::write(d.join("old.png"), b"x").unwrap();
        Command::new("touch").args(["-d", "-2 days"]).arg(d.join("old.png")).status().unwrap();
        std::fs::write(d.join("note.txt"), b"x").unwrap();
        let f = d.join("new.png");
        let mut c = Command::new("sh").args(["-c", SAVE, "sh"]).arg(&d).arg(&f).stdin(Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(&mut c.stdin.take().unwrap(), b"\x89PNG\r\n\x1a\n").unwrap();
        assert!(c.wait().unwrap().success());
        let mut left: Vec<String> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        let mut want: Vec<String> = (6..25).map(|i| format!("{i:02}.png")).chain(["new.png".into(), "note.txt".into()]).collect();
        want.sort();
        assert_eq!(left, want);
        assert_eq!(std::fs::read(&f).unwrap(), b"\x89PNG\r\n\x1a\n");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(&t).unwrap();
    }
}
