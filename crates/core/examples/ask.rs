//! Real-model proof for the enriched `ask` flow. Loads a built-in model and
//! answers a few questions two ways: the bare path (`Provider::ask`, no guidance
//! or facts) and the enriched path (`build_ask` + `Provider::ask_with`). The
//! point is to show the injected facts get *used*, and to compare answer quality
//! across models.
//!
//! Pass a catalogue model id to pick the ask model (default: the bundled 0.5B);
//! the example downloads it if missing. Classification is always the 0.5B, so
//! this only ever fetches the model you name.
//!
//!   TENTAKIT_MODELS_DIR=/path cargo run -p tentakit-core --example ask
//!   TENTAKIT_MODELS_DIR=/path cargo run -p tentakit-core --example ask -- qwen2.5-coder-3b-instruct

use std::time::Instant;
use tentakit_core::ai::{build_ask, catalog, download, now, Builtin, ModelSpec, Provider};
use tentakit_core::Registry;

// A JWT whose payload carries exp = 1893456000 (2030-01-01) and iat = 2024-01-01.
const JWT: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIEV4YW1wbGUiLCJpYXQiOjE3MDQwNjcyMDAsImV4cCI6MTg5MzQ1NjAwMH0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";

fn main() {
    let Ok(dir) = std::env::var("TENTAKIT_MODELS_DIR") else {
        eprintln!("set TENTAKIT_MODELS_DIR to run this example");
        return;
    };

    // The ask model to exercise: the first CLI arg, else the default (0.5B).
    let spec: &ModelSpec = match std::env::args().nth(1) {
        Some(id) => ModelSpec::by_id(&id),
        None => catalog::DEFAULT_ASK,
    };
    println!("ask model: {} ({})  approx {} MB", spec.label, spec.id, spec.approx_download_bytes >> 20);

    if !download::is_ready(spec, &dir) {
        eprintln!("downloading {} into {dir} ...", spec.id);
        let last = std::cell::Cell::new(0u64);
        let res = download::download(spec, &dir, |asset, done, total| {
            if done.saturating_sub(last.get()) > 50 * 1024 * 1024 || done == total.unwrap_or(0) {
                last.set(done);
                match total {
                    Some(t) => eprintln!("  {asset:?}: {} / {} MB", done >> 20, t >> 20),
                    None => eprintln!("  {asset:?}: {} MB", done >> 20),
                }
            }
        });
        if let Err(e) = res {
            eprintln!("download failed: {e}");
            std::process::exit(1);
        }
    }

    let registry = Registry::with_builtins();
    let provider = Builtin::with_ask_model(&dir, spec);

    // (label, question, input-to-reason-about)
    let cases = [
        ("current time (no input)", "what is the current date and time?", ""),
        ("jwt expiry", "when does this token expire?", JWT),
        ("shell command", "what does `ls -la | wc -l` do?", ""),
        ("capabilities", "what can you do?", ""),
    ];

    let mut first = true;
    for (label, question, input) in cases {
        println!("\n================ {label} ================");
        println!("Q: {question}");
        if !input.is_empty() {
            println!("input: {}", &input[..input.len().min(60)]);
        }

        // BEFORE: the bare path — no system guidance, no pre-computed facts.
        let before = provider.ask(question, input);
        println!("\n--- BEFORE (bare ask) ---\n{}", show(&before));

        // AFTER: enriched with the system prompt + context block. Timed, so the
        // first (cold) call shows load latency and later calls show warm speed.
        let req = build_ask(input, &registry, now());
        let start = Instant::now();
        let after = provider.ask_with(&req.system, question, &req.context);
        let elapsed = start.elapsed();
        println!("\n--- AFTER (enriched ask_with) ---\n{}", show(&after));

        let phase = if first { "cold (incl. load)" } else { "warm" };
        first = false;
        if let Ok(text) = &after {
            let toks = approx_tokens(text);
            let tps = toks as f64 / elapsed.as_secs_f64();
            println!(
                "\n[{phase}] {elapsed:?} device={} ~{toks} tokens ~{tps:.1} tok/s",
                provider.device_label().unwrap_or("?"),
            );
        } else {
            println!("\n[{phase}] {elapsed:?} device={}", provider.device_label().unwrap_or("?"));
        }
    }
}

/// A rough token count for a throughput estimate — GGUF BPE averages near four
/// characters per token for English/code, close enough for a tok/s headline.
fn approx_tokens(text: &str) -> usize {
    (text.chars().count() as f64 / 4.0).ceil() as usize
}

fn show(r: &Result<String, tentakit_core::ai::AiError>) -> String {
    match r {
        Ok(s) => s.clone(),
        Err(e) => format!("<error: {e}>"),
    }
}
