//! Declarative Game Profile Loader (`.toml` files in `profiles/`).

use boostora_common::profile::{GameProfile, ProfileError};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProfileLoaderError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Profile error in {path}: {source}")]
    Profile {
        path: String,
        #[source]
        source: ProfileError,
    },
}

#[derive(Debug, Clone)]
pub struct ProfileRepository {
    dir: PathBuf,
}

impl ProfileRepository {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Loads all valid `.toml` game profiles from the repository directory.
    pub fn load_all(&self) -> Result<Vec<GameProfile>, ProfileLoaderError> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut profiles = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("toml") {
                let raw = fs::read_to_string(&path)?;
                let profile = GameProfile::from_toml_str(&raw).map_err(|source| {
                    ProfileLoaderError::Profile {
                        path: path.display().to_string(),
                        source,
                    }
                })?;
                profiles.push(profile);
            }
        }
        profiles.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
        Ok(profiles)
    }

    /// Saves (creates or updates) a profile `<meta.id>.toml`.
    pub fn save(&self, profile: &GameProfile) -> Result<PathBuf, ProfileLoaderError> {
        fs::create_dir_all(&self.dir)?;
        let safe_id: String = profile
            .meta
            .id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        let path = self.dir.join(format!("{safe_id}.toml"));
        let toml_text = profile
            .to_toml_string()
            .map_err(|source| ProfileLoaderError::Profile {
                path: path.display().to_string(),
                source,
            })?;
        fs::write(&path, toml_text)?;
        Ok(path)
    }

    /// Finds an enabled profile matching a running executable name (case-insensitive).
    pub fn match_executable<'a>(
        profiles: &'a [GameProfile],
        exe_name: &str,
    ) -> Option<&'a GameProfile> {
        profiles
            .iter()
            .find(|p| p.meta.enabled && p.meta.executable.eq_ignore_ascii_case(exe_name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boostora_common::profile::ProcessPrioritySetting;
    use tempfile::tempdir;

    #[test]
    fn parses_bundled_profiles_successfully() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let profiles_dir = manifest_dir.join("..").join("..").join("profiles");
        let repo = ProfileRepository::new(&profiles_dir);
        let profiles = repo.load_all().expect("bundled profiles should parse");

        assert!(profiles.len() >= 3);
        let ets2 = ProfileRepository::match_executable(&profiles, "EUROTRUCKS2.EXE")
            .expect("ets2 profile must match case-insensitively");
        assert_eq!(ets2.meta.id, "ets2");
        // 0 = todos os P-Cores (o perfil já não limita o jogo a 4 núcleos).
        assert_eq!(ets2.cpu.reserved_physical_cores, 0);
        assert!(ets2.cpu.disable_power_throttling);
        assert_eq!(ets2.cpu.priority, ProcessPrioritySetting::High);

        let rl = ProfileRepository::match_executable(&profiles, "RocketLeague.exe")
            .expect("rocket_league profile must match");
        assert_eq!(rl.system.timer_resolution_ms, 0.5);
        assert!(!rl.cpu.include_smt_threads);

        let gtav = ProfileRepository::match_executable(&profiles, "gta5.exe")
            .expect("gtav_legacy profile must match");
        assert_eq!(gtav.meta.id, "gtav_legacy");
    }

    #[test]
    fn rejects_invalid_timer_resolution() {
        let bad_toml = r#"
[meta]
id = "broken"
name = "Broken"
executable = "broken.exe"
enabled = true

[cpu]
reserved_physical_cores = 4

[system]
enable_timer_resolution = true
timer_resolution_ms = 0.01
high_performance_power_plan = true
"#;
        let err = GameProfile::from_toml_str(bad_toml).unwrap_err();
        assert!(err.to_string().contains("timer_resolution_ms"));
    }

    #[test]
    fn roundtrip_save_and_reload_profile() {
        let dir = tempdir().unwrap();
        let repo = ProfileRepository::new(dir.path());
        let toml_str = include_str!("../../../profiles/ets2.toml");
        let mut profile = GameProfile::from_toml_str(toml_str).unwrap();
        profile.cpu.reserved_physical_cores = 6;
        repo.save(&profile).unwrap();

        let reloaded = repo.load_all().unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].cpu.reserved_physical_cores, 6);
    }
}
