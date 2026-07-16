//! Configurable keybindings: a chord model, a string parser/formatter, the
//! rebindable [`Action`] set, and the [`Keymap`] that resolves config over
//! defaults.
//!
//! One default set stays portable across platforms because the `cmd` token is
//! THE PLATFORM PRIMARY — ⌘ on macOS, Ctrl on Windows/Linux. `ctrl` is literal
//! Control everywhere and `super`/`win` is the logo key. Hints are rendered from
//! one formatter ([`format`]) so every surface names the keys the running OS
//! actually uses.

use std::collections::BTreeMap;

use iced::keyboard::{Key, Modifiers, key::Named};
use serde::{Deserialize, Serialize};

/// The abstract modifier set of a chord. `cmd` is the platform primary; `ctrl`
/// is literal Control; `super_key` is the logo/Windows key. Storing them
/// abstractly (rather than as concrete platform bits) is what keeps a single
/// default set portable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Mods {
    pub cmd: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
}

impl Mods {
    /// The concrete iced modifier bits this abstract set requires on the running
    /// platform. Duplicate physical keys (e.g. `cmd`/`super` on macOS, or
    /// `cmd`/`ctrl` off macOS) merge into one bit, so an exact-equality match
    /// against a masked event still holds.
    fn required(self) -> Modifiers {
        let mut m = Modifiers::empty();
        if self.shift {
            m |= Modifiers::SHIFT;
        }
        if self.alt {
            m |= Modifiers::ALT;
        }
        if self.ctrl {
            m |= Modifiers::CTRL;
        }
        if self.cmd {
            m |= Modifiers::COMMAND;
        }
        if self.super_key {
            m |= Modifiers::LOGO;
        }
        m
    }
}

/// The key part of a chord. Symbol and alphanumeric keys fold into `Char` (an
/// ASCII-lowercased character); the rest are named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char),
    Enter,
    Space,
    Tab,
    /// A function key, `F1`..`F12`.
    F(u8),
}

impl KeyCode {
    /// Whether an iced base key (the unmodified logical key) is this code.
    fn matches(self, key: &Key) -> bool {
        match (self, key) {
            (KeyCode::Char(c), Key::Character(s)) => {
                s.chars().next().map(|k| k.to_ascii_lowercase()) == Some(c)
            }
            (KeyCode::Enter, Key::Named(Named::Enter)) => true,
            (KeyCode::Space, Key::Named(Named::Space)) => true,
            (KeyCode::Tab, Key::Named(Named::Tab)) => true,
            (KeyCode::F(n), Key::Named(named)) => named_fkey(*named) == Some(n),
            _ => false,
        }
    }

    /// The canonical config token: a bare char, or a lowercase name.
    fn canonical(self) -> String {
        match self {
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "enter".to_string(),
            KeyCode::Space => "space".to_string(),
            KeyCode::Tab => "tab".to_string(),
            KeyCode::F(n) => format!("f{n}"),
        }
    }

    /// The display label, styled for the platform: mac glyphs (`⏎`, `⇥`) or
    /// spelled-out names, with alphanumerics/symbols upper-cased.
    fn label(self, mac: bool) -> String {
        match self {
            KeyCode::Char(c) => c.to_ascii_uppercase().to_string(),
            KeyCode::Enter => if mac { "⏎" } else { "Enter" }.to_string(),
            KeyCode::Space => "Space".to_string(),
            KeyCode::Tab => if mac { "⇥" } else { "Tab" }.to_string(),
            KeyCode::F(n) => format!("F{n}"),
        }
    }

    fn from_key(key: &Key) -> Option<KeyCode> {
        match key {
            Key::Character(s) => {
                let c = s.chars().next()?;
                (!c.is_control() && !c.is_whitespace()).then_some(KeyCode::Char(c.to_ascii_lowercase()))
            }
            Key::Named(Named::Enter) => Some(KeyCode::Enter),
            Key::Named(Named::Space) => Some(KeyCode::Space),
            Key::Named(Named::Tab) => Some(KeyCode::Tab),
            Key::Named(named) => named_fkey(*named).map(KeyCode::F),
            _ => None,
        }
    }

    /// The `global-hotkey` code, for global registration. `None` for a key that
    /// crate can't express (there is none in our set, but the map is explicit).
    fn to_global(self) -> Option<global_hotkey::hotkey::Code> {
        use global_hotkey::hotkey::Code;
        let code = match self {
            KeyCode::Enter => Code::Enter,
            KeyCode::Space => Code::Space,
            KeyCode::Tab => Code::Tab,
            KeyCode::F(n) => return fkey_code(n),
            KeyCode::Char(c) => match c {
                'a'..='z' => code_from_str(&format!("Key{}", c.to_ascii_uppercase()))?,
                '0'..='9' => code_from_str(&format!("Digit{c}"))?,
                ',' => Code::Comma,
                '.' => Code::Period,
                '/' => Code::Slash,
                '\\' => Code::Backslash,
                '[' => Code::BracketLeft,
                ']' => Code::BracketRight,
                '-' => Code::Minus,
                '=' => Code::Equal,
                _ => return None,
            },
        };
        Some(code)
    }
}

fn code_from_str(s: &str) -> Option<global_hotkey::hotkey::Code> {
    s.parse().ok()
}

fn fkey_code(n: u8) -> Option<global_hotkey::hotkey::Code> {
    (1..=12).contains(&n).then(|| format!("F{n}")).and_then(|s| code_from_str(&s))
}

fn named_fkey(named: Named) -> Option<u8> {
    Some(match named {
        Named::F1 => 1,
        Named::F2 => 2,
        Named::F3 => 3,
        Named::F4 => 4,
        Named::F5 => 5,
        Named::F6 => 6,
        Named::F7 => 7,
        Named::F8 => 8,
        Named::F9 => 9,
        Named::F10 => 10,
        Named::F11 => 11,
        Named::F12 => 12,
        _ => return None,
    })
}

/// A parsed key chord: a modifier set and one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Chord {
    pub mods: Mods,
    pub key: KeyCode,
}

/// A recoverable chord-parse failure: the offending entry is ignored and the
/// default kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChordError(pub String);

impl std::fmt::Display for ChordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Chord {
    /// Parse a chord from a string like `cmd+k`, `ctrl+alt+space`, `cmd+shift+]`.
    /// Case-insensitive and whitespace-tolerant; the last `+`-token is the key,
    /// the rest are modifiers.
    pub fn parse(s: &str) -> Result<Chord, ChordError> {
        let tokens: Vec<&str> = s.split('+').map(str::trim).filter(|t| !t.is_empty()).collect();
        let Some((last, mods_toks)) = tokens.split_last() else {
            return Err(ChordError(format!("empty chord '{s}'")));
        };
        let mut mods = Mods::default();
        for tok in mods_toks {
            if !parse_modifier(&tok.to_lowercase(), &mut mods) {
                return Err(ChordError(format!("unknown modifier '{tok}' in '{s}'")));
            }
        }
        let key = parse_key(&last.to_lowercase())
            .ok_or_else(|| ChordError(format!("unknown key '{last}' in '{s}'")))?;
        Ok(Chord { mods, key })
    }

    /// The canonical string this chord serialises back to.
    pub fn canonical(self) -> String {
        let mut s = String::new();
        for (present, tok) in [
            (self.mods.cmd, "cmd+"),
            (self.mods.ctrl, "ctrl+"),
            (self.mods.alt, "alt+"),
            (self.mods.shift, "shift+"),
            (self.mods.super_key, "super+"),
        ] {
            if present {
                s.push_str(tok);
            }
        }
        s.push_str(&self.key.canonical());
        s
    }

    /// Whether an iced key event is exactly this chord. Modifier equality is
    /// exact over the four bits iced tracks, so `cmd+k` never fires on `cmd+⇧+k`.
    pub fn matches(self, key: &Key, mods: Modifiers) -> bool {
        self.key.matches(key) && mask(mods) == self.mods.required()
    }

    /// Build a chord from a captured key event (for the settings recorder), or
    /// `None` for a bare modifier / unsupported key. The primary modifier is read
    /// as `cmd` so a recording made on any OS stays portable.
    pub fn from_event(key: &Key, mods: Modifiers) -> Option<Chord> {
        let key = KeyCode::from_key(key)?;
        // The primary modifier reads as `cmd` on either platform, so a recording
        // made here stays portable; the logo key off macOS is a literal `super`.
        #[cfg(target_os = "macos")]
        let (cmd, ctrl, super_key) = (mods.logo(), mods.control(), false);
        #[cfg(not(target_os = "macos"))]
        let (cmd, ctrl, super_key) = (mods.control(), false, mods.logo());
        Some(Chord {
            mods: Mods { cmd, ctrl, alt: mods.alt(), shift: mods.shift(), super_key },
            key,
        })
    }

    /// The `global-hotkey` modifiers + code for global registration, or `None`
    /// when the key can't be expressed there.
    pub fn to_global(self) -> Option<(Option<global_hotkey::hotkey::Modifiers>, global_hotkey::hotkey::Code)> {
        use global_hotkey::hotkey::Modifiers as G;
        let mut m = G::empty();
        if self.mods.shift {
            m |= G::SHIFT;
        }
        if self.mods.alt {
            m |= G::ALT;
        }
        if self.mods.ctrl {
            m |= G::CONTROL;
        }
        if self.mods.cmd {
            #[cfg(target_os = "macos")]
            {
                m |= G::SUPER;
            }
            #[cfg(not(target_os = "macos"))]
            {
                m |= G::CONTROL;
            }
        }
        if self.mods.super_key {
            m |= G::SUPER;
        }
        let code = self.key.to_global()?;
        Some(((!m.is_empty()).then_some(m), code))
    }
}

/// Mask an event's modifiers to the four bits chords model, so an exact match
/// isn't defeated by a stray bit iced may set.
fn mask(m: Modifiers) -> Modifiers {
    m & (Modifiers::SHIFT | Modifiers::ALT | Modifiers::CTRL | Modifiers::LOGO)
}

fn parse_modifier(tok: &str, mods: &mut Mods) -> bool {
    match tok {
        "cmd" | "command" | "meta" | "⌘" => mods.cmd = true,
        "ctrl" | "control" | "⌃" => mods.ctrl = true,
        "alt" | "option" | "opt" | "⌥" => mods.alt = true,
        "shift" | "⇧" => mods.shift = true,
        "super" | "win" | "windows" | "logo" => mods.super_key = true,
        _ => return false,
    }
    true
}

fn parse_key(tok: &str) -> Option<KeyCode> {
    match tok {
        "enter" | "return" => return Some(KeyCode::Enter),
        "space" => return Some(KeyCode::Space),
        "tab" => return Some(KeyCode::Tab),
        "comma" => return Some(KeyCode::Char(',')),
        "period" | "dot" => return Some(KeyCode::Char('.')),
        "slash" => return Some(KeyCode::Char('/')),
        "backslash" => return Some(KeyCode::Char('\\')),
        "bracketleft" => return Some(KeyCode::Char('[')),
        "bracketright" => return Some(KeyCode::Char(']')),
        "minus" => return Some(KeyCode::Char('-')),
        "equals" | "equal" => return Some(KeyCode::Char('=')),
        _ => {}
    }
    if let Some(n) = tok.strip_prefix('f').and_then(|d| d.parse::<u8>().ok())
        && (1..=12).contains(&n)
    {
        return Some(KeyCode::F(n));
    }
    let mut chars = tok.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if c.is_ascii_alphanumeric() {
        Some(KeyCode::Char(c.to_ascii_lowercase()))
    } else if matches!(c, ',' | '.' | '/' | '\\' | '[' | ']' | '-' | '=') {
        Some(KeyCode::Char(c))
    } else {
        None
    }
}

/// Render a chord as a hint for the running OS: mac glyph style (`⌘K`,
/// `⌃⌥Space`, `⌘⇧C`) or spelled-out text (`Ctrl+K`, `Ctrl+Alt+Space`).
pub fn format(chord: Chord) -> String {
    format_for(chord, cfg!(target_os = "macos"))
}

/// The platform-independent core of [`format`], split out so both branches are
/// unit-testable regardless of the host OS.
fn format_for(chord: Chord, mac: bool) -> String {
    let m = chord.mods;
    if mac {
        let mut s = String::new();
        if m.cmd || m.super_key {
            s.push('⌘');
        }
        if m.ctrl {
            s.push('⌃');
        }
        if m.alt {
            s.push('⌥');
        }
        if m.shift {
            s.push('⇧');
        }
        s.push_str(&chord.key.label(true));
        s
    } else {
        let mut parts: Vec<&str> = Vec::new();
        if m.cmd || m.ctrl {
            parts.push("Ctrl");
        }
        if m.alt {
            parts.push("Alt");
        }
        if m.shift {
            parts.push("Shift");
        }
        if m.super_key {
            parts.push("Super");
        }
        let key = chord.key.label(false);
        parts.push(&key);
        parts.join("+")
    }
}

/// A rebindable action. The variant order is the stable resolution order:
/// when one chord is bound to two actions, the earlier variant wins at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Palette,
    Primary,
    Chip1,
    Chip2,
    Chip3,
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    CopyOutput,
    Find,
    Settings,
    Save,
    SaveAs,
    Undo,
    Redo,
    Summon,
}

impl Action {
    /// Every action, in the stable resolution order (also the settings row order).
    pub const ALL: [Action; 17] = [
        Action::Palette,
        Action::Primary,
        Action::Chip1,
        Action::Chip2,
        Action::Chip3,
        Action::NewTab,
        Action::CloseTab,
        Action::NextTab,
        Action::PrevTab,
        Action::CopyOutput,
        Action::Find,
        Action::Settings,
        Action::Save,
        Action::SaveAs,
        Action::Undo,
        Action::Redo,
        Action::Summon,
    ];

    /// The TOML key under `[keys]` this action reads and writes.
    pub fn config_key(self) -> &'static str {
        match self {
            Action::Palette => "palette",
            Action::Primary => "primary",
            Action::Chip1 => "chip1",
            Action::Chip2 => "chip2",
            Action::Chip3 => "chip3",
            Action::NewTab => "new_tab",
            Action::CloseTab => "close_tab",
            Action::NextTab => "next_tab",
            Action::PrevTab => "prev_tab",
            Action::CopyOutput => "copy_output",
            Action::Find => "find",
            Action::Settings => "settings",
            Action::Save => "save",
            Action::SaveAs => "save_as",
            Action::Undo => "undo",
            Action::Redo => "redo",
            Action::Summon => "summon",
        }
    }

    /// Resolve an action from its TOML config key, for the capture harness.
    pub fn from_config_key(key: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.config_key() == key)
    }

    /// The friendly label shown in the settings Keyboard group.
    pub fn label(self) -> &'static str {
        match self {
            Action::Palette => "Command palette",
            Action::Primary => "Run suggestion",
            Action::Chip1 => "Suggestion 1",
            Action::Chip2 => "Suggestion 2",
            Action::Chip3 => "Suggestion 3",
            Action::NewTab => "New tab",
            Action::CloseTab => "Close tab",
            Action::NextTab => "Next tab",
            Action::PrevTab => "Previous tab",
            Action::CopyOutput => "Copy output",
            Action::Find => "Find (regex tester)",
            Action::Settings => "Open settings",
            Action::Save => "Save",
            Action::SaveAs => "Save as",
            Action::Undo => "Undo",
            Action::Redo => "Redo",
            Action::Summon => "Summon window (global)",
        }
    }

    /// The default chords for this action — exactly today's chords. Some carry
    /// more than one (tab cycling has both `ctrl+tab` and `cmd+shift+]`); Summon
    /// is per-OS (`alt+space`, but `ctrl+alt+space` on Windows where Alt+Space is
    /// the system menu).
    pub fn defaults(self) -> Vec<Chord> {
        let specs: &[&str] = match self {
            Action::Palette => &["cmd+k"],
            Action::Primary => &["cmd+enter"],
            Action::Chip1 => &["cmd+1"],
            Action::Chip2 => &["cmd+2"],
            Action::Chip3 => &["cmd+3"],
            Action::NewTab => &["cmd+t"],
            Action::CloseTab => &["cmd+w"],
            Action::NextTab => &["ctrl+tab", "cmd+shift+]"],
            Action::PrevTab => &["ctrl+shift+tab", "cmd+shift+["],
            Action::CopyOutput => &["cmd+shift+c"],
            Action::Find => &["cmd+f"],
            Action::Settings => &["cmd+,"],
            Action::Save => &["cmd+s"],
            Action::SaveAs => &["cmd+shift+s"],
            Action::Undo => &["cmd+z"],
            Action::Redo => &["cmd+shift+z"],
            Action::Summon => {
                if cfg!(target_os = "windows") {
                    &["ctrl+alt+space"]
                } else {
                    &["alt+space"]
                }
            }
        };
        specs.iter().map(|s| Chord::parse(s).expect("built-in default chord parses")).collect()
    }
}

/// A `ChordSpec` is one chord string, or an array of them — the config accepts
/// either shape so a user can bind several chords to one action by hand.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChordSpec {
    One(String),
    Many(Vec<String>),
}

impl ChordSpec {
    fn strings(&self) -> Vec<&str> {
        match self {
            ChordSpec::One(s) => vec![s.as_str()],
            ChordSpec::Many(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

/// The `[keys]` table: a map of action config-keys to specs. Flattened so
/// unknown keys load harmlessly and only set actions are written back.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KeysConfig {
    #[serde(flatten)]
    entries: BTreeMap<String, ChordSpec>,
}

impl KeysConfig {
    /// Whether no action has been rebound — lets the serializer omit an empty
    /// `[keys]` table entirely.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn get(&self, action: Action) -> Option<&ChordSpec> {
        self.entries.get(action.config_key())
    }

    /// Whether the action is left at its default (no config entry).
    pub fn is_default(&self, action: Action) -> bool {
        self.get(action).is_none()
    }

    /// Bind `action` to a single chord, replacing any existing entry (arrays
    /// collapse to the one the UI recorded).
    pub fn set(&mut self, action: Action, chord: Chord) {
        self.entries.insert(action.config_key().to_string(), ChordSpec::One(chord.canonical()));
    }

    /// Drop the action's entry so it reverts to its default.
    pub fn reset(&mut self, action: Action) {
        self.entries.remove(action.config_key());
    }
}

/// The resolved binding table: config over defaults, in stable action order.
pub struct Keymap {
    per_action: Vec<(Action, Vec<Chord>)>,
}

impl Keymap {
    /// Resolve every action against the config: a present entry (its chords
    /// parsed, invalid strings warned-and-skipped) wins, else the defaults. An
    /// entry that parses to nothing usable falls back to the default rather than
    /// leaving the action dead.
    pub fn resolve(cfg: &KeysConfig) -> Keymap {
        let per_action = Action::ALL
            .iter()
            .map(|&action| {
                let chords = match cfg.get(action) {
                    Some(spec) => {
                        let parsed: Vec<Chord> = spec
                            .strings()
                            .iter()
                            .filter_map(|s| match Chord::parse(s) {
                                Ok(c) => Some(c),
                                Err(e) => {
                                    eprintln!("tentakit: ignoring keybinding {} = {s:?}: {e}", action.config_key());
                                    None
                                }
                            })
                            .collect();
                        if parsed.is_empty() { action.defaults() } else { parsed }
                    }
                    None => action.defaults(),
                };
                (action, chords)
            })
            .collect();
        Keymap { per_action }
    }

    /// The action a key event fires, or `None`. First match in stable action
    /// order wins, so a duplicate chord resolves deterministically.
    pub fn action_for(&self, key: &Key, mods: Modifiers) -> Option<Action> {
        self.per_action
            .iter()
            .find(|(_, chords)| chords.iter().any(|c| c.matches(key, mods)))
            .map(|(a, _)| *a)
    }

    /// Whether any configured chord matches this key event — the editor carve-out
    /// test, so a bound chord reaches the app rather than the text widget.
    pub fn matches_any(&self, key: &Key, mods: Modifiers) -> bool {
        self.per_action.iter().any(|(_, chords)| chords.iter().any(|c| c.matches(key, mods)))
    }

    fn chords(&self, action: Action) -> &[Chord] {
        self.per_action
            .iter()
            .find(|(a, _)| *a == action)
            .map(|(_, c)| c.as_slice())
            .unwrap_or(&[])
    }

    /// The chord shown for an action in hints and settings — the first resolved.
    pub fn primary(&self, action: Action) -> Option<Chord> {
        self.chords(action).first().copied()
    }

    /// The formatted primary chord for an action, or an empty string if it has
    /// none (never happens for the built-in set, which always has a default).
    pub fn hint(&self, action: Action) -> String {
        self.primary(action).map(format).unwrap_or_default()
    }

    /// If the action's primary chord is also bound to another action, return that
    /// other action and whether THIS action's binding wins at runtime (i.e. it is
    /// earlier in the stable order). Drives the settings conflict warning.
    pub fn conflict(&self, action: Action) -> Option<(Action, bool)> {
        let chord = self.primary(action)?;
        let this_order = order_of(action);
        Action::ALL
            .iter()
            .copied()
            .filter(|&other| other != action)
            .find(|&other| self.chords(other).contains(&chord))
            .map(|other| (other, this_order < order_of(other)))
    }
}

fn order_of(action: Action) -> usize {
    Action::ALL.iter().position(|&a| a == action).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(s: &str) -> Chord {
        Chord::parse(s).unwrap()
    }

    #[test]
    fn parses_basic_chords() {
        assert_eq!(
            ch("cmd+k"),
            Chord { mods: Mods { cmd: true, ..Mods::default() }, key: KeyCode::Char('k') }
        );
        assert_eq!(
            ch("ctrl+alt+space"),
            Chord { mods: Mods { ctrl: true, alt: true, ..Mods::default() }, key: KeyCode::Space }
        );
        assert_eq!(
            ch("cmd+shift+]"),
            Chord { mods: Mods { cmd: true, shift: true, ..Mods::default() }, key: KeyCode::Char(']') }
        );
    }

    #[test]
    fn parsing_is_case_and_whitespace_insensitive() {
        assert_eq!(ch("CMD+K"), ch("cmd+k"));
        assert_eq!(ch("  Cmd  +  K  "), ch("cmd+k"));
        assert_eq!(ch("Shift+Cmd+K"), ch("cmd+shift+k"));
    }

    #[test]
    fn aliases_resolve() {
        assert_eq!(ch("command+return"), ch("cmd+enter"));
        assert_eq!(ch("option+space"), ch("alt+space"));
        assert_eq!(ch("win+k"), ch("super+k"));
        assert_eq!(ch("cmd+bracketright"), ch("cmd+]"));
        assert_eq!(ch("cmd+equals"), ch("cmd+="));
        assert_eq!(
            ch("cmd+f5"),
            Chord { mods: Mods { cmd: true, ..Mods::default() }, key: KeyCode::F(5) }
        );
    }

    #[test]
    fn invalid_chords_error() {
        assert!(Chord::parse("").is_err());
        assert!(Chord::parse("cmd+").is_err());
        assert!(Chord::parse("frobnicate+k").is_err());
        assert!(Chord::parse("cmd+notakey").is_err());
        assert!(Chord::parse("cmd+f13").is_err());
    }

    #[test]
    fn canonical_round_trips() {
        for s in ["cmd+k", "ctrl+alt+space", "cmd+shift+]", "cmd+,", "alt+space", "cmd+f1", "cmd+enter"] {
            let c = ch(s);
            assert_eq!(Chord::parse(&c.canonical()).unwrap(), c, "round trip failed for {s}");
        }
    }

    #[test]
    fn formats_for_macos() {
        assert_eq!(format_for(ch("cmd+k"), true), "⌘K");
        assert_eq!(format_for(ch("ctrl+alt+space"), true), "⌃⌥Space");
        assert_eq!(format_for(ch("cmd+shift+c"), true), "⌘⇧C");
        assert_eq!(format_for(ch("cmd+enter"), true), "⌘⏎");
        assert_eq!(format_for(ch("alt+space"), true), "⌥Space");
        assert_eq!(format_for(ch("ctrl+tab"), true), "⌃⇥");
    }

    #[test]
    fn formats_for_windows() {
        assert_eq!(format_for(ch("cmd+k"), false), "Ctrl+K");
        assert_eq!(format_for(ch("ctrl+alt+space"), false), "Ctrl+Alt+Space");
        assert_eq!(format_for(ch("cmd+shift+c"), false), "Ctrl+Shift+C");
        assert_eq!(format_for(ch("cmd+enter"), false), "Ctrl+Enter");
        assert_eq!(format_for(ch("alt+space"), false), "Alt+Space");
        assert_eq!(format_for(ch("ctrl+tab"), false), "Ctrl+Tab");
    }

    #[test]
    fn all_defaults_parse_and_are_present() {
        for action in Action::ALL {
            assert!(!action.defaults().is_empty(), "{action:?} has no default");
        }
    }

    #[test]
    fn keymap_resolves_defaults_when_unset() {
        let map = Keymap::resolve(&KeysConfig::default());
        assert_eq!(map.primary(Action::Palette), Some(ch("cmd+k")));
        assert_eq!(map.primary(Action::Save), Some(ch("cmd+s")));
        // Tab cycling keeps both of its default chords.
        assert_eq!(map.chords(Action::NextTab), &[ch("ctrl+tab"), ch("cmd+shift+]")]);
    }

    #[test]
    fn config_entry_overrides_default() {
        let mut cfg = KeysConfig::default();
        cfg.entries.insert("palette".into(), ChordSpec::Many(vec!["cmd+p".into(), "cmd+k".into()]));
        let map = Keymap::resolve(&cfg);
        assert_eq!(map.chords(Action::Palette), &[ch("cmd+p"), ch("cmd+k")]);
        assert_eq!(map.primary(Action::Palette), Some(ch("cmd+p")));
    }

    #[test]
    fn invalid_config_entry_falls_back_to_default() {
        let mut cfg = KeysConfig::default();
        cfg.entries.insert("save".into(), ChordSpec::One("not a chord".into()));
        let map = Keymap::resolve(&cfg);
        assert_eq!(map.primary(Action::Save), Some(ch("cmd+s")));
    }

    #[test]
    fn set_and_reset_round_trip() {
        let mut cfg = KeysConfig::default();
        assert!(cfg.is_default(Action::Palette));
        cfg.set(Action::Palette, ch("cmd+p"));
        assert!(!cfg.is_default(Action::Palette));
        assert_eq!(Keymap::resolve(&cfg).primary(Action::Palette), Some(ch("cmd+p")));
        cfg.reset(Action::Palette);
        assert!(cfg.is_default(Action::Palette));
        assert_eq!(Keymap::resolve(&cfg).primary(Action::Palette), Some(ch("cmd+k")));
    }

    #[test]
    fn duplicate_chord_resolves_to_earlier_action() {
        // Bind Save to the palette chord; Palette is earlier, so it wins.
        let mut cfg = KeysConfig::default();
        cfg.set(Action::Save, ch("cmd+k"));
        let map = Keymap::resolve(&cfg);
        assert_eq!(map.conflict(Action::Save), Some((Action::Palette, false)));
        // From Palette's side, it wins over the later Save.
        assert_eq!(map.conflict(Action::Palette), Some((Action::Save, true)));
    }

    #[test]
    fn no_conflict_when_chords_are_unique() {
        let map = Keymap::resolve(&KeysConfig::default());
        assert_eq!(map.conflict(Action::Palette), None);
    }

    #[test]
    fn matching_is_exact_on_modifiers() {
        use iced::keyboard::Key;
        let palette = ch("cmd+k");
        let k = Key::Character("k".into());
        assert!(palette.matches(&k, Modifiers::COMMAND));
        // Adding shift must NOT match cmd+k.
        assert!(!palette.matches(&k, Modifiers::COMMAND | Modifiers::SHIFT));
        // Bare k must not match either.
        assert!(!palette.matches(&k, Modifiers::empty()));
    }

    #[test]
    fn recorder_reads_the_primary_modifier_as_cmd() {
        use iced::keyboard::Key;
        // The primary modifier (COMMAND) records as `cmd` on either platform, so
        // a chord captured in the settings recorder round-trips and matches.
        let k = Key::Character("k".into());
        let recorded = Chord::from_event(&k, Modifiers::COMMAND).unwrap();
        assert_eq!(recorded, ch("cmd+k"));
        assert!(recorded.matches(&k, Modifiers::COMMAND));
    }

    #[test]
    fn recorder_captures_named_and_shifted_keys() {
        use iced::keyboard::{Key, key::Named};
        assert_eq!(
            Chord::from_event(&Key::Named(Named::Space), Modifiers::ALT).unwrap(),
            ch("alt+space")
        );
        assert_eq!(
            Chord::from_event(&Key::Character("c".into()), Modifiers::COMMAND | Modifiers::SHIFT)
                .unwrap(),
            ch("cmd+shift+c")
        );
    }

    #[test]
    fn recorder_ignores_bare_modifiers() {
        use iced::keyboard::{Key, key::Named};
        assert!(Chord::from_event(&Key::Named(Named::Shift), Modifiers::SHIFT).is_none());
        assert!(Chord::from_event(&Key::Named(Named::Control), Modifiers::CTRL).is_none());
    }
}
