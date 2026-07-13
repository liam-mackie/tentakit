//! AI providers. Heuristics (see `detect`) run first; AI handles the fuzzy
//! cases and the free-form "ask about this" flow. One trait, swappable backends:
//! a fully local `Builtin` runner (a small model bundled at the user's request),
//! an `OpenAi`-compatible chat-completions server (covering LM Studio, oMLX,
//! vLLM, and hosted OpenAI), and the native `Anthropic` Messages API.

pub mod catalog;
pub mod download;

mod anthropic;
mod builtin;
mod context;
mod remote;

pub use anthropic::Anthropic;
pub use builtin::Builtin;
pub use catalog::{ModelSpec, Role};
pub use context::{build_ask, now, AskMode, AskRequest};
pub use remote::Remote;

use std::time::Duration;

use std::path::PathBuf;
use std::sync::Once;

/// Install the process-level rustls `CryptoProvider` that our reqwest build
/// needs. We link rustls with `rustls-no-provider` + the `ring` backend (ring
/// builds with stock MSVC on Windows; the aws-lc default needs NASM/CMake), and
/// that leaves no provider installed by default — so every reqwest client in
/// this crate must call this first or client construction errors/panics with
/// "no process-level CryptoProvider installed".
///
/// Guarded by `Once` and idempotent: a repeat call is a no-op, and if some other
/// component installed a provider first, the resulting error is ignored.
pub(crate) fn ensure_tls() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("AI request failed: {0}")]
    Request(String),
    #[error("model files are missing; download them first")]
    ModelMissing,
    #[error("failed to load model: {0}")]
    Load(String),
}

/// One tool offered to the agentic `ask` loop: a name the model calls, a line of
/// guidance, and a JSON-Schema object describing its arguments. The caller builds
/// these from the registry (and the app's `web.*` / `editor.*` actions).
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub params_schema: serde_json::Value,
}

/// A tool invocation the model asked for: the tool `name` and its parsed
/// `arguments` (an object, or `Null` when the model sent nothing parseable).
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub name: String,
    pub arguments: serde_json::Value,
}

/// What running a [`ToolCall`] produced, fed back to the model as the tool turn.
/// Failures are content too — the model reads the error and can adjust or give up.
#[derive(Debug, Clone)]
pub struct ToolCallResult {
    pub content: String,
}

/// One step of the agentic loop, surfaced live so the UI can show what the
/// model is doing (its thinking, each tool call, each result) while the loop
/// runs. Providers emit these through the `events` sink of
/// [`Provider::ask_agentic`]; the final answer is still the return value.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// Reasoning the model surfaced before acting: Anthropic thinking blocks,
    /// an OpenAI-compatible server's `reasoning_content`, `<think>…</think>`
    /// spans, or plain assistant prose accompanying a tool call.
    Thinking(String),
    /// The model asked for a tool, with its arguments rendered as JSON.
    ToolCall { name: String, args: String },
    /// What the tool returned (errors included — the model reads those too).
    ToolResult { name: String, content: String },
}

/// The outcome of a successful connection test against a remote provider.
#[derive(Debug, Clone)]
pub struct PingReport {
    /// Wall-clock time from sending the request to receiving the full response.
    pub round_trip: Duration,
    /// The model id the server reported, when the response carried one.
    pub model: Option<String>,
}

/// Why a connection test failed, split so the UI can give a targeted hint
/// rather than a single opaque string.
#[derive(Debug, thiserror::Error)]
pub enum PingError {
    #[error("could not connect to the AI server (is it running, and is the URL right?)")]
    Connect,
    #[error("the AI server timed out")]
    Timeout,
    #[error("unauthorized (HTTP 401) — check the API key")]
    Unauthorized,
    #[error("not found (HTTP 404) — check the base URL")]
    NotFound,
    #[error("server returned HTTP {status}{detail}")]
    Http { status: u16, detail: String },
    #[error("could not parse the server response: {0}")]
    Parse(String),
    #[error("request failed: {0}")]
    Transport(String),
}

/// A blocking AI provider. Fine to call directly on the CLI path; the UI will
/// call these off the main thread so the event loop never stalls.
pub trait Provider: Send + Sync {
    /// Free-form generation with an explicit system prompt and a separate
    /// context block — the shape [`build_ask`] produces. `system` sets the
    /// assistant's role, `context` carries pre-computed facts, and `question`
    /// is what to answer; `system` rides in a real system turn.
    fn ask_with(&self, system: &str, question: &str, context: &str) -> Result<String, AiError>;

    /// Rank the most likely tool for `input` against the given catalogue.
    /// `tools` is `(id, name, one-line description)`. `Builtin` uses its
    /// loaded model directly.
    fn classify(
        &self,
        input: &str,
        tools: &[(&str, &str, &str)],
    ) -> Result<Vec<Suggestion>, AiError>;

    /// Answer `question` while allowed to call `tools`, driving a multi-round
    /// loop: the model requests a tool, `exec` runs it, the result feeds back,
    /// repeat up to `max_steps`, then a final answer. `exec` is the caller's
    /// executor (it runs the tool and records any side effects it wants);
    /// `events` receives each step (thinking, calls, results) as it happens so
    /// the UI can narrate the loop live.
    ///
    /// The default ignores `tools` and answers in one shot, so a provider that
    /// can't tool-call still works; `Remote`/`Anthropic` (native tool-calls)
    /// and `Builtin` (Qwen's prompted protocol on the Coder models) override it.
    #[allow(clippy::too_many_arguments)]
    fn ask_agentic(
        &self,
        system: &str,
        question: &str,
        context: &str,
        tools: &[ToolDef],
        exec: &mut dyn FnMut(&ToolCall) -> ToolCallResult,
        events: &mut dyn FnMut(AgentEvent),
        max_steps: usize,
    ) -> Result<String, AiError> {
        let _ = (tools, exec, events, max_steps);
        self.ask_with(system, question, context)
    }
}

/// Which backend answers AI queries when AI is enabled. The "off" state lives
/// app-side as the absence of a provider (see `ProviderConfig`), keeping the
/// offline principle intact: AI never runs unless the user turns it on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProviderKind {
    /// Fully local: a small model bundled at the user's request. Offline-first.
    #[default]
    Builtin,
    /// Any OpenAI-compatible chat endpoint (oMLX, LM Studio, vLLM, or hosted
    /// OpenAI).
    Remote,
    /// The Anthropic Messages API.
    Anthropic,
}

/// A fully-specified provider choice, ready to build. The app holds this as
/// `Option<ProviderConfig>`: `None` is "AI off", `Some(cfg)` an enabled provider.
#[derive(Debug, Clone)]
pub enum ProviderConfig {
    /// Built-in provider with an explicitly selected ask model. `ask_model_id`
    /// is a catalogue id (see [`ModelSpec::by_id`]); an unknown id degrades to
    /// the default. Classification always uses the 0.5B regardless.
    BuiltinAsk { models_dir: PathBuf, ask_model_id: String },
    Remote { base_url: String, model: String, api_key: Option<String> },
    Anthropic { base_url: String, model: String, api_key: String },
}

impl ProviderConfig {
    pub fn kind(&self) -> ProviderKind {
        match self {
            ProviderConfig::BuiltinAsk { .. } => ProviderKind::Builtin,
            ProviderConfig::Remote { .. } => ProviderKind::Remote,
            ProviderConfig::Anthropic { .. } => ProviderKind::Anthropic,
        }
    }

    /// Instantiate the chosen provider.
    pub fn build(self) -> Box<dyn Provider> {
        match self {
            ProviderConfig::BuiltinAsk { models_dir, ask_model_id } => {
                Box::new(Builtin::with_ask_model(models_dir, ModelSpec::by_id(&ask_model_id)))
            }
            ProviderConfig::Remote { base_url, model, api_key } => {
                Box::new(Remote::new(base_url, model, api_key))
            }
            ProviderConfig::Anthropic { base_url, model, api_key } => {
                Box::new(Anthropic::new(base_url, model, api_key))
            }
        }
    }
}

/// An AI-proposed action. Mirrors the useful fields of `detect::Detection` so
/// the app can merge AI hits into the same suggestion list the heuristics feed.
/// `tool_id` is a catalogue id the caller resolves against the registry.
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub tool_id: String,
    pub confidence: f32,
    pub label: String,
}

/// Confidence assigned to a built-in/AI pick. Below the strong heuristic scores
/// (JWT 0.95, JSON 0.90) so a confident heuristic still wins, above the weak
/// ones so AI can surface something when heuristics find nothing solid.
pub const AI_CONFIDENCE: f32 = 0.5;

/// The label shown next to an AI suggestion in the UI.
pub const AI_LABEL: &str = "AI suggestion";

/// Longest input we send to the router. Enough context to classify; short
/// enough to keep the prompt (and latency) small.
const MAX_INPUT_CHARS: usize = 800;

/// Build the router prompt: system role, the tool catalogue, the (truncated)
/// input, and a terse instruction. Pure and deterministic so it is unit-tested
/// without a model.
pub(crate) fn build_classify_prompt(input: &str, tools: &[(&str, &str, &str)]) -> String {
    // Order matters for a tiny model: the tool list comes first, the text sits
    // just above the question so it stays freshest in context, and the answer
    // cue is last and terse.
    let mut p = String::new();
    p.push_str(
        "You are a router for a developer toolkit. Choose the one tool whose job \
         best matches the text below, or answer none.\n\n",
    );
    p.push_str("Tools:\n");
    for (id, _name, description) in tools {
        p.push_str("- ");
        p.push_str(id);
        p.push_str(" — ");
        p.push_str(description);
        p.push('\n');
    }

    let (clipped, truncated) = clip(input, MAX_INPUT_CHARS);
    p.push_str("\nText:\n");
    p.push_str(clipped);
    if truncated {
        p.push_str("\n[input truncated]");
    }

    p.push_str("\n\nAnswer with only the single best tool id from the list above, or none:");
    p
}

/// Scan model output for a known tool id (first occurrence wins). Lenient by
/// design: the model may echo prose around the id. "none" or no match yields an
/// empty vec.
pub(crate) fn parse_suggestion(output: &str, tools: &[(&str, &str, &str)]) -> Vec<Suggestion> {
    let hay = output.to_lowercase();
    let mut best: Option<(usize, &str)> = None;
    for (id, _name, _description) in tools {
        let needle = id.to_lowercase();
        if let Some(pos) = hay.find(&needle)
            && best.is_none_or(|(prev, _)| pos < prev)
        {
            best = Some((pos, id));
        }
    }
    match best {
        Some((_, id)) => vec![Suggestion {
            tool_id: id.to_string(),
            confidence: AI_CONFIDENCE,
            label: AI_LABEL.to_string(),
        }],
        None => Vec::new(),
    }
}

/// Truncate `s` to at most `max` chars, returning the slice and whether it was cut.
fn clip(s: &str, max: usize) -> (&str, bool) {
    match s.char_indices().nth(max) {
        Some((byte_idx, _)) => (&s[..byte_idx], true),
        None => (s, false),
    }
}

/// The user turn for [`Provider::ask_with`]: the context block then the
/// question, so the question sits freshest. Either side may be empty.
pub(crate) fn ask_user_turn(context: &str, question: &str) -> String {
    match (context.trim().is_empty(), question.trim().is_empty()) {
        (true, _) => question.to_string(),
        (false, true) => context.to_string(),
        (false, false) => format!("{context}\n\n{question}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOOLS: &[(&str, &str, &str)] = &[
        ("base64", "Base64", "encode or decode base64"),
        ("json.format", "JSON Format", "pretty-print or validate JSON"),
        ("jwt.decode", "JWT Decode", "decode a JSON Web Token"),
        ("case.convert", "Case Convert", "change text case"),
    ];

    #[test]
    fn prompt_lists_every_tool_id() {
        let p = build_classify_prompt("hello", TOOLS);
        for (id, _, _) in TOOLS {
            assert!(p.contains(id), "prompt should mention {id}");
        }
        assert!(p.contains("hello"));
        assert!(p.to_lowercase().contains("none"));
    }

    #[test]
    fn prompt_truncates_long_input_with_note() {
        let long = "x".repeat(MAX_INPUT_CHARS + 50);
        let p = build_classify_prompt(&long, TOOLS);
        assert!(p.contains("[input truncated]"));
        // The full oversized input must not be embedded verbatim.
        assert!(!p.contains(&long));
    }

    #[test]
    fn prompt_keeps_short_input_whole() {
        let p = build_classify_prompt("short", TOOLS);
        assert!(!p.contains("[input truncated]"));
    }

    #[test]
    fn parse_exact_id() {
        let s = parse_suggestion("base64", TOOLS);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].tool_id, "base64");
        assert_eq!(s[0].label, AI_LABEL);
        assert!((s[0].confidence - AI_CONFIDENCE).abs() < f32::EPSILON);
    }

    #[test]
    fn parse_id_embedded_in_prose() {
        let s = parse_suggestion("I think the best tool is jwt.decode here.", TOOLS);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].tool_id, "jwt.decode");
    }

    #[test]
    fn parse_first_match_wins() {
        // Two ids present; the earlier one in the text is chosen.
        let s = parse_suggestion("json.format then maybe base64", TOOLS);
        assert_eq!(s[0].tool_id, "json.format");
    }

    #[test]
    fn parse_none_is_empty() {
        assert!(parse_suggestion("none", TOOLS).is_empty());
        assert!(parse_suggestion("None of these apply.", TOOLS).is_empty());
    }

    #[test]
    fn parse_unknown_is_empty() {
        assert!(parse_suggestion("regex.tester", TOOLS).is_empty());
    }

    #[test]
    fn parse_is_case_insensitive() {
        let s = parse_suggestion("BASE64", TOOLS);
        assert_eq!(s[0].tool_id, "base64");
    }

    #[test]
    fn provider_kind_default_is_builtin() {
        assert_eq!(ProviderKind::default(), ProviderKind::Builtin);
    }

    #[test]
    fn ensure_tls_is_idempotent_and_enables_client_build() {
        // Repeated calls must not panic (the install runs once, extra calls are
        // no-ops), and a blocking client builds cleanly once a provider is in.
        ensure_tls();
        ensure_tls();
        assert!(reqwest::blocking::Client::builder().build().is_ok());
    }

    #[test]
    fn ask_user_turn_orders_context_then_question() {
        assert_eq!(ask_user_turn("facts", "why?"), "facts\n\nwhy?");
        assert_eq!(ask_user_turn("", "why?"), "why?");
        assert_eq!(ask_user_turn("facts", "  "), "facts");
    }

    #[test]
    fn provider_config_maps_to_kind_and_builds() {
        let builtin_ask = ProviderConfig::BuiltinAsk {
            models_dir: "/tmp/models".into(),
            ask_model_id: "qwen2.5-coder-3b-instruct".into(),
        };
        assert_eq!(builtin_ask.kind(), ProviderKind::Builtin);
        let _: Box<dyn Provider> = builtin_ask.build();

        let remote = ProviderConfig::Remote {
            base_url: "http://localhost:1234/v1".into(),
            model: "some-model".into(),
            api_key: None,
        };
        assert_eq!(remote.kind(), ProviderKind::Remote);
        let _: Box<dyn Provider> = remote.build();
    }
}
