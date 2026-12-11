//! CPU Topology Detection & Affinity Bitmask Computation.
//!
//! Uses `GetLogicalProcessorInformationEx` on Windows to detect:
//! - Physical cores and SMT/Hyper-Threading siblings (`RelationProcessorCore`)
//! - Intel hybrid P-Cores vs E-Cores (`EfficiencyClass`)
//! - AMD Ryzen CCD / L3 cache clusters (`RelationCache`, Level 3)
//!
//! Also provides pure, deterministic affinity bitmask generators that never
//! produce an empty mask and always leave at least one core for background OS tasks.

use boostora_common::profile::CpuIsolationConfig;
use boostora_common::topology::{CoreKind, CpuTopology, PhysicalCoreInfo};

/// Computed affinity bitmasks for a game session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AffinityPlan {
    /// Bitmask of logical processors reserved for the game process.
    pub game_mask: usize,
    /// Bitmask of logical processors assigned to background processes (browsers, Discord, etc.).
    pub background_mask: usize,
}

impl AffinityPlan {
    /// Formats a bitmask as a human-readable logical processor range string (e.g. `"0-7"` or `"8-15"`).
    pub fn format_mask_ranges(mask: usize) -> String {
        let mut ranges: Vec<String> = Vec::new();
        let mut start: Option<usize> = None;
        let bits = usize::BITS as usize;

        for bit in 0..bits {
            let set = (mask & (1usize << bit)) != 0;
            match (start, set) {
                (None, true) => start = Some(bit),
                (Some(s), false) => {
                    if s == bit - 1 {
                        ranges.push(format!("{s}"));
                    } else {
                        ranges.push(format!("{s}-{}", bit - 1));
                    }
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            if s == bits - 1 {
                ranges.push(format!("{s}"));
            } else {
                ranges.push(format!("{s}-{}", bits - 1));
            }
        }
        if ranges.is_empty() {
            "none".to_string()
        } else {
            ranges.join(", ")
        }
    }
}

/// Computes the game and background CPU affinity bitmasks for a given topology and profile config.
///
/// Strategy:
/// 1. Order candidate physical cores:
///    - If `prefer_p_cores` is true: P-Cores first (highest `efficiency_class`), then CCD 0 before CCD 1, then lowest `physical_id`.
///    - Otherwise: lowest `ccd_index`, then lowest `physical_id`.
/// 2. Reserve `reserved_physical_cores` (clamped so at least 1 physical core remains for background tasks
///    when the CPU has >= 2 physical cores).
/// 3. For each reserved physical core, include either all logical threads (`include_smt_threads = true`)
///    or only the primary thread (`logical_ids[0]`, `include_smt_threads = false`).
/// 4. Assign all remaining physical cores (preferring E-Cores / secondary CCD) to `background_mask`.
///    Never returns a zero mask if any logical processors exist.
pub fn compute_affinity_plan(topology: &CpuTopology, cfg: &CpuIsolationConfig) -> AffinityPlan {
    if topology.cores.is_empty() {
        return AffinityPlan {
            game_mask: 1,
            background_mask: 1,
        };
    }

    let mut ordered_cores = topology.cores.clone();
    ordered_cores.sort_by(|a, b| {
        if cfg.prefer_p_cores {
            b.efficiency_class
                .cmp(&a.efficiency_class)
                .then_with(|| a.ccd_index.cmp(&b.ccd_index))
                .then_with(|| a.physical_id.cmp(&b.physical_id))
        } else {
            a.ccd_index
                .cmp(&b.ccd_index)
                .then_with(|| a.physical_id.cmp(&b.physical_id))
        }
    });

    let total_phys = ordered_cores.len();
    let requested = if cfg.reserved_physical_cores == 0 {
        // Default: use all P-Cores on hybrid CPUs, or half the physical cores (at least 1).
        if topology.is_hybrid && topology.p_core_count > 0 {
            topology.p_core_count
        } else {
            (total_phys / 2).max(1)
        }
    } else {
        cfg.reserved_physical_cores
    };

    // Always leave at least 1 physical core for background processes when total_phys >= 2.
    let max_reservable = if total_phys >= 2 { total_phys - 1 } else { 1 };
    let reserved_count = requested.clamp(1, max_reservable);

    let (game_cores, bg_cores) = ordered_cores.split_at(reserved_count);

    let mut game_mask: usize = 0;
    for core in game_cores.iter().filter(|c| c.processor_group == 0) {
        if cfg.include_smt_threads {
            for &lp in &core.logical_ids {
                if lp < usize::BITS as usize {
                    game_mask |= 1usize << lp;
                }
            }
        } else if let Some(&primary_lp) = core.logical_ids.first() {
            if primary_lp < usize::BITS as usize {
                game_mask |= 1usize << primary_lp;
            }
        }
    }

    let mut background_mask: usize = 0;
    for core in bg_cores.iter().filter(|c| c.processor_group == 0) {
        for &lp in &core.logical_ids {
            if lp < usize::BITS as usize {
                background_mask |= 1usize << lp;
            }
        }
    }

    // Fallback: on single-core systems, both masks share the single core.
    if background_mask == 0 {
        background_mask = game_mask;
    }

    AffinityPlan {
        game_mask,
        background_mask,
    }
}

/// Detects the current machine's CPU topology using Windows `GetLogicalProcessorInformationEx`.
#[cfg(windows)]
pub fn detect_cpu_topology() -> CpuTopology {
    use std::collections::BTreeMap;
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::System::Threading::{GetActiveProcessorCount, GetActiveProcessorGroupCount};
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx,
        RelationCache, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };

    // Windows splits PCs with more than 64 logical processors into "processor groups".
    // Give every logical processor a machine-wide index (group 0 keeps 0..n-1, so masks still match).
    let group_count = unsafe { GetActiveProcessorGroupCount() } as usize;
    let mut group_offset: Vec<usize> = Vec::with_capacity(group_count.max(1));
    let mut acc = 0usize;
    for g in 0..group_count.max(1) {
        group_offset.push(acc);
        acc += unsafe { GetActiveProcessorCount(g as u16) } as usize;
    }

    let cpu_name = read_cpu_brand_name().unwrap_or_else(|| "Unknown Windows CPU".to_string());

    // Helper to query variable-size buffer from GetLogicalProcessorInformationEx.
    let query_relation = |relation| -> Vec<u8> {
        let mut len: u32 = 0;
        let _ = unsafe { GetLogicalProcessorInformationEx(relation, None, &mut len) };
        if len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; len as usize];
        let ok = unsafe {
            GetLogicalProcessorInformationEx(
                relation,
                Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
                &mut len,
            )
        };
        if ok.is_err() {
            // Retry once in case buffer grew (ERROR_INSUFFICIENT_BUFFER)
            if windows::core::Error::from_win32().code() == ERROR_INSUFFICIENT_BUFFER.to_hresult()
            {
                buf.resize(len as usize, 0);
                let _ = unsafe {
                    GetLogicalProcessorInformationEx(
                        relation,
                        Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
                        &mut len,
                    )
                };
            }
        }
        buf.truncate(len as usize);
        buf
    };

    // 1. Collect L3 cache masks to identify AMD Ryzen CCDs / cache clusters.
    let cache_buf = query_relation(RelationCache);
    let mut l3_masks: Vec<(u16, usize)> = Vec::new();
    let mut offset = 0usize;
    while offset + std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() <= cache_buf.len()
    {
        let info = unsafe {
            &*(cache_buf.as_ptr().add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX)
        };
        if info.Size == 0 {
            break;
        }
        let cache = unsafe { &info.Anonymous.Cache };
        if cache.Level == 3 {
            let gm = unsafe { cache.Anonymous.GroupMask };
            let key = (gm.Group, gm.Mask);
            if gm.Mask != 0 && !l3_masks.contains(&key) {
                l3_masks.push(key);
            }
        }
        offset += info.Size as usize;
    }

    // 2. Collect physical cores, SMT siblings, and EfficiencyClass (P-Core vs E-Core).
    let core_buf = query_relation(RelationProcessorCore);
    let mut raw_cores: Vec<(Vec<usize>, u8, usize, u16)> = Vec::new();
    let mut max_eff: u8 = 0;
    let mut min_eff: u8 = u8::MAX;

    offset = 0;
    while offset + std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() <= core_buf.len()
    {
        let info = unsafe {
            &*(core_buf.as_ptr().add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX)
        };
        if info.Size == 0 {
            break;
        }
        let proc_rel = unsafe { &info.Anonymous.Processor };
        let eff = proc_rel.EfficiencyClass;
        max_eff = max_eff.max(eff);
        min_eff = min_eff.min(eff);

        let group = proc_rel.GroupMask[0].Group;
        let group_mask = proc_rel.GroupMask[0].Mask;
        let base = group_offset.get(group as usize).copied().unwrap_or(0);
        let mut logical_ids = Vec::new();
        for bit in 0..(usize::BITS as usize) {
            if (group_mask & (1usize << bit)) != 0 {
                logical_ids.push(base + bit);
            }
        }

        if !logical_ids.is_empty() {
            let ccd_idx = l3_masks
                .iter()
                .position(|&(g, m)| g == group && (m & group_mask) != 0)
                .unwrap_or(0);
            raw_cores.push((logical_ids, eff, ccd_idx, group));
        }

        offset += info.Size as usize;
    }

    // Fallback if Windows API returned nothing (should not happen on Windows 10/11).
    if raw_cores.is_empty() {
        let count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let cores: Vec<PhysicalCoreInfo> = (0..count)
            .map(|i| PhysicalCoreInfo {
                physical_id: i,
                logical_ids: vec![i],
                efficiency_class: 0,
                kind: CoreKind::Performance,
                ccd_index: 0,
                has_smt: false,
                processor_group: 0,
            })
            .collect();
        return CpuTopology {
            cpu_name,
            total_physical_cores: count,
            total_logical_processors: count,
            p_core_count: count,
            e_core_count: 0,
            ccd_count: 1,
            is_hybrid: false,
            cores,
        };
    }

    let is_hybrid = max_eff > min_eff;
    let mut ccd_set: BTreeMap<usize, ()> = BTreeMap::new();
    let mut cores = Vec::with_capacity(raw_cores.len());
    let mut total_logical = 0usize;
    let mut p_core_count = 0usize;
    let mut e_core_count = 0usize;

    for (phys_idx, (logical_ids, eff, ccd_idx, group)) in raw_cores.into_iter().enumerate() {
        let kind = if is_hybrid && eff < max_eff {
            e_core_count += 1;
            CoreKind::Efficiency
        } else {
            p_core_count += 1;
            CoreKind::Performance
        };
        let has_smt = logical_ids.len() > 1;
        total_logical += logical_ids.len();
        ccd_set.insert(ccd_idx, ());

        cores.push(PhysicalCoreInfo {
            physical_id: phys_idx,
            logical_ids,
            efficiency_class: eff,
            kind,
            ccd_index: ccd_idx,
            has_smt,
            processor_group: group,
        });
    }

    CpuTopology {
        cpu_name,
        total_physical_cores: cores.len(),
        total_logical_processors: total_logical,
        p_core_count,
        e_core_count,
        ccd_count: ccd_set.len().max(1),
        is_hybrid,
        cores,
    }
}

#[cfg(windows)]
fn read_cpu_brand_name() -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_VALUE_TYPE,
    };

    let subkey: Vec<u16> = "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "ProcessorNameString\0".encode_utf16().collect();

    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if status.is_err() {
        return None;
    }

    let mut data_type = REG_VALUE_TYPE::default();
    let mut buf = vec![0u8; 256];
    let mut len = buf.len() as u32;
    let query = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut data_type),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    let _ = unsafe { RegCloseKey(hkey) };

    if query.is_err() || len < 2 {
        return None;
    }

    let u16_slice: Vec<u16> = buf[..(len as usize)]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&ch| ch != 0)
        .collect();
    let name = String::from_utf16_lossy(&u16_slice).trim().to_string();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

#[cfg(not(windows))]
pub fn detect_cpu_topology() -> CpuTopology {
    let count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let cores = (0..count)
        .map(|i| PhysicalCoreInfo {
            physical_id: i,
            logical_ids: vec![i],
            efficiency_class: 0,
            kind: CoreKind::Performance,
            ccd_index: 0,
            has_smt: false,
                processor_group: 0,
        })
        .collect();
    CpuTopology {
        cpu_name: "Generic CPU".to_string(),
        total_physical_cores: count,
        total_logical_processors: count,
        p_core_count: count,
        e_core_count: 0,
        ccd_count: 1,
        is_hybrid: false,
        cores,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boostora_common::profile::ProcessPrioritySetting;

    fn mock_intel_hybrid_topology() -> CpuTopology {
        // 6 P-Cores with HT (logical 0..11, eff=1) + 4 E-Cores without HT (logical 12..15, eff=0)
        let mut cores = Vec::new();
        for p in 0..6 {
            cores.push(PhysicalCoreInfo {
                physical_id: p,
                logical_ids: vec![p * 2, p * 2 + 1],
                efficiency_class: 1,
                kind: CoreKind::Performance,
                ccd_index: 0,
                has_smt: true,
                processor_group: 0,
            });
        }
        for e in 0..4 {
            cores.push(PhysicalCoreInfo {
                physical_id: 6 + e,
                logical_ids: vec![12 + e],
                efficiency_class: 0,
                kind: CoreKind::Efficiency,
                ccd_index: 0,
                has_smt: false,
                processor_group: 0,
            });
        }
        CpuTopology {
            cpu_name: "Intel Core i5-13600K (Mock)".into(),
            total_physical_cores: 10,
            total_logical_processors: 16,
            p_core_count: 6,
            e_core_count: 4,
            ccd_count: 1,
            is_hybrid: true,
            cores,
        }
    }

    fn mock_ryzen_dual_ccd_topology() -> CpuTopology {
        // 12 physical cores, 24 threads across 2 CCDs (CCD0: cores 0..5, CCD1: cores 6..11)
        let cores = (0..12)
            .map(|i| PhysicalCoreInfo {
                physical_id: i,
                logical_ids: vec![i * 2, i * 2 + 1],
                efficiency_class: 0,
                kind: CoreKind::Performance,
                ccd_index: if i < 6 { 0 } else { 1 },
                has_smt: true,
                processor_group: 0,
            })
            .collect();
        CpuTopology {
            cpu_name: "AMD Ryzen 9 7900X (Mock)".into(),
            total_physical_cores: 12,
            total_logical_processors: 24,
            p_core_count: 12,
            e_core_count: 0,
            ccd_count: 2,
            is_hybrid: false,
            cores,
        }
    }

    #[test]
    fn hybrid_pcore_isolation_with_smt() {
        let topo = mock_intel_hybrid_topology();
        let cfg = CpuIsolationConfig {
            enable_core_isolation: true,
            reserved_physical_cores: 4,
            include_smt_threads: true,
            prefer_p_cores: true,
            disable_power_throttling: true,
            priority: ProcessPrioritySetting::High,
        };
        let plan = compute_affinity_plan(&topo, &cfg);

        // First 4 P-Cores -> logical 0..7 (0x00FF)
        assert_eq!(plan.game_mask, 0b0000_0000_1111_1111);
        // Remaining 2 P-Cores (8..11) + 4 E-Cores (12..15) -> logical 8..15 (0xFF00)
        assert_eq!(plan.background_mask, 0b1111_1111_0000_0000);
        // Strictly disjoint!
        assert_eq!(plan.game_mask & plan.background_mask, 0);
        assert_eq!(AffinityPlan::format_mask_ranges(plan.game_mask), "0-7");
        assert_eq!(
            AffinityPlan::format_mask_ranges(plan.background_mask),
            "8-15"
        );
    }

    #[test]
    fn auto_mode_gives_the_game_every_pcore_and_leaves_ecores_to_background() {
        let topo = mock_intel_hybrid_topology();
        let cfg = CpuIsolationConfig {
            enable_core_isolation: true,
            reserved_physical_cores: 0,
            include_smt_threads: true,
            prefer_p_cores: true,
            disable_power_throttling: true,
            priority: ProcessPrioritySetting::High,
        };
        let plan = compute_affinity_plan(&topo, &cfg);

        // 6 P-Cores com SMT -> lógicos 0..11; E-Cores 12..15 ficam para o background.
        assert_eq!(AffinityPlan::format_mask_ranges(plan.game_mask), "0-11");
        assert_eq!(AffinityPlan::format_mask_ranges(plan.background_mask), "12-15");
        assert_eq!(plan.game_mask & plan.background_mask, 0);
    }

    #[test]
    fn hybrid_pcore_isolation_without_smt_for_low_latency() {
        let topo = mock_intel_hybrid_topology();
        let cfg = CpuIsolationConfig {
            enable_core_isolation: true,
            reserved_physical_cores: 4,
            include_smt_threads: false,
            prefer_p_cores: true,
            disable_power_throttling: true,
            priority: ProcessPrioritySetting::High,
        };
        let plan = compute_affinity_plan(&topo, &cfg);

        // Primary threads of first 4 P-Cores: logical 0, 2, 4, 6
        let expected_game = (1 << 0) | (1 << 2) | (1 << 4) | (1 << 6);
        assert_eq!(plan.game_mask, expected_game);
        assert_eq!(plan.game_mask & plan.background_mask, 0);
    }

    #[test]
    fn ryzen_dual_ccd_keeps_game_on_ccd0_and_bg_on_ccd1() {
        let topo = mock_ryzen_dual_ccd_topology();
        let cfg = CpuIsolationConfig {
            enable_core_isolation: true,
            reserved_physical_cores: 6,
            include_smt_threads: true,
            prefer_p_cores: true,
            disable_power_throttling: true,
            priority: ProcessPrioritySetting::High,
        };
        let plan = compute_affinity_plan(&topo, &cfg);

        // CCD0 = logical 0..11
        assert_eq!(plan.game_mask, 0x0000_0FFF);
        // CCD1 = logical 12..23
        assert_eq!(plan.background_mask, 0x00FF_F000);
        assert_eq!(plan.game_mask & plan.background_mask, 0);
    }

    #[test]
    fn never_starves_background_when_requesting_all_cores() {
        let topo = mock_intel_hybrid_topology();
        let cfg = CpuIsolationConfig {
            enable_core_isolation: true,
            reserved_physical_cores: 99,
            include_smt_threads: true,
            prefer_p_cores: true,
            disable_power_throttling: true,
            priority: ProcessPrioritySetting::High,
        };
        let plan = compute_affinity_plan(&topo, &cfg);

        assert_ne!(plan.game_mask, 0);
        assert_ne!(plan.background_mask, 0);
        assert_eq!(plan.game_mask & plan.background_mask, 0);
    }
}
