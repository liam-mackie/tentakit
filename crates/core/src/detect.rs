//! Cheap, zero-latency heuristics that recognise common input shapes and point
//! at the tool most likely to be useful. This is what makes "paste and go" feel
//! instant, and it's the fallback when AI is disabled.

use crate::tool::Input;
use crate::tools::timefmt;
use chrono::{DateTime, NaiveDate, NaiveDateTime};

#[derive(Debug, Clone)]
pub struct Detection {
    pub label: String,
    pub action: String,
    pub tool_id: &'static str,
    pub params: Vec<(&'static str, &'static str)>,
    pub confidence: f32,
}

impl Detection {
    fn new(
        label: &str,
        action: &str,
        tool_id: &'static str,
        params: Vec<(&'static str, &'static str)>,
        confidence: f32,
    ) -> Self {
        Self { label: label.into(), action: action.into(), tool_id, params, confidence }
    }
}

pub fn detect(input: &Input) -> Vec<Detection> {
    let text = input.as_str().trim();
    if text.is_empty() {
        return Vec::new();
    }
    let single_line = !text.contains('\n');
    let mut out = Vec::new();

    if single_line && looks_like_jwt(text) {
        out.push(Detection::new("JWT", "Decode", "jwt.decode", vec![], 0.95));
    }
    if looks_like_json(text) {
        out.push(Detection::new("JSON", "Format", "json.format", vec![], 0.90));
    }
    if has_scheme(text) && count_escapes(text) >= 1 {
        out.push(Detection::new("URL", "Decode", "url", vec![("mode", "decode")], 0.85));
    }
    if single_line && is_unix_timestamp(text) {
        out.push(Detection::new("Timestamp", "Convert", "time.convert", vec![], 0.80));
    }
    if !has_scheme(text) && count_escapes(text) >= 2 {
        out.push(Detection::new(
            "Percent-Encoded",
            "Decode",
            "url",
            vec![("mode", "decode")],
            0.70,
        ));
    }
    if is_date(text) {
        out.push(Detection::new("Date", "Convert", "time.convert", vec![], 0.60));
    }
    if let Some(conf) = base64_confidence(text) {
        out.push(Detection::new(
            "Base64",
            "Decode Base64",
            "base64",
            vec![("mode", "decode")],
            conf,
        ));
    }

    out.sort_by(|a, b| {
        b.confidence.partial_cmp(&a.confidence).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// When a tool can't act on the whole `input` but a useful fragment is embedded
/// in it — a timestamp in a sentence, a JWT after "Bearer", a JSON blob in a log
/// line — return that first fragment. `None` means "run on the whole input":
/// either the tool consumes arbitrary text (hash, case, uuid) or nothing matched.
///
/// This reuses the same predicates `detect` uses, so an extracted fragment is
/// exactly what the heuristics would have recognised on its own.
pub fn extract_for_tool(input: &str, tool_id: &str) -> Option<String> {
    match tool_id {
        "time.convert" => digit_runs(input).find(|run| is_unix_timestamp(run)).map(str::to_string),
        "jwt.decode" => input.split_whitespace().find(|t| looks_like_jwt(t)).map(str::to_string),
        "base64" => input
            .split_whitespace()
            .find(|t| base64_confidence(t).is_some())
            .map(str::to_string),
        "url" => input
            .split_whitespace()
            .find(|t| has_scheme(t) || count_escapes(t) >= 2)
            .map(str::to_string),
        "json.format" => first_json_slice(input).map(str::to_string),
        // uuid.generate ignores its input; hash and case.convert act on any text.
        _ => None,
    }
}

/// Maximal runs of ASCII digits in `s`. A run is tested whole, so only a run of
/// exactly 10 or 13 digits can satisfy [`is_unix_timestamp`].
fn digit_runs(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_ascii_digit()).filter(|run| !run.is_empty())
}

/// The first balanced `{…}`/`[…]` slice in `s` that parses as JSON, scanning
/// from the first opener with a simple string-aware depth counter. Deliberately
/// unclever: it does not retry later openers.
fn first_json_slice(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{' || b == b'[')?;
    let (open, close) = if bytes[start] == b'{' { (b'{', b'}') } else { (b'[', b']') };

    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            _ if b == open => depth += 1,
            _ if b == close => {
                depth -= 1;
                if depth == 0 {
                    let slice = &s[start..=i];
                    return serde_json::from_str::<serde_json::Value>(slice).ok().map(|_| slice);
                }
            }
            _ => {}
        }
    }
    None
}

fn looks_like_jwt(s: &str) -> bool {
    let s = s.strip_prefix("Bearer ").unwrap_or(s);
    // A JWT header decodes from `{"...` so base64url almost always starts "eyJ".
    s.starts_with("eyJ") && {
        let parts: Vec<&str> = s.split('.').collect();
        parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(is_b64url))
    }
}

fn is_b64url(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn looks_like_json(s: &str) -> bool {
    (s.starts_with('{') || s.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(s).is_ok()
}

/// True when `s` begins with a `scheme://` (RFC 3986 scheme grammar).
fn has_scheme(s: &str) -> bool {
    let Some(idx) = s.find("://") else {
        return false;
    };
    let scheme = &s[..idx];
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// Count of `%XX` groups where `XX` are hex digits.
fn count_escapes(s: &str) -> usize {
    let bytes = s.as_bytes();
    (0..bytes.len().saturating_sub(2))
        .filter(|&i| {
            bytes[i] == b'%'
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit()
        })
        .count()
}

fn is_unix_timestamp(s: &str) -> bool {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    // Years 2001–2099 in seconds; a 13-digit value is milliseconds.
    const LO: i64 = 978_307_200; // 2001-01-01
    const HI: i64 = 4_102_444_800; // 2100-01-01
    match (s.len(), s.parse::<i64>()) {
        (10, Ok(n)) => (LO..HI).contains(&n),
        (13, Ok(n)) => (LO..HI).contains(&(n / 1000)),
        _ => false,
    }
}

/// Anything `time.convert` can turn into a timestamp: the ISO shapes plus every
/// human format `timefmt::parse_human` now accepts. Whole-string match only —
/// dates embedded in prose are left to the tool, not surfaced as a suggestion.
fn is_date(s: &str) -> bool {
    DateTime::parse_from_rfc3339(s).is_ok()
        || NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").is_ok()
        || NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
        || timefmt::parse_human(s).is_some()
}

/// Confidence for treating `s` as text-bearing Base64, or `None` to skip.
/// Deliberately tight: binary decodes and hex hashes are noise as suggestions.
fn base64_confidence(s: &str) -> Option<f32> {
    use ::base64::Engine;

    if s.len() < 16 || !s.len().is_multiple_of(4) || !is_b64_charset(s) {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) || is_hex_hash(s) {
        return None;
    }
    let bytes = ::base64::engine::general_purpose::STANDARD.decode(s).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    (printable_ratio(text) >= 0.9).then_some(0.65)
}

fn is_b64_charset(s: &str) -> bool {
    let core = s.trim_end_matches('=');
    let pad = s.len() - core.len();
    pad <= 2
        && !core.is_empty()
        && core.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

fn is_hex_hash(s: &str) -> bool {
    matches!(s.len(), 32 | 40 | 64 | 128) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn printable_ratio(s: &str) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    let printable = s
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
        .count();
    printable as f32 / s.chars().count() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(text: &str) -> Vec<&'static str> {
        detect(&Input::text(text)).into_iter().map(|d| d.tool_id).collect()
    }

    fn top(text: &str) -> Option<Detection> {
        detect(&Input::text(text)).into_iter().next()
    }

    #[test]
    fn jwt_is_top_hit() {
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc";
        let d = top(jwt).unwrap();
        assert_eq!(d.tool_id, "jwt.decode");
        assert_eq!(d.action, "Decode");
        assert!((d.confidence - 0.95).abs() < f32::EPSILON);
    }

    #[test]
    fn json_object_and_array() {
        assert_eq!(top(r#"{"a":1}"#).unwrap().tool_id, "json.format");
        assert_eq!(top("[1, 2, 3]").unwrap().tool_id, "json.format");
    }

    #[test]
    fn url_with_escapes() {
        let d = top("https://example.com/a%20b?q=%3D").unwrap();
        assert_eq!(d.tool_id, "url");
        assert_eq!(d.params, vec![("mode", "decode")]);
        assert!((d.confidence - 0.85).abs() < f32::EPSILON);
    }

    #[test]
    fn unix_timestamp() {
        let d = top("1516239022").unwrap();
        assert_eq!(d.tool_id, "time.convert");
        assert!((d.confidence - 0.80).abs() < f32::EPSILON);
        // milliseconds too
        assert_eq!(top("1516239022000").unwrap().tool_id, "time.convert");
    }

    #[test]
    fn bare_percent_encoded() {
        let d = top("a%20b%2Fc").unwrap();
        assert_eq!(d.tool_id, "url");
        assert!((d.confidence - 0.70).abs() < f32::EPSILON);
    }

    #[test]
    fn iso_date() {
        assert_eq!(top("2018-01-18").unwrap().tool_id, "time.convert");
        assert_eq!(top("2018-01-18T01:30:22Z").unwrap().tool_id, "time.convert");
    }

    #[test]
    fn human_date() {
        let d = top("Jul 6, 2026 4:07 PM").unwrap();
        assert_eq!(d.tool_id, "time.convert");
        assert!((d.confidence - 0.60).abs() < f32::EPSILON);
    }

    #[test]
    fn prose_and_impossible_dates_are_not_dates() {
        // A date embedded in a sentence is out of scope (extraction is not),
        // and out-of-range fields must not sneak through as dates.
        assert!(!ids("Jul 6, 2026 4:07 PM is when we met").contains(&"time.convert"));
        assert!(!ids("May 100, 2026").contains(&"time.convert"));
        assert!(!ids("12/45/2026").contains(&"time.convert"));
    }

    #[test]
    fn base64_text() {
        // "Hello, World!!!!" base64 → valid printable UTF-8, len 24.
        let d = top("SGVsbG8sIFdvcmxkISEhIQ==").unwrap();
        assert_eq!(d.tool_id, "base64");
        assert_eq!(d.action, "Decode Base64");
        assert!((d.confidence - 0.65).abs() < f32::EPSILON);
    }

    #[test]
    fn sha256_hex_is_not_base64() {
        let sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(sha.len(), 64);
        assert!(!ids(sha).contains(&"base64"));
    }

    #[test]
    fn short_digits_are_not_a_timestamp() {
        assert!(top("1234").is_none());
    }

    #[test]
    fn plain_text_detects_nothing() {
        assert!(detect(&Input::text("hello world")).is_empty());
    }

    #[test]
    fn uuid_is_not_detected() {
        // UUIDs used to fire; pasting one has no useful action now.
        assert!(detect(&Input::text("550e8400-e29b-41d4-a716-446655440000")).is_empty());
    }

    #[test]
    fn results_are_confidence_sorted() {
        // Valid JSON that also decodes as base64-looking text stays JSON-first
        // by confidence ordering.
        let d = detect(&Input::text(r#"{"key":"value"}"#));
        assert!(d.windows(2).all(|w| w[0].confidence >= w[1].confidence));
    }

    #[test]
    fn multiline_skips_single_line_only_detectors() {
        // A timestamp on its own line inside multi-line text must not fire.
        assert!(!ids("1516239022\nsomething else").contains(&"time.convert"));
    }

    #[test]
    fn extract_pulls_first_actionable_fragment() {
        let cases: &[(&str, &str, Option<&str>)] = &[
            // time.convert: first 10/13-digit run in range.
            ("time.convert", "what time is 1716239022", Some("1716239022")),
            ("time.convert", "ms value 1516239022000 here", Some("1516239022000")),
            ("time.convert", "call 5551234567 now", None), // 10 digits but out of range
            ("time.convert", "no digits at all", None),
            // jwt.decode: first whitespace token of JWT shape (Bearer stripped).
            (
                "jwt.decode",
                "here is Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhIn0.sig trailing",
                Some("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhIn0.sig"),
            ),
            ("jwt.decode", "just some prose", None),
            // base64: first token that decodes to printable text.
            ("base64", "decode SGVsbG8sIFdvcmxkISEhIQ== please", Some("SGVsbG8sIFdvcmxkISEhIQ==")),
            ("base64", "nothing here", None),
            // url: first token with a scheme or >=2 percent-escapes.
            (
                "url",
                "open https://example.com/a%20b?q=%3D thanks",
                Some("https://example.com/a%20b?q=%3D"),
            ),
            ("url", "bare a%20b%2Fc string", Some("a%20b%2Fc")),
            ("url", "plain words only", None),
            // json.format: first balanced, parseable slice embedded in a log line.
            ("json.format", r#"12:00 INFO payload={"a":1,"b":[2,3]} done"#, Some(r#"{"a":1,"b":[2,3]}"#)),
            ("json.format", "log line with { not json", None),
            // Whole-input tools never extract.
            ("case.convert", "MAKE this lower 1716239022", None),
            ("hash", "1716239022 some text", None),
            ("uuid.generate", "anything", None),
        ];
        for (tool, input, want) in cases {
            assert_eq!(
                extract_for_tool(input, tool).as_deref(),
                *want,
                "extract_for_tool({input:?}, {tool:?})"
            );
        }
    }

    #[test]
    fn extract_json_ignores_braces_inside_strings() {
        // A brace inside a JSON string must not close the slice early.
        let got = extract_for_tool(r#"x = {"note":"a } b","n":1} end"#, "json.format");
        assert_eq!(got.as_deref(), Some(r#"{"note":"a } b","n":1}"#));
    }
}
