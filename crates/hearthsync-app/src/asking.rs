//! Notifications that ask: an upload or download waiting for the user's OK gets a button that gives it, as the
//! window's own button does, and clicking the notification opens the settings window. Other notifications stay
//! plain (tauri-plugin-notification): a notification that waits for an answer keeps a thread waiting with it.

use crate::commands::send_msg;
use crate::window;
use crate::worker::{Msg, Shared};
use notify_rust::{Notification, NotificationResponse};
use std::sync::Arc;
use tauri::{AppHandle, Manager};

/// What a notification asks about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Download,
    Upload,
    /// Settings much smaller than the last upload: that choice is made in the window.
    Choose,
}

impl Ask {
    fn button(self) -> &'static str {
        match self {
            Ask::Download => "Download",
            Ask::Upload => "Upload",
            Ask::Choose => "Open HearthSync",
        }
    }
}

const NOT_NOW: &str = "Not now";

/// Shows the question, then acts on the answer when it comes: the button gives the OK (or opens the window when
/// the client no longer waits for it), a click on the notification opens the window, Not now leaves it waiting.
pub fn ask(app: &AppHandle, flavour: &str, title: &str, body: &str, what: Ask) {
    let (app, flavour, title, body) = (app.clone(), flavour.to_string(), title.to_string(), body.to_string());
    std::thread::spawn(move || {
        let identifier = app.config().identifier.clone();
        let mut notification = Notification::new();
        notification.summary(&title).body(&body).action(what.button(), what.button());
        #[cfg(windows)]
        {
            // A reminder stays on screen until answered: in the notification centre its buttons no longer reach
            // HearthSync.
            notification.urgency(notify_rust::Urgency::Critical).action(NOT_NOW, NOT_NOW);
            if !development_build() {
                notification.app_id(&identifier);
            }
        }
        #[cfg(target_os = "macos")]
        {
            use notify_rust::NsNotificationExt;
            notification.close_button(NOT_NOW);
            let _ = notify_rust::set_application(if tauri::is_dev() { "com.apple.Terminal" } else { &identifier });
        }
        let Ok(handle) = notification.show() else { return };
        let _ = handle.wait_for_response(|response: &NotificationResponse| match response {
            NotificationResponse::Action(button) if button == what.button() => {
                if still_waiting(&app, &flavour, what) {
                    send_msg(&app, Msg::Approve(flavour.clone()));
                } else {
                    window::open(&app);
                }
            }
            NotificationResponse::Default => window::open(&app),
            _ => {}
        });
    });
}

/// Whether the client still waits for the OK this button gives: it may have been given in the window since, or the
/// question changed.
fn still_waiting(app: &AppHandle, flavour: &str, what: Ask) -> bool {
    let Some(shared) = app.try_state::<Arc<Shared>>() else { return false };
    let flavours = shared.flavours.lock().unwrap();
    flavours.get(flavour).is_some_and(|s| match what {
        Ask::Download => s.pending_download.is_some(),
        Ask::Upload => s.pending_upload,
        Ask::Choose => false,
    })
}

/// A build run from cargo's target directory has no Start menu entry for its notifications to come from: they
/// borrow PowerShell's, as tauri-plugin-notification's do.
#[cfg(windows)]
fn development_build() -> bool {
    let dev = |dir: &std::path::Path| ["debug", "release"].iter().any(|kind| dir.ends_with(std::path::Path::new("target").join(kind)));
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(dev)).unwrap_or(false)
}
