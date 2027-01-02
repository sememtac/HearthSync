//! The Storage Provider section (tiles, the shared directory, the account and its directory) and the Game
//! Directory section.

use crate::theme::{self, BRONZE, BRONZE_DARK, GOLD, Look, MUTED, Size, WHITE, rgb, text, tip, wow_button};
use crate::{App, Message};
use iced::widget::{Row, button, column, container, image, row, space, svg, text_input};
use iced::{Alignment, Background, Border, Element, Length, Shadow, widget};

pub const FOLDER_NAME: &str = "folder-name";

const GOOGLE_DRIVE: &[u8] = include_bytes!("../assets/img/providers/google-drive.png");
const ONEDRIVE: &[u8] = include_bytes!("../assets/img/providers/onedrive.png");
const DROPBOX: &[u8] = include_bytes!("../assets/img/providers/dropbox.png");
const ICLOUD: &[u8] = include_bytes!("../assets/img/providers/icloud.svg");
const FOLDER: &[u8] = include_bytes!("../assets/img/providers/folder.svg");

/// Each provider's icon, used only to identify the service (Google, Dropbox and Microsoft allow that unmodified).
fn tile_icon<'a>(id: &str) -> Element<'a, Message> {
    use std::sync::LazyLock;
    // Made once: iced decodes an image per handle, and every new raster handle counts as a new image.
    static PNGS: LazyLock<[image::Handle; 3]> = LazyLock::new(|| {
        [image::Handle::from_bytes(GOOGLE_DRIVE), image::Handle::from_bytes(ONEDRIVE), image::Handle::from_bytes(DROPBOX)]
    });
    match id {
        "google-drive" => image(PNGS[0].clone()).width(36).height(36).into(),
        "onedrive" => image(PNGS[1].clone()).width(36).height(36).into(),
        "dropbox" => image(PNGS[2].clone()).width(36).height(36).into(),
        "icloud" => svg(svg::Handle::from_memory(ICLOUD)).width(36).height(36).into(),
        _ => svg(svg::Handle::from_memory(FOLDER)).width(36).height(36).into(),
    }
}

/// A storage tile: a steel face under the mouse (the stylesheet's button hover wins over the tile's own colours),
/// a gold edge and glow when chosen.
fn tile<'a>(id: &str, name: &str, chosen: bool) -> Element<'a, Message> {
    let content = column![
        container(tile_icon(id)).center_x(Length::Fill),
        container(text(name, Look::inherit(13.0).centered())).center_x(Length::Fill),
    ]
    .spacing(6)
    .align_x(Alignment::Center);
    let hint = if id == "folder" { "Store settings in a directory all your devices can reach, such as a network share".to_string() } else { format!("Store settings in {name}") };
    let face = button(content)
        .padding(theme::pad(10.0, 6.0, 8.0, 6.0, 1.0))
        .width(Length::Fill)
        .height(Length::Fill)
        .on_press(Message::Pick(id.to_string()))
        .style(move |_, status| {
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let background = match status {
                button::Status::Hovered => theme::steel(status, 97.0, false).background,
                button::Status::Pressed => theme::steel(status, 97.0, false).background,
                _ => Some(Background::Color(rgb(0x0c0806))),
            };
            button::Style {
                background,
                text_color: WHITE,
                border: Border {
                    color: if chosen { GOLD } else if hover { BRONZE } else { BRONZE_DARK },
                    // The chosen tile's 1px border and 1px inset ring (a box-shadow, not snapped).
                    width: if chosen { theme::px(1.0) + 1.0 } else { theme::px(1.0) },
                    radius: 6.0.into(),
                },
                shadow: Shadow::default(),
                snap: true,
            }
        });
    tip(theme::ring_glowing(face, 6.0, chosen), hint)
}

pub fn section(app: &App) -> Element<'_, Message> {
    let Some(state) = &app.state else { return space().into() };
    let chosen = app.chosen_tile();
    // iCloud Drive has no API for Windows apps; its tile is the shared directory set to the iCloud Drive directory.
    // Linux has no iCloud Drive at all.
    let mut tiles: Vec<(String, String)> = Vec::new();
    for p in &state.providers {
        if p.id == "folder" && !cfg!(target_os = "linux") {
            tiles.push(("icloud".into(), "iCloud Drive".into()));
        }
        tiles.push((p.id.clone(), p.name.clone()));
    }
    // Two lines of 13px names under a 36px icon, 6px apart, inside 10px and 8px of padding and the border.
    let tiles = Row::with_children(tiles.iter().map(|(id, name)| tile(id, name, *id == chosen))).spacing(8).height(96.4 + 2.0 * theme::px(1.0));
    let provider = app.storage_name();

    let mut body = column![text("Choose your storage provider", Look::new(14.0, MUTED)), space().height(6), tiles, space().height(10)];
    if chosen == "folder" {
        let path = state.folder_path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "No directory chosen".into());
        body = body
            .push(
                row![
                    container(text(path, Look::new(13.0, WHITE).font(theme::mono()))).width(Length::Fill),
                    wow_button("Choose…", Size::Small, false, Some(Message::BrowseFolder)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .push(space().height(6))
            .push(text("Select a directory all your devices can reach, such as a network share or NAS.", Look::new(13.0, MUTED)))
            .push(space().height(8));
    }
    if app.storage_hint {
        body = body.push(text(
            "Switching storage will not affect your files. You may perform initial backup in new empty storage.",
            Look::new(13.0, MUTED),
        ));
        body = body.push(space().height(8));
    }
    if let Some(e) = &app.storage_error {
        body = body.push(text(e, Look::new(14.0, theme::ERROR))).push(space().height(8));
    }

    // The line under the tiles: what the chosen storage needs, or that it's ready.
    let account = if state.provider_id == "folder" && state.folder_path.is_none() {
        String::new()
    } else if let Some(why) = &state.unavailable {
        format!("Cannot use {provider}: {why}.")
    } else if !state.needs_sign_in {
        if chosen == "icloud" { "iCloud carries your settings to your other computers.".into() } else { "Your other computers use this same directory.".into() }
    } else if state.signed_in {
        "Signed in.".into()
    } else {
        format!("Sign in to store settings on {provider}.")
    };
    let has_account = !account.is_empty();
    if has_account {
        body = body.push(text(account, Look::new(14.0, WHITE)));
    }
    if state.signed_in {
        // A directory in online storage reads as /HearthSync; a shared directory shows its full path.
        match &app.folder_edit {
            None => {
                let location = if state.can_rename { format!("/{}", state.location) } else { state.location.clone() };
                let mut buttons = row![].spacing(8);
                if state.can_rename {
                    buttons = buttons.push(wow_button("Change…", Size::Small, false, Some(Message::RenameStart)));
                }
                buttons = buttons.push(wow_button("Open", Size::Small, false, Some(Message::OpenLocation)));
                // The buttons beside the location while they fit, under it when a long one fills the line: never
                // squeezed.
                let line = row![text(location, Look::new(13.0, MUTED)), buttons].spacing(8).align_y(Alignment::Center).wrap().vertical_spacing(6);
                body = body.push(space().height(6)).push(line).push(space().height(6));
            }
            Some(name) => {
                let input = text_input("", name)
                    .id(FOLDER_NAME)
                    .on_input(Message::RenameInput)
                    .on_submit(Message::RenameSave)
                    .padding(theme::pad(3.0, 9.0, 3.0, 9.0, 2.0))
                    .size(14)
                    .font(theme::MARCELLUS)
                    .style(|_, status| theme::input_style(status));
                let save = (!app.folder_saving).then_some(Message::RenameSave);
                body = body
                    .push(space().height(6))
                    .push(
                        row![
                            input,
                            wow_button("Save", Size::Small, false, save),
                            wow_button("Cancel", Size::Small, false, Some(Message::RenameCancel)),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .push(space().height(6));
            }
        }
        if let Some(e) = &app.folder_error {
            body = body.push(text(e, Look::new(14.0, theme::ERROR))).push(space().height(8));
        }
    } else if has_account {
        body = body.push(space().height(8));
    }
    if state.unavailable.is_none() && state.needs_sign_in && !state.signed_in {
        let label = if app.signing_in { "Finish in your browser…".to_string() } else { format!("Sign in to {provider}") };
        body = body.push(wow_button(&label, Size::Regular, false, (!app.signing_in).then_some(Message::SignIn)));
    }
    if state.needs_sign_in && state.signed_in {
        body = body.push(theme::wow_button_width("Sign out", Size::Regular, false, Some(Message::SignOut), None));
    }
    if let Some(e) = &app.account_error {
        body = body.push(space().height(8)).push(text(e, Look::new(14.0, theme::ERROR)));
    }
    // The box ends with Sign in or Sign out (or an error line, with its margin).
    let bottom = if app.account_error.is_some() { 10.0 } else { 4.0 };
    column![theme::section_with("Storage Provider", app.folded.contains("storage"), Message::Fold("storage"), body, bottom), space().height(14)].into()
}

pub fn game_section(app: &App) -> Element<'_, Message> {
    let Some(state) = &app.state else { return space().into() };
    let root = state
        .game_root
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "Not found. Choose a directory containing _retail_, _classic_, etc.".into());
    // An inline `code` box: as tall as the font itself, not its line height. It takes the room the button leaves, so a
    // long path (Wine's, on Linux) wraps instead of squeezing the button.
    let path = container(text(root, Look::new(13.0, WHITE).font(theme::mono()).line_height(1.18)))
        .width(Length::Fill)
        .padding(theme::pad(4.0, 9.0, 4.0, 9.0, 2.0))
        .style(|_| widget::container::Style {
            background: Some(Background::Color(rgb(0x0b0708))),
            border: Border { color: rgb(0x4a3f36), width: theme::px(2.0), radius: 6.0.into() },
            ..Default::default()
        });
    let mut body = column![row![path, wow_button("Change…", Size::Regular, false, Some(Message::BrowseGame))].spacing(8).align_y(Alignment::Center)];
    if let Some(e) = &app.root_error {
        body = body.push(space().height(8)).push(text(e, Look::new(14.0, theme::ERROR)));
    }
    let bottom = if app.root_error.is_some() { 10.0 } else { 4.0 };
    column![theme::section_with("Game Directory", app.folded.contains("game"), Message::Fold("game"), body, bottom), space().height(14)].into()
}
