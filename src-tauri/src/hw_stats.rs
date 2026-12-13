//! Read-only hardware readings for the dashboard and the in-game overlay:
//! CPU load and clock, RAM type and speed, GPU name, load, VRAM and (NVIDIA only) clocks.
//!
//! Only official, read-only Windows APIs are used (performance counters, DXGI, SMBIOS, GetSystemTimes).
//! The NVIDIA driver library `nvml.dll` is loaded only if it is already installed; nothing is bundled.
//! Whatever a PC cannot report comes back as `null` and the UI shows a dash instead of a made-up number.

use serde::Serialize;

#[derive(Debug, Clone, Serialize, Default)]
pub struct GpuStats {
    pub name: String,
    pub vendor: String,
    /// Dedicated video memory in MB (integrated GPUs report a small fixed value here).
    pub vram_total_mb: u64,
    pub vram_used_mb: Option<u64>,
    pub load_percent: Option<f64>,
    /// Core clock in MHz (NVIDIA only; other vendors do not expose it through public Windows APIs).
    pub clock_mhz: Option<u32>,
    pub mem_clock_mhz: Option<u32>,
    /// Shader / CUDA core count (NVIDIA only, newer drivers).
    pub cores: Option<u32>,
    /// GPU temperature in °C (NVIDIA only; None when no sensor is readable).
    pub temp_c: Option<u32>,
    /// Board power draw in watts (NVIDIA only).
    pub power_w: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct HwStats {
    pub cpu_load_percent: Option<f64>,
    /// Current effective CPU clock in MHz (base clock x "% Processor Performance", like Task Manager).
    pub cpu_mhz: Option<u32>,
    pub cpu_base_mhz: Option<u32>,
    /// e.g. "DDR5". `None` when SMBIOS does not say.
    pub ram_type: Option<String>,
    /// Memory data rate in MT/s as reported by SMBIOS (configured speed when available).
    pub ram_mts: Option<u32>,
    pub ram_modules: u32,
    /// Fastest speed the installed modules are rated for (SMBIOS), when it is higher than they run at.
    pub ram_rated_mts: Option<u32>,
    pub gpus: Vec<GpuStats>,
}

#[cfg(not(windows))]
pub fn get_hw_stats() -> HwStats {
    HwStats::default()
}

#[cfg(windows)]
pub use win::get_hw_stats;

#[cfg(windows)]
mod win {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_FMT_COUNTERVALUE,
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    };
    use windows::Win32::System::Power::{
        CallNtPowerInformation, ProcessorInformation, PROCESSOR_POWER_INFORMATION,
    };
    use windows::Win32::System::SystemInformation::{
        GetSystemFirmwareTable, FIRMWARE_TABLE_PROVIDER,
    };
    use windows::Win32::System::Threading::{GetActiveProcessorCount, GetSystemTimes};

    const PDH_MORE_DATA: u32 = 0x800007D2;

    struct Pdh {
        query: isize,
        cpu_perf: isize,
        gpu_engine: isize,
        gpu_mem: isize,
        prev_cpu: Option<(u64, u64, u64)>,
    }

    struct Cached {
        pdh: Option<Pdh>,
        ram: (Option<String>, Option<u32>, u32, Option<u32>),
        adapters: Vec<(String, String, u64, String)>, // name, vendor, vram MB, luid key
        nvml: Option<Nvml>,
    }

    fn state() -> &'static Mutex<Option<Cached>> {
        static S: OnceLock<Mutex<Option<Cached>>> = OnceLock::new();
        S.get_or_init(|| Mutex::new(None))
    }

    pub fn get_hw_stats() -> HwStats {
        let mut guard = match state().lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.is_none() {
            *guard = Some(Cached {
                pdh: open_pdh(),
                ram: read_smbios_memory(),
                adapters: list_adapters(),
                nvml: Nvml::load(),
            });
        }
        let c = guard.as_mut().unwrap();
        let mut out = HwStats::default();
        out.ram_type = c.ram.0.clone();
        out.ram_mts = c.ram.1;
        out.ram_modules = c.ram.2;
        out.ram_rated_mts = c.ram.3.filter(|r| c.ram.1.map_or(false, |cur| *r as f64 >= cur as f64 * 1.1));

        // CPU load from GetSystemTimes (idle / kernel / user deltas).
        let (idle, kernel, user) = system_times();
        let mut base = cpu_base_mhz();
        if let Some(p) = c.pdh.as_mut() {
            if let Some((pi, pk, pu)) = p.prev_cpu {
                let busy_total = (kernel + user).saturating_sub(pk + pu);
                let idle_d = idle.saturating_sub(pi);
                if busy_total > 0 {
                    out.cpu_load_percent =
                        Some(((busy_total - idle_d.min(busy_total)) as f64 / busy_total as f64) * 100.0);
                }
            }
            p.prev_cpu = Some((idle, kernel, user));
            unsafe { PdhCollectQueryData(p.query) };
            let perf = counter_value(p.cpu_perf);
            if let (Some(perf), Some(b)) = (perf, base) {
                out.cpu_mhz = Some(((b as f64) * perf / 100.0).round() as u32);
            }
            let engines = counter_array(p.gpu_engine);
            let mems = counter_array(p.gpu_mem);
            out.gpus = c
                .adapters
                .iter()
                .map(|(name, vendor, vram, luid)| {
                    let mut by_type: HashMap<String, f64> = HashMap::new();
                    for (inst, v) in &engines {
                        if inst.contains(luid.as_str()) {
                            if let Some(ty) = inst.rsplit("engtype_").next() {
                                *by_type.entry(ty.to_string()).or_insert(0.0) += *v;
                            }
                        }
                    }
                    let load = if by_type.is_empty() {
                        None
                    } else {
                        Some(by_type.values().cloned().fold(0.0_f64, f64::max).min(100.0))
                    };
                    let used = mems
                        .iter()
                        .filter(|(inst, _)| inst.contains(luid.as_str()))
                        .map(|(_, v)| *v)
                        .reduce(f64::max)
                        .map(|b| (b / (1024.0 * 1024.0)).round() as u64);
                    let mut g = GpuStats {
                        name: name.clone(),
                        vendor: vendor.clone(),
                        vram_total_mb: *vram,
                        vram_used_mb: used,
                        load_percent: load.map(|l| (l * 10.0).round() / 10.0),
                        ..Default::default()
                    };
                    if vendor == "NVIDIA" {
                        if let Some(n) = c.nvml.as_ref() {
                            n.fill(&mut g);
                        }
                    }
                    g
                })
                .collect();
        } else {
            // Performance counters unavailable: still report what we know.
            out.cpu_mhz = base;
            out.gpus = c
                .adapters
                .iter()
                .map(|(name, vendor, vram, _)| GpuStats {
                    name: name.clone(),
                    vendor: vendor.clone(),
                    vram_total_mb: *vram,
                    ..Default::default()
                })
                .collect();
        }
        if base.is_none() {
            base = None;
        }
        out.cpu_base_mhz = base;
        out
    }

    fn ft(f: FILETIME) -> u64 {
        ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
    }

    fn system_times() -> (u64, u64, u64) {
        let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)) }.is_ok() {
            // Kernel time already includes idle time.
            (ft(i), ft(k), ft(u))
        } else {
            (0, 0, 0)
        }
    }

    fn cpu_base_mhz() -> Option<u32> {
        let n = unsafe { GetActiveProcessorCount(0xFFFF) } as usize;
        if n == 0 {
            return None;
        }
        let mut buf = vec![PROCESSOR_POWER_INFORMATION::default(); n];
        let st = unsafe {
            CallNtPowerInformation(
                ProcessorInformation,
                None,
                0,
                Some(buf.as_mut_ptr() as *mut _),
                (n * std::mem::size_of::<PROCESSOR_POWER_INFORMATION>()) as u32,
            )
        };
        if st.0 != 0 {
            return None;
        }
        buf.iter().map(|p| p.MaxMhz).filter(|&m| m > 0).max()
    }

    fn open_pdh() -> Option<Pdh> {
        unsafe {
            let mut q: isize = 0;
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut q) != 0 {
                return None;
            }
            let add = |path: PCWSTR| -> isize {
                let mut h: isize = 0;
                if PdhAddEnglishCounterW(q, path, 0, &mut h) == 0 {
                    h
                } else {
                    0
                }
            };
            let cpu_perf = add(w!("\\Processor Information(_Total)\\% Processor Performance"));
            let gpu_engine = add(w!("\\GPU Engine(*)\\Utilization Percentage"));
            let gpu_mem = add(w!("\\GPU Adapter Memory(*)\\Dedicated Usage"));
            PdhCollectQueryData(q);
            Some(Pdh {
                query: q,
                cpu_perf,
                gpu_engine,
                gpu_mem,
                prev_cpu: Some(system_times()),
            })
        }
    }

    fn counter_value(h: isize) -> Option<f64> {
        if h == 0 {
            return None;
        }
        let mut v = PDH_FMT_COUNTERVALUE::default();
        let r = unsafe { PdhGetFormattedCounterValue(h, PDH_FMT_DOUBLE, None, &mut v) };
        if r == 0 && v.CStatus == 0 {
            Some(unsafe { v.Anonymous.doubleValue })
        } else {
            None
        }
    }

    fn counter_array(h: isize) -> Vec<(String, f64)> {
        if h == 0 {
            return Vec::new();
        }
        unsafe {
            let mut size: u32 = 0;
            let mut count: u32 = 0;
            let r = PdhGetFormattedCounterArrayW(h, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if r != PDH_MORE_DATA || size == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u8; size as usize];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            let r = PdhGetFormattedCounterArrayW(h, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items));
            if r != 0 {
                return Vec::new();
            }
            let mut out = Vec::with_capacity(count as usize);
            for i in 0..count as usize {
                let it = &*items.add(i);
                if it.FmtValue.CStatus != 0 {
                    continue;
                }
                let name = it.szName.to_string().unwrap_or_default();
                out.push((name, it.FmtValue.Anonymous.doubleValue));
            }
            out
        }
    }

    fn list_adapters() -> Vec<(String, String, u64, String)> {
        let mut out = Vec::new();
        unsafe {
            let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return out;
            };
            let mut i = 0;
            while let Ok(a) = f.EnumAdapters1(i) {
                i += 1;
                let Ok(d) = a.GetDesc1() else { continue };
                if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                let name = String::from_utf16_lossy(&d.Description)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                let vendor = match d.VendorId {
                    0x10DE => "NVIDIA",
                    0x1002 | 0x1022 => "AMD",
                    0x8086 => "Intel",
                    _ => "Other",
                }
                .to_string();
                let luid = format!(
                    "luid_0x{:08X}_0x{:08X}",
                    d.AdapterLuid.HighPart as u32, d.AdapterLuid.LowPart
                );
                out.push((name, vendor, (d.DedicatedVideoMemory / (1024 * 1024)) as u64, luid));
            }
        }
        out
    }

    // ---- SMBIOS (RAM type and speed) -------------------------------------------------------

    fn read_smbios_memory() -> (Option<String>, Option<u32>, u32, Option<u32>) {
        const RSMB: u32 = 0x5253_4D42; // 'RSMB'
        let sig = FIRMWARE_TABLE_PROVIDER(RSMB);
        let len = unsafe { GetSystemFirmwareTable(sig, 0, None) } as usize;
        if len < 8 {
            return (None, None, 0, None);
        }
        let mut buf = vec![0u8; len];
        let got = unsafe { GetSystemFirmwareTable(sig, 0, Some(&mut buf)) } as usize;
        if got < 8 {
            return (None, None, 0, None);
        }
        let table_len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
        let data = &buf[8..(8 + table_len).min(got)];
        let mut off = 0usize;
        let (mut ty, mut speed, mut modules, mut rated_max) = (None, None, 0u32, None::<u32>);
        while off + 4 <= data.len() {
            let t = data[off];
            let l = data[off + 1] as usize;
            if l < 4 || off + l > data.len() {
                break;
            }
            if t == 17 && l >= 0x16 {
                let size = u16::from_le_bytes([data[off + 0x0C], data[off + 0x0D]]);
                if size != 0 {
                    modules += 1;
                    if ty.is_none() {
                        ty = match data[off + 0x12] {
                            0x18 => Some("DDR3"),
                            0x1A => Some("DDR4"),
                            0x1B => Some("LPDDR"),
                            0x1C => Some("LPDDR2"),
                            0x1D => Some("LPDDR3"),
                            0x1E => Some("LPDDR4"),
                            0x22 => Some("DDR5"),
                            0x23 => Some("LPDDR5"),
                            _ => None,
                        }
                        .map(|s| s.to_string());
                    }
                    let rated = u16::from_le_bytes([data[off + 0x15], data[off + 0x16]]) as u32;
                    let configured = if l >= 0x22 {
                        u16::from_le_bytes([data[off + 0x20], data[off + 0x21]]) as u32
                    } else {
                        0
                    };
                    if rated > 0 && rated_max.map_or(true, |m| rated > m) {
                        rated_max = Some(rated);
                    }
                    let s = if configured > 0 { configured } else { rated };
                    if s > 0 && speed.map_or(true, |p| s < p) {
                        speed = Some(s); // slowest populated module sets the real speed
                    }
                }
            }
            if t == 127 {
                break;
            }
            // Skip the formatted area, then the string set (ends with a double NUL).
            let mut p = off + l;
            while p + 1 < data.len() && !(data[p] == 0 && data[p + 1] == 0) {
                p += 1;
            }
            off = p + 2;
        }
        (ty, speed, modules, rated_max)
    }

    // ---- NVIDIA (optional, only when the driver already provides nvml.dll) ------------------

    type NvmlHandle = *mut core::ffi::c_void;
    struct Nvml {
        device: NvmlHandle,
        clock: unsafe extern "C" fn(NvmlHandle, u32, *mut u32) -> i32,
        cores: Option<unsafe extern "C" fn(NvmlHandle, *mut u32) -> i32>,
        temp: Option<unsafe extern "C" fn(NvmlHandle, u32, *mut u32) -> i32>,
        power: Option<unsafe extern "C" fn(NvmlHandle, *mut u32) -> i32>,
    }
    unsafe impl Send for Nvml {}

    impl Nvml {
        fn load() -> Option<Nvml> {
            unsafe {
                let lib = LoadLibraryW(w!("nvml.dll")).ok()?;
                let init = GetProcAddress(lib, windows::core::s!("nvmlInit_v2"))?;
                let get = GetProcAddress(lib, windows::core::s!("nvmlDeviceGetHandleByIndex_v2"))?;
                let clock = GetProcAddress(lib, windows::core::s!("nvmlDeviceGetClockInfo"))?;
                let cores = GetProcAddress(lib, windows::core::s!("nvmlDeviceGetNumGpuCores"));
                let temp = GetProcAddress(lib, windows::core::s!("nvmlDeviceGetTemperature"));
                let power = GetProcAddress(lib, windows::core::s!("nvmlDeviceGetPowerUsage"));
                let init: unsafe extern "C" fn() -> i32 = std::mem::transmute(init);
                if init() != 0 {
                    return None;
                }
                let get: unsafe extern "C" fn(u32, *mut NvmlHandle) -> i32 = std::mem::transmute(get);
                let mut dev: NvmlHandle = std::ptr::null_mut();
                if get(0, &mut dev) != 0 {
                    return None;
                }
                Some(Nvml {
                    device: dev,
                    clock: std::mem::transmute(clock),
                    cores: cores.map(|c| std::mem::transmute(c)),
                    temp: temp.map(|c| std::mem::transmute(c)),
                    power: power.map(|c| std::mem::transmute(c)),
                })
            }
        }

        fn fill(&self, g: &mut GpuStats) {
            unsafe {
                let mut v: u32 = 0;
                if (self.clock)(self.device, 0, &mut v) == 0 && v > 0 {
                    g.clock_mhz = Some(v);
                }
                let mut m: u32 = 0;
                if (self.clock)(self.device, 2, &mut m) == 0 && m > 0 {
                    g.mem_clock_mhz = Some(m);
                }
                if let Some(t) = self.temp {
                    let mut c: u32 = 0;
                    if t(self.device, 0, &mut c) == 0 && c > 0 && c < 150 {
                        g.temp_c = Some(c);
                    }
                }
                if let Some(p) = self.power {
                    let mut mw: u32 = 0;
                    if p(self.device, &mut mw) == 0 && mw > 0 {
                        g.power_w = Some((mw as f64 / 100.0).round() / 10.0);
                    }
                }
                if let Some(c) = self.cores {
                    let mut n: u32 = 0;
                    if c(self.device, &mut n) == 0 && n > 0 {
                        g.cores = Some(n);
                    }
                }
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn reads_real_hardware() {
        let _ = super::get_hw_stats(); // first call only primes the counters
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let hw = super::get_hw_stats();
        println!("{hw:#?}");
        assert!(hw.cpu_base_mhz.unwrap_or(0) > 0, "no CPU base clock");
        assert!(!hw.gpus.is_empty(), "no GPU found");
    }
}
