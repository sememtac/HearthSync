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
use hearthsync_core::errors::{ErrorKind, StorageError};
use hearthsync_core::storage::{self, Bounded, MAX_PIECE_BYTES, MAX_RECORD_BYTES, RecordLimits, Storage, download_bounded, piece_hash};
use hearthsync_core::sync::{Head, HistoryLength, PieceCopy, Remote, SyncState};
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
    /// The files directly inside a folder (never a folder in it); empty when the folder isn't there.
    fn list(&self, dir: &str) -> Result<Vec<String>> {
        Ok(self.list_sized(dir)?.into_iter().map(|(name, _)| name).collect())
    }
    /// The same, with each file's size where the storage gives one. Through `storage::list_pages`: a folder holding
    /// more than `storage::MAX_LISTED` isn't listed to the end.
    fn list_sized(&self, dir: &str) -> Result<Vec<(String, Option<u64>)>>;
    /// Deletes the file or folder (with everything in it); fine when it's already gone.
    fn delete(&self, path: &str) -> Result<()>;
    /// The file's version now (Dropbox's rev, OneDrive's eTag); `None` when there's no such file. Taken before a read,
    /// it's the version read or an earlier one, never a later one, so `delete_version` with it can't remove a copy
    /// put there after the read.
    fn version(&self, path: &str) -> Result<Option<String>>;
    /// Deletes the file, but only while it's at `version`; fails otherwise.
    fn delete_version(&self, path: &str, version: &str) -> Result<()>;
    /// Where the files are, as people know it ("Apps/HearthSync").
    fn location(&self) -> Result<String>;
    /// A web page showing the folder, if any.
    fn location_url(&self) -> Result<Option<String>>;
}

pub struct Layout<F>(pub F);

fn quiet(_: u64, _: u64) {}

impl<F: FileStore> Layout<F> {
    /// A record's bytes, `None` when there's no such file; one past `MAX_RECORD_BYTES` is refused as damaged.
    fn read_bytes(&self, path: &str) -> Result<Option<Vec<u8>>> {
        http::retry(&[ErrorKind::Offline], || {
            let mut data = Bounded::new(Vec::new(), MAX_RECORD_BYTES);
            match self.0.read(path, &mut data, &quiet) {
                Err(_) if data.over => Err(StorageError::new(ErrorKind::Damaged, format!("{path} is too large to be HearthSync's")).into()),
                found => Ok(found?.then_some(data.inner)),
            }
        })
    }

    fn read_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        self.read_bytes(path)?.map(|data| storage::parse_record(path, &data)).transpose()
    }

    fn records(&self, flavour: &str, limits: &RecordLimits) -> Result<Vec<(String, SyncState)>> {
        let dir = format!("{flavour}/superseded");
        storage::read_records(&dir, self.0.list(&dir)?, limits, |file| self.read_bytes(&format!("{dir}/{file}")))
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
    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<PieceCopy> {
        let path = format!("{flavour}/pieces/{hash}.zip");
        let version = self.0.version(&path)?;
        let found = http::retry(&[ErrorKind::Offline], || {
            download_bounded(dest, MAX_PIECE_BYTES, |file| self.0.read(&path, file, bytes))
        })?;
        if !found {
            anyhow::bail!(StorageError::new(ErrorKind::NotFound, format!("piece {hash} is missing")));
        }
        Ok(PieceCopy(version))
    }
    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let len = fs::metadata(src)?.len();
        let open = || -> Result<Box<dyn Read + '_>> { Ok(Box::new(fs::File::open(src)?)) };
        self.0.write(&format!("{flavour}/pieces/{hash}.zip"), len, &open, bytes)
    }
    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        self.0.delete(&format!("{flavour}/pieces/{hash}.zip"))
    }
    fn delete_damaged_piece(&self, flavour: &str, hash: &str, copy: &PieceCopy) -> Result<bool> {
        let Some(version) = &copy.0 else { return Ok(false) };
        let path = format!("{flavour}/pieces/{hash}.zip");
        match self.0.delete_version(&path, version) {
            Ok(()) => Ok(true),
            // Refused as it's another version now (or gone): the copy there stays.
            Err(_) if self.0.version(&path)?.as_ref() != Some(version) => Ok(false),
            Err(e) => Err(e),
        }
    }
    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        self.write_json(&format!("{flavour}/superseded/{name}.json"), serde_json::to_vec(sync)?)
    }
    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        self.records(flavour, &storage::HISTORY_LIMITS)
    }
    fn list_superseded_for_cleanup(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        self.records(flavour, &storage::CLEANUP_LIMITS)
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

#[cfg(test)]
mod tests {
    use super::*;
    use hearthsync_core::errors::kind_of;
    use hearthsync_core::pieces::sync_hash;
    use hearthsync_core::sync::Machine;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// A storage in memory: what a provider would keep, by path, each file with its version (a new one per write).
    #[derive(Default)]
    struct Memory(Mutex<HashMap<String, (Vec<u8>, u64)>>, std::sync::atomic::AtomicU64);

    impl Memory {
        fn put(&self, path: &str, data: Vec<u8>) {
            let version = self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.0.lock().unwrap().insert(path.to_string(), (data, version));
        }
    }

    impl FileStore for Memory {
        fn read(&self, path: &str, dest: &mut dyn Write, _: &dyn Fn(u64, u64)) -> Result<bool> {
            let Some((data, _)) = self.0.lock().unwrap().get(path).cloned() else { return Ok(false) };
            dest.write_all(&data)?;
            Ok(true)
        }
        fn write(&self, path: &str, _: u64, open: &Open<'_>, _: &dyn Fn(u64, u64)) -> Result<()> {
            let mut data = Vec::new();
            open()?.read_to_end(&mut data)?;
            self.put(path, data);
            Ok(())
        }
        fn list_sized(&self, dir: &str) -> Result<Vec<(String, Option<u64>)>> {
            let prefix = format!("{dir}/");
            let files = self.0.lock().unwrap();
            let names = files.iter().filter_map(|(path, (data, _))| Some((path.strip_prefix(&prefix)?, data.len() as u64)));
            Ok(names.filter(|(name, _)| !name.contains('/')).map(|(name, len)| (name.to_string(), Some(len))).collect())
        }
        fn delete(&self, path: &str) -> Result<()> {
            let inside = format!("{path}/");
            self.0.lock().unwrap().retain(|p, _| p != path && !p.starts_with(&inside));
            Ok(())
        }
        fn version(&self, path: &str) -> Result<Option<String>> {
            Ok(self.0.lock().unwrap().get(path).map(|(_, version)| version.to_string()))
        }
        fn delete_version(&self, path: &str, version: &str) -> Result<()> {
            let mut files = self.0.lock().unwrap();
            anyhow::ensure!(files.get(path).is_some_and(|(_, v)| v.to_string() == version), "precondition failed");
            files.remove(path);
            Ok(())
        }
        fn location(&self) -> Result<String> {
            Ok("memory".into())
        }
        fn location_url(&self) -> Result<Option<String>> {
            Ok(None)
        }
    }

    fn put(store: &Layout<Memory>, path: &str, data: Vec<u8>) {
        store.0.put(path, data);
    }

    #[test]
    fn records_round_trip_and_one_too_large_is_damaged() {
        let store = Layout(Memory::default());
        assert_eq!(store.head("_retail_").unwrap(), Head::default(), "nothing there yet");
        let pieces: BTreeMap<String, String> = [("settings".to_string(), "a".repeat(64))].into();
        let sync = SyncState {
            machine: Machine { id: "id-PC".into(), name: "PC".into() },
            session_start: 1,
            created_at: 2,
            hash: sync_hash(&pieces),
            pieces,
            settings_files: None,
            parent: None,
        };
        let head = Head { claim: None, sync: Some(sync) };
        store.put_head("_retail_", &head).unwrap();
        assert_eq!(store.head("_retail_").unwrap(), head);

        put(&store, "_retail_/head.json", vec![b' '; MAX_RECORD_BYTES as usize + 1]);
        assert_eq!(kind_of(&store.head("_retail_").unwrap_err()), ErrorKind::Damaged);
    }

    #[test]
    fn a_piece_comes_down_whole_and_a_missing_one_is_not_found() {
        let store = Layout(Memory::default());
        let hash = "b".repeat(64);
        put(&store, &format!("_retail_/pieces/{hash}.zip"), b"zipped".to_vec());
        let tmp = tempfile::TempDir::new().unwrap();
        let dest = tmp.path().join("incoming.zip");
        store.get_piece("_retail_", &hash, &dest, &quiet).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"zipped");
        assert_eq!(store.piece_sizes("_retail_").unwrap()[&hash], 6);
        let err = store.get_piece("_retail_", &"c".repeat(64), &dest, &quiet).unwrap_err();
        assert_eq!(kind_of(&err), ErrorKind::NotFound);
    }

    #[test]
    fn a_damaged_copy_goes_only_while_it_is_the_one_read() {
        let store = Layout(Memory::default());
        let hash = "d".repeat(64);
        let path = format!("_retail_/pieces/{hash}.zip");
        let tmp = tempfile::TempDir::new().unwrap();
        let dest = tmp.path().join("incoming.zip");

        put(&store, &path, b"damaged".to_vec());
        let read = store.get_piece("_retail_", &hash, &dest, &quiet).unwrap();
        // Another computer puts the piece back before the damaged copy is removed: the good copy stays.
        put(&store, &path, b"the piece".to_vec());
        assert!(!store.delete_damaged_piece("_retail_", &hash, &read).unwrap());
        assert!(store.list_pieces("_retail_").unwrap().contains(&hash));

        // Still the copy read: it goes.
        let read = store.get_piece("_retail_", &hash, &dest, &quiet).unwrap();
        assert!(store.delete_damaged_piece("_retail_", &hash, &read).unwrap());
        assert!(!store.list_pieces("_retail_").unwrap().contains(&hash));
        // A copy the storage couldn't tell apart is never removed.
        put(&store, &path, b"damaged".to_vec());
        assert!(!store.delete_damaged_piece("_retail_", &hash, &PieceCopy(None)).unwrap());
    }

    #[test]
    fn history_past_its_limits_is_refused_and_the_cleanup_reads_further() {
        let store = Layout(Memory::default());
        let pieces: BTreeMap<String, String> = [("settings".to_string(), "a".repeat(64))].into();
        let record = serde_json::to_vec(&SyncState {
            machine: Machine { id: "id-PC".into(), name: "PC".into() },
            session_start: 1,
            created_at: 2,
            hash: sync_hash(&pieces),
            pieces,
            settings_files: None,
            parent: None,
        })
        .unwrap();
        for i in 0..=storage::MAX_RECORDS {
            put(&store, &format!("_retail_/superseded/PC-{i}.json"), record.clone());
        }
        assert_eq!(kind_of(&store.list_superseded("_retail_").unwrap_err()), ErrorKind::Damaged);
        assert_eq!(store.list_superseded_for_cleanup("_retail_").unwrap().len(), storage::MAX_RECORDS + 1);
    }
}
