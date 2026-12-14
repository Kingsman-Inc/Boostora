#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ipc_client;
mod background;
mod game_scan;
mod updater;
mod power_tools;
mod hw_stats;
mod tweaks;
mod latency;
mod dns;
mod cleaner;
mod debloat;
mod bottleneck;
mod bench;
mod fps;
mod nvidia;
mod powerplan;
mod obs;
mod upscalers;
mod wrappers;
mod settings_io;
mod textenc;

use chrono::Utc;
use boostora_ai::config_parser::analyze_config_content;
use boostora_ai::telemetry_analyzer::analyze_session;
use boostora_common::ipc::{
    AiDiagnosticReport, DaemonStatus, IpcRequest, IpcResponse, LogLevel, SessionSummary,
    TransparencyLogEntry,
};
use boostora_common::profile::GameProfile;
use boostora_common::{LAST_SESSION_FILE, STATE_BACKUP_FILE};
use boostora_daemon::cpu_topology::detect_cpu_topology;
use boostora_daemon::process_manager::get_current_process_ram_kb;
use boostora_daemon::profile_loader::ProfileRepository;
use ipc_client::send_ipc_request;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::time::Duration;
use tauri::{Emitter, Manager};

/// In-game overlay (on by default; the UI syncs it with Settings).
static SPLASH_PLAYED: AtomicBool = AtomicBool::new(false);
static CLOSE_TO_TRAY: AtomicBool = AtomicBool::new(true);
static OVERLAY_ENABLED: AtomicBool = AtomicBool::new(true);
/// 0 = auto, 1 = top-left, 2 = top-right, 3 = bottom-left, 4 = bottom-right, 5 = custom (dragged).
static OVERLAY_POS: AtomicU8 = AtomicU8::new(0);

/// Window size = card (260 wide) + 6 px transparent padding on each side.
const OVERLAY_PAD: f64 = 6.0;
const OVERLAY_W: f64 = 860.0;
/// Window height leaves room for the "Drag to move / Done" bar shown in move mode.
const OVERLAY_H: f64 = 130.0;
/// Height of the card in normal mode (used to align it to bottom corners).
const OVERLAY_CARD_H: f64 = 62.0;
/// Real size of the overlay card (logical px), reported by the overlay page as its content changes.
static OVERLAY_CW: AtomicU32 = AtomicU32::new(740);
static OVERLAY_CH: AtomicU32 = AtomicU32::new(62);
const OVERLAY_MARGIN: f64 = 16.0;

#[tauri::command]
fn set_overlay_enabled(enabled: bool) {
    OVERLAY_ENABLED.store(enabled, Ordering::Relaxed);
}

/// The overlay page reports the size of its card: the window follows it, and the corner the user
/// chose stays anchored (a bottom-right overlay grows to the left and up).
#[tauri::command]
async fn set_overlay_size(app: tauri::AppHandle, w: f64, h: f64) {
    let (w, h) = (w.clamp(120.0, 1400.0).ceil(), h.clamp(24.0, 400.0).ceil());
    OVERLAY_CW.store(w as u32, Ordering::Relaxed);
    OVERLAY_CH.store(h as u32, Ordering::Relaxed);
    if let Some(win) = app.get_webview_window("overlay") {
        let _ = win.set_size(tauri::LogicalSize::new(w + 2.0 * OVERLAY_PAD, h + 2.0 * OVERLAY_PAD));
        if !OVERLAY_EDIT.load(Ordering::Relaxed) {
            let _ = win.set_position(overlay_position(&app));
        }
    }
}

/// `true` when applying/restoring these would need a Windows administrator (UAC) prompt.
#[tauri::command]
fn tweaks_need_admin(ids: Vec<String>) -> bool {
    !tweaks::is_elevated() && tweaks::needs_admin_any(&ids)
}

#[tauri::command]
async fn bench_show(on: bool) {
    bench::trace(&format!("bench_show {on}"));
    bench::set_showing(on);
}

#[tauri::command]
async fn bench_begin() {
    bench::trace("bench_begin");
    bench::begin();
}

#[tauri::command]
async fn bench_end() -> bench::Summary {
    bench::trace("bench_end");
    bench::end()
}

#[tauri::command]
fn bench_compare(a: Vec<bench::Summary>, b: Vec<bench::Summary>) -> bench::Verdict {
    bench::compare(&a, &b)
}

#[tauri::command]
fn bench_history() -> Vec<bench::HistoryEntry> {
    bench::history(&resolve_base_dir())
}

#[tauri::command]
fn bench_history_add(entry: bench::HistoryEntry) {
    bench::history_add(&resolve_base_dir(), entry);
}

/// Benchmark baseline: stops/starts Boostora's own game management (in memory only).
#[tauri::command]
async fn set_daemon_paused(paused: bool) -> Result<(), String> {
    bench::trace(&format!("set_daemon_paused {paused} ->"));
    let r = match send_ipc_request(&IpcRequest::SetPaused { paused }) {
        Ok(IpcResponse::Error { message }) => Err(message),
        Ok(_) => Ok(()),
        Err(e) => Err(e.to_string()),
    };
    bench::trace(&format!("set_daemon_paused {paused} done {:?}", r.is_ok()));
    r
}

#[tauri::command]
fn get_fps() -> fps::Fps {
    fps::read()
}

#[tauri::command]
fn set_overlay_position(app: tauri::AppHandle, pos: String) {
    let v = match pos.as_str() {
        "tl" => 1,
        "tr" => 2,
        "bl" => 3,
        "br" => 4,
        "custom" => 5,
        _ => 0,
    };
    OVERLAY_POS.store(v, Ordering::Relaxed);
    // Apply right away instead of waiting for the watcher tick.
    if let Some(w) = app.get_webview_window("overlay") {
        let _ = w.set_position(overlay_position(&app));
    }
}

/// Small always-on-top windows (other overlays such as the CodeNext Launcher voice overlay) as
/// physical-pixel rects (left, top, right, bottom). Our own overlay and full-screen/wide windows
/// (taskbar, NVIDIA's full-screen layer) are ignored.
#[cfg(windows)]
fn small_topmost_windows() -> Vec<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowLongW, GetWindowRect, GetWindowTextW, IsWindowVisible, GWL_EXSTYLE,
        WS_EX_TOPMOST,
    };
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<(i32, i32, i32, i32)>);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        if (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32) & WS_EX_TOPMOST.0 == 0 {
            return BOOL(1);
        }
        let mut title = [0u16; 64];
        let n = GetWindowTextW(hwnd, &mut title) as usize;
        if String::from_utf16_lossy(&title[..n]).contains("Boostora") {
            return BOOL(1);
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_ok() {
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            if (120..=700).contains(&w) && (30..=700).contains(&h) {
                out.push((r.left, r.top, r.right, r.bottom));
            }
        }
        BOOL(1)
    }
    let mut v: Vec<(i32, i32, i32, i32)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

#[cfg(not(windows))]
fn small_topmost_windows() -> Vec<(i32, i32, i32, i32)> {
    Vec::new()
}

/// True while the user is dragging the overlay to a new spot (it becomes interactive).
static OVERLAY_EDIT: AtomicBool = AtomicBool::new(false);
/// Window position (physical pixels) chosen by dragging; saved in `overlay_position.json`.
static OVERLAY_CUSTOM: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);

fn overlay_pos_file() -> PathBuf {
    resolve_base_dir().join("overlay_position.json")
}

fn load_overlay_custom() {
    if let Ok(txt) = fs::read_to_string(overlay_pos_file()) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
            if let (Some(x), Some(y)) = (v["x"].as_i64(), v["y"].as_i64()) {
                *OVERLAY_CUSTOM.lock().unwrap() = Some((x as i32, y as i32));
            }
        }
    }
}

#[tauri::command]
fn get_overlay_edit() -> bool {
    OVERLAY_EDIT.load(Ordering::Relaxed)
}

/// Starts/stops "move overlay" mode. While editing, the overlay window is shown (even without a
/// game) and accepts the mouse so it can be dragged; on stop the position is saved.
#[tauri::command]
fn set_overlay_edit(app: tauri::AppHandle, editing: bool) {
    let win = app.get_webview_window("overlay");
    if editing {
        OVERLAY_EDIT.store(true, Ordering::Relaxed);
        if let Some(w) = &win {
            let _ = w.set_ignore_cursor_events(false);
            let _ = w.emit("overlay-edit", true);
        }
        return;
    }
    if let Some(w) = &win {
        if let Ok(p) = w.outer_position() {
            *OVERLAY_CUSTOM.lock().unwrap() = Some((p.x, p.y));
            let _ = fs::write(overlay_pos_file(), format!("{{\"x\":{},\"y\":{}}}", p.x, p.y));
        }
        let _ = w.set_ignore_cursor_events(true);
        let _ = w.emit("overlay-edit", false);
    }
    OVERLAY_POS.store(5, Ordering::Relaxed);
    OVERLAY_EDIT.store(false, Ordering::Relaxed);
    let _ = app.emit("overlay-pos-changed", "custom");
}

/// Where the overlay window goes: the dragged position if chosen (and still on a screen),
/// otherwise a corner from `overlay_origin`.
fn overlay_position(app: &tauri::AppHandle) -> tauri::Position {
    if OVERLAY_POS.load(Ordering::Relaxed) == 5 {
        if let Some((x, y)) = *OVERLAY_CUSTOM.lock().unwrap() {
            let (cx, cy) = (x + 130, y + 56);
            let on_screen = app.available_monitors().unwrap_or_default().iter().any(|m| {
                let (p, s) = (m.position(), m.size());
                cx >= p.x && cx < p.x + s.width as i32 && cy >= p.y && cy < p.y + s.height as i32
            });
            if on_screen {
                return tauri::Position::Physical(tauri::PhysicalPosition::new(x, y));
            }
        }
    }
    let (x, y) = overlay_origin(app);
    tauri::Position::Logical(tauri::LogicalPosition::new(x, y))
}

/// Logical (x, y) for the overlay card on the primary monitor.
fn overlay_origin(app: &tauri::AppHandle) -> (f64, f64) {
    let pos = match OVERLAY_POS.load(Ordering::Relaxed) {
        0 | 5 => 1,
        v => v,
    };
    let (mw, mh) = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| {
            let sf = m.scale_factor();
            (m.size().width as f64 / sf, m.size().height as f64 / sf)
        })
        .unwrap_or((1920.0, 1080.0));
    // Work in card coordinates (the visible card), then convert to the padded window position.
    let cw = OVERLAY_CW.load(Ordering::Relaxed) as f64;
    let ch = OVERLAY_CH.load(Ordering::Relaxed) as f64;
    let mut x = if pos == 2 || pos == 4 { mw - cw - OVERLAY_MARGIN } else { OVERLAY_MARGIN };
    // Bottom corners leave room for the taskbar, like the Launcher HUD (+48).
    let y = if pos == 3 || pos == 4 { mh - ch - OVERLAY_MARGIN - 48.0 } else { OVERLAY_MARGIN };

    // Sit beside any other overlay already there (same top edge, small gap) instead of on top of it.
    let sf = app.primary_monitor().ok().flatten().map(|m| m.scale_factor()).unwrap_or(1.0);
    let others = small_topmost_windows();
    let right_side = pos == 2 || pos == 4;
    for _ in 0..4 {
        let (l, t, r, b) = (x * sf, y * sf, (x + cw) * sf, (y + ch) * sf);
        let hit = others
            .iter()
            .find(|o| (o.0 as f64) < r && (o.2 as f64) > l && (o.1 as f64) < b && (o.3 as f64) > t);
        match hit {
            Some(o) if right_side => x = (o.0 as f64 / sf) - cw - 8.0,
            Some(o) => x = (o.2 as f64 / sf) + 8.0,
            None => break,
        }
        x = x.clamp(0.0, (mw - cw).max(0.0));
    }
    (x - OVERLAY_PAD, y - OVERLAY_PAD)
}

/// Shows the overlay only while a game is active (it is a separate click-through window that never touches the game, so anti-cheat games are included); closes it when the
/// game ends (the window only exists during the game, so it costs no memory otherwise).
fn spawn_overlay_watcher(app: tauri::AppHandle) {
    load_overlay_custom();
    std::thread::spawn(move || {
        let mut tick: u32 = 0;
        let mut want = false;
        let mut misses: u32 = 0;
        loop {
        std::thread::sleep(Duration::from_millis(250));
        // The daemon is polled every ~1.5 s; position is re-checked every 250 ms.
        if tick % 6 == 0 {
            let now_want = OVERLAY_ENABLED.load(Ordering::Relaxed)
                && matches!(
                    send_ipc_request(&IpcRequest::GetStatus),
                    Ok(IpcResponse::Status { data }) if data.active_session.is_some()
                );
            // A busy game can make one daemon poll fail: only hide the overlay after 3 misses in a row
            // (otherwise it blinks and, with it, the FPS window restarts).
            if now_want {
                misses = 0;
                want = true;
            } else {
                misses += 1;
                if misses >= 3 || !OVERLAY_ENABLED.load(Ordering::Relaxed) {
                    want = false;
                }
            }
        } else if !OVERLAY_ENABLED.load(Ordering::Relaxed) {
            want = false;
        }
        tick = tick.wrapping_add(1);
        let editing = OVERLAY_EDIT.load(Ordering::Relaxed);
        let show = want || bench::showing();
        fps::set_active(show || bench::active());
        match (show || editing, app.get_webview_window("overlay")) {
            (true, None) => {
                bench::trace("overlay: creating window");
                let (x, y) = (0.0, 0.0);
                if let Ok(w) = tauri::WebviewWindowBuilder::new(
                    &app,
                    "overlay",
                    tauri::WebviewUrl::App("overlay.html".into()),
                )
                .title("Boostora Overlay")
                .inner_size(OVERLAY_W, OVERLAY_H)
                .position(x, y)
                .decorations(false)
                .transparent(true)
                .shadow(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false)
                .focused(false)
                .build()
                {
                    let _ = w.set_position(overlay_position(&app));
                    let _ = w.set_ignore_cursor_events(!editing);
                }
            }
            (true, Some(w)) => {
                // Follow the setting / a stats overlay that was opened or closed mid-game.
                // While the user is dragging it, leave it alone.
                if !editing {
                    let _ = w.set_position(overlay_position(&app));
                }
            }
            (false, Some(w)) => {
                bench::trace("overlay: closing window");
                let _ = w.close();
            }
            _ => {}
        }
        }
    });
}

fn resolve_base_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("BOOSTORA_HOME") {
        return PathBuf::from(dir);
    }
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("profiles").exists() {
            return cwd;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if parent.join("profiles").exists() {
                return parent.to_path_buf();
            }
            if let Some(gp) = parent.parent().and_then(|p| p.parent()) {
                if gp.join("profiles").exists() {
                    return gp.to_path_buf();
                }
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

#[tauri::command]
fn get_status() -> Result<DaemonStatus, String> {
    if let Ok(IpcResponse::Status { data }) = send_ipc_request(&IpcRequest::GetStatus) {
        return Ok(data);
    }

    // Graceful standalone fallback when daemon is not running yet so the user still sees real CPU topology.
    let topo = detect_cpu_topology();
    let core_allocations = topo.build_allocation_view(0, 0);
    let has_pending_rollback = resolve_base_dir().join(STATE_BACKUP_FILE).exists();
    Ok(DaemonStatus {
        auto_detect: true,
        isolate_all: true,
        daemon_running: false,
        daemon_pid: 0,
        daemon_ram_kb: get_current_process_ram_kb(),
        uptime_secs: 0,
        active_session: None,
        has_pending_rollback,
        ai_sidecar_running: false,
        topology: topo,
        core_allocations,
    })
}

#[tauri::command]
fn get_logs(limit: Option<usize>) -> Result<Vec<TransparencyLogEntry>, String> {
    if let Ok(IpcResponse::Logs { entries }) = send_ipc_request(&IpcRequest::GetLogs { limit }) {
        return Ok(entries);
    }
    Ok(vec![TransparencyLogEntry {
        id: 1,
        timestamp: Utc::now(),
        level: LogLevel::Warn,
        message: "boostora-daemon is not running. Start `boostora-daemon.exe` for live monitoring and automatic core isolation.".into(),
    }])
}

#[tauri::command]
fn list_profiles() -> Result<Vec<GameProfile>, String> {
    if let Ok(IpcResponse::Profiles { profiles }) = send_ipc_request(&IpcRequest::ListProfiles) {
        return Ok(profiles);
    }
    let repo = ProfileRepository::new(resolve_base_dir().join("profiles"));
    repo.load_all().map_err(|e| e.to_string())
}

#[tauri::command]
fn save_profile(profile: GameProfile) -> Result<String, String> {
    if let Ok(IpcResponse::ProfileSaved { profile_id }) =
        send_ipc_request(&IpcRequest::SaveProfile {
            profile: profile.clone(),
        })
    {
        return Ok(profile_id);
    }
    let repo = ProfileRepository::new(resolve_base_dir().join("profiles"));
    repo.save(&profile).map_err(|e| e.to_string())?;
    Ok(profile.meta.id)
}

#[tauri::command]
fn toggle_profile(profile_id: String, enabled: bool) -> Result<String, String> {
    if let Ok(IpcResponse::ProfileSaved { profile_id }) =
        send_ipc_request(&IpcRequest::ToggleProfile {
            profile_id: profile_id.clone(),
            enabled,
        })
    {
        return Ok(profile_id);
    }
    let repo = ProfileRepository::new(resolve_base_dir().join("profiles"));
    let mut profiles = repo.load_all().map_err(|e| e.to_string())?;
    let target = profiles
        .iter_mut()
        .find(|p| p.meta.id == profile_id)
        .ok_or_else(|| format!("Profile '{profile_id}' not found"))?;
    target.meta.enabled = enabled;
    repo.save(target).map_err(|e| e.to_string())?;
    Ok(profile_id)
}

#[tauri::command]
fn restore_defaults() -> Result<String, String> {
    match send_ipc_request(&IpcRequest::RestoreDefaults) {
        Ok(IpcResponse::Restored { message, .. }) => Ok(message),
        Ok(IpcResponse::Error { message }) => Err(message),
        _ => Err("Could not reach boostora-daemon to run the rollback.".into()),
    }
}

#[tauri::command]
fn set_auto_detect(enabled: bool) -> Result<String, String> {
    match send_ipc_request(&IpcRequest::SetAutoDetect { enabled }) {
        Ok(IpcResponse::Restored { message, .. }) => Ok(message),
        Ok(IpcResponse::Error { message }) => Err(message),
        _ => Err("Could not reach boostora-daemon.".into()),
    }
}

#[tauri::command]
fn set_isolate_all(enabled: bool) -> Result<String, String> {
    match send_ipc_request(&IpcRequest::SetIsolateAll { enabled }) {
        Ok(IpcResponse::Restored { message, .. }) => Ok(message),
        Ok(IpcResponse::Error { message }) => Err(message),
        _ => Err("Could not reach boostora-daemon.".into()),
    }
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<(), String> {
    background::set_autostart(enabled)
}

#[tauri::command]
async fn scan_games_now() -> Vec<String> {
    tauri::async_runtime::spawn_blocking(game_scan::sync_profiles).await.unwrap_or_default()
}

#[tauri::command]
fn splash_should_play() -> bool {
    !SPLASH_PLAYED.swap(true, Ordering::Relaxed)
}

#[tauri::command]
async fn reset_hotkey(app: tauri::AppHandle) -> Result<String, String> {
    let d = background::DEFAULT_HOTKEY;
    set_hotkey(app, d >> 16, d & 0xFFFF).await
}

#[tauri::command]
fn set_close_to_tray(enabled: bool) {
    CLOSE_TO_TRAY.store(enabled, Ordering::Relaxed);
}

#[tauri::command]
fn app_info() -> serde_json::Value {
    serde_json::json!({
        "version": updater::current_version(),
        "dataDir": resolve_base_dir().to_string_lossy(),
    })
}

#[tauri::command]
fn open_data_dir() {
    let _ = std::process::Command::new("explorer.exe").arg(resolve_base_dir()).spawn();
}

#[tauri::command]
fn get_autostart() -> bool {
    background::autostart_enabled()
}

#[tauri::command]
fn get_hotkey() -> serde_json::Value {
    serde_json::json!({ "label": background::hotkey_label(), "default": background::hotkey_label_of(background::DEFAULT_HOTKEY) })
}

#[tauri::command]
async fn set_hotkey(app: tauri::AppHandle, mods: u32, vk: u32) -> Result<String, String> {
    let label = tauri::async_runtime::spawn_blocking(move || background::set_hotkey(mods, vk))
        .await
        .map_err(|e| e.to_string())??;
    let _ = app.emit("hotkey-changed", label.clone());
    Ok(label)
}

/// "Clean now": frees RAM from background apps without touching the running game.
#[tauri::command]
fn clean_now(app: tauri::AppHandle) -> String {
    background::run_cleanup(&app)
}

#[tauri::command]
fn get_last_session() -> Result<Option<SessionSummary>, String> {
    if let Ok(IpcResponse::LastSession { session }) =
        send_ipc_request(&IpcRequest::GetLastSession)
    {
        return Ok(session);
    }
    let path = resolve_base_dir().join(LAST_SESSION_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let session: SessionSummary = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    Ok(Some(session))
}

/// Refuses AI work while a game is running (zero-overhead rule).
fn block_if_gaming() -> Result<(), String> {
    if let Ok(IpcResponse::Status { data }) = send_ipc_request(&IpcRequest::GetStatus) {
        if let Some(sess) = data.active_session {
            return Err(format!(
                "AI diagnostics are blocked while {} is running (zero-overhead rule).",
                sess.game_name
            ));
        }
    }
    Ok(())
}

/// Rewrites the report summary with a local Ollama model, if one is chosen and answers.
/// On any failure the offline heuristic report is returned unchanged (never an error).
fn enrich_with_ollama(mut report: AiDiagnosticReport, model: Option<String>, lang: Option<String>) -> AiDiagnosticReport {
    use boostora_ai::ollama;
    let Some(model) = model.filter(|m| !m.trim().is_empty()) else {
        return report;
    };
    if !ollama::is_running() && ollama::start_server().is_err() {
        report.engine_mode = format!("{} (Ollama unavailable — offline engine)", report.engine_mode);
        return report;
    }
    let (system, user) = ollama::build_prompt(&report, lang.as_deref().unwrap_or("en"));
    match ollama::generate(&model, &system, &user) {
        Ok(text) if !text.is_empty() => {
            report.engine_mode = format!("Ollama · {model} (local)");
            report.summary = text;
        }
        Ok(_) => {}
        Err(e) => {
            report.engine_mode = format!("{} (Ollama error: {e})", report.engine_mode);
        }
    }
    report
}

#[tauri::command]
async fn analyze_config(
    profile_id: String,
    config_text: Option<String>,
    config_path: Option<String>,
    model: Option<String>,
    lang: Option<String>,
) -> Result<AiDiagnosticReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        block_if_gaming()?;

        let profiles = list_profiles()?;
        let profile = profiles
            .into_iter()
            .find(|p| p.meta.id == profile_id)
            .ok_or_else(|| format!("Profile '{profile_id}' not found"))?;

        let content = if let Some(text) = config_text.filter(|t| !t.trim().is_empty()) {
            text
        } else if let Some(path) = config_path.filter(|p| !p.trim().is_empty()) {
            let expanded = expand_env_path(&path);
            fs::read_to_string(&expanded)
                .map_err(|e| format!("Could not read '{}': {e}", expanded))?
        } else {
            return Err("Provide the path of a .cfg/.ini/.xml file or paste its contents.".into());
        };

        let report = analyze_config_content(&profile, &content, "Boostora AI Offline (Heuristic)");
        Ok(enrich_with_ollama(report, model, lang))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn analyze_last_session(
    model: Option<String>,
    lang: Option<String>,
) -> Result<AiDiagnosticReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        block_if_gaming()?;
        let session = get_last_session()?
            .ok_or_else(|| "No previous session recorded in last_session.json.".to_string())?;
        let report = analyze_session(&session, "Boostora AI Offline (Post-Session Telemetry)");
        Ok(enrich_with_ollama(report, model, lang))
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---- Ollama model manager -------------------------------------------------

#[derive(serde::Serialize)]
struct AiStatus {
    #[serde(flatten)]
    ollama: boostora_ai::ollama::OllamaStatus,
    ram_total_mb: u64,
    default_model: &'static str,
}

#[tauri::command]
async fn ai_status() -> Result<AiStatus, String> {
    tauri::async_runtime::spawn_blocking(|| AiStatus {
        ollama: boostora_ai::ollama::status(),
        ram_total_mb: power_tools::get_system_telemetry().ram_total_mb,
        default_model: boostora_ai::ollama::DEFAULT_MODEL,
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn ai_start_server() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(boostora_ai::ollama::start_server)
        .await
        .map_err(|e| e.to_string())?
}

/// Downloads a model; progress is sent to the UI as `ai-pull` events.
#[tauri::command]
async fn ai_pull_model(app: tauri::AppHandle, model: String) -> Result<(), String> {
    let m = model.trim().to_string();
    if m.is_empty() || m.len() > 80 || !m.chars().all(|c| c.is_ascii_alphanumeric() || ":._-/".contains(c)) {
        return Err("Invalid model name.".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        boostora_ai::ollama::start_server()?;
        boostora_ai::ollama::pull(&m, |p| {
            let _ = app.emit("ai-pull", p);
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn ai_delete_model(model: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || boostora_ai::ollama::delete_model(&model))
        .await
        .map_err(|e| e.to_string())?
}

/// Opens the official Ollama download page in the default browser.
#[tauri::command]
fn ai_open_ollama_download() {
    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/C", "start", "", "https://ollama.com/download/windows"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let _ = cmd.spawn();
}

#[tauri::command]
async fn scan_upscalers(path: Option<String>) -> Result<upscalers::UpscalerReport, String> {
    // Leitura de ficheiros: corre fora da thread da interface.
    tauri::async_runtime::spawn_blocking(move || upscalers::scan(path.as_deref()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn wrapper_inspect(exe_path: String) -> Result<wrappers::InspectReport, String> {
    tauri::async_runtime::spawn_blocking(move || wrappers::inspect(&exe_path)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn wrapper_install(kind: wrappers::Kind, exe_path: String) -> Result<String, String> {
    // Descarrega (1ª vez), verifica e copia ficheiros: nunca na thread da interface.
    tauri::async_runtime::spawn_blocking(move || wrappers::install(kind, &exe_path)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn wrapper_uninstall(kind: wrappers::Kind, exe_path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || wrappers::uninstall(kind, &exe_path)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn wrapper_open_config(exe_path: String) -> Result<(), String> {
    wrappers::open_dgvoodoo_config(&exe_path)
}

#[tauri::command]
fn get_hw_stats() -> hw_stats::HwStats {
    hw_stats::get_hw_stats()
}
#[tauri::command]
fn get_system_telemetry() -> power_tools::SystemTelemetry {
    power_tools::get_system_telemetry()
}

#[tauri::command]
fn list_live_processes(limit: Option<usize>) -> Vec<power_tools::LiveProcessRow> {
    power_tools::list_live_processes(limit.unwrap_or(80))
}

#[tauri::command]
fn trim_background_ram() -> power_tools::RamTrimResult {
    power_tools::trim_background_ram()
}

#[tauri::command]
fn apply_manual_process_tweak(
    pid: u32,
    affinity_mask: Option<usize>,
    priority: Option<String>,
) -> Result<String, String> {
    power_tools::apply_manual_process_tweak(pid, affinity_mask, priority)
}

#[tauri::command]
fn set_manual_timer(ms: Option<f64>) -> Result<String, String> {
    power_tools::set_manual_timer(ms)
}

#[tauri::command]
fn set_power_plan(preset: String) -> Result<String, String> {
    power_tools::set_power_plan(&preset)
}

#[tauri::command]
fn get_profile_raw_toml(profile_id: String) -> Result<String, String> {
    let profiles = list_profiles()?;
    let target = profiles
        .into_iter()
        .find(|p| p.meta.id == profile_id)
        .ok_or_else(|| format!("Profile '{profile_id}' not found"))?;
    target.to_toml_string().map_err(|e| e.to_string())
}

#[tauri::command]
fn save_profile_raw_toml(toml_content: String) -> Result<String, String> {
    let profile = GameProfile::from_toml_str(&toml_content).map_err(|e| e.to_string())?;
    save_profile(profile)
}

#[tauri::command]
fn export_settings(ui: serde_json::Value) -> Result<String, String> {
    let profiles = list_profiles()?;
    settings_io::build(&profiles, ui)
}

/// Checks a settings file and saves the profiles that pass. Returns what was kept, what was refused and the UI part.
#[tauri::command]
fn import_settings(text: String) -> Result<serde_json::Value, String> {
    let parsed = settings_io::parse(&text)?;
    let mut saved = Vec::new();
    let mut rejected = parsed.rejected;
    for p in parsed.profiles {
        let name = p.meta.name.clone();
        match save_profile(p) {
            Ok(_) => saved.push(name),
            Err(e) => rejected.push(settings_io::Rejected { what: name, reason: e }),
        }
    }
    Ok(serde_json::json!({ "saved": saved, "rejected": rejected, "ui": parsed.ui }))
}

#[tauri::command]
fn window_action(window: tauri::Window, action: String) -> Result<(), String> {
    match action.as_str() {
        "minimize" => window.minimize().map_err(|e| e.to_string()),
        "maximize" => {
            if window.is_maximized().unwrap_or(false) {
                window.unmaximize().map_err(|e| e.to_string())
            } else {
                window.maximize().map_err(|e| e.to_string())
            }
        }
        "close" => window.close().map_err(|e| e.to_string()),
        _ => Ok(()),
    }
}

fn expand_env_path(raw: &str) -> String {
    let mut out = raw.to_string();
    if let Ok(profile_dir) = std::env::var("USERPROFILE") {
        out = out.replace("%USERPROFILE%", &profile_dir);
    }
    out
}

/// Starts boostora-daemon.exe (hidden, next to this exe) if it is not already answering on the pipe.
fn ensure_daemon_running() {
    if matches!(send_ipc_request(&IpcRequest::Ping), Ok(IpcResponse::Pong { .. })) {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let daemon = dir.join("boostora-daemon.exe");
                if daemon.exists() {
                    let _ = std::process::Command::new(daemon)
                        .current_dir(resolve_base_dir())
                        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                        .spawn();
                }
            }
        }
    }
}

// Async + spawn_blocking: ler o estado de todos os tweaks consulta o Windows e não pode bloquear a janela.
#[tauri::command]
async fn list_tweaks() -> Result<Vec<tweaks::TweakInfo>, String> {
    tauri::async_runtime::spawn_blocking(|| tweaks::list(&resolve_base_dir())).await.map_err(|e| e.to_string())
}

/// Estado só dos tweaks pedidos (depois de aplicar/reverter).
#[tauri::command]
async fn list_tweaks_some(ids: Vec<String>) -> Result<Vec<tweaks::TweakInfo>, String> {
    tauri::async_runtime::spawn_blocking(move || tweaks::list_some(&resolve_base_dir(), &ids)).await.map_err(|e| e.to_string())
}

/// Tempo de ligação a servidores públicos (média, mínimo, jitter, perdas).
#[tauri::command]
async fn net_probe() -> Vec<latency::ProbeResult> {
    tauri::async_runtime::spawn_blocking(latency::net_probe).await.unwrap_or_default()
}

/// Closes launchers/browsers that keep their cache locked. Returns the ones that would not close.
#[tauri::command]
async fn close_programs(images: Vec<String>) -> Vec<String> {
    tauri::async_runtime::spawn_blocking(move || cleaner::close_programs(&images)).await.unwrap_or_default()
}

#[tauri::command]
async fn timer_benchmark(restore_ms: Option<f64>) -> Result<latency::TimerReport, String> {
    tauri::async_runtime::spawn_blocking(move || latency::timer_benchmark(restore_ms))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn dns_benchmark() -> Vec<dns::DnsResult> {
    tauri::async_runtime::spawn_blocking(dns::benchmark).await.unwrap_or_default()
}

#[tauri::command]
async fn dns_status() -> Result<serde_json::Value, String> {
    let base = resolve_base_dir();
    tauri::async_runtime::spawn_blocking(move || {
        let a = dns::adapters()?;
        Ok(serde_json::json!({ "adapters": a, "changed_by_boostora": dns::has_backup(&base) }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn scan_junk() -> Vec<cleaner::JunkItem> {
    tauri::async_runtime::spawn_blocking(cleaner::scan).await.unwrap_or_default()
}

#[tauri::command]
fn get_autoclean() -> cleaner::AutoClean {
    cleaner::load_auto(&resolve_base_dir())
}

#[tauri::command]
fn set_autoclean(cfg: cleaner::AutoClean) -> Result<(), String> {
    cleaner::save_auto(&resolve_base_dir(), &cfg)
}

#[tauri::command]
async fn list_bloat() -> Result<Vec<debloat::BloatItem>, String> {
    tauri::async_runtime::spawn_blocking(debloat::list).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn remove_bloat(names: Vec<String>) -> Vec<debloat::RemoveResult> {
    tauri::async_runtime::spawn_blocking(move || debloat::remove(&names)).await.unwrap_or_default()
}

#[tauri::command]
fn list_tuner_apps() -> Vec<tweaks::TunerInfo> {
    tweaks::tuner_list(&resolve_base_dir())
}

#[tauri::command]
async fn nvidia_status() -> nvidia::Status {
    let b = resolve_base_dir();
    tauri::async_runtime::spawn_blocking(move || nvidia::status(&b)).await.unwrap()
}

#[tauri::command]
async fn nvidia_apply() -> Result<nvidia::Status, String> {
    let b = resolve_base_dir();
    tauri::async_runtime::spawn_blocking(move || nvidia::apply(&b)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn nvidia_revert() -> Result<nvidia::Status, String> {
    let b = resolve_base_dir();
    tauri::async_runtime::spawn_blocking(move || nvidia::revert(&b)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn powerplan_status() -> powerplan::Status {
    powerplan::status(&resolve_base_dir())
}

#[tauri::command]
async fn powerplan_create() -> Result<powerplan::Status, String> {
    let b = resolve_base_dir();
    tauri::async_runtime::spawn_blocking(move || powerplan::create(&b)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn powerplan_remove() -> Result<powerplan::Status, String> {
    let b = resolve_base_dir();
    tauri::async_runtime::spawn_blocking(move || powerplan::remove(&b)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn obs_scan() -> obs::Report {
    let b = resolve_base_dir();
    tauri::async_runtime::spawn_blocking(move || obs::scan(&b)).await.unwrap()
}

#[tauri::command]
async fn obs_apply(profile: String) -> Result<obs::Report, String> {
    let b = resolve_base_dir();
    tauri::async_runtime::spawn_blocking(move || obs::apply(&b, &profile)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn obs_revert(profile: String) -> Result<obs::Report, String> {
    let b = resolve_base_dir();
    tauri::async_runtime::spawn_blocking(move || obs::revert(&b, &profile)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn get_bottleneck() -> Option<bottleneck::Report> {
    bottleneck::load(&resolve_base_dir())
}

#[tauri::command]
fn pc_scan() -> tweaks::Hw {
    tweaks::hw().clone()
}

#[tauri::command]
fn tweaks_is_admin() -> bool {
    tweaks::is_elevated()
}

/// `action` = "apply" | "revert". Bloqueia no UAC, por isso corre fora da thread principal.
#[tauri::command]
async fn run_tweaks(action: String, ids: Vec<String>) -> Result<Vec<tweaks::TweakResult>, String> {
    tauri::async_runtime::spawn_blocking(move || tweaks::run(&resolve_base_dir(), &action, &ids))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn list_startup_items() -> Vec<tweaks::StartupItem> {
    tweaks::list_startup()
}

#[tauri::command]
fn set_startup_item(name: String, hive: String, enabled: bool) -> Result<String, String> {
    tweaks::set_startup(&name, &hive, enabled)
}

fn main() {
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().map(String::as_str) == Some("--tweak") {
            std::process::exit(tweaks::helper_main(&args));
        }
    }
    tauri::Builder::default()
        // A second launch (shortcut, autostart) just brings the running instance to the front.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            background::show_main(app);
        }))
        .setup(|app| {
            ensure_daemon_running();
            spawn_overlay_watcher(app.handle().clone());
            let _ = background::setup_tray(app);
            background::spawn_hotkey(app.handle().clone());
            game_scan::spawn(app.handle().clone());
            background::spawn_autoclean(app.handle().clone(), resolve_base_dir());
            bottleneck::spawn(app.handle().clone(), resolve_base_dir());
            if !std::env::args().any(|a| a == "--background") {
                background::show_main(app.handle());
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            get_logs,
            list_profiles,
            save_profile,
            toggle_profile,
            restore_defaults,
            get_last_session,
            set_auto_detect,
            set_isolate_all,
            set_autostart,
            get_autostart,
            set_close_to_tray,
            splash_should_play,
            scan_games_now,
            app_info,
            open_data_dir,
            updater::update_check,
            updater::update_install,
            get_hotkey,
            set_hotkey,
            reset_hotkey,
            clean_now,
            set_overlay_enabled,
            set_overlay_position,
            set_overlay_edit,
            get_overlay_edit,
            analyze_config,
            analyze_last_session,
            ai_status,
            ai_start_server,
            ai_pull_model,
            ai_delete_model,
            ai_open_ollama_download,
            get_system_telemetry,
            get_hw_stats,
            list_tweaks,
            list_tweaks_some,
            pc_scan,
            get_bottleneck,
            nvidia_status,
            nvidia_apply,
            nvidia_revert,
            get_fps,
            bench_show,
            bench_begin,
            bench_end,
            bench_compare,
            bench_history,
            bench_history_add,
            export_settings,
            import_settings,
            set_daemon_paused,
            tweaks_need_admin,
            set_overlay_size,
            powerplan_status,
            powerplan_create,
            powerplan_remove,
            obs_scan,
            obs_apply,
            obs_revert,
            list_bloat,
            remove_bloat,
            list_tuner_apps,
            scan_junk,
            get_autoclean,
            set_autoclean,
            dns_benchmark,
            dns_status,
            timer_benchmark,
            net_probe,
            close_programs,
            tweaks_is_admin,
            run_tweaks,
            list_startup_items,
            set_startup_item,
            scan_upscalers,
            wrapper_inspect,
            wrapper_install,
            wrapper_uninstall,
            wrapper_open_config,
            list_live_processes,
            trim_background_ram,
            apply_manual_process_tweak,
            set_manual_timer,
            set_power_plan,
            get_profile_raw_toml,
            save_profile_raw_toml,
            window_action,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Boostora Tauri application")
        .run(|_app, event| {
            // Closing the window (window destroyed) keeps Boostora alive in the tray
            // (overlay + hotkey); only an explicit exit (tray "Quit", updater) ends it.
            if let tauri::RunEvent::ExitRequested { code, api, .. } = event {
                if code.is_none() && CLOSE_TO_TRAY.load(Ordering::Relaxed) {
                    api.prevent_exit();
                }
            }
        });
}
