//! The header's status line, the portrait, and the Status section: a card per synced client.

use crate::theme::{self, GOLD, Look, MUTED, Size, WHITE, rows, text, tip, wow_button};
use crate::{App, Click, Confirm, Message, frame, when};
use hearthsync_config::window::{FlavourStatus, FlavourView, changes_summary, size_text, status_line};
use hearthsync_core::sync::Step;
use iced::widget::{Column, column, container, image, mouse_area, row, space};
use iced::{Alignment, Element, Length, Padding};

/// The header's line: why nothing syncs, when that's so; else the status of the client picked in Status (or of the only
/// one synced); else nothing. "Forever: Up to date · playing on Mac" shows where the game is played on its own row.
pub fn header(app: &App) -> Element<'_, Message> {
    let line = banner(app);
    let (what, playing) = line.split_once(" · ").unwrap_or((line.as_str(), ""));
    let mut lines = column![text(what, Look::new(13.0, WHITE))];
    if !playing.is_empty() {
        let mut chars = playing.chars();
        let playing: String = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
        lines = lines.push(container(text(playing, Look::new(12.0, MUTED))).padding(Padding { top: 1.0, ..Padding::ZERO }));
    }
    lines.into()
}

fn banner(app: &App) -> String {
    // Before the state arrives: the app's own line ("Starting…").
    let Some(state) = &app.state else { return app.status.clone() };
    if let Some(blocked) = &state.blocked {
        return blocked.clone();
    }
    let synced: Vec<&FlavourView> = state.flavours.iter().filter(|f| f.enabled).collect();
    let shown = match &app.selected {
        Some(name) => synced.iter().find(|f| &f.name == name).copied(),
        None if synced.len() == 1 => synced.first().copied(),
        None => None,
    };
    shown.and_then(|f| Some(status_line(&f.label, f.status.as_ref()?))).unwrap_or_default()
}

/// The portrait opens the product page; under the mouse the frame shows its gold-ringed corner (`App::view`).
pub fn portrait(_app: &App) -> Element<'_, Message> {
    let (cx, cy, r) = frame::PORTRAIT;
    let area = mouse_area(space().width(2.0 * r).height(2.0 * r))
        .on_press(Message::OpenPage("site"))
        .on_enter(Message::PortraitHover(true))
        .on_exit(Message::PortraitHover(false))
        .interaction(iced::mouse::Interaction::Pointer);
    container(tip(area, "HearthSync website")).padding(Padding { top: cy - r, left: cx - r, ..Padding::ZERO }).into()
}

/// A client running a check, upload, download or job, or with a job waiting its turn: nothing more is started on it
/// meanwhile.
pub fn busy(s: &FlavourStatus) -> bool {
    s.progress.is_some() || s.queued.is_some()
}

/// The clients being synced, with what the worker last saw.
fn cards(app: &App) -> Vec<(&FlavourView, &FlavourStatus)> {
    let Some(state) = &app.state else { return Vec::new() };
    state.flavours.iter().filter(|f| f.enabled).filter_map(|f| Some((f, f.status.as_ref()?))).collect()
}

pub fn section(app: &App) -> Element<'_, Message> {
    let cards = cards(app);
    if cards.is_empty() {
        return space().into();
    }
    let list = Column::with_children(cards.into_iter().map(|(f, s)| card(app, f, s))).spacing(8);
    column![theme::section("Status", app.folded.contains("status"), Message::Fold("status"), list), space().height(14)].into()
}

/// The client's icon from its own program, beside its name.
pub fn client_icon<'a>(app: &App, name: &str) -> Option<Element<'a, Message>> {
    app.client_icons.get(name).map(|h| image(h.clone()).width(22).height(22).into())
}

fn card<'a>(app: &'a App, f: &'a FlavourView, s: &'a FlavourStatus) -> Element<'a, Message> {
    let name = f.name.as_str();
    let mut head = row![].align_y(Alignment::Center);
    if let Some(icon) = client_icon(app, name) {
        head = head.push(icon).push(space().width(7));
    }
    head = head.push(text(&f.label, Look::new(15.0, GOLD))).push(space().width(Length::Fill));
    // Where the game is being played, if anywhere (who uploaded last is the line below).
    if s.playing_here || s.playing_on.is_some() {
        let playing = if s.playing_here { "Playing here".to_string() } else { format!("Playing on {}", s.playing_on.as_deref().unwrap_or("")) };
        head = head.push(theme::badge(&playing, MUTED));
    }
    let one_way = if !f.options.upload {
        Some(("Download only", "This computer doesn't upload this client's changes"))
    } else if !f.options.download {
        Some(("Upload only", "This computer doesn't download this client's changes"))
    } else {
        None
    };
    if let Some((badge, tip_text)) = one_way {
        head = head.push(space().width(6)).push(theme::tip(theme::badge(badge, MUTED), tip_text));
    }

    let last_upload = match (&s.source, s.source_time) {
        (Some(source), time) => vec![
            format!("Last upload: {}", if s.source_is_me { "this computer" } else { source }),
            with_size(time.map(|t| when::ago(t, app.now)), s.latest_size),
        ],
        (None, _) => vec!["Nothing uploaded".to_string()],
    };

    let busy = busy(s);
    let has_backup = s.backup_time.is_some();
    let mut detail = row![].align_y(Alignment::Center).spacing(8);
    detail = detail.push(if s.progress.is_some() {
        Element::from(space().width(Length::Fill))
    } else {
        let line = s.queued.as_deref().unwrap_or(&s.text);
        let color = if line.starts_with("Couldn't") { theme::ERROR } else { MUTED };
        container(text(line, Look::new(14.0, color))).padding(Padding { top: 2.0, ..Padding::ZERO }).width(Length::Fill).into()
    });
    if !busy {
        detail = detail.push(tip(
            wow_button("History", Size::Small, false, Some(Message::OpenHistory(name.to_string()))),
            "Earlier versions of this client you can go back to",
        ));
    }
    if (s.source.is_some() || has_backup) && !busy {
        detail = detail.push(tip(
            wow_button("Remove", Size::Small, true, Some(Message::AskRemove(name.to_string(), true))),
            "Delete what's uploaded for this client; its backup stays",
        ));
    }
    // A job waiting its turn can be called off too.
    if s.queued.is_some() && s.progress.is_none() {
        detail = detail.push(stop(app, name, s));
    }

    let mut body = column![head, space().height(2), rows(&last_upload, Look::new(14.0, WHITE)), detail];
    if let Some(p) = &s.progress {
        body = body.push(space().height(5)).push(row![container(progress(p)).width(Length::Fill), stop(app, name, s)].spacing(8).align_y(Alignment::Start));
    }
    // Not while it runs: the question was answered (by the button here or the notification).
    if let Some(question) = approval(app, name, s).filter(|_| !busy) {
        body = body.push(space().height(8)).push(question);
    }
    if s.suggest_backup && !busy {
        let backup = (!app.clicked.contains(&(name.to_string(), Click::Backup))).then(|| Message::MakeBackup(name.to_string()));
        let skip = (!app.clicked.contains(&(name.to_string(), Click::Skip))).then(|| Message::SkipBackup(name.to_string()));
        let suggestion = format!("We recommend backing up this computer's files first{}.", up_to(s.files_size, " (up to {})"));
        let content = row![
            container(text(suggestion, Look::new(14.0, WHITE))).width(Length::Fill),
            wow_button("Back up", Size::Regular, false, backup),
            wow_button("Skip", Size::Regular, false, skip),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        body = body.push(space().height(8)).push(theme::question_box(content, false, Padding { top: 6.0, right: 8.0, bottom: 6.0, left: 10.0 }));
    }
    body = body.push(backup_part(app, f, s));
    // Clicking the card (not one of its buttons) picks it for the header.
    let picked = app.selected.as_deref() == Some(name);
    mouse_area(theme::card(body, picked)).on_press(Message::Select(name.to_string())).interaction(iced::mouse::Interaction::Pointer).into()
}

/// Cancel for what a client is doing or waits to do; "Cancelling…" once pressed.
fn stop<'a>(app: &App, name: &str, s: &FlavourStatus) -> Element<'a, Message> {
    if s.cancelling {
        return container(text("Cancelling…", Look::new(13.0, MUTED))).padding(Padding { top: 4.0, ..Padding::ZERO }).into();
    }
    let pressed = app.clicked.contains(&(name.to_string(), Click::Cancel));
    tip(wow_button("Cancel", Size::Small, true, (!pressed).then(|| Message::Cancel(name.to_string()))), "Stop this, as far as it got")
}

/// `form` with the size in it ("{}" marks where), or nothing when the size isn't known.
fn up_to(bytes: Option<u64>, form: &str) -> String {
    bytes.map(|b| form.replace("{}", &size_text(b))).unwrap_or_default()
}

/// A check, upload or download in progress: the bar, then the addon and the size on rows under it.
fn progress<'a>(p: &hearthsync_core::sync::Progress) -> Element<'a, Message> {
    let within = if p.total > 0 { p.bytes as f32 / p.total as f32 } else { 0.0 };
    let value = (p.piece.saturating_sub(1) as f32 + within) / p.pieces.max(1) as f32;
    let verb = match p.step {
        Step::Checking => "Checking files",
        Step::Uploading => "Uploading",
        Step::Downloading => "Downloading",
    };
    let mb = |n: u64| {
        let v = n as f64 / 1e6;
        if n >= 10_000_000 { format!("{v:.0}") } else { format!("{v:.1}") }
    };
    let detail = vec![
        if p.step == Step::Checking { String::new() } else { p.name.clone() },
        if p.total > 0 { format!("{} of {} MB", mb(p.bytes), mb(p.total)) } else { String::new() },
    ];
    let mut part = column![theme::progress_bar(value, format!("{verb} {} of {}", p.piece, p.pieces))];
    if detail.iter().any(|d| !d.is_empty()) {
        part = part.push(space().height(3)).push(rows(&detail, Look::new(12.0, MUTED)));
    }
    part.into()
}

/// "2 min ago · 175 MB": when, and what it takes up in the storage, where known.
fn with_size(when: Option<String>, size: Option<u64>) -> String {
    [when, size.map(size_text)].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// The question a card puts when the worker holds an upload or download for the user's OK.
fn approval<'a>(app: &App, name: &str, s: &FlavourStatus) -> Option<Element<'a, Message>> {
    let pressed = app.clicked.contains(&(name.to_string(), Click::Approve)) || app.clicked.contains(&(name.to_string(), Click::KeepRemote));
    let approve = (!pressed).then(|| Message::Approve(name.to_string()));
    let (lines, buttons): (Vec<String>, Vec<Element<'a, Message>>) = if let Some((files, previous)) = s.pending_smaller {
        // The settings guard: a reset UI or a fresh install shouldn't replace the settings everywhere unasked.
        (
            vec![
                format!("This computer's settings are much smaller than the last upload ({files} files, was {previous})."),
                "Upload them to every computer, or download the latest instead?".into(),
            ],
            vec![
                wow_button("Upload anyway", Size::Regular, false, approve),
                wow_button("Download instead", Size::Regular, false, (!pressed).then(|| Message::KeepRemote(name.to_string()))),
            ],
        )
    } else if s.pending_upload || s.pending_download.is_some() {
        let what = match &s.pending_download {
            Some(from) if !s.pending_upload => format!("{from} has newer settings"),
            _ => "Ready to upload".into(),
        };
        // An upload sends at most its files' unpacked size; a download takes its pieces as stored.
        let size = up_to(s.pending_size, if s.pending_upload { ", up to {}" } else { ", {}" });
        let changes = if s.pending_changes.is_empty() { String::new() } else { format!("Changes: {}{size}", changes_summary(&s.pending_changes)) };
        (vec![what, changes], vec![wow_button(if s.pending_upload { "Upload" } else { "Download" }, Size::Regular, false, approve)])
    } else {
        return None;
    };
    let mut content = row![container(rows(&lines, Look::new(14.0, WHITE))).width(Length::Fill)].spacing(10).align_y(Alignment::Center);
    for b in buttons {
        content = content.push(b);
    }
    Some(theme::question_box(content, false, Padding { top: 6.0, right: 8.0, bottom: 6.0, left: 10.0 }))
}

/// The backup line at the bottom of a card, or its inline confirmation.
fn backup_part<'a>(app: &'a App, f: &'a FlavourView, s: &'a FlavourStatus) -> Element<'a, Message> {
    let name = f.name.as_str();
    let busy = busy(s);
    let has = s.backup_time.is_some();
    let machine = s.backup_machine.as_deref().unwrap_or("");
    let playing = s.playing_here || s.playing_on.is_some();
    let load_blocked = busy || !has || playing;
    let open = app.confirming.as_ref().filter(|(n, _)| n == name).map(|(_, what)| *what);
    let valid = match open {
        Some(Confirm::Make) => has,
        Some(Confirm::Load) => !load_blocked,
        None => false,
    };
    if let (Some(what), true) = (open, valid) {
        let time = s.backup_time.unwrap_or_default();
        let text_lines = match what {
            Confirm::Make => {
                // "PC 3 min ago", or "PC on 12/23/2026" once it's a date.
                let old = app.now.saturating_sub(time) >= 86400;
                vec![format!(
                    "A backup already exists, made on {machine} {}{}. Replace it with this computer's files{}?",
                    if old { "on " } else { "" },
                    when::ago(time, app.now),
                    up_to(s.files_size, " (up to {})")
                )]
            }
            Confirm::Load => vec![
                format!("Load backup made on {machine} from {}", when::long_date(time)),
                format!("It will overwrite this computer's {} settings and addons.", f.label),
                "Your other computers will synchronize to this change.".into(),
            ],
        };
        let yes = if what == Confirm::Make { "Replace" } else { "Load backup" };
        let content = column![
            rows(&text_lines, Look::new(14.0, WHITE)),
            row![
                space().width(Length::Fill),
                wow_button(yes, Size::Small, false, Some(Message::ConfirmYes)),
                wow_button("Cancel", Size::Small, false, Some(Message::ConfirmNo)),
            ]
            .spacing(6),
        ]
        .spacing(6);
        return column![space().height(8), theme::question_box(content, what == Confirm::Load, Padding { top: 7.0, right: 10.0, bottom: 7.0, left: 10.0 })].into();
    }

    let made = if has {
        vec![format!("Backup: {machine}"), with_size(s.backup_time.map(|t| when::ago(t, app.now)), s.backup_size)]
    } else {
        vec!["No backup found".into()]
    };
    let load_hint = if !has {
        "No backup found".to_string()
    } else if s.playing_here {
        "Quit WoW on this computer first".into()
    } else if let Some(other) = &s.playing_on {
        format!("{other} is playing")
    } else {
        String::new()
    };
    let mut line = row![container(rows(&made, Look::new(12.0, MUTED))).width(Length::Fill)].spacing(6).align_y(Alignment::Center);
    let back_up = wow_button("Back up", Size::Small, false, (!busy).then(|| Message::Ask(name.to_string(), Confirm::Make)));
    line = line.push(tip(back_up, up_to(s.files_size, "Back up this computer's files: up to {}")));
    line = line.push(tip(wow_button("Load backup", Size::Small, false, (!load_blocked).then(|| Message::Ask(name.to_string(), Confirm::Load))), load_hint));
    if has {
        line = line.push(tip(
            wow_button("Remove backup", Size::Small, true, (!busy).then(|| Message::AskRemove(name.to_string(), false))),
            "Delete this client's backup",
        ));
    }
    let divider = container(space().height(1)).width(Length::Fill).style(|_| container::Style {
        background: Some(iced::Background::Color(theme::rgb(0x2e2218))),
        ..Default::default()
    });
    column![space().height(8), divider, space().height(7), line].into()
}
