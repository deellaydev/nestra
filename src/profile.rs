// Профили и аккаунты.
// ПРОФИЛЬ — свои боты, проекты, пространства и свой git (имя, почта, SSH-ключ). Все профили работают
//   одновременно; в экране nest переключается только вид.
//   ~/.local/share/nest/profiles/<имя>.json        {name, color, projects, bots, git_name, git_email, ssh_key, ssh_config}
//   ~/.local/share/nest/profiles/<имя>/bin/        ssh, scp, sftp с -F <ssh_config> — впереди PATH агентов профиля
//   ~/.local/share/nest/profiles/<имя>/glab/       GLAB_CONFIG_DIR агентов профиля (700; вход — владелец)
//   ~/.local/share/nest/profiles/<имя>/docker/     DOCKER_CONFIG агентов профиля; сам Docker — свой демон (docker.rs)
//   ~/.local/share/nest/profiles/<имя>.git.conf    [user] и core.sshCommand профиля (для includeIf)
//   ~/.local/share/nest/profiles/<имя>.gitconfig   GIT_CONFIG_GLOBAL агентов: общий ~/.gitconfig + .git.conf
// АККАУНТ — отдельная папка конфигурации агента (логин, настройки, история, доверие папкам):
//   Claude — CLAUDE_CONFIG_DIR, Codex — CODEX_HOME. Папка ~/.local/share/nest/accounts/<имя>/ (700),
//   описание рядом — <имя>.json {name, agent, profile[, dir]}; dir — папка перенесена (`nest migrate`: дом агента).
// Профиль «deellay» и аккаунты «claude» (~/.claude, ~/.claude.json) и «codex» (~/.codex) есть всегда
// и без файлов — это прежнее устройство системы, ему ничего переносить не нужно.
use crate::util::NAME;
use crate::agents::Kind;
use crate::util::{data_dir, expand, home};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

pub const DEFAULT: &str = "deellay";
/// Папки ботов и досок основного профиля по умолчанию: у nestra свои — ~/bots и ~/boards на DelyOS заняты nest.
pub const DEFAULT_BOTS: &str = if cfg!(feature = "delyos") { "~/bots" } else { "~/nestra/bots" };
pub const DEFAULT_BOARDS: &str = if cfg!(feature = "delyos") { "~/boards" } else { "~/nestra/boards" };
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
    pub ssh_config: String, // путь к ssh config профиля; пусто — <папка профиля>/.ssh/config, если есть (кроме deellay)
    pub remotes: Vec<String>, // куда можно пушить: шаблоны «gitlab.com:deellaydev/*»; пусто — куда угодно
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
        ("~/projects".to_string(), DEFAULT_BOTS.to_string())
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
        ssh_config: s("ssh_config"),
        remotes: match v.get("remotes") {
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
            Some(Value::String(x)) => parse_remotes(x),
            _ => vec![],
        },
    }
}

/// Поле профиля, которого нет в Profile (docker_mem …): save() их сохраняет. Нет — пусто.
pub fn field(name: &str, key: &str) -> String {
    read_json(&profiles_dir().join(format!("{name}.json")))
        .and_then(|v| v.get(key).and_then(Value::as_str).map(str::to_string)).unwrap_or_default()
}

/// Записать такое поле (пусто — убрать). Файла профиля нет (deellay без настроек) — создаётся.
pub fn set_field(name: &str, key: &str, val: &str) -> Result<(), String> {
    fs::create_dir_all(profiles_dir()).map_err(|e| e.to_string())?;
    let path = profiles_dir().join(format!("{name}.json"));
    let mut v = read_json(&path).filter(Value::is_object).unwrap_or_else(|| json!({ "name": name }));
    if val.is_empty() { v.as_object_mut().unwrap().remove(key); } else { v[key] = json!(val); }
    fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").map_err(|e| e.to_string())
}

/// Агенты профиля — пользователем ag-<имя> (iso.rs): в файле профиля "isolated": true (ставит `nest migrate`).
pub fn isolated(name: &str) -> bool {
    read_json(&profiles_dir().join(format!("{name}.json"))).and_then(|v| v.get("isolated")?.as_bool()).unwrap_or(false)
}

/// Дом данных изолированного профиля (поле agent_dir, его пишет `nest migrate`; нет — дом ag-<имя>).
/// Там же `.nest/`: аккаунты, общая история, glab и gitconfig агентов. Не изолирован — None.
pub fn agent_dir(name: &str) -> Option<PathBuf> {
    if !isolated(name) { return None; }
    let f = field(name, "agent_dir");
    if !f.is_empty() { return Some(PathBuf::from(f)); }
    crate::iso::user(&format!("ag-{name}")).map(|u| u.home)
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
                   ("git_name", &p.git_name), ("git_email", &p.git_email), ("ssh_key", &p.ssh_key), ("ssh_config", &p.ssh_config)] {
        v[k] = json!(x);
    }
    v["remotes"] = json!(p.remotes);
    fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").map_err(|e| e.to_string())?;
    write_git(p)
}

/// Имя профиля: строчные латинские буквы, цифры и «-» (идёт в имена файлов и в includeIf).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 32
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Цвет нового профиля — следующий по кругу.
pub fn next_color() -> String {
    COLORS[all().len() % COLORS.len()].into()
}

/// Сколько у профиля пространств и ботов (по реестру nest).
pub fn usage(name: &str) -> (usize, usize) {
    let ws: Vec<_> = crate::reg::all().into_iter().filter(|w| w.profile_name() == name).collect();
    let bots = ws.iter().filter(|w| w.bot).count();
    (ws.len() - bots, bots)
}

/// Создать (create) или поменять профиль — общее для `nest profile new|set` и экрана профилей.
/// Проверяет поля, создаёт папки проектов и ботов, пишет профиль и его git.
/// Ok — предупреждения (например, SSH-ключа пока нет), Err — ничего не записано.
pub fn store(p: &Profile, create: bool) -> Result<Vec<String>, String> {
    if create {
        if !valid_name(&p.name) {
            return Err("имя профиля: строчные латинские буквы, цифры и «-» (до 32)".into());
        }
        if exists(&p.name) {
            return Err(format!("профиль «{}» уже есть", p.name));
        }
    } else if !exists(&p.name) {
        return Err(format!("нет профиля «{}»", p.name));
    }
    if p.color.is_empty() || !p.color.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!("цвет — ключ темы ({})", COLORS.join(", ")));
    }
    for (what, d) in [("проектов", &p.projects), ("ботов", &p.bots)] {
        if !(d.starts_with('/') || d.starts_with('~')) {
            return Err(format!("папка {what}: полный путь или ~/… («{d}»)"));
        }
    }
    if !p.ssh_config.is_empty() && !(p.ssh_config.starts_with('/') || p.ssh_config.starts_with('~')) {
        return Err(format!("ssh config: полный путь или ~/… («{}»)", p.ssh_config));
    }
    for r in &p.remotes {
        if r.chars().any(|c| c.is_whitespace() || c == '"' || c == '\\' || c == '\n') {
            return Err(format!("адрес репозитория без пробелов и кавычек: «{r}»"));
        }
    }
    if !p.git_email.is_empty() && !p.git_email.contains('@') {
        return Err(format!("почта git без «@»: {}", p.git_email));
    }
    let mut warn = Vec::new();
    if !p.remotes.is_empty() && hooks_dir().is_none() {
        warn.push("хук pre-push не установлен (/usr/share/delyos/git-hooks — его ставит install.sh): ограничение заработает после него".into());
    }
    if !p.ssh_key.is_empty() && !expand(&p.ssh_key).is_file() {
        warn.push(format!("ключа {} пока нет — создай сам: ssh-keygen -t ed25519 -f {}", p.ssh_key, p.ssh_key));
    }
    if !p.ssh_config.is_empty() && !expand(&p.ssh_config).is_file() {
        warn.push(format!("файла {} пока нет — ssh профиля заработает, когда он появится", p.ssh_config));
    }
    for d in [&p.projects, &p.bots] {
        fs::create_dir_all(expand(d)).map_err(|e| format!("{}: {e}", expand(d).display()))?;
    }
    // папка проектов поменялась — старый includeIf в ~/.gitconfig больше не нужен
    let old = get(&p.name);
    if !create && old.projects != p.projects {
        unset_include(&old.projects);
    }
    save(p)?;
    if create {
        // свой rootless Docker профиля: сокет слушает systemd, dockerd — по первому обращению
        #[cfg(feature = "delyos")]
        if let Err(e) = crate::docker::enable(&p.name) { warn.push(e); }
    }
    Ok(warn)
}

/// Пользователь Linux агентов профиля — ag-<имя> (изоляция, этап 1: только создаётся, агенты пока под владельцем).
/// Создаёт root: `sudo delyos-agent-user add <имя>` (install.sh — для всех профилей).
pub fn agent_user_cmd(name: &str) -> String {
    format!("sudo delyos-agent-user add {name}")
}

pub fn agent_user_exists(name: &str) -> bool {
    let pre = format!("ag-{name}:");
    fs::read_to_string("/etc/passwd").is_ok_and(|t| t.lines().any(|l| l.starts_with(&pre)))
}

/// После создания профиля: нет ag-<имя> — спросить пароль sudo (только в терминале). Не вышло — команда для владельца.
pub fn ensure_agent_user(name: &str) {
    use std::io::IsTerminal;
    if agent_user_exists(name) { return; }
    let ok = std::io::stdin().is_terminal() && {
        println!("пользователь агентов ag-{name}: {} (пароль sudo)", agent_user_cmd(name));
        std::process::Command::new("sudo").args(["delyos-agent-user", "add", name]).status().is_ok_and(|s| s.success())
    };
    if !ok { println!("пользователя агентов ag-{name} нет — создай: {}", agent_user_cmd(name)); }
}

/// Удалить профиль — только пустой (без пространств и ботов), deellay — никогда.
/// Убираются файлы профиля в ~/.local/share/nest/profiles, его includeIf и описания его аккаунтов;
/// папки проектов, ботов и аккаунтов (с входом) остаются на диске — `nest account add` с тем же
/// именем подхватит папку аккаунта снова. Ok — что сделано.
pub fn remove(name: &str) -> Result<String, String> {
    if name == DEFAULT {
        return Err(format!("профиль {DEFAULT} удалить нельзя"));
    }
    if !exists(name) {
        return Err(format!("нет профиля «{name}»"));
    }
    let (ws, bots) = usage(name);
    if ws + bots > 0 {
        return Err(format!("у «{name}» есть пространства ({ws}) и боты ({bots}) — сначала удали их (x → d)"));
    }
    let p = get(name);
    #[cfg(feature = "delyos")]
    let docker = crate::docker::disable(name); // данные остаются
    #[cfg(not(feature = "delyos"))]
    let docker = String::new(); // Docker профилей — только в DelyOS
    unset_include(&p.projects);
    for f in [format!("{name}.json"), format!("{name}.git.conf"), format!("{name}.gitconfig")] {
        let _ = fs::remove_file(profiles_dir().join(f));
    }
    let _ = fs::remove_dir_all(ssh_bin(name)); // обёртки ssh; общая история профиля остаётся
    let accs: Vec<String> = accounts().into_iter().filter(|a| a.profile == name && a.dir.is_some()).map(|a| a.name).collect();
    for a in &accs {
        let _ = fs::remove_file(accounts_dir().join(format!("{a}.json")));
    }
    let msg = if accs.is_empty() { format!("профиль «{name}» удалён (папки остались)") }
              else { format!("профиль «{name}» удалён; аккаунты {} отвязаны (их папки с входом остались)", accs.join(", ")) };
    Ok(if docker.is_empty() { msg } else { format!("{msg}\n{docker}") })
}

/// Убрать includeIf папки проектов из ~/.gitconfig (нет записи — ничего).
pub fn unset_include(projects: &str) {
    let dir = expand(projects).to_string_lossy().trim_end_matches('/').to_string();
    let _ = std::process::Command::new("git")
        .args(["config", "--file"]).arg(home().join(".gitconfig"))
        .args(["--unset-all"]).arg(format!("includeIf.gitdir:{dir}/.path"))
        .output();
}

// ---------- git профиля ----------

fn git_conf(name: &str) -> PathBuf {
    profiles_dir().join(format!("{name}.git.conf"))
}

/// GIT_CONFIG_GLOBAL для агентов профиля (None — у профиля нет своего git, всё как обычно).
pub fn gitconfig(name: &str) -> Option<PathBuf> {
    let p = match agent_dir(name) {
        Some(a) => a.join(".nest/gitconfig"), // изолирован: агент дом владельца не читает
        None => profiles_dir().join(format!("{name}.gitconfig")),
    };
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
    write_ssh_bin(p)?;
    let ssh_cmd = ssh_command(p);
    if p.git_name.is_empty() && p.git_email.is_empty() && ssh_cmd.is_none() && p.remotes.is_empty() {
        // git профиля не настроен (или его очистили) — своих файлов нет, всё как обычно
        for f in [git_conf(&p.name), profiles_dir().join(format!("{}.gitconfig", p.name))] {
            if f.is_file() { let _ = fs::remove_file(f); }
        }
        if let Some(a) = agent_dir(&p.name) { let _ = crate::iso::remove(&a.join(".nest/gitconfig")); }
        unset_include(&p.projects); // нет записи — git ничего не меняет
        return Ok(());
    }
    let mut own = format!("# {NAME}: git профиля — не правь руками, меняй: {NAME} profile set\n");
    if !p.git_name.is_empty() || !p.git_email.is_empty() {
        own.push_str("[user]\n");
        if !p.git_name.is_empty() { own.push_str(&format!("\tname = {}\n", git_quote(&p.git_name))); }
        if !p.git_email.is_empty() { own.push_str(&format!("\temail = {}\n", git_quote(&p.git_email))); }
    }
    if ssh_cmd.is_some() || !p.remotes.is_empty() {
        own.push_str("[core]\n");
    }
    if let Some(c) = &ssh_cmd {
        own.push_str(&format!("\tsshCommand = {}\n", git_quote(c)));
    }
    if !p.remotes.is_empty() {
        // не пушить в чужие репозитории: общий pre-push сверяет адрес с nest.allowedRemote.
        // Свой core.hooksPath в .git/config репозитория (husky и т.п.) важнее — тогда проверки нет.
        let dir = hooks_dir().unwrap_or_else(|| PathBuf::from(HOOKS_DIRS[HOOKS_DIRS.len() - 1]));
        own.push_str(&format!("\thooksPath = {}\n", git_quote(&dir.to_string_lossy())));
        own.push_str(&format!("[nest]\n\tprofile = {}\n", git_quote(&p.name)));
        for r in &p.remotes {
            own.push_str(&format!("\tallowedRemote = {}\n", git_quote(r)));
        }
    }
    fs::write(git_conf(&p.name), &own).map_err(|e| e.to_string())?;
    if let Some(a) = agent_dir(&p.name) {
        // изолирован: GIT_CONFIG_GLOBAL агента — только своё (~/.gitconfig владельца ему не прочитать, а
        // include недоступного файла git считает ошибкой); пишет сам агент
        let f = a.join(".nest/gitconfig");
        if crate::iso::read(&f).ok().as_deref() != Some(own.as_str()) {
            crate::iso::mkdir(&a.join(".nest")).and_then(|_| crate::iso::write(&f, &own)).map_err(|e| format!("{}: {e}", f.display()))?;
        }
    }
    let global = format!("# {NAME}: GIT_CONFIG_GLOBAL агентов профиля «{}»\n[include]\n\tpath = {}\n[include]\n\tpath = {}\n",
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

/// Пересобрать git профиля по его файлу (сам файл профиля не переписывается) — после `nest migrate --undo`.
pub fn sync_git(name: &str) -> Result<(), String> {
    write_git(&get(name))
}

// ---------- ssh профиля ----------

/// Путь без одинарных кавычек — для '…' в командах sh.
fn sq(p: &std::path::Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', ""))
}

/// ssh config профиля: поле ssh_config, а если оно пустое — <папка профиля>/.ssh/config, если файл есть.
/// Папка профиля — родитель папок проектов и ботов, или ~/profiles/<имя>. У deellay — только явно заданный
/// (его ssh — обычный ~/.ssh, не меняем).
pub fn ssh_config(p: &Profile) -> Option<PathBuf> {
    if !p.ssh_config.is_empty() {
        let c = expand(&p.ssh_config);
        return c.is_file().then_some(c);
    }
    if p.name == DEFAULT {
        return None;
    }
    let mut dirs: Vec<PathBuf> = [&p.projects, &p.bots].iter()
        .filter_map(|d| expand(d).parent().map(PathBuf::from))
        .filter(|d| d != &home() && d.parent().is_some())
        .collect();
    dirs.push(home().join("profiles").join(&p.name));
    dirs.into_iter().map(|d| d.join(".ssh/config")).find(|c| c.is_file())
}

/// core.sshCommand профиля: -F <config> и/или -i <ключ> (IdentitiesOnly — только ключ профиля, а не все
/// из ssh-agent: иначе GitLab узнает по первому). None — ssh у git обычный.
fn ssh_command(p: &Profile) -> Option<String> {
    let mut c = String::from("ssh");
    if let Some(cfg) = ssh_config(p) {
        c.push_str(&format!(" -F {}", sq(&cfg)));
    }
    if !p.ssh_key.is_empty() {
        c.push_str(&format!(" -i {} -o IdentitiesOnly=yes", sq(&expand(&p.ssh_key))));
    }
    (c != "ssh").then_some(c)
}

/// Папка обёрток ssh, scp, sftp профиля (впереди PATH его агентов).
fn ssh_bin(name: &str) -> PathBuf {
    profiles_dir().join(name).join("bin")
}

const SSH_TOOLS: [&str; 3] = ["ssh", "scp", "sftp"];

/// Обёртки: `exec /usr/bin/ssh -F <config> "$@"` (scp и sftp так же — они сами зовут ssh с этим -F).
/// Нет config — обёрток нет. Пишет только изменившееся.
fn write_ssh_bin(p: &Profile) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let bin = ssh_bin(&p.name);
    // изолирован: обёртки в доме владельца агенту не видны — ssh агента читает свой ~/.ssh/config (туда и
    // переносится .ssh профиля), git — sshCommand с -F
    let Some(cfg) = ssh_config(p).filter(|_| !isolated(&p.name)) else {
        if bin.is_dir() {
            for t in SSH_TOOLS { let _ = fs::remove_file(bin.join(t)); }
            let _ = fs::remove_dir(&bin);
        }
        return Ok(());
    };
    fs::create_dir_all(&bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    for t in SSH_TOOLS {
        let f = bin.join(t);
        let text = format!("#!/bin/sh\n# {NAME}: {t} профиля «{}» — не правь руками, меняй: {NAME} profile set {} --ssh-config …\nexec /usr/bin/{t} -F {} \"$@\"\n",
            p.name, p.name, sq(&cfg));
        if fs::read_to_string(&f).ok().as_deref() != Some(text.as_str()) {
            fs::write(&f, &text).map_err(|e| format!("{}: {e}", f.display()))?;
        }
        fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Перед запуском агента: ssh config могли положить или убрать после `nest profile set` — тогда
/// переписать обёртки и git профиля. Ничего не изменилось — ничего не пишет.
fn sync_ssh(p: &Profile) {
    let cfg = ssh_config(p);
    let has_bin = ssh_bin(&p.name).join("ssh").is_file();
    let want = ssh_command(p);
    let conf = fs::read_to_string(git_conf(&p.name)).unwrap_or_default();
    let in_git = conf.lines().find_map(|l| l.trim().strip_prefix("sshCommand = ").map(str::to_string));
    if (cfg.is_some() && !isolated(&p.name)) != has_bin || in_git != want.as_deref().map(git_quote) {
        let _ = write_git(p);
    }
}

/// PATH агента: обёртки ssh профиля впереди, обёртки других профилей (агента запустил агент другого
/// профиля) — убраны. None — PATH как есть.
fn agent_path(p: &Profile) -> Option<String> {
    let cur = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
    let base = profiles_dir();
    let theirs = |d: &str| { let d = std::path::Path::new(d); d.starts_with(&base) && d.ends_with("bin") };
    let mut parts: Vec<String> = cur.split(':').filter(|d| !d.is_empty() && !theirs(d)).map(str::to_string).collect();
    let bin = ssh_bin(&p.name);
    if bin.join("ssh").is_file() && !isolated(&p.name) {
        parts.insert(0, bin.to_string_lossy().into_owned());
    }
    let path = parts.join(":");
    (path != cur).then_some(path)
}

// ---------- glab профиля ----------

/// Папка конфигурации glab профиля (там его токен; сами не читаем). У deellay — обычная glab.
pub fn glab_dir(name: &str) -> PathBuf {
    match agent_dir(name) {
        Some(a) => a.join(".nest/glab"), // изолирован: токен — у агента (вход — тоже от его имени)
        None => profiles_dir().join(name).join("glab"),
    }
}

/// Создать папку glab профиля (700). Зовут для всех, кроме неизолированного deellay (у него ~/.config/glab-cli).
pub fn ensure_glab(name: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let d = glab_dir(name);
    if crate::iso::owner_of(&d).is_some() {
        if !d.is_dir() { crate::iso::sh(&d, "mkdir -p -m 700 -- \"$1\"", &[&d], None).map_err(|e| format!("{}: {e}", d.display()))?; }
        return Ok(d);
    }
    fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    Ok(d)
}

/// GLAB_CONFIG_DIR агента: своя папка у профиля; у deellay — ничего, но если nest запущен из агента
/// другого профиля (переменная унаследована) — обратно на обычную ~/.config/glab-cli.
fn glab_env(p: &Profile) -> Option<String> {
    if p.name != DEFAULT || isolated(&p.name) {
        return ensure_glab(&p.name).ok().map(|d| d.to_string_lossy().into_owned());
    }
    let inherited = std::env::var("GLAB_CONFIG_DIR").ok()?;
    std::path::Path::new(&inherited).starts_with(profiles_dir()).then(|| {
        std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".config"))
            .join("glab-cli").to_string_lossy().into_owned()
    })
}

/// Хост GitLab профиля для входа glab: из первого шаблона «пуш только в» (gitlab.example.com:группа/* → хост).
pub fn glab_host(p: &Profile) -> Option<String> {
    let r = p.remotes.first()?;
    let r = r.split("://").last().unwrap_or(r);
    let r = r.rsplit('@').next().unwrap_or(r);
    let host = r.split([':', '/']).next().unwrap_or("").to_string();
    (!host.is_empty() && !host.contains('*')).then_some(host)
}

/// Список разрешённых репозиториев из строки: через запятую или пробел.
pub fn parse_remotes(s: &str) -> Vec<String> {
    s.split([',', ' ', '\n']).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

/// Где лежат общие хуки git (pre-push): $DELYOS_DATA (проверка из репозитория), потом установленные.
const HOOKS_DIRS: [&str; 1] = ["/usr/share/delyos/git-hooks"];
pub fn hooks_dir() -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = Vec::new();
    if let Ok(d) = std::env::var("DELYOS_DATA") {
        c.push(PathBuf::from(&d).join("git-hooks"));
        c.push(PathBuf::from(&d).join("files/git-hooks"));
    }
    c.push(home().join(".local/share/delyos/git-hooks"));
    c.extend(HOOKS_DIRS.iter().map(PathBuf::from));
    c.into_iter().find(|d| d.join("pre-push").is_file())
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
            // "dir" — папка перенесена (`nest migrate`: дом агента), иначе рядом с описанием
            let dir = Some(v.get("dir").and_then(Value::as_str).map(PathBuf::from).unwrap_or_else(|| accounts_dir().join(&name)));
            Some(Account { dir, agent: s("agent"), profile: s("profile"), name })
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
        .ok_or(format!("у профиля «{profile}» нет аккаунта {} — {NAME} account add <имя> --profile {profile}{}",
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
            None if self.agent == "codex" => self.std_home().join(".codex"),
            None => self.std_home().join(".claude"),
        }
    }
    /// Дом стандартного аккаунта (без dir): дом владельца, а после переноса профиля к ag-<п> — дом агента
    /// (у владельца там тогда свои ~/.claude, ~/.codex — не агентские, ссылок нет: аудит 5 декабря, В3).
    fn std_home(&self) -> PathBuf {
        agent_dir(&self.profile).unwrap_or_else(home)
    }
    /// Файл Claude с доверием папкам: ~/.claude.json, а при CLAUDE_CONFIG_DIR — внутри неё
    /// (проверено на claude 2.1.332).
    pub fn claude_json(&self) -> PathBuf {
        match &self.dir {
            Some(d) => d.join(".claude.json"),
            None => self.std_home().join(".claude.json"),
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
    // папка аккаунта в доме агента (после переноса) — читают и пишут туда от его имени (iso::read/write)
    if let Some(a) = account {
        let _ = crate::rules::sync(a, false); // правила поправили руками — агент получит свежие
        let _ = crate::skills::sync(a, false); // общие скиллы — ссылками (плагины — nest setup / nest plugins)
        let _ = crate::mcpsync::sync(a, false); // общие MCP (ничего не читает, если их нет и не было)
        crate::settings::sync_if_stale(a); // общие настройки Claude — только если фрагмент новее
    }
    if let Some(a) = account {
        out.extend(a.env());
        out.push(("NEST_ACCOUNT".into(), a.name.clone()));
    }
    let p = get(profile);
    if exists(&p.name) && (p.name != DEFAULT || !p.ssh_config.is_empty()) {
        sync_ssh(&p);
    }
    if let Some(g) = gitconfig(profile) {
        out.push(("GIT_CONFIG_GLOBAL".into(), g.to_string_lossy().into_owned()));
    }
    if let Some(path) = agent_path(&p) {
        out.push(("PATH".into(), path));
    }
    if let Some(g) = glab_env(&p) {
        out.push(("GLAB_CONFIG_DIR".into(), g));
    }
    #[cfg(feature = "delyos")]
    out.extend(crate::docker::env(&p.name)); // DOCKER_HOST, DOCKER_CONFIG профиля
    // каталог доступов: свежая копия агентам (с секретами — не раздаётся, владельцу — «Нужно тебе»)
    if crate::access::file(&p.name).is_file() {
        let _ = crate::access::sync(&p.name);
        out.push(("NEST_ACCESS".into(), crate::access::target(&p.name).to_string_lossy().into_owned()));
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
    check_account(name, kind, profile)?;
    fs::create_dir_all(accounts_dir()).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(accounts_dir(), fs::Permissions::from_mode(0o700));
    let mut v = json!({ "name": name, "agent": kind.key(), "profile": profile });
    let dir = match agent_dir(profile) {
        // изолированный профиль: папка — у агента (вход — тоже от его имени, nest account login)
        Some(a) => {
            let d = a.join(".nest/accounts").join(name);
            crate::iso::mkdir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
            v["dir"] = json!(d.to_string_lossy());
            d
        }
        None => {
            let d = accounts_dir().join(name);
            fs::create_dir_all(&d).map_err(|e| e.to_string())?;
            let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700)); // в папке токены входа — только владельцу
            d
        }
    };
    fs::write(accounts_dir().join(format!("{name}.json")), v.to_string() + "\n").map_err(|e| e.to_string())?;
    Ok(Account { name: name.into(), agent: kind.key(), profile: profile.into(), dir: Some(dir) })
}

/// Можно ли завести такой аккаунт (проверка до того, как что-то создано — и для экрана профилей).
pub fn check_account(name: &str, kind: &Kind, profile: &str) -> Result<(), String> {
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
        return Err(format!("нет профиля «{profile}» ({NAME} profile new {profile})"));
    }
    Ok(())
}

// ---------- общая история профиля ----------
// У всех аккаунтов Claude одного профиля — одни разговоры, у всех Codex — тоже: разговор, начатый
// на одном аккаунте, продолжается (--resume / codex resume) на другом. Вход, лимиты, настройки и
// доверие папкам — у каждого аккаунта свои. Делается ссылками: <папка аккаунта>/<что> → общая папка.
//   профиль deellay: общая — у стандартных аккаунтов (~/.claude/<что>, ~/.codex/<что>);
//   другие профили: ~/.local/share/nest/profiles/<профиль>/claude-history/<что> и …/codex-history/<что>.
// Что общее — всё, что Claude/Codex находят по id разговора:
//   Claude: projects (разговоры), file-history (точки отката /rewind), todos, plans, tasks, session-env;
//   Codex:  sessions, archived_sessions (его sqlite-индексы не трогаем — resume ищет и по файлам).
const CLAUDE_SHARED: [&str; 6] = ["projects", "file-history", "todos", "plans", "tasks", "session-env"];
const CODEX_SHARED: [&str; 2] = ["sessions", "archived_sessions"];

/// Общая папка истории профиля для агента.
pub fn history_base(profile: &str, agent: &str) -> PathBuf {
    if let Some(a) = agent_dir(profile) {
        // изолирован: у агента (у deellay — его ~/.claude, ~/.codex)
        return match (profile == DEFAULT, agent == "codex") {
            (true, true) => a.join(".codex"),
            (true, false) => a.join(".claude"),
            (false, true) => a.join(".nest/codex-history"),
            (false, false) => a.join(".nest/claude-history"),
        };
    }
    match (profile == DEFAULT, agent == "codex") {
        (true, true) => home().join(".codex"),
        (true, false) => home().join(".claude"),
        (false, true) => profiles_dir().join(profile).join("codex-history"),
        (false, false) => profiles_dir().join(profile).join("claude-history"),
    }
}

/// Перенести содержимое src в dst, ничего не затирая: чего нет в dst — переезжает (rename), папки —
/// вглубь, одинаковые файлы — дубль убираем, разные с одним именем — кладём рядом «<имя>.from-<аккаунт>».
fn merge_into(src: &std::path::Path, dst: &std::path::Path, tag: &str) -> std::io::Result<()> {
    for e in fs::read_dir(src)?.flatten() {
        let from = e.path();
        let to = dst.join(e.file_name());
        let meta = fs::symlink_metadata(&from)?;
        if fs::symlink_metadata(&to).is_err() {
            fs::rename(&from, &to)?;
        } else if meta.is_dir() && to.is_dir() {
            merge_into(&from, &to, tag)?;
            fs::remove_dir(&from)?;
        } else if meta.is_file() && to.is_file() && fs::read(&from)? == fs::read(&to)? {
            fs::remove_file(&from)?;
        } else {
            let mut n = 0;
            let alt = loop {
                let cand = dst.join(format!("{}.from-{tag}{}", e.file_name().to_string_lossy(), if n == 0 { String::new() } else { format!("-{n}") }));
                if fs::symlink_metadata(&cand).is_err() { break cand; }
                n += 1;
            };
            fs::rename(&from, &alt)?;
        }
    }
    Ok(())
}

/// Сделать историю аккаунта общей для профиля (идемпотентно). Стандартные аккаунты (~/.claude,
/// ~/.codex) — сами и есть общая папка deellay. Агент аккаунта сейчас запущен — не трогаем (он пишет
/// в эти папки), перенесём в следующий раз. Ok — что сделано (пусто — уже всё на месте).
pub fn share_history(acc: &Account) -> Result<Vec<String>, String> {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let Some(dir) = &acc.dir else { return Ok(vec![]) };
    if !dir.is_dir() { return Ok(vec![]); }
    let agent = crate::iso::owner_of(dir).is_some(); // в доме агента — всё от его имени (iso)
    let names: &[&str] = if acc.agent == "codex" { &CODEX_SHARED } else { &CLAUDE_SHARED };
    let base = history_base(&acc.profile, &acc.agent);
    let need: Vec<&str> = names.iter().copied().filter(|n| {
        fs::read_link(dir.join(n)).map(|t| t != base.join(n)).unwrap_or(true)
    }).collect();
    if need.is_empty() { return Ok(vec![]); }
    if crate::state::all().iter().any(|a| a.account_name() == acc.name) {
        return Err(format!("{}: агент аккаунта сейчас запущен — общая история подключится, когда он закроется ({NAME} setup)", acc.name));
    }
    if agent { return share_as_agent(dir, &base, &need); }
    fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;
    if acc.profile != DEFAULT {
        let _ = fs::set_permissions(&base, fs::Permissions::from_mode(0o700)); // разговоры — только владельцу
    }
    let mut done = Vec::new();
    for n in need {
        let own = dir.join(n);
        let shared = base.join(n);
        let m = fs::symlink_metadata(&own);
        match m {
            Ok(m) if m.file_type().is_symlink() => { fs::remove_file(&own).map_err(|e| e.to_string())?; }
            Ok(m) if m.is_dir() => {
                if fs::symlink_metadata(&shared).is_err() {
                    fs::rename(&own, &shared).map_err(|e| format!("{}: {e}", own.display()))?;
                } else {
                    merge_into(&own, &shared, &acc.name).map_err(|e| format!("{}: {e}", own.display()))?;
                    fs::remove_dir(&own).map_err(|e| format!("{}: {e}", own.display()))?;
                }
                done.push(format!("{}: {n} перенесено в {}", acc.name, shared.display()));
            }
            Ok(_) => return Err(format!("{} — файл, а не папка; не трогаю", own.display())),
            Err(_) => {}
        }
        fs::create_dir_all(&shared).map_err(|e| format!("{}: {e}", shared.display()))?;
        symlink(&shared, &own).map_err(|e| format!("{}: {e}", own.display()))?;
    }
    if done.is_empty() { done.push(format!("{}: общая история профиля «{}» подключена", acc.name, acc.profile)); }
    Ok(done)
}

/// share_history для папки аккаунта в доме агента: те же ссылки, но от его имени. Своя папка и общая есть
/// обе — сливать от владельца нельзя (это файлы агента): просим слить руками.
fn share_as_agent(dir: &std::path::Path, base: &std::path::Path, need: &[&str]) -> Result<Vec<String>, String> {
    use crate::iso;
    let mut done = Vec::new();
    for n in need {
        let (own, shared) = (dir.join(n), base.join(n));
        let e = |e: std::io::Error| format!("{}: {e}", own.display());
        match fs::symlink_metadata(&own) {
            Ok(m) if m.file_type().is_symlink() => iso::remove(&own).map_err(e)?,
            Ok(m) if m.is_dir() && fs::symlink_metadata(&shared).is_err() => {
                iso::mkdir(base).map_err(e)?;
                iso::sh(&own, "exec mv -- \"$1\" \"$2\"", &[&own, &shared], None).map_err(e)?;
                done.push(format!("{n} перенесено в {}", shared.display()));
            }
            Ok(_) => return Err(format!("{} и {} — обе есть; слей руками (от имени агента), потом {NAME} setup", own.display(), shared.display())),
            Err(_) => {}
        }
        iso::mkdir(&shared).and_then(|_| iso::symlink(&shared, &own)).map_err(e)?;
    }
    if done.is_empty() { done.push(format!("{}: общая история подключена", dir.display())); }
    Ok(done)
}
