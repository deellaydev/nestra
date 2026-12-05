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
    fn flags(&self, auto: bool, dir: &str) -> String {
        match self {
            Kind::Claude if auto => " --permission-mode auto".into(),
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
                f
            }
            _ => String::new(),
        }
    }
    /// Команда для нового разговора в папке dir; prompt — первое сообщение (для своей команды не нужен);
    /// auto — в auto mode (воркер бота).
    pub fn start(&self, prompt: &str, auto: bool, dir: &str) -> String {
        let flags = self.flags(auto, dir);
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
    pub fn resume(&self, session: &str, auto: bool, dir: &str) -> Option<String> {
        let safe = !session.is_empty() && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let flags = self.flags(auto, dir);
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

#[cfg(test)]
mod tests {
    use super::Kind;
    #[test]
    fn codex_trust_and_auto() {
        let d = "/nonexistent/a.wt/x\"y";
        let s = Kind::Codex.start("", false, d);
        assert_eq!(s, r#"cxs -c 'projects={"/nonexistent/a.wt/x\"y"={trust_level="trusted"}}'"#);
        let r = Kind::Codex.resume("abc-1", true, "/p").unwrap();
        assert_eq!(r, "cxs resume -c 'projects={\"/p\"={trust_level=\"trusted\"}}' --sandbox workspace-write \
                       --ask-for-approval on-request -c approvals_reviewer=auto_review abc-1");
        // Claude: доверие — util::trust, флагов без auto нет
        assert_eq!(Kind::Claude.start("", false, "/p"), "ccs");
        assert_eq!(Kind::Claude.resume("a", true, "/p").unwrap(), "ccs --permission-mode auto --resume a");
        for f in ["bypass", "dangerously", "yolo", "never", "danger-full-access"] {
            assert!(!r.contains(f));
        }
    }
}
