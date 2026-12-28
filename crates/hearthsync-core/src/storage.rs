//! Where syncs are kept, independent of who keeps them. A `Provider` is a storage service the user picks
//! (Google Drive today); it signs in and out and hands out its `Storage`, which is the `Remote` the sync engine
//! works with plus the folder actions the window offers. Failures carry an `errors::ErrorKind`, so the app
//! reacts the same way whichever provider it is.

use crate::errors::{ErrorKind, StorageError, kind_of};
use crate::sync::Remote;
use anyhow::{Result, bail};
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
