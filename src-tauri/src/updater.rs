//! In-app updater using the CodeNext feed protocol (same as the CodeNext Launcher):
//!   stable     `{production}/updates/boostora/desktop/latest`
//!   beta       `{beta server}/updates/boostora/desktop/latest`          (opt-in)
//!   community  `{production}/updates/boostora/community/latest`         (opt-in, builds by volunteers)
//! Each answers `{ version, downloadUrl, sha256, notes?, size? }`. The download must come from the
//! server of that channel; it is checked (MZ header, size, SHA-256) and run with `/S`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tauri::Emitter;

const SLUG: &str = "boostora";
const ORIGIN_STABLE: &str = "https://api.thecodenext.com";
const ORIGIN_BETA: &str = "https://beta.thecodenext.com";
const MIN_INSTALLER_BYTES: u64 = 1_000_000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Channel {
    Stable,
    Beta,
    Community,
}

impl Channel {
    fn name(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Beta => "beta",
            Channel::Community => "community",
        }
    }
    /// Feed path segment ("desktop" for stable and beta; community builds have their own).
    fn feed(self) -> &'static str {
        if self == Channel::Community { "community" } else { "desktop" }
    }
    /// On a version tie the more official channel wins.
    fn rank(self) -> u8 {
        match self {
            Channel::Stable => 2,
            Channel::Beta => 1,
            Channel::Community => 0,
        }
    }
    fn origin(self) -> String {
        if self == Channel::Beta { origin_beta() } else { origin_stable() }
    }
}

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    /// "available" | "up_to_date" | "no_feed"
    pub status: String,
    /// "stable" | "beta" | "community" (channel of `latest`)
    pub channel: String,
    pub notes: String,
    pub download_url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Deserialize, Clone)]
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

fn loopback_env(var: &str) -> Option<String> {
    let v = std::env::var(var).ok()?;
    let b = v.trim().trim_end_matches('/').to_string();
    (b.starts_with("http://127.0.0.1") || b.starts_with("http://localhost")).then_some(b)
}

/// Production server. `BOOSTORA_UPDATE_BASE` is honoured only for loopback (local testing).
fn origin_stable() -> String {
    loopback_env("BOOSTORA_UPDATE_BASE").unwrap_or_else(|| ORIGIN_STABLE.to_string())
}

/// Beta server. `BOOSTORA_BETA_BASE` is honoured only for loopback (local testing).
fn origin_beta() -> String {
    loopback_env("BOOSTORA_BETA_BASE").unwrap_or_else(|| ORIGIN_BETA.to_string())
}

/// The download has to come from the server of its own channel (community: from its own folder).
fn trusted(url: &str, channel: Channel) -> bool {
    let origin = channel.origin();
    if channel == Channel::Community {
        url.starts_with(&format!("{origin}/updates/{SLUG}/community/"))
    } else {
        url.starts_with(&format!("{origin}/"))
    }
}

/// Numbers of a version ("1.2.1-community.3" -> [1, 2, 1]).
fn version_core(v: &str) -> Vec<u64> {
    let s = v.trim().trim_start_matches(['v', 'V']).split(['+', '-']).next().unwrap_or("");
    s.split('.').map_while(|p| p.parse::<u64>().ok()).collect()
}

fn core_cmp(a: &str, b: &str) -> Ordering {
    let (x, y) = (version_core(a), version_core(b));
    for i in 0..x.len().max(y.len()) {
        let (p, q) = (x.get(i).copied().unwrap_or(0), y.get(i).copied().unwrap_or(0));
        if p != q {
            return p.cmp(&q);
        }
    }
    Ordering::Equal
}

/// 1.10.0 > 1.9.3 ; 1.0.2 > 1.0.2-beta.3 > 1.0.2-beta.2 (a stable version beats its own betas).
fn version_newer(a: &str, b: &str) -> bool {
    match core_cmp(a, b) {
        Ordering::Greater => return true,
        Ordering::Less => return false,
        Ordering::Equal => {}
    }
    let pre = |v: &str| -> Option<Vec<String>> {
        let v = v.trim().trim_start_matches(['v', 'V']).split('+').next().unwrap_or("");
        v.split_once('-').map(|(_, p)| p.split('.').map(str::to_string).collect())
    };
    match (pre(a), pre(b)) {
        (None, Some(_)) => true,
        (Some(_), None) | (None, None) => false,
        (Some(x), Some(y)) => {
            for i in 0..x.len().max(y.len()) {
                let (p, q) = (x.get(i), y.get(i));
                let ord = match (p, q) {
                    (Some(p), Some(q)) => match (p.parse::<u64>(), q.parse::<u64>()) {
                        (Ok(p), Ok(q)) => p.cmp(&q),
                        _ => p.cmp(q),
                    },
                    (Some(_), None) => Ordering::Greater,
                    (None, Some(_)) => Ordering::Less,
                    (None, None) => Ordering::Equal,
                };
                if ord != Ordering::Equal {
                    return ord == Ordering::Greater;
                }
            }
            false
        }
    }
}

/// Which update to offer to `current`? Stable always; beta and community only when the person turned them on.
/// Stable and beta must be newer than the installed one. A community build is a fork, not "next" after the official
/// one: it is offered when it is not lower and not identical (so official 1.2.0 can move to 1.2.0-community.1).
/// Among the candidates the highest numbers win; on a tie the more official channel.
fn choose(
    current: &str,
    stable: Option<Feed>,
    beta: Option<Feed>,
    community: Option<Feed>,
    beta_on: bool,
    community_on: bool,
) -> Option<(Feed, Channel)> {
    let clean = |v: &str| v.trim().trim_start_matches(['v', 'V']).to_string();
    let mut best: Option<(Feed, Channel)> = None;
    for (feed, ch, on) in [
        (stable, Channel::Stable, true),
        (beta, Channel::Beta, beta_on),
        (community, Channel::Community, community_on),
    ] {
        let Some(f) = feed.filter(|_| on) else { continue };
        let version = clean(&f.version);
        if version.is_empty() {
            continue;
        }
        let offered = if ch == Channel::Community {
            core_cmp(&version, current) != Ordering::Less && version != clean(current)
        } else if current.contains("-community") {
            // Someone on a community build is not pushed back to the official one for the same numbers.
            core_cmp(&version, current) == Ordering::Greater
        } else {
            version_newer(&version, current)
        };
        if !offered {
            continue;
        }
        let better = match &best {
            None => true,
            Some((b, bch)) => match core_cmp(&version, &clean(&b.version)) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => ch.rank() > bch.rank(),
            },
        };
        if better {
            best = Some((f, ch));
        }
    }
    best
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
        Some(serde_json::Value::String(s)) => s.chars().take(2000).collect(),
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str())
            .map(|s| format!("• {s}"))
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(2000)
            .collect(),
        _ => String::new(),
    }
}

/// `Ok(None)` = no release published there yet (404); `Err` = server unreachable or invalid.
fn fetch_feed(channel: Channel) -> Result<Option<Feed>, String> {
    let url = format!("{}/updates/{SLUG}/{}/latest", channel.origin(), channel.feed());
    let out = curl()
        .args(["-s", "-L", "-m", "12", "-w", "\n%{http_code}", &url])
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, code) = text.rsplit_once('\n').unwrap_or((&text, "0"));
    match code.trim() {
        "200" => serde_json::from_str(body).map(Some).map_err(|e| format!("invalid feed: {e}")),
        "404" => Ok(None),
        "0" | "000" => Err("offline".into()),
        c => Err(format!("http {c}")),
    }
}

struct Resolved {
    info: UpdateInfo,
    channel: Channel,
}

fn resolve(beta_on: bool, community_on: bool) -> Result<Resolved, String> {
    let cur = current_version().to_string();
    let stable = fetch_feed(Channel::Stable)?;
    // A missing or unreachable beta/community feed never breaks the normal check.
    let beta = if beta_on { fetch_feed(Channel::Beta).ok().flatten() } else { None };
    let community = if community_on { fetch_feed(Channel::Community).ok().flatten() } else { None };
    let any_feed = stable.is_some() || beta.is_some() || community.is_some();
    let stable_version = stable.as_ref().map(|f| f.version.clone());
    let pick = choose(&cur, stable, beta, community, beta_on, community_on);
    let empty = |status: &str, latest: String| UpdateInfo {
        current: cur.clone(),
        latest,
        status: status.into(),
        channel: "stable".into(),
        notes: String::new(),
        download_url: String::new(),
        sha256: String::new(),
        size: 0,
    };
    Ok(match pick {
        Some((f, ch)) => {
            let origin = ch.origin();
            let url = if f.download_url.starts_with("http") {
                f.download_url.clone()
            } else {
                format!("{origin}/{}", f.download_url.trim_start_matches('/'))
            };
            Resolved {
                channel: ch,
                info: UpdateInfo {
                    current: cur,
                    latest: f.version.trim_start_matches(['v', 'V']).to_string(),
                    status: "available".into(),
                    channel: ch.name().into(),
                    notes: notes_text(&f.notes),
                    download_url: url,
                    sha256: f.sha256.to_lowercase(),
                    size: f.size.unwrap_or(0),
                },
            }
        }
        None => Resolved {
            channel: Channel::Stable,
            info: if any_feed {
                let latest = stable_version.unwrap_or_else(|| cur.clone());
                empty("up_to_date", latest)
            } else {
                empty("no_feed", cur.clone())
            },
        },
    })
}

#[tauri::command]
pub async fn update_check(beta: bool, community: bool) -> Result<UpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(move || resolve(beta, community).map(|r| r.info))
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

fn download_and_install(app: &tauri::AppHandle, beta: bool, community: bool) -> Result<(), String> {
    let Resolved { info, channel } = resolve(beta, community)?;
    if info.status != "available" {
        return Err("up_to_date".into());
    }
    if !trusted(&info.download_url, channel) {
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
pub async fn update_install(app: tauri::AppHandle, beta: bool, community: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || download_and_install(&app, beta, community))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tests that read or change the update-server environment variables must not overlap.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn feed(v: &str) -> Option<Feed> {
        Some(Feed { version: v.into(), download_url: "x".into(), sha256: String::new(), notes: None, size: None })
    }
    fn pick(cur: &str, s: Option<Feed>, b: Option<Feed>, c: Option<Feed>, bo: bool, co: bool) -> Option<(String, Channel)> {
        choose(cur, s, b, c, bo, co).map(|(f, ch)| (f.version, ch))
    }

    #[test]
    fn version_compare() {
        assert!(version_newer("0.2.0", "0.1.0"));
        assert!(version_newer("0.3.0", "0.2.9") && version_newer("0.3.0", "0.2.10"));
        assert!(version_newer("v1.0.0", "0.9.9"));
        assert!(version_newer("1.10.0", "1.9.3"));
        assert!(!version_newer("0.1.0", "0.1.0"));
        assert!(!version_newer("0.0.9", "0.1.0"));
        assert!(version_newer("1.0.2", "1.0.2-beta.3"));
        assert!(version_newer("1.0.2-beta.3", "1.0.2-beta.2"));
        assert!(!version_newer("1.0.2-beta.1", "1.0.2"));
        assert!(version_newer("1.0.2-beta.10", "1.0.2-beta.9"));
    }

    #[test]
    fn stable_only_unless_opted_in() {
        // beta and community are ignored when the toggles are off
        assert_eq!(pick("0.2.0", feed("0.2.0"), feed("0.3.0-beta.1"), feed("0.2.0-community.1"), false, false), None);
        assert_eq!(pick("0.2.0", feed("0.2.1"), feed("0.3.0-beta.1"), None, false, false), Some(("0.2.1".into(), Channel::Stable)));
    }

    #[test]
    fn beta_wins_only_when_newer() {
        assert_eq!(pick("0.2.0", feed("0.2.0"), feed("0.3.0-beta.1"), None, true, false), Some(("0.3.0-beta.1".into(), Channel::Beta)));
        assert_eq!(pick("0.2.0", feed("0.3.0"), feed("0.3.0-beta.2"), None, true, false), Some(("0.3.0".into(), Channel::Stable)));
        assert_eq!(pick("0.3.0-beta.1", feed("0.3.0"), feed("0.3.0-beta.2"), None, true, false), Some(("0.3.0".into(), Channel::Stable)));
    }

    #[test]
    fn community_is_a_fork_not_a_successor() {
        // official 0.2.0 may move to 0.2.0-community.1 (same numbers, other build) once opted in
        assert_eq!(pick("0.2.0", feed("0.2.0"), None, feed("0.2.0-community.1"), false, true), Some(("0.2.0-community.1".into(), Channel::Community)));
        // a lower community build is never offered
        assert_eq!(pick("0.3.0", feed("0.3.0"), None, feed("0.2.0-community.4"), false, true), None);
        // on the community build, the official one with the same numbers does not pull the person back
        assert_eq!(pick("0.2.0-community.1", feed("0.2.0"), None, feed("0.2.0-community.1"), false, true), None);
        // ...but a higher official one does
        assert_eq!(pick("0.2.0-community.1", feed("0.3.0"), None, feed("0.2.0-community.1"), false, true), Some(("0.3.0".into(), Channel::Stable)));
    }

    #[test]
    fn downloads_must_come_from_their_own_channel() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = ORIGIN_STABLE;
        let b = ORIGIN_BETA;
        assert!(trusted(&format!("{p}/updates/boostora/desktop/files/x.exe"), Channel::Stable));
        assert!(trusted(&format!("{b}/updates/boostora/desktop/files/x.exe"), Channel::Beta));
        assert!(!trusted(&format!("{p}/updates/boostora/desktop/files/x.exe"), Channel::Beta));
        assert!(trusted(&format!("{p}/updates/boostora/community/files/x.exe"), Channel::Community));
        assert!(!trusted(&format!("{p}/updates/other-app/community/files/x.exe"), Channel::Community));
        assert!(!trusted("https://evil.example.com/x.exe", Channel::Stable));
        assert!(!trusted("http://api.thecodenext.com/x.exe", Channel::Stable));
    }

    #[test]
    fn loopback_override_only() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("BOOSTORA_UPDATE_BASE", "https://evil.example.com");
        assert!(origin_stable().contains("thecodenext.com"));
        std::env::set_var("BOOSTORA_UPDATE_BASE", "http://127.0.0.1:9999/");
        assert_eq!(origin_stable(), "http://127.0.0.1:9999");
        std::env::remove_var("BOOSTORA_UPDATE_BASE");
        std::env::set_var("BOOSTORA_BETA_BASE", "http://127.0.0.1:9998");
        assert_eq!(origin_beta(), "http://127.0.0.1:9998");
        std::env::remove_var("BOOSTORA_BETA_BASE");
    }
}
