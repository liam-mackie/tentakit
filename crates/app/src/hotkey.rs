//! The global summon hotkey (⌥Space).
//!
//! `global-hotkey` delivers events either through a global channel or a handler
//! callback. We install a handler that forwards presses into the app's bridge
//! channel, so the iced subscription is woken by an event rather than a poll.
//! The returned [`GlobalHotKeyManager`] must be kept alive for the registration
//! to stand.

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use iced::futures::channel::mpsc::UnboundedSender;

use crate::app::Bridge;

/// Registers ⌥Space and forwards presses as [`Bridge::Toggle`]. Returns `None`
/// (after logging) if the manager can't be created or the chord is taken, so
/// the app runs on without a hotkey rather than crashing.
pub fn register(sender: UnboundedSender<Bridge>) -> Option<GlobalHotKeyManager> {
    let manager = match GlobalHotKeyManager::new() {
        Ok(manager) => manager,
        Err(err) => {
            eprintln!("tentakit: could not create hotkey manager: {err}");
            return None;
        }
    };

    let hotkey = HotKey::new(Some(Modifiers::ALT), Code::Space);
    let id = hotkey.id;
    if let Err(err) = manager.register(hotkey) {
        eprintln!("tentakit: could not register ⌥Space: {err}");
        return None;
    }

    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        if event.id == id && event.state == HotKeyState::Pressed {
            let _ = sender.unbounded_send(Bridge::Toggle);
        }
    }));

    Some(manager)
}
