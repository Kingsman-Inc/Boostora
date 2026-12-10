#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use boostora_daemon::ipc_server::run_ipc_server;
use boostora_daemon::{handle_ipc_request, DaemonState};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::info;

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
            if let Some(grandparent) = parent.parent().and_then(|p| p.parent()) {
                if grandparent.join("profiles").exists() {
                    return grandparent.to_path_buf();
                }
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let base_dir = resolve_base_dir();
    info!("Starting Boostora Daemon (base_dir={})", base_dir.display());

    let state = Arc::new(Mutex::new(DaemonState::new(base_dir)));

    // Spawn Named Pipe IPC server on its own lightweight OS thread.
    let ipc_state = Arc::clone(&state);
    std::thread::Builder::new()
        .name("boostora-ipc".into())
        .spawn(move || {
            let handler = Arc::new(move |req| handle_ipc_request(&ipc_state, req));
            run_ipc_server(handler);
        })
        .expect("Failed to spawn IPC thread");

    // Ultra-lightweight main monitoring loop (1.5s interval, ~0.0% CPU overhead).
    loop {
        {
            let mut guard = state.lock().unwrap();
            guard.poll_tick();
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
}
