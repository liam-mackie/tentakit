//! `web.fetch` — a plain HTTP(S) GET ("a full curl") for the agentic ask loop.
//! Agent-only: the router never suggests it for pasted text, but the agent may
//! reach for it after a search. Deny-by-default in the agent's allow-list, size-
//! capped, and it refuses obviously-internal hosts to blunt the SSRF surface.

use crate::tool::*;
use std::net::IpAddr;
use std::time::Duration;

/// The furthest we read of a response body — enough to answer a question without
/// flooding a small model's context.
const MAX_BODY_CHARS: usize = 8000;

pub struct WebFetch;

impl Tool for WebFetch {
    fn id(&self) -> &'static str {
        "web.fetch"
    }
    fn name(&self) -> &'static str {
        "Web Fetch"
    }
    fn category(&self) -> Category {
        Category::System
    }
    fn description(&self) -> &'static str {
        "Fetch a URL over HTTP(S) and return the status and text body. Give the URL as `url`."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["web", "fetch", "http", "get", "curl", "url", "download"]
    }
    /// Agent-only: kept off the classifier and the palette-paste suggestions.
    fn agent_only(&self) -> bool {
        true
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::text("url", "URL", "")]
    }

    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        // Prefer an explicit `url` argument; fall back to the input text.
        let raw = params.get("url").filter(|u| !u.trim().is_empty()).unwrap_or(input.as_str());
        let url = raw.trim();
        if url.is_empty() {
            return Err(ToolError::NoInput);
        }
        fetch(url)
    }
}

/// GET `url` and render `HTTP <status>\n\n<body>` (body capped). Split out so the
/// guard logic is unit-testable without a network.
fn fetch(url: &str) -> Result<Output, ToolError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| ToolError::Invalid(format!("not a valid URL: {url}")))?;
    guard_url(&parsed)?;

    crate::ai::ensure_tls();
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| ToolError::Other(e.to_string()))?;

    let resp = client.get(parsed).send().map_err(|e| ToolError::Other(fetch_error(&e)))?;
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    let (clipped, truncated) = clip(body.trim(), MAX_BODY_CHARS);

    let mut out = format!("HTTP {}\n\n{clipped}", status.as_u16());
    if truncated {
        out.push_str("\n[body truncated]");
    }
    Ok(Output::mono(out))
}

const USER_AGENT: &str = concat!("tentakit/", env!("CARGO_PKG_VERSION"));

/// Reject schemes other than http/https and hosts that resolve to loopback,
/// private, or link-local space — a best-effort SSRF guard, not a complete one.
fn guard_url(url: &reqwest::Url) -> Result<(), ToolError> {
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(ToolError::Invalid(format!("unsupported URL scheme: {other}"))),
    }
    let Some(host) = url.host_str() else {
        return Err(ToolError::Invalid("URL has no host".into()));
    };
    if is_blocked_host(host) {
        return Err(ToolError::Invalid(format!("refusing to fetch an internal host: {host}")));
    }
    Ok(())
}

/// Whether `host` names a local/internal target the fetcher must not reach.
fn is_blocked_host(host: &str) -> bool {
    let host = host.trim_matches(|c| c == '[' || c == ']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
        }
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.is_unspecified() || v6.is_unique_local() || v6.is_unicast_link_local()
        }
        // A bare hostname: allow it (we can't cheaply resolve it here).
        Err(_) => false,
    }
}

/// A terse reason for a failed request.
fn fetch_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "the request timed out".to_string()
    } else if e.is_connect() {
        "could not connect".to_string()
    } else {
        e.to_string()
    }
}

/// Truncate to at most `max` chars, reporting whether it was cut.
fn clip(s: &str, max: usize) -> (&str, bool) {
    match s.char_indices().nth(max) {
        Some((byte_idx, _)) => (&s[..byte_idx], true),
        None => (s, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_loopback_and_private_hosts() {
        assert!(is_blocked_host("localhost"));
        assert!(is_blocked_host("127.0.0.1"));
        assert!(is_blocked_host("10.0.0.5"));
        assert!(is_blocked_host("192.168.1.1"));
        assert!(is_blocked_host("169.254.1.1"));
        assert!(is_blocked_host("0.0.0.0"));
        assert!(is_blocked_host("[::1]"));
        // Public hosts are allowed.
        assert!(!is_blocked_host("example.com"));
        assert!(!is_blocked_host("crates.io"));
        assert!(!is_blocked_host("1.1.1.1"));
    }

    #[test]
    fn guard_rejects_bad_scheme_and_internal_hosts() {
        let file = reqwest::Url::parse("file:///etc/passwd").unwrap();
        assert!(guard_url(&file).is_err());
        let local = reqwest::Url::parse("http://127.0.0.1:8080/admin").unwrap();
        assert!(guard_url(&local).is_err());
        let ok = reqwest::Url::parse("https://crates.io/api/v1/crates/tokio").unwrap();
        assert!(guard_url(&ok).is_ok());
    }

    #[test]
    fn empty_input_is_no_input() {
        let out = WebFetch.run(&Input::Empty, &Params::new());
        assert!(matches!(out, Err(ToolError::NoInput)));
    }

    #[test]
    fn invalid_url_is_rejected() {
        let params = Params::new().with("url", "not a url");
        assert!(matches!(WebFetch.run(&Input::Empty, &params), Err(ToolError::Invalid(_))));
    }
}
