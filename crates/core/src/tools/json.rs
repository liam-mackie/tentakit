use crate::tool::*;

pub struct JsonFormat;

impl Tool for JsonFormat {
    fn id(&self) -> &'static str {
        "json.format"
    }
    fn name(&self) -> &'static str {
        "JSON Format"
    }
    fn category(&self) -> Category {
        Category::FormatValidate
    }
    fn description(&self) -> &'static str {
        "Pretty-print, minify, and validate JSON."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["json", "format", "pretty", "minify", "validate", "beautify"]
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::boolean("minify", "Minify", false)]
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        if input.is_empty() {
            return Err(ToolError::NoInput);
        }
        let value: serde_json::Value = serde_json::from_str(input.as_str())
            .map_err(|e| ToolError::Invalid(format!("invalid JSON: {e}")))?;
        let out = if params.get_bool("minify") {
            serde_json::to_string(&value)
        } else {
            serde_json::to_string_pretty(&value)
        }
        .map_err(|e| ToolError::Other(e.to_string()))?;
        Ok(Output::json(out))
    }
}
