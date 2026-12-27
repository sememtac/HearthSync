//! The Mac's touches for a window without a system frame: rounded corners, as a Mac window has, and coming back
//! after Cmd+H hid it.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSColor, NSView};
use objc2_quartz_core::kCACornerCurveContinuous;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// A Mac window's corner radius, in points.
const RADIUS: f64 = 10.0;

/// Runs `f` with the window's view. `window::run` calls back on the main thread, where AppKit has to be used.
fn with_view(window: &(impl HasWindowHandle + ?Sized), f: impl FnOnce(&NSView)) {
    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    if MainThreadMarker::new().is_none() {
        return;
    }
    // SAFETY: the handle's view lives as long as the window, and this is the main thread.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    f(view);
}

/// Rounds the corners: the view's layer clips to them (the picture is drawn in a layer inside it), and the window
/// itself is clear outside them, its shadow following.
pub fn round_corners(window: &(impl HasWindowHandle + ?Sized)) {
    with_view(window, |view| {
        view.setWantsLayer(true);
        if let Some(layer) = view.layer() {
            layer.setCornerRadius(RADIUS);
            // SAFETY: a constant of Core Animation's.
            layer.setCornerCurve(unsafe { kCACornerCurveContinuous });
            layer.setMasksToBounds(true);
        }
        if let Some(window) = view.window() {
            window.setOpaque(false);
            window.setBackgroundColor(Some(&NSColor::clearColor()));
            window.invalidateShadow();
        }
    });
}

/// Works the shadow out again from the window's shape: macOS keeps the one from before.
pub fn refresh_shadow(window: &(impl HasWindowHandle + ?Sized)) {
    with_view(window, |view| {
        if let Some(window) = view.window() {
            window.invalidateShadow();
        }
    });
}

/// Shows the window again after Cmd+H hid it: focusing a hidden window does nothing.
pub fn unhide() {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).unhide(None);
    }
}
