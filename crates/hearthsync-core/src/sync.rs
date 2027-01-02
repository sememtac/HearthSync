//! Who holds the settings. A WoW account can only be logged in on one machine at a time, so the machine
//! where WoW last started is the authority: it claims the flavour when the game starts and uploads its
//! settings when the game exits; the other machines pull them while their game is closed. A session that
//! was cut off by a newer login elsewhere is uploaded as a superseded copy and never becomes the head.
//!
//! Each machine chooses what it syncs (settings, addons, addons left out). What a machine doesn't sync it
//! neither downloads nor drops from the head, so the other machines keep getting it.

use crate::cancel;
use crate::errors::{ErrorKind, StorageError, kind_of};
use crate::storage::{self, Storage};
use crate::pieces::{self, HashCache, SETTINGS, now};
use crate::game;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Machine {
    pub id: String,
    pub name: String,
}

/// The longest computer name Settings takes.
pub const MACHINE_NAME_MAX: usize = 64;

/// The longest computer id or name a sync from the storage may give: far past any HearthSync makes (ids are 24
/// characters, names `MACHINE_NAME_MAX`), so only a damaged or hostile record is refused.
const MACHINE_FIELD_MAX: usize = 256;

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

/// How far past this computer's clock a time from the storage may be and still be believed: clocks drift or are
/// set wrong, but further ahead is damage. A claim from further ahead holds nobody back (it would until that date);
/// a record from further ahead gets no place of its own in History (`AHEAD_KEPT`).
pub const CLOCK_AHEAD: i64 = 24 * 3600;

impl Claim {
    /// Whether this claim still means a computer is playing: not released, not abandoned, and not from further
    /// ahead than a clock could be off.
    pub fn active(&self) -> bool {
        self.active_at(now())
    }

    /// The same, at the time `now`. The time is the storage's word, so any value is taken (no overflow).
    pub fn active_at(&self, now: i64) -> bool {
        !self.released
            && self.session_start <= now.saturating_add(CLOCK_AHEAD)
            && now.saturating_sub(self.session_start) < CLAIM_ABANDONED
    }
}

/// The settings guard: an upload whose settings have lost more than half the files of the last upload's (and
/// that had at least this many) waits for the user. A reset UI or a fresh install would otherwise replace
/// years of settings on every computer.
const SHRINK_GUARD_MIN: usize = 20;

/// One sync: which piece (by hash) each part of the install is at. Its hashes, piece names and sync hash are
/// checked as it's read (`UncheckedSync`), so a damaged or hostile record is refused as damaged rather than acted on.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(try_from = "UncheckedSync")]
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
    /// The latest sync this one replaced (its `id`), so a computer can tell when its upload was overwritten by
    /// one written from a read made just before it; absent in older syncs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

impl SyncState {
    /// Which upload this is: its pieces, when it was made and by whom (two uploads of the same files differ).
    pub fn id(&self) -> String {
        format!("{}/{}/{}", self.hash, self.created_at, self.machine.id)
    }
}

/// A sync as read from storage, before `SyncState` checks it.
#[derive(Deserialize)]
struct UncheckedSync {
    machine: Machine,
    session_start: i64,
    created_at: i64,
    pieces: BTreeMap<String, String>,
    hash: String,
    #[serde(default)]
    settings_files: Option<usize>,
    #[serde(default)]
    parent: Option<String>,
}

/// A hash as HearthSync writes them: SHA-256, in lowercase hex.
fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl TryFrom<UncheckedSync> for SyncState {
    type Error = String;

    fn try_from(s: UncheckedSync) -> Result<SyncState, String> {
        if !is_hash(&s.hash) {
            return Err(format!("{:?} is not a sync's hash", s.hash));
        }
        if let Some((key, hash)) = s.pieces.iter().find(|(key, hash)| !pieces::is_key(key) || !is_hash(hash)) {
            return Err(format!("{key:?} at {hash:?} is not a piece"));
        }
        // Changes are noticed by the sync's hash, so it has to be the hash of these pieces: a record whose pieces
        // were swapped under an old hash would otherwise look unchanged.
        if s.hash != pieces::sync_hash(&s.pieces) {
            return Err(format!("{:?} is not the hash of its pieces", s.hash));
        }
        if s.machine.id.chars().count() > MACHINE_FIELD_MAX || s.machine.name.chars().count() > MACHINE_FIELD_MAX {
            return Err("its computer's id or name is far longer than HearthSync's".into());
        }
        Ok(SyncState {
            machine: s.machine,
            session_start: s.session_start,
            created_at: s.created_at,
            pieces: s.pieces,
            hash: s.hash,
            settings_files: s.settings_files,
            parent: s.parent,
        })
    }
}

/// One version of a client's files that can be gone back to.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Version {
    /// What `Engine::restore_version` takes: "latest", "backup", "copy:<name>" or "local:<directory>".
    pub id: String,
    pub kind: VersionKind,
    /// The computer it came from.
    pub computer: String,
    /// When it was made (unix seconds).
    pub time: i64,
    /// What it holds, as people read it ("settings", addon names).
    pub parts: Vec<String>,
    /// Whether it holds the settings (some computers sync addons only).
    pub settings: bool,
    /// How many addons it holds.
    pub addons: usize,
    /// What it takes up in bytes: in the storage, or on this computer for a before-download copy. Versions share
    /// the pieces they have in common, so these don't add up to what the client takes up. None where not known.
    #[serde(default)]
    pub size: Option<u64>,
}

impl Version {
    fn new<'a>(
        id: String,
        kind: VersionKind,
        computer: String,
        time: i64,
        keys: impl Iterator<Item = &'a String>,
        size: Option<u64>,
    ) -> Version {
        let keys: Vec<&String> = keys.collect();
        Version {
            id,
            kind,
            computer,
            time,
            parts: keys.iter().map(|k| piece_name(k)).collect(),
            settings: keys.iter().any(|k| k.as_str() == SETTINGS),
            addons: keys.iter().filter(|k| pieces::addon_name(k).is_some()).count(),
            size,
        }
    }
}

/// A client's History as the window and the command line show it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct History {
    /// The latest first, then newest first.
    pub versions: Vec<Version>,
    /// How far back earlier uploads are kept, in days: `KEEP_WEEK` or `KEEP_MONTH`, or `KEEP_OFF`.
    pub keep_days: u32,
    /// What the client takes up in the storage in all (bytes), each piece once however many versions use it; None
    /// where not known.
    #[serde(default)]
    pub total: Option<u64>,
}

/// How far back History goes, in days: a week unless a month is chosen, the most it keeps.
pub const KEEP_WEEK: u32 = 7;
pub const KEEP_MONTH: u32 = 30;
/// History turned off: no earlier versions are kept, only the latest and the backup. Versions before 0.6.9 read it
/// as a week (they keep more, never less).
pub const KEEP_OFF: u32 = 0;

/// How far back a client's History goes, as chosen in its History box. It's kept in the storage
/// (`<flavour>/history.json`) so every computer's cleanup goes by the same choice.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct HistoryLength {
    pub keep_days: u32,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum VersionKind {
    /// The current sync: what every computer has or is getting.
    Latest,
    /// A sync a newer upload replaced.
    EarlierUpload,
    /// A session that didn't become the latest: cut off by a newer login, or overtaken before it arrived.
    SpareCopy,
    /// The backup made on request.
    Backup,
    /// This computer's own files as they were just before a download replaced them.
    BeforeDownload,
}

/// The prefix of a kept earlier upload's name among the spare copies; "." never appears in `file_part`.
const EARLIER_PREFIX: &str = "upload.";
/// The prefix of a computer's announcement among the spare copies' records (`Engine::announce`): no version, so
/// History never shows one.
const INTENT_PREFIX: &str = "intent.";

/// The shared state of one flavour: who claimed it last, and the current sync.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Head {
    pub claim: Option<Claim>,
    pub sync: Option<SyncState>,
}

/// Which copy of a piece a download read (a file's identity, a Drive file's id and checksum, a OneDrive or Dropbox
/// version), so one found damaged is removed only while it's still that copy: never a good one put in its place
/// since. `None` when the storage couldn't tell; such a copy is left alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PieceCopy(pub Option<String>);

/// Where heads and pieces live: Google Drive in the app, a folder in tests.
pub trait Remote {
    fn head(&self, flavour: &str) -> Result<Head>;
    fn put_head(&self, flavour: &str, head: &Head) -> Result<()>;
    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>>;
    /// Each piece's size in bytes, by hash, as the storage keeps it (compressed), for showing what a sync takes up.
    fn piece_sizes(&self, flavour: &str) -> Result<BTreeMap<String, u64>>;
    /// `bytes(done, total)` is called as the transfer goes. Says which copy it read, for `delete_damaged_piece`.
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<PieceCopy>;
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()>;
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()>;
    /// Removes the copy of a piece `get_piece` read and found damaged, but only while it's still that copy: one put
    /// there since (another computer's repair) stays. Whether it was removed.
    fn delete_damaged_piece(&self, flavour: &str, hash: &str, copy: &PieceCopy) -> Result<bool>;
    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()>;
    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>>;
    /// The same for the cleanup: a storage that caps how many it reads (`storage::HISTORY_LIMITS`) reads more here
    /// (`storage::CLEANUP_LIMITS`), so a History grown too large can still be trimmed.
    fn list_superseded_for_cleanup(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        self.list_superseded(flavour)
    }
    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()>;
    /// Clears what writes cut short left in the storage, as best it can; run with the cleanup. Most storages leave
    /// nothing behind.
    fn tidy(&self, _flavour: &str) {}
    /// The client's backup, made on request and loaded on request; it never syncs by itself.
    fn get_backup(&self, flavour: &str) -> Result<Option<SyncState>>;
    fn put_backup(&self, flavour: &str, backup: &SyncState) -> Result<()>;
    /// Deletes the backup's record (its pieces go in the next cleanup); fine when there's none.
    fn delete_backup(&self, flavour: &str) -> Result<()>;
    /// How far back the client's History goes, as chosen on any computer; None until someone chooses.
    fn get_history_length(&self, flavour: &str) -> Result<Option<HistoryLength>>;
    fn put_history_length(&self, flavour: &str, length: &HistoryLength) -> Result<()>;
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
    fn piece_sizes(&self, flavour: &str) -> Result<BTreeMap<String, u64>> {
        (**self).piece_sizes(flavour)
    }
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<PieceCopy> {
        (**self).get_piece(flavour, hash, dest, bytes)
    }
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        (**self).put_piece(flavour, hash, src, bytes)
    }
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        (**self).delete_piece(flavour, hash)
    }
    fn delete_damaged_piece(&self, flavour: &str, hash: &str, copy: &PieceCopy) -> Result<bool> {
        (**self).delete_damaged_piece(flavour, hash, copy)
    }
    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        (**self).put_superseded(flavour, name, sync)
    }
    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        (**self).list_superseded(flavour)
    }
    fn list_superseded_for_cleanup(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        (**self).list_superseded_for_cleanup(flavour)
    }
    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()> {
        (**self).delete_superseded(flavour, name)
    }
    fn tidy(&self, flavour: &str) {
        (**self).tidy(flavour)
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
    fn get_history_length(&self, flavour: &str) -> Result<Option<HistoryLength>> {
        (**self).get_history_length(flavour)
    }
    fn put_history_length(&self, flavour: &str, length: &HistoryLength) -> Result<()> {
        (**self).put_history_length(flavour, length)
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
    /// Off: this machine only downloads. It never uploads its own changes or marks itself as playing; the next
    /// download replaces them (keeping copies of the files it replaces).
    #[serde(default = "on")]
    pub upload: bool,
    /// Off: this machine only uploads. It never downloads the others' changes; its uploads replace them (they're
    /// kept as spare copies). One of `upload` and `download` stays on.
    #[serde(default = "on")]
    pub download: bool,
}

fn on() -> bool {
    true
}

impl Default for Options {
    fn default() -> Self {
        Options { settings: true, addons: true, excluded_addons: Vec::new(), upload: true, download: true }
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
    /// This computer's last upload while it's still the latest, to notice it being overwritten.
    #[serde(default)]
    pub last_upload: Option<SyncState>,
}

impl Marker {
    fn note_deletions(&mut self, local: &BTreeMap<String, String>, syncs: impl Fn(&str) -> bool) {
        for key in self.synced.keys() {
            if syncs(key) && !local.contains_key(key) {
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
    /// The newest sync, from this computer (by its id: two can bear one name).
    Download { from: Machine },
    /// An upload whose settings are much smaller than the last upload's (see the settings guard): it goes
    /// ahead only when the user says so, whatever the "ask before uploading" setting.
    UploadSmaller { files: usize, previous: usize },
}

/// Whether an upload or download may go ahead, asked with what it would change (the pieces' names): the same action
/// and changes an `Outcome::Pending` puts to the user when it may not.
type Allow<'a> = &'a dyn Fn(&Action, &[String]) -> bool;

#[derive(Debug, PartialEq)]
pub enum Outcome {
    UpToDate,
    Claimed { warnings: Vec<String> },
    Uploaded { pieces: usize },
    Superseded { by: String },
    Pulled { from: String, pieces: usize },
    Waiting { reason: String },
    /// The action wasn't allowed yet; nothing changed. `changes`: what it would change, as people read it.
    Pending { action: Action, changes: Vec<String> },
    /// This machine only downloads (`Options::upload` off) and has nothing to download: WoW started here
    /// (`playing`; nothing was claimed), or changes made here stay here.
    DownloadOnly { playing: bool },
    /// This machine only uploads (`Options::download` off): newer changes `from` another computer aren't taken.
    UploadOnly { from: String },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Checking,
    Uploading,
    Downloading,
}

/// How far a long step has got: piece `piece` of `pieces`, and bytes within that piece.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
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

/// A spare copy's name: the computer's name (`file_part`), 8 hex digits of a hash of its id, so two computers whose
/// names read the same there still write apart, and the time (its session's start, or now).
fn copy_name(machine: &Machine, time: i64) -> String {
    let id = hex::encode(Sha256::digest(machine.id.as_bytes()));
    format!("{}-{}-{time}", file_part(&machine.name), &id[..8])
}

/// A new announcement's name: 16 hex digits of a hash of the computer's id, and the time in nanoseconds. Each its
/// own, so a cleanup letting an old one go (by name) never takes a newer one with it.
fn intent_name(machine: &Machine) -> String {
    let id = hex::encode(Sha256::digest(machine.id.as_bytes()));
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{INTENT_PREFIX}{}.{nanos}", &id[..16])
}

/// The spare copies and earlier uploads among the records the storage keeps there, leaving out announcements.
fn versions_only(records: Vec<(String, SyncState)>) -> Vec<(String, SyncState)> {
    records.into_iter().filter(|(name, _)| !name.starts_with(INTENT_PREFIX)).collect()
}

/// A machine name made safe for a file name on every storage ("Andy's PC: 2" becomes "Andy_s_PC__2"), and short:
/// at most 40 characters of it, as a file name's length is limited and the name can be another computer's.
fn file_part(name: &str) -> String {
    let safe: String = name.chars().take(40).map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    if safe.trim_matches('_').is_empty() { "computer".into() } else { safe }
}

/// This computer's last upload, if another computer overwrote it with a head written from a read made just
/// before it: the head holds exactly the sync that upload replaced, plus that computer's claim.
fn overwritten(head: &Head, marker: &Marker) -> Option<SyncState> {
    let mine = marker.last_upload.as_ref()?;
    let claim = head.claim.as_ref()?;
    let back = match (&head.sync, &mine.parent) {
        (Some(current), Some(parent)) => &current.id() == parent,
        (None, None) => true,
        _ => false,
    };
    (back && claim.machine.id != mine.machine.id).then(|| mine.clone())
}

/// The piece key a snapshot file holds ("settings.zip", "addon_WeakAuras.zip" for "addon:WeakAuras").
fn snapshot_key(file: &str) -> Option<String> {
    let stem = file.strip_suffix(".zip")?;
    Some(match stem.strip_prefix("addon_") {
        Some(name) => pieces::addon_key(name),
        None => stem.to_string(),
    })
}

/// What a sync takes up in the storage: its pieces' sizes (from `Remote::piece_sizes`) added up. None if one of
/// them isn't listed.
fn stored_size(sync: &SyncState, sizes: &BTreeMap<String, u64>) -> Option<u64> {
    sync.pieces.values().map(|hash| sizes.get(hash).copied()).sum()
}

/// A piece key as people read it: "settings" or the addon folder's name.
fn piece_name(key: &str) -> String {
    pieces::addon_name(key).unwrap_or(key).to_string()
}

/// Before-download snapshots this computer keeps of a client, at most (`prune_backups`).
const BACKUPS_KEPT: usize = 10;
/// Spare copies kept, and earlier uploads kept whatever their age, each.
const SUPERSEDED_KEPT: usize = 5;
/// Spare copies and earlier uploads dated further ahead than a clock could be off (`CLOCK_AHEAD`) that History
/// keeps, together: a computer whose clock is set wrong keeps its last few, but no number of them takes a real
/// one's place (they'd sort first, and each future day would be a slot of its own).
pub const AHEAD_KEPT: usize = 2;
/// The most spare copies and earlier uploads History ever keeps, whatever their times say. The rules above keep
/// fewer (5 earlier uploads and a day's or week's newest, 5 spare copies, 2 from ahead).
pub const HISTORY_MAX: usize = 40;
const DAY: i64 = 86_400;

/// Where an earlier upload made at `made` falls as History thins out older uploads: its day (UTC) within the last
/// week, its week (UTC) after that, nothing past `keep_days`. The newest upload in each keeps its place. Days and
/// weeks are fixed, not counted back from now, so a kept upload stays kept until it's too old, and every computer
/// picks the same ones.
fn spread_slot(made: i64, now: i64, keep_days: u32) -> Option<(u8, i64)> {
    // The time is the storage's word, so any value is taken (no overflow).
    let age = now.saturating_sub(made).max(0);
    if age < 7 * DAY {
        Some((0, made.div_euclid(DAY)))
    } else if age < i64::from(keep_days) * DAY {
        Some((1, made.div_euclid(7 * DAY)))
    } else {
        None
    }
}

/// Which spare copies and earlier uploads History keeps, given newest first: `kept[i]` for `superseded[i]`. The
/// newest few of each kind; then the newest earlier upload of each day for a week and of each week after that,
/// within `keep_days`; of those dated further ahead than a clock could be off, `AHEAD_KEPT`, taking no real one's
/// place; and never more than `most` in all.
fn keep_superseded(superseded: &[(String, SyncState)], now: i64, keep_days: u32, most: usize) -> Vec<bool> {
    let (mut spares, mut earlier, mut ahead, mut kept_in_all) = (0, 0, 0, 0);
    // The days and weeks that already have their newest earlier upload kept.
    let mut slots = BTreeSet::new();
    superseded
        .iter()
        .map(|(name, sync)| {
            let kept = if sync.created_at > now.saturating_add(CLOCK_AHEAD) {
                ahead += 1;
                ahead <= AHEAD_KEPT
            } else if name.starts_with(EARLIER_PREFIX) {
                // The newest few, then the newest of each day for a week and of each week after that (marking the
                // newest few's days too, so a day they cover keeps no more).
                earlier += 1;
                let newest_in_slot = spread_slot(sync.created_at, now, keep_days).is_some_and(|slot| slots.insert(slot));
                earlier <= SUPERSEDED_KEPT || newest_in_slot
            } else {
                spares += 1;
                spares <= SUPERSEDED_KEPT
            } && kept_in_all < most;
            kept_in_all += usize::from(kept);
            kept
        })
        .collect()
}

/// A temporary file (`Engine::scratch`), deleted once dropped: a piece can be large, and one a sync is done with,
/// or gave up on, takes no more room.
struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Deletes the temporary files under `data_dir`: those of a sync cut short (the app quitting mid-download), and those
/// earlier versions left after every transfer. Only while nothing syncs.
pub fn clear_scratch(data_dir: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(data_dir.join("tmp")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl<R: Remote> Engine<R> {
    /// Whether this computer syncs a piece: as its options choose, and not an addon folder that is or holds a link
    /// (`pieces::linked`), which is left alone as if unticked.
    fn syncs(&self, key: &str) -> bool {
        self.options.syncs(key) && !pieces::linked(&self.flavour_dir, key)
    }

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
        crate::newfile::replace(&self.data_file("marker.json"), &serde_json::to_vec_pretty(marker)?)
    }

    fn report(&self, step: Step, piece: usize, pieces: usize, key: &str, bytes: u64, total: u64) {
        if let Some(progress) = &self.progress {
            progress(&Progress { step, piece, pieces, name: piece_name(key), bytes, total });
        }
    }

    /// A temporary file of this client's (its own folder: clients sync at the same time).
    fn scratch(&self, name: &str) -> Result<Scratch> {
        let dir = self.data_dir.join("tmp").join(&self.flavour);
        fs::create_dir_all(&dir)?;
        Ok(Scratch(dir.join(name)))
    }

    /// The pieces this machine syncs, as they are on disk now.
    pub fn local(&self) -> Result<BTreeMap<String, String>> {
        // Read as a whole, with the folders held: another client sharing them (through links) waits to swap an addon
        // there, so this never catches one moved aside and takes it for deleted.
        let held = pieces::hold_for_reading(&self.flavour_dir)?;
        pieces::recover_interrupted(&self.flavour_dir, &held)?;
        let cache_path = self.data_file("hashes.json");
        let mut cache = HashCache::load(&cache_path);
        let keys = self.synced_keys()?;
        let mut out = BTreeMap::new();
        for (i, key) in keys.iter().enumerate() {
            cancel::check()?;
            self.report(Step::Checking, i + 1, keys.len(), key, 0, 0);
            if let Some(hash) = cache.piece_hash(&self.flavour_dir, key)? {
                out.insert(key.clone(), hash);
            }
        }
        cache.save(&cache_path)?;
        Ok(out)
    }

    /// `local` for a sync, which reads the files only while WoW is closed: looked at just before, as a call to the
    /// storage since the last look may have taken a while. None when it runs. (A scan that has begun finishes, as
    /// does an upload's packing: they read the files as the game last saved them, which it writes again only when it
    /// logs out. A backup reads them so whether WoW runs or not.)
    fn local_closed(&self) -> Result<Option<BTreeMap<String, String>>> {
        if game::wow_running_now(&self.flavour_dir) {
            return Ok(None);
        }
        self.local().map(Some)
    }

    /// How many files the settings piece holds now, counted with the folders held: another client sharing them (through
    /// links) may be putting downloaded settings there.
    fn settings_count(&self) -> Result<usize> {
        let _held = pieces::hold_for_reading(&self.flavour_dir)?;
        Ok(pieces::files(&self.flavour_dir, SETTINGS)?.len())
    }

    /// The pieces this computer syncs: the settings and each ticked addon.
    fn synced_keys(&self) -> Result<Vec<String>> {
        let mut keys = vec![SETTINGS.to_string()];
        keys.extend(game::addon_folders(&self.flavour_dir)?.iter().map(|n| pieces::addon_key(n)));
        Ok(keys.into_iter().filter(|k| self.syncs(k)).collect())
    }

    /// The sync this machine would upload: its own pieces, minus ones deleted here since the last sync, plus
    /// the head's pieces for everything it doesn't sync or never had. Never minus the settings: settings deletions
    /// don't spread (a download lays them over a computer's own), so settings gone from here (WTF moved away to reset
    /// the UI, say) leave the storage's as they are, and the ones WoW writes next meet the settings guard.
    fn merged(&self, local: &BTreeMap<String, String>, marker: &Marker, head: &Head) -> BTreeMap<String, String> {
        let mut out = local.clone();
        if let Some(sync) = &head.sync {
            for (key, hash) in &sync.pieces {
                let deleted = key != SETTINGS && self.syncs(key) && marker.deleted.contains(key);
                if !out.contains_key(key) && !deleted {
                    out.insert(key.clone(), hash.clone());
                }
            }
        }
        out
    }

    /// Uploads the pieces Drive doesn't have yet; returns how many. Announces them all first (`announce`).
    fn upload_pieces(&self, wanted: &BTreeMap<String, String>, local: &BTreeMap<String, String>) -> Result<usize> {
        self.announce(wanted)?;
        let have = self.remote.list_pieces(&self.flavour)?;
        let todo: Vec<(&String, &String)> =
            wanted.iter().filter(|(key, hash)| !have.contains(*hash) && local.get(*key) == Some(*hash)).collect();
        for (i, (key, hash)) in todo.iter().enumerate() {
            cancel::check()?;
            self.report(Step::Uploading, i + 1, todo.len(), key, 0, 0);
            let file = self.scratch("piece.zip")?;
            // What goes out is what was packed: a file that changed since the scan (an addon updating meanwhile)
            // stops the upload before anything is published, and the next scan reads that piece afresh.
            if pieces::build(&self.flavour_dir, key, &file)? != **hash {
                HashCache::forget(&self.data_file("hashes.json"), key)?;
                let why = format!("{} changed while being uploaded. Retrying", piece_name(key));
                bail!(StorageError::new(ErrorKind::Busy, why));
            }
            let bytes = |done, total| self.report(Step::Uploading, i + 1, todo.len(), key, done, total);
            self.remote.put_piece(&self.flavour, hash, &file, &bytes)?;
        }
        Ok(todo.len())
    }

    /// Says, before looking for the pieces the storage already has, that this computer is about to use these: one it
    /// finds there and so doesn't upload must outlive every other computer's cleanup until the record using it is
    /// written, whatever that computer's record of unused pieces says. A record of its own among the spare copies'
    /// (`intent_name`); the cleanup keeps its pieces for the grace period, then lets it go, so one left by an upload
    /// cut short does no harm. It protects from every cleanup that reads it; one that read before it was written is
    /// what `complete` is for.
    fn announce(&self, pieces: &BTreeMap<String, String>) -> Result<()> {
        let now = now();
        let intent = SyncState {
            machine: self.me.clone(),
            session_start: now,
            created_at: now,
            pieces: pieces.clone(),
            hash: pieces::sync_hash(pieces),
            settings_files: None,
            parent: None,
        };
        self.remote.put_superseded(&self.flavour, &intent_name(&self.me), &intent)
    }

    /// Puts back the pieces of a record just written (`pieces`) the storage doesn't have, from this computer, where
    /// they're the same: a cleanup elsewhere that read before this computer's announcement may have let one go that
    /// was then found there and not uploaded.
    fn complete(&self, pieces: &BTreeMap<String, String>, local: &BTreeMap<String, String>) -> Result<usize> {
        let have = self.remote.list_pieces(&self.flavour)?;
        let lost: BTreeMap<String, String> = pieces
            .iter()
            .filter(|(key, hash)| !have.contains(*hash) && local.get(*key) == Some(*hash))
            .map(|(key, hash)| (key.clone(), hash.clone()))
            .collect();
        if lost.is_empty() {
            return Ok(0);
        }
        self.upload_pieces(&lost, local)
    }

    /// Puts back the latest sync's pieces the storage lost (a file removed by hand, or one found damaged and
    /// removed by a download, `fetch`) from this computer, where they're the same. Only a computer that uploads
    /// does; it's run when it's up to date.
    fn heal(&self, latest: &SyncState, local: &BTreeMap<String, String>) -> Result<usize> {
        if !self.options.upload {
            return Ok(0);
        }
        self.complete(&latest.pieces, local)
    }

    /// Downloads a piece into `file` and checks it against its name. One the storage holds damaged (not what its
    /// name says) can never be used, so it's removed there, for a computer that has the real one to put it back
    /// (`heal`): only the copy read, though, never one put back meanwhile. This download fails either way, saying
    /// whether the damaged copy went.
    fn fetch(&self, key: &str, hash: &str, file: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        cancel::check()?;
        let copy = self.remote.get_piece(&self.flavour, hash, file, bytes)?;
        let checked = pieces::verify(file, key, hash);
        if !checked.as_ref().is_err_and(|e| kind_of(e) == ErrorKind::Damaged) {
            return checked;
        }
        match self.remote.delete_damaged_piece(&self.flavour, hash, &copy) {
            Ok(true) => checked,
            // Rare (a storage that gave no version for the copy): nothing removed, and nothing to wait for.
            Ok(false) if copy.0.is_none() => checked.context(format!(
                "storage cannot tell this copy of {} from another. Skipping: remove {}/pieces/{hash}.zip by hand",
                piece_name(key),
                self.flavour
            )),
            Ok(false) => bail!(StorageError::new(
                ErrorKind::Busy,
                format!("{} was damaged, and another copy has arrived since. Retrying", piece_name(key))
            )),
            Err(e) => Err(e.context(format!("{} is damaged. Could not be removed from storage", piece_name(key)))),
        }
    }

    fn sync_state(&self, session_start: i64, pieces: BTreeMap<String, String>, head: &Head) -> Result<SyncState> {
        // The settings piece's file count: counted here when it's this computer's, else carried over.
        let settings_files = match pieces.get(SETTINGS) {
            Some(hash) if head.sync.as_ref().and_then(|s| s.pieces.get(SETTINGS)) == Some(hash) => {
                head.sync.as_ref().and_then(|s| s.settings_files)
            }
            Some(_) => Some(self.settings_count()?),
            None => None,
        };
        Ok(SyncState {
            machine: self.me.clone(),
            session_start,
            created_at: now(),
            hash: pieces::sync_hash(&pieces),
            pieces,
            settings_files,
            parent: head.sync.as_ref().map(SyncState::id),
        })
    }

    /// The pieces a pull of `remote` would put onto this computer.
    /// Refuses, before anything is downloaded, a piece the storage lists as larger than any real one (damaged or
    /// hostile), so it can't fill the disk on its way down. A listing that fails stops nothing: the downloads
    /// would show the same trouble.
    fn check_sizes(&self, todo: &[(&String, &String)]) -> Result<()> {
        if todo.is_empty() {
            return Ok(());
        }
        let Ok(sizes) = self.remote.piece_sizes(&self.flavour) else { return Ok(()) };
        if let Some((key, _)) = todo.iter().find(|(_, hash)| sizes.get(*hash).is_some_and(|&size| size > storage::MAX_PIECE_BYTES)) {
            bail!(StorageError::new(ErrorKind::Damaged, format!("piece {} is too large; not downloaded", piece_name(key))));
        }
        Ok(())
    }

    fn pull_todo<'a>(&self, remote: &'a SyncState, local: &BTreeMap<String, String>, marker: &Marker) -> Vec<(&'a String, &'a String)> {
        remote
            .pieces
            .iter()
            .filter(|(key, hash)| local.get(*key) != Some(*hash) && self.syncs(key))
            .filter(|(key, _)| local.contains_key(*key) || !marker.deleted.contains(*key))
            .collect()
    }

    /// What an upload of this computer's files would change in the latest sync, as people read it.
    fn upload_changes(&self, local: &BTreeMap<String, String>, marker: &Marker, head: &Head) -> Vec<String> {
        let theirs = head.sync.as_ref().map(|s| &s.pieces);
        self.merged(local, marker, head)
            .iter()
            .filter(|(k, h)| theirs.and_then(|p| p.get(*k)) != Some(*h))
            .map(|(k, _)| piece_name(k))
            .collect()
    }

    /// The settings guard's question, if uploading this computer's settings would replace the head's with far
    /// fewer files.
    fn shrinking(&self, local: &BTreeMap<String, String>, head: &Head) -> Result<Option<Action>> {
        let Some(sync) = &head.sync else { return Ok(None) };
        let (Some(mine), Some(previous)) = (local.get(SETTINGS), sync.settings_files) else { return Ok(None) };
        if !self.syncs(SETTINGS) || sync.pieces.get(SETTINGS) == Some(mine) || previous < SHRINK_GUARD_MIN {
            return Ok(None);
        }
        let files = self.settings_count()?;
        Ok((files * 2 < previous).then_some(Action::UploadSmaller { files, previous }))
    }

    /// WoW started here: this machine becomes the authority. One that only downloads claims nothing: its session
    /// is never uploaded, so no other computer waits on it.
    pub fn launch(&self) -> Result<Outcome> {
        if !self.options.upload {
            return Ok(Outcome::DownloadOnly { playing: true });
        }
        let mut head = self.remote.head(&self.flavour)?;
        let mut marker = self.marker()?;
        let mut warnings = Vec::new();
        if let Some(sync) = &head.sync {
            if marker.remote_hash.as_deref() != Some(sync.hash.as_str()) && sync.machine.id != self.me.id {
                warnings.push(format!(
                    "{}'s newer settings are not downloaded. When you quit, they will be replaced and a copy of them kept.",
                    sync.machine.name
                ));
            }
        }
        if let Some(c) = &head.claim {
            if !c.released && c.machine.id != self.me.id {
                warnings.push(format!("{}'s session was not uploaded. A copy of it will be kept.", c.machine.name));
            }
        }
        let start = now();
        head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: false });
        self.remote.put_head(&self.flavour, &head)?;
        marker.session_start = Some(start);
        self.save_marker(&marker)?;
        Ok(Outcome::Claimed { warnings })
    }

    /// WoW is still running here, and uploads may have been turned off or on since it started: the session
    /// follows. One that won't be uploaded now lets its claim go, so no other computer waits for it; one that will
    /// claims the session, as at launch. `None` when nothing changes.
    pub fn while_playing(&self) -> Result<Option<Outcome>> {
        let mut marker = self.marker()?;
        match (self.options.upload, marker.session_start.is_some()) {
            (true, false) => self.launch().map(Some),
            (false, true) => {
                self.drop_session(&mut marker)?;
                Ok(Some(Outcome::DownloadOnly { playing: true }))
            }
            _ => Ok(None),
        }
    }

    /// WoW exited here: upload the session, as the head if this machine still holds the claim.
    pub fn exit(&self) -> Result<Outcome> {
        if game::wow_running_now(&self.flavour_dir) {
            bail!("WoW is still running");
        }
        self.exit_with(&|_, _| true, self.local()?)
    }

    /// `exit`, sending the files as scanned (`local`, the scan `allow` was asked about): asks `allow` again with what
    /// they change against the head read now (another computer may have uploaded since), and before the settings guard
    /// lets a much smaller upload replace the head.
    fn exit_with(&self, allow: Allow<'_>, local: BTreeMap<String, String>) -> Result<Outcome> {
        if game::wow_running_now(&self.flavour_dir) {
            bail!("WoW is still running");
        }
        let mut marker = self.marker()?;
        let Some(start) = marker.session_start else { bail!("no session to upload") };
        let mut head = self.remote.head(&self.flavour)?;
        // Another computer started WoW since this session began: the session only goes up as a spare copy, replacing
        // nothing, so nothing is asked.
        let holder = head.claim.clone().filter(|c| !(c.machine.id == self.me.id && c.session_start == start));
        if holder.is_none() {
            // The settings guard first, so a look that says yes to nothing (`preview`) tells of it.
            let settings = vec![piece_name(SETTINGS)];
            if let Some(action) = self.shrinking(&local, &head)?.filter(|a| !allow(a, &settings)) {
                return Ok(Outcome::Pending { action, changes: settings });
            }
            let changes = self.upload_changes(&local, &marker, &head);
            if !allow(&Action::Upload, &changes) {
                return Ok(Outcome::Pending { action: Action::Upload, changes });
            }
        }
        marker.note_deletions(&local, |key| self.syncs(key));
        let mut wanted = self.merged(&local, &marker, &head);
        // Another computer's upload that never reached this one (WoW started here before it arrived): this
        // session replaces it, but what it changed that this session didn't touch is kept (an addon updated
        // there stays updated, and comes down here next), and all of it is kept as a spare copy.
        let stale = head
            .sync
            .clone()
            .filter(|s| s.machine.id != self.me.id && marker.remote_hash.as_deref() != Some(s.hash.as_str()));
        let mut taken = 0;
        // (A computer that only uploads takes nothing: the latest is its files as they are.)
        if let (None, Some(theirs), true) = (&holder, &stale, self.options.download) {
            for (key, hash) in &theirs.pieces {
                let untouched = marker.synced.get(key).is_some() && marker.synced.get(key) == local.get(key);
                if untouched && wanted.get(key).is_some_and(|mine| mine != hash) {
                    wanted.insert(key.clone(), hash.clone());
                    taken += 1;
                }
            }
        }
        let sent = self.upload_pieces(&wanted, &local)?;
        let sync = self.sync_state(start, wanted, &head)?;
        let written = (sync.pieces.clone(), local.clone());

        let outcome = if let Some(other) = holder {
            let by = other.machine.name.clone();
            self.remote.put_superseded(&self.flavour, &copy_name(&self.me, start), &sync)?;
            // Count the local files as synced so the winner's upload is pulled over them.
            marker.synced = local;
            Outcome::Superseded { by }
        } else {
            // The sync this one replaces is kept: as a spare copy when it never reached this computer, else
            // as an earlier upload, so either can be gone back to.
            if let Some(theirs) = &stale {
                self.remote.put_superseded(&self.flavour, &copy_name(&theirs.machine, theirs.session_start), theirs)?;
            } else if let Some(previous) = head.sync.as_ref().filter(|s| s.hash != sync.hash) {
                let name = format!("{EARLIER_PREFIX}{}-{}-{}", file_part(&previous.machine.name), previous.created_at, previous.hash.get(..8).unwrap_or(&previous.hash));
                self.remote.put_superseded(&self.flavour, &name, previous)?;
            }
            head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: true });
            marker.remote_hash = Some(sync.hash.clone());
            marker.last_upload = Some(sync.clone());
            head.sync = Some(sync);
            self.remote.put_head(&self.flavour, &head)?;
            marker.synced = local;
            Outcome::Uploaded { pieces: sent }
        };
        marker.session_start = None;
        self.save_marker(&marker)?;
        // Every piece of what was just written is there (`complete`); where this can't put one back now, a later
        // pass's `heal` does.
        let _ = self.complete(&written.0, &written.1);
        // The other computer's pieces kept above come down now (WoW is closed), before the cleanup: one that stops at
        // its limits mustn't keep them from this computer, whose next upload would put the old ones back. Against the
        // files as scanned for the upload, not a new scan.
        if taken > 0 {
            let head = self.remote.head(&self.flavour)?;
            self.pull(&head, &written.1, &self.marker()?)?;
        }
        self.collect_garbage()?;
        Ok(outcome)
    }

    /// Run while WoW is closed: finish an interrupted upload, pull another machine's newer settings, or
    /// upload a session the app didn't see start.
    pub fn idle(&self) -> Result<Outcome> {
        self.idle_with(|_, _| true)
    }

    /// Like `idle`, but every upload or download first asks `allow`, with what it would change (the pieces' names);
    /// when it says no, nothing changes and the outcome is `Pending` with that action and those changes.
    pub fn idle_with(&self, allow: impl Fn(&Action, &[String]) -> bool) -> Result<Outcome> {
        self.check(&allow, true)
    }

    /// What `idle` would do, changing nothing: an upload or download comes back `Pending` with what it would
    /// change.
    pub fn preview(&self) -> Result<Outcome> {
        self.check(&|_, _| false, false)
    }

    /// `idle_with`; `repair` lets it put back an overwritten upload (`preview` doesn't).
    fn check(&self, allow: Allow<'_>, repair: bool) -> Result<Outcome> {
        if game::wow_running_now(&self.flavour_dir) {
            return Ok(Outcome::Waiting { reason: "WoW is running".into() });
        }
        if !self.options.upload && !self.options.download {
            return Ok(Outcome::Waiting { reason: "this computer neither uploads nor downloads".into() });
        }
        let pending = |action: Action, changes: Vec<String>| Ok(Outcome::Pending { action, changes });
        let mut marker = self.marker()?;
        if marker.session_start.is_some() {
            if !self.options.upload {
                // Turned to download only before this session was uploaded: it stays on this computer.
                if repair {
                    self.drop_session(&mut marker)?;
                }
            } else {
                return self.exit_with(allow, self.local()?);
            }
        }
        let mut head = self.remote.head(&self.flavour)?;
        if repair {
            self.restore_overwritten(&mut head, &mut marker)?;
        }
        let Some(local) = self.local_closed()? else {
            return Ok(Outcome::Waiting { reason: "WoW is running".into() });
        };
        marker.note_deletions(&local, |key| self.syncs(key));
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
            if !self.options.upload {
                return Ok(Outcome::Waiting { reason: "nothing uploaded yet. This computer only downloads".into() });
            }
            return self.upload_unseen_session(allow, local);
        };
        let remote_changed = marker.remote_hash.as_deref() != Some(remote.hash.as_str());
        let download = Action::Download { from: remote.machine.clone() };
        let to_download: Vec<String> =
            if remote_changed { self.pull_todo(remote, &local, &marker).iter().map(|(k, _)| piece_name(k)).collect() } else { Vec::new() };
        match (local_changed, remote_changed) {
            // Up to date: the storage still holds what the latest sync needs, or gets it back from here.
            (false, false) => {
                self.heal(remote, &local)?;
                Ok(Outcome::UpToDate)
            }
            // This computer only downloads: its own changes stay here until a download replaces them.
            (true, false) if !self.options.upload => Ok(Outcome::DownloadOnly { playing: false }),
            (true, false) => match open_elsewhere {
                Some(c) => waiting(c),
                None => self.upload_unseen_session(allow, local),
            },
            // This computer only uploads: newer changes from elsewhere aren't taken, and its own replace them
            // (the session's upload keeps theirs as a spare copy).
            (false, true) if !self.options.download => Ok(Outcome::UploadOnly { from: remote.machine.name.clone() }),
            (true, true) if !self.options.download => match open_elsewhere {
                Some(c) => waiting(c),
                None => self.upload_unseen_session(allow, local),
            },
            (_, true) if !allow(&download, &to_download) => pending(download, to_download),
            // A local session the app missed collides with a claimed one elsewhere: the claimed session
            // wins; the local pieces go up as a superseded copy and into the backup before the pull. A
            // machine that has nothing yet (a fresh install) just pulls, and so does one that only downloads
            // (the pull keeps copies of the files it replaces, on this computer).
            (true, true) if self.options.upload => {
                if !local.is_empty() {
                    let wanted = self.merged(&local, &marker, &head);
                    self.upload_pieces(&wanted, &local)?;
                    let sync = self.sync_state(now(), wanted, &head)?;
                    self.remote.put_superseded(&self.flavour, &copy_name(&self.me, now()), &sync)?;
                }
                self.pull(&head, &local, &marker)
            }
            (_, true) => self.pull(&head, &local, &marker),
        }
    }

    /// Forgets a session this computer won't upload (it only downloads now) and lets go of its claim, so no other
    /// computer waits on it.
    fn drop_session(&self, marker: &mut Marker) -> Result<()> {
        let mut head = self.remote.head(&self.flavour)?;
        if let Some(claim) = head.claim.as_mut().filter(|c| c.machine.id == self.me.id && !c.released) {
            claim.released = true;
            self.remote.put_head(&self.flavour, &head)?;
        }
        marker.session_start = None;
        self.save_marker(marker)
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
        // A computer that only uploads has nothing to take from another computer's sync.
        let newer = self.options.download && head.sync.as_ref().map(|s| s.hash.as_str()) != marker.remote_hash.as_deref();
        Ok(marker.session_start.is_some() || newer || overwritten(head, &marker).is_some())
    }

    /// Puts this computer's last upload back when another computer overwrote it with a head written from a read
    /// made just before that upload (WoW starting there at the same moment): the other computer's claim stays,
    /// so its session keeps this one as a spare copy instead of silently dropping it. Forgets the last upload
    /// once the latest has moved on.
    fn restore_overwritten(&self, head: &mut Head, marker: &mut Marker) -> Result<()> {
        if let Some(mine) = overwritten(head, marker) {
            head.sync = Some(mine);
            self.remote.put_head(&self.flavour, head)?;
        } else if marker.last_upload.as_ref().is_some_and(|m| head.sync.as_ref().map(SyncState::id) != Some(m.id())) {
            marker.last_upload = None;
            self.save_marker(marker)?;
        }
        Ok(())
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

    /// What the latest sync and the backup take up in the storage: their pieces' sizes added up (pieces they share
    /// count in both). None where there's no such sync, or a piece's size isn't known.
    pub fn sizes(&self, head: &Head, backup: Option<&SyncState>) -> Result<(Option<u64>, Option<u64>)> {
        let sizes = self.remote.piece_sizes(&self.flavour)?;
        Ok((head.sync.as_ref().and_then(|s| stored_size(s, &sizes)), backup.and_then(|b| stored_size(b, &sizes))))
    }

    /// Backs up what this computer syncs, replacing the client's earlier backup. Only pieces Drive doesn't
    /// have yet are uploaded; the backup shares the sync's pieces. One that turns out to miss a piece doesn't
    /// replace the earlier backup.
    pub fn backup(&self) -> Result<SyncState> {
        let local = self.local()?;
        if local.is_empty() {
            bail!("Nothing to back up on this computer");
        }
        // The earlier backup's pieces lose the backup's reference when it's replaced: announced, so no cleanup
        // takes them while this one is checked, and it can be put back if this one fails.
        let earlier = self.remote.get_backup(&self.flavour)?;
        if let Some(earlier) = &earlier {
            self.announce(&earlier.pieces)?;
        }
        self.upload_pieces(&local, &local)?;
        // No later pass looks after a backup's pieces as `heal` does the latest's: every one is there before the
        // earlier backup is replaced, and still is after.
        self.complete(&local, &local)?;
        let backup = self.sync_state(now(), local.clone(), &Head::default())?;
        self.remote.put_backup(&self.flavour, &backup)?;
        if let Err(e) = self.complete(&backup.pieces, &local) {
            // Undone (the earlier one put back, or none) only while this one is still the backup: one another
            // computer has made since stays. Read just before, not as one step with the writing: a backup made in
            // between would be lost, a window of one request.
            let undo = || -> Result<()> {
                if self.remote.get_backup(&self.flavour)?.as_ref().map(SyncState::id) == Some(backup.id()) {
                    match &earlier {
                        Some(earlier) => self.remote.put_backup(&self.flavour, earlier)?,
                        None => self.remote.delete_backup(&self.flavour)?,
                    }
                }
                Ok(())
            };
            return Err(match undo() {
                Ok(()) => e.context("Some files were missing, so this backup was not kept. Back up again"),
                Err(failed) => e.context(format!("Some files were missing, and this backup could not be undone ({failed:#}). Back up again")),
            });
        }
        Ok(backup)
    }

    /// Loads the backup onto this computer (the parts it syncs; current files go to the local backups
    /// first), then makes the result the latest sync so the other computers get it too.
    pub fn restore(&self) -> Result<SyncState> {
        let backup = self.remote.get_backup(&self.flavour)?.context("No backup to load")?;
        self.restore_sync(&backup)?;
        Ok(backup)
    }

    /// Every version of this client that can be gone back to: the latest sync first (what every computer has or
    /// is getting), then the rest newest first: earlier uploads, spare copies, the backup, and this computer's
    /// files from before each recent download. With how far back it goes, and what it all takes up.
    pub fn history(&self) -> Result<History> {
        let mut stored = Vec::new();
        if let Some(latest) = self.remote.head(&self.flavour)?.sync {
            stored.push(("latest".to_string(), VersionKind::Latest, latest));
        }
        if let Some(backup) = self.remote.get_backup(&self.flavour)? {
            stored.push(("backup".to_string(), VersionKind::Backup, backup));
        }
        for (name, copy) in versions_only(self.remote.list_superseded(&self.flavour)?) {
            let kind = if name.starts_with(EARLIER_PREFIX) { VersionKind::EarlierUpload } else { VersionKind::SpareCopy };
            stored.push((format!("copy:{name}"), kind, copy));
        }
        // Listed after the versions, so the pieces of any version read above are there (an upload puts its pieces
        // before its record). Sizes are only shown: without them the history still loads.
        let sizes = self.remote.piece_sizes(&self.flavour).ok();
        let total = sizes.as_ref().map(|s| s.values().sum());
        let sizes = sizes.unwrap_or_default();
        let mut out: Vec<Version> = stored
            .into_iter()
            .map(|(id, kind, sync)| {
                let size = stored_size(&sync, &sizes);
                Version::new(id, kind, sync.machine.name, sync.created_at, sync.pieces.keys(), size)
            })
            .collect();
        // Shown only: History still loads when they can't be read.
        for (dir, time) in self.snapshots().unwrap_or_default() {
            let mut files: Vec<(String, Option<u64>)> = fs::read_dir(&dir)?
                .filter_map(|e| e.ok())
                .filter_map(|e| Some((snapshot_key(&e.file_name().to_string_lossy())?, e.metadata().ok().map(|m| m.len()))))
                .collect();
            if files.is_empty() {
                continue;
            }
            files.sort();
            let size = files.iter().map(|(_, len)| *len).sum();
            let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let keys = files.iter().map(|(key, _)| key);
            out.push(Version::new(format!("local:{name}"), VersionKind::BeforeDownload, self.me.name.clone(), time, keys, size));
        }
        // The latest first whatever its time (a download's snapshot is taken after it), then newest first.
        out.sort_by_key(|v| (v.kind != VersionKind::Latest, std::cmp::Reverse(v.time)));
        Ok(History { versions: out, keep_days: self.keep_days()?, total })
    }

    /// How far back this client's History goes, in days: as chosen on any computer (`KEEP_OFF` when turned off), a
    /// week until then.
    pub fn keep_days(&self) -> Result<u32> {
        let chosen = self.remote.get_history_length(&self.flavour)?;
        Ok(chosen.map_or(KEEP_WEEK, |c| match c.keep_days {
            KEEP_OFF => KEEP_OFF,
            days => days.clamp(KEEP_WEEK, KEEP_MONTH),
        }))
    }

    /// Chooses how far back this client's History goes (or turns it off), for every computer. Versions a shorter
    /// choice leaves out go in the next cleanup (the stored ones after an upload, a computer's own from before
    /// downloads after its next upload or download), so until then it can be changed back without losing any.
    pub fn set_keep_days(&self, days: u32) -> Result<()> {
        if ![KEEP_OFF, KEEP_WEEK, KEEP_MONTH].contains(&days) {
            bail!("History goes back {KEEP_WEEK} or {KEEP_MONTH} days, or is off ({KEEP_OFF}), not {days}");
        }
        self.remote.put_history_length(&self.flavour, &HistoryLength { keep_days: days })
    }

    /// Clears this client's History: every earlier upload and spare copy in the storage (every computer's), and this
    /// computer's before-download snapshots. The latest and the backup stay. Pieces only the cleared versions used go
    /// once unused for the grace period. History stays on: later uploads keep versions again. An error if one of the
    /// snapshots can't go now (a file held open), after everything else has gone; clearing again finishes it.
    pub fn clear_history(&self) -> Result<()> {
        self.clean_up(true)?;
        let left = self.snapshots()?.into_iter().filter(|(dir, _)| fs::remove_dir_all(dir).is_err()).count();
        if left > 0 {
            bail!("Some of this computer's versions could not be removed. Try again later");
        }
        Ok(())
    }

    /// Goes back to a version from `history`: loads it onto this computer (current files go to the local
    /// backups first), then makes the result the latest sync so the other computers follow. The version it
    /// replaces is kept, so this can be undone the same way.
    pub fn restore_version(&self, id: &str) -> Result<Version> {
        let version = self.history()?.versions.into_iter().find(|v| v.id == id).with_context(|| format!("no version {id}"))?;
        if let Some(name) = id.strip_prefix("local:") {
            self.restore_snapshot(name)?;
            return Ok(version);
        }
        let sync = match id {
            "latest" => self.remote.head(&self.flavour)?.sync,
            "backup" => self.remote.get_backup(&self.flavour)?,
            _ => {
                let name = id.strip_prefix("copy:").unwrap_or(id);
                versions_only(self.remote.list_superseded(&self.flavour)?).into_iter().find(|(n, _)| n == name).map(|(_, s)| s)
            }
        };
        self.restore_sync(&sync.with_context(|| format!("version {id} is gone"))?)?;
        Ok(version)
    }

    /// A new before-download snapshot directory's path (not created yet): named by the time, one second on if
    /// that name is taken (two downloads, or a restore, in the same second).
    fn new_snapshot_dir(&self) -> PathBuf {
        let dir = self.data_dir.join("backups");
        (now()..).map(|t| dir.join(format!("{}-{t}", self.flavour))).find(|p| !p.exists()).expect("a free name")
    }

    /// This computer's before-download snapshots of this client, with when each was taken: none without a backups
    /// directory, an error when it can't be read.
    fn snapshots(&self) -> Result<Vec<(PathBuf, i64)>> {
        let dir = self.data_dir.join("backups");
        let prefix = format!("{}-", self.flavour);
        let entries = match fs::read_dir(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?,
        };
        let mut out = Vec::new();
        for entry in entries {
            let path = entry?.path();
            let time = path.file_name().and_then(|n| n.to_string_lossy().strip_prefix(&prefix)?.parse().ok());
            if let Some(time) = time.filter(|_| path.is_dir()) {
                out.push((path, time));
            }
        }
        Ok(out)
    }

    /// Wow must be closed, and no other computer playing, to put another version onto this computer.
    fn may_restore(&self) -> Result<()> {
        if game::wow_running_now(&self.flavour_dir) {
            bail!("Quit WoW before loading another version");
        }
        let head = self.remote.head(&self.flavour)?;
        if let Some(c) = head.claim.as_ref().filter(|c| c.active() && c.machine.id != self.me.id) {
            bail!("{} is playing. Load after it quits", c.machine.name);
        }
        Ok(())
    }

    /// Puts a before-download snapshot back onto this computer, then makes it the latest sync.
    fn restore_snapshot(&self, name: &str) -> Result<()> {
        self.may_restore()?;
        let dir = self.data_dir.join("backups").join(name);
        if name.contains(['/', '\\']) || !name.starts_with(&format!("{}-", self.flavour)) || !dir.is_dir() {
            bail!("no snapshot {name}");
        }
        let saved = self.new_snapshot_dir();
        for entry in fs::read_dir(&dir)?.filter_map(|e| e.ok()) {
            let file = entry.file_name().to_string_lossy().into_owned();
            let Some(key) = snapshot_key(&file).filter(|k| self.syncs(k)) else { continue };
            fs::create_dir_all(&saved)?;
            // WoW started (`pieces::GameStarted`), say: a snapshot with nothing in it isn't kept.
            pieces::apply(&entry.path(), &self.flavour_dir, &key, &saved.join(&file)).inspect_err(|_| {
                let _ = fs::remove_dir(&saved);
            })?;
        }
        let _ = fs::remove_dir(&saved);
        self.prune_backups(None);
        self.upload_restored()
    }

    /// Makes what a load put on this computer the latest sync. WoW started since: on a computer that uploads, it goes
    /// up with the session WoW starts, when WoW quits, rather than being read while it runs. One that only downloads
    /// uploads no session, so that's said: loading again after WoW quits finds the files in place and only uploads.
    fn upload_restored(&self) -> Result<()> {
        match self.local_closed()? {
            Some(local) => {
                self.upload_unseen_session(&|_, _| true, local)?;
            }
            None if !self.options.upload => {
                bail!("WoW started before the loaded version reached your other computers. Load it again after you quit WoW")
            }
            None => {}
        }
        Ok(())
    }

    /// Loads a sync onto this computer (the parts it syncs), then makes the result the latest sync.
    fn restore_sync(&self, version: &SyncState) -> Result<()> {
        self.may_restore()?;
        let Some(local) = self.local_closed()? else { return Err(pieces::GameStarted.into()) };
        let todo: Vec<(&String, &String)> = version
            .pieces
            .iter()
            .filter(|(key, hash)| local.get(*key) != Some(*hash) && self.syncs(key))
            .collect();
        self.check_sizes(&todo)?;
        let saved = self.new_snapshot_dir();
        for (i, (key, hash)) in todo.iter().enumerate() {
            if game::wow_running(&self.flavour_dir) {
                bail!("WoW started while loading. Load again after you quit");
            }
            self.report(Step::Downloading, i + 1, todo.len(), key, 0, 0);
            let file = self.scratch("incoming.zip")?;
            let bytes = |done, total| self.report(Step::Downloading, i + 1, todo.len(), key, done, total);
            self.fetch(key, hash, &file, &bytes)?;
            fs::create_dir_all(&saved)?;
            pieces::apply(&file, &self.flavour_dir, key, &saved.join(format!("{}.zip", key.replace(':', "_")))).inspect_err(|_| {
                let _ = fs::remove_dir(&saved);
            })?;
        }
        let _ = fs::remove_dir(&saved);
        self.prune_backups(None);
        // Going back to a version is the user's own choice, so the settings guard doesn't ask again.
        self.upload_restored()
    }

    /// Drops this computer's session that's waiting to upload (the settings guard's "download instead"): it's
    /// kept as a spare copy, this computer's claim is released, and the latest sync is pulled over it.
    pub fn keep_remote(&self) -> Result<Outcome> {
        if game::wow_running_now(&self.flavour_dir) {
            bail!("Quit WoW first");
        }
        let mut marker = self.marker()?;
        let mut head = self.remote.head(&self.flavour)?;
        let Some(local) = self.local_closed()? else { bail!("Quit WoW first") };
        let start = marker.session_start.unwrap_or_else(now);
        let wanted = self.merged(&local, &marker, &head);
        self.upload_pieces(&wanted, &local)?;
        let spare = self.sync_state(start, wanted, &head)?;
        self.remote.put_superseded(&self.flavour, &copy_name(&self.me, start), &spare)?;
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

    /// Uploads the files as scanned (`local`) as a session of this computer's.
    fn upload_unseen_session(&self, allow: Allow<'_>, local: BTreeMap<String, String>) -> Result<Outcome> {
        let mut head = self.remote.head(&self.flavour)?;
        // Ask before claiming, so a held upload doesn't leave the others thinking this computer plays: the settings
        // guard first (so a look that says yes to nothing, `preview`, tells of it), then with what the files change
        // against the head read now.
        let settings = vec![piece_name(SETTINGS)];
        if let Some(action) = self.shrinking(&local, &head)?.filter(|a| !allow(a, &settings)) {
            return Ok(Outcome::Pending { action, changes: settings });
        }
        let changes = self.upload_changes(&local, &self.marker()?, &head);
        if !allow(&Action::Upload, &changes) {
            return Ok(Outcome::Pending { action: Action::Upload, changes });
        }
        let start = now();
        head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: false });
        self.remote.put_head(&self.flavour, &head)?;
        let mut marker = self.marker()?;
        marker.session_start = Some(start);
        self.save_marker(&marker)?;
        self.exit_with(allow, local)
    }

    fn pull(&self, head: &Head, local: &BTreeMap<String, String>, marker: &Marker) -> Result<Outcome> {
        let remote = head.sync.as_ref().context("nothing to pull")?;
        let backups = self.new_snapshot_dir();
        let todo = self.pull_todo(remote, local, marker);
        self.check_sizes(&todo)?;
        // WoW started mid-download: stop before the next piece, or before this one changes anything (`pieces::apply`
        // looks again); the rest comes after it quits (the marker isn't updated, so the next idle picks up the
        // remaining pieces).
        let started = || {
            // A snapshot with nothing in it isn't kept.
            let _ = fs::remove_dir(&backups);
            Ok(Outcome::Waiting { reason: "WoW started. Download will finish after you quit".into() })
        };
        for (i, (key, hash)) in todo.iter().enumerate() {
            if game::wow_running(&self.flavour_dir) {
                return started();
            }
            self.report(Step::Downloading, i + 1, todo.len(), key, 0, 0);
            let file = self.scratch("incoming.zip")?;
            let bytes = |done, total| self.report(Step::Downloading, i + 1, todo.len(), key, done, total);
            self.fetch(key, hash, &file, &bytes)?;
            fs::create_dir_all(&backups)?;
            let backup = backups.join(format!("{}.zip", key.replace(':', "_")));
            match pieces::apply(&file, &self.flavour_dir, key, &backup) {
                Err(e) if e.is::<pieces::GameStarted>() => return started(),
                applied => applied?,
            }
        }
        let applied = todo.len();
        // Nothing was here to save (a fresh computer): no empty snapshot.
        let _ = fs::remove_dir(&backups);

        // Only pieces that now match the head count as synced; local-only and merged pieces stay "changed",
        // so the next idle uploads them and the head gains them. Read while WoW is closed: one started after the last
        // piece went in leaves them to be counted when it quits.
        let Some(now_local) = self.local_closed()? else { return started() };
        let synced = now_local.into_iter().filter(|(k, h)| remote.pieces.get(k) == Some(h)).collect();
        self.save_marker(&Marker {
            synced,
            remote_hash: Some(remote.hash.clone()),
            session_start: None,
            deleted: marker.deleted.clone(),
            last_upload: marker.last_upload.clone().filter(|u| u.hash == remote.hash),
        })?;
        // As far back as History goes when that can be read (a computer that only downloads has no other cleanup).
        self.prune_backups(self.keep_days().ok());
        Ok(Outcome::Pulled { from: remote.machine.name.clone(), pieces: applied })
    }

    /// Deletes this computer's before-download snapshots past the newest `BACKUPS_KEPT` and, given how far back
    /// History goes (`keep_days`), those older than that (all of them with History off). One dated further ahead than
    /// a clock could be off (taken while it was set wrong) counts as the oldest, so it never takes the place of one
    /// taken since. Best effort, after the sync it follows is done: one that can't be deleted now (a file held open)
    /// goes in a later cleanup.
    fn prune_backups(&self, keep_days: Option<u32>) {
        let now = now();
        let mut snapshots = self.snapshots().unwrap_or_default();
        snapshots.sort_by_key(|(_, time)| (*time > now.saturating_add(CLOCK_AHEAD), std::cmp::Reverse(*time)));
        for (i, (dir, time)) in snapshots.iter().enumerate() {
            let too_old = keep_days.is_some_and(|days| days == KEEP_OFF || now.saturating_sub(*time) >= i64::from(days) * DAY);
            if i >= BACKUPS_KEPT || too_old {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    /// Deletes the spare copies and earlier uploads History no longer keeps, then pieces no longer used by the
    /// head, the backup or a kept copy, then this computer's before-download snapshots older than History goes back.
    fn collect_garbage(&self) -> Result<()> {
        self.clean_up(false)
    }

    /// `collect_garbage`, deleting every spare copy and earlier upload with `clear` (`clear_history`).
    fn clean_up(&self, clear: bool) -> Result<()> {
        let head = self.remote.head(&self.flavour)?;
        let mut keep: BTreeSet<String> = head.sync.iter().flat_map(|s| s.pieces.values().cloned()).collect();
        keep.extend(self.remote.get_backup(&self.flavour)?.into_iter().flat_map(|b| b.pieces.into_values()));
        let keep_days = self.keep_days()?;
        let now = now();
        let (intents, mut superseded): (Vec<_>, Vec<_>) = self
            .remote
            .list_superseded_for_cleanup(&self.flavour)?
            .into_iter()
            .partition(|(name, _)| name.starts_with(INTENT_PREFIX));
        // Announcements (`announce`): the pieces of one younger than the grace period are about to be used, whatever
        // follows; an older one goes, its upload long done (or cut short).
        let mut stale = Vec::new();
        for (name, intent) in intents {
            if now.saturating_sub(intent.created_at) < self.gc_grace {
                keep.extend(intent.pieces.into_values());
            } else {
                stale.push(name);
            }
        }
        superseded.sort_by_key(|(_, s)| std::cmp::Reverse(s.created_at));
        // History turned off, or cleared, keeps none, not even the newest few.
        let most = if clear || keep_days == KEEP_OFF { 0 } else { HISTORY_MAX };
        let kept = keep_superseded(&superseded, now, keep_days, most);
        let (kept, gone): (Vec<_>, Vec<_>) = superseded.into_iter().zip(kept).partition(|(_, kept)| *kept);
        keep.extend(kept.into_iter().flat_map(|((_, sync), _)| sync.pieces.into_values()));
        // A piece goes only once it has been unused for the grace period, as first noted in this computer's record of
        // unused pieces (only ever pieces unused at its last cleanup). The pieces of the versions going now were in use
        // until now, whatever the record says (it may have noted one unused long ago, before an upload took it up
        // again): an upload or backup being written elsewhere may have found one and be about to use it. So they get
        // the whole grace period, noted before the versions go.
        let record = self.data_file("unused-pieces.json");
        let mut seen: BTreeMap<String, i64> =
            fs::read(&record).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let released: BTreeSet<String> =
            gone.iter().flat_map(|((_, sync), _)| sync.pieces.values().cloned()).filter(|hash| !keep.contains(hash)).collect();
        if !released.is_empty() {
            seen.retain(|hash, _| !keep.contains(hash));
            seen.extend(released.into_iter().map(|hash| (hash, now)));
            fs::create_dir_all(&self.data_dir)?;
            fs::write(&record, serde_json::to_vec(&seen)?)?;
        }
        for name in gone.into_iter().map(|((name, _), _)| name).chain(stale) {
            self.remote.delete_superseded(&self.flavour, &name)?;
        }
        self.remote.tidy(&self.flavour);
        let mut still_unused = BTreeMap::new();
        for hash in self.remote.list_pieces(&self.flavour)? {
            if keep.contains(&hash) {
                continue;
            }
            let since = seen.get(&hash).copied().unwrap_or(now);
            if now.saturating_sub(since) >= self.gc_grace {
                self.remote.delete_piece(&self.flavour, &hash)?;
            } else {
                still_unused.insert(hash, since);
            }
        }
        fs::create_dir_all(&self.data_dir)?;
        fs::write(&record, serde_json::to_vec(&still_unused)?)?;
        self.prune_backups(Some(keep_days));
        Ok(())
    }
}

impl<S: Storage + ?Sized> Engine<&S> {
    /// Deletes what's uploaded for the client: the latest sync, its earlier uploads and spare copies, and the pieces only
    /// they use. The backup stays, with its pieces; with no backup the client's whole folder goes, in one step. Files on
    /// computers stay (an upload from any of them starts the client again).
    pub fn remove_uploads(&self) -> Result<()> {
        let Some(backup) = self.remote.get_backup(&self.flavour)? else {
            return self.remote.delete_flavour(&self.flavour);
        };
        // The head first: no computer then reaches for the pieces going below.
        self.remote.put_head(&self.flavour, &Head::default())?;
        for (name, _) in self.remote.list_superseded_for_cleanup(&self.flavour)? {
            self.remote.delete_superseded(&self.flavour, &name)?;
        }
        let kept: BTreeSet<&String> = backup.pieces.values().collect();
        for hash in self.remote.list_pieces(&self.flavour)? {
            if !kept.contains(&hash) {
                self.remote.delete_piece(&self.flavour, &hash)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, made: i64) -> (String, SyncState) {
        let sync = SyncState {
            machine: Machine { id: "id-PC".into(), name: "PC".into() },
            session_start: made,
            created_at: made,
            pieces: BTreeMap::new(),
            hash: pieces::sync_hash(&BTreeMap::new()),
            settings_files: None,
            parent: None,
        };
        (name.to_string(), sync)
    }

    #[test]
    fn history_never_keeps_more_than_its_cap() {
        let now = 1_800_000_000;
        // A month of daily uploads and five spare copies: the rules alone keep more than ten of them.
        let mut records: Vec<(String, SyncState)> = (1..=30)
            .map(|day| record(&format!("upload.PC-{day}"), now - day * DAY))
            .chain((1..=5).map(|hour| record(&format!("Mac-{hour}"), now - hour * 3600)))
            .collect();
        records.sort_by_key(|(_, s)| std::cmp::Reverse(s.created_at));
        let by_rules = keep_superseded(&records, now, KEEP_MONTH, usize::MAX);
        assert!(by_rules.iter().filter(|kept| **kept).count() > 10);
        // With a cap of ten: the first ten the rules keep, newest first.
        let mut left = 10;
        let first_ten: Vec<bool> = by_rules
            .iter()
            .map(|kept| {
                let keep = *kept && left > 0;
                left -= usize::from(keep);
                keep
            })
            .collect();
        assert_eq!(keep_superseded(&records, now, KEEP_MONTH, 10), first_ten);
    }

    #[test]
    fn a_file_name_takes_at_most_40_characters_of_a_computer_name() {
        assert_eq!(file_part(&"x".repeat(300)).len(), 40);
        // Two computers whose names read the same in a file name still write their copies apart; a computer's own
        // copy of a session keeps its name.
        let machine = |id: &str, name: &str| Machine { id: id.into(), name: name.into() };
        let (a, b) = (machine("id-A", &format!("{}-A", "P".repeat(40))), machine("id-B", &format!("{}-B", "P".repeat(40))));
        assert_eq!(file_part(&a.name), file_part(&b.name));
        assert_ne!(copy_name(&a, 7), copy_name(&b, 7));
        assert_ne!(copy_name(&machine("id-C", "安迪的电脑"), 7), copy_name(&machine("id-D", "小明的电脑"), 7));
        assert_eq!(copy_name(&a, 7), copy_name(&a, 7));
        assert!(copy_name(&a, 7).len() < 64 && !copy_name(&a, 7).contains('.'), "short, and never taken for an earlier upload");
        assert_eq!(file_part("Andy's PC: 2"), "Andy_s_PC__2");
    }

    #[test]
    fn a_sync_naming_a_computer_far_past_hearthsyncs_names_is_refused() {
        let sync = |id: &str, name: &str| {
            let (_, mut sync) = record("", 1);
            sync.machine = Machine { id: id.into(), name: name.into() };
            serde_json::from_value::<SyncState>(serde_json::to_value(&sync).unwrap())
        };
        assert!(sync("0123456789abcdef01234567", &"é".repeat(MACHINE_FIELD_MAX)).is_ok());
        assert!(sync("0123456789abcdef01234567", &"x".repeat(MACHINE_FIELD_MAX + 1)).is_err());
        assert!(sync(&"0".repeat(MACHINE_FIELD_MAX + 1), "PC").is_err());
    }
}
