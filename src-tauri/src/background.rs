//! Segundo plano: ícone na bandeja, atalho global de limpeza e arranque com o Windows.
//! O daemon já corre sozinho; isto mantém a UI (overlay + atalho) sempre ativa sem janela aberta.

use crate::ipc_client::send_ipc_request;
use boostora_common::ipc::{IpcRequest, IpcResponse};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

/// Global hotkey that cleans RAM in the middle of a game (never touches the game process).
/// A hotkey is packed as `modifiers << 16 | virtual key`; modifiers: Alt=1, Ctrl=2, Shift=4, Win=8.
pub const fn pack(mods: u32, vk: u32) -> u32 {
    (mods << 16) | vk
}

pub const DEFAULT_HOTKEY: u32 = pack(1 | 2 | 4, 0x78); // Ctrl+Alt+Shift+F9

/// Old versions saved an index into this list instead of the packed code.
const LEGACY: [u32; 4] = [pack(1 | 2 | 4, 0x78), pack(1 | 2, 0x79), pack(1 | 2 | 4, 0x43), pack(1 | 2, 0x23)];

static HOTKEY_CODE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(DEFAULT_HOTKEY);
static HOTKEY_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HOTKEY_THREAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn hotkey_file() -> std::path::PathBuf {
    crate::resolve_base_dir().join("hotkey.json")
}

pub fn hotkey_code() -> u32 {
    HOTKEY_CODE.load(std::sync::atomic::Ordering::Relaxed)
}

fn vk_name(vk: u32) -> Option<String> {
    Some(match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x20 => "Space".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0xC0 => "`".into(),
        0xBD => "-".into(),
        0xBB => "=".into(),
        _ => return None,
    })
}

pub fn hotkey_label_of(code: u32) -> String {
    let (m, vk) = (code >> 16, code & 0xFFFF);
    let mut parts: Vec<String> = Vec::new();
    if m & 2 != 0 { parts.push("Ctrl".into()); }
    if m & 1 != 0 { parts.push("Alt".into()); }
    if m & 4 != 0 { parts.push("Shift".into()); }
    if m & 8 != 0 { parts.push("Win".into()); }
    parts.push(vk_name(vk).unwrap_or_else(|| format!("0x{vk:X}")));
    parts.join("+")
}

pub fn hotkey_label() -> String {
    hotkey_label_of(hotkey_code())
}

/// Any supported key works, with or without modifiers (the user's choice); only Alt+F4 is refused.
pub fn validate_hotkey(mods: u32, vk: u32) -> Result<(), String> {
    if mods & !0xF != 0 || vk_name(vk).is_none() {
        return Err("unsupported key".into());
    }
    if mods == 1 && vk == 0x73 {
        return Err("Alt+F4 closes windows".into());
    }
    Ok(())
}

#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// Shows the main window. It is destroyed when closed (frees the whole WebView, ~300 MB),
/// so it is rebuilt here on demand; the tray, hotkey and overlay keep running without it.
pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    let _ = tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::App("index.html".into()))
        .title("Boostora — Game Booster")
        .inner_size(1240.0, 800.0)
        .min_inner_size(960.0, 640.0)
        .resizable(true)
        .center()
        .decorations(false)
        .focused(true)
        .build();
}

pub fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Boostora", true, None::<&str>)?;
    let clean = MenuItem::with_id(
        app,
        "clean",
        "Clean now",
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Quit Boostora", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &clean, &quit])?;

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("Boostora — running in the background")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, ev| match ev.id.as_ref() {
            "open" => show_main(app),
            "clean" => {
                let a = app.clone();
                std::thread::spawn(move || {
                    run_cleanup(&a);
                });
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// Limpa a RAM de tudo menos do jogo ativo e dos serviços de anti-cheat; avisa a UI e o overlay.
pub fn run_cleanup(app: &AppHandle) -> String {
    let game_pid = match send_ipc_request(&IpcRequest::GetStatus) {
        Ok(IpcResponse::Status { data }) => data.active_session.map(|s| s.pid),
        _ => None,
    };
    let r = crate::power_tools::trim_background_ram_except(game_pid);
    let msg = format!(
        "Cleaned: {} MB freed from {} background apps",
        r.freed_mb, r.processes_trimmed
    );
    let _ = app.emit("clean-done", msg.clone());
    msg
}

/// Limpeza automática: de minuto a minuto vê se é altura e nunca corre com um jogo ativo.
pub fn spawn_autoclean(app: AppHandle, base: std::path::PathBuf) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
        let gaming = matches!(
            send_ipc_request(&IpcRequest::GetStatus),
            Ok(IpcResponse::Status { data }) if data.active_session.is_some()
        );
        if let Some(msg) = crate::cleaner::run_auto_if_due(&base, gaming) {
            let _ = app.emit("clean-done", msg);
        }
    });
}

/// Registers the global hotkey (RegisterHotKey: no hooks, no injection) on its own thread.
/// Changing it posts a message to that thread, which unregisters the old one and registers the new one.
#[cfg(windows)]
pub fn spawn_hotkey(app: AppHandle) {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_APP, WM_HOTKEY};
    let saved = std::fs::read_to_string(hotkey_file())
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
        .map(|n| if (n as usize) < LEGACY.len() { LEGACY[n as usize] } else { n })
        .filter(|c| validate_hotkey(c >> 16, c & 0xFFFF).is_ok())
        .unwrap_or(DEFAULT_HOTKEY);
    HOTKEY_CODE.store(saved, Relaxed);
    std::thread::spawn(move || unsafe {
        HOTKEY_THREAD.store(GetCurrentThreadId(), Relaxed);
        let register = |code: u32| {
            RegisterHotKey(None, 1, HOT_KEY_MODIFIERS(code >> 16) | MOD_NOREPEAT, code & 0xFFFF).is_ok()
        };
        HOTKEY_OK.store(register(saved), Relaxed);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY {
                let a = app.clone();
                std::thread::spawn(move || {
                    run_cleanup(&a);
                });
            } else if msg.message == WM_APP {
                let code = msg.wParam.0 as u32;
                let _ = UnregisterHotKey(None, 1);
                let ok = register(code);
                if !ok {
                    // Used by another app: go back to the previous one.
                    let _ = register(hotkey_code());
                }
                HOTKEY_OK.store(ok, Relaxed);
            }
        }
    });
}

/// Changes the hotkey. Errors if the combination is not allowed or another app already uses it.
#[cfg(windows)]
pub fn set_hotkey(mods: u32, vk: u32) -> Result<String, String> {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
    validate_hotkey(mods, vk)?;
    let code = pack(mods, vk);
    let tid = HOTKEY_THREAD.load(Relaxed);
    if tid == 0 {
        return Err("hotkey service is not running".into());
    }
    HOTKEY_OK.store(false, Relaxed);
    unsafe {
        PostThreadMessageW(tid, WM_APP, windows::Win32::Foundation::WPARAM(code as usize), windows::Win32::Foundation::LPARAM(0))
            .map_err(|e| e.to_string())?;
    }
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if HOTKEY_OK.load(Relaxed) {
            HOTKEY_CODE.store(code, Relaxed);
            let _ = std::fs::write(hotkey_file(), code.to_string());
            return Ok(hotkey_label_of(code));
        }
    }
    Err(format!("{} is already used by another app", hotkey_label_of(code)))
}

#[cfg(not(windows))]
pub fn spawn_hotkey(_app: AppHandle) {}

#[cfg(windows)]
fn reg_command() -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new("reg");
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}

/// Arranca com o Windows, escondido na bandeja (`--background`).
#[cfg(windows)]
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let status = if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        reg_command()
            .args(["add", RUN_KEY, "/v", "Boostora", "/t", "REG_SZ", "/d"])
            .arg(format!("\"{}\" --background", exe.display()))
            .arg("/f")
            .status()
    } else {
        reg_command()
            .args(["delete", RUN_KEY, "/v", "Boostora", "/f"])
            .status()
    };
    match status {
        Ok(s) if s.success() || !enabled => Ok(()),
        Ok(_) => Err("Could not write the startup entry.".into()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(windows)]
pub fn autostart_enabled() -> bool {
    reg_command()
        .args(["query", RUN_KEY, "/v", "Boostora"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn set_autostart(_enabled: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
pub fn autostart_enabled() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(hotkey_label_of(DEFAULT_HOTKEY), "Ctrl+Alt+Shift+F9");
        assert_eq!(hotkey_label_of(pack(2 | 1, 0x23)), "Ctrl+Alt+End");
        assert_eq!(hotkey_label_of(pack(2 | 4, 0x4B)), "Ctrl+Shift+K");
        assert_eq!(hotkey_label_of(pack(8 | 2, 0x31)), "Ctrl+Win+1");
    }

    #[test]
    fn validation_allows_one_key_or_more() {
        assert!(validate_hotkey(2 | 1, 0x4B).is_ok()); // Ctrl+Alt+K
        assert!(validate_hotkey(0, 0x7A).is_ok()); // F11 alone
        assert!(validate_hotkey(0, 0x41).is_ok()); // A alone
        assert!(validate_hotkey(2, 0x43).is_ok()); // Ctrl+C
        assert_eq!(hotkey_label_of(pack(0, 0x7A)), "F11");
        assert!(validate_hotkey(1, 0x73).is_err()); // Alt+F4
        assert!(validate_hotkey(2 | 1, 0xFF).is_err()); // unknown key
        assert!(validate_hotkey(0x20, 0x41).is_err()); // bogus modifier bits
    }

    #[test]
    fn legacy_presets_are_valid() {
        for c in LEGACY {
            assert!(validate_hotkey(c >> 16, c & 0xFFFF).is_ok());
        }
    }
}
