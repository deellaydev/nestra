// Терминал выбранного агента: `nestra attach <ws>` в своём PTY, байты — в окно как есть (без перекодировки:
// агент пишет и не-UTF-8). Подключён один терминал: открыть новый = закрыть прошлый (агент живёт в держателе/tmux).
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

pub const CLOSED: &[u8] = "\r\n[агент закрыт]\r\n".as_bytes();

struct Term {
    id: u64,
    child: Box<dyn Child + Send + Sync>,
    // ввод — своему потоку: запись в PTY, который никто не читает, ждала бы вечно (под замком — и главный поток окна)
    input: Sender<Vec<u8>>,
    master: Box<dyn MasterPty + Send>,
}

#[derive(Default, Clone)]
pub struct Terms {
    cur: Arc<Mutex<Option<Term>>>,
    next: Arc<AtomicU64>,
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { rows: rows.max(2), cols: cols.max(10), pixel_width: 0, pixel_height: 0 }
}

impl Terms {
    /// Закрыть прошлый и запустить `cmd` в новом PTY; итог — id открытия. Вывод → `out`; процесс кончился сам →
    /// `out(CLOSED)` и `exited(id)`.
    pub fn open(&self, cmd: CommandBuilder, cols: u16, rows: u16, out: impl Fn(Vec<u8>) + Send + 'static,
                exited: impl FnOnce(u64) + Send + 'static) -> Result<u64, String> {
        self.close();
        let pair = native_pty_system().openpty(size(cols, rows)).map_err(|e| e.to_string())?;
        let mut child = pair.slave.spawn_command(cmd).map_err(|e| format!("не запустился терминал: {e}"))?;
        drop(pair.slave); // иначе конца вывода не будет: слейв держали бы и мы
        let mut reader = or_kill(&mut child, pair.master.try_clone_reader())?;
        let mut writer = or_kill(&mut child, pair.master.take_writer())?;
        let (input, rx) = channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for b in rx {
                if writer.write_all(&b).and_then(|_| writer.flush()).is_err() { break; }
            }
        });
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        *self.cur.lock().unwrap_or_else(|e| e.into_inner()) = Some(Term { id, child, input, master: pair.master });
        let cur = self.cur.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 16384];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 { break; }
                out(buf[..n].to_vec());
            }
            // конец вывода: закрыли мы (уже не текущий — молча) или процесс кончился сам
            let mine = {
                let mut g = cur.lock().unwrap_or_else(|e| e.into_inner());
                if g.as_ref().is_some_and(|t| t.id == id) { g.take() } else { None }
            };
            if let Some(mut t) = mine {
                let _ = t.child.wait(); // без зомби
                out(CLOSED.to_vec());
                exited(id);
            }
        });
        Ok(id)
    }

    pub fn input(&self, data: &[u8]) -> Result<(), String> {
        let g = self.cur.lock().unwrap_or_else(|e| e.into_inner());
        let t = g.as_ref().ok_or("терминал не открыт")?;
        t.input.send(data.to_vec()).map_err(|_| "терминал закрыт".to_string())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let g = self.cur.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref().map(|t| t.master.resize(size(cols, rows)).map_err(|e| e.to_string())).unwrap_or(Ok(()))
    }

    /// SIGHUP всей группе терминала (tmux attach и прочие потомки), процессу — SIGHUP, через 250 мс SIGKILL, и wait.
    /// Группе — сами: поток ввода, застрявший в записи, держит мастер PTY открытым, и SIGHUP от его закрытия не пришёл бы.
    pub fn close(&self) {
        let t = self.cur.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut t) = t {
            // процесс терминала — лидер своей сессии и группы (portable-pty: setsid)
            if let Some(pid) = t.child.process_id().filter(|p| *p > 1) { unsafe { libc::kill(-(pid as i32), libc::SIGHUP); } }
            let _ = t.child.kill();
            let _ = t.child.wait();
        }
    }
}

/// Процесс уже запущен, а терминал не подготовился: процесс убить и дождаться (иначе — живой attach без окна и зомби).
fn or_kill<T, E: std::fmt::Display>(child: &mut Box<dyn Child + Send + Sync>, r: Result<T, E>) -> Result<T, String> {
    r.map_err(|e| { let _ = child.kill(); let _ = child.wait(); e.to_string() })
}

/// `nestra attach <ws>`: держатель или tmux — путь один (pty.rs).
pub fn attach_cmd(ws: &str) -> CommandBuilder {
    let mut c = CommandBuilder::new(nest::util::nest_bin());
    c.args(["attach", ws]);
    c.env("TERM", "xterm-256color");
    c.cwd(nest::util::home());
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Receiver};
    use std::time::{Duration, Instant};

    fn sh(script: &str) -> CommandBuilder {
        // полный путь и своя папка: PATH и HOME процесса теста меняют тесты с песочницей
        let mut c = CommandBuilder::new("/bin/sh");
        c.args(["-c", script]);
        c.cwd("/");
        c
    }

    // тесты терминала — по одному: zombies() видит потомков всего процесса теста
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn one() -> std::sync::MutexGuard<'static, ()> { ONE.lock().unwrap_or_else(|e| e.into_inner()) }

    /// Открыть с выводом в канал; второй канал — «процесс кончился сам».
    fn open(t: &Terms, script: &str) -> (Receiver<Vec<u8>>, Receiver<()>) {
        let (tx, rx) = channel();
        let (etx, erx) = channel();
        t.open(sh(script), 80, 24, move |b| { let _ = tx.send(b); }, move |_| { let _ = etx.send(()); }).unwrap();
        (rx, erx)
    }

    /// Собирать вывод, пока в нём нет `want` (или 5 с).
    fn until(rx: &Receiver<Vec<u8>>, want: &[u8]) -> Vec<u8> {
        let mut got = Vec::new();
        let end = Instant::now() + Duration::from_secs(5);
        while !got.windows(want.len()).any(|w| w == want) && Instant::now() < end {
            if let Ok(b) = rx.recv_timeout(Duration::from_millis(100)) { got.extend(b); }
        }
        got
    }

    /// Процессы с этой строкой в командной строке; и зомби-потомки теста.
    fn procs(mark: &str) -> usize {
        std::fs::read_dir("/proc").unwrap().flatten().filter(|e| {
            std::fs::read(e.path().join("cmdline")).map(|c| String::from_utf8_lossy(&c).contains(mark)).unwrap_or(false)
        }).count()
    }
    fn zombies() -> usize {
        let me = std::process::id().to_string();
        std::fs::read_dir("/proc").unwrap().flatten().filter(|e| {
            let s = std::fs::read_to_string(e.path().join("stat")).unwrap_or_default();
            let f: Vec<&str> = s.rsplit_once(')').map(|(_, r)| r.split_whitespace().collect()).unwrap_or_default();
            f.first() == Some(&"Z") && f.get(1) == Some(&me.as_str())
        }).count()
    }

    #[test]
    fn closes_previous() {
        let _one = one();
        let t = Terms::default();
        // как `nestra attach` в режиме tmux: у процесса терминала есть свой потомок (tmux attach)
        for _ in 0..10 { open(&t, "sleep 3001.25; :"); }
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(procs("sleep\u{0}3001.25"), 1, "жив ровно один терминал (и его потомок)");
        t.close();
        let end = Instant::now() + Duration::from_secs(3);
        while procs("sleep\u{0}3001.25") > 0 && Instant::now() < end { std::thread::sleep(Duration::from_millis(50)); }
        assert_eq!(procs("sleep\u{0}3001.25"), 0, "после закрытия — ни одного");
        assert_eq!(zombies(), 0);
    }

    #[test]
    fn child_exit_reported() {
        let _one = one();
        let t = Terms::default();
        let (rx, erx) = open(&t, "echo hi; exit 0");
        let got = until(&rx, CLOSED);
        assert!(got.windows(2).any(|w| w == b"hi"), "{got:?}");
        assert!(got.ends_with(CLOSED));
        erx.recv_timeout(Duration::from_secs(5)).expect("событие «закрыт»");
        assert!(t.input(b"x").is_err(), "закрытый терминал ввод не принимает");
    }

    /// «Агент закрыт» — с id своего открытия: окно сверяет его, а не имя (агента могли уже открыть заново).
    #[test]
    fn exit_event_carries_id() {
        let _one = one();
        let t = Terms::default();
        let mut ids = Vec::new();
        for _ in 0..2 {
            let (etx, erx) = channel();
            let id = t.open(sh("exit 0"), 80, 24, |_| {}, move |id| { let _ = etx.send(id); }).unwrap();
            assert_eq!(erx.recv_timeout(Duration::from_secs(5)).expect("событие «закрыт»"), id);
            ids.push(id);
        }
        assert_ne!(ids[0], ids[1], "у каждого открытия свой id");
    }

    #[test]
    fn raw_bytes() {
        let _one = one();
        let t = Terms::default();
        let (rx, _e) = open(&t, r"printf '\377\376\033[31mX'; sleep 0.2");
        let got = until(&rx, CLOSED);
        let want = b"\xff\xfe\x1b[31mX";
        assert!(got.windows(want.len()).any(|w| w == want), "{got:?}");
    }

    /// `nestra attach` перестал читать (буфер PTY полон): ввод и размер не ждут его — главный поток окна живёт.
    #[test]
    fn input_never_blocks() {
        let _one = one();
        let t = Terms::default();
        let (rx, _e) = open(&t, "stty raw -echo; echo ready; exec sleep 3003.5");
        until(&rx, b"ready");
        let (done, waited) = channel();
        let t2 = t.clone();
        std::thread::spawn(move || {
            for _ in 0..64 { let _ = t2.input(&[b'x'; 16384]); } // 1 МБ — больше любого буфера PTY
            let _ = t2.resize(100, 30);
            let _ = done.send(());
        });
        assert!(waited.recv_timeout(Duration::from_secs(3)).is_ok(), "ввод в нечитающий терминал завис");
        t.close();
        assert_eq!(procs("sleep\u{0}3003.5"), 0);
        assert_eq!(zombies(), 0);
    }

    /// Процесс запущен, а терминал не подготовился (reader/writer): процесс убит и дождан — без зомби.
    #[test]
    fn failed_prepare_kills() {
        let _one = one();
        let pair = native_pty_system().openpty(size(80, 24)).unwrap();
        let mut child = pair.slave.spawn_command(sh("sleep 3004.5")).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(procs("sleep\u{0}3004.5"), 1);
        let r: Result<(), String> = or_kill(&mut child, Err("нет PTY"));
        assert_eq!(r, Err("нет PTY".to_string()));
        assert_eq!(procs("sleep\u{0}3004.5"), 0, "процесс убит");
        assert_eq!(zombies(), 0, "и дождан");
    }

    #[test]
    fn input_goes_to_current() {
        let _one = one();
        let t = Terms::default();
        let (a, _ea) = open(&t, "stty -echo; echo ready; exec cat");
        until(&a, b"ready");
        t.input(b"abc\n").unwrap();
        assert!(until(&a, b"abc").windows(3).any(|w| w == b"abc"));
        let (b, _eb) = open(&t, "stty -echo; echo ready; exec cat");
        until(&b, b"ready");
        t.input(b"xyz\n").unwrap();
        assert!(until(&b, b"xyz").windows(3).any(|w| w == b"xyz"));
        assert!(!a.try_iter().flatten().collect::<Vec<u8>>().windows(3).any(|w| w == b"xyz"), "прошлому — ничего");
    }
}
