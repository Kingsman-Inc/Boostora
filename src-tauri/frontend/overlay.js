// Sobreposição durante o jogo: só lê dados do daemon, nunca toca no jogo.
import { t, applyLang } from "./i18n.js";

const invoke = window.__TAURI__.core.invoke;
const $ = (id) => document.getElementById(id);

applyLang(localStorage.getItem("cp_lang") || "en");

async function tick() {
  try {
    const st = await invoke("get_status");
    const s = st.active_session;
    if (!s) return;
    $("ov-title").textContent = s.game_name;
    $("ov-cores").textContent = s.effective_cores == null ? "--" : s.effective_cores.toFixed(1);
    $("ov-bg").textContent = String(s.isolated_background_count);
    const pop = (m) => { let n = 0n; try { n = BigInt(m); } catch {} let c = 0; while (n) { c += Number(n & 1n); n >>= 1n; } return c; };
    const g = pop(s.game_affinity_mask), bg = pop(s.background_affinity_mask);
    $("ov-gcores").textContent = g ? String(g) : "--";
    $("ov-bcores").textContent = bg ? String(bg) : "--";
    const tel = await invoke("get_system_telemetry");
    $("ov-ram").textContent = `${tel.ram_load_percent}%`;
  } catch { /* o daemon pode estar a reiniciar */ }
}

// Move mode (like the Launcher HUD): drag the card, it saves ~0.7 s after you let go.
const card = $("ov");
const win = window.__TAURI__.window.getCurrentWindow();
let moveTimer = null;
let grabbed = false; // only moves after the user pressed the card count
function setEditing(on) {
  card.classList.toggle("editing", on);
  $("ov-hint").hidden = !on;
  grabbed = false;
  clearTimeout(moveTimer);
}
card.addEventListener("mousedown", () => {
  if (!card.classList.contains("editing")) return;
  grabbed = true;
  win.startDragging().catch(() => {});
});
win.onMoved(() => {
  if (!grabbed || !card.classList.contains("editing")) return;
  clearTimeout(moveTimer);
  moveTimer = setTimeout(() => invoke("set_overlay_edit", { editing: false }), 700);
});
window.__TAURI__.event.listen("overlay-edit", (e) => setEditing(!!e.payload));
invoke("get_overlay_edit").then(setEditing).catch(() => {});

let toastTimer = null;
window.__TAURI__.event.listen("clean-done", (e) => {
  const el = $("ov-toast");
  el.textContent = String(e.payload).replace(/ from \d+ background apps/, "");
  el.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { el.hidden = true; }, 3000);
});

invoke("get_hotkey").then((h) => { $("ov-key").textContent = h.label; }).catch(() => {});
window.__TAURI__.event.listen("hotkey-changed", (e) => { $("ov-key").textContent = String(e.payload); });

tick();
setInterval(tick, 1500);
