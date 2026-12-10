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


#[tauri::command]
fn agents() -> Vec<data::Group> {
    data::agents()
}

#[tauri::command]
fn needs() -> Vec<data::Need> {
    data::needs()
}

#[tauri::command]
fn needs_done(id: String) {
    nest::inbox::remove(&id);
}

#[tauri::command]
fn footer(ws: Option<String>) -> data::Footer {
    data::footer(ws.as_deref())
}

/// Подключить терминал агента (прошлый закрывается): байты PTY → `out` как есть; агент закрылся → событие term_closed.
#[tauri::command]
fn term_open(app: tauri::AppHandle, terms: State<term::Terms>, ws: String, cols: u16, rows: u16, out: Channel<InvokeResponseBody>) -> R<()> {
    if !nest::ws::valid_name(&ws) { return Err("плохое имя агента".into()); }
    let name = ws.clone();
    terms.open(term::attach_cmd(&ws), cols, rows, move |b| { let _ = out.send(InvokeResponseBody::Raw(b)); },
               move || { let _ = app.emit("term_closed", serde_json::json!({"ws": name})); })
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
    nest::ws::wake(&ws)
}

#[tauri::command]
async fn sleep(ws: String) {
    nest::ws::sleep(&ws);
}

/// Как `nestra kill`: агент закрыт, из списка убран; папка и worktree остаются.
#[tauri::command]
async fn kill(ws: String) {
    nest::ws::forget(&ws);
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

/// Тема, выбранный агент и вкладка при запуске — только для снимков окна (tests/nestra-app.sh); иначе тема — выбор владельца
/// (localStorage), агент не выбран.
#[tauri::command]
fn start_opts() -> serde_json::Value {
    let theme = std::env::var("NESTRA_APP_THEME").ok().filter(|t| t == "dark" || t == "glass");
    let var = |k: &str| std::env::var(k).ok();
    serde_json::json!({"theme": theme, "select": var("NESTRA_APP_SELECT"), "tab": var("NESTRA_APP_TAB")})
}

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
/// без systemd окно работает без предела.
fn memory_limit() {
    use std::os::unix::process::CommandExt;
    if std::env::var_os("NESTRA_APP_SCOPED").is_some() { return; }
    let Some(mb) = nest::autosleep::app_memory() else { return };
    if !nest::nestd::under_systemd() {
        eprintln!("nestra-app: ограничение памяти недоступно (нет systemd), окно — без предела");
        return;
    }
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "nestra-app".into());
    let args: Vec<String> = std::env::args().skip(1).collect();
    let e = std::process::Command::new("systemd-run").args(scope_args(mb, &exe, &args)).env("NESTRA_APP_SCOPED", "1").exec();
    eprintln!("nestra-app: ограничение памяти недоступно ({e}), окно — без предела");
}

fn main() {
    memory_limit();
    // пустое окно WebKitGTK на NVIDIA/Wayland (docs/nest-app-design.md, «Проверено»)
    if std::env::var_os("__NV_DISABLE_EXPLICIT_SYNC").is_none() { std::env::set_var("__NV_DISABLE_EXPLICIT_SYNC", "1"); }
    match nestra_bin() {
        // библиотека пишет путь к программе в хуки, конфиг tmux, запуски службы (util::nest_bin) — не путь окна
        Some(p) => std::env::set_var("NEST_BIN", p),
        None => eprintln!("nestra-app: не найдена программа nestra (cargo install --git https://github.com/deellaydev/nestra nestra)"),
    }
    if let Err(e) = nest::schema::ensure(&nest::util::data_dir()) {
        eprintln!("nestra-app: {e}");
        std::process::exit(3);
    }
    if nest::sched::mode() == nest::sched::Mode::Nestd { nest::nestd::ensure(); }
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
    #[test]
    fn scope_args() {
        assert_eq!(super::scope_args(600, "/usr/bin/nestra-app", &["x".into()]),
                   ["--user", "--scope", "--quiet", "--collect", "-p", "MemoryMax=600M", "-p", "MemoryHigh=540M",
                    "--", "/usr/bin/nestra-app", "x"]);
    }
}
