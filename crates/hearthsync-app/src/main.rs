//! HearthSync's tray app: the menu, the sync worker, and the settings window it starts (`window`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod asking;
mod autostart;
mod commands;
mod icons;
mod updater;
mod window;
mod worker;

use commands::{edit_config, sync_now};
use hearthsync_config::window::Push;
use hearthsync_config::{Config, make_provider};
use hearthsync_core::game;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_notification::NotificationExt;
use worker::Shared;

struct Tray {
    status: MenuItem<tauri::Wry>,
    paused: CheckMenuItem<tauri::Wry>,
}

/// Settings' "Show notifications": whether HearthSync shows notifications for what it does by itself.
pub fn notifications_on(app: &AppHandle) -> bool {
    app.try_state::<Arc<Shared>>().is_none_or(|shared| shared.config.lock().unwrap().notifications)
}

struct TrayUi {
    app: AppHandle,
}

impl worker::Ui for TrayUi {
    fn status(&self, text: &str) {
        if let Some(tray) = self.app.try_state::<Tray>() {
            let _ = tray.status.set_text(text);
        }
        if let Some(icon) = self.app.tray_by_id("main") {
            let _ = icon.set_tooltip(Some(format!("HearthSync: {text}")));
        }
        window::push(Push::Status(text.to_string()));
    }

    fn notify(&self, title: &str, body: &str) {
        if notifications_on(&self.app) {
            self.reply(title, body);
        }
    }

    fn reply(&self, title: &str, body: &str) {
        let _ = self.app.notification().builder().title(title).body(body).show();
    }

    fn ask(&self, flavour: &str, question: u64, title: &str, body: &str, what: asking::Ask) {
        asking::ask(&self.app, flavour, question, title, body, what);
    }

    fn withdraw(&self, flavour: &str) {
        asking::withdraw(&self.app, flavour);
    }

    fn changed(&self) {
        window::push(Push::State);
    }

    fn attention(&self) {
        window::open(&self.app);
    }
}

fn set_paused(app: &AppHandle, paused: bool) {
    let shared = app.state::<Arc<Shared>>();
    let _ = edit_config(&shared, |config| config.paused = paused);
    sync_now(app);
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| window::open(app)))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let data_dir = hearthsync_config::remember_data_dir(&app.path().app_data_dir()?);
            // Held while the app runs, so the command line knows not to change the settings under it.
            app.manage(hearthsync_config::try_lock(&data_dir, hearthsync_config::APP_LOCK)?);
            // An unsigned macOS app can't keep a Keychain item across updates without a password prompt, and a Linux
            // desktop may have no keyring at all (Hyprland, as on Omarchy, often doesn't).
            if cfg!(any(target_os = "macos", target_os = "linux")) {
                hearthsync_net::credentials::use_files_in(data_dir.clone());
            }
            let config_path = hearthsync_config::config_path(&data_dir);
            // Settings that can't be read (cut short by a crash, in a version that wrote them in place) are kept for a
            // look and said, rather than started over in silence; this computer keeps its id where its last upload
            // recorded it.
            let (mut config, damaged) = match Config::read(&config_path) {
                Ok(Some(config)) => (config, false),
                Ok(None) => (Config::new(), false),
                Err(_) => {
                    let copy = config_path.with_file_name(format!("config.damaged-{}.json", hearthsync_core::pieces::now()));
                    let _ = std::fs::rename(&config_path, &copy);
                    let mut config = Config::new();
                    if let Some(machine) = hearthsync_config::machine_from_markers(&data_dir) {
                        config.machine = machine;
                    }
                    (config, true)
                }
            };
            let first_run = damaged || !config_path.exists();
            if config.game_root.is_none() {
                config.game_root = game::default_roots().into_iter().find(|r| r.is_dir());
            }
            config.refresh_flavours();
            // Turned on once by an installed build; never by a development build.
            if !config.autostart_initialized && !cfg!(debug_assertions) {
                let _ = app.autolaunch().enable();
                config.autostart_initialized = true;
            }
            autostart::repair(app.handle());
            config.save(&config_path)?;
            let config_reviewed = config.reviewed;

            let status = MenuItem::with_id(app, "status", "Starting…", false, None::<&str>)?;
            let paused = CheckMenuItem::with_id(app, "pause", "Pause sync", true, config.paused, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &status,
                    &PredefinedMenuItem::separator(app)?,
                    &MenuItem::with_id(app, "sync", "Sync now", true, None::<&str>)?,
                    &paused,
                    &MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?,
                    &MenuItem::with_id(app, "update", "Check for updates", true, None::<&str>)?,
                    &PredefinedMenuItem::separator(app)?,
                    &MenuItem::with_id(app, "quit", "Quit HearthSync", true, None::<&str>)?,
                ],
            )?;
            let tray = TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().expect("bundle icon"))
                .tooltip("HearthSync")
                .menu(&menu)
                .show_menu_on_left_click(cfg!(target_os = "macos"))
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "sync" => sync_now(app),
                    "pause" => {
                        let paused = app.state::<Tray>().paused.is_checked().unwrap_or(false);
                        set_paused(app, paused);
                    }
                    "settings" => window::open(app),
                    "update" => {
                        let app = app.clone();
                        std::thread::spawn(move || {
                            let shared = app.state::<Arc<Shared>>().inner().clone();
                            updater::check(&app, &shared, true);
                        });
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } =
                        event
                    {
                        if !cfg!(target_os = "macos") {
                            window::open(tray.app_handle());
                        }
                    }
                })
                .build(app);
            // A Linux desktop without a tray (GNOME without its AppIndicator extension, or no AppIndicator library)
            // still runs HearthSync: starting it again from the app menu opens the window (single instance).
            if let Err(e) = tray {
                if !cfg!(target_os = "linux") {
                    return Err(e.into());
                }
                eprintln!("No tray icon: {e}");
            }
            app.manage(Tray { status, paused });

            let provider = make_provider(&config);
            let signed_in = provider.signed_in() || !provider.needs_sign_in();
            let shared = Arc::new(Shared {
                provider: std::sync::RwLock::new(provider),
                config: Mutex::new(config),
                config_path,
                data_dir,
                status: Mutex::new("Starting…".into()),
                flavours: Mutex::new(Default::default()),
                busy: Default::default(),
                sync_lock: Default::default(),
                blocked: Default::default(),
                cancels: Default::default(),
                location: Default::default(),
                linked: Default::default(),
            });
            let (tx, rx) = channel();
            app.manage(shared.clone());
            app.manage(Mutex::new(tx));
            let ui = TrayUi { app: app.handle().clone() };
            updater::spawn(app.handle().clone(), shared.clone());
            std::thread::spawn(move || worker::run(shared, rx, ui));

            if first_run || !config_reviewed || !signed_in {
                window::open(app.handle());
            }
            if damaged {
                let _ = app
                    .notification()
                    .builder()
                    .title("HearthSync started over")
                    .body("Its settings could not be read, possibly after a crash. Choose what to sync again in Settings. The old file was kept in its data folder.")
                    .show();
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("starting HearthSync")
        .run(|_, event| {
            // The app has no windows of its own (the settings window is its own program): keep running in the tray.
            if let RunEvent::ExitRequested { api, code: None, .. } = event {
                api.prevent_exit();
            }
        });
}
