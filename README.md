# Nestra

Терминальный менеджер агентов Claude Code и Codex: агенты живут в сессиях tmux, nestra показывает их статусы
(работает / ждёт тебя / готово), даёт открыть, усыпить и поднять разговор, раздаёт задачи воркерам в git worktree,
ведёт ботов с памятью и расписанием.

**В разработке.** Пока только Linux.

## Установка

Нужны Rust (cargo), tmux и сам агент — `claude` (Claude Code) и/или `codex`.

```sh
cargo install --git https://github.com/deellaydev/nestra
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

## Сборка DelyOS

В DelyOS этот репозиторий — подмодуль, там он собирается с `--features delyos` и ставится командой `nest`
(свои папки `nest`, изоляция агентов пользователями, телефон, другие машины). Обе сборки живут на одной машине
независимо: каждая видит только своих агентов.
