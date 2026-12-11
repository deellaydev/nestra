// nest — агенты и рабочие пространства DelyOS: экран в терминале поверх tmux и Claude Code.
// Ничего не держит в памяти: экран работает, пока открыт; статусы пишут хуки Claude Code.
//   nest                         — экран (Win+O)
//   nest new <имя> [папка] [--wt] [-- задача]  — новое пространство
//   nest open|wake|sleep|kill <имя> · nest ls
//   nest setup [--remove]        — подключить/убрать хуки в settings.json каждого аккаунта
//   nest hook                    — вызывается Claude Code (не вручную)
//   nest profile … · nest account …  — профили и аккаунты (profile.rs)
//   nest gc [--dry-run]          — убрать отработавшие worktree (gc.rs; ещё таймер и хук)
//   nest autosleep [--dry-run]   — усыпить простаивающих (autosleep.rs; таймер раз в 5 мин)
//   nest config sleep-after 30m  — порог автосна (0 — выключен)
//   nest config pty holder|tmux  — воркеры в своём держателе (holder.rs, pty.rs) или в tmux (по умолчанию)
//   nest serve [status [--json]] — служба nestd: расписание задач без systemd-таймеров (nestd.rs, cal.rs)
//   nest ci                      — упавший CI и замечания к MR — воркерам (ci.rs; таймер раз в 5 мин)
//   nest docker [--profile П]    — Docker профилей: демон, контейнеры, память (docker.rs)
//   nest board [бот/]имя         — доски профиля и ботов: Excalidraw в окне Chrome (boards.rs)
//   nest sync [status|setup|clone] — профиль между машинами через приватный git (sync.rs)
//   nest host add|rm|list        — другие машины (Tailscale): их агенты видны здесь как имя@машина (remote.rs)
//   nest api …                   — JSON для приложения на телефоне (api.rs, по SSH)
//   nest bar                     — строка для polybar

use nest::*;
use serde_json::{json, Value};
use state::St;
use util::{age, clip, home, Colors, NAME};

// Codex: те же имена событий, но без Notification (уведомление о разрешении шлём сами)
const CODEX_EVENTS: [&str; 6] =
    ["SessionStart", "UserPromptSubmit", "PermissionRequest", "PostToolUse", "Stop", "SessionEnd"];
// StopFailure — вместо Stop, если ход оборвала ошибка API (так Claude Code сообщает о кончившемся лимите)
const HOOK_EVENTS: [&str; 8] =
    ["SessionStart", "UserPromptSubmit", "PermissionRequest", "PostToolUse", "Notification", "Stop", "StopFailure", "SessionEnd"];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // пользователь агентов ag-<профиль>: всё — через службу nest владельца (iso.rs)
    // сборка --features sandbox (тесты под ag-*) — без клиентского режима
    #[cfg(feature = "delyos")]
    if let Some(p) = iso::client_profile().filter(|_| !cfg!(feature = "sandbox")) {
        std::process::exit(iso::client(&p, &args));
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    // версия данных (schema.rs): хук и строки состояния не мигрируют и молчат на данных новее программы,
    // остальное приводит данные к SCHEMA, а на данных новее — отказ с кодом 3, ничего не записав.
    // daemon сам данных не пишет (каждую команду агента он запускает отдельным `nest …` со своей проверкой), а отказ
    // зациклил бы его перезапуски; paste-image только читает реестр, пишет в дом агента и при любой неудаче шлёт Ctrl+V
    match a.first() {
        // держатель агента данных не пишет и должен стартовать всегда (pty-screen — только читает его сокет)
        // nest serve (nestd) — служба с Restart=on-failure, как daemon: её задачи — отдельные `nest …` со своей проверкой
        Some(&("daemon" | "paste-image" | "pty-hold" | "pty-screen" | "serve")) => {}
        Some(&("hook" | "statusline" | "bar" | "dash")) =>
            if let schema::Check::TooNew(_) = schema::check(&util::data_dir()) { std::process::exit(0) },
        _ => if let Err(e) = schema::ensure(&util::data_dir()) { eprintln!("{NAME}: {e}"); std::process::exit(3) },
    }
    let code = match a.as_slice() {
        // сборка без DelyOS (без --features delyos): команды DelyOS — коротким отказом
        #[cfg(not(feature = "delyos"))]
        [cmd @ ("daemon" | "host" | "hosts" | "atlas" | "docker" | "migrate" | "mobile" | "api" | "sync"), ..] => {
            eprintln!("{NAME}: {cmd} есть только в сборке DelyOS");
            1
        }
        // «nestra <команда> --help» — справка (а не, например, пространство с именем «--help»); nest — как было
        #[cfg(not(feature = "delyos"))]
        [_, "--help" | "-h"] => { help(); 0 }
        // команда агента профиля с другой машины (ssh её nest'а владельца) — первой, до всего остального
        #[cfg(feature = "delyos")]
        ["--as-agent", p, rest @ ..] => iso::from_remote(p, &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
        [] => match tui::run() {
            Ok(()) => 0,
            Err(e) => { eprintln!("{NAME}: {e}"); 1 }
        },
        ["hook"] => { hook::run("claude", ""); 0 }
        ["hook", kind] => { hook::run(kind, ""); 0 }
        ["hook", kind, "--account", acc] => { hook::run(kind, acc); 0 }
        #[cfg(feature = "delyos")]
        ["daemon"] => iso::daemon(),
        ["bar"] => { bar(); 0 }
        ["dash"] => { dash(); 0 }
        ["ls"] => { ls(); 0 }
        ["ls", "--json"] => { ls_json(); 0 }
        ["ls", "--on", h] => remote::cli(h, &["ls"], 15),
        ["ls", "--json", "--on", h] => remote::cli(h, &["ls", "--json"], 15),
        #[cfg(feature = "delyos")]
        ["host", rest @ ..] | ["hosts", rest @ ..] => remote::host_cli(rest),
        // окно агента (и с другой машины: ssh -t … nest attach <имя>): спящее — поднять, потом tmux attach
        ["attach", name] => attach(name),
        // держатель агента (holder.rs; запускает только holder::spawn) и его экран — скрытые, для отладки и тестов
        ["pty-hold", ws, dir, cols, rows, "--", cmd] => holder::serve(ws, dir, cols.parse().unwrap_or(200), rows.parse().unwrap_or(50), cmd),
        ["pty-screen", ws] => match holder::screen(ws) { Some(s) => { print!("{s}"); 0 } None => 1 },
        [cmd @ ("send" | "wait" | "last" | "open" | "kill" | "sleep" | "wake"), name, rest @ ..] if remote::split(name).is_some() => {
            let (n, h) = remote::split(name).unwrap();
            if *cmd == "open" {
                match remote::open(h, n) { Ok(()) => 0, Err(e) => { eprintln!("{NAME}: {e}"); 1 } }
            } else {
                let mut a = vec![*cmd, n];
                a.extend_from_slice(rest);
                // wait держит соединение, пока ждёт там
                let secs = match rest { ["--timeout", t] => t.parse::<u64>().unwrap_or(3600), _ if *cmd == "wait" => 3600, _ => 0 } + 20;
                remote::cli(h, &a, secs)
            }
        }
        ["rules", rest @ ..] => rules::cli(rest),
        ["mcp", rest @ ..] => mcp::cli(rest),
        #[cfg(feature = "delyos")]
        ["atlas", rest @ ..] => atlas::cli(rest),
        ["skills", rest @ ..] => skills::cli(rest),
        ["settings", rest @ ..] => settings::cli(rest),
        #[cfg(feature = "delyos")]
        ["docker", rest @ ..] => docker::cli(rest),
        ["gc", rest @ ..] => gc::cli(rest),
        #[cfg(feature = "delyos")]
        ["migrate", rest @ ..] => migrate::cli(rest),
        ["git", rest @ ..] => iso::git_cli(rest),
        ["autosleep", rest @ ..] => autosleep::cli(rest),
        ["config", rest @ ..] => autosleep::config_cli(rest),
        // упавший CI и замечания к MR — воркеру (ci.rs; таймер nest-ci раз в 5 мин)
        ["ci"] => ci::run(),
        // служба расписания и событий (nestd.rs)
        ["serve"] => nestd::serve(),
        ["serve", "status"] => nestd::status_cli(false),
        ["serve", "status", "--json"] => nestd::status_cli(true),
        ["serve", "watch"] => nestd::watch_cli(),
        // как r на джобе в панели бота (скрытая: тесты и отладка)
        ["serve", "run", bot, n] => match n.parse().map_err(|_| "номер задачи — число".to_string()).and_then(|n| sched::run_now(bot, n)) {
            Ok(()) => 0,
            Err(e) => { eprintln!("{}: {e}", util::NAME); 1 }
        },
        ["board", rest @ ..] | ["boards", rest @ ..] => boards::cli(rest),
        #[cfg(feature = "delyos")]
        ["mobile", rest @ ..] => mobile::cli(rest),
        #[cfg(feature = "delyos")]
        ["api", rest @ ..] => api::cli(rest),
        ["plugins", rest @ ..] => skills::plugins_cli(rest),
        ["side", rest @ ..] => side::cli(rest),
        ["usage", rest @ ..] => usage::cli(rest),
        // Ctrl+V в панели агента (привязка tmux.conf): картинка из буфера владельца — путём к файлу, иначе обычный Ctrl+V
        #[cfg(feature = "delyos")]
        ["paste-image", pane, session, client] => clip::paste_image(pane, session, client),
        // без DelyOS картинок агентам нет — Ctrl+V в панель как есть (запасной путь clip::paste_image)
        #[cfg(not(feature = "delyos"))]
        ["paste-image", pane, _session, _client] => { let _ = tmux::run(&["send-keys", "-t", pane, "C-v"]); 0 }
        #[cfg(feature = "delyos")]
        ["sync", rest @ ..] => sync::cli(rest),
        ["setup"] => setup(false),
        ["setup", "--remove"] => setup(true),
        ["open", name] => {
            if pty::alive(name) || reg::load(name).is_some() { ws::open(name); 0 }
            else { eprintln!("{NAME}: нет пространства «{name}»"); 1 }
        }
        ["wake", name] => match ws::wake(name) { Ok(()) => 0, Err(e) => { eprintln!("{NAME}: {e}"); 1 } },
        ["sleep", name] => { ws::sleep(name); hook::bar_refresh(); 0 }
        ["kill", name] => { ws::forget(name); hook::bar_refresh(); 0 }
        ["new", name, rest @ ..] => new(name, rest),
        ["toggle"] => { toggle(); 0 }
        ["statusline"] => { limits::statusline(""); 0 }
        ["statusline", "--account", acc] => { limits::statusline(acc); 0 }
        ["profile", "list"] | ["profile", "ls"] | ["profiles"] => { profile_list(); 0 }
        ["profile", "glab", name, rest @ ..] => profile_glab(name, rest),
        ["profile", "access", name] => access::cli(name),
        ["profile", "env", name, rest @ ..] => {
            // окружение, с которым nest запустит агента профиля (как при запуске: заодно соберёт правила
            // в папку аккаунта). Аккаунт — --account, иначе первый Claude-аккаунт профиля.
            if !profile::exists(name) { eprintln!("{NAME}: нет профиля «{name}»"); 1 }
            else {
                let o = Opts::parse(rest);
                let acc = profile::account(&o.account).filter(|a| a.profile == *name)
                    .or_else(|| profile::of(name, &agents::Kind::Claude).into_iter().next());
                for (k, v) in profile::env(name, acc.as_ref()) { println!("{k}={v}"); }
                0
            }
        }
        ["profile", "new", name, rest @ ..] => profile_set(name, rest, true),
        ["profile", "set", name, rest @ ..] => profile_set(name, rest, false),
        ["profile", "rm", name] => match profile::remove(name) {
            Ok(m) => { println!("{m}"); 0 }
            Err(e) => { eprintln!("{NAME}: {e}"); 1 }
        },
        ["account", "list"] | ["accounts"] => { account_list(); 0 }
        ["account", "add", name, rest @ ..] => account_add(name, rest),
        ["account", "login", name] => account_login(name, false),
        ["account", "login", name, "--device"] | ["account", "login", "--device", name] => account_login(name, true),
        ["account", "token", name] => account_token(name, false),
        ["account", "token", name, "--rm"] | ["account", "token", "--rm", name] => account_token(name, true),
        ["account", "use", ws_name, acc] => account_use(ws_name, acc, false),
        ["account", "use", ws_name, acc, "--with-workers"] | ["account", "use", "--with-workers", ws_name, acc] =>
            account_use(ws_name, acc, true),
        ["account", "pending", ws_name] => {
            // из хука (ws::spawn_pending): воркер закончил ход — сменить аккаунт, который ждал этого
            std::thread::sleep(std::time::Duration::from_secs(2)); // агент дописывает свой Stop
            if let Some(r) = ws::apply_pending(ws_name) {
                let m = r.unwrap_or_else(|e| format!("«{ws_name}»: аккаунт не сменён — {e}"));
                util::notify(&util::Note { title: &format!("{NAME}: аккаунт воркера"), body: &m, urg: None, icon: None, tag: None });
                hook::bar_refresh();
            }
            0
        }
        ["account", "history"] => {
            // только общая история (без хуков): то же делает nest setup
            let mut code = 0;
            for acc in profile::accounts() {
                match profile::share_history(&acc) {
                    Ok(notes) => for n in notes { println!("{n}"); },
                    Err(e) => { eprintln!("{NAME}: {e}"); code = 1; }
                }
            }
            code
        }
        ["quick", rest @ ..] => quick(rest),
        ["send", name, text @ ..] if !text.is_empty() => send(name, &text.join(" ")),
        ["wait", name] => wait(name, 3600),
        ["wait", name, "--timeout", t] => wait(name, t.parse().unwrap_or(3600)),
        ["last", name] => last(name),
        // запрос в окне агента (разрешение, вопрос): посмотреть и ответить — телефон, приложение по ssh
        ["dialog", name] | ["dialog", name, "--json"] => dialog::cli_dialog(name),
        ["answer", name, fp, ans, rest @ ..] => {
            let (mut text, mut from, mut ok) = (String::new(), "терминал".to_string(), true);
            let mut it = rest.iter();
            while let Some(f) = it.next() {
                match (*f, it.next()) {
                    ("--text", Some(v)) => text = v.to_string(),
                    ("--from", Some(v)) => from = v.to_string(),
                    _ => ok = false,
                }
            }
            if ok { dialog::cli_answer(name, fp, ans, &text, &from) }
            else { eprintln!("{NAME} answer <пр-во> <отпечаток> <yes|no|N> [--text …] [--from …]"); 1 }
        }
        // боты
        ["bot", "new", name, rest @ ..] => bot_new(name, rest),
        ["bot", "every", bot, when, task @ ..] if !task.is_empty() => match bots::every(bot, when, &task.join(" ")) {
            Ok(m) => { println!("{m}"); 0 }
            Err(e) => { eprintln!("{NAME}: {e}"); 1 }
        },
        ["bot", "jobs", bot] => {
            let j = bots::jobs(bot);
            if j.is_empty() { println!("у «{bot}» нет задач по расписанию"); }
            let next = sched::next_runs(bot, &j.iter().map(|x| x.0).collect::<Vec<_>>());
            for (n, spec, task) in j {
                let nx = next.get(&n).map(|t| format!(" · следующий {}", util::stamp(*t))).unwrap_or_default();
                println!("{n}. {spec} — {task}{nx}");
            }
            0
        }
        ["bot", "last", bot, n] => match n.parse::<u32>() {
            Ok(n) => { print!("{}", side::job_report(bot, n)); 0 }
            Err(_) => { eprintln!("{NAME}: номер задачи — число"); 2 }
        },
        ["bot", "off", bot, n] => match n.parse().map_err(|_| "номер задачи — число".to_string()).and_then(|n| bots::off(bot, n)) {
            Ok(()) => { println!("задача {n} бота «{bot}» убрана"); 0 }
            Err(e) => { eprintln!("{NAME}: {e}"); 1 }
        },
        // уборка памяти бота (bots.rs): --all — таймер nest-memtidy (только выше порога), --fg — сама уборка
        ["bot", "tidy", "--all"] => { bots::tidy_all(); 0 }
        ["bot", "tidy", bot, "--fg"] => match bots::tidy(bot, true) {
            Ok(Some(st)) => { println!("уборка памяти бота «{bot}»: {st}"); 0 }
            Ok(None) => { println!("уборка памяти бота «{bot}» уже идёт"); 0 }
            Err(e) => { eprintln!("{NAME}: {e}"); 1 }
        },
        ["bot", "tidy", bot] => match bots::tidy_bg(bot) {
            Ok(()) => { println!("уборка памяти бота «{bot}» запущена — итог в его журнале (и в «Нужно тебе», если есть вопросы)"); 0 }
            Err(e) => { eprintln!("{NAME}: {e}"); 1 }
        },
        ["bot", "list"] | ["bots"] => {
            for w in reg::all().into_iter().filter(|w| w.bot && iso::shown(&w.profile_name())) {
                println!("{:<16} {:<10} {:<8} {:<12} задач: {}  {}", w.name, w.profile_name(), agents::Kind::parse(&w.agent).title(),
                         w.account_name(), bots::jobs(&w.name).len(), w.dir);
            }
            0
        }
        ["run", bot, job @ ..] if !job.is_empty() => match bots::run(bot, &job.join(" ")) {
            Ok(()) => 0,
            Err(e) => { eprintln!("{NAME}: {e}"); 1 }
        },
        ["inbox"] => {
            for i in inbox::all() { println!("[{}] {} · {}
{}
", age(i.ts), i.bot, i.task, i.text); }
            0
        }
        ["help"] | ["-h"] | ["--help"] => { help(); 0 }
        _ => { help(); 2 }
    };
    std::process::exit(code);
}

fn help() {
    let t = format!("{NAME} — агенты и рабочие пространства (tmux + Claude Code)

  {NAME}                              экран: список, превью, управление
  {NAME} toggle                       Win+O: показать экран / спрятать, если он уже в фокусе
  {NAME} quick [--agent codex] [--profile П] [папка]
                                    Win+C: агент сразу пространством {NAME}, имя по времени
  {NAME} new <имя> [папка] [--wt] [--agent claude|codex|«команда»] [--profile П] [--account А] [--model М] [--on машина] [-- задача]
                                    новое пространство: агент в tmux-сессии (по умолчанию Claude);
                                    --model — Claude: opus|sonnet|haiku|fable|claude-…, Codex: gpt-… (и при пробуждении);
                                    --wt — в отдельном git worktree (ветка {NAME}/<имя>);
                                    папка по умолчанию — папка проектов профиля;
                                    --on — запустить на другой машине (живёт и тратит ресурсы там)
  {NAME} open <имя>                   окно пространства (спящее — поднять и продолжить разговор)
  {NAME} wake <имя>                   поднять спящее в фоне, не открывая окно
  {NAME} sleep <имя>                  усыпить: агент закрыт, память свободна, разговор сохранён
  {NAME} kill <имя>                   удалить из списка (папка и worktree остаются)
  {NAME} gc [--profile П] [--dry-run] [--only <имя>]
                                    убрать отработавшие worktree: агент не занят, всё закоммичено и
                                    отправлено, ветка влита (или её MR слит); остальное — «осталось: причина»
  {NAME} ls [--json] [--on машина]    список и статусы (--json — для других машин; --on — той машины)
  {NAME} usage [--profile П] [--bot Б | --ws имя] [--days N] [--by bot|ws|repo|day|model]
                                    расход токенов из журналов агентов: ответы, кэш, input/output, контекст,
                                    оценка по ценам API (у подписки — эквивалент); по умолчанию 7 дней, по пространству
  {NAME} daemon                       служба владельца для изолированных профилей (агенты — ag-<профиль>)
  {NAME} setup [--remove]             подключить/убрать хуки статуса (у каждого аккаунта Claude и Codex)

профили (свои боты, проекты, пространства и git; работают все сразу) и аккаунты (логин агента):
  {NAME} profile list
  {NAME} profile new <имя> [--color green] [--projects папка] [--bots папка]
                         [--git-name «Имя»] [--git-email почта] [--ssh-key ~/.ssh/ключ]
                         [--ssh-config ~/profiles/<имя>/.ssh/config]  ssh агентов и git профиля
                                          (пусто — <папка профиля>/.ssh/config, если есть; не у deellay)
                         [--remotes «gitlab.com:deellaydev/*, github.com:me/*»]  куда можно пушить
                                          (pre-push откажет в чужой; пусто — без ограничений)
                         [--boards ~/папка]  доски профиля (Excalidraw; по умолчанию ~/boards у deellay,
                                          ~/profiles/<имя>/boards у других; вернуть — default)
                         [--docker-mem 6G]  лимит памяти Docker профиля (dockerd + контейнеры;
                                          по умолчанию 4G/5G, вернуть — default)
  {NAME} profile set <имя> …                те же ключи — поменять (git профиля: GIT_CONFIG_GLOBAL у
                                          агентов {NAME}, includeIf по папке проектов в ~/.gitconfig)
  {NAME} profile glab <имя> [хост]          вход glab профиля (свой токен: GLAB_CONFIG_DIR у агентов профиля);
                                          хост — по умолчанию из «пуш только в»
  {NAME} profile access <имя>               каталог доступов профиля БЕЗ СЕКРЕТОВ (адрес, как войти, права) — в $EDITOR;
                                          агентам — копия при запуске (путь в NEST_ACCESS), с похожим на секрет — нет
  {NAME} profile env <имя> [--account А]    окружение агентов профиля (PATH с ssh профиля, GIT_CONFIG_GLOBAL,
                                          DOCKER_HOST — свой rootless Docker у каждого профиля)
  {NAME} migrate <профиль> [--dry-run] [--yes] | --undo <профиль>
                                          перенос профиля к ag-<профиль> (изоляция) и обратно
  {NAME} git [аргументы git]                git в текущей папке: в репозитории изолированного агента — от его имени
  {NAME} docker [--profile П]               Docker профилей: работает/спит, контейнеры (состояние, код выхода,
                                          время, порты, compose-проект, память, CPU), всего против лимита
  {NAME} board [бот/]имя [--profile П]     доски профиля и ботов (Excalidraw локально, окно Chrome; W в {NAME},
                                          w в панели бота): list · new · mv · dir [бот] ({NAME} board help)
  {NAME} sync [--profile П]                 профиль между машинами (приватный git): собрать → слить → разложить → push
  {NAME} sync on|off [--profile П]          sync выключен по умолчанию (решение 7 декабря); on — вернуть, клон не удалялся
  {NAME} sync setup <url>                   первая машина (пустой репозиторий), напр. git@gitlab.com:deellaydev/nest-deellay.git
  {NAME} sync clone <url>                   новая машина: клон и раскладка;  {NAME} sync status [--short] [--no-fetch]
  {NAME} rules [--profile П]                правила агентов: общие (все профили) или профиля — в $EDITOR,
                                          потом собрать в CLAUDE.md / AGENTS.md каждого аккаунта
  {NAME} rules show [--profile П]           что получат агенты профиля;  {NAME} rules sync — только собрать
  {NAME} skills                             скиллы Claude для всех аккаунтов: общие и профилей, что где подключено
  {NAME} skills add <git-url|owner/repo> <путь-в-репо|имя> [--profile П] [--ref ветка] [-y]
                                          клон в ~/.cache/{NAME}, ПРОВЕРКА (скрипты, сеть, пакеты, хуки) и вопрос,
                                          копия в ~/.config/{NAME}/skills[-П]/<имя> (+ <имя>.source), ссылки в аккаунты
  {NAME} skills update [имя] [--profile П]  свежий коммит: что изменилось + проверка, потом вопрос
  {NAME} skills rm <имя> [--profile П]      убрать;  {NAME} skills check <папка> — только проверка;  sync — ссылки
  {NAME} plugins [add|rm <плагин@маркетплейс> [--source owner/repo] [--profile П] | sync]
                                          плагины Claude для всех аккаунтов (claude plugin install в каждом);
                                          каталог и плагин закреплены на коммите, автообновление выключено
  {NAME} plugins update <плагин@маркетплейс> [-y]  разница с закреплённым (коммиты, файлы, хуки и скрипты целиком),
                                          после «да» — обновить и закрепить новое
  {NAME} profile rm <имя>                   удалить пустой профиль (папки и данные Docker на диске остаются)
  (всё это и в экране {NAME}: u — профили)
  {NAME} account add <имя> [--agent codex] [--profile П] [--device]   папка аккаунта + хуки, затем вход
  {NAME} account login <имя> [--device]     войти заново (агент в папке аккаунта; Claude — /login;
                                          --device — Codex по коду на другом устройстве: codex login --device-auth)
  {NAME} account list                       почта, тариф, вход (срок токена), лимиты 5ч/неделя
  {NAME} account token <имя> [--rm]         вход Claude на второй машине: токен `claude setup-token` (скрытый ввод)
                                          → файл 600 в папке аккаунта, ccs/{NAME} run отдают его claude
  {NAME} account use <пространство> <аккаунт> [--with-workers]
                                          сменить аккаунт (тот же профиль и агент): агент
                                          засыпает и поднимается с тем же разговором;
                                          у бота --with-workers — и его воркеров того же агента
                                          (работающего — после его хода, ждущего тебя — нет;
                                          без флага в терминале спросит, без терминала — только бот)
  {NAME} account history                    общая история разговоров у аккаунтов профиля (делает и {NAME} setup)
  (профиль по умолчанию — {def}: ~/projects, ~/bots, аккаунты claude = ~/.claude, codex = ~/.codex)

оркестрация (агент может раздавать задачи другим агентам):
  {NAME} send <имя> <текст>           написать агенту пространства (как будто набрал в его окне)
  {NAME} wait <имя> [--timeout сек]   дождаться, пока он закончит ход, и вывести его ответ;
                                    код 0 — готово, 2 — ждёт разрешения/ответа, 1 — таймаут
  {NAME} last <имя>                   последний ответ агента
  (имя@машина — агент другой машины: send/wait/last/open/kill/sleep/wake идут туда через ssh)

другие машины (Tailscale SSH: на той машине `sudo tailscale up --ssh`; openssh-server не нужен):
  {NAME} host add <имя> [<имя в tailnet или 100.x>]   машина в ~/.config/{NAME}/hosts.json (переносит {NAME} sync)
  {NAME} host rm <имя> · {NAME} host list · {NAME} host check <имя>
                                    агенты машин видны в экране {NAME} как имя@машина (Enter — окно там;
                                    Ctrl+Enter или @ — выбрать, где запустить спящее или новое)

боты (папка ~/bots/<имя>: роль SOUL.md, память MEMORY.md, журнал, расписание):
  {NAME} bot new <имя> [--agent codex] [--profile П] [--account А]
                                          новый бот; в первом разговоре он спросит, чем заниматься
  {NAME} bot every <бот> «когда» <задача>   по расписанию: «будни 09:00», «ежедневно 21:00», «каждый час»
  {NAME} bot jobs <бот> · {NAME} bot off <бот> <номер> · {NAME} bot list
  {NAME} bot tidy <бот>                     уборка памяти сейчас (ночью — сама, если MEMORY.md больше {NAME} config memory-tidy)
  {NAME} bot last <бот> <номер>              итог последнего запуска задачи (тихо / ответ / упал) и ответ
  {NAME} run <бот> <номер|задача>            запустить сейчас без окна (ответ — в журнал и «Нужно тебе»)
  {NAME} serve [status [--json]|watch]      служба расписания и событий (nestd): задачи ботов и служебные без
                                          таймеров systemd, если {NAME} config scheduler nestd (иначе — таймеры)
  {NAME} inbox                               сообщения ботов («Нужно тебе»)
  {NAME} ci                                  упавший CI и замечания к MR — воркерам (таймер раз в 5 мин;
                                          {NAME} config ci-feedback on|off)
  {NAME} side on|off|toggle [--left|--right] <бот>
                                          панели в окне бота (без флага — обе): слева боты и агенты
                                          профиля, справа воркеры, джобы и аккаунт бота. В окне —
                                          Ctrl+B B (левая), Ctrl+B S (правая), q в панели; Ctrl+B ←→ —
                                          между панелями. Узкое окно: <150 колонок — без левой, <100 — без обеих

MCP (общие — {NAME} раскладывает во все аккаунты; свои бота/проекта — claude mcp add -s project в его папке):
  {NAME} mcp [--profile П]                   у кого какие MCP: общие и профиля, аккаунты (user), боты и проекты
                                          (.mcp.json, local); только имена, тип и имена ключей
  {NAME} mcp add <имя> [--profile П] [--env KEY[=secret|=${{VAR}}|=${{file:~/путь}}]…] [-y] -- <команда> <аргументы…>
  {NAME} mcp add <имя> [--profile П] --url <url> [--type http|sse] [--header Имя=secret|=${{VAR}}…] [-y]
                                          ПРОВЕРКА (команда, закреплена ли версия у npx/uvx, сеть, секреты) и вопрос,
                                          ~/.config/{NAME}/mcp[-П]/<имя>.json, потом во все аккаунты (Claude — -s user,
                                          Codex — [mcp_servers] в config.toml); свои MCP аккаунта не трогает
  {NAME} mcp rm <имя> [--profile П]  ·  {NAME} mcp sync
  {NAME} mcp secret KEY [--profile П] [--rm]  секрет профиля для ${{secret:KEY}} (вводит владелец, без эха; файл 600);
                                          в конфиг аккаунта не попадает — сервер запускает {NAME} mcp run", def = profile::DEFAULT);
    #[cfg(not(feature = "delyos"))]
    let t = plain_help(&t);
    println!("{t}");
}

/// Справка сборки для людей: без команд, которых в ней нет или которые без DelyOS не работают, и без примет DelyOS.
/// Текст nest не меняется (выводится как был), nestra — он же с вычеркнутым; проверка — tests/nestra-side.sh.
#[cfg(not(feature = "delyos"))]
fn plain_help(t: &str) -> String {
    // строка, начинающаяся так, выпадает вместе со своим продолжением (строки с отступом ≥ 20, не ключ «[--…»)
    const DROP: [&str; 14] = ["nestra daemon", "nestra migrate", "nestra git ", "nestra docker", "nestra board", "nestra sync",
        "nestra account token", "nestra host", "[--remotes", "[--boards", "[--docker-mem", "--on —", "DOCKER_HOST —", "(имя@машина"];
    let (mut out, mut skip, mut hosts) = (Vec::new(), false, false);
    for l in t.lines() {
        let s = l.trim_start();
        hosts |= l.starts_with("другие машины"); // раздел целиком, до пустой строки
        if hosts { hosts = !l.is_empty(); continue; }
        if DROP.iter().any(|d| s.starts_with(d)) { skip = true; continue; }
        if skip && l.len() - s.len() >= 20 && !s.starts_with('[') { continue; }
        skip = false;
        out.push(l);
    }
    let mut t = out.join("\n");
    for (a, b) in [
        ("Win+O: показать", "показать".to_string()),
        ("Win+C: агент", "агент".into()),
        (" [--on машина] [-- задача]", " [-- задача]".into()),
        ("[--json] [--on машина]    список и статусы (--json — для других машин; --on — той машины)",
         "[--json]                  список и статусы (--json — для программ)".into()),
        ("[--ssh-config ~/profiles/<имя>/.ssh/config]", "[--ssh-config ~/путь/config]".into()),
        ("если есть; не у deellay)", "если есть; не у основного)".into()),
        ("ssh профиля, GIT_CONFIG_GLOBAL,", "ssh профиля, GIT_CONFIG_GLOBAL)".into()),
        ("(таймер раз в 5 мин;", "(раз в 5 мин;".into()),
        ("папка по умолчанию — папка проектов профиля;", "папка по умолчанию — папка проектов профиля".into()),
        ("хост — по умолчанию из «пуш только в»", "хост — например gitlab.com".into()),
        ("(папки и данные Docker на диске остаются)", "(папки на диске остаются)".into()),
        (&format!("профиль по умолчанию — {}: ~/projects, ~/bots,", profile::DEFAULT), format!("основной профиль: ~/projects, {},", profile::DEFAULT_BOTS)),
        ("боты (папка ~/bots/<имя>:", format!("боты (папка {}/<имя>:", profile::DEFAULT_BOTS)),
    ] { t = t.replace(a, &b); }
    t
}

/// Win+C: агент сразу как пространство nest (переживёт перезагрузку, есть история и ревью).
/// Имя — по времени: claude-0312-1650; переименовать — `r` в экране.
///   nest quick [--agent codex] [--profile П] [папка]   (папка по умолчанию — проекты профиля)
fn quick(rest: &[&str]) -> i32 {
    let o = Opts::parse(rest);
    let agent = o.agent.clone();
    let dir = o.dir.clone();
    let kind = agents::Kind::parse(&agent);
    let stamp = String::from_utf8_lossy(&std::process::Command::new("date").arg("+%d%m-%H%M").output()
        .map(|o| o.stdout).unwrap_or_default()).trim().to_string();
    let base = format!("{}-{stamp}", kind.title().to_lowercase());
    let mut name = base.clone();
    let mut n = 2;
    while pty::alive(&name) || reg::load(&name).is_some() {
        name = format!("{base}-{n}");
        n += 1;
    }
    match ws::create(&name, &dir, false, "", &kind, &o.profile, &o.account, "", "") {
        Ok(_) => { ws::open(&name); 0 }
        Err(e) => { util::notify(&util::Note { title: NAME, body: &e, urg: None, icon: None, tag: None }); eprintln!("{NAME}: {e}"); 1 }
    }
}

fn bot_new(name: &str, rest: &[&str]) -> i32 {
    let o = Opts::parse(rest);
    match bots::create(name, &agents::Kind::parse(&o.agent), &o.profile, &o.account) {
        Ok(dir) => { println!("бот «{name}» создан: {}\nпоговорить: {NAME} open {name}", dir.display()); 0 }
        Err(e) => { eprintln!("{NAME}: {e}"); 1 }
    }
}

fn agent_of(name: &str) -> Option<state::Agent> {
    state::all().into_iter().find(|a| a.ws.as_deref() == Some(name))
}

fn send(name: &str, text: &str) -> i32 {
    if !pty::alive(name) {
        eprintln!("{NAME}: пространство «{name}» не запущено ({NAME} wake {name})");
        return 1;
    }
    // время — в секундах: прошлое «готово» этой же секунды wait принял бы за ответ на новое поручение
    if agent_of(name).map(|a| a.state == St::Done && a.since >= util::now()).unwrap_or(false) {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    reg::asked(name);
    if pty::attached(name) {
        // окно открыто — владелец может набирать текст, печать смешала бы его с нашим
        // от агента (или от службы — от агента её профиля): его текст — только цитатой (аудит 2, Н1)
        let from = std::env::var(util::WS_VAR).ok().filter(|w| !w.is_empty() && w != name)
            .or_else(|| iso::forced().map(|p| format!("агента профиля {p}")));
        watch::keep(name, &match &from { Some(f) => format!("[{NAME}] сообщение от {f}: {}", util::quote(text, 2000)), None => text.to_string() });
        let title = match &from { Some(f) => format!("{name}: сообщение от {f}"), None => format!("{name}: сообщение") };
        let note = "агент получит с твоим следующим сообщением";
        util::notify(&util::Note { title: &title, body: &format!("{text}\n{note}"), urg: Some(util::Urg::Normal), icon: Some("utilities-terminal"), tag: None });
        println!("{title} — {note}");
        return 0;
    }
    pty::send(name, text);
    0
}

/// Ждать конца хода: «готово», которое новее последнего поручения этому пространству (nest new /
/// nest send / UserPromptSubmit — reg.asked). Не «новее начала ожидания»: воркер мог закончить
/// раньше, чем его начали ждать, — тогда ответ отдаём сразу.
fn wait(name: &str, timeout: u64) -> i32 {
    if !pty::alive(name) {
        eprintln!("{NAME}: пространство «{name}» не запущено");
        return 1;
    }
    let start = util::now();
    loop {
        // перечитываем: UserPromptSubmit (сообщение из окна агента) сдвигает отметку
        let asked = reg::load(name).map(|w| w.asked).unwrap_or(0);
        if let Some(a) = agent_of(name) {
            match a.state {
                St::Done if a.since >= asked => { println!("{}", util::safe_text(&a.msg, true)); return 0; }
                St::Waiting => { println!("ждёт: {}", util::safe_text(&a.msg, true)); return 2; }
                _ => {}
            }
        }
        if util::now().saturating_sub(start) >= timeout {
            eprintln!("{NAME}: «{name}» не закончил за {timeout} с");
            return 1;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

fn last(name: &str) -> i32 {
    match agent_of(name) {
        Some(a) => { println!("{}", util::safe_text(&a.msg, true)); 0 }
        None => { eprintln!("{NAME}: у «{name}» нет данных об агенте"); 1 }
    }
}

/// Win+O: экран nest в фокусе — спрятать (закрыть, он открывается мгновенно);
/// открыт, но не в фокусе — перейти к нему; нет — открыть.
fn toggle() {
    toggle_window(util::NAME, &[]); // класс окна: у nestra свой — окно nest ей чужое
}

/// Общие ключи команд: папка, --wt, --agent, --profile, --account, -- задача.
/// Профиль по умолчанию — того агента, который вызвал nest (NEST_PROFILE), иначе deellay.
struct Opts { dir: String, wt: bool, prompt: String, agent: String, profile: String, account: String, on: String, model: String }

impl Opts {
    fn parse(rest: &[&str]) -> Opts {
        let mut o = Opts { dir: String::new(), wt: false, prompt: String::new(), agent: "claude".into(),
                           profile: profile::current(), account: String::new(), on: String::new(), model: String::new() };
        let mut i = 0;
        while i < rest.len() {
            let next = rest.get(i + 1).map(|s| s.to_string());
            match (rest[i], next) {
                ("--wt" | "--worktree", _) => o.wt = true,
                ("--agent", Some(v)) => { o.agent = v; i += 1; }
                ("--profile", Some(v)) => { o.profile = v; i += 1; }
                ("--account", Some(v)) => { o.account = v; i += 1; }
                ("--on", Some(v)) => { o.on = v; i += 1; }
                ("--model", Some(v)) => { o.model = v; i += 1; }
                ("--", _) => { o.prompt = rest[i + 1..].join(" "); break; }
                (d, _) => o.dir = d.to_string(),
            }
            i += 1;
        }
        o
    }
}

fn new(name: &str, rest: &[&str]) -> i32 {
    let o = Opts::parse(rest);
    if !o.on.is_empty() {
        return remote::cli(&o.on, &new_args(name, &o.dir, o.wt, &o.agent, &o.profile, &o.account, &o.model, &o.prompt).iter().map(String::as_str).collect::<Vec<_>>(), 90);
    }
    // из сессии бота (NEST_WS = бот) — это его агент: полноценное пространство, но в списке под ботом,
    // и бот узнаёт о смене его статуса (watch.rs)
    let parent = std::env::var(util::WS_VAR).ok().filter(|w| reg::load(w).map(|r| r.bot).unwrap_or(false)).unwrap_or_default();
    match ws::create(name, &o.dir, o.wt, &o.prompt, &agents::Kind::parse(&o.agent), &o.profile, &o.account, &parent, &o.model) {
        Ok((path, inc)) => {
            if !parent.is_empty() { ci::kick(); } // воркер бота — следить за CI/MR его ветки
            if !inc.is_empty() { println!("{inc}"); }
            println!("«{name}» создано: {path}\nоткрыть: {NAME} open {name}"); 0
        }
        Err(e) => { eprintln!("{NAME}: {e}"); 1 }
    }
}

/// Не exec: после detach (Ctrl+B D) в терминале может остаться оболочка — фон терминала вернуть (OSC 111).
fn attach(name: &str) -> i32 {
    if !pty::alive(name) {
        if reg::load(name).is_none() { eprintln!("{NAME}: нет пространства «{name}»"); return 1; }
        if let Err(e) = ws::wake(name) { eprintln!("{NAME}: {e}"); return 1; }
    }
    // агент в держателе (holder.rs): подключиться к нему напрямую, tmux не нужен
    if holder::alive(name) { return holder::attach(name); }
    let argv = tmux::attach_argv(name);
    // в /dev/tty, а не stdout: по ssh -t и при перенаправленном выводе тоже доходит до терминала
    let tty = |s: String| { let _ = std::fs::OpenOptions::new().write(true).open("/dev/tty").and_then(|mut t| std::io::Write::write_all(&mut t, s.as_bytes())); };
    tty(tmux::osc_bg(true));
    let rc = match std::process::Command::new(&argv[0]).args(&argv[1..]).status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => { eprintln!("{NAME}: {e}"); 1 }
    };
    tty(tmux::osc_bg(false));
    rc
}

/// Для других машин (remote::poll): пространства nest этой машины — JSON-массивом. Статус — как в панелях.
fn ls_json() {
    println!("{}", lsjson::snapshot());
}

/// « [opus]» — модель пространства, если задана (nest new --model).
fn model_tag(name: &str) -> String {
    let m = reg::text(name, "model");
    if m.is_empty() { m } else { format!(" [{}]", util::safe_text(&clip(&m, 40), false)) }
}

fn ls() {
    let sessions = pty::list();
    let agents = state::all();
    // «контекст 180K» — сколько токенов перечитывает каждый ответ (строка статуса Claude, state::context)
    let ctx = |sid: &str| state::context(sid).map(|(u, _)| format!("контекст {}", state::tokens(u))).unwrap_or_default();
    for s in &sessions {
        let a = agents.iter().find(|a| a.ws.as_deref() == Some(s.name.as_str()));
        let st = a.map(|a| a.state.label()).unwrap_or("оболочка");
        let since = a.map(|a| a.since).unwrap_or(s.created);
        let w = reg::load(&s.name);
        let prof = w.as_ref().map(|w| w.profile_name()).unwrap_or_else(|| profile::DEFAULT.into());
        if !iso::shown(&prof) { continue; }
        let sid = a.map(|a| a.session.clone()).or_else(|| w.map(|w| w.session)).unwrap_or_default();
        println!("{:<20} {:<10} {:<10} {:>4}  {:<14} {}{}", s.name, clip(&prof, 10), st, age(since), ctx(&sid), clip(&s.path, 60), model_tag(&s.name));
    }
    for w in reg::all().iter().filter(|w| !sessions.iter().any(|s| s.name == w.name) && iso::shown(&w.profile_name())) {
        println!("{:<20} {:<10} {:<10} {:>4}  {:<14} {}{}", w.name, clip(&w.profile_name(), 10), "спит", age(w.touched.max(w.created)), ctx(&w.session), clip(&w.dir, 60), model_tag(&w.name));
    }
    for a in agents.iter().filter(|a| a.ws.as_ref().map(|w| !sessions.iter().any(|s| &s.name == w)).unwrap_or(true) && iso::shown(&a.profile())) {
        println!("{:<20} {:<10} {:<10} {:>4}  {:<14} {} (обычный терминал)", clip(&a.name(), 20), clip(&a.profile(), 10), a.state.label(), age(a.since), ctx(&a.session), clip(&a.cwd, 60));
    }
}

/// Для дашборда (conky/Lua, раз в 6 с): профили, аккаунты и пространства строками через табуляцию —
/// Lua не разбирает JSON и не читает файлы входа. Токенов здесь нет: почта, тариф, состояние входа.
///   P⇥профиль⇥цвет
///   A⇥профиль⇥аккаунт⇥агент⇥почта⇥тариф⇥ok|warn|none⇥коротко о входе
///   W⇥профиль⇥пространство⇥агент⇥бот 0/1⇥бот-хозяин⇥working|waiting|done|idle|shell|sleep⇥аккаунт
fn dash() {
    let tab = |s: &str| util::safe_text(s, false); // и \t/\n → пробел (поля TSV)
    for p in profile::all() {
        println!("P\t{}\t{}", tab(&p.name), tab(&p.color));
    }
    for a in profile::accounts() {
        let i = accinfo::get(&a);
        let (login, lvl) = i.login_short();
        println!("A\t{}\t{}\t{}\t{}\t{}\t{lvl}\t{}", tab(&a.profile), tab(&a.name), tab(&a.agent),
                 tab(i.email.as_deref().unwrap_or("")), tab(i.plan.as_deref().unwrap_or("")), tab(&login));
    }
    let live: Vec<String> = pty::list().into_iter().map(|s| s.name).collect();
    let agents = state::all();
    for w in reg::all() {
        let st = match agents.iter().find(|a| a.ws.as_deref() == Some(w.name.as_str())) {
            Some(a) => a.state.key(),
            None if live.contains(&w.name) => "shell",
            None => "sleep",
        };
        let agent = agents::Kind::parse(&w.agent).key();
        println!("W\t{}\t{}\t{}\t{}\t{}\t{st}\t{}", tab(&w.profile_name()), tab(&w.name), tab(&agent),
                 w.bot as u8, tab(&w.parent), tab(&w.account_name()));
    }
}

/// Для polybar: «⌨ 2  ✋ 1» — сколько агентов работает и сколько ждут тебя; пусто, если никого.
fn bar() {
    let agents = state::all();
    let working = agents.iter().filter(|a| a.state == St::Working).count();
    let waiting = agents.iter().filter(|a| a.state == St::Waiting).count();
    let notes = inbox::all().len();
    if agents.is_empty() && notes == 0 {
        println!();
        return;
    }
    let c = Colors::load();
    let mut out = format!("%{{F{}}}\u{f120}%{{F-}} {}", c.hex("accent"), agents.len());
    if working > 0 {
        out.push_str(&format!("  %{{F{}}}\u{f110}%{{F-}} {working}", c.hex("accent")));
    }
    if waiting > 0 {
        out.push_str(&format!("  %{{F{}}}\u{f256} {waiting}%{{F-}}", c.hex("yellow")));
    }
    if notes > 0 {
        // конверт — сообщения ботов в «Нужно тебе»
        out.push_str(&format!("  %{{F{}}}\u{f0e0} {notes}%{{F-}}", c.hex("yellow")));
    }
    println!("{}", out.trim_start());
}

/// Хуки статуса в settings.json (Claude) и hooks.json (Codex) каждого аккаунта. Наши записи узнаём
/// по «nest hook» в команде; повторный запуск заменяет их (путь мог поменяться), чужие не трогает.
fn setup(remove: bool) -> i32 {
    let mut code = 0;
    for acc in profile::accounts() {
        code |= setup_account(&acc, remove);
    }
    // свой rootless Docker у каждого профиля (сокет-юнит, подсети, лимит); --remove его не трогает
    #[cfg(feature = "delyos")]
    if !remove {
        for p in profile::all() {
            match docker::enable(&p.name) {
                Ok(notes) => for n in notes { println!("{n}"); },
                Err(e) => eprintln!("{NAME}: {e}"),
            }
        }
    }
    code
}

/// Хуки (и строку статуса Claude) одного аккаунта. У стандартных (~/.claude, ~/.codex) команда
/// прежняя, без --account — уже подключённые хуки остаются как были.
fn setup_account(acc: &profile::Account, remove: bool) -> i32 {
    // правила (общие + профиля) — блоком в CLAUDE.md / AGENTS.md аккаунта; --remove убирает блок
    match rules::sync(acc, remove) {
        Ok(true) => println!("правила: {}", rules::target(acc).display()),
        Ok(false) => {}
        Err(e) => eprintln!("{NAME}: {e}"),
    }
    // общие скиллы (ссылки в <аккаунт>/skills) и плагины Claude; --remove убирает то, что ставил nest
    skills::sync_print(acc, remove);
    for n in skills::sync_plugins(acc, remove) { println!("{n}"); }
    // общие MCP-серверы (mcpServers в .claude.json / блок в config.toml); --remove убирает поставленное nest
    mcpsync::sync_print(acc, remove);
    // общие настройки Claude (фрагменты → settings.json аккаунта); --remove убирает поставленное nest
    settings::sync_print(acc, remove);
    // общая история профиля (у стандартных аккаунтов ничего не делает)
    if !remove {
        match profile::share_history(acc) {
            Ok(notes) => for n in notes { println!("{n}"); },
            Err(e) => eprintln!("{NAME}: {e}"),
        }
    }
    let exe = crate::util::nest_bin();
    let flag = if acc.dir.is_some() { format!(" --account {}", acc.name) } else { String::new() };
    let conf = acc.config_dir();
    if acc.agent == "claude" {
        let settings = conf.join("settings.json");
        let code = setup_file(&settings, &HOOK_EVENTS, &format!("{exe} hook claude{flag}"), 5, remove);
        claude_statusline(&settings, &format!("{exe} statusline{flag}"), remove);
        return code;
    }
    // Codex: стандартный — только если он установлен (иначе не создаём ~/.codex). При первом запуске
    // Codex сам попросит просмотреть и одобрить новые хуки — это его защита, обходить её не будем.
    let codex_bin = std::env::var("PATH").unwrap_or_default().split(':')
        .any(|d| std::path::Path::new(d).join("codex").is_file());
    if codex_bin || conf.is_dir() {
        // 3 с: больше Codex не даёт для SessionEnd и предупреждает при каждом запуске
        return setup_file(&conf.join("hooks.json"), &CODEX_EVENTS, &format!("{exe} hook codex{flag}"), 3, remove);
    }
    0
}

/// Строка статуса Claude Code = `nest statusline`: только через неё Claude отдаёт лимиты подписки
/// (5 часов / неделя). Свою строку статуса владельца не трогаем — ставим, только если её нет
/// или она уже наша (тогда обновляем путь); `--remove` убирает только нашу.
fn claude_statusline(path: &std::path::Path, command: &str, remove: bool) {
    let Ok(text) = iso::read(path) else { return };
    let Ok(mut v) = serde_json::from_str::<Value>(&text) else { return };
    let ours = v["statusLine"]["command"].as_str().map(|c| c.contains(&format!("{} statusline", util::NAME))).unwrap_or(false);
    let free = v.get("statusLine").map(Value::is_null).unwrap_or(true);
    if remove {
        if ours { if let Some(o) = v.as_object_mut() { o.remove("statusLine"); } } else { return; }
    } else if ours || free {
        v["statusLine"] = json!({ "type": "command", "command": command, "padding": 0 });
    } else {
        println!("у Claude ({}) уже своя строка статуса — лимиты этого аккаунта на дашборде не появятся (её не трогаю)", path.display());
        return;
    }
    let _ = iso::write(path, serde_json::to_string_pretty(&v).unwrap() + "\n");
}

// ---------- профили и аккаунты ----------

fn profile_list() {
    let accs = profile::accounts();
    for p in profile::all() {
        let mine: Vec<String> = accs.iter().filter(|a| a.profile == p.name)
            .map(|a| format!("{} ({})", a.name, agents::Kind::parse(&a.agent).title())).collect();
        let mut git = if p.git_email.is_empty() && p.ssh_key.is_empty() { "git общий".to_string() }
                  else { format!("git {} {}", p.git_email, p.ssh_key) };
        if !p.remotes.is_empty() { git.push_str(&format!("  пуш только в: {}", p.remotes.join(", "))); }
        let ssh = match (profile::ssh_config(&p), p.ssh_config.is_empty()) {
            (Some(c), true) => format!("{} (найден сам)", util::tilde(&c)),
            (Some(c), false) => util::tilde(&c),
            (None, false) => format!("{} — файла нет", p.ssh_config),
            (None, true) => "общий (~/.ssh)".into(),
        };
        println!("{:<12} {:<8} проекты {}  боты {}  доски {}  {}\n             ssh: {}{}\n             аккаунты: {}", p.name, p.color, p.projects, p.bots, boards::dir_spec(&p.name), git, ssh,
                 docker_line(&p.name), if mine.is_empty() { "—".into() } else { mine.join(", ") });
    }
}

/// Строка Docker профиля в nest profile list.
#[cfg(feature = "delyos")]
fn docker_line(name: &str) -> String {
    let mem = docker::mem_of(name);
    format!("\n             docker: {} · лимит {}", util::tilde(&docker::sock(name)), if mem.is_empty() { "по умолчанию".into() } else { mem })
}
#[cfg(not(feature = "delyos"))]
fn docker_line(_name: &str) -> String { String::new() } // Docker профилей — только в DelyOS

/// nest profile glab <имя> [хост] — `glab auth login` в папке glab профиля (токен вводит владелец; nest
/// его не видит). С окружением агента профиля: ssh и git профиля — для git-операций glab.
/// Хост входа: аргумент, иначе из «пуш только в», иначе у основного — gitlab.com (там репозиторий DelyOS).
fn glab_login_host(p: &profile::Profile, arg: Option<&str>) -> Option<String> {
    arg.map(str::to_string).or_else(|| profile::glab_host(p)).or_else(|| (p.name == profile::DEFAULT).then(|| "gitlab.com".into()))
}

fn profile_glab(name: &str, rest: &[&str]) -> i32 {
    // основной до переноса — glab владельца; после (изолирован) у его агентов свой GLAB_CONFIG_DIR в доме агента
    if name == profile::DEFAULT && !profile::isolated(name) {
        eprintln!("{NAME}: у {} glab обычный (~/.config/glab-cli): glab auth login", profile::DEFAULT);
        return 1;
    }
    if !profile::exists(name) { eprintln!("{NAME}: нет профиля «{name}»"); return 1; }
    let p = profile::get(name);
    let Some(host) = glab_login_host(&p, rest.first().copied()) else {
        eprintln!("{NAME}: хост не знаю — {NAME} profile glab {name} gitlab.example.com");
        return 2;
    };
    let env = profile::env(name, None);
    let gd = util::expand(&profile::glab_dir(name).to_string_lossy());
    println!("вход glab профиля «{name}» на {host}: {}", gd.display());
    // glab требует 600 у каждого своего файла и права существующих не чинит (adopt до исправления давал 660) —
    // от имени хозяина папки
    if gd.is_dir() {
        if let Err(e) = iso::sh(&gd, "find \"$1\" -type f ! -perm 600 -exec chmod 600 {} +", &[&gd], None) {
            eprintln!("{NAME}: права {}: {e}", util::tilde(&gd));
        }
    }
    // изолирован — токен у агента: вход от его имени
    match iso::command_of(name, "glab", &env).args(["auth", "login", "--hostname", &host]).status() {
        Ok(s) if s.success() => 0,
        Ok(_) => 1,
        Err(e) => { eprintln!("{NAME}: glab: {e} (не установлен?{})", if cfg!(feature = "delyos") { " он в packages.txt — sudo install.sh" } else { "" }); 1 }
    }
}

/// nest profile new|set <имя> [--color c] [--projects d] [--bots d] [--git-name n] [--git-email e] [--ssh-key k] [--ssh-config f]
/// Проверка и запись — profile::store (та же, что у экрана профилей).
fn profile_set(name: &str, rest: &[&str], create: bool) -> i32 {
    let mut p = profile::get(name);
    if create {
        p.color = profile::next_color();
    }
    #[cfg(feature = "delyos")]
    let mut docker_mem: Option<String> = None;
    let mut boards_dir: Option<String> = None;
    let mut i = 0;
    while i + 1 < rest.len() {
        let v = rest[i + 1].to_string();
        match rest[i] {
            "--color" => p.color = v,
            "--projects" => p.projects = v,
            "--bots" => p.bots = v,
            "--git-name" => p.git_name = v,
            "--git-email" => p.git_email = v,
            "--ssh-key" => p.ssh_key = v,
            "--ssh-config" => p.ssh_config = v,
            "--remotes" => p.remotes = profile::parse_remotes(&v),
            "--boards" => {
                let v = if v == "-" || v == "default" { String::new() } else { v };
                if !(v.is_empty() || v.starts_with('/') || v.starts_with('~')) {
                    eprintln!("{NAME}: --boards: полный путь или ~/… (вернуть по умолчанию — default)");
                    return 2;
                }
                boards_dir = Some(v);
            }
            #[cfg(feature = "delyos")]
            "--docker-mem" => {
                let v = if v == "-" || v == "default" { String::new() } else { v };
                if !v.is_empty() && docker::parse_mem(&v).is_none() {
                    eprintln!("{NAME}: --docker-mem: например 6G или 1500M (не меньше 256M); вернуть общий — default");
                    return 2;
                }
                docker_mem = Some(v);
            }
            k => { eprintln!("{NAME}: не знаю ключ {k}"); return 2; }
        }
        i += 2;
    }
    if i < rest.len() {
        eprintln!("{NAME}: у {} нет значения", rest[i]);
        return 2;
    }
    match profile::store(&p, create) {
        Ok(warn) => {
            for w in warn { println!("внимание: {w}"); }
            println!("профиль «{name}»: проекты {}, боты {}", p.projects, p.bots);
            if let Some(b) = boards_dir {
                if let Err(e) = profile::set_field(name, "boards", &b) { eprintln!("{NAME}: {e}"); return 1; }
                println!("доски: {}", boards::dir_spec(name));
            }
            #[cfg(feature = "delyos")]
            if let Some(m) = docker_mem {
                let r = profile::set_field(name, "docker_mem", &m).and_then(|_| docker::apply_mem(name));
                match r {
                    Ok(_) => println!("Docker: лимит памяти {} (dockerd и все контейнеры профиля)", if m.is_empty() { "по умолчанию (4G/5G)".into() } else { m }),
                    Err(e) => { eprintln!("{NAME}: {e}"); return 1; }
                }
            }
            #[cfg(feature = "delyos")]
            if create {
                println!("Docker профиля: DOCKER_HOST=unix://{} (свой rootless dockerd, поднимется при первой команде)", docker::sock(name).display());
            }
            if create { profile::ensure_agent_user(name); }
            if create && profile::accounts().iter().all(|a| a.profile != name) {
                println!("аккаунта у него пока нет: {NAME} account add {name}-claude --profile {name}");
            }
            0
        }
        Err(e) => {
            eprintln!("{NAME}: {e}");
            if create && profile::exists(name) { eprintln!("поменять: {NAME} profile set {name} …"); }
            1
        }
    }
}

/// Аккаунты: почта, тариф, вход (срок токена — только если он есть в файлах), лимиты. Токены не выводятся.
fn account_list() {
    for a in profile::accounts() {
        let i = accinfo::get(&a);
        let dir = a.config_dir().to_string_lossy().replace(&home().to_string_lossy().to_string(), "~");
        println!("{:<16} {:<7} профиль {:<12} {}", a.name, agents::Kind::parse(&a.agent).title(), a.profile, dir);
        println!("    {}", i.who());
        println!("    {}", i.login_text().0);
        println!("    лимиты: {}", i.limits_text().unwrap_or_else(|| "ещё не видел (появятся после первого ответа агента)".into()));
    }
}

/// nest account token <аккаунт> [--rm]: токен `claude setup-token` (вход на второй машине: /login на одной выбивает
/// другую) — файлом 600 в папку аккаунта; claude-auth (ccs, nest run) отдаёт его claude как CLAUDE_CODE_OAUTH_TOKEN.
/// Ввод — только с терминала, без эха; токен не печатается и никуда, кроме этого файла, не пишется.
fn account_token(name: &str, rm: bool) -> i32 {
    let Some(acc) = profile::account(name) else { eprintln!("{NAME}: нет аккаунта «{name}»"); return 1; };
    if acc.agent != "claude" { eprintln!("{NAME}: «{name}» — не Claude: токен setup-token только у Claude-аккаунтов"); return 1; }
    let f = acc.config_dir().join(accinfo::TOKEN_FILE);
    let shown = f.to_string_lossy().replace(&home().to_string_lossy().to_string(), "~");
    if rm {
        return match iso::remove(&f) {
            Ok(()) => { println!("токен аккаунта «{name}» удалён ({shown}); вход — снова по /login"); 0 }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => { println!("у «{name}» токена нет"); 0 }
            Err(e) => { eprintln!("{NAME}: {shown}: {e}"); 1 }
        };
    }
    let t = match mcpsync::read_secret_tty(&format!("токен claude setup-token для «{name}» (ввод не виден): ")) {
        Ok(t) => t,
        Err(e) => { eprintln!("{NAME}: {e}"); return 1; }
    };
    if let Err(e) = check_token(t.trim()) { eprintln!("{NAME}: {e} — не записал"); return 1; }
    // временный файл рядом (umask 077 — 600 с рождения), потом rename; в доме агента — от его имени
    let script = "umask 077; t=\"$1.nest-tmp\"; rm -f -- \"$t\" && cat > \"$t\" && chmod 600 -- \"$t\" && exec mv -f -- \"$t\" \"$1\"";
    match iso::sh(&f, script, &[&f], Some(format!("{}\n", t.trim()).as_bytes())) {
        Ok(_) => { println!("токен записан: {shown} (600; значение не показываю). Новые запуски Claude этого аккаунта (ccs, {NAME} run) войдут с ним; уже открытые — после перезапуска"); 0 }
        Err(e) => { eprintln!("{NAME}: {shown}: {e} (папки аккаунта нет? {NAME} account add {name})"); 1 }
    }
}

#[cfg(test)]
#[test]
fn glab_login_host_default() {
    let mut p = profile::get("nest-test-no-such-profile");
    p.remotes = vec![];
    assert_eq!(glab_login_host(&p, None), None);
    assert_eq!(glab_login_host(&p, Some("gl.example.org")).as_deref(), Some("gl.example.org"));
    p.name = profile::DEFAULT.into();
    assert_eq!(glab_login_host(&p, None).as_deref(), Some("gitlab.com"));
    p.remotes = vec!["gitlab.example.com:grp/*".into()];
    assert_eq!(glab_login_host(&p, None).as_deref(), Some("gitlab.example.com"));
}

#[cfg(test)]
#[test]
fn token_format() {
    assert!(check_token(&format!("sk-ant-oat01-{}", "a".repeat(90))).is_ok());
    assert!(check_token("").is_err() && check_token("short").is_err() && check_token(&"a".repeat(5000)).is_err());
    assert!(check_token(&format!("sk-ant {}", "a".repeat(30))).is_err() && check_token(&format!("sk\x1b{}", "a".repeat(30))).is_err());
    assert!(check_token(&format!("ток{}", "a".repeat(30))).is_err());
}

/// Формат токена, без значения в ошибке: печатные ASCII без пробелов, разумная длина.
fn check_token(t: &str) -> Result<(), String> {
    if t.is_empty() { return Err("пусто".into()); }
    if !(20..=4096).contains(&t.len()) { return Err(format!("длина {} — не похоже на токен (ждал 20…4096)", t.len())); }
    if !t.bytes().all(|b| b.is_ascii_graphic()) { return Err("есть пробелы, управляющие или не-ASCII символы".into()); }
    Ok(())
}

/// nest account add <имя> [--agent codex] [--profile П] [--device]: папка аккаунта, хуки и строка статуса в ней,
/// потом вход — агент запускается прямо здесь, в папке аккаунта (логин и пароль вводит владелец).
fn account_add(name: &str, rest: &[&str]) -> i32 {
    // --device — способ входа, не папка: Opts иначе принял бы его за dir
    let device = rest.contains(&"--device");
    let rest: Vec<&str> = rest.iter().copied().filter(|a| *a != "--device").collect();
    let o = Opts::parse(&rest);
    let kind = agents::Kind::parse(&o.agent);
    let acc = match profile::add_account(name, &kind, &o.profile) {
        Ok(a) => a,
        Err(e) => { eprintln!("{NAME}: {e}"); return 1; }
    };
    setup_account(&acc, false);
    println!("аккаунт «{name}» ({}) профиля «{}»: {}", kind.title(), acc.profile, acc.config_dir().display());
    account_login(name, device)
}

/// Аргументы входа: Codex — `codex login` (ссылка в браузере) или `codex login --device-auth`
/// (код вводится на другом устройстве); Claude — сам агент, /login предлагает способы сам (device не влияет).
fn login_cmd(agent: &str, device: bool) -> (&'static str, &'static [&'static str]) {
    match (agent, device) {
        ("codex", true) => ("codex", &["login", "--device-auth"]),
        ("codex", false) => ("codex", &["login"]),
        _ => ("claude", &[]),
    }
}

/// `nest account use`: сменить аккаунт пространства; у бота — спросить про воркеров на другом аккаунте.
fn account_use(ws_name: &str, acc: &str, mut with: bool) -> i32 {
    use std::io::{BufRead, IsTerminal, Write};
    let workers = ws::workers_off(ws_name, acc);
    let mut hint = false;
    if !with && !workers.is_empty() {
        if std::io::stdin().is_terminal() {
            print!("переключить и его воркеров ({} шт.: {})? [y/N] ", workers.len(), workers.join(", "));
            let _ = std::io::stdout().flush();
            let mut s = String::new();
            let _ = std::io::stdin().lock().read_line(&mut s);
            with = matches!(s.trim(), "y" | "Y" | "д" | "Д" | "н" | "Н" | "yes" | "да");
        } else {
            hint = true;
        }
    }
    let r = if with { ws::switch_with_workers(ws_name, acc) } else { ws::switch_account(ws_name, acc) };
    match r {
        Ok(m) => {
            println!("{m}");
            if hint {
                println!("воркеры «{ws_name}» остались на своих аккаунтах ({}) — вместе с ботом: {NAME} account use {ws_name} {acc} --with-workers",
                    workers.join(", "));
            }
            hook::bar_refresh();
            0
        }
        Err(e) => { eprintln!("{NAME}: {e}"); 1 }
    }
}

fn account_login(name: &str, device: bool) -> i32 {
    let Some(acc) = profile::account(name) else { eprintln!("{NAME}: нет аккаунта «{name}»"); return 1; };
    let (bin, args) = login_cmd(&acc.agent, device);
    if std::env::var_os("NEST_LOGIN_DRY").is_some() {
        // проверка разбора без настоящего входа
        println!("{bin} {}", args.join(" "));
        return 0;
    }
    if acc.agent == "codex" {
        println!("вход: {bin} {} в папке аккаунта «{name}»{}", args.join(" "),
                 if device { " — открой показанную ссылку на другом устройстве и введи код" } else { "" });
    } else if accinfo::get(&acc).logged {
        println!("вход заново: Claude в папке аккаунта «{name}» — набери /login, войди, потом /exit");
    } else {
        println!("вход: Claude в папке аккаунта «{name}» (спросит тему и предложит войти; если нет — /login); потом /exit");
    }
    // вход — в папке аккаунта; у изолированного профиля — от имени агента (файл входа его)
    let st = iso::command(&acc.config_dir(), bin, &acc.env()).args(args)
        .current_dir(util::expand(&profile::get(&acc.profile).projects))
        .status();
    match st {
        Ok(s) if s.success() => 0,
        Ok(_) => 1,
        Err(e) => { eprintln!("{NAME}: {bin}: {e}"); 1 }
    }
}

/// Хуки nest в одном файле настроек агента (у Claude и Codex формат одинаковый:
/// {"hooks": {"Событие": [{"hooks": [{"type": "command", "command": …}]}]}}).
/// Наши записи узнаём по «nest hook» в команде; повторный запуск заменяет их, чужие не трогает.
fn setup_file(path: &std::path::Path, events: &[&str], command: &str, timeout: u32, remove: bool) -> i32 {
    // папка аккаунта в доме агента — читаем и пишем от его имени (iso)
    let text = iso::read(path).unwrap_or_else(|_| "{}".into());
    let mut v: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => { eprintln!("{NAME}: {} не разобрать ({e}) — ничего не меняю", path.display()); return 1; }
    };
    let backup = path.with_extension("json.nest-bak");
    if path.exists() && !backup.exists() {
        let _ = iso::write(&backup, &text);
    }
    let ours = |g: &Value| g["hooks"].as_array().map(|hs| hs.iter().any(|h| {
        // «nest hook» не входит в «nestra hook» и наоборот: записи другой сборки — чужие
        h["command"].as_str().map(|c| c.contains(&format!("{} hook", util::NAME))).unwrap_or(false)
    })).unwrap_or(false);

    if !v.is_object() { v = json!({}); }
    if !v["hooks"].is_object() { v["hooks"] = json!({}); }
    for ev in events {
        let mut groups: Vec<Value> = v["hooks"][*ev].as_array().cloned().unwrap_or_default();
        groups.retain(|g| !ours(g));
        if !remove {
            groups.push(json!({ "hooks": [{ "type": "command", "command": command, "timeout": timeout }] }));
        }
        if groups.is_empty() {
            if let Some(h) = v["hooks"].as_object_mut() { h.remove(*ev); }
        } else {
            v["hooks"][*ev] = Value::Array(groups);
        }
    }
    if v["hooks"].as_object().map(|h| h.is_empty()).unwrap_or(false) {
        if let Some(o) = v.as_object_mut() { o.remove("hooks"); }
    }
    let _ = iso::mkdir(path.parent().unwrap());
    match iso::write(path, serde_json::to_string_pretty(&v).unwrap() + "\n") {
        Ok(()) => {
            println!("{} хуки {}: {}", if remove { "убраны" } else { "подключены" }, util::NAME, path.display());
            0
        }
        Err(e) => { eprintln!("{NAME}: {e}"); 1 }
    }
}
