//! Temporary Windows System Tweaks:
//! 1. High-resolution timer (`NtSetTimerResolution` in `ntdll.dll`) — 0.5 ms or 1.0 ms only while gaming.
//! 2. High Performance power plan (`PowerGetActiveScheme` / `PowerSetActiveScheme` in `powrprof.dll`).
//!
//! All changes are strictly temporary and reversible via `RollbackStore`.

use thiserror::Error;

/// Standard Windows High Performance Power Scheme GUID (`8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c`).
pub const HIGH_PERFORMANCE_GUID_STR: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";

#[derive(Debug, Error)]
pub enum SystemTweakError {
    #[error("Failed to load ntdll.dll or NtSetTimerResolution")]
    TimerApiUnavailable,
    #[error("NtSetTimerResolution returned NTSTATUS 0x{0:08x}")]
    TimerFailed(i32),
    #[error("Power scheme API error: {0}")]
    PowerScheme(String),
    #[error("Invalid GUID string: {0}")]
    InvalidGuid(String),
}

/// Converts milliseconds (e.g. `0.5` or `1.0`) to Windows 100-nanosecond units (`5000` or `10000`).
pub fn ms_to_100ns(ms: f64) -> u32 {
    (ms.clamp(0.5, 15.6) * 10_000.0).round() as u32
}

/// Sets (when `enable = true`) or releases (when `enable = false`) the requested Windows timer resolution.
/// Returns the actual current timer resolution in 100ns units.
#[cfg(windows)]
pub fn set_timer_resolution(desired_100ns: u32, enable: bool) -> Result<u32, SystemTweakError> {
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    type NtSetTimerResolutionFn =
        unsafe extern "system" fn(desired_resolution: u32, set_resolution: u8, current_resolution: *mut u32) -> i32;

    let dll_name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    let hmodule = unsafe { LoadLibraryW(PCWSTR(dll_name.as_ptr())) }
        .map_err(|_| SystemTweakError::TimerApiUnavailable)?;

    let proc_addr =
        unsafe { GetProcAddress(hmodule, PCSTR(b"NtSetTimerResolution\0".as_ptr())) };

    let result = match proc_addr {
        Some(func) => {
            let nt_set: NtSetTimerResolutionFn = unsafe { std::mem::transmute(func) };
            let mut current_res: u32 = 0;
            let status = unsafe { nt_set(desired_100ns, if enable { 1 } else { 0 }, &mut current_res) };
            if status >= 0 {
                Ok(current_res)
            } else {
                Err(SystemTweakError::TimerFailed(status))
            }
        }
        None => Err(SystemTweakError::TimerApiUnavailable),
    };

    let _ = unsafe { FreeLibrary(hmodule) };
    result
}

#[cfg(not(windows))]
pub fn set_timer_resolution(desired_100ns: u32, _enable: bool) -> Result<u32, SystemTweakError> {
    Ok(desired_100ns)
}

/// Gets the currently active Windows power scheme GUID as a canonical lowercase string.
#[cfg(windows)]
pub fn get_active_power_scheme_guid() -> Result<String, SystemTweakError> {
    use windows::core::GUID;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::System::Power::PowerGetActiveScheme;

    let mut scheme_ptr: *mut GUID = std::ptr::null_mut();
    let err = unsafe { PowerGetActiveScheme(None, &mut scheme_ptr) };
    if err.0 != 0 || scheme_ptr.is_null() {
        return Err(SystemTweakError::PowerScheme(format!(
            "PowerGetActiveScheme failed with WIN32_ERROR({})",
            err.0
        )));
    }

    let guid = unsafe { *scheme_ptr };
    unsafe {
        let _ = LocalFree(HLOCAL(scheme_ptr as *mut std::ffi::c_void));
    }

    Ok(format_guid(&guid))
}

#[cfg(not(windows))]
pub fn get_active_power_scheme_guid() -> Result<String, SystemTweakError> {
    Ok("381b4222-f694-41f0-9685-ff5bb260df2e".to_string())
}

/// Switches the active Windows power scheme to the specified GUID string.
#[cfg(windows)]
pub fn set_active_power_scheme_guid(guid_str: &str) -> Result<(), SystemTweakError> {
    use windows::Win32::System::Power::PowerSetActiveScheme;

    let guid = parse_guid(guid_str)?;
    let err = unsafe { PowerSetActiveScheme(None, Some(&guid)) };
    if err.0 != 0 {
        return Err(SystemTweakError::PowerScheme(format!(
            "PowerSetActiveScheme({guid_str}) failed with WIN32_ERROR({})",
            err.0
        )));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_active_power_scheme_guid(_guid_str: &str) -> Result<(), SystemTweakError> {
    Ok(())
}

#[cfg(windows)]
fn format_guid(g: &windows::core::GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

#[cfg(windows)]
fn parse_guid(s: &str) -> Result<windows::core::GUID, SystemTweakError> {
    let clean = s.trim().trim_matches('{').trim_matches('}');
    let parts: Vec<&str> = clean.split('-').collect();
    if parts.len() != 5 {
        return Err(SystemTweakError::InvalidGuid(s.to_string()));
    }
    let data1 = u32::from_str_radix(parts[0], 16)
        .map_err(|_| SystemTweakError::InvalidGuid(s.to_string()))?;
    let data2 = u16::from_str_radix(parts[1], 16)
        .map_err(|_| SystemTweakError::InvalidGuid(s.to_string()))?;
    let data3 = u16::from_str_radix(parts[2], 16)
        .map_err(|_| SystemTweakError::InvalidGuid(s.to_string()))?;
    let p3 = parts[3];
    let p4 = parts[4];
    if p3.len() != 4 || p4.len() != 12 {
        return Err(SystemTweakError::InvalidGuid(s.to_string()));
    }
    let mut data4 = [0u8; 8];
    data4[0] = u8::from_str_radix(&p3[0..2], 16)
        .map_err(|_| SystemTweakError::InvalidGuid(s.to_string()))?;
    data4[1] = u8::from_str_radix(&p3[2..4], 16)
        .map_err(|_| SystemTweakError::InvalidGuid(s.to_string()))?;
    for i in 0..6 {
        data4[2 + i] = u8::from_str_radix(&p4[i * 2..i * 2 + 2], 16)
            .map_err(|_| SystemTweakError::InvalidGuid(s.to_string()))?;
    }
    Ok(windows::core::GUID {
        data1,
        data2,
        data3,
        data4,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ms_to_100ns_conversion_is_accurate() {
        assert_eq!(ms_to_100ns(0.5), 5_000);
        assert_eq!(ms_to_100ns(1.0), 10_000);
        assert_eq!(ms_to_100ns(0.1), 5_000); // clamped safely
    }

    #[cfg(windows)]
    #[test]
    fn guid_parse_and_format_roundtrip() {
        let g = parse_guid(HIGH_PERFORMANCE_GUID_STR).unwrap();
        assert_eq!(format_guid(&g), HIGH_PERFORMANCE_GUID_STR);
    }
}
