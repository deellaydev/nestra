// Профили и аккаунты.
// ПРОФИЛЬ — свои боты, проекты, пространства и свой git (имя, почта, SSH-ключ). Все профили работают
//   одновременно; в экране nest переключается только вид.
//   ~/.local/share/nest/profiles/<имя>.json        {name, color, projects, bots, git_name, git_email, ssh_key}
//   ~/.local/share/nest/profiles/<имя>.git.conf    [user] и core.sshCommand профиля (для includeIf)
//   ~/.local/share/nest/profiles/<имя>.gitconfig   GIT_CONFIG_GLOBAL агентов: общий ~/.gitconfig + .git.conf
// АККАУНТ — отдельная папка конфигурации агента (логин, настройки, история, доверие папкам):
//   Claude — CLAUDE_CONFIG_DIR, Codex — CODEX_HOME. Папка ~/.local/share/nest/accounts/<имя>/ (700),
//   описание рядом — <имя>.json {name, agent, profile}.
// Профиль «deellay» и аккаунты «claude» (~/.claude, ~/.claude.json) и «codex» (~/.codex) есть всегда
// и без файлов — это прежнее устройство системы, ему ничего переносить не нужно.
use crate::agents::Kind;
use crate::util::{data_dir, expand, home};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT: &str = "deellay";
/// Цвета плашек профилей — ключи темы (~/.config/nest/colors), по кругу.
pub const COLORS: [&str; 6] = ["accent", "green", "magenta", "yellow", "cyan", "red"];

#[derive(Clone, Debug)]
pub struct Profile {
    pub name: String,
    pub color: String,    // ключ цвета темы
    pub projects: String, // папка проектов (новые пространства, includeIf для git)
    pub bots: String,     // папка ботов
    pub git_name: String,
    pub git_email: String,
    pub ssh_key: String,  // путь к ключу; сам ключ создаёт владелец
}

#[derive(Clone, Debug)]
pub struct Account {
    pub name: String,
    pub agent: String,       // claude | codex
    pub profile: String,
    pub dir: Option<PathBuf>, // None — стандартная папка агента (~/.claude, ~/.codex)
}

fn profiles_dir() -> PathBuf {
    data_dir().join("profiles")
}

pub fn accounts_dir() -> PathBuf {
    data_dir().join("accounts")
}

fn read_json(p: &PathBuf) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(p).ok()?).ok()
}

/// Профиль по имени; файла нет — значения по умолчанию (для deellay — прежние ~/projects и ~/bots).
pub fn get(name: &str) -> Profile {
    let name = if name.is_empty() { DEFAULT } else { name };
    let v = read_json(&profiles_dir().join(format!("{name}.json"))).unwrap_or(Value::Null);
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (projects, bots) = if name == DEFAULT {
        ("~/projects".to_string(), "~/bots".to_string())
    } else {
        (format!("~/profiles/{name}/projects"), format!("~/profiles/{name}/bots"))
    };
    let or = |x: String, d: String| if x.is_empty() { d } else { x };
    Profile {
        name: name.to_string(),
        color: or(s("color"), "accent".into()),
        projects: or(s("projects"), projects),
        bots: or(s("bots"), bots),
        git_name: s("git_name"),
        git_email: s("git_email"),
        ssh_key: s("ssh_key"),
    }
}

pub fn exists(name: &str) -> bool {
    name == DEFAULT || profiles_dir().join(format!("{name}.json")).is_file()
}

/// Все профили: deellay первым, остальные по имени.
pub fn all() -> Vec<Profile> {
    let mut names: Vec<String> = fs::read_dir(profiles_dir()).into_iter().flatten().flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension()?.to_str()? == "json").then(|| p.file_stem()?.to_str().map(str::to_string)).flatten()
        })
        .filter(|n| n != DEFAULT)
        .collect();
    names.sort();
    std::iter::once(DEFAULT.to_string()).chain(names).map(|n| get(&n)).collect()
}

/// Записать профиль (поля, которых эта версия не знает, сохраняются) и его gitconfig.
pub fn save(p: &Profile) -> Result<(), String> {
    fs::create_dir_all(profiles_dir()).map_err(|e| e.to_string())?;
    let path = profiles_dir().join(format!("{}.json", p.name));
    let mut v = read_json(&path).filter(Value::is_object).unwrap_or_else(|| json!({}));
    for (k, x) in [("name", &p.name), ("color", &p.color), ("projects", &p.projects), ("bots", &p.bots),
                   ("git_name", &p.git_name), ("git_email", &p.git_email), ("ssh_key", &p.ssh_key)] {
        v[k] = json!(x);
    }
    fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").map_err(|e| e.to_string())?;
    write_git(p)
}

// ---------- git профиля ----------

fn git_conf(name: &str) -> PathBuf {
    profiles_dir().join(format!("{name}.git.conf"))
}

/// GIT_CONFIG_GLOBAL для агентов профиля (None — у профиля нет своего git, всё как обычно).
pub fn gitconfig(name: &str) -> Option<PathBuf> {
    let p = profiles_dir().join(format!("{name}.gitconfig"));
    p.is_file().then_some(p)
}

fn git_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Два файла: <имя>.git.conf — только своё (имя, почта, ключ); <имя>.gitconfig — общий ~/.gitconfig и
/// поверх него своё. Общий подключается первым, поэтому профиль побеждает. Нельзя подключать
/// .gitconfig профиля из includeIf в ~/.gitconfig — он сам включает ~/.gitconfig (бесконечный круг),
/// поэтому includeIf указывает на .git.conf.
/// И ещё: includeIf в ~/.gitconfig — для обычных терминалов (папка проектов профиля).
fn write_git(p: &Profile) -> Result<(), String> {
    if p.git_name.is_empty() && p.git_email.is_empty() && p.ssh_key.is_empty() {
        return Ok(()); // git профиля не настроен — ничего не пишем
    }
    let mut own = String::from("# nest: git профиля — не правь руками, меняй: nest profile set\n");
    if !p.git_name.is_empty() || !p.git_email.is_empty() {
        own.push_str("[user]\n");
        if !p.git_name.is_empty() { own.push_str(&format!("\tname = {}\n", git_quote(&p.git_name))); }
        if !p.git_email.is_empty() { own.push_str(&format!("\temail = {}\n", git_quote(&p.git_email))); }
    }
    if !p.ssh_key.is_empty() {
        let key = expand(&p.ssh_key).to_string_lossy().into_owned();
        // IdentitiesOnly — только ключ профиля, а не все из ssh-agent (иначе GitLab узнает по первому)
        own.push_str(&format!("[core]\n\tsshCommand = {}\n",
            git_quote(&format!("ssh -i '{}' -o IdentitiesOnly=yes", key.replace('\'', "")))));
    }
    fs::write(git_conf(&p.name), own).map_err(|e| e.to_string())?;
    let global = format!("# nest: GIT_CONFIG_GLOBAL агентов профиля «{}»\n[include]\n\tpath = {}\n[include]\n\tpath = {}\n",
        p.name, git_quote(&home().join(".gitconfig").to_string_lossy()), git_quote(&git_conf(&p.name).to_string_lossy()));
    fs::write(profiles_dir().join(format!("{}.gitconfig", p.name)), global).map_err(|e| e.to_string())?;
    // обычные терминалы: репозитории в папке проектов профиля (и их worktree — их .git/worktrees
    // лежит там же). git config --file сам заменит старую запись, если путь не менялся.
    let dir = expand(&p.projects).to_string_lossy().trim_end_matches('/').to_string();
    let out = std::process::Command::new("git")
        .args(["config", "--file"]).arg(home().join(".gitconfig"))
        .arg(format!("includeIf.gitdir:{dir}/.path")).arg(git_conf(&p.name))
        .output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("~/.gitconfig: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

// ---------- аккаунты ----------

fn builtin() -> Vec<Account> {
    vec![
        Account { name: "claude".into(), agent: "claude".into(), profile: DEFAULT.into(), dir: None },
        Account { name: "codex".into(), agent: "codex".into(), profile: DEFAULT.into(), dir: None },
    ]
}

pub fn accounts() -> Vec<Account> {
    let mut out = builtin();
    let mut more: Vec<Account> = fs::read_dir(accounts_dir()).into_iter().flatten().flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension()?.to_str()? == "json").then_some(())?;
            let v = read_json(&p)?;
            let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let name = s("name");
            if name.is_empty() || out_builtin(&name) { return None; }
            Some(Account { dir: Some(accounts_dir().join(&name)), agent: s("agent"), profile: s("profile"), name })
        })
        .collect();
    more.sort_by(|a, b| a.name.cmp(&b.name));
    out.extend(more);
    out
}

fn out_builtin(name: &str) -> bool {
    name == "claude" || name == "codex"
}

pub fn account(name: &str) -> Option<Account> {
    accounts().into_iter().find(|a| a.name == name)
}

/// Аккаунты профиля для этого агента.
pub fn of(profile: &str, kind: &Kind) -> Vec<Account> {
    let key = kind.key();
    accounts().into_iter().filter(|a| a.profile == profile && a.agent == key).collect()
}

/// Аккаунт для агента профиля: названный (должен быть этого профиля и агента), иначе — тот же, что у
/// вызвавшего агента (NEST_ACCOUNT: воркер бота работает от его аккаунта), иначе первый у профиля.
/// Своя команда — без аккаунта (Ok(None)).
pub fn pick(profile: &str, kind: &Kind, wanted: &str) -> Result<Option<Account>, String> {
    if !kind.has_hooks() {
        return Ok(None);
    }
    let list = of(profile, kind);
    if !wanted.is_empty() {
        return list.into_iter().find(|a| a.name == wanted).map(Some)
            .ok_or(format!("у профиля «{profile}» нет аккаунта {} «{wanted}»", kind.title()));
    }
    let inherited = std::env::var("NEST_ACCOUNT").unwrap_or_default();
    if let Some(a) = list.iter().find(|a| a.name == inherited) {
        return Ok(Some(a.clone()));
    }
    list.into_iter().next().map(Some)
        .ok_or(format!("у профиля «{profile}» нет аккаунта {} — nest account add <имя> --profile {profile}{}",
            kind.title(), if matches!(kind, Kind::Codex) { " --agent codex" } else { "" }))
}

/// Аккаунт по умолчанию для старых записей (без поля account).
pub fn default_for(kind: &str) -> &'static str {
    if kind == "codex" { "codex" } else { "claude" }
}

impl Account {
    /// Папка конфигурации агента.
    pub fn config_dir(&self) -> PathBuf {
        match &self.dir {
            Some(d) => d.clone(),
            None if self.agent == "codex" => home().join(".codex"),
            None => home().join(".claude"),
        }
    }
    /// Файл Claude с доверием папкам: ~/.claude.json, а при CLAUDE_CONFIG_DIR — внутри неё
    /// (проверено на claude 2.1.332).
    pub fn claude_json(&self) -> PathBuf {
        match &self.dir {
            Some(d) => d.join(".claude.json"),
            None => home().join(".claude.json"),
        }
    }
    /// Переменные, которые направляют агента в папку аккаунта (стандартному — никаких).
    pub fn env(&self) -> Vec<(String, String)> {
        let Some(d) = &self.dir else { return vec![] };
        let var = if self.agent == "codex" { "CODEX_HOME" } else { "CLAUDE_CONFIG_DIR" };
        vec![(var.into(), d.to_string_lossy().into_owned())]
    }
}

/// Окружение агента: папка аккаунта, git профиля, имена профиля и аккаунта (по ним `nest new` из
/// агента сразу берёт его профиль и аккаунт).
pub fn env(profile: &str, account: Option<&Account>) -> Vec<(String, String)> {
    let mut out = vec![("NEST_PROFILE".to_string(), profile.to_string())];
    if let Some(a) = account {
        out.extend(a.env());
        out.push(("NEST_ACCOUNT".into(), a.name.clone()));
    }
    if let Some(g) = gitconfig(profile) {
        out.push(("GIT_CONFIG_GLOBAL".into(), g.to_string_lossy().into_owned()));
    }
    out
}

/// Профиль по умолчанию для команд CLI: из окружения агента, иначе deellay.
pub fn current() -> String {
    std::env::var("NEST_PROFILE").ok().filter(|p| exists(p)).unwrap_or_else(|| DEFAULT.into())
}

/// Новый аккаунт: папка 700 и описание. Логин — потом, владелец сам.
pub fn add_account(name: &str, kind: &Kind, profile: &str) -> Result<Account, String> {
    use std::os::unix::fs::PermissionsExt;
    if !crate::ws::valid_name(name) {
        return Err("имя аккаунта: буквы, цифры, «-» и «_»".into());
    }
    if account(name).is_some() {
        return Err(format!("аккаунт «{name}» уже есть"));
    }
    if !kind.has_hooks() {
        return Err("аккаунт — только для claude или codex".into());
    }
    if !exists(profile) {
        return Err(format!("нет профиля «{profile}» (nest profile new {profile})"));
    }
    let dir = accounts_dir().join(name);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // в папке токены входа — только владельцу
    for d in [accounts_dir(), dir.clone()] {
        let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
    }
    let v = json!({ "name": name, "agent": kind.key(), "profile": profile });
    fs::write(accounts_dir().join(format!("{name}.json")), v.to_string() + "\n").map_err(|e| e.to_string())?;
    Ok(Account { name: name.into(), agent: kind.key(), profile: profile.into(), dir: Some(dir) })
}
