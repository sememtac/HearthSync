//! The background loop: watches each synced flavour's WoW client and runs the sync engine when the game
//! starts (claim), exits (upload), and every minute while it's closed (pull another machine's settings).

use crate::config::{Config, flavour_label};
use hearthsync_core::game;
use hearthsync_core::sync::{Engine, Outcome};
use hearthsync_drive::auth::{self, Client, Tokens};
use hearthsync_drive::drive::DriveRemote;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub enum Msg {
    SyncNow,
}

pub struct Shared {
    pub config: Mutex<Config>,
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
    pub client: Option<Client>,
    pub status: Mutex<String>,
}

/// What the worker reports: a status line, and sometimes a notification.
pub trait Ui: Send + 'static {
    fn status(&self, text: &str);
    fn notify(&self, title: &str, body: &str);
}

const TICK: Duration = Duration::from_secs(5);
const IDLE_EVERY: Duration = Duration::from_secs(60);

pub fn run(shared: Arc<Shared>, rx: Receiver<Msg>, ui: impl Ui) {
    let mut running: HashMap<String, bool> = HashMap::new();
    let mut last_idle: HashMap<String, Instant> = HashMap::new();
    let mut last_error = String::new();
    let mut remote: Option<DriveRemote> = None;
    let set_status = |text: String| {
        ui.status(&text);
        *shared.status.lock().unwrap() = text;
    };

    loop {
        let force = match rx.recv_timeout(TICK) {
            Ok(Msg::SyncNow) => true,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let config = shared.config.lock().unwrap().clone();
        if !config.reviewed {
            set_status("Choose what to sync in Settings, then click Save".into());
            continue;
        }
        if config.paused {
            set_status("Paused".into());
            continue;
        }
        let Some(client) = &shared.client else {
            set_status("This build has no Google client configured".into());
            continue;
        };
        if !auth::signed_in() {
            remote = None;
            set_status("Sign in to Google to start syncing".into());
            continue;
        }
        let remote = remote.get_or_insert_with(|| DriveRemote::new(Tokens::new(client.clone())));
        let flavours = config.enabled();
        if flavours.is_empty() {
            set_status("Choose your World of Warcraft folder in Settings".into());
            continue;
        }

        for (name, dir, options) in flavours {
            let label = flavour_label(&name);
            let now_running = game::wow_running(&dir);
            let was_running = running.insert(name.clone(), now_running).unwrap_or(false);
            let engine = Engine {
                remote: &*remote,
                flavour: name.clone(),
                flavour_dir: dir,
                data_dir: shared.data_dir.clone(),
                me: config.machine.clone(),
                options,
            };
            let result = if now_running && !was_running {
                engine.launch()
            } else if !now_running && was_running {
                engine.exit()
            } else if !now_running && (force || last_idle.get(&name).is_none_or(|t| t.elapsed() >= IDLE_EVERY)) {
                last_idle.insert(name.clone(), Instant::now());
                engine.idle()
            } else {
                continue;
            };

            match result {
                Ok(outcome) => {
                    last_error.clear();
                    match outcome {
                        Outcome::UpToDate => set_status(format!("{label}: up to date")),
                        Outcome::Waiting { reason } => set_status(format!("{label}: waiting, {reason}")),
                        Outcome::Claimed { warnings } => {
                            set_status(format!("{label}: playing on this computer"));
                            for warning in warnings {
                                ui.notify(&format!("HearthSync: {label}"), &warning);
                            }
                        }
                        Outcome::Uploaded { pieces } => {
                            set_status(format!("{label}: uploaded ({pieces} changed)"));
                        }
                        Outcome::Superseded { by } => {
                            set_status(format!("{label}: {by} took over"));
                            ui.notify(
                                &format!("HearthSync: {label}"),
                                &format!("You logged in on {by}, so this session was kept as a spare copy."),
                            );
                        }
                        Outcome::Pulled { from, pieces } => {
                            set_status(format!("{label}: downloaded from {from}"));
                            if pieces > 0 {
                                ui.notify(
                                    &format!("HearthSync: {label}"),
                                    &format!("Downloaded your settings from {from} ({pieces} changed)."),
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    let text = format!("{label}: {e:#}");
                    set_status(text.clone());
                    if text != last_error {
                        ui.notify("HearthSync couldn't sync", &text);
                        last_error = text;
                    }
                }
            }
        }
    }
}
