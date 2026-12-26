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
use crate::storage::{Provider, Storage};
use crate::sync::{Head, Remote, SyncState};
use anyhow::{Result, bail};
use std::collections::BTreeSet;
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

/// A piece's file name is its 64-character hash; anything else in the folder is someone else's. iCloud's
/// stub for a piece moved off the Mac (".<hash>.zip.icloud") counts as the piece.
fn piece_hash(name: &str) -> Option<&str> {
    let name = name.strip_prefix('.').and_then(|n| n.strip_suffix(".icloud")).unwrap_or(name);
    let hash = name.strip_suffix(".zip")?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

impl FolderRemote {
    fn dir(&self, path: &str, sub: &str) -> Result<PathBuf> {
        let dir = path.split('/').fold(self.0.clone(), |p, part| p.join(part)).join(sub);
        fs::create_dir_all(&dir).map_err(|e| {
            let kind = if self.0.exists() { ErrorKind::Other } else { ErrorKind::NotFound };
            StorageError::new(kind, format!("{}: {e}", dir.display()))
        })?;
        Ok(dir)
    }
}

impl Remote for FolderRemote {
    fn head(&self, flavour: &str) -> Result<Head> {
        Ok(read_json(&self.dir(flavour, "")?.join("head.json"))?.unwrap_or_default())
    }
    fn put_head(&self, flavour: &str, head: &Head) -> Result<()> {
        write_atomic(&self.dir(flavour, "")?.join("head.json"), &serde_json::to_vec_pretty(head)?)
    }
    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>> {
        Ok(fs::read_dir(self.dir(flavour, "pieces")?)?
            .filter_map(|e| e.ok())
            .filter_map(|e| piece_hash(&e.file_name().to_string_lossy()).map(str::to_string))
            .collect())
    }
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let src = self.dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        if !src.exists() {
            not_evicted(&src)?;
            // The head can arrive before its pieces: wait for the sync program rather than calling it lost.
            bail!(StorageError::new(ErrorKind::Busy, format!("waiting for piece {hash} to sync into the directory")));
        }
        let n = fs::copy(&src, dest).map_err(|e| read_error(&src, e))?;
        bytes(n, n);
        Ok(())
    }
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let dest = self.dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        let tmp = dest.with_extension("hearthsync-tmp");
        let n = fs::copy(src, &tmp)?;
        fs::rename(&tmp, &dest)?;
        bytes(n, n);
        Ok(())
    }
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        let path = self.dir(flavour, "pieces")?.join(format!("{hash}.zip"));
        // The piece, or the stub iCloud left when it moved the piece off the Mac.
        for file in [icloud_stub(&path), path] {
            match fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }
    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        write_atomic(&self.dir(flavour, "superseded")?.join(format!("{name}.json")), &serde_json::to_vec(sync)?)
    }
    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.dir(flavour, "superseded")?)? {
            let path = entry?.path();
            let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            // A spare copy iCloud moved off the Mac still holds on to its pieces: stop the cleanup for now.
            if file.starts_with('.') && file.ends_with(".json.icloud") {
                bail!(StorageError::new(ErrorKind::Busy, format!("{file} is still coming down from iCloud")));
            }
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let Some(name) = path.file_stem().map(|n| n.to_string_lossy().into_owned()) else { continue };
            // A damaged spare copy is skipped rather than blocking the cleanup; any other failure stops it, so
            // a copy that merely couldn't be read doesn't lose its pieces.
            match read_json::<SyncState>(&path) {
                Ok(Some(sync)) => out.push((name, sync)),
                Ok(None) => {}
                Err(e) if crate::errors::kind_of(&e) == ErrorKind::Damaged => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()> {
        match fs::remove_file(self.dir(flavour, "superseded")?.join(format!("{name}.json"))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
    fn get_backup(&self, flavour: &str) -> Result<Option<SyncState>> {
        read_json(&self.dir(flavour, "backup")?.join("backup.json"))
    }
    fn put_backup(&self, flavour: &str, backup: &SyncState) -> Result<()> {
        write_atomic(&self.dir(flavour, "backup")?.join("backup.json"), &serde_json::to_vec_pretty(backup)?)
    }
    fn delete_backup(&self, flavour: &str) -> Result<()> {
        match fs::remove_file(self.dir(flavour, "backup")?.join("backup.json")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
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

/// Synced folders found on this computer, as (label, path), for the window to suggest.
pub fn suggestions() -> Vec<(String, PathBuf)> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut add = |label: &str, path: PathBuf| {
        if path.is_dir() && !out.iter().any(|(_, p)| *p == path) {
            out.push((label.to_string(), path));
        }
    };
    if let Some(home) = &home {
        add("iCloud Drive", home.join("iCloudDrive"));
        add("iCloud Drive", home.join("Library/Mobile Documents/com~apple~CloudDocs"));
        add("Dropbox", home.join("Dropbox"));
        // macOS File Provider folders: ~/Library/CloudStorage/OneDrive-Personal, Dropbox, GoogleDrive-<account>.
        if let Ok(entries) = fs::read_dir(home.join("Library/CloudStorage")) {
            for entry in entries.filter_map(|e| e.ok()) {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("OneDrive") {
                    add("OneDrive", entry.path());
                } else if name.starts_with("Dropbox") {
                    add("Dropbox", entry.path());
                } else if name.starts_with("GoogleDrive") {
                    add("Google Drive (desktop app)", entry.path().join("My Drive"));
                }
            }
        }
    }
    for var in ["OneDrive", "OneDriveConsumer"] {
        if let Some(path) = std::env::var_os(var) {
            add("OneDrive", PathBuf::from(path));
        }
    }
    #[cfg(windows)]
    for letter in b'D'..=b'Z' {
        add("Google Drive (desktop app)", PathBuf::from(format!("{}:\\My Drive", letter as char)));
    }
    out
}
