//! Windows Named Pipe IPC Client for communicating with `boostora-daemon`.

use boostora_common::ipc::{IpcRequest, IpcResponse};
use boostora_common::PIPE_NAME;

#[cfg(windows)]
pub fn send_ipc_request(req: &IpcRequest) -> Result<IpcResponse, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING,
    };

    let pipe_wide: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(pipe_wide.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map_err(|e| format!("Daemon offline or unreachable ({PIPE_NAME}): {e}"))?;

    let mut payload = serde_json::to_vec(req).map_err(|e| format!("Serialize error: {e}"))?;
    payload.push(b'\n');

    let mut written: u32 = 0;
    let write_res = unsafe { WriteFile(handle, Some(&payload), Some(&mut written), None) };
    if let Err(e) = write_res {
        let _ = unsafe { CloseHandle(handle) };
        return Err(format!("IPC write error: {e}"));
    }

    let mut buf = vec![0u8; 65_536];
    let mut read_bytes: u32 = 0;
    let read_res = unsafe { ReadFile(handle, Some(&mut buf), Some(&mut read_bytes), None) };
    let _ = unsafe { CloseHandle(handle) };

    read_res.map_err(|e| format!("IPC read error: {e}"))?;
    if read_bytes == 0 {
        return Err("Resposta IPC vazia do daemon".into());
    }

    let text = String::from_utf8_lossy(&buf[..read_bytes as usize]);
    serde_json::from_str::<IpcResponse>(text.trim())
        .map_err(|e| format!("Erro ao decodificar resposta IPC: {e}"))
}

#[cfg(not(windows))]
pub fn send_ipc_request(_req: &IpcRequest) -> Result<IpcResponse, String> {
    Err("Named Pipe IPC client is Windows-only".into())
}
