// Docker профилей: у каждого профиля nest свой rootless dockerd — свои сокет, данные, сеть и лимит памяти.
//   deellay (основной) — как было: docker.socket (%t/docker.sock) → dockerd-proxy.service → docker.service,
//     данные ~/.local/share/docker, контекст docker «rootless».
//   другие — шаблоны docker@<экз>.socket (%t/docker-<профиль>.sock) → dockerd-proxy@ → docker@<экз>.service:
//     данные ~/.local/share/docker-<профиль>, exec-root %t/docker-<профиль>, rootlesskit %t/dockerd-rootless-<профиль>,
//     daemon.json ~/.config/docker-<профиль>/ (подсети bridge профиля — пишем здесь, если файла нет).
//     <экз> — имя профиля через systemd-escape («-» → \x2d): иначе slice docker-my-prof.slice оказался бы
//     внутри docker-my.slice чужого профиля.
//   Память: dockerd и все его контейнеры (--cgroup-parent) — в docker-<экз>.slice; лимит по умолчанию —
//     /etc/systemd/user/docker-.slice.d/delyos.conf (4G/5G), свой — поле профиля docker_mem →
//     ~/.config/systemd/user/docker-<экз>.slice.d/nest-mem.conf.
// Агентам профиля — DOCKER_HOST на сокет профиля и свой DOCKER_CONFIG (входы в реестры — у каждого свои).
// Изолированный профиль ("isolated": true, есть пользователь ag-<профиль>; docs/agent-users.md, Docker) — Docker
//   у агента: в его systemd --user (linger) обычный набор docker.socket → dockerd-proxy → docker.service, сокеты в
//   /run/user/<uid агента> (700 — владельцу и другим агентам закрыты), данные /home/ag-<п>/.local/share/docker,
//   daemon.json — ~/.config/docker агента (копия резерва подсетей ~/.config/docker-<п>/daemon.json владельца),
//   slice — docker-<экз>.slice (drop-in docker.service.d/nest-slice.conf у агента). Всё, что nest делает с этим
//   Docker (systemctl, API, docker CLI, файлы), — от имени агента (cmd → iso::command_of: sudo -n -u ag-<п>).
//   Старые данные профиля у владельца (~/.local/share/docker-<п>) не переносятся и не удаляются (migrate_plan).
// Состояние (nest docker, панель бота): спящий демон не будим — сначала `systemctl --user show` службы, и
// только у работающей — API прямо на сокет dockerd (мимо прокси, как docker-idle: иначе проверка держала бы
// прокси и простой не наступал). Память и CPU контейнеров — из их cgroup (docker-<id>.scope в slice профиля).
use crate::profile::{self, DEFAULT};
use crate::util::home;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// $XDG_RUNTIME_DIR (сокеты docker там же, где их создаёт systemd: %t).
pub fn runtime() -> PathBuf {
    if let Ok(d) = std::env::var("XDG_RUNTIME_DIR") {
        if !d.is_empty() { return PathBuf::from(d); }
    }
    use std::os::unix::fs::MetadataExt;
    let uid = fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(1000);
    PathBuf::from(format!("/run/user/{uid}"))
}

/// Имя экземпляра шаблона: как systemd-escape для имён профилей ([a-z0-9-]).
pub fn inst(p: &str) -> String {
    p.replace('-', "\\x2d")
}

/// Пользователь ag-<п>, если Docker профиля — у него (профиль изолирован и пользователь есть).
fn agent(p: &str) -> Option<crate::iso::User> {
    if !profile::isolated(p) { return None; }
    crate::iso::user(&format!("ag-{p}"))
}
/// Обычный (не шаблонный) набор юнитов: основной профиль владельца и изолированный (у агента один профиль).
fn plain(p: &str) -> bool {
    p == DEFAULT || agent(p).is_some()
}
/// uid менеджера, где живёт Docker профиля (ветка cgroup user-<uid>.slice).
fn uid_of(p: &str) -> u32 {
    agent(p).map(|u| u.uid).unwrap_or_else(|| fs::metadata("/proc/self").map(|m| std::os::unix::fs::MetadataExt::uid(&m)).unwrap_or(u32::MAX))
}
/// %t менеджера, где живёт Docker профиля.
fn rt(p: &str) -> PathBuf {
    agent(p).map(|u| PathBuf::from(format!("/run/user/{}", u.uid))).unwrap_or_else(runtime)
}
/// %h менеджера, где живёт Docker профиля.
fn home_of(p: &str) -> PathBuf {
    agent(p).map(|u| u.home).unwrap_or_else(home)
}

/// Команда prog для Docker профиля (DOCKER_HOST — его сокет): изолирован — от имени ag-<п> с его
/// XDG_RUNTIME_DIR (его systemd --user; сокеты в /run/user/<uid> владельцу закрыты), иначе — от владельца.
pub fn cmd(p: &str, prog: &str) -> Command {
    let mut env = vec![("DOCKER_HOST".to_string(), format!("unix://{}", sock(p).display()))];
    let mut c = if agent(p).is_some() {
        env.push(("XDG_RUNTIME_DIR".into(), rt(p).to_string_lossy().into_owned()));
        crate::iso::command_of(p, prog, &env)
    } else {
        let mut c = Command::new(prog);
        c.envs(env);
        c
    };
    c.env_remove("DOCKER_CONTEXT").stdin(std::process::Stdio::null());
    c
}

pub fn service(p: &str) -> String {
    if plain(p) { "docker.service".into() } else { format!("docker@{}.service", inst(p)) }
}
fn proxy(p: &str) -> String {
    if plain(p) { "dockerd-proxy.service".into() } else { format!("dockerd-proxy@{}.service", inst(p)) }
}
pub fn socket_unit(p: &str) -> String {
    if plain(p) { "docker.socket".into() } else { format!("docker@{}.socket", inst(p)) }
}
pub fn slice(p: &str) -> String {
    format!("docker-{}.slice", inst(p))
}

/// Сокет для docker CLI (DOCKER_HOST): слушает systemd, первое обращение будит демон.
pub fn sock(p: &str) -> PathBuf {
    rt(p).join(if plain(p) { "docker.sock".into() } else { format!("docker-{p}.sock") })
}
/// Сокет самого dockerd — только для проверок работающего демона (не будит и не держит прокси).
fn dockerd_sock(p: &str) -> PathBuf {
    rt(p).join(if plain(p) { "dockerd.sock".into() } else { format!("dockerd-{p}.sock") })
}
/// pid-файл dockerd: появляется при старте и уходит при остановке — по нему панель бота замечает смену.
pub fn pidfile(p: &str) -> PathBuf {
    rt(p).join(if plain(p) { "docker.pid".into() } else { format!("docker-{p}.pid") })
}
// Пути — от $HOME, не от XDG_*: юниты берут %h/.local/share и %h/.config, а systemd --user читает
// drop-in из ~/.config/systemd/user своего окружения, а не нашего.
pub fn data_root(p: &str) -> PathBuf {
    home_of(p).join(".local/share").join(if plain(p) { "docker".into() } else { format!("docker-{p}") })
}
fn config_home() -> PathBuf {
    home().join(".config")
}
pub fn daemon_json(p: &str) -> PathBuf {
    home_of(p).join(".config").join(if plain(p) { "docker".into() } else { format!("docker-{p}") }).join("daemon.json")
}
/// Резерв подсетей профиля у владельца: у профилей владельца это и есть их daemon.json, у изолированного —
/// образец для daemon.json агента (по этим файлам выбираются свободные подсети — без пересечений с агентами).
fn reserve(p: &str) -> PathBuf {
    config_home().join(format!("docker-{p}")).join("daemon.json")
}
/// DOCKER_CONFIG агентов профиля (config.json: входы в реестры, контексты) — рядом с glab профиля.
fn client_dir(p: &str) -> PathBuf {
    if let Some(u) = agent(p) { return u.home.join(".docker"); } // его дом: создаст сам docker при первом входе
    crate::util::data_dir().join("profiles").join(p).join("docker")
}

/// Окружение агента: DOCKER_HOST и DOCKER_CONFIG профиля. У deellay — ничего (контекст «rootless»), но если
/// nest запущен из агента другого профиля (переменные унаследованы) — обратно на свои.
pub fn env(p: &str) -> Vec<(String, String)> {
    if agent(p).is_some() {
        return vec![("DOCKER_HOST".into(), format!("unix://{}", sock(p).display())),
                    ("DOCKER_CONFIG".into(), client_dir(p).to_string_lossy().into_owned())];
    }
    if p != DEFAULT {
        let d = client_dir(p);
        if fs::create_dir_all(&d).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
        }
        return vec![("DOCKER_HOST".into(), format!("unix://{}", sock(p).display())),
                    ("DOCKER_CONFIG".into(), d.to_string_lossy().into_owned())];
    }
    let mut out = Vec::new();
    let theirs = format!("unix://{}/docker-", runtime().display());
    if std::env::var("DOCKER_HOST").map(|h| h.starts_with(&theirs)).unwrap_or(false) {
        out.push(("DOCKER_HOST".into(), format!("unix://{}", sock(p).display())));
    }
    let base = crate::util::data_dir().join("profiles");
    if std::env::var("DOCKER_CONFIG").map(|c| Path::new(&c).starts_with(&base)).unwrap_or(false) {
        out.push(("DOCKER_CONFIG".into(), home().join(".docker").to_string_lossy().into_owned()));
    }
    out
}

// ---------- включить / выключить демон профиля ----------

/// systemctl --user менеджера, где живёт Docker профиля p.
fn systemctl(p: &str, args: &[&str]) -> Result<String, String> {
    run_systemctl(cmd(p, "systemctl"), args)
}
fn owner_systemctl(args: &[&str]) -> Result<String, String> {
    run_systemctl(Command::new("systemctl"), args)
}
fn run_systemctl(mut c: Command, args: &[&str]) -> Result<String, String> {
    let o = c.arg("--user").args(args).output().map_err(|e| format!("systemctl: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
    }
}

/// Есть ли Docker вообще (install.sh ставит docker.io).
fn installed() -> bool {
    Path::new("/usr/bin/dockerd").is_file()
}

/// Подсети bridge профиля: 10.<n>.0.0/16 (bip 10.<n>.0.1/24, сети compose — /24 из того же /16), n = 201…254 —
/// первый, которого нет в daemon.json других профилей. У deellay — стандартные Docker (172.17…, 192.168…).
/// Сеть у каждого демона и так своя (rootlesskit: свой netns), разные подсети — чтобы адреса не путались.
fn ensure_daemon_json(p: &str) -> Result<Option<PathBuf>, String> {
    let f = reserve(p);
    if f.exists() {
        return Ok(None);
    }
    let used: Vec<u32> = fs::read_dir(config_home()).into_iter().flatten().flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("docker-"))
        .filter_map(|e| fs::read_to_string(e.path().join("daemon.json")).ok())
        .flat_map(|t| t.split("10.").skip(1).filter_map(|s| s.split('.').next()?.parse().ok()).collect::<Vec<u32>>())
        .collect();
    let n = (201..=254).find(|n| !used.contains(n)).ok_or("подсети 10.201–254 заняты — впиши bip сам")?;
    let v = json!({ "bip": format!("10.{n}.0.1/24"), "default-address-pools": [{ "base": format!("10.{n}.0.0/16"), "size": 24 }] });
    fs::create_dir_all(f.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(&f, serde_json::to_string_pretty(&v).unwrap() + "\n").map_err(|e| format!("{}: {e}", f.display()))?;
    Ok(Some(f))
}

/// Лимит памяти профиля (поле docker_mem) → drop-in slice. Пусто — файла нет, действует общий (4G/5G).
fn mem_dropin(p: &str) -> PathBuf {
    home_of(p).join(".config/systemd/user").join(format!("{}.d", slice(p))).join("nest-mem.conf")
}

/// «6G», «1500M», «6g» → байты.
pub fn parse_mem(s: &str) -> Option<u64> {
    let s = s.trim().to_uppercase();
    let (num, mult) = match s.chars().last()? {
        'G' => (&s[..s.len() - 1], 1u64 << 30),
        'M' => (&s[..s.len() - 1], 1 << 20),
        c if c.is_ascii_digit() => (&s[..], 1 << 20), // без единиц — мегабайты
        _ => return None,
    };
    let v: f64 = num.trim().parse().ok()?;
    (v > 0.0).then(|| (v * mult as f64) as u64).filter(|b| *b >= 256 << 20)
}

pub fn mem_of(p: &str) -> String {
    profile::field(p, "docker_mem")
}

/// Записать лимит профиля (MemoryHigh = docker_mem, MemoryMax = на 25% больше). Ok(true) — файл поменялся.
pub fn apply_mem(p: &str) -> Result<bool, String> {
    let f = mem_dropin(p);
    let want = match mem_of(p) {
        m if m.is_empty() => None,
        m => {
            let high = parse_mem(&m).ok_or(format!("docker_mem «{m}»: например 6G или 1500M (не меньше 256M)"))?;
            let max = high + high / 4;
            Some(format!("# nest: лимит Docker профиля «{p}» — не правь руками, меняй: nest profile set {p} --docker-mem …\n\
                          [Slice]\nMemoryHigh={}M\nMemoryMax={}M\n", high >> 20, max >> 20))
        }
    };
    if !put(p, &f, want.as_deref(), false)? {
        return Ok(false);
    }
    let _ = systemctl(p, &["daemon-reload"]); // лимит работающего slice меняется сразу
    Ok(true)
}

/// Записать файл text (None — удалить, и папку, если опустела); only_new — только если файла нет.
/// Ok(true) — файл поменялся. У изолированного профиля — от имени агента (его дом владельцу открыт не весь).
fn put(p: &str, f: &Path, text: Option<&str>, only_new: bool) -> Result<bool, String> {
    const SH: &str = r#"f=$1
if [ "$2" = rm ]; then [ -e "$f" ] || exit 3; rm -f "$f" && { rmdir "${f%/*}" 2>/dev/null; exit 0; }; exit 1; fi
t=$(cat; echo .); t=${t%.}
if [ -e "$f" ]; then [ "$2" = new ] && exit 3; [ "$(cat "$f"; echo .)" = "$t." ] && exit 3; fi
mkdir -p "${f%/*}" && printf %s "$t" > "$f""#;
    let mode = match (text, only_new) { (None, _) => "rm", (Some(_), true) => "new", _ => "set" };
    let mut ch = cmd(p, "sh").args(["-c", SH, "sh"]).arg(f).arg(mode)
        .stdin(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().map_err(|e| format!("sh: {e}"))?;
    let _ = ch.stdin.take().unwrap().write_all(text.unwrap_or("").as_bytes());
    let o = ch.wait_with_output().map_err(|e| e.to_string())?;
    match o.status.code() {
        Some(0) => Ok(true),
        Some(3) => Ok(false),
        _ => Err(format!("{}: {}", f.display(), String::from_utf8_lossy(&o.stderr).trim())),
    }
}

/// Slice изолированного профиля: docker.service называет его docker-deellay.slice — у агента по профилю.
fn slice_dropin(p: &str) -> PathBuf {
    home_of(p).join(".config/systemd/user/docker.service.d/nest-slice.conf")
}

/// Содержимое drop-in slice (`slice_dropin`); по нему же migrate узнаёт «свой» файл в доме агента.
pub fn slice_dropin_text(p: &str) -> String {
    let s = slice(p);
    format!("# nest: dockerd и контейнеры профиля «{p}» — в {s}\n[Service]\nSlice={s}\nEnvironment=DOCKER_SLICE={s}\n")
}

/// Демон профиля: подсети, лимит, `enable --now` сокета (сам dockerd поднимется при первом обращении).
/// Повторный вызов ничего не меняет. Ok — что сделано (пусто — всё уже так).
pub fn enable(p: &str) -> Result<Vec<String>, String> {
    let mut done = Vec::new();
    if !installed() {
        return Ok(done);
    }
    let ag = agent(p).map(|u| u.name);
    if let Some(u) = &ag {
        // подсети — резерв у владельца (так они не пересекаются ни с его профилями, ни с другими агентами)
        let r = reserve(p);
        ensure_daemon_json(p)?;
        let text = fs::read_to_string(&r).map_err(|e| format!("{}: {e}", r.display()))?;
        if put(p, &daemon_json(p), Some(&text), true)? {
            done.push(format!("Docker «{p}» ({u}): подсети bridge — {}", daemon_json(p).display()));
        }
        if put(p, &slice_dropin(p), Some(&slice_dropin_text(p)), false)? {
            let _ = systemctl(p, &["daemon-reload"]);
            done.push(format!("Docker «{p}» ({u}): slice {}", slice(p)));
        }
    }
    if apply_mem(p)? {
        done.push(format!("Docker «{p}»: лимит памяти {}", if mem_of(p).is_empty() { "по умолчанию".into() } else { mem_of(p) }));
    }
    if p == DEFAULT && ag.is_none() {
        return Ok(done); // docker.socket включает install.sh (--global)
    }
    if ag.is_none() {
        if let Some(f) = ensure_daemon_json(p)? {
            done.push(format!("Docker «{p}»: подсети bridge — {}", crate::util::tilde(&f)));
        }
    }
    let unit = socket_unit(p);
    let enabled = systemctl(p, &["is-enabled", &unit]).map(|s| s.trim() == "enabled").unwrap_or(false);
    let active = systemctl(p, &["is-active", &unit]).map(|s| s.trim() == "active").unwrap_or(false);
    if !(enabled && active) {
        systemctl(p, &["enable", "--now", &unit])
            .map_err(|e| format!("Docker «{p}»: {e} (юниты docker ставит install.sh: sudo ./install.sh)"))?;
        done.push(format!("Docker «{p}»: {unit} включён, DOCKER_HOST=unix://{}", sock(p).display()));
    }
    // профиль стал изолированным: его прежний демон у владельца больше не нужен — сокет выключаем,
    // данные (~/.local/share/docker-<п>) остаются; работающий dockerd погасит docker-idle
    let old = format!("docker@{}.socket", inst(p));
    if ag.is_some() && p != DEFAULT && owner_systemctl(&["is-enabled", &old]).map(|s| s.trim() == "enabled").unwrap_or(false) {
        let _ = owner_systemctl(&["disable", "--now", &old]);
        done.push(format!("Docker «{p}»: прежний демон у владельца выключен ({old}); его данные остались — {}",
                          crate::util::tilde(&home().join(format!(".local/share/docker-{p}")))));
    }
    Ok(done)
}

/// Выключить демон профиля (nest profile rm). Контейнеры останавливаются, данные остаются.
pub fn disable(p: &str) -> String {
    if p == DEFAULT || !installed() {
        return String::new();
    }
    if let Some(u) = agent(p) {
        // docker.socket у агента включён глобально (install.sh) — только останавливаем демон
        let _ = systemctl(p, &["stop", &proxy(p), &service(p)]);
        return format!("Docker профиля у {} остановлен; данные остались: {}", u.name, data_root(p).display());
    }
    let unit = socket_unit(p);
    let _ = systemctl(p, &["disable", "--now", &unit]);
    let _ = systemctl(p, &["stop", &proxy(p), &service(p)]);
    let _ = fs::remove_file(mem_dropin(p));
    let _ = fs::remove_dir(mem_dropin(p).parent().unwrap());
    let data = data_root(p);
    if data.exists() {
        format!("Docker профиля выключен ({unit}); данные остались: {} и {} — удалить: rootlesskit rm -rf {} \
                 (там файлы с subuid контейнеров — обычный rm их не удалит)",
                crate::util::tilde(&data), crate::util::tilde(daemon_json(p).parent().unwrap()), crate::util::tilde(&data))
    } else {
        format!("Docker профиля выключен ({unit})")
    }
}

/// Строки для `nest migrate --dry-run` (этап 3): данные Docker профиля не переносятся — rootless-данные
/// (образы, тома) записаны с subuid владельца, у агента свой диапазон; у ag-<п> Docker с чистого листа.
/// `du` — размер папки (передаёт migrate: он же считает размеры своего плана).
pub fn migrate_plan(p: &str, du: impl Fn(&std::path::Path) -> String) -> Vec<String> {
    if !installed() { return vec![]; }
    let old = home().join(".local/share").join(if p == DEFAULT { "docker".into() } else { format!("docker-{p}") });
    let new = PathBuf::from(format!("/home/ag-{p}/.local/share/docker"));
    let mut v = vec![format!("Docker: данные НЕ переносятся (rootless-данные завязаны на subuid владельца) — у ag-{p} \
                              Docker с чистого листа: {} (образы и тома — заново: docker pull / compose up)", new.display())];
    if old.exists() {
        // часть файлов — subuid контейнеров, du их не обходит: размер — «не меньше»
        v.push(format!("Docker: старые данные (≥{}) остаются у владельца и не удаляются: {} — удалить потом самому: rootlesskit rm -rf {}",
                       du(&old), crate::util::tilde(&old), crate::util::tilde(&old)));
    }
    if p != DEFAULT {
        v.push(format!("Docker: сокет владельца docker@{}.socket выключится (nest setup после переноса), агентам — \
                        DOCKER_HOST=unix:///run/user/<uid ag-{p}>/docker.sock", inst(p)));
    }
    v
}

// ---------- состояние ----------

#[derive(Clone, Debug, Default)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,       // running | exited | created | restarting | paused | dead
    pub exit: Option<i64>,   // код выхода (не у running/created)
    pub since: u64,          // running — когда запущен, exited — когда закончил (unix)
    pub health: String,      // healthy | unhealthy | starting | ""
    pub oom: bool,           // убит по памяти (OOMKilled; только с detail)
    pub ports: Vec<String>,  // «127.0.0.1:8080→80/tcp»
    pub project: String,     // compose-проект
    pub mem: u64,            // байт (cgroup контейнера)
    pub cpu: Option<f64>,    // % одного ядра (только если просили замер)
    cpu_usec: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Daemon {
    pub profile: String,
    pub unit: String,        // служба dockerd
    pub state: String,       // active | inactive | activating | failed | … | missing (нет юнита) | none (нет Docker)
    pub socket: bool,        // сокет-юнит слушает (демон поднимется по обращению)
    pub mem: u64,            // dockerd + контейнеры (slice профиля), байт
    pub high: Option<u64>,   // лимит slice: MemoryHigh
    pub max: Option<u64>,
    pub containers: Vec<Container>,
    pub err: String,         // API не ответил
}

impl Daemon {
    pub fn running(&self) -> bool {
        self.state == "active"
    }
    pub fn up(&self) -> usize {
        self.containers.iter().filter(|c| c.state == "running").count()
    }
}

/// `systemctl --user show` нескольких юнитов одним вызовом (в менеджере, где живёт Docker профиля p):
/// Id → {свойство → значение}.
fn show(p: &str, units: &[String]) -> HashMap<String, HashMap<String, String>> {
    let mut args = vec!["show", "-p", "Id,LoadState,ActiveState,ControlGroup,MemoryCurrent,MemoryHigh,MemoryMax"];
    args.extend(units.iter().map(String::as_str));
    let text = systemctl(p, &args).unwrap_or_default();
    let mut out = HashMap::new();
    for block in text.split("\n\n") {
        let m: HashMap<String, String> = block.lines()
            .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string()))).collect();
        if let Some(id) = m.get("Id").cloned() { out.insert(id, m); }
    }
    out
}

fn num(m: Option<&HashMap<String, String>>, k: &str) -> Option<u64> {
    m?.get(k)?.parse().ok().filter(|v| *v < u64::MAX / 2) // infinity / [not set] — нет
}

const API_MAX: u64 = 8 << 20;
const MAX_CONTAINERS: usize = 300;
const POLL_SECS: u64 = 8;

/// GET к API dockerd профиля по unix-сокету (HTTP/1.0 — ответ без chunked, соединение закрывает сервер).
/// Сокет агента владельцу закрыт — у изолированного профиля запрос делает curl от имени агента.
fn api(p: &str, path: &str) -> Result<Value, String> {
    let sock = dockerd_sock(p);
    let (code, body) = if agent(p).is_some() {
        let mut ch = cmd(p, "curl").args(["-sS", "-m", "3", "-w", "\n%{http_code}", "--unix-socket"]).arg(&sock)
            .arg(format!("http://docker{path}")).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
            .spawn().map_err(|e| format!("curl: {e}"))?;
        // ответ сервера агента — не больше API_MAX (аудит 2, С5): дальше не читаем, curl гасим
        let mut buf = Vec::new();
        let _ = ch.stdout.take().map(|o| o.take(API_MAX + 1).read_to_end(&mut buf));
        if buf.len() as u64 > API_MAX { let _ = ch.kill(); let _ = ch.wait(); return Err("dockerd: слишком большой ответ".into()); }
        let o = ch.wait_with_output().map_err(|e| format!("curl: {e}"))?;
        if !o.status.success() {
            return Err(format!("{}: {}", sock.display(), crate::util::clip(String::from_utf8_lossy(&o.stderr).trim(), 300)));
        }
        let t = String::from_utf8_lossy(&buf).into_owned();
        let (b, c) = t.rsplit_once('\n').unwrap_or(("", &t));
        (c.to_string(), b.to_string())
    } else {
        let mut s = std::os::unix::net::UnixStream::connect(&sock).map_err(|e| format!("{}: {e}", sock.display()))?;
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
        write!(s, "GET {path} HTTP/1.0\r\nHost: docker\r\n\r\n").map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        (&mut s).take(API_MAX + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        if buf.len() as u64 > API_MAX { return Err("dockerd: слишком большой ответ".into()); }
        let text = String::from_utf8_lossy(&buf);
        let (head, body) = text.split_once("\r\n\r\n").ok_or("пустой ответ dockerd")?;
        (head.split_whitespace().nth(1).unwrap_or("").to_string(), body.to_string())
    };
    let body = body.as_str();
    if code != "200" {
        return Err(format!("dockerd: {} {}", crate::util::clip(&code, 8), crate::util::clip(body.trim(), 300)));
    }
    serde_json::from_str(body).map_err(|e| e.to_string())
}

/// «2026-12-04T15:09:31.123456789Z» → unix (UTC; «0001-01-01…» — не было → 0).
fn rfc3339(s: &str) -> u64 {
    let p = |a: usize, b: usize| s.get(a..b).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(se)) = (p(0, 4), p(5, 7), p(8, 10), p(11, 13), p(14, 16), p(17, 19)) else { return 0 };
    if y < 1970 { return 0; }
    // дни от 1970-01-01 (алгоритм Howard Hinnant, days_from_civil)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    (days * 86400 + h * 3600 + mi * 60 + se).max(0) as u64
}

fn ports(c: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in c["Ports"].as_array().into_iter().flatten().take(32) {
        let Some(public) = p["PublicPort"].as_u64() else { continue }; // только опубликованные
        let ip = p["IP"].as_str().unwrap_or("");
        let host = if ip.is_empty() || ip == "0.0.0.0" || ip == "::" { String::new() } else { format!("{ip}:") };
        let s = format!("{}{public}→{}/{}", crate::util::clip(&host, 48), p["PrivatePort"].as_u64().unwrap_or(0), crate::util::clip(p["Type"].as_str().unwrap_or("tcp"), 8));
        if !out.contains(&s) { out.push(s); } // 0.0.0.0 и :: — одна запись
    }
    out
}

/// cgroup контейнера: docker-<id>.scope в slice профиля, иначе — в user.slice менеджера (демон без
/// --cgroup-parent: deellay до переустановки юнита).
/// Всё — только внутри ветки user-<uid>.slice того, чей это Docker (аудит 2, С5): ControlGroup и Id приходят
/// от менеджера и API агента; «..», чужая ветка, ссылка вместо папки — нет.
fn scope_dir(slice_cg: Option<&str>, svc_cg: Option<&str>, id: &str, uid: u32) -> Option<PathBuf> {
    if !valid_id(id) { return None; }
    let base = format!("/user.slice/user-{uid}.slice/");
    let ok_cg = |c: &&str| c.starts_with(&base) && !c.split('/').any(|x| x == ".." || x == ".")
        && c.chars().all(|ch| ch.is_ascii_alphanumeric() || "/-_.@\\".contains(ch));
    let (slice_cg, svc_cg) = (slice_cg.filter(ok_cg), svc_cg.filter(ok_cg));
    let name = format!("docker-{id}.scope");
    let mut cands = Vec::new();
    if let Some(cg) = slice_cg.filter(|c| !c.is_empty()) {
        cands.push(PathBuf::from(format!("/sys/fs/cgroup{cg}")).join(&name));
    }
    if let Some(cg) = svc_cg {
        if let Some(i) = cg.find(".service/") {
            let root = &cg[..i + ".service".len()]; // …/user@1000.service
            if root.contains("user@") {
                cands.push(PathBuf::from(format!("/sys/fs/cgroup{root}/user.slice")).join(&name));
            }
        }
    }
    cands.into_iter().find(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
}

/// Id контейнера: только 12–64 шестнадцатеричных строчных (иначе — не путь и не аргумент).
pub fn valid_id(id: &str) -> bool {
    (12..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Файл cgroup (memory.current, cpu.stat): обычный файл, не больше 4 КБ.
fn cg_read(dir: &Path, f: &str) -> Option<String> {
    let p = dir.join(f);
    fs::symlink_metadata(&p).ok().filter(|m| m.is_file())?;
    let mut s = String::new();
    fs::File::open(p).ok()?.take(4096).read_to_string(&mut s).ok()?;
    Some(s)
}

/// Запись /containers/json → контейнер; Id не того вида (подставной ответ) — None. Строки — очищены.
fn entry(c: &Value) -> Option<Container> {
    let id = c["Id"].as_str().filter(|i| valid_id(i))?.to_string();
    let mut k = Container {
        id,
        name: txt(&c["Names"][0], 120).trim_start_matches('/').to_string(),
        image: txt(&c["Image"], 200),
        state: txt(&c["State"], 20),
        ports: ports(c),
        project: txt(&c["Labels"]["com.docker.compose.project"], 80),
        since: c["Created"].as_u64().unwrap_or(0),
        ..Default::default()
    };
    // «Exited (137) 2 hours ago» — код и без inspect
    if let Some(code) = c["Status"].as_str().and_then(|s| s.strip_prefix("Exited (")).and_then(|s| s.split(')').next()) {
        k.exit = code.parse().ok();
    }
    Some(k)
}

/// Строка из ответа агента — для экрана: очищена и не длиннее n.
fn txt(v: &Value, n: usize) -> String {
    crate::util::clip(v.as_str().unwrap_or(""), n)
}

fn cpu_usec(dir: &Path) -> u64 {
    cg_read(dir, "cpu.stat")
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("usage_usec ")?.trim().parse().ok()))
        .unwrap_or(0)
}

/// Состояние Docker профилей. detail — с inspect каждого контейнера (код выхода, время, health; это
/// по запросу на контейнер) и замером CPU (0.5 с между двумя чтениями cpu.stat).
pub fn status(profiles: &[String], detail: bool) -> Vec<Daemon> {
    let have = installed();
    let t0 = std::time::Instant::now();
    // systemctl show — одним вызовом на менеджер: владелец — все свои профили, изолированный — у своего агента
    let units = |ps: &[&String]| ps.iter().flat_map(|p| [service(p), slice(p), socket_unit(p)]).collect::<Vec<_>>();
    let mut info: HashMap<String, HashMap<String, HashMap<String, String>>> = HashMap::new(); // профиль → юниты
    if have {
        let (mine, theirs): (Vec<&String>, Vec<&String>) = profiles.iter().partition(|p| agent(p).is_none());
        if let Some(first) = mine.first() {
            let m = show(first, &units(&mine));
            for p in &mine { info.insert(p.to_string(), m.clone()); }
        }
        for p in theirs { info.insert(p.clone(), show(p, &units(&[p]))); }
    }
    let mut out: Vec<Daemon> = profiles.iter().map(|p| {
        let m = info.get(p);
        let (svc, sl) = (m.and_then(|m| m.get(&service(p))), m.and_then(|m| m.get(&slice(p))));
        let mut d = Daemon { profile: p.clone(), unit: service(p), ..Default::default() };
        d.state = if !have { "none".into() }
            else if svc.and_then(|m| m.get("LoadState")).map(|s| s == "not-found").unwrap_or(true) { "missing".into() }
            else { svc.and_then(|m| m.get("ActiveState")).cloned().unwrap_or_default() };
        d.socket = m.and_then(|m| m.get(&socket_unit(p))).and_then(|m| m.get("ActiveState")).map(|s| s == "active").unwrap_or(false);
        d.high = num(sl, "MemoryHigh").or_else(|| num(svc, "MemoryHigh"));
        d.max = num(sl, "MemoryMax").or_else(|| num(svc, "MemoryMax"));
        if !d.running() {
            return d;
        }
        let (slice_cg, svc_cg) = (sl.and_then(|m| m.get("ControlGroup")).map(String::as_str), svc.and_then(|m| m.get("ControlGroup")).map(String::as_str));
        let in_slice = matches!((slice_cg, svc_cg), (Some(s), Some(v)) if !s.is_empty() && v.starts_with(s));
        let uid = uid_of(p);
        match api(p, "/containers/json?all=1") {
            Ok(Value::Array(list)) => {
                // не больше MAX_CONTAINERS и не дольше POLL_SECS на профиль: остальное — без inspect
                for mut k in list.iter().take(MAX_CONTAINERS).filter_map(entry) {
                    let id = std::mem::take(&mut k.id);
                    if let Some(dir) = scope_dir(slice_cg, svc_cg, &id, uid) {
                        k.mem = cg_read(&dir, "memory.current").and_then(|t| t.trim().parse().ok()).unwrap_or(0);
                        k.cpu_usec = cpu_usec(&dir);
                    }
                    if detail && t0.elapsed() < Duration::from_secs(POLL_SECS) {
                        if let Ok(j) = api(p, &format!("/containers/{id}/json")) {
                            let st = &j["State"];
                            let t = if k.state == "running" || k.state == "restarting" { st["StartedAt"].as_str() } else { st["FinishedAt"].as_str() };
                            k.since = t.map(rfc3339).filter(|v| *v > 0).unwrap_or(k.since);
                            if k.state != "running" && k.state != "created" { k.exit = st["ExitCode"].as_i64(); }
                            k.health = txt(&st["Health"]["Status"], 20);
                            k.oom = st["OOMKilled"].as_bool().unwrap_or(false);
                        }
                    }
                    k.id = id;
                    d.containers.push(k);
                }
            }
            Ok(_) => d.err = "dockerd: неожиданный ответ".into(),
            Err(e) => d.err = e,
        }
        // всего: slice профиля (dockerd + контейнеры); dockerd не в slice (старый юнит) — служба + контейнеры
        d.mem = if in_slice { num(sl, "MemoryCurrent").unwrap_or(0) }
                else { num(svc, "MemoryCurrent").unwrap_or(0) + d.containers.iter().map(|c| c.mem).sum::<u64>() };
        d
    }).collect();
    if detail && out.iter().any(|d| d.up() > 0) {
        let t0 = std::time::Instant::now();
        std::thread::sleep(Duration::from_millis(500));
        let dt = t0.elapsed().as_micros() as f64;
        for d in &mut out {
            let info2 = show(&d.profile, &[slice(&d.profile), d.unit.clone()]);
            let (sl, svc) = (info2.get(&slice(&d.profile)), info2.get(&d.unit));
            let (scg, vcg) = (sl.and_then(|m| m.get("ControlGroup")).cloned(), svc.and_then(|m| m.get("ControlGroup")).cloned());
            for c in d.containers.iter_mut().filter(|c| c.state == "running") {
                if let Some(dir) = scope_dir(scg.as_deref(), vcg.as_deref(), &c.id, uid_of(&d.profile)) {
                    c.cpu = Some(cpu_usec(&dir).saturating_sub(c.cpu_usec) as f64 / dt * 100.0);
                }
            }
        }
    }
    out
}

/// «1.2 ГБ», «340 МБ»
pub fn size(b: u64) -> String {
    if b >= 1 << 30 { format!("{:.1} ГБ", b as f64 / (1u64 << 30) as f64) } else if b >= 1 << 20 { format!("{} МБ", b >> 20) } else { format!("{} КБ", b >> 10) }
}

/// Коротко для панели бота: «3 ▲ · 1.2 ГБ», «спит», «нет» (Docker не стоит или юнитов профиля нет).
pub fn short(d: &Daemon) -> String {
    match d.state.as_str() {
        "active" if !d.err.is_empty() => "не отвечает".into(),
        "active" => format!("{} ▲ · {}", d.up(), size(d.mem)),
        "activating" => "просыпается".into(),
        "failed" => "упал".into(),
        "none" | "missing" => "нет".into(),
        _ if d.socket => "спит".into(),
        _ => "выключен".into(),
    }
}

/// «3ч», «12м» — сколько прошло.
fn ago(t: u64) -> String {
    if t == 0 { String::new() } else { crate::util::age(t) }
}

/// nest docker [--profile П]
pub fn cli(rest: &[&str]) -> i32 {
    let mut names: Vec<String> = profile::all().into_iter().map(|p| p.name).collect();
    match rest {
        [] => {}
        ["--profile", p] if profile::exists(p) => names = vec![p.to_string()],
        ["--profile", p] => { eprintln!("nest: нет профиля «{p}»"); return 1; }
        _ => { eprintln!("nest docker [--profile П]"); return 2; }
    }
    if !installed() {
        println!("Docker не установлен (/usr/bin/dockerd) — его ставит install.sh");
        return 0;
    }
    for d in status(&names, true) {
        let state = match d.state.as_str() {
            "active" => "работает".to_string(),
            "missing" => "нет юнита (sudo ./install.sh)".into(),
            "inactive" | "" if d.socket => "спит (поднимется при первой команде docker)".into(),
            "inactive" | "" => format!("выключен ({} не слушает: nest setup)", socket_unit(&d.profile)),
            s => s.to_string(),
        };
        let limit = match (d.high, d.max) {
            (Some(h), Some(m)) => format!(" / {} (макс. {})", size(h), size(m)),
            (Some(h), None) => format!(" / {}", size(h)),
            _ => String::new(),
        };
        let mem = if d.running() { format!(" · память {}{limit}", size(d.mem)) } else if !limit.is_empty() { format!(" · лимит{}", &limit[2..]) } else { String::new() };
        println!("{} — {state}{mem}", d.profile);
        println!("    DOCKER_HOST=unix://{}  данные {}", sock(&d.profile).display(), crate::util::tilde(&data_root(&d.profile)));
        if !d.err.is_empty() {
            println!("    API не ответил: {}", d.err);
        }
        if d.running() && d.containers.is_empty() && d.err.is_empty() {
            println!("    контейнеров нет");
        }
        let mut list = d.containers.clone();
        list.sort_by(|a, b| (a.state != "running").cmp(&(b.state != "running")).then(a.project.cmp(&b.project)).then(a.name.cmp(&b.name)));
        for c in &list {
            let st = match c.state.as_str() {
                "running" => format!("▲ {}", ago(c.since)),
                "exited" => format!("■ код {} · {} назад", c.exit.map(|e| e.to_string()).unwrap_or("?".into()), ago(c.since)),
                "restarting" => format!("↻ код {}", c.exit.map(|e| e.to_string()).unwrap_or("?".into())),
                s => s.to_string(),
            };
            let health = if c.health.is_empty() { String::new() } else { format!(" ({})", c.health) };
            let res = if c.state == "running" {
                format!("{:>7} {:>6}", size(c.mem), c.cpu.map(|v| format!("{v:.1}%")).unwrap_or_default())
            } else { String::new() };
            let proj = if c.project.is_empty() { String::new() } else { format!("[{}] ", c.project) };
            println!("    {:<24} {:<22} {:<14} {res}  {proj}{}", crate::util::clip(&c.name, 24),
                     crate::util::clip(&format!("{st}{health}"), 22), crate::util::clip(&c.image, 14), c.ports.join(" "));
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_api() {
        let id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        for bad in ["../../../etc", "0123456789ab/../x", "ABCDEF012345", "0123456789a", ""] {
            assert!(entry(&json!({"Id": bad, "Names": ["/x"]})).is_none(), "{bad}");
            assert!(scope_dir(Some("/user.slice/user-1000.slice/docker-a.slice"), None, bad, 1000).is_none());
        }
        let k = entry(&json!({"Id": id, "Names": ["/a\u{1b}]52;c;eA==\u{7}b\u{202e}"], "Image": "\u{1b}[31mimg", "State": "running"})).unwrap();
        assert_eq!((k.name.as_str(), k.image.as_str()), ("ab�", "img"));
        // ControlGroup: чужая ветка, «..», абсолютный путь вне user-<uid>.slice — нет
        for cg in ["/user.slice/user-1000.slice/../user-0.slice", "/system.slice", "/user.slice/user-1001.slice/x.slice", "/user.slice/user-1000.slice/a\nb"] {
            assert!(scope_dir(Some(cg), Some(cg), id, 1000).is_none(), "{cg}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(service("deellay"), "docker.service");
        assert_eq!(service("my-prof"), "docker@my\\x2dprof.service");
        assert_eq!(slice("my-prof"), "docker-my\\x2dprof.slice");
        assert_eq!(slice("deellay"), "docker-deellay.slice");
    }

    #[test]
    fn mem() {
        assert_eq!(parse_mem("6G"), Some(6 << 30));
        assert_eq!(parse_mem("1500m"), Some(1500 << 20));
        assert_eq!(parse_mem("100M"), None);
        assert_eq!(parse_mem("x"), None);
    }

    #[test]
    fn put_file() {
        // профиль владельца (не изолирован) — от него же; у агента та же команда идёт через sudo -u
        let t = std::env::temp_dir().join(format!("docker-put-{}", std::process::id()));
        let f = t.join("a/b.conf");
        assert_eq!(put("deellay", &f, Some("x\n\n"), false), Ok(true));
        assert_eq!(fs::read_to_string(&f).unwrap(), "x\n\n"); // хвостовые переводы строк целы
        assert_eq!(put("deellay", &f, Some("x\n\n"), false), Ok(false));
        assert_eq!(put("deellay", &f, Some("y"), true), Ok(false)); // only_new: есть — не трогаем
        assert_eq!(put("deellay", &f, Some("y"), false), Ok(true));
        assert_eq!(put("deellay", &f, None, false), Ok(true));
        assert!(!t.join("a").exists()); // пустая папка ушла
        assert_eq!(put("deellay", &f, None, false), Ok(false));
        let _ = fs::remove_dir_all(&t);
    }

    #[test]
    fn time() {
        assert_eq!(rfc3339("1970-01-02T00:00:00Z"), 86400);
        assert_eq!(rfc3339("2026-12-04T15:09:31.123456789Z"), 1796396971);
        assert_eq!(rfc3339("0001-01-01T00:00:00Z"), 0);
    }
}
