//! Transactional Rollback Manager (`state_backup.json`).
//!
//! Before Boostora mutates ANY process affinity, process priority, timer resolution,
//! or Windows power plan, the original state is recorded and atomically persisted
//! to `state_backup.json`.
//!
//! If the game exits normally, the user clicks "Restaurar Sistema ao Padrão", or
//! the daemon restarts after an unexpected crash/power-loss, all recorded settings
//! are restored and the backup file is cleanly removed.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RollbackError {
    #[error("I/O error accessing rollback state: {0}")]
    Io(#[from] std::io::Error),
    #[error("Serialization error in rollback state: {0}")]
    Serde(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProcessOriginalState {
    pub pid: u32,
    pub process_name: String,
    pub original_affinity_mask: usize,
    pub original_priority_class: u32,
    /// `true` se pusemos o processo em modo de eficiência (EcoQoS); é reposto no rollback.
    #[serde(default)]
    pub ecoqos: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SystemStateBackup {
    pub created_at: DateTime<Utc>,
    pub active_profile_id: String,
    pub active_game_pid: u32,
    pub original_power_scheme_guid: Option<String>,
    pub timer_resolution_modified: bool,
    pub requested_timer_100ns: Option<u32>,
    pub processes: Vec<ProcessOriginalState>,
}

/// Manages atomic persistence and recovery of `state_backup.json`.
#[derive(Debug, Clone)]
pub struct RollbackStore {
    path: PathBuf,
}

impl RollbackStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns true if an active backup file exists on disk.
    pub fn has_backup(&self) -> bool {
        self.path.exists()
    }

    /// Loads an existing backup from disk (returns `Ok(None)` if no backup exists).
    pub fn load(&self) -> Result<Option<SystemStateBackup>, RollbackError> {
        if !self.path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&self.path)?;
        let backup: SystemStateBackup = serde_json::from_str(&raw)?;
        Ok(Some(backup))
    }

    /// Atomically writes `state_backup.json` using a temporary sibling file + rename.
    pub fn save(&self, backup: &SystemStateBackup) -> Result<(), RollbackError> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let serialized = serde_json::to_string_pretty(backup)?;
        let tmp_path = self.path.with_extension("json.tmp");
        fs::write(&tmp_path, serialized)?;
        fs::rename(&tmp_path, &self.path)?;
        Ok(())
    }

    /// Records a new process's original state if it hasn't been recorded yet (idempotent per PID).
    pub fn record_process(
        &self,
        backup: &mut SystemStateBackup,
        entry: ProcessOriginalState,
    ) -> Result<(), RollbackError> {
        if !backup.processes.iter().any(|p| p.pid == entry.pid) {
            backup.processes.push(entry);
            self.save(backup)?;
        }
        Ok(())
    }

    /// Removes `state_backup.json` after a successful rollback.
    pub fn clear(&self) -> Result<(), RollbackError> {
        if self.path.exists() {
            fs::remove_file(&self.path)?;
        }
        Ok(())
    }
}

/// Executes a transactional rollback using caller-provided restoration callbacks.
/// Separating the restoration side effects makes the transactional logic 100% unit-testable.
pub fn execute_rollback_with<FProc, FPower, FTimer>(
    store: &RollbackStore,
    mut restore_process: FProc,
    mut restore_power: FPower,
    mut restore_timer: FTimer,
) -> Result<usize, RollbackError>
where
    FProc: FnMut(&ProcessOriginalState) -> bool,
    FPower: FnMut(&str) -> bool,
    FTimer: FnMut(u32) -> bool,
{
    let Some(backup) = store.load()? else {
        return Ok(0);
    };

    let mut restored_items = 0usize;

    // 1. Restore all modified processes in reverse order.
    for proc_state in backup.processes.iter().rev() {
        if restore_process(proc_state) {
            restored_items += 1;
        }
    }

    // 2. Restore Windows timer resolution if modified.
    if backup.timer_resolution_modified {
        if let Some(val_100ns) = backup.requested_timer_100ns {
            if restore_timer(val_100ns) {
                restored_items += 1;
            }
        }
    }

    // 3. Restore original Windows power scheme GUID.
    if let Some(ref guid) = backup.original_power_scheme_guid {
        if restore_power(guid) {
            restored_items += 1;
        }
    }

    store.clear()?;
    Ok(restored_items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn transactional_save_record_and_rollback() {
        let dir = tempdir().unwrap();
        let store = RollbackStore::new(dir.path().join("state_backup.json"));
        assert!(!store.has_backup());

        let mut backup = SystemStateBackup {
            created_at: Utc::now(),
            active_profile_id: "ets2".into(),
            active_game_pid: 4242,
            original_power_scheme_guid: Some("381b4222-f694-41f0-9685-ff5bb260df2e".into()),
            timer_resolution_modified: true,
            requested_timer_100ns: Some(10_000),
            processes: vec![],
        };
        store.save(&backup).unwrap();
        assert!(store.has_backup());

        // Record same PID twice — must remain idempotent and keep original mask.
        store
            .record_process(
                &mut backup,
                ProcessOriginalState {
                    pid: 14202,
                    process_name: "discord.exe".into(),
                    original_affinity_mask: 0xFFFF,
                    original_priority_class: 0x20,
                    ecoqos: false,
                },
            )
            .unwrap();
        store
            .record_process(
                &mut backup,
                ProcessOriginalState {
                    pid: 14202,
                    process_name: "discord.exe".into(),
                    original_affinity_mask: 0xFF00, // should be ignored!
                    original_priority_class: 0x4000,
                    ecoqos: false,
                },
            )
            .unwrap();

        let reloaded = store.load().unwrap().unwrap();
        assert_eq!(reloaded.processes.len(), 1);
        assert_eq!(reloaded.processes[0].original_affinity_mask, 0xFFFF);

        // Execute rollback and verify callbacks receive exact original state.
        let mut restored_pids = Vec::new();
        let mut restored_guid = None;
        let mut restored_timer = None;

        let count = execute_rollback_with(
            &store,
            |p| {
                restored_pids.push((p.pid, p.original_affinity_mask));
                true
            },
            |g| {
                restored_guid = Some(g.to_string());
                true
            },
            |t| {
                restored_timer = Some(t);
                true
            },
        )
        .unwrap();

        assert_eq!(count, 3);
        assert_eq!(restored_pids, vec![(14202, 0xFFFF)]);
        assert_eq!(
            restored_guid.as_deref(),
            Some("381b4222-f694-41f0-9685-ff5bb260df2e")
        );
        assert_eq!(restored_timer, Some(10_000));
        assert!(!store.has_backup());
    }
}
