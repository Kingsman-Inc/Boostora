// Boostora — Tactile Interactive Controller (Gauges, Custom Sliders, Pill Switches, Live IPC)
import { t, applyLang, getLang } from "./i18n.js";

async function invoke(cmd, args) {
  if (!window.__TAURI__?.core?.invoke) throw new Error(t("Tauri runtime not available."));
  return window.__TAURI__.core.invoke(cmd, args);
}

// In-app confirmation dialog (replaces the browser confirm()).
function askConfirm(message, { title = "", ok = t("OK"), danger = false } = {}) {
  return new Promise((resolve) => {
    const dlg = document.getElementById("confirm-modal");
    document.getElementById("cf-title").textContent = title || t("Are you sure?");
    document.getElementById("cf-msg").textContent = message;
    const okB = document.getElementById("cf-ok"), noB = document.getElementById("cf-cancel");
    okB.textContent = ok; noB.textContent = t("Cancel");
    okB.classList.toggle("danger", danger); okB.classList.toggle("primary", !danger);
    const done = (v) => { okB.onclick = noB.onclick = dlg.oncancel = null; if (dlg.open) dlg.close(); resolve(v); };
    okB.onclick = () => done(true);
    noB.onclick = () => done(false);
    dlg.oncancel = (e) => { e.preventDefault(); done(false); };
    dlg.showModal();
    noB.focus();
  });
}

// Tudo o que vem de fora (perfis .toml, processos, logs, Windows) passa por aqui antes de entrar em innerHTML.
const esc = (v) => String(v ?? "").replace(/[&<>"']/g, (ch) => `&#${ch.charCodeAt(0)};`);

const CIRC = 276.5; // 2 * PI * 44
let lastStatus = null;
let profilesCache = [];
let logsCache = [];
let procsCache = [];
let selectedProfileId = null;
let previewProfileId = "";
let rawTomlMode = false;
let ecoMode = false;
let manualTimerActive = false;
const bitmaskSelection = new Set();

const SAMPLE_CONFIGS = {
  ets2: `# Euro Truck Simulator 2 - config.cfg\nuset r_buffer_page_size "10"\nuset t_averaging_window_length "20"\nuset g_traffic "2.5"\nuset r_ssao "2"\n`,
  rocket_league: `[SystemSettings]\nAllowPerFrameSleep=True\nOneFrameThreadLag=True\nDynamicShadows=True\nBloom=True\n`,
  gtav_legacy: `<Settings>\n  <GrassQuality value="3" />\n  <ExtendedDistanceScaling value="0.500000" />\n  <HighDetailStreamingWhileFlying value="true" />\n  <FrameLimit value="0" />\n</Settings>\n`,
};

function paintSlider(el) {
  if (!el) return;
  const min = Number(el.min || 0), max = Number(el.max || 100), val = Number(el.value || 0);
  const pct = max === min ? 0 : ((val - min) / (max - min)) * 100;
  el.style.setProperty("--pct", `${pct}%`);
}

function setGauge(id, pct) {
  const el = document.getElementById(id);
  if (!el) return;
  el.style.width = `${Math.max(0, Math.min(100, Number(pct) || 0))}%`;
}

let toastTimer;
function showToast(msg) {
  const el = document.getElementById("toast");
  if (!el) return;
  el.textContent = msg;
  el.classList.toggle("error", /^(Erro|Error)/i.test(msg));
  el.classList.add("visible");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("visible"), 4000);
}

// Corre uma ação com spinner no botão, bloqueia cliques repetidos e mostra falhas.
async function runBusy(btn, action) {
  if (btn.getAttribute("aria-busy") === "true") return;
  btn.setAttribute("aria-busy", "true");
  try { await action(); }
  catch (e) { showToast(t("Error: {0}", e)); }
  finally { btn.removeAttribute("aria-busy"); }
}

function switchTab(tab) {
  document.querySelectorAll(".sb-item").forEach((b) => {
    if (b.dataset.tab === tab) b.setAttribute("aria-current", "page");
    else b.removeAttribute("aria-current");
  });
  document.querySelectorAll(".page").forEach((p) => p.classList.toggle("active", p.id === `page-${tab}`));
  document.getElementById("workspace").classList.toggle("on-boost", tab === "boost");
  document.querySelector(".scroller").scrollTop = 0;
  if (tab === "processes") refreshProcesses();
  if (tab === "logs") refreshLogs();
  if (tab === "advanced") refreshTelemetry();
  if (tab === "profiles") refreshProfiles();
}

function simulateProfile(topo, profile) {
  const ordered = [...topo.cores].sort((a, b) =>
    profile.cpu.prefer_p_cores
      ? (b.efficiency_class - a.efficiency_class) || (a.ccd_index - b.ccd_index) || (a.physical_id - b.physical_id)
      : (a.ccd_index - b.ccd_index) || (a.physical_id - b.physical_id)
  );
  const totalPhys = ordered.length;
  const req = profile.cpu.reserved_physical_cores === 0
    ? (topo.is_hybrid && topo.p_core_count > 0 ? topo.p_core_count : Math.max(1, Math.floor(totalPhys / 2)))
    : profile.cpu.reserved_physical_cores;
  const reserved = Math.max(1, Math.min(req, totalPhys >= 2 ? totalPhys - 1 : 1));
  const gameSet = new Set();
  const bgSet = new Set();
  ordered.slice(0, reserved).forEach((c) => {
    if (profile.cpu.include_smt_threads) c.logical_ids.forEach((id) => gameSet.add(id));
    else if (c.logical_ids.length) gameSet.add(c.logical_ids[0]);
  });
  if (profile.background.isolate_background_apps) {
    ordered.slice(reserved).forEach((c) => c.logical_ids.forEach((id) => bgSet.add(id)));
  }
  const allocs = [];
  for (const c of topo.cores) {
    c.logical_ids.forEach((logical_id, idx) => {
      allocs.push({
        logical_id, physical_id: c.physical_id, kind: c.kind, ccd_index: c.ccd_index, is_smt_sibling: idx > 0,
        role: profile.cpu.enable_core_isolation && gameSet.has(logical_id) ? "game" : bgSet.has(logical_id) ? "background" : "idle",
      });
    });
  }
  allocs.sort((a, b) => a.logical_id - b.logical_id);
  return { allocs, gameIds: [...gameSet].sort((a, b) => a - b), bgIds: [...bgSet].sort((a, b) => a - b) };
}

function renderCoreGrid(cores) {
  const grid = document.getElementById("core-grid");
  const topo = lastStatus?.topology;
  const roleName = { game: t("Game"), background: t("Background"), idle: t("System") };

  // Agrupa as threads por núcleo físico e os núcleos por tipo (P/E, ou CCD em AMD).
  const physical = new Map();
  for (const c of cores) {
    const key = `${c.kind}|${c.ccd_index}|${c.physical_id}`;
    if (!physical.has(key)) physical.set(key, []);
    physical.get(key).push(c);
  }
  const groups = new Map();
  for (const threads of physical.values()) {
    threads.sort((a, b) => a.logical_id - b.logical_id);
    const f = threads[0];
    const label = topo?.is_hybrid ? (f.kind === "performance" ? "P-Cores" : "E-Cores")
      : topo && topo.ccd_count > 1 ? `CCD ${f.ccd_index}` : t("Cores");
    const key = topo?.is_hybrid ? `${f.kind}|${label}` : label;
    if (!groups.has(key)) groups.set(key, { label, kind: f.kind, cores: [] });
    groups.get(key).cores.push(threads);
  }
  const count = (role) => cores.filter((c) => c.role === role).length;
  const summary = `<div class="core-summary"><span>${t("Game")} <b>${count("game")}</b> threads</span><span>${t("Background")} <b>${count("background")}</b></span><span>${t("System")} <b>${count("idle")}</b></span></div>`;

  const ordered = [...groups.values()].sort((a, b) => (a.kind === b.kind ? 0 : a.kind === "performance" ? -1 : 1));
  grid.innerHTML = summary + ordered.map((g) => `<div class="core-group">
    <div class="core-group-head"><span>${esc(g.label)}</span><span>${t("{0} cores • {1} threads", g.cores.length, g.cores.reduce((n, th) => n + th.length, 0))}</span></div>
    <div class="core-row">${g.cores.map((t) => `<div class="pcore">
      <span class="pcore-id">#${esc(t[0].physical_id)}</span>
      <span class="pcore-threads">${t.map((c) => `<i class="th role-${esc(c.role)}" title="CPU ${esc(c.logical_id)}${c.is_smt_sibling ? " (SMT)" : ""} • ${roleName[c.role] ?? t("System")}">${esc(c.logical_id)}</i>`).join("")}</span>
    </div>`).join("")}</div>
  </div>`).join("");
}

function renderTopology() {
  if (!lastStatus) return;
  const banner = document.getElementById("mask-banner");
  if (previewProfileId && !lastStatus.active_session) {
    const prof = profilesCache.find((p) => p.meta.id === previewProfileId);
    if (prof) {
      const sim = simulateProfile(lastStatus.topology, prof);
      renderCoreGrid(sim.allocs);
      banner.hidden = false;
      banner.textContent = t("PREVIEW [{0}]: Game → CPUs [{1}] • Background → CPUs [{2}] • Timer {3}ms", prof.meta.name, sim.gameIds.join(","), sim.bgIds.join(","), prof.system.timer_resolution_ms);
      return;
    }
  }
  banner.hidden = true;
  renderCoreGrid(lastStatus.core_allocations);
}

function renderBitmaskBuilder(topo) {
  const grid = document.getElementById("bitmask-grid");
  if (!grid || grid.childElementCount === topo.total_logical_processors) return;
  bitmaskSelection.clear();
  for (let i = 0; i < Math.min(4, topo.total_logical_processors); i++) bitmaskSelection.add(i);
  grid.innerHTML = Array.from({ length: topo.total_logical_processors }, (_, i) =>
    `<button class="bm-cell ${bitmaskSelection.has(i) ? "on" : ""}" aria-pressed="${bitmaskSelection.has(i)}" data-cpu="${i}">CPU ${i}</button>`
  ).join("");
  grid.querySelectorAll(".bm-cell").forEach((btn) => {
    btn.addEventListener("click", () => {
      const id = Number(btn.dataset.cpu);
      if (bitmaskSelection.has(id)) bitmaskSelection.delete(id); else bitmaskSelection.add(id);
      btn.classList.toggle("on", bitmaskSelection.has(id));
      updateBitmaskHex();
    });
  });
  updateBitmaskHex();
}

function updateBitmaskHex() {
  document.querySelectorAll(".bm-cell").forEach((el) => el.setAttribute("aria-pressed", String(bitmaskSelection.has(Number(el.dataset.cpu)))));
  let mask = 0n;
  bitmaskSelection.forEach((id) => { mask |= (1n << BigInt(id)); });
  document.getElementById("bitmask-hex").textContent = "0x" + mask.toString(16).toUpperCase().padStart(4, "0");
}

function computeCurrentBitmaskNumber() {
  let mask = 0;
  bitmaskSelection.forEach((id) => { if (id < 53) mask += Math.pow(2, id); });
  return mask;
}

// Histórico de RAM (60 amostras) desenhado como sparkline, com escala ajustada à variação real.
const ramHistory = [];
function pushRamSample(pct) {
  ramHistory.push(Number(pct) || 0);
  if (ramHistory.length > 60) ramHistory.shift();
  const data = ramHistory.length < 2 ? [ramHistory[0], ramHistory[0]] : ramHistory;
  const w = 120, h = 32, step = w / 59;
  const lo = Math.max(0, Math.min(...data) - 4), hi = Math.min(100, Math.max(...data) + 4);
  const span = Math.max(hi - lo, 10);
  const single = ramHistory.length < 2;
  const pts = data.map((v, i) => [single ? i * w : w - (data.length - 1 - i) * step, h - 2 - ((v - lo) / span) * (h - 4)]);
  const line = pts.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(1)} ${y.toFixed(1)}`).join(" ");
  const svg = document.getElementById("spark-ram");
  svg.querySelector(".spark-line").setAttribute("d", line);
  svg.querySelector(".spark-area").setAttribute("d", `${line} L${w} ${h} L${pts[0][0].toFixed(1)} ${h} Z`);
}

// Núcleos realmente ocupados pelo jogo (só com sessão ativa).
function renderCoresStat(n, topo) {
  document.getElementById("stat-cores-val").textContent = n == null ? "—" : n.toFixed(1);
  setGauge("stat-cores-fill", n == null ? 0 : (n / topo.total_logical_processors) * 100);
}

// Explica, com base no uso real, se mais núcleos ajudariam este jogo.
function renderLiveUsage(n, topo) {
  const el = document.getElementById("hero-live");
  if (n == null) { el.hidden = true; return; }
  const total = topo.is_hybrid ? topo.p_core_count : topo.total_physical_cores;
  const used = `<b>${n.toFixed(1)}</b>`;
  let msg;
  if (n < 1.5) msg = t("Using {0} cores: limited by one main thread. More cores will not raise FPS in this game; what helps is running on a P-Core without interference (already active).", used);
  else if (n < 3.5) msg = t("Using {0} cores: lightly threaded. It now runs on P-Cores only, with no E-Cores or background apps competing.", used);
  else msg = t("Using {0} of {1} physical cores: well parallelized.", used, total);
  el.innerHTML = msg;
  el.hidden = false;
}

async function refreshStatus() {
  try {
    const st = await invoke("get_status");
    lastStatus = st;
    const ramMb = (st.daemon_ram_kb / 1024).toFixed(1);
    document.getElementById("tag-daemon-ram").textContent = t("Daemon: {0} MB", ramMb);
    document.getElementById("sb-daemon-ram").textContent = `${ramMb} MB`;

    const rb = document.getElementById("tag-rollback");
    rb.textContent = t(st.has_pending_rollback ? "Rollback pending" : "Rollback clean");
    rb.className = `tag ${st.has_pending_rollback ? "warn" : ""}`;

    const topo = st.topology;
    document.getElementById("bar-cpu-text").textContent = `${topo.total_physical_cores}C / ${topo.total_logical_processors}T`;
    document.getElementById("cpu-name-note").textContent = `${topo.cpu_name} (${topo.is_hybrid ? `${topo.p_core_count}P + ${topo.e_core_count}E` : `${topo.ccd_count} CCD`})`;
    document.getElementById("rail-ai-sub").textContent = t(st.ai_sidecar_running ? "Active (offline)" : "Suspended (0 MB)");

    const autoSw = document.getElementById("set-autodetect");
    if (autoSw && document.activeElement !== autoSw) autoSw.checked = st.auto_detect !== false;
    const isoSw = document.getElementById("set-isolate-all");
    if (isoSw && document.activeElement !== isoSw) isoSw.checked = st.isolate_all !== false;
    const hero = document.getElementById("stage-hero");
    if (st.active_session) {
      const s = st.active_session;
      hero.classList.add("boosting");
      document.getElementById("hero-kicker").textContent = t("BOOST ACTIVE");
      document.getElementById("hero-title").textContent = s.game_name;
      document.getElementById("hero-desc").textContent = s.protected
        ? t("Safe mode: the game process is untouched • Timer {0}ms • {1} background processes moved.", s.timer_resolution_ms ?? t("default"), s.isolated_background_count)
        : t("Cores isolated • Timer {0}ms • {1} background processes moved.", s.timer_resolution_ms ?? t("default"), s.isolated_background_count);
      setAcTag(s);
      lastAutoSession = s.auto_profile ? s : null;
      const sv = document.getElementById("btn-save-auto");
      sv.hidden = !s.auto_profile;
      if (s.auto_profile) document.getElementById("hero-kicker").textContent = t("BOOST ACTIVE • AUTO PROFILE");
      renderLiveUsage(s.effective_cores, topo);
      renderCoresStat(s.effective_cores, topo);
      if (s.game_exe_path) { document.getElementById("upscaler-path").placeholder = s.game_exe_path; document.getElementById("wrap-path").placeholder = s.game_exe_path; }
    } else {
      document.getElementById("hero-live").hidden = true;
      setAcTag(null);
      lastAutoSession = null;
      document.getElementById("btn-save-auto").hidden = true;
      renderCoresStat(null, topo);
      hero.classList.remove("boosting");
      document.getElementById("hero-kicker").textContent = t("ZERO-OVERHEAD ENGINE • READY");
      document.getElementById("hero-title").textContent = t("Ready to play");
      document.getElementById("hero-desc").textContent = t("Automatically isolates P-Cores, lowers timer latency and frees RAM, with guaranteed rollback.");
    }
    renderTopology();
    renderBitmaskBuilder(topo);
  } catch (e) { console.error(e); }
}

let lastAutoSession = null;

function setAcTag(s) {
  const el = document.getElementById("tag-ac");
  if (!el) return;
  if (s?.protected) {
    el.className = "tag ok";
    el.textContent = t("Safe mode: game untouched");
    el.title = s.anti_cheat?.length ? s.anti_cheat.join(", ") : t("Safe mode set in the profile.");
  } else if (s) {
    el.className = "tag warn";
    el.textContent = t("No anti-cheat detected");
    el.title = t("Full mode: the game process is tuned.");
  } else {
    el.className = "tag ok";
    el.textContent = t("Anti-cheat: low risk");
    el.title = t("Uses only official Windows APIs and never reads or writes game memory. Kernel anti-cheats may still refuse or flag changes to a protected process.");
  }
}

// Hardware ao vivo (CPU / RAM / GPU). Valores que o PC não consegue dar aparecem como "--", nunca inventados.
const fmtMhz = (m) => (m == null ? "--" : m >= 1000 ? `${(m / 1000).toFixed(2)} GHz` : `${m} MHz`);
const fmtGb = (mb) => `${(mb / 1024).toFixed(1)} GB`;
let lastHw = null;
function pickGpu(gpus) {
  if (!gpus?.length) return null;
  // A placa dedicada (mais VRAM) é a que interessa em jogo; a integrada fica como alternativa.
  return [...gpus].sort((a, b) => b.vram_total_mb - a.vram_total_mb)[0];
}
async function refreshHw() {
  try {
    const hw = await invoke("get_hw_stats");
    lastHw = hw;
    const $ = (id) => document.getElementById(id);
    if (!$("hw-cpu-load")) return;
    $("hw-cpu-load").textContent = hw.cpu_load_percent == null ? "--" : `${Math.round(hw.cpu_load_percent)}%`;
    $("hw-cpu-fill").style.width = `${hw.cpu_load_percent ?? 0}%`;
    $("hw-cpu-mhz").textContent = fmtMhz(hw.cpu_mhz);
    $("hw-cpu-base").textContent = fmtMhz(hw.cpu_base_mhz);
    const topo = lastStatus?.topology;
    $("hw-cpu-cores").textContent = topo ? `${topo.total_physical_cores}C / ${topo.total_logical_processors}T` : "--";
    $("hw-ram-speed").textContent = hw.ram_mts ? `${hw.ram_mts} MT/s` : "--";
    $("hw-ram-type").textContent = hw.ram_type ? `${hw.ram_type}${hw.ram_modules > 1 ? ` ×${hw.ram_modules}` : ""}` : "--";
    const g = pickGpu(hw.gpus);
    $("hw-gpu-name").textContent = g ? g.name : "GPU";
    $("hw-gpu-name").title = g ? g.name : "";
    $("hw-gpu-load").textContent = g?.load_percent == null ? "--" : `${Math.round(g.load_percent)}%`;
    $("hw-gpu-fill").style.width = `${g?.load_percent ?? 0}%`;
    $("hw-gpu-vram").textContent = !g ? "--" : g.vram_used_mb != null ? `${fmtGb(g.vram_used_mb)} / ${fmtGb(g.vram_total_mb)}` : fmtGb(g.vram_total_mb);
    $("hw-gpu-mhz").textContent = fmtMhz(g?.clock_mhz);
    $("hw-gpu-cores").textContent = g?.cores ?? "--";
  } catch (e) { console.error(e); }
}

async function refreshTelemetry() {
  try {
    const tel = await invoke("get_system_telemetry");
    const usedGb = (tel.ram_used_mb / 1024).toFixed(1);
    const totalGb = (tel.ram_total_mb / 1024).toFixed(1);
    document.getElementById("bar-ram-text").textContent = `${usedGb} / ${totalGb} GB`;
    document.getElementById("gauge-ram-val").textContent = `${tel.ram_load_percent}%`;
    pushRamSample(tel.ram_load_percent);
    document.getElementById("hw-ram-load").textContent = `${tel.ram_load_percent}%`;
    document.getElementById("hw-ram-fill").style.width = `${tel.ram_load_percent}%`;
    document.getElementById("hw-ram-used").textContent = `${usedGb} / ${totalGb} GB`;

    // Live Optimization Score (0-100)
    let score = 40;
    if (lastStatus?.daemon_running) score += 20;
    if (tel.game_mode_enabled) score += 15;
    if (tel.hags_enabled) score += 10;
    if (/desempenho|performance|ultimate|m[aá]ximo/i.test(tel.power_plan_name)) score += 10;
    if (manualTimerActive || lastStatus?.active_session) score += 5;
    document.getElementById("gauge-score-val").textContent = `${Math.min(100, score)}`;
    setGauge("gauge-score-ring", score);

    document.getElementById("sb-ram-pct").textContent = `${tel.ram_load_percent}%`;
    document.getElementById("sb-ram-fill").style.width = `${tel.ram_load_percent}%`;
    document.getElementById("sb-power-name").textContent = tel.power_plan_name;
    document.getElementById("rail-power-sub").textContent = t("Current: {0}", tel.power_plan_name);
    document.getElementById("adv-power-current").textContent = tel.power_plan_name;

    const audit = document.getElementById("audit-list");
    const badge = (v, yes, no) => v === true ? `<span class="tag ok">${t(yes)}</span>` : v === false ? `<span class="tag warn">${t(no)}</span>` : `<span class="tag">${t("Default / N/A")}</span>`;
    audit.innerHTML = `
      <div class="audit-row"><span>Windows Game Mode</span>${badge(tel.game_mode_enabled, "Enabled", "Disabled")}</div>
      <div class="audit-row"><span>HAGS (GPU Scheduling)</span>${badge(tel.hags_enabled, "Enabled", "Disabled")}</div>
      <div class="audit-row"><span>NetworkThrottlingIndex</span>${badge(tel.network_throttling_disabled, "Disabled (low latency)", "Windows default")}</div>
      <div class="audit-row"><span>${t("Active Power Plan")}</span><span class="tag accent">${esc(tel.power_plan_name)}</span></div>
    `;
  } catch (e) { console.error(e); }
}

async function refreshProfiles() {
  try {
    profilesCache = await invoke("list_profiles");
    document.getElementById("nav-profile-count").textContent = String(profilesCache.length);
    renderProfileList();
    populateProfileSelects();
    if (!selectedProfileId && profilesCache.length) selectProfile(profilesCache[0].meta.id);
  } catch (e) { showToast(t("Error: {0}", e)); }
}

function renderProfileList() {
  const q = (document.getElementById("profile-search")?.value || "").trim().toLowerCase();
  const list = document.getElementById("profile-list");
  list.innerHTML = profilesCache
    .filter((p) => !q || p.meta.name.toLowerCase().includes(q) || p.meta.executable.toLowerCase().includes(q))
    .map((p) => `<button class="profile-item ${p.meta.id === selectedProfileId ? "selected" : ""}" data-id="${esc(p.meta.id)}">
      <div class="profile-item-top"><span>${esc(p.meta.name)}</span><span class="tag ${p.meta.enabled ? "ok" : ""}">${t(p.meta.enabled ? "On" : "Off")}</span></div>
      <div class="profile-item-sub">${esc(p.meta.executable)} • ${esc(p.cpu.reserved_physical_cores || "Auto")}C • ${esc(p.system.timer_resolution_ms)}ms</div>
    </button>`).join("") || `<p class="empty">${q ? t("No profile matches the filter.") : t("No profiles yet. Create one with “+ New Profile”.")}</p>`;
  list.querySelectorAll(".profile-item").forEach((b) => b.addEventListener("click", () => selectProfile(b.dataset.id)));
}

async function selectProfile(id) {
  selectedProfileId = id;
  renderProfileList();
  const p = profilesCache.find((x) => x.meta.id === id);
  if (!p) return;
  document.getElementById("editor-title").textContent = p.meta.name;
  document.getElementById("editor-subtitle").textContent = p.meta.description || p.meta.executable;
  document.getElementById("btn-save-profile").disabled = false;
  document.getElementById("btn-preview-from-editor").disabled = false;
  document.getElementById("field-exe").value = p.meta.executable;
  document.getElementById("field-engine").value = p.meta.engine || "";

  const coresEl = document.getElementById("field-cores");
  coresEl.value = String(p.cpu.reserved_physical_cores);
  document.getElementById("val-cores").textContent = p.cpu.reserved_physical_cores === 0 ? t("Auto") : t("{0} cores", p.cpu.reserved_physical_cores);
  paintSlider(coresEl);

  const timerEl = document.getElementById("field-timer-ms");
  timerEl.value = p.system.timer_resolution_ms.toFixed(1);
  document.getElementById("val-timer").textContent = `${p.system.timer_resolution_ms.toFixed(1)} ms`;
  paintSlider(timerEl);

  document.getElementById("field-priority").value = p.cpu.priority;
  document.getElementById("field-ac").value = p.meta.anti_cheat_mode || "auto";
  document.getElementById("field-config-path").value = p.config_analysis.config_path_hint;
  document.getElementById("chk-enabled").checked = p.meta.enabled;
  document.getElementById("chk-isolation").checked = p.cpu.enable_core_isolation;
  document.getElementById("chk-smt").checked = p.cpu.include_smt_threads;
  document.getElementById("chk-throttle").checked = p.cpu.disable_power_throttling !== false;
  document.getElementById("chk-timer").checked = p.system.enable_timer_resolution;
  document.getElementById("chk-power").checked = p.system.high_performance_power_plan;
  document.getElementById("chk-bg-isolate").checked = p.background.isolate_background_apps;
  document.getElementById("chk-bg-dynamic").checked = p.background.dynamic_manager !== false;

  if (rawTomlMode) {
    try { document.getElementById("raw-toml-textarea").value = await invoke("get_profile_raw_toml", { profileId: id }); } catch {}
  }
}

async function saveCurrentProfile() {
  if (!selectedProfileId) return;
  try {
    if (rawTomlMode) {
      const savedId = await invoke("save_profile_raw_toml", { tomlContent: document.getElementById("raw-toml-textarea").value });
      showToast(t("TOML '{0}.toml' saved and validated!", savedId));
    } else {
      const p = profilesCache.find((x) => x.meta.id === selectedProfileId);
      const updated = {
        ...p,
        meta: { ...p.meta, executable: document.getElementById("field-exe").value.trim(), engine: document.getElementById("field-engine").value.trim(), enabled: document.getElementById("chk-enabled").checked, anti_cheat_mode: document.getElementById("field-ac").value },
        cpu: { ...p.cpu, enable_core_isolation: document.getElementById("chk-isolation").checked, reserved_physical_cores: Number(document.getElementById("field-cores").value) || 0, include_smt_threads: document.getElementById("chk-smt").checked, disable_power_throttling: document.getElementById("chk-throttle").checked, priority: document.getElementById("field-priority").value },
        system: { enable_timer_resolution: document.getElementById("chk-timer").checked, timer_resolution_ms: Number(document.getElementById("field-timer-ms").value) || 1.0, high_performance_power_plan: document.getElementById("chk-power").checked },
        background: { ...p.background, isolate_background_apps: document.getElementById("chk-bg-isolate").checked, dynamic_manager: document.getElementById("chk-bg-dynamic").checked },
        config_analysis: { ...p.config_analysis, config_path_hint: document.getElementById("field-config-path").value.trim() },
      };
      await invoke("save_profile", { profile: updated });
      showToast(t("Profile '{0}.toml' saved!", updated.meta.id));
    }
    await refreshProfiles();
  } catch (e) { showToast(t("Error saving: {0}", e)); }
}

async function refreshProcesses() {
  try {
    procsCache = await invoke("list_live_processes", { limit: 90 });
    renderProcesses();
  } catch (e) { showToast(t("Error listing processes: {0}", e)); }
}

function renderProcesses() {
  const q = (document.getElementById("proc-search")?.value || "").trim().toLowerCase();
  const rows = procsCache.filter((p) => !q || p.name.toLowerCase().includes(q) || String(p.pid).includes(q));
  const tbody = document.getElementById("proc-tbody");
  tbody.innerHTML = rows.map((p) => `<tr>
    <td><strong>${esc(p.name)}</strong></td>
    <td class="mono">${p.pid}</td>
    <td class="mono">${p.ram_mb.toFixed(1)} MB</td>
    <td><span class="tag">${esc(p.priority)}</span></td>
    <td class="mono">0x${p.affinity_mask.toString(16).toUpperCase().padStart(4, "0")}</td>
    <td><div class="btn-row">
      <button class="btn sm" data-act="high" data-pid="${p.pid}">High</button>
      <button class="btn sm" data-act="bg" data-pid="${p.pid}">BG / Low</button>
      <button class="btn sm" data-act="normal" data-pid="${p.pid}">Normal</button>
    </div></td>
  </tr>`).join("") || `<tr><td colspan="6" class="empty">${t("No processes to show.")}</td></tr>`;
  tbody.querySelectorAll("button[data-act]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const pid = Number(btn.dataset.pid), act = btn.dataset.act;
      const prio = act === "high" ? "high" : act === "bg" ? "below_normal" : "normal";
      const mask = lastStatus ? quickAffinityMask(lastStatus.topology, act) : null;
      try { showToast(await invoke("apply_manual_process_tweak", { pid, affinityMask: mask, priority: prio })); refreshProcesses(); } catch (e) { showToast(`${e}`); }
    });
  });
}

// Máscaras calculadas a partir da topologia real (nunca fixas): High = todos os P-Cores,
// BG = E-Cores (ou a metade superior em CPUs não híbridos), Normal = todos os núcleos (repõe o padrão).
function quickAffinityMask(topo, act) {
  const bits = (cores) => cores.flatMap((c) => c.logical_ids).filter((i) => i < 52).reduce((m, i) => m + 2 ** i, 0);
  const all = bits(topo.cores);
  if (act === "normal") return all || null;
  const perf = topo.cores.filter((c) => c.kind === "performance");
  const eff = topo.cores.filter((c) => c.kind === "efficiency");
  if (act === "high") return bits(perf) || all || null;
  if (eff.length) return bits(eff);
  const half = topo.cores.slice(Math.ceil(topo.cores.length / 2));
  return bits(half) || all || null;
}

async function refreshLogs() {
  try {
    logsCache = await invoke("get_logs", { limit: 200 });
    document.getElementById("nav-log-count").textContent = String(logsCache.length);
    renderLogs();
  } catch {}
}

function renderLogs() {
  const filter = document.getElementById("log-filter").value;
  const q = (document.getElementById("log-search")?.value || "").trim().toLowerCase();
  const box = document.getElementById("log-console");
  box.innerHTML = logsCache
    .filter((e) => (filter === "ALL" || e.level === filter) && (!q || e.message.toLowerCase().includes(q)))
    .map((e) => `<div class="log-line"><span class="note">${new Date(e.timestamp).toLocaleTimeString()}</span><span class="log-lvl ${esc(e.level)}">[${esc(e.level)}]</span><span>${esc(e.message)}</span></div>`)
    .join("") || `<p class="empty">${t("No log entries for this filter.")}</p>`;
}

function renderUpscalers(r) {
  const gpu = r.gpus.length ? r.gpus.map(esc).join(" • ") : t("GPU not identified");
  const hags = r.hags_enabled == null ? "" : ` • HAGS ${t(r.hags_enabled ? "on" : "off")}`;
  const hits = r.found.map((h) => `<div class="rec-card info"><strong>${esc(h.technology)}</strong><div class="note">${esc(h.file)}${h.version ? ` • v${esc(h.version)}` : ""}</div></div>`).join("");
  const advice = r.advice.map((a) => `<p class="note" style="margin-top:8px">${esc(a)}</p>`).join("");
  document.getElementById("upscaler-results").innerHTML =
    `<p class="note"><strong>GPU:</strong> ${gpu}${hags}</p><p class="note">${t("Folder: {0}", esc(r.game_dir))}${r.truncated ? t(" (partial scan)") : ""}</p>${hits}${advice}`;
}

function wrapperExePath() {
  return document.getElementById("wrap-path").value.trim() || lastStatus?.active_session?.game_exe_path || "";
}

function renderWrappers(r) {
  const apis = r.apis.length ? r.apis.map(esc).join(", ") : t("no API detected in the executable (it may load one through another DLL)");
  const blocked = r.anticheat.length > 0;
  const cards = r.wrappers.map((w) => {
    const rec = r.suggested.includes(w.kind);
    const state = w.installed ? (w.intact ? t("Installed") : t("Installed (files modified)")) : t("Not installed");
    const canInstall = w.compatible && !blocked && !w.installed && (w.kind !== "dxvk" || r.vulkan);
    const hint = w.note ? esc(w.note)
      : w.kind === "dxvk" ? t("Direct3D 9, 10 and 11 → Vulkan. May give more FPS or less stutter, depending on the game and GPU.")
      : t("DirectDraw and Direct3D 1–8 → Direct3D 11. Fixes black screens, resolution and Windows 10/11 compatibility.");
    const first = !w.library_ready && !w.installed ? `<p class="note">${t("The first time, it downloads the official package (≈{0} MB) and verifies its SHA-256.", w.kind === "dxvk" ? "19" : "9")}</p>` : "";
    return `<div class="wrap-card ${rec ? "rec" : ""}">
      <h3>${esc(w.label)} <span class="tag">${esc(w.version)}</span>${rec ? ' <span class="tag ok">${t("Recommended")}</span>' : ""} <span class="tag ${w.installed ? "accent" : ""}">${esc(state)}</span></h3>
      <p class="note">${hint}</p>${first}
      <div class="btn-row">
        ${w.installed ? `<button class="btn" data-wrap="remove" data-kind="${esc(w.kind)}">${t("Remove and restore")}</button>` : `<button class="btn primary" data-wrap="install" data-kind="${esc(w.kind)}" ${canInstall ? "" : "disabled"}>${t("Install {0}", esc(w.label))}</button>`}
        ${w.installed && w.kind === "dgvoodoo" ? `<button class="btn" data-wrap="config" data-kind="dgvoodoo">${t("Open configuration")}</button>` : ""}
      </div>
    </div>`;
  }).join("");
  const warnings = [
    blocked ? `<div class="rec-card high"><strong>${t("Anti-cheat detected: installation blocked")}</strong><div class="note">${r.anticheat.map(esc).join(", ")}. ${t("Replacing DirectX DLLs in these games can get you banned.")}</div></div>` : "",
    !r.vulkan ? `<div class="rec-card medium"><strong>${t("Vulkan not found")}</strong><div class="note">${t("DXVK needs Vulkan. Update your GPU driver.")}</div></div>` : "",
  ].join("");
  document.getElementById("wrap-results").innerHTML =
    `<p class="note"><strong>${t("Executable:")}</strong> ${esc(t(r.arch === "x64" ? "64-bit" : "32-bit"))} • ${apis}</p><p class="note">${t("Folder: {0}", esc(r.dir))}</p>${warnings}<div class="wrap-grid">${cards}</div>`;

  document.querySelectorAll("#wrap-results button[data-wrap]").forEach((b) => b.addEventListener("click", () => runBusy(b, async () => {
    const { wrap: act, kind } = b.dataset;
    if (act === "install") showToast(await invoke("wrapper_install", { kind, exePath: r.exe }));
    else if (act === "remove") showToast(await invoke("wrapper_uninstall", { kind, exePath: r.exe }));
    else { await invoke("wrapper_open_config", { exePath: r.exe }); return; }
    renderWrappers(await invoke("wrapper_inspect", { exePath: r.exe }));
  })));
}

function populateProfileSelects() {
  const aiSel = document.getElementById("ai-profile-select");
  const prevSel = document.getElementById("preview-profile-select");
  const pathIn = document.getElementById("ai-config-path");
  aiSel.innerHTML = profilesCache.map((p) => `<option value="${esc(p.meta.id)}">${esc(p.meta.name)} (${esc(p.meta.executable)})</option>`).join("");
  prevSel.innerHTML = `<option value="">${t("Current live state")}</option>` + profilesCache.map((p) => `<option value="${esc(p.meta.id)}">${t("Preview: {0}", esc(p.meta.name))}</option>`).join("");
  prevSel.value = previewProfileId;
  const upd = () => { const f = profilesCache.find((p) => p.meta.id === aiSel.value); if (f) pathIn.value = f.config_analysis.config_path_hint; };
  aiSel.onchange = upd;
  upd();
}

function setupSettings() {
  const html = document.documentElement;
  const mq = window.matchMedia("(prefers-color-scheme: light)");
  const setTheme = (t) => {
    html.dataset.theme = t === "auto" ? (mq.matches ? "light" : "obsidian") : t;
    localStorage.setItem("cp_theme", t);
    document.querySelectorAll("[data-set-theme]").forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.setTheme === t)));
  };
  const langSel = document.getElementById("set-lang");
  const setLang = (l) => {
    localStorage.setItem("cp_lang", l);
    langSel.value = l;
    applyLang(l);
    if (typeof lastStatus !== "undefined" && lastStatus) { refreshStatus(); refreshTelemetry(); renderProfileList(); populateProfileSelects(); renderProcesses(); renderLogs(); }
  };
  langSel.addEventListener("change", () => setLang(langSel.value));
  window.__applyInitialLang = () => setLang(localStorage.getItem("cp_lang") || "en");
  setTheme(localStorage.getItem("cp_theme") || "obsidian");
  document.querySelectorAll("[data-set-theme]").forEach((b) => b.addEventListener("click", () => setTheme(b.dataset.setTheme)));

  const bindToggle = (id, key, cls) => {
    const el = document.getElementById(id);
    const saved = localStorage.getItem(key) === "1";
    el.checked = saved;
    if (cls) html.classList.toggle(cls, saved);
    if (key === "cp_eco") ecoMode = saved;
    el.addEventListener("change", () => {
      localStorage.setItem(key, el.checked ? "1" : "0");
      if (cls) html.classList.toggle(cls, el.checked);
      if (key === "cp_eco") ecoMode = el.checked;
    });
  };
  bindToggle("set-contrast", "cp_contrast", "contrast");
  bindToggle("set-motion", "cp_motion", "reduce-motion");
  bindToggle("set-compact", "cp_compact", "compact");
  bindToggle("set-eco", "cp_eco", null);
  const ovEl = document.getElementById("set-overlay");
  ovEl.checked = localStorage.getItem("cp_overlay") !== "0";
  invoke("set_overlay_enabled", { enabled: ovEl.checked }).catch(() => {});
  ovEl.addEventListener("change", () => {
    localStorage.setItem("cp_overlay", ovEl.checked ? "1" : "0");
    invoke("set_overlay_enabled", { enabled: ovEl.checked }).catch(() => {});
  });
  const ovPos = document.getElementById("set-overlay-pos");
ovPos.value = localStorage.getItem("cp_overlay_pos") || "auto";
invoke("set_overlay_position", { pos: ovPos.value }).catch(() => {});
ovPos.addEventListener("change", () => {
  localStorage.setItem("cp_overlay_pos", ovPos.value);
  invoke("set_overlay_position", { pos: ovPos.value }).catch(() => {});
});
let movingOverlay = false;
document.getElementById("btn-move-overlay").addEventListener("click", async () => {
  try {
    movingOverlay = !movingOverlay;
    await invoke("set_overlay_edit", { editing: movingOverlay });
    if (movingOverlay) showToast(t("Drag the overlay where you want it; it saves when you let go."));
  } catch (e) { showToast(`${e}`); }
});
window.__TAURI__.event.listen("overlay-pos-changed", (e) => {
  movingOverlay = false;
  ovPos.value = e.payload;
  localStorage.setItem("cp_overlay_pos", e.payload);
  showToast(t("Overlay position saved."));
});
const isoAll = document.getElementById("set-isolate-all");
isoAll.addEventListener("change", async () => {
  try { showToast(await invoke("set_isolate_all", { enabled: isoAll.checked })); } catch (e) { showToast(`${e}`); }
});
const autoStartEl = document.getElementById("set-autostart");
invoke("get_autostart").then((v) => { autoStartEl.checked = !!v; }).catch(() => {});
autoStartEl.addEventListener("change", async () => {
  try { await invoke("set_autostart", { enabled: autoStartEl.checked }); } catch (e) { autoStartEl.checked = !autoStartEl.checked; showToast(`${e}`); }
});
// Custom clean hotkey: click the button, press the combination (Esc cancels).
const hkBtn = document.getElementById("set-hotkey");
let hkListening = false;
const showHotkey = (label) => { hkBtn.textContent = label; hkBtn.classList.remove("listening"); hkListening = false; };
invoke("get_hotkey").then((h) => showHotkey(h.label)).catch(() => {});
window.__TAURI__.event.listen("hotkey-changed", (e) => showHotkey(String(e.payload)));
const vkOf = (c) => {
  let m;
  if ((m = /^Key([A-Z])$/.exec(c))) return m[1].charCodeAt(0);
  if ((m = /^Digit(\d)$/.exec(c))) return 0x30 + Number(m[1]);
  if ((m = /^Numpad(\d)$/.exec(c))) return 0x60 + Number(m[1]);
  if ((m = /^F(\d{1,2})$/.exec(c)) && Number(m[1]) >= 1 && Number(m[1]) <= 24) return 0x6F + Number(m[1]);
  return { Space: 0x20, PageUp: 0x21, PageDown: 0x22, End: 0x23, Home: 0x24, ArrowLeft: 0x25, ArrowUp: 0x26, ArrowRight: 0x27, ArrowDown: 0x28, Insert: 0x2D, Delete: 0x2E, Backquote: 0xC0, Minus: 0xBD, Equal: 0xBB }[c] || 0;
};
const stopListening = () => invoke("get_hotkey").then((h) => showHotkey(h.label));
hkBtn.addEventListener("click", () => {
  hkListening = true;
  hkBtn.classList.add("listening");
  hkBtn.textContent = t("Press the new keys… (Esc to cancel)");
  hkBtn.focus();
});
hkBtn.addEventListener("blur", () => { if (hkListening) stopListening(); });
hkBtn.addEventListener("keydown", async (e) => {
  if (!hkListening) return;
  e.preventDefault(); e.stopPropagation();
  if (e.code === "Escape") { stopListening(); return; }
  if (/^(Control|Alt|Shift|Meta)(Left|Right)$/.test(e.code)) return; // wait for the real key
  const vk = vkOf(e.code);
  const mods = (e.altKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.shiftKey ? 4 : 0) | (e.metaKey ? 8 : 0);
  if (!vk) { showToast(t("That key can not be used.")); return; }
  try {
    const label = await invoke("set_hotkey", { mods, vk });
    showToast(mods ? t("Hotkey set: {0}", label) : t("Hotkey set: {0}. This key will not work in other apps while Boostora runs.", label));
  }
  catch (err) { showToast(String(err)); stopListening(); }
});
document.getElementById("btn-hotkey-reset").addEventListener("click", async () => {
  try { showToast(t("Hotkey set: {0}", await invoke("reset_hotkey"))); } catch (err) { showToast(String(err)); }
});
document.getElementById("btn-clean-now").addEventListener("click", async () => {
  try { showToast(await invoke("clean_now")); } catch (e) { showToast(`${e}`); }
});
window.__TAURI__.event.listen("profiles-created", (e) => {
  const names = e.payload || [];
  showToast(t("Game profiles created: {0}", names.length > 3 ? `${names.slice(0, 3).join(", ")} +${names.length - 3}` : names.join(", ")));
  refreshProfiles();
});
window.__TAURI__.event.listen("clean-done", (e) => showToast(String(e.payload)));
document.getElementById("btn-scan-games").addEventListener("click", async () => {
  const names = await invoke("scan_games_now").catch(() => []);
  if (!names.length) { showToast(t("No new games found")); return; }
  refreshProfiles();
  showToast(t("Game profiles created: {0}", names.length > 3 ? `${names.slice(0, 3).join(", ")} +${names.length - 3}` : names.join(", ")));
});
const autoEl = document.getElementById("set-autodetect");
  autoEl.addEventListener("change", async () => {
    try { showToast(await invoke("set_auto_detect", { enabled: autoEl.checked })); } catch (e) { showToast(`${e}`); }
  });

  const scaleSlider = document.getElementById("set-scale-slider");
  const applyScale = (pct) => {
    html.style.setProperty("--scale", String(pct / 100));
    document.getElementById("val-scale").textContent = `${pct}%`;
    scaleSlider.value = String(pct);
    paintSlider(scaleSlider);
    localStorage.setItem("cp_scale_pct", String(pct));
  };
  applyScale(Number(localStorage.getItem("cp_scale_pct")) || 100);
  scaleSlider.addEventListener("input", () => applyScale(Number(scaleSlider.value)));
  mq.addEventListener("change", () => { if (localStorage.getItem("cp_theme") === "auto") setTheme("auto"); });

  const ctEl = document.getElementById("set-close-tray");
  ctEl.checked = localStorage.getItem("cp_close_tray") !== "0";
  invoke("set_close_to_tray", { enabled: ctEl.checked }).catch(() => {});
  ctEl.addEventListener("change", () => {
    localStorage.setItem("cp_close_tray", ctEl.checked ? "1" : "0");
    invoke("set_close_to_tray", { enabled: ctEl.checked }).catch(() => {});
  });

  invoke("app_info").then((i) => {
    document.getElementById("about-version").textContent = `v${i.version}`;
    const uc = document.getElementById("upd-current"); if (uc) uc.textContent = `v${i.version}`;
    document.getElementById("about-dir").textContent = i.dataDir;
  }).catch(() => {});
  document.getElementById("btn-open-data").addEventListener("click", () => invoke("open_data_dir").catch(() => {}));
  document.getElementById("btn-reset-settings").addEventListener("click", async () => {
    if (!(await askConfirm(t("Reset theme, scale, overlay and all interface settings to defaults?"), { ok: t("Reset"), danger: true }))) return;
    Object.keys(localStorage).filter((k) => k.startsWith("cp_")).forEach((k) => localStorage.removeItem(k));
    location.reload();
  });
  setupUpdates();
}

function setupUpdates() {
  const $ = (id) => document.getElementById(id);
  const autoEl = $("set-upd-auto"), betaEl = $("set-upd-beta"), comEl = $("set-upd-community");
  autoEl.checked = localStorage.getItem("cp_upd_auto") !== "0";
  betaEl.checked = localStorage.getItem("cp_upd_beta") === "1";
  comEl.checked = localStorage.getItem("cp_upd_community") === "1";
  const chans = () => ({ beta: betaEl.checked, community: comEl.checked });
  autoEl.addEventListener("change", () => localStorage.setItem("cp_upd_auto", autoEl.checked ? "1" : "0"));
  betaEl.addEventListener("change", () => { localStorage.setItem("cp_upd_beta", betaEl.checked ? "1" : "0"); checkUpdate(true); });
  comEl.addEventListener("change", async () => {
    if (comEl.checked && !(await askConfirm(t("Community builds are made by volunteers and are not reviewed by the Boostora team. Only turn this on if you trust their authors. Continue?"), { title: t("Enable community builds?"), ok: t("Enable") }))) { comEl.checked = false; return; }
    localStorage.setItem("cp_upd_community", comEl.checked ? "1" : "0");
    checkUpdate(true);
  });
  const chanLabel = (c) => (c === "beta" ? t("beta") : c === "community" ? t("community") : "");

  const status = (cls, text) => { const el = $("upd-status"); el.className = `upd-status ${cls}`; el.textContent = text; };
  const fmtMB = (n) => (n / 1048576).toFixed(1);
  let info = null, busy = false;

  async function checkUpdate(manual) {
    if (busy) return;
    $("btn-upd-check").disabled = true;
    status("", t("Checking…"));
    try {
      info = await invoke("update_check", chans());
      localStorage.setItem("cp_upd_last", String(Date.now()));
      $("upd-current").textContent = `v${info.current}`;
      $("upd-latest").textContent = info.status === "no_feed" ? "—" : `v${info.latest}`;
      const notes = $("upd-notes");
      notes.hidden = !(info.status === "available" && info.notes);
      notes.textContent = info.notes || "";
      $("btn-upd-install").hidden = info.status !== "available";
      document.querySelector('.tb-item[data-tab="settings"]').classList.toggle("has-update", info.status === "available");
      if (info.status === "available") status("new", t("Update available: v{0}", info.latest) + (info.channel !== "stable" ? ` (${chanLabel(info.channel)})` : ""));
      else if (info.status === "no_feed") status("", t("No release published yet"));
      else status("ok", t("You are up to date"));
      if (info.status === "available" && !manual && localStorage.getItem("cp_upd_toasted") !== info.latest) {
        localStorage.setItem("cp_upd_toasted", info.latest);
        showToast(t("Boostora v{0} is available (Settings)", info.latest));
      }
    } catch (e) {
      info = null;
      $("btn-upd-install").hidden = true;
      status("err", String(e) === "offline" ? t("No connection to the update server") : t("Could not check: {0}", e));
    }
    $("btn-upd-check").disabled = false;
    $("upd-last").textContent = t("Last checked: {0}", new Date().toLocaleTimeString());
  }

  $("btn-upd-check").addEventListener("click", () => checkUpdate(true));
  $("btn-upd-install").addEventListener("click", async () => {
    if (!info || busy) return;
    busy = true;
    $("btn-upd-install").disabled = true; $("btn-upd-check").disabled = true;
    const prog = $("upd-progress"); prog.hidden = false;
    status("new", t("Downloading…"));
    try { await invoke("update_install", chans()); }
    catch (e) {
      busy = false; prog.hidden = true;
      $("btn-upd-install").disabled = false; $("btn-upd-check").disabled = false;
      status("err", t("Update failed: {0}", e));
    }
  });
  window.__TAURI__.event.listen("update-progress", (e) => {
    const { stage, done, total } = e.payload;
    const prog = $("upd-progress"), bar = $("upd-bar");
    if (stage === "download") {
      prog.classList.toggle("busy", !total);
      bar.style.width = total ? `${Math.min(100, (done / total) * 100)}%` : "";
      status("new", total ? t("Downloading… {0} / {1} MB", fmtMB(done), fmtMB(total)) : t("Downloading… {0} MB", fmtMB(done)));
    } else if (stage === "verify") { prog.classList.add("busy"); status("new", t("Verifying integrity…")); }
    else if (stage === "install") { status("new", t("Installing… Boostora will restart.")); }
  });

  // Fill "Latest" as soon as the app opens (the window is rebuilt on every open), so a fresh install already shows it.
  // Honours the auto-check switch only for the periodic re-check below; this first look is a single small request.
  setTimeout(() => checkUpdate(false), 800);
  setInterval(() => { if (autoEl.checked) checkUpdate(false); }, 6 * 3600 * 1000);
}

function wireEvents() {
  document.querySelectorAll(".sb-item").forEach((b) => b.addEventListener("click", () => switchTab(b.dataset.tab)));

  document.getElementById("win-min").addEventListener("click", () => invoke("window_action", { action: "minimize" }));
  document.getElementById("win-max").addEventListener("click", () => invoke("window_action", { action: "maximize" }));
  document.getElementById("win-close").addEventListener("click", () => invoke("window_action", { action: "close" }));

  // Live Sliders feedback
  const coresSlider = document.getElementById("field-cores");
  coresSlider.addEventListener("input", () => {
    const v = Number(coresSlider.value);
    document.getElementById("val-cores").textContent = v === 0 ? t("Auto") : t("{0} cores", v);
    paintSlider(coresSlider);
  });
  const timerSlider = document.getElementById("field-timer-ms");
  timerSlider.addEventListener("input", () => {
    document.getElementById("val-timer").textContent = `${Number(timerSlider.value).toFixed(1)} ms`;
    paintSlider(timerSlider);
  });
  const advTimerSlider = document.getElementById("adv-timer-slider");
  paintSlider(advTimerSlider);
  advTimerSlider.addEventListener("input", () => {
    document.getElementById("adv-timer-val").textContent = `${Number(advTimerSlider.value).toFixed(1)} ms`;
    paintSlider(advTimerSlider);
  });
  const npCores = document.getElementById("np-cores");
  paintSlider(npCores);
  npCores.addEventListener("input", () => {
    document.getElementById("np-cores-val").textContent = npCores.value === "0" ? t("Auto (all P-Cores)") : `${npCores.value} cores`;
    paintSlider(npCores);
  });

  // Turbo Boost & Restore
  const doTurbo = (e) => runBusy(e.currentTarget, async () => {
    const trim = await invoke("trim_background_ram");
    let msg = t("Turbo Boost: {0} MB RAM freed ({1} apps)", trim.freed_mb, trim.processes_trimmed);
    try { await invoke("set_manual_timer", { ms: 0.5 }); manualTimerActive = true; msg += " • Timer 0.5ms"; } catch {}
    try { await invoke("set_power_plan", { preset: "high_performance" }); msg += t(" • High Performance"); } catch {}
    showToast(msg);
    await refreshTelemetry();
  });
  document.getElementById("btn-turbo-boost").addEventListener("click", doTurbo);
  document.getElementById("sb-turbo-btn").addEventListener("click", doTurbo);

  const doRestore = (e) => runBusy(e.currentTarget, async () => {
    try { await invoke("set_manual_timer", { ms: null }); manualTimerActive = false; } catch {}
    try { await invoke("set_power_plan", { preset: "balanced" }); } catch {}
    try { showToast(await invoke("restore_defaults")); } catch { showToast(t("Timer and power plan restored to defaults.")); }
    document.getElementById("rail-timer").setAttribute("aria-pressed", "false");
    document.getElementById("rail-timer-sub").textContent = t("Windows default");
    document.getElementById("rail-timer-ico").className = "rail-ico";
    await Promise.all([refreshStatus(), refreshTelemetry(), refreshLogs()]);
  });
  document.getElementById("btn-restore-defaults").addEventListener("click", doRestore);
  document.getElementById("sb-restore-btn").addEventListener("click", doRestore);
  document.getElementById("btn-adv-restore").addEventListener("click", doRestore);

  const doTrim = (e) => runBusy(e.currentTarget, async () => {
    const r = await invoke("trim_background_ram");
    const txt = t("Freed {0} MB ({1} processes)", r.freed_mb, r.processes_trimmed);
    document.getElementById("rail-ram-sub").textContent = txt;
    document.getElementById("adv-trim-result").textContent = txt;
    showToast(txt);
    await refreshTelemetry();
  });
  document.getElementById("rail-trim-ram").addEventListener("click", doTrim);
  document.getElementById("btn-adv-trim-ram").addEventListener("click", doTrim);

  document.getElementById("rail-timer").addEventListener("click", async () => {
    manualTimerActive = !manualTimerActive;
    try {
      const m = await invoke("set_manual_timer", { ms: manualTimerActive ? 0.5 : null });
      document.getElementById("rail-timer-sub").textContent = manualTimerActive ? t("Active: 0.5 ms") : t("Windows default");
      document.getElementById("rail-timer-ico").className = `rail-ico ${manualTimerActive ? "ok" : ""}`;
      document.getElementById("rail-timer").setAttribute("aria-pressed", String(manualTimerActive));
      showToast(m);
      refreshTelemetry();
    } catch (e) { manualTimerActive = !manualTimerActive; showToast(t("Error: {0}", e)); }
  });
  document.getElementById("rail-power").addEventListener("click", () => switchTab("advanced"));
  document.getElementById("rail-ai").addEventListener("click", () => switchTab("ai"));

  document.getElementById("btn-adv-apply-timer").addEventListener("click", async () => {
    try {
      manualTimerActive = true;
      showToast(await invoke("set_manual_timer", { ms: Number(advTimerSlider.value) }));
      refreshTelemetry();
    } catch (e) { showToast(`${e}`); }
  });
  document.getElementById("btn-adv-reset-timer").addEventListener("click", async () => {
    try { manualTimerActive = false; showToast(await invoke("set_manual_timer", { ms: null })); refreshTelemetry(); } catch (e) { showToast(`${e}`); }
  });
  document.querySelectorAll("[data-power]").forEach((b) => b.addEventListener("click", async () => {
    try { showToast(await invoke("set_power_plan", { preset: b.dataset.power })); refreshTelemetry(); } catch (e) { showToast(`${e}`); }
  }));

  document.getElementById("bm-select-pcores").addEventListener("click", () => {
    if (!lastStatus) return;
    bitmaskSelection.clear();
    lastStatus.topology.cores.filter((c) => c.kind === "performance").forEach((c) => c.logical_ids.forEach((id) => bitmaskSelection.add(id)));
    document.querySelectorAll(".bm-cell").forEach((el) => el.classList.toggle("on", bitmaskSelection.has(Number(el.dataset.cpu))));
    updateBitmaskHex();
  });
  document.getElementById("bm-select-ecores").addEventListener("click", () => {
    if (!lastStatus) return;
    bitmaskSelection.clear();
    const eCores = lastStatus.topology.cores.filter((c) => c.kind === "efficiency");
    const target = eCores.length ? eCores : lastStatus.topology.cores.slice(Math.floor(lastStatus.topology.cores.length / 2));
    target.forEach((c) => c.logical_ids.forEach((id) => bitmaskSelection.add(id)));
    document.querySelectorAll(".bm-cell").forEach((el) => el.classList.toggle("on", bitmaskSelection.has(Number(el.dataset.cpu))));
    updateBitmaskHex();
  });
  document.getElementById("bm-select-all").addEventListener("click", () => {
    if (!lastStatus) return;
    bitmaskSelection.clear();
    for (let i = 0; i < lastStatus.topology.total_logical_processors; i++) bitmaskSelection.add(i);
    document.querySelectorAll(".bm-cell").forEach((el) => el.classList.add("on"));
    updateBitmaskHex();
  });
  document.getElementById("bm-apply-pid").addEventListener("click", async () => {
    const pid = Number(document.getElementById("bm-target-pid").value);
    if (!pid) { showToast(t("Enter a valid PID.")); return; }
    const mask = computeCurrentBitmaskNumber();
    if (!mask) { showToast(t("Select at least 1 core.")); return; }
    try { showToast(await invoke("apply_manual_process_tweak", { pid, affinityMask: mask, priority: null })); } catch (e) { showToast(`${e}`); }
  });

  document.getElementById("btn-toggle-raw-toml").addEventListener("click", async (e) => {
    rawTomlMode = !rawTomlMode;
    e.currentTarget.setAttribute("aria-pressed", String(rawTomlMode));
    document.getElementById("visual-profile-editor").hidden = rawTomlMode;
    document.getElementById("raw-toml-editor").hidden = !rawTomlMode;
    if (rawTomlMode && selectedProfileId) {
      document.getElementById("raw-toml-textarea").value = await invoke("get_profile_raw_toml", { profileId: selectedProfileId });
    }
  });
  document.getElementById("preview-profile-select").addEventListener("change", (e) => { previewProfileId = e.target.value; renderTopology(); });
  document.getElementById("btn-preview-from-editor").addEventListener("click", () => {
    if (!selectedProfileId) return;
    previewProfileId = selectedProfileId;
    document.getElementById("preview-profile-select").value = selectedProfileId;
    switchTab("boost");
    renderTopology();
  });
  document.getElementById("profile-search").addEventListener("input", renderProfileList);
  document.getElementById("proc-search").addEventListener("input", renderProcesses);
  document.getElementById("btn-refresh-procs").addEventListener("click", refreshProcesses);
  document.getElementById("btn-reload-profiles").addEventListener("click", refreshProfiles);
  document.getElementById("btn-save-profile").addEventListener("click", saveCurrentProfile);
  document.getElementById("log-filter").addEventListener("change", renderLogs);
  document.getElementById("log-search").addEventListener("input", renderLogs);
  document.getElementById("btn-refresh-logs").addEventListener("click", refreshLogs);
  document.getElementById("btn-copy-logs").addEventListener("click", async () => {
    await navigator.clipboard.writeText(logsCache.map((e) => `${e.timestamp} [${e.level}] ${e.message}`).join("\n"));
    showToast(t("Log copied!"));
  });

  document.getElementById("btn-save-auto").addEventListener("click", async () => {
    const s = lastAutoSession;
    if (!s) return;
    const id = s.executable.toLowerCase().replace(/\.exe$/, "").replace(/[^a-z0-9]+/g, "_").replace(/^_|_$/g, "") || "custom";
    const profile = {
      meta: { id, name: s.game_name, executable: s.executable, enabled: true, engine: "Auto", description: t("Profile created in Boostora."), author: "Local", anti_cheat_mode: "auto" },
      cpu: { enable_core_isolation: true, reserved_physical_cores: 0, include_smt_threads: true, prefer_p_cores: true, disable_power_throttling: true, priority: "above_normal" },
      system: { enable_timer_resolution: true, timer_resolution_ms: 1.0, high_performance_power_plan: true },
      background: { isolate_background_apps: true, lower_background_priority: false, dynamic_manager: true, target_processes: ["discord.exe", "chrome.exe", "msedge.exe", "firefox.exe", "steamwebhelper.exe"] },
      config_analysis: { config_path_hint: "", config_format: "ini", tips: [] },
    };
    try {
      await invoke("save_profile", { profile });
      await refreshProfiles();
      showToast(t("Profile '{0}.toml' created!", id));
    } catch (e) { showToast(`${e}`); }
  });

  const npModal = document.getElementById("new-profile-modal");
  document.getElementById("btn-new-profile").addEventListener("click", () => { npModal.showModal(); });
  document.getElementById("btn-cancel-np").addEventListener("click", () => npModal.close());
  npModal.addEventListener("click", (e) => { if (e.target === npModal) npModal.close(); });
  document.getElementById("btn-create-np").addEventListener("click", async () => {
    const name = document.getElementById("np-name").value.trim();
    const exe = document.getElementById("np-exe").value.trim();
    if (!name || !exe) { showToast(t("Enter the name and the .exe.")); return; }
    const id = name.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_|_$/g, "") || "custom";
    const profile = {
      meta: { id, name, executable: exe, enabled: true, engine: "Custom", description: t("Profile created in Boostora."), author: "Local", anti_cheat_mode: "auto" },
      cpu: { enable_core_isolation: true, reserved_physical_cores: Number(npCores.value) || 0, include_smt_threads: true, prefer_p_cores: true, disable_power_throttling: true, priority: "high" },
      system: { enable_timer_resolution: true, timer_resolution_ms: Number(document.getElementById("np-timer").value) || 1.0, high_performance_power_plan: true },
      background: { isolate_background_apps: true, lower_background_priority: false, dynamic_manager: true, target_processes: ["discord.exe", "chrome.exe", "msedge.exe", "firefox.exe", "steamwebhelper.exe"] },
      config_analysis: { config_path_hint: "", config_format: "ini", tips: [] },
    };
    await invoke("save_profile", { profile });
    npModal.close();
    selectedProfileId = id;
    await refreshProfiles();
    selectProfile(id);
    showToast(t("Profile '{0}.toml' created!", id));
  });


  // ---------- Local AI (Ollama): default model + stronger optional models ----------
  const AI_CATALOG = [
    { id: "llama3.2:3b", tier: "Fast", cls: "", dl: 2.0, ram: 4, note: "Default. Short, quick summaries on almost any PC." },
    { id: "qwen2.5:7b", tier: "Balanced", cls: "", dl: 4.7, ram: 8, note: "Noticeably better reasoning. Wants ~8 GB RAM or a 6 GB GPU." },
    { id: "llama3.1:8b", tier: "Balanced", cls: "", dl: 4.9, ram: 8, note: "Strong all-rounder. Wants ~8 GB RAM or a 6 GB GPU." },
    { id: "qwen2.5:14b", tier: "Strong", cls: "heavy", dl: 9.0, ram: 16, note: "Much stronger, slower. Wants ~16 GB RAM or a 12 GB GPU." },
    { id: "qwen2.5:32b", tier: "Maximum", cls: "max", dl: 20, ram: 32, note: "Best quality, very demanding. Wants 32 GB RAM or a 24 GB GPU." },
  ];
  let aiState = null;
  const pulling = new Map(); // model -> {pct, status}
  const aiModel = () => {
    const v = document.getElementById("ai-model")?.value;
    return v ? v : null;
  };
  const gb = (n) => `${n.toFixed(n < 10 ? 1 : 0)} GB`;
  const renderAiManager = () => {
    const st = aiState;
    if (!st) return;
    const stateEl = document.getElementById("ai-ollama-state");
    const actions = document.getElementById("ai-ollama-actions");
    actions.innerHTML = "";
    const addBtn = (label, fn, primary) => {
      const b = document.createElement("button");
      b.className = "btn" + (primary ? " primary" : "");
      b.type = "button";
      b.textContent = t(label);
      b.addEventListener("click", () => runBusy(b, fn));
      actions.appendChild(b);
    };
    if (!st.installed) {
      stateEl.textContent = t("Ollama is not installed. It is a free app that runs AI models on your PC.");
      addBtn("Install Ollama", async () => { await invoke("ai_open_ollama_download"); showToast(t("Download page opened. Install it, then come back and press Refresh.")); }, true);
      addBtn("Refresh", refreshAi);
    } else if (!st.running) {
      stateEl.textContent = t("Ollama is installed but not running.");
      addBtn("Start Ollama", async () => { await invoke("ai_start_server"); await refreshAi(); }, true);
    } else {
      stateEl.textContent = t("Ollama is running — {0} model(s) installed.", st.models.length);
    }
    const sel = document.getElementById("ai-model");
    const saved = localStorage.getItem("cp_ai_model");
    const names = st.models.map((m) => m.name);
    sel.innerHTML = `<option value="">${esc(t("Off — offline heuristic engine only"))}</option>` +
      st.models.map((m) => `<option value="${esc(m.name)}">${esc(m.name)}</option>`).join("");
    const pick = saved !== null && (saved === "" || names.includes(saved)) ? saved : (names.includes(st.default_model) ? st.default_model : "");
    sel.value = pick;
    const ramGb = st.ram_total_mb / 1024;
    const rows = AI_CATALOG.map((m) => ({ ...m }));
    const cat = document.getElementById("ai-catalog");
    cat.innerHTML = rows.map((m) => {
      const have = names.includes(m.id);
      const p = pulling.get(m.id);
      const heavy = ramGb < m.ram * 0.9;
      return `<div class="ai-model ${sel.value === m.id ? "active" : ""}" data-model="${esc(m.id)}">
        <div><span class="ai-name">${esc(m.id)}</span><span class="ai-tier ${m.cls}">${esc(t(m.tier))}</span></div>
        <div class="ai-actions">
          ${p ? `<span class="note">${p.pct}%</span>` : have
            ? `<button class="btn sm" data-use="${esc(m.id)}">${esc(t(sel.value === m.id ? "In use" : "Use"))}</button><button class="btn sm" data-del="${esc(m.id)}">${esc(t("Remove"))}</button>`
            : `<button class="btn sm primary" data-pull="${esc(m.id)}" ${st.installed ? "" : "disabled"}>${esc(t("Download"))} · ${gb(m.dl)}</button>`}
        </div>
        <div class="ai-meta">${esc(t(m.note))}</div>
        ${heavy && !have ? `<div class="ai-warn">${esc(t("Your PC has {0} GB of RAM: this model will be slow or may not load.", ramGb.toFixed(0)))}</div>` : ""}
        ${p ? `<div class="ai-bar"><i style="width:${p.pct}%"></i></div>` : ""}
      </div>`;
    }).join("");
    const extra = st.models.filter((m) => !AI_CATALOG.some((c) => c.id === m.name));
    cat.innerHTML += extra.map((m) => `<div class="ai-model ${sel.value === m.name ? "active" : ""}"><div><span class="ai-name">${esc(m.name)}</span></div>
      <div class="ai-actions"><button class="btn sm" data-use="${esc(m.name)}">${esc(t(sel.value === m.name ? "In use" : "Use"))}</button><button class="btn sm" data-del="${esc(m.name)}">${esc(t("Remove"))}</button></div>
      <div class="ai-meta">${gb(m.size_gb)}</div></div>`).join("");
  };
  async function refreshAi() {
    try { aiState = await invoke("ai_status"); } catch { aiState = { installed: false, running: false, models: [], ram_total_mb: 0, default_model: "llama3.2:3b" }; }
    renderAiManager();
  }
  const startPull = async (id) => {
    pulling.set(id, { pct: 0 });
    renderAiManager();
    try {
      await invoke("ai_pull_model", { model: id });
      showToast(t("Model {0} installed.", id));
      if (!localStorage.getItem("cp_ai_model")) localStorage.setItem("cp_ai_model", id);
    } catch (e) { showToast(`${e}`); }
    pulling.delete(id);
    await refreshAi();
  };
  document.getElementById("ai-catalog").addEventListener("click", async (e) => {
    const b = e.target.closest("button");
    if (!b) return;
    if (b.dataset.pull) startPull(b.dataset.pull);
    else if (b.dataset.use) { localStorage.setItem("cp_ai_model", b.dataset.use); renderAiManager(); }
    else if (b.dataset.del) {
      if (!(await askConfirm(t("Remove {0} from this PC?", b.dataset.del), { ok: t("Remove"), danger: true }))) return;
      try { await invoke("ai_delete_model", { model: b.dataset.del }); } catch (err) { showToast(`${err}`); }
      await refreshAi();
    }
  });
  document.getElementById("ai-model").addEventListener("change", (e) => { localStorage.setItem("cp_ai_model", e.target.value); renderAiManager(); });
  document.getElementById("btn-ai-custom").addEventListener("click", () => {
    const v = document.getElementById("ai-custom-model").value.trim();
    if (v) startPull(v);
  });
  window.__TAURI__.event.listen("ai-pull", (e) => {
    const p = e.payload;
    const pct = p.total > 0 ? Math.min(100, Math.round((p.completed / p.total) * 100)) : (pulling.get(p.model)?.pct ?? 0);
    pulling.set(p.model, { pct, status: p.status });
    const card = document.querySelector(`.ai-model[data-model="${CSS.escape(p.model)}"]`);
    if (card) {
      card.querySelector(".ai-bar > i")?.style.setProperty("width", `${pct}%`);
      const lbl = card.querySelector(".ai-actions .note");
      if (lbl) lbl.textContent = `${pct}%`;
    }
  });
  document.querySelector('.sb-item[data-tab="ai"]')?.addEventListener("click", refreshAi);
  refreshAi();

  document.getElementById("btn-load-sample").addEventListener("click", () => {
    const id = document.getElementById("ai-profile-select").value;
    document.getElementById("ai-config-text").value = SAMPLE_CONFIGS[id] || SAMPLE_CONFIGS.ets2;
    showToast(t("Sample loaded — click Analyze Configuration."));
  });
  const renderAi = (r) => {
    document.getElementById("ai-results").innerHTML = `<h2>${esc(r.target_game)}</h2><p class="note"><em>${esc(r.engine_mode)}</em></p><p class="note" style="white-space:pre-wrap">${esc(r.summary)}</p>` +
      r.recommendations.map((x) => `<div class="rec-card ${esc(x.severity)}"><strong>[${esc(x.category)}] ${esc(x.title)}</strong><div class="note">${x.current_value ? t("Current: {0} → ", esc(x.current_value)) : ""}${t("Recommended: {0}", esc(x.recommended_value ?? "OK"))}</div><p class="note" style="margin-top:4px">${esc(x.explanation)}</p></div>`).join("");
  };
  document.getElementById("btn-analyze-config").addEventListener("click", (e) => runBusy(e.currentTarget, async () => {
      renderAi(await invoke("analyze_config", {
        profileId: document.getElementById("ai-profile-select").value,
        configText: document.getElementById("ai-config-text").value || null,
        configPath: document.getElementById("ai-config-path").value || null,
        model: aiModel(), lang: getLang(),
      }));
  }));
  document.getElementById("btn-analyze-session").addEventListener("click", (e) => runBusy(e.currentTarget, async () => {
    renderAi(await invoke("analyze_last_session", { model: aiModel(), lang: getLang() }));
  }));

  // Navegação por secções do Lab Avançado.
  document.querySelectorAll(".subnav-btn").forEach((b) => b.addEventListener("click", () => {
    const calm = matchMedia("(prefers-reduced-motion: reduce)").matches;
    document.getElementById(b.dataset.jump)?.scrollIntoView({ behavior: calm ? "auto" : "smooth", block: "start" });
  }));

  // Caminho do jogo: lembrado entre sessões, partilhado pelos dois painéis e aceita arrastar o .exe.
  const pathInputs = ["wrap-path", "upscaler-path"].map((id) => document.getElementById(id));
  const setGamePath = (p, announce) => {
    pathInputs.forEach((el) => { el.value = p; });
    localStorage.setItem("cp_game_path", p);
    if (announce) showToast(t("Game selected: {0}", p.split(/[\\/]/).pop()));
  };
  pathInputs.forEach((el) => {
    el.value = localStorage.getItem("cp_game_path") || "";
    el.addEventListener("change", () => setGamePath(el.value.trim(), false));
  });
  document.getElementById("wrap-path").addEventListener("keydown", (e) => { if (e.key === "Enter") document.getElementById("btn-wrap-inspect").click(); });
  document.getElementById("upscaler-path").addEventListener("keydown", (e) => { if (e.key === "Enter") document.getElementById("btn-scan-upscalers").click(); });
  const ev = window.__TAURI__?.event;
  if (ev) {
    ev.listen("tauri://drag-enter", () => document.body.classList.add("dragging"));
    ev.listen("tauri://drag-leave", () => document.body.classList.remove("dragging"));
    ev.listen("tauri://drag-drop", (e) => {
      document.body.classList.remove("dragging");
      const exe = (e.payload?.paths || []).find((p) => /\.exe$/i.test(p));
      if (!exe) { showToast(t("Drop an .exe file.")); return; }
      setGamePath(exe, true);
      document.querySelector('.sb-item[data-tab="advanced"]').click();
    });
  }

  document.getElementById("btn-wrap-inspect").addEventListener("click", (e) => runBusy(e.currentTarget, async () => {
    renderWrappers(await invoke("wrapper_inspect", { exePath: wrapperExePath() }));
  }));

  document.getElementById("btn-scan-upscalers").addEventListener("click", (e) => runBusy(e.currentTarget, async () => {
    const typed = document.getElementById("upscaler-path").value.trim();
    renderUpscalers(await invoke("scan_upscalers", { path: typed || lastStatus?.active_session?.game_exe_path || null }));
  }));

  const gs = document.getElementById("global-search");
  gs.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && gs.value.trim()) {
      const q = gs.value.trim().toLowerCase();
      if (profilesCache.some((p) => p.meta.name.toLowerCase().includes(q) || p.meta.executable.toLowerCase().includes(q))) {
        document.getElementById("profile-search").value = gs.value;
        switchTab("profiles");
      } else {
        document.getElementById("proc-search").value = gs.value;
        switchTab("processes");
      }
    }
  });
  window.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") { e.preventDefault(); gs.focus(); gs.select(); }
    else if ((e.ctrlKey || e.metaKey) && e.key === ",") { e.preventDefault(); switchTab("settings"); }
  });
}

// Startup animation: plays once, hides after ~2 s (or at once with reduced motion).
// Only on the first window of a run (reopening from the tray is instant).
invoke("splash_should_play").catch(() => false).then((play) => {
  const el = document.getElementById("splash");
  if (!el) return;
  if (!play) { el.remove(); return; }
  el.classList.add("on");
  setTimeout(() => el.classList.add("out"), 2000);
  setTimeout(() => el.remove(), 2700);
});

window.addEventListener("DOMContentLoaded", () => {
  setupSettings();
  wireEvents();
  refreshStatus();
  refreshTelemetry();
  refreshHw();
  refreshProfiles();
  refreshLogs();
  window.__applyInitialLang();
  setInterval(() => {
    if (!ecoMode && !document.hidden) { refreshStatus(); refreshTelemetry(); refreshHw(); }
  }, 2500);
});
