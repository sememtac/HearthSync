//! The game install on disk: flavour folders, addon folders, and whether WoW is running.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Where World of Warcraft may be installed: folders holding `_retail_`, `_classic_` and so on. On Windows
/// the Battle.net installer records it in the uninstall list; on the Mac it's the default location; on Linux,
/// Battle.net's default inside the usual Wine folders. The user can point the app anywhere else.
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
    #[cfg(target_os = "macos")]
    out.push(PathBuf::from("/Applications/World of Warcraft"));
    #[cfg(target_os = "linux")]
    if let Some(home) = std::env::var_os("HOME") {
        out.extend(wine_roots(Path::new(&home)));
    }
    out
}

/// WoW on Linux runs under Wine or Proton, installed by Battle.net in a Wine folder (a prefix): Wine's own, one of
/// Lutris' (a folder per game under ~/Games, or wherever its game settings say), Steam's for Proton (a folder per
/// game; a non-Steam game's sits in the main library), or one of Bottles'. Only these usual places are looked in.
#[cfg(target_os = "linux")]
fn wine_roots(home: &Path) -> Vec<PathBuf> {
    let subfolders = |dir: PathBuf| -> Vec<PathBuf> {
        fs::read_dir(dir).map(|entries| entries.filter_map(|e| e.ok()).map(|e| e.path()).collect()).unwrap_or_default()
    };
    let xdg = |var: &str, default: &str| {
        std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(default))
    };
    let (data, config) = (xdg("XDG_DATA_HOME", ".local/share"), xdg("XDG_CONFIG_HOME", ".config"));
    let mut prefixes = vec![home.join(".wine")];
    prefixes.extend(subfolders(home.join("Games")));
    // A Lutris game's settings name its prefix on a line `prefix: /path`.
    for games in [data.join("lutris/games"), config.join("lutris/games")] {
        for settings in subfolders(games) {
            let text = fs::read_to_string(settings).unwrap_or_default();
            let named = text.lines().filter_map(|line| line.trim().strip_prefix("prefix:"));
            prefixes.extend(named.map(|path| PathBuf::from(path.trim().trim_matches(['"', '\'']))));
        }
    }
    let flatpak_steam = home.join(".var/app/com.valvesoftware.Steam");
    for steam in [data.join("Steam"), home.join(".steam/steam"), flatpak_steam.join(".local/share/Steam"), flatpak_steam.join("data/Steam")] {
        prefixes.extend(subfolders(steam.join("steamapps/compatdata")).into_iter().map(|game| game.join("pfx")));
    }
    for bottles in [data.join("bottles/bottles"), home.join(".var/app/com.usebottles.bottles/data/bottles/bottles")] {
        prefixes.extend(subfolders(bottles));
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for root in prefixes.into_iter().map(|prefix| prefix.join("drive_c/Program Files (x86)/World of Warcraft")) {
        // The same Steam folder is reached by two of those paths.
        if let Ok(real) = fs::canonicalize(&root)
            && real.is_dir()
            && !out.contains(&real)
        {
            out.push(real);
        }
    }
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
    // Nor is the second of two folders whose names differ only in case (Linux holds both): Windows and most Macs
    // would put them in one folder.
    let mut seen = std::collections::HashSet::new();
    out.retain(|name| seen.insert(name.to_lowercase()));
    Ok(out)
}

/// Whether a WoW client from this flavour folder is running. The game only writes SavedVariables when the
/// player logs out or exits, so nothing is read or replaced while it runs.
pub fn wow_running(flavour_dir: &Path) -> bool {
    running_from(flavour_dir, false)
}

/// `wow_running` by the programs running this instant, not the list read up to a second ago: for just before a
/// download changes something, when the game may have started a moment earlier.
pub fn wow_running_now(flavour_dir: &Path) -> bool {
    running_from(flavour_dir, true)
}

fn running_from(flavour_dir: &Path, now: bool) -> bool {
    // Waiting is safe, overwriting isn't: when not every program can be seen, the game may be among the unseen.
    #[cfg(target_os = "linux")]
    if !*SEES_EVERY_PROGRAM {
        return true;
    }
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).has_client(flavour_dir, now)
}

/// Linux: whether HearthSync sees every program running. In a container with its own process namespace (a sandbox,
/// a Flatpak) it sees only the programs inside, and WoW outside would look closed. The first namespace has a fixed
/// number (the kernel's PROC_PID_INIT_INO); without namespaces at all, there is only one view. A /proc mounted to
/// show only the programs one may trace (`hidepid=4`) can leave WoW out too. (No /proc at all shows nothing, not
/// even HearthSync itself: `Running::programs` checks for that.)
#[cfg(target_os = "linux")]
static SEES_EVERY_PROGRAM: LazyLock<bool> = LazyLock::new(|| {
    let first_namespace = match fs::read_link("/proc/self/ns/pid") {
        Ok(namespace) => namespace == Path::new("pid:[4026531836]"),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let traced_only =
        mounts.lines().any(|line| line.contains(" - proc ") && (line.contains("hidepid=4") || line.contains("hidepid=ptraceable")));
    first_namespace && !traced_only
});

/// What a running program shows of where it runs from.
#[derive(Debug, Default)]
struct Program {
    /// Its program file, canonical.
    exe: Option<PathBuf>,
    /// Linux only: the first word of its command line, the folder it works in, and its name (`Wow.exe` under Wine).
    cmd: Option<String>,
    cwd: Option<PathBuf>,
    name: Option<String>,
}

/// Whether a program runs from a flavour folder: its program file is in it, on Windows and the Mac. A Windows
/// program run by Wine or Proton, as WoW is on Linux, has Wine for its program file; its command line starts with
/// its Windows path instead ("C:\Program Files (x86)\World of Warcraft\_retail_\Wow.exe"). That path's folders, up
/// to the flavour folder, must end the flavour folder's own path, in any case: no need to know which Wine folder
/// holds drive C, and two installs that end alike both count, which only waits more. A drive mapped elsewhere, or a
/// link on the way (even one in the flavour folder's place), can show the same install under other folders
/// ("D:\Games\WoW\RetailLink"), so a WoW client the path doesn't place counts too, unless the folder holding it is
/// another flavour's ("_classic_" for "_retail_"). A program started by name alone works in its own folder. A WoW
/// client that can't be told apart that way (its command line unreadable, a bare name working elsewhere, or Wine's
/// own Linux path in place of its Windows one) counts for every flavour folder.
fn runs_from(program: &Program, flavour_dir: &Path) -> bool {
    if program.exe.as_deref().is_some_and(|exe| exe.starts_with(flavour_dir)) {
        return true;
    }
    let Some(cmd) = program.cmd.as_deref() else { return named_like_wow(program) };
    if cmd.starts_with('/') {
        // A Linux path names the program file, unless it's Wine's ("/usr/bin/wine64-preloader"): then only the
        // program's own name tells, and not where it runs from.
        let place = fs::canonicalize(cmd).unwrap_or_else(|_| PathBuf::from(cmd));
        return place.starts_with(flavour_dir) || (!wow_named(cmd) && program.name.as_deref().is_some_and(wow_named));
    }
    let windows = cmd.replace('\\', "/").to_lowercase();
    let Some((folder, _)) = windows.rsplit_once('/') else {
        let cwd = program.cwd.as_deref().map(|cwd| fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf()));
        return cwd.is_some_and(|cwd| cwd.starts_with(flavour_dir)) || named_like_wow(program);
    };
    // Without its drive: "/program files (x86)/world of warcraft/_retail_".
    let folder = folder.split_once(':').map_or(folder, |(_, rest)| rest);
    let dir = flavour_dir.to_string_lossy().replace('\\', "/").to_lowercase();
    let Some(name) = dir.trim_end_matches('/').rsplit('/').next().filter(|n| !n.is_empty()) else { return false };
    let name = format!("/{name}");
    let placed = folder.match_indices(&name).any(|(at, _)| {
        let (upto, below) = folder.split_at(at + name.len());
        (below.is_empty() || below.starts_with('/')) && dir.trim_end_matches('/').ends_with(upto)
    });
    // Flavour folders are named "_retail_", "_classic_"... (`flavours`).
    let holder = folder.rsplit('/').next().unwrap_or_default();
    let other_flavour = holder.len() > 2 && holder.starts_with('_') && holder.ends_with('_') && name[1..] != *holder;
    placed || (named_like_wow(program) && !other_flavour)
}

/// Whether a program is named like a WoW client (Wow.exe, WowClassic.exe, WowT.exe...), by its command line or its
/// own name.
fn named_like_wow(program: &Program) -> bool {
    [program.cmd.as_deref(), program.name.as_deref()].into_iter().flatten().any(wow_named)
}

/// Whether a path or name ends in a WoW client's file name.
fn wow_named(named: &str) -> bool {
    let file = named.rsplit(['\\', '/']).next().unwrap_or(named).to_lowercase();
    file.starts_with("wow") && file.ends_with(".exe")
}

/// The programs running now, shared by every check (every client, every few seconds): the list is refreshed at
/// most once a second, and what a program shows is looked up once in its life rather than on every check.
struct Running {
    sys: Option<sysinfo::System>,
    /// Each process's program, by process id and start time (ids get reused).
    programs: HashMap<(sysinfo::Pid, u64), Program>,
    refreshed: Option<Instant>,
}

static RUNNING: LazyLock<Mutex<Running>> =
    LazyLock::new(|| Mutex::new(Running { sys: None, programs: HashMap::new(), refreshed: None }));

impl Running {
    /// Whether a program from this flavour folder runs (`runs_from`): by the list read up to a second ago, or by the
    /// programs running this instant (`now`). A list that can't be read counts as one that holds it.
    fn has_client(&mut self, flavour_dir: &Path, now: bool) -> bool {
        let real = fs::canonicalize(flavour_dir).unwrap_or_else(|_| flavour_dir.to_path_buf());
        if now {
            self.refreshed = None;
        }
        let Some(mut programs) = self.programs() else { return true };
        programs.any(|program| runs_from(program, &real) || runs_from(program, flavour_dir))
    }

    fn programs(&mut self) -> Option<impl Iterator<Item = &Program>> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        if self.sys.is_none() {
            self.sys = Some(System::new().ok()?);
        }
        let sys = self.sys.as_mut()?;
        if self.refreshed.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            // Linux also needs each program's command line, working folder and name (`runs_from`), read anew every
            // time: Wine rewrites a program's command line to its Windows one just after starting it. Not each of its
            // threads, which Linux would list too: a program's command line is the same for all of them.
            let linux = cfg!(target_os = "linux");
            let mut kind = ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet);
            if linux {
                kind = kind.without_tasks().with_cmd(UpdateKind::Always).with_cwd(UpdateKind::Always);
            }
            sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
            // A list that doesn't hold HearthSync itself isn't the list of programs running: as good as unreadable.
            if !sys.processes().contains_key(&sysinfo::Pid::from_u32(std::process::id())) {
                return None;
            }
            let live: HashMap<(sysinfo::Pid, u64), &sysinfo::Process> =
                sys.processes().iter().map(|(pid, p)| ((*pid, p.start_time()), p)).collect();
            self.programs.retain(|key, _| live.contains_key(key));
            for (key, process) in live {
                let program = self.programs.entry(key).or_insert_with(|| Program {
                    exe: process.exe().and_then(|exe| fs::canonicalize(exe).ok()),
                    ..Program::default()
                });
                if linux {
                    program.cmd = process.cmd().first().map(|word| word.to_string_lossy().into_owned());
                    program.cwd = process.cwd().map(Path::to_path_buf);
                    program.name = Some(process.name().to_string_lossy().into_owned());
                }
            }
            self.refreshed = Some(Instant::now());
        }
        Some(self.programs.values())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program run by Wine, as Linux shows it.
    fn wine(cmd: &str) -> Program {
        Program { exe: Some(PathBuf::from("/usr/bin/wine64-preloader")), cmd: Some(cmd.into()), ..Program::default() }
    }

    #[test]
    fn a_wow_run_by_wine_is_told_by_its_windows_path() {
        let retail = Path::new("/home/me/Games/battlenet/drive_c/Program Files (x86)/World of Warcraft/_retail_");
        let classic = retail.with_file_name("_classic_");
        let wow = wine(r"C:\Program Files (x86)\World of Warcraft\_retail_\Wow.exe");
        assert!(runs_from(&wow, retail));
        assert!(!runs_from(&wow, &classic));
        // In any case, from any drive (Proton's Z: is the whole Linux tree), and below the flavour folder too.
        assert!(runs_from(&wine(r"c:\program files (x86)\world of warcraft\_RETAIL_\WOW.EXE"), retail));
        let z = r"Z:\home\me\Games\battlenet\drive_c\Program Files (x86)\World of Warcraft\_retail_\Wow.exe";
        assert!(runs_from(&wine(z), retail));
        assert!(runs_from(&wine(r"D:\World of Warcraft\_retail_\Utils\WowVoiceProxy.exe"), retail));
        // Battle.net, Wine's own programs, and folders that only look alike are not the game.
        assert!(!runs_from(&wine(r"C:\Program Files (x86)\Battle.net\Battle.net.exe"), retail));
        assert!(!runs_from(&wine(r"C:\windows\system32\services.exe"), retail));
        assert!(!runs_from(&wine(r"C:\Program Files (x86)\Other\_retail_\Launcher.exe"), retail));
        assert!(!runs_from(&wine(r"C:\Program Files (x86)\World of Warcraft\_retail_old\Launcher.exe"), retail));
        assert!(!runs_from(&wine("/usr/bin/wine64"), retail));
    }

    #[test]
    fn a_wow_client_shown_under_other_folders_counts_unless_its_flavour_differs() {
        // A drive mapped elsewhere, or a link on the way, shows the same install under other folders.
        let retail = Path::new("/home/me/Games/battlenet/drive_c/Program Files (x86)/World of Warcraft/_retail_");
        assert!(runs_from(&wine(r"D:\Games\WoW\_retail_\Wow.exe"), retail));
        assert!(runs_from(&wine(r"C:\Program Files (x86)\Other\_retail_\Wow.exe"), retail));
        assert!(runs_from(&wine(r"E:\Wow.exe"), retail), "a drive mapped to the flavour folder itself");
        assert!(runs_from(&wine(r"D:\Games\WoW\RetailLink\Wow.exe"), retail), "a link in the flavour folder's place");
        assert!(runs_from(&wine(r"D:\Games\WoW\_retail_old\Wow.exe"), retail));
        // Another flavour's client is told apart by its folder, wherever it shows.
        assert!(!runs_from(&wine(r"D:\Games\WoW\_classic_\WowClassic.exe"), retail));
        assert!(!runs_from(&wine(r"C:\Program Files (x86)\World of Warcraft\_classic_era_\WowClassic.exe"), retail));
    }

    #[test]
    fn a_look_by_the_programs_running_now_sees_one_the_last_list_missed() {
        // This test program runs from its own folder: a client's, as far as the look can tell.
        let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        // A list read a moment ago that holds nothing, as if read before the program started.
        let mut running = Running { sys: None, programs: HashMap::new(), refreshed: Some(Instant::now()) };
        assert!(!running.has_client(&dir, false), "by the list read a moment ago");
        assert!(running.has_client(&dir, true), "by the programs running now");
    }

    #[test]
    fn a_program_started_by_name_alone_is_told_by_its_working_folder() {
        let root = tempfile::tempdir().unwrap();
        let retail = root.path().join("_retail_");
        fs::create_dir_all(&retail).unwrap();
        let real = fs::canonicalize(&retail).unwrap();
        let elsewhere = Some(root.path().to_path_buf());
        let launcher = Program { cmd: Some("Battle.net.exe".into()), cwd: Some(retail.clone()), ..Program::default() };
        assert!(runs_from(&launcher, &real), "a program working in the flavour folder");
        assert!(!runs_from(&Program { cwd: elsewhere.clone(), ..launcher }, &real));
        // A WoW client working elsewhere may be any flavour's: it counts for each.
        let wow = Program { cmd: Some("Wow.exe".into()), cwd: elsewhere, ..Program::default() };
        assert!(runs_from(&wow, &real));
    }

    #[test]
    fn a_wow_client_whose_command_line_cannot_be_read_counts_for_every_flavour() {
        let retail = Path::new("/home/me/.wine/drive_c/Program Files (x86)/World of Warcraft/_retail_");
        let unread = |name: &str| Program { exe: None, cmd: None, cwd: None, name: Some(name.into()) };
        assert!(runs_from(&unread("Wow.exe"), retail));
        assert!(runs_from(&unread("WowClassic.exe"), retail));
        assert!(!runs_from(&unread("kworker/0:1"), retail));
        assert!(!runs_from(&unread("Battle.net.exe"), retail));
        // Once its Windows path shows it belongs to another flavour, it no longer counts here.
        let placed = Program { name: Some("WowClassic.exe".into()), ..wine(r"C:\Games\Other\_classic_\WowClassic.exe") };
        assert!(!runs_from(&placed, retail));
    }

    #[test]
    fn a_wow_client_showing_wines_own_path_counts_for_every_flavour() {
        let retail = Path::new("/home/me/.wine/drive_c/Program Files (x86)/World of Warcraft/_retail_");
        let shown = |cmd: &str, name: &str| Program { name: Some(name.into()), ..wine(cmd) };
        assert!(runs_from(&shown("/usr/bin/wine64-preloader", "Wow.exe"), retail));
        assert!(runs_from(&shown("/usr/bin/wine64-preloader", "WowClassic.exe"), retail));
        assert!(!runs_from(&shown("/usr/bin/wine64-preloader", "Battle.net.exe"), retail));
        // A Linux path to a WoW client's own file places it.
        let classic = retail.with_file_name("_classic_");
        let own = shown(&classic.join("WowClassic.exe").to_string_lossy(), "WowClassic.exe");
        assert!(runs_from(&own, &classic));
        assert!(!runs_from(&own, retail));
    }

    #[test]
    fn a_program_file_in_the_flavour_folder_is_the_game() {
        let retail = Path::new("/Applications/World of Warcraft/_retail_");
        let wow = Program { exe: Some(retail.join("World of Warcraft.app/Contents/MacOS/World of Warcraft")), ..Program::default() };
        assert!(runs_from(&wow, retail));
        assert!(!runs_from(&wow, &retail.with_file_name("_classic_")));
    }
}
