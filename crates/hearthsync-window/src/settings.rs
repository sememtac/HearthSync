//! The Settings section and the footer (Saved, Sync now, Save).

use crate::theme::{self, GOLD, GREEN, Look, MUTED, Size, WHITE, text, tip, wow_button};
use crate::{App, Field, Message, frame};
use iced::widget::{column, container, row, space, text_input};
use iced::{Alignment, Element, Length, Padding};

pub fn section(app: &App) -> Element<'_, Message> {
    let Some(state) = &app.state else { return space().into() };
    let e = &app.edits;
    let name = text_input("", &e.machine_name)
        .on_input(Message::MachineName)
        .padding(theme::pad(3.0, 9.0, 3.0, 9.0, 2.0))
        .size(14)
        .font(theme::MARCELLUS)
        .style(|_, status| theme::input_style(status));
    let check = |on: bool, label: &str, field: Field| theme::check(on, text(label, Look::new(14.0, WHITE)), Some(Message::Toggle(field)), false);
    let privacy = theme::plain(text("Privacy policy", Look::inherit(12.0).underline()), MUTED, GOLD, Message::OpenPage("privacy"));
    // An update found while WoW runs waits for it to quit: said here too, as a notification is easily missed.
    let ready: Element<'_, Message> = match &state.update_ready {
        Some(version) => container(text(format!("HearthSync {version} is ready. Installation will start when you quit WoW."), Look::new(12.0, GOLD)))
            .padding(Padding { top: 2.0, left: 6.0, ..Padding::ZERO })
            .into(),
        None => space().into(),
    };
    let body = column![
        text("Computer Name", Look::new(14.0, GOLD)),
        space().height(4),
        name,
        space().height(8),
        column![
            check(e.autostart, "Run HearthSync when my computer starts", Field::Autostart),
            check(e.ask_download, "Ask before downloading", Field::AskDownload),
            check(e.ask_upload, "Ask before uploading", Field::AskUpload),
            check(e.auto_update, "Install updates automatically", Field::AutoUpdate),
            tip(
                check(e.notifications, "Show notifications", Field::Notifications),
                "Pop-ups for syncs, questions and updates. Unchecked, these show only in this window and the tray."
            ),
        ]
        .spacing(5),
        container(text(format!("HearthSync {}", state.version), Look::new(12.0, MUTED))).padding(Padding { top: 10.0, left: 6.0, ..Padding::ZERO }),
        ready,
        container(privacy).padding(Padding { top: 2.0, left: 6.0, ..Padding::ZERO }),
    ];
    theme::section("Settings", app.folded.contains("config"), Message::Fold("config"), body)
}

pub fn footer(app: &App) -> Element<'_, Message> {
    let saved: Element<'_, Message> =
        if app.saved { container(text("Saved", Look::new(14.0, GREEN))).padding(Padding { left: 4.0, ..Padding::ZERO }).into() } else { space().into() };
    let content = row![
        saved,
        space().width(Length::Fill),
        wow_button("Sync now", Size::Regular, false, Some(Message::SyncNow)),
        wow_button("Save", Size::Regular, false, Some(Message::Save)),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    // The frame paints the footer's 2px top border; 8px under it, 10px at the bottom.
    container(content).padding(Padding { top: 10.0, right: 12.0, bottom: 10.0, left: 12.0 }).height(frame::footer()).into()
}
