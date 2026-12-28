//! Where syncs are kept, independent of who keeps them. A `Provider` is a storage service the user picks
//! (Google Drive today); it signs in and out and hands out its `Storage`, which is the `Remote` the sync engine
//! works with plus the folder actions the window offers. Failures carry an `errors::ErrorKind`, so the app
//! reacts the same way whichever provider it is.

use crate::errors::{ErrorKind, StorageError, damaged, kind_of};
use crate::sync::{Remote, SyncState};
use anyhow::{Result, bail};
use serde::de::DeserializeOwned;
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

/// The most a record (a head, a spare copy, the backup, History's length) may take. They're a few KB: a bigger
/// one is damaged or hostile, and isn't read into memory.
pub const MAX_RECORD_BYTES: u64 = 16 << 20;

/// The most a piece may take in the storage, far above any real addon. Enforced on the bytes as they arrive
/// (`download_bounded`), whatever the storage says a piece's size is.
pub const MAX_PIECE_BYTES: u64 = 4 << 30;

/// The most files a folder of the storage is listed with. Real ones hold a few hundred pieces and a few dozen
/// records: a folder holding more is damaged or hostile, and isn't listed to the end.
pub const MAX_LISTED: usize = 100_000;

/// The most spare copies and earlier uploads read, and the most bytes of them in all. History keeps a few dozen
/// of a few KB each.
pub const MAX_RECORDS: usize = 2_000;
pub const MAX_RECORDS_BYTES: u64 = 64 << 20;

/// The same for the cleanup: far more, still finite, so a History grown past the limits above (damaged, or from
/// before them) can be trimmed back to what History keeps.
pub const CLEANUP_MAX_RECORDS: usize = 50_000;
pub const CLEANUP_MAX_RECORDS_BYTES: u64 = 512 << 20;

/// How much of History a listing reads at most (`read_records`), and what to do past that, said in its error.
pub struct RecordLimits {
    pub most: usize,
    pub bytes: u64,
    pub then: &'static str,
}

/// History's own listing.
pub const HISTORY_LIMITS: RecordLimits =
    RecordLimits { most: MAX_RECORDS, bytes: MAX_RECORDS_BYTES, then: "the next cleanup, after an upload, trims it back" };

/// The cleanup's. Past these it removes nothing at all (it would take the pieces of records it didn't read for
/// unused), and syncing goes on without it.
pub const CLEANUP_LIMITS: RecordLimits = RecordLimits {
    most: CLEANUP_MAX_RECORDS,
    bytes: CLEANUP_MAX_RECORDS_BYTES,
    then: "syncing goes on, but nothing is cleaned up (or removed) until you remove the files there you don't recognize",
};

/// The spare copies and earlier uploads among a folder's files (`<name>.json`; `place` names the folder), each read
/// through `read` (its bytes, `None` when it went meanwhile), a damaged one skipped. Of two files under one name (Drive
/// allows it) the first counts. Past `limits` the listing fails rather than leave records out: the cleanup would take
/// their pieces for unused.
pub fn read_records(
    place: &str,
    files: impl IntoIterator<Item = String>,
    limits: &RecordLimits,
    read: impl Fn(&str) -> Result<Option<Vec<u8>>>,
) -> Result<Vec<(String, SyncState)>> {
    let over = |what: String| StorageError::new(ErrorKind::Damaged, format!("{place} holds {what}, more History than HearthSync keeps: {}", limits.then));
    let (mut out, mut names, mut bytes_read) = (Vec::new(), BTreeSet::new(), 0u64);
    for file in files {
        let Some(name) = file.strip_suffix(".json") else { continue };
        if !names.insert(name.to_string()) {
            continue;
        }
        if names.len() > limits.most {
            bail!(over(format!("more than {} records", limits.most)));
        }
        let Some(bytes) = skip_damaged(read(&file))? else { continue };
        bytes_read += bytes.len() as u64;
        if bytes_read > limits.bytes {
            bail!(over(format!("more than {} MB of records", limits.bytes >> 20)));
        }
        if let Some(sync) = skip_damaged(parse_record::<SyncState>(&format!("{place}/{file}"), &bytes).map(Some))? {
            out.push((name.to_string(), sync));
        }
    }
    Ok(out)
}

/// A record (`what` names it) from the bytes read: one past `MAX_RECORD_BYTES`, or that isn't one, is damaged.
pub fn parse_record<T: DeserializeOwned>(what: &str, bytes: &[u8]) -> Result<T> {
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        bail!(StorageError::new(ErrorKind::Damaged, format!("{what} is too large to be HearthSync's")));
    }
    serde_json::from_slice(bytes).map_err(|e| damaged(what, e))
}

/// A listing gathered a page at a time: `page` gets the token the last page gave (none at first) and returns its
/// entries and the next token. Past `most` entries it fails (`too_many`) rather than read to the end a folder
/// holding more than HearthSync's storage ever does: a provider's paging is no limit of its own.
pub fn list_pages<T>(place: &str, most: usize, mut page: impl FnMut(Option<String>) -> Result<(Vec<T>, Option<String>)>) -> Result<Vec<T>> {
    let (mut out, mut token) = (Vec::new(), None);
    loop {
        let (entries, next) = page(token)?;
        out.extend(entries);
        if out.len() > most {
            bail!(too_many(place));
        }
        match next {
            Some(next) => token = Some(next),
            None => return Ok(out),
        }
    }
}

/// A folder of the storage (`place`) holding more files than HearthSync's ever does: damaged or hostile.
pub fn too_many(place: &str) -> StorageError {
    StorageError::new(ErrorKind::Damaged, format!("{place} holds more files than HearthSync's storage ever does"))
}

/// Passes writes on up to a limit: past it, writes fail and `over` is set, so the failure can be told apart from a
/// broken connection. A record collects in a `Vec`; a piece goes to its file.
pub struct Bounded<W> {
    pub inner: W,
    pub over: bool,
    left: u64,
}

impl<W: Write> Bounded<W> {
    pub fn new(inner: W, limit: u64) -> Bounded<W> {
        Bounded { inner, over: false, left: limit }
    }
}

impl<W: Write> Write for Bounded<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() as u64 > self.left {
            self.over = true;
            return Err(std::io::Error::other("more than the limit"));
        }
        let n = self.inner.write(buf)?;
        self.left -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Downloads into `dest` through `write`, at most `limit` bytes: past it the partial file is deleted and the piece
/// refused as damaged, so a broken or hostile storage can't fill the disk whatever it reports. Every storage's
/// `get_piece` goes through here; other failures pass through for it to classify.
pub fn download_bounded<T>(dest: &Path, limit: u64, write: impl FnOnce(&mut dyn Write) -> Result<T>) -> Result<T> {
    let mut file = Bounded::new(fs::File::create(dest)?, limit);
    let result = write(&mut file);
    if file.over {
        drop(file);
        let _ = fs::remove_file(dest);
        bail!(StorageError::new(ErrorKind::Damaged, format!("a piece is larger than {limit} bytes; not downloaded")));
    }
    result
}

/// A piece's file name is its 64-character hash plus ".zip"; anything else among the pieces is someone else's.
pub fn piece_hash(name: &str) -> Option<&str> {
    let hash = name.strip_suffix(".zip")?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

/// A spare copy read for the cleanup: a damaged one is skipped rather than blocking it, but any other failure
/// (offline, busy) stops it, so a copy that merely couldn't be read doesn't lose its pieces.
pub fn skip_damaged<T>(read: Result<Option<T>>) -> Result<Option<T>> {
    match read {
        Err(e) if kind_of(&e) == ErrorKind::Damaged => Ok(None),
        other => other,
    }
}

/// A provider's storage: the sync files, plus the folder they live in as the user sees it.
pub trait Storage: Remote + Send + Sync {
    /// Where the files are, as people know it: a folder name, a path.
    fn location(&self) -> Result<String>;

    fn can_rename(&self) -> bool {
        false
    }

    /// Renames the folder; other computers must keep finding it.
    fn rename_location(&self, _name: &str) -> Result<()> {
        bail!("This storage can't rename its directory")
    }

    /// A link that opens the folder (a web page, or a file:// path); None when there's none.
    fn location_url(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// Deletes everything of one client (flavour) from the storage. Local files are untouched.
    fn delete_flavour(&self, _flavour: &str) -> Result<()> {
        bail!("This storage can't delete a client's files")
    }
}

pub trait Provider: Send + Sync {
    /// Stable id kept in the settings ("google-drive").
    fn id(&self) -> &'static str;

    /// The name shown to people ("Google Drive").
    fn name(&self) -> &'static str;

    /// Why this provider can't be used in this build or setup (no OAuth client, no folder chosen); None when
    /// it can.
    fn unavailable(&self) -> Option<String> {
        None
    }

    /// Whether the user signs in at all (a local synced folder doesn't).
    fn needs_sign_in(&self) -> bool {
        true
    }

    fn signed_in(&self) -> bool;

    /// Runs the sign-in (opening a browser where needed); blocks until it's done.
    fn sign_in(&self) -> Result<()>;

    fn sign_out(&self) -> Result<()>;

    /// Where the files are, in a sentence: "on Dropbox" ("No files found on Dropbox").
    fn place(&self) -> String {
        format!("on {}", self.name())
    }

    /// The storage, made once and shared so its caches (folder ids, access tokens) last.
    fn storage(&self) -> Result<Arc<dyn Storage>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::Machine;
    use std::cell::Cell;
    use std::collections::BTreeMap;

    #[test]
    fn a_listing_stops_at_its_limit_across_pages() {
        // Pages of 2, 2 and 1 entries.
        let asked = Cell::new(0);
        let page = |token: Option<String>| -> Result<(Vec<u8>, Option<String>)> {
            let i: usize = token.map_or(0, |t| t.parse().unwrap());
            asked.set(asked.get() + 1);
            let sizes = [2, 2, 1];
            Ok((vec![0; sizes[i]], (i + 1 < sizes.len()).then(|| (i + 1).to_string())))
        };
        assert_eq!(list_pages("dir", 5, page).unwrap().len(), 5);
        asked.set(0);
        let err = list_pages("dir", 3, page).unwrap_err();
        assert_eq!(kind_of(&err), ErrorKind::Damaged);
        assert_eq!(asked.get(), 2, "stopped once past the limit, not read to the end");
    }

    #[test]
    fn records_are_read_once_a_name_and_refused_past_their_limits() {
        let pieces = BTreeMap::from([("settings".to_string(), "a".repeat(64))]);
        let record = serde_json::to_vec(&SyncState {
            machine: Machine { id: "id-PC".into(), name: "PC".into() },
            session_start: 1,
            created_at: 2,
            hash: crate::pieces::sync_hash(&pieces),
            pieces,
            settings_files: None,
            parent: None,
        })
        .unwrap();
        let size = record.len() as u64;
        let reads = Cell::new(0);
        let read = |_: &str| {
            reads.set(reads.get() + 1);
            Ok(Some(record.clone()))
        };
        let files = || ["a.json", "a.json", "b.json", "notes.txt"].map(String::from);
        let limits = RecordLimits { most: 2, bytes: 2 * size, then: "" };
        assert_eq!(read_records("dir", files(), &limits, read).unwrap().len(), 2);
        assert_eq!(reads.get(), 2, "a second file under one name isn't read");
        // One record or one byte past the limits: refused, not listed short.
        for limits in [RecordLimits { most: 1, ..limits }, RecordLimits { bytes: 2 * size - 1, ..limits }] {
            let err = read_records("dir", files(), &limits, read).unwrap_err();
            assert_eq!(kind_of(&err), ErrorKind::Damaged, "{err:#}");
        }
    }
}
