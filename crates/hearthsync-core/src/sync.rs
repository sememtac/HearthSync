//! Who holds the settings. A WoW account can only be logged in on one machine at a time, so the machine
//! where WoW last started is the authority: it claims the flavour when the game starts and uploads its
//! settings when the game exits; the other machines pull them while their game is closed. A session that
//! was cut off by a newer login elsewhere is uploaded as a superseded copy and never becomes the head.

use crate::bundle::{self, Manifest, now};
use crate::game;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Machine {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Claim {
    pub machine: Machine,
    pub session_start: i64,
    pub released: bool,
}

/// The shared state of one flavour: who claimed it last, and the manifest of the current bundle.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Head {
    pub claim: Option<Claim>,
    pub bundle: Option<Manifest>,
}

/// Where heads and bundles live: Google Drive in the app, a folder in tests.
pub trait Remote {
    fn head(&self, flavour: &str) -> Result<Head>;
    fn put_head(&self, flavour: &str, head: &Head) -> Result<()>;
    fn get_bundle(&self, flavour: &str, dest: &Path) -> Result<()>;
    fn put_bundle(&self, flavour: &str, src: &Path) -> Result<()>;
    fn put_superseded(&self, flavour: &str, name: &str, src: &Path) -> Result<()>;
}

pub struct FolderRemote(pub PathBuf);

impl Remote for FolderRemote {
    fn head(&self, flavour: &str) -> Result<Head> {
        match fs::read_to_string(self.0.join(flavour).join("head.json")) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Head::default()),
            Err(e) => Err(e.into()),
        }
    }
    fn put_head(&self, flavour: &str, head: &Head) -> Result<()> {
        fs::create_dir_all(self.0.join(flavour))?;
        Ok(fs::write(self.0.join(flavour).join("head.json"), serde_json::to_vec_pretty(head)?)?)
    }
    fn get_bundle(&self, flavour: &str, dest: &Path) -> Result<()> {
        fs::copy(self.0.join(flavour).join("bundle.zip"), dest)?;
        Ok(())
    }
    fn put_bundle(&self, flavour: &str, src: &Path) -> Result<()> {
        fs::create_dir_all(self.0.join(flavour))?;
        fs::copy(src, self.0.join(flavour).join("bundle.zip"))?;
        Ok(())
    }
    fn put_superseded(&self, flavour: &str, name: &str, src: &Path) -> Result<()> {
        let dir = self.0.join(flavour).join("superseded");
        fs::create_dir_all(&dir)?;
        fs::copy(src, dir.join(name))?;
        Ok(())
    }
}

/// This machine's memory of one flavour, kept in the app's data folder.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Marker {
    /// Hash of the local files right after the last push or pull.
    pub local_hash: Option<String>,
    /// Content hash of the remote bundle at that moment.
    pub bundle_hash: Option<String>,
    /// Start of a WoW session on this machine that hasn't been uploaded yet.
    pub session_start: Option<i64>,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    UpToDate,
    Claimed { warnings: Vec<String> },
    Uploaded,
    Superseded { by: String },
    Pulled { from: String },
    Waiting { reason: String },
}

pub struct Engine<R: Remote> {
    pub remote: R,
    pub flavour: String,
    pub flavour_dir: PathBuf,
    pub data_dir: PathBuf,
    pub me: Machine,
    pub addons: Vec<String>,
}

const BACKUPS_KEPT: usize = 10;

impl<R: Remote> Engine<R> {
    fn marker_path(&self) -> PathBuf {
        self.data_dir.join(format!("{}.marker.json", self.flavour))
    }

    pub fn marker(&self) -> Result<Marker> {
        match fs::read_to_string(self.marker_path()) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Marker::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save_marker(&self, marker: &Marker) -> Result<()> {
        fs::create_dir_all(&self.data_dir)?;
        Ok(fs::write(self.marker_path(), serde_json::to_vec_pretty(marker)?)?)
    }

    fn local_hash(&self) -> Result<String> {
        game::content_hash(&game::collect(&self.flavour_dir, &self.addons)?)
    }

    fn manifest(&self, session_start: i64) -> Manifest {
        Manifest {
            format: 1,
            machine_id: self.me.id.clone(),
            machine_name: self.me.name.clone(),
            flavour: self.flavour.clone(),
            session_start,
            created_at: now(),
            content_hash: String::new(),
            addons: Vec::new(),
        }
    }

    fn scratch(&self, name: &str) -> Result<PathBuf> {
        let dir = self.data_dir.join("tmp");
        fs::create_dir_all(&dir)?;
        Ok(dir.join(name))
    }

    /// WoW started here: this machine becomes the authority.
    pub fn launch(&self) -> Result<Outcome> {
        let mut head = self.remote.head(&self.flavour)?;
        let mut marker = self.marker()?;
        let mut warnings = Vec::new();
        if let Some(b) = &head.bundle {
            if marker.bundle_hash.as_deref() != Some(b.content_hash.as_str()) && b.machine_id != self.me.id {
                warnings.push(format!("{}'s newer settings weren't downloaded before this session", b.machine_name));
            }
        }
        if let Some(c) = &head.claim {
            if !c.released && c.machine.id != self.me.id {
                warnings.push(format!("{}'s session hadn't been uploaded; it will be kept as a superseded copy", c.machine.name));
            }
        }
        let start = now();
        head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: false });
        self.remote.put_head(&self.flavour, &head)?;
        marker.session_start = Some(start);
        self.save_marker(&marker)?;
        Ok(Outcome::Claimed { warnings })
    }

    /// WoW exited here: upload the session, as the head if this machine still holds the claim.
    pub fn exit(&self) -> Result<Outcome> {
        if game::wow_running(&self.flavour_dir) {
            bail!("WoW is still running");
        }
        let mut marker = self.marker()?;
        let Some(start) = marker.session_start else { bail!("no session to upload") };
        let mut head = self.remote.head(&self.flavour)?;
        let file = self.scratch("outgoing.zip")?;
        let manifest = bundle::build(&self.flavour_dir, &self.addons, self.manifest(start), &file)?;
        let holder = head.claim.as_ref().filter(|c| !(c.machine.id == self.me.id && c.session_start == start));

        let outcome = if let Some(other) = holder {
            let by = other.machine.name.clone();
            self.remote.put_superseded(&self.flavour, &format!("{}-{}.zip", self.me.name, start), &file)?;
            // Count the local files as synced so the winner's upload is pulled over them.
            marker.local_hash = Some(manifest.content_hash.clone());
            Outcome::Superseded { by }
        } else {
            self.remote.put_bundle(&self.flavour, &file)?;
            head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: true });
            head.bundle = Some(manifest.clone());
            self.remote.put_head(&self.flavour, &head)?;
            marker.local_hash = Some(manifest.content_hash.clone());
            marker.bundle_hash = Some(manifest.content_hash.clone());
            Outcome::Uploaded
        };
        marker.session_start = None;
        self.save_marker(&marker)?;
        Ok(outcome)
    }

    /// Run while WoW is closed: finish an interrupted upload, pull another machine's newer settings, or
    /// upload a session the app didn't see start.
    pub fn idle(&self) -> Result<Outcome> {
        if game::wow_running(&self.flavour_dir) {
            return Ok(Outcome::Waiting { reason: "WoW is running".into() });
        }
        let mut marker = self.marker()?;
        if marker.session_start.is_some() {
            return self.exit();
        }
        let head = self.remote.head(&self.flavour)?;
        let local = self.local_hash()?;
        let local_changed = marker.local_hash.as_deref() != Some(local.as_str());
        let open_elsewhere = head.claim.as_ref().filter(|c| !c.released && c.machine.id != self.me.id);

        let Some(remote) = &head.bundle else {
            if let Some(c) = open_elsewhere {
                return Ok(Outcome::Waiting { reason: format!("{} is playing", c.machine.name) });
            }
            return self.upload_unseen_session();
        };
        let remote_changed = marker.bundle_hash.as_deref() != Some(remote.content_hash.as_str());

        if local == remote.content_hash {
            marker.local_hash = Some(local);
            marker.bundle_hash = Some(remote.content_hash.clone());
            self.save_marker(&marker)?;
            return Ok(Outcome::UpToDate);
        }
        match (local_changed, remote_changed) {
            (false, false) => Ok(Outcome::UpToDate),
            (true, false) => match open_elsewhere {
                Some(c) => Ok(Outcome::Waiting { reason: format!("{} is playing", c.machine.name) }),
                None => self.upload_unseen_session(),
            },
            // A local session the app missed collides with a claimed one elsewhere: the claimed session
            // wins; the local files go up as a superseded copy and into the backup before the pull.
            // A machine that has nothing yet (a fresh install) just pulls.
            (true, true) => {
                if !game::collect(&self.flavour_dir, &self.addons)?.is_empty() {
                    let file = self.scratch("unseen.zip")?;
                    bundle::build(&self.flavour_dir, &self.addons, self.manifest(now()), &file)?;
                    self.remote.put_superseded(&self.flavour, &format!("{}-{}.zip", self.me.name, now()), &file)?;
                }
                self.pull(&head)
            }
            (false, true) => self.pull(&head),
        }
    }

    fn upload_unseen_session(&self) -> Result<Outcome> {
        let mut head = self.remote.head(&self.flavour)?;
        let start = now();
        head.claim = Some(Claim { machine: self.me.clone(), session_start: start, released: false });
        self.remote.put_head(&self.flavour, &head)?;
        let mut marker = self.marker()?;
        marker.session_start = Some(start);
        self.save_marker(&marker)?;
        self.exit()
    }

    fn pull(&self, head: &Head) -> Result<Outcome> {
        let remote = head.bundle.as_ref().context("nothing to pull")?;
        let file = self.scratch("incoming.zip")?;
        self.remote.get_bundle(&self.flavour, &file)?;
        let manifest = bundle::read_manifest(&file)?;
        if manifest.content_hash != remote.content_hash {
            bail!("downloaded bundle doesn't match the head; try again");
        }
        let backups = self.data_dir.join("backups");
        fs::create_dir_all(&backups)?;
        bundle::apply(&file, &self.flavour_dir, &backups.join(format!("{}-{}.zip", self.flavour, now())))?;
        self.prune_backups(&backups)?;
        let mut marker = self.marker()?;
        marker.local_hash = Some(self.local_hash()?);
        marker.bundle_hash = Some(remote.content_hash.clone());
        self.save_marker(&marker)?;
        Ok(Outcome::Pulled { from: remote.machine_name.clone() })
    }

    fn prune_backups(&self, dir: &Path) -> Result<()> {
        let prefix = format!("{}-", self.flavour);
        let mut mine: Vec<PathBuf> = fs::read_dir(dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&prefix)))
            .collect();
        mine.sort();
        let excess = mine.len().saturating_sub(BACKUPS_KEPT);
        for old in &mine[..excess] {
            fs::remove_file(old)?;
        }
        Ok(())
    }
}
