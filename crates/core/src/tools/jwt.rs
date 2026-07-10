use crate::tool::*;
use crate::tools::timefmt;
use ::base64::Engine;
use chrono::{DateTime, Utc};
use serde_json::Value;

pub struct JwtDecode;

impl Tool for JwtDecode {
    fn id(&self) -> &'static str {
        "jwt.decode"
    }
    fn name(&self) -> &'static str {
        "JWT Decoder"
    }
    fn category(&self) -> Category {
        Category::EncodeDecode
    }
    fn description(&self) -> &'static str {
        "Decode a JWT's header and payload. Signature verification comes later."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["jwt", "token", "jws", "bearer", "decode", "claims"]
    }
    fn run(&self, input: &Input, _params: &Params) -> Result<Output, ToolError> {
        let token = input.as_str().trim();
        if token.is_empty() {
            return Err(ToolError::NoInput);
        }
        let token = token.strip_prefix("Bearer ").unwrap_or(token).trim();
        let mut parts = token.split('.');
        let header = parts.next().filter(|s| !s.is_empty());
        let payload = parts.next().filter(|s| !s.is_empty());
        let (Some(header), Some(payload)) = (header, payload) else {
            return Err(ToolError::Invalid(
                "not a JWT: expected header.payload.signature".into(),
            ));
        };
        let header = decode_segment(header)?;
        let payload = decode_segment(payload)?;
        let body = format!("// header\n{}\n\n// payload\n{}", pretty(&header)?, pretty(&payload)?);
        let sections = vec![
            Section::new("Header", header_rows(&header)),
            Section::new("Payload", payload_rows(&payload)),
        ];
        Ok(Output::json(body).with_sections(sections))
    }
}

fn decode_segment(segment: &str) -> Result<Value, ToolError> {
    let engine = ::base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let bytes = engine
        .decode(segment)
        .map_err(|e| ToolError::Invalid(format!("segment is not valid base64url: {e}")))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| ToolError::Invalid(format!("segment is not valid JSON: {e}")))
}

fn pretty(value: &Value) -> Result<String, ToolError> {
    serde_json::to_string_pretty(value).map_err(|e| ToolError::Other(e.to_string()))
}

fn header_rows(value: &Value) -> Vec<Row> {
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    // alg is the field people scan for first, so surface it above the rest.
    let mut rows = Vec::with_capacity(map.len());
    if let Some(alg) = map.get("alg") {
        rows.push(Row::new("alg", scalar(alg)));
    }
    rows.extend(map.iter().filter(|(k, _)| *k != "alg").map(|(k, v)| Row::new(k, scalar(v))));
    rows
}

fn payload_rows(value: &Value) -> Vec<Row> {
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    map.iter()
        .map(|(k, v)| {
            let mut row = Row::new(k, scalar(v));
            if matches!(k.as_str(), "iat" | "exp" | "nbf")
                && let Some(dt) = epoch(v)
            {
                if k == "exp" {
                    let status = if dt > Utc::now() { RowStatus::Good } else { RowStatus::Bad };
                    row = row
                        .note(format!("{} · {}", timefmt::utc(dt), timefmt::expiry(dt)))
                        .status(status);
                } else {
                    row = row.note(format!("{} · {}", timefmt::utc(dt), timefmt::relative(dt)));
                }
            }
            row
        })
        .collect()
}

fn epoch(v: &Value) -> Option<DateTime<Utc>> {
    let secs = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))?;
    DateTime::from_timestamp(secs, 0)
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // {"alg":"HS256","typ":"JWT"}.{"sub":"1234567890","name":"John Doe","iat":1516239022}
    const SAMPLE: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";

    #[test]
    fn decodes_header_and_payload_sections() {
        let out = JwtDecode.run(&Input::text(SAMPLE), &Params::new()).unwrap();
        assert!(out.body.contains("HS256"));
        assert_eq!(out.sections.len(), 2);
        let header = &out.sections[0];
        assert_eq!(header.title, "Header");
        assert_eq!(header.rows[0].key, "alg");
        assert_eq!(header.rows[0].value, "HS256");

        let payload = &out.sections[1];
        let iat = payload.rows.iter().find(|r| r.key == "iat").unwrap();
        assert_eq!(iat.value, "1516239022");
        let note = iat.note.as_deref().unwrap();
        assert!(note.contains("2018-01-18"), "unexpected iat note: {note}");
        assert!(note.contains("ago"));
    }

    #[test]
    fn expired_exp_is_flagged_bad() {
        // header {"alg":"none"} . payload {"exp":100} (1970, long past)
        let token = "eyJhbGciOiJub25lIn0.eyJleHAiOjEwMH0.";
        let out = JwtDecode.run(&Input::text(token), &Params::new()).unwrap();
        let exp = out.sections[1].rows.iter().find(|r| r.key == "exp").unwrap();
        assert_eq!(exp.status, Some(RowStatus::Bad));
        assert!(exp.note.as_deref().unwrap().contains("expired"));
    }

    #[test]
    fn rejects_non_jwt() {
        assert!(JwtDecode.run(&Input::text("not a token"), &Params::new()).is_err());
    }
}
