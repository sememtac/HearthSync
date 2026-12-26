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

/// One sync: which piece (by hash) each part of the install is at.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SyncState {
    pub machine: Machine,
    /// When the WoW session these settings came from started (unix seconds).
    pub session_start: i64,
    pub created_at: i64,
    pub pieces: BTreeMap<String, String>,
    pub hash: String,
}

/// The shared state of one flavour: who claimed it last, and the current sync.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Head {
    pub claim: Option<Claim>,
    pub sync: Option<SyncState>,
}

/// Where heads and pieces live: Google Drive in the app, a folder in tests. A sync is kept per flavour and
/// game version (`scope` = "_forever_/1.60.1"); pieces are shared by all versions of a flavour, since a piece
/// is named by its contents.
pub trait Remote {
    fn head(&self, scope: &str) -> Result<Head>;
    fn put_head(&self, scope: &str, head: &Head) -> Result<()>;
    /// The game versions that have a sync for this flavour.
    fn list_versions(&self, flavour: &str) -> Result<Vec<String>>;
    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>>;
    /// `bytes(done, total)` is called as the transfer goes.
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()>;
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()>;
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()>;
    fn put_superseded(&self, scope: &str, name: &str, sync: &SyncState) -> Result<()>;
    fn list_superseded(&self, scope: &str) -> Result<Vec<(String, SyncState)>>;
    fn delete_superseded(&self, scope: &str, name: &str) -> Result<()>;
}

/// Lets an engine borrow a remote shared with other engines (one Drive client for every flavour).
impl<T: Remote + ?Sized> Remote for &T {
    fn head(&self, scope: &str) -> Result<Head> {
        (**self).head(scope)
    }
    fn put_head(&self, scope: &str, head: &Head) -> Result<()> {
        (**self).put_head(scope, head)
    }
    fn list_versions(&self, flavour: &str) -> Result<Vec<String>> {
        (**self).list_versions(flavour)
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
    fn put_superseded(&self, scope: &str, name: &str, sync: &SyncState) -> Result<()> {
        (**self).put_superseded(scope, name, sync)
    }
    fn list_superseded(&self, scope: &str) -> Result<Vec<(String, SyncState)>> {
        (**self).list_superseded(scope)
    }
    fn delete_superseded(&self, scope: &str, name: &str) -> Result<()> {
        (**self).delete_superseded(scope, name)
    }
}

pub struct FolderRemote(pub PathBuf);

impl FolderRemote {
    fn dir(&self, path: &str, sub: &str) -> Result<PathBuf> {
        let dir = path.split('/').fold(self.0.clone(), |p, part| p.join(part)).join(sub);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }
}

impl Remote for FolderRemote {
    fn head(&self, scope: &str) -> Result<Head> {
        match fs::read_to_string(self.dir(scope, "")?.join("head.json")) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Head::default()),
            Err(e) => Err(e.into()),
        }
    }
    fn put_head(&self, scope: &str, head: &Head) -> Result<()> {
        Ok(fs::write(self.dir(scope, "")?.join("head.json"), serde_json::to_vec_pretty(head)?)?)
    }
    fn list_versions(&self, flavour: &str) -> Result<Vec<String>> {
        let mut out: Vec<String> = fs::read_dir(self.dir(flavour, "")?)?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().join("head.json").is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        out.sort();
        Ok(out)
    }
    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>> {
        Ok(fs::read_dir(self.dir(flavour, "pieces")?)?
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".zip").map(str::to_string))
            .collect())
    }
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let n = fs::copy(self.dir(flavour, "pieces")?.join(format!("{hash}.zip")), dest)?;
        bytes(n, n);
        Ok(())
    }
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let n = fs::copy(src, self.dir(flavour, "pieces")?.join(format!("{hash}.zip")))?;
        bytes(n, n);
        Ok(())
    }
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        Ok(fs::remove_file(self.dir(flavour, "pieces")?.join(format!("{hash}.zip")))?)
    }
    fn put_superseded(&self, scope: &str, name: &str, sync: &SyncState) -> Result<()> {
        Ok(fs::write(self.dir(scope, "superseded")?.join(format!("{name}.json")), serde_json::to_vec(sync)?)?)
    }
    fn list_superseded(&self, scope: &str) -> Result<Vec<(String, SyncState)>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.dir(scope, "superseded")?)? {
            let path = entry?.path();
            if let Some(name) = path.file_stem().map(|n| n.to_string_lossy().into_owned()) {
                out.push((name, serde_json::from_str(&fs::read_to_string(&path)?)?));
            }
        }
        Ok(out)
    }
    fn delete_superseded(&self, scope: &str, name: &str) -> Result<()> {
        Ok(fs::remove_file(self.dir(scope, "superseded")?.join(format!("{name}.json")))?)
    }
}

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
    /// The game client version this sync belongs to ("1.60.1"); see `game::client_version`.
    pub version: String,
    pub flavour_dir: PathBuf,
    pub data_dir: PathBuf,
    pub me: Machine,
    pub options: Options,
    /// Called during checking, uploads and downloads; None to stay quiet.
    pub progress: Option<ProgressFn>,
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

    fn scope(&self) -> String {
        format!("{}/{}", self.flavour, self.version)
    }

    /// This game version's head. A version with nothing yet starts from the newest sync of another version
    /// (the game patched), so a machine that missed the last download can't upload older settings over it.
    pub fn head(&self) -> Result<Head> {
        let head = self.remote.head(&self.scope())?;
        if head.sync.is_some() || head.claim.is_some() {
            return Ok(head);
        }
        let mut newest: Option<Head> = None;
        for version in self.remote.list_versions(&self.flavour)? {
            if version == self.version {
                continue;
            }
            let other = self.remote.head(&format!("{}/{version}", self.flavour))?;
            let time = |h: &Head| h.sync.as_ref().map(|s| s.created_at);
            if other.sync.is_some() && newest.as_ref().is_none_or(|n| time(&other) > time(n)) {
                newest = Some(other);
            }
        }
        match newest {
            Some(seed) => {
                self.remote.put_head(&self.scope(), &seed)?;
                Ok(seed)
            }
            None => Ok(head),
        }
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

    fn sync_state(&self, session_start: i64, pieces: BTreeMap<String, String>) -> SyncState {
        SyncState {
            machine: self.me.clone(),
            session_start,
            created_at: now(),
            hash: pieces::sync_hash(&pieces),
            pieces,
        }
    }

    /// WoW started here: this machine becomes the authority.
    pub fn launch(&self) -> Result<Outcome> {
        let mut head = self.head()?;
        let mut marker = self.marker()?;
        let mut warnings = Vec::new();
        if let Some(sync) = &head.sync {
            if marker.remote_hash.as_deref() != Some(sync.hash.as_str()) && sync.machine.id != self.me.id {
                warnings.push(format!("{}'s newer settings weren't downloaded first", sync.machine.name));
            }
        }
        if let Some(c) = &head.claim {
            if !c.released && c.machine.id != self.me.id {
                warnings.push(format!("{}'s session wasn't uploaded; it will be kept as a spare copy", c.machine.name));
            }
        }
        let start = now();
        head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: false });
        self.remote.put_head(&self.scope(), &head)?;
        marker.session_start = Some(start);
        self.save_marker(&marker)?;
        Ok(Outcome::Claimed { warnings })
    }

    /// WoW exited here: upload the session, as the head if this machine still holds the claim.
    pub fn exit(&self) -> Result<Outcome> {
        if game::wow_running(&self.flavour_dir) {
            bail!("WoW is still running");
        }
        let mut marker = self.marker()?;
        let Some(start) = marker.session_start else { bail!("no session to upload") };
        let mut head = self.head()?;
        let local = self.local()?;
        marker.note_deletions(&local, &self.options);
        let wanted = self.merged(&local, &marker, &head);
        let sent = self.upload_pieces(&wanted, &local)?;
        let sync = self.sync_state(start, wanted);
        let holder = head.claim.as_ref().filter(|c| !(c.machine.id == self.me.id && c.session_start == start));

        let outcome = if let Some(other) = holder {
            let by = other.machine.name.clone();
            self.remote.put_superseded(&self.scope(), &format!("{}-{}", self.me.name, start), &sync)?;
            // Count the local files as synced so the winner's upload is pulled over them.
            marker.synced = local;
            Outcome::Superseded { by }
        } else {
            head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: true });
            marker.remote_hash = Some(sync.hash.clone());
            head.sync = Some(sync);
            self.remote.put_head(&self.scope(), &head)?;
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
            return if allow(&Action::Upload) { self.exit() } else { pending(Action::Upload) };
        }
        let head = self.head()?;
        let local = self.local()?;
        marker.note_deletions(&local, &self.options);
        let local_changed = local != marker.synced;
        let open_elsewhere = head.claim.as_ref().filter(|c| !c.released && c.machine.id != self.me.id);
        let waiting = |c: &Claim| Ok(Outcome::Waiting { reason: format!("{} is playing", c.machine.name) });

        let Some(remote) = &head.sync else {
            if let Some(c) = open_elsewhere {
                return waiting(c);
            }
            if local.is_empty() {
                return Ok(Outcome::UpToDate);
            }
            return if allow(&Action::Upload) { self.upload_unseen_session() } else { pending(Action::Upload) };
        };
        let remote_changed = marker.remote_hash.as_deref() != Some(remote.hash.as_str());
        let download = Action::Download { from: remote.machine.name.clone() };
        match (local_changed, remote_changed) {
            (false, false) => Ok(Outcome::UpToDate),
            (true, false) => match open_elsewhere {
                Some(c) => waiting(c),
                None if allow(&Action::Upload) => self.upload_unseen_session(),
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
                    let sync = self.sync_state(now(), wanted);
                    self.remote.put_superseded(&self.scope(), &format!("{}-{}", self.me.name, now()), &sync)?;
                }
                self.pull(&head, &local, &marker)
            }
            (false, true) => self.pull(&head, &local, &marker),
        }
    }

    fn upload_unseen_session(&self) -> Result<Outcome> {
        let mut head = self.head()?;
        let start = now();
        head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: false });
        self.remote.put_head(&self.scope(), &head)?;
        let mut marker = self.marker()?;
        marker.session_start = Some(start);
        self.save_marker(&marker)?;
        self.exit()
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
            self.report(Step::Downloading, i + 1, todo.len(), key, 0, 0);
            let file = self.scratch("incoming.zip")?;
            let bytes = |done, total| self.report(Step::Downloading, i + 1, todo.len(), key, done, total);
            self.remote.get_piece(&self.flavour, hash, &file, &bytes)?;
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

    /// Deletes pieces no longer used by the head or the newest superseded copies.
    fn collect_garbage(&self) -> Result<()> {
        // Pieces are shared by every game version of the flavour, so every version's head counts.
        let mut keep = BTreeSet::new();
        for version in self.remote.list_versions(&self.flavour)? {
            let scope = format!("{}/{version}", self.flavour);
            keep.extend(self.remote.head(&scope)?.sync.into_iter().flat_map(|s| s.pieces.into_values()));
            let mut superseded = self.remote.list_superseded(&scope)?;
            superseded.sort_by_key(|(_, s)| std::cmp::Reverse(s.created_at));
            for (i, (name, sync)) in superseded.into_iter().enumerate() {
                if i < SUPERSEDED_KEPT {
                    keep.extend(sync.pieces.into_values());
                } else {
                    self.remote.delete_superseded(&scope, &name)?;
                }
            }
        }
        for hash in self.remote.list_pieces(&self.flavour)? {
            if !keep.contains(&hash) {
                self.remote.delete_piece(&self.flavour, &hash)?;
            }
        }
        Ok(())
    }
}
