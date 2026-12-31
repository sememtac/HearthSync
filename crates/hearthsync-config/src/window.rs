//! What the tray app and its settings window (a separate program, `hearthsync-window`) say to each other: one
//! JSON message per line over the window's stdin and stdout. The window asks (`Request`) and the app answers
//! (`Reply`, same id); the app also tells the window when something changed (`Push`). The window exits when its
//! stdin closes, so it never outlives the app.

use hearthsync_core::pieces::PieceSize;
use hearthsync_core::sync::{Options, Progress, Step};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// A command the window asks the app to run, with its arguments.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Request {
    pub id: u64,
    pub cmd: String,
    #[serde(default)]
    pub args: Value,
}

/// The app's answer to a `Request`: the command's result, or a message for the window to show.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Reply {
    pub id: u64,
    #[serde(flatten)]
    pub result: ReplyResult,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "lowercase")]
pub enum ReplyResult {
    Ok(Value),
    Err(String),
}

/// What the app tells the window unasked.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "push", content = "data", rename_all = "kebab-case")]
pub enum Push {
    /// The status line changed ("Forever: Up to date · source: Mac").
    Status(String),
    /// The worker's picture changed: the window asks for the state again.
    State,
    /// Come to the front: Settings… was chosen again, or something needs the user.
    Focus,
}

/// One line from the app.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(untagged)]
pub enum FromApp {
    Reply(Reply),
    Push(Push),
}

/// Everything the window shows: the answer to `get_state`.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct WindowState {
    pub provider_id: String,
    pub providers: Vec<ProviderInfo>,
    /// The shared directory, when one was chosen.
    pub folder_path: Option<PathBuf>,
    /// The iCloud Drive directory on this computer, if iCloud Drive is on.
    pub icloud_path: Option<PathBuf>,
    pub provider_name: String,
    pub needs_sign_in: bool,
    /// Why the chosen storage can't be used right now.
    pub unavailable: Option<String>,
    pub signed_in: bool,
    /// Where the storage keeps the files, as the user knows it (the Drive directory's current name).
    pub location: String,
    pub can_rename: bool,
    pub machine_name: String,
    pub game_root: Option<PathBuf>,
    pub flavours: Vec<FlavourView>,
    pub paused: bool,
    pub ask_before_download: bool,
    pub ask_before_upload: bool,
    pub auto_update: bool,
    #[serde(default = "crate::config::yes")]
    pub notifications: bool,
    pub folded_sections: Vec<String>,
    pub version: String,
    /// A newer version found while WoW runs, waiting to install when it quits.
    pub update_ready: Option<String>,
    pub autostart: bool,
    /// The status line.
    pub status: String,
    /// Why nothing syncs (paused, signed out...), when that's so: every client's status.
    #[serde(default)]
    pub blocked: Option<String>,
    /// The client picked in Status, whose status the header shows.
    #[serde(default)]
    pub selected_client: Option<String>,
}

/// A storage provider the window offers: (id, name) from `PROVIDERS`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
}

/// One game client: its settings, its addon folders, and what the worker last saw.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FlavourView {
    pub status: Option<FlavourStatus>,
    /// The client's directory name ("_retail_").
    pub name: String,
    pub label: String,
    pub found: bool,
    pub enabled: bool,
    pub options: Options,
    pub addons: Vec<String>,
    /// Addon folders that are links or hold one: HearthSync leaves them alone on this computer.
    #[serde(default)]
    pub linked: Vec<String>,
}

/// What the window and tray show for one flavour.
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FlavourStatus {
    pub label: String,
    /// The last thing that happened, in a few words.
    pub text: String,
    /// The computer whose settings are the latest on Drive, and when it uploaded them (unix seconds).
    pub source: Option<String>,
    pub source_is_me: bool,
    pub source_time: Option<i64>,
    /// The computer playing right now, if any.
    pub playing_on: Option<String>,
    pub playing_here: bool,
    /// "upload", or the name of the computer whose settings are waiting to be downloaded.
    pub pending_upload: bool,
    pub pending_download: Option<String>,
    /// The settings guard holds an upload: (files now, files in the last upload).
    pub pending_smaller: Option<(usize, usize)>,
    /// What a held upload or download would change, as people read it.
    pub pending_changes: Vec<String>,
    /// The number of the question a held upload or download asks (each one gets the next): an OK names it, so it
    /// can't give the OK to a later one asked in its place.
    #[serde(default)]
    pub question: Option<u64>,
    /// A check, upload or download in progress.
    pub progress: Option<Progress>,
    /// The client's backup on Drive: which computer made it and when (unix seconds).
    pub backup_machine: Option<String>,
    pub backup_time: Option<i64>,
    /// What the latest sync and the backup take up in the storage, in bytes, where known.
    #[serde(default)]
    pub latest_size: Option<u64>,
    #[serde(default)]
    pub backup_size: Option<u64>,
    /// Nothing is on Drive for this client yet: the window suggests a backup before the first upload.
    pub suggest_backup: bool,
    /// A job asked for in the window, waiting its turn (the worker runs one at a time): what the card says meanwhile.
    #[serde(default)]
    pub queued: Option<String>,
    /// Cancel was pressed: what runs (or waits) stops at its next step.
    #[serde(default)]
    pub cancelling: bool,
}

/// What a client's pieces take up (`client_sizes`): its settings and each addon folder, on this computer and packed as
/// they're sent (a linked addon counts nothing: it isn't synced). The window adds up what's ticked.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct ClientSizes {
    pub settings: PieceSize,
    pub addons: BTreeMap<String, PieceSize>,
}

/// The window's Save: what `save_settings` takes.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SettingsChoice {
    pub machine_name: String,
    pub flavours: Vec<FlavourChoice>,
    pub autostart: bool,
    pub ask_before_download: bool,
    pub ask_before_upload: bool,
    pub auto_update: bool,
    #[serde(default = "crate::config::yes")]
    pub notifications: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FlavourChoice {
    pub name: String,
    pub enabled: bool,
    pub options: Options,
}

/// 0..=100 across all pieces, counting bytes within the current one.
pub fn percent(p: &Progress) -> u32 {
    let within = if p.total > 0 { p.bytes as f64 / p.total as f64 } else { 0.0 };
    let done = (p.piece.saturating_sub(1) as f64 + within) / p.pieces.max(1) as f64;
    (done * 100.0).round().clamp(0.0, 100.0) as u32
}

/// A check, upload or download in a line: "Classic: uploading 3 of 10 (40%)".
pub fn progress_line(label: &str, p: &Progress) -> String {
    match p.step {
        Step::Checking => format!("{label}: checking files {} of {}", p.piece, p.pieces),
        Step::Uploading => format!("{label}: uploading {} of {} ({}%)", p.piece, p.pieces, percent(p)),
        Step::Downloading => format!("{label}: downloading {} of {} ({}%)", p.piece, p.pieces, percent(p)),
    }
}

/// A client's status in a line, as the header and the tray show it: what it's doing, waiting to do or last did, and
/// where the game is played ("Forever: Up to date · playing on Mac").
pub fn status_line(label: &str, s: &FlavourStatus) -> String {
    if let Some(p) = &s.progress {
        return progress_line(label, p);
    }
    let playing = if s.playing_here {
        " · playing here".to_string()
    } else if let Some(other) = &s.playing_on {
        format!(" · playing on {other}")
    } else {
        String::new()
    };
    format!("{label}: {}{playing}", s.queued.as_deref().unwrap_or(&s.text))
}

/// What an upload or download would change, as people read it: "settings and 3 addons".
pub fn changes_summary(names: &[String]) -> String {
    let settings = names.iter().any(|n| n == "settings");
    let addons = names.len() - usize::from(settings);
    let count = format!("{addons} addon{}", if addons == 1 { "" } else { "s" });
    [if settings { "settings".to_string() } else { String::new() }, if addons > 0 { count } else { String::new() }]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" and ")
}

/// A size as people read it: "85 KB", "6.6 MB", "175 MB", "1.2 GB".
pub fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else if mb >= 0.1 {
        format!("{mb:.1} MB")
    } else {
        format!("{} KB", (bytes as f64 / 1e3).ceil() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn changes_read_as_settings_and_a_count_of_addons() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(changes_summary(&names(&["settings", "WeakAuras", "Details"])), "settings and 2 addons");
        assert_eq!(changes_summary(&names(&["WeakAuras"])), "1 addon");
        assert_eq!(changes_summary(&names(&["settings"])), "settings");
        assert_eq!(changes_summary(&[]), "");
    }

    #[test]
    fn sizes_read_in_kb_mb_and_gb() {
        assert_eq!(size_text(84_500), "85 KB");
        assert_eq!(size_text(6_600_000), "6.6 MB");
        assert_eq!(size_text(170_100_000), "170 MB");
        assert_eq!(size_text(1_240_000_000), "1.2 GB");
    }

    #[test]
    fn lines_read_and_write_as_the_window_expects() {
        let line = |v: &FromApp| serde_json::to_string(v).unwrap();
        let ok = FromApp::Reply(Reply { id: 3, result: ReplyResult::Ok(json!({"a": 1})) });
        assert_eq!(line(&ok), r#"{"id":3,"ok":{"a":1}}"#);
        let err = FromApp::Reply(Reply { id: 4, result: ReplyResult::Err("No".into()) });
        assert_eq!(line(&err), r#"{"id":4,"err":"No"}"#);
        assert_eq!(line(&FromApp::Push(Push::State)), r#"{"push":"state"}"#);
        assert_eq!(line(&FromApp::Push(Push::Status("Up".into()))), r#"{"push":"status","data":"Up"}"#);
        for text in [r#"{"id":3,"ok":null}"#, r#"{"id":4,"err":"No"}"#, r#"{"push":"focus"}"#, r#"{"push":"status","data":"x"}"#] {
            let back: FromApp = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), text);
        }
        let request: Request = serde_json::from_str(r#"{"id":1,"cmd":"sync_now"}"#).unwrap();
        assert_eq!((request.id, request.cmd.as_str(), request.args), (1, "sync_now", Value::Null));
    }

    /// The state keeps the names the window has always read (camelCase, options' own snake_case).
    #[test]
    fn state_keeps_its_json_names() {
        let state = WindowState {
            flavours: vec![FlavourView {
                status: Some(FlavourStatus { source_is_me: true, pending_smaller: Some((3, 40)), ..Default::default() }),
                name: "_retail_".into(),
                label: "Retail".into(),
                found: true,
                enabled: true,
                options: Options::default(),
                addons: vec!["Details".into()],
                linked: Vec::new(),
            }],
            ..Default::default()
        };
        let value = serde_json::to_value(&state).unwrap();
        for key in ["providerId", "folderPath", "icloudPath", "needsSignIn", "canRename", "askBeforeDownload", "foldedSections"] {
            assert!(value.get(key).is_some(), "{key}");
        }
        let flavour = &value["flavours"][0];
        assert_eq!(flavour["options"]["excluded_addons"], json!([]));
        assert_eq!(flavour["status"]["sourceIsMe"], json!(true));
        assert_eq!(flavour["status"]["pendingSmaller"], json!([3, 40]));
        let back: WindowState = serde_json::from_value(value).unwrap();
        assert_eq!(back.flavours[0].status, state.flavours[0].status);
    }

    #[test]
    fn settings_from_before_the_notifications_choice_keep_them_on() {
        let mut config = serde_json::to_value(crate::Config::new()).unwrap();
        config.as_object_mut().unwrap().remove("notifications");
        assert!(serde_json::from_value::<crate::Config>(config).unwrap().notifications);
        let mut state = serde_json::to_value(WindowState::default()).unwrap();
        state.as_object_mut().unwrap().remove("notifications");
        assert!(serde_json::from_value::<WindowState>(state).unwrap().notifications);
    }
}
