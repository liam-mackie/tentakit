//! The top tab strip, the editor, and the caret-anchored suggestion chip.
//!
//! The chip and the action popup float in a `stack![]` layer over the editor,
//! anchored at the caret, so appearing or dismissing them never reflows the
//! text below.

use iced::alignment::{Horizontal, Vertical};
use iced::widget::text::LineHeight;
use iced::widget::{
    Row, Space, button, column, container, mouse_area, row, scrollable, stack, text, text_input,
};
use iced::{Element, Length, Padding, Point, Size};
use tentakit_core::Detection;

use crate::app::{App, EDITOR_ID, Message, RENAME_ID, editor_key_binding, highlight_theme, pad};
use crate::icons::{self, icon};
use crate::keys::Action;
use crate::theme::{self, Tokens};
use crate::widget::text_editor;

// The editor's text metrics and padding, shared with the caret math so the
// overlay lands exactly where the widget draws the cursor.
const EDITOR_SIZE: f32 = 13.5;
const EDITOR_LINE: f32 = 1.5;
const EDITOR_PAD_V: f32 = 14.0;
const EDITOR_PAD_H: f32 = 16.0;

// Rough heights of the surrounding bands, used to decide whether the overlay
// must flip above the caret or clamp (the anchor itself is exact) and shared
// with the divider drag's cursor-to-share math.
pub(crate) const TABBAR_H: f32 = 44.0;
pub(crate) const STATUSBAR_H: f32 = 34.0;

// Overlay footprints for the flip/clamp arithmetic. The popup width is fixed;
// the chip's is estimated (it varies with its label).
const POPUP_W: f32 = 400.0;
const CHIP_W: f32 = 240.0;
const CHIP_H: f32 = 30.0;

/// The draggable top strip: scratch tabs, a new-tab button, then the ⌘K hint
/// and the settings gear. The band's empty background is a window drag region;
/// the tabs and buttons capture the press first, so they still work normally.
pub fn tab_bar(app: &App, t: Tokens) -> Element<'_, Message> {
    let mut tabs = Row::new().spacing(4).align_y(Vertical::Center);
    for i in 0..app.tabs.len() {
        tabs = tabs.push(tab_item(app, t, i));
    }

    let new_tab = button(icon(icons::PLUS, 15.0).color(t.fg_muted))
        .on_press(Message::NewTab)
        .padding(pad(7.0, 8.0))
        .style(theme::icon_button(t));

    let hint = button(
        text(app.hint(Action::Palette)).size(12.0).font(theme::mono()).color(t.fg_muted),
    )
    .on_press(Message::TogglePalette)
    .padding(pad(6.0, 10.0))
    .style(theme::hint_button(t));

    // While the settings screen is showing, the gear is the "selected tab":
    // it takes the active-tab treatment and the tabs release theirs, so the
    // bar always points at what the window is actually showing.
    let settings_open = app.settings_open();
    let gear = button(
        icon(icons::SETTINGS, 16.0).color(if settings_open { t.accent } else { t.fg_muted }),
    )
    .on_press(Message::OpenSettings)
    .padding(pad(6.0, 8.0))
    .style(move |th, status| {
        if settings_open {
            theme::tab(t, true)(th, status)
        } else {
            theme::icon_button(t)(th, status)
        }
    });

    // The tab strip scrolls horizontally when it outgrows its width, so a narrow
    // window or many tabs never pushes the ⌘K hint and gear off the right edge.
    let strip = scrollable(row![tabs, new_tab].spacing(6).align_y(Vertical::Center))
        .direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::hidden()))
        .width(Length::Fill);

    let bar = row![strip, hint, gear]
        .spacing(6)
        .align_y(Vertical::Center)
        .padding(pad(8.0, 10.0));

    container(mouse_area(bar).on_press(Message::DragWindow))
        .width(Length::Fill)
        .style(theme::band(t, iced::border::top(crate::app::CORNER)))
        .into()
}

fn tab_item(app: &App, t: Tokens, i: usize) -> Element<'_, Message> {
    let tab = &app.tabs[i];
    // No tab reads as selected while settings covers the editor — the gear
    // carries the selection instead, and clicking any tab returns here.
    let active = i == app.active && !app.settings_open();

    // The active tab's title is one of three things: an inline rename input, a
    // click-to-rename label, or (when inactive) a plain label. The input captures
    // its own clicks; clicking the label starts a rename; the surrounding button
    // still selects on a click that misses both.
    let title: Element<'_, Message> = match (active, &app.rename) {
        (true, Some(draft)) => text_input("", draft)
            .id(RENAME_ID)
            .on_input(Message::RenameChanged)
            .on_submit(Message::RenameCommit)
            .size(13.0)
            .padding(pad(1.0, 6.0))
            .width(Length::Fixed(132.0))
            .style(theme::param_input(t))
            .into(),
        (true, None) => mouse_area(
            text(tab.title.clone()).size(13.0).font(theme::medium()).color(t.fg),
        )
        .on_press(Message::StartRename)
        .into(),
        (false, _) => text(tab.title.clone()).size(13.0).color(t.fg_muted).into(),
    };

    let mut content = Row::new().spacing(8.0).align_y(Vertical::Center).push(
        icon(icons::FILE_TEXT, 13.0).color(if active { t.accent } else { t.fg_faint }),
    );
    content = content.push(title);
    if active {
        content = content.push(
            button(icon(icons::X, 12.0).color(t.fg_faint))
                .on_press(Message::CloseActiveTab)
                .padding(pad(3.0, 4.0))
                .style(theme::icon_button(t)),
        );
    }

    button(content.align_y(Vertical::Center))
        .on_press(Message::SelectTab(i))
        .padding(pad(6.0, 11.0))
        .style(theme::tab(t, active))
        .into()
}

/// The editor plus its brand watermark and caret overlay (chip or popup), as
/// one `Fill` stack.
///
/// The stack's shape is kept STABLE across frames: the editor is always layer
/// 0, the empty-state watermark layer 1, and the overlay layer 2 — each an
/// inert, empty placeholder when there is nothing to show. Were a node to flip
/// between a bare `container` and a `stack` as a chip appears, iced's
/// tag-based tree diffing would rebuild the editor's subtree and reset its
/// widget state, dropping focus and the caret mid-paste. A fixed three-layer
/// stack means only layers 1 and 2 ever rebuild.
pub fn editor_area(app: &App, t: Tokens) -> Element<'_, Message> {
    // Regex replace mode turns the edit area into a live before→after preview of
    // the whole buffer, in place of the editable text — the substitution shown
    // where the text was, with a "Replace all" that commits it. The editor (and
    // its caret overlay) returns the moment replace mode ends or the pattern is
    // cleared. Suppressed while a popup owns the caret.
    if app.popup.is_none()
        && let Some((original, replaced)) = app.regex_replace_preview()
    {
        return replace_preview(t, original, replaced, app.diff_split());
    }

    let body = container(editor(app, t)).width(Length::Fill).height(Length::Fill);
    let overlay = caret_overlay(app, t).unwrap_or_else(|| Space::new().into());
    stack![body, watermark(app, t), overlay].width(Length::Fill).height(Length::Fill).into()
}

/// The regex replace preview that fills the edit area: a "CHANGES" header with
/// the unified/split toggle and the "Replace all" commit, over the whole-buffer
/// diff. Per-match replace stays on the match cards in the panel below.
fn replace_preview<'a>(
    t: Tokens,
    original: &str,
    replaced: &str,
    split: bool,
) -> Element<'a, Message> {
    let replace_all = button(
        row![
            icon(icons::ARROW_LEFT_RIGHT, 13.0).color(t.on_accent),
            text("Replace all").size(12.0).font(theme::medium()).color(t.on_accent),
        ]
        .spacing(6.0)
        .align_y(Vertical::Center),
    )
    .on_press(Message::ReplaceAllMatches)
    .padding(pad(5.0, 11.0))
    .style(theme::primary_button(t));

    let head = row![
        text("CHANGES").size(10.5).font(theme::semibold()).color(t.fg_faint),
        diff_toggle(t, split),
        Space::new().width(Length::Fill),
        replace_all,
    ]
    .spacing(10.0)
    .align_y(Vertical::Center);

    let body = if split {
        super::diff::split_view(t, original, replaced)
    } else {
        super::diff::view(t, original, replaced)
    };
    let diff = scrollable(body)
        .spacing(6.0)
        .style(theme::scroll(t))
        .width(Length::Fill)
        .height(Length::Fill);

    container(column![head, diff].spacing(10.0))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(pad(EDITOR_PAD_V, EDITOR_PAD_H))
        .into()
}

/// The unified/side-by-side segmented toggle in the preview header. Each segment
/// sets its style explicitly (clicking the active one is a no-op), mirroring the
/// panel's param segments.
fn diff_toggle(t: Tokens, split: bool) -> Element<'static, Message> {
    let seg = |label: &'static str, active: bool, to: bool| {
        button(text(label).size(11.5).color(if active { t.on_accent } else { t.fg_muted }))
            .on_press(Message::SetDiffSplit(to))
            .padding(pad(4.0, 9.0))
            .style(theme::segment_button(t, active))
    };
    container(row![seg("Unified", !split, false), seg("Split", split, true)].spacing(2.0))
        .padding(2.0)
        .style(theme::tile(t))
        .into()
}

/// The empty tab's brand moment, centred in the paste box: the faint tentacle
/// mark over a line of copy. Typing dissolves it (the fade the app times);
/// a paste drops it instantly; an emptied buffer brings it straight back. It
/// draws over the editor canvas but captures no events, so clicks still land
/// in the editor beneath it.
fn watermark(app: &App, t: Tokens) -> Element<'_, Message> {
    let Some(opacity) = app.empty_state_opacity() else {
        return Space::new().into();
    };
    // The svg tint ignores the alpha channel, so faintness (and the fade) is
    // baked in as an opaque blend toward the canvas — the same trick the chip
    // uses via `mix`. The copy fades on the same clock.
    let mark_tint = t.mix(t.bg0, t.fg_faint, 0.16 * opacity);
    let copy_tint = t.mix(t.bg0, t.fg_faint, opacity);
    // The copy sits centred over the watermark (per the design mock), so the
    // two read as one moment rather than a logo with a caption.
    stack![
        container(super::brand_svg(super::brand_emptystate(), 230.0, mark_tint))
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
        container(
            text("Paste anything — I'll take it from here.")
                .size(14.0)
                .font(theme::mono())
                .color(copy_tint)
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill),
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// The editor filling the body. While the popup is open the editor is made inert
/// to keys (see [`editor_key_binding`]) so Enter/Tab drive the popup, not a
/// newline or tab under it.
pub fn editor(app: &App, t: Tokens) -> Element<'_, Message> {
    let tab = app.active_tab();
    let popup_open = app.popup.is_some();
    let keymap = app.keymap();
    // No inline placeholder — the centred empty-state (see `watermark`)
    // carries the empty tab's copy instead.
    let base = text_editor(&tab.content)
        .id(EDITOR_ID)
        .marks(editor_marks(app, t))
        .on_action(Message::TabEdited)
        .key_binding(move |kp| editor_key_binding(kp, popup_open, keymap))
        .line_numbers(true)
        .font(theme::mono())
        .size(EDITOR_SIZE)
        .line_height(LineHeight::Relative(EDITOR_LINE))
        .padding(pad(EDITOR_PAD_V, EDITOR_PAD_H))
        .height(Length::Fill)
        .style(theme::editor(t));

    match tab.syntax.token() {
        None => base.into(),
        Some(token) => base.highlight(token, highlight_theme(app.mode)).into(),
    }
}

/// The active regex run's highlights as editor washes: whole-match tints
/// first (alternating so adjacent matches read as separate), then the group
/// palette layered over them — the same colours the panel's match list uses.
/// Empty unless the run's marks map onto this buffer (see
/// [`App::editor_marked_text`]).
fn editor_marks(app: &App, t: Tokens) -> Vec<(std::ops::Range<usize>, iced::Color)> {
    let Some(marked) = app.editor_marked_text() else {
        return Vec::new();
    };
    let mut washes = Vec::with_capacity(marked.marks.len());
    for m in marked.marks.iter().filter(|m| m.group.is_none()) {
        washes.push((m.range.clone(), t.match_tints[m.match_index % t.match_tints.len()]));
    }
    for m in &marked.marks {
        if let Some(g) = &m.group {
            washes
                .push((m.range.clone(), t.group_palette[(g.number - 1) % t.group_palette.len()]));
        }
    }
    washes
}

/// The floating layer over the editor: the action popup when open, else the
/// suggestion chip when something was detected, else nothing.
fn caret_overlay(app: &App, t: Tokens) -> Option<Element<'_, Message>> {
    let anchor = caret_anchor(app)?;
    let line_height = EDITOR_SIZE * EDITOR_LINE;
    let area = editor_area_size(app);

    if app.popup.is_some() {
        let card = crate::view::popup::view(app, t);
        let placed = place(card, anchor, line_height, POPUP_W, popup_height(app), area);
        // A transparent, full-area backdrop sits under the card: any press that
        // misses the card dismisses the popup (the card's own rows capture their
        // clicks first). It captures the press, so click-away never leaks
        // through to the editor as a stray caret move. Nesting it inside this
        // single overlay layer keeps the editor_area stack a stable two layers,
        // so the editor keeps focus across open/close (see [`editor_area`]).
        let backdrop =
            mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill))
                .on_press(Message::ClosePopup);
        Some(stack![backdrop, placed].width(Length::Fill).height(Length::Fill).into())
    } else {
        // A chip dismissed with Esc stays hidden until its content moves on.
        app.detections
            .first()
            .filter(|_| !app.chip_suppressed())
            .map(|d| place(caret_chip(app, t, d), anchor, line_height, CHIP_W, CHIP_H, area))
    }
}

/// The caret's position relative to the editor widget's top-left — the widget's
/// text-area point (scroll-adjusted) offset past the gutter and padding, mirror-
/// ing how `draw()` translates the cursor. `None` before the first layout.
fn caret_anchor(app: &App) -> Option<Point> {
    let content = &app.active_tab().content;
    let caret = content.caret_viewport_point()?;
    let gutter = text_editor::gutter_width(content.line_count(), theme::mono(), EDITOR_SIZE);
    Some(Point::new(gutter + EDITOR_PAD_H + caret.x, EDITOR_PAD_V + caret.y))
}

/// The editor's on-screen size, estimated from the window minus the chrome
/// bands (and the panel's share when it is showing). Only feeds flip/clamp.
fn editor_area_size(app: &App) -> Size {
    let win = app.window_size();
    let width = (win.width - 2.0).max(0.0);
    let mut height = (win.height - TABBAR_H - STATUSBAR_H - 4.0).max(0.0);
    let has_panel = app.active_tab().output.is_some() || app.active_tab().ask.is_some();
    if app.popup.is_none() && has_panel {
        height *= 1.0 - app.panel_share;
    }
    Size::new(width, height)
}

/// Positions an overlay just below the caret line, flipping above when it would
/// spill off the bottom and clamping horizontally so it stays fully on-screen.
fn place<'a>(
    element: Element<'a, Message>,
    anchor: Point,
    line_height: f32,
    width: f32,
    height: f32,
    area: Size,
) -> Element<'a, Message> {
    let margin = 8.0;
    let below = anchor.y + line_height + 4.0;
    let top = if below + height > area.height - margin {
        (anchor.y - height - 4.0).max(margin)
    } else {
        below
    };
    let top = top.clamp(0.0, (area.height - height).max(0.0));
    let left = anchor.x.clamp(margin, (area.width - width - margin).max(margin));

    container(element)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding { top, right: 0.0, bottom: 0.0, left })
        .align_x(Horizontal::Left)
        .align_y(Vertical::Top)
        .into()
}

/// The suggestion chip: `✦ <label> · <action> ⌘⏎`, clicking it opens the popup.
/// A selection-scoped heuristic reads "<label> in selection".
fn caret_chip<'a>(app: &'a App, t: Tokens, d: &'a Detection) -> Element<'a, Message> {
    let label = if app.detect_on_selection {
        format!("{} in selection · {}", d.label, d.action)
    } else {
        format!("{} · {}", d.label, d.action)
    };
    let keycap = text(app.hint(Action::Primary)).size(11.5).font(theme::mono()).color(t.accent);

    button(
        row![
            icon(icons::SPARKLES, 13.0).color(t.accent),
            text(label).size(12.5).font(theme::medium()).color(t.accent),
            keycap,
        ]
        .spacing(8.0)
        .align_y(Vertical::Center),
    )
    .on_press(Message::OpenPopup(0))
    .padding(pad(6.0, 11.0))
    .style(theme::chip_primary(t))
    .into()
}

/// An estimated popup height for the flip/clamp decision.
fn popup_height(app: &App) -> f32 {
    if app.popup_error().is_some() {
        return 120.0;
    }
    let rows = (app.popup_candidates().len() + 1).clamp(1, 6) as f32;
    44.0 + rows * 30.0 + 30.0
}
