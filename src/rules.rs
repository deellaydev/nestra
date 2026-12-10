// Правила агентов в три уровня.
//   1. ОБЩИЕ — для всех агентов компьютера (все профили и аккаунты, Claude и Codex): из репозитория delyos
//      (files/nest/rules.md → install.sh → /usr/share/delyos/nest/rules.md) + дополнения этой машины ~/.config/nest/rules.md
//   2. ПРОФИЛЯ — их знает каждый агент, бот и воркер профиля: ~/.config/nest/rules/<профиль>.md
//   3. БОТА — AGENTS.md и SOUL.md в папке бота (их ведёт bots.rs и сам бот; здесь не трогаем).
// Уровни 1–2 попадают в глобальную память агента в папке его аккаунта: Claude — CLAUDE.md в
// CLAUDE_CONFIG_DIR (~/.claude/CLAUDE.md у основного), Codex — AGENTS.md в CODEX_HOME (~/.codex/AGENTS.md).
// nest пишет туда блок между метками (вверху файла); текст владельца вне блока не трогает.
// Текстом, а не @импортом: у Codex импорта нет, а одинаковый механизм проще проверять. Поэтому
// блок пересобирается: после `nest rules`, при `nest setup`, при добавлении аккаунта и перед каждым
// запуском агента через nest (если владелец поправил файл правил руками).
// Правила лежат в ~/.config (их пишет владелец), а не рядом с файлами профиля в ~/.local/share
// (их пишет nest): так все правила — в одной папке, и её легко сохранить.
// Общие правила раньше жили целиком в ~/.config/nest/rules.md (ездили между машинами через nest sync); sync выключен
// (решение владельца 7 декабря) — теперь они в delyos, а локальный файл — только дополнения.
use crate::profile::{self, Account, Profile};
use crate::util::{tilde, NAME};
use std::fs;
use std::path::PathBuf;

// у nestra свой блок: глобальную память аккаунта (~/.claude/CLAUDE.md) делят обе сборки
const BEGIN: &str = if cfg!(feature = "delyos") { "<!-- nest:rules begin" } else { "<!-- nestra:rules begin" };
const END: &str = if cfg!(feature = "delyos") { "<!-- nest:rules end -->" } else { "<!-- nestra:rules end -->" };

pub use crate::util::conf_dir;

/// Общие правила из delyos (root 644). NEST_RULES_SYSTEM — подмена для проверок.
pub fn system_file() -> PathBuf {
    // у сборки для людей системных правил нет (на DelyOS они — для nest)
    let sys = if cfg!(feature = "delyos") { "/usr/share/delyos/nest/rules.md" } else { "" };
    std::env::var_os("NEST_RULES_SYSTEM").map(PathBuf::from).unwrap_or_else(|| sys.into())
}

/// Заголовок системных общих правил; локальный файл, начинающийся с него, — старая копия (см. common).
const HEAD: &str = "## Общие правила";

/// Файл правил, который правит владелец: дополнения общих (profile = None) или правила профиля.
pub fn file(profile: Option<&str>) -> PathBuf {
    match profile {
        None => conf_dir().join("rules.md"),
        Some(p) => conf_dir().join("rules").join(format!("{p}.md")),
    }
}

/// Черновик правил профиля — по его настройкам (ssh config, куда пушить) и подсказка про MCP.
fn draft_profile(p: &Profile) -> String {
    let mut s = String::new();
    if let Some(cfg) = profile::ssh_config(p) {
        s.push_str(&format!("\
- SSH — только через `ssh`, `scp`, `sftp` профиля: они первые в PATH и берут
  {} (там хосты, порты, known_hosts и ключи). Сам -F и -i не указывай, файлы ключей не открывай и не копируй.
", tilde(&cfg)));
    }
    if !p.remotes.is_empty() {
        s.push_str(&format!("- git: push только в {} (адрес, порт и ключ — из ssh профиля).\n", p.remotes.join(", ")));
    }
    // MCP бота/проекта подключают сами агенты; общие для всех аккаунтов — `nest mcp add` (mcpsync.rs)
    s.push_str(&format!("\
- MCP-серверы: только для этого бота или проекта — `claude mcp add -s project …` в его папке (.mcp.json;
  боты профиля — в {}); для всех аккаунтов профиля — `{NAME} mcp add <имя> --profile <профиль> -- <команда>`
  (проверка и вопрос — владельцу; сам `-s user` и config.toml не правь). Токены и ключи MCP вводит владелец: не проси их в чате и не пиши значения в файлы сам —
  оставь имя переменной (env/headers) и скажи владельцу, куда вписать. Кто что подключил — `{NAME} mcp`.
", p.bots));
    s
}

/// Файла правил профиля ещё нет — положить черновик (один раз: пустой файл = «правил нет», не перезаписываем).
/// Дополнениям общих черновик не нужен: нет файла — нет дополнений.
fn ensure(profile: Option<&str>) {
    let Some(p) = profile else { return };
    let f = file(profile);
    if f.exists() {
        return;
    }
    let text = draft_profile(&profile::get(p));
    if let Some(d) = f.parent() { let _ = fs::create_dir_all(d); }
    let _ = fs::write(&f, text);
}

fn read(profile: Option<&str>) -> String {
    ensure(profile);
    fs::read_to_string(file(profile)).unwrap_or_default().trim().to_string()
}

/// Общие правила: системные, потом дополнения этой машины. Локальный файл с тем же заголовком — старая копия общих
/// (раньше они жили там ради nest sync): не добавляем, иначе всё задвоится. Второе — нашлась ли старая копия.
/// Системного файла нет (delyos ещё не установлен) — как раньше: локальный файл и есть общие правила.
fn common(system: &str, local: &str) -> (String, bool) {
    let (system, local) = (system.trim(), local.trim());
    if system.is_empty() {
        return (match local {
            "" => String::new(),
            l if l.starts_with(HEAD) => format!("{l}\n"),
            l => format!("{HEAD} (все агенты этого компьютера)\n\n{l}\n"),
        }, false);
    }
    let old = local.starts_with(HEAD);
    let mut s = format!("{system}\n");
    if !local.is_empty() && !old {
        s.push_str(&format!("\n### Дополнения этой машины\n\n{local}\n"));
    }
    (s, old)
}

/// Старая копия общих правил в ~/.config/nest/rules.md — один раз сказать владельцу (файл не трогаем).
fn note_old_copy() {
    let mark = crate::util::state_dir().join("rules-old-copy");
    if mark.exists() { return; }
    let _ = fs::create_dir_all(crate::util::state_dir());
    let _ = fs::write(&mark, "");
    crate::inbox::add("nest-rules", "общие правила теперь из delyos", &format!(
        "Общие правила агентов теперь из репозитория delyos ({}). В {} — старая копия общих правил (начинается с «{HEAD}»), \
{NAME} её не добавляет. Файл можно удалить или оставить в нём только дополнения этой машины (без этого заголовка).",
        tilde(&system_file()), tilde(&file(None))));
}

fn common_now() -> String {
    let sys = fs::read_to_string(system_file()).unwrap_or_default();
    let (text, old) = common(&sys, &fs::read_to_string(file(None)).unwrap_or_default());
    // старая копия общих правил бывает только у DelyOS (системные правила — из delyos)
    if old && cfg!(feature = "delyos") { note_old_copy(); }
    text
}

/// Что получат агенты профиля: общие правила, потом правила профиля. Пусто — блока нет.
pub fn assemble(profile: &str) -> String {
    let own = read(Some(profile));
    let mut s = common_now();
    if !own.is_empty() {
        if !s.is_empty() { s.push('\n'); }
        s.push_str(&format!("## Правила профиля «{profile}»\n\n{own}\n"));
    }
    s
}

/// Файл глобальной памяти агента в папке аккаунта.
pub fn target(acc: &Account) -> PathBuf {
    acc.config_dir().join(if acc.agent == "codex" { "AGENTS.md" } else { "CLAUDE.md" })
}

/// Убрать наш блок (и одну пустую строку после него); остальное — как было.
fn strip(text: &str) -> String {
    let Some(b) = text.find(BEGIN) else { return text.to_string() };
    let Some(e) = text[b..].find(END).map(|e| b + e + END.len()) else { return text.to_string() };
    let mut rest = &text[e..];
    rest = rest.strip_prefix('\n').unwrap_or(rest);
    rest = rest.strip_prefix('\n').unwrap_or(rest);
    format!("{}{}", &text[..b], rest)
}

fn block(acc: &Account, body: &str) -> String {
    format!("{BEGIN} — собирает {NAME} (аккаунт {}, профиль {}); правь: {NAME} rules [--profile {}]. \
Текст вне блока — твой, {NAME} его не трогает. -->\n{body}{END}\n\n", acc.name, acc.profile, acc.profile)
}

/// Записать блок правил в папку аккаунта (remove — только убрать). Ok(true) — файл изменился.
/// Папки аккаунта нет (агент не установлен, Codex ни разу не запускался) — ничего не создаём.
pub fn sync(acc: &Account, remove: bool) -> Result<bool, String> {
    let dir = acc.config_dir();
    if !dir.is_dir() {
        return Ok(false);
    }
    let f = target(acc);
    let old = crate::iso::read(&f).ok(); // в доме агента — от его имени (iso), как и запись
    let rest = strip(old.as_deref().unwrap_or(""));
    let body = if remove { String::new() } else { assemble(&acc.profile) };
    let new = if body.is_empty() { rest } else { block(acc, &body) + &rest };
    if old.as_deref() == Some(new.as_str()) || (old.is_none() && new.is_empty()) {
        return Ok(false);
    }
    if new.trim().is_empty() {
        // в файле был только наш блок
        let _ = crate::iso::remove(&f);
        return Ok(true);
    }
    if crate::iso::owner_of(&f).is_some() {
        crate::iso::write(&f, &new).map_err(|e| format!("{}: {e}", f.display()))?;
        return Ok(true);
    }
    let tmp = f.with_extension("md.nest-tmp");
    fs::write(&tmp, &new).and_then(|_| fs::rename(&tmp, &f)).map_err(|e| format!("{}: {e}", f.display()))?;
    Ok(true)
}

/// Пересобрать у всех аккаунтов; печатает, что поменялось.
pub fn sync_all(remove: bool) -> i32 {
    let mut code = 0;
    for acc in profile::accounts() {
        match sync(&acc, remove) {
            Ok(true) => println!("правила: {} ({})", tilde(&target(&acc)), acc.name),
            Ok(false) => {}
            Err(e) => { eprintln!("{NAME}: {e}"); code = 1; }
        }
        if acc.agent == "codex" && acc.config_dir().join("AGENTS.override.md").is_file() {
            eprintln!("внимание: {} есть AGENTS.override.md — Codex читает его вместо AGENTS.md", tilde(&acc.config_dir()));
        }
    }
    code
}

/// `nest rules [--profile П]` — открыть файл в $EDITOR (нет — nano), потом пересобрать.
/// `nest rules show [--profile П]` — что получат агенты профиля. `nest rules sync` — только пересобрать.
pub fn cli(rest: &[&str]) -> i32 {
    let mut show = false;
    let mut sync_only = false;
    let mut prof: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        match (rest[i], rest.get(i + 1)) {
            ("show", _) => show = true,
            ("sync", _) => sync_only = true,
            ("--profile", Some(p)) => { prof = Some(p.to_string()); i += 1; }
            (k, _) => { eprintln!("{NAME}: rules: не знаю «{k}»"); return 2; }
        }
        i += 1;
    }
    if let Some(p) = &prof {
        if !profile::exists(p) { eprintln!("{NAME}: нет профиля «{p}»"); return 1; }
    }
    if sync_only {
        return sync_all(false);
    }
    if show {
        let p = prof.unwrap_or_else(profile::current);
        println!("# общие: {} (из delyos) + дополнения {}\n# профиля {p}: {}\n", tilde(&system_file()), tilde(&file(None)), tilde(&file(Some(&p))));
        let text = assemble(&p);
        print!("{}", if text.is_empty() { "(правил нет)\n".into() } else { text });
        let accs: Vec<String> = profile::accounts().into_iter().filter(|a| a.profile == p)
            .map(|a| tilde(&target(&a))).collect();
        println!("\n# куда пишется: {}", if accs.is_empty() { "—".into() } else { accs.join(", ") });
        return 0;
    }
    let f = file(prof.as_deref());
    ensure(prof.as_deref());
    if prof.is_none() {
        println!("общие правила — из delyos: {} (в репозитории files/nest/rules.md, меняются через git)", tilde(&system_file()));
        println!("сейчас правишь дополнения этой машины: {}", tilde(&f));
        let _ = fs::create_dir_all(conf_dir());
    }
    if edit(&f) != 0 { return 1; }
    let code = sync_all(false);
    println!("{} — пересобрано (что изменилось — выше)", tilde(&f));
    code
}

/// Открыть файл в $VISUAL/$EDITOR (нет — nano). 0 — редактор отработал.
pub fn edit(f: &std::path::Path) -> i32 {
    let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "nano".into());
    // $EDITOR может быть с аргументами («code -w») — через sh
    match std::process::Command::new("sh").arg("-c").arg(format!("{editor} \"$0\"")).arg(f).status() {
        Ok(_) => 0,
        Err(e) => { eprintln!("{NAME}: {editor}: {e}"); 1 }
    }
}

/// Для экрана профилей: файл правил профиля и сколько в нём непустых строк.
pub fn summary(profile: &str) -> (String, usize) {
    let f = file(Some(profile));
    let n = fs::read_to_string(&f).map(|t| t.lines().filter(|l| !l.trim().is_empty()).count()).unwrap_or(0);
    (tilde(&f), n)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn common_rules() {
        let sys = "## Общие правила (все агенты этого компьютера)\n\n- a\n";
        // только системные
        assert_eq!(common(sys, ""), ("## Общие правила (все агенты этого компьютера)\n\n- a\n".into(), false));
        // + дополнения этой машины после них
        let (t, old) = common(sys, "- b\n");
        assert!(!old && t.ends_with("\n### Дополнения этой машины\n\n- b\n") && t.starts_with(sys), "{t}");
        // старая копия общих (тот же заголовок) — не дублируется
        assert_eq!(common(sys, "## Общие правила (все агенты этого компьютера)\n\n- a\n- c\n"), (sys.into(), true));
        // системного нет — как раньше
        assert_eq!(common("", "- b"), ("## Общие правила (все агенты этого компьютера)\n\n- b\n".into(), false));
        assert_eq!(common("", "## Общие правила\n- b"), ("## Общие правила\n- b\n".into(), false));
        assert_eq!(common("", " \n"), (String::new(), false));
    }
    #[test]
    #[cfg(feature = "delyos")] // files/nest/rules.md — в delyos
    fn repo_rules_head() {
        // files/nest/rules.md начинается с HEAD — иначе по нему не узнать старую копию
        assert!(include_str!("../../../files/nest/rules.md").starts_with(HEAD));
    }
}
