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
$("ov-temp").textContent = g && g.temp_c != null ? `${g.temp_c}°C` : t("n/a");
$("ov-pwr").textContent = g && g.power_w != null ? `${Math.round(g.power_w)}W` : "";
$("ov-vram").textContent = !g ? "--" : g.vram_used_mb != null ? `${gb(g.vram_used_mb)}/${gb(g.vram_total_mb)}GB` : `${gb(g.vram_total_mb)}GB`;
} catch { /* sem leituras de hardware */ }
}
const MODE_COL = { gamer: ["#38bdf8", "Gamer"], competitive: ["#f43f5e", "Competitive"], streamer: ["#a855f7", "Streamer"], work: ["#10b981", "Work"], quiet: ["#f59e0b", "Battery & quiet"] };
function modeTick() {
  const m = MODE_COL[localStorage.getItem("boostora_mode") || ""];
  $("ov").style.setProperty("--ac", m ? m[0] : "#34d399");
  $("ov-mode-name").textContent = m ? t(m[1]) : t("No mode");
}
let slowAt = 0;
async function slowTick() {
  if (Date.now() - slowAt < 8000) return;
  slowAt = Date.now();
  try { const p = await invoke("powerplan_status"); $("ov-plan").hidden = !p.active; $("ov-plan-name").textContent = p.active ? "Boostora" : ""; } catch {}
  try { const n = await invoke("nvidia_status"); $("ov-nv").hidden = !(n.available && n.items.length && n.items.every((i) => i.on)); } catch {}
}
const ITEM_KEYS = ["fps", "ms", "low", "cpu", "gpu", "vram", "ram", "cores", "temp", "key", "mode", "plan", "nvidia", "frozen", "quiet", "split"];
function applyItems() {
  let off = [];
  try { off = JSON.parse(localStorage.getItem("cp_overlay_off") || "[]"); } catch {}
  document.querySelectorAll("[data-k]").forEach((el) => el.classList.toggle("cfg-off", off.includes(el.dataset.k)));
  const card = $("ov");
  let rows = 0;
  ["ov-row1", "ov-row2", "ov-row3"].forEach((id) => {
    const row = $(id);
    const any = [...row.children].some((c) => !c.hidden && getComputedStyle(c).display !== "none");
    row.classList.toggle("cfg-off", !any);
    if (any) rows++;
  });
  card.classList.toggle("one-row", rows <= 1);
  // The status row stretches to the width of the rows above it, so the hotkey stays on the right.
  card.style.minWidth = "";
}
async function fpsTick() {
  try {
    const f = await invoke("get_fps");
    $("ov-fps").textContent = f.fps > 0 ? String(f.fps) : "--";
    $("ov-ms").textContent = f.fps > 0 && f.ms > 0 ? f.ms.toFixed(1) : "--";
    $("ov-low").textContent = f.low1 > 0 ? String(f.low1) : "--";
  } catch { /* sem leitura de FPS */ }
}
async function tick() {
  modeTick(); slowTick(); fpsTick(); applyItems();
  try {
    const st = await invoke("get_status");
    const s = st.active_session;
    if (!s) return;
    $("ov-title").textContent = s.game_name;
    $("ov-frozen").hidden = !s.frozen_count; $("ov-frozen-n").textContent = String(s.frozen_count || 0);
    $("ov-quiet").hidden = !s.notifications_silenced;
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

// Benchmark banner: the app tells the overlay what is going on (countdown, measuring, done).
window.__TAURI__.event.listen("bench-progress", (e) => {
  const el = $("ov-toast");
  const txt = String(e.payload || "");
  clearTimeout(toastTimer);
  el.hidden = !txt; el.textContent = txt;
});

invoke("get_hotkey").then((h) => { $("ov-key").textContent = h.label; }).catch(() => {});
window.__TAURI__.event.listen("hotkey-changed", (e) => { $("ov-key").textContent = String(e.payload); });

// The window always matches the card, so the overlay adapts to what the user chose to show.
let lastSize = "";
function reportSize() {
  const r = $("ov").getBoundingClientRect();
  const key = `${Math.ceil(r.width)}x${Math.ceil(r.height)}`;
  if (key === lastSize) return;
  lastSize = key;
  invoke("set_overlay_size", { w: Math.ceil(r.width), h: Math.ceil(r.height) }).catch(() => {});
}
new ResizeObserver(reportSize).observe($("ov"));
window.__TAURI__.event.listen("overlay-edit", () => setTimeout(reportSize, 80));
tick();
setInterval(tick, 1000);
