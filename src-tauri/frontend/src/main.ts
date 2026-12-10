// Boostora UI — Immersive, Accessible, Zero-Framework TypeScript Frontend

interface CoreAllocationView {
  logical_id: number;
  physical_id: number;
  kind: "performance" | "efficiency";
  ccd_index: number;
  is_smt_sibling: boolean;
  role: "idle" | "game" | "background";
}

interface CpuTopology {
  cpu_name: string;
  total_physical_cores: number;
  total_logical_processors: number;
  p_core_count: number;
  e_core_count: number;
  ccd_count: number;
  is_hybrid: boolean;
  cores: Array<{
    physical_id: number;
    logical_ids: number[];
    efficiency_class: number;
    kind: "performance" | "efficiency";
    ccd_index: number;
    has_smt: boolean;
  }>;
}

interface ActiveSessionInfo {
  profile_id: string;
  game_name: string;
  executable: string;
  pid: number;
  timer_resolution_ms: number | null;
  isolated_background_count: number;
}

interface DaemonStatus {
  daemon_running: boolean;
  daemon_pid: number;
  daemon_ram_kb: number;
  uptime_secs: number;
  active_session: ActiveSessionInfo | null;
  has_pending_rollback: boolean;
  ai_sidecar_running: boolean;
  topology: CpuTopology;
  core_allocations: CoreAllocationView[];
}

interface GameProfile {
  meta: {
    id: string;
    name: string;
    executable: string;
    enabled: boolean;
    engine: string;
    description: string;
    author: string;
  };
  cpu: {
    enable_core_isolation: boolean;
    reserved_physical_cores: number;
    include_smt_threads: boolean;
    prefer_p_cores: boolean;
    priority: "high" | "above_normal" | "normal";
  };
  system: {
    enable_timer_resolution: boolean;
    timer_resolution_ms: number;
    high_performance_power_plan: boolean;
  };
  background: {
    isolate_background_apps: boolean;
    lower_background_priority: boolean;
    target_processes: string[];
  };
  config_analysis: {
    config_path_hint: string;
    config_format: string;
    tips: Array<{ key: string; recommended_value: string; reason: string }>;
  };
}

interface TransparencyLogEntry {
  id: number;
  timestamp: string;
  level: "OK" | "INFO" | "WARN" | "ERROR";
  message: string;
}

interface AiDiagnosticReport {
  generated_at: string;
  engine_mode: string;
  target_game: string;
  summary: string;
  recommendations: Array<{
    title: string;
    severity: "high" | "medium" | "low" | "info";
    category: string;
    current_value: string | null;
    recommended_value: string | null;
    explanation: string;
  }>;
}

declare global {
  interface Window {
    __TAURI__?: {
      core: { invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> };
    };
  }
}

async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!window.__TAURI__?.core?.invoke) throw new Error("Tauri runtime não disponível.");
  return window.__TAURI__.core.invoke<T>(cmd, args);
}

let lastStatus: DaemonStatus | null = null;
let profilesCache: GameProfile[] = [];
let logsCache: TransparencyLogEntry[] = [];
let selectedProfileId: string | null = null;
let previewProfileId = "";
let ecoMode = false;
const ramHistory: number[] = [];

const SAMPLE_CONFIGS: Record<string, string> = {
  ets2: `# Euro Truck Simulator 2 - config.cfg (exemplo)\nuset r_buffer_page_size "10"\nuset t_averaging_window_length "20"\nuset g_traffic "2.5"\nuset r_ssao "2"\n`,
  rocket_league: `[SystemSettings]\nAllowPerFrameSleep=True\nOneFrameThreadLag=True\nDynamicShadows=True\nBloom=True\n`,
  gtav_legacy: `<Settings>\n  <GrassQuality value="3" />\n  <ExtendedDistanceScaling value="0.500000" />\n  <HighDetailStreamingWhileFlying value="true" />\n  <FrameLimit value="0" />\n</Settings>\n`,
};

function showToast(msg: string): void {
  const el = document.getElementById("toast");
  if (!el) return;
  el.textContent = msg;
  el.classList.add("visible");
  setTimeout(() => el.classList.remove("visible"), 3200);
}

function switchTab(tab: string): void {
  document.querySelectorAll<HTMLButtonElement>(".nav-item").forEach((b) => {
    const active = b.dataset.tab === tab;
    b.classList.toggle("active", active);
    b.setAttribute("aria-selected", String(active));
  });
  document.querySelectorAll(".tab-panel").forEach((panel) => {
    panel.classList.toggle("active", panel.id === `tab-${tab}`);
  });
  if (tab === "logs") void refreshLogs();
  if (tab === "profiles") void refreshProfiles();
}

function updateSparkline(ramMb: number): void {
  ramHistory.push(ramMb);
  if (ramHistory.length > 24) ramHistory.shift();
  const valEl = document.getElementById("sparkline-val");
  if (valEl) valEl.textContent = `${ramMb.toFixed(1)} MB`;

  const line = document.getElementById("spark-line");
  const area = document.getElementById("spark-area");
  if (!line || !area || ramHistory.length < 2) return;

  const w = 180;
  const h = 42;
  const min = Math.max(0, Math.min(...ramHistory) - 2);
  const max = Math.max(min + 4, Math.max(...ramHistory) + 2);
  const pts = ramHistory.map((v, i) => {
    const x = (i / (ramHistory.length - 1)) * w;
    const y = h - ((v - min) / (max - min)) * (h - 6) - 3;
    return [x, y];
  });
  const d = pts.map(([x, y], i) => `${i === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`).join(" ");
  line.setAttribute("d", d);
  area.setAttribute("d", `${d} L${w},${h} L0,${h} Z`);
}

function simulateProfileAllocations(topo: CpuTopology, profile: GameProfile): {
  allocs: CoreAllocationView[];
  gameIds: number[];
  bgIds: number[];
} {
  const ordered = [...topo.cores].sort((a, b) => {
    if (profile.cpu.prefer_p_cores) {
      return (b.efficiency_class - a.efficiency_class) || (a.ccd_index - b.ccd_index) || (a.physical_id - b.physical_id);
    }
    return (a.ccd_index - b.ccd_index) || (a.physical_id - b.physical_id);
  });

  const totalPhys = ordered.length;
  const req = profile.cpu.reserved_physical_cores === 0
    ? (topo.is_hybrid && topo.p_core_count > 0 ? topo.p_core_count : Math.max(1, Math.floor(totalPhys / 2)))
    : profile.cpu.reserved_physical_cores;
  const reserved = Math.max(1, Math.min(req, totalPhys >= 2 ? totalPhys - 1 : 1));

  const gameSet = new Set<number>();
  const bgSet = new Set<number>();

  ordered.slice(0, reserved).forEach((c) => {
    if (profile.cpu.include_smt_threads) c.logical_ids.forEach((id) => gameSet.add(id));
    else if (c.logical_ids.length > 0) gameSet.add(c.logical_ids[0]);
  });
  if (profile.background.isolate_background_apps) {
    ordered.slice(reserved).forEach((c) => c.logical_ids.forEach((id) => bgSet.add(id)));
  }

  const allocs: CoreAllocationView[] = [];
  for (const c of topo.cores) {
    c.logical_ids.forEach((logical_id, idx) => {
      const role = profile.cpu.enable_core_isolation && gameSet.has(logical_id)
        ? "game"
        : bgSet.has(logical_id)
          ? "background"
          : "idle";
      allocs.push({
        logical_id,
        physical_id: c.physical_id,
        kind: c.kind,
        ccd_index: c.ccd_index,
        is_smt_sibling: idx > 0,
        role,
      });
    });
  }
  allocs.sort((a, b) => a.logical_id - b.logical_id);
  return {
    allocs,
    gameIds: [...gameSet].sort((a, b) => a - b),
    bgIds: [...bgSet].sort((a, b) => a - b),
  };
}

function renderCoreGrid(cores: CoreAllocationView[]): void {
  const grid = document.getElementById("core-grid")!;
  const roleLabel: Record<string, string> = { game: "Jogo", background: "Background", idle: "Padrão OS" };
  grid.innerHTML = cores
    .map((c) => {
      const kindBadge = c.kind === "performance" ? "P-Core" : "E-Core";
      const kindClass = c.kind === "performance" ? "pcore" : "ecore";
      const smtLabel = c.is_smt_sibling ? "SMT" : "Main";
      return `
        <div class="core-tile role-${c.role}" role="listitem"
             title="CPU Lógico ${c.logical_id} | Núcleo Físico #${c.physical_id} (${kindBadge}, ${smtLabel}, CCD ${c.ccd_index}) — Estado: ${roleLabel[c.role]}">
          <div class="core-top">
            <span>CPU ${c.logical_id}</span>
            <span class="core-tag ${kindClass}">${kindBadge}</span>
          </div>
          <div class="core-meta">Core #${c.physical_id} • ${smtLabel} • CCD${c.ccd_index}</div>
          <div class="core-role-pill">${roleLabel[c.role]}</div>
        </div>
      `;
    })
    .join("");
}

function renderTopologyFromState(): void {
  if (!lastStatus) return;
  const summaryBar = document.getElementById("mask-summary-bar")!;
  const summaryText = document.getElementById("mask-summary-text")!;

  if (previewProfileId && !lastStatus.active_session) {
    const prof = profilesCache.find((p) => p.meta.id === previewProfileId);
    if (prof) {
      const sim = simulateProfileAllocations(lastStatus.topology, prof);
      renderCoreGrid(sim.allocs);
      summaryBar.hidden = false;
      summaryText.textContent =
        `PRÉ-VISUALIZAÇÃO [${prof.meta.name}]: Jogo → CPUs [${sim.gameIds.join(",")}] • Background → CPUs [${sim.bgIds.join(",")}] • Timer ${prof.system.enable_timer_resolution ? prof.system.timer_resolution_ms + "ms" : "Padrão"} • Prioridade ${prof.cpu.priority.toUpperCase()}`;
      return;
    }
  }

  summaryBar.hidden = true;
  renderCoreGrid(lastStatus.core_allocations);
}

async function refreshStatus(): Promise<void> {
  try {
    const status = await invoke<DaemonStatus>("get_status");
    lastStatus = status;

    const led = document.getElementById("daemon-led")!;
    led.className = `status-led ${status.daemon_running ? "online" : "offline"}`;
    document.getElementById("daemon-pill-text")!.textContent = status.daemon_running ? "Daemon Online" : "Daemon Offline";
    document.getElementById("daemon-pill-sub")!.textContent = status.daemon_running
      ? `IPC Ativo • PID ${status.daemon_pid}`
      : "Modo Standalone";

    const ramMb = status.daemon_ram_kb / 1024;
    updateSparkline(ramMb);
    document.getElementById("cpu-name-subtitle")!.textContent = status.topology.cpu_name;
    document.getElementById("badge-ram")!.textContent = `RAM: ${ramMb.toFixed(1)} MB`;

    const rb = document.getElementById("badge-rollback")!;
    rb.textContent = status.has_pending_rollback ? "Rollback Pendente" : "Rollback Limpo";
    rb.className = `pill ${status.has_pending_rollback ? "warn" : ""}`;

    document.getElementById("metric-daemon-state")!.textContent = status.daemon_running ? "Ativo" : "Offline";
    document.getElementById("metric-daemon-uptime")!.textContent = status.daemon_running
      ? `PID ${status.daemon_pid} • Uptime ${status.uptime_secs}s`
      : "Inicie boostora-daemon.exe";

    const topo = status.topology;
    document.getElementById("metric-topology")!.textContent = `${topo.total_physical_cores}C / ${topo.total_logical_processors}T`;
    document.getElementById("metric-topology-sub")!.textContent = topo.is_hybrid
      ? `${topo.p_core_count} P-Cores • ${topo.e_core_count} E-Cores`
      : `${topo.ccd_count} CCD(s) • Simétrico`;

    const hero = document.getElementById("hero-banner")!;
    if (status.active_session) {
      const s = status.active_session;
      hero.classList.add("boosting");
      document.getElementById("hero-eyebrow")!.textContent = "BOOST ATIVO — ISOLAMENTO EM CURSO";
      document.getElementById("hero-title")!.textContent = `${s.game_name} (${s.executable} • PID ${s.pid})`;
      document.getElementById("hero-desc")!.textContent =
        `Timer ${s.timer_resolution_ms ?? "Padrão"}ms • ${s.isolated_background_count} processos em segundo plano isolados • boostora-ai encerrado.`;
      document.getElementById("metric-active-game")!.textContent = s.game_name;
      document.getElementById("metric-active-meta")!.textContent = `Timer ${s.timer_resolution_ms ?? "--"}ms • ${s.isolated_background_count} bg movidos`;
    } else {
      hero.classList.remove("boosting");
      document.getElementById("hero-eyebrow")!.textContent = "MONITORIZAÇÃO ZERO-OVERHEAD";
      document.getElementById("hero-title")!.textContent = "Sistema em espera — pronto para isolar núcleos";
      document.getElementById("hero-desc")!.textContent =
        "Inicia qualquer jogo configurado ou seleciona um perfil abaixo para pré-visualizar exatamente quais P-Cores e E-Cores serão isolados.";
      document.getElementById("metric-active-game")!.textContent = "Padrão OS";
      document.getElementById("metric-active-meta")!.textContent = "A monitorizar processos configurados...";
    }

    document.getElementById("metric-ai-state")!.textContent = status.ai_sidecar_running ? "Ativo (Offline)" : "Suspenso";
    renderTopologyFromState();
  } catch (err) {
    console.error(err);
  }
}

async function refreshProfiles(): Promise<void> {
  try {
    profilesCache = await invoke<GameProfile[]>("list_profiles");
    document.getElementById("nav-profile-count")!.textContent = String(profilesCache.length);
    renderProfileList();
    populateProfileSelects();
    if (!selectedProfileId && profilesCache.length > 0) selectProfile(profilesCache[0].meta.id);
  } catch (err) {
    showToast(`Erro ao carregar perfis: ${err}`);
  }
}

function renderProfileList(): void {
  const q = ((document.getElementById("profile-search") as HTMLInputElement)?.value || "").trim().toLowerCase();
  const filtered = profilesCache.filter(
    (p) => !q || p.meta.name.toLowerCase().includes(q) || p.meta.executable.toLowerCase().includes(q)
  );
  const list = document.getElementById("profile-list")!;
  list.innerHTML = filtered
    .map(
      (p) => `
      <div class="profile-item ${p.meta.id === selectedProfileId ? "selected" : ""}" data-id="${p.meta.id}" tabindex="0">
        <div class="profile-item-top">
          <span class="profile-item-name">${p.meta.name}</span>
          <span class="pill ${p.meta.enabled ? "accent" : ""}">${p.meta.enabled ? "Ativo" : "Off"}</span>
        </div>
        <div class="profile-item-exe">${p.meta.executable} • ${p.cpu.reserved_physical_cores}C • ${p.system.timer_resolution_ms}ms</div>
      </div>`
    )
    .join("");

  list.querySelectorAll<HTMLElement>(".profile-item").forEach((item) => {
    item.addEventListener("click", () => selectProfile(item.dataset.id!));
    item.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        selectProfile(item.dataset.id!);
      }
    });
  });
}

function selectProfile(id: string): void {
  selectedProfileId = id;
  renderProfileList();
  const p = profilesCache.find((x) => x.meta.id === id);
  if (!p) return;

  document.getElementById("editor-title")!.textContent = p.meta.name;
  document.getElementById("editor-subtitle")!.textContent = p.meta.description || p.meta.executable;
  (document.getElementById("btn-save-profile") as HTMLButtonElement).disabled = false;
  (document.getElementById("btn-preview-from-editor") as HTMLButtonElement).disabled = false;

  (document.getElementById("field-exe") as HTMLInputElement).value = p.meta.executable;
  (document.getElementById("field-engine") as HTMLInputElement).value = p.meta.engine || "";
  (document.getElementById("field-cores") as HTMLInputElement).value = String(p.cpu.reserved_physical_cores);
  (document.getElementById("field-cores-range") as HTMLInputElement).value = String(Math.min(16, p.cpu.reserved_physical_cores));
  (document.getElementById("field-priority") as HTMLSelectElement).value = p.cpu.priority;
  (document.getElementById("field-timer-ms") as HTMLSelectElement).value = p.system.timer_resolution_ms.toFixed(1);
  (document.getElementById("field-config-path") as HTMLInputElement).value = p.config_analysis.config_path_hint;

  (document.getElementById("chk-enabled") as HTMLInputElement).checked = p.meta.enabled;
  (document.getElementById("chk-isolation") as HTMLInputElement).checked = p.cpu.enable_core_isolation;
  (document.getElementById("chk-smt") as HTMLInputElement).checked = p.cpu.include_smt_threads;
  (document.getElementById("chk-timer") as HTMLInputElement).checked = p.system.enable_timer_resolution;
  (document.getElementById("chk-power") as HTMLInputElement).checked = p.system.high_performance_power_plan;
  (document.getElementById("chk-bg-isolate") as HTMLInputElement).checked = p.background.isolate_background_apps;
}

async function saveCurrentProfile(): Promise<void> {
  const p = profilesCache.find((x) => x.meta.id === selectedProfileId);
  if (!p) return;

  const updated: GameProfile = {
    ...p,
    meta: {
      ...p.meta,
      executable: (document.getElementById("field-exe") as HTMLInputElement).value.trim(),
      engine: (document.getElementById("field-engine") as HTMLInputElement).value.trim(),
      enabled: (document.getElementById("chk-enabled") as HTMLInputElement).checked,
    },
    cpu: {
      ...p.cpu,
      enable_core_isolation: (document.getElementById("chk-isolation") as HTMLInputElement).checked,
      reserved_physical_cores: Number((document.getElementById("field-cores") as HTMLInputElement).value) || 0,
      include_smt_threads: (document.getElementById("chk-smt") as HTMLInputElement).checked,
      priority: (document.getElementById("field-priority") as HTMLSelectElement).value as GameProfile["cpu"]["priority"],
    },
    system: {
      enable_timer_resolution: (document.getElementById("chk-timer") as HTMLInputElement).checked,
      timer_resolution_ms: Number((document.getElementById("field-timer-ms") as HTMLSelectElement).value) || 1.0,
      high_performance_power_plan: (document.getElementById("chk-power") as HTMLInputElement).checked,
    },
    background: {
      ...p.background,
      isolate_background_apps: (document.getElementById("chk-bg-isolate") as HTMLInputElement).checked,
    },
    config_analysis: {
      ...p.config_analysis,
      config_path_hint: (document.getElementById("field-config-path") as HTMLInputElement).value.trim(),
    },
  };

  try {
    await invoke<string>("save_profile", { profile: updated });
    showToast(`Perfil '${updated.meta.id}.toml' guardado com sucesso!`);
    await refreshProfiles();
  } catch (err) {
    showToast(`Erro ao guardar: ${err}`);
  }
}

async function refreshLogs(): Promise<void> {
  try {
    logsCache = await invoke<TransparencyLogEntry[]>("get_logs", { limit: 200 });
    document.getElementById("nav-log-count")!.textContent = String(logsCache.length);
    renderLogs();
  } catch (err) {
    console.error(err);
  }
}

function renderLogs(): void {
  const filter = (document.getElementById("log-filter") as HTMLSelectElement).value;
  const query = ((document.getElementById("log-search") as HTMLInputElement)?.value || "").trim().toLowerCase();
  const filtered = logsCache.filter(
    (e) => (filter === "ALL" || e.level === filter) && (!query || e.message.toLowerCase().includes(query))
  );
  const box = document.getElementById("log-console")!;
  box.innerHTML = filtered
    .map((e) => {
      const ts = new Date(e.timestamp).toLocaleTimeString();
      return `
        <div class="log-line ${e.level}">
          <span class="log-ts">${ts}</span>
          <span class="log-lvl ${e.level}">[${e.level}]</span>
          <span class="log-msg">${e.message}</span>
        </div>`;
    })
    .join("");
}

function populateProfileSelects(): void {
  const aiSelect = document.getElementById("ai-profile-select") as HTMLSelectElement;
  const prevSelect = document.getElementById("preview-profile-select") as HTMLSelectElement;
  const pathInput = document.getElementById("ai-config-path") as HTMLInputElement;

  aiSelect.innerHTML = profilesCache
    .map((p) => `<option value="${p.meta.id}">${p.meta.name} (${p.meta.executable})</option>`)
    .join("");
  prevSelect.innerHTML =
    `<option value="">Estado Real Atual</option>` +
    profilesCache.map((p) => `<option value="${p.meta.id}">Simular: ${p.meta.name}</option>`).join("");
  prevSelect.value = previewProfileId;

  const updateHint = () => {
    const found = profilesCache.find((p) => p.meta.id === aiSelect.value);
    if (found) pathInput.value = found.config_analysis.config_path_hint;
  };
  aiSelect.onchange = updateHint;
  updateHint();
}

function renderAiReport(report: AiDiagnosticReport): void {
  const total = Math.max(1, report.recommendations.length);
  const okCount = report.recommendations.filter((r) => r.severity === "info").length;
  const score = Math.round((okCount / total) * 100);

  const container = document.getElementById("ai-results")!;
  container.innerHTML = `
    <div class="score-row">
      <div class="score-badge">${score}%</div>
      <div>
        <h2>${report.target_game}</h2>
        <p class="card-desc">${report.summary}</p>
      </div>
      <span class="pill accent" style="margin-left:auto">${report.engine_mode}</span>
    </div>
    ${report.recommendations
      .map(
        (r) => `
      <div class="rec-card ${r.severity}">
        <div class="rec-title">[${r.category}] ${r.title}</div>
        ${
          r.current_value || r.recommended_value
            ? `<div class="rec-meta">Atual: ${r.current_value ?? "N/D"} → Recomendado: ${r.recommended_value ?? "OK"}</div>`
            : ""
        }
        <div class="rec-body">${r.explanation}</div>
      </div>`
      )
      .join("")}
  `;
}

function setupA11yAndPrefs(): void {
  const html = document.documentElement;
  const btnContrast = document.getElementById("btn-toggle-contrast")!;
  const btnMotion = document.getElementById("btn-toggle-motion")!;
  const btnEco = document.getElementById("btn-toggle-eco")!;

  const applyContrast = (high: boolean) => {
    html.dataset.contrast = high ? "high" : "standard";
    btnContrast.setAttribute("aria-pressed", String(high));
    localStorage.setItem("cp_contrast", high ? "high" : "standard");
  };
  const applyMotion = (reduced: boolean) => {
    html.dataset.motion = reduced ? "reduced" : "full";
    btnMotion.setAttribute("aria-pressed", String(reduced));
    localStorage.setItem("cp_motion", reduced ? "reduced" : "full");
  };
  const applyEco = (eco: boolean) => {
    ecoMode = eco;
    btnEco.setAttribute("aria-pressed", String(eco));
    showToast(eco ? "Modo Eco ativado (polling visual pausado — 0% CPU)" : "Modo Tempo Real retomado");
  };

  applyContrast(localStorage.getItem("cp_contrast") === "high");
  applyMotion(localStorage.getItem("cp_motion") === "reduced");

  btnContrast.addEventListener("click", () => applyContrast(html.dataset.contrast !== "high"));
  btnMotion.addEventListener("click", () => applyMotion(html.dataset.motion !== "reduced"));
  btnEco.addEventListener("click", () => applyEco(!ecoMode));
}

function setupCommandPalette(): void {
  const modal = document.getElementById("cmd-modal")!;
  const input = document.getElementById("cmd-input") as HTMLInputElement;
  const list = document.getElementById("cmd-list")!;

  const commands = [
    { label: "Ir para Dashboard", kbd: "1", run: () => switchTab("dashboard") },
    { label: "Ir para Perfis (.toml)", kbd: "2", run: () => switchTab("profiles") },
    { label: "Ir para Log de Transparência", kbd: "3", run: () => switchTab("logs") },
    { label: "Ir para Diagnóstico IA Offline", kbd: "4", run: () => switchTab("ai") },
    { label: "Criar Novo Perfil de Jogo", kbd: "+", run: () => { document.getElementById("new-profile-modal")!.hidden = false; } },
    { label: "Restaurar Sistema ao Padrão (Rollback)", kbd: "!", run: () => document.getElementById("btn-restore-defaults")?.click() },
    { label: "Alternar Alto Contraste", kbd: "A11y", run: () => document.getElementById("btn-toggle-contrast")?.click() },
    { label: "Alternar Modo Eco (0% CPU)", kbd: "Eco", run: () => document.getElementById("btn-toggle-eco")?.click() },
  ];

  const render = () => {
    const q = input.value.trim().toLowerCase();
    const matches = commands.filter((c) => !q || c.label.toLowerCase().includes(q));
    list.innerHTML = matches
      .map((c, i) => `<button class="cmd-item" data-idx="${i}"><span>${c.label}</span><kbd>${c.kbd}</kbd></button>`)
      .join("");
    list.querySelectorAll<HTMLButtonElement>(".cmd-item").forEach((btn, idx) => {
      btn.addEventListener("click", () => {
        modal.hidden = true;
        matches[idx].run();
      });
    });
  };

  const open = () => {
    modal.hidden = false;
    input.value = "";
    render();
    input.focus();
  };

  document.getElementById("btn-open-cmd")?.addEventListener("click", open);
  input.addEventListener("input", render);
  modal.addEventListener("click", (e) => { if (e.target === modal) modal.hidden = true; });

  window.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      modal.hidden ? open() : (modal.hidden = true);
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
      e.preventDefault();
      void saveCurrentProfile();
    } else if (e.key === "Escape") {
      modal.hidden = true;
      document.getElementById("new-profile-modal")!.hidden = true;
    } else if (!e.ctrlKey && !e.altKey && document.activeElement?.tagName !== "INPUT" && document.activeElement?.tagName !== "TEXTAREA") {
      if (e.key === "1") switchTab("dashboard");
      if (e.key === "2") switchTab("profiles");
      if (e.key === "3") switchTab("logs");
      if (e.key === "4") switchTab("ai");
    }
  });
}

function wireActions(): void {
  document.querySelectorAll<HTMLButtonElement>(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => switchTab(btn.dataset.tab!));
  });

  document.getElementById("preview-profile-select")?.addEventListener("change", (e) => {
    previewProfileId = (e.target as HTMLSelectElement).value;
    renderTopologyFromState();
  });

  document.getElementById("btn-preview-from-editor")?.addEventListener("click", () => {
    if (!selectedProfileId) return;
    previewProfileId = selectedProfileId;
    (document.getElementById("preview-profile-select") as HTMLSelectElement).value = selectedProfileId;
    switchTab("dashboard");
    renderTopologyFromState();
    showToast("A pré-visualizar isolamento de núcleos no Dashboard.");
  });

  const rangeEl = document.getElementById("field-cores-range") as HTMLInputElement;
  const numEl = document.getElementById("field-cores") as HTMLInputElement;
  rangeEl?.addEventListener("input", () => { numEl.value = rangeEl.value; });
  numEl?.addEventListener("input", () => { rangeEl.value = String(Math.min(16, Number(numEl.value) || 0)); });

  document.getElementById("profile-search")?.addEventListener("input", renderProfileList);
  document.getElementById("log-search")?.addEventListener("input", renderLogs);
  document.getElementById("log-filter")?.addEventListener("change", renderLogs);

  document.getElementById("btn-copy-logs")?.addEventListener("click", async () => {
    const text = logsCache.map((e) => `${e.timestamp} [${e.level}] ${e.message}`).join("\n");
    await navigator.clipboard.writeText(text);
    showToast("Log de transparência copiado para a área de transferência.");
  });

  document.getElementById("btn-restore-defaults")?.addEventListener("click", async () => {
    try {
      const msg = await invoke<string>("restore_defaults");
      showToast(msg);
      await refreshStatus();
      await refreshLogs();
    } catch (err) {
      showToast(`${err}`);
    }
  });

  document.getElementById("btn-reload-profiles")?.addEventListener("click", () => void refreshProfiles());
  document.getElementById("btn-save-profile")?.addEventListener("click", () => void saveCurrentProfile());
  document.getElementById("btn-refresh-logs")?.addEventListener("click", () => void refreshLogs());

  // New Profile Modal
  const npModal = document.getElementById("new-profile-modal")!;
  document.getElementById("btn-new-profile")?.addEventListener("click", () => { npModal.hidden = false; });
  document.getElementById("btn-cancel-np")?.addEventListener("click", () => { npModal.hidden = true; });
  npModal.addEventListener("click", (e) => { if (e.target === npModal) npModal.hidden = true; });
  document.getElementById("btn-create-np")?.addEventListener("click", async () => {
    const name = (document.getElementById("np-name") as HTMLInputElement).value.trim();
    const exe = (document.getElementById("np-exe") as HTMLInputElement).value.trim();
    if (!name || !exe) { showToast("Indica o nome e o executável (.exe)."); return; }
    const id = name.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_|_$/g, "") || "custom_game";
    const profile: GameProfile = {
      meta: { id, name, executable: exe, enabled: true, engine: "Custom", description: "Perfil criado no Boostora UI.", author: "Local User" },
      cpu: {
        enable_core_isolation: true,
        reserved_physical_cores: Number((document.getElementById("np-cores") as HTMLInputElement).value) || 4,
        include_smt_threads: true,
        prefer_p_cores: true,
        priority: "high",
      },
      system: {
        enable_timer_resolution: true,
        timer_resolution_ms: Number((document.getElementById("np-timer") as HTMLSelectElement).value) || 1.0,
        high_performance_power_plan: true,
      },
      background: {
        isolate_background_apps: true,
        lower_background_priority: false,
        target_processes: ["discord.exe", "chrome.exe", "msedge.exe", "firefox.exe", "steamwebhelper.exe", "spotify.exe"],
      },
      config_analysis: { config_path_hint: "", config_format: "ini", tips: [] },
    };
    try {
      await invoke("save_profile", { profile });
      npModal.hidden = true;
      selectedProfileId = id;
      await refreshProfiles();
      selectProfile(id);
      showToast(`Perfil '${id}.toml' criado!`);
    } catch (err) {
      showToast(`Erro ao criar perfil: ${err}`);
    }
  });

  // AI Panel
  document.getElementById("btn-load-sample")?.addEventListener("click", () => {
    const id = (document.getElementById("ai-profile-select") as HTMLSelectElement).value;
    const sample = SAMPLE_CONFIGS[id] || SAMPLE_CONFIGS.ets2;
    (document.getElementById("ai-config-text") as HTMLTextAreaElement).value = sample;
    showToast("Exemplo de configuração carregado — clica em Analisar Configuração.");
  });

  document.getElementById("btn-analyze-config")?.addEventListener("click", async () => {
    const profileId = (document.getElementById("ai-profile-select") as HTMLSelectElement).value;
    const configPath = (document.getElementById("ai-config-path") as HTMLInputElement).value;
    const configText = (document.getElementById("ai-config-text") as HTMLTextAreaElement).value;
    try {
      const report = await invoke<AiDiagnosticReport>("analyze_config", {
        profileId,
        configText: configText || null,
        configPath: configPath || null,
      });
      renderAiReport(report);
    } catch (err) {
      showToast(`${err}`);
    }
  });

  document.getElementById("btn-analyze-session")?.addEventListener("click", async () => {
    try {
      const report = await invoke<AiDiagnosticReport>("analyze_last_session");
      renderAiReport(report);
    } catch (err) {
      showToast(`${err}`);
    }
  });
}

window.addEventListener("DOMContentLoaded", () => {
  setupA11yAndPrefs();
  setupCommandPalette();
  wireActions();
  void refreshStatus();
  void refreshProfiles();
  void refreshLogs();
  setInterval(() => {
    if (!ecoMode) void refreshStatus();
  }, 2000);
});
