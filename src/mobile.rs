// nest с телефона: PWA через Tailscale (своё, без внешнего хостинга и без входа в Claude на телефоне).
//
//   nest mobile pair [имя]        одноразовый код (и QR, если есть qrencode) на 120 с — привязать телефон
//   nest mobile devices           привязанные устройства · nest mobile revoke <id|all> — отозвать
//   nest mobile push --test       проверочное уведомление на все устройства с push
//   nest mobile serve [--idle с]  сервер (его запускает systemd по сокету nest-mobile.socket)
//   nest mobile push <пр-во> <waiting|done>   (из хука) уведомить телефоны
//
// Путь запроса: телефон (приложение Tailscale) → https://<машина>.<tailnet>.ts.net (tailscale serve, сертификат ts.net)
// → tailscaled (root) → unix-сокет $XDG_RUNTIME_DIR/nest-mobile.sock (0600, держит systemd) → этот сервер (uid
// владельца). Порта на 127.0.0.1 нет: агенты ag-* до сокета не достают (права 0600 + SO_PEERCRED: только root —
// tailscaled — и сам владелец), DNS-rebinding из браузера невозможен.
//
// Безопасность (доступ к агентам с правами на код):
//  1) заголовок Tailscale-User-Login (его ставит tailscaled, клиент подделать не может; у Funnel его нет) ==
//     логин владельца: `nest config mobile-login`, по умолчанию — логин этой машины из `tailscale status`;
//  2) привязка устройства: `nest mobile pair` на ПК → код 120 с (5 неверных попыток — код сгорает) → долгий cookie
//     устройства (HttpOnly, Secure, SameSite=Strict, год); список и отзыв — nest mobile devices/revoke;
//  3) API — только с заголовком X-Nest (простой запрос с чужой страницы его не пошлёт), запись — только с
//     Origin = https://<машина>; CSP без внешних источников, CORS нет.
// Что можно: видеть агентов и чат (хвост транскрипта Claude; у изолированного профиля — от имени агента:
// iso::read_tail), написать агенту (как «→ агенту» у досок: спящего поднимет), разбудить. Разрешения агентам —
// НЕТ: агенту, который ждёт ответа на запрос, текст не печатается (Enter = «да»), он получит его после.
//
// Push — Web Push без содержимого: телефону уходит пустой «толчок» (VAPID-подпись ES256 — openssl, отправка — curl;
// новых зависимостей нет), сервис-воркер сам забирает /api/events («бот X ждёт тебя») через tailnet. Google/FCM
// не видит ни текста, ни имён.
use crate::boards::{ct_eq, err, jresp, read_req, write_resp, Req, Resp};
use crate::{reg, state, tmux, util};
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; \
manifest-src 'self'; worker-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const COOKIE: &str = "nest_m";
const PAIR_TTL: u64 = 120;
const PAIR_TRIES: u64 = 5;
const DEVICE_SECS: u64 = 365 * 24 * 3600;
const CODE_ABC: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789"; // без 0/O, 1/I/L — набирать с экрана

extern "C" { fn getuid() -> u32; fn getpid() -> i32; }

// ---------- места ----------

fn rt() -> PathBuf {
    std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(format!("/run/user/{}", unsafe { getuid() })))
}
pub fn sock() -> PathBuf { rt().join("nest-mobile.sock") }
/// Настоящий сеанс (не песочница теста): только тогда трогаем systemd --user.
fn real_session() -> bool { rt() == Path::new(&format!("/run/user/{}", unsafe { getuid() })) }
fn dir() -> PathBuf { util::data_dir().join("mobile") }
fn devices_file() -> PathBuf { dir().join("devices.json") }
fn vapid_file() -> PathBuf { dir().join("vapid.pem") }
fn pair_file() -> PathBuf { rt().join("nest-mobile-pair") }
fn events_file() -> PathBuf { util::state_dir().join("mobile-events.json") }

fn ensure_dir() -> Result<PathBuf, String> {
    let d = dir();
    fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
    Ok(d)
}

fn web_dir() -> PathBuf {
    if let Ok(d) = std::env::var("NEST_MOBILE_WEB") { return PathBuf::from(d); }
    for base in [std::env::var("DELYOS_DATA").ok().map(PathBuf::from), Some(util::home().join(".local/share/delyos")),
                 Some(PathBuf::from("/usr/share/delyos"))].into_iter().flatten() {
        let d = base.join("mobile");
        if d.join("index.html").is_file() { return d; }
    }
    PathBuf::from("/usr/share/delyos/mobile")
}

// ---------- логин и имя машины в tailnet ----------

/// (логин владельца, имя машины .ts.net): `nest config mobile-login/mobile-host`, иначе — `tailscale status`.
pub fn who() -> (String, String) {
    let conf = |k| crate::autosleep::get(k).filter(|v| !v.is_empty());
    let (l, h) = (conf("mobile-login"), conf("mobile-host"));
    if let (Some(l), Some(h)) = (&l, &h) { return (l.clone(), h.clone()); }
    let v: Value = Command::new("timeout").args(["5", "tailscale", "status", "--json"]).stderr(Stdio::null()).output().ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or(Value::Null);
    let me = &v["Self"];
    let uid = me["UserID"].as_u64().map(|u| u.to_string()).unwrap_or_default();
    let ts_login = v["User"][&uid]["LoginName"].as_str().unwrap_or("").to_string();
    let ts_host = me["DNSName"].as_str().unwrap_or("").trim_end_matches('.').to_string();
    (l.unwrap_or(ts_login), h.unwrap_or(ts_host))
}

// ---------- устройства ----------

fn read_devices() -> Vec<Value> {
    fs::read(devices_file()).ok().and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok()).unwrap_or_default()
}

/// Изменить список устройств под замком (сервер, CLI и отправка push — разные процессы: отзыв не должен
/// «воскреснуть» от параллельной записи last_seen). f → (итог, менялось ли).
fn with_devices<T>(f: impl FnOnce(&mut Vec<Value>) -> (T, bool)) -> Result<T, String> {
    let d = ensure_dir()?;
    let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(d.join("devices.lock"))
        .map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let mut v = read_devices();
    let (out, changed) = f(&mut v);
    if changed {
        crate::boards::write_atomic(&devices_file(), serde_json::to_string_pretty(&v).unwrap_or_default().as_bytes())?;
    }
    Ok(out)
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    // нет /dev/urandom — пустой результат: ниже это ошибка, а не предсказуемый код
    if fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() { return vec![]; }
    b
}

fn new_code() -> Result<String, String> {
    let mut out = String::new();
    while out.len() < 8 {
        let b = random_bytes(16);
        if b.is_empty() { return Err("нет /dev/urandom".into()); }
        // отбрасываем верх байта, чтобы не было перекоса: 248 = 8·31
        out.extend(b.iter().filter(|x| **x < 248).map(|x| CODE_ABC[(*x % 31) as usize] as char));
    }
    out.truncate(8);
    Ok(out)
}

fn norm_code(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

/// Устройство по cookie (и его логину Tailscale); last_seen обновляется не чаще раза в минуту.
fn device(r: &Req, login: &str) -> Option<Value> {
    let tok = r.h("cookie").split(';').filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE).map(|(_, v)| v.to_string())?;
    if tok.len() != 64 { return None; }
    let now = util::now();
    let found = read_devices().into_iter().find(|d| ct_eq(d["token"].as_str().unwrap_or(""), &tok))
        .filter(|d| d["login"].as_str() == Some(login) && d["created"].as_u64().unwrap_or(0) + DEVICE_SECS > now)?;
    if now.saturating_sub(found["seen"].as_u64().unwrap_or(0)) > 60 {
        let id = found["id"].clone();
        let _ = with_devices(|v| {
            let Some(d) = v.iter_mut().find(|d| d["id"] == id) else { return ((), false) };
            d["seen"] = json!(now);
            ((), true)
        });
    }
    Some(found)
}

// ---------- сопряжение ----------

static PAIR_LOCK: Mutex<()> = Mutex::new(());

fn pair_check(code: &str, name: &str, login: &str) -> Result<Value, String> {
    let _g = PAIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let f = pair_file();
    let Some(mut p) = fs::read(&f).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
        return Err("нет кода — на ПК: nest mobile pair".into());
    };
    if util::now().saturating_sub(p["ts"].as_u64().unwrap_or(0)) > PAIR_TTL {
        let _ = fs::remove_file(&f);
        return Err("код истёк — на ПК: nest mobile pair".into());
    }
    if !ct_eq(&norm_code(code), p["code"].as_str().unwrap_or("-")) {
        let fails = p["fails"].as_u64().unwrap_or(0) + 1;
        if fails >= PAIR_TRIES { let _ = fs::remove_file(&f); return Err("неверный код; код сгорел — новый: nest mobile pair".into()); }
        p["fails"] = json!(fails);
        let _ = crate::boards::write_atomic(&f, p.to_string().as_bytes());
        return Err(format!("неверный код (осталось попыток: {})", PAIR_TRIES - fails));
    }
    let _ = fs::remove_file(&f); // одноразовый
    let tok: String = random_bytes(32).iter().map(|x| format!("{x:02x}")).collect();
    let id: String = random_bytes(3).iter().map(|x| format!("{x:02x}")).collect();
    if tok.len() != 64 || id.len() != 6 { return Err("нет /dev/urandom".into()); }
    let pname = p["name"].as_str().unwrap_or("");
    let name: String = util::safe_text(if pname.is_empty() { name } else { pname }, false).chars().take(40).collect();
    let now = util::now();
    let dev = json!({ "id": id, "name": if name.trim().is_empty() { "телефон".to_string() } else { name },
                      "token": tok, "login": login, "created": now, "seen": now, "push": null });
    with_devices(|v| { v.push(dev.clone()); ((), true) })?;
    Ok(dev)
}

// ---------- агенты и чат ----------

pub(crate) fn agents() -> Vec<Value> {
    let st = state::all();
    let live: Vec<String> = tmux::sessions().into_iter().map(|s| s.name).collect();
    reg::all().iter().map(|w| {
        let s = crate::side::status(w, &st, &live);
        let mark = crate::style::Mark { icon: s.icon, label: s.label, color: s.color };
        let a = st.iter().find(|a| a.ws.as_deref() == Some(w.name.as_str()));
        let task = a.map(|a| a.task.as_str()).filter(|t| !t.is_empty()).unwrap_or(&w.task);
        json!({ "name": w.name, "title": util::safe_text(&w.title, false), "profile": w.profile_name(),
                "agent": crate::agents::Kind::parse(&w.agent).title(), "bot": crate::side::is_bot(w), "parent": w.parent,
                "st": crate::remote::key_of(&mark), "label": s.label, "since": s.since,
                "task": util::clip(&util::safe_text(task, false), 300),
                "msg": cut(a.map(|a| a.msg.as_str()).unwrap_or(""), 600) })
    }).collect()
}

/// Многострочный текст агента для экрана: без управляющих последовательностей, не длиннее n символов
/// (util::clip склеил бы строки).
fn cut(s: &str, n: usize) -> String {
    let t = util::safe_text(s, true);
    if t.chars().count() <= n { t } else { t.chars().take(n - 1).chain(['…']).collect() }
}

/// Транскрипт Claude пространства: <папка аккаунта>/projects/<папка>/<самое свежее продолжение>.jsonl.
fn transcript(w: &reg::Ws) -> Option<PathBuf> {
    if crate::agents::Kind::parse(&w.agent) != crate::agents::Kind::Claude || w.session.is_empty() { return None; }
    let proj = crate::chain::project_dir(&w.account()?.config_dir(), &w.dir);
    Some(proj.join(format!("{}.jsonl", crate::chain::latest(&proj, &w.session))))
}

const CHAT_TAIL: u64 = 768 << 10;
const CHAT_MAX: usize = 80;

/// Сообщения из хвоста транскрипта: владелец, ответы агента, инструменты одной строкой. Служебное — мимо.
fn parse_chat(buf: &[u8]) -> Vec<Value> {
    let text = String::from_utf8_lossy(buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if buf.len() as u64 >= CHAT_TAIL && !lines.is_empty() { lines.remove(0); } // первая строка обрезана
    let clean = |t: &str| cut(t.trim(), 8000);
    let mut out = vec![];
    for l in lines {
        let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
        if v["isSidechain"].as_bool() == Some(true) || v["isMeta"].as_bool() == Some(true) { continue; }
        let ts = v["timestamp"].as_str().unwrap_or("");
        let content = &v["message"]["content"];
        match v["type"].as_str() {
            Some("user") => {
                let t = match content {
                    Value::String(s) => s.clone(),
                    Value::Array(a) => a.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>().join("\n"),
                    _ => String::new(),
                };
                if !t.trim().is_empty() && !crate::hook::is_service(&t) {
                    out.push(json!({ "role": "user", "text": clean(&t), "ts": ts }));
                }
            }
            Some("assistant") => for b in content.as_array().into_iter().flatten() {
                match b["type"].as_str() {
                    Some("text") if !b["text"].as_str().unwrap_or("").trim().is_empty() =>
                        out.push(json!({ "role": "agent", "text": clean(b["text"].as_str().unwrap_or("")), "ts": ts })),
                    Some("tool_use") => {
                        let t = format!("{}{}", b["name"].as_str().unwrap_or("?"), crate::hook::describe(&b["input"]));
                        out.push(json!({ "role": "tool", "text": util::clip(&util::safe_text(&t, false), 200), "ts": ts }));
                    }
                    _ => {}
                }
            },
            _ => {}
        }
    }
    let skip = out.len().saturating_sub(CHAT_MAX);
    out.into_iter().skip(skip).collect()
}

fn chat(ws: &str, seen: &str) -> Resp {
    match chat_value(ws, seen) { Some(v) => jresp(200, v), None => err(404, format!("нет пространства «{ws}»")) }
}

/// Хвост чата (и для `nest api chat`): {messages, m} | {same, m} | {messages: [], note}; None — нет пространства.
pub(crate) fn chat_value(ws: &str, seen: &str) -> Option<Value> {
    let w = reg::load(ws)?;
    let Some(p) = transcript(&w) else {
        return Some(json!({ "messages": [], "note": "чат показываю только у Claude", "m": "" }));
    };
    // mtime — только stat; не менялся (и не «только что») — не читаем файл заново
    let m = crate::chain::mtime(&p).map(|x| x.to_string()).unwrap_or_default();
    if !m.is_empty() && m == seen && util::now().saturating_sub(m.parse().unwrap_or(0)) > 3 {
        return Some(json!({ "same": true, "m": m }));
    }
    Some(match crate::iso::read_tail(&p, CHAT_TAIL) {
        Ok(b) => json!({ "messages": parse_chat(&b), "m": m }),
        Err(_) => json!({ "messages": [], "note": "разговора ещё нет", "m": "" }),
    })
}

// ---------- push ----------

fn b64url(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() { s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char); }
    }
    s
}

fn openssl(args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let mut c = Command::new("openssl").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().map_err(|e| format!("openssl: {e}"))?;
    if let Some(mut i) = c.stdin.take() { let _ = i.write_all(input); }
    let o = c.wait_with_output().map_err(|e| e.to_string())?;
    if !o.status.success() { return Err(format!("openssl: {}", String::from_utf8_lossy(&o.stderr).trim())); }
    Ok(o.stdout)
}

/// Ключ VAPID (P-256) — файл 600 в ~/.local/share/nest/mobile; создаётся один раз.
fn vapid_key() -> Result<PathBuf, String> {
    let f = vapid_file();
    if !f.is_file() {
        ensure_dir()?;
        let pem = openssl(&["ecparam", "-name", "prime256v1", "-genkey", "-noout"], b"")?;
        crate::boards::write_atomic(&f, &pem)?;
    }
    Ok(f)
}

/// Открытый ключ VAPID: 65 байт (04‖X‖Y) в base64url — его отдаём PushManager.subscribe.
fn vapid_pub() -> Result<String, String> {
    let k = vapid_key()?;
    let der = openssl(&["ec", "-in", &k.to_string_lossy(), "-pubout", "-outform", "DER"], b"")?;
    let raw = der.get(der.len().saturating_sub(65)..).filter(|r| r.len() == 65 && r[0] == 4).ok_or("ключ VAPID не P-256")?;
    Ok(b64url(raw))
}

/// Подпись ECDSA в DER (SEQUENCE{r, s}) → r‖s по 32 байта (так её ждёт JWT ES256).
fn der_to_raw(d: &[u8]) -> Option<[u8; 64]> {
    let mut i = 2;
    if d.first() != Some(&0x30) || d.len() < 8 { return None; }
    if d[1] & 0x80 != 0 { i += (d[1] & 0x7f) as usize; }
    let mut out = [0u8; 64];
    for half in 0..2 {
        if d.get(i) != Some(&0x02) { return None; }
        let n = *d.get(i + 1)? as usize;
        let mut x = d.get(i + 2..i + 2 + n)?;
        while x.len() > 32 && x[0] == 0 { x = &x[1..]; }
        if x.len() > 32 { return None; }
        out[half * 32 + 32 - x.len()..half * 32 + 32].copy_from_slice(x);
        i += 2 + n;
    }
    Some(out)
}

fn jwt(aud: &str) -> Result<String, String> {
    let head = b64url(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = b64url(json!({ "aud": aud, "exp": util::now() + 12 * 3600, "sub": "mailto:nest@localhost" }).to_string().as_bytes());
    let data = format!("{head}.{claims}");
    let der = openssl(&["dgst", "-sha256", "-sign", &vapid_key()?.to_string_lossy()], data.as_bytes())?;
    let raw = der_to_raw(&der).ok_or("подпись openssl не разобрать")?;
    Ok(format!("{data}.{}", b64url(&raw)))
}

/// Адрес подписки — только https известных push-служб (иначе сервер слал бы запросы куда скажет устройство).
fn push_ok(ep: &str) -> Option<&str> {
    let rest = ep.strip_prefix("https://")?;
    let host = rest.split('/').next()?;
    let good = ep.len() < 2048 && ep.chars().all(|c| c.is_ascii_graphic() && c != '"' && c != '\\')
        && (host == "fcm.googleapis.com" || host == "updates.push.services.mozilla.com" || host == "web.push.apple.com"
            || host.ends_with(".notify.windows.com"));
    good.then_some(host)
}

/// Пустой push (без содержимого — шифровать нечего, служба push ничего не узнаёт); код ответа службы.
fn tickle(ep: &str) -> Result<u16, String> {
    let host = push_ok(ep).ok_or("адрес подписки не годится")?;
    let auth = format!("vapid t={}, k={}", jwt(&format!("https://{host}"))?, vapid_pub()?);
    // заголовки и адрес — конфигом через stdin: в argv их видно всем в /proc
    let conf = format!("url = \"{ep}\"\nrequest = \"POST\"\nheader = \"Authorization: {auth}\"\nheader = \"TTL: 86400\"\n\
                        header = \"Urgency: high\"\nheader = \"Content-Length: 0\"\n");
    let mut c = Command::new("curl").args(["-sS", "-o", "/dev/null", "-w", "%{http_code}", "--max-time", "20", "--proto", "=https", "-K", "-"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("curl: {e}"))?;
    if let Some(mut i) = c.stdin.take() { let _ = i.write_all(conf.as_bytes()); }
    let o = c.wait_with_output().map_err(|e| e.to_string())?;
    String::from_utf8_lossy(&o.stdout).trim().parse().map_err(|_| format!("curl: {}", String::from_utf8_lossy(&o.stderr).trim()))
}

fn add_event(ev: Value) {
    let mut v: Vec<Value> = fs::read(events_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    v.push(ev);
    let skip = v.len().saturating_sub(30);
    let v: Vec<Value> = v.into_iter().skip(skip).collect();
    let _ = fs::create_dir_all(util::state_dir());
    let _ = crate::boards::write_atomic(&events_file(), Value::Array(v).to_string().as_bytes());
}

/// Из хука: агент перешёл в «ждёт тебя» / «готово». Окно открыто (владелец за ПК) — телефон не беспокоим.
pub fn on_state(ws: &str, st: state::St) {
    if !matches!(st, state::St::Waiting | state::St::Done) { return; }
    if !fs::read_to_string(devices_file()).is_ok_and(|t| t.contains("\"endpoint\"")) { return; }
    if tmux::attached(ws) { return; }
    util::fire("setsid", &["-f", &util::nest_bin(), "mobile", "push", ws, st.key()]);
}

/// Записать событие (только имя и статус — без текста переписки) и толкнуть все подписки.
fn push(ws: &str, key: &str) -> i32 {
    let title = if key == "test" { "nest: проверка связи".to_string() } else {
        let Some(w) = reg::load(ws) else { return 1 };
        let who = if crate::side::is_bot(&w) { format!("бот {ws}") } else { ws.to_string() };
        match key { "waiting" => format!("{who} ждёт тебя"), "done" => format!("{who}: готово"), _ => return 2 }
    };
    add_event(json!({ "ts": util::now(), "ws": ws, "key": key, "title": title }));
    let subs: Vec<(String, String)> = read_devices().iter()
        .filter_map(|d| Some((d["id"].as_str()?.to_string(), d["push"]["endpoint"].as_str()?.to_string()))).collect();
    let mut rc = if subs.is_empty() { 1 } else { 0 };
    for (id, ep) in subs {
        let r = tickle(&ep);
        util::log("mobile.log", &format!("push {id} {key} {ws}: {}", match &r { Ok(c) => c.to_string(), Err(e) => e.clone() }));
        match r {
            Ok(c) if (200..300).contains(&c) => {}
            // подписки больше нет (приложение удалили, уведомления выключили) — забыть её
            Ok(404) | Ok(410) => { let _ = with_devices(|v| { for d in v.iter_mut().filter(|d| d["id"] == id.as_str()) { d["push"] = Value::Null; } ((), true) }); rc = 1; }
            _ => rc = 1,
        }
    }
    rc
}

// ---------- HTTP ----------

fn cookie(val: &str, age: u64) -> (String, String) {
    ("Set-Cookie".into(), format!("{COOKIE}={val}; Path=/; Max-Age={age}; HttpOnly; Secure; SameSite=Strict"))
}

fn handle(r: &Req, peer_ok: bool, login: &str, host: &str) -> (Resp, bool) {
    // сокет 0600: сюда доходят только tailscaled (root) и сам владелец; агенты ag-* — нет
    if !peer_ok { return (err(403, "только tailscaled и владелец"), true); }
    if login.is_empty() || host.is_empty() {
        return (err(503, "не знаю логин/имя машины в tailnet: tailscale up или nest config mobile-login/mobile-host"), true);
    }
    // ставит tailscaled (tailscale serve) для пользователя tailnet; у Funnel (интернет) его нет
    if r.h("tailscale-user-login") != login { return (err(403, "только владелец tailnet"), true); }
    let Some(api) = r.path.strip_prefix("/api/") else {
        if r.method != "GET" { return (err(405, "только GET"), true); }
        // страница без секретов: её видит и ещё не привязанный телефон (там — форма кода). Sec-Fetch-Site здесь
        // не проверяем: адрес из QR (Google Lens) Chrome открывает как переход с чужого сайта — cross-site
        return (crate::boards::static_file(&web_dir(), r.path.trim_start_matches('/')), false);
    };
    let site = r.h("sec-fetch-site");
    if !site.is_empty() && site != "same-origin" && site != "none" { return (err(403, "чужой сайт"), true); }
    if r.h("x-nest") != "1" { return (err(403, "нужен заголовок X-Nest"), true); }
    let post = r.method == "POST";
    if post && r.h("origin") != format!("https://{host}") { return (err(403, "чужой Origin"), true); }
    let body = String::from_utf8_lossy(&r.body).to_string();
    if (api, post) == ("pair", true) {
        let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        return match pair_check(v["code"].as_str().unwrap_or(""), v["name"].as_str().unwrap_or(""), login) {
            Ok(d) => {
                util::notify(&util::Note { title: "nest: привязан телефон", body: &format!("{} ({})", d["name"].as_str().unwrap_or(""), d["id"].as_str().unwrap_or("")), urg: None, icon: None, tag: None });
                let mut x = jresp(200, json!({ "ok": true, "id": d["id"] }));
                x.headers.push(cookie(d["token"].as_str().unwrap_or(""), DEVICE_SECS));
                (x, true)
            }
            Err(e) => (err(403, e), true),
        };
    }
    let Some(dev) = device(r, login) else { return (jresp(401, json!({ "error": "устройство не привязано", "pair": true })), true) };
    let id = dev["id"].as_str().unwrap_or("").to_string();
    let ws = r.q("ws");
    let ws_ok = || crate::ws::valid_name(ws) && reg::load(ws).is_some();
    let x = match (api, post) {
        ("state", false) => {
            let c = util::Colors::load();
            let colors: serde_json::Map<String, Value> = ["bg", "surface", "fg", "muted", "accent", "accent2", "cyan", "magenta", "green", "yellow", "red"]
                .iter().map(|k| (k.to_string(), json!(c.hex(k)))).collect();
            let profiles: Vec<Value> = crate::profile::all().iter().map(|p| json!({ "name": p.name, "color": p.color })).collect();
            jresp(200, json!({ "device": { "id": id, "name": dev["name"] }, "push": !dev["push"].is_null(),
                               "vapid": vapid_pub().unwrap_or_default(), "profiles": profiles, "colors": colors }))
        }
        ("agents", false) => jresp(200, json!({ "agents": agents() })),
        ("chat", false) if ws_ok() => chat(ws, r.q("m")),
        ("send", true) if ws_ok() => {
            let text = body.trim();
            if text.is_empty() || text.chars().count() > 8000 { return (err(400, "пустое или длиннее 8000 символов"), true); }
            let w = reg::load(ws).unwrap();
            if crate::agents::Kind::parse(&w.agent).proc_name().is_none() { return (err(400, "своей команде (cmd:) с телефона не пишу"), true); }
            match crate::boards::send_to(&w.profile_name(), ws, text) {
                Ok(m) => jresp(200, json!({ "ok": true, "msg": m })),
                Err(e) => err(409, e),
            }
        }
        // запрос в окне агента: логика — в `nest dialog`/`nest answer` (их же зовёт приложение по ssh)
        ("dialog", false) if ws_ok() => match nest_json(&["dialog", ws, "--json"]) {
            Ok((_, v)) => jresp(200, v),
            Err(e) => err(500, e),
        },
        ("answer", true) if ws_ok() => {
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let (fp, ans, text) = (v["fp"].as_str().unwrap_or(""), v["answer"].as_str().unwrap_or(""), v["text"].as_str().unwrap_or(""));
            let ans_ok = ans == "yes" || ans == "no" || (!ans.is_empty() && ans.len() <= 2 && ans.bytes().all(|b| b.is_ascii_digit()));
            if fp.len() != 16 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) || !ans_ok || text.chars().count() > 2000 {
                return (err(400, "плохой ответ"), true);
            }
            let from = format!("телефона {}", util::clip(dev["name"].as_str().unwrap_or(&id), 40));
            match nest_json(&["answer", ws, fp, ans, "--text", text, "--from", &from]) {
                Ok((0, v)) => jresp(200, v),
                Ok((2..=4, v)) => jresp(409, v),
                Ok((_, v)) => jresp(400, v),
                Err(e) => err(500, e),
            }
        }
        ("wake", true) if ws_ok() => {
            if tmux::exists(ws) { jresp(200, json!({ "ok": true, "msg": "уже не спит" })) }
            else { match crate::boards::spawn_nest(&["wake", ws]) { Ok(()) => jresp(200, json!({ "ok": true, "msg": format!("поднимаю «{ws}»") })), Err(e) => err(500, e) } }
        }
        ("push", true) => {
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let ep = v["endpoint"].as_str().unwrap_or("").to_string();
            if push_ok(&ep).is_none() { return (err(400, "адрес подписки не годится"), true); }
            let _ = with_devices(|v| { for d in v.iter_mut().filter(|d| d["id"] == id.as_str()) { d["push"] = json!({ "endpoint": ep }); } ((), true) });
            jresp(200, json!({ "ok": true }))
        }
        ("push-off", true) => {
            let _ = with_devices(|v| { for d in v.iter_mut().filter(|d| d["id"] == id.as_str()) { d["push"] = Value::Null; } ((), true) });
            jresp(200, json!({ "ok": true }))
        }
        ("events", false) => {
            let since: u64 = r.q("since").parse().unwrap_or(0);
            let v: Vec<Value> = fs::read(events_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            jresp(200, json!({ "events": v.into_iter().filter(|e| e["ts"].as_u64().unwrap_or(0) > since).collect::<Vec<_>>() }))
        }
        ("logout", true) => {
            let _ = with_devices(|v| { let n = v.len(); v.retain(|d| d["id"] != id.as_str()); ((), v.len() != n) });
            let mut x = jresp(200, json!({ "ok": true }));
            x.headers.push(cookie("", 0));
            x
        }
        ("chat" | "send" | "wake" | "dialog" | "answer", _) => err(404, format!("нет пространства «{ws}»")),
        _ => err(404, "нет такого метода"),
    };
    (x, true)
}

/// `nest <args>` → (код, JSON из stdout).
fn nest_json(args: &[&str]) -> Result<(i32, Value), String> {
    let o = std::process::Command::new(util::nest_bin()).args(args).stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null()).output().map_err(|e| e.to_string())?;
    let v = serde_json::from_slice(&o.stdout).map_err(|_| "nest не ответил JSON".to_string())?;
    Ok((o.status.code().unwrap_or(1), v))
}

#[repr(C)]
struct PollFd { fd: i32, events: i16, revents: i16 }
extern "C" { fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32; }

fn listener() -> Result<UnixListener, String> {
    use std::os::unix::io::FromRawFd;
    let pid: i32 = std::env::var("LISTEN_PID").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let fds: i32 = std::env::var("LISTEN_FDS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if pid == unsafe { getpid() } && fds >= 1 {
        for k in ["LISTEN_PID", "LISTEN_FDS", "LISTEN_FDNAMES"] { std::env::remove_var(k); }
        // SAFETY: fd 3 отдал systemd (nest-mobile.socket)
        let l = unsafe { UnixListener::from_raw_fd(3) };
        l.local_addr().map_err(|e| format!("fd 3 — не unix-сокет: {e}"))?;
        return Ok(l);
    }
    let p = sock();
    if UnixStream::connect(&p).is_ok() { return Err(format!("{} уже слушает другой сервер", p.display())); }
    let _ = fs::remove_file(&p);
    let l = UnixListener::bind(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    Ok(l)
}

fn serve(idle: u64) -> i32 {
    use std::os::unix::io::AsRawFd;
    let l = match listener() { Ok(l) => l, Err(e) => { eprintln!("nest mobile: {e}"); return 1; } };
    let me = unsafe { getuid() };
    let (login, host) = who();
    let who = Arc::new((login, host));
    let start = Instant::now();
    let active = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(AtomicU64::new(0));
    loop {
        let mut p = PollFd { fd: l.as_raw_fd(), events: 1, revents: 0 };
        if unsafe { poll(&mut p, 1, 1000) } <= 0 {
            let quiet = start.elapsed().as_secs().saturating_sub(last.load(Ordering::Relaxed));
            if idle > 0 && active.load(Ordering::Relaxed) == 0 && quiet >= idle { return 0; }
            continue;
        }
        let Ok((mut s, _)) = l.accept() else { continue };
        last.store(start.elapsed().as_secs(), Ordering::Relaxed);
        active.fetch_add(1, Ordering::Relaxed);
        let (act, last2, who) = (active.clone(), last.clone(), who.clone());
        let spawned = std::thread::Builder::new().stack_size(512 << 10).spawn(move || {
            let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
            let peer_ok = crate::iso::peer(&s).is_some_and(|(_, uid)| uid == 0 || uid == me);
            match read_req(&mut s) {
                Ok(r) => { let (x, api) = handle(&r, peer_ok, &who.0, &who.1); write_resp(&mut s, x, api, CSP); }
                Err(code) => write_resp(&mut s, err(code, "плохой запрос"), true, CSP),
            }
            last2.store(start.elapsed().as_secs(), Ordering::Relaxed);
            act.fetch_sub(1, Ordering::Relaxed);
        });
        if spawned.is_err() { active.fetch_sub(1, Ordering::Relaxed); }
    }
}

// ---------- CLI ----------

fn pair_cli(name: &str) -> i32 {
    let (login, host) = who();
    if login.is_empty() || host.is_empty() {
        eprintln!("nest: не знаю логин и имя машины в tailnet — Tailscale подключён? (sudo tailscale up --ssh)\n\
                   или задай: nest config mobile-login <логин> · nest config mobile-host <машина>.<tailnet>.ts.net");
        return 1;
    }
    if let Err(e) = vapid_key() { eprintln!("nest: ключ push: {e}"); return 1; }
    let code = match new_code() { Ok(c) => c, Err(e) => { eprintln!("nest: {e}"); return 1; } };
    let p = json!({ "ts": util::now(), "code": code, "fails": 0, "name": util::safe_text(name, false) });
    let f = pair_file();
    // файл 600 в $XDG_RUNTIME_DIR (700): код не уходит ни в argv, ни в журнал
    if let Err(e) = crate::boards::write_atomic(&f, p.to_string().as_bytes()) { eprintln!("nest: {e}"); return 1; }
    if real_session() {
        let _ = Command::new("systemctl").args(["--user", "enable", "--now", "nest-mobile.socket"])
            .stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let sock = sock();
    let served = Command::new("tailscale").args(["serve", "status", "--json"]).stderr(Stdio::null()).output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&*sock.to_string_lossy())).unwrap_or(false);
    let url = format!("https://{host}/#pair={code}");
    println!("Привязать телефон (пускаю только вход Tailscale {login}):");
    if !served {
        println!("\n  0) Один раз (root): sudo tailscale serve --bg unix:{}\n     \
                  (если попросит — включи HTTPS для tailnet по ссылке из вывода)", sock.display());
    }
    println!("\n  1) На телефоне — приложение Tailscale, вход тем же аккаунтом, VPN включён.\n  \
              2) Открой в Chrome: {url}\n     или https://{host} и введи код: {}-{}\n  \
              3) Chrome → ⋮ → «Установить приложение» (или «Добавить на главный экран»).\n\nКод действует {PAIR_TTL} с, один раз.",
             &code[..4], &code[4..]);
    if Command::new("qrencode").args(["-t", "ANSIUTF8", "-m", "2", &url]).status().is_ok_and(|s| s.success()) {
        println!("(QR — адрес с кодом)");
    }
    0
}

fn devices_cli() -> i32 {
    let v = read_devices();
    if v.is_empty() { println!("привязанных устройств нет (nest mobile pair)"); return 0; }
    for d in v {
        println!("{:<8} {:<24} {:<6} привязан {}, был {}{}", d["id"].as_str().unwrap_or(""), util::clip(d["name"].as_str().unwrap_or(""), 24),
                 if d["push"].is_null() { "" } else { "push" }, util::stamp(d["created"].as_u64().unwrap_or(0)),
                 util::age(d["seen"].as_u64().unwrap_or(0)), d["login"].as_str().map(|l| format!("  ({l})")).unwrap_or_default());
    }
    0
}

fn revoke(id: &str) -> i32 {
    match with_devices(|v| { let n = v.len(); v.retain(|d| id != "all" && d["id"] != id); (n - v.len(), n != v.len()) }) {
        Ok(0) => { eprintln!("nest: нет устройства «{id}» (nest mobile devices)"); 1 }
        Ok(n) => { println!("отозвано: {n}"); 0 }
        Err(e) => { eprintln!("nest: {e}"); 1 }
    }
}

pub fn cli(rest: &[&str]) -> i32 {
    match rest {
        ["serve"] => serve(120),
        ["serve", "--idle", s] => serve(s.parse().unwrap_or(120)),
        ["pair"] => pair_cli(""),
        ["pair", name @ ..] => pair_cli(&name.join(" ")),
        ["devices"] | ["ls"] => devices_cli(),
        ["revoke", id] => revoke(id),
        ["push", "--test"] => push("", "test"),
        ["push", ws, key] => push(ws, key),
        _ => {
            println!("nest mobile — nest с телефона (PWA через Tailscale)
  nest mobile pair [имя]       код на 120 с (и QR) — привязать телефон; там же — что сделать один раз
  nest mobile devices          привязанные устройства · nest mobile revoke <id|all> — отозвать
  nest mobile push --test      проверочное уведомление
  nest config mobile-login <логин|auto> · mobile-host <машина.tailnet.ts.net|auto>");
            if rest.is_empty() { 0 } else { 2 }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url() {
        assert_eq!(b64url(b""), "");
        assert_eq!(b64url(b"f"), "Zg");
        assert_eq!(b64url(b"fo"), "Zm8");
        assert_eq!(b64url(b"foo"), "Zm9v");
        assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn der_signature() {
        // r с ведущим 0 (старший бит), s короче 32 байт — дополняется нулями слева
        let mut d = vec![0x30, 0x45, 0x02, 0x21, 0x00];
        d.extend([0x80u8; 32]);
        d.extend([0x02, 0x20]);
        d.extend([0x01u8; 32]);
        d[1] = (d.len() - 2) as u8;
        let r = der_to_raw(&d).unwrap();
        assert_eq!(&r[..32], &[0x80u8; 32]);
        assert_eq!(&r[32..], &[0x01u8; 32]);
        let short = [0x30, 0x06, 0x02, 0x01, 0x05, 0x02, 0x01, 0x07];
        let r = der_to_raw(&short).unwrap();
        assert_eq!((r[31], r[63], r[0]), (5, 7, 0));
        assert!(der_to_raw(&[0x31, 0x00]).is_none());
    }

    #[test]
    fn push_hosts() {
        assert_eq!(push_ok("https://fcm.googleapis.com/fcm/send/abc:def"), Some("fcm.googleapis.com"));
        for bad in ["http://fcm.googleapis.com/x", "https://evil.com/x", "https://fcm.googleapis.com.evil.com/x",
                    "https://127.0.0.1/x", "https://fcm.googleapis.com/a\"b", "https://fcm.googleapis.com/a b", "https://x@fcm.googleapis.com/"] {
            assert!(push_ok(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn codes() {
        let c = new_code().unwrap();
        assert_eq!(c.len(), 8);
        assert!(c.bytes().all(|b| CODE_ABC.contains(&b)));
        assert_eq!(norm_code(" abcd-efgh "), "ABCDEFGH");
    }

    #[test]
    fn chat_lines() {
        let t = [
            r#"{"type":"user","message":{"content":"привет\nвторая строка"},"timestamp":"t1"}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"служебное"}}"#,
            r#"{"type":"user","message":{"content":"<system-reminder>x</system-reminder>"}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"вывод"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"…"},{"type":"text","text":"ответ \u001b[31mкрасный"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"ls -la"}}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"сабагент"}]}}"#,
            "не json",
        ].join("\n");
        let v = parse_chat(t.as_bytes());
        let got: Vec<(String, String)> = v.iter().map(|m| (m["role"].as_str().unwrap().into(), m["text"].as_str().unwrap().into())).collect();
        assert_eq!(got, vec![("user".into(), "привет\nвторая строка".into()), ("agent".into(), "ответ красный".into()), ("tool".into(), "Bash: ls -la".into())]);
    }
}
