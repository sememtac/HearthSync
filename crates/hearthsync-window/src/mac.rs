//! The Mac's touches for a window without a system frame: rounded corners, as a Mac window has, resizing from its
//! edges, and Cmd+H.

use iced::window::Direction;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSColor, NSEvent, NSView};
use objc2_foundation::{NSPoint, NSRect};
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

/// An edge or corner being dragged. macOS can't be asked to resize a frameless window (it only does so from a thin
/// strip of its own at the very edge), so the window follows the mouse from here.
#[derive(Debug, Clone, Copy)]
pub struct EdgeDrag {
    direction: Direction,
    /// The window's frame and the mouse when the drag began, in screen points (y runs up).
    frame: NSRect,
    mouse: NSPoint,
}

impl EdgeDrag {
    pub fn start(window: &(impl HasWindowHandle + ?Sized), direction: Direction) -> Option<EdgeDrag> {
        let mut drag = None;
        with_view(window, |view| {
            if let Some(window) = view.window() {
                drag = Some(EdgeDrag { direction, frame: window.frame(), mouse: NSEvent::mouseLocation() });
            }
        });
        drag
    }

    /// Resizes the window to where the mouse is, the opposite edges staying put. False once the button is up (its
    /// release can go unseen): the drag is over.
    pub fn follow(&self, window: &(impl HasWindowHandle + ?Sized), min_width: f64, min_height: f64) -> bool {
        use Direction::*;
        if NSEvent::pressedMouseButtons() & 1 == 0 {
            return false;
        }
        with_view(window, |view| {
            let Some(window) = view.window() else { return };
            let mouse = NSEvent::mouseLocation();
            let (dx, dy) = (mouse.x - self.mouse.x, mouse.y - self.mouse.y);
            let start = self.frame;
            let mut frame = start;
            match self.direction {
                East | NorthEast | SouthEast => frame.size.width = (start.size.width + dx).max(min_width),
                West | NorthWest | SouthWest => {
                    frame.size.width = (start.size.width - dx).max(min_width);
                    frame.origin.x = start.origin.x + start.size.width - frame.size.width;
                }
                North | South => {}
            }
            match self.direction {
                North | NorthEast | NorthWest => frame.size.height = (start.size.height + dy).max(min_height),
                South | SouthEast | SouthWest => {
                    frame.size.height = (start.size.height - dy).max(min_height);
                    frame.origin.y = start.origin.y + start.size.height - frame.size.height;
                }
                East | West => {}
            }
            window.setFrame_display(frame, true);
        });
        true
    }
}

/// Drops the menu the window program gets from winit (About, Hide, Quit): a menu-bar app shows no menu bar, and its
/// Hide did nothing. Cmd+W, Cmd+H and Cmd+Q are the window's own instead.
pub fn drop_menu() {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).setMainMenu(None);
    }
}

/// After Cmd+H has put the window away: the app steps back, so the one before it comes to the front.
pub fn hide() {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).hide(None);
    }
}

/// Shows the window again after Cmd+H hid it: focusing a hidden window does nothing.
pub fn unhide() {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).unhide(None);
    }
}
