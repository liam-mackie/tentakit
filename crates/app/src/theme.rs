//! The Tentakit design language, ported from the Claude Design spec.
//!
//! All colour lives here as tokens (dark + light), and every widget style is a
//! factory that captures a `Tokens` value — so the whole UI recolours from one
//! `Mode`. Values match the spec's `--bg-*`, `--fg-*`, `--accent`, etc.

use crate::widget::text_editor;
use iced::font::Weight;
use iced::widget::{button, container, progress_bar, scrollable, text_input};
use iced::{Background, Border, Color, Font, Shadow, Theme, Vector};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Dark,
    Light,
}

impl Mode {
    pub fn iced_theme(self) -> Theme {
        match self {
            Mode::Dark => Theme::Dark,
            Mode::Light => Theme::Light,
        }
    }
}

/// The UI face (Inter) and the code face (JetBrains Mono), registered at boot.
pub const UI: Font = Font::with_name("Inter");
pub const MONO: Font = Font::with_name("JetBrains Mono");

pub fn medium() -> Font {
    Font { weight: Weight::Medium, ..UI }
}
pub fn semibold() -> Font {
    Font { weight: Weight::Semibold, ..UI }
}
pub fn bold() -> Font {
    Font { weight: Weight::Bold, ..UI }
}
pub fn mono() -> Font {
    MONO
}

#[derive(Clone, Copy)]
pub struct Tokens {
    pub bg0: Color,
    pub bg1: Color,
    pub bg2: Color,
    pub bg3: Color,
    pub border: Color,
    pub border_strong: Color,
    pub fg: Color,
    pub fg_muted: Color,
    pub fg_faint: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub accent_soft: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub danger_soft: Color,
    pub octo: Color,
    /// Alternating whole-match highlight washes for marked text, so adjacent
    /// regex matches read as separate runs (regex101's two blues).
    pub match_tints: [Color; 2],
    /// Capture-group highlight washes, cycled by group number.
    pub group_palette: [Color; 4],
}

impl Tokens {
    /// A fully opaque blend: `top` composited over `base` at fraction `amount`.
    /// Floating surfaces that sit over live content (the suggestion chip) tint
    /// with this rather than an alpha wash, so editor text can never bleed
    /// through — the result carries no transparency of its own.
    pub fn mix(self, base: Color, top: Color, amount: f32) -> Color {
        Color {
            r: base.r + (top.r - base.r) * amount,
            g: base.g + (top.g - base.g) * amount,
            b: base.b + (top.b - base.b) * amount,
            a: 1.0,
        }
    }
}

fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb8(r, g, b)
}

fn alpha(color: Color, a: f32) -> Color {
    Color { a, ..color }
}

/// The "Ink" palette (Claude Design, Tentakit Branding — recommended
/// direction): Octopus blue as the accent, with backgrounds shifted a few
/// degrees toward deep-sea ink so the accent reads as a decision rather than a
/// default. `octo` stays the true brand hex, reserved for the logo mark.
pub fn tokens(mode: Mode) -> Tokens {
    match mode {
        Mode::Dark => {
            // Octopus blue, brightened for dark-surface contrast.
            let accent = rgb(0x1e, 0x90, 0xe3);
            Tokens {
                bg0: rgb(0x0b, 0x10, 0x16),
                bg1: rgb(0x0e, 0x14, 0x1b),
                bg2: rgb(0x16, 0x1d, 0x26),
                bg3: rgb(0x1e, 0x27, 0x33),
                border: rgb(0x23, 0x2b, 0x36),
                border_strong: rgb(0x30, 0x3c, 0x4b),
                fg: rgb(0xe8, 0xed, 0xf3),
                fg_muted: rgb(0x9a, 0xa7, 0xb4),
                fg_faint: rgb(0x5c, 0x68, 0x74),
                accent,
                on_accent: Color::WHITE,
                accent_soft: alpha(accent, 0.15),
                success: rgb(0x3c, 0xb3, 0x7e),
                warning: rgb(0xe0, 0xa0, 0x30),
                danger: rgb(0xe5, 0x48, 0x4d),
                danger_soft: alpha(rgb(0xe5, 0x48, 0x4d), 0.16),
                octo: rgb(0x0d, 0x80, 0xd8),
                match_tints: [alpha(accent, 0.20), alpha(accent, 0.38)],
                group_palette: [
                    alpha(rgb(0x3c, 0xb3, 0x7e), 0.38),
                    alpha(rgb(0xe0, 0xa0, 0x30), 0.36),
                    alpha(rgb(0xa8, 0x7c, 0xf0), 0.38),
                    alpha(rgb(0x2e, 0xc4, 0xb6), 0.36),
                ],
            }
        }
        // Light mirrors dark's figure-ground: the editor canvas is the brightest
        // focal surface (bg0 = white) and the chrome bands step down into a
        // cool-tinted grey so they recede, exactly as dark's ink editor sits
        // below lifted bands. The accent is the true Octopus blue — it carries
        // enough contrast on white without brightening.
        Mode::Light => {
            let accent = rgb(0x0d, 0x80, 0xd8);
            Tokens {
                bg0: rgb(0xff, 0xff, 0xff),
                bg1: rgb(0xef, 0xf3, 0xf8),
                bg2: rgb(0xe4, 0xea, 0xf2),
                bg3: rgb(0xd5, 0xde, 0xe9),
                border: rgb(0xdc, 0xe3, 0xec),
                border_strong: rgb(0xc3, 0xce, 0xdb),
                fg: rgb(0x0e, 0x17, 0x20),
                fg_muted: rgb(0x55, 0x63, 0x6f),
                fg_faint: rgb(0x93, 0xa0, 0xad),
                accent,
                on_accent: Color::WHITE,
                accent_soft: alpha(accent, 0.13),
                success: rgb(0x1f, 0x9d, 0x62),
                warning: rgb(0xb7, 0x79, 0x1a),
                danger: rgb(0xd9, 0x3a, 0x3f),
                danger_soft: alpha(rgb(0xd9, 0x3a, 0x3f), 0.14),
                octo: rgb(0x0d, 0x80, 0xd8),
                match_tints: [alpha(accent, 0.15), alpha(accent, 0.30)],
                group_palette: [
                    alpha(rgb(0x1f, 0x9d, 0x62), 0.30),
                    alpha(rgb(0xb7, 0x79, 0x1a), 0.28),
                    alpha(rgb(0x7c, 0x4f, 0xd8), 0.26),
                    alpha(rgb(0x0e, 0x94, 0x88), 0.28),
                ],
            }
        }
    }
}

fn surface(bg: Color, border: Color, radius: f32, fg: Color) -> container::Style {
    container::Style {
        text_color: Some(fg),
        background: Some(Background::Color(bg)),
        border: Border { color: border, width: 1.0, radius: radius.into() },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// A flat panel: window surface, hairline border, lg radius.
pub fn card(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| surface(t.bg1, t.border, 14.0, t.fg)
}

/// An elevated, floating panel (the command bar, tool cards) — with a shadow.
pub fn elevated(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(t.fg),
        background: Some(Background::Color(t.bg1)),
        border: Border { color: t.border_strong, width: 1.0, radius: 16.0.into() },
        shadow: Shadow {
            color: alpha(Color::BLACK, 0.45),
            offset: Vector::new(0.0, 18.0),
            blur_radius: 40.0,
        },
        snap: true,
    }
}

/// A raised input-coloured tile (params chips, brand mark, output block).
pub fn tile(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| surface(t.bg2, t.border, 10.0, t.fg)
}

/// A soft status pill (background + matching text set at the call site).
pub fn pill(bg: Color, fg: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(fg),
        background: Some(Background::Color(bg)),
        border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 99.0.into() },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// A full-width diff-line band: a subtle wash behind an added or removed line
/// (`bg` is `None` for unchanged context), square so consecutive lines read as
/// one block rather than a stack of pills.
pub fn diff_line(bg: Option<Color>, fg: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(fg),
        background: bg.map(Background::Color),
        border: Border::default(),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn tag(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(t.fg_muted),
        background: Some(Background::Color(t.bg2)),
        border: Border { color: t.border, width: 1.0, radius: 6.0.into() },
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn divider(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: None,
        background: Some(Background::Color(t.border)),
        border: Border::default(),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The panel divider mid-drag: the hairline takes the accent so the grab
/// reads as live while the split follows the cursor.
pub fn divider_active(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: None,
        background: Some(Background::Color(t.accent)),
        border: Border::default(),
        shadow: Shadow::default(),
        snap: true,
    }
}

fn lighten(c: Color, amt: f32) -> Color {
    Color {
        r: c.r + (1.0 - c.r) * amt,
        g: c.g + (1.0 - c.g) * amt,
        b: c.b + (1.0 - c.b) * amt,
        a: c.a,
    }
}

/// Primary call to action: accent fill.
pub fn primary_button(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => lighten(t.accent, 0.10),
            button::Status::Pressed => lighten(t.accent, 0.18),
            _ => t.accent,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: t.on_accent,
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 9.0.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Secondary / ghost action: raised tile that lifts on hover.
pub fn secondary_button(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => t.bg3,
            _ => t.bg2,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: t.fg,
            border: Border { color: t.border, width: 1.0, radius: 9.0.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// A result/tool row in the command list. Selected rows glow with soft accent.
pub fn result_button(t: Tokens, selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if selected {
            t.accent_soft
        } else if matches!(status, button::Status::Hovered | button::Status::Pressed) {
            t.bg2
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: t.fg,
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 11.0.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// A segmented-control segment (theme toggle, provider switch).
pub fn segment_button(t: Tokens, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let bg = if active {
            t.accent
        } else if hover {
            t.bg3
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active { t.on_accent } else { t.fg_muted },
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 7.0.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

fn focus_border(t: Tokens, status_focused: bool) -> Border {
    Border {
        color: if status_focused { t.accent } else { t.border },
        width: 1.0,
        radius: 10.0.into(),
    }
}

pub fn search_input(t: Tokens) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let focused = matches!(status, text_input::Status::Focused { .. });
        text_input::Style {
            background: Background::Color(t.bg2),
            border: focus_border(t, focused),
            icon: t.fg_faint,
            placeholder: t.fg_faint,
            value: t.fg,
            selection: t.accent_soft,
        }
    }
}

/// The editor that fills the window body: borderless, sitting on the desk
/// colour, with a raised gutter and a current-line band that only glows while
/// focused (and which the widget itself hides whenever a selection is active).
pub fn editor(t: Tokens) -> impl Fn(&Theme, text_editor::Status) -> text_editor::Style {
    move |_, status| {
        let focused = matches!(status, text_editor::Status::Focused { .. });
        text_editor::Style {
            background: Background::Color(t.bg0),
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 0.0.into() },
            placeholder: t.fg_faint,
            value: t.fg,
            selection: t.accent_soft,
            gutter_background: Some(Background::Color(t.bg0)),
            gutter_text: t.fg_faint,
            gutter_text_current: t.fg_muted,
            current_line: focused.then_some(t.bg1),
        }
    }
}

/// A small text input for editable tool parameters.
pub fn param_input(t: Tokens) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let focused = matches!(status, text_input::Status::Focused { .. });
        text_input::Style {
            background: Background::Color(t.bg2),
            border: Border {
                color: if focused { t.accent } else { t.border },
                width: 1.0,
                radius: 8.0.into(),
            },
            icon: t.fg_faint,
            placeholder: t.fg_faint,
            value: t.fg,
            selection: t.accent_soft,
        }
    }
}

/// The top tab strip and the bottom status bar: a raised band on the desk.
/// The `radius` rounds only the window-edge corners so a transparent, rounded
/// root isn't overpainted square by the band.
pub fn band(t: Tokens, radius: iced::border::Radius) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(t.fg),
        background: Some(Background::Color(t.bg1)),
        border: Border { color: Color::TRANSPARENT, width: 0.0, radius },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The error banner in the output panel: a soft danger surface with a matching
/// hairline so a failed run reads as designed, not raw.
pub fn danger_banner(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(t.fg),
        background: Some(Background::Color(t.danger_soft)),
        border: Border { color: alpha(t.danger, 0.35), width: 1.0, radius: 12.0.into() },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The output panel body: sits on the desk with a hairline top border drawn as
/// a divider in the layout, so this is just the fill.
pub fn output_panel(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(t.fg),
        background: Some(Background::Color(t.bg1)),
        border: Border::default(),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// A quiet scrollbar: no rail fill, a rounded thumb in the border tone that
/// warms toward the foreground while hovered or dragged. Content reserves its
/// own right gutter, so the thumb never sits under text.
pub fn scroll(t: Tokens) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    move |_, status| {
        let thumb = match status {
            scrollable::Status::Hovered { is_vertical_scrollbar_hovered: true, .. }
            | scrollable::Status::Dragged { is_vertical_scrollbar_dragged: true, .. } => t.fg_faint,
            _ => t.border_strong,
        };
        let rail = scrollable::Rail {
            background: None,
            border: Border::default(),
            scroller: scrollable::Scroller {
                background: Background::Color(thumb),
                border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 99.0.into() },
            },
        };
        scrollable::Style {
            container: container::Style::default(),
            vertical_rail: rail,
            horizontal_rail: rail,
            gap: None,
            auto_scroll: scrollable::AutoScroll {
                background: Background::Color(t.bg2),
                border: Border { color: t.border, width: 1.0, radius: 99.0.into() },
                shadow: Shadow::default(),
                icon: t.fg_muted,
            },
        }
    }
}

/// The model-download progress bar: a quiet track with an accent fill, both
/// fully rounded so it reads as a pill.
pub fn progress(t: Tokens) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_| progress_bar::Style {
        background: Background::Color(t.bg3),
        bar: Background::Color(t.accent),
        border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 99.0.into() },
    }
}

/// The caret action popup: the palette's little sibling — same lifted surface
/// and shadow, a touch tighter (radius 12) so it reads as inline, not modal.
pub fn popup(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(t.fg),
        background: Some(Background::Color(t.bg1)),
        border: Border { color: t.border_strong, width: 1.0, radius: 12.0.into() },
        shadow: Shadow {
            color: alpha(Color::BLACK, 0.40),
            offset: Vector::new(0.0, 12.0),
            blur_radius: 32.0,
        },
        snap: true,
    }
}

/// A candidate row in the action popup. The selected row glows with soft accent;
/// others lift only on hover, like the palette's result rows.
pub fn popup_row(t: Tokens, selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if selected {
            t.accent_soft
        } else if matches!(status, button::Status::Hovered | button::Status::Pressed) {
            t.bg2
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: t.fg,
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 8.0.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// The dimming backdrop behind the command palette.
pub fn scrim(mode: Mode) -> impl Fn(&Theme) -> container::Style {
    let a = match mode {
        Mode::Dark => 0.55,
        Mode::Light => 0.32,
    };
    move |_| container::Style {
        text_color: None,
        background: Some(Background::Color(alpha(Color::BLACK, a))),
        border: Border::default(),
        shadow: Shadow::default(),
        snap: false,
    }
}

/// A tab in the top strip. The active tab wears the desk colour so it reads as
/// continuous with the editor below it.
pub fn tab(t: Tokens, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if active {
            t.bg0
        } else if matches!(status, button::Status::Hovered | button::Status::Pressed) {
            t.bg2
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active { t.fg } else { t.fg_muted },
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 8.0.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// A bare glyph button (tab close, new tab, gear) that lifts on hover.
pub fn icon_button(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if hover { t.bg2 } else { Color::TRANSPARENT })),
            text_color: if hover { t.fg } else { t.fg_muted },
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 8.0.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// A small raised pill button (the ⌘K palette hint) that reads as tappable.
pub fn hint_button(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if hover { t.bg3 } else { t.bg2 })),
            text_color: t.fg_muted,
            border: Border { color: t.border, width: 1.0, radius: 8.0.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// A status-bar cell (syntax label, theme toggle): quiet until hovered.
pub fn status_button(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if hover { t.bg2 } else { Color::TRANSPARENT })),
            text_color: t.fg_muted,
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: 6.0.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// The primary detection chip: an accent-tinted tile that floats over the
/// editor. Its fill is an OPAQUE mix of the raised band and the accent (never an
/// alpha wash) so underlying text can't bleed through, lifted off the page by a
/// soft shadow and defined by a hairline accent border.
pub fn chip_primary(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(t.mix(t.bg1, t.accent, if hover { 0.30 } else { 0.20 }))),
            text_color: t.accent,
            border: Border { color: t.mix(t.bg1, t.accent, 0.55), width: 1.0, radius: 8.0.into() },
            shadow: Shadow {
                color: alpha(Color::BLACK, 0.30),
                offset: Vector::new(0.0, 6.0),
                blur_radius: 16.0,
            },
            snap: true,
        }
    }
}

/// A boolean parameter rendered as a toggle chip.
pub fn toggle_chip(t: Tokens, on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let bg = match (on, hover) {
            (true, true) => lighten(t.accent, 0.10),
            (true, false) => t.accent,
            (false, true) => t.bg3,
            (false, false) => t.bg2,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if on { t.on_accent } else { t.fg_muted },
            border: Border {
                color: if on { Color::TRANSPARENT } else { t.border },
                width: 1.0,
                radius: 8.0.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}
