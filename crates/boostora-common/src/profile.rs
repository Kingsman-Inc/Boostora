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
    #[serde(default)]
    pub session: SessionConfig,
}

/// Extras por jogo no registo do utilizador (ver `boostora-daemon::session_extras`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionConfig {
    /// Pede ao Windows para usar a GPU de alto desempenho neste jogo (próximo arranque).
    #[serde(default = "default_true")]
    pub gpu_high_performance: bool,
    /// Desliga as otimizações de ecrã inteiro deste jogo (próximo arranque).
    #[serde(default)]
    pub disable_fullscreen_optimizations: bool,
    /// Silencia as notificações do Windows enquanto o jogo corre.
    #[serde(default)]
    pub silence_notifications: bool,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self { gpu_high_performance: true, disable_fullscreen_optimizations: false, silence_notifications: false }
    }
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
    /// Congela (suspende) durante o jogo os processos de `freeze_processes`. Desligado por defeito.
    #[serde(default)]
    pub freeze_background: bool,
    /// Nomes de executáveis a congelar (ex.: chrome.exe). Nunca o jogo, o sistema nem anti-cheats.
    #[serde(default)]
    pub freeze_processes: Vec<String>,
}

impl Default for BackgroundConfig {
    fn default() -> Self {
        Self {
            isolate_background_apps: true,
            lower_background_priority: false,
            dynamic_manager: true,
            target_processes: default_background_targets(),
            freeze_background: false,
            freeze_processes: Vec::new(),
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

/// Plain file name of a program: letters, digits, `.`, `_`, `-`, space; no folders, ends in `.exe`.
fn is_exe_name(n: &str) -> bool {
    let l = n.to_ascii_lowercase();
    (5..=64).contains(&l.len())
        && l.ends_with(".exe")
        && !l.starts_with('.')
        && !l.contains("..")
        && l.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' '))
}

impl GameProfile {
    /// Extra checks for a profile that came from somewhere else (a shared file). A profile from a
    /// stranger must not be able to point at folders, flood the lists or carry huge text.
    pub fn check_imported(&self) -> Result<(), ProfileError> {
        let bad = |m: &str| Err(ProfileError::Validation(m.to_string()));
        let id = &self.meta.id;
        if id.is_empty() || id.len() > 48 || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
            return bad("meta.id must be 1-48 characters: a-z, 0-9, _ or -");
        }
        if !is_exe_name(&self.meta.executable) {
            return bad("meta.executable must be a plain program name like game.exe (no folders)");
        }
        if self.meta.name.len() > 80 || self.meta.engine.len() > 40 || self.meta.author.len() > 60 || self.meta.description.len() > 600 {
            return bad("a text field in meta is too long");
        }
        let lists = [&self.background.target_processes, &self.background.freeze_processes];
        for l in lists {
            if l.len() > 60 {
                return bad("too many process names in a list (max 60)");
            }
            if l.iter().any(|n| !is_exe_name(n)) {
                return bad("process lists may only hold plain program names like chrome.exe");
            }
        }
        let c = &self.config_analysis;
        if c.config_path_hint.len() > 260 || c.config_path_hint.contains("..") || c.config_format.len() > 12 {
            return bad("config_analysis path or format is not valid");
        }
        if c.tips.len() > 60 || c.tips.iter().any(|t| t.key.len() > 120 || t.recommended_value.len() > 120 || t.reason.len() > 400) {
            return bad("config_analysis tips are too many or too long");
        }
        Ok(())
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;

    fn base() -> GameProfile {
        GameProfile::from_toml_str("[meta]\nid = \"my-game\"\nname = \"My game\"\nexecutable = \"game.exe\"\n[cpu]\n[system]\n").unwrap()
    }

    #[test]
    fn plain_profile_passes() {
        assert!(base().check_imported().is_ok());
    }

    #[test]
    fn folders_and_odd_names_are_rejected() {
        for bad in ["..\\evil.exe", "C:\\x\\a.exe", "a/b.exe", "game.bat", "game", ".exe", "a;b.exe"] {
            let mut p = base();
            p.meta.executable = bad.into();
            assert!(p.check_imported().is_err(), "{bad}");
        }
        let mut p = base();
        p.meta.id = "../x".into();
        assert!(p.check_imported().is_err());
    }

    #[test]
    fn lists_must_be_plain_names_and_short() {
        let mut p = base();
        p.background.freeze_processes = vec!["C:\\Windows\\x.exe".into()];
        assert!(p.check_imported().is_err());
        let mut p = base();
        p.background.target_processes = (0..61).map(|i| format!("a{i}.exe")).collect();
        assert!(p.check_imported().is_err());
        let mut p = base();
        p.config_analysis.config_path_hint = "%USERPROFILE%\\..\\..\\x".into();
        assert!(p.check_imported().is_err());
    }
}
