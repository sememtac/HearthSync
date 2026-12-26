//! Google Drive as a HearthSync storage provider.

use crate::auth::{self, Client, Tokens};
use crate::drive::DriveRemote;
use anyhow::{Context, Result};
use hearthsync_core::storage::{Provider, Storage};
use std::sync::{Arc, Mutex};

pub struct GoogleDrive {
    client: Option<Client>,
    storage: Mutex<Option<Arc<DriveRemote>>>,
}

impl GoogleDrive {
    /// `client` is the OAuth client baked into the build; without one the provider is unavailable.
    pub fn new(client: Option<Client>) -> GoogleDrive {
        GoogleDrive { client, storage: Mutex::new(None) }
    }
}

impl Provider for GoogleDrive {
    fn id(&self) -> &'static str {
        "google-drive"
    }

    fn name(&self) -> &'static str {
        "Google Drive"
    }

    fn unavailable(&self) -> Option<String> {
        self.client.is_none().then(|| "This build has no Google client".to_string())
    }

    fn signed_in(&self) -> bool {
        auth::signed_in()
    }

    fn sign_in(&self) -> Result<()> {
        let client = self.client.as_ref().context("This build has no Google client")?;
        auth::sign_in(client)?;
        *self.storage.lock().unwrap() = None; // a new account may mean a different folder
        Ok(())
    }

    fn sign_out(&self) -> Result<()> {
        *self.storage.lock().unwrap() = None;
        auth::sign_out()
    }

    fn storage(&self) -> Result<Arc<dyn Storage>> {
        let client = self.client.clone().context("This build has no Google client")?;
        let mut storage = self.storage.lock().unwrap();
        let drive = storage.get_or_insert_with(|| Arc::new(DriveRemote::new(Tokens::new(client))));
        Ok(drive.clone())
    }
}
