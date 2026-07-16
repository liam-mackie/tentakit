//! Tentakit core engine: the `Tool` abstraction plus every tool, the registry,
//! input detectors, and AI providers. Deliberately UI- and CLI-agnostic so the
//! command line, the Iced app, and the agentic ask loop all drive tools the same way.

pub mod ai;
pub mod detect;
pub mod registry;
pub mod tool;
pub mod tools;

pub use registry::Registry;
pub use detect::Detection;
pub use tool::{
    Category, GroupRef, Input, Mark, MarkedText, Output, ParamKind, ParamSpec, Params, Render,
    Row, RowStatus, Section, Tool, ToolError,
};
