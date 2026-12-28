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

use crate::cancel;
use crate::errors::{ErrorKind, StorageError};
use crate::newfile;
use crate::storage::{self, Provider, Storage};
use crate::sync::{Head, HistoryLength, PieceCopy, Remote, SyncState};
use anyhow::{Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The storage itself: its root is the HearthSync folder (tests point it at a scratch folder).
pub struct FolderRemote(pub PathBuf);

/// The end of a file's name while it's being written; one a day old is what a write cut short left, and is cleared.
const TMP: &str = ".hearthsync-tmp";

/// The end of the name a folder found under a piece's name is moved aside to (`clear_squatter`).
const ASIDE: &str = ".hearthsync-aside";

/// Nothing in the HearthSync folder is a link: one there could send reads and writes anywhere on this computer,
/// so a folder or file that is one is refused as damaged. So is a check that couldn't be made: only "not there"
/// passes.
fn not_a_link(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => bail!(StorageError::new(
            ErrorKind::Damaged,
            format!("{} is a link, which HearthSync's storage never holds", path.display())
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(read_error(path, e)),
    }
}

/// Writes `name` in `dir` (`newfile::write`); what writes cut short left is cleared with the cleanup (`tidy`).
fn write_file(dir: &Path, name: &str, fill: impl FnOnce(&mut fs::File) -> Result<u64>) -> Result<u64> {
    newfile::write(dir, name, TMP, fill)
}

/// Clears a link or a folder under a piece's name: it isn't the piece (`list_pieces`), and would keep the piece from
/// being put there. A link goes (never what it leads to). A folder goes if it's empty, else it's moved aside, in one
/// step however much it holds, under a name nobody can guess ending in `ASIDE`: HearthSync doesn't delete what it
/// didn't write, so that's left for the user to remove.
fn clear_squatter(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        // A link to a folder goes as a folder on Windows.
        Ok(meta) if meta.file_type().is_symlink() => fs::remove_file(path).or_else(|_| fs::remove_dir(path))?,
        Ok(meta) if meta.is_dir() => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let aside = path.with_file_name(format!("{name}.{}{ASIDE}", newfile::unguessable()));
            fs::remove_dir(path).or_else(|_| fs::rename(path, aside))?
        }
        _ => {}
    }
    Ok(())
}

/// What tells a file from another put under its name since: its size and times, and its inode where there's one.
/// Pieces are only ever put in place as new files (`newfile::write`), made after the copy they replace.
fn identity(meta: &fs::Metadata) -> String {
    let nanos = |time: std::io::Result<std::time::SystemTime>| {
        time.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())
    };
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}", meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let inode = "";
    format!("{}:{}:{}:{inode}", meta.len(), nanos(meta.modified()), nanos(meta.created()))
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    write_file(dir, name, |file| {
        file.write_all(bytes)?;
        Ok(bytes.len() as u64)
    })
    .map(|_| ())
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

/// What a record file holds, read once and never past the record cap (one byte more shows it's over): a size looked
/// up first could change before the read. `None` when it isn't there.
fn read_capped(path: &Path) -> Result<Option<Vec<u8>>> {
    let Some(file) = open_file(path)? else {
        not_evicted(path)?;
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(storage::MAX_RECORD_BYTES + 1).read_to_end(&mut bytes).map_err(|e| read_error(path, e))?;
    Ok(Some(bytes))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    read_capped(path)?.map(|bytes| storage::parse_record(&path.display().to_string(), &bytes)).transpose()
}

/// The spare copies and earlier uploads in `dir`, within `limits` (`storage::read_records`); one that isn't a plain
/// file (a link, say) is skipped like any damaged record.
fn records(dir: &Path, limits: &storage::RecordLimits) -> Result<Vec<(String, SyncState)>> {
    let mut files = Vec::new();
    for path in entries(dir)? {
        let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // A spare copy iCloud moved off the Mac still holds on to its pieces: stop the cleanup for now.
        if file.starts_with('.') && file.ends_with(".json.icloud") {
            bail!(StorageError::new(ErrorKind::Busy, format!("{file} is still coming down from iCloud")));
        }
        files.push(file);
    }
    storage::read_records(&dir.display().to_string(), files, limits, |file| read_capped(&dir.join(file)))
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
/// leaving a file out (the cleanup would take it for gone), and so does a directory holding more than
/// `storage::MAX_LISTED`, which isn't listed to the end.
fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    entries_within(dir, storage::MAX_LISTED)
}

fn entries_within(dir: &Path, most: usize) -> Result<Vec<PathBuf>> {
    let list = match fs::read_dir(dir) {
        Ok(list) => list,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in list {
        if out.len() == most {
            bail!(storage::too_many(&dir.display().to_string()));
        }
        out.push(entry?.path());
    }
    Ok(out)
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
            // Only a plain file is a piece (iCloud's stub for one moved off the Mac included): a link or a folder under
            // a piece's name isn't, and mustn't keep the piece from being uploaded.
            .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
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
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<PieceCopy> {
        let src = self.dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        let Some(mut from) = open_file(&src)? else {
            not_evicted(&src)?;
            // The head can arrive before its pieces: wait for the sync program rather than calling it lost.
            bail!(StorageError::new(ErrorKind::Busy, format!("waiting for piece {hash} to sync into the directory")));
        };
        // The file opened is what's read, whatever is put under its name meanwhile.
        let copy = identity(&from.metadata().map_err(|e| read_error(&src, e))?);
        let n = storage::download_bounded(dest, storage::MAX_PIECE_BYTES, |to| {
            std::io::copy(&mut cancel::Reader(&mut from), to).map_err(|e| cancel::or_cancelled(read_error(&src, e)))
        })?;
        bytes(n, n);
        Ok(PieceCopy(Some(copy)))
    }
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let dir = self.made_dir(flavour, "pieces")?;
        let name = format!("{hash}.zip");
        clear_squatter(&dir.join(&name))?;
        let mut from = cancel::Reader(fs::File::open(src)?);
        let n = write_file(&dir, &name, |to| Ok(std::io::copy(&mut from, to)?)).map_err(cancel::or_cancelled)?;
        bytes(n, n);
        Ok(())
    }
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        let path = self.dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        // The piece (or what's under its name instead), and the stub iCloud left if it moved the piece off the Mac.
        remove_if_there(&icloud_stub(&path))?;
        clear_squatter(&path)?;
        remove_if_there(&path)
    }
    fn delete_damaged_piece(&self, flavour: &str, hash: &str, copy: &PieceCopy) -> Result<bool> {
        let path = self.dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        // Looked at just before the removal: a copy renamed into place in between is the window this leaves.
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() && copy.0.as_deref() == Some(identity(&meta).as_str()) => {
                remove_if_there(&path)?;
                Ok(true)
            }
            Ok(_) => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(read_error(&path, e)),
        }
    }
    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        write_atomic(&self.made_dir(flavour, "superseded")?, &format!("{name}.json"), &serde_json::to_vec(sync)?)
    }
    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        records(&self.dir(flavour, "superseded")?, &storage::HISTORY_LIMITS)
    }
    fn list_superseded_for_cleanup(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        records(&self.dir(flavour, "superseded")?, &storage::CLEANUP_LIMITS)
    }
    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()> {
        remove_if_there(&self.dir(flavour, "superseded")?.join(format!("{name}.json")))
    }
    fn tidy(&self, flavour: &str) {
        for sub in ["", "pieces", "superseded", "backup"] {
            if let Ok(dir) = self.dir(flavour, sub) {
                newfile::clear_leftovers(&dir, TMP, storage::MAX_LISTED);
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::kind_of;

    fn a_record() -> String {
        let map = BTreeMap::from([("settings".to_string(), "a".repeat(64))]);
        serde_json::json!({
            "machine": {"id": "id-PC", "name": "PC"}, "session_start": 1, "created_at": 2,
            "pieces": map, "hash": crate::pieces::sync_hash(&map),
        })
        .to_string()
    }

    #[test]
    fn a_folder_holding_more_than_the_cap_isnt_listed_to_the_end() {
        let tmp = tempfile::TempDir::new().unwrap();
        for i in 0..4 {
            fs::write(tmp.path().join(i.to_string()), "").unwrap();
        }
        assert_eq!(entries_within(tmp.path(), 4).unwrap().len(), 4);
        assert_eq!(kind_of(&entries_within(tmp.path(), 3).unwrap_err()), ErrorKind::Damaged);
    }

    #[test]
    fn more_records_than_history_ever_keeps_fails_the_listing() {
        let tmp = tempfile::TempDir::new().unwrap();
        for i in 0..3 {
            fs::write(tmp.path().join(format!("Mac-{i}.json")), a_record()).unwrap();
        }
        let size = a_record().len() as u64;
        let limits = |most, bytes| storage::RecordLimits { most, bytes, then: "" };
        assert_eq!(records(tmp.path(), &limits(3, 3 * size)).unwrap().len(), 3);
        // One record too many, or one byte too many in all: refused, not listed short.
        for (most, budget) in [(2, 3 * size), (3, 3 * size - 1)] {
            let err = records(tmp.path(), &limits(most, budget)).unwrap_err();
            assert_eq!(kind_of(&err), ErrorKind::Damaged, "{err:#}");
        }
    }

    #[test]
    fn a_record_that_isnt_a_plain_file_is_skipped_not_fatal() {
        // A folder here, as a link could be on the Mac: skipped like any damaged record, the rest still listed.
        let tmp = tempfile::TempDir::new().unwrap();
        fs::write(tmp.path().join("Mac-1.json"), a_record()).unwrap();
        fs::create_dir(tmp.path().join("Mac-2.json")).unwrap();
        let listed = records(tmp.path(), &storage::HISTORY_LIMITS).unwrap();
        assert_eq!(listed.into_iter().map(|(n, _)| n).collect::<Vec<_>>(), ["Mac-1"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_check_that_cant_be_made_isnt_taken_as_passed() {
        use std::os::unix::fs::PermissionsExt;
        // Root reads everything: nothing to show then.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let tmp = tempfile::TempDir::new().unwrap();
        let shut = tmp.path().join("shut");
        fs::create_dir(&shut).unwrap();
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
        let checked = not_a_link(&shut.join("pieces"));
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(checked.is_err());
        assert!(not_a_link(&shut.join("pieces")).is_ok(), "not there passes");
    }
}
