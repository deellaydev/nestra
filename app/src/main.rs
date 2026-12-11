// Окно Nestra (Tauri 2): слева дерево агентов, справа терминал выбранного, внизу лимит, контекст и цена.
// Логика — библиотека nest (сборка для людей, имя nestra); здесь только команды окна и события.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod act;
mod data;
mod review;
mod term;

use std::path::PathBuf;
use std::time::Duration;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{Emitter, State};

type R<T> = Result<T, String>;


// данные — async: снимок зовёт tmux и читает файлы состояния, футер — журнал разговора; не главный поток окна
#[tauri::command]
async fn agents() -> Vec<data::Group> {
    data::agents()
}

#[tauri::command]
async fn needs() -> Vec<data::Need> {
    data::needs()
}

#[tauri::command]
fn needs_done(id: String) {
    nest::inbox::remove(&id);
}

#[tauri::command]
async fn footer(ws: Option<String>) -> data::Footer {
    data::footer(ws.as_deref())
}

/// Подключить терминал агента (прошлый закрывается): байты PTY → `out` как есть; итог — id открытия; агент закрылся →
/// событие term_closed с этим id (по имени нельзя: агента могли уже открыть заново).
#[tauri::command]
fn term_open(app: tauri::AppHandle, terms: State<term::Terms>, ws: String, cols: u16, rows: u16, out: Channel<InvokeResponseBody>) -> R<u64> {
    if !nest::ws::valid_name(&ws) { return Err("плохое имя агента".into()); }
    terms.open(term::attach_cmd(&ws), cols, rows, move |b| { let _ = out.send(InvokeResponseBody::Raw(b)); },
               move |id| { let _ = app.emit("term_closed", serde_json::json!({"id": id})); })
}

#[tauri::command]
fn term_input(terms: State<term::Terms>, data: Vec<u8>) -> R<()> {
    terms.input(&data)
}

#[tauri::command]
fn term_resize(terms: State<term::Terms>, cols: u16, rows: u16) -> R<()> {
    terms.resize(cols, rows)
}

#[tauri::command]
fn term_close(terms: State<term::Terms>) {
    terms.close();
}

// действия: тяжёлые (git, tmux, ожидание агента) — async, чтобы не держать главный поток окна

#[tauri::command]
async fn new_worker(name: String, dir: String, task: String, agent: String) -> R<String> {
    act::new_worker(&name, &dir, &task, &agent)
}

/// Системный выбор папки нового воркера.
#[tauri::command]
async fn pick_dir(app: tauri::AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    app.dialog().file().blocking_pick_folder().and_then(|p| p.into_path().ok()).map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
async fn send(ws: String, text: String) -> R<()> {
    act::send(&ws, &text)
}

#[tauri::command]
async fn wake(ws: String) -> R<()> {
    act::wake(&ws)
}

#[tauri::command]
async fn sleep(ws: String) -> R<()> {
    act::sleep(&ws)
}

#[tauri::command]
async fn kill(ws: String) -> R<()> {
    act::kill(&ws)
}

#[tauri::command]
async fn dialog(ws: String) -> R<serde_json::Value> {
    act::dialog(&ws)
}

#[tauri::command]
async fn answer(ws: String, fp: String, n: u32) -> R<()> {
    act::answer(&ws, &fp, n)
}

#[tauri::command]
async fn diff(ws: String) -> R<serde_json::Value> {
    review::diff(&ws)
}

/// Замечания к строкам — одним сообщением агенту (как `s` в ревью TUI).
#[tauri::command]
async fn review_send(ws: String, notes: Vec<review::NoteIn>) -> R<()> {
    act::send(&ws, &review::review_message(&ws, &notes)?)
}

#[tauri::command]
fn notes_get(ws: String) -> R<String> {
    review::notes_get(&ws)
}

#[tauri::command]
fn notes_set(ws: String, text: String) -> R<()> {
    review::notes_set(&ws, &text)
}

/// Нет программы nestra (поставили только окно): сообщение в окне, а не только в stderr.
/// Тема, выбранный агент и вкладка при запуске — только для снимков окна (tests/nestra-app.sh); иначе тема — выбор владельца
/// (localStorage), агент не выбран.
#[tauri::command]
fn start_opts() -> serde_json::Value {
    let theme = std::env::var("NESTRA_APP_THEME").ok().filter(|t| t == "dark" || t == "glass");
    let var = |k: &str| std::env::var(k).ok();
    let missing = (std::env::var_os("NEST_BIN").as_deref() == Some(std::ffi::OsStr::new("nestra"))).then_some(NO_NESTRA);
    serde_json::json!({"theme": theme, "select": var("NESTRA_APP_SELECT"), "tab": var("NESTRA_APP_TAB"), "missing": missing,
                       "note": MEM_NOTE.get()})
}

/// Предел памяти задан, но не поставился — подсказка в шапку окна (start_opts).
static MEM_NOTE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

const NO_NESTRA: &str = "не найдена программа nestra — поставь её: cargo install --git https://github.com/deellaydev/nestra nestra";

/// Программа nestra: её зовут хуки агентов, служба, `attach` — путь должен пережить окно.
/// NEST_BIN (тесты) → рядом с окном → PATH → ~/.cargo/bin (cargo install; ярлык рабочего стола PATH оболочки не видит).
fn nestra_bin() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("NEST_BIN").filter(|p| !p.is_empty()) { return Some(p.into()); }
    let near = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("nestra")));
    let path = std::env::var_os("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).map(|d| d.join("nestra"));
    near.into_iter().chain(path).chain([nest::util::home().join(".cargo/bin/nestra")]).find(|p| p.is_file())
}

/// Аргументы systemd-run: окно заново в своём scope с пределом памяти (`nestra config app-memory <МБ>`); MemoryHigh —
/// 90 % (дальше ядро ужимает кэши, а не убивает сразу).
fn scope_args(mb: u64, exe: &str, args: &[String]) -> Vec<String> {
    let mut a: Vec<String> = ["--user", "--scope", "--quiet", "--collect", "-p"].map(String::from).into();
    a.extend([format!("MemoryMax={mb}M"), "-p".into(), format!("MemoryHigh={}M", mb * 9 / 10), "--".into(), exe.into()]);
    a.extend(args.iter().cloned());
    a
}

/// Задан предел памяти — перезапустить себя под systemd-run (метка в окружении — без второго перезапуска);
/// без systemd или systemd-run не смог — окно работает без предела, подсказка в stderr и в окне.
fn memory_limit() {
    use std::os::unix::process::CommandExt;
    if std::env::var_os("NESTRA_APP_SCOPED").is_some() { return; }
    let Some(mb) = nest::autosleep::app_memory() else { return };
    let no = |why: String| {
        let m = format!("ограничение памяти недоступно ({why}), окно — без предела");
        eprintln!("nestra-app: {m}");
        let _ = MEM_NOTE.set(m);
    };
    if !nest::nestd::under_systemd() { return no("нет systemd".into()); }
    // пробный scope: если systemd-run упадёт уже после exec, окна не будет вовсе
    match std::process::Command::new("systemd-run").args(scope_args(mb, "true", &[])).stdin(std::process::Stdio::null()).output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            return no(format!("systemd-run: {}", err.lines().next().filter(|l| !l.is_empty()).unwrap_or("ошибка")));
        }
        Err(e) => return no(format!("systemd-run: {e}")),
    }
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "nestra-app".into());
    let args: Vec<String> = std::env::args().skip(1).collect();
    let e = std::process::Command::new("systemd-run").args(scope_args(mb, &exe, &args)).env("NESTRA_APP_SCOPED", "1").exec();
    no(e.to_string());
}

fn main() {
    // окно — не программа nestra: с командой (serve, attach, pty-hold…) не запускается — иначе ошибочный путь к nestra
    // (запуск службы, терминал) открывал бы окно за окном
    if std::env::args().len() > 1 {
        eprintln!("nestra-app: это окно Nestra, команды — у программы nestra");
        std::process::exit(2);
    }
    memory_limit();
    // пустое окно WebKitGTK на NVIDIA/Wayland (docs/nest-app-design.md, «Проверено»)
    if std::env::var_os("__NV_DISABLE_EXPLICIT_SYNC").is_none() { std::env::set_var("__NV_DISABLE_EXPLICIT_SYNC", "1"); }
    // библиотека пишет путь к программе в хуки, конфиг tmux, запуски службы (util::nest_bin) — не путь окна;
    // не нашлась — голое имя: запуски честно не удаются, а не открывают окно снова
    let found = nestra_bin();
    std::env::set_var("NEST_BIN", found.as_deref().unwrap_or(std::path::Path::new("nestra")));
    if found.is_none() { eprintln!("nestra-app: {NO_NESTRA}"); }
    if let Err(e) = nest::schema::ensure(&nest::util::data_dir()) {
        eprintln!("nestra-app: {e}");
        std::process::exit(3);
    }
    if found.is_some() && nest::sched::mode() == nest::sched::Mode::Nestd { nest::nestd::ensure(); }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(term::Terms::default())
        .setup(|app| {
            let h = app.handle().clone();
            std::thread::spawn(move || data::feed(Duration::from_secs(2), Duration::from_secs(10), &mut |list, _| {
                let _ = h.emit("agents", &data::groups(&list));
                true
            }));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![agents, needs, needs_done, footer, start_opts, term_open, term_input, term_resize, term_close,
            new_worker, pick_dir, send, wake, sleep, kill, dialog, answer,
            diff, review_send, notes_get, notes_set])
        .run(tauri::generate_context!())
        .expect("окно Nestra не запустилось");
}

#[cfg(test)]
mod tests {
    /// Предел памяти не поставился — подсказка уходит в окно (start_opts), а не только в stderr.
    #[test]
    fn memory_note_in_window() {
        assert_eq!(super::start_opts()["note"], serde_json::Value::Null);
        super::MEM_NOTE.set("предела нет".into()).unwrap();
        assert_eq!(super::start_opts()["note"], "предела нет");
    }

    #[test]
    fn scope_args() {
        assert_eq!(super::scope_args(600, "/usr/bin/nestra-app", &["x".into()]),
                   ["--user", "--scope", "--quiet", "--collect", "-p", "MemoryMax=600M", "-p", "MemoryHigh=540M",
                    "--", "/usr/bin/nestra-app", "x"]);
    }
}
