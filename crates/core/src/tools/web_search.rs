//! `web.search` — top web results for a query, for the agentic ask loop to gather
//! facts (then optionally `web.fetch` a hit). Agent-only and deny-by-default.
//!
//! Three pluggable backends: a keyless DuckDuckGo HTML scrape (the default), and
//! the Brave and Tavily JSON APIs (which need a key). The executor injects the
//! `backend`/`api_key` params from config; the model only supplies the `query`.

use crate::tool::*;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use std::time::Duration;

/// How many results we return — enough to choose a page to fetch, not a flood.
const MAX_RESULTS: usize = 5;

const USER_AGENT: &str = concat!("tentakit/", env!("CARGO_PKG_VERSION"));

/// One search hit rendered back to the model.
#[derive(Debug, Clone, PartialEq)]
struct SearchResult {
    title: String,
    url: String,
    snippet: String,
}

pub struct WebSearch;

impl Tool for WebSearch {
    fn id(&self) -> &'static str {
        "web.search"
    }
    fn name(&self) -> &'static str {
        "Web Search"
    }
    fn category(&self) -> Category {
        Category::System
    }
    fn description(&self) -> &'static str {
        "Search the web and return the top results (title, URL, snippet). Give the query as `query`."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["web", "search", "google", "duckduckgo", "lookup", "find"]
    }
    fn agent_only(&self) -> bool {
        true
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![
            ParamSpec::text("query", "Query", ""),
            ParamSpec::choice("backend", "Backend", vec!["duckduckgo", "brave", "tavily"], "duckduckgo"),
            ParamSpec::text("api_key", "API key", ""),
        ]
    }

    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        let query = params.get("query").filter(|q| !q.trim().is_empty()).unwrap_or(input.as_str());
        let query = query.trim();
        if query.is_empty() {
            return Err(ToolError::NoInput);
        }
        let backend = params.get_or("backend", "duckduckgo");
        let key = params.get_or("api_key", "").trim();

        crate::ai::ensure_tls();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(USER_AGENT)
            .build()
            .map_err(|e| ToolError::Other(e.to_string()))?;

        let results = match backend {
            "brave" => search_brave(&client, query, key),
            "tavily" => search_tavily(&client, query, key),
            _ => search_duckduckgo(&client, query),
        }
        .map_err(ToolError::Other)?;

        Ok(Output::mono(render_results(query, &results)))
    }
}

/// Render results as a compact numbered list, or a "no results" line.
fn render_results(query: &str, results: &[SearchResult]) -> String {
    if results.is_empty() {
        return format!("No results for \"{query}\".");
    }
    let mut out = format!("Results for \"{query}\":\n");
    for (i, r) in results.iter().enumerate() {
        out.push_str(&format!("\n{}. {}\n   {}", i + 1, r.title, r.url));
        if !r.snippet.is_empty() {
            out.push_str(&format!("\n   {}", r.snippet));
        }
    }
    out
}

/// Encode a query for a URL query string.
fn encode(query: &str) -> String {
    utf8_percent_encode(query, NON_ALPHANUMERIC).to_string()
}

// --- DuckDuckGo (keyless HTML) -----------------------------------------------

fn search_duckduckgo(client: &reqwest::blocking::Client, query: &str) -> Result<Vec<SearchResult>, String> {
    let url = format!("https://html.duckduckgo.com/html/?q={}", encode(query));
    let resp = client.get(url).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("search returned HTTP {}", resp.status().as_u16()));
    }
    let html = resp.text().map_err(|e| e.to_string())?;
    Ok(parse_ddg_html(&html))
}

/// Pull results out of the DuckDuckGo HTML page. Best-effort and tolerant: it
/// walks `result__a` anchors, decodes DuckDuckGo's redirect `href`, and grabs the
/// adjacent snippet. A markup change degrades to fewer/no results, never a panic.
fn parse_ddg_html(html: &str) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let mut rest = html;
    while out.len() < MAX_RESULTS {
        let Some(anchor) = rest.find("result__a") else { break };
        let after_class = &rest[anchor..];
        // The href sits in the same tag, just after the class attribute.
        let Some(href_at) = after_class.find("href=\"") else { break };
        let after_href = &after_class[href_at + 6..];
        let Some(quote) = after_href.find('"') else { break };
        let href = &after_href[..quote];

        // Inner text runs from the tag's closing '>' to '</a>'.
        let tail = &after_href[quote..];
        let Some(gt) = tail.find('>') else {
            rest = tail;
            continue;
        };
        let inner_start = &tail[gt + 1..];
        let Some(close) = inner_start.find("</a>") else {
            rest = inner_start;
            continue;
        };
        let title = decode_entities(&strip_tags(&inner_start[..close]));
        let url = decode_ddg_href(href);

        // The snippet anchor follows the title link in the same result block.
        let region = &inner_start[close..];
        let snippet = extract_snippet(region);

        if !url.is_empty() {
            out.push(SearchResult { title, url, snippet });
        }
        rest = &inner_start[close + 4..];
    }
    out
}

/// The text of the next `result__snippet` element in `region`, if any.
fn extract_snippet(region: &str) -> String {
    let Some(at) = region.find("result__snippet") else { return String::new() };
    let after = &region[at..];
    let Some(gt) = after.find('>') else { return String::new() };
    let inner = &after[gt + 1..];
    let end = inner.find("</a>").or_else(|| inner.find("</td>")).unwrap_or(inner.len().min(400));
    decode_entities(&strip_tags(&inner[..end]))
}

/// Turn a DuckDuckGo `href` into a real URL: decode the `uddg=` redirect param
/// when present, and give protocol-relative links a scheme.
fn decode_ddg_href(href: &str) -> String {
    if let Some(idx) = href.find("uddg=") {
        let enc = href[idx + 5..].split('&').next().unwrap_or_default();
        return percent_decode_str(enc).decode_utf8_lossy().into_owned();
    }
    if let Some(stripped) = href.strip_prefix("//") {
        return format!("https://{stripped}");
    }
    href.to_string()
}

/// Drop HTML tags, keeping the text between them.
fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Decode the handful of HTML entities DuckDuckGo emits in titles/snippets.
fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

// --- Brave / Tavily (JSON APIs, key required) --------------------------------

fn search_brave(client: &reqwest::blocking::Client, query: &str, key: &str) -> Result<Vec<SearchResult>, String> {
    if key.is_empty() {
        return Err("the Brave backend needs an API key (set it in Settings → AI Agent).".to_string());
    }
    let url = format!("https://api.search.brave.com/res/v1/web/search?q={}", encode(query));
    let resp = client
        .get(url)
        .header("X-Subscription-Token", key)
        .header("Accept", "application/json")
        .send()
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Brave returned HTTP {}", resp.status().as_u16()));
    }
    let value: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
    let results = value
        .get("web")
        .and_then(|w| w.get("results"))
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .take(MAX_RESULTS)
                .map(|r| SearchResult {
                    title: str_field(r, "title"),
                    url: str_field(r, "url"),
                    snippet: str_field(r, "description"),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(results)
}

fn search_tavily(client: &reqwest::blocking::Client, query: &str, key: &str) -> Result<Vec<SearchResult>, String> {
    if key.is_empty() {
        return Err("the Tavily backend needs an API key (set it in Settings → AI Agent).".to_string());
    }
    let body = serde_json::json!({ "api_key": key, "query": query, "max_results": MAX_RESULTS });
    let resp = client
        .post("https://api.tavily.com/search")
        .json(&body)
        .send()
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("Tavily returned HTTP {}", resp.status().as_u16()));
    }
    let value: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
    let results = value
        .get("results")
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .take(MAX_RESULTS)
                .map(|r| SearchResult {
                    title: str_field(r, "title"),
                    url: str_field(r, "url"),
                    snippet: str_field(r, "content"),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(results)
}

/// A string field from a JSON object, or empty when absent.
fn str_field(value: &serde_json::Value, key: &str) -> String {
    value.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_is_no_input() {
        assert!(matches!(WebSearch.run(&Input::Empty, &Params::new()), Err(ToolError::NoInput)));
    }

    #[test]
    fn brave_and_tavily_require_a_key() {
        let params = Params::new().with("query", "tokio").with("backend", "brave");
        let out = WebSearch.run(&Input::Empty, &params);
        assert!(matches!(out, Err(ToolError::Other(ref m)) if m.contains("API key")));
    }

    #[test]
    fn decode_href_handles_redirect_and_protocol_relative() {
        assert_eq!(
            decode_ddg_href("//duckduckgo.com/l/?uddg=https%3A%2F%2Fcrates.io%2Ftokio&rut=x"),
            "https://crates.io/tokio"
        );
        assert_eq!(decode_ddg_href("//example.com/page"), "https://example.com/page");
        assert_eq!(decode_ddg_href("https://direct.example/"), "https://direct.example/");
    }

    #[test]
    fn strip_tags_and_entities() {
        assert_eq!(strip_tags("<b>tokio</b> 1.0"), "tokio 1.0");
        assert_eq!(decode_entities("a &amp; b &#x27;c&#x27;"), "a & b 'c'");
    }

    #[test]
    fn parses_a_ddg_result_block() {
        // A trimmed shape of the DuckDuckGo HTML endpoint's markup.
        let html = r#"
            <div class="result">
              <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fcrates.io%2Fcrates%2Ftokio">Tokio — crates.io</a>
              <a class="result__snippet" href="...">An async runtime for <b>Rust</b>.</a>
            </div>
            <div class="result">
              <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Ftokio.rs%2F">Tokio homepage</a>
              <a class="result__snippet" href="...">Build reliable network apps.</a>
            </div>
        "#;
        let results = parse_ddg_html(html);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].url, "https://crates.io/crates/tokio");
        assert_eq!(results[0].title, "Tokio — crates.io");
        assert_eq!(results[0].snippet, "An async runtime for Rust.");
        assert_eq!(results[1].url, "https://tokio.rs/");
    }

    #[test]
    fn render_results_lists_hits_or_says_none() {
        assert!(render_results("q", &[]).contains("No results"));
        let hit = SearchResult {
            title: "T".into(),
            url: "https://x".into(),
            snippet: "s".into(),
        };
        let rendered = render_results("q", &[hit]);
        assert!(rendered.contains("1. T"));
        assert!(rendered.contains("https://x"));
    }
}
