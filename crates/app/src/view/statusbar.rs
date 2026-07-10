//! The bottom status bar: cursor + counts + syntax on the left; detection
//! state, the hotkey hint, and the theme toggle on the right.

use iced::alignment::Vertical;
use iced::widget::{Row, Space, button, container, mouse_area, row, text};
use iced::{Element, Length};

use crate::app::{App, Message, count, pad, plural};
use crate::icons::{self, icon};
use crate::theme::{self, Tokens};

pub fn view(app: &App, t: Tokens) -> Element<'_, Message> {
    let tab = app.active_tab();
    let pos = tab.content.cursor().position;
    let (chars, words) = count(&tab.content.text());

    let syntax = button(text(tab.syntax.label()).size(11.5).color(t.fg_muted))
        .on_press(Message::CycleSyntax)
        .padding(pad(3.0, 8.0))
        .style(theme::status_button(t));

    let left = row![
        text(format!("Ln {}, Col {}", pos.line + 1, pos.column + 1))
            .size(11.5)
            .font(theme::mono())
            .color(t.fg_muted),
        sep(t),
        text(format!("{} · {}", plural(chars, "char"), plural(words, "word")))
            .size(11.5)
            .font(theme::mono())
            .color(t.fg_faint),
        sep(t),
        syntax,
    ]
    .spacing(8.0)
    .align_y(Vertical::Center);

    let mut right = Row::new().spacing(12.0).align_y(Vertical::Center);
    if let Some(d) = app.detections.first() {
        right = right.push(
            row![
                icon(icons::SPARKLES, 12.0).color(t.accent),
                text(d.label.clone()).size(11.5).font(theme::medium()).color(t.accent),
            ]
            .spacing(5.0)
            .align_y(Vertical::Center),
        );
    }
    if app.hotkey_hint {
        right = right.push(
            text("⌥ Space").size(11.5).font(theme::mono()).color(t.fg_faint),
        );
    }
    let glyph = match app.config.theme {
        crate::config::ThemePref::Dark => icons::MOON,
        crate::config::ThemePref::Light => icons::SUN,
        crate::config::ThemePref::System => icons::MONITOR,
    };
    right = right.push(
        button(icon(glyph, 14.0).color(t.fg_muted))
            .on_press(Message::CycleTheme)
            .padding(pad(4.0, 6.0))
            .style(theme::status_button(t)),
    );

    let bar = row![left, Space::new().width(Length::Fill), right]
        .align_y(Vertical::Center)
        .padding(pad(6.0, 14.0));

    // The status bar is a window drag region; its cells (syntax, theme) capture
    // the press first, so they still toggle rather than start a drag.
    container(mouse_area(bar).on_press(Message::DragWindow))
        .width(Length::Fill)
        .style(theme::band(t, iced::border::bottom(crate::app::CORNER)))
        .into()
}

fn sep(t: Tokens) -> Element<'static, Message> {
    text("·").size(11.5).color(t.fg_faint).into()
}
