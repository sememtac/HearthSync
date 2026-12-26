//! HearthSync's layout written once over four file operations, for providers that address files by path
//! (OneDrive, Dropbox): a provider implements `FileStore`, and `Layout` turns it into the `Storage` the sync
//! engine works with.
//!
//! ```text
//! <flavour>/head.json, <flavour>/superseded/<name>.json, <flavour>/pieces/<hash>.zip, <flavour>/backup/backup.json
//! ```

use anyhow::Result;
use crate::http;
use hearthsync_core::errors::{ErrorKind, damaged, kind_of};
use hearthsync_core::storage::Storage;
use hearthsync_core::sync::{Head, Remote, SyncState};
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

/// Opens the data to upload; called again when an upload starts over.
pub type Open<'a> = dyn Fn() -> Result<Box<dyn Read + 'a>> + 'a;

/// What a path-addressed provider offers. Paths are relative to the app's folder, with "/" between parts.
pub trait FileStore: Send + Sync {
    /// Copies the file into `dest`, reporting `bytes(done, total)`; false when there's no such file. One
    /// attempt: `Layout` retries with a fresh `dest`, so a broken download never leaves bytes behind.
    fn read(&self, path: &str, dest: &mut dyn Write, bytes: &dyn Fn(u64, u64)) -> Result<bool>;
    /// Creates or replaces the file (making folders as needed) from `open`, `len` bytes long.
    fn write(&self, path: &str, len: u64, open: &Open<'_>, bytes: &dyn Fn(u64, u64)) -> Result<()>;
    /// The names directly inside a folder; empty when the folder isn't there.
    fn list(&self, dir: &str) -> Result<Vec<String>>;
    /// Deletes the file or folder (with everything in it); fine when it's already gone.
    fn delete(&self, path: &str) -> Result<()>;
    /// Where the files are, as people know it ("Apps/HearthSync").
    fn location(&self) -> Result<String>;
    /// A web page showing the folder, if any.
    fn location_url(&self) -> Result<Option<String>>;
}

pub struct Layout<F>(pub F);

fn quiet(_: u64, _: u64) {}

impl<F: FileStore> Layout<F> {
    fn read_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        let data = http::retry(&[ErrorKind::Offline], || {
            let mut data = Vec::new();
            Ok(self.0.read(path, &mut data, &quiet)?.then_some(data))
        })?;
        let Some(data) = data else { return Ok(None) };
        Ok(Some(serde_json::from_slice(&data).map_err(|e| damaged(path, e))?))
    }

    fn write_json(&self, path: &str, data: Vec<u8>) -> Result<()> {
        let len = data.len() as u64;
        let open = move || -> Result<Box<dyn Read + '_>> { Ok(Box::new(std::io::Cursor::new(data.clone()))) };
        self.0.write(path, len, &open, &quiet)
    }
}

/// A piece's file name is its 64-character hash; anything else in the folder is someone else's.
fn piece_hash(name: &str) -> Option<&str> {
    let hash = name.strip_suffix(".zip")?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

impl<F: FileStore> Remote for Layout<F> {
    fn head(&self, flavour: &str) -> Result<Head> {
        Ok(self.read_json(&format!("{flavour}/head.json"))?.unwrap_or_default())
    }
    fn put_head(&self, flavour: &str, head: &Head) -> Result<()> {
        self.write_json(&format!("{flavour}/head.json"), serde_json::to_vec_pretty(head)?)
    }
    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>> {
        Ok(self.0.list(&format!("{flavour}/pieces"))?.iter().filter_map(|n| piece_hash(n).map(str::to_string)).collect())
    }
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let path = format!("{flavour}/pieces/{hash}.zip");
        let found = http::retry(&[ErrorKind::Offline], || {
            let mut file = fs::File::create(dest)?;
            self.0.read(&path, &mut file, bytes)
        })?;
        if !found {
            anyhow::bail!(hearthsync_core::errors::StorageError::new(
                hearthsync_core::errors::ErrorKind::NotFound,
                format!("piece {hash} is missing"),
            ));
        }
        Ok(())
    }
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let len = fs::metadata(src)?.len();
        let open = || -> Result<Box<dyn Read + '_>> { Ok(Box::new(fs::File::open(src)?)) };
        self.0.write(&format!("{flavour}/pieces/{hash}.zip"), len, &open, bytes)
    }
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        self.0.delete(&format!("{flavour}/pieces/{hash}.zip"))
    }
    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        self.write_json(&format!("{flavour}/superseded/{name}.json"), serde_json::to_vec(sync)?)
    }
    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        let mut out = Vec::new();
        for file in self.0.list(&format!("{flavour}/superseded"))? {
            let Some(name) = file.strip_suffix(".json") else { continue };
            // A damaged spare copy is skipped rather than blocking the cleanup; any other failure (offline,
            // busy) stops it, so a copy that merely couldn't be read doesn't lose its pieces.
            match self.read_json::<SyncState>(&format!("{flavour}/superseded/{file}")) {
                Ok(Some(sync)) => out.push((name.to_string(), sync)),
                Ok(None) => {}
                Err(e) if kind_of(&e) == ErrorKind::Damaged => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()> {
        self.0.delete(&format!("{flavour}/superseded/{name}.json"))
    }
    fn get_backup(&self, flavour: &str) -> Result<Option<SyncState>> {
        self.read_json(&format!("{flavour}/backup/backup.json"))
    }
    fn put_backup(&self, flavour: &str, backup: &SyncState) -> Result<()> {
        self.write_json(&format!("{flavour}/backup/backup.json"), serde_json::to_vec_pretty(backup)?)
    }
    fn delete_backup(&self, flavour: &str) -> Result<()> {
        self.0.delete(&format!("{flavour}/backup/backup.json"))
    }
}

impl<F: FileStore> Storage for Layout<F> {
    fn location(&self) -> Result<String> {
        self.0.location()
    }
    fn location_url(&self) -> Result<Option<String>> {
        self.0.location_url()
    }
    fn delete_flavour(&self, flavour: &str) -> Result<()> {
        self.0.delete(flavour)
    }
}
