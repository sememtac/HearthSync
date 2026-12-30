//! A test script, so the window can be put through its states and photographed: in replay mode
//! (`HEARTHSYNC_WINDOW_TEST=<dir>`, without the app), or with the app (`HEARTHSYNC_WINDOW_SCRIPT=<dir>`). The
//! script is `<dir>/script.txt`, one step per line, `#` comments:
//!
//! - `wait <ms>`; `shot <name>` saves the window as `<dir>/<name>.png`; `close`.
//! - `state <file>` shows `<dir>/<file>.json` as the app's state.
//! - What the user does: `fold <section>`, `pick <tile>`, `history <flavour>`, `pick-version <n>`,
//!   `history-keep <days>` (0 turns it off), `clear-history`,
//!   `confirm <flavour> make|load`, `remove <flavour> all|backup`, `addons <flavour>`, `filter <flavour> <text>`,
//!   `rename`, `scroll <y>`, `hover-portrait`, `save`, `escape`, `sync`, `backup <flavour>`, `confirm-yes`,
//!   `approve <flavour>`, `upload <flavour>` / `download <flavour>` (its Upload / Download tick), `direction-yes`,
//!   `select <flavour>` (click its card), `cancel <flavour>` (its Cancel), `title-press` (the title bar pressed), `title-double` (its second press of a double click),
//!   `hold-frame` (no new frames: resizing shows how the last one fits).
//! - `wait-status <text>` waits (up to a minute) for the header's status line to contain the text.

use crate::{App, Confirm, MAIN, Message, SECTIONS, ipc, sleep};
use hearthsync_config::window::WindowState;
use iced::widget::{operation, scrollable};
use iced::{Task, window};
use std::path::PathBuf;
use std::time::Duration;

pub struct Script {
    dir: PathBuf,
    steps: Vec<String>,
}

impl Script {
    pub fn load() -> Option<Script> {
        let dir = ipc::replay_dir().or_else(|| std::env::var_os("HEARTHSYNC_WINDOW_SCRIPT").map(PathBuf::from))?;
        let text = std::fs::read_to_string(dir.join("script.txt")).ok()?;
        let steps = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect();
        Some(Script { dir, steps })
    }
}

pub fn run(app: &mut App, step: usize) -> Task<Message> {
    let Some(script) = &app.script else { return Task::none() };
    let Some(line) = script.steps.get(step).cloned() else { return Task::none() };
    if app.waited == 0 {
        eprintln!("script step {step}: {line}");
    }
    let dir = script.dir.clone();
    let next = Task::done(Message::Script(step + 1));
    let (verb, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
    let rest = rest.trim().to_string();
    let words: Vec<String> = rest.split_whitespace().map(String::from).collect();
    let word = |i: usize| words.get(i).cloned().unwrap_or_default();
    let then = |app: &mut App, message: Message| app.update(message).chain(Task::done(Message::Script(step + 1)));
    match verb {
        "wait" => {
            let ms = rest.parse().unwrap_or(300);
            Task::perform(sleep(Duration::from_millis(ms)), move |_| Message::Script(step + 1))
        }
        // Waits for the painted frame first (a debug build paints slowly).
        "shot" if app.frame.is_none() => Task::perform(sleep(Duration::from_millis(200)), move |_| Message::Script(step)),
        "shot" => match app.window {
            Some(id) => window::screenshot(id).map(move |shot| Message::Shot(rest.clone(), step + 1, shot)),
            None => next,
        },
        "close" => iced::exit(),
        "state" => {
            let state = std::fs::read_to_string(dir.join(format!("{rest}.json")))
                .map_err(|e| e.to_string())
                .and_then(|text| serde_json::from_str::<WindowState>(&text).map_err(|e| e.to_string()));
            then(app, Message::Loaded(state))
        }
        "fold" => match SECTIONS.iter().find(|s| **s == rest) {
            Some(section) => then(app, Message::Fold(section)),
            None => next,
        },
        "pick" => then(app, Message::Pick(rest)),
        "history" => then(app, Message::OpenHistory(rest)),
        "pick-version" => then(app, Message::HistoryPick(rest.parse().unwrap_or(0))),
        "history-keep" => then(app, Message::HistoryKeep(rest.parse().unwrap_or(u32::MAX))),
        "clear-history" => then(app, Message::HistoryClear),
        "confirm" => then(app, Message::Ask(word(0), if word(1) == "load" { Confirm::Load } else { Confirm::Make })),
        "remove" => then(app, Message::AskRemove(word(0), word(1) != "backup")),
        "addons" => then(app, Message::AddonList(rest)),
        "filter" => then(app, Message::AddonFilter(word(0), words.get(1..).map(|w| w.join(" ")).unwrap_or_default())),
        "rename" => then(app, Message::RenameStart),
        "hover-portrait" => then(app, Message::PortraitHover(true)),
        "title-press" => then(app, Message::Drag),
        "title-double" => {
            app.title_pressed_now();
            then(app, Message::Drag)
        }
        "save" => then(app, Message::Save),
        "escape" => then(app, Message::Escape),
        "hold-frame" => {
            app.hold_frame();
            next
        }
        "sync" => then(app, Message::SyncNow),
        "backup" => then(app, Message::Ask(rest, Confirm::Make)),
        "select" => then(app, Message::Select(rest)),
        "cancel" => then(app, Message::Cancel(rest)),
        "confirm-yes" => then(app, Message::ConfirmYes),
        "approve" => then(app, Message::Approve(rest)),
        "upload" => then(app, Message::FlavourToggle(rest, crate::FlavourField::Upload)),
        "download" => then(app, Message::FlavourToggle(rest, crate::FlavourField::Download)),
        "direction-yes" => then(app, Message::DirectionYes),
        "wait-status" => {
            if app.status.contains(&rest) || app.waited > 120 {
                app.waited = 0;
                next
            } else {
                app.waited += 1;
                Task::perform(sleep(Duration::from_millis(500)), move |_| Message::Script(step))
            }
        }
        "scroll" => operation::scroll_to(MAIN, scrollable::AbsoluteOffset { x: None, y: Some(rest.parse().unwrap_or(0.0)) }).chain(next),
        _ => {
            eprintln!("hearthsync-window: unknown script step {line:?}");
            next
        }
    }
}

/// Saves a screenshot the script asked for, then goes on.
pub fn save(app: &mut App, name: &str, next: usize, shot: window::Screenshot) -> Task<Message> {
    eprintln!("script: screenshot {name} came ({}x{})", shot.size.width, shot.size.height);
    if let Some(script) = &app.script {
        let path = script.dir.join(format!("{name}.png"));
        if let Err(e) = image::save_buffer(&path, &shot.rgba, shot.size.width, shot.size.height, image::ExtendedColorType::Rgba8) {
            eprintln!("hearthsync-window: couldn't save {}: {e}", path.display());
        }
    }
    Task::done(Message::Script(next))
}
