//! What the settings window can ask the app to do: the commands of its `Request`s, each run on its own thread.

use crate::worker::{Job, Msg, Shared};
use crate::{icons, window};
use hearthsync_config::window::{ClientSizes, FlavourView, ProviderInfo, Push, SettingsChoice, WindowState};
use hearthsync_config::{Config, PROVIDERS, flavour_label, make_provider};
use hearthsync_core::folder;
use hearthsync_core::game;
use hearthsync_core::pieces;
use hearthsync_core::storage::Storage;
use hearthsync_core::sync::{Engine, GC_GRACE};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_plugin_autostart::ManagerExt;

/// Runs a command for the window: its result, or a message the window shows.
pub fn run(app: &AppHandle, shared: &Arc<Shared>, cmd: &str, args: &Value) -> Result<Value, String> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("{cmd}: no {key}"));
    let flavour = || text("flavour");
    let done = |()| Value::Null;
    match cmd {
        "get_state" => Ok(json!(get_state(app, shared))),
        "addon_icons" => addon_icons(shared, &flavour()?).map(|icons| json!(icons)),
        "client_icons" => Ok(json!(client_icons(app, shared))),
        "client_sizes" => Ok(json!(client_sizes(shared))),
        "save_settings" => {
            let settings = serde_json::from_value(args.get("settings").cloned().unwrap_or_default()).map_err(|e| e.to_string())?;
            save_settings(app, shared, settings).map(done)
        }
        "set_game_root" => set_game_root(shared, &text("path")?).map(done),
        "set_direction" => {
            let flag = |key: &str| args.get(key).and_then(Value::as_bool).ok_or_else(|| format!("{cmd}: no {key}"));
            set_direction(app, shared, &flavour()?, flag("upload")?, flag("download")?).map(done)
        }
        "sign_in" => {
            shared.provider().sign_in().map_err(|e| format!("{e:#}"))?;
            sync_now(app);
            Ok(Value::Null)
        }
        "sign_out" => shared.provider().sign_out().map(done).map_err(|e| e.to_string()),
        "sync_now" => Ok(done(sync_now(app))),
        "cancel" => Ok(done(cancel(shared, &flavour()?))),
        "approve" => {
            // The OK names the question the user saw: without one, there's nothing to give it to.
            let question = args.get("question").and_then(Value::as_u64).ok_or_else(|| format!("{cmd}: no question"))?;
            Ok(done(send_msg(app, Msg::Approve(flavour()?, question))))
        }
        "rename_location" => rename_location(shared, &text("name")?).map(Value::String),
        "open_location" => open_location(shared).map(done),
        "set_storage" => {
            let folder = args.get("folder").and_then(Value::as_str).map(PathBuf::from);
            set_storage(app, shared, &text("provider")?, folder).map(done)
        }
        "make_backup" => Ok(done(queue(app, shared, Job::Backup, flavour()?))),
        "load_backup" => Ok(done(queue(app, shared, Job::Restore, flavour()?))),
        "skip_backup_suggestion" => skip_backup_suggestion(app, shared, &flavour()?).map(done),
        "select_client" => {
            let picked = args.get("flavour").and_then(Value::as_str).map(str::to_string);
            edit_config(shared, |config| config.selected_client = picked).map(|_| Value::Null)
        }
        "set_folded_sections" => {
            let sections: Vec<String> = serde_json::from_value(args.get("sections").cloned().unwrap_or_default()).map_err(|e| e.to_string())?;
            edit_config(shared, |config| config.folded_sections = sections).map(|_| Value::Null)
        }
        "open_page" => open_page(&text("page")?).map(done),
        "remove_uploads" => remove_uploads(app, shared, &flavour()?).map(done),
        "remove_backup" => Ok(done(queue(app, shared, Job::RemoveBackup, flavour()?))),
        "keep_remote" => Ok(done(queue(app, shared, Job::KeepRemote, flavour()?))),
        "history" => history(shared, flavour()?),
        "set_history_keep" => {
            let days = args.get("days").and_then(Value::as_u64).ok_or_else(|| format!("{cmd}: no days"))?;
            // Out of range is refused as any other wrong number (0 is History off).
            set_history_keep(shared, flavour()?, u32::try_from(days).unwrap_or(u32::MAX)).map(done)
        }
        "restore_version" => Ok(done(queue(app, shared, Job::RestoreVersion(text("id")?), flavour()?))),
        "clear_history" => Ok(done(queue(app, shared, Job::ClearHistory, flavour()?))),
        _ => Err(format!("Unknown command {cmd}")),
    }
}

/// What each client's pieces take up, for Available Clients: its settings and each addon folder, on this computer and
/// packed (a linked addon counts nothing). Clients are worked out side by side, each remembering what its files pack
/// to (`<data>/<client>.packed.json`), so after the first time only changed files are read; one window asking at a
/// time.
fn client_sizes(shared: &Shared) -> std::collections::BTreeMap<String, ClientSizes> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let config = shared.config.lock().unwrap().clone();
    let clients: Vec<(String, PathBuf)> = config.flavours.keys().filter_map(|name| Some((name.clone(), config.flavour_dir(name)?))).collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = clients
            .iter()
            .map(|(name, dir)| {
                scope.spawn(move || {
                    let path = shared.data_dir.join(format!("{name}.packed.json"));
                    let mut cache = pieces::PackedCache::load(&path);
                    let mut of = |key: &str| cache.piece_size(dir, key).unwrap_or_default();
                    let settings = of(pieces::SETTINGS);
                    let addons = game::addon_folders(dir).unwrap_or_default();
                    let addons = addons.iter().map(|a| (a.clone(), of(&pieces::addon_key(a)))).collect();
                    let _ = cache.save(&path);
                    (name.clone(), ClientSizes { settings, addons })
                })
            })
            .collect();
        workers.into_iter().filter_map(|w| w.join().ok()).collect()
    })
}

/// Changes the settings and saves them, one change at a time: commands run on their own threads, and two changes
/// made to copies of the same settings would lose one.
pub fn edit_config(shared: &Shared, edit: impl FnOnce(&mut Config)) -> Result<Config, String> {
    let mut current = shared.config.lock().unwrap();
    let mut config = current.clone();
    edit(&mut config);
    config.save(&shared.config_path).map_err(|e| e.to_string())?;
    *current = config.clone();
    Ok(config)
}

/// Hands a message to the sync worker.
pub fn send_msg(app: &AppHandle, msg: Msg) {
    let _ = app.state::<Mutex<Sender<Msg>>>().lock().unwrap().send(msg);
}

pub fn sync_now(app: &AppHandle) {
    send_msg(app, Msg::SyncNow);
}

/// Stops what a client's worker is doing, or the job it waits to do: it sees the request at its next step
/// (`hearthsync_core::cancel`). Nothing happens when the client isn't busy.
fn cancel(shared: &Shared, flavour: &str) {
    {
        let mut statuses = shared.flavours.lock().unwrap();
        let Some(status) = statuses.get_mut(flavour).filter(|s| s.progress.is_some() || s.queued.is_some()) else { return };
        status.cancelling = true;
    }
    if let Some(request) = shared.cancels.lock().unwrap().get(flavour) {
        request.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    window::push(Push::State);
}

/// Hands a job to the sync worker, shown on the client's card as waiting until it starts: the worker runs one job at
/// a time, after the sync it may be in the middle of.
fn queue(app: &AppHandle, shared: &Shared, job: Job, flavour: String) {
    shared.flavours.lock().unwrap().entry(flavour.clone()).or_default().queued = Some(job.waiting().into());
    window::push(Push::State);
    send_msg(app, Msg::Job(job, flavour));
}

fn get_state(app: &AppHandle, shared: &Shared) -> WindowState {
    let config = shared.config.lock().unwrap().clone();
    let flavours = config
        .flavours
        .iter()
        .map(|(name, f)| {
            let dir = config.flavour_dir(name);
            let addons = dir.as_ref().and_then(|d| game::addon_folders(d).ok()).unwrap_or_default();
            // Only shown for a client that's on: an off client's addon list can't be opened.
            let linked = match &dir {
                Some(dir) if f.enabled => linked_addons(shared, name, dir, &addons),
                _ => Vec::new(),
            };
            FlavourView {
                status: shared.flavours.lock().unwrap().get(name).cloned(),
                name: name.clone(),
                label: flavour_label(name),
                found: dir.is_some(),
                enabled: f.enabled,
                options: f.options.clone(),
                addons,
                linked,
            }
        })
        .collect();
    let provider = shared.provider();
    let storage = provider.storage().ok();
    WindowState {
        provider_id: provider.id().to_string(),
        providers: PROVIDERS.iter().map(|(id, name)| ProviderInfo { id: id.to_string(), name: name.to_string() }).collect(),
        folder_path: config.folder_path.clone(),
        icloud_path: folder::icloud_dir(),
        provider_name: provider.name().to_string(),
        needs_sign_in: provider.needs_sign_in(),
        unavailable: provider.unavailable(),
        signed_in: provider.signed_in(),
        location: shared.location.lock().unwrap().clone().unwrap_or_default(),
        can_rename: storage.as_ref().is_some_and(|s| s.can_rename()),
        machine_name: config.machine.name.clone(),
        game_root: config.game_root.clone(),
        flavours,
        paused: config.paused,
        ask_before_download: config.ask_before_download,
        ask_before_upload: config.ask_before_upload,
        auto_update: config.auto_update,
        notifications: config.notifications,
        folded_sections: config.folded_sections.clone(),
        version: app.package_info().version.to_string(),
        update_ready: crate::updater::waiting_for_wow(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
        status: shared.status.lock().unwrap().clone(),
        blocked: shared.blocked.lock().unwrap().clone(),
        selected_client: config.selected_client.clone(),
    }
}

/// Every addon's icon, as a data URL: its own art, a game icon (fetched once and kept), or the question mark.
fn addon_icons(shared: &Shared, flavour: &str) -> Result<std::collections::BTreeMap<String, String>, String> {
    let dir = shared.config.lock().unwrap().flavour_dir(flavour).ok_or("no such flavour")?;
    Ok(icons::CACHE.for_window(&dir, flavour, &shared.data_dir.join("icons")))
}

/// The game clients' icons, keyed by flavour, from each client's own program.
fn client_icons(_app: &AppHandle, shared: &Shared) -> std::collections::BTreeMap<String, String> {
    let config = shared.config.lock().unwrap().clone();
    let flavours: Vec<(String, PathBuf)> = config.flavours.keys().filter_map(|name| Some((name.clone(), config.flavour_dir(name)?))).collect();
    icons::CACHE.for_clients(&flavours)
}

fn save_settings(app: &AppHandle, shared: &Shared, settings: SettingsChoice) -> Result<(), String> {
    edit_config(shared, |config| {
        config.reviewed = true;
        config.ask_before_download = settings.ask_before_download;
        config.ask_before_upload = settings.ask_before_upload;
        config.auto_update = settings.auto_update;
        config.notifications = settings.notifications;
        if !settings.machine_name.trim().is_empty() {
            config.machine.name = settings.machine_name.trim().chars().take(hearthsync_core::sync::MACHINE_NAME_MAX).collect();
        }
        for choice in settings.flavours {
            if let Some(f) = config.flavours.get_mut(&choice.name) {
                f.enabled = choice.enabled;
                f.options = choice.options;
            }
        }
    })?;
    let autolaunch = app.autolaunch();
    // Only when the choice changes: writing it points it at whichever copy of the app is running, a test build too.
    if autolaunch.is_enabled().ok() != Some(settings.autostart) {
        let _ = if settings.autostart { autolaunch.enable() } else { autolaunch.disable() };
    }
    sync_now(app);
    Ok(())
}

fn set_game_root(shared: &Shared, path: &str) -> Result<(), String> {
    let root = PathBuf::from(path);
    if game::flavours(&root).map(|f| f.is_empty()).unwrap_or(true) {
        return Err("Game directories not found (_retail_, _classic_, …) in specified path.".into());
    }
    edit_config(shared, |config| {
        config.game_root = Some(root);
        config.refresh_flavours();
    })
    .map(|_| ())
}

/// Sets which way a client's changes go from this computer, at once rather than with Save: an upload or download
/// waiting for the user's OK goes when that direction does (the window asks before turning one off). One way
/// stays on.
fn set_direction(app: &AppHandle, shared: &Shared, flavour: &str, upload: bool, download: bool) -> Result<(), String> {
    if !upload && !download {
        return Err("Uploads or downloads must remain enabled. Uncheck the client to stop syncing it.".into());
    }
    edit_config(shared, |config| {
        if let Some(f) = config.flavours.get_mut(flavour) {
            f.options.upload = upload;
            f.options.download = download;
        }
    })?;
    sync_now(app);
    Ok(())
}

/// Renames the storage directory; every computer keeps finding it.
fn rename_location(shared: &Shared, name: &str) -> Result<String, String> {
    let rename = || {
        let storage = shared.provider().storage()?;
        storage.rename_location(name)?;
        let current = storage.location()?;
        *shared.location.lock().unwrap() = Some(current.clone());
        Ok::<_, anyhow::Error>(current)
    };
    let current = rename().map_err(|e| format!("{e:#}"))?;
    window::push(Push::State);
    Ok(current)
}

/// Opens the storage directory (in the browser for an online provider).
fn open_location(shared: &Shared) -> Result<(), String> {
    let open = || {
        let url = shared.provider().storage()?.location_url()?.ok_or_else(|| anyhow::anyhow!("This storage has no directory to open"))?;
        open::that(url)?;
        Ok::<_, anyhow::Error>(())
    };
    open().map_err(|e| format!("{e:#}"))
}

/// Switches the storage: the provider's id, and for a shared directory, the directory. Files don't move; the new
/// storage starts empty until this computer (or another) uploads.
fn set_storage(app: &AppHandle, shared: &Shared, provider: &str, folder: Option<PathBuf>) -> Result<(), String> {
    if !PROVIDERS.iter().any(|(id, _)| *id == provider) {
        return Err(format!("Unknown storage {provider}"));
    }
    let folder = folder.filter(|_| provider == "folder");
    if let Some(folder) = folder.as_ref().filter(|f| !f.is_dir()) {
        return Err(format!("{} is not a directory", folder.display()));
    }
    let config = edit_config(shared, |config| {
        if folder.is_some() {
            config.folder_path = folder;
        }
        config.provider = provider.to_string();
    })?;
    *shared.provider.write().unwrap() = make_provider(&config);
    *shared.location.lock().unwrap() = None;
    shared.flavours.lock().unwrap().clear();
    sync_now(app);
    Ok(())
}

/// Opens one of HearthSync's own pages in the browser; the window names a page, never a URL.
fn open_page(page: &str) -> Result<(), String> {
    let url = match page {
        "site" => "https://sememtac.github.io/HearthSync/",
        "privacy" => "https://sememtac.github.io/HearthSync/privacy.html",
        _ => return Err(format!("Unknown page {page}")),
    };
    open::that(url).map_err(|e| e.to_string())
}

/// Syncs a client without the suggested first backup.
fn skip_backup_suggestion(app: &AppHandle, shared: &Shared, flavour: &str) -> Result<(), String> {
    edit_config(shared, |config| {
        if let Some(f) = config.flavours.get_mut(flavour) {
            f.skip_backup_suggestion = true;
        }
    })?;
    sync_now(app);
    Ok(())
}

/// Deletes everything uploaded for a flavour from the storage (the window has already confirmed). Its backup
/// suggestion comes back, so this computer doesn't upload again before the user decides.
fn remove_uploads(app: &AppHandle, shared: &Shared, flavour: &str) -> Result<(), String> {
    edit_config(shared, |config| {
        if let Some(f) = config.flavours.get_mut(flavour) {
            f.skip_backup_suggestion = false;
        }
    })?;
    queue(app, shared, Job::Remove, flavour.to_string());
    Ok(())
}

/// A client's addon folders that are links or hold one (left alone by the engine), worked out at most every half
/// minute: finding a link inside means walking every addon folder (thousands of files), and the window asks for
/// the state a few times a second during a transfer.
fn linked_addons(shared: &Shared, name: &str, dir: &Path, addons: &[String]) -> Vec<String> {
    const EVERY: Duration = Duration::from_secs(30);
    let mut cache = shared.linked.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, linked)) = cache.get(name).filter(|(when, _)| when.elapsed() < EVERY) {
        return linked.clone();
    }
    let linked: Vec<String> = addons.iter().filter(|a| pieces::linked(dir, &pieces::addon_key(a))).cloned().collect();
    cache.insert(name.to_string(), (Instant::now(), linked.clone()));
    linked
}

/// A client's engine on the storage, for a command that reads or changes what's stored there.
fn engine<'a>(shared: &Shared, storage: &'a dyn Storage, flavour: String) -> Result<Engine<&'a dyn Storage>, String> {
    let config = shared.config.lock().unwrap().clone();
    let flavour_dir = config.flavour_dir(&flavour).ok_or_else(|| "Game directory not found".to_string())?;
    let options = config.flavours.get(&flavour).map(|f| f.options.clone()).unwrap_or_default();
    Ok(Engine {
        remote: storage,
        flavour,
        flavour_dir,
        data_dir: shared.data_dir.clone(),
        me: config.machine.clone(),
        options,
        progress: None,
        gc_grace: GC_GRACE,
    })
}

/// Every version of a client that can be gone back to, newest first, for the History popup.
fn history(shared: &Shared, flavour: String) -> Result<Value, String> {
    let storage = shared.provider().storage().map_err(|e| format!("{e:#}"))?;
    engine(shared, &*storage, flavour)?.history().map(|history| json!(history)).map_err(|e| format!("{e:#}"))
}

/// Chooses how far back a client's History goes, for every computer.
fn set_history_keep(shared: &Shared, flavour: String, days: u32) -> Result<(), String> {
    let storage = shared.provider().storage().map_err(|e| format!("{e:#}"))?;
    engine(shared, &*storage, flavour)?.set_keep_days(days).map_err(|e| format!("{e:#}"))
}
