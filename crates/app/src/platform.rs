//! macOS activation shims, cfg-gated to no-ops elsewhere.
//!
//! An accessory app has no Dock icon and no menu bar of its own — it lives in
//! the tray and is summoned. `activate()` pulls the app (and its summoned
//! window) to the front, which a hotkey-summoned window needs since the app
//! isn't the one the user just clicked.

// The packaged .app declares `LSUIElement` in its Info.plist, so a bundled
// launch is already accessory (no Dock icon, no launch flash) before this runs.
// This call still matters for unbundled runs — `cargo run`, the bare CLI binary
// launched as a UI — where there's no Info.plist to set the policy.
#[cfg(target_os = "macos")]
pub fn set_accessory_policy() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(mtm);
    let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

#[cfg(target_os = "macos")]
pub fn activate() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;

    let Some(mtm) = MainThreadMarker::new() else { return };
    NSApplication::sharedApplication(mtm).activate();
}

#[cfg(not(target_os = "macos"))]
pub fn set_accessory_policy() {}

#[cfg(not(target_os = "macos"))]
pub fn activate() {}
