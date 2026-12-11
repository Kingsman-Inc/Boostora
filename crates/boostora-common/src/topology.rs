use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoreKind {
    /// High-performance core (Intel P-Core or standard non-hybrid core).
    Performance,
    /// Efficiency core (Intel E-Core).
    Efficiency,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoreRole {
    /// Idle / unassigned (normal OS scheduling).
    Idle,
    /// Reserved for the active game process.
    Game,
    /// Assigned to background processes (Discord, browsers, launchers).
    Background,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhysicalCoreInfo {
    /// Zero-based physical core index.
    pub physical_id: usize,
    /// Logical processor indices (bit positions in affinity mask) belonging to this physical core.
    pub logical_ids: Vec<usize>,
    /// Efficiency class reported by Windows (higher = faster on Intel hybrid).
    pub efficiency_class: u8,
    /// Classified core type (P-Core vs E-Core).
    pub kind: CoreKind,
    /// L3 cache / CCD cluster index (0, 1, ... useful on multi-CCD AMD Ryzen).
    pub ccd_index: usize,
    /// Whether this physical core has SMT / Hyper-Threading enabled (>1 logical thread).
    pub has_smt: bool,
    /// Windows processor group (0 on PCs with up to 64 logical processors). Affinity masks only
    /// work inside one group, so Boostora only schedules group 0 but still reports every group.
    #[serde(default)]
    pub processor_group: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CpuTopology {
    pub cpu_name: String,
    pub total_physical_cores: usize,
    pub total_logical_processors: usize,
    pub p_core_count: usize,
    pub e_core_count: usize,
    pub ccd_count: usize,
    pub is_hybrid: bool,
    pub cores: Vec<PhysicalCoreInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CoreAllocationView {
    pub logical_id: usize,
    pub physical_id: usize,
    pub kind: CoreKind,
    pub ccd_index: usize,
    pub is_smt_sibling: bool,
    pub role: CoreRole,
}

impl CpuTopology {
    /// Builds a per-logical-processor view annotated with current Game / Background / Idle roles
    /// based on the active affinity bitmasks.
    pub fn build_allocation_view(&self, game_mask: usize, bg_mask: usize) -> Vec<CoreAllocationView> {
        let mut views = Vec::with_capacity(self.total_logical_processors);
        for core in &self.cores {
            for (idx, &logical_id) in core.logical_ids.iter().enumerate() {
                let bit = if core.processor_group == 0 {
                    1usize.checked_shl(logical_id as u32).unwrap_or(0)
                } else {
                    0
                };
                let role = if game_mask != 0 && (game_mask & bit) != 0 {
                    CoreRole::Game
                } else if bg_mask != 0 && (bg_mask & bit) != 0 {
                    CoreRole::Background
                } else {
                    CoreRole::Idle
                };
                views.push(CoreAllocationView {
                    logical_id,
                    physical_id: core.physical_id,
                    kind: core.kind,
                    ccd_index: core.ccd_index,
                    is_smt_sibling: idx > 0,
                    role,
                });
            }
        }
        views.sort_by_key(|v| v.logical_id);
        views
    }
}
