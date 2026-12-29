//! The sync files on Google Drive, in a "HearthSync" folder the app creates in the user's Drive. With the
//! drive.file scope the app sees only files it created, on any machine signed in to the same account.
//!
//! Inside it, a folder per game client (flavour):
//!
//! ```text
//! _forever_/head.json               who holds the settings, and which pieces make up the sync
//! _forever_/superseded/<name>.json  sessions cut off by a newer login
//! _forever_/pieces/<hash>.zip       one zip per addon folder, plus one for the settings
//! _forever_/backup/backup.json      the backup the user made on request (it shares the pieces)
//! _forever_/history.json            how far back History goes, once chosen
//! ```
//!
//! Versions up to 0.3.5 kept everything flat in the folder (`<flavour>.head.json`, `<flavour>.piece.<hash>.zip`,
//! `<flavour>.superseded.<name>.json`); the first look at a flavour moves those into this layout.

use crate::auth::Tokens;
use anyhow::{Context, Result, bail};
use hearthsync_core::errors::{ErrorKind, StorageError, kind_of};
use hearthsync_core::storage::{self, MAX_PIECE_BYTES, MAX_RECORD_BYTES, RecordLimits, Storage, download_bounded, piece_hash};
use hearthsync_core::sync::{Head, HistoryLength, PieceCopy, Remote, SyncState};
use hearthsync_net::http::{self, BACKOFF, Counting, Response, classify};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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
/// Google's own error reasons: a full Drive and rate limits come back as 403 with a reason in the body.
fn google_errors(status: u16, body: &str) -> Option<(bool, StorageError)> {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let error = &json["error"];
    let reason = error["errors"][0]["reason"].as_str().or_else(|| error["status"].as_str()).unwrap_or("");
    if status != 403 {
        return None;
    }
    if reason.contains("storageQuotaExceeded") || reason.contains("quotaExceeded") {
        return Some((false, StorageError::new(ErrorKind::Full, "Google Drive is full")));
    }
    if reason.contains("RateLimit") || reason.contains("rateLimit") {
        return Some((true, StorageError::new(ErrorKind::Busy, format!("Google Drive rate limit ({reason})"))));
    }
    None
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
    /// Drive's checksum of a file's bytes (any file the app uploads has one).
    md5_checksum: Option<String>,
}

/// The files among what a listing found, in its order (oldest first): a folder, a shortcut or a Google document
/// under a file's name (Drive's own kinds, application/vnd.google-apps.*) is never that file.
fn files_only(found: Vec<FileRef>) -> impl Iterator<Item = FileRef> {
    found.into_iter().filter(|f| !f.mime_type.starts_with("application/vnd.google-apps."))
}

/// The first (oldest) file of each name a listing found, in its order. Drive lets two files share a name (two
/// computers making one at once): the oldest is the one every computer reads and writes.
fn oldest_of_each(found: Vec<FileRef>) -> Vec<FileRef> {
    let mut seen = HashSet::new();
    files_only(found).filter(|f| seen.insert(f.name.clone())).collect()
}

/// The pieces a listing of a pieces folder found, by hash, with their sizes where Drive gives them.
fn pieces_of(found: Vec<FileRef>) -> BTreeMap<String, Option<u64>> {
    let size = |f: &FileRef| f.size.as_deref().and_then(|s| s.parse().ok());
    oldest_of_each(found).iter().filter_map(|f| Some((piece_hash(&f.name)?.to_string(), size(f)))).collect()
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
        DriveRemote { tokens, agent: http::agent(), folder: Mutex::new(None), subfolders: Mutex::new(HashMap::new()) }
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
            match classify(what, request(&self.agent, &auth), google_errors) {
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

    /// What a search finds, oldest first, a page at a time and never past `storage::MAX_LISTED`.
    fn query(&self, query: &str) -> Result<Vec<FileRef>> {
        storage::list_pages("a directory on Google Drive", storage::MAX_LISTED, |page| {
            let list: FileList = self
                .send("listing files", |agent, auth| {
                    let mut request = agent
                        .get(API)
                        .header("Authorization", auth)
                        .query("q", query)
                        .query("fields", "nextPageToken,files(id,name,mimeType,size,md5Checksum)")
                        .query("orderBy", "createdTime")
                        .query("pageSize", "1000");
                    if let Some(token) = &page {
                        request = request.query("pageToken", token);
                    }
                    request.call()
                })?
                .body_mut()
                .read_json()?;
            Ok((list.files, list.next_page_token))
        })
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
            self.send("tagging directory", |agent, auth| {
                agent
                    .patch(format!("{API}/{}", f.id))
                    .header("Authorization", auth)
                    .send_json(serde_json::json!({ "appProperties": { FOLDER_TAG: "root" } }))
            })?;
            f.id
        } else {
            let created: FileRef = self
                .send("creating directory", |agent, auth| {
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
                .send("reading directory", |agent, auth| {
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
            anyhow::bail!("Directory name must be 1 to 100 characters.");
        }
        let id = self.folder()?;
        self.send("renaming directory", |agent, auth| {
            agent.patch(format!("{API}/{id}")).header("Authorization", auth).send_json(serde_json::json!({ "name": name }))
        })?;
        Ok(())
    }

    /// Everything directly inside a folder.
    fn children(&self, parent: &str) -> Result<Vec<FileRef>> {
        self.query(&format!("{} in parents and trashed = false", quoted(parent)))
    }

    /// The files named `name` in `parent`, oldest first (`oldest_of_each`): a folder of that name isn't one.
    fn files_named(&self, parent: &str, name: &str) -> Result<Vec<FileRef>> {
        let query = format!("name = {} and {} in parents and trashed = false", quoted(name), quoted(parent));
        Ok(files_only(self.query(&query)?).collect())
    }

    /// The file named `name` in `parent` that's read and written: the oldest of that name.
    fn file_in(&self, parent: &str, name: &str) -> Result<Option<String>> {
        Ok(self.files_named(parent, name)?.into_iter().next().map(|f| f.id))
    }

    /// Deletes every file named `name` in `parent`, a second of that name included; fine when there's none.
    fn delete_named(&self, parent: &str, name: &str) -> Result<()> {
        for file in self.files_named(parent, name)? {
            self.delete_id(&file.id)?;
        }
        Ok(())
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
                        .send("creating a directory", |agent, auth| {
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

    fn download_id(&self, id: &str) -> Result<ureq::Body> {
        let response = self.send("downloading", |agent, auth| {
            agent.get(format!("{API}/{id}")).header("Authorization", auth).query("alt", "media").call()
        })?;
        Ok(response.into_body())
    }

    /// A record's bytes by its file's id (`name` for errors), `None` when it went meanwhile; one past
    /// `MAX_RECORD_BYTES` is refused as damaged.
    fn read_bytes_id(&self, id: &str, name: &str) -> Result<Option<Vec<u8>>> {
        let body = match self.download_id(id) {
            Err(e) if kind_of(&e) == ErrorKind::NotFound => return Ok(None),
            body => body?,
        };
        let bytes = body.into_with_config().limit(MAX_RECORD_BYTES).read_to_vec().map_err(|e| match e {
            ureq::Error::BodyExceedsLimit(_) => StorageError::new(ErrorKind::Damaged, format!("{name} is too large to be HearthSync's")),
            e => StorageError::new(ErrorKind::Offline, format!("downloading {name}: {e}")),
        })?;
        Ok(Some(bytes))
    }

    /// A small JSON file in `parent`, parsed; None when it isn't there.
    fn read_json_in<T: serde::de::DeserializeOwned>(&self, parent: &str, name: &str) -> Result<Option<T>> {
        let Some(id) = self.file_in(parent, name)? else { return Ok(None) };
        self.read_bytes_id(&id, name)?.map(|bytes| storage::parse_record(name, &bytes)).transpose()
    }

    /// The spare copies and earlier uploads, within `limits` (`storage::read_records`), each read by its file's id.
    fn records(&self, flavour: &str, limits: &RecordLimits) -> Result<Vec<(String, SyncState)>> {
        self.again(|| {
            let place = format!("{flavour}/superseded");
            let Some(dir) = self.path(&place, false)? else { return Ok(Vec::new()) };
            let found = oldest_of_each(self.children(&dir)?);
            let ids: HashMap<&str, &str> = found.iter().map(|f| (f.name.as_str(), f.id.as_str())).collect();
            storage::read_records(&place, found.iter().map(|f| f.name.clone()), limits, |file| self.read_bytes_id(ids[file], file))
        })
    }

    fn upload_in(&self, parent: &str, name: &str, mime: &str, data: &[u8]) -> Result<()> {
        let open = || -> Result<Box<dyn Read + '_>> { Ok(Box::new(std::io::Cursor::new(data))) };
        self.upload_reader(parent, name, mime, data.len() as u64, true, &open, &|_, _| {})
    }

    /// Creates a file, or with `replace` puts new bytes in the one of that name, with a resumable upload (an addon
    /// piece can run to tens of MB), reporting `bytes(done, total)` as it goes. A transfer cut off midway starts
    /// again in a fresh upload session, from `open` again, up to four times.
    fn upload_reader<'a>(
        &self,
        parent: &str,
        name: &str,
        mime: &str,
        len: u64,
        replace: bool,
        open: &dyn Fn() -> Result<Box<dyn Read + 'a>>,
        bytes: &dyn Fn(u64, u64),
    ) -> Result<()> {
        http::retry(&[ErrorKind::Offline, ErrorKind::Busy], || self.upload_once(parent, name, mime, len, replace, open, bytes))
    }

    fn upload_once<'a>(
        &self,
        parent: &str,
        name: &str,
        mime: &str,
        len: u64,
        replace: bool,
        open: &dyn Fn() -> Result<Box<dyn Read + 'a>>,
        bytes: &dyn Fn(u64, u64),
    ) -> Result<()> {
        let existing = if replace { self.file_in(parent, name)? } else { None };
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
        let mut counting = Counting::new(&mut *reader, len, bytes);
        let sent = self.agent
            .put(&session)
            .header("Content-Type", mime)
            .header("Content-Length", len.to_string())
            .send(ureq::SendBody::from_reader(&mut counting));
        classify(&format!("uploading {name}"), sent, google_errors).map_err(|(_, e)| anyhow::Error::from(e))?;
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
            let parent = self.path(&dir, true)?.context("creating a directory")?;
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
            let dir = self.path(flavour, true)?.context("creating a directory")?;
            self.upload_in(&dir, "head.json", "application/json", &data)
        })
    }

    fn list_pieces(&self, flavour: &str) -> Result<BTreeSet<String>> {
        self.again(|| {
            let Some(dir) = self.path(&format!("{flavour}/pieces"), false)? else { return Ok(BTreeSet::new()) };
            Ok(pieces_of(self.children(&dir)?).into_keys().collect())
        })
    }

    fn piece_sizes(&self, flavour: &str) -> Result<BTreeMap<String, u64>> {
        self.again(|| {
            let Some(dir) = self.path(&format!("{flavour}/pieces"), false)? else { return Ok(BTreeMap::new()) };
            Ok(pieces_of(self.children(&dir)?).into_iter().filter_map(|(hash, size)| Some((hash, size?))).collect())
        })
    }

    fn get_piece(&self, flavour: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<PieceCopy> {
        // A download cut off midway starts again, up to four times.
        http::retry(&[ErrorKind::Offline], || {
            let once = || -> Result<PieceCopy> {
                let dir = self.path(&format!("{flavour}/pieces"), false)?.context("no pieces on Drive")?;
                let file = self
                    .files_named(&dir, &format!("{hash}.zip"))?
                    .into_iter()
                    .next()
                    .ok_or_else(|| StorageError::new(ErrorKind::NotFound, format!("piece {hash} is missing on Drive")))?;
                let body = self.download_id(&file.id)?;
                let total = body.content_length().unwrap_or(0);
                if total > MAX_PIECE_BYTES {
                    bail!(StorageError::new(ErrorKind::Damaged, format!("piece {hash} is larger than {MAX_PIECE_BYTES} bytes; not downloaded")));
                }
                let mut reader = body.into_reader();
                let mut counting = Counting::new(&mut reader, total, bytes);
                download_bounded(dest, MAX_PIECE_BYTES, |file| {
                    std::io::copy(&mut counting, file)
                        .map_err(|e| StorageError::new(ErrorKind::Offline, format!("downloading a piece: {e}")).into())
                })?;
                // That file, with those bytes: a copy put back since is another file, or other bytes in this one.
                Ok(PieceCopy(file.md5_checksum.map(|md5| format!("{} {md5}", file.id))))
            };
            self.again(once)
        })
    }

    fn put_piece(&self, flavour: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        let len = fs::metadata(src)?.len();
        let open = || -> Result<Box<dyn Read + '_>> { Ok(Box::new(fs::File::open(src)?)) };
        self.again(|| {
            let dir = self.path(&format!("{flavour}/pieces"), true)?.context("creating a directory")?;
            // Always a new file, never new bytes in one there: a damaged copy is removed by its id once its checksum
            // was read again (`delete_damaged_piece`), which bytes put in that file meanwhile would be lost with. Two
            // of one name (two computers uploading it at once) are fine: the oldest is read, a removal takes both.
            self.upload_reader(&dir, &format!("{hash}.zip"), "application/zip", len, false, &open, bytes)
        })
    }

    fn delete_piece(&self, flavour: &str, hash: &str) -> Result<()> {
        match self.path(&format!("{flavour}/pieces"), false)? {
            Some(dir) => self.delete_named(&dir, &format!("{hash}.zip")),
            None => Ok(()),
        }
    }

    fn delete_damaged_piece(&self, _flavour: &str, _hash: &str, copy: &PieceCopy) -> Result<bool> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Now {
            md5_checksum: Option<String>,
            #[serde(default)]
            trashed: bool,
        }
        let Some((id, md5)) = copy.0.as_deref().and_then(|c| c.split_once(' ')) else { return Ok(false) };
        let read = self.send("reading a file", |agent, auth| {
            agent.get(format!("{API}/{id}")).header("Authorization", auth).query("fields", "md5Checksum,trashed").call()
        });
        let now: Now = match read {
            Err(e) if kind_of(&e) == ErrorKind::NotFound => return Ok(false),
            read => read?.body_mut().read_json()?,
        };
        // No computer puts other bytes in a piece's file (`put_piece` makes a new one), so these are still its bytes
        // when it's removed; only another program changing the file in place could come in between.
        if now.trashed || now.md5_checksum.as_deref() != Some(md5) {
            return Ok(false);
        }
        self.delete_id(id)?;
        Ok(true)
    }

    fn put_superseded(&self, flavour: &str, name: &str, sync: &SyncState) -> Result<()> {
        let data = serde_json::to_vec(sync)?;
        self.again(|| {
            let dir = self.path(&format!("{flavour}/superseded"), true)?.context("creating a directory")?;
            self.upload_in(&dir, &format!("{name}.json"), "application/json", &data)
        })
    }

    fn list_superseded(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        self.records(flavour, &storage::HISTORY_LIMITS)
    }

    fn list_superseded_for_cleanup(&self, flavour: &str) -> Result<Vec<(String, SyncState)>> {
        self.records(flavour, &storage::CLEANUP_LIMITS)
    }

    fn delete_superseded(&self, flavour: &str, name: &str) -> Result<()> {
        match self.path(&format!("{flavour}/superseded"), false)? {
            Some(dir) => self.delete_named(&dir, &format!("{name}.json")),
            None => Ok(()),
        }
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
            let dir = self.path(&format!("{flavour}/backup"), true)?.context("creating a directory")?;
            self.upload_in(&dir, "backup.json", "application/json", &data)
        })
    }

    fn delete_backup(&self, flavour: &str) -> Result<()> {
        self.again(|| {
            let Some(dir) = self.path(&format!("{flavour}/backup"), false)? else { return Ok(()) };
            self.delete_named(&dir, "backup.json")
        })
    }

    fn get_history_length(&self, flavour: &str) -> Result<Option<HistoryLength>> {
        self.again(|| match self.path(flavour, false)? {
            Some(dir) => self.read_json_in(&dir, "history.json"),
            None => Ok(None),
        })
    }

    fn put_history_length(&self, flavour: &str, length: &HistoryLength) -> Result<()> {
        let data = serde_json::to_vec_pretty(length)?;
        self.again(|| {
            let dir = self.path(flavour, true)?.context("creating a directory")?;
            self.upload_in(&dir, "history.json", "application/json", &data)
        })
    }
}

impl Storage for DriveRemote {
    fn location(&self) -> Result<String> {
        self.folder_name()
    }

    fn can_rename(&self) -> bool {
        true
    }

    fn rename_location(&self, name: &str) -> Result<()> {
        self.rename_folder(name)
    }

    fn location_url(&self) -> Result<Option<String>> {
        Ok(Some(self.folder_url()?))
    }

    fn delete_flavour(&self, flavour: &str) -> Result<()> {
        self.forget(flavour).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(id: &str, name: &str, mime: &str, size: u64) -> FileRef {
        FileRef { id: id.into(), name: name.into(), mime_type: mime.into(), size: Some(size.to_string()), md5_checksum: None }
    }

    #[test]
    fn a_folder_under_a_piece_name_is_never_the_piece() {
        let hash = "a".repeat(64);
        let listed = vec![found("1", &format!("{hash}.zip"), FOLDER_MIME, 0)];
        assert!(pieces_of(listed).is_empty());
        let named = vec![found("1", "head.json", FOLDER_MIME, 0), found("2", "head.json", "application/json", 9)];
        assert_eq!(files_only(named).map(|f| f.id).collect::<Vec<_>>(), ["2"], "a folder named like a record isn't it");
    }

    #[test]
    fn a_shortcut_or_a_google_document_under_a_piece_name_is_never_the_piece() {
        let hash = "c".repeat(64);
        let name = format!("{hash}.zip");
        for mime in ["application/vnd.google-apps.shortcut", "application/vnd.google-apps.document"] {
            assert!(pieces_of(vec![found("1", &name, mime, 0)]).is_empty(), "{mime}");
        }
        // The oldest of the name a shortcut, then the piece: the piece is the one read.
        let listed = vec![found("short", &name, "application/vnd.google-apps.shortcut", 0), found("zip", &name, "application/zip", 7)];
        assert_eq!(pieces_of(listed), BTreeMap::from([(hash, Some(7))]));
        let records = vec![found("doc", "head.json", "application/vnd.google-apps.document", 0), found("json", "head.json", "application/json", 9)];
        assert_eq!(files_only(records).map(|f| f.id).collect::<Vec<_>>(), ["json"]);
    }

    #[test]
    fn of_two_files_under_one_name_the_oldest_counts() {
        let hash = "b".repeat(64);
        // Listed oldest first, as every query asks Drive to.
        let listed = vec![found("old", &format!("{hash}.zip"), "application/zip", 3), found("new", &format!("{hash}.zip"), "application/zip", 5)];
        assert_eq!(pieces_of(listed), BTreeMap::from([(hash.clone(), Some(3))]));
        let records = vec![found("1", "PC-1.json", "application/json", 9), found("2", "PC-1.json", "application/json", 9)];
        assert_eq!(oldest_of_each(records).iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["1"]);
    }
}
