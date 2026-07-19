//! AI providers. Heuristics (see `detect`) run first; AI powers the free-form
//! "ask about this" flow. One trait, swappable backends: a fully local
//! `Builtin` runner (a Coder model the user downloads), an `OpenAi`-compatible
//! chat-completions server (covering LM Studio, oMLX, vLLM, and hosted OpenAI),
//! and the native `Anthropic` Messages API.

pub mod catalog;
pub mod download;

mod anthropic;
mod builtin;
mod context;
mod remote;

pub use anthropic::Anthropic;
pub use builtin::Builtin;
pub use catalog::ModelSpec;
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

/// One completed exchange of an ongoing ask, threaded into a follow-up so the
/// model continues the conversation aware of what it already said. The
/// `question` is the user's words alone — no context block, which is rebuilt
/// fresh for the live turn — and `answer` is the model's final reply as shown.
#[derive(Debug, Clone)]
pub struct Turn {
    pub question: String,
    pub answer: String,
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
    /// is what to answer; `system` rides in a real system turn. `history` is the
    /// prior exchanges of an ongoing ask (empty for the first turn), replayed as
    /// user/assistant turns ahead of the live one so a follow-up continues.
    fn ask_with(
        &self,
        system: &str,
        question: &str,
        context: &str,
        history: &[Turn],
    ) -> Result<String, AiError>;

    /// Answer `question` while allowed to call `tools`, driving a multi-round
    /// loop: the model requests a tool, `exec` runs it, the result feeds back,
    /// repeat up to `max_steps`, then a final answer. `exec` is the caller's
    /// executor (it runs the tool and records any side effects it wants);
    /// `events` receives each step (thinking, calls, results) as it happens so
    /// the UI can narrate the loop live. `history` carries the ongoing ask's
    /// prior exchanges, replayed ahead of the live turn.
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
        history: &[Turn],
        tools: &[ToolDef],
        exec: &mut dyn FnMut(&ToolCall) -> ToolCallResult,
        events: &mut dyn FnMut(AgentEvent),
        max_steps: usize,
    ) -> Result<String, AiError> {
        let _ = (tools, exec, events, max_steps);
        self.ask_with(system, question, context, history)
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
    /// the default.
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
