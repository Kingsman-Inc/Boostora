use boostora_ai::config_parser::analyze_config_content;
use boostora_ai::llm_backend::{build_qwen_prompt, run_local_gguf_inference};
use boostora_ai::telemetry_analyzer::analyze_session;
use boostora_common::ipc::SessionSummary;
use boostora_common::profile::GameProfile;
use std::fs;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "Boostora AI Sidecar (Offline Diagnostics)\n\
             Usage:\n\
               boostora-ai analyze-config <profile.toml> <game_config_file> [model.gguf]\n\
               boostora-ai analyze-session <last_session.json> [model.gguf]"
        );
        std::process::exit(1);
    }

    match args[1].as_str() {
        "analyze-config" => {
            if args.len() < 4 {
                eprintln!("Missing arguments: <profile.toml> <game_config_file>");
                std::process::exit(2);
            }
            let profile_raw = fs::read_to_string(&args[2]).unwrap_or_else(|e| {
                eprintln!("Failed to read profile: {e}");
                std::process::exit(3);
            });
            let profile = GameProfile::from_toml_str(&profile_raw).unwrap_or_else(|e| {
                eprintln!("Failed to parse profile TOML: {e}");
                std::process::exit(3);
            });
            let config_raw = fs::read_to_string(&args[3]).unwrap_or_else(|e| {
                eprintln!("Failed to read game config: {e}");
                std::process::exit(3);
            });

            let mut report =
                analyze_config_content(&profile, &config_raw, "Offline Heuristic Engine");

            if let Some(model_arg) = args.get(4) {
                let model_path = PathBuf::from(model_arg);
                let prompt = build_qwen_prompt(&profile.meta.name, &report.summary);
                if let Ok(llm_summary) = run_local_gguf_inference(&model_path, &prompt) {
                    if !llm_summary.is_empty() {
                        report.engine_mode = format!("Local GGUF ({})", model_path.display());
                        report.summary = llm_summary;
                    }
                }
            }

            println!("{}", serde_json::to_string_pretty(&report).unwrap());
        }
        "analyze-session" => {
            if args.len() < 3 {
                eprintln!("Missing argument: <last_session.json>");
                std::process::exit(2);
            }
            let session_raw = fs::read_to_string(&args[2]).unwrap_or_else(|e| {
                eprintln!("Failed to read session file: {e}");
                std::process::exit(3);
            });
            let session: SessionSummary = serde_json::from_str(&session_raw).unwrap_or_else(|e| {
                eprintln!("Failed to parse session JSON: {e}");
                std::process::exit(3);
            });

            let mut report = analyze_session(&session, "Offline Telemetry Engine");

            if let Some(model_arg) = args.get(3) {
                let model_path = PathBuf::from(model_arg);
                let prompt = build_qwen_prompt(&session.game_name, &report.summary);
                if let Ok(llm_summary) = run_local_gguf_inference(&model_path, &prompt) {
                    if !llm_summary.is_empty() {
                        report.engine_mode = format!("Local GGUF ({})", model_path.display());
                        report.summary = llm_summary;
                    }
                }
            }

            println!("{}", serde_json::to_string_pretty(&report).unwrap());
        }
        other => {
            eprintln!("Unknown command: {other}");
            std::process::exit(1);
        }
    }
}
