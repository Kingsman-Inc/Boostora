use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::profile::GameProfile;
use crate::topology::{CoreAllocationView, CpuTopology};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum LogLevel {
    Ok,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransparencyLogEntry {
    pub id: u64,
    pub timestamp: DateTime<Utc>,
    pub level: LogLevel,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActiveSessionInfo {
    pub profile_id: String,
    pub game_name: String,
    pub executable: String,
    pub pid: u32,
    pub started_at: DateTime<Utc>,
    pub game_affinity_mask: usize,
    pub background_affinity_mask: usize,
    pub timer_resolution_ms: Option<f64>,
    pub power_plan_switched: bool,
    pub isolated_background_count: usize,
    /// Núcleos lógicos realmente ocupados pelo jogo (1.0 = um núcleo a 100%), média suavizada.
    #[serde(default)]
    pub effective_cores: Option<f32>,
    /// Caminho completo do executável do jogo (usado para detetar DLSS/FSR/XeSS).
    #[serde(default)]
    pub game_exe_path: Option<String>,
    /// `true` quando o processo do jogo não é tocado (anti-cheat detetado ou modo seguro).
    #[serde(default)]
    pub protected: bool,
    /// Sinais de anti-cheat encontrados.
    #[serde(default)]
    pub anti_cheat: Vec<String>,
    /// `true` quando o jogo não tem perfil e o Boostora criou um automático (não guardado).
    #[serde(default)]
    pub auto_profile: bool,
    /// Apps suspensas durante o jogo (Congelar apps).
    #[serde(default)]
    pub frozen_count: usize,
    /// Notificações do Windows silenciadas durante a sessão.
    #[serde(default)]
    pub notifications_silenced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionSummary {
    pub profile_id: String,
    pub game_name: String,
    pub executable: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub duration_secs: u64,
    pub game_affinity_mask: usize,
    pub background_affinity_mask: usize,
    pub timer_resolution_ms: Option<f64>,
    pub power_plan_switched: bool,
    pub background_processes_moved: Vec<String>,
    pub peak_daemon_ram_kb: u64,
    pub ai_sidecar_killed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DaemonStatus {
    /// Deteção automática de jogos sem perfil.
    #[serde(default = "default_true")]
    pub auto_detect: bool,
    /// Move all background apps to the free cores (not only the profile's target list).
    #[serde(default = "default_true")]
    pub isolate_all: bool,
    pub daemon_running: bool,
    pub daemon_pid: u32,
    pub daemon_ram_kb: u64,
    pub uptime_secs: u64,
    pub active_session: Option<ActiveSessionInfo>,
    pub has_pending_rollback: bool,
    pub ai_sidecar_running: bool,
    pub topology: CpuTopology,
    pub core_allocations: Vec<CoreAllocationView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecommendationSeverity {
    High,
    Medium,
    Low,
    Info,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AiRecommendation {
    pub title: String,
    pub severity: RecommendationSeverity,
    pub category: String,
    pub current_value: Option<String>,
    pub recommended_value: Option<String>,
    pub explanation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AiDiagnosticReport {
    pub generated_at: DateTime<Utc>,
    pub engine_mode: String,
    pub target_game: String,
    pub summary: String,
    pub recommendations: Vec<AiRecommendation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    GetStatus,
    GetLogs { limit: Option<usize> },
    ListProfiles,
    SaveProfile { profile: GameProfile },
    ToggleProfile { profile_id: String, enabled: bool },
    RestoreDefaults,
    GetLastSession,
    SetAutoDetect { enabled: bool },
    /// Move every background app to the cores the game does not use.
    SetIsolateAll { enabled: bool },
    /// Revert every change to the Windows defaults and exit (used before an update).
    Shutdown,
    /// Benchmark baseline: while paused the daemon applies nothing to games (and undoes the active
    /// session). Never saved: it also expires by itself after 10 minutes.
    SetPaused { paused: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong { version: String },
    Status { data: DaemonStatus },
    Logs { entries: Vec<TransparencyLogEntry> },
    Profiles { profiles: Vec<GameProfile> },
    ProfileSaved { profile_id: String },
    Restored { restored_count: usize, message: String },
    LastSession { session: Option<SessionSummary> },
    Error { message: String },
}

fn default_true() -> bool {
    true
}
