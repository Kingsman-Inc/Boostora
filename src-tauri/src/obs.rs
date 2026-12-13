//! Otimizador do encoder do OBS. Lê os perfis do OBS Studio (%APPDATA%\obs-studio\basic\profiles),
//! mostra que encoder usam e aplica uma configuração NVENC mais leve para a GPU enquanto se joga:
//! preset P5, sem 2-pass, sem look-ahead nem psycho-visual AQ, 2 B-frames. Em PCs sem NVIDIA só
//! diagnostica. Faz cópia de segurança dos ficheiros antes de mexer e não toca no OBS se estiver aberto.
//! Não mede FPS: reduz o trabalho extra que o encoder pede à GPU.

use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Serialize, Clone, Debug)]
pub struct Profile {
    pub name: String,
    /// "Simple" | "Advanced"
    pub mode: String,
    pub encoder: String,
    pub hardware: bool,
    pub tuned: bool,
    pub bitrate_kbps: Option<u32>,
    pub backup: bool,
    pub advice: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Report {
    pub installed: bool,
    pub running: bool,
    pub nvidia: bool,
    pub profiles: Vec<Profile>,
}

/// Valores que o otimizador escreve no JSON do encoder NVENC.
fn wanted() -> serde_json::Map<String, serde_json::Value> {
    let v = serde_json::json!({
        "preset2": "p5",
        "tune": "hq",
        "multipass": "disabled",
        "bf": 2,
        "lookahead": false,
        "psycho_aq": false
    });
    v.as_object().unwrap().clone()
}

pub fn profiles_root() -> Option<PathBuf> {
    let a = std::env::var_os("APPDATA")?;
    let p = PathBuf::from(a).join("obs-studio").join("basic").join("profiles");
    p.is_dir().then_some(p)
}

fn ini_get(text: &str, section: &str, key: &str) -> Option<String> {
    let mut cur = "";
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') && l.ends_with(']') {
            cur = &l[1..l.len() - 1];
        } else if cur.eq_ignore_ascii_case(section) {
            if let Some((k, v)) = l.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

/// Troca (ou cria) `key=value` dentro de `[section]`, mantendo o resto e o tipo de quebra de linha.
fn ini_set(text: &str, section: &str, key: &str, value: &str) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut done = false;
    let mut in_target_end = None::<usize>;
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') && t.ends_with(']') {
            if cur.eq_ignore_ascii_case(section) && !done && in_target_end.is_none() {
                in_target_end = Some(out.len());
            }
            cur = t[1..t.len() - 1].to_string();
            out.push(l.to_string());
            continue;
        }
        if cur.eq_ignore_ascii_case(section) && !done {
            if let Some((k, _)) = l.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    out.push(format!("{key}={value}"));
                    done = true;
                    continue;
                }
            }
        }
        out.push(l.to_string());
    }
    if !done {
        match in_target_end {
            Some(i) => out.insert(i, format!("{key}={value}")),
            None if cur.eq_ignore_ascii_case(section) => out.push(format!("{key}={value}")),
            None => {
                out.push(format!("[{section}]"));
                out.push(format!("{key}={value}"));
            }
        }
    }
    let mut s = out.join(nl);
    s.push_str(nl);
    s
}

fn is_hw(enc: &str) -> bool {
    let e = enc.to_lowercase();
    e.contains("nvenc") || e.contains("amf") || e.contains("qsv") || e.contains("av1_tex")
}

fn read_json(p: &Path) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn describe(dir: &Path, base: Option<&Path>, nvidia: bool) -> Option<Profile> {
    let ini = std::fs::read_to_string(dir.join("basic.ini")).ok()?;
    let mode = ini_get(&ini, "Output", "Mode").unwrap_or_else(|| "Simple".into());
    let adv = mode.eq_ignore_ascii_case("Advanced");
    let encoder = if adv { ini_get(&ini, "AdvOut", "Encoder") } else { ini_get(&ini, "SimpleOutput", "StreamEncoder") }.unwrap_or_default();
    let bitrate = if adv { ini_get(&ini, "AdvOut", "FFVBitrate") } else { ini_get(&ini, "SimpleOutput", "VBitrate") }.and_then(|v| v.parse().ok());
    let hardware = is_hw(&encoder);
    let cur = read_json(&dir.join("streamEncoder.json"));
    let w = wanted();
    let tuned = hardware && encoder.to_lowercase().contains("nvenc") && w.iter().all(|(k, v)| cur.get(k) == Some(v));
    let name = dir.file_name()?.to_string_lossy().to_string();
    let mut advice = Vec::new();
    if !hardware {
        advice.push(if nvidia {
            "This profile encodes on the CPU (x264). Switching to NVENC moves the work to the GPU's encoder chip and frees CPU for the game.".to_string()
        } else {
            "This profile encodes on the CPU (x264). Pick your GPU encoder in OBS (AMD: AMF, Intel: QuickSync) to free CPU for the game.".to_string()
        });
    }
    if hardware && !tuned && nvidia && encoder.to_lowercase().contains("nvenc") {
        advice.push("NVENC settings are not tuned for gaming: preset, 2-pass and look-ahead can ask more of the GPU than needed.".to_string());
    }
    if let Some(b) = bitrate {
        if b > 12000 {
            advice.push(format!("Bitrate {b} kbps is high for most streams; 6000-8000 kbps is enough for 1080p60 on Twitch/YouTube."));
        }
    }
    let backup = base.map(|b| b.join("obs_backup").join(&name).exists()).unwrap_or(false);
    Some(Profile { name, mode, encoder, hardware, tuned, bitrate_kbps: bitrate, backup, advice })
}

pub fn obs_running() -> bool {
    crate::dns::run_hidden("tasklist", &["/FI", "IMAGENAME eq obs64.exe", "/FO", "CSV", "/NH"]).map(|o| o.to_lowercase().contains("obs64.exe")).unwrap_or(false)
}

fn has_nvidia() -> bool {
    crate::hw_stats::get_hw_stats().gpus.iter().any(|g| g.vendor.to_lowercase().contains("nvidia"))
}

pub fn scan(base: &Path) -> Report {
    scan_in(profiles_root(), base, has_nvidia(), obs_running())
}

fn scan_in(root: Option<PathBuf>, base: &Path, nvidia: bool, running: bool) -> Report {
    let Some(root) = root else { return Report { installed: false, running, nvidia, profiles: vec![] } };
    let mut profiles = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&root) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                if let Some(p) = describe(&e.path(), Some(base), nvidia) {
                    profiles.push(p);
                }
            }
        }
    }
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    Report { installed: true, running, nvidia, profiles }
}

pub fn apply(base: &Path, profile: &str) -> Result<Report, String> {
    apply_in(profiles_root().ok_or("OBS Studio profiles not found")?, base, profile, has_nvidia(), obs_running())
}

fn apply_in(root: PathBuf, base: &Path, profile: &str, nvidia: bool, running: bool) -> Result<Report, String> {
    if profile.contains(['/', '\\', ':']) || profile.contains("..") {
        return Err("Invalid profile name".into());
    }
    if running {
        return Err("Close OBS first: it rewrites its settings when it exits and would undo this.".into());
    }
    if !nvidia {
        return Err("Automatic tuning is only available for NVIDIA GPUs (NVENC).".into());
    }
    let dir = root.join(profile);
    let ini_path = dir.join("basic.ini");
    let ini = std::fs::read_to_string(&ini_path).map_err(|_| "Profile not found".to_string())?;
    // cópia de segurança (só a primeira vez, para não perder o original)
    let bk = base.join("obs_backup").join(profile);
    if !bk.exists() {
        std::fs::create_dir_all(&bk).map_err(|e| e.to_string())?;
        std::fs::write(bk.join("basic.ini"), &ini).map_err(|e| e.to_string())?;
        let js = dir.join("streamEncoder.json");
        match std::fs::read_to_string(&js) {
            Ok(t) => std::fs::write(bk.join("streamEncoder.json"), t).map_err(|e| e.to_string())?,
            Err(_) => std::fs::write(bk.join("streamEncoder.json.absent"), "").map_err(|e| e.to_string())?,
        }
    }
    let adv = ini_get(&ini, "Output", "Mode").map(|m| m.eq_ignore_ascii_case("Advanced")).unwrap_or(false);
    let mut new_ini = ini.clone();
    let cur_enc = if adv { ini_get(&ini, "AdvOut", "Encoder") } else { ini_get(&ini, "SimpleOutput", "StreamEncoder") }.unwrap_or_default();
    if !is_hw(&cur_enc) {
        new_ini = if adv { ini_set(&new_ini, "AdvOut", "Encoder", "obs_nvenc_h264_tex") } else { ini_set(&new_ini, "SimpleOutput", "StreamEncoder", "nvenc") };
    } else if !cur_enc.to_lowercase().contains("nvenc") {
        return Err("This profile uses a non-NVIDIA hardware encoder; leaving it alone.".into());
    }
    if new_ini != ini {
        std::fs::write(&ini_path, new_ini).map_err(|e| e.to_string())?;
    }
    let jp = dir.join("streamEncoder.json");
    let mut cur = read_json(&jp);
    for (k, v) in wanted() {
        cur.insert(k, v);
    }
    std::fs::write(&jp, serde_json::to_string_pretty(&serde_json::Value::Object(cur)).unwrap()).map_err(|e| e.to_string())?;
    Ok(scan_in(Some(root), base, nvidia, running))
}

pub fn revert(base: &Path, profile: &str) -> Result<Report, String> {
    revert_in(profiles_root().ok_or("OBS Studio profiles not found")?, base, profile, has_nvidia(), obs_running())
}

fn revert_in(root: PathBuf, base: &Path, profile: &str, nvidia: bool, running: bool) -> Result<Report, String> {
    if profile.contains(['/', '\\', ':']) || profile.contains("..") {
        return Err("Invalid profile name".into());
    }
    if running {
        return Err("Close OBS first.".into());
    }
    let bk = base.join("obs_backup").join(profile);
    if !bk.exists() {
        return Err("No backup for this profile".into());
    }
    let dir = root.join(profile);
    std::fs::copy(bk.join("basic.ini"), dir.join("basic.ini")).map_err(|e| e.to_string())?;
    if bk.join("streamEncoder.json.absent").exists() {
        let _ = std::fs::remove_file(dir.join("streamEncoder.json"));
    } else {
        std::fs::copy(bk.join("streamEncoder.json"), dir.join("streamEncoder.json")).map_err(|e| e.to_string())?;
    }
    let _ = std::fs::remove_dir_all(&bk);
    Ok(scan_in(Some(root), base, nvidia, running))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(tag: &str, ini: &str, json: Option<&str>) -> (PathBuf, PathBuf) {
        let t = std::env::temp_dir().join(format!("boostora_obs_{tag}"));
        let _ = std::fs::remove_dir_all(&t);
        let root = t.join("profiles");
        std::fs::create_dir_all(root.join("P1")).unwrap();
        std::fs::write(root.join("P1").join("basic.ini"), ini).unwrap();
        if let Some(j) = json {
            std::fs::write(root.join("P1").join("streamEncoder.json"), j).unwrap();
        }
        let base = t.join("base");
        std::fs::create_dir_all(&base).unwrap();
        (root, base)
    }

    const INI_X264: &str = "[General]\r\nName=P1\r\n\r\n[Output]\r\nMode=Simple\r\n\r\n[SimpleOutput]\r\nVBitrate=6000\r\nStreamEncoder=x264\r\nRecQuality=Stream\r\n";

    #[test]
    fn ini_edit_keeps_everything_else() {
        let out = ini_set(INI_X264, "SimpleOutput", "StreamEncoder", "nvenc");
        assert!(out.contains("StreamEncoder=nvenc"));
        assert!(out.contains("VBitrate=6000") && out.contains("RecQuality=Stream") && out.contains("[General]"));
        assert!(out.contains("\r\n") && !out.replace("\r\n", "").contains('\n'));
        let added = ini_set(INI_X264, "AdvOut", "Encoder", "obs_nvenc_h264_tex");
        assert_eq!(ini_get(&added, "AdvOut", "Encoder").as_deref(), Some("obs_nvenc_h264_tex"));
    }

    #[test]
    fn scan_flags_cpu_encoder_and_apply_then_revert_restores() {
        let (root, base) = fixture("a", INI_X264, None);
        let r = scan_in(Some(root.clone()), &base, true, false);
        assert!(!r.profiles[0].hardware && !r.profiles[0].advice.is_empty());
        let r = apply_in(root.clone(), &base, "P1", true, false).unwrap();
        assert!(r.profiles[0].hardware && r.profiles[0].tuned && r.profiles[0].backup);
        let j = read_json(&root.join("P1").join("streamEncoder.json"));
        assert_eq!(j["preset2"], "p5");
        let r = revert_in(root.clone(), &base, "P1", true, false).unwrap();
        assert!(!r.profiles[0].hardware && !r.profiles[0].backup);
        assert_eq!(std::fs::read_to_string(root.join("P1").join("basic.ini")).unwrap(), INI_X264);
        assert!(!root.join("P1").join("streamEncoder.json").exists());
    }

    #[test]
    fn existing_json_keys_are_kept_and_guards_work() {
        let ini = INI_X264.replace("x264", "nvenc");
        let (root, base) = fixture("b", &ini, Some("{\"rate_control\":\"CBR\",\"bitrate\":9000}"));
        assert!(apply_in(root.clone(), &base, "P1", true, true).is_err()); // OBS aberto
        assert!(apply_in(root.clone(), &base, "P1", false, false).is_err()); // sem NVIDIA
        assert!(apply_in(root.clone(), &base, "..\\x", true, false).is_err());
        apply_in(root.clone(), &base, "P1", true, false).unwrap();
        let j = read_json(&root.join("P1").join("streamEncoder.json"));
        assert_eq!(j["rate_control"], "CBR");
        assert_eq!(j["bitrate"], 9000);
        assert_eq!(j["multipass"], "disabled");
        revert_in(root.clone(), &base, "P1", true, false).unwrap();
        let j = read_json(&root.join("P1").join("streamEncoder.json"));
        assert!(j.get("preset2").is_none() && j["bitrate"] == 9000);
    }
}
