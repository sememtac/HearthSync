//! HearthSync's layout written once over four file operations, for providers that address files by path
//! (OneDrive, Dropbox): a provider implements `FileStore`, and `Layout` turns it into the `Storage` the sync
//! engine works with.
//!
//! ```text
//! <flavour>/head.json, <flavour>/superseded/<name>.json, <flavour>/pieces/<hash>.zip, <flavour>/backup/backup.json,
//! <flavour>/history.json
//! ```

use anyhow::Result;
use crate::http;
use hearthsync_core::errors::{ErrorKind, StorageError, damaged};
use hearthsync_core::storage::{Capped, MAX_RECORD_BYTES, Storage, piece_hash, skip_damaged};
use hearthsync_core::sync::{Head, HistoryLength, Remote, SyncState};
use std::collections::{BTreeMap, BTreeSet};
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
    fn list(&self, dir: &str) -> Result<Vec<String>> {
        Ok(self.list_sized(dir)?.into_iter().map(|(name, _)| name).collect())
    }
    /// The same, with each file's size where the storage gives one.
    fn list_sized(&self, dir: &str) -> Result<Vec<(String, Option<u64>)>>;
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
            let mut data = Capped::new(MAX_RECORD_BYTES);
            match self.0.read(path, &mut data, &quiet) {
                Err(_) if data.over => Err(StorageError::new(ErrorKind::Damaged, format!("{path} is too large to be HearthSync's")).into()),
                found => Ok(found?.then_some(data.bytes)),
            }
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
    fn piece_sizes(&self, flavour: &str) -> Result<BTreeMap<String, u64>> {
        let listed = self.0.list_sized(&format!("{flavour}/pieces"))?;
        Ok(listed.into_iter().filter_map(|(name, size)| Some((piece_hash(&name)?.to_string(), size?))).collect())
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
            if let Some(sync) = skip_damaged(self.read_json::<SyncState>(&format!("{flavour}/superseded/{file}")))? {
                out.push((name.to_string(), sync));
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
    fn get_history_length(&self, flavour: &str) -> Result<Option<HistoryLength>> {
        self.read_json(&format!("{flavour}/history.json"))
    }
    fn put_history_length(&self, flavour: &str, length: &HistoryLength) -> Result<()> {
        self.write_json(&format!("{flavour}/history.json"), serde_json::to_vec_pretty(length)?)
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
