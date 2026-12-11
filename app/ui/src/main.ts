// Окно Nestra: состояние, события бэкенда, темы, футер.
import "./style.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { render, type Group, type Need, type Agent } from "./tree";
import * as term from "./term";
import { initActions } from "./dialogs";
import * as diff from "./diff";
import * as notes from "./notes";

const $ = (id: string) => document.getElementById(id)!;
export const state = { groups: [] as Group[], needs: [] as Need[], sel: null as string | null };

export function toast(text: string, ok = false) {
  const t = $("toast");
  t.textContent = text;
  t.className = ok ? "on ok" : "on";
  clearTimeout((t as any)._h);
  (t as any)._h = setTimeout(() => (t.className = ""), ok ? 2500 : 6000);
}

export function agent(name: string | null): Agent | undefined {
  return state.groups.flatMap((g) => g.items).find((a) => a.name === name);
}

function setTheme(t: string) {
  document.body.className = t;
  localStorage.setItem("theme", t);
  term.theme(t);
  document.querySelectorAll<HTMLButtonElement>(".theme button").forEach((b) => b.classList.toggle("on", b.dataset.theme === t));
}

const fmtK = (n: number) => (n >= 1e6 ? `${(n / 1e6).toFixed(1).replace(".0", "")}M` : n >= 1e3 ? `${Math.round(n / 1e3)}K` : `${n}`);

async function footer() {
  const f: any = await invoke("footer", { ws: state.sel });
  const parts: string[] = [];
  if (f.week_pct != null) {
    const p = Math.min(100, f.week_pct);
    const color = p < 60 ? "var(--green)" : p < 85 ? "var(--yellow)" : "var(--red)";
    const reset = f.week_reset ? ` · сброс ${new Date(f.week_reset * 1000).toLocaleString("ru", { weekday: "short", hour: "2-digit", minute: "2-digit" })}` : "";
    parts.push(`неделя<span class="bar"><i style="width:${p}%;background:${color}"></i></span><b>${Math.round(p)}%</b>${reset}`);
  } else parts.push(`неделя —`);
  parts.push(f.ctx ? `контекст <b>${fmtK(f.ctx[0])}</b>${f.ctx[1] ? " / " + fmtK(f.ctx[1]) : ""}` : `контекст —`);
  parts.push(f.cost != null ? `задача <b>$${f.cost.toFixed(2)}</b>` : `задача —`);
  $("foot").innerHTML = parts.map((p) => `<span>${p}</span>`).join("");
}

export function redraw() {
  render($("tree"), state.groups, state.needs, state.sel);
  const a = agent(state.sel);
  $("agent-title").textContent = a ? `${a.title || a.name} · ${a.agent} · ${a.dir}` : "";
}

export const onSelect: ((ws: string) => void)[] = [];
/** Открыта другая вкладка (terminal | diff | notes) или другой агент на ней. */
export const onTab: ((tab: string, ws: string) => void)[] = [];
export let tab = "term";

/** Терминал выбранного агента. Спящий не поднимаем сами: подключение разбудило бы его (кнопка «разбудить»). */
function openTerm() {
  const a = agent(state.sel);
  const empty = $("term-empty");
  if (!a || a.st === "sleep") {
    term.close();
    empty.textContent = a ? `«${a.title || a.name}» спит — «разбудить» вверху` : "Выбери агента слева";
    empty.style.display = "";
    return;
  }
  empty.style.display = "none";
  if (term.openWs !== a.name) term.open(a.name);
}

function showTab(t: string) {
  tab = t;
  document.body.dataset.tab = t;
  document.querySelectorAll<HTMLElement>(".tabs [data-tab]").forEach((b) => b.classList.toggle("on", b.dataset.tab === t));
  document.querySelectorAll<HTMLElement>(".pane").forEach((p) => p.classList.toggle("on", p.id === `pane-${t}`));
  if (t === "term") openTerm(); else term.close(); // подключён только видимый терминал
  if (state.sel) onTab.forEach((f) => f(t, state.sel!));
}
document.querySelectorAll<HTMLButtonElement>(".tabs [data-tab]").forEach((b) => (b.onclick = () => showTab(b.dataset.tab!)));

export function select(ws: string) {
  state.sel = ws;
  redraw();
  footer();
  showTab(tab);
  onSelect.forEach((f) => f(ws));
}

async function refreshNeeds() {
  state.needs = await invoke("needs");
  redraw();
}

$("tree").addEventListener("click", async (e) => {
  const t = e.target as HTMLElement;
  const done = t.closest<HTMLElement>("[data-done]");
  if (done) {
    await invoke("needs_done", { id: done.dataset.done });
    return refreshNeeds();
  }
  const it = t.closest<HTMLElement>("[data-ws]");
  if (it?.dataset.ws && agent(it.dataset.ws)) select(it.dataset.ws);
});

document.querySelectorAll<HTMLButtonElement>(".theme button").forEach((b) => (b.onclick = () => setTheme(b.dataset.theme!)));

async function start() {
  initActions();
  onTab.push((t, ws) => {
    if (t === "diff") diff.show($("pane-diff"), ws);
    if (t === "notes") notes.show($("pane-notes"), ws);
  });
  const opts: { theme: string | null; select: string | null; tab: string | null; missing: string | null; note: string | null } =
    await invoke("start_opts");
  // поставили только окно — в шапке, пока не поставят nestra; иначе — предел памяти не поставился
  if (opts.missing || opts.note) {
    const m = document.querySelector<HTMLElement>("header .grow")!;
    m.textContent = opts.missing || opts.note;
    m.style.cssText = `color:var(--${opts.missing ? "red" : "yellow"});text-align:center;font-size:12px`;
  }
  if (opts.tab && ["term", "diff", "notes"].includes(opts.tab)) tab = opts.tab;
  setTheme(opts.theme || localStorage.getItem("theme") || "dark");
  term.init($("term"));
  // подписка — до первой загрузки: изменение между ними иначе потерялось бы; событие новее загрузки — она не нужна
  let fresh = false;
  await listen<Group[]>("agents", (e) => {
    fresh = true;
    const before = agent(state.sel)?.st;
    state.groups = e.payload;
    redraw();
    const now = agent(state.sel)?.st;
    if (tab === "term" && before !== now && (before === "sleep" || now === "sleep")) openTerm(); // проснулся / уснул
    onSelect.forEach((f) => state.sel && now !== before && f(state.sel));
    if (state.sel) footer();
    refreshNeeds(); // «Нужно тебе» меняется вместе со статусами агентов
  });
  const groups: Group[] = await invoke("agents");
  if (!fresh) state.groups = groups;
  await refreshNeeds();
  footer();
  if (opts.select && agent(opts.select)) select(opts.select);
}
start();
