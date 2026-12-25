//! The game install on disk: flavour folders, addon folders, and whether WoW is running.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Default install roots; the user can point the app anywhere else.
pub fn default_roots() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        vec![PathBuf::from("/Applications/World of Warcraft")]
    } else {
        vec![PathBuf::from(r"C:\Program Files (x86)\World of Warcraft")]
    }
}

/// Flavour folders (`_retail_`, `_classic_era_`, `_forever_`...) under an install root that have a WTF folder.
pub fn flavours(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root).with_context(|| format!("reading {}", root.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.len() > 2 && name.starts_with('_') && name.ends_with('_') && entry.path().join("WTF").is_dir() {
            out.push((name, entry.path()));
        }
    }
    out.sort();
    Ok(out)
}

pub fn addon_folders(flavour_dir: &Path) -> Result<Vec<String>> {
    let dir = flavour_dir.join("Interface").join("AddOns");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out: Vec<String> = fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    Ok(out)
}

/// Whether a WoW client from this flavour folder is running. The game only writes SavedVariables when the
/// player logs out or exits, so nothing is read or replaced while it runs.
pub fn wow_running(flavour_dir: &Path) -> bool {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    // If the process list can't be read, assume the game is running: waiting is safe, overwriting isn't.
    let Ok(mut sys) = System::new() else { return true };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    let dir = fs::canonicalize(flavour_dir).unwrap_or_else(|_| flavour_dir.to_path_buf());
    sys.processes().values().any(|p| {
        p.exe()
            .and_then(|exe| fs::canonicalize(exe).ok())
            .is_some_and(|exe| exe.starts_with(&dir))
    })
}
