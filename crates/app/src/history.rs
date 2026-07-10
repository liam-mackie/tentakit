//! Per-tab undo/redo history.
//!
//! iced's `text_editor` keeps no edit history, so it lives here at the app
//! layer. A [`Snapshot`] is a whole-buffer state (text plus caret); the history
//! is two stacks of them. Ordinary edits coalesce into groups — a typing burst
//! collapses to a single undo step — while conversions and popup edits record
//! as their own atomic step. It is a pure struct: timestamps are injected, so
//! coalescing is deterministic under test.

use std::time::{Duration, Instant};

/// How long a lull must be before the next edit opens a fresh undo group.
const COALESCE_WINDOW: Duration = Duration::from_millis(700);

/// The default number of undo steps kept per tab.
pub const DEFAULT_DEPTH: usize = 100;

/// The shape of an edit, for deciding whether consecutive edits coalesce.
/// A paste never coalesces — with anything before it or after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    Typing,
    Delete,
    Paste,
}

/// A whole-buffer state the history can restore to: the text and the caret's
/// `(line, col)` (col is a byte index into the line, matching the editor's
/// `Position`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub text: String,
    pub line: usize,
    pub col: usize,
}

/// A bounded undo/redo stack with edit coalescing. Pre-edit states go on the
/// undo stack; `undo`/`redo` swap states between the two stacks via the live
/// state the caller passes in.
pub struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    depth: usize,
    /// The open coalescing group: its kind and the time of its latest edit.
    /// `None` forces the next edit to start a fresh group — the initial state,
    /// and the state left after an atomic edit or an undo/redo.
    open: Option<(EditKind, Instant)>,
}

impl History {
    pub fn new(depth: usize) -> Self {
        Self { undo: Vec::new(), redo: Vec::new(), depth: depth.max(1), open: None }
    }

    /// Whether an edit of `kind` at `now` would open a new undo group rather
    /// than fold into the current one. A new group needs its pre-edit state
    /// recorded; a continuation does not. Callers snapshot only when this is
    /// true, so a typing burst doesn't clone the buffer on every keystroke.
    pub fn starts_group(&self, kind: EditKind, now: Instant) -> bool {
        match self.open {
            None => true,
            Some((open_kind, last)) => {
                kind == EditKind::Paste
                    || open_kind == EditKind::Paste
                    || open_kind != kind
                    || now.saturating_duration_since(last) > COALESCE_WINDOW
            }
        }
    }

    /// Records a coalescable edit. `pre` yields the buffer state *before* the
    /// edit is applied; it is called only when a new group opens (so a typing
    /// burst never clones the buffer per keystroke) and becomes that group's
    /// restore point. A continuation just extends the open group. Any edit
    /// clears the redo stack.
    pub fn record_edit(&mut self, kind: EditKind, now: Instant, pre: impl FnOnce() -> Snapshot) {
        let new_group = self.starts_group(kind, now);
        self.redo.clear();
        if new_group {
            self.push_undo(pre());
        }
        self.open = Some((kind, now));
    }

    /// Records an atomic edit — a conversion or a popup replace/insert — as its
    /// own undo step. `pre` is the pre-edit state. Never coalesces, and closes
    /// the group so the next edit starts fresh.
    pub fn record_atomic(&mut self, pre: Snapshot) {
        self.redo.clear();
        self.push_undo(pre);
        self.open = None;
    }

    /// Steps back one group. `current` is the live state, banked for redo.
    /// `None` when there is nothing to undo.
    pub fn undo(&mut self, current: Snapshot) -> Option<Snapshot> {
        let restore = self.undo.pop()?;
        self.redo.push(current);
        self.open = None;
        Some(restore)
    }

    /// Steps forward one group. `current` is the live state, banked for undo.
    /// `None` when there is nothing to redo.
    pub fn redo(&mut self, current: Snapshot) -> Option<Snapshot> {
        let restore = self.redo.pop()?;
        self.undo.push(current);
        self.open = None;
        Some(restore)
    }

    fn push_undo(&mut self, snap: Snapshot) {
        self.undo.push(snap);
        if self.undo.len() > self.depth {
            self.undo.remove(0);
        }
    }
}

impl Default for History {
    fn default() -> Self {
        Self::new(DEFAULT_DEPTH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(text: &str) -> Snapshot {
        Snapshot { text: text.to_string(), line: 0, col: text.len() }
    }

    /// A base instant plus a millisecond offset, for deterministic coalescing.
    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn typing_burst_coalesces_to_one_step() {
        let t = Instant::now();
        let mut h = History::new(DEFAULT_DEPTH);
        h.record_edit(EditKind::Typing, at(t, 0), || snap(""));
        h.record_edit(EditKind::Typing, at(t, 100), || snap("a"));
        h.record_edit(EditKind::Typing, at(t, 200), || snap("ab"));

        // One undo returns the pre-burst state; a second finds nothing.
        assert_eq!(h.undo(snap("abc")), Some(snap("")));
        assert_eq!(h.undo(snap("")), None);
    }

    #[test]
    fn continuation_does_not_snapshot() {
        let t = Instant::now();
        let mut h = History::new(DEFAULT_DEPTH);
        h.record_edit(EditKind::Typing, at(t, 0), || snap(""));
        // A coalesced keystroke must not call the (potentially costly) closure.
        h.record_edit(EditKind::Typing, at(t, 100), || panic!("snapshotted on continuation"));
        assert_eq!(h.undo(snap("ab")), Some(snap("")));
    }

    #[test]
    fn pause_beyond_window_opens_new_group() {
        let t = Instant::now();
        let mut h = History::new(DEFAULT_DEPTH);
        h.record_edit(EditKind::Typing, at(t, 0), || snap(""));
        // 800ms > 700ms window: a second group.
        h.record_edit(EditKind::Typing, at(t, 800), || snap("abc"));

        assert_eq!(h.undo(snap("abcd")), Some(snap("abc")));
        assert_eq!(h.undo(snap("abc")), Some(snap("")));
        assert_eq!(h.undo(snap("")), None);
    }

    #[test]
    fn kind_switch_opens_new_group_within_window() {
        let t = Instant::now();
        let mut h = History::new(DEFAULT_DEPTH);
        h.record_edit(EditKind::Typing, at(t, 0), || snap(""));
        // Same window, but delete != typing.
        h.record_edit(EditKind::Delete, at(t, 100), || snap("ab"));

        assert_eq!(h.undo(snap("a")), Some(snap("ab")));
        assert_eq!(h.undo(snap("ab")), Some(snap("")));
    }

    #[test]
    fn paste_is_always_its_own_step() {
        let t = Instant::now();
        let mut h = History::new(DEFAULT_DEPTH);
        h.record_edit(EditKind::Typing, at(t, 0), || snap(""));
        h.record_edit(EditKind::Paste, at(t, 50), || snap("hi"));
        h.record_edit(EditKind::Typing, at(t, 100), || snap("hiXY"));

        // Three distinct groups: the paste split the typing on both sides.
        assert_eq!(h.undo(snap("hiXYz")), Some(snap("hiXY")));
        assert_eq!(h.undo(snap("hiXY")), Some(snap("hi")));
        assert_eq!(h.undo(snap("hi")), Some(snap("")));
        assert_eq!(h.undo(snap("")), None);
    }

    #[test]
    fn atomic_never_coalesces() {
        let mut h = History::new(DEFAULT_DEPTH);
        h.record_atomic(snap("one"));
        h.record_atomic(snap("two"));

        assert_eq!(h.undo(snap("three")), Some(snap("two")));
        assert_eq!(h.undo(snap("two")), Some(snap("one")));
    }

    #[test]
    fn typing_after_atomic_starts_new_group() {
        let t = Instant::now();
        let mut h = History::new(DEFAULT_DEPTH);
        h.record_atomic(snap("converted"));
        // Even immediately, an atomic edit closes the group.
        h.record_edit(EditKind::Typing, at(t, 10), || snap("converted"));

        assert_eq!(h.undo(snap("convertedx")), Some(snap("converted")));
        assert_eq!(h.undo(snap("converted")), Some(snap("converted")));
        assert_eq!(h.undo(snap("converted")), None);
    }

    #[test]
    fn new_edit_clears_redo() {
        let t = Instant::now();
        let mut h = History::new(DEFAULT_DEPTH);
        h.record_edit(EditKind::Typing, at(t, 0), || snap(""));
        assert_eq!(h.undo(snap("a")), Some(snap("")));
        // A redo is available...
        h.record_edit(EditKind::Typing, at(t, 2000), || snap(""));
        // ...until a fresh edit invalidates it.
        assert_eq!(h.redo(snap("b")), None);
    }

    #[test]
    fn redo_returns_forward_state() {
        let t = Instant::now();
        let mut h = History::new(DEFAULT_DEPTH);
        h.record_edit(EditKind::Typing, at(t, 0), || snap(""));
        assert_eq!(h.undo(snap("abc")), Some(snap("")));
        assert_eq!(h.redo(snap("")), Some(snap("abc")));
        // And back again.
        assert_eq!(h.undo(snap("abc")), Some(snap("")));
    }

    #[test]
    fn depth_cap_drops_oldest() {
        let mut h = History::new(3);
        for n in 0..5 {
            h.record_atomic(snap(&format!("s{n}")));
        }
        // Only the last three pre-states survive: s2, s3, s4.
        assert_eq!(h.undo(snap("live")), Some(snap("s4")));
        assert_eq!(h.undo(snap("s4")), Some(snap("s3")));
        assert_eq!(h.undo(snap("s3")), Some(snap("s2")));
        assert_eq!(h.undo(snap("s2")), None);
    }

    #[test]
    fn undo_on_empty_history_is_none() {
        let mut h = History::new(DEFAULT_DEPTH);
        assert_eq!(h.undo(snap("anything")), None);
        assert_eq!(h.redo(snap("anything")), None);
    }

    #[test]
    fn restores_cursor_position() {
        let t = Instant::now();
        let mut h = History::new(DEFAULT_DEPTH);
        let pre = Snapshot { text: "line0\nline1".into(), line: 1, col: 3 };
        h.record_edit(EditKind::Typing, at(t, 0), || pre.clone());
        assert_eq!(h.undo(snap("mutated")), Some(pre));
    }
}
