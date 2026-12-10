//! Ollama integration (local LLM server on 127.0.0.1:11434).
//!
//! Everything stays on this PC: requests only go to the local Ollama server. The model is
//! unloaded right after each answer (`keep_alive: 0`) so it never keeps RAM/VRAM while gaming.

use boostora_common::ipc::AiDiagnosticReport;
use serde::{Deserialize, Serialize};
use std::io::BufRead;
use std::path::PathBuf;
use std::time::Duration;

pub const HOST: &str = "http://127.0.0.1:11434";
/// Built-in default: small, fast and fine for short diagnostic summaries.
pub const DEFAULT_MODEL: &str = "llama3.2:3b";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledModel {
    pub name: String,
    pub size_gb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullProgress {
    pub model: String,
    pub status: String,
    pub completed: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OllamaStatus {
    pub installed: bool,
    pub running: bool,
    pub exe_path: Option<String>,
    pub models: Vec<InstalledModel>,
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(2))
        .timeout(timeout)
        .build()
}

/// `ollama.exe` from the default per-user install or from PATH.
pub fn ollama_exe() -> Option<PathBuf> {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("Programs").join("Ollama").join("ollama.exe");
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join("ollama.exe");
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

pub fn is_running() -> bool {
    agent(Duration::from_secs(2)).get(&format!("{HOST}/api/version")).call().is_ok()
}

/// Starts `ollama serve` hidden and waits until it answers (up to ~12 s).
pub fn start_server() -> Result<(), String> {
    if is_running() {
        return Ok(());
    }
    let exe = ollama_exe().ok_or("Ollama is not installed.")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("serve").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000 | 0x0000_0008); // CREATE_NO_WINDOW | DETACHED_PROCESS
    }
    cmd.spawn().map_err(|e| format!("Could not start Ollama: {e}"))?;
    for _ in 0..24 {
        std::thread::sleep(Duration::from_millis(500));
        if is_running() {
            return Ok(());
        }
    }
    Err("Ollama did not start in time.".into())
}

pub fn list_models() -> Result<Vec<InstalledModel>, String> {
    #[derive(Deserialize)]
    struct Tags {
        models: Vec<Tag>,
    }
    #[derive(Deserialize)]
    struct Tag {
        name: String,
        size: u64,
    }
    let tags: Tags = agent(Duration::from_secs(5))
        .get(&format!("{HOST}/api/tags"))
        .call()
        .map_err(|e| e.to_string())?
        .into_json()
        .map_err(|e| e.to_string())?;
    Ok(tags
        .models
        .into_iter()
        .map(|t| InstalledModel { name: t.name, size_gb: (t.size as f64 / 1e9 * 10.0).round() / 10.0 })
        .collect())
}

pub fn status() -> OllamaStatus {
    let exe = ollama_exe();
    let running = is_running();
    OllamaStatus {
        installed: exe.is_some(),
        running,
        exe_path: exe.map(|p| p.display().to_string()),
        models: if running { list_models().unwrap_or_default() } else { Vec::new() },
    }
}

/// Downloads a model, calling `on_progress` for each status line (NDJSON stream).
pub fn pull(model: &str, mut on_progress: impl FnMut(PullProgress)) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Line {
        #[serde(default)]
        status: String,
        #[serde(default)]
        completed: u64,
        #[serde(default)]
        total: u64,
        #[serde(default)]
        error: Option<String>,
    }
    let resp = agent(Duration::from_secs(60 * 60 * 6))
        .post(&format!("{HOST}/api/pull"))
        .send_json(serde_json::json!({ "model": model, "stream": true }))
        .map_err(|e| e.to_string())?;
    for line in std::io::BufReader::new(resp.into_reader()).lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let l: Line = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if let Some(err) = l.error {
            return Err(err);
        }
        on_progress(PullProgress { model: model.to_string(), status: l.status, completed: l.completed, total: l.total });
    }
    Ok(())
}

pub fn delete_model(model: &str) -> Result<(), String> {
    agent(Duration::from_secs(30))
        .delete(&format!("{HOST}/api/delete"))
        .send_json(serde_json::json!({ "model": model }))
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// One short answer. The model is unloaded afterwards (`keep_alive: 0`).
pub fn generate(model: &str, system: &str, prompt: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Out {
        response: String,
    }
    let out: Out = agent(Duration::from_secs(600))
        .post(&format!("{HOST}/api/generate"))
        .send_json(serde_json::json!({
            "model": model,
            "system": system,
            "prompt": prompt,
            "stream": false,
            "keep_alive": 0,
            "options": { "temperature": 0.3, "num_predict": 400 }
        }))
        .map_err(|e| e.to_string())?
        .into_json()
        .map_err(|e| e.to_string())?;
    Ok(out.response.trim().to_string())
}

/// System + user prompt for enriching a heuristic report. `lang`: "pt" or "en".
pub fn build_prompt(report: &AiDiagnosticReport, lang: &str) -> (String, String) {
    let language = if lang == "pt" { "European Portuguese (pt-PT)" } else { "English" };
    let system = format!(
        "You are the offline technical assistant of Boostora, a Windows game booster. \
         Reply in {language}, in at most 5 short practical points. Only use facts from the data given. \
         Never suggest DLL injection, anti-cheat bypasses or disabling security software."
    );
    let mut user = format!("Game: {}\nSummary: {}\nFindings:\n", report.target_game, report.summary);
    for r in &report.recommendations {
        user.push_str(&format!(
            "- [{}] {} (now: {}, recommended: {}): {}\n",
            r.category,
            r.title,
            r.current_value.as_deref().unwrap_or("-"),
            r.recommended_value.as_deref().unwrap_or("-"),
            r.explanation
        ));
    }
    user.push_str("\nExplain what matters most and what the user should do first.");
    (system, user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use boostora_common::ipc::{AiRecommendation, RecommendationSeverity};

    #[test]
    fn prompt_contains_the_findings_and_language() {
        let report = AiDiagnosticReport {
            generated_at: Utc::now(),
            engine_mode: "x".into(),
            target_game: "ETS2".into(),
            summary: "sum".into(),
            recommendations: vec![AiRecommendation {
                title: "Shadows".into(),
                severity: RecommendationSeverity::High,
                category: "Graphics".into(),
                current_value: Some("4".into()),
                recommended_value: Some("2".into()),
                explanation: "costly".into(),
            }],
        };
        let (sys, user) = build_prompt(&report, "pt");
        assert!(sys.contains("Portuguese"));
        assert!(user.contains("ETS2") && user.contains("Shadows") && user.contains("recommended: 2"));
        assert!(build_prompt(&report, "en").0.contains("English"));
    }

    #[test]
    fn status_and_probe_do_not_panic_without_a_server() {
        // Works whether or not Ollama is installed/running on the test machine.
        let s = status();
        assert_eq!(s.installed, s.exe_path.is_some());
        let _ = is_running();
    }
}
