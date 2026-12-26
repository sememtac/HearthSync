//! Addon icons for the window's addon list, from each addon's `## IconTexture` TOC line. An addon's own art
//! (TGA, PNG, JPEG in its folder) is read and sent as a small PNG data URL; a game icon (Interface\Icons\...)
//! lives in the game's data files, so the window loads it by name from Blizzard's icon server instead.

use base64::Engine;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

const SIZE: u32 = 32;
const GAME_ICONS: &str = "https://render.worldofwarcraft.com/us/icons/56";

/// Decoded icons by file, so reopening the list doesn't decode them again.
#[derive(Default)]
pub struct Cache(Mutex<HashMap<PathBuf, (SystemTime, String)>>);

/// TOC suffixes a flavour's client prefers, best first; the plain `<Folder>.toc` comes after.
fn toc_suffixes(flavour: &str) -> &'static [&'static str] {
    match flavour {
        "_retail_" | "_xptr_" | "_ptr_" | "_beta_" => &["Mainline"],
        "_forever_" => &["Camelot", "Forever", "Mainline"],
        "_classic_" | "_classic_ptr_" => &["Mists", "Cata", "Classic"],
        "_classic_era_" | "_classic_era_ptr_" => &["Vanilla", "Classic"],
        "_anniversary_" => &["TBC", "BCC", "Classic"],
        _ => &[],
    }
}

fn toc_icon(toc: &Path) -> Option<String> {
    let text = fs::read_to_string(toc).ok()?;
    text.lines().find_map(|line| {
        let (key, value) = line.trim_start_matches('\u{feff}').strip_prefix("##")?.split_once(':')?;
        key.trim().eq_ignore_ascii_case("IconTexture").then(|| value.trim().to_string()).filter(|v| !v.is_empty())
    })
}

/// The flavour's own TOC first (`<Folder>_<Suffix>.toc` or `<Folder>-<Suffix>.toc`), then the plain one;
/// failing those, any TOC in the folder that names an icon.
fn icon_texture(addon_dir: &Path, folder: &str, flavour: &str) -> Option<String> {
    let mut tocs: Vec<PathBuf> = toc_suffixes(flavour)
        .iter()
        .flat_map(|s| [format!("{folder}_{s}.toc"), format!("{folder}-{s}.toc")])
        .map(|name| addon_dir.join(name))
        .collect();
    tocs.push(addon_dir.join(format!("{folder}.toc")));
    if let Some(icon) = tocs.iter().find(|p| p.is_file()).and_then(|toc| toc_icon(toc)) {
        return Some(icon);
    }
    let mut others: Vec<PathBuf> = fs::read_dir(addon_dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("toc")))
        .collect();
    others.sort();
    others.iter().find_map(|toc| toc_icon(toc))
}

/// The file behind a TOC texture path, trying WoW's extensions when the path has none.
fn texture_file(addons_dir: &Path, texture: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = texture.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    if parts.len() < 3 || !parts[0].eq_ignore_ascii_case("Interface") || !parts[1].eq_ignore_ascii_case("AddOns") {
        return None;
    }
    let path = parts[2..].iter().fold(addons_dir.to_path_buf(), |p, part| p.join(part));
    if path.extension().is_some() && path.is_file() {
        return Some(path);
    }
    ["tga", "png", "jpg", "jpeg"].iter().map(|ext| path.with_extension(ext)).find(|p| p.is_file())
}

fn decode(path: &Path) -> Option<String> {
    let image = image::open(path).ok()?.resize_exact(SIZE, SIZE, image::imageops::FilterType::Triangle);
    let mut png = Vec::new();
    image.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)))
}

impl Cache {
    fn local(&self, path: &Path) -> Option<String> {
        let mtime = fs::metadata(path).and_then(|m| m.modified()).ok()?;
        if let Some((t, url)) = self.0.lock().unwrap().get(path) {
            if *t == mtime {
                return Some(url.clone());
            }
        }
        let url = decode(path)?;
        self.0.lock().unwrap().insert(path.to_path_buf(), (mtime, url.clone()));
        Some(url)
    }

    /// Image URL per addon folder; addons without a usable icon are left out.
    pub fn for_flavour(&self, flavour_dir: &Path, flavour: &str) -> BTreeMap<String, String> {
        let addons_dir = flavour_dir.join("Interface").join("AddOns");
        let folders = hearthsync_core::game::addon_folders(flavour_dir).unwrap_or_default();
        folders
            .into_iter()
            .filter_map(|folder| {
                let texture = icon_texture(&addons_dir.join(&folder), &folder, flavour)?;
                let parts: Vec<&str> = texture.split(['\\', '/']).collect();
                let url = match parts.as_slice() {
                    [i, icons, name] if i.eq_ignore_ascii_case("Interface") && icons.eq_ignore_ascii_case("Icons") => {
                        let name = name.split('.').next().unwrap_or(name).to_lowercase();
                        Some(format!("{GAME_ICONS}/{name}.jpg"))
                    }
                    _ => texture_file(&addons_dir, &texture).and_then(|p| self.local(&p)),
                }?;
                Some((folder, url))
            })
            .collect()
    }
}
