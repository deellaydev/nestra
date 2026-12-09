// Изоляция агентов, этап 2 (docs/agent-users.md): агенты профиля с "isolated": true в его файле
// (~/.local/share/nest/profiles/<профиль>.json) работают как пользователь Linux ag-<профиль>, а реестр,
// tmux и TUI остаются у владельца. Пока флага нет ни у одного профиля, ничего отсюда не срабатывает:
// служба выходит сразу, панели и git идут как раньше, пользователи ag-* nest не запускают.
//   СЛУЖБА `nest daemon` (systemd --user владельца, nest-daemon.service): на каждый изолированный профиль —
//     сокет $NEST_RUN|/run/nest/<профиль>.sock, группа ag-<профиль>, 0660. Собеседник — по SO_PEERCRED:
//     uid должен быть uid ag-<профиль> этого сокета. Команду выполняет копия nest от владельца: профиль —
//     профиль сокета (NEST_PROFILE/NEST_FORCE_PROFILE), только подкоманды белого списка (check) и только
//     свои пространства, боты, аккаунты и папки (внутри дома ag-<профиль>).
//   КЛИЕНТ: nest, запущенный пользователем ag-* из группы nest-agents, любую подкоманду пересылает в свой
//     сокет: argv, cwd, NEST_* и пара переменных агента, stdin (только hook/statusline — их JSON).
//   ЗАПУСК: панель tmux владельца = sudo -n -u ag-<п> -H env … sh -c 'umask 007; cd папка && команда' (wrap);
//     git и файлы в доме агента (worktree, папка бота, журнал) — тоже от его имени (command, write, mkdir).
// Протокол: запрос — один JSON {argv, cwd, env:{…}, stdin} до EOF; ответ — один JSON {code, out, err}.
use crate::agents::sh_quote;
use serde_json::{json, Map, Value};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_REQ: u64 = 16 << 20;
/// Соединений на профиль (у каждого профиля свой пул — один профиль не занимает службу другим; аудит 2, С4).
const MAX_CONN: usize = 16;
/// Ответ: stdout и stderr команды — не больше этого каждый (больше — команда снята).
const MAX_OUT: u64 = 4 << 20;
/// Срок: запрос прочитать, команду выполнить (nest wait — его таймаут + запас), ответ записать.
const READ_FOR: Duration = Duration::from_secs(30);
const RUN_FOR: Duration = Duration::from_secs(180);
const WRITE_FOR: Duration = Duration::from_secs(10);
/// Переменные агента, которые клиент передаёт службе (остальные служба не берёт).
const PASS_ENV: [&str; 5] = ["NEST_WS", "NEST_ACCOUNT", "NEST_PROFILE", "CLAUDE_CODE_SESSION_KIND", "CLAUDE_PROJECT_DIR"];
/// Окно, экран или редактор — только у владельца.
const INTERACTIVE: [&str; 8] = ["open", "attach", "toggle", "atlas", "side", "board", "boards", "rules"];
const ALLOWED: &str = "hook, statusline, ls, new, send, wait, last, kill, sleep, wake, gc, usage, bot every|jobs|off|last|list";

/// Папка сокетов службы: /run/nest (tmpfiles.d из install.sh), NEST_RUN — подмена для проверок.
pub fn run_dir() -> PathBuf {
    std::env::var_os("NEST_RUN").filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| "/run/nest".into())
}

pub struct User { pub name: String, pub uid: u32, pub gid: u32, pub home: PathBuf }

fn users() -> Vec<User> {
    std::fs::read_to_string("/etc/passwd").unwrap_or_default().lines().filter_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() >= 7).then(|| Some(User { name: f[0].into(), uid: f[2].parse().ok()?, gid: f[3].parse().ok()?, home: f[5].into() }))?
    }).collect()
}

pub fn user(name: &str) -> Option<User> {
    users().into_iter().find(|u| u.name == name)
}

/// Члены группы (дополнительные — из /etc/group).
fn members(group: &str) -> Vec<String> {
    let pre = format!("{group}:");
    std::fs::read_to_string("/etc/group").unwrap_or_default().lines().find(|l| l.starts_with(&pre))
        .and_then(|l| l.rsplit(':').next()).map(|m| m.split(',').filter(|s| !s.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

/// nest запущен пользователем ag-<профиль> из группы nest-agents → профиль (тогда nest — клиент службы).
pub fn client_profile() -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata("/proc/self").ok()?.uid();
    let name = users().into_iter().find(|u| u.uid == uid)?.name;
    let p = name.strip_prefix("ag-")?.to_string();
    members("nest-agents").contains(&name).then_some(p)
}

/// Настоящий путь: ссылки раскрыты у самой длинной существующей части, остальное — как есть.
pub fn real(path: &Path) -> PathBuf {
    let (mut cur, mut tail) = (path.to_path_buf(), Vec::new());
    loop {
        if let Ok(mut r) = std::fs::canonicalize(&cur) {
            r.extend(tail.iter().rev());
            return r;
        }
        match (cur.file_name().map(|f| f.to_os_string()), cur.parent().map(Path::to_path_buf)) {
            (Some(f), Some(par)) => { tail.push(f); cur = par; }
            _ => return path.components().collect(),
        }
    }
}

/// Путь (по-настоящему, со ссылками) внутри home; относительный и с «..» — нет.
fn within(path: &Path, home: &Path) -> bool {
    let p = real(path);
    path.is_absolute() && !p.components().any(|c| c == Component::ParentDir) && p.starts_with(home)
}

fn home_of(p: &str) -> Option<PathBuf> {
    user(&format!("ag-{p}")).map(|u| std::fs::canonicalize(&u.home).unwrap_or(u.home))
}

/// Пользователь ag-*, в чьём доме лежит путь — по написанию или по-настоящему (ссылка из дома владельца туда).
fn agent_of(path: &Path) -> Option<String> {
    let of = |p: &Path| p.to_str()?.strip_prefix("/home/ag-")?.split('/').next().map(String::from);
    // по родителю (сам файл может быть ссылкой агента наружу — писать по нему от владельца нельзя) и по-настоящему
    of(path).or_else(|| of(&real_parent(path))).or_else(|| of(&real(path)))
}

/// Путь для команды от имени агента: в его доме — без раскрытия последней ссылки (её он и трогает), а путь
/// из дома владельца (ссылка ~/.claude.json → дом агента) — настоящий: через дом владельца агент не пройдёт.
fn agent_path(p: &Path) -> PathBuf {
    let rp = real_parent(p);
    if rp.starts_with("/home") && rp.to_string_lossy().starts_with("/home/ag-") { rp } else { real(p) }
}

/// Ссылки раскрыты у папок пути, но не у самого файла (сама ссылка — объект, с которым работаем).
pub fn real_parent(p: &Path) -> PathBuf {
    match (p.parent(), p.file_name()) {
        (Some(d), Some(n)) if !d.as_os_str().is_empty() => real(d).join(n),
        _ => real(p),
    }
}

/// Путь лежит в доме какого-то агента ag-* (его файлы — его правда: ссылкой он покажет куда угодно).
pub fn under_agent(path: &Path) -> bool {
    agent_of(path).is_some()
}

/// Профиль, чей изолированный агент владеет путём (по-настоящему в /home/ag-<профиль>, профиль "isolated").
pub fn owner_of(path: &Path) -> Option<String> {
    agent_of(path).filter(|p| crate::profile::isolated(p))
}

/// Команда от службы (агент изолированного профиля): профиль сокета.
pub fn forced() -> Option<String> {
    std::env::var("NEST_FORCE_PROFILE").ok().filter(|p| !p.is_empty())
}

/// Путь в пределах дома агента (в команде от службы — дома ag-<профиль>; путь в доме какого-то агента — и по
/// ссылкам там же). Только для решений по пути (stat, own_path): содержимое читать через read_untrusted —
/// проверка и отдельное открытие от владельца разнесены во времени (аудит 2, С2).
pub fn may_read(path: &Path) -> bool {
    let p = match forced() { Some(f) => Some(f), None => agent_of(path) };
    match p {
        Some(p) => home_of(&p).is_some_and(|h| within(path, &h)),
        None => true,
    }
}

/// Путь от агента (поле хука, CLAUDE_PROJECT_DIR) в команде от службы: вне его дома — пусто.
pub fn own_path(s: String) -> String {
    if forced().is_some() && !s.is_empty() && !may_read(Path::new(&s)) { String::new() } else { s }
}

/// Команда prog для пути at: в доме изолированного агента — от его имени, umask 007 (env передаётся через
/// env: sudo окружение сбрасывает); иначе — как обычно, от владельца.
pub fn command(at: &Path, prog: &str, env: &[(String, String)]) -> Command {
    as_agent(owner_of(at), prog, env)
}

/// То же по профилю: изолирован — от имени ag-<профиль>, где бы ни лежала папка (плановый запуск бота).
pub fn command_of(profile: &str, prog: &str, env: &[(String, String)]) -> Command {
    as_agent(crate::profile::isolated(profile).then(|| profile.to_string()), prog, env)
}

fn as_agent(p: Option<String>, prog: &str, env: &[(String, String)]) -> Command {
    let Some(p) = p else {
        let mut c = Command::new(prog);
        c.envs(env.iter().cloned());
        return c;
    };
    let mut c = Command::new("sudo");
    // папка владельца агенту закрыта: find и др. ругаются «Failed to restore initial working directory»
    c.current_dir("/");
    c.args(["-n", "-u", &format!("ag-{p}"), "-H", "--", "env"]).args(env.iter().map(|(k, v)| format!("{k}={v}")))
        .args(["sh", "-c", "umask 007; exec \"$@\"", "sh", prog]);
    c
}


/// sh -c script с аргументами: в доме изолированного агента — от его имени (пути — настоящие: через ссылку из
/// дома владельца агент не пройдёт), иначе — от владельца. stdin — data.
pub fn sh(at: &Path, script: &str, args: &[&Path], data: Option<&[u8]>) -> std::io::Result<Vec<u8>> {
    let agent = owner_of(at).is_some();
    let mut c = if agent { command(at, "sh", &[]) } else { Command::new("sh") };
    c.args(["-c", script, "sh"]).args(args.iter().map(|p| if agent { agent_path(p) } else { p.to_path_buf() }));
    c.stdin(if data.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut ch = c.spawn()?;
    if let (Some(d), Some(mut i)) = (data, ch.stdin.take()) { i.write_all(d)?; }
    let o = ch.wait_with_output()?;
    if o.status.success() { return Ok(o.stdout); }
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    let kind = if err.contains("No such file") { std::io::ErrorKind::NotFound } else { std::io::ErrorKind::Other };
    Err(std::io::Error::new(kind, err))
}

/// create_dir_all; в доме изолированного агента — от его имени.
pub fn mkdir(d: &Path) -> std::io::Result<()> {
    if owner_of(d).is_none() { return std::fs::create_dir_all(d); }
    sh(d, "mkdir -p -- \"$1\"", &[d], None).map(|_| ())
}

/// Дописать в конец; в доме изолированного агента — от его имени (ссылкой на чужой файл не дописать).
pub fn append(f: &Path, data: &str) -> std::io::Result<()> {
    if owner_of(f).is_none() {
        return std::fs::OpenOptions::new().create(true).append(true).open(f)?.write_all(data.as_bytes());
    }
    sh(f, "cat >> \"$1\"", &[f], Some(data.as_bytes())).map(|_| ())
}

/// fs::write; в доме изолированного агента — от его имени (файл его, группа ag-*, 660), через временный
/// файл рядом: Claude читает .claude.json и settings.json в любой момент.
pub fn write(f: &Path, data: impl AsRef<[u8]>) -> std::io::Result<()> {
    if owner_of(f).is_none() { return std::fs::write(f, data); }
    sh(f, "cat > \"$1.nest-tmp\" && mv -f -- \"$1.nest-tmp\" \"$1\"", &[f], Some(data.as_ref())).map(|_| ())
}

/// fs::read_to_string; в доме изолированного агента — от его имени: ссылкой на файл владельца агент не
/// получит его текст обратно (nest дописал бы его в файл агента — правила, настройки). Там — только
/// обычный файл (не ссылка, не FIFO), не больше READ_MAX (больше — ошибка, не обрезка: файл потом
/// пишется обратно) и не дольше READ_SECS.
pub fn read(f: &Path) -> std::io::Result<String> {
    let Some(p) = owner_of(f) else { return std::fs::read_to_string(f) };
    let b = read_as(&p, f, READ_MAX + 1, false)?;
    if b.len() as u64 > READ_MAX { return Err(std::io::Error::other(format!("{}: больше {} МБ", f.display(), READ_MAX >> 20))); }
    String::from_utf8(b).map_err(std::io::Error::other)
}

const READ_MAX: u64 = 64 << 20;
const READ_SECS: &str = "10";

/// От чьего имени читать путь, который мог подсунуть агент (аудит 2, С2): в команде от службы — всегда её
/// профиль (путь дал агент); путь в доме какого-то ag-* (по написанию или по-настоящему) — этот агент.
pub fn reader_of(path: &Path) -> Option<String> {
    forced().or_else(|| agent_of(path))
}

/// Первые max байт файла, который мог подсунуть агент (транскрипт, задача бота, настройки проекта, файл
/// входа аккаунта…): в его доме — от его UID (одна проверка и открытие в его процессе: ссылкой он покажет
/// только то, что может прочесть сам), только обычный файл, с таймаутом; у владельца — как обычно.
pub fn read_untrusted(f: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    match reader_of(f) {
        Some(p) => read_as(&p, f, max, false),
        None => { let mut b = Vec::new(); std::fs::File::open(f)?.take(max).read_to_end(&mut b)?; Ok(b) }
    }
}

/// То же, последние max байт (хвост транскрипта).
pub fn read_tail(f: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    match reader_of(f) {
        Some(p) => read_as(&p, f, max, true),
        None => {
            let mut h = std::fs::File::open(f)?;
            let len = h.metadata()?.len();
            h.seek(SeekFrom::Start(len.saturating_sub(max)))?;
            let mut b = Vec::new();
            h.take(max).read_to_end(&mut b)?;
            Ok(b)
        }
    }
}

/// Текст файла агента (read_untrusted), битый UTF-8 — заменой.
pub fn read_text(f: &Path, max: u64) -> Option<String> {
    read_untrusted(f, max).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn read_as(p: &str, f: &Path, max: u64, tail: bool) -> std::io::Result<Vec<u8>> {
    if user(&format!("ag-{p}")).is_none() { return Err(std::io::ErrorKind::NotFound.into()); }
    let script = "[ -f \"$1\" ] && [ ! -L \"$1\" ] || { echo \"$1: No such file\" >&2; exit 1; }; \
                  if [ \"$3\" = tail ]; then exec timeout \"$4\" tail -c \"$2\" -- \"$1\"; fi; exec timeout \"$4\" head -c \"$2\" -- \"$1\"";
    let mut c = as_agent(Some(p.to_string()), "sh", &[]);
    c.args(["-c", script, "sh"]).arg(agent_path(f)).args([max.to_string().as_str(), if tail { "tail" } else { "head" }, READ_SECS]);
    let o = c.stdin(Stdio::null()).stderr(Stdio::piped()).output()?;
    if o.status.success() { return Ok(o.stdout); }
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    let kind = if err.contains("No such file") { std::io::ErrorKind::NotFound } else { std::io::ErrorKind::Other };
    Err(std::io::Error::new(kind, err))
}

/// Удалить файл или ссылку; в доме изолированного агента — от его имени.
pub fn remove(f: &Path) -> std::io::Result<()> {
    if owner_of(f).is_none() { return std::fs::remove_file(f); }
    sh(f, "[ -e \"$1\" ] || [ -L \"$1\" ] || { echo \"$1: No such file\" >&2; exit 1; }; exec rm -f -- \"$1\"", &[f], None).map(|_| ())
}

/// Ссылка link → target; в доме изолированного агента — от его имени (цель — как есть, текстом).
pub fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    if owner_of(link).is_none() { return std::os::unix::fs::symlink(target, link); }
    let script = format!("exec ln -s -- {} \"$1\"", sh_quote(&target.to_string_lossy()));
    sh(link, &script, &[link], None).map(|_| ())
}

/// Команда панели tmux для агента изолированного профиля (NEST_PROFILE в env): от имени ag-<п>, umask 007,
/// в папке dir, со своими XDG_RUNTIME_DIR и шиной (linger — свой systemd --user для scope ccs/cxs).
/// Всё под панелью — в scope менеджера агента (systemd-run --user --scope: тот же pid и pty), а не в
/// session-N.scope владельца: иначе logind/polkit считали бы процесс агента частью активной сессии владельца
/// (allow_active: NetworkManager, udisks, выключение). Менеджера нет — панель не запускается (не в сессию владельца).
/// Профиль не изолирован — None (команда как раньше).
pub fn wrap(name: &str, dir: &str, cmd: &str, env: &[(String, String)]) -> Result<Option<String>, String> {
    let Some(p) = env.iter().find(|(k, _)| k == "NEST_PROFILE").map(|(_, v)| v.as_str()) else { return Ok(None) };
    if !crate::profile::isolated(p) { return Ok(None); }
    let u = user(&format!("ag-{p}")).ok_or_else(|| format!("профиль «{p}» изолирован, а пользователя ag-{p} нет: {}", crate::profile::agent_user_cmd(p)))?;
    let rt = format!("/run/user/{}", u.uid);
    let mut vars = vec![format!("XDG_RUNTIME_DIR={rt}"), format!("DBUS_SESSION_BUS_ADDRESS=unix:path={rt}/bus"), format!("NEST_WS={name}")];
    if !env.iter().any(|(k, _)| k == "PATH") { vars.push("PATH=/usr/local/bin:/usr/bin:/bin".into()); }
    vars.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
    let vars: Vec<String> = vars.iter().map(|v| sh_quote(v)).collect();
    let inner = format!("umask 007; cd {} || exit 1; {cmd}", sh_quote(dir));
    // экран владельца агенту не нужен (DISPLAY/XAUTHORITY sudo-rs пропускает)
    Ok(Some(format!("exec sudo -n -u ag-{p} -H -- env -u DISPLAY -u XAUTHORITY {} systemd-run --user --scope --quiet --collect -- sh -c {}",
                    vars.join(" "), sh_quote(&inner))))
}

/// Есть ли изолированные профили.
pub fn any() -> bool {
    crate::profile::all().iter().any(|p| crate::profile::isolated(&p.name))
}

/// Процессы пользователей ag-* под панелями (pane_pid) — до закрытия сессии tmux. sudo-rs (use_pty) на SIGHUP
/// от закрытой панели шлёт его только своему потомку (sh), а дети sh (ccs → claude) остаются сиротами —
/// их добивает hangup().
pub fn agents_under(panes: &[u32]) -> Vec<(String, u32)> {
    use std::os::unix::fs::MetadataExt;
    if panes.is_empty() { return vec![]; }
    let procs: Vec<(u32, u32, u32)> = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| {
        let pid: u32 = e.file_name().to_str()?.parse().ok()?;
        Some((pid, parent_of(pid), e.metadata().ok()?.uid()))
    }).collect();
    let (mut tree, mut i) = (panes.to_vec(), 0);
    while i < tree.len() {
        let p = tree[i];
        tree.extend(procs.iter().filter(|(_, pp, _)| *pp == p).map(|(c, _, _)| *c));
        i += 1;
    }
    let us = users();
    procs.iter().filter(|(pid, _, _)| tree.contains(pid))
        .filter_map(|(pid, _, uid)| us.iter().find(|u| u.uid == *uid && u.name.starts_with("ag-")).map(|u| (u.name.clone(), *pid)))
        .collect()
}

/// SIGHUP оставшимся (от имени их пользователя — права владельца на это нет).
pub fn hangup(list: &[(String, u32)]) {
    let mut users: Vec<&String> = list.iter().map(|(u, _)| u).collect();
    users.dedup();
    for u in users {
        let pids: Vec<String> = list.iter().filter(|(x, p)| x == u && std::path::Path::new(&format!("/proc/{p}")).exists())
            .map(|(_, p)| p.to_string()).collect();
        if pids.is_empty() { continue; }
        let _ = Command::new("sudo").current_dir("/").args(["-n", "-u", u, "--", "kill", "-HUP"]).args(&pids)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// Для списков (ls, bot list) в команде от службы: показывать только профиль сокета.
pub fn shown(profile: &str) -> bool {
    std::env::var("NEST_FORCE_PROFILE").map_or(true, |f| f == profile)
}

// ---------- клиент ----------

pub fn client(p: &str, argv: &[String]) -> i32 {
    let sock = run_dir().join(format!("{p}.sock"));
    let mut stdin = String::new();
    if matches!(argv.first().map(String::as_str), Some("hook" | "statusline")) {
        let _ = std::io::stdin().read_to_string(&mut stdin);
    }
    let env: Map<String, Value> = PASS_ENV.iter().filter_map(|k| Some((k.to_string(), json!(std::env::var(k).ok()?)))).collect();
    let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let req = json!({"argv": argv, "cwd": cwd, "env": env, "stdin": stdin}).to_string();
    let retry = matches!(argv.first().map(String::as_str), Some("wait" | "last" | "ls"));
    let v = match request(&sock, &req, if retry { RETRY } else { Duration::ZERO }) {
        Ok(b) => serde_json::from_slice::<Value>(&b).unwrap_or(Value::Null),
        Err((false, e)) => {
            eprintln!("nest: нет связи со службой nest владельца ({}): {e} — агенты профиля «{p}» работают через неё \
                       (у владельца: systemctl --user status nest-daemon)", sock.display());
            return 1;
        }
        Err((true, _)) => { eprintln!("nest: служба nest перезапустилась — повтори команду"); return 1; }
    };
    print!("{}", v["out"].as_str().unwrap_or(""));
    eprint!("{}", v["err"].as_str().unwrap_or(if v.is_null() { "nest: служба nest ответила непонятно\n" } else { "" }));
    let _ = std::io::stdout().flush();
    v["code"].as_i64().unwrap_or(1) as i32
}

/// Сколько ждать службу (перезапуск — sudo delyos-install) для команд, которые можно повторить без вреда.
const RETRY: Duration = Duration::from_secs(60);

/// Запрос службе: ответ или (успели ли соединиться, ошибка). Соединение оборвалось без ответа или служба не
/// принимает — до retry повторяем раз в 0.5 с (Duration::ZERO — не повторять: send дважды отправил бы дважды).
fn request(sock: &Path, req: &str, retry: Duration) -> Result<Vec<u8>, (bool, std::io::Error)> {
    let until = Instant::now() + retry;
    let mut said = false;
    loop {
        let r = (|| {
            let mut s = UnixStream::connect(sock).map_err(|e| (false, e))?;
            let mut b = Vec::new();
            s.write_all(req.as_bytes()).and_then(|_| s.shutdown(std::net::Shutdown::Write))
                .and_then(|_| s.read_to_end(&mut b)).map_err(|e| (true, e))?;
            if b.is_empty() { return Err((true, std::io::ErrorKind::UnexpectedEof.into())); }
            Ok(b)
        })();
        if r.is_ok() || Instant::now() >= until { return r; }
        if !said { eprintln!("nest: служба nest не отвечает (перезапуск?) — жду до {} с и повторю", retry.as_secs()); said = true; }
        std::thread::sleep(Duration::from_millis(500));
    }
}

// ---------- проверка команды ----------

pub struct Req { pub argv: Vec<String>, pub cwd: PathBuf, pub env: Vec<(String, String)>, pub stdin: String }

pub fn parse(b: &[u8]) -> Result<Req, String> {
    let v: Value = serde_json::from_slice(b).map_err(|_| "запрос службе nest не разобран".to_string())?;
    let argv = v["argv"].as_array().ok_or("в запросе нет argv")?.iter().map(|x| x.as_str().map(String::from))
        .collect::<Option<Vec<_>>>().ok_or("argv — только строки")?;
    let env = v["env"].as_object().map(|m| m.iter().filter_map(|(k, x)| Some((k.clone(), x.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    let cwd = PathBuf::from(v["cwd"].as_str().unwrap_or("/"));
    let cwd = if cwd.is_absolute() { cwd } else { "/".into() };
    Ok(Req { argv, cwd, env, stdin: v["stdin"].as_str().unwrap_or("").into() })
}

/// Что служба знает о профиле сокета; ws/acc — профиль пространства/аккаунта по имени (None — нет такого).
pub struct Ctx<'a> {
    pub prof: &'a str,
    pub home: PathBuf,     // дом ag-<профиль>: папки — только внутри
    pub cwd: PathBuf,      // папка клиента (для относительных путей)
    pub projects: PathBuf, // папка проектов профиля (nest new без папки)
    pub ws: &'a dyn Fn(&str) -> Option<String>,
    pub acc: &'a dyn Fn(&str) -> Option<String>,
    pub sess: &'a dyn Fn(&str) -> Option<String>, // профиль агента с этим session_id (файл состояния есть)
    pub hop: bool, // можно на другие машины (служба); false — запрос сам пришёл с другой машины: без цепочек
}

impl Ctx<'_> {
    fn own_ws(&self, n: &str) -> Result<(), String> {
        if n.contains('@') { return Err(format!("«{n}»: имя@машина — только send, wait, last, kill, sleep, wake")); }
        // существование чужого не выдаём: «нет» — и для чужого профиля
        match crate::ws::valid_name(n).then(|| (self.ws)(n)).flatten() {
            Some(p) if p == self.prof => Ok(()),
            _ => Err(format!("нет пространства «{n}» в профиле «{}»", self.prof)),
        }
    }
    /// Своё пространство здесь или «имя@машина»: там его проверит nest той машины (from_remote) — как здесь.
    fn own_ws_or_there(&self, n: &str) -> Result<(), String> {
        match n.rsplit_once('@') {
            Some((w, h)) => { self.there(h)?; if crate::ws::valid_name(w) { Ok(()) } else { Err(format!("плохое имя «{w}»")) } }
            None => self.own_ws(n),
        }
    }
    /// Другая машина: только из службы (не дальше с той машины) и только имя машины (адрес — из hosts.json владельца).
    fn there(&self, h: &str) -> Result<(), String> {
        if !self.hop { return Err("запрос уже пришёл с другой машины — дальше на машины не ходит".into()); }
        if crate::remote::valid_name(h) { Ok(()) } else { Err(format!("плохое имя машины «{h}»")) }
    }
    fn own_acc(&self, a: &str) -> Result<(), String> {
        if (self.acc)(a).as_deref() == Some(self.prof) { Ok(()) } else { Err(format!("аккаунт «{a}» — не профиля «{}»", self.prof)) }
    }
    /// Папка → абсолютный путь внутри дома агента («~» — дом агента).
    fn inside(&self, d: &str) -> Result<String, String> {
        let p = match d.strip_prefix('~') {
            Some(r) if r.is_empty() || r.starts_with('/') => self.home.join(r.trim_start_matches('/')),
            _ => self.cwd.join(d),
        };
        if !within(&p, &self.home) {
            return Err(format!("папка {d} — вне {}", self.home.display()));
        }
        Ok(real(&p).to_string_lossy().into_owned())
    }
    /// stdin хука и строки статуса: сессия — только своего профиля (иначе агент подделал бы статус и
    /// ответ чужого агента); путевые поля (cwd, *_path, *_dir…) вне дома агента — выкинуть: nest владельца
    /// читает по ним файлы (транскрипт — цепочка продолжений, лимиты Codex).
    fn hook_stdin(&self, stdin: &str) -> Result<String, String> {
        let Ok(mut v) = serde_json::from_str::<Value>(stdin) else { return Ok(String::new()) };
        let sid = v["session_id"].as_str().unwrap_or("");
        if !sid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err("session_id — только буквы, цифры и «-»".into());
        }
        if (self.sess)(sid).is_some_and(|p| p != self.prof) {
            return Err(format!("сессия {sid} — не профиля «{}»", self.prof));
        }
        clean_paths(&mut v, &self.home);
        Ok(v.to_string())
    }
}

fn path_key(k: &str) -> bool {
    k == "cwd" || k.ends_with("_path") || k.ends_with("_dir") || k.ends_with("_dirs")
}

/// Путевые поля вне home — долой (в массивах — такие строки). tool_input/tool_response не трогаем: это
/// только текст для «разрешить …?», файлов по ним nest не читает.
fn clean_paths(v: &mut Value, home: &Path) {
    match v {
        Value::Object(m) => {
            let bad = |x: &Value| x.as_str().is_some_and(|s| !within(Path::new(s), home));
            m.retain(|k, x| !(path_key(k) && bad(x)));
            for (k, x) in m.iter_mut() {
                if path_key(k) { if let Value::Array(a) = x { a.retain(|s| !bad(s)); } }
                if k != "tool_input" && k != "tool_response" { clean_paths(x, home); }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| clean_paths(x, home)),
        _ => {}
    }
}

/// Разрешена ли команда агенту профиля c.prof. Ok — argv (папки — абсолютные, gc — с --profile) и
/// окружение для nest владельца: проверенные переменные клиента + NEST_PROFILE/NEST_FORCE_PROFILE.
pub fn check(c: &Ctx, argv: &[String], env: &[(String, String)], stdin: &str) -> Result<Checked, String> {
    let a: Vec<&str> = argv.iter().map(String::as_str).collect();
    let mut out = argv.to_vec();
    let input = if matches!(a.first(), Some(&("hook" | "statusline"))) { c.hook_stdin(stdin)? } else { String::new() };
    match a.as_slice() {
        [] => return Err("экран nest — только у владельца".into()),
        [x, ..] if INTERACTIVE.contains(x) => return Err(format!("«nest {x}» — окно или экран, только у владельца")),
        ["hook"] | ["statusline"] => c.own_acc("claude")?,
        ["hook", k @ ("claude" | "codex")] => c.own_acc(k)?,
        ["hook", "claude" | "codex", "--account", acc] | ["statusline", "--account", acc] => c.own_acc(acc)?,
        ["ls"] | ["ls", "--json"] | ["bot", "list"] | ["bots"] => {}
        ["ls", "--on", h] | ["ls", "--json", "--on", h] => c.there(h)?,
        ["send", n, _, ..] | ["wait", n] | ["wait", n, "--timeout", _] | ["last", n]
        | ["kill" | "sleep" | "wake", n] => c.own_ws_or_there(n)?,
        ["bot", "every", b, _, _, ..] | ["bot", "jobs" | "tidy", b] | ["bot", "off" | "last", b, _] => c.own_ws(b)?,
        ["new", name, rest @ ..] => {
            // --on: папку, аккаунт и имя проверит nest той машины (from_remote) — по её дому ag-<профиль>
            let on = rest.iter().take_while(|x| **x != "--").any(|x| *x == "--on");
            if !on && (c.ws)(name).is_some() { return Err(format!("имя «{name}» занято")); }
            out = vec!["new".into(), name.to_string()];
            let (mut i, mut dir) = (0, false);
            while i < rest.len() {
                let val = || rest.get(i + 1).copied().ok_or_else(|| format!("{} — без значения", rest[i]));
                match rest[i] {
                    "--wt" | "--worktree" => out.push(rest[i].into()),
                    "--on" => c.there(val()?)?,
                    "--profile" if val()? != c.prof => return Err(format!("профиль — только «{}»", c.prof)),
                    "--account" if !on => c.own_acc(val()?)?,
                    // своя команда (Kind::Cmd) — сырая строка в панели мимо ccs/cxs: агентам — только Claude и Codex
                    "--agent" if !matches!(crate::agents::Kind::parse(val()?), crate::agents::Kind::Claude | crate::agents::Kind::Codex) =>
                        return Err("агент — только claude или codex".into()),
                    // модель — тот же белый список, что у nest new (agents::valid_model); агент — проверит create
                    "--model" if !crate::agents::valid_model(val()?, None) => return Err("модель — opus|sonnet|haiku|fable, claude-… или gpt-…".into()),
                    "--agent" | "--profile" | "--account" | "--model" => {}
                    "--" => { out.extend(rest[i..].iter().map(|s| s.to_string())); break; }
                    d => { out.push(if on { d.to_string() } else { c.inside(d)? }); dir = true; i += 1; continue; }
                }
                if matches!(rest[i], "--agent" | "--profile" | "--account" | "--model" | "--on") {
                    out.extend([rest[i].to_string(), val()?.to_string()]);
                    i += 1;
                }
                i += 1;
            }
            if !dir && !on { c.inside(&c.projects.to_string_lossy())?; }
        }
        ["gc", rest @ ..] => {
            let mut it = rest.iter();
            let mut prof = false;
            while let Some(x) = it.next() {
                match *x {
                    "--dry-run" | "-n" => {}
                    "--only" => c.own_ws(it.next().ok_or("--only без имени")?)?,
                    "--profile" if it.next() == Some(&c.prof) => prof = true,
                    _ => return Err(format!("nest gc [--dry-run] [--only <имя>] (профиль — только «{}»)", c.prof)),
                }
            }
            if !prof { out.extend(["--profile".into(), c.prof.to_string()]); }
        }
        // расход токенов — только своего профиля (и своих ботов/пространств)
        ["usage", rest @ ..] => {
            let mut it = rest.iter();
            let mut prof = false;
            while let Some(x) = it.next() {
                match *x {
                    "--profile" if it.next() == Some(&c.prof) => prof = true,
                    "--bot" | "--ws" => c.own_ws(it.next().ok_or("--bot/--ws без имени")?)?,
                    "--days" if it.next().is_some_and(|d| d.parse::<u32>().is_ok()) => {}
                    "--by" if matches!(it.next(), Some(&("bot" | "ws" | "repo" | "day" | "model"))) => {}
                    _ => return Err(format!("nest usage [--bot Б | --ws имя] [--days N] [--by bot|ws|repo|day|model] (профиль — только «{}»)", c.prof)),
                }
            }
            if !prof { out.extend(["--profile".into(), c.prof.to_string()]); }
        }
        [x, ..] => return Err(format!("«nest {x}» агенту изолированного профиля недоступна (можно: {ALLOWED})")),
    }
    let mut e = Vec::new();
    for (k, v) in env {
        let owner = match k.as_str() {
            "NEST_WS" => crate::ws::valid_name(v).then(|| (c.ws)(v)).flatten(),
            "NEST_ACCOUNT" => (c.acc)(v),
            "CLAUDE_CODE_SESSION_KIND" => { e.push((k.clone(), v.clone())); continue; }
            // корень проекта агента — nest пишет его в состояние (а потом по нему ищет историю): только свой дом
            "CLAUDE_PROJECT_DIR" => { if within(Path::new(v), &c.home) { e.push((k.clone(), v.clone())); } continue; }
            _ => continue, // NEST_PROFILE и прочее — не берём: профиль = профиль сокета
        };
        match owner {
            Some(p) if p == c.prof => e.push((k.clone(), v.clone())),
            Some(_) => return Err(format!("{k}={v} — не профиля «{}»", c.prof)),
            None => {} // нет такого — не передаём
        }
    }
    e.push(("NEST_PROFILE".into(), c.prof.into()));
    e.push(("NEST_FORCE_PROFILE".into(), c.prof.into()));
    Ok((out, e, input))
}

/// Проверенные argv, окружение и stdin для nest владельца.
pub type Checked = (Vec<String>, Vec<(String, String)>, String);

// ---------- служба ----------

/// uid и pid собеседника (SO_PEERCRED).
pub(crate) fn peer(s: &UnixStream) -> Option<(u32, u32)> {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct Ucred { pid: i32, uid: u32, gid: u32 }
    extern "C" { fn getsockopt(fd: i32, level: i32, name: i32, val: *mut std::ffi::c_void, len: *mut u32) -> i32; }
    let mut c = Ucred { pid: 0, uid: u32::MAX, gid: u32::MAX };
    let mut len = std::mem::size_of::<Ucred>() as u32;
    // SOL_SOCKET = 1, SO_PEERCRED = 17 (Linux)
    let r = unsafe { getsockopt(s.as_raw_fd(), 1, 17, &mut c as *mut Ucred as *mut std::ffi::c_void, &mut len) };
    (r == 0 && c.pid > 0).then_some((c.pid as u32, c.uid))
}

fn parent_of(pid: u32) -> u32 {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
        .and_then(|s| s.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()).unwrap_or(0)
}

fn reply(s: &mut UnixStream, code: i32, out: &str, err: &str) {
    let _ = s.set_write_timeout(Some(WRITE_FOR)); // клиент не читает — поток не висит
    let _ = s.write_all(json!({"code": code, "out": out, "err": err}).to_string().as_bytes());
}

/// Клиент закрыл соединение (POLLHUP/POLLERR): запрос он уже дописал (shutdown на запись), значит ушёл совсем.
fn gone(s: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct PollFd { fd: i32, events: i16, revents: i16 }
    extern "C" { fn poll(fds: *mut PollFd, n: u64, timeout: i32) -> i32; }
    let mut p = PollFd { fd: s.as_raw_fd(), events: 0, revents: 0 };
    unsafe { poll(&mut p, 1, 0) > 0 && p.revents & (0x8 | 0x10) != 0 } // POLLERR | POLLHUP
}

pub fn daemon() -> i32 {
    let profs: Vec<String> = crate::profile::all().into_iter().map(|p| p.name).filter(|p| crate::profile::isolated(p)).collect();
    if profs.is_empty() {
        println!("nest daemon: изолированных профилей нет — служба не нужна");
        return 0;
    }
    // не current_exe: после обновления nest (install.sh) команды выполнит уже новый бинарник
    let exe = PathBuf::from(crate::util::nest_bin());
    let mut threads = Vec::new();
    for p in profs {
        match listen(&p) {
            Ok((l, uid)) => {
                println!("nest daemon: профиль «{p}» — {}", run_dir().join(format!("{p}.sock")).display());
                let exe = exe.clone();
                threads.push(std::thread::spawn(move || serve(l, p, uid, exe)));
            }
            Err(e) => eprintln!("nest daemon: «{p}»: {e}"),
        }
    }
    if threads.is_empty() { return 1; }
    for t in threads { let _ = t.join(); }
    0
}

fn listen(p: &str) -> Result<(UnixListener, u32), String> {
    use std::os::unix::fs::PermissionsExt;
    let u = user(&format!("ag-{p}")).ok_or_else(|| format!("нет пользователя ag-{p} ({})", crate::profile::agent_user_cmd(p)))?;
    let path = run_dir().join(format!("{p}.sock"));
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let r = std::os::unix::fs::chown(&path, None, Some(u.gid))
        .map_err(|e| format!("группа ag-{p} для {}: {e} — владелец в группе ag-{p}? (перевойди в систему, \
                              потом systemctl --user restart nest-daemon)", path.display()))
        .and_then(|_| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).map_err(|e| e.to_string()));
    if let Err(e) = r { let _ = std::fs::remove_file(&path); return Err(e); }
    Ok((l, u.uid))
}

fn serve(l: UnixListener, p: String, uid: u32, exe: PathBuf) {
    let busy = Arc::new(AtomicUsize::new(0)); // пул этого профиля
    for mut s in l.incoming().flatten() {
        if busy.load(Ordering::SeqCst) >= MAX_CONN {
            reply(&mut s, 1, "", "nest: служба nest занята — попробуй позже\n");
            continue;
        }
        busy.fetch_add(1, Ordering::SeqCst);
        let (p, exe, busy) = (p.clone(), exe.clone(), busy.clone());
        std::thread::spawn(move || { handle(s, &p, uid, &exe); busy.fetch_sub(1, Ordering::SeqCst); });
    }
}

/// Запрос до EOF: не больше MAX_REQ и не дольше READ_FOR целиком (а не на каждое чтение).
fn read_req(mut s: &UnixStream) -> Option<Vec<u8>> {
    let end = Instant::now() + READ_FOR;
    let mut b = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        let left = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
        s.set_read_timeout(Some(left)).ok()?;
        match s.read(&mut buf) {
            Ok(0) => return Some(b),
            Ok(n) if (b.len() + n) as u64 <= MAX_REQ => b.extend_from_slice(&buf[..n]),
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// Срок команды: nest wait — его таймаут (по умолчанию 3600) + запас, остальное — RUN_FOR.
fn run_for(argv: &[String]) -> Duration {
    if argv.first().map(String::as_str) != Some("wait") { return RUN_FOR; }
    let t = argv.windows(2).find(|w| w[0] == "--timeout").and_then(|w| w[1].parse::<u64>().ok()).unwrap_or(3600);
    Duration::from_secs(t.min(86400) + 30)
}

fn handle(mut s: UnixStream, p: &str, uid: u32, exe: &Path) {
    let Some((pid, puid)) = peer(&s) else { return };
    if puid != uid {
        reply(&mut s, 2, "", &format!("nest: сокет профиля «{p}» — только для ag-{p}\n"));
        return;
    }
    let Some(b) = read_req(&s) else { return };
    let (code, out, err) = match parse(&b).and_then(|r| { let x = verdict(p, &r, true)?; Ok((r, x)) }) {
        Err(e) => (2, String::new(), format!("nest: {e}\n")),
        Ok((_, (argv, env, stdin))) => exec(exe, &argv, &env, &stdin, parent_of(pid), run_for(&argv), &|| gone(&s)),
    };
    if gone(&s) { return; }
    reply(&mut s, code, &out, &err);
}

/// hop — запрос от клиента этой машины (можно дальше на машины); false — пришёл с другой (from_remote):
/// папки относительно дома агента, его cwd там ничего не значит.
fn verdict(p: &str, r: &Req, hop: bool) -> Result<Checked, String> {
    let home = user(&format!("ag-{p}")).ok_or(format!("нет пользователя ag-{p}"))?.home;
    let home = std::fs::canonicalize(&home).unwrap_or(home);
    let ws = |n: &str| crate::reg::load(n).map(|w| w.profile_name());
    let acc = |n: &str| crate::profile::account(n).map(|a| a.profile);
    let sess = |s: &str| crate::state::load(s).map(|a| a.profile());
    let c = Ctx { prof: p, cwd: if hop { r.cwd.clone() } else { home.clone() }, home,
                  projects: crate::util::expand(&crate::profile::get(p).projects), ws: &ws, acc: &acc, sess: &sess, hop };
    check(&c, &r.argv, &r.env, &r.stdin)
}

/// Подкоманды, которые nest отсюда шлёт на другие машины (main: new --on, ls --on, имя@машина).
const REMOTE_CMDS: [&str; 8] = ["ls", "new", "send", "wait", "last", "kill", "sleep", "wake"];

/// Пускать ли сюда запрос агента профиля p с другой машины (до проверки самой команды).
fn remote_gate(host: &str, p: &str, exists: bool, isolated: bool, argv: &[String]) -> Result<(), String> {
    if !exists { return Err(format!("на «{host}» нет профиля «{p}»")); }
    // не изолирован — его агенты здесь работают от владельца: «только своё» держать нечем
    if !isolated { return Err(format!("на «{host}» профиль «{p}» ещё не перенесён к ag-{p} (nest migrate {p})")); }
    match argv.first() {
        Some(x) if REMOTE_CMDS.contains(&x.as_str()) => Ok(()),
        _ => Err(format!("с другой машины агенту профиля «{p}» — только: {}", REMOTE_CMDS.join(", "))),
    }
}

/// `nest --as-agent <п> …` — команда агента профиля п с другой машины. Пометку ставит nest владельца той машины
/// сам (remote::ssh_argv, команда от службы — iso::forced), агент её argv'ом не передаст (check: «--as-agent»
/// нет в белом списке). Здесь — та же проверка, что у службы для клиента ag-<п> этой машины (свои пространства,
/// папки в доме ag-<п> здесь, агент claude|codex), без машин дальше, и тот же запуск (сроки, предел вывода).
pub fn from_remote(p: &str, argv: &[String]) -> i32 {
    let req = Req { argv: argv.to_vec(), cwd: PathBuf::new(), env: vec![], stdin: String::new() };
    let r = remote_gate(&crate::remote::hostname(), p, crate::profile::exists(p), crate::profile::isolated(p), argv)
        .and_then(|_| verdict(p, &req, false));
    let (code, out, err) = match r {
        Err(e) => (2, String::new(), format!("nest: {e}\n")),
        Ok((argv, env, _)) => exec(&PathBuf::from(crate::util::nest_bin()), &argv, &env, "", std::process::id(), run_for(&argv), &|| false),
    };
    print!("{out}");
    eprint!("{err}");
    code
}

/// nest владельца с проверенными argv и env. NEST_PEER_PPID — родитель клиента (hook ищет от него процесс агента).
/// Команда — в своей группе процессов: срок вышел, клиент ушёл или вывод больше MAX_OUT — группа снимается (SIGKILL).
fn exec(exe: &Path, argv: &[String], env: &[(String, String)], stdin: &str, ppid: u32, limit: Duration, left: &dyn Fn() -> bool) -> (i32, String, String) {
    use std::os::unix::process::CommandExt;
    extern "C" { fn kill(pid: i32, sig: i32) -> i32; }
    let mut c = Command::new(exe);
    c.args(argv).current_dir("/").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    for k in PASS_ENV.iter().chain(&["NEST_FORCE_PROFILE", "NEST_PEER_PPID"]) { c.env_remove(k); }
    c.envs(env.iter().cloned()).env("NEST_PEER_PPID", ppid.to_string());
    let mut ch = match c.spawn() { Ok(ch) => ch, Err(e) => return (1, String::new(), format!("nest: {e}\n")) };
    let pg = ch.id() as i32;
    let input = (ch.stdin.take(), stdin.as_bytes().to_vec());
    std::thread::spawn(move || { if let (Some(mut i), d) = input { let _ = i.write_all(&d); } });
    let big = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let grab = |r: Option<Box<dyn Read + Send>>| { let big = big.clone(); std::thread::spawn(move || {
        let mut b = vec![];
        if let Some(r) = r { let _ = r.take(MAX_OUT + 1).read_to_end(&mut b); }
        if b.len() as u64 > MAX_OUT { big.store(true, Ordering::SeqCst); b.truncate(MAX_OUT as usize); }
        b
    }) };
    let (o, e) = (grab(ch.stdout.take().map(|x| Box::new(x) as _)), grab(ch.stderr.take().map(|x| Box::new(x) as _)));
    let end = Instant::now() + limit;
    let why = loop {
        match ch.try_wait() {
            Ok(Some(_)) => break None,
            Err(e) => break Some(format!("{e}")),
            Ok(None) => {}
        }
        if Instant::now() >= end { break Some(format!("команда не уложилась в {} с — снята", limit.as_secs())); }
        if big.load(Ordering::SeqCst) { break Some(format!("вывод больше {} МБ — команда снята", MAX_OUT >> 20)); }
        if left() { break Some("клиент ушёл — команда снята".into()); }
        std::thread::sleep(Duration::from_millis(100));
    };
    if why.is_some() { unsafe { kill(-pg, 9); } }
    let st = ch.wait();
    let (o, e) = (o.join().unwrap_or_default(), e.join().unwrap_or_default());
    // читатель мог закрыть трубу раньше, чем цикл увидел флаг (команда умерла от SIGPIPE)
    let why = why.or_else(|| big.load(Ordering::SeqCst).then(|| format!("вывод больше {} МБ — команда снята", MAX_OUT >> 20)));
    let (o, e) = (String::from_utf8_lossy(&o).into_owned(), String::from_utf8_lossy(&e).into_owned());
    match (why, st) {
        (Some(w), _) => (1, o, format!("{e}nest: {w}\n")),
        (None, Ok(s)) => (s.code().unwrap_or(1), o, e),
        (None, Err(x)) => (1, o, format!("{e}nest: {x}\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> { s.iter().map(|x| x.to_string()).collect() }

    #[test]
    fn request_after_restart() {
        // служба: первое соединение обрывает без ответа, сокет пропадает на 1 с (перезапуск), потом отвечает
        let d = std::env::temp_dir().join(format!("nest-req-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let sock = d.join("p.sock");
        let serve = |sock: PathBuf, drops: usize| std::thread::spawn(move || {
            for _ in 0..drops {
                let l = UnixListener::bind(&sock).unwrap();
                let (mut s, _) = l.accept().unwrap();
                let _ = s.read_to_end(&mut Vec::new());
                drop((s, l));
                let _ = std::fs::remove_file(&sock);
                std::thread::sleep(Duration::from_secs(1));
            }
            let l = UnixListener::bind(&sock).unwrap();
            let (mut s, _) = l.accept().unwrap();
            let _ = s.read_to_end(&mut Vec::new());
            s.write_all(br#"{"code":0,"out":"ok"}"#).unwrap();
        });
        let t = serve(sock.clone(), 1);
        while !sock.exists() { std::thread::sleep(Duration::from_millis(20)); }
        assert_eq!(request(&sock, "{}", Duration::from_secs(10)).unwrap(), br#"{"code":0,"out":"ok"}"#);
        t.join().unwrap();
        std::fs::remove_file(&sock).unwrap();
        // без повтора: оборвалось — (true, …), службы нет — (false, …)
        let t = serve(sock.clone(), 1);
        while !sock.exists() { std::thread::sleep(Duration::from_millis(20)); }
        assert!(matches!(request(&sock, "{}", Duration::ZERO), Err((true, _))));
        assert!(matches!(request(&d.join("nope.sock"), "{}", Duration::ZERO), Err((false, _))));
        // сначала старый сокет должен пропасть (служба «перезапускается»), иначе попадём в закрытый
        while sock.exists() { std::thread::sleep(Duration::from_millis(20)); }
        while !sock.exists() { std::thread::sleep(Duration::from_millis(20)); }
        request(&sock, "{}", Duration::ZERO).unwrap();
        t.join().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    fn run_in(argv: &[&str], env: &[(&str, &str)], stdin: &str) -> Result<Checked, String> {
        run_hop(argv, env, stdin, true)
    }

    /// hop=false — так проверяет nest другой машины запрос, пришедший оттуда (from_remote)
    fn run_hop(argv: &[&str], env: &[(&str, &str)], stdin: &str, hop: bool) -> Result<Checked, String> {
        let ws = |n: &str| match n { "mine" | "mybot" => Some("neorbia".into()), "his" | "hisbot" => Some("deellay".into()), _ => None };
        let acc = |n: &str| match n { "n-claude" => Some("neorbia".into()), "claude" | "codex" => Some("deellay".into()), _ => None };
        let sess = |n: &str| match n { "s-mine" => Some("neorbia".into()), "s-his" => Some("deellay".into()), _ => None };
        let c = Ctx { prof: "neorbia", home: "/home/ag-neorbia".into(), cwd: "/home/ag-neorbia/projects/x".into(),
                      projects: "/home/ag-neorbia/projects".into(), ws: &ws, acc: &acc, sess: &sess, hop };
        let env: Vec<(String, String)> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        check(&c, &v(argv), &env, stdin)
    }

    fn run(argv: &[&str], env: &[(&str, &str)]) -> Result<(Vec<String>, Vec<(String, String)>), String> {
        run_in(argv, env, "").map(|(a, e, _)| (a, e))
    }

    fn hook(stdin: &str) -> Result<Value, String> {
        run_in(&["hook", "claude", "--account", "n-claude"], &[], stdin).map(|(_, _, i)| serde_json::from_str(&i).unwrap())
    }

    #[test]
    fn hook_paths() {
        // чужой транскрипт (владельца) и папки вне дома агента — выкинуты; свои — остаются
        let v = hook(r#"{"session_id":"s-new","transcript_path":"/home/deellay/.claude/projects/-home-deellay/x.jsonl",
            "cwd":"/home/deellay","agent_transcript_path":"/home/ag-neorbia/../deellay/y.jsonl",
            "workspace":{"current_dir":"/etc","project_dir":"/home/ag-neorbia/p","added_dirs":["/home/ag-deellay","/home/ag-neorbia/q"]},
            "tool_input":{"file_path":"/etc/passwd"}}"#).unwrap();
        assert!(v.get("transcript_path").is_none() && v.get("cwd").is_none() && v.get("agent_transcript_path").is_none(), "{v}");
        assert!(v["workspace"].get("current_dir").is_none());
        assert_eq!(v["workspace"]["project_dir"], "/home/ag-neorbia/p");
        assert_eq!(v["workspace"]["added_dirs"], serde_json::json!(["/home/ag-neorbia/q"]));
        assert_eq!(v["tool_input"]["file_path"], "/etc/passwd"); // только текст для «разрешить …?»
        let v = hook(r#"{"session_id":"s-mine","transcript_path":"/home/ag-neorbia/.claude/projects/p/s-mine.jsonl","cwd":"/home/ag-neorbia/p"}"#).unwrap();
        assert_eq!(v["transcript_path"], "/home/ag-neorbia/.claude/projects/p/s-mine.jsonl");
        assert_eq!(v["cwd"], "/home/ag-neorbia/p");
        // чужая сессия (подделать статус и ответ агента владельца) и мусор в session_id — отказ
        assert!(hook(r#"{"session_id":"s-his"}"#).is_err());
        assert!(hook(r#"{"session_id":"../workspaces/his"}"#).is_err());
        assert!(run_in(&["statusline", "--account", "n-claude"], &[], r#"{"session_id":"s-his"}"#).is_err());
        // корень проекта из окружения — только свой дом
        let (_, e, _) = run_in(&["ls"], &[("CLAUDE_PROJECT_DIR", "/home/deellay/projects")], "").unwrap();
        assert!(!e.iter().any(|(k, _)| k == "CLAUDE_PROJECT_DIR"));
        let (_, e, _) = run_in(&["ls"], &[("CLAUDE_PROJECT_DIR", "/home/ag-neorbia/p")], "").unwrap();
        assert!(e.iter().any(|(k, _)| k == "CLAUDE_PROJECT_DIR"));
    }

    #[test]
    fn calendar_no_newline() {
        assert!(crate::bots::calendar("*-*-* 09:00\nExecStartPre=/bin/true").is_err());
    }

    #[test]
    fn symlink_escape() {
        let t = std::env::temp_dir().join(format!("iso-test-{}", std::process::id()));
        let home = t.join("home");
        std::fs::create_dir_all(home.join("d")).unwrap();
        let _ = std::os::unix::fs::symlink("/etc", home.join("link"));
        let home = std::fs::canonicalize(&home).unwrap();
        assert!(within(&home.join("d/new.jsonl"), &home));
        assert!(!within(&home.join("link/passwd"), &home));      // ссылка наружу
        assert!(!within(&home.join("link/nope/x.jsonl"), &home)); // и через несуществующий хвост
        assert!(!within(&home.join("d/../../x"), &home));
        assert!(!within(Path::new("rel/x"), &home));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn whitelist() {
        for ok in [&["ls"][..], &["ls", "--json"], &["send", "mine", "привет"], &["wait", "mine", "--timeout", "5"],
                   &["last", "mine"], &["kill", "mine"], &["sleep", "mine"], &["wake", "mine"], &["bot", "jobs", "mybot"],
                   &["bot", "every", "mybot", "будни 09:00", "сводка"], &["bot", "off", "mybot", "1"], &["bot", "list"], &["bot", "tidy", "mybot"],
                   &["hook", "claude", "--account", "n-claude"], &["statusline", "--account", "n-claude"], &["new", "w"],
                   &["new", "w", "--model", "opus"], &["new", "w", "--agent", "codex", "--model", "gpt-6.2-sol"],
                   &["usage"], &["usage", "--bot", "mybot", "--days", "30", "--by", "day"], &["usage", "--ws", "mine", "--profile", "neorbia"]] {
            assert!(run(ok, &[]).is_ok(), "{ok:?}: {:?}", run(ok, &[]));
        }
        // модель — дальше как есть; usage — всегда со своим профилем
        assert_eq!(run(&["new", "w", "--model", "claude-sonnet-5-5", "--", "x"], &[]).unwrap().0,
                   v(&["new", "w", "--model", "claude-sonnet-5-5", "--", "x"]));
        assert_eq!(run(&["usage", "--by", "model"], &[]).unwrap().0, v(&["usage", "--by", "model", "--profile", "neorbia"]));
        for bad in [&[][..], &["open", "mine"], &["attach", "mine"], &["atlas"], &["rules"], &["setup"], &["profile", "list"],
                    &["mcp", "run", "x"], &["run", "mybot", "1"], &["account", "use", "mine", "x"], &["sync"], &["docker"]] {
            assert!(run(bad, &[]).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn foreign() {
        for bad in [&["send", "his", "x"][..], &["last", "his"], &["kill", "nope"], &["bot", "jobs", "hisbot"],
                    &["bot", "tidy", "hisbot"], &["bot", "tidy", "mybot", "--fg"], &["bot", "tidy", "--all"],
                    &["hook"], &["hook", "claude"], &["hook", "codex"], &["hook", "claude", "--account", "claude"],
                    &["statusline"], &["new", "his"], &["new", "w", "--profile", "deellay"], &["new", "w", "--account", "claude"],
                    &["new", "w", "/home/deellay/projects"], &["new", "w", "../../../deellay"], &["new", "w", "--on", "-oX"],
                    &["new", "w", "--on"], &["send", "../x@pc", "y"], &["send", "w@PC;id", "y"], &["bot", "jobs", "b@pc"],
                    &["gc", "--only", "w@pc"], &["ls", "--on", "a b"], &["--as-agent", "neorbia", "ls"],
                    &["--as-agent", "deellay", "send", "his", "x"],
                    &["new", "w", "/home/ag-neorbia-x"], &["gc", "--profile", "deellay"], &["gc", "--only", "his"], &["last", "../x"],
                    &["new", "w", "--agent", "sh -c 'nmcli'"], &["new", "w", "--agent", "cmd:bash"], &["new", "w", "--agent"],
                    &["new", "w", "--model"], &["new", "w", "--model", "opus; id"], &["new", "w", "--model", "--dangerously-skip-permissions"],
                    &["new", "w", "--model", "o3"], &["usage", "--profile", "deellay"], &["usage", "--profile"], &["usage", "--bot", "hisbot"],
                    &["usage", "--ws", "his"], &["usage", "--days", "x"], &["usage", "--by", "account"], &["usage", "--json"]] {
            let r = run(bad, &[]);
            assert!(r.is_err(), "{bad:?}: {r:?}");
        }
        // одинаковый отказ для чужого и несуществующего
        assert_eq!(run(&["last", "his"], &[]).unwrap_err(), run(&["last", "nope"], &[]).unwrap_err().replace("nope", "his"));
        assert!(run(&["ls"], &[("NEST_WS", "his")]).is_err());
        assert!(run(&["ls"], &[("NEST_ACCOUNT", "claude")]).is_err());
    }

    #[test]
    fn other_machines() {
        // из службы: имя@машина и --on — пропускаются как есть (папку, имя и аккаунт проверит та машина)
        for ok in [&["send", "w@pc", "x"][..], &["wait", "w@pc", "--timeout", "5"], &["last", "w@pc"], &["kill", "w@pc"],
                   &["ls", "--on", "pc"], &["ls", "--json", "--on", "pc"]] {
            assert_eq!(run(ok, &[]).unwrap().0, v(ok), "{ok:?}");
        }
        let a = ["new", "his", "/home/deellay/x", "--on", "pc", "--account", "claude", "--", "задача", "--on", "zz"];
        let (out, e) = run(&a, &[]).unwrap();
        assert_eq!(out, v(&a));
        assert!(e.contains(&("NEST_FORCE_PROFILE".into(), "neorbia".into()))); // по нему remote.rs ставит пометку
        // и там — те же ограничения профиля
        assert!(run(&["new", "w", "--on", "pc", "--profile", "deellay"], &[]).is_err());
        assert!(run(&["new", "w", "--on", "pc", "--agent", "cmd:bash"], &[]).is_err());
        // на той машине (hop=false): дальше — никуда; остальное — как у клиента этой машины
        for bad in [&["new", "w", "--on", "pc2"][..], &["send", "w@pc2", "x"], &["wait", "w@pc2"], &["ls", "--on", "pc2"],
                    &["new", "w", "/home/deellay/p"], &["new", "w", "../x"], &["new", "w", "--agent", "cmd:sh"], &["send", "his", "x"],
                    &["new", "mine"], &["new", "w", "--account", "claude"]] {
            assert!(run_hop(bad, &[], "", false).is_err(), "{bad:?}");
        }
        // папки — от дома агента той машины (его cwd здесь ничего не значит; в тесте cwd = …/projects/x)
        assert_eq!(run_hop(&["new", "w", "~/p"], &[], "", false).unwrap().0, v(&["new", "w", "/home/ag-neorbia/p"]));
        assert!(run_hop(&["send", "mine", "x"], &[], "", false).is_ok());
        // ответить на запрос в окне агента — только владелец: агент не разрешает сам себе
        assert!(run_hop(&["answer", "mine", "0123456789abcdef", "yes"], &[], "", false).is_err());
        assert!(run_hop(&["dialog", "mine"], &[], "", false).is_err());
        // ворота той машины: профиль есть и изолирован, подкоманда — из тех, что nest шлёт на машины
        let g = |exists, iso, a: &[&str]| remote_gate("pc", "neorbia", exists, iso, &v(a));
        assert!(g(false, false, &["ls"]).unwrap_err().contains("нет профиля «neorbia»"));
        assert!(g(true, false, &["ls"]).unwrap_err().contains("ещё не перенесён к ag-neorbia"));
        assert!(g(true, true, &["hook", "claude"]).is_err() && g(true, true, &["gc"]).is_err() && g(true, true, &[]).is_err());
        assert!(g(true, true, &["new", "w"]).is_ok());
    }

    #[test]
    fn rewrites() {
        let (a, e) = run(&["new", "w", ".", "--wt", "--account", "n-claude", "--", "сделай", "--profile", "deellay"],
                         &[("NEST_WS", "mybot"), ("NEST_PROFILE", "deellay"), ("NEST_ACCOUNT", "zzz"), ("HOME", "/root")]).unwrap();
        assert_eq!(a, v(&["new", "w", "/home/ag-neorbia/projects/x", "--wt", "--account", "n-claude", "--", "сделай", "--profile", "deellay"]));
        assert_eq!(e, vec![("NEST_WS".into(), "mybot".into()), ("NEST_PROFILE".into(), "neorbia".into()),
                           ("NEST_FORCE_PROFILE".into(), "neorbia".into())]);
        assert_eq!(run(&["new", "w", "~/p"], &[]).unwrap().0[2], "/home/ag-neorbia/p");
        assert_eq!(run(&["new", "w", "--agent", "codex"], &[]).unwrap().0, v(&["new", "w", "--agent", "codex"]));
        assert!(run(&["new", "w", "--agent", "claude"], &[]).is_ok());
        assert_eq!(run(&["gc"], &[]).unwrap().0, v(&["gc", "--profile", "neorbia"]));
        assert_eq!(run(&["gc", "--profile", "neorbia", "-n"], &[]).unwrap().0, v(&["gc", "--profile", "neorbia", "-n"]));
    }

    #[test]
    fn protocol() {
        let r = parse(br#"{"argv":["hook","claude"],"cwd":"x","env":{"NEST_WS":"a","N":1},"stdin":"{}"}"#).unwrap();
        assert_eq!((r.argv, r.cwd, r.env, r.stdin), (v(&["hook", "claude"]), PathBuf::from("/"), vec![("NEST_WS".into(), "a".into())], "{}".into()));
        assert!(parse(b"not json").is_err());
        assert!(parse(br#"{"argv":[1]}"#).is_err());
        assert!(parse(br#"{"cwd":"/"}"#).is_err());
    }

    #[test]
    fn exec_limits() {
        // срок, размер вывода, ушедший клиент — команда снимается вместе с группой процессов (аудит 2, С4)
        let t = Instant::now();
        let (c, _, e) = exec(Path::new("/bin/sh"), &v(&["-c", "sleep 30 & sleep 30"]), &[], "", 1, Duration::from_millis(300), &|| false);
        assert!(c == 1 && e.contains("не уложилась") && t.elapsed() < Duration::from_secs(5), "{e}");
        let (c, o, e) = exec(Path::new("/usr/bin/yes"), &[], &[], "", 1, Duration::from_secs(20), &|| false);
        assert!(c == 1 && e.contains("вывод больше") && o.len() as u64 == MAX_OUT, "{e}");
        let (c, _, e) = exec(Path::new("/bin/sleep"), &v(&["30"]), &[], "", 1, Duration::from_secs(20), &|| true);
        assert!(c == 1 && e.contains("клиент ушёл"), "{e}");
        let (c, o, _) = exec(Path::new("/bin/cat"), &[], &[], "привет", 1, Duration::from_secs(5), &|| false);
        assert_eq!((c, o.as_str()), (0, "привет"));
        assert_eq!(run_for(&v(&["wait", "x", "--timeout", "5"])), Duration::from_secs(35));
        assert_eq!(run_for(&v(&["ls"])), RUN_FOR);
    }

    #[test]
    fn quota_per_profile() {
        // профиль A занял все свои слоты (соединения без конца запроса) — B обслуживается, A получает «занята»
        let d = std::env::temp_dir().join(format!("iso-quota-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let uid = std::fs::metadata("/proc/self").map(|m| std::os::unix::fs::MetadataExt::uid(&m)).unwrap();
        for p in ["qa", "qb"] {
            let l = UnixListener::bind(d.join(p)).unwrap();
            std::thread::spawn(move || serve(l, p.into(), uid, PathBuf::from("/bin/false")));
        }
        let held: Vec<UnixStream> = (0..MAX_CONN).map(|_| UnixStream::connect(d.join("qa")).unwrap()).collect();
        std::thread::sleep(Duration::from_millis(300));
        let ask = |p: &str| {
            let mut s = UnixStream::connect(d.join(p)).unwrap();
            let _ = s.write_all(b"{}");
            let _ = s.shutdown(std::net::Shutdown::Write);
            let mut b = String::new();
            let _ = s.read_to_string(&mut b);
            b
        };
        assert!(ask("qa").contains("занята"));
        let b = ask("qb");
        assert!(!b.is_empty() && !b.contains("занята"), "{b}");
        drop(held);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn wrapped_cmd_quotes() {
        // без NEST_PROFILE (или профиль не изолирован) — команда как раньше
        assert_eq!(wrap("w", "/x", "ccs", &[]).unwrap(), None);
    }
}

/// `nest git …` — git владельца в репозитории агента: текущая папка (по-настоящему) в доме изолированного
/// агента — git от его имени (git владельца там откажет «dubious ownership», и так и надо: доверять репозиториям агента git владельца не будем),
/// иначе — обычный git. Терминал общий (sudo-rs даёт pty): пейджер и редактор работают.
pub fn git_cli(args: &[&str]) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut c = match owner_of(&cwd) {
        Some(p) => {
            // git профиля (имя, почта, ssh-ключ агента) и то, чем владелец смотрит и пишет
            let mut env: Vec<(String, String)> = crate::profile::gitconfig(&p).map(|g| ("GIT_CONFIG_GLOBAL".into(), g.to_string_lossy().into_owned())).into_iter().collect();
            for k in ["TERM", "COLORTERM", "LANG", "LC_ALL", "LC_MESSAGES", "EDITOR", "VISUAL", "GIT_EDITOR", "PAGER", "GIT_PAGER", "LESS"] {
                if let Ok(v) = std::env::var(k) { env.push((k.into(), v)); }
            }
            let mut c = as_agent(Some(p), "git", &env);
            c.current_dir(&cwd); // папка в доме агента — ему доступна
            c
        }
        None => Command::new("git"),
    };
    match c.args(args).status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => { eprintln!("nest git: {e}"); 1 }
    }
}
