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
    Column, Space, button, container, progress_bar, row, scrollable, text, text_input,
};
use iced::{Element, Length};

use crate::app::{App, CopyMark, Message, pad};
use crate::config::{AiProvider, ThemePref};
use crate::icons::{self, icon};
use crate::theme::{self, Tokens};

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

    let hotkey_note = if app.hotkey_active() {
        "Active — summon Tentakit from anywhere"
    } else {
        "Unavailable — is another app using it?"
    };
    let general = group(
        t,
        "GENERAL",
        vec![setting_row(t, "Global hotkey", hotkey_note, keycap(t, "⌥ Space"))],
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

    let content = iced::widget::column![header, appearance, general, ai_group(app, t), storage, footer(t)]
        .spacing(24.0)
        .width(Length::Fill);

    scrollable(container(content).padding(pad(28.0, 40.0)).width(Length::Fill))
        .style(theme::scroll(t))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

// --- AI provider group --------------------------------------------------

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
        AiProvider::Remote => {
            inner = inner.push(divider(t));
            inner = inner.push(setting_row(
                t,
                "Endpoint",
                "Base URL up to /v1",
                text_field(t, app.remote_endpoint(), "http://localhost:11434/v1", false, Message::SetRemoteEndpoint),
            ));
            inner = inner.push(divider(t));
            inner = inner.push(setting_row(
                t,
                "Model",
                "The model name the server expects",
                text_field(t, app.remote_model(), "e.g. llama3.2", false, Message::SetRemoteModel),
            ));
            inner = inner.push(divider(t));
            inner = inner.push(setting_row(
                t,
                "API key",
                "Optional — sent as a bearer token",
                text_field(t, app.remote_api_key(), "Optional", true, Message::SetRemoteApiKey),
            ));
            inner = inner.push(state_block(remote_hint(t)));
        }
    }

    iced::widget::column![
        text("AI").size(10.5).font(theme::semibold()).color(t.fg_faint),
        container(inner).width(Length::Fill).padding(pad(2.0, 22.0)).style(theme::card(t)),
    ]
    .spacing(10.0)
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
            segment("Remote", AiProvider::Remote),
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

/// The built-in model's lifecycle: not downloaded → downloading → ready.
fn builtin_block(app: &App, t: Tokens) -> Element<'_, Message> {
    if let Some((received, total)) = app.download_progress() {
        downloading(t, received, total)
    } else if app.model_ready() {
        model_ready(app, t)
    } else {
        not_downloaded(app, t)
    }
}

fn not_downloaded(app: &App, t: Tokens) -> Element<'_, Message> {
    let line = row![
        icon(icons::CPU, 14.0).color(t.fg_muted),
        text("~470 MB download · runs fully offline").size(12.5).color(t.fg_muted),
        Space::new().width(Length::Fill),
        button(
            row![
                icon(icons::DOWNLOAD, 13.0).color(t.on_accent),
                text("Download").size(12.5).font(theme::semibold()).color(t.on_accent),
            ]
            .spacing(7.0)
            .align_y(Vertical::Center),
        )
        .on_press(Message::DownloadModel)
        .padding(pad(7.0, 12.0))
        .style(theme::primary_button(t)),
    ]
    .spacing(9.0)
    .align_y(Vertical::Center);

    let mut col = Column::new().spacing(10.0).width(Length::Fill).push(line);
    if let Some(err) = app.download_error() {
        col = col.push(
            row![
                icon(icons::TRIANGLE_ALERT, 13.0).color(t.danger),
                text(format!("Download failed: {err}")).size(12.0).color(t.danger),
            ]
            .spacing(8.0)
            .align_y(Vertical::Center),
        );
    }
    col.into()
}

fn downloading(t: Tokens, received: u64, total: Option<u64>) -> Element<'static, Message> {
    let fraction = total.map(|tot| received as f32 / tot.max(1) as f32).unwrap_or(0.0);
    let counts = match total {
        Some(tot) => format!("{} / {}", mb(received), mb(tot)),
        None => mb(received),
    };

    let head = row![
        text("Downloading model…").size(12.5).color(t.fg),
        Space::new().width(Length::Fill),
        text(counts).size(12.0).font(theme::mono()).color(t.fg_muted),
        button(text("Cancel").size(12.0).color(t.fg_muted))
            .on_press(Message::CancelDownload)
            .padding(pad(6.0, 11.0))
            .style(theme::secondary_button(t)),
    ]
    .spacing(10.0)
    .align_y(Vertical::Center);

    let bar = progress_bar(0.0..=1.0, fraction.clamp(0.0, 1.0))
        .length(Length::Fill)
        .girth(Length::Fixed(6.0))
        .style(theme::progress(t));

    iced::widget::column![head, bar].spacing(11.0).width(Length::Fill).into()
}

fn model_ready(app: &App, t: Tokens) -> Element<'_, Message> {
    let head = row![
        icon(icons::HARD_DRIVE, 14.0).color(t.success),
        text("Model ready · Qwen2.5 0.5B").size(12.5).font(theme::semibold()).color(t.success),
        Space::new().width(Length::Fill),
        button(
            row![
                icon(icons::TRASH, 13.0).color(t.danger),
                text("Remove").size(12.5).color(t.danger),
            ]
            .spacing(7.0)
            .align_y(Vertical::Center),
        )
        .on_press(Message::RemoveModel)
        .padding(pad(7.0, 12.0))
        .style(theme::secondary_button(t)),
    ]
    .spacing(9.0)
    .align_y(Vertical::Center);

    iced::widget::column![head, path_control(app, t, app.model_path_display(), 2)]
        .spacing(11.0)
        .width(Length::Fill)
        .into()
}

fn remote_hint(t: Tokens) -> Element<'static, Message> {
    row![
        icon(icons::SPARKLES, 13.0).color(t.fg_faint),
        text("Any OpenAI-compatible server — oMLX, LM Studio, Ollama (/v1).")
            .size(12.0)
            .color(t.fg_faint),
    ]
    .spacing(9.0)
    .align_y(Vertical::Center)
    .into()
}

/// Bytes as whole megabytes for the download counter.
fn mb(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1_048_576.0)
}

// --- shared row controls ------------------------------------------------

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
        .width(Length::Fixed(280.0))
        .style(theme::param_input(t))
        .into()
}

/// A read-only path with a per-row copy affordance. The tile middle-truncates
/// for layout; the copy button writes the full, untruncated path and flashes a
/// tick. `index` distinguishes the rows (0 = config, 1 = data, 2 = model).
fn path_control(app: &App, t: Tokens, full: String, index: usize) -> Element<'_, Message> {
    let copied = matches!(app.copied, Some((CopyMark::Storage(j), _)) if j == index);
    let tile =
        container(text(truncate_middle(&full, 40)).size(12.0).font(theme::mono()).color(t.fg_muted))
            .padding(pad(7.0, 11.0))
            .style(theme::tile(t));
    let copy = button(
        icon(if copied { icons::CHECK } else { icons::COPY }, 13.0)
            .color(if copied { t.success } else { t.fg_muted }),
    )
    .on_press(Message::CopyStoragePath(index))
    .padding(pad(6.0, 7.0))
    .style(theme::icon_button(t));

    row![tile, copy].spacing(6.0).align_y(Vertical::Center).into()
}

fn footer(t: Tokens) -> Element<'static, Message> {
    let mark = container(Space::new())
        .width(Length::Fixed(24.0))
        .height(Length::Fixed(24.0))
        .style(theme::block(t.octo, 6.0));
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

/// Elides the middle of an overlong string, keeping both ends legible.
fn truncate_middle(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(1);
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let front: String = s.chars().take(head).collect();
    let back: String = s.chars().skip(count - tail).collect();
    format!("{front}…{back}")
}

fn setting_row<'a>(
    t: Tokens,
    title: &'a str,
    subtitle: &'a str,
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

fn divider(t: Tokens) -> Element<'static, Message> {
    container(Space::new())
        .width(Length::Fill)
        .height(Length::Fixed(1.0))
        .style(theme::divider(t))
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

#[cfg(test)]
mod tests {
    use super::truncate_middle;

    #[test]
    fn short_strings_pass_through() {
        assert_eq!(truncate_middle("/etc/tentakit", 44), "/etc/tentakit");
    }

    #[test]
    fn long_paths_elide_the_middle() {
        let long = "/Users/somebody/Library/Application Support/com.octopus.tentakit/config.toml";
        let out = truncate_middle(long, 44);
        assert_eq!(out.chars().count(), 44);
        assert!(out.contains('…'));
        assert!(out.starts_with("/Users/somebody"));
        assert!(out.ends_with("config.toml"));
    }

    #[test]
    fn splits_on_char_boundaries() {
        // Multi-byte characters must never split mid-codepoint.
        let s = "日本語のとても長いパスをここに置いておくと省略される必要があります";
        let out = truncate_middle(s, 10);
        assert_eq!(out.chars().count(), 10);
    }
}
