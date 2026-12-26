//! HearthSync's tray app: the menu, the settings window, and the commands the window calls.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod icons;
mod updater;
mod worker;

use hearthsync_config::{Config, PROVIDERS, flavour_label, make_provider};
use hearthsync_core::game;
use hearthsync_core::sync::{Engine, GC_GRACE, Options};
use hearthsync_core::folder;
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
use worker::{Job, Msg, Shared};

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
        .min_inner_size(480.0, 480.0)
        // Windows: draw on the CPU (WebView2's GPU helper alone took ~160 MB of the ~290 MB the open window used),
        // run the network service inside the main WebView2 process (one process fewer, ~10 MB), and leave out the
        // browser's background features this window has no use for (~7 MB). The --disable-features list is the
        // one Tauri sets by default.
        .additional_browser_args(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --enable-features=NetworkServiceInProcess2              --disable-gpu --disable-background-networking --disable-component-update --disable-extensions              --disable-sync --no-pings",
        );
    // Set the icon explicitly (large and small): otherwise Windows' taskbar falls back to the icon it
    // cached for the exe's path, which can be an older version's.
    if let Some(icon) = app.default_window_icon().cloned() {
        match window.icon(icon) {
            Ok(with_icon) => window = with_icon,
            Err(_) => return,
        }
    }
    let Ok(window) = window.build() else { return };
    // Minimized or in the background, the window asks WebView2 to keep its memory low; a minimized window then
    // gives back most of its working set (~260 MB of ~380 MB measured).
    let background = window.clone();
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Focused(_) | tauri::WindowEvent::Resized(_)) {
            let hidden = background.is_minimized().unwrap_or(false) || !background.is_focused().unwrap_or(true);
            low_memory(&background, hidden);
        }
    });
}

/// Windows: asks WebView2 to use as little memory as it can (dropping caches, trimming its working set) or to
/// go back to normal. Elsewhere it does nothing.
fn low_memory(window: &tauri::WebviewWindow, low: bool) {
    #[cfg(windows)]
    let _ = window.with_webview(move |webview| {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19,
        };
        use windows_core::Interface;
        let level = if low { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
        // SAFETY: plain COM calls on the webview's own controller, on the thread Tauri runs this closure on.
        unsafe {
            if let Ok(core) = webview.controller().CoreWebView2().and_then(|c| c.cast::<ICoreWebView2_19>()) {
                let _ = core.SetMemoryUsageTargetLevel(level);
            }
        }
    });
    #[cfg(not(windows))]
    let _ = (window, low);
}

fn save_config(shared: &Shared, config: &Config) -> Result<(), String> {
    config.save(&shared.config_path).map_err(|e| e.to_string())?;
    *shared.config.lock().unwrap() = config.clone();
    Ok(())
}

/// Hands a message to the sync worker.
fn send_msg(app: &AppHandle, msg: Msg) {
    let _ = app.state::<Mutex<Sender<Msg>>>().lock().unwrap().send(msg);
}

fn send(app: &AppHandle) {
    send_msg(app, Msg::SyncNow);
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
    json!({
        "providerId": provider.id(),
        "providers": providers,
        "folderPath": config.folder_path,
        "icloudPath": folder::icloud_dir(),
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
    send_msg(&app, Msg::Job(Job::Backup, flavour));
}

/// Loads a flavour's backup onto this computer (the window has already confirmed overwriting).
#[tauri::command]
fn load_backup(app: AppHandle, flavour: String) {
    send_msg(&app, Msg::Job(Job::Restore, flavour));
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
    send_msg(&app, Msg::Job(Job::Remove, flavour));
    Ok(())
}

/// Deletes a flavour's backup from the storage (the window has already confirmed).
#[tauri::command]
fn remove_backup(app: AppHandle, flavour: String) {
    send_msg(&app, Msg::Job(Job::RemoveBackup, flavour));
}

/// The settings guard's "download instead": this computer's waiting session is kept as a spare copy and the
/// latest settings come down instead.
#[tauri::command]
fn keep_remote(app: AppHandle, flavour: String) {
    send_msg(&app, Msg::Job(Job::KeepRemote, flavour));
}

/// Every version of a client that can be gone back to, newest first, for the History window.
#[tauri::command]
async fn history(shared: State<'_, Arc<Shared>>, flavour: String) -> Result<Value, String> {
    let shared = shared.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
        let config = shared.config.lock().unwrap().clone();
        let storage = shared.provider().storage().map_err(|e| format!("{e:#}"))?;
        let flavour_dir = config.flavour_dir(&flavour).ok_or_else(|| "its game directory isn't there".to_string())?;
        let options = config.flavours.get(&flavour).map(|f| f.options.clone()).unwrap_or_default();
        let engine = Engine {
            remote: &*storage,
            flavour,
            flavour_dir,
            data_dir: shared.data_dir.clone(),
            me: config.machine.clone(),
            options,
            progress: None,
            gc_grace: GC_GRACE,
        };
        engine.history().map(|versions| json!(versions)).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Goes back to a version from the History window (the window has already confirmed).
#[tauri::command]
fn restore_version(app: AppHandle, flavour: String, id: String) {
    send_msg(&app, Msg::Job(Job::RestoreVersion(id), flavour));
}

/// The user OK'd a flavour's pending upload or download.
#[tauri::command]
fn approve(app: AppHandle, flavour: String) {
    send_msg(&app, Msg::Approve(flavour));
}

fn set_paused(app: &AppHandle, paused: bool) {
    let shared = app.state::<Arc<Shared>>();
    let mut config = shared.config.lock().unwrap().clone();
    config.paused = paused;
    let _ = save_config(&shared, &config);
    send(app);
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| open_settings(app)))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(icons::Cache::default())
        .invoke_handler(tauri::generate_handler![get_state, save_settings, set_game_root, sign_in, sign_out, sync_now, approve, rename_location, open_location, set_storage, addon_icons, client_icons, make_backup, load_backup, skip_backup_suggestion, set_folded_sections, open_page, remove_uploads, remove_backup, keep_remote, history, restore_version])
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let data_dir = hearthsync_config::remember_data_dir(&app.path().app_data_dir()?);
            // Held while the app runs, so the command line knows not to change the settings under it.
            app.manage(hearthsync_config::try_lock(&data_dir, hearthsync_config::APP_LOCK)?);
            // An unsigned macOS app can't keep a Keychain item across updates without a password prompt.
            if cfg!(target_os = "macos") {
                hearthsync_net::credentials::use_files_in(data_dir.clone());
            }
            let config_path = hearthsync_config::config_path(&data_dir);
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
