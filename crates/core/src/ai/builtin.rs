//! A fully local model runner backed by candle. Classification is pinned to the
//! bundled Qwen2.5-0.5B (latency-critical); the free-form `ask` flow runs a
//! model the caller selects from the catalogue, defaulting to the same 0.5B.
//! Each model loads lazily and stays resident behind its own mutex, and nothing
//! runs unless the user picked this provider and downloaded the files. Metal on
//! macOS, CPU everywhere else.

use super::catalog::{self, ModelSpec, Role};
use super::{
    download, AgentEvent, AiError, Provider, Suggestion, ToolCall, ToolCallResult, ToolDef,
};
use candle_core::quantized::gguf_file;
use candle_core::{Device, Tensor, D};
use candle_transformers::models::quantized_qwen2::ModelWeights;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once};
use tokenizers::Tokenizer;

/// The free-form `ask` path allows a longer (still bounded) reply.
const MAX_ASK_TOKENS: usize = 200;

/// The agentic loop needs more room: a tool call carries a JSON blob of
/// arguments (an `editor.replace` can hold a whole document), and a truncated
/// call is a garbled call. Bounded still — local generation is greedy and slow.
const MAX_AGENT_TOKENS: usize = 1024;

/// Classification uses constrained scoring, not free generation: we score each
/// tool (plus an explicit "none") as a candidate answer and pick the argmax.
/// The "no tool fits" candidate. Phrased to compete for raw data/code (which are
/// not tool requests) without pulling genuine requests toward it — a plain "None
/// of these" lets the weak model force pasted data into some tool.
const NONE_LABEL: &str = "None — this is just data or code, not a request";
/// A pick below this softmax probability, or within this margin of the runner-
/// up, is treated as "not sure" and dropped — the guard against confident junk.
const MIN_CONFIDENCE: f32 = 0.30;
const MIN_MARGIN: f32 = 0.06;

/// System turn for the chat template. The task-specific instruction rides in
/// the user turn (e.g. the router prompt).
const SYSTEM: &str = "You are a concise assistant embedded in a developer toolkit.";

/// A local model provider. Construction is cheap — a model only loads on the
/// first call that needs it, then stays resident behind its mutex. The classify
/// and ask models are separate slots: when they are the same model (the default)
/// they share one loaded copy; when the ask model is a Coder model, both can be
/// resident at once.
pub struct Builtin {
    models_dir: PathBuf,
    /// The model that answers `ask`. Classification ignores this and always uses
    /// [`catalog::CLASSIFIER`].
    ask_spec: &'static ModelSpec,
    classify_engine: Mutex<Option<Engine>>,
    ask_engine: Mutex<Option<Engine>>,
    /// Emits the "falling back to the small model" note at most once.
    fallback_noted: Once,
}

struct Engine {
    model: ModelWeights,
    tokenizer: Tokenizer,
    device: Device,
    /// Token ids that end generation (`<|im_end|>`, `<|endoftext|>`).
    eos: Vec<u32>,
}

impl Builtin {
    /// Build a runner whose `ask` uses `ask` (from the catalogue). Classification
    /// is always the 0.5B regardless — enforced here, not trusted to the caller.
    pub fn with_ask_model(models_dir: impl Into<PathBuf>, ask: &'static ModelSpec) -> Self {
        Self {
            models_dir: models_dir.into(),
            ask_spec: ask,
            classify_engine: Mutex::new(None),
            ask_engine: Mutex::new(None),
            fallback_noted: Once::new(),
        }
    }

    /// True when the classifier (the bundled 0.5B) is present, i.e. the built-in
    /// provider can classify — and `ask` can at least fall back — without a
    /// download.
    pub fn is_ready(models_dir: impl AsRef<Path>) -> bool {
        download::is_ready(catalog::CLASSIFIER, models_dir)
    }

    /// The model selected to answer `ask`.
    pub fn ask_model(&self) -> &'static ModelSpec {
        self.ask_spec
    }

    /// The spec `ask` will actually use: the selected model if downloaded, else
    /// the classifier as a fallback (with a one-time note), else an error.
    fn effective_ask_spec(&self) -> Result<&'static ModelSpec, AiError> {
        if download::is_ready(self.ask_spec, &self.models_dir) {
            return Ok(self.ask_spec);
        }
        if download::is_ready(catalog::CLASSIFIER, &self.models_dir) {
            self.fallback_noted.call_once(|| {
                eprintln!(
                    "tentakit: ask model {:?} is not downloaded; falling back to {}",
                    self.ask_spec.id, catalog::CLASSIFIER.id
                );
            });
            return Ok(catalog::CLASSIFIER);
        }
        Err(AiError::ModelMissing)
    }

    /// Run a closure against a lazily-loaded engine for `spec`, held in `slot`.
    fn with_engine<R>(
        &self,
        slot: &Mutex<Option<Engine>>,
        spec: &ModelSpec,
        f: impl FnOnce(&mut Engine) -> Result<R, AiError>,
    ) -> Result<R, AiError> {
        let mut guard = lock(slot);
        if guard.is_none() {
            *guard = Some(Engine::load(spec, &self.models_dir)?);
        }
        f(guard.as_mut().expect("just loaded"))
    }

    /// Generate under the effective ask model. When that resolves to the
    /// classifier, the already-loaded classify engine is reused rather than
    /// loading a second copy of the same weights.
    fn generate_ask(&self, system: &str, user: &str) -> Result<String, AiError> {
        self.generate_prompt(&chat_prompt(system, user), MAX_ASK_TOKENS)
    }

    /// Generate from a fully-built prompt (the agentic loop assembles its own
    /// multi-turn ChatML). Routes to the effective ask model's engine.
    fn generate_prompt(&self, prompt: &str, max_new: usize) -> Result<String, AiError> {
        let spec = self.effective_ask_spec()?;
        let slot =
            if spec.id == catalog::CLASSIFIER.id { &self.classify_engine } else { &self.ask_engine };
        self.with_engine(slot, spec, |engine| engine.generate(prompt, max_new))
    }
}

impl Provider for Builtin {
    fn ask_with(&self, system: &str, question: &str, context: &str) -> Result<String, AiError> {
        // An empty system falls back to the default identity so the template
        // always has a system turn.
        let system = if system.trim().is_empty() { SYSTEM } else { system };
        let user = super::ask_user_turn(context, question);
        self.generate_ask(system, &user)
    }

    fn classify(
        &self,
        input: &str,
        tools: &[(&str, &str, &str)],
    ) -> Result<Vec<Suggestion>, AiError> {
        if tools.is_empty() {
            return Ok(Vec::new());
        }
        // Classification always uses the pinned 0.5B, never the ask model.
        self.with_engine(&self.classify_engine, catalog::CLASSIFIER, |engine| {
            engine.classify_scored(input, tools)
        })
    }

    /// A tool-calling loop for the Coder (`Role::Ask`) models, using the native
    /// Qwen2.5 function-calling convention the models are trained on: tools are
    /// declared in a `<tools>` block in the system turn, the model replies with
    /// `<tool_call>{…}</tool_call>`, and results feed back in a `<tool_response>`
    /// user turn. The 0.5B (or any model that resolves to the classifier) can't
    /// tool-call reliably, so it degrades to a plain
    /// [`ask_with`](Provider::ask_with).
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
        let spec = self.effective_ask_spec()?;
        if tools.is_empty() || max_steps == 0 || spec.role != Role::Ask {
            return self.ask_with(system, question, context);
        }

        let base = if system.trim().is_empty() { SYSTEM } else { system };
        let sys = tools_system_prompt(base, tools);
        // The conversation turns after the system turn — grown each round.
        let mut turns: Vec<(&str, String)> = vec![("user", super::ask_user_turn(context, question))];

        for _ in 0..max_steps {
            let reply = self.generate_prompt(&render_chatml(&sys, &turns), MAX_AGENT_TOKENS)?;
            let calls = parse_tool_calls(&reply, tools);
            if calls.is_empty() {
                return Ok(reply);
            }
            // Prose around the <tool_call> tags is the model narrating itself;
            // the trailing break keeps coalesced trace paragraphs apart.
            let narration = strip_tool_calls(&reply);
            if !narration.is_empty() {
                events(AgentEvent::Thinking(format!("{narration}\n\n")));
            }
            // Echo the assistant's tool call(s), then answer each with a response.
            turns.push(("assistant", reply));
            let mut responses = String::new();
            for call in &calls {
                events(AgentEvent::ToolCall {
                    name: call.name.clone(),
                    args: call.arguments.to_string(),
                });
                let result = exec(call);
                events(AgentEvent::ToolResult {
                    name: call.name.clone(),
                    content: result.content.clone(),
                });
                responses
                    .push_str(&format!("<tool_response>\n{}\n</tool_response>\n", result.content));
            }
            turns.push(("user", responses));
        }

        // Out of steps: force a final answer with tools withheld.
        turns.push((
            "user",
            "Provide your final answer now as plain text. Do not call any more tools.".to_string(),
        ));
        self.generate_prompt(&render_chatml(&sys, &turns), MAX_AGENT_TOKENS)
    }
}

/// The system turn for the agentic loop: the base identity plus a Qwen-style
/// `<tools>` declaration and the `<tool_call>` protocol the Coder models expect.
fn tools_system_prompt(base: &str, tools: &[ToolDef]) -> String {
    let mut s = String::from(base);
    s.push_str(
        "\n\n# Tools\n\nYou may call one or more functions to gather facts or to act on the \
         document. Function signatures are given within <tools></tools>:\n<tools>\n",
    );
    for tool in tools {
        let sig = serde_json::json!({
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.params_schema,
        });
        s.push_str(&serde_json::to_string(&sig).unwrap_or_default());
        s.push('\n');
    }
    s.push_str(
        "</tools>\n\nTo call a function, return a JSON object with its name and arguments within \
         <tool_call></tool_call>:\n<tool_call>\n{\"name\": \"<function-name>\", \"arguments\": {...}}\n\
         </tool_call>\n\nTo change the document, call editor.replace or editor.insert. When you \
         are done, reply with your final answer as plain text (no tool call).",
    );
    s
}

/// Render a system turn plus a list of `(role, content)` turns as ChatML, primed
/// for the assistant to respond.
fn render_chatml(system: &str, turns: &[(&str, String)]) -> String {
    let mut s = format!("<|im_start|>system\n{system}<|im_end|>\n");
    for (role, content) in turns {
        s.push_str(&format!("<|im_start|>{role}\n{content}<|im_end|>\n"));
    }
    s.push_str("<|im_start|>assistant\n");
    s
}

/// The reply with every `<tool_call>…</tool_call>` span removed — the prose the
/// model wrote around its calls, surfaced as a Thinking event.
fn strip_tool_calls(reply: &str) -> String {
    let mut out = String::new();
    let mut rest = reply;
    while let Some(open) = rest.find("<tool_call>") {
        out.push_str(&rest[..open]);
        let after = &rest[open + "<tool_call>".len()..];
        match after.find("</tool_call>") {
            Some(close) => rest = &after[close + "</tool_call>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Every valid `<tool_call>` in a reply, in order. Falls back to a bare `{…}`
/// object when the model omits the tags. Empty means "this is a final answer".
fn parse_tool_calls(reply: &str, tools: &[ToolDef]) -> Vec<ToolCall> {
    let mut calls = Vec::new();
    let mut rest = reply;
    while let Some(open) = rest.find("<tool_call>") {
        let after = &rest[open + "<tool_call>".len()..];
        let (block, next) = match after.find("</tool_call>") {
            Some(close) => (&after[..close], &after[close..]),
            None => (after, ""),
        };
        if let Some(call) = parse_one_call(block, tools) {
            calls.push(call);
        }
        rest = next;
    }
    if calls.is_empty()
        && let Some(json) = extract_json_object(reply)
        && let Some(call) = parse_one_call(json, tools)
    {
        calls.push(call);
    }
    calls
}

/// Parse a single tool call from a JSON fragment, or `None` when it isn't a call
/// for a known tool. The name may live under `name` or `tool`.
fn parse_one_call(fragment: &str, tools: &[ToolDef]) -> Option<ToolCall> {
    let json = extract_json_object(fragment)?;
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let name = value.get("name").or_else(|| value.get("tool")).and_then(|v| v.as_str())?;
    if !tools.iter().any(|t| t.name == name) {
        return None;
    }
    let arguments = value.get("arguments").cloned().unwrap_or(serde_json::Value::Null);
    Some(ToolCall { name: name.to_string(), arguments })
}

/// The first balanced `{...}` run in `s`, respecting strings and escapes, or
/// `None` when there is no complete object. Delimiters are ASCII, so scanning by
/// byte is safe across multibyte content.
fn extract_json_object(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for i in start..bytes.len() {
        match bytes[i] {
            _ if escaped => escaped = false,
            b'\\' if in_str => escaped = true,
            b'"' => in_str = !in_str,
            b'{' if !in_str => depth += 1,
            b'}' if !in_str => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[start..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

impl Engine {
    fn load(spec: &ModelSpec, base: &Path) -> Result<Engine, AiError> {
        let Some((model_path, tok_path)) = download::resolve(spec, base) else {
            return Err(AiError::ModelMissing);
        };

        // Metal on macOS; CPU everywhere else (or if Metal init fails).
        let device = Device::new_metal(0).unwrap_or(Device::Cpu);

        let mut file = File::open(&model_path).map_err(|e| AiError::Load(e.to_string()))?;
        let content =
            gguf_file::Content::read(&mut file).map_err(|e| AiError::Load(e.to_string()))?;
        let model = ModelWeights::from_gguf(content, &mut file, &device)
            .map_err(|e| AiError::Load(e.to_string()))?;
        let tokenizer =
            Tokenizer::from_file(&tok_path).map_err(|e| AiError::Load(e.to_string()))?;

        let eos = ["<|im_end|>", "<|endoftext|>"]
            .iter()
            .filter_map(|t| tokenizer.token_to_id(t))
            .collect();

        Ok(Engine { model, tokenizer, device, eos })
    }

    /// Greedy (temperature-0) decode of at most `max_new` tokens from a fully
    /// templated prompt. Stops early on an end-of-turn token.
    fn generate(&mut self, prompt: &str, max_new: usize) -> Result<String, AiError> {
        self.model.clear_kv_cache();

        let encoding = self
            .tokenizer
            .encode(prompt, false)
            .map_err(|e| AiError::Request(e.to_string()))?;
        let prompt_tokens = encoding.get_ids();
        if prompt_tokens.is_empty() {
            return Ok(String::new());
        }

        let input = Tensor::new(prompt_tokens, &self.device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(|e| AiError::Request(e.to_string()))?;
        let mut logits =
            self.model.forward(&input, 0).map_err(|e| AiError::Request(e.to_string()))?;
        let mut index_pos = prompt_tokens.len();

        let mut out = Vec::new();
        while out.len() < max_new {
            let next = argmax(&logits)?;
            if self.eos.contains(&next) {
                break;
            }
            out.push(next);
            let input = Tensor::new(&[next], &self.device)
                .and_then(|t| t.unsqueeze(0))
                .map_err(|e| AiError::Request(e.to_string()))?;
            logits = self
                .model
                .forward(&input, index_pos)
                .map_err(|e| AiError::Request(e.to_string()))?;
            index_pos += 1;
        }

        let text = self
            .tokenizer
            .decode(&out, true)
            .map_err(|e| AiError::Request(e.to_string()))?;
        Ok(text.trim().to_string())
    }

    fn encode(&self, text: &str) -> Result<Vec<u32>, AiError> {
        Ok(self
            .tokenizer
            .encode(text, false)
            .map_err(|e| AiError::Request(e.to_string()))?
            .get_ids()
            .to_vec())
    }

    /// Rank tools by scoring each tool name (plus a "none" option) as the answer
    /// to a choice prompt, then pick the argmax with a confidence/margin guard.
    /// This constrained scoring is far more reliable on a 0.5B model than free
    /// generation, which tends to collapse onto one id regardless of input.
    fn classify_scored(
        &mut self,
        input: &str,
        tools: &[(&str, &str, &str)],
    ) -> Result<Vec<Suggestion>, AiError> {
        // Candidates are the tool names; the last one is the "none" sentinel.
        let labels: Vec<&str> = tools
            .iter()
            .map(|(_, name, _)| *name)
            .chain(std::iter::once(NONE_LABEL))
            .collect();
        let none_idx = labels.len() - 1;

        let prompt = build_score_prompt(input, &labels);
        let prompt_tokens = self.encode(&prompt)?;

        let mut scores = Vec::with_capacity(labels.len());
        for label in &labels {
            let cont = self.encode(label)?;
            scores.push(self.score_continuation(&prompt_tokens, &cont)?);
        }
        let probs = softmax(&scores);

        let mut best = 0usize;
        for i in 1..probs.len() {
            if probs[i] > probs[best] {
                best = i;
            }
        }
        let best_p = probs[best];
        let second = probs
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != best)
            .map(|(_, &p)| p)
            .fold(0f32, f32::max);

        if best == none_idx || best_p < MIN_CONFIDENCE || best_p - second < MIN_MARGIN {
            return Ok(Vec::new());
        }
        Ok(vec![Suggestion {
            tool_id: tools[best].0.to_string(),
            confidence: best_p,
            label: super::AI_LABEL.to_string(),
        }])
    }

    /// Mean log-probability the model assigns to `cont_tokens` as the
    /// continuation of `prompt_tokens` — teacher-forced, one forward per
    /// continuation token. Length-normalized so longer labels aren't penalized;
    /// higher is a better fit.
    fn score_continuation(
        &mut self,
        prompt_tokens: &[u32],
        cont_tokens: &[u32],
    ) -> Result<f32, AiError> {
        if cont_tokens.is_empty() {
            return Ok(f32::NEG_INFINITY);
        }
        self.model.clear_kv_cache();
        let input = Tensor::new(prompt_tokens, &self.device)
            .and_then(|t| t.unsqueeze(0))
            .map_err(|e| AiError::Request(e.to_string()))?;
        let mut logits =
            self.model.forward(&input, 0).map_err(|e| AiError::Request(e.to_string()))?;
        let mut index_pos = prompt_tokens.len();

        let mut total = 0f32;
        for (i, &tok) in cont_tokens.iter().enumerate() {
            total += token_logprob(&logits, tok)?;
            if i + 1 < cont_tokens.len() {
                let input = Tensor::new(&[tok], &self.device)
                    .and_then(|t| t.unsqueeze(0))
                    .map_err(|e| AiError::Request(e.to_string()))?;
                logits = self
                    .model
                    .forward(&input, index_pos)
                    .map_err(|e| AiError::Request(e.to_string()))?;
                index_pos += 1;
            }
        }
        Ok(total / cont_tokens.len() as f32)
    }
}

/// Log-probability of `token` under a `[1, vocab]` logits tensor.
fn token_logprob(logits: &Tensor, token: u32) -> Result<f32, AiError> {
    let v = logits
        .squeeze(0)
        .and_then(|t| t.to_vec1::<f32>())
        .map_err(|e| AiError::Request(e.to_string()))?;
    let idx = token as usize;
    if idx >= v.len() {
        return Err(AiError::Request("candidate token outside vocab".to_string()));
    }
    let max = v.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let sum_exp: f32 = v.iter().map(|&x| (x - max).exp()).sum();
    Ok(v[idx] - (max + sum_exp.ln()))
}

/// Numerically-stable softmax.
fn softmax(scores: &[f32]) -> Vec<f32> {
    let max = scores.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let exps: Vec<f32> = scores.iter().map(|&s| (s - max).exp()).collect();
    let sum: f32 = exps.iter().sum();
    if sum == 0.0 {
        return vec![1.0 / scores.len() as f32; scores.len()];
    }
    exps.iter().map(|&e| e / sum).collect()
}

/// Build the choice prompt whose assistant continuation is one of `labels`.
fn build_score_prompt(input: &str, labels: &[&str]) -> String {
    let (clipped, truncated) = super::clip(input, super::MAX_INPUT_CHARS);
    let mut body = String::from("A developer pasted this text or request:\n\n");
    body.push_str(clipped);
    if truncated {
        body.push_str("\n[input truncated]");
    }
    body.push_str("\n\nWhich option best matches what the developer wants?\n\nOptions:\n");
    for l in labels {
        body.push_str("- ");
        body.push_str(l);
        body.push('\n');
    }
    body.push_str("\nBest option:");
    chat_prompt(SYSTEM, &body)
}

/// Greedy pick of the highest-logit token from a `[1, vocab]` tensor.
fn argmax(logits: &Tensor) -> Result<u32, AiError> {
    logits
        .squeeze(0)
        .and_then(|t| t.argmax(D::Minus1))
        .and_then(|t| t.to_scalar::<u32>())
        .map_err(|e| AiError::Request(e.to_string()))
}

/// Wrap a system and user turn in Qwen2.5's ChatML template, primed for the
/// assistant to respond.
fn chat_prompt(system: &str, user: &str) -> String {
    format!(
        "<|im_start|>system\n{system}<|im_end|>\n\
         <|im_start|>user\n{user}<|im_end|>\n\
         <|im_start|>assistant\n"
    )
}

/// Lock past a poisoned mutex: a panic during a prior load/inference shouldn't
/// wedge the provider for the rest of the session.
fn lock(m: &Mutex<Option<Engine>>) -> std::sync::MutexGuard<'_, Option<Engine>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_template_has_markers() {
        let p = chat_prompt("sys", "hi");
        assert!(p.starts_with("<|im_start|>system\nsys<|im_end|>"));
        assert!(p.contains("<|im_start|>user\nhi<|im_end|>"));
        assert!(p.ends_with("<|im_start|>assistant\n"));
    }

    #[test]
    fn not_ready_in_empty_dir() {
        let dir = std::env::temp_dir().join("tentakit-builtin-empty-test");
        let _ = std::fs::create_dir_all(&dir);
        assert!(!Builtin::is_ready(&dir));
    }

    #[test]
    fn with_ask_model_records_the_selection() {
        let b = Builtin::with_ask_model(
            std::env::temp_dir().join("tentakit-nonexistent-models"),
            &catalog::QWEN2_5_CODER_7B_INSTRUCT,
        );
        assert_eq!(b.ask_model().id, "qwen2.5-coder-7b-instruct");
    }

    #[test]
    fn ask_errors_when_nothing_is_downloaded() {
        // No files on disk: neither the selected 7B nor the 0.5B fallback exist,
        // so ask_with surfaces ModelMissing rather than silently doing nothing.
        let b = Builtin::with_ask_model(
            std::env::temp_dir().join("tentakit-nonexistent-models-ask"),
            &catalog::QWEN2_5_CODER_7B_INSTRUCT,
        );
        assert!(matches!(b.ask_with("", "hello", ""), Err(AiError::ModelMissing)));
    }

    #[test]
    fn softmax_sums_to_one_and_ranks() {
        let p = softmax(&[-1.0, -2.0, -0.5]);
        let sum: f32 = p.iter().sum();
        assert!((sum - 1.0).abs() < 1e-5);
        // Highest score → highest probability.
        assert!(p[2] > p[0] && p[0] > p[1]);
    }

    #[test]
    fn score_prompt_lists_labels_and_input() {
        let labels = ["Base64", "JWT Decode", NONE_LABEL];
        let p = build_score_prompt("decode this", &labels);
        assert!(p.contains("decode this"));
        for l in labels {
            assert!(p.contains(l), "prompt should list {l}");
        }
        assert!(p.ends_with("Best option:<|im_end|>\n<|im_start|>assistant\n"));
    }

    #[test]
    fn score_prompt_truncates_long_input() {
        let long = "z".repeat(super::super::MAX_INPUT_CHARS + 20);
        let p = build_score_prompt(&long, &["Base64", NONE_LABEL]);
        assert!(p.contains("[input truncated]"));
    }

    fn tool(name: &str) -> ToolDef {
        ToolDef {
            name: name.to_string(),
            description: "d".to_string(),
            params_schema: serde_json::json!({"type": "object"}),
        }
    }

    #[test]
    fn extract_json_object_handles_nesting_prose_and_strings() {
        assert_eq!(extract_json_object("{\"a\":1}"), Some("{\"a\":1}"));
        // Wrapped in prose, with a nested object.
        assert_eq!(
            extract_json_object("sure: {\"tool\":\"x\",\"arguments\":{\"k\":\"v\"}} done"),
            Some("{\"tool\":\"x\",\"arguments\":{\"k\":\"v\"}}")
        );
        // A brace inside a string must not end the object early.
        assert_eq!(extract_json_object(r#"{"t":"a}b"}"#), Some(r#"{"t":"a}b"}"#));
        // No complete object.
        assert_eq!(extract_json_object("no json here"), None);
        assert_eq!(extract_json_object("{unterminated"), None);
    }

    #[test]
    fn parse_one_call_reads_known_tools_only() {
        let tools = [tool("web.search"), tool("json.format")];

        let call = parse_one_call(
            "{\"name\":\"web.search\",\"arguments\":{\"query\":\"tokio\"}}",
            &tools,
        )
        .unwrap();
        assert_eq!(call.name, "web.search");
        assert_eq!(call.arguments.get("query").unwrap(), "tokio");

        // `tool` is accepted as an alias for `name`.
        assert!(parse_one_call("{\"tool\":\"json.format\"}", &tools).is_some());
        // An unknown tool reads as a final answer, not a call.
        assert!(parse_one_call("{\"name\":\"rm -rf\"}", &tools).is_none());
        // Plain prose is a final answer.
        assert!(parse_one_call("The latest version is 1.40.", &tools).is_none());
    }

    #[test]
    fn parse_tool_calls_reads_qwen_tags_and_bare_json() {
        let tools = [tool("json.format"), tool("editor.replace")];

        // The native Qwen shape: one or more <tool_call> blocks, possibly with
        // prose around them.
        let reply = "Let me format it.\n<tool_call>\n{\"name\": \"json.format\", \
                     \"arguments\": {\"input\": \"{}\"}}\n</tool_call>";
        let calls = parse_tool_calls(reply, &tools);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "json.format");

        // Two calls in one reply.
        let two = "<tool_call>{\"name\":\"json.format\",\"arguments\":{}}</tool_call>\
                   <tool_call>{\"name\":\"editor.replace\",\"arguments\":{\"text\":\"x\"}}</tool_call>";
        assert_eq!(parse_tool_calls(two, &tools).len(), 2);

        // Fallback: a bare JSON object with no tags still parses as a call.
        assert_eq!(parse_tool_calls("{\"name\":\"json.format\"}", &tools).len(), 1);

        // A plain answer yields no calls.
        assert!(parse_tool_calls("It's valid JSON.", &tools).is_empty());
    }

    #[test]
    fn tools_system_prompt_declares_tools_in_qwen_format() {
        let tools = [ToolDef {
            name: "web.search".to_string(),
            description: "search the web".to_string(),
            params_schema: serde_json::json!({
                "type": "object",
                "properties": { "query": {"type": "string"} }
            }),
        }];
        let p = tools_system_prompt("You are an assistant.", &tools);
        assert!(p.contains("<tools>"));
        assert!(p.contains("</tools>"));
        assert!(p.contains("<tool_call>"));
        assert!(p.contains("\"name\":\"web.search\""));
    }

    #[test]
    fn render_chatml_frames_turns_and_primes_assistant() {
        let turns = [("user", "hi".to_string()), ("assistant", "hello".to_string())];
        let p = render_chatml("sys", &turns);
        assert!(p.starts_with("<|im_start|>system\nsys<|im_end|>"));
        assert!(p.contains("<|im_start|>user\nhi<|im_end|>"));
        assert!(p.contains("<|im_start|>assistant\nhello<|im_end|>"));
        assert!(p.ends_with("<|im_start|>assistant\n"));
    }
}
