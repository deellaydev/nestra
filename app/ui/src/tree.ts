// Дерево слева: «Нужно тебе», проекты → воркеры, «Боты». Статусы — те же значки и слова, что у TUI (style.rs).
export type Agent = { name: string; title: string; agent: string; bot: boolean; parent: string; dir: string; st: string; since: number; task: string; msg: string };
export type Group = { title: string; dir: string; bot: boolean; items: Agent[] };
export type Need = { id: string; from: string; task: string; text: string; ts: number };

export const MARKS: Record<string, [string, string]> = {
  waiting: ["●", "ждёт тебя"], crashed: ["✗", "упал"], working: ["◐", "работает"], done: ["✓", "готово"],
  idle: ["○", "свободен"], closed: ["■", "закрылся"], start: ["…", "запуск"], sleep: ["☾", "спит"],
};

const esc = (s: string) => s.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

export function age(ts: number): string {
  const s = Math.max(0, Date.now() / 1000 - ts);
  if (!ts) return "";
  if (s < 60) return "сейчас";
  if (s < 3600) return `${Math.floor(s / 60)} мин`;
  if (s < 86400) return `${Math.floor(s / 3600)} ч`;
  return `${Math.floor(s / 86400)} дн`;
}

export function render(el: HTMLElement, groups: Group[], needs: Need[], sel: string | null) {
  let h = "";
  if (needs.length) {
    h += `<div class="group"><h3>Нужно тебе <span class="count">${needs.length}</span></h3>`;
    for (const n of needs) {
      h += `<div class="item need" data-need="${esc(n.id)}" data-ws="${esc(n.from)}"><span class="st" style="color:var(--magenta)">✉</span>` +
        `<span class="name">${esc(n.from)}${n.task ? " · " + esc(n.task) : ""}</span>` +
        `<button class="x" data-done="${esc(n.id)}" title="убрать" aria-label="убрать">✕</button><span class="sub">${esc(n.text)}</span></div>`;
    }
    h += `</div>`;
  }
  if (!groups.length) h += `<p class="hint">Воркеров пока нет — создай воркера: «+ воркер» вверху.</p>`;
  for (const g of groups) {
    h += `<div class="group"><h3 title="${esc(g.dir)}">${esc(g.title)}</h3>`;
    for (const a of g.items) {
      const [icon, label] = MARKS[a.st] ?? MARKS.idle;
      const sub = a.st === "waiting" || a.st === "done" ? a.msg || a.task : a.task;
      h += `<button class="item${a.name === sel ? " sel" : ""}" data-ws="${esc(a.name)}" title="${esc(label)}">` +
        `<span class="st st-${esc(a.st)}" aria-label="${esc(label)}">${icon}</span><span class="name">${esc(a.title || a.name)}</span>` +
        `<span class="age">${age(a.since)}</span>${sub ? `<span class="sub">${esc(sub.split("\n")[0])}</span>` : ""}</button>`;
    }
    h += `</div>`;
  }
  el.innerHTML = h;
}
