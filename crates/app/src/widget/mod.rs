//! App-local widgets. `text_editor` is vendored from iced_widget 0.14.2 and
//! extended with a line-number gutter — see that module for the delta.

// The vendored widget exposes a full public API the app adopts incrementally.
#![allow(dead_code)]

pub mod text_editor;

pub use text_editor::TextEditor;

/// Creates a new [`TextEditor`] with the given [`Content`](text_editor::Content).
///
/// Mirrors `iced::widget::text_editor` so call sites read the same.
pub fn text_editor<Message>(
    content: &text_editor::Content,
) -> TextEditor<'_, iced_core::text::highlighter::PlainText, Message> {
    TextEditor::new(content)
}
