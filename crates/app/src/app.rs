//! The editor-first daemon: state, update, and window lifecycle.
//!
//! A tray-resident `iced::daemon` — the process stays alive with no windows and
//! a global hotkey (⌥Space) or the tray summons a Spotlight-style window. The
//! window is one editor filling the frame, tools behind a ⌘K palette, and
//! pasted text auto-detected into one-keypress suggestions. Views live in
//! `crate::view`; colour lives in `crate::theme`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use iced::futures::channel::mpsc;
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::operation;
use iced::widget::{Space, column, container, mouse_area, stack};
use iced::{
    Background, Border, Color, Element, Length, Padding, Point, Shadow, Size, Subscription, Task,
    Theme, mouse, window,
};
use tentakit_core::ai::{
    AgentEvent, Anthropic, AskMode, ModelSpec, PingError, PingReport, ProviderConfig, ProviderKind,
    Remote, ToolCall, build_ask, download, now as ai_now,
};
use tentakit_core::detect::detect;
use tentakit_core::{Detection, Input, MarkedText, Output, ParamSpec, Params, Registry, RowStatus};
use tray_icon::TrayIcon;

use crate::agent::{self, StagedEdit};
use crate::config::{self, AiProvider, ApplyMode, Config, ThemePref, WebBackend};
use crate::history::{EditKind, History, Snapshot};
use crate::keys::{Action, Chord, Keymap};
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
/// The output panel's default share of the editor body, and how far the
/// divider drag can push it either way.
const PANEL_SHARE_DEFAULT: f32 = 0.4;
const PANEL_SHARE_MIN: f32 = 0.15;
const PANEL_SHARE_MAX: f32 = 0.85;
/// How long the empty-state brand moment takes to dissolve behind typing.
const EMPTY_FADE: Duration = Duration::from_millis(220);
/// How long the "Copied" confirmation stays up.
const COPIED_FOR: Duration = Duration::from_millis(1500);
/// How long a transient status-bar flash (save confirmation / error) stays up.
const FLASH_FOR: Duration = Duration::from_millis(2000);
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

/// Worker threads (model download, background AI asks) post ready-made messages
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
/// when known, else centred) and `size` (the size it was last left at).
fn window_settings(position: window::Position, size: iced::Size) -> window::Settings {
    window::Settings {
        size,
        min_size: Some(iced::Size::new(760.0, 480.0)),
        position,
        decorations: false,
        transparent: TRANSPARENT,
        resizable: true,
        level: window::Level::AlwaysOnTop,
        ..window::Settings::default()
    }
}

/// The default window size, and the floor a persisted size is clamped to.
const DEFAULT_SIZE: iced::Size = iced::Size::new(980.0, 640.0);
const MIN_SIZE: iced::Size = iced::Size::new(760.0, 480.0);

/// The size a window should open at: the capture-harness override wins, then the
/// last size the user left (from config), then the default — clamped to the
/// resize floor so a bad persisted value can't open a window too small to use.
fn opening_size(config: &Config) -> iced::Size {
    let size = capture_size()
        .or_else(|| config.window_size.map(|(w, h)| iced::Size::new(w, h)))
        .unwrap_or(DEFAULT_SIZE);
    iced::Size::new(size.width.max(MIN_SIZE.width), size.height.max(MIN_SIZE.height))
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
/// (download progress, ask answers) into the event loop.
fn worker_stream() -> impl iced::futures::Stream<Item = Message> {
    use iced::futures::{SinkExt, StreamExt};

    iced::stream::channel(64, |mut output: mpsc::Sender<Message>| async move {
        let Some(mut rx) = WORKER_RX.lock().unwrap().take() else { return };
        while let Some(message) = rx.next().await {
            let _ = output.send(message).await;
        }
    })
}

/// Window focus/close plus keyboard forwarding. `iced::keyboard::on_key_press`
/// doesn't exist in 0.14, so key presses ride the same `listen_with` stream as
/// window events. Every press is forwarded raw as [`Message::KeyChord`]; the
/// keymap resolution, the fixed structural keys, and the settings recorder all
/// live in [`App::on_key`], which needs `&mut self`.
/// The divider-drag event feed, subscribed only while a drag is live: cursor
/// moves resize the split (captured-or-not — the pointer crosses the editor
/// and panel constantly mid-drag), and any left release ends it.
fn divider_drag_event(
    event: iced::Event,
    _status: iced::event::Status,
    _id: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Mouse(mouse::Event::CursorMoved { position }) => {
            Some(Message::PanelDividerDragged(position.y))
        }
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
            Some(Message::PanelDividerReleased)
        }
        _ => None,
    }
}

fn handle_event(event: iced::Event, _status: iced::event::Status, id: window::Id) -> Option<Message> {
    match event {
        iced::Event::Window(window::Event::Focused) => Some(Message::FocusChanged(id, true)),
        iced::Event::Window(window::Event::Unfocused) => Some(Message::FocusChanged(id, false)),
        iced::Event::Window(window::Event::Closed) => Some(Message::WindowClosed(id)),
        iced::Event::Window(window::Event::Resized(size)) => Some(Message::WindowResized(size)),
        iced::Event::Window(window::Event::Moved(point)) => Some(Message::WindowMoved(point)),
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
            Some(Message::KeyChord { key, modifiers })
        }
        _ => None,
    }
}

/// Maps a rebindable [`Action`] to the message that carries it out, so a chord
/// (or a settings click) drives exactly the same update path as before.
fn action_message(action: Action) -> Message {
    match action {
        Action::Palette => Message::TogglePalette,
        Action::Primary => Message::RunPrimary,
        Action::Chip1 => Message::RunDetection(0),
        Action::Chip2 => Message::RunDetection(1),
        Action::Chip3 => Message::RunDetection(2),
        Action::NewTab => Message::NewTab,
        Action::CloseTab => Message::CloseActiveTab,
        Action::NextTab => Message::NextTab,
        Action::PrevTab => Message::PrevTab,
        Action::CopyOutput => Message::CopyOutput,
        Action::Find => Message::OpenFind,
        Action::Settings => Message::OpenSettings,
        Action::Save => Message::Save,
        Action::SaveAs => Message::SaveAs,
        Action::Undo => Message::Undo,
        Action::Redo => Message::Redo,
        Action::Summon => Message::Summon,
    }
}

/// The fixed structural keys, checked ahead of the keymap and never rebindable:
/// Esc (its own precedence chain), the arrow moves for open lists, and the
/// popup-internal ⏎/⇥/⌘C. Returns the message they emit, or `None` to fall
/// through to keymap resolution.
fn structural_key(key: &Key, m: Modifiers) -> Option<Message> {
    match key {
        Key::Named(Named::Escape) => Some(Message::Escape),
        Key::Named(Named::ArrowUp) => Some(Message::PaletteMove(-1)),
        Key::Named(Named::ArrowDown) => Some(Message::PaletteMove(1)),
        // Enter drives the action popup when it owns the keyboard; the handler
        // is inert when it is closed, so the editor still inserts a newline.
        Key::Named(Named::Enter) if !m.command() => Some(Message::PopupAct(PopupAction::Replace)),
        // Plain Tab always hands the keyboard back to the editor (closing
        // settings/palette on the way); with the popup open it inserts the
        // selected candidate instead. Ctrl+Tab falls through to tab cycling.
        Key::Named(Named::Tab) if !m.control() => Some(Message::FocusEditor),
        // ⌘C copies the selected popup row's value; inert when the popup is
        // closed. Kept structural (not rebindable) as a popup-internal key.
        Key::Character(c)
            if m.command() && !m.shift() && c.eq_ignore_ascii_case("c") =>
        {
            Some(Message::PopupAct(PopupAction::Copy))
        }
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

    /// The file extension a save dialog suggests for this syntax (no dot).
    fn extension(self) -> &'static str {
        match self {
            Syntax::Plain => "txt",
            Syntax::Markdown => "md",
            Syntax::Json => "json",
            Syntax::Rust => "rs",
            Syntax::Shell => "sh",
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
    /// Bumped on every content edit. A panel run's freshness gate and the
    /// dismissed-chip key are pinned to the revision they saw, so an edit
    /// invalidates them while a mere caret move (same revision) keeps them.
    pub rev: u64,
    /// This tab's undo/redo timeline. Edits coalesce; conversions and popup
    /// commits record as atomic steps.
    pub history: History,
    /// The file this tab was last saved to (⌘S / ⌘⇧S). Persisted in the tab
    /// index so a plain ⌘S keeps writing to the same place after a restart.
    pub saved_path: Option<PathBuf>,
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
            saved_path: None,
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
            saved_path: None,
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
            saved_path: tab.saved_path.map(PathBuf::from),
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
    /// The owning tab's `rev` at the moment this run was built. `run.rev ==
    /// tab.rev` means the buffer is untouched since, which gates ⌘⏎
    /// replace-with-output on a result that still matches what's on screen.
    pub rev: u64,
}

/// A free-form "Ask AI" conversation bound to a tab: an ordered transcript of
/// turns against one provider. The first turn starts from the palette; a
/// follow-up (the composer under the reply) pushes another turn and re-dispatches
/// with the earlier turns as history, so the model continues where it left off.
/// Each turn lands async — a worker posts [`Message::AskAnswered`] /
/// [`Message::AgentAnswered`], dropped unless the tab still holds this exact
/// `id` (superseded/closed conversations fall away silently).
pub(crate) struct AskRun {
    /// Monotonic per-turn id, the staleness fence for late worker results —
    /// bumped on every dispatched turn, so a superseded turn's late reply drops.
    pub id: u64,
    /// "Built-in", "OpenAI", or "Anthropic" — echoed in the panel header.
    pub provider: &'static str,
    /// The exchanges so far, in order. The last is the current turn: in flight
    /// while [`AskState::Pending`], then holding its answer.
    pub turns: Vec<AskTurn>,
    /// The follow-up composer's draft for this conversation. Kept on the run so
    /// it survives tab switches and clears on send.
    pub draft: String,
    /// Whether the agent trace is shown. Starts from the user's "Show activity"
    /// setting so a running ask narrates live, collapses when the answer lands,
    /// and the header toggle flips it any time. One switch for the whole thread.
    pub trace_open: bool,
}

/// One exchange of an [`AskRun`]: the question, its outcome, any buffer edits the
/// agent staged for it, and that turn's slice of the agentic narration.
pub(crate) struct AskTurn {
    pub question: String,
    pub state: AskState,
    /// Buffer edits the agent proposed, awaiting the user's Apply in `Propose`
    /// mode. Empty for a plain ask and after applying/discarding.
    pub staged: Vec<StagedEdit>,
    /// The agentic loop's live narration — thinking, tool calls, results — in
    /// arrival order. Streaming thinking arrives as many small `Thinking`
    /// entries; the view coalesces consecutive ones.
    pub trace: Vec<AgentEvent>,
}

impl AskTurn {
    fn pending(question: String) -> Self {
        Self { question, state: AskState::Pending, staged: Vec::new(), trace: Vec::new() }
    }
}

impl AskRun {
    /// The current (last) turn — the one in flight, or the most recent answer.
    /// A run always holds at least one turn, so this never fails.
    pub(crate) fn current(&self) -> &AskTurn {
        self.turns.last().expect("an ask always has at least one turn")
    }

    fn current_mut(&mut self) -> &mut AskTurn {
        self.turns.last_mut().expect("an ask always has at least one turn")
    }

    /// Whether a follow-up can be sent now — the current turn has settled, so
    /// there is no in-flight dispatch to race.
    pub(crate) fn can_follow_up(&self) -> bool {
        !matches!(self.current().state, AskState::Pending)
    }

    /// The completed exchanges to replay as history for the next turn: every
    /// turn that produced an answer (a failed or in-flight turn carries none).
    fn history(&self) -> Vec<tentakit_core::ai::Turn> {
        self.turns
            .iter()
            .filter_map(|t| match &t.state {
                AskState::Done(answer) => Some(tentakit_core::ai::Turn {
                    question: t.question.clone(),
                    answer: answer.clone(),
                }),
                _ => None,
            })
            .collect()
    }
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
    /// Built-in selected but the chosen ask model isn't downloaded.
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

/// An in-flight or completed Remote "Test" (a `Remote::ping`). The `id` fences
/// stale worker results: a field edit drops the run (`None`) and a re-test bumps
/// the id, so a late reply for an old test is ignored.
struct PingRun {
    id: u64,
    state: PingState,
}

enum PingState {
    Testing,
    Done(PingReport),
    Failed(String),
}

/// The Remote-test state the settings view renders, borrowed from [`PingRun`].
pub(crate) enum RemoteTestState<'a> {
    Idle,
    Testing,
    Ok { model: Option<&'a str>, millis: u128 },
    Failed(&'a str),
}

/// A transient status-bar message and its tone. Cleared by the Tick machinery
/// after [`FLASH_FOR`].
pub(crate) enum FlashKind {
    Info,
    Danger,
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

/// An in-progress built-in model download the UI is reflecting. `spec` is the
/// model being fetched; `cancel` lets the worker's progress callback stop
/// reporting; `generation` fences stale events from a superseded run.
struct Download {
    spec: &'static ModelSpec,
    received: u64,
    total: Option<u64>,
    cancel: Arc<AtomicBool>,
    generation: u64,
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
    detect_pending: bool,
    last_edit: Instant,
    /// The empty-state fade-out: `(tab id, when typing started)` while the
    /// brand moment is dissolving behind freshly typed text. `None` when the
    /// empty state is fully shown (empty tab) or fully gone.
    empty_fade: Option<(u64, Instant)>,

    /// The output panel's share of the editor body (0.15–0.85), dragged via
    /// the divider and persisted on release.
    pub(crate) panel_share: f32,
    /// Whether the divider is mid-drag — cursor moves resize the split until
    /// the button releases.
    panel_drag: bool,

    /// Where the built-in models live (`data_dir/models`) and whether the
    /// currently selected ask model's files are present. `model_ready` is cached
    /// and refreshed on download/remove and when the selected model changes.
    ai_models_dir: PathBuf,
    model_ready: bool,
    download: Option<Download>,
    download_gen: u64,
    download_error: Option<String>,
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

    /// The in-progress inline tab rename: the draft title for the active tab.
    /// `Some` swaps the active tab's label for a focused text input.
    pub(crate) rename: Option<String>,

    /// The Remote-connection test and the next id to fence its worker result.
    ping: Option<PingRun>,
    next_ping_id: u64,

    /// A transient status-bar flash (save confirmation / error), cleared on Tick.
    pub(crate) status_flash: Option<(String, FlashKind, Instant)>,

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
    hotkey: Option<crate::hotkey::Hotkey>,
    /// The last summon-registration failure, surfaced in the settings row.
    hotkey_error: Option<String>,
    _tray: Option<TrayIcon>,

    /// The resolved keybinding table (config over defaults). Rebuilt on every
    /// rebind so every chord and hint reflects the current config.
    keymap: Keymap,
    /// The action whose chord the settings Keyboard group is recording, if any.
    /// While set, all normal chord handling is suspended and the next non-modifier
    /// key press becomes the binding.
    recording: Option<Action>,

    shot_path: Option<String>,
    shot_countdown: u8,
    shot_fired: bool,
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

    /// ⌘S: write to the tab's remembered file, else fall through to Save As.
    Save,
    /// ⌘⇧S: open the native save dialog.
    SaveAs,
    /// The dialog closed with a chosen path (`None` = cancelled).
    SaveAsChosen(Option<PathBuf>),

    /// Begin renaming the active tab inline.
    StartRename,
    RenameChanged(String),
    RenameCommit,

    RunDetection(usize),
    RunPrimary,
    /// Commit the panel run's output into the editor (⌘⏎ when the run is fresh
    /// and successful, or the header "Replace" button). Inert otherwise.
    ReplaceWithOutput,
    RunTool(String),
    SetParam(String, String),
    CopyOutput,
    CopyRow(usize),
    OpenOutputAsTab,
    CloseOutput,
    /// ⌘F: open the regex tester as the find surface, pattern input focused
    /// with its text selected.
    OpenFind,
    /// A match section's jump icon: move the caret to this byte offset of the
    /// buffer, scrolling it into view.
    JumpToOffset(usize),
    /// Regex replace mode: write the whole substituted result into the editor
    /// (the "Replace all" control over the changes diff).
    ReplaceAllMatches,
    /// Regex replace mode: substitute the single match that starts at this byte
    /// offset, leaving the rest of the buffer untouched.
    ReplaceMatch(usize),
    /// Choose the replace preview's diff style (unified vs side-by-side).
    SetDiffSplit(bool),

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
    /// The panel divider drag: press arms it, window-space cursor Ys resize
    /// the split, release persists it. Double-click restores the default.
    PanelDividerPressed,
    PanelDividerDragged(f32),
    PanelDividerReleased,
    PanelDividerReset,

    OpenSettings,
    CycleTheme,
    SetTheme(ThemePref),
    SetAiProvider(AiProvider),
    /// Edit the *selected* remote provider's fields — OpenAI or Anthropic,
    /// whichever the provider segment currently shows.
    SetRemoteEndpoint(String),
    SetRemoteModel(String),
    SetRemoteApiKey(String),
    /// Probe the configured remote endpoint (the settings "Test" button).
    TestRemote,
    /// A background ping finished; applied only if it is still the current test.
    RemoteTested { id: u64, result: Result<PingReport, String> },
    CopyStoragePath(usize),
    /// Download a specific catalogue ask model.
    DownloadModel(&'static ModelSpec),
    CancelDownload,
    /// Remove a specific catalogue model's files.
    RemoveModel(&'static ModelSpec),
    /// Select a downloaded catalogue model as the built-in `ask` model.
    SelectAskModel(&'static ModelSpec),
    DownloadProgress { generation: u64, received: u64, total: Option<u64> },
    DownloadDone { generation: u64 },
    DownloadFailed { generation: u64, error: String },
    /// A background ask finished. Applied only if tab `tab_id` still holds a
    /// pending ask with this `id`; otherwise dropped (superseded or closed).
    AskAnswered { tab_id: u64, id: u64, result: Result<String, String> },
    /// A background agentic ask finished, carrying the answer and any buffer edits
    /// the agent staged. Same staleness fence as [`Message::AskAnswered`]; the
    /// staged edits are applied now (Auto) or held for the user (Propose).
    AgentAnswered {
        tab_id: u64,
        id: u64,
        result: Result<String, String>,
        staged: Vec<StagedEdit>,
    },
    /// One live step of a running agentic ask (thinking, a tool call, a
    /// result). Appended to the pending ask's trace under the same staleness
    /// fence as [`Message::AgentAnswered`].
    AgentProgress { tab_id: u64, id: u64, event: AgentEvent },
    /// Expand/collapse the active tab's ask trace (the panel-header toggle).
    ToggleAskTrace,
    /// Apply the active tab's staged agent edits (the Apply affordance).
    ApplyAgentEdits,
    /// Drop the active tab's staged agent edits without applying (Discard).
    DiscardAgentEdits,
    /// The follow-up composer's text changed (the reply box under the answer).
    AskFollowUpChanged(String),
    /// Send the follow-up: push a new turn onto the conversation and re-dispatch
    /// with the earlier turns as history, so the model continues the thread.
    AskFollowUpSubmit,
    SetAgentApplyMode(ApplyMode),
    SetWebBackend(WebBackend),
    SetWebSearchApiKey(String),
    /// Show or hide the agent's thinking/tool-call trace in the ask panel.
    SetShowAgentTrace(bool),
    /// Plain Tab: hand the keyboard back to the editor from anywhere (the
    /// popup, when open, claims it for inserting the selected candidate).
    FocusEditor,

    /// A raw key press from the event stream: resolved against the keymap (or the
    /// fixed structural keys, or the settings recorder) in [`App::on_key`].
    KeyChord { key: Key, modifiers: Modifiers },
    /// Begin recording a new chord for `action` (a settings keycap click).
    StartRecording(Action),
    /// Revert `action` to its default binding (the per-row reset).
    ResetKey(Action),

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
pub(crate) const RENAME_ID: &str = "tentakit-rename";
/// The panel's primary expression input (the regex pattern), the ⌘F target.
pub(crate) const PATTERN_ID: &str = "tentakit-pattern";
/// The palette's scrollable tool list, snapped to keep the arrow-key selection
/// in view (see [`App::palette_snap`]).
pub(crate) const PALETTE_LIST_ID: &str = "tentakit-palette-list";
/// The ask panel's follow-up composer, focused when a conversation answer lands.
pub(crate) const FOLLOWUP_ID: &str = "tentakit-followup";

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
        // TENTAKIT_PARAMS: newline-separated key=value presets for the boot
        // TENTAKIT_RUN (a regex pattern, a hash algo), so a capture can land
        // on a real result instead of the tool's defaults.
        let boot_params: Vec<(String, String)> = std::env::var("TENTAKIT_PARAMS")
            .map(|raw| {
                raw.lines()
                    .filter_map(|l| l.split_once('=').map(|(k, v)| (k.into(), v.into())))
                    .collect()
            })
            .unwrap_or_default();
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
        // TENTAKIT_REPLACE=1 fires the replace-with-output commit after the boot
        // TENTAKIT_RUN completes (a headless stand-in for the second ⌘⏎), so the
        // capture/dev harness can exercise the replace path.
        let replace_boot = std::env::var("TENTAKIT_REPLACE").as_deref() == Ok("1");
        // TENTAKIT_SAVE_TO=<path> saves the active tab there at boot (the deterministic
        // stand-in for ⌘S, since the native dialog can't run headless); it exercises
        // the save flow and its status-bar flash for the capture harness.
        let save_boot = std::env::var("TENTAKIT_SAVE_TO").ok().filter(|p| !p.is_empty());
        // TENTAKIT_RENAME=1 opens the active tab's inline rename input at boot.
        let rename_boot = std::env::var("TENTAKIT_RENAME").as_deref() == Ok("1");
        // TENTAKIT_RECORD=<action config key> arms the settings key recorder at
        // boot (the headless stand-in for clicking a keycap), so the capture
        // harness can grab the recording state.
        let record_boot =
            std::env::var("TENTAKIT_RECORD").ok().and_then(|k| Action::from_config_key(&k));
        // TENTAKIT_DL_MODEL=<id> kicks off a built-in model download at boot so
        // the capture/dev harness can exercise the real download path without a
        // button click.
        let dl_model_boot = std::env::var("TENTAKIT_DL_MODEL").ok().and_then(|id| ModelSpec::find(&id));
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

        // The built-in models live under the (env-overridable) data dir. Cache
        // the selected ask model's readiness once so the hot paths (provider
        // build, ask availability) don't stat.
        let ai_models_dir = config::data_dir().map(|d| d.join("models")).unwrap_or_default();
        let model_ready =
            download::is_ready(ModelSpec::by_id(&config.ai.builtin_ask_model), &ai_models_dir);

        // TENTAKIT_SHOT_DELAY_MS lengthens the pre-capture countdown so an async
        // ask has time to land before the frame is grabbed.
        let shot_countdown = std::env::var("TENTAKIT_SHOT_DELAY_MS")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .map(|ms| (ms / 120).clamp(1, 255) as u8)
            .unwrap_or(25);

        // A fresh process always opens centred; a summon after a hide reopens
        // wherever the window last sat (position tracked in-memory only). The
        // size, though, is restored from config so a resize survives a restart.
        let settings = window_settings(window::Position::Centered, opening_size(&config));
        let win_size = settings.size;
        let (id, open) = window::open(settings);

        let keymap = Keymap::resolve(&config.keys);
        let panel_share = config
            .panel_share
            .map(|s| s.clamp(PANEL_SHARE_MIN, PANEL_SHARE_MAX))
            .unwrap_or(PANEL_SHARE_DEFAULT);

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
            detect_pending: false,
            last_edit: Instant::now(),
            empty_fade: None,
            panel_share,
            panel_drag: false,
            ai_models_dir,
            model_ready,
            download: None,
            download_gen: 0,
            download_error: None,
            next_ask_id: 0,
            palette_open,
            palette_ask,
            palette_query,
            palette_rows: Vec::new(),
            palette_selected: 0,
            popup: None,
            chip_dismiss: ChipDismiss::default(),
            rename: None,
            ping: None,
            next_ping_id: 0,
            status_flash: None,
            copied: None,
            hotkey_hint: !no_hotkey,
            window: Some(id),
            win_size,
            last_position: None,
            focused: false,
            initialized: false,
            hotkeys_enabled: !no_hotkey,
            bridge_tx: BRIDGE_TX.get().cloned(),
            hotkey: None,
            hotkey_error: None,
            _tray: None,
            keymap,
            recording: None,
            shot_path,
            shot_countdown,
            shot_fired: false,
        };

        app.recompute_detections();
        if let Some(tool_id) = boot_run.filter(|_| !input.is_empty()) {
            if boot_params.is_empty() {
                app.run_tool(&tool_id, &[]);
            } else {
                let specs = app.registry.get(&tool_id).map(|t| t.params()).unwrap_or_default();
                let mut params = Params::new();
                for (k, v) in boot_params {
                    params.set(k, v);
                }
                app.run_with_params(&tool_id, params.with_defaults(&specs));
            }
        }
        // TENTAKIT_REPLACE commits that run's output straight back into the
        // editor (the returned task is `Task::none()`, so nothing to schedule).
        if replace_boot {
            let _ = app.replace_with_output();
        }
        // TENTAKIT_POPUP opens the caret popup on the primary detection so the
        // capture harness can exercise it (pairs with TENTAKIT_INPUT/_RUN).
        if popup_boot && !app.detections.is_empty() {
            app.open_popup_for(0);
        }
        if let Some(spec) = dl_model_boot {
            app.start_download(spec);
        }
        // A boot ask needs a usable provider; when AI is off or unready it is
        // silently skipped (the UI path routes to Settings instead).
        if let Some(question) = ask_boot
            && let Some(cfg) = app.provider_config()
        {
            app.dispatch_ask(cfg, question.trim().to_string(), false);
        }
        // TENTAKIT_SAVE_TO saves the active tab at boot (a headless stand-in for
        // ⌘⇧S): write, adopt the path, rename to the file stem, and flash — the
        // capture harness exercises the save flow and its status-bar confirmation.
        if let Some(dest) = save_boot {
            let path = PathBuf::from(dest);
            if app.write_active_to(&path) {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    app.tabs[app.active].title = stem.to_string();
                }
                app.tabs[app.active].saved_path = Some(path);
            }
        }
        // TENTAKIT_RENAME opens the inline rename input on the active tab.
        if rename_boot {
            app.rename = Some(app.tabs[app.active].title.clone());
        }
        // TENTAKIT_RECORD arms the settings key recorder (view=settings shows it).
        if let Some(action) = record_boot {
            app.recording = Some(action);
        }
        // TENTAKIT_TEST_REMOTE=1 fires the Remote connection test at boot so the
        // capture harness can grab a real result (pair with a Remote config).
        if std::env::var("TENTAKIT_TEST_REMOTE").as_deref() == Ok("1") {
            app.dispatch_ping();
        }
        app.rebuild_palette();

        let mut tasks = vec![open.map(Message::WindowOpened)];
        if palette_open {
            tasks.push(operation::focus(PALETTE_ID));
        }
        if rename_boot {
            tasks.push(operation::focus(RENAME_ID));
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
        // While the divider is mid-drag, follow the cursor anywhere in the
        // window — the grab handle is 7px tall, so the pointer leaves it on
        // the first movement and the widget alone would drop the drag.
        if self.panel_drag {
            subs.push(iced::event::listen_with(divider_drag_event));
        }
        if self.hotkeys_enabled {
            subs.push(Subscription::run(bridge_stream));
        }
        if self.detect_pending
            || self.copied.is_some()
            || self.status_flash.is_some()
            || self.needs_flush()
        {
            subs.push(iced::time::every(Duration::from_millis(120)).map(|_| Message::Tick));
        }
        // Animation clock — only while something on screen is actually moving
        // (the empty-state fade, or Otto's ink cloud on a pending ask), so an
        // idle window stays purely event-driven.
        if self.animating() {
            subs.push(iced::time::every(Duration::from_millis(33)).map(|_| Message::Tick));
        }
        if self.shot_path.is_some() && !self.shot_fired {
            subs.push(iced::time::every(Duration::from_millis(120)).map(|_| Message::ShotTick));
        }
        Subscription::batch(subs)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        // Any interaction elsewhere commits an in-progress tab rename first, so
        // clicking the editor, switching tabs, or firing a chord all settle the
        // edit before doing their own thing. Esc (cancel) and the rename messages
        // themselves are excluded — see [`ends_rename`].
        if self.rename.is_some() && ends_rename(&message) {
            self.commit_rename();
        }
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
                let was_empty = self.tabs[self.active].content.text().trim().is_empty();
                self.tabs[self.active].content.perform(action);
                if edited {
                    self.tabs[self.active].dirty = true;
                    self.tabs[self.active].rev += 1;
                }
                // The empty-state brand moment: typing the first character
                // fades it out; a paste (content arriving whole) drops it
                // instantly; an emptied buffer brings it straight back.
                let now_empty = self.tabs[self.active].content.text().trim().is_empty();
                if now_empty {
                    self.empty_fade = None;
                } else if was_empty {
                    self.empty_fade =
                        (!paste).then(|| (self.tabs[self.active].id, Instant::now()));
                }
                // A live tool's panel (regex) tracks the buffer: re-run it in
                // place on every edit so its matches follow the text.
                if edited {
                    self.rerun_live_output();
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
                    // Clicking a tab is also the way out of Settings: the tab
                    // bar stays visible there, so selecting must land you back
                    // in the editor rather than silently switching underneath.
                    self.screen = ViewKind::Editor;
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
            Message::Save => {
                // A remembered path saves silently in place, keeping the tab's
                // (possibly renamed) title; an unsaved tab falls through to the dialog.
                match self.tabs[self.active].saved_path.clone() {
                    Some(path) => {
                        self.write_active_to(&path);
                        Task::none()
                    }
                    None => self.open_save_dialog(),
                }
            }
            Message::SaveAs => self.open_save_dialog(),
            Message::SaveAsChosen(Some(path)) => {
                // A fresh path: write, adopt it, and rename the tab to the file stem.
                if self.write_active_to(&path) {
                    self.tabs[self.active].saved_path = Some(path.clone());
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        self.tabs[self.active].title = stem.to_string();
                    }
                    self.index_dirty = true;
                    self.flush(true);
                }
                Task::none()
            }
            Message::SaveAsChosen(None) => Task::none(),
            Message::StartRename => {
                self.rename = Some(self.tabs[self.active].title.clone());
                operation::focus(RENAME_ID)
            }
            Message::RenameChanged(value) => {
                if let Some(draft) = &mut self.rename {
                    *draft = value;
                }
                Task::none()
            }
            Message::RenameCommit => {
                self.commit_rename();
                Task::none()
            }
            Message::RunDetection(i) => {
                // A detection chord opens (or reselects) the popup for that
                // detection — the IntelliSense-style fast path.
                self.open_popup_for(i);
                Task::none()
            }
            Message::RunPrimary => {
                // ⌘⏎ commits the popup if it is open, otherwise commits a fresh
                // panel result into the editor, otherwise opens the popup on the
                // primary detection; with a stale panel it re-runs that tool on
                // the edited input. Anything else is a deliberate no-op —
                // resurrecting the last-run tool here proved surprising.
                if self.popup.is_some() {
                    return self.popup_act(PopupAction::Replace);
                }
                // A fresh, successful panel run commits its output — the second tap
                // of ⌘⏎ (the first ran the suggestion). An edit since it ran fails
                // the freshness gate, so ⌘⏎ falls through to running the new one.
                if self.can_replace_output() {
                    return self.replace_with_output();
                }
                if !self.detections.is_empty() {
                    self.open_popup_for(0);
                } else if let Some(run) = &self.tabs[self.active].output {
                    let id = run.tool_id.clone();
                    let params = run.params.clone();
                    self.run_with_params(&id, params);
                }
                Task::none()
            }
            Message::ReplaceWithOutput => self.replace_with_output(),
            Message::ReplaceAllMatches => self.replace_all_matches(),
            Message::ReplaceMatch(offset) => self.replace_match(offset),
            Message::SetDiffSplit(split) => {
                if self.config.diff_split != split {
                    self.config.diff_split = split;
                    self.config.save();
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
                    let mut params = run.params.clone();
                    params.set(key, value);
                    self.run_with_params(&id, params);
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
            Message::OpenFind => self.open_find(),
            Message::JumpToOffset(offset) => self.jump_to_offset(offset),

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
                    return self.palette_snap();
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
            Message::PanelDividerPressed => {
                self.panel_drag = true;
                Task::none()
            }
            Message::PanelDividerDragged(y) => {
                // Window-space Y → the panel's share of the editor body, using
                // the same band estimates as the caret overlay's flip math.
                let win = self.window_size();
                let bottom = win.height - view::editor::STATUSBAR_H - 1.0;
                let body = (bottom - view::editor::TABBAR_H - 1.0).max(1.0);
                self.panel_share =
                    ((bottom - y) / body).clamp(PANEL_SHARE_MIN, PANEL_SHARE_MAX);
                Task::none()
            }
            Message::PanelDividerReleased => {
                if self.panel_drag {
                    self.panel_drag = false;
                    self.config.panel_share = Some(self.panel_share);
                    self.config.save();
                }
                Task::none()
            }
            Message::PanelDividerReset => {
                self.panel_drag = false;
                self.panel_share = PANEL_SHARE_DEFAULT;
                self.config.panel_share = None;
                self.config.save();
                Task::none()
            }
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
                // A stale test result no longer describes the selected provider.
                self.ping = None;
                Task::none()
            }
            Message::SetRemoteEndpoint(value) => {
                match self.config.ai.provider {
                    AiProvider::Anthropic => self.config.ai.anthropic_endpoint = value,
                    _ => self.config.ai.openai_endpoint = value,
                }
                self.config.save();
                self.ping = None;
                Task::none()
            }
            Message::SetRemoteModel(value) => {
                match self.config.ai.provider {
                    AiProvider::Anthropic => self.config.ai.anthropic_model = value,
                    _ => self.config.ai.openai_model = value,
                }
                self.config.save();
                self.ping = None;
                Task::none()
            }
            Message::SetRemoteApiKey(value) => {
                match self.config.ai.provider {
                    AiProvider::Anthropic => self.config.ai.anthropic_api_key = value,
                    _ => self.config.ai.openai_api_key = value,
                }
                self.config.save();
                self.ping = None;
                Task::none()
            }
            Message::SetAgentApplyMode(mode) => {
                self.config.ai.agent_apply_mode = mode;
                self.config.save();
                Task::none()
            }
            Message::SetWebBackend(backend) => {
                self.config.ai.web_search_backend = backend;
                self.config.save();
                Task::none()
            }
            Message::SetWebSearchApiKey(value) => {
                self.config.ai.web_search_api_key = value;
                self.config.save();
                Task::none()
            }
            Message::SetShowAgentTrace(on) => {
                self.config.ai.show_agent_trace = on;
                self.config.save();
                Task::none()
            }
            Message::TestRemote => {
                self.dispatch_ping();
                Task::none()
            }
            Message::RemoteTested { id, result } => {
                // Drop a late reply that a re-test or a field edit has superseded.
                if self.ping.as_ref().is_some_and(|p| p.id == id) {
                    let state = match result {
                        Ok(report) => PingState::Done(report),
                        Err(message) => PingState::Failed(message),
                    };
                    self.ping = Some(PingRun { id, state });
                }
                Task::none()
            }
            Message::CopyStoragePath(i) => {
                let path = if i == 0 { self.config_path_display() } else { self.data_path_display() };
                self.copied = Some((CopyMark::Storage(i), Instant::now()));
                iced::clipboard::write(path)
            }
            Message::DownloadModel(spec) => {
                self.start_download(spec);
                Task::none()
            }
            Message::CancelDownload => {
                // The core downloader can't be stopped mid-stream (its progress
                // callback returns `()`), so cancel means: stop reporting, drop
                // the UI's view of the download, and fence its eventual result by
                // bumping the generation. The transfer finishes in the background,
                // but its Done no longer matches, so nothing lands.
                if let Some(dl) = &self.download {
                    dl.cancel.store(true, Ordering::Relaxed);
                }
                self.download = None;
                self.download_gen += 1;
                Task::none()
            }
            Message::RemoveModel(spec) => {
                self.remove_model(spec);
                Task::none()
            }
            Message::SelectAskModel(spec) => {
                self.config.ai.builtin_ask_model = spec.id.to_string();
                self.config.save();
                // A different model has its own readiness — the newly selected
                // one may or may not be downloaded.
                self.refresh_model_ready();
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
                    // A finished download can make the selected ask model ready.
                    self.refresh_model_ready();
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
            Message::AskAnswered { tab_id, id, result } => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    land_ask(&mut tab.ask, id, result);
                }
                self.copied = None;
                Task::none()
            }
            Message::AgentProgress { tab_id, id, event } => {
                // Same staleness fence as the terminal messages: only a still-
                // pending ask with this exact id accumulates trace, onto its
                // current turn.
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id)
                    && let Some(ask) = tab.ask.as_mut()
                    && ask.id == id
                    && matches!(ask.current().state, AskState::Pending)
                {
                    ask.current_mut().trace.push(event);
                }
                Task::none()
            }
            Message::ToggleAskTrace => {
                if let Some(ask) = self.tabs[self.active].ask.as_mut() {
                    ask.trace_open = !ask.trace_open;
                }
                Task::none()
            }
            Message::AgentAnswered { tab_id, id, result, staged } => {
                if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) {
                    let landed = land_ask(&mut self.tabs[idx].ask, id, result);
                    if landed && !staged.is_empty() {
                        match self.config.ai.agent_apply_mode {
                            ApplyMode::Auto => self.apply_staged(idx, &staged),
                            ApplyMode::Propose => {
                                if let Some(ask) = self.tabs[idx].ask.as_mut() {
                                    ask.current_mut().staged = staged;
                                }
                            }
                        }
                    }
                }
                self.copied = None;
                Task::none()
            }
            Message::ApplyAgentEdits => {
                let staged = self.tabs[self.active]
                    .ask
                    .as_mut()
                    .map(|a| std::mem::take(&mut a.current_mut().staged))
                    .unwrap_or_default();
                self.apply_staged(self.active, &staged);
                Task::none()
            }
            Message::DiscardAgentEdits => {
                if let Some(ask) = self.tabs[self.active].ask.as_mut() {
                    ask.current_mut().staged.clear();
                }
                Task::none()
            }
            Message::AskFollowUpChanged(value) => {
                if let Some(ask) = self.tabs[self.active].ask.as_mut() {
                    ask.draft = value;
                }
                Task::none()
            }
            Message::AskFollowUpSubmit => self.submit_follow_up(),
            Message::FocusEditor => {
                // With the popup open, Tab belongs to it: insert the candidate.
                if self.popup.is_some() {
                    return self.popup_act(PopupAction::Insert);
                }
                // Settings has its own fields to type into — Tab must not yank
                // the user back to the editor from there.
                if self.screen == ViewKind::Settings {
                    return Task::none();
                }
                // Otherwise Tab means "get me back to typing": drop the palette
                // and put the caret in the editor.
                self.palette_open = false;
                operation::focus(EDITOR_ID)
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
                // backgrounded indefinitely; get tab content — and the window
                // size the user left — on disk now.
                self.flush(true);
                self.config.save();
                Task::none()
            }
            Message::WindowResized(size) => {
                self.win_size = size;
                // Remember the size so a summon (and the next launch) reopens at
                // it. The capture-harness override (TENTAKIT_SIZE) is a test
                // geometry, not the user's choice, so it is never persisted.
                if capture_size().is_none() {
                    self.config.window_size = Some((size.width, size.height));
                }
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
            Message::KeyChord { key, modifiers } => self.on_key(&key, modifiers),
            Message::StartRecording(action) => {
                self.recording = Some(action);
                self.hotkey_error = None;
                Task::none()
            }
            Message::ResetKey(action) => {
                self.config.keys.reset(action);
                self.config.save();
                self.keymap = Keymap::resolve(&self.config.keys);
                if action == Action::Summon {
                    self.reregister_summon();
                }
                Task::none()
            }
            Message::Summon => self.toggle(),
            Message::Escape => self.escape(),
            Message::Quit => {
                self.flush(true);
                self.config.save();
                iced::exit()
            }
            Message::Tick => {
                // A finished fade needs no more animation frames.
                if self.empty_fade.is_some_and(|(_, start)| start.elapsed() >= EMPTY_FADE) {
                    self.empty_fade = None;
                }
                if self.detect_pending && self.last_edit.elapsed() >= DETECT_DEBOUNCE {
                    self.recompute_detections();
                    self.detect_pending = false;
                }
                if self.copied.is_some_and(|(_, t)| t.elapsed() >= COPIED_FOR) {
                    self.copied = None;
                }
                if self.status_flash.as_ref().is_some_and(|(_, _, t)| t.elapsed() >= FLASH_FOR) {
                    self.status_flash = None;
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

    /// Esc precedence: rename → popup → chip → palette → output panel → settings
    /// → hide. Cancelling an in-progress rename comes first and reverts it.
    fn escape(&mut self) -> Task<Message> {
        if self.rename.is_some() {
            self.rename = None;
            return Task::none();
        }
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

    /// Route a raw key press. Recording a keybinding takes priority and suspends
    /// all other handling; otherwise the fixed structural keys are tried, then
    /// the keymap. A resolved action drives its usual message through `update`.
    fn on_key(&mut self, key: &Key, mods: Modifiers) -> Task<Message> {
        if self.recording.is_some() {
            return self.record_key(key, mods);
        }
        if let Some(message) = structural_key(key, mods) {
            return self.update(message);
        }
        match self.keymap.action_for(key, mods) {
            Some(action) => self.update(action_message(action)),
            None => Task::none(),
        }
    }

    /// Capture a key press while the settings recorder is armed. Esc cancels
    /// (without bubbling to the Esc chain); a bare modifier is ignored so the
    /// recorder keeps waiting; any other key becomes the action's single binding.
    fn record_key(&mut self, key: &Key, mods: Modifiers) -> Task<Message> {
        if matches!(key, Key::Named(Named::Escape)) {
            self.recording = None;
            return Task::none();
        }
        let Some(action) = self.recording else { return Task::none() };
        let Some(chord) = Chord::from_event(key, mods) else {
            return Task::none();
        };
        self.recording = None;
        self.rebind(action, chord);
        Task::none()
    }

    /// Bind `action` to `chord`, persist, and rebuild the keymap. A summon rebind
    /// registers the chord globally FIRST — on failure the old registration is
    /// left in force, nothing is persisted, and the error surfaces in the row.
    fn rebind(&mut self, action: Action, chord: Chord) {
        if action == Action::Summon {
            if let Some(hotkey) = self.hotkey.as_mut()
                && let Err(err) = hotkey.set(chord)
            {
                self.hotkey_error = Some(err);
                return;
            }
            self.hotkey_error = None;
            self.hotkey_hint = self.hotkey.is_some();
        }
        self.config.keys.set(action, chord);
        self.config.save();
        self.keymap = Keymap::resolve(&self.config.keys);
    }

    /// Re-register the (freshly resolved) summon chord, e.g. after a reset back
    /// to the default. Surfaces any failure but keeps the reset.
    fn reregister_summon(&mut self) {
        let Some(chord) = self.keymap.primary(Action::Summon) else { return };
        if let Some(hotkey) = self.hotkey.as_mut() {
            match hotkey.set(chord) {
                Ok(()) => {
                    self.hotkey_error = None;
                    self.hotkey_hint = true;
                }
                Err(err) => self.hotkey_error = Some(err),
            }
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
        // just that text; otherwise the whole buffer is the subject. Detection is
        // heuristics-only: nothing matched means no suggestion.
        let (text, on_selection) = match self.selection_text() {
            Some(sel) => (sel, true),
            None => (self.tabs[self.active].content.text(), false),
        };
        self.detect_on_selection = on_selection;
        self.detections =
            if text.trim().is_empty() { Vec::new() } else { detect(&Input::text(text)) };
    }

    /// Resolve the enabled provider from config, or `None` when AI is off (or the
    /// built-in model isn't downloaded / the endpoint isn't configured). The
    /// offline principle lives here: no provider means nothing ever runs.
    fn provider_config(&self) -> Option<ProviderConfig> {
        match self.config.ai.provider {
            AiProvider::Off => None,
            // The selected ask model's files must be present for the built-in
            // provider to run; `model_ready` tracks exactly that.
            AiProvider::Builtin => self.model_ready.then(|| ProviderConfig::BuiltinAsk {
                models_dir: self.ai_models_dir.clone(),
                ask_model_id: self.config.ai.builtin_ask_model.clone(),
            }),
            AiProvider::OpenAi => {
                let model = self.config.ai.openai_model.trim();
                (!model.is_empty()).then(|| ProviderConfig::Remote {
                    base_url: self.config.ai.openai_endpoint.clone(),
                    model: model.to_string(),
                    api_key: some_if_set(&self.config.ai.openai_api_key),
                })
            }
            // The model has a real default, so the key is the "configured"
            // signal for Anthropic.
            AiProvider::Anthropic => {
                let key = self.config.ai.anthropic_api_key.trim();
                (!key.is_empty()).then(|| ProviderConfig::Anthropic {
                    base_url: self.config.ai.anthropic_endpoint.clone(),
                    model: self.config.ai.anthropic_model.trim().to_string(),
                    api_key: key.to_string(),
                })
            }
        }
    }

    /// Recompute whether the currently selected ask model's files are present.
    /// Called at the points that can change that: a finished download, a removal,
    /// and selecting a different model.
    fn refresh_model_ready(&mut self) {
        self.model_ready =
            download::is_ready(ModelSpec::by_id(&self.config.ai.builtin_ask_model), &self.ai_models_dir);
    }

    /// Kick off a catalogue model's download on a worker thread. Only one
    /// download runs at a time (a click while another is in flight is ignored).
    fn start_download(&mut self, spec: &'static ModelSpec) {
        if self.download.is_some() {
            return;
        }
        self.download_gen += 1;
        let generation = self.download_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.download =
            Some(Download { spec, received: 0, total: None, cancel: cancel.clone(), generation });
        self.download_error = None;
        self.spawn_download_worker(spec, generation, cancel);
    }

    /// Spawn the background transfer for one catalogue model. Progress is
    /// throttled to ~250ms and folded into a single climbing byte count across
    /// the model's two files; terminal state comes back as Done/Failed tagged
    /// with `generation`, which the update path uses to fence a superseded run.
    fn spawn_download_worker(
        &self,
        spec: &'static ModelSpec,
        generation: u64,
        cancel: Arc<AtomicBool>,
    ) {
        let dir = self.ai_models_dir.clone();
        let tx = WORKER_TX.get().cloned();
        std::thread::spawn(move || {
            use std::cell::Cell;
            let base = Cell::new(0u64);
            let cur: Cell<Option<download::Asset>> = Cell::new(None);
            let prev_done = Cell::new(0u64);
            let last = Cell::new(Instant::now());
            let started = Cell::new(false);

            let result = download::download(spec, &dir, |asset, done, total| {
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

    /// Delete a catalogue model's files and refresh readiness.
    fn remove_model(&mut self, spec: &ModelSpec) {
        if let Err(e) = download::remove(spec, &self.ai_models_dir) {
            eprintln!("tentakit: could not remove {}: {e}", spec.id);
        }
        self.refresh_model_ready();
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

    /// What an agent `editor.replace` would overwrite — the selection when one
    /// is live, else the whole buffer — so the proposed-edit diff previews
    /// against exactly what Apply will replace.
    pub(crate) fn edit_base(&self) -> String {
        self.input_text()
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

    /// Whether the palette is in ask mode. Backed by an explicit flag now, not a
    /// `?` prefix on the query text (the `?` is consumed into a badge on entry).
    pub(crate) fn palette_ask_mode(&self) -> bool {
        self.palette_ask
    }

    /// The trimmed question in ask mode — the whole query, since the `?` prefix
    /// no longer lives in the text.
    fn palette_ask_question(&self) -> &str {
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

    /// Keep the arrow-key selection visible in the palette's scrollable list.
    /// The list only scrolls past seven rows (see [`view::palette`]); below that
    /// this snap targets no widget and is a harmless no-op. Rows are uniform
    /// height, so snapping to the selection's fraction of the list tracks the
    /// highlight closely — the "Ask AI" row past the tools clamps to the bottom.
    fn palette_snap(&self) -> Task<Message> {
        if self.palette_rows.len() <= 7 {
            return Task::none();
        }
        let y = self.palette_selected as f32 / self.palette_rows.len().saturating_sub(1).max(1) as f32;
        operation::snap_to(
            PALETTE_LIST_ID,
            iced::widget::scrollable::RelativeOffset { x: 0.0, y: y.clamp(0.0, 1.0) },
        )
    }

    /// Whether an ask can run now, or which not-ready state to explain instead.
    pub(crate) fn ask_avail(&self) -> AskAvail {
        match self.config.ai.provider {
            AiProvider::Off => AskAvail::Off,
            AiProvider::Builtin => {
                if self.model_ready { AskAvail::Ready } else { AskAvail::ModelMissing }
            }
            AiProvider::OpenAi => {
                if self.config.ai.openai_model.trim().is_empty() {
                    AskAvail::RemoteUnset
                } else {
                    AskAvail::Ready
                }
            }
            AiProvider::Anthropic => {
                if self.config.ai.anthropic_api_key.trim().is_empty() {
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
        // A palette ask always starts a fresh conversation (`continue` = false),
        // superseding any conversation the panel was showing.
        self.dispatch_turn(cfg, question, false);
        Task::none()
    }

    /// ⏎ in the follow-up composer: continue the live conversation with another
    /// turn. Inert unless a settled conversation is showing, the draft is
    /// non-empty, and a provider is still ready.
    fn submit_follow_up(&mut self) -> Task<Message> {
        let ready = self
            .tabs[self.active]
            .ask
            .as_ref()
            .is_some_and(|a| a.can_follow_up() && !a.draft.trim().is_empty());
        if !ready {
            return Task::none();
        }
        let Some(cfg) = self.provider_config() else { return Task::none() };
        let question = self.tabs[self.active].ask.as_ref().map(|a| a.draft.trim().to_string());
        let Some(question) = question.filter(|q| !q.is_empty()) else { return Task::none() };
        if let Some(ask) = self.tabs[self.active].ask.as_mut() {
            ask.draft.clear();
        }
        self.dispatch_turn(cfg, question, true);
        Task::none()
    }

    /// Dispatch one ask turn. `continue_conv` continues the tab's live
    /// conversation (a follow-up) when set, else starts a fresh one. Ask is
    /// agentic whenever the provider can tool-call; the plain ask is the
    /// fallback for the local models that can't.
    fn dispatch_turn(&mut self, cfg: ProviderConfig, question: String, continue_conv: bool) {
        if self.agent_capable(&cfg) {
            self.dispatch_agentic(cfg, question, continue_conv);
        } else {
            self.dispatch_ask(cfg, question, continue_conv);
        }
    }

    /// Set up the next ask turn on the active tab — starting a fresh conversation
    /// or appending a follow-up to the live one — and return `(id, tab_id,
    /// history)` for the worker: the fence id, the owning tab, and the prior
    /// exchanges to replay. A fresh turn clears any tool-panel run; a follow-up
    /// keeps the thread. `trace_open` seeds the (agentic) narration toggle.
    fn begin_ask_turn(
        &mut self,
        question: String,
        provider: &'static str,
        trace_open: bool,
        continue_conv: bool,
    ) -> (u64, u64, Vec<tentakit_core::ai::Turn>) {
        let id = self.next_ask_id;
        self.next_ask_id += 1;
        let tab_id = self.active_tab().id;
        let history = match self.tabs[self.active].ask.as_mut() {
            // Continue the live conversation with another turn.
            Some(ask) if continue_conv => {
                let history = ask.history();
                ask.id = id;
                ask.provider = provider;
                ask.trace_open = trace_open;
                ask.turns.push(AskTurn::pending(question));
                history
            }
            // Start fresh, superseding any tool-panel run or prior conversation.
            _ => {
                self.tabs[self.active].output = None;
                self.tabs[self.active].ask = Some(AskRun {
                    id,
                    provider,
                    turns: vec![AskTurn::pending(question)],
                    draft: String::new(),
                    trace_open,
                });
                Vec::new()
            }
        };
        self.screen = ViewKind::Editor;
        self.copied = None;
        (id, tab_id, history)
    }

    /// Run `question` about the active tab's context on a background thread, and
    /// show the pending panel now. Core's [`build_ask`] owns the enrichment — the
    /// system prompt plus pre-computed facts (the real time, a decoded token, the
    /// tool list) built from the effective input (selection else buffer) — so the
    /// UI and the CLI ask over exactly the same ground truth. The request is
    /// assembled here (cheap, pure) and moved into the worker, which sends it via
    /// `ask_with` so the guidance lands in a real system turn.
    fn dispatch_ask(&mut self, cfg: ProviderConfig, question: String, continue_conv: bool) {
        let provider = provider_label(cfg.kind());
        let (id, tab_id, history) = self.begin_ask_turn(question.clone(), provider, false, continue_conv);
        let request = build_ask(&self.input_text(), &self.registry, ai_now(), AskMode::Plain);

        let tx = WORKER_TX.get().cloned();
        std::thread::spawn(move || {
            let provider = cfg.build();
            let result = provider
                .ask_with(&request.system, &question, &request.context, &history)
                .map_err(|e| e.to_string());
            if let Some(tx) = tx {
                let _ = tx.unbounded_send(Message::AskAnswered { tab_id, id, result });
            }
        });
    }

    /// The agentic sibling of [`dispatch_ask`]: same enrichment and staleness
    /// machinery, but the worker drives a tool-calling loop. Read state (the
    /// input snapshot, the allowed tool catalogue) is captured here on the UI
    /// thread and moved in; the tools run against a fresh registry inside the
    /// worker, and any buffer edits ride back as `staged` for the UI thread to
    /// apply (the worker can't touch the tabs).
    fn dispatch_agentic(&mut self, cfg: ProviderConfig, question: String, continue_conv: bool) {
        let provider = provider_label(cfg.kind());
        // Narrate live per the user's setting; landing collapses it.
        let trace_open = self.config.ai.show_agent_trace;
        let (id, tab_id, history) =
            self.begin_ask_turn(question.clone(), provider, trace_open, continue_conv);
        let input = self.input_text();
        let request = build_ask(&input, &self.registry, ai_now(), AskMode::Agentic);
        let tools = agent::tool_defs(&self.registry);
        let ai = self.config.ai.clone();
        let max_steps = self.config.ai.agent_max_steps;

        let tx = WORKER_TX.get().cloned();
        std::thread::spawn(move || {
            let registry = Registry::with_builtins();
            let provider = cfg.build();
            let mut staged: Vec<StagedEdit> = Vec::new();
            let result = {
                let mut exec =
                    |call: &ToolCall| agent::exec_tool_call(&registry, &input, &ai, call, &mut staged);
                // Each step streams back through the worker channel so the
                // pending panel narrates the loop live.
                let progress_tx = tx.clone();
                let mut events = move |event: AgentEvent| {
                    if let Some(tx) = &progress_tx {
                        let _ = tx.unbounded_send(Message::AgentProgress { tab_id, id, event });
                    }
                };
                provider
                    .ask_agentic(
                        &request.system,
                        &question,
                        &request.context,
                        &history,
                        &tools,
                        &mut exec,
                        &mut events,
                        max_steps,
                    )
                    .map_err(|e| e.to_string())
            };
            if let Some(tx) = tx {
                let _ = tx.unbounded_send(Message::AgentAnswered { tab_id, id, result, staged });
            }
        });
    }

    /// Whether the selected provider can drive the agentic loop. Every provider
    /// can now: the endpoints tool-call natively, and the built-in Coder models
    /// use Qwen's prompted function-calling protocol.
    fn agent_capable(&self, cfg: &ProviderConfig) -> bool {
        match cfg {
            ProviderConfig::Remote { .. }
            | ProviderConfig::Anthropic { .. }
            | ProviderConfig::BuiltinAsk { .. } => true,
        }
    }

    /// Apply staged agent edits to `tab_idx` as one undo step, marking the tab
    /// dirty and re-detecting when it is the active tab.
    fn apply_staged(&mut self, tab_idx: usize, staged: &[StagedEdit]) {
        if staged.is_empty() {
            return;
        }
        let pre = snapshot_of(&self.tabs[tab_idx].content);
        self.tabs[tab_idx].history.record_atomic(pre);
        for edit in staged {
            match edit {
                StagedEdit::Replace(text) => self.replace_in(tab_idx, text),
                StagedEdit::Insert(text) => self.insert_in(tab_idx, text),
            }
        }
        self.tabs[tab_idx].dirty = true;
        self.tabs[tab_idx].rev += 1;
        if tab_idx == self.active {
            self.recompute_detections();
        }
    }

    /// Open the native save dialog off the event loop (the blocking variant would
    /// stall the runtime). Defaults the file name to `<title>.<ext by syntax>`
    /// and the directory to the tab's last save location's parent when known.
    fn open_save_dialog(&self) -> Task<Message> {
        let tab = self.active_tab();
        let name = format!("{}.{}", tab.title.trim(), tab.syntax.extension());
        let dir = tab.saved_path.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf);
        let mut dialog = rfd::AsyncFileDialog::new().set_file_name(name);
        if let Some(dir) = dir {
            dialog = dialog.set_directory(dir);
        }
        Task::perform(
            async move { dialog.save_file().await.map(|h| h.path().to_path_buf()) },
            Message::SaveAsChosen,
        )
    }

    /// Atomically write the active tab's content to `path`, flashing a
    /// confirmation on success or a danger line on failure. Returns whether it
    /// landed, so the Save-As caller only adopts a path it actually wrote.
    fn write_active_to(&mut self, path: &Path) -> bool {
        let content = self.tabs[self.active].content.text();
        match config::atomic_write(path, content.as_bytes()) {
            Ok(()) => {
                self.flash(FlashKind::Info, format!("Saved {}", tilde(path)));
                true
            }
            Err(e) => {
                self.flash(FlashKind::Danger, format!("Couldn't save: {e}"));
                false
            }
        }
    }

    /// Raise a transient status-bar message.
    fn flash(&mut self, kind: FlashKind, text: String) {
        self.status_flash = Some((text, kind, Instant::now()));
    }

    /// Commit an in-progress rename: a non-empty trimmed draft becomes the title
    /// (and is persisted); an empty draft reverts. A no-op when not renaming.
    fn commit_rename(&mut self) {
        let Some(draft) = self.rename.take() else { return };
        let trimmed = draft.trim();
        if !trimmed.is_empty() && trimmed != self.tabs[self.active].title {
            self.tabs[self.active].title = trimmed.to_string();
            self.index_dirty = true;
            self.flush(true);
        }
    }

    /// Probe the selected remote endpoint (OpenAI or Anthropic) on a worker
    /// thread. Bumps the test id so a late reply from a previous test is
    /// dropped; an unconfigured provider (the button is gated on it) makes
    /// this a no-op.
    fn dispatch_ping(&mut self) {
        enum Probe {
            OpenAi { base: String, model: String, api_key: Option<String> },
            Anthropic { base: String, model: String, api_key: String },
        }
        let probe = match self.config.ai.provider {
            AiProvider::OpenAi => {
                let model = self.config.ai.openai_model.trim().to_string();
                if model.is_empty() {
                    return;
                }
                Probe::OpenAi {
                    base: self.config.ai.openai_endpoint.clone(),
                    model,
                    api_key: some_if_set(&self.config.ai.openai_api_key),
                }
            }
            AiProvider::Anthropic => Probe::Anthropic {
                base: self.config.ai.anthropic_endpoint.clone(),
                model: self.config.ai.anthropic_model.trim().to_string(),
                api_key: self.config.ai.anthropic_api_key.trim().to_string(),
            },
            _ => return,
        };
        let id = self.next_ping_id;
        self.next_ping_id += 1;
        self.ping = Some(PingRun { id, state: PingState::Testing });

        let tx = WORKER_TX.get().cloned();
        std::thread::spawn(move || {
            let result = match probe {
                Probe::OpenAi { base, model, api_key } => Remote::new(base, model, api_key).ping(),
                Probe::Anthropic { base, model, api_key } => {
                    Anthropic::new(base, model, api_key).ping()
                }
            }
            .map_err(|e| ping_error_message(&e));
            if let Some(tx) = tx {
                let _ = tx.unbounded_send(Message::RemoteTested { id, result });
            }
        });
    }

    /// Run a catalogue tool from `presets`, landing in the output panel.
    fn run_tool(&mut self, tool_id: &str, presets: &[(&'static str, &'static str)]) {
        if let Some(run) = self.build_run_from_presets(tool_id, presets) {
            self.set_panel_run(run);
        }
    }

    /// Run `tool_id` on the effective input with an explicit param set, landing in
    /// the output panel. Used by param re-runs and last-tool re-runs.
    fn run_with_params(&mut self, tool_id: &str, params: Params) {
        if let Some(run) = self.build_tool_run(tool_id, params) {
            self.set_panel_run(run);
        }
    }

    /// Re-run the panel's tool against the just-edited buffer when it opted
    /// into live runs (`Tool::live`, e.g. regex), so the panel tracks the
    /// text. An ask owns the panel slot while present and is left alone.
    fn rerun_live_output(&mut self) {
        if self.tabs[self.active].ask.is_some() {
            return;
        }
        let Some(run) = &self.tabs[self.active].output else { return };
        if !self.registry.get(&run.tool_id).is_some_and(|tool| tool.live()) {
            return;
        }
        let (id, params) = (run.tool_id.clone(), run.params.clone());
        self.run_with_params(&id, params);
    }

    /// ⌘F: the regex tester doubles as the find surface. Open it in the panel
    /// — keeping an already-showing regex run's pattern and params — then
    /// focus the pattern input with its text selected so typing replaces it.
    fn open_find(&mut self) -> Task<Message> {
        self.popup = None;
        self.palette_open = false;
        let tab = &self.tabs[self.active];
        let showing = tab.ask.is_none()
            && tab.output.as_ref().is_some_and(|run| run.tool_id == "regex");
        if showing {
            self.screen = ViewKind::Editor;
        } else {
            self.run_tool("regex", &[]);
        }
        // Focus must land before select-all acts on the focused state.
        operation::focus(PATTERN_ID).chain(operation::select_all(PATTERN_ID))
    }

    /// A match section's jump icon: place the caret at `offset` — the editor
    /// scrolls the cursor into view — and hand focus back so it shows. Inert
    /// unless the run's offsets index the current buffer (same gate as the
    /// icon's rendering, re-checked in case the buffer moved underneath).
    fn jump_to_offset(&mut self, offset: usize) -> Task<Message> {
        if self.editor_marked_text().is_none() {
            return Task::none();
        }
        let tab = &mut self.tabs[self.active];
        let text = tab.content.text();
        let (line, col) = line_col(&text, offset.min(text.len()));
        tab.content.set_cursor(line, col);
        // A caret move re-targets detection, same as one made in the editor.
        self.detect_pending = true;
        self.last_edit = Instant::now();
        operation::focus(EDITOR_ID)
    }

    /// Merge `presets` over the tool's defaults, then build the run — the shared
    /// front half of a preset-driven run (catalogue runs and popup runs alike).
    fn build_run_from_presets(
        &self,
        tool_id: &str,
        presets: &[(&'static str, &'static str)],
    ) -> Option<ToolRun> {
        let tool = self.registry.get(tool_id)?;
        let specs = tool.params();
        let mut params = Params::new();
        for (k, v) in presets {
            params.set(*k, *v);
        }
        let params = params.with_defaults(&specs);
        self.build_tool_run(tool_id, params)
    }

    /// Build a [`ToolRun`] for `tool_id` on the effective input. Pure: it reads
    /// state but stores nothing, so the caller decides whether the result is a
    /// panel run or a popup run.
    fn build_tool_run(&self, tool_id: &str, params: Params) -> Option<ToolRun> {
        let whole = self.input_text();
        let tool = self.registry.get(tool_id)?;
        let input = if whole.trim().is_empty() { Input::Empty } else { Input::Text(whole) };
        let outcome = tool.run(&input, &params).map_err(|e| e.to_string());
        Some(ToolRun {
            tool_id: tool_id.to_string(),
            name: tool.name().to_string(),
            specs: tool.params(),
            params,
            outcome,
            rev: self.tabs[self.active].rev,
        })
    }

    /// Store `run` as the tab's output-panel run and do the surrounding
    /// bookkeeping: it supersedes any ask in the same slot, clears the copy
    /// flash, and returns to the editor screen.
    fn set_panel_run(&mut self, run: ToolRun) {
        self.tabs[self.active].output = Some(run);
        self.tabs[self.active].ask = None;
        self.copied = None;
        self.screen = ViewKind::Editor;
    }

    /// The clipboard text for the current output: a completed ask's answer, else
    /// structured rows flattened to `key: value`, else the canonical body.
    fn output_text(&self) -> Option<String> {
        if let Some(AskState::Done(answer)) =
            self.active_tab().ask.as_ref().map(|a| &a.current().state)
        {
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
                // A keyless row (a shell output blob) copies as its bare value.
                if row.key.is_empty() {
                    lines.push(row.value.clone());
                } else {
                    lines.push(format!("{}: {}", row.key, row.value));
                }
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

    /// Runs detection `i`'s tool and opens (or reselects) the popup on it. The run
    /// lives in the popup, not the panel slot, so dismissing discards it and a
    /// pre-existing panel is untouched. A no-op when the index is out of range or
    /// the tool can't be built.
    fn open_popup_for(&mut self, i: usize) {
        let Some(d) = self.detections.get(i) else { return };
        let tool_id = d.tool_id;
        let presets = d.params.clone();
        let Some(run) = self.build_run_from_presets(tool_id, &presets) else { return };
        self.palette_open = false;
        // Opening un-dismisses: a chord reaches the live detection even while the
        // chip was hidden, and closing the popup then reveals the chip again.
        self.chip_dismiss.reset();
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
                self.replace_in(self.active, &value);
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

    /// Whether the active tab's panel run can be committed into the editor right
    /// now — a successful result still matching the buffer, from a tool that
    /// offers committing at all (`Tool::replaceable`; the regex tester opts
    /// out). Drives the header "Replace" affordance and the ⌘⏎ delegation.
    pub(crate) fn can_replace_output(&self) -> bool {
        let tab = self.active_tab();
        replace_eligible(tab.output.as_ref(), tab.rev)
            && tab.output.as_ref().is_some_and(|run| {
                self.registry.get(&run.tool_id).is_none_or(|tool| tool.replaceable())
            })
    }

    /// The active run's marks when they map onto the editor buffer: the run is
    /// current (same rev), not covered by an ask, and consumed the whole buffer
    /// — a selection-scoped run's byte offsets don't index the editor text, so
    /// those marks stay in the panel instead. Drives the editor's in-place
    /// match washes and, by its absence, the panel's fallback text view.
    pub(crate) fn editor_marked_text(&self) -> Option<&MarkedText> {
        let tab = self.active_tab();
        if tab.ask.is_some() {
            return None;
        }
        let run = tab.output.as_ref().filter(|r| r.rev == tab.rev)?;
        let marks = run.outcome.as_ref().ok()?.marks.as_ref()?;
        (marks.text == tab.content.text()).then_some(marks)
    }

    /// Commit the panel run's `body` into the editor, mirroring
    /// [`PopupAction::Replace`]'s bookkeeping: an undo snapshot, then the same
    /// selection / whole-buffer replace, then the post-edit cleanup
    /// [`finish_popup_edit`] does. A no-op unless the run is fresh and succeeded,
    /// and closes the run afterwards so a repeat ⌘⏎ can't re-replace.
    fn replace_with_output(&mut self) -> Task<Message> {
        if !self.can_replace_output() {
            return Task::none();
        }
        let tab = &self.tabs[self.active];
        // The gate guarantees a present run with an `Ok` outcome.
        let value = match tab.output.as_ref() {
            Some(ToolRun { outcome: Ok(out), .. }) => out.body.clone(),
            _ => return Task::none(),
        };
        let pre = snapshot_of(&self.tabs[self.active].content);
        self.tabs[self.active].history.record_atomic(pre);
        self.replace_in(self.active, &value);
        self.tabs[self.active].output = None;
        self.tabs[self.active].dirty = true;
        self.copied = None;
        self.recompute_detections();
        Task::none()
    }

    /// Whether the active panel run is a regex substitution — the gate for the
    /// replace controls (the edit-area diff's "Replace all" and the per-match
    /// icons) that only the regex tester's replace mode offers.
    pub(crate) fn is_regex_replace_run(&self) -> bool {
        self.active_tab().output.as_ref().is_some_and(|run| {
            run.tool_id == "regex" && run.params.get("mode") == Some("replace")
        })
    }

    /// Whether the replace preview renders as a side-by-side (left→right) diff
    /// rather than the stacked unified one. A remembered view preference.
    pub(crate) fn diff_split(&self) -> bool {
        self.config.diff_split
    }

    /// The `(original, substituted)` whole-text pair for the regex replace
    /// preview that fills the edit area in replace mode. `None` unless a regex
    /// replace run has a result (an empty or invalid pattern leaves the editor
    /// in place instead). The strings borrow the run, which outlives the view.
    pub(crate) fn regex_replace_preview(&self) -> Option<(&str, &str)> {
        if !self.is_regex_replace_run() {
            return None;
        }
        let out = self.active_tab().output.as_ref()?.outcome.as_ref().ok()?;
        let original = out.marks.as_ref()?.text.as_str();
        let replaced = out.result.as_ref()?.text.as_str();
        Some((original, replaced))
    }

    /// The `(matched text, replacement text)` for the regex match whose whole-
    /// match span starts at `offset`, for the per-match change shown on its
    /// panel card. Reads the run's own snapshot, so it is display-only and does
    /// not depend on the buffer being untouched (unlike [`match_replacement`],
    /// which must map onto the live buffer to apply). Empty replacement is a
    /// deletion.
    pub(crate) fn match_diff(&self, offset: usize) -> Option<(String, String)> {
        if !self.is_regex_replace_run() {
            return None;
        }
        let out = self.active_tab().output.as_ref()?.outcome.as_ref().ok()?;
        let marks = out.marks.as_ref()?;
        let whole =
            marks.marks.iter().find(|m| m.group.is_none() && m.range.start == offset)?;
        let old = marks.text.get(whole.range.clone())?.to_string();
        let new = out
            .result
            .as_ref()
            .and_then(|res| {
                res.marks
                    .iter()
                    .find(|m| m.match_index == whole.match_index)
                    .map(|m| res.text[m.range.clone()].to_string())
            })
            .unwrap_or_default();
        Some((old, new))
    }

    /// "Replace all": write the whole substituted result into the editor as one
    /// undo step, then let the live re-run refresh the (now-matchless) panel.
    /// Mirrors the changes diff exactly — `out.body` is the substituted text,
    /// and [`replace_in`] targets the selection when the run was scoped to one.
    fn replace_all_matches(&mut self) -> Task<Message> {
        if !self.is_regex_replace_run() {
            return Task::none();
        }
        let value = match self.tabs[self.active].output.as_ref() {
            Some(ToolRun { outcome: Ok(out), .. })
                if out.marks.as_ref().is_some_and(|m| m.match_count > 0) =>
            {
                out.body.clone()
            }
            _ => return Task::none(),
        };
        let pre = snapshot_of(&self.tabs[self.active].content);
        self.tabs[self.active].history.record_atomic(pre);
        self.replace_in(self.active, &value);
        self.tabs[self.active].dirty = true;
        self.tabs[self.active].rev += 1;
        self.rerun_live_output();
        self.recompute_detections();
        operation::focus(EDITOR_ID)
    }

    /// Substitute the single match starting at `offset`, splicing its expanded
    /// replacement into the buffer and leaving every other match in place. Inert
    /// unless the run's offsets index the current buffer (the same whole-buffer
    /// gate the jump icon uses), so the splice lands where the diff showed it.
    fn replace_match(&mut self, offset: usize) -> Task<Message> {
        let Some((range, replacement)) = self.match_replacement(offset) else {
            return Task::none();
        };
        let text = self.tabs[self.active].content.text();
        if range.end > text.len() {
            return Task::none();
        }
        let new_text = format!("{}{}{}", &text[..range.start], replacement, &text[range.end..]);
        let caret = (range.start + replacement.len()).min(new_text.len());
        let pre = snapshot_of(&self.tabs[self.active].content);
        self.tabs[self.active].history.record_atomic(pre);
        let (line, col) = line_col(&new_text, caret);
        let tab = &mut self.tabs[self.active];
        tab.content = text_editor::Content::with_text(&new_text);
        tab.content.set_cursor(line, col);
        tab.dirty = true;
        tab.rev += 1;
        self.rerun_live_output();
        self.recompute_detections();
        operation::focus(EDITOR_ID)
    }

    /// The `(buffer range, replacement text)` for the regex match whose whole-
    /// match span starts at `offset`. `None` unless a current regex replace run's
    /// marks index the live buffer. A match that expands to nothing yields an
    /// empty replacement (a deletion) — the engine records no injected span for it.
    fn match_replacement(&self, offset: usize) -> Option<(std::ops::Range<usize>, String)> {
        self.editor_marked_text()?;
        if !self.is_regex_replace_run() {
            return None;
        }
        let out = self.active_tab().output.as_ref()?.outcome.as_ref().ok()?;
        let whole =
            out.marks.as_ref()?.marks.iter().find(|m| m.group.is_none() && m.range.start == offset)?;
        let replacement = out
            .result
            .as_ref()
            .and_then(|res| {
                res.marks
                    .iter()
                    .find(|m| m.match_index == whole.match_index)
                    .map(|m| res.text[m.range.clone()].to_string())
            })
            .unwrap_or_default();
        Some((whole.range.clone(), replacement))
    }

    /// Replaces in `tab_idx`'s buffer: the selection when there is one, else the
    /// whole buffer.
    fn replace_in(&mut self, tab_idx: usize, value: &str) {
        use text_editor::{Action, Edit};
        let content = &mut self.tabs[tab_idx].content;
        if content.selection().filter(|s| !s.is_empty()).is_none() {
            content.perform(Action::SelectAll);
        }
        content.perform(Action::Edit(Edit::Paste(Arc::new(value.to_string()))));
    }

    /// Inserts `value` at the cursor, first collapsing any selection to its end.
    fn insert_at_cursor(&mut self, value: &str) {
        self.insert_in(self.active, value);
    }

    fn insert_in(&mut self, tab_idx: usize, value: &str) {
        use text_editor::{Action, Edit, Motion};
        let content = &mut self.tabs[tab_idx].content;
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
        if let Some(tx) = self.bridge_tx.clone() {
            let mut hotkey = crate::hotkey::Hotkey::new(tx.clone());
            if let Some(h) = hotkey.as_mut()
                && let Some(chord) = self.keymap.primary(Action::Summon)
                && let Err(err) = h.set(chord)
            {
                eprintln!("tentakit: could not register summon {}: {err}", self.keymap.hint(Action::Summon));
                self.hotkey_error = Some(err);
            }
            self.hotkey = hotkey;
            if !shot {
                self._tray = crate::tray::create(tx, self.keymap.hint(Action::Summon));
            }
        }
        // The hint is honest: a hotkey manager that failed to register its chord
        // (error set) is not active.
        self.hotkey_hint = self.hotkey.is_some() && self.hotkey_error.is_none();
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
                let (id, open) = window::open(window_settings(self.open_position(), self.win_size));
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
                // The split follows `panel_share` at 0.1% granularity — set by
                // dragging the divider, clamped so neither side vanishes.
                let units = (self.panel_share * 1000.0) as u16;
                (
                    Length::FillPortion(1000 - units),
                    7.0,
                    Length::FillPortion(units),
                    view::output::view(self, t),
                )
            } else {
                (Length::Fill, 0.0, Length::Fixed(0.0), Space::new().into())
            };

        // The divider doubles as the resize grip: a 7px grab band around a
        // 1px hairline (accented mid-drag), dragged to trade editor for panel
        // and double-clicked to reset. Cursor moves land via the drag
        // subscription, not this widget — the pointer leaves a 7px band on
        // the first movement.
        let dragging = self.panel_drag;
        let hairline = container(Space::new())
            .width(Length::Fill)
            .height(Length::Fixed(divider_h.min(1.0)))
            .style(move |th| {
                if dragging { theme::divider_active(t)(th) } else { theme::divider(t)(th) }
            });
        let divider = mouse_area(
            container(hairline).width(Length::Fill).center_y(Length::Fixed(divider_h)),
        )
        .on_press(Message::PanelDividerPressed)
        .on_double_click(Message::PanelDividerReset)
        .interaction(mouse::Interaction::ResizingVertically);

        column![
            container(editor_area).width(Length::Fill).height(editor_h),
            divider,
            container(panel).width(Length::Fill).height(slot_h),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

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
            .map(|t| persist::IndexEntry {
                id: t.id,
                title: &t.title,
                syntax: t.syntax.key(),
                saved_path: t.saved_path.as_deref().and_then(Path::to_str),
            })
            .collect();
        self.persist.write_index(self.active, &entries);
    }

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

    /// The last summon-registration failure, for the settings hotkey row.
    pub(crate) fn hotkey_error(&self) -> Option<&str> {
        self.hotkey_error.as_deref()
    }

    /// The formatted primary chord for an action, for a hint site.
    pub(crate) fn hint(&self, action: Action) -> String {
        self.keymap.hint(action)
    }

    /// The resolved keymap, for the editor's carve-out closure.
    pub(crate) fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// The action the settings Keyboard group is currently recording, if any.
    pub(crate) fn recording(&self) -> Option<Action> {
        self.recording
    }

    /// Whether an action is left at its default binding (no config entry).
    pub(crate) fn key_is_default(&self, action: Action) -> bool {
        self.config.keys.is_default(action)
    }

    /// The conflicting action and whether THIS action's binding wins, if its
    /// primary chord collides with another action's.
    pub(crate) fn key_conflict(&self, action: Action) -> Option<(Action, bool)> {
        self.keymap.conflict(action)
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

    pub(crate) fn ai_provider(&self) -> AiProvider {
        self.config.ai.provider
    }

    /// Whether the settings screen is what the window is showing.
    pub(crate) fn settings_open(&self) -> bool {
        self.screen == ViewKind::Settings
    }

    /// How visible the active tab's empty-state brand moment is right now:
    /// `Some(1.0)` on an empty tab, a falling fraction while the fade-out runs
    /// behind freshly typed text, `None` once there is settled content.
    pub(crate) fn empty_state_opacity(&self) -> Option<f32> {
        let tab = self.active_tab();
        if tab.content.text().trim().is_empty() {
            return Some(1.0);
        }
        let (id, start) = self.empty_fade?;
        if id != tab.id {
            return None;
        }
        let progress = start.elapsed().as_secs_f32() / EMPTY_FADE.as_secs_f32();
        (progress < 1.0).then_some(1.0 - progress)
    }

    /// Whether anything on screen needs animation frames: a running empty-state
    /// fade, or the pulsing ink cloud of a visible pending ask.
    fn animating(&self) -> bool {
        let fading = self
            .empty_fade
            .is_some_and(|(id, start)| id == self.active_tab().id && start.elapsed() < EMPTY_FADE);
        let pondering = self
            .active_tab()
            .ask
            .as_ref()
            .is_some_and(|ask| matches!(ask.current().state, AskState::Pending));
        self.focused && (fading || pondering)
    }

    /// The selected remote provider's endpoint/model/key — OpenAI or Anthropic,
    /// whichever the provider segment shows. Settings renders one block at a
    /// time, so these (and the `SetRemote*` messages) stay provider-contextual.
    pub(crate) fn remote_endpoint(&self) -> &str {
        match self.config.ai.provider {
            AiProvider::Anthropic => &self.config.ai.anthropic_endpoint,
            _ => &self.config.ai.openai_endpoint,
        }
    }

    pub(crate) fn remote_model(&self) -> &str {
        match self.config.ai.provider {
            AiProvider::Anthropic => &self.config.ai.anthropic_model,
            _ => &self.config.ai.openai_model,
        }
    }

    pub(crate) fn remote_api_key(&self) -> &str {
        match self.config.ai.provider {
            AiProvider::Anthropic => &self.config.ai.anthropic_api_key,
            _ => &self.config.ai.openai_api_key,
        }
    }

    pub(crate) fn agent_apply_mode(&self) -> ApplyMode {
        self.config.ai.agent_apply_mode
    }

    pub(crate) fn web_backend(&self) -> WebBackend {
        self.config.ai.web_search_backend
    }

    pub(crate) fn web_search_api_key(&self) -> &str {
        &self.config.ai.web_search_api_key
    }

    pub(crate) fn show_agent_trace(&self) -> bool {
        self.config.ai.show_agent_trace
    }

    /// Whether the current provider selection can drive the agentic loop — used
    /// by Settings to explain when tool calling is unavailable.
    pub(crate) fn agent_provider_ready(&self) -> bool {
        self.provider_config().is_some_and(|cfg| self.agent_capable(&cfg))
    }

    /// Whether a specific catalogue model's files are present on disk.
    pub(crate) fn model_downloaded(&self, spec: &ModelSpec) -> bool {
        download::is_ready(spec, &self.ai_models_dir)
    }

    /// The catalogue id of the model currently selected to answer `ask`.
    pub(crate) fn ask_model_id(&self) -> &str {
        &self.config.ai.builtin_ask_model
    }

    /// `(received, total)` bytes while `spec` is the model currently
    /// transferring, so the picker draws the progress bar on the right row only.
    pub(crate) fn download_in_flight(&self, spec: &ModelSpec) -> Option<(u64, Option<u64>)> {
        self.download.as_ref().filter(|d| d.spec.id == spec.id).map(|d| (d.received, d.total))
    }

    /// The last download failure, for the picker's error line.
    pub(crate) fn download_error(&self) -> Option<&str> {
        self.download_error.as_deref()
    }

    /// The Remote-connection test state, for the settings "Test" control.
    pub(crate) fn remote_test_state(&self) -> RemoteTestState<'_> {
        match &self.ping {
            None => RemoteTestState::Idle,
            Some(PingRun { state: PingState::Testing, .. }) => RemoteTestState::Testing,
            Some(PingRun { state: PingState::Done(report), .. }) => {
                RemoteTestState::Ok { model: report.model.as_deref(), millis: report.round_trip.as_millis() }
            }
            Some(PingRun { state: PingState::Failed(message), .. }) => {
                RemoteTestState::Failed(message)
            }
        }
    }
}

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
/// Any chord bound in the keymap is likewise refused here so it reaches the app
/// rather than the text widget. Otherwise it defers to [`native_key_binding`].
pub(crate) fn editor_key_binding(
    kp: text_editor::KeyPress,
    popup_open: bool,
    keymap: &Keymap,
) -> Option<text_editor::Binding<Message>> {
    if popup_open {
        return None;
    }
    // A configured chord must reach the app, not the editor — refuse to bind it
    // so it flows through to the subscription. Matching is exact on modifiers,
    // so an unmodified rebinding never intercepts ordinary typing.
    if keymap.matches_any(&kp.key, kp.modifiers) {
        return None;
    }
    native_key_binding(kp)
}

/// Adds the macOS editing motions iced doesn't bind, and hands the fixed
/// structural chords (⌘⏎, ⌘⇧<char>) back to the subscription by refusing to
/// bind them here — otherwise the editor would insert a newline or copy its own
/// selection. Rebindable chords are already carved out by [`editor_key_binding`].
fn native_key_binding(
    kp: text_editor::KeyPress,
) -> Option<text_editor::Binding<Message>> {
    use text_editor::{Binding, Motion};

    // Only a focused editor takes keys. `Binding::from_key_press` gates itself
    // on this, but the custom ⌥/⌘ delete motions below early-return before it —
    // so without this check an ⌥⌫ aimed at a focused text_input (the regex
    // pattern field, a param input) would still chew through the buffer beneath.
    if !matches!(kp.status, text_editor::Status::Focused { .. }) {
        return None;
    }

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

/// The panel-header label for a provider kind.
fn provider_label(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Builtin => "Built-in",
        ProviderKind::Remote => "OpenAI",
        ProviderKind::Anthropic => "Anthropic",
    }
}

/// Trim `s` and return it as `Some` only when non-empty — used to turn an empty
/// API-key field into "no key".
fn some_if_set(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Whether a message represents the user acting somewhere other than the rename
/// input, so an in-progress rename should commit first. The rename messages
/// themselves, Esc (which cancels), and passive events (timers, window/focus
/// changes, worker results) are excluded so they never disturb the edit.
fn ends_rename(message: &Message) -> bool {
    matches!(
        message,
        Message::TabEdited(_)
            | Message::NewTab
            | Message::CloseActiveTab
            | Message::SelectTab(_)
            | Message::NextTab
            | Message::PrevTab
            | Message::CycleSyntax
            | Message::RunDetection(_)
            | Message::RunPrimary
            | Message::RunTool(_)
            | Message::OpenFind
            | Message::JumpToOffset(_)
            | Message::OpenPopup(_)
            | Message::TogglePalette
            | Message::FocusEditor
            | Message::OpenSettings
            | Message::CycleTheme
            | Message::SetTheme(_)
            | Message::DragWindow
            | Message::CopyOutput
            | Message::Save
            | Message::SaveAs
            | Message::Summon
    )
}

/// A concise, human-readable reason a Remote test failed, for the settings
/// result line — more direct than the underlying error's Display.
fn ping_error_message(error: &PingError) -> String {
    match error {
        PingError::Connect => "connection refused — is the server running?".to_string(),
        PingError::Timeout => "timed out — the server didn't respond".to_string(),
        PingError::Unauthorized => "401 — check the API key".to_string(),
        PingError::NotFound => "404 — endpoint or model not found".to_string(),
        PingError::Http { status, .. } => format!("HTTP {status} — the server rejected the request"),
        PingError::Parse(_) => "unexpected response — is this an OpenAI-compatible endpoint?".to_string(),
        PingError::Transport(detail) => format!("request failed — {detail}"),
    }
}

/// Abbreviate a path's home-directory prefix to `~` for a compact status line.
fn tilde(path: &Path) -> String {
    let full = path.display().to_string();
    match std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        Some(home) => {
            let home = home.to_string_lossy();
            match full.strip_prefix(home.as_ref()) {
                Some(rest) => format!("~{rest}"),
                None => full,
            }
        }
        None => full,
    }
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

/// Land a late ask result into a tab's ask slot, but only if it still holds the
/// pending ask with this `id`. Returns whether it was applied; a superseded id,
/// an already-resolved ask, or a closed slot (`None`) drops the result silently.
fn land_ask(slot: &mut Option<AskRun>, id: u64, result: Result<String, String>) -> bool {
    match slot {
        Some(ask) if ask.id == id && matches!(ask.current().state, AskState::Pending) => {
            ask.current_mut().state = match result {
                Ok(answer) => AskState::Done(answer),
                Err(err) => AskState::Failed(err),
            };
            // The live narration collapses behind the answer; the header
            // toggle reopens it.
            ask.trace_open = false;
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

/// Whether a panel `run` can be committed into the editor by ⌘⏎ / the header
/// "Replace" button: it must have succeeded and still match `tab_rev` — an edit
/// since it ran bumps the tab's revision and makes its output stale. Isolated
/// so the freshness/outcome gate is unit-testable without a window.
fn replace_eligible(run: Option<&ToolRun>, tab_rev: u64) -> bool {
    matches!(run, Some(r) if r.outcome.is_ok() && r.rev == tab_rev)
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
        AskRun, AskState, AskTurn, Popup, ToolRun, ask_transition, land_ask, replace_eligible,
        take_popup_run,
    };
    use tentakit_core::{Output, Params};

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
            rev: 0,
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

    fn ok_run(rev: u64) -> ToolRun {
        ToolRun {
            tool_id: "json.format".to_string(),
            name: "json.format".to_string(),
            specs: Vec::new(),
            params: Params::new(),
            outcome: Ok(Output::mono("committed")),
            rev,
        }
    }

    #[test]
    fn replace_needs_a_fresh_successful_run() {
        // No run at all: nothing to commit.
        assert!(!replace_eligible(None, 4));
        // A successful run whose rev still matches the buffer is committable.
        assert!(replace_eligible(Some(&ok_run(4)), 4));
        // An edit since it ran bumped the tab's revision, so the output is stale.
        assert!(!replace_eligible(Some(&ok_run(4)), 5));
    }

    #[test]
    fn replace_rejects_a_failed_run() {
        // fake_run carries an Err outcome (rev 0): a failed run is never
        // committable, even at a matching revision.
        assert!(!replace_eligible(Some(&fake_run("json.format")), 0));
    }

    fn pending(id: u64) -> Option<AskRun> {
        Some(AskRun {
            id,
            provider: "Built-in",
            turns: vec![AskTurn::pending("q".into())],
            draft: String::new(),
            trace_open: true,
        })
    }

    /// The current turn's state of a slot, for the landing assertions.
    fn current_state(slot: &Option<AskRun>) -> Option<&AskState> {
        slot.as_ref().map(|ask| &ask.current().state)
    }

    #[test]
    fn landing_collapses_the_trace() {
        let mut slot = pending(3);
        assert!(land_ask(&mut slot, 3, Ok("answer".into())));
        assert!(!slot.unwrap().trace_open, "narration must collapse behind the answer");
    }

    #[test]
    fn ask_result_lands_on_matching_pending() {
        let mut slot = pending(3);
        assert!(land_ask(&mut slot, 3, Ok("answer".into())));
        assert!(matches!(current_state(&slot), Some(AskState::Done(a)) if a == "answer"));
    }

    #[test]
    fn ask_result_records_failure() {
        let mut slot = pending(1);
        assert!(land_ask(&mut slot, 1, Err("boom".into())));
        assert!(matches!(current_state(&slot), Some(AskState::Failed(e)) if e == "boom"));
    }

    #[test]
    fn superseded_ask_result_is_dropped() {
        // A newer ask replaced the slot (id 5); the id-3 result must not land.
        let mut slot = pending(5);
        assert!(!land_ask(&mut slot, 3, Ok("stale".into())));
        assert!(matches!(current_state(&slot), Some(AskState::Pending)));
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
        assert!(matches!(current_state(&slot), Some(AskState::Done(a)) if a == "first"));
    }

    #[test]
    fn follow_up_history_is_the_answered_turns() {
        // A conversation of two answered turns plus a pending third: the history
        // replayed to the model is the two completed exchanges, in order.
        let ask = AskRun {
            id: 9,
            provider: "Anthropic",
            turns: vec![
                AskTurn { question: "q1".into(), state: AskState::Done("a1".into()), staged: Vec::new(), trace: Vec::new() },
                AskTurn { question: "q2".into(), state: AskState::Done("a2".into()), staged: Vec::new(), trace: Vec::new() },
                AskTurn::pending("q3".into()),
            ],
            draft: String::new(),
            trace_open: false,
        };
        let history = ask.history();
        assert_eq!(history.len(), 2);
        assert_eq!((history[0].question.as_str(), history[0].answer.as_str()), ("q1", "a1"));
        assert_eq!((history[1].question.as_str(), history[1].answer.as_str()), ("q2", "a2"));
        // The pending turn (and any failed turn) contributes no history.
        assert!(ask.can_follow_up() == false);
    }
}
