// nest sync — профиль между машинами через приватный git-репозиторий. Только по команде (решение владельца).
// ВЫКЛЮЧЕН (решение владельца 7 декабря: нужен редко, а даёт конфликты, подтверждения, подписи): работает только у
// профиля с полем "sync": "on" (`nest sync on`); иначе sync/setup/clone отказывают, bot-check и remind молчат.
// Клон, remote и код не удалены — вернуть: `nest sync on`. Мост к другим машинам (remote.rs) от sync не зависит.
// Клон — ~/.local/share/nest/sync/<профиль> (адрес — поле профиля sync_remote). Настоящие места не трогаем
// git'ом: файлы копируются между ними и клоном (зеркало без .git).
//   config/…   — ~/.config/nest: общие rules.md, skills/, plugins, mcp/, settings.json, actions, config, hosts.json
//                и файлы этого профиля (rules/<П>.md, skills-<П>/, plugins-<П>, mcp-<П>/, settings-<П>.json)
//   bots/<бот>/ — папки ботов профиля (без .git, jobs/*.last и PNG досок boards/); bots.json — имя → агент (реестр nest на новой машине)
//   profile.json — цвет, git-имя/почта, remotes (без машинных путей: ключ ssh, ssh config — свои у машины)
//   projects.json — проекты профиля: имя → origin (сами проекты не копируем; объединение по машинам)
// Не синхронизируется: аккаунты (вход, история), ключи, секреты (mcp secret — в ~/.local/share, туда не смотрим;
// похожее на секрет по имени — пропускаем), состояние и реестр пространств, чужие профили.
// Поток `nest sync`: собрать → gitleaks по индексу → commit → fetch → merge → разложить пришедшее (только то,
// что поменялось в merge) → проверка приватности + gitleaks по неотправленным → push.
// Конфликт: локальная версия остаётся на месте, пришедшая — рядом «<файл>.conflict-<машина>», запись в «Нужно тебе».
// Пришедшее ЗАПУСКАЕМОЕ (runnable: правила, хуки settings, MCP, плагины, скиллы, поручения, машины, профиль; у ботов —
// всё, кроме памяти и досок) молча не раскладываем: список и коротко diff, применяем после «да» в терминале. Без терминала
// (кнопка дашборда) — только неисполняемое; запускаемое ждёт: метка <профиль>.confirm = коммит, до которого оно
// разложено, статус «нужно подтверждение: nest sync». Пока ждёт, своё запускаемое отсюда не собираем (иначе
// старая локальная версия ушла бы обратно поверх пришедшей).
use crate::util::{data_dir, fire, now, state_dir, tilde};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const BOT_CHECK_EVERY: u64 = 600; // проверка «память бота на remote новее» — fetch не чаще раза в 10 мин

pub fn clone_dir(p: &str) -> PathBuf {
    data_dir().join("sync").join(p)
}

fn machine() -> String {
    std::env::var("NEST_SYNC_MACHINE").ok().filter(|m| !m.is_empty())
        .or_else(|| fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|h| h.trim().to_string()))
        .unwrap_or_else(|| "machine".into())
}

/// Профиль включён в sync (`nest sync on`). По умолчанию — выключен.
pub fn enabled(p: &str) -> bool {
    crate::profile::field(p, "sync") == "on"
}

fn remote(p: &str) -> String {
    crate::profile::field(p, "sync_remote")
}

// ---------- git ----------

/// git в клоне владельца — всегда своя фиксированная конфигурация (аудит 2, В1): пустое окружение, без системной и
/// глобальной конфигурации (у изолированного профиля gitconfig лежит в доме агента — git владельца его не читает),
/// без хуков и fsmonitor, пришедшие объекты — со строгой проверкой (fsck). Клон и его .git/config — владельца.
fn git_cmd(_p: &str, dir: &Path, _net: bool) -> Command {
    let mut c = Command::new("git");
    c.env_clear().envs([("PATH", "/usr/bin:/bin"), ("HOME", "/nonexistent"), ("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null"),
                        ("GIT_NO_REPLACE_OBJECTS", "1"), ("GIT_TERMINAL_PROMPT", "0")]);
    c.arg("-C").arg(dir).args(["--no-pager", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", "-c", "transfer.fsckObjects=true"]);
    fixed(&mut c);
    c
}

/// Общие -c: машина — автор, коммиты подписаны ключом машины, пришедшие проверяются по локальному списку доверенных (С3).
fn fixed(c: &mut Command) {
    c.args(["-c", &format!("user.name={}", machine()), "-c", "user.email=nest@localhost", "-c", "core.quotePath=false"])
        .args(["-c", "gpg.format=ssh", "-c", "commit.gpgsign=true", "-c", "tag.gpgsign=false"])
        .arg("-c").arg(format!("user.signingkey={}", key_path().display()))
        .arg("-c").arg(format!("gpg.ssh.allowedSignersFile={}", signers_file().display()));
}

/// Сетевой git НЕизолированного профиля: git профиля (его ssh-ключ, hooksPath с проверкой remotes — файлы владельца),
/// под timeout, чтобы без сети не висеть. У изолированного сеть — только от имени агента (agent_run).
fn net_cmd(p: &str, dir: &Path) -> Command {
    let mut c = Command::new("timeout");
    c.arg(net_timeout()).args(["git", "-C"]).arg(dir).args(["-c", "transfer.fsckObjects=true"]).env("GIT_TERMINAL_PROMPT", "0");
    fixed(&mut c);
    if let Some(g) = crate::profile::gitconfig(p) { c.env("GIT_CONFIG_GLOBAL", g); }
    c
}

fn git(p: &str, dir: &Path, args: &[&str]) -> Result<String, String> {
    run(git_cmd(p, dir, false).args(args), args, None)
}

fn git_net(p: &str, dir: &Path, args: &[&str]) -> Result<String, String> {
    debug_assert!(mirror(p).is_none(), "сеть изолированного профиля — только от имени агента");
    run(net_cmd(p, dir).args(args), args, Some(&remote_url(p, dir)))
}

/// Сколько ждать сеть, с. NEST_NET_TIMEOUT — короче для тестов.
fn net_timeout() -> String {
    std::env::var("NEST_NET_TIMEOUT").ok().filter(|t| t.parse::<u32>().is_ok_and(|n| n > 0)).unwrap_or_else(|| "90".into())
}

/// Текст ошибки git. Сетевой (url есть) убит timeout (124/137, stderr пуст) — кто не ответил и что проверить;
/// пустой stderr — хотя бы код выхода (раньше было голое «git fetch: »).
fn git_fail(what: &str, st: std::process::ExitStatus, err: &str, url: Option<&str>) -> String {
    use std::os::unix::process::ExitStatusExt;
    if let (Some(url), Some(124 | 137)) = (url, st.code()) {
        let host = host_path(url).map(|(h, _)| h);
        let who = match host.as_deref() { Some("gitlab.com") => "GitLab".to_string(), Some(h) => h.to_string(), None => format!("remote {url}") };
        let mut s = format!("{what}: {who} не ответил за {} с — сеть?", net_timeout());
        // shortcut: подсказка только для ssh-адресов и с пользователем git@; https — только «сеть?»
        if let Some(h) = host.filter(|_| !url.contains("://") || url.starts_with("ssh://")) {
            s += &format!(" Проверь: ssh -T git@{h}; если ssh -4 быстрый, а -6 висит — сломан IPv6: в ~/.ssh/config `Host {h}` + `AddressFamily inet`");
        }
        return s;
    }
    match (err.is_empty(), st.code()) {
        (false, _) => format!("{what}: {err}"),
        (true, Some(c)) => format!("{what}: код выхода {c}, без сообщения"),
        (true, None) => format!("{what}: убит сигналом {}", st.signal().unwrap_or(0)),
    }
}

// ---------- транспорт изолированного профиля (аудит 2, В1) ----------
// Ключ GitLab и git профиля после переноса — у агента (600, в его доме): fetch/push делает он сам, в своём голом
// зеркале <agent_dir>/.nest/sync.git, со своей конфигурацией. Владельцу оттуда — только байты bundle (заголовок
// проверяем, объекты — index-pack с fsck в клоне владельца), а не репозиторий и не конфиг. Ключ подписи машины и
// allowed_signers остаются у владельца: агенту их не передаём, подпись и проверка — git владельца (git_cmd).

/// Зеркало агента — только у изолированного профиля.
fn mirror(p: &str) -> Option<PathBuf> {
    crate::profile::agent_dir(p).map(|a| a.join(".nest/sync.git"))
}

const MAX_BUNDLE: u64 = 512 << 20;
const FETCH_SH: &str = r#"set -e; [ -d "$1" ] || git init -q --bare "$1"
timeout "$NEST_T" git --git-dir="$1" fetch -q --prune "$2" '+refs/heads/*:refs/heads/*'
[ -z "$(git --git-dir="$1" for-each-ref --count=1 refs/heads)" ] || exec git --git-dir="$1" bundle create -q - --branches"#;
const PUSH_SH: &str = r#"set -e; [ -d "$1" ] || git init -q --bare "$1"
t=$(mktemp "$1/nest-out.XXXXXX"); trap 'rm -f "$t"' EXIT
cat > "$t"; git --git-dir="$1" fetch -q "$t" '+HEAD:refs/nest/out'
timeout "$NEST_T" git --git-dir="$1" push -q "$2" "refs/nest/out:refs/heads/$3""#;

/// sh-скрипт от имени агента профиля p (его HOME, его git профиля), stdin — файл владельца, stdout — в out
/// (не больше MAX_BUNDLE). Err — stderr агента (обрезанный, без управляющих).
/// what — для текста ошибки («git fetch»), url — remote (кто не ответил).
fn agent_run(p: &str, what: &str, url: &str, script: &str, args: &[&str], input: Option<&Path>, out: &mut dyn std::io::Write) -> Result<(), String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut env = vec![("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()), ("NEST_T".to_string(), net_timeout())];
    if let Some(g) = crate::profile::gitconfig(p) { env.push(("GIT_CONFIG_GLOBAL".into(), g.to_string_lossy().into_owned())); }
    let mut c = crate::iso::command_of(p, "sh", &env);
    c.args(["-c", script, "sh"]).args(args).current_dir("/").stdout(Stdio::piped()).stderr(Stdio::piped())
        .stdin(match input { Some(f) => Stdio::from(fs::File::open(f).map_err(|e| e.to_string())?), None => Stdio::null() });
    let mut ch = c.spawn().map_err(|e| format!("sudo -u ag-{p}: {e}"))?;
    let mut se = ch.stderr.take().unwrap();
    let errt = std::thread::spawn(move || { let mut b = vec![]; let _ = (&mut se).take(8192).read_to_end(&mut b); let _ = std::io::copy(&mut se, &mut std::io::sink()); b });
    let n = std::io::copy(&mut ch.stdout.take().unwrap().take(MAX_BUNDLE + 1), out).map_err(|e| e.to_string());
    let st = ch.wait().map_err(|e| e.to_string())?;
    let err = clean(String::from_utf8_lossy(&errt.join().unwrap_or_default()).trim());
    if n? > MAX_BUNDLE { return Err(format!("агент ag-{p} отдал больше {} МБ — не принимаю", MAX_BUNDLE >> 20)); }
    if !st.success() { return Err(git_fail(&format!("{what} от имени ag-{p}"), st, &err, Some(url))); }
    Ok(())
}

/// fetch origin → refs/remotes/origin/*.
fn fetch(p: &str, dir: &Path) -> Result<(), String> {
    let Some(m) = mirror(p) else { return git_net(p, dir, &["fetch", "-q", "origin"]).map(|_| ()) };
    let f = dir.join(".git/nest-in.bundle");
    let r = (|| {
        let mut file = fs::File::create(&f).map_err(|e| e.to_string())?;
        let url = remote_url(p, dir);
        agent_run(p, "git fetch", &url, FETCH_SH, &[&m.to_string_lossy(), &url], None, &mut file)?;
        let mut head = [0u8; 16];
        let n = std::io::Read::read(&mut fs::File::open(&f).map_err(|e| e.to_string())?, &mut head).map_err(|e| e.to_string())?;
        if n == 0 { return Ok(()); } // на remote ещё нет веток
        if &head != b"# v2 git bundle\n" && &head != b"# v3 git bundle\n" { return Err("от агента пришёл не git bundle — не принимаю".into()); }
        git(p, dir, &["fetch", "-q", "--prune", &f.to_string_lossy(), "+refs/heads/*:refs/remotes/origin/*"]).map(|_| ())
    })();
    let _ = fs::remove_file(&f);
    r
}

/// push HEAD → origin/<b>.
fn push(p: &str, dir: &Path, b: &str) -> Result<(), String> {
    let Some(m) = mirror(p) else { return git_net(p, dir, &["push", "-q", "-u", "origin", &format!("HEAD:{b}")]).map(|_| ()) };
    let f = dir.join(".git/nest-out.bundle");
    // shortcut: bundle — вся история HEAD (репозиторий синхронизации маленький); станет большим — `HEAD ^origin/<b>`
    let r = git(p, dir, &["bundle", "create", "-q", &f.to_string_lossy(), "HEAD"])
        .and_then(|_| { let url = remote_url(p, dir); agent_run(p, "git push", &url, PUSH_SH, &[&m.to_string_lossy(), &url, b], Some(&f), &mut std::io::sink()) })
        .and_then(|_| git(p, dir, &["update-ref", &format!("refs/remotes/origin/{b}"), "HEAD"]).map(|_| ()));
    let _ = fs::remove_file(&f);
    r
}

/// Ветки на remote (ls-remote --heads).
fn ls_heads(p: &str, dir: &Path) -> Result<String, String> {
    if mirror(p).is_none() { return git_net(p, dir, &["ls-remote", "--heads", "origin"]); }
    let mut out = vec![];
    let url = remote_url(p, dir);
    agent_run(p, "git ls-remote", &url, r#"exec timeout "$NEST_T" git ls-remote --heads "$1""#, &[&url], None, &mut out)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn run(c: &mut Command, args: &[&str], url: Option<&str>) -> Result<String, String> {
    let o = c.output().map_err(|e| e.to_string())?;
    if o.status.success() { Ok(String::from_utf8_lossy(&o.stdout).into_owned()) }
    else { Err(git_fail(&format!("git {}", args.first().unwrap_or(&"")), o.status, String::from_utf8_lossy(&o.stderr).trim(), url)) }
}

fn show(p: &str, dir: &Path, rev: &str, path: &str) -> Option<Vec<u8>> {
    let o = git_cmd(p, dir, false).args(["show", &format!("{rev}:{path}")]).output().ok()?;
    o.status.success().then_some(o.stdout)
}

fn branch(p: &str, dir: &Path) -> String {
    git(p, dir, &["symbolic-ref", "--short", "HEAD"]).map(|s| s.trim().to_string()).unwrap_or_else(|_| "main".into())
}

fn has_rev(p: &str, dir: &Path, rev: &str) -> bool {
    git(p, dir, &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")]).is_ok()
}

fn count(p: &str, dir: &Path, range: &str, path: Option<&str>) -> usize {
    let mut a = vec!["rev-list", "--count", range];
    if let Some(x) = path { a.extend(["--", x]); }
    git(p, dir, &a).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

// ---------- подпись коммитов: ключ машины, доверенные — только локально (аудит 5 декабря, С3) ----------
// Кто может писать в репозиторий синхронизации (GitLab), тот не должен мочь подложить правила, память ботов и прочее:
// каждый коммит nest sync подписан ключом машины (ssh, НЕ ключ GitLab), а пришедшие коммиты принимаются, только если
// подписаны ключом из allowed_signers — файла этой машины вне репозитория синхронизации. Свой ключ — там сразу;
// чужие — `nest sync trust <машина> <ключ>` (ключ печатает `nest sync key` на той машине) или «да» при первом clone.

fn keys_dir() -> PathBuf { data_dir().join("sync").join("keys") }
fn key_path() -> PathBuf { keys_dir().join("id_ed25519") }
fn signers_file() -> PathBuf { keys_dir().join("allowed_signers") }

/// Ключ подписи этой машины (нет — создать) и он сам в доверенных. Ok — открытый ключ «тип base64».
fn own_key() -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let k = key_path();
    fs::create_dir_all(keys_dir()).map_err(|e| e.to_string())?;
    fs::set_permissions(keys_dir(), fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    if !k.exists() {
        let o = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", &format!("nest-sync@{}", machine()), "-f"]).arg(&k)
            .output().map_err(|_| "нет ssh-keygen (openssh-client) — без подписи sync не работает".to_string())?;
        if !o.status.success() { return Err(format!("ssh-keygen: {}", String::from_utf8_lossy(&o.stderr).trim())); }
    }
    let line = fs::read_to_string(k.with_extension("pub")).map_err(|e| e.to_string())?;
    let pk = line.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    trust(&safe_name(&machine()), &pk)?;
    Ok(pk)
}

fn safe_name(s: &str) -> String {
    let n: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).take(64).collect();
    if n.is_empty() { "machine".into() } else { n }
}

/// Отпечаток SHA256:… открытого ключа «тип base64» (ssh-keygen сам проверяет, что это ключ).
fn fingerprint(pk: &str) -> Result<String, String> {
    use std::io::Write;
    let mut c = Command::new("ssh-keygen").args(["-l", "-E", "sha256", "-f", "-"])
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null())
        .spawn().map_err(|e| e.to_string())?;
    let _ = c.stdin.take().unwrap().write_all(format!("{pk}\n").as_bytes());
    let o = c.wait_with_output().map_err(|e| e.to_string())?;
    let out = String::from_utf8_lossy(&o.stdout);
    out.split_whitespace().nth(1).filter(|f| o.status.success() && f.starts_with("SHA256:")).map(str::to_string)
        .ok_or_else(|| "это не открытый ключ ssh (ждём: ssh-ed25519 AAAA…)".into())
}

/// Добавить ключ машины в доверенные (тот же ключ уже есть — ничего). Ok — отпечаток.
fn trust(name: &str, pk: &str) -> Result<String, String> {
    let f: Vec<&str> = pk.split_whitespace().collect();
    let [kt, b64] = f[..] else { return Err("ключ — «тип base64», например: ssh-ed25519 AAAA…".into()) };
    if !b64.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)) || !kt.bytes().all(|b| b.is_ascii_alphanumeric() || b"-@.".contains(&b)) {
        return Err("это не открытый ключ ssh".into());
    }
    let fp = fingerprint(pk)?;
    let file = signers_file();
    let text = fs::read_to_string(&file).unwrap_or_default();
    if text.lines().any(|l| l.split_whitespace().nth(3) == Some(b64)) { return Ok(fp); }
    fs::write(&file, format!("{text}{} namespaces=\"git\" {kt} {b64}\n", safe_name(name))).map_err(|e| e.to_string())?;
    Ok(fp)
}

fn b64_decode(s: &str) -> Vec<u8> {
    let (mut out, mut acc, mut n) = (vec![], 0u32, 0);
    for c in s.bytes() {
        let v = match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'+' => 62, b'/' => 63, _ => continue };
        acc = (acc << 6) | v as u32; n += 6;
        if n >= 8 { n -= 8; out.push((acc >> n) as u8); acc &= (1 << n) - 1; }
    }
    out
}

fn b64_encode(d: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for ch in d.chunks(3) {
        let v = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 { s.push(if i <= ch.len() { A[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' }); }
    }
    s
}

/// Открытый ключ из ssh-подписи коммита (формат SSHSIG: магия, версия, ключ): «тип base64».
fn sig_key(p: &str, dir: &Path, sha: &str) -> Option<String> {
    let raw = git(p, dir, &["cat-file", "commit", sha]).ok()?;
    let body: String = raw.lines().skip_while(|l| !l.ends_with("BEGIN SSH SIGNATURE-----")).skip(1)
        .take_while(|l| !l.contains("END SSH SIGNATURE")).map(str::trim).collect();
    let d = b64_decode(&body);
    let u32at = |i: usize| d.get(i..i + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    if d.get(..6)? != b"SSHSIG" { return None; }
    let blob = d.get(14..14 + u32at(10)?)?;
    let kt = std::str::from_utf8(blob.get(4..4 + u32at(14)?)?).ok()?;
    Some(format!("{kt} {}", b64_encode(blob)))
}

/// Пришедшие коммиты подписаны доверенными ключами? Нет — Err с понятным текстом, ничего не применяется.
/// pull (clone=false): каждый новый — rev без того, что уже в HEAD. clone: только верхний (tip) — его подпись через
/// цепочку хешей подтверждает всю историю под ним (в т.ч. старые коммиты до подписи); в терминале ключи с верной
/// подписью, но не из доверенных, — показать с отпечатками и после «да» добавить (TOFU).
fn check_signed(p: &str, dir: &Path, rev: &str, clone: bool) -> Result<(), String> {
    let tofu = clone;
    // ошибка git log — отказ (аудит 2, перепроверка С3): пустой список значил бы «всё подписано»
    let list = |p: &str| -> Result<Vec<(String, String, String, String)>, String> {
        let mut a = vec!["log", "--format=%H%x09%G?%x09%GF%x09%an", rev];
        if clone { a.push("-n1"); } else if has_rev(p, dir, "HEAD") { a.extend(["--not", "HEAD"]); }
        let out = git(p, dir, &a).map_err(|e| format!("проверка подписей не отработала ({e}) — ничего не применяю"))?;
        Ok(out.lines().map(|l| {
            let f: Vec<&str> = l.splitn(4, '\t').collect();
            if f.len() == 4 { (f[0].to_string(), f[1].to_string(), f[2].to_string(), safe_name(f[3])) }
            else { (l.to_string(), "?".into(), String::new(), "?".into()) } // непонятная строка — как без подписи
        }).filter(|x| x.1 != "G").collect())
    };
    let bad = list(p)?;
    if bad.is_empty() { return Ok(()); }
    let short = |v: &[&(String, String, String, String)]| v.iter().take(5).map(|(h, _, fp, m)| format!("  {} от «{m}»{}", clean(h.get(..12).unwrap_or(h)), if fp.is_empty() { String::new() } else { format!(" — ключ {fp}") })).collect::<Vec<_>>().join("\n");
    let unsigned: Vec<_> = bad.iter().filter(|b| b.1 != "U" || b.2.is_empty()).collect();
    if !unsigned.is_empty() {
        return Err(format!("на remote коммиты без подписи или с неверной подписью ({}) — ничего не применяю; кто-то, кроме твоих машин, пишет в репозиторий синхронизации (или там старый nest без подписи):\n{}", unsigned.len(), short(&unsigned)));
    }
    let mut keys: Vec<(String, String, String)> = vec![]; // (отпечаток, машина, коммит)
    for (h, _, fp, m) in &bad { if !keys.iter().any(|k| &k.0 == fp) { keys.push((fp.clone(), m.clone(), h.clone())); } }
    use std::io::IsTerminal;
    if tofu && std::io::stdin().is_terminal() {
        println!("коммиты подписаны ключами, которых здесь ещё нет в доверенных:");
        for (fp, m, _) in &keys { println!("  «{m}»: {fp}"); }
        println!("сверь отпечаток: на той машине `nest sync key` печатает его");
        if crate::skills::confirm("доверять этим ключам?", false) {
            for (_, m, h) in &keys { trust(m, &sig_key(p, dir, h).ok_or("не разобрал ключ из подписи")?)?; }
            if list(p)?.is_empty() { return Ok(()); }
        }
    }
    let all: Vec<_> = bad.iter().collect();
    Err(format!("на remote коммиты, подписанные ключами не из доверенных ({}) — ничего не применяю:\n{}\nЕсли это твоя машина: на ней `nest sync key`, здесь `nest sync trust <машина> <ключ>`.", bad.len(), short(&all)))
}

// ---------- что синхронизируем ----------

/// (путь в клоне, настоящее место) — файл или папка.
fn roots(p: &str) -> Vec<(String, PathBuf)> {
    let c = crate::rules::conf_dir();
    let mut v: Vec<(String, PathBuf)> = ["rules.md", "plugins", "settings.json", "actions", "config", "hosts.json", "skills", "mcp"]
        .iter().map(|f| (format!("config/{f}"), c.join(f))).collect();
    for f in [format!("rules/{p}.md"), format!("plugins-{p}"), format!("settings-{p}.json"), format!("skills-{p}"), format!("mcp-{p}")] {
        v.push((format!("config/{f}"), c.join(&f)));
    }
    v.push(("bots".into(), crate::bots::bots_dir(p)));
    v
}

/// Не берём: .git, итоги запусков джобов, локальные настройки и всё, что по имени похоже на секрет или ключ.
fn skip(rel: &str) -> bool {
    // PNG досок бота — картинка к JSON, меняется на каждый штрих; страница пересоздаст её на другой машине
    let board_png = (rel.starts_with("boards/") || rel.contains("/boards/")) && rel.to_lowercase().ends_with(".png");
    board_png || rel.split('/').any(|c| {
        let l = c.to_lowercase();
        c == ".git" || c == "node_modules" || l.ends_with(".last") || l == "settings.local.json"
            || l == ".env" || l.starts_with(".env.") || l.ends_with(".pem") || l.ends_with(".key") || l.ends_with(".p12")
            || l.starts_with("id_rsa") || l.starts_with("id_ed25519") || l.starts_with("id_ecdsa")
            || l.contains("secret") || l.contains("token") || l.contains("credential") || l == "auth.json"
    })
}

/// Файлы под base (base — файл: одна пустая строка). Ссылки не идём: в зеркало — только обычные файлы.
fn walk(base: &Path) -> BTreeSet<String> {
    fn go(dir: &Path, pre: &str, out: &mut BTreeSet<String>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(name) = e.file_name().into_string() else { continue };
            let rel = if pre.is_empty() { name } else { format!("{pre}/{name}") };
            let Ok(t) = e.file_type() else { continue };
            if skip(&rel) { continue; }
            if t.is_dir() { go(&e.path(), &rel, out); } else if t.is_file() { out.insert(rel); }
        }
    }
    let mut out = BTreeSet::new();
    match fs::symlink_metadata(base) {
        Ok(m) if m.is_file() => { out.insert(String::new()); }
        Ok(m) if m.is_dir() => go(base, "", &mut out),
        _ => {}
    }
    out
}

/// Запускаемое (см. начало файла). Память ботов — MEMORY.md, memory/, journal/ — и их доски (boards/, данные) — нет; остальное в папке бота —
/// да: AGENTS.md/SOUL.md/CLAUDE.md — инструкции, .claude/ и .mcp.json — хуки, разрешения и MCP, jobs/ — таймеры,
/// скрипты. profile.json — да: remotes решают, куда агентам можно пушить. config/config (sleep-after) — нет.
fn runnable(path: &str) -> bool {
    if let Some(rest) = path.strip_prefix("bots/") {
        let sub = rest.split_once('/').map(|x| x.1).unwrap_or("");
        return !(sub == "MEMORY.md" || sub.starts_with("memory/") || sub.starts_with("journal/") || sub.starts_with("boards/"));
    }
    path == "profile.json" || (path.starts_with("config/") && path != "config/config")
}

fn confirm_file(p: &str) -> PathBuf {
    state_dir().join("sync").join(format!("{p}.confirm"))
}

/// Запускаемое ждёт подтверждения: коммит клона, до которого оно разложено (None — не ждёт).
fn pending(p: &str) -> Option<String> {
    let s = fs::read_to_string(confirm_file(p)).ok()?.trim().to_string();
    (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(s)
}

/// Пришедшее запускаемое old..new: строки «M\tпуть».
fn runnable_changes(p: &str, dir: &Path, old: &str, new: &str) -> Result<Vec<String>, String> {
    Ok(git(p, dir, &["diff", "--name-status", "--no-renames", old, new])?.lines()
        .filter(|l| l.split_once('\t').is_some_and(|(_, f)| runnable(f) && !skip(f))).map(str::to_string).collect())
}

/// Сколько файлов ждут подтверждения (для статуса и дашборда).
fn pending_count(p: &str, dir: &Path) -> usize {
    pending(p).map(|b| runnable_changes(p, dir, &b, "HEAD").map_or(1, |l| l.len())).unwrap_or(0)
}

/// Без управляющих символов: escape-последовательности в пришедших файлах не должны дойти до терминала.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() && c != '\n' && c != '\t' { '?' } else { c }).collect()
}

/// Пришедшее old → new: неисполняемое — сразу; запускаемое (вместе с ждущим с прошлого раза) — показать и после
/// «да» в терминале разложить, иначе оставить ждать. Итоги — в out/conflicts.
fn take(p: &str, dir: &Path, old: Option<&str>, new: &str, out: &mut Vec<String>, conflicts: &mut Vec<String>) -> Result<(), String> {
    let (done, c) = apply(p, dir, old, new, false)?;
    out.extend(done.into_iter().map(|d| format!("оттуда: {d}")));
    conflicts.extend(c);
    use std::io::IsTerminal;
    let tty = std::io::stdin().is_terminal();
    if tty && old != Some(new) {
        // память ботов — без вопроса (подпись коммитов проверена), но в терминале показать, что пришло
        let d = git(p, dir, &["diff", "--no-ext-diff", "--no-textconv", "--stat=100", "-p", old.unwrap_or(EMPTY_TREE), new, "--",
            ":(glob)bots/*/MEMORY.md", ":(glob)bots/*/memory/**", ":(glob)bots/*/journal/**"]).unwrap_or_default();
        if !d.is_empty() {
            println!("пришла память ботов:");
            let lines: Vec<&str> = d.lines().collect();
            for l in lines.iter().take(60) { println!("  {}", clean(l)); }
            if lines.len() > 60 { println!("  … ещё {} строк", lines.len() - 60); }
        }
    }
    let base = pending(p).unwrap_or_else(|| old.unwrap_or(EMPTY_TREE).to_string());
    let list = runnable_changes(p, dir, &base, new)?;
    if list.is_empty() { let _ = fs::remove_file(confirm_file(p)); return Ok(()); }
    println!("пришло запускаемое (правила, хуки, MCP, плагины, скиллы, инструкции и джобы ботов) — {} файл.:", list.len());
    for l in &list { println!("  {}", clean(l)); }
    let files: Vec<&str> = list.iter().filter_map(|l| l.split_once('\t').map(|x| x.1)).collect();
    let mut a = vec!["diff", "--no-ext-diff", "--no-textconv", "--stat=100", "-p", &base, new, "--"];
    a.extend(&files);
    let d = git(p, dir, &a).unwrap_or_default();
    let lines: Vec<&str> = d.lines().collect();
    for l in lines.iter().take(200) { println!("  {}", clean(l)); }
    if lines.len() > 200 { println!("  … ещё {} строк: git -C {} diff {} {new}", lines.len() - 200, tilde(dir), &base[..12]); }
    // метка — до раскладки: упадёт посередине — недоразложенное не потеряется, спросим снова
    let _ = fs::create_dir_all(confirm_file(p).parent().unwrap());
    fs::write(confirm_file(p), format!("{base}\n")).map_err(|e| e.to_string())?;
    if tty && crate::skills::confirm("применить запускаемое?", false) {
        let (done, c) = apply(p, dir, Some(&base), new, true)?;
        out.extend(done.into_iter().map(|d| format!("оттуда: {d}")));
        conflicts.extend(c);
        let _ = fs::remove_file(confirm_file(p));
    } else {
        out.push(format!("нужно подтверждение: nest sync в терминале — {} файл. запускаемого ждут", list.len()));
    }
    Ok(())
}

fn join(base: &Path, rel: &str) -> PathBuf {
    if rel.is_empty() { base.to_path_buf() } else { base.join(rel) }
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    // из дома агента — только его файлы (ссылку, подложенную после обхода, не читаем); в дом агента — от его имени
    if !crate::iso::may_read(from) { return Err(format!("{}: ведёт вне дома агента — пропущен", from.display())); }
    if crate::iso::owner_of(to).is_some() { return write(to, &fs::read(from).map_err(|e| e.to_string())?); }
    if let Some(d) = to.parent() { fs::create_dir_all(d).map_err(|e| e.to_string())?; }
    fs::copy(from, to).map(|_| ()).map_err(|e| format!("{}: {e}", to.display()))
}

fn write(to: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(d) = to.parent() { crate::iso::mkdir(d).map_err(|e| e.to_string())?; }
    crate::iso::write(to, data).map_err(|e| format!("{}: {e}", to.display()))
}

/// Настоящие места → клон. Возвращает изменения («+ путь», «~ путь», «- путь»); dry — только посчитать.
fn collect(p: &str, dir: &Path, dry: bool) -> Result<Vec<String>, String> {
    let mut ch = vec![];
    let hold = pending(p).is_some(); // запускаемое ждёт подтверждения — своё не собираем
    for (rel, real) in roots(p) {
        let base = dir.join(&rel);
        let (have, had) = (walk(&real), walk(&base));
        for f in &have {
            let (src, dst) = (join(&real, f), join(&base, f));
            let path = if f.is_empty() { rel.clone() } else { format!("{rel}/{f}") };
            if hold && runnable(&path) { continue; }
            match fs::read(&dst) {
                Ok(old) if fs::read(&src).map(|n| n == old).unwrap_or(true) => continue,
                Ok(_) => ch.push(format!("~ {path}")),
                Err(_) => ch.push(format!("+ {path}")),
            }
            if !dry { copy(&src, &dst)?; }
        }
        for f in had.difference(&have) {
            if hold && runnable(&if f.is_empty() { rel.clone() } else { format!("{rel}/{f}") }) { continue; }
            ch.push(format!("- {}", if f.is_empty() { rel.clone() } else { format!("{rel}/{f}") }));
            if !dry { let _ = fs::remove_file(join(&base, f)); }
        }
    }
    for (name, v) in [("profile.json", profile_json(p)), ("bots.json", bots_json(p)), ("projects.json", projects_json(p, dir))] {
        if hold && runnable(name) { continue; }
        let text = serde_json::to_string_pretty(&v).unwrap() + "\n";
        let path = dir.join(name);
        match fs::read_to_string(&path) {
            Ok(old) if old == text => continue,
            Ok(_) => ch.push(format!("~ {name}")),
            Err(_) => ch.push(format!("+ {name}")),
        }
        if !dry { write(&path, text.as_bytes())?; }
    }
    Ok(ch)
}

/// Переносимое из профиля: без путей к ключу и ssh config (они свои у каждой машины).
fn profile_json(p: &str) -> Value {
    let pr = crate::profile::get(p);
    json!({ "color": pr.color, "git_name": pr.git_name, "git_email": pr.git_email, "remotes": pr.remotes })
}

/// Боты профиля: имя → агент (чтобы на новой машине завести их в реестр nest).
fn bots_json(p: &str) -> Value {
    let mut m = Map::new();
    for e in fs::read_dir(crate::bots::bots_dir(p)).into_iter().flatten().flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        if !e.path().is_dir() || name.starts_with('.') { continue; }
        let agent = crate::reg::load(&name).filter(|w| w.bot).map(|w| w.agent).unwrap_or_else(|| "claude".into());
        m.insert(name, json!({ "agent": agent }));
    }
    Value::Object(m)
}

/// Проекты: имя → origin. Объединение с тем, что уже в клоне: на этой машине может не быть проекта другой.
// shortcut: проект отсюда не убрать (только руками в клоне), если понадобится — `nest sync forget-project`
fn projects_json(p: &str, dir: &Path) -> Value {
    let mut m: Map<String, Value> = fs::read_to_string(dir.join("projects.json")).ok()
        .and_then(|t| serde_json::from_str(&t).ok()).and_then(|v: Value| v.as_object().cloned()).unwrap_or_default();
    let base = crate::util::expand(&crate::profile::get(p).projects);
    for e in fs::read_dir(&base).into_iter().flatten().flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let o = crate::iso::command(&e.path(), "git", &[]).arg("-C").arg(e.path()).args(["remote", "get-url", "origin"]).output();
        let Ok(o) = o else { continue };
        if !o.status.success() { continue; }
        let url = strip_userinfo(String::from_utf8_lossy(&o.stdout).trim());
        if !url.is_empty() { m.insert(name, json!(url)); }
    }
    Value::Object(m)
}

/// https://user:token@host/… → https://host/… (токен в адресе не должен уехать в репозиторий).
fn strip_userinfo(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        if let Some((cred, tail)) = rest.split_once('@') {
            if !cred.contains('/') && cred.contains(':') { return format!("{scheme}://{tail}"); }
        }
    }
    url.to_string()
}

// ---------- раскладка пришедшего ----------

/// Что поменялось old → new в клоне — в настоящие места. Локальный файл, отличающийся и от старой, и от
/// новой версии, не затираем молча: он уходит в «<файл>.conflict-<эта машина>». Возвращает (сделано, конфликты).
/// run — только запускаемое (после подтверждения), иначе только неисполняемое.
fn apply(p: &str, dir: &Path, old: Option<&str>, new: &str, run: bool) -> Result<(Vec<String>, Vec<String>), String> {
    let out = git_cmd(p, dir, false).args(["diff", "--name-status", "--no-renames", "-z", old.unwrap_or(EMPTY_TREE), new])
        .output().map_err(|e| e.to_string())?;
    let raw = String::from_utf8_lossy(&out.stdout).into_owned();
    let parts: Vec<&str> = raw.split('\0').collect();
    let roots = roots(p);
    let (mut done, mut conflicts, mut bots) = (vec![], vec![], BTreeSet::new());
    for pair in parts.chunks(2) {
        let [st, path] = pair else { continue };
        if path.is_empty() || runnable(path) != run { continue; }
        match *path {
            "profile.json" => { if apply_profile(p, dir) { done.push("профиль".into()); } continue; }
            "bots.json" | "projects.json" => continue,
            _ => {}
        }
        let Some((rel, real)) = roots.iter().find(|(r, _)| path == r || path.starts_with(&format!("{r}/"))) else { continue };
        let sub = path[rel.len()..].trim_start_matches('/');
        if skip(sub) { continue; }
        let real = join(real, sub);
        // бот с другой машины (реестр, git, таймеры джобов) — только с подтверждённым запускаемым
        if rel == "bots" && run { if let Some(b) = sub.split('/').next() { bots.insert(b.to_string()); } }
        let before = old.and_then(|o| show(p, dir, o, path));
        let cur = fs::read(&real).ok();
        if st.starts_with('D') {
            // удалено там; здесь файл тот же, что был, — удаляем, поменялся — оставляем
            if cur.is_some() && cur == before { let _ = fs::remove_file(&real); done.push(format!("- {path}")); }
            continue;
        }
        let src = dir.join(path);
        let now_ = fs::read(&src).ok();
        if cur.is_some() && cur != before && cur != now_ {
            let keep = PathBuf::from(format!("{}.conflict-{}", real.display(), machine()));
            write(&keep, cur.as_deref().unwrap())?;
            conflicts.push(tilde(&keep));
        }
        if cur != now_ { copy(&src, &real)?; done.push(format!("{} {path}", if cur.is_some() { "~" } else { "+" })); }
    }
    for b in bots { done.extend(restore_bot(p, dir, &b)); }
    Ok((done, conflicts))
}

fn apply_profile(p: &str, dir: &Path) -> bool {
    let Some(v) = fs::read_to_string(dir.join("profile.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return false };
    let mut pr = crate::profile::get(p);
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let remotes: Vec<String> = v.get("remotes").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    let next = (s("color"), s("git_name"), s("git_email"), remotes);
    if (pr.color.clone(), pr.git_name.clone(), pr.git_email.clone(), pr.remotes.clone()) == next { return false; }
    (pr.color, pr.git_name, pr.git_email, pr.remotes) = next;
    if pr.color.is_empty() { pr.color = "accent".into(); }
    crate::profile::save(&pr).is_ok()
}

/// Бот пришёл с другой машины: запись в реестре nest (спит — разговор начнётся заново), свой git, таймеры джобов.
fn restore_bot(p: &str, dir: &Path, name: &str) -> Vec<String> {
    let bdir = crate::bots::bots_dir(p).join(name);
    if !bdir.is_dir() { return crate::bots::sync_timers(name); }
    let mut out = vec![];
    if crate::reg::load(name).is_none() && crate::ws::valid_name(name) {
        let agent = fs::read_to_string(dir.join("bots.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v[name]["agent"].as_str().map(str::to_string)).unwrap_or_else(|| "claude".into());
        let kind = crate::agents::Kind::parse(&agent);
        let acc = crate::profile::pick(p, &kind, "").ok().flatten();
        let d = bdir.to_string_lossy().into_owned();
        if let Some(a) = &acc { crate::util::trust(&d, a); }
        crate::reg::save(&crate::reg::Ws { name: name.into(), dir: d, created: now(), agent: kind.key(), session: String::new(),
            task: String::new(), touched: now(), title: String::new(), bot: true, profile: p.into(),
            account: acc.map(|a| a.name).unwrap_or_default(), parent: String::new(), asked: now(), side_off: false });
        out.push(format!("бот «{name}» заведён в nest"));
    }
    if !bdir.join(".git").exists() {
        for a in [&["init", "-q"][..], &["add", "-A"], &["commit", "-qm", "бот с другой машины (nest sync)"]] {
            let _ = crate::iso::command(&bdir, "git", &[]).arg("-C").arg(&bdir).args(["-c", "user.name=nest", "-c", "user.email=nest@localhost"]).args(a).output();
        }
    }
    out.extend(crate::bots::sync_timers(name));
    out
}

// ---------- проверки перед push ----------

/// Секреты в индексе (staged) или в коммитах range. Нашёл — Err со списком «файл:строка (правило)», без самих значений.
fn gitleaks(dir: &Path, range: Option<&str>) -> Result<(), String> {
    if dir.join(".gitleaks.toml").exists() {
        return Err(".gitleaks.toml в клоне — свои правила gitleaks не принимаем, убери файл".into());
    }
    let report = dir.join(".git/nest-gitleaks.json");
    let mut c = Command::new("gitleaks");
    c.envs([("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null")]); // его git — без чужой конфигурации (В1)
    c.arg(if range.is_some() { "detect" } else { "protect" }).args(["--no-banner", "--redact", "--exit-code", "3", "-f", "json", "-r"]).arg(&report).arg("-s").arg(dir);
    match range { Some(r) => { c.arg(format!("--log-opts={r}")); } None => { c.arg("--staged"); } }
    let o = c.output().map_err(|_| "нет gitleaks (sudo apt install gitleaks) — без проверки на секреты не отправляю".to_string())?;
    let text = fs::read_to_string(&report).unwrap_or_default();
    let _ = fs::remove_file(&report);
    match o.status.code() {
        Some(0) => Ok(()),
        Some(3) => {
            let found: Vec<String> = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default().iter()
                .map(|f| format!("{}:{} ({})", f["File"].as_str().unwrap_or("?"), f["StartLine"], f["RuleID"].as_str().unwrap_or("?"))).collect();
            Err(format!("gitleaks нашёл похожее на секрет — не отправляю:\n  {}", found.join("\n  ")))
        }
        _ => Err(format!("gitleaks не отработал: {}", String::from_utf8_lossy(&o.stderr).trim())),
    }
}

/// (хост, путь проекта) из адреса remote; локальный путь/file:// — None.
fn host_path(url: &str) -> Option<(String, String)> {
    let (host, path) = if let Some(rest) = url.split_once("://").filter(|(s, _)| *s != "file").map(|(_, r)| r) {
        let (hp, path) = rest.split_once('/')?;
        let host = hp.rsplit('@').next()?.split(':').next()?;
        (host.to_string(), path.to_string())
    } else if !url.starts_with('/') && !url.starts_with("file:") && url.contains(':') {
        let (h, path) = url.split_once(':')?;
        (h.rsplit('@').next()?.to_string(), path.to_string())
    } else {
        return None;
    };
    Some((host, path.trim_end_matches('/').trim_end_matches(".git").to_string()))
}

fn urlencode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Репозиторий должен быть приватным: анонимный запрос к API хостинга обязан вернуть 404.
/// NEST_SYNC_API — подменить адрес API (проверка в песочнице).
fn check_private(url: &str) -> Result<(), String> {
    let api = std::env::var("NEST_SYNC_API").ok().filter(|a| !a.is_empty());
    let Some((host, path)) = host_path(url).or_else(|| api.as_ref().map(|_| ("local".into(), url.trim_end_matches(".git").to_string()))) else {
        return Ok(()); // локальная папка — не публикация
    };
    let q = match (&api, host.as_str()) {
        (Some(a), _) => format!("{a}/projects/{}", urlencode(&path)),
        (None, "github.com") => format!("https://api.github.com/repos/{path}"),
        (None, h) => format!("https://{h}/api/v4/projects/{}", urlencode(&path)),
    };
    let o = Command::new("curl").args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "--max-time", "15", &q]).output()
        .map_err(|_| "нет curl — не могу проверить, что репозиторий приватный".to_string())?;
    match String::from_utf8_lossy(&o.stdout).trim() {
        "404" => Ok(()),
        "200" => Err(format!("репозиторий {host}:{path} виден без входа (публичный) — не отправляю. Сделай его приватным.")),
        c => Err(format!("не удалось проверить приватность {host}:{path} (ответ {c}) — не отправляю")),
    }
}

// ---------- слияние ----------

/// Слить пришедшее. Конфликт: своя версия на месте, пришедшая — «<файл>.conflict-<её машина>»;
/// projects.json/bots.json — объединение, profile.json — своё. Возвращает конфликтные файлы (пути в клоне).
fn merge(p: &str, dir: &Path, upstream: &str) -> Result<Vec<String>, String> {
    if git(p, dir, &["merge", "-q", "--no-edit", upstream]).is_ok() { return Ok(vec![]); }
    let un = git(p, dir, &["diff", "--name-only", "-z", "--diff-filter=U"]).unwrap_or_default();
    let un: Vec<String> = un.split('\0').filter(|s| !s.is_empty()).map(str::to_string).collect();
    if un.is_empty() {
        let _ = git(p, dir, &["merge", "--abort"]);
        return Err("git merge не удался (не конфликт) — клон оставлен как был".into());
    }
    let theirs_machine: String = git(p, dir, &["log", "-1", "--format=%an", "MERGE_HEAD"]).unwrap_or_default().trim()
        .chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let mut conflicts = vec![];
    for path in &un {
        let (ours, theirs) = (show(p, dir, ":2", path), show(p, dir, ":3", path));
        let f = dir.join(path);
        match path.as_str() {
            "projects.json" | "bots.json" => {
                let obj = |b: &Option<Vec<u8>>| b.as_ref().and_then(|b| serde_json::from_slice::<Value>(b).ok())
                    .and_then(|v| v.as_object().cloned()).unwrap_or_default();
                let mut m = obj(&theirs);
                m.extend(obj(&ours));
                write(&f, (serde_json::to_string_pretty(&Value::Object(m)).unwrap() + "\n").as_bytes())?;
            }
            _ => match (&ours, &theirs) {
                (Some(o), Some(t)) => {
                    write(&f, o)?;
                    if o != t || path == "profile.json" {
                        let side = format!("{path}.conflict-{theirs_machine}");
                        write(&dir.join(&side), t)?;
                        git(p, dir, &["add", "--", &side])?;
                        conflicts.push(path.clone());
                    }
                }
                // удалено с одной стороны, изменено с другой — изменённое остаётся
                (Some(x), None) | (None, Some(x)) => write(&f, x)?,
                (None, None) => { let _ = git(p, dir, &["rm", "-q", "--cached", "--", path]); continue; }
            },
        }
        git(p, dir, &["add", "--", path])?;
    }
    git(p, dir, &["commit", "-q", "--no-edit", "-m", &format!("{}: слияние с {theirs_machine}, конфликтов {}", machine(), conflicts.len())])?;
    Ok(conflicts)
}

// ---------- команды ----------

struct Lock(PathBuf);
impl Drop for Lock { fn drop(&mut self) { let _ = fs::remove_file(&self.0); } }

fn lock(p: &str) -> Result<Lock, String> {
    let f = state_dir().join("sync").join(format!("{p}.lock"));
    let _ = fs::create_dir_all(f.parent().unwrap());
    if let Ok(pid) = fs::read_to_string(&f) {
        if Path::new(&format!("/proc/{}", pid.trim())).exists() { return Err("синхронизация этого профиля уже идёт".into()); }
        let _ = fs::remove_file(&f);
    }
    fs::OpenOptions::new().write(true).create_new(true).open(&f).map_err(|_| "синхронизация этого профиля уже идёт".to_string())?;
    let _ = fs::write(&f, std::process::id().to_string());
    Ok(Lock(f))
}

fn stamp_file(p: &str) -> PathBuf {
    state_dir().join("sync").join(format!("{p}.last"))
}

fn summary_line(ch: &[String]) -> String {
    let names: Vec<&str> = ch.iter().take(8).map(|c| c.get(2..).unwrap_or(c)).collect();
    format!("{} изм.: {}{}", ch.len(), names.join(", "), if ch.len() > 8 { ", …" } else { "" })
}

/// nest sync: собрать → commit → fetch/merge → разложить → push. Ok — что сделано (строки для вывода).
pub fn sync(p: &str) -> Result<Vec<String>, String> {
    let dir = clone_dir(p);
    if !dir.join(".git").is_dir() {
        return Err(format!("синхронизация профиля «{p}» не настроена: nest sync setup <url> (первая машина) или nest sync clone <url>"));
    }
    let _l = lock(p)?;
    own_key()?;
    let mut out = vec![];
    if dir.join(".git/MERGE_HEAD").exists() { let _ = git(p, &dir, &["merge", "--abort"]); }
    // 1. своё — в клон и коммитом
    let ch = collect(p, &dir, false)?;
    git(p, &dir, &["add", "-A"])?;
    if git(p, &dir, &["diff", "--cached", "--quiet"]).is_err() {
        if let Err(e) = gitleaks(&dir, None) {
            let _ = git(p, &dir, &["reset", "-q"]);
            return Err(e);
        }
        let stamp = crate::util::stamp(now());
        git(p, &dir, &["commit", "-q", "-m", &format!("{} {stamp}: {}", machine(), summary_line(&ch))])?;
        out.push(format!("отсюда: {}", summary_line(&ch)));
    }
    // 2. чужое — слить и разложить (только то, что поменялось в слиянии)
    fetch(p, &dir).map_err(|e| format!("нет связи с remote ({e}) — локальный коммит останется до следующего раза"))?;
    let b = branch(p, &dir);
    let up = format!("origin/{b}");
    let mut conflicts = vec![];
    if has_rev(p, &dir, &up) {
        check_signed(p, &dir, &up, !has_rev(p, &dir, "HEAD"))?; // здесь ещё пусто — как clone: по верхнему
        if !has_rev(p, &dir, "HEAD") {
            git(p, &dir, &["reset", "-q", "--hard", &up])?; // здесь ещё ничего не было
            take(p, &dir, None, "HEAD", &mut out, &mut conflicts)?;
        } else if count(p, &dir, &format!("HEAD..{up}"), None) > 0 {
            let old = git(p, &dir, &["rev-parse", "HEAD"])?.trim().to_string();
            let merged = merge(p, &dir, &up)?;
            take(p, &dir, Some(&old), "HEAD", &mut out, &mut conflicts)?;
            conflicts.extend(merged.iter().map(|m| format!("{m} (пришедшая версия — рядом, .conflict-*)")));
        }
    }
    if pending(p).is_some() && !out.iter().any(|l| l.starts_with("нужно подтверждение")) {
        take(p, &dir, Some("HEAD"), "HEAD", &mut out, &mut conflicts)?; // ждёт с прошлого раза
    }
    // 3. отправить — только в приватный и без секретов
    let ahead = if has_rev(p, &dir, &up) { count(p, &dir, &format!("{up}..HEAD"), None) } else { count(p, &dir, "HEAD", None) };
    if ahead > 0 {
        check_private(&remote_url(p, &dir))?;
        gitleaks(&dir, Some(&if has_rev(p, &dir, &up) { format!("{up}..HEAD") } else { "HEAD".into() }))?;
        push(p, &dir, &b)?;
        out.push(format!("отправлено коммитов: {ahead}"));
    }
    let _ = fs::write(stamp_file(p), now().to_string());
    if !conflicts.is_empty() {
        let text = format!("обе версии сохранены, разберись и удали лишнюю:\n{}", conflicts.join("\n"));
        crate::inbox::add("nest-sync", &format!("конфликт синхронизации профиля {p}"), &text);
        crate::util::notify(&crate::util::Note { title: "nest sync: конфликт", body: &text, urg: Some(crate::util::Urg::Critical), icon: None, tag: None });
        crate::hook::bar_refresh();
        out.push(format!("КОНФЛИКТ — {text}"));
    }
    if out.is_empty() { out.push("всё совпадает".into()); }
    // последней строкой (её показывает дашборд): что ждёт подтверждения
    if let Some(i) = out.iter().position(|l| l.starts_with("нужно подтверждение")) { let l = out.remove(i); out.push(l); }
    crate::util::log("sync.log", &format!("{p}: {}", out.join("; ")));
    Ok(out)
}

fn remote_url(p: &str, dir: &Path) -> String {
    git(p, dir, &["remote", "get-url", "origin"]).map(|s| s.trim().to_string()).unwrap_or_else(|_| remote(p))
}

/// Первая машина: пустой репозиторий на remote, клон, первый sync.
fn setup(p: &str, url: &str) -> Result<Vec<String>, String> {
    let dir = clone_dir(p);
    if dir.join(".git").exists() { return Err(format!("клон уже есть: {} (адрес: {})", tilde(&dir), remote_url(p, &dir))); }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let init = || -> Result<(), String> {
        git(p, &dir, &["init", "-q", "-b", "main"])?;
        git(p, &dir, &["remote", "add", "origin", url])?;
        let heads = ls_heads(p, &dir)?;
        if !heads.trim().is_empty() {
            return Err("в репозитории уже что-то есть — на этой машине: nest sync clone <url>".into());
        }
        check_private(url)
    };
    if let Err(e) = init() { let _ = fs::remove_dir_all(&dir); return Err(e); }
    crate::profile::set_field(p, "sync_remote", url)?;
    sync(p)
}

/// Новая машина: клон и раскладка всего.
fn clone(p: &str, url: &str) -> Result<Vec<String>, String> {
    let dir = clone_dir(p);
    if dir.join(".git").exists() { return Err(format!("клон уже есть: {} — просто nest sync", tilde(&dir))); }
    if dir.exists() && fs::remove_dir(&dir).is_err() { return Err(format!("папка {} не пуста — убери её сам", tilde(&dir))); }
    check_private(url)?;
    own_key()?;
    // не `git clone`: у изолированного профиля сеть — от имени агента (fetch), клон — всегда владельца
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let got = git(p, &dir, &["init", "-q", "-b", "main"]).and_then(|_| git(p, &dir, &["remote", "add", "origin", url])).and_then(|_| fetch(p, &dir));
    if let Err(e) = got { let _ = fs::remove_dir_all(&dir); return Err(format!("git clone: {e}")); }
    if !has_rev(p, &dir, "HEAD") {
        // HEAD remote указывает на несуществующую ветку (голый репо с master, а пушили main) — взять main или первую
        let rb = git(p, &dir, &["branch", "-r", "--format=%(refname:short)"]).unwrap_or_default();
        let list: Vec<&str> = rb.lines().filter(|l| l.starts_with("origin/") && *l != "origin/HEAD").collect();
        if let Some(b) = list.iter().find(|l| **l == "origin/main").or(list.first()) {
            git(p, &dir, &["checkout", "-q", "-B", b.trim_start_matches("origin/"), b])?;
        }
    }
    // первый раз: подписи пришедшего — только доверенные (в терминале — спросить про новые ключи); иначе клон убрать
    let ok = if has_rev(p, &dir, "HEAD") { check_signed(p, &dir, "HEAD", true).and_then(|_| git(p, &dir, &["reset", "-q", "--hard", "HEAD"]).map(|_| ())) } else { Ok(()) };
    if let Err(e) = ok { let _ = fs::remove_dir_all(&dir); return Err(e); }
    crate::profile::set_field(p, "sync_remote", url)?;
    let _l = lock(p)?;
    let mut out = vec![];
    // старые коммиты без подписи (до подписи sync) — приняты подписью верхнего; только сообщить числом
    let unsigned = git(p, &dir, &["log", "--format=%G?", "HEAD"]).unwrap_or_default().lines().filter(|l| *l == "N").count();
    if unsigned > 0 { out.push(format!("в истории коммитов без подписи: {unsigned} (старые, до подписи sync; их подтверждает подписанный верхний коммит)")); }
    let mut held = None;
    if has_rev(p, &dir, "HEAD") {
        let (mut done, mut conflicts) = (vec![], vec![]);
        take(p, &dir, None, "HEAD", &mut done, &mut conflicts)?;
        held = done.iter().position(|l| l.starts_with("нужно подтверждение")).map(|i| done.remove(i));
        out.push(format!("разложено: {}", done.len()));
        if !conflicts.is_empty() {
            let text = format!("здесь уже были другие версии — сохранены рядом:\n{}", conflicts.join("\n"));
            crate::inbox::add("nest-sync", &format!("nest sync clone: профиль {p}"), &text);
            out.push(text);
        }
    }
    let _ = fs::write(stamp_file(p), now().to_string());
    // проекты не копируем — подсказать, какие клонировать
    let base = crate::profile::get(p).projects;
    if let Some(m) = fs::read_to_string(dir.join("projects.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.as_object().cloned()) {
        for (name, url) in m {
            if !crate::util::expand(&base).join(&name).exists() {
                out.push(format!("проект: git clone {} {base}/{name}", url.as_str().unwrap_or("")));
            }
        }
    }
    if !crate::profile::agent_user_exists(p) {
        out.push(format!("пользователь агентов ag-{p}: {}", crate::profile::agent_user_cmd(p)));
    }
    out.push("дальше: nest setup (хуки, скиллы, MCP), вход в аккаунты — nest account login <имя>; секреты MCP — nest mcp secret".into());
    out.extend(held);
    Ok(out)
}

pub struct Status { pub local: usize, pub ahead: usize, pub behind: usize, pub last: u64, pub machine: String, pub fetched: Option<bool>, pub conflicts: Vec<String>, pub confirm: usize }

/// Неразобранные конфликты места: «<файл>.conflict-<машина>» внутри папки или рядом с файлом (единичные места —
/// rules.md, plugins… — лежат прямо в ~/.config/nest). Владелец удалил лишнюю копию — конфликта нет.
fn open_conflicts(rel: &str, real: &Path) -> Vec<String> {
    if real.is_dir() {
        return walk(real).into_iter().filter_map(|f| f.rsplit_once(".conflict-").map(|(o, _)| format!("{rel}/{o}"))).collect();
    }
    let (Some(dir), Some(name)) = (real.parent(), real.file_name().and_then(|n| n.to_str())) else { return vec![] };
    let pre = format!("{name}.conflict-");
    fs::read_dir(dir).into_iter().flatten().flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(&pre))).map(|_| rel.to_string()).collect()
}

pub fn status(p: &str, fetch: bool) -> Option<Status> {
    let dir = clone_dir(p);
    if !dir.join(".git").is_dir() { return None; }
    let fetched = fetch.then(|| self::fetch(p, &dir).is_ok());
    let up = format!("origin/{}", branch(p, &dir));
    let has_up = has_rev(p, &dir, &up);
    let local = collect(p, &dir, true).map(|c| c.len()).unwrap_or(0);
    let ahead = if has_up { count(p, &dir, &format!("{up}..HEAD"), None) } else { count(p, &dir, "HEAD", None) };
    let behind = if has_up && has_rev(p, &dir, "HEAD") { count(p, &dir, &format!("HEAD..{up}"), None) } else if has_up { 1 } else { 0 };
    let last = fs::read_to_string(stamp_file(p)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let rev = if has_up { up.as_str() } else { "HEAD" };
    let machine = git(p, &dir, &["log", "-1", "--format=%an", rev]).map(|s| s.trim().to_string()).unwrap_or_default();
    let conflicts = roots(p).iter().flat_map(|(rel, real)| open_conflicts(rel, real)).collect();
    Some(Status { local, ahead, behind, last, machine, fetched, conflicts, confirm: pending_count(p, &dir) })
}

/// Строка для экрана профилей (без сети): «не настроена» / «всё отправлено · 2ч назад» / «есть неотправленное».
pub fn summary(p: &str) -> String {
    if !enabled(p) { return "выключена (вернуть: nest sync on)".into(); }
    match status(p, false) {
        None => "не настроена (nest sync setup <url>)".into(),
        Some(s) => {
            let mut parts = vec![];
            if s.confirm > 0 { parts.push(format!("нужно подтверждение: nest sync ({} файл.)", s.confirm)); }
            if s.local + s.ahead > 0 { parts.push(format!("неотправлено: {} файл., {} комм.", s.local, s.ahead)); }
            if s.behind > 0 { parts.push(format!("на remote новее: {} комм.", s.behind)); }
            if parts.is_empty() { parts.push("всё отправлено".into()); }
            if s.last > 0 { parts.push(format!("синхр. {} назад", crate::util::age(s.last))); }
            if !s.machine.is_empty() { parts.push(format!("последний коммит — {}", s.machine)); }
            parts.join(" · ")
        }
    }
}

/// summary() для экрана профилей: он перерисовывается часто, а summary зовёт git — не чаще раза в 10 с.
pub fn summary_cached(p: &str) -> String {
    use std::sync::Mutex;
    static CACHE: Mutex<Vec<(String, std::time::Instant, String)>> = Mutex::new(vec![]);
    let mut c = CACHE.lock().unwrap();
    if let Some((_, t, s)) = c.iter().find(|(n, _, _)| n == p) {
        if t.elapsed().as_secs() < 10 { return s.clone(); }
    }
    let s = summary(p);
    c.retain(|(n, _, _)| n != p);
    c.push((p.to_string(), std::time::Instant::now(), s.clone()));
    s
}

/// Бот запускается: если на remote его память новее (кто-то работал с ним на другой машине) — предупредить.
/// fetch — не чаще раза в BOT_CHECK_EVERY (метка — mtime файла). Вызывается в фоне (ws::wake, bots::run).
fn bot_check(bot: &str) {
    let Some(w) = crate::reg::load(bot).filter(|w| w.bot) else { return };
    let p = w.profile_name();
    let dir = clone_dir(&p);
    if !enabled(&p) || !dir.join(".git").is_dir() { return; }
    let mark = state_dir().join("sync").join(format!("{p}.fetch"));
    let fresh = fs::metadata(&mark).and_then(|m| m.modified()).ok()
        .and_then(|t| t.elapsed().ok()).map(|e| e.as_secs() < BOT_CHECK_EVERY).unwrap_or(false);
    if !fresh {
        let _ = fs::create_dir_all(mark.parent().unwrap());
        let _ = fs::write(&mark, "");
        if fetch(&p, &dir).is_err() { return; }
    }
    let up = format!("origin/{}", branch(&p, &dir));
    if !has_rev(&p, &dir, &up) { return; }
    let n = if has_rev(&p, &dir, "HEAD") { count(&p, &dir, &format!("HEAD..{up}"), Some(&format!("bots/{bot}"))) } else { 1 };
    if n > 0 {
        let m = format!("на remote память бота «{bot}» новее ({n} комм. с другой машины) — сначала nest sync, иначе получится развилка");
        crate::util::log("sync.log", &m);
        crate::util::notify(&crate::util::Note { title: "nest sync", body: &m, urg: Some(crate::util::Urg::Critical), icon: None, tag: None });
    }
}

/// Запустить bot_check в фоне (не задерживать открытие бота сетью).
pub fn bot_check_bg(bot: &str) {
    let p = crate::reg::load(bot).map(|w| w.profile_name()).unwrap_or_default();
    if !enabled(&p) || !clone_dir(&p).join(".git").is_dir() { return; }
    let exe = crate::util::nest_bin();
    fire(&exe, &["sync", "bot-check", bot]);
}

/// При выключении (nest-sync-remind.service, ExecStop): только локально, без сети — есть неотправленное → лог + уведомление.
fn remind() {
    for e in fs::read_dir(data_dir().join("sync")).into_iter().flatten().flatten() {
        let Ok(p) = e.file_name().into_string() else { continue };
        if !enabled(&p) { continue; }
        let Some(s) = status(&p, false) else { continue };
        if s.local + s.ahead > 0 {
            let m = format!("профиль {p} не отправлен: {} файл. изменено, {} коммитов не отправлено — nest sync", s.local, s.ahead);
            crate::util::log("sync.log", &m);
            crate::util::notify(&crate::util::Note { title: "nest sync", body: &m, urg: None, icon: None, tag: None });
        }
    }
}

fn print(r: Result<Vec<String>, String>) -> i32 {
    match r {
        Ok(lines) => { for l in lines { println!("{l}"); } 0 }
        Err(e) => { eprintln!("nest sync: {e}"); 1 }
    }
}

pub fn cli(rest: &[&str]) -> i32 {
    let mut p = crate::profile::current();
    let mut args = vec![];
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        if *a == "--profile" { p = it.next().map(|s| s.to_string()).unwrap_or_default(); } else { args.push(*a); }
    }
    if !crate::profile::exists(&p) { eprintln!("nest: нет профиля «{p}»"); return 1; }
    if matches!(args.as_slice(), [] | ["setup", _] | ["clone", _]) && !enabled(&p) {
        eprintln!("nest sync: sync выключен у профиля «{p}»: nest sync on{}", if p == crate::profile::current() { String::new() } else { format!(" --profile {p}") });
        return 1;
    }
    match args.as_slice() {
        ["on"] => match crate::profile::set_field(&p, "sync", "on") {
            Ok(()) => { println!("sync профиля «{p}» включён (клон {} не трогался)", tilde(&clone_dir(&p))); 0 }
            Err(e) => { eprintln!("nest sync on: {e}"); 1 }
        },
        ["off"] => match crate::profile::set_field(&p, "sync", "off") {
            Ok(()) => {
                // его напоминания из «Нужно тебе» — тоже (задача кончается именем профиля)
                for i in crate::inbox::all().into_iter().filter(|i| i.bot == "nest-sync" && i.task.split_whitespace().last() == Some(p.as_str())) {
                    crate::inbox::remove(&i.id);
                }
                println!("sync профиля «{p}» выключен; клон {} и remote не тронуты — вернуть: nest sync on", tilde(&clone_dir(&p)));
                0
            }
            Err(e) => { eprintln!("nest sync off: {e}"); 1 }
        },
        [] => print(sync(&p)),
        ["setup", url] => print(setup(&p, url)),
        ["clone", url] => print(clone(&p, url)),
        ["status", flags @ ..] => {
            let short = flags.contains(&"--short");
            if !enabled(&p) {
                println!("{}", if short { "off".to_string() } else { format!("синхронизация профиля «{p}» выключена: nest sync on") });
                return 0;
            }
            let Some(s) = status(&p, !flags.contains(&"--no-fetch")) else {
                println!("{}", if short { "none".to_string() } else { format!("синхронизация профиля «{p}» не настроена: nest sync setup <url>") });
                return 0;
            };
            let fetch = match s.fetched { Some(true) => "ok", Some(false) => "fail", None => "skip" };
            if short {
                // conflict= — последним: путь может быть с пробелами (дашборд берёт его до конца строки)
                println!("local={} ahead={} behind={} last={} machine={} fetch={fetch} confirm={} conflicts={} conflict={}", s.local, s.ahead, s.behind, s.last,
                    s.machine, s.confirm, s.conflicts.len(), s.conflicts.first().map(String::as_str).unwrap_or(""));
            } else {
                println!("профиль {p} ↔ {}", remote_url(&p, &clone_dir(&p)));
                println!("  изменено здесь (не собрано): {}", s.local);
                println!("  коммитов не отправлено:      {}", s.ahead);
                println!("  на remote новее:             {}{}", s.behind, if s.fetched == Some(false) { " (fetch не удался — данные старые)" } else { "" });
                println!("  последняя синхронизация:     {}", if s.last > 0 { format!("{} назад", crate::util::age(s.last)) } else { "не было".into() });
                println!("  последний коммит — машина:   {}", if s.machine.is_empty() { "—" } else { &s.machine });
                if s.confirm > 0 { println!("  НУЖНО ПОДТВЕРЖДЕНИЕ: {} файл. запускаемого пришли и ждут — nest sync в терминале", s.confirm); }
                for c in &s.conflicts { println!("  КОНФЛИКТ (рядом .conflict-*): {c}"); }
            }
            0
        }
        ["key"] => match own_key().and_then(|k| fingerprint(&k).map(|f| (k, f))) {
            Ok((k, f)) => { println!("{k}"); eprintln!("отпечаток {f} (машина {}); на другой машине: nest sync trust {} {k}", machine(), safe_name(&machine())); 0 }
            Err(e) => { eprintln!("nest sync key: {e}"); 1 }
        },
        ["trust", name, key @ ..] if !key.is_empty() => match own_key().and_then(|_| trust(name, &key.join(" "))) {
            Ok(f) => { println!("доверяю подписям «{}»: {f}", safe_name(name)); 0 }
            Err(e) => { eprintln!("nest sync trust: {e}"); 1 }
        },
        ["bot-check", bot] => { bot_check(bot); 0 }
        ["remind"] => { remind(); 0 }
        _ => {
            eprintln!("nest sync [--profile П] · sync on|off · sync setup <url> · sync clone <url> · sync status [--short] [--no-fetch] · sync key · sync trust <машина> <ключ>");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse() {
        assert_eq!(host_path("git@gitlab.com:deellaydev/nest-deellay.git"), Some(("gitlab.com".into(), "deellaydev/nest-deellay".into())));
        assert_eq!(host_path("ssh://git@gitlab.com:22/a/b.git"), Some(("gitlab.com".into(), "a/b".into())));
        assert_eq!(host_path("https://github.com/a/b"), Some(("github.com".into(), "a/b".into())));
        assert_eq!(host_path("/var/tmp/x.git"), None);
        assert_eq!(host_path("file:///var/tmp/x.git"), None);
        use std::os::unix::process::ExitStatusExt;
        let st = |c: i32| std::process::ExitStatus::from_raw(c << 8);
        let t = git_fail("git fetch", st(124), "", Some("git@gitlab.com:a/b.git"));
        assert!(t.contains("GitLab не ответил за") && t.contains("ssh -T git@gitlab.com") && t.contains("AddressFamily inet"), "{t}");
        assert!(git_fail("git push", st(137), "", Some("https://example.org/a")).contains("example.org не ответил"));
        assert!(!git_fail("git push", st(124), "", Some("https://example.org/a")).contains("ssh -T"));
        assert!(git_fail("git fetch", st(124), "", Some("/var/tmp/r.git")).contains("remote /var/tmp/r.git не ответил"));
        assert_eq!(git_fail("git fetch", st(128), "", Some("/x")), "git fetch: код выхода 128, без сообщения");
        assert_eq!(git_fail("git fetch", st(128), "fatal: x", None), "git fetch: fatal: x");
        assert_eq!(git_fail("git log", st(124), "", None), "git log: код выхода 124, без сообщения");
        assert_eq!(urlencode("deellaydev/nest-deellay"), "deellaydev%2Fnest-deellay");
        assert_eq!(b64_encode(b"nest"), "bmVzdA==");
        for n in 0..10 { let d: Vec<u8> = (0..n).map(|i| (i * 37 + 200) as u8).collect(); assert_eq!(b64_decode(&b64_encode(&d)), d); }
        assert_eq!(strip_userinfo("https://u:tok@gitlab.com/a/b.git"), "https://gitlab.com/a/b.git");
        assert!(skip(".nest-oauth-token") && skip("DelyOS/memory/api-token.md") && skip("x/.git/config") && skip("x/jobs/1.last") && !skip("DelyOS/MEMORY.md"));
        assert!(skip("DelyOS/boards/план.png") && !skip("DelyOS/boards/план.excalidraw") && !skip("DelyOS/boards/план.mmd") && !skip("DelyOS/logo.png"));
        // запускаемое — ждёт подтверждения; память ботов и config/config — нет
        for r in ["config/rules.md", "config/rules/deellay.md", "config/mcp/x.json", "config/mcp-deellay/x.json", "config/settings.json",
                  "config/plugins", "config/skills/a/SKILL.md", "config/actions", "config/hosts.json", "profile.json",
                  "bots/B/AGENTS.md", "bots/B/.claude/settings.json", "bots/B/.mcp.json", "bots/B/jobs/1.txt", "bots/B/run.sh"] {
            assert!(runnable(r), "{r}");
        }
        for d in ["bots/B/MEMORY.md", "bots/B/memory/x.md", "bots/B/journal/2026-12-05.md", "bots/B/boards/план.excalidraw", "config/config", "bots.json", "projects.json"] {
            assert!(!runnable(d), "{d}");
        }
    }
}
