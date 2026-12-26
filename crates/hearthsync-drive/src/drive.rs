//! The sync files on Google Drive, in a "HearthSync" folder the app creates in the user's Drive. With the
//! drive.file scope the app sees only files it created, on any machine signed in to the same account.
//!
//! Per flavour: `<flavour>.head.json`, one `<flavour>.piece.<hash>.zip` per piece, and
//! `<flavour>.superseded.<name>.json` for sessions cut off by a newer login.

use crate::auth::Tokens;
use anyhow::{Context, Result};
use hearthsync_core::sync::{Head, Remote, SyncState};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

const API: &str = "https://www.googleapis.com/drive/v3/files";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
/// The Drive folder holding the sync files, at the top of My Drive.
pub const FOLDER_NAME: &str = "HearthSync";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
/// The appProperties key that marks the app's own folder.
const FOLDER_TAG: &str = "hearthsync";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileList {
    files: Vec<FileRef>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct FileRef {
    id: String,
    #[serde(default)]
    name: String,
}

/// Passes reads through and reports how many bytes have gone by.
struct Counting<'a> {
    inner: &'a mut dyn Read,
    done: u64,
    total: u64,
    bytes: &'a dyn Fn(u64, u64),
}

impl Read for Counting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.done += n as u64;
        (self.bytes)(self.done, self.total);
        Ok(n)
    }
}

pub struct DriveRemote {
    tokens: Tokens,
    folder: Mutex<Option<String>>,
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

impl DriveRemote {
    pub fn new(tokens: Tokens) -> DriveRemote {
        DriveRemote { tokens, folder: Mutex::new(None) }
    }

    fn auth(&self) -> Result<String> {
        Ok(format!("Bearer {}", self.tokens.access_token()?))
    }

    fn query(&self, query: &str) -> Result<Vec<FileRef>> {
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut request = ureq::get(API)
                .header("Authorization", &self.auth()?)
                .query("q", query)
                .query("fields", "nextPageToken,files(id,name)")
                .query("orderBy", "createdTime")
                .query("pageSize", "1000");
            if let Some(token) = &page {
                request = request.query("pageToken", token);
            }
            let list: FileList = request.call()?.body_mut().read_json()?;
            out.extend(list.files);
            match list.next_page_token {
                Some(token) => page = Some(token),
                None => return Ok(out),
            }
        }
    }

    /// The app's folder, found by a hidden tag rather than its name, so the user can rename it or move it
    /// anywhere in their Drive and every computer still finds it. A folder from before the tag (found by the
    /// default name) gets tagged; with none, one is created under the default name.
    fn folder(&self) -> Result<String> {
        let mut folder = self.folder.lock().unwrap();
        if let Some(id) = folder.as_ref() {
            return Ok(id.clone());
        }
        let tagged = format!(
            "appProperties has {{ key = '{FOLDER_TAG}' and value = 'root' }} and mimeType = '{FOLDER_MIME}' and trashed = false"
        );
        let by_name = format!("name = {} and mimeType = '{FOLDER_MIME}' and trashed = false", quoted(FOLDER_NAME));
        let id = if let Some(f) = self.query(&tagged)?.into_iter().next() {
            f.id
        } else if let Some(f) = self.query(&by_name)?.into_iter().next() {
            ureq::patch(format!("{API}/{}", f.id))
                .header("Authorization", &self.auth()?)
                .send_json(serde_json::json!({ "appProperties": { FOLDER_TAG: "root" } }))?;
            f.id
        } else {
            let created: FileRef = ureq::post(API)
                .header("Authorization", &self.auth()?)
                .query("fields", "id")
                .send_json(serde_json::json!({
                    "name": FOLDER_NAME,
                    "mimeType": FOLDER_MIME,
                    "appProperties": { FOLDER_TAG: "root" },
                }))?
                .body_mut()
                .read_json()?;
            created.id
        };
        *folder = Some(id.clone());
        Ok(id)
    }

    /// The folder's current name, as the user may have renamed it in Drive.
    pub fn folder_name(&self) -> Result<String> {
        let file: FileRef = ureq::get(format!("{API}/{}", self.folder()?))
            .header("Authorization", &self.auth()?)
            .query("fields", "id,name")
            .call()?
            .body_mut()
            .read_json()?;
        Ok(file.name)
    }

    /// The folder's page on drive.google.com.
    pub fn folder_url(&self) -> Result<String> {
        Ok(format!("https://drive.google.com/drive/folders/{}", self.folder()?))
    }

    /// Renames the folder; other computers keep finding it by its tag.
    pub fn rename_folder(&self, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.len() > 100 {
            anyhow::bail!("The folder name must be 1 to 100 characters.");
        }
        ureq::patch(format!("{API}/{}", self.folder()?))
            .header("Authorization", &self.auth()?)
            .send_json(serde_json::json!({ "name": name }))?;
        Ok(())
    }

    /// Every file in the HearthSync folder whose name starts with `prefix`.
    fn files(&self, prefix: &str) -> Result<Vec<FileRef>> {
        let query = format!("{} in parents and trashed = false", quoted(&self.folder()?));
        Ok(self.query(&query)?.into_iter().filter(|f| f.name.starts_with(prefix)).collect())
    }

    fn file_id(&self, name: &str) -> Result<Option<String>> {
        let query = format!("name = {} and {} in parents and trashed = false", quoted(name), quoted(&self.folder()?));
        Ok(self.query(&query)?.into_iter().next().map(|f| f.id))
    }

    fn download(&self, name: &str) -> Result<Option<ureq::Body>> {
        let Some(id) = self.file_id(name)? else { return Ok(None) };
        let response =
            ureq::get(format!("{API}/{id}")).header("Authorization", &self.auth()?).query("alt", "media").call()?;
        Ok(Some(response.into_body()))
    }

    fn upload(&self, name: &str, mime: &str, data: &[u8]) -> Result<()> {
        self.upload_reader(name, mime, data.len() as u64, &mut std::io::Cursor::new(data), &|_, _| {})
    }

    /// Creates or replaces a file with a resumable upload (an addon piece can run to tens of MB), reporting
    /// `bytes(done, total)` as it goes.
    fn upload_reader(
        &self,
        name: &str,
        mime: &str,
        len: u64,
        reader: &mut dyn Read,
        bytes: &dyn Fn(u64, u64),
    ) -> Result<()> {
        let auth = self.auth()?;
        let start = match self.file_id(name)? {
            Some(id) => ureq::patch(format!("{UPLOAD}/{id}"))
                .header("Authorization", &auth)
                .query("uploadType", "resumable")
                .header("X-Upload-Content-Type", mime)
                .send_json(serde_json::json!({}))?,
            None => ureq::post(UPLOAD)
                .header("Authorization", &auth)
                .query("uploadType", "resumable")
                .header("X-Upload-Content-Type", mime)
                .send_json(serde_json::json!({ "name": name, "parents": [self.folder()?] }))?,
        };
        let session = start
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .context("Drive returned no upload session")?
            .to_string();
        let mut counting = Counting { inner: reader, done: 0, total: len, bytes };
        ureq::put(&session)
            .header("Content-Type", mime)
            .header("Content-Length", len.to_string())
            .send(ureq::SendBody::from_reader(&mut counting))?;
        Ok(())
    }

    /// Every file of one flavour (its head, pieces and superseded copies), as (name, size in bytes).
    pub fn flavour_files(&self, flavour: &str) -> Result<Vec<(String, u64)>> {
        let query = format!("{} in parents and trashed = false", quoted(&self.folder()?));
        let prefix = format!("{flavour}.");
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        loop {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Sized {
                name: String,
                size: Option<String>,
            }
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Page {
                files: Vec<Sized>,
                next_page_token: Option<String>,
            }
            let mut request = ureq::get(API)
                .header("Authorization", &self.auth()?)
                .query("q", &query)
                .query("fields", "nextPageToken,files(name,size)")
                .query("pageSize", "1000");
            if let Some(token) = &page {
                request = request.query("pageToken", token);
            }
            let list: Page = request.call()?.body_mut().read_json()?;
            out.extend(
                list.files
                    .into_iter()
                    .filter(|f| f.name.starts_with(&prefix))
                    .map(|f| (f.name, f.size.and_then(|s| s.parse().ok()).unwrap_or(0))),
            );
            match list.next_page_token {
                Some(token) => page = Some(token),
                None => return Ok(out),
            }
        }
    }

    /// Deletes every file of one flavour: its head, pieces and superseded copies. Returns how many.
    pub fn forget(&self, flavour: &str) -> Result<usize> {
        let files = self.files(&format!("{flavour}."))?;
        for file in &files {
            ureq::delete(format!("{API}/{}", file.id)).header("Authorization", &self.auth()?).call()?;
        }
        Ok(files.len())
    }

    fn delete(&self, name: &str) -> Result<()> {
        if let Some(id) = self.file_id(name)? {
            ureq::delete(format!("{API}/{id}")).header("Authorization", &self.auth()?).call()?;
        }
        Ok(())
    }
}

impl Remote for DriveRemote {
    fn head(&self, flavour: &str) -> Result<Head> {
        match self.download(&format!("{flavour}.head.json"))? {
            Some(body) => Ok(serde_json::from_reader(body.into_reader())?),
            None => Ok(Head::default()),
        }
    }

    fn put_head(&self, flavour: &str, head: &Head) -> Result<()> {
        self.upload(&format!("{flavour}.head.json"), "application/json", &serde_json::to_vec_pretty(head)?)
    }

    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>> {
        let prefix = format!("{flavour}.piece.");
        Ok(self
            .files(&prefix)?
            .into_iter()
            .filter_map(|f| f.name.strip_prefix(&prefix)?.strip_suffix(".zip").map(str::to_string))
            .collect())
    }

    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let body = self.download(&format!("{flavour}.piece.{hash}.zip"))?.context("piece missing on Drive")?;
        let total = body.content_length().unwrap_or(0);
        let mut reader = body.into_reader();
        let mut counting = Counting { inner: &mut reader, done: 0, total, bytes };
        std::io::copy(&mut counting, &mut fs::File::create(dest)?)?;
        Ok(())
    }

    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let len = fs::metadata(src)?.len();
        let mut file = fs::File::open(src)?;
        self.upload_reader(&format!("{flavour}.piece.{hash}.zip"), "application/zip", len, &mut file, bytes)
    }

    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        self.delete(&format!("{flavour}.piece.{hash}.zip"))
    }

    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        self.upload(&format!("{flavour}.superseded.{name}.json"), "application/json", &serde_json::to_vec(sync)?)
    }

    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        let prefix = format!("{flavour}.superseded.");
        let mut out = Vec::new();
        for file in self.files(&prefix)? {
            let Some(name) = file.name.strip_prefix(&prefix).and_then(|n| n.strip_suffix(".json")) else { continue };
            if let Some(body) = self.download(&file.name)? {
                out.push((name.to_string(), serde_json::from_reader(body.into_reader())?));
            }
        }
        Ok(out)
    }

    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()> {
        self.delete(&format!("{flavour}.superseded.{name}.json"))
    }
}
