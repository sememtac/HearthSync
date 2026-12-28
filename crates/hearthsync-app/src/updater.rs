//! Self-updates from the latest published GitHub release. An update is installed only while no synced WoW
//! client is running and no sync is in progress, then the app restarts. One found while WoW runs waits for it to
//! quit, and says so.

use crate::worker::Shared;
use hearthsync_config::window::Push;
use hearthsync_core::game;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::{Update, UpdaterExt};

const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

/// The version of an update found and waiting to install (or installing). A check meanwhile only says so, rather
/// than starting a second wait that would install alongside it.
static WAITING: Mutex<Option<String>> = Mutex::new(None);

/// The version waiting for WoW to quit, which the window shows too (a notification is easily missed).
static FOR_WOW: Mutex<Option<String>> = Mutex::new(None);

/// An update ready and waiting for WoW to quit, for the window to say so.
pub fn waiting_for_wow() -> Option<String> {
    FOR_WOW.lock().unwrap().clone()
}

fn set_waiting_for_wow(version: Option<String>) {
    *FOR_WOW.lock().unwrap() = version;
    crate::window::push(Push::State);
}

fn notify(app: &AppHandle, body: &str) {
    let _ = app.notification().builder().title("HearthSync").body(body).show();
}

/// A synced WoW client running here.
fn playing(shared: &Shared) -> bool {
    let config = shared.config.lock().unwrap().clone();
    config.enabled().iter().any(|(_, dir, _)| game::wow_running(dir))
}

/// No synced game running and no sync in progress.
fn safe_to_restart(shared: &Shared) -> bool {
    !shared.busy.load(Ordering::SeqCst) && !playing(shared)
}

fn waits_for_wow(version: &str) -> String {
    format!("HearthSync {version} is ready. It will install when you quit WoW.")
}

fn newest(app: &AppHandle) -> Result<Option<Update>, tauri_plugin_updater::Error> {
    tauri::async_runtime::block_on(async { app.updater()?.check().await })
}

/// Checks once. `manual` reports "up to date" too, and installs even with automatic updates off.
pub fn check(app: &AppHandle, shared: &Shared, manual: bool) {
    if let Some(version) = WAITING.lock().unwrap().clone() {
        if manual && playing(shared) {
            notify(app, &waits_for_wow(&version));
        }
        return;
    }
    let mut update = match newest(app) {
        Ok(Some(update)) => update,
        Ok(None) => {
            if manual {
                notify(app, &format!("Up to date ({}).", app.package_info().version));
            }
            return;
        }
        Err(e) => {
            if manual {
                notify(app, &format!("Couldn't check for updates: {e}"));
            }
            return;
        }
    };
    let auto = shared.config.lock().unwrap().auto_update;
    if !auto && !manual {
        notify(app, &format!("HearthSync {} available. Install via Check for updates.", update.version));
        return;
    }
    {
        let mut waiting = WAITING.lock().unwrap();
        if waiting.is_some() {
            return; // another check got here first
        }
        *waiting = Some(update.version.clone());
    }
    if !safe_to_restart(shared) {
        if playing(shared) {
            notify(app, &waits_for_wow(&update.version));
            set_waiting_for_wow(Some(update.version.clone()));
        }
        while !safe_to_restart(shared) {
            std::thread::sleep(Duration::from_secs(30));
        }
        set_waiting_for_wow(None);
        // The wait can last days: install what's newest by then.
        if let Ok(Some(newer)) = newest(app) {
            update = newer;
        }
    }
    notify(app, &format!("Updating HearthSync to {}…", update.version));
    let installed = tauri::async_runtime::block_on(update.download(|_, _| {}, || {})).and_then(|bytes| {
        // The installer replaces the settings window's program too, which mustn't be running then.
        crate::window::close();
        update.install(bytes)
    });
    match installed {
        Ok(()) => app.restart(),
        Err(e) => {
            *WAITING.lock().unwrap() = None;
            notify(app, &format!("Update didn't install: {e}"));
        }
    }
}

pub fn spawn(app: AppHandle, shared: Arc<Shared>) {
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        loop {
            check(&app, &shared, false);
            std::thread::sleep(CHECK_EVERY);
        }
    });
}
