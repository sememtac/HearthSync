//! What the HearthSync app and its command line share: the settings (`config.json`), the storage providers
//! built from them, where the data directory is, and the locks that keep the two from syncing at once.

mod config;
pub mod window;

pub use config::{Config, FlavourConfig, flavour_label, machine_from_markers};

use anyhow::Result;
use hearthsync_cloud::dropbox::Dropbox;
use hearthsync_cloud::onedrive::OneDrive;
use hearthsync_core::folder::SyncedFolder;
use hearthsync_core::storage::Provider;
use hearthsync_drive::auth::Client;
use hearthsync_drive::provider::GoogleDrive;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The app's identifier: its data directory's name.
pub const APP_ID: &str = "com.catmemes.hearthsync";

/// The storage providers, in the order the window lists them: (id, name).
pub const PROVIDERS: [(&str, &str); 4] =
    [("google-drive", "Google Drive"), ("onedrive", "OneDrive"), ("dropbox", "Dropbox"), ("folder", "Shared Directory")];

/// The Google OAuth client: baked into release builds, or read from HEARTHSYNC_CLIENT_FILE in development.
pub fn client() -> Option<Client> {
    if let (Some(id), Some(secret)) = (option_env!("HEARTHSYNC_CLIENT_ID"), option_env!("HEARTHSYNC_CLIENT_SECRET")) {
        return Some(Client { client_id: id.into(), client_secret: secret.into() });
    }
    Client::from_json_file(&PathBuf::from(std::env::var_os("HEARTHSYNC_CLIENT_FILE")?)).ok()
}

/// The storage provider named in the settings; Google Drive for an id this build doesn't know.
pub fn make_provider(config: &Config) -> Arc<dyn Provider> {
    match config.provider.as_str() {
        "folder" => Arc::new(SyncedFolder::new(config.folder_path.clone())),
        "onedrive" => Arc::new(OneDrive::new()),
        "dropbox" => Arc::new(Dropbox::new()),
        _ => Arc::new(GoogleDrive::new(client())),
    }
}

/// Where the app keeps its data by default (Roaming AppData on Windows, Application Support on macOS).
pub fn default_data_dir() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join(APP_ID))
}

/// The data directory in use: HEARTHSYNC_DATA when set, else the one the app remembered in a pointer file in
/// the default directory, else the default. Only reads; the app is the one that remembers (`remember_data_dir`).
pub fn find_data_dir(default: &Path) -> PathBuf {
    if let Some(dir) = std::env::var_os("HEARTHSYNC_DATA") {
        return PathBuf::from(dir);
    }
    fs::read_to_string(default.join("data-location.txt"))
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| default.to_path_buf())
}

/// For the app: the data directory in use, remembering a HEARTHSYNC_DATA in the pointer file so later starts
/// find it however they're launched (an installer, an update restart, login).
pub fn remember_data_dir(default: &Path) -> PathBuf {
    let pointer = default.join("data-location.txt");
    if let Some(dir) = std::env::var_os("HEARTHSYNC_DATA").map(PathBuf::from) {
        if dir != default {
            let _ = fs::create_dir_all(default);
            let _ = hearthsync_core::newfile::replace(&pointer, dir.to_string_lossy().as_bytes());
        } else {
            let _ = fs::remove_file(&pointer);
        }
        return dir;
    }
    find_data_dir(default)
}

/// The settings file in a data directory.
pub fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("config.json")
}

/// An exclusive lock on a file in the data directory, held until dropped.
pub struct Lock(#[allow(dead_code)] File);

/// Takes the lock if no other process holds it; None when one does.
pub fn try_lock(data_dir: &Path, name: &str) -> Result<Option<Lock>> {
    fs::create_dir_all(data_dir)?;
    let file = OpenOptions::new().create(true).write(true).truncate(false).open(data_dir.join(name))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lock(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Held by the app while it runs, so the command line can tell.
pub const APP_LOCK: &str = "app.lock";
/// Held while syncing (by the app's worker for a pass, by the command line for a command), so the two never
/// sync at the same time.
pub const SYNC_LOCK: &str = "sync.lock";

/// Whether the HearthSync app is running on this data directory.
pub fn app_running(data_dir: &Path) -> bool {
    matches!(try_lock(data_dir, APP_LOCK), Ok(None))
}
