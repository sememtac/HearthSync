#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! HearthSync's settings window, drawn natively (iced, on the CPU). The tray app starts it and talks to it over
//! stdin and stdout (`ipc`); it shows what the app reports and asks the app to do what the user chooses.

mod clients;
mod frame;
mod ipc;
#[cfg(target_os = "macos")]
mod mac;
mod modals;
mod replay;
mod settings;
mod status;
mod storage;
mod theme;
mod when;
mod widgets;

use hearthsync_config::window::{ClientSizes, FlavourChoice, Push, SettingsChoice, WindowState};
use hearthsync_core::sync::{self, Options};
use iced::widget::{column, container, image, mouse_area, operation, scrollable, space, stack};
use iced::{Element, Length, Padding, Size, Subscription, Task, window};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use theme::Look;

pub const MAIN: &str = "main";
/// The smallest the window goes.
const MIN_SIZE: Size = Size::new(480.0, 480.0);
/// The sections, in window order, by the names their folds are saved under.
pub const SECTIONS: [&str; 5] = ["status", "storage", "game", "clients", "config"];

fn main() -> iced::Result {
    #[cfg(target_os = "linux")]
    theme::choose_fonts();
    let icon = window::icon::from_file_data(include_bytes!("../../hearthsync-app/icons/128x128.png"), None).ok();
    iced::application(App::new, App::update, App::view)
        .scale_factor(|app: &App| app.zoom)
        .subscription(App::subscription)
        .title("HearthSync")
        .font(include_bytes!("../assets/fonts/Marcellus-Regular.ttf").as_slice())
        .default_font(theme::MARCELLUS)
        .window(window::Settings {
            size: Size::new(600.0, 720.0),
            min_size: Some(MIN_SIZE),
            decorations: false,
            icon,
            #[cfg(target_os = "windows")]
            platform_specific: window::settings::PlatformSpecific {
                // The thin system border, shadow and rounded corners the old window had.
                undecorated_shadow: true,
                corner_preference: window::settings::platform::CornerPreference::Round,
                ..Default::default()
            },
            // The name window rules go by (Hyprland's `class`), matching the app's .desktop entry.
            #[cfg(target_os = "linux")]
            platform_specific: window::settings::PlatformSpecific {
                application_id: "HearthSync".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .run()
}

/// Two presses on the title bar this close are a double click (Windows' default double-click time).
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// Buttons the user pressed, kept disabled until the app's next picture (it redraws the cards anew).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Click {
    Approve,
    KeepRemote,
    Backup,
    Skip,
    Cancel,
}

/// The inline confirmation open on a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    /// Replace the existing backup.
    Make,
    /// Load the backup onto this computer.
    Load,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Autostart,
    AskDownload,
    AskUpload,
    AutoUpdate,
    Notifications,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlavourField {
    Enabled,
    Settings,
    Addons,
    /// Off: this computer only downloads the client.
    Upload,
    /// Off: this computer only uploads the client.
    Download,
}

/// Unsaved choices in the window; Save sends them.
#[derive(Debug, Clone, Default)]
pub struct Edits {
    pub machine_name: String,
    pub autostart: bool,
    pub ask_download: bool,
    pub ask_upload: bool,
    pub auto_update: bool,
    pub notifications: bool,
    pub flavours: Vec<FlavourEdit>,
}

#[derive(Debug, Clone)]
pub struct FlavourEdit {
    pub name: String,
    pub enabled: bool,
    pub settings: bool,
    pub addons: bool,
    pub excluded: BTreeSet<String>,
    pub upload: bool,
    pub download: bool,
    /// The addon chooser: open, and its Search text.
    pub open: bool,
    pub filter: String,
}

impl Edits {
    fn from(state: &WindowState) -> Self {
        Edits {
            machine_name: state.machine_name.clone(),
            autostart: state.autostart,
            ask_download: state.ask_before_download,
            ask_upload: state.ask_before_upload,
            auto_update: state.auto_update,
            notifications: state.notifications,
            flavours: state
                .flavours
                .iter()
                .map(|f| FlavourEdit {
                    name: f.name.clone(),
                    enabled: f.enabled,
                    settings: f.options.settings,
                    addons: f.options.addons,
                    excluded: f.options.excluded_addons.iter().cloned().collect(),
                    upload: f.options.upload,
                    download: f.options.download,
                    open: false,
                    filter: String::new(),
                })
                .collect(),
        }
    }

    fn choice(&self) -> SettingsChoice {
        SettingsChoice {
            machine_name: self.machine_name.clone(),
            autostart: self.autostart,
            ask_before_download: self.ask_download,
            ask_before_upload: self.ask_upload,
            auto_update: self.auto_update,
            notifications: self.notifications,
            flavours: self
                .flavours
                .iter()
                .map(|f| FlavourChoice {
                    name: f.name.clone(),
                    enabled: f.enabled,
                    options: Options {
                        settings: f.settings,
                        addons: f.addons,
                        excluded_addons: f.excluded.iter().cloned().collect(),
                        upload: f.upload,
                        download: f.download,
                    },
                })
                .collect(),
        }
    }

    pub fn flavour(&self, name: &str) -> Option<&FlavourEdit> {
        self.flavours.iter().find(|f| f.name == name)
    }

    fn flavour_mut(&mut self, name: &str) -> Option<&mut FlavourEdit> {
        self.flavours.iter_mut().find(|f| f.name == name)
    }
}

/// The History popup.
#[derive(Debug, Clone)]
pub struct History {
    pub flavour: String,
    pub label: String,
    /// The versions, how far back they go and what they take up, once the app has read them.
    pub loaded: Option<Result<sync::History, String>>,
    /// What it's asking before it acts, if anything.
    pub ask: Option<HistoryAsk>,
    /// Why the app couldn't change how far back History goes.
    pub keep_error: Option<String>,
}

/// What the History popup asks before it acts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HistoryAsk {
    /// Load the version at this place in the list.
    Load(usize),
    /// Turn History off.
    Off,
    /// Remove every earlier version.
    Clear,
}

/// The popup asking before Remove (everything uploaded) or Remove backup.
#[derive(Debug, Clone)]
pub struct Removing {
    pub flavour: String,
    pub label: String,
    pub all: bool,
}

/// The painted frame, shared with the paint task.
#[derive(Clone)]
pub struct Painted(pub Arc<frame::Frame>);

impl std::fmt::Debug for Painted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Painted({:?})", self.0.size)
    }
}

pub struct App {
    pub state: Option<WindowState>,
    pub load_error: Option<String>,
    pub status: String,
    pub edits: Edits,
    pub folded: BTreeSet<String>,
    folds_restored: bool,
    pub client_icons: HashMap<String, image::Handle>,
    /// What each client's settings and addon folders take up, on this computer and packed, once the app has worked it out.
    pub client_sizes: BTreeMap<String, ClientSizes>,
    /// Per flavour, per addon folder.
    pub addon_icons: HashMap<String, HashMap<String, image::Handle>>,
    icons_asked: HashSet<String>,
    pub storage_error: Option<String>,
    pub storage_hint: bool,
    pub account_error: Option<String>,
    pub signing_in: bool,
    /// The storage directory's new name while it's being renamed.
    pub folder_edit: Option<String>,
    pub folder_saving: bool,
    pub folder_error: Option<String>,
    pub root_error: Option<String>,
    pub confirming: Option<(String, Confirm)>,
    pub clicked: HashSet<(String, Click)>,
    /// "Later" in the backup popup: hidden until the window opens again.
    pub backup_later: bool,
    /// The client picked in Status, whose status the header shows.
    pub selected: Option<String>,
    /// When the title bar was last pressed: a second press soon after is a double click.
    title_pressed: Option<Instant>,
    pub history: Option<History>,
    pub removing: Option<Removing>,
    /// The popup asking before a client's uploads or downloads are turned off: the client, and which.
    pub direction_ask: Option<(String, FlavourField)>,
    pub saved: bool,
    saved_count: u64,
    /// Unix seconds, for "3 min ago".
    pub now: i64,
    window: Option<window::Id>,
    size: Size,
    scale: f32,
    /// A frame is being painted; `paint_again`: the size changed meanwhile.
    painting: bool,
    paint_again: bool,
    pub frame: Option<Arc<frame::Frame>>,
    pub portrait_hover: bool,
    /// The page's scroll, for the scrollbar drawn beside it.
    pub scroll: widgets::Scroll,
    bench: Option<Bench>,
    script: Option<replay::Script>,
    /// How many times the script has waited on its current step.
    pub waited: u32,
    /// `HEARTHSYNC_WINDOW_ZOOM`: drawn this much larger than the display's scale (screenshots at another scale).
    zoom: f32,
    #[cfg(target_os = "macos")]
    edge_drag: Option<mac::EdgeDrag>,
}

/// `HEARTHSYNC_WINDOW_BENCH=<file>`: scrolls 40 px every frame, alternately down and up; after 120 frames to settle
/// (a test script may open things meanwhile), times 300, writes the average frame time to <file> and quits.
struct Bench {
    out: String,
    frames: u32,
    start: Option<Instant>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Result<WindowState, String>),
    /// A client's card was clicked: the header shows its status (clicked again, nothing).
    Select(String),
    /// Cancel on a card: what the client is doing (or waits to do) stops.
    Cancel(String),
    ClientSizes(Result<BTreeMap<String, ClientSizes>, String>),
    Refreshed(Result<WindowState, String>),
    App(ipc::Event),
    ClientIcons(Result<BTreeMap<String, String>, String>),
    AddonIcons(String, Result<BTreeMap<String, String>, String>),
    /// A command's answer nothing waits for.
    Done(Result<Value, String>),
    Tick,
    Opened(window::Id, Size),
    Resized(Size),
    Scale(f32),
    Painted(Painted),
    Drag,
    /// Resizing from an edge or corner (the window has no system frame to grab).
    Resize(window::Direction),
    /// Cmd+H on the Mac: the window goes away until Settings… brings it back.
    #[cfg(target_os = "macos")]
    Hide,
    /// The Mac: an edge drag began, the mouse moved, the button came up (`mac::EdgeDrag`).
    #[cfg(target_os = "macos")]
    EdgeDragStarted(Option<mac::EdgeDrag>),
    #[cfg(target_os = "macos")]
    EdgeDragMoved,
    #[cfg(target_os = "macos")]
    EdgeDragEnded,
    Close,
    PortraitHover(bool),
    OpenPage(&'static str),
    Escape,
    Fold(&'static str),
    Pick(String),
    BrowseFolder,
    FolderChosen(Option<PathBuf>),
    StorageSet(Result<Value, String>),
    SignIn,
    SignedIn(Result<Value, String>),
    SignOut,
    Reload(Result<Value, String>),
    RenameStart,
    RenameInput(String),
    RenameSave,
    Renamed(Result<String, String>),
    RenameCancel,
    OpenLocation,
    LocationOpened(Result<Value, String>),
    BrowseGame,
    GameChosen(Option<PathBuf>),
    GameSet(Result<Value, String>),
    MachineName(String),
    Toggle(Field),
    FlavourToggle(String, FlavourField),
    AddonToggle(String, String),
    AddonFilter(String, String),
    AddonList(String),
    AddonsAll(String, bool),
    Save,
    Saved(Result<Value, String>),
    HideSaved(u64),
    SyncNow,
    Approve(String),
    KeepRemote(String),
    MakeBackup(String),
    SkipBackup(String),
    BackupLater,
    Ask(String, Confirm),
    ConfirmYes,
    ConfirmNo,
    AskRemove(String, bool),
    RemoveYes,
    RemoveNo,
    DirectionYes,
    DirectionNo,
    OpenHistory(String),
    HistoryLoaded(String, Result<sync::History, String>),
    /// How far back History goes (days), picked in its popup.
    HistoryKeep(u32),
    /// The app's answer to that: the client, the days to go back to if it failed, and the result.
    HistoryKept(String, u32, Result<(), String>),
    HistoryPick(usize),
    HistoryClear,
    HistoryYes,
    HistoryNo,
    HistoryClose,
    /// The page scrolled (or changed size).
    Scrolled(scrollable::Viewport),
    /// The scrollbar moves the page: to an offset, or by a step (its arrows).
    ScrollTo(f32),
    ScrollStep(f32),
    Frame(Instant),
    Script(usize),
    Shot(String, usize, window::Screenshot),
}

/// Resolves after `d` without holding up the window.
pub async fn sleep(d: Duration) {
    let (tx, rx) = iced::futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        std::thread::sleep(d);
        let _ = tx.send(());
    });
    let _ = rx.await;
}

fn load() -> Task<Message> {
    Task::perform(ipc::call::<WindowState>("get_state", Value::Null), Message::Loaded)
}

fn send(cmd: &'static str, args: Value) -> Task<Message> {
    Task::perform(ipc::request(cmd, args), Message::Done)
}

fn flavour_arg(name: &str) -> Value {
    json!({ "flavour": name })
}

/// What a fresh look at the app's state changes in the window: the cards, each client's addon folders, the storage
/// directory's name. Unsaved edits (the ticks) are kept apart, in `Edits`. Returns the clients whose addons changed
/// (installed or removed meanwhile, with CurseForge say).
fn take_refresh(state: &mut WindowState, fresh: WindowState) -> Vec<String> {
    let mut changed = Vec::new();
    for f in &mut state.flavours {
        if let Some(g) = fresh.flavours.iter().find(|g| g.name == f.name) {
            f.status = g.status.clone();
            // As saved: a client turned on with Save gets its card (unsaved ticks are the edits').
            f.enabled = g.enabled;
            if f.addons != g.addons || f.linked != g.linked {
                f.addons = g.addons.clone();
                f.linked = g.linked.clone();
                changed.push(f.name.clone());
            }
        }
    }
    state.status = fresh.status;
    state.blocked = fresh.blocked;
    state.location = fresh.location;
    state.update_ready = fresh.update_ready;
    changed
}

/// An icon from the app: a data URL's image (addon art, a game program's icon).
fn data_url_image(url: &str) -> Option<image::Handle> {
    use base64::Engine;
    let data = url.strip_prefix("data:")?.split_once(";base64,")?.1;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    Some(image::Handle::from_bytes(bytes))
}

impl App {
    fn new() -> (Self, Task<Message>) {
        let bench = std::env::var("HEARTHSYNC_WINDOW_BENCH").ok().map(|out| Bench { out, frames: 0, start: None });
        let script = replay::Script::load();
        let app = App {
            state: None,
            load_error: None,
            status: "Loading…".into(),
            edits: Edits::default(),
            folded: BTreeSet::new(),
            folds_restored: false,
            client_icons: HashMap::new(),
            client_sizes: BTreeMap::new(),
            addon_icons: HashMap::new(),
            icons_asked: HashSet::new(),
            storage_error: None,
            storage_hint: false,
            account_error: None,
            signing_in: false,
            folder_edit: None,
            folder_saving: false,
            folder_error: None,
            root_error: None,
            confirming: None,
            clicked: HashSet::new(),
            backup_later: false,
            selected: None,
            title_pressed: None,
            history: None,
            removing: None,
            direction_ask: None,
            saved: false,
            saved_count: 0,
            now: when::now(),
            window: None,
            size: Size::new(600.0, 720.0),
            scale: 1.0,
            painting: false,
            paint_again: false,
            frame: None,
            portrait_hover: false,
            scroll: widgets::Scroll::default(),
            bench,
            script,
            waited: 0,
            zoom: std::env::var("HEARTHSYNC_WINDOW_ZOOM").ok().and_then(|z| z.parse().ok()).filter(|z: &f32| *z > 0.0).unwrap_or(1.0),
            #[cfg(target_os = "macos")]
            edge_drag: None,
        };
        (app, load())
    }

    /// The label of a flavour, by name.
    pub fn label(&self, name: &str) -> String {
        self.state
            .as_ref()
            .and_then(|s| s.flavours.iter().find(|f| f.name == name))
            .map(|f| f.label.clone())
            .unwrap_or_else(|| name.to_string())
    }

    /// The tile shown as chosen: iCloud Drive when the shared directory is the iCloud Drive directory.
    pub fn chosen_tile(&self) -> String {
        let Some(state) = &self.state else { return String::new() };
        let in_icloud = match (&state.icloud_path, &state.folder_path) {
            (Some(icloud), Some(folder)) => icloud.to_string_lossy().to_lowercase() == folder.to_string_lossy().to_lowercase(),
            _ => false,
        };
        if state.provider_id == "folder" && in_icloud { "icloud".into() } else { state.provider_id.clone() }
    }

    /// The storage's name as people know it ("iCloud Drive" rather than "Shared Directory" for its directory).
    pub fn storage_name(&self) -> String {
        if self.chosen_tile() == "icloud" {
            return "iCloud Drive".into();
        }
        self.state.as_ref().map(|s| s.provider_name.clone()).unwrap_or_default()
    }

    fn set_storage(&mut self, provider: &str, folder: Option<PathBuf>) -> Task<Message> {
        self.storage_error = None;
        Task::perform(ipc::request("set_storage", json!({ "provider": provider, "folder": folder })), Message::StorageSet)
    }

    /// Paints the frame for the window's size and scale, one at a time: dragging an edge sends a stream of
    /// sizes, and the next paint starts with the latest once this one is done.
    fn paint(&mut self) -> Task<Message> {
        if self.painting {
            self.paint_again = true;
            return Task::none();
        }
        self.painting = true;
        let (size, scale) = (self.size, self.scale);
        Task::perform(async move { Painted(Arc::new(frame::paint(size, scale))) }, Message::Painted)
    }

    fn fetch_icons(&mut self) -> Task<Message> {
        let Some(state) = &self.state else { return Task::none() };
        let mut tasks = Vec::new();
        if self.icons_asked.insert("*clients".into()) {
            tasks.push(Task::perform(ipc::call::<BTreeMap<String, String>>("client_icons", Value::Null), Message::ClientIcons));
        }
        // Worked out afresh with each look at the clients (a new game directory, addons updated since).
        tasks.push(Task::perform(ipc::call::<BTreeMap<String, ClientSizes>>("client_sizes", Value::Null), Message::ClientSizes));
        for f in state.flavours.iter().filter(|f| f.found) {
            if self.icons_asked.insert(f.name.clone()) {
                let name = f.name.clone();
                tasks.push(Task::perform(ipc::call::<BTreeMap<String, String>>("addon_icons", flavour_arg(&name)), move |r| {
                    Message::AddonIcons(name.clone(), r)
                }));
            }
        }
        Task::batch(tasks)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Loaded(Ok(state)) => {
                self.status = state.status.clone();
                self.selected = state.selected_client.clone();
                if !self.folds_restored {
                    self.folds_restored = true;
                    self.folded = state.folded_sections.iter().cloned().collect();
                }
                self.edits = Edits::from(&state);
                self.clicked.clear();
                self.load_error = None;
                self.state = Some(state);
                return self.fetch_icons();
            }
            Message::Loaded(Err(e)) => self.load_error = Some(e),
            Message::Refreshed(Ok(fresh)) => {
                // The header keeps to the status lines the app pushes, which can be newer than this answer.
                if let Some(state) = &mut self.state {
                    let installed = take_refresh(state, fresh);
                    self.clicked.clear();
                    if !installed.is_empty() {
                        // The new addons' icons, and the sizes with them in.
                        for name in &installed {
                            self.icons_asked.remove(name);
                        }
                        return self.fetch_icons();
                    }
                }
            }
            Message::Refreshed(Err(_)) => {}
            Message::App(ipc::Event::Push(Push::Status(text))) => self.status = text,
            Message::App(ipc::Event::Push(Push::State)) => {
                return Task::perform(ipc::call::<WindowState>("get_state", Value::Null), Message::Refreshed);
            }
            Message::App(ipc::Event::Push(Push::Focus)) => {
                if let Some(id) = self.window {
                    // Focusing a minimized window does nothing: it's restored first (on the Mac, shown after Cmd+H).
                    let show = window::minimize(id, false).chain(window::gain_focus(id));
                    #[cfg(target_os = "macos")]
                    let show = window::run(id, |_| mac::unhide())
                        .discard()
                        .chain(window::set_mode(id, window::Mode::Windowed))
                        .chain(show);
                    return show;
                }
            }
            Message::App(ipc::Event::Gone) => return iced::exit(),
            Message::ClientSizes(Ok(sizes)) => self.client_sizes = sizes,
            Message::ClientSizes(Err(_)) => {}
            Message::ClientIcons(Ok(urls)) => {
                self.client_icons = urls.iter().filter_map(|(k, v)| Some((k.clone(), data_url_image(v)?))).collect();
            }
            Message::AddonIcons(flavour, Ok(urls)) => {
                let icons = urls.iter().filter_map(|(k, v)| Some((k.clone(), data_url_image(v)?))).collect();
                self.addon_icons.insert(flavour, icons);
            }
            Message::ClientIcons(Err(_)) | Message::AddonIcons(_, Err(_)) | Message::Done(_) => {}
            Message::Tick => {
                self.now = when::now();
                // As the old page redrew its cards: a press the app didn't act on doesn't keep the buttons off.
                self.clicked.clear();
            }
            Message::Opened(id, size) => {
                self.window = Some(id);
                self.size = size;
                let start = self.script.as_ref().map(|_| Task::done(Message::Script(0))).unwrap_or_else(Task::none);
                #[cfg(target_os = "macos")]
                let start = start.chain(
                    window::run(id, |w| {
                        mac::round_corners(w);
                        mac::drop_menu();
                    })
                    .discard(),
                );
                return Task::batch([window::scale_factor(id).map(Message::Scale), start]);
            }
            Message::Resized(size) => {
                if size != self.size && size.width > 0.0 && size.height > 0.0 {
                    self.size = size;
                    return self.paint();
                }
            }
            Message::Scale(display) => {
                let scale = display * self.zoom;
                theme::set_scale(scale);
                if scale != self.scale || self.frame.is_none() {
                    self.scale = scale;
                    return self.paint();
                }
            }
            Message::Painted(Painted(frame)) => {
                self.painting = false;
                let stale = frame.size != self.size || frame.scale != self.scale;
                self.frame = Some(frame);
                if std::mem::take(&mut self.paint_again) || stale {
                    return self.paint();
                }
                // The shadow follows the rounded corners at the new size.
                #[cfg(target_os = "macos")]
                if let Some(id) = self.window {
                    return window::run(id, |w| mac::refresh_shadow(w)).discard();
                }
            }
            Message::Drag => {
                // A second press soon after the first is a double click: maximized, or back to the size before (as a
                // title bar does, after a maximize by Snap too), rather than another drag.
                let double = self.title_pressed.is_some_and(|at| at.elapsed() <= DOUBLE_CLICK);
                self.title_pressed = (!double).then(Instant::now);
                if let Some(id) = self.window {
                    return if double { window::toggle_maximize(id) } else { window::drag(id) };
                }
            }
            Message::Resize(direction) => {
                if let Some(id) = self.window {
                    #[cfg(target_os = "macos")]
                    return window::run(id, move |w| mac::EdgeDrag::start(w, direction)).map(Message::EdgeDragStarted);
                    #[cfg(not(target_os = "macos"))]
                    return window::drag_resize(id, direction);
                }
            }
            #[cfg(target_os = "macos")]
            Message::EdgeDragStarted(drag) => self.edge_drag = drag,
            #[cfg(target_os = "macos")]
            Message::EdgeDragMoved => {
                if let (Some(id), Some(drag)) = (self.window, self.edge_drag) {
                    let min = (f64::from(MIN_SIZE.width), f64::from(MIN_SIZE.height));
                    return window::run(id, move |w| drag.follow(w, min.0, min.1))
                        .then(|held| if held { Task::none() } else { Task::done(Message::EdgeDragEnded) });
                }
            }
            #[cfg(target_os = "macos")]
            Message::EdgeDragEnded => self.edge_drag = None,
            Message::Close => {
                if let Some(id) = self.window {
                    return window::close(id);
                }
            }
            #[cfg(target_os = "macos")]
            Message::Hide => {
                if let Some(id) = self.window {
                    return window::set_mode(id, window::Mode::Hidden).chain(window::run(id, |_| mac::hide()).discard());
                }
            }
            Message::PortraitHover(on) => self.portrait_hover = on,
            Message::OpenPage(page) => return send("open_page", json!({ "page": page })),
            Message::Escape => {
                if self.removing.is_some() {
                    self.removing = None;
                } else if self.history.is_some() {
                    self.history = None;
                } else if self.direction_ask.is_some() {
                    self.direction_ask = None;
                } else if self.folder_edit.is_some() {
                    self.folder_edit = None;
                }
            }
            Message::Fold(section) => {
                if !self.folded.remove(section) {
                    self.folded.insert(section.to_string());
                }
                let folded: Vec<&str> = SECTIONS.iter().copied().filter(|s| self.folded.contains(*s)).collect();
                return send("set_folded_sections", json!({ "sections": folded }));
            }
            Message::Pick(id) => {
                if id == self.chosen_tile() {
                    return Task::none();
                }
                if id == "icloud" {
                    let path = self.state.as_ref().and_then(|s| s.icloud_path.clone());
                    return match path {
                        Some(path) => self.set_storage("folder", Some(path)),
                        None => {
                            self.storage_error = Some(if cfg!(target_os = "macos") {
                                "iCloud Drive is off on this Mac. Turn it on in System Settings, under your name, iCloud, then choose it again."
                            } else {
                                "iCloud Drive is not on this computer. Install iCloud for Windows from the Microsoft Store, sign in and turn on iCloud Drive, then choose it again."
                            }
                            .into());
                            Task::none()
                        }
                    };
                }
                return self.set_storage(&id, None);
            }
            Message::BrowseFolder => {
                let start = self.state.as_ref().and_then(|s| s.folder_path.clone());
                return Task::perform(pick_directory("Shared directory", start), Message::FolderChosen);
            }
            Message::FolderChosen(Some(path)) => return self.set_storage("folder", Some(path)),
            Message::FolderChosen(None) | Message::GameChosen(None) => {}
            Message::StorageSet(Ok(_)) => {
                self.storage_hint = true;
                return load();
            }
            Message::StorageSet(Err(e)) => self.storage_error = Some(e),
            Message::SignIn => {
                self.signing_in = true;
                self.account_error = None;
                return Task::perform(ipc::request("sign_in", Value::Null), Message::SignedIn);
            }
            Message::SignedIn(result) => {
                self.signing_in = false;
                self.account_error = result.err();
                return load();
            }
            Message::SignOut => return Task::perform(ipc::request("sign_out", Value::Null), Message::Reload),
            Message::Reload(_) => return load(),
            Message::RenameStart => {
                self.folder_edit = Some(self.state.as_ref().map(|s| s.location.clone()).unwrap_or_default());
                self.folder_error = None;
                return Task::batch([operation::focus(storage::FOLDER_NAME), operation::select_all(storage::FOLDER_NAME)]);
            }
            // The old page's limits: 100 characters here, 40 for the computer's name.
            Message::RenameInput(name) => self.folder_edit = Some(name.chars().take(100).collect()),
            Message::RenameSave => {
                if let Some(name) = self.folder_edit.clone() {
                    self.folder_saving = true;
                    return Task::perform(ipc::call::<String>("rename_location", json!({ "name": name })), Message::Renamed);
                }
            }
            Message::Renamed(result) => {
                self.folder_saving = false;
                match result {
                    Ok(location) => {
                        if let Some(state) = &mut self.state {
                            state.location = location;
                        }
                        self.folder_edit = None;
                        self.folder_error = None;
                    }
                    Err(e) => self.folder_error = Some(e),
                }
            }
            Message::RenameCancel => {
                self.folder_edit = None;
                self.folder_error = None;
            }
            Message::OpenLocation => {
                self.folder_error = None;
                return Task::perform(ipc::request("open_location", Value::Null), Message::LocationOpened);
            }
            Message::LocationOpened(result) => self.folder_error = result.err(),
            Message::BrowseGame => {
                let start = self.state.as_ref().and_then(|s| s.game_root.clone());
                return Task::perform(pick_directory("Game directory", start), Message::GameChosen);
            }
            Message::GameChosen(Some(path)) => {
                self.root_error = None;
                return Task::perform(ipc::request("set_game_root", json!({ "path": path })), Message::GameSet);
            }
            Message::GameSet(Ok(_)) => {
                // Other game directories, other addons: their icons too.
                self.icons_asked.clear();
                return load();
            }
            Message::GameSet(Err(e)) => self.root_error = Some(e),
            Message::MachineName(name) => self.edits.machine_name = name.chars().take(40).collect(),
            Message::Toggle(field) => {
                let e = &mut self.edits;
                let value = match field {
                    Field::Autostart => &mut e.autostart,
                    Field::AskDownload => &mut e.ask_download,
                    Field::AskUpload => &mut e.ask_upload,
                    Field::AutoUpdate => &mut e.auto_update,
                    Field::Notifications => &mut e.notifications,
                };
                *value = !*value;
            }
            // Turning a client's uploads or downloads off asks first (and only while the other way is on: one way
            // stays on); back on, it's done at once.
            Message::FlavourToggle(name, field @ (FlavourField::Upload | FlavourField::Download)) => {
                let Some(f) = self.edits.flavour(&name) else { return Task::none() };
                let (this, other) = if field == FlavourField::Upload { (f.upload, f.download) } else { (f.download, f.upload) };
                if !this {
                    return self.set_direction(&name, field, true);
                }
                if other {
                    self.direction_ask = Some((name, field));
                }
            }
            Message::FlavourToggle(name, field) => {
                if let Some(f) = self.edits.flavour_mut(&name) {
                    let value = match field {
                        FlavourField::Enabled => &mut f.enabled,
                        FlavourField::Settings => &mut f.settings,
                        FlavourField::Addons => &mut f.addons,
                        FlavourField::Upload => &mut f.upload,
                        FlavourField::Download => &mut f.download,
                    };
                    *value = !*value;
                }
            }
            Message::DirectionYes => {
                if let Some((name, field)) = self.direction_ask.take() {
                    return self.set_direction(&name, field, false);
                }
            }
            Message::DirectionNo => self.direction_ask = None,
            Message::AddonToggle(name, addon) => {
                if let Some(f) = self.edits.flavour_mut(&name) {
                    if !f.excluded.remove(&addon) {
                        f.excluded.insert(addon);
                    }
                }
            }
            Message::AddonFilter(name, text) => {
                if let Some(f) = self.edits.flavour_mut(&name) {
                    f.filter = text;
                }
            }
            Message::AddonList(name) => {
                if let Some(f) = self.edits.flavour_mut(&name) {
                    f.open = !f.open;
                }
            }
            Message::AddonsAll(name, on) => {
                // The addons shown: all, or those matching Search. Saved with Save, like ticking by hand.
                let shown: Vec<String> = self
                    .state
                    .as_ref()
                    .and_then(|s| s.flavours.iter().find(|f| f.name == name))
                    .map(|f| f.addons.clone())
                    .unwrap_or_default();
                if let Some(f) = self.edits.flavour_mut(&name) {
                    let filter = f.filter.to_lowercase();
                    for addon in shown.into_iter().filter(|a| a.to_lowercase().contains(&filter)) {
                        if on {
                            f.excluded.remove(&addon);
                        } else {
                            f.excluded.insert(addon);
                        }
                    }
                }
            }
            Message::Save => {
                let settings = serde_json::to_value(self.edits.choice()).unwrap_or(Value::Null);
                return Task::perform(ipc::request("save_settings", json!({ "settings": settings })), Message::Saved);
            }
            Message::Saved(Ok(_)) => {
                self.saved = true;
                self.saved_count += 1;
                let count = self.saved_count;
                // The cards follow what was saved: a client just turned on shows, one turned off goes.
                let refresh = Task::perform(ipc::call::<WindowState>("get_state", Value::Null), Message::Refreshed);
                return Task::batch([refresh, Task::perform(sleep(Duration::from_secs(2)), move |_| Message::HideSaved(count))]);
            }
            Message::Saved(Err(_)) => {}
            Message::HideSaved(count) => {
                if count == self.saved_count {
                    self.saved = false;
                }
            }
            Message::SyncNow => return send("sync_now", Value::Null),
            Message::Approve(name) => {
                self.clicked.insert((name.clone(), Click::Approve));
                // The question this card shows: an OK for it doesn't carry over to a later one.
                let question = self.status_of(&name).and_then(|s| s.question);
                return send("approve", json!({ "flavour": name, "question": question }));
            }
            Message::KeepRemote(name) => {
                self.clicked.insert((name.clone(), Click::KeepRemote));
                return send("keep_remote", flavour_arg(&name));
            }
            Message::Cancel(name) => {
                self.clicked.insert((name.clone(), Click::Cancel));
                return send("cancel", flavour_arg(&name));
            }
            Message::MakeBackup(name) => {
                self.clicked.insert((name.clone(), Click::Backup));
                return send("make_backup", flavour_arg(&name));
            }
            Message::SkipBackup(name) => {
                self.clicked.insert((name.clone(), Click::Skip));
                return send("skip_backup_suggestion", flavour_arg(&name));
            }
            Message::BackupLater => self.backup_later = true,
            Message::Select(name) => {
                // Picked again: nothing is picked, and the header shows nothing.
                self.selected = (self.selected.as_ref() != Some(&name)).then_some(name);
                return send("select_client", json!({ "flavour": self.selected }));
            }
            Message::Ask(name, what) => {
                let has_backup = self.status_of(&name).is_some_and(|s| s.backup_time.is_some());
                if what == Confirm::Make && !has_backup {
                    return send("make_backup", flavour_arg(&name));
                }
                self.confirming = Some((name, what));
            }
            Message::ConfirmYes => {
                if let Some((name, what)) = self.confirming.take() {
                    return send(if what == Confirm::Make { "make_backup" } else { "load_backup" }, flavour_arg(&name));
                }
            }
            Message::ConfirmNo => self.confirming = None,
            Message::AskRemove(name, all) => self.removing = Some(Removing { label: self.label(&name), flavour: name, all }),
            Message::RemoveYes => {
                if let Some(r) = self.removing.take() {
                    return send(if r.all { "remove_uploads" } else { "remove_backup" }, flavour_arg(&r.flavour));
                }
            }
            Message::RemoveNo => self.removing = None,
            Message::OpenHistory(name) => {
                self.history = Some(History { label: self.label(&name), flavour: name.clone(), loaded: None, ask: None, keep_error: None });
                return Task::perform(ipc::call::<sync::History>("history", flavour_arg(&name)), move |r| {
                    Message::HistoryLoaded(name.clone(), r)
                });
            }
            Message::HistoryLoaded(name, loaded) => {
                if let Some(history) = self.history.as_mut().filter(|h| h.flavour == name) {
                    history.loaded = Some(loaded);
                }
            }
            Message::HistoryKeep(days) => {
                // Turning History off asks first; a length is saved at once.
                if days != sync::KEEP_OFF {
                    return self.keep_history(days);
                }
                if let Some(history) = &mut self.history
                    && let Some(Ok(loaded)) = &history.loaded
                    && loaded.keep_days != days
                {
                    history.ask = Some(HistoryAsk::Off);
                }
            }
            Message::HistoryKept(name, previous, Err(e)) => {
                if let Some(history) = self.history.as_mut().filter(|h| h.flavour == name) {
                    if let Some(Ok(loaded)) = &mut history.loaded {
                        loaded.keep_days = previous;
                    }
                    history.keep_error = Some(e);
                }
            }
            Message::HistoryKept(_, _, Ok(())) => {}
            Message::HistoryPick(i) => {
                if let Some(history) = &mut self.history {
                    history.ask = Some(HistoryAsk::Load(i));
                }
            }
            Message::HistoryClear => {
                if let Some(history) = &mut self.history {
                    history.ask = Some(HistoryAsk::Clear);
                }
            }
            Message::HistoryNo => {
                if let Some(history) = &mut self.history {
                    history.ask = None;
                }
            }
            Message::HistoryYes => match self.history.as_ref().and_then(|h| h.ask) {
                Some(HistoryAsk::Off) => {
                    if let Some(history) = &mut self.history {
                        history.ask = None;
                    }
                    return self.keep_history(sync::KEEP_OFF);
                }
                Some(HistoryAsk::Clear) => {
                    if let Some(history) = self.history.take() {
                        return send("clear_history", flavour_arg(&history.flavour));
                    }
                }
                Some(HistoryAsk::Load(i)) => {
                    if let Some(history) = self.history.take() {
                        let version = history.loaded.and_then(|h| h.ok()).and_then(|h| h.versions.get(i).cloned());
                        if let Some(version) = version {
                            return send("restore_version", json!({ "flavour": history.flavour, "id": version.id }));
                        }
                    }
                }
                None => {}
            },
            Message::HistoryClose => self.history = None,
            Message::Frame(at) => {
                let Some(bench) = &mut self.bench else { return Task::none() };
                bench.frames += 1;
                if bench.frames == 120 {
                    bench.start = Some(at);
                }
                if bench.frames == 420 {
                    let start = bench.start.unwrap_or(at);
                    let ms = at.duration_since(start).as_secs_f64() * 1000.0 / 300.0;
                    let _ = std::fs::write(&bench.out, format!("{ms:.2} ms per frame ({:.0} fps)\n", 1000.0 / ms));
                    return iced::exit();
                }
                let y = if bench.frames % 2 == 1 { 40.0 } else { -40.0 };
                return operation::scroll_by(MAIN, scrollable::AbsoluteOffset { x: 0.0, y });
            }
            Message::Scrolled(viewport) => {
                self.scroll = widgets::Scroll {
                    offset: viewport.absolute_offset().y,
                    content: viewport.content_bounds().height,
                    view: viewport.bounds().height,
                };
            }
            Message::ScrollTo(y) => return operation::scroll_to(MAIN, scrollable::AbsoluteOffset { x: None, y: Some(y.max(0.0)) }),
            Message::ScrollStep(dy) => return operation::scroll_by(MAIN, scrollable::AbsoluteOffset { x: 0.0, y: dy }),
            Message::Script(step) => return replay::run(self, step),
            Message::Shot(name, next, shot) => return replay::save(self, &name, next, shot),
        }
        Task::none()
    }

    /// Turns a client's uploads or downloads on or off at once rather than with Save (a waiting upload or download
    /// goes with its direction): the box, the card's badge, and the app's settings.
    fn set_direction(&mut self, name: &str, field: FlavourField, on: bool) -> Task<Message> {
        let Some(f) = self.edits.flavour_mut(name) else { return Task::none() };
        if field == FlavourField::Upload {
            f.upload = on;
        } else {
            f.download = on;
        }
        let (upload, download) = (f.upload, f.download);
        if let Some(f) = self.state.as_mut().and_then(|s| s.flavours.iter_mut().find(|f| f.name == name)) {
            (f.options.upload, f.options.download) = (upload, download);
        }
        send("set_direction", json!({ "flavour": name, "upload": upload, "download": download }))
    }

    /// Saves how far back the open History goes (or that it's off): shown at once, put back if the app can't save it.
    fn keep_history(&mut self, days: u32) -> Task<Message> {
        if let Some(history) = &mut self.history
            && let Some(Ok(loaded)) = &mut history.loaded
            && loaded.keep_days != days
        {
            let previous = std::mem::replace(&mut loaded.keep_days, days);
            history.keep_error = None;
            let name = history.flavour.clone();
            let args = json!({ "flavour": name, "days": days });
            return Task::perform(ipc::request("set_history_keep", args), move |r| {
                Message::HistoryKept(name.clone(), previous, r.map(|_| ()))
            });
        }
        Task::none()
    }

    /// Test scripts: keep the current frame through resizes, to see how it fits another size.
    pub fn hold_frame(&mut self) {
        self.painting = true;
    }

    /// Test scripts: the title bar was just pressed (without the drag a real press starts), so the next press is a
    /// double click.
    pub fn title_pressed_now(&mut self) {
        self.title_pressed = Some(Instant::now());
    }

    pub fn status_of(&self, name: &str) -> Option<&hearthsync_config::window::FlavourStatus> {
        self.state.as_ref()?.flavours.iter().find(|f| f.name == name)?.status.as_ref()
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            Subscription::run(ipc::subscription_stream).map(Message::App),
            window::events().filter_map(|(id, event)| match event {
                window::Event::Opened { size, .. } => Some(Message::Opened(id, size)),
                window::Event::Resized(size) => Some(Message::Resized(size)),
                window::Event::Rescaled(scale) => Some(Message::Scale(scale)),
                _ => None,
            }),
            // Keep "3 min ago" current.
            iced::time::every(Duration::from_secs(30)).map(|_| Message::Tick),
            // Also when a text box has them: Escape there would otherwise only let go of the cursor.
            iced::event::listen_with(|event, _, _| match event {
                iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                    key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                    ..
                }) => Some(Message::Escape),
                // The Mac's Cmd+W and Cmd+Q close the window (the app stays in the menu bar); Cmd+H puts it away.
                #[cfg(target_os = "macos")]
                iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key: iced::keyboard::Key::Character(c), modifiers, .. })
                    if modifiers.command() =>
                {
                    match c.as_str() {
                        "w" | "q" => Some(Message::Close),
                        "h" => Some(Message::Hide),
                        _ => None,
                    }
                }
                _ => None,
            }),
        ];
        if self.bench.is_some() {
            subs.push(window::frames().map(Message::Frame));
        }
        // Following the mouse while an edge is dragged on the Mac, out of the window too.
        #[cfg(target_os = "macos")]
        if self.edge_drag.is_some() {
            subs.push(iced::event::listen_with(|event, _, _| match event {
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { .. }) => Some(Message::EdgeDragMoved),
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => Some(Message::EdgeDragEnded),
                _ => None,
            }));
        }
        Subscription::batch(subs)
    }

    fn view(&self) -> Element<'_, Message> {
        let titlebar = stack![
            mouse_area(container(theme::text("HearthSync", Look::new(13.0, theme::GOLD))).center_x(Length::Fill).center_y(frame::TITLE - 2.0))
                .on_press(Message::Drag),
            container(close_button()).align_right(Length::Fill).padding(Padding { top: 4.0, right: 6.0, ..Padding::ZERO }),
        ];
        let headband = mouse_area(
            container(status::header(self))
                .padding(Padding { top: 4.0, right: 14.0, bottom: 6.0, left: 84.0 })
                .center_y(frame::HEADBAND)
                .width(Length::Fill),
        )
        .on_press(Message::Drag);
        let body: Element<'_, Message> = match (&self.state, &self.load_error) {
            (Some(_), _) => column![
                status::section(self),
                storage::section(self),
                storage::game_section(self),
                clients::section(self),
                settings::section(self),
            ]
            .into(),
            (None, Some(e)) => theme::text(e, Look::new(14.0, theme::ERROR)),
            (None, None) => space().into(),
        };
        let page = scrollable(container(body).padding(Padding { top: 10.0, right: 5.0, bottom: 14.0, left: 14.0 }))
            .direction(scrollable::Direction::Vertical(scrollable::Scrollbar::hidden()))
            .on_scroll(Message::Scrolled)
            .id(MAIN)
            .width(Length::Fill)
            .height(Length::Fill);
        // The old window's scrollbar: chevron buttons at its ends, the track between (only when the page overflows).
        let bar: Element<'_, Message> = if self.scroll.overflows() {
            column![
                theme::scroll_arrow(true, Message::ScrollStep(-40.0)),
                widgets::ScrollTrack::new(self.scroll, Message::ScrollTo),
                theme::scroll_arrow(false, Message::ScrollStep(40.0)),
            ]
            .into()
        } else {
            space().width(14).into()
        };
        let main = iced::widget::row![page, bar];
        let content = column![
            container(titlebar).height(frame::TITLE),
            container(headband).height(frame::HEADBAND),
            container(main).padding(Padding { right: 5.0, ..Padding::ZERO }).height(Length::Fill),
            settings::footer(self),
        ];
        // Painted for the window's size; while a resize waits for its new frame, the pieces keep to their edges.
        let base: Element<'_, Message> = match &self.frame {
            Some(frame) => widgets::Decor::new(frame.base.clone(), frame.size).on_size(Message::Resized).into(),
            None => container(space()).width(Length::Fill).height(Length::Fill).style(|_| container::Style {
                background: Some(iced::Background::Color(theme::BODY)),
                ..Default::default()
            })
            .into(),
        };
        // The portrait's corner comes first; under the mouse, its gold-ringed version.
        let corner = |frame: &frame::Frame| match (&frame.corner_hover, self.portrait_hover) {
            (Some(hover), true) => Some(hover.clone()),
            _ => frame.top.first().cloned(),
        };
        let top: Element<'_, Message> = match &self.frame {
            Some(frame) => widgets::Decor::new(corner(frame).into_iter().chain(frame.top.iter().skip(1).cloned()).collect(), frame.size).into(),
            None => space().into(),
        };
        let mut layers = vec![base, content.into(), top, status::portrait(self), resize_edges(), Element::new(widgets::Repaint)];
        if let Some(modal) = modals::view(self) {
            layers.push(modal);
        }
        iced::widget::Stack::with_children(layers).into()
    }
}

/// Strips along the edges and corners to resize the window by: it has no system frame to grab.
fn resize_edges<'a>() -> Element<'a, Message> {
    use iced::mouse::Interaction;
    use iced::widget::row;
    use window::Direction;
    const EDGE: f32 = 5.0;
    let grip = |direction, width: Length, height: Length, cursor| -> Element<'a, Message> {
        mouse_area(space().width(width).height(height)).on_press(Message::Resize(direction)).interaction(cursor).into()
    };
    let (edge, fill) = (Length::Fixed(EDGE), Length::Fill);
    column![
        row![
            grip(Direction::NorthWest, edge, edge, Interaction::ResizingDiagonallyDown),
            grip(Direction::North, fill, edge, Interaction::ResizingVertically),
            grip(Direction::NorthEast, edge, edge, Interaction::ResizingDiagonallyUp),
        ],
        row![
            grip(Direction::West, edge, fill, Interaction::ResizingHorizontally),
            space().width(fill).height(fill),
            grip(Direction::East, edge, fill, Interaction::ResizingHorizontally),
        ],
        row![
            grip(Direction::SouthWest, edge, edge, Interaction::ResizingDiagonallyUp),
            grip(Direction::South, fill, edge, Interaction::ResizingVertically),
            grip(Direction::SouthEast, edge, edge, Interaction::ResizingDiagonallyDown),
        ],
    ]
    .into()
}

/// The red close box (the window draws its own title strip).
fn close_button<'a>() -> Element<'a, Message> {
    theme::tip(theme::close_box(Message::Close), "Close")
}

/// The system's directory picker, opening at the directory chosen now.
async fn pick_directory(title: &'static str, start: Option<PathBuf>) -> Option<PathBuf> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
    if let Some(start) = start.filter(|s| s.is_dir()) {
        dialog = dialog.set_directory(start);
    }
    dialog.pick_folder().await.map(|h| h.path().to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(addons: &[&str]) -> WindowState {
        let client = json!({
            "status": null, "name": "_classic_era_", "label": "Classic Era", "found": true, "enabled": true,
            "options": Options::default(), "addons": addons, "linked": [],
        });
        WindowState { flavours: vec![serde_json::from_value(client).unwrap()], ..Default::default() }
    }

    #[test]
    fn an_addon_installed_while_the_window_is_open_shows_up_in_the_list() {
        let mut shown = state(&["A", "B"]);
        assert!(take_refresh(&mut shown, state(&["A", "B"])).is_empty(), "nothing new, nothing asked for again");
        assert_eq!(take_refresh(&mut shown, state(&["A", "B", "C"])), ["_classic_era_"]);
        assert_eq!(shown.flavours[0].addons, ["A", "B", "C"]);
        assert_eq!(take_refresh(&mut shown, state(&["A", "C"])), ["_classic_era_"], "one uninstalled, too");
        assert_eq!(shown.flavours[0].addons, ["A", "C"]);
    }

    /// The History popup open on Classic Era: a week's History, with an earlier upload in it.
    fn history_open() -> App {
        let mut app = App::new().0;
        let loaded = serde_json::from_value(json!({
            "versions": [{ "id": "copy:upload.PC-1-aaaaaaaa", "kind": "earlier-upload", "computer": "PC", "time": 1,
                           "parts": ["settings"], "settings": true, "addons": 0 }],
            "keepDays": sync::KEEP_WEEK,
        }))
        .unwrap();
        app.history = Some(History { flavour: "_classic_era_".into(), label: "Classic Era".into(), loaded: Some(Ok(loaded)), ask: None, keep_error: None });
        app
    }

    /// What the History popup asks, and how far back it shows History going.
    fn shown(app: &App) -> (Option<HistoryAsk>, Option<u32>) {
        let history = app.history.as_ref().unwrap();
        (history.ask, history.loaded.as_ref().and_then(|l| l.as_ref().ok()).map(|h| h.keep_days))
    }

    #[test]
    fn turning_history_off_asks_first_and_a_length_is_taken_at_once() {
        let mut app = history_open();
        let _ = app.update(Message::HistoryKeep(sync::KEEP_OFF));
        assert_eq!(shown(&app), (Some(HistoryAsk::Off), Some(sync::KEEP_WEEK)), "nothing changes before the answer");
        let _ = app.update(Message::HistoryNo);
        assert_eq!(shown(&app), (None, Some(sync::KEEP_WEEK)));
        let _ = app.update(Message::HistoryKeep(sync::KEEP_OFF));
        let _ = app.update(Message::HistoryYes);
        assert_eq!(shown(&app), (None, Some(sync::KEEP_OFF)));
        let _ = app.update(Message::HistoryKeep(sync::KEEP_MONTH));
        assert_eq!(shown(&app), (None, Some(sync::KEEP_MONTH)));
    }

    #[test]
    fn clearing_history_asks_first_then_closes_the_popup() {
        let mut app = history_open();
        let _ = app.update(Message::HistoryClear);
        assert_eq!(shown(&app), (Some(HistoryAsk::Clear), Some(sync::KEEP_WEEK)));
        let _ = app.update(Message::HistoryNo);
        assert_eq!(shown(&app).0, None);
        let _ = app.update(Message::HistoryClear);
        let _ = app.update(Message::HistoryYes);
        assert!(app.history.is_none(), "the client's card shows the clearing from here");
    }

    #[test]
    fn history_turned_off_but_not_saved_goes_back_to_what_it_was() {
        let mut app = history_open();
        let _ = app.update(Message::HistoryKeep(sync::KEEP_OFF));
        let _ = app.update(Message::HistoryYes);
        let _ = app.update(Message::HistoryKept("_classic_era_".into(), sync::KEEP_WEEK, Err("Offline".into())));
        assert_eq!(shown(&app), (None, Some(sync::KEEP_WEEK)));
        assert_eq!(app.history.as_ref().unwrap().keep_error.as_deref(), Some("Offline"));
    }
}
