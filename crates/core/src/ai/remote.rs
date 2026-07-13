//! A generic remote provider speaking the OpenAI-compatible chat-completions
//! protocol (`POST {base_url}/chat/completions`). One implementation covers
//! oMLX, LM Studio, vLLM, and hosted APIs — the user
//! points it at a base URL, names a model, and optionally supplies a key.

use super::{
    AgentEvent, AiError, PingError, PingReport, Provider, Suggestion, ToolCall, ToolCallResult,
    ToolDef,
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Free-form replies get room; classification only needs a tool id. The
/// agentic loop gets the most: a single `editor.replace` call can carry a
/// whole document in its arguments, and a truncated call is a garbled call.
const MAX_ASK_TOKENS: usize = 1024;
const MAX_AGENT_TOKENS: usize = 4096;
const MAX_CLASSIFY_TOKENS: usize = 24;
/// A ping only proves the endpoint answers; it never needs real output.
const PING_MAX_TOKENS: usize = 8;

/// An OpenAI-compatible chat endpoint. `base_url` is everything up to (but not
/// including) `/chat/completions` — include any version prefix, e.g.
/// `http://localhost:1234/v1`.
pub struct Remote {
    base_url: String,
    model: String,
    api_key: Option<String>,
    client: reqwest::blocking::Client,
}

impl Remote {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
    ) -> Self {
        // Non-streaming short completions; a bounded timeout beats hanging the
        // caller's worker thread if the server stalls.
        super::ensure_tls();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_default();
        Self { base_url: base_url.into(), model: model.into(), api_key, client }
    }

    /// POST a chat-completions request and return the raw response body, mapping
    /// transport and HTTP errors. The shared HTTP path behind [`chat`] and the
    /// agentic loop; the OpenAI-style error body (which carries the reason) is
    /// folded into the message on a non-2xx.
    fn send(&self, body: &ChatRequest) -> Result<String, AiError> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut req = self.client.post(url).json(body);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }

        let resp = req.send().map_err(map_send_error)?;
        let status = resp.status();
        if !status.is_success() {
            let detail = resp.text().unwrap_or_default();
            let detail = detail.trim();
            return Err(AiError::Request(if detail.is_empty() {
                format!("server returned HTTP {status}")
            } else {
                format!("server returned HTTP {status}: {detail}")
            }));
        }

        resp.text().map_err(|e| AiError::Request(e.to_string()))
    }

    fn chat(&self, messages: Vec<Message>, max_tokens: usize) -> Result<String, AiError> {
        let body = ChatRequest {
            model: &self.model,
            messages: &messages,
            temperature: 0.0,
            max_tokens,
            tools: None,
            tool_choice: None,
        };
        // Reasoning models may inline a <think> span; the plain ask has no
        // events sink, so the chain of thought is simply dropped here.
        let content = parse_content(&self.send(&body)?)?;
        Ok(split_think(&content).1.trim().to_string())
    }

    /// Probe the endpoint with a throwaway completion to confirm it's reachable
    /// and configured. Returns the round-trip time and the model id the server
    /// reports (if any) — enough to back a "Test" button. The error taxonomy is
    /// deliberately specific so the UI can say *why* it failed: a wrong URL
    /// (connect / 404), a bad key (401), a server-side fault (other HTTP), or a
    /// non-chat endpoint answering with something unparseable.
    pub fn ping(&self) -> Result<PingReport, PingError> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let messages = vec![Message::user("ping")];
        let body = ChatRequest {
            model: &self.model,
            messages: &messages,
            temperature: 0.0,
            max_tokens: PING_MAX_TOKENS,
            tools: None,
            tool_choice: None,
        };

        let mut req = self.client.post(url).json(&body);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }

        let start = Instant::now();
        let resp = req.send().map_err(map_ping_send_error)?;
        let round_trip = start.elapsed();

        let status = resp.status();
        if !status.is_success() {
            let detail = resp.text().unwrap_or_default();
            return Err(status_to_ping_error(status.as_u16(), &detail));
        }

        let raw = resp.text().map_err(|e| PingError::Parse(e.to_string()))?;
        let model = parse_ping_model(&raw)?;
        Ok(PingReport { round_trip, model })
    }
}

impl Provider for Remote {
    fn ask_with(&self, system: &str, question: &str, context: &str) -> Result<String, AiError> {
        // A genuine system message carries the guidance; the user turn is the
        // context followed by the question. An empty system collapses to a
        // single user turn.
        let user = super::ask_user_turn(context, question);
        let messages = if system.trim().is_empty() {
            vec![Message::user(user)]
        } else {
            vec![Message::system(system), Message::user(user)]
        };
        self.chat(messages, MAX_ASK_TOKENS)
    }

    fn classify(
        &self,
        input: &str,
        tools: &[(&str, &str, &str)],
    ) -> Result<Vec<Suggestion>, AiError> {
        let prompt = super::build_classify_prompt(input, tools);
        let reply = self.chat(messages_for_ask(&prompt, ""), MAX_CLASSIFY_TOKENS)?;
        Ok(super::parse_suggestion(&reply, tools))
    }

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
        // No tools to offer, or no budget for a round-trip: just answer.
        if tools.is_empty() || max_steps == 0 {
            return self.ask_with(system, question, context);
        }

        let specs: Vec<ToolSpec> = tools
            .iter()
            .map(|t| ToolSpec {
                kind: "function",
                function: ToolFunction {
                    name: t.name.clone(),
                    description: t.description.clone(),
                    parameters: t.params_schema.clone(),
                },
            })
            .collect();

        let user = super::ask_user_turn(context, question);
        let mut messages = if system.trim().is_empty() {
            vec![Message::user(user)]
        } else {
            vec![Message::system(system), Message::user(user)]
        };

        for step in 0..max_steps {
            let body = ChatRequest {
                model: &self.model,
                messages: &messages,
                temperature: 0.0,
                max_tokens: MAX_AGENT_TOKENS,
                tools: Some(&specs),
                tool_choice: Some("auto"),
            };
            let choice = match self.send(&body).and_then(|raw| parse_response(&raw)) {
                Ok(choice) => choice,
                // The endpoint may not support tool-calling at all. On the very
                // first request (before any tool has run) fall back to a plain
                // ask so the user still gets an answer.
                Err(_) if step == 0 => return self.ask_with(system, question, context),
                Err(e) => return Err(e),
            };

            // Reasoning-model output: a dedicated `reasoning_content` field
            // (DeepSeek/vLLM style) or an inline <think> span. Either way it is
            // surfaced as a Thinking event and kept out of the answer.
            if let Some(reasoning) = choice.message.reasoning_content.as_deref() {
                emit_nonempty(events, reasoning);
            }

            let calls = choice.message.tool_calls.unwrap_or_default();
            if calls.is_empty() {
                let content = choice.message.content.unwrap_or_default();
                let (thinking, answer) = split_think(&content);
                if let Some(t) = thinking {
                    emit_nonempty(events, &t);
                }
                return Ok(answer.trim().to_string());
            }

            // Prose accompanying tool calls is interim narration.
            if let Some(content) = choice.message.content.as_deref() {
                let (thinking, prose) = split_think(content);
                if let Some(t) = thinking {
                    emit_nonempty(events, &t);
                }
                emit_nonempty(events, &prose);
            }

            // Echo the assistant's tool calls, then answer each with a tool turn.
            messages.push(Message::assistant(
                choice.message.content,
                calls
                    .iter()
                    .map(|c| ToolCallWire {
                        id: c.id.clone(),
                        kind: "function",
                        function: FunctionCallWire {
                            name: c.function.name.clone(),
                            arguments: c.function.arguments.clone(),
                        },
                    })
                    .collect(),
            ));
            for c in &calls {
                let arguments =
                    serde_json::from_str(&c.function.arguments).unwrap_or(serde_json::Value::Null);
                events(AgentEvent::ToolCall {
                    name: c.function.name.clone(),
                    args: c.function.arguments.clone(),
                });
                let result = exec(&ToolCall { name: c.function.name.clone(), arguments });
                events(AgentEvent::ToolResult {
                    name: c.function.name.clone(),
                    content: result.content.clone(),
                });
                messages.push(Message::tool(c.id.clone(), result.content));
            }
        }

        // Out of steps: ask once more with tools withheld to force a final answer.
        let body = ChatRequest {
            model: &self.model,
            messages: &messages,
            temperature: 0.0,
            max_tokens: MAX_AGENT_TOKENS,
            tools: None,
            tool_choice: None,
        };
        let content = parse_content(&self.send(&body)?)?;
        let (thinking, answer) = split_think(&content);
        if let Some(t) = thinking {
            emit_nonempty(events, &t);
        }
        Ok(answer.trim().to_string())
    }
}

/// Send `text` as a Thinking paragraph unless it is blank. The trailing break
/// keeps it apart from neighbouring paragraphs when the UI coalesces the trace.
fn emit_nonempty(events: &mut dyn FnMut(AgentEvent), text: &str) {
    let text = text.trim();
    if !text.is_empty() {
        events(AgentEvent::Thinking(format!("{text}\n\n")));
    }
}

/// Split a `<think>…</think>` span (reasoning models that inline their chain of
/// thought) out of `content`, returning `(thinking, rest)`. Content without a
/// complete span passes through untouched.
fn split_think(content: &str) -> (Option<String>, String) {
    let Some(open) = content.find("<think>") else {
        return (None, content.to_string());
    };
    let after = &content[open + "<think>".len()..];
    let Some(close) = after.find("</think>") else {
        return (None, content.to_string());
    };
    let thinking = after[..close].trim().to_string();
    let rest = format!("{}{}", &content[..open], &after[close + "</think>".len()..]);
    (Some(thinking), rest)
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [Message],
    temperature: f32,
    max_tokens: usize,
    /// The tools the model may call. Omitted entirely for plain `ask`/`classify`
    /// so those requests stay byte-identical to the pre-tool-calling shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<&'a [ToolSpec]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
}

/// One tool advertised to the server, in OpenAI's `{"type":"function", …}` shape.
#[derive(Serialize)]
struct ToolSpec {
    #[serde(rename = "type")]
    kind: &'static str,
    function: ToolFunction,
}

#[derive(Serialize)]
struct ToolFunction {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

#[derive(Serialize)]
struct Message {
    role: &'static str,
    /// Optional so an assistant turn can carry only `tool_calls` (content null).
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ToolCallWire>>,
    /// Set on a `tool` turn to tie the result back to the call it answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

/// A tool call echoed back in an assistant turn, so the server sees the call it
/// made alongside the `tool` result that answers it.
#[derive(Serialize)]
struct ToolCallWire {
    id: String,
    #[serde(rename = "type")]
    kind: &'static str,
    function: FunctionCallWire,
}

#[derive(Serialize)]
struct FunctionCallWire {
    name: String,
    /// Arguments as a JSON string, exactly as the model emitted them.
    arguments: String,
}

impl Message {
    fn system(content: impl Into<String>) -> Self {
        Self { role: "system", content: Some(content.into()), tool_calls: None, tool_call_id: None }
    }
    fn user(content: impl Into<String>) -> Self {
        Self { role: "user", content: Some(content.into()), tool_calls: None, tool_call_id: None }
    }
    fn assistant(content: Option<String>, tool_calls: Vec<ToolCallWire>) -> Self {
        Self {
            role: "assistant",
            content,
            tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
            tool_call_id: None,
        }
    }
    fn tool(tool_call_id: String, content: String) -> Self {
        Self {
            role: "tool",
            content: Some(content),
            tool_calls: None,
            tool_call_id: Some(tool_call_id),
        }
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: ResponseMessage,
    #[serde(default)]
    #[allow(dead_code)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ResponseMessage {
    /// Optional: a tool-call turn carries `tool_calls` and a null `content`.
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ResponseToolCall>>,
    /// Reasoning-model chain of thought, as DeepSeek/vLLM-style servers emit it
    /// (`reasoning_content`, with `reasoning` as a seen-in-the-wild alias).
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<String>,
}

#[derive(Deserialize)]
struct ResponseToolCall {
    #[serde(default)]
    id: String,
    function: ResponseFunction,
}

#[derive(Deserialize)]
struct ResponseFunction {
    name: String,
    #[serde(default)]
    arguments: String,
}

/// The instruction rides as the system turn; the content (if any) as the user
/// turn. An empty input collapses to a single user turn carrying the prompt.
fn messages_for_ask(prompt: &str, input: &str) -> Vec<Message> {
    if input.trim().is_empty() {
        vec![Message::user(prompt)]
    } else {
        vec![Message::system(prompt), Message::user(input)]
    }
}

/// Pull `choices[0].message.content` from a chat-completions response. A response
/// with no textual content (e.g. a pure tool-call turn) yields an empty string.
fn parse_content(raw: &str) -> Result<String, AiError> {
    let choice = parse_response(raw)?;
    Ok(choice.message.content.unwrap_or_default().trim().to_string())
}

/// The first choice of a chat-completions response, with its message (content
/// and/or tool calls) intact — the shape the agentic loop needs.
fn parse_response(raw: &str) -> Result<Choice, AiError> {
    let parsed: ChatResponse = serde_json::from_str(raw)
        .map_err(|e| AiError::Request(format!("could not parse server response: {e}")))?;
    parsed
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| AiError::Request("server returned no choices".to_string()))
}

fn map_send_error(e: reqwest::Error) -> AiError {
    if e.is_connect() {
        AiError::Request("could not connect to the AI server (is it running?)".to_string())
    } else if e.is_timeout() {
        AiError::Request("the AI server timed out".to_string())
    } else {
        AiError::Request(e.to_string())
    }
}

fn map_ping_send_error(e: reqwest::Error) -> PingError {
    if e.is_timeout() {
        PingError::Timeout
    } else if e.is_connect() {
        PingError::Connect
    } else {
        PingError::Transport(e.to_string())
    }
}

/// Map a non-2xx ping status to its error, calling out the two failures a
/// misconfigured provider hits most: a bad key (401) and a wrong URL (404).
fn status_to_ping_error(status: u16, detail: &str) -> PingError {
    match status {
        401 => PingError::Unauthorized,
        404 => PingError::NotFound,
        _ => {
            let detail = detail.trim();
            let detail =
                if detail.is_empty() { String::new() } else { format!(": {detail}") };
            PingError::Http { status, detail }
        }
    }
}

/// Confirm a ping body is a chat-completions response and pull its `model` id.
/// A body that isn't JSON, or that lacks a `choices` array, is a parse failure:
/// the request reached *something*, but not a working chat endpoint.
fn parse_ping_model(raw: &str) -> Result<Option<String>, PingError> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| PingError::Parse(e.to_string()))?;
    if !value.get("choices").is_some_and(serde_json::Value::is_array) {
        return Err(PingError::Parse("response is not a chat completion (no choices)".to_string()));
    }
    Ok(value.get("model").and_then(|m| m.as_str()).map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ask_messages_split_prompt_and_input() {
        let msgs = messages_for_ask("do the thing", "the content");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "system");
        assert_eq!(msgs[0].content.as_deref(), Some("do the thing"));
        assert_eq!(msgs[1].role, "user");
        assert_eq!(msgs[1].content.as_deref(), Some("the content"));
    }

    #[test]
    fn ask_messages_collapse_when_no_input() {
        let msgs = messages_for_ask("just ask this", "   ");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, "user");
    }

    #[test]
    fn request_body_serializes_expected_fields() {
        let messages = messages_for_ask("hello", "");
        let body = ChatRequest {
            model: "my-model",
            messages: &messages,
            temperature: 0.0,
            max_tokens: 24,
            tools: None,
            tool_choice: None,
        };
        let json = serde_json::to_string(&body).unwrap();
        assert!(json.contains("\"model\":\"my-model\""));
        assert!(json.contains("\"temperature\":0.0"));
        assert!(json.contains("\"max_tokens\":24"));
        assert!(json.contains("\"role\":\"user\""));
        assert!(json.contains("\"content\":\"hello\""));
        // With no tools, the request stays byte-identical to the pre-tool shape.
        assert!(!json.contains("tools"), "tools must be omitted when None: {json}");
        assert!(!json.contains("tool_choice"));
    }

    #[test]
    fn request_body_includes_tools_when_present() {
        let messages = messages_for_ask("hello", "");
        let specs = vec![ToolSpec {
            kind: "function",
            function: ToolFunction {
                name: "json.format".to_string(),
                description: "pretty-print JSON".to_string(),
                parameters: serde_json::json!({"type": "object"}),
            },
        }];
        let body = ChatRequest {
            model: "m",
            messages: &messages,
            temperature: 0.0,
            max_tokens: 24,
            tools: Some(&specs),
            tool_choice: Some("auto"),
        };
        let json = serde_json::to_string(&body).unwrap();
        assert!(json.contains("\"tools\":["));
        assert!(json.contains("\"type\":\"function\""));
        assert!(json.contains("\"name\":\"json.format\""));
        assert!(json.contains("\"tool_choice\":\"auto\""));
    }

    #[test]
    fn parse_response_reads_a_tool_call() {
        // A tool-call turn: content is null and a tool_calls array is present.
        let raw = r#"{"choices":[{"finish_reason":"tool_calls","message":{
            "role":"assistant","content":null,
            "tool_calls":[{"id":"call_1","type":"function",
                "function":{"name":"json.format","arguments":"{\"input\":\"{}\"}"}}]}}]}"#;
        let choice = parse_response(raw).unwrap();
        assert!(choice.message.content.is_none());
        let calls = choice.message.tool_calls.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].function.name, "json.format");
        assert_eq!(calls[0].function.arguments, "{\"input\":\"{}\"}");
        // The same body has no textual content to extract.
        assert_eq!(parse_content(raw).unwrap(), "");
    }

    #[test]
    fn assistant_and_tool_messages_serialize() {
        let assistant = Message::assistant(
            None,
            vec![ToolCallWire {
                id: "call_1".to_string(),
                kind: "function",
                function: FunctionCallWire {
                    name: "web.search".to_string(),
                    arguments: "{\"query\":\"tokio\"}".to_string(),
                },
            }],
        );
        let json = serde_json::to_string(&assistant).unwrap();
        assert!(json.contains("\"role\":\"assistant\""));
        assert!(json.contains("\"tool_calls\":["));
        assert!(json.contains("\"name\":\"web.search\""));
        // Null content is omitted rather than sent as an empty string.
        assert!(!json.contains("\"content\""));

        let tool = Message::tool("call_1".to_string(), "result body".to_string());
        let json = serde_json::to_string(&tool).unwrap();
        assert!(json.contains("\"role\":\"tool\""));
        assert!(json.contains("\"tool_call_id\":\"call_1\""));
        assert!(json.contains("\"content\":\"result body\""));
    }

    // A two-round agentic loop against a one-shot mock: the first response asks
    // for a tool call, the second (after the tool result is fed back) answers.
    #[test]
    fn ask_agentic_runs_a_tool_then_answers() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let bodies = [
                r#"{"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"json.format","arguments":"{\"input\":\"{}\"}"}}]}}]}"#,
                r#"{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"It is valid JSON."}}]}"#,
            ];
            let mut requests = Vec::new();
            for body in bodies {
                let (mut stream, _) = listener.accept().unwrap();
                requests.push(read_http_request(&mut stream));
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
            requests
        });

        let base = format!("http://{addr}/v1");
        let remote = Remote::new(base, "test-model", None);
        let tools = vec![ToolDef {
            name: "json.format".to_string(),
            description: "pretty-print JSON".to_string(),
            params_schema: serde_json::json!({"type": "object"}),
        }];
        let mut seen: Vec<String> = Vec::new();
        let mut exec = |call: &ToolCall| {
            seen.push(call.name.clone());
            ToolCallResult { content: "{}".to_string() }
        };
        let mut events = Vec::new();
        let answer = remote
            .ask_agentic("sys", "is this valid?", "{}", &tools, &mut exec, &mut |e| events.push(e), 4)
            .unwrap();

        assert_eq!(answer, "It is valid JSON.");
        assert_eq!(seen, vec!["json.format".to_string()]);
        // The loop narrates itself: one call event, one result event.
        assert!(matches!(&events[0], AgentEvent::ToolCall { name, .. } if name == "json.format"));
        assert!(matches!(&events[1], AgentEvent::ToolResult { name, .. } if name == "json.format"));

        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2, "expected one tool round-trip then the answer");
        // The first request advertises the tool; the second carries the tool result.
        assert!(requests[0].to_lowercase().contains("\"tools\":["));
        assert!(requests[1].to_lowercase().contains("\"role\":\"tool\""));

        fn read_http_request(stream: &mut TcpStream) -> String {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = stream.read(&mut tmp).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        }
    }

    #[test]
    fn split_think_extracts_inline_reasoning() {
        let (t, rest) = split_think("<think>ponder</think>the answer");
        assert_eq!(t.as_deref(), Some("ponder"));
        assert_eq!(rest, "the answer");

        // No span, or an unterminated one, passes through untouched.
        assert_eq!(split_think("plain"), (None, "plain".to_string()));
        assert_eq!(split_think("<think>oops"), (None, "<think>oops".to_string()));
    }

    #[test]
    fn response_message_reads_reasoning_content_and_alias() {
        let raw = r#"{"choices":[{"message":{"role":"assistant","content":"x","reasoning_content":"deep thought"}}]}"#;
        let choice = parse_response(raw).unwrap();
        assert_eq!(choice.message.reasoning_content.as_deref(), Some("deep thought"));

        let raw = r#"{"choices":[{"message":{"role":"assistant","content":"x","reasoning":"alias thought"}}]}"#;
        let choice = parse_response(raw).unwrap();
        assert_eq!(choice.message.reasoning_content.as_deref(), Some("alias thought"));
    }

    #[test]
    fn parse_content_extracts_first_choice() {
        let raw = r#"{"id":"x","choices":[
            {"index":0,"message":{"role":"assistant","content":"  base64  "}}
        ]}"#;
        assert_eq!(parse_content(raw).unwrap(), "base64");
    }

    #[test]
    fn parse_content_errors_on_no_choices() {
        let raw = r#"{"choices":[]}"#;
        assert!(parse_content(raw).is_err());
    }

    #[test]
    fn parse_content_errors_on_garbage() {
        assert!(parse_content("not json at all").is_err());
    }

    #[test]
    fn ping_parses_model_when_present() {
        let raw = r#"{"model":"served-model","choices":[{"message":{"content":"pong"}}]}"#;
        assert_eq!(parse_ping_model(raw).unwrap(), Some("served-model".to_string()));
    }

    #[test]
    fn ping_model_is_none_when_absent_but_valid() {
        let raw = r#"{"choices":[{"message":{"content":"pong"}}]}"#;
        assert_eq!(parse_ping_model(raw).unwrap(), None);
    }

    #[test]
    fn ping_rejects_non_json_body() {
        assert!(matches!(parse_ping_model("<html>oops</html>"), Err(PingError::Parse(_))));
    }

    #[test]
    fn ping_rejects_json_without_choices() {
        // Valid JSON, but not a chat-completions shape.
        assert!(matches!(parse_ping_model(r#"{"model":"x"}"#), Err(PingError::Parse(_))));
    }

    #[test]
    fn ping_status_distinguishes_auth_and_missing() {
        assert!(matches!(status_to_ping_error(401, "nope"), PingError::Unauthorized));
        assert!(matches!(status_to_ping_error(404, ""), PingError::NotFound));
        match status_to_ping_error(500, "kaboom") {
            PingError::Http { status, detail } => {
                assert_eq!(status, 500);
                assert!(detail.contains("kaboom"));
            }
            other => panic!("expected Http, got {other:?}"),
        }
    }

    // Happy-path end-to-end against a one-shot localhost mock (no dev-deps: a
    // std TcpListener speaking just enough HTTP/1.1).
    #[test]
    fn ask_with_round_trips_against_local_mock() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_http_request(&mut stream);
            let body =
                r#"{"choices":[{"message":{"role":"assistant","content":"json.format"}}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            request
        });

        let base = format!("http://{addr}/v1");
        let remote = Remote::new(base, "test-model", Some("secret-key".to_string()));
        let out = remote.ask_with("classify this", "what is it?", "{\"a\":1}").unwrap();
        assert_eq!(out, "json.format");

        let request = server.join().unwrap().to_lowercase();
        assert!(request.contains("post /v1/chat/completions"));
        assert!(request.contains("authorization: bearer secret-key"));
        assert!(request.contains("\"model\":\"test-model\""));
        assert!(request.contains("\"temperature\":0.0"));
        // A non-empty system rides in a real system turn ahead of the user turn.
        assert!(request.contains("\"role\":\"system\""));
        assert!(request.contains("classify this"));

        // Read a full HTTP request (headers + Content-Length body) off the wire.
        fn read_http_request(stream: &mut TcpStream) -> String {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = stream.read(&mut tmp).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|line| {
                            let lower = line.to_ascii_lowercase();
                            lower
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        }
    }

    // Ping round-trip against a one-shot localhost mock: verifies the request
    // shape (bounded max_tokens, chosen model) and that the served model id and
    // a round-trip duration come back.
    #[test]
    fn ping_round_trips_against_local_mock() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_http_request(&mut stream);
            let body = r#"{"model":"served-model","choices":[{"message":{"role":"assistant","content":"pong"}}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            request
        });

        let base = format!("http://{addr}/v1");
        let remote = Remote::new(base, "test-model", Some("secret-key".to_string()));
        let report = remote.ping().unwrap();
        assert_eq!(report.model.as_deref(), Some("served-model"));
        // The measured round-trip is real and bounded (well under the timeout).
        assert!(report.round_trip < Duration::from_secs(120));

        let request = server.join().unwrap().to_lowercase();
        assert!(request.contains("post /v1/chat/completions"));
        assert!(request.contains("authorization: bearer secret-key"));
        assert!(request.contains("\"model\":\"test-model\""));
        assert!(request.contains("\"max_tokens\":8"));

        fn read_http_request(stream: &mut TcpStream) -> String {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = stream.read(&mut tmp).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        }
    }
}
