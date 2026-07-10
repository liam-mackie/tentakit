//! The global summon hotkey.
//!
//! `global-hotkey` delivers events either through a global channel or a handler
//! callback. We install a handler that forwards every press into the app's
//! bridge channel — only one summon chord is ever registered, so any press is
//! the summon. The returned [`Hotkey`] must be kept alive for the registration
//! to stand; it also lets the chord be re-bound live from settings.

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use iced::futures::channel::mpsc::UnboundedSender;

use crate::app::Bridge;
use crate::keys::Chord;

/// A live global-hotkey registration. `current` is the chord in force, so a
/// rebind can unregister it before registering the replacement.
pub struct Hotkey {
    manager: GlobalHotKeyManager,
    current: Option<HotKey>,
}

impl Hotkey {
    /// Create the manager and install the press handler, without registering a
    /// chord yet. Returns `None` (after logging) when the manager can't be
    /// created, so the app runs on without a hotkey rather than crashing.
    pub fn new(sender: UnboundedSender<Bridge>) -> Option<Hotkey> {
        let manager = match GlobalHotKeyManager::new() {
            Ok(manager) => manager,
            Err(err) => {
                eprintln!("tentakit: could not create hotkey manager: {err}");
                return None;
            }
        };
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed {
                let _ = sender.unbounded_send(Bridge::Toggle);
            }
        }));
        Some(Hotkey { manager, current: None })
    }

    /// Register `chord` as the summon hotkey, unregistering the previous one
    /// first. On failure the previous registration is left untouched and an error
    /// string is returned for the settings row to surface.
    pub fn set(&mut self, chord: Chord) -> Result<(), String> {
        let (mods, code) = chord.to_global().ok_or_else(|| "unsupported key".to_string())?;
        let hotkey = HotKey::new(mods, code);
        if let Err(err) = self.manager.register(hotkey) {
            return Err(err.to_string());
        }
        if let Some(old) = self.current.replace(hotkey) {
            let _ = self.manager.unregister(old);
        }
        Ok(())
    }
}
