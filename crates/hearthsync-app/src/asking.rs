//! Notifications that ask: an upload or download waiting for the user's OK gets a button that gives it, as the
//! window's own button does, and clicking the notification opens the settings window. Once the question is gone
//! (answered here or in the window, or no longer asked) its notification goes too. Other notifications stay plain
//! (tauri-plugin-notification): waiting on every notification would keep a thread polling for each on the Mac.

use crate::commands::send_msg;
use crate::window;
use crate::worker::{Msg, Shared};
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

/// Shows a client's question, in place of an earlier one; the answer is acted on when it comes. With notifications
/// off it waits in the window, under Status.
pub fn ask(app: &AppHandle, flavour: &str, question: &str, title: &str, body: &str, what: Ask) {
    if !crate::notifications_on(app) {
        platform::withdraw(app, flavour);
        return;
    }
    let reply = {
        let (app, flavour, question) = (app.clone(), flavour.to_string(), question.to_string());
        move |button: Option<String>| answer(&app, &flavour, &question, what, button)
    };
    platform::show(app, flavour, title, body, what.button(), reply);
}

/// Takes a client's question back: it was answered in the window, or isn't asked any more.
pub fn withdraw(app: &AppHandle, flavour: &str) {
    platform::withdraw(app, flavour);
}

/// The user's answer: a button (its label), or a click on the notification (`None`). The button gives the OK only
/// while the client still waits for what it asked about, not something newer in its place; otherwise it opens the
/// window, as a click does. Not now leaves it waiting.
fn answer(app: &AppHandle, flavour: &str, question: &str, what: Ask, button: Option<String>) {
    match button.as_deref() {
        None => window::open(app),
        Some(b) if b == what.button() => {
            if still_waiting(app, flavour, question) {
                send_msg(app, Msg::Approve(flavour.to_string()));
            } else {
                window::open(app);
            }
        }
        Some(_) => {}
    }
}

/// Whether the client still waits for the OK this question asked for (the worker's names: "upload",
/// "download:<computer>").
fn still_waiting(app: &AppHandle, flavour: &str, question: &str) -> bool {
    let Some(shared) = app.try_state::<Arc<Shared>>() else { return false };
    let flavours = shared.flavours.lock().unwrap();
    flavours.get(flavour).is_some_and(|s| match question.split_once(':') {
        None => question == "upload" && s.pending_upload,
        Some(("download", from)) => s.pending_download.as_deref() == Some(from),
        Some(_) => false,
    })
}

/// Windows: a toast of HearthSync's own, tagged with the client so it can be replaced and taken back. A reminder,
/// it stays on screen until answered.
#[cfg(windows)]
mod platform {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use tauri::AppHandle;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};
    use windows::core::{HSTRING, IInspectable, Interface};

    /// The notification centre's group for the questions; each is tagged with its client.
    const GROUP: &str = "ask";
    /// A build run from cargo's target directory has no Start menu entry for its notifications to come from: they
    /// borrow PowerShell's, as tauri-plugin-notification's do.
    const POWERSHELL: &str = "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe";

    /// The questions shown, to hide them again.
    static SHOWN: LazyLock<Mutex<HashMap<String, ToastNotification>>> = LazyLock::new(Default::default);

    pub fn show(app: &AppHandle, flavour: &str, title: &str, body: &str, button: &str, reply: impl Fn(Option<String>) + Send + 'static) {
        let shown = || -> windows::core::Result<ToastNotification> {
            let doc = XmlDocument::new()?;
            doc.LoadXml(&HSTRING::from(content(title, body, button)))?;
            let toast = ToastNotification::CreateToastNotification(&doc)?;
            toast.SetTag(&HSTRING::from(flavour))?;
            toast.SetGroup(&HSTRING::from(GROUP))?;
            toast.Activated(&TypedEventHandler::new(move |_, args| {
                reply(chosen(&args));
                Ok(())
            }))?;
            ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id(app)))?.Show(&toast)?;
            Ok(toast)
        };
        if let Ok(toast) = shown() {
            SHOWN.lock().unwrap().insert(flavour.to_string(), toast);
        }
    }

    pub fn withdraw(app: &AppHandle, flavour: &str) {
        let id = HSTRING::from(app_id(app));
        if let Some(toast) = SHOWN.lock().unwrap().remove(flavour)
            && let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&id)
        {
            let _ = notifier.Hide(&toast);
        }
        if let Ok(history) = ToastNotificationManager::History() {
            let _ = history.RemoveGroupedTagWithId(&HSTRING::from(flavour), &HSTRING::from(GROUP), &id);
        }
    }

    /// The button pressed (its label), or `None` for a click on the toast itself.
    fn chosen(args: &Option<IInspectable>) -> Option<String> {
        let args = args.as_ref()?.cast::<ToastActivatedEventArgs>().ok()?;
        Some(args.Arguments().ok()?.to_string()).filter(|a| !a.is_empty())
    }

    fn content(title: &str, body: &str, button: &str) -> String {
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
        format!(
            "<toast scenario=\"reminder\"><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual>\
             <actions><action content=\"{b}\" arguments=\"{b}\"/><action content=\"{n}\" arguments=\"{n}\"/></actions>\
             <audio silent=\"true\"/></toast>",
            esc(title),
            esc(body),
            b = esc(button),
            n = super::NOT_NOW,
        )
    }

    fn app_id(app: &AppHandle) -> String {
        let dev = |dir: &std::path::Path| ["debug", "release"].iter().any(|kind| dir.ends_with(std::path::Path::new("target").join(kind)));
        let development = std::env::current_exe().ok().and_then(|exe| exe.parent().map(dev)).unwrap_or(false);
        if development { POWERSHELL.to_string() } else { app.config().identifier.clone() }
    }
}

/// macOS: notify-rust, whose library waits on a thread for the answer; Not now is its close button. Taken back
/// from the notification centre by its title (the plain notifications have no button).
#[cfg(target_os = "macos")]
mod platform {
    use notify_rust::{Notification, NotificationResponse, NsNotificationExt};
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use tauri::AppHandle;

    /// Each client's question, by its title.
    static SHOWN: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

    pub fn show(app: &AppHandle, flavour: &str, title: &str, body: &str, button: &str, reply: impl Fn(Option<String>) + Send + 'static) {
        SHOWN.lock().unwrap().insert(flavour.to_string(), title.to_string());
        let identifier = if tauri::is_dev() { "com.apple.Terminal".to_string() } else { app.config().identifier.clone() };
        let (title, body, button) = (title.to_string(), body.to_string(), button.to_string());
        std::thread::spawn(move || {
            let _ = notify_rust::set_application(&identifier);
            let mut notification = Notification::new();
            notification.summary(&title).body(&body).action(&button, &button).close_button(super::NOT_NOW);
            let Ok(handle) = notification.show() else { return };
            let _ = handle.wait_for_response(|response: &NotificationResponse| match response {
                NotificationResponse::Action(chosen) => reply(Some(chosen.clone())),
                NotificationResponse::Default => reply(None),
                _ => {}
            });
        });
    }

    pub fn withdraw(app: &AppHandle, flavour: &str) {
        let Some(title) = SHOWN.lock().unwrap().remove(flavour) else { return };
        let _ = app.run_on_main_thread(move || remove_delivered(&title));
    }

    /// Removes the delivered notifications with this title and a button: the waiting thread then ends.
    #[allow(deprecated)]
    fn remove_delivered(title: &str) {
        use objc2_foundation::NSUserNotificationCenter;
        let center = NSUserNotificationCenter::defaultUserNotificationCenter();
        for notification in center.deliveredNotifications().iter() {
            if notification.hasActionButton() && notification.title().is_some_and(|t| t.to_string() == title) {
                center.removeDeliveredNotification(&notification);
            }
        }
    }
}

/// Linux: notify-rust over D-Bus, a thread waiting for the answer as on the Mac. Desktops differ: GNOME and KDE
/// show the buttons, others offer them from a menu (Omarchy's mako) or a click, and a notification server without
/// actions gets a plain notification: the OK is then given in the window. A reminder, it stays until answered;
/// taken back by closing it, which ends the waiting thread. Each question is numbered, and a thread acts only for
/// its client's current one: a question taken back or replaced while it was being shown is closed again at once.
#[cfg(target_os = "linux")]
mod platform {
    use notify_rust::{Notification, Timeout};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{LazyLock, Mutex};
    use tauri::AppHandle;

    /// Each client's current question: its number, and its notification's id once shown with buttons.
    static SHOWN: LazyLock<Mutex<HashMap<String, (u64, Option<u32>)>>> = LazyLock::new(Default::default);
    static ASKED: AtomicU64 = AtomicU64::new(0);

    fn current(flavour: &str, number: u64) -> bool {
        SHOWN.lock().unwrap().get(flavour).is_some_and(|(n, _)| *n == number)
    }

    pub fn show(app: &AppHandle, flavour: &str, title: &str, body: &str, button: &str, reply: impl Fn(Option<String>) + Send + 'static) {
        withdraw(app, flavour);
        let number = ASKED.fetch_add(1, Ordering::Relaxed);
        SHOWN.lock().unwrap().insert(flavour.to_string(), (number, None));
        let (flavour, title, body, button) = (flavour.to_string(), title.to_string(), body.to_string(), button.to_string());
        std::thread::spawn(move || {
            let actions = notify_rust::get_capabilities().is_ok_and(|caps| caps.iter().any(|c| c == "actions"));
            let mut notification = Notification::new();
            notification.appname("HearthSync").summary(&title).body(&body);
            if actions {
                // "default" is a click on the notification itself.
                notification.action("default", "Open HearthSync").action(&button, &button).action("not-now", super::NOT_NOW);
                notification.timeout(Timeout::Never);
            }
            let Ok(handle) = notification.show() else { return };
            if !actions {
                return;
            }
            {
                let mut shown = SHOWN.lock().unwrap();
                match shown.get_mut(&flavour) {
                    Some((n, id)) if *n == number => *id = Some(handle.id()),
                    _ => {
                        drop(shown);
                        handle.close();
                        return;
                    }
                }
            }
            handle.wait_for_action(|action| {
                if !current(&flavour, number) {
                    return;
                }
                match action {
                    "default" => reply(None),
                    chosen if chosen == button => reply(Some(chosen.to_string())),
                    _ => {}
                }
            });
            let mut shown = SHOWN.lock().unwrap();
            if shown.get(&flavour).is_some_and(|(n, _)| *n == number) {
                shown.remove(&flavour);
            }
        });
    }

    pub fn withdraw(_app: &AppHandle, flavour: &str) {
        let Some((_, Some(id))) = SHOWN.lock().unwrap().remove(flavour) else { return };
        // Closed through a notification shown in its place (the same id), which the waiting thread hears closed.
        if let Ok(handle) = Notification::new().appname("HearthSync").id(id).show() {
            handle.close();
        }
    }
}
