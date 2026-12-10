// Действия: новый воркер (форма), меню агента (разбудить/усыпить/убить), вопрос агента — карточка над терминалом.
import { invoke } from "@tauri-apps/api/core";
import { state, agent, toast, select, onSelect } from "./main";

const $ = (id: string) => document.getElementById(id)!;
const esc = (s: string) => s.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

function modal(html: string): HTMLDialogElement {
  const d = document.createElement("dialog");
  d.innerHTML = html;
  document.body.append(d);
  d.addEventListener("close", () => d.remove());
  d.showModal();
  return d;
}

/** Подтверждение своим окном (window.confirm в WebKitGTK окна Tauri не показывается). */
function ask(text: string, yes: string): Promise<boolean> {
  return new Promise((res) => {
    const d = modal(`<h2>${esc(text)}</h2><div class="actions"><button class="btn" value="no">Отмена</button><button class="btn danger" value="yes">${esc(yes)}</button></div>`);
    d.querySelectorAll("button").forEach((b) => (b.onclick = () => { res(b.value === "yes"); d.close(); }));
    d.addEventListener("cancel", () => res(false));
  });
}

function newWorker() {
  const d = modal(`<h2>Новый воркер</h2><form method="dialog">
    <label>имя<input name="name" required pattern="[\\p{L}\\p{N}_\\-]{1,40}" placeholder="fix-login"></label>
    <label>папка с git-репозиторием<span class="row"><input name="dir" required placeholder="~/projects/app"><button type="button" class="btn" data-pick>Выбрать…</button></span></label>
    <label>задача<textarea name="task" rows="3" placeholder="что сделать (можно пусто)"></textarea></label>
    <label>агент<select name="agent"><option value="claude">Claude Code</option><option value="codex">Codex</option></select></label>
    <div class="err"></div>
    <div class="actions"><button type="button" class="btn" data-cancel>Отмена</button><button class="btn primary">Создать</button></div></form>`);
  const f = d.querySelector("form")!;
  const v = (n: string) => (f.elements.namedItem(n) as HTMLInputElement).value;
  (f.elements.namedItem("dir") as HTMLInputElement).value = localStorage.getItem("lastDir") || "";
  d.querySelector<HTMLButtonElement>("[data-cancel]")!.onclick = () => d.close();
  d.querySelector<HTMLButtonElement>("[data-pick]")!.onclick = async () => {
    const p: string | null = await invoke("pick_dir");
    if (p) (f.elements.namedItem("dir") as HTMLInputElement).value = p;
  };
  f.onsubmit = async (e) => {
    e.preventDefault();
    const err = d.querySelector(".err")!;
    err.textContent = "создаю…";
    try {
      const name: string = await invoke("new_worker", { name: v("name"), dir: v("dir"), task: v("task"), agent: v("agent") });
      localStorage.setItem("lastDir", v("dir"));
      d.close();
      state.groups = await invoke("agents");
      select(name);
    } catch (x) {
      err.textContent = String(x);
    }
  };
}

const act = (cmd: string, ws: string, ok: string) =>
  invoke(cmd, { ws }).then(() => toast(ok, true), (e) => toast(String(e)));

/** Кнопки агента в строке вкладок: по статусу. */
export function menu() {
  const a = agent(state.sel);
  const m = $("agent-menu");
  if (!a) { m.innerHTML = ""; return; }
  m.innerHTML = (a.st === "sleep" ? `<button class="btn" data-a="wake">разбудить</button>` : `<button class="btn" data-a="sleep">усыпить</button>`) +
    `<button class="btn danger" data-a="kill">убить</button>`;
  m.querySelectorAll<HTMLButtonElement>("button").forEach((b) => (b.onclick = async () => {
    const ws = a.name;
    if (b.dataset.a === "wake") return act("wake", ws, `${ws}: просыпается`);
    if (b.dataset.a === "sleep") return act("sleep", ws, `${ws} уснул — память свободна`);
    if (await ask(`Убить «${ws}» и убрать из списка? Папка и worktree останутся.`, "Убить")) act("kill", ws, `${ws} убран`);
  }));
}

/** Агент ждёт тебя — его вопрос с вариантами над терминалом. */
export async function askCard() {
  const el = $("ask");
  const a = agent(state.sel);
  if (!a || a.st !== "waiting") { el.innerHTML = ""; return; }
  let v: any = null;
  try { v = await invoke("dialog", { ws: a.name }); } catch (e) { el.innerHTML = ""; return; }
  if (state.sel !== a.name) return;
  if (!v) { el.innerHTML = a.msg ? `<div class="q">${esc(a.msg)}</div>` : ""; return; }
  const d = v.dialog;
  const opts = v.can_answer ? (d.options || []).filter((o: any) => o.allowed)
    .map((o: any) => `<button class="btn" data-n="${o.n}">${o.n}. ${esc(o.label)}</button>`).join("") : "";
  el.innerHTML = `<div class="q">${esc(d.text || a.msg || "агент ждёт тебя")}</div>` +
    (opts ? `<div class="opts">${opts}</div>` : `<div class="q" style="color:var(--muted)">${esc(v.why || "ответить можно в терминале ниже")}</div>`);
  el.querySelectorAll<HTMLButtonElement>("[data-n]").forEach((b) => (b.onclick = () =>
    invoke("answer", { ws: a.name, fp: d.fp, n: Number(b.dataset.n) }).then(() => (el.innerHTML = ""), (e) => toast(String(e)))));
}

export function initActions() {
  $("new-worker").onclick = newWorker;
  $("say").onsubmit = async (e) => {
    e.preventDefault();
    const inp = $("say-text") as HTMLInputElement;
    if (!state.sel || !inp.value.trim()) return;
    try {
      await invoke("send", { ws: state.sel, text: inp.value });
      inp.value = "";
    } catch (x) { toast(String(x)); }
  };
  onSelect.push(() => { menu(); askCard(); });
}
