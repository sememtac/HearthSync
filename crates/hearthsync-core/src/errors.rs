//! What can go wrong with storage, as kinds the app can act on whichever provider it is: wait quietly while
//! offline, ask for a new sign-in, tell the user their storage is full. Providers return a `StorageError`
//! (inside an `anyhow::Error`, with any context around it); `kind_of` finds it again.

use serde::Serialize;
use std::fmt;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// No connection, a timeout, the server unreachable. Worth retrying later.
    Offline,
    /// The sign-in expired or was revoked; the user has to sign in again.
    SignedOut,
    /// The user's storage is full.
    Full,
    /// The provider is rate-limiting or failing on its side; retried, then reported.
    Busy,
    /// A file or folder the app expected is gone.
    NotFound,
    /// A file the app wrote can't be read back (damaged or from an unknown version).
    Damaged,
    /// The user stopped it (`cancel`).
    Cancelled,
    Other,
}

#[derive(Debug)]
pub struct StorageError {
    pub kind: ErrorKind,
    pub detail: String,
}

impl StorageError {
    pub fn new(kind: ErrorKind, detail: impl Into<String>) -> StorageError {
        StorageError { kind, detail: detail.into() }
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            ErrorKind::Offline => "Can't reach the storage",
            ErrorKind::SignedOut => "Signed out",
            ErrorKind::Full => "Storage is full",
            ErrorKind::Busy => "The storage is busy",
            ErrorKind::NotFound => "Not found",
            ErrorKind::Damaged => "A sync file is damaged",
            ErrorKind::Cancelled => "Cancelled",
            ErrorKind::Other => "Storage error",
        };
        if self.detail.is_empty() { write!(f, "{what}") } else { write!(f, "{what}: {}", self.detail) }
    }
}

impl std::error::Error for StorageError {}

/// The kind of the first `StorageError` in an error's chain; `Other` when there is none.
pub fn kind_of(error: &anyhow::Error) -> ErrorKind {
    error.chain().find_map(|e| e.downcast_ref::<StorageError>().map(|s| s.kind)).unwrap_or(ErrorKind::Other)
}

/// Wraps a JSON parse failure of a sync file as `Damaged`.
pub fn damaged(what: &str, error: serde_json::Error) -> anyhow::Error {
    StorageError::new(ErrorKind::Damaged, format!("{what}: {error}")).into()
}
