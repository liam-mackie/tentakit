//! The ⌘K command palette: a centred card over a dimming backdrop. A query
//! beginning with `?` flips it into ask mode — the list gives way to a single
//! mode panel that composes a free-form question against the active tab.

use iced::alignment::{Horizontal, Vertical};
use iced::widget::{Column, Space, button, container, row, scrollable, text, text_input};
use iced::{Element, Length, Padding};

use crate::app::{App, AskAvail, Message, PALETTE_ID, PaletteRow, pad, plural};
use crate::icons::{self, icon};
use crate::theme::{self, Tokens};

pub fn view(app: &App, t: Tokens) -> Element<'_, Message> {
    let ask = app.palette_ask_mode();

    let placeholder =
        if ask { "Ask anything about this tab…" } else { "Search tools, or paste anything…" };
    let input = text_input(placeholder, &app.palette_query)
        .id(PALETTE_ID)
        .on_input(Message::PaletteQueryChanged)
        .on_submit(Message::PaletteRun)
        .padding(pad(12.0, 14.0))
        .size(15.0)
        .style(theme::search_input(t));

    // The mode marker to the left of the field: a search lens for tools, or a
    // sparkles "Ask" badge for ask mode — the consumed `?`, made visible, so the
    // question text alone lives in the field.
    let leading: Element<'_, Message> = if ask {
        container(
            row![
                icon(icons::SPARKLES, 13.0).color(t.accent),
                text("Ask").size(12.5).font(theme::semibold()).color(t.accent),
            ]
            .spacing(5.0)
            .align_y(Vertical::Center),
        )
        .padding(pad(4.0, 9.0))
        .style(theme::pill(t.accent_soft, t.accent))
        .into()
    } else {
        icon(icons::SEARCH, 15.0).color(t.fg_faint).into()
    };
    let search = row![leading, input]
        .spacing(10.0)
        .align_y(Vertical::Center)
        .padding(pad(10.0, 14.0));

    let body = if ask { ask_panel(app, t) } else { list_body(app, t) };

    let footer_hint = if ask {
        match app.ask_avail() {
            AskAvail::Ready => "⏎ ask   esc close",
            _ => "⏎ settings   esc close",
        }
    } else {
        "↑↓ navigate   ⏎ run   esc close"
    };
    let footer = container(text(footer_hint).size(11.0).font(theme::mono()).color(t.fg_faint))
        .padding(pad(9.0, 14.0));

    let card = container(
        iced::widget::column![search, divider(t), body, divider(t), footer].spacing(0),
    )
    .width(Length::Fixed(560.0))
    .style(theme::elevated(t))
    .clip(true);

    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Center)
        .padding(Padding { top: 108.0, right: 0.0, bottom: 0.0, left: 0.0 })
        .into()
}

/// The tool list, its section headers, and the trailing "Ask AI" row when a
/// provider is on and the query is empty.
fn list_body(app: &App, t: Tokens) -> Element<'_, Message> {
    let empty_query = app.palette_query.trim().is_empty();
    let mut list = Column::new().spacing(2.0).width(Length::Fill);
    let mut sug_header = false;
    let mut all_header = false;
    for (i, r) in app.palette_rows.iter().enumerate() {
        if empty_query {
            if r.suggested && !sug_header {
                list = list.push(overline(t, "SUGGESTED"));
                sug_header = true;
            } else if !r.suggested && !all_header {
                list = list.push(overline(t, "ALL TOOLS"));
                all_header = true;
            }
        }
        list = list.push(palette_row(t, r, i == app.palette_selected));
    }

    let list = container(list).padding(pad(6.0, 8.0));
    // Long result sets scroll; short ones hug their content.
    let listing: Element<'_, Message> = if app.palette_rows.len() > 7 {
        scrollable(list)
            .spacing(4.0)
            .style(theme::scroll(t))
            .height(Length::Fixed(340.0))
            .into()
    } else {
        list.into()
    };

    if app.palette_has_ask_row() {
        // The ask row sits below the list (outside any scroll) so it is always
        // reachable; it selects at the index just past the tool rows.
        let selected = app.palette_selected == app.palette_rows.len();
        iced::widget::column![listing, divider(t), ask_discover_row(t, selected)].spacing(0).into()
    } else {
        listing
    }
}

/// The quiet discoverability row: prefills `?` and stays in ask mode.
fn ask_discover_row(t: Tokens, selected: bool) -> Element<'static, Message> {
    let content = row![
        icon(icons::SPARKLES, 15.0).color(t.accent),
        text("Ask AI about this…").size(13.5).color(if selected { t.accent } else { t.fg }),
        Space::new().width(Length::Fill),
        container(text("?").size(11.0).font(theme::mono()).color(t.fg_muted))
            .padding(pad(3.0, 8.0))
            .style(theme::tag(t)),
    ]
    .spacing(11.0)
    .align_y(Vertical::Center);

    container(
        button(content)
            .on_press(Message::PaletteAsk)
            .width(Length::Fill)
            .padding(pad(9.0, 12.0))
            .style(theme::result_button(t, selected)),
    )
    .padding(pad(6.0, 8.0))
    .into()
}

/// The ask mode body: a context line describing what rides along with the
/// question (or a hint routing to Settings when no provider can answer). The
/// question itself is composed in the field above, beside the "Ask" badge.
fn ask_panel(app: &App, t: Tokens) -> Element<'_, Message> {
    let context: Element<'_, Message> = match app.ask_avail() {
        AskAvail::Ready => {
            let (on_selection, chars) = app.ask_context_info();
            let subject = if on_selection { "with selection" } else { "with this tab's content" };
            row![
                icon(icons::FILE_TEXT, 12.0).color(t.fg_faint),
                text(format!("{subject} · {}", plural(chars, "char")))
                    .size(12.5)
                    .color(t.fg_muted),
            ]
            .spacing(8.0)
            .align_y(Vertical::Center)
            .into()
        }
        AskAvail::Off => settings_hint(t, "AI is off — press ⏎ to open Settings → AI"),
        AskAvail::ModelMissing => {
            settings_hint(t, "model not downloaded — press ⏎ to open Settings → AI")
        }
        AskAvail::RemoteUnset => {
            settings_hint(t, "no remote model set — press ⏎ to open Settings → AI")
        }
    };

    container(context).width(Length::Fill).padding(pad(16.0, 16.0)).into()
}

/// The not-ready context line: a soft warning that ⏎ opens Settings → AI.
fn settings_hint(t: Tokens, message: &str) -> Element<'static, Message> {
    row![
        icon(icons::TRIANGLE_ALERT, 13.0).color(t.warning),
        text(message.to_string()).size(12.5).color(t.fg_muted),
    ]
    .spacing(8.0)
    .align_y(Vertical::Center)
    .into()
}

/// The Lucide glyph for a tool category, so each row in ALL TOOLS is scannable
/// by kind rather than repeating one command glyph.
fn category_glyph(category: &str) -> char {
    match category {
        "Encode / Decode" => icons::ARROW_LEFT_RIGHT,
        "Format / Validate" => icons::BRACES,
        "Generate" => icons::DICES,
        "Crypto / Certs" => icons::SHIELD,
        "Text / Data" => icons::TYPE,
        "System" => icons::TERMINAL,
        "AI" => icons::BOT,
        _ => icons::COMMAND,
    }
}

fn palette_row<'a>(t: Tokens, r: &'a PaletteRow, selected: bool) -> Element<'a, Message> {
    let glyph = if r.suggested { icons::SPARKLES } else { category_glyph(&r.category) };
    let tag = container(text(r.category.clone()).size(10.5).color(t.fg_muted))
        .padding(pad(3.0, 8.0))
        .style(theme::tag(t));

    let content = row![
        icon(glyph, 15.0).color(if r.suggested { t.accent } else { t.fg_faint }),
        text(r.name.clone()).size(13.5).color(if selected { t.accent } else { t.fg }),
        Space::new().width(Length::Fill),
        tag,
    ]
    .spacing(11.0)
    .align_y(Vertical::Center);

    button(content)
        .on_press(Message::RunTool(r.tool_id.clone()))
        .width(Length::Fill)
        .padding(pad(9.0, 12.0))
        .style(theme::result_button(t, selected))
        .into()
}

fn overline(t: Tokens, label: &str) -> Element<'static, Message> {
    container(text(label.to_string()).size(10.5).font(theme::semibold()).color(t.fg_faint))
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
