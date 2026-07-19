//! The output panel below the editor: header with live param controls, then
//! structured rows, raw output, or a soft error banner.

use iced::alignment::Vertical;
use iced::widget::{
    Column, Row, Space, button, container, row, scrollable, text, text_input, tooltip,
};
use iced::{Element, Length};

use super::{copy_button, error_banner, status_color, truncate};
use crate::app::{
    App, AskRun, AskState, CopyMark, FOLLOWUP_ID, Message, PATTERN_ID, ToolRun, pad, plural,
};
use crate::icons::{self, icon};
use crate::keys::Action;
use crate::theme::{self, Tokens};
use tentakit_core::ai::AgentEvent;
use tentakit_core::{MarkedText, Output, ParamKind, ParamSpec, Params};

pub fn view(app: &App, t: Tokens) -> Element<'_, Message> {
    // An ask shares the panel slot with tool runs; when present it is what shows.
    if let Some(ask) = app.active_tab().ask.as_ref() {
        return panel(t, ask_header(app, t, ask), ask_body(app, t, ask));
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
    // Expression params get a full-width row in the body instead of a header
    // slot; params gated on another param's value sit out until it holds.
    for spec in &run.specs {
        if matches!(spec.kind, ParamKind::Expression) || !spec.visible(&run.params) {
            continue;
        }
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
                let segment: Element<'a, Message> = button(
                    text(*opt)
                        .size(11.5)
                        .color(if active { t.on_accent } else { t.fg_muted }),
                )
                .on_press(Message::SetParam(spec.key.to_string(), opt.to_string()))
                .padding(pad(4.0, 9.0))
                .style(theme::segment_button(t, active))
                .into();
                seg = seg.push(with_hint(t, segment, spec.option_hint(opt)));
            }
            container(seg).padding(2.0).style(theme::tile(t)).into()
        }
        ParamKind::Bool => {
            let on = params.get_bool(spec.key);
            let chip: Element<'a, Message> =
                button(text(spec.label).size(11.5).color(if on { t.on_accent } else { t.fg_muted }))
                    .on_press(Message::SetParam(spec.key.to_string(), (!on).to_string()))
                    .padding(pad(5.0, 10.0))
                    .style(theme::toggle_chip(t, on))
                    .into();
            with_hint(t, chip, spec.hint)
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
        // Never reaches the header — the caller filters expressions into
        // their own body rows (see `expression_body`).
        ParamKind::Expression => Space::new().into(),
    }
}

/// Wraps a param control in a hover tooltip when its spec carries hint text —
/// how a bare "pcre" segment or an "m" chip explains itself.
fn with_hint<'a>(
    t: Tokens,
    control: Element<'a, Message>,
    hint: Option<&'static str>,
) -> Element<'a, Message> {
    let Some(hint) = hint else { return control };
    tooltip(
        control,
        container(text(hint).size(11.5).color(t.fg_muted))
            .padding(pad(5.0, 9.0))
            .max_width(320.0)
            .style(theme::tile(t)),
        tooltip::Position::Bottom,
    )
    .gap(6.0)
    .into()
}

fn body<'a>(app: &'a App, t: Tokens, run: &'a ToolRun) -> Element<'a, Message> {
    // A tool with expression params (regex) keeps them pinned in the body —
    // including through an error, which is exactly when they need editing.
    let exprs: Vec<&ParamSpec> = run
        .specs
        .iter()
        .filter(|s| matches!(s.kind, ParamKind::Expression) && s.visible(&run.params))
        .collect();
    if !exprs.is_empty() {
        return expression_body(app, t, run, exprs);
    }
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

/// The expression-tool body (regex): full-width mono inputs pinned at the top,
/// then a scrollable stack of the marked-up test text, the substitution result
/// (in replace mode), and the per-match sections. On an invalid expression the
/// inputs stay put and the engine's error shows beneath them.
fn expression_body<'a>(
    app: &'a App,
    t: Tokens,
    run: &'a ToolRun,
    exprs: Vec<&'a ParamSpec>,
) -> Element<'a, Message> {
    let mut col = Column::new().spacing(8.0).width(Length::Fill);
    for (i, spec) in exprs.iter().enumerate() {
        // The first expression is the tool's program (the pattern); its row
        // carries the at-a-glance verdict and the id ⌘F focuses.
        let status = (i == 0).then(|| expression_status(t, run)).flatten();
        let id = (i == 0).then_some(PATTERN_ID);
        col = col.push(expression_row(t, spec, &run.params, status, id));
    }

    let mut inner = Column::new().spacing(14.0).width(Length::Fill);
    match &run.outcome {
        Err(err) => {
            // A blank pattern isn't a fault — the input's placeholder already
            // says what to do. A typed-but-broken one shows the engine's full
            // error: regex errors point at the offending spot, so keep shape.
            let primary = exprs.first().map(|s| s.key).unwrap_or_default();
            if !run.params.get_or(primary, "").is_empty() {
                inner = inner.push(
                    container(text(err.clone()).size(12.0).font(theme::mono()).color(t.danger))
                        .width(Length::Fill)
                        .padding(pad(10.0, 12.0))
                        .style(theme::danger_banner(t)),
                );
            }
        }
        Ok(out) => {
            let replace_mode = run.params.get("mode") == Some("replace");
            // Match mode echoes the highlighted source in the panel when the
            // editor can't mirror it (a selection-scoped run). Replace mode's
            // whole diff lives in the edit area now, so the panel just carries
            // the per-match cards (each with its own change and replace).
            if !replace_mode
                && app.editor_marked_text().is_none()
                && let Some(marks) = out.marks.as_ref().filter(|m| !m.text.is_empty())
            {
                inner = inner.push(labelled(t, "TEST TEXT", marked_text(t, marks)));
            }
            inner = inner.push(sections(app, t, out));
            if let Some(more) = show_more(t, out) {
                inner = inner.push(more);
            }
        }
    }
    col = col.push(
        scrollable(container(inner).width(Length::Fill).align_y(Vertical::Top))
            .spacing(6.0)
            .style(theme::scroll(t))
            .width(Length::Fill)
            .height(Length::Fill),
    );
    col.into()
}

fn expression_row<'a>(
    t: Tokens,
    spec: &'a ParamSpec,
    params: &'a Params,
    status: Option<Element<'a, Message>>,
    id: Option<&'static str>,
) -> Element<'a, Message> {
    let key = spec.key.to_string();
    let mut input = text_input(spec.label, params.get_or(spec.key, &spec.default))
        .on_input(move |v| Message::SetParam(key.clone(), v))
        .font(theme::mono())
        .size(13.0)
        .padding(pad(7.0, 10.0))
        .width(Length::Fill)
        .style(theme::param_input(t));
    if let Some(id) = id {
        input = input.id(id);
    }
    let mut row = Row::new().spacing(10.0).align_y(Vertical::Center);
    row = row.push(input);
    if let Some(status) = status {
        row = row.push(status);
    }
    row.into()
}

/// The "Show more" control under a truncated match list: raises the run's
/// section `limit` by another page. Absent once every match has a section.
/// The anchored sections are exactly the per-match ones, so counting them is
/// counting what's shown — no reparsing of the limit param needed.
fn show_more(t: Tokens, out: &Output) -> Option<Element<'_, Message>> {
    const PAGE: usize = 100;
    let total = out.marks.as_ref()?.match_count;
    let shown = out.sections.iter().filter(|s| s.anchor.is_some()).count();
    if shown == 0 || total <= shown {
        return None;
    }
    let more = (total - shown).min(PAGE);
    Some(
        button(text(format!("Show {more} more")).size(12.0).color(t.fg_muted))
            .on_press(Message::SetParam("limit".to_string(), (shown + PAGE).to_string()))
            .padding(pad(6.0, 12.0))
            .style(theme::secondary_button(t))
            .into(),
    )
}

/// The pattern row's right-edge verdict: a live match count, or "invalid"
/// while the expression doesn't parse. Quiet while the pattern is blank.
fn expression_status<'a>(t: Tokens, run: &'a ToolRun) -> Option<Element<'a, Message>> {
    match &run.outcome {
        Ok(out) => {
            let n = out.marks.as_ref().map_or(0, |m| m.match_count);
            let label = if n == 1 { "1 match".to_string() } else { format!("{n} matches") };
            let color = if n > 0 { t.success } else { t.fg_muted };
            Some(text(label).size(11.5).color(color).into())
        }
        Err(_) => Some(text("invalid").size(11.5).color(t.danger).into()),
    }
}

/// A match card's own change: the matched text struck red, an arrow, then the
/// replacement in green (or "removed" when it expands to nothing).
fn match_change<'a>(t: Tokens, old: &str, new: &str) -> Element<'a, Message> {
    let new_el: Element<'a, Message> = if new.is_empty() {
        text("removed").size(12.5).color(t.fg_faint).into()
    } else {
        text(new.to_string()).size(12.5).font(theme::mono()).color(t.success).into()
    };
    row![
        text(old.to_string()).size(12.5).font(theme::mono()).color(t.danger),
        text("→").size(12.5).color(t.fg_faint),
        new_el,
    ]
    .spacing(8.0)
    .align_y(Vertical::Center)
    .into()
}

/// A single match's replace icon: substitutes just that match in the editor,
/// leaving the rest of the buffer intact.
fn replace_match_button(t: Tokens, offset: usize) -> Element<'static, Message> {
    let control: Element<'static, Message> =
        button(icon(icons::ARROW_LEFT_RIGHT, 12.0).color(t.fg_faint))
            .on_press(Message::ReplaceMatch(offset))
            .padding(pad(2.0, 4.0))
            .style(theme::icon_button(t))
            .into();
    with_hint(t, control, Some("Replace this match in editor"))
}

/// A faint uppercase label over a block, echoing the section-title treatment.
fn labelled<'a>(t: Tokens, label: &'static str, content: Element<'a, Message>) -> Element<'a, Message> {
    Column::new()
        .spacing(6.0)
        .width(Length::Fill)
        .push(text(label).size(10.5).font(theme::semibold()).color(t.fg_faint))
        .push(content)
        .into()
}

/// The test text re-rendered with highlight washes: mark boundaries slice it
/// into runs, each tinted by its innermost covering mark. Group marks beat the
/// whole-match wash they sit inside (the innermost is the one opening last);
/// whole-match tints alternate so adjacent matches stay distinguishable.
fn marked_text<'a>(t: Tokens, marked: &'a MarkedText) -> Element<'a, Message> {
    let src = marked.text.as_str();
    let mut cuts: Vec<usize> = vec![0, src.len()];
    for m in &marked.marks {
        cuts.push(m.range.start);
        cuts.push(m.range.end);
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut spans: Vec<iced::widget::text::Span<'a, (), iced::Font>> = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let mut group: Option<(usize, iced::Color)> = None;
        let mut whole: Option<iced::Color> = None;
        for m in marked.marks.iter().filter(|m| m.range.start <= a && b <= m.range.end) {
            match &m.group {
                Some(g) => {
                    let color = t.group_palette[(g.number - 1) % t.group_palette.len()];
                    if group.is_none_or(|(start, _)| m.range.start >= start) {
                        group = Some((m.range.start, color));
                    }
                }
                None => whole = Some(t.match_tints[m.match_index % t.match_tints.len()]),
            }
        }
        let mut span = iced::widget::span(&src[a..b]).color(t.fg);
        if let Some(bg) = group.map(|(_, c)| c).or(whole) {
            span = span.background(bg).border(iced::border::rounded(2.0));
        }
        spans.push(span);
    }

    container(
        iced::widget::rich_text(spans)
            .font(theme::mono())
            .size(12.5)
            .width(Length::Fill),
    )
    .width(Length::Fill)
    .padding(pad(12.0, 14.0))
    .style(theme::tile(t))
    .into()
}

fn sections<'a>(app: &'a App, t: Tokens, out: &'a Output) -> Element<'a, Message> {
    // Anchored sections (regex matches) get a jump-to-source icon, but only
    // while the run's offsets actually index the editor buffer — the same
    // gate as the editor's in-place washes.
    let jumpable = app.editor_marked_text().is_some();
    // In replace mode each match card carries its own change and a one-match
    // replace, instead of the jump icon — the editor shows the whole diff, so
    // there is nowhere to jump to.
    let replaceable = app.is_regex_replace_run();
    let mut col = Column::new().spacing(16.0).width(Length::Fill);
    // A flattened index across every section, so each row's copy button targets
    // the same row the app's `output_row_value` resolves.
    let mut flat = 0usize;
    for section in &out.sections {
        let mut block = Column::new().spacing(6.0).width(Length::Fill);
        let title: Element<'a, Message> =
            text(section.title.clone()).size(10.5).font(theme::semibold()).color(t.fg_faint).into();
        block = block.push(match section.anchor.filter(|_| jumpable) {
            Some(offset) => {
                let control =
                    if replaceable { replace_match_button(t, offset) } else { jump_button(t, offset) };
                Row::new().spacing(6.0).align_y(Vertical::Center).push(title).push(control).into()
            }
            None => title,
        });
        // The match's own change, beneath its title: old → new.
        if replaceable
            && jumpable
            && let Some(offset) = section.anchor
            && let Some((old, new)) = app.match_diff(offset)
        {
            block = block.push(container(match_change(t, &old, &new)).padding(pad(0.0, 8.0)));
        }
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

/// The jump icon beside an anchored section's title (a regex match): clicking
/// moves the editor caret to the match, scrolling its line into view.
fn jump_button(t: Tokens, offset: usize) -> Element<'static, Message> {
    let control: Element<'static, Message> =
        button(icon(icons::LOCATE, 12.0).color(t.fg_faint))
            .on_press(Message::JumpToOffset(offset))
            .padding(pad(2.0, 4.0))
            .style(theme::icon_button(t))
            .into();
    with_hint(t, control, Some("Go to match in editor"))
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

    // Every affordance in the header acts on the current (last) turn.
    let current = ask.current();
    let done = matches!(current.state, AskState::Done(_));

    let mut controls = Row::new().spacing(8.0).align_y(Vertical::Center);
    controls = controls.push(label);
    controls = controls.push(Space::new().width(Length::Fill));
    // Agent-proposed buffer edits (Propose mode): apply them, or discard.
    if done && !current.staged.is_empty() {
        let apply = button(
            text(format!("Apply {}", plural(current.staged.len(), "edit")))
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
    if done {
        let copied = matches!(app.copied, Some((CopyMark::Output, _)));
        controls = controls.push(copy_button(t, copied, Message::CopyOutput));
    }
    // The trace toggle appears once any turn has narrated. It flips the whole
    // thread's expanded state — the persisted Settings row only decides whether
    // a *new* ask starts out narrating.
    if ask.turns.iter().any(|turn| !turn.trace.is_empty()) {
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

    // The per-turn questions live in the body now, so the header is just the
    // provider label and its controls.
    controls.into()
}

fn ask_body<'a>(app: &'a App, t: Tokens, ask: &'a AskRun) -> Element<'a, Message> {
    let mut col = Column::new().spacing(16.0).width(Length::Fill);
    let last = ask.turns.len().saturating_sub(1);
    for (i, turn) in ask.turns.iter().enumerate() {
        col = col.push(ask_turn(app, t, ask, turn));
        if i < last {
            col = col.push(super::divider(t));
        }
    }
    // The follow-up composer appears once the current turn has settled, so a
    // reply can't race an in-flight dispatch.
    if ask.can_follow_up() {
        col = col.push(followup_composer(t, ask));
    }

    scrollable(container(col).width(Length::Fill).align_y(Vertical::Top))
        .spacing(6.0)
        .style(theme::scroll(t))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// One turn of the conversation: the question, then (when the trace is open)
/// this turn's narration, then the answer / spinner / error, then any edits it
/// proposed.
fn ask_turn<'a>(
    app: &'a App,
    t: Tokens,
    ask: &'a AskRun,
    turn: &'a crate::app::AskTurn,
) -> Element<'a, Message> {
    let mut block = Column::new().spacing(10.0).width(Length::Fill);
    block = block
        .push(speaker("You", t.fg_faint, text(turn.question.clone()).size(13.0).color(t.fg).into()));

    if ask.trace_open && !turn.trace.is_empty() {
        block = block.push(trace_block(t, &turn.trace));
    }

    let tail: Element<'a, Message> = match &turn.state {
        // Otto's ink cloud: the three layers live in the SVG; the tint pulses
        // slowly on the app's animation tick (opacity-only, cheap).
        AskState::Pending => row![
            super::brand_svg(
                super::brand_ink(),
                26.0,
                t.mix(t.bg1, t.accent, 0.45 + 0.5 * super::pulse()),
            ),
            text("Otto is thinking…").size(13.0).color(t.fg_muted),
        ]
        .spacing(9.0)
        .align_y(Vertical::Center)
        .into(),
        AskState::Done(answer) => {
            speaker("Otto", t.accent, text(answer.clone()).size(13.0).color(t.fg).into())
        }
        AskState::Failed(err) => error_banner(t, "The ask didn't go through", err),
    };
    block = block.push(tail);

    if let Some(edits) = staged_edits(app, t, &turn.staged) {
        block = block.push(edits);
    }
    block.into()
}

/// A chat line: a fixed-width speaker tag beside the turn's content, so the
/// "You"/"Otto" labels form a column the eye can scan down the transcript.
fn speaker<'a>(
    who: &'static str,
    tint: iced::Color,
    body: Element<'a, Message>,
) -> Element<'a, Message> {
    row![
        container(text(who).size(10.5).font(theme::semibold()).color(tint))
            .width(Length::Fixed(38.0)),
        container(body).width(Length::Fill),
    ]
    .spacing(10.0)
    .align_y(Vertical::Top)
    .into()
}

/// The reply box under the transcript: ⏎ sends a follow-up that continues the
/// conversation. Bound to the run's own draft so it survives tab switches.
fn followup_composer<'a>(t: Tokens, ask: &'a AskRun) -> Element<'a, Message> {
    text_input("Reply to continue…", &ask.draft)
        .id(FOLLOWUP_ID)
        .on_input(Message::AskFollowUpChanged)
        .on_submit(Message::AskFollowUpSubmit)
        .padding(pad(9.0, 12.0))
        .size(13.0)
        .style(theme::param_input(t))
        .into()
}

/// The agent's proposed buffer edits (Propose mode, before Apply) as diffs: a
/// replacement diffs against what it would overwrite (the selection, else the
/// buffer); an insertion shows as added lines. `None` when nothing is staged.
fn staged_edits<'a>(
    app: &'a App,
    t: Tokens,
    staged: &'a [crate::agent::StagedEdit],
) -> Option<Element<'a, Message>> {
    use crate::agent::StagedEdit;
    if staged.is_empty() {
        return None;
    }
    let base = app.edit_base();
    let mut col = Column::new().spacing(10.0).width(Length::Fill);
    for edit in staged {
        col = col.push(match edit {
            StagedEdit::Replace(new) => labelled(t, "PROPOSED EDIT", super::diff::view(t, &base, new)),
            StagedEdit::Insert(text) => {
                labelled(t, "PROPOSED INSERT", super::diff::view(t, "", text))
            }
        });
    }
    Some(col.into())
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
