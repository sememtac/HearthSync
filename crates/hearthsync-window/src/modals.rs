//! Popups over the darkened window: the backup recommendation, History, and the questions before Remove and
//! before a client's uploads or downloads are turned off.

use crate::theme::{self, BRONZE_DARK, Look, MUTED, Size, WHITE, rows, text, wow_button, wow_button_width};
use crate::{App, HistoryAsk, Message, when};
use hearthsync_config::window::size_text;
use hearthsync_core::sync::{KEEP_MONTH, KEEP_OFF, KEEP_WEEK, VersionKind};
use iced::widget::{Column, center, column, container, opaque, row, scrollable, space};
use iced::{Alignment, Background, Element, Length, Padding};

pub fn view(app: &App) -> Option<Element<'_, Message>> {
    let content = if let Some(removing) = &app.removing {
        remove(app, removing)
    } else if let Some(history) = &app.history {
        history_box(app, history)
    } else if let Some((flavour, field)) = &app.direction_ask {
        direction(app, flavour, *field)
    } else {
        backup(app)?
    };
    let shade = container(center(content).padding(20)).width(Length::Fill).height(Length::Fill).style(|_| container::Style {
        background: Some(Background::Color(theme::rgba(0x000000, 0.7))),
        ..Default::default()
    });
    Some(opaque(shade))
}

/// A row in a popup's list, ruled off from the one above.
fn list_row<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    let rule = container(space().height(1)).width(Length::Fill).style(|_| container::Style {
        background: Some(Background::Color(BRONZE_DARK)),
        ..Default::default()
    });
    column![rule, container(content).padding(Padding { top: 6.0, bottom: 6.0, ..Padding::ZERO })].into()
}

fn actions<'a>(buttons: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    let mut line = row![space().width(Length::Fill)].spacing(8);
    for b in buttons {
        line = line.push(b);
    }
    container(line).padding(Padding { top: 12.0, ..Padding::ZERO }).into()
}

/// Every client with nothing on the storage yet, each with Back up and Skip. "Later" hides it until the window
/// opens again; the cards keep the recommendation meanwhile.
fn backup(app: &App) -> Option<Element<'_, Message>> {
    if app.backup_later {
        return None;
    }
    let state = app.state.as_ref()?;
    let list: Vec<_> = state
        .flavours
        .iter()
        .filter(|f| f.enabled && f.status.as_ref().is_some_and(|s| s.suggest_backup && !crate::status::busy(s)))
        .collect();
    if list.is_empty() {
        return None;
    }
    let rows = Column::with_children(list.into_iter().map(|f| {
        let pressed = app.clicked.contains(&(f.name.clone(), crate::Click::Backup)) || app.clicked.contains(&(f.name.clone(), crate::Click::Skip));
        list_row(
            row![
                container(text(&f.label, Look::new(14.0, WHITE))).width(Length::Fill),
                wow_button("Back up", Size::Regular, false, (!pressed).then(|| Message::MakeBackup(f.name.clone()))),
                wow_button("Skip", Size::Regular, false, (!pressed).then(|| Message::SkipBackup(f.name.clone()))),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
    }));
    let body = column![
        theme::modal_title("Back up first?"),
        space().height(8),
        text(
            format!("Nothing is on {} yet for the games below. We recommend backing up this computer's files first.", app.storage_name()),
            Look::new(14.0, MUTED),
        ),
        space().height(12),
        rows,
        actions(vec![wow_button("Later", Size::Regular, false, Some(Message::BackupLater))]),
    ];
    Some(theme::modal_box(body, 440.0))
}

fn kind_name(kind: VersionKind) -> &'static str {
    match kind {
        VersionKind::Latest => "Latest",
        VersionKind::EarlierUpload => "Earlier upload",
        VersionKind::SpareCopy => "Spare copy",
        VersionKind::Backup => "Backup",
        VersionKind::BeforeDownload => "This computer before download",
    }
}

/// Every version of a client that can be gone back to, newest first, each loadable after a confirmation.
fn history_box<'a>(app: &'a App, history: &'a crate::History) -> Element<'a, Message> {
    let explain = match &history.loaded {
        None => "Loading…".to_string(),
        Some(Err(e)) => e.clone(),
        Some(Ok(h)) if h.versions.is_empty() => "Nothing to go back to yet.".into(),
        Some(Ok(_)) => "Load an earlier version and sync it everywhere. This can be undone.".into(),
    };
    let mut body = column![theme::modal_title(&format!("{} history", history.label)), space().height(8), text(explain, Look::new(14.0, MUTED)), space().height(12)];
    if let Some(Ok(loaded)) = &history.loaded {
        let versions = &loaded.versions;
        let list = Column::with_children(versions.iter().enumerate().map(|(i, v)| {
            // What a version holds, as two rows: "Settings" or "No Settings" (some computers sync addons without
            // their settings), then "53 addons".
            let info = column![
                text(format!("{}: {}, {}", kind_name(v.kind), v.computer, when::long_date(v.time)), Look::new(14.0, WHITE)),
                rows(
                    &[
                        (if v.settings { "Settings" } else { "No Settings" }).to_string(),
                        format!("{} addon{}", v.addons, if v.addons == 1 { "" } else { "s" }),
                    ],
                    Look::new(13.0, MUTED),
                ),
            ];
            // Then what it takes up, in a column kept straight by every row's Load button (or the room for one)
            // being as wide.
            const LOAD_WIDTH: f32 = 56.0;
            let load = if v.kind == VersionKind::Latest {
                space().width(LOAD_WIDTH).into()
            } else {
                wow_button_width("Load", Size::Small, false, Some(Message::HistoryPick(i)), Some(LOAD_WIDTH))
            };
            let size = text(v.size.map(size_text).unwrap_or_default(), Look::new(13.0, MUTED));
            list_row(row![container(info).width(Length::Fill), size, load].spacing(8).align_y(Alignment::Center))
        }));
        body = body.push(container(scrollable(list).direction(theme::scroll_direction()).style(|_, _| theme::scrollbar())).max_height(330)).push(space().height(8));
        let question = match history.ask {
            Some(HistoryAsk::Load(i)) => versions.get(i).map(|v| {
                let question = format!(
                    "Load {} from {} ({})? It replaces this computer's {} settings and addons (they are saved first). Changes will be propagated.",
                    kind_name(v.kind).to_lowercase(),
                    v.computer,
                    when::long_date(v.time),
                    history.label
                );
                (question, "Load this version")
            }),
            Some(HistoryAsk::Off) => Some((
                "Turn History off? Earlier versions are removed after next upload. A bad sync cannot be undone.".to_string(),
                "Turn off",
            )),
            Some(HistoryAsk::Clear) => Some((
                format!("Clear {} history? All earlier versions are removed. This cannot be undone.", history.label),
                "Clear history",
            )),
            None => None,
        };
        if let Some((question, yes)) = question {
            let confirm = column![
                text(question, Look::new(14.0, WHITE)),
                row![
                    space().width(Length::Fill),
                    wow_button(yes, Size::Small, false, Some(Message::HistoryYes)),
                    wow_button("Cancel", Size::Small, false, Some(Message::HistoryNo)),
                ]
                .spacing(6),
            ]
            .spacing(6);
            body = body.push(space().height(8)).push(theme::question_box(confirm, true, Padding { top: 7.0, right: 10.0, bottom: 7.0, left: 10.0 }));
        }
        // How far back History goes (the same on every computer), and what it all takes up; out of the way while a
        // question is open.
        if history.ask.is_none() {
            let keep = |days: u32, label: &'static str| {
                theme::check(loaded.keep_days == days, text(label, Look::new(14.0, WHITE)), Some(Message::HistoryKeep(days)), false)
            };
            let length = row![
                text("Keep History:", Look::new(14.0, WHITE)),
                keep(KEEP_OFF, "Off"),
                keep(KEEP_WEEK, "1 week"),
                keep(KEEP_MONTH, "1 month")
            ]
            .spacing(16)
            .align_y(Alignment::Center);
            let mut notes = vec!["History is shared by all devices. Older versions are removed after next upload.".to_string()];
            if let Some(total) = loaded.total {
                notes.push(format!("{} takes up {} in your storage.", history.label, size_text(total)));
            }
            notes.extend(history.keep_error.clone());
            body = body.push(space().height(10)).push(length).push(space().height(4)).push(rows(&notes, Look::new(13.0, MUTED)));
        }
    }
    let _ = app;
    // Clear history: while there's an earlier version to clear and no question open.
    let clearable = history.ask.is_none()
        && matches!(&history.loaded, Some(Ok(h)) if h.versions.iter().any(|v| !matches!(v.kind, VersionKind::Latest | VersionKind::Backup)));
    body = body.push(actions(vec![
        wow_button("Clear history", Size::Regular, false, clearable.then_some(Message::HistoryClear)),
        wow_button("Close", Size::Regular, false, Some(Message::HistoryClose)),
    ]));
    theme::modal_box(body, 560.0)
}

/// Before a client's uploads or downloads are turned off on this computer: what download only or upload only means.
fn direction<'a>(app: &'a App, flavour: &str, field: crate::FlavourField) -> Element<'a, Message> {
    let label = app.label(flavour);
    let (title, explain, yes) = if field == crate::FlavourField::Upload {
        (
            "Stop uploading from this computer?",
            format!(
                "Changes made on this computer to {label} will not be uploaded. HearthSync only downloads what your \
                 other computers upload, and each download replaces the changes made here (copies of the replaced \
                 files stay on this computer)."
            ),
            "Download only",
        )
    } else {
        (
            "Stop downloading to this computer?",
            format!(
                "Changes from your other computers to {label} will not be downloaded here. This computer only \
                 uploads: its uploads replace them, and a copy of the changes it did not take is kept in History."
            ),
            "Upload only",
        )
    };
    let body = column![
        theme::modal_title(title),
        space().height(8),
        text(explain, Look::new(14.0, MUTED)),
        actions(vec![
            wow_button("Cancel", Size::Regular, false, Some(Message::DirectionNo)),
            wow_button(yes, Size::Regular, false, Some(Message::DirectionYes)),
        ]),
    ];
    theme::modal_box(body, 440.0)
}

fn remove<'a>(app: &'a App, removing: &'a crate::Removing) -> Element<'a, Message> {
    let storage = app.storage_name();
    let (title, yes, explain) = if removing.all {
        (
            "Remove uploaded files?",
            "Remove",
            format!(
                "This deletes the latest sync and History of {} from {storage}; the backup stays. Files on your computers stay, and the next sync uploads them again. HearthSync cannot undo this.",
                removing.label
            ),
        )
    } else {
        ("Remove backup?", "Remove backup", format!("This deletes the {} backup from {storage}. Synced files stay. HearthSync cannot undo this.", removing.label))
    };
    let body = column![
        theme::modal_title(title),
        space().height(8),
        text(explain, Look::new(14.0, MUTED)),
        actions(vec![wow_button("Cancel", Size::Regular, false, Some(Message::RemoveNo)), wow_button(yes, Size::Regular, true, Some(Message::RemoveYes))]),
    ];
    theme::modal_box(body, 440.0)
}
