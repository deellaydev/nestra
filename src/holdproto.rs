// Протокол держателя агента (holder.rs ↔ клиенты): кадр = [u8 вид][u32 BE длина][данные].
// Держатель живёт дольше программы, которая его запустила (обновление nest не убивает агента), поэтому
// формат v1 закреплён тестом frame_bytes_v1: менять только совместимо, новое — новым видом кадра.
// Данные: Input/Output — сырые байты PTY, ScreenText — UTF-8, остальное — JSON (поля — в holder.rs).
use std::io::{self, Read, Write};
use std::path::PathBuf;

pub const VERSION: u32 = 1;
/// Предел кадра: больше — чужой или битый поток, а не наш.
pub const MAX: usize = 16 << 20;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    // клиент → держатель
    Hello = 1,
    Input = 2,
    Resize = 3,
    Screen = 4,
    Attach = 5,
    Kill = 6,
    Status = 7,
    // держатель → клиент
    HelloOk = 101,
    Output = 102,
    ScreenText = 103,
    StatusJson = 104,
    Exit = 105,
    Error = 106,
}

pub fn write_frame(w: &mut impl Write, kind: Kind, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "кадр больше 16 МиБ"));
    }
    let mut b = Vec::with_capacity(5 + payload.len());
    b.push(kind as u8);
    b.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    b.extend_from_slice(payload);
    w.write_all(&b) // одним write: кадры из разных потоков держателя не перемешаются
}

pub fn read_frame(r: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    r.read_exact(&mut h)?;
    let len = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
    if len > MAX {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "кадр больше 16 МиБ"));
    }
    let mut p = vec![0; len];
    r.read_exact(&mut p)?;
    Ok((h[0], p))
}

/// Папка сокетов держателей (своя у nest и nestra — чужих держателей не видно).
pub fn sock_dir() -> PathBuf {
    crate::util::runtime_dir().join(format!("{}-pty", crate::util::NAME))
}

pub fn sock_path(ws: &str) -> PathBuf {
    sock_dir().join(format!("{ws}.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_bytes_v1() {
        let mut b = vec![];
        write_frame(&mut b, Kind::Hello, b"{\"v\":1}").unwrap();
        assert_eq!(b, [1, 0, 0, 0, 7, b'{', b'"', b'v', b'"', b':', b'1', b'}']);
    }

    #[test]
    fn roundtrip() {
        let data: Vec<u8> = (0..70_000u32).map(|i| (i % 256) as u8).collect();
        let mut b = vec![];
        write_frame(&mut b, Kind::Output, &data).unwrap();
        let (k, p) = read_frame(&mut &b[..]).unwrap();
        assert_eq!(k, Kind::Output as u8);
        assert_eq!(p, data);
    }

    #[test]
    fn too_long() {
        let mut b = vec![Kind::Output as u8];
        b.extend_from_slice(&((MAX as u32) + 1).to_be_bytes());
        assert_eq!(read_frame(&mut &b[..]).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert!(write_frame(&mut vec![], Kind::Output, &vec![0; MAX + 1]).is_err());
    }

    #[test]
    fn sock_path_by_name() {
        std::env::set_var("XDG_RUNTIME_DIR", "/r");
        let want = if cfg!(feature = "delyos") { "/r/nest-pty/w1.sock" } else { "/r/nestra-pty/w1.sock" };
        assert_eq!(sock_path("w1"), std::path::PathBuf::from(want));
    }
}
