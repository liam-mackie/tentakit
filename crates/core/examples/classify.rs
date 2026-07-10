//! Real-model proof for the built-in AI provider. Set TENTAKIT_MODELS_DIR to a
//! directory to hold the ~400MB model; the example downloads it if missing,
//! then classifies. Default run classifies a few sample inputs; pass `--eval`
//! to run a scored battery of human-phrased cases.
//!
//!   TENTAKIT_MODELS_DIR=/path/to/models cargo run -p tentakit-core --example classify
//!   TENTAKIT_MODELS_DIR=/path/to/models cargo run -p tentakit-core --example classify -- --eval

use std::time::Instant;
use tentakit_core::ai::{download, Builtin, Provider};
use tentakit_core::Registry;

fn main() {
    let Ok(dir) = std::env::var("TENTAKIT_MODELS_DIR") else {
        eprintln!("set TENTAKIT_MODELS_DIR to run this example");
        return;
    };

    if !Builtin::is_ready(&dir) {
        eprintln!("downloading model + tokenizer into {dir} ...");
        let last = std::cell::Cell::new(0u64);
        let res = download::download_all(&dir, |asset, done, total| {
            // Log roughly every 25MB so this isn't a screenful.
            if done.saturating_sub(last.get()) > 25 * 1024 * 1024 || done == total.unwrap_or(0) {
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

    // Build the tool catalogue straight from the registry the app uses.
    let registry = Registry::with_builtins();
    let tools: Vec<(&str, &str, &str)> =
        registry.all().iter().map(|t| (t.id(), t.name(), t.description())).collect();

    let provider = Builtin::new(&dir);

    if std::env::args().any(|a| a == "--eval") {
        run_eval(&provider, &tools);
    } else {
        run_samples(&provider, &tools);
    }
}

fn run_samples(provider: &Builtin, tools: &[(&str, &str, &str)]) {
    let samples = [
        "SGVsbG8gd29ybGQsIHRoaXMgaXMgYSBiYXNlNjQgZW5jb2RlZCBzdHJpbmcu",
        "select * from users where created_at > 1716239022",
        "my name is jean-pierre and I'd like my name formatted properly",
        "{\"broken\": json",
    ];
    let mut first = true;
    for input in samples {
        let start = Instant::now();
        let result = provider.classify(input, tools);
        let elapsed = start.elapsed();
        let phase = if first { "cold (incl. load)" } else { "warm" };
        first = false;
        match result {
            Ok(hits) => {
                let pick = hits.first().map(|s| s.tool_id.as_str()).unwrap_or("<none>");
                println!(
                    "[{phase}] {elapsed:?} device={} pick={pick}\n    input: {input}",
                    provider.device_label().unwrap_or("?"),
                );
            }
            Err(e) => println!("[{phase}] error: {e}\n    input: {input}"),
        }
    }
}

/// Human-phrased cases: a fuzzy positive for each tool plus should-be-none prose,
/// SQL, code, and lorem. `None` expects an empty result.
const BATTERY: &[(&str, Option<&str>)] = &[
    ("what's inside this jwt token", Some("jwt.decode")),
    ("can you format this json nicely for me", Some("json.format")),
    ("decode this from base64 for me please", Some("base64")),
    ("decode these percent-encoded url characters", Some("url")),
    ("generate a random unique identifier", Some("uuid.generate")),
    ("compute the sha-256 hash of this text", Some("hash")),
    ("what time is 1716239022", Some("time.convert")),
    ("make this kebab-case", Some("case.convert")),
    ("convert 1716239022 to a human readable date", Some("time.convert")),
    ("change myVariableName to snake case", Some("case.convert")),
    ("the quick brown fox jumps over the lazy dog", None),
    ("select * from users where created_at > 1716239022", None),
    ("function add(a, b) { return a + b; }", None),
    ("Lorem ipsum dolor sit amet, consectetur adipiscing elit", None),
    ("what's the weather like today", None),
];

fn run_eval(provider: &Builtin, tools: &[(&str, &str, &str)]) {
    let mut passed = 0usize;
    let mut none_violations = 0usize;
    println!("{:<8} {:>7}  {:<14} {:<14} input", "result", "ms", "expected", "predicted");

    for (i, (input, expected)) in BATTERY.iter().enumerate() {
        let start = Instant::now();
        let hits = provider.classify(input, tools).unwrap_or_default();
        let ms = start.elapsed().as_millis();
        // Skip counting the first call's model-load time in the pass/fail table.
        let load_note = if i == 0 { " (incl. load)" } else { "" };

        let predicted = hits.first().map(|s| s.tool_id.clone());
        let conf = hits.first().map(|s| s.confidence).unwrap_or(0.0);
        let ok = predicted.as_deref() == *expected;
        if ok {
            passed += 1;
        }
        if expected.is_none() && predicted.is_some() {
            none_violations += 1;
        }

        let pred_str = match &predicted {
            Some(id) => format!("{id} ({conf:.2})"),
            None => "<none>".to_string(),
        };
        println!(
            "{:<8} {:>7}  {:<14} {:<14} {}{}",
            if ok { "PASS" } else { "FAIL" },
            ms,
            expected.unwrap_or("<none>"),
            pred_str,
            input,
            load_note,
        );
    }

    println!(
        "\n{passed}/{} correct; {none_violations} confident wrong pick(s) on none-cases  (device={})",
        BATTERY.len(),
        provider.device_label().unwrap_or("?"),
    );
}
