// Окно Nestra: состояние, события бэкенда, темы, футер.
import "./style.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { render, type Group, type Need, type Agent } from "./tree";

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

export function select(ws: string) {
  state.sel = ws;
  redraw();
  footer();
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
  const forced: string | null = await invoke("theme_override");
  setTheme(forced || localStorage.getItem("theme") || "dark");
  state.groups = await invoke("agents");
  await refreshNeeds();
  footer();
  await listen<Group[]>("agents", (e) => {
    state.groups = e.payload;
    redraw();
    if (state.sel) footer();
    refreshNeeds(); // «Нужно тебе» меняется вместе со статусами агентов
  });
}
start();
