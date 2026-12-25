//! Which AddOns folders the CurseForge app manages. CurseForge (and its own Sync) brings those to every
//! machine, so the default selection is everything else: local builds and hand installs.

use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Instance {
    install_path: String,
    #[serde(default)]
    installed_addons: Vec<Addon>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Addon {
    installed_file: Option<InstalledFile>,
}

#[derive(Deserialize)]
struct InstalledFile {
    #[serde(default)]
    modules: Vec<Module>,
}

#[derive(Deserialize)]
struct Module {
    foldername: String,
}

/// Where the CurseForge app keeps its WoW instances. The macOS path is unverified.
pub fn instances_file() -> Option<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/CurseForge"))
    } else {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("CurseForge"))
    }?;
    Some(base.join("agent").join("GameInstances").join("AddonGameInstance.json"))
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches(['/', '\\']).replace('\\', "/").to_lowercase();
    norm(a) == norm(b)
}

/// Folders CurseForge manages for this flavour folder; None when the app isn't installed or doesn't know it.
pub fn managed_folders(instances: &Path, flavour_dir: &Path) -> Option<BTreeSet<String>> {
    let text = std::fs::read_to_string(instances).ok()?;
    let list: Vec<Instance> = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let instance = list.into_iter().find(|i| same_dir(Path::new(&i.install_path), flavour_dir))?;
    Some(
        instance
            .installed_addons
            .into_iter()
            .filter_map(|a| a.installed_file)
            .flat_map(|f| f.modules)
            .map(|m| m.foldername)
            .collect(),
    )
}

/// The default addon selection: every folder CurseForge doesn't manage. Without CurseForge, nothing is
/// preselected and the user picks.
pub fn unmanaged(all: &[String], managed: Option<&BTreeSet<String>>) -> Vec<String> {
    match managed {
        Some(m) => all.iter().filter(|f| !m.contains(*f)).cloned().collect(),
        None => Vec::new(),
    }
}
