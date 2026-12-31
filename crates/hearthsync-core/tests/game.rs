//! Whether WoW runs, as Linux sees a program run by Wine: its command line shows its Windows path.
#![cfg(target_os = "linux")]

use hearthsync_core::{game, pieces};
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

/// WoW started while a piece downloaded: putting it in changes nothing, keeps no copy of what's there, and leaves no
/// half-unpacked folder; once WoW quits, it goes in.
#[test]
fn a_download_changes_nothing_once_wow_has_started() {
    // A flavour folder of its own: a WoW client counts for every flavour folder of its folder's name, so another
    // test's stand-in would count here too.
    let root = tempfile::tempdir().unwrap();
    let retail = root.path().join("drive_c/Games/Second WoW/_ptr_");
    let theirs = root.path().join("theirs");
    let files = ["WTF/Account/ME/SavedVariables/Foo.lua", "Interface/AddOns/Foo/Foo.lua"];
    for (dir, text) in [(&retail, "mine"), (&theirs, "theirs")] {
        for file in files {
            std::fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
            std::fs::write(dir.join(file), text).unwrap();
        }
    }
    let keys = [pieces::SETTINGS.to_string(), pieces::addon_key("Foo")];
    let piece = |key: &str| {
        let zip = root.path().join(format!("{}.zip", key.replace(':', "_")));
        pieces::build(&theirs, key, &zip).unwrap();
        zip
    };
    let backup = root.path().join("backup.zip");
    let mut wow = Command::new("sleep")
        .arg0(r"C:\Games\Second WoW\_ptr_\Wow.exe")
        .arg("30")
        .current_dir(root.path())
        .spawn()
        .unwrap();
    let running = settles(&retail, true);
    let applied: Vec<_> = keys.iter().map(|key| pieces::apply(&piece(key), &retail, key, &backup)).collect();
    wow.kill().unwrap();
    wow.wait().unwrap();
    assert!(running, "the stand-in WoW did not count as running");
    for result in applied {
        let err = result.unwrap_err();
        assert!(err.is::<pieces::GameStarted>(), "{err:#}");
    }
    for file in files {
        assert_eq!(std::fs::read_to_string(retail.join(file)).unwrap(), "mine", "{file}");
    }
    assert!(!backup.exists(), "a copy was kept of what didn't change");
    let addons: Vec<String> =
        std::fs::read_dir(retail.join("Interface/AddOns")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(addons, ["Foo"]);
    assert!(settles(&retail, false));
    for key in &keys {
        pieces::apply(&piece(key), &retail, key, &backup).unwrap();
    }
    for file in files {
        assert_eq!(std::fs::read_to_string(retail.join(file)).unwrap(), "theirs", "{file}");
    }
}

/// The look just before a change reads the programs running then, not the list read a moment before (at most a second
/// old): a WoW started since is seen.
#[test]
fn a_download_sees_wow_started_since_the_last_look() {
    let root = tempfile::tempdir().unwrap();
    let retail = root.path().join("drive_c/Games/Third WoW/_beta_");
    let theirs = root.path().join("theirs");
    let sv = "WTF/Account/ME/SavedVariables/Foo.lua";
    for (dir, text) in [(&retail, "mine"), (&theirs, "theirs")] {
        std::fs::create_dir_all(dir.join(sv).parent().unwrap()).unwrap();
        std::fs::write(dir.join(sv), text).unwrap();
    }
    let piece = root.path().join("settings.zip");
    pieces::build(&theirs, pieces::SETTINGS, &piece).unwrap();
    assert!(!game::wow_running_now(&retail));
    let mut wow = Command::new("sleep").arg0(r"C:\Games\Third WoW\_beta_\Wow.exe").arg("30").current_dir(root.path()).spawn().unwrap();
    let applied = pieces::apply(&piece, &retail, pieces::SETTINGS, &root.path().join("backup.zip"));
    wow.kill().unwrap();
    wow.wait().unwrap();
    let err = applied.unwrap_err();
    assert!(err.is::<pieces::GameStarted>(), "{err:#}");
    assert_eq!(std::fs::read_to_string(retail.join(sv)).unwrap(), "mine");
}

/// A swap a crash interrupted (the old folder moved aside, the new one not in place yet) isn't finished while WoW runs.
#[test]
fn an_interrupted_swap_is_left_while_wow_runs() {
    let root = tempfile::tempdir().unwrap();
    let retail = root.path().join("drive_c/Games/Fourth WoW/_xptr_");
    let aside = retail.join("Interface/AddOns/.hearthsync-old-Foo");
    std::fs::create_dir_all(&aside).unwrap();
    std::fs::write(aside.join("Foo.lua"), "mine").unwrap();
    let theirs = root.path().join("theirs");
    std::fs::create_dir_all(theirs.join("Interface/AddOns/Foo")).unwrap();
    std::fs::write(theirs.join("Interface/AddOns/Foo/Foo.lua"), "theirs").unwrap();
    let key = pieces::addon_key("Foo");
    let piece = root.path().join("foo.zip");
    pieces::build(&theirs, &key, &piece).unwrap();
    let mut wow = Command::new("sleep").arg0(r"C:\Games\Fourth WoW\_xptr_\Wow.exe").arg("30").current_dir(root.path()).spawn().unwrap();
    let running = settles(&retail, true);
    let applied = pieces::apply(&piece, &retail, &key, &root.path().join("backup.zip"));
    wow.kill().unwrap();
    wow.wait().unwrap();
    assert!(running, "the stand-in WoW did not count as running");
    let err = applied.unwrap_err();
    assert!(err.is::<pieces::GameStarted>(), "{err:#}");
    assert_eq!(std::fs::read_to_string(aside.join("Foo.lua")).unwrap(), "mine");
    assert!(!retail.join("Interface/AddOns/Foo").exists());
}

/// An addon a crash left moved aside isn't put back while WoW runs: the scan stops until WoW quits, then it's back.
#[test]
fn an_addon_moved_aside_is_put_back_once_wow_quits() {
    let root = tempfile::tempdir().unwrap();
    let retail = root.path().join("drive_c/Games/Fifth WoW/_alpha_");
    let addons = retail.join("Interface/AddOns");
    std::fs::create_dir_all(addons.join(".hearthsync-old-Foo")).unwrap();
    std::fs::write(addons.join(".hearthsync-old-Foo/Foo.lua"), "mine").unwrap();
    let recover = || pieces::hold_for_reading(&retail).and_then(|held| pieces::recover_interrupted(&retail, &held));
    let mut wow = Command::new("sleep").arg0(r"C:\Games\Fifth WoW\_alpha_\Wow.exe").arg("30").current_dir(root.path()).spawn().unwrap();
    let running = settles(&retail, true);
    let recovered = recover();
    wow.kill().unwrap();
    wow.wait().unwrap();
    assert!(running, "the stand-in WoW did not count as running");
    let err = recovered.unwrap_err();
    assert!(err.to_string().contains("after you quit WoW"), "{err:#}");
    assert!(!addons.join("Foo").exists());
    assert!(settles(&retail, false));
    recover().unwrap();
    assert_eq!(std::fs::read_to_string(addons.join("Foo/Foo.lua")).unwrap(), "mine");
}

#[test]
fn of_two_addon_folders_named_alike_but_for_case_only_the_first_is_an_addon() {
    let root = tempfile::tempdir().unwrap();
    for name in ["WeakAuras", "weakauras", "Details"] {
        std::fs::create_dir_all(root.path().join("Interface/AddOns").join(name)).unwrap();
    }
    assert_eq!(game::addon_folders(root.path()).unwrap(), ["Details", "WeakAuras"]);
}

/// The real thing: CI runs a stand-in Wow.exe under Wine (ci.yml) or GE-Proton (proton.yml), and names its flavour
/// folder and its process. It counts as running, a client beside it doesn't, and once it is ended the game counts as
/// closed. Where its prefix is one HearthSync looks in by itself (`HEARTHSYNC_WINE_FOUND`: Omarchy's
/// ~/Games/battlenet), the flavour is found there too.
#[test]
#[ignore = "needs Wine running a stand-in Wow.exe (ci.yml, proton.yml)"]
fn a_wow_run_by_wine_counts_as_running() {
    let retail = PathBuf::from(std::env::var_os("HEARTHSYNC_WINE_FLAVOUR").expect("HEARTHSYNC_WINE_FLAVOUR"));
    let pid = std::env::var("HEARTHSYNC_WINE_PID").expect("HEARTHSYNC_WINE_PID");
    if std::env::var_os("HEARTHSYNC_WINE_FOUND").is_some() {
        let found = game::default_roots().iter().any(|root| game::flavours(root).is_ok_and(|f| f.iter().any(|(_, dir)| *dir == retail)));
        assert!(found, "{} was not found among {:?}", retail.display(), game::default_roots());
    }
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
