use crate::tool::*;
use ::base64::Engine;

pub struct Base64Tool;

impl Tool for Base64Tool {
    fn id(&self) -> &'static str {
        "base64"
    }
    fn name(&self) -> &'static str {
        "Base64 Encode / Decode"
    }
    fn category(&self) -> Category {
        Category::EncodeDecode
    }
    fn description(&self) -> &'static str {
        "Encode text to Base64 or decode Base64 back to text."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["base64", "b64", "encode", "decode"]
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::choice("mode", "Mode", vec!["encode", "decode"], "encode")]
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        if input.is_empty() {
            return Err(ToolError::NoInput);
        }
        let engine = ::base64::engine::general_purpose::STANDARD;
        match params.get_or("mode", "encode") {
            "decode" => {
                let bytes = engine
                    .decode(input.as_str().trim())
                    .map_err(|e| ToolError::Invalid(format!("not valid Base64: {e}")))?;
                let text = String::from_utf8(bytes)
                    .map_err(|_| ToolError::Invalid("decoded bytes are not valid UTF-8".into()))?;
                Ok(Output::mono(text))
            }
            _ => Ok(Output::mono(engine.encode(input.bytes()))),
        }
    }
}
