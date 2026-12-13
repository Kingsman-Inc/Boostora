//! Análise do gargalo de uma sessão de jogo. Enquanto o daemon tem um jogo ativo, mede a cada
//! 2 s a carga do CPU (total e do núcleo mais ocupado), da GPU, a VRAM e a RAM. No fim da sessão
//! diz o que limitou: GPU, um só núcleo do CPU, o CPU todo, RAM, VRAM ou nada (limite de FPS, V-Sync).
//!
//! É uma leitura de CARGA, não de frame times: indica onde está o limite, não mede FPS.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub cpu: f64,
    pub core_max: f64,
    pub gpu: Option<f64>,
    pub vram_pct: Option<f64>,
    pub ram_pct: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Report {
    pub game: String,
    pub duration_s: u64,
    pub samples: usize,
    /// "gpu" | "cpu_single" | "cpu_all" | "ram" | "vram" | "none" | "short"
    pub verdict: String,
    pub cpu_avg: f64,
    pub cpu_p90: f64,
    pub core_p90: f64,
    pub gpu_avg: Option<f64>,
    pub gpu_p90: Option<f64>,
    pub vram_p90_pct: Option<f64>,
    pub ram_p90: f64,
    pub ended_at: String,
    /// Série para o gráfico (até 90 pontos, % de cada recurso ao longo do jogo).
    #[serde(default)]
    pub series: Vec<Point>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Point {
    pub cpu: f32,
    pub core: f32,
    pub gpu: Option<f32>,
    pub vram: Option<f32>,
    pub ram: f32,
}

/// Reduz a série a no máximo `max` pontos (média por bloco) para o gráfico.
pub fn downsample(s: &[Sample], max: usize) -> Vec<Point> {
    if s.is_empty() || max == 0 {
        return vec![];
    }
    let chunk = (s.len() + max - 1) / max;
    s.chunks(chunk)
        .map(|c| {
            let n = c.len() as f64;
            let opt = |f: fn(&Sample) -> Option<f64>| {
                let v: Vec<f64> = c.iter().filter_map(|x| f(x)).collect();
                (!v.is_empty()).then(|| (v.iter().sum::<f64>() / v.len() as f64) as f32)
            };
            Point {
                cpu: (c.iter().map(|x| x.cpu).sum::<f64>() / n) as f32,
                core: (c.iter().map(|x| x.core_max).sum::<f64>() / n) as f32,
                gpu: opt(|x| x.gpu),
                vram: opt(|x| x.vram_pct),
                ram: (c.iter().map(|x| x.ram_pct).sum::<f64>() / n) as f32,
            }
        })
        .collect()
}

const WARMUP_SAMPLES: usize = 5;
const MIN_SAMPLES: usize = 20; // ~40 s úteis

fn percentile(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let idx = ((s.len() as f64 - 1.0) * p).round() as usize;
    s[idx.min(s.len() - 1)]
}

fn avg(v: &[f64]) -> f64 {
    if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 }
}

fn opt_series(samples: &[Sample], f: impl Fn(&Sample) -> Option<f64>) -> Option<Vec<f64>> {
    let v: Vec<f64> = samples.iter().filter_map(f).collect();
    (v.len() * 2 >= samples.len() && !v.is_empty()).then_some(v)
}

/// Função pura: decide o veredicto a partir das amostras.
pub fn analyze(game: &str, duration_s: u64, all: &[Sample]) -> Report {
    let s: &[Sample] = if all.len() > WARMUP_SAMPLES { &all[WARMUP_SAMPLES..] } else { &[] };
    let cpu: Vec<f64> = s.iter().map(|x| x.cpu).collect();
    let core: Vec<f64> = s.iter().map(|x| x.core_max).collect();
    let ram: Vec<f64> = s.iter().map(|x| x.ram_pct).collect();
    let gpu = opt_series(s, |x| x.gpu);
    let vram = opt_series(s, |x| x.vram_pct);

    let (cpu_p90, core_p90, ram_p90) = (percentile(&cpu, 0.9), percentile(&core, 0.9), percentile(&ram, 0.9));
    let gpu_p90 = gpu.as_ref().map(|g| percentile(g, 0.9));
    let vram_p90 = vram.as_ref().map(|g| percentile(g, 0.9));

    let verdict = if s.len() < MIN_SAMPLES {
        "short"
    } else if vram_p90.map_or(false, |v| v >= 95.0) {
        "vram"
    } else if ram_p90 >= 92.0 {
        "ram"
    } else if gpu_p90.map_or(false, |g| g >= 90.0) {
        "gpu"
    } else if cpu_p90 >= 88.0 {
        "cpu_all"
    } else if core_p90 >= 92.0 {
        "cpu_single"
    } else {
        "none"
    };

    Report {
        game: game.to_string(),
        duration_s,
        samples: s.len(),
        verdict: verdict.to_string(),
        cpu_avg: avg(&cpu),
        cpu_p90,
        core_p90,
        gpu_avg: gpu.as_ref().map(|g| avg(g)),
        gpu_p90,
        vram_p90_pct: vram_p90,
        ram_p90,
        ended_at: chrono::Utc::now().to_rfc3339(),
        series: downsample(s, 90),
    }
}

// ───────────────────────────── amostragem ─────────────────────────────

#[cfg(windows)]
mod cpu {
    use windows::core::{w, PCSTR};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ProcPerf {
        idle: i64,
        kernel: i64,
        user: i64,
        dpc: i64,
        interrupt: i64,
        interrupt_count: u32,
    }

    fn read() -> Option<Vec<ProcPerf>> {
        type F = unsafe extern "system" fn(u32, *mut core::ffi::c_void, u32, *mut u32) -> i32;
        unsafe {
            let h = GetModuleHandleW(w!("ntdll.dll")).ok()?;
            let p = GetProcAddress(h, PCSTR(b"NtQuerySystemInformation\0".as_ptr()))?;
            let f: F = std::mem::transmute(p);
            let mut buf = vec![ProcPerf::default(); 256];
            let mut ret = 0u32;
            // 8 = SystemProcessorPerformanceInformation
            let st = f(8, buf.as_mut_ptr() as *mut _, (buf.len() * std::mem::size_of::<ProcPerf>()) as u32, &mut ret);
            if st < 0 {
                return None;
            }
            buf.truncate(ret as usize / std::mem::size_of::<ProcPerf>());
            Some(buf)
        }
    }

    pub struct CpuSampler(Option<Vec<ProcPerf>>);
    impl CpuSampler {
        pub fn new() -> Self {
            Self(read())
        }
        /// (carga total %, carga do núcleo mais ocupado %) desde a última chamada.
        pub fn tick(&mut self) -> Option<(f64, f64)> {
            let now = read()?;
            let prev = self.0.replace(now.clone())?;
            let (mut tot_busy, mut tot_all, mut core_max) = (0f64, 0f64, 0f64);
            for (a, b) in prev.iter().zip(now.iter()) {
                let total = ((b.kernel + b.user) - (a.kernel + a.user)) as f64; // kernel inclui idle
                let idle = (b.idle - a.idle) as f64;
                if total <= 0.0 {
                    continue;
                }
                let busy = ((total - idle) / total * 100.0).clamp(0.0, 100.0);
                tot_busy += total - idle;
                tot_all += total;
                core_max = core_max.max(busy);
            }
            (tot_all > 0.0).then(|| ((tot_busy / tot_all * 100.0).clamp(0.0, 100.0), core_max))
        }
    }
}

#[cfg(not(windows))]
mod cpu {
    pub struct CpuSampler;
    impl CpuSampler {
        pub fn new() -> Self {
            Self
        }
        pub fn tick(&mut self) -> Option<(f64, f64)> {
            None
        }
    }
}

#[cfg(windows)]
fn ram_pct() -> f64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe {
        let _ = GlobalMemoryStatusEx(&mut m);
    }
    m.dwMemoryLoad as f64
}
#[cfg(not(windows))]
fn ram_pct() -> f64 {
    0.0
}

pub struct Sampler {
    cpu: cpu::CpuSampler,
}

impl Sampler {
    pub fn new() -> Self {
        Self { cpu: cpu::CpuSampler::new() }
    }

    pub fn sample(&mut self) -> Option<Sample> {
        let (c, m) = self.cpu.tick()?;
        let hw = crate::hw_stats::get_hw_stats();
        let g = hw.gpus.iter().max_by_key(|g| g.vram_total_mb);
        Some(Sample {
            cpu: c,
            core_max: m,
            gpu: g.and_then(|g| g.load_percent),
            vram_pct: g.and_then(|g| match (g.vram_used_mb, g.vram_total_mb) {
                (Some(u), t) if t > 0 => Some(u as f64 / t as f64 * 100.0),
                _ => None,
            }),
            ram_pct: ram_pct(),
        })
    }
}

// ───────────────────────────── ficheiro e thread ─────────────────────────────

const FILE: &str = "bottleneck_last.json";

pub fn load(base: &Path) -> Option<Report> {
    std::fs::read_to_string(base.join(FILE)).ok().and_then(|s| serde_json::from_str(&s).ok())
}

fn save(base: &Path, r: &Report) {
    if let Ok(j) = serde_json::to_string_pretty(r) {
        let _ = std::fs::write(base.join(FILE), j);
    }
}

pub fn spawn(app: tauri::AppHandle, base: PathBuf) {
    use boostora_common::ipc::{IpcRequest, IpcResponse};
    use tauri::Emitter;
    std::thread::spawn(move || {
        let mut sampler = Sampler::new();
        let mut cur: Option<(String, chrono::DateTime<chrono::Utc>, Vec<Sample>)> = None;
        loop {
            // Só uma resposta do daemon decide se há sessão. Se o pipe estiver ocupado (a interface
            // também o consulta) a chamada falha: isso NÃO é o fim do jogo, tenta-se outra vez.
            let session = match crate::ipc_client::send_ipc_request(&IpcRequest::GetStatus) {
                Ok(IpcResponse::Status { data }) => data.active_session.map(|s| (s.game_name, s.started_at)),
                _ => {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
            };
            match (&mut cur, session) {
                (None, Some((name, at))) => {
                    sampler = Sampler::new();
                    cur = Some((name, at, Vec::new()));
                }
                (Some((_, _, v)), Some(_)) => {
                    if let Some(s) = sampler.sample() {
                        v.push(s);
                    }
                }
                (Some((name, at, v)), None) => {
                    let secs = (chrono::Utc::now() - *at).num_seconds().max(0) as u64;
                    let r = analyze(name, secs, v);
                    save(&base, &r);
                    let _ = app.emit("bottleneck-ready", r.verdict.clone());
                    cur = None;
                }
                (None, None) => {}
            }
            std::thread::sleep(std::time::Duration::from_millis(if cur.is_some() { 2000 } else { 5000 }));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(n: usize, cpu: f64, core: f64, gpu: Option<f64>, vram: Option<f64>, ram: f64) -> Vec<Sample> {
        (0..n).map(|_| Sample { cpu, core_max: core, gpu, vram_pct: vram, ram_pct: ram }).collect()
    }

    #[test]
    fn verdicts() {
        assert_eq!(analyze("g", 600, &mk(100, 40.0, 60.0, Some(98.0), Some(70.0), 60.0)).verdict, "gpu");
        assert_eq!(analyze("g", 600, &mk(100, 45.0, 99.0, Some(60.0), Some(50.0), 60.0)).verdict, "cpu_single");
        assert_eq!(analyze("g", 600, &mk(100, 95.0, 100.0, Some(60.0), Some(50.0), 60.0)).verdict, "cpu_all");
        assert_eq!(analyze("g", 600, &mk(100, 40.0, 60.0, Some(50.0), Some(97.0), 60.0)).verdict, "vram");
        assert_eq!(analyze("g", 600, &mk(100, 40.0, 60.0, Some(50.0), Some(50.0), 95.0)).verdict, "ram");
        assert_eq!(analyze("g", 600, &mk(100, 30.0, 50.0, Some(55.0), Some(40.0), 50.0)).verdict, "none");
        // sem GPU medida: o CPU decide
        assert_eq!(analyze("g", 600, &mk(100, 30.0, 97.0, None, None, 50.0)).verdict, "cpu_single");
    }

    #[test]
    fn short_sessions_and_warmup_are_not_judged() {
        assert_eq!(analyze("g", 30, &mk(10, 99.0, 99.0, Some(99.0), None, 50.0)).verdict, "short");
        // o arranque (5 amostras a 100%) não conta
        let mut v = mk(5, 100.0, 100.0, Some(100.0), None, 50.0);
        v.extend(mk(40, 30.0, 40.0, Some(40.0), None, 50.0));
        assert_eq!(analyze("g", 90, &v).verdict, "none");
    }

    #[test]
    fn percentile_is_robust_to_spikes() {
        let mut v: Vec<f64> = vec![50.0; 95];
        v.extend(vec![100.0; 5]);
        assert_eq!(percentile(&v, 0.9), 50.0);
    }

    #[cfg(windows)]
    #[test]
    fn real_sampler_reads_this_pc() {
        let mut s = Sampler::new();
        std::thread::sleep(std::time::Duration::from_millis(600));
        let a = s.sample().expect("sample");
        println!("{a:?}");
        assert!(a.cpu >= 0.0 && a.cpu <= 100.0 && a.core_max >= a.cpu - 1.0 && a.ram_pct > 0.0);
    }
}
