// Sobreposição durante o jogo: só lê dados do daemon, nunca toca no jogo.
import { t, applyLang } from "./i18n.js";

const invoke = window.__TAURI__.core.invoke;
const $ = (id) => document.getElementById(id);

applyLang(localStorage.getItem("cp_lang") || "en");

const ghz = (m) => (m == null ? "" : m >= 1000 ? `${(m / 1000).toFixed(1)}GHz` : `${m}MHz`);
const gb = (mb) => (mb / 1024).toFixed(1);
async function hwTick() {
try {
const hw = await invoke("get_hw_stats");
$("ov-cpu").textContent = hw.cpu_load_percent == null ? "--" : `${Math.round(hw.cpu_load_percent)}%`;
$("ov-cpu-mhz").textContent = ghz(hw.cpu_mhz);
$("ov-ram-spd").textContent = hw.ram_mts ? `${hw.ram_type || ""} ${hw.ram_mts}`.trim() : "--";
const g = hw.gpus && hw.gpus.length ? [...hw.gpus].sort((a, b) => b.vram_total_mb - a.vram_total_mb)[0] : null;
$("ov-gpu").textContent = g && g.load_percent != null ? `${Math.round(g.load_percent)}%` : "--";
$("ov-gpu-mhz").textContent = g ? ghz(g.clock_mhz) : "";
$("ov-vram").textContent = !g ? "--" : g.vram_used_mb != null ? `${gb(g.vram_used_mb)}/${gb(g.vram_total_mb)}GB` : `${gb(g.vram_total_mb)}GB`;
} catch { /* sem leituras de hardware */ }
}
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
    await hwTick();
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
