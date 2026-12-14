// Boostora — Tactile Interactive Controller (Gauges, Custom Sliders, Pill Switches, Live IPC)
import { t, applyLang, getLang } from "./i18n.js";

async function invoke(cmd, args) {
  if (!window.__TAURI__?.core?.invoke) throw new Error(t("Tauri runtime not available."));
  return window.__TAURI__.core.invoke(cmd, args);
}

// In-app confirmation dialog (replaces the browser confirm()).
// Every change that needs Windows administrator rights asks first (then Windows shows its own UAC prompt).
async function runTw(rawArgs) {
  const { confirmed, ...args } = rawArgs; // "confirmed": the caller already showed a dialog that mentioned the UAC prompt
  let ids = args.ids || [];
  // During a benchmark started with "no Administrator": tweaks that need it are left as they are.
  if ((typeof BENCH !== "undefined" && BENCH.noAdmin) || AUTO.noAdmin) {
    const keep = [], skipped = [];
    for (const id of ids) { (await invoke("tweaks_need_admin", { ids: [id] }).catch(() => false) ? skipped : keep).push(id); }
    const res = keep.length ? await invoke("run_tweaks", { ...args, ids: keep }) : [];
    return [...res, ...skipped.map((id) => ({ id, ok: true, message: t("Skipped (needs Administrator)") }))];
  }
  try {
    if (!confirmed && await invoke("tweaks_need_admin", { ids })) {
      const ok = await askConfirm(t("This change needs administrator permission. Windows will ask you to confirm next."), { title: t("Administrator permission"), ok: t("Continue") });
      if (!ok) return ids.map((id) => ({ id, ok: false, message: t("Cancelled: administrator permission was not given.") }));
    }
  } catch { /* if the check fails, the backend still asks Windows for permission */ }
  return invoke("run_tweaks", args);
}

function askConfirm(message, { title = "", ok = t("OK"), danger = false } = {}) {
  return new Promise((resolve) => {
    const dlg = document.getElementById("confirm-modal");
    document.getElementById("cf-title").textContent = title || t("Are you sure?");
    const cfm = document.getElementById("cf-msg"); cfm.style.whiteSpace = "pre-line"; cfm.textContent = message;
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
    document.getElementById("hw-ram-used").textContent = `${usedGb} GB`;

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
  document.getElementById("chk-gpu-pref").checked = p.session?.gpu_high_performance !== false;
  document.getElementById("chk-fso").checked = !!p.session?.disable_fullscreen_optimizations;
  document.getElementById("chk-notif").checked = !!p.session?.silence_notifications;
  document.getElementById("chk-bg-isolate").checked = p.background.isolate_background_apps;
  document.getElementById("chk-bg-dynamic").checked = p.background.dynamic_manager !== false;
  document.getElementById("chk-freeze").checked = !!p.background.freeze_background;
  document.getElementById("field-freeze").value = (p.background.freeze_processes || []).join(", ");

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
        session: { gpu_high_performance: document.getElementById("chk-gpu-pref").checked, disable_fullscreen_optimizations: document.getElementById("chk-fso").checked, silence_notifications: document.getElementById("chk-notif").checked },
        background: { ...p.background, ...bgPresetPatch(p.background), isolate_background_apps: document.getElementById("chk-bg-isolate").checked, dynamic_manager: document.getElementById("chk-bg-dynamic").checked, freeze_background: document.getElementById("chk-freeze").checked, freeze_processes: document.getElementById("field-freeze").value.split(",").map((x) => x.trim()).filter(Boolean) },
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
const OV_ITEMS = [
  ["fps", "FPS"], ["ms", "Frame time"], ["low", "1% low"], ["cpu", "CPU"], ["gpu", "GPU"], ["vram", "VRAM"], ["ram", "RAM"],
  ["cores", "Cores in use"], ["temp", "GPU temperature / power"], ["key", "Clean RAM hint"], ["mode", "Mode"], ["plan", "Power plan"], ["nvidia", "NVIDIA profile"],
  ["frozen", "Frozen apps"], ["quiet", "Quiet notifications"], ["split", "Game / background cores"],
];
function renderOvItems() {
  let off = [];
  try { off = JSON.parse(localStorage.getItem("cp_overlay_off") || "[]"); } catch {}
  const box = document.getElementById("ov-items");
  box.replaceChildren();
  OV_ITEMS.forEach(([k, label]) => {
    const l = document.createElement("label"); l.className = "ov-chip";
    const c = document.createElement("input"); c.type = "checkbox"; c.checked = !off.includes(k);
    c.addEventListener("change", () => {
      let cur = []; try { cur = JSON.parse(localStorage.getItem("cp_overlay_off") || "[]"); } catch {}
      cur = cur.filter((x) => x !== k); if (!c.checked) cur.push(k);
      localStorage.setItem("cp_overlay_off", JSON.stringify(cur));
    });
    const sp = document.createElement("span"); sp.textContent = t(label);
    l.append(c, sp); box.appendChild(l);
  });
}
renderOvItems();
document.getElementById("ov-items-all").addEventListener("click", () => { localStorage.setItem("cp_overlay_off", "[]"); renderOvItems(); });
document.getElementById("ov-items-min").addEventListener("click", () => { localStorage.setItem("cp_overlay_off", JSON.stringify(OV_ITEMS.map((x) => x[0]).filter((k) => k !== "fps"))); renderOvItems(); });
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
  document.querySelectorAll(".sb-item[data-tab]").forEach((b) => b.addEventListener("click", () => switchTab(b.dataset.tab)));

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
    // Só desfaz o plano se o Boostora o trocou: volta ao plano que o utilizador tinha (não força o "Equilibrado").
    try { const pp = await invoke("powerplan_status"); if (pp.exists) await invoke("powerplan_remove"); } catch {}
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
      session: { gpu_high_performance: true, disable_fullscreen_optimizations: false, silence_notifications: false },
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
      session: { gpu_high_performance: true, disable_fullscreen_optimizations: false, silence_notifications: false },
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


// ───────────── Tweaks ─────────────
const TW_CATS = ["Input", "Graphics", "System", "Power", "Network"]; const TW_EXTRA = ["Apps", "Comfort", "Risky"]; /* shown in the list, never counted in the score or applied by "recommended" */
let twFilter = "all";
let twItems = [];

function twStateLabel(i) {
  if (i.state === "unsupported") return t("Not available");
  if (i.state === "on") return t("On");
  if (i.state === "partial") return t("Partly");
  return t("Off");
}

// Every category the page lists. Nothing is hidden: Debloat and Cleanup rows also live in their own tabs.
const TW_ALL_CATS = [...TW_CATS, "Debloat", "Cleanup", ...TW_EXTRA];
let twSearch = "";
let twLoading = null;
let twFirstPaint = true;

// Full reload. Shows what we already have at once, then replaces it with fresh data.
function refreshTweaks() {
  if (twLoading) return twLoading;
  twLoading = (async () => {
    if (twItems.length) renderTweaks(); else renderTweakSkeleton();
    try { twItems = await invoke("list_tweaks"); } catch (e) { showToast(t("Error: {0}", e)); return; }
    renderTweaks();
    renderScan();
    refreshStartup();
  })().finally(() => { twLoading = null; });
  return twLoading;
}

// After an apply/revert only the tweaks that were touched are read again, and only their rows are flashed.
async function twRefreshSome(ids) {
  try {
    const fresh = await invoke("list_tweaks_some", { ids });
    const byId = new Map(fresh.map((i) => [i.id, i]));
    twItems = twItems.map((i) => byId.get(i.id) || i);
    renderTweaks(new Set(ids));
  } catch { await refreshTweaks(); }
}

function renderTweakSkeleton() {
  const box = document.getElementById("tw-list");
  if (!box || box.children.length) return;
  const g = mkEl("div", "tw-group");
  for (let n = 0; n < 6; n++) g.appendChild(mkEl("div", "tw-row tw-skel"));
  box.replaceChildren(g);
}

let twCat = "";
const TW_CAT_INFO = {
  Input: "Mouse, keyboard and input handling: less delay between your hand and the screen.",
  Graphics: "GPU scheduling, fullscreen and display settings that keep frames smooth.",
  System: "Windows background work, services and startup behaviour.",
  Power: "Power plan and CPU settings so the PC does not slow itself down.",
  Network: "Network card, TCP and traffic priority for lower ping and jitter.",
  Debloat: "Telemetry, ads, suggestions and Windows features you may not want.",
  Cleanup: "Quick cleanup actions. The full scanner is in the Cleanup tab.",
  Apps: "Per-app tuning: overlays, hardware acceleration and CPU priority.",
  Comfort: "Small comfort changes: animations, sounds and visual noise.",
  Risky: "Lowers security or removes features. Apply one at a time, never in a batch.",
};

function twMatches(i) {
  if (twFilter === "recommended" && !(i.recommended && !i.skip_reason)) return false;
  if (twFilter === "on" && i.state !== "on") return false;
  if (twFilter === "off" && !(i.state === "off" || i.state === "partial")) return false;
  if (twFilter === "skipped" && !(i.skip_reason || i.state === "unsupported")) return false;
  if (twCat && i.category !== twCat) return false;
  const q = twSearch.trim().toLowerCase();
  if (q) {
    const hay = `${t(i.title)} ${t(i.desc)} ${i.title} ${i.id} ${t(i.category)}`.toLowerCase();
    if (!q.split(/\s+/).every((w) => hay.includes(w))) return false;
  }
  return true;
}

const twUsable = (i) => !i.skip_reason && i.state !== "unsupported" && i.state !== "action";

// Left rail: one button per section with how many of its tweaks are already on.
function ensureTwLayout() {
  let lay = document.getElementById("tw-layout");
  if (lay) return lay;
  const list = document.getElementById("tw-list");
  if (!list) return null;
  lay = mkEl("div", "tw-layout"); lay.id = "tw-layout";
  const rail = mkEl("nav", "tw-rail"); rail.id = "tw-rail"; rail.setAttribute("aria-label", t("Sections"));
  list.parentNode.insertBefore(lay, list);
  lay.append(rail, list);
  return lay;
}

function renderRail() {
  ensureTwLayout();
  const rail = document.getElementById("tw-rail");
  if (!rail) return;
  const frag = document.createDocumentFragment();
  const mkItem = (key, label, items) => {
    const usable = items.filter(twUsable);
    const on = usable.filter((i) => i.state === "on").length;
    const b = mkEl("button", "tw-rail-item"); b.type = "button";
    b.setAttribute("aria-pressed", String(twCat === key));
    const top = mkEl("span", "tw-rail-top");
    top.append(mkEl("strong", "", label), mkEl("em", "", key === "" ? String(items.length) : `${on}/${usable.length}`));
    b.appendChild(top);
    if (key !== "") {
      const bar = mkEl("span", "tw-rail-bar"); const f = mkEl("i");
      f.style.width = usable.length ? `${Math.round((on * 100) / usable.length)}%` : "0%";
      bar.appendChild(f); b.appendChild(bar);
    }
    b.addEventListener("click", () => { twCat = key; renderTweaks(); });
    return b;
  };
  frag.appendChild(mkItem("", t("All sections"), twItems));
  for (const c of TW_ALL_CATS) { const its = twItems.filter((i) => i.category === c); if (its.length) frag.appendChild(mkItem(c, t(c), its)); }
  rail.replaceChildren(frag);
}

// Header of one section: what it does, how far along it is, and the two buttons that act on the rows shown below it.
function twGroupHead(cat, rows) {
  const head = mkEl("div", "tw-ghead");
  const left = mkEl("div", "tw-ghead-l");
  left.append(mkEl("h2", "", t(cat)), mkEl("p", "note", t(TW_CAT_INFO[cat] || "")));
  const side = mkEl("div", "tw-ghead-r");
  const usable = rows.filter(twUsable);
  const on = usable.filter((i) => i.state === "on").length;
  if (usable.length) side.appendChild(mkEl("span", "tw-tag" + (on === usable.length ? " on" : ""), t("{0} of {1} on", on, usable.length)));
  if (cat !== "Risky") {
    const ids = rows.map((i) => i.id);
    const n = twApplicable(ids).length;
    if (n) {
      const b = mkEl("button", "btn sm primary", t("Apply all ({0})", n)); b.type = "button";
      b.addEventListener("click", () => twBatch(t(cat), ids));
      side.appendChild(b);
    }
    const undo = rows.filter((i) => i.has_backup && twUsable(i)).map((i) => i.id);
    if (undo.length) {
      const u = mkEl("button", "btn sm", t("Undo section ({0})", undo.length)); u.type = "button";
      u.addEventListener("click", () => twUndoIds(t(cat), undo));
      side.appendChild(u);
    }
  }
  head.append(left, side);
  return head;
}

// Builds the page from twItems, with no waiting on Windows. The new DOM replaces the old in one step, so scroll and layout do not jump.
function renderTweaks(flash = new Set()) {
  renderPresets();
  renderFilters();
  renderRail();
  const mk = (i) => { const r = twRow(i); if (flash.has(i.id)) r.classList.add("tw-flash"); return r; };
  const quick = document.getElementById("tw-list-cleanup");
  if (quick) quick.replaceChildren(...twItems.filter((x) => x.category === "Cleanup").map(mk));
  const deep = document.getElementById("tw-list-debloat");
  if (deep) deep.replaceChildren(...twItems.filter((x) => x.category === "Debloat").map(mk));
  const box = document.getElementById("tw-list");
  const frag = document.createDocumentFragment();
  let shown = 0;
  for (const cat of TW_ALL_CATS) {
    const rows = twItems.filter((i) => i.category === cat && twMatches(i));
    if (!rows.length) continue;
    shown += rows.length;
    const g = document.createElement("div");
    g.className = "tw-group" + (twFirstPaint ? " tw-enter" : "");
    g.appendChild(twGroupHead(cat, rows));
    for (const i of rows) g.appendChild(mk(i));
    frag.appendChild(g);
  }
  if (!shown && twItems.length) frag.appendChild(mkEl("p", "note", t("No tweaks match. Clear the search or pick another filter.")));
  if (box) box.replaceChildren(frag);
  if (twItems.length) twFirstPaint = false;
  renderScore();
  renderPickers();
  renderNavStatus();
}

function renderFilters() {
  const bar = document.getElementById("tw-filters");
  if (!bar) return;
  let search = document.getElementById("tw-search");
  if (!search) {
    search = document.createElement("input");
    search.id = "tw-search"; search.type = "search"; search.className = "tw-search";
    search.placeholder = t("Search all tweaks…"); search.setAttribute("aria-label", t("Search all tweaks…"));
    let tm = null;
    search.addEventListener("input", () => { clearTimeout(tm); tm = setTimeout(() => { twSearch = search.value; renderTweaks(); }, 120); });
    bar.parentNode.insertBefore(search, bar);
  }
  const defs = [
    ["all", t("All"), twItems.length],
    ["recommended", t("Recommended"), twItems.filter((i) => i.recommended && !i.skip_reason).length],
    ["on", t("On"), twItems.filter((i) => i.state === "on").length],
    ["off", t("Off"), twItems.filter((i) => i.state === "off" || i.state === "partial").length],
    ["skipped", t("Not for this PC"), twItems.filter((i) => i.skip_reason || i.state === "unsupported").length],
  ];
  const frag = document.createDocumentFragment();
  for (const [key, label, n] of defs) {
    const b = mkEl("button", "chip-btn", `${label} (${n})`);
    b.type = "button";
    b.setAttribute("aria-pressed", String(twFilter === key));
    b.addEventListener("click", () => { twFilter = key; renderTweaks(); });
    frag.appendChild(b);
  }
  bar.replaceChildren(frag);
}

async function renderScan() {
  let hw;
  try { hw = await invoke("pc_scan"); } catch { return; }
  const chips = document.getElementById("tw-scan-chips");
  chips.innerHTML = "";
  const add = (txt) => { const s = document.createElement("span"); s.className = "tw-tag"; s.textContent = txt; chips.appendChild(s); };
  add(hw.cpu);
  add(t("{0} cores / {1} threads", hw.physical_cores, hw.logical_cores) + (hw.hybrid ? " · " + t("hybrid") : ""));
  add(`${hw.ram_gb} GB RAM`);
  add(hw.system_drive_ssd === true ? "SSD" : hw.system_drive_ssd === false ? "HDD" : t("Disk unknown"));
  add(hw.laptop ? t("Laptop") : t("Desktop"));
  add(`Windows build ${hw.windows_build}`);
  const todo = twItems.filter((i) => i.recommended && !i.skip_reason && i.state !== "on" && i.state !== "unsupported" && i.state !== "action").length;
  const skipped = twItems.filter((i) => i.skip_reason).length;
  const done = twItems.filter((i) => i.state === "on").length;
  const drift = twItems.filter((i) => i.drifted).length;
  document.getElementById("tw-scan-sum").textContent =
    t("{0} recommended tweaks to apply · {1} already on · {2} skipped for your hardware", todo, done, skipped) +
    (drift ? " · " + t("{0} undone by Windows", drift) : "");
}

function twRow(i) {
  const row = document.createElement("div");
  row.className = "tw-row";
  row.dataset.id = i.id;
  const main = document.createElement("div");
  main.className = "tw-main";
  const title = document.createElement("strong");
  title.textContent = t(i.title);
  const desc = document.createElement("p");
  desc.textContent = t(i.desc);
  main.append(title, desc);
  const tags = document.createElement("div");
  tags.className = "tw-tags";
  const tag = (txt, cls = "") => { const s = document.createElement("span"); s.className = `tw-tag ${cls}`; s.textContent = txt; tags.appendChild(s); };
  if (i.state !== "action") {
    tag(twStateLabel(i), i.state === "on" ? "on" : "");
    if (i.total > 0 && i.state !== "unsupported") tag(`${i.ok_count}/${i.total}`);
    if (i.detail) tag(t(i.detail));
  }
  if (i.skip_reason) tag(t("Skipped for your PC: {0}", t(i.skip_reason)));
  if (i.drifted) tag(t("Windows undid this change"), "warn");
  if (i.recommended && !i.skip_reason) tag(t("Recommended"), "rec");
  if (i.admin) tag(t("Needs Administrator (UAC prompt)"));
  if (i.reboot) tag(t("Restart needed"));
  main.appendChild(tags);
  const btns = document.createElement("div");
  btns.className = "tw-btns";
  if (i.state === "action") {
    const b = document.createElement("button");
    b.className = "btn sm primary"; b.textContent = t("Run");
    b.addEventListener("click", () => twRun("apply", [i.id], b));
    btns.appendChild(b);
  } else if (i.state !== "unsupported" && !i.skip_reason) {
    // One switch: it acts the moment you click it.
    const sw = document.createElement("label");
    sw.className = "pill-switch tw-sw";
    const cb = document.createElement("input");
    cb.type = "checkbox"; cb.checked = i.state === "on";
    cb.setAttribute("aria-label", t(i.title));
    if (i.state === "on" && !i.has_backup) { cb.disabled = true; sw.title = t("Already on in Windows: nothing to restore"); }
    cb.addEventListener("change", async () => {
      const want = cb.checked; if (want && i.category === "Risky" && !(await askConfirm(t(i.desc), { title: t("This lowers your PC's security or breaks features"), ok: t("Apply anyway"), danger: true }))) { cb.checked = false; return; }
      row.classList.add("busy"); cb.disabled = true;
      const res = await twRunQuiet(want ? "apply" : "revert", [i.id]);
      row.classList.remove("busy");
      if (!res) { cb.checked = !want; cb.disabled = false; }
      twRefreshSome([i.id]);
    });
    sw.append(cb, document.createElement("i"));
    btns.appendChild(sw);
  }
  row.append(main, btns);
  return row;
}

// Same as twRun but for the switch: returns true when every id worked.
async function twRunQuiet(action, ids) {
  try {
    const res = await runTw({ action, ids });
    const failed = res.filter((r) => !r.ok);
    showToast(t(res[0].message));
    return !failed.length;
  } catch (e) { showToast(t("Error: {0}", e)); return false; }
}

async function twRun(action, ids, btn, confirmed = false) {
  if (btn) { btn.disabled = true; btn.textContent = t("Applying…"); }
  try {
    const res = await runTw({ action, ids, confirmed });
    const failed = res.filter((r) => !r.ok);
    if (res.length === 1) showToast(t(res[0].message));
    else showToast(failed.length ? `${res.length - failed.length}/${res.length} · ${t(failed[0].message)}` : `${res.length}/${res.length} ✓`);
  } catch (e) { showToast(t("Error: {0}", e)); }
  await twRefreshSome(ids);
}

// ───────────── Aplicar em lote: secções, presets e desfazer o último lote ─────────────
const TW_BASE = ["game_mode", "game_dvr", "mmcss_games", "power_cpu", "power_hw", "task_offload", "power_throttling", "keyboard_fast", "mouse_accel", "ads_off", "delivery_off", "edge_bg_off"]; // same as MODE_SETS.base (that one is defined further down)
const TW_PRESETS = [
  { key: "minimal", title: "Minimal", desc: "Only the safest changes: Game Mode on, Game DVR off, no mouse acceleration, no ads.",
    ids: ["game_mode", "game_dvr", "mouse_accel", "ads_off", "delivery_off", "edge_bg_off", "keyboard_fast"] },
  { key: "balanced", title: "Balanced", desc: "The base set: Minimal plus power, hardware scheduling and background tidy-up.",
    ids: [...TW_BASE, "hags", "fso_global", "background_apps", "telemetry_off"] },
  { key: "competitive", title: "Competitive", desc: "Balanced plus lower input and network latency (Nagle, network card, timer, input queue).",
    ids: [...TW_BASE, "hags", "fso_global", "background_apps", "msi_gpu", "mpo_off", "input_queue", "global_timer", "nagle_off", "nic_ethernet_latency", "nic_wifi_perf", "nic_power_off", "foreground_boost", "sticky_keys_off", "dynamic_tick_off"] },
  { key: "streaming", title: "Streaming", desc: "Balanced plus priority for OBS, a lighter OBS and quieter browsers and Discord.",
    ids: [...TW_BASE, "hags", "prio_obs", "obs_lite", "browser_perf", "discord_hw_off", "steam_overlay_off"] },
];
const TW_LAST_BATCH = "boostora.lastBatch";

// Which of these ids can really be applied on this PC. Risky ones are never part of a batch.
function twApplicable(ids) {
  const want = new Set(ids);
  return twItems.filter((i) => want.has(i.id) && i.category !== "Risky" && !i.skip_reason && i.state !== "unsupported" && i.state !== "action" && i.state !== "on");
}

async function twBatch(name, ids) {
  const todo = twApplicable(ids);
  if (!todo.length) { showToast(t("Nothing to apply: everything here is already on or not available on your PC.")); return; }
  const admin = todo.filter((i) => i.admin).length, reboot = todo.filter((i) => i.reboot).length;
  const list = todo.map((i) => "• " + t(i.title)).join("\n");
  const msg = `${t("{0} tweaks will be applied:", todo.length)}\n${list}\n\n` +
    (admin ? t("{0} need administrator permission (one UAC prompt).", admin) + "\n" : "") +
    (reboot ? t("{0} need a restart.", reboot) + "\n" : "") +
    t("You can undo the whole batch afterwards with one click.");
  if (!(await askConfirm(msg, { title: name, ok: t("Apply {0}", todo.length) }))) return;
  let res;
  try { res = await runTw({ action: "apply", ids: todo.map((i) => i.id), confirmed: true }); } catch (e) { showToast(t("Error: {0}", e)); return; }
  const okIds = res.filter((r) => r.ok).map((r) => r.id);
  const failed = res.filter((r) => !r.ok);
  if (okIds.length) { try { localStorage.setItem(TW_LAST_BATCH, JSON.stringify({ name, ids: okIds, at: Date.now() })); } catch { /* storage unavailable */ } }
  showToast(failed.length ? `${okIds.length}/${res.length} · ${t(failed[0].message)}` : `${res.length}/${res.length} ✓`);
  twRefreshSome(todo.map((i) => i.id));
}

function twLastBatch() {
  try { const b = JSON.parse(localStorage.getItem(TW_LAST_BATCH) || "null"); return b && Array.isArray(b.ids) ? b : null; } catch { return null; }
}

async function twUndoBatch() {
  const b = twLastBatch(); if (!b) return;
  const ids = b.ids.filter((id) => twItems.some((i) => i.id === id && i.has_backup));
  try { localStorage.removeItem(TW_LAST_BATCH); } catch { /* ignore */ }
  if (!ids.length) { showToast(t("Nothing to undo.")); twRefreshSome(b.ids); return; }
  await twRun("revert", ids, null, true);
}

// Undo a list of tweaks after showing which ones. One UAC prompt at most.
async function twUndoIds(name, ids) {
  const items = twItems.filter((i) => ids.includes(i.id) && i.has_backup);
  if (!items.length) { showToast(t("Nothing to undo.")); return; }
  const msg = `${t("{0} tweaks will go back to how they were:", items.length)}\n${items.map((i) => "• " + t(i.title)).join("\n")}`;
  if (!(await askConfirm(msg, { title: name, ok: t("Undo {0}", items.length) }))) return;
  await twRun("revert", items.map((i) => i.id), null, true);
}

// ───────────── Pick-and-apply lists (Latency & network page) ─────────────
const LAT_IDS = ["input_queue", "global_timer", "dynamic_tick_off", "msi_gpu", "mpo_off", "foreground_boost", "mouse_accel", "keyboard_fast", "sticky_keys_off", "vrr_windowed", "power_throttling", "hags"];
const latIds = () => LAT_IDS.filter((id) => twItems.some((i) => i.id === id));
const netIds = () => [...new Set([...twItems.filter((i) => i.category === "Network").map((i) => i.id), "delivery_off"])].filter((id) => twItems.some((i) => i.id === id));
const PICKERS = [["lat-picker", latIds, "Latency"], ["net-picker", netIds, "Network"]];
const pickSel = {};
const pickInit = new Set();
const pickable = (i) => twUsable(i) && i.category !== "Risky";

function renderPickers() { for (const [host, fn, name] of PICKERS) renderPicker(host, fn(), t(name)); }

function pickedIds(host) {
  const sel = pickSel[host] || new Set();
  return [...sel].filter((id) => twItems.some((i) => i.id === id && pickable(i)));
}

function renderPicker(hostId, ids, name) {
  const host = document.getElementById(hostId);
  if (!host) return;
  if (!twItems.length) { host.replaceChildren(mkEl("p", "note", t("Loading…"))); return; }
  const items = ids.map((id) => twItems.find((i) => i.id === id)).filter(Boolean);
  const sel = (pickSel[hostId] ||= new Set());
  if (!pickInit.has(hostId)) { pickInit.add(hostId); items.filter((i) => pickable(i) && i.state !== "on").forEach((i) => sel.add(i.id)); }
  const toApply = () => items.filter((i) => sel.has(i.id) && pickable(i) && i.state !== "on");
  const toUndo = () => items.filter((i) => sel.has(i.id) && i.state === "on" && i.has_backup);
  const bar = mkEl("div", "pk-bar");
  const bApply = mkEl("button", "btn sm primary"); bApply.type = "button";
  const bUndo = mkEl("button", "btn sm"); bUndo.type = "button";
  const bAll = mkEl("button", "btn sm ghost", t("Select all")); bAll.type = "button";
  const bNone = mkEl("button", "btn sm ghost", t("Select none")); bNone.type = "button";
  const paint = () => {
    const a = toApply().length, u = toUndo().length;
    bApply.textContent = t("Apply selected ({0})", a); bApply.disabled = !a;
    bUndo.textContent = t("Undo selected ({0})", u); bUndo.hidden = !u;
  };
  const rows = mkEl("div", "pk-list");
  for (const i of items) {
    const row = mkEl("label", "pk-row" + (pickable(i) ? "" : " dis"));
    const cb = mkEl("input"); cb.type = "checkbox";
    cb.checked = sel.has(i.id) && pickable(i);
    cb.disabled = !pickable(i) || (i.state === "on" && !i.has_backup);
    cb.setAttribute("aria-label", t(i.title));
    cb.addEventListener("change", () => { cb.checked ? sel.add(i.id) : sel.delete(i.id); paint(); });
    const main = mkEl("div", "pk-main");
    main.append(mkEl("strong", "", t(i.title)), mkEl("p", "", t(i.desc)));
    const tags = mkEl("div", "tw-tags");
    const tag = (txt, cls = "") => tags.appendChild(mkEl("span", `tw-tag ${cls}`, txt));
    tag(twStateLabel(i), i.state === "on" ? "on" : "");
    if (i.state === "on" && !i.has_backup) tag(t("Already on in Windows: nothing to restore"));
    if (i.skip_reason) tag(t("Skipped for your PC: {0}", t(i.skip_reason)));
    if (i.recommended && !i.skip_reason) tag(t("Recommended"), "rec");
    if (i.admin) tag(t("Needs Administrator (UAC prompt)"));
    if (i.reboot) tag(t("Restart needed"));
    main.appendChild(tags);
    row.append(cb, main);
    rows.appendChild(row);
  }
  bAll.addEventListener("click", () => { items.filter(pickable).forEach((i) => { if (!(i.state === "on" && !i.has_backup)) sel.add(i.id); }); renderPicker(hostId, ids, name); });
  bNone.addEventListener("click", () => { sel.clear(); renderPicker(hostId, ids, name); });
  bApply.addEventListener("click", () => twBatch(name, toApply().map((i) => i.id)));
  bUndo.addEventListener("click", () => twUndoIds(name, toUndo().map((i) => i.id)));
  bar.append(bApply, bUndo, bAll, bNone);
  host.replaceChildren(rows, bar);
  paint();
}

function renderPresets() {
  const page = document.getElementById("tw-filters");
  if (!page) return;
  let bar = document.getElementById("tw-presets");
  if (!bar) {
    bar = document.createElement("div"); bar.id = "tw-presets"; bar.className = "panel"; bar.style.marginTop = "12px";
    page.parentNode.insertBefore(bar, page);
  }
  bar.innerHTML = "";
  const head = mkEl("div"); head.append(mkEl("h2", "", t("Presets")), mkEl("p", "note", t("Pick a ready-made set, see the list, then apply it. Risky tweaks are never included.")));
  const row = mkEl("div", "btn-row"); row.style.flexWrap = "wrap"; row.style.marginTop = "8px";
  for (const p of TW_PRESETS) {
    const b = mkEl("button", "btn sm", `${t(p.title)} (${twApplicable(p.ids).length})`);
    b.type = "button"; b.title = t(p.desc);
    b.addEventListener("click", () => twBatch(t(p.title), p.ids));
    row.appendChild(b);
  }
  const last = twLastBatch();
  if (last && last.ids.some((id) => twItems.some((i) => i.id === id && i.has_backup))) {
    const u = mkEl("button", "btn sm danger", t("Undo last batch ({0})", last.name));
    u.type = "button"; u.addEventListener("click", twUndoBatch); row.appendChild(u);
  }
  bar.append(head, row);
}

async function refreshStartup() {
  const box = document.getElementById("tw-startup");
  let items = [];
  try { items = await invoke("list_startup_items"); } catch { return; }
  box.innerHTML = "";
  if (!items.length) { box.textContent = t("No startup programs found."); return; }
  for (const it of items) {
    const row = document.createElement("div");
    row.className = "tw-su";
    const name = document.createElement("strong");
    name.textContent = it.name;
    const cmd = document.createElement("code");
    cmd.textContent = it.command;
    cmd.title = it.command;
    const sw = document.createElement("label");
    sw.className = "pill-switch";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = it.enabled;
    cb.setAttribute("aria-label", it.name);
    const knob = document.createElement("i");
    sw.append(cb, knob);
    cb.addEventListener("change", async () => {
      try { showToast(t(await invoke("set_startup_item", { name: it.name, hive: it.hive, enabled: cb.checked }))); }
      catch (e) { cb.checked = !cb.checked; showToast(t(String(e))); }
    });
    row.append(name, cmd, sw);
    box.appendChild(row);
  }
}

// ───────────── Tweaks: BIOS, timer, DNS, cleanup, app tuner, debloat ─────────────
const mkEl = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text !== undefined) e.textContent = text; return e; };
const fmtMB = (b) => `${(b / 1048576).toFixed(1)} MB`;

async function renderBios() {
  let hw;
  try { hw = await invoke("get_hw_stats"); } catch { return; }
  const box = document.getElementById("tw-bios");
  if (!hw?.ram_rated_mts || !hw?.ram_mts) { box.hidden = true; return; }
  document.getElementById("tw-bios-msg").textContent = t("Your RAM is rated for {0} MT/s but runs at {1} MT/s. Enabling its XMP/EXPO profile in the BIOS usually fixes that.", hw.ram_rated_mts, hw.ram_mts);
  box.hidden = false;
}

async function runTimerTest(btn) {
  btn.disabled = true; btn.textContent = t("Applying…");
  const out = document.getElementById("tm-out");
  try {
    const r = await invoke("timer_benchmark", { restoreMs: manualTimerActive ? 0.5 : null });
    out.innerHTML = "";
    const tmax = Math.max(...r.points.map((p) => p.avg_ms));
    for (const p of r.points) {
      const row = mkEl("div", "tw-su");
      row.append(mkEl("strong", "", p.requested_ms === 0 ? t("Windows default") : `${p.requested_ms} ms`),
        mkEl("code", "", `${t("active")} ${p.active_ms.toFixed(3)} ms · ${t("sleep(1 ms) took")} ${p.avg_ms.toFixed(3)} ms · ${t("worst")} ${p.max_ms.toFixed(2)} ms`), barEl(p.avg_ms, tmax, p.requested_ms === r.best_ms));
      out.appendChild(row);
    }
    const gain = r.baseline_avg_ms - r.best_avg_ms;
    out.appendChild(mkEl("p", "note", gain > 0.15
      ? t("Best: {0} ms — sleeps are {1} ms closer to 1 ms than the default.", r.best_ms, gain.toFixed(3))
      : t("Best: {0} ms, but the difference from the default is tiny on this PC ({1} ms).", r.best_ms, gain.toFixed(3))));
    const use = mkEl("button", "btn sm primary", t("Use {0} ms", r.best_ms));
    use.addEventListener("click", async () => {
      try { showToast(await invoke("set_manual_timer", { ms: r.best_ms })); manualTimerActive = true; } catch (e) { showToast(t("Error: {0}", e)); }
    });
    out.appendChild(use);
  } catch (e) { showToast(t("Error: {0}", e)); }
  btn.disabled = false; btn.textContent = t("Run test");
}

async function runDnsTest(btn) {
  btn.disabled = true; btn.textContent = t("Applying…");
  const out = document.getElementById("dns-out");
  try {
    const [res, st] = await Promise.all([invoke("dns_benchmark"), invoke("dns_status")]);
    out.innerHTML = "";
    const best = res.find((r) => r.median_ms != null);
    const dmax = Math.max(...res.map((r) => r.median_ms || 0), 1);
    for (const r of res) {
      const row = mkEl("div", "tw-su");
      row.append(mkEl("strong", "", r.key === "current" ? t("Current (your ISP / router)") : r.name),
        mkEl("code", "", r.servers.join(", ")),
        barEl(r.median_ms || 0, dmax, r === best), mkEl("span", "tw-tag" + (r === best ? " on" : ""), r.median_ms == null ? t("no answer") : `${r.median_ms.toFixed(1)} ms`));
      out.appendChild(row);
    }
    const cur = res.find((r) => r.key === "current");
    if (best && best.key !== "current" && cur?.median_ms != null && best.median_ms < cur.median_ms * 0.8) {
      out.appendChild(mkEl("p", "note", t("{0} answers faster than your current DNS.", best.name)));
      const b = mkEl("button", "btn sm primary", t("Use {0}", best.name) + " (UAC)");
      b.addEventListener("click", async () => { showToast(t((await runTw({ action: "apply", ids: [`dns:${best.key}`] }))[0]?.message || "")); runDnsTest(btn); });
      out.appendChild(b);
    } else {
      out.appendChild(mkEl("p", "note", t("Your current DNS is already among the fastest. Nothing to change.")));
    }
    if (st.changed_by_boostora) {
      const b = mkEl("button", "btn sm", t("Restore my original DNS") + " (UAC)");
      b.addEventListener("click", async () => { showToast(t((await runTw({ action: "revert", ids: ["dns"] }))[0]?.message || "")); runDnsTest(btn); });
      out.appendChild(b);
    }
  } catch (e) { showToast(t("Error: {0}", e)); }
  btn.disabled = false; btn.textContent = t("Test DNS speed");
}

async function renderAutoClean() {
  const cfg = await invoke("get_autoclean");
  const en = document.getElementById("ac-enabled"), iv = document.getElementById("ac-interval");
  en.checked = cfg.enabled; iv.value = String(cfg.interval_min);
  document.getElementById("ac-last").textContent = cfg.last_result || "";
  const save = async () => { cfg.enabled = en.checked; cfg.interval_min = Number(iv.value); try { await invoke("set_autoclean", { cfg }); showToast(t("Saved.")); } catch (e) { showToast(t("Error: {0}", e)); } };
  en.onchange = save; iv.onchange = save;
}

// ───────────── Cleanup: scan, see what each item is, clean what is safe ─────────────
let clBusy = false, clLastScan = 0;

// "Freed 12.3 MB." messages from the engine, added up.
const freedMB = (res) => res.reduce((a, r) => a + (r.ok ? parseFloat((/Freed ([\d.]+) MB/.exec(r.message || "") || [0, 0])[1]) : 0), 0);
const blockedNames = (b) => b.map((x) => x.label).join(", ");

// Asks, then closes the programs that keep a cache locked. Returns false if the user said no.
async function closeBlockers(blockers) {
  const msg = `${t("These programs are open and keep their cache locked:")}\n${blockers.map((b) => "• " + b.label).join("\n")}\n\n${t("They will be closed so the cache can be cleaned. Save your work first. Or untick that item to clean the rest without closing anything.")}`;
  if (!(await askConfirm(msg, { title: t("Close programs"), ok: t("Close them and clean"), danger: true }))) return false;
  const left = await invoke("close_programs", { images: blockers.flatMap((b) => b.images) }).catch(() => []);
  if (left.length) showToast(t("Could not close: {0}", left.join(", ")));
  return true;
}

async function runCleanScan(btn, prevTotal = null) {
  if (clBusy) return;
  clBusy = true;
  const out = document.getElementById("cl-out"), sum = document.getElementById("cl-summary");
  btn.disabled = true; btn.textContent = t("Scanning…");
  if (!out.children.length) out.replaceChildren(mkEl("p", "note", t("Scanning…")));
  try {
    const items = (await invoke("scan_junk")).sort((a, b) => b.bytes - a.bytes);
    clLastScan = Date.now();
    const total = items.reduce((a, i) => a + i.bytes, 0);
    navState.clean = items.filter((i) => i.safe).reduce((a, i) => a + i.bytes, 0); renderNavStatus();
    const safeTotal = items.filter((i) => i.safe).reduce((a, i) => a + i.bytes, 0);
    const sel = new Set(items.filter((i) => i.safe && i.bytes > 0).map((i) => i.id));
    const cmax = Math.max(...items.map((i) => i.bytes), 1);

    const sumBox = mkEl("div", "cl-sum");
    const big = mkEl("div", "cl-big"); big.append(mkEl("strong", "", fmtMB(total)), mkEl("span", "", t("can be removed")));
    const small = mkEl("div", "cl-small");
    small.appendChild(mkEl("span", "tw-tag on", t("{0} safe: they rebuild themselves", fmtMB(safeTotal))));
    if (prevTotal != null && prevTotal > total) small.appendChild(mkEl("span", "tw-tag rec", t("Freed {0}", fmtMB(prevTotal - total))));
    sumBox.append(big, small);
    sum.replaceChildren(sumBox);

    const rows = mkEl("div", "pk-list");
    const bSafe = mkEl("button", "btn sm primary"); bSafe.type = "button";
    const bSel = mkEl("button", "btn sm"); bSel.type = "button";
    const paint = () => {
      const picked = items.filter((i) => sel.has(i.id));
      bSel.textContent = t("Clean selected ({0} · {1})", picked.length, fmtMB(picked.reduce((a, i) => a + i.bytes, 0)));
      bSel.disabled = !picked.length;
      const safeN = items.filter((i) => i.safe && i.bytes > 0);
      bSafe.textContent = t("Clean the safe ones ({0})", fmtMB(safeN.reduce((a, i) => a + i.bytes, 0)));
      bSafe.disabled = !safeN.length;
    };
    for (const it of items) {
      const row = mkEl("label", "pk-row" + (it.bytes === 0 ? " dis" : ""));
      const cb = mkEl("input"); cb.type = "checkbox"; cb.checked = sel.has(it.id); cb.disabled = it.bytes === 0;
      cb.setAttribute("aria-label", t(it.label));
      cb.addEventListener("change", () => { cb.checked ? sel.add(it.id) : sel.delete(it.id); paint(); });
      const main = mkEl("div", "pk-main");
      main.append(mkEl("strong", "", t(it.label)), mkEl("p", "", t(it.desc)), barEl(it.bytes, cmax, false));
      const tags = mkEl("div", "tw-tags");
      tags.appendChild(mkEl("span", "tw-tag" + (it.safe ? " on" : " warn"), it.safe ? t("Safe") : t("Optional: not rebuilt")));
      if (it.admin) tags.appendChild(mkEl("span", "tw-tag", t("Needs Administrator (UAC prompt)")));
      if (it.blocked?.length) tags.appendChild(mkEl("span", "tw-tag warn", t("Open now, will be closed: {0}", blockedNames(it.blocked))));
      main.appendChild(tags);
      row.append(cb, main, mkEl("span", "pk-size", it.bytes === 0 ? t("Nothing to clean") : fmtMB(it.bytes)));
      rows.appendChild(row);
    }
    const doClean = async (picked) => {
      if (!picked.length) return;
      const optional = picked.filter((i) => !i.safe);
      if (optional.length && !(await askConfirm(`${t("These are not rebuilt automatically:")}\n${optional.map((i) => "• " + t(i.label)).join("\n")}`, { title: t("Clean"), ok: t("Clean"), danger: true }))) return;
      const ids = picked.map((i) => `clean:${i.id}`);
      const locked = picked.flatMap((i) => i.blocked || []);
      if (locked.length && !(await closeBlockers(locked))) return;
      bSafe.disabled = bSel.disabled = true;
      try {
        const r = await runTw({ action: "apply", ids, confirmed: false });
        const bad = r.filter((x) => !x.ok);
        const mb = freedMB(r);
        showToast(bad.length ? `${t("Freed {0}", mb.toFixed(1) + " MB")} · ${t(bad[0].message)}` : mb > 0 ? t("Freed {0}", mb.toFixed(1) + " MB") : t("Nothing could be freed: the files are in use."));
      } catch (e) { showToast(t("Error: {0}", e)); }
      clBusy = false;
      runCleanScan(btn, total);
    };
    bSafe.addEventListener("click", () => doClean(items.filter((i) => i.safe && i.bytes > 0)));
    bSel.addEventListener("click", () => doClean(items.filter((i) => sel.has(i.id))));
    const bar = mkEl("div", "pk-bar"); bar.append(bSafe, bSel);
    out.replaceChildren(rows, bar);
    paint();
  } catch (e) { showToast(t("Error: {0}", e)); }
  btn.disabled = false; btn.textContent = t("Scan again");
  clBusy = false;
}

// ───────────── Apps optimizer: everything that can be tuned per installed app, in one card ─────────────
const APP_BUNDLES = [
  { key: "steam", title: "Steam", tuner: "steam", ids: ["steam_overlay_off"] },
  { key: "discord", title: "Discord", ids: ["discord_hw_off"] },
  { key: "obs", title: "OBS / Streamlabs", tuner: "obs", ids: ["prio_obs", "obs_lite"] },
  { key: "chrome", title: "Google Chrome", tuner: "chrome", ids: ["chrome_bg_off"] },
  { key: "edge", title: "Microsoft Edge", tuner: "edge", ids: ["edge_bg_off"] },
  { key: "brave", title: "Brave", tuner: "brave", ids: ["brave_bg_off"] },
  { key: "firefox", title: "Firefox", tuner: "firefox", ids: [] },
  { key: "browsers", title: "Browsers: shared settings", ids: ["browser_perf", "browser_telemetry_off"], always: true, note: "Only the browsers installed on this PC are changed." },
  { key: "creative", title: "Video, design and code apps", ids: ["prio_video", "prio_design", "prio_dev"], always: true, note: "Only the apps installed on this PC are changed." },
];

// Entries of one app: the GPU choice (per-app, from the tuner) and the catalog tweaks. Each has the id the engine understands.
function appEntries(b, tuner) {
  const out = [];
  const a = b.tuner ? tuner.find((x) => x.key === b.tuner && x.found) : null;
  if (a && a.gpu !== "unsupported") out.push({ id: `app_gpu:${a.key}`, label: "Use the high-performance GPU", desc: "Windows runs this app on the dedicated graphics card instead of the integrated one.", on: a.gpu === "on", backup: !!a.gpu_backup, admin: false, reboot: false });
  for (const id of b.ids) {
    const i = twItems.find((x) => x.id === id);
    if (!i || i.skip_reason || i.state === "unsupported") continue;
    out.push({ id, label: i.title, desc: i.desc, on: i.state === "on", backup: i.has_backup, admin: i.admin, reboot: i.reboot });
  }
  return out;
}

async function appBatch(name, entries, action) {
  const todo = action === "apply" ? entries.filter((e) => !e.on) : entries.filter((e) => e.on && e.backup);
  if (!todo.length) { showToast(action === "apply" ? t("Nothing to apply: everything here is already on or not available on your PC.") : t("Nothing to undo.")); return; }
  const admin = todo.filter((e) => e.admin).length;
  const msg = `${action === "apply" ? t("{0} tweaks will be applied:", todo.length) : t("{0} tweaks will go back to how they were:", todo.length)}\n${todo.map((e) => "• " + t(e.label)).join("\n")}` +
    (action === "apply" && admin ? `\n\n${t("{0} need administrator permission (one UAC prompt).", admin)}` : "");
  if (!(await askConfirm(msg, { title: name, ok: action === "apply" ? t("Apply {0}", todo.length) : t("Undo {0}", todo.length) }))) return;
  try {
    const r = await runTw({ action, ids: todo.map((e) => e.id), confirmed: true });
    const bad = r.filter((x) => !x.ok);
    showToast(bad.length ? `${r.length - bad.length}/${r.length} · ${t(bad[0].message)}` : `${r.length}/${r.length} ✓`);
  } catch (e) { showToast(t("Error: {0}", e)); }
  await twRefreshSome(todo.map((e) => e.id).filter((id) => !id.includes(":")));
  renderApps();
}

async function renderApps() {
  const out = document.getElementById("ao-out");
  if (!out) return;
  let tuner = [];
  try { tuner = await invoke("list_tuner_apps"); } catch { /* the catalog entries still work */ }
  if (!twItems.length) await refreshTweaks();
  const cards = [];
  for (const b of APP_BUNDLES) {
    const entries = appEntries(b, tuner);
    const present = b.always || (b.tuner && tuner.some((x) => x.key === b.tuner && x.found)) || entries.length;
    if (!present || !entries.length) continue;
    cards.push([b, entries]);
  }
  if (!cards.length) { out.replaceChildren(mkEl("p", "note", t("None of the supported apps were found on this PC."))); return; }
  const grid = mkEl("div", "ao-grid");
  const all = [];
  for (const [b, entries] of cards) {
    all.push(...entries);
    const card = mkEl("div", "ao-card");
    const on = entries.filter((e) => e.on).length;
    const head = mkEl("div", "ao-head");
    head.append(mkEl("strong", "", t(b.title)), mkEl("span", "tw-tag" + (on === entries.length ? " on" : ""), t("{0} of {1} on", on, entries.length)));
    card.appendChild(head);
    if (b.note) card.appendChild(mkEl("p", "note", t(b.note)));
    const list = mkEl("ul", "ao-list");
    for (const e of entries) {
      const li = mkEl("li", e.on ? "on" : "");
      li.append(mkEl("span", "ao-dot"), mkEl("span", "", t(e.label)));
      li.title = t(e.desc);
      if (e.admin) li.appendChild(mkEl("em", "", "UAC"));
      list.appendChild(li);
    }
    card.appendChild(list);
    const row = mkEl("div", "btn-row");
    const todo = entries.filter((e) => !e.on).length;
    const bo = mkEl("button", "btn sm primary", todo ? t("Optimize this app ({0})", todo) : t("Optimized")); bo.type = "button"; bo.disabled = !todo;
    bo.addEventListener("click", () => appBatch(t(b.title), entries, "apply"));
    row.appendChild(bo);
    if (entries.some((e) => e.on && e.backup)) {
      const bu = mkEl("button", "btn sm", t("Undo")); bu.type = "button";
      bu.addEventListener("click", () => appBatch(t(b.title), entries, "revert"));
      row.appendChild(bu);
    }
    card.appendChild(row);
    grid.appendChild(card);
  }
  out.replaceChildren(grid);
  navState.apps = all.filter((e) => !e.on).length; renderNavStatus();
  const allBtn = document.getElementById("ao-all");
  if (allBtn) {
    const todo = all.filter((e) => !e.on).length;
    allBtn.textContent = todo ? t("Optimize all apps ({0})", todo) : t("All apps optimized");
    allBtn.disabled = !todo;
    allBtn.onclick = () => appBatch(t("Apps"), all, "apply");
  }
}

async function runBloatScan(btn) {
  btn.disabled = true; btn.textContent = t("Applying…");
  const out = document.getElementById("db-out");
  try {
    const items = (await invoke("list_bloat")).filter((i) => i.installed);
    out.innerHTML = "";
    if (!items.length) { out.textContent = t("None of these apps are installed. Nothing to remove."); }
    else {
      const checks = [];
      for (const it of items) {
        const row = mkEl("div", "tw-su");
        const cb = mkEl("input"); cb.type = "checkbox"; cb.setAttribute("aria-label", it.title);
        checks.push([cb, it]);
        row.append(cb, mkEl("strong", "", it.title));
        out.appendChild(row);
      }
      const go = mkEl("button", "btn sm danger", t("Remove selected"));
      go.addEventListener("click", async () => {
        const names = checks.filter(([c]) => c.checked).map(([, i]) => i.name);
        if (!names.length) return;
        if (!(await askConfirm(t("Remove {0} app(s) from your account? You can reinstall them from the Microsoft Store.", names.length), { danger: true }))) return;
        go.disabled = true;
        const r = await invoke("remove_bloat", { names });
        const bad = r.filter((x) => !x.ok);
        showToast(bad.length ? t(bad[0].message) : t("Removed {0} app(s).", r.length));
        runBloatScan(btn);
      });
      out.appendChild(go);
    }
  } catch (e) { showToast(t("Error: {0}", e)); }
  btn.disabled = false; btn.textContent = t("Find apps");
}

// ───────────── Connection test (TCP latency, jitter, loss) with before/after ─────────────
const NET_KEY = "boostora.netProbe";

function netSummary(res) {
  const ok = res.filter((r) => r.sent - r.lost > 0);
  const sent = res.reduce((a, r) => a + r.sent, 0), lost = res.reduce((a, r) => a + r.lost, 0);
  const avg = ok.length ? ok.reduce((a, r) => a + r.avg_ms, 0) / ok.length : null;
  const jit = ok.length ? ok.reduce((a, r) => a + r.jitter_ms, 0) / ok.length : null;
  return { avg, jitter: jit, loss: sent ? (lost * 100) / sent : 0, at: Date.now() };
}

async function runNetProbe(btn) {
  btn.disabled = true; btn.textContent = t("Testing…");
  const out = document.getElementById("net-out");
  try {
    const res = await invoke("net_probe");
    const now = netSummary(res);
    let prev = null;
    try { prev = JSON.parse(localStorage.getItem(NET_KEY) || "null"); } catch { /* ignore */ }
    try { localStorage.setItem(NET_KEY, JSON.stringify(now)); } catch { /* ignore */ }
    renderNavStatus();
    const frag = document.createDocumentFragment();
    const best = Math.min(...res.filter((r) => r.sent - r.lost > 0).map((r) => r.avg_ms));
    const amax = Math.max(...res.map((r) => r.avg_ms || 0), 1);
    for (const r of res) {
      const row = mkEl("div", "tw-su");
      const answered = r.sent - r.lost > 0;
      row.append(mkEl("strong", "", r.name), mkEl("code", "", r.target),
        barEl(answered ? r.avg_ms : 0, amax, answered && r.avg_ms === best),
        mkEl("span", "tw-tag" + (answered && r.avg_ms === best ? " on" : ""), answered ? `${r.avg_ms.toFixed(1)} ms` : t("no answer")),
        mkEl("span", "tw-tag", `${t("jitter")} ${r.jitter_ms.toFixed(1)} ms`),
        mkEl("span", "tw-tag" + (r.lost ? " warn" : ""), `${t("lost")} ${r.lost}/${r.sent}`));
      frag.appendChild(row);
    }
    if (now.avg != null) {
      const line = `${t("Average")} ${now.avg.toFixed(1)} ms · ${t("jitter")} ${now.jitter.toFixed(1)} ms · ${t("lost")} ${now.loss.toFixed(0)}%`;
      frag.appendChild(mkEl("p", "note", line));
      if (prev && prev.avg != null) {
        const d = now.avg - prev.avg;
        frag.appendChild(mkEl("p", "note", t("Last test: {0} ms · jitter {1} ms · {2}", prev.avg.toFixed(1), prev.jitter.toFixed(1), Math.abs(d) < 1 ? t("about the same") : d < 0 ? t("{0} ms faster now", Math.abs(d).toFixed(1)) : t("{0} ms slower now", d.toFixed(1)))));
      }
      frag.appendChild(mkEl("p", "note", t("Network results vary from second to second. Run it a few times before and after to compare.")));
    } else {
      frag.appendChild(mkEl("p", "note", t("No server answered. Check your connection.")));
    }
    out.replaceChildren(frag);
  } catch (e) { showToast(t("Error: {0}", e)); }
  btn.disabled = false; btn.textContent = t("Test connection");
}

// ───────────── Optimize everything: scan, plan, one run, one undo ─────────────
const OPT_AUTO = "boostora.optAuto", OPT_LAST = "boostora.lastOptimize";
let optBusy = false;

async function optBuildPlan() {
  const [tw, junk, tuner] = await Promise.all([invoke("list_tweaks"), invoke("scan_junk"), invoke("list_tuner_apps").catch(() => [])]);
  twItems = tw;
  const byId = new Map(tw.map((i) => [i.id, i]));
  const sel = (i) => pickable(i) && i.state !== "on";
  const groups = [];
  const safeJunk = junk.filter((j) => j.safe && j.bytes > 0);
  if (safeJunk.length) groups.push({ key: "clean", title: "Clean junk files", desc: "Only items that rebuild themselves.", on: true,
    rows: safeJunk.map((j) => ({ id: `clean:${j.id}`, label: j.label, extra: fmtMB(j.bytes), admin: j.admin })), size: safeJunk.reduce((a, j) => a + j.bytes, 0), blockers: safeJunk.flatMap((j) => j.blocked || []) });
  const rec = tw.filter((i) => sel(i) && i.recommended && i.category !== "Debloat" && i.category !== "Cleanup");
  if (rec.length) groups.push({ key: "tweaks", title: "Recommended tweaks", desc: "The ones Boostora marks as recommended for this PC.", on: true, rows: rec.map((i) => ({ id: i.id, label: i.title, admin: i.admin, reboot: i.reboot })) });
  const used = new Set(rec.map((i) => i.id));
  const extra = [...new Set([...latIds(), ...netIds()])].map((id) => byId.get(id)).filter((i) => i && sel(i) && !used.has(i.id));
  if (extra.length) groups.push({ key: "latnet", title: "Extra latency and network tweaks", desc: "Lower input delay and ping. Off by default: tick it if you play competitive games.", on: false, rows: extra.map((i) => ({ id: i.id, label: i.title, admin: i.admin, reboot: i.reboot })) });
  const appRows = [];
  for (const b of APP_BUNDLES) for (const e of appEntries(b, tuner)) if (!e.on && !appRows.some((r) => r.id === e.id)) appRows.push({ id: e.id, label: `${b.title}: ${e.label}`, admin: e.admin, reboot: e.reboot });
  if (appRows.length) groups.push({ key: "apps", title: "Optimize installed apps", desc: "GPU choice, overlays, hardware acceleration and CPU priority for the apps found here.", on: true, rows: appRows });
  const deb = tw.filter((i) => sel(i) && i.recommended && i.category === "Debloat");
  if (deb.length) groups.push({ key: "debloat", title: "Privacy and debloat", desc: "Telemetry, ads and suggestions. Off by default: it changes Windows behaviour more.", on: false, rows: deb.map((i) => ({ id: i.id, label: i.title, admin: i.admin, reboot: i.reboot })) });
  return groups;
}

function optModal(show) {
  const m = document.getElementById("modal-opt");
  if (!m) return null;
  if (show) { modalReturn = document.activeElement; m.hidden = false; document.body.classList.add("modal-open"); }
  else if (!m.hidden && !optBusy) { m.hidden = true; document.body.classList.remove("modal-open"); modalReturn?.focus?.(); }
  return m;
}

async function openOptimize() {
  if (optBusy) { optModal(true); return; }
  const body = document.getElementById("opt-body");
  if (!optModal(true)) return;
  body.replaceChildren(mkEl("p", "note", t("Scanning your PC…")));
  let groups;
  try { groups = await optBuildPlan(); } catch (e) { body.replaceChildren(mkEl("p", "note", t("Error: {0}", e))); return; }
  if (!groups.length) { body.replaceChildren(mkEl("p", "note", t("Everything is already optimized. Nothing to do.")), optCloseRow()); return; }
  const auto = localStorage.getItem(OPT_AUTO) === "1";
  if (auto) { optRun(groups.filter((g) => g.on), true, false); return; }
  optReview(groups);
}

function optCloseRow() {
  const row = mkEl("div", "btn-row"); row.style.marginTop = "14px";
  const c = mkEl("button", "btn", t("Close")); c.type = "button"; c.addEventListener("click", () => optModal(false));
  row.appendChild(c); return row;
}

function optReview(groups) {
  const body = document.getElementById("opt-body");
  const chosen = new Map(groups.map((g) => [g.key, g.on]));
  const wrap = mkEl("div", "opt-groups");
  const foot = mkEl("div", "opt-foot");
  const info = mkEl("p", "note");
  const rp = mkEl("label", "opt-check"); const rpc = mkEl("input"); rpc.type = "checkbox"; rpc.checked = true;
  rp.append(rpc, mkEl("span", "", t("Create a restore point first (Windows allows one every 24 hours)")));
  const blockers = groups.find((g) => g.key === "clean")?.blockers || [];
  const cl = mkEl("label", "opt-check"); const clc = mkEl("input"); clc.type = "checkbox"; clc.checked = true;
  cl.append(clc, mkEl("span", "", t("Close the open programs that lock cache ({0}) so it can be cleaned", blockedNames(blockers))));
  cl.hidden = !blockers.length;
  const au = mkEl("label", "opt-check"); const auc = mkEl("input"); auc.type = "checkbox"; auc.checked = false;
  au.append(auc, mkEl("span", "", t("Next time, do this automatically without asking")));
  const go = mkEl("button", "btn primary", ""); go.type = "button";
  const cancel = mkEl("button", "btn", t("Cancel")); cancel.type = "button"; cancel.addEventListener("click", () => optModal(false));
  const picked = () => groups.filter((g) => chosen.get(g.key));
  const paint = () => {
    const rows = picked().flatMap((g) => g.rows);
    const admin = rows.filter((r) => r.admin).length, reboot = rows.filter((r) => r.reboot).length;
    info.textContent = `${t("{0} changes", rows.length)}` + (admin ? ` · ${t("{0} need administrator permission (one UAC prompt).", admin)}` : "") + (reboot ? ` · ${t("{0} need a restart.", reboot)}` : "");
    go.textContent = t("Optimize now ({0})", rows.length); go.disabled = !rows.length;
  };
  for (const g of groups) {
    const box = mkEl("details", "opt-group");
    const sum = mkEl("summary");
    const cb = mkEl("input"); cb.type = "checkbox"; cb.checked = g.on; cb.setAttribute("aria-label", t(g.title));
    cb.addEventListener("click", (e) => e.stopPropagation());
    cb.addEventListener("change", () => { chosen.set(g.key, cb.checked); paint(); });
    const txt = mkEl("span", "opt-gt"); txt.append(mkEl("strong", "", `${t(g.title)} · ${g.rows.length}${g.size ? " · " + fmtMB(g.size) : ""}`), mkEl("em", "", t(g.desc)));
    sum.append(cb, txt); box.appendChild(sum);
    const ul = mkEl("ul", "ao-list");
    for (const r of g.rows) { const li = mkEl("li"); li.append(mkEl("span", "ao-dot"), mkEl("span", "", t(r.label))); if (r.extra) li.appendChild(mkEl("em", "", r.extra)); if (r.admin) li.appendChild(mkEl("em", "", "UAC")); ul.appendChild(li); }
    box.appendChild(ul);
    wrap.appendChild(box);
  }
  go.addEventListener("click", () => {
    try { localStorage.setItem(OPT_AUTO, auc.checked ? "1" : "0"); } catch { /* ignore */ }
    optRun(picked(), rpc.checked, clc.checked && !cl.hidden);
  });
  const row = mkEl("div", "btn-row"); row.append(go, cancel);
  foot.append(info, rp, cl, au, row);
  body.replaceChildren(mkEl("p", "note", t("Here is what Boostora will do. Open a group to see every change. Everything except cleaning can be undone.")), wrap, foot);
  paint();
}

async function optRun(groups, restorePoint, closeApps = false) {
  const body = document.getElementById("opt-body");
  const ids = groups.flatMap((g) => g.rows.map((r) => r.id));
  if (!ids.length) { optModal(false); return; }
  optBusy = true;
  body.replaceChildren(mkEl("p", "note", t("Applying… Windows may ask for administrator permission.")));
  const blockers = groups.find((g) => g.key === "clean")?.blockers || [];
  if (closeApps && blockers.length) await invoke("close_programs", { images: blockers.flatMap((b) => b.images) }).catch(() => []);
  let res = [];
  try { res = await runTw({ action: "apply", ids: restorePoint ? ["restore_point", ...ids] : ids, confirmed: true }); }
  catch (e) { res = [{ id: "-", ok: false, message: String(e) }]; }
  optBusy = false;
  const mine = res.filter((r) => r.id !== "restore_point");
  const okIds = mine.filter((r) => r.ok).map((r) => r.id);
  const bad = mine.filter((r) => !r.ok);
  const undoable = okIds.filter((id) => !id.startsWith("clean:"));
  try { localStorage.setItem(OPT_LAST, JSON.stringify({ ids: undoable, at: Date.now() })); } catch { /* ignore */ }
  const reboot = twItems.filter((i) => okIds.includes(i.id) && i.reboot).length;
  const freed = freedMB(mine.filter((r) => r.id.startsWith("clean:")));
  const frag = document.createDocumentFragment();
  frag.appendChild(mkEl("h3", "", bad.length ? t("{0} of {1} changes applied", okIds.length, mine.length) : t("Done: {0} changes applied", okIds.length)));
  if (restorePoint) { const rp = res.find((r) => r.id === "restore_point"); if (rp) frag.appendChild(mkEl("p", "note", t(rp.message))); }
  if (groups.some((g) => g.key === "clean")) frag.appendChild(mkEl("p", "note", freed > 0 ? t("Freed {0}", freed.toFixed(1) + " MB") : t("Nothing could be freed: the files are in use.")));
  if (groups.some((g) => g.key === "clean") && blockers.length && !closeApps) frag.appendChild(mkEl("p", "note", t("Skipped because they were open: {0}", blockedNames(blockers))));
  if (reboot) frag.appendChild(mkEl("p", "note", t("{0} need a restart.", reboot)));
  if (bad.length) { const ul = mkEl("ul", "ao-list"); for (const b of bad.slice(0, 8)) ul.appendChild(mkEl("li", "", `${b.id}: ${t(b.message)}`)); frag.appendChild(ul); }
  if (localStorage.getItem(OPT_AUTO) === "1") {
    const off = mkEl("button", "btn sm ghost", t("Turn off automatic mode")); off.type = "button";
    off.addEventListener("click", () => { try { localStorage.setItem(OPT_AUTO, "0"); } catch { /* ignore */ } off.remove(); showToast(t("Saved.")); });
    frag.appendChild(off);
  }
  const row = mkEl("div", "btn-row"); row.style.marginTop = "14px";
  if (undoable.length) {
    const u = mkEl("button", "btn danger", t("Undo everything ({0})", undoable.length)); u.type = "button";
    u.addEventListener("click", async () => {
      u.disabled = true;
      const r = await twRunQuiet("revert", undoable);
      showToast(r ? t("Undone.") : t("Some changes could not be undone."));
      await refreshTweaks(); renderApps();
      optModal(false);
    });
    row.appendChild(u);
  }
  const c = mkEl("button", "btn", t("Close")); c.type = "button"; c.addEventListener("click", () => optModal(false));
  row.appendChild(c); frag.appendChild(row);
  body.replaceChildren(frag);
  await refreshTweaks();
  renderApps();
}

// ───────────── Sidebar status: what is left to do, without opening each page ─────────────
const navState = { clean: null, apps: null };

function navBadge(id, text, cls, title) {
  const el = document.getElementById(id);
  if (!el) return;
  if (text == null) { el.hidden = true; return; }
  el.hidden = false; el.textContent = text; el.className = "sb-badge" + (cls ? " " + cls : ""); el.title = title || "";
}

function renderNavStatus() {
  if (twItems.length) {
    const todo = twItems.filter((i) => i.recommended && twUsable(i) && i.state !== "on" && i.category !== "Debloat" && i.category !== "Cleanup").length;
    navBadge("nav-tweaks", todo ? String(todo) : "✓", todo ? "todo" : "ok", todo ? t("{0} recommended tweaks still off", todo) : t("All recommended tweaks are on"));
    const usable = twItems.filter((i) => twUsable(i) && i.category !== "Risky" && i.category !== "Cleanup");
    const on = usable.filter((i) => i.state === "on").length;
    const btn = document.querySelector('.sb-item[data-tab="tweaks"]');
    if (btn) {
      let p = btn.querySelector(".sb-prog");
      if (!p) { p = mkEl("i", "sb-prog"); btn.appendChild(p); }
      p.style.setProperty("--p", usable.length ? `${Math.round((on * 100) / usable.length)}%` : "0%");
    }
  }
  if (navState.clean != null) navBadge("nav-cleanup", navState.clean >= 50 * 1048576 ? fmtMB(navState.clean) : "✓", navState.clean >= 50 * 1048576 ? "todo" : "ok", t("{0} can be cleaned", fmtMB(navState.clean)));
  if (navState.apps != null) navBadge("nav-apps", navState.apps ? String(navState.apps) : "✓", navState.apps ? "todo" : "ok", t("{0} app tweaks can be applied", navState.apps));
  let last = null;
  try { last = JSON.parse(localStorage.getItem(NET_KEY) || "null"); } catch { /* ignore */ }
  if (last?.avg != null) navBadge("nav-latency", `${Math.round(last.avg)} ms`, "", t("Last connection test: {0} ms", last.avg.toFixed(1)));
}

// Fills the badges a moment after start, without opening any page.
async function navRefresh() {
  try {
    await refreshTweaks();
    const [junk, tuner] = await Promise.all([invoke("scan_junk").catch(() => []), invoke("list_tuner_apps").catch(() => [])]);
    navState.clean = junk.filter((i) => i.safe).reduce((a, i) => a + i.bytes, 0);
    navState.apps = APP_BUNDLES.flatMap((b) => appEntries(b, tuner)).filter((e) => !e.on).length;
    renderNavStatus();
  } catch { /* badges stay hidden */ }
}

function initTweakTools() {
  document.getElementById("tm-run")?.addEventListener("click", (e) => runTimerTest(e.currentTarget));
  document.getElementById("dns-run")?.addEventListener("click", (e) => runDnsTest(e.currentTarget));
  document.getElementById("cl-scan")?.addEventListener("click", (e) => runCleanScan(e.currentTarget));
  document.getElementById("sb-optimize")?.addEventListener("click", openOptimize);
  setTimeout(navRefresh, 1500);
  document.getElementById("net-run")?.addEventListener("click", (e) => runNetProbe(e.currentTarget));
  document.getElementById("btn-optimize-all")?.addEventListener("click", openOptimize);
  document.getElementById("tw-optimize-all")?.addEventListener("click", openOptimize);
  document.querySelectorAll("[data-opt-close]").forEach((el) => el.addEventListener("click", () => optModal(false)));
  window.addEventListener("keydown", (e) => { if (e.key === "Escape") optModal(false); });
  document.getElementById("lat-all")?.addEventListener("click", () => {
    const ids = [...new Set([...pickedIds("lat-picker"), ...pickedIds("net-picker")])];
    twBatch(t("Latency & network"), ids);
  });
  document.querySelector('.sb-item[data-tab="latency"]')?.addEventListener("click", () => { refreshTweaks(); });
  document.getElementById("db-scan")?.addEventListener("click", (e) => runBloatScan(e.currentTarget));
  document.querySelector('.sb-item[data-tab="tweaks"]')?.addEventListener("click", () => { renderBios(); });
  document.querySelector('.sb-item[data-tab="cleanup"]')?.addEventListener("click", () => { renderAutoClean(); refreshTweaks(); const b = document.getElementById("cl-scan"); if (b && Date.now() - clLastScan > 60000) runCleanScan(b); });
  document.querySelector('.sb-item[data-tab="apps"]')?.addEventListener("click", () => { renderApps(); refreshStartup(); });
}

// ───────────── Presets de perfil ─────────────
const PRESETS = {
  balanced:    { cores: 4, timer: 1.0, priority: "above_normal", fso: false, notif: false, lowerBg: false, streaming: false, desc: "Everyday gaming: a fair share of cores, 1 ms timer, normal background behaviour." },
  competitive: { cores: 6, timer: 0.5, priority: "high",         fso: true,  notif: true,  lowerBg: true,  streaming: false, desc: "Lowest latency: 0.5 ms timer, high priority, exclusive fullscreen, silenced notifications, background apps lowered." },
  extreme:     { cores: 8, timer: 0.5, priority: "high",         fso: true,  notif: true,  lowerBg: true,  streaming: false, desc: "Reserves the most cores for the game. Background apps can feel slower while you play." },
  streaming:   { cores: 4, timer: 1.0, priority: "above_normal", fso: false, notif: true,  lowerBg: false, streaming: true,  desc: "Keeps OBS and similar apps out of the background list so your stream stays smooth, and silences notifications." },
};
let pendingBgPatch = null;
const STREAM_APPS = ["obs64.exe", "obs32.exe", "streamlabs obs.exe", "streamlabs desktop.exe", "xsplit.core.exe"];

function bgPresetPatch(bg) {
  if (!pendingBgPatch) return {};
  const out = { lower_background_priority: pendingBgPatch.lowerBg };
  const list = bg.target_processes || [];
  out.target_processes = pendingBgPatch.streaming ? list.filter((x) => !STREAM_APPS.includes(String(x).toLowerCase())) : list;
  pendingBgPatch = null;
  return out;
}

function showPresetDesc() {
  const k = document.getElementById("field-preset")?.value;
  const d = document.getElementById("preset-desc");
  if (d && PRESETS[k]) d.textContent = t(PRESETS[k].desc);
}

function applyPreset() {
  const k = document.getElementById("field-preset").value, p = PRESETS[k];
  if (!p) return;
  const set = (id, fn) => { const e = document.getElementById(id); if (e) { fn(e); e.dispatchEvent(new Event("input", { bubbles: true })); e.dispatchEvent(new Event("change", { bubbles: true })); } };
  set("field-cores", (e) => { e.value = Math.min(p.cores, Number(e.max) || p.cores); });
  set("field-timer-ms", (e) => { e.value = p.timer; });
  set("field-priority", (e) => { e.value = p.priority; });
  for (const id of ["chk-isolation", "chk-throttle", "chk-timer", "chk-power", "chk-gpu-pref", "chk-bg-isolate", "chk-bg-dynamic"]) set(id, (e) => { e.checked = true; });
  set("chk-fso", (e) => { e.checked = p.fso; });
  set("chk-notif", (e) => { e.checked = p.notif; });
  pendingBgPatch = { lowerBg: p.lowerBg, streaming: p.streaming };
  showToast(t("Preset applied. Press Save to keep it."));
}

// ───────────── Gargalo da última sessão ─────────────
const BN_TEXT = {
  gpu: ["GPU-bound: your graphics card was the limit", "Lower the resolution or graphics settings, or turn on upscaling (DLSS or FSR). More CPU tweaks will not add FPS here."],
  cpu_single: ["CPU-bound (one core): a single CPU core was maxed out", "This is usually the game's main thread. A faster CPU, or lower CPU-heavy settings such as view distance, crowds and physics, helps. Core isolation helps keep that core free."],
  cpu_all: ["CPU-bound: the whole CPU was busy", "Close background apps and lower CPU-heavy settings."],
  ram: ["Memory pressure: RAM was almost full", "Close other apps, free RAM before playing, or add more RAM."],
  vram: ["VRAM full: your video memory was almost full", "Lower texture quality or resolution."],
  none: ["No hardware limit found", "Neither the CPU nor the GPU was saturated. The game was probably limited by a frame cap, V-Sync, the engine or the network."],
  short: ["Session too short to judge", "Play for at least a minute with Boostora running."],
};

const SVGNS = "http://www.w3.org/2000/svg";
function svg(tag, attrs = {}) { const e = document.createElementNS(SVGNS, tag); for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v); return e; }

function barEl(v, max, good) {
  const b = mkEl("div", "bar" + (good ? " good" : ""));
  const i = mkEl("i"); i.style.width = `${Math.max(2, Math.min(100, (v / (max || 1)) * 100))}%`;
  b.appendChild(i); return b;
}

/** Anel de percentagem (0-100). */
function ringSvg(pct) {
  const r = 34, c = 2 * Math.PI * r;
  const s = svg("svg", { viewBox: "0 0 84 84", width: 84, height: 84 });
  s.appendChild(svg("circle", { cx: 42, cy: 42, r, class: "bg", fill: "none", "stroke-width": 8 }));
  const fg = svg("circle", { cx: 42, cy: 42, r, class: "fg", fill: "none", "stroke-width": 8, "stroke-linecap": "round", "stroke-dasharray": c, "stroke-dashoffset": c * (1 - pct / 100), transform: "rotate(-90 42 42)" });
  s.appendChild(fg);
  const tx = svg("text", { x: 42, y: 48, "text-anchor": "middle" }); tx.textContent = `${Math.round(pct)}%`; s.appendChild(tx);
  return s;
}

/** Gráfico de linhas 0-100 % com várias séries. series: [{cpu,core,gpu,vram,ram}], defs: [[chave, nome, cor]]. */
function lineChart(series, defs, durationS) {
  const W = 600, H = 150, L = 28, B = 16, n = series.length;
  const wrap = mkEl("div");
  const s = svg("svg", { viewBox: `0 0 ${W} ${H}`, class: "chart", role: "img", "aria-label": t("Resource load during the game") });
  for (const g of [0, 50, 100]) {
    const y = H - B - (g / 100) * (H - B - 6);
    s.appendChild(svg("line", { x1: L, x2: W, y1: y, y2: y, class: "grid" }));
    const tx = svg("text", { x: 2, y: y + 3, class: "lbl" }); tx.textContent = `${g}%`; s.appendChild(tx);
  }
  const m = Math.floor((durationS || 0) / 60);
  const tl = svg("text", { x: L, y: H - 3, class: "lbl" }); tl.textContent = "0:00"; s.appendChild(tl);
  const tr = svg("text", { x: W - 34, y: H - 3, class: "lbl" }); tr.textContent = `${m}:${String((durationS || 0) % 60).padStart(2, "0")}`; s.appendChild(tr);
  const legend = mkEl("div", "chart-legend");
  for (const [key, name, color] of defs) {
    const pts = series.map((p, i) => [p[key], i]).filter(([v]) => v != null);
    if (pts.length < 2) continue;
    const d = pts.map(([v, i], k) => `${k ? "L" : "M"}${(L + (i / (n - 1)) * (W - L)).toFixed(1)},${(H - B - (Math.min(100, v) / 100) * (H - B - 6)).toFixed(1)}`).join(" ");
    s.appendChild(svg("path", { d, stroke: color }));
    const li = mkEl("span"); const dot = mkEl("i"); dot.style.background = color; li.append(dot, name); legend.appendChild(li);
  }
  wrap.append(s, legend);
  return wrap;
}

function renderScore() {
  const box = document.getElementById("tw-ring");
  if (!box) return;
  const app = twItems.filter((i) => TW_CATS.includes(i.category) && !i.skip_reason && i.state !== "unsupported" && i.state !== "action");
  const on = app.filter((i) => i.state === "on").length;
  const pct = app.length ? (on / app.length) * 100 : 0;
  box.innerHTML = ""; box.appendChild(ringSvg(pct));
  document.getElementById("tw-score-txt").textContent = t("{0} of {1} tweaks for your PC are on.", on, app.length);
}

async function renderNvidia() {
  const out = document.getElementById("nv-out"); if (!out) return;
  let st; try { st = await invoke("nvidia_status"); } catch (e) { out.textContent = String(e); return; }
  out.innerHTML = "";
  if (!st.available) { out.appendChild(mkEl("p", "note", `${t("Not available on this PC")}: ${t(st.reason)}`)); return; }
  document.getElementById("nv-sum").textContent = `${st.gpu} · ${t("Settings of the NVIDIA Control Panel, applied to every game. No administrator needed.")}`;
  for (const i of st.items) {
    const row = mkEl("div", "tw-su");
    const main = mkEl("div"); main.style.flex = "1";
    main.append(mkEl("strong", "", t(i.title)), mkEl("p", "note", t(i.desc)));
    row.append(main, mkEl("span", "tw-tag" + (i.on ? " on" : ""), i.on ? t("On") : t("Driver default")));
    out.appendChild(row);
  }
  const row = mkEl("div", "btn-row"); row.style.marginTop = "10px";
  const act = (label, cls, cmd) => { const b = mkEl("button", `btn sm ${cls}`, label); b.addEventListener("click", async () => { b.disabled = true; try { await invoke(cmd); showToast(t("Saved.")); } catch (e) { showToast(t("Error: {0}", e)); } renderNvidia(); }); return b; };
  if (!st.items.every((i) => i.on)) row.appendChild(act(t("Apply"), "primary", "nvidia_apply"));
  if (st.has_backup) row.appendChild(act(t("Restore my original settings"), "", "nvidia_revert"));
  out.appendChild(row);
}

async function renderPowerPlan() {
  const out = document.getElementById("pp-out"); if (!out) return;
  let st; try { st = await invoke("powerplan_status"); } catch (e) { out.textContent = String(e); return; }
  out.innerHTML = "";
  out.appendChild(mkEl("p", "note", `${t("Active plan")}: ${st.active_name || "?"}`));
  const act = (label, cls, cmd) => { const b = mkEl("button", `btn sm ${cls}`, label); b.addEventListener("click", async () => { b.disabled = true; try { await invoke(cmd); showToast(t("Saved.")); } catch (e) { showToast(t("Error: {0}", e)); } renderPowerPlan(); }); return b; };
  const row = mkEl("div", "btn-row");
  if (!st.active) row.appendChild(act(t("Create and activate"), "primary", "powerplan_create"));
  if (st.exists) row.appendChild(act(t("Go back to my previous plan"), "", "powerplan_remove"));
  out.appendChild(row);
}

async function renderObs() {
  const out = document.getElementById("obs-out"); if (!out) return;
  let r; try { r = await invoke("obs_scan"); } catch (e) { out.textContent = String(e); return; }
  out.innerHTML = "";
  if (!r.installed) { out.appendChild(mkEl("p", "note", t("OBS Studio was not found on this PC."))); return; }
  if (r.running) out.appendChild(mkEl("p", "note", t("OBS is open. Close it to change its settings.")));
  for (const p of r.profiles) {
    const card = mkEl("div", "obs-card");
    const head = mkEl("div", "tw-su"); head.style.border = "0";
    head.append(mkEl("strong", "", p.name), mkEl("code", "", `${p.mode} · ${p.encoder || "?"}${p.bitrate_kbps ? ` · ${p.bitrate_kbps} kbps` : ""}`),
      mkEl("span", "tw-tag" + (p.tuned ? " on" : ""), p.tuned ? t("Tuned") : p.hardware ? t("Hardware encoder") : t("CPU encoder")));
    card.appendChild(head);
    for (const a of p.advice) card.appendChild(mkEl("p", "note", t(a)));
    const row = mkEl("div", "btn-row");
    const act = (label, cls, cmd) => { const b = mkEl("button", `btn sm ${cls}`, label); b.disabled = r.running; b.addEventListener("click", async () => { b.disabled = true; try { await invoke(cmd, { profile: p.name }); showToast(t("Saved.")); } catch (e) { showToast(t("Error: {0}", e)); } renderObs(); }); return b; };
    if (r.nvidia && !p.tuned) row.appendChild(act(t("Optimise for gaming"), "primary", "obs_apply"));
    if (p.backup) row.appendChild(act(t("Restore my original settings"), "", "obs_revert"));
    card.appendChild(row);
    out.appendChild(card);
  }
}

async function renderBottleneck() {
  const out = document.getElementById("bn-out");
  if (!out) return;
  let r = null;
  try { r = await invoke("get_bottleneck"); } catch {}
  if (!r) return;
  const [head, tip] = BN_TEXT[r.verdict] || BN_TEXT.none;
  out.innerHTML = "";
  const m = Math.floor(r.duration_s / 60), s = r.duration_s % 60;
  out.appendChild(mkEl("p", "", `${r.game} · ${m}:${String(s).padStart(2, "0")} · ${t("{0} samples", r.samples)}`));
  out.appendChild(mkEl("h3", "", t(head)));
  out.appendChild(mkEl("p", "note", t(tip)));
  const row = mkEl("div", "tw-tags");
  const pct = (v) => (v == null ? "–" : `${Math.round(v)}%`);
  for (const [k, v] of [
    [t("CPU average"), pct(r.cpu_avg)], [t("CPU busiest core (p90)"), pct(r.core_p90)],
    [t("GPU average"), pct(r.gpu_avg)], [t("GPU (p90)"), pct(r.gpu_p90)],
    [t("VRAM (p90)"), pct(r.vram_p90_pct)], [t("RAM (p90)"), pct(r.ram_p90)],
  ]) row.appendChild(mkEl("span", "tw-tag", `${k}: ${v}`));
  out.appendChild(row);
  if (r.series && r.series.length > 3) {
    out.appendChild(lineChart(r.series, [
      ["cpu", t("CPU"), "#6366f1"], ["core", t("Busiest CPU core"), "#a855f7"], ["gpu", t("GPU"), "#10b981"], ["vram", t("VRAM"), "#f59e0b"], ["ram", t("RAM"), "#38bdf8"],
    ], r.duration_s));
  }
}

function initTweaks() {
  document.querySelector('.sb-item[data-tab="tweaks"]')?.addEventListener("click", () => { renderNvidia(); renderPowerPlan(); });
  document.querySelector('.sb-item[data-tab="apps"]')?.addEventListener("click", () => { renderObs(); refreshTweaks(); });
  document.getElementById("db-apply-rec")?.addEventListener("click", () => {
    twBatch(t("Debloat"), twItems.filter((i) => i.category === "Debloat" && i.recommended).map((i) => i.id));
  });
  document.querySelector('.sb-item[data-tab="tweaks"]')?.addEventListener("click", refreshTweaks);
  document.getElementById("tw-apply-rec")?.addEventListener("click", () => {
    twBatch(t("Recommended"), twItems.filter((i) => i.recommended && i.category !== "Debloat").map((i) => i.id));
  });
  document.getElementById("tw-restore-all")?.addEventListener("click", (e) => {
    const ids = twItems.filter((i) => i.has_backup).map((i) => i.id);
    if (ids.length) twUndoIds(t("Restore everything"), ids); else showToast(t("Nothing to undo."));
  });
}

// ───────────────────────────── Modos de utilização ─────────────────────────────
const MODE_SETS = {
  base: ["game_mode", "game_dvr", "mmcss_games", "power_cpu", "power_hw", "task_offload", "power_throttling", "keyboard_fast", "mouse_accel", "ads_off", "delivery_off", "edge_bg_off"],
};
const MODES = [
  { id: "gamer", color: "#38bdf8", name: "Gamer", desc: "Smooth, stable games with a clean background. The best choice for most people.",
    ico: "M6 12h4M8 10v4M15 11h.01M18 13h.01M17.3 5H6.7a4 4 0 0 0-3.9 3.1l-1.5 6.5a2.5 2.5 0 0 0 4.4 2.1L7 15h10l2.4 1.7a2.5 2.5 0 0 0 4.4-2.1l-1.5-6.5A4 4 0 0 0 17.3 5z",
    ids: [...MODE_SETS.base, "vrr_windowed", "background_apps", "startup_delay", "web_search_off"], plan: "boostora", nvidia: "on" },
  { id: "competitive", color: "#f43f5e", name: "Competitive", desc: "Lowest latency for shooters and esports. Applies the gamer set plus network and timer tweaks.",
    ico: "M12 2v4M12 18v4M2 12h4M18 12h4M12 12m-3 0a3 3 0 1 0 6 0a3 3 0 1 0 -6 0M12 12m-8 0a8 8 0 1 0 16 0a8 8 0 1 0 -16 0",
    ids: [...MODE_SETS.base, "vrr_windowed", "background_apps", "startup_delay", "nagle_off", "nic_power_off", "nic_ethernet_latency", "nic_wifi_perf", "global_timer", "mpo_off", "sysmain_off", "prefetch_off", "telemetry_off", "services_trim", "fast_startup_off", "widgets_off", "copilot_off"], plan: "boostora", nvidia: "on" },
  { id: "streamer", color: "#a855f7", name: "Streamer", desc: "Play and record or stream at the same time. Keeps background apps alive and eases the load on the GPU encoder.",
    ico: "M23 7l-7 5 7 5V7zM1 5h15v14H1z",
    ids: ["game_mode", "game_dvr", "mmcss_games", "power_cpu", "power_hw", "task_offload", "keyboard_fast", "ads_off", "delivery_off", "edge_bg_off"], plan: "boostora", nvidia: "on" },
  { id: "work", color: "#10b981", name: "Work", desc: "Quiet and responsive for office, study and browsing. No gaming-only changes.",
    ico: "M3 7h18v13H3zM8 7V4h8v3",
    ids: ["ads_off", "web_search_off", "delivery_off", "edge_bg_off", "startup_delay", "keyboard_fast", "activity_off"], plan: "user", nvidia: "off" },
  { id: "quiet", color: "#f59e0b", name: "Battery & quiet", desc: "Cooler and longer on battery. Undoes the performance-first settings and trims background work.",
    ico: "M2 8h16v8H2zM22 11v2M6 11v2",
    ids: ["background_apps", "ui_effects", "edge_bg_off", "widgets_off", "ads_off", "startup_delay"], plan: "user", nvidia: "off" },
];
let modeBusy = false;
let modalReturn = null;
async function openModes() {
  const m = document.getElementById("modal-modes"); if (!m) return;
  modalReturn = document.activeElement; m.hidden = false; document.body.classList.add("modal-open");
  document.getElementById("mode-detail").hidden = true;
  await renderModes(); renderAutoMode(); renderShare();
  (m.querySelector('.mode-card[aria-checked="true"]') || m.querySelector(".mode-card"))?.focus();
}
function closeModes() {
  if (modeBusy) return;
  const m = document.getElementById("modal-modes"); if (!m) return;
  m.hidden = true; document.body.classList.remove("modal-open"); modalReturn?.focus?.();
}
const curMode = () => localStorage.getItem("boostora_mode") || "";

async function modeItems() {
  try { twItems = await invoke("list_tweaks"); } catch { /* mantém */ }
  return twItems;
}

function modePlan(m, items) {
  const have = new Map(items.map((i) => [i.id, i]));
  const ids = m.ids.filter((id) => have.has(id));
  const apply = ids.filter((id) => { const i = have.get(id); return !i.skip_reason && i.state !== "on" && i.state !== "unsupported"; });
  const skipped = ids.filter((id) => have.get(id).skip_reason);
  const already = ids.filter((id) => have.get(id).state === "on");
  const admin = apply.some((id) => have.get(id).admin);
  const reboot = apply.some((id) => have.get(id).reboot);
  return { ids, apply, skipped, already, admin, reboot };
}

async function renderModes() {
  const grid = document.getElementById("mode-grid"); if (!grid) return;
  const items = await modeItems();
  const sel = curMode();
  grid.innerHTML = "";
  MODES.forEach((m, idx) => {
    const b = mkEl("button", "mode-card"); b.type = "button"; b.setAttribute("role", "radio");
    b.setAttribute("aria-checked", String(sel === m.id)); b.style.setProperty("--mc", m.color); b.style.setProperty("--i", idx);
    const ico = svg("svg", { viewBox: "0 0 24 24", width: 22, height: 22 }); ico.appendChild(svg("path", { d: m.ico }));
    const w = mkEl("div", "mode-ico"); w.appendChild(ico);
    b.append(w, mkEl("h3", "", t(m.name)), mkEl("p", "", t(m.desc)));
    if (sel === m.id) b.appendChild(mkEl("span", "mode-on", t("Active")));
    b.addEventListener("click", () => showModeDetail(m, items));
    grid.appendChild(b);
  });
  const off = document.getElementById("mode-off"); if (off) off.hidden = !sel;
  const badge = document.getElementById("nav-mode");
  if (badge) { const m = MODES.find((x) => x.id === sel); badge.hidden = !m; if (m) { badge.textContent = t(m.name); } }
}

function showModeDetail(m, items) {
  const box = document.getElementById("mode-detail"); box.hidden = false; box.style.setProperty("--mc", m.color);
  document.querySelectorAll(".mode-card").forEach((c, i) => c.setAttribute("aria-checked", String(MODES[i].id === m.id || (curMode() === MODES[i].id && false))));
  const p = modePlan(m, items);
  box.innerHTML = "";
  box.appendChild(mkEl("h2", "", t(m.name)));
  box.appendChild(mkEl("p", "note", t(m.desc)));
  const facts = mkEl("div", "mode-facts");
  const fact = (n, l) => { const f = mkEl("div", "mode-fact"); f.append(mkEl("b", "", String(n)), mkEl("span", "", l)); facts.appendChild(f); };
  fact(p.apply.length, t("tweaks to turn on"));
  fact(p.already.length, t("already on"));
  fact(p.skipped.length, t("skipped for your hardware"));
  fact(m.plan === "boostora" ? t("Boostora plan") : t("Your own plan"), t("power plan"));
  fact(m.nvidia === "on" ? t("Gaming profile") : t("Driver default"), t("NVIDIA driver"));
  box.appendChild(facts);
  const notes = [];
  if (p.admin) notes.push(t("Asks for administrator permission once."));
  if (p.reboot) notes.push(t("A restart is needed for some changes."));
  notes.push(t("Everything is saved first and can be undone from Tweaks or with Leave this mode."));
  box.appendChild(mkEl("p", "note", notes.join(" ")));
  const row = mkEl("div", "btn-row");
  const go = mkEl("button", "btn primary lg", curMode() === m.id ? t("Apply again") : t("Use {0} mode", t(m.name)));
  go.addEventListener("click", () => applyMode(m, go));
  row.appendChild(go); box.appendChild(row);
  const steps = mkEl("ul", "mode-steps"); steps.id = "mode-steps"; box.appendChild(steps);
  box.scrollIntoView({ behavior: "smooth", block: "nearest" });
}

async function applyMode(m, btn) {
  if (modeBusy) return; modeBusy = true; btn.disabled = true;
  const steps = document.getElementById("mode-steps") || document.createElement("ul"); steps.innerHTML = ""; // benchmark applies modes without the Modes panel open
  const step = (label) => { const li = mkEl("li", "run"); li.append(mkEl("i", "st"), mkEl("span", "", label)); steps.appendChild(li); return (ok, msg) => { li.className = ok ? "ok" : "bad"; if (msg) li.lastChild.textContent = `${label} · ${msg}`; }; };
  try {
    const items = await modeItems();
    const prev = MODES.find((x) => x.id === curMode());
    if (prev && prev.id !== m.id) {
      const leave = prev.ids.filter((id) => !m.ids.includes(id) && items.find((i) => i.id === id)?.has_backup);
      if (leave.length) {
        const d = step(t("Undoing the {0} mode extras", t(prev.name)));
        try { await runTw({ action: "revert", ids: leave }); d(true); } catch (e) { d(false, String(e)); }
      }
    }
    const p = modePlan(m, items);
    const d1 = step(t("Windows tweaks ({0})", p.apply.length));
    if (p.apply.length) {
      try { const res = await runTw({ action: "apply", ids: p.apply }); const bad = res.filter((r) => !r.ok); d1(!bad.length, bad.length ? t(bad[0].message) : `${res.length}/${res.length}`); }
      catch (e) { d1(false, String(e)); }
    } else d1(true, t("nothing to change"));
    const d2 = step(m.plan === "boostora" ? t("Boostora power plan") : t("Your own power plan"));
    try {
      const st = await invoke("powerplan_status");
      if (m.plan === "boostora" && !st.active) await invoke("powerplan_create");
      if (m.plan === "user" && st.exists) await invoke("powerplan_remove");
      d2(true);
    } catch (e) { d2(false, String(e)); }
    const d3 = step(t("NVIDIA driver profile"));
    try {
      const nv = await invoke("nvidia_status");
      if (!nv.available) d3(true, t("not available on this PC"));
      else if (m.nvidia === "on") { if (!nv.items.every((i) => i.on)) await invoke("nvidia_apply"); d3(true); }
      else { if (nv.has_backup) await invoke("nvidia_revert"); d3(true); }
    } catch (e) { d3(false, String(e)); }
    localStorage.setItem("boostora_mode", m.id);
    showToast(t("{0} mode is on.", t(m.name)));
    renderModes(); refreshTweaks(); renderModeChips(); refreshDashboard();
  } catch (e) { showToast(t("Error: {0}", e)); }
  modeBusy = false; btn.disabled = false;
}

async function leaveMode() {
  const items = await modeItems();
  const ids = items.filter((i) => i.has_backup).map((i) => i.id);
  try {
    if (ids.length) await runTw({ action: "revert", ids });
    const st = await invoke("powerplan_status"); if (st.exists) await invoke("powerplan_remove");
    const nv = await invoke("nvidia_status"); if (nv.available && nv.has_backup) await invoke("nvidia_revert");
    localStorage.removeItem("boostora_mode");
    showToast(t("Back to your original settings."));
  } catch (e) { showToast(t("Error: {0}", e)); }
  document.getElementById("mode-detail").hidden = true;
  renderModes(); renderModeChips(); refreshDashboard();
}

// ───────────────────────────── Automatic mode per game ─────────────────────────────
// When a game starts, switch to the mode chosen for it; when it closes, go back to what was active before.
// It never opens a Windows administrator prompt on its own: tweaks that need it are left alone.
const AUTO = { noAdmin: false, busy: false, game: "", prev: null, seen: null };
const autoCfg = () => { try { return JSON.parse(localStorage.getItem("boostora_auto") || "{}"); } catch { return {}; } };
const autoSave = (c) => localStorage.setItem("boostora_auto", JSON.stringify(c));
const autoKey = (s) => String(s.game_exe_path || s.game_name || "").split(/[\\/]/).pop().toLowerCase();

async function autoTick() {
  if (AUTO.busy || modeBusy || BENCH.running) return;
  const cfg = autoCfg(); if (!cfg.on) { if (AUTO.game) await autoEnd(); return; }
  let st; try { st = await invoke("get_status"); } catch { return; }
  const s = st.active_session;
  if (s) {
    const key = autoKey(s);
    if (key && key !== AUTO.game) {
      const seen = cfg.seen || {}; seen[key] = s.game_name; cfg.seen = seen; autoSave(cfg);
      if (AUTO.game) await autoEnd();
      const target = (cfg.games || {})[key] ?? cfg.def ?? "";
      AUTO.game = key;
      if (!target || target === "none") { AUTO.prev = { keep: true }; return; }
      const m = MODES.find((x) => x.id === target); if (!m) return;
      AUTO.prev = { mode: curMode() };
      if (curMode() === m.id) { AUTO.prev.keep = true; return; }
      AUTO.busy = true; AUTO.noAdmin = true;
      try { await applyMode(m, { disabled: false }); showToast(t("{0} mode switched on for {1}.", t(m.name), s.game_name)); }
      catch (e) { showToast(t("Error: {0}", e)); }
      AUTO.noAdmin = false; AUTO.busy = false;
    }
  } else if (AUTO.game) await autoEnd();
}
async function autoEnd() {
  const prev = AUTO.prev; AUTO.game = ""; AUTO.prev = null;
  if (!prev || prev.keep) return;
  AUTO.busy = true; AUTO.noAdmin = true;
  try {
    const m = MODES.find((x) => x.id === prev.mode);
    if (m) await applyMode(m, { disabled: false }); else await leaveMode();
    showToast(t("Game closed: back to your previous settings."));
  } catch (e) { showToast(t("Error: {0}", e)); }
  AUTO.noAdmin = false; AUTO.busy = false;
}

function renderAutoMode() {
  const box = document.getElementById("auto-box"); if (!box) return;
  const cfg = autoCfg();
  box.replaceChildren();
  const row = mkEl("label", "bn-check");
  const cb = document.createElement("input"); cb.type = "checkbox"; cb.checked = !!cfg.on;
  row.append(cb, mkEl("span", "", t("Switch mode automatically when a game starts, and go back when it closes. It never asks for Administrator on its own.")));
  box.appendChild(row);
  const opts = (sel) => { const f = document.createDocumentFragment();
    [["", t("Don't change anything")], ...MODES.map((m) => [m.id, t(m.name)])].forEach(([v, l]) => { const o = document.createElement("option"); o.value = v; o.textContent = l; if ((sel || "") === v) o.selected = true; f.appendChild(o); }); return f; };
  const mk = (label, sel, on) => { const l = mkEl("label", "field"); const e = document.createElement("select"); e.className = "input"; e.setAttribute("aria-label", label); e.appendChild(opts(sel)); e.addEventListener("change", () => on(e.value)); l.append(mkEl("span", "", label), e); return l; };
  const list = mkEl("div", "bn-form");
  list.appendChild(mk(t("Any other game"), cfg.def, (v) => { const c = autoCfg(); c.def = v; autoSave(c); }));
  Object.entries(cfg.seen || {}).forEach(([k, name]) => list.appendChild(mk(name, (cfg.games || {})[k] ?? cfg.def, (v) => { const c = autoCfg(); c.games = c.games || {}; c.games[k] = v || "none"; autoSave(c); })));
  list.hidden = !cfg.on; box.appendChild(list);
  cb.addEventListener("change", () => { const c = autoCfg(); c.on = cb.checked; autoSave(c); list.hidden = !cb.checked; if (!cb.checked) autoEnd(); });
}

// Backup and sharing: restore point, export to text, import from text (checked before anything is saved).
function validAuto(a) {
  const ids = new Set(MODES.map((m) => m.id)), out = { on: false, games: {}, seen: {} };
  if (!a || typeof a !== "object") return out;
  out.on = a.on === true;
  if (typeof a.def === "string" && ids.has(a.def)) out.def = a.def;
  for (const [k, v] of Object.entries(a.games || {})) if (/^[a-z0-9._ -]{1,64}$/.test(k) && (ids.has(v) || v === "none")) out.games[k] = v;
  for (const [k, v] of Object.entries(a.seen || {})) if (/^[a-z0-9._ -]{1,64}$/.test(k) && typeof v === "string") out.seen[k] = v.slice(0, 80);
  return out;
}
function renderShare() {
  const box = document.getElementById("share-box"); if (!box) return;
  box.replaceChildren();
  box.appendChild(mkEl("h3", "", t("Backup and sharing")));
  box.appendChild(mkEl("p", "note", t("A restore point lets Windows go back to how it was before. Export gives you one text with your game profiles and automatic modes; import checks every part before saving it.")));
  const row = mkEl("div", "btn-row");
  const ta = document.createElement("textarea"); ta.className = "input"; ta.rows = 5; ta.hidden = true; ta.spellcheck = false; ta.setAttribute("aria-label", t("Settings text"));
  const msg = mkEl("p", "note");
  const rp = mkEl("button", "btn", t("Create restore point"));
  rp.addEventListener("click", async () => {
    rp.disabled = true; msg.textContent = t("Creating the restore point…");
    try { const r = await runTw({ action: "apply", ids: ["restore_point"] }); msg.textContent = t(r[0]?.message || "Done."); } catch (e) { msg.textContent = t("Error: {0}", e); }
    rp.disabled = false;
  });
  const ex = mkEl("button", "btn", t("Export settings"));
  ex.addEventListener("click", async () => {
    try {
      ta.value = await invoke("export_settings", { ui: { auto: autoCfg() } }); ta.hidden = false; ta.select();
      try { await navigator.clipboard.writeText(ta.value); msg.textContent = t("Copied. Paste it in a file or send it to a friend."); } catch { msg.textContent = t("Select all and copy the text."); }
    } catch (e) { msg.textContent = t("Error: {0}", e); }
  });
  const im = mkEl("button", "btn", t("Import settings"));
  im.addEventListener("click", async () => {
    if (ta.hidden || !ta.value.trim()) { ta.hidden = false; ta.value = ""; ta.focus(); msg.textContent = t("Paste the settings text here, then press Import again."); return; }
    try {
      const r = await invoke("import_settings", { text: ta.value });
      if (r.ui && r.ui.auto) { autoSave(validAuto(r.ui.auto)); renderAutoMode(); }
      const bad = r.rejected.length ? " " + t("Refused: {0}", r.rejected.map((x) => `${x.what} (${x.reason})`).join("; ")) : "";
      msg.textContent = t("Imported {0} profile(s).", r.saved.length) + bad; ta.value = ""; ta.hidden = true; refreshProfiles();
    } catch (e) { msg.textContent = String(e); }
  });
  row.append(rp, ex, im);
  box.append(row, ta, msg);
}

// ───────────────────────────── Benchmark A/B ─────────────────────────────
// Same game, same scene: once with Boostora off, once with the chosen mode on. The result says
// "better / worse / no measurable difference" only when the gap is bigger than the run-to-run noise.
const BENCH = { open: false, running: false, cancel: false, wake: null, noAdmin: false };
const benchBody = () => document.getElementById("bench-body");
const benchSleep = (ms) => new Promise((r) => { const id = setTimeout(r, ms); BENCH.wake = () => { clearTimeout(id); r(); }; });
const benchSay = (text) => { try { window.__TAURI__.event.emit("bench-progress", text); } catch { /* sem overlay */ } };
const f1 = (n) => (Number.isFinite(n) ? n.toFixed(1) : "–");
const pctTxt = (n) => `${n > 0 ? "+" : ""}${n.toFixed(1)}%`;

async function openBench() {
  const m = document.getElementById("modal-bench"); if (!m) return;
  modalReturn = document.activeElement; m.hidden = false; document.body.classList.add("modal-open"); BENCH.open = true;
  if (!BENCH.running) await renderBenchConfig();
}
async function closeBench() {
  const m = document.getElementById("modal-bench"); if (!m) return;
  if (BENCH.running) {
    if (!(await askConfirm(t("Stop the benchmark? Your PC goes back to how it was."), { ok: t("Stop"), danger: true }))) return;
    BENCH.cancel = true; BENCH.wake?.();
    return;
  }
  m.hidden = true; BENCH.open = false; document.body.classList.remove("modal-open"); modalReturn?.focus?.();
}

async function benchSnapshot() {
  const items = await modeItems();
  const st = await invoke("powerplan_status").catch(() => ({}));
  const nv = await invoke("nvidia_status").catch(() => ({}));
  return { mode: curMode(), tw: items.filter((i) => i.state === "on" && i.has_backup).map((i) => i.id), plan: !!st.active, nv: !!(nv.available && nv.has_backup) };
}
async function benchRestore(s) {
  const dummy = { disabled: false };
  const m = MODES.find((x) => x.id === s.mode);
  if (m) await applyMode(m, dummy);
  else if (curMode()) await leaveMode(); // there was no mode before the test: undo the one the test switched on
  let items = await modeItems();
  if (!m) { // anything the test left behind that was not on before
    const extra = items.filter((i) => i.has_backup && !s.tw.includes(i.id)).map((i) => i.id);
    if (extra.length) { await runTw({ action: "revert", ids: extra }); items = await modeItems(); }
  }
  const need = s.tw.filter((id) => items.find((i) => i.id === id)?.state !== "on");
  if (need.length) await runTw({ action: "apply", ids: need });
  const st = await invoke("powerplan_status").catch(() => ({}));
  if (s.plan && !st.active) await invoke("powerplan_create").catch(() => {});
  const nv = await invoke("nvidia_status").catch(() => ({}));
  if (s.nv && nv.available && !nv.items.every((i) => i.on)) await invoke("nvidia_apply").catch(() => {});
  if (!m) { localStorage.removeItem("boostora_mode"); renderModeChips(); renderModes(); }
}

function benchHistoryEl(list) {
  const box = mkEl("div", "bn-hist");
  if (!list.length) return box;
  box.appendChild(mkEl("h3", "", t("Previous results")));
  const labels = { better: t("Better"), worse: t("Worse"), same: t("No measurable difference"), unreliable: t("Not reliable") };
  list.slice(0, 5).forEach((h) => {
    const row = mkEl("div", `bn-hrow ${h.verdict}`);
    row.append(mkEl("span", "d", h.date), mkEl("strong", "", h.game), mkEl("span", "", t(h.mode)),
      mkEl("span", "v", `${labels[h.verdict] || h.verdict} · ${f1(h.fps_a)} → ${f1(h.fps_b)} FPS`));
    box.appendChild(row);
  });
  return box;
}

async function renderBenchConfig() {
  const body = benchBody(); body.replaceChildren();
  const items = await modeItems();
  const hist = await invoke("bench_history").catch(() => []);
  const intro = mkEl("p", "note", t("Boostora measures the same scene twice: with everything off, then with a mode on. It only calls it better when the gap is bigger than the noise between runs. Open your game, go to a scene you can repeat (stand still or loop the same path) and start."));
  const game = mkEl("div", "bn-game"); game.id = "bn-game";
  const form = mkEl("div", "bn-form");
  const selMode = document.createElement("select"); selMode.className = "input"; selMode.id = "bn-mode"; selMode.setAttribute("aria-label", t("Mode to test"));
  MODES.forEach((m) => { const o = document.createElement("option"); o.value = m.id; o.textContent = t(m.name); selMode.appendChild(o); });
  selMode.value = curMode() || "gamer";
  const selRuns = document.createElement("select"); selRuns.className = "input"; selRuns.id = "bn-runs"; selRuns.setAttribute("aria-label", t("Precision"));
  [["quick", t("Quick: off, then on (about 4 min)")], ["precise", t("Precise: off, on, off, on (about 8 min)")]].forEach(([v, l]) => { const o = document.createElement("option"); o.value = v; o.textContent = l; selRuns.appendChild(o); });
  const selSec = document.createElement("select"); selSec.className = "input"; selSec.id = "bn-secs"; selSec.setAttribute("aria-label", t("Duration"));
  [45, 60, 90].forEach((s) => { const o = document.createElement("option"); o.value = s; o.textContent = t("{0} s per pass", s); selSec.appendChild(o); });
  selSec.value = 60;
  const lab = (txt, el) => { const l = mkEl("label", "field"); l.append(mkEl("span", "", txt), el); return l; };
  form.append(lab(t("Mode to test"), selMode), lab(t("Precision"), selRuns), lab(t("Duration"), selSec));
  const noAdm = mkEl("label", "bn-check");
  const noAdmCb = document.createElement("input"); noAdmCb.type = "checkbox"; noAdmCb.id = "bn-noadmin";
  noAdm.append(noAdmCb, mkEl("span", "", t("Never ask for Administrator: tweaks that need it stay as they are in both passes (no Windows prompts while you play).")));
  const warn = mkEl("p", "note"); warn.id = "bn-warn";
  const upd = () => {
    const m = MODES.find((x) => x.id === selMode.value); const p = modePlan(m, items);
    const bits = [t("Your PC is put back to how it was when the test ends.")];
    if (p.admin || items.some((i) => i.has_backup && i.admin)) bits.push(t("Switching can ask for Administrator permission (you will be asked first)."));
    if (p.reboot) bits.push(t("Some tweaks in this mode need a restart to take effect, so they are not part of what is measured."));
    warn.textContent = bits.join(" ");
  };
  selMode.addEventListener("change", upd); upd();
  const go = mkEl("button", "btn primary", t("Start benchmark")); go.id = "bn-go"; go.disabled = true;
  go.addEventListener("click", () => runBenchmark({ mode: selMode.value, precise: selRuns.value === "precise", secs: Number(selSec.value), noAdmin: noAdmCb.checked }));
  body.append(intro, game, form, noAdm, warn, mkEl("div", "bn-actions"), benchHistoryEl(hist));
  body.querySelector(".bn-actions").appendChild(go);
  const poll = async () => {
    if (!BENCH.open || BENCH.running) { if (document.getElementById("bn-go")) setTimeout(poll, 2000); return; }
    try {
      const st = await invoke("get_status"); const s = st.active_session;
      game.className = `bn-game ${s ? "ok" : ""}`;
      game.textContent = s ? t("Game detected: {0}", s.game_name) : t("Waiting for a game… open it and go to the scene you will test.");
      go.disabled = !s; game.dataset.name = s ? s.game_name : "";
    } catch { /* daemon a reiniciar */ }
    setTimeout(poll, 2000);
  };
  poll();
}

function benchStage(html) {
  const body = benchBody(); body.replaceChildren();
  const wrap = mkEl("div", "bn-stage");
  body.appendChild(wrap);
  html(wrap);
  return wrap;
}
const benchCancelBtn = () => { const b = mkEl("button", "btn", t("Stop benchmark")); b.addEventListener("click", () => closeBench()); return b; };
function benchWaitClick(label, extra) {
  return new Promise((resolve) => {
    const b = mkEl("button", "btn primary", label);
    b.addEventListener("click", () => resolve(true));
    extra(b);
    BENCH.wake = () => resolve(false);
  });
}

// The daemon can be busy for a moment right after a game starts; try a few times before giving up.
async function setPaused(paused) {
  let last;
  for (let i = 0; i < 8; i++) {
    try { return await invoke("set_daemon_paused", { paused }); } catch (e) { last = e; await new Promise((r) => setTimeout(r, 1500)); }
  }
  throw last;
}

async function runBenchmark(cfg) {
  const game = document.getElementById("bn-game")?.dataset.name || "Game";
  const m = MODES.find((x) => x.id === cfg.mode);
  const plan = cfg.precise ? ["A", "B", "A", "B"] : ["A", "B"];
  BENCH.running = true; BENCH.cancel = false; BENCH.noAdmin = !!cfg.noAdmin;
  const results = { A: [], B: [] };
  let snap = null, ok = false;
  try {
    snap = await benchSnapshot();
    await invoke("bench_show", { on: true });
    for (let i = 0; i < plan.length && !BENCH.cancel; i++) {
      const tag = plan[i], on = tag === "B";
      const title = `${t("Pass {0} of {1}", i + 1, plan.length)} · ${on ? t("Boostora ON: {0}", t(m.name)) : t("Boostora OFF")}`;
      // 1) the user is in Boostora: ready?
      const go = await benchWaitClick(t("Start this pass"), (b) => benchStage((w) => {
        w.append(mkEl("h3", "", title),
          mkEl("p", "note", t("Boostora switches itself, then you get 15 seconds to go back to the game. Stay in the same scene until the overlay says the pass is done.")), b, benchCancelBtn());
      }));
      if (!go || BENCH.cancel) break;
      // 2) switch state
      const stSw = benchStage((w) => { w.append(mkEl("h3", "", title), mkEl("p", "bn-big", on ? t("Turning Boostora on…") : t("Turning Boostora off…")), mkEl("div", "bn-bar")); });
      benchSay(on ? t("BENCH · switching Boostora on…") : t("BENCH · switching Boostora off…"));
      try {
        if (on) { await applyMode(m, { disabled: false }); await setPaused(false); }
        else { await setPaused(true); await leaveMode(); }
      } catch (e) { showToast(t("Error: {0}", e)); throw e; }
      // 3) countdown to return to the game
      for (let s = 15; s > 0 && !BENCH.cancel; s--) {
        benchStage((w) => { w.append(mkEl("h3", "", title), mkEl("p", "bn-count", String(s)), mkEl("p", "bn-big", t("Go back to your game now")), benchCancelBtn()); });
        benchSay(`BENCH ${on ? "ON" : "OFF"} · ${t("go back to the game")} · ${s}s`);
        await benchSleep(1000);
      }
      if (BENCH.cancel) break;
      // 4) warm-up then measure
      const warm = 10;
      for (let s = warm; s > 0 && !BENCH.cancel; s--) {
        benchStage((w) => { w.append(mkEl("h3", "", title), mkEl("p", "bn-count", String(s)), mkEl("p", "bn-big", t("Warming up…")), benchCancelBtn()); });
        benchSay(`BENCH ${on ? "ON" : "OFF"} · ${t("warming up")} ${s}s`);
        await benchSleep(1000);
      }
      if (BENCH.cancel) break;
      await invoke("bench_begin");
      for (let s = cfg.secs; s > 0 && !BENCH.cancel; s--) {
        const f = await invoke("get_fps").catch(() => ({ fps: 0 }));
        benchStage((w) => { w.append(mkEl("h3", "", title), mkEl("p", "bn-count", String(s)), mkEl("p", "bn-big", `${f.fps || "–"} FPS`), mkEl("p", "note", t("Measuring… stay in the same scene.")), benchCancelBtn()); });
        benchSay(`BENCH ${on ? "ON" : "OFF"} · ${t("measuring")} ${s}s · ${f.fps || "–"} FPS`);
        await benchSleep(1000);
      }
      const sum = await invoke("bench_end");
      if (BENCH.cancel) break;
      results[tag].push(sum);
      benchSay(t("Pass done. Go back to Boostora."));
      void stSw;
      if (sum.frames < 150) showToast(t("Few frames were captured. The game must be in a window or borderless."));
    }
    ok = !BENCH.cancel && results.A.length && results.B.length;
  } catch (e) { showToast(t("Error: {0}", e)); }
  // always: resume Boostora, put everything back
  await invoke("bench_end").catch(() => {});
  benchStage((w) => w.append(mkEl("p", "bn-big", t("Putting your PC back how it was…"))));
  try { await setPaused(false); if (snap) await benchRestore(snap); } catch (e) { showToast(t("Error: {0}", e)); }
  benchSay(""); await invoke("bench_show", { on: false }).catch(() => {});
  BENCH.running = false; BENCH.noAdmin = false;
  if (!ok) { BENCH.cancel = false; await renderBenchConfig(); return; }
  await showBenchResult(game, m, cfg, results);
}

async function showBenchResult(game, m, cfg, results) {
  const v = await invoke("bench_compare", { a: results.A, b: results.B });
  const head = {
    better: t("Boostora made this game run better"),
    worse: t("Boostora made this game run worse"),
    same: t("No measurable difference in this test"),
    unreliable: t("Not enough data to say"),
  }[v.verdict];
  const body = benchBody(); body.replaceChildren();
  const hero = mkEl("div", `bn-hero ${v.verdict}`);
  hero.append(mkEl("h3", "", head),
    mkEl("p", "bn-delta", v.verdict === "unreliable" ? (v.noise_pct > 25 ? t("The game ran very differently between repeats (±{0}%), so this test cannot tell if Boostora helped. Try again in a calmer, static scene.", Math.round(v.noise_pct)) : t("Few frames were captured. Run it in windowed or borderless mode.")) : `${t("Average FPS")} ${pctTxt(v.fps_delta_pct)} · ${t("1% low")} ${pctTxt(v.low1_delta_pct)}`));
  const row = (label, a, b, fmt = f1, goodUp = true) => {
    const tr = mkEl("tr"); const d = a ? ((b - a) / a) * 100 : 0; const good = goodUp ? d > 0 : d < 0;
    tr.append(mkEl("td", "", label), mkEl("td", "", fmt(a)), mkEl("td", "", fmt(b)), mkEl("td", Math.abs(d) < 1 ? "" : good ? "up" : "down", a ? pctTxt(d) : "–"));
    return tr;
  };
  const table = mkEl("table", "bn-table");
  const thead = mkEl("thead"); const hr = mkEl("tr"); [t("Metric"), t("Boostora off"), t("Boostora on"), t("Change")].forEach((x) => hr.appendChild(mkEl("th", "", x))); thead.appendChild(hr);
  const tb = mkEl("tbody");
  tb.append(row(t("Average FPS"), v.a.fps_avg, v.b.fps_avg), row(t("1% low (FPS)"), v.a.low1, v.b.low1), row(t("Slowest 1% frame (ms)"), v.a.p99_ms, v.b.p99_ms, f1, false),
    row(t("Stutters"), v.a.stutters, v.b.stutters, (n) => String(Math.round(n)), false), row(t("CPU load %"), v.a.cpu_avg, v.b.cpu_avg, f1, false), row(t("GPU load %"), v.a.gpu_avg, v.b.gpu_avg, f1, true));
  table.append(thead, tb);
  const runs = mkEl("p", "note", `${t("Runs")}: ${t("off")} ${results.A.map((r) => f1(r.fps_avg)).join(" / ")} · ${t("on")} ${results.B.map((r) => f1(r.fps_avg)).join(" / ")} FPS`);
  const conf = mkEl("p", "note", v.noise_measured
    ? t("Noise measured between repeats: ±{0}%. Only gaps bigger than that count.", v.noise_pct.toFixed(1))
    : t("Quick test: one run each, so differences under {0}% can be noise. Use Precise for a firmer answer.", v.noise_pct.toFixed(0)));
  const adminNote = cfg.noAdmin ? mkEl("p", "note", t("Tweaks that need Administrator were not touched, so they were the same in both passes.")) : null;
  const caveat = mkEl("p", "note", t("This is one scene of one game. Other scenes and games can differ. Tweaks that need a restart are not included."));
  const acts = mkEl("div", "bn-actions");
  const again = mkEl("button", "btn", t("Run again")); again.addEventListener("click", () => renderBenchConfig());
  const close = mkEl("button", "btn", t("Close")); close.addEventListener("click", () => closeBench());
  acts.append(again, close);
  if (v.verdict === "better" && curMode() !== m.id) {
    const keep = mkEl("button", "btn primary", t("Keep {0} on", t(m.name))); keep.addEventListener("click", async () => { keep.disabled = true; await applyMode(m, { disabled: false }); keep.textContent = t("{0} mode is on.", t(m.name)); });
    acts.prepend(keep);
  }
  body.append(hero, table, runs, conf, ...(adminNote ? [adminNote] : []), caveat, acts);
  await invoke("bench_history_add", { entry: { date: new Date().toISOString().slice(0, 16).replace("T", " "), game, mode: m.name, verdict: v.verdict, fps_a: v.a.fps_avg, fps_b: v.b.fps_avg, low_a: v.a.low1, low_b: v.b.low1, runs: results.A.length + results.B.length } }).catch(() => {});
}

function initBench() {
  document.querySelector('.sb-item[data-modal="bench"]')?.addEventListener("click", openBench);
  document.querySelectorAll("[data-bench-close]").forEach((e) => e.addEventListener("click", closeBench));
  window.addEventListener("keydown", (e) => { const m = document.getElementById("modal-bench"); if (m && !m.hidden && e.key === "Escape") closeBench(); });
}

function initModes() {
  document.querySelector('.sb-item[data-modal="modes"]')?.addEventListener("click", openModes);
  document.querySelectorAll("#modal-modes [data-close]").forEach((e) => e.addEventListener("click", closeModes));
  window.addEventListener("keydown", (e) => {
    const m = document.getElementById("modal-modes"); if (!m || m.hidden) return;
    if (e.key === "Escape") closeModes();
    if (e.key === "Tab") { const f = [...m.querySelectorAll("button:not([disabled]), input, select")].filter((x) => x.offsetParent); if (!f.length) return; const first = f[0], last = f[f.length - 1]; if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); } else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); } }
  });
  document.getElementById("mode-off")?.addEventListener("click", leaveMode);
  const m = MODES.find((x) => x.id === curMode());
  const badge = document.getElementById("nav-mode"); if (badge && m) { badge.hidden = false; badge.textContent = t(m.name); }
}

// ───────────────────────────── Marca "Ignition": Core, passos seguintes, navegação ─────────────────────────────
const CORE_TICKS = 48;
function buildCore() {
  const svgEl = document.getElementById("core-svg"); if (!svgEl || svgEl.querySelector(".tick")) return;
  for (let i = 0; i < CORE_TICKS; i++) {
    const a = (i / CORE_TICKS) * Math.PI * 2 - Math.PI / 2, r1 = 80, r2 = 94;
    const l = svg("line", { class: "tick", x1: 100 + Math.cos(a) * r1, y1: 100 + Math.sin(a) * r1, x2: 100 + Math.cos(a) * r2, y2: 100 + Math.sin(a) * r2 });
    l.style.transitionDelay = `${i * 14}ms`;
    svgEl.appendChild(l);
  }
}

let coreShown = 0;
function setCore(pct) {
  buildCore();
  const ticks = [...document.querySelectorAll("#core-svg .tick")];
  const on = Math.round((pct / 100) * CORE_TICKS);
  ticks.forEach((tk, i) => { tk.classList.toggle("on", i < on); tk.classList.toggle("hi", i >= CORE_TICKS * 0.75); });
  const num = document.getElementById("core-num"); if (!num) return;
  const from = coreShown, to = Math.round(pct), t0 = performance.now();
  coreShown = to;
  if (document.documentElement.classList.contains("reduce-motion")) { num.textContent = to; return; }
  const step = (now) => { const k = Math.min(1, (now - t0) / 900), e = 1 - Math.pow(1 - k, 3); num.textContent = Math.round(from + (to - from) * e); if (k < 1) requestAnimationFrame(step); };
  requestAnimationFrame(step);
}

const ICONS = {
  bolt: "M13 2L3 14h9l-1 8 10-12h-9l1-8z", gpu: "M4 8h16v9H4zM8 17v3M16 17v3M8 12h.01M16 12h.01", plug: "M12 3v8M6.3 7a8 8 0 1 0 11.4 0",
  video: "M23 7l-7 5 7 5V7zM1 5h15v14H1z", chart: "M3 3v18h18M7 15l4-5 3 3 5-7", clock: "M12 12m-9 0a9 9 0 1 0 18 0a9 9 0 1 0-18 0M12 7v5l3 2", check: "M5 12l5 5L20 7",
};
function insightCard(i, idx) {
  const b = mkEl("button", "insight"); b.type = "button"; b.style.setProperty("--i", idx); b.style.setProperty("--tone", i.tone);
  const ic = mkEl("span", "ico"); const s = svg("svg", { viewBox: "0 0 24 24", width: 20, height: 20 }); s.appendChild(svg("path", { d: ICONS[i.icon] || ICONS.bolt })); ic.appendChild(s);
  const tx = mkEl("div"); tx.append(mkEl("b", "", i.title), mkEl("span", "t", i.text));
  const go = mkEl("span", "go"); const g = svg("svg", { viewBox: "0 0 24 24", width: 16, height: 16 }); g.appendChild(svg("path", { d: "M9 6l6 6-6 6" })); go.appendChild(g);
  b.append(ic, tx, go);
  if (i.tab === "modes") b.addEventListener("click", openModes);
  else if (i.tab) b.addEventListener("click", () => document.querySelector(`.sb-item[data-tab="${i.tab}"]`)?.click());
  return b;
}

let dashBusy = false;
async function refreshDashboard() {
  if (dashBusy) return; dashBusy = true;
  try {
    const safe = async (c) => { try { return await invoke(c); } catch { return null; } };
    const [items, nv, pp, obsr, bn] = await Promise.all([safe("list_tweaks"), safe("nvidia_status"), safe("powerplan_status"), safe("obs_scan"), safe("get_bottleneck")]);
    if (items) {
      twItems = items;
      const app = items.filter((i) => TW_CATS.includes(i.category) && !i.skip_reason && i.state !== "unsupported" && i.state !== "action");
      setCore(app.length ? (app.filter((i) => i.state === "on").length / app.length) * 100 : 0);
    }
    const mode = MODES.find((m) => m.id === curMode());
    const cm = document.getElementById("core-mode"); if (cm) { cm.hidden = !mode; if (mode) cm.textContent = t(mode.name); }
    const cards = [];
    const pending = (items || []).filter((i) => i.recommended && !i.skip_reason && i.state !== "on" && i.state !== "unsupported" && i.state !== "action" && i.category !== "Debloat");
    if (!mode) cards.push({ icon: "bolt", tone: "#38bdf8", title: t("Pick a mode"), text: t("Gamer, Streamer, Work… Boostora sets everything up for you."), tab: "modes" });
    if (pending.length) cards.push({ icon: "check", tone: "#10b981", title: t("{0} recommended tweaks are waiting", pending.length), text: t("Safe, reversible, and skipped if they do not suit your PC."), tab: "tweaks" });
    if (nv && nv.available && !nv.items.every((i) => i.on)) cards.push({ icon: "gpu", tone: "#76b900", title: t("NVIDIA driver is at its defaults"), text: t("Apply the gaming profile for lower input delay. No administrator needed."), tab: "tweaks" });
    if (pp && !pp.active) cards.push({ icon: "plug", tone: "#f59e0b", title: t("Use the Boostora power plan"), text: t("A separate plan made for gaming; your own plan stays untouched."), tab: "tweaks" });
    if (obsr && obsr.installed && obsr.nvidia && obsr.profiles.some((p) => !p.tuned && p.hardware)) cards.push({ icon: "video", tone: "#a855f7", title: t("OBS can ask less of your GPU"), text: t("Tune the NVENC encoder for recording while you play."), tab: "apps" });
    if (bn && BN_TEXT[bn.verdict]) cards.push({ icon: "chart", tone: "#f43f5e", title: t(BN_TEXT[bn.verdict][0]), text: t("From your last session: {0}", bn.game), tab: "ai" });
    if (!cards.length) cards.push({ icon: "check", tone: "#10b981", title: t("Everything is set"), text: t("Your PC is tuned. Start a game and Boostora does the rest."), tab: null });
    const box = document.getElementById("insights"); if (!box) return;
    box.innerHTML = ""; cards.slice(0, 4).forEach((c, i) => box.appendChild(insightCard(c, i)));
    const sub = document.getElementById("foryou-sub"); if (sub) sub.textContent = cards.length > 4 ? t("Showing 4 of {0}.", cards.length) : t("What would help your PC most right now.");
  } finally { dashBusy = false; }
}

// The whole interface takes the colour of the active mode (overrides the theme accent).
function applyModeTint() {
  const m = MODES.find((x) => x.id === curMode());
  const st = document.documentElement.style;
  const keys = ["--accent", "--solid", "--glow", "--focus", "--on-solid"];
  document.documentElement.dataset.mode = m ? m.id : "";
  if (!m) { keys.forEach((k) => st.removeProperty(k)); return; }
  const n = parseInt(m.color.slice(1), 16), r = n >> 16, g = (n >> 8) & 255, b = n & 255;
  const lum = (0.299 * r + 0.587 * g + 0.114 * b) / 255;
  st.setProperty("--accent", m.color);
  st.setProperty("--solid", `color-mix(in srgb, ${m.color} 82%, #000)`);
  st.setProperty("--focus", `color-mix(in srgb, ${m.color} 62%, #fff)`);
  st.setProperty("--glow", `rgba(${r}, ${g}, ${b}, 0.42)`);
  st.setProperty("--on-solid", lum > 0.5 ? "#0b0b10" : "#fff");
}

function renderModeChips() {
  applyModeTint();
  const box = document.getElementById("mode-chips"); if (!box) return;
  box.innerHTML = "";
  for (const m of MODES) {
    const b = mkEl("button", "mode-chip"); b.type = "button"; b.style.setProperty("--mc", m.color);
    b.setAttribute("aria-pressed", String(curMode() === m.id));
    b.append(mkEl("i"), document.createTextNode(t(m.name)));
    b.addEventListener("click", async () => { await openModes(); showModeDetail(m, twItems); });
    box.appendChild(b);
  }
}

function initSidebarPill() {
  const side = document.querySelector(".sidebar"); if (!side) return;
  const pill = mkEl("div", "sb-pill"); side.prepend(pill);
  const place = () => {
    const cur = side.querySelector('.sb-item[aria-current="page"]');
    if (!cur || cur.classList.contains("tb-item")) { pill.classList.remove("on"); return; }
    const sr = side.getBoundingClientRect(), cr = cur.getBoundingClientRect();
    pill.style.height = `${cr.height}px`; pill.style.transform = `translateY(${cr.top - sr.top + side.scrollTop}px)`; pill.classList.add("on");
  };
  new MutationObserver(place).observe(side, { attributes: true, subtree: true, attributeFilter: ["aria-current"] });
  window.addEventListener("resize", place); setTimeout(place, 250); setTimeout(place, 900);
}

function initBrand() {
  applyModeTint();
  initBench();
  buildCore(); renderModeChips(); initSidebarPill();
  document.querySelector('.sb-item[data-tab="boost"]')?.addEventListener("click", () => { renderModeChips(); refreshDashboard(); });
  setTimeout(refreshDashboard, 700);
  setInterval(() => { if (document.getElementById("page-boost")?.classList.contains("active") && !document.hidden) refreshDashboard(); }, 60000);
}

window.addEventListener("DOMContentLoaded", () => {
  initBrand();
  setInterval(autoTick, 3000);
  initModes();
  initTweaks();
  initTweakTools();
  document.getElementById("btn-apply-preset")?.addEventListener("click", applyPreset);
  document.getElementById("field-preset")?.addEventListener("change", showPresetDesc);
  showPresetDesc();
  document.querySelector('.sb-item[data-tab="ai"]')?.addEventListener("click", renderBottleneck);
  window.__TAURI__?.event?.listen("bottleneck-ready", () => renderBottleneck());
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
