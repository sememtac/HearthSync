//! The Available Clients section: each game client, what it syncs, and its addon chooser.

use crate::theme::{self, GOLD, Look, MUTED, SIGN, Size, WHITE, faded, rgb, rgba, text, tip, wow_button};
use crate::{App, FlavourEdit, FlavourField, Message, status};
use hearthsync_config::window::{ClientSizes, FlavourView, size_text};
use hearthsync_core::pieces::PieceSize;
use iced::widget::{Column, button, column, container, image, row, scrollable, space, stack, svg, text_input};
use iced::{Alignment, Background, Border, Element, Length, Padding, Shadow};

const SEARCH: &[u8] = include_bytes!("../assets/img/search.svg");

pub fn section(app: &App) -> Element<'_, Message> {
    let Some(state) = &app.state else { return space().into() };
    let list: Element<'_, Message> = if state.flavours.is_empty() {
        text("No game directories found.", Look::new(14.0, WHITE))
    } else {
        Column::with_children(state.flavours.iter().map(|f| flavour(app, f))).spacing(10).into()
    };
    column![theme::section("Available Clients", app.folded.contains("clients"), Message::Fold("clients"), list), space().height(14)].into()
}

fn flavour<'a>(app: &'a App, f: &'a FlavourView) -> Element<'a, Message> {
    let Some(edit) = app.edits.flavour(&f.name) else { return space().into() };
    let name = f.name.as_str();
    let label = if f.found { f.label.clone() } else { format!("{} (not found)", f.label) };
    let mut title = row![].spacing(8).align_y(Alignment::Center);
    if let Some(icon) = status::client_icon(app, name) {
        title = title.push(icon);
    }
    title = title.push(text(label, Look::new(15.0, GOLD)));
    let title = theme::check(edit.enabled, title, Some(Message::FlavourToggle(name.to_string(), FlavourField::Enabled)), false);
    // About what it sends ("~"), as ticked below (it follows the ticks).
    let title: Element<'a, Message> = match app.client_sizes.get(name) {
        Some(sizes) => {
            let size = ticked_size(sizes, f, edit);
            let hint = format!(
                "Estimated zipped size of the checked settings and addons: what a first upload or a backup sends and your storage keeps. On this computer they take up {}.",
                size_text(size.disk)
            );
            row![title, space().width(Length::Fill), tip(text(estimate(size.packed), Look::new(13.0, faded(MUTED, !edit.enabled))), hint)]
                .align_y(Alignment::Center)
                .into()
        }
        None => title,
    };

    // A switched-off client's options fade and can't be changed.
    let dim = !edit.enabled;
    let toggle = |field| (!dim).then(|| Message::FlavourToggle(name.to_string(), field));
    let mut body = column![
        theme::check(
            edit.settings,
            text("Settings: global and character specific addon settings", Look::new(14.0, faded(WHITE, dim))),
            toggle(FlavourField::Settings),
            dim,
        ),
        theme::check(edit.addons, text("Addons", Look::new(14.0, faded(WHITE, dim))), toggle(FlavourField::Addons), dim),
    ]
    .spacing(5);
    if edit.addons {
        body = body.push(addon_chooser(app, f, dim));
    }
    // Which way the client's changes go from here. One way stays on: the other box can't be unticked meanwhile.
    let direction = |on: bool, label: &'a str, field: FlavourField, locked: bool| -> Element<'a, Message> {
        let off = dim || locked;
        let check = theme::check(on, text(label, Look::new(14.0, faded(WHITE, off))), (!off).then(|| Message::FlavourToggle(name.to_string(), field)), off);
        if locked && !dim { tip(check, "Uploads or downloads must remain enabled. Uncheck the client above to stop syncing it.") } else { check }
    };
    body = body
        .push(direction(edit.upload, "Upload changes made on this computer", FlavourField::Upload, !edit.download))
        .push(direction(edit.download, "Download changes from other computers", FlavourField::Download, !edit.upload));
    column![title, container(body).padding(Padding { top: 5.0, left: 25.0, ..Padding::ZERO })].into()
}

/// What a client's ticked settings and addons take up (a linked addon isn't synced).
/// An estimate: "~" and 10 KB steps below 1 GB, finer than other sizes, so unchecking even a small addon moves it
/// (most zip to well under 1 MB).
fn estimate(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb >= 1000.0 {
        format!("~{:.2} GB", mb / 1000.0)
    } else if mb >= 1.0 {
        format!("~{mb:.2} MB")
    } else {
        format!("~{} KB", (bytes as f64 / 1e3).ceil() as u64)
    }
}

fn ticked_size(sizes: &ClientSizes, f: &FlavourView, edit: &FlavourEdit) -> PieceSize {
    let settings = if edit.settings { sizes.settings } else { PieceSize::default() };
    settings + if edit.addons { ticked_addons_size(sizes, f, edit) } else { PieceSize::default() }
}

fn ticked_addons_size(sizes: &ClientSizes, f: &FlavourView, edit: &FlavourEdit) -> PieceSize {
    sizes.addons.iter().filter(|(a, _)| !edit.excluded.contains(*a) && !f.linked.contains(*a)).map(|(_, size)| *size).sum()
}

/// The addon chooser: an expandable list row with the gold plus, then Search, Select all/none and the addons in
/// two columns filled top to bottom.
fn addon_chooser<'a>(app: &'a App, f: &'a FlavourView, dim: bool) -> Element<'a, Message> {
    let Some(edit) = app.edits.flavour(&f.name) else { return space().into() };
    let name = f.name.as_str();
    let synced = f.addons.iter().filter(|a| !edit.excluded.contains(*a) && !f.linked.contains(*a)).count();
    let sizes = app.client_sizes.get(name);
    let size = sizes.map(|s| format!(", {}", estimate(ticked_addons_size(s, f, edit).packed))).unwrap_or_default();
    let summary = row![
        text(format!("Choose addons ({synced} of {} synced{size})", f.addons.len()), Look::inherit(14.0)),
        space().width(Length::Fill),
        text(if edit.open { "\u{2212}" } else { "+" }, Look::new(20.0, faded(SIGN, dim)).font(theme::arial_bold()).line_height(1.0)),
    ]
    .align_y(Alignment::Center);
    let bar = button(container(summary).height(20.0).center_y(20.0))
        .width(Length::Fill)
        .padding(theme::pad(2.0, 9.0, 2.0, 9.0, 1.0))
        .on_press_maybe((!dim).then(|| Message::AddonList(name.to_string())))
        .style(move |_, status| button::Style {
            background: Some(theme::bar_face()),
            text_color: faded(if matches!(status, button::Status::Hovered | button::Status::Pressed) { WHITE } else { GOLD }, dim),
            border: Border { color: rgb(0x3a2a1b), width: theme::px(1.0), radius: 4.0.into() },
            shadow: Shadow::default(),
            snap: true,
        });
    // The row's 4px margin below it (the 5px above comes from the rows' spacing).
    let mut part = column![theme::ring(bar, 4.0)];
    if !edit.open {
        return part.push(space().height(4)).into();
    }

    let search = text_input("Search", &edit.filter)
        .on_input(move |text| Message::AddonFilter(name.to_string(), text))
        .padding(theme::pad(3.0, 9.0, 3.0, 26.0, 2.0))
        .size(14)
        .font(theme::MARCELLUS)
        .style(|_, status| theme::input_style(status));
    let search = stack![search, container(svg(svg::Handle::from_memory(SEARCH)).width(12).height(12)).padding(Padding { left: 10.0, ..Padding::ZERO }).center_y(Length::Fill)];
    let tools = row![
        container(search).width(Length::Fill),
        tip(wow_button("Select all", Size::Small, false, Some(Message::AddonsAll(name.to_string(), true))), "Checks every addon shown: all, or those matching Search"),
        tip(wow_button("Select none", Size::Small, false, Some(Message::AddonsAll(name.to_string(), false))), "Unchecks every addon shown: all, or those matching Search"),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let filter = edit.filter.to_lowercase();
    let shown: Vec<&String> = f.addons.iter().filter(|a| a.to_lowercase().contains(&filter)).collect();
    let rows = shown.len().div_ceil(2).max(1);
    let icons = app.addon_icons.get(name);
    let item = |addon: &'a String| -> Element<'a, Message> {
        let icon: Element<'a, Message> = match icons.and_then(|i| i.get(addon)) {
            Some(handle) => image(handle.clone()).width(20).height(20).into(),
            None => space().width(20).height(20).into(),
        };
        // Game icons carry a bevel at the edge; WoW's own lists show them small with a black edge.
        let icon = container(icon).padding(1).style(|_| container::Style {
            border: Border { color: rgb(0x000000), width: theme::px(1.0), radius: 2.0.into() },
            ..Default::default()
        });
        // Long names are cut short with an ellipsis; the full name shows on hover. A linked folder (an addon
        // developer's working copy, say) is left alone, so it shows unticked and can't be ticked.
        let linked = f.linked.contains(addon);
        let label = row![icon, crate::widgets::Ellipsis::new(addon.as_str(), 14.0, faded(WHITE, linked))].spacing(8).align_y(Alignment::Center);
        let check = if linked {
            theme::check(false, label, None, true)
        } else {
            theme::check(!edit.excluded.contains(addon), label, Some(Message::AddonToggle(name.to_string(), addon.clone())), false)
        };
        let hint = match sizes.and_then(|s| s.addons.get(addon)) {
            _ if linked => format!("{addon}: a linked folder. HearthSync leaves it alone on this computer."),
            Some(size) => format!("{addon} · {} zipped, {} on this computer", estimate(size.packed), size_text(size.disk)),
            None => addon.clone(),
        };
        tip(container(check).padding(Padding { top: 2.0, bottom: 2.0, ..Padding::ZERO }), hint)
    };
    let left = Column::with_children(shown.iter().take(rows).map(|a| item(a))).width(Length::Fill);
    let right = Column::with_children(shown.iter().skip(rows).map(|a| item(a))).width(Length::Fill);
    let grid = scrollable(container(row![left, right].spacing(12)).padding(Padding { top: 4.0, right: 8.0, bottom: 4.0, left: 8.0 }))
        .height(Length::Shrink)
        .direction(theme::scroll_direction())
        .style(|_, _| theme::scrollbar());
    let items = container(grid).max_height(240).width(Length::Fill).padding(theme::px(1.0)).style(|_| container::Style {
        background: Some(Background::Color(rgba(0x000000, 0.45))),
        border: Border { color: rgb(0x2e2218), width: theme::px(1.0), radius: 4.0.into() },
        ..Default::default()
    });
    part = part.push(space().height(6)).push(tools).push(space().height(6)).push(items);
    part.into()
}
