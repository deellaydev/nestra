// Git воркера для правой панели окна бота (side.rs): ветка пространства и MR/PR этой ветки.
// Ветка — каждый раз локально, без процессов: HEAD из .git (у worktree .git — файл «gitdir: …»).
// MR — фоном (fetch, его зовёт панель из своего потока), не чаще раза в MR_EVERY на пространство, кэш в
// $XDG_RUNTIME_DIR/nest-mr/<пространство>.json (tmpfs, до перезагрузки). GitLab — glab, GitHub — gh, оба с
// окружением профиля воркера (Ws::env: GLAB_CONFIG_DIR профиля, PATH, git), хост — по remote origin.
// Нет glab/gh, нет входа, нет сети, нет MR — пустая запись в кэше, молча (повтор — через MR_EVERY).
// Токены не читаем: glab и gh берут их сами.
use crate::reg::Ws;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Как часто спрашивать MR одного пространства (с).
pub const MR_EVERY: u64 = 150;

#[derive(Clone, Debug, Default)]
pub struct Mr {
    pub num: String,   // «!123» (GitLab) или «#45» (GitHub)
    pub state: String, // open | draft | merged | closed
    pub pipe: String,  // ok | fail | run | "" (нет / отменён)
    pub approvals: u32,
    pub url: String,
}

/// Текущая ветка папки (поднимаясь к корню репозитория). None — не git или отсоединённый HEAD.
pub fn branch(dir: &str) -> Option<String> {
    let mut d = Some(Path::new(dir));
    while let Some(p) = d {
        let g = p.join(".git");
        let gitdir = if g.is_dir() {
            Some(g)
        } else if g.is_file() {
            let t = crate::iso::read_text(&g, 4096)?; // worktree агента — читает он сам
            let rel = t.trim().strip_prefix("gitdir:")?.trim().to_string();
            Some(if Path::new(&rel).is_absolute() { PathBuf::from(rel) } else { p.join(rel) })
        } else {
            None
        };
        if let Some(gd) = gitdir {
            let head = crate::iso::read_text(&gd.join("HEAD"), 4096)?;
            return head.trim().strip_prefix("ref: refs/heads/").map(str::to_string);
        }
        d = p.parent();
    }
    None
}

pub fn cache_dir() -> PathBuf {
    std::env::var("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|_| crate::util::state_dir()).join("nest-mr")
}

/// Файл кэша — и для панели: по его времени изменения она перечитывает данные.
pub fn cache_path(ws: &str) -> PathBuf {
    cache_dir().join(format!("{ws}.json"))
}

/// Из кэша: (когда спрашивали, для какой ветки, MR если есть).
pub fn cached(ws: &str) -> Option<(u64, String, Option<Mr>)> {
    let v: Value = serde_json::from_str(&fs::read_to_string(cache_path(ws)).ok()?).ok()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mr = (!s("num").is_empty()).then(|| Mr {
        num: s("num"), state: s("state"), pipe: s("pipe"), url: s("url"),
        approvals: v.get("approvals").and_then(Value::as_u64).unwrap_or(0) as u32,
    });
    Some((v.get("ts").and_then(Value::as_u64).unwrap_or(0), s("branch"), mr))
}

/// Пора ли спрашивать заново (давно или ветка сменилась).
pub fn stale(ws: &str, branch: &str) -> bool {
    match cached(ws) {
        Some((ts, b, _)) => b != branch || crate::util::now().saturating_sub(ts) >= MR_EVERY,
        None => true,
    }
}

/// Спросить MR/PR ветки и записать в кэш (долго — звать из отдельного потока).
pub fn fetch(w: &Ws, branch: &str) {
    let mr = query(w, branch);
    let m = mr.clone().unwrap_or_default();
    let v = json!({ "ts": crate::util::now(), "branch": branch, "num": m.num, "state": m.state, "pipe": m.pipe,
                    "approvals": m.approvals, "url": m.url });
    let _ = fs::create_dir_all(cache_dir());
    let p = cache_path(&w.name);
    let tmp = p.with_extension("tmp");
    if fs::write(&tmp, v.to_string()).is_ok() {
        let _ = fs::rename(tmp, p);
    }
}

/// Команда в папке воркера с окружением его профиля; не дольше 20 с; без вопросов и проверки обновлений.
fn cmd(w: &Ws, args: &[&str]) -> Option<Value> {
    let mut a = vec!["20"];
    a.extend_from_slice(args);
    serde_json::from_slice(&run(&w.profile_name(), w.env(), &w.dir, "timeout", &a)?).ok()
}

/// prog с окружением профиля — от имени его агента, если профиль изолирован (iso::command_of: его glab, его
/// GLAB_CONFIG_DIR); stdout при успехе. Переменные — через env-список: sudo своё окружение сбрасывает.
pub fn run(profile: &str, mut env: Vec<(String, String)>, dir: &str, prog: &str, args: &[&str]) -> Option<Vec<u8>> {
    for (k, v) in [("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1"), ("NO_PROMPT", "1"), ("GLAB_CHECK_UPDATE", "false")] {
        env.push((k.into(), v.into()));
    }
    let mut c = crate::iso::command_of(profile, prog, &env);
    // папка агента (или уже удалённая) — не рабочая папка glab/gh владельца (они читали бы его git-настройки);
    // проект и так назван явно
    let cwd = if crate::profile::isolated(profile) || crate::iso::under_agent(Path::new(dir)) || !Path::new(dir).is_dir() { "/" } else { dir };
    c.args(args).current_dir(cwd).stdin(Stdio::null()).stderr(Stdio::null());
    let out = c.output().ok().filter(|o| o.status.success())?;
    Some(out.stdout)
}

pub fn origin(w: &Ws) -> String {
    crate::iso::command(std::path::Path::new(&w.dir), "git", &[]).args(["-C", &w.dir, "remote", "get-url", "origin"]).stdin(Stdio::null()).stderr(Stdio::null())
        .output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// Ветка в адресе запроса: всё, кроме букв, цифр и -_.~/, — в %XX.
pub fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Хост и путь проекта из адреса remote: git@host:a/b.git, ssh://git@host:22/a/b.git, https://host/a/b.git.
pub fn host_path(url: &str) -> Option<(String, String)> {
    let u = url.trim();
    let (host, path) = if let Some(rest) = u.split_once("://").map(|x| x.1) {
        let (hp, path) = rest.split_once('/')?;
        let host = hp.rsplit('@').next()?.split(':').next()?;
        (host.to_string(), path.to_string())
    } else {
        let (hp, path) = u.split_once(':')?;
        (hp.rsplit('@').next()?.to_string(), path.to_string())
    };
    let path = path.trim_matches('/').trim_end_matches(".git").to_string();
    (!host.is_empty() && path.contains('/')).then_some((host, path))
}

fn query(w: &Ws, branch: &str) -> Option<Mr> {
    let (host, path) = host_path(&origin(w))?;
    if host == "github.com" { github(w, branch) } else { gitlab(w, branch, &host, &path) }
}

fn gitlab(w: &Ws, branch: &str, host: &str, path: &str) -> Option<Mr> {
    // проект — по пути из origin (а не плейсхолдером :id: тот — лишний запрос и 404 там, где glab не знает repo)
    let proj = format!("projects/{}", enc(path).replace('/', "%2F"));
    let api = |ep: String| cmd(w, &["glab", "api", "--hostname", host, &ep]);
    let list = api(format!("{proj}/merge_requests?source_branch={}&state=all&order_by=updated_at&per_page=1", enc(branch)))?;
    let m = list.as_array()?.first()?;
    let iid = m.get("iid")?.as_u64()?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let draft = m.get("draft").or_else(|| m.get("work_in_progress")).and_then(Value::as_bool).unwrap_or(false);
    let state = match s(m, "state").as_str() {
        "merged" => "merged",
        "closed" | "locked" => "closed",
        _ if draft => "draft",
        _ => "open",
    };
    // пайплайн и одобрения — только у открытого (у слитого/закрытого не нужны: два запроса сэкономлены)
    let (mut pipe, mut approvals) = (String::new(), 0);
    if state == "open" || state == "draft" {
        if let Some(full) = api(format!("{proj}/merge_requests/{iid}")) {
            let st = full.get("head_pipeline").map(|p| s(p, "status")).unwrap_or_default();
            pipe = match st.as_str() {
                "success" => "ok",
                "failed" => "fail",
                "running" | "pending" | "created" | "preparing" | "waiting_for_resource" | "scheduled" => "run",
                _ => "",
            }.into();
        }
        if let Some(a) = api(format!("{proj}/merge_requests/{iid}/approvals")) {
            approvals = a.get("approved_by").and_then(Value::as_array).map(|x| x.len() as u32).unwrap_or(0);
        }
    }
    Some(Mr { num: format!("!{iid}"), state: state.into(), pipe, approvals, url: s(m, "web_url") })
}

fn github(w: &Ws, branch: &str) -> Option<Mr> {
    let list = cmd(w, &["gh", "pr", "list", "--head", branch, "--state", "all", "--limit", "1",
                        "--json", "number,state,isDraft,url,statusCheckRollup,latestReviews"])?;
    let p = list.as_array()?.first()?;
    let draft = p.get("isDraft").and_then(Value::as_bool).unwrap_or(false);
    let state = match p.get("state").and_then(Value::as_str).unwrap_or("") {
        "MERGED" => "merged",
        "CLOSED" => "closed",
        _ if draft => "draft",
        _ => "open",
    };
    let checks: Vec<&Value> = p.get("statusCheckRollup").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
    let field = |c: &Value, k: &str| c.get(k).and_then(Value::as_str).unwrap_or("").to_uppercase();
    let pipe = if checks.is_empty() {
        ""
    } else if checks.iter().any(|c| matches!(field(c, "conclusion").as_str(), "FAILURE" | "TIMED_OUT" | "ACTION_REQUIRED") || field(c, "state") == "FAILURE" || field(c, "state") == "ERROR") {
        "fail"
    } else if checks.iter().any(|c| { let st = field(c, "status"); (!st.is_empty() && st != "COMPLETED") || field(c, "state") == "PENDING" }) {
        "run"
    } else {
        "ok"
    };
    let approvals = p.get("latestReviews").and_then(Value::as_array)
        .map(|a| a.iter().filter(|r| r.get("state").and_then(Value::as_str) == Some("APPROVED")).count() as u32).unwrap_or(0);
    Some(Mr {
        num: format!("#{}", p.get("number").and_then(Value::as_u64)?),
        state: state.into(),
        pipe: pipe.into(),
        approvals,
        url: p.get("url").and_then(Value::as_str).unwrap_or("").into(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn enc_branch() {
        assert_eq!(super::enc("nest/bp-529"), "nest/bp-529");
        assert_eq!(super::enc("a#b&c"), "a%23b%26c");
        let hp = |u: &str| super::host_path(u).map(|(h, p)| format!("{h} {p}"));
        assert_eq!(hp("git@gitlab.com:deellaydev/delyos.git").as_deref(), Some("gitlab.com deellaydev/delyos"));
        assert_eq!(hp("ssh://git@gitlab.example.com:2222/a/b/c.git").as_deref(), Some("gitlab.example.com a/b/c"));
        assert_eq!(hp("https://github.com/o/r").as_deref(), Some("github.com o/r"));
        assert_eq!(hp("ft-staging:x/y.git").as_deref(), Some("ft-staging x/y"));
    }
}

/// Слитый MR/PR ветки (для nest gc): (номер, sha последнего коммита MR). None — нет, нет glab/gh или входа.
pub fn merged_mr(w: &Ws, branch: &str) -> Option<(String, String)> {
    let (host, path) = host_path(&origin(w))?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if host == "github.com" {
        let list = cmd(w, &["gh", "pr", "list", "--head", branch, "--state", "merged", "--limit", "1", "--json", "number,headRefOid"])?;
        let p = list.as_array()?.first()?;
        return Some((format!("#{}", p.get("number")?.as_u64()?), s(p, "headRefOid")));
    }
    let ep = format!("projects/{}/merge_requests?source_branch={}&state=merged&per_page=1", enc(&path).replace('/', "%2F"), enc(branch));
    let list = cmd(w, &["glab", "api", "--hostname", &host, &ep])?;
    let m = list.as_array()?.first()?;
    Some((format!("!{}", m.get("iid")?.as_u64()?), s(m, "sha")))
}
