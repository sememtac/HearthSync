//! Keeps a provider's sign-in (its refresh token) on this computer: in the OS keychain (Windows Credential
//! Manager), or, when the app asks for it, in files only this user can read. macOS ties a Keychain item to the
//! exact app build that made it, so without an Apple signature every update would ask for the login keychain
//! password; a Linux desktop may have no keyring service at all.

use anyhow::Result;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

const KEYRING_SERVICE: &str = "HearthSync";

static FILE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keep sign-ins as files in `dir` instead of the OS keychain. Call before anything else here.
pub fn use_files_in(dir: PathBuf) {
    let _ = FILE_DIR.set(dir);
}

/// One stored secret: a keychain entry named `key`, or a file named `file_name` when files are in use.
pub struct Credential {
    key: &'static str,
    file_name: &'static str,
}

impl Credential {
    pub const fn new(key: &'static str, file_name: &'static str) -> Credential {
        Credential { key, file_name }
    }

    fn file(&self) -> Option<PathBuf> {
        FILE_DIR.get().map(|dir| dir.join(self.file_name))
    }

    fn entry(&self) -> Result<keyring::Entry> {
        Ok(keyring::Entry::new(KEYRING_SERVICE, self.key)?)
    }

    pub fn load(&self) -> Result<String> {
        match self.file() {
            Some(path) => Ok(std::fs::read_to_string(path)?.trim().to_string()),
            None => Ok(self.entry()?.get_password()?),
        }
    }

    pub fn exists(&self) -> bool {
        self.load().is_ok_and(|t| !t.is_empty())
    }

    pub fn store(&self, secret: &str) -> Result<()> {
        let Some(path) = self.file() else {
            return Ok(self.entry()?.set_password(secret)?);
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path)?;
        // The mode above applies to a new file only: one already there is made private before the secret goes in.
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        file.write_all(secret.as_bytes())?;
        Ok(())
    }

    pub fn delete(&self) -> Result<()> {
        if let Some(path) = self.file() {
            return match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}
