//! `hearthsync-cli`: HearthSync from the command line, for scripts and AI agents. It works on the app's own
//! settings, sign-ins and sync records (the same data directory), so it and the app always agree; the two take
//! turns through a lock, never syncing at once. Commands that change settings refuse while the app runs.
//!
//! Every command takes --json for machine-readable output. Exit codes: 0 done, 1 failed, 2 nothing could be done
//! yet (WoW running, another computer playing, an upload or download waiting for --yes), 3 not set up (no
//! settings, signed out, unknown client), 4 busy (the app is syncing right now; try again shortly).

/// `println!`, ending quietly when whoever reads the output stops early (`| head`) rather than panicking.
macro_rules! outln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        if let Err(e) = writeln!(std::io::stdout(), $($arg)*) {
            if e.kind() == std::io::ErrorKind::BrokenPipe {
                std::process::exit(0);
            }
        }
    }};
}

mod dev;

use anyhow::Context;
use clap::{Parser, Subcommand};
use hearthsync_config::window::size_text;
use hearthsync_config::{Config, PROVIDERS, flavour_label, make_provider};
use hearthsync_core::game;
use hearthsync_core::storage::Provider;
use hearthsync_core::sync::{Action, Engine, GC_GRACE, Head, KEEP_MONTH, KEEP_OFF, KEEP_WEEK, Outcome, Progress, Step};
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "hearthsync-cli", version, about = "HearthSync from command line: sync World of Warcraft settings and addons through the app's storage. Works on the HearthSync app's own settings and sign-ins.")]
struct Cli {
    /// Print the result as JSON (on stdout); progress and messages stay off.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Storage, sign-in and each game client's sync state. Changes nothing.
    Status {
        /// One game client (e.g. forever, retail, classic-era); all when left out.
        client: Option<String>,
    },
    /// Syncs now: uploads this computer's changes or downloads newer ones, as the app would. WoW must be closed.
    Sync {
        /// One game client; every enabled one when left out.
        client: Option<String>,
        /// Go ahead with an upload or download that the "Ask before" settings would hold for approval.
        #[arg(long)]
        yes: bool,
        /// Only say what would be uploaded or downloaded; change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Every version of a client that can be gone back to, newest first (ids for `restore --version`).
    History {
        client: String,
        /// How far back History goes, for every computer: week (the default), month, or off (no earlier versions).
        /// Versions it leaves out go after the next upload.
        #[arg(long)]
        keep: Option<String>,
        /// First removes every earlier version (the latest and the backup stay). History stays on as chosen with
        /// --keep: later uploads keep versions again.
        #[arg(long)]
        clear: bool,
    },
    /// Backs up this computer's files of a client to the storage, replacing its backup.
    Backup { client: String },
    /// Loads a client's backup (or, with --version, any version from `history`) onto this computer, overwriting its
    /// settings and addons (needs --yes). The version it replaces is kept, so this can be undone.
    Restore {
        client: String,
        /// A version id from `history`; the backup when left out.
        #[arg(long)]
        version: Option<String>,
        /// Confirms overwriting this computer's files (the window asks in a popup; here --yes does).
        #[arg(long)]
        yes: bool,
    },
    /// Deletes a client's backup from the storage; synced files stay (needs --yes).
    RemoveBackup {
        client: String,
        #[arg(long)]
        yes: bool,
    },
    /// When a much smaller upload is held (a reset UI?): keeps this computer's session as a spare copy and
    /// downloads the latest settings instead (needs --yes).
    DownloadInstead {
        client: String,
        #[arg(long)]
        yes: bool,
    },
    /// Deletes what's uploaded for a client (the latest sync and History); its backup stays (needs --yes). Files on
    /// computers stay.
    Remove {
        client: String,
        #[arg(long)]
        yes: bool,
    },
    /// Lists the game clients; or turns one on or off (only while the app isn't running).
    Clients {
        #[command(subcommand)]
        change: Option<ClientChange>,
    },
    /// Shows the storage; or switches it (only while the app isn't running).
    Storage {
        #[command(subcommand)]
        change: Option<StorageChange>,
    },
    /// Signs in to the chosen storage (opens the browser).
    SignIn,
    /// Signs out of the chosen storage.
    SignOut,
    #[command(hide = true)]
    Dev(dev::Args),
}

#[derive(Subcommand)]
enum ClientChange {
    /// Syncs this client on this computer.
    Enable { client: String },
    /// Stops syncing this client on this computer.
    Disable { client: String },
    /// This computer only downloads this client: changes made here aren't uploaded.
    DownloadOnly { client: String },
    /// This computer only uploads this client: changes from other computers aren't downloaded.
    UploadOnly { client: String },
    /// This computer uploads and downloads this client (the default).
    Both { client: String },
    /// This computer uploads this client's changes again.
    Upload { client: String },
    /// This computer downloads this client's changes again.
    Download { client: String },
}

#[derive(Subcommand)]
enum StorageChange {
    /// Switches to google-drive, onedrive, dropbox, or folder (with --dir: a shared directory or iCloud Drive).
    Set {
        provider: String,
        /// For folder: the directory every computer reaches.
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

/// Why a command stopped, as an exit code: see the module comment.
enum Stop {
    Failed(anyhow::Error),
    NotYet(String),
    NotSetUp(String),
    Busy,
}

impl From<anyhow::Error> for Stop {
    fn from(e: anyhow::Error) -> Stop {
        Stop::Failed(e)
    }
}

type Res<T> = std::result::Result<T, Stop>;

/// The app's state as the command line sees it.
struct App {
    data_dir: PathBuf,
    config: Config,
    provider: Arc<dyn Provider>,
    json: bool,
}

impl App {
    fn open(json: bool) -> Res<App> {
        let default = hearthsync_config::default_data_dir().context("no data directory on this system")?;
        let data_dir = hearthsync_config::find_data_dir(&default);
        // Like the app: on macOS and Linux the sign-ins are kept in files, not a keychain.
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            hearthsync_net::credentials::use_files_in(data_dir.clone());
        }
        let path = hearthsync_config::config_path(&data_dir);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Stop::NotSetUp("HearthSync is not set up on this computer: open the app once first".into()));
            }
            Err(e) => return Err(anyhow::Error::from(e).context(format!("reading {}", path.display())).into()),
        };
        let config: Config =
            serde_json::from_str(&text).with_context(|| format!("cannot read the settings in {}", path.display()))?;
        let provider = make_provider(&config);
        Ok(App { data_dir, config, provider, json })
    }

    /// The storage, signed in and usable, or why not.
    fn storage(&self) -> Res<Arc<dyn hearthsync_core::storage::Storage>> {
        if let Some(reason) = self.provider.unavailable() {
            return Err(Stop::NotSetUp(format!("cannot use {}: {reason}", self.provider.name())));
        }
        if self.provider.needs_sign_in() && !self.provider.signed_in() {
            return Err(Stop::NotSetUp(format!("not signed in to {}: run `hearthsync-cli sign-in`", self.provider.name())));
        }
        Ok(self.provider.storage()?)
    }

    /// Takes the sync lock, or reports that the app is syncing.
    fn lock(&self) -> Res<hearthsync_config::Lock> {
        hearthsync_config::try_lock(&self.data_dir, hearthsync_config::SYNC_LOCK)?.ok_or(Stop::Busy)
    }

    /// Settings changes need the app closed: it keeps the settings in memory and would write over them.
    fn settings_free(&self) -> Res<()> {
        if hearthsync_config::app_running(&self.data_dir) {
            return Err(Stop::NotYet("HearthSync app is running: change this in its window, or quit it first".into()));
        }
        Ok(())
    }

    fn save(&self) -> Res<()> {
        Ok(self.config.save(&hearthsync_config::config_path(&self.data_dir))?)
    }

    /// A client named as people say it ("forever", "Classic Era", "classic-era") or as its directory
    /// ("_classic_era_").
    fn client(&self, name: &str) -> Res<String> {
        let wanted = name.trim().to_lowercase().replace(['-', ' '], "_");
        let wanted = wanted.trim_matches('_');
        self.config
            .flavours
            .keys()
            .find(|f| f.trim_matches('_') == wanted)
            .cloned()
            .ok_or_else(|| Stop::NotSetUp(format!("no game client \"{name}\": see `hearthsync-cli clients`")))
    }

    /// The clients a command applies to: the one named, or every enabled one.
    fn clients(&self, name: Option<&str>) -> Res<Vec<String>> {
        match name {
            Some(name) => Ok(vec![self.client(name)?]),
            None => Ok(self.config.flavours.iter().filter(|(_, f)| f.enabled).map(|(n, _)| n.clone()).collect()),
        }
    }

    /// The sync engine for a client, on the given storage.
    fn engine<'a>(&self, remote: &'a dyn hearthsync_core::storage::Storage, flavour: &str) -> Res<Engine<&'a dyn hearthsync_core::storage::Storage>> {
        let flavour_dir = self
            .config
            .flavour_dir(flavour)
            .ok_or_else(|| Stop::NotSetUp(format!("{}: game directory not found", flavour_label(flavour))))?;
        let options = self.config.flavours.get(flavour).map(|f| f.options.clone()).unwrap_or_default();
        let label = flavour_label(flavour);
        // Progress only for someone watching a terminal: scripts and agents get the result alone.
        let quiet = self.json || !std::io::stderr().is_terminal();
        Ok(Engine {
            remote,
            flavour: flavour.to_string(),
            flavour_dir,
            data_dir: self.data_dir.clone(),
            me: self.config.machine.clone(),
            options,
            progress: (!quiet).then(|| -> hearthsync_core::sync::ProgressFn { Arc::new(move |p: &Progress| progress(&label, p)) }),
            gc_grace: GC_GRACE,
        })
    }

    fn say(&self, text: &str) {
        if !self.json {
            outln!("{text}");
        }
    }
}

/// A transfer's progress on stderr, for people watching.
fn progress(label: &str, p: &Progress) {
    if p.step == Step::Checking {
        return;
    }
    let verb = if p.step == Step::Uploading { "uploading" } else { "downloading" };
    eprint!("\r{label}: {verb} {} of {} ({})    ", p.piece, p.pieces, p.name);
    if p.total > 0 && p.bytes >= p.total {
        eprintln!();
    }
}

/// One client's state from its head and this computer's record of the last sync.
fn client_status(app: &App, remote: Option<&dyn hearthsync_core::storage::Storage>, flavour: &str) -> Value {
    let f = &app.config.flavours[flavour];
    let mut out = json!({
        "client": flavour,
        "label": flavour_label(flavour),
        "enabled": f.enabled,
        "downloadOnly": !f.options.upload,
        "uploadOnly": !f.options.download,
        "found": app.config.flavour_dir(flavour).is_some(),
    });
    let (Some(remote), Some(dir)) = (remote, app.config.flavour_dir(flavour)) else { return out };
    out["wowRunning"] = json!(game::wow_running(&dir));
    let engine = match app.engine(remote, flavour) {
        Ok(engine) => engine,
        Err(_) => return out,
    };
    let head: Head = match remote.head(flavour) {
        Ok(head) => head,
        Err(e) => {
            out["error"] = json!(format!("{e:#}"));
            return out;
        }
    };
    let me = &app.config.machine.id;
    let backup = engine.backup_info().ok().flatten();
    // What the latest sync and the backup take up in the storage (bytes), where known.
    let (latest_size, backup_size) = engine.sizes(&head, backup.as_ref()).unwrap_or((None, None));
    if let Some(sync) = &head.sync {
        out["lastUpload"] =
            json!({ "computer": sync.machine.name, "thisComputer": &sync.machine.id == me, "time": sync.created_at, "bytes": latest_size });
    }
    out["playingOn"] = json!(head.claim.as_ref().filter(|c| c.active() && &c.machine.id != me).map(|c| c.machine.name.clone()));
    if let Some(backup) = &backup {
        out["backup"] = json!({ "computer": backup.machine.name, "time": backup.created_at, "bytes": backup_size });
    }
    // What a sync would do now (`preview`, changing nothing): so a name clash, the settings guard holding an upload,
    // or a change here waiting to go up isn't shown as synced.
    let marker = engine.marker().ok();
    let state = match (&head.sync, marker, engine.preview()) {
        (_, _, Err(e)) => {
            out["error"] = json!(format!("{e:#}"));
            "error"
        }
        (_, _, Ok(Outcome::Pending { action: Action::UploadSmaller { files, previous }, .. })) => {
            out["heldFiles"] = json!({ "files": files, "previous": previous });
            "upload-held-by-the-settings-guard"
        }
        (_, _, Ok(Outcome::Waiting { reason })) => {
            out["waiting"] = json!(reason);
            "waiting"
        }
        (None, _, Ok(Outcome::Pending { action: Action::Upload, .. })) => "nothing-uploaded",
        (_, _, Ok(Outcome::Pending { action: Action::Upload, .. })) => "upload-waiting",
        (_, _, Ok(Outcome::Pending { action: Action::Download { .. }, .. })) => "newer-available",
        (None, _, _) => "nothing-uploaded",
        (_, Some(m), _) if m.session_start.is_some() => "upload-waiting",
        (Some(s), Some(m), _) if m.remote_hash.as_deref() != Some(s.hash.as_str()) => "newer-available",
        (Some(_), Some(_), _) => "synced",
        (Some(_), None, _) => "unknown",
    };
    out["state"] = json!(state);
    out
}

fn status(app: &App, client: Option<&str>) -> Res<Value> {
    let flavours = match client {
        Some(name) => vec![app.client(name)?],
        None => app.config.flavours.keys().cloned().collect(),
    };
    let storage = app.storage();
    let ready = storage.as_ref().ok().cloned();
    let clients: Vec<Value> = flavours.iter().map(|f| client_status(app, ready.as_deref(), f)).collect();
    let location = ready.as_ref().and_then(|s| s.location().ok());
    let out = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "computer": app.config.machine.name,
        "appRunning": hearthsync_config::app_running(&app.data_dir),
        "paused": app.config.paused,
        "setUp": app.config.reviewed,
        "storage": {
            "provider": app.provider.id(),
            "name": app.provider.name(),
            "signedIn": !app.provider.needs_sign_in() || app.provider.signed_in(),
            "ready": ready.is_some(),
            "problem": storage.err().map(|s| match s { Stop::NotSetUp(m) | Stop::NotYet(m) => m, Stop::Failed(e) => format!("{e:#}"), Stop::Busy => "busy".into() }),
            "location": location,
        },
        "clients": clients,
    });
    if !app.json {
        let s = &out["storage"];
        outln!("HearthSync {} on {}", out["version"].as_str().unwrap_or(""), app.config.machine.name);
        outln!("Storage: {}{}", app.provider.name(), s["location"].as_str().map(|l| format!(" ({l})")).unwrap_or_default());
        if let Some(problem) = s["problem"].as_str() {
            outln!("  {problem}");
        }
        for c in &clients {
            let state = if c["enabled"] == json!(false) {
                "off".to_string()
            } else if c["found"] == json!(false) {
                "game directory not found".to_string()
            } else {
                c["state"].as_str().map(|s| s.replace('-', " ")).unwrap_or_else(|| "not checked (storage not ready)".into())
            };
            let last = c["lastUpload"]["computer"].as_str().map(|n| format!(", last upload from {n}")).unwrap_or_default();
            let playing = c["playingOn"].as_str().map(|n| format!(", {n} is playing")).unwrap_or_default();
            let why = c["error"].as_str().or(c["waiting"].as_str()).map(|w| format!(": {w}")).unwrap_or_default();
            outln!("{:12} {state}{why}{last}{playing}", c["label"].as_str().unwrap_or(""));
        }
    }
    Ok(out)
}

/// An outcome for people and as JSON; and whether it counts as "nothing could be done yet".
fn outcome(label: &str, o: &Outcome) -> (String, Value, bool) {
    match o {
        Outcome::UpToDate => (format!("{label}: up to date"), json!({ "result": "up-to-date" }), false),
        Outcome::UploadOnly { from } => (
            format!("{label}: upload only: {from}'s changes are not downloaded"),
            json!({ "result": "upload-only", "from": from }),
            false,
        ),
        Outcome::DownloadOnly { playing } => (
            format!("{label}: download only: {}", if *playing { "this session is not uploaded" } else { "changes made here are not uploaded" }),
            json!({ "result": "download-only", "playing": playing }),
            false,
        ),
        Outcome::Uploaded { pieces } => (format!("{label}: uploaded ({pieces} changed)"), json!({ "result": "uploaded", "pieces": pieces }), false),
        Outcome::Pulled { from, pieces } => (format!("{label}: downloaded from {from} ({pieces} changed)"), json!({ "result": "downloaded", "from": from, "pieces": pieces }), false),
        Outcome::Claimed { .. } => (format!("{label}: playing here; uploads when WoW quits"), json!({ "result": "claimed" }), false),
        Outcome::Superseded { by } => (format!("{label}: {by} logged in. A copy of current session's data was made."), json!({ "result": "superseded", "by": by }), false),
        Outcome::Waiting { reason } => (format!("{label}: waiting: {reason}"), json!({ "result": "waiting", "reason": reason }), true),
        Outcome::Pending { action: Action::UploadSmaller { files, previous }, .. } => (
            format!(
                "{label}: this computer's settings are much smaller than the last upload ({files} files, was {previous}): \
                 run `sync --yes` to upload them anyway, or `download-instead` to get the latest"
            ),
            json!({ "result": "needs-approval", "action": "upload-smaller", "files": files, "previous": previous }),
            true,
        ),
        Outcome::Pending { action, changes } => {
            let what = match action {
                Action::Download { from } => format!("a download from {}", from.name),
                _ => "an upload".to_string(),
            };
            let what = if changes.is_empty() { what } else { format!("{what} ({})", changes.join(", ")) };
            (format!("{label}: {what} is waiting for approval: run again with --yes"), json!({ "result": "needs-approval", "action": what }), true)
        }
    }
}

/// `sync --dry-run`: what each client's sync would do, changing nothing.
fn preview(app: &App, client: Option<&str>) -> Res<Value> {
    let remote = app.storage()?;
    let mut results = Vec::new();
    for flavour in app.clients(client)? {
        let label = flavour_label(&flavour);
        let (text, value) = match app.engine(&*remote, &flavour)?.preview().with_context(|| format!("checking {label}"))? {
            Outcome::Pending { action, changes } => {
                let (what, result) = match &action {
                    Action::Download { from } => (format!("would download from {}", from.name), "would-download"),
                    Action::UploadSmaller { .. } => ("would ask first (its settings shrank a lot), then upload".to_string(), "would-ask"),
                    Action::Upload => ("would upload".to_string(), "would-upload"),
                };
                (format!("{label}: {what}: {}", changes.join(", ")), json!({ "result": result, "changes": changes }))
            }
            other => {
                let (text, value, _) = outcome(&label, &other);
                (text, value)
            }
        };
        app.say(&text);
        let mut value = value;
        value["client"] = json!(flavour);
        results.push(value);
    }
    Ok(json!({ "results": results, "dryRun": true }))
}

/// "just now", "5 min ago", "3 h ago", "2 days ago".
fn ago(time: i64) -> String {
    // The time is the storage's word, so any value is taken (no overflow).
    let s = hearthsync_core::pieces::now().saturating_sub(time).max(0);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

/// `history`: the versions of a client that can be gone back to; with `keep`, first changes how far back it goes
/// (or turns it off), and with `clear`, first removes the earlier versions.
fn history(app: &App, client: &str, keep: Option<&str>, clear: bool) -> Res<Value> {
    let flavour = app.client(client)?;
    let remote = app.storage()?;
    let engine = app.engine(&*remote, &flavour)?;
    if let Some(keep) = keep {
        let days = match keep.trim().to_lowercase().as_str() {
            "off" | "0" => KEEP_OFF,
            "week" | "1-week" | "7" => KEEP_WEEK,
            "month" | "1-month" | "30" => KEEP_MONTH,
            _ => return Err(Stop::NotSetUp(format!("--keep takes off, week or month, not \"{keep}\""))),
        };
        let _lock = app.lock()?;
        engine.set_keep_days(days)?;
    }
    if clear {
        let _lock = app.lock()?;
        engine.clear_history()?;
    }
    let history = engine.history()?;
    if !app.json {
        let length = match history.keep_days {
            KEEP_OFF => "History is off",
            KEEP_MONTH => "History goes back a month",
            _ => "History goes back a week",
        };
        let total = history.total.map(|t| format!(", {} in the storage in all", size_text(t))).unwrap_or_default();
        outln!("{length}{total}");
        for v in &history.versions {
            let kind = serde_json::to_value(v.kind).ok().and_then(|k| k.as_str().map(str::to_string)).unwrap_or_default();
            let addons = format!("{} addon{}", v.addons, if v.addons == 1 { "" } else { "s" });
            let holds = match (v.settings, v.addons) {
                (true, 0) => "settings, no addons".to_string(),
                (true, _) => format!("settings and {addons}"),
                (false, _) => format!("{addons}, no settings"),
            };
            let size = v.size.map(size_text).unwrap_or_default();
            outln!("{:44} {:16} {:12} {:12} {size:>8}  {holds}", v.id, kind, v.computer, ago(v.time));
        }
    }
    Ok(json!({ "client": flavour, "versions": history.versions, "keepDays": history.keep_days, "total": history.total }))
}

fn sync(app: &App, client: Option<&str>, yes: bool) -> Res<Value> {
    if !app.config.reviewed {
        return Err(Stop::NotSetUp("choose what to sync in HearthSync settings first".into()));
    }
    let remote = app.storage()?;
    let _lock = app.lock()?;
    let mut results = Vec::new();
    let mut not_yet = false;
    for flavour in app.clients(client)? {
        let label = flavour_label(&flavour);
        let engine = app.engine(&*remote, &flavour)?;
        let allow = |action: &Action, _: &[String]| match action {
            Action::Upload => yes || !app.config.ask_before_upload,
            Action::Download { .. } => yes || !app.config.ask_before_download,
            // The settings guard: only an explicit --yes.
            Action::UploadSmaller { .. } => yes,
        };
        let (text, mut value, waiting) = outcome(&label, &engine.idle_with(allow).with_context(|| format!("syncing {label}"))?);
        app.say(&text);
        not_yet |= waiting;
        value["client"] = json!(flavour);
        results.push(value);
    }
    let out = json!({ "results": results });
    if not_yet { Err(Stop::NotYet(out.to_string())) } else { Ok(out) }
}

/// Backup, restore, remove-backup or remove for one client; `version` picks what restore loads.
fn job(app: &App, client: &str, what: &str, yes: bool, version: Option<&str>) -> Res<Value> {
    if what != "backup" && !yes {
        let why = match what {
            "restore" => "overwrites this computer's files (the version it replaces is kept)",
            "download-instead" => "overwrites this computer's files (a copy of current session's data is made)",
            _ => "deletes files and cannot be undone",
        };
        return Err(Stop::NotYet(format!("{what} {why}: run again with --yes")));
    }
    let flavour = app.client(client)?;
    let label = flavour_label(&flavour);
    let remote = app.storage()?;
    let _lock = app.lock()?;
    let text = match what {
        "backup" => {
            app.engine(&*remote, &flavour)?.backup()?;
            format!("{label}: backed up this computer's files")
        }
        "restore" => match version {
            Some(id) => {
                let v = app.engine(&*remote, &flavour)?.restore_version(id)?;
                format!("{label}: loaded the version from {} ({id}). Changes will be propagated.", v.computer)
            }
            None => {
                let from = app.engine(&*remote, &flavour)?.restore()?.machine.name;
                format!("{label}: loaded the backup from {from}. Changes will be propagated.")
            }
        },
        "remove-backup" => {
            app.engine(&*remote, &flavour)?.remove_backup()?;
            format!("{label}: removed the backup from {}", app.provider.name())
        }
        "download-instead" => {
            app.engine(&*remote, &flavour)?.keep_remote()?;
            format!("{label}: downloaded latest settings. A copy of current session's data was made.")
        }
        _ => {
            app.engine(&*remote, &flavour)?.remove_uploads()?;
            format!("{label}: removed the uploaded files from {}; the backup stays", app.provider.name())
        }
    };
    app.say(&text);
    Ok(json!({ "client": flavour, "result": what, "message": text }))
}

fn clients(app: &mut App, change: Option<ClientChange>) -> Res<Value> {
    if let Some(change) = change {
        app.settings_free()?;
        let name = match &change {
            ClientChange::Enable { client }
            | ClientChange::Disable { client }
            | ClientChange::DownloadOnly { client }
            | ClientChange::UploadOnly { client }
            | ClientChange::Both { client }
            | ClientChange::Upload { client }
            | ClientChange::Download { client } => client,
        };
        let flavour = app.client(name)?;
        let f = app.config.flavours.get_mut(&flavour).expect("known client");
        let (enabled, upload, download) = (f.enabled, f.options.upload, f.options.download);
        let (now, said) = match change {
            ClientChange::Enable { .. } => ((true, upload, download), "on"),
            ClientChange::Disable { .. } => ((false, upload, download), "off"),
            ClientChange::DownloadOnly { .. } => ((enabled, false, true), "download only on this computer"),
            ClientChange::UploadOnly { .. } => ((enabled, true, false), "upload only on this computer"),
            ClientChange::Both { .. } => ((enabled, true, true), "uploads and downloads on this computer"),
            ClientChange::Upload { .. } => ((enabled, true, download), "uploads from this computer"),
            ClientChange::Download { .. } => ((enabled, upload, true), "downloads to this computer"),
        };
        (f.enabled, f.options.upload, f.options.download) = now;
        app.save()?;
        app.say(&format!("{}: {said}", flavour_label(&flavour)));
    }
    let list: Vec<Value> = app
        .config
        .flavours
        .iter()
        .map(|(name, f)| {
            json!({ "client": name, "label": flavour_label(name), "enabled": f.enabled, "found": app.config.flavour_dir(name).is_some(),
                    "settings": f.options.settings, "addons": f.options.addons, "excludedAddons": f.options.excluded_addons,
                    "upload": f.options.upload, "download": f.options.download })
        })
        .collect();
    if !app.json {
        for c in &list {
            let found = if c["found"] == json!(true) { "" } else { " (game directory not found)" };
            let only = if c["upload"] == json!(false) {
                ", download only"
            } else if c["download"] == json!(false) {
                ", upload only"
            } else {
                ""
            };
            outln!("{:12} {}{only}{found}", c["label"].as_str().unwrap_or(""), if c["enabled"] == json!(true) { "on" } else { "off" });
        }
    }
    Ok(json!({ "clients": list }))
}

fn storage(app: &mut App, change: Option<StorageChange>) -> Res<Value> {
    if let Some(StorageChange::Set { provider, dir }) = change {
        app.settings_free()?;
        if !PROVIDERS.iter().any(|(id, _)| *id == provider) {
            let ids: Vec<&str> = PROVIDERS.iter().map(|(id, _)| *id).collect();
            return Err(Stop::NotSetUp(format!("unknown storage \"{provider}\": use one of {}", ids.join(", "))));
        }
        if provider == "folder" {
            let dir = dir.ok_or_else(|| Stop::NotSetUp("folder needs --dir <directory>".into()))?;
            if !dir.is_dir() {
                return Err(Stop::NotSetUp(format!("{} is not a directory", dir.display())));
            }
            app.config.folder_path = Some(dir);
        }
        app.config.provider = provider;
        app.save()?;
        app.provider = make_provider(&app.config);
        app.say(&format!("Storage: {}", app.provider.name()));
    }
    let location = app.storage().ok().and_then(|s| s.location().ok());
    let out = json!({
        "provider": app.provider.id(),
        "name": app.provider.name(),
        "directory": app.config.folder_path,
        "signedIn": !app.provider.needs_sign_in() || app.provider.signed_in(),
        "location": location,
        "choices": PROVIDERS.iter().map(|(id, name)| json!({ "provider": id, "name": name })).collect::<Vec<_>>(),
    });
    if !app.json {
        outln!("{}{}", app.provider.name(), location.map(|l| format!(" ({l})")).unwrap_or_default());
    }
    Ok(out)
}

fn run(cli: Cli) -> Res<Value> {
    let json = cli.json;
    if let Command::Dev(args) = cli.command {
        dev::main(args)?;
        return Ok(Value::Null);
    }
    let mut app = App::open(json)?;
    match cli.command {
        Command::Status { client } => status(&app, client.as_deref()),
        Command::Sync { client, dry_run: true, .. } => preview(&app, client.as_deref()),
        Command::Sync { client, yes, .. } => sync(&app, client.as_deref(), yes),
        Command::History { client, keep, clear } => history(&app, &client, keep.as_deref(), clear),
        Command::Backup { client } => job(&app, &client, "backup", true, None),
        Command::Restore { client, version, yes } => job(&app, &client, "restore", yes, version.as_deref()),
        Command::RemoveBackup { client, yes } => job(&app, &client, "remove-backup", yes, None),
        Command::DownloadInstead { client, yes } => job(&app, &client, "download-instead", yes, None),
        Command::Remove { client, yes } => job(&app, &client, "remove", yes, None),
        Command::Clients { change } => clients(&mut app, change),
        Command::Storage { change } => storage(&mut app, change),
        Command::SignIn => {
            if !app.provider.needs_sign_in() {
                return Err(Stop::NotSetUp(format!("{} needs no sign-in", app.provider.name())));
            }
            app.provider.sign_in()?;
            app.say(&format!("Signed in to {}", app.provider.name()));
            Ok(json!({ "signedIn": true, "provider": app.provider.id() }))
        }
        Command::SignOut => {
            app.provider.sign_out()?;
            app.say(&format!("Signed out of {}", app.provider.name()));
            Ok(json!({ "signedIn": false, "provider": app.provider.id() }))
        }
        Command::Dev(_) => unreachable!(),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.json;
    let (code, error, kind) = match run(cli) {
        Ok(Value::Null) => return ExitCode::SUCCESS,
        Ok(value) => {
            if json {
                outln!("{value}");
            }
            return ExitCode::SUCCESS;
        }
        Err(Stop::Failed(e)) => (1, format!("{e:#}"), "failed"),
        Err(Stop::NotYet(m)) => (2, m, "not-yet"),
        Err(Stop::NotSetUp(m)) => (3, m, "not-set-up"),
        Err(Stop::Busy) => (4, "the HearthSync app is syncing right now; try again shortly".to_string(), "busy"),
    };
    // A sync that had to wait already carries its results as JSON.
    let detail: Value = serde_json::from_str(&error).unwrap_or(Value::Null);
    if json {
        let mut out = json!({ "error": kind, "message": if detail.is_null() { json!(error) } else { Value::Null } });
        if !detail.is_null() {
            out = json!({ "error": kind, "results": detail["results"] });
        }
        outln!("{out}");
    } else if detail.is_null() {
        eprintln!("hearthsync-cli: {error}");
    }
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_time_from_the_storage_is_taken() {
        let now = hearthsync_core::pieces::now();
        assert_eq!(ago(now - 600), "10 min ago");
        assert_eq!(ago(i64::MAX), "just now");
        assert!(ago(i64::MIN).ends_with("days ago"));
    }
}
