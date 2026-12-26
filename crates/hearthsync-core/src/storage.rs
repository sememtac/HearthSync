//! Where syncs are kept, independent of who keeps them. A `Provider` is a storage service the user picks
//! (Google Drive today); it signs in and out and hands out its `Storage`, which is the `Remote` the sync engine
//! works with plus the folder actions the window offers. Failures carry an `errors::ErrorKind`, so the app
//! reacts the same way whichever provider it is.

use crate::sync::Remote;
use anyhow::{Result, bail};
use std::sync::Arc;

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

    /// The storage, made once and shared so its caches (folder ids, access tokens) last.
    fn storage(&self) -> Result<Arc<dyn Storage>>;
}
