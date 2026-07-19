//! A fully local model runner backed by candle. The free-form `ask` flow runs a
//! Coder model the caller selects from the catalogue. The model loads lazily and
//! stays resident behind its mutex, and nothing runs unless the user picked this
//! provider and downloaded the files. Metal on macOS, CPU everywhere else.

use super::catalog::ModelSpec;
use super::{download, AgentEvent, AiError, Provider, ToolCall, ToolCallResult, ToolDef, Turn};
use candle_core::quantized::gguf_file;
use candle_core::{Device, Tensor, D};
use candle_transformers::models::quantized_qwen2::ModelWeights;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokenizers::Tokenizer;

/// The free-form `ask` path allows a longer (still bounded) reply.
const MAX_ASK_TOKENS: usize = 200;

/// The agentic loop needs more room: a tool call carries a JSON blob of
/// arguments (an `editor.replace` can hold a whole document), and a truncated
/// call is a garbled call. Bounded still — local generation is greedy and slow.
const MAX_AGENT_TOKENS: usize = 1024;

/// System turn for the chat template. The task-specific instruction rides in
/// the user turn.
const SYSTEM: &str = "You are a concise assistant embedded in a developer toolkit.";

/// A local model provider. Construction is cheap — the model only loads on the
/// first call that needs it, then stays resident behind its mutex.
pub struct Builtin {
    models_dir: PathBuf,
    /// The model that answers `ask` and drives the agentic loop.
    ask_spec: &'static ModelSpec,
    engine: Mutex<Option<Engine>>,
}

struct Engine {
    model: ModelWeights,
    tokenizer: Tokenizer,
    device: Device,
    /// Token ids that end generation (`<|im_end|>`, `<|endoftext|>`).
    eos: Vec<u32>,
}

impl Builtin {
    /// Build a runner whose `ask` uses `ask` (from the catalogue).
    pub fn with_ask_model(models_dir: impl Into<PathBuf>, ask: &'static ModelSpec) -> Self {
        Self { models_dir: models_dir.into(), ask_spec: ask, engine: Mutex::new(None) }
    }

    /// The model selected to answer `ask`.
    pub fn ask_model(&self) -> &'static ModelSpec {
        self.ask_spec
    }

    /// The spec `ask` will use, or an error when its files aren't downloaded —
    /// there is no fallback model.
    fn effective_ask_spec(&self) -> Result<&'static ModelSpec, AiError> {
        if download::is_ready(self.ask_spec, &self.models_dir) {
            Ok(self.ask_spec)
        } else {
            Err(AiError::ModelMissing)
        }
    }

    /// Run a closure against the lazily-loaded ask engine.
    fn with_engine<R>(
        &self,
        spec: &ModelSpec,
        f: impl FnOnce(&mut Engine) -> Result<R, AiError>,
    ) -> Result<R, AiError> {
        let mut guard = lock(&self.engine);
        if guard.is_none() {
            *guard = Some(Engine::load(spec, &self.models_dir)?);
        }
        f(guard.as_mut().expect("just loaded"))
    }

    fn generate_ask(&self, system: &str, user: &str) -> Result<String, AiError> {
        self.generate_prompt(&chat_prompt(system, user), MAX_ASK_TOKENS)
    }

    /// Generate from a fully-built prompt (the agentic loop assembles its own
    /// multi-turn ChatML). Runs the ask model, erroring when it isn't downloaded.
    fn generate_prompt(&self, prompt: &str, max_new: usize) -> Result<String, AiError> {
        let spec = self.effective_ask_spec()?;
        self.with_engine(spec, |engine| engine.generate(prompt, max_new))
    }
}

impl Provider for Builtin {
    fn ask_with(
        &self,
        system: &str,
        question: &str,
        context: &str,
        history: &[Turn],
    ) -> Result<String, AiError> {
        // An empty system falls back to the default identity so the template
        // always has a system turn.
        let system = if system.trim().is_empty() { SYSTEM } else { system };
        let user = super::ask_user_turn(context, question);
        // No history is the plain two-turn prompt; a follow-up replays the prior
        // exchanges before the live user turn.
        if history.is_empty() {
            return self.generate_ask(system, &user);
        }
        let mut turns = history_turns(history);
        turns.push(("user", user));
        self.generate_prompt(&render_chatml(system, &turns), MAX_ASK_TOKENS)
    }

    /// A tool-calling loop using the native Qwen2.5 function-calling convention
    /// the Coder models are trained on: tools are declared in a `<tools>` block
    /// in the system turn, the model replies with `<tool_call>{…}</tool_call>`,
    /// and results feed back in a `<tool_response>` user turn.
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
        if tools.is_empty() || max_steps == 0 {
            return self.ask_with(system, question, context, history);
        }

        let base = if system.trim().is_empty() { SYSTEM } else { system };
        let sys = tools_system_prompt(base, tools);
        // The conversation turns after the system turn — the ongoing ask's prior
        // exchanges first, then the live user turn, grown each round.
        let mut turns: Vec<(&str, String)> = history_turns(history);
        turns.push(("user", super::ask_user_turn(context, question)));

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
/// The ongoing ask's prior exchanges as ChatML `(role, content)` turns —
/// each question as a user turn, each answer as an assistant turn — ready to
/// sit ahead of the live turn.
fn history_turns(history: &[Turn]) -> Vec<(&'static str, String)> {
    let mut turns = Vec::with_capacity(history.len() * 2);
    for turn in history {
        turns.push(("user", turn.question.clone()));
        turns.push(("assistant", turn.answer.clone()));
    }
    turns
}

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
    use crate::ai::catalog;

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
        assert!(!download::is_ready(&catalog::QWEN2_5_CODER_3B_INSTRUCT, &dir));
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
        // No files on disk, and there is no fallback model, so ask_with surfaces
        // ModelMissing rather than silently doing nothing.
        let b = Builtin::with_ask_model(
            std::env::temp_dir().join("tentakit-nonexistent-models-ask"),
            &catalog::QWEN2_5_CODER_7B_INSTRUCT,
        );
        assert!(matches!(b.ask_with("", "hello", "", &[]), Err(AiError::ModelMissing)));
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
