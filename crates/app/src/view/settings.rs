//! Settings: every row is wired to real state. The gear or ⌘, opens it; Esc or
//! the back chevron returns to the editor.
//!
//! Groups are overline-labelled cards with hairline dividers between rows,
//! matching the rest of the shell. Cards fill the padded content width so there
//! is no dead space on the right at any window size. Theme and AI changes
//! persist to the config file; the storage rows tell users where their state
//! lives and let them copy the full path.

use iced::alignment::Vertical;
use iced::widget::{
    Column, Row, Space, button, container, progress_bar, row, scrollable, text, text_input,
};
use iced::{Element, Length};

use super::divider;
use crate::app::{App, CopyMark, Message, RemoteTestState, pad};
use crate::config::{AiProvider, ApplyMode, ThemePref, WebBackend};
use crate::icons::{self, icon};
use crate::keys::Action;
use crate::theme::{self, Tokens};
use tentakit_core::ai::{ModelSpec, catalog};

pub fn view(app: &App, t: Tokens) -> Element<'_, Message> {
    let header = row![
        button(icon(icons::CHEVRON_LEFT, 20.0).color(t.fg_muted))
            .on_press(Message::OpenSettings)
            .padding(pad(6.0, 7.0))
            .style(theme::icon_button(t)),
        text("Settings").size(24.0).font(theme::bold()).color(t.fg),
    ]
    .spacing(10.0)
    .align_y(Vertical::Center);

    let appearance = group(
        t,
        "APPEARANCE",
        vec![setting_row(t, "Theme", "Match the system or pin one", theme_segments(app, t))],
        None,
    );

    let hotkey_note = if let Some(err) = app.hotkey_error() {
        format!("Couldn't register — {err}")
    } else if app.hotkey_active() {
        "Active — summon Tentakit from anywhere".to_string()
    } else {
        "Unavailable — is another app using it?".to_string()
    };
    let general = group(
        t,
        "GENERAL",
        vec![setting_row(t, "Global hotkey", &hotkey_note, keycap(t, &app.hint(Action::Summon)))],
        None,
    );

    let storage = group(
        t,
        "STORAGE",
        vec![
            setting_row(
                t,
                "Config",
                "Where preferences are saved",
                path_control(app, t, app.config_path_display(), 0),
            ),
            setting_row(
                t,
                "Data",
                "Where scratch tabs are kept",
                path_control(app, t, app.data_path_display(), 1),
            ),
        ],
        None,
    );

    let content = iced::widget::column![
        header,
        appearance,
        general,
        ai_group(app, t),
        agent_group(app, t),
        keyboard_group(app, t),
        storage,
        footer(t)
    ]
    .spacing(24.0)
    .width(Length::Fill);

    scrollable(container(content).padding(pad(28.0, 40.0)).width(Length::Fill))
        .style(theme::scroll(t))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// The AI card: a provider segmented control, then a state block that depends on
/// the choice (built-in download lifecycle, remote inputs, or an off hint).
fn ai_group(app: &App, t: Tokens) -> Element<'_, Message> {
    let mut inner = Column::new().width(Length::Fill);
    inner = inner.push(setting_row(
        t,
        "Assistant",
        "Suggest a tool for pasted text · powers Ask",
        provider_segments(app, t),
    ));

    match app.ai_provider() {
        AiProvider::Off => {
            inner = inner.push(divider(t));
            inner = inner.push(state_block(off_hint(t)));
        }
        AiProvider::Builtin => {
            inner = inner.push(divider(t));
            inner = inner.push(state_block(builtin_block(app, t)));
        }
        AiProvider::OpenAi => inner = remote_rows(app, t, inner, RemoteCopy {
            endpoint_subtitle: "Base URL up to /v1",
            endpoint_placeholder: "http://localhost:11434/v1",
            model_subtitle: "The model name the server expects",
            model_placeholder: "e.g. llama3.2",
            key_subtitle: "Optional — sent as a bearer token",
            key_placeholder: "Optional",
        }),
        AiProvider::Anthropic => inner = remote_rows(app, t, inner, RemoteCopy {
            endpoint_subtitle: "Base URL",
            endpoint_placeholder: "https://api.anthropic.com",
            model_subtitle: "The Claude model id",
            model_placeholder: "claude-opus-4-8",
            key_subtitle: "Required — sent as x-api-key",
            key_placeholder: "sk-ant-…",
        }),
    }

    iced::widget::column![
        text("AI").size(10.5).font(theme::semibold()).color(t.fg_faint),
        container(inner).width(Length::Fill).padding(pad(2.0, 22.0)).style(theme::card(t)),
    ]
    .spacing(10.0)
    .into()
}

/// The endpoint rows OpenAI and Anthropic share — endpoint, model, key, and the
/// connection test — with per-provider copy. The `SetRemote*` messages write to
/// whichever provider is selected, so the rows themselves are provider-blind.
struct RemoteCopy {
    endpoint_subtitle: &'static str,
    endpoint_placeholder: &'static str,
    model_subtitle: &'static str,
    model_placeholder: &'static str,
    key_subtitle: &'static str,
    key_placeholder: &'static str,
}

fn remote_rows<'a>(
    app: &'a App,
    t: Tokens,
    mut inner: Column<'a, Message>,
    copy: RemoteCopy,
) -> Column<'a, Message> {
    inner = inner.push(divider(t));
    inner = inner.push(setting_row(
        t,
        "Endpoint",
        copy.endpoint_subtitle,
        text_field(t, app.remote_endpoint(), copy.endpoint_placeholder, false, Message::SetRemoteEndpoint),
    ));
    inner = inner.push(divider(t));
    inner = inner.push(setting_row(
        t,
        "Model",
        copy.model_subtitle,
        text_field(t, app.remote_model(), copy.model_placeholder, false, Message::SetRemoteModel),
    ));
    inner = inner.push(divider(t));
    inner = inner.push(setting_row(
        t,
        "API key",
        copy.key_subtitle,
        text_field(t, app.remote_api_key(), copy.key_placeholder, true, Message::SetRemoteApiKey),
    ));
    inner = inner.push(divider(t));
    inner = inner.push(setting_row(
        t,
        "Connection",
        "Send a test request to the endpoint",
        test_button(app, t),
    ));
    inner.push(state_block(remote_status(app, t)))
}

/// The AI Agent card: how the agentic Ask loop behaves — how its edits land,
/// which backend answers web searches, and whether the panel narrates the loop.
/// The agent itself needs no switch: Ask runs tools whenever the provider can
/// call them (a hint says so when it can't).
fn agent_group(app: &App, t: Tokens) -> Element<'_, Message> {
    let mut inner = Column::new().width(Length::Fill);

    inner = inner.push(setting_row(
        t,
        "Apply edits",
        "Propose changes to review, or apply them immediately",
        apply_mode_segments(app, t),
    ));

    inner = inner.push(divider(t));
    inner = inner.push(setting_row(
        t,
        "Web search",
        "Which backend answers web.search",
        web_backend_segments(app, t),
    ));
    if !matches!(app.web_backend(), WebBackend::DuckDuckGo) {
        inner = inner.push(divider(t));
        inner = inner.push(setting_row(
            t,
            "Search API key",
            "Sent to the chosen search backend",
            text_field(
                t,
                app.web_search_api_key(),
                "Required for this backend",
                true,
                Message::SetWebSearchApiKey,
            ),
        ));
    }

    inner = inner.push(divider(t));
    inner = inner.push(setting_row(
        t,
        "Show activity",
        "Narrate thinking and tool calls while the agent works",
        trace_segments(app, t),
    ));

    if !app.agent_provider_ready() {
        inner = inner.push(divider(t));
        inner = inner.push(state_block(agent_inactive_hint(t)));
    }

    iced::widget::column![
        text("AI AGENT").size(10.5).font(theme::semibold()).color(t.fg_faint),
        container(inner).width(Length::Fill).padding(pad(2.0, 22.0)).style(theme::card(t)),
    ]
    .spacing(10.0)
    .into()
}

fn trace_segments(app: &App, t: Tokens) -> Element<'_, Message> {
    let seg = |label: &'static str, on: bool| {
        let active = app.show_agent_trace() == on;
        button(text(label).size(12.5).color(if active { t.on_accent } else { t.fg_muted }))
            .on_press_maybe((!active).then_some(Message::SetShowAgentTrace(on)))
            .padding(pad(6.0, 14.0))
            .style(theme::segment_button(t, active))
    };
    container(row![seg("Hide", false), seg("Show", true)].spacing(4.0))
        .padding(4.0)
        .style(theme::tile(t))
        .into()
}

fn apply_mode_segments(app: &App, t: Tokens) -> Element<'_, Message> {
    let seg = |label: &'static str, mode: ApplyMode| {
        let active = app.agent_apply_mode() == mode;
        button(text(label).size(12.5).color(if active { t.on_accent } else { t.fg_muted }))
            .on_press_maybe((!active).then_some(Message::SetAgentApplyMode(mode)))
            .padding(pad(6.0, 14.0))
            .style(theme::segment_button(t, active))
    };
    container(
        row![seg("Propose", ApplyMode::Propose), seg("Auto", ApplyMode::Auto)].spacing(4.0),
    )
    .padding(4.0)
    .style(theme::tile(t))
    .into()
}

fn web_backend_segments(app: &App, t: Tokens) -> Element<'_, Message> {
    let seg = |label: &'static str, backend: WebBackend| {
        let active = app.web_backend() == backend;
        button(text(label).size(12.5).color(if active { t.on_accent } else { t.fg_muted }))
            .on_press_maybe((!active).then_some(Message::SetWebBackend(backend)))
            .padding(pad(6.0, 12.0))
            .style(theme::segment_button(t, active))
    };
    container(
        row![
            seg("DuckDuckGo", WebBackend::DuckDuckGo),
            seg("Brave", WebBackend::Brave),
            seg("Tavily", WebBackend::Tavily),
        ]
        .spacing(4.0),
    )
    .padding(4.0)
    .style(theme::tile(t))
    .into()
}

/// Shown when the selected provider can't drive the tool-calling loop — Ask
/// still answers, it just can't act.
fn agent_inactive_hint(t: Tokens) -> Element<'static, Message> {
    row![
        icon(icons::TRIANGLE_ALERT, 13.0).color(t.warning),
        text("Tool calling needs OpenAI, Anthropic, or a downloaded Coder model — the 0.5B answers without tools.")
            .size(12.0)
            .color(t.fg_muted),
    ]
    .spacing(9.0)
    .align_y(Vertical::Center)
    .into()
}

fn provider_segments(app: &App, t: Tokens) -> Element<'_, Message> {
    let segment = |label: &'static str, provider: AiProvider| {
        let active = app.ai_provider() == provider;
        button(text(label).size(12.5).color(if active { t.on_accent } else { t.fg_muted }))
            .on_press_maybe((!active).then_some(Message::SetAiProvider(provider)))
            .padding(pad(6.0, 14.0))
            .style(theme::segment_button(t, active))
    };
    container(
        row![
            segment("Off", AiProvider::Off),
            segment("Built-in", AiProvider::Builtin),
            segment("OpenAI", AiProvider::OpenAi),
            segment("Anthropic", AiProvider::Anthropic),
        ]
        .spacing(4.0),
    )
    .padding(4.0)
    .style(theme::tile(t))
    .into()
}

/// Wraps a state block so it sits inset from the provider row above it.
fn state_block(inner: Element<'_, Message>) -> Element<'_, Message> {
    container(inner).width(Length::Fill).padding(pad(14.0, 0.0)).into()
}

fn off_hint(t: Tokens) -> Element<'static, Message> {
    row![
        icon(icons::SPARKLES, 13.0).color(t.fg_faint),
        text("Nothing runs and no data leaves this machine until you pick a provider.")
            .size(12.0)
            .color(t.fg_faint),
    ]
    .spacing(9.0)
    .align_y(Vertical::Center)
    .into()
}

/// The built-in model picker: an "Ask model" list led by the classifier (the
/// 0.5B that powers tool suggestions) then the Coder ask choices, each with its
/// own download / download-in-progress / installed state. A quiet notice sits
/// above the list when the 0.5B is missing, since suggestions can't run without
/// it — see [`inactive_suggestions_notice`].
fn builtin_block(app: &App, t: Tokens) -> Element<'_, Message> {
    let intro = iced::widget::column![
        text("Ask model").size(12.5).font(theme::semibold()).color(t.fg),
        text("Answers free-form Ask. Tool suggestions always use the 0.5B.")
            .size(12.0)
            .color(t.fg_muted),
    ]
    .spacing(2.0);

    // Classifier first, then the Coder ask choices (the 0.5B is one of
    // `ask_choices` too, but it's already shown as the classifier row).
    let mut col = Column::new().spacing(0.0).width(Length::Fill).push(intro);
    if let Some(notice) = inactive_suggestions_notice(app, t) {
        col = col.push(Space::new().height(Length::Fixed(12.0))).push(notice);
    }
    col = col
        .push(Space::new().height(Length::Fixed(4.0)))
        .push(model_row(app, t, catalog::CLASSIFIER));
    for spec in ModelSpec::ask_choices().filter(|s| s.id != catalog::CLASSIFIER.id) {
        col = col.push(divider(t));
        col = col.push(model_row(app, t, spec));
    }
    if let Some(err) = app.download_error() {
        col = col.push(
            container(
                row![
                    icon(icons::TRIANGLE_ALERT, 13.0).color(t.danger),
                    text(format!("Download failed: {err}")).size(12.0).color(t.danger),
                ]
                .spacing(8.0)
                .align_y(Vertical::Center),
            )
            .padding(pad(10.0, 0.0)),
        );
    }
    col.into()
}

/// A quiet warning shown while the built-in provider is selected but its 0.5B
/// classifier isn't installed: tool suggestions can't run until it is. Carries an
/// inline Download that fetches just the classifier. Stands down once the 0.5B is
/// installed, or while it's already on its way — the progress bar tells that story.
fn inactive_suggestions_notice(app: &App, t: Tokens) -> Option<Element<'static, Message>> {
    if app.classifier_ready() || app.classifier_downloading() {
        return None;
    }
    let download = button(
        row![
            icon(icons::DOWNLOAD, 12.0).color(t.fg),
            text("Download").size(11.5).font(theme::semibold()).color(t.fg),
        ]
        .spacing(6.0)
        .align_y(Vertical::Center),
    )
    .on_press(Message::DownloadModel(catalog::CLASSIFIER))
    .padding(pad(6.0, 11.0))
    .style(theme::secondary_button(t));

    let tint = t.mix(t.bg2, t.warning, 0.16);
    let border = t.mix(t.bg2, t.warning, 0.34);
    Some(
        container(
            row![
                icon(icons::TRIANGLE_ALERT, 14.0).color(t.warning),
                text("Tool suggestions inactive — the 0.5B isn't installed")
                    .size(12.0)
                    .color(t.fg),
                Space::new().width(Length::Fill),
                download,
            ]
            .spacing(10.0)
            .align_y(Vertical::Center),
        )
        .width(Length::Fill)
        .padding(pad(10.0, 12.0))
        .style(move |_| iced::widget::container::Style {
            text_color: Some(t.fg),
            background: Some(iced::Background::Color(tint)),
            border: iced::Border { color: border, width: 1.0, radius: 10.0.into() },
            shadow: iced::Shadow::default(),
            snap: true,
        })
        .into(),
    )
}

/// One model in the picker: a select radio, the label/blurb/size copy, and a
/// state-dependent action (Download / Cancel / Queued / Remove / an "Installed"
/// badge for the classifier). Downloaded models carry a filled radio when they
/// are the selected ask model; the selected one's Remove is disabled with a hint.
fn model_row(app: &App, t: Tokens, spec: &'static ModelSpec) -> Element<'static, Message> {
    let is_classifier = spec.id == catalog::CLASSIFIER.id;
    let ready = app.model_downloaded(spec);
    let selected = app.ask_model_id() == spec.id;
    let downloading = app.download_in_flight(spec);
    // Queued behind another leg of the current sequence (an ask model waiting on
    // the classifier it auto-included) — offer no second Download button.
    let queued = app.download_queued(spec);

    let mut heading = row![text(spec.label).size(13.5).font(theme::semibold()).color(t.fg)]
        .spacing(8.0)
        .align_y(Vertical::Center);
    if selected && ready {
        heading = heading.push(selected_pill(t));
    }

    // The 0.5B's honest note doesn't promise it's installed — the action (badge /
    // Download / progress) carries that. It just says what the 0.5B is for.
    let size_note = if is_classifier {
        format!("{} · powers tool suggestions", human_download(spec.approx_download_bytes))
    } else {
        format!(
            "{} download · needs {} RAM",
            human_download(spec.approx_download_bytes),
            human_ram(spec.min_ram_bytes)
        )
    };
    let mut info = iced::widget::column![
        heading,
        text(spec.blurb).size(12.0).color(t.fg_muted),
        text(size_note).size(11.5).color(t.fg_faint),
    ]
    .spacing(3.0)
    .width(Length::Fill);
    if selected && ready && !is_classifier {
        info = info.push(
            text("Selected for Ask — choose another model to remove")
                .size(11.5)
                .color(t.fg_faint),
        );
    }
    // An ask model whose download will pull in the missing 0.5B says so up front.
    if !is_classifier && !ready && !queued && downloading.is_none() && !app.classifier_ready() {
        info = info.push(
            text("Download includes the 0.5B for suggestions").size(11.5).color(t.fg_faint),
        );
    }

    let action: Element<'static, Message> = if downloading.is_some() {
        button(text("Cancel").size(12.0).color(t.fg_muted))
            .on_press(Message::CancelDownload)
            .padding(pad(7.0, 12.0))
            .style(theme::secondary_button(t))
            .into()
    } else if queued {
        container(text("Queued").size(12.0).color(t.fg_faint)).padding(pad(7.0, 4.0)).into()
    } else if ready {
        if is_classifier {
            row![
                icon(icons::CHECK, 14.0).color(t.success),
                text("Installed").size(12.5).font(theme::semibold()).color(t.success),
            ]
            .spacing(7.0)
            .align_y(Vertical::Center)
            .into()
        } else {
            remove_button(t, spec, !selected)
        }
    } else {
        download_button(t, spec)
    };

    let header = row![radio_marker(t, spec, ready, selected), info, action]
        .spacing(12.0)
        .align_y(Vertical::Center);

    let mut col = Column::new().spacing(10.0).width(Length::Fill).push(header);
    if let Some((received, total)) = downloading {
        col = col.push(progress_line(t, received, total, app.download_step(), spec.label));
    }
    container(col).padding(pad(12.0, 0.0)).into()
}

/// The left-hand select control: a filled dot when this is the chosen ask model,
/// a clickable hollow ring when it's downloaded but not chosen, and a quiet
/// placeholder when it isn't downloaded (nothing to select yet).
fn radio_marker(
    t: Tokens,
    spec: &'static ModelSpec,
    ready: bool,
    selected: bool,
) -> Element<'static, Message> {
    if ready {
        let glyph = if selected { icons::CIRCLE_DOT } else { icons::CIRCLE };
        let color = if selected { t.accent } else { t.fg_muted };
        button(icon(glyph, 18.0).color(color))
            .on_press_maybe((!selected).then_some(Message::SelectAskModel(spec)))
            .padding(pad(6.0, 6.0))
            .style(theme::icon_button(t))
            .into()
    } else {
        container(icon(icons::CIRCLE, 18.0).color(t.fg_faint)).padding(pad(6.0, 6.0)).into()
    }
}

fn selected_pill(t: Tokens) -> Element<'static, Message> {
    container(text("Selected").size(10.5).font(theme::semibold()).color(t.accent))
        .padding(pad(2.0, 8.0))
        .style(theme::pill(t.accent_soft, t.accent))
        .into()
}

fn download_button(t: Tokens, spec: &'static ModelSpec) -> Element<'static, Message> {
    button(
        row![
            icon(icons::DOWNLOAD, 13.0).color(t.on_accent),
            text("Download").size(12.5).font(theme::semibold()).color(t.on_accent),
        ]
        .spacing(7.0)
        .align_y(Vertical::Center),
    )
    .on_press(Message::DownloadModel(spec))
    .padding(pad(7.0, 12.0))
    .style(theme::primary_button(t))
    .into()
}

/// A Remove button; disabled (and muted) when `enabled` is false — the case
/// where this model is the currently-selected ask model.
fn remove_button(t: Tokens, spec: &'static ModelSpec, enabled: bool) -> Element<'static, Message> {
    let tint = if enabled { t.danger } else { t.fg_faint };
    button(
        row![
            icon(icons::TRASH, 13.0).color(tint),
            text("Remove").size(12.5).color(tint),
        ]
        .spacing(7.0)
        .align_y(Vertical::Center),
    )
    .on_press_maybe(enabled.then_some(Message::RemoveModel(spec)))
    .padding(pad(7.0, 12.0))
    .style(theme::secondary_button(t))
    .into()
}

/// The per-model download progress: a byte counter over a thin accent bar. In a
/// multi-leg sequence (an ask-model download that auto-included the classifier),
/// `step` is `(leg, total)` and the head names the current file — "1/2 Qwen2.5
/// 0.5B" — so the user sees which model is downloading and how many remain.
fn progress_line(
    t: Tokens,
    received: u64,
    total: Option<u64>,
    step: Option<(usize, usize)>,
    label: &str,
) -> Element<'static, Message> {
    let fraction = total.map(|tot| received as f32 / tot.max(1) as f32).unwrap_or(0.0);
    let counts = match total {
        Some(tot) => format!("{} / {}", mb(received), mb(tot)),
        None => mb(received),
    };
    let head_label = match step {
        Some((leg, legs)) if legs > 1 => format!("{leg}/{legs} {label}"),
        _ => "Downloading…".to_string(),
    };
    let head = row![
        text(head_label).size(12.0).color(t.fg_muted),
        Space::new().width(Length::Fill),
        text(counts).size(12.0).font(theme::mono()).color(t.fg_muted),
    ]
    .spacing(10.0)
    .align_y(Vertical::Center);
    let bar = progress_bar(0.0..=1.0, fraction.clamp(0.0, 1.0))
        .length(Length::Fill)
        .girth(Length::Fixed(6.0))
        .style(theme::progress(t));
    iced::widget::column![head, bar].spacing(9.0).width(Length::Fill).into()
}

/// A rough download size: decimal GB (one decimal) at/above 1 GB, else whole MB
/// — the copy the picker shows under each model ("2.1 GB", "498 MB").
fn human_download(bytes: u64) -> String {
    const GB: f64 = 1_000_000_000.0;
    const MB: f64 = 1_000_000.0;
    let b = bytes as f64;
    if b >= GB { format!("{:.1} GB", b / GB) } else { format!("{:.0} MB", b / MB) }
}

/// A rough resident-memory hint, rounded to whole binary GB ("~4 GB").
fn human_ram(bytes: u64) -> String {
    format!("~{:.0} GB", bytes as f64 / 1_073_741_824.0)
}

fn remote_hint(app: &App, t: Tokens) -> Element<'_, Message> {
    let copy = match app.ai_provider() {
        AiProvider::Anthropic => "The Anthropic Messages API — needs an API key.",
        _ => "Any OpenAI-compatible server — oMLX, LM Studio, or hosted OpenAI.",
    };
    row![
        icon(icons::SPARKLES, 13.0).color(t.fg_faint),
        text(copy).size(12.0).color(t.fg_faint),
    ]
    .spacing(9.0)
    .align_y(Vertical::Center)
    .into()
}

/// The "Test" button: probes the endpoint on a worker thread. It reads "Testing…"
/// and is disabled while a probe is in flight, and is disabled until the
/// provider is configured (OpenAI needs a model; Anthropic needs a key).
fn test_button(app: &App, t: Tokens) -> Element<'_, Message> {
    let testing = matches!(app.remote_test_state(), RemoteTestState::Testing);
    let model_set = match app.ai_provider() {
        AiProvider::Anthropic => !app.remote_api_key().trim().is_empty(),
        _ => !app.remote_model().trim().is_empty(),
    };
    let label = if testing { "Testing…" } else { "Test" };
    button(
        row![
            icon(icons::ZAP, 13.0).color(t.fg),
            text(label).size(12.5).font(theme::semibold()).color(t.fg),
        ]
        .spacing(7.0)
        .align_y(Vertical::Center),
    )
    .on_press_maybe((!testing && model_set).then_some(Message::TestRemote))
    .padding(pad(7.0, 12.0))
    .style(theme::secondary_button(t))
    .into()
}

/// The line below the Test button: the descriptive hint until a probe runs, then
/// its outcome — a green "OK · <model> replied in <n> ms" or a red reason.
fn remote_status(app: &App, t: Tokens) -> Element<'_, Message> {
    match app.remote_test_state() {
        RemoteTestState::Idle => remote_hint(app, t),
        RemoteTestState::Testing => {
            status_line(icons::SPARKLES, t.fg_muted, "Contacting the server…".to_string())
        }
        RemoteTestState::Ok { model, millis } => {
            let detail = match model {
                Some(m) => format!("OK · {m} replied in {millis} ms"),
                None => format!("OK · replied in {millis} ms"),
            };
            status_line(icons::CHECK, t.success, detail)
        }
        RemoteTestState::Failed(message) => {
            status_line(icons::TRIANGLE_ALERT, t.danger, message.to_string())
        }
    }
}

fn status_line(glyph: char, color: iced::Color, message: String) -> Element<'static, Message> {
    row![icon(glyph, 13.0).color(color), text(message).size(12.5).color(color)]
        .spacing(9.0)
        .align_y(Vertical::Center)
        .into()
}

/// Bytes as whole megabytes for the download counter.
fn mb(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1_048_576.0)
}

fn theme_segments(app: &App, t: Tokens) -> Element<'_, Message> {
    let segment = |label: &'static str, pref: ThemePref| {
        let active = app.config.theme == pref;
        button(
            container(text(label).size(12.5).color(if active { t.on_accent } else { t.fg_muted }))
                .center_x(Length::Fill),
        )
        .on_press_maybe((!active).then_some(Message::SetTheme(pref)))
        .width(Length::Fixed(66.0))
        .padding(pad(6.0, 8.0))
        .style(theme::segment_button(t, active))
    };
    container(
        row![
            segment("System", ThemePref::System),
            segment("Dark", ThemePref::Dark),
            segment("Light", ThemePref::Light),
        ]
        .spacing(4.0),
    )
    .padding(4.0)
    .style(theme::tile(t))
    .into()
}

/// A settings text input. `Fill` so the field grows with the window — the row
/// splits the width with the label column instead of pinning the input small.
fn text_field<'a>(
    t: Tokens,
    value: &str,
    placeholder: &str,
    secure: bool,
    on_input: impl Fn(String) -> Message + 'a,
) -> Element<'a, Message> {
    text_input(placeholder, value)
        .on_input(on_input)
        .secure(secure)
        .font(theme::mono())
        .size(12.5)
        .padding(pad(7.0, 11.0))
        .width(Length::Fill)
        .style(theme::param_input(t))
        .into()
}

/// A read-only path with a per-row copy affordance. The tile fills the row and
/// shows the whole path (wrapping only when the window is genuinely narrow);
/// the copy button writes the path and flashes a tick. `index` distinguishes
/// the rows (0 = config, 1 = data).
fn path_control(app: &App, t: Tokens, full: String, index: usize) -> Element<'_, Message> {
    let copied = matches!(app.copied, Some((CopyMark::Storage(j), _)) if j == index);
    let tile = container(text(full).size(12.0).font(theme::mono()).color(t.fg_muted))
        .width(Length::Fill)
        .padding(pad(7.0, 11.0))
        .style(theme::tile(t));
    let copy = button(
        icon(if copied { icons::CHECK } else { icons::COPY }, 13.0)
            .color(if copied { t.success } else { t.fg_muted }),
    )
    .on_press(Message::CopyStoragePath(index))
    .padding(pad(6.0, 7.0))
    .style(theme::icon_button(t));

    row![tile, copy].width(Length::Fill).spacing(6.0).align_y(Vertical::Center).into()
}

fn footer(t: Tokens) -> Element<'static, Message> {
    // The tentacle mark in true Octopus blue — the identity's home base.
    let mark = super::brand_svg(super::brand_mark(), 28.0, t.octo);
    let card = container(
        row![
            mark,
            iced::widget::column![
                text("A tool by").size(11.5).color(t.fg_faint),
                text("Octopus Deploy").size(13.0).font(theme::semibold()).color(t.fg),
            ]
            .spacing(1.0),
        ]
        .spacing(11.0)
        .align_y(Vertical::Center),
    )
    .padding(pad(12.0, 14.0))
    .style(theme::tile(t));

    row![
        card,
        Space::new().width(Length::Fill),
        text(format!("v{}", env!("CARGO_PKG_VERSION")))
            .size(12.0)
            .font(theme::mono())
            .color(t.fg_faint),
    ]
    .align_y(Vertical::Center)
    .into()
}

/// A keycap chip: mono glyph on a raised tile, reading as a physical key.
fn keycap(t: Tokens, label: &str) -> Element<'static, Message> {
    container(text(label.to_string()).size(12.0).font(theme::mono()).color(t.fg))
        .padding(pad(6.0, 11.0))
        .style(theme::tile(t))
        .into()
}

fn setting_row<'a>(
    t: Tokens,
    title: &str,
    subtitle: &str,
    control: Element<'a, Message>,
) -> Element<'a, Message> {
    row![
        iced::widget::column![
            text(title.to_string()).size(13.5).font(theme::semibold()).color(t.fg),
            text(subtitle.to_string()).size(12.5).color(t.fg_muted),
        ]
        .spacing(2.0)
        .width(Length::Fill),
        control,
    ]
    .align_y(Vertical::Center)
    .spacing(20.0)
    .padding(pad(16.0, 0.0))
    .into()
}

fn group<'a>(
    t: Tokens,
    label: &'a str,
    rows: Vec<Element<'a, Message>>,
    extra: Option<Element<'a, Message>>,
) -> Element<'a, Message> {
    let mut inner = Column::new().width(Length::Fill);
    let count = rows.len();
    for (i, r) in rows.into_iter().enumerate() {
        inner = inner.push(r);
        if i + 1 < count {
            inner = inner.push(divider(t));
        }
    }
    if let Some(extra) = extra {
        inner = inner.push(state_block(extra));
    }

    iced::widget::column![
        text(label.to_string()).size(10.5).font(theme::semibold()).color(t.fg_faint),
        container(inner).width(Length::Fill).padding(pad(2.0, 22.0)).style(theme::card(t)),
    ]
    .spacing(10.0)
    .into()
}

/// The rebindable-keys card: one row per action, then a footer noting that the
/// config file (unlike this UI) accepts multiple chords per action.
fn keyboard_group(app: &App, t: Tokens) -> Element<'_, Message> {
    let mut inner = Column::new().width(Length::Fill);
    for (i, action) in Action::ALL.iter().enumerate() {
        if i > 0 {
            inner = inner.push(divider(t));
        }
        inner = inner.push(key_row(app, t, *action));
    }
    inner = inner.push(state_block(
        row![
            icon(icons::SPARKLES, 13.0).color(t.fg_faint),
            text("Edit config.toml to bind multiple chords per action.")
                .size(12.0)
                .color(t.fg_faint),
        ]
        .spacing(9.0)
        .align_y(Vertical::Center)
        .into(),
    ));

    iced::widget::column![
        text("KEYBOARD").size(10.5).font(theme::semibold()).color(t.fg_faint),
        container(inner).width(Length::Fill).padding(pad(2.0, 22.0)).style(theme::card(t)),
    ]
    .spacing(10.0)
    .into()
}

/// One action's row: its label, then the chord control — an accented recording
/// prompt, or a clickable keycap (trailed by a reset control when non-default).
/// A conflict line below names any other action bound to the same chord.
fn key_row(app: &App, t: Tokens, action: Action) -> Element<'static, Message> {
    let control: Element<'static, Message> = if app.recording() == Some(action) {
        container(
            text("Press a chord… · esc cancels").size(12.0).font(theme::medium()).color(t.accent),
        )
        .padding(pad(6.0, 11.0))
        .style(theme::pill(t.accent_soft, t.accent))
        .into()
    } else {
        let chip = button(text(app.hint(action)).size(12.0).font(theme::mono()).color(t.fg))
            .on_press(Message::StartRecording(action))
            .padding(pad(6.0, 11.0))
            .style(theme::hint_button(t));
        if app.key_is_default(action) {
            chip.into()
        } else {
            row![
                chip,
                button(icon(icons::ROTATE_CCW, 13.0).color(t.fg_muted))
                    .on_press(Message::ResetKey(action))
                    .padding(pad(6.0, 7.0))
                    .style(theme::icon_button(t)),
            ]
            .spacing(6.0)
            .align_y(Vertical::Center)
            .into()
        }
    };

    let main = row![
        text(action.label()).size(13.5).font(theme::semibold()).color(t.fg).width(Length::Fill),
        control,
    ]
    .align_y(Vertical::Center)
    .spacing(20.0);

    let mut col = Column::new().spacing(6.0).width(Length::Fill).push(main);
    if let Some((other, this_wins)) = app.key_conflict(action) {
        let who = if this_wins { "this" } else { "that" };
        col = col.push(
            Row::new()
                .spacing(8.0)
                .align_y(Vertical::Center)
                .push(icon(icons::TRIANGLE_ALERT, 12.0).color(t.warning))
                .push(
                    text(format!("Also bound to {} — {who} binding wins", other.label()))
                        .size(12.0)
                        .color(t.fg_muted),
                ),
        );
    }

    container(col).padding(pad(12.0, 0.0)).into()
}

