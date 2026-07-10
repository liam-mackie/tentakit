//! Lucide glyphs, addressed by codepoint.
//!
//! The private-use codepoints come from `assets/fonts/lucide-info.json` (the
//! `unicode` field per icon name). `icon()` renders one in the Lucide face; the
//! caller sets colour so a glyph inherits its row's tint.

// A small glyph palette; not every icon is wired into a view yet.
#![allow(dead_code)]

use iced::Font;
use iced::widget::{Text, text};

/// The Lucide icon face, registered at boot from `Lucide.ttf`.
pub const LUCIDE: Font = Font::with_name("lucide");

pub const PLUS: char = '\u{e13d}';
pub const X: char = '\u{e1b2}';
pub const SETTINGS: char = '\u{e154}';
pub const COMMAND: char = '\u{e09a}';
pub const SEARCH: char = '\u{e151}';
pub const COPY: char = '\u{e09e}';
pub const CHECK: char = '\u{e06c}';
pub const SPARKLES: char = '\u{e412}';
pub const CHEVRON_RIGHT: char = '\u{e06f}';
pub const CHEVRON_LEFT: char = '\u{e06e}';
pub const SUN: char = '\u{e178}';
pub const MOON: char = '\u{e11e}';
pub const MONITOR: char = '\u{e11d}';
pub const RETURN: char = '\u{e0a1}'; // corner-down-left
pub const ROTATE_CCW: char = '\u{e148}'; // reset a rebinding to its default
pub const FILE_TEXT: char = '\u{e0cc}';
pub const FILE_PLUS: char = '\u{e0c9}';
pub const EXTERNAL: char = '\u{e0b9}'; // external-link
pub const DOWNLOAD: char = '\u{e0b2}';
pub const TRASH: char = '\u{e18e}'; // trash-2
pub const HARD_DRIVE: char = '\u{e0ed}';
pub const CPU: char = '\u{e0a9}';
pub const CIRCLE: char = '\u{e076}'; // unselected ask-model radio
pub const CIRCLE_DOT: char = '\u{e345}'; // selected ask-model radio
pub const ZAP: char = '\u{e1b4}';
pub const TERMINAL: char = '\u{e181}';

// Per-category palette glyphs.
pub const ARROW_LEFT_RIGHT: char = '\u{e24a}'; // Encode / Decode
pub const BRACES: char = '\u{e36a}'; // Format / Validate
pub const DICES: char = '\u{e2c5}'; // Generate
pub const SHIELD: char = '\u{e158}'; // Crypto / Certs
pub const TYPE: char = '\u{e198}'; // Text / Data
pub const BOT: char = '\u{e1bb}'; // AI

// Status / feedback glyphs.
pub const TRIANGLE_ALERT: char = '\u{e193}';

/// A Lucide glyph as text. Colour and further sizing are the caller's.
pub fn icon(glyph: char, size: f32) -> Text<'static> {
    text(glyph.to_string()).font(LUCIDE).size(size)
}
