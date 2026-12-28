//! The background loop: watches each synced flavour's WoW client and runs the sync engine when the game
//! starts (claim), exits (upload), and every minute while it's closed (pull another machine's settings).
//! It keeps a per-flavour picture for the window and tray: which computer has the latest settings, who is
//! playing, and what is waiting for the user's OK.

use crate::asking::Ask;
use hearthsync_config::window::{FlavourStatus, changes_summary};
use hearthsync_config::{Config, flavour_label};
use hearthsync_core::errors::{self, ErrorKind};
use hearthsync_core::game;
use hearthsync_core::sync::{Action, Engine, GC_GRACE, Head, Outcome, Progress, ProgressFn, Remote, Step, SyncState};
use hearthsync_core::storage::{Provider, Storage};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub enum Msg {
    SyncNow,
    /// The user OK'd the pending upload or download of a flavour.
    Approve(String),
    /// A job the user asked for in the window, for a flavour.
    Job(Job, String),
}

/// A job the user asked for in the window, run on its flavour's next pass.
#[derive(Clone, PartialEq)]
pub enum Job {
    /// Back up this computer's files, replacing the backup in the storage.
    Backup,
    /// Load the backup onto this computer.
    Restore,
    /// Delete everything uploaded (syncs, pieces, backup) from the storage.
    Remove,
    /// Delete the backup (and the pieces only it used) from the storage.
    RemoveBackup,
    /// Drop this computer's session waiting to upload (kept as a spare copy) and download the latest instead.
    KeepRemote,
    /// Go back to a version from the History window (`Engine::history`'s id).
    RestoreVersion(String),
}

impl Job {
    /// What the client's card says while the job waits its turn.
    pub fn waiting(&self) -> &'static str {
        match self {
            Job::Backup => "Waiting to back up",
            Job::Restore => "Waiting to load the backup",
            Job::Remove => "Waiting to remove the uploaded files",
            Job::RemoveBackup => "Waiting to remove the backup",
            Job::KeepRemote => "Waiting to download the latest",
            Job::RestoreVersion(_) => "Waiting to load that version",
        }
    }
}

impl Shared {
    pub fn provider(&self) -> Arc<dyn Provider> {
        self.provider.read().unwrap().clone()
    }
}

pub struct Shared {
    /// The storage provider (Google Drive, a synced folder...); replaced when the user switches storage.
    pub provider: std::sync::RwLock<Arc<dyn Provider>>,
    pub config: Mutex<Config>,
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
    pub status: Mutex<String>,
    pub flavours: Mutex<BTreeMap<String, FlavourStatus>>,
    /// A sync is running; the updater waits for it.
    pub busy: AtomicBool,
    /// Where the storage keeps the files, as the user knows it (the Drive folder's current name).
    pub location: Mutex<Option<String>>,
    /// Each client's linked addon folders, with when they were worked out (`commands::linked_addons`).
    pub linked: Mutex<HashMap<String, (Instant, Vec<String>)>>,
}

/// What the worker reports: a status line, notifications, and "the picture changed".
pub trait Ui: Send + Sync + 'static {
    fn status(&self, text: &str);
    fn notify(&self, title: &str, body: &str);
    /// A notification asking for the OK an upload or download waits for, with a button that gives it.
    fn ask(&self, flavour: &str, title: &str, body: &str, what: Ask);
    /// Takes that notification back: the question was answered, or isn't asked any more.
    fn withdraw(&self, flavour: &str);
    fn changed(&self);
    /// Opens the window and brings it to the front (something needs the user's attention).
    fn attention(&self);
}

const TICK: Duration = Duration::from_secs(5);
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// 0..=100 across all pieces, counting bytes within the current one.
pub fn percent(p: &Progress) -> u32 {
    let within = if p.total > 0 { p.bytes as f64 / p.total as f64 } else { 0.0 };
    let done = (p.piece.saturating_sub(1) as f64 + within) / p.pieces.max(1) as f64;
    (done * 100.0).round().clamp(0.0, 100.0) as u32
}

fn progress_line(label: &str, p: &Progress) -> String {
    match p.step {
        Step::Checking => format!("{label}: checking files {} of {}", p.piece, p.pieces),
        Step::Uploading => format!("{label}: uploading {} of {} ({}%)", p.piece, p.pieces, percent(p)),
        Step::Downloading => format!("{label}: downloading {} of {} ({}%)", p.piece, p.pieces, percent(p)),
    }
}

/// Reports a flavour's progress to the window and tray, at most a few times a second.
fn progress_reporter<U: Ui>(shared: Arc<Shared>, ui: Arc<U>, name: String, label: String) -> ProgressFn {
    let last: Mutex<Option<(Instant, usize)>> = Mutex::new(None);
    let started = Instant::now();
    Arc::new(move |p: &Progress| {
        if p.step == Step::Checking && started.elapsed() < SHOW_CHECKING_AFTER {
            return;
        }
        let mut last = last.lock().unwrap();
        // Each new piece of a transfer shows at once; a file check (a step per addon) a few times a second.
        let new_piece = p.step != Step::Checking && last.is_none_or(|(_, piece)| piece != p.piece);
        if !new_piece && last.is_some_and(|(t, _)| t.elapsed() < PROGRESS_EVERY) {
            return;
        }
        *last = Some((Instant::now(), p.piece));
        shared.flavours.lock().unwrap().entry(name.clone()).or_default().progress = Some(p.clone());
        // Kept as the status line too, so the window's next look at the state agrees with what was just pushed.
        let line = progress_line(&label, p);
        ui.status(&line);
        *shared.status.lock().unwrap() = line;
        ui.changed();
    })
}
const IDLE_EVERY: Duration = Duration::from_secs(60);
/// How often an idle check also scans this computer's files when nothing is new in the storage. The files
/// change while WoW runs (scanned when it quits) or when addons are updated outside the game.
const SCAN_EVERY: Duration = Duration::from_secs(600);
/// How long a client may stay busy (waiting for files to arrive in a shared directory, say) before HearthSync
/// says so; a piece that never arrives would otherwise wait in silence.
const BUSY_NOTICE_AFTER: Duration = Duration::from_secs(1800);
/// A file check shorter than this isn't shown, so routine checks don't flash in the window.
const SHOW_CHECKING_AFTER: Duration = Duration::from_secs(1);
/// While offline or while the storage is busy, checks back off up to this.
const IDLE_MAX: Duration = Duration::from_secs(600);

/// How the window and notifications put a failure, and whether to check again later than usual.
struct Failure {
    text: String,
    /// A notification, sent once per kind until syncing works again; None for quiet ones.
    notify: Option<String>,
    back_off: bool,
}

impl Failure {
    /// What to tell the user about an action they asked for just now: always something.
    fn notice(&self) -> &str {
        self.notify.as_deref().unwrap_or(&self.text)
    }
}

/// Runs an engine call, turning a panic (on data it didn't expect) into an error that's shown and retried like any
/// other, so syncing never stops quietly behind a tray icon that looks fine.
fn guarded<T>(call: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).unwrap_or_else(|panic| {
        let what = panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied());
        Err(anyhow::anyhow!("unexpected error ({})", what.unwrap_or("no details")))
    })
}

fn describe(e: &anyhow::Error, what: &str, provider: &dyn Provider) -> Failure {
    let name = provider.name();
    match errors::kind_of(e) {
        ErrorKind::Offline => Failure { text: "Offline; will retry".into(), notify: None, back_off: true },
        ErrorKind::Busy => Failure { text: format!("{name} is busy; will retry"), notify: None, back_off: true },
        ErrorKind::SignedOut => {
            let _ = provider.sign_out();
            Failure {
                text: format!("Signed out of {name}: sign in again"),
                notify: Some(format!("Your {name} sign-in expired. Open HearthSync and sign in again.")),
                back_off: false,
            }
        }
        ErrorKind::Full => Failure {
            text: format!("{name} is full"),
            notify: Some(format!("{name} is full. Free up space and HearthSync carries on.")),
            back_off: true,
        },
        ErrorKind::Damaged => Failure {
            text: format!("{what}: {e:#}"),
            notify: Some(format!("{what}: a sync file on {name} is damaged. {e:#}")),
            back_off: true,
        },
        ErrorKind::NotFound | ErrorKind::Other => {
            Failure { text: format!("{what}: {e:#}"), notify: Some(format!("{what}: {e:#}")), back_off: false }
        }
    }
}

/// What each client's latest sync and backup take up in the storage. Working it out lists the pieces (a request),
/// so it's done again only when either of them changed.
#[derive(Default)]
struct Sizes(HashMap<String, (String, LatestAndBackup)>);

/// Bytes the latest sync and the backup take up, where known.
type LatestAndBackup = (Option<u64>, Option<u64>);

impl Sizes {
    fn of<R: Remote>(&mut self, engine: &Engine<R>, head: &Head, backup: Option<&SyncState>) -> LatestAndBackup {
        let key = format!("{}/{}", head.sync.as_ref().map_or("", |s| s.hash.as_str()), backup.map_or("", |b| b.hash.as_str()));
        if let Some((seen, sizes)) = self.0.get(&engine.flavour)
            && *seen == key
        {
            return *sizes;
        }
        match guarded(|| engine.sizes(head, backup)) {
            Ok(sizes) => {
                self.0.insert(engine.flavour.clone(), (key, sizes));
                sizes
            }
            Err(_) => (None, None),
        }
    }
}

fn read_head(status: &mut FlavourStatus, head: &Head, config: &Config, running_here: bool) {
    let me = &config.machine;
    if let Some(sync) = &head.sync {
        status.source = Some(sync.machine.name.clone());
        status.source_is_me = sync.machine.id == me.id;
        status.source_time = Some(sync.created_at);
    }
    let open = head.claim.as_ref().filter(|c| c.active());
    status.playing_here = running_here;
    status.playing_on = if running_here {
        Some(me.name.clone())
    } else {
        open.filter(|c| c.machine.id != me.id).map(|c| c.machine.name.clone())
    };
}

pub fn run<U: Ui>(shared: Arc<Shared>, rx: Receiver<Msg>, ui: U) {
    let ui = Arc::new(ui);
    let mut running: HashMap<String, bool> = HashMap::new();
    let mut last_idle: HashMap<String, Instant> = HashMap::new();
    let mut approved: HashSet<String> = HashSet::new();
    let mut sizes = Sizes::default();
    let mut announced_pending: HashMap<String, String> = HashMap::new();
    let mut seen_claims: HashMap<String, i64> = HashMap::new();
    // Clients whose backup suggestion has already opened the window this run.
    let mut suggested: HashSet<String> = HashSet::new();
    // The jobs the user asked for, one per flavour.
    let mut jobs: BTreeMap<String, Job> = BTreeMap::new();
    // When the storage's location (its directory name, which can change on the web) was last read.
    let mut location_read: Option<Instant> = None;
    // Per client: the failure already announced (so it's announced once), and how long to wait between
    // checks (longer while offline).
    let mut announced_error: HashMap<String, String> = HashMap::new();
    let mut wait: HashMap<String, Duration> = HashMap::new();
    // When each client last had its files scanned.
    let mut last_scan: HashMap<String, Instant> = HashMap::new();
    // Since when each client's syncs have failed as busy (waiting for files to arrive, say).
    let mut busy_since: HashMap<String, Instant> = HashMap::new();
    let set_status = |text: String| {
        ui.status(&text);
        *shared.status.lock().unwrap() = text;
    };

    loop {
        let first = match rx.recv_timeout(TICK) {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // Everything asked for during the last pass is taken in this one: a job for each client, say.
        let mut force = false;
        for msg in first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok())) {
            force = true;
            match msg {
                Msg::SyncNow => {}
                Msg::Approve(flavour) => {
                    approved.insert(flavour);
                }
                Msg::Job(kind, flavour) => {
                    jobs.insert(flavour, kind);
                }
            }
        }
        let config = shared.config.lock().unwrap().clone();
        let provider = shared.provider();
        let flavours = config.enabled();
        let ready = || -> Result<Arc<dyn Storage>, String> {
            if !config.reviewed {
                return Err("Choose what to sync in Settings, then Save".into());
            }
            if config.paused {
                return Err("Paused".into());
            }
            if let Some(reason) = provider.unavailable() {
                return Err(reason);
            }
            if provider.needs_sign_in() && !provider.signed_in() {
                return Err(format!("Sign in to {} to sync", provider.name()));
            }
            let remote = provider.storage().map_err(|e| format!("Can't use {}: {e:#}", provider.name()))?;
            if flavours.is_empty() {
                return Err("Nothing to sync: choose a game directory in Settings".into());
            }
            Ok(remote)
        };
        let remote = match ready() {
            Ok(remote) => remote,
            Err(reason) => {
                set_status(reason);
                cancel_jobs(&mut jobs, &shared, &*ui);
                continue;
            }
        };
        // The command line may be syncing: wait for it (a job waits too) rather than sync at the same time.
        let Ok(Some(_syncing)) = hearthsync_config::try_lock(&shared.data_dir, hearthsync_config::SYNC_LOCK) else {
            continue;
        };

        if force || location_read.is_none_or(|t| t.elapsed() >= SCAN_EVERY) {
            location_read = Some(Instant::now());
            if let Ok(location) = remote.location() {
                *shared.location.lock().unwrap() = Some(location);
            }
        }

        for (name, dir, options) in flavours {
            let label = flavour_label(&name);
            let title = format!("HearthSync: {label}");
            let me = config.machine.name.clone();
            let now_running = game::wow_running(&dir);
            let was_running = running.insert(name.clone(), now_running).unwrap_or(false);
            let every = wait.get(&name).copied().unwrap_or(IDLE_EVERY);
            let due = force || last_idle.get(&name).is_none_or(|t| t.elapsed() >= every);
            let engine = Engine {
                remote: &*remote,
                flavour: name.clone(),
                flavour_dir: dir,
                data_dir: shared.data_dir.clone(),
                me: config.machine.clone(),
                options,
                progress: Some(progress_reporter(shared.clone(), ui.clone(), name.clone(), label.clone())),
                gc_grace: GC_GRACE,
            };
            let ok = approved.contains(&name);
            let allow = |action: &Action| match action {
                Action::Upload => ok || !config.ask_before_upload,
                // The settings guard: only the user's own OK, whatever the "ask before" settings.
                Action::UploadSmaller { .. } => ok,
                Action::Download { .. } => ok || !config.ask_before_download,
            };

            if let Some(kind) = jobs.remove(&name) {
                // Its turn: the card shows it running rather than waiting.
                if let Some(status) = shared.flavours.lock().unwrap().get_mut(&name) {
                    status.queued = None;
                }
                ui.changed();
                shared.busy.store(true, Ordering::SeqCst);
                let (what, done) = match kind {
                    Job::Backup => ("Couldn't back up", guarded(|| engine.backup()).map(|_| {
                        ("Backed up".to_string(), "Backed up this computer's files.".to_string())
                    })),
                    Job::Restore => ("Couldn't load the backup", guarded(|| engine.restore()).map(|b| {
                        let from = b.machine.name;
                        (format!("Loaded the backup from {from}"), format!("Loaded the backup from {from}. Your other computers get it next."))
                    })),
                    Job::Remove => ("Couldn't remove the files", remote.delete_flavour(&name).map(|()| {
                        // The storage is empty for this client again: the backup popup may come back.
                        suggested.remove(&name);
                        ("Uploaded files removed".to_string(), format!("Removed the uploaded files from {}.", provider.name()))
                    })),
                    Job::RestoreVersion(id) => ("Couldn't load that version", guarded(|| engine.restore_version(&id)).map(|v| {
                        (format!("Loaded the version from {}", v.computer), format!("Loaded the version from {}. Your other computers get it next.", v.computer))
                    })),
                    Job::KeepRemote => ("Couldn't download the latest", guarded(|| engine.keep_remote()).map(|_| {
                        ("Downloaded the latest".to_string(), "Downloaded the latest settings; this computer's session was kept as a spare copy.".to_string())
                    })),
                    Job::RemoveBackup => ("Couldn't remove the backup", guarded(|| engine.remove_backup()).map(|()| {
                        ("Backup removed".to_string(), format!("Removed the backup from {}.", provider.name()))
                    })),
                };
                shared.busy.store(false, Ordering::SeqCst);
                // Asked for by the user just now, so always say what happened; then show the client afresh.
                let mut status = FlavourStatus { label: label.clone(), ..Default::default() };
                status.text = match done {
                    Ok((text, notice)) => {
                        ui.notify(&title, &notice);
                        text
                    }
                    Err(e) => {
                        let failure = describe(&e, what, provider.as_ref());
                        ui.notify(&title, failure.notice());
                        failure.text
                    }
                };
                let backup = engine.backup_info().ok();
                if let Some(backup) = &backup {
                    status.backup_machine = backup.as_ref().map(|b| b.machine.name.clone());
                    status.backup_time = backup.as_ref().map(|b| b.created_at);
                }
                if let Ok(head) = engine.remote.head(&name) {
                    read_head(&mut status, &head, &config, now_running);
                    if let Some(backup) = &backup {
                        (status.latest_size, status.backup_size) = sizes.of(&engine, &head, backup.as_ref());
                    }
                }
                set_status(format!("{label}: {}", status.text));
                shared.flavours.lock().unwrap().insert(name.clone(), status);
                ui.changed();
                continue;
            }

            // A client with nothing in the storage yet (a new user): suggest a backup before the first upload. A
            // session played meanwhile still uploads when WoW quits, since that path isn't held.
            // The head, read once for this pass while WoW is closed; the checks below share it.
            let head = if !now_running && (was_running || due) { engine.remote.head(&name).ok() } else { None };
            // Not on a computer that only downloads: it puts nothing in the storage.
            let skip = !engine.options.upload || config.flavours.get(&name).is_some_and(|f| f.skip_backup_suggestion);
            if !skip && !now_running && !was_running && due {
                let empty = head.as_ref().is_some_and(|h| h.sync.is_none() && h.claim.is_none())
                    && engine.backup_info().is_ok_and(|b| b.is_none());
                if empty {
                    last_idle.insert(name.clone(), Instant::now());
                    let mut status = shared.flavours.lock().unwrap().get(&name).cloned().unwrap_or_default();
                    status.label = label.clone();
                    status.progress = None;
                    status.suggest_backup = true;
                    let place = provider.place();
                    status.text = format!("No files found {place}");
                    set_status(format!("{label}: back up first (recommended)"));
                    shared.flavours.lock().unwrap().insert(name.clone(), status);
                    ui.changed();
                    if suggested.insert(name.clone()) {
                        ui.notify(&title, &format!("No files found {place}. Back up this computer's files first?"));
                        ui.attention();
                    }
                    continue;
                }
            }

            shared.busy.store(true, Ordering::SeqCst);
            let result = if now_running && !was_running {
                Some(guarded(|| engine.launch()))
            } else if now_running && force {
                // Uploads turned off or on while WoW runs (or Sync now): the session follows, and so does the status.
                match guarded(|| engine.while_playing()).transpose() {
                    Some(result) => Some(result),
                    None => {
                        shared.busy.store(false, Ordering::SeqCst);
                        continue;
                    }
                }
            } else if !now_running && (was_running || due) {
                last_idle.insert(name.clone(), Instant::now());
                let scan_due = force
                    || was_running
                    || announced_error.contains_key(&name)
                    || wait.contains_key(&name)
                    || last_scan.get(&name).is_none_or(|t| t.elapsed() >= SCAN_EVERY);
                if !scan_due && head.as_ref().is_some_and(|h| guarded(|| engine.news_in(h)).is_ok_and(|news| !news)) {
                    // Nothing new in the storage and no scan due: keep the status, refresh who's playing.
                    None
                } else {
                    last_scan.insert(name.clone(), Instant::now());
                    Some(guarded(|| engine.idle_with(allow)))
                }
            } else {
                shared.busy.store(false, Ordering::SeqCst);
                continue;
            };
            shared.busy.store(false, Ordering::SeqCst);

            let mut status = shared.flavours.lock().unwrap().get(&name).cloned().unwrap_or_default();
            status.label = label.clone();
            status.progress = None;
            status.suggest_backup = false;
            let checked = result.is_some();
            match result {
                None => {}
                Some(Ok(outcome)) => {
                    announced_error.remove(&name);
                    busy_since.remove(&name);
                    wait.remove(&name);
                    if !matches!(outcome, Outcome::Pending { .. } | Outcome::Waiting { .. }) {
                        approved.remove(&name);
                    }
                    if !matches!(outcome, Outcome::Pending { .. }) && announced_pending.remove(&name).is_some() {
                        ui.withdraw(&name);
                    }
                    if !matches!(outcome, Outcome::Pending { .. }) {
                        status.pending_upload = false;
                        status.pending_download = None;
                        status.pending_smaller = None;
                        status.pending_changes = Vec::new();
                    }
                    status.text = match outcome {
                        Outcome::UpToDate => "Up to date".into(),
                        Outcome::DownloadOnly { playing: true } => "Download only: this session isn't uploaded".into(),
                        Outcome::DownloadOnly { playing: false } => "Download only: changes made here aren't uploaded".into(),
                        Outcome::UploadOnly { from } => format!("Upload only: {from}'s changes aren't downloaded"),
                        Outcome::Waiting { reason } => format!("Waiting: {reason}"),
                        Outcome::Claimed { warnings } => {
                            ui.notify(
                                &title,
                                "Source: this computer. Settings upload when you quit WoW.",
                            );
                            for warning in warnings {
                                ui.notify(&title, &warning);
                            }
                            "Playing here; uploads when you quit WoW".into()
                        }
                        Outcome::Uploaded { pieces } => {
                            ui.notify(
                                &title,
                                &format!("Uploaded from {me}. Safe to play elsewhere."),
                            );
                            format!("Uploaded ({pieces} changed)")
                        }
                        Outcome::Superseded { by } => {
                            ui.notify(
                                &title,
                                &format!("{by} logged in; this session was kept as a spare copy."),
                            );
                            format!("{by} took over")
                        }
                        Outcome::Pulled { from, pieces } => {
                            if pieces > 0 {
                                ui.notify(
                                    &title,
                                    &format!("Downloaded from {from}. Up to date."),
                                );
                            }
                            format!("Downloaded from {from}")
                        }
                        Outcome::Pending { action, changes } => {
                            let summary = changes_summary(&changes);
                            let changes_line = if summary.is_empty() { String::new() } else { format!(" Changes: {summary}.") };
                            status.pending_changes = changes;
                            let (key, body, text, what) = match &action {
                                Action::Upload => (
                                    "upload".to_string(),
                                    format!("Ready to upload.{changes_line}"),
                                    "Upload waiting for your OK".to_string(),
                                    Ask::Upload,
                                ),
                                Action::Download { from } => (
                                    format!("download:{from}"),
                                    format!("{from} has newer settings.{changes_line}"),
                                    format!("Newer settings from {from} waiting for your OK"),
                                    Ask::Download,
                                ),
                                Action::UploadSmaller { files, previous } => (
                                    "upload-smaller".to_string(),
                                    format!("This computer's settings are much smaller than the last upload ({files} files, was {previous})."),
                                    format!("Settings shrank to {files} files (were {previous}): waiting for your choice"),
                                    Ask::Choose,
                                ),
                            };
                            status.pending_upload = action == Action::Upload;
                            status.pending_smaller = match &action {
                                Action::UploadSmaller { files, previous } => Some((*files, *previous)),
                                _ => None,
                            };
                            status.pending_download = match action {
                                Action::Download { from } => Some(from),
                                _ => None,
                            };
                            if announced_pending.get(&name) != Some(&key) {
                                if announced_pending.contains_key(&name) {
                                    ui.withdraw(&name);
                                }
                                ui.ask(&name, &title, &body, what);
                                announced_pending.insert(name.clone(), key);
                            }
                            text
                        }
                    };
                }
                Some(Err(e)) => {
                    let mut failure = describe(&e, "Couldn't sync", provider.as_ref());
                    if errors::kind_of(&e) == ErrorKind::Busy {
                        let since = *busy_since.entry(name.clone()).or_insert_with(Instant::now);
                        if since.elapsed() >= BUSY_NOTICE_AFTER {
                            failure.notify = Some(format!("Still waiting: {e:#}"));
                        }
                    } else {
                        busy_since.remove(&name);
                    }
                    if failure.back_off {
                        let next = wait.get(&name).copied().unwrap_or(IDLE_EVERY) * 2;
                        wait.insert(name.clone(), next.min(IDLE_MAX));
                    }
                    if let Some(body) = failure.notify {
                        let key = format!("{:?}", errors::kind_of(&e));
                        if announced_error.get(&name) != Some(&key) {
                            ui.notify(&title, &body);
                            announced_error.insert(name.clone(), key);
                        }
                    }
                    status.text = failure.text;
                }
            }

            // A check that ran may have changed the head; a skipped one already read it.
            let head = if checked { engine.remote.head(&name).ok() } else { head };
            // The backup changes only by request (here or on another computer): refreshed with each full check, with
            // what it and the latest sync take up in the storage.
            if force || checked {
                if let Ok(backup) = engine.backup_info() {
                    status.backup_machine = backup.as_ref().map(|b| b.machine.name.clone());
                    status.backup_time = backup.as_ref().map(|b| b.created_at);
                    if let Some(head) = &head {
                        (status.latest_size, status.backup_size) = sizes.of(&engine, head, backup.as_ref());
                    }
                }
            }
            if let Some(head) = head {
                if let Some(claim) = head.claim.as_ref().filter(|c| c.active() && c.machine.id != config.machine.id) {
                    if seen_claims.insert(name.clone(), claim.session_start) != Some(claim.session_start)
                        && !now_running
                    {
                        ui.notify(
                            &title,
                            &format!("{} is playing. Its settings arrive when it quits.", claim.machine.name),
                        );
                    }
                }
                read_head(&mut status, &head, &config, now_running);
            }
            // Where the game is being played, if anywhere: that computer's settings are the ones that count.
            let playing = if status.playing_here {
                " · playing here".to_string()
            } else if let Some(other) = &status.playing_on {
                format!(" · playing on {other}")
            } else {
                String::new()
            };
            set_status(format!("{label}: {}{playing}", status.text));
            shared.flavours.lock().unwrap().insert(name.clone(), status);
            ui.changed();
        }
        // A job for a client that isn't synced here (turned off, game directory gone) can't run.
        cancel_jobs(&mut jobs, &shared, &*ui);
    }
}

/// Drops the jobs the user asked for that can't run now (paused, signed out, client turned off) and says so, rather
/// than running them later, perhaps against other storage.
fn cancel_jobs<U: Ui>(jobs: &mut BTreeMap<String, Job>, shared: &Shared, ui: &U) {
    if jobs.is_empty() {
        return;
    }
    for flavour in std::mem::take(jobs).into_keys() {
        if let Some(status) = shared.flavours.lock().unwrap().get_mut(&flavour) {
            status.queued = None;
        }
        ui.notify(
            &format!("HearthSync: {}", flavour_label(&flavour)),
            "Couldn't do that now: syncing is paused, signed out or off for this client.",
        );
    }
    // The window lets its buttons be pressed again.
    ui.changed();
}
