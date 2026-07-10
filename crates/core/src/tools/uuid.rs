use crate::tool::*;

pub struct UuidGenerate;

impl Tool for UuidGenerate {
    fn id(&self) -> &'static str {
        "uuid.generate"
    }
    fn name(&self) -> &'static str {
        "UUID Generator"
    }
    fn category(&self) -> Category {
        Category::Generate
    }
    fn description(&self) -> &'static str {
        "Generate UUIDs (v4 random or v7 time-ordered)."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["uuid", "guid", "id", "v4", "v7", "unique"]
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![
            ParamSpec::choice("version", "Version", vec!["v4", "v7"], "v4"),
            ParamSpec::text("count", "Count", "1"),
        ]
    }
    fn run(&self, _input: &Input, params: &Params) -> Result<Output, ToolError> {
        let count: usize = params.get_or("count", "1").parse().unwrap_or(1).clamp(1, 1000);
        let mut lines = Vec::with_capacity(count);
        for _ in 0..count {
            let id = match params.get_or("version", "v4") {
                "v7" => ::uuid::Uuid::now_v7(),
                _ => ::uuid::Uuid::new_v4(),
            };
            lines.push(id.to_string());
        }
        Ok(Output::mono(lines.join("\n")))
    }
}
