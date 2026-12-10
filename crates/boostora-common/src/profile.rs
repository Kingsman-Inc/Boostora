use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("TOML parse error: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("TOML serialize error: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("Validation error: {0}")]
    Validation(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GameProfile {
    pub meta: ProfileMeta,
    pub cpu: CpuIsolationConfig,
    pub system: SystemTweaksConfig,
    #[serde(default)]
    pub background: BackgroundConfig,
    #[serde(default)]
    pub config_analysis: ConfigAnalysisHints,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProfileMeta {
    pub id: String,
    pub name: String,
    pub executable: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    /// Como tratar o processo do jogo quando há anti-cheat (auto / safe / full).
    #[serde(default)]
    pub anti_cheat_mode: crate::anticheat::AntiCheatMode,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CpuIsolationConfig {
    /// Whether to apply CPU affinity isolation for this game.
    #[serde(default = "default_true")]
    pub enable_core_isolation: bool,
    /// Number of physical cores (preferring P-Cores / first CCD) to reserve for the game.
    /// 0 means "all P-Cores" or half of available physical cores.
    #[serde(default = "default_game_cores")]
    pub reserved_physical_cores: usize,
    /// Whether to include SMT/Hyper-Threading sibling threads of the reserved physical cores.
    #[serde(default = "default_true")]
    pub include_smt_threads: bool,
    /// Prefer Intel P-Cores (EfficiencyClass > 0) or first AMD CCD.
    #[serde(default = "default_true")]
    pub prefer_p_cores: bool,
    /// Process priority class: "high", "above_normal", "normal".
    #[serde(default = "default_priority")]
    pub priority: ProcessPrioritySetting,
    /// Impede o Windows de aplicar EcoQoS / power throttling ao jogo (evita que motores antigos,
    /// sem sinalização de QoS, sejam empurrados para E-Cores em CPUs híbridos).
    #[serde(default = "default_true")]
    pub disable_power_throttling: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProcessPrioritySetting {
    High,
    AboveNormal,
    Normal,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SystemTweaksConfig {
    /// Enable Windows timer resolution adjustment during gameplay.
    #[serde(default = "default_true")]
    pub enable_timer_resolution: bool,
    /// Desired timer resolution in milliseconds (0.5 or 1.0).
    #[serde(default = "default_timer_ms")]
    pub timer_resolution_ms: f64,
    /// Switch to High Performance power plan while game is active.
    #[serde(default = "default_true")]
    pub high_performance_power_plan: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackgroundConfig {
    /// Push background apps (browsers, Discord, launchers) to remaining cores / E-Cores.
    #[serde(default = "default_true")]
    pub isolate_background_apps: bool,
    /// Lower priority of matched background processes to Below Normal during gameplay.
    #[serde(default)]
    pub lower_background_priority: bool,
    /// Gestor inteligente: durante o jogo, deteta processos que gastam CPU e põe-nos nos E-Cores,
    /// em modo de eficiência e com prioridade baixa (nunca toca no jogo).
    #[serde(default = "default_true")]
    pub dynamic_manager: bool,
    /// Additional executable names to treat as background processes.
    #[serde(default = "default_background_targets")]
    pub target_processes: Vec<String>,
}

impl Default for BackgroundConfig {
    fn default() -> Self {
        Self {
            isolate_background_apps: true,
            lower_background_priority: false,
            dynamic_manager: true,
            target_processes: default_background_targets(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ConfigAnalysisHints {
    /// Typical config file path (may contain %USERPROFILE% / %DOCUMENTS% placeholders).
    #[serde(default)]
    pub config_path_hint: String,
    /// Config format: "cfg", "ini", "xml".
    #[serde(default)]
    pub config_format: String,
    /// Curated tips & recommended key/value checks for offline AI diagnostics.
    #[serde(default)]
    pub tips: Vec<ConfigTip>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConfigTip {
    pub key: String,
    pub recommended_value: String,
    pub reason: String,
}

fn default_true() -> bool {
    true
}
fn default_game_cores() -> usize {
    // 0 = todos os P-Cores (híbridos) ou metade dos núcleos físicos (restantes CPUs).
    0
}
fn default_priority() -> ProcessPrioritySetting {
    ProcessPrioritySetting::High
}
fn default_timer_ms() -> f64 {
    1.0
}
fn default_background_targets() -> Vec<String> {
    vec![
        "discord.exe".into(),
        "chrome.exe".into(),
        "msedge.exe".into(),
        "firefox.exe".into(),
        "brave.exe".into(),
        "opera.exe".into(),
        "steamwebhelper.exe".into(),
        "epicgameslauncher.exe".into(),
        "spotify.exe".into(),
        "obs64.exe".into(),
    ]
}

impl GameProfile {
    pub fn from_toml_str(input: &str) -> Result<Self, ProfileError> {
        let profile: Self = toml::from_str(input)?;
        profile.validate()?;
        Ok(profile)
    }

    pub fn to_toml_string(&self) -> Result<String, ProfileError> {
        self.validate()?;
        Ok(toml::to_string_pretty(self)?)
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.meta.id.trim().is_empty() {
            return Err(ProfileError::Validation("meta.id cannot be empty".into()));
        }
        if self.meta.executable.trim().is_empty() {
            return Err(ProfileError::Validation(
                "meta.executable cannot be empty".into(),
            ));
        }
        if !(0.5..=15.6).contains(&self.system.timer_resolution_ms) {
            return Err(ProfileError::Validation(format!(
                "system.timer_resolution_ms ({}) must be between 0.5 and 15.6 ms",
                self.system.timer_resolution_ms
            )));
        }
        Ok(())
    }
}
