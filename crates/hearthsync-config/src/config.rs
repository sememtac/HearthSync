//! The app's settings: this machine's identity, where WoW is installed, and what each flavour syncs.

use anyhow::Result;
use hearthsync_core::game;
use hearthsync_core::sync::{Machine, Options};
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
        serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        Ok(fs::write(path, serde_json::to_vec_pretty(self)?)?)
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
