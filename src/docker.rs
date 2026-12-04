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

pub fn service(p: &str) -> String {
    if p == DEFAULT { "docker.service".into() } else { format!("docker@{}.service", inst(p)) }
}
fn proxy(p: &str) -> String {
    if p == DEFAULT { "dockerd-proxy.service".into() } else { format!("dockerd-proxy@{}.service", inst(p)) }
}
pub fn socket_unit(p: &str) -> String {
    if p == DEFAULT { "docker.socket".into() } else { format!("docker@{}.socket", inst(p)) }
}
pub fn slice(p: &str) -> String {
    format!("docker-{}.slice", inst(p))
}

/// Сокет для docker CLI (DOCKER_HOST): слушает systemd, первое обращение будит демон.
pub fn sock(p: &str) -> PathBuf {
    runtime().join(if p == DEFAULT { "docker.sock".into() } else { format!("docker-{p}.sock") })
}
/// Сокет самого dockerd — только для проверок работающего демона (не будит и не держит прокси).
fn dockerd_sock(p: &str) -> PathBuf {
    runtime().join(if p == DEFAULT { "dockerd.sock".into() } else { format!("dockerd-{p}.sock") })
}
/// pid-файл dockerd: появляется при старте и уходит при остановке — по нему панель бота замечает смену.
pub fn pidfile(p: &str) -> PathBuf {
    runtime().join(if p == DEFAULT { "docker.pid".into() } else { format!("docker-{p}.pid") })
}
// Пути — от $HOME, не от XDG_*: юниты берут %h/.local/share и %h/.config, а systemd --user читает
// drop-in из ~/.config/systemd/user своего окружения, а не нашего.
pub fn data_root(p: &str) -> PathBuf {
    home().join(".local/share").join(if p == DEFAULT { "docker".into() } else { format!("docker-{p}") })
}
fn config_home() -> PathBuf {
    home().join(".config")
}
pub fn daemon_json(p: &str) -> PathBuf {
    config_home().join(if p == DEFAULT { "docker".into() } else { format!("docker-{p}") }).join("daemon.json")
}
/// DOCKER_CONFIG агентов профиля (config.json: входы в реестры, контексты) — рядом с glab профиля.
fn client_dir(p: &str) -> PathBuf {
    crate::util::data_dir().join("profiles").join(p).join("docker")
}

/// Окружение агента: DOCKER_HOST и DOCKER_CONFIG профиля. У deellay — ничего (контекст «rootless»), но если
/// nest запущен из агента другого профиля (переменные унаследованы) — обратно на свои.
pub fn env(p: &str) -> Vec<(String, String)> {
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

fn systemctl(args: &[&str]) -> Result<String, String> {
    let o = Command::new("systemctl").arg("--user").args(args).output().map_err(|e| format!("systemctl: {e}"))?;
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
    let f = daemon_json(p);
    if p == DEFAULT || f.exists() {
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
    config_home().join("systemd/user").join(format!("{}.d", slice(p))).join("nest-mem.conf")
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
    let old = fs::read_to_string(&f).ok();
    if old == want {
        return Ok(false);
    }
    match &want {
        Some(text) => {
            fs::create_dir_all(f.parent().unwrap()).map_err(|e| e.to_string())?;
            fs::write(&f, text).map_err(|e| format!("{}: {e}", f.display()))?;
        }
        None => {
            let _ = fs::remove_file(&f);
            let _ = fs::remove_dir(f.parent().unwrap());
        }
    }
    let _ = systemctl(&["daemon-reload"]); // лимит работающего slice меняется сразу
    Ok(true)
}

/// Демон профиля: подсети, лимит, `enable --now` сокета (сам dockerd поднимется при первом обращении).
/// Повторный вызов ничего не меняет. Ok — что сделано (пусто — всё уже так).
pub fn enable(p: &str) -> Result<Vec<String>, String> {
    let mut done = Vec::new();
    if !installed() {
        return Ok(done);
    }
    if apply_mem(p)? {
        done.push(format!("Docker «{p}»: лимит памяти {}", if mem_of(p).is_empty() { "по умолчанию".into() } else { mem_of(p) }));
    }
    if p == DEFAULT {
        return Ok(done); // docker.socket включает install.sh (--global)
    }
    if let Some(f) = ensure_daemon_json(p)? {
        done.push(format!("Docker «{p}»: подсети bridge — {}", crate::util::tilde(&f)));
    }
    let unit = socket_unit(p);
    let enabled = systemctl(&["is-enabled", &unit]).map(|s| s.trim() == "enabled").unwrap_or(false);
    let active = systemctl(&["is-active", &unit]).map(|s| s.trim() == "active").unwrap_or(false);
    if !(enabled && active) {
        systemctl(&["enable", "--now", &unit])
            .map_err(|e| format!("Docker «{p}»: {e} (шаблоны docker@ ставит install.sh: sudo ./install.sh)"))?;
        done.push(format!("Docker «{p}»: {unit} включён, DOCKER_HOST=unix://{}", sock(p).display()));
    }
    Ok(done)
}

/// Выключить демон профиля (nest profile rm). Контейнеры останавливаются, данные остаются.
pub fn disable(p: &str) -> String {
    if p == DEFAULT || !installed() {
        return String::new();
    }
    let unit = socket_unit(p);
    let _ = systemctl(&["disable", "--now", &unit]);
    let _ = systemctl(&["stop", &proxy(p), &service(p)]);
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

/// `systemctl --user show` нескольких юнитов одним вызовом: Id → {свойство → значение}.
fn show(units: &[String]) -> HashMap<String, HashMap<String, String>> {
    let mut args = vec!["show", "-p", "Id,LoadState,ActiveState,ControlGroup,MemoryCurrent,MemoryHigh,MemoryMax"];
    args.extend(units.iter().map(String::as_str));
    let text = systemctl(&args).unwrap_or_default();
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

/// GET к API dockerd по unix-сокету (HTTP/1.0 — ответ без chunked, соединение закрывает сервер).
fn api(sock: &Path, path: &str) -> Result<Value, String> {
    let mut s = std::os::unix::net::UnixStream::connect(sock).map_err(|e| format!("{}: {e}", sock.display()))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
    write!(s, "GET {path} HTTP/1.0\r\nHost: docker\r\n\r\n").map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("пустой ответ dockerd")?;
    let code = head.split_whitespace().nth(1).unwrap_or("");
    if code != "200" {
        return Err(format!("dockerd: {code} {}", body.trim()));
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
    for p in c["Ports"].as_array().into_iter().flatten() {
        let Some(public) = p["PublicPort"].as_u64() else { continue }; // только опубликованные
        let ip = p["IP"].as_str().unwrap_or("");
        let host = if ip.is_empty() || ip == "0.0.0.0" || ip == "::" { String::new() } else { format!("{ip}:") };
        let s = format!("{host}{public}→{}/{}", p["PrivatePort"].as_u64().unwrap_or(0), p["Type"].as_str().unwrap_or("tcp"));
        if !out.contains(&s) { out.push(s); } // 0.0.0.0 и :: — одна запись
    }
    out
}

/// cgroup контейнера: docker-<id>.scope в slice профиля, иначе — в user.slice менеджера (демон без
/// --cgroup-parent: deellay до переустановки юнита).
fn scope_dir(slice_cg: Option<&str>, svc_cg: Option<&str>, id: &str) -> Option<PathBuf> {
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
    cands.into_iter().find(|p| p.is_dir())
}

fn cpu_usec(dir: &Path) -> u64 {
    fs::read_to_string(dir.join("cpu.stat")).ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("usage_usec ")?.trim().parse().ok()))
        .unwrap_or(0)
}

/// Состояние Docker профилей. detail — с inspect каждого контейнера (код выхода, время, health; это
/// по запросу на контейнер) и замером CPU (0.5 с между двумя чтениями cpu.stat).
pub fn status(profiles: &[String], detail: bool) -> Vec<Daemon> {
    let have = installed();
    let mut units = Vec::new();
    for p in profiles {
        units.extend([service(p), slice(p), socket_unit(p)]);
    }
    let info = if have { show(&units) } else { HashMap::new() };
    let mut out: Vec<Daemon> = profiles.iter().map(|p| {
        let (svc, sl) = (info.get(&service(p)), info.get(&slice(p)));
        let mut d = Daemon { profile: p.clone(), unit: service(p), ..Default::default() };
        d.state = if !have { "none".into() }
            else if svc.and_then(|m| m.get("LoadState")).map(|s| s == "not-found").unwrap_or(true) { "missing".into() }
            else { svc.and_then(|m| m.get("ActiveState")).cloned().unwrap_or_default() };
        d.socket = info.get(&socket_unit(p)).and_then(|m| m.get("ActiveState")).map(|s| s == "active").unwrap_or(false);
        d.high = num(sl, "MemoryHigh").or_else(|| num(svc, "MemoryHigh"));
        d.max = num(sl, "MemoryMax").or_else(|| num(svc, "MemoryMax"));
        if !d.running() {
            return d;
        }
        let (slice_cg, svc_cg) = (sl.and_then(|m| m.get("ControlGroup")).map(String::as_str), svc.and_then(|m| m.get("ControlGroup")).map(String::as_str));
        let in_slice = matches!((slice_cg, svc_cg), (Some(s), Some(v)) if !s.is_empty() && v.starts_with(s));
        match api(&dockerd_sock(p), "/containers/json?all=1") {
            Ok(Value::Array(list)) => {
                for c in &list {
                    let id = c["Id"].as_str().unwrap_or("").to_string();
                    let labels = &c["Labels"];
                    let mut k = Container {
                        name: c["Names"][0].as_str().unwrap_or("").trim_start_matches('/').to_string(),
                        image: c["Image"].as_str().unwrap_or("").to_string(),
                        state: c["State"].as_str().unwrap_or("").to_string(),
                        ports: ports(c),
                        project: labels["com.docker.compose.project"].as_str().unwrap_or("").to_string(),
                        since: c["Created"].as_u64().unwrap_or(0),
                        ..Default::default()
                    };
                    // «Exited (137) 2 hours ago» — код и без inspect
                    if let Some(code) = c["Status"].as_str().and_then(|s| s.strip_prefix("Exited (")).and_then(|s| s.split(')').next()) {
                        k.exit = code.parse().ok();
                    }
                    if let Some(dir) = scope_dir(slice_cg, svc_cg, &id) {
                        k.mem = fs::read_to_string(dir.join("memory.current")).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
                        k.cpu_usec = cpu_usec(&dir);
                    }
                    if detail {
                        if let Ok(j) = api(&dockerd_sock(p), &format!("/containers/{id}/json")) {
                            let st = &j["State"];
                            let t = if k.state == "running" || k.state == "restarting" { st["StartedAt"].as_str() } else { st["FinishedAt"].as_str() };
                            k.since = t.map(rfc3339).filter(|v| *v > 0).unwrap_or(k.since);
                            if k.state != "running" && k.state != "created" { k.exit = st["ExitCode"].as_i64(); }
                            k.health = st["Health"]["Status"].as_str().unwrap_or("").to_string();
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
            let info2 = show(&[slice(&d.profile), d.unit.clone()]);
            let (sl, svc) = (info2.get(&slice(&d.profile)), info2.get(&d.unit));
            let (scg, vcg) = (sl.and_then(|m| m.get("ControlGroup")).cloned(), svc.and_then(|m| m.get("ControlGroup")).cloned());
            for c in d.containers.iter_mut().filter(|c| c.state == "running") {
                if let Some(dir) = scope_dir(scg.as_deref(), vcg.as_deref(), &c.id) {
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
    fn time() {
        assert_eq!(rfc3339("1970-01-02T00:00:00Z"), 86400);
        assert_eq!(rfc3339("2026-12-04T15:09:31.123456789Z"), 1796396971);
        assert_eq!(rfc3339("0001-01-01T00:00:00Z"), 0);
    }
}
