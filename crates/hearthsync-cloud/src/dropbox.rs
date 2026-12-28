//! Dropbox, in the app's own folder (Apps/HearthSync in the user's Dropbox; the app is registered with
//! app-folder access, so HearthSync sees nothing else).

use anyhow::{Context, Result};
use hearthsync_core::errors::{ErrorKind, StorageError};
use hearthsync_core::storage::{self, Provider, Storage};
use hearthsync_net::credentials::Credential;
use hearthsync_net::files::{FileStore, Layout, Open};
use hearthsync_net::http::{self, Api, Counting};
use hearthsync_net::oauth::OAuth;
use serde::Deserialize;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

static OAUTH: OAuth = OAuth {
    name: "Dropbox",
    auth_uri: "https://www.dropbox.com/oauth2/authorize",
    token_uri: "https://api.dropboxapi.com/oauth2/token",
    // The "HearthSync" app's key; with PKCE there's no secret.
    client_id: "011ct3edwb5zvkb",
    scope: None,
    extra: &[("token_access_type", "offline")],
    redirect_host: "127.0.0.1",
    // Dropbox matches the registered redirect URI exactly, port included.
    fixed_port: Some(53682),
    trailing_slash: true,
    credential: Credential::new("dropbox-refresh-token", "dropbox-sign-in"),
};

const API: &str = "https://api.dropboxapi.com/2";
const CONTENT: &str = "https://content.dropboxapi.com/2";
/// Files up to this size go up in one request (Dropbox's limit is 150 MB); larger ones in a session.
const SIMPLE_LIMIT: u64 = 128 << 20;
const CHUNK: usize = 32 << 20;

/// Dropbox reports most failures as 409 with a summary: a missing path, or a full Dropbox.
fn dropbox_errors(status: u16, body: &str) -> Option<(bool, StorageError)> {
    if status != 409 {
        return None;
    }
    let summary = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error_summary"].as_str().map(str::to_string))
        .unwrap_or_default();
    if summary.contains("not_found") {
        Some((false, StorageError::new(ErrorKind::NotFound, summary)))
    } else if summary.contains("insufficient_space") {
        Some((false, StorageError::new(ErrorKind::Full, "Dropbox is full")))
    } else {
        Some((false, StorageError::new(ErrorKind::Other, summary)))
    }
}

/// The Dropbox-API-Arg header carries JSON that must be plain ASCII.
fn arg(value: serde_json::Value) -> String {
    value
        .to_string()
        .chars()
        .map(|c| {
            if c.is_ascii() {
                return c.to_string();
            }
            // JSON escapes are UTF-16: a character beyond U+FFFF (an emoji) takes a surrogate pair.
            let mut units = [0u16; 2];
            c.encode_utf16(&mut units).iter().map(|u| format!("\\u{u:04x}")).collect()
        })
        .collect()
}

fn full(path: &str) -> String {
    format!("/{}", path.trim_start_matches('/'))
}

/// A page of a folder's listing.
#[derive(Deserialize)]
struct Page {
    entries: Vec<Entry>,
    cursor: String,
    has_more: bool,
}

/// An entry of a listing: a file, a folder (or a deleted one).
#[derive(Deserialize)]
struct Entry {
    #[serde(rename = ".tag")]
    tag: String,
    name: String,
    size: Option<u64>,
}

/// The files of a listing, with their sizes: a folder under a file's name is never that file.
fn files(entries: Vec<Entry>) -> Vec<(String, Option<u64>)> {
    entries.into_iter().filter(|e| e.tag == "file").map(|e| (e.name, e.size)).collect()
}

pub struct DropboxFiles {
    api: Api,
}

impl DropboxFiles {
    fn upload_session(&self, path: &str, len: u64, open: &Open<'_>, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        #[derive(Deserialize)]
        struct Started {
            session_id: String,
        }
        let mut reader = open()?;
        let mut buf = vec![0u8; CHUNK];
        let first = CHUNK.min(len as usize);
        reader.read_exact(&mut buf[..first])?;
        let started: Started = self
            .api
            .send("starting an upload", |agent, auth| {
                agent
                    .post(format!("{CONTENT}/files/upload_session/start"))
                    .header("Authorization", auth)
                    .header("Dropbox-API-Arg", arg(serde_json::json!({ "close": false })))
                    .header("Content-Type", "application/octet-stream")
                    .send(&buf[..first])
            })?
            .body_mut()
            .read_json()?;
        let mut offset = first as u64;
        bytes(offset, len);
        while offset < len {
            hearthsync_core::cancel::check()?;
            let size = CHUNK.min((len - offset) as usize);
            reader.read_exact(&mut buf[..size])?;
            let last = offset + size as u64 == len;
            let cursor = serde_json::json!({ "session_id": started.session_id, "offset": offset });
            let (url, header) = if last {
                let commit = serde_json::json!({ "path": full(path), "mode": "overwrite", "mute": true });
                (format!("{CONTENT}/files/upload_session/finish"), arg(serde_json::json!({ "cursor": cursor, "commit": commit })))
            } else {
                (format!("{CONTENT}/files/upload_session/append_v2"), arg(serde_json::json!({ "cursor": cursor, "close": false })))
            };
            self.api.send(&format!("uploading {path}"), |agent, auth| {
                agent
                    .post(&url)
                    .header("Authorization", auth)
                    .header("Dropbox-API-Arg", &header)
                    .header("Content-Type", "application/octet-stream")
                    .send(&buf[..size])
            })?;
            offset += size as u64;
            bytes(offset, len);
        }
        Ok(())
    }
}

impl FileStore for DropboxFiles {
    fn read(&self, path: &str, dest: &mut dyn Write, bytes: &dyn Fn(u64, u64)) -> Result<bool> {
        let header = arg(serde_json::json!({ "path": full(path) }));
        let Some(response) = self.api.send_opt(&format!("downloading {path}"), |agent, auth| {
            agent.post(format!("{CONTENT}/files/download")).header("Authorization", auth).header("Dropbox-API-Arg", &header).send_empty()
        })?
        else {
            return Ok(false);
        };
        let body = response.into_body();
        let total = body.content_length().unwrap_or(0);
        let mut reader = body.into_reader();
        let mut counting = Counting::new(&mut reader, total, bytes);
        std::io::copy(&mut counting, dest)
            .map_err(|e| StorageError::new(ErrorKind::Offline, format!("downloading {path}: {e}")))?;
        Ok(true)
    }

    fn write(&self, path: &str, len: u64, open: &Open<'_>, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        http::retry(&[ErrorKind::Offline, ErrorKind::Busy], || {
            if len > SIMPLE_LIMIT {
                return self.upload_session(path, len, open, bytes);
            }
            let mut data = Vec::with_capacity(len as usize);
            open()?.read_to_end(&mut data)?;
            let header = arg(serde_json::json!({ "path": full(path), "mode": "overwrite", "mute": true }));
            self.api.send(&format!("uploading {path}"), |agent, auth| {
                agent
                    .post(format!("{CONTENT}/files/upload"))
                    .header("Authorization", auth)
                    .header("Dropbox-API-Arg", &header)
                    .header("Content-Type", "application/octet-stream")
                    .send(&data[..])
            })?;
            bytes(len, len);
            Ok(())
        })
    }

    fn list_sized(&self, dir: &str) -> Result<Vec<(String, Option<u64>)>> {
        let entries = storage::list_pages(dir, storage::MAX_LISTED, |cursor| {
            let page: Page = match cursor {
                None => {
                    let Some(response) = self.api.send_opt("listing files", |agent, auth| {
                        agent.post(format!("{API}/files/list_folder")).header("Authorization", auth).send_json(serde_json::json!({ "path": full(dir) }))
                    })?
                    else {
                        return Ok((Vec::new(), None));
                    };
                    response.into_body().read_json()?
                }
                Some(cursor) => self
                    .api
                    .send("listing files", |agent, auth| {
                        agent.post(format!("{API}/files/list_folder/continue")).header("Authorization", auth).send_json(serde_json::json!({ "cursor": cursor }))
                    })?
                    .body_mut()
                    .read_json()?,
            };
            Ok((page.entries, page.has_more.then_some(page.cursor)))
        })?;
        Ok(files(entries))
    }

    fn delete(&self, path: &str) -> Result<()> {
        self.api.send_opt("deleting", |agent, auth| {
            agent.post(format!("{API}/files/delete_v2")).header("Authorization", auth).send_json(serde_json::json!({ "path": full(path) }))
        })?;
        Ok(())
    }

    fn version(&self, path: &str) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Metadata {
            #[serde(rename = ".tag")]
            tag: String,
            rev: Option<String>,
        }
        let Some(response) = self.api.send_opt("reading a file's version", |agent, auth| {
            agent.post(format!("{API}/files/get_metadata")).header("Authorization", auth).send_json(serde_json::json!({ "path": full(path) }))
        })?
        else {
            return Ok(None);
        };
        let metadata: Metadata = response.into_body().read_json()?;
        Ok(metadata.rev.filter(|_| metadata.tag == "file"))
    }

    fn delete_version(&self, path: &str, version: &str) -> Result<()> {
        // Dropbox deletes only while the file's latest rev is this one.
        self.api.send("deleting", |agent, auth| {
            agent
                .post(format!("{API}/files/delete_v2"))
                .header("Authorization", auth)
                .send_json(serde_json::json!({ "path": full(path), "parent_rev": version }))
        })?;
        Ok(())
    }

    fn location(&self) -> Result<String> {
        Ok("Apps/HearthSync".into())
    }

    fn location_url(&self) -> Result<Option<String>> {
        Ok(Some("https://www.dropbox.com/home/Apps/HearthSync".into()))
    }
}

pub struct Dropbox {
    storage: Mutex<Option<Arc<Layout<DropboxFiles>>>>,
}

impl Dropbox {
    pub fn new() -> Dropbox {
        Dropbox { storage: Mutex::new(None) }
    }
}

impl Default for Dropbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for Dropbox {
    fn id(&self) -> &'static str {
        "dropbox"
    }

    fn name(&self) -> &'static str {
        "Dropbox"
    }

    fn signed_in(&self) -> bool {
        OAUTH.signed_in()
    }

    fn sign_in(&self) -> Result<()> {
        OAUTH.sign_in().context("signing in to Dropbox")?;
        *self.storage.lock().unwrap() = None;
        Ok(())
    }

    fn sign_out(&self) -> Result<()> {
        *self.storage.lock().unwrap() = None;
        OAUTH.sign_out()
    }

    fn storage(&self) -> Result<Arc<dyn Storage>> {
        let mut storage = self.storage.lock().unwrap();
        let files = storage.get_or_insert_with(|| Arc::new(Layout(DropboxFiles { api: Api::new(&OAUTH, dropbox_errors) })));
        Ok(files.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_in_a_listing_is_never_a_file() {
        let page: Page = serde_json::from_str(
            r#"{"entries": [
                {".tag": "file", "name": "a.zip", "id": "id:1", "size": 3, "rev": "015f0"},
                {".tag": "folder", "name": "b.zip", "id": "id:2"}
            ], "cursor": "AAE", "has_more": true}"#,
        )
        .unwrap();
        assert!(page.has_more);
        assert_eq!(files(page.entries), [("a.zip".to_string(), Some(3))]);
    }
}
