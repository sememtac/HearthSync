//! A sync is made of pieces: one for the settings (WTF/Account) and one per addon folder. Each piece is a
//! zip named by the hash of its files, so a piece that didn't change is never uploaded or downloaded again.

use crate::errors::{ErrorKind, StorageError};
use crate::newfile;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread::ThreadId;
use std::time::{Duration, Instant, UNIX_EPOCH};
use zip::write::SimpleFileOptions;

pub const SETTINGS: &str = "settings";
const ADDON: &str = "addon:";

pub fn addon_key(name: &str) -> String {
    format!("{ADDON}{name}")
}

pub fn addon_name(key: &str) -> Option<&str> {
    key.strip_prefix(ADDON)
}

/// The folder a piece covers, relative to the flavour folder. Config.wtf is never part of a piece: it holds
/// each machine's graphics settings.
fn prefix(key: &str) -> Result<String> {
    if key == SETTINGS {
        return Ok("WTF/Account".into());
    }
    match addon_name(key) {
        Some(name) if portable(name) => Ok(format!("Interface/AddOns/{name}")),
        _ => bail!("not a piece: {key}"),
    }
}

/// Whether a key names a piece ("settings", or an addon folder's name that stays inside AddOns).
pub fn is_key(key: &str) -> bool {
    prefix(key).is_ok()
}

fn dir_of(flavour_dir: &Path, prefix: &str) -> PathBuf {
    prefix.split('/').fold(flavour_dir.to_path_buf(), |p, part| p.join(part))
}

/// The end of a settings file's name while a download writes it (`newfile::write`).
const PART: &str = ".hearthsync-part";

/// Files a client writes beside the real ones (WoW's backups, Finder's metadata), and what a download cut short
/// left. Never synced.
fn skipped(name: &str) -> bool {
    name.ends_with(".bak") || name.ends_with(".old") || name == ".DS_Store" || name.starts_with("._") || name.ends_with(PART)
}

/// Whether every computer can hold a file or folder name as it is. Windows drops a trailing dot or space from the
/// last name in a path (an addon named "..." would be AddOns itself, a file "a." is written as "a"), keeps device
/// names (CON, PRN, COM1, COM¹...) and refuses some characters: a name like that is never synced, and a downloaded
/// piece or a record that holds one is refused. "." and ".." are refused on their own too: on every computer they
/// stay in place or step up, whatever becomes of the Windows rules.
pub(crate) fn portable(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    // COM and LPT with one digit, which for Windows includes the superscripts ¹ ² ³.
    let numbered = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(|digit| {
        let mut chars = digit.chars();
        matches!((chars.next(), chars.next()), (Some(c), None) if c.is_ascii_digit() || "¹²³".contains(c))
    });
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered;
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with(['.', ' '])
        && !device
        && !name.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
}

/// Whether a path is a link (a symlink, or a junction on Windows), not following it.
fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Links inside a piece are never followed: what they point to isn't the game's, and a link back up the tree
/// would never end. A name another computer couldn't hold (`portable`) is left out too. A folder that can't be
/// listed in full fails the scan (it's tried again), rather than leaving files out: an addon uploaded without them
/// would lose them on every other computer, as a download replaces the whole folder. For that reason two names
/// that differ only in case fail it too: Linux holds both, Windows and most Macs (whose disks ignore case) only one.
fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    let mut names = HashSet::new();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let child = format!("{rel}/{name}");
        let kind = entry.file_type()?;
        if kind.is_symlink() || !portable(&name) || (!kind.is_dir() && skipped(&name)) {
            continue;
        }
        if !names.insert(name.to_lowercase()) {
            bail!(
                "{child} and another name in its folder differ only in upper and lower case. Windows and most Macs can hold only one of them: rename one"
            );
        }
        if kind.is_dir() {
            walk(&path, &child, out)?;
        } else {
            out.push((child, path));
        }
    }
    Ok(())
}

/// Whether an addon's folder is a link or holds one. Such an addon is left alone on this computer, as if
/// unticked: addon developers link their working copies into AddOns, and following the links would upload what
/// they point to (a whole repository) while a download would put a copy in place of the link. The settings
/// piece is never left out this way; links inside it are just skipped.
pub fn linked(flavour_dir: &Path, key: &str) -> bool {
    fn holds_link(dir: &Path) -> bool {
        let Ok(entries) = fs::read_dir(dir) else { return false };
        entries.filter_map(|e| e.ok()).any(|e| match e.file_type() {
            Ok(kind) if kind.is_symlink() => true,
            Ok(kind) if kind.is_dir() => holds_link(&e.path()),
            _ => false,
        })
    }
    if key == SETTINGS {
        return false;
    }
    let Ok(prefix) = prefix(key) else { return false };
    let dir = dir_of(flavour_dir, &prefix);
    is_link(&dir) || holds_link(&dir)
}

/// The files of one piece: paths relative to the flavour folder with forward slashes, sorted. An addon folder that
/// is itself a link has none here: like `apply`, this never reads where it points (`linked`).
pub fn files(flavour_dir: &Path, key: &str) -> Result<Vec<(String, PathBuf)>> {
    let prefix = prefix(key)?;
    let dir = dir_of(flavour_dir, &prefix);
    let mut out = Vec::new();
    if dir.is_dir() && (key == SETTINGS || !is_link(&dir)) {
        walk(&dir, &prefix, &mut out)?;
    }
    Ok(out)
}

/// What a piece takes up: its files on this computer, and packed as `build` zips them (what it's sent and stored as).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PieceSize {
    pub disk: u64,
    pub packed: u64,
}

impl std::ops::Add for PieceSize {
    type Output = PieceSize;
    fn add(self, other: PieceSize) -> PieceSize {
        PieceSize { disk: self.disk + other.disk, packed: self.packed + other.packed }
    }
}

impl std::iter::Sum for PieceSize {
    fn sum<I: Iterator<Item = PieceSize>>(sizes: I) -> PieceSize {
        sizes.fold(PieceSize::default(), |a, b| a + b)
    }
}

/// Remembers what each file packs to by its size and modification time, so working out a client's sizes deflates only
/// the files that changed: packing a client's few GB takes a while.
#[derive(Serialize, Deserialize, Default)]
pub struct PackedCache {
    files: HashMap<String, (u64, u128, u64)>,
    /// Files looked at this time; the others are gone and drop out on save.
    #[serde(skip)]
    seen: HashSet<String>,
    #[serde(skip)]
    changed: bool,
}

impl PackedCache {
    pub fn load(path: &Path) -> PackedCache {
        fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Writes what it learned; files not looked at since loading are gone and drop out.
    pub fn save(&mut self, path: &Path) -> Result<()> {
        let before = self.files.len();
        let seen = &self.seen;
        self.files.retain(|rel, _| seen.contains(rel));
        if !self.changed && self.files.len() == before && path.exists() {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(path, serde_json::to_vec(self)?)?;
        self.changed = false;
        Ok(())
    }

    /// What a piece's files take up on this computer and packed: each file deflated as `build` does (the zip crate's
    /// default level), with its zip headers, and the archive's end.
    pub fn piece_size(&mut self, flavour_dir: &Path, key: &str) -> Result<PieceSize> {
        let mut size = PieceSize::default();
        for (rel, path) in files(flavour_dir, key)? {
            crate::cancel::check()?;
            let meta = fs::symlink_metadata(&path)?;
            let mtime = meta.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let packed = match self.files.get(&rel) {
                Some(&(len, time, packed)) if len == meta.len() && time == mtime => packed,
                _ => {
                    let packed = deflated_size(&path)?;
                    self.files.insert(rel.clone(), (meta.len(), mtime, packed));
                    self.changed = true;
                    packed
                }
            };
            // The local header and the central directory's entry, each with the file's name.
            size.disk += meta.len();
            size.packed += packed + 30 + 46 + 2 * rel.len() as u64;
            self.seen.insert(rel);
        }
        if size.disk > 0 {
            size.packed += 22;
        }
        Ok(size)
    }
}

/// How many bytes a file deflates to, as the zip crate packs it.
fn deflated_size(path: &Path) -> Result<u64> {
    struct Counted(u64);
    impl Write for Counted {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len() as u64;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut deflate = flate2::write::DeflateEncoder::new(Counted(0), flate2::Compression::default());
    std::io::copy(&mut fs::File::open(path)?, &mut deflate)?;
    Ok(deflate.finish()?.0)
}

/// How long ago a file must have been written for its hash to be remembered (`HashCache::file_hash`).
const SETTLED: Duration = Duration::from_secs(2);

/// The hash cache's format. One without a number comes from a build that remembered files written just before they
/// were hashed, which may have been written again since at the same size and time: it's dropped, so every file is
/// hashed once more.
const CACHE_VERSION: u32 = 1;

/// Remembers each file's hash by size and modification time, so checking 500 MB of addons for changes
/// reads only the files that changed.
#[derive(Serialize, Deserialize, Default)]
pub struct HashCache {
    #[serde(default)]
    version: u32,
    files: HashMap<String, (u64, u128, String)>,
    /// Files looked at in this scan; the others are gone and drop out on save.
    #[serde(skip)]
    seen: HashSet<String>,
    /// Whether anything changed since loading, so an unchanged cache isn't written again.
    #[serde(skip)]
    changed: bool,
}

impl HashCache {
    pub fn load(path: &Path) -> HashCache {
        let cache: HashCache = fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        if cache.version == CACHE_VERSION { cache } else { HashCache::default() }
    }

    /// Writes the cache after a full scan: files not seen in it are gone and drop out; nothing is written
    /// when nothing changed.
    pub fn save(&mut self, path: &Path) -> Result<()> {
        let before = self.files.len();
        let seen = &self.seen;
        self.files.retain(|rel, _| seen.contains(rel));
        if !self.changed && self.files.len() == before && path.exists() {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        self.version = CACHE_VERSION;
        fs::write(path, serde_json::to_vec(self)?)?;
        self.changed = false;
        Ok(())
    }

    fn file_hash(&mut self, rel: &str, path: &Path) -> Result<String> {
        self.seen.insert(rel.to_string());
        let meta = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
        let mtime = meta.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        // A file written just now could be written again, at the same size, within its time's resolution (a few
        // milliseconds on Linux, two seconds on FAT): its time would not change, so it's hashed anew each time rather
        // than remembered, nor told by what's remembered.
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let settled = now.saturating_sub(mtime) >= SETTLED.as_nanos();
        if settled
            && let Some((size, time, hash)) = self.files.get(rel)
            && *size == meta.len()
            && *time == mtime
        {
            return Ok(hash.clone());
        }
        let mut hasher = Sha256::new();
        let mut f = fs::File::open(path)?;
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let hash = hex::encode(hasher.finalize());
        if settled {
            self.files.insert(rel.to_string(), (meta.len(), mtime, hash.clone()));
            self.changed = true;
        } else if self.files.remove(rel).is_some() {
            self.changed = true;
        }
        Ok(hash)
    }

    /// Drops what the cache at `path` remembers of a piece's files, so the next scan reads them all again (a
    /// file changed without its size or time changing, say).
    pub fn forget(path: &Path, key: &str) -> Result<()> {
        let prefix = format!("{}/", prefix(key)?);
        let mut cache = HashCache::load(path);
        cache.files.retain(|rel, _| !rel.starts_with(&prefix));
        cache.seen = cache.files.keys().cloned().collect();
        cache.changed = true;
        cache.save(path)
    }

    /// One hash over a piece's paths and contents; None when the piece has no files.
    pub fn piece_hash(&mut self, flavour_dir: &Path, key: &str) -> Result<Option<String>> {
        let files = files(flavour_dir, key)?;
        if files.is_empty() {
            return Ok(None);
        }
        let mut all = Sha256::new();
        for (rel, path) in &files {
            crate::cancel::check()?;
            all.update(rel.as_bytes());
            all.update([0]);
            all.update(self.file_hash(rel, path)?.as_bytes());
            all.update([b'\n']);
        }
        Ok(Some(hex::encode(all.finalize())))
    }
}

/// Zips one piece into `out`, written atomically. Returns the hash of what it packed (as `HashCache::piece_hash`
/// gives it), so a file that changed since the scan can't go out under the scan's hash.
pub fn build(flavour_dir: &Path, key: &str, out: &Path) -> Result<String> {
    build_within(flavour_dir, key, out, &LIMITS, crate::storage::MAX_PIECE_BYTES)
}

/// `build`, refusing a piece that holds more than a download takes (`limits`) or packs to more than `most` bytes:
/// every other computer would refuse it.
fn build_within(flavour_dir: &Path, key: &str, out: &Path, limits: &Limits, most: u64) -> Result<String> {
    let what = addon_name(key).unwrap_or("WTF/Account");
    let too_large = || anyhow::anyhow!("{what} is too large to sync.");
    let part = out.with_extension("part");
    let files = files(flavour_dir, key)?;
    if files.len() > limits.files {
        bail!(too_large());
    }
    let mut all = Sha256::new();
    let packed = (|| -> Result<()> {
        let mut zip = zip::ZipWriter::new(fs::File::create(&part)?);
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut buf = vec![0u8; 1 << 16];
        let mut unpacked = 0u64;
        for (rel, path) in files {
            crate::cancel::check()?;
            zip.start_file(rel.as_str(), options)?;
            let mut file = Sha256::new();
            let mut f = fs::File::open(path)?;
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                unpacked += n as u64;
                if unpacked > limits.bytes {
                    bail!(too_large());
                }
                file.update(&buf[..n]);
                zip.write_all(&buf[..n])?;
            }
            all.update(rel.as_bytes());
            all.update([0]);
            all.update(hex::encode(file.finalize()).as_bytes());
            all.update([b'\n']);
        }
        zip.finish()?;
        if fs::metadata(&part)?.len() > most {
            bail!(too_large());
        }
        Ok(())
    })();
    if let Err(e) = packed {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    fs::rename(&part, out)?;
    Ok(hex::encode(all.finalize()))
}

/// How much a downloaded piece may hold, and how often settings going in look again for a WoW started meanwhile.
struct Limits {
    files: usize,
    bytes: u64,
    look_every: Duration,
}

/// Far above any real addon (the biggest unpack to a few hundred MB), low enough that a damaged or hostile piece
/// can't fill the disk. Four looks a second: each reads every program running.
const LIMITS: Limits = Limits { files: 200_000, bytes: 4 << 30, look_every: Duration::from_millis(250) };

/// Checks a downloaded piece against the hash it's named by (the hash `HashCache::piece_hash` gives its files,
/// over the files in the order they were packed) before anything is applied: a piece damaged on the way, or
/// packed from files that changed meanwhile, is refused as damaged rather than put into the game.
pub fn verify(piece: &Path, key: &str, hash: &str) -> Result<()> {
    verify_within(piece, key, hash, &LIMITS)
}

fn verify_within(piece: &Path, key: &str, hash: &str, limits: &Limits) -> Result<()> {
    check(Local(fs::File::open(piece)?), key, hash, limits)
}

/// A downloaded piece's own file, its read failures marked (`LocalRead`) so they're told apart from what the zip
/// reader makes of its bytes: this computer's disk, or another program holding the file, says nothing about the
/// piece in the storage, which mustn't be removed for it.
struct Local<R>(R);

#[derive(Debug)]
struct LocalRead(std::io::Error);

impl std::fmt::Display for LocalRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for LocalRead {}

fn marked(e: std::io::Error) -> std::io::Error {
    std::io::Error::new(e.kind(), LocalRead(e))
}

fn local(e: &std::io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<LocalRead>())
}

impl<R: Read> Read for Local<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf).map_err(marked)
    }
}

impl<R: Seek> Seek for Local<R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos).map_err(marked)
    }
}

fn check<R: Read + Seek>(piece: Local<R>, key: &str, hash: &str, limits: &Limits) -> Result<()> {
    let bad = |why: String| StorageError::new(ErrorKind::Damaged, format!("piece {key} {why}; not applied"));
    // What this computer couldn't read is an ordinary failure (tried again), not damage.
    let unreadable = |e: &dyn std::fmt::Display| anyhow::anyhow!("reading piece {key} on this computer: {e}");
    let zip_error = |e: zip::result::ZipError| match &e {
        zip::result::ZipError::Io(io) if local(io) => unreadable(&e),
        _ => bad(format!("is not readable ({e})")).into(),
    };
    let io_error = |e: std::io::Error| if local(&e) { unreadable(&e) } else { bad(format!("is not readable ({e})")).into() };
    let mut zip = zip::ZipArchive::new(piece).map_err(zip_error)?;
    if zip.len() > limits.files {
        return Err(bad(format!("holds more than {} files", limits.files)).into());
    }
    let mut all = Sha256::new();
    let mut unpacked = 0u64;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(zip_error)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(|e| bad(format!("is not readable ({e})")))?.into_owned();
        let mut file = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = entry.read(&mut buf).map_err(io_error)?;
            if n == 0 {
                break;
            }
            unpacked += n as u64;
            if unpacked > limits.bytes {
                return Err(bad(format!("unpacks to more than {} bytes", limits.bytes)).into());
            }
            file.update(&buf[..n]);
        }
        all.update(name.as_bytes());
        all.update([0]);
        all.update(hex::encode(file.finalize()).as_bytes());
        all.update([b'\n']);
    }
    if hex::encode(all.finalize()) != hash {
        return Err(bad("does not match its name".into()).into());
    }
    Ok(())
}

fn inside(rel: &str, prefix: &str) -> bool {
    let Some(rest) = rel.strip_prefix(prefix).and_then(|r| r.strip_prefix('/')) else { return false };
    rest.split('/').all(portable)
}

/// Puts a downloaded piece into the flavour folder, backing up what it replaces into `backup` first. An
/// addon piece replaces the local folder whole (a new version may have dropped files); the settings piece is
/// overlaid and deletes nothing, so a character played on only one machine survives. Changes nothing when WoW is
/// running by then (`GameStarted`).
pub fn apply(piece: &Path, flavour_dir: &Path, key: &str, backup: &Path) -> Result<()> {
    apply_within(piece, flavour_dir, key, backup, &LIMITS, &|| game_closed(flavour_dir))
}

/// The folders held now (`Hold`), as the file system resolves them, with the thread holding each.
static HELD: Mutex<BTreeMap<PathBuf, ThreadId>> = Mutex::new(BTreeMap::new());

/// A hold on a client's folders while a download changes one, or while they're read as a whole (`hold_for_reading`).
/// Two clients can reach one folder through links (one AddOns folder for Classic and Classic Era) while their workers
/// sync at once: their swaps there use the same names, and a reading caught between a swap's two renames would take
/// that addon for gone. So they take turns. Let go when dropped, on the thread that took it: it can't be sent to
/// another, as `HELD` names that thread.
pub struct Hold {
    folders: Vec<PathBuf>,
    thread: PhantomData<*const ()>,
}

impl Hold {
    /// Whether `folder` (resolved) is one of the folders held, or inside one.
    fn covers(&self, folder: &Path) -> bool {
        self.folders.iter().any(|held| folder.starts_with(held))
    }

    /// Holds the folders `rels` of the flavour folder, all at once, when no other hold has any of them or a folder
    /// inside or around one (so two holds never wait on each other). A Cancel stops the wait. A thread asking again
    /// for what it holds is an error, as it would wait for itself.
    fn folders(flavour_dir: &Path, rels: &[&str]) -> Result<Hold> {
        let folders = rels.iter().map(|rel| resolved(&dir_of(flavour_dir, rel))).collect::<Result<Vec<_>>>()?;
        let me = std::thread::current().id();
        loop {
            {
                let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
                // Every held folder it overlaps counts, not just the first: one of this thread's can sit beside
                // another thread's inside the folder asked for.
                let mine = |f: &PathBuf| held.iter().any(|(h, by)| *by == me && overlaps(h, f));
                if let Some(folder) = folders.iter().find(|f| mine(f)) {
                    bail!("{} is already held by this thread", folder.display());
                }
                if folders.iter().all(|f| !held.keys().any(|h| overlaps(h, f))) {
                    held.extend(folders.iter().map(|f| (f.clone(), me)));
                    return Ok(Hold { folders, thread: PhantomData });
                }
            }
            crate::cancel::check()?;
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        for folder in &self.folders {
            held.remove(folder);
        }
    }
}

// A hold stays on the thread that took it (`HELD` names that thread): this stops compiling if `Hold` ever becomes
// Send or Sync, as `some_item` then has two impls to choose from.
const _: fn() = || {
    trait AmbiguousIfImpl<A> {
        fn some_item() {}
    }
    impl<T: ?Sized> AmbiguousIfImpl<()> for T {}
    struct IfSend;
    impl<T: ?Sized + Send> AmbiguousIfImpl<IfSend> for T {}
    struct IfSync;
    impl<T: ?Sized + Sync> AmbiguousIfImpl<IfSync> for T {}
    let _ = <Hold as AmbiguousIfImpl<_>>::some_item;
};

/// Whether two folders are one, or one is inside the other.
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Holds a client's AddOns and WTF/Account folders while what's in them is read as a whole (`Engine::local`).
pub fn hold_for_reading(flavour_dir: &Path) -> Result<Hold> {
    Hold::folders(flavour_dir, &["Interface/AddOns", "WTF/Account"])
}

/// `path` as the file system resolves it, links and junctions followed, so a folder reached through links is named
/// the same each way; one not made yet goes by its resolved parent. A link leading nowhere (a drive not connected,
/// say) is an error: where it leads can't be told, and the files there would look gone.
fn resolved(path: &Path) -> Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(real) => Ok(real),
        Err(_) if is_link(path) => bail!("{} is a link to a folder that is not there", path.display()),
        Err(_) => match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => Ok(resolved(parent)?.join(name)),
            _ => Ok(path.to_path_buf()),
        },
    }
}

/// Each folder's names by their lower case, as `case_twin` listed them.
type Listings = HashMap<PathBuf, HashMap<String, Vec<String>>>;

/// A name on the way to `rel` (a piece's folder, or a settings file) that exists in another letter case
/// (`interface/addons` where the piece goes in `Interface/AddOns`), with the name it should have: on its own, or
/// beside one spelled right (an addon folder left out for that, `game::addon_folders`). Linux tells them apart, so
/// writing would put a second one beside it, or replace the one left alone, while the game, under Wine, sees one. A
/// disk that ignores case (Windows, most Macs) lists one name and finds it by either spelling: no twin. Two names
/// listed are two, even as links to one file. A folder that can't be listed in full is an error, as a twin there
/// can't be ruled out.
fn case_twin(flavour_dir: &Path, rel: &str, listings: &mut Listings) -> Result<Option<(PathBuf, String)>> {
    let mut path = flavour_dir.to_path_buf();
    for part in rel.split('/') {
        let names = match listings.entry(path.clone()) {
            Entry::Occupied(listed) => listed.into_mut(),
            Entry::Vacant(place) => {
                let entries = match fs::read_dir(&path) {
                    Ok(entries) => entries,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e).with_context(|| format!("listing {}", path.display())),
                };
                let mut names: HashMap<String, Vec<String>> = HashMap::new();
                for entry in entries {
                    let name = entry.with_context(|| format!("listing {}", path.display()))?.file_name().to_string_lossy().into_owned();
                    names.entry(name.to_lowercase()).or_default().push(name);
                }
                place.insert(names)
            }
        };
        let alike = names.get(&part.to_lowercase()).map(Vec::as_slice).unwrap_or_default();
        let exact = path.join(part);
        let twin = match alike {
            [one] => Some(one).filter(|name| *name != part && !same_file(&path.join(name), &exact)),
            _ => alike.iter().find(|name| *name != part),
        };
        if let Some(twin) = twin {
            return Ok(Some((path.join(twin), part.to_string())));
        }
        // Not there as spelled: nothing below it is either.
        if !alike.iter().any(|name| name == part) {
            return Ok(None);
        }
        path = exact;
    }
    Ok(None)
}

/// Whether two paths name one file, as two spellings of a name do on a disk that ignores case.
#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

/// Windows: its disks ignore case, so two spellings of a name are one file.
#[cfg(not(unix))]
fn same_file(_: &Path, _: &Path) -> bool {
    true
}

/// A download stopped as WoW started during it (`apply`): before changing anything, or for settings between two files
/// (the backup holds what the ones written replaced).
#[derive(Debug)]
pub struct GameStarted;

impl std::fmt::Display for GameStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("WoW started while loading. Load again after you quit")
    }
}

impl std::error::Error for GameStarted {}

/// Nothing is read or changed while WoW runs: checked again, by the programs running this instant, just before, as
/// it may have started during the download or the backup.
fn game_closed(flavour_dir: &Path) -> Result<()> {
    if crate::game::wow_running_now(flavour_dir) {
        return Err(GameStarted.into());
    }
    Ok(())
}

/// `apply`, held to `limits`, with `closed` (`game_closed`) telling whether WoW is still closed.
fn apply_within(piece: &Path, flavour_dir: &Path, key: &str, backup: &Path, limits: &Limits, closed: &dyn Fn() -> Result<()>) -> Result<()> {
    let prefix = prefix(key)?;
    let dir = dir_of(flavour_dir, &prefix);
    if key != SETTINGS && is_link(&dir) {
        bail!("{} is a link: skipped", addon_name(key).unwrap_or(key));
    }
    let mut zip = zip::ZipArchive::new(fs::File::open(piece)?)?;
    if zip.len() > limits.files {
        bail!("piece {key} holds more than {} files", limits.files);
    }
    let mut entries = Vec::new();
    // Each name in it, and each folder on the way, by how it's written whatever the case: two that differ only in
    // case (from a Mac whose disk tells them apart) would make two here, where the game under Wine sees one.
    let mut spelled: HashMap<String, String> = HashMap::new();
    for i in 0..zip.len() {
        let name = zip.by_index(i)?.name()?.into_owned();
        if name.ends_with('/') {
            continue;
        }
        if !inside(&name, &prefix) {
            bail!("piece {key} has a file it cannot put in {prefix}: {name}");
        }
        let mut upto = String::new();
        for part in name.split('/') {
            if !upto.is_empty() {
                upto.push('/');
            }
            upto.push_str(part);
            if let Some(other) = spelled.insert(upto.to_lowercase(), upto.clone())
                && other != upto
            {
                bail!("piece {key} holds {other} and {upto}, which differ only in upper and lower case");
            }
        }
        entries.push((i, name));
    }
    // Each file is copied with what's left of the limit (plus one byte, to notice going over).
    let mut left = limits.bytes;
    let mut unpack = |zip: &mut zip::ZipArchive<fs::File>, i: usize, to: &mut fs::File| -> Result<u64> {
        let n = std::io::copy(&mut zip.by_index(i)?.take(left + 1), to)?;
        if n > left {
            bail!("piece {key} unpacks to more than {} bytes", limits.bytes);
        }
        left -= n;
        Ok(n)
    };

    // From the copy kept of what's there through the swap, no other download changes the folder.
    let _held = Hold::folders(flavour_dir, &[if key == SETTINGS { &prefix } else { "Interface/AddOns" }])?;
    // Nor is the game's folder read while WoW runs, which may have started during the download.
    closed()?;
    // Settings go in file by file among the files there, so each file's way is checked; an addon folder is replaced
    // whole.
    let ways: Vec<&str> = if key == SETTINGS { entries.iter().map(|(_, rel)| rel.as_str()).collect() } else { vec![&prefix] };
    let mut listings = Listings::new();
    for way in ways {
        if let Some((twin, name)) = case_twin(flavour_dir, way, &mut listings)? {
            bail!(
                "{} differs from {name} only in upper and lower case. Keep only one of them, named {name}, so the download goes to a single place",
                twin.display()
            );
        }
    }
    if !files(flavour_dir, key)?.is_empty() {
        build(flavour_dir, key, backup).context("backing up before applying")?;
    }
    // WoW started meanwhile: nothing changed, so no copy of it is kept.
    let stopped = |e: anyhow::Error| {
        let _ = fs::remove_file(backup);
        e
    };
    if key == SETTINGS {
        closed().map_err(stopped)?;
        let mut looked = Instant::now();
        // Overlaid file by file, each written as a new file beside its target and renamed over it
        // (`newfile::write`). A file whose place is reached through a link (or is one) is left as it is, like the
        // links themselves.
        let mut cleared = HashSet::new();
        for (i, rel) in entries {
            let mut place = dir.clone();
            let through_link = rel[prefix.len() + 1..].split('/').any(|part| {
                place.push(part);
                is_link(&place)
            });
            if through_link {
                continue;
            }
            let dest = dir_of(flavour_dir, &rel);
            let folder = dest.parent().unwrap();
            fs::create_dir_all(folder)?;
            if cleared.insert(folder.to_path_buf()) {
                newfile::clear_leftovers(folder, PART, crate::storage::MAX_LISTED);
            }
            let name = dest.file_name().unwrap().to_string_lossy().into_owned();
            newfile::write(folder, &name, PART, |file| {
                let n = unpack(&mut zip, i, file)?;
                // WoW started while the files went in: this one, written beside its place, isn't renamed into it, nor
                // are the rest (the backup keeps what the ones renamed replaced). Looked for every `look_every`, not
                // after every file (a look reads every program running), but always between writing and renaming.
                if looked.elapsed() >= limits.look_every {
                    closed()?;
                    looked = Instant::now();
                }
                Ok(n)
            })?;
        }
        return Ok(());
    }

    // An addon folder is unpacked next to the old one, then swapped in: a failure partway (a full disk, a
    // crash) leaves the old folder as it was.
    let parent = dir.parent().context("addon directory has no parent")?;
    let name = dir.file_name().context("addon directory has no name")?.to_string_lossy().into_owned();
    let staging = parent.join(format!(".hearthsync-new-{name}"));
    let old = parent.join(format!(".hearthsync-old-{name}"));
    // Finishing a swap a crash interrupted changes the addon's folder too.
    if old.is_dir() {
        closed().map_err(stopped)?;
        recover_swap(&dir, &old)?;
    }
    let _ = fs::remove_dir_all(&staging);
    let mut unpack_all = || -> Result<()> {
        for (i, rel) in &entries {
            let inner = rel.strip_prefix(&prefix).unwrap_or(rel).trim_start_matches('/');
            let dest = inner.split('/').fold(staging.clone(), |p, part| p.join(part));
            fs::create_dir_all(dest.parent().unwrap())?;
            // A fresh folder: each file is new there (a second entry of the same name is refused).
            let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&dest)?;
            unpack(&mut zip, *i, &mut file)?;
        }
        Ok(())
    };
    if let Err(e) = unpack_all() {
        let _ = fs::remove_dir_all(&staging);
        return Err(e.context(format!("unpacking {name}")));
    }
    if let Err(e) = closed() {
        let _ = fs::remove_dir_all(&staging);
        return Err(stopped(e));
    }
    if dir.exists() {
        fs::rename(&dir, &old).with_context(|| format!("moving old {name} aside"))?;
    }
    if let Err(e) = fs::rename(&staging, &dir) {
        let _ = fs::rename(&old, &dir);
        let _ = fs::remove_dir_all(&staging);
        return Err(anyhow::Error::from(e).context(format!("putting new {name} in place")));
    }
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

/// Undoes or finishes every addon swap a crash interrupted, and drops half-unpacked copies. Runs before the
/// addons are looked at, so an interrupted swap never looks like an uninstalled addon; an AddOns folder that can't
/// be listed in full fails it (it's tried again), rather than leaving an old addon hidden. Runs with the folders
/// held (`hold_for_reading`): a swap another client is making there isn't an interrupted one. Changes nothing while
/// WoW runs (by the programs running then, looked at only when there's something to do): leftovers wait, and an
/// addon still moved aside fails it until WoW quits.
pub fn recover_interrupted(flavour_dir: &Path, held: &Hold) -> Result<()> {
    let addons = flavour_dir.join("Interface").join("AddOns");
    if !held.covers(&resolved(&addons)?) {
        bail!("{} is not held for its recovery", addons.display());
    }
    let entries = match fs::read_dir(&addons) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let mut running = None;
    let mut wow_running = || *running.get_or_insert_with(|| crate::game::wow_running_now(flavour_dir));
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(addon) = name.strip_prefix(".hearthsync-old-") {
            let dir = addons.join(addon);
            if !wow_running() {
                recover_swap(&dir, &entry.path())?;
            } else if !dir.is_dir() {
                bail!("{addon} was moved aside by a download that did not finish. It is put back after you quit WoW");
            }
        } else if name.starts_with(".hearthsync-new-") && !wow_running() {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    Ok(())
}

/// Finishes or undoes a swap a crash interrupted: the old folder comes back if the new one never landed. That
/// failing is an error (the addon would stay hidden); clearing a leftover isn't.
fn recover_swap(dir: &Path, old: &Path) -> Result<()> {
    if old.is_dir() {
        if dir.is_dir() {
            let _ = fs::remove_dir_all(old);
        } else {
            fs::rename(old, dir).with_context(|| format!("putting {} back after an interrupted download", dir.display()))?;
        }
    }
    Ok(())
}

/// One hash for a whole sync: equal hashes mean the same pieces.
pub fn sync_hash(pieces: &BTreeMap<String, String>) -> String {
    let mut all = Sha256::new();
    for (key, hash) in pieces {
        all.update(key.as_bytes());
        all.update([0]);
        all.update(hash.as_bytes());
        all.update([b'\n']);
    }
    hex::encode(all.finalize())
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only Linux can hold two names that differ only in case.
    #[cfg(target_os = "linux")]
    #[test]
    fn names_that_differ_only_in_case_fail_the_scan() {
        let game = tempfile::tempdir().unwrap();
        let addon = game.path().join("Interface/AddOns/Foo");
        fs::create_dir_all(&addon).unwrap();
        fs::write(addon.join("Foo.lua"), "a").unwrap();
        fs::write(addon.join("foo.lua"), "b").unwrap();
        let err = files(game.path(), &addon_key("Foo")).unwrap_err();
        assert!(err.to_string().contains("upper and lower case"), "{err}");
        fs::remove_file(addon.join("foo.lua")).unwrap();
        assert_eq!(files(game.path(), &addon_key("Foo")).unwrap().len(), 1);
    }

    #[test]
    fn a_file_written_just_now_is_hashed_again_even_when_its_time_stays_the_same() {
        let game = tempfile::tempdir().unwrap();
        let file = game.path().join("WTF/Account/ME/SavedVariables/Foo.lua");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let rewrite = |text: &str, time: std::time::SystemTime| {
            fs::write(&file, text).unwrap();
            fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        };
        let mut cache = HashCache::default();
        // Rewritten at the same size within one tick of the file system's clock: its time doesn't change.
        let now = std::time::SystemTime::now();
        rewrite("x = 1", now);
        let first = cache.piece_hash(game.path(), SETTINGS).unwrap();
        rewrite("x = 2", now);
        assert_ne!(cache.piece_hash(game.path(), SETTINGS).unwrap(), first);
        // A file written a while ago is remembered by its size and time.
        let old = now - Duration::from_secs(3600);
        rewrite("x = 3", old);
        let settled = cache.piece_hash(game.path(), SETTINGS).unwrap();
        rewrite("x = 4", old);
        assert_eq!(cache.piece_hash(game.path(), SETTINGS).unwrap(), settled);
    }

    #[test]
    fn a_cache_from_before_the_two_second_rule_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("Foo.lua");
        fs::write(&file, "x = 2").unwrap();
        let set_time = |time: std::time::SystemTime| fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        set_time(std::time::SystemTime::now() - Duration::from_secs(3600));
        // What an older build remembered of "x = 1", hashed just before it was written again at the same size and time.
        let path = tmp.path().join("hashes.json");
        let remembered = |version: u32| {
            let time = fs::metadata(&file).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let files = HashMap::from([("Foo.lua".to_string(), (5, time, "x = 1".to_string()))]);
            fs::write(&path, serde_json::to_vec(&HashCache { version, files, ..HashCache::default() }).unwrap()).unwrap();
            HashCache::load(&path).file_hash("Foo.lua", &file).unwrap()
        };
        assert_ne!(remembered(0), "x = 1");
        assert_eq!(remembered(CACHE_VERSION), "x = 1", "this build's cache is trusted");
        // Nor is what's remembered of a file written just now, whatever the cache's version.
        set_time(std::time::SystemTime::now());
        assert_ne!(remembered(CACHE_VERSION), "x = 1");
    }

    /// WoW starting while a settings file is written: that file, written beside its place, isn't renamed into it, nor
    /// are the files after it; the backup keeps what the ones before it replaced.
    #[test]
    fn a_settings_file_written_as_wow_started_is_not_put_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, game) = (tmp.path().join("source"), tmp.path().join("game"));
        let folder = "WTF/Account/ME/SavedVariables";
        let names = ["A.lua", "B.lua", "C.lua"];
        for (dir, text) in [(&source, "theirs"), (&game, "mine")] {
            fs::create_dir_all(dir.join(folder)).unwrap();
            for name in names {
                fs::write(dir.join(folder).join(name), text).unwrap();
            }
        }
        let piece = tmp.path().join("piece.zip");
        build(&source, SETTINGS, &piece).unwrap();
        let backup = tmp.path().join("backup.zip");
        let half_written = || fs::read_dir(game.join(folder)).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(PART));
        // The looks: before reading, before the first file, then after each file is written. The fourth, after the
        // second file, finds WoW started, with that file written and not yet in place.
        let looks = std::cell::Cell::new(0);
        let closed = || -> Result<()> {
            looks.set(looks.get() + 1);
            if looks.get() < 4 {
                return Ok(());
            }
            assert!(half_written(), "looked before the file was written");
            Err(GameStarted.into())
        };
        let limits = Limits { look_every: Duration::ZERO, ..LIMITS };
        let err = apply_within(&piece, &game, SETTINGS, &backup, &limits, &closed).unwrap_err();
        assert!(err.is::<GameStarted>(), "{err:#}");
        let texts: Vec<String> = names.iter().map(|n| fs::read_to_string(game.join(folder).join(n)).unwrap()).collect();
        assert_eq!(texts.iter().filter(|t| *t == "theirs").count(), 1, "{texts:?}");
        assert!(!half_written(), "a file was left beside its place");
        assert!(backup.exists(), "the backup keeps what the first file replaced");
    }

    /// A download never puts a folder beside one named alike but for case (only Linux can hold both).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_download_stops_where_a_folder_exists_in_other_letter_case() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        fs::create_dir_all(source.join("Interface/AddOns/Foo")).unwrap();
        fs::write(source.join("Interface/AddOns/Foo/Foo.toc"), "## Title: Foo").unwrap();
        let piece = tmp.path().join("piece.zip");
        build(&source, &addon_key("Foo"), &piece).unwrap();
        let backup = tmp.path().join("backup.zip");
        for twin in ["Interface/AddOns/foo", "interface/addons/foo", "Interface/addons"] {
            let game = tmp.path().join(format!("game-{}", twin.replace('/', "-")));
            fs::create_dir_all(game.join(twin)).unwrap();
            let err = apply(&piece, &game, &addon_key("Foo"), &backup).unwrap_err();
            assert!(err.to_string().contains("upper and lower case"), "{twin}: {err}");
            assert!(!game.join("Interface/AddOns/Foo").exists(), "{twin}: a second folder was made");
        }
        // With both spellings there, neither is touched: one is the folder left out (`game::addon_folders`).
        let game = tmp.path().join("game-both");
        for name in ["Foo", "foo"] {
            fs::create_dir_all(game.join("Interface/AddOns").join(name)).unwrap();
            fs::write(game.join("Interface/AddOns").join(name).join("mine.txt"), name).unwrap();
        }
        let err = apply(&piece, &game, &addon_key("Foo"), &backup).unwrap_err();
        assert!(err.to_string().contains("upper and lower case"), "{err}");
        for name in ["Foo", "foo"] {
            assert_eq!(fs::read_to_string(game.join("Interface/AddOns").join(name).join("mine.txt")).unwrap(), name);
        }
        // Where the names match, it goes in as always.
        let game = tmp.path().join("game");
        fs::create_dir_all(game.join("Interface/AddOns")).unwrap();
        apply(&piece, &game, &addon_key("Foo"), &backup).unwrap();
        assert!(game.join("Interface/AddOns/Foo/Foo.toc").is_file());
    }

    /// Settings go in file by file among the files there: a file, or a folder on its way, named alike but for case
    /// stops the download, and nothing is changed or made.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_settings_download_stops_where_a_file_exists_in_other_letter_case() {
        let tmp = tempfile::tempdir().unwrap();
        let rel = "WTF/Account/ME/SavedVariables/Addon.lua";
        let source = tmp.path().join("source");
        fs::create_dir_all(source.join(rel).parent().unwrap()).unwrap();
        fs::write(source.join(rel), "theirs").unwrap();
        let piece = tmp.path().join("piece.zip");
        build(&source, SETTINGS, &piece).unwrap();
        for mine in ["WTF/Account/ME/SavedVariables/addon.lua", "WTF/Account/ME/savedvariables/Addon.lua"] {
            let game = tmp.path().join(format!("game-{}", mine.replace('/', "-")));
            fs::create_dir_all(game.join(mine).parent().unwrap()).unwrap();
            fs::write(game.join(mine), "mine").unwrap();
            let err = apply(&piece, &game, SETTINGS, &tmp.path().join("backup.zip")).unwrap_err();
            assert!(err.to_string().contains("upper and lower case"), "{mine}: {err}");
            assert_eq!(fs::read_to_string(game.join(mine)).unwrap(), "mine");
            assert!(!game.join(rel).exists(), "{mine}: a second file was made");
        }
        // Two names linked to one file are two names all the same.
        let game = tmp.path().join("game-linked");
        let mine = game.join("WTF/Account/ME/SavedVariables/addon.lua");
        fs::create_dir_all(mine.parent().unwrap()).unwrap();
        fs::write(&mine, "mine").unwrap();
        fs::hard_link(&mine, game.join(rel)).unwrap();
        let err = apply(&piece, &game, SETTINGS, &tmp.path().join("backup.zip")).unwrap_err();
        assert!(err.to_string().contains("Keep only one of them"), "{err}");
        assert_eq!(fs::read_to_string(game.join(rel)).unwrap(), "mine");
    }

    /// A folder on the way that can't be listed might hold a twin: the download stops rather than take it for empty.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_download_stops_where_a_folder_cannot_be_listed() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        fs::create_dir_all(source.join("Interface/AddOns/Foo")).unwrap();
        fs::write(source.join("Interface/AddOns/Foo/Foo.toc"), "## Title: Foo").unwrap();
        let piece = tmp.path().join("piece.zip");
        build(&source, &addon_key("Foo"), &piece).unwrap();
        let addons = tmp.path().join("game/Interface/AddOns");
        fs::create_dir_all(&addons).unwrap();
        // Written to and passed through, but not listed.
        fs::set_permissions(&addons, fs::Permissions::from_mode(0o300)).unwrap();
        let listed = fs::read_dir(&addons).is_ok();
        let applied = apply(&piece, &tmp.path().join("game"), &addon_key("Foo"), &tmp.path().join("backup.zip"));
        fs::set_permissions(&addons, fs::Permissions::from_mode(0o755)).unwrap();
        // Run as root, everything can be listed: nothing to see.
        if listed {
            return;
        }
        let err = applied.unwrap_err();
        assert!(format!("{err:#}").contains("listing"), "{err:#}");
        assert!(!addons.join("Foo").exists());
    }

    /// A disk that ignores case (Windows, most Macs) finds one folder or file by either spelling: a download goes
    /// into it as always.
    #[test]
    fn a_download_goes_where_its_names_are_spelled_otherwise_on_a_disk_that_ignores_case() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("probe"), "").unwrap();
        if !tmp.path().join("PROBE").exists() {
            return;
        }
        let source = tmp.path().join("source");
        let sv = "WTF/Account/ME/SavedVariables/Addon.lua";
        fs::create_dir_all(source.join("Interface/AddOns/Foo")).unwrap();
        fs::write(source.join("Interface/AddOns/Foo/Foo.toc"), "## Title: Foo").unwrap();
        fs::create_dir_all(source.join(sv).parent().unwrap()).unwrap();
        fs::write(source.join(sv), "theirs").unwrap();
        let game = tmp.path().join("game");
        fs::create_dir_all(game.join("interface/addons/foo")).unwrap();
        fs::write(game.join("interface/addons/foo/old.lua"), "mine").unwrap();
        fs::create_dir_all(game.join("WTF/Account/ME/savedvariables")).unwrap();
        fs::write(game.join("WTF/Account/ME/savedvariables/addon.lua"), "mine").unwrap();
        for key in [addon_key("Foo"), SETTINGS.to_string()] {
            let piece = tmp.path().join("piece.zip");
            build(&source, &key, &piece).unwrap();
            apply(&piece, &game, &key, &tmp.path().join(format!("backup-{}.zip", key.replace(':', "_")))).unwrap();
        }
        assert!(game.join("Interface/AddOns/Foo/Foo.toc").is_file());
        assert!(!game.join("Interface/AddOns/Foo/old.lua").exists(), "the addon folder is replaced whole");
        assert_eq!(fs::read_to_string(game.join(sv)).unwrap(), "theirs");
    }

    /// A downloaded piece holding two names that differ only in case (from a Mac whose disk tells them apart) is refused.
    #[test]
    fn a_piece_holding_names_that_differ_only_in_case_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let game = tmp.path().join("game");
        fs::create_dir_all(game.join("Interface/AddOns")).unwrap();
        for names in [["Foo/Foo.lua", "Foo/foo.lua"], ["Foo/Data/a.lua", "Foo/data/b.lua"]] {
            let zip = tmp.path().join("piece.zip");
            let mut out = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
            for name in names {
                out.start_file(format!("Interface/AddOns/{name}"), SimpleFileOptions::default()).unwrap();
                out.write_all(b"x = 1").unwrap();
            }
            out.finish().unwrap();
            let err = apply(&zip, &game, &addon_key("Foo"), &tmp.path().join("backup.zip")).unwrap_err();
            assert!(err.to_string().contains("upper and lower case"), "{names:?}: {err}");
            assert!(!game.join("Interface/AddOns/Foo").exists(), "{names:?}");
        }
    }

    #[test]
    fn a_folder_inside_a_held_one_is_held_too() {
        let (outer, inner) = (Path::new("game").join("AddOns"), Path::new("game").join("AddOns").join("X"));
        assert!(overlaps(&outer, &inner) && overlaps(&inner, &outer) && overlaps(&outer, &outer));
        assert!(!overlaps(&outer, &Path::new("game").join("AddOnsOld")), "a name that starts the same is another folder");
    }

    #[test]
    fn a_thread_asking_for_a_folder_around_its_own_is_told_even_beside_another_threads() {
        // Another thread holds shared/a-other, this one shared/z-mine; this one then asks for shared, which holds
        // both. It's told at once, rather than waiting for itself behind the other thread's folder.
        let tmp = tempfile::TempDir::new().unwrap();
        let (taken, taken_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let other = {
            let dir = tmp.path().to_path_buf();
            std::thread::spawn(move || {
                let _held = Hold::folders(&dir, &["shared/a-other"]).unwrap();
                taken.send(()).unwrap();
                release_rx.recv().unwrap();
            })
        };
        taken_rx.recv().unwrap();
        let _mine = Hold::folders(tmp.path(), &["shared/z-mine"]).unwrap();
        // Should it wait after all, a Cancel after two seconds ends the wait instead of the test hanging.
        let request = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watchdog = request.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            watchdog.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let asked = crate::cancel::scope(&request, || Hold::folders(tmp.path(), &["shared"]).map(|_| ()));
        let refused = asked.unwrap_err();
        assert!(format!("{refused:#}").contains("already held by this thread"), "{refused:#}");
        release.send(()).unwrap();
        other.join().unwrap();
    }

    #[test]
    fn recovery_runs_only_with_its_own_folders_held() {
        let (mine, theirs) = (tempfile::TempDir::new().unwrap(), tempfile::TempDir::new().unwrap());
        let held = hold_for_reading(theirs.path()).unwrap();
        let refused = recover_interrupted(mine.path(), &held).unwrap_err();
        assert!(format!("{refused:#}").contains("is not held for its recovery"), "{refused:#}");
        drop(held);
        let held = hold_for_reading(mine.path()).unwrap();
        recover_interrupted(mine.path(), &held).unwrap();
    }

    #[test]
    fn a_thread_asking_again_for_what_it_holds_is_told_rather_than_left_waiting() {
        let tmp = tempfile::TempDir::new().unwrap();
        let held = hold_for_reading(tmp.path()).unwrap();
        let again = hold_for_reading(tmp.path()).map(|_| ()).unwrap_err();
        assert!(format!("{again:#}").contains("already held by this thread"), "{again:#}");
        drop(held);
        drop(hold_for_reading(tmp.path()).unwrap());
    }

    /// A flavour folder with one addon of `files` files of `size` bytes each, zipped as its piece.
    fn piece(files: usize, size: usize) -> (tempfile::TempDir, PathBuf, String) {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Interface").join("AddOns").join("Big");
        fs::create_dir_all(&dir).unwrap();
        for i in 0..files {
            fs::write(dir.join(format!("f{i}.lua")), vec![b'x'; size]).unwrap();
        }
        let zip = tmp.path().join("big.zip");
        let hash = build(tmp.path(), "addon:Big", &zip).unwrap();
        (tmp, zip, hash)
    }

    /// Bytes that read like a file until `bad`, where they fail as a disk (or another program holding the file) would.
    struct Failing {
        bytes: std::io::Cursor<Vec<u8>>,
        bad: std::ops::Range<u64>,
    }

    impl Read for Failing {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let at = self.bytes.position();
            if self.bad.contains(&at) || (at < self.bad.start && at + buf.len() as u64 > self.bad.start) {
                return Err(std::io::Error::other("the disk failed"));
            }
            self.bytes.read(buf)
        }
    }

    impl Seek for Failing {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.bytes.seek(pos)
        }
    }

    #[test]
    fn a_piece_this_computer_cant_read_isnt_taken_for_damaged() {
        // Files of noise, so the archive is mostly their bytes.
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("Interface").join("AddOns").join("Big");
        fs::create_dir_all(&dir).unwrap();
        let mut seed = 1u32;
        for i in 0..3 {
            let noise: Vec<u8> = (0..5000)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (seed >> 16) as u8
                })
                .collect();
            fs::write(dir.join(format!("f{i}.lua")), noise).unwrap();
        }
        let zip = tmp.path().join("big.zip");
        let hash = build(tmp.path(), "addon:Big", &zip).unwrap();
        let bytes = fs::read(&zip).unwrap();
        let end = bytes.len() as u64;
        let limits = Limits { files: 10, bytes: 1 << 20, ..LIMITS };
        let kind = |r: Result<()>| crate::errors::kind_of(&r.unwrap_err());

        // Failing inside the first file's bytes, or in the archive's index at its end: this computer's trouble.
        for bad in [1000..1100, end - 30..end] {
            let failing = Local(Failing { bytes: std::io::Cursor::new(bytes.clone()), bad: bad.clone() });
            let err = check(failing, "addon:Big", &hash, &limits).unwrap_err();
            assert_ne!(crate::errors::kind_of(&err), ErrorKind::Damaged, "failing at {bad:?}: {err:#}");
        }
        // The same bytes spoiled there: damaged.
        let mut spoiled = bytes.clone();
        spoiled[1050] ^= 0xff;
        assert_eq!(kind(check(Local(std::io::Cursor::new(spoiled)), "addon:Big", &hash, &limits)), ErrorKind::Damaged);
        check(Local(std::io::Cursor::new(bytes)), "addon:Big", &hash, &limits).unwrap();
    }

    #[test]
    fn the_hash_of_what_was_packed_is_the_scans_hash() {
        let (tmp, zip, hash) = piece(3, 10);
        assert_eq!(HashCache::default().piece_hash(tmp.path(), "addon:Big").unwrap(), Some(hash.clone()));
        verify(&zip, "addon:Big", &hash).unwrap();
    }

    #[test]
    fn a_piece_holding_too_much_is_refused() {
        let (tmp, zip, hash) = piece(3, 10);
        let kind = |r: Result<()>| crate::errors::kind_of(&r.unwrap_err());
        assert_eq!(kind(verify_within(&zip, "addon:Big", &hash, &Limits { files: 2, bytes: 1000, ..LIMITS })), ErrorKind::Damaged);
        assert_eq!(kind(verify_within(&zip, "addon:Big", &hash, &Limits { files: 10, bytes: 25, ..LIMITS })), ErrorKind::Damaged);
        verify_within(&zip, "addon:Big", &hash, &Limits { files: 3, bytes: 30, ..LIMITS }).unwrap();

        // Unpacking stops too, and the addon already there stays as it was.
        let backup = tmp.path().join("backup.zip");
        let err = apply_within(&zip, tmp.path(), "addon:Big", &backup, &Limits { files: 10, bytes: 25, ..LIMITS }, &|| Ok(())).unwrap_err();
        assert!(format!("{err:#}").contains("more than 25 bytes"), "{err:#}");
        assert_eq!(fs::read_dir(tmp.path().join("Interface").join("AddOns").join("Big")).unwrap().count(), 3);
        apply_within(&zip, tmp.path(), "addon:Big", &backup, &Limits { files: 3, bytes: 30, ..LIMITS }, &|| Ok(())).unwrap();
    }

    #[test]
    fn a_download_past_its_limit_is_told_apart_and_removed() {
        let mut record = crate::storage::Bounded::new(Vec::new(), 4);
        assert!(record.write_all(b"abcd").is_ok() && !record.over);
        assert!(record.write_all(b"e").is_err() && record.over);

        let tmp = tempfile::TempDir::new().unwrap();
        let dest = tmp.path().join("incoming.zip");
        let fill = |n: usize| move |to: &mut dyn Write| -> Result<()> { Ok(to.write_all(&vec![b'x'; n])?) };
        crate::storage::download_bounded(&dest, 4, fill(4)).unwrap();
        assert_eq!(fs::read(&dest).unwrap().len(), 4);
        let err = crate::storage::download_bounded(&dest, 4, fill(5)).unwrap_err();
        assert_eq!(crate::errors::kind_of(&err), ErrorKind::Damaged);
        assert!(!dest.exists(), "the partial download is deleted");
    }

    #[test]
    fn piece_names_stay_inside_the_game_folders() {
        for bad in ["addon:../x", "addon:..", "addon:.", "addon:", "addon:a/b", r"addon:a\b", "addon:C:x", "Interface", ""] {
            assert!(!is_key(bad), "{bad}");
        }
        // Names Windows keeps differently. As the last part of a path it drops a trailing dot or space, so
        // "addon:..." would be AddOns itself, "addon:.. " Interface and "addon:Big." the addon Big; device names and
        // some characters it refuses.
        for bad in ["addon:...", "addon:.. ", "addon:Big.", "addon:Big ", "addon:CON", "addon:com1.lua", "addon:a?b", "addon:a|b"] {
            assert!(!is_key(bad), "{bad}");
        }
        // Windows counts the superscript digits as digits too.
        for bad in ["addon:COM¹", "addon:lpt².txt", "addon:Com³.lua", "addon:LPT0"] {
            assert!(!is_key(bad), "{bad}");
        }
        assert!(is_key("settings") && is_key("addon:WeakAuras") && is_key("addon:!KalielsTracker") && is_key("addon:Big Wigs"));
        // Names that only start like a device are anyone's.
        assert!(is_key("addon:CompactRaid") && is_key("addon:COM10") && is_key("addon:LPT") && is_key("addon:Console"));
    }

    #[test]
    fn a_piece_holding_a_name_windows_would_change_is_refused() {
        // Windows would write "a." as "a", over the piece's own "a".
        let tmp = tempfile::TempDir::new().unwrap();
        let big = tmp.path().join("game").join("Interface").join("AddOns").join("Big");
        fs::create_dir_all(&big).unwrap();
        fs::write(big.join("Big.toc"), "## Title: Big").unwrap();
        let zip = tmp.path().join("piece.zip");
        let mut out = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
        for name in ["Interface/AddOns/Big/a", "Interface/AddOns/Big/a."] {
            out.start_file(name, SimpleFileOptions::default()).unwrap();
            out.write_all(name.as_bytes()).unwrap();
        }
        out.finish().unwrap();
        assert!(apply(&zip, &tmp.path().join("game"), "addon:Big", &tmp.path().join("backup.zip")).is_err());
        assert!(big.join("Big.toc").exists() && !big.join("a").exists(), "the addon is left as it was");
    }

    #[test]
    fn a_settings_download_never_writes_through_a_name_planted_beside_a_file() {
        // Before 0.6.6 each settings file was written through one known name beside it: a second name for
        // another file (a hard link, which needs no special rights) or a link planted there was written through.
        let tmp = tempfile::TempDir::new().unwrap();
        let game = tmp.path().join("game");
        let saved = game.join("WTF").join("Account").join("ME").join("SavedVariables");
        fs::create_dir_all(&saved).unwrap();
        let victim = tmp.path().join("victim.txt");
        fs::write(&victim, "precious").unwrap();
        fs::hard_link(&victim, saved.join("Hard.lua.hearthsync-part")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&victim, saved.join("Soft.lua.hearthsync-part")).unwrap();
        let zip = tmp.path().join("piece.zip");
        let mut out = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
        for name in ["Hard", "Soft"] {
            out.start_file(format!("WTF/Account/ME/SavedVariables/{name}.lua"), SimpleFileOptions::default()).unwrap();
            out.write_all(b"x = 1").unwrap();
        }
        out.finish().unwrap();

        apply(&zip, &game, SETTINGS, &tmp.path().join("backup.zip")).unwrap();

        assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
        assert_eq!(fs::read_to_string(saved.join("Hard.lua")).unwrap(), "x = 1");
        assert_eq!(fs::read_to_string(saved.join("Soft.lua")).unwrap(), "x = 1");
        // And a file a download left half-written is never synced.
        let listed: Vec<String> = files(&game, SETTINGS).unwrap().into_iter().map(|(rel, _)| rel).collect();
        assert_eq!(listed, ["WTF/Account/ME/SavedVariables/Hard.lua", "WTF/Account/ME/SavedVariables/Soft.lua"]);
    }

    #[test]
    fn a_piece_no_other_computer_would_take_isnt_built() {
        let tmp = tempfile::TempDir::new().unwrap();
        let game = tmp.path().join("game");
        let big = game.join("Interface").join("AddOns").join("Big");
        fs::create_dir_all(&big).unwrap();
        fs::write(big.join("a.lua"), "1234").unwrap();
        fs::write(big.join("b.lua"), "5678").unwrap();
        let out = tmp.path().join("piece.zip");
        // Too many files, too much unpacked, too much packed: each as a download would refuse it.
        for (limits, most) in [(Limits { files: 1, bytes: 100, ..LIMITS }, 1 << 20), (Limits { files: 2, bytes: 7, ..LIMITS }, 1 << 20), (LIMITS, 50)] {
            let err = build_within(&game, "addon:Big", &out, &limits, most).unwrap_err();
            assert!(format!("{err:#}").contains("Big is too large to sync"), "{err:#}");
            assert!(!out.exists() && !out.with_extension("part").exists(), "nothing left behind");
        }
        assert!(build_within(&game, "addon:Big", &out, &Limits { files: 2, bytes: 8, ..LIMITS }, 1 << 20).is_ok());
    }
}
