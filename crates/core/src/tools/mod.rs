//! The built-in tool set. Add a tool by implementing `Tool` in a submodule and
//! pushing it into `builtins()`.

mod base64;
mod case;
mod hash;
mod json;
mod jwt;
mod shell;
mod time;
mod timefmt;
mod url;
mod uuid;

use crate::tool::Tool;

pub fn builtins() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(jwt::JwtDecode),
        Box::new(json::JsonFormat),
        Box::new(base64::Base64Tool),
        Box::new(url::UrlTool),
        Box::new(uuid::UuidGenerate),
        Box::new(hash::HashTool),
        Box::new(time::TimeConvert),
        Box::new(case::CaseConvert),
        Box::new(shell::ShellRun),
    ]
}
