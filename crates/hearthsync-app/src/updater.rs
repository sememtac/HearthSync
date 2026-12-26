//! Self-updates from the latest published GitHub release. An update is installed only while no synced WoW
//! client is running and no sync is in progress, then the app restarts.

use crate::worker::Shared;
use hearthsync_core::game;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::UpdaterExt;

const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

fn notify(app: &AppHandle, body: &str) {
    let _ = app.notification().builder().title("HearthSync").body(body).show();
}

/// No synced game running and no sync in progress.
fn safe_to_restart(shared: &Shared) -> bool {
    let config = shared.config.lock().unwrap().clone();
    !shared.busy.load(Ordering::SeqCst) && !config.enabled().iter().any(|(_, dir, _)| game::wow_running(dir))
}

/// Checks once. `manual` reports "up to date" too, and installs even with automatic updates off.
pub fn check(app: &AppHandle, shared: &Shared, manual: bool) {
    let result = tauri::async_runtime::block_on(async {
        let update = app.updater()?.check().await?;
        Ok::<_, tauri_plugin_updater::Error>(update)
    });
    let update = match result {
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
    while !safe_to_restart(shared) {
        std::thread::sleep(Duration::from_secs(30));
    }
    notify(app, &format!("Updating HearthSync to {}…", update.version));
    let installed = tauri::async_runtime::block_on(update.download(|_, _| {}, || {})).and_then(|bytes| {
        // The installer replaces the settings window's program too, which mustn't be running then.
        crate::window::close();
        update.install(bytes)
    });
    match installed {
        Ok(()) => app.restart(),
        Err(e) => notify(app, &format!("Update didn't install: {e}")),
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
