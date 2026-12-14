pub mod cpu_topology;
pub mod ifeo;
pub mod ipc_server;
pub mod process_manager;
pub mod profile_loader;
pub mod rollback;
pub mod freezer;
pub mod session_extras;
pub mod smart;
pub mod system_tweaks;

use chrono::Utc;
use boostora_common::ipc::{
    ActiveSessionInfo, DaemonStatus, IpcRequest, IpcResponse, LogLevel, SessionSummary,
    TransparencyLogEntry,
};
use boostora_common::profile::GameProfile;
use boostora_common::topology::CpuTopology;
use boostora_common::{LAST_SESSION_FILE, STATE_BACKUP_FILE};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::cpu_topology::{compute_affinity_plan, detect_cpu_topology, AffinityPlan};
use crate::process_manager::{
    apply_process_scheduling, get_current_process_ram_kb, get_process_cpu_time_100ns,
    get_process_cpu_time_snapshot,
    foreground_window, get_process_image_path, get_process_scheduling_state, reset_power_throttling, is_ai_sidecar_running, set_power_throttling, list_running_processes, priority_setting_to_win32, terminate_ai_sidecar,
    RunningProcess, BELOW_NORMAL_PRIORITY_CLASS_RAW,
};
use crate::ifeo::IfeoStore;
use crate::freezer::Freezer;
use crate::session_extras::SessionExtras;
use crate::profile_loader::ProfileRepository;
use boostora_common::anticheat;
use crate::rollback::{execute_rollback_with, ProcessOriginalState, RollbackStore, SystemStateBackup};
use crate::system_tweaks::{
    get_active_power_scheme_guid, ms_to_100ns, set_active_power_scheme_guid, set_timer_resolution,
    HIGH_PERFORMANCE_GUID_STR,
};

const MAX_LOG_ENTRIES: usize = 500;

pub struct DaemonState {
    pub started_at: Instant,
    pub topology: CpuTopology,
    pub profiles: Vec<GameProfile>,
    pub profile_repo: ProfileRepository,
    pub rollback_store: RollbackStore,
    pub ifeo_store: IfeoStore,
    pub extras: SessionExtras,
    pub freezer: Freezer,
    pub last_session_path: PathBuf,
    pub active_session: Option<ActiveSessionInfo>,
    pub active_backup: Option<SystemStateBackup>,
    pub session_bg_moved: Vec<String>,
    pub session_ai_killed: bool,
    pub peak_ram_kb: u64,
    pub logs: VecDeque<TransparencyLogEntry>,
    pub next_log_id: u64,
    cpu_sample: Option<(Instant, u64)>,
    effective_cores_ema: Option<f32>,
    affinity_reapplied: u32,
    priority_reapplied: u32,
    /// Deteção automática de jogos sem perfil (guardada em `daemon_settings.json`).
    pub auto_detect: bool,
    /// Benchmark pause (in memory only): no sessions start until this instant.
    bench_pause_until: Option<Instant>,
    pub isolate_all: bool,
    all_moved: HashSet<u32>,
    settings_path: PathBuf,
    /// Perfil automático da sessão atual (não guardado em disco).
    auto_profile: Option<GameProfile>,
    /// Candidato a jogo automático: (pid, ticks seguidos em primeiro plano).
    auto_candidate: Option<(u32, u32)>,
    cpu_tracker: smart::CpuTracker,
    managed_pids: HashSet<u32>,
    unmanageable_pids: HashSet<u32>,
    dyn_tick: u32,
}

impl DaemonState {
    pub fn new(base_dir: PathBuf) -> Self {
        let profiles_dir = base_dir.join("profiles");
        let profile_repo = ProfileRepository::new(profiles_dir);
        let rollback_store = RollbackStore::new(base_dir.join(STATE_BACKUP_FILE));
        let last_session_path = base_dir.join(LAST_SESSION_FILE);
        let topology = detect_cpu_topology();
        let profiles = profile_repo.load_all().unwrap_or_default();

        let mut state = Self {
            started_at: Instant::now(),
            topology,
            profiles,
            profile_repo,
            rollback_store,
            ifeo_store: IfeoStore::new(base_dir.join("ifeo_applied.json")),
            extras: SessionExtras::new(base_dir.clone()),
            freezer: Freezer::new(base_dir.clone()),
            last_session_path,
            active_session: None,
            active_backup: None,
            session_bg_moved: Vec::new(),
            session_ai_killed: false,
            peak_ram_kb: get_current_process_ram_kb(),
            logs: VecDeque::with_capacity(MAX_LOG_ENTRIES),
            next_log_id: 1,
            cpu_sample: None,
            effective_cores_ema: None,
            affinity_reapplied: 0,
            priority_reapplied: 0,
            auto_detect: read_bool_setting(&base_dir.join("daemon_settings.json"), "auto_detect"),
            bench_pause_until: None,
            isolate_all: read_bool_setting(&base_dir.join("daemon_settings.json"), "isolate_all"),
            all_moved: HashSet::new(),
            settings_path: base_dir.join("daemon_settings.json"),
            auto_profile: None,
            auto_candidate: None,
            cpu_tracker: smart::CpuTracker::default(),
            managed_pids: HashSet::new(),
            unmanageable_pids: HashSet::new(),
            dyn_tick: 0,
        };

        state.push_log(
            LogLevel::Info,
            format!(
                "Boostora Daemon started — CPU detected: {} ({}P/{}E, {} threads, {} CCD)",
                state.topology.cpu_name,
                state.topology.p_core_count,
                state.topology.e_core_count,
                state.topology.total_logical_processors,
                state.topology.ccd_count
            ),
        );
        state.push_log(
            LogLevel::Info,
            format!(
                "{} perfis carregados de {}",
                state.profiles.len(),
                state.profile_repo.dir().display()
            ),
        );

        // Notificações silenciadas por uma sessão que não chegou a acabar voltam ao normal.
        let _ = state.extras.end_session();
        // Apps congeladas por uma sessão que não chegou a acabar voltam a correr.
        let _ = state.freezer.resume_all();

        // Crash recovery: if a previous run terminated unexpectedly while a game was active,
        // restore the system immediately from state_backup.json.
        if state.rollback_store.has_backup() {
            state.push_log(
                LogLevel::Warn,
                "Found state_backup.json from an interrupted session. Running automatic rollback...",
            );
            let restored = state.restore_all_defaults();
            state.push_log(
                LogLevel::Ok,
                format!("Post-crash recovery complete ({restored} items restored)."),
            );
        }

        state
    }

    pub fn push_log(&mut self, level: LogLevel, message: impl Into<String>) {
        let entry = TransparencyLogEntry {
            id: self.next_log_id,
            timestamp: Utc::now(),
            level,
            message: message.into(),
        };
        self.next_log_id += 1;
        if self.logs.len() >= MAX_LOG_ENTRIES {
            self.logs.pop_front();
        }
        self.logs.push_back(entry);
    }

    /// Single monitoring tick: checks for active games, enforces zero-overhead AI termination,
    /// isolates game & background processes, or rolls back when the game exits.
    pub fn poll_tick(&mut self) {
        let ram_kb = get_current_process_ram_kb();
        if ram_kb > self.peak_ram_kb {
            self.peak_ram_kb = ram_kb;
        }

        let processes = list_running_processes();

        // Check if current active game is still running.
        if let Some(ref session) = self.active_session.clone() {
            let still_alive = processes.iter().any(|p| p.pid == session.pid);
            if !still_alive {
                self.finish_active_session();
                return;
            }

            // Guarantee boostora-ai stays dead during active gameplay.
            let killed_ai = terminate_ai_sidecar(&processes);
            if killed_ai > 0 {
                self.session_ai_killed = true;
                self.push_log(
                    LogLevel::Ok,
                    format!("boostora-ai.exe closed automatically ({killed_ai} instance) — RAM/VRAM freed."),
                );
            }

            // Protected games are measured from the system process list (no handle to the game).
            self.sample_game_cpu(session.pid, session.protected);

            // Isolate any newly spawned background processes during the session.
            if let Some(profile) = self
                .profiles
                .iter()
                .chain(self.auto_profile.iter())
                .find(|p| p.meta.id == session.profile_id)
                .cloned()
            {
                // Motores antigos por vezes repõem a própria afinidade (ex.: ao carregar um nível).
                if profile.cpu.enable_core_isolation && session.game_affinity_mask != 0 {
                    self.enforce_game_affinity(session.pid, session.game_affinity_mask);
                }
                // Alguns jogos (ex.: ETS2) repoem a propria prioridade depois de arrancar.
                if !session.protected {
                    self.enforce_game_priority(session.pid, priority_setting_to_win32(profile.cpu.priority));
                }
                if profile.background.isolate_background_apps && session.background_affinity_mask != 0
                {
                    self.isolate_background_processes(
                        &processes,
                        &profile,
                        session.pid,
                        session.background_affinity_mask,
                    );
                }
                if self.isolate_all
                    && profile.background.isolate_background_apps
                    && session.background_affinity_mask != 0
                    && self.dyn_tick % 2 == 0
                {
                    self.isolate_all_background(&processes, &session);
                }
                if profile.background.dynamic_manager {
                    self.dyn_tick += 1;
                    if self.dyn_tick % 2 == 0 {
                        self.manage_heavy_background(&processes, &profile, &session);
                    }
                }
            }
            return;
        }

        // Benchmark baseline: do not start anything while paused.
        if self.bench_pause_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        // No active session: scan for any enabled game profile executable.
        for proc_info in &processes {
            if let Some(profile) =
                ProfileRepository::match_executable(&self.profiles, &proc_info.exe_name).cloned()
            {
                self.start_session(&profile, proc_info, &processes);
                return;
            }
        }
        self.detect_unknown_game(&processes);
    }

    /// Jogo sem perfil: se uma janela de jogo estiver em primeiro plano, cria um perfil automático.
    fn detect_unknown_game(&mut self, processes: &[RunningProcess]) {
        if !self.auto_detect {
            self.auto_candidate = None;
            return;
        }
        let Some((pid, fullscreen)) = foreground_window() else {
            self.auto_candidate = None;
            return;
        };
        let Some(proc_info) = processes.iter().find(|p| p.pid == pid) else {
            self.auto_candidate = None;
            return;
        };
        // Respeita perfis existentes (mesmo desativados): o utilizador decidiu.
        if self
            .profiles
            .iter()
            .any(|p| p.meta.executable.eq_ignore_ascii_case(&proc_info.exe_name))
        {
            self.auto_candidate = None;
            return;
        }
        let path = get_process_image_path(pid);
        if !smart::is_auto_game_candidate(&proc_info.exe_name, path.as_deref(), fullscreen) {
            self.auto_candidate = None;
            return;
        }
        let ticks = match self.auto_candidate {
            Some((p, n)) if p == pid => n + 1,
            _ => 1,
        };
        self.auto_candidate = Some((pid, ticks));
        if ticks < smart::AUTO_DETECT_TICKS {
            return;
        }
        self.auto_candidate = None;
        match GameProfile::from_toml_str(&smart::auto_profile_toml(&proc_info.exe_name)) {
            Ok(profile) => {
                self.push_log(
                    LogLevel::Info,
                    format!(
                        "No profile for {}: using an automatic profile (save it in Game Profiles to customize).",
                        proc_info.exe_name
                    ),
                );
                self.auto_profile = Some(profile.clone());
                self.start_session(&profile, proc_info, processes);
            }
            Err(e) => self.push_log(LogLevel::Warn, format!("Could not create an automatic profile: {e}")),
        }
    }

    /// Gestor inteligente: processos de segundo plano que gastam CPU vão para os E-Cores, em modo
    /// de eficiência e com prioridade baixa. Nunca toca no jogo nem em processos do sistema.
    fn manage_heavy_background(
        &mut self,
        processes: &[RunningProcess],
        profile: &GameProfile,
        session: &ActiveSessionInfo,
    ) {
        let my_pid = std::process::id();
        let now = Instant::now();
        let alive: HashSet<u32> = processes.iter().map(|p| p.pid).collect();
        let fg_pid = foreground_window().map(|(p, _)| p);
        let game_dir = session
            .game_exe_path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).parent())
            .map(|d| d.to_string_lossy().to_ascii_lowercase());
        self.cpu_tracker.retain(|p| alive.contains(&p));
        self.managed_pids.retain(|p| alive.contains(p));
        let bg_mask = if profile.background.isolate_background_apps {
            session.background_affinity_mask
        } else {
            0
        };

        for p in processes {
            if p.pid <= 4
                || p.pid == my_pid
                || p.pid == session.pid
                || smart::is_never_touch(&p.exe_name)
                || p.exe_name.eq_ignore_ascii_case(&session.executable)
                || smart::is_protected_from_manager(&p.exe_name)
                || fg_pid == Some(p.pid)
                || self.managed_pids.contains(&p.pid)
                || self.unmanageable_pids.contains(&p.pid)
            {
                continue;
            }
            let Some(cpu) = get_process_cpu_time_100ns(p.pid) else {
                self.unmanageable_pids.insert(p.pid);
                continue;
            };
            if !self.cpu_tracker.observe(p.pid, now, cpu) {
                continue;
            }
            // Parte do jogo ou de uma biblioteca de jogos (launcher, cliente multijogador, etc.)
            if let Some(path) = get_process_image_path(p.pid) {
                let low = path.to_ascii_lowercase();
                if smart::in_game_library(&path)
                    || game_dir.as_deref().is_some_and(|d| low.starts_with(d))
                {
                    self.unmanageable_pids.insert(p.pid);
                    continue;
                }
            }
            if self.managed_pids.len() >= smart::MAX_MANAGED {
                return;
            }
            let Some(orig) = get_process_scheduling_state(p.pid) else {
                self.unmanageable_pids.insert(p.pid);
                continue;
            };
            let eco = set_power_throttling(p.pid, true);
            let sched = apply_process_scheduling(
                p.pid,
                (bg_mask != 0).then_some(bg_mask),
                Some(BELOW_NORMAL_PRIORITY_CLASS_RAW),
            );
            if !eco && !sched {
                self.unmanageable_pids.insert(p.pid);
                continue;
            }
            if let Some(ref mut backup) = self.active_backup {
                let _ = self.rollback_store.record_process(
                    backup,
                    ProcessOriginalState {
                        pid: p.pid,
                        process_name: p.exe_name.clone(),
                        original_affinity_mask: orig.affinity_mask,
                        original_priority_class: orig.priority_class,
                        ecoqos: eco,
                    },
                );
            }
            self.managed_pids.insert(p.pid);
            self.session_bg_moved.push(format!("{} (PID {})", p.exe_name, p.pid));
            if let Some(ref mut sess) = self.active_session {
                sess.isolated_background_count = self.session_bg_moved.len();
            }
            self.push_log(
                LogLevel::Ok,
                format!(
                    "Smart manager: {} (PID {}) is using CPU in the background — moved to E-Cores/efficiency mode with low priority.",
                    p.exe_name, p.pid
                ),
            );
        }
    }

    fn save_settings(&self) {
        let _ = fs::write(
            &self.settings_path,
            serde_json::json!({ "auto_detect": self.auto_detect, "isolate_all": self.isolate_all })
                .to_string(),
        );
    }

    /// Manda TODAS as apps abertas em segundo plano para os núcleos que o jogo não usa (só afinidade;
    /// a prioridade não muda). Nunca toca no jogo, no sistema, em launchers, em anti-cheat, em
    /// overlays/captura, no processo em primeiro plano nem em processos da pasta do jogo.
    fn isolate_all_background(&mut self, processes: &[RunningProcess], session: &ActiveSessionInfo) {
        let bg_mask = session.background_affinity_mask;
        if bg_mask == 0 {
            return;
        }
        let my_pid = std::process::id();
        let alive: HashSet<u32> = processes.iter().map(|p| p.pid).collect();
        self.all_moved.retain(|p| alive.contains(p));
        let fg_pid = foreground_window().map(|(p, _)| p);
        let game_dir = session
            .game_exe_path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).parent())
            .map(|d| d.to_string_lossy().to_ascii_lowercase());
        let mut moved = 0usize;
        let mut budget = 30usize; // limite por ciclo, para não gerar picos de CPU

        for p in processes {
            if budget == 0 {
                break;
            }
            if p.pid <= 4
                || p.pid == my_pid
                || p.pid == session.pid
                || fg_pid == Some(p.pid)
                || self.all_moved.contains(&p.pid)
                || self.managed_pids.contains(&p.pid)
                || self.unmanageable_pids.contains(&p.pid)
                || smart::is_never_touch(&p.exe_name)
                || smart::is_game_launcher(&p.exe_name)
                || p.exe_name.eq_ignore_ascii_case(&session.executable)
            {
                continue;
            }
            budget -= 1;
            let Some(path) = get_process_image_path(p.pid) else {
                self.unmanageable_pids.insert(p.pid);
                continue;
            };
            let low = path.to_ascii_lowercase();
            if low.starts_with(r"c:\windows\")
                || smart::in_game_library(&path)
                || game_dir.as_deref().is_some_and(|d| low.starts_with(d))
            {
                self.unmanageable_pids.insert(p.pid);
                continue;
            }
            let Some(orig) = get_process_scheduling_state(p.pid) else {
                self.unmanageable_pids.insert(p.pid);
                continue;
            };
            if orig.affinity_mask == bg_mask {
                self.all_moved.insert(p.pid);
                continue;
            }
            if !apply_process_scheduling(p.pid, Some(bg_mask), None) {
                self.unmanageable_pids.insert(p.pid);
                continue;
            }
            if let Some(ref mut backup) = self.active_backup {
                let _ = self.rollback_store.record_process(
                    backup,
                    ProcessOriginalState {
                        pid: p.pid,
                        process_name: p.exe_name.clone(),
                        original_affinity_mask: orig.affinity_mask,
                        original_priority_class: orig.priority_class,
                        ecoqos: false,
                    },
                );
            }
            self.all_moved.insert(p.pid);
            self.session_bg_moved.push(format!("{} (PID {})", p.exe_name, p.pid));
            moved += 1;
        }
        if moved > 0 {
            if let Some(ref mut sess) = self.active_session {
                sess.isolated_background_count = self.session_bg_moved.len();
            }
            self.push_log(
                LogLevel::Ok,
                format!(
                    "{moved} background app(s) moved to cores {} so the game keeps the rest.",
                    AffinityPlan::format_mask_ranges(bg_mask)
                ),
            );
        }
    }

    /// Mede quantos núcleos lógicos o jogo ocupa de facto (Δ tempo de CPU / Δ tempo real), suavizado.
    fn sample_game_cpu(&mut self, pid: u32, protected: bool) {
        let now = Instant::now();
        let cpu = if protected {
            get_process_cpu_time_snapshot(pid)
        } else {
            get_process_cpu_time_100ns(pid)
        };
        let Some(cpu) = cpu else {
            return;
        };
        if let Some((t0, c0)) = self.cpu_sample {
            let wall = now.duration_since(t0).as_secs_f64();
            if wall > 0.2 && cpu >= c0 {
                let inst = ((cpu - c0) as f64 / 1e7 / wall) as f32;
                let ema = match self.effective_cores_ema {
                    Some(prev) => prev * 0.7 + inst * 0.3,
                    None => inst,
                };
                self.effective_cores_ema = Some(ema);
                if let Some(s) = self.active_session.as_mut() {
                    s.effective_cores = Some(ema);
                }
            }
        }
        self.cpu_sample = Some((now, cpu));
    }

    fn enforce_game_affinity(&mut self, pid: u32, wanted: usize) {
        let Some(state) = get_process_scheduling_state(pid) else {
            return;
        };
        if state.affinity_mask == wanted {
            return;
        }
        if apply_process_scheduling(pid, Some(wanted), None) {
            self.affinity_reapplied += 1;
            if self.affinity_reapplied <= 3 {
                self.push_log(
                    LogLevel::Warn,
                    format!(
                        "The game changed its own affinity ({}). Restored to {}.",
                        AffinityPlan::format_mask_ranges(state.affinity_mask),
                        AffinityPlan::format_mask_ranges(wanted)
                    ),
                );
            }
        }
    }

    fn enforce_game_priority(&mut self, pid: u32, wanted: u32) {
        let Some(state) = get_process_scheduling_state(pid) else {
            return;
        };
        if state.priority_class == wanted || state.priority_class == BELOW_NORMAL_PRIORITY_CLASS_RAW {
            // Igual ao pedido, ou baixada de proposito: nao insistir.
            return;
        }
        if apply_process_scheduling(pid, None, Some(wanted)) {
            self.priority_reapplied += 1;
            if self.priority_reapplied <= 3 {
                self.push_log(
                    LogLevel::Warn,
                    "The game changed its own priority. Restored to the profile priority.",
                );
            }
        }
    }

    fn start_session(
        &mut self,
        profile: &GameProfile,
        game_proc: &RunningProcess,
        all_processes: &[RunningProcess],
    ) {
        self.push_log(
            LogLevel::Info,
            format!(
                "Game detected: {} (PID {}, {}) — applying profile '{}'",
                profile.meta.name, game_proc.pid, game_proc.exe_name, profile.meta.id
            ),
        );

        // CRITICAL RULE: Terminate boostora-ai immediately when a game is detected.
        let killed_ai = terminate_ai_sidecar(all_processes);
        self.session_ai_killed = killed_ai > 0;
        if killed_ai > 0 {
            self.push_log(
                LogLevel::Ok,
                format!("boostora-ai.exe closed ({killed_ai} instance) to free 100% of RAM/VRAM."),
            );
        }

        let plan = compute_affinity_plan(&self.topology, &profile.cpu);
        let mut backup = SystemStateBackup {
            created_at: Utc::now(),
            active_profile_id: profile.meta.id.clone(),
            active_game_pid: game_proc.pid,
            original_power_scheme_guid: None,
            timer_resolution_modified: false,
            requested_timer_100ns: None,
            processes: Vec::new(),
        };

        // 1. Save original power scheme before switching.
        let mut power_plan_switched = false;
        if profile.system.high_performance_power_plan {
            match get_active_power_scheme_guid() {
                Ok(orig_guid) => {
                    backup.original_power_scheme_guid = Some(orig_guid.clone());
                    let _ = self.rollback_store.save(&backup);
                    if orig_guid.eq_ignore_ascii_case(HIGH_PERFORMANCE_GUID_STR) {
                        self.push_log(
                            LogLevel::Info,
                            "Power plan was already on High Performance.",
                        );
                    } else if set_active_power_scheme_guid(HIGH_PERFORMANCE_GUID_STR).is_ok() {
                        power_plan_switched = true;
                        self.push_log(
                            LogLevel::Ok,
                            "Power plan changed to High Performance (rollback saved).",
                        );
                    } else {
                        self.push_log(
                            LogLevel::Warn,
                            "Could not enable the High Performance plan (it may not exist on this system).",
                        );
                    }
                }
                Err(e) => {
                    self.push_log(LogLevel::Warn, format!("Failed to read power plan: {e}"));
                }
            }
        }

        // 2. Apply Windows timer resolution (0.5 ms or 1.0 ms).
        let mut applied_timer_ms = None;
        if profile.system.enable_timer_resolution {
            let desired_100ns = ms_to_100ns(profile.system.timer_resolution_ms);
            match set_timer_resolution(desired_100ns, true) {
                Ok(actual) => {
                    backup.timer_resolution_modified = true;
                    backup.requested_timer_100ns = Some(desired_100ns);
                    let _ = self.rollback_store.save(&backup);
                    let actual_ms = actual as f64 / 10_000.0;
                    applied_timer_ms = Some(profile.system.timer_resolution_ms);
                    self.push_log(
                        LogLevel::Ok,
                        format!(
                            "Timer set to {:.1}ms (current resolution: {:.2}ms).",
                            profile.system.timer_resolution_ms, actual_ms
                        ),
                    );
                }
                Err(e) => {
                    self.push_log(
                        LogLevel::Warn,
                        format!("Could not adjust NtSetTimerResolution: {e}"),
                    );
                }
            }
        }

        // 3. Record and apply Game CPU affinity + Priority (unless protected by anti-cheat).
        let game_path = get_process_image_path(game_proc.pid);
        for line in self.extras.begin(&profile.session, game_path.as_deref()) {
            self.push_log(LogLevel::Ok, line);
        }
        let mut frozen_count = 0usize;
        if profile.background.freeze_background && !profile.background.freeze_processes.is_empty() {
            let frozen = self.freezer.freeze(&profile.background.freeze_processes, game_proc.pid, all_processes);
            frozen_count = frozen.len();
            if !frozen.is_empty() {
                self.push_log(LogLevel::Ok, format!("Frozen while you play: {} (they resume when the game closes).", frozen.join(", ")));
            }
        }
        let detected = anticheat::detect(
            &game_proc.exe_name,
            game_path.as_deref().map(std::path::Path::new),
            // Only an anti-cheat service living in this game's own install counts; the
            // anti-cheat of another open game must not mark this one as protected.
            all_processes
                .iter()
                .filter(|p| {
                    anticheat::is_ac_process(&p.exe_name)
                        && match (game_path.as_deref(), get_process_image_path(p.pid)) {
                            (Some(g), Some(ac)) => anticheat::same_install(
                                std::path::Path::new(g),
                                std::path::Path::new(&ac),
                            ),
                            _ => false,
                        }
                })
                .map(|p| p.exe_name.as_str()),
        );
        let protected = anticheat::is_protected(profile.meta.anti_cheat_mode, &detected);
        let mut game_mask_applied = 0usize;
        if protected {
            self.push_log(
                LogLevel::Info,
                if detected.is_empty() {
                    "Safe mode: the game process is not touched (set in the profile).".to_string()
                } else {
                    format!(
                        "Anti-cheat signs found ({}): safe mode — the game process is not touched. System tweaks and background apps are still optimized.",
                        detected.join(", ")
                    )
                },
            );
            if profile.meta.anti_cheat_mode == anticheat::AntiCheatMode::Safe {
                if self.ifeo_store.apply(&game_proc.exe_name, profile.cpu.priority) {
                    self.push_log(
                        LogLevel::Ok,
                        format!(
                            "Priority {:?} saved in the Windows registry for {} (applies at the next launch).",
                            profile.cpu.priority, game_proc.exe_name
                        ),
                    );
                } else if ifeo::priority_value(profile.cpu.priority).is_some() {
                    self.push_log(
                        LogLevel::Warn,
                        "Could not save the game priority in the registry (needs Administrator).",
                    );
                }
            }
        }
        if let Some(orig) = (!protected).then(|| get_process_scheduling_state(game_proc.pid)).flatten() {
            let _ = self.rollback_store.record_process(
                &mut backup,
                ProcessOriginalState {
                    pid: game_proc.pid,
                    process_name: game_proc.exe_name.clone(),
                    original_affinity_mask: orig.affinity_mask,
                    original_priority_class: orig.priority_class,
                    ecoqos: false,
                },
            );
        }

        let target_mask = if profile.cpu.enable_core_isolation {
            Some(plan.game_mask)
        } else {
            None
        };
        let target_prio = Some(priority_setting_to_win32(profile.cpu.priority));

        if protected {
            // Nada a fazer: o processo do jogo fica intocado.
        } else if apply_process_scheduling(game_proc.pid, target_mask, target_prio) {
            if let Some(m) = target_mask {
                game_mask_applied = m;
                self.push_log(
                    LogLevel::Ok,
                    format!(
                        "PID {} ({}) isolated on cores {} with priority {:?}.",
                        game_proc.pid,
                        game_proc.exe_name,
                        AffinityPlan::format_mask_ranges(m),
                        profile.cpu.priority
                    ),
                );
            } else {
                self.push_log(
                    LogLevel::Ok,
                    format!(
                        "PID {} ({}) definido com prioridade {:?}.",
                        game_proc.pid, game_proc.exe_name, profile.cpu.priority
                    ),
                );
            }
        } else {
            self.push_log(
                LogLevel::Warn,
                format!(
                    "No permission to change affinity/priority of PID {} ({}) — run as Administrator if needed.",
                    game_proc.pid, game_proc.exe_name
                ),
            );
        }

        if profile.cpu.disable_power_throttling && !protected {
            if set_power_throttling(game_proc.pid, false) {
                self.push_log(
                    LogLevel::Ok,
                    "Power throttling (EcoQoS) disabled for the game — Windows no longer pushes it to E-Cores.",
                );
            } else {
                self.push_log(
                    LogLevel::Warn,
                    "Could not disable power throttling for the game.",
                );
            }
        }

        let _ = self.rollback_store.save(&backup);
        self.active_backup = Some(backup);
        self.session_bg_moved.clear();
        self.cpu_tracker.clear();
        self.managed_pids.clear();
        self.all_moved.clear();
        self.unmanageable_pids.clear();
        self.dyn_tick = 0;
        self.cpu_sample = None;
        self.effective_cores_ema = None;
        self.affinity_reapplied = 0;
        self.priority_reapplied = 0;

        let bg_mask_applied = if profile.background.isolate_background_apps {
            plan.background_mask
        } else {
            0
        };

        self.active_session = Some(ActiveSessionInfo {
            profile_id: profile.meta.id.clone(),
            game_name: profile.meta.name.clone(),
            executable: game_proc.exe_name.clone(),
            pid: game_proc.pid,
            started_at: Utc::now(),
            game_affinity_mask: game_mask_applied,
            background_affinity_mask: bg_mask_applied,
            timer_resolution_ms: applied_timer_ms,
            power_plan_switched,
            isolated_background_count: 0,
            effective_cores: None,
            game_exe_path: game_path,
            protected,
            anti_cheat: detected,
            auto_profile: self.auto_profile.as_ref().is_some_and(|a| a.meta.id == profile.meta.id),
            frozen_count,
            notifications_silenced: profile.session.silence_notifications,
        });

        // 4. Push background processes to remaining cores / E-Cores.
        if bg_mask_applied != 0 {
            self.isolate_background_processes(
                all_processes,
                profile,
                game_proc.pid,
                bg_mask_applied,
            );
        }
    }

    fn isolate_background_processes(
        &mut self,
        processes: &[RunningProcess],
        profile: &GameProfile,
        game_pid: u32,
        bg_mask: usize,
    ) {
        let my_pid = std::process::id();
        let bg_range = AffinityPlan::format_mask_ranges(bg_mask);

        for proc_info in processes {
            if proc_info.pid == game_pid || proc_info.pid == my_pid || proc_info.pid <= 4 {
                continue;
            }
            // Never demote game launchers (Steam, Epic, ...): a game started from a demoted
            // launcher inherits its low priority and E-core affinity.
            if smart::is_protected_from_manager(&proc_info.exe_name) {
                continue;
            }
            let is_target = profile
                .background
                .target_processes
                .iter()
                .any(|t| t.eq_ignore_ascii_case(&proc_info.exe_name));
            if !is_target {
                continue;
            }

            let already_recorded = self
                .active_backup
                .as_ref()
                .map(|b| b.processes.iter().any(|p| p.pid == proc_info.pid))
                .unwrap_or(false);
            if already_recorded {
                continue;
            }

            if let Some(orig) = get_process_scheduling_state(proc_info.pid) {
                if let Some(ref mut backup) = self.active_backup {
                    let _ = self.rollback_store.record_process(
                        backup,
                        ProcessOriginalState {
                            pid: proc_info.pid,
                            process_name: proc_info.exe_name.clone(),
                            original_affinity_mask: orig.affinity_mask,
                            original_priority_class: orig.priority_class,
                            ecoqos: false,
                        },
                    );
                }

                let bg_prio = if profile.background.lower_background_priority {
                    Some(BELOW_NORMAL_PRIORITY_CLASS_RAW)
                } else {
                    None
                };

                if apply_process_scheduling(proc_info.pid, Some(bg_mask), bg_prio) {
                    let label = format!("{} (PID {})", proc_info.exe_name, proc_info.pid);
                    self.session_bg_moved.push(label);
                    if let Some(ref mut sess) = self.active_session {
                        sess.isolated_background_count = self.session_bg_moved.len();
                    }
                    self.push_log(
                        LogLevel::Ok,
                        format!(
                            "PID {} ({}) moved to cores {}.",
                            proc_info.pid, proc_info.exe_name, bg_range
                        ),
                    );
                }
            }
        }
    }

    fn finish_active_session(&mut self) {
        if let Some(session) = self.active_session.take() {
            let ended_at = Utc::now();
            let duration_secs = (ended_at - session.started_at).num_seconds().max(0) as u64;
            let summary = SessionSummary {
                profile_id: session.profile_id.clone(),
                game_name: session.game_name.clone(),
                executable: session.executable.clone(),
                started_at: session.started_at,
                ended_at,
                duration_secs,
                game_affinity_mask: session.game_affinity_mask,
                background_affinity_mask: session.background_affinity_mask,
                timer_resolution_ms: session.timer_resolution_ms,
                power_plan_switched: session.power_plan_switched,
                background_processes_moved: self.session_bg_moved.clone(),
                peak_daemon_ram_kb: self.peak_ram_kb,
                ai_sidecar_killed: self.session_ai_killed,
            };

            if let Ok(json) = serde_json::to_string_pretty(&summary) {
                let _ = fs::write(&self.last_session_path, json);
            }

            self.push_log(
                LogLevel::Info,
                format!(
                    "Game exited: {} (duration: {}s). Restoring the original system state...",
                    session.game_name, duration_secs
                ),
            );
        }

        let _ = self.extras.end_session();
        let resumed = self.freezer.resume_all();
        if resumed > 0 {
            self.push_log(LogLevel::Ok, format!("{resumed} frozen app(s) resumed."));
        }
        let restored = self.restore_all_defaults();
        self.push_log(
            LogLevel::Ok,
            format!("Full rollback: {restored} changes reverted to Windows defaults."),
        );
    }

    pub fn restore_all_defaults(&mut self) -> usize {
        self.active_session = None;
        self.active_backup = None;
        self.auto_profile = None;
        self.session_bg_moved.clear();
        self.cpu_tracker.clear();
        self.managed_pids.clear();
        self.all_moved.clear();
        self.unmanageable_pids.clear();

        let restored = execute_rollback_with(
            &self.rollback_store,
            |proc_state| {
                let ok = apply_process_scheduling(
                    proc_state.pid,
                    Some(proc_state.original_affinity_mask),
                    Some(proc_state.original_priority_class),
                );
                if proc_state.ecoqos {
                    reset_power_throttling(proc_state.pid);
                }
                ok
            },
            |guid| set_active_power_scheme_guid(guid).is_ok(),
            |val_100ns| set_timer_resolution(val_100ns, false).is_ok(),
        )
        .unwrap_or(0);

        restored
    }

    pub fn build_status(&self) -> DaemonStatus {
        let (game_mask, bg_mask) = match &self.active_session {
            Some(s) => (s.game_affinity_mask, s.background_affinity_mask),
            None => (0, 0),
        };
        let processes = list_running_processes();
        DaemonStatus {
            auto_detect: self.auto_detect,
            isolate_all: self.isolate_all,
            daemon_running: true,
            daemon_pid: std::process::id(),
            daemon_ram_kb: get_current_process_ram_kb(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            active_session: self.active_session.clone(),
            has_pending_rollback: self.rollback_store.has_backup(),
            ai_sidecar_running: is_ai_sidecar_running(&processes),
            core_allocations: self.topology.build_allocation_view(game_mask, bg_mask),
            topology: self.topology.clone(),
        }
    }

    pub fn load_last_session(&self) -> Option<SessionSummary> {
        let raw = fs::read_to_string(&self.last_session_path).ok()?;
        serde_json::from_str(&raw).ok()
    }
}

fn read_bool_setting(path: &std::path::Path, key: &str) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get(key).and_then(|b| b.as_bool()))
        .unwrap_or(true)
}

/// Handles a single IPC request from `boostora-ui` or CLI tools.
pub fn handle_ipc_request(state: &Arc<Mutex<DaemonState>>, req: IpcRequest) -> IpcResponse {
    match req {
        IpcRequest::Ping => IpcResponse::Pong {
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
        IpcRequest::GetStatus => {
            let guard = state.lock().unwrap();
            IpcResponse::Status {
                data: guard.build_status(),
            }
        }
        IpcRequest::GetLogs { limit } => {
            let guard = state.lock().unwrap();
            let max = limit.unwrap_or(100);
            let entries: Vec<_> = guard.logs.iter().rev().take(max).cloned().collect();
            IpcResponse::Logs { entries }
        }
        IpcRequest::ListProfiles => {
            let mut guard = state.lock().unwrap();
            if let Ok(reloaded) = guard.profile_repo.load_all() {
                guard.profiles = reloaded;
            }
            IpcResponse::Profiles {
                profiles: guard.profiles.clone(),
            }
        }
        IpcRequest::SaveProfile { profile } => {
            let mut guard = state.lock().unwrap();
            match guard.profile_repo.save(&profile) {
                Ok(_) => {
                    let id = profile.meta.id.clone();
                    if let Ok(reloaded) = guard.profile_repo.load_all() {
                        guard.profiles = reloaded;
                    }
                    guard.push_log(LogLevel::Ok, format!("Profile '{id}' saved to profiles/{id}.toml."));
                    IpcResponse::ProfileSaved { profile_id: id }
                }
                Err(e) => IpcResponse::Error {
                    message: format!("Error saving profile: {e}"),
                },
            }
        }
        IpcRequest::ToggleProfile {
            profile_id,
            enabled,
        } => {
            let mut guard = state.lock().unwrap();
            if let Some(mut profile) = guard
                .profiles
                .iter()
                .find(|p| p.meta.id == profile_id)
                .cloned()
            {
                profile.meta.enabled = enabled;
                match guard.profile_repo.save(&profile) {
                    Ok(_) => {
                        if let Ok(reloaded) = guard.profile_repo.load_all() {
                            guard.profiles = reloaded;
                        }
                        guard.push_log(
                            LogLevel::Info,
                            format!(
                                "Perfil '{}' {}.",
                                profile_id,
                                if enabled { "ativado" } else { "desativado" }
                            ),
                        );
                        IpcResponse::ProfileSaved { profile_id }
                    }
                    Err(e) => IpcResponse::Error {
                        message: format!("Error updating profile: {e}"),
                    },
                }
            } else {
                IpcResponse::Error {
                    message: format!("Profile '{profile_id}' not found"),
                }
            }
        }
        IpcRequest::RestoreDefaults => {
            let mut guard = state.lock().unwrap();
            let mut count = guard.restore_all_defaults();
            count += guard.ifeo_store.clear_all();
            count += guard.extras.clear_all();
            count += guard.freezer.resume_all();
            guard.push_log(
                LogLevel::Ok,
                format!("Manual restore run by the user ({count} items restored)."),
            );
            IpcResponse::Restored {
                restored_count: count,
                message: format!(
                    "System restored to Windows defaults ({count} changes reverted)."
                ),
            }
        }
        IpcRequest::Shutdown => {
            let mut guard = state.lock().unwrap();
            let mut count = guard.restore_all_defaults();
            count += guard.ifeo_store.clear_all();
            // Só o que era desta sessão (notificações). As preferências de GPU e de ecrã inteiro por jogo
            // ficam: são permanentes e a atualização não as deve desfazer.
            count += guard.extras.end_session();
            count += guard.freezer.resume_all();
            guard.push_log(LogLevel::Info, format!("Shutting down for an update ({count} changes reverted; per-game GPU preferences kept)."));
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(400));
                std::process::exit(0);
            });
            IpcResponse::Restored { restored_count: count, message: "Daemon stopping.".into() }
        }
        IpcRequest::SetIsolateAll { enabled } => {
            let mut guard = state.lock().unwrap();
            guard.isolate_all = enabled;
            guard.save_settings();
            let msg = format!(
                "Moving all background apps to the free cores {}.",
                if enabled { "enabled" } else { "disabled" }
            );
            guard.push_log(LogLevel::Info, msg.clone());
            IpcResponse::Restored { restored_count: 0, message: msg }
        }
        IpcRequest::SetPaused { paused } => {
            let mut guard = state.lock().unwrap();
            if paused {
                guard.bench_pause_until = Some(Instant::now() + std::time::Duration::from_secs(600));
                if guard.active_session.is_some() {
                    guard.finish_active_session();
                }
            } else {
                guard.bench_pause_until = None;
            }
            guard.push_log(LogLevel::Info, if paused { "Boostora paused for a benchmark." } else { "Boostora resumed after a benchmark." });
            IpcResponse::Restored { restored_count: 0, message: String::new() }
        }
        IpcRequest::SetAutoDetect { enabled } => {
            let mut guard = state.lock().unwrap();
            guard.auto_detect = enabled;
            guard.save_settings();
            guard.push_log(
                LogLevel::Info,
                format!("Automatic game detection {}.", if enabled { "enabled" } else { "disabled" }),
            );
            IpcResponse::Restored {
                restored_count: 0,
                message: format!("Automatic game detection {}.", if enabled { "enabled" } else { "disabled" }),
            }
        }
        IpcRequest::GetLastSession => {
            let guard = state.lock().unwrap();
            IpcResponse::LastSession {
                session: guard.load_last_session(),
            }
        }
    }
}

/// Teste ponta-a-ponta com um processo real e descartável (só ele é alterado).
#[cfg(all(test, windows))]
mod live_session_tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    // Os testes mexem em processos reais: correm um de cada vez.
    static LIVE: Mutex<()> = Mutex::new(());

    const PROFILE: &str = r#"
[meta]
id = "busy"
name = "Busy Test"
executable = "boostora_busy_test.exe"
enabled = true

[cpu]
enable_core_isolation = true
reserved_physical_cores = 0
include_smt_threads = true
prefer_p_cores = true
priority = "above_normal"
disable_power_throttling = true

[system]
enable_timer_resolution = false
timer_resolution_ms = 1.0
high_performance_power_plan = false

[background]
isolate_background_apps = false

# Os testes não devem deixar preferências de GPU no registo real do utilizador.
[session]
gpu_high_performance = false
"#;

    #[test]
    fn manages_a_real_process_end_to_end() {
        let _g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("profiles")).unwrap();
        fs::write(dir.path().join("profiles/busy.toml"), PROFILE).unwrap();

        // Cópia de um host com nome único, para nunca apanhar processos reais do utilizador.
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let exe = dir.path().join("boostora_busy_test.exe");
        fs::copy(format!(r"{sys}\System32\WindowsPowerShell\v1.0\powershell.exe"), &exe).unwrap();
        let mut child = Command::new(&exe)
            .args(["-NoProfile", "-Command", "while($true){}"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        std::thread::sleep(Duration::from_millis(1500));

        let mut st = DaemonState::new(dir.path().to_path_buf());
        let expected = compute_affinity_plan(&st.topology, &st.profiles[0].cpu).game_mask;

        st.poll_tick();
        let sess = st.active_session.clone().expect("session should start");
        assert_eq!(sess.pid, pid);
        assert!(!sess.protected, "unexpected anti-cheat: {:?} path {:?}", sess.anti_cheat, sess.game_exe_path);
        assert_eq!(sess.game_affinity_mask, expected);
        assert!(sess.game_exe_path.as_deref().unwrap_or("").ends_with("boostora_busy_test.exe"));
        assert_eq!(get_process_scheduling_state(pid).unwrap().affinity_mask & expected, expected);
        assert_eq!(get_process_scheduling_state(pid).unwrap().priority_class, 0x8000);

        // O jogo "repõe" a própria afinidade: o daemon tem de a corrigir.
        assert!(apply_process_scheduling(pid, Some(1), None));
        std::thread::sleep(Duration::from_millis(400));
        st.poll_tick();
        assert_eq!(get_process_scheduling_state(pid).unwrap().affinity_mask, expected);

        // O jogo tambem baixa a propria prioridade: o daemon repoe a do perfil.
        assert!(apply_process_scheduling(pid, None, Some(0x20)));
        st.poll_tick();
        assert_eq!(get_process_scheduling_state(pid).unwrap().priority_class, 0x8000);

        // Medição de núcleos efetivos: um ciclo infinito ocupa ~1 núcleo.
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(700));
            st.poll_tick();
        }
        let eff = st.active_session.as_ref().unwrap().effective_cores.expect("measurement");
        assert!((0.5..2.0).contains(&eff), "effective cores out of range: {eff}");

        // Fim do jogo -> rollback completo.
        let _ = child.kill();
        let _ = child.wait();
        std::thread::sleep(Duration::from_millis(300));
        st.poll_tick();
        assert!(st.active_session.is_none());
        assert!(!st.rollback_store.has_backup());
        eprintln!("effective cores measured: {eff:.2}");
    }

    #[test]
    fn safe_mode_never_touches_the_game_process() {
        let _g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("profiles")).unwrap();
        let prof = PROFILE
            .replace("boostora_busy_test.exe", "boostora_safe_test.exe")
            .replace("id = \"busy\"", "id = \"safe\"")
            .replace("enabled = true", "enabled = true
anti_cheat_mode = \"safe\"");
        fs::write(dir.path().join("profiles/busy2.toml"), prof).unwrap();

        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let exe = dir.path().join("boostora_safe_test.exe");
        fs::copy(format!(r"{sys}\System32\WindowsPowerShell\v1.0\powershell.exe"), &exe).unwrap();
        let mut child = Command::new(&exe)
            .args(["-NoProfile", "-Command", "while($true){}"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        std::thread::sleep(Duration::from_millis(1500));
        let before = get_process_scheduling_state(pid).unwrap();

        let mut st = DaemonState::new(dir.path().to_path_buf());
        st.poll_tick();
        let sess = st.active_session.clone().expect("session should start");
        assert!(sess.protected);
        assert_eq!(sess.game_affinity_mask, 0);
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(500));
            st.poll_tick();
        }
        let after = get_process_scheduling_state(pid).unwrap();
        assert_eq!(after.affinity_mask, before.affinity_mask);
        assert_eq!(after.priority_class, before.priority_class);
        // Measured from the process list, without ever opening the protected process.
        let eff = st.active_session.as_ref().unwrap().effective_cores.expect("measured without a handle");
        assert!((0.3..=2.0).contains(&eff), "busy loop should use ~1 core, got {eff}");

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn smart_manager_demotes_a_busy_background_process_and_restores_it() {
        let _g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("profiles")).unwrap();
        let prof = PROFILE
            .replace("boostora_busy_test.exe", "boostora_game2_test.exe")
            .replace("id = \"busy\"", "id = \"game2\"");
        fs::write(dir.path().join("profiles/game2.toml"), prof).unwrap();

        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let ps = format!(r"{sys}\System32\WindowsPowerShell\v1.0\powershell.exe");
        let other = tempfile::tempdir().unwrap();
        let spawn = |name: &str| {
            // O "hog" fica noutra pasta: processos na pasta do jogo nao sao geridos.
            let base = if name.contains("hog") { other.path() } else { dir.path() };
            let exe = base.join(name);
            fs::copy(&ps, &exe).unwrap();
            Command::new(&exe)
                .args(["-NoProfile", "-Command", "while($true){}"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut game = spawn("boostora_game2_test.exe");
        let mut hog = spawn("boostora_hog_test.exe");
        std::thread::sleep(Duration::from_millis(1500));
        let hog_pid = hog.id();
        let before = get_process_scheduling_state(hog_pid).unwrap();

        let mut st = DaemonState::new(dir.path().to_path_buf());
        st.poll_tick();
        assert!(st.active_session.is_some());
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(1300));
            st.poll_tick();
        }
        let during = get_process_scheduling_state(hog_pid).unwrap();
        assert_eq!(during.priority_class, BELOW_NORMAL_PRIORITY_CLASS_RAW, "hog should be demoted");
        assert!(st.session_bg_moved.iter().any(|l| l.contains("boostora_hog_test.exe")));
        let game_pid = game.id();
        assert_ne!(
            get_process_scheduling_state(game_pid).unwrap().priority_class,
            BELOW_NORMAL_PRIORITY_CLASS_RAW
        );

        let _ = game.kill();
        let _ = game.wait();
        std::thread::sleep(Duration::from_millis(300));
        st.poll_tick();
        let after = get_process_scheduling_state(hog_pid).unwrap();
        assert_eq!(after.priority_class, before.priority_class, "priority restored");
        assert_eq!(after.affinity_mask, before.affinity_mask, "affinity restored");
        let _ = hog.kill();
        let _ = hog.wait();
    }
}
