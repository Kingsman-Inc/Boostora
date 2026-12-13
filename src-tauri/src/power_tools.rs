//! Real Windows Game Booster & Power-User Diagnostics tools for Boostora UI.
//! Low anti-cheat risk (not zero): uses only official Windows scheduling, memory status,
//! power scheme, and read-only registry audit APIs.

use boostora_daemon::process_manager::{
    apply_process_scheduling, get_process_scheduling_state, list_running_processes,
};
use boostora_daemon::system_tweaks::{
    get_active_power_scheme_guid, ms_to_100ns, set_active_power_scheme_guid, set_timer_resolution,
};
use serde::Serialize;

pub const BALANCED_GUID: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";
pub const HIGH_PERF_GUID: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
pub const ULTIMATE_PERF_GUID: &str = "e9a42b02-d5df-448d-aa00-03f14749eb61";
pub const POWER_SAVER_GUID: &str = "a1841308-3541-4fab-bc81-f71556f20b4a";

#[derive(Debug, Clone, Serialize)]
pub struct SystemTelemetry {
    pub ram_total_mb: u64,
    pub ram_used_mb: u64,
    pub ram_available_mb: u64,
    pub ram_load_percent: u32,
    pub power_plan_guid: String,
    pub power_plan_name: String,
    pub game_mode_enabled: Option<bool>,
    pub hags_enabled: Option<bool>,
    pub network_throttling_disabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveProcessRow {
    pub pid: u32,
    pub name: String,
    pub ram_mb: f64,
    pub affinity_mask: usize,
    pub priority: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RamTrimResult {
    pub processes_trimmed: usize,
    pub freed_mb: i64,
    pub ram_available_after_mb: u64,
}

pub fn get_system_telemetry() -> SystemTelemetry {
    let (total, avail, load) = read_memory_status();
    let used = total.saturating_sub(avail);
    let guid = get_active_power_scheme_guid().unwrap_or_else(|_| "unknown".into());
    let name = match guid.to_ascii_lowercase().as_str() {
        BALANCED_GUID => "Balanced".into(),
        HIGH_PERF_GUID => "High Performance".into(),
        ULTIMATE_PERF_GUID => "Ultimate Performance".into(),
        POWER_SAVER_GUID => "Power Saver".into(),
        _ => "Personalizado".into(),
    };

    SystemTelemetry {
        ram_total_mb: total,
        ram_used_mb: used,
        ram_available_mb: avail,
        ram_load_percent: load,
        power_plan_guid: guid,
        power_plan_name: name,
        game_mode_enabled: read_reg_dword_hkcu(r"Software\Microsoft\GameBar", "AutoGameModeEnabled")
            .map(|v| v != 0),
        hags_enabled: read_reg_dword_hklm(
            r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
            "HwSchMode",
        )
        .map(|v| v == 2),
        network_throttling_disabled: read_reg_dword_hklm(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile",
            "NetworkThrottlingIndex",
        )
        .map(|v| v == 0xFFFF_FFFF),
    }
}

pub fn list_live_processes(limit: usize) -> Vec<LiveProcessRow> {
    let procs = list_running_processes();
    let mut rows = Vec::with_capacity(procs.len());

    for p in procs {
        if p.pid <= 4 {
            continue;
        }
        let ram_mb = read_process_ram_mb(p.pid);
        let sched = get_process_scheduling_state(p.pid);
        let (mask, prio) = match sched {
            Some(s) => (s.affinity_mask, priority_label(s.priority_class).to_string()),
            None => (0, "Protegido".to_string()),
        };
        rows.push(LiveProcessRow {
            pid: p.pid,
            name: p.exe_name,
            ram_mb,
            affinity_mask: mask,
            priority: prio,
        });
    }

    rows.sort_by(|a, b| {
        b.ram_mb
            .partial_cmp(&a.ram_mb)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    rows.truncate(limit.clamp(10, 200));
    rows
}

pub fn trim_background_ram() -> RamTrimResult {
    trim_background_ram_except(None)
}

/// Anti-cheat services and known online games with anti-cheat are never opened, even for a harmless working-set trim.
fn is_anticheat_name(exe: &str) -> bool {
    let low = exe.to_ascii_lowercase();
    boostora_common::anticheat::is_ac_process(&low)
        || low.contains("anticheat")
        || low.starts_with("beservice")
        || low == "vgc.exe"
        || low == "vgtray.exe"
        || boostora_common::anticheat::is_known_protected_exe(&low)
}

/// Frees RAM from every background process except the running game (`skip_pid`) and anti-cheat
/// services, so cleaning in the middle of a match never touches the game.
pub fn trim_background_ram_except(skip_pid: Option<u32>) -> RamTrimResult {
    let (_, avail_before, _) = read_memory_status();
    let my_pid = std::process::id();
    let procs = list_running_processes();
    let mut trimmed = 0usize;

    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
        };

        for p in procs {
            if p.pid <= 4
                || p.pid == my_pid
                || Some(p.pid) == skip_pid
                || is_anticheat_name(&p.exe_name)
            {
                continue;
            }
            if let Ok(h) = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA,
                    false,
                    p.pid,
                )
            } {
                if unsafe { EmptyWorkingSet(h) }.is_ok() {
                    trimmed += 1;
                }
                let _ = unsafe { CloseHandle(h) };
            }
        }
    }

    let (_, avail_after, _) = read_memory_status();
    RamTrimResult {
        processes_trimmed: trimmed,
        freed_mb: (avail_after as i64 - avail_before as i64).max(0),
        ram_available_after_mb: avail_after,
    }
}

pub fn apply_manual_process_tweak(
    pid: u32,
    affinity_mask: Option<usize>,
    priority: Option<String>,
) -> Result<String, String> {
    let prio_val = match priority.as_deref() {
        Some("high") => Some(0x0000_0080),
        Some("above_normal") => Some(0x0000_8000),
        Some("normal") => Some(0x0000_0020),
        Some("below_normal") => Some(0x0000_4000),
        Some("idle") => Some(0x0000_0040),
        _ => None,
    };

    if apply_process_scheduling(pid, affinity_mask, prio_val) {
        Ok(format!("PID {pid} updated successfully."))
    } else {
        Err(format!(
            "No permission to change PID {pid} (protected process or requires Administrator)."
        ))
    }
}

/// Último pedido de timer feito por esta função (100 ns); 0 = nenhum. Libertar exige o mesmo valor.
static LAST_TIMER_100NS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn set_manual_timer(ms: Option<f64>) -> Result<String, String> {
    use std::sync::atomic::Ordering;
    let prev = LAST_TIMER_100NS.load(Ordering::SeqCst);
    match ms {
        Some(target) => {
            let req = ms_to_100ns(target);
            if prev != 0 && prev != req {
                let _ = set_timer_resolution(prev, false);
            }
            let actual = set_timer_resolution(req, true).map_err(|e| e.to_string())?;
            LAST_TIMER_100NS.store(req, Ordering::SeqCst);
            Ok(format!(
                "Timer set to {:.3} ms (active: {:.2} ms).",
                target,
                actual as f64 / 10_000.0
            ))
        }
        None => {
            if prev != 0 {
                let _ = set_timer_resolution(prev, false);
                LAST_TIMER_100NS.store(0, Ordering::SeqCst);
            }
            let _ = set_timer_resolution(5_000, false);
            let _ = set_timer_resolution(10_000, false);
            Ok("Timer resolution request released (Windows default).".into())
        }
    }
}

pub fn set_power_plan(preset: &str) -> Result<String, String> {
    let (guid, label) = match preset {
        "balanced" => (BALANCED_GUID, "Balanced"),
        "high_performance" => (HIGH_PERF_GUID, "High Performance"),
        "ultimate" => (ULTIMATE_PERF_GUID, "Ultimate Performance"),
        "power_saver" => (POWER_SAVER_GUID, "Power Saver"),
        other => (other, other),
    };
    set_active_power_scheme_guid(guid).map_err(|e| e.to_string())?;
    Ok(format!("Power plan changed to {label}."))
}

fn priority_label(class: u32) -> &'static str {
    match class {
        0x0000_0080 => "High",
        0x0000_8000 => "Above Normal",
        0x0000_0020 => "Normal",
        0x0000_4000 => "Below Normal",
        0x0000_0040 => "Idle",
        0x0000_0100 => "Realtime",
        _ => "Unknown",
    }
}

#[cfg(windows)]
fn read_memory_status() -> (u64, u64, u32) {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
        (
            ms.ullTotalPhys / (1024 * 1024),
            ms.ullAvailPhys / (1024 * 1024),
            ms.dwMemoryLoad,
        )
    } else {
        (0, 0, 0)
    }
}

#[cfg(not(windows))]
fn read_memory_status() -> (u64, u64, u32) {
    (16384, 8192, 50)
}

#[cfg(windows)]
fn read_process_ram_mb(pid: u32) -> f64 {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return 0.0;
    };
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            h,
            &mut pmc,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    let _ = unsafe { CloseHandle(h) };
    if ok.is_ok() {
        (pmc.WorkingSetSize as f64) / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

#[cfg(not(windows))]
fn read_process_ram_mb(_pid: u32) -> f64 {
    0.0
}

#[cfg(windows)]
fn read_reg_dword_hklm(subkey: &str, value: &str) -> Option<u32> {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    read_reg_dword(HKEY_LOCAL_MACHINE, subkey, value)
}

#[cfg(windows)]
fn read_reg_dword_hkcu(subkey: &str, value: &str) -> Option<u32> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    read_reg_dword(HKEY_CURRENT_USER, subkey, value)
}

#[cfg(windows)]
fn read_reg_dword(
    root: windows::Win32::System::Registry::HKEY,
    subkey: &str,
    value: &str,
) -> Option<u32> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, KEY_READ, REG_VALUE_TYPE,
    };
    let sk: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(root, PCWSTR(sk.as_ptr()), 0, KEY_READ, &mut hkey) }.is_err() {
        return None;
    }
    let mut dtype = REG_VALUE_TYPE::default();
    let mut data: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as u32;
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val.as_ptr()),
            None,
            Some(&mut dtype),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut len),
        )
    };
    let _ = unsafe { RegCloseKey(hkey) };
    if res.is_ok() {
        Some(data)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn read_reg_dword_hklm(_s: &str, _v: &str) -> Option<u32> {
    None
}
#[cfg(not(windows))]
fn read_reg_dword_hkcu(_s: &str, _v: &str) -> Option<u32> {
    None
}
