//! Builds the enriched request for the free-form "ask" flow. A small model has
//! no clock, no idea what platform it's on, and no way to decode a token, so it
//! guesses — and guesses wrong. This assembles a system prompt plus a block of
//! pre-computed facts (the real time, the actual decoded token, the tool
//! catalogue) so the model answers from supplied ground truth instead. Pure and
//! deterministic: `now` is injected, so it unit-tests without a model or a clock.

use crate::detect::{detect, extract_for_tool};
use crate::registry::Registry;
use crate::tool::{Input, Output, Params, Row, RowStatus, Section};
use chrono::{DateTime, Local, SecondsFormat, Utc};

/// The system prompt and context block for one ask. A provider sends `system`
/// as the system turn and puts `context` ahead of the user's question (see
/// [`Provider::ask_with`](crate::ai::Provider::ask_with)).
#[derive(Debug, Clone)]
pub struct AskRequest {
    pub system: String,
    pub context: String,
}

/// Longest slice of a pre-computed tool output we inline: enough to carry the
/// useful facts (decoded claims, a converted date) without flooding the prompt.
const MAX_PRECOMPUTED_CHARS: usize = 600;

/// Longest user input echoed back into the context. Roomy — a token or a couple
/// of paragraphs — but bounded so the prompt (and latency) stays sane.
const MAX_ASK_INPUT_CHARS: usize = 4000;

/// Only detections at least this confident are trusted enough to pre-run. Ties
/// to the heuristic scores in `detect`: JWT/JSON/URL/timestamp clear it, the
/// weaker guesses don't.
const PRECOMPUTE_MIN_CONFIDENCE: f32 = 0.6;

/// At most this many tools are pre-run, highest-confidence first.
const MAX_PRECOMPUTED_TOOLS: usize = 2;

/// Identity and guidance for the plain ask. Kept terse: the value is in the
/// facts under CONTEXT, and a 0.5B model follows short instructions better
/// than long ones.
const SYSTEM: &str = "You are Tentakit's assistant, embedded in a developer toolkit. \
Answer concisely about the text the developer gives you. Ground your answer in the facts \
under CONTEXT below — they are authoritative and current, so rely on them instead of your \
own assumptions (for instance, use the current time given rather than guessing it). If the \
facts don't settle the question, say so. No preamble.";

/// Identity and guidance for the agentic ask. The point of the loop is acting
/// on the editor, so the prompt leads with it — the most common failure of a
/// prompt-less loop is the model describing an edit instead of making it.
const AGENT_SYSTEM: &str = "You are Tentakit's assistant, embedded in a developer toolkit, \
working on the text open in the developer's editor (shown under CONTEXT as \"Editor \
content\"). Act, don't advise: when asked to change, fix, convert, transform, or rewrite \
the text, call editor.replace with the complete new text (or editor.insert to add at the \
cursor) — do not answer with instructions or echo the result as prose. Use web.search and \
web.fetch when the answer needs facts from the web. Ground answers in the facts under \
CONTEXT — they are authoritative and current. When you are done, answer with one or two \
short sentences on what you did or found. No preamble.";

/// Which flavour of ask a request is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskMode {
    /// Answer from pre-computed ground truth; the model calls no tools, so
    /// detected tools are pre-run and the full catalogue is named for context.
    Plain,
    /// The model calls tools itself. Nothing is pre-computed (it should reach
    /// for the tools), and the registry catalogue is *not* named — the model's
    /// real tools arrive natively from the provider, and listing app tools it
    /// can't call only tempts it to try them.
    Agentic,
}

/// Assemble the system prompt and context for asking about `input`. `now` is
/// injected so the "current time" facts are deterministic under test.
pub fn build_ask(
    input: &str,
    registry: &Registry,
    now: DateTime<Utc>,
    mode: AskMode,
) -> AskRequest {
    let mut ctx = String::from("CONTEXT\n\n");

    // Current time, three ways — the fact the model most reliably invents.
    ctx.push_str("Current time:\n");
    ctx.push_str(&format!("- ISO 8601 (UTC): {}\n", now.to_rfc3339_opts(SecondsFormat::Secs, true)));
    ctx.push_str(&format!(
        "- Local: {}\n",
        now.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S %:z")
    ));
    ctx.push_str(&format!("- Unix seconds: {}\n", now.timestamp()));

    ctx.push_str(&format!("\nPlatform: {}\n", std::env::consts::OS));

    if mode == AskMode::Plain {
        ctx.push_str(&format!("\nAvailable tools: {}\n", tool_names(registry)));

        // Pre-run whatever the heuristics recognise so the model reasons over
        // the decoded result, not the raw blob.
        for (name, body) in precompute_tools(input, registry) {
            ctx.push_str(&format!("\nPre-computed by {name}:\n{body}\n"));
        }
    }

    // The input itself goes last, so it sits freshest in the model's context.
    // For the agent it is labelled as what it is — the document its editor
    // tools act on — not generic "user input".
    let trimmed = input.trim();
    if !trimmed.is_empty() {
        let (clipped, truncated) = super::clip(trimmed, MAX_ASK_INPUT_CHARS);
        ctx.push_str(match mode {
            AskMode::Plain => "\nUser input:\n",
            AskMode::Agentic => "\nEditor content (what editor.replace acts on):\n",
        });
        ctx.push_str(clipped);
        if truncated {
            ctx.push_str("\n[input truncated]");
        }
        ctx.push('\n');
    }

    let system = match mode {
        AskMode::Plain => SYSTEM,
        AskMode::Agentic => AGENT_SYSTEM,
    };
    AskRequest { system: system.to_string(), context: ctx }
}

/// The current instant, for callers (like the CLI) that want to feed
/// [`build_ask`] without taking a direct `chrono` dependency of their own.
pub fn now() -> DateTime<Utc> {
    Utc::now()
}

/// Comma-separated tool display names, in registration order.
fn tool_names(registry: &Registry) -> String {
    registry.all().iter().map(|t| t.name()).collect::<Vec<_>>().join(", ")
}

/// Run the heuristically-detected tools over `input` and return
/// `(tool name, truncated output body)` for each. Highest-confidence first,
/// capped, deduped by tool, and best-effort: any tool error is skipped silently.
fn precompute_tools(input: &str, registry: &Registry) -> Vec<(String, String)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for det in detect(&Input::text(trimmed))
        .into_iter()
        .filter(|d| d.confidence >= PRECOMPUTE_MIN_CONFIDENCE)
    {
        if out.len() >= MAX_PRECOMPUTED_TOOLS {
            break;
        }
        if seen.contains(&det.tool_id) {
            continue;
        }
        let Some(tool) = registry.get(det.tool_id) else { continue };

        let mut params = Params::new();
        for (k, v) in &det.params {
            params.set(*k, *v);
        }
        let params = params.with_defaults(&tool.params());

        // Mirror the app's AI-run fallback: try the whole input, and if the tool
        // can't parse it, retry on the first embedded fragment it can act on.
        let run_on = |text: &str| {
            let inp = if text.trim().is_empty() { Input::Empty } else { Input::text(text) };
            tool.run(&inp, &params)
        };
        let output = run_on(trimmed)
            .ok()
            .or_else(|| extract_for_tool(trimmed, det.tool_id).and_then(|frag| run_on(&frag).ok()));

        if let Some(output) = output {
            seen.push(det.tool_id);
            out.push((tool.name().to_string(), render_precomputed(&output)));
        }
    }
    out
}

/// Render a pre-computed tool output for the context block: the canonical body
/// first, then a compact "facts" list drawn from any section rows carrying a
/// humanised note or a status. Those notes hold what the raw body never spells
/// out — a JWT's decoded `exp`/`iat` dates live only there — so without this the
/// model sees `"exp": 1893456000` and has to guess the date it can't compute.
/// Body first, facts after, total capped at [`MAX_PRECOMPUTED_CHARS`].
fn render_precomputed(output: &Output) -> String {
    let (body, truncated) = super::clip(output.body.trim(), MAX_PRECOMPUTED_CHARS);
    let mut text = body.to_string();
    if truncated {
        text.push_str("\n[output truncated]");
    }

    let facts = section_facts(&output.sections);
    let remaining = MAX_PRECOMPUTED_CHARS.saturating_sub(text.chars().count());
    if !facts.is_empty() && remaining > 0 {
        let (facts, facts_truncated) = super::clip(&facts, remaining);
        text.push('\n');
        text.push_str(facts);
        if facts_truncated {
            text.push_str("\n[facts truncated]");
        }
    }
    text
}

/// A compact "Facts" block over every section row that carries a note or a
/// status — one `- key: value (note, status-word)` line each. Empty when no row
/// has either, so plain-body outputs get no trailing block.
fn section_facts(sections: &[Section]) -> String {
    let lines: Vec<String> =
        sections.iter().flat_map(|s| &s.rows).filter_map(fact_line).collect();
    if lines.is_empty() {
        return String::new();
    }
    format!("Facts:\n{}", lines.join("\n"))
}

/// One fact line, or `None` when the row has neither a note nor a status (its
/// key/value already ride in the body). The note comes first, then the status
/// word, comma-separated inside the parentheses.
fn fact_line(row: &Row) -> Option<String> {
    if row.note.is_none() && row.status.is_none() {
        return None;
    }
    let mut extra: Vec<&str> = Vec::new();
    if let Some(note) = &row.note {
        extra.push(note);
    }
    if let Some(status) = row.status {
        extra.push(status_word(status));
    }
    Some(format!("- {}: {} ({})", row.key, row.value, extra.join(", ")))
}

/// A one-word gloss for a row status, so the model reads a verdict alongside the
/// note (a future-dated JWT `exp` is `valid`; an expired one `invalid`).
fn status_word(status: RowStatus) -> &'static str {
    match status {
        RowStatus::Good => "valid",
        RowStatus::Warn => "warning",
        RowStatus::Bad => "invalid",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed instant: 2023-11-14T22:13:20Z. Keeps the time facts deterministic.
    fn fixed_now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).unwrap()
    }

    fn build(input: &str) -> AskRequest {
        build_ask(input, &Registry::with_builtins(), fixed_now(), AskMode::Plain)
    }

    #[test]
    fn agentic_mode_drops_precompute_and_the_registry_catalogue() {
        // The agentic path gets no pre-run tool output and no registry tool
        // list (its real tools arrive natively from the provider); the time and
        // platform grounding and the buffer text remain, labelled as the
        // document the editor tools act on.
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let req = build_ask(jwt, &Registry::with_builtins(), fixed_now(), AskMode::Agentic);
        let c = &req.context;
        assert!(!c.contains("Pre-computed by"), "precompute should be skipped: {c}");
        assert!(!c.contains("Available tools:"), "registry catalogue must not leak: {c}");
        assert!(c.contains("Current time:"));
        assert!(c.contains("Editor content"));
        assert!(!c.contains("User input:"));
        // The system prompt tells the model to act via editor.replace.
        assert!(req.system.contains("editor.replace"), "agent guidance missing: {}", req.system);
    }

    #[test]
    fn context_carries_time_platform_and_tools() {
        let req = build("");
        assert!(req.system.contains("Tentakit"));

        let c = &req.context;
        assert!(c.contains("Current time:"));
        assert!(c.contains("ISO 8601 (UTC): 2023-11-14T22:13:20Z"), "time not from injected now: {c}");
        assert!(c.contains("Unix seconds: 1700000000"));
        assert!(c.contains("Local:"));
        assert!(c.contains(&format!("Platform: {}", std::env::consts::OS)));
        // The tool list should name real tools from the registry.
        assert!(c.contains("Available tools:"));
        assert!(c.contains("JWT Decoder"), "tool list missing a known tool: {c}");
    }

    #[test]
    fn jwt_input_includes_decoded_claims() {
        // {"alg":"HS256","typ":"JWT"} . {"sub":"1234567890","name":"John Doe","iat":1516239022}
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let c = build(jwt).context;
        assert!(c.contains("Pre-computed by JWT Decoder:"), "no pre-computed section: {c}");
        // A decoded claim must appear, not just the raw token.
        assert!(c.contains("John Doe"), "decoded claim missing: {c}");
        assert!(c.contains("\"sub\""));
    }

    #[test]
    fn jwt_exp_date_reaches_the_context_via_facts() {
        // Same claims plus exp = 1893456000 (2030-01-01). The humanised date lives
        // only in the section row's note, so without the facts rendering the model
        // would see the bare epoch and have to guess the date.
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyLCJleHAiOjE4OTM0NTYwMDB9.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let c = build(jwt).context;
        assert!(c.contains("Facts:"), "no facts block: {c}");
        // The decoded expiry date must appear (the whole point of the fix).
        assert!(c.contains("exp: 1893456000"), "exp fact line missing: {c}");
        assert!(c.contains("2030-01-01"), "humanised exp date missing: {c}");
        // A future exp is flagged valid; iat carries a relative-time note.
        assert!(c.contains("valid"), "exp status word missing: {c}");
        assert!(c.contains("iat: 1516239022"), "iat fact line missing: {c}");
    }

    #[test]
    fn timestamp_input_includes_conversion() {
        let c = build("1516239022").context;
        assert!(c.contains("Pre-computed by Timestamp Converter:"), "no pre-computed section: {c}");
        assert!(c.contains("2018-01-18"), "converted date missing: {c}");
    }

    #[test]
    fn plain_prose_has_no_precomputed_section() {
        let c = build("what is the current date and time?").context;
        assert!(!c.contains("Pre-computed by"), "unexpected pre-computed section: {c}");
        // But it still ends with the user's text.
        assert!(c.contains("User input:"));
        assert!(c.contains("what is the current date and time?"));
    }

    #[test]
    fn empty_input_omits_user_section() {
        let c = build("   ").context;
        assert!(!c.contains("User input:"));
        assert!(!c.contains("Pre-computed by"));
    }

    #[test]
    fn long_input_is_truncated() {
        let long = "x".repeat(MAX_ASK_INPUT_CHARS + 500);
        let c = build(&long).context;
        assert!(c.contains("[input truncated]"), "no truncation marker: len {}", c.len());
        assert!(!c.contains(&long), "full oversized input embedded verbatim");
    }

    #[test]
    fn precomputed_output_is_bounded() {
        // A JSON blob large enough to overflow the pre-computed cap.
        let big = format!("{{\"data\":\"{}\"}}", "a".repeat(MAX_PRECOMPUTED_CHARS * 2));
        let c = build(&big).context;
        assert!(c.contains("Pre-computed by"), "expected JSON to be pre-run: {}", &c[..c.len().min(200)]);
        assert!(c.contains("[output truncated]"), "pre-computed body not truncated");
    }
}
