//! The app's settings: this machine's identity, where WoW is installed, and what each flavour syncs.

use anyhow::Result;
use hearthsync_core::game;
use hearthsync_core::sync::{Machine, Marker, Options};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FlavourConfig {
    pub enabled: bool,
    pub options: Options,
    /// The user chose to sync without the suggested first backup.
    #[serde(default)]
    pub skip_backup_suggestion: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    pub machine: Machine,
    pub game_root: Option<PathBuf>,
    pub flavours: BTreeMap<String, FlavourConfig>,
    #[serde(default)]
    pub paused: bool,
    /// Start at login was turned on once, on first run; after that the user decides.
    #[serde(default)]
    pub autostart_initialized: bool,
    /// The user has reviewed what to sync and saved it. Nothing syncs before that, so a new install never
    /// uploads a flavour the user meant to leave out. Configs from before this field count as reviewed.
    #[serde(default = "reviewed")]
    pub reviewed: bool,
    /// Ask before putting another computer's settings on this one.
    #[serde(default)]
    pub ask_before_download: bool,
    /// Ask before uploading this computer's settings.
    #[serde(default)]
    pub ask_before_upload: bool,
    /// Install new HearthSync versions without asking.
    #[serde(default = "yes")]
    pub auto_update: bool,
    /// Notifications for what HearthSync does by itself: syncs, questions, updates found. Off, those show only in
    /// the window and the tray; an answer to something just asked for (Check for updates) still shows.
    #[serde(default = "yes")]
    pub notifications: bool,
    /// The storage provider's id (see `make_provider`).
    #[serde(default = "default_provider")]
    pub provider: String,
    /// For the shared-directory provider: the directory every computer reaches (HearthSync works inside it).
    #[serde(default)]
    pub folder_path: Option<PathBuf>,
    /// The window sections the user folded away ("status", "storage", ...), kept across restarts.
    #[serde(default)]
    pub folded_sections: Vec<String>,
    /// The client picked in the window's Status, whose status its header shows.
    #[serde(default)]
    pub selected_client: Option<String>,
}

fn default_provider() -> String {
    "google-drive".into()
}

pub(crate) fn yes() -> bool {
    true
}

fn reviewed() -> bool {
    true
}

fn random_id() -> String {
    let mut buf = [0u8; 12];
    let _ = getrandom::fill(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// "_classic_era_" -> "Classic Era".
pub fn flavour_label(name: &str) -> String {
    match name {
        "_retail_" => "Retail".into(),
        "_forever_" => "Forever".into(),
        _ => name
            .trim_matches('_')
            .split('_')
            .map(|w| {
                let mut c = w.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

impl Config {
    pub fn new() -> Config {
        let mut config = Config {
            machine: Machine {
                id: random_id(),
                name: sysinfo::System::host_name().unwrap_or_else(|_| "This computer".into()),
            },
            game_root: game::default_roots().into_iter().find(|r| r.is_dir()),
            flavours: BTreeMap::new(),
            paused: false,
            autostart_initialized: false,
            reviewed: false,
            ask_before_download: false,
            ask_before_upload: false,
            auto_update: true,
            notifications: true,
            provider: default_provider(),
            folder_path: None,
            folded_sections: Vec::new(),
            selected_client: None,
        };
        config.refresh_flavours();
        config
    }

    pub fn load(path: &Path) -> Option<Config> {
        Config::read(path).ok().flatten()
    }

    /// The settings at `path`: None when there are none yet, an error when the file is there but can't be read.
    pub fn read(path: &Path) -> Result<Option<Config>> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Written so a crash leaves the old settings or the new ones, never an empty file (`newfile::replace`).
    pub fn save(&self, path: &Path) -> Result<()> {
        hearthsync_core::newfile::replace(path, &serde_json::to_vec_pretty(self)?)
    }

    /// Flavour folders found under the game folder. Before the first Save they start on, with everything
    /// synced; one that turns up later (a newly installed game) starts off until the user turns it on.
    pub fn refresh_flavours(&mut self) {
        let Some(root) = &self.game_root else { return };
        let enabled = !self.reviewed;
        for (name, _) in game::flavours(root).unwrap_or_default() {
            self.flavours.entry(name).or_insert(FlavourConfig {
                enabled,
                options: Options::default(),
                skip_backup_suggestion: false,
            });
        }
    }

    pub fn flavour_dir(&self, name: &str) -> Option<PathBuf> {
        let dir = self.game_root.as_ref()?.join(name);
        dir.join("WTF").is_dir().then_some(dir)
    }

    pub fn enabled(&self) -> Vec<(String, PathBuf, Options)> {
        self.flavours
            .iter()
            .filter(|(_, f)| f.enabled)
            .filter_map(|(name, f)| Some((name.clone(), self.flavour_dir(name)?, f.options.clone())))
            .collect()
    }
}

/// This computer's identity as its last upload recorded it (a client's record in the data folder,
/// `<client>.marker.json`), for settings that were lost: the others then still know it by its id.
pub fn machine_from_markers(data_dir: &Path) -> Option<Machine> {
    fs::read_dir(data_dir).ok()?.flatten().find_map(|entry| {
        if !entry.file_name().to_string_lossy().ends_with(".marker.json") {
            return None;
        }
        let marker: Marker = serde_json::from_slice(&fs::read(entry.path()).ok()?).ok()?;
        marker.last_upload.map(|upload| upload.machine)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearthsync_core::sync::SyncState;

    #[test]
    fn settings_that_cant_be_read_are_told_from_none_yet() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        assert!(Config::read(&path).unwrap().is_none(), "none yet: a first start");
        fs::write(&path, "").unwrap();
        assert!(Config::read(&path).is_err(), "an empty file (a crash while it was written) is an error, not a first start");
        let config = Config::new();
        config.save(&path).unwrap();
        assert_eq!(Config::read(&path).unwrap().unwrap().machine.id, config.machine.id);
    }

    #[test]
    fn lost_settings_get_this_computers_id_back_from_its_last_upload() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(machine_from_markers(tmp.path()).is_none());
        let machine = Machine { id: "id-pc".into(), name: "PC".into() };
        let upload = SyncState {
            machine: machine.clone(),
            session_start: 1,
            created_at: 2,
            pieces: BTreeMap::new(),
            hash: hearthsync_core::pieces::sync_hash(&BTreeMap::new()),
            settings_files: None,
            parent: None,
        };
        let marker = Marker { last_upload: Some(upload), ..Marker::default() };
        fs::write(tmp.path().join("_forever_.marker.json"), serde_json::to_vec(&marker).unwrap()).unwrap();
        fs::write(tmp.path().join("_retail_.marker.json"), "").unwrap();
        assert_eq!(machine_from_markers(tmp.path()).map(|m| (m.id, m.name)), Some(("id-pc".into(), "PC".into())));
    }
}

