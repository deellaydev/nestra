# Nestra

Терминальный менеджер агентов Claude Code и Codex: агенты живут в сессиях tmux, nestra показывает их статусы
(работает / ждёт тебя / готово), даёт открыть, усыпить и поднять разговор, раздаёт задачи воркерам в git worktree,
ведёт ботов с памятью и расписанием.

**В разработке.** Пока только Linux.

## Установка

Нужны Rust (cargo), tmux и сам агент — `claude` (Claude Code) и/или `codex`.

```sh
cargo install --git https://github.com/deellaydev/nestra nestra
nestra setup   # хуки статуса в ~/.claude/settings.json (и ~/.codex/hooks.json, если Codex есть)
nestra         # экран агентов
```

`nestra setup --remove` убирает только свои записи. Данные — `~/.local/share/nestra`, `~/.local/state/nestra`,
`~/.config/nestra`, `~/.cache/nestra`; сокет tmux — `nestra`.

## Держатели (пробно)

`nestra config pty holder` — новые и разбуженные воркеры живут не в tmux, а в своём процессе-держателе
(`nestra pty-hold`, скрытая команда): он владеет терминалом агента и экраном, слушает сокет
`$XDG_RUNTIME_DIR/nestra-pty/<имя>.sock`. Агент переживает смерть tmux-сервера, выход nestra и обновление бинарника.
`nestra attach <имя>` подключает текущий терминал (Ctrl+\ — отключиться, агент работает); окно из экрана nestra —
tmux-сессия с одной панелью `nestra attach`. Боты — всегда в tmux. `nestra config pty tmux` — как раньше (по умолчанию).
Отладка: `nestra pty-screen <имя>` — экран агента; ошибки запуска — `$XDG_RUNTIME_DIR/nestra-pty/<имя>.log`.

## Служба nestd и расписание

Задачи ботов (`nestra bot every <бот> «будни 09:00» <задача>`) и служебные задачи (автосон раз в 5 мин, CI воркерам
раз в 5 мин, уборка worktree раз в час, уборка памяти ботов в 04:30) запускает служба `nestra serve` — один процесс
на пользователя, сокет `$XDG_RUNTIME_DIR/nestrad.sock`. Задача бота — просто файл `jobs/<n>.txt` в папке бота;
время — подмножество OnCalendar systemd («Mon..Fri *-*-* 09:00», «*-*-* 21:00», «hourly»), местное, с переходом на
летнее время. Пропущенное (компьютер спал) запускается один раз после пробуждения; новая задача прошлое не догоняет.
Каждая задача — отдельный процесс (под systemd — в своём scope с лимитом памяти); задача бота — не дольше 30 минут.
Время последних запусков — `~/.local/state/nestra/nestd-last.json`.

Режим по умолчанию — nestd: служба запускается из экрана nestra. `nestra config scheduler nestd` вдобавок включает
автозапуск при входе (`~/.config/systemd/user/nestra-serve.service`, если есть systemd); `nestra config scheduler
systemd` — задачи ботов на таймерах systemd, служба выключена.
`nestra serve status` — задачи, последний и следующий запуск; `nestra serve watch` — события (снимок агентов при каждом
изменении, JSON-строки).

## Окно (Linux, пробно)

`nestra-app` — окно Nestra (Tauri 2): слева дерево (проекты → воркеры со статусом, боты, «Нужно тебе»), справа
терминал выбранного агента и вкладки «изменения» (diff воркера, замечания к строкам — одним сообщением агенту) и
«заметки»; внизу — лимит недели аккаунта, контекст и цена разговора. Действия: новый воркер (в своём git worktree),
сообщение агенту, разбудить/усыпить/убить, ответ на вопрос агента. Две темы — строгая тёмная и «стекло».
Окну нужна программа `nestra` (ищет рядом с собой, в PATH и в `~/.cargo/bin`): терминал — это `nestra attach`,
данные и служба — те же, что у экрана в терминале.

Установка — готовые файлы со страницы [Releases](https://github.com/deellaydev/nestra/releases) (amd64):

```sh
sudo apt install ./nestra-app_<версия>_amd64.deb   # окно + nestra в /usr/bin, tmux — зависимостью
nestra setup
```

Или AppImage без установки: `chmod +x nestra-app_<версия>_amd64.AppImage && ./nestra-app_<версия>_amd64.AppImage`
(nestra внутри; чтобы она была и в терминале, возьми `nestra-linux-x86_64` из того же релиза в `~/.local/bin/nestra`).

Выпуск: версия в `app/tauri.conf.json`, `Cargo.toml`, `app/Cargo.toml` → коммит → `git tag vX.Y.Z && git push origin vX.Y.Z`
(`.github/workflows/release.yml` проверит, что тег совпадает с версией, соберёт и выложит релиз).

Сборка из исходников (пакеты системы: `libwebkit2gtk-4.1-dev libxdo-dev libssl-dev librsvg2-dev build-essential`, и Node.js):

```sh
cd app/ui && npm ci && cd ..
ui/node_modules/.bin/tauri build --bundles deb,appimage   # пакеты — target/release/bundle/{deb,appimage}
# или без пакетов: (cd ui && node build.mjs) && cargo build --release -p nestra-app
```

`cargo build` и `cargo install` в корне окно не собирают (это отдельный пакет workspace).
Память: `nestra config app-memory 600` — окно перезапускает себя в scope systemd с `MemoryMax=600M`
(`MemoryHigh` — 90 %); `off` — без предела (по умолчанию). Без systemd предел недоступен — окно работает без него.

## Сборка DelyOS

В DelyOS этот репозиторий — подмодуль, там он собирается с `--features delyos` и ставится командой `nest`
(свои папки `nest`, изоляция агентов пользователями, телефон, другие машины). Обе сборки живут на одной машине
независимо: каждая видит только своих агентов.
