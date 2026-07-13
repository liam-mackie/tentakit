//! The one abstraction everything hangs off. Every tool is the same shape, so
//! the CLI, the UI, and the AI router can enumerate and invoke tools uniformly.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    EncodeDecode,
    FormatValidate,
    Generate,
    Text,
    System,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::EncodeDecode => "Encode / Decode",
            Category::FormatValidate => "Format / Validate",
            Category::Generate => "Generate",
            Category::Text => "Text / Data",
            Category::System => "System",
        }
    }
}

/// Tool input: text, raw bytes, or nothing. Most tools work on text.
#[derive(Debug, Clone)]
pub enum Input {
    Text(String),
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
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        match self {
            Input::Text(s) => s.as_bytes().to_vec(),
            Input::Empty => Vec::new(),
        }
    }
}

/// A hint to the UI about how to render output. The CLI ignores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Render {
    Mono,
    Json,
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

/// A capture group reference on a [`Mark`]: its 1-based number and, when the
/// pattern named it, the name.
#[derive(Debug, Clone)]
pub struct GroupRef {
    pub number: usize,
    pub name: Option<String>,
}

/// One highlighted byte range of a [`MarkedText`]. `group: None` marks the
/// whole match; `Some` marks a capture group inside it. Ranges are always on
/// char boundaries of `MarkedText::text`.
#[derive(Debug, Clone)]
pub struct Mark {
    pub range: std::ops::Range<usize>,
    pub match_index: usize,
    pub group: Option<GroupRef>,
}

/// Text annotated with highlight spans, for tools whose result is *where*
/// something sits in the input (regex matches). A UI hint like `Render`: the
/// CLI ignores it and prints `Output::body`.
#[derive(Debug, Clone)]
pub struct MarkedText {
    pub text: String,
    pub marks: Vec<Mark>,
    /// Total matches found — can exceed what `marks` covers once capped.
    pub match_count: usize,
}

#[derive(Debug, Clone)]
pub struct Output {
    pub body: String,
    pub render: Render,
    pub sections: Vec<Section>,
    pub marks: Option<MarkedText>,
    /// The transformed text with its injected spans marked (regex replace) —
    /// the UI shows it as the result view; `body` stays the canonical text.
    pub result: Option<MarkedText>,
}

impl Output {
    pub fn mono(s: impl Into<String>) -> Self {
        Self { body: s.into(), render: Render::Mono, sections: Vec::new(), marks: None, result: None }
    }
    pub fn json(s: impl Into<String>) -> Self {
        Self { body: s.into(), render: Render::Json, sections: Vec::new(), marks: None, result: None }
    }
    /// Attach structured sections while keeping `body` as the canonical text.
    pub fn with_sections(mut self, sections: Vec<Section>) -> Self {
        self.sections = sections;
        self
    }
    /// Attach highlight marks while keeping `body` as the canonical text.
    pub fn with_marks(mut self, marks: MarkedText) -> Self {
        self.marks = Some(marks);
        self
    }
    /// Attach the marked transformed text (see [`Output::result`]).
    pub fn with_result(mut self, result: MarkedText) -> Self {
        self.result = Some(result);
        self
    }
}

/// Describes one tunable parameter. Drives both UI controls and CLI flags.
#[derive(Debug, Clone)]
pub enum ParamKind {
    Bool,
    Text,
    Choice(Vec<&'static str>),
    /// A full-width mono input the UI renders in the panel body rather than
    /// the header — for values that *are* the tool's program (a regex, a jq
    /// filter) and outgrow a header-sized field. The CLI treats it as text.
    Expression,
}

#[derive(Debug, Clone)]
pub struct ParamSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: ParamKind,
    pub default: String,
    /// When set, the UI only shows this param while another param holds a
    /// given value (e.g. a replacement template only in replace mode). The
    /// param itself always exists — the CLI can still set it.
    pub only_when: Option<(&'static str, &'static str)>,
    /// Hover help for the control as a whole (a Bool chip's meaning).
    pub hint: Option<&'static str>,
    /// Hover help per Choice option, as `(value, hint)` pairs.
    pub option_hints: &'static [(&'static str, &'static str)],
}

impl ParamSpec {
    fn new(key: &'static str, label: &'static str, kind: ParamKind, default: String) -> Self {
        Self { key, label, kind, default, only_when: None, hint: None, option_hints: &[] }
    }
    pub fn choice(
        key: &'static str,
        label: &'static str,
        options: Vec<&'static str>,
        default: &'static str,
    ) -> Self {
        Self::new(key, label, ParamKind::Choice(options), default.to_string())
    }
    pub fn boolean(key: &'static str, label: &'static str, default: bool) -> Self {
        Self::new(key, label, ParamKind::Bool, default.to_string())
    }
    pub fn text(key: &'static str, label: &'static str, default: &str) -> Self {
        Self::new(key, label, ParamKind::Text, default.to_string())
    }
    pub fn expression(key: &'static str, label: &'static str, default: &str) -> Self {
        Self::new(key, label, ParamKind::Expression, default.to_string())
    }
    pub fn only_when(mut self, key: &'static str, value: &'static str) -> Self {
        self.only_when = Some((key, value));
        self
    }
    pub fn hint(mut self, hint: &'static str) -> Self {
        self.hint = Some(hint);
        self
    }
    pub fn option_hints(mut self, hints: &'static [(&'static str, &'static str)]) -> Self {
        self.option_hints = hints;
        self
    }
    /// The hover help for one Choice option, when provided.
    pub fn option_hint(&self, value: &str) -> Option<&'static str> {
        self.option_hints.iter().find(|(v, _)| *v == value).map(|(_, h)| *h)
    }
    /// Whether the UI should show this param given the current values.
    pub fn visible(&self, params: &Params) -> bool {
        match self.only_when {
            None => true,
            Some((key, value)) => params.get(key) == Some(value),
        }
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
    /// Whether this tool exists only for the agentic `ask` loop to call, never for
    /// pasted-text classification. The `web.*` tools set this: the router must not
    /// suggest "search the web" for a decoded blob, but the agent may reach for it.
    fn agent_only(&self) -> bool {
        false
    }
    /// Whether the UI should re-run this tool on every edit of the input
    /// buffer while its panel is showing. Only for tools that are cheap and
    /// pure over their input (regex matching); default runs stay snapshots.
    fn live(&self) -> bool {
        false
    }
    fn params(&self) -> Vec<ParamSpec> {
        Vec::new()
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError>;
}
