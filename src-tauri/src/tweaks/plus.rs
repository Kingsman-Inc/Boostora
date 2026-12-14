//! Extra tweaks (the ones other optimizers ship that Boostora did not have yet).
//!
//! Same rules as the rest of the catalogue: the original value is saved before anything changes and
//! every tweak can be reverted. Registry tweaks reuse the normal engine; the few that need a Windows
//! command (`bcdedit`, `powercfg /h`, memory compression) use a small `CmdSpec` with the same backup.
//!
//! Deliberately NOT here:
//! * Anything that touches the game process of an online / anti-cheat title (Valorant, Fortnite, Apex,
//!   CS2, GTA Online): Boostora never does that, so per-game priority is only offered for creative and
//!   developer apps.
//! * "Turn off performance counters": Boostora's own overlay and tools like MSI Afterburner need them.
//! * Switching off Windows driver signature checks and Defender exclusions: too much security for no FPS.

use super::*;
use std::os::windows::process::CommandExt;

// ───────────────────────────── comandos ─────────────────────────────

pub(super) struct CmdSpec {
    /// Valor atual (para guardar como original e para mostrar o estado).
    pub state: fn() -> Option<String>,
    pub is_on: fn(&Option<String>) -> bool,
    pub apply: fn() -> Result<(), String>,
    pub revert: fn(&Option<String>) -> Result<(), String>,
}

fn run_cmd(exe: &str, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(exe)
        .args(args)
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| format!("{exe}: {e}"))?;
    let so = crate::textenc::decode_console(&out.stdout);
    if out.status.success() {
        Ok(so)
    } else {
        let se = crate::textenc::decode_console(&out.stderr);
        let msg = if se.trim().is_empty() { so } else { se };
        Err(format!("{exe} failed: {}", msg.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim()))
    }
}

/// Valor (em minúsculas) de um elemento do bcdedit, ex.: "disabledynamictick" -> "yes".
pub(super) fn parse_bcd(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if it.next().map(|k| k.eq_ignore_ascii_case(key)).unwrap_or(false) {
            return it.next().map(|v| v.to_lowercase());
        }
    }
    None
}

/// Valor devolvido quando o Windows não deixa ler o arquivo de arranque (só um Administrador o lê).
pub(super) const BCD_UNREADABLE: &str = "?unreadable";

fn bcd(key: &str) -> Option<String> {
    match run_cmd("bcdedit", &["/enum", "{current}"]) {
        Ok(t) => parse_bcd(&t, key),
        Err(_) => Some(BCD_UNREADABLE.to_string()),
    }
}

fn is_yes(v: &str) -> bool {
    matches!(v, "yes" | "sim" | "ja" | "oui" | "si" | "sí" | "true")
}

fn bcd_set(key: &str, val: &str) -> Result<(), String> {
    run_cmd("bcdedit", &["/set", key, val]).map(|_| ())
}
fn bcd_restore(key: &str, orig: &Option<String>) -> Result<(), String> {
    match orig.as_deref().filter(|v| *v != BCD_UNREADABLE) {
        Some(v) => {
            // "yes" pode ter vindo localizado ("sim"): o bcdedit só aceita a forma inglesa.
            let v = if is_yes(v) { "yes" } else { v };
            bcd_set(key, v)
        }
        None => run_cmd("bcdedit", &["/deletevalue", key]).map(|_| ()),
    }
}

pub(super) static DYNTICK: CmdSpec = CmdSpec {
    state: || bcd("disabledynamictick"),
    is_on: |s| s.as_deref().map(is_yes).unwrap_or(false),
    apply: || bcd_set("disabledynamictick", "yes"),
    revert: |o| bcd_restore("disabledynamictick", o),
};

pub(super) static HYPERVISOR: CmdSpec = CmdSpec {
    state: || bcd("hypervisorlaunchtype"),
    is_on: |s| s.as_deref() == Some("off"),
    apply: || bcd_set("hypervisorlaunchtype", "off"),
    revert: |o| match o.as_deref().filter(|v| *v != BCD_UNREADABLE) {
        Some(v) => bcd_set("hypervisorlaunchtype", v),
        None => bcd_set("hypervisorlaunchtype", "auto"),
    },
};

pub(super) static HIBERNATE: CmdSpec = CmdSpec {
    state: || match read_val(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\Power", "HibernateEnabled") {
        Some(Val::Dword(d)) => Some(d.to_string()),
        _ => None,
    },
    is_on: |s| s.as_deref() == Some("0"),
    apply: || run_cmd("powercfg", &["/h", "off"]).map(|_| ()),
    revert: |o| {
        if o.as_deref() == Some("0") {
            Ok(()) // já estava desligada antes: nada a repor
        } else {
            run_cmd("powercfg", &["/h", "on"]).map(|_| ())
        }
    },
};

fn ps(script: &str) -> Result<String, String> {
    run_cmd("powershell", &["-NoProfile", "-NonInteractive", "-Command", script])
}

pub(super) static MEM_COMPRESSION: CmdSpec = CmdSpec {
    state: || ps("(Get-MMAgent).MemoryCompression").ok().map(|s| s.trim().to_lowercase()),
    is_on: |s| s.as_deref() == Some("false"),
    apply: || ps("Disable-MMAgent -MemoryCompression -ErrorAction Stop").map(|_| ()),
    revert: |o| {
        if o.as_deref() == Some("false") {
            Ok(()) // já estava desligada antes
        } else {
            ps("Enable-MMAgent -MemoryCompression -ErrorAction Stop").map(|_| ())
        }
    },
};

// ───────────────────────────── registo ─────────────────────────────

fn ops_tdr() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers", "TdrDelay", Val::Dword(10))]
}

/// 0x26 = quanta curtos, variáveis, impulso 3:1 para a janela em primeiro plano.
fn ops_foreground() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\PriorityControl", "Win32PrioritySeparation", Val::Dword(0x26))]
}

/// 0x80000001 = "gerido pelo sistema" + atualização do último acesso desligada.
fn ops_ntfs_last_access() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\FileSystem", "NtfsDisableLastAccessUpdate", Val::Dword(0x8000_0001))]
}

fn ops_kernel_in_ram() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management", "DisablePagingExecutive", Val::Dword(1))]
}

fn ops_modern_standby() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\Power", "PlatformAoAcOverride", Val::Dword(0))]
}

/// Só os serviços que existem neste Windows.
fn svc_off(names: &[&str]) -> Vec<Op> {
    names
        .iter()
        .filter(|s| read_val(Hive::Hklm, &format!(r"SYSTEM\CurrentControlSet\Services\{s}"), "Start").is_some())
        .map(|s| op(Hive::Hklm, &format!(r"SYSTEM\CurrentControlSet\Services\{s}"), "Start", Val::Dword(4)))
        .collect()
}
fn ops_indexer() -> Vec<Op> {
    svc_off(&["WSearch"])
}
fn ops_xbox_services() -> Vec<Op> {
    svc_off(&["XblAuthManager", "XblGameSave", "XboxNetApiSvc", "XboxGipSvc"])
}
fn ops_xbox_presence() -> Vec<Op> {
    svc_off(&["BcastDVRUserService"])
}
fn ops_remote_registry() -> Vec<Op> {
    svc_off(&["RemoteRegistry"])
}
fn ops_spooler() -> Vec<Op> {
    svc_off(&["Spooler"])
}

fn ops_gamebar_panel() -> Vec<Op> {
    vec![op(Hive::Hkcu, r"Software\Microsoft\GameBar", "ShowStartupPanel", Val::Dword(0))]
}
fn ops_gamedvr_policy() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\GameDVR", "AllowGameDVR", Val::Dword(0))]
}
fn ops_cortana() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\Windows Search", "AllowCortana", Val::Dword(0))]
}
fn ops_taskbar_clean() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Search", "SearchboxTaskbarMode", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "ShowTaskViewButton", Val::Dword(0)),
    ]
}
fn ops_settings_sync() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\SettingSync", "DisableSettingSync", Val::Dword(2)),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\SettingSync", "DisableSettingSyncUserOverride", Val::Dword(1)),
    ]
}
fn ops_chrome_bg() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Policies\Google\Chrome", "BackgroundModeEnabled", Val::Dword(0))]
}
fn ops_brave_bg() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Policies\BraveSoftware\Brave", "BackgroundModeEnabled", Val::Dword(0))]
}
fn ops_ipv6_off() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Services\Tcpip6\Parameters", "DisabledComponents", Val::Dword(0xFF))]
}

// ── de risco (segurança a troco de poucos por cento) ──

fn ops_mitigations_off() -> Vec<Op> {
    let p = r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management";
    vec![op(Hive::Hklm, p, "FeatureSettingsOverride", Val::Dword(3)), op(Hive::Hklm, p, "FeatureSettingsOverrideMask", Val::Dword(3))]
}
fn ops_vbs_off() -> Vec<Op> {
    // Só o VBS. A Integridade da Memória (HVCI) depende dele e tem o seu próprio tweak (hvci_off):
    // duas entradas a escrever a mesma chave estragavam o "reverter" em lote.
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\DeviceGuard", "EnableVirtualizationBasedSecurity", Val::Dword(0))]
}

// ── prioridade para apps criativas / de desenvolvimento (IFEO) ──

const IFEO: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
fn ifeo(exes: &[&str]) -> Vec<Op> {
    // CpuPriorityClass 3 = HIGH (não "tempo real")
    exes.iter().map(|e| op(Hive::Hklm, &format!(r"{IFEO}\{e}\PerfOptions"), "CpuPriorityClass", Val::Dword(3))).collect()
}
fn ops_prio_obs() -> Vec<Op> {
    ifeo(&["obs64.exe", "obs32.exe", "Streamlabs OBS.exe"])
}
fn ops_prio_video() -> Vec<Op> {
    ifeo(&["Adobe Premiere Pro.exe", "AfterFX.exe", "Resolve.exe", "Adobe Media Encoder.exe"])
}
fn ops_prio_design() -> Vec<Op> {
    ifeo(&["Photoshop.exe", "Illustrator.exe", "lightroom.exe", "Figma.exe"])
}
fn ops_prio_dev() -> Vec<Op> {
    ifeo(&["Code.exe", "idea64.exe", "pycharm64.exe", "rider64.exe", "webstorm64.exe", "goland64.exe"])
}

// ── AMD: sem Ultra Low Power State ──

fn ops_amd_ulps() -> Vec<Op> {
    let base = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let mut out = Vec::new();
    let Ok(root) = Hive::Hklm.root().open_subkey_with_flags(base, KEY_READ) else { return out };
    for sub in root.enum_keys().flatten() {
        if sub.len() != 4 || !sub.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(k) = root.open_subkey_with_flags(&sub, KEY_READ) else { continue };
        let desc: String = k.get_value("DriverDesc").unwrap_or_default();
        let low = desc.to_lowercase();
        if (low.contains("amd") || low.contains("radeon")) && k.get_value::<u32, _>("EnableUlps").is_ok() {
            out.push(op(Hive::Hklm, &format!(r"{base}\{sub}"), "EnableUlps", Val::Dword(0)));
        }
    }
    out
}

// ───────────────────────── plano de energia ─────────────────────────

/// IDLEDISABLE=1: a CPU deixa de entrar em estados de baixo consumo (C-states).
fn pset_no_cstates(_: &Hw) -> Vec<PSet> {
    vec![PSet { sub: SUB_PROCESSOR, setting: 0x5d76a2ca_e8c0_402f_a133_2158492d58ad, value: 1 }]
}

// ───────────── privacidade, serviços e conforto (terceira leva) ─────────────

const CLOUD: &str = r"SOFTWARE\Policies\Microsoft\Windows\CloudContent";
const EXPLORER_ADV: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";

fn ops_spotlight() -> Vec<Op> {
    vec![
        op(Hive::Hklm, CLOUD, "DisableWindowsSpotlightFeatures", Val::Dword(1)),
        op(Hive::Hklm, CLOUD, "DisableSoftLanding", Val::Dword(1)),
    ]
}
fn ops_tailored() -> Vec<Op> {
    vec![op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Privacy", "TailoredExperiencesWithDiagnosticDataEnabled", Val::Dword(0))]
}
fn ops_cei() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\SQMClient\Windows", "CEIPEnable", Val::Dword(0)),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\AppCompat", "AITEnable", Val::Dword(0)),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\AppCompat", "DisableInventory", Val::Dword(1)),
    ]
}
fn ops_compat_assistant() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\AppCompat", "DisablePCA", Val::Dword(1))]
}
fn ops_location() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\LocationAndSensors", "DisableLocation", Val::Dword(1)),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\LocationAndSensors", "DisableSensors", Val::Dword(1)),
    ]
}
fn ops_speech() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, r"Software\Microsoft\Speech_OneCore\Settings\OnlineSpeechPrivacy", "HasAccepted", Val::Dword(0)),
    ]
}
fn ops_cloud_clipboard() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\System", "AllowCrossDeviceClipboard", Val::Dword(0)),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\System", "AllowClipboardHistory", Val::Dword(0)),
    ]
}
fn ops_shared_experiences() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\System", "EnableCdp", Val::Dword(0))]
}
fn ops_start_recommended() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, EXPLORER_ADV, "Start_TrackDocs", Val::Dword(0)),
        op(Hive::Hkcu, EXPLORER_ADV, "Start_IrisRecommendations", Val::Dword(0)),
    ]
}
fn ops_quick_access() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Explorer", "ShowFrequent", Val::Dword(0)),
        op(Hive::Hkcu, r"Software\Microsoft\Windows\CurrentVersion\Explorer", "ShowRecent", Val::Dword(0)),
    ]
}
fn ops_store_autoupdate() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\WindowsStore", "AutoDownload", Val::Dword(2))]
}
fn ops_driver_updates() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate", "ExcludeWUDriversInQualityUpdate", Val::Dword(1))]
}
fn ops_restart_apps() -> Vec<Op> {
    vec![op(Hive::Hkcu, r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon", "RestartApps", Val::Dword(0))]
}
fn ops_extra_services() -> Vec<Op> {
    svc_off(&["wisvc", "lfsvc"])
}
fn ops_browser_telemetry() -> Vec<Op> {
    let mut out = Vec::new();
    for (key, policy, name, val) in [
        ("chrome", r"SOFTWARE\Policies\Google\Chrome", "MetricsReportingEnabled", 0),
        ("edge", r"SOFTWARE\Policies\Microsoft\Edge", "MetricsReportingEnabled", 0),
        ("brave", r"SOFTWARE\Policies\BraveSoftware\Brave", "MetricsReportingEnabled", 0),
        ("firefox", r"SOFTWARE\Policies\Mozilla\Firefox", "DisableTelemetry", 1),
    ] {
        if TUNER_APPS.iter().any(|a| a.key == key && tuner_exe(a).is_some()) {
            out.push(op(Hive::Hklm, policy, name, Val::Dword(val)));
        }
    }
    out
}
fn ops_shutdown_fast() -> Vec<Op> {
    vec![
        op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control", "WaitToKillServiceTimeout", Val::Str("2000".into())),
        op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\System", "ShutdownWarningDialogTimeout", Val::Dword(2)),
    ]
}
fn ops_sticky_keys() -> Vec<Op> {
    vec![
        op(Hive::Hkcu, r"Control Panel\Accessibility\StickyKeys", "Flags", Val::Str("506".into())),
        op(Hive::Hkcu, r"Control Panel\Accessibility\Keyboard Response", "Flags", Val::Str("122".into())),
        op(Hive::Hkcu, r"Control Panel\Accessibility\ToggleKeys", "Flags", Val::Str("58".into())),
    ]
}
fn ops_aero_shake() -> Vec<Op> {
    vec![op(Hive::Hkcu, EXPLORER_ADV, "DisallowShaking", Val::Dword(1))]
}
fn ops_snap_assist() -> Vec<Op> {
    vec![op(Hive::Hkcu, r"Control Panel\Desktop", "SnapAssist", Val::Str("0".into()))]
}
fn ops_file_extensions() -> Vec<Op> {
    vec![op(Hive::Hkcu, EXPLORER_ADV, "HideFileExt", Val::Dword(0))]
}
fn ops_hidden_files() -> Vec<Op> {
    vec![op(Hive::Hkcu, EXPLORER_ADV, "Hidden", Val::Dword(1))]
}
fn ops_long_paths() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\FileSystem", "LongPathsEnabled", Val::Dword(1))]
}
fn ops_taskbar_left() -> Vec<Op> {
    vec![op(Hive::Hkcu, EXPLORER_ADV, "TaskbarAl", Val::Dword(0))]
}
fn ops_clock_seconds() -> Vec<Op> {
    vec![op(Hive::Hkcu, EXPLORER_ADV, "ShowSecondsInSystemClock", Val::Dword(1))]
}
fn ops_hide_chat() -> Vec<Op> {
    vec![op(Hive::Hkcu, EXPLORER_ADV, "TaskbarMn", Val::Dword(0))]
}
fn ops_open_this_pc() -> Vec<Op> {
    vec![op(Hive::Hkcu, EXPLORER_ADV, "LaunchTo", Val::Dword(1))]
}
fn ops_classic_volume() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\MTCUVC", "EnableMtcUvc", Val::Dword(0))]
}
fn ops_hvci_off() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity", "Enabled", Val::Dword(0))]
}
fn ops_qos_games() -> Vec<Op> {
    // Política QoS (como a do gpedit): marca com DSCP 46 o tráfego UDP de todas as apps.
    let k = r"SOFTWARE\Policies\Microsoft\Windows\QoS\Boostora-UDP";
    vec![
        op(Hive::Hklm, k, "Version", Val::Str("1.0".into())),
        op(Hive::Hklm, k, "Application Name", Val::Str("*".into())),
        op(Hive::Hklm, k, "Protocol", Val::Str("UDP".into())),
        op(Hive::Hklm, k, "Local Port", Val::Str("*".into())),
        op(Hive::Hklm, k, "Local IP", Val::Str("*".into())),
        op(Hive::Hklm, k, "Remote Port", Val::Str("*".into())),
        op(Hive::Hklm, k, "Remote IP", Val::Str("*".into())),
        op(Hive::Hklm, k, "DSCP Value", Val::Str("46".into())),
        op(Hive::Hklm, k, "Throttle Rate", Val::Str("-1".into())),
    ]
}
fn ops_smartscreen_off() -> Vec<Op> {
    vec![op(Hive::Hklm, r"SOFTWARE\Policies\Microsoft\Windows\System", "EnableSmartScreen", Val::Dword(0))]
}

// ─────────────────────────────── regras ───────────────────────────────

fn rule_ram16(h: &Hw) -> Option<&'static str> {
    (h.ram_gb < 16).then_some("Needs 16 GB of RAM or more (below that, memory compression helps)")
}
fn rule_laptop_battery(h: &Hw) -> Option<&'static str> {
    h.laptop.then_some("Skipped on laptops: it costs battery life")
}
fn rule_not_amd_not_laptop(h: &Hw) -> Option<&'static str> {
    if h.laptop {
        return Some("Skipped on laptops: more heat and less battery");
    }
    h.cpu.to_lowercase().contains("amd").then_some("Skipped on AMD Ryzen: it hurts Precision Boost")
}


// ─────────────────── ficheiros de configuração de apps ───────────────────
//
// Só mexem numa chave de cada vez, guardam o valor que lá estava e só correm com a app FECHADA
// (senão ela reescreve o ficheiro ao sair e desfaz a mudança).

fn write_text(p: &Path, s: &str) -> Result<(), String> {
    let tmp = p.with_extension("boostora_tmp");
    std::fs::write(&tmp, s).map_err(|e| format!("{}: {e}", p.display()))?;
    std::fs::rename(&tmp, p).map_err(|e| format!("{}: {e}", p.display()))
}

fn must_be_closed(image: &str, name: &str) -> Result<(), String> {
    if crate::cleaner::is_running(image) {
        Err(format!("Close {name} first: it rewrites its settings when it exits and would undo the change."))
    } else {
        Ok(())
    }
}

fn eol_of(line: &str) -> &'static str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

/// Valor de `"chave"  "valor"` (Valve KeyValues), primeira ocorrência.
pub(super) fn vdf_get(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let q: Vec<&str> = line.trim().split('"').collect();
        if q.len() >= 4 && q[0].trim().is_empty() && q[1].eq_ignore_ascii_case(key) {
            return Some(q[3].to_string());
        }
    }
    None
}

/// Troca o valor de `"chave"`; se não existir, cria-a no início do bloco `"system"`.
pub(super) fn vdf_set(text: &str, key: &str, val: &str) -> Option<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut out = String::new();
    let mut done = false;
    for line in &lines {
        let q: Vec<&str> = line.trim().split('"').collect();
        if !done && q.len() >= 4 && q[0].trim().is_empty() && q[1].eq_ignore_ascii_case(key) {
            let indent: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            out.push_str(&format!("{indent}\"{key}\"\t\t\"{val}\"{}", eol_of(line)));
            done = true;
        } else {
            out.push_str(line);
        }
    }
    if done {
        return Some(out);
    }
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        out.push_str(lines[i]);
        if !done && lines[i].trim().eq_ignore_ascii_case("\"system\"") && lines.get(i + 1).map(|l| l.trim() == "{").unwrap_or(false) {
            out.push_str(lines[i + 1]);
            let eol = eol_of(lines[i + 1]);
            out.push_str(&format!("\t\t\"{key}\"\t\t\"{val}\"{}", if eol.is_empty() { "\n" } else { eol }));
            done = true;
            i += 1;
        }
        i += 1;
    }
    done.then_some(out)
}

/// Valor de `chave=valor` dentro de `[secção]` (INI).
pub(super) fn ini_get(text: &str, section: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            inside = t.trim_matches(|c| c == '[' || c == ']').eq_ignore_ascii_case(section);
        } else if inside {
            if let Some((k, v)) = t.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

pub(super) fn ini_set(text: &str, section: &str, key: &str, val: &str) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::new();
    let (mut inside, mut done, mut seen_section) = (false, false, false);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    for line in &lines {
        let t = line.trim();
        if t.starts_with('[') {
            if inside && !done {
                out.push_str(&format!("{key}={val}{eol}"));
                done = true;
            }
            inside = t.trim_matches(|c| c == '[' || c == ']').eq_ignore_ascii_case(section);
            seen_section |= inside;
            out.push_str(line);
            continue;
        }
        if inside && !done {
            if let Some((k, _)) = t.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    out.push_str(&format!("{key}={val}{}", eol_of(line)));
                    done = true;
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    if !done {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(eol);
        }
        if !seen_section {
            out.push_str(&format!("[{section}]{eol}"));
        }
        out.push_str(&format!("{key}={val}{eol}"));
    }
    out
}

// ── Steam: overlay no jogo ──

fn steam_configs() -> Vec<PathBuf> {
    let Some(Val::Str(root)) = read_val(Hive::Hkcu, r"Software\Valve\Steam", "SteamPath") else { return vec![] };
    let ud = Path::new(&root.replace('/', "\\")).join("userdata");
    let mut v: Vec<PathBuf> = std::fs::read_dir(ud)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join(r"config\localconfig.vdf"))
        .filter(|p| p.exists())
        .collect();
    v.sort();
    v
}

fn steam_state() -> Option<String> {
    let cfgs = steam_configs();
    if cfgs.is_empty() {
        return None;
    }
    Some(
        cfgs.iter()
            .map(|p| std::fs::read_to_string(p).ok().and_then(|t| vdf_get(&t, "EnableGameOverlay")).unwrap_or_else(|| "-".into()))
            .collect::<Vec<_>>()
            .join(","),
    )
}

fn steam_write(values: &[String]) -> Result<(), String> {
    must_be_closed("steam.exe", "Steam")?;
    let cfgs = steam_configs();
    if cfgs.is_empty() {
        return Err("Steam was not found on this PC.".into());
    }
    for (i, p) in cfgs.iter().enumerate() {
        let v = values.get(i).map(|s| s.as_str()).unwrap_or("1");
        let v = if v == "-" { "1" } else { v }; // sem valor guardado = o padrão do Steam (overlay ligado)
        let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let new = vdf_set(&text, "EnableGameOverlay", v).ok_or("Could not find the settings block in Steam's config file.")?;
        if new != text {
            write_text(p, &new)?;
        }
    }
    Ok(())
}

pub(super) static STEAM_OVERLAY: CmdSpec = CmdSpec {
    state: steam_state,
    is_on: |s| s.as_deref().map(|v| !v.is_empty() && v.split(',').all(|x| x == "0")).unwrap_or(false),
    apply: || steam_write(&vec!["0".to_string(); steam_configs().len()]),
    revert: |o| steam_write(&o.as_deref().unwrap_or("").split(',').map(String::from).collect::<Vec<_>>()),
};

// ── Discord: aceleração por hardware ──

fn discord_settings() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join(r"discord\settings.json")).filter(|p| p.exists())
}

fn discord_state() -> Option<String> {
    let text = std::fs::read_to_string(discord_settings()?).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("enableHardwareAcceleration").and_then(|b| b.as_bool()).map(|b| b.to_string())
}

fn discord_write(value: Option<bool>) -> Result<(), String> {
    must_be_closed("Discord.exe", "Discord")?;
    let p = discord_settings().ok_or("Discord was not found on this PC.")?;
    let text = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
    let mut v: serde_json::Value = serde_json::from_str(&text).map_err(|_| "Discord's settings file is not valid JSON; left untouched.".to_string())?;
    let obj = v.as_object_mut().ok_or("Discord's settings file has an unexpected shape.")?;
    match value {
        Some(b) => {
            obj.insert("enableHardwareAcceleration".into(), serde_json::Value::Bool(b));
        }
        None => {
            obj.remove("enableHardwareAcceleration");
        }
    }
    write_text(&p, &serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?)
}

pub(super) static DISCORD_HW: CmdSpec = CmdSpec {
    state: discord_state,
    is_on: |s| s.as_deref() == Some("false"),
    apply: || discord_write(Some(false)),
    revert: |o| discord_write(o.as_deref().map(|v| v == "true")),
};

// ── OBS: browser sources sem GPU e sem atualizações automáticas ──

fn obs_ini() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join(r"obs-studio\global.ini")).filter(|p| p.exists())
}

fn obs_state() -> Option<String> {
    let t = std::fs::read_to_string(obs_ini()?).ok()?;
    let g = |k: &str| ini_get(&t, "General", k).unwrap_or_else(|| "-".into()).to_lowercase();
    Some(format!("{}|{}", g("BrowserHWAccel"), g("EnableAutoUpdates")))
}

fn obs_write(hw: &str, upd: &str) -> Result<(), String> {
    must_be_closed("obs64.exe", "OBS")?;
    let p = obs_ini().ok_or("OBS was not found on this PC.")?;
    let t = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
    let t = ini_set(&t, "General", "BrowserHWAccel", hw);
    let t = ini_set(&t, "General", "EnableAutoUpdates", upd);
    write_text(&p, &t)
}

pub(super) static OBS_LITE: CmdSpec = CmdSpec {
    state: obs_state,
    is_on: |s| s.as_deref() == Some("false|false"),
    apply: || obs_write("false", "false"),
    revert: |o| {
        let o = o.clone().unwrap_or_default();
        let (a, b) = o.split_once('|').unwrap_or(("-", "-"));
        let norm = |x: &str| if x == "false" { "false" } else { "true" }; // "-" = padrão do OBS (ligado)
        obs_write(norm(a), norm(b))
    },
};

// ── navegadores: sem aceleração por hardware nem pré-carregamento (política) ──

fn ops_browser_perf() -> Vec<Op> {
    let mut out = Vec::new();
    for (key, policy) in [("chrome", r"SOFTWARE\Policies\Google\Chrome"), ("edge", r"SOFTWARE\Policies\Microsoft\Edge"), ("brave", r"SOFTWARE\Policies\BraveSoftware\Brave")] {
        if TUNER_APPS.iter().any(|a| a.key == key && tuner_exe(a).is_some()) {
            out.push(op(Hive::Hklm, policy, "HardwareAccelerationModeEnabled", Val::Dword(0)));
            out.push(op(Hive::Hklm, policy, "NetworkPredictionOptions", Val::Dword(2)));
        }
    }
    out
}

// ── pagefile fixo (1,5× a RAM) ──

pub(super) static PAGEFILE: CmdSpec = CmdSpec {
    state: || ps("(Get-CimInstance Win32_ComputerSystem).AutomaticManagedPagefile").ok().map(|s| s.trim().to_lowercase()),
    is_on: |s| s.as_deref() == Some("false"),
    apply: || {
        ps(r#"$ErrorActionPreference='Stop'
$cs = Get-CimInstance Win32_ComputerSystem
$mb = [int]([math]::Round($cs.TotalPhysicalMemory / 1MB * 1.5))
$free = [int]((Get-PSDrive C).Free / 1MB)
if ($free -lt ($mb + 10240)) { throw 'Not enough free space on C: for a fixed pagefile.' }
Set-CimInstance -InputObject $cs -Property @{AutomaticManagedPagefile = $false}
try {
  $pf = Get-CimInstance Win32_PageFileSetting -Filter "Name='C:\\pagefile.sys'"
  if (-not $pf) { New-CimInstance -ClassName Win32_PageFileSetting -Property @{Name='C:\pagefile.sys'} | Out-Null; $pf = Get-CimInstance Win32_PageFileSetting -Filter "Name='C:\\pagefile.sys'" }
  Set-CimInstance -InputObject $pf -Property @{InitialSize=[uint32]$mb; MaximumSize=[uint32]$mb}
} catch {
  Set-CimInstance -InputObject (Get-CimInstance Win32_ComputerSystem) -Property @{AutomaticManagedPagefile = $true}
  throw 'Could not write the fixed pagefile; automatic management was restored.'
}"#)
        .map(|_| ())
    },
    revert: |o| {
        if o.as_deref() == Some("false") {
            return Ok(()); // já era manual antes: não mexo
        }
        ps(r#"$ErrorActionPreference='Stop'
Get-CimInstance Win32_PageFileSetting | Remove-CimInstance -ErrorAction SilentlyContinue
Set-CimInstance -InputObject (Get-CimInstance Win32_ComputerSystem) -Property @{AutomaticManagedPagefile = $true}"#)
        .map(|_| ())
    },
};

// ── apps pré-instaladas inúteis (a reversão volta a registá-las a partir dos ficheiros do Windows) ──

const BLOAT_APPS: &str = "'Microsoft.MicrosoftSolitaireCollection','Microsoft.BingWeather','Microsoft.Getstarted','MicrosoftTeams','*CandyCrush*'";

pub(super) static BLOAT: CmdSpec = CmdSpec {
    // pastas de instalação das que existem (é o que a reversão precisa para as voltar a registar)
    state: || {
        ps(&format!("$n = {BLOAT_APPS}; (foreach ($x in $n) {{ Get-AppxPackage -Name $x | ForEach-Object {{ $_.InstallLocation }} }}) -join '|'")).ok().map(|s| s.trim().to_string())
    },
    is_on: |s| s.as_deref().map(|v| v.is_empty()).unwrap_or(false),
    apply: || {
        ps(&format!("$n = {BLOAT_APPS}; foreach ($x in $n) {{ Get-AppxPackage -Name $x | Remove-AppxPackage -ErrorAction SilentlyContinue }}")).map(|_| ())
    },
    revert: |o| {
        let mut failed = Vec::new();
        for loc in o.as_deref().unwrap_or("").split('|').filter(|l| !l.is_empty()) {
            let esc = loc.replace('\'', "''");
            if ps(&format!("Add-AppxPackage -DisableDevelopmentMode -Register '{esc}\\AppxManifest.xml' -ErrorAction Stop")).is_err() {
                failed.push(loc.to_string());
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(format!("Could not restore {} app(s) automatically: reinstall them from the Microsoft Store.", failed.len()))
        }
    },
};

fn rule_steam(_: &Hw) -> Option<&'static str> {
    steam_configs().is_empty().then_some("Steam is not installed (or no account has logged in)")
}
fn rule_discord(_: &Hw) -> Option<&'static str> {
    discord_settings().is_none().then_some("Discord is not installed")
}
fn rule_obs(_: &Hw) -> Option<&'static str> {
    obs_ini().is_none().then_some("OBS Studio is not installed")
}

// ───────────────────────────── catálogo ─────────────────────────────

#[allow(clippy::too_many_arguments)]
fn reg(id: &'static str, title: &'static str, desc: &'static str, category: &'static str, admin: bool, reboot: bool, recommended: bool, rule: fn(&Hw) -> Option<&'static str>, f: fn() -> Vec<Op>) -> Def {
    Def { id, title, desc, category, admin, reboot, recommended, rule, kind: Kind::Reg(f) }
}
#[allow(clippy::too_many_arguments)]
fn cmd(id: &'static str, title: &'static str, desc: &'static str, category: &'static str, reboot: bool, rule: fn(&Hw) -> Option<&'static str>, spec: &'static CmdSpec) -> Def {
    Def { id, title, desc, category, admin: true, reboot, recommended: false, rule, kind: Kind::Cmd(spec) }
}

/// Like `cmd`, for changes inside the user's own profile (no Administrator needed).
fn cmdu(id: &'static str, title: &'static str, desc: &'static str, category: &'static str, rule: fn(&Hw) -> Option<&'static str>, spec: &'static CmdSpec) -> Def {
    Def { id, title, desc, category, admin: false, reboot: false, recommended: false, rule, kind: Kind::Cmd(spec) }
}

pub(super) fn defs() -> Vec<Def> {
    vec![
        reg("tdr_delay", "Longer GPU recovery time (TdrDelay)", "Raises the time Windows waits for a stuck GPU before resetting the driver, from 2 s to 10 s. Fewer driver resets and black screens in heavy games.", "Graphics", true, true, true, no_rule, ops_tdr),
        reg("foreground_boost", "More CPU time for the game in focus", "Changes the Windows scheduler quantum so the program in front gets a bigger share (value 0x26). Takes effect after a restart. The gain is small and varies by game.", "System", true, true, false, no_rule, ops_foreground),
        reg("ntfs_lastaccess_off", "Stop writing the last-access time on every file read", "NTFS stops updating a timestamp each time a file is read. Less needless disk I/O. Nothing you normally see changes.", "System", true, true, false, no_rule, ops_ntfs_last_access),
        reg("kernel_in_ram", "Keep the Windows kernel in RAM", "Stops Windows paging kernel and driver code to disk. Only worth it with plenty of RAM.", "System", true, true, false, rule_ram16, ops_kernel_in_ram),
        cmd("dynamic_tick_off", "Fixed system timer (disable dynamic tick)", "Runs bcdedit /set disabledynamictick yes. Can lower DPC latency. The timer fires constantly, so a little more power use. Needs a restart.", "System", true, rule_laptop_battery, &DYNTICK),
        cmd("memory_compression_off", "Turn off memory compression", "Windows stops compressing RAM, which gives back a little CPU. Only on PCs with 16 GB or more. Takes effect after a restart.", "System", true, rule_ram16, &MEM_COMPRESSION),
        cmd("hibernation_off", "Turn off hibernation", "Runs powercfg /h off and deletes hiberfil.sys, freeing disk space about the size of your RAM. Also removes Fast Startup. Does not add FPS.", "System", false, rule_laptop_battery, &HIBERNATE),
        reg("modern_standby_off", "Turn off Modern Standby", "Sets PlatformAoAcOverride=0 so the PC uses classic sleep and stops staying connected while asleep. Can break sleep on some machines. Needs a restart.", "Power", true, true, false, rule_laptop_battery, ops_modern_standby),
        Def { id: "cpu_no_cstates", title: "Keep the CPU out of idle states (C-states)", desc: "Sets IDLEDISABLE=1 in the active plan. Steadier latency at the cost of heat and power. Experimental; skipped on laptops and AMD Ryzen.", category: "Power", admin: false, reboot: false, recommended: false, rule: rule_not_amd_not_laptop, kind: Kind::Power(pset_no_cstates) },
        reg("amd_ulps_off", "AMD: no Ultra Low Power State", "Stops the Radeon card entering ULPS, which avoids hitches when it wakes up. Only shown if your AMD driver has the setting. Needs a restart.", "Graphics", true, true, false, no_rule, ops_amd_ulps),
        reg("indexer_off", "Turn off Windows Search indexing", "Stops the indexer, freeing disk and CPU while you play. Start menu file search gets slower.", "System", true, true, false, no_rule, ops_indexer),
        reg("xbox_services_off", "Turn off Xbox Live services", "Stops sign-in, cloud saves and Xbox networking services. Games that are not Xbox or Game Pass are not affected.", "System", true, true, false, no_rule, ops_xbox_services),
        reg("xbox_presence_off", "Turn off the Xbox presence service", "Disables the Game Bar broadcast service that runs even with the Game Bar closed.", "System", true, true, false, no_rule, ops_xbox_presence),
        reg("gamebar_panel_off", "Hide the Game Bar start-up panel", "Stops the Game Bar panel from popping up over your game.", "System", false, false, false, no_rule, ops_gamebar_panel),
        reg("gamedvr_policy_off", "Turn off the Xbox recorder system-wide", "Sets the Windows policy that disables Game DVR for every user, on top of the per-user setting.", "System", true, false, false, no_rule, ops_gamedvr_policy),
        reg("remote_registry_off", "Turn off Remote Registry", "Stops a service that lets other PCs read your registry. A known remote attack vector.", "System", true, true, false, no_rule, ops_remote_registry),
        reg("spooler_off", "Turn off the print spooler", "Stops the printing service (a frequent attack target). You will not be able to print until you turn it back on.", "System", true, true, false, no_rule, ops_spooler),
        reg("cortana_off", "Turn off Cortana", "Sets the policy that stops Cortana loading in the background.", "Debloat", true, false, false, no_rule, ops_cortana),
        reg("taskbar_clean", "Cleaner taskbar", "Hides the search box and the Task View button. Takes effect when Explorer restarts or at next login.", "Debloat", false, false, false, no_rule, ops_taskbar_clean),
        reg("settings_sync_off", "Turn off Windows settings sync", "Windows stops syncing your settings with your Microsoft account.", "Debloat", true, false, false, no_rule, ops_settings_sync),
        reg("chrome_bg_off", "Stop Chrome running in the background", "Chrome closes completely when you close its last window.", "Debloat", true, false, false, no_rule, ops_chrome_bg),
        reg("brave_bg_off", "Stop Brave running in the background", "Brave closes completely when you close its last window.", "Debloat", true, false, false, no_rule, ops_brave_bg),
        cmdu("steam_overlay_off", "Turn off the Steam overlay in games", "Sets EnableGameOverlay=0 in Steam's config. The overlay (Shift+Tab, in-game browser, screenshots) stops being injected into your games. Steam must be closed.", "Apps", rule_steam, &STEAM_OVERLAY),
        cmdu("discord_hw_off", "Discord without GPU acceleration", "Turns off hardware acceleration in Discord so it stops using the graphics card to draw its own window. Discord must be closed; reopen it afterwards.", "Apps", rule_discord, &DISCORD_HW),
        cmdu("obs_lite", "Lighter OBS (no GPU browser sources, no auto-update)", "Turns off hardware acceleration for OBS browser sources and automatic update checks. OBS must be closed.", "Apps", rule_obs, &OBS_LITE),
        reg("browser_perf", "Browsers: no hardware acceleration or prefetch", "Chrome, Edge and Brave stop using the GPU to draw pages and stop pre-loading pages you may never open. Frees the graphics card for the game when a browser stays open next to it. Only for the browsers installed on this PC.", "Apps", true, false, false, no_rule, ops_browser_perf),
        cmd("pagefile_fixed", "Fixed pagefile (1.5x your RAM)", "Stops Windows resizing the pagefile, which can cause hitches when memory runs low. Needs free space on C: (the size of the file plus 10 GB). If anything fails, automatic management is restored. Needs a restart.", "System", true, no_rule, &PAGEFILE),
        cmdu("bloat_apps_off", "Remove pre-installed junk apps", "Removes Candy Crush, Solitaire, Weather, Get Started and the Teams chat app for your user. Turning the switch off registers them again from the Windows files; if that is not possible, reinstall from the Microsoft Store.", "Debloat", no_rule, &BLOAT),
        reg("spotlight_off", "Turn off Windows Spotlight and lock-screen tips", "Stops Spotlight pictures, 'fun facts' and tips on the lock screen and in Windows.", "Debloat", true, false, false, no_rule, ops_spotlight),
        reg("tailored_off", "No tailored experiences", "Windows stops using your diagnostic data to suggest tips and ads.", "Debloat", false, false, false, no_rule, ops_tailored),
        reg("cei_off", "Turn off the Customer Experience programme", "Sets the policies for CEIP, application telemetry and program inventory. Less background data sent to Microsoft.", "Debloat", true, false, false, no_rule, ops_cei),
        reg("compat_assistant_off", "Turn off the Program Compatibility Assistant", "Stops the pop-up that appears after a program crashes or installs.", "Debloat", true, false, false, no_rule, ops_compat_assistant),
        reg("location_off", "Turn off location and sensors", "System-wide policy: apps cannot read the PC's location or sensors. Maps and weather lose automatic location.", "Debloat", true, false, false, no_rule, ops_location),
        reg("speech_off", "Turn off online speech and typing collection", "Stops sending voice samples to Microsoft to improve recognition.", "Debloat", false, false, false, no_rule, ops_speech),
        reg("cloud_clipboard_off", "Turn off the cloud clipboard", "The clipboard stops syncing across your devices and keeping a history (Win+V).", "Debloat", true, false, false, no_rule, ops_cloud_clipboard),
        reg("shared_experiences_off", "Turn off shared experiences between devices", "Stops the Connected Devices Platform that shares tasks between your PC and phone.", "Debloat", true, false, false, no_rule, ops_shared_experiences),
        reg("start_recommended_off", "Start menu without recommendations", "The Start menu stops showing recently opened files and suggested apps.", "Debloat", false, false, false, no_rule, ops_start_recommended),
        reg("quick_access_off", "Explorer without recent and frequent files", "File Explorer stops listing the files and folders you used recently.", "Debloat", false, false, false, no_rule, ops_quick_access),
        reg("store_autoupdate_off", "Microsoft Store: no automatic app updates", "Store apps stop updating in the background while you play. Update them by hand when you want.", "Debloat", true, false, false, no_rule, ops_store_autoupdate),
        reg("driver_updates_excluded", "Windows Update does not install drivers", "Keeps Windows Update from replacing your graphics driver with an older one. Update drivers from the maker's site instead.", "System", true, false, false, no_rule, ops_driver_updates),
        reg("restart_apps_off", "Do not reopen apps after a restart", "Windows stops relaunching the apps you had open when you restart.", "Debloat", false, false, false, no_rule, ops_restart_apps),
        reg("extra_services_off", "Turn off services you do not use", "The Windows Insider and geolocation services are set to disabled. Only the ones that exist on this PC. The other unused services are in the tweak above.", "System", true, true, false, no_rule, ops_extra_services),
        reg("browser_telemetry_off", "Browsers: no usage statistics", "Chrome, Edge, Brave and Firefox stop sending usage statistics. Only for the browsers installed on this PC.", "Debloat", true, false, false, no_rule, ops_browser_telemetry),
        reg("shutdown_fast", "Faster shutdown", "Windows waits 2 seconds instead of 5 for services to stop at shutdown. A service that needs longer may be cut off.", "System", true, true, false, no_rule, ops_shutdown_fast),
        reg("sticky_keys_off", "No Sticky Keys pop-up in games", "Turns off the shortcut that opens the Sticky Keys window when you press Shift five times in a game.", "Input", false, false, false, no_rule, ops_sticky_keys),
        reg("aero_shake_off", "Turn off Aero Shake", "Shaking a window no longer minimises all the others.", "Comfort", false, false, false, no_rule, ops_aero_shake),
        reg("snap_assist_off", "Turn off Snap suggestions", "No list of windows to fill the rest of the screen after you snap one.", "Comfort", false, false, false, no_rule, ops_snap_assist),
        reg("file_extensions_on", "Show file extensions", "Explorer shows .exe, .zip and so on, which makes disguised files easier to spot.", "Comfort", false, false, false, no_rule, ops_file_extensions),
        reg("hidden_files_on", "Show hidden files", "Explorer shows hidden files and folders.", "Comfort", false, false, false, no_rule, ops_hidden_files),
        reg("long_paths_on", "Allow long file paths", "Lifts the 260-character path limit for apps that support it. Useful for mods and game tools.", "Comfort", true, false, false, no_rule, ops_long_paths),
        reg("taskbar_left", "Taskbar icons on the left", "Moves the Windows 11 taskbar icons back to the left edge.", "Comfort", false, false, false, no_rule, ops_taskbar_left),
        reg("clock_seconds_on", "Show seconds on the clock", "The taskbar clock shows seconds.", "Comfort", false, false, false, no_rule, ops_clock_seconds),
        reg("hide_chat_icon", "Hide the Chat icon in the taskbar", "Removes the Teams chat button from the taskbar.", "Comfort", false, false, false, no_rule, ops_hide_chat),
        reg("explorer_this_pc", "Open Explorer on This PC", "File Explorer starts on This PC instead of Home.", "Comfort", false, false, false, no_rule, ops_open_this_pc),
        reg("classic_volume_mixer", "Classic volume control", "Brings back the older volume pop-up instead of the modern one.", "Comfort", true, false, false, no_rule, ops_classic_volume),
        reg("hvci_off", "Turn off Memory Integrity (HVCI)", "Turns off the hypervisor-protected code integrity. Gets back a little CPU in some games and lowers protection against kernel malware. Needs a restart.", "Risky", true, true, false, no_rule, ops_hvci_off),
        reg("smartscreen_off", "Turn off SmartScreen", "Windows stops checking downloaded programs against Microsoft's reputation list, so a dangerous download is no longer flagged. Only if you know what you run.", "Risky", true, false, false, no_rule, ops_smartscreen_off),
        reg("qos_games_udp", "Mark game traffic (UDP) as high priority (QoS)", "Creates a Windows QoS policy that tags UDP traffic with DSCP 46. Only helps if your router honours the tag; many home routers ignore it, so the gain is often nothing. Removed when you turn it off.", "Network", true, false, false, no_rule, ops_qos_games),
        reg("prio_obs", "High priority for OBS", "Gives OBS and Streamlabs OBS high CPU priority so the encoder does not drop frames when the game uses the CPU.", "Apps", true, false, false, no_rule, ops_prio_obs),
        reg("prio_video", "High priority for video editors", "High CPU priority for Premiere Pro, After Effects, DaVinci Resolve and Media Encoder. Cuts render time.", "Apps", true, false, false, no_rule, ops_prio_video),
        reg("prio_design", "High priority for design apps", "High CPU priority for Photoshop, Illustrator, Lightroom and Figma.", "Apps", true, false, false, no_rule, ops_prio_design),
        reg("prio_dev", "High priority for code editors", "High CPU priority for VS Code and the JetBrains IDEs. Indexing and builds get faster.", "Apps", true, false, false, no_rule, ops_prio_dev),
        reg("ipv6_off", "Turn off IPv6", "Sets DisabledComponents=0xFF. Microsoft recommends leaving IPv6 on and some networks and apps stop working without it. Only for IPv4-only networks. Needs a restart.", "Risky", true, true, false, no_rule, ops_ipv6_off),
        reg("mitigations_off", "Turn off Spectre/Meltdown protections", "Gets back a few percent of CPU in some games, and in exchange the PC is exposed to those CPU flaws again. Needs a restart. Only if you understand the risk.", "Risky", true, true, false, no_rule, ops_mitigations_off),
        reg("vbs_off", "Turn off Memory Integrity / VBS", "Removes the virtualization security layer. Can raise FPS and some anti-cheats ask for it. You lose protection against attacks on the Windows kernel. Needs a restart.", "Risky", true, true, false, no_rule, ops_vbs_off),
        cmd("hypervisor_off", "Turn off the Windows hypervisor", "Runs bcdedit /set hypervisorlaunchtype off. WSL2, Docker, Windows Sandbox and emulators stop working until you revert. Needs a restart.", "Risky", true, no_rule, &HYPERVISOR),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_every_tweak_is_documented() {
        let mut seen = std::collections::BTreeSet::new();
        for d in defs() {
            assert!(seen.insert(d.id), "duplicate id {}", d.id);
            assert!(!d.title.is_empty() && d.desc.len() > 20, "{} needs a description", d.id);
        }
        assert!(seen.len() >= 34);
    }

    #[test]
    fn vdf_value_is_read_replaced_and_created() {
        let t = "\"UserLocalConfigStore\"\r\n{\r\n\t\"system\"\r\n\t{\r\n\t\t\"EnableGameOverlay\"\t\t\"1\"\r\n\t}\r\n}\r\n";
        assert_eq!(vdf_get(t, "EnableGameOverlay").as_deref(), Some("1"));
        let off = vdf_set(t, "EnableGameOverlay", "0").unwrap();
        assert_eq!(vdf_get(&off, "EnableGameOverlay").as_deref(), Some("0"));
        assert!(off.contains("\r\n") && !off.contains("\n\n"), "line endings kept");
        assert_eq!(off.lines().count(), t.lines().count());
        // sem a chave: cria-a dentro de "system"
        let bare = "\"Store\"\n{\n\t\"system\"\n\t{\n\t\t\"other\"\t\t\"x\"\n\t}\n}\n";
        let made = vdf_set(bare, "EnableGameOverlay", "0").unwrap();
        assert_eq!(vdf_get(&made, "EnableGameOverlay").as_deref(), Some("0"));
        assert_eq!(vdf_get(&made, "other").as_deref(), Some("x"));
        // sem bloco "system" não inventa nada
        assert!(vdf_set("\"a\"\n{\n}\n", "EnableGameOverlay", "0").is_none());
    }

    #[test]
    fn ini_value_is_read_replaced_and_created() {
        let t = "[General]\r\nBrowserHWAccel=true\r\nLanguage=pt-PT\r\n\r\n[Other]\r\nBrowserHWAccel=keep\r\n";
        assert_eq!(ini_get(t, "General", "BrowserHWAccel").as_deref(), Some("true"));
        let n = ini_set(t, "General", "BrowserHWAccel", "false");
        assert_eq!(ini_get(&n, "General", "BrowserHWAccel").as_deref(), Some("false"));
        assert_eq!(ini_get(&n, "Other", "BrowserHWAccel").as_deref(), Some("keep"), "other sections untouched");
        assert_eq!(ini_get(&n, "General", "Language").as_deref(), Some("pt-PT"));
        let added = ini_set(t, "General", "EnableAutoUpdates", "false");
        assert_eq!(ini_get(&added, "General", "EnableAutoUpdates").as_deref(), Some("false"));
        assert_eq!(ini_get(&ini_set("", "General", "A", "1"), "General", "A").as_deref(), Some("1"));
    }

    #[test]
    fn risky_tweaks_are_never_recommended() {
        for d in defs() {
            if d.category == "Risky" {
                assert!(!d.recommended, "{} must not be recommended", d.id);
            }
        }
    }

    #[test]
    fn bcdedit_output_is_parsed() {
        let sample = "Windows Boot Loader\n-------------------\nidentifier              {current}\nhypervisorlaunchtype    Auto\ndisabledynamictick      Yes\n";
        assert_eq!(parse_bcd(sample, "disabledynamictick").as_deref(), Some("yes"));
        assert_eq!(parse_bcd(sample, "hypervisorlaunchtype").as_deref(), Some("auto"));
        assert_eq!(parse_bcd(sample, "nx"), None);
        assert!(is_yes("sim") && !is_yes("no"));
    }

    #[test]
    fn ifeo_uses_high_not_realtime_and_never_touches_anticheat_games() {
        for f in [ops_prio_obs, ops_prio_video, ops_prio_design, ops_prio_dev] {
            for o in f() {
                assert_eq!(o.target, Val::Dword(3));
                let low = o.path.to_lowercase();
                for banned in ["valorant", "fortniteclient", "r5apex", "cs2.exe", "gta5"] {
                    assert!(!low.contains(banned), "{banned} must not get an IFEO key");
                }
            }
        }
    }

    /// Aplica e reverte no registo REAL do utilizador os tweaks sem admin. Corre com `--ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn real_roundtrip_new_user_tweaks() {
        let base = std::env::temp_dir().join("boostora_plus_real_test");
        let _ = std::fs::remove_dir_all(&base);
        let ids = [
            "tailored_off", "speech_off", "start_recommended_off", "quick_access_off", "restart_apps_off", "sticky_keys_off",
            "aero_shake_off", "snap_assist_off", "file_extensions_on", "hidden_files_on", "taskbar_left",
            "clock_seconds_on", "hide_chat_icon", "explorer_this_pc",
        ];
        let snap = |id: &str| -> String {
            let i = list(&base).into_iter().find(|i| i.id == id).unwrap();
            format!("{}|{}|{}", i.state, i.ok_count, i.detail)
        };
        let before: Vec<String> = ids.iter().map(|i| snap(i)).collect();
        let ids_s: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        let res = run(&base, "apply", &ids_s).unwrap();
        for r in &res {
            println!("apply {} ok={} {}", r.id, r.ok, r.message);
            assert!(r.ok, "{} failed: {}", r.id, r.message);
        }
        for id in ids {
            let i = list(&base).into_iter().find(|i| i.id == id).unwrap();
            println!("after apply {id}: {} {}/{}", i.state, i.ok_count, i.total);
            assert_eq!(i.state, "on", "{id}");
        }
        let res = run(&base, "revert", &ids_s).unwrap();
        for r in &res {
            assert!(r.ok, "revert {} failed: {}", r.id, r.message);
        }
        let after: Vec<String> = ids.iter().map(|i| snap(i)).collect();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(before, after);
    }

    /// Todos os ids usados pelos presets da interface existem no catálogo e nenhum é de risco.
    #[test]
    fn ui_presets_only_use_real_non_risky_tweaks() {
        let js = include_str!("../../frontend/app.js");
        let start = js.find("const TW_BASE").expect("TW_BASE");
        let end = js.find("const TW_LAST_BATCH").expect("TW_LAST_BATCH");
        let block = &js[start..end];
        let cat = catalog();
        let mut seen = 0;
        for part in block.split('"').skip(1).step_by(2) {
            if part.contains(' ') || part.is_empty() || !part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
                continue;
            }
            let Some(d) = cat.iter().find(|d| d.id == part) else { continue };
            assert_ne!(d.category, "Risky", "{part} is risky and must not be in a preset");
            seen += 1;
        }
        assert!(seen >= 25, "only {seen} preset ids matched the catalog");
        // cada id entre aspas que parece um id de tweak tem de existir
        for part in block.split('"').skip(1).step_by(2) {
            let looks_like_id = part.contains('_') && !part.contains(' ') && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if looks_like_id && !["boostora.lastBatch"].contains(&part) {
                assert!(cat.iter().any(|d| d.id == part), "preset id {part} does not exist in the catalog");
            }
        }
    }

    #[test]
    fn unreadable_bcd_is_never_restored_as_a_value() {
        // Se o valor original não pôde ser lido, o revert não pode tentar gravar "?unreadable".
        assert_eq!(Some(BCD_UNREADABLE.to_string()).as_deref().filter(|v| *v != BCD_UNREADABLE), None);
        assert!(!(DYNTICK.is_on)(&Some(BCD_UNREADABLE.to_string())));
        assert!(!(HYPERVISOR.is_on)(&Some(BCD_UNREADABLE.to_string())));
    }

    /// Dois tweaks não podem escrever o mesmo valor do registo: o segundo guardaria como "original"
    /// o que o primeiro já mudou, e reverter em lote deixava o valor errado.
    #[test]
    fn no_two_tweaks_write_the_same_registry_value() {
        use std::collections::BTreeMap;
        let mut owner: BTreeMap<String, &'static str> = BTreeMap::new();
        let mut clashes = Vec::new();
        for d in catalog() {
            if let Kind::Reg(f) = d.kind {
                for o in f() {
                    let key = format!("{:?}|{}|{}", o.hive as u8, o.path.to_lowercase(), o.name.to_lowercase());
                    if let Some(prev) = owner.insert(key.clone(), d.id) {
                        if prev != d.id {
                            clashes.push(format!("{prev} and {} both write {key}", d.id));
                        }
                    }
                }
            }
        }
        assert!(clashes.is_empty(), "{clashes:#?}");
    }
}
