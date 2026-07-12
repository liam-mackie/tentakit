//! The window's views, split by region. Each renders from `&App` state and
//! emits `crate::app::Message`; colour comes from `crate::theme`.

use iced::alignment::Vertical;
use iced::widget::{Space, button, column, container, row, text};
use iced::{Color, Element, Length};
use tentakit_core::RowStatus;

use crate::app::{Message, pad};
use crate::icons::{self, icon};
use crate::theme::{self, Tokens};

pub mod editor;
pub mod output;
pub mod palette;
pub mod popup;
pub mod settings;
pub mod statusbar;

fn divider(t: Tokens) -> Element<'static, Message> {
    container(Space::new())
        .width(Length::Fill)
        .height(Length::Fixed(1.0))
        .style(theme::divider(t))
        .into()
}

fn status_color(t: Tokens, status: Option<RowStatus>) -> Color {
    match status {
        Some(RowStatus::Good) => t.success,
        Some(RowStatus::Warn) => t.warning,
        Some(RowStatus::Bad) => t.danger,
        None => t.fg,
    }
}

/// Flattens newlines to spaces and clamps to `max` characters with a trailing
/// ellipsis; callers always act on the full, untruncated value.
fn truncate(s: &str, max: usize) -> String {
    let clean: String = s.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
    if clean.chars().count() > max {
        let head: String = clean.chars().take(max.saturating_sub(1)).collect();
        format!("{head}…")
    } else {
        clean
    }
}

fn copy_button(t: Tokens, copied: bool, msg: Message) -> Element<'static, Message> {
    button(
        row![
            icon(if copied { icons::CHECK } else { icons::COPY }, 13.0)
                .color(if copied { t.success } else { t.fg_muted }),
            text(if copied { "Copied" } else { "Copy" })
                .size(12.0)
                .color(if copied { t.success } else { t.fg_muted }),
        ]
        .spacing(6.0)
        .align_y(Vertical::Center),
    )
    .on_press(msg)
    .padding(pad(6.0, 10.0))
    .style(theme::hint_button(t))
    .into()
}

fn error_banner(t: Tokens, title: &str, message: &str) -> Element<'static, Message> {
    container(
        row![
            icon(icons::TRIANGLE_ALERT, 16.0).color(t.danger),
            column![
                text(title.to_string()).size(13.5).font(theme::semibold()).color(t.danger),
                text(message.to_string()).size(12.5).color(t.fg_muted),
            ]
            .spacing(4.0),
        ]
        .spacing(11.0)
        .align_y(Vertical::Top),
    )
    .width(Length::Fill)
    .padding(pad(14.0, 16.0))
    .style(theme::danger_banner(t))
    .into()
}
