//! Segundo plano: ícone na bandeja, atalho global de limpeza e arranque com o Windows.
//! O daemon já corre sozinho; isto mantém a UI (overlay + atalho) sempre ativa sem janela aberta.

use crate::ipc_client::send_ipc_request;
use boostora_common::ipc::{IpcRequest, IpcResponse};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

/// Atalhos globais possíveis para limpar a RAM a meio do jogo (não tocam no processo do jogo).
/// (rótulo, modificadores MOD_ALT=1 MOD_CONTROL=2 MOD_SHIFT=4, tecla virtual)
pub const HOTKEYS: [(&str, u32, u32); 4] = [
    ("Ctrl+Alt+Shift+F9", 1 | 2 | 4, 0x78),
    ("Ctrl+Alt+F10", 1 | 2, 0x79),
    ("Ctrl+Alt+Shift+C", 1 | 2 | 4, 0x43),
    ("Ctrl+Alt+End", 1 | 2, 0x23),
];

static HOTKEY_IDX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HOTKEY_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HOTKEY_THREAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn hotkey_file() -> std::path::PathBuf {
    crate::resolve_base_dir().join("hotkey.json")
}

pub fn hotkey_index() -> usize {
    HOTKEY_IDX.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn hotkey_label() -> String {
    HOTKEYS[hotkey_index().min(HOTKEYS.len() - 1)].0.to_string()
}

pub fn hotkey_options() -> Vec<&'static str> {
    HOTKEYS.iter().map(|h| h.0).collect()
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

/// Regista o atalho global (RegisterHotKey, sem hooks nem injeção) numa thread própria.
/// Trocar de atalho envia uma mensagem à thread, que desregista o antigo e regista o novo.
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
        .and_then(|t| t.trim().parse::<usize>().ok())
        .filter(|i| *i < HOTKEYS.len())
        .unwrap_or(0);
    HOTKEY_IDX.store(saved, Relaxed);
    std::thread::spawn(move || unsafe {
        HOTKEY_THREAD.store(GetCurrentThreadId(), Relaxed);
        let register = |idx: usize| {
            let (_, m, vk) = HOTKEYS[idx];
            RegisterHotKey(None, 1, HOT_KEY_MODIFIERS(m) | MOD_NOREPEAT, vk).is_ok()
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
                let idx = msg.wParam.0.min(HOTKEYS.len() - 1);
                let _ = UnregisterHotKey(None, 1);
                let ok = register(idx);
                if !ok {
                    // Atalho ocupado por outra app: volta ao anterior.
                    let _ = register(hotkey_index());
                }
                HOTKEY_OK.store(ok, Relaxed);
            }
        }
    });
}

/// Troca o atalho. Devolve erro se outra aplicação já o usa.
#[cfg(windows)]
pub fn set_hotkey(index: usize) -> Result<String, String> {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
    if index >= HOTKEYS.len() {
        return Err("invalid hotkey".into());
    }
    let tid = HOTKEY_THREAD.load(Relaxed);
    if tid == 0 {
        return Err("hotkey service is not running".into());
    }
    HOTKEY_OK.store(false, Relaxed);
    unsafe {
        PostThreadMessageW(tid, WM_APP, windows::Win32::Foundation::WPARAM(index), windows::Win32::Foundation::LPARAM(0))
            .map_err(|e| e.to_string())?;
    }
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if HOTKEY_OK.load(Relaxed) {
            HOTKEY_IDX.store(index, Relaxed);
            let _ = std::fs::write(hotkey_file(), index.to_string());
            return Ok(HOTKEYS[index].0.to_string());
        }
    }
    Err(format!("{} is already used by another app", HOTKEYS[index].0))
}

#[cfg(not(windows))]
pub fn set_hotkey(_index: usize) -> Result<String, String> {
    Err("unsupported".into())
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
