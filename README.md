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

## Сборка DelyOS

В DelyOS этот репозиторий — подмодуль, там он собирается с `--features delyos` и ставится командой `nest`
(свои папки `nest`, изоляция агентов пользователями, телефон, другие машины). Обе сборки живут на одной машине
независимо: каждая видит только своих агентов.
