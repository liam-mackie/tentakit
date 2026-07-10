//! The system-tray presence: a monochrome octopus mark and a small menu.
//!
//! Like the hotkey, tray and menu events are delivered through global handlers;
//! we forward them into the app's bridge channel. The returned [`TrayIcon`] must
//! be kept alive for the icon to stay in the tray.

use iced::futures::channel::mpsc::UnboundedSender;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::app::Bridge;

const SIZE: u32 = 44;

/// Builds the tray icon and menu, forwarding clicks and menu picks into the
/// bridge channel. Left-click toggles the window; the menu carries Show/Hide
/// and Quit. The tooltip names the configured summon chord. Returns `None`
/// (after logging) on failure — the tray is a convenience, not a requirement.
pub fn create(sender: UnboundedSender<Bridge>, summon_hint: String) -> Option<TrayIcon> {
    let menu = Menu::new();
    let show = MenuItem::with_id("show", "Show/Hide Tentakit", true, None);
    let quit = MenuItem::with_id("quit", "Quit Tentakit", true, None);
    if let Err(err) = menu.append_items(&[&show, &PredefinedMenuItem::separator(), &quit]) {
        eprintln!("tentakit: could not build tray menu: {err}");
        return None;
    }

    let menu_sender = sender.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let bridge = if event.id == "quit" { Bridge::Quit } else { Bridge::Toggle };
        let _ = menu_sender.unbounded_send(bridge);
    }));

    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = sender.unbounded_send(Bridge::Toggle);
        }
    }));

    let icon = match Icon::from_rgba(mark_rgba(), SIZE, SIZE) {
        Ok(icon) => icon,
        Err(err) => {
            eprintln!("tentakit: could not build tray icon: {err}");
            return None;
        }
    };

    let tooltip =
        if summon_hint.is_empty() { "Tentakit".to_string() } else { format!("Tentakit · {summon_hint}") };
    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(tooltip)
        .with_icon(icon)
        .with_menu_on_left_click(false);

    #[cfg(target_os = "macos")]
    {
        builder = builder.with_icon_as_template(true);
    }

    match builder.build() {
        Ok(tray) => Some(tray),
        Err(err) => {
            eprintln!("tentakit: could not create tray icon: {err}");
            None
        }
    }
}

/// A filled octopus head with three tentacle dots below, drawn as black with an
/// alpha mask so macOS can tint it as a template for light/dark menu bars.
fn mark_rgba() -> Vec<u8> {
    let head = (SIZE as f32 / 2.0, SIZE as f32 * 0.38, SIZE as f32 * 0.26);
    let dot_y = SIZE as f32 * 0.74;
    let dot_r = SIZE as f32 * 0.07;
    let dots = [
        (SIZE as f32 * 0.27, dot_y, dot_r),
        (SIZE as f32 * 0.5, dot_y, dot_r),
        (SIZE as f32 * 0.73, dot_y, dot_r),
    ];

    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let mut coverage = disc(px, py, head);
            for dot in dots {
                coverage = coverage.max(disc(px, py, dot));
            }
            rgba.extend_from_slice(&[0, 0, 0, (coverage * 255.0) as u8]);
        }
    }
    rgba
}

/// Coverage of a pixel by a disc `(cx, cy, r)`, with ~1px antialiased edge.
fn disc(px: f32, py: f32, (cx, cy, r): (f32, f32, f32)) -> f32 {
    let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
    (r + 0.5 - dist).clamp(0.0, 1.0)
}
