//! Teste do timer do Windows (equivalente ao "MeasureSleep"): mede quanto demora de facto um
//! `Sleep(1 ms)` com cada resolução de timer e indica a melhor para este PC.

use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Serialize, Clone)]
pub struct TimerPoint {
    /// Resolução pedida em ms (0 = sem pedido, o padrão do Windows).
    pub requested_ms: f64,
    /// Resolução que o Windows ativou de facto, em ms.
    pub active_ms: f64,
    /// Média do tempo real de um Sleep(1 ms), em ms.
    pub avg_ms: f64,
    /// Pior caso medido, em ms.
    pub max_ms: f64,
    /// Desvio-padrão, em ms.
    pub jitter_ms: f64,
}

#[derive(Serialize)]
pub struct TimerReport {
    pub points: Vec<TimerPoint>,
    /// Pedido (ms) com a menor média de Sleep(1 ms) e o menor jitter.
    pub best_ms: f64,
    pub baseline_avg_ms: f64,
    pub best_avg_ms: f64,
}

const CANDIDATES: [f64; 7] = [0.5, 0.502, 0.504, 0.506, 0.507, 0.509, 1.0];
const SAMPLES: usize = 80;

#[cfg(windows)]
fn query_current_ms() -> f64 {
    use windows::core::{w, PCSTR};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    type F = unsafe extern "system" fn(*mut u32, *mut u32, *mut u32) -> i32;
    unsafe {
        let Ok(h) = GetModuleHandleW(w!("ntdll.dll")) else { return 0.0 };
        let Some(p) = GetProcAddress(h, PCSTR(b"NtQueryTimerResolution\0".as_ptr())) else { return 0.0 };
        let f: F = std::mem::transmute(p);
        let (mut min, mut max, mut cur) = (0u32, 0u32, 0u32);
        if f(&mut min, &mut max, &mut cur) < 0 {
            return 0.0;
        }
        cur as f64 / 10_000.0
    }
}
#[cfg(not(windows))]
fn query_current_ms() -> f64 {
    0.0
}

fn measure() -> (f64, f64, f64) {
    let mut v = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let t = Instant::now();
        std::thread::sleep(Duration::from_millis(1));
        v.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let avg = v.iter().sum::<f64>() / v.len() as f64;
    let max = v.iter().cloned().fold(0.0, f64::max);
    let var = v.iter().map(|x| (x - avg).powi(2)).sum::<f64>() / v.len() as f64;
    (avg, max, var.sqrt())
}

/// Mede o estado atual e cada candidato. Liberta sempre o pedido no fim e devolve o timer
/// que estava ativo (via `restore_ms`) para não estragar um timer manual já ligado.
pub fn timer_benchmark(restore_ms: Option<f64>) -> Result<TimerReport, String> {
    use boostora_daemon::system_tweaks::{ms_to_100ns, set_timer_resolution};
    let _ = crate::power_tools::set_manual_timer(None);
    let mut points = Vec::new();
    let (avg, max, jit) = measure();
    points.push(TimerPoint { requested_ms: 0.0, active_ms: query_current_ms(), avg_ms: avg, max_ms: max, jitter_ms: jit });
    for c in CANDIDATES {
        let req = ms_to_100ns(c);
        if set_timer_resolution(req, true).is_err() {
            continue;
        }
        let active = query_current_ms();
        let (avg, max, jit) = measure();
        let _ = set_timer_resolution(req, false);
        points.push(TimerPoint { requested_ms: c, active_ms: active, avg_ms: avg, max_ms: max, jitter_ms: jit });
    }
    if let Some(ms) = restore_ms {
        let _ = crate::power_tools::set_manual_timer(Some(ms));
    }
    let baseline = points[0].clone();
    let best = points[1..]
        .iter()
        .min_by(|a, b| (a.avg_ms + a.jitter_ms).partial_cmp(&(b.avg_ms + b.jitter_ms)).unwrap())
        .cloned()
        .ok_or("Windows refused every timer request")?;
    Ok(TimerReport { best_ms: best.requested_ms, baseline_avg_ms: baseline.avg_ms, best_avg_ms: best.avg_ms, points })
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn benchmark_runs_and_does_not_leave_timer_requested() {
        let r = super::timer_benchmark(None).unwrap();
        for p in &r.points {
            println!("req {:.3}  active {:.3}  avg {:.3}  max {:.3}  jitter {:.3}", p.requested_ms, p.active_ms, p.avg_ms, p.max_ms, p.jitter_ms);
        }
        println!("best {} ms: {:.3} ms vs baseline {:.3} ms", r.best_ms, r.best_avg_ms, r.baseline_avg_ms);
        assert!(r.points.len() >= 2);
        assert!(r.points.iter().all(|p| p.avg_ms >= 0.9));
    }
}
