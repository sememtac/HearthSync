//! The Linux autostart entry. The autostart plugin writes its XDG entry (`~/.config/autostart/<name>.desktop`) in
//! place, so a crash while it's written can leave it empty or cut short: it still reads as on (the file is there) while
//! nothing starts. One naming another path (an AppImage moved since) starts nothing either.

use tauri::AppHandle;
use tauri_plugin_autostart::ManagerExt;

/// Writes the autostart entry again where it's on but wouldn't start this copy. Installed builds only: a development
/// build never turns autostart on, nor points it at itself.
pub fn repair(app: &AppHandle) {
    if cfg!(debug_assertions) || !cfg!(target_os = "linux") {
        return;
    }
    let autolaunch = app.autolaunch();
    if !autolaunch.is_enabled().unwrap_or(false) {
        return;
    }
    let Some(home) = std::env::var_os("HOME") else { return };
    let entry = std::path::Path::new(&home).join(".config").join("autostart").join(format!("{}.desktop", app.package_info().name));
    // What the plugin starts: the AppImage where this runs as one, else this program.
    let path = std::env::var("APPIMAGE").ok().or_else(|| std::env::current_exe().ok().map(|p| p.display().to_string()));
    if !std::fs::read_to_string(&entry).is_ok_and(|text| sound(&text, path.as_deref())) {
        let _ = autolaunch.disable();
        let _ = autolaunch.enable();
    }
}

/// Whether an autostart entry is whole, as the plugin writes it (`[Desktop Entry]` first, `Terminal=false` last), and
/// starts `path` where that's known.
fn sound(text: &str, path: Option<&str>) -> bool {
    text.starts_with("[Desktop Entry]")
        && text.trim_end().ends_with("Terminal=false")
        && text.lines().any(|line| line.starts_with("Exec=") && path.is_none_or(|p| line.contains(p)))
}

#[cfg(test)]
mod tests {
    use super::sound;

    /// As the plugin writes it (auto-launch 0.6).
    const ENTRY: &str = "[Desktop Entry]\nType=Application\nVersion=1.0\nName=HearthSync\nComment=HearthSync startup script\n\
                         Exec=/home/me/Apps/HearthSync.AppImage \nStartupNotify=false\nTerminal=false";

    #[test]
    fn an_entry_left_empty_cut_short_or_naming_another_path_is_written_again() {
        let here = Some("/home/me/Apps/HearthSync.AppImage");
        assert!(sound(ENTRY, here));
        assert!(sound(ENTRY, None));
        assert!(sound(&format!("{ENTRY}\n"), here));
        assert!(!sound("", here), "left empty");
        assert!(!sound(&ENTRY[..ENTRY.len() - 20], here), "cut short");
        assert!(!sound(&ENTRY.replace("Exec=", "Exex="), here));
        assert!(!sound(ENTRY, Some("/home/me/Downloads/HearthSync.AppImage")), "the AppImage moved");
    }
}
