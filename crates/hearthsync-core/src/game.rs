//! The game install on disk: flavour folders, addon folders, and whether WoW is running.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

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
    // A listing cut short fails, rather than dropping addons that would then count as uninstalled.
    let mut out: Vec<String> = fs::read_dir(dir)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|e| e.path().is_dir() && !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        // A folder another computer couldn't hold as it's named isn't an addon HearthSync can sync.
        .filter(|name| crate::pieces::portable(name))
        .collect();
    out.sort();
    Ok(out)
}

/// Whether a WoW client from this flavour folder is running. The game only writes SavedVariables when the
/// player logs out or exits, so nothing is read or replaced while it runs.
pub fn wow_running(flavour_dir: &Path) -> bool {
    let dir = fs::canonicalize(flavour_dir).unwrap_or_else(|_| flavour_dir.to_path_buf());
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    // If the process list can't be read, assume the game is running: waiting is safe, overwriting isn't.
    let Some(mut programs) = running.programs() else { return true };
    programs.any(|exe| exe.starts_with(&dir))
}

/// The programs running now, shared by every check (every client, every few seconds): the list is refreshed at
/// most once a second, and a program's path is looked up once in its life rather than on every check.
struct Running {
    sys: Option<sysinfo::System>,
    /// Each process's program (its canonical path), by process id and start time (ids get reused).
    programs: HashMap<(sysinfo::Pid, u64), Option<PathBuf>>,
    refreshed: Option<Instant>,
}

static RUNNING: LazyLock<Mutex<Running>> =
    LazyLock::new(|| Mutex::new(Running { sys: None, programs: HashMap::new(), refreshed: None }));

impl Running {
    fn programs(&mut self) -> Option<impl Iterator<Item = &PathBuf>> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        if self.sys.is_none() {
            self.sys = Some(System::new().ok()?);
        }
        let sys = self.sys.as_mut()?;
        if self.refreshed.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
            );
            let live: HashMap<(sysinfo::Pid, u64), &sysinfo::Process> =
                sys.processes().iter().map(|(pid, p)| ((*pid, p.start_time()), p)).collect();
            self.programs.retain(|key, _| live.contains_key(key));
            for (key, process) in live {
                self.programs.entry(key).or_insert_with(|| process.exe().and_then(|exe| fs::canonicalize(exe).ok()));
            }
            self.refreshed = Some(Instant::now());
        }
        Some(self.programs.values().flatten())
    }
}
