//! The native Anthropic Messages API provider (`POST {base_url}/v1/messages`).
//! Tool calling uses the API's own `tool_use`/`tool_result` blocks, and
//! adaptive thinking is requested with summarized display so the loop can
//! surface the model's reasoning as [`AgentEvent::Thinking`] events.
//!
//! Requests and responses are handled as raw `serde_json::Value`s rather than
//! typed structs: the agentic loop must echo assistant content (including
//! signed thinking blocks) back to the API byte-faithfully, and an untyped
//! round-trip can never drop a field it didn't know about.

use super::{
    AgentEvent, AiError, PingError, PingReport, Provider, ToolCall, ToolCallResult, ToolDef, Turn,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::BufRead;
use std::time::{Duration, Instant};

/// Free-form replies get room; the agentic loop gets more because adaptive
/// thinking and tool arguments (a whole buffer for `editor.replace`) both
/// count against the cap.
const MAX_ASK_TOKENS: usize = 1024;
const MAX_AGENT_TOKENS: usize = 8192;
/// A ping only proves the endpoint answers; it never needs real output.
const PING_MAX_TOKENS: usize = 8;

/// The API version every request pins.
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// An Anthropic Messages endpoint. `base_url` is scheme + host (any proxy
/// prefix included) — `/v1/messages` is appended here.
pub struct Anthropic {
    base_url: String,
    model: String,
    api_key: String,
    client: reqwest::blocking::Client,
    /// The agentic loop streams (SSE) so thinking surfaces live and a long
    /// generation can't hit a total-request timeout; this client has no overall
    /// deadline — a stalled *connection* still fails via the connect timeout.
    stream_client: reqwest::blocking::Client,
}

impl Anthropic {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>, api_key: impl Into<String>) -> Self {
        super::ensure_tls();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_default();
        let stream_client = reqwest::blocking::Client::builder()
            .timeout(None)
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default();
        Self {
            base_url: base_url.into(),
            model: model.into(),
            api_key: api_key.into(),
            client,
            stream_client,
        }
    }

    fn url(&self) -> String {
        format!("{}/v1/messages", self.base_url.trim_end_matches('/'))
    }

    /// POST a Messages request and return the parsed response body, folding the
    /// API's structured error (`{"error":{"type","message"}}`) into the message
    /// on a non-2xx.
    fn send(&self, body: &Value) -> Result<Value, AiError> {
        let resp = self
            .client
            .post(self.url())
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(body)
            .send()
            .map_err(map_send_error)?;

        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            return Err(AiError::Request(http_error_detail(status.as_u16(), &text)));
        }
        serde_json::from_str(&text)
            .map_err(|e| AiError::Request(format!("could not parse server response: {e}")))
    }

    /// POST a streaming Messages request (SSE), emitting each thinking delta
    /// through `on_thinking` as it arrives, and return the response
    /// reconstructed into the same `{content, stop_reason}` shape [`send`]
    /// produces — thinking signatures and tool inputs included, so the echo
    /// back to the API stays byte-faithful.
    fn send_stream(
        &self,
        body: &Value,
        on_thinking: &mut dyn FnMut(&str),
    ) -> Result<Value, AiError> {
        let mut body = body.clone();
        body["stream"] = json!(true);
        let resp = self
            .stream_client
            .post(self.url())
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body)
            .send()
            .map_err(map_send_error)?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().unwrap_or_default();
            return Err(AiError::Request(http_error_detail(status.as_u16(), &text)));
        }

        let mut blocks: Vec<Value> = Vec::new();
        let mut partial_inputs: HashMap<usize, String> = HashMap::new();
        let mut stop_reason = Value::Null;

        for line in std::io::BufReader::new(resp).lines() {
            let line = line.map_err(|e| AiError::Request(format!("stream read failed: {e}")))?;
            let Some(data) = line.strip_prefix("data:") else { continue };
            let Ok(event) = serde_json::from_str::<Value>(data.trim()) else { continue };
            let index = event["index"].as_u64().unwrap_or(0) as usize;

            match event["type"].as_str().unwrap_or("") {
                "content_block_start" => {
                    while blocks.len() <= index {
                        blocks.push(Value::Null);
                    }
                    blocks[index] = event["content_block"].clone();
                }
                "content_block_delta" if index < blocks.len() => {
                    let delta = &event["delta"];
                    match delta["type"].as_str().unwrap_or("") {
                        "thinking_delta" => {
                            let piece = delta["thinking"].as_str().unwrap_or("");
                            append_str(&mut blocks[index], "thinking", piece);
                            on_thinking(piece);
                        }
                        "text_delta" => {
                            append_str(&mut blocks[index], "text", delta["text"].as_str().unwrap_or(""));
                        }
                        "signature_delta" => {
                            append_str(
                                &mut blocks[index],
                                "signature",
                                delta["signature"].as_str().unwrap_or(""),
                            );
                        }
                        "input_json_delta" => {
                            partial_inputs
                                .entry(index)
                                .or_default()
                                .push_str(delta["partial_json"].as_str().unwrap_or(""));
                        }
                        _ => {}
                    }
                }
                "content_block_stop" => {
                    // A finished thinking block gets a paragraph break so the
                    // next block's narration doesn't run into it.
                    if index < blocks.len() && blocks[index]["type"] == "thinking" {
                        on_thinking("\n\n");
                    }
                    if let Some(buf) = partial_inputs.remove(&index)
                        && index < blocks.len()
                        && let Ok(input) = serde_json::from_str::<Value>(&buf)
                    {
                        blocks[index]["input"] = input;
                    }
                }
                "message_delta" => {
                    if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                        stop_reason = json!(reason);
                    }
                }
                "message_stop" => break,
                "error" => {
                    let message = event["error"]["message"].as_str().unwrap_or("stream error");
                    return Err(AiError::Request(message.to_string()));
                }
                // message_start / ping / unknown: nothing to do.
                _ => {}
            }
        }

        blocks.retain(|b| !b.is_null());
        Ok(json!({ "content": blocks, "stop_reason": stop_reason }))
    }

    /// The common request skeleton. `thinking` requests adaptive thinking with
    /// summarized display (so thinking blocks carry readable text); plain asks
    /// leave the parameter out and take the model's default.
    fn body(
        &self,
        system: &str,
        messages: &[Value],
        tools: Option<&[Value]>,
        forbid_tools: bool,
        max_tokens: usize,
        thinking: bool,
    ) -> Value {
        let mut body = json!({
            "model": self.model,
            "max_tokens": max_tokens,
            "messages": messages,
        });
        if !system.trim().is_empty() {
            body["system"] = json!(system);
        }
        if let Some(tools) = tools {
            body["tools"] = json!(tools);
            if forbid_tools {
                body["tool_choice"] = json!({"type": "none"});
            }
        }
        if thinking {
            body["thinking"] = json!({"type": "adaptive", "display": "summarized"});
        }
        body
    }
}

impl Provider for Anthropic {
    fn ask_with(
        &self,
        system: &str,
        question: &str,
        context: &str,
        history: &[Turn],
    ) -> Result<String, AiError> {
        let messages = opening_messages(question, context, history);
        let resp = self.send(&self.body(system, &messages, None, false, MAX_ASK_TOKENS, false))?;
        answer_or_refusal(&resp)
    }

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

        let specs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.params_schema,
                })
            })
            .collect();

        let mut messages = opening_messages(question, context, history);

        for _ in 0..max_steps {
            // Streamed, so thinking narrates live (delta by delta) rather than
            // landing all at once when the round completes.
            let body = self.body(system, &messages, Some(&specs), false, MAX_AGENT_TOKENS, true);
            let resp = self
                .send_stream(&body, &mut |piece| events(AgentEvent::Thinking(piece.to_string())))?;
            let content = resp["content"].as_array().cloned().unwrap_or_default();
            let calls = tool_uses(&content);

            if calls.is_empty() || resp["stop_reason"] == "refusal" {
                return answer_or_refusal(&resp);
            }

            // Prose the model wrote alongside its calls (the thinking itself
            // already streamed), then the calls. The assistant content is
            // echoed back verbatim — the API needs its own thinking/tool_use
            // blocks (signatures included) untouched in the next turn.
            emit_narration(&content, events);
            messages.push(json!({"role": "assistant", "content": content}));

            let mut results = Vec::new();
            for (id, call) in &calls {
                events(AgentEvent::ToolCall {
                    name: call.name.clone(),
                    args: call.arguments.to_string(),
                });
                let result = exec(call);
                events(AgentEvent::ToolResult {
                    name: call.name.clone(),
                    content: result.content.clone(),
                });
                results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": result.content,
                }));
            }
            messages.push(json!({"role": "user", "content": results}));
        }

        // Out of steps: one more round with tools forbidden forces an answer.
        let body = self.body(system, &messages, Some(&specs), true, MAX_AGENT_TOKENS, true);
        let resp = self
            .send_stream(&body, &mut |piece| events(AgentEvent::Thinking(piece.to_string())))?;
        answer_or_refusal(&resp)
    }
}

impl Anthropic {
    /// Probe the endpoint with a throwaway completion — enough to back a "Test"
    /// button. Mirrors `Remote::ping`: round-trip time plus the model id the
    /// server reports, with 401/404 called out specifically.
    pub fn ping(&self) -> Result<PingReport, PingError> {
        let messages = vec![json!({"role": "user", "content": "ping"})];
        let body = self.body("", &messages, None, false, PING_MAX_TOKENS, false);

        let start = Instant::now();
        let resp = self
            .client
            .post(self.url())
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body)
            .send()
            .map_err(map_ping_send_error)?;
        let round_trip = start.elapsed();

        let status = resp.status();
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            return Err(match status.as_u16() {
                401 => PingError::Unauthorized,
                404 => PingError::NotFound,
                code => PingError::Http {
                    status: code,
                    detail: api_error_message(&text)
                        .map(|m| format!(": {m}"))
                        .unwrap_or_default(),
                },
            });
        }

        let value: Value =
            serde_json::from_str(&text).map_err(|e| PingError::Parse(e.to_string()))?;
        if value["type"] != "message" {
            return Err(PingError::Parse(
                "response is not an Anthropic message (no type)".to_string(),
            ));
        }
        let model = value["model"].as_str().map(str::to_string);
        Ok(PingReport { round_trip, model })
    }
}

/// The opening `messages` array for an ask: the ongoing ask's prior exchanges
/// replayed as user/assistant turns, then the live user turn (context +
/// question). The system prompt rides separately in the request body, so it is
/// not part of this array. The agentic loop grows it with tool turns.
fn opening_messages(question: &str, context: &str, history: &[Turn]) -> Vec<Value> {
    let mut messages = Vec::with_capacity(history.len() * 2 + 1);
    for turn in history {
        messages.push(json!({"role": "user", "content": turn.question}));
        messages.push(json!({"role": "assistant", "content": turn.answer}));
    }
    messages.push(json!({"role": "user", "content": super::ask_user_turn(context, question)}));
    messages
}

/// The `(tool_use_id, call)` pairs in a response's content blocks.
fn tool_uses(content: &[Value]) -> Vec<(String, ToolCall)> {
    content
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .filter_map(|b| {
            let id = b["id"].as_str()?.to_string();
            let name = b["name"].as_str()?.to_string();
            Some((id, ToolCall { name, arguments: b["input"].clone() }))
        })
        .collect()
}

/// Emit the assistant's interim prose — text blocks riding alongside tool
/// calls — as Thinking paragraphs. The model's actual thinking blocks are not
/// re-emitted here: they already streamed live via [`Anthropic::send_stream`].
/// Without calls the prose is the final answer, which the caller returns.
fn emit_narration(content: &[Value], events: &mut dyn FnMut(AgentEvent)) {
    if !content.iter().any(|b| b["type"] == "tool_use") {
        return;
    }
    for block in content {
        if block["type"] == "text"
            && let Some(text) = block["text"].as_str()
            && !text.trim().is_empty()
        {
            // The trailing break keeps coalesced trace paragraphs apart.
            events(AgentEvent::Thinking(format!("{}\n\n", text.trim())));
        }
    }
}

/// Append `piece` to the string at `block[key]`, creating it when absent —
/// how streamed deltas accumulate into their content block.
fn append_str(block: &mut Value, key: &str, piece: &str) {
    match &mut block[key] {
        Value::String(s) => s.push_str(piece),
        slot => *slot = json!(piece),
    }
}

/// The response's text as the answer, or a readable error when the model (or a
/// safety classifier) declined — a refusal arrives as HTTP 200, so it must be
/// caught here rather than in the transport.
fn answer_or_refusal(resp: &Value) -> Result<String, AiError> {
    if resp["stop_reason"] == "refusal" {
        return Err(AiError::Request("the model declined this request".to_string()));
    }
    Ok(joined_text(resp))
}

/// Every text block's content, joined — thinking and tool blocks are skipped.
fn joined_text(resp: &Value) -> String {
    resp["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// A non-2xx as one readable line, preferring the API's structured message.
fn http_error_detail(status: u16, body: &str) -> String {
    match api_error_message(body) {
        Some(message) => format!("server returned HTTP {status}: {message}"),
        None => format!("server returned HTTP {status}"),
    }
}

/// The `error.message` out of an Anthropic error body, if that is what this is.
fn api_error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    value["error"]["message"].as_str().map(str::to_string)
}

fn map_send_error(e: reqwest::Error) -> AiError {
    if e.is_connect() {
        AiError::Request("could not connect to the AI server (is the URL right?)".to_string())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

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

    /// Serve `bodies` in order on a fresh localhost listener, returning the
    /// requests received.
    fn mock_server(bodies: Vec<&'static str>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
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
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn body_shape_carries_system_tools_and_thinking() {
        let a = Anthropic::new("http://x", "claude-opus-4-8", "k");
        let messages = vec![json!({"role": "user", "content": "hi"})];
        let tools = vec![json!({"name": "t", "description": "d", "input_schema": {"type": "object"}})];
        let body = a.body("sys", &messages, Some(&tools), true, 100, true);
        assert_eq!(body["model"], "claude-opus-4-8");
        assert_eq!(body["max_tokens"], 100);
        assert_eq!(body["system"], "sys");
        assert_eq!(body["tools"][0]["name"], "t");
        assert_eq!(body["tool_choice"]["type"], "none");
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["thinking"]["display"], "summarized");

        // A plain ask omits system/tools/thinking entirely.
        let plain = a.body("  ", &messages, None, false, 8, false);
        assert!(plain.get("system").is_none());
        assert!(plain.get("tools").is_none());
        assert!(plain.get("thinking").is_none());
    }

    #[test]
    fn joined_text_skips_thinking_and_tool_blocks() {
        let resp = json!({
            "content": [
                {"type": "thinking", "thinking": "hmm", "signature": "s"},
                {"type": "text", "text": "first"},
                {"type": "tool_use", "id": "t1", "name": "x", "input": {}},
                {"type": "text", "text": "second"},
            ],
            "stop_reason": "end_turn",
        });
        assert_eq!(joined_text(&resp), "first\nsecond");
        assert_eq!(answer_or_refusal(&resp).unwrap(), "first\nsecond");
    }

    #[test]
    fn refusal_is_an_error_not_an_answer() {
        let resp = json!({"content": [], "stop_reason": "refusal"});
        assert!(answer_or_refusal(&resp).is_err());
    }

    #[test]
    fn tool_uses_extract_id_name_and_input() {
        let content = vec![
            json!({"type": "text", "text": "calling"}),
            json!({"type": "tool_use", "id": "tu_1", "name": "web.search", "input": {"query": "tokio"}}),
        ];
        let calls = tool_uses(&content);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "tu_1");
        assert_eq!(calls[0].1.name, "web.search");
        assert_eq!(calls[0].1.arguments["query"], "tokio");
    }

    #[test]
    fn emit_narration_reports_interim_prose_only() {
        // Thinking blocks are NOT re-emitted (they streamed live); prose next
        // to a tool call is narration and gets a paragraph break.
        let content = vec![
            json!({"type": "thinking", "thinking": "plan the call", "signature": "s"}),
            json!({"type": "text", "text": "Let me search."}),
            json!({"type": "tool_use", "id": "t", "name": "web.search", "input": {}}),
        ];
        let mut seen = Vec::new();
        emit_narration(&content, &mut |e| seen.push(e));
        assert_eq!(seen.len(), 1);
        assert!(matches!(&seen[0], AgentEvent::Thinking(t) if t == "Let me search.\n\n"));

        // Without tool calls, prose is the answer, not thinking.
        let answer_only = vec![json!({"type": "text", "text": "the answer"})];
        let mut seen = Vec::new();
        emit_narration(&answer_only, &mut |e| seen.push(e));
        assert!(seen.is_empty());
    }

    #[test]
    fn append_str_grows_or_creates_the_field() {
        let mut block = json!({"type": "thinking", "thinking": "he"});
        append_str(&mut block, "thinking", "llo");
        assert_eq!(block["thinking"], "hello");
        append_str(&mut block, "signature", "sig");
        assert_eq!(block["signature"], "sig");
    }

    #[test]
    fn api_error_message_reads_structured_errors() {
        let body = r#"{"type":"error","error":{"type":"authentication_error","message":"bad key"}}"#;
        assert_eq!(api_error_message(body), Some("bad key".to_string()));
        assert_eq!(api_error_message("<html>"), None);
        assert_eq!(http_error_detail(500, "junk"), "server returned HTTP 500");
    }

    #[test]
    fn ask_with_round_trips_and_sends_anthropic_headers() {
        let (base, server) = mock_server(vec![
            r#"{"type":"message","content":[{"type":"text","text":"hello there"}],"stop_reason":"end_turn","model":"claude-opus-4-8"}"#,
        ]);
        let a = Anthropic::new(base, "claude-opus-4-8", "secret-key");
        let out = a.ask_with("be brief", "hi?", "ctx", &[]).unwrap();
        assert_eq!(out, "hello there");

        let requests = server.join().unwrap();
        let req = requests[0].to_lowercase();
        assert!(req.contains("post /v1/messages"));
        assert!(req.contains("x-api-key: secret-key"));
        assert!(req.contains("anthropic-version: 2023-06-01"));
        assert!(req.contains("\"system\":\"be brief\""));
    }

    /// An SSE body: `data:` lines separated by blank lines, message_stop last.
    fn sse(events: &[&str]) -> &'static str {
        let body: String =
            events.iter().map(|e| format!("data: {e}\n\n")).collect::<Vec<_>>().join("");
        Box::leak(body.into_boxed_str())
    }

    // A two-round agentic loop over SSE: the first response streams thinking
    // deltas and assembles a tool call from input_json deltas; the second
    // streams the answer. The signed thinking block must be echoed back intact.
    #[test]
    fn ask_agentic_streams_thinking_and_runs_a_tool() {
        let round1 = sse(&[
            r#"{"type":"message_start","message":{}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"need to "}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"search"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig1"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu_1","name":"web.search","input":{}}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"tokio\"}"}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let round2 = sse(&[
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Tokio is an async runtime."}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let (base, server) = mock_server(vec![round1, round2]);
        let a = Anthropic::new(base, "claude-opus-4-8", "k");
        let tools = vec![ToolDef {
            name: "web.search".to_string(),
            description: "search".to_string(),
            params_schema: json!({"type": "object"}),
        }];
        let mut seen_calls = Vec::new();
        let mut exec = |call: &ToolCall| {
            seen_calls.push(call.arguments["query"].as_str().unwrap_or_default().to_string());
            ToolCallResult { content: "result body".to_string() }
        };
        let mut events = Vec::new();
        let answer = a
            .ask_agentic("sys", "what is tokio?", "", &[], &tools, &mut exec, &mut |e| events.push(e), 4)
            .unwrap();

        assert_eq!(answer, "Tokio is an async runtime.");
        // The tool input was assembled from the streamed partial JSON.
        assert_eq!(seen_calls, vec!["tokio".to_string()]);
        // Thinking streamed delta by delta, then the block break, then the call.
        let texts: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Thinking(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts.concat().trim(), "need to search");
        assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "web.search")));
        assert!(events.iter().any(
            |e| matches!(e, AgentEvent::ToolResult { content, .. } if content == "result body")
        ));

        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2);
        // Both rounds stream, advertise tools, and request thinking; the second
        // echoes the signed thinking block and answers with a tool_result.
        assert!(requests[0].contains("\"stream\":true"));
        assert!(requests[0].contains("\"input_schema\""));
        assert!(requests[0].contains("\"thinking\""));
        assert!(requests[1].contains("\"signature\":\"sig1\""));
        assert!(requests[1].contains("\"thinking\":\"need to search\""));
        assert!(requests[1].contains("\"tool_use_id\":\"tu_1\""));
        assert!(requests[1].contains("\"tool_result\""));
    }

    #[test]
    fn ping_round_trips_and_maps_auth_errors() {
        let (base, server) = mock_server(vec![
            r#"{"type":"message","content":[{"type":"text","text":"pong"}],"stop_reason":"max_tokens","model":"claude-opus-4-8"}"#,
        ]);
        let a = Anthropic::new(base, "claude-opus-4-8", "k");
        let report = a.ping().unwrap();
        assert_eq!(report.model.as_deref(), Some("claude-opus-4-8"));
        assert!(report.round_trip < Duration::from_secs(120));
        server.join().unwrap();

        // A non-message JSON body is a parse failure, not a success.
        let (base, server) = mock_server(vec![r#"{"choices":[]}"#]);
        let a = Anthropic::new(base, "m", "k");
        assert!(matches!(a.ping(), Err(PingError::Parse(_))));
        server.join().unwrap();
    }
}
