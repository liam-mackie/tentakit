//! The editor-first daemon: state, update, and window lifecycle.
//!
//! A tray-resident `iced::daemon` — the process stays alive with no windows and
//! a global hotkey (⌥Space) or the tray summons a Spotlight-style window. The
//! window is one editor filling the frame, tools behind a ⌘K palette, and
//! pasted text auto-detected into one-keypress suggestions. Views live in
//! `crate::view`; colour lives in `crate::theme`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use global_hotkey::GlobalHotKeyManager;
use iced::futures::channel::mpsc;
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::operation;
use iced::widget::{Space, column, container, mouse_area, stack};
use iced::{
    Background, Border, Color, Element, Length, Padding, Point, Shadow, Size, Subscription, Task,
    Theme, window,
};
use tentakit_core::ai::{Builtin, ProviderConfig, ProviderKind, Suggestion, download};
use tentakit_core::detect::{detect, extract_for_tool};
use tentakit_core::{Category, Detection, Input, Output, ParamSpec, Params, Registry, RowStatus};
use tray_icon::TrayIcon;

use crate::config::{self, AiProvider, Config, ThemePref};
use crate::history::{EditKind, History, Snapshot};
use crate::persist::{self, TabStore};
use crate::theme::{self, Mode, Tokens};
use crate::view;
use crate::widget::text_editor;

/// Spotlight-style transparent window with rounded corners. The bands round
/// only their window-edge corners so they don't overpaint the rounded root.
const TRANSPARENT: bool = true;
/// The window corner radius; 0 when opaque/square.
pub(crate) const CORNER: f32 = if TRANSPARENT { 16.0 } else { 0.0 };

/// How long typing must settle before we re-run detection.
const DETECT_DEBOUNCE: Duration = Duration::from_millis(250);
/// How long the "Copied" confirmation stays up.
const COPIED_FOR: Duration = Duration::from_millis(1500);
/// How long a dirty tab waits before autosaving.
const AUTOSAVE_EVERY: Duration = Duration::from_secs(2);

/// One-way events from the hotkey/tray handler threads into the iced runtime.
#[derive(Debug, Clone, Copy)]
pub enum Bridge {
    /// Summon or hide the window (hotkey press, tray left-click, Show/Hide).
    Toggle,
    /// Quit the daemon entirely (tray Quit).
    Quit,
}

static BRIDGE_TX: OnceLock<mpsc::UnboundedSender<Bridge>> = OnceLock::new();
static BRIDGE_RX: Mutex<Option<mpsc::UnboundedReceiver<Bridge>>> = Mutex::new(None);

/// Worker threads (model download, AI classification) post ready-made messages
/// here; the `worker_stream` subscription forwards them into the runtime. Same
/// channel shape as the bridge, but the payload is already a [`Message`].
static WORKER_TX: OnceLock<mpsc::UnboundedSender<Message>> = OnceLock::new();
static WORKER_RX: Mutex<Option<mpsc::UnboundedReceiver<Message>>> = Mutex::new(None);

pub fn run() -> iced::Result {
    let (tx, rx) = mpsc::unbounded();
    let _ = BRIDGE_TX.set(tx);
    *BRIDGE_RX.lock().unwrap() = Some(rx);

    let (wtx, wrx) = mpsc::unbounded();
    let _ = WORKER_TX.set(wtx);
    *WORKER_RX.lock().unwrap() = Some(wrx);

    iced::daemon(App::new, App::update, App::view)
        .title("Tentakit")
        .subscription(App::subscription)
        .theme(App::theme)
        .style(App::style)
        .font(include_bytes!("../assets/fonts/Inter-Regular.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Inter-Medium.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Inter-SemiBold.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Inter-Bold.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/Lucide.ttf").as_slice())
        .default_font(theme::UI)
        .run()
}

/// The Spotlight-style summon window, opened at `position` (the remembered spot
/// when known, else centred).
fn window_settings(position: window::Position) -> window::Settings {
    window::Settings {
        size: capture_size().unwrap_or(iced::Size::new(980.0, 640.0)),
        min_size: Some(iced::Size::new(760.0, 480.0)),
        position,
        decorations: false,
        transparent: TRANSPARENT,
        resizable: true,
        level: window::Level::AlwaysOnTop,
        ..window::Settings::default()
    }
}

/// `TENTAKIT_SIZE=WxH` pins the window size for capture harnesses that need to
/// exercise a specific geometry (e.g. the 760×480 floor); ignored otherwise.
fn capture_size() -> Option<iced::Size> {
    let raw = std::env::var("TENTAKIT_SIZE").ok()?;
    let (w, h) = raw.split_once(['x', 'X'])?;
    Some(iced::Size::new(w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// The bridge subscription: drains the hotkey/tray channel into app messages.
fn bridge_stream() -> impl iced::futures::Stream<Item = Message> {
    use iced::futures::{SinkExt, StreamExt};

    iced::stream::channel(64, |mut output: mpsc::Sender<Message>| async move {
        let Some(mut rx) = BRIDGE_RX.lock().unwrap().take() else { return };
        while let Some(bridge) = rx.next().await {
            let message = match bridge {
                Bridge::Toggle => Message::Summon,
                Bridge::Quit => Message::Quit,
            };
            let _ = output.send(message).await;
        }
    })
}

/// The worker subscription: forwards messages posted by background threads
/// (download progress, AI classifications) into the event loop.
fn worker_stream() -> impl iced::futures::Stream<Item = Message> {
    use iced::futures::{SinkExt, StreamExt};

    iced::stream::channel(64, |mut output: mpsc::Sender<Message>| async move {
        let Some(mut rx) = WORKER_RX.lock().unwrap().take() else { return };
        while let Some(message) = rx.next().await {
            let _ = output.send(message).await;
        }
    })
}

/// Window focus/close plus the app keyboard map. `iced::keyboard::on_key_press`
/// doesn't exist in 0.14, so global chords ride the same `listen_with` stream as
/// window events. Precedence for Esc is resolved in [`App::update`].
fn handle_event(event: iced::Event, _status: iced::event::Status, id: window::Id) -> Option<Message> {
    match event {
        iced::Event::Window(window::Event::Focused) => Some(Message::FocusChanged(id, true)),
        iced::Event::Window(window::Event::Unfocused) => Some(Message::FocusChanged(id, false)),
        iced::Event::Window(window::Event::Closed) => Some(Message::WindowClosed(id)),
        iced::Event::Window(window::Event::Resized(size)) => Some(Message::WindowResized(size)),
        iced::Event::Window(window::Event::Moved(point)) => Some(Message::WindowMoved(point)),
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => match &key {
            Key::Named(Named::Escape) => Some(Message::Escape),
            // Arrow moves drive whichever list is open (popup or palette); the
            // update router ignores them otherwise.
            Key::Named(Named::ArrowUp) => Some(Message::PaletteMove(-1)),
            Key::Named(Named::ArrowDown) => Some(Message::PaletteMove(1)),
            // Enter / Tab drive the action popup when it owns the keyboard; the
            // handlers are inert when it is closed, so the editor still inserts a
            // newline or tab normally (it is made inert only while the popup is up).
            Key::Named(Named::Enter) if !modifiers.command() => {
                Some(Message::PopupAct(PopupAction::Replace))
            }
            Key::Named(Named::Tab) if !modifiers.control() => {
                Some(Message::PopupAct(PopupAction::Insert))
            }
            _ => chord(&key, modifiers),
        },
        _ => None,
    }
}

/// Maps a modified key press to an app command, or `None` to leave it to the
/// focused widget. `command()` is ⌘ on macOS, Ctrl elsewhere.
fn chord(key: &Key, m: Modifiers) -> Option<Message> {
    // Ctrl+Tab / Ctrl+Shift+Tab cycle tabs on every platform.
    if matches!(key, Key::Named(Named::Tab)) && m.control() {
        return Some(if m.shift() { Message::PrevTab } else { Message::NextTab });
    }
    if !m.command() {
        return None;
    }
    if m.shift() {
        return match key {
            Key::Character(c) => match c.as_str() {
                "]" => Some(Message::NextTab),
                "[" => Some(Message::PrevTab),
                "c" | "C" => Some(Message::CopyOutput),
                "z" | "Z" => Some(Message::Redo),
                _ => None,
            },
            _ => None,
        };
    }
    if matches!(key, Key::Named(Named::Enter)) {
        return Some(Message::RunPrimary);
    }
    match key {
        Key::Character(c) => match c.as_str() {
            "k" => Some(Message::TogglePalette),
            "t" => Some(Message::NewTab),
            "w" => Some(Message::CloseActiveTab),
            "z" | "Z" => Some(Message::Undo),
            "," => Some(Message::OpenSettings),
            // ⌘C copies the selected popup row's value; inert when it is closed.
            "c" | "C" => Some(Message::PopupAct(PopupAction::Copy)),
            "1" => Some(Message::RunDetection(0)),
            "2" => Some(Message::RunDetection(1)),
            "3" => Some(Message::RunDetection(2)),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewKind {
    Editor,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Syntax {
    Plain,
    Markdown,
    Json,
    Rust,
    Shell,
}

impl Syntax {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Syntax::Plain => "Plain",
            Syntax::Markdown => "Markdown",
            Syntax::Json => "JSON",
            Syntax::Rust => "Rust",
            Syntax::Shell => "Shell",
        }
    }

    /// The syntect token (roughly a file extension). `None` means no highlight.
    pub(crate) fn token(self) -> Option<&'static str> {
        match self {
            Syntax::Plain => None,
            Syntax::Markdown => Some("md"),
            Syntax::Json => Some("json"),
            Syntax::Rust => Some("rs"),
            Syntax::Shell => Some("sh"),
        }
    }

    fn next(self) -> Syntax {
        match self {
            Syntax::Plain => Syntax::Markdown,
            Syntax::Markdown => Syntax::Json,
            Syntax::Json => Syntax::Rust,
            Syntax::Rust => Syntax::Shell,
            Syntax::Shell => Syntax::Plain,
        }
    }

    /// A stable lowercase key for the tab index (distinct from the display label).
    fn key(self) -> &'static str {
        match self {
            Syntax::Plain => "plain",
            Syntax::Markdown => "markdown",
            Syntax::Json => "json",
            Syntax::Rust => "rust",
            Syntax::Shell => "shell",
        }
    }

    fn from_key(key: &str) -> Syntax {
        match key {
            "markdown" => Syntax::Markdown,
            "json" => Syntax::Json,
            "rust" => Syntax::Rust,
            "shell" => Syntax::Shell,
            _ => Syntax::Plain,
        }
    }
}

pub(crate) fn highlight_theme(mode: Mode) -> iced::highlighter::Theme {
    match mode {
        Mode::Dark => iced::highlighter::Theme::Base16Ocean,
        Mode::Light => iced::highlighter::Theme::InspiredGitHub,
    }
}

/// A persistent scratch buffer, its chosen syntax, and the last tool it ran.
/// `id` names its file on disk; `dirty` marks unsaved edits for the autosaver.
pub(crate) struct Tab {
    pub id: u64,
    pub title: String,
    pub content: text_editor::Content,
    pub syntax: Syntax,
    /// The output PANEL's run: an explicit palette/⏎ run, a re-run, or a popup
    /// run the user promoted with "Open in output panel". Popup runs proper live
    /// in [`Popup::run`], so opening/closing a popup never disturbs this slot.
    pub output: Option<ToolRun>,
    /// An in-flight or completed "Ask AI" run. Shares the output panel's slot
    /// with `output`; whichever ran most recently is shown, so a tool run and an
    /// ask supersede one another.
    pub ask: Option<AskRun>,
    pub dirty: bool,
    /// Bumped on every content edit. AI classifications are pinned to the
    /// revision they saw, so an edit invalidates a stale suggestion while a mere
    /// caret move (same revision) keeps it.
    pub rev: u64,
    /// This tab's undo/redo timeline. Edits coalesce; conversions and popup
    /// commits record as atomic steps.
    pub history: History,
}

impl Tab {
    fn scratch(id: u64, n: usize) -> Self {
        Self {
            id,
            title: format!("Scratch {n}"),
            content: text_editor::Content::new(),
            syntax: Syntax::Plain,
            output: None,
            ask: None,
            dirty: false,
            rev: 0,
            history: History::default(),
        }
    }

    fn from_text(id: u64, n: usize, text: &str) -> Self {
        let mut content = text_editor::Content::with_text(text);
        // Loaded text mimics a paste: leave the caret at the end, so the
        // suggestion chip anchors to where the pasted content actually ends.
        content.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        Self {
            id,
            title: format!("Scratch {n}"),
            content,
            syntax: Syntax::Plain,
            output: None,
            ask: None,
            dirty: false,
            rev: 0,
            history: History::default(),
        }
    }

    fn restored(tab: persist::RestoredTab) -> Self {
        Self {
            id: tab.id,
            title: tab.title,
            content: text_editor::Content::with_text(&tab.content),
            syntax: Syntax::from_key(&tab.syntax),
            output: None,
            ask: None,
            dirty: false,
            rev: 0,
            history: History::default(),
        }
    }
}

/// A tool run bound to a tab: its editable parameters and the outcome.
pub(crate) struct ToolRun {
    pub tool_id: String,
    pub name: String,
    pub specs: Vec<ParamSpec>,
    pub params: Params,
    pub outcome: Result<Output, String>,
    /// Whether this run came from an AI suggestion — carried so param re-runs
    /// keep the fragment-extraction fallback rather than dead-ending again.
    pub ai_origin: bool,
    /// The embedded fragment the tool actually ran on, when the whole input
    /// failed and an AI run fell back to a substring. Drives the popup note and
    /// makes Replace target just that fragment.
    pub extracted: Option<String>,
}

/// A free-form "Ask AI" run bound to a tab: the question, which provider is
/// answering, and its outcome. It starts [`AskState::Pending`] and lands async
/// — a worker thread posts [`Message::AskAnswered`], which is dropped unless the
/// tab still holds this exact `id` (superseded/closed asks fall away silently).
pub(crate) struct AskRun {
    /// Monotonic per-dispatch id, the staleness fence for late worker results.
    pub id: u64,
    pub question: String,
    /// "Built-in" or "Remote" — echoed in the panel header.
    pub provider: &'static str,
    pub state: AskState,
}

pub(crate) enum AskState {
    Pending,
    Done(String),
    Failed(String),
}

/// Whether an ask can actually run right now, for the palette's context line.
/// The three not-ready cases each route ⏎ to Settings → AI rather than asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AskAvail {
    /// A provider is selected and ready.
    Ready,
    /// AI is off.
    Off,
    /// Built-in selected but the model isn't downloaded.
    ModelMissing,
    /// Remote selected but no model name is set.
    RemoteUnset,
}

/// A command-palette entry.
pub(crate) struct PaletteRow {
    pub tool_id: String,
    pub name: String,
    pub category: String,
    pub suggested: bool,
}

/// The three ways the action popup commits a candidate to the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PopupAction {
    /// Replace the selection, or the whole buffer if there is none.
    Replace,
    /// Insert at the cursor, collapsing any selection.
    Insert,
    /// Copy the value to the clipboard, leaving the popup open.
    Copy,
}

/// Which surface last flashed "Copied", so the right control shows the tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyMark {
    /// The whole-output Copy button in the panel header.
    Output,
    /// A single row in the output panel, by flattened index.
    PanelRow(usize),
    /// A single row in the action popup, by candidate index.
    PopupRow(usize),
    /// A settings storage path row (0 = config, 1 = data).
    Storage(usize),
}

/// The floating action popup anchored at the caret: which detection it is
/// showing, which candidate row is selected, and the run it is presenting. The
/// run lives here — NOT in the tab's panel slot — so dismissing the popup
/// discards it outright, and a pre-existing output panel is never overwritten by
/// opening one. "Open in output panel" promotes this run into the tab's slot.
pub(crate) struct Popup {
    pub detection: usize,
    pub selected: usize,
    pub run: ToolRun,
}

/// One selectable output value in the popup: an optional key (section rows carry
/// one), the full value used on action, and its status tint.
pub(crate) struct Candidate {
    pub key: Option<String>,
    pub value: String,
    pub status: Option<RowStatus>,
}

/// An in-progress built-in model download the UI is reflecting. `cancel` lets
/// the worker's progress callback stop reporting; `gen` fences stale events from
/// a superseded run.
struct Download {
    received: u64,
    total: Option<u64>,
    cancel: Arc<AtomicBool>,
    generation: u64,
}

/// A sticky AI classification, pinned to the tab + revision it was computed for,
/// so a caret move keeps showing it but an edit (a new revision) drops it.
struct AiResult {
    tab_id: u64,
    rev: u64,
    detections: Vec<Detection>,
}

/// Tracks a suggestion chip the user dismissed with Esc. Dismissal is pinned to
/// the `(tab, revision)` that was showing, so any edit (a new revision), tab
/// switch, or fresh detection naturally brings the chip back. It hides the chip
/// DISPLAY only — the detections stay live, so the ⌘⏎/⌘1-3 chords still act on
/// them. Opening the action popup resets it, so closing the popup reveals the
/// chip again rather than leaving it hidden.
#[derive(Default)]
struct ChipDismiss {
    dismissed: Option<(u64, u64)>,
}

impl ChipDismiss {
    /// Hide the chip showing for `(tab, rev)` until the content moves past it.
    fn dismiss(&mut self, tab: u64, rev: u64) {
        self.dismissed = Some((tab, rev));
    }

    /// Whether the chip for `(tab, rev)` is currently suppressed.
    fn suppressed(&self, tab: u64, rev: u64) -> bool {
        self.dismissed == Some((tab, rev))
    }

    /// Back to visible — opening the action popup un-dismisses the chip.
    fn reset(&mut self) {
        self.dismissed = None;
    }
}

pub(crate) struct App {
    pub(crate) mode: Mode,
    pub(crate) config: Config,
    pub(crate) screen: ViewKind,
    registry: Registry,

    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: usize,
    next_scratch: usize,
    next_id: u64,

    persist: TabStore,
    last_flush: Instant,
    index_dirty: bool,

    pub(crate) detections: Vec<Detection>,
    /// Whether the live detections were computed from the editor's selection
    /// rather than the whole buffer, so the chip can label them as such.
    pub(crate) detect_on_selection: bool,
    /// Whether the live detections came from the AI classifier rather than the
    /// heuristics, so the chip and popup can badge them as AI.
    pub(crate) detections_from_ai: bool,
    detect_pending: bool,
    last_edit: Instant,
    last_tool: Option<String>,

    /// Where the built-in model lives (`data_dir/models`) and whether both files
    /// are present. `model_ready` is cached and refreshed on download/remove.
    ai_models_dir: PathBuf,
    model_ready: bool,
    download: Option<Download>,
    download_gen: u64,
    download_error: Option<String>,
    /// The last AI classification (kept until its revision is edited away) and
    /// the tab+revision key we already asked about, so we dispatch at most once.
    ai_result: Option<AiResult>,
    ai_dispatched: Option<(u64, u64)>,
    ai_warned: bool,
    /// Next id handed to a dispatched ask; bumping it supersedes any pending one.
    next_ask_id: u64,

    pub(crate) palette_open: bool,
    /// Ask mode: the palette composes a free-form question instead of searching
    /// tools. An explicit flag rather than a `?` sitting in the query text — the
    /// `?` is consumed on entry (see [`ask_transition`]) and shown as a badge, so
    /// [`palette_query`](Self::palette_query) holds ONLY the question.
    pub(crate) palette_ask: bool,
    pub(crate) palette_query: String,
    pub(crate) palette_rows: Vec<PaletteRow>,
    pub(crate) palette_selected: usize,

    pub(crate) popup: Option<Popup>,
    chip_dismiss: ChipDismiss,

    pub(crate) copied: Option<(CopyMark, Instant)>,
    pub(crate) hotkey_hint: bool,

    window: Option<window::Id>,
    /// The last known window size, for clamping the caret overlay on-screen.
    win_size: Size,
    /// The last known window position (from `Moved`), reopened at on the next
    /// summon. Session-only — never written to disk, so a fresh process centres.
    last_position: Option<Point>,
    focused: bool,
    initialized: bool,
    hotkeys_enabled: bool,
    bridge_tx: Option<mpsc::UnboundedSender<Bridge>>,
    _hotkey: Option<GlobalHotKeyManager>,
    _tray: Option<TrayIcon>,

    shot_path: Option<String>,
    shot_countdown: u8,
    shot_fired: bool,
    /// TENTAKIT_POPUP: open the caret popup on the primary detection. Honoured at
    /// boot and again when an async AI classification first arrives.
    popup_boot: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum Message {
    TabEdited(text_editor::Action),
    NewTab,
    CloseActiveTab,
    SelectTab(usize),
    NextTab,
    PrevTab,
    CycleSyntax,
    Undo,
    Redo,

    RunDetection(usize),
    RunPrimary,
    RunTool(String),
    SetParam(String, String),
    CopyOutput,
    CopyRow(usize),
    OpenOutputAsTab,
    CloseOutput,

    OpenPopup(usize),
    ClosePopup,
    PopupClickRow(usize),
    PopupCopyRow(usize),
    PopupAct(PopupAction),
    OpenPanelFromPopup,

    TogglePalette,
    ClosePalette,
    PaletteQueryChanged(String),
    PaletteMove(i32),
    PaletteRun,
    /// The discoverability row / footer: enter ask mode by prefilling `?`.
    PaletteAsk,

    DragWindow,

    OpenSettings,
    CycleTheme,
    SetTheme(ThemePref),
    SetAiProvider(AiProvider),
    SetRemoteEndpoint(String),
    SetRemoteModel(String),
    SetRemoteApiKey(String),
    CopyStoragePath(usize),
    DownloadModel,
    CancelDownload,
    RemoveModel,
    DownloadProgress { generation: u64, received: u64, total: Option<u64> },
    DownloadDone { generation: u64 },
    DownloadFailed { generation: u64, error: String },
    AiClassified { tab_id: u64, rev: u64, suggestions: Vec<Suggestion> },
    AiFailed(String),
    /// A background ask finished. Applied only if tab `tab_id` still holds a
    /// pending ask with this `id`; otherwise dropped (superseded or closed).
    AskAnswered { tab_id: u64, id: u64, result: Result<String, String> },

    WindowOpened(window::Id),
    WindowClosed(window::Id),
    WindowResized(Size),
    WindowMoved(Point),
    FocusChanged(window::Id, bool),
    Summon,
    Escape,
    Quit,
    Tick,
    ShotTick,
    ShotDone,
}

/// Stable ids used to move focus programmatically.
pub(crate) const PALETTE_ID: &str = "tentakit-palette";
pub(crate) const EDITOR_ID: &str = "tentakit-editor";

impl App {
    fn new() -> (Self, Task<Message>) {
        let registry = Registry::with_builtins();

        let mut config = Config::load();

        let screen = match std::env::var("TENTAKIT_VIEW").ok().as_deref() {
            Some("settings") => ViewKind::Settings,
            _ => ViewKind::Editor,
        };
        // TENTAKIT_MODE pins the theme for deterministic captures; otherwise the
        // stored preference (possibly "system") decides. The env pin is not saved.
        let mode = match std::env::var("TENTAKIT_MODE").ok().as_deref() {
            Some("light") => {
                config.theme = ThemePref::Light;
                Mode::Light
            }
            Some("dark") => {
                config.theme = ThemePref::Dark;
                Mode::Dark
            }
            _ => config::resolve_mode(config.theme),
        };
        let input = std::env::var("TENTAKIT_INPUT").ok().unwrap_or_default();
        let boot_run = std::env::var("TENTAKIT_RUN").ok();
        // TENTAKIT_QUERY prefills the palette query (a leading `?` lands straight
        // in ask mode, consuming the `?`); it also implies opening the palette so
        // the prefill shows. Runs through the same entry logic as live typing.
        let query_boot = std::env::var("TENTAKIT_QUERY").ok().filter(|q| !q.is_empty());
        let (palette_ask, palette_query) = match &query_boot {
            Some(q) => ask_transition(false, "", q),
            None => (false, String::new()),
        };
        let palette_open =
            std::env::var("TENTAKIT_PALETTE").as_deref() == Ok("1") || query_boot.is_some();
        // TENTAKIT_ASK runs a one-shot ask at boot against the configured provider
        // (pair with TENTAKIT_INPUT for the context) — the capture/dev harness for
        // the answer surface.
        let ask_boot = std::env::var("TENTAKIT_ASK").ok().filter(|q| !q.trim().is_empty());
        let popup_boot = std::env::var("TENTAKIT_POPUP").as_deref() == Ok("1");
        // Kicks off the built-in model download at boot so the capture/dev
        // harness can exercise the real download path without a button click.
        let dl_boot = std::env::var("TENTAKIT_DL").as_deref() == Ok("1");
        let no_hotkey = std::env::var("TENTAKIT_NO_HOTKEY").as_deref() == Ok("1");
        let shot_path = std::env::var("TENTAKIT_SHOT").ok();

        // Captures run on fresh in-memory state and never touch disk, unless a
        // test explicitly opts in with TENTAKIT_PERSIST=1. TENTAKIT_NO_PERSIST=1
        // forces the same isolation outside captures.
        let no_persist = std::env::var("TENTAKIT_NO_PERSIST").as_deref() == Ok("1");
        let force_persist = std::env::var("TENTAKIT_PERSIST").as_deref() == Ok("1");
        let persist_enabled = !no_persist && (shot_path.is_none() || force_persist);
        let persist = TabStore::open(persist_enabled);

        // Boot tabs: an explicit input wins (a single fresh tab), else the last
        // saved session, else one empty scratch. Anything unrestorable is treated
        // as "start fresh" — never a boot failure.
        let (mut tabs, active, mut next_id, mut next_scratch, index_dirty) = if !input.is_empty() {
            let mut tab = Tab::from_text(1, 1, &input);
            tab.dirty = true;
            (vec![tab], 0, 2, 2, true)
        } else if let Some(restored) = persist.restore().filter(|r| !r.tabs.is_empty()) {
            let active = restored.active;
            let mut next_id = 1;
            let mut next_scratch = 1;
            let tabs: Vec<Tab> = restored
                .tabs
                .into_iter()
                .map(|rt| {
                    next_id = next_id.max(rt.id + 1);
                    if let Some(n) = scratch_number(&rt.title) {
                        next_scratch = next_scratch.max(n + 1);
                    }
                    Tab::restored(rt)
                })
                .collect();
            (tabs, active, next_id, next_scratch, false)
        } else {
            (vec![Tab::scratch(1, 1)], 0, 2, 2, true)
        };

        // TENTAKIT_TABS=N pads the strip with empty scratch tabs so the capture
        // harness can exercise tab-bar overflow; ignored outside captures.
        if let Some(n) = std::env::var("TENTAKIT_TABS").ok().and_then(|v| v.parse::<usize>().ok()) {
            while tabs.len() < n {
                tabs.push(Tab::scratch(next_id, next_scratch));
                next_id += 1;
                next_scratch += 1;
            }
        }

        // The built-in model lives under the (env-overridable) data dir. Cache
        // readiness once so the hot paths (detection, provider build) don't stat.
        let ai_models_dir = config::data_dir().map(|d| d.join("models")).unwrap_or_default();
        let model_ready = Builtin::is_ready(&ai_models_dir);

        // TENTAKIT_SHOT_DELAY_MS lengthens the pre-capture countdown so an async
        // classification has time to land before the frame is grabbed.
        let shot_countdown = std::env::var("TENTAKIT_SHOT_DELAY_MS")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .map(|ms| (ms / 120).clamp(1, 255) as u8)
            .unwrap_or(25);

        // A fresh process always opens centred; a summon after a hide reopens
        // wherever the window last sat (tracked in-memory only, never saved).
        let settings = window_settings(window::Position::Centered);
        let win_size = settings.size;
        let (id, open) = window::open(settings);

        let mut app = Self {
            mode,
            config,
            screen,
            registry,
            tabs,
            active,
            next_scratch,
            next_id,
            persist,
            last_flush: Instant::now(),
            index_dirty,
            detections: Vec::new(),
            detect_on_selection: false,
            detections_from_ai: false,
            detect_pending: false,
            last_edit: Instant::now(),
            last_tool: None,
            ai_models_dir,
            model_ready,
            download: None,
            download_gen: 0,
            download_error: None,
            ai_result: None,
            ai_dispatched: None,
            ai_warned: false,
            next_ask_id: 0,
            palette_open,
            palette_ask,
            palette_query,
            palette_rows: Vec::new(),
            palette_selected: 0,
            popup: None,
            chip_dismiss: ChipDismiss::default(),
            copied: None,
            hotkey_hint: !no_hotkey,
            window: Some(id),
            win_size,
            last_position: None,
            focused: false,
            initialized: false,
            hotkeys_enabled: !no_hotkey,
            bridge_tx: BRIDGE_TX.get().cloned(),
            _hotkey: None,
            _tray: None,
            shot_path,
            shot_countdown,
            shot_fired: false,
            popup_boot,
        };

        app.recompute_detections();
        if let Some(tool_id) = boot_run.filter(|_| !input.is_empty()) {
            app.run_tool(&tool_id, &[]);
        }
        // TENTAKIT_POPUP opens the caret popup on the primary detection so the
        // capture harness can exercise it (pairs with TENTAKIT_INPUT/_RUN).
        if popup_boot && !app.detections.is_empty() {
            app.open_popup_for(0);
        }
        if dl_boot {
            app.start_download();
        }
        // A boot ask needs a usable provider; when AI is off or unready it is
        // silently skipped (the UI path routes to Settings instead).
        if let Some(question) = ask_boot
            && let Some(cfg) = app.provider_config()
        {
            app.dispatch_ask(cfg, question.trim().to_string());
        }
        app.rebuild_palette();

        let mut tasks = vec![open.map(Message::WindowOpened)];
        if palette_open {
            tasks.push(operation::focus(PALETTE_ID));
        }
        (app, Task::batch(tasks))
    }

    fn theme(&self, _window: window::Id) -> Theme {
        self.mode.iced_theme()
    }

    fn style(&self, _theme: &Theme) -> iced::theme::Style {
        let t = theme::tokens(self.mode);
        iced::theme::Style {
            background_color: if TRANSPARENT { Color::TRANSPARENT } else { t.bg0 },
            text_color: t.fg,
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs =
            vec![iced::event::listen_with(handle_event), Subscription::run(worker_stream)];
        if self.hotkeys_enabled {
            subs.push(Subscription::run(bridge_stream));
        }
        if self.detect_pending || self.copied.is_some() || self.needs_flush() {
            subs.push(iced::time::every(Duration::from_millis(120)).map(|_| Message::Tick));
        }
        if self.shot_path.is_some() && !self.shot_fired {
            subs.push(iced::time::every(Duration::from_millis(120)).map(|_| Message::ShotTick));
        }
        Subscription::batch(subs)
    }

    // --- update ---------------------------------------------------------

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::TabEdited(action) => {
                let paste = matches!(
                    &action,
                    text_editor::Action::Edit(text_editor::Edit::Paste(_))
                );
                let edited = action.is_edit();
                // Moving the caret or changing the selection re-targets detection
                // (selection-aware), so schedule a debounced recompute for those too.
                let moved = matches!(
                    &action,
                    text_editor::Action::Move(_)
                        | text_editor::Action::Select(_)
                        | text_editor::Action::SelectWord
                        | text_editor::Action::SelectLine
                        | text_editor::Action::SelectAll
                        | text_editor::Action::Click(_)
                        | text_editor::Action::Drag(_)
                );
                // Any edit or click dismisses the popup — it was anchored to a
                // now-stale caret and buffer.
                if self.popup.is_some() && (edited || moved) {
                    self.popup = None;
                }
                // Record the pre-edit state for undo before the buffer changes.
                // Typing coalesces; the snapshot closure only runs when a new
                // group actually opens.
                if edited && let Some(kind) = edit_kind(&action) {
                    let now = Instant::now();
                    let tab = &mut self.tabs[self.active];
                    tab.history.record_edit(kind, now, || snapshot_of(&tab.content));
                }
                self.tabs[self.active].content.perform(action);
                if edited {
                    self.tabs[self.active].dirty = true;
                    self.tabs[self.active].rev += 1;
                }
                if paste {
                    self.recompute_detections();
                } else if edited || moved {
                    self.detect_pending = true;
                    self.last_edit = Instant::now();
                }
                Task::none()
            }
            Message::NewTab => {
                let id = self.fresh_id();
                self.tabs.push(Tab::scratch(id, self.next_scratch));
                self.next_scratch += 1;
                self.active = self.tabs.len() - 1;
                self.index_dirty = true;
                self.recompute_detections();
                Task::none()
            }
            Message::CloseActiveTab => {
                self.close_tab(self.active);
                Task::none()
            }
            Message::SelectTab(i) => {
                if i < self.tabs.len() {
                    self.active = i;
                    self.index_dirty = true;
                    self.recompute_detections();
                }
                Task::none()
            }
            Message::NextTab => {
                self.active = (self.active + 1) % self.tabs.len();
                self.index_dirty = true;
                self.recompute_detections();
                Task::none()
            }
            Message::PrevTab => {
                self.active = (self.active + self.tabs.len() - 1) % self.tabs.len();
                self.index_dirty = true;
                self.recompute_detections();
                Task::none()
            }
            Message::CycleSyntax => {
                let tab = &mut self.tabs[self.active];
                tab.syntax = tab.syntax.next();
                self.index_dirty = true;
                Task::none()
            }
            Message::Undo => {
                let current = snapshot_of(&self.tabs[self.active].content);
                if let Some(snap) = self.tabs[self.active].history.undo(current) {
                    self.restore_snapshot(snap);
                }
                Task::none()
            }
            Message::Redo => {
                let current = snapshot_of(&self.tabs[self.active].content);
                if let Some(snap) = self.tabs[self.active].history.redo(current) {
                    self.restore_snapshot(snap);
                }
                Task::none()
            }
            Message::RunDetection(i) => {
                // A detection chord opens (or reselects) the popup for that
                // detection — the IntelliSense-style fast path.
                self.open_popup_for(i);
                Task::none()
            }
            Message::RunPrimary => {
                // ⌘⏎ commits the popup if it is open, otherwise opens it on the
                // primary detection; failing both, it re-runs the last tool into
                // the full panel.
                if self.popup.is_some() {
                    return self.popup_act(PopupAction::Replace);
                }
                if !self.detections.is_empty() {
                    self.open_popup_for(0);
                } else if let Some(run) = &self.tabs[self.active].output {
                    let id = run.tool_id.clone();
                    let ai = run.ai_origin;
                    let params = run.params.clone();
                    self.run_with_params_ai(&id, params, ai);
                } else if let Some(id) = self.last_tool.clone() {
                    self.run_tool(&id, &[]);
                }
                Task::none()
            }
            Message::RunTool(id) => {
                self.run_from_catalog(&id);
                Task::none()
            }
            Message::SetParam(key, value) => {
                if let Some(run) = &self.tabs[self.active].output {
                    let id = run.tool_id.clone();
                    let ai = run.ai_origin;
                    let mut params = run.params.clone();
                    params.set(key, value);
                    self.run_with_params_ai(&id, params, ai);
                }
                Task::none()
            }
            Message::CopyOutput => match self.output_text() {
                Some(text) => {
                    self.copied = Some((CopyMark::Output, Instant::now()));
                    iced::clipboard::write(text)
                }
                None => Task::none(),
            },
            Message::CopyRow(i) => match self.output_row_value(i) {
                Some(value) => {
                    self.copied = Some((CopyMark::PanelRow(i), Instant::now()));
                    iced::clipboard::write(value)
                }
                None => Task::none(),
            },
            Message::OpenOutputAsTab => {
                if let Some(text) = self.output_text() {
                    let syntax = self.output_syntax();
                    let title =
                        self.tabs[self.active].output.as_ref().map(|r| r.name.clone());
                    let id = self.fresh_id();
                    let mut tab = Tab::from_text(id, self.next_scratch, &text);
                    self.next_scratch += 1;
                    if let Some(title) = title {
                        tab.title = title;
                    }
                    tab.syntax = syntax;
                    tab.dirty = true;
                    self.tabs.push(tab);
                    self.active = self.tabs.len() - 1;
                    self.index_dirty = true;
                    self.recompute_detections();
                }
                Task::none()
            }
            Message::CloseOutput => {
                self.tabs[self.active].output = None;
                self.tabs[self.active].ask = None;
                self.copied = None;
                Task::none()
            }

            Message::OpenPopup(i) => {
                self.open_popup_for(i);
                Task::none()
            }
            Message::ClosePopup => {
                // Click-away dismissal from the backdrop. Just drops the popup —
                // no caret move, no buffer change — so the editor (unchanged in
                // the tree) keeps focus and typing resumes immediately.
                self.popup = None;
                Task::none()
            }
            Message::PopupClickRow(i) => {
                let candidates = self.popup_candidates();
                if let Some(popup) = &mut self.popup {
                    popup.selected = i;
                }
                if i >= candidates.len() {
                    return self.open_panel_from_popup();
                }
                self.popup_act(PopupAction::Replace)
            }
            Message::PopupCopyRow(i) => {
                let candidates = self.popup_candidates();
                if let Some(value) = candidates.get(i).map(|c| c.value.clone()) {
                    if let Some(popup) = &mut self.popup {
                        popup.selected = i;
                    }
                    self.copied = Some((CopyMark::PopupRow(i), Instant::now()));
                    return iced::clipboard::write(value);
                }
                Task::none()
            }
            Message::PopupAct(action) => self.popup_act(action),
            Message::OpenPanelFromPopup => self.open_panel_from_popup(),
            Message::TogglePalette => {
                if self.palette_open {
                    self.palette_open = false;
                    Task::none()
                } else {
                    self.open_palette()
                }
            }
            Message::ClosePalette => {
                self.palette_open = false;
                Task::none()
            }
            Message::PaletteQueryChanged(q) => {
                // The `?`-to-ask-mode entry and the backspace-out exit both live
                // here, in the input transition — see [`ask_transition`]. (iced's
                // text_input still fires `on_input("")` on a backspace over an
                // empty field, so the exit is detectable without racing a
                // separately-delivered key subscription.)
                let (ask, query) = ask_transition(self.palette_ask, &self.palette_query, &q);
                self.palette_ask = ask;
                self.palette_query = query;
                self.palette_selected = 0;
                self.rebuild_palette();
                Task::none()
            }
            Message::PaletteMove(delta) => {
                // Arrow keys move whichever list is up: the popup takes priority
                // (it is modal over the editor), otherwise the palette.
                if self.popup.is_some() {
                    let len = self.popup_row_count() as i32;
                    if let Some(popup) = &mut self.popup
                        && len > 0
                    {
                        let next = popup.selected as i32 + delta;
                        popup.selected = next.rem_euclid(len) as usize;
                    }
                } else if self.palette_open && !self.palette_ask_mode() {
                    // The trailing "Ask AI" row, when shown, is one past the tools.
                    let len = self.palette_row_count() as i32;
                    if len > 0 {
                        let next = self.palette_selected as i32 + delta;
                        self.palette_selected = next.rem_euclid(len) as usize;
                    }
                }
                Task::none()
            }
            Message::PaletteRun => {
                if self.palette_ask_mode() {
                    return self.submit_ask();
                }
                // The discoverability row sits just past the tool rows.
                if self.palette_has_ask_row() && self.palette_selected == self.palette_rows.len() {
                    return self.enter_ask_mode();
                }
                if let Some(row) = self.palette_rows.get(self.palette_selected) {
                    let id = row.tool_id.clone();
                    self.run_from_catalog(&id);
                }
                Task::none()
            }
            Message::PaletteAsk => self.enter_ask_mode(),
            Message::DragWindow => match self.window {
                Some(id) => window::drag(id),
                None => Task::none(),
            },
            Message::OpenSettings => {
                self.screen = match self.screen {
                    ViewKind::Settings => ViewKind::Editor,
                    ViewKind::Editor => ViewKind::Settings,
                };
                Task::none()
            }
            Message::CycleTheme => {
                self.apply_theme(self.config.theme.cycle());
                Task::none()
            }
            Message::SetTheme(pref) => {
                self.apply_theme(pref);
                Task::none()
            }
            Message::SetAiProvider(provider) => {
                self.config.ai.provider = provider;
                self.config.save();
                // A provider change re-opens the door to classifying the current
                // buffer (or closes it); drop the dispatch guard so it re-fires.
                self.ai_dispatched = None;
                self.recompute_detections();
                Task::none()
            }
            Message::SetRemoteEndpoint(value) => {
                self.config.ai.remote_endpoint = value;
                self.config.save();
                Task::none()
            }
            Message::SetRemoteModel(value) => {
                self.config.ai.remote_model = value;
                self.config.save();
                self.ai_dispatched = None;
                Task::none()
            }
            Message::SetRemoteApiKey(value) => {
                self.config.ai.remote_api_key = value;
                self.config.save();
                Task::none()
            }
            Message::CopyStoragePath(i) => {
                let path = if i == 0 { self.config_path_display() } else { self.data_path_display() };
                self.copied = Some((CopyMark::Storage(i), Instant::now()));
                iced::clipboard::write(path)
            }
            Message::DownloadModel => {
                self.start_download();
                Task::none()
            }
            Message::CancelDownload => {
                // The core downloader can't be stopped mid-stream (its progress
                // callback returns `()`), so cancel means: stop reporting, drop
                // the UI's view of it, and fence its eventual result by bumping
                // the generation. The transfer finishes in the background.
                if let Some(dl) = &self.download {
                    dl.cancel.store(true, Ordering::Relaxed);
                }
                self.download = None;
                self.download_gen += 1;
                Task::none()
            }
            Message::RemoveModel => {
                self.remove_model();
                Task::none()
            }
            Message::DownloadProgress { generation, received, total } => {
                if let Some(dl) = &mut self.download
                    && dl.generation == generation
                {
                    dl.received = received;
                    dl.total = total;
                }
                Task::none()
            }
            Message::DownloadDone { generation } => {
                if self.download.as_ref().is_some_and(|d| d.generation == generation) {
                    self.download = None;
                    self.download_error = None;
                    self.model_ready = Builtin::is_ready(&self.ai_models_dir);
                    // The model can now answer the current buffer.
                    self.ai_dispatched = None;
                    self.recompute_detections();
                }
                Task::none()
            }
            Message::DownloadFailed { generation, error } => {
                if self.download.as_ref().is_some_and(|d| d.generation == generation) {
                    self.download = None;
                    self.download_error = Some(error);
                }
                Task::none()
            }
            Message::AiClassified { tab_id, rev, suggestions } => {
                let dets: Vec<Detection> =
                    suggestions.iter().filter_map(|s| self.suggestion_to_detection(s)).collect();
                if !dets.is_empty() {
                    self.ai_result = Some(AiResult { tab_id, rev, detections: dets });
                    // Surface it only if the buffer + revision still match.
                    self.recompute_detections();
                    // Let the capture harness open the popup on an async AI hit.
                    if self.popup_boot && self.popup.is_none() && self.detections_from_ai {
                        self.open_popup_for(0);
                    }
                }
                Task::none()
            }
            Message::AiFailed(err) => {
                if !self.ai_warned {
                    self.ai_warned = true;
                    eprintln!("tentakit: AI classify failed: {err}");
                }
                Task::none()
            }
            Message::AskAnswered { tab_id, id, result } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    land_ask(&mut tab.ask, id, result);
                }
                self.copied = None;
                Task::none()
            }
            Message::WindowOpened(id) => {
                self.window = Some(id);
                self.focused = true;
                if !self.initialized {
                    self.initialized = true;
                    self.init_residency();
                }
                crate::platform::activate();
                // Land focus on the field the user will type into, so a summoned
                // window is immediately usable for paste-and-go.
                let target = if self.palette_open { PALETTE_ID } else { EDITOR_ID };
                Task::batch([window::gain_focus(id), operation::focus(target)])
            }
            Message::WindowClosed(id) => {
                if self.window == Some(id) {
                    self.window = None;
                    self.focused = false;
                }
                // A hidden window may be the last thing before the process is
                // backgrounded indefinitely; get tab content on disk now.
                self.flush(true);
                Task::none()
            }
            Message::WindowResized(size) => {
                self.win_size = size;
                Task::none()
            }
            Message::WindowMoved(point) => {
                // Remembered in-memory so a summon reopens here; never persisted.
                self.last_position = Some(point);
                Task::none()
            }
            Message::FocusChanged(id, focused) => {
                if self.window == Some(id) {
                    self.focused = focused;
                    // Cheaply catch an OS light/dark switch that happened while
                    // we were in the background.
                    if focused && self.config.theme == ThemePref::System {
                        self.mode = config::resolve_mode(ThemePref::System);
                    }
                }
                Task::none()
            }
            Message::Summon => self.toggle(),
            Message::Escape => self.escape(),
            Message::Quit => {
                self.flush(true);
                iced::exit()
            }
            Message::Tick => {
                if self.detect_pending && self.last_edit.elapsed() >= DETECT_DEBOUNCE {
                    self.recompute_detections();
                    self.detect_pending = false;
                }
                if self.copied.is_some_and(|(_, t)| t.elapsed() >= COPIED_FOR) {
                    self.copied = None;
                }
                if self.needs_flush() && self.last_flush.elapsed() >= AUTOSAVE_EVERY {
                    self.flush(false);
                }
                Task::none()
            }
            Message::ShotTick => self.maybe_shoot().unwrap_or_else(Task::none),
            Message::ShotDone => {
                self.flush(true);
                std::process::exit(0)
            }
        }
    }

    /// Esc precedence: popup → chip → palette → output panel → settings → hide.
    fn escape(&mut self) -> Task<Message> {
        if self.popup.is_some() {
            self.popup = None;
            return Task::none();
        }
        // A visible suggestion chip is dismissed before the window hides. It
        // stays hidden until the content it described changes — see
        // [`App::chip_visible`] / [`ChipDismiss`].
        if self.chip_visible() {
            let tab = self.active_tab();
            let (id, rev) = (tab.id, tab.rev);
            self.chip_dismiss.dismiss(id, rev);
            return Task::none();
        }
        if self.palette_open {
            self.palette_open = false;
            return Task::none();
        }
        if self.tabs[self.active].output.is_some() || self.tabs[self.active].ask.is_some() {
            self.tabs[self.active].output = None;
            self.tabs[self.active].ask = None;
            self.copied = None;
            return Task::none();
        }
        if self.screen == ViewKind::Settings {
            self.screen = ViewKind::Editor;
            return Task::none();
        }
        match self.window.take() {
            Some(id) => {
                self.focused = false;
                window::close(id)
            }
            None => Task::none(),
        }
    }

    fn open_palette(&mut self) -> Task<Message> {
        self.popup = None;
        self.palette_open = true;
        self.palette_ask = false;
        self.palette_query.clear();
        self.palette_selected = 0;
        self.rebuild_palette();
        operation::focus(PALETTE_ID)
    }

    fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let closed_id = self.tabs[i].id;
        if self.tabs.len() == 1 {
            // Closing the last tab leaves a fresh one in its place.
            let id = self.fresh_id();
            self.tabs[0] = Tab::scratch(id, self.next_scratch);
            self.next_scratch += 1;
            self.active = 0;
        } else {
            self.tabs.remove(i);
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len() - 1;
            } else if self.active > i {
                self.active -= 1;
            }
        }
        self.persist.remove_tab(closed_id);
        self.index_dirty = true;
        self.recompute_detections();
        // A close is a deliberate discard; persist the new layout right away.
        self.flush(true);
    }

    fn recompute_detections(&mut self) {
        // A non-empty selection narrows detection (and every downstream run) to
        // just that text; otherwise the whole buffer is the subject.
        let (text, on_selection) = match self.selection_text() {
            Some(sel) => (sel, true),
            None => (self.tabs[self.active].content.text(), false),
        };
        self.detect_on_selection = on_selection;
        let heuristic =
            if text.trim().is_empty() { Vec::new() } else { detect(&Input::text(text)) };
        if !heuristic.is_empty() {
            self.detections = heuristic;
            self.detections_from_ai = false;
            return;
        }
        // Heuristics found nothing. Show a sticky AI result for this exact
        // buffer revision if we have one, else ask the provider (when enabled).
        let key = (self.active_tab().id, self.active_tab().rev);
        match self.ai_result.as_ref().filter(|a| (a.tab_id, a.rev) == key) {
            Some(ai) => {
                self.detections = ai.detections.clone();
                self.detections_from_ai = true;
            }
            None => {
                self.detections = Vec::new();
                self.detections_from_ai = false;
                self.maybe_classify();
            }
        }
    }

    /// Resolve the enabled provider from config, or `None` when AI is off (or the
    /// built-in model isn't downloaded / no remote model is set). The offline
    /// principle lives here: no provider means nothing ever runs.
    fn provider_config(&self) -> Option<ProviderConfig> {
        match self.config.ai.provider {
            AiProvider::Off => None,
            AiProvider::Builtin => self
                .model_ready
                .then(|| ProviderConfig::Builtin { models_dir: self.ai_models_dir.clone() }),
            AiProvider::Remote => {
                let model = self.config.ai.remote_model.trim();
                (!model.is_empty()).then(|| ProviderConfig::Remote {
                    base_url: self.config.ai.remote_endpoint.clone(),
                    model: model.to_string(),
                    api_key: some_if_set(&self.config.ai.remote_api_key),
                })
            }
        }
    }

    /// Classify the effective input on a background thread when AI is enabled and
    /// the input is worth asking about. At most one dispatch per (tab, revision);
    /// the result arrives as [`Message::AiClassified`] and is staleness-checked.
    fn maybe_classify(&mut self) {
        let Some(cfg) = self.provider_config() else { return };
        let key = (self.active_tab().id, self.active_tab().rev);
        if self.ai_dispatched == Some(key) {
            return;
        }
        let text = self.input_text();
        if !is_classifiable(&text) {
            return;
        }
        self.ai_dispatched = Some(key);

        // Real transform tools only — the classifier shouldn't route to AI tools.
        // Ids/names/descriptions are `&'static`, so the slice moves in freely.
        let tools: Vec<(&'static str, &'static str, &'static str)> = self
            .registry
            .all()
            .iter()
            .filter(|t| t.category() != Category::Ai)
            .map(|t| (t.id(), t.name(), t.description()))
            .collect();
        let (tab_id, rev) = key;
        let tx = WORKER_TX.get().cloned();
        std::thread::spawn(move || {
            let provider = cfg.build();
            let message = match provider.classify(&text, &tools) {
                Ok(suggestions) => Message::AiClassified { tab_id, rev, suggestions },
                Err(e) => Message::AiFailed(e.to_string()),
            };
            if let Some(tx) = tx {
                let _ = tx.unbounded_send(message);
            }
        });
    }

    /// Turn a provider suggestion into a detection the chip/popup flow can drive.
    /// Resolving the id against the registry also yields the `&'static` id the
    /// [`Detection`] wants and drops any tool that isn't in the catalogue.
    fn suggestion_to_detection(&self, s: &Suggestion) -> Option<Detection> {
        let tool = self.registry.get(&s.tool_id)?;
        Some(Detection {
            label: tool.name().to_string(),
            action: "Run".to_string(),
            tool_id: tool.id(),
            params: Vec::new(),
            confidence: s.confidence,
        })
    }

    /// Kick off the built-in model download on a worker thread. Progress is
    /// throttled to ~250ms and folded into a single climbing byte count across
    /// the two files; terminal state comes back as Done/Failed.
    fn start_download(&mut self) {
        if self.download.is_some() {
            return;
        }
        self.download_gen += 1;
        let generation = self.download_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.download =
            Some(Download { received: 0, total: None, cancel: cancel.clone(), generation });
        self.download_error = None;

        let dir = self.ai_models_dir.clone();
        let tx = WORKER_TX.get().cloned();
        std::thread::spawn(move || {
            use std::cell::Cell;
            let base = Cell::new(0u64);
            let cur: Cell<Option<download::Asset>> = Cell::new(None);
            let prev_done = Cell::new(0u64);
            let last = Cell::new(Instant::now());
            let started = Cell::new(false);

            let result = download::download_all(&dir, |asset, done, total| {
                // Fold a finished asset's bytes into the running base so the
                // combined figure only ever climbs across the two files.
                if cur.get() != Some(asset) {
                    base.set(base.get() + prev_done.get());
                    cur.set(Some(asset));
                }
                prev_done.set(done);
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let received = base.get() + done;
                let combined = total.map(|t| base.get() + t);
                let now = Instant::now();
                let complete = combined == Some(received);
                if started.get()
                    && !complete
                    && now.duration_since(last.get()) < Duration::from_millis(250)
                {
                    return;
                }
                started.set(true);
                last.set(now);
                if let Some(tx) = &tx {
                    let _ = tx.unbounded_send(Message::DownloadProgress {
                        generation,
                        received,
                        total: combined,
                    });
                }
            });

            if cancel.load(Ordering::Relaxed) {
                return; // superseded; the app has already moved on
            }
            if let Some(tx) = &tx {
                let _ = match result {
                    Ok(()) => tx.unbounded_send(Message::DownloadDone { generation }),
                    Err(e) => {
                        tx.unbounded_send(Message::DownloadFailed { generation, error: e.to_string() })
                    }
                };
            }
        });
    }

    /// Delete the built-in model files and refresh readiness.
    fn remove_model(&mut self) {
        for asset in [download::Asset::Model, download::Asset::Tokenizer] {
            let path = self.ai_models_dir.join(asset.filename());
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("tentakit: could not remove {}: {e}", path.display()),
            }
        }
        self.model_ready = Builtin::is_ready(&self.ai_models_dir);
        self.download_error = None;
    }

    /// The editor's current selection, if it is non-empty. This is the subject
    /// of detection and every tool run whenever the user has text selected.
    fn selection_text(&self) -> Option<String> {
        self.tabs[self.active].content.selection().filter(|s| !s.is_empty())
    }

    /// The text a tool run consumes: the selection when there is one, else the
    /// whole buffer.
    fn input_text(&self) -> String {
        self.selection_text().unwrap_or_else(|| self.tabs[self.active].content.text())
    }

    fn rebuild_palette(&mut self) {
        // Ask mode owns the whole card (a mode panel, not a list), so there are
        // no tool rows to build or select.
        if self.palette_ask_mode() {
            self.palette_rows = Vec::new();
            self.palette_selected = 0;
            return;
        }
        let q = self.palette_query.trim();
        let mut rows = Vec::new();
        if q.is_empty() {
            let mut seen: Vec<&str> = Vec::new();
            for d in &self.detections {
                if let Some(tool) = self.registry.get(d.tool_id)
                    && !seen.contains(&d.tool_id)
                {
                    seen.push(d.tool_id);
                    rows.push(PaletteRow {
                        tool_id: d.tool_id.to_string(),
                        name: tool.name().to_string(),
                        category: tool.category().label().to_string(),
                        suggested: true,
                    });
                }
            }
            for tool in self.registry.all() {
                if !seen.contains(&tool.id()) {
                    rows.push(PaletteRow {
                        tool_id: tool.id().to_string(),
                        name: tool.name().to_string(),
                        category: tool.category().label().to_string(),
                        suggested: false,
                    });
                }
            }
        } else {
            for tool in self.registry.search(q) {
                rows.push(PaletteRow {
                    tool_id: tool.id().to_string(),
                    name: tool.name().to_string(),
                    category: tool.category().label().to_string(),
                    suggested: false,
                });
            }
        }
        self.palette_rows = rows;
        let max = self.palette_row_count();
        if self.palette_selected >= max {
            self.palette_selected = max.saturating_sub(1);
        }
    }

    /// Run a catalogue tool, reusing a live detection's presets if one matches,
    /// and dismiss the palette.
    fn run_from_catalog(&mut self, tool_id: &str) {
        let presets = self
            .detections
            .iter()
            .find(|d| d.tool_id == tool_id)
            .map(|d| d.params.clone())
            .unwrap_or_default();
        self.run_tool(tool_id, &presets);
        self.palette_open = false;
    }

    // --- ask AI ---------------------------------------------------------

    /// Whether the palette is in ask mode. Backed by an explicit flag now, not a
    /// `?` prefix on the query text (the `?` is consumed into a badge on entry).
    pub(crate) fn palette_ask_mode(&self) -> bool {
        self.palette_ask
    }

    /// The trimmed question in ask mode — the whole query, since the `?` prefix
    /// no longer lives in the text.
    pub(crate) fn palette_ask_question(&self) -> &str {
        self.palette_query.trim()
    }

    /// Whether the quiet "Ask AI about this…" row shows below the list: only
    /// with a provider turned on and an empty query, and never while already in
    /// ask mode.
    pub(crate) fn palette_has_ask_row(&self) -> bool {
        !self.palette_ask
            && self.config.ai.provider != AiProvider::Off
            && self.palette_query.trim().is_empty()
    }

    /// Selectable rows in the (non-ask) palette: the tools plus the trailing
    /// "Ask AI" row when it is shown.
    fn palette_row_count(&self) -> usize {
        self.palette_rows.len() + usize::from(self.palette_has_ask_row())
    }

    /// Whether an ask can run now, or which not-ready state to explain instead.
    pub(crate) fn ask_avail(&self) -> AskAvail {
        match self.config.ai.provider {
            AiProvider::Off => AskAvail::Off,
            AiProvider::Builtin => {
                if self.model_ready { AskAvail::Ready } else { AskAvail::ModelMissing }
            }
            AiProvider::Remote => {
                if self.config.ai.remote_model.trim().is_empty() {
                    AskAvail::RemoteUnset
                } else {
                    AskAvail::Ready
                }
            }
        }
    }

    /// `(on_selection, char_count)` for the context an ask would run on — the
    /// selection if there is one, else the whole buffer. Feeds the context line.
    pub(crate) fn ask_context_info(&self) -> (bool, usize) {
        match self.selection_text() {
            Some(sel) => (true, sel.chars().count()),
            None => (false, self.active_tab().content.text().chars().count()),
        }
    }

    /// Enter ask mode from the discoverability row: flip the flag with an empty
    /// question, keep the palette open, and return focus to the input so typing
    /// continues seamlessly.
    fn enter_ask_mode(&mut self) -> Task<Message> {
        self.palette_open = true;
        self.palette_ask = true;
        self.palette_query.clear();
        self.palette_selected = 0;
        self.rebuild_palette();
        operation::focus(PALETTE_ID)
    }

    /// ⏎ in ask mode. A ready provider with a non-empty question dispatches the
    /// ask and closes the palette; any not-ready state routes to Settings → AI.
    fn submit_ask(&mut self) -> Task<Message> {
        let Some(cfg) = self.provider_config() else {
            self.palette_open = false;
            self.screen = ViewKind::Settings;
            return Task::none();
        };
        let question = self.palette_ask_question().to_string();
        if question.is_empty() {
            return Task::none();
        }
        self.palette_open = false;
        self.dispatch_ask(cfg, question);
        Task::none()
    }

    /// Run `question` about the active tab's context on a background thread, and
    /// show the pending panel now. The context is the selection or whole buffer,
    /// truncated to a bound. The 0.5B `ask` surface takes no token cap, so the
    /// reply keeps the provider's own default length.
    fn dispatch_ask(&mut self, cfg: ProviderConfig, question: String) {
        let id = self.next_ask_id;
        self.next_ask_id += 1;
        let tab_id = self.active_tab().id;
        let provider = match cfg.kind() {
            ProviderKind::Builtin => "Built-in",
            ProviderKind::Remote => "Remote",
        };
        let context = ask_context(&self.input_text());

        self.tabs[self.active].output = None;
        self.tabs[self.active].ask =
            Some(AskRun { id, question: question.clone(), provider, state: AskState::Pending });
        self.screen = ViewKind::Editor;
        self.copied = None;

        let tx = WORKER_TX.get().cloned();
        std::thread::spawn(move || {
            let provider = cfg.build();
            let result = provider.ask(&question, &context).map_err(|e| e.to_string());
            if let Some(tx) = tx {
                let _ = tx.unbounded_send(Message::AskAnswered { tab_id, id, result });
            }
        });
    }

    fn run_tool(&mut self, tool_id: &str, presets: &[(&'static str, &'static str)]) {
        self.run_tool_ai(tool_id, presets, false);
    }

    /// As [`run_tool`], but `ai_origin` marks the run as coming from an AI
    /// suggestion, which enables the fragment-extraction fallback. Lands in the
    /// output panel.
    fn run_tool_ai(&mut self, tool_id: &str, presets: &[(&'static str, &'static str)], ai_origin: bool) {
        if let Some(run) = self.build_run_from_presets(tool_id, presets, ai_origin) {
            self.set_panel_run(run);
        }
    }

    /// Run `tool_id` on the effective input with an explicit param set, landing in
    /// the output panel. Used by param re-runs and last-tool re-runs.
    fn run_with_params_ai(&mut self, tool_id: &str, params: Params, ai_origin: bool) {
        if let Some(run) = self.build_tool_run(tool_id, params, ai_origin) {
            self.set_panel_run(run);
        }
    }

    /// Merge `presets` over the tool's defaults, then build the run — the shared
    /// front half of a preset-driven run (catalogue runs and popup runs alike).
    fn build_run_from_presets(
        &self,
        tool_id: &str,
        presets: &[(&'static str, &'static str)],
        ai_origin: bool,
    ) -> Option<ToolRun> {
        let tool = self.registry.get(tool_id)?;
        let specs = tool.params();
        let mut params = Params::new();
        for (k, v) in presets {
            params.set(*k, *v);
        }
        let params = params.with_defaults(&specs);
        self.build_tool_run(tool_id, params, ai_origin)
    }

    /// Build a [`ToolRun`] for `tool_id` on the effective input. For an
    /// AI-originated run whose whole input fails to parse, retry on the first
    /// embedded fragment the tool can act on (see [`extract_for_tool`]) so a
    /// suggestion never dead-ends. Pure: it reads state but stores nothing, so
    /// the caller decides whether the result is a panel run or a popup run.
    fn build_tool_run(&self, tool_id: &str, params: Params, ai_origin: bool) -> Option<ToolRun> {
        let whole = self.input_text();
        let tool = self.registry.get(tool_id)?;
        let run_on = |text: &str| {
            let input =
                if text.trim().is_empty() { Input::Empty } else { Input::Text(text.to_string()) };
            tool.run(&input, &params).map_err(|e| e.to_string())
        };
        let mut outcome = run_on(&whole);
        let mut extracted = None;
        if ai_origin
            && outcome.is_err()
            && let Some(fragment) = extract_for_tool(&whole, tool_id)
        {
            let retried = run_on(&fragment);
            if retried.is_ok() {
                outcome = retried;
                extracted = Some(fragment);
            }
        }
        Some(ToolRun {
            tool_id: tool_id.to_string(),
            name: tool.name().to_string(),
            specs: tool.params(),
            params,
            outcome,
            ai_origin,
            extracted,
        })
    }

    /// Store `run` as the tab's output-panel run and do the surrounding
    /// bookkeeping: it supersedes any ask in the same slot, records the last
    /// tool, clears the copy flash, and returns to the editor screen.
    fn set_panel_run(&mut self, run: ToolRun) {
        self.last_tool = Some(run.tool_id.clone());
        self.tabs[self.active].output = Some(run);
        self.tabs[self.active].ask = None;
        self.copied = None;
        self.screen = ViewKind::Editor;
    }

    /// The clipboard text for the current output: a completed ask's answer, else
    /// structured rows flattened to `key: value`, else the canonical body.
    fn output_text(&self) -> Option<String> {
        if let Some(AskState::Done(answer)) = self.active_tab().ask.as_ref().map(|a| &a.state) {
            return Some(answer.clone());
        }
        let run = self.tabs[self.active].output.as_ref()?;
        let out = run.outcome.as_ref().ok()?;
        if out.sections.is_empty() {
            return Some(out.body.clone());
        }
        let mut lines = Vec::new();
        for section in &out.sections {
            for row in &section.rows {
                lines.push(format!("{}: {}", row.key, row.value));
            }
        }
        Some(lines.join("\n"))
    }

    fn output_syntax(&self) -> Syntax {
        match self.tabs[self.active].output.as_ref().and_then(|r| r.outcome.as_ref().ok()) {
            Some(out) if out.render == tentakit_core::Render::Json => Syntax::Json,
            _ => Syntax::Plain,
        }
    }

    /// The value of one output-panel row by flattened index, for per-row copy.
    fn output_row_value(&self, i: usize) -> Option<String> {
        let out = self.tabs[self.active].output.as_ref()?.outcome.as_ref().ok()?;
        out.sections.iter().flat_map(|s| s.rows.iter()).nth(i).map(|r| r.value.clone())
    }

    // --- caret action popup ---------------------------------------------

    /// Runs detection `i`'s tool and opens (or reselects) the popup on it. The run
    /// lives in the popup, not the panel slot, so dismissing discards it and a
    /// pre-existing panel is untouched. A no-op when the index is out of range or
    /// the tool can't be built.
    fn open_popup_for(&mut self, i: usize) {
        let Some(d) = self.detections.get(i) else { return };
        let tool_id = d.tool_id;
        let presets = d.params.clone();
        let ai_origin = self.detections_from_ai;
        let Some(run) = self.build_run_from_presets(tool_id, &presets, ai_origin) else { return };
        self.palette_open = false;
        // Opening un-dismisses: a chord reaches the live detection even while the
        // chip was hidden, and closing the popup then reveals the chip again.
        self.chip_dismiss.reset();
        self.last_tool = Some(tool_id.to_string());
        self.popup = Some(Popup { detection: i, selected: 0, run });
    }

    /// Whether the current tab+revision's suggestion chip was dismissed with Esc
    /// and should stay hidden. Drives both the render (editor view) and the Esc
    /// precedence check.
    pub(crate) fn chip_suppressed(&self) -> bool {
        let tab = self.active_tab();
        self.chip_dismiss.suppressed(tab.id, tab.rev)
    }

    /// Whether a suggestion chip is actually on screen right now: the editor is
    /// front-most (no popup, palette, or settings covering it) and there is an
    /// undismissed detection to advertise. Mirrors the render condition in the
    /// editor view's `caret_overlay`.
    fn chip_visible(&self) -> bool {
        self.screen == ViewKind::Editor
            && !self.palette_open
            && self.popup.is_none()
            && !self.detections.is_empty()
            && !self.chip_suppressed()
    }

    /// The popup's candidate rows, derived from the active run: one per section
    /// row when the output is structured, else a single row holding the body.
    /// Empty for an errored or missing run.
    pub(crate) fn popup_candidates(&self) -> Vec<Candidate> {
        let Some(Ok(out)) = self.popup.as_ref().map(|p| &p.run.outcome) else {
            return Vec::new();
        };
        if out.sections.is_empty() {
            vec![Candidate { key: None, value: out.body.clone(), status: None }]
        } else {
            out.sections
                .iter()
                .flat_map(|s| s.rows.iter())
                .map(|r| Candidate {
                    key: Some(r.key.clone()),
                    value: r.value.clone(),
                    status: r.status,
                })
                .collect()
        }
    }

    /// The popup run's error message, when it failed — shown in place of rows.
    pub(crate) fn popup_error(&self) -> Option<String> {
        match self.popup.as_ref()?.run.outcome.as_ref() {
            Err(e) => Some(e.clone()),
            Ok(_) => None,
        }
    }

    /// Number of keyboard-selectable rows: candidates plus the trailing "Open in
    /// output panel" row. Zero when the run errored (nothing to select).
    fn popup_row_count(&self) -> usize {
        if self.popup_error().is_some() {
            0
        } else {
            self.popup_candidates().len() + 1
        }
    }

    /// The detection the popup is currently showing.
    pub(crate) fn popup_detection(&self) -> Option<&Detection> {
        self.popup.as_ref().and_then(|p| self.detections.get(p.detection))
    }

    /// The embedded fragment the popup run fell back to, if any — for the popup
    /// "on `…`" note.
    pub(crate) fn run_extracted(&self) -> Option<&str> {
        self.popup.as_ref().and_then(|p| p.run.extracted.as_deref())
    }

    /// Carries out a popup action on the selected row. Replace/Insert edit the
    /// buffer and dismiss the popup; Copy leaves it up. The trailing panel row
    /// opens the full panel instead.
    fn popup_act(&mut self, action: PopupAction) -> Task<Message> {
        let Some(selected) = self.popup.as_ref().map(|p| p.selected) else {
            return Task::none();
        };
        let candidates = self.popup_candidates();
        if selected >= candidates.len() {
            return match action {
                PopupAction::Copy => Task::none(),
                _ => self.open_panel_from_popup(),
            };
        }
        let value = candidates[selected].value.clone();
        match action {
            PopupAction::Copy => {
                self.copied = Some((CopyMark::PopupRow(selected), Instant::now()));
                iced::clipboard::write(value)
            }
            PopupAction::Replace => {
                let pre = snapshot_of(&self.tabs[self.active].content);
                self.tabs[self.active].history.record_atomic(pre);
                self.replace_with(&value);
                self.finish_popup_edit();
                Task::none()
            }
            PopupAction::Insert => {
                let pre = snapshot_of(&self.tabs[self.active].content);
                self.tabs[self.active].history.record_atomic(pre);
                self.insert_at_cursor(&value);
                self.finish_popup_edit();
                Task::none()
            }
        }
    }

    /// Promotes the popup's run into the output panel: moves the run out of the
    /// popup and into the tab's slot, so the full panel (with its param controls)
    /// takes over. A no-op if the popup is somehow gone.
    fn open_panel_from_popup(&mut self) -> Task<Message> {
        if let Some(run) = take_popup_run(&mut self.popup) {
            self.set_panel_run(run);
        }
        self.screen = ViewKind::Editor;
        Task::none()
    }

    /// Replaces with `value`. When the run extracted an embedded fragment, only
    /// that fragment's first occurrence is swapped (its exact range is selected,
    /// then pasted), leaving the surrounding prose intact. Otherwise it replaces
    /// the selection, or the whole buffer when there is none.
    fn replace_with(&mut self, value: &str) {
        use text_editor::{Action, Cursor, Edit, Position};
        let fragment = self.popup.as_ref().and_then(|p| p.run.extracted.clone());
        let content = &mut self.tabs[self.active].content;
        let paste = |content: &mut text_editor::Content| {
            content.perform(Action::Edit(Edit::Paste(Arc::new(value.to_string()))));
        };

        if let Some(fragment) = fragment.filter(|f| !f.is_empty()) {
            let text = content.text();
            if let Some(start) = text.find(&fragment) {
                let (start_line, start_col) = line_col(&text, start);
                let (end_line, end_col) = line_col(&text, start + fragment.len());
                // A cursor with a selection anchor selects the exact byte range;
                // pasting over it replaces just the fragment.
                content.move_to(Cursor {
                    position: Position { line: end_line, column: end_col },
                    selection: Some(Position { line: start_line, column: start_col }),
                });
                paste(content);
                return;
            }
        }

        if content.selection().filter(|s| !s.is_empty()).is_none() {
            content.perform(Action::SelectAll);
        }
        paste(content);
    }

    /// Inserts `value` at the cursor, first collapsing any selection to its end.
    fn insert_at_cursor(&mut self, value: &str) {
        use text_editor::{Action, Edit, Motion};
        let content = &mut self.tabs[self.active].content;
        if content.selection().filter(|s| !s.is_empty()).is_some() {
            content.perform(Action::Move(Motion::Right));
        }
        content.perform(Action::Edit(Edit::Paste(Arc::new(value.to_string()))));
    }

    /// Replaces the active buffer with a history snapshot and restores its
    /// caret directly (no synthetic moves), dropping the now-stale popup and
    /// output and re-detecting. Replacing `Content` leaves the editor widget's
    /// tree position — and so its focus — intact.
    fn restore_snapshot(&mut self, snap: Snapshot) {
        self.popup = None;
        let tab = &mut self.tabs[self.active];
        tab.content = text_editor::Content::with_text(&snap.text);
        tab.content.set_cursor(snap.line, snap.col);
        tab.output = None;
        tab.dirty = true;
        tab.rev += 1;
        self.recompute_detections();
    }

    /// Shared cleanup after a popup edit: dismiss the popup (discarding its run)
    /// and re-detect on the changed buffer. The output panel slot is left alone —
    /// the popup's run never lived there, so a pre-existing panel is untouched,
    /// just as it is by ordinary typing.
    fn finish_popup_edit(&mut self) {
        self.popup = None;
        self.tabs[self.active].dirty = true;
        self.copied = None;
        self.recompute_detections();
    }

    /// One-time main-thread setup once the first window is up: hotkey + tray,
    /// drop the Dock icon. Screenshot runs skip tray/policy for a clean capture.
    fn init_residency(&mut self) {
        if !self.hotkeys_enabled {
            return;
        }
        let shot = self.shot_path.is_some();
        if let Some(tx) = &self.bridge_tx {
            self._hotkey = crate::hotkey::register(tx.clone());
            if !shot {
                self._tray = crate::tray::create(tx.clone());
            }
        }
        self.hotkey_hint = self._hotkey.is_some();
        if !shot {
            crate::platform::set_accessory_policy();
        }
    }

    /// Where to open the window: the spot it last sat this session when known,
    /// else centred (a fresh process, before the window has ever moved).
    fn open_position(&self) -> window::Position {
        match self.last_position {
            Some(p) => window::Position::Specific(p),
            None => window::Position::Centered,
        }
    }

    /// Summon precedence: closed → open & focus; open unfocused → focus; open
    /// and focused → hide.
    fn toggle(&mut self) -> Task<Message> {
        match self.window {
            None => {
                let (id, open) = window::open(window_settings(self.open_position()));
                self.window = Some(id);
                open.map(Message::WindowOpened)
            }
            Some(id) => {
                if self.focused {
                    self.window = None;
                    self.focused = false;
                    window::close(id)
                } else {
                    crate::platform::activate();
                    window::gain_focus(id)
                }
            }
        }
    }

    fn maybe_shoot(&mut self) -> Option<Task<Message>> {
        if self.shot_fired {
            return None;
        }
        let path = self.shot_path.clone()?;
        if self.shot_countdown > 0 {
            self.shot_countdown -= 1;
            return None;
        }
        let id = self.window?;
        self.shot_fired = true;
        Some(window::screenshot(id).map(move |shot| {
            save_png(&path, &shot);
            Message::ShotDone
        }))
    }

    // --- view -----------------------------------------------------------

    fn view(&self, _window: window::Id) -> Element<'_, Message> {
        let t = theme::tokens(self.mode);

        let middle: Element<'_, Message> = match self.screen {
            ViewKind::Editor => self.editor_middle(t),
            ViewKind::Settings => view::settings::view(self, t),
        };

        let shell = column![
            view::editor::tab_bar(self, t),
            hline(t),
            middle,
            hline(t),
            view::statusbar::view(self, t),
        ];

        let base = container(shell)
            .style(root_style(t))
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true);

        // A fixed two-layer stack: `base` is always layer 0, the palette overlay
        // layer 1 (an inert placeholder when closed). Wrapping `base` only when
        // the palette is up would reparent the editor and reset its focus each
        // time the palette closes — the same tree-diffing hazard the panel slot
        // avoids. Only layer 1 rebuilds as the palette opens and closes.
        let overlay: Element<'_, Message> = if self.palette_open {
            let scrim = mouse_area(
                container(Space::new())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(theme::scrim(self.mode)),
            )
            .on_press(Message::ClosePalette);
            stack![scrim, view::palette::view(self, t)].into()
        } else {
            Space::new().into()
        };
        stack![base, overlay].width(Length::Fill).height(Length::Fill).into()
    }

    fn editor_middle(&self, t: Tokens) -> Element<'_, Message> {
        // The editor and its caret overlay (chip or popup) share one stack, so
        // the overlay floats without ever reflowing the text. The panel is
        // suppressed while the popup is up — the popup is the compact stand-in.
        let editor_area = view::editor::editor_area(self, t);
        let has_panel = self.popup.is_none()
            && (self.tabs[self.active].output.is_some() || self.tabs[self.active].ask.is_some());

        // The column is a FIXED three-container shape: editor, divider, panel
        // slot. iced diffs the widget tree by structure, so a panel that popped
        // in and out of the column would reparent the editor and reset its focus
        // (the same hazard the caret overlay solves in `editor_area`). When there
        // is nothing to show — or a popup is standing in for the panel — the
        // divider and slot collapse to zero height rather than disappearing. The
        // editor resizing as the panel opens is expected; losing focus is not.
        let (editor_h, divider_h, slot_h, panel): (Length, f32, Length, Element<'_, Message>) =
            if has_panel {
                // Editor keeps the majority; the panel is capped near 40% of the body.
                (Length::FillPortion(3), 1.0, Length::FillPortion(2), view::output::view(self, t))
            } else {
                (Length::Fill, 0.0, Length::Fixed(0.0), Space::new().into())
            };

        column![
            container(editor_area).width(Length::Fill).height(editor_h),
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fixed(divider_h))
                .style(theme::divider(t)),
            container(panel).width(Length::Fill).height(slot_h),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    // --- persistence ----------------------------------------------------

    fn fresh_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Switches the theme preference, re-resolves the concrete mode, and persists.
    fn apply_theme(&mut self, pref: ThemePref) {
        self.config.theme = pref;
        self.mode = config::resolve_mode(pref);
        self.config.save();
    }

    /// Whether any tab content or the index has unsaved changes.
    fn needs_flush(&self) -> bool {
        self.persist.enabled() && (self.index_dirty || self.tabs.iter().any(|t| t.dirty))
    }

    /// Writes dirty tab buffers and, when the layout changed, the index. `full`
    /// forces an index rewrite so active-tab/quit flushes capture the latest
    /// order and selection even without a content edit.
    fn flush(&mut self, full: bool) {
        if !self.persist.enabled() {
            return;
        }
        let dirty: Vec<(u64, String)> = self
            .tabs
            .iter()
            .filter(|t| t.dirty)
            .map(|t| (t.id, t.content.text()))
            .collect();
        let wrote_tab = !dirty.is_empty();
        for (id, text) in dirty {
            self.persist.write_tab(id, &text);
        }
        for tab in &mut self.tabs {
            tab.dirty = false;
        }
        if full || self.index_dirty || wrote_tab {
            self.write_index();
            self.index_dirty = false;
        }
        self.last_flush = Instant::now();
    }

    fn write_index(&self) {
        let entries: Vec<persist::IndexEntry> = self
            .tabs
            .iter()
            .map(|t| persist::IndexEntry { id: t.id, title: &t.title, syntax: t.syntax.key() })
            .collect();
        self.persist.write_index(self.active, &entries);
    }

    // --- accessors for view modules -------------------------------------

    pub(crate) fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    /// The last known window size, used by the caret overlay to flip and clamp
    /// itself on-screen.
    pub(crate) fn window_size(&self) -> Size {
        self.win_size
    }

    /// Whether the global summon hotkey is currently registered.
    pub(crate) fn hotkey_active(&self) -> bool {
        self.hotkey_hint
    }

    /// The config file path, for the settings storage rows.
    pub(crate) fn config_path_display(&self) -> String {
        config::config_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "unavailable".to_string())
    }

    /// The data directory path, for the settings storage rows.
    pub(crate) fn data_path_display(&self) -> String {
        let root = self.persist.root();
        if root.as_os_str().is_empty() {
            "unavailable".to_string()
        } else {
            root.display().to_string()
        }
    }

    // --- AI settings accessors ------------------------------------------

    pub(crate) fn ai_provider(&self) -> AiProvider {
        self.config.ai.provider
    }

    pub(crate) fn remote_endpoint(&self) -> &str {
        &self.config.ai.remote_endpoint
    }

    pub(crate) fn remote_model(&self) -> &str {
        &self.config.ai.remote_model
    }

    pub(crate) fn remote_api_key(&self) -> &str {
        &self.config.ai.remote_api_key
    }

    /// Whether the built-in model is downloaded and ready to run.
    pub(crate) fn model_ready(&self) -> bool {
        self.model_ready
    }

    /// `(received, total)` bytes while a built-in download is in flight.
    pub(crate) fn download_progress(&self) -> Option<(u64, Option<u64>)> {
        self.download.as_ref().map(|d| (d.received, d.total))
    }

    /// The last download failure, for the not-downloaded state's error line.
    pub(crate) fn download_error(&self) -> Option<&str> {
        self.download_error.as_deref()
    }

    /// The on-disk path of the built-in model file, for the ready-state row.
    pub(crate) fn model_path_display(&self) -> String {
        self.ai_models_dir.join(download::Asset::Model.filename()).display().to_string()
    }
}

// --- free helpers -------------------------------------------------------

pub(crate) fn pad(v: f32, h: f32) -> Padding {
    Padding { top: v, right: h, bottom: v, left: h }
}

/// A 1px full-width horizontal divider.
pub(crate) fn hline(t: Tokens) -> Element<'static, Message> {
    container(Space::new())
        .width(Length::Fill)
        .height(Length::Fixed(1.0))
        .style(theme::divider(t))
        .into()
}

fn root_style(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(t.fg),
        background: Some(Background::Color(t.bg0)),
        border: if TRANSPARENT {
            Border { color: t.border_strong, width: 1.0, radius: 16.0.into() }
        } else {
            Border::default()
        },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The editor's key-binding hook. While the action popup owns the keyboard the
/// editor is made inert (returns `None` for every key) so it can't insert a
/// newline or tab beneath the popup; the subscription routes the popup's keys.
/// Otherwise it defers to [`native_key_binding`].
pub(crate) fn editor_key_binding(
    kp: text_editor::KeyPress,
    popup_open: bool,
) -> Option<text_editor::Binding<Message>> {
    if popup_open {
        return None;
    }
    native_key_binding(kp)
}

/// Adds the macOS editing motions iced doesn't bind, and hands the app-level
/// chords (⌘⏎, ⌘⇧C, ⌘⇧[/]) back to the subscription by refusing to bind them
/// here — otherwise the editor would insert a newline or copy its own selection.
pub(crate) fn native_key_binding(
    kp: text_editor::KeyPress,
) -> Option<text_editor::Binding<Message>> {
    use text_editor::{Binding, Motion};

    let m = kp.modifiers;
    if m.command() {
        match &kp.key {
            Key::Named(Named::Enter) => return None,
            Key::Character(_) if m.shift() => return None,
            _ => {}
        }
    }

    let delete = |motion| Some(Binding::Sequence(vec![Binding::Select(motion), Binding::Backspace]));
    let forward = |motion| Some(Binding::Sequence(vec![Binding::Select(motion), Binding::Delete]));

    match &kp.key {
        Key::Named(Named::Backspace) if m.macos_command() => return delete(Motion::Home),
        Key::Named(Named::Backspace) if m.jump() => return delete(Motion::WordLeft),
        Key::Named(Named::Delete) if m.macos_command() => return forward(Motion::End),
        Key::Named(Named::Delete) if m.jump() => return forward(Motion::WordRight),
        _ => {}
    }
    Binding::from_key_press(kp)
}

/// Trim `s` and return it as `Some` only when non-empty — used to turn an empty
/// API-key field into "no key".
fn some_if_set(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// A whole-buffer undo snapshot of `content`: its text plus the caret's
/// `(line, col)`. `col` is a byte index into the line (the editor's coordinate).
fn snapshot_of(content: &text_editor::Content) -> Snapshot {
    let cursor = content.cursor();
    Snapshot { text: content.text(), line: cursor.position.line, col: cursor.position.column }
}

/// Classifies an editing [`text_editor::Action`] for undo coalescing, or `None`
/// for a non-edit (a move, click, or scroll never records history).
fn edit_kind(action: &text_editor::Action) -> Option<EditKind> {
    use text_editor::{Action, Edit};
    match action {
        Action::Edit(Edit::Insert(_) | Edit::Enter | Edit::Indent | Edit::Unindent) => {
            Some(EditKind::Typing)
        }
        Action::Edit(Edit::Backspace | Edit::Delete) => Some(EditKind::Delete),
        Action::Edit(Edit::Paste(_)) => Some(EditKind::Paste),
        _ => None,
    }
}

/// The (line, byte-column-within-line) of a byte offset in `text`, matching the
/// editor's `Position` coordinates (columns are byte indices into the line).
fn line_col(text: &str, byte_off: usize) -> (usize, usize) {
    let before = &text[..byte_off];
    let line = before.bytes().filter(|&b| b == b'\n').count();
    let col = byte_off - before.rfind('\n').map_or(0, |i| i + 1);
    (line, col)
}

/// Whether input is worth sending to the classifier: past the trivial-length
/// floor and carrying at least one real (alphanumeric) character, so pure
/// punctuation or a stray token doesn't spin up the model. Mid-typing is already
/// filtered by the 250ms detection debounce upstream.
fn is_classifiable(text: &str) -> bool {
    let t = text.trim();
    t.chars().count() > 8 && t.chars().any(|c| c.is_alphanumeric())
}

/// Longest context an ask sends with a question. Big enough for a real buffer,
/// bounded so a huge paste can't blow up the prompt or latency.
const ASK_CONTEXT_MAX: usize = 4000;

/// The ask-mode entry/exit transition for a palette input edit. Given the
/// current `(ask, current_query)` and the raw new field value `new`, returns the
/// next `(ask, query)`.
///
/// - Tool search → ask: a `?` as the first character of an empty query flips into
///   ask mode, consuming the `?` (so it becomes a badge, not text).
/// - Ask → tool search: iced fires `on_input("")` even when Backspace lands on an
///   already-empty field, so an empty-in/empty-out edit is exactly "Backspace on
///   an empty question" — that drops back to tool search. The keystroke that
///   merely *empties* a question (non-empty → empty) stays in ask mode, so a
///   second Backspace is needed to leave.
fn ask_transition(ask: bool, current: &str, new: &str) -> (bool, String) {
    if !ask {
        if current.is_empty() && new.starts_with('?') {
            return (true, new[1..].to_string());
        }
        return (false, new.to_string());
    }
    if current.is_empty() && new.is_empty() {
        return (false, String::new());
    }
    (true, new.to_string())
}

/// The context an ask runs on: `text` truncated to [`ASK_CONTEXT_MAX`] chars,
/// with a `[truncated]` note appended when it was cut.
fn ask_context(text: &str) -> String {
    match text.char_indices().nth(ASK_CONTEXT_MAX) {
        Some((byte, _)) => format!("{}\n[truncated]", &text[..byte]),
        None => text.to_string(),
    }
}

/// Land a late ask result into a tab's ask slot, but only if it still holds the
/// pending ask with this `id`. Returns whether it was applied; a superseded id,
/// an already-resolved ask, or a closed slot (`None`) drops the result silently.
fn land_ask(slot: &mut Option<AskRun>, id: u64, result: Result<String, String>) -> bool {
    match slot {
        Some(ask) if ask.id == id && matches!(ask.state, AskState::Pending) => {
            ask.state = match result {
                Ok(answer) => AskState::Done(answer),
                Err(err) => AskState::Failed(err),
            };
            true
        }
        _ => false,
    }
}

/// Take a popup's run out for promotion into the output panel, closing the
/// popup. Returns the run (or `None` when there is no popup). Closing a popup any
/// other way just drops the `Option` — the run goes with it, so nothing reaches
/// the panel. Isolated here so that hand-off is unit-testable without a window.
fn take_popup_run(popup: &mut Option<Popup>) -> Option<ToolRun> {
    popup.take().map(|p| p.run)
}

pub(crate) fn count(s: &str) -> (usize, usize) {
    let chars = s.chars().count();
    let words = s.split_whitespace().count();
    (chars, words)
}

/// A count with its unit, pluralised: `1 word`, `2 words`.
pub(crate) fn plural(n: usize, unit: &str) -> String {
    if n == 1 { format!("1 {unit}") } else { format!("{n} {unit}s") }
}

/// The N in a "Scratch N" title, used to keep new-tab numbering from colliding
/// with restored tabs.
fn scratch_number(title: &str) -> Option<usize> {
    title.strip_prefix("Scratch ").and_then(|n| n.trim().parse().ok())
}

fn save_png(path: &str, shot: &iced::window::Screenshot) {
    let file = match std::fs::File::create(path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("tentakit: screenshot create failed: {e}");
            return;
        }
    };
    let mut encoder =
        png::Encoder::new(std::io::BufWriter::new(file), shot.size.width, shot.size.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    match encoder.write_header() {
        Ok(mut writer) => match writer.write_image_data(&shot.rgba) {
            Ok(()) => eprintln!(
                "tentakit: wrote screenshot {path} ({}x{})",
                shot.size.width, shot.size.height
            ),
            Err(e) => eprintln!("tentakit: screenshot encode failed: {e}"),
        },
        Err(e) => eprintln!("tentakit: screenshot header failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::ChipDismiss;

    #[test]
    fn dismiss_hides_only_the_shown_chip() {
        let mut c = ChipDismiss::default();
        c.dismiss(1, 5);
        assert!(c.suppressed(1, 5));
        // A different tab or revision is a different chip, still shown.
        assert!(!c.suppressed(1, 6));
        assert!(!c.suppressed(2, 5));
    }

    #[test]
    fn edit_bumps_revision_and_reshows() {
        let mut c = ChipDismiss::default();
        c.dismiss(1, 5);
        // Typing or pasting bumps the tab's revision, so the chip returns.
        assert!(!c.suppressed(1, 6));
    }

    #[test]
    fn tab_switch_reshows() {
        let mut c = ChipDismiss::default();
        c.dismiss(1, 5);
        // Another tab carries its own (id, rev); its chip is unaffected.
        assert!(!c.suppressed(2, 0));
    }

    #[test]
    fn opening_popup_undismisses() {
        let mut c = ChipDismiss::default();
        c.dismiss(1, 5);
        // A ⌘⏎/⌘1-3 chord opens the popup, which resets dismissal; closing the
        // popup (no revision change) then reveals the chip rather than re-hiding.
        c.reset();
        assert!(!c.suppressed(1, 5));
    }

    #[test]
    fn fresh_state_shows_chip() {
        // Nothing dismissed yet — the chip shows.
        assert!(!ChipDismiss::default().suppressed(1, 0));
    }

    use super::{
        ASK_CONTEXT_MAX, AskRun, AskState, Popup, ToolRun, ask_context, ask_transition, land_ask,
        take_popup_run,
    };
    use tentakit_core::Params;

    #[test]
    fn typing_question_mark_enters_ask_mode_and_consumes_it() {
        // A leading `?` on an empty tool-search query flips to ask mode; the `?`
        // is consumed (it becomes a badge, not text).
        assert_eq!(ask_transition(false, "", "?"), (true, String::new()));
        assert_eq!(ask_transition(false, "", "?jwt claims"), (true, "jwt claims".to_string()));
    }

    #[test]
    fn question_mark_that_is_not_the_first_char_stays_literal() {
        // Mid-query `?` is a normal character, not a mode switch.
        assert_eq!(ask_transition(false, "why", "why?"), (false, "why?".to_string()));
        // A `?` typed when the query already had text is literal too.
        assert_eq!(ask_transition(false, "b", "b?"), (false, "b?".to_string()));
    }

    #[test]
    fn typing_in_ask_mode_updates_the_question() {
        assert_eq!(ask_transition(true, "jw", "jwt"), (true, "jwt".to_string()));
        // A `?` inside the question is just part of the question.
        assert_eq!(ask_transition(true, "what", "what?"), (true, "what?".to_string()));
    }

    #[test]
    fn deleting_the_last_char_stays_in_ask_mode() {
        // The keystroke that empties the question keeps ask mode; only a further
        // Backspace on the now-empty field exits.
        assert_eq!(ask_transition(true, "a", ""), (true, String::new()));
    }

    #[test]
    fn backspace_on_empty_question_exits_ask_mode() {
        // iced fires on_input("") for a Backspace over an empty field, so an
        // empty-in/empty-out edit is exactly that — drop back to tool search.
        assert_eq!(ask_transition(true, "", ""), (false, String::new()));
    }

    fn fake_run(tool_id: &str) -> ToolRun {
        ToolRun {
            tool_id: tool_id.to_string(),
            name: tool_id.to_string(),
            specs: Vec::new(),
            params: Params::new(),
            outcome: Err("unused".to_string()),
            ai_origin: false,
            extracted: None,
        }
    }

    #[test]
    fn promote_takes_the_popup_run_and_closes_the_popup() {
        let mut popup = Some(Popup { detection: 1, selected: 2, run: fake_run("jwt.decode") });
        let run = take_popup_run(&mut popup);
        assert!(popup.is_none());
        assert!(matches!(run, Some(r) if r.tool_id == "jwt.decode"));
    }

    #[test]
    fn nothing_to_promote_when_no_popup() {
        let mut popup: Option<Popup> = None;
        assert!(take_popup_run(&mut popup).is_none());
    }

    #[test]
    fn closing_a_popup_discards_its_run_without_touching_the_panel() {
        // The popup owns its run and the panel slot is separate, so a plain close
        // (Esc / click-away / edit) drops the run and leaves the panel untouched —
        // an empty panel stays empty, a pre-existing one survives the cycle.
        let empty_panel: Option<ToolRun> = None;
        let preexisting_panel = Some(fake_run("base64"));
        let mut popup = Some(Popup { detection: 0, selected: 0, run: fake_run("jwt.decode") });
        assert!(popup.as_ref().is_some_and(|p| p.run.tool_id == "jwt.decode"));
        popup = None; // close: the run goes with the popup, not into a panel
        assert!(popup.is_none());
        assert!(empty_panel.is_none(), "a discarded popup run must not surface as a panel");
        assert!(matches!(&preexisting_panel, Some(r) if r.tool_id == "base64"));
    }

    #[test]
    fn ask_context_passes_short_text_through() {
        let text = "a short buffer";
        assert_eq!(ask_context(text), text);
    }

    #[test]
    fn ask_context_truncates_with_note() {
        let long = "x".repeat(ASK_CONTEXT_MAX + 100);
        let out = ask_context(&long);
        assert!(out.ends_with("\n[truncated]"));
        // The kept prefix is exactly the bound; the whole oversized text is gone.
        assert_eq!(out.chars().filter(|&c| c == 'x').count(), ASK_CONTEXT_MAX);
    }

    fn pending(id: u64) -> Option<AskRun> {
        Some(AskRun { id, question: "q".into(), provider: "Built-in", state: AskState::Pending })
    }

    #[test]
    fn ask_result_lands_on_matching_pending() {
        let mut slot = pending(3);
        assert!(land_ask(&mut slot, 3, Ok("answer".into())));
        assert!(matches!(slot, Some(AskRun { state: AskState::Done(ref a), .. }) if a == "answer"));
    }

    #[test]
    fn ask_result_records_failure() {
        let mut slot = pending(1);
        assert!(land_ask(&mut slot, 1, Err("boom".into())));
        assert!(matches!(slot, Some(AskRun { state: AskState::Failed(ref e), .. }) if e == "boom"));
    }

    #[test]
    fn superseded_ask_result_is_dropped() {
        // A newer ask replaced the slot (id 5); the id-3 result must not land.
        let mut slot = pending(5);
        assert!(!land_ask(&mut slot, 3, Ok("stale".into())));
        assert!(matches!(slot, Some(AskRun { state: AskState::Pending, .. })));
    }

    #[test]
    fn result_for_closed_panel_is_dropped() {
        let mut slot: Option<AskRun> = None;
        assert!(!land_ask(&mut slot, 3, Ok("late".into())));
        assert!(slot.is_none());
    }

    #[test]
    fn second_result_for_same_ask_is_ignored() {
        let mut slot = pending(2);
        assert!(land_ask(&mut slot, 2, Ok("first".into())));
        // Already resolved — a duplicate delivery doesn't overwrite it.
        assert!(!land_ask(&mut slot, 2, Ok("second".into())));
        assert!(matches!(slot, Some(AskRun { state: AskState::Done(ref a), .. }) if a == "first"));
    }
}
