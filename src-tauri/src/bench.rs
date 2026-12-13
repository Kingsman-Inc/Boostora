//! Benchmark A/B: mede o mesmo jogo com o Boostora desligado e ligado e diz, com honestidade,
//! se a diferença é maior do que o ruído entre repetições.
//!
//! Este módulo só mede e compara. Quem liga/desliga o Boostora entre passagens é a interface
//! (usa os mesmos passos dos modos, por isso tudo reverte).

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Collector {
    /// (frametime em ms, número de frames a que corresponde)
    frames: Vec<(f64, u32)>,
    cpu: Vec<f64>,
    gpu: Vec<f64>,
    started: Option<Instant>,
}

static COLLECT: Mutex<Option<Collector>> = Mutex::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// O sensor de FPS entrega aqui cada amostra enquanto há uma medição a decorrer.
pub fn push_frame(dt_ms: f64, count: u32) {
    if !ACTIVE.load(Ordering::Relaxed) || !(0.1..500.0).contains(&dt_ms) {
        return;
    }
    if let Ok(mut g) = COLLECT.lock() {
        if let Some(c) = g.as_mut() {
            c.frames.push((dt_ms, count.clamp(1, 8)));
        }
    }
}

static SHOW: AtomicBool = AtomicBool::new(false);

/// Keeps the overlay window (and the FPS sensor) up for the whole benchmark, even while Boostora is paused.
pub fn showing() -> bool {
    SHOW.load(Ordering::Relaxed)
}
pub fn set_showing(on: bool) {
    SHOW.store(on, Ordering::Relaxed);
}

/// Diagnostic trace (bench_trace.log in the data folder), kept short: it helps find freezes.
pub fn trace(msg: &str) {
    use std::io::Write;
    let p = crate::resolve_base_dir().join("bench_trace.log");
    if std::fs::metadata(&p).map(|m| m.len() > 200_000).unwrap_or(false) {
        let _ = std::fs::remove_file(&p);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{} {}", chrono::Local::now().format("%H:%M:%S%.3f"), msg);
    }
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub frames: u32,
    pub seconds: f64,
    pub fps_avg: f64,
    pub ms_avg: f64,
    /// FPS dos 1% frames mais lentos.
    pub low1: f64,
    /// Frametime do percentil 99 (ms).
    pub p99_ms: f64,
    /// Frames bastante mais lentos do que o normal (> 2.5x a mediana).
    pub stutters: u32,
    pub cpu_avg: f64,
    pub gpu_avg: f64,
}

/// Começa a medir (liga o sensor de FPS e um amostrador de CPU/GPU).
pub fn begin() {
    if let Ok(mut g) = COLLECT.lock() {
        *g = Some(Collector { started: Some(Instant::now()), ..Default::default() });
    }
    ACTIVE.store(true, Ordering::SeqCst);
    crate::fps::set_active(true);
    std::thread::spawn(|| {
        while ACTIVE.load(Ordering::Relaxed) {
            let hw = crate::hw_stats::get_hw_stats();
            if let Ok(mut g) = COLLECT.lock() {
                if let Some(c) = g.as_mut() {
                    if let Some(v) = hw.cpu_load_percent {
                        c.cpu.push(v);
                    }
                    let gpu = hw.gpus.iter().filter_map(|x| x.load_percent).fold(None, |a: Option<f64>, v| Some(a.map_or(v, |m| m.max(v))));
                    if let Some(v) = gpu {
                        c.gpu.push(v);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(1000));
        }
    });
}

/// Termina e devolve o resumo.
pub fn end() -> Summary {
    ACTIVE.store(false, Ordering::SeqCst);
    let c = COLLECT.lock().ok().and_then(|mut g| g.take()).unwrap_or_default();
    summarize(&c.frames, &c.cpu, &c.gpu, c.started.map(|s| s.elapsed().as_secs_f64()).unwrap_or(0.0))
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 }
}

fn summarize(frames: &[(f64, u32)], cpu: &[f64], gpu: &[f64], seconds: f64) -> Summary {
    let total_frames: u32 = frames.iter().map(|f| f.1).sum();
    if total_frames == 0 {
        return Summary { seconds, cpu_avg: mean(cpu), gpu_avg: mean(gpu), ..Default::default() };
    }
    let total_ms: f64 = frames.iter().map(|f| f.0 * f.1 as f64).sum();
    let ms_avg = total_ms / total_frames as f64;
    // Cada amostra vale `count` frames: expande para ordenar.
    let mut dts: Vec<f64> = Vec::with_capacity(total_frames as usize);
    for (dt, n) in frames {
        for _ in 0..*n {
            dts.push(*dt);
        }
    }
    dts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = dts[dts.len() / 2];
    let p99_idx = (((dts.len() as f64) * 0.99).ceil() as usize).clamp(1, dts.len()) - 1;
    let worst = ((dts.len() as f64) * 0.01).ceil().max(1.0) as usize;
    let low_ms = mean(&dts[dts.len() - worst..]);
    Summary {
        frames: total_frames,
        seconds,
        fps_avg: 1000.0 / ms_avg,
        ms_avg,
        low1: if low_ms > 0.0 { 1000.0 / low_ms } else { 0.0 },
        p99_ms: dts[p99_idx],
        stutters: dts.iter().filter(|d| **d > median * 2.5).count() as u32,
        cpu_avg: mean(cpu),
        gpu_avg: mean(gpu),
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Verdict {
    /// "better" | "worse" | "same" | "unreliable"
    pub verdict: String,
    pub fps_delta_pct: f64,
    pub low1_delta_pct: f64,
    pub p99_delta_pct: f64,
    /// Variação entre repetições (ou o valor assumido quando só há uma de cada lado), em %.
    pub noise_pct: f64,
    pub noise_measured: bool,
    pub a: Summary,
    pub b: Summary,
    pub runs_a: usize,
    pub runs_b: usize,
}

const MIN_FRAMES: u32 = 150;
/// Repeats that differ by more than this say nothing about Boostora (the scene itself changed).
const MAX_NOISE: f64 = 25.0;
const LOW_MIN_THRESHOLD: f64 = 8.0;
const ASSUMED_NOISE: f64 = 8.0;
const MIN_THRESHOLD: f64 = 3.0;

fn avg_summary(runs: &[Summary]) -> Summary {
    let n = runs.len().max(1) as f64;
    let f = |g: fn(&Summary) -> f64| runs.iter().map(g).sum::<f64>() / n;
    Summary {
        frames: (runs.iter().map(|r| r.frames as f64).sum::<f64>() / n) as u32,
        seconds: f(|r| r.seconds),
        fps_avg: f(|r| r.fps_avg),
        ms_avg: f(|r| r.ms_avg),
        low1: f(|r| r.low1),
        p99_ms: f(|r| r.p99_ms),
        stutters: (runs.iter().map(|r| r.stutters as f64).sum::<f64>() / n).round() as u32,
        cpu_avg: f(|r| r.cpu_avg),
        gpu_avg: f(|r| r.gpu_avg),
    }
}

/// Dispersão entre repetições do mesmo lado: (máx − mín) / média, em %.
fn spread(runs: &[Summary]) -> Option<f64> {
    if runs.len() < 2 {
        return None;
    }
    let v: Vec<f64> = runs.iter().map(|r| r.fps_avg).collect();
    let (mn, mx) = (v.iter().cloned().fold(f64::MAX, f64::min), v.iter().cloned().fold(f64::MIN, f64::max));
    let m = mean(&v);
    (m > 0.0).then(|| (mx - mn) / m * 100.0)
}

fn pct(a: f64, b: f64) -> f64 {
    if a.abs() < 1e-9 { 0.0 } else { (b - a) / a * 100.0 }
}

pub fn compare(a: &[Summary], b: &[Summary]) -> Verdict {
    let (ga, gb): (Vec<Summary>, Vec<Summary>) = (
        a.iter().filter(|r| r.frames >= MIN_FRAMES).cloned().collect(),
        b.iter().filter(|r| r.frames >= MIN_FRAMES).cloned().collect(),
    );
    let (sa, sb) = (avg_summary(&ga), avg_summary(&gb));
    let measured = [spread(&ga), spread(&gb)].into_iter().flatten().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |x| x.max(v))));
    let noise = measured.unwrap_or(ASSUMED_NOISE);
    let thr = noise.max(MIN_THRESHOLD);
    // The 1% low comes from very few frames, so it needs a bigger gap than the average to count.
    let low_thr = thr.max(LOW_MIN_THRESHOLD);
    let (fps_d, low_d) = (pct(sa.fps_avg, sb.fps_avg), pct(sa.low1, sb.low1));
    // Frametime: descer é melhor, por isso o sinal inverte.
    let p99_d = pct(sa.p99_ms, sb.p99_ms);
    let verdict = if ga.is_empty() || gb.is_empty() || noise > MAX_NOISE {
        "unreliable"
    } else if fps_d < -thr || low_d < -low_thr {
        "worse"
    } else if fps_d > thr || low_d > low_thr {
        "better"
    } else {
        "same"
    };
    Verdict {
        verdict: verdict.into(),
        fps_delta_pct: fps_d,
        low1_delta_pct: low_d,
        p99_delta_pct: p99_d,
        noise_pct: noise,
        noise_measured: measured.is_some(),
        runs_a: ga.len(),
        runs_b: gb.len(),
        a: sa,
        b: sb,
    }
}

// ───────────── histórico ─────────────

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct HistoryEntry {
    pub date: String,
    pub game: String,
    pub mode: String,
    pub verdict: String,
    pub fps_a: f64,
    pub fps_b: f64,
    pub low_a: f64,
    pub low_b: f64,
    pub runs: usize,
}

pub fn history(base: &std::path::Path) -> Vec<HistoryEntry> {
    std::fs::read_to_string(base.join("bench_history.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn history_add(base: &std::path::Path, e: HistoryEntry) {
    let mut h = history(base);
    h.insert(0, e);
    h.truncate(20);
    if let Ok(j) = serde_json::to_string_pretty(&h) {
        let _ = std::fs::write(base.join("bench_history.json"), j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(fps: f64, frames: u32) -> Summary {
        Summary { frames, fps_avg: fps, low1: fps * 0.6, p99_ms: 1000.0 / (fps * 0.7), ms_avg: 1000.0 / fps, ..Default::default() }
    }

    #[test]
    fn summarize_computes_average_low_and_stutters() {
        // 990 frames a 10 ms (100 fps) + 10 frames a 50 ms
        let mut f: Vec<(f64, u32)> = vec![(10.0, 1); 990];
        f.extend(vec![(50.0, 1); 10]);
        let s = summarize(&f, &[40.0, 60.0], &[80.0], 12.0);
        assert_eq!(s.frames, 1000);
        assert!((s.fps_avg - 1000.0 / 10.4).abs() < 0.01);
        assert!((s.low1 - 20.0).abs() < 0.01, "1% low = mean of the worst 1% = 50 ms = 20 fps, got {}", s.low1);
        assert_eq!(s.stutters, 10);
        assert_eq!(s.cpu_avg, 50.0);
        assert_eq!(summarize(&[], &[], &[], 5.0).frames, 0);
    }

    #[test]
    fn frames_with_count_weigh_more() {
        let s = summarize(&[(10.0, 3), (20.0, 1)], &[], &[], 1.0);
        assert_eq!(s.frames, 4);
        assert!((s.ms_avg - 12.5).abs() < 1e-9);
    }

    #[test]
    fn clear_gain_is_better() {
        let v = compare(&[run(100.0, 3000), run(101.0, 3000)], &[run(120.0, 3000), run(121.0, 3000)]);
        assert_eq!(v.verdict, "better");
        assert!(v.noise_measured && v.fps_delta_pct > 15.0);
    }

    #[test]
    fn difference_inside_the_noise_is_same() {
        // A varia 100..108 (8% de ruído); B está 4% acima: dentro do ruído
        let v = compare(&[run(100.0, 3000), run(108.0, 3000)], &[run(108.0, 3000), run(108.5, 3000)]);
        assert_eq!(v.verdict, "same", "{v:?}");
    }

    #[test]
    fn single_runs_use_the_assumed_noise() {
        let v = compare(&[run(100.0, 3000)], &[run(106.0, 3000)]);
        assert_eq!(v.verdict, "same", "6% from single runs is not enough to claim anything");
        assert!(!v.noise_measured);
        assert_eq!(compare(&[run(100.0, 3000)], &[run(112.0, 3000)]).verdict, "better");
    }

    #[test]
    fn small_one_percent_low_gap_alone_is_not_a_win() {
        let mut a = run(400.0, 3000);
        let mut b = run(400.0, 3000);
        a.low1 = 240.0;
        b.low1 = 249.0; // +3.7%
        assert_eq!(compare(&[a.clone(), a.clone()], &[b.clone(), b.clone()]).verdict, "same");
    }

    #[test]
    fn wildly_different_repeats_are_unreliable() {
        let v = compare(&[run(97.0, 3000), run(6.0, 3000)], &[run(12.0, 3000), run(12.0, 3000)]);
        assert_eq!(v.verdict, "unreliable");
    }

    #[test]
    fn regression_is_worse_and_few_frames_are_unreliable() {
        assert_eq!(compare(&[run(100.0, 3000)], &[run(80.0, 3000)]).verdict, "worse");
        assert_eq!(compare(&[run(100.0, 20)], &[run(120.0, 3000)]).verdict, "unreliable");
    }

    #[test]
    fn better_average_but_worse_lows_is_not_better() {
        let a = run(100.0, 3000);
        let mut b = run(110.0, 3000);
        b.low1 = a.low1 * 0.8;
        assert_eq!(compare(&[a], &[b]).verdict, "worse");
    }
}
