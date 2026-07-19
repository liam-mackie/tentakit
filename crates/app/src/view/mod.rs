//! The window's views, split by region. Each renders from `&App` state and
//! emits `crate::app::Message`; colour comes from `crate::theme`.

use std::sync::OnceLock;

use iced::alignment::Vertical;
use iced::widget::{Space, button, column, container, row, svg, text};
use iced::{Color, Element, Length};
use tentakit_core::RowStatus;

use crate::app::{Message, pad};
use crate::icons::{self, icon};
use crate::theme::{self, Tokens};

pub mod diff;
pub mod editor;
pub mod output;
pub mod palette;
pub mod popup;
pub mod settings;
pub mod statusbar;

/// The tentacle logo mark (Claude Design, Ink direction). `currentColor`, so
/// callers tint it from the tokens via [`brand_svg`].
fn brand_mark() -> svg::Handle {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    HANDLE
        .get_or_init(|| {
            svg::Handle::from_memory(
                include_bytes!("../../../../assets/brand/tentakit-mark.svg").as_slice(),
            )
        })
        .clone()
}

/// The larger empty-state framing of the mark, for the editor watermark.
fn brand_emptystate() -> svg::Handle {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    HANDLE
        .get_or_init(|| {
            svg::Handle::from_memory(
                include_bytes!("../../../../assets/brand/tentakit-emptystate.svg").as_slice(),
            )
        })
        .clone()
}

/// The three-layer ink cloud — Otto's stand-in for a spinner. The layer
/// opacities live in the SVG; callers animate the tint.
fn brand_ink() -> svg::Handle {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    HANDLE
        .get_or_init(|| {
            svg::Handle::from_memory(
                include_bytes!("../../../../assets/brand/tentakit-ink.svg").as_slice(),
            )
        })
        .clone()
}

/// A slow 0..1 pulse (~2.4s cycle) for opacity-only animation, driven by the
/// app's animation tick — cheap, and only running while something is on screen
/// to animate.
fn pulse() -> f32 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    let elapsed = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs_f32();
    0.5 + 0.5 * (elapsed * 2.6).sin()
}

/// A brand SVG at `size`, tinted `color` (the assets are `currentColor`).
fn brand_svg(handle: svg::Handle, size: f32, color: Color) -> Element<'static, Message> {
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}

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
