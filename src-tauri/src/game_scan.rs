//! Finds the games installed on this PC (Steam, Epic, GOG) and creates a safe
//! profile for each one that does not have one yet. Runs at startup and every
//! few minutes, so a newly installed game gets its profile automatically.
//! Profiles the user deleted are not recreated (`auto_profiles_seen.json`).

use boostora_common::profile::GameProfile;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use tauri::Emitter;

#[derive(Debug, Clone, PartialEq)]
pub struct InstalledGame {
    pub name: String,
    pub exe: String,
}

const SKIP_EXE: [&str; 22] = [
    "unins", "uninstall", "crash", "redist", "vcredist", "vc_redist", "dxsetup", "setup", "installer",
    "easyanticheat", "battleye", "beservice", "helper", "dotnet", "ue4prereq", "prereq", "report",
    "notification", "updater", "bootstrap", "7z", "cefprocess",
];
const SKIP_GAME: [&str; 9] = [
    "redistributable", "steamworks", "proton", "steam linux runtime", "sdk", "dedicated server",
    "benchmark", "wallpaper engine", "soundtrack",
];

fn reg_query(key: &str, value: &str) -> Option<String> {
    let out = hidden(Command::new("reg.exe").args(["query", key, "/v", value])).output().ok()?;
    let text = crate::textenc::decode_console(&out.stdout);
    let line = text.lines().find(|l| l.contains(value))?;
    let idx = line.find("REG_SZ")?;
    Some(line[idx + 6..].trim().to_string())
}

fn hidden(c: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

fn vdf_value(line: &str, key: &str) -> Option<String> {
    let l = line.trim();
    let prefix = format!("\"{key}\"");
    if !l.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
        return None;
    }
    let rest = l[prefix.len()..].trim();
    let rest = rest.strip_prefix('"')?;
    let end = rest.rfind('"')?;
    Some(rest[..end].replace("\\\\", "\\"))
}

/// Main executable of an install folder: the biggest plausible .exe (depth <= 3).
pub fn main_exe(dir: &Path) -> Option<String> {
    let mut best: Option<(u64, String)> = None;
    let mut budget = 4000usize;
    let mut stack = vec![(dir.to_path_buf(), 0u8)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let p = e.path();
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                if depth < 3 && !n.contains("redist") && !n.contains("_commonredist") && !n.contains("directx") {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let low = name.to_ascii_lowercase();
            if !low.ends_with(".exe") || SKIP_EXE.iter().any(|s| low.contains(s)) {
                continue;
            }
            if best.as_ref().map_or(true, |(sz, _)| md.len() > *sz) {
                best = Some((md.len(), name));
            }
        }
    }
    best.map(|(_, n)| n)
}

fn steam_libraries() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(p) = reg_query(r"HKCU\Software\Valve\Steam", "SteamPath") {
        roots.push(PathBuf::from(p.replace('/', "\\")));
    }
    roots.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
    let mut libs: Vec<PathBuf> = Vec::new();
    for r in roots.clone() {
        if let Ok(text) = std::fs::read_to_string(r.join("steamapps").join("libraryfolders.vdf")) {
            for line in text.lines() {
                if let Some(p) = vdf_value(line, "path") {
                    libs.push(PathBuf::from(p));
                }
            }
        }
    }
    libs.extend(roots);
    let mut seen = HashSet::new();
    libs.retain(|p| p.join("steamapps").is_dir() && seen.insert(p.to_string_lossy().to_ascii_lowercase()));
    libs
}

fn scan_steam(out: &mut Vec<InstalledGame>) {
    for lib in steam_libraries() {
        let apps = lib.join("steamapps");
        let Ok(rd) = std::fs::read_dir(&apps) else { continue };
        for e in rd.flatten() {
            let fname = e.file_name().to_string_lossy().to_string();
            if !(fname.starts_with("appmanifest_") && fname.ends_with(".acf")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
            let (mut name, mut dir) = (None, None);
            for line in text.lines() {
                name = name.or_else(|| vdf_value(line, "name"));
                dir = dir.or_else(|| vdf_value(line, "installdir"));
            }
            let (Some(name), Some(dir)) = (name, dir) else { continue };
            let low = name.to_ascii_lowercase();
            if SKIP_GAME.iter().any(|s| low.contains(s)) {
                continue;
            }
            if let Some(exe) = main_exe(&apps.join("common").join(dir)) {
                out.push(InstalledGame { name, exe });
            }
        }
    }
}

fn scan_epic(out: &mut Vec<InstalledGame>) {
    let pd = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    let dir = PathBuf::from(pd).join(r"Epic\EpicGamesLauncher\Data\Manifests");
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if e.path().extension().and_then(|x| x.to_str()) != Some("item") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let name = v["DisplayName"].as_str().unwrap_or_default().to_string();
        let loc = v["InstallLocation"].as_str().unwrap_or_default();
        let launch = v["LaunchExecutable"].as_str().unwrap_or_default();
        if name.is_empty() || SKIP_GAME.iter().any(|s| name.to_ascii_lowercase().contains(s)) {
            continue;
        }
        let exe = Path::new(launch)
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .filter(|f| f.to_ascii_lowercase().ends_with(".exe"))
            .or_else(|| main_exe(Path::new(loc)));
        if let Some(exe) = exe {
            out.push(InstalledGame { name, exe });
        }
    }
}

fn scan_gog(out: &mut Vec<InstalledGame>) {
    let mut roots = vec![PathBuf::from(r"C:\GOG Games"), PathBuf::from(r"C:\Program Files (x86)\GOG Galaxy\Games")];
    for d in b'D'..=b'F' {
        roots.push(PathBuf::from(format!("{}:\\GOG Games", d as char)));
    }
    for root in roots {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        for e in rd.flatten() {
            if e.path().is_dir() {
                if let Some(exe) = main_exe(&e.path()) {
                    out.push(InstalledGame { name: e.file_name().to_string_lossy().to_string(), exe });
                }
            }
        }
    }
}

fn reg_subkeys(key: &str) -> Vec<String> {
    let Ok(out) = hidden(Command::new("reg.exe").args(["query", key])).output() else { return Vec::new() };
    crate::textenc::decode_console(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| l.len() > key.len() && l.to_ascii_lowercase().starts_with(&key.to_ascii_lowercase()))
        .collect()
}

fn push_dir(out: &mut Vec<InstalledGame>, name: &str, dir: &Path) {
    if !dir.is_dir() || SKIP_GAME.iter().any(|s| name.to_ascii_lowercase().contains(s)) {
        return;
    }
    if let Some(exe) = main_exe(dir) {
        out.push(InstalledGame { name: name.to_string(), exe });
    }
}

fn scan_subfolders(out: &mut Vec<InstalledGame>, root: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        if e.path().is_dir() {
            push_dir(out, &e.file_name().to_string_lossy(), &e.path());
        }
    }
}

fn scan_ubisoft(out: &mut Vec<InstalledGame>) {
    for base in [
        r"HKLM\SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs",
        r"HKLM\SOFTWARE\Ubisoft\Launcher\Installs",
    ] {
        for sub in reg_subkeys(base) {
            if let Some(dir) = reg_query(&sub, "InstallDir") {
                let dir = PathBuf::from(dir.replace('/', "\\"));
                let name = dir.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                push_dir(out, &name, &dir);
            }
        }
    }
    scan_subfolders(out, Path::new(r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\games"));
}

fn scan_ea(out: &mut Vec<InstalledGame>) {
    for base in [r"HKLM\SOFTWARE\WOW6432Node\EA Games", r"HKLM\SOFTWARE\EA Games", r"HKLM\SOFTWARE\WOW6432Node\Electronic Arts"] {
        for sub in reg_subkeys(base) {
            let dir = reg_query(&sub, "Install Dir").or_else(|| reg_query(&sub, "InstallDir"));
            if let Some(dir) = dir {
                let name = sub.rsplit('\\').next().unwrap_or_default().to_string();
                push_dir(out, &name, Path::new(dir.trim_end_matches('\\')));
            }
        }
    }
    for root in [r"C:\Program Files\EA Games", r"C:\Program Files (x86)\EA Games", r"C:\Program Files\Electronic Arts", r"C:\Program Files (x86)\Origin Games"] {
        scan_subfolders(out, Path::new(root));
    }
}

fn scan_xbox(out: &mut Vec<InstalledGame>) {
    for d in b'C'..=b'H' {
        let root = PathBuf::from(format!("{}:\\XboxGames", d as char));
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let content = p.join("Content");
            let dir = if content.is_dir() { content } else { p.clone() };
            push_dir(out, &e.file_name().to_string_lossy(), &dir);
        }
    }
}

pub fn scan_installed() -> Vec<InstalledGame> {
    let mut all = Vec::new();
    scan_steam(&mut all);
    scan_epic(&mut all);
    scan_gog(&mut all);
    scan_ubisoft(&mut all);
    scan_ea(&mut all);
    scan_xbox(&mut all);
    let mut seen = HashSet::new();
    all.retain(|g| seen.insert(g.exe.to_ascii_lowercase()));
    all
}

fn esc(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect::<String>().replace('\\', "\\\\").replace('"', "\\\"")
}

pub fn profile_toml(g: &InstalledGame) -> String {
    let id: String = g
        .exe
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE")
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!(
        "[meta]\nid = \"auto-{id}\"\nname = \"{}\"\nexecutable = \"{}\"\nenabled = true\nengine = \"Auto\"\ndescription = \"Created automatically when the game was found installed. Safe defaults; anti-cheat is detected automatically.\"\nauthor = \"Boostora\"\n\n[cpu]\npriority = \"above_normal\"\n\n[system]\n",
        esc(&g.name),
        esc(&g.exe)
    )
}

fn seen_file() -> PathBuf {
    crate::resolve_base_dir().join("auto_profiles_seen.json")
}

fn load_seen() -> HashSet<String> {
    std::fs::read_to_string(seen_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

/// Creates the missing profiles. Returns the names of the games that got one.
pub fn sync_profiles() -> Vec<String> {
    let existing: HashSet<String> = crate::list_profiles()
        .unwrap_or_default()
        .iter()
        .map(|p| p.meta.executable.to_ascii_lowercase())
        .collect();
    let mut seen = load_seen();
    let mut created = Vec::new();
    for g in scan_installed() {
        let key = g.exe.to_ascii_lowercase();
        if existing.contains(&key) || seen.contains(&key) {
            seen.insert(key);
            continue;
        }
        let Ok(profile) = GameProfile::from_toml_str(&profile_toml(&g)) else { continue };
        if crate::save_profile(profile).is_ok() {
            seen.insert(key);
            created.push(g.name);
        }
    }
    let mut v: Vec<_> = seen.into_iter().collect();
    v.sort();
    if let Ok(t) = serde_json::to_string(&v) {
        let _ = std::fs::write(seen_file(), t);
    }
    created
}

pub fn spawn(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(6));
        loop {
            let created = sync_profiles();
            if !created.is_empty() {
                let _ = app.emit("profiles-created", created);
            }
            std::thread::sleep(std::time::Duration::from_secs(300));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vdf_values_with_escaped_paths() {
        assert_eq!(vdf_value("\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"", "path").as_deref(), Some(r"D:\SteamLibrary"));
        assert_eq!(vdf_value("\"installdir\"  \"Hades\"", "installdir").as_deref(), Some("Hades"));
        assert_eq!(vdf_value("\"appid\" \"1\"", "name"), None);
    }

    #[test]
    fn generated_profile_is_valid_and_escaped() {
        let g = InstalledGame { name: "Weird \"Game\" \\ 2".into(), exe: "weird game.exe".into() };
        let p = GameProfile::from_toml_str(&profile_toml(&g)).unwrap();
        assert_eq!(p.meta.name, "Weird \"Game\" \\ 2");
        assert_eq!(p.meta.id, "auto-weird_game");
    }

    #[test]
    fn picks_biggest_real_exe() {
        let d = std::env::temp_dir().join("cp_scan_test");
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("bin")).unwrap();
        std::fs::write(d.join("unins000.exe"), vec![0u8; 900]).unwrap();
        std::fs::write(d.join("UnityCrashHandler64.exe"), vec![0u8; 800]).unwrap();
        std::fs::write(d.join("bin").join("Game.exe"), vec![0u8; 500]).unwrap();
        assert_eq!(main_exe(&d).as_deref(), Some("Game.exe"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
