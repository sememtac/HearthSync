//! The background workers, one per synced client (flavour), each on its own thread so clients sync at the same time:
//! each watches its WoW client and runs the sync engine when the game starts (claim), exits (upload), and every
//! minute while it's closed (pull another machine's settings). They keep a per-flavour picture for the window and
//! tray: which computer has the latest settings, who is playing, and what is waiting for the user's OK.

use crate::asking::Ask;
use hearthsync_config::window::{FlavourStatus, changes_summary, progress_line, status_line};
use hearthsync_config::{Config, flavour_label};
use hearthsync_core::cancel;
use hearthsync_core::errors::{self, ErrorKind};
use hearthsync_core::game;
use hearthsync_core::sync::{Action, Engine, GC_GRACE, Head, Outcome, Progress, ProgressFn, Remote, Step, SyncState};
use hearthsync_core::storage::{Provider, Storage};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub enum Msg {
    SyncNow,
    /// The user OK'd the pending upload or download of a flavour: the question with this number
    /// (`FlavourStatus::question`).
    Approve(String, u64),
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
    /// Remove every earlier version from History (`Engine::clear_history`).
    ClearHistory,
}

impl Job {
    /// What the client's card says while the job waits its turn.
    pub fn waiting(&self) -> &'static str {
        match self {
            Job::Backup => "Waiting to back up",
            Job::Restore => "Waiting to load backup",
            Job::Remove => "Waiting to remove uploaded files",
            Job::RemoveBackup => "Waiting to remove backup",
            Job::KeepRemote => "Waiting to download latest",
            Job::RestoreVersion(_) => "Waiting to load version",
            Job::ClearHistory => "Waiting to clear history",
        }
    }

    /// What the client's card says once the job was cancelled.
    pub fn cancelled(&self) -> &'static str {
        match self {
            Job::Backup => "Backup cancelled",
            Job::Restore => "Loading backup cancelled",
            Job::Remove => "Removing uploaded files cancelled",
            Job::RemoveBackup => "Removing backup cancelled",
            Job::KeepRemote => "Download cancelled",
            Job::RestoreVersion(_) => "Loading version cancelled",
            Job::ClearHistory => "Clearing history cancelled",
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
    /// How many clients are syncing; the updater waits for none.
    pub busy: AtomicUsize,
    /// The sync lock, shared by the clients' workers (`SyncLock`).
    pub sync_lock: SyncLock,
    /// Why nothing syncs (paused, signed out...), when that's so: every client's status.
    pub blocked: Mutex<Option<String>>,
    /// Each client's cancel request (the window's Cancel), seen by its worker's syncs (`cancel::scope`).
    pub cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Where the storage keeps the files, as the user knows it (the Drive folder's current name).
    pub location: Mutex<Option<String>>,
    /// Each client's linked addon folders, with when they were worked out (`commands::linked_addons`).
    pub linked: Mutex<HashMap<String, (Instant, Vec<String>)>>,
}

/// What the worker reports: a status line, notifications, and "the picture changed".
pub trait Ui: Send + Sync + 'static {
    fn status(&self, text: &str);
    /// A notification, unless they're turned off in Settings.
    fn notify(&self, title: &str, body: &str);
    /// A notification answering something the user asked for just now: shown even with notifications off, as
    /// nothing else would answer.
    fn reply(&self, title: &str, body: &str) {
        self.notify(title, body);
    }
    /// A notification asking for the OK an upload or download waits for, with a button that gives it. `question` is
    /// its number (`FlavourStatus::question`): the button gives the OK only while that question is still open.
    fn ask(&self, flavour: &str, question: u64, title: &str, body: &str, what: Ask);
    /// Takes that notification back: the question was answered, or isn't asked any more.
    fn withdraw(&self, flavour: &str);
    fn changed(&self);
    /// Opens the window and brings it to the front (something needs the user's attention).
    fn attention(&self);
}

const TICK: Duration = Duration::from_secs(5);
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// The last number given to a question (`FlavourStatus::question`), counted across every worker this run: a client
/// turned off and on again gets a new worker, and an answer to its old worker's question never fits a new one.
static QUESTIONS: AtomicU64 = AtomicU64::new(0);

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

/// Runs an engine call as `guarded` does, stoppable by the client's Cancel (`request`).
fn cancellable<T>(request: &Arc<AtomicBool>, call: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    cancel::scope(request, || guarded(call))
}

fn describe(e: &anyhow::Error, what: &str, provider: &dyn Provider) -> Failure {
    let name = provider.name();
    match errors::kind_of(e) {
        ErrorKind::Offline => Failure { text: "Offline, retrying".into(), notify: None, back_off: true },
        ErrorKind::Busy => Failure { text: format!("{name} is busy, retrying"), notify: None, back_off: true },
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
            notify: Some(format!("{name} is full. Free up space for HearthSync to continue.")),
            back_off: true,
        },
        ErrorKind::Damaged => Failure {
            text: format!("{what}: {e:#}"),
            notify: Some(format!("{what}: a sync file on {name} is damaged. {e:#}")),
            back_off: true,
        },
        ErrorKind::Cancelled => Failure { text: "Cancelled".into(), notify: None, back_off: false },
        ErrorKind::NotFound | ErrorKind::Other => {
            Failure { text: format!("{what}: {e:#}"), notify: Some(format!("{what}: {e:#}")), back_off: false }
        }
    }
}

/// What a client's latest sync and backup take up in the storage. Working it out lists the pieces (a request), so it's
/// done again only when either of them changed.
#[derive(Default)]
struct Sizes(Option<(String, LatestAndBackup)>);

/// Bytes the latest sync and the backup take up, where known.
type LatestAndBackup = (Option<u64>, Option<u64>);

impl Sizes {
    fn of<R: Remote>(&mut self, engine: &Engine<R>, head: &Head, backup: Option<&SyncState>) -> LatestAndBackup {
        let key = format!("{}/{}", head.sync.as_ref().map_or("", |s| s.hash.as_str()), backup.map_or("", |b| b.hash.as_str()));
        if let Some((seen, sizes)) = &self.0
            && *seen == key
        {
            return *sizes;
        }
        match guarded(|| engine.sizes(head, backup)) {
            Ok(sizes) => {
                self.0 = Some((key, sizes));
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

/// The sync lock (`hearthsync_config::SYNC_LOCK`), held while any client's worker syncs: the command line and an update
/// wait for all of them, and they wait for those.
#[derive(Default)]
pub struct SyncLock(Mutex<(usize, Option<hearthsync_config::Lock>)>);

/// A worker's share of the sync lock, for one pass.
struct Share<'a>(&'a SyncLock);

impl SyncLock {
    /// A share of the lock; None while the command line or an update holds it.
    fn share(&self, data_dir: &Path) -> Option<Share<'_>> {
        let mut held = self.0.lock().unwrap();
        if held.0 == 0 {
            held.1 = Some(hearthsync_config::try_lock(data_dir, hearthsync_config::SYNC_LOCK).ok().flatten()?);
            // Nothing syncs now, here or elsewhere: temporary files left behind by a sync cut short (the command line's,
            // a quitting app's, or an earlier version's) go.
            let _ = hearthsync_core::sync::clear_scratch(data_dir);
        }
        held.0 += 1;
        Some(Share(self))
    }
}

impl Drop for Share<'_> {
    fn drop(&mut self) {
        let mut held = self.0 .0.lock().unwrap();
        held.0 -= 1;
        if held.0 == 0 {
            held.1 = None;
        }
    }
}

/// Counts a client as syncing while it lives: the updater waits for none.
struct Syncing<'a>(&'a AtomicUsize);

impl<'a> Syncing<'a> {
    fn start(count: &'a AtomicUsize) -> Syncing<'a> {
        count.fetch_add(1, Ordering::SeqCst);
        Syncing(count)
    }
}

impl Drop for Syncing<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Why no client can sync now (shown as every client's status), or the storage to sync with.
fn ready(config: &Config, provider: &dyn Provider) -> Result<Arc<dyn Storage>, String> {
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
    provider.storage().map_err(|e| format!("Cannot use {}: {e:#}", provider.name()))
}

/// Starts and ends a worker per synced client (`client`), so each syncs on its own: one client's long upload or backup
/// never holds up another's. Hands each its messages, and says why nothing syncs when that's so.
pub fn run<U: Ui>(shared: Arc<Shared>, rx: Receiver<Msg>, ui: U) {
    let ui = Arc::new(ui);
    // Each synced client's worker, with its messages: dropping the sender ends the worker after its pass.
    let mut clients: HashMap<String, (Sender<Msg>, JoinHandle<()>)> = HashMap::new();
    // Workers of clients turned off, maybe still finishing a pass: a client turned back on waits for its old worker.
    let mut stopping: HashMap<String, JoinHandle<()>> = HashMap::new();
    // When the storage's location (its directory name, which can change on the web) was last read, and whether a read
    // is under way.
    let mut location_read: Option<Instant> = None;
    let reading = Arc::new(AtomicBool::new(false));

    loop {
        let first = match rx.recv_timeout(TICK) {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let messages: Vec<Msg> = first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok())).collect();
        let config = shared.config.lock().unwrap().clone();
        let provider = shared.provider();
        let enabled: BTreeSet<String> = config.enabled().into_iter().map(|(name, _, _)| name).collect();

        let turned_off: Vec<String> = clients.keys().filter(|name| !enabled.contains(*name)).cloned().collect();
        for name in turned_off {
            if let Some((_, worker)) = clients.remove(&name) {
                stopping.insert(name, worker);
            }
        }
        stopping.retain(|_, worker| !worker.is_finished());
        for name in &enabled {
            // A worker that stopped (it never should) starts again.
            let alive = clients.get(name).is_some_and(|(_, worker)| !worker.is_finished());
            if !alive && !stopping.contains_key(name) {
                let (tx, worker_rx) = channel();
                let (client_name, shared, ui) = (name.clone(), shared.clone(), ui.clone());
                let worker = std::thread::spawn(move || client(client_name, shared, ui, worker_rx));
                clients.insert(name.clone(), (tx, worker));
            }
        }

        let sync_now = messages.iter().any(|msg| matches!(msg, Msg::SyncNow));
        for msg in messages {
            match msg {
                Msg::SyncNow => {
                    for (tx, _) in clients.values() {
                        let _ = tx.send(Msg::SyncNow);
                    }
                }
                Msg::Approve(flavour, question) => {
                    if let Some((tx, _)) = clients.get(&flavour) {
                        let _ = tx.send(Msg::Approve(flavour, question));
                    }
                }
                Msg::Job(kind, flavour) => match clients.get(&flavour) {
                    Some((tx, _)) => {
                        let _ = tx.send(Msg::Job(kind, flavour));
                    }
                    None => cancel_job(&mut Some(kind), &flavour, &shared, &*ui),
                },
            }
        }

        let blocked = match ready(&config, &*provider) {
            Err(reason) => Some(reason),
            Ok(_) if enabled.is_empty() => Some("Nothing to sync: choose a game directory in Settings".into()),
            Ok(_) => None,
        };
        if *shared.blocked.lock().unwrap() != blocked {
            if let Some(reason) = &blocked {
                ui.status(reason);
                *shared.status.lock().unwrap() = reason.clone();
            }
            *shared.blocked.lock().unwrap() = blocked.clone();
            ui.changed();
        }
        if blocked.is_none() && (sync_now || location_read.is_none_or(|t| t.elapsed() >= SCAN_EVERY)) && !reading.swap(true, Ordering::SeqCst) {
            location_read = Some(Instant::now());
            let (shared, reading) = (shared.clone(), reading.clone());
            std::thread::spawn(move || {
                if let Ok(location) = shared.provider().storage().and_then(|storage| storage.location()) {
                    *shared.location.lock().unwrap() = Some(location);
                }
                reading.store(false, Ordering::SeqCst);
            });
        }
    }
}

/// One synced client's worker: watches its WoW, runs its syncs (a claim when the game starts, an upload when it quits,
/// a look for other computers' changes every minute while it's closed) and the jobs the user asks for it, and keeps
/// its picture for the window and tray. Ends when its messages' sender is dropped (the client was turned off).
fn client<U: Ui>(name: String, shared: Arc<Shared>, ui: Arc<U>, rx: Receiver<Msg>) {
    let label = flavour_label(&name);
    let title = format!("HearthSync: {label}");
    let mut running = false;
    let mut last_idle: Option<Instant> = None;
    let mut sizes = Sizes::default();
    // The question asked about the upload or download waiting for the user's OK (what waits and what it changes), and
    // its number (`QUESTIONS`): an OK counts only for the one open.
    let mut announced_pending: Option<(Action, Vec<String>)> = None;
    let mut open: Option<u64> = None;
    // The questions the user OK'd since the last pass that ended otherwise than asking or waiting: one upload can need
    // two (the upload, and the settings guard's).
    let mut approved: Vec<(Action, Vec<String>)> = Vec::new();
    let mut seen_claim: Option<i64> = None;
    // Whether the backup suggestion has already opened the window this run.
    let mut suggested = false;
    // The job the user asked for.
    let mut job: Option<Job> = None;
    // The failure already announced (so it's announced once), and how long to wait between checks (longer while
    // offline).
    let mut announced_error: Option<String> = None;
    let mut wait: Option<Duration> = None;
    // When the files were last scanned.
    let mut last_scan: Option<Instant> = None;
    // Since when syncs have failed as busy (waiting for files to arrive, say).
    let mut busy_since: Option<Instant> = None;
    // The user's Cancel for what this worker runs, and whether one stopped a sync: then nothing syncs by itself until
    // Sync now, a job, or WoW starting or quitting.
    let request = shared.cancels.lock().unwrap().entry(name.clone()).or_default().clone();
    let mut held = false;
    let set_status = |text: String| {
        ui.status(&text);
        *shared.status.lock().unwrap() = text;
    };

    loop {
        let first = match rx.recv_timeout(TICK) {
            Ok(msg) => Some(msg),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                cancel_job(&mut job, &name, &shared, &*ui);
                // Its question goes with it.
                if announced_pending.is_some() {
                    ui.withdraw(&name);
                }
                return;
            }
        };
        // Everything asked for during the last pass is taken in this one.
        let mut force = false;
        for msg in first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok())) {
            force = true;
            match msg {
                Msg::SyncNow => {}
                Msg::Approve(_, question) => {
                    if open == Some(question) {
                        approved.extend(announced_pending.clone());
                    }
                }
                Msg::Job(kind, _) => job = Some(kind),
            }
        }
        let config = shared.config.lock().unwrap().clone();
        let provider = shared.provider();
        // Turned off (this worker is ending), or nothing can sync (`run` says why): a job asked for can't run.
        let synced = config.enabled().into_iter().find(|(n, _, _)| *n == name);
        let (Some((_, dir, options)), Ok(remote)) = (synced, ready(&config, &*provider)) else {
            cancel_job(&mut job, &name, &shared, &*ui);
            continue;
        };
        // The command line may be syncing, or an update installing: wait for it (a job waits too).
        let Some(_syncing) = shared.sync_lock.share(&shared.data_dir) else {
            continue;
        };

        let me = config.machine.name.clone();
        let now_running = game::wow_running(&dir);
        let was_running = std::mem::replace(&mut running, now_running);
        if force || now_running != was_running {
            held = false;
        }
        let due = force || last_idle.is_none_or(|t| t.elapsed() >= wait.unwrap_or(IDLE_EVERY));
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
        // The OK is for what its question asked about: the same action (from the same computer, of the same files) with
        // the same changes, not another or a bigger one waiting in its place.
        let ok = |action: &Action, changes: &[String]| approved.iter().any(|(a, c)| a == action && c == changes);
        let allow = |action: &Action, changes: &[String]| match action {
            Action::Upload => ok(action, changes) || !config.ask_before_upload,
            // The settings guard: only the user's own OK, whatever the "ask before" settings.
            Action::UploadSmaller { .. } => ok(action, changes),
            Action::Download { .. } => ok(action, changes) || !config.ask_before_download,
        };

        if let Some(kind) = job.take() {
            // Its turn: the card shows it running rather than waiting.
            if let Some(status) = shared.flavours.lock().unwrap().get_mut(&name) {
                status.queued = None;
            }
            ui.changed();
            let syncing = Syncing::start(&shared.busy);
            let cancelled = kind.cancelled();
            // Not cleared first: a Cancel pressed while the job waited stops it at once.
            let (what, done) = match kind {
                Job::Backup => ("Could not back up", cancellable(&request, || engine.backup()).map(|_| {
                    ("Backed up".to_string(), "Backed up this computer's files.".to_string())
                })),
                Job::Restore => ("Could not load backup", cancellable(&request, || engine.restore()).map(|b| {
                    let from = b.machine.name;
                    (format!("Loaded backup from {from}"), format!("Loaded backup from {from}. Changes will be propagated."))
                })),
                Job::Remove => ("Could not remove files", cancellable(&request, || engine.remove_uploads()).map(|()| {
                    // The storage may be empty for this client again: the backup popup may come back.
                    suggested = false;
                    ("Uploaded files removed".to_string(), format!("Removed uploaded files from {}.", provider.name()))
                })),
                Job::RestoreVersion(id) => ("Could not load that version", cancellable(&request, || engine.restore_version(&id)).map(|v| {
                    (format!("Loaded version from {}", v.computer), format!("Loaded version from {}. Changes will be propagated.", v.computer))
                })),
                Job::KeepRemote => ("Could not download latest", cancellable(&request, || engine.keep_remote()).map(|_| {
                    ("Downloaded latest".to_string(), "Downloaded latest settings. A copy of current session's data was made.".to_string())
                })),
                Job::RemoveBackup => ("Could not remove backup", cancellable(&request, || engine.remove_backup()).map(|()| {
                    ("Backup removed".to_string(), format!("Removed backup from {}.", provider.name()))
                })),
                // Not stopped by Cancel once it runs: half a cleared History would only have to be cleared again.
                Job::ClearHistory => ("Could not clear history", engine.clear_history().map(|()| {
                    ("History cleared".to_string(), "Removed earlier versions from History.".to_string())
                })),
            };
            drop(syncing);
            let stopped = request.swap(false, Ordering::SeqCst) && done.is_err();
            // Asked for by the user just now, so always say what happened; then show the client afresh.
            let mut status = FlavourStatus { label: label.clone(), ..Default::default() };
            status.text = match done {
                Err(_) if stopped => {
                    held = true;
                    cancelled.to_string()
                }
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
            set_status(status_line(&label, &status));
            shared.flavours.lock().unwrap().insert(name.clone(), status);
            ui.changed();
            continue;
        }

        // A client with nothing in the storage yet (a new user): suggest a backup before the first upload. A session
        // played meanwhile still uploads when WoW quits, since that path isn't held.
        // The head, read once for this pass while WoW is closed; the checks below share it.
        let head = if !now_running && (was_running || due) { engine.remote.head(&name).ok() } else { None };
        // Not on a computer that only downloads: it puts nothing in the storage.
        let skip = !engine.options.upload || config.flavours.get(&name).is_some_and(|f| f.skip_backup_suggestion);
        if !skip && !now_running && !was_running && due {
            let empty = head.as_ref().is_some_and(|h| h.sync.is_none() && h.claim.is_none())
                && engine.backup_info().is_ok_and(|b| b.is_none());
            if empty {
                last_idle = Some(Instant::now());
                let mut status = shared.flavours.lock().unwrap().get(&name).cloned().unwrap_or_default();
                status.label = label.clone();
                status.progress = None;
                status.cancelling = false;
                status.suggest_backup = true;
                let place = provider.place();
                status.text = format!("No files found {place}");
                set_status(format!("{label}: back up first (recommended)"));
                shared.flavours.lock().unwrap().insert(name.clone(), status);
                ui.changed();
                if !std::mem::replace(&mut suggested, true) {
                    ui.notify(&title, &format!("No files found {place}. Back up this computer's files first?"));
                    ui.attention();
                }
                continue;
            }
        }

        // A Cancel pressed when nothing ran isn't this sync's.
        request.store(false, Ordering::SeqCst);
        let syncing = Syncing::start(&shared.busy);
        let result = if now_running && !was_running {
            Some(cancellable(&request, || engine.launch()))
        } else if now_running && force {
            // Uploads turned off or on while WoW runs (or Sync now): the session follows, and so does the status.
            match cancellable(&request, || engine.while_playing()).transpose() {
                Some(result) => Some(result),
                None => continue,
            }
        } else if !now_running && (was_running || due) && !held {
            last_idle = Some(Instant::now());
            let scan_due =
                force || was_running || announced_error.is_some() || wait.is_some() || last_scan.is_none_or(|t| t.elapsed() >= SCAN_EVERY);
            if !scan_due && head.as_ref().is_some_and(|h| guarded(|| engine.news_in(h)).is_ok_and(|news| !news)) {
                // Nothing new in the storage and no scan due: keep the status, refresh who's playing.
                None
            } else {
                last_scan = Some(Instant::now());
                Some(cancellable(&request, || engine.idle_with(allow)))
            }
        } else {
            continue;
        };
        drop(syncing);
        let stopped = request.swap(false, Ordering::SeqCst) && matches!(result, Some(Err(_)));

        let mut status = shared.flavours.lock().unwrap().get(&name).cloned().unwrap_or_default();
        status.label = label.clone();
        status.progress = None;
        status.cancelling = false;
        status.suggest_backup = false;
        let checked = result.is_some();
        match result {
            None => {}
            Some(Err(_)) if stopped => {
                held = true;
                status.text = "Sync cancelled. Click Sync now to restart".into();
            }
            Some(Ok(outcome)) => {
                announced_error = None;
                busy_since = None;
                wait = None;
                // An OK given lasts, for the question it was given for, through a wait (another computer playing, say)
                // and through other questions asked meanwhile.
                if !matches!(outcome, Outcome::Pending { .. } | Outcome::Waiting { .. }) {
                    approved.clear();
                }
                if !matches!(outcome, Outcome::Pending { .. }) && announced_pending.take().is_some() {
                    open = None;
                    ui.withdraw(&name);
                }
                if !matches!(outcome, Outcome::Pending { .. }) {
                    status.pending_upload = false;
                    status.pending_download = None;
                    status.pending_smaller = None;
                    status.pending_changes = Vec::new();
                    status.question = None;
                }
                status.text = match outcome {
                    Outcome::UpToDate => "Up to date".into(),
                    Outcome::DownloadOnly { playing: true } => "Download only: this session is not uploaded".into(),
                    Outcome::DownloadOnly { playing: false } => "Download only: changes made here are not uploaded".into(),
                    Outcome::UploadOnly { from } => format!("Upload only: {from}'s changes are not downloaded"),
                    Outcome::Waiting { reason } => format!("Waiting: {reason}"),
                    Outcome::Claimed { warnings } => {
                        ui.notify(&title, "Source: this computer. Settings upload when you quit WoW.");
                        for warning in warnings {
                            ui.notify(&title, &warning);
                        }
                        "Playing here. Data will upload when you quit WoW".into()
                    }
                    Outcome::Uploaded { pieces } => {
                        ui.notify(&title, &format!("Uploaded from {me}. Safe to play elsewhere."));
                        format!("Uploaded ({pieces} changed)")
                    }
                    Outcome::Superseded { by } => {
                        ui.notify(&title, &format!("{by} logged in. A copy of current session's data was made."));
                        format!("{by} took over")
                    }
                    Outcome::Pulled { from, pieces } => {
                        if pieces > 0 {
                            ui.notify(&title, &format!("Downloaded from {from}. Up to date."));
                        }
                        format!("Downloaded from {from}")
                    }
                    Outcome::Pending { action, changes } => {
                        let summary = changes_summary(&changes);
                        let changes_line = if summary.is_empty() { String::new() } else { format!(" Changes: {summary}.") };
                        status.pending_changes = changes;
                        let (body, text, what) = match &action {
                            Action::Upload => (format!("Ready to upload.{changes_line}"), "Upload waiting for your OK".to_string(), Ask::Upload),
                            Action::Download { from } => (
                                format!("{} has newer settings.{changes_line}", from.name),
                                format!("Newer settings from {} waiting for your OK", from.name),
                                Ask::Download,
                            ),
                            Action::UploadSmaller { files, previous } => (
                                format!("This computer's settings are much smaller than the last upload ({files} files, was {previous})."),
                                format!("Settings shrank to {files} files (were {previous}): waiting for your choice"),
                                Ask::Choose,
                            ),
                        };
                        // A new question when what waits (all of it: from where, how many files) or what it would change
                        // does: the next number.
                        let question = (action.clone(), status.pending_changes.clone());
                        let new = announced_pending.as_ref() != Some(&question);
                        status.pending_upload = action == Action::Upload;
                        status.pending_smaller = match &action {
                            Action::UploadSmaller { files, previous } => Some((*files, *previous)),
                            _ => None,
                        };
                        status.pending_download = match action {
                            Action::Download { from } => Some(from.name),
                            _ => None,
                        };
                        if new {
                            if announced_pending.is_some() {
                                ui.withdraw(&name);
                            }
                            let number = QUESTIONS.fetch_add(1, Ordering::SeqCst) + 1;
                            open = Some(number);
                            ui.ask(&name, number, &title, &body, what);
                            announced_pending = Some(question);
                        }
                        status.question = open;
                        text
                    }
                };
            }
            Some(Err(e)) => {
                let mut failure = describe(&e, "Could not sync", provider.as_ref());
                if errors::kind_of(&e) == ErrorKind::Busy {
                    if busy_since.get_or_insert_with(Instant::now).elapsed() >= BUSY_NOTICE_AFTER {
                        failure.notify = Some(format!("Still waiting: {e:#}"));
                    }
                } else {
                    busy_since = None;
                }
                if failure.back_off {
                    wait = Some((wait.unwrap_or(IDLE_EVERY) * 2).min(IDLE_MAX));
                }
                if let Some(body) = failure.notify {
                    let key = format!("{:?}", errors::kind_of(&e));
                    if announced_error.as_ref() != Some(&key) {
                        ui.notify(&title, &body);
                        announced_error = Some(key);
                    }
                }
                status.text = failure.text;
            }
        }

        // A check that ran may have changed the head; a skipped one already read it.
        let head = if checked { engine.remote.head(&name).ok() } else { head };
        // The backup changes only by request (here or on another computer): refreshed with each full check, with what it
        // and the latest sync take up in the storage.
        if (force || checked)
            && let Ok(backup) = engine.backup_info()
        {
            status.backup_machine = backup.as_ref().map(|b| b.machine.name.clone());
            status.backup_time = backup.as_ref().map(|b| b.created_at);
            if let Some(head) = &head {
                (status.latest_size, status.backup_size) = sizes.of(&engine, head, backup.as_ref());
            }
        }
        if let Some(head) = head {
            if let Some(claim) = head.claim.as_ref().filter(|c| c.active() && c.machine.id != config.machine.id)
                && seen_claim.replace(claim.session_start) != Some(claim.session_start)
                && !now_running
            {
                ui.notify(&title, &format!("{} is playing. Settings will sync when it quits.", claim.machine.name));
            }
            read_head(&mut status, &head, &config, now_running);
        }
        set_status(status_line(&label, &status));
        shared.flavours.lock().unwrap().insert(name.clone(), status);
        ui.changed();
    }
}

/// Drops a job the user asked for that can't run now (paused, signed out, client turned off) and says so, rather than
/// running it later, perhaps against other storage.
fn cancel_job<U: Ui>(job: &mut Option<Job>, flavour: &str, shared: &Shared, ui: &U) {
    if job.take().is_none() {
        return;
    }
    if let Some(status) = shared.flavours.lock().unwrap().get_mut(flavour) {
        status.queued = None;
    }
    ui.reply(&format!("HearthSync: {}", flavour_label(flavour)), "Could not do that now: syncing is paused, signed out or off for this client.");
    // The window lets its buttons be pressed again.
    ui.changed();
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearthsync_core::folder::SyncedFolder;
    use hearthsync_core::sync::Options;

    #[test]
    fn clients_share_the_sync_lock_and_the_command_line_waits_for_all_of_them() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cli = || hearthsync_config::try_lock(tmp.path(), hearthsync_config::SYNC_LOCK).unwrap();
        let lock = SyncLock::default();
        let first = lock.share(tmp.path()).unwrap();
        let second = lock.share(tmp.path()).expect("two clients sync at once");
        assert!(cli().is_none());
        drop(first);
        assert!(cli().is_none(), "one client still syncs");
        drop(second);
        let held = cli().expect("free once no client syncs");
        assert!(lock.share(tmp.path()).is_none(), "the clients wait for the command line");
        drop(held);
        assert!(lock.share(tmp.path()).is_some());
    }

    #[test]
    fn temporary_files_left_behind_go_when_the_clients_take_the_sync_lock() {
        let tmp = tempfile::TempDir::new().unwrap();
        let leftovers = [tmp.path().join("tmp").join("piece.zip"), tmp.path().join("tmp").join("_retail_").join("incoming.zip")];
        let leave = || {
            for file in &leftovers {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, "zip").unwrap();
            }
        };
        leave();
        let lock = SyncLock::default();
        // Held by the command line (or a quitting app or update) as the app starts: they may be its own.
        let cli = hearthsync_config::try_lock(tmp.path(), hearthsync_config::SYNC_LOCK).unwrap().unwrap();
        assert!(lock.share(tmp.path()).is_none());
        assert!(leftovers.iter().all(|f| f.exists()), "the command line may be using them");
        drop(cli);
        drop(lock.share(tmp.path()).unwrap());
        assert!(!tmp.path().join("tmp").exists());
        // Left by a command line cut short while the app runs: they go at the clients' next turn.
        leave();
        drop(lock.share(tmp.path()).unwrap());
        assert!(!tmp.path().join("tmp").exists());
    }

    /// The app around the workers, as a test sees it: what they announce, and the first status line starting with
    /// `hold` waiting (at most half a minute) to be let go.
    struct Watch {
        notices: Mutex<Sender<(String, String)>>,
        hold: &'static str,
        held: Arc<AtomicBool>,
        release: Mutex<Receiver<()>>,
    }

    impl Ui for Watch {
        fn status(&self, text: &str) {
            if text.starts_with(self.hold) && !self.held.swap(true, Ordering::SeqCst) {
                let _ = self.release.lock().unwrap().recv_timeout(Duration::from_secs(30));
            }
        }
        fn notify(&self, title: &str, body: &str) {
            let _ = self.notices.lock().unwrap().send((title.to_string(), body.to_string()));
        }
        fn ask(&self, _: &str, _: u64, _: &str, _: &str, _: Ask) {}
        fn withdraw(&self, _: &str) {}
        fn changed(&self) {}
        fn attention(&self) {}
    }

    #[test]
    fn a_cancelled_backup_stops_and_the_client_waits_for_sync_now() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (shared, storage) = one_client(&tmp);
        let (notices_tx, _notices) = channel();
        let (release, release_rx) = channel();
        let held = Arc::new(AtomicBool::new(false));
        let ui = Watch { notices: Mutex::new(notices_tx), hold: "Classic: uploading", held: held.clone(), release: Mutex::new(release_rx) };
        let (tx, rx) = channel();
        let worker_shared = shared.clone();
        std::thread::spawn(move || run(worker_shared, rx, ui));
        tx.send(Msg::Job(Job::Backup, "_classic_".into())).unwrap();

        // Cancel pressed while the backup uploads.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !held.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the backup never started uploading");
            std::thread::sleep(Duration::from_millis(20));
        }
        shared.cancels.lock().unwrap()["_classic_"].store(true, Ordering::SeqCst);
        release.send(()).unwrap();
        let text = || shared.flavours.lock().unwrap().get("_classic_").map(|s| s.text.clone()).unwrap_or_default();
        while text() != "Backup cancelled" {
            assert!(Instant::now() < deadline, "the backup wasn't cancelled: {}", text());
            std::thread::sleep(Duration::from_millis(20));
        }
        let remote = hearthsync_core::folder::FolderRemote(storage.join("HearthSync"));
        assert!(remote.get_backup("_classic_").unwrap().is_none());

        // Left alone: no upload starts by itself (the next pass is due within a tick)...
        std::thread::sleep(TICK + Duration::from_secs(2));
        assert!(remote.head("_classic_").unwrap().sync.is_none(), "a sync started after the Cancel");
        // ...until Sync now.
        tx.send(Msg::SyncNow).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while remote.head("_classic_").unwrap().sync.is_none() {
            assert!(Instant::now() < deadline, "Sync now didn't sync");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn cancelling_one_client_leaves_the_others_running() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (shared, storage) = synced_clients(&tmp, &["_classic_", "_classic_era_"]);
        let (notices_tx, notices) = channel();
        let (release, release_rx) = channel();
        let held = Arc::new(AtomicBool::new(false));
        let ui = Watch { notices: Mutex::new(notices_tx), hold: "Classic: uploading", held: held.clone(), release: Mutex::new(release_rx) };
        let (tx, rx) = channel();
        let worker_shared = shared.clone();
        std::thread::spawn(move || run(worker_shared, rx, ui));
        tx.send(Msg::Job(Job::Backup, "_classic_".into())).unwrap();

        // Classic's Cancel pressed while its backup uploads...
        let deadline = Instant::now() + Duration::from_secs(30);
        while !held.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "Classic's backup never started uploading");
            std::thread::sleep(Duration::from_millis(20));
        }
        shared.cancels.lock().unwrap()["_classic_"].store(true, Ordering::SeqCst);
        // ...and Classic Era, asked for a backup then, makes it all the same.
        tx.send(Msg::Job(Job::Backup, "_classic_era_".into())).unwrap();
        let backed_up = |label: &str| (format!("HearthSync: {label}"), "Backed up this computer's files.".to_string());
        loop {
            let notice = notices.recv_timeout(Duration::from_secs(60)).expect("Classic Era's backup never finished");
            assert_ne!(notice, backed_up("Classic"), "Classic backed up after its Cancel");
            if notice == backed_up("Classic Era") {
                break;
            }
        }
        release.send(()).unwrap();
        let text = || shared.flavours.lock().unwrap().get("_classic_").map(|s| s.text.clone()).unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(30);
        while text() != "Backup cancelled" {
            assert!(Instant::now() < deadline, "Classic's backup wasn't cancelled: {}", text());
            std::thread::sleep(Duration::from_millis(20));
        }
        let remote = hearthsync_core::folder::FolderRemote(storage.join("HearthSync"));
        assert!(remote.get_backup("_classic_").unwrap().is_none());
        assert!(remote.get_backup("_classic_era_").unwrap().is_some());
    }

    /// A storage folder and one synced client (Classic) with a few files, as the workers see them.
    fn one_client(tmp: &tempfile::TempDir) -> (Arc<Shared>, PathBuf) {
        synced_clients(tmp, &["_classic_"])
    }

    /// A storage folder and these synced clients, each with a few files, as the workers see them.
    fn synced_clients(tmp: &tempfile::TempDir, names: &[&str]) -> (Arc<Shared>, PathBuf) {
        let game = tmp.path().join("game");
        for name in names {
            for (rel, text) in [
                ("WTF/Account/ME/SavedVariables/A.lua", "a = 1"),
                ("Interface/AddOns/A/A.toc", "## Title: A"),
                ("Interface/AddOns/B/B.toc", "## Title: B"),
            ] {
                let path = game.join(name).join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
        }
        let storage = tmp.path().join("storage");
        std::fs::create_dir_all(&storage).unwrap();
        let client = serde_json::json!({ "enabled": true, "options": Options::default(), "skip_backup_suggestion": true });
        let flavours: serde_json::Map<String, serde_json::Value> = names.iter().map(|n| (n.to_string(), client.clone())).collect();
        let config: Config = serde_json::from_value(serde_json::json!({
            "machine": { "id": "id-PC", "name": "PC" },
            "game_root": game,
            "flavours": flavours,
            "provider": "folder",
            "folder_path": storage,
        }))
        .unwrap();
        let provider: Arc<dyn Provider> = Arc::new(SyncedFolder::new(Some(storage.clone())));
        let shared = Arc::new(Shared {
            provider: std::sync::RwLock::new(provider),
            config: Mutex::new(config),
            config_path: tmp.path().join("config.json"),
            data_dir: tmp.path().join("data"),
            status: Mutex::default(),
            flavours: Mutex::default(),
            busy: AtomicUsize::default(),
            sync_lock: SyncLock::default(),
            blocked: Mutex::default(),
            cancels: Mutex::default(),
            location: Mutex::default(),
            linked: Mutex::default(),
        });
        (shared, storage)
    }

    #[test]
    fn clients_sync_at_the_same_time() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (shared, _) = synced_clients(&tmp, &["_classic_", "_classic_era_"]);
        let (notices_tx, notices) = channel();
        let (release, release_rx) = channel();
        let held = Arc::new(AtomicBool::new(false));
        let ui = Watch { notices: Mutex::new(notices_tx), hold: "Classic: uploading", held: held.clone(), release: Mutex::new(release_rx) };
        let (tx, rx) = channel();
        std::thread::spawn(move || run(shared, rx, ui));
        tx.send(Msg::Job(Job::Backup, "_classic_".into())).unwrap();
        tx.send(Msg::Job(Job::Backup, "_classic_era_".into())).unwrap();

        let backed_up = |label: &str| (format!("HearthSync: {label}"), "Backed up this computer's files.".to_string());
        let next_backup = || loop {
            let notice = notices.recv_timeout(Duration::from_secs(60)).expect("no backup finished");
            if notice.1 == backed_up("").1 {
                return notice;
            }
        };
        // Classic is held in its first upload; Classic Era backs up meanwhile...
        assert_eq!(next_backup(), backed_up("Classic Era"), "a client waited for another");
        assert!(held.load(Ordering::SeqCst), "Classic was held meanwhile");
        // ...and Classic, let go, finishes too.
        release.send(()).unwrap();
        assert_eq!(next_backup(), backed_up("Classic"));
    }
}
