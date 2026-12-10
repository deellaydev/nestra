// Вкладка «заметки»: свободный текст владельца к воркеру (сохраняется сам), «→ агенту» — отправить его сообщением.
import { invoke } from "@tauri-apps/api/core";
import { toast } from "./main";

let timer = 0;

export async function show(el: HTMLElement, ws: string) {
  const text: string = await invoke("notes_get", { ws }).catch(() => "");
  el.innerHTML = `<div class="notes"><textarea placeholder="заметки к воркеру: что проверить, что сказать ему потом…"></textarea>
    <div class="diff-bar"><span class="saved"></span><span class="grow"></span><button class="btn primary">→ агенту</button></div></div>`;
  const ta = el.querySelector("textarea")!;
  const saved = el.querySelector(".saved")!;
  ta.value = text;
  const save = () => invoke("notes_set", { ws, text: ta.value }).then(() => (saved.textContent = "сохранено"), (e) => toast(String(e)));
  ta.oninput = () => { saved.textContent = ""; clearTimeout(timer); timer = window.setTimeout(save, 500); };
  el.querySelector<HTMLButtonElement>("button")!.onclick = () => {
    if (!ta.value.trim()) return;
    invoke("send", { ws, text: ta.value }).then(() => toast("отправлено агенту", true), (e) => toast(String(e)));
  };
}
