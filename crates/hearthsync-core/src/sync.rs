//! Who holds the settings. A WoW account can only be logged in on one machine at a time, so the machine
//! where WoW last started is the authority: it claims the flavour when the game starts and uploads its
//! settings when the game exits; the other machines pull them while their game is closed. A session that
//! was cut off by a newer login elsewhere is uploaded as a superseded copy and never becomes the head.
//!
//! Each machine chooses what it syncs (settings, addons, addons left out). What a machine doesn't sync it
//! neither downloads nor drops from the head, so the other machines keep getting it.

use crate::pieces::{self, HashCache, SETTINGS, now};
use crate::game;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Machine {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Claim {
    pub machine: Machine,
    pub session_start: i64,
    pub released: bool,
}

/// How long an unreleased claim counts as that computer still playing. Past it, the session is taken to have
/// ended without HearthSync seeing it (a crash, a computer left off), and the others stop waiting for it; if
/// that computer comes back, its session is still uploaded (or kept as a spare copy if another took over).
pub const CLAIM_ABANDONED: i64 = 24 * 3600;

impl Claim {
    /// Whether this claim still means a computer is playing: not released, and not abandoned.
    pub fn active(&self) -> bool {
        !self.released && now() - self.session_start < CLAIM_ABANDONED
    }
}

/// The settings guard: an upload whose settings have lost more than half the files of the last upload's (and
/// that had at least this many) waits for the user. A reset UI or a fresh install would otherwise replace
/// years of settings on every computer.
const SHRINK_GUARD_MIN: usize = 20;

/// One sync: which piece (by hash) each part of the install is at.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SyncState {
    pub machine: Machine,
    /// When the WoW session these settings came from started (unix seconds).
    pub session_start: i64,
    pub created_at: i64,
    pub pieces: BTreeMap<String, String>,
    pub hash: String,
    /// How many files the settings piece holds (for the settings guard); absent in older syncs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_files: Option<usize>,
}

/// The shared state of one flavour: who claimed it last, and the current sync.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Head {
    pub claim: Option<Claim>,
    pub sync: Option<SyncState>,
}

/// Where heads and pieces live: Google Drive in the app, a folder in tests.
pub trait Remote {
    fn head(&self, flavour: &str) -> Result<Head>;
    fn put_head(&self, flavour: &str, head: &Head) -> Result<()>;
    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>>;
    /// `bytes(done, total)` is called as the transfer goes.
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()>;
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()>;
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()>;
    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()>;
    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>>;
    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()>;
    /// The client's backup, made on request and loaded on request; it never syncs by itself.
    fn get_backup(&self, flavour: &str) -> Result<Option<SyncState>>;
    fn put_backup(&self, flavour: &str, backup: &SyncState) -> Result<()>;
    /// Deletes the backup's record (its pieces go in the next cleanup); fine when there's none.
    fn delete_backup(&self, flavour: &str) -> Result<()>;
}

/// Lets an engine borrow a remote shared with other engines (one Drive client for every flavour).
impl<T: Remote + ?Sized> Remote for &T {
    fn head(&self, flavour: &str) -> Result<Head> {
        (**self).head(flavour)
    }
    fn put_head(&self, flavour: &str, head: &Head) -> Result<()> {
        (**self).put_head(flavour, head)
    }
    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>> {
        (**self).list_pieces(flavour)
    }
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        (**self).get_piece(flavour, hash, dest, bytes)
    }
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        (**self).put_piece(flavour, hash, src, bytes)
    }
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        (**self).delete_piece(flavour, hash)
    }
    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        (**self).put_superseded(flavour, name, sync)
    }
    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        (**self).list_superseded(flavour)
    }
    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()> {
        (**self).delete_superseded(flavour, name)
    }
    fn get_backup(&self, flavour: &str) -> Result<Option<SyncState>> {
        (**self).get_backup(flavour)
    }
    fn put_backup(&self, flavour: &str, backup: &SyncState) -> Result<()> {
        (**self).put_backup(flavour, backup)
    }
    fn delete_backup(&self, flavour: &str) -> Result<()> {
        (**self).delete_backup(flavour)
    }
}

pub use crate::folder::FolderRemote;

/// What this machine syncs. Everything is on by default.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Options {
    /// WTF/Account: every addon's settings and each character's enabled-addons list.
    pub settings: bool,
    pub addons: bool,
    /// Addon folders this machine leaves out.
    pub excluded_addons: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options { settings: true, addons: true, excluded_addons: Vec::new() }
    }
}

impl Options {
    pub fn syncs(&self, key: &str) -> bool {
        match pieces::addon_name(key) {
            Some(name) => self.addons && !self.excluded_addons.iter().any(|a| a == name),
            None => key == SETTINGS && self.settings,
        }
    }
}

/// This machine's memory of one flavour, kept in the app's data folder.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Marker {
    /// Each synced piece as it was on this machine right after the last push or pull.
    pub synced: BTreeMap<String, String>,
    /// Hash of the head's sync at that moment.
    pub remote_hash: Option<String>,
    /// Start of a WoW session on this machine that hasn't been uploaded yet.
    pub session_start: Option<i64>,
    /// Pieces removed on this machine after they were synced (an uninstalled addon). They aren't pulled back
    /// or uploaded from here, until they appear here again.
    #[serde(default)]
    pub deleted: BTreeSet<String>,
}

impl Marker {
    fn note_deletions(&mut self, local: &BTreeMap<String, String>, options: &Options) {
        for key in self.synced.keys() {
            if options.syncs(key) && !local.contains_key(key) {
                self.deleted.insert(key.clone());
            }
        }
        self.deleted.retain(|k| !local.contains_key(k));
    }
}

/// Something the engine wants to do that the user can be asked about first.
#[derive(Debug, PartialEq, Clone)]
pub enum Action {
    Upload,
    Download { from: String },
    /// An upload whose settings are much smaller than the last upload's (see the settings guard): it goes
    /// ahead only when the user says so, whatever the "ask before uploading" setting.
    UploadSmaller { files: usize, previous: usize },
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    UpToDate,
    Claimed { warnings: Vec<String> },
    Uploaded { pieces: usize },
    Superseded { by: String },
    Pulled { from: String, pieces: usize },
    Waiting { reason: String },
    /// The action wasn't allowed yet; nothing changed.
    Pending { action: Action },
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Checking,
    Uploading,
    Downloading,
}

/// How far a long step has got: piece `piece` of `pieces`, and bytes within that piece.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Progress {
    pub step: Step,
    pub piece: usize,
    pub pieces: usize,
    pub name: String,
    pub bytes: u64,
    pub total: u64,
}

pub type ProgressFn = std::sync::Arc<dyn Fn(&Progress) + Send + Sync>;

pub struct Engine<R: Remote> {
    pub remote: R,
    pub flavour: String,
    pub flavour_dir: PathBuf,
    pub data_dir: PathBuf,
    pub me: Machine,
    pub options: Options,
    /// Called during checking, uploads and downloads; None to stay quiet.
    pub progress: Option<ProgressFn>,
    /// How long, in seconds, a piece must have gone unused before the cleanup deletes it. Another computer
    /// uploads its pieces before the head that lists them, so a piece seen unused once may be on its way in.
    /// `GC_GRACE` in the app; 0 in tests.
    pub gc_grace: i64,
}

/// The cleanup's grace period for the app: long enough for any upload to finish writing its head.
pub const GC_GRACE: i64 = 6 * 3600;

/// A machine name made safe for a file name on every storage ("Andy's PC: 2" becomes "Andy_s_PC__2").
fn file_part(name: &str) -> String {
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    if safe.trim_matches('_').is_empty() { "computer".into() } else { safe }
}

/// A piece key as people read it: "settings" or the addon folder's name.
fn piece_name(key: &str) -> String {
    pieces::addon_name(key).unwrap_or(key).to_string()
}

const BACKUPS_KEPT: usize = 10;
const SUPERSEDED_KEPT: usize = 5;

impl<R: Remote> Engine<R> {
    fn data_file(&self, suffix: &str) -> PathBuf {
        self.data_dir.join(format!("{}.{suffix}", self.flavour))
    }

    pub fn marker(&self) -> Result<Marker> {
        match fs::read_to_string(self.data_file("marker.json")) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Marker::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save_marker(&self, marker: &Marker) -> Result<()> {
        fs::create_dir_all(&self.data_dir)?;
        Ok(fs::write(self.data_file("marker.json"), serde_json::to_vec_pretty(marker)?)?)
    }

    fn report(&self, step: Step, piece: usize, pieces: usize, key: &str, bytes: u64, total: u64) {
        if let Some(progress) = &self.progress {
            progress(&Progress { step, piece, pieces, name: piece_name(key), bytes, total });
        }
    }

    fn scratch(&self, name: &str) -> Result<PathBuf> {
        let dir = self.data_dir.join("tmp");
        fs::create_dir_all(&dir)?;
        Ok(dir.join(name))
    }

    /// The pieces this machine syncs, as they are on disk now.
    pub fn local(&self) -> Result<BTreeMap<String, String>> {
        pieces::recover_interrupted(&self.flavour_dir);
        let cache_path = self.data_file("hashes.json");
        let mut cache = HashCache::load(&cache_path);
        let mut keys = vec![SETTINGS.to_string()];
        keys.extend(game::addon_folders(&self.flavour_dir)?.iter().map(|n| pieces::addon_key(n)));
        let keys: Vec<String> = keys.into_iter().filter(|k| self.options.syncs(k)).collect();
        let mut out = BTreeMap::new();
        for (i, key) in keys.iter().enumerate() {
            self.report(Step::Checking, i + 1, keys.len(), key, 0, 0);
            if let Some(hash) = cache.piece_hash(&self.flavour_dir, key)? {
                out.insert(key.clone(), hash);
            }
        }
        cache.save(&cache_path)?;
        Ok(out)
    }

    /// The sync this machine would upload: its own pieces, minus ones deleted here since the last sync, plus
    /// the head's pieces for everything it doesn't sync or never had.
    fn merged(&self, local: &BTreeMap<String, String>, marker: &Marker, head: &Head) -> BTreeMap<String, String> {
        let mut out = local.clone();
        if let Some(sync) = &head.sync {
            for (key, hash) in &sync.pieces {
                if !out.contains_key(key) && !(self.options.syncs(key) && marker.deleted.contains(key)) {
                    out.insert(key.clone(), hash.clone());
                }
            }
        }
        out
    }

    /// Uploads the pieces Drive doesn't have yet; returns how many.
    fn upload_pieces(&self, wanted: &BTreeMap<String, String>, local: &BTreeMap<String, String>) -> Result<usize> {
        let have = self.remote.list_pieces(&self.flavour)?;
        let todo: Vec<(&String, &String)> =
            wanted.iter().filter(|(key, hash)| !have.contains(*hash) && local.get(*key) == Some(*hash)).collect();
        for (i, (key, hash)) in todo.iter().enumerate() {
            self.report(Step::Uploading, i + 1, todo.len(), key, 0, 0);
            let file = self.scratch("piece.zip")?;
            pieces::build(&self.flavour_dir, key, &file)?;
            let bytes = |done, total| self.report(Step::Uploading, i + 1, todo.len(), key, done, total);
            self.remote.put_piece(&self.flavour, hash, &file, &bytes)?;
        }
        Ok(todo.len())
    }

    fn sync_state(&self, session_start: i64, pieces: BTreeMap<String, String>, head: &Head) -> Result<SyncState> {
        // The settings piece's file count: counted here when it's this computer's, else carried over.
        let settings_files = match pieces.get(SETTINGS) {
            Some(hash) if head.sync.as_ref().and_then(|s| s.pieces.get(SETTINGS)) == Some(hash) => {
                head.sync.as_ref().and_then(|s| s.settings_files)
            }
            Some(_) => Some(pieces::files(&self.flavour_dir, SETTINGS)?.len()),
            None => None,
        };
        Ok(SyncState {
            machine: self.me.clone(),
            session_start,
            created_at: now(),
            hash: pieces::sync_hash(&pieces),
            pieces,
            settings_files,
        })
    }

    /// The settings guard's question, if uploading this computer's settings would replace the head's with far
    /// fewer files.
    fn shrinking(&self, local: &BTreeMap<String, String>, head: &Head) -> Result<Option<Action>> {
        let Some(sync) = &head.sync else { return Ok(None) };
        let (Some(mine), Some(previous)) = (local.get(SETTINGS), sync.settings_files) else { return Ok(None) };
        if !self.options.syncs(SETTINGS) || sync.pieces.get(SETTINGS) == Some(mine) || previous < SHRINK_GUARD_MIN {
            return Ok(None);
        }
        let files = pieces::files(&self.flavour_dir, SETTINGS)?.len();
        Ok((files * 2 < previous).then_some(Action::UploadSmaller { files, previous }))
    }

    /// WoW started here: this machine becomes the authority.
    pub fn launch(&self) -> Result<Outcome> {
        let mut head = self.remote.head(&self.flavour)?;
        let mut marker = self.marker()?;
        let mut warnings = Vec::new();
        if let Some(sync) = &head.sync {
            if marker.remote_hash.as_deref() != Some(sync.hash.as_str()) && sync.machine.id != self.me.id {
                warnings.push(format!(
                    "{}'s newer settings hadn't downloaded yet: when you quit, this session replaces them and theirs are kept as a spare copy",
                    sync.machine.name
                ));
            }
        }
        if let Some(c) = &head.claim {
            if !c.released && c.machine.id != self.me.id {
                warnings.push(format!("{}'s session wasn't uploaded; it will be kept as a spare copy", c.machine.name));
            }
        }
        let start = now();
        head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: false });
        self.remote.put_head(&self.flavour, &head)?;
        marker.session_start = Some(start);
        self.save_marker(&marker)?;
        Ok(Outcome::Claimed { warnings })
    }

    /// WoW exited here: upload the session, as the head if this machine still holds the claim.
    pub fn exit(&self) -> Result<Outcome> {
        self.exit_with(&|_| true)
    }

    /// `exit`, asking `allow` before the settings guard lets a much smaller upload replace the head.
    fn exit_with(&self, allow: &dyn Fn(&Action) -> bool) -> Result<Outcome> {
        if game::wow_running(&self.flavour_dir) {
            bail!("WoW is still running");
        }
        let mut marker = self.marker()?;
        let Some(start) = marker.session_start else { bail!("no session to upload") };
        let mut head = self.remote.head(&self.flavour)?;
        let local = self.local()?;
        let holder = head.claim.clone().filter(|c| !(c.machine.id == self.me.id && c.session_start == start));
        if holder.is_none() {
            if let Some(action) = self.shrinking(&local, &head)?.filter(|a| !allow(a)) {
                return Ok(Outcome::Pending { action });
            }
        }
        marker.note_deletions(&local, &self.options);
        let wanted = self.merged(&local, &marker, &head);
        let sent = self.upload_pieces(&wanted, &local)?;
        let sync = self.sync_state(start, wanted, &head)?;

        let outcome = if let Some(other) = holder {
            let by = other.machine.name.clone();
            self.remote.put_superseded(&self.flavour, &format!("{}-{}", file_part(&self.me.name), start), &sync)?;
            // Count the local files as synced so the winner's upload is pulled over them.
            marker.synced = local;
            Outcome::Superseded { by }
        } else {
            // Another computer's upload that never reached this one (WoW started here before it arrived): this
            // session replaces it, but it's kept as a spare copy instead of being lost.
            if let Some(theirs) = head
                .sync
                .as_ref()
                .filter(|s| s.machine.id != self.me.id && marker.remote_hash.as_deref() != Some(s.hash.as_str()))
            {
                let name = format!("{}-{}", file_part(&theirs.machine.name), theirs.session_start);
                self.remote.put_superseded(&self.flavour, &name, theirs)?;
            }
            head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: true });
            marker.remote_hash = Some(sync.hash.clone());
            head.sync = Some(sync);
            self.remote.put_head(&self.flavour, &head)?;
            marker.synced = local;
            Outcome::Uploaded { pieces: sent }
        };
        marker.session_start = None;
        self.save_marker(&marker)?;
        self.collect_garbage()?;
        Ok(outcome)
    }

    /// Run while WoW is closed: finish an interrupted upload, pull another machine's newer settings, or
    /// upload a session the app didn't see start.
    pub fn idle(&self) -> Result<Outcome> {
        self.idle_with(|_| true)
    }

    /// Like `idle`, but every upload or download first asks `allow`; when it says no, nothing changes and
    /// the outcome is `Pending`.
    pub fn idle_with(&self, allow: impl Fn(&Action) -> bool) -> Result<Outcome> {
        if game::wow_running(&self.flavour_dir) {
            return Ok(Outcome::Waiting { reason: "WoW is running".into() });
        }
        let pending = |action: Action| Ok(Outcome::Pending { action });
        let mut marker = self.marker()?;
        if marker.session_start.is_some() {
            return if allow(&Action::Upload) { self.exit_with(&allow) } else { pending(Action::Upload) };
        }
        let head = self.remote.head(&self.flavour)?;
        let local = self.local()?;
        marker.note_deletions(&local, &self.options);
        let local_changed = local != marker.synced;
        let open_elsewhere = head.claim.as_ref().filter(|c| c.active() && c.machine.id != self.me.id);
        let waiting = |c: &Claim| Ok(Outcome::Waiting { reason: format!("{} is playing", c.machine.name) });

        let Some(remote) = &head.sync else {
            if let Some(c) = open_elsewhere {
                return waiting(c);
            }
            if local.is_empty() {
                return Ok(Outcome::UpToDate);
            }
            return if allow(&Action::Upload) { self.upload_unseen_session(&allow) } else { pending(Action::Upload) };
        };
        let remote_changed = marker.remote_hash.as_deref() != Some(remote.hash.as_str());
        let download = Action::Download { from: remote.machine.name.clone() };
        match (local_changed, remote_changed) {
            (false, false) => Ok(Outcome::UpToDate),
            (true, false) => match open_elsewhere {
                Some(c) => waiting(c),
                None if allow(&Action::Upload) => self.upload_unseen_session(&allow),
                None => pending(Action::Upload),
            },
            (_, true) if !allow(&download) => pending(download),
            // A local session the app missed collides with a claimed one elsewhere: the claimed session
            // wins; the local pieces go up as a superseded copy and into the backup before the pull. A
            // machine that has nothing yet (a fresh install) just pulls.
            (true, true) => {
                if !local.is_empty() {
                    let wanted = self.merged(&local, &marker, &head);
                    self.upload_pieces(&wanted, &local)?;
                    let sync = self.sync_state(now(), wanted, &head)?;
                    self.remote.put_superseded(&self.flavour, &format!("{}-{}", file_part(&self.me.name), now()), &sync)?;
                }
                self.pull(&head, &local, &marker)
            }
            (false, true) => self.pull(&head, &local, &marker),
        }
    }

    /// Whether a full idle check has anything to find from the storage's side: a session here still to
    /// upload, or a sync from another computer this one hasn't taken. Reads only the head, not this
    /// computer's files, so it's cheap enough to ask often.
    pub fn remote_news(&self) -> Result<bool> {
        self.news_in(&self.remote.head(&self.flavour)?)
    }

    /// `remote_news` for a head already read.
    pub fn news_in(&self, head: &Head) -> Result<bool> {
        let marker = self.marker()?;
        Ok(marker.session_start.is_some() || head.sync.as_ref().map(|s| s.hash.as_str()) != marker.remote_hash.as_deref())
    }

    /// Deletes the client's backup and the pieces only it used; the synced files stay.
    pub fn remove_backup(&self) -> Result<()> {
        self.remote.delete_backup(&self.flavour)?;
        self.collect_garbage()
    }

    /// The client's backup, if one was made.
    pub fn backup_info(&self) -> Result<Option<SyncState>> {
        self.remote.get_backup(&self.flavour)
    }

    /// Backs up what this computer syncs, replacing the client's earlier backup. Only pieces Drive doesn't
    /// have yet are uploaded; the backup shares the sync's pieces.
    pub fn backup(&self) -> Result<SyncState> {
        let local = self.local()?;
        if local.is_empty() {
            bail!("Nothing to back up on this computer");
        }
        self.upload_pieces(&local, &local)?;
        let backup = self.sync_state(now(), local, &Head::default())?;
        self.remote.put_backup(&self.flavour, &backup)?;
        Ok(backup)
    }

    /// Loads the backup onto this computer (the parts it syncs; current files go to the local backups
    /// first), then makes the result the latest sync so the other computers get it too.
    pub fn restore(&self) -> Result<SyncState> {
        if game::wow_running(&self.flavour_dir) {
            bail!("Quit WoW before loading a backup");
        }
        let backup = self.remote.get_backup(&self.flavour)?.context("No backup to load")?;
        let head = self.remote.head(&self.flavour)?;
        if let Some(c) = head.claim.as_ref().filter(|c| c.active() && c.machine.id != self.me.id) {
            bail!("{} is playing; load the backup after it quits", c.machine.name);
        }
        let local = self.local()?;
        let todo: Vec<(&String, &String)> = backup
            .pieces
            .iter()
            .filter(|(key, hash)| self.options.syncs(key) && local.get(*key) != Some(*hash))
            .collect();
        let saved = self.data_dir.join("backups").join(format!("{}-{}", self.flavour, now()));
        for (i, (key, hash)) in todo.iter().enumerate() {
            if game::wow_running(&self.flavour_dir) {
                bail!("WoW started while loading the backup; load it again after you quit");
            }
            self.report(Step::Downloading, i + 1, todo.len(), key, 0, 0);
            let file = self.scratch("incoming.zip")?;
            let bytes = |done, total| self.report(Step::Downloading, i + 1, todo.len(), key, done, total);
            self.remote.get_piece(&self.flavour, hash, &file, &bytes)?;
            pieces::verify(&file, key, hash)?;
            fs::create_dir_all(&saved)?;
            pieces::apply(&file, &self.flavour_dir, key, &saved.join(format!("{}.zip", key.replace(':', "_"))))?;
        }
        self.prune_backups()?;
        // Loading a backup is the user's own choice, so the settings guard doesn't ask again.
        self.upload_unseen_session(&|_| true)?;
        Ok(backup)
    }

    /// Drops this computer's session that's waiting to upload (the settings guard's "download instead"): it's
    /// kept as a spare copy, this computer's claim is released, and the latest sync is pulled over it.
    pub fn keep_remote(&self) -> Result<Outcome> {
        if game::wow_running(&self.flavour_dir) {
            bail!("Quit WoW first");
        }
        let mut marker = self.marker()?;
        let mut head = self.remote.head(&self.flavour)?;
        let local = self.local()?;
        let start = marker.session_start.unwrap_or_else(now);
        let wanted = self.merged(&local, &marker, &head);
        self.upload_pieces(&wanted, &local)?;
        let spare = self.sync_state(start, wanted, &head)?;
        self.remote.put_superseded(&self.flavour, &format!("{}-{}", file_part(&self.me.name), start), &spare)?;
        if let Some(claim) = head.claim.as_mut().filter(|c| c.machine.id == self.me.id && !c.released) {
            claim.released = true;
            self.remote.put_head(&self.flavour, &head)?;
        }
        marker.session_start = None;
        self.save_marker(&marker)?;
        if head.sync.is_none() {
            return Ok(Outcome::UpToDate);
        }
        self.pull(&head, &local, &marker)
    }

    fn upload_unseen_session(&self, allow: &dyn Fn(&Action) -> bool) -> Result<Outcome> {
        let mut head = self.remote.head(&self.flavour)?;
        // Ask before claiming, so a held upload doesn't leave the others thinking this computer plays.
        if let Some(action) = self.shrinking(&self.local()?, &head)?.filter(|a| !allow(a)) {
            return Ok(Outcome::Pending { action });
        }
        let start = now();
        head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: false });
        self.remote.put_head(&self.flavour, &head)?;
        let mut marker = self.marker()?;
        marker.session_start = Some(start);
        self.save_marker(&marker)?;
        self.exit_with(allow)
    }

    fn pull(&self, head: &Head, local: &BTreeMap<String, String>, marker: &Marker) -> Result<Outcome> {
        let remote = head.sync.as_ref().context("nothing to pull")?;
        let backups = self.data_dir.join("backups").join(format!("{}-{}", self.flavour, now()));
        let todo: Vec<(&String, &String)> = remote
            .pieces
            .iter()
            .filter(|(key, hash)| self.options.syncs(key) && local.get(*key) != Some(*hash))
            .filter(|(key, _)| local.contains_key(*key) || !marker.deleted.contains(*key))
            .collect();
        for (i, (key, hash)) in todo.iter().enumerate() {
            // WoW started mid-download: stop between pieces; the rest comes after it quits (the marker isn't
            // updated, so the next idle picks up the remaining pieces).
            if game::wow_running(&self.flavour_dir) {
                return Ok(Outcome::Waiting { reason: "WoW started; the download finishes after you quit".into() });
            }
            self.report(Step::Downloading, i + 1, todo.len(), key, 0, 0);
            let file = self.scratch("incoming.zip")?;
            let bytes = |done, total| self.report(Step::Downloading, i + 1, todo.len(), key, done, total);
            self.remote.get_piece(&self.flavour, hash, &file, &bytes)?;
            pieces::verify(&file, key, hash)?;
            fs::create_dir_all(&backups)?;
            let backup = backups.join(format!("{}.zip", key.replace(':', "_")));
            pieces::apply(&file, &self.flavour_dir, key, &backup)?;
        }
        let applied = todo.len();
        self.prune_backups()?;

        // Only pieces that now match the head count as synced; local-only and merged pieces stay "changed",
        // so the next idle uploads them and the head gains them.
        let now_local = self.local()?;
        let synced = now_local.into_iter().filter(|(k, h)| remote.pieces.get(k) == Some(h)).collect();
        self.save_marker(&Marker {
            synced,
            remote_hash: Some(remote.hash.clone()),
            session_start: None,
            deleted: marker.deleted.clone(),
        })?;
        Ok(Outcome::Pulled { from: remote.machine.name.clone(), pieces: applied })
    }

    fn prune_backups(&self) -> Result<()> {
        let dir = self.data_dir.join("backups");
        if !dir.is_dir() {
            return Ok(());
        }
        let prefix = format!("{}-", self.flavour);
        let mut mine: Vec<PathBuf> = fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&prefix)))
            .collect();
        mine.sort();
        let excess = mine.len().saturating_sub(BACKUPS_KEPT);
        for old in &mine[..excess] {
            fs::remove_dir_all(old)?;
        }
        Ok(())
    }

    /// Deletes pieces no longer used by the head, the backup or the newest superseded copies.
    fn collect_garbage(&self) -> Result<()> {
        let head = self.remote.head(&self.flavour)?;
        let mut keep: BTreeSet<String> = head.sync.iter().flat_map(|s| s.pieces.values().cloned()).collect();
        keep.extend(self.remote.get_backup(&self.flavour)?.into_iter().flat_map(|b| b.pieces.into_values()));
        let mut superseded = self.remote.list_superseded(&self.flavour)?;
        superseded.sort_by_key(|(_, s)| std::cmp::Reverse(s.created_at));
        for (i, (name, sync)) in superseded.into_iter().enumerate() {
            if i < SUPERSEDED_KEPT {
                keep.extend(sync.pieces.into_values());
            } else {
                self.remote.delete_superseded(&self.flavour, &name)?;
            }
        }
        // A piece goes only once it has been unused for the grace period, as first noted in this computer's
        // record of unused pieces.
        let record = self.data_file("unused-pieces.json");
        let seen: BTreeMap<String, i64> =
            fs::read(&record).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut still_unused = BTreeMap::new();
        let now = now();
        for hash in self.remote.list_pieces(&self.flavour)? {
            if keep.contains(&hash) {
                continue;
            }
            let since = seen.get(&hash).copied().unwrap_or(now);
            if now - since >= self.gc_grace {
                self.remote.delete_piece(&self.flavour, &hash)?;
            } else {
                still_unused.insert(hash, since);
            }
        }
        fs::create_dir_all(&self.data_dir)?;
        fs::write(&record, serde_json::to_vec(&still_unused)?)?;
        Ok(())
    }
}
