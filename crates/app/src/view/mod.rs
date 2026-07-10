//! The window's views, split by region. Each renders from `&App` state and
//! emits `crate::app::Message`; colour comes from `crate::theme`.

pub mod editor;
pub mod output;
pub mod palette;
pub mod popup;
pub mod settings;
pub mod statusbar;
