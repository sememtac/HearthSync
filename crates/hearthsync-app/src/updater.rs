//! Self-updates from the latest published GitHub release. An update is installed only while no synced WoW
//! client is running and no sync is in progress, then the app restarts. One found while WoW runs waits for it to
//! quit, and says so.

use crate::worker::Shared;
use hearthsync_config::window::Push;
use hearthsync_core::game;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::{Update, UpdaterExt};

const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
/// After a check that couldn't reach GitHub (the network not back yet after waking, say).
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
/// How often the clock is looked at between checks.
const TICK: Duration = Duration::from_secs(60);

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

/// A notification: always for a check the user asked for (`manual`), otherwise only with notifications on.
fn notify(app: &AppHandle, manual: bool, body: &str) {
    if manual || crate::notifications_on(app) {
        let _ = app.notification().builder().title("HearthSync").body(body).show();
    }
}

/// A synced WoW client running here.
fn playing(shared: &Shared) -> bool {
    let config = shared.config.lock().unwrap().clone();
    config.enabled().iter().any(|(_, dir, _)| game::wow_running(dir))
}

/// No synced game running and no sync in progress.
fn safe_to_restart(shared: &Shared) -> bool {
    shared.busy.load(Ordering::SeqCst) == 0 && !playing(shared)
}

fn waits_for_wow(version: &str) -> String {
    format!("HearthSync {version} is ready. Installation will start when you quit WoW.")
}

fn newest(app: &AppHandle) -> Result<Option<Update>, tauri_plugin_updater::Error> {
    tauri::async_runtime::block_on(async { app.updater()?.check().await })
}

/// Whether this copy updates itself. On Linux only the AppImage does: one a package manager installed (unpacked, not
/// run as an AppImage) is updated by it.
fn updates_itself() -> bool {
    !cfg!(target_os = "linux") || std::env::var_os("APPIMAGE").is_some()
}

/// Checks once. `manual` reports "up to date" too, and installs even with automatic updates off. Whether GitHub
/// answered (an update already waiting counts).
pub fn check(app: &AppHandle, shared: &Shared, manual: bool) -> bool {
    if let Some(version) = WAITING.lock().unwrap().clone() {
        if manual && playing(shared) {
            notify(app, manual, &waits_for_wow(&version));
        }
        return true;
    }
    let update = match newest(app) {
        Ok(Some(update)) => update,
        Ok(None) => {
            if manual {
                notify(app, manual, &format!("Up to date ({}).", app.package_info().version));
            }
            return true;
        }
        Err(e) => {
            if manual {
                notify(app, manual, &format!("Could not check for updates: {e}"));
            }
            return false;
        }
    };
    if !updates_itself() {
        notify(app, manual, &format!("HearthSync {} available. Update it with your package manager.", update.version));
        return true;
    }
    let auto = shared.config.lock().unwrap().auto_update;
    if !auto && !manual {
        notify(app, manual, &format!("HearthSync {} available. Install via Check for updates.", update.version));
        return true;
    }
    {
        let mut waiting = WAITING.lock().unwrap();
        if waiting.is_some() {
            return true; // another check got here first
        }
        *waiting = Some(update.version.clone());
    }
    if playing(shared) {
        notify(app, manual, &waits_for_wow(&update.version));
        set_waiting_for_wow(Some(update.version.clone()));
    }
    let installed = install_when_safe(&Real { app, shared, manual });
    set_waiting_for_wow(None);
    match installed {
        // The sync lock is held until the restart: no sync starts in between.
        Ok(Some(_lock)) => app.restart(),
        Ok(None) => *WAITING.lock().unwrap() = None,
        Err(e) => {
            *WAITING.lock().unwrap() = None;
            notify(app, manual, &format!("Update did not install: {e}"));
        }
    }
    true
}

/// What installing an update takes, so the order of its steps can be tried without GitHub, a game or an installer.
trait Installs {
    /// A release found.
    type Found;
    /// The sync lock, held.
    type Lock;
    fn newest(&self) -> Result<Option<Self::Found>, String>;
    fn version(found: &Self::Found) -> String;
    fn download(&self, found: &Self::Found) -> Result<Vec<u8>, String>;
    /// No synced WoW running and no sync in progress.
    fn safe(&self) -> bool;
    /// The sync lock, without which neither the app nor the command line syncs; `None` while a sync holds it.
    fn lock(&self) -> Option<Self::Lock>;
    fn install(&self, found: Self::Found, bytes: Vec<u8>) -> Result<(), String>;
    /// Half a minute, between looks.
    fn pause(&self);
}

/// Waits until it's safe, then installs the newest release: downloaded first, then installed only if it's still
/// safe (WoW may have started while it downloaded, or a sync), holding the sync lock. A failed look for the newest
/// is tried again, never taken to mean an earlier find is the newest. The lock, still held, once it's installed;
/// `None` when there's nothing newer after all.
fn install_when_safe<I: Installs>(it: &I) -> Result<Option<I::Lock>, String> {
    let mut downloaded: Option<(String, Vec<u8>)> = None;
    loop {
        while !it.safe() {
            it.pause();
        }
        let found = match it.newest() {
            Ok(Some(found)) => found,
            Ok(None) => return Ok(None),
            Err(_) => {
                it.pause();
                continue;
            }
        };
        let version = I::version(&found);
        let bytes = match downloaded.take() {
            Some((had, bytes)) if had == version => bytes,
            _ => it.download(&found)?,
        };
        match it.lock() {
            Some(lock) if it.safe() => {
                it.install(found, bytes)?;
                return Ok(Some(lock));
            }
            _ => {
                downloaded = Some((version, bytes));
                it.pause();
            }
        }
    }
}

/// The real thing: GitHub's latest release, this computer's games and sync lock, the installer.
struct Real<'a> {
    app: &'a AppHandle,
    shared: &'a Shared,
    manual: bool,
}

impl Installs for Real<'_> {
    type Found = Update;
    type Lock = hearthsync_config::Lock;
    fn newest(&self) -> Result<Option<Update>, String> {
        newest(self.app).map_err(|e| e.to_string())
    }
    fn version(found: &Update) -> String {
        found.version.clone()
    }
    fn download(&self, found: &Update) -> Result<Vec<u8>, String> {
        tauri::async_runtime::block_on(found.download(|_, _| {}, || {})).map_err(|e| e.to_string())
    }
    fn safe(&self) -> bool {
        safe_to_restart(self.shared)
    }
    fn lock(&self) -> Option<hearthsync_config::Lock> {
        hearthsync_config::try_lock(&self.shared.data_dir, hearthsync_config::SYNC_LOCK).ok().flatten()
    }
    fn install(&self, found: Update, bytes: Vec<u8>) -> Result<(), String> {
        notify(self.app, self.manual, &format!("Updating HearthSync to {}…", found.version));
        // The installer replaces the settings window's program too, which mustn't be running then.
        crate::window::close();
        found.install(bytes).map_err(|e| e.to_string())
    }
    fn pause(&self) {
        std::thread::sleep(Duration::from_secs(30));
    }
}

/// Checks a minute after the start, then every `CHECK_EVERY` by the clock (`RETRY_AFTER` after one that failed). By
/// the clock, not a long sleep: a sleep doesn't count the time the computer spends asleep (macOS, and Windows since
/// 8), so a Mac asleep most of the day would go days without a check. Looking every `TICK`, a check that came due
/// while it slept comes within a minute of waking.
pub fn spawn(app: AppHandle, shared: Arc<Shared>) {
    // A copy its package manager updates is looked at only when asked (Check for updates).
    if !updates_itself() {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        // When the last check started, and how long until the next.
        let mut last: Option<(SystemTime, Duration)> = None;
        loop {
            let now = SystemTime::now();
            if last.is_none_or(|(at, wait)| due(at, wait, now)) {
                let answered = check(&app, &shared, false);
                last = Some((now, if answered { CHECK_EVERY } else { RETRY_AFTER }));
            }
            std::thread::sleep(TICK);
        }
    });
}

/// Whether `wait` has passed since `at`, by the clock; one set back before `at` counts as passed.
fn due(at: SystemTime, wait: Duration, now: SystemTime) -> bool {
    now.duration_since(at).map_or(true, |since| since >= wait)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    /// Answers in turn (then: safe, nothing newer, the lock free), and writes down what was done.
    struct Fake {
        safe: RefCell<VecDeque<bool>>,
        newest: RefCell<VecDeque<Result<Option<String>, String>>>,
        locks: RefCell<VecDeque<bool>>,
        log: RefCell<Vec<String>>,
    }

    impl Fake {
        fn new(safe: &[bool], newest: &[Result<Option<&str>, &str>], locks: &[bool]) -> Fake {
            Fake {
                safe: RefCell::new(safe.iter().copied().collect()),
                newest: RefCell::new(newest.iter().map(|n| (*n).map(|v| v.map(String::from)).map_err(String::from)).collect()),
                locks: RefCell::new(locks.iter().copied().collect()),
                log: RefCell::default(),
            }
        }

        fn note(&self, what: String) {
            self.log.borrow_mut().push(what);
        }
    }

    impl Installs for Fake {
        type Found = String;
        type Lock = ();
        fn newest(&self) -> Result<Option<String>, String> {
            self.note("look".into());
            self.newest.borrow_mut().pop_front().unwrap_or(Ok(None))
        }
        fn version(found: &String) -> String {
            found.clone()
        }
        fn download(&self, found: &String) -> Result<Vec<u8>, String> {
            self.note(format!("download {found}"));
            Ok(found.clone().into_bytes())
        }
        fn safe(&self) -> bool {
            self.safe.borrow_mut().pop_front().unwrap_or(true)
        }
        fn lock(&self) -> Option<()> {
            self.locks.borrow_mut().pop_front().unwrap_or(true).then_some(())
        }
        fn install(&self, found: String, bytes: Vec<u8>) -> Result<(), String> {
            assert_eq!(bytes, found.as_bytes(), "installs what was downloaded for it");
            self.note(format!("install {found}"));
            Ok(())
        }
        fn pause(&self) {
            self.note("wait".into());
        }
    }

    #[test]
    fn wow_started_while_it_downloaded_is_waited_out_then_the_newest_installs() {
        // Safe to start; WoW starts during the download (not safe at the last look, nor the next), then quits, and a
        // newer release is out by then.
        let fake = Fake::new(&[true, false, false, true], &[Ok(Some("0.6.6")), Ok(Some("0.6.7"))], &[]);
        assert!(install_when_safe(&fake).unwrap().is_some());
        assert_eq!(*fake.log.borrow(), ["look", "download 0.6.6", "wait", "wait", "look", "download 0.6.7", "install 0.6.7"]);
    }

    #[test]
    fn a_sync_holding_the_lock_is_waited_out_without_downloading_again() {
        let fake = Fake::new(&[], &[Ok(Some("0.6.6")), Ok(Some("0.6.6"))], &[false]);
        assert!(install_when_safe(&fake).unwrap().is_some());
        assert_eq!(*fake.log.borrow(), ["look", "download 0.6.6", "wait", "look", "install 0.6.6"]);
    }

    #[test]
    fn a_failed_look_is_tried_again_not_taken_for_an_earlier_find() {
        let fake = Fake::new(&[], &[Err("offline"), Ok(Some("0.6.7"))], &[]);
        assert!(install_when_safe(&fake).unwrap().is_some());
        assert_eq!(*fake.log.borrow(), ["look", "wait", "look", "download 0.6.7", "install 0.6.7"]);
    }

    #[test]
    fn nothing_newer_after_all_installs_nothing() {
        let fake = Fake::new(&[], &[Ok(None)], &[]);
        assert!(install_when_safe(&fake).unwrap().is_none());
        assert_eq!(*fake.log.borrow(), ["look"]);
    }

    #[test]
    fn a_check_comes_due_by_the_clock_so_time_asleep_counts() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        assert!(!due(at, CHECK_EVERY, at + CHECK_EVERY - TICK));
        assert!(due(at, CHECK_EVERY, at + CHECK_EVERY));
        assert!(due(at, CHECK_EVERY, at + Duration::from_secs(30 * 3600)), "asleep a day: due on waking");
        assert!(!due(at, RETRY_AFTER, at + RETRY_AFTER - TICK) && due(at, RETRY_AFTER, at + RETRY_AFTER));
        assert!(due(at, CHECK_EVERY, at - TICK), "a clock set back");
    }
}
