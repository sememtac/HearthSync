//! The game install on disk: flavour folders, what gets synced, and whether WoW is running.

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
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

/// Files a client writes beside the real ones (WoW's backups, Finder's metadata). Never synced.
fn skipped(name: &str) -> bool {
    name.ends_with(".bak") || name.ends_with(".old") || name == ".DS_Store" || name.starts_with("._")
}

fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let child = format!("{rel}/{name}");
        if path.is_dir() {
            walk(&path, &child, out)?;
        } else if !skipped(&name) {
            out.push((child, path));
        }
    }
    Ok(())
}

/// What one sync carries: WTF/Account (every addon's settings, each character's enabled-addons list) and
/// the chosen AddOns folders. Config.wtf stays on each machine: it holds that machine's graphics settings.
/// Paths are relative to the flavour folder, with forward slashes, sorted.
pub fn collect(flavour_dir: &Path, addons: &[String]) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    let account = flavour_dir.join("WTF").join("Account");
    if account.is_dir() {
        walk(&account, "WTF/Account", &mut out)?;
    }
    for name in addons {
        let dir = flavour_dir.join("Interface").join("AddOns").join(name);
        if dir.is_dir() {
            walk(&dir, &format!("Interface/AddOns/{name}"), &mut out)?;
        }
    }
    out.sort();
    Ok(out)
}

/// One hash over every collected path and its contents: equal hashes mean nothing changed.
pub fn content_hash(files: &[(String, PathBuf)]) -> Result<String> {
    let mut all = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    for (rel, path) in files {
        let mut one = Sha256::new();
        let mut f = fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            one.update(&buf[..n]);
        }
        all.update(rel.as_bytes());
        all.update([0]);
        all.update(hex::encode(one.finalize()).as_bytes());
        all.update([b'\n']);
    }
    Ok(hex::encode(all.finalize()))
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
