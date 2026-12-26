//! Icons for the window. Addons: each addon's `## IconTexture` TOC line; an addon's own art (TGA, PNG, JPEG in
//! its folder) is read and sent as a small PNG data URL, while a game icon (Interface\Icons\...) lives in the
//! game's data files, so it comes by name from Blizzard's icon server, fetched once and kept. Clients: the icon of
//! each flavour's own program, from the exe on Windows or the app bundle on macOS.

use base64::Engine;
use image::DynamicImage;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

const SIZE: u32 = 32;
/// Client icons show a little larger, beside the client's name.
const CLIENT_SIZE: u32 = 48;
const GAME_ICONS: &str = "https://render.worldofwarcraft.com/us/icons/56";
/// Addons without an icon get the game's question mark, as in WoW's own addon list.
const NO_ICON: &str = "https://render.worldofwarcraft.com/us/icons/56/inv_misc_questionmark.jpg";

pub static CACHE: LazyLock<Cache> = LazyLock::new(Cache::default);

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

fn data_url(image: DynamicImage, size: u32) -> Option<String> {
    let image = image.resize_exact(size, size, image::imageops::FilterType::Triangle);
    let mut png = Vec::new();
    image.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)))
}

/// A flavour's game program: on macOS its `.app`, on Windows its `Wow*.exe` (the largest, so not a helper).
fn client_program(flavour_dir: &Path) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(flavour_dir).ok()?.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    let has_ext = |p: &Path, ext: &str| p.extension().is_some_and(|x| x.eq_ignore_ascii_case(ext));
    if let Some(app) = entries.iter().find(|p| has_ext(p, "app") && p.is_dir()) {
        return Some(app.clone());
    }
    entries
        .into_iter()
        .filter(|p| has_ext(p, "exe"))
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with("wow")))
        .max_by_key(|p| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
}

/// The icon in a Windows program's resources, at its largest size across its icon groups.
fn exe_icon(exe: &Path) -> Option<DynamicImage> {
    use pelite::pe64::{Pe, PeFile};
    let map = pelite::FileMap::open(exe).ok()?;
    let file = PeFile::from_bytes(&map).ok()?;
    let resources = file.resources().ok()?;
    resources
        .icons()
        .filter_map(Result::ok)
        .filter_map(|(_, group)| {
            let mut ico = Vec::new();
            group.write(&mut ico).ok()?;
            image::load_from_memory_with_format(&ico, image::ImageFormat::Ico).ok()
        })
        .max_by_key(|icon| icon.width())
}

/// A macOS app's icon: the `.icns` its Info.plist names (else the largest in Resources), at its largest PNG.
fn app_icon(app: &Path) -> Option<DynamicImage> {
    let resources = app.join("Contents").join("Resources");
    let named = fs::read_to_string(app.join("Contents").join("Info.plist")).ok().and_then(|plist| {
        let rest = &plist[plist.find("<key>CFBundleIconFile</key>")?..];
        let start = rest.find("<string>")? + "<string>".len();
        let name = rest[start..start + rest[start..].find("</string>")?].trim().to_string();
        Some(if name.ends_with(".icns") { name } else { format!("{name}.icns") })
    });
    let icns = named.map(|n| resources.join(n)).filter(|p| p.is_file()).or_else(|| {
        fs::read_dir(&resources)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("icns")))
            .max_by_key(|p| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
    })?;
    let data = fs::read(icns).ok()?;
    // "icns", total length, then entries of a 4-byte type, a length that includes this 8-byte header, and data.
    let mut best: Option<&[u8]> = None;
    let mut at = 8;
    while at + 8 <= data.len() {
        let len = u32::from_be_bytes(data[at + 4..at + 8].try_into().ok()?) as usize;
        if len < 8 || at + len > data.len() {
            break;
        }
        let body = &data[at + 8..at + len];
        if body.starts_with(b"\x89PNG") && best.is_none_or(|b| body.len() > b.len()) {
            best = Some(body);
        }
        at += len;
    }
    image::load_from_memory_with_format(best?, image::ImageFormat::Png).ok()
}

impl Cache {
    /// `make`'s data URL for a file or bundle, decoded again only when it changes.
    fn cached(&self, path: &Path, make: impl FnOnce(&Path) -> Option<String>) -> Option<String> {
        let mtime = fs::metadata(path).and_then(|m| m.modified()).ok()?;
        if let Some((t, url)) = self.0.lock().unwrap().get(path) {
            if *t == mtime {
                return Some(url.clone());
            }
        }
        let url = make(path)?;
        self.0.lock().unwrap().insert(path.to_path_buf(), (mtime, url.clone()));
        Some(url)
    }

    fn local(&self, path: &Path) -> Option<String> {
        self.cached(path, |p| data_url(image::open(p).ok()?, SIZE))
    }

    /// Image URL per flavour, from its game program; flavours without one are left out.
    pub fn for_clients(&self, flavours: &[(String, PathBuf)]) -> BTreeMap<String, String> {
        flavours
            .iter()
            .filter_map(|(name, dir)| {
                let program = client_program(dir)?;
                let url = self.cached(&program, |p| {
                    let icon = if p.is_dir() { app_icon(p) } else { exe_icon(p) }?;
                    data_url(icon, CLIENT_SIZE)
                })?;
                Some((name.clone(), url))
            })
            .collect()
    }

    /// Every addon's icon as a data URL: its own art, its game icon, else the question mark. Game icons are fetched
    /// from Blizzard's icon server, a few at a time, and kept in `kept`; one that can't be had (offline) falls back
    /// to the question mark, and an addon is left out when that can't be had either.
    pub fn for_window(&self, flavour_dir: &Path, flavour: &str, kept: &Path) -> BTreeMap<String, String> {
        let icons = self.for_flavour(flavour_dir, flavour);
        let folders = hearthsync_core::game::addon_folders(flavour_dir).unwrap_or_default();
        let mut remote: BTreeSet<&str> = icons.values().map(String::as_str).filter(|u| u.starts_with("https://")).collect();
        remote.insert(NO_ICON);
        let remote: Vec<&str> = remote.into_iter().collect();
        let mut fetched: HashMap<&str, String> = HashMap::new();
        for batch in remote.chunks(8) {
            std::thread::scope(|s| {
                let jobs: Vec<_> = batch.iter().map(|url| (*url, s.spawn(move || game_icon(kept, url)))).collect();
                for (url, job) in jobs {
                    if let Ok(Some(data)) = job.join() {
                        fetched.insert(url, data);
                    }
                }
            });
        }
        folders
            .into_iter()
            .filter_map(|folder| {
                let data = match icons.get(&folder) {
                    Some(url) if url.starts_with("data:") => Some(url.clone()),
                    Some(url) => fetched.get(url.as_str()).cloned(),
                    None => None,
                }
                .or_else(|| fetched.get(NO_ICON).cloned())?;
                Some((folder, data))
            })
            .collect()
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

/// A game icon from Blizzard's icon server, as a data URL, kept in `kept` after the first fetch.
fn game_icon(kept: &Path, url: &str) -> Option<String> {
    // The file name the URL ends with ("inv_box_01.jpg"), never a path.
    let name = url.rsplit('/').next().filter(|n| !n.is_empty() && !n.contains(['\\', ':']) && *n != "..")?;
    let file = kept.join(name);
    let bytes = match fs::read(&file) {
        Ok(bytes) => bytes,
        Err(_) => {
            let response = hearthsync_net::http::agent().get(url).call().ok()?;
            if response.status() != 200 {
                return None;
            }
            let bytes = response.into_body().read_to_vec().ok()?;
            let _ = fs::create_dir_all(kept).and_then(|_| fs::write(&file, &bytes));
            bytes
        }
    };
    Some(format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}
