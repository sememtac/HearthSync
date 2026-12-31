//! Whether WoW runs, as Linux sees a program run by Wine: its command line shows its Windows path.
#![cfg(target_os = "linux")]

use hearthsync_core::game;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Whether the check says `want` within a few seconds (it reads the process list at most once a second).
fn settles(dir: &Path, want: bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if game::wow_running(dir) == want {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn a_program_showing_wows_windows_path_counts_as_wow_running() {
    // A stand-in Wine folder, where drive C is `drive_c`.
    let root = tempfile::tempdir().unwrap();
    let retail = root.path().join("drive_c/Program Files (x86)/World of Warcraft/_retail_");
    let classic = retail.with_file_name("_classic_");
    std::fs::create_dir_all(&retail).unwrap();
    std::fs::create_dir_all(&classic).unwrap();
    assert!(settles(&retail, false));
    // Started from elsewhere, as Battle.net may: only its command line tells.
    let mut wow = Command::new("sleep")
        .arg0(r"C:\Program Files (x86)\World of Warcraft\_retail_\Wow.exe")
        .arg("30")
        .current_dir(root.path())
        .spawn()
        .unwrap();
    let running = settles(&retail, true);
    let beside = settles(&classic, false);
    wow.kill().unwrap();
    wow.wait().unwrap();
    assert!(running, "the stand-in WoW did not count as running");
    assert!(beside, "the client beside it counted as running");
    assert!(settles(&retail, false), "WoW still counted as running once it quit");
}

#[test]
fn of_two_addon_folders_named_alike_but_for_case_only_the_first_is_an_addon() {
    let root = tempfile::tempdir().unwrap();
    for name in ["WeakAuras", "weakauras", "Details"] {
        std::fs::create_dir_all(root.path().join("Interface/AddOns").join(name)).unwrap();
    }
    assert_eq!(game::addon_folders(root.path()).unwrap(), ["Details", "WeakAuras"]);
}

/// The real thing: CI (ci.yml) runs a stand-in Wow.exe under Wine, and names its flavour folder and its process.
/// It counts as running, a client beside it doesn't, and once it is ended the game counts as closed.
#[test]
#[ignore = "needs Wine running a stand-in Wow.exe (ci.yml)"]
fn a_wow_run_by_wine_counts_as_running() {
    let retail = PathBuf::from(std::env::var_os("HEARTHSYNC_WINE_FLAVOUR").expect("HEARTHSYNC_WINE_FLAVOUR"));
    let pid = std::env::var("HEARTHSYNC_WINE_PID").expect("HEARTHSYNC_WINE_PID");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !game::wow_running(&retail) {
        assert!(Instant::now() < deadline, "WoW run by Wine did not count as running");
        std::thread::sleep(Duration::from_secs(1));
    }
    let classic = retail.with_file_name("_classic_");
    std::fs::create_dir_all(classic.join("WTF")).unwrap();
    assert!(!game::wow_running(&classic), "the client beside it counted as running");
    assert!(Command::new("kill").arg(&pid).status().unwrap().success(), "the stand-in WoW ({pid}) was not running");
    assert!(settles(&retail, false), "WoW run by Wine still counted as running once it was ended");
}
