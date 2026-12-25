//! The sync files on Google Drive, in a "HearthSync" folder the app creates in the user's Drive. With the
//! drive.file scope the app sees only files it created, on any machine signed in to the same account.

use crate::auth::Tokens;
use anyhow::{Context, Result};
use hearthsync_core::sync::{Head, Remote};
use serde::Deserialize;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

const API: &str = "https://www.googleapis.com/drive/v3/files";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
const FOLDER_NAME: &str = "HearthSync";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";

#[derive(Deserialize)]
struct FileList {
    files: Vec<FileRef>,
}

#[derive(Deserialize)]
struct FileRef {
    id: String,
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

    fn find(&self, query: &str) -> Result<Option<String>> {
        let list: FileList = ureq::get(API)
            .header("Authorization", &self.auth()?)
            .query("q", query)
            .query("fields", "files(id)")
            .query("orderBy", "createdTime")
            .call()?
            .body_mut()
            .read_json()?;
        Ok(list.files.into_iter().next().map(|f| f.id))
    }

    fn folder(&self) -> Result<String> {
        let mut folder = self.folder.lock().unwrap();
        if let Some(id) = folder.as_ref() {
            return Ok(id.clone());
        }
        let query = format!("name = {} and mimeType = '{FOLDER_MIME}' and trashed = false", quoted(FOLDER_NAME));
        let id = match self.find(&query)? {
            Some(id) => id,
            None => {
                let created: FileRef = ureq::post(API)
                    .header("Authorization", &self.auth()?)
                    .query("fields", "id")
                    .send_json(serde_json::json!({ "name": FOLDER_NAME, "mimeType": FOLDER_MIME }))?
                    .body_mut()
                    .read_json()?;
                created.id
            }
        };
        *folder = Some(id.clone());
        Ok(id)
    }

    fn file_id(&self, name: &str) -> Result<Option<String>> {
        let query = format!("name = {} and {} in parents and trashed = false", quoted(name), quoted(&self.folder()?));
        self.find(&query)
    }

    fn download(&self, name: &str) -> Result<Option<ureq::Body>> {
        let Some(id) = self.file_id(name)? else { return Ok(None) };
        let response =
            ureq::get(format!("{API}/{id}")).header("Authorization", &self.auth()?).query("alt", "media").call()?;
        Ok(Some(response.into_body()))
    }

    /// Creates or replaces a file with a resumable upload (bundles run to tens of MB).
    fn upload(&self, name: &str, mime: &str, data: &[u8]) -> Result<()> {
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
        ureq::put(&session).header("Content-Type", mime).send(data)?;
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

    fn get_bundle(&self, flavour: &str, dest: &Path) -> Result<()> {
        let body = self.download(&format!("{flavour}.bundle.zip"))?.context("no bundle on Drive")?;
        std::io::copy(&mut body.into_reader(), &mut fs::File::create(dest)?)?;
        Ok(())
    }

    fn put_bundle(&self, flavour: &str, src: &Path) -> Result<()> {
        self.upload(&format!("{flavour}.bundle.zip"), "application/zip", &fs::read(src)?)
    }

    fn put_superseded(&self, flavour: &str, name: &str, src: &Path) -> Result<()> {
        self.upload(&format!("{flavour}.superseded.{name}"), "application/zip", &fs::read(src)?)
    }
}
