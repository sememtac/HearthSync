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

use crate::errors::{ErrorKind, StorageError, damaged};
use crate::storage::{self, Provider, Storage};
use crate::sync::{Head, HistoryLength, Remote, SyncState};
use anyhow::{Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The storage itself: its root is the HearthSync folder (tests point it at a scratch folder).
pub struct FolderRemote(pub PathBuf);

/// Writes beside the target and renames over it, so a sync program never picks up half a file.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("hearthsync-tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    if fs::metadata(path).is_ok_and(|m| m.len() > storage::MAX_RECORD_BYTES) {
        bail!(StorageError::new(ErrorKind::Damaged, format!("{} is too large to be HearthSync's", path.display())));
    }
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(serde_json::from_str(&text).map_err(|e| damaged(&path.display().to_string(), e))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            not_evicted(path)?;
            Ok(None)
        }
        Err(e) => Err(read_error(path, e)),
    }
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

/// The paths in a directory; none when it isn't there.
fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    match fs::read_dir(dir) {
        Ok(list) => Ok(list.filter_map(|e| e.ok().map(|e| e.path())).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

impl FolderRemote {
    /// Where `path`/`sub` is, without creating it: reads of a directory that isn't there find nothing. Fails when
    /// the chosen directory itself is gone (an unplugged share), so that isn't taken for empty storage.
    fn dir(&self, path: &str, sub: &str) -> Result<PathBuf> {
        if self.0.parent().is_some_and(|chosen| !chosen.is_dir()) {
            bail!(StorageError::new(ErrorKind::NotFound, format!("can't reach {}", self.0.display())));
        }
        Ok(path.split('/').fold(self.0.clone(), |p, part| p.join(part)).join(sub))
    }

    /// The same, created for writing.
    fn made_dir(&self, path: &str, sub: &str) -> Result<PathBuf> {
        let dir = self.dir(path, sub)?;
        fs::create_dir_all(&dir).map_err(|e| StorageError::new(ErrorKind::Other, format!("{}: {e}", dir.display())))?;
        Ok(dir)
    }
}

impl Remote for FolderRemote {
    fn head(&self, flavour: &str) -> Result<Head> {
        Ok(read_json(&self.dir(flavour, "")?.join("head.json"))?.unwrap_or_default())
    }
    fn put_head(&self, flavour: &str, head: &Head) -> Result<()> {
        write_atomic(&self.made_dir(flavour, "")?.join("head.json"), &serde_json::to_vec_pretty(head)?)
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
            .filter_map(|p| Some((piece_hash(&p.file_name()?.to_string_lossy())?.to_string(), fs::metadata(p).ok()?.len())))
            .collect())
    }
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let src = self.dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        if !src.exists() {
            not_evicted(&src)?;
            // The head can arrive before its pieces: wait for the sync program rather than calling it lost.
            bail!(StorageError::new(ErrorKind::Busy, format!("waiting for piece {hash} to sync into the directory")));
        }
        let n = storage::download_bounded(dest, storage::MAX_PIECE_BYTES, |to| {
            let mut from = fs::File::open(&src).map_err(|e| read_error(&src, e))?;
            std::io::copy(&mut from, to).map_err(|e| read_error(&src, e))
        })?;
        bytes(n, n);
        Ok(())
    }
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let dest = self.made_dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        let tmp = dest.with_extension("hearthsync-tmp");
        let n = fs::copy(src, &tmp)?;
        fs::rename(&tmp, &dest)?;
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
        write_atomic(&self.made_dir(flavour, "superseded")?.join(format!("{name}.json")), &serde_json::to_vec(sync)?)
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
        write_atomic(&self.made_dir(flavour, "backup")?.join("backup.json"), &serde_json::to_vec_pretty(backup)?)
    }
    fn delete_backup(&self, flavour: &str) -> Result<()> {
        remove_if_there(&self.dir(flavour, "backup")?.join("backup.json"))
    }
    fn get_history_length(&self, flavour: &str) -> Result<Option<HistoryLength>> {
        read_json(&self.dir(flavour, "")?.join("history.json"))
    }
    fn put_history_length(&self, flavour: &str, length: &HistoryLength) -> Result<()> {
        write_atomic(&self.made_dir(flavour, "")?.join("history.json"), &serde_json::to_vec_pretty(length)?)
    }
}

impl Storage for FolderRemote {
    fn location(&self) -> Result<String> {
        Ok(self.0.display().to_string())
    }

    fn delete_flavour(&self, flavour: &str) -> Result<()> {
        match fs::remove_dir_all(self.0.join(flavour)) {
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
