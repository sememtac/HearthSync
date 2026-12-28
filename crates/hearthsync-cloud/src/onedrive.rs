//! OneDrive through Microsoft Graph, in the app's own folder (Apps/HearthSync in the user's OneDrive, the
//! Files.ReadWrite.AppFolder permission: HearthSync sees nothing else). Personal and work/school accounts.

use anyhow::{Context, Result};
use hearthsync_core::errors::{ErrorKind, StorageError};
use hearthsync_core::storage::{self, Provider, Storage};
use hearthsync_net::credentials::Credential;
use hearthsync_net::files::{FileStore, Layout, Open};
use hearthsync_net::http::{self, Api, Counting, classify, encode_segment};
use hearthsync_net::oauth::OAuth;
use serde::Deserialize;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

static OAUTH: OAuth = OAuth {
    name: "OneDrive",
    auth_uri: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
    token_uri: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
    // The "HearthSync" app registration: a public client, so there's no secret.
    client_id: "0a7048b9-8cee-4b89-aefc-a024bb8a4221",
    scope: Some("Files.ReadWrite.AppFolder offline_access"),
    extra: &[],
    redirect_host: "localhost",
    fixed_port: None,
    trailing_slash: false,
    credential: Credential::new("onedrive-refresh-token", "onedrive-sign-in"),
};

const ROOT: &str = "https://graph.microsoft.com/v1.0/me/drive/special/approot";
/// Files up to this size go up in one request; larger ones in an upload session, in chunks.
const SIMPLE_LIMIT: u64 = 4 << 20;
/// Upload session chunks must be a multiple of 320 KiB.
const CHUNK: u64 = 32 * 320 * 1024;

/// OneDrive's own error statuses: 507 means the OneDrive is full.
fn graph_errors(status: u16, _body: &str) -> Option<(bool, StorageError)> {
    (status == 507).then(|| (false, StorageError::new(ErrorKind::Full, "OneDrive is full")))
}

/// A page of a folder's listing.
#[derive(Deserialize)]
struct Page {
    value: Vec<Item>,
    #[serde(rename = "@odata.nextLink")]
    next: Option<String>,
}

/// An entry of a listing: a file has a `file` facet, a folder a `folder` one.
#[derive(Deserialize)]
struct Item {
    name: String,
    size: Option<u64>,
    file: Option<serde::de::IgnoredAny>,
}

/// The files of a listing, with their sizes: a folder under a file's name is never that file.
fn files(items: Vec<Item>) -> Vec<(String, Option<u64>)> {
    items.into_iter().filter(|i| i.file.is_some()).map(|i| (i.name, i.size)).collect()
}

pub struct OneDriveFiles {
    api: Api,
    /// Set once the app folder has been opened (OneDrive creates it on that first read).
    folders: Mutex<HashSet<String>>,
}

/// `approot:/a/b:` for a path under the app's folder.
fn item(path: &str) -> String {
    let encoded: Vec<String> = path.split('/').filter(|p| !p.is_empty()).map(encode_segment).collect();
    if encoded.is_empty() { ROOT.to_string() } else { format!("{ROOT}:/{}:", encoded.join("/")) }
}

impl OneDriveFiles {
    /// Reads the app folder once: OneDrive creates it on the app's first read, and refuses uploads into it
    /// before that.
    fn open_app_folder(&self) -> Result<()> {
        if self.folders.lock().unwrap().insert(String::new()) {
            self.api.send("opening the app directory", |agent, auth| agent.get(ROOT).header("Authorization", auth).call())?;
        }
        Ok(())
    }

    fn upload_session(&self, path: &str, len: u64, open: &Open<'_>, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Session {
            upload_url: String,
        }
        let body = serde_json::json!({ "item": { "@microsoft.graph.conflictBehavior": "replace" } });
        let session: Session = self
            .api
            .send("starting an upload", |agent, auth| {
                agent.post(format!("{}/createUploadSession", item(path))).header("Authorization", auth).send_json(&body)
            })?
            .body_mut()
            .read_json()?;
        let mut reader = open()?;
        let mut offset = 0u64;
        let mut buf = vec![0u8; CHUNK as usize];
        while offset < len {
            hearthsync_core::cancel::check()?;
            let size = CHUNK.min(len - offset) as usize;
            reader.read_exact(&mut buf[..size])?;
            let end = offset + size as u64 - 1;
            // The upload URL carries its own authorisation; it must not get the Authorization header.
            let sent = self
                .api
                .agent
                .put(&session.upload_url)
                .header("Content-Length", size.to_string())
                .header("Content-Range", format!("bytes {offset}-{end}/{len}"))
                .send(&buf[..size]);
            classify(&format!("uploading {path}"), sent, graph_errors).map_err(|(_, e)| anyhow::Error::from(e))?;
            offset += size as u64;
            bytes(offset, len);
        }
        Ok(())
    }
}

impl FileStore for OneDriveFiles {
    fn read(&self, path: &str, dest: &mut dyn Write, bytes: &dyn Fn(u64, u64)) -> Result<bool> {
        let Some(response) = self.api.send_opt(&format!("downloading {path}"), |agent, auth| {
            agent.get(format!("{}/content", item(path))).header("Authorization", auth).call()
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
        // OneDrive makes missing parent folders itself when a file is uploaded to a path; only the app folder
        // has to have been opened once.
        self.open_app_folder()?;
        http::retry(&[ErrorKind::Offline, ErrorKind::Busy], || {
            if len > SIMPLE_LIMIT {
                return self.upload_session(path, len, open, bytes);
            }
            let mut data = Vec::with_capacity(len as usize);
            open()?.read_to_end(&mut data)?;
            self.api.send(&format!("uploading {path}"), |agent, auth| {
                agent
                    .put(format!("{}/content", item(path)))
                    .header("Authorization", auth)
                    .header("Content-Type", "application/octet-stream")
                    .send(&data[..])
            })?;
            bytes(len, len);
            Ok(())
        })
    }

    fn list_sized(&self, dir: &str) -> Result<Vec<(String, Option<u64>)>> {
        let first = format!("{}/children?$select=name,size,file&$top=999", item(dir));
        let items = storage::list_pages(dir, storage::MAX_LISTED, |next| {
            let url = next.unwrap_or_else(|| first.clone());
            let Some(response) = self.api.send_opt("listing files", |agent, auth| agent.get(&url).header("Authorization", auth).call())? else {
                return Ok((Vec::new(), None));
            };
            let page: Page = response.into_body().read_json()?;
            Ok((page.value, page.next))
        })?;
        Ok(files(items))
    }

    fn delete(&self, path: &str) -> Result<()> {
        self.api.send_opt("deleting", |agent, auth| agent.delete(item(path)).header("Authorization", auth).call())?;
        Ok(())
    }

    fn version(&self, path: &str) -> Result<Option<String>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Tagged {
            e_tag: Option<String>,
            file: Option<serde::de::IgnoredAny>,
        }
        let Some(response) = self.api.send_opt("reading a file's version", |agent, auth| {
            agent.get(format!("{}?$select=eTag,file", item(path))).header("Authorization", auth).call()
        })?
        else {
            return Ok(None);
        };
        let tagged: Tagged = response.into_body().read_json()?;
        Ok(tagged.file.and(tagged.e_tag))
    }

    fn delete_version(&self, path: &str, version: &str) -> Result<()> {
        // OneDrive refuses (412) once the file's eTag isn't this one.
        self.api.send("deleting", |agent, auth| agent.delete(item(path)).header("Authorization", auth).header("If-Match", version).call())?;
        Ok(())
    }

    fn location(&self) -> Result<String> {
        Ok("Apps/HearthSync".into())
    }

    fn location_url(&self) -> Result<Option<String>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Web {
            web_url: Option<String>,
        }
        let web: Web = self
            .api
            .send("reading the directory", |agent, auth| agent.get(format!("{ROOT}?$select=webUrl")).header("Authorization", auth).call())?
            .body_mut()
            .read_json()?;
        Ok(web.web_url)
    }
}

pub struct OneDrive {
    storage: Mutex<Option<Arc<Layout<OneDriveFiles>>>>,
}

impl OneDrive {
    pub fn new() -> OneDrive {
        OneDrive { storage: Mutex::new(None) }
    }
}

impl Default for OneDrive {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for OneDrive {
    fn id(&self) -> &'static str {
        "onedrive"
    }

    fn name(&self) -> &'static str {
        "OneDrive"
    }

    fn signed_in(&self) -> bool {
        OAUTH.signed_in()
    }

    fn sign_in(&self) -> Result<()> {
        OAUTH.sign_in().context("signing in to OneDrive")?;
        *self.storage.lock().unwrap() = None;
        Ok(())
    }

    fn sign_out(&self) -> Result<()> {
        *self.storage.lock().unwrap() = None;
        OAUTH.sign_out()
    }

    fn storage(&self) -> Result<Arc<dyn Storage>> {
        let mut storage = self.storage.lock().unwrap();
        let files = storage.get_or_insert_with(|| {
            Arc::new(Layout(OneDriveFiles { api: Api::new(&OAUTH, graph_errors), folders: Mutex::new(HashSet::new()) }))
        });
        Ok(files.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_in_a_listing_is_never_a_file() {
        let page: Page = serde_json::from_str(
            r#"{"value": [
                {"name": "a.zip", "size": 3, "file": {"mimeType": "application/zip"}},
                {"name": "b.zip", "size": 0, "folder": {"childCount": 2}}
            ], "@odata.nextLink": "https://graph.microsoft.com/next"}"#,
        )
        .unwrap();
        assert_eq!(page.next.as_deref(), Some("https://graph.microsoft.com/next"));
        assert_eq!(files(page.value), [("a.zip".to_string(), Some(3))]);
    }
}
