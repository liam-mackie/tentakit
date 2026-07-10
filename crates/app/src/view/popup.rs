//! The caret action popup: an IntelliSense-style menu of output candidates.
//!
//! Rows are the run's output values — replace (⏎), insert (⇥), or copy (⌘c).
//! Positioning is the caller's ([`crate::view::editor`]); this renders only the
//! card, which is why it feels like the palette's little sibling.

use iced::alignment::Vertical;
use iced::widget::{Column, Row, Space, button, column, container, row, text};
use iced::{Color, Element, Length};
use tentakit_core::RowStatus;

use crate::app::{App, Candidate, CopyMark, Message, pad};
use crate::icons::{self, icon};
use crate::keys::{self, Action, Chord};
use crate::theme::{self, Tokens};

const CARD_W: f32 = 400.0;
const VALUE_MAX: usize = 48;

pub fn view(app: &App, t: Tokens) -> Element<'_, Message> {
    let body = match app.popup_error() {
        Some(err) => error(t, &err),
        None => rows(app, t),
    };

    let card = column![header(app, t), divider(t), body, divider(t), footer(t)];

    container(card).width(Length::Fixed(CARD_W)).style(theme::popup(t)).clip(true).into()
}

/// The active detection, with ⌘1..⌘3 switches when more than one was found.
fn header(app: &App, t: Tokens) -> Element<'static, Message> {
    let mut bar = Row::new().spacing(8.0).align_y(Vertical::Center);
    if let Some(d) = app.popup_detection() {
        bar = bar.push(icon(icons::SPARKLES, 13.0).color(t.accent));
        if app.detections_from_ai {
            bar = bar.push(
                container(text("AI").size(10.5).font(theme::bold()).color(t.accent))
                    .padding(pad(2.0, 7.0))
                    .style(theme::pill(t.accent_soft, t.accent)),
            );
            bar = bar.push(text(d.label.clone()).size(13.0).font(theme::semibold()).color(t.fg));
        } else {
            bar = bar.push(
                text(format!("{} · {}", d.label, d.action))
                    .size(13.0)
                    .font(theme::semibold())
                    .color(t.fg),
            );
        }
    }

    if app.detections.len() > 1 {
        let active = app.popup.as_ref().map_or(0, |p| p.detection);
        bar = bar.push(Space::new().width(Length::Fill));
        for i in 0..app.detections.len().min(3) {
            let on = i == active;
            bar = bar.push(
                button(
                    text(app.hint(chip_action(i)))
                        .size(11.0)
                        .font(theme::mono())
                        .color(if on { t.on_accent } else { t.fg_muted }),
                )
                .on_press(Message::OpenPopup(i))
                .padding(pad(3.0, 7.0))
                .style(theme::segment_button(t, on)),
            );
        }
    }

    let mut head = Column::new().spacing(5.0).width(Length::Fill).push(bar);
    // When an AI run fell back to a fragment, say which text it acted on.
    if let Some(fragment) = app.run_extracted() {
        head = head.push(
            row![
                text("on").size(11.0).color(t.fg_faint),
                container(text(truncate(fragment, 40)).size(11.0).font(theme::mono()).color(t.fg_muted))
                    .padding(pad(1.0, 6.0))
                    .style(theme::tile(t)),
            ]
            .spacing(6.0)
            .align_y(Vertical::Center),
        );
    }

    container(head).width(Length::Fill).padding(pad(10.0, 14.0)).into()
}

fn rows(app: &App, t: Tokens) -> Element<'static, Message> {
    let candidates = app.popup_candidates();
    let selected = app.popup.as_ref().map_or(0, |p| p.selected);

    let mut list = Column::new().spacing(2.0).width(Length::Fill);
    for (i, c) in candidates.iter().enumerate() {
        list = list.push(candidate_row(t, c, i, i == selected, app.copied));
    }
    // The trailing row opens the full output panel with its param controls.
    list = list.push(open_panel_row(t, selected == candidates.len()));

    container(list).width(Length::Fill).padding(pad(6.0, 8.0)).into()
}

fn candidate_row(
    t: Tokens,
    c: &Candidate,
    i: usize,
    selected: bool,
    copied: Option<(CopyMark, std::time::Instant)>,
) -> Element<'static, Message> {
    let copied_here = matches!(copied, Some((CopyMark::PopupRow(j), _)) if j == i);

    let copy = button(
        icon(if copied_here { icons::CHECK } else { icons::COPY }, 13.0)
            .color(if copied_here { t.success } else { t.fg_muted }),
    )
    .on_press(Message::PopupCopyRow(i))
    .padding(pad(6.0, 7.0))
    .style(theme::icon_button(t));

    // The copy button hugs the value (nested in the row body so the rest of the
    // row still clicks through to replace) rather than floating at the card edge.
    let value = text(truncate(&c.value, VALUE_MAX))
        .size(12.5)
        .font(theme::mono())
        .color(status_color(t, c.status));

    let mut inner = Row::new().spacing(10.0).align_y(Vertical::Center).width(Length::Fill);
    if let Some(key) = &c.key {
        inner = inner.push(
            container(text(key.clone()).size(12.0).color(t.fg_muted)).width(Length::Fixed(96.0)),
        );
    }
    inner = inner.push(row![value, copy].spacing(6.0).align_y(Vertical::Center));
    inner = inner.push(Space::new().width(Length::Fill));

    button(inner)
        .on_press(Message::PopupClickRow(i))
        .width(Length::Fill)
        .padding(pad(7.0, 10.0))
        .style(theme::popup_row(t, selected))
        .into()
}

fn open_panel_row(t: Tokens, selected: bool) -> Element<'static, Message> {
    button(
        row![
            icon(icons::EXTERNAL, 13.0).color(t.fg_muted),
            text("Open in output panel").size(12.5).color(t.fg_muted),
        ]
        .spacing(10.0)
        .align_y(Vertical::Center)
        .width(Length::Fill),
    )
    .on_press(Message::OpenPanelFromPopup)
    .width(Length::Fill)
    .padding(pad(7.0, 10.0))
    .style(theme::popup_row(t, selected))
    .into()
}

fn footer(t: Tokens) -> Element<'static, Message> {
    // The popup-internal keys are fixed, but still rendered through the one
    // formatter so ⌘C reads "Ctrl+C" off macOS like every other hint.
    let f = |s: &str| keys::format(Chord::parse(s).expect("fixed popup chord parses"));
    let label = format!("{} replace · {} insert · {} copy · esc", f("enter"), f("tab"), f("cmd+c"));
    container(text(label).size(11.0).font(theme::mono()).color(t.fg_faint))
        .padding(pad(9.0, 14.0))
        .into()
}

/// Maps popup slot `i` (0-based) to the suggestion chip action it fires.
fn chip_action(i: usize) -> Action {
    match i {
        0 => Action::Chip1,
        1 => Action::Chip2,
        _ => Action::Chip3,
    }
}

fn error(t: Tokens, err: &str) -> Element<'static, Message> {
    container(
        container(
            row![
                icon(icons::TRIANGLE_ALERT, 15.0).color(t.danger),
                column![
                    text("Couldn't run this tool").size(12.5).font(theme::semibold()).color(t.danger),
                    text(err.to_string()).size(12.0).color(t.fg_muted),
                ]
                .spacing(3.0),
            ]
            .spacing(10.0)
            .align_y(Vertical::Top),
        )
        .width(Length::Fill)
        .padding(pad(12.0, 14.0))
        .style(theme::danger_banner(t)),
    )
    .padding(pad(8.0, 10.0))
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

/// Truncates a value to `max` characters for the row preview; the full value is
/// always used when the row is acted on.
fn truncate(s: &str, max: usize) -> String {
    let clean: String = s.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
    if clean.chars().count() > max {
        let head: String = clean.chars().take(max.saturating_sub(1)).collect();
        format!("{head}…")
    } else {
        clean
    }
}
