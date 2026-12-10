//! Optional Local GGUF LLM Backend (Qwen 2.5 1.5B / 3B via `llama-cpp-2`).
//!
//! Compiled when `--features llm` is enabled. Without the feature (or when no `.gguf`
//! model path is supplied), Boostora falls back seamlessly to its zero-overhead
//! deterministic offline heuristic engine.

use std::path::Path;

/// Builds a concise Qwen 2.5 ChatML prompt to enrich a diagnostic report with local LLM reasoning.
pub fn build_qwen_prompt(game_name: &str, context_summary: &str) -> String {
    format!(
        "<|im_start|>system\n\
You are the offline technical assistant of Boostora Game Booster. Answer in English, concisely (at most 4 practical points) about CPU optimization, frame pacing and game configuration, without recommending DLL injection.\n\
<|im_end|>\n\
<|im_start|>user\n\
Game: {game_name}\n\
Contexto:\n{context_summary}\n\
Write a practical summary of recommendations.\n\
<|im_end|>\n\
<|im_start|>assistant\n"
    )
}

#[cfg(feature = "llm")]
pub fn run_local_gguf_inference(model_path: &Path, prompt: &str) -> Result<String, String> {
    use llama_cpp_2::context::params::LlamaContextParams;
    use llama_cpp_2::llama_backend::LlamaBackend;
    use llama_cpp_2::llama_batch::LlamaBatch;
    use llama_cpp_2::model::params::LlamaModelParams;
    use llama_cpp_2::model::{AddBos, LlamaModel};
    use llama_cpp_2::sampling::LlamaSampler;

    if !model_path.exists() {
        return Err(format!("GGUF model not found: {}", model_path.display()));
    }

    let backend = LlamaBackend::init().map_err(|e| format!("LlamaBackend init error: {e}"))?;
    let model_params = LlamaModelParams::default();
    let model = LlamaModel::load_from_file(&backend, model_path, &model_params)
        .map_err(|e| format!("Falha ao carregar modelo GGUF: {e}"))?;

    let ctx_params = LlamaContextParams::default();
    let mut ctx = model
        .new_context(&backend, ctx_params)
        .map_err(|e| format!("Falha ao criar contexto llama.cpp: {e}"))?;

    let tokens = model
        .str_to_token(prompt, AddBos::Always)
        .map_err(|e| format!("Tokenization error: {e}"))?;

    let mut batch = LlamaBatch::new(512, 1);
    for (i, token) in tokens.iter().enumerate() {
        let is_last = i == tokens.len() - 1;
        batch
            .add(*token, i as i32, &[0], is_last)
            .map_err(|e| format!("Erro no batch: {e}"))?;
    }
    ctx.decode(&mut batch)
        .map_err(|e| format!("Erro no decode inicial: {e}"))?;

    let mut sampler = LlamaSampler::greedy();
    let mut output = String::new();
    let mut n_cur = tokens.len() as i32;
    let max_new_tokens = 192;

    for _ in 0..max_new_tokens {
        let token = sampler.sample(&ctx, batch.n_tokens() - 1);
        if model.is_eog_token(token) {
            break;
        }
        if let Ok(piece) = model.token_to_str(token, llama_cpp_2::model::Special::Tokenize) {
            output.push_str(&piece);
        }
        batch.clear();
        batch
            .add(token, n_cur, &[0], true)
            .map_err(|e| format!("Erro ao adicionar token: {e}"))?;
        n_cur += 1;
        ctx.decode(&mut batch)
            .map_err(|e| format!("Erro no decode: {e}"))?;
    }

    Ok(output.trim().to_string())
}

#[cfg(not(feature = "llm"))]
pub fn run_local_gguf_inference(_model_path: &Path, _prompt: &str) -> Result<String, String> {
    Err("GGUF support (llama-cpp-2) is not compiled into this binary. Rebuild with `--features llm` to enable local Qwen 2.5 inference.".into())
}
