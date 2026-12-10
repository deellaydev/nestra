// Рабочие пространства: создать (в папке или в новом git worktree), открыть окно, закрыть.
use crate::util::NAME;
use crate::reg::{self, Ws};
use crate::tmux;
use crate::util::{expand, now, trust};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

/// Имя пойдёт в tmux и в имя ветки: буквы, цифры, «-», «_».
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= 40
        && name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

fn git(dir: &str, args: &[&str]) -> Result<String, String> {
    // в доме изолированного агента — от его имени (worktree — его файлы)
    let out = crate::iso::command(std::path::Path::new(dir), "git", &[]).arg("-C").arg(dir).args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Отдельная копия репозитория для задачи: <repo>.wt/<имя> на ветке nest/<имя>. Возвращает (основное дерево, копия).
fn worktree(dir: &str, name: &str) -> Result<(String, String), String> {
    let root = git(dir, &["rev-parse", "--show-toplevel"]).map_err(|_| format!("{dir} — не git-репозиторий"))?;
    let path = format!("{root}.wt/{name}");
    if std::path::Path::new(&path).exists() {
        return Ok((root, path)); // уже есть — продолжаем в нём
    }
    let branch = format!("{}/{name}", crate::util::NAME);
    let has_branch = git(&root, &["rev-parse", "--verify", "--quiet", &branch]).is_ok();
    if has_branch {
        git(&root, &["worktree", "add", &path, &branch])?;
    } else {
        git(&root, &["worktree", "add", "-b", &branch, &path])?;
    }
    Ok((root, path))
}

/// Строка `.worktreeinclude` → путь внутри репозитория (без «./» и «/» в конце) или причина отказа.
fn rel_path(s: &str) -> Result<String, &'static str> {
    let p = s.trim().trim_start_matches("./").trim_end_matches('/');
    if s.trim().starts_with('/') || p.starts_with('~') { return Err("абсолютный путь"); }
    if p.starts_with(':') { return Err("магия pathspec «:» не поддерживается"); }
    if p.split('/').any(|c| c == "..") { return Err("выход за репозиторий"); }
    if p.split('/').any(|c| c == ".git") { return Err("внутренности .git"); }
    if p.is_empty() || p == "." { return Err("весь репозиторий"); }
    Ok(p.to_string())
}

/// Разбор `.worktreeinclude`: (что копировать — пути/глобы, на что ссылаться — папки, отказы «строка — причина»).
/// Строки: `# комментарий`, путь или глоб (копия gitignored-файлов), `link: папка` (симлинк на основное дерево).
fn parse_include(text: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let (mut copy, mut link, mut bad) = (vec![], vec![], vec![]);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (is_link, p) = match line.strip_prefix("link:") { Some(r) => (true, r), None => (false, line) };
        match rel_path(p) {
            Ok(p) if is_link && p.contains(['*', '?', '[']) => bad.push(format!("{line} (у link: — без глобов)")),
            Ok(p) if is_link => link.push(p),
            Ok(p) => copy.push(p),
            Err(why) => bad.push(format!("{line} ({why})")),
        }
    }
    (copy, link, bad)
}

/// Копия/ссылки по `.worktreeinclude` (stdin — строки «c<TAB>путь» / «l<TAB>путь»). От владельца файлов (iso::sh).
/// Ссылки — отказ: и сам файл-ссылка, и путь, уходящий через ссылку-папку за пределы репозитория (realpath).
/// Уже есть в копии (worktree продолжаем) — не трогаем. cp -p — права те же (секреты остаются 600).
const INCLUDE_SH: &str = r#"src=$(realpath -e -- "$1") && dst=$(realpath -e -- "$2") || exit 1
while IFS= read -r line; do
  k=${line%%	*}; f=${line#*	}
  [ -e "$src/$f" ] || [ -L "$src/$f" ] || continue
  if [ -L "$src/$f" ]; then echo "! $f (ссылка)"; continue; fi
  case $(realpath -e -- "$src/$f") in "$src"/*) ;; *) echo "! $f (выход за репозиторий)"; continue;; esac
  [ -e "$dst/$f" ] || [ -L "$dst/$f" ] && continue
  d=$(dirname -- "$dst/$f"); mkdir -p -- "$d" || continue
  case $(realpath -e -- "$d")/ in "$dst"/*) ;; *) echo "! $f (выход за копию)"; continue;; esac
  case $k in
    c) if [ -f "$src/$f" ]; then cp -p -- "$src/$f" "$dst/$f" && echo "c $f"; else echo "! $f (не файл)"; fi ;;
    l) if [ -d "$src/$f" ]; then ln -s -- "$src/$f" "$dst/$f" && echo "l $f"; else echo "! $f (не папка)"; fi ;;
  esac
done
"#;

/// `.worktreeinclude` основного дерева root → в копию wt: gitignored-файлы — копией, `link:` — симлинком.
/// Возвращает строку для вывода `nest new` («скопировано: …; ссылки: …; отказ: …»); нет файла — пусто.
fn include(root: &str, wt: &str) -> String {
    use std::path::Path;
    let text = match crate::iso::sh(Path::new(root), "cat -- \"$1\"", &[&Path::new(root).join(".worktreeinclude")], None) {
        Ok(t) => String::from_utf8_lossy(&t).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return String::new(),
        Err(e) => return format!(".worktreeinclude: {e}"),
    };
    let (copy, link, mut bad) = parse_include(&text);
    // только реально gitignored и существующие (неотслеживаемые) — git сам разворачивает глобы и папки
    let mut files: Vec<String> = vec![];
    if !copy.is_empty() {
        let mut args = vec!["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--"];
        args.extend(copy.iter().map(String::as_str));
        match git(root, &args) {
            Ok(out) => files = out.split('\0').filter(|f| !f.is_empty() && !f.contains('\n')).map(String::from).collect(),
            Err(e) => bad.push(format!("git ls-files: {e}")),
        }
    }
    let mut input = String::new();
    for (k, list) in [("c", &files), ("l", &link)] {
        for f in list.iter() { input += &format!("{k}\t{f}\n"); }
    }
    let (mut copied, mut linked) = (vec![], vec![]);
    if !input.is_empty() {
        match crate::iso::sh(Path::new(root), INCLUDE_SH, &[Path::new(root), Path::new(wt)], Some(input.as_bytes())) {
            Ok(out) => for l in String::from_utf8_lossy(&out).lines() {
                match l.split_once(' ') {
                    Some(("c", f)) => copied.push(f.to_string()),
                    Some(("l", f)) => linked.push(f.to_string()),
                    Some(("!", r)) => bad.push(r.to_string()),
                    _ => {}
                }
            },
            Err(e) => bad.push(e.to_string()),
        }
    }
    // ссылка в копии должна быть игнорируемой: шаблон «node_modules/» ловит только папку, симлинк — нет,
    // и воркер закоммитил бы его — такую ссылку убираем
    linked.retain(|f| {
        if git(wt, &["check-ignore", "-q", "--", f]).is_ok() { return true; }
        let _ = crate::iso::sh(Path::new(wt), "rm -f -- \"$1\"", &[&Path::new(wt).join(f)], None);
        bad.push(format!("{f} (ссылка не в .gitignore — пиши «{f}» без «/» в конце)"));
        false
    });
    let list = |v: &[String]| if v.len() > 10 { format!("{}, … (всего {})", v[..10].join(", "), v.len()) } else { v.join(", ") };
    [("скопировано", &copied), ("ссылки", &linked), ("отказ", &bad)].iter()
        .filter(|(_, v)| !v.is_empty()).map(|(t, v)| format!("{t}: {}", list(v))).collect::<Vec<_>>().join("; ")
}

use crate::agents::{sh_quote, Kind};

/// Создать пространство: tmux-сессия, в ней агент (Claude через ccs, Codex через cxs — с лимитом
/// памяти, или своя команда); после выхода агента остаётся обычный bash в той же папке.
/// prompt — первое сообщение агенту (для своей команды — не нужен).
/// profile — чьё пространство; account — аккаунт агента (пусто — подходящий из профиля);
/// dir пусто — папка проектов профиля. parent — бот-хозяин (пусто — ничей).
/// model — модель агента (пусто — по умолчанию у агента); запоминается в реестре для wake.
/// Возвращает (папка, что сделано по .worktreeinclude — пусто, если ничего).
pub fn create(name: &str, dir: &str, use_worktree: bool, prompt: &str, kind: &Kind, profile: &str, account: &str, parent: &str, model: &str) -> Result<(String, String), String> {
    if !crate::profile::exists(profile) {
        return Err(format!("нет профиля «{profile}»"));
    }
    if !model.is_empty() && !crate::agents::valid_model(model, Some(kind)) {
        return Err(format!("модель «{}»: у Claude — opus, sonnet, haiku, fable или claude-…, у Codex — gpt-…", crate::util::clip(model, 70)));
    }
    let acc = crate::profile::pick(profile, kind, account)?;
    let dir = if dir.trim().is_empty() { crate::profile::get(profile).projects } else { dir.to_string() };
    if !valid_name(name) {
        return Err("имя: буквы, цифры, «-» и «_», до 40 символов".into());
    }
    if crate::pty::alive(name) || reg::load(name).is_some() {
        return Err(format!("пространство «{name}» уже есть"));
    }
    let dir = expand(dir.trim()).to_string_lossy().into_owned();
    if !std::path::Path::new(&dir).is_dir() {
        return Err(format!("нет папки {dir}"));
    }
    let (dir, inc) = if use_worktree { let (root, wt) = worktree(&dir, name)?; let inc = include(&root, &wt); (wt, inc) } else { (dir, String::new()) };
    if let Kind::Cmd(c) = kind {
        if c.trim().is_empty() {
            return Err("своя команда: впиши её в поле «команда»".into());
        }
        if crate::profile::isolated(profile) { return Err(NO_CMD.into()); }
    }
    // Подготовка worktree: если в репозитории есть исполняемый .nest/setup (поставить зависимости,
    // скопировать .env и т.п.) — выполнить его в новой копии до старта агента, на виду в окне.
    // Только для worktree: в обычной папке всё уже подготовлено; скрипт — из твоего же репозитория.
    let setup = if use_worktree && std::path::Path::new(&dir).join(".nest/setup").is_file() {
        "printf '\\n  Подготовка worktree: .nest/setup\\n\\n'; sh .nest/setup; ".to_string()
    } else {
        String::new()
    };
    // папку (и новый worktree) Claude аккаунта должен знать как доверенную — иначе воркер стоит на вопросе
    if let Some(a) = &acc { trust(&dir, a); let _ = crate::profile::share_history(a); }
    let cmd = format!("{setup}{}; exec bash", kind.start(prompt, !parent.is_empty(), &dir, crate::agents::compact_for(false), model));
    crate::pty::spawn(name, &dir, &cmd, &crate::profile::env(profile, acc.as_ref()), false)?;
    let task = if matches!(kind, Kind::Cmd(_)) { String::new() } else { prompt.trim().to_string() };
    reg::save(&Ws { name: name.into(), dir: dir.clone(), created: now(), agent: kind.key(), session: String::new(),
                    task, touched: now(), title: String::new(), bot: false, profile: profile.into(),
                    account: acc.map(|a| a.name).unwrap_or_default(), parent: parent.into(), asked: now(), side_off: false });
    if !model.is_empty() { reg::set_text(name, "model", model); }
    Ok((dir, inc))
}

/// Своя команда у изолированного профиля: сырая строка в панели агента мимо ccs/cxs (без лимита памяти и scope).
const NO_CMD: &str = "своя команда — не для изолированного профиля: агенты ag-* — только claude или codex";

/// Поднять спящее пространство: та же папка, тот же разговор (claude --resume <id>).
/// Если разговор неизвестен (агент так и не ответил) — новый.
pub fn wake(name: &str) -> Result<(), String> {
    if crate::pty::alive(name) {
        return Ok(());
    }
    // уснул, так и не дождавшись смены аккаунта вслед за ботом (switch_with_workers) — сменить сейчас
    if let Some(acc) = take_pending(name) { let _ = switch_account(name, &acc); }
    let mut w = reg::load(name).ok_or(format!("нет пространства «{name}»"))?;
    #[cfg(feature = "delyos")]
    if w.bot { crate::sync::bot_check_bg(name); } // память бота на remote новее — предупредить (в фоне)
    // Разговор мог уйти дальше под новым id (/background у Claude — chain.rs), а реестр — отстать:
    // поднимаем самое свежее продолжение, а не исходный разговор (иначе часть чата пропадает)
    if Kind::parse(&w.agent) == Kind::Claude && !w.session.is_empty() {
        if let Some(acc) = w.account() {
            let _ = crate::profile::share_history(&acc);
            let proj = crate::chain::project_dir(&acc.config_dir(), &w.dir);
            let latest = crate::chain::latest(&proj, &w.session);
            if latest != w.session {
                reg::note(name, &latest, None, "");
                w.session = latest;
            }
        }
    }
    // продолжение ещё работает фоновым воркером Claude (демон жив, перезагрузки не было) —
    // второй --resume того же разговора развёл бы его надвое
    if crate::state::all().iter().any(|a| a.session == w.session && a.ws.as_deref() == Some(name) && a.alive()) {
        return Err(format!("разговор «{name}» работает в фоне Claude (/background) — подключиться: claude agents"));
    }
    if running_elsewhere(&w.session) {
        return Err(format!("«{name}» сейчас открыт в обычном терминале — закрой его там, потом Enter"));
    }
    if !std::path::Path::new(&w.dir).is_dir() {
        return Err(format!("папки {} больше нет", w.dir));
    }
    let kind = Kind::parse(&w.agent);
    // запись реестра с cmd: (могла остаться или быть заведена агентом) — у изолированного профиля не запускаем
    if matches!(kind, Kind::Cmd(_)) && crate::profile::isolated(&w.profile_name()) { return Err(NO_CMD.into()); }
    let acc = w.account();
    if kind.has_hooks() && acc.is_none() {
        return Err(format!("аккаунта «{}» больше нет ({NAME} account list)", w.account_name()));
    }
    // пространства, созданные до этой правки; общая история — чтобы --resume нашёл разговор с другого аккаунта
    if let Some(a) = &acc { trust(&w.dir, a); let _ = crate::profile::share_history(a); }
    // воркер бота (parent) — в auto mode и после пробуждения
    let auto = !w.parent.is_empty();
    let bot = crate::side::is_bot(&w);
    if bot {
        crate::bots::ensure_projects_hint(std::path::Path::new(&w.dir));
        crate::bots::ensure_compact_hint(std::path::Path::new(&w.dir));
        crate::bots::ensure_settings(std::path::Path::new(&w.dir));
    }
    let compact = crate::agents::compact_for(bot);
    // модель — та же, что при nest new (запись могли поправить руками — проверяем снова)
    let model = Some(reg::text(name, "model")).filter(|m| crate::agents::valid_model(m, Some(&kind))).unwrap_or_default();
    let cmd = match kind.resume(&w.session, auto, &w.dir, compact, &model) {
        // большая история грузится заметно долго — сразу сказать, что происходит
        Some(resume) => format!("printf '\\n  Поднимаю разговор «%s»… большая история загружается несколько секунд.\\n' {}; \
                 {resume}; exec bash", sh_quote(name)),
        // разговор неизвестен (агент так и не ответил) или своя команда — запустить заново
        None => format!("{}; exec bash", kind.start("", auto, &w.dir, compact, &model)),
    };
    crate::pty::spawn(name, &w.dir, &cmd, &w.env(), bot)
}

/// Взять под nest агента из обычного терминала: записать его разговор в реестр.
/// Пока он открыт в терминале, nest его не трогает; когда терминал закроют (или после
/// перезагрузки), пространство «спит» и Enter продолжит тот же разговор уже в nest.
pub fn adopt(a: &crate::state::Agent) -> Result<String, String> {
    if let Some(w) = reg::all().into_iter().find(|w| w.session == a.session) {
        return Ok(w.name); // уже взят
    }
    let base: String = a.name().chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    let base = if base.is_empty() { "agent".to_string() } else { base.chars().take(32).collect() };
    let mut name = base.clone();
    let mut i = 2;
    while crate::pty::alive(&name) || reg::load(&name).is_some() {
        name = format!("{base}-{i}");
        i += 1;
    }
    let account = a.account_name();
    let profile = crate::profile::account(&account).map(|x| x.profile).unwrap_or_default();
    reg::save(&Ws { name: name.clone(), dir: a.cwd.clone(), created: now(), agent: a.kind.clone(), session: a.session.clone(),
                    task: a.task.clone(), touched: now(), title: String::new(), bot: false, profile, account,
                    parent: String::new(), asked: 0, side_off: false });
    Ok(name)
}

/// Открыть прошлый разговор из истории в новом пространстве «<имя>-<начало id>» — текущее
/// пространство не трогаем. Если такое уже есть (открывали раньше) — просто открыть его.
/// Профиль и аккаунт — те же, что у пространства, из которого открыли историю.
pub fn open_past(base: &str, kind: &Kind, dir: &str, session: &str, profile: &str, account: &str) -> Result<String, String> {
    if let Some(w) = reg::all().into_iter().find(|w| w.session == session) {
        open(&w.name);
        return Ok(w.name);
    }
    let short: String = session.chars().filter(|c| c.is_ascii_alphanumeric()).take(6).collect();
    let name: String = format!("{base}-{short}").chars().take(40).collect();
    if !valid_name(&name) {
        return Err(format!("не получилось имя «{name}»"));
    }
    reg::save(&Ws { name: name.clone(), dir: dir.to_string(), created: now(), agent: kind.key(),
                    session: session.to_string(), task: String::new(), touched: now(), title: String::new(), bot: false,
                    profile: profile.into(), account: account.into(), parent: String::new(), asked: 0, side_off: false });
    open(&name);
    Ok(name)
}

/// Жив ли агент этого разговора где-то ещё (в обычном терминале).
pub fn running_elsewhere(session: &str) -> bool {
    !session.is_empty() && crate::state::all().iter().any(|a| a.session == session && a.ws.is_none())
}

/// Усыпить: агент и tmux-сессия закрываются (память свободна), пространство остаётся в списке.
/// Агентов бота это не трогает: они живут сами, о них бот узнает при пробуждении (watch.rs).
pub fn sleep(name: &str) {
    let live = crate::pty::alive(name);
    crate::pty::kill(name);
    crate::state::forget_ws(name);
    if live { crate::watch::report(name, &format!("усыплён ({NAME} wake — поднять)")); }
    crate::gc::spawn(name); // worktree отработал и ветка влита — убрать
}

/// Автосон по простою (autosleep.rs): как sleep, но боту-хозяину строку не печатаем — она начала бы
/// его ход ради «воркер уснул»; событие видно в его панели, а nest send спящему подскажет nest wake.
pub fn sleep_quiet(name: &str) {
    crate::pty::kill(name);
    crate::state::forget_ws(name);
    crate::watch::event(name, &format!("усыплён по простою ({NAME} wake — поднять)"));
    crate::gc::spawn(name);
}

/// Удалить из списка совсем. Папка и worktree на диске остаются; агенты бота — тоже.
pub fn forget(name: &str) {
    crate::watch::report(name, &format!("удалён из {NAME}"));
    crate::pty::kill(name);
    crate::state::forget_ws(name);
    reg::remove(name);
}

/// Показать окно пространства: если уже открыто — перейти к нему, иначе открыть терминал.
pub fn open(name: &str) {
    // агенту в держателе — tmux-вид (панель с nest attach), если его нет (новый воркер, tmux-сервер убит)
    let up = if crate::pty::alive(name) { Ok(()) } else { wake(name) }.and_then(|_| crate::pty::ensure_view(name));
    if let Err(e) = up {
        crate::util::notify(&crate::util::Note { title: NAME, body: &e, urg: None, icon: None, tag: None });
        return;
    }
    // фон терминала — до attach (OSC 11), дальше exec: окно закроется вместе с tmux, возвращать некуда
    let mut argv: Vec<String> = vec!["sh".into(), "-c".into(), "printf %s \"$0\"; exec \"$@\"".into(), tmux::osc_bg(true)];
    argv.extend(tmux::attach_argv(name));
    window(&format!("{NAME}: {name}"), argv);
}

/// Окно класса nest-ws с этим заголовком: есть — перейти к нему, нет — alacritty с argv.
/// (И для агентов других машин: remote::open — argv там ssh.)
pub fn window(title: &str, argv: Vec<String>) {
    let crit = format!("[class=\"^{}-ws$\" title=\"^{title}$\"] focus", crate::util::NAME);
    let focused = Command::new("i3-msg").arg("-q").arg(&crit)
        .stdout(Stdio::null()).stderr(Stdio::null()) // «No window matches» не сыпать в экран nest
        .status().map(|s| s.success()).unwrap_or(false);
    if focused {
        return;
    }
    let mut args: Vec<String> = vec!["-f".into(), "alacritty".into(), "--class".into(), format!("{}-ws", crate::util::NAME),
        "--title".into(), title.to_string(), "-e".into()];
    args.extend(argv);
    // Своя группа процессов с первой же секунды. Экран nest закрывается сразу после Enter, его
    // терминал при этом шлёт SIGHUP своей группе — и успевал убить только что запущенный
    // `setsid`, пока тот не отцепился («Enter — и ничего»). Из своей группы сигнал не долетает.
    let _ = Command::new("setsid").args(&args)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .process_group(0)
        .spawn();
}

/// Сменить аккаунт агента пространства (или бота): тот же профиль и тот же агент. Работающий агент
/// засыпает и сразу поднимается с --resume <id> уже на новом аккаунте (история у аккаунтов профиля
/// общая — profile::share_history), открытое окно открывается снова. Ok — что сделано.
pub fn switch_account(name: &str, account: &str) -> Result<String, String> {
    let mut w = reg::load(name).ok_or(format!("нет пространства «{name}»"))?;
    let kind = Kind::parse(&w.agent);
    if !kind.has_hooks() {
        return Err("у своей команды нет аккаунта".into());
    }
    let acc = crate::profile::account(account).ok_or(format!("нет аккаунта «{account}»"))?;
    if acc.profile != w.profile_name() || acc.agent != kind.key() {
        return Err(format!("«{account}» — аккаунт {} профиля «{}», а «{name}» — {} профиля «{}»",
            Kind::parse(&acc.agent).title(), acc.profile, kind.title(), w.profile_name()));
    }
    let _ = std::fs::remove_file(pending_path(name)); // явный выбор важнее отложенной смены
    if w.account_name() == account {
        return Ok(format!("«{name}» уже на аккаунте {account}"));
    }
    if running_elsewhere(&w.session) {
        return Err(format!("«{name}» сейчас открыт в обычном терминале — закрой его там"));
    }
    // разговор должен найтись с нового аккаунта: общая история (ошибка — не страшно, если уже общая)
    for a in [w.account(), Some(acc.clone())].into_iter().flatten() {
        if let Err(e) = crate::profile::share_history(&a) {
            if a.name == acc.name && !w.session.is_empty() { return Err(e); }
        }
    }
    let live = crate::pty::alive(name);
    let shown = live && crate::pty::attached(name);
    let old = w.account_name();
    w.account = account.to_string();
    reg::save(&w);
    if live {
        // не ws::sleep: боту-хозяину не о чем сообщать — агент тут же поднимется
        crate::pty::kill(name);
        crate::state::forget_ws(name);
        wake(name)?;
        if shown { open(name); }
    }
    Ok(format!("«{name}»: {old} → {account}{}", if live { " — поднят с тем же разговором" } else { " (спит; Enter — поднять)" }))
}

// ── Смена аккаунта бота вместе с воркерами ──
// Воркер посреди хода не прерываем: метка ~/.local/state/nest/switch/<пр-во> = аккаунт, переключает
// хук, когда воркер закончит ход (готово/свободен) — отдельным процессом через 2 с (apply_pending).
// Уснул с меткой — аккаунт меняется при пробуждении (wake). Ждущего тебя не трогаем совсем.

fn pending_path(name: &str) -> std::path::PathBuf {
    crate::util::state_dir().join("switch").join(name)
}

fn take_pending(name: &str) -> Option<String> {
    let p = pending_path(name);
    let acc = std::fs::read_to_string(&p).ok()?.trim().to_string();
    let _ = std::fs::remove_file(p);
    (!acc.is_empty()).then_some(acc)
}

/// Состояние живого агента пространства (None — агента нет).
fn agent_state(name: &str) -> Option<crate::state::St> {
    crate::state::all().into_iter().find(|a| a.ws.as_deref() == Some(name)).map(|a| a.state)
}

/// Воркеры бота (parent = bot) того же агента, что у аккаунта, но на другом аккаунте.
/// Codex-воркеры при Claude-аккаунте (и наоборот) сюда не попадают — их не трогаем.
pub fn workers_off(bot: &str, account: &str) -> Vec<String> {
    let Some(acc) = crate::profile::account(account) else { return vec![] };
    let mut v: Vec<String> = reg::all().into_iter()
        .filter(|w| w.parent == bot && Kind::parse(&w.agent).key() == acc.agent && w.account_name() != account)
        .map(|w| w.name).collect();
    v.sort();
    v
}

/// Бот на аккаунт account и следом его воркеры (workers_off). Итог одной строкой.
pub fn switch_with_workers(name: &str, account: &str) -> Result<String, String> {
    use crate::state::St;
    let workers = workers_off(name, account);
    switch_account(name, account)?;
    let (mut done, mut later, mut skip) = (0, vec![], vec![]);
    for w in &workers {
        match agent_state(w) {
            Some(St::Waiting) => skip.push(format!("{w} (ждёт тебя)")),
            Some(St::Working) => {
                let p = pending_path(w);
                let _ = std::fs::create_dir_all(p.parent().unwrap());
                let _ = std::fs::write(&p, account);
                // ход мог кончиться, пока писали метку, — хук её уже не увидит
                if agent_state(w) == Some(St::Working) { later.push(w.clone()); continue; }
                match apply_pending(w) {
                    Some(Err(e)) => skip.push(format!("{w} ({e})")),
                    Some(Ok(_)) => done += 1,
                    None => later.push(w.clone()),
                }
            }
            _ => match switch_account(w, account) {
                Ok(_) => done += 1,
                Err(e) => skip.push(format!("{w} ({e})")),
            },
        }
    }
    let mut s = format!("бот {name} и {done} воркеров → аккаунт {account}");
    if !later.is_empty() { s += &format!("; после текущего хода: {}", later.join(", ")); }
    if !skip.is_empty() { s += &format!("; пропущено: {}", skip.join(", ")); }
    Ok(s)
}

/// Отложенная смена аккаунта: агент не занят (не работает и не ждёт тебя) — переключить.
/// None — метки нет или агент снова занят (метка остаётся до следующего хода).
pub fn apply_pending(name: &str) -> Option<Result<String, String>> {
    use crate::state::St;
    if !pending_path(name).is_file() || matches!(agent_state(name), Some(St::Working | St::Waiting)) {
        return None;
    }
    let acc = take_pending(name)?;
    Some(switch_account(name, &acc))
}

/// Из хука: агент закончил ход, а у него метка смены аккаунта — переключить отдельным процессом
/// (хук работает внутри агента, а switch_account его закрывает). Под systemd — в своём scope, иначе
/// tmux-сервер, если пробуждение его запустит, оказался бы в scope закрытого агента (под его лимитом).
pub fn spawn_pending(name: &str) {
    if !pending_path(name).is_file() { return; }
    let exe = crate::util::nest_bin();
    let mut cmd = Command::new("setsid");
    cmd.arg("-f");
    let rt = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    if !rt.is_empty() && std::path::Path::new(&rt).join("systemd/private").exists() {
        cmd.args(["systemd-run", "--user", "--scope", "--quiet", "--collect", "--"]);
    }
    let _ = cmd.arg(exe).args(["account", "pending", name])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn include_parse() {
        let (c, l, b) = parse_include("# свои\n.env\n./config/local.json\nsecret/\n\nlink: node_modules/\nlink: web/*\n\
            ../x\n/etc/passwd\n~/.ssh\nconf/../../y\n:(top)z\n.git/config\n.\nlink: ../up\n");
        assert_eq!(c, [".env", "config/local.json", "secret"]);
        assert_eq!(l, ["node_modules"]);
        assert_eq!(b.len(), 9, "{b:?}");
        assert!(b[0].contains("без глобов") && b[1].contains("выход за репозиторий") && b[2].contains("абсолютный"), "{b:?}");
        assert!(b.iter().any(|x| x.starts_with("link: ../up (выход")));
    }

    #[test]
    fn include_copy() {
        let t = std::env::temp_dir().join(format!("nest-wtinc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let (root, wt) = (t.join("r"), t.join("r.wt/w"));
        std::fs::create_dir_all(root.join("node_modules/x")).unwrap();
        std::fs::create_dir_all(root.join("secret/deep")).unwrap();
        std::fs::create_dir_all(root.join("venv")).unwrap();
        std::fs::create_dir_all(t.join("outside")).unwrap();
        let w = |p: &str, s: &str| std::fs::write(root.join(p), s).unwrap();
        w(".gitignore", ".env\nsecret/\nnode_modules\nvenv/\nout\nlink-env\n");
        w("tracked.txt", "t");
        w(".env", "KEY=1");
        std::fs::set_permissions(root.join(".env"), std::fs::Permissions::from_mode(0o600)).unwrap();
        w("secret/deep/a.json", "{}");
        w("notes.txt", "не в .gitignore");
        std::fs::write(t.join("outside/f"), "чужое").unwrap();
        std::os::unix::fs::symlink(t.join("outside"), root.join("out")).unwrap();
        std::os::unix::fs::symlink(root.join(".env"), root.join("link-env")).unwrap();
        w(".worktreeinclude", ".env\ntracked.txt\nnotes.txt\nsecret\nout\nlink-env\n../x\nlink: node_modules\nlink: venv\n\
            link: nothing\nlink: out\n");
        let r = root.to_str().unwrap();
        for a in [&["init", "-q"][..], &["add", ".gitignore", "tracked.txt"], &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "x"],
                  &["worktree", "add", "-q", "-b", "nest/w", wt.to_str().unwrap()]] {
            git(r, a).unwrap();
        }
        let out = include(r, wt.to_str().unwrap());
        // gitignored — копией, права сохранены
        assert_eq!(std::fs::read_to_string(wt.join(".env")).unwrap(), "KEY=1");
        assert_eq!(std::fs::metadata(wt.join(".env")).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(wt.join("secret/deep/a.json").is_file());
        // не gitignored — не копируется
        assert!(!wt.join("notes.txt").exists());
        // ссылки наружу и файлы-ссылки — отказ
        assert!(!wt.join("out").exists() && !wt.join("link-env").exists());
        // link: — симлинк на основное дерево; «venv/» в .gitignore симлинк не ловит — убран
        assert_eq!(std::fs::read_link(wt.join("node_modules")).unwrap(), std::fs::canonicalize(root.join("node_modules")).unwrap());
        assert!(std::fs::symlink_metadata(wt.join("venv")).is_err());
        assert!(out.starts_with("скопировано: .env, secret/deep/a.json; ссылки: node_modules; отказ: "), "{out}");
        assert!(out.contains("../x (выход за репозиторий)") && out.contains("link-env (ссылка)") && out.contains("venv (ссылка не в .gitignore"), "{out}");
        // повторно (worktree продолжаем) — ничего не затирается; нет файла — пусто
        std::fs::write(wt.join(".env"), "свой").unwrap();
        include(r, wt.to_str().unwrap());
        assert_eq!(std::fs::read_to_string(wt.join(".env")).unwrap(), "свой");
        std::fs::remove_file(root.join(".worktreeinclude")).unwrap();
        assert_eq!(include(r, wt.to_str().unwrap()), "");
        let _ = std::fs::remove_dir_all(&t);
    }
}
