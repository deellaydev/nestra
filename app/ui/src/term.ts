// Терминал выбранного агента: xterm.js (DOM-рендер — WebGL у WebKitGTK ненадёжен), байты из бэкенда как есть.
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { invoke, Channel } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

let term: Terminal;
let fit: FitAddon;
let chan: Channel<ArrayBuffer> | null = null;
export let openWs: string | null = null;
let openId: number | null = null; // id открытия у бэкенда: событие «закрыт» — только своего
const enc = new TextEncoder();
const send = (data: number[]) => openWs && invoke("term_input", { data }).catch(() => {});

export function init(el: HTMLElement) {
  term = new Terminal({
    fontFamily: '"DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono", monospace',
    fontSize: 13, scrollback: 5000, cursorBlink: true,
  });
  theme(document.body.className);
  fit = new FitAddon();
  term.loadAddon(fit);
  term.open(el);
  term.onData((d) => send(Array.from(enc.encode(d))));
  term.onBinary((d) => send(Array.from(d, (c) => c.charCodeAt(0) & 255)));
  term.onResize(({ cols, rows }) => openWs && invoke("term_resize", { cols, rows }).catch(() => {}));
  new ResizeObserver(() => el.offsetParent && fit.fit()).observe(el);
  listen<{ id: number }>("term_closed", (e) => { if (e.payload.id === openId) openWs = openId = null; });
}

/** Цвета терминала под тему окна (фон — как у панели терминала в style.css). */
export function theme(t: string) {
  if (!term) return;
  const bg = t === "glass" ? "#17162b" : "#0b0d10";
  term.options.theme = { background: bg, foreground: "#d7dae0", cursor: "#5b9cff", selectionBackground: "#5b9cff55" };
}

/** Подключиться к агенту (прошлый терминал бэкенд закроет сам). */
export async function open(ws: string) {
  const ch = new Channel<ArrayBuffer>();
  ch.onmessage = (b) => { if (chan === ch) term.write(new Uint8Array(b)); };
  chan = ch;
  openWs = ws;
  openId = null;
  term.reset();
  fit.fit();
  try {
    const id: number = await invoke("term_open", { ws, cols: term.cols, rows: term.rows, out: ch });
    if (chan === ch) openId = id; // пока ждали — могли открыть другой
    term.focus();
  } catch (e) {
    term.write(`\r\n[${e}]\r\n`);
    openWs = null;
  }
}

export function close() {
  if (!openWs && !chan) return;
  chan = null;
  openWs = openId = null;
  invoke("term_close");
}
