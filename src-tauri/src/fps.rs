//! FPS e frametime reais para o overlay, sem injetar nada no jogo (compatível com anti-cheat) e
//! sem administrador. Mede o ritmo de apresentação do ecrã com DXGI 1.2 Desktop Duplication
//! (fallback: DwmGetCompositionTimingInfo). Mesmo método do quadro de FPS do CodeNext Launcher.
//! Só corre enquanto o overlay existe (jogo ativo).
#![cfg(windows)]

use serde::Serialize;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static FPS_VAL: AtomicU32 = AtomicU32::new(0);
static MS_X10: AtomicU32 = AtomicU32::new(0);
static LOW1: AtomicU32 = AtomicU32::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);
static CV: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();

fn active_cv() -> &'static (Mutex<bool>, Condvar) {
    CV.get_or_init(|| (Mutex::new(false), Condvar::new()))
}

fn wait_until_active() {
    let (m, cv) = active_cv();
    let mut on = m.lock().unwrap_or_else(|e| e.into_inner());
    while !*on {
        on = cv.wait(on).unwrap_or_else(|e| e.into_inner());
    }
}

/// Liga/desliga a medição (arranca a thread na primeira vez).
pub fn set_active(on: bool) {
    if on && !STARTED.swap(true, Ordering::SeqCst) {
        thread::spawn(fps_sensor_loop);
    }
    ACTIVE.store(on, Ordering::SeqCst);
    let (m, cv) = active_cv();
    if let Ok(mut g) = m.lock() {
        *g = on;
        cv.notify_all();
    }
    if !on {
        FPS_VAL.store(0, Ordering::Relaxed);
        MS_X10.store(0, Ordering::Relaxed);
        LOW1.store(0, Ordering::Relaxed);
    }
}

#[derive(Serialize, Default, Clone, Copy)]
pub struct Fps {
    pub fps: u32,
    /// Frametime médio em milissegundos.
    pub ms: f32,
    /// FPS dos 1% piores frames (últimos ~10 s). 0 = ainda sem dados.
    pub low1: u32,
}

pub fn read() -> Fps {
    Fps { fps: FPS_VAL.load(Ordering::Relaxed), ms: MS_X10.load(Ordering::Relaxed) as f32 / 10.0, low1: LOW1.load(Ordering::Relaxed) }
}

/// FPS dos 1% piores frames: média do frametime dos 1% mais lentos.
pub fn low1_from(mut dts: Vec<f64>) -> u32 {
    if dts.len() < 30 {
        return 0;
    }
    dts.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let n = ((dts.len() as f64) * 0.01).ceil().max(1.0) as usize;
    let ms = dts[..n].iter().sum::<f64>() / n as f64;
    if ms > 0.1 { (1000.0 / ms).round() as u32 } else { 0 }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

const IID_IDXGIFACTORY1: Guid = Guid {
    d1: 0x770a_ae78,
    d2: 0xf26f,
    d3: 0x4dba,
    d4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
};
const IID_IDXGIOUTPUT1: Guid = Guid {
    d1: 0x00cd_dea8,
    d2: 0x939b,
    d3: 0x4b83,
    d4: [0xa3, 0x40, 0xa6, 0x85, 0x22, 0x66, 0x66, 0xcc],
};

#[repr(C)]
struct DxgiPointerPos {
    x: i32,
    y: i32,
    visible: i32,
}

#[repr(C)]
struct DxgiFrameInfo {
    last_present_time: i64,
    last_mouse_update_time: i64,
    accumulated_frames: u32,
    rects_coalesced: i32,
    protected_content_masked_out: i32,
    pointer_position: DxgiPointerPos,
    total_metadata_buffer_size: u32,
    pointer_shape_buffer_size: u32,
}

#[inline]
unsafe fn com_vtbl(obj: *mut c_void) -> *const *const c_void {
    *(obj as *const *const *const c_void)
}

unsafe fn com_release(obj: *mut c_void) {
    if !obj.is_null() {
        let f: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*com_vtbl(obj).add(2));
        f(obj);
    }
}

#[repr(C)]
struct DxgiOutputDesc {
    device_name: [u16; 32],
    desktop_rect: [i32; 4],
    attached_to_desktop: i32,
    rotation: u32,
    monitor: isize,
}

struct DxgiDupl {
    device: *mut c_void,
    context: *mut c_void,
    dupl: *mut c_void,
    monitor: isize,
}

impl Drop for DxgiDupl {
    fn drop(&mut self) {
        unsafe {
            com_release(self.dupl);
            com_release(self.context);
            com_release(self.device);
        }
    }
}

fn foreground_monitor() -> isize {
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> isize;
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg != 0 {
            MonitorFromWindow(fg, 2) // MONITOR_DEFAULTTONEAREST = 2
        } else {
            0
        }
    }
}

fn load_proc(dll: &str, name: &[u8]) -> Option<*const c_void> {
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let w: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let h = LoadLibraryW(PCWSTR(w.as_ptr())).ok()?;
        GetProcAddress(h, PCSTR(name.as_ptr())).map(|f| f as *const c_void)
    }
}

fn init_dxgi_duplication(prefer_monitor: isize) -> Option<DxgiDupl> {
    type CreateFactoryFn = extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
    type CreateDeviceFn = extern "system" fn(
        *mut c_void,
        u32,
        isize,
        u32,
        *const u32,
        u32,
        u32,
        *mut *mut c_void,
        *mut u32,
        *mut *mut c_void,
    ) -> i32;

    let create_factory: CreateFactoryFn = unsafe { std::mem::transmute(load_proc("dxgi.dll", b"CreateDXGIFactory1\0")?) };
    let create_device: CreateDeviceFn = unsafe { std::mem::transmute(load_proc("d3d11.dll", b"D3D11CreateDevice\0")?) };

    unsafe {
        let mut factory: *mut c_void = std::ptr::null_mut();
        if create_factory(&IID_IDXGIFACTORY1, &mut factory) < 0 || factory.is_null() {
            return None;
        }
        let enum_adapters1: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(*com_vtbl(factory).add(12));

        // 1ª passagem: tenta o monitor onde está o jogo em foco; 2ª passagem: qualquer monitor ligado.
        let mut result: Option<DxgiDupl> = None;
        let passes = if prefer_monitor != 0 { 2 } else { 1 };
        for pass in 0..passes {
            let match_only = pass == 0 && prefer_monitor != 0;
            for ai in 0..8u32 {
                let mut adapter: *mut c_void = std::ptr::null_mut();
                if enum_adapters1(factory, ai, &mut adapter) < 0 || adapter.is_null() {
                    break;
                }
                let enum_outputs: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
                    std::mem::transmute(*com_vtbl(adapter).add(7));
                for oi in 0..8u32 {
                    let mut output: *mut c_void = std::ptr::null_mut();
                    if enum_outputs(adapter, oi, &mut output) < 0 || output.is_null() {
                        break;
                    }
                    let get_desc: extern "system" fn(*mut c_void, *mut DxgiOutputDesc) -> i32 =
                        std::mem::transmute(*com_vtbl(output).add(7));
                    let mut desc: DxgiOutputDesc = std::mem::zeroed();
                    let mon = if get_desc(output, &mut desc) >= 0 { desc.monitor } else { 0 };
                    if match_only && mon != prefer_monitor {
                        com_release(output);
                        continue;
                    }
                    let qi: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
                        std::mem::transmute(*com_vtbl(output).add(0));
                    let mut output1: *mut c_void = std::ptr::null_mut();
                    if qi(output, &IID_IDXGIOUTPUT1, &mut output1) >= 0 && !output1.is_null() {
                        let mut device: *mut c_void = std::ptr::null_mut();
                        let mut context: *mut c_void = std::ptr::null_mut();
                        // D3D_DRIVER_TYPE_UNKNOWN = 0 quando adapter != null, D3D11_SDK_VERSION = 7.
                        if create_device(adapter, 0, 0, 0, std::ptr::null(), 0, 7, &mut device, std::ptr::null_mut(), &mut context) >= 0
                            && !device.is_null()
                        {
                            let dup_fn: extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> i32 =
                                std::mem::transmute(*com_vtbl(output1).add(22));
                            let mut dupl: *mut c_void = std::ptr::null_mut();
                            if dup_fn(output1, device, &mut dupl) >= 0 && !dupl.is_null() {
                                result = Some(DxgiDupl { device, context, dupl, monitor: mon });
                            } else {
                                com_release(context);
                                com_release(device);
                            }
                        }
                        com_release(output1);
                    }
                    com_release(output);
                    if result.is_some() {
                        break;
                    }
                }
                com_release(adapter);
                if result.is_some() {
                    break;
                }
            }
            if result.is_some() {
                break;
            }
        }
        com_release(factory);
        result
    }
}

fn qpc_freq() -> f64 {
    extern "system" {
        fn QueryPerformanceFrequency(lp_frequency: *mut i64) -> i32;
    }
    let mut f: i64 = 1;
    unsafe {
        QueryPerformanceFrequency(&mut f);
    }
    f.max(1) as f64
}

fn dwm_frames_presented() -> Option<u64> {
    #[repr(C)]
    struct DwmTiming {
        cb_size: u32,
        rest: [u8; 288],
    }
    type DwmTimingFn = extern "system" fn(isize, *mut DwmTiming) -> i32;
    static FN: OnceLock<Option<DwmTimingFn>> = OnceLock::new();
    let f = (*FN.get_or_init(|| load_proc("dwmapi.dll", b"DwmGetCompositionTimingInfo\0").map(|p| unsafe { std::mem::transmute(p) })))?;
    // Em x86_64 Windows, DWM_TIMING_INFO tem 292 bytes (packed) e cFrame (u64) está no offset 56.
    let mut ti = DwmTiming { cb_size: 292, rest: [0; 288] };
    if f(0, &mut ti) == 0 {
        let bytes = unsafe { std::slice::from_raw_parts((&ti as *const DwmTiming) as *const u8, 292) };
        let val = u64::from_le_bytes(bytes[56..64].try_into().ok()?);
        Some(val)
    } else {
        None
    }
}

fn fps_sensor_loop() {
    let freq = qpc_freq();
    const DXGI_ERROR_WAIT_TIMEOUT: i32 = 0x887A_0027_u32 as i32;

    loop {
        wait_until_active();
        let target_mon = foreground_monitor();

        if let Some(dupl) = init_dxgi_duplication(target_mon) {
            let acquire: extern "system" fn(*mut c_void, u32, *mut DxgiFrameInfo, *mut *mut c_void) -> i32 =
                unsafe { std::mem::transmute(*com_vtbl(dupl.dupl).add(8)) };
            let release_frame: extern "system" fn(*mut c_void) -> i32 =
                unsafe { std::mem::transmute(*com_vtbl(dupl.dupl).add(14)) };

            let mut samples: VecDeque<(Instant, u32, f64)> = VecDeque::with_capacity(256);
            let mut long: VecDeque<(Instant, f64)> = VecDeque::with_capacity(2048);
            let mut low_at = Instant::now();
            let mut last_qpc: i64 = 0;
            let mut last_frame_at = Instant::now();
            let mut last_mon_check = Instant::now();

            while ACTIVE.load(Ordering::Relaxed) {
                let mut info: DxgiFrameInfo = unsafe { std::mem::zeroed() };
                let mut res: *mut c_void = std::ptr::null_mut();
                let hr = acquire(dupl.dupl, 40, &mut info, &mut res);
                let now = Instant::now();

                if hr >= 0 {
                    unsafe {
                        com_release(res);
                        release_frame(dupl.dupl);
                    }
                    if info.last_present_time != 0 {
                        let count = info.accumulated_frames.max(1);
                        let dt_ms = if last_qpc > 0 && info.last_present_time > last_qpc {
                            ((info.last_present_time - last_qpc) as f64 / freq) * 1000.0 / (count as f64)
                        } else {
                            0.0
                        };
                        last_qpc = info.last_present_time;
                        last_frame_at = now;
                        samples.push_back((now, count, dt_ms));
                        crate::bench::push_frame(dt_ms, count);
                        if dt_ms > 0.1 && dt_ms < 500.0 {
                            long.push_back((now, dt_ms));
                        }
                    }
                } else if hr != DXGI_ERROR_WAIT_TIMEOUT {
                    // DXGI_ERROR_ACCESS_LOST (mudança de resolução / Alt+Tab / UAC / MPO): recria ligação.
                    break;
                }

                // Se mudou de monitor ou o DXGI parou de receber frames durante 2.5s (ex.: MPO/DirectFlip),
                // recria a duplicação automaticamente em vez de ficar preso em "--".
                if now.duration_since(last_mon_check) >= Duration::from_millis(1500) {
                    last_mon_check = now;
                    let fg_mon = foreground_monitor();
                    if fg_mon != 0 && dupl.monitor != 0 && fg_mon != dupl.monitor {
                        break;
                    }
                }
                if now.duration_since(last_frame_at) >= Duration::from_millis(2500) {
                    // Só reinicia DXGI (e preserva o último valor durante a reconexão breve).
                    break;
                }

                // Mantém janela deslizante de 1 segundo para FPS e frametime suaves e precisos.
                while let Some(&(t, _, _)) = samples.front() {
                    if now.duration_since(t) > Duration::from_secs(1) {
                        samples.pop_front();
                    } else {
                        break;
                    }
                }
                while long.front().is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(10)) {
                    long.pop_front();
                }
                if now.duration_since(low_at) >= Duration::from_secs(1) {
                    low_at = now;
                    LOW1.store(low1_from(long.iter().map(|x| x.1).collect()), Ordering::Relaxed);
                }
                let total_frames: u32 = samples.iter().map(|s| s.1).sum();
                if total_frames > 0 {
                    let (ms_sum, ms_n) = samples
                        .iter()
                        .filter(|s| s.2 > 0.1 && s.2 < 500.0)
                        .fold((0.0, 0u32), |(a, n), s| (a + s.2, n + 1));
                    let avg_ms = if ms_n > 0 {
                        ms_sum / (ms_n as f64)
                    } else {
                        1000.0 / (total_frames as f64)
                    };
                    FPS_VAL.store(total_frames, Ordering::Relaxed);
                    MS_X10.store((avg_ms * 10.0).round() as u32, Ordering::Relaxed);
                } else if now.duration_since(last_frame_at) >= Duration::from_millis(1800) {
                    // Só limpa para "--" se o ecrã estiver mesmo estático há quase 2s.
                    FPS_VAL.store(0, Ordering::Relaxed);
                    MS_X10.store(0, Ordering::Relaxed);
                }
            }
            drop(dupl);
            if ACTIVE.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(200));
            } else {
                FPS_VAL.store(0, Ordering::Relaxed);
                MS_X10.store(0, Ordering::Relaxed);
            }
        } else {
            // Fallback DWM temporário (máx. 2s) — volta sempre a tentar DXGI para nunca ficar preso.
            let mut prev = dwm_frames_presented();
            let mut prev_t = Instant::now();
            for _ in 0..4 {
                if !ACTIVE.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(500));
                let cur = dwm_frames_presented();
                let now = Instant::now();
                if let (Some(a), Some(b)) = (prev, cur) {
                    let dt = now.duration_since(prev_t).as_secs_f64();
                    if dt > 0.1 && b > a {
                        let fps = ((b - a) as f64 / dt).round() as u32;
                        let ms = if fps > 0 { (10000.0 / fps as f64).round() as u32 } else { 0 };
                        FPS_VAL.store(fps, Ordering::Relaxed);
                        MS_X10.store(ms, Ordering::Relaxed);
                    }
                }
                prev = cur;
                prev_t = now;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low1_uses_the_worst_one_percent() {
        let mut v = vec![10.0; 990];
        v.extend(vec![50.0; 10]);
        assert_eq!(low1_from(v), 20);
        assert_eq!(low1_from(vec![10.0; 10]), 0, "too few samples");
        assert_eq!(low1_from(vec![16.667; 300]), 60);
    }
}
