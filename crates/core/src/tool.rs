//! The one abstraction everything hangs off. Every tool is the same shape, so
//! the CLI, the UI, and the AI router can enumerate and invoke tools uniformly.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    EncodeDecode,
    FormatValidate,
    Generate,
    Crypto,
    Text,
    System,
    Ai,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::EncodeDecode => "Encode / Decode",
            Category::FormatValidate => "Format / Validate",
            Category::Generate => "Generate",
            Category::Crypto => "Crypto / Certs",
            Category::Text => "Text / Data",
            Category::System => "System",
            Category::Ai => "AI",
        }
    }
}

/// Tool input: text, raw bytes, or nothing. Most tools work on text.
#[derive(Debug, Clone)]
pub enum Input {
    Text(String),
    Bytes(Vec<u8>),
    Empty,
}

impl Input {
    pub fn text(s: impl Into<String>) -> Self {
        Input::Text(s.into())
    }

    pub fn as_str(&self) -> &str {
        match self {
            Input::Text(s) => s,
            _ => "",
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Input::Empty => true,
            Input::Text(s) => s.is_empty(),
            Input::Bytes(b) => b.is_empty(),
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        match self {
            Input::Text(s) => s.as_bytes().to_vec(),
            Input::Bytes(b) => b.clone(),
            Input::Empty => Vec::new(),
        }
    }
}

/// A hint to the UI about how to render output. The CLI ignores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Render {
    Plain,
    Mono,
    Json,
    Diff,
    KeyValue,
}

/// UI colour hint for a structured row. The CLI ignores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    Good,
    Warn,
    Bad,
}

/// One labelled fact in a section. `note` carries a humanised extra (e.g. a
/// relative time); `status` tints the row.
#[derive(Debug, Clone, Default)]
pub struct Row {
    pub key: String,
    pub value: String,
    pub note: Option<String>,
    pub status: Option<RowStatus>,
}

impl Row {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self { key: key.into(), value: value.into(), note: None, status: None }
    }
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
    pub fn status(mut self, status: RowStatus) -> Self {
        self.status = Some(status);
        self
    }
}

/// A titled group of rows. Tools emit these so the UI can render a structured
/// panel; the CLI still prints `Output::body`.
#[derive(Debug, Clone)]
pub struct Section {
    pub title: String,
    pub rows: Vec<Row>,
}

impl Section {
    pub fn new(title: impl Into<String>, rows: Vec<Row>) -> Self {
        Self { title: title.into(), rows }
    }
}

#[derive(Debug, Clone)]
pub struct Output {
    pub body: String,
    pub render: Render,
    pub sections: Vec<Section>,
}

impl Output {
    pub fn plain(s: impl Into<String>) -> Self {
        Self { body: s.into(), render: Render::Plain, sections: Vec::new() }
    }
    pub fn mono(s: impl Into<String>) -> Self {
        Self { body: s.into(), render: Render::Mono, sections: Vec::new() }
    }
    pub fn json(s: impl Into<String>) -> Self {
        Self { body: s.into(), render: Render::Json, sections: Vec::new() }
    }
    /// Attach structured sections while keeping `body` as the canonical text.
    pub fn with_sections(mut self, sections: Vec<Section>) -> Self {
        self.sections = sections;
        self
    }
}

/// Describes one tunable parameter. Drives both UI controls and CLI flags.
#[derive(Debug, Clone)]
pub enum ParamKind {
    Bool,
    Text,
    Choice(Vec<&'static str>),
}

#[derive(Debug, Clone)]
pub struct ParamSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: ParamKind,
    pub default: String,
}

impl ParamSpec {
    pub fn choice(
        key: &'static str,
        label: &'static str,
        options: Vec<&'static str>,
        default: &'static str,
    ) -> Self {
        Self { key, label, kind: ParamKind::Choice(options), default: default.to_string() }
    }
    pub fn boolean(key: &'static str, label: &'static str, default: bool) -> Self {
        Self { key, label, kind: ParamKind::Bool, default: default.to_string() }
    }
    pub fn text(key: &'static str, label: &'static str, default: &str) -> Self {
        Self { key, label, kind: ParamKind::Text, default: default.to_string() }
    }
}

/// Resolved parameter values, keyed by `ParamSpec::key`.
#[derive(Debug, Clone, Default)]
pub struct Params(BTreeMap<String, String>);

impl Params {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.0.insert(key.into(), value.into());
    }
    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.set(key, value);
        self
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    pub fn get_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.get(key).unwrap_or(default)
    }
    pub fn get_bool(&self, key: &str) -> bool {
        matches!(self.get(key), Some("true" | "1" | "yes" | "on"))
    }
    /// Backfill any unset keys with their spec defaults.
    pub fn with_defaults(mut self, specs: &[ParamSpec]) -> Self {
        for spec in specs {
            self.0.entry(spec.key.to_string()).or_insert_with(|| spec.default.clone());
        }
        self
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("no input provided")]
    NoInput,
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("{0}")]
    Other(String),
}

pub trait Tool: Send + Sync {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    fn category(&self) -> Category;
    fn description(&self) -> &'static str {
        ""
    }
    fn keywords(&self) -> &'static [&'static str] {
        &[]
    }
    /// Whether this tool is kept out of every AI path — the classifier's candidate
    /// list and any AI-driven suggestion. A tool with real side effects (see
    /// `shell.run`) opts out so the model can never route to it; it stays reachable
    /// only where the user names it directly (palette, CLI).
    fn ai_excluded(&self) -> bool {
        false
    }
    fn params(&self) -> Vec<ParamSpec> {
        Vec::new()
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError>;
}
