//! A generic remote provider speaking the OpenAI-compatible chat-completions
//! protocol (`POST {base_url}/chat/completions`). One implementation covers
//! oMLX, LM Studio, vLLM, and hosted APIs — the user
//! points it at a base URL, names a model, and optionally supplies a key.

use super::{AiError, Provider, Suggestion};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Free-form replies get room; classification only needs a tool id.
const MAX_ASK_TOKENS: usize = 512;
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

    fn chat(&self, messages: Vec<Message>, max_tokens: usize) -> Result<String, AiError> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let body = ChatRequest {
            model: &self.model,
            messages: &messages,
            temperature: 0.0,
            max_tokens,
        };

        let mut req = self.client.post(url).json(&body);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }

        let resp = req.send().map_err(map_send_error)?;
        let status = resp.status();
        if !status.is_success() {
            // Include the server's body — OpenAI-style errors carry the reason.
            let detail = resp.text().unwrap_or_default();
            let detail = detail.trim();
            return Err(AiError::Request(if detail.is_empty() {
                format!("server returned HTTP {status}")
            } else {
                format!("server returned HTTP {status}: {detail}")
            }));
        }

        let raw = resp.text().map_err(|e| AiError::Request(e.to_string()))?;
        parse_content(&raw)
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

/// The outcome of a successful [`Remote::ping`].
#[derive(Debug, Clone)]
pub struct PingReport {
    /// Wall-clock time from sending the request to receiving the full response.
    pub round_trip: Duration,
    /// The model id the server reported, when the response carried one. Servers
    /// that echo the requested model, or substitute their own, surface it here.
    pub model: Option<String>,
}

/// Why a [`Remote::ping`] failed, split so the UI can give a targeted hint
/// rather than a single opaque string.
#[derive(Debug, thiserror::Error)]
pub enum PingError {
    #[error("could not connect to the AI server (is it running, and is the URL right?)")]
    Connect,
    #[error("the AI server timed out")]
    Timeout,
    #[error("unauthorized (HTTP 401) — check the API key")]
    Unauthorized,
    #[error("not found (HTTP 404) — check the base URL includes the right prefix, e.g. /v1")]
    NotFound,
    #[error("server returned HTTP {status}{detail}")]
    Http { status: u16, detail: String },
    #[error("could not parse the server response: {0}")]
    Parse(String),
    #[error("request failed: {0}")]
    Transport(String),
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
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [Message],
    temperature: f32,
    max_tokens: usize,
}

#[derive(Serialize)]
struct Message {
    role: &'static str,
    content: String,
}

impl Message {
    fn system(content: impl Into<String>) -> Self {
        Self { role: "system", content: content.into() }
    }
    fn user(content: impl Into<String>) -> Self {
        Self { role: "user", content: content.into() }
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: ResponseMessage,
}

#[derive(Deserialize)]
struct ResponseMessage {
    content: String,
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

/// Pull `choices[0].message.content` from a chat-completions response.
fn parse_content(raw: &str) -> Result<String, AiError> {
    let parsed: ChatResponse = serde_json::from_str(raw)
        .map_err(|e| AiError::Request(format!("could not parse server response: {e}")))?;
    match parsed.choices.into_iter().next() {
        Some(choice) => Ok(choice.message.content.trim().to_string()),
        None => Err(AiError::Request("server returned no choices".to_string())),
    }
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
        assert_eq!(msgs[0].content, "do the thing");
        assert_eq!(msgs[1].role, "user");
        assert_eq!(msgs[1].content, "the content");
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
        };
        let json = serde_json::to_string(&body).unwrap();
        assert!(json.contains("\"model\":\"my-model\""));
        assert!(json.contains("\"temperature\":0.0"));
        assert!(json.contains("\"max_tokens\":24"));
        assert!(json.contains("\"role\":\"user\""));
        assert!(json.contains("\"content\":\"hello\""));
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
