use crate::tool::*;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

pub struct UrlTool;

// Component encoding: escape everything that isn't an RFC 3986 unreserved
// character. Alphanumerics already pass NON_ALPHANUMERIC; keep -._~ too.
const COMPONENT: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

impl Tool for UrlTool {
    fn id(&self) -> &'static str {
        "url"
    }
    fn name(&self) -> &'static str {
        "URL Encode / Decode"
    }
    fn category(&self) -> Category {
        Category::EncodeDecode
    }
    fn description(&self) -> &'static str {
        "Percent-encode text for URLs, or decode percent-encoded text back."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["url", "percent", "escape", "unescape", "uri", "encode", "decode", "query"]
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::choice("mode", "Mode", vec!["encode", "decode"], "decode")]
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        if input.is_empty() {
            return Err(ToolError::NoInput);
        }
        let text = input.as_str();
        match params.get_or("mode", "decode") {
            "encode" => Ok(Output::mono(utf8_percent_encode(text, COMPONENT).to_string())),
            _ => {
                let decoded = percent_decode_str(text).decode_utf8().map_err(|_| {
                    ToolError::Invalid("percent-encoded bytes are not valid UTF-8".into())
                })?;
                Ok(Output::mono(decoded.into_owned()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, mode: &str) -> Result<String, ToolError> {
        UrlTool
            .run(&Input::text(text), &Params::new().with("mode", mode))
            .map(|o| o.body)
    }

    #[test]
    fn encodes_reserved_but_keeps_unreserved() {
        assert_eq!(run("a b/c?d=e&f~-._", "encode").unwrap(), "a%20b%2Fc%3Fd%3De%26f~-._");
    }

    #[test]
    fn round_trips() {
        let enc = run("hello world/ä", "encode").unwrap();
        assert_eq!(run(&enc, "decode").unwrap(), "hello world/ä");
    }

    #[test]
    fn decode_is_the_default_mode() {
        let out = UrlTool.run(&Input::text("%2F"), &Params::new()).unwrap();
        assert_eq!(out.body, "/");
    }

    #[test]
    fn decode_rejects_invalid_utf8() {
        // %FF alone is not valid UTF-8.
        assert!(run("%FF", "decode").is_err());
    }
}
