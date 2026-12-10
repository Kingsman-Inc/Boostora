pub mod anticheat;
pub mod ipc;
pub mod profile;
pub mod topology;

pub const PIPE_NAME: &str = r"\\.\pipe\BoostoraDaemon";
pub const STATE_BACKUP_FILE: &str = "state_backup.json";
pub const LAST_SESSION_FILE: &str = "last_session.json";
pub const AI_SIDECAR_EXE: &str = "boostora-ai.exe";
