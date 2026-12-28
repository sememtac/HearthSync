//! A folder as storage: any folder another program keeps in sync between computers (iCloud Drive, the
//! Dropbox, OneDrive or Google Drive desktop apps, Syncthing, a NAS share). HearthSync keeps its files in a
//! "HearthSync" folder inside it, in the same layout as the online providers:
//!
//! ```text
//! <folder>/HearthSync/_forever_/head.json, superseded/, pieces/, backup/
//! ```
//!
//! Sync programs copy files whenever they see them change and make "conflict copies" when two computers
//! write the same file, so every file is written beside its target and renamed into place in one step, and
//! names that aren't HearthSync's own (conflict copies, temporary files) are ignored. Those programs sync
//! with a delay, so two computers can briefly both think they hold the settings; online providers don't have
//! that gap. The delay also means a head can arrive before its pieces: a piece that isn't there yet, or a
//! file iCloud has moved off the Mac, is "busy" and the sync tries again later, quietly.
//!
//! Other computers and their sync programs write in that folder too, so nothing in it is taken on trust: a link
//! there (planted, or carried over by a sync program) is refused rather than followed, records are read through a
//! size cap, and files are only ever written as new ones, under names nobody can guess, then renamed into place.

use crate::errors::{ErrorKind, StorageError, damaged};
use crate::storage::{self, Provider, Storage};
use crate::sync::{Head, HistoryLength, Remote, SyncState};
use anyhow::{Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// The storage itself: its root is the HearthSync folder (tests point it at a scratch folder).
pub struct FolderRemote(pub PathBuf);

/// The end of a file's name while it's being written. One a day old is what a write cut short left (a crash, a
/// computer turned off) and is cleared.
const TMP: &str = ".hearthsync-tmp";

/// Nothing in the HearthSync folder is a link: one there could send reads and writes anywhere on this computer,
/// so a folder or file that is one is refused as damaged.
fn not_a_link(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => bail!(StorageError::new(
            ErrorKind::Damaged,
            format!("{} is a link, which HearthSync's storage never holds", path.display())
        )),
        _ => Ok(()),
    }
}

/// 32 hex digits nobody else can guess: the standard library seeds each `RandomState` from the system's random
/// source.
fn unguessable() -> String {
    use std::hash::{BuildHasher, Hasher};
    let state = std::collections::hash_map::RandomState::new();
    let half = |n: u64| {
        let mut hasher = state.build_hasher();
        hasher.write_u64(n);
        hasher.finish()
    };
    format!("{:016x}{:016x}", half(0), half(1))
}

/// Writes `name` in `dir` through `fill`: into a new file beside it, under a name nobody can guess that mustn't
/// exist yet (so nothing planted under a known name, like a link, catches the write), then renamed over it in one
/// step, so a sync program never picks up half a file.
fn write_new(dir: &Path, name: &str, fill: impl FnOnce(&mut fs::File) -> std::io::Result<u64>) -> Result<u64> {
    clear_leftovers(dir);
    let tmp = dir.join(format!("{name}.{}{TMP}", unguessable()));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let written = fill(&mut file);
    drop(file);
    match written.and_then(|n| fs::rename(&tmp, dir.join(name)).map(|()| n)) {
        Ok(n) => Ok(n),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e.into())
        }
    }
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    write_new(dir, name, |file| file.write_all(bytes).map(|()| bytes.len() as u64)).map(|_| ())
}

/// Removes the day-old leftovers of writes in `dir` (plain files only, never a link).
fn clear_leftovers(dir: &Path) {
    let (Ok(list), Some(day_ago)) = (fs::read_dir(dir), SystemTime::now().checked_sub(Duration::from_secs(86_400))) else {
        return;
    };
    for path in list.flatten().map(|e| e.path()) {
        let leftover = path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(TMP));
        if leftover && fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|t| t < day_ago)) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Opens a file of the storage for reading; `None` when it isn't there. Only a plain file is opened, never
/// through a link: one could point HearthSync at another file on this computer, a device that never ends, or a
/// pipe that never answers.
fn open_file(path: &Path) -> Result<Option<fs::File>> {
    let refused = || StorageError::new(ErrorKind::Damaged, format!("{} isn't a plain file, as HearthSync's are", path.display()));
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => bail!(refused()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(read_error(path, e)),
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    // On the Mac the check and the open are one step: a link put there in between fails to open.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => bail!(refused()),
        Err(e) => return Err(read_error(path, e)),
    };
    if !file.metadata().map_err(|e| read_error(path, e))?.is_file() {
        bail!(refused());
    }
    Ok(Some(file))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let Some(file) = open_file(path)? else {
        not_evicted(path)?;
        return Ok(None);
    };
    // Read once, through the cap: a size looked up first could change before the read.
    let mut bytes = Vec::new();
    file.take(storage::MAX_RECORD_BYTES + 1).read_to_end(&mut bytes).map_err(|e| read_error(path, e))?;
    if bytes.len() as u64 > storage::MAX_RECORD_BYTES {
        bail!(StorageError::new(ErrorKind::Damaged, format!("{} is too large to be HearthSync's", path.display())));
    }
    Ok(Some(serde_json::from_slice(&bytes).map_err(|e| damaged(&path.display().to_string(), e))?))
}

/// The stub macOS (before 14) leaves in place of a file iCloud moved off the Mac: ".name.icloud".
fn icloud_stub(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.icloud"))
}

/// A missing file that iCloud only moved off the Mac isn't missing: asks for it back and fails as busy, so it's
/// read again later instead of being taken as "nothing synced yet".
fn not_evicted(path: &Path) -> Result<()> {
    if !icloud_stub(path).exists() {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("brctl").arg("download").arg(path).status();
    bail!(StorageError::new(ErrorKind::Busy, format!("{} is still coming down from iCloud", path.display())))
}

/// Reading a cloud-only file fails when its sync program can't fetch it (offline, not running); that's
/// worth retrying, unlike a real read error. Windows reports those as its cloud-file errors (358 to 405).
fn read_error(path: &Path, e: std::io::Error) -> anyhow::Error {
    let kind = match e.raw_os_error() {
        Some(358..=405) if cfg!(windows) => ErrorKind::Offline,
        _ => ErrorKind::Other,
    };
    StorageError::new(kind, format!("reading {}: {e}", path.display())).into()
}

/// A piece's hash from its file name, counting iCloud's stub for a piece moved off the Mac
/// (".<hash>.zip.icloud") as the piece.
fn piece_hash(name: &str) -> Option<&str> {
    storage::piece_hash(name.strip_prefix('.').and_then(|n| n.strip_suffix(".icloud")).unwrap_or(name))
}

/// Deletes a file; fine when it's already gone.
fn remove_if_there(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// The paths in a directory; none when it isn't there. One that can't be read fails the listing, rather than
/// leaving a file out (the cleanup would take it for gone).
fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    match fs::read_dir(dir) {
        Ok(list) => Ok(list.map(|e| e.map(|e| e.path())).collect::<std::io::Result<_>>()?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

impl FolderRemote {
    /// Where `path`/`sub` is, without creating it: reads of a directory that isn't there find nothing. Fails when
    /// the chosen directory itself is gone (an unplugged share), so that isn't taken for empty storage, and when a
    /// folder on the way, from the HearthSync folder down, is a link.
    fn dir(&self, path: &str, sub: &str) -> Result<PathBuf> {
        if self.0.parent().is_some_and(|chosen| !chosen.is_dir()) {
            bail!(StorageError::new(ErrorKind::NotFound, format!("can't reach {}", self.0.display())));
        }
        let mut dir = self.0.clone();
        not_a_link(&dir)?;
        for part in path.split('/').chain([sub]).filter(|p| !p.is_empty()) {
            dir.push(part);
            not_a_link(&dir)?;
        }
        Ok(dir)
    }

    /// The same, created for writing: a folder at a time, each checked once it's there (`create_dir_all` would
    /// follow a link).
    fn made_dir(&self, path: &str, sub: &str) -> Result<PathBuf> {
        let dir = self.dir(path, sub)?;
        let mut parts: Vec<&Path> = dir.ancestors().take_while(|a| a.starts_with(&self.0)).collect();
        parts.reverse();
        for part in parts {
            match fs::create_dir(part) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                    bail!(StorageError::new(ErrorKind::Other, format!("{}: {e}", part.display())))
                }
                _ => not_a_link(part)?,
            }
        }
        Ok(dir)
    }
}

impl Remote for FolderRemote {
    fn head(&self, flavour: &str) -> Result<Head> {
        Ok(read_json(&self.dir(flavour, "")?.join("head.json"))?.unwrap_or_default())
    }
    fn put_head(&self, flavour: &str, head: &Head) -> Result<()> {
        write_atomic(&self.made_dir(flavour, "")?, "head.json", &serde_json::to_vec_pretty(head)?)
    }
    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>> {
        Ok(entries(&self.dir(flavour, "pieces")?)?
            .iter()
            .filter_map(|p| piece_hash(&p.file_name()?.to_string_lossy()).map(str::to_string))
            .collect())
    }
    fn piece_sizes(&self, flavour: &str) -> Result<BTreeMap<String, u64>> {
        Ok(entries(&self.dir(flavour, "pieces")?)?
            .iter()
            // A link's size would be what it points to: only plain files count.
            .filter_map(|p| {
                let meta = fs::symlink_metadata(p).ok().filter(|m| m.is_file())?;
                Some((piece_hash(&p.file_name()?.to_string_lossy())?.to_string(), meta.len()))
            })
            .collect())
    }
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let src = self.dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        let Some(mut from) = open_file(&src)? else {
            not_evicted(&src)?;
            // The head can arrive before its pieces: wait for the sync program rather than calling it lost.
            bail!(StorageError::new(ErrorKind::Busy, format!("waiting for piece {hash} to sync into the directory")));
        };
        let n = storage::download_bounded(dest, storage::MAX_PIECE_BYTES, |to| {
            std::io::copy(&mut from, to).map_err(|e| read_error(&src, e))
        })?;
        bytes(n, n);
        Ok(())
    }
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let mut from = fs::File::open(src)?;
        let n = write_new(&self.made_dir(flavour, "pieces")?, &format!("{hash}.zip"), |to| std::io::copy(&mut from, to))?;
        bytes(n, n);
        Ok(())
    }
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        let path = self.dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        // The piece, and the stub iCloud left if it moved the piece off the Mac.
        remove_if_there(&icloud_stub(&path))?;
        remove_if_there(&path)
    }
    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        write_atomic(&self.made_dir(flavour, "superseded")?, &format!("{name}.json"), &serde_json::to_vec(sync)?)
    }
    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        let mut out = Vec::new();
        for path in entries(&self.dir(flavour, "superseded")?)? {
            let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            // A spare copy iCloud moved off the Mac still holds on to its pieces: stop the cleanup for now.
            if file.starts_with('.') && file.ends_with(".json.icloud") {
                bail!(StorageError::new(ErrorKind::Busy, format!("{file} is still coming down from iCloud")));
            }
            let Some(name) = file.strip_suffix(".json") else { continue };
            if let Some(sync) = storage::skip_damaged(read_json::<SyncState>(&path))? {
                out.push((name.to_string(), sync));
            }
        }
        Ok(out)
    }
    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()> {
        remove_if_there(&self.dir(flavour, "superseded")?.join(format!("{name}.json")))
    }
    fn get_backup(&self, flavour: &str) -> Result<Option<SyncState>> {
        read_json(&self.dir(flavour, "backup")?.join("backup.json"))
    }
    fn put_backup(&self, flavour: &str, backup: &SyncState) -> Result<()> {
        write_atomic(&self.made_dir(flavour, "backup")?, "backup.json", &serde_json::to_vec_pretty(backup)?)
    }
    fn delete_backup(&self, flavour: &str) -> Result<()> {
        remove_if_there(&self.dir(flavour, "backup")?.join("backup.json"))
    }
    fn get_history_length(&self, flavour: &str) -> Result<Option<HistoryLength>> {
        read_json(&self.dir(flavour, "")?.join("history.json"))
    }
    fn put_history_length(&self, flavour: &str, length: &HistoryLength) -> Result<()> {
        write_atomic(&self.made_dir(flavour, "")?, "history.json", &serde_json::to_vec_pretty(length)?)
    }
}

impl Storage for FolderRemote {
    fn location(&self) -> Result<String> {
        Ok(self.0.display().to_string())
    }

    fn delete_flavour(&self, flavour: &str) -> Result<()> {
        // Not through a linked HearthSync folder, where it would delete a folder elsewhere.
        match fs::remove_dir_all(self.dir(flavour, "")?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Opens the folder in Explorer or Finder.
    fn location_url(&self) -> Result<Option<String>> {
        fs::create_dir_all(&self.0)?;
        Ok(Some(self.0.display().to_string()))
    }
}

/// The synced-folder provider: no sign-in, just a folder the user picks.
pub struct SyncedFolder {
    folder: Option<PathBuf>,
}

impl SyncedFolder {
    /// `folder` is the synced folder the user chose; HearthSync works in a "HearthSync" folder inside it.
    pub fn new(folder: Option<PathBuf>) -> SyncedFolder {
        SyncedFolder { folder }
    }
}

impl Provider for SyncedFolder {
    fn id(&self) -> &'static str {
        "folder"
    }

    fn name(&self) -> &'static str {
        "Shared Directory"
    }

    fn unavailable(&self) -> Option<String> {
        match &self.folder {
            None => Some("choose a directory".into()),
            // A network share that's offline or not mounted looks the same as a missing folder.
            Some(folder) if !folder.is_dir() => Some(format!("can't reach {}", folder.display())),
            Some(_) => None,
        }
    }

    fn needs_sign_in(&self) -> bool {
        false
    }

    fn place(&self) -> String {
        "in directory".into()
    }

    fn signed_in(&self) -> bool {
        self.unavailable().is_none()
    }

    fn sign_in(&self) -> Result<()> {
        Ok(())
    }

    fn sign_out(&self) -> Result<()> {
        Ok(())
    }

    fn storage(&self) -> Result<Arc<dyn Storage>> {
        if let Some(reason) = self.unavailable() {
            bail!(reason);
        }
        Ok(Arc::new(FolderRemote(self.folder.clone().unwrap().join("HearthSync"))))
    }
}

/// The iCloud Drive directory on this computer, if iCloud Drive is set up: iCloud for Windows' or the Mac's.
pub fn icloud_dir() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?);
    [home.join("iCloudDrive"), home.join("Library/Mobile Documents/com~apple~CloudDocs")].into_iter().find(|p| p.is_dir())
}
