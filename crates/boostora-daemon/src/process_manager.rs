//! Windows Process Manager (baixo risco com anti-cheat: só APIs oficiais, sem acesso à memória do jogo).
//!
//! Security guarantee:
//! - NEVER injects DLLs, installs hooks, or opens `PROCESS_VM_READ`/`PROCESS_VM_WRITE` handles.
//! - Uses ONLY official Windows scheduling APIs (`SetProcessAffinityMask`, `SetPriorityClass`)
//!   with minimal access rights (`PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION`).
//! - Immediately terminates `boostora-ai.exe` when any monitored game starts, freeing 100% RAM/VRAM.

use boostora_common::profile::ProcessPrioritySetting;
use boostora_common::AI_SIDECAR_EXE;

#[derive(Debug, Clone)]
pub struct RunningProcess {
    pub pid: u32,
    pub exe_name: String,
}

#[derive(Debug, Clone, Copy)]
pub struct ProcessSchedulingState {
    pub affinity_mask: usize,
    pub priority_class: u32,
}

/// Converts Boostora's declarative priority setting to the official Windows priority class constant.
pub fn priority_setting_to_win32(setting: ProcessPrioritySetting) -> u32 {
    match setting {
        ProcessPrioritySetting::High => 0x0000_0080,        // HIGH_PRIORITY_CLASS
        ProcessPrioritySetting::AboveNormal => 0x0000_8000, // ABOVE_NORMAL_PRIORITY_CLASS
        ProcessPrioritySetting::Normal => 0x0000_0020,      // NORMAL_PRIORITY_CLASS
    }
}

pub const BELOW_NORMAL_PRIORITY_CLASS_RAW: u32 = 0x0000_4000;

/// Enumerates all running processes on Windows using `CreateToolhelp32Snapshot`.
#[cfg(windows)]
pub fn list_running_processes() -> Vec<RunningProcess> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut result = Vec::with_capacity(256);
    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(h) => h,
        Err(_) => return result,
    };

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok() {
        loop {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let exe_name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            result.push(RunningProcess {
                pid: entry.th32ProcessID,
                exe_name,
            });
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
    }

    let _ = unsafe { CloseHandle(snapshot) };
    result
}

#[cfg(not(windows))]
pub fn list_running_processes() -> Vec<RunningProcess> {
    Vec::new()
}

/// Reads the current affinity mask and priority class of a process without touching its memory.
#[cfg(windows)]
pub fn get_process_scheduling_state(pid: u32) -> Option<ProcessSchedulingState> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetPriorityClass, GetProcessAffinityMask, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut proc_mask: usize = 0;
    let mut sys_mask: usize = 0;
    let affinity_ok = unsafe { GetProcessAffinityMask(handle, &mut proc_mask, &mut sys_mask) }.is_ok();
    let priority_class = unsafe { GetPriorityClass(handle) };
    let _ = unsafe { CloseHandle(handle) };

    if affinity_ok && priority_class != 0 {
        Some(ProcessSchedulingState {
            affinity_mask: proc_mask,
            priority_class,
        })
    } else {
        None
    }
}

#[cfg(not(windows))]
pub fn get_process_scheduling_state(_pid: u32) -> Option<ProcessSchedulingState> {
    None
}

/// Applies affinity mask and optionally priority class using ONLY `PROCESS_SET_INFORMATION`.
#[cfg(windows)]
pub fn apply_process_scheduling(
    pid: u32,
    affinity_mask: Option<usize>,
    priority_class: Option<u32>,
) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, SetPriorityClass, SetProcessAffinityMask, PROCESS_CREATION_FLAGS,
        PROCESS_SET_INFORMATION,
    };

    let handle = match unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(_) => return false,
    };

    let mut success = true;
    if let Some(mask) = affinity_mask {
        if mask != 0 && unsafe { SetProcessAffinityMask(handle, mask) }.is_err() {
            success = false;
        }
    }
    if let Some(prio) = priority_class {
        if prio != 0
            && unsafe { SetPriorityClass(handle, PROCESS_CREATION_FLAGS(prio)) }.is_err()
        {
            success = false;
        }
    }

    let _ = unsafe { CloseHandle(handle) };
    success
}

#[cfg(not(windows))]
pub fn apply_process_scheduling(
    _pid: u32,
    _affinity_mask: Option<usize>,
    _priority_class: Option<u32>,
) -> bool {
    true
}

/// Desativa (ou repõe) o power throttling / EcoQoS de um processo. API oficial `SetProcessInformation`
/// com `PROCESS_SET_INFORMATION`; o estado desaparece com o processo, não precisa de rollback.
#[cfg(windows)]
pub fn set_power_throttling(pid: u32, allow_throttling: bool) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, ProcessPowerThrottling, SetProcessInformation,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE, PROCESS_SET_INFORMATION,
    };

    let handle = match unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(_) => return false,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if allow_throttling {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    let ok = unsafe {
        SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            &state as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .is_ok();
    let _ = unsafe { CloseHandle(handle) };
    ok
}

#[cfg(not(windows))]
pub fn set_power_throttling(_pid: u32, _allow_throttling: bool) -> bool {
    true
}

/// Tempo total de CPU (kernel + user) do processo, em unidades de 100 ns. Sem aceder à memória do processo.
#[cfg(windows)]
pub fn get_process_cpu_time_100ns(pid: u32) -> Option<u64> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    let ok = unsafe { GetProcessTimes(handle, &mut c, &mut e, &mut k, &mut u) }.is_ok();
    let _ = unsafe { CloseHandle(handle) };
    let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    ok.then(|| ft(k) + ft(u))
}

#[cfg(not(windows))]
pub fn get_process_cpu_time_100ns(_pid: u32) -> Option<u64> {
    None
}

/// Tempo de CPU (kernel + user, 100 ns) de um processo lido da lista de processos do sistema
/// (`NtQuerySystemInformation(SystemProcessInformation)`, o mesmo que o Gestor de Tarefas usa).
/// NÃO abre nenhum handle para o processo — seguro para jogos protegidos por anti-cheat.
#[cfg(all(windows, target_pointer_width = "64"))]
pub fn get_process_cpu_time_snapshot(pid: u32) -> Option<u64> {
    #[link(name = "ntdll")]
    extern "system" {
        fn NtQuerySystemInformation(class: u32, buf: *mut u8, len: u32, ret: *mut u32) -> i32;
    }
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let mut ret = 0u32;
        let st = unsafe { NtQuerySystemInformation(5, buf.as_mut_ptr(), buf.len() as u32, &mut ret) };
        if st == 0xC000_0004u32 as i32 {
            let n = (ret as usize).max(buf.len() * 2) + 65_536;
            buf.resize(n, 0);
            continue;
        }
        if st < 0 {
            return None;
        }
        break;
    }
    let rd32 = |o: usize| u32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
    let rd64 = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
    let mut off = 0usize;
    // SYSTEM_PROCESS_INFORMATION (x64): UserTime @40, KernelTime @48, UniqueProcessId @0x50.
    while off + 0x58 <= buf.len() {
        let next = rd32(off) as usize;
        if rd64(off + 0x50) == pid as u64 {
            return Some(rd64(off + 40).saturating_add(rd64(off + 48)));
        }
        if next == 0 {
            break;
        }
        off += next;
    }
    None
}

#[cfg(not(all(windows, target_pointer_width = "64")))]
pub fn get_process_cpu_time_snapshot(_pid: u32) -> Option<u64> {
    None
}

/// Caminho completo do executável de um processo (`QueryFullProcessImageNameW`).
#[cfg(windows)]
pub fn get_process_image_path(pid: u32) -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    }
    .is_ok();
    let _ = unsafe { CloseHandle(handle) };
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

#[cfg(not(windows))]
pub fn get_process_image_path(_pid: u32) -> Option<String> {
    None
}

/// Immediately terminates any running `boostora-ai.exe` sidecar process to guarantee
/// zero RAM/VRAM overhead during gameplay. Returns the number of terminated instances.
#[cfg(windows)]
pub fn terminate_ai_sidecar(processes: &[RunningProcess]) -> usize {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    let mut killed = 0usize;
    for proc_info in processes {
        if proc_info.exe_name.eq_ignore_ascii_case(AI_SIDECAR_EXE) {
            if let Ok(handle) = unsafe { OpenProcess(PROCESS_TERMINATE, false, proc_info.pid) } {
                if unsafe { TerminateProcess(handle, 0) }.is_ok() {
                    killed += 1;
                }
                let _ = unsafe { CloseHandle(handle) };
            }
        }
    }
    killed
}

#[cfg(not(windows))]
pub fn terminate_ai_sidecar(_processes: &[RunningProcess]) -> usize {
    0
}

/// Checks whether `boostora-ai.exe` is currently running.
pub fn is_ai_sidecar_running(processes: &[RunningProcess]) -> bool {
    processes
        .iter()
        .any(|p| p.exe_name.eq_ignore_ascii_case(AI_SIDECAR_EXE))
}

/// Returns the current daemon process Working Set RAM usage in kilobytes (KB).
#[cfg(windows)]
pub fn get_current_process_ram_kb() -> u64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok.is_ok() {
        (pmc.WorkingSetSize as u64) / 1024
    } else {
        0
    }
}

#[cfg(not(windows))]
pub fn get_current_process_ram_kb() -> u64 {
    0
}

/// Repõe o power throttling ao controlo do Windows (remove a nossa ordem de EcoQoS).
#[cfg(windows)]
pub fn reset_power_throttling(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, ProcessPowerThrottling, SetProcessInformation,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_STATE,
        PROCESS_SET_INFORMATION,
    };
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, pid) }) else {
        return false;
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: 0,
        StateMask: 0,
    };
    let ok = unsafe {
        SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            &state as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .is_ok();
    let _ = unsafe { CloseHandle(handle) };
    ok
}

#[cfg(not(windows))]
pub fn reset_power_throttling(_pid: u32) -> bool {
    true
}

/// Janela em primeiro plano: `(pid, ocupa o monitor todo)`.
#[cfg(windows)]
pub fn foreground_window() -> Option<(u32, bool)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    };
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return Some((pid, false));
        }
        let m = mi.rcMonitor;
        Some((pid, r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom))
    }
}

#[cfg(not(windows))]
pub fn foreground_window() -> Option<(u32, bool)> {
    None
}
