//! Windows Named Pipe IPC Server (`\\.\pipe\BoostoraDaemon`).
//!
//! Uses a lightweight synchronous JSON-line protocol over Windows Named Pipes
//! so `boostora-daemon` stays zero-overhead (no HTTP server, no Tokio runtime needed).

use boostora_common::ipc::{IpcRequest, IpcResponse};
use boostora_common::PIPE_NAME;
use std::sync::Arc;
use tracing::{error, info, warn};

/// Runs the blocking Windows Named Pipe server loop on a dedicated background thread.
#[cfg(windows)]
pub fn run_ipc_server<F>(handler: Arc<F>)
where
    F: Fn(IpcRequest) -> IpcResponse + Send + Sync + 'static,
{
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        FlushFileBuffers, ReadFile, WriteFile, PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
        PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    let pipe_wide: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
    info!("IPC Named Pipe server listening on {PIPE_NAME}");

    loop {
        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(pipe_wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                65_536,
                65_536,
                0,
                None,
            )
        };

        if pipe == INVALID_HANDLE_VALUE {
            error!("CreateNamedPipeW failed; retrying in 1s");
            std::thread::sleep(std::time::Duration::from_secs(1));
            continue;
        }

        let connected = match unsafe { ConnectNamedPipe(pipe, None) } {
            Ok(()) => true,
            Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
        };

        if connected {
            let mut buf = vec![0u8; 65_536];
            let mut bytes_read: u32 = 0;
            if unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut bytes_read), None) }.is_ok()
                && bytes_read > 0
            {
                let req_str = String::from_utf8_lossy(&buf[..bytes_read as usize]);
                let response = match serde_json::from_str::<IpcRequest>(req_str.trim()) {
                    Ok(req) => handler(req),
                    Err(e) => {
                        warn!("Invalid IPC JSON request: {e}");
                        IpcResponse::Error {
                            message: format!("Invalid IPC request: {e}"),
                        }
                    }
                };

                if let Ok(mut payload) = serde_json::to_vec(&response) {
                    payload.push(b'\n');
                    let mut written: u32 = 0;
                    let _ = unsafe { WriteFile(pipe, Some(&payload), Some(&mut written), None) };
                    let _ = unsafe { FlushFileBuffers(pipe) };
                }
            }
        }

        let _ = unsafe { DisconnectNamedPipe(pipe) };
        let _ = unsafe { CloseHandle(pipe) };
    }
}

#[cfg(not(windows))]
pub fn run_ipc_server<F>(_handler: Arc<F>)
where
    F: Fn(IpcRequest) -> IpcResponse + Send + Sync + 'static,
{
    info!("Named Pipe IPC server is Windows-only; idle on non-Windows target.");
}
