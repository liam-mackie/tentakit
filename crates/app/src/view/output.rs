//! The output panel below the editor: header with live param controls, then
//! structured rows, raw output, or a soft error banner.

use iced::alignment::Vertical;
use iced::widget::{Column, Row, Space, button, container, row, scrollable, text, text_input};
use iced::{Element, Length};

use super::{copy_button, error_banner, status_color, truncate};
use crate::app::{App, AskRun, AskState, CopyMark, Message, ToolRun, pad, plural};
use crate::icons::{self, icon};
use crate::keys::Action;
use crate::theme::{self, Tokens};
use tentakit_core::ai::AgentEvent;
use tentakit_core::{Output, ParamKind, ParamSpec, Params};

pub fn view(app: &App, t: Tokens) -> Element<'_, Message> {
    // An ask shares the panel slot with tool runs; when present it is what shows.
    if let Some(ask) = app.active_tab().ask.as_ref() {
        return panel(t, ask_header(app, t, ask), ask_body(t, ask));
    }

    let Some(run) = app.active_tab().output.as_ref() else {
        return Space::new().into();
    };
    panel(t, header(app, t, run), body(app, t, run))
}

/// The shared panel frame: a header over a body, filling the panel region.
fn panel<'a>(
    t: Tokens,
    header: Element<'a, Message>,
    body: Element<'a, Message>,
) -> Element<'a, Message> {
    let inner = iced::widget::column![header, body].spacing(12).height(Length::Fill);
    container(inner)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(pad(14.0, 18.0))
        .style(theme::output_panel(t))
        .into()
}

fn header<'a>(app: &'a App, t: Tokens, run: &'a ToolRun) -> Element<'a, Message> {
    let mut left = Row::new().spacing(12.0).align_y(Vertical::Center);
    left = left.push(text("OUTPUT").size(10.5).font(theme::semibold()).color(t.fg_faint));
    left = left.push(text(run.name.clone()).size(13.5).font(theme::semibold()).color(t.fg));
    for spec in &run.specs {
        left = left.push(param_control(t, spec, &run.params));
    }

    let copied = matches!(app.copied, Some((CopyMark::Output, _)));
    // Ascribed to Element<'a>: Row::push's generic Into demands exact lifetime
    // equality, so 'static controls must be coerced before joining the borrowed
    // `left` in one row (the row! macro used to do this LUB coercion for free).
    let copy: Element<'a, Message> = copy_button(t, copied, Message::CopyOutput);

    let open_tab: Element<'a, Message> = button(icon(icons::FILE_PLUS, 15.0).color(t.fg_muted))
        .on_press(Message::OpenOutputAsTab)
        .padding(pad(6.0, 7.0))
        .style(theme::icon_button(t))
        .into();

    let close: Element<'a, Message> = button(icon(icons::X, 14.0).color(t.fg_muted))
        .on_press(Message::CloseOutput)
        .padding(pad(6.0, 7.0))
        .style(theme::icon_button(t))
        .into();

    let mut controls = Row::new().spacing(8.0).align_y(Vertical::Center);
    controls = controls.push(left);
    controls = controls.push(Space::new().width(Length::Fill));
    // A fresh, successful run can be committed straight into the editor; the
    // button is offered only then and carries the same ⌘⏎ that triggers it.
    if app.can_replace_output() {
        let replace: Element<'a, Message> = replace_button(t, app.hint(Action::Primary));
        controls = controls.push(replace);
    }
    controls = controls.push(copy);
    controls = controls.push(open_tab);
    controls = controls.push(close);
    controls.into()
}

/// The header "Replace" control: commits the run's output into the editor,
/// carrying the ⌘⏎ hint it shares with the keyboard shortcut. Styled like the
/// Copy control beside it.
fn replace_button(t: Tokens, hint: String) -> Element<'static, Message> {
    button(
        row![
            icon(icons::ARROW_LEFT_RIGHT, 13.0).color(t.fg_muted),
            text("Replace").size(12.0).color(t.fg_muted),
            text(hint).size(11.5).font(theme::mono()).color(t.accent),
        ]
        .spacing(6.0)
        .align_y(Vertical::Center),
    )
    .on_press(Message::ReplaceWithOutput)
    .padding(pad(6.0, 10.0))
    .style(theme::hint_button(t))
    .into()
}

fn param_control<'a>(t: Tokens, spec: &'a ParamSpec, params: &Params) -> Element<'a, Message> {
    let current = params.get_or(spec.key, &spec.default).to_string();
    match &spec.kind {
        ParamKind::Choice(options) => {
            let mut seg = Row::new().spacing(2.0);
            for opt in options {
                let active = current == *opt;
                seg = seg.push(
                    button(
                        text(*opt)
                            .size(11.5)
                            .color(if active { t.on_accent } else { t.fg_muted }),
                    )
                    .on_press(Message::SetParam(spec.key.to_string(), opt.to_string()))
                    .padding(pad(4.0, 9.0))
                    .style(theme::segment_button(t, active)),
                );
            }
            container(seg).padding(2.0).style(theme::tile(t)).into()
        }
        ParamKind::Bool => {
            let on = params.get_bool(spec.key);
            button(text(spec.label).size(11.5).color(if on { t.on_accent } else { t.fg_muted }))
                .on_press(Message::SetParam(spec.key.to_string(), (!on).to_string()))
                .padding(pad(5.0, 10.0))
                .style(theme::toggle_chip(t, on))
                .into()
        }
        ParamKind::Text => {
            let key = spec.key.to_string();
            text_input(spec.label, &current)
                .on_input(move |v| Message::SetParam(key.clone(), v))
                .width(Length::Fixed(150.0))
                .padding(pad(5.0, 9.0))
                .size(12.0)
                .style(theme::param_input(t))
                .into()
        }
    }
}

fn body<'a>(app: &'a App, t: Tokens, run: &'a ToolRun) -> Element<'a, Message> {
    match &run.outcome {
        // The banner hugs its content at the top rather than flooding the panel.
        Err(err) => container(error_banner(t, "Couldn't run this tool", err))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Vertical::Top)
            .into(),
        Ok(out) => {
            let content = if out.sections.is_empty() { raw(t, out) } else { sections(app, t, out) };
            // Anchor to the top so a short result hugs its content instead of a
            // blob stretched down the panel; long output still scrolls. `spacing`
            // reserves a scrollbar gutter only while the thumb is visible, so row
            // notes never run under it.
            scrollable(container(content).width(Length::Fill).align_y(Vertical::Top))
                .spacing(6.0)
                .style(theme::scroll(t))
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        }
    }
}

fn sections<'a>(app: &'a App, t: Tokens, out: &'a Output) -> Element<'a, Message> {
    let mut col = Column::new().spacing(16.0).width(Length::Fill);
    // A flattened index across every section, so each row's copy button targets
    // the same row the app's `output_row_value` resolves.
    let mut flat = 0usize;
    for section in &out.sections {
        let mut block = Column::new().spacing(6.0).width(Length::Fill);
        block = block
            .push(text(section.title.clone()).size(10.5).font(theme::semibold()).color(t.fg_faint));
        for r in &section.rows {
            let value =
                text(r.value.clone()).size(13.0).font(theme::mono()).color(status_color(t, r.status));
            let line: Element<'_, Message> = if r.key.is_empty() {
                // A keyless blob (a shell stdout/stderr stream) fills the width and
                // wraps; the copy button trails it at the top so it stays reachable.
                row![value.width(Length::Fill), row_copy(t, flat, app.copied)]
                    .spacing(6.0)
                    .align_y(Vertical::Top)
                    .into()
            } else {
                // The copy button hugs the value so it reads as attached to that
                // fact rather than floating at the panel edge; a note (when present)
                // is pushed out to the right.
                let mut line = Row::new().spacing(12.0).align_y(Vertical::Center);
                line = line.push(
                    container(text(r.key.clone()).size(12.0).color(t.fg_muted))
                        .width(Length::Fixed(110.0)),
                );
                line = line.push(
                    row![value, row_copy(t, flat, app.copied)].spacing(6.0).align_y(Vertical::Center),
                );
                line = line.push(Space::new().width(Length::Fill));
                if let Some(note) = &r.note {
                    line = line.push(text(note.clone()).size(11.5).color(t.fg_faint));
                }
                line.into()
            };
            // A small left inset sets the rows in from their section label.
            block = block.push(container(line).padding(pad(0.0, 8.0)));
            flat += 1;
        }
        col = col.push(block);
    }
    col.into()
}

/// A quiet per-row copy button at the row end that brightens on hover and flashes
/// a tick when it is the row that was last copied.
fn row_copy(t: Tokens, i: usize, copied: Option<(CopyMark, std::time::Instant)>) -> Element<'static, Message> {
    let done = matches!(copied, Some((CopyMark::PanelRow(j), _)) if j == i);
    button(
        icon(if done { icons::CHECK } else { icons::COPY }, 12.0)
            .color(if done { t.success } else { t.fg_faint }),
    )
    .on_press(Message::CopyRow(i))
    .padding(pad(4.0, 6.0))
    .style(theme::icon_button(t))
    .into()
}

fn raw<'a>(t: Tokens, out: &'a Output) -> Element<'a, Message> {
    let inner = text(out.body.clone()).size(12.5).font(theme::mono()).color(t.fg_muted);
    container(inner)
        .width(Length::Fill)
        .padding(pad(12.0, 14.0))
        .style(theme::tile(t))
        .into()
}

/// The ask header: an "ASK · <provider>" label with a whole-answer copy (once
/// answered) and close, over the question echoed muted.
fn ask_header<'a>(app: &'a App, t: Tokens, ask: &'a AskRun) -> Element<'a, Message> {
    let label = row![
        text("ASK").size(10.5).font(theme::semibold()).color(t.fg_faint),
        text(ask.provider).size(13.5).font(theme::semibold()).color(t.fg),
    ]
    .spacing(12.0)
    .align_y(Vertical::Center);

    let mut controls = Row::new().spacing(8.0).align_y(Vertical::Center);
    controls = controls.push(label);
    controls = controls.push(Space::new().width(Length::Fill));
    // Agent-proposed buffer edits (Propose mode): apply them, or discard.
    if matches!(ask.state, AskState::Done(_)) && !ask.staged.is_empty() {
        let apply = button(
            text(format!("Apply {}", plural(ask.staged.len(), "edit")))
                .size(12.0)
                .font(theme::semibold())
                .color(t.on_accent),
        )
        .on_press(Message::ApplyAgentEdits)
        .padding(pad(6.0, 12.0))
        .style(theme::primary_button(t));
        let discard = button(text("Discard").size(12.0).color(t.fg_muted))
            .on_press(Message::DiscardAgentEdits)
            .padding(pad(6.0, 12.0))
            .style(theme::secondary_button(t));
        controls = controls.push(apply);
        controls = controls.push(discard);
    }
    if matches!(ask.state, AskState::Done(_)) {
        let copied = matches!(app.copied, Some((CopyMark::Output, _)));
        controls = controls.push(copy_button(t, copied, Message::CopyOutput));
    }
    // The trace toggle appears once the loop has narrated anything. It flips
    // this ask's own expanded state — the persisted Settings row only decides
    // whether a *new* ask starts out narrating.
    if !ask.trace.is_empty() {
        let toggle: Element<'static, Message> = button(
            icon(icons::TERMINAL, 14.0).color(if ask.trace_open { t.accent } else { t.fg_muted }),
        )
        .on_press(Message::ToggleAskTrace)
        .padding(pad(6.0, 7.0))
        .style(theme::icon_button(t))
        .into();
        controls = controls.push(toggle);
    }
    controls = controls.push(
        button(icon(icons::X, 14.0).color(t.fg_muted))
            .on_press(Message::CloseOutput)
            .padding(pad(6.0, 7.0))
            .style(theme::icon_button(t)),
    );

    iced::widget::column![controls, text(truncate(&ask.question, 88)).size(12.5).color(t.fg_muted)]
        .spacing(6.0)
        .width(Length::Fill)
        .into()
}

fn ask_body<'a>(t: Tokens, ask: &'a AskRun) -> Element<'a, Message> {
    // The loop's live narration sits above whatever the ask's state shows —
    // the spinner while pending, the answer once done, the error on failure.
    // It shows while the ask's own `trace_open` is up: on by default while
    // running (per the Settings default), collapsed once the answer lands.
    let trace: Option<Element<'a, Message>> =
        (ask.trace_open && !ask.trace.is_empty()).then(|| trace_block(t, &ask.trace));

    let tail: Element<'a, Message> = match &ask.state {
        AskState::Pending => row![
            icon(icons::SPARKLES, 14.0).color(t.accent),
            text("Thinking…").size(13.0).color(t.fg_muted),
        ]
        .spacing(9.0)
        .align_y(Vertical::Center)
        .into(),
        AskState::Done(answer) => text(answer.clone()).size(13.0).color(t.fg).into(),
        AskState::Failed(err) => error_banner(t, "The ask didn't go through", err),
    };

    let mut col = Column::new().spacing(14.0).width(Length::Fill);
    if let Some(trace) = trace {
        col = col.push(trace);
    }
    col = col.push(tail);

    scrollable(container(col).width(Length::Fill).align_y(Vertical::Top))
        .spacing(6.0)
        .style(theme::scroll(t))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// The agent's narration as a quiet tile: thinking in faint prose, each tool
/// call in accent with its arguments, each result in faint mono. Streaming
/// thinking arrives as many small `Thinking` entries, so consecutive ones are
/// coalesced into a single paragraph. Long values are truncated for the panel
/// — the model saw the full text.
fn trace_block<'a>(t: Tokens, trace: &'a [AgentEvent]) -> Element<'a, Message> {
    let mut col = Column::new()
        .spacing(8.0)
        .width(Length::Fill)
        .push(text("ACTIVITY").size(10.5).font(theme::semibold()).color(t.fg_faint));
    let mut thinking = String::new();
    let flush = |col: Column<'a, Message>, thinking: &mut String| -> Column<'a, Message> {
        let para = std::mem::take(thinking);
        let para = para.trim();
        if para.is_empty() {
            return col;
        }
        col.push(text(para.to_string()).size(12.0).color(t.fg_faint))
    };
    for event in trace {
        match event {
            AgentEvent::Thinking(s) => {
                thinking.push_str(s);
            }
            AgentEvent::ToolCall { name, args } => {
                col = flush(col, &mut thinking);
                col = col
                    .push(
                        row![
                            text(format!("→ {name}")).size(12.0).font(theme::semibold()).color(t.accent),
                            text(truncate(args, 160)).size(12.0).font(theme::mono()).color(t.fg_muted),
                        ]
                        .spacing(8.0)
                        .align_y(Vertical::Top),
                    );
            }
            AgentEvent::ToolResult { name: _, content } => {
                col = flush(col, &mut thinking);
                col = col.push(
                    text(format!("← {}", truncate(content, 240)))
                        .size(12.0)
                        .font(theme::mono())
                        .color(t.fg_faint),
                );
            }
        }
    }
    col = flush(col, &mut thinking);
    container(col).width(Length::Fill).padding(pad(10.0, 12.0)).style(theme::tile(t)).into()
}
