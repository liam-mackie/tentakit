//! Real-model proof for the enriched `ask` flow. Loads the built-in
//! Qwen2.5-0.5B and answers a few questions two ways: the bare path
//! (`Provider::ask`, no guidance or facts) and the enriched path
//! (`build_ask` + `Provider::ask_with`). The point is to show the injected
//! facts get *used* — the raw prose quality of a 0.5B model is beside the point.
//!
//!   TENTAKIT_MODELS_DIR=/path/to/models cargo run -p tentakit-core --example ask

use tentakit_core::ai::{build_ask, now, Builtin, Provider};
use tentakit_core::Registry;

// A JWT whose payload carries exp = 1893456000 (2030-01-01) and iat = 2024-01-01.
const JWT: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIEV4YW1wbGUiLCJpYXQiOjE3MDQwNjcyMDAsImV4cCI6MTg5MzQ1NjAwMH0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";

fn main() {
    let Ok(dir) = std::env::var("TENTAKIT_MODELS_DIR") else {
        eprintln!("set TENTAKIT_MODELS_DIR to run this example");
        return;
    };
    if !Builtin::is_ready(&dir) {
        eprintln!("model not present in {dir}; run the `classify` example first to download it");
        return;
    }

    let registry = Registry::with_builtins();
    let provider = Builtin::new(&dir);

    // (label, question, input-to-reason-about)
    let cases = [
        ("current time (no input)", "what is the current date and time?", ""),
        ("jwt expiry", "when does this token expire?", JWT),
        ("capabilities", "what can you do?", ""),
    ];

    for (label, question, input) in cases {
        println!("\n================ {label} ================");
        println!("Q: {question}");
        if !input.is_empty() {
            println!("input: {}", &input[..input.len().min(60)]);
        }

        // BEFORE: the bare path — no system guidance, no pre-computed facts.
        let before = provider.ask(question, input);
        println!("\n--- BEFORE (bare ask) ---\n{}", show(before));

        // AFTER: enriched with the system prompt + context block.
        let req = build_ask(input, &registry, now());
        let after = provider.ask_with(&req.system, question, &req.context);
        println!("\n--- AFTER (enriched ask_with) ---\n{}", show(after));
    }

    // Show what the model is actually handed for the headline case.
    let req = build_ask("", &registry, now());
    println!("\n================ context sent (current-time case) ================");
    println!("[system]\n{}\n\n[context]\n{}", req.system, req.context);
}

fn show(r: Result<String, tentakit_core::ai::AiError>) -> String {
    match r {
        Ok(s) => s,
        Err(e) => format!("<error: {e}>"),
    }
}
