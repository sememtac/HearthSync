//! The game install on disk: flavour folders, addon folders, and whether WoW is running.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Where World of Warcraft may be installed: folders holding `_retail_`, `_classic_` and so on. On Windows
/// the Battle.net installer records it in the uninstall list; otherwise the default location. The user can
/// point the app anywhere else.
pub fn default_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_LOCAL_MACHINE;
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        for path in [
            r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        ] {
            let Ok(list) = hklm.open_subkey(path) else { continue };
            for name in list.enum_keys().filter_map(|k| k.ok()) {
                let Ok(app) = list.open_subkey(&name) else { continue };
                let display: String = app.get_value("DisplayName").unwrap_or_default();
                let location = PathBuf::from(app.get_value::<String, _>("InstallLocation").unwrap_or_default());
                if display.starts_with("World of Warcraft") && !location.as_os_str().is_empty() && !out.contains(&location)
                {
                    out.push(location);
                }
            }
        }
        out.push(PathBuf::from(r"C:\Program Files (x86)\World of Warcraft"));
    }
    #[cfg(not(windows))]
    out.push(PathBuf::from("/Applications/World of Warcraft"));
    out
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

/// The game version of a flavour folder without its build number, e.g. "1.60.1" for Forever 1.60.1.71619.
/// Each flavour's `.flavor.info` names its product (wowf, wow_classic_era...) and the install's `.build.info`
/// lists each product's version. Syncs are kept per game version.
pub fn client_version(flavour_dir: &Path) -> Option<String> {
    let table = |text: &str| -> Vec<std::collections::HashMap<String, String>> {
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header: Vec<String> = lines.next().unwrap_or("").split('|').map(|h| h.split('!').next().unwrap_or("").to_string()).collect();
        lines.map(|l| header.iter().cloned().zip(l.split('|').map(str::to_string)).collect()).collect()
    };
    let flavor = fs::read_to_string(flavour_dir.join(".flavor.info")).ok()?;
    let product = table(&flavor).into_iter().next()?.get("Product Flavor")?.trim().to_string();
    let build = fs::read_to_string(flavour_dir.parent()?.join(".build.info")).ok()?;
    let row = table(&build).into_iter().find(|r| r.get("Product").map(|p| p.trim()) == Some(product.as_str()))?;
    let version = row.get("Version")?.trim();
    let parts: Vec<&str> = version.split('.').collect();
    let short = if parts.len() > 3 { parts[..3].join(".") } else { version.to_string() };
    (!short.is_empty()).then_some(short)
}
