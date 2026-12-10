// Каталог доступов профиля — без секретов (решение владельца 9 декабря): куда и как агенту профиля войти
// (staging, база, панель) — адрес, способ входа (ssh-алиас, glab, браузер владельца, nest mcp), права, кто выдал.
// Источник — у владельца: ~/.config/nest/access/<профиль>.md (`nest profile access <п>`). Агентам — копия при
// запуске (profile::env): изолированному — <дом агента>/.nest/access.md (от его имени, 644), остальным —
// ~/.local/share/nest/profiles/<п>/access.md; путь — в NEST_ACCESS. Не @-импорт: читается, только когда нужен.
// Похоже на секрет — не раздаём (остаётся прошлая чистая копия), владельцу — номера строк, без значений.
use crate::util::NAME;
use crate::util::tilde;
use std::fs;
use std::path::PathBuf;

fn draft() -> String { format!("# Доступы профиля — БЕЗ СЕКРЕТОВ
<!-- Агенты профиля читают это, когда нужен доступ к сервису. Пароли, токены и ключи сюда нельзя: {NAME} не раздаст
файл, если найдёт похожее на секрет. Где лежит секрет — можно (ssh-алиас, glab профиля, {NAME} mcp, «спроси владельца»).

## <сервис>
- адрес: …
- как войти: (ssh-алиас / glab / браузер владельца / {NAME} mcp …)
- права: …
- кто выдал, когда: …
-->
") }

pub fn file(profile: &str) -> PathBuf {
    crate::rules::conf_dir().join("access").join(format!("{profile}.md"))
}

/// Копия для агентов профиля (её путь — NEST_ACCESS).
pub fn target(profile: &str) -> PathBuf {
    match crate::profile::agent_dir(profile) {
        Some(a) => a.join(".nest/access.md"),
        None => crate::util::data_dir().join("profiles").join(profile).join("access.md"),
    }
}

/// Строки, похожие на секрет: (номер с 1, что нашлось). Значение не возвращаем — его не показываем.
pub fn secrets(text: &str) -> Vec<(usize, &'static str)> {
    text.lines().enumerate().filter_map(|(i, l)| secret_kind(l).map(|k| (i + 1, k))).collect()
}

fn secret_kind(line: &str) -> Option<&'static str> {
    if line.contains("-----BEGIN") { return Some("приватный ключ"); }
    let tok = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    // известные префиксы токенов — с начала слова, дальше ≥ 8 знаков токена
    for pre in ["glpat-", "ghp_", "gho_", "ghs_", "github_pat_", "sk-", "xoxb-", "xoxp-", "AKIA"] {
        for (i, _) in line.match_indices(pre) {
            let before = line[..i].chars().next_back();
            let body = line[i + pre.len()..].chars().take_while(|&c| tok(c)).count();
            if !before.is_some_and(|c| c.is_alphanumeric()) && body >= 8 { return Some("токен"); }
        }
    }
    // «пароль: значение» — значение одним словом (фраза «пароль у владельца» — не секрет)
    let low = line.to_lowercase();
    for kw in ["password", "passwd", "пароль", "token", "токен", "secret", "секрет", "api_key", "api-key", "apikey"] {
        for (i, _) in low.match_indices(kw) {
            if low[..i].chars().next_back().is_some_and(char::is_alphabetic) { continue; }
            let rest = low[i + kw.len()..].trim_start_matches(char::is_alphabetic).trim_start();
            let Some(v) = rest.strip_prefix([':', '=']) else { continue };
            let v = v.trim().trim_matches(['"', '\'', '`']);
            let placeholder = v.starts_with(['<', '(', '$', '…', '.', '*']) || v.is_empty();
            if !placeholder && v.chars().count() >= 6 && !v.contains(char::is_whitespace) { return Some("пароль или ключ"); }
        }
    }
    // длинное base64/hex: ≥ 32 подряд; hex — целиком, base64 — с большими, малыми и цифрами (не путь и не слово)
    let b64 = |c: char| c.is_ascii_alphanumeric() || "+/=_-".contains(c);
    for run in line.split(|c: char| !b64(c)).filter(|r| r.len() >= 32) {
        let has = |f: fn(&char) -> bool| run.chars().any(|c| f(&c));
        if run.chars().all(|c| c.is_ascii_hexdigit())
            || (has(char::is_ascii_uppercase) && has(char::is_ascii_lowercase) && has(char::is_ascii_digit)) {
            return Some("длинная строка как ключ (base64/hex)");
        }
    }
    None
}

fn report(profile: &str, bad: &[(usize, &str)]) -> String {
    let lines: Vec<String> = bad.iter().map(|(n, k)| format!("строка {n} — {k}")).collect();
    format!("{}: похоже на секрет ({}). Агентам не раздаю; убери значение (оставь, где оно лежит: ssh-алиас, glab, \
{NAME} mcp, «спроси владельца») — {NAME} profile access {profile}", tilde(&file(profile)), lines.join("; "))
}

/// Раздать копию агентам профиля, если источник есть и изменился. Секреты — Err (и один раз — «Нужно тебе»).
pub fn sync(profile: &str) -> Result<bool, String> {
    let Ok(src) = fs::read_to_string(file(profile)) else { return Ok(false) };
    let mark = crate::util::state_dir().join(format!("access-{profile}.bad"));
    let bad = secrets(&src);
    if !bad.is_empty() {
        let msg = report(profile, &bad);
        // при каждом запуске агента — но владельцу пишем, только если находка новая
        if fs::read_to_string(&mark).ok().as_deref() != Some(msg.as_str()) {
            let _ = fs::create_dir_all(crate::util::state_dir());
            let _ = fs::write(&mark, &msg);
            crate::inbox::add(&format!("{NAME}-access"), "каталог доступов: похоже на секрет", &msg);
        }
        return Err(msg);
    }
    let _ = fs::remove_file(&mark);
    let t = target(profile);
    if crate::iso::read(&t).ok().as_deref() == Some(src.as_str()) { return Ok(false); }
    // в доме изолированного агента — от его имени (iso::sh), иначе обычный sh
    crate::iso::sh(&t, "mkdir -p -- \"${1%/*}\" && cat > \"$1.nest-tmp\" && chmod 644 \"$1.nest-tmp\" && mv -f -- \"$1.nest-tmp\" \"$1\"",
                   &[&t], Some(src.as_bytes())).map_err(|e| format!("{}: {e}", t.display()))?;
    Ok(true)
}

/// `nest profile access <п>` — черновик (если файла нет), редактор, проверка, раздача.
pub fn cli(profile: &str) -> i32 {
    if !crate::profile::exists(profile) { eprintln!("{NAME}: нет профиля «{profile}»"); return 1; }
    let f = file(profile);
    if !f.exists() {
        if let Some(d) = f.parent() { let _ = fs::create_dir_all(d); }
        let _ = fs::write(&f, draft());
    }
    if crate::rules::edit(&f) != 0 { return 1; }
    match sync(profile) {
        Ok(_) => { println!("{} — агенты профиля получат копию при запуске ({})", tilde(&f), tilde(&target(profile))); 0 }
        Err(e) => { eprintln!("{NAME}: {e}"); 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_caught() {
        for s in ["-----BEGIN OPENSSH PRIVATE KEY-----", "token: glpat-AbCdEf1234567890xyz", "- ghp_0123456789abcdefghij",
                  "github_pat_11ABCDEFG0123456789_abc", "ключ sk-ant-api03-abcdefghijk", "xoxb-1234-5678-abcdef",
                  "AKIAIOSFODNN7EXAMPLE", "- пароль: Hunter2xyz", "DB_PASSWORD=s3cr3t!", "api_key = \"abcdef123\"",
                  "secret: q1w2e3r4t5", "sha 0123456789abcdef0123456789abcdef01234567",
                  "dGhpcyBpcyBhIHNlY3JldCBrZXkgZm9yIHRlc3Rz1234"] {
            assert!(secret_kind(s).is_some(), "не поймал: {s}");
        }
    }

    #[test]
    fn plain_text_passes() {
        assert!(secrets(&draft()).is_empty(), "черновик");
        let ok = "## staging\n- адрес: https://staging.example.com/admin/dashboard/settings\n\
                  - как войти: ssh-алиас `stage`, glab профиля, браузер владельца\n- пароль: у владельца, спроси\n\
                  - токен: в nest mcp (переменная $GITLAB_TOKEN)\n- права: только чтение (task-runner, ask-me)\n\
                  - кто выдал, когда: Иван, 2026-12-09\n- путь: ~/profiles/neorbia/projects/some-long-project-name/docs\n\
                  - tokens: <в glab>\n";
        assert_eq!(secrets(ok), vec![]);
        // номер строки — без значения
        let bad = secrets("# x\n\n- пароль: Hunter2xyz\n");
        assert_eq!(bad, vec![(3, "пароль или ключ")]);
        assert!(!report("p", &bad).contains("Hunter2xyz"));
    }

    #[test]
    fn sync_only_clean() {
        let base = std::env::temp_dir().join(format!("nest-access-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        // только эта проверка трогает XDG_*: подменяем на временные папки
        std::env::set_var("XDG_CONFIG_HOME", base.join("conf"));
        std::env::set_var("XDG_DATA_HOME", base.join("data"));
        std::env::set_var("XDG_STATE_HOME", base.join("state"));
        let p = "deellay";
        assert_eq!(sync(p), Ok(false), "нет источника — ничего");
        fs::create_dir_all(file(p).parent().unwrap()).unwrap();
        fs::write(file(p), "## stage\n- адрес: x\n").unwrap();
        assert_eq!(sync(p), Ok(true));
        assert_eq!(fs::read_to_string(target(p)).unwrap(), "## stage\n- адрес: x\n");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(target(p)).unwrap().permissions().mode() & 0o777, 0o644);
        assert_eq!(sync(p), Ok(false), "не изменился — не пишем");
        // секрет — не раздаём, прошлая чистая копия остаётся
        fs::write(file(p), "## stage\n- пароль: Hunter2xyz\n").unwrap();
        assert!(sync(p).is_err());
        assert_eq!(fs::read_to_string(target(p)).unwrap(), "## stage\n- адрес: x\n");
        let _ = fs::remove_dir_all(&base);
    }
}
