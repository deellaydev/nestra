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
    /// Флаги «auto mode» — для воркеров ботов (правило владельца): агент работает сам, опасное всё
    /// равно останавливается. Claude — классификатор auto mode; Codex — песочница workspace-write и
    /// одобрение по запросу (так раньше раскрывался --full-auto, в 0.174 его уже нет). Пропуск
    /// разрешений (bypassPermissions, --dangerously-bypass-…, --yolo) — никогда.
    fn auto_flags(&self) -> &'static str {
        match self {
            Kind::Claude => " --permission-mode auto",
            Kind::Codex => " --sandbox workspace-write --ask-for-approval on-request",
            Kind::Cmd(_) => "",
        }
    }
    /// Команда для нового разговора; prompt — первое сообщение (для своей команды не нужен);
    /// auto — в auto mode (воркер бота).
    pub fn start(&self, prompt: &str, auto: bool) -> String {
        let flags = if auto { self.auto_flags() } else { "" };
        let with = |bin: &str| {
            if prompt.trim().is_empty() { format!("{bin}{flags}") } else { format!("{bin}{flags} {}", sh_quote(prompt.trim())) }
        };
        match self {
            Kind::Claude => with("ccs"),
            Kind::Codex => with("cxs"),
            Kind::Cmd(c) => c.clone(),
        }
    }
    /// Команда, чтобы продолжить тот же разговор; None — продолжить нельзя (своя команда).
    /// Режим разрешений при --resume не наследуется — у воркера его надо передать снова.
    pub fn resume(&self, session: &str, auto: bool) -> Option<String> {
        let safe = !session.is_empty() && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let flags = if auto { self.auto_flags() } else { "" };
        match self {
            Kind::Claude if safe => Some(format!("ccs{flags} --resume {session}")),
            // cxs resume … → codex resume --no-daemon …: флаги — после resume
            Kind::Codex if safe => Some(format!("cxs resume{flags} {session}")),
            _ => None,
        }
    }
}

/// Строка для sh в одинарных кавычках.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}
