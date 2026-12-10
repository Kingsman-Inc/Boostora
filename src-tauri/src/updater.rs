//! In-app updater using the CodeNext feed protocol:
//! `GET {origin}/updates/boostora/desktop/latest` -> `{ version, downloadUrl, sha256, notes?, size? }`.
//! Download and checks mirror the CodeNext Launcher: trusted origin, MZ header,
//! minimum size, SHA-256, then a silent `/S` install.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tauri::Emitter;

const SLUG: &str = "boostora";
const ORIGIN_STABLE: &str = "https://codenest-server-production.up.railway.app";
const ORIGIN_BETA: &str = "https://codenest-server-beta-production.up.railway.app";
const MIN_INSTALLER_BYTES: u64 = 1_000_000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    /// "available" | "up_to_date" | "no_feed"
    pub status: String,
    pub notes: String,
    pub download_url: String,
    pub sha256: String,
    pub size: u64,
    pub origin: String,
}

#[derive(Deserialize)]
struct Feed {
    version: String,
    #[serde(rename = "downloadUrl")]
    download_url: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    notes: Option<serde_json::Value>,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Serialize, Clone)]
struct Progress {
    stage: &'static str,
    done: u64,
    total: u64,
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Origin of the feed. `BOOSTORA_UPDATE_BASE` is honoured only for loopback (local testing).
fn origin_for(channel: &str) -> String {
    if let Ok(base) = std::env::var("BOOSTORA_UPDATE_BASE") {
        let b = base.trim().trim_end_matches('/').to_string();
        if b.starts_with("http://127.0.0.1") || b.starts_with("http://localhost") {
            return b;
        }
    }
    if channel == "beta" { ORIGIN_BETA } else { ORIGIN_STABLE }.to_string()
}

fn trusted(url: &str, origin: &str) -> bool {
    if url.starts_with(origin) {
        return true;
    }
    url.starts_with("https://") && (url.contains(".up.railway.app/") || url.contains("github.com/Kingsman-Inc/"))
}

fn parts(v: &str) -> Vec<u64> {
    v.trim_start_matches('v')
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().unwrap_or(0))
        .collect()
}

fn version_newer(latest: &str, current: &str) -> bool {
    let (a, b) = (parts(latest), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

fn curl() -> Command {
    let mut c = Command::new("curl.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn notes_text(v: &Option<serde_json::Value>) -> String {
    match v {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str())
            .map(|s| format!("• {s}"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn fetch_feed(channel: &str) -> Result<(Feed, String), String> {
    let origin = origin_for(channel);
    let url = format!("{origin}/updates/{SLUG}/desktop/latest");
    let out = curl()
        .args(["-s", "-L", "-m", "12", "-w", "\n%{http_code}", &url])
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, code) = text.rsplit_once('\n').unwrap_or((&text, "0"));
    match code.trim() {
        "200" => {}
        "404" => return Err("no_feed".into()),
        "0" | "000" => return Err("offline".into()),
        c => return Err(format!("http {c}")),
    }
    let feed: Feed = serde_json::from_str(body).map_err(|e| format!("invalid feed: {e}"))?;
    Ok((feed, origin))
}

fn info_from(feed: Feed, origin: String) -> UpdateInfo {
    let cur = current_version().to_string();
    let url = if feed.download_url.starts_with("http") {
        feed.download_url.clone()
    } else {
        format!("{origin}/{}", feed.download_url.trim_start_matches('/'))
    };
    UpdateInfo {
        status: if version_newer(&feed.version, &cur) { "available" } else { "up_to_date" }.into(),
        current: cur,
        notes: notes_text(&feed.notes),
        latest: feed.version,
        download_url: url,
        sha256: feed.sha256.to_lowercase(),
        size: feed.size.unwrap_or(0),
        origin,
    }
}

#[tauri::command]
pub async fn update_check(channel: String) -> Result<UpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(move || match fetch_feed(&channel) {
        Ok((feed, origin)) => Ok(info_from(feed, origin)),
        Err(e) if e == "no_feed" => Ok(UpdateInfo {
            current: current_version().into(),
            latest: current_version().into(),
            status: "no_feed".into(),
            notes: String::new(),
            download_url: String::new(),
            sha256: String::new(),
            size: 0,
            origin: origin_for(&channel),
        }),
        Err(e) => Err(e),
    })
    .await
    .map_err(|e| e.to_string())?
}

fn update_dir() -> PathBuf {
    let d = std::env::temp_dir().join("boostora-update");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn sha256_file(p: &std::path::Path) -> Result<String, String> {
    let mut f = std::fs::File::open(p).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn emit(app: &tauri::AppHandle, stage: &'static str, done: u64, total: u64) {
    let _ = app.emit("update-progress", Progress { stage, done, total });
}

fn download_and_install(app: &tauri::AppHandle, channel: &str) -> Result<(), String> {
    let (feed, origin) = fetch_feed(channel).map_err(|e| if e == "no_feed" { "no_feed".into() } else { e })?;
    let info = info_from(feed, origin);
    if info.status != "available" {
        return Err("up_to_date".into());
    }
    if !trusted(&info.download_url, &info.origin) {
        return Err("untrusted download origin".into());
    }
    if info.sha256.len() != 64 {
        return Err("the feed has no valid SHA-256; refusing to install".into());
    }
    let dest = update_dir().join(format!("Boostora-Setup-{}.exe", info.latest));
    let _ = std::fs::remove_file(&dest);

    emit(app, "download", 0, info.size);
    let mut child = curl()
        .args(["-s", "-L", "-f", "--retry", "2", "-o"])
        .arg(&dest)
        .arg(&info.download_url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    loop {
        let done = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
        emit(app, "download", done, info.size);
        match child.try_wait() {
            Ok(Some(st)) => {
                if !st.success() {
                    let _ = std::fs::remove_file(&dest);
                    return Err("download failed".into());
                }
                break;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(200)),
            Err(e) => return Err(e.to_string()),
        }
    }

    emit(app, "verify", 1, 1);
    let len = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    let mut head = [0u8; 2];
    let _ = std::fs::File::open(&dest).and_then(|mut f| f.read_exact(&mut head));
    let fail = |m: &str| {
        let _ = std::fs::remove_file(&dest);
        Err(m.to_string())
    };
    if len < MIN_INSTALLER_BYTES {
        return fail("downloaded file is too small to be an installer");
    }
    if &head != b"MZ" {
        return fail("downloaded file is not a Windows executable");
    }
    if sha256_file(&dest)? != info.sha256 {
        return fail("SHA-256 does not match; update discarded");
    }

    emit(app, "install", 1, 1);
    // The installer replaces boostora-daemon.exe: stop it first (it reverts all tweaks).
    let _ = crate::ipc_client::send_ipc_request(&boostora_common::ipc::IpcRequest::Shutdown);
    std::thread::sleep(std::time::Duration::from_millis(900));
    // Silent install, then reopen the app from the same place (cmd keeps running after we exit).
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new("cmd.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(format!(
            "/C \"\"{}\" /S && start \"\" \"{}\"\"",
            dest.display(),
            exe.display()
        ));
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().map_err(|e| format!("could not start the installer: {e}"))?;
    std::thread::sleep(std::time::Duration::from_millis(600));
    app.exit(0);
    Ok(())
}

#[tauri::command]
pub async fn update_install(app: tauri::AppHandle, channel: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || download_and_install(&app, &channel))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert!(version_newer("0.2.0", "0.1.0"));
        assert!(version_newer("v1.0.0", "0.9.9"));
        assert!(version_newer("0.1.1", "0.1"));
        assert!(!version_newer("0.1.0", "0.1.0"));
        assert!(!version_newer("0.0.9", "0.1.0"));
    }

    #[test]
    fn trust_rules() {
        let o = "https://codenest-server-production.up.railway.app";
        assert!(trusted(&format!("{o}/dl/x.exe"), o));
        assert!(!trusted("https://evil.example.com/x.exe", o));
        assert!(!trusted("http://evil.example.com/x.exe", o));
    }

    #[test]
    fn loopback_override_only() {
        std::env::set_var("BOOSTORA_UPDATE_BASE", "https://evil.example.com");
        assert!(origin_for("stable").contains("railway"));
        std::env::set_var("BOOSTORA_UPDATE_BASE", "http://127.0.0.1:9999/");
        assert_eq!(origin_for("stable"), "http://127.0.0.1:9999");
        std::env::remove_var("BOOSTORA_UPDATE_BASE");
    }
}
