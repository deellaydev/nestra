// Вкладка «изменения»: diff воркера, клик по строке кода — замечание; все замечания — одним сообщением агенту.
import { invoke } from "@tauri-apps/api/core";
import { toast } from "./main";
import "./diff.css";

type L = { at: number; k: string; text: string; new: number | null };
type Note = { at: number; code: string; text: string };
const esc = (s: string) => s.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
let notes: Note[] = [];
let shownWs = "";

export async function show(el: HTMLElement, ws: string) {
  if (ws !== shownWs) notes = [];
  shownWs = ws;
  el.innerHTML = `<p class="hint">загружаю…</p>`;
  let v: { files: { path: string; lines: L[] }[] };
  try { v = await invoke("diff", { ws }); } catch (e) { el.innerHTML = `<p class="hint">${esc(String(e))}</p>`; return; }
  if (shownWs !== ws) return;
  const head = `<div class="diff-bar"><span>${v.files.length ? `${v.files.length} файл(ов) · замечаний: <b>${notes.length}</b>` : "изменений нет — всё закоммичено"}</span>
    <span class="grow"></span><button class="btn" data-refresh>обновить</button>
    <button class="btn primary" data-send ${notes.length ? "" : "disabled"}>замечания → агенту</button></div>`;
  const body = v.files.map((f) => `<div class="diff-file"><h4>${esc(f.path)}</h4>` + f.lines.map((l) => {
    const n = notes.find((x) => x.at === l.at);
    const can = l.k === "add" || l.k === "del" || l.k === "ctx";
    return `<div class="dl dl-${l.k}${can ? " can" : ""}" data-at="${l.at}"><span class="num">${l.new ?? ""}</span><code>${esc(l.text)}</code></div>` +
      (n ? `<div class="note">✎ ${esc(n.text)} <button class="x" data-del="${l.at}" aria-label="убрать">✕</button></div>` : "");
  }).join("") + `</div>`).join("");
  el.innerHTML = head + body;
  const lines = new Map(v.files.flatMap((f) => f.lines).map((l) => [l.at, l]));
  el.querySelector<HTMLButtonElement>("[data-refresh]")!.onclick = () => show(el, ws);
  el.querySelector<HTMLButtonElement>("[data-send]")!.onclick = () =>
    invoke("review_send", { ws, notes }).then(() => { notes = []; toast("замечания отправлены агенту", true); show(el, ws); }, (e) => toast(String(e)));
  el.querySelectorAll<HTMLElement>(".dl.can").forEach((d) => (d.onclick = () => {
    if (d.nextElementSibling?.classList.contains("note-edit")) return;
    const l = lines.get(Number(d.dataset.at))!;
    const ed = document.createElement("form");
    ed.className = "note-edit";
    ed.innerHTML = `<input placeholder="замечание к строке — Enter" value="${esc(notes.find((x) => x.at === l.at)?.text ?? "")}">`;
    d.after(ed);
    const inp = ed.querySelector("input")!;
    inp.focus();
    inp.onkeydown = (e) => { if (e.key === "Escape") ed.remove(); };
    ed.onsubmit = (e) => {
      e.preventDefault();
      notes = notes.filter((x) => x.at !== l.at);
      if (inp.value.trim()) notes.push({ at: l.at, code: l.text, text: inp.value.trim() });
      notes.sort((a, b) => a.at - b.at);
      show(el, ws);
    };
  }));
  el.querySelectorAll<HTMLButtonElement>("[data-del]").forEach((b) => (b.onclick = (e) => {
    e.stopPropagation();
    notes = notes.filter((x) => x.at !== Number(b.dataset.del));
    show(el, ws);
  }));
}
