//! The sync files on Google Drive, in a "HearthSync" folder the app creates in the user's Drive. With the
//! drive.file scope the app sees only files it created, on any machine signed in to the same account.
//!
//! Inside it, a folder per game client (flavour):
//!
//!     _forever_/head.json               who holds the settings, and which pieces make up the sync
//!     _forever_/superseded/<name>.json  sessions cut off by a newer login
//!     _forever_/pieces/<hash>.zip       one zip per addon folder, plus one for the settings
//!     _forever_/backup/backup.json      the backup the user made on request (it shares the pieces)
//!
//! Versions up to 0.3.5 kept everything flat in the folder (`<flavour>.head.json`, `<flavour>.piece.<hash>.zip`,
//! `<flavour>.superseded.<name>.json`); the first look at a flavour moves those into this layout.

use crate::auth::Tokens;
use anyhow::{Context, Result};
use hearthsync_core::sync::{Head, Remote, SyncState};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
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
#[serde(rename_all = "camelCase")]
struct FileRef {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    mime_type: String,
    size: Option<String>,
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
    /// Sub-folder ids by path ("_forever_/1.60.1").
    subfolders: Mutex<HashMap<String, String>>,
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

impl DriveRemote {
    pub fn new(tokens: Tokens) -> DriveRemote {
        DriveRemote { tokens, folder: Mutex::new(None), subfolders: Mutex::new(HashMap::new()) }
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
                .query("fields", "nextPageToken,files(id,name,mimeType,size)")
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

    /// Everything directly inside a folder.
    fn children(&self, parent: &str) -> Result<Vec<FileRef>> {
        self.query(&format!("{} in parents and trashed = false", quoted(parent)))
    }

    fn file_in(&self, parent: &str, name: &str) -> Result<Option<String>> {
        let query = format!("name = {} and {} in parents and trashed = false", quoted(name), quoted(parent));
        Ok(self.query(&query)?.into_iter().next().map(|f| f.id))
    }

    /// The folder at `path` ("_forever_/1.60.1/superseded") under the app's folder; created when `create`.
    fn path(&self, path: &str, create: bool) -> Result<Option<String>> {
        let mut parent = self.folder()?;
        let mut walked = String::new();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            walked = if walked.is_empty() { part.to_string() } else { format!("{walked}/{part}") };
            if let Some(id) = self.subfolders.lock().unwrap().get(&walked) {
                parent = id.clone();
                continue;
            }
            let query = format!(
                "name = {} and {} in parents and mimeType = '{FOLDER_MIME}' and trashed = false",
                quoted(part),
                quoted(&parent)
            );
            let id = match self.query(&query)?.into_iter().next() {
                Some(f) => f.id,
                None if create => {
                    let created: FileRef = ureq::post(API)
                        .header("Authorization", &self.auth()?)
                        .query("fields", "id")
                        .send_json(serde_json::json!({ "name": part, "mimeType": FOLDER_MIME, "parents": [parent] }))?
                        .body_mut()
                        .read_json()?;
                    created.id
                }
                None => return Ok(None),
            };
            self.subfolders.lock().unwrap().insert(walked.clone(), id.clone());
            parent = id;
        }
        Ok(Some(parent))
    }

    fn download_in(&self, parent: &str, name: &str) -> Result<Option<ureq::Body>> {
        let Some(id) = self.file_in(parent, name)? else { return Ok(None) };
        let response =
            ureq::get(format!("{API}/{id}")).header("Authorization", &self.auth()?).query("alt", "media").call()?;
        Ok(Some(response.into_body()))
    }

    fn upload_in(&self, parent: &str, name: &str, mime: &str, data: &[u8]) -> Result<()> {
        self.upload_reader(parent, name, mime, data.len() as u64, &mut std::io::Cursor::new(data), &|_, _| {})
    }

    /// Creates or replaces a file with a resumable upload (an addon piece can run to tens of MB), reporting
    /// `bytes(done, total)` as it goes.
    fn upload_reader(
        &self,
        parent: &str,
        name: &str,
        mime: &str,
        len: u64,
        reader: &mut dyn Read,
        bytes: &dyn Fn(u64, u64),
    ) -> Result<()> {
        let auth = self.auth()?;
        let start = match self.file_in(parent, name)? {
            Some(id) => ureq::patch(format!("{UPLOAD}/{id}"))
                .header("Authorization", &auth)
                .query("uploadType", "resumable")
                .header("X-Upload-Content-Type", mime)
                .send_json(serde_json::json!({}))?,
            None => ureq::post(UPLOAD)
                .header("Authorization", &auth)
                .query("uploadType", "resumable")
                .header("X-Upload-Content-Type", mime)
                .send_json(serde_json::json!({ "name": name, "parents": [parent] }))?,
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

    fn delete_id(&self, id: &str) -> Result<()> {
        ureq::delete(format!("{API}/{id}")).header("Authorization", &self.auth()?).call()?;
        Ok(())
    }

    /// Moves a file into `parent` under a new name, on Drive's side (nothing is downloaded or uploaded).
    fn move_to(&self, id: &str, from: &str, parent: &str, name: &str) -> Result<()> {
        ureq::patch(format!("{API}/{id}"))
            .header("Authorization", &self.auth()?)
            .query("addParents", parent)
            .query("removeParents", from)
            .send_json(serde_json::json!({ "name": name }))?;
        Ok(())
    }

    /// Moves a flavour's files from the flat layout of 0.3.5 and older into `<flavour>/`. Returns how many
    /// files moved.
    fn migrate_flat(&self, flavour: &str) -> Result<usize> {
        let root = self.folder()?;
        let prefix = format!("{flavour}.");
        let flat: Vec<FileRef> =
            self.children(&root)?.into_iter().filter(|f| f.name.starts_with(&prefix)).collect();
        if flat.is_empty() {
            return Ok(0);
        }
        let mut moved = 0;
        for file in flat {
            let rest = &file.name[prefix.len()..];
            let (dir, name) = if rest == "head.json" {
                (flavour.to_string(), "head.json".to_string())
            } else if let Some(piece) = rest.strip_prefix("piece.") {
                (format!("{flavour}/pieces"), piece.to_string())
            } else if let Some(copy) = rest.strip_prefix("superseded.") {
                (format!("{flavour}/superseded"), copy.to_string())
            } else {
                continue; // e.g. the single-file bundle of 0.1.x, left for the user to delete
            };
            let parent = self.path(&dir, true)?.context("creating a folder")?;
            self.move_to(&file.id, &root, &parent, &name)?;
            moved += 1;
        }
        Ok(moved)
    }

    /// Every file of one flavour, flat leftovers included, as (path, size in bytes).
    pub fn flavour_files(&self, flavour: &str) -> Result<Vec<(String, u64)>> {
        let size = |f: &FileRef| f.size.as_deref().and_then(|s| s.parse().ok()).unwrap_or(0);
        let root = self.folder()?;
        let prefix = format!("{flavour}.");
        let mut out: Vec<(String, u64)> = self
            .children(&root)?
            .iter()
            .filter(|f| f.name.starts_with(&prefix))
            .map(|f| (f.name.clone(), size(f)))
            .collect();
        let mut stack: Vec<(String, String)> = match self.path(flavour, false)? {
            Some(id) => vec![(flavour.to_string(), id)],
            None => Vec::new(),
        };
        while let Some((path, id)) = stack.pop() {
            for child in self.children(&id)? {
                let child_path = format!("{path}/{}", child.name);
                if child.mime_type == FOLDER_MIME {
                    stack.push((child_path, child.id));
                } else {
                    out.push((child_path, size(&child)));
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Everything in the app's folder, as (path, size in bytes): what delete_everything would remove.
    pub fn all_files(&self) -> Result<Vec<(String, u64)>> {
        let size = |f: &FileRef| f.size.as_deref().and_then(|s| s.parse().ok()).unwrap_or(0);
        let mut out = Vec::new();
        let mut stack = vec![(String::new(), self.folder()?)];
        while let Some((path, id)) = stack.pop() {
            for child in self.children(&id)? {
                let child_path = if path.is_empty() { child.name.clone() } else { format!("{path}/{}", child.name) };
                if child.mime_type == FOLDER_MIME {
                    stack.push((child_path, child.id));
                } else {
                    out.push((child_path, size(&child)));
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Deletes the app's whole folder and everything in it; the next sync starts from nothing.
    pub fn delete_everything(&self) -> Result<usize> {
        let count = self.all_files()?.len();
        let id = self.folder()?;
        self.delete_id(&id)?;
        *self.folder.lock().unwrap() = None;
        self.subfolders.lock().unwrap().clear();
        Ok(count)
    }

    /// Deletes every file of one flavour: its folder and any flat leftovers. Returns how many files.
    pub fn forget(&self, flavour: &str) -> Result<usize> {
        let count = self.flavour_files(flavour)?.len();
        let root = self.folder()?;
        let prefix = format!("{flavour}.");
        for file in self.children(&root)?.into_iter().filter(|f| f.name.starts_with(&prefix)) {
            self.delete_id(&file.id)?;
        }
        if let Some(id) = self.path(flavour, false)? {
            self.delete_id(&id)?; // deletes everything inside it too
            self.subfolders.lock().unwrap().retain(|k, _| k != flavour && !k.starts_with(&format!("{flavour}/")));
        }
        Ok(count)
    }
}

impl Remote for DriveRemote {
    fn head(&self, flavour: &str) -> Result<Head> {
        let read = |dir: Option<String>| -> Result<Option<Head>> {
            let Some(dir) = dir else { return Ok(None) };
            match self.download_in(&dir, "head.json")? {
                Some(body) => Ok(Some(serde_json::from_reader(body.into_reader())?)),
                None => Ok(None),
            }
        };
        if let Some(head) = read(self.path(flavour, false)?)? {
            return Ok(head);
        }
        // First look under this layout: bring over the flat files of 0.3.5 and older, if any.
        if self.migrate_flat(flavour)? > 0 {
            return Ok(read(self.path(flavour, false)?)?.unwrap_or_default());
        }
        Ok(Head::default())
    }

    fn put_head(&self, flavour: &str, head: &Head) -> Result<()> {
        let dir = self.path(flavour, true)?.context("creating a folder")?;
        self.upload_in(&dir, "head.json", "application/json", &serde_json::to_vec_pretty(head)?)
    }

    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>> {
        let Some(dir) = self.path(&format!("{flavour}/pieces"), false)? else { return Ok(BTreeSet::new()) };
        Ok(self.children(&dir)?.into_iter().filter_map(|f| f.name.strip_suffix(".zip").map(str::to_string)).collect())
    }

    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let dir = self.path(&format!("{flavour}/pieces"), false)?.context("no pieces on Drive")?;
        let body = self.download_in(&dir, &format!("{hash}.zip"))?.context("piece missing on Drive")?;
        let total = body.content_length().unwrap_or(0);
        let mut reader = body.into_reader();
        let mut counting = Counting { inner: &mut reader, done: 0, total, bytes };
        std::io::copy(&mut counting, &mut fs::File::create(dest)?)?;
        Ok(())
    }

    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let dir = self.path(&format!("{flavour}/pieces"), true)?.context("creating a folder")?;
        let len = fs::metadata(src)?.len();
        let mut file = fs::File::open(src)?;
        self.upload_reader(&dir, &format!("{hash}.zip"), "application/zip", len, &mut file, bytes)
    }

    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        if let Some(dir) = self.path(&format!("{flavour}/pieces"), false)? {
            if let Some(id) = self.file_in(&dir, &format!("{hash}.zip"))? {
                self.delete_id(&id)?;
            }
        }
        Ok(())
    }

    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        let dir = self.path(&format!("{flavour}/superseded"), true)?.context("creating a folder")?;
        self.upload_in(&dir, &format!("{name}.json"), "application/json", &serde_json::to_vec(sync)?)
    }

    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        let Some(dir) = self.path(&format!("{flavour}/superseded"), false)? else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for file in self.children(&dir)? {
            let Some(name) = file.name.strip_suffix(".json") else { continue };
            if let Some(body) = self.download_in(&dir, &file.name)? {
                out.push((name.to_string(), serde_json::from_reader(body.into_reader())?));
            }
        }
        Ok(out)
    }

    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()> {
        if let Some(dir) = self.path(&format!("{flavour}/superseded"), false)? {
            if let Some(id) = self.file_in(&dir, &format!("{name}.json"))? {
                self.delete_id(&id)?;
            }
        }
        Ok(())
    }

    fn get_backup(&self, flavour: &str) -> Result<Option<SyncState>> {
        let Some(dir) = self.path(&format!("{flavour}/backup"), false)? else { return Ok(None) };
        match self.download_in(&dir, "backup.json")? {
            Some(body) => Ok(Some(serde_json::from_reader(body.into_reader())?)),
            None => Ok(None),
        }
    }

    fn put_backup(&self, flavour: &str, backup: &SyncState) -> Result<()> {
        let dir = self.path(&format!("{flavour}/backup"), true)?.context("creating a folder")?;
        self.upload_in(&dir, "backup.json", "application/json", &serde_json::to_vec_pretty(backup)?)
    }
}
