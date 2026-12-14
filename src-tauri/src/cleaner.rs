//! Limpeza de lixo do Windows e limpeza automática (que pára enquanto jogas).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub struct Cat {
    pub id: &'static str,
    pub label: &'static str,
    pub admin: bool,
    /// O que é apagado e porque é seguro. Mostrado na interface.
    pub desc: &'static str,
    /// Incluída em "Limpar tudo o que é seguro" (as outras ficam à escolha).
    pub safe: bool,
}

pub const CATS: [Cat; 14] = [
    Cat { id: "user_temp", label: "Temporary files (your user)", admin: false, safe: true,
        desc: "Leftovers that programs put in your Temp folder. Files changed in the last hour are kept." },
    Cat { id: "windows_temp", label: "Temporary files (Windows)", admin: true, safe: true,
        desc: "The same for the Windows Temp folder. Files changed in the last hour are kept." },
    Cat { id: "crash_dumps", label: "Crash dumps and error reports", admin: false, safe: true,
        desc: "Memory dumps and reports made when a program crashed. Only useful to a developer." },
    Cat { id: "memory_dumps", label: "System crash dumps (blue screens)", admin: true, safe: true,
        desc: "MEMORY.DMP, minidumps and live kernel reports from system crashes. They can take several GB." },
    Cat { id: "shader_cache", label: "Shader caches (NVIDIA, AMD, DirectX)", admin: false, safe: true,
        desc: "Compiled shaders. Games rebuild them, so the first minute after cleaning can stutter a little." },
    Cat { id: "thumbnails", label: "Thumbnail cache", admin: false, safe: true,
        desc: "Small preview pictures that Explorer rebuilds when you open a folder." },
    Cat { id: "inet_cache", label: "Internet and web view cache", admin: false, safe: true,
        desc: "Pages and images cached by Windows apps and the old Edge engine. Rebuilt as you browse." },
    Cat { id: "windows_update", label: "Downloaded Windows Update files", admin: true, safe: true,
        desc: "Installers that Windows Update already used. Windows downloads again if it needs one." },
    Cat { id: "delivery_opt", label: "Delivery Optimization cache", admin: true, safe: true,
        desc: "Update pieces Windows keeps to share with other PCs. Safe to remove." },
    Cat { id: "windows_logs", label: "Windows servicing logs", admin: true, safe: true,
        desc: "Old CBS and DISM log files. They only matter if you are debugging Windows Update." },
    Cat { id: "driver_leftovers", label: "Graphics driver installer leftovers", admin: false, safe: true,
        desc: "Extracted NVIDIA installers (C:\\NVIDIA) and downloaded driver packages. Not the driver itself." },
    Cat { id: "recycle_bin", label: "Recycle Bin", admin: false, safe: false,
        desc: "Everything you deleted. You cannot get it back after this." },
    Cat { id: "launcher_cache", label: "Launcher and browser caches (closed apps only)", admin: false, safe: true,
        desc: "Steam shader and web caches, Epic, EA, Ubisoft, Discord, Chrome, Edge and Brave caches. Skips any app that is open. Logins and games are never touched." },
    Cat { id: "prefetch_old", label: "Old Windows prefetch data", admin: true, safe: false,
        desc: "Windows rebuilds it, but the next launch of each program is a little slower. Off by default." },
];

pub fn needs_admin(id: &str) -> bool {
    CATS.iter().find(|c| c.id == id).map(|c| c.admin).unwrap_or(false)
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}

/// Pastas de uma categoria. `files_only` = só apaga ficheiros que casem (thumbcache_*.db).
fn dirs_of(id: &str) -> Vec<PathBuf> {
    let local = env_path("LOCALAPPDATA").unwrap_or_default();
    let win = env_path("SystemRoot").unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let pd = env_path("ProgramData").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    match id {
        "user_temp" => env_path("TEMP").into_iter().collect(),
        "windows_temp" => vec![win.join("Temp")],
        "crash_dumps" => vec![local.join("CrashDumps"), pd.join(r"Microsoft\Windows\WER\ReportArchive"), pd.join(r"Microsoft\Windows\WER\ReportQueue")],
        "shader_cache" => vec![
            local.join(r"NVIDIA\DXCache"),
            local.join(r"NVIDIA\GLCache"),
            local.join("D3DSCache"),
            local.join(r"AMD\DxCache"),
            local.join(r"AMD\GLCache"),
        ],
        "thumbnails" => vec![local.join(r"Microsoft\Windows\Explorer")],
        "windows_update" => vec![win.join(r"SoftwareDistribution\Download")],
        "memory_dumps" => vec![win.join("Minidump"), win.join("LiveKernelReports")],
        "inet_cache" => vec![local.join(r"Microsoft\Windows\INetCache"), local.join(r"Microsoft\Windows\WebCache\Cache")],
        "delivery_opt" => vec![win.join(r"ServiceProfiles\NetworkService\AppData\Local\Microsoft\Windows\DeliveryOptimization\Cache")],
        "windows_logs" => vec![win.join(r"Logs\CBS"), win.join(r"Logs\DISM")],
        "driver_leftovers" => vec![pd.join(r"NVIDIA Corporation\Downloader"), PathBuf::from(r"C:\NVIDIA")],
        "prefetch_old" => vec![win.join("Prefetch")],
        _ => vec![],
    }
}

/// Ficheiros soltos (não pastas) de uma categoria.
fn files_of(id: &str) -> Vec<PathBuf> {
    let win = env_path("SystemRoot").unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    match id {
        "memory_dumps" => vec![win.join("MEMORY.DMP")],
        _ => vec![],
    }
}

fn single_files(id: &str, delete: bool) -> u64 {
    let mut total = 0;
    for f in files_of(id) {
        let Ok(meta) = std::fs::metadata(&f) else { continue };
        if !meta.is_file() {
            continue;
        }
        if delete {
            if std::fs::remove_file(&f).is_ok() {
                total += meta.len();
            }
        } else {
            total += meta.len();
        }
    }
    total
}

/// Pastas "steamapps" de todas as bibliotecas Steam (a principal e as de outros discos).
fn steam_libraries() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let pf86 = env_path("ProgramFiles(x86)").unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let main = pf86.join("Steam");
    if let Ok(text) = std::fs::read_to_string(main.join(r"steamapps\libraryfolders.vdf")) {
        for line in text.lines() {
            if let Some(p) = vdf_path_value(line) {
                out.push(PathBuf::from(p).join("steamapps"));
            }
        }
    }
    let main_apps = main.join("steamapps");
    if main_apps.is_dir() && !out.iter().any(|p| p == &main_apps) {
        out.push(main_apps);
    }
    out
}

/// `"path"		"D:\\SteamLibrary"` -> `D:\SteamLibrary`.
fn vdf_path_value(line: &str) -> Option<String> {
    let l = line.trim();
    if !l.starts_with("\"path\"") {
        return None;
    }
    let parts: Vec<&str> = l.split('"').collect();
    parts.get(3).map(|p| p.replace("\\\\", "\\"))
}

/// Caches of launchers and browsers: (process that must be closed, folders). Only caches that the app
/// rebuilds by itself; logins, saved games, chats and offline media are never in these folders.
fn launcher_groups() -> Vec<(&'static str, Vec<PathBuf>)> {
    let local = env_path("LOCALAPPDATA").unwrap_or_default();
    let roaming = env_path("APPDATA").unwrap_or_default();
    let chromium = |root: PathBuf| -> Vec<PathBuf> { ["Cache", "Code Cache", "GPUCache"].iter().map(|d| root.join(d)).collect() };
    vec![
        ("steamwebhelper.exe", vec![local.join(r"Steam\htmlcache")]),
        // Shaders compilados pelo Steam: voltam a ser criados ao abrir cada jogo.
        ("steam.exe", steam_libraries().into_iter().map(|l| l.join("shadercache")).collect()),
        ("EpicGamesLauncher.exe", vec![local.join(r"EpicGamesLauncher\Saved\webcache"), local.join(r"EpicGamesLauncher\Saved\webcache_4147"), local.join(r"EpicGamesLauncher\Saved\Logs")]),
        ("EADesktop.exe", vec![local.join(r"Electronic Arts\EA Desktop\CEF"), local.join(r"Electronic Arts\EA Desktop\Logs")]),
        ("UbisoftConnect.exe", vec![local.join(r"Ubisoft Game Launcher\cache"), local.join(r"Ubisoft Game Launcher\logs")]),
        ("Discord.exe", [chromium(roaming.join("discord"))].concat()),
        ("chrome.exe", [chromium(local.join(r"Google\Chrome\User Data\Default"))].concat()),
        ("msedge.exe", [chromium(local.join(r"Microsoft\Edge\User Data\Default"))].concat()),
        ("brave.exe", [chromium(local.join(r"BraveSoftware\Brave-Browser\User Data\Default"))].concat()),
    ]
}

/// Is a program with this image name running right now?
pub(crate) fn is_running(image: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(o) = std::process::Command::new("tasklist").args(["/FI", &format!("IMAGENAME eq {image}"), "/NH"]).creation_flags(0x0800_0000).output() {
            return String::from_utf8_lossy(&o.stdout).to_lowercase().contains(&image.to_lowercase());
        }
    }
    true // if in doubt, treat it as running and leave its cache alone
}

fn launcher_cache(delete: bool) -> u64 {
    let mut total = 0;
    for (proc_name, dirs) in launcher_groups() {
        if delete && is_running(proc_name) {
            continue; // never touch the cache of a program that is open
        }
        for d in dirs {
            total += walk("launcher_cache", &d, delete, 0);
        }
    }
    total
}

fn want(id: &str, path: &Path) -> bool {
    if id == "thumbnails" {
        return path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase().starts_with("thumbcache_") && n.ends_with(".db"))
            .unwrap_or(false);
    }
    true
}

/// Ficheiros alterados na última hora ficam (podem estar a ser usados por um instalador).
fn too_recent(id: &str, meta: &std::fs::Metadata) -> bool {
    if !matches!(id, "user_temp" | "windows_temp") {
        return false;
    }
    meta.modified()
        .ok()
        .and_then(|m| SystemTime::now().duration_since(m).ok())
        .map(|d| d < Duration::from_secs(3600))
        .unwrap_or(false)
}

fn walk(id: &str, dir: &Path, delete: bool, depth: u32) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = e.metadata() else { continue };
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if depth < 12 {
                total += walk(id, &p, delete, depth + 1);
                if delete {
                    let _ = std::fs::remove_dir(&p); // só funciona se ficou vazia
                }
            }
        } else if want(id, &p) && !too_recent(id, &meta) {
            if delete {
                if std::fs::remove_file(&p).is_ok() {
                    total += meta.len();
                }
            } else {
                total += meta.len();
            }
        }
    }
    total
}

#[cfg(windows)]
fn recycle_bytes() -> u64 {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe {
        if SHQueryRecycleBinW(PCWSTR::null(), &mut info).is_ok() {
            info.i64Size.max(0) as u64
        } else {
            0
        }
    }
}
#[cfg(not(windows))]
fn recycle_bytes() -> u64 {
    0
}

#[cfg(windows)]
fn empty_recycle() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND};
    unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND).is_ok() }
}
#[cfg(not(windows))]
fn empty_recycle() -> bool {
    false
}

#[derive(Serialize)]
pub struct JunkItem {
    pub id: String,
    pub label: String,
    pub desc: String,
    pub bytes: u64,
    pub admin: bool,
    pub safe: bool,
    /// Programs that are open right now and keep part of this cache from being cleaned.
    pub blocked: Vec<Blocker>,
}

#[derive(Serialize, Clone)]
pub struct Blocker {
    pub label: String,
    pub images: Vec<String>,
}

fn friendly(image: &str) -> &'static str {
    match image.to_ascii_lowercase().as_str() {
        "steamwebhelper.exe" | "steam.exe" => "Steam",
        "epicgameslauncher.exe" => "Epic Games",
        "eadesktop.exe" => "EA app",
        "ubisoftconnect.exe" => "Ubisoft Connect",
        "discord.exe" => "Discord",
        "chrome.exe" => "Google Chrome",
        "msedge.exe" => "Microsoft Edge",
        "brave.exe" => "Brave",
        _ => "Other",
    }
}

/// Open programs that hold cache the cleaner would otherwise free (grouped by app name).
pub fn launcher_blockers() -> Vec<Blocker> {
    let mut out: Vec<Blocker> = Vec::new();
    for (image, dirs) in launcher_groups() {
        if !dirs.iter().any(|d| walk("launcher_cache", d, false, 0) > 0) || !is_running(image) {
            continue;
        }
        let label = friendly(image);
        match out.iter_mut().find(|b| b.label == label) {
            Some(b) => b.images.push(image.to_string()),
            None => out.push(Blocker { label: label.to_string(), images: vec![image.to_string()] }),
        }
    }
    out
}

/// Closes the given programs (only ones from the cache list): politely first, then by force after a few seconds.
/// Returns the images that are still running.
pub fn close_programs(images: &[String]) -> Vec<String> {
    let allowed: Vec<&str> = launcher_groups().into_iter().map(|(i, _)| i).collect();
    let todo: Vec<String> = images.iter().filter(|i| allowed.iter().any(|a| a.eq_ignore_ascii_case(i))).cloned().collect();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let kill = |img: &str, force: bool| {
            let mut c = std::process::Command::new("taskkill");
            c.args(["/IM", img, "/T"]);
            if force { c.arg("/F"); }
            let _ = c.creation_flags(0x0800_0000).output();
        };
        for img in &todo { kill(img, false); }
        for _ in 0..10 {
            if !todo.iter().any(|i| is_running(i)) { break; }
            std::thread::sleep(Duration::from_millis(500));
        }
        for img in todo.iter().filter(|i| is_running(i)) { kill(img, true); }
        std::thread::sleep(Duration::from_millis(800));
    }
    todo.into_iter().filter(|i| is_running(i)).collect()
}

pub fn scan() -> Vec<JunkItem> {
    CATS.iter()
        .map(|c| {
            let bytes = if c.id == "recycle_bin" { recycle_bytes() } else if c.id == "launcher_cache" { launcher_cache(false) } else { dirs_of(c.id).iter().map(|d| walk(c.id, d, false, 0)).sum::<u64>() + single_files(c.id, false) };
            JunkItem { id: c.id.into(), label: c.label.into(), desc: c.desc.into(), bytes, admin: c.admin, safe: c.safe, blocked: if c.id == "launcher_cache" { launcher_blockers() } else { Vec::new() } }
        })
        .collect()
}

/// Apaga uma categoria e devolve os bytes libertados.
pub fn clean_one(id: &str) -> Result<u64, String> {
    if !CATS.iter().any(|c| c.id == id) {
        return Err("unknown cleanup category".into());
    }
    if id == "recycle_bin" {
        let before = recycle_bytes();
        return if empty_recycle() || before == 0 { Ok(before) } else { Err("Could not empty the Recycle Bin.".into()) };
    }
    if id == "launcher_cache" {
        return Ok(launcher_cache(true));
    }
    Ok(dirs_of(id).iter().map(|d| walk(id, d, true, 0)).sum::<u64>() + single_files(id, true))
}

pub fn fmt_mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

// ───────────────────────── limpeza automática ─────────────────────────

#[derive(Serialize, Deserialize, Clone)]
pub struct AutoClean {
    pub enabled: bool,
    pub interval_min: u32,
    pub categories: Vec<String>,
    pub trim_ram: bool,
    #[serde(default)]
    pub last_run: Option<String>,
    #[serde(default)]
    pub last_result: Option<String>,
}

impl Default for AutoClean {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_min: 60,
            categories: vec!["user_temp".into(), "crash_dumps".into(), "thumbnails".into()],
            trim_ram: true,
            last_run: None,
            last_result: None,
        }
    }
}

pub fn load_auto(base: &Path) -> AutoClean {
    std::fs::read_to_string(base.join("autoclean.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_auto(base: &Path, cfg: &AutoClean) -> Result<(), String> {
    let mut c = cfg.clone();
    c.interval_min = c.interval_min.clamp(10, 24 * 60);
    // a limpeza automática nunca pede Administrador: só categorias sem admin
    c.categories.retain(|id| CATS.iter().any(|k| k.id == id && !k.admin));
    std::fs::write(base.join("autoclean.json"), serde_json::to_string_pretty(&c).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// Corre uma limpeza automática. Devolve None se não era altura ou se há um jogo a correr.
pub fn run_auto_if_due(base: &Path, gaming: bool) -> Option<String> {
    let mut cfg = load_auto(base);
    if !cfg.enabled || gaming {
        return None;
    }
    let now = chrono::Utc::now();
    if let Some(last) = cfg.last_run.as_deref().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()) {
        if (now - last.with_timezone(&chrono::Utc)).num_minutes() < cfg.interval_min as i64 {
            return None;
        }
    }
    let mut freed = 0u64;
    for id in &cfg.categories {
        freed += clean_one(id).unwrap_or(0);
    }
    let mut msg = format!("Auto clean: {} of files removed", fmt_mb(freed));
    if cfg.trim_ram {
        let r = crate::power_tools::trim_background_ram_except(None);
        msg.push_str(&format!(", {} MB of RAM freed", r.freed_mb));
    }
    cfg.last_run = Some(now.to_rfc3339());
    cfg.last_result = Some(msg.clone());
    let _ = std::fs::write(base.join("autoclean.json"), serde_json::to_string_pretty(&cfg).unwrap_or_default());
    Some(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_deletes_only_matching_old_files_and_counts_bytes() {
        let d = std::env::temp_dir().join(format!("boostora_clean_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(d.join("sub").join("b.bin"), vec![0u8; 500]).unwrap();
        assert_eq!(walk("shader_cache", &d, false, 0), 1500); // contar não apaga
        assert!(d.join("a.bin").exists());
        assert_eq!(walk("shader_cache", &d, true, 0), 1500);
        assert!(!d.join("a.bin").exists() && !d.join("sub").exists());
        // "recent" protege temp: um ficheiro acabado de criar fica
        std::fs::write(d.join("new.tmp"), vec![0u8; 10]).unwrap();
        assert_eq!(walk("user_temp", &d, true, 0), 0);
        assert!(d.join("new.tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn thumbnails_only_match_thumbcache_db() {
        assert!(want("thumbnails", Path::new("x/thumbcache_256.db")));
        assert!(!want("thumbnails", Path::new("x/other.dat")));
    }

    #[test]
    fn auto_clean_never_keeps_admin_categories() {
        let d = std::env::temp_dir().join(format!("boostora_auto_test_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut c = AutoClean::default();
        c.categories = vec!["windows_temp".into(), "user_temp".into(), "bogus".into()];
        c.interval_min = 1;
        save_auto(&d, &c).unwrap();
        let l = load_auto(&d);
        assert_eq!(l.categories, vec!["user_temp".to_string()]);
        assert_eq!(l.interval_min, 10);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(windows)]
    #[test]
    fn real_scan_is_read_only() {
        for i in scan() {
            println!("{:16} {:>10} {}", i.id, fmt_mb(i.bytes), i.label);
        }
    }

    #[test]
    fn every_category_has_a_description_and_unique_id() {
        let mut ids = std::collections::BTreeSet::new();
        for c in CATS.iter() {
            assert!(ids.insert(c.id), "duplicate {}", c.id);
            assert!(c.desc.len() > 20, "{} has no description", c.id);
            assert!(c.label.len() > 3);
        }
        assert!(CATS.iter().any(|c| !c.safe), "some categories must stay opt-in");
    }

    #[test]
    fn steam_library_paths_are_read_from_vdf_lines() {
        assert_eq!(vdf_path_value("\t\t\"path\"\t\t\"D:\\\\SteamLibrary\""), Some("D:\\SteamLibrary".to_string()));
        assert_eq!(vdf_path_value("\t\"label\"\t\t\"\""), None);
    }

    #[test]
    fn scan_lists_every_category_without_deleting() {
        let items = scan();
        assert_eq!(items.len(), CATS.len());
    }
}
