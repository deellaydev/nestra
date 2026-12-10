// Какие агенты умеет nest: как запустить, как продолжить разговор, как называется процесс.
// Новый агент = новая ветка здесь; остальной код спрашивает только этот модуль.
//
//   claude — Claude Code через ccs (лимит памяти), статусы — хуки ~/.claude/settings.json
//   codex  — Codex (OpenAI) через cxs (лимит памяти), статусы — хуки ~/.codex/hooks.json
//   любая другая строка — своя команда (aider, gemini, htop…): статуса по хукам нет,
//           nest судит по активности окна (что-то печатается — «работает», иначе «тихо»)

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Claude,
    Codex,
    Cmd(String),
}

pub const CHOICES: [&str; 3] = ["claude", "codex", "своя команда"];

impl Kind {
    pub fn parse(s: &str) -> Kind {
        match s.trim() {
            "" | "claude" => Kind::Claude, // старые записи реестра — без поля agent
            "codex" => Kind::Codex,
            other => Kind::Cmd(other.strip_prefix("cmd:").unwrap_or(other).to_string()),
        }
    }
    /// Как хранится в реестре.
    pub fn key(&self) -> String {
        match self {
            Kind::Claude => "claude".into(),
            Kind::Codex => "codex".into(),
            Kind::Cmd(c) => format!("cmd:{c}"),
        }
    }
    /// Как называть агента человеку: в плашке списка и в заголовке.
    pub fn title(&self) -> &str {
        match self {
            Kind::Claude => "Claude",
            Kind::Codex => "Codex",
            Kind::Cmd(_) => "команда",
        }
    }
    /// Цвет плашки агента (ключ из ~/.config/nest/colors): сразу видно, где кто.
    pub fn color_key(&self) -> &'static str {
        match self {
            Kind::Claude => "accent2",
            Kind::Codex => "cyan",
            Kind::Cmd(_) => "muted",
        }
    }
    /// Имя процесса агента (/proc/<pid>/comm) — по нему хук находит агента и проверяет, жив ли он.
    pub fn proc_name(&self) -> Option<&'static str> {
        match self {
            Kind::Claude => Some("claude"),
            Kind::Codex => Some("codex"),
            Kind::Cmd(_) => None,
        }
    }
    /// Есть ли статусы по хукам (иначе — по активности окна).
    pub fn has_hooks(&self) -> bool {
        !matches!(self, Kind::Cmd(_))
    }
    /// Флаги запуска: доверие папке dir (Codex; Claude — util::trust в .claude.json аккаунта) и, если
    /// auto, «auto mode» — для воркеров ботов (правило владельца): агент работает сам, опасное всё
    /// равно останавливается. Claude — классификатор auto mode; Codex — песочница workspace-write,
    /// одобрение по запросу и проверяющий auto_review вместо человека (= «Approve for me» в /status;
    /// документированный аналог auto mode, codex 0.174). Пропуск разрешений (bypassPermissions,
    /// --dangerously-bypass-…, --yolo, approval never) — никогда.
    /// compact — окно авто-сжатия в токенах (0 — стандарт агента): `compact_for`;
    /// model — модель (nest new --model, проверена valid_model; пусто — по умолчанию агента).
    fn flags(&self, auto: bool, dir: &str, compact: u64, model: &str) -> String {
        let m = if model.is_empty() { String::new() } else { format!(" --model {}", sh_quote(model)) };
        let f = self.flags_mode(auto, dir, compact);
        if matches!(self, Kind::Cmd(_)) { f } else { f + &m }
    }
    fn flags_mode(&self, auto: bool, dir: &str, compact: u64) -> String {
        match self {
            Kind::Claude => {
                let mut f = if auto { " --permission-mode auto".to_string() } else { String::new() };
                // флаг, а не env: виден в ps, проходит через ccs ("$@") и при --resume (claude 2.1.332)
                if compact > 0 { f.push_str(&format!(" --autocompact {compact}")); }
                f
            }
            Kind::Codex => {
                // -c, а не запись в config.toml аккаунта: на этот запуск, файл владельца не трогаем.
                // Таблицей целиком: в точечном ключе (projects."<путь>".…) codex режет путь по точкам (.wt).
                // Ключи — путь как есть и настоящий (ссылки раскрыты): на случай, если codex сверяет cwd без ссылок.
                let mut keys = vec![dir.to_string()];
                if let Ok(real) = std::fs::canonicalize(dir) {
                    let real = real.to_string_lossy().into_owned();
                    if real != dir { keys.push(real); }
                }
                let table: Vec<String> = keys.iter()
                    .map(|k| format!("\"{}\"={{trust_level=\"trusted\"}}", k.replace('\\', "\\\\").replace('"', "\\\"")))
                    .collect();
                let mut f = format!(" -c {}", sh_quote(&format!("projects={{{}}}", table.join(","))));
                if auto {
                    f.push_str(" --sandbox workspace-write --ask-for-approval on-request -c approvals_reviewer=auto_review");
                }
                if compact > 0 { f.push_str(&format!(" -c model_auto_compact_token_limit={compact}")); }
                f
            }
            _ => String::new(),
        }
    }
    /// Команда для нового разговора в папке dir; prompt — первое сообщение (для своей команды не нужен);
    /// auto — в auto mode (воркер бота).
    pub fn start(&self, prompt: &str, auto: bool, dir: &str, compact: u64, model: &str) -> String {
        let flags = self.flags(auto, dir, compact, model);
        let with = |bin: &str| {
            if prompt.trim().is_empty() { format!("{bin}{flags}") } else { format!("{bin}{flags} {}", sh_quote(prompt.trim())) }
        };
        match self {
            Kind::Claude => with(CCS),
            Kind::Codex => with(CXS),
            Kind::Cmd(c) => c.clone(),
        }
    }
    /// Команда, чтобы продолжить тот же разговор; None — продолжить нельзя (своя команда).
    /// Режим разрешений при --resume не наследуется — у воркера его надо передать снова.
    pub fn resume(&self, session: &str, auto: bool, dir: &str, compact: u64, model: &str) -> Option<String> {
        let safe = !session.is_empty() && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let flags = self.flags(auto, dir, compact, model);
        match self {
            Kind::Claude if safe => Some(format!("{CCS}{flags} --resume {session}")),
            // cxs resume … → codex resume --no-daemon …: флаги — после resume
            Kind::Codex if safe => Some(format!("{CXS} resume{flags} {session}")),
            _ => None,
        }
    }
}

/// Модель агента (nest new --model): Claude — alias (opus, sonnet, haiku, fable) или полный id claude-*,
/// Codex — gpt-*. kind None — любой из этих (служба iso проверяет до того, как узнает агента).
pub fn valid_model(m: &str, kind: Option<&Kind>) -> bool {
    let id = |p: &str| m.strip_prefix(p).is_some_and(|r| !r.is_empty() && m.len() <= 64
        && r.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.'));
    let claude = ["opus", "sonnet", "haiku", "fable"].contains(&m) || id("claude-");
    match kind {
        Some(Kind::Claude) => claude,
        Some(Kind::Codex) => id("gpt-"),
        Some(Kind::Cmd(_)) => false,
        None => claude || id("gpt-"),
    }
}

/// Окно авто-сжатия разговора (токены; 0 — стандарт агента): ботам — `nest config compact-bot`
/// (по умолчанию 200000: бот живёт в одной сессии днями, а каждый ответ перечитывает весь контекст),
/// остальным — `compact-worker` (по умолчанию стандарт).
pub fn compact_for(bot: bool) -> u64 {
    let (key, def) = if bot { ("compact-bot", 200_000) } else { ("compact-worker", 0) };
    crate::autosleep::get(key).and_then(|v| parse_compact(&v)).unwrap_or(def)
}

/// «200000», «200k», «1m», «off»/«0» → токены; меньше 100k Claude Code не принимает — None.
pub fn parse_compact(v: &str) -> Option<u64> {
    let v = v.trim().to_lowercase();
    if v == "off" || v == "0" { return Some(0); }
    let (n, mul) = if let Some(n) = v.strip_suffix('k') { (n, 1_000) } else if let Some(n) = v.strip_suffix('m') { (n, 1_000_000) } else { (v.as_str(), 1) };
    n.trim().parse::<u64>().ok().map(|n| n * mul).filter(|&n| n >= 100_000)
}

/// Строка для sh в одинарных кавычках.
/// Запуск агента: на DelyOS — ccs/cxs (лимит памяти, вход setup-token, Codex без фонового сервера), у людей —
/// сами claude/codex. shortcut: без лимита памяти у людей; свой лимит — когда nestd станет запускать агентов сам.
pub const CCS: &str = if cfg!(feature = "delyos") { "ccs" } else { "claude" };
pub const CXS: &str = if cfg!(feature = "delyos") { "cxs" } else { "codex" };

pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::Kind;
    /// Команда как на DelyOS (ccs/cxs) — ожидания в тестах написаны так.
    fn as_delyos(c: String) -> String {
        if let Some(r) = c.strip_prefix(super::CCS) { return format!("ccs{r}"); }
        c.strip_prefix(super::CXS).map(|r| format!("cxs{r}")).unwrap_or(c)
    }
    #[test]
    fn codex_trust_and_auto() {
        let d = "/nonexistent/a.wt/x\"y";
        let s = as_delyos(Kind::Codex.start("", false, d, 0, ""));
        assert_eq!(s, r#"cxs -c 'projects={"/nonexistent/a.wt/x\"y"={trust_level="trusted"}}'"#);
        let r = as_delyos(Kind::Codex.resume("abc-1", true, "/p", 0, "").unwrap());
        assert_eq!(r, "cxs resume -c 'projects={\"/p\"={trust_level=\"trusted\"}}' --sandbox workspace-write \
                       --ask-for-approval on-request -c approvals_reviewer=auto_review abc-1");
        // Claude: доверие — util::trust, флагов без auto нет
        assert_eq!(as_delyos(Kind::Claude.start("", false, "/p", 0, "")), "ccs");
        assert_eq!(as_delyos(Kind::Claude.resume("a", true, "/p", 0, "").unwrap()), "ccs --permission-mode auto --resume a");
        for f in ["bypass", "dangerously", "yolo", "never", "danger-full-access"] {
            assert!(!r.contains(f));
        }
    }

    #[test]
    fn model_flags() {
        use super::valid_model;
        // Claude: --model перед задачей и перед --resume; Codex: после resume, перед id
        assert_eq!(as_delyos(Kind::Claude.start("hi", true, "/p", 0, "opus")), "ccs --permission-mode auto --model 'opus' 'hi'");
        assert_eq!(as_delyos(Kind::Claude.resume("a", false, "/p", 0, "claude-sonnet-5-5").unwrap()), "ccs --model 'claude-sonnet-5-5' --resume a");
        assert!(as_delyos(Kind::Codex.resume("b", false, "/p", 0, "gpt-6.2-sol").unwrap()).ends_with(" --model 'gpt-6.2-sol' b"));
        assert_eq!(Kind::Cmd("htop".into()).start("", false, "/p", 0, "opus"), "htop");
        // вместе со сжатием бота: оба флага
        assert_eq!(as_delyos(Kind::Claude.resume("a", false, "/p", 200_000, "sonnet").unwrap()), "ccs --autocompact 200000 --model 'sonnet' --resume a");
        for ok in ["opus", "sonnet", "haiku", "fable", "claude-opus-5-5", "claude-haiku-4-5-20251001"] {
            assert!(valid_model(ok, Some(&Kind::Claude)) && valid_model(ok, None), "{ok}");
        }
        assert!(valid_model("gpt-6.2-sol", Some(&Kind::Codex)) && valid_model("gpt-5", None));
        for bad in ["", "gpt", "claude-", "Opus", "opus;id", "claude-x y", "claude-$(id)", "o3", "../x", "claude-a'b"] {
            assert!(!valid_model(bad, None), "{bad}");
        }
        assert!(!valid_model("opus", Some(&Kind::Codex)) && !valid_model("gpt-5", Some(&Kind::Claude)));
        assert!(!valid_model(&format!("claude-{}", "a".repeat(60)), None));
    }

    #[test]
    fn compact_window() {
        // бот: окно и при запуске, и при --resume; воркер (0) — без флага
        assert_eq!(as_delyos(Kind::Claude.start("привет", false, "/p", 200_000, "")), "ccs --autocompact 200000 'привет'");
        assert_eq!(as_delyos(Kind::Claude.resume("a", false, "/p", 200_000, "").unwrap()), "ccs --autocompact 200000 --resume a");
        assert_eq!(as_delyos(Kind::Claude.resume("a", true, "/p", 0, "").unwrap()), "ccs --permission-mode auto --resume a");
        let r = as_delyos(Kind::Codex.resume("b", false, "/p", 150_000, "").unwrap());
        assert!(r.starts_with("cxs resume ") && r.ends_with(" -c model_auto_compact_token_limit=150000 b"), "{r}");
        assert!(!as_delyos(Kind::Codex.start("", true, "/p", 0, "")).contains("compact"));
        assert_eq!(Kind::Cmd("htop".into()).start("", false, "/p", 200_000, ""), "htop");
        assert_eq!(super::parse_compact("200k"), Some(200_000));
        assert_eq!(super::parse_compact("1M"), Some(1_000_000));
        assert_eq!(super::parse_compact("150000"), Some(150_000));
        assert_eq!(super::parse_compact("off"), Some(0));
        assert_eq!(super::parse_compact("50k"), None);
        assert_eq!(super::parse_compact("abc"), None);
    }
}
