//! HearthSync's tray app: the menu, the settings window, and the commands the window calls.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod icons;
mod updater;
mod worker;

use config::{Config, flavour_label};
use hearthsync_core::game;
use hearthsync_core::sync::Options;
use hearthsync_cloud::dropbox::Dropbox;
use hearthsync_cloud::onedrive::OneDrive;
use hearthsync_core::folder::{self, SyncedFolder};
use hearthsync_core::storage::Provider;
use hearthsync_drive::auth::Client;
use hearthsync_drive::provider::GoogleDrive;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_notification::NotificationExt;
use worker::{Msg, Shared};

/// The OAuth client: baked in by release builds (HEARTHSYNC_CLIENT_ID/SECRET at compile time), or read
/// from the JSON file in HEARTHSYNC_CLIENT_FILE while developing.
fn client() -> Option<Client> {
    if let (Some(id), Some(secret)) = (option_env!("HEARTHSYNC_CLIENT_ID"), option_env!("HEARTHSYNC_CLIENT_SECRET")) {
        return Some(Client { client_id: id.into(), client_secret: secret.into() });
    }
    Client::from_json_file(&PathBuf::from(std::env::var_os("HEARTHSYNC_CLIENT_FILE")?)).ok()
}

/// The storage providers, in the order the window lists them: (id, name).
const PROVIDERS: [(&str, &str); 4] =
    [("google-drive", "Google Drive"), ("onedrive", "OneDrive"), ("dropbox", "Dropbox"), ("folder", "Shared Directory")];

/// The storage provider named in the settings; Google Drive for an id this build doesn't know.
fn make_provider(config: &Config) -> Arc<dyn Provider> {
    match config.provider.as_str() {
        "folder" => Arc::new(SyncedFolder::new(config.folder_path.clone())),
        "onedrive" => Arc::new(OneDrive::new()),
        "dropbox" => Arc::new(Dropbox::new()),
        _ => Arc::new(GoogleDrive::new(client())),
    }
}

struct Tray {
    status: MenuItem<tauri::Wry>,
    paused: CheckMenuItem<tauri::Wry>,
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
        let _ = tauri::Emitter::emit(&self.app, "status", text);
    }

    fn notify(&self, title: &str, body: &str) {
        let _ = self.app.notification().builder().title(title).body(body).show();
    }

    fn changed(&self) {
        let _ = tauri::Emitter::emit(&self.app, "state", ());
    }

    fn attention(&self) {
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || open_settings(&app));
    }
}

fn open_settings(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("settings") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }
    let mut window = WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("index.html".into()))
        .title("HearthSync")
        .theme(Some(tauri::Theme::Dark))
        .decorations(false)
        .inner_size(600.0, 720.0)
        .min_inner_size(480.0, 480.0);
    // Set the icon explicitly (large and small): otherwise Windows' taskbar falls back to the icon it
    // cached for the exe's path, which can be an older version's.
    if let Some(icon) = app.default_window_icon().cloned() {
        match window.icon(icon) {
            Ok(with_icon) => window = with_icon,
            Err(_) => return,
        }
    }
    let _ = window.build();
}

fn save_config(shared: &Shared, config: &Config) -> Result<(), String> {
    config.save(&shared.config_path).map_err(|e| e.to_string())?;
    *shared.config.lock().unwrap() = config.clone();
    Ok(())
}

fn send(app: &AppHandle) {
    let _ = app.state::<Mutex<Sender<Msg>>>().lock().unwrap().send(Msg::SyncNow);
}

#[tauri::command]
fn get_state(app: AppHandle, shared: State<Arc<Shared>>) -> Value {
    let config = shared.config.lock().unwrap().clone();
    let flavours: Vec<Value> = config
        .flavours
        .iter()
        .map(|(name, f)| {
            let addons = config.flavour_dir(name).and_then(|d| game::addon_folders(&d).ok()).unwrap_or_default();
            let status = shared.flavours.lock().unwrap().get(name).cloned();
            json!({
                "status": status,
                "name": name,
                "label": flavour_label(name),
                "found": config.flavour_dir(name).is_some(),
                "enabled": f.enabled,
                "options": f.options,
                "addons": addons,
            })
        })
        .collect();
    let provider = shared.provider();
    let storage = provider.storage().ok();
    let providers: Vec<Value> = PROVIDERS.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect();
    let suggestions: Vec<Value> =
        folder::suggestions().into_iter().map(|(label, path)| json!({ "label": label, "path": path })).collect();
    json!({
        "providerId": provider.id(),
        "providers": providers,
        "folderPath": config.folder_path,
        "folderSuggestions": suggestions,
        "providerName": provider.name(),
        "needsSignIn": provider.needs_sign_in(),
        "unavailable": provider.unavailable(),
        "signedIn": provider.signed_in(),
        "location": shared.location.lock().unwrap().clone().unwrap_or_default(),
        "canRename": storage.as_ref().is_some_and(|s| s.can_rename()),
        "machineName": config.machine.name,
        "gameRoot": config.game_root,
        "flavours": flavours,
        "paused": config.paused,
        "askBeforeDownload": config.ask_before_download,
        "askBeforeUpload": config.ask_before_upload,
        "autoUpdate": config.auto_update,
        "foldedSections": config.folded_sections,
        "version": app.package_info().version.to_string(),
        "autostart": app.autolaunch().is_enabled().unwrap_or(false),
        "status": shared.status.lock().unwrap().clone(),
    })
}

/// Icon URLs for a flavour's addons, keyed by folder.
#[tauri::command]
async fn addon_icons(app: AppHandle, flavour: String) -> Result<Value, String> {
    let dir = app.state::<Arc<Shared>>().config.lock().unwrap().flavour_dir(&flavour).ok_or("no such flavour")?;
    tauri::async_runtime::spawn_blocking(move || json!(app.state::<icons::Cache>().for_flavour(&dir, &flavour)))
        .await
        .map_err(|e| e.to_string())
}

/// Icon URLs for the game clients, keyed by flavour, from each client's own program.
#[tauri::command]
async fn client_icons(app: AppHandle) -> Result<Value, String> {
    let config = app.state::<Arc<Shared>>().config.lock().unwrap().clone();
    let flavours: Vec<(String, PathBuf)> =
        config.flavours.keys().filter_map(|name| Some((name.clone(), config.flavour_dir(name)?))).collect();
    tauri::async_runtime::spawn_blocking(move || json!(app.state::<icons::Cache>().for_clients(&flavours)))
        .await
        .map_err(|e| e.to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FlavourChoice {
    name: String,
    enabled: bool,
    options: Options,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsChoice {
    machine_name: String,
    flavours: Vec<FlavourChoice>,
    autostart: bool,
    ask_before_download: bool,
    ask_before_upload: bool,
    auto_update: bool,
}

#[tauri::command]
fn save_settings(app: AppHandle, shared: State<Arc<Shared>>, settings: SettingsChoice) -> Result<(), String> {
    let mut config = shared.config.lock().unwrap().clone();
    config.reviewed = true;
    config.ask_before_download = settings.ask_before_download;
    config.ask_before_upload = settings.ask_before_upload;
    config.auto_update = settings.auto_update;
    if !settings.machine_name.trim().is_empty() {
        config.machine.name = settings.machine_name.trim().to_string();
    }
    for choice in settings.flavours {
        if let Some(f) = config.flavours.get_mut(&choice.name) {
            f.enabled = choice.enabled;
            f.options = choice.options;
        }
    }
    save_config(&shared, &config)?;
    let autolaunch = app.autolaunch();
    let _ = if settings.autostart { autolaunch.enable() } else { autolaunch.disable() };
    send(&app);
    Ok(())
}

#[tauri::command]
fn set_game_root(shared: State<Arc<Shared>>, path: String) -> Result<(), String> {
    let mut config = shared.config.lock().unwrap().clone();
    let root = PathBuf::from(path);
    if game::flavours(&root).map(|f| f.is_empty()).unwrap_or(true) {
        return Err("No game directories (_retail_, _classic_, …) in that directory.".into());
    }
    config.game_root = Some(root);
    config.refresh_flavours();
    save_config(&shared, &config)
}

#[tauri::command]
async fn sign_in(app: AppHandle, shared: State<'_, Arc<Shared>>) -> Result<(), String> {
    let provider = shared.provider();
    tauri::async_runtime::spawn_blocking(move || provider.sign_in())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))?;
    send(&app);
    Ok(())
}

/// Renames the storage folder; every computer keeps finding it.
#[tauri::command]
async fn rename_location(app: AppHandle, shared: State<'_, Arc<Shared>>, name: String) -> Result<String, String> {
    let shared = shared.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let storage = shared.provider().storage()?;
        storage.rename_location(&name)?;
        let current = storage.location()?;
        *shared.location.lock().unwrap() = Some(current.clone());
        let _ = tauri::Emitter::emit(&app, "state", ());
        Ok::<_, anyhow::Error>(current)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))
}

/// Opens the storage folder (in the browser for an online provider).
#[tauri::command]
async fn open_location(shared: State<'_, Arc<Shared>>) -> Result<(), String> {
    let provider = shared.provider();
    tauri::async_runtime::spawn_blocking(move || {
        let url = provider.storage()?.location_url()?.ok_or_else(|| anyhow::anyhow!("This storage has no directory to open"))?;
        open::that(url)?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn sign_out(shared: State<Arc<Shared>>) -> Result<(), String> {
    shared.provider().sign_out().map_err(|e| e.to_string())
}

/// Switches the storage: the provider's id, and for a synced folder, the folder. Files don't move; the new
/// storage starts empty until this computer (or another) uploads.
#[tauri::command]
fn set_storage(app: AppHandle, shared: State<Arc<Shared>>, provider: String, folder: Option<String>) -> Result<(), String> {
    if !PROVIDERS.iter().any(|(id, _)| *id == provider) {
        return Err(format!("Unknown storage {provider}"));
    }
    let mut config = shared.config.lock().unwrap().clone();
    if provider == "folder" {
        if let Some(folder) = folder {
            let folder = PathBuf::from(folder);
            if !folder.is_dir() {
                return Err(format!("{} isn't a directory", folder.display()));
            }
            config.folder_path = Some(folder);
        }
    }
    config.provider = provider;
    save_config(&shared, &config)?;
    *shared.provider.write().unwrap() = make_provider(&config);
    *shared.location.lock().unwrap() = None;
    shared.flavours.lock().unwrap().clear();
    send(&app);
    Ok(())
}

#[tauri::command]
fn sync_now(app: AppHandle) {
    send(&app);
}

/// Opens one of HearthSync's own pages in the browser; the window names a page, never a URL.
#[tauri::command]
fn open_page(page: String) -> Result<(), String> {
    let url = match page.as_str() {
        "site" => "https://sememtac.github.io/HearthSync/",
        "privacy" => "https://sememtac.github.io/HearthSync/privacy.html",
        _ => return Err(format!("Unknown page {page}")),
    };
    open::that(url).map_err(|e| e.to_string())
}

/// Remembers which window sections are folded, the moment one is folded or unfolded.
#[tauri::command]
fn set_folded_sections(shared: State<Arc<Shared>>, sections: Vec<String>) -> Result<(), String> {
    let mut config = shared.config.lock().unwrap().clone();
    config.folded_sections = sections;
    save_config(&shared, &config)
}

/// Syncs a client without the suggested first backup.
#[tauri::command]
fn skip_backup_suggestion(app: AppHandle, shared: State<Arc<Shared>>, flavour: String) -> Result<(), String> {
    let mut config = shared.config.lock().unwrap().clone();
    if let Some(f) = config.flavours.get_mut(&flavour) {
        f.skip_backup_suggestion = true;
    }
    save_config(&shared, &config)?;
    send(&app);
    Ok(())
}

/// Backs up this computer's files of a flavour (the window has already confirmed replacing an old backup).
#[tauri::command]
fn make_backup(app: AppHandle, flavour: String) {
    let _ = app.state::<Mutex<Sender<Msg>>>().lock().unwrap().send(Msg::Backup(flavour));
}

/// Loads a flavour's backup onto this computer (the window has already confirmed overwriting).
#[tauri::command]
fn load_backup(app: AppHandle, flavour: String) {
    let _ = app.state::<Mutex<Sender<Msg>>>().lock().unwrap().send(Msg::Restore(flavour));
}

/// Deletes everything uploaded for a flavour from the storage (the window has already confirmed). Its backup
/// suggestion comes back, so this computer doesn't upload again before the user decides.
#[tauri::command]
fn remove_uploads(app: AppHandle, shared: State<Arc<Shared>>, flavour: String) -> Result<(), String> {
    let mut config = shared.config.lock().unwrap().clone();
    if let Some(f) = config.flavours.get_mut(&flavour) {
        f.skip_backup_suggestion = false;
    }
    save_config(&shared, &config)?;
    let _ = app.state::<Mutex<Sender<Msg>>>().lock().unwrap().send(Msg::Remove(flavour));
    Ok(())
}

/// Deletes a flavour's backup from the storage (the window has already confirmed).
#[tauri::command]
fn remove_backup(app: AppHandle, flavour: String) {
    let _ = app.state::<Mutex<Sender<Msg>>>().lock().unwrap().send(Msg::RemoveBackup(flavour));
}

/// The user OK'd a flavour's pending upload or download.
#[tauri::command]
fn approve(app: AppHandle, flavour: String) {
    let _ = app.state::<Mutex<Sender<Msg>>>().lock().unwrap().send(Msg::Approve(flavour));
}

fn set_paused(app: &AppHandle, paused: bool) {
    let shared = app.state::<Arc<Shared>>();
    let mut config = shared.config.lock().unwrap().clone();
    config.paused = paused;
    let _ = save_config(&shared, &config);
    send(app);
}

/// Where the app keeps its data: HEARTHSYNC_DATA when set, remembered in a pointer file in the default
/// folder so later starts find it however they're launched (an installer, an update restart, login).
fn data_dir(default: PathBuf) -> PathBuf {
    let pointer = default.join("data-location.txt");
    match std::env::var_os("HEARTHSYNC_DATA") {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            if dir != default {
                let _ = std::fs::create_dir_all(&default);
                let _ = std::fs::write(&pointer, dir.to_string_lossy().as_bytes());
            } else {
                let _ = std::fs::remove_file(&pointer);
            }
            dir
        }
        None => std::fs::read_to_string(&pointer)
            .ok()
            .map(|s| PathBuf::from(s.trim()))
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(default),
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| open_settings(app)))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(icons::Cache::default())
        .invoke_handler(tauri::generate_handler![get_state, save_settings, set_game_root, sign_in, sign_out, sync_now, approve, rename_location, open_location, set_storage, addon_icons, client_icons, make_backup, load_backup, skip_backup_suggestion, set_folded_sections, open_page, remove_uploads, remove_backup])
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let data_dir = data_dir(app.path().app_data_dir()?);
            // An unsigned macOS app can't keep a Keychain item across updates without a password prompt.
            if cfg!(target_os = "macos") {
                hearthsync_net::credentials::use_files_in(data_dir.clone());
            }
            let config_path = data_dir.join("config.json");
            let first_run = !config_path.exists();
            let mut config = Config::load(&config_path).unwrap_or_else(Config::new);
            if config.game_root.is_none() {
                config.game_root = game::default_roots().into_iter().find(|r| r.is_dir());
            }
            config.refresh_flavours();
            // Turned on once by an installed build; never by a development build.
            if !config.autostart_initialized && !cfg!(debug_assertions) {
                let _ = app.autolaunch().enable();
                config.autostart_initialized = true;
            }
            config.save(&config_path)?;
            let config_reviewed = config.reviewed;

            let status = MenuItem::with_id(app, "status", "Starting…", false, None::<&str>)?;
            let paused = CheckMenuItem::with_id(app, "pause", "Pause syncing", true, config.paused, None::<&str>)?;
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
            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().expect("bundle icon"))
                .tooltip("HearthSync")
                .menu(&menu)
                .show_menu_on_left_click(cfg!(target_os = "macos"))
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "sync" => send(app),
                    "pause" => {
                        let paused = app.state::<Tray>().paused.is_checked().unwrap_or(false);
                        set_paused(app, paused);
                    }
                    "settings" => open_settings(app),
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
                            open_settings(tray.app_handle());
                        }
                    }
                })
                .build(app)?;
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
                location: Default::default(),
            });
            let (tx, rx) = channel();
            app.manage(shared.clone());
            app.manage(Mutex::new(tx));
            let ui = TrayUi { app: app.handle().clone() };
            updater::spawn(app.handle().clone(), shared.clone());
            std::thread::spawn(move || worker::run(shared, rx, ui));

            if first_run || !config_reviewed || !signed_in {
                open_settings(app.handle());
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("starting HearthSync")
        .run(|_, event| {
            // Closing the settings window keeps the app running in the tray.
            if let RunEvent::ExitRequested { api, code: None, .. } = event {
                api.prevent_exit();
            }
        });
}
