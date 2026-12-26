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
use hearthsync_core::errors::{ErrorKind, StorageError, damaged, kind_of};
use hearthsync_core::sync::{Head, Remote, SyncState};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

const API: &str = "https://www.googleapis.com/drive/v3/files";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
/// The Drive folder holding the sync files, at the top of My Drive.
pub const FOLDER_NAME: &str = "HearthSync";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
/// The appProperties key that marks the app's own folder.
const FOLDER_TAG: &str = "hearthsync";
/// Waits before the 2nd, 3rd and 4th try of a request that failed in a way worth retrying.
const BACKOFF: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(4), Duration::from_secs(12)];

type Response = ureq::http::Response<ureq::Body>;

/// Timeouts on every request, and HTTP error statuses handed back as responses so their reason can be read.
fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_resolve(Some(Duration::from_secs(20)))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(120)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .timeout_per_write(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// Google's reason for an error response ("storageQuotaExceeded", "userRateLimitExceeded"...).
fn google_reason(body: &str) -> String {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let error = &json["error"];
    error["errors"][0]["reason"]
        .as_str()
        .or_else(|| error["status"].as_str())
        .or_else(|| error["message"].as_str())
        .unwrap_or("")
        .to_string()
}

/// Sorts a failed request into a kind, and says whether trying again may help.
fn classify(what: &str, result: std::result::Result<Response, ureq::Error>) -> std::result::Result<Response, (bool, StorageError)> {
    let mut response = match result {
        Ok(response) => response,
        Err(e) => {
            let offline = matches!(
                e,
                ureq::Error::Io(_)
                    | ureq::Error::Timeout(_)
                    | ureq::Error::HostNotFound
                    | ureq::Error::ConnectionFailed
                    | ureq::Error::Protocol(_)
            );
            let kind = if offline { ErrorKind::Offline } else { ErrorKind::Other };
            return Err((offline, StorageError::new(kind, format!("{what}: {e}"))));
        }
    };
    let status = response.status().as_u16();
    if status < 400 {
        return Ok(response);
    }
    let reason = google_reason(&response.body_mut().read_to_string().unwrap_or_default());
    let detail = format!("{what}: HTTP {status} {reason}");
    let rate_limited = reason.contains("RateLimit") || reason.contains("rateLimit");
    Err(match status {
        401 => (true, StorageError::new(ErrorKind::SignedOut, detail)),
        403 if reason.contains("storageQuotaExceeded") || reason.contains("quotaExceeded") => {
            (false, StorageError::new(ErrorKind::Full, "Google Drive is full"))
        }
        403 if rate_limited => (true, StorageError::new(ErrorKind::Busy, detail)),
        404 => (false, StorageError::new(ErrorKind::NotFound, detail)),
        408 | 429 | 500..=599 => (true, StorageError::new(ErrorKind::Busy, detail)),
        _ => (false, StorageError::new(ErrorKind::Other, detail)),
    })
}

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
    agent: ureq::Agent,
    folder: Mutex<Option<String>>,
    /// Sub-folder ids by path ("_forever_/1.60.1").
    subfolders: Mutex<HashMap<String, String>>,
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

impl DriveRemote {
    pub fn new(tokens: Tokens) -> DriveRemote {
        DriveRemote { tokens, agent: agent(), folder: Mutex::new(None), subfolders: Mutex::new(HashMap::new()) }
    }

    fn auth(&self) -> Result<String> {
        Ok(format!("Bearer {}", self.tokens.access_token()?))
    }

    /// Sends a request, trying up to `tries` times on failures worth retrying (offline, rate limits, server
    /// errors, an access token that just expired). `request` gets the agent and the Authorization header.
    fn send_tries(
        &self,
        what: &str,
        tries: usize,
        request: impl Fn(&ureq::Agent, &str) -> std::result::Result<Response, ureq::Error>,
    ) -> Result<Response> {
        let mut attempt = 0;
        loop {
            let auth = self.auth()?;
            match classify(what, request(&self.agent, &auth)) {
                Ok(response) => return Ok(response),
                Err((retry, error)) => {
                    if error.kind == ErrorKind::SignedOut {
                        self.tokens.forget_access();
                    }
                    if !retry || attempt + 1 >= tries {
                        return Err(error.into());
                    }
                    std::thread::sleep(BACKOFF[attempt.min(BACKOFF.len() - 1)]);
                    attempt += 1;
                }
            }
        }
    }

    fn send(
        &self,
        what: &str,
        request: impl Fn(&ureq::Agent, &str) -> std::result::Result<Response, ureq::Error>,
    ) -> Result<Response> {
        self.send_tries(what, BACKOFF.len() + 1, request)
    }

    /// Forgets the folder ids it remembered (the folder was deleted or trashed); the next look finds or
    /// creates it again.
    fn forget_folders(&self) {
        *self.folder.lock().unwrap() = None;
        self.subfolders.lock().unwrap().clear();
    }

    /// Runs `op`, and once more after forgetting the remembered folders if something it expected is gone.
    fn again<T>(&self, op: impl Fn() -> Result<T>) -> Result<T> {
        match op() {
            Err(e) if kind_of(&e) == ErrorKind::NotFound => {
                self.forget_folders();
                op()
            }
            other => other,
        }
    }

    fn query(&self, query: &str) -> Result<Vec<FileRef>> {
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let list: FileList = self
                .send("listing files", |agent, auth| {
                    let mut request = agent
                        .get(API)
                        .header("Authorization", auth)
                        .query("q", query)
                        .query("fields", "nextPageToken,files(id,name,mimeType,size)")
                        .query("orderBy", "createdTime")
                        .query("pageSize", "1000");
                    if let Some(token) = &page {
                        request = request.query("pageToken", token);
                    }
                    request.call()
                })?
                .body_mut()
                .read_json()?;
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
            self.send("tagging the folder", |agent, auth| {
                agent
                    .patch(format!("{API}/{}", f.id))
                    .header("Authorization", auth)
                    .send_json(serde_json::json!({ "appProperties": { FOLDER_TAG: "root" } }))
            })?;
            f.id
        } else {
            let created: FileRef = self
                .send("creating the folder", |agent, auth| {
                    agent.post(API).header("Authorization", auth).query("fields", "id").send_json(serde_json::json!({
                        "name": FOLDER_NAME,
                        "mimeType": FOLDER_MIME,
                        "appProperties": { FOLDER_TAG: "root" },
                    }))
                })?
                .body_mut()
                .read_json()?;
            created.id
        };
        *folder = Some(id.clone());
        Ok(id)
    }

    /// The folder's current name, as the user may have renamed it in Drive. Also notices a folder deleted or
    /// trashed in Drive, so the next sync finds or creates one instead of writing into the trash.
    pub fn folder_name(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Named {
            name: String,
            #[serde(default)]
            trashed: bool,
        }
        let read = || -> Result<Named> {
            let id = self.folder()?;
            Ok(self
                .send("reading the folder", |agent, auth| {
                    agent.get(format!("{API}/{id}")).header("Authorization", auth).query("fields", "name,trashed").call()
                })?
                .body_mut()
                .read_json()?)
        };
        let named = self.again(read)?;
        if named.trashed {
            self.forget_folders();
            return Ok(read()?.name);
        }
        Ok(named.name)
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
        let id = self.folder()?;
        self.send("renaming the folder", |agent, auth| {
            agent.patch(format!("{API}/{id}")).header("Authorization", auth).send_json(serde_json::json!({ "name": name }))
        })?;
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
                    let created: FileRef = self
                        .send("creating a folder", |agent, auth| {
                            agent.post(API).header("Authorization", auth).query("fields", "id").send_json(
                                serde_json::json!({ "name": part, "mimeType": FOLDER_MIME, "parents": [parent] }),
                            )
                        })?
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
        let response = self.send("downloading", |agent, auth| {
            agent.get(format!("{API}/{id}")).header("Authorization", auth).query("alt", "media").call()
        })?;
        Ok(Some(response.into_body()))
    }

    /// A small JSON file in `parent`, parsed; None when it isn't there.
    fn read_json_in<T: serde::de::DeserializeOwned>(&self, parent: &str, name: &str) -> Result<Option<T>> {
        let Some(body) = self.download_in(parent, name)? else { return Ok(None) };
        let text = body.into_with_config().limit(16 << 20).read_to_string().map_err(|e| {
            StorageError::new(ErrorKind::Offline, format!("downloading {name}: {e}"))
        })?;
        Ok(Some(serde_json::from_str(&text).map_err(|e| damaged(name, e))?))
    }

    fn upload_in(&self, parent: &str, name: &str, mime: &str, data: &[u8]) -> Result<()> {
        let open = || -> Result<Box<dyn Read + '_>> { Ok(Box::new(std::io::Cursor::new(data))) };
        self.upload_reader(parent, name, mime, data.len() as u64, &open, &|_, _| {})
    }

    /// Creates or replaces a file with a resumable upload (an addon piece can run to tens of MB), reporting
    /// `bytes(done, total)` as it goes. A transfer cut off midway starts again in a fresh upload session,
    /// from `open` again, up to four times.
    fn upload_reader<'a>(
        &self,
        parent: &str,
        name: &str,
        mime: &str,
        len: u64,
        open: &dyn Fn() -> Result<Box<dyn Read + 'a>>,
        bytes: &dyn Fn(u64, u64),
    ) -> Result<()> {
        let mut attempt = 0;
        loop {
            match self.upload_once(parent, name, mime, len, open, bytes) {
                Err(e) if matches!(kind_of(&e), ErrorKind::Offline | ErrorKind::Busy) && attempt < BACKOFF.len() => {
                    std::thread::sleep(BACKOFF[attempt]);
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    fn upload_once<'a>(
        &self,
        parent: &str,
        name: &str,
        mime: &str,
        len: u64,
        open: &dyn Fn() -> Result<Box<dyn Read + 'a>>,
        bytes: &dyn Fn(u64, u64),
    ) -> Result<()> {
        let existing = self.file_in(parent, name)?;
        let start = self.send("starting an upload", |agent, auth| match &existing {
            Some(id) => agent
                .patch(format!("{UPLOAD}/{id}"))
                .header("Authorization", auth)
                .query("uploadType", "resumable")
                .header("X-Upload-Content-Type", mime)
                .send_json(serde_json::json!({})),
            None => agent
                .post(UPLOAD)
                .header("Authorization", auth)
                .query("uploadType", "resumable")
                .header("X-Upload-Content-Type", mime)
                .send_json(serde_json::json!({ "name": name, "parents": [parent] })),
        })?;
        let session = start
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .context("Drive returned no upload session")?
            .to_string();
        let mut reader = open()?;
        let mut counting = Counting { inner: &mut *reader, done: 0, total: len, bytes };
        let sent = self.agent
            .put(&session)
            .header("Content-Type", mime)
            .header("Content-Length", len.to_string())
            .send(ureq::SendBody::from_reader(&mut counting));
        classify(&format!("uploading {name}"), sent).map_err(|(_, e)| anyhow::Error::from(e))?;
        Ok(())
    }

    fn delete_id(&self, id: &str) -> Result<()> {
        match self.send("deleting", |agent, auth| agent.delete(format!("{API}/{id}")).header("Authorization", auth).call()) {
            Err(e) if kind_of(&e) == ErrorKind::NotFound => Ok(()), // already gone
            other => other.map(|_| ()),
        }
    }

    /// Moves a file into `parent` under a new name, on Drive's side (nothing is downloaded or uploaded).
    fn move_to(&self, id: &str, from: &str, parent: &str, name: &str) -> Result<()> {
        self.send("moving a file", |agent, auth| {
            agent
                .patch(format!("{API}/{id}"))
                .header("Authorization", auth)
                .query("addParents", parent)
                .query("removeParents", from)
                .send_json(serde_json::json!({ "name": name }))
        })?;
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
        self.again(|| {
            let read = |dir: Option<String>| -> Result<Option<Head>> {
                match dir {
                    Some(dir) => self.read_json_in(&dir, "head.json"),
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
        })
    }

    fn put_head(&self, flavour: &str, head: &Head) -> Result<()> {
        let data = serde_json::to_vec_pretty(head)?;
        self.again(|| {
            let dir = self.path(flavour, true)?.context("creating a folder")?;
            self.upload_in(&dir, "head.json", "application/json", &data)
        })
    }

    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>> {
        self.again(|| {
            let Some(dir) = self.path(&format!("{flavour}/pieces"), false)? else { return Ok(BTreeSet::new()) };
            Ok(self.children(&dir)?.into_iter().filter_map(|f| f.name.strip_suffix(".zip").map(str::to_string)).collect())
        })
    }

    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        // A download cut off midway starts again, up to four times.
        let mut attempt = 0;
        loop {
            let once = || -> Result<()> {
                let dir = self.path(&format!("{flavour}/pieces"), false)?.context("no pieces on Drive")?;
                let body = self
                    .download_in(&dir, &format!("{hash}.zip"))?
                    .ok_or_else(|| StorageError::new(ErrorKind::NotFound, format!("piece {hash} is missing on Drive")))?;
                let total = body.content_length().unwrap_or(0);
                let mut reader = body.into_reader();
                let mut counting = Counting { inner: &mut reader, done: 0, total, bytes };
                std::io::copy(&mut counting, &mut fs::File::create(dest)?)
                    .map_err(|e| StorageError::new(ErrorKind::Offline, format!("downloading a piece: {e}")))?;
                Ok(())
            };
            match self.again(once) {
                Err(e) if kind_of(&e) == ErrorKind::Offline && attempt < BACKOFF.len() => {
                    std::thread::sleep(BACKOFF[attempt]);
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let len = fs::metadata(src)?.len();
        let open = || -> Result<Box<dyn Read + '_>> { Ok(Box::new(fs::File::open(src)?)) };
        self.again(|| {
            let dir = self.path(&format!("{flavour}/pieces"), true)?.context("creating a folder")?;
            self.upload_reader(&dir, &format!("{hash}.zip"), "application/zip", len, &open, bytes)
        })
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
        let data = serde_json::to_vec(sync)?;
        self.again(|| {
            let dir = self.path(&format!("{flavour}/superseded"), true)?.context("creating a folder")?;
            self.upload_in(&dir, &format!("{name}.json"), "application/json", &data)
        })
    }

    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        self.again(|| {
            let Some(dir) = self.path(&format!("{flavour}/superseded"), false)? else { return Ok(Vec::new()) };
            let mut out = Vec::new();
            for file in self.children(&dir)? {
                let Some(name) = file.name.strip_suffix(".json") else { continue };
                // A damaged spare copy is skipped rather than blocking the cleanup.
                match self.read_json_in::<SyncState>(&dir, &file.name) {
                    Ok(Some(sync)) => out.push((name.to_string(), sync)),
                    Ok(None) => {}
                    Err(e) if kind_of(&e) == ErrorKind::Damaged => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(out)
        })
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
        self.again(|| match self.path(&format!("{flavour}/backup"), false)? {
            Some(dir) => self.read_json_in(&dir, "backup.json"),
            None => Ok(None),
        })
    }

    fn put_backup(&self, flavour: &str, backup: &SyncState) -> Result<()> {
        let data = serde_json::to_vec_pretty(backup)?;
        self.again(|| {
            let dir = self.path(&format!("{flavour}/backup"), true)?.context("creating a folder")?;
            self.upload_in(&dir, "backup.json", "application/json", &data)
        })
    }
}
