//! Post-Session Telemetry Analyzer.

use chrono::Utc;
use boostora_common::ipc::{
    AiDiagnosticReport, AiRecommendation, RecommendationSeverity, SessionSummary,
};

pub fn analyze_session(session: &SessionSummary, engine_mode: &str) -> AiDiagnosticReport {
    let mut recommendations = Vec::new();

    if session.background_processes_moved.len() >= 5 {
        recommendations.push(AiRecommendation {
            title: "High number of background processes detected".into(),
            severity: RecommendationSeverity::Medium,
            category: "Background".into(),
            current_value: Some(format!("{} processos", session.background_processes_moved.len())),
            recommended_value: Some("Close unused browser tabs".into()),
            explanation: format!(
                "Boostora isolated {} background processes ({}). Closing RAM-heavy apps reduces L3 cache pressure.",
                session.background_processes_moved.len(),
                session
                    .background_processes_moved
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    } else {
        recommendations.push(AiRecommendation {
            title: "Background process isolation is healthy".into(),
            severity: RecommendationSeverity::Info,
            category: "Background".into(),
            current_value: Some(format!("{} processos", session.background_processes_moved.len())),
            recommended_value: None,
            explanation: "Little background-process interference during the session.".into(),
        });
    }

    match session.timer_resolution_ms {
        Some(ms) if ms <= 0.5 => {
            recommendations.push(AiRecommendation {
                title: "Ultra-low timer resolution (0.5 ms)".into(),
                severity: RecommendationSeverity::Info,
                category: "Latency".into(),
                current_value: Some(format!("{ms:.1} ms")),
                recommended_value: Some("0.5 ms".into()),
                explanation: "Great for competitive games. Reverted automatically when the game exits.".into(),
            });
        }
        Some(ms) => {
            recommendations.push(AiRecommendation {
                title: "Consider a 0.5 ms timer for competitive games".into(),
                severity: RecommendationSeverity::Low,
                category: "Latency".into(),
                current_value: Some(format!("{ms:.1} ms")),
                recommended_value: Some("0.5 ms (opcional)".into()),
                explanation: "1.0 ms is excellent for simulators and stability; 0.5 ms can slightly reduce input jitter in competitive titles.".into(),
            });
        }
        None => {
            recommendations.push(AiRecommendation {
                title: "Timer resolution was not enabled".into(),
                severity: RecommendationSeverity::Medium,
                category: "Latency".into(),
                current_value: Some("Windows default (~15.6 ms)".into()),
                recommended_value: Some("1.0 ms ou 0.5 ms".into()),
                explanation: "Enabling enable_timer_resolution in the profile improves frame-pacing consistency.".into(),
            });
        }
    }

    if !session.power_plan_switched {
        recommendations.push(AiRecommendation {
            title: "Power plan not switched".into(),
            severity: RecommendationSeverity::Low,
            category: "Energia".into(),
            current_value: Some("Inalterado".into()),
            recommended_value: Some("High Performance".into()),
            explanation: "Make sure Windows is already on High Performance, or that the plan exists on this system, to avoid aggressive core parking.".into(),
        });
    }

    let summary = format!(
        "Session of {} analyzed ({}s long, daemon RAM peak: {:.1} MB, {} processes isolated).",
        session.game_name,
        session.duration_secs,
        session.peak_daemon_ram_kb as f64 / 1024.0,
        session.background_processes_moved.len()
    );

    AiDiagnosticReport {
        generated_at: Utc::now(),
        engine_mode: engine_mode.to_string(),
        target_game: session.game_name.clone(),
        summary,
        recommendations,
    }
}
