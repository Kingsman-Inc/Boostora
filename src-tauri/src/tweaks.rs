//! Tweaks reversíveis do Windows para jogos.
//!
//! Cada tweak lê o estado REAL do sistema, guarda o valor original em `tweaks_backup.json`
//! antes de mexer em seja o que for, e consegue repor exatamente esse valor. Os tweaks que
//! escrevem em HKLM precisam de Administrador: o Boostora volta a abrir-se a si próprio com
//! o pedido de elevação do Windows (UAC), faz o trabalho e fecha.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use winreg::enums::*;
use winreg::{RegKey, RegValue};

mod plus;

const BACKUP_FILE: &str = "tweaks_backup.json";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hive {
    Hkcu,
    Hklm,
}

impl Hive {
    fn root(self) -> RegKey {
        RegKey::predef(match self {
            Hive::Hkcu => HKEY_CURRENT_USER,
            Hive::Hklm => HKEY_LOCAL_MACHINE,
        })
    }
    fn tag(self) -> &'static str {
        match self {
            Hive::Hkcu => "HKCU",
            Hive::Hklm => "HKLM",
        }
    }
    fn from_tag(s: &str) -> Hive {
        if s == "HKLM" {
            Hive::Hklm
        } else {
            Hive::Hkcu
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Val {
    Dword(u32),
    Str(String),
}

#[derive(Clone, Debug)]
pub struct Op {
    pub hive: Hive,
    pub path: String,
    pub name: String,
    pub target: Val,
    /// Se o valor não existir, o Windows já usa o comportamento pretendido.
    pub missing_ok: bool,
}

fn op(hive: Hive, path: &str, name: &str, target: Val) -> Op {
    Op { hive, path: path.into(), name: name.into(), target, missing_ok: false }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Saved {
    hive: String,
    path: String,
    name: String,
    orig: Option<Val>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PowerSaved {
    sub: String,
    setting: String,
    orig: u32,
}

#[derive(Default, Serialize, Deserialize)]
struct Backup {
    #[serde(default)]
    regs: BTreeMap<String, Vec<Saved>>,
    /// id -> (esquema de energia, valores originais de cada definição)
    #[serde(default)]
    power_sets: BTreeMap<String, (String, Vec<PowerSaved>)>,
    /// id -> valor original dos tweaks feitos por comando (bcdedit, powercfg, memória).
    #[serde(default)]
    cmds: BTreeMap<String, Option<String>>,
}

fn load_backup(base: &Path) -> Backup {
    std::fs::read_to_string(base.join(BACKUP_FILE))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_backup(base: &Path, b: &Backup) -> Result<(), String> {
    let _ = std::fs::create_dir_all(base);
    let json = serde_json::to_string_pretty(b).map_err(|e| e.to_string())?;
    let tmp = base.join("tweaks_backup.json.tmp");
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, base.join(BACKUP_FILE)).map_err(|e| e.to_string())
}

// ───────────────────────────── registo ─────────────────────────────

fn read_val(hive: Hive, path: &str, name: &str) -> Option<Val> {
    let key = hive.root().open_subkey_with_flags(path, KEY_READ).ok()?;
    let raw: RegValue = key.get_raw_value(name).ok()?;
    match raw.vtype {
        REG_DWORD => key.get_value::<u32, _>(name).ok().map(Val::Dword),
        REG_SZ | REG_EXPAND_SZ => key.get_value::<String, _>(name).ok().map(Val::Str),
        _ => None,
    }
}

fn write_val(hive: Hive, path: &str, name: &str, v: &Val) -> Result<(), String> {
    let (key, _) = hive
        .root()
        .create_subkey_with_flags(path, KEY_READ | KEY_WRITE)
        .map_err(|e| format!("{}\\{}: {e}", hive.tag(), path))?;
    match v {
        Val::Dword(d) => key.set_value(name, d),
        Val::Str(s) => key.set_value(name, s),
    }
    .map_err(|e| format!("{}\\{}\\{name}: {e}", hive.tag(), path))
}

fn delete_val(hive: Hive, path: &str, name: &str) {
    if let Ok(key) = hive.root().open_subkey_with_flags(path, KEY_READ | KEY_WRITE) {
        let _ = key.delete_value(name);
    }
}

fn op_matches(o: &Op) -> bool {
    match read_val(o.hive, &o.path, &o.name) {
        Some(v) => v == o.target,
        None => o.missing_ok,
    }
}

/// Aplica as operações guardando antes o original (só na primeira vez para este id).
fn engine_apply(base: &Path, id: &str, ops: &[Op]) -> Result<(), String> {
    if ops.is_empty() {
        return Err("Nothing to change on this PC.".into());
    }
    let mut b = load_backup(base);
    if !b.regs.contains_key(id) {
        let saved = ops
            .iter()
            .map(|o| Saved {
                hive: o.hive.tag().into(),
                path: o.path.clone(),
                name: o.name.clone(),
                orig: read_val(o.hive, &o.path, &o.name),
            })
            .collect();
        b.regs.insert(id.to_string(), saved);
        save_backup(base, &b)?;
    }
    for o in ops {
        write_val(o.hive, &o.path, &o.name, &o.target)?;
    }
    Ok(())
}

fn engine_revert(base: &Path, id: &str) -> Result<(), String> {
    let mut b = load_backup(base);
    let Some(saved) = b.regs.remove(id) else {
        return Err("There is no backup for this tweak (Boostora did not apply it).".into());
    };
    let mut err = None;
    for s in &saved {
        let h = Hive::from_tag(&s.hive);
        match &s.orig {
            Some(v) => {
                if let Err(e) = write_val(h, &s.path, &s.name, v) {
                    err = Some(e);
                }
            }
            None => delete_val(h, &s.path, &s.name),
        }
    }
    if let Some(e) = err {
        // mantém o backup para uma nova tentativa
        b.regs.insert(id.to_string(), saved);
        let _ = save_backup(base, &b);
        return Err(e);
    }
    save_backup(base, &b)
}

// ─────────────────────────── catálogo ───────────────────────────

#[derive(Clone, Copy)]
enum Kind {
    Reg(fn() -> Vec<Op>),
    Power(fn(&Hw) -> Vec<PSet>),
    Action(fn() -> Result<String, String>),
    Cmd(&'static plus::CmdSpec),
}

struct Def {
    id: &'static str,
    title: &'static str,
    desc: &'static str,
    category: &'static str,
    admin: bool,
    reboot: bool,
    recommended: bool,
    /// Devolve o motivo para NÃO aplicar neste hardware (None = aplicar).
    rule: fn(&Hw) -> Option<&'static str>,
    kind: Kind,
}

const GPU_CLASS: &str = "{4d36e968-e325-11ce-bfc1-08002be10318}";

fn ops_mouse() -> Vec<Op> {
    let p = r"Control Panel\Mouse";
    vec![
        op(Hive::Hkcu, p, "MouseSpeed", Val::Str("0".into())),
        op(Hive::Hkcu, p, "MouseThreshold1", Val::Str("0".into())),
        op(Hive::Hkcu, p, "MouseThreshold2", Val::Str("0".into())),
    ]
}

fn ops_game_dvr() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, r"System\GameConfigStore", "GameDVR_Enabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\GameDVR", "AppCaptureEnabled", Val::Dword(0)),
    ]
}

fn ops_game_mode() -> Vec<Op> {
    let p = r"Software\Microsoft\GameBar";
    vec![
        op(Hive::Hkcu, p, "AutoGameModeEnabled", Val::Dword(1)),
        op(Hive::Hkcu, p, "AllowAutoGameMode", Val::Dword(1)),
    ]
}

const VRR_PATH: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";
const VRR_NAME: &str = "DirectXUserGlobalSettings";

fn vrr_merge(current: &str) -> String {
    let mut parts: Vec<&str> = current
        .split(';')
        .filter(|p| !p.is_empty() && !p.starts_with("VRROptimizeEnable="))
        .collect();
    parts.push("VRROptimizeEnable=0");
    let mut s = parts.join(";");
    s.push(';');
    s
}

fn ops_vrr() -> Vec<Op> {
    let cur = match read_val(Hive::Hkcu, VRR_PATH, VRR_NAME) {
        Some(Val::Str(s)) => s,
        _ => String::new(),
    };
    vec![op(Hive::Hkcu, VRR_PATH, VRR_NAME, Val::Str(vrr_merge(&cur)))]
}

fn ops_hags() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers", "HwSchMode", Val::Dword(2))]
}

fn ops_mmcss() -> Vec<Op> {
    let sp = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile";
    let games = format!(r"{sp}\Tasks\Games");
    vec![
        op(Hive::Hklm, sp, "NetworkThrottlingIndex", Val::Dword(0xFFFF_FFFF)),
        op(Hive::Hklm, sp, "SystemResponsiveness", Val::Dword(0)),
        op(Hive::Hklm, &games, "GPU Priority", Val::Dword(8)),
        op(Hive::Hklm, &games, "Priority", Val::Dword(6)),
        op(Hive::Hklm, &games, "Scheduling Category", Val::Str("High".into())),
        op(Hive::Hklm, &games, "SFIO Priority", Val::Str("High".into())),
    ]
}

fn ops_input_queue() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Services\mouclass\Parameters", "MouseDataQueueSize", Val::Dword(20)),
        op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Services\kbdclass\Parameters", "KeyboardDataQueueSize", Val::Dword(20)),
    ]
}

fn ops_task_offload() -> Vec<Op> {
    vec![Op {
        hive: Hive::Hklm,
        path: r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters".into(),
        name: "DisableTaskOffload".into(),
        target: Val::Dword(0),
        missing_ok: true,
    }]
}

fn ops_nagle() -> Vec<Op> {
    let base = r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces";
    let mut out = Vec::new();
    let Ok(root) = Hive::Hklm.root().open_subkey_with_flags(base, KEY_READ) else { return out };
    for guid in root.enum_keys().flatten() {
        let Ok(k) = root.open_subkey_with_flags(&guid, KEY_READ) else { continue };
        let dhcp: String = k.get_value("DhcpIPAddress").unwrap_or_default();
        let stat: Vec<String> = k.get_value("IPAddress").unwrap_or_default();
        let has_ip = (!dhcp.is_empty() && dhcp != "0.0.0.0")
            || stat.iter().any(|s| !s.is_empty() && s != "0.0.0.0");
        if has_ip {
            let p = format!(r"{base}\{guid}");
            out.push(op(Hive::Hklm, &p, "TcpAckFrequency", Val::Dword(1)));
            out.push(op(Hive::Hklm, &p, "TCPNoDelay", Val::Dword(1)));
        }
    }
    out
}

/// Physical network cards (Wi-Fi and Ethernet), as (registry path, lower-case driver name).
/// Virtual adapters (Hyper-V, VirtualBox, VPN, WAN miniports) are left alone.
fn physical_nics() -> Vec<(String, String)> {
    let base = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e972-e325-11ce-bfc1-08002be10318}";
    let mut out = Vec::new();
    let Ok(root) = Hive::Hklm.root().open_subkey_with_flags(base, KEY_READ) else { return out };
    for sub in root.enum_keys().flatten() {
        if sub.len() != 4 || !sub.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(k) = root.open_subkey_with_flags(&sub, KEY_READ) else { continue };
        let desc: String = k.get_value("DriverDesc").unwrap_or_default();
        let low = desc.to_lowercase();
        let virt = ["virtual", "hyper-v", "vpn", "tap-", "wan miniport", "bluetooth", "loopback", "tunnel", "vmware", "wintun", "wireguard", "kernel debug"];
        // "*PhysicalMediaType" only present on real hardware adapters.
        let physical = k.get_value::<u32, _>("*PhysicalMediaType").is_ok() || k.get_value::<String, _>("BusType").is_ok() || k.get_value::<u32, _>("BusType").is_ok();
        if desc.is_empty() || !physical || virt.iter().any(|v| low.contains(v)) {
            continue;
        }
        out.push((format!(r"{base}\{sub}"), low));
    }
    out
}

fn is_wifi_name(low: &str) -> bool {
    ["wi-fi", "wifi", "wireless", "802.11", "wlan"].iter().any(|w| low.contains(w))
}

/// Stop Windows turning the network cards off to save power.
fn ops_nic_power() -> Vec<Op> {
    physical_nics().into_iter().map(|(p, _)| op(Hive::Hklm, &p, "PnPCapabilities", Val::Dword(24))).collect()
}

/// Driver settings that only exist on some cards. A setting is touched only when the card's driver
/// already has it, so nothing is invented. Values are the standard "off" / "max performance" ones.
fn ops_nic_tune(wifi: bool) -> Vec<Op> {
    let eth: &[(&str, &str)] = &[("*InterruptModeration", "0"), ("*EEE", "0"), ("EnableGreenEthernet", "0"), ("PowerSavingMode", "0"), ("AdvancedEEE", "0"), ("GigaLite", "0")];
    let wl: &[(&str, &str)] = &[("MIMOPowerSaveMode", "3"), ("uAPSDSupport", "0"), ("ThroughputBoosterEnabled", "1"), ("*PacketCoalescing", "0")];
    let mut out = Vec::new();
    for (path, low) in physical_nics() {
        if is_wifi_name(&low) != wifi {
            continue;
        }
        let Ok(k) = Hive::Hklm.root().open_subkey_with_flags(&path, KEY_READ) else { continue };
        for (name, v) in if wifi { wl } else { eth } {
            if k.get_value::<String, _>(*name).is_ok() {
                out.push(op(Hive::Hklm, &path, name, Val::Str((*v).into())));
            }
        }
    }
    out
}
fn ops_nic_eth() -> Vec<Op> { ops_nic_tune(false) }
fn ops_nic_wifi() -> Vec<Op> { ops_nic_tune(true) }

fn ops_msi() -> Vec<Op> {
    let base = r"SYSTEM\CurrentControlSet\Enum\PCI";
    let mut out = Vec::new();
    let Ok(pci) = Hive::Hklm.root().open_subkey_with_flags(base, KEY_READ) else { return out };
    for ven in pci.enum_keys().flatten() {
        let Ok(vk) = pci.open_subkey_with_flags(&ven, KEY_READ) else { continue };
        for inst in vk.enum_keys().flatten() {
            let Ok(ik) = vk.open_subkey_with_flags(&inst, KEY_READ) else { continue };
            let class: String = ik.get_value("ClassGUID").unwrap_or_default();
            if class.eq_ignore_ascii_case(GPU_CLASS) {
                let p = format!(
                    r"{base}\{ven}\{inst}\Device Parameters\Interrupt Management\MessageSignaledInterruptProperties"
                );
                out.push(op(Hive::Hklm, &p, "MSISupported", Val::Dword(1)));
            }
        }
    }
    out
}


// ───────────────────────── hardware e regras ─────────────────────────

#[derive(Clone, Debug, Serialize)]
pub struct Hw {
    pub cpu: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub hybrid: bool,
    pub ram_gb: u32,
    pub windows_build: u32,
    /// None = não consegui saber.
    pub system_drive_ssd: Option<bool>,
    pub laptop: bool,
}

fn no_rule(_: &Hw) -> Option<&'static str> {
    None
}

fn rule_hags(h: &Hw) -> Option<&'static str> {
    (h.windows_build < 19041).then_some("Needs Windows 10 version 2004 or newer")
}
fn rule_ssd_only(h: &Hw) -> Option<&'static str> {
    (h.system_drive_ssd == Some(false)).then_some("Your system drive is a hard disk: Windows prefetching helps there")
}
fn rule_global_timer(h: &Hw) -> Option<&'static str> {
    (h.windows_build < 22621).then_some("This Windows version already applies the timer system-wide")
}
/// O driver UCPD (Windows 11 recente) bloqueia apps de terceiros de escrever em chaves de política do
/// Windows (incluindo a dos Widgets), mesmo como administrador. Medido no PC real: "operação não autorizada".
fn rule_ucpd(_: &Hw) -> Option<&'static str> {
    #[cfg(windows)]
    {
        let k = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SYSTEM\CurrentControlSet\Services\UCPD").ok()?;
        let start: u32 = k.get_value("Start").unwrap_or(4);
        if start != 4 {
            return Some("Windows 11 blocks other apps from changing this setting");
        }
    }
    None
}
fn rule_not_laptop(h: &Hw) -> Option<&'static str> {
    h.laptop.then_some("Skipped on laptops: it would cost battery life")
}

#[cfg(windows)]
fn detect_ssd() -> Option<bool> {
    use windows::core::w;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::IO::DeviceIoControl;
    #[repr(C)]
    struct Query { property_id: u32, query_type: u32, extra: [u8; 1] }
    #[repr(C)]
    #[derive(Default)]
    struct SeekPenalty { version: u32, size: u32, incurs: u8 }
    unsafe {
        let h = CreateFileW(w!("\\\\.\\C:"), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None).ok()?;
        let q = Query { property_id: 7, query_type: 0, extra: [0] };
        let mut out = SeekPenalty::default();
        let mut ret = 0u32;
        let ok = DeviceIoControl(
            h,
            0x002D_1400,
            Some(&q as *const _ as *const _),
            std::mem::size_of::<Query>() as u32,
            Some(&mut out as *mut _ as *mut _),
            std::mem::size_of::<SeekPenalty>() as u32,
            Some(&mut ret),
            None,
        )
        .is_ok();
        let _ = CloseHandle(h);
        ok.then_some(out.incurs == 0)
    }
}
#[cfg(not(windows))]
fn detect_ssd() -> Option<bool> {
    None
}

#[cfg(windows)]
fn detect_laptop() -> bool {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut st = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut st).is_ok() && st.BatteryFlag != 128 && st.BatteryFlag != 255 }
}
#[cfg(not(windows))]
fn detect_laptop() -> bool {
    false
}

pub fn hw() -> &'static Hw {
    static HW: std::sync::OnceLock<Hw> = std::sync::OnceLock::new();
    HW.get_or_init(|| {
        let topo = boostora_daemon::cpu_topology::detect_cpu_topology();
        let build = match read_val(Hive::Hklm, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuildNumber") {
            Some(Val::Str(s)) => s.trim().parse().unwrap_or(0),
            _ => 0,
        };
        #[cfg(windows)]
        let ram_gb = {
            use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
            let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            unsafe { let _ = GlobalMemoryStatusEx(&mut m); }
            (m.ullTotalPhys as f64 / 1_073_741_824.0).round() as u32
        };
        #[cfg(not(windows))]
        let ram_gb = 0;
        Hw {
            cpu: topo.cpu_name.clone(),
            physical_cores: topo.total_physical_cores as u32,
            logical_cores: topo.total_logical_processors as u32,
            hybrid: topo.is_hybrid,
            ram_gb,
            windows_build: build,
            system_drive_ssd: detect_ssd(),
            laptop: detect_laptop(),
        }
    })
}

fn ops_sysmain() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Services\SysMain", "Start", Val::Dword(4))]
}
fn ops_prefetch() -> Vec<Op> {
    let p = r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters";
    vec![op(Hive::Hklm, p, "EnablePrefetcher", Val::Dword(0)), op(Hive::Hklm, p, "EnableSuperfetch", Val::Dword(0))]
}
fn ops_mpo() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Microsoft\Windows\Dwm", "OverlayTestMode", Val::Dword(5))]
}
fn ops_global_timer() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\Session Manager\kernel", "GlobalTimerResolutionRequests", Val::Dword(1))]
}
fn ops_power_throttling() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\Power\PowerThrottling", "PowerThrottlingOff", Val::Dword(1))]
}
fn ops_fso() -> Vec<Op> {
    let p = r"System\GameConfigStore";
    vec![
        op(Hive::Hkcu, p, "GameDVR_FSEBehaviorMode", Val::Dword(2)),
        op(Hive::Hkcu, p, "GameDVR_HonorUserFSEBehaviorMode", Val::Dword(1)),
        op(Hive::Hkcu, p, "GameDVR_DXGIHonorFSEWindowsCompatible", Val::Dword(1)),
        op(Hive::Hkcu, p, "GameDVR_EFSEFeatureFlags", Val::Dword(0)),
    ]
}
fn ops_telemetry() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\DataCollection", "AllowTelemetry", Val::Dword(0)),
        op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Services\DiagTrack", "Start", Val::Dword(4)),
    ]
}
fn ops_copilot_off() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot", Val::Dword(1)),
        op(Hive::Hkcu, r"Software\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot", Val::Dword(1)),
    ]
}
fn ops_recall_off() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\WindowsAI", "DisableAIDataAnalysis", Val::Dword(1)),
        op(Hive::Hkcu, r"Software\Policies\Microsoft\Windows\WindowsAI", "DisableAIDataAnalysis", Val::Dword(1)),
    ]
}
fn ops_widgets_off() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Dsh", "AllowNewsAndInterests", Val::Dword(0)),
    ]
}
fn ops_ads_off() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo", "Enabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-338388Enabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-338389Enabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-353694Enabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SubscribedContent-353696Enabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SilentInstalledAppsEnabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SystemPaneSuggestionsEnabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "SoftLandingEnabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "OemPreInstalledAppsEnabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager", "PreInstalledAppsEnabled", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "ShowSyncProviderNotifications", Val::Dword(0)),
    ]
}
fn ops_web_search_off() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\Explorer", "DisableSearchBoxSuggestions", Val::Dword(1)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Search", "BingSearchEnabled", Val::Dword(0)),
    ]
}
fn ops_activity_off() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\System", "EnableActivityFeed", Val::Dword(0)),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\System", "PublishUserActivities", Val::Dword(0)),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\System", "UploadUserActivities", Val::Dword(0)),
    ]
}
fn ops_edge_bg_off() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Edge", "StartupBoostEnabled", Val::Dword(0)),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Edge", "BackgroundModeEnabled", Val::Dword(0)),
    ]
}
fn ops_consumer_off() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\CloudContent", "DisableWindowsConsumerFeatures", Val::Dword(1)),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\CloudContent", "DisableCloudOptimizedContent", Val::Dword(1)),
    ]
}
fn ops_delivery_off() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\DeliveryOptimization", "DODownloadMode", Val::Dword(0)),
    ]
}
fn ops_error_report_off() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Microsoft\Windows\Windows Error Reporting", "Disabled", Val::Dword(1)),
    ]
}
fn ops_ink_off() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, r"Software\Microsoft\InputPersonalization", "RestrictImplicitTextCollection", Val::Dword(1)),
        op(Hive::Hkcu, r"Software\Microsoft\InputPersonalization", "RestrictImplicitInkCollection", Val::Dword(1)),
    ]
}
fn ops_background_apps() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\BackgroundAccessApplications", "GlobalUserDisabled", Val::Dword(1)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Search", "BackgroundAppGlobalToggle", Val::Dword(0)),
    ]
}
fn ops_ui_effects() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Explorer\VisualEffects", "VisualFXSetting", Val::Dword(2)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "EnableTransparency", Val::Dword(0)),
    ]
}
fn ops_fast_startup() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\Session Manager\Power", "HiberbootEnabled", Val::Dword(0))]
}
fn ops_startup_delay() -> Vec<Op> {
    vec![op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Explorer\Serialize", "StartupDelayInMSec", Val::Dword(0))]
}
fn ops_services_trim() -> Vec<Op> {
    ["MapsBroker", "RetailDemo", "Fax", "dmwappushservice", "WMPNetworkSvc"]
        .iter()
        .filter(|s| read_val(Hive::Hklm, &format!(r"SYSTEM\CurrentControlSet\Services\{s}"), "Start").is_some())
        .map(|s| op(Hive::Hklm, &format!(r"SYSTEM\CurrentControlSet\Services\{s}"), "Start", Val::Dword(4)))
        .collect()
}
fn ops_keyboard() -> Vec<Op> {
    let p = r"Control Panel\Keyboard";
    vec![op(Hive::Hkcu, p, "KeyboardDelay", Val::Str("0".into())), op(Hive::Hkcu, p, "KeyboardSpeed", Val::Str("31".into()))]
}

// ─────────────────── definições do plano de energia ───────────────────

#[derive(Clone, Copy)]
pub struct PSet {
    sub: u128,
    setting: u128,
    value: u32,
}

const SUB_PROCESSOR: u128 = 0x54533251_82be_4824_96c1_47b60b740d00;
const SUB_USB: u128 = 0x2a737441_1930_4402_8d77_b2bebba308a3;
const SUB_PCIE: u128 = 0x501a4d13_42af_4429_9fd1_a8218c268e20;
const SUB_DISK: u128 = 0x0012ee47_9041_4b5d_9b77_535fba8b1442;

fn pset_cpu(h: &Hw) -> Vec<PSet> {
    let mut v = vec![
        PSet { sub: SUB_PROCESSOR, setting: 0x893dee8e_2bef_41e0_89c6_b55d0929964c, value: 100 },
        PSet { sub: SUB_PROCESSOR, setting: 0xbe337238_0d82_4146_a960_4f3749d470c7, value: 2 },
    ];
    // Em CPUs com poucos núcleos o parking não se mexe (menos risco de aquecer sem ganho).
    if h.logical_cores >= 8 {
        v.push(PSet { sub: SUB_PROCESSOR, setting: 0x0cc5b647_c1df_4637_891a_dec35c318583, value: 100 });
    }
    v
}
fn pset_hw(_: &Hw) -> Vec<PSet> {
    vec![
        PSet { sub: SUB_USB, setting: 0x48e6b7a6_50f5_4782_a5d4_53bb8f07e226, value: 0 },
        PSet { sub: SUB_PCIE, setting: 0xee12f906_d277_404b_b6da_e5fa1a576df5, value: 0 },
        PSet { sub: SUB_DISK, setting: 0x6738e2c4_e8a5_4a42_b16a_e040e769756e, value: 0 },
    ]
}

fn catalog() -> Vec<Def> {
    let mut v = base_catalog();
    v.extend(plus::defs());
    v
}

fn base_catalog() -> Vec<Def> {
    vec![
        Def { id: "mouse_accel", title: "Turn off mouse acceleration", desc: "Turns off \"Enhance pointer precision\": the cursor moves the same distance whether you move slowly or fast. Games using raw input already ignore it.", category: "Input", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_mouse) },
        Def { id: "input_queue", title: "Shorter mouse and keyboard input queue", desc: "Cuts the event buffer from 100 to 20. The real effect is small, so it is optional.", category: "Input", admin: true, reboot: true, recommended: false, rule: no_rule, kind: Kind::Reg(ops_input_queue) },
        Def { id: "game_mode", title: "Windows Game Mode", desc: "Turns on Game Mode, which prioritises the game and stops Windows Update from interrupting a match.", category: "System", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_game_mode) },
        Def { id: "game_dvr", title: "Turn off background capture (Game DVR)", desc: "Stops the Xbox Game Bar background recording, which costs GPU and disk.", category: "System", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_game_dvr) },
        Def { id: "vrr_windowed", title: "Turn off windowed-game optimisation (VRR)", desc: "Windows changes the monitor refresh rate by itself in windowed games. Turning it off keeps the Hz fixed.", category: "Graphics", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_vrr) },
        Def { id: "hags", title: "Hardware-accelerated GPU scheduling (HAGS)", desc: "The GPU manages its own work queue and the CPU gets freer. Needs a restart and a compatible GPU/driver.", category: "Graphics", admin: true, reboot: true, recommended: true, rule: rule_hags, kind: Kind::Reg(ops_hags) },
        Def { id: "msi_gpu", title: "MSI mode on the graphics card", desc: "The GPU signals the CPU with a direct message instead of a shared line. Recent NVIDIA cards already do this; Boostora shows whether it is already active.", category: "Graphics", admin: true, reboot: true, recommended: false, rule: no_rule, kind: Kind::Reg(ops_msi) },
        Def { id: "mmcss_games", title: "Multimedia priority for games", desc: "Removes the Windows network throttle and gives game tasks high CPU, GPU and disk priority.", category: "System", admin: true, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_mmcss) },
        Def { id: "power_cpu", title: "More responsive CPU (power plan)", desc: "Minimum processor state 100%, aggressive boost and no core parking, only while plugged in.", category: "Power", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Power(pset_cpu) },
        Def { id: "task_offload", title: "Network Task Offload", desc: "Lets the network card handle part of the network work instead of the CPU. Windows ships it on; this only changes anything if someone turned it off.", category: "Network", admin: true, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_task_offload) },
        Def { id: "nic_ethernet_latency", title: "Ethernet card: lowest latency", desc: "Turns off Energy-Efficient Ethernet, Green Ethernet and interrupt moderation on your wired card. They save power but can add small delays. Only settings your card's driver already has are changed.", category: "Network", admin: true, reboot: true, recommended: false, rule: no_rule, kind: Kind::Reg(ops_nic_eth) },
        Def { id: "nic_wifi_perf", title: "Wi-Fi card: full speed", desc: "Sets your Wi-Fi driver to max throughput: no MIMO power save, no U-APSD, throughput booster on. Only settings your driver already has are changed.", category: "Network", admin: true, reboot: true, recommended: false, rule: no_rule, kind: Kind::Reg(ops_nic_wifi) },
        Def { id: "nic_power_off", title: "Network card never sleeps (Wi-Fi and Ethernet)", desc: "Stops Windows turning your Wi-Fi or Ethernet card off to save power, which can cause lag spikes and drops in online games. Takes effect after the network card restarts or the PC reboots. Virtual adapters are not touched.", category: "Network", admin: true, reboot: true, recommended: false, rule: no_rule, kind: Kind::Reg(ops_nic_power) },
        Def { id: "nagle_off", title: "Lower latency in online games (Nagle)", desc: "Sends TCP packets immediately instead of batching them. Only helps games that use TCP; UDP games do not change.", category: "Network", admin: true, reboot: true, recommended: false, rule: no_rule, kind: Kind::Reg(ops_nagle) },
        Def { id: "power_hw", title: "No power saving on USB, PCIe and disk", desc: "Stops Windows from putting USB ports, PCIe links and disks to sleep while plugged in, which can add small delays to mouse, GPU and disk.", category: "Power", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Power(pset_hw) },
        Def { id: "global_timer", title: "Apply the timer resolution system-wide", desc: "On Windows 11 a program's timer request stops applying when its window is hidden. This keeps the 0.5 ms timer active for every program.", category: "System", admin: true, reboot: true, recommended: true, rule: rule_global_timer, kind: Kind::Reg(ops_global_timer) },
        Def { id: "power_throttling", title: "Turn off Windows power throttling", desc: "Stops Windows from slowing background-looking programs, which can wrongly include games and launchers.", category: "Power", admin: true, reboot: false, recommended: true, rule: rule_not_laptop, kind: Kind::Reg(ops_power_throttling) },
        Def { id: "fso_global", title: "Fullscreen optimisations off for games", desc: "Uses true exclusive fullscreen behaviour instead of the Windows borderless-window layer, which can add input delay.", category: "Graphics", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_fso) },
        Def { id: "mpo_off", title: "Turn off Multiplane Overlay (MPO)", desc: "Fixes stutter and flicker seen on some NVIDIA and AMD setups. Safe to revert if you notice nothing.", category: "Graphics", admin: true, reboot: true, recommended: false, rule: no_rule, kind: Kind::Reg(ops_mpo) },
        Def { id: "sysmain_off", title: "Turn off SysMain (Superfetch)", desc: "Stops a background service that pre-loads programs into RAM. Useless on an SSD and it costs disk and CPU.", category: "System", admin: true, reboot: true, recommended: true, rule: rule_ssd_only, kind: Kind::Reg(ops_sysmain) },
        Def { id: "prefetch_off", title: "Turn off Prefetch", desc: "Stops Windows from logging and pre-reading program files, which an SSD does not need.", category: "System", admin: true, reboot: true, recommended: true, rule: rule_ssd_only, kind: Kind::Reg(ops_prefetch) },
        Def { id: "background_apps", title: "Stop apps running in the background", desc: "Windows Store apps stop running in the background, freeing CPU and RAM while you play.", category: "System", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_background_apps) },
        Def { id: "startup_delay", title: "No delay before startup programs", desc: "Windows waits a few seconds before starting your startup programs; this removes the wait.", category: "System", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_startup_delay) },
        Def { id: "keyboard_fast", title: "Faster keyboard response", desc: "Shortest key-repeat delay and fastest repeat rate. It changes how held keys repeat while typing.", category: "Input", admin: false, reboot: false, recommended: false, rule: no_rule, kind: Kind::Reg(ops_keyboard) },
        Def { id: "ui_effects", title: "Lighter Windows visuals", desc: "Best-performance visual effects and no transparency. Frees a little GPU and RAM.", category: "System", admin: false, reboot: false, recommended: false, rule: no_rule, kind: Kind::Reg(ops_ui_effects) },
        Def { id: "fast_startup_off", title: "Turn off Fast Startup", desc: "Makes shut down a real shutdown, which clears driver and memory problems that Fast Startup keeps alive.", category: "System", admin: true, reboot: false, recommended: false, rule: no_rule, kind: Kind::Reg(ops_fast_startup) },
        Def { id: "telemetry_off", title: "Reduce Windows telemetry", desc: "Sets telemetry to the minimum and stops the diagnostics tracking service. Less background traffic and disk use.", category: "System", admin: true, reboot: true, recommended: false, rule: no_rule, kind: Kind::Reg(ops_telemetry) },
        Def { id: "services_trim", title: "Turn off services nobody uses", desc: "Stops the Maps downloader, Retail Demo, Fax, WAP push and Media Sharing services. They are not needed for gaming.", category: "System", admin: true, reboot: true, recommended: false, rule: no_rule, kind: Kind::Reg(ops_services_trim) },
        Def { id: "copilot_off", title: "Turn off Windows Copilot", desc: "Removes the Copilot button and assistant through the official Windows policy.", category: "Debloat", admin: true, reboot: false, recommended: false, rule: no_rule, kind: Kind::Reg(ops_copilot_off) },
        Def { id: "recall_off", title: "Turn off Recall / AI data analysis", desc: "Stops Windows from saving AI snapshots of your screen activity (Windows 11 Copilot+ PCs).", category: "Debloat", admin: true, reboot: false, recommended: false, rule: no_rule, kind: Kind::Reg(ops_recall_off) },
        Def { id: "widgets_off", title: "Turn off Widgets and News", desc: "Stops the Widgets panel and its background process from loading news and weather.", category: "Debloat", admin: true, reboot: true, recommended: false, rule: rule_ucpd, kind: Kind::Reg(ops_widgets_off) },
        Def { id: "ads_off", title: "Remove ads and suggestions", desc: "Turns off the advertising ID, Start menu suggestions, tips and silent installs of promoted apps.", category: "Debloat", admin: false, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_ads_off) },
        Def { id: "web_search_off", title: "Search only my PC (no Bing in Start)", desc: "Start search stops sending what you type to Bing and only looks at your PC.", category: "Debloat", admin: true, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_web_search_off) },
        Def { id: "activity_off", title: "Turn off activity history", desc: "Windows stops recording and uploading the apps and files you open (Timeline).", category: "Debloat", admin: true, reboot: false, recommended: false, rule: no_rule, kind: Kind::Reg(ops_activity_off) },
        Def { id: "edge_bg_off", title: "Stop Edge running in the background", desc: "Edge no longer pre-loads at startup or stays open in the background after closing.", category: "Debloat", admin: true, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_edge_bg_off) },
        Def { id: "consumer_off", title: "Turn off promoted apps and cloud content", desc: "Windows stops installing promoted apps and fetching cloud suggestions.", category: "Debloat", admin: true, reboot: false, recommended: false, rule: no_rule, kind: Kind::Reg(ops_consumer_off) },
        Def { id: "delivery_off", title: "Do not upload updates to other PCs", desc: "Delivery Optimization stops sharing Windows update files with other PCs, saving upload bandwidth.", category: "Debloat", admin: true, reboot: false, recommended: true, rule: no_rule, kind: Kind::Reg(ops_delivery_off) },
        Def { id: "error_report_off", title: "Turn off Windows Error Reporting", desc: "Crash reports are no longer sent to Microsoft. Fewer background tasks after a crash.", category: "Debloat", admin: true, reboot: false, recommended: false, rule: no_rule, kind: Kind::Reg(ops_error_report_off) },
        Def { id: "ink_off", title: "Turn off typing and handwriting collection", desc: "Windows stops collecting how you type and write to personalise suggestions.", category: "Debloat", admin: false, reboot: false, recommended: false, rule: no_rule, kind: Kind::Reg(ops_ink_off) },
        Def { id: "clean_shaders", title: "Clear shader cache (NVIDIA, AMD, DirectX)", desc: "Deletes old caches that can cause stutter. The game rebuilds them on launch, so the first launch can take longer.", category: "Cleanup", admin: false, reboot: false, recommended: false, rule: no_rule, kind: Kind::Action(clean_shader_cache) },
        Def { id: "purge_standby", title: "Free the memory Standby list", desc: "Empties the file cache kept in RAM. Frees memory right away; Windows refills it with use.", category: "Cleanup", admin: true, reboot: false, recommended: false, rule: no_rule, kind: Kind::Action(purge_standby) },
        Def { id: "restore_point", title: "Create a Windows restore point", desc: "Creates a restore point before you change things. Windows only allows one every 24 hours.", category: "Cleanup", admin: true, reboot: false, recommended: false, rule: no_rule, kind: Kind::Action(create_restore_point) },
    ]
}

// ───────────────────────────── API pública ─────────────────────────────

#[derive(Serialize)]
pub struct TweakInfo {
    pub id: String,
    pub title: String,
    pub desc: String,
    pub category: String,
    pub admin: bool,
    pub reboot: bool,
    pub recommended: bool,
    /// "on" | "off" | "partial" | "unsupported" | "action"
    pub state: String,
    pub detail: String,
    pub ok_count: u32,
    pub total: u32,
    /// Motivo para não aplicar neste PC (vazio = aplicável).
    pub skip_reason: String,
    /// Foi aplicado pelo Boostora mas o Windows (ou outro programa) desfez.
    pub drifted: bool,
    pub has_backup: bool,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct TweakResult {
    pub id: String,
    pub ok: bool,
    pub message: String,
}

#[cfg(windows)]
fn guid_of(s: &str) -> Option<windows::core::GUID> {
    u128::from_str_radix(&s.replace('-', ""), 16).ok().map(windows::core::GUID::from_u128)
}

#[cfg(windows)]
fn power_read_one(scheme: &windows::core::GUID, ps: &PSet) -> Option<u32> {
    use windows::core::GUID;
    use windows::Win32::System::Power::PowerReadACValueIndex;
    let (sub, setting) = (GUID::from_u128(ps.sub), GUID::from_u128(ps.setting));
    let mut v = 0u32;
    let r = unsafe { PowerReadACValueIndex(None, Some(scheme as *const GUID), Some(&sub as *const GUID), Some(&setting as *const GUID), &mut v) };
    (r.0 == 0).then_some(v)
}

#[cfg(windows)]
fn power_write_one(scheme: &windows::core::GUID, sub: u128, setting: u128, value: u32) -> Result<(), String> {
    use windows::core::GUID;
    use windows::Win32::System::Power::PowerWriteACValueIndex;
    let (sub, setting) = (GUID::from_u128(sub), GUID::from_u128(setting));
    let r = unsafe { PowerWriteACValueIndex(None, scheme, Some(&sub as *const GUID), Some(&setting as *const GUID), value) };
    if r.0 != 0 {
        return Err(format!("PowerWriteACValueIndex failed (error {})", r.0));
    }
    Ok(())
}

#[cfg(windows)]
fn power_activate(scheme: &str) -> Result<(), String> {
    boostora_daemon::system_tweaks::set_active_power_scheme_guid(scheme).map_err(|e| e.to_string())
}

/// Só as definições que este plano de energia expõe (alguns não têm todas).
#[cfg(windows)]
fn power_current(sets: &[PSet]) -> Option<(String, Vec<(PSet, u32)>)> {
    let scheme = boostora_daemon::system_tweaks::get_active_power_scheme_guid().ok()?;
    let g = guid_of(&scheme)?;
    let cur: Vec<(PSet, u32)> = sets.iter().filter_map(|p| power_read_one(&g, p).map(|v| (*p, v))).collect();
    (!cur.is_empty()).then_some((scheme, cur))
}

#[cfg(not(windows))]
fn power_current(_: &[PSet]) -> Option<(String, Vec<(PSet, u32)>)> {
    None
}

fn power_state(sets: &[PSet]) -> (String, String, u32, u32) {
    let Some((_, cur)) = power_current(sets) else {
        return ("unsupported".into(), "This power plan does not expose these settings.".into(), 0, 0);
    };
    let hits = cur.iter().filter(|(p, v)| *v == p.value).count();
    let state = if hits == cur.len() { "on" } else if hits == 0 { "off" } else { "partial" };
    (state.into(), String::new(), hits as u32, cur.len() as u32)
}

/// O estado dos tweaks por comando (bcdedit, PowerShell) demora centenas de ms. Guarda-se 15 s
/// para a interface não esperar de cada vez que abre a página; apagado ao aplicar ou reverter.
static CMD_STATE_CACHE: std::sync::Mutex<Vec<(&'static str, std::time::Instant, Option<String>)>> = std::sync::Mutex::new(Vec::new());

fn cmd_state_cached(id: &'static str, f: fn() -> Option<String>) -> Option<String> {
    let ttl = std::time::Duration::from_secs(15);
    if let Ok(c) = CMD_STATE_CACHE.lock() {
        if let Some((_, at, v)) = c.iter().find(|(k, _, _)| *k == id) {
            if at.elapsed() < ttl {
                return v.clone();
            }
        }
    }
    let v = f();
    if let Ok(mut c) = CMD_STATE_CACHE.lock() {
        c.retain(|(k, _, _)| *k != id);
        c.push((id, std::time::Instant::now(), v.clone()));
    }
    v
}

fn clear_cmd_state_cache() {
    if let Ok(mut c) = CMD_STATE_CACHE.lock() {
        c.clear();
    }
}

fn info_for(d: Def, backup: &Backup) -> TweakInfo {
            let (mut ok_count, mut total) = (0u32, 0u32);
            let (state, detail) = match d.kind {
                Kind::Reg(f) => {
                    let ops = f();
                    if ops.is_empty() {
                        ("unsupported".to_string(), "Nothing to change was found on this PC.".to_string())
                    } else {
                        let ok = ops.iter().filter(|o| op_matches(o)).count();
                        let st = if ok == ops.len() { "on" } else if ok == 0 { "off" } else { "partial" };
                        ok_count = ok as u32;
                        total = ops.len() as u32;
                        let mut detail = String::new();
                        if d.id == "msi_gpu" && ok == ops.len() {
                            detail = "Already active on this card (the driver already uses MSI)".into();
                        }
                        (st.to_string(), detail)
                    }
                }
                Kind::Power(f) => {
                    let (st, det, ok, tot) = power_state(&f(hw()));
                    ok_count = ok;
                    total = tot;
                    (st, det)
                }
                Kind::Action(_) => ("action".to_string(), String::new()),
                Kind::Cmd(spec) => {
                    let cur = cmd_state_cached(d.id, spec.state);
                    ok_count = 1;
                    total = 1;
                    if cur.as_deref() == Some(plus::BCD_UNREADABLE) {
                        // Só um Administrador lê o arquivo de arranque: sem backup assumimos que está como veio.
                        if backup.cmds.contains_key(d.id) {
                            ("on".to_string(), "Applied by Boostora (only an Administrator can read this setting)".to_string())
                        } else {
                            ok_count = 0;
                            ("off".to_string(), "Current value needs Administrator to read".to_string())
                        }
                    } else if (spec.is_on)(&cur) {
                        ("on".to_string(), String::new())
                    } else {
                        ok_count = 0;
                        ("off".to_string(), String::new())
                    }
                }
            };
            let has_backup = backup.regs.contains_key(d.id) || backup.power_sets.contains_key(d.id) || backup.cmds.contains_key(d.id);
            let skip_reason = (d.rule)(hw()).map(String::from).unwrap_or_default();
            let drifted = has_backup && state != "on" && state != "action";
            TweakInfo {
                id: d.id.into(),
                title: d.title.into(),
                desc: d.desc.into(),
                category: d.category.into(),
                admin: d.admin,
                reboot: d.reboot,
                recommended: d.recommended,
                state,
                detail,
                ok_count,
                total,
                skip_reason,
                drifted,
                has_backup,
            }
}

/// Avalia o catálogo em paralelo: cada tweak consulta o Windows (registo, bcdedit, PowerShell)
/// e em série isto demorava mais de 2 s.
pub fn list(base: &Path) -> Vec<TweakInfo> {
    let backup = load_backup(base);
    eval_parallel(catalog(), &backup)
}

/// Só os tweaks pedidos (usado depois de aplicar ou reverter, para a interface não recarregar tudo).
pub fn list_some(base: &Path, ids: &[String]) -> Vec<TweakInfo> {
    let backup = load_backup(base);
    let defs: Vec<Def> = catalog().into_iter().filter(|d| ids.iter().any(|i| i == d.id)).collect();
    eval_parallel(defs, &backup)
}

fn eval_parallel(defs: Vec<Def>, backup: &Backup) -> Vec<TweakInfo> {
    let _ = hw(); // calcula o hardware uma vez, antes de lançar as threads
    let n = defs.len();
    if n == 0 {
        return Vec::new();
    }
    let workers = n.min(12);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<TweakInfo>>> = (0..n).map(|_| std::sync::Mutex::new(None)).collect();
    let defs: Vec<std::sync::Mutex<Option<Def>>> = defs.into_iter().map(|d| std::sync::Mutex::new(Some(d))).collect();
    std::thread::scope(|sc| {
        for _ in 0..workers {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= n {
                    break;
                }
                let d = defs[i].lock().unwrap().take();
                if let Some(d) = d {
                    let info = info_for(d, backup);
                    *slots[i].lock().unwrap() = Some(info);
                }
            });
        }
    });
    slots.into_iter().filter_map(|m| m.into_inner().ok().flatten()).collect()
}

/// Corre um tweak neste processo (já com as permissões que tiver).
fn run_local(base: &Path, action: &str, id: &str) -> Result<String, String> {
    clear_cmd_state_cache();
    if let Some(key) = id.strip_prefix("dns:") {
        return if action == "apply" { crate::dns::apply(base, key) } else { Err("invalid action".into()) };
    }
    if id.starts_with("app_gpu:") || id.starts_with("app_prio:") {
        let ops = tuner_ops(id).ok_or("This app was not found on your PC.")?;
        return match action {
            "apply" => engine_apply(base, id, &ops).map(|_| "Applied. Restart the app for it to take effect.".to_string()),
            "revert" => engine_revert(base, id).map(|_| "Original value restored.".to_string()),
            _ => Err("invalid action".into()),
        };
    }
    if let Some(cat) = id.strip_prefix("clean:") {
        return if action == "apply" {
            crate::cleaner::clean_one(cat).map(|b| format!("Freed {}.", crate::cleaner::fmt_mb(b)))
        } else {
            Err("invalid action".into())
        };
    }
    if id == "dns" {
        return if action == "revert" { crate::dns::revert(base) } else { Err("invalid action".into()) };
    }
    let defs = catalog();
    let d = defs.iter().find(|d| d.id == id).ok_or("unknown tweak")?;
    match (action, d.kind) {
        ("apply", Kind::Reg(f)) => {
            engine_apply(base, id, &f())?;
            post_hook(id);
            Ok("Applied.".into())
        }
        ("revert", Kind::Reg(_)) => {
            engine_revert(base, id)?;
            post_hook(id);
            Ok("Original value restored.".into())
        }
        ("apply", Kind::Power(f)) => {
            let sets = f(hw());
            let (scheme, cur) = power_current(&sets).ok_or("could not read the power plan")?;
            let mut b = load_backup(base);
            b.power_sets.entry(id.to_string()).or_insert_with(|| {
                (
                    scheme.clone(),
                    cur.iter()
                        .map(|(p, v)| PowerSaved { sub: format!("{:032x}", p.sub), setting: format!("{:032x}", p.setting), orig: *v })
                        .collect(),
                )
            });
            save_backup(base, &b)?;
            #[cfg(windows)]
            {
                let g = guid_of(&scheme).ok_or("invalid power scheme")?;
                for (p, _) in &cur {
                    power_write_one(&g, p.sub, p.setting, p.value)?;
                }
                power_activate(&scheme)?;
            }
            Ok("Applied to the current power plan.".into())
        }
        ("revert", Kind::Power(_)) => {
            let mut b = load_backup(base);
            let (scheme, saved) = b.power_sets.remove(id).ok_or("no power plan backup")?;
            #[cfg(windows)]
            {
                let g = guid_of(&scheme).ok_or("invalid power scheme")?;
                for s in &saved {
                    let sub = u128::from_str_radix(&s.sub, 16).map_err(|e| e.to_string())?;
                    let setting = u128::from_str_radix(&s.setting, 16).map_err(|e| e.to_string())?;
                    power_write_one(&g, sub, setting, s.orig)?;
                }
                power_activate(&scheme)?;
            }
            let _ = (&scheme, &saved);
            save_backup(base, &b)?;
            Ok("Original plan values restored.".into())
        }
        ("apply", Kind::Cmd(spec)) => {
            let mut b = load_backup(base);
            if !b.cmds.contains_key(id) {
                b.cmds.insert(id.to_string(), (spec.state)());
                save_backup(base, &b)?;
            }
            if let Err(e) = (spec.apply)() {
                // não deixa um backup de algo que nunca chegou a mudar
                if !(spec.is_on)(&(spec.state)()) {
                    let mut b = load_backup(base);
                    b.cmds.remove(id);
                    let _ = save_backup(base, &b);
                }
                return Err(e);
            }
            Ok("Applied.".into())
        }
        ("revert", Kind::Cmd(spec)) => {
            let mut b = load_backup(base);
            let orig = b.cmds.remove(id).ok_or("There is no backup for this tweak (Boostora did not apply it).")?;
            if let Err(e) = (spec.revert)(&orig) {
                b.cmds.insert(id.to_string(), orig);
                let _ = save_backup(base, &b);
                return Err(e);
            }
            save_backup(base, &b)?;
            Ok("Original value restored.".into())
        }
        ("apply", Kind::Action(f)) => f(),
        ("revert", Kind::Action(_)) => Err("This action cannot be undone (it does not change settings).".into()),
        _ => Err("invalid action".into()),
    }
}

fn post_hook(id: &str) {
    if id == "mouse_accel" {
        apply_mouse_live();
    }
    if id == "keyboard_fast" {
        apply_keyboard_live();
    }
}

/// Faz o Windows ler já a aceleração do registo, sem precisar de reiniciar sessão.
#[cfg(windows)]
fn apply_mouse_live() {
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_SETMOUSE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
    let get = |n: &str| -> i32 {
        match read_val(Hive::Hkcu, r"Control Panel\Mouse", n) {
            Some(Val::Str(s)) => s.trim().parse().unwrap_or(0),
            _ => 0,
        }
    };
    let mut v = [get("MouseThreshold1"), get("MouseThreshold2"), get("MouseSpeed")];
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETMOUSE, 0, Some(v.as_mut_ptr() as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}
#[cfg(not(windows))]
fn apply_mouse_live() {}

#[cfg(windows)]
fn apply_keyboard_live() {
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_SETKEYBOARDDELAY, SPI_SETKEYBOARDSPEED, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
    let get = |n: &str, d: u32| -> u32 {
        match read_val(Hive::Hkcu, r"Control Panel\Keyboard", n) {
            Some(Val::Str(s)) => s.trim().parse().unwrap_or(d),
            _ => d,
        }
    };
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETKEYBOARDDELAY, get("KeyboardDelay", 1), None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let _ = SystemParametersInfoW(SPI_SETKEYBOARDSPEED, get("KeyboardSpeed", 31), None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}
#[cfg(not(windows))]
fn apply_keyboard_live() {}

// ─────────────────────────── elevação (UAC) ───────────────────────────

#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut el = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut el as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && el.TokenIsElevated != 0
    }
}
#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    true
}

#[cfg(windows)]
fn run_elevated(base: &Path, action: &str, ids: &[String]) -> Result<Vec<TweakResult>, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let result: PathBuf = std::env::temp_dir().join(format!("boostora_tweak_{}.json", std::process::id()));
    let _ = std::fs::remove_file(&result);
    let params = format!(
        "--tweak {action} \"{}\" \"{}\" {}",
        result.display(),
        base.display(),
        ids.join(",")
    );
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let verb = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let par = wide(&params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(par.as_ptr()),
        nShow: 0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|_| "The Administrator request was cancelled (or Windows refused it).".to_string())?;
        WaitForSingleObject(info.hProcess, 120_000);
        let _ = CloseHandle(info.hProcess);
    }
    let raw = std::fs::read_to_string(&result).map_err(|_| "The elevated process returned no result.".to_string())?;
    let _ = std::fs::remove_file(&result);
    serde_json::from_str(&raw).map_err(|e| e.to_string())
}
#[cfg(not(windows))]
fn run_elevated(_: &Path, _: &str, _: &[String]) -> Result<Vec<TweakResult>, String> {
    Err("Windows only".into())
}

fn run_many_local(base: &Path, action: &str, ids: &[String]) -> Vec<TweakResult> {
    ids.iter()
        .map(|id| match run_local(base, action, id) {
            Ok(m) => TweakResult { id: id.clone(), ok: true, message: m },
            Err(e) => TweakResult { id: id.clone(), ok: false, message: e },
        })
        .collect()
}

fn id_needs_admin(defs: &[Def], id: &String) -> bool {
    id == "dns" || id.starts_with("dns:") || id.starts_with("app_prio:") || crate::cleaner::needs_admin(id.strip_prefix("clean:").unwrap_or("")) || defs.iter().find(|d| d.id == id.as_str()).map(|d| d.admin).unwrap_or(false)
}

/// Algum destes pede Administrador (UAC)?
pub fn needs_admin_any(ids: &[String]) -> bool {
    let defs = catalog();
    ids.iter().any(|i| id_needs_admin(&defs, i))
}

/// Ponto de entrada da UI: os que precisam de admin vão todos numa só elevação (um único UAC).
pub fn run(base: &Path, action: &str, ids: &[String]) -> Result<Vec<TweakResult>, String> {
    let defs = catalog();
    let needs_admin = |id: &String| id_needs_admin(&defs, id);
    let (admin_ids, user_ids): (Vec<String>, Vec<String>) = ids.iter().cloned().partition(needs_admin);
    let mut out = run_many_local(base, action, &user_ids);
    if !admin_ids.is_empty() {
        if is_elevated() {
            out.extend(run_many_local(base, action, &admin_ids));
        } else {
            let r = run_elevated(base, action, &admin_ids);
            clear_cmd_state_cache(); // o processo elevado mudou o Windows por fora desta cache
            out.extend(r?);
        }
    }
    clear_cmd_state_cache();
    Ok(out)
}

/// `boostora-ui.exe --tweak <ação> <ficheiro> <pasta> <ids>`: modo auxiliar elevado.
pub fn helper_main(args: &[String]) -> i32 {
    // args: [--tweak, action, result, base, ids]
    if args.len() < 5 {
        return 2;
    }
    let ids: Vec<String> = args[4].split(',').filter(|s| !s.is_empty()).map(String::from).collect();
    let res = run_many_local(Path::new(&args[3]), &args[1], &ids);
    let _ = std::fs::write(&args[2], serde_json::to_string(&res).unwrap_or_default());
    0
}

// ───────────────────────────── App Tuner ─────────────────────────────

pub struct TunerApp {
    pub key: &'static str,
    pub title: &'static str,
    /// Caminhos candidatos (com variáveis de ambiente).
    pub paths: &'static [&'static str],
    /// Prioridade alta via Windows (só para apps de captura/stream).
    pub priority: bool,
}

pub const TUNER_APPS: [TunerApp; 6] = [
    TunerApp { key: "obs", title: "OBS Studio", paths: &[r"%ProgramFiles%\obs-studio\bin\64bit\obs64.exe"], priority: true },
    TunerApp { key: "chrome", title: "Google Chrome", paths: &[r"%ProgramFiles%\Google\Chrome\Application\chrome.exe", r"%ProgramFiles(x86)%\Google\Chrome\Application\chrome.exe", r"%LOCALAPPDATA%\Google\Chrome\Application\chrome.exe"], priority: false },
    TunerApp { key: "edge", title: "Microsoft Edge", paths: &[r"%ProgramFiles(x86)%\Microsoft\Edge\Application\msedge.exe"], priority: false },
    TunerApp { key: "firefox", title: "Firefox", paths: &[r"%ProgramFiles%\Mozilla Firefox\firefox.exe"], priority: false },
    TunerApp { key: "brave", title: "Brave", paths: &[r"%ProgramFiles%\BraveSoftware\Brave-Browser\Application\brave.exe"], priority: false },
    TunerApp { key: "steam", title: "Steam", paths: &[r"%ProgramFiles(x86)%\Steam\steam.exe"], priority: false },
];

fn expand(p: &str) -> String {
    let mut out = p.to_string();
    for var in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Some(v) = std::env::var_os(var) {
            out = out.replace(&format!("%{var}%"), &v.to_string_lossy());
        }
    }
    out
}

fn tuner_exe(app: &TunerApp) -> Option<String> {
    app.paths.iter().map(|p| expand(p)).find(|p| Path::new(p).exists())
}

const GPU_PREF_PATH: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";

fn tuner_ops(id: &str) -> Option<Vec<Op>> {
    let (kind, key) = id.split_once(':')?;
    let app = TUNER_APPS.iter().find(|a| a.key == key)?;
    let exe = tuner_exe(app)?;
    match kind {
        "app_gpu" => Some(vec![op(Hive::Hkcu, GPU_PREF_PATH, &exe, Val::Str("GpuPreference=2;".into()))]),
        "app_prio" if app.priority => {
            let name = Path::new(&exe).file_name()?.to_string_lossy().to_string();
            Some(vec![op(Hive::Hklm, &format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\{name}\PerfOptions"), "CpuPriorityClass", Val::Dword(3))])
        }
        _ => None,
    }
}

#[derive(Serialize)]
pub struct TunerInfo {
    pub key: String,
    pub title: String,
    pub found: bool,
    pub gpu: String,
    pub gpu_backup: bool,
    pub priority_supported: bool,
    pub prio: String,
    pub prio_backup: bool,
}

pub fn tuner_list(base: &Path) -> Vec<TunerInfo> {
    let b = load_backup(base);
    let state = |id: &str| -> String {
        match tuner_ops(id) {
            Some(ops) => if ops.iter().all(op_matches) { "on" } else { "off" }.to_string(),
            None => "na".to_string(),
        }
    };
    TUNER_APPS
        .iter()
        .map(|a| {
            let (g, p) = (format!("app_gpu:{}", a.key), format!("app_prio:{}", a.key));
            TunerInfo {
                key: a.key.into(),
                title: a.title.into(),
                found: tuner_exe(a).is_some(),
                gpu: state(&g),
                gpu_backup: b.regs.contains_key(&g),
                priority_supported: a.priority,
                prio: state(&p),
                prio_backup: b.regs.contains_key(&p),
            }
        })
        .collect()
}

// ───────────────────────────── ações ─────────────────────────────

fn dir_size_and_clear(dir: &Path) -> u64 {
    let mut freed = 0u64;
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            freed += dir_size_and_clear(&p);
            let _ = std::fs::remove_dir(&p);
        } else {
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            if std::fs::remove_file(&p).is_ok() {
                freed += len;
            }
        }
    }
    freed
}

fn clean_shader_cache() -> Result<String, String> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).ok_or("LOCALAPPDATA missing")?;
    let dirs = [
        local.join("NVIDIA").join("DXCache"),
        local.join("NVIDIA").join("GLCache"),
        local.join("D3DSCache"),
        local.join("AMD").join("DxCache"),
        local.join("AMD").join("GLCache"),
    ];
    let mut freed = 0u64;
    let mut found = 0;
    for d in &dirs {
        if d.exists() {
            found += 1;
            freed += dir_size_and_clear(d);
        }
    }
    if found == 0 {
        return Ok("No shader caches found on this PC.".into());
    }
    Ok(format!("Freed {:.1} MB across {found} cache folders. Restart the game.", freed as f64 / 1_048_576.0))
}


#[cfg(windows)]
fn purge_standby() -> Result<String, String> {
    use windows::core::{w, PCSTR, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    if !is_elevated() {
        return Err("Needs Administrator.".into());
    }
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token).map_err(|e| e.to_string())?;
        let mut luid = LUID::default();
        LookupPrivilegeValueW(PCWSTR::null(), w!("SeProfileSingleProcessPrivilege"), &mut luid).map_err(|e| e.to_string())?;
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
        };
        let adj = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
        let _ = CloseHandle(token);
        adj.map_err(|e| e.to_string())?;

        let dll = LoadLibraryW(w!("ntdll.dll")).map_err(|e| e.to_string())?;
        let f = GetProcAddress(dll, PCSTR(b"NtSetSystemInformation\0".as_ptr()));
        let status = match f {
            Some(p) => {
                type F = unsafe extern "system" fn(i32, *mut core::ffi::c_void, u32) -> i32;
                let f: F = std::mem::transmute(p);
                let mut st = 0;
                for mut cmd in [3u32, 4u32] {
                    // 3 = MemoryFlushModifiedList, 4 = MemoryPurgeStandbyList (SystemMemoryListInformation = 80)
                    st = f(80, &mut cmd as *mut u32 as *mut _, 4);
                    if st < 0 {
                        break;
                    }
                }
                st
            }
            None => -1,
        };
        let _ = FreeLibrary(dll);
        if status < 0 {
            return Err(format!("NtSetSystemInformation devolveu 0x{status:08x}"));
        }
    }
    Ok("Modified and Standby memory lists emptied. Windows refills the cache as you use programs.".to_string())
}
#[cfg(not(windows))]
fn purge_standby() -> Result<String, String> {
    Err("Windows only".into())
}

fn create_restore_point() -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Checkpoint-Computer -Description 'Boostora' -RestorePointType MODIFY_SETTINGS -ErrorAction Stop",
        ])
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok("Restore point created.".into())
    } else {
        let e = crate::textenc::decode_console(&out.stderr);
        Err(format!(
            "Windows did not create the restore point (System Protection may be off, or one was made in the last 24 h). {}",
            e.lines().next().unwrap_or("")
        ))
    }
}

// ─────────────────────────── programas de arranque ───────────────────────────

#[derive(Serialize)]
pub struct StartupItem {
    pub name: String,
    pub command: String,
    pub hive: String,
    pub enabled: bool,
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

fn startup_enabled(hive: Hive, name: &str) -> bool {
    let Ok(k) = hive.root().open_subkey_with_flags(APPROVED, KEY_READ) else { return true };
    match k.get_raw_value(name) {
        Ok(v) => v.bytes.first().map(|b| b % 2 == 0).unwrap_or(true),
        Err(_) => true,
    }
}

pub fn list_startup() -> Vec<StartupItem> {
    let mut out = Vec::new();
    for hive in [Hive::Hkcu, Hive::Hklm] {
        let Ok(k) = hive.root().open_subkey_with_flags(RUN, KEY_READ) else { continue };
        for (name, v) in k.enum_values().flatten() {
            let command = String::from_utf8_lossy(&v.bytes).replace('\0', "");
            let command = if v.vtype == REG_SZ || v.vtype == REG_EXPAND_SZ {
                k.get_value::<String, _>(&name).unwrap_or(command)
            } else {
                command
            };
            out.push(StartupItem { name: name.clone(), command, hive: hive.tag().into(), enabled: startup_enabled(hive, &name) });
        }
    }
    out
}

fn set_startup_local(hive: Hive, name: &str, enabled: bool) -> Result<(), String> {
    let (k, _) = hive
        .root()
        .create_subkey_with_flags(APPROVED, KEY_READ | KEY_WRITE)
        .map_err(|e| e.to_string())?;
    let mut bytes = vec![0u8; 12];
    bytes[0] = if enabled { 2 } else { 3 };
    k.set_raw_value(name, &RegValue { bytes, vtype: REG_BINARY }).map_err(|e| e.to_string())
}

pub fn set_startup(name: &str, hive: &str, enabled: bool) -> Result<String, String> {
    let h = Hive::from_tag(hive);
    if name.is_empty() || name.contains('\\') {
        return Err("Invalid name.".into());
    }
    if h == Hive::Hklm && !is_elevated() {
        return Err("This program starts for all users: it needs Boostora as Administrator.".into());
    }
    set_startup_local(h, name, enabled)?;
    Ok(if enabled { "It will start with Windows.".into() } else { "It no longer starts with Windows.".into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vrr_merge_is_idempotent_and_keeps_other_flags() {
        let a = vrr_merge("SwapEffectUpgradeEnable=1;VRROptimizeEnable=1;");
        assert_eq!(a, "SwapEffectUpgradeEnable=1;VRROptimizeEnable=0;");
        assert_eq!(vrr_merge(&a), a);
        assert_eq!(vrr_merge(""), "VRROptimizeEnable=0;");
    }

    #[cfg(windows)]
    #[test]
    fn engine_apply_and_revert_restore_exact_originals() {
        let base = std::env::temp_dir().join(format!("boostora_tw_test_{}", std::process::id()));
        let root = r"Software\BoostoraTest";
        let _ = Hive::Hkcu.root().delete_subkey_all(root);
        // um valor já existente (string) e outro que não existe (dword)
        write_val(Hive::Hkcu, root, "Existing", &Val::Str("orig".into())).unwrap();
        let ops = vec![
            op(Hive::Hkcu, root, "Existing", Val::Str("changed".into())),
            op(Hive::Hkcu, root, "Missing", Val::Dword(7)),
        ];
        assert!(!op_matches(&ops[0]) && !op_matches(&ops[1]));
        engine_apply(&base, "t", &ops).unwrap();
        assert!(op_matches(&ops[0]) && op_matches(&ops[1]));
        // aplicar de novo não pode sobrescrever o original guardado
        engine_apply(&base, "t", &ops).unwrap();
        engine_revert(&base, "t").unwrap();
        assert_eq!(read_val(Hive::Hkcu, root, "Existing"), Some(Val::Str("orig".into())));
        assert_eq!(read_val(Hive::Hkcu, root, "Missing"), None);
        assert!(engine_revert(&base, "t").is_err());
        let _ = Hive::Hkcu.root().delete_subkey_all(root);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn catalog_reads_real_state_without_changing_anything() {
        let base = std::env::temp_dir().join("boostora_tw_list_test");
        let items = list(&base);
        assert!(items.len() >= 12);
        for i in &items {
            println!("{:14} {:11} {}", i.id, i.state, i.detail);
        }
        println!("startup: {}", list_startup().len());
        assert!(items.iter().any(|i| i.id == "mouse_accel" && i.state != "unsupported"));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Mexe no registo REAL do utilizador atual e repõe tudo. Corre com `--ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn real_roundtrip_user_tweaks() {
        let base = std::env::temp_dir().join("boostora_tw_real_test");
        let _ = std::fs::remove_dir_all(&base);
        let ids = ["mouse_accel", "game_mode", "game_dvr", "vrr_windowed", "power_cpu", "ads_off", "ink_off"];
        let snap = |id: &str| -> String {
            let i = list(&base).into_iter().find(|i| i.id == id).unwrap();
            format!("{}|{}|{}", i.state, i.ok_count, i.detail)
        };
        let before: Vec<String> = ids.iter().map(|i| snap(i)).collect();
        let raw_before = (
            read_val(Hive::Hkcu, r"Control Panel\Mouse", "MouseSpeed"),
            read_val(Hive::Hkcu, VRR_PATH, VRR_NAME),
            read_val(Hive::Hkcu, r"Software\Microsoft\GameBar", "AutoGameModeEnabled"),
        );
        let ids_s: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        let res = run(&base, "apply", &ids_s).unwrap();
        for r in &res { println!("apply {} ok={} {}", r.id, r.ok, r.message); }
        for id in ids {
            let st = list(&base).into_iter().find(|i| i.id == id).unwrap();
            println!("after apply {id}: {} {}/{} {}", st.state, st.ok_count, st.total, st.detail);
        }
        let res = run(&base, "revert", &ids_s).unwrap();
        for r in &res { println!("revert {} ok={} {}", r.id, r.ok, r.message); }
        let after: Vec<String> = ids.iter().map(|i| snap(i)).collect();
        let raw_after = (
            read_val(Hive::Hkcu, r"Control Panel\Mouse", "MouseSpeed"),
            read_val(Hive::Hkcu, VRR_PATH, VRR_NAME),
            read_val(Hive::Hkcu, r"Software\Microsoft\GameBar", "AutoGameModeEnabled"),
        );
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(before, after);
        assert_eq!(raw_before, raw_after);
    }
}
