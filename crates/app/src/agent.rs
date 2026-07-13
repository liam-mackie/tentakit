//! The bridge between the agentic `ask` loop (in core) and the app: it builds
//! the tool catalogue the model may call, and executes each call the model
//! makes.
//!
//! The catalogue is deliberately tiny — four tools, always the same:
//! `editor.replace` / `editor.insert` to act on the buffer, and `web.search` /
//! `web.fetch` to gather facts. The registry transforms (`json.format`,
//! `base64`, …) are not offered: endpoint models compute those inline, and a
//! small catalogue is the difference between a local model calling tools
//! reliably and it flailing.
//!
//! Editor calls are recorded as [`StagedEdit`]s for the UI thread to apply
//! (the worker thread can't touch the tabs); web calls run in core against
//! the registry, with the search backend and API key injected from config
//! rather than trusted to the model.

use serde_json::json;
use tentakit_core::ai::{ToolCall, ToolCallResult, ToolDef};
use tentakit_core::{Input, Output, Params, Registry, Tool};

use crate::config::{AiConfig, WebBackend};

/// A buffer edit the agent asked for, applied on the UI thread once the loop
/// lands (immediately in `Auto` mode, or on the user's Apply in `Propose` mode).
#[derive(Debug, Clone)]
pub(crate) enum StagedEdit {
    /// Replace the selection, or the whole buffer when there is no selection.
    Replace(String),
    /// Insert at the cursor.
    Insert(String),
}

/// The editor actions offered to the agent, as `(id, description)`. They are
/// not registry `Tool`s — the executor handles them directly.
const EDITOR_ACTIONS: &[(&str, &str)] = &[
    (
        "editor.replace",
        "Replace the current selection (or the whole buffer when nothing is selected) with the given text.",
    ),
    ("editor.insert", "Insert the given text at the cursor position."),
];

/// The catalogue offered to the model: the two editor actions and the two web
/// tools, each with a JSON-Schema description of its arguments. The web tools'
/// schemas are hand-written so only the model-supplied argument is exposed —
/// the search backend and API key are config-owned and injected at run time.
pub(crate) fn tool_defs(registry: &Registry) -> Vec<ToolDef> {
    let mut defs: Vec<ToolDef> = EDITOR_ACTIONS
        .iter()
        .map(|(id, description)| ToolDef {
            name: (*id).to_string(),
            description: (*description).to_string(),
            params_schema: text_arg_schema(),
        })
        .collect();
    defs.push(ToolDef {
        name: "web.search".to_string(),
        description: describe(registry, "web.search"),
        params_schema: one_string_schema("query", "The search query."),
    });
    defs.push(ToolDef {
        name: "web.fetch".to_string(),
        description: describe(registry, "web.fetch"),
        params_schema: one_string_schema("url", "The URL to fetch."),
    });
    defs
}

/// A tool's registry description — the same text the tool ships with, so the
/// model-facing copy never drifts from the implementation.
fn describe(registry: &Registry, id: &str) -> String {
    registry.get(id).map(|t| t.description().to_string()).unwrap_or_default()
}

/// Run one tool call the model asked for. Editor actions are recorded into
/// `staged`; web tools run against `input` (the snapshot of the current
/// selection/buffer) via the registry; the returned content — output or error —
/// is what the model reads next.
pub(crate) fn exec_tool_call(
    registry: &Registry,
    input: &str,
    ai: &AiConfig,
    call: &ToolCall,
    staged: &mut Vec<StagedEdit>,
) -> ToolCallResult {
    match call.name.as_str() {
        "editor.replace" => match arg_str(call, "text") {
            Some(text) => {
                staged.push(StagedEdit::Replace(text));
                ToolCallResult { content: "Staged: replace the buffer/selection.".to_string() }
            }
            None => ToolCallResult { content: "editor.replace needs a `text` argument.".to_string() },
        },
        "editor.insert" => match arg_str(call, "text") {
            Some(text) => {
                staged.push(StagedEdit::Insert(text));
                ToolCallResult { content: "Staged: insert at the cursor.".to_string() }
            }
            None => ToolCallResult { content: "editor.insert needs a `text` argument.".to_string() },
        },
        id @ ("web.search" | "web.fetch") => match registry.get(id) {
            None => ToolCallResult { content: format!("No such tool: {id}") },
            Some(tool) => run_web_tool(tool, input, ai, call),
        },
        id => ToolCallResult { content: format!("No such tool: {id}") },
    }
}

/// Run a web tool with the argument the model supplied. `web.search` is the one
/// tool whose backend/key are authoritative from config, not the model, so
/// those params are injected here rather than trusted to the call.
fn run_web_tool(tool: &dyn Tool, input: &str, ai: &AiConfig, call: &ToolCall) -> ToolCallResult {
    let mut params = Params::new();
    if let Some(obj) = call.arguments.as_object() {
        for (key, value) in obj {
            if let Some(s) = json_scalar(value) {
                params.set(key.clone(), s);
            }
        }
    }
    if tool.id() == "web.search" {
        params.set("backend", web_backend_str(ai.web_search_backend));
        params.set("api_key", ai.web_search_api_key.clone());
    }
    let params = params.with_defaults(&tool.params());
    let inp = if input.trim().is_empty() { Input::Empty } else { Input::text(input) };
    match tool.run(&inp, &params) {
        Ok(out) => ToolCallResult { content: render_output(&out) },
        Err(e) => ToolCallResult { content: format!("Tool error: {e}") },
    }
}

/// The catalogue backend id the `web.search` tool expects for a config choice.
fn web_backend_str(backend: WebBackend) -> &'static str {
    match backend {
        WebBackend::DuckDuckGo => "duckduckgo",
        WebBackend::Brave => "brave",
        WebBackend::Tavily => "tavily",
    }
}

/// Longest tool result we feed back to the model — enough to carry the useful
/// facts without blowing the context of a small local model.
const MAX_RESULT_CHARS: usize = 4000;

/// Render a tool output for the model: the canonical body, then any keyed section
/// rows (with their humanised notes), bounded.
fn render_output(out: &Output) -> String {
    let mut s = out.body.clone();
    for section in &out.sections {
        for row in &section.rows {
            if row.key.is_empty() {
                continue;
            }
            s.push_str(&format!("\n{}: {}", row.key, row.value));
            if let Some(note) = &row.note {
                s.push_str(&format!(" ({note})"));
            }
        }
    }
    if s.chars().count() > MAX_RESULT_CHARS {
        s = s.chars().take(MAX_RESULT_CHARS).collect::<String>();
        s.push_str("\n[truncated]");
    }
    s
}

/// A string argument from the call's object, if present and stringy.
fn arg_str(call: &ToolCall, key: &str) -> Option<String> {
    call.arguments.get(key).and_then(json_scalar)
}

/// A scalar JSON value as the string a `Params` entry expects. Objects/arrays/null
/// yield `None` (there is no sensible flat form).
fn json_scalar(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The schema for the editor actions: a single required `text` string.
fn text_arg_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": { "text": { "type": "string", "description": "The text to write." } },
        "required": ["text"]
    })
}

/// A schema with one required string property — the shape of both web tools.
fn one_string_schema(key: &str, description: &str) -> serde_json::Value {
    json!({
        "type": "object",
        "properties": { key: { "type": "string", "description": description } },
        "required": [key]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall { name: name.to_string(), arguments: args }
    }

    #[test]
    fn catalogue_is_exactly_the_four_agent_tools() {
        let reg = Registry::with_builtins();
        let names: Vec<String> = tool_defs(&reg).into_iter().map(|d| d.name).collect();
        assert_eq!(names, vec!["editor.replace", "editor.insert", "web.search", "web.fetch"]);
    }

    #[test]
    fn web_schemas_expose_only_the_model_argument() {
        let reg = Registry::with_builtins();
        let defs = tool_defs(&reg);
        let search = defs.iter().find(|d| d.name == "web.search").unwrap();
        let props = search.params_schema["properties"].as_object().unwrap();
        assert!(props.contains_key("query"));
        // backend/api_key are config-owned; the model must never see them.
        assert!(!props.contains_key("backend"));
        assert!(!props.contains_key("api_key"));

        let fetch = defs.iter().find(|d| d.name == "web.fetch").unwrap();
        let props = fetch.params_schema["properties"].as_object().unwrap();
        assert_eq!(props.keys().collect::<Vec<_>>(), vec!["url"]);
    }

    #[test]
    fn editor_replace_stages_an_edit() {
        let reg = Registry::with_builtins();
        let ai = AiConfig::default();
        let mut staged = Vec::new();
        let result = exec_tool_call(
            &reg,
            "buffer text",
            &ai,
            &call("editor.replace", json!({ "text": "new" })),
            &mut staged,
        );
        assert!(result.content.contains("Staged"));
        assert!(matches!(staged.as_slice(), [StagedEdit::Replace(t)] if t == "new"));
    }

    #[test]
    fn editor_insert_without_text_reports_the_miss() {
        let reg = Registry::with_builtins();
        let ai = AiConfig::default();
        let mut staged = Vec::new();
        let result = exec_tool_call(&reg, "", &ai, &call("editor.insert", json!({})), &mut staged);
        assert!(result.content.contains("needs a `text` argument"));
        assert!(staged.is_empty());
    }

    #[test]
    fn registry_transforms_are_not_callable() {
        // The registry still holds json.format et al., but the agent executor
        // refuses them — the catalogue and the executor must agree.
        let reg = Registry::with_builtins();
        let ai = AiConfig::default();
        let mut staged = Vec::new();
        let result =
            exec_tool_call(&reg, "{}", &ai, &call("json.format", json!({})), &mut staged);
        assert!(result.content.contains("No such tool"));
    }

    #[test]
    fn unknown_tool_reports_an_error() {
        let reg = Registry::with_builtins();
        let ai = AiConfig::default();
        let mut staged = Vec::new();
        let result =
            exec_tool_call(&reg, "", &ai, &call("does.not.exist", json!({})), &mut staged);
        assert!(result.content.contains("No such tool"));
    }
}
