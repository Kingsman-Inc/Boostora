//! Deteção SÓ DE LEITURA de GPU e de upscalers (DLSS / FSR / XeSS) na pasta de um jogo.
//!
//! O Boostora nunca injeta código nem altera ficheiros do jogo: apenas lista nomes de ficheiros
//! conhecidos e lê a versão da DLL. Com isso aconselha o utilizador a ativar a tecnologia certa.

use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_DEPTH: usize = 4;
const MAX_ENTRIES: usize = 40_000;
const MAX_DLL_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UpscalerHit {
    pub technology: String,
    pub file: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpscalerReport {
    pub game_dir: String,
    pub gpus: Vec<String>,
    pub nvidia: bool,
    pub hags_enabled: Option<bool>,
    pub found: Vec<UpscalerHit>,
    pub advice: Vec<String>,
    pub truncated: bool,
}

/// Resolve o texto do utilizador (pasta ou .exe) para uma pasta existente.
fn resolve_dir(input: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(input.trim().trim_matches('"'));
    if p.is_dir() {
        return Ok(p);
    }
    if p.is_file() {
        if let Some(parent) = p.parent() {
            return Ok(parent.to_path_buf());
        }
    }
    Err("Path not found. Provide the game folder or its .exe.".into())
}

fn classify(file_name_lower: &str) -> Option<&'static str> {
    match file_name_lower {
        "nvngx_dlss.dll" => Some("DLSS Super Resolution"),
        "nvngx_dlssg.dll" => Some("DLSS Frame Generation"),
        "nvngx_dlssd.dll" => Some("DLSS Ray Reconstruction"),
        "libxess.dll" | "libxess_dx11.dll" => Some("XeSS"),
        n if n.ends_with(".dll") && (n.starts_with("amd_fidelityfx") || n.starts_with("ffx_fsr")) => {
            Some("FSR")
        }
        _ => None,
    }
}

/// Lê `FileVersion` do recurso de versão (UTF-16) de uma DLL, sem a carregar.
pub fn extract_file_version(bytes: &[u8]) -> Option<String> {
    let needle: Vec<u8> = "FileVersion".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let pos = bytes.windows(needle.len()).position(|w| w == needle.as_slice())?;
    let mut i = pos + needle.len();
    // Terminador do nome da chave + padding a 32 bits.
    let limit = (i + 8).min(bytes.len());
    while i < limit && bytes[i] == 0 {
        i += 1;
    }
    let mut units = Vec::new();
    while i + 1 < bytes.len() && units.len() < 32 {
        let u = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        if u == 0 {
            break;
        }
        units.push(u);
        i += 2;
    }
    let text = String::from_utf16(&units).ok()?;
    let text = text.trim().to_string();
    let valid = !text.is_empty() && text.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ' '));
    valid.then(|| text.replace(", ", "."))
}

fn major_version(v: &str) -> Option<u32> {
    v.split(['.', ',']).next()?.trim().parse().ok()
}

/// Percorre a pasta (profundidade e nº de entradas limitados) à procura das DLLs conhecidas.
fn scan_dir(root: &Path) -> (Vec<UpscalerHit>, bool) {
    let mut hits: Vec<UpscalerHit> = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    let mut truncated = false;

    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                truncated = true;
                return (hits, truncated);
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(tech) = classify(&name.to_ascii_lowercase()) else { continue };
            let version = match entry.metadata() {
                Ok(m) if m.len() <= MAX_DLL_BYTES => {
                    fs::read(entry.path()).ok().and_then(|b| extract_file_version(&b))
                }
                _ => None,
            };
            let hit = UpscalerHit { technology: tech.into(), file: name, version };
            if !hits.iter().any(|h| h.technology == hit.technology && h.version == hit.version) {
                hits.push(hit);
            }
        }
    }
    (hits, truncated)
}

pub fn build_advice(found: &[UpscalerHit], nvidia: bool, hags: Option<bool>) -> Vec<String> {
    let mut out = Vec::new();
    let has = |t: &str| found.iter().find(|h| h.technology == t);

    if found.is_empty() {
        out.push(
            "No DLSS, FSR or XeSS found in this folder. That is normal for older-engine games: \
             there the limit is usually the CPU (one main thread) and an upscaler only relieves the GPU."
                .into(),
        );
        return out;
    }

    if let Some(h) = has("DLSS Super Resolution") {
        let ver = h.version.clone().unwrap_or_else(|| "unknown version".into());
        if nvidia {
            out.push(format!(
                "DLSS available ({ver}). Enable it in the game graphics options (Quality or Balanced). \
                 It only raises FPS if the GPU is the bottleneck; in a CPU-bound game the gain is small."
            ));
        } else {
            out.push("The game ships DLSS, but no NVIDIA RTX GPU was detected, so you cannot use it. Look for FSR or XeSS in the options.".into());
        }
        if h.version.as_deref().and_then(major_version).is_some_and(|m| m < 3) {
            out.push(format!(
                "The DLSS DLL is old ({ver}). 3.x versions have better image quality. \
                 Boostora does not modify game files: if you want to update it, back it up first and avoid games with anti-cheat."
            ));
        }
    }
    if has("DLSS Frame Generation").is_some() && nvidia {
        match hags {
            Some(false) => out.push(
                "Frame Generation works best with Hardware-accelerated GPU Scheduling (HAGS) on: \
                 Windows Settings → System → Display → Graphics → Change default graphics settings."
                    .into(),
            ),
            Some(true) => out.push("HAGS is on, ideal for DLSS Frame Generation.".into()),
            None => {}
        }
    }
    if has("FSR").is_some() || has("XeSS").is_some() {
        out.push("FSR / XeSS work on any GPU. Enable them in the game graphics options if you need more FPS.".into());
    }
    out
}

#[cfg(windows)]
fn list_gpus() -> Vec<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_VALUE_TYPE,
    };

    let value: Vec<u16> = "DriverDesc".encode_utf16().chain(std::iter::once(0)).collect();
    let mut names: Vec<String> = Vec::new();
    for i in 0..8 {
        let sub = format!(
            r"SYSTEM\CurrentControlSet\Control\Class\{{4d36e968-e325-11ce-bfc1-08002be10318}}\{i:04}"
        );
        let sk: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(sk.as_ptr()), 0, KEY_READ, &mut hkey) }
            .is_err()
        {
            continue;
        }
        let mut buf = [0u16; 256];
        let mut len = (buf.len() * 2) as u32;
        let mut dtype = REG_VALUE_TYPE::default();
        let res = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(value.as_ptr()),
                None,
                Some(&mut dtype),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut len),
            )
        };
        let _ = unsafe { RegCloseKey(hkey) };
        if res.is_ok() {
            let n = (len as usize / 2).min(buf.len());
            let name = String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').trim().to_string();
            if !name.is_empty()
                && !name.to_ascii_lowercase().contains("microsoft")
                && !names.contains(&name)
            {
                names.push(name);
            }
        }
    }
    names
}

#[cfg(not(windows))]
fn list_gpus() -> Vec<String> {
    Vec::new()
}

pub fn scan(path: Option<&str>) -> Result<UpscalerReport, String> {
    let input = path
        .filter(|p| !p.trim().is_empty())
        .ok_or("Start the game (or provide the folder/.exe) so Boostora knows where to look.")?;
    let dir = resolve_dir(input)?;
    let gpus = list_gpus();
    let nvidia = gpus.iter().any(|g| {
        let l = g.to_ascii_lowercase();
        l.contains("nvidia") || l.contains("geforce") || l.contains("rtx")
    });
    let hags_enabled = crate::power_tools::get_system_telemetry().hags_enabled;
    let (found, truncated) = scan_dir(&dir);
    let advice = build_advice(&found, nvidia, hags_enabled);
    Ok(UpscalerReport {
        game_dir: dir.display().to_string(),
        gpus,
        nvidia,
        hags_enabled,
        found,
        advice,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    #[test]
    fn reads_file_version_from_a_resource_block() {
        let mut blob = vec![0x4d, 0x5a, 0x90, 0x00, 0xff, 0xff];
        blob.extend(utf16("FileVersion"));
        blob.extend([0, 0, 0, 0]); // terminador + padding
        blob.extend(utf16("3.7.10.0"));
        blob.extend([0, 0]);
        blob.extend(utf16("ProductName"));
        assert_eq!(extract_file_version(&blob).as_deref(), Some("3.7.10.0"));
    }

    #[test]
    fn rejects_garbage_after_the_key() {
        let mut blob = utf16("FileVersion");
        blob.extend([0, 0]);
        blob.extend(utf16("not a version"));
        assert_eq!(extract_file_version(&blob), None);
        assert_eq!(extract_file_version(b"sem recurso nenhum"), None);
    }

    #[test]
    fn classifies_known_upscaler_dlls_only() {
        assert_eq!(classify("nvngx_dlss.dll"), Some("DLSS Super Resolution"));
        assert_eq!(classify("nvngx_dlssg.dll"), Some("DLSS Frame Generation"));
        assert_eq!(classify("amd_fidelityfx_dx12.dll"), Some("FSR"));
        assert_eq!(classify("ffx_fsr2_api_x64.dll"), Some("FSR"));
        assert_eq!(classify("libxess.dll"), Some("XeSS"));
        assert_eq!(classify("d3d11.dll"), None);
        assert_eq!(classify("amd_fidelityfx_dx12.txt"), None);
    }

    fn hit(t: &str, v: &str) -> UpscalerHit {
        UpscalerHit { technology: t.into(), file: "x.dll".into(), version: Some(v.into()) }
    }

    #[test]
    fn old_engine_without_upscalers_explains_the_cpu_limit() {
        let a = build_advice(&[], true, Some(true));
        assert_eq!(a.len(), 1);
        assert!(a[0].contains("CPU"));
    }

    #[test]
    fn dlss_advice_depends_on_gpu_hags_and_dll_age() {
        let found = [hit("DLSS Super Resolution", "2.4.0.0"), hit("DLSS Frame Generation", "3.5.0.0")];
        let rtx = build_advice(&found, true, Some(false)).join(" ");
        assert!(rtx.contains("DLSS available") && rtx.contains("is old") && rtx.contains("HAGS"));
        let amd = build_advice(&found, false, None).join(" ");
        assert!(amd.contains("no NVIDIA RTX GPU was detected"));
        assert!(!amd.contains("HAGS"));
    }

    #[test]
    fn scans_a_game_folder_and_dedupes() {
        let root = std::env::temp_dir().join(format!("boostora_upscaler_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin/x64")).unwrap();
        let mut dll = utf16("FileVersion");
        dll.extend([0, 0, 0, 0]);
        dll.extend(utf16("3.8.10.0"));
        dll.extend([0, 0]);
        fs::write(root.join("bin/x64/nvngx_dlss.dll"), &dll).unwrap();
        fs::write(root.join("nvngx_dlss.dll"), &dll).unwrap();
        fs::write(root.join("game.exe"), b"x").unwrap();

        let (found, truncated) = scan_dir(&root);
        let _ = fs::remove_dir_all(&root);
        assert!(!truncated);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].version.as_deref(), Some("3.8.10.0"));
    }
}
