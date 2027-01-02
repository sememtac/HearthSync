use anyhow::Result;
use hearthsync_core::cancel;
use hearthsync_core::errors::{ErrorKind, kind_of};
use hearthsync_core::pieces;
use hearthsync_core::sync::{
    Action, Engine, FolderRemote, Head, HistoryLength, Machine, Options, Outcome, PieceCopy, Remote, SyncState,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(dir: &Path, rel: &str) -> Option<String> {
    fs::read_to_string(dir.join(rel)).ok()
}

struct World {
    tmp: TempDir,
}

impl World {
    fn new() -> Self {
        World { tmp: TempDir::new().unwrap() }
    }

    fn remote(&self) -> PathBuf {
        self.tmp.path().join("remote")
    }

    fn machine(&self, name: &str) -> Engine<FolderRemote> {
        self.machine_with(name, Options::default())
    }

    fn machine_with(&self, name: &str, options: Options) -> Engine<FolderRemote> {
        let base = self.tmp.path().join(name);
        let flavour_dir = base.join("_forever_");
        fs::create_dir_all(flavour_dir.join("WTF")).unwrap();
        Engine {
            remote: FolderRemote(self.remote()),
            flavour: "_forever_".into(),
            flavour_dir,
            data_dir: base.join("data"),
            me: Machine { id: format!("id-{name}"), name: name.into() },
            options,
            progress: None,
            gc_grace: 0,
        }
    }

    fn piece_count(&self) -> usize {
        FolderRemote(self.remote()).list_pieces("_forever_").unwrap().len()
    }
}

const SV: &str = "WTF/Account/ME/SavedVariables/MyAddon.lua";
const TOC: &str = "Interface/AddOns/MyAddon/MyAddon.toc";

/// PC with settings and one addon, synced to an empty Mac.
fn synced_pair(w: &World) -> (Engine<FolderRemote>, Engine<FolderRemote>) {
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    write(&pc.flavour_dir, SV, "x = 1");
    write(&pc.flavour_dir, TOC, "## Title: Mine");
    pc.idle().unwrap();
    mac.idle().unwrap();
    (pc, mac)
}

#[test]
fn first_upload_then_pull_on_the_other_machine() {
    let w = World::new();
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    write(&pc.flavour_dir, SV, "x = 1");
    write(&pc.flavour_dir, TOC, "## Title: Mine");
    write(&pc.flavour_dir, "WTF/Config.wtf", "SET GxApi \"d3d11\"");
    write(&pc.flavour_dir, "WTF/Account/ME/SavedVariables/MyAddon.lua.bak", "old");

    assert_eq!(pc.idle().unwrap(), Outcome::Uploaded { pieces: 2 });
    assert_eq!(mac.idle().unwrap(), Outcome::Pulled { from: "PC".into(), pieces: 2 });
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 1"));
    assert!(read(&mac.flavour_dir, TOC).is_some());
    assert_eq!(read(&mac.flavour_dir, "WTF/Config.wtf"), None, "Config.wtf never syncs");
    assert_eq!(read(&mac.flavour_dir, "WTF/Account/ME/SavedVariables/MyAddon.lua.bak"), None);
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate);
    assert_eq!(mac.idle().unwrap(), Outcome::UpToDate);
}

#[test]
fn a_session_uploads_only_the_pieces_that_changed() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    mac.launch().unwrap();
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate, "nothing new while the Mac plays");
    write(&mac.flavour_dir, SV, "x = 2");
    assert_eq!(mac.exit().unwrap(), Outcome::Uploaded { pieces: 1 }, "the addon didn't change");
    assert_eq!(pc.idle().unwrap(), Outcome::Pulled { from: "Mac".into(), pieces: 1 });
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 2"));
    assert_eq!(w.piece_count(), 3, "the replaced settings piece stays, for the earlier upload");
}

#[test]
fn the_newer_login_wins_and_the_kicked_session_is_kept_aside() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    pc.launch().unwrap();
    let Outcome::Claimed { warnings } = mac.launch().unwrap() else { panic!() };
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    write(&pc.flavour_dir, SV, "x = kicked");
    assert_eq!(pc.exit().unwrap(), Outcome::Superseded { by: "Mac".into() });
    assert_eq!(FolderRemote(w.remote()).list_superseded("_forever_").unwrap().len(), 1);

    write(&mac.flavour_dir, SV, "x = winner");
    assert_eq!(mac.exit().unwrap(), Outcome::Uploaded { pieces: 1 });
    assert_eq!(pc.idle().unwrap(), Outcome::Pulled { from: "Mac".into(), pieces: 1 });
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = winner"));
}

#[test]
fn a_character_on_only_one_machine_survives_and_spreads() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&pc.flavour_dir, "WTF/Account/ME/Realm/PcOnly/AddOns.txt", "MyAddon: enabled");
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = 2");
    mac.exit().unwrap();
    // The PC played without the app running, then the Mac's session landed: the Mac wins, the PC keeps its
    // own character, and its next upload carries that character to the Mac.
    pc.idle().unwrap();
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 2"));
    assert!(read(&pc.flavour_dir, "WTF/Account/ME/Realm/PcOnly/AddOns.txt").is_some());
    assert_eq!(fs::read_dir(pc.data_dir.join("backups")).unwrap().count(), 1);
    assert!(matches!(pc.idle().unwrap(), Outcome::Uploaded { .. }));
    mac.idle().unwrap();
    assert!(read(&mac.flavour_dir, "WTF/Account/ME/Realm/PcOnly/AddOns.txt").is_some());
}

#[test]
fn an_addon_folder_is_replaced_whole() {
    let w = World::new();
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    write(&pc.flavour_dir, "Interface/AddOns/MyAddon/New.lua", "new");
    write(&mac.flavour_dir, "Interface/AddOns/MyAddon/Dropped.lua", "stale");
    pc.idle().unwrap();
    mac.idle().unwrap();
    assert!(read(&mac.flavour_dir, "Interface/AddOns/MyAddon/New.lua").is_some());
    assert_eq!(read(&mac.flavour_dir, "Interface/AddOns/MyAddon/Dropped.lua"), None);
}

#[test]
fn settings_only_leaves_addons_alone_but_keeps_them_on_drive() {
    let w = World::new();
    let pc = w.machine("PC");
    let mac = w.machine_with("Mac", Options { addons: false, ..Options::default() });
    write(&pc.flavour_dir, SV, "x = 1");
    write(&pc.flavour_dir, TOC, "## Title: Mine");
    pc.idle().unwrap();
    assert_eq!(mac.idle().unwrap(), Outcome::Pulled { from: "PC".into(), pieces: 1 });
    assert_eq!(read(&mac.flavour_dir, TOC), None, "the Mac doesn't sync addons");

    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = 2");
    mac.exit().unwrap();
    assert_eq!(pc.idle().unwrap(), Outcome::Pulled { from: "Mac".into(), pieces: 1 });
    assert!(read(&pc.flavour_dir, TOC).is_some(), "the PC's addon is still in the head");
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate);
}

#[test]
fn an_excluded_addon_is_neither_pulled_nor_dropped() {
    let w = World::new();
    let pc = w.machine("PC");
    let mac = w.machine_with("Mac", Options { excluded_addons: vec!["Big".into()], ..Options::default() });
    write(&pc.flavour_dir, "Interface/AddOns/Big/Big.toc", "huge");
    write(&pc.flavour_dir, TOC, "## Title: Mine");
    pc.idle().unwrap();
    mac.idle().unwrap();
    assert_eq!(read(&mac.flavour_dir, "Interface/AddOns/Big/Big.toc"), None);
    assert!(read(&mac.flavour_dir, TOC).is_some());
    let head = FolderRemote(w.remote()).head("_forever_").unwrap();
    assert!(head.sync.unwrap().pieces.contains_key(&pieces::addon_key("Big")));
}

#[test]
fn an_addon_deleted_on_one_machine_stays_deleted_there() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    fs::remove_dir_all(pc.flavour_dir.join("Interface/AddOns/MyAddon")).unwrap();
    pc.launch().unwrap();
    pc.exit().unwrap();
    mac.idle().unwrap();
    assert!(read(&mac.flavour_dir, TOC).is_some(), "deletions don't spread");
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = 2");
    mac.exit().unwrap();
    pc.idle().unwrap();
    assert_eq!(read(&pc.flavour_dir, TOC), None, "not brought back");
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 2"));
}

#[test]
fn a_piece_cannot_write_outside_its_folder() {
    let tmp = TempDir::new().unwrap();
    let evil = tmp.path().join("evil.zip");
    {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(fs::File::create(&evil).unwrap());
        zip.start_file("WTF/Config.wtf", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"SET evil 1").unwrap();
        zip.finish().unwrap();
    }
    let dir = tmp.path().join("_forever_");
    fs::create_dir_all(dir.join("WTF")).unwrap();
    assert!(pieces::apply(&evil, &dir, pieces::SETTINGS, &tmp.path().join("backup.zip")).is_err());
    assert!(pieces::apply(&evil, &dir, &pieces::addon_key(".."), &tmp.path().join("backup.zip")).is_err());
    assert_eq!(read(&dir, "WTF/Config.wtf"), None);
}

#[test]
fn nothing_happens_until_the_action_is_allowed() {
    use hearthsync_core::sync::Action;
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = 2");
    // A held action says what it would change.
    let changes = vec!["settings".to_string()];
    assert_eq!(mac.idle_with(|_, _| false).unwrap(), Outcome::Pending { action: Action::Upload, changes: changes.clone() });
    assert_eq!(mac.idle_with(|_, _| true).unwrap(), Outcome::Uploaded { pieces: 1 });

    let pending = Outcome::Pending { action: Action::Download { from: mac.me.clone() }, changes };
    assert_eq!(pc.idle_with(|a, _| *a == Action::Upload).unwrap(), pending);
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 1"), "untouched while pending");
    assert_eq!(pc.idle().unwrap(), Outcome::Pulled { from: "Mac".into(), pieces: 1 });
}

#[test]
fn an_ok_to_upload_covers_only_the_changes_it_was_asked_about() {
    use hearthsync_core::sync::Action;
    let w = World::new();
    let (_, mac) = synced_pair(&w);
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = 2");
    let Outcome::Pending { action, changes } = mac.idle_with(|_, _| false).unwrap() else { panic!("not held") };
    assert_eq!(changes, ["settings"]);
    let ok = |a: &Action, c: &[String]| *a == action && c == changes.as_slice();
    // Before the OK is acted on, an addon changes too: the bigger upload is asked about anew.
    write(&mac.flavour_dir, TOC, "## Title: Changed");
    let held = mac.idle_with(ok).unwrap();
    assert_eq!(held, Outcome::Pending { action: Action::Upload, changes: vec!["MyAddon".into(), "settings".into()] });
    // Back to what was asked about, it goes.
    write(&mac.flavour_dir, TOC, "## Title: Mine");
    assert_eq!(mac.idle_with(ok).unwrap(), Outcome::Uploaded { pieces: 1 });
}

#[test]
fn an_ok_to_download_covers_only_the_computer_it_was_asked_about() {
    use hearthsync_core::sync::Action;
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    // Another computer bearing the same name.
    let mut twin = w.machine("Laptop");
    twin.me.name = "Mac".into();
    twin.idle().unwrap();
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = 2");
    mac.exit().unwrap();
    let Outcome::Pending { action, changes } = pc.idle_with(|_, _| false).unwrap() else { panic!("not held") };
    assert_eq!(action, Action::Download { from: mac.me.clone() });
    let ok = |a: &Action, c: &[String]| *a == action && c == changes.as_slice();
    // Before the OK is acted on, the other "Mac" uploads in turn, changing the same files.
    twin.launch().unwrap();
    write(&twin.flavour_dir, SV, "x = 3");
    twin.exit().unwrap();
    assert_eq!(pc.idle_with(ok).unwrap(), Outcome::Pending { action: Action::Download { from: twin.me.clone() }, changes });
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 1"), "nothing came down on the other's OK");
}

#[test]
fn an_upload_sends_the_files_it_asked_about_scanned_once() {
    use hearthsync_core::sync::{Progress, Step};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let w = World::new();
    let (_, mut mac) = synced_pair(&w);
    let scans = Arc::new(AtomicUsize::new(0));
    let counted = scans.clone();
    mac.progress = Some(Arc::new(move |p: &Progress| {
        if p.step == Step::Checking && p.piece == 1 {
            counted.fetch_add(1, Ordering::SeqCst);
        }
    }));
    // A session's upload, then one the app didn't see start: no second scan between the question and the upload.
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = 2");
    scans.store(0, Ordering::SeqCst);
    assert_eq!(mac.idle_with(|_, _| true).unwrap(), Outcome::Uploaded { pieces: 1 });
    assert_eq!(scans.load(Ordering::SeqCst), 1);
    write(&mac.flavour_dir, SV, "x = 3");
    scans.store(0, Ordering::SeqCst);
    assert_eq!(mac.idle_with(|_, _| true).unwrap(), Outcome::Uploaded { pieces: 1 });
    assert_eq!(scans.load(Ordering::SeqCst), 1);
}

#[test]
fn a_backup_can_be_loaded_later_and_reaches_the_other_computer() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let backup = pc.backup().unwrap();
    assert_eq!(backup.machine.name, "PC");
    assert_eq!(mac.backup_info().unwrap().unwrap().machine.name, "PC");

    pc.launch().unwrap();
    write(&pc.flavour_dir, SV, "x = broken");
    pc.exit().unwrap();
    mac.idle().unwrap();
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = broken"));

    // The old pieces survive the cleanup because the backup uses them.
    pc.restore().unwrap();
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 1"));
    assert_eq!(mac.idle().unwrap(), Outcome::Pulled { from: "PC".into(), pieces: 1 });
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 1"));
}

#[test]
fn a_backup_cannot_be_loaded_while_another_computer_plays() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    pc.backup().unwrap();
    mac.launch().unwrap();
    let err = pc.restore().unwrap_err().to_string();
    assert!(err.contains("Mac is playing"), "{err}");
}

#[test]
fn a_new_backup_replaces_the_old_one() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    pc.backup().unwrap();
    write(&mac.flavour_dir, SV, "x = mac");
    let second = mac.backup().unwrap();
    assert_eq!(pc.backup_info().unwrap().unwrap(), second);
}

#[test]
fn an_addon_swap_interrupted_by_a_crash_is_undone() {
    // A crash after moving the old folder aside but before the new one landed: the next apply puts the old
    // folder back first, then swaps the new one in.
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let addons = mac.flavour_dir.join("Interface/AddOns");
    fs::rename(addons.join("MyAddon"), addons.join(".hearthsync-old-MyAddon")).unwrap();
    assert!(mac.local().unwrap().contains_key(&pieces::addon_key("MyAddon")), "the old folder came back");
    assert!(!addons.join(".hearthsync-old-MyAddon").exists());
    pc.launch().unwrap();
    write(&pc.flavour_dir, TOC, "## Title: Mine v2");
    pc.exit().unwrap();
    mac.idle().unwrap();
    assert_eq!(read(&mac.flavour_dir, TOC).as_deref(), Some("## Title: Mine v2"));
    assert!(!addons.join(".hearthsync-old-MyAddon").exists());
}

#[test]
fn a_damaged_piece_leaves_the_old_addon_in_place() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("_forever_");
    write(&dir, TOC, "## Title: Old");
    let broken = tmp.path().join("broken.zip");
    fs::write(&broken, b"not a zip").unwrap();
    assert!(pieces::apply(&broken, &dir, &pieces::addon_key("MyAddon"), &tmp.path().join("backup.zip")).is_err());
    assert_eq!(read(&dir, TOC).as_deref(), Some("## Title: Old"));
}

#[test]
fn a_synced_folder_ignores_conflict_copies_and_temp_files() {
    use hearthsync_core::folder::SyncedFolder;
    use hearthsync_core::storage::Provider;
    let w = World::new();
    let (pc, _mac) = synced_pair(&w);
    let pieces_dir = w.remote().join("_forever_/pieces");
    let real: Vec<String> = FolderRemote(w.remote()).list_pieces("_forever_").unwrap().into_iter().collect();
    // What sync programs leave behind: conflict copies and half-written temp files.
    fs::copy(pieces_dir.join(format!("{}.zip", real[0])), pieces_dir.join(format!("{} (1).zip", real[0]))).unwrap();
    fs::write(pieces_dir.join("x.hearthsync-tmp"), b"half").unwrap();
    fs::write(w.remote().join("_forever_/head (conflicted copy).json"), b"{").unwrap();
    assert_eq!(FolderRemote(w.remote()).list_pieces("_forever_").unwrap().len(), real.len());
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate);

    let provider = SyncedFolder::new(None);
    assert!(provider.unavailable().is_some() && !provider.needs_sign_in());
    let provider = SyncedFolder::new(Some(w.tmp.path().to_path_buf()));
    assert!(provider.unavailable().is_none());
    assert!(provider.storage().unwrap().location().unwrap().ends_with("HearthSync"));
}

#[test]
fn a_damaged_head_is_reported_as_damaged() {
    use hearthsync_core::errors::{ErrorKind, kind_of};
    let w = World::new();
    let (pc, _mac) = synced_pair(&w);
    fs::write(w.remote().join("_forever_/head.json"), b"{ not json").unwrap();
    let err = pc.idle().unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Damaged, "{err:#}");
}

#[test]
fn a_head_that_syncs_before_its_pieces_waits_for_them() {
    use hearthsync_core::errors::{ErrorKind, kind_of};
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    // The sync program has delivered the new head but not yet the new settings piece.
    let pieces_dir = w.remote().join("_forever_/pieces");
    let held = w.tmp.path().join("held");
    fs::create_dir_all(&held).unwrap();
    let head = FolderRemote(w.remote()).head("_forever_").unwrap();
    let settings = &head.sync.unwrap().pieces["settings"];
    fs::rename(pieces_dir.join(format!("{settings}.zip")), held.join("p.zip")).unwrap();
    let err = mac.idle().unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Busy, "{err:#}");
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 1"));

    fs::rename(held.join("p.zip"), pieces_dir.join(format!("{settings}.zip"))).unwrap();
    assert!(matches!(mac.idle().unwrap(), Outcome::Pulled { .. }));
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 2"));
}

#[test]
fn files_icloud_moved_off_the_mac_are_busy_not_missing() {
    use hearthsync_core::errors::{ErrorKind, kind_of};
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let flavour = w.remote().join("_forever_");
    let count = w.piece_count();
    // Old macOS replaces evicted files with ".name.icloud" stubs.
    let piece = FolderRemote(w.remote()).list_pieces("_forever_").unwrap().into_iter().next().unwrap();
    fs::rename(flavour.join(format!("pieces/{piece}.zip")), flavour.join(format!("pieces/.{piece}.zip.icloud"))).unwrap();
    assert_eq!(w.piece_count(), count, "the stub still counts as the piece");
    fs::rename(flavour.join("head.json"), flavour.join(".head.json.icloud")).unwrap();
    let err = mac.idle().unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Busy, "an evicted head isn't an empty one: {err:#}");
    let err = pc.launch().unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Busy, "{err:#}");
}

#[test]
fn remote_news_only_when_another_computer_synced_or_a_session_waits() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    assert!(!pc.remote_news().unwrap() && !mac.remote_news().unwrap());
    write(&mac.flavour_dir, SV, "x = 2");
    mac.idle().unwrap();
    assert!(pc.remote_news().unwrap(), "the Mac's upload is news to the PC");
    assert!(!mac.remote_news().unwrap(), "its own upload isn't news to the Mac");
    pc.idle().unwrap();
    assert!(!pc.remote_news().unwrap());
    pc.launch().unwrap();
    assert!(pc.remote_news().unwrap(), "a session still to upload");
}

#[test]
fn removing_the_backup_keeps_the_synced_files() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&pc.flavour_dir, SV, "x = backed up");
    pc.backup().unwrap();
    let with_backup = w.piece_count();
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    // The new settings piece; the one it replaced stays for the earlier upload, the backup's for the backup.
    assert_eq!(w.piece_count(), with_backup + 1);

    pc.remove_backup().unwrap();
    assert!(pc.backup_info().unwrap().is_none());
    assert_eq!(w.piece_count(), with_backup, "the backup-only piece went with it");
    mac.idle().unwrap();
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 2"));
    pc.remove_backup().unwrap(); // nothing left to remove is fine
}

#[test]
fn an_unused_piece_waits_out_the_grace_period() {
    let w = World::new();
    let (mut pc, _mac) = synced_pair(&w);
    // A piece nothing refers to (left by an upload that never finished, say).
    let orphan = w.remote().join(format!("_forever_/pieces/{}.zip", "a".repeat(64)));
    fs::write(&orphan, b"orphan").unwrap();
    pc.gc_grace = 3600;
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    assert!(orphan.exists(), "an unused piece is only noted at first");
    pc.gc_grace = 0;
    write(&pc.flavour_dir, SV, "x = 3");
    pc.idle().unwrap();
    assert!(!orphan.exists(), "unused past the grace period, it goes");
}

#[test]
fn a_spare_copy_that_cant_be_read_keeps_its_pieces() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    // The Mac's session is cut off by a newer login on the PC and kept aside.
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = mac");
    pc.launch().unwrap();
    mac.exit().unwrap();
    let superseded = w.remote().join("_forever_/superseded");
    let copy = fs::read_dir(&superseded).unwrap().next().unwrap().unwrap().path();
    let count = w.piece_count();
    // iCloud moves the spare copy off the Mac: the cleanup must not take its pieces.
    let stub = superseded.join(format!(".{}.icloud", copy.file_name().unwrap().to_string_lossy()));
    fs::rename(&copy, &stub).unwrap();
    write(&pc.flavour_dir, SV, "x = pc");
    assert!(pc.exit().is_err(), "the cleanup stops instead of guessing");
    fs::rename(&stub, &copy).unwrap();
    assert!(w.piece_count() >= count, "the spare copy's pieces are still there");
}

#[test]
fn a_machine_name_with_odd_characters_still_keeps_spare_copies() {
    let w = World::new();
    let (pc, _) = synced_pair(&w);
    let odd = w.machine("Odd");
    let odd = Engine { me: Machine { id: "id-odd".into(), name: "Andy's PC: 1/2?".into() }, ..odd };
    odd.idle().unwrap();
    odd.launch().unwrap();
    write(&odd.flavour_dir, SV, "x = odd");
    pc.launch().unwrap();
    assert!(matches!(odd.exit().unwrap(), Outcome::Superseded { .. }));
    let names: Vec<String> = FolderRemote(w.remote()).list_superseded("_forever_").unwrap().into_iter().map(|(n, _)| n).collect();
    assert!(names.iter().any(|n| n.starts_with("Andy_s_PC__1_2_-")), "{names:?}");
}

#[test]
fn a_session_started_before_the_other_upload_arrived_keeps_it_as_a_spare_copy() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    // The Mac plays and uploads; WoW starts on the PC before the PC has downloaded that.
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = mac");
    mac.exit().unwrap();
    let Outcome::Claimed { warnings } = pc.launch().unwrap() else { panic!("not claimed") };
    assert!(warnings.iter().any(|w| w.contains("Mac") && w.contains("a copy of them kept")), "{warnings:?}");
    write(&pc.flavour_dir, SV, "x = pc");
    assert!(matches!(pc.exit().unwrap(), Outcome::Uploaded { .. }));

    // The PC's session is the latest, and the Mac's is a spare copy with its pieces kept, not lost.
    let remote = FolderRemote(w.remote());
    let spares = remote.list_superseded("_forever_").unwrap();
    let mac_copy = spares.iter().find(|(_, s)| s.machine.name == "Mac").expect("the Mac's session is kept");
    assert!(remote.list_pieces("_forever_").unwrap().contains(&mac_copy.1.pieces["settings"]));
    mac.idle().unwrap();
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = pc"));
}

#[test]
fn a_downloaded_piece_that_doesnt_match_its_name_is_refused() {
    use hearthsync_core::errors::{ErrorKind, kind_of};
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    // Swap the new settings piece for a valid zip with other contents, under the same name.
    let head = FolderRemote(w.remote()).head("_forever_").unwrap();
    let hash = head.sync.unwrap().pieces["settings"].clone();
    let other = w.tmp.path().join("other");
    write(&other, SV, "x = tampered");
    pieces::build(&other, "settings", &w.remote().join(format!("_forever_/pieces/{hash}.zip"))).unwrap();
    let err = mac.idle().unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Damaged, "{err:#}");
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 1"), "nothing applied");
}

/// The PC with a full settings directory (30 files), synced to the Mac.
fn download_only(w: &World, name: &str) -> Engine<FolderRemote> {
    w.machine_with(name, Options { upload: false, ..Options::default() })
}

#[test]
fn a_download_only_computer_takes_downloads_and_sends_nothing_back() {
    let w = World::new();
    let (pc, _) = synced_pair(&w);
    let mac = download_only(&w, "Mac");
    assert_eq!(mac.launch().unwrap(), Outcome::DownloadOnly { playing: true });
    assert!(!FolderRemote(w.remote()).head("_forever_").unwrap().claim.is_some_and(|c| c.machine.id == "id-Mac"), "nothing claimed");
    write(&mac.flavour_dir, SV, "x = mac");
    assert_eq!(mac.idle().unwrap(), Outcome::DownloadOnly { playing: false }, "the change stays here");
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate, "nothing reached the PC");

    pc.launch().unwrap();
    write(&pc.flavour_dir, SV, "x = pc");
    pc.exit().unwrap();
    assert_eq!(mac.idle().unwrap(), Outcome::Pulled { from: "PC".into(), pieces: 1 });
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = pc"), "the download replaces the change made here");
    assert!(fs::read_dir(mac.data_dir.join("backups")).unwrap().count() >= 1, "with a copy of what it replaced");
    let names: Vec<String> = FolderRemote(w.remote()).list_superseded("_forever_").unwrap().into_iter().map(|(n, _)| n).collect();
    assert!(!names.iter().any(|n| n.starts_with("Mac")), "no spare copy of the Mac's change: {names:?}");
    assert_eq!(mac.idle().unwrap(), Outcome::UpToDate);
}

#[test]
fn turning_upload_off_drops_a_waiting_session_and_lets_the_others_go_on() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = mac");
    // The session waits for an OK ("Ask before uploading"); then upload is turned off.
    assert!(matches!(mac.idle_with(|_, _| false).unwrap(), Outcome::Pending { action: Action::Upload, .. }));
    let mac = download_only(&w, "Mac");
    mac.preview().unwrap();
    assert!(mac.marker().unwrap().session_start.is_some(), "a dry run changes nothing");
    assert_eq!(mac.idle().unwrap(), Outcome::DownloadOnly { playing: false });
    assert!(mac.marker().unwrap().session_start.is_none());
    assert!(FolderRemote(w.remote()).head("_forever_").unwrap().claim.is_some_and(|c| c.released), "claim let go");
    write(&pc.flavour_dir, SV, "x = pc");
    assert!(matches!(pc.idle().unwrap(), Outcome::Uploaded { .. }), "the PC isn't held back by the Mac");
    assert_eq!(mac.idle().unwrap(), Outcome::Pulled { from: "PC".into(), pieces: 1 });
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = pc"));
}

#[test]
fn a_download_only_computer_puts_nothing_into_an_empty_storage() {
    let w = World::new();
    let mac = download_only(&w, "Mac");
    write(&mac.flavour_dir, SV, "x = mac");
    assert!(matches!(mac.idle().unwrap(), Outcome::Waiting { .. }));
    assert!(FolderRemote(w.remote()).head("_forever_").unwrap().sync.is_none());
}

#[test]
fn the_latest_sync_and_the_backup_have_sizes() {
    let w = World::new();
    let (pc, _) = synced_pair(&w);
    let pieces: u64 = fs::read_dir(w.remote().join("_forever_").join("pieces")).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
    let head = FolderRemote(w.remote()).head("_forever_").unwrap();
    assert_eq!(pc.sizes(&head, None).unwrap(), (Some(pieces), None), "both pieces are in the latest sync");
    pc.backup().unwrap();
    let backup = pc.backup_info().unwrap();
    assert_eq!(pc.sizes(&head, backup.as_ref()).unwrap(), (Some(pieces), Some(pieces)), "the backup shares them");
}

fn upload_only(w: &World, name: &str) -> Engine<FolderRemote> {
    w.machine_with(name, Options { download: false, ..Options::default() })
}

#[test]
fn an_upload_only_computer_takes_nothing_and_its_uploads_replace_the_others() {
    let w = World::new();
    let (pc, _) = synced_pair(&w);
    let mac = upload_only(&w, "Mac");
    pc.launch().unwrap();
    write(&pc.flavour_dir, SV, "x = pc");
    pc.exit().unwrap();
    assert_eq!(mac.idle().unwrap(), Outcome::UploadOnly { from: "PC".into() });
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 1"), "nothing taken");
    let head = FolderRemote(w.remote()).head("_forever_").unwrap();
    assert!(!mac.news_in(&head).unwrap(), "nothing to take means no news");

    write(&mac.flavour_dir, SV, "x = mac");
    assert!(matches!(mac.idle().unwrap(), Outcome::Uploaded { .. }));
    let names: Vec<String> = FolderRemote(w.remote()).list_superseded("_forever_").unwrap().into_iter().map(|(n, _)| n).collect();
    assert!(names.iter().any(|n| n.starts_with("PC-")), "the PC's change is kept as a spare copy: {names:?}");
    assert_eq!(pc.idle().unwrap(), Outcome::Pulled { from: "Mac".into(), pieces: 1 });
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = mac"));
}

#[test]
fn an_upload_only_session_takes_none_of_the_upload_it_replaces() {
    let w = World::new();
    let (pc, _) = synced_pair(&w);
    let mac = upload_only(&w, "Mac");
    // The PC updates the addon; the Mac plays without touching it. A computer that downloads would take the
    // PC's addon into its upload; this one uploads its own files as they are.
    pc.launch().unwrap();
    write(&pc.flavour_dir, TOC, "## Title: PC's");
    pc.exit().unwrap();
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = mac");
    assert!(matches!(mac.exit().unwrap(), Outcome::Uploaded { .. }));
    assert!(matches!(pc.idle().unwrap(), Outcome::Pulled { .. }));
    assert_eq!(read(&pc.flavour_dir, TOC).as_deref(), Some("## Title: Mine"), "the Mac's addon, as it was there");
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = mac"));
}

#[test]
fn a_computer_with_both_directions_off_does_nothing() {
    let w = World::new();
    let (_, _) = synced_pair(&w);
    let mac = w.machine_with("Mac", Options { upload: false, download: false, ..Options::default() });
    write(&mac.flavour_dir, SV, "x = mac");
    assert!(matches!(mac.idle().unwrap(), Outcome::Waiting { .. }));
}

fn rich_pair(w: &World) -> (Engine<FolderRemote>, Engine<FolderRemote>) {
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    for i in 0..30 {
        write(&pc.flavour_dir, &format!("WTF/Account/ME/SavedVariables/Addon{i}.lua"), "x = 1");
    }
    pc.idle().unwrap();
    mac.idle().unwrap();
    (pc, mac)
}

/// The Mac's UI reset (its WTF folder renamed away, WoW starting afresh), then played.
/// "Ask before uploading" and the settings guard can both hold one upload: it asks one question, then the other, and
/// goes once both are OK'd (the app keeps every OK until a pass goes ahead).
#[test]
fn an_upload_held_by_two_questions_goes_once_both_are_ok() {
    let w = World::new();
    let (_, mac) = rich_pair(&w);
    reset_and_play(&mac);
    let mut approved: Vec<(Action, Vec<String>)> = Vec::new();
    let mut asked = Vec::new();
    loop {
        match mac.idle_with(|a, c| approved.iter().any(|(x, y)| x == a && y == c)).unwrap() {
            Outcome::Pending { action, changes } => {
                assert!(asked.len() < 2, "asked again after both OKs: {asked:?}");
                asked.push(action.clone());
                approved.push((action, changes));
            }
            Outcome::Uploaded { .. } => break,
            other => panic!("{other:?}"),
        }
    }
    assert!(matches!(asked[..], [Action::UploadSmaller { .. }, Action::Upload]), "{asked:?}");
}

fn reset_and_play(mac: &Engine<FolderRemote>) {
    mac.launch().unwrap();
    fs::remove_dir_all(mac.flavour_dir.join("WTF/Account")).unwrap();
    write(&mac.flavour_dir, "WTF/Account/ME/SavedVariables/Fresh.lua", "x = fresh");
}

#[test]
fn much_smaller_settings_wait_for_the_user() {
    let w = World::new();
    let (pc, mac) = rich_pair(&w);
    reset_and_play(&mac);
    let ask = |a: &Action, _: &[String]| !matches!(a, Action::UploadSmaller { .. });
    let Outcome::Pending { action, .. } = mac.idle_with(ask).unwrap() else { panic!("not held") };
    assert_eq!(action, Action::UploadSmaller { files: 1, previous: 30 });
    // Nothing replaced the PC's settings meanwhile.
    pc.idle().unwrap();
    assert!(read(&pc.flavour_dir, "WTF/Account/ME/SavedVariables/Addon7.lua").is_some());
    // "Upload anyway": the reset reaches the other computers.
    assert!(matches!(mac.idle_with(|_, _| true).unwrap(), Outcome::Uploaded { .. }));
    pc.idle().unwrap();
    assert_eq!(read(&pc.flavour_dir, "WTF/Account/ME/SavedVariables/Fresh.lua").as_deref(), Some("x = fresh"));
}

#[test]
fn download_instead_brings_the_settings_back_and_keeps_the_session() {
    let w = World::new();
    let (pc, mac) = rich_pair(&w);
    reset_and_play(&mac);
    let ask = |a: &Action, _: &[String]| !matches!(a, Action::UploadSmaller { .. });
    assert!(matches!(mac.idle_with(ask).unwrap(), Outcome::Pending { .. }));
    assert!(matches!(mac.keep_remote().unwrap(), Outcome::Pulled { .. }));
    assert_eq!(read(&mac.flavour_dir, "WTF/Account/ME/SavedVariables/Addon7.lua").as_deref(), Some("x = 1"));
    // The reset session is a spare copy, the Mac holds no claim, and it's in step again.
    let spares = FolderRemote(w.remote()).list_superseded("_forever_").unwrap();
    assert!(spares.iter().any(|(_, s)| s.machine.name == "Mac"));
    assert!(FolderRemote(w.remote()).head("_forever_").unwrap().claim.is_none_or(|c| !c.active()));
    // The settings are laid over the reset ones (an overlay deletes nothing), so nothing is held again.
    assert!(!matches!(mac.idle_with(ask).unwrap(), Outcome::Pending { .. }));
    pc.idle().unwrap();
    assert_eq!(read(&pc.flavour_dir, "WTF/Account/ME/SavedVariables/Addon7.lua").as_deref(), Some("x = 1"));
}

#[test]
fn a_claim_left_for_a_day_no_longer_holds_the_others() {
    use hearthsync_core::sync::{CLAIM_ABANDONED, Claim};
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    // The PC "crashed" while playing, long ago: its claim was never released.
    let remote = FolderRemote(w.remote());
    let mut head = remote.head("_forever_").unwrap();
    let long_ago = pieces::now() - CLAIM_ABANDONED - 60;
    head.claim = Some(Claim { machine: pc.me.clone(), session_start: long_ago, released: false });
    remote.put_head("_forever_", &head).unwrap();
    assert!(matches!(mac.idle().unwrap(), Outcome::Pulled { .. }), "the Mac doesn't wait for the PC");
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 2"));
}

#[test]
fn a_claim_from_the_future_or_a_time_no_clock_gives_doesnt_hold_the_others() {
    use hearthsync_core::sync::{CLOCK_AHEAD, Claim};
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let now = pieces::now();
    // A clock an hour fast still counts as playing; one further ahead than a clock could be off, or a time the
    // storage made up, holds nobody back.
    for (start, holds) in [(now + 3600, true), (now + CLOCK_AHEAD + 3600, false), (i64::MAX, false), (i64::MIN, false)] {
        let mut head = remote.head("_forever_").unwrap();
        head.claim = Some(Claim { machine: pc.me.clone(), session_start: start, released: false });
        remote.put_head("_forever_", &head).unwrap();
        // The Mac has changes of its own to upload, which waits while the PC plays (taking the PC's last upload
        // never does).
        write(&mac.flavour_dir, SV, &format!("x = {start}"));
        let outcome = mac.idle().unwrap();
        assert_eq!(matches!(outcome, Outcome::Waiting { .. }), holds, "a claim from {start}: {outcome:?}");
    }
}

#[test]
fn records_dated_far_ahead_cant_crowd_out_history() {
    use hearthsync_core::sync::{AHEAD_KEPT, SyncState};
    use std::collections::BTreeSet;
    let w = World::new();
    let (pc, _mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let latest = remote.head("_forever_").unwrap().sync.unwrap();
    let now = pieces::now();
    let put = |name: String, made: i64| {
        remote.put_superseded("_forever_", &name, &SyncState { created_at: made, ..latest.clone() }).unwrap();
        name
    };
    // History as it should be: earlier uploads and spare copies from the last few hours...
    let earlier: Vec<String> = (1..=5).map(|h| put(format!("upload.PC-{}-{}", now - h * 3600, &latest.hash[..8]), now - h * 3600)).collect();
    let spares: Vec<String> = (1..=5).map(|h| put(format!("Mac-{}", now - h * 3600), now - h * 3600)).collect();
    // ...and hundreds more dated a year and more ahead, each on a day of its own, as both kinds.
    for day in 0..300 {
        let made = now + (365 + day) * 86_400;
        put(format!("upload.Bad-{made}-{}", &latest.hash[..8]), made);
        put(format!("Bad-{made}"), made);
    }

    pc.remove_backup().unwrap(); // a cleanup

    let left: BTreeSet<String> = remote.list_superseded("_forever_").unwrap().into_iter().map(|(n, _)| n).collect();
    assert!(left.iter().filter(|n| n.contains("Bad-")).count() <= AHEAD_KEPT, "{left:?}");
    for name in earlier.iter().chain(&spares) {
        assert!(left.contains(name), "{name} went to make room for records from ahead");
    }
}

#[test]
fn a_piece_the_storage_lost_or_holds_damaged_is_put_back() {
    for damage in ["a folder in its place", "other bytes under its name", "gone"] {
        let w = World::new();
        let (pc, mac) = synced_pair(&w);
        write(&pc.flavour_dir, SV, "x = 2");
        pc.idle().unwrap();
        let remote = FolderRemote(w.remote());
        let settings = remote.head("_forever_").unwrap().sync.unwrap().pieces["settings"].clone();
        let piece = w.remote().join("_forever_").join("pieces").join(format!("{settings}.zip"));
        fs::remove_file(&piece).unwrap();
        match damage {
            "a folder in its place" => fs::create_dir(&piece).unwrap(),
            "other bytes under its name" => fs::write(&piece, "not the piece").unwrap(),
            _ => {}
        }
        if damage == "a folder in its place" {
            assert!(!remote.list_pieces("_forever_").unwrap().contains(&settings), "a folder isn't the piece");
        }

        // The Mac can't get it, and what can never be used is removed rather than left under the piece's name...
        assert!(mac.idle().is_err(), "{damage}");
        assert!(!remote.list_pieces("_forever_").unwrap().contains(&settings), "{damage}: still listed");
        // ...the PC, up to date and holding the real piece, puts it back...
        assert!(matches!(pc.idle().unwrap(), Outcome::UpToDate), "{damage}");
        assert!(remote.list_pieces("_forever_").unwrap().contains(&settings), "{damage}: not put back");
        // ...and the Mac gets it.
        assert!(matches!(mac.idle().unwrap(), Outcome::Pulled { .. }), "{damage}");
        assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 2"), "{damage}");
    }
}

#[test]
fn the_cleanup_clears_what_writes_cut_short_left() {
    use std::time::{Duration, SystemTime};
    let w = World::new();
    let (pc, _mac) = synced_pair(&w);
    let left = w.remote().join("_forever_").join("pieces").join(format!("{}.zip.0123456789abcdef.hearthsync-tmp", "b".repeat(64)));
    fs::write(&left, "half a piece").unwrap();
    fs::File::options().write(true).open(&left).unwrap().set_modified(SystemTime::now() - Duration::from_secs(2 * 86_400)).unwrap();
    pc.remove_backup().unwrap(); // a cleanup
    assert!(!left.exists());
}

#[test]
fn a_history_grown_past_the_limits_is_trimmed_by_the_cleanup() {
    use hearthsync_core::storage::MAX_RECORDS;
    use hearthsync_core::sync::{HISTORY_MAX, SyncState};
    let w = World::new();
    let (pc, _mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let latest = remote.head("_forever_").unwrap().sync.unwrap();
    let now = pieces::now();
    for i in 0..=MAX_RECORDS as i64 {
        remote.put_superseded("_forever_", &format!("Old-{i}"), &SyncState { created_at: now - 60 - i, ..latest.clone() }).unwrap();
    }
    // More than History lists (it refuses rather than show part of it)...
    assert!(pc.history().is_err());
    // ...but the cleanup reads them all, and trims them to what History keeps.
    pc.remove_backup().unwrap();
    assert!(remote.list_superseded("_forever_").unwrap().len() <= HISTORY_MAX);
    assert!(pc.history().is_ok());
}

#[test]
fn turning_uploads_off_while_playing_lets_the_claim_go_and_on_takes_it_again() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let claim_held = || remote.head("_forever_").unwrap().claim.is_some_and(|c| c.machine.id == "id-PC" && c.active());
    assert!(matches!(pc.launch().unwrap(), Outcome::Claimed { .. }));
    assert!(pc.while_playing().unwrap().is_none(), "nothing changed");
    write(&mac.flavour_dir, SV, "x = mac");
    assert!(matches!(mac.idle().unwrap(), Outcome::Waiting { .. }), "the Mac waits while the PC plays");

    // Uploads turned off on the PC mid-session: this session won't go up, so nobody waits for it.
    let pc = Engine { options: Options { upload: false, ..Options::default() }, ..pc };
    assert!(matches!(pc.while_playing().unwrap(), Some(Outcome::DownloadOnly { playing: true })));
    assert!(!claim_held(), "the claim is let go");
    assert!(matches!(mac.idle().unwrap(), Outcome::Uploaded { .. }), "the Mac no longer waits");
    assert!(pc.while_playing().unwrap().is_none());

    // And back on: the session is claimed, to go up when WoW quits.
    let pc = Engine { options: Options::default(), ..pc };
    assert!(matches!(pc.while_playing().unwrap(), Some(Outcome::Claimed { .. })));
    assert!(claim_held());
}

/// The settings piece's hash in the latest sync.
fn latest_settings(w: &World) -> String {
    FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap().pieces["settings"].clone()
}

#[test]
fn an_earlier_upload_can_be_gone_back_to_and_that_can_be_undone() {
    use hearthsync_core::sync::VersionKind;
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let first = latest_settings(&w);
    for x in ["x = 2", "x = 3"] {
        write(&pc.flavour_dir, SV, x);
        pc.idle().unwrap();
    }
    mac.idle().unwrap();
    let history = mac.history().unwrap().versions;
    assert_eq!(history[0].kind, VersionKind::Latest);
    assert_eq!(history.iter().filter(|v| v.kind == VersionKind::EarlierUpload).count(), 2);

    // Back to the first upload, from the Mac: it lands there, and the PC follows.
    let copies = FolderRemote(w.remote()).list_superseded("_forever_").unwrap();
    let (name, _) = copies.iter().find(|(_, s)| s.pieces["settings"] == first).unwrap();
    mac.restore_version(&format!("copy:{name}")).unwrap();
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 1"));
    pc.idle().unwrap();
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 1"));

    // What it replaced ("x = 3") is an earlier upload now too, so going back is undoable the same way.
    let earlier = mac.history().unwrap().versions.into_iter().filter(|v| v.kind == VersionKind::EarlierUpload).count();
    assert_eq!(earlier, 3, "x = 1, x = 2 and x = 3");
}

#[test]
fn this_computers_files_from_before_a_download_can_be_gone_back_to() {
    use hearthsync_core::sync::VersionKind;
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&mac.flavour_dir, SV, "x = mac only");
    write(&pc.flavour_dir, SV, "x = 2");
    pc.launch().unwrap();
    pc.exit().unwrap();
    mac.idle().unwrap(); // the PC's session wins; the Mac's file goes to a before-download snapshot
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 2"));
    let snapshot = mac.history().unwrap().versions.into_iter().find(|v| v.kind == VersionKind::BeforeDownload).unwrap();
    assert!(snapshot.parts.contains(&"settings".to_string()));
    mac.restore_version(&snapshot.id).unwrap();
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = mac only"));
    pc.idle().unwrap();
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = mac only"), "the others follow");
}

#[test]
fn a_quick_hand_off_keeps_the_addon_the_other_computer_updated() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    // The Mac updates the addon and plays; WoW starts on the PC before that arrives.
    mac.launch().unwrap();
    write(&mac.flavour_dir, TOC, "## Title: Mine v2");
    write(&mac.flavour_dir, SV, "x = mac");
    mac.exit().unwrap();
    pc.launch().unwrap();
    write(&pc.flavour_dir, SV, "x = pc");
    pc.exit().unwrap();
    // The PC's settings win, but it didn't touch the addon: the Mac's update stays, and reached the PC too.
    assert_eq!(read(&pc.flavour_dir, TOC).as_deref(), Some("## Title: Mine v2"));
    mac.idle().unwrap();
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = pc"));
    assert_eq!(read(&mac.flavour_dir, TOC).as_deref(), Some("## Title: Mine v2"));
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate);
}

#[test]
fn an_upload_overwritten_by_a_start_at_the_same_moment_is_put_back() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    // The PC reads the head to claim it just before the Mac's upload lands, then writes its claim over it.
    let stale = w.tmp.path().join("stale-remote");
    copy_dir(&w.remote(), &stale);
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = mac");
    mac.exit().unwrap();
    let racing_pc = Engine { remote: FolderRemote(stale.clone()), ..w.machine("PC") };
    racing_pc.launch().unwrap();
    fs::copy(stale.join("_forever_/head.json"), w.remote().join("_forever_/head.json")).unwrap();

    // The Mac notices on its next check and puts its upload back, leaving the PC's claim.
    mac.idle().unwrap();
    let head = FolderRemote(w.remote()).head("_forever_").unwrap();
    assert_eq!(head.sync.as_ref().unwrap().machine.name, "Mac");
    assert_eq!(head.claim.as_ref().unwrap().machine.name, "PC");
    // So the PC's session keeps the Mac's as a spare copy instead of dropping it.
    write(&pc.flavour_dir, SV, "x = pc");
    pc.exit().unwrap();
    let spares = FolderRemote(w.remote()).list_superseded("_forever_").unwrap();
    assert!(spares.iter().any(|(n, s)| s.machine.name == "Mac" && !n.starts_with("upload.")), "{spares:?}");
}

#[test]
fn five_earlier_uploads_are_kept() {
    let w = World::new();
    let (pc, _mac) = synced_pair(&w);
    for i in 2..10 {
        write(&pc.flavour_dir, SV, &format!("x = {i}"));
        pc.idle().unwrap();
    }
    let copies = FolderRemote(w.remote()).list_superseded("_forever_").unwrap();
    assert_eq!(copies.iter().filter(|(n, _)| n.starts_with("upload.")).count(), 5);
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[test]
fn history_puts_the_latest_first_and_counts_what_each_version_holds() {
    use hearthsync_core::sync::VersionKind;
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    mac.idle().unwrap(); // the download leaves a before-download snapshot (settings only) on the Mac
    // Make that snapshot the newest thing of all (a slow download, a clock ahead): the latest still comes first.
    let backups = mac.data_dir.join("backups");
    let snapshot = fs::read_dir(&backups).unwrap().next().unwrap().unwrap().path();
    fs::rename(&snapshot, backups.join(format!("_forever_-{}", pieces::now() + 1000))).unwrap();
    let history = mac.history().unwrap().versions;
    assert_eq!(history[0].kind, VersionKind::Latest);
    assert_eq!(history[1].kind, VersionKind::BeforeDownload);
    assert!(history[0].settings && history[0].addons == 1, "{:?}", history[0]);
    assert!(history[1].settings && history[1].addons == 0, "{:?}", history[1]);
}

#[test]
fn history_shows_what_each_version_takes_up() {
    use hearthsync_core::sync::VersionKind;
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap(); // the first upload is kept as an earlier upload
    mac.idle().unwrap(); // and the Mac keeps its files from before the download
    let pieces = w.remote().join("_forever_").join("pieces");
    let remote = FolderRemote(w.remote());
    let stored = |hashes: Vec<String>| hashes.iter().map(|h| fs::metadata(pieces.join(format!("{h}.zip"))).unwrap().len()).sum::<u64>();
    let latest = remote.head("_forever_").unwrap().sync.unwrap();
    let (name, earlier) = remote.list_superseded("_forever_").unwrap().into_iter().find(|(n, _)| n.starts_with("upload.")).unwrap();
    let snapshot = fs::read_dir(mac.data_dir.join("backups")).unwrap().next().unwrap().unwrap().path();
    let on_disk: u64 = fs::read_dir(&snapshot).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();

    let size = |kind: VersionKind| mac.history().unwrap().versions.into_iter().find(|v| v.kind == kind).unwrap().size;
    assert_eq!(size(VersionKind::Latest), Some(stored(latest.pieces.values().cloned().collect())));
    let copy = mac.history().unwrap().versions.into_iter().find(|v| v.id == format!("copy:{name}")).unwrap();
    assert_eq!((copy.kind, copy.size), (VersionKind::EarlierUpload, Some(stored(earlier.pieces.values().cloned().collect()))));
    assert_eq!(size(VersionKind::BeforeDownload), Some(on_disk));
    let all: u64 = fs::read_dir(&pieces).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
    assert_eq!(mac.history().unwrap().total, Some(all), "every piece once, however many versions use it");

    // A piece the storage doesn't list leaves its versions' sizes unknown, and the history still loads.
    fs::remove_file(pieces.join(format!("{}.zip", latest.pieces["settings"]))).unwrap();
    assert_eq!(size(VersionKind::Latest), None);
    assert_eq!(size(VersionKind::BeforeDownload), Some(on_disk));
}

const DAY: i64 = 86_400;

/// Writes an earlier upload made at `made` straight into the storage: the latest sync's files, at another time.
fn earlier_upload(w: &World, made: i64) -> String {
    let remote = FolderRemote(w.remote());
    let mut sync = remote.head("_forever_").unwrap().sync.unwrap();
    sync.created_at = made;
    let name = format!("upload.PC-{made}-{}", &sync.hash[..8]);
    remote.put_superseded("_forever_", &name, &sync).unwrap();
    name
}

/// The spare copies and earlier uploads left in the storage.
fn kept_copies(w: &World) -> Vec<String> {
    FolderRemote(w.remote()).list_superseded("_forever_").unwrap().into_iter().map(|(name, _)| name).collect()
}

#[test]
fn history_goes_back_a_week_keeping_the_newest_upload_of_each_day() {
    let w = World::new();
    let (pc, _) = synced_pair(&w);
    let now = pieces::now();
    let today = now.div_euclid(DAY) * DAY;
    // Six from today (UTC): the newest five stay whatever, and with today covered by them the sixth goes.
    let newest: Vec<String> = (2..=6).map(|i| earlier_upload(&w, today + i * 60)).collect();
    let sixth = earlier_upload(&w, today + 60);
    let (early, late) = (earlier_upload(&w, today - 3 * DAY + 3_600), earlier_upload(&w, today - 3 * DAY + 7_200));
    let (day5, day6) = (earlier_upload(&w, today - 5 * DAY + 3_600), earlier_upload(&w, today - 6 * DAY + 3_600));
    let too_old = earlier_upload(&w, today - 9 * DAY + 3_600);
    // Spare copies go by count alone, however old.
    let mut spare = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap();
    spare.created_at = now - 40 * DAY;
    FolderRemote(w.remote()).put_superseded("_forever_", "Mac-1", &spare).unwrap();

    pc.remove_backup().unwrap(); // a cleanup
    let left = kept_copies(&w);
    for name in newest.iter().chain([&late, &day5, &day6]).map(String::as_str).chain(["Mac-1"]) {
        assert!(left.iter().any(|n| n == name), "{name} kept: {left:?}");
    }
    for name in [&sixth, &early, &too_old] {
        assert!(!left.contains(name), "{name} gone: {left:?}");
    }
}

#[test]
fn a_month_of_history_keeps_the_newest_upload_of_each_week_until_a_week_is_chosen_again() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    mac.set_keep_days(30).unwrap(); // chosen on the Mac, kept by the PC's cleanup
    let now = pieces::now();
    let week = now.div_euclid(7 * DAY) * 7 * DAY;
    let newest: Vec<String> = (1..=5).map(|i| earlier_upload(&w, now - i * 60)).collect();
    let (early, late) = (earlier_upload(&w, week - 14 * DAY + 3_600), earlier_upload(&w, week - 14 * DAY + 7_200));
    let too_old = earlier_upload(&w, week - 35 * DAY + 3_600);
    pc.remove_backup().unwrap();
    let left = kept_copies(&w);
    assert!(newest.iter().chain([&late]).all(|n| left.contains(n)), "{left:?}");
    assert!(!left.contains(&early) && !left.contains(&too_old), "{left:?}");

    // Back to a week: the next cleanup lets the older ones go.
    pc.set_keep_days(7).unwrap();
    pc.remove_backup().unwrap();
    let left = kept_copies(&w);
    assert!(!left.contains(&late), "{left:?}");
    assert!(newest.iter().all(|n| left.contains(n)), "{left:?}");
}

#[test]
fn the_newest_five_earlier_uploads_stay_however_old() {
    let w = World::new();
    let (pc, _) = synced_pair(&w);
    let now = pieces::now();
    let old: Vec<String> = (0..5).map(|i| earlier_upload(&w, now - 20 * DAY - i * 60)).collect();
    pc.remove_backup().unwrap();
    assert_eq!(kept_copies(&w).len(), 5, "a client played twice a month keeps its last five");
    // A new upload keeps the one it replaces, and the oldest of the five goes.
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    let left = kept_copies(&w);
    assert_eq!(left.len(), 5, "{left:?}");
    assert!(!left.contains(&old[4]) && left.contains(&old[3]), "{left:?}");
}

#[test]
fn how_far_back_history_goes_is_one_choice_for_every_computer() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    assert_eq!(pc.keep_days().unwrap(), 7, "a week until someone chooses");
    mac.set_keep_days(30).unwrap();
    assert_eq!(pc.keep_days().unwrap(), 30);
    assert_eq!(pc.history().unwrap().keep_days, 30);
    assert!(pc.set_keep_days(14).is_err(), "a week or a month");
    assert_eq!(mac.keep_days().unwrap(), 30);
}

#[test]
fn history_turned_off_keeps_only_the_latest_and_the_backup() {
    use hearthsync_core::sync::KEEP_OFF;
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    pc.backup().unwrap();
    let now = pieces::now();
    for i in 1..=3 {
        earlier_upload(&w, now - i * 60);
    }
    let mut spare = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap();
    spare.created_at = now - 120;
    FolderRemote(w.remote()).put_superseded("_forever_", "Mac-1", &spare).unwrap();
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    mac.idle().unwrap(); // the Mac keeps its files from before the download
    assert!(!kept_copies(&w).is_empty());
    let backups = mac.data_dir.join("backups");
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 1);
    write(&backups.join(format!("_forever_-{}", now + 3 * DAY)), "settings.zip", "zip"); // taken with the clock ahead

    mac.set_keep_days(KEEP_OFF).unwrap();
    assert_eq!((pc.keep_days().unwrap(), pc.history().unwrap().keep_days), (KEEP_OFF, KEEP_OFF));
    write(&pc.flavour_dir, SV, "x = 3");
    pc.idle().unwrap(); // the next upload's cleanup
    assert_eq!(kept_copies(&w), Vec::<String>::new(), "not even the newest few");
    assert!(FolderRemote(w.remote()).get_backup("_forever_").unwrap().is_some(), "the backup stays");
    assert!(matches!(mac.idle().unwrap(), Outcome::Pulled { .. }));
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 3"));
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 0, "nor anything from before downloads");
}

#[test]
fn pieces_of_versions_let_go_get_the_whole_grace_period_whatever_the_record_says() {
    let w = World::new();
    let (pc, mut mac) = synced_pair(&w);
    mac.gc_grace = 3600;
    let remote = FolderRemote(w.remote());
    let first = remote.head("_forever_").unwrap().sync.unwrap();
    write(&pc.flavour_dir, TOC, "## Title: Changed");
    pc.idle().unwrap(); // the first addon piece is now only in the earlier upload
    let addon = first.pieces[&pieces::addon_key("MyAddon")].clone();
    assert!(!remote.head("_forever_").unwrap().sync.unwrap().pieces.values().any(|h| *h == addon));
    // The Mac noted it unused a day ago, before an upload took it up again; a backup being written elsewhere may
    // have just found it in the storage, and be about to use it.
    let record = mac.data_dir.join("_forever_.unused-pieces.json");
    let unused_since = |time: i64| fs::write(&record, serde_json::to_vec(&BTreeMap::from([(addon.clone(), time)])).unwrap()).unwrap();
    unused_since(pieces::now() - DAY);
    mac.clear_history().unwrap();
    assert!(remote.list_pieces("_forever_").unwrap().contains(&addon), "it gets the whole grace period");
    unused_since(pieces::now() - 2 * 3600);
    mac.clear_history().unwrap();
    assert!(!remote.list_pieces("_forever_").unwrap().contains(&addon), "and goes once that's over");
}

/// Runs `act` once, the first time `engine` uploads a piece: after it has looked for the ones the storage has.
fn while_uploading(engine: &mut Engine<FolderRemote>, act: impl Fn() + Send + Sync + 'static) {
    use hearthsync_core::sync::{Progress, Step};
    let done = std::sync::atomic::AtomicBool::new(false);
    engine.progress = Some(std::sync::Arc::new(move |p: &Progress| {
        if p.step == Step::Uploading && !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            act();
        }
    }));
}

#[test]
fn a_piece_announced_for_a_backup_outlives_another_computers_cleanup() {
    use std::sync::{Arc, Mutex};
    let w = World::new();
    let (mut pc, mut mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let addon = remote.head("_forever_").unwrap().sync.unwrap().pieces[&pieces::addon_key("MyAddon")].clone();
    write(&pc.flavour_dir, TOC, "## Title: Changed");
    pc.idle().unwrap(); // the addon's first piece is now only in the earlier upload
    (pc.gc_grace, mac.gc_grace) = (3600, 3600);
    // The Mac noted it unused two days ago, before the PC's upload took it up again.
    let record = mac.data_dir.join("_forever_.unused-pieces.json");
    fs::write(&record, serde_json::to_vec(&BTreeMap::from([(addon.clone(), pieces::now() - 2 * DAY)])).unwrap()).unwrap();
    // A laptop backs up that addon as it was (in the storage, so found there and not uploaded) and one of its own.
    let mut laptop = w.machine("Laptop");
    write(&laptop.flavour_dir, TOC, "## Title: Mine");
    write(&laptop.flavour_dir, "Interface/AddOns/Other/Other.toc", "## Title: Other");
    let (pc, mac) = (Arc::new(pc), Arc::new(mac));
    let survived = Arc::new(Mutex::new(None));
    let (seen, piece) = (survived.clone(), addon.clone());
    while_uploading(&mut laptop, move || {
        // Meanwhile the PC clears History and the Mac cleans up.
        pc.clear_history().unwrap();
        mac.clear_history().unwrap();
        *seen.lock().unwrap() = Some(FolderRemote(pc.remote.0.clone()).list_pieces("_forever_").unwrap().contains(&piece));
    });
    let backup = laptop.backup().unwrap();
    assert_eq!(*survived.lock().unwrap(), Some(true), "announced, it outlives the cleanups");
    let stored: BTreeSet<String> = remote.list_pieces("_forever_").unwrap().into_iter().collect();
    assert!(backup.pieces.values().all(|h| stored.contains(h)));
    assert!(laptop.history().unwrap().versions.iter().all(|v| !v.id.starts_with("copy:intent.")), "no version");
}

#[test]
fn a_piece_lost_while_a_backup_is_written_is_put_back_after() {
    let w = World::new();
    let (mut pc, _mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let addon = remote.head("_forever_").unwrap().sync.unwrap().pieces[&pieces::addon_key("MyAddon")].clone();
    write(&pc.flavour_dir, "Interface/AddOns/Other/Other.toc", "## Title: Other");
    // A cleanup elsewhere that read before the PC's announcement lets the addon's piece go once the PC has found it.
    let file = w.remote().join("_forever_/pieces").join(format!("{addon}.zip"));
    while_uploading(&mut pc, move || fs::remove_file(&file).unwrap());
    let backup = pc.backup().unwrap();
    let stored: BTreeSet<String> = remote.list_pieces("_forever_").unwrap().into_iter().collect();
    assert!(stored.contains(&addon) && backup.pieces.values().all(|h| stored.contains(h)), "put back");
}

#[test]
fn a_piece_lost_while_an_upload_is_written_is_put_back_after() {
    let w = World::new();
    let (mut pc, _mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let addon = remote.head("_forever_").unwrap().sync.unwrap().pieces[&pieces::addon_key("MyAddon")].clone();
    write(&pc.flavour_dir, SV, "x = 2");
    let file = w.remote().join("_forever_/pieces").join(format!("{addon}.zip"));
    while_uploading(&mut pc, move || fs::remove_file(&file).unwrap());
    assert!(matches!(pc.idle().unwrap(), Outcome::Uploaded { .. }));
    assert!(remote.list_pieces("_forever_").unwrap().contains(&addon), "put back before the next pass");
}

#[test]
fn an_announcement_is_no_version_and_goes_after_the_grace_period() {
    let w = World::new();
    let (mut pc, _mac) = synced_pair(&w);
    pc.backup().unwrap();
    let remote = FolderRemote(w.remote());
    let announced = || remote.list_superseded("_forever_").unwrap().into_iter().filter(|(n, _)| n.starts_with("intent.")).count();
    assert_eq!(announced(), 1);
    assert!(pc.history().unwrap().versions.iter().all(|v| !v.id.starts_with("copy:intent.")));
    pc.gc_grace = 3600;
    pc.clear_history().unwrap();
    assert_eq!(announced(), 1, "kept through the grace period: its pieces may be about to be used");
    pc.gc_grace = 0;
    pc.clear_history().unwrap();
    assert_eq!(announced(), 0, "then it goes");
}

#[test]
fn a_cleanup_letting_an_old_announcement_go_keeps_newer_ones() {
    let w = World::new();
    let (mut pc, _mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let announcements = || remote.list_superseded("_forever_").unwrap().into_iter().filter(|(n, _)| n.starts_with("intent.")).collect::<Vec<_>>();
    pc.backup().unwrap();
    let (old, mut intent) = announcements().pop().unwrap();
    intent.created_at = pieces::now() - 2 * DAY;
    remote.put_superseded("_forever_", &old, &intent).unwrap();
    pc.backup().unwrap(); // newer ones (the earlier backup's pieces, and its own), under names of their own
    assert_eq!(announcements().len(), 3);
    pc.gc_grace = 3600;
    pc.clear_history().unwrap();
    let left: Vec<String> = announcements().into_iter().map(|(name, _)| name).collect();
    assert!(left.len() == 2 && !left.contains(&old), "the old one went, the newer stayed: {left:?}");
}

#[test]
fn a_piece_lost_once_a_backup_has_checked_its_pieces_is_put_back_after_it_is_written() {
    use hearthsync_core::sync::{Progress, Step};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let w = World::new();
    let (mut pc, _mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let latest = remote.head("_forever_").unwrap().sync.unwrap();
    let dir = w.remote().join("_forever_/pieces");
    let doomed: Vec<PathBuf> =
        [&latest.pieces["settings"], &latest.pieces[&pieces::addon_key("MyAddon")]].iter().map(|h| dir.join(format!("{h}.zip"))).collect();
    write(&pc.flavour_dir, "Interface/AddOns/Other/Other.toc", "## Title: Other");
    // The settings piece goes while the backup uploads (its check before the backup is written puts it back), and the
    // addon's while that check does.
    let started = AtomicUsize::new(0);
    pc.progress = Some(std::sync::Arc::new(move |p: &Progress| {
        if p.step == Step::Uploading && p.total == 0 {
            if let Some(file) = doomed.get(started.fetch_add(1, Ordering::SeqCst)) {
                fs::remove_file(file).unwrap();
            }
        }
    }));
    let backup = pc.backup().unwrap();
    let stored: BTreeSet<String> = remote.list_pieces("_forever_").unwrap().into_iter().collect();
    assert!(backup.pieces.values().all(|h| stored.contains(h)), "all there once it's written");
}

#[test]
fn a_backup_found_missing_a_piece_once_written_puts_the_earlier_backup_back() {
    use hearthsync_core::sync::{Progress, Step};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let w = World::new();
    let (mut pc, _mac) = synced_pair(&w);
    let earlier = pc.backup().unwrap();
    // An addon the earlier backup doesn't hold, already in the storage (uploaded since), and new settings to upload.
    write(&pc.flavour_dir, "Interface/AddOns/Other/Other.toc", "## Title: Other");
    pc.idle().unwrap();
    write(&pc.flavour_dir, SV, "x = 2");
    let remote = FolderRemote(w.remote());
    let latest = remote.head("_forever_").unwrap().sync.unwrap();
    let dir = w.remote().join("_forever_/pieces");
    let mine = dir.join(format!("{}.zip", latest.pieces[&pieces::addon_key("MyAddon")]));
    let other = dir.join(format!("{}.zip", latest.pieces[&pieces::addon_key("Other")]));
    let other_toc = pc.flavour_dir.join("Interface/AddOns/Other/Other.toc");
    // MyAddon's piece goes while the settings upload (the check before writing puts it back); during that check
    // Other's goes, and Other changes here, so the check after writing can't put it back.
    let started = AtomicUsize::new(0);
    pc.progress = Some(std::sync::Arc::new(move |p: &Progress| {
        if p.step == Step::Uploading && p.total == 0 {
            match started.fetch_add(1, Ordering::SeqCst) {
                0 => fs::remove_file(&mine).unwrap(),
                1 => {
                    fs::remove_file(&other).unwrap();
                    fs::write(&other_toc, "## Title: Changed").unwrap();
                }
                _ => {}
            }
        }
    }));
    let err = pc.backup().unwrap_err();
    assert!(format!("{err:#}").contains("this backup was not kept"), "{err:#}");
    assert_eq!(remote.get_backup("_forever_").unwrap(), Some(earlier.clone()));
    let stored: BTreeSet<String> = remote.list_pieces("_forever_").unwrap().into_iter().collect();
    assert!(earlier.pieces.values().all(|h| stored.contains(h)), "and whole");
}

/// The PC's backup found missing a piece once written: MyAddon's piece goes while the settings upload (the check
/// before writing puts it back), Other's during that check and Other changes here, so the check after writing can't
/// put it back. `then` runs during that last check.
fn backup_failing_once_written(w: &World, pc: &mut Engine<FolderRemote>, then: impl Fn() + Send + Sync + 'static) {
    use hearthsync_core::sync::{Progress, Step};
    use std::sync::atomic::{AtomicUsize, Ordering};
    write(&pc.flavour_dir, "Interface/AddOns/Other/Other.toc", "## Title: Other");
    pc.idle().unwrap();
    write(&pc.flavour_dir, SV, "x = 2");
    let latest = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap();
    let dir = w.remote().join("_forever_/pieces");
    let mine = dir.join(format!("{}.zip", latest.pieces[&pieces::addon_key("MyAddon")]));
    let other = dir.join(format!("{}.zip", latest.pieces[&pieces::addon_key("Other")]));
    let other_toc = pc.flavour_dir.join("Interface/AddOns/Other/Other.toc");
    let started = AtomicUsize::new(0);
    pc.progress = Some(std::sync::Arc::new(move |p: &Progress| {
        if p.step == Step::Uploading && p.total == 0 {
            match started.fetch_add(1, Ordering::SeqCst) {
                0 => fs::remove_file(&mine).unwrap(),
                1 => {
                    fs::remove_file(&other).unwrap();
                    fs::write(&other_toc, "## Title: Changed").unwrap();
                }
                2 => then(),
                _ => {}
            }
        }
    }));
}

#[test]
fn a_failed_backup_leaves_one_another_computer_made_meanwhile() {
    let w = World::new();
    let (mut pc, mac) = synced_pair(&w);
    pc.backup().unwrap();
    let mac = std::sync::Arc::new(mac);
    let made = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (by_mac, record) = (mac.clone(), made.clone());
    backup_failing_once_written(&w, &mut pc, move || *record.lock().unwrap() = Some(by_mac.backup().unwrap()));
    assert!(pc.backup().is_err());
    let theirs = made.lock().unwrap().clone().expect("the Mac backed up meanwhile");
    assert_eq!(FolderRemote(w.remote()).get_backup("_forever_").unwrap(), Some(theirs), "the Mac's backup stays");
}

#[test]
fn a_failed_first_backup_leaves_no_backup() {
    let w = World::new();
    let (mut pc, _mac) = synced_pair(&w);
    backup_failing_once_written(&w, &mut pc, || ());
    let err = pc.backup().unwrap_err();
    assert!(format!("{err:#}").contains("this backup was not kept"), "{err:#}");
    assert_eq!(FolderRemote(w.remote()).get_backup("_forever_").unwrap(), None);
}

#[test]
fn the_earlier_backups_pieces_outlive_a_cleanup_while_a_new_backup_is_checked() {
    use hearthsync_core::sync::{Progress, Step};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let w = World::new();
    let (mut pc, mut mac) = synced_pair(&w);
    // The earlier backup holds an addon nothing else does (removed here since).
    write(&pc.flavour_dir, "Interface/AddOns/Gone/Gone.toc", "## Title: Gone");
    let earlier = pc.backup().unwrap();
    let gone = earlier.pieces[&pieces::addon_key("Gone")].clone();
    fs::remove_dir_all(pc.flavour_dir.join("Interface/AddOns/Gone")).unwrap();
    write(&pc.flavour_dir, "Interface/AddOns/Other/Other.toc", "## Title: Other");
    pc.idle().unwrap();
    write(&pc.flavour_dir, SV, "x = 2");
    // The Mac noted that addon's piece unused two days ago.
    mac.gc_grace = 3600;
    fs::write(mac.data_dir.join("_forever_.unused-pieces.json"), serde_json::to_vec(&BTreeMap::from([(gone.clone(), pieces::now() - 2 * DAY)])).unwrap()).unwrap();
    let remote = FolderRemote(w.remote());
    let latest = remote.head("_forever_").unwrap().sync.unwrap();
    let dir = w.remote().join("_forever_/pieces");
    let mine = dir.join(format!("{}.zip", latest.pieces[&pieces::addon_key("MyAddon")]));
    let other = dir.join(format!("{}.zip", latest.pieces[&pieces::addon_key("Other")]));
    let other_toc = pc.flavour_dir.join("Interface/AddOns/Other/Other.toc");
    // As before, the new backup is found missing a piece once written; meanwhile the Mac cleans up.
    let mac = std::sync::Arc::new(mac);
    let started = AtomicUsize::new(0);
    pc.progress = Some(std::sync::Arc::new(move |p: &Progress| {
        if p.step == Step::Uploading && p.total == 0 {
            match started.fetch_add(1, Ordering::SeqCst) {
                0 => fs::remove_file(&mine).unwrap(),
                1 => {
                    fs::remove_file(&other).unwrap();
                    fs::write(&other_toc, "## Title: Changed").unwrap();
                }
                2 => mac.clear_history().unwrap(),
                _ => {}
            }
        }
    }));
    assert!(pc.backup().is_err());
    assert_eq!(remote.get_backup("_forever_").unwrap(), Some(earlier.clone()));
    let stored: BTreeSet<String> = remote.list_pieces("_forever_").unwrap().into_iter().collect();
    assert!(earlier.pieces.values().all(|h| stored.contains(h)), "whole, its own addon too");
}

#[test]
fn a_backup_that_cannot_put_a_piece_back_keeps_the_earlier_backup() {
    let w = World::new();
    let (mut pc, _mac) = synced_pair(&w);
    let earlier = pc.backup().unwrap();
    let addon = earlier.pieces[&pieces::addon_key("MyAddon")].clone();
    write(&pc.flavour_dir, "Interface/AddOns/Other/Other.toc", "## Title: Other");
    // Meanwhile the addon's piece leaves the storage and the addon changes here, so it can't be put back.
    let (file, toc) = (w.remote().join("_forever_/pieces").join(format!("{addon}.zip")), pc.flavour_dir.join(TOC));
    while_uploading(&mut pc, move || {
        fs::remove_file(&file).unwrap();
        fs::write(&toc, "## Title: Newer").unwrap();
    });
    assert!(pc.backup().is_err());
    assert_eq!(FolderRemote(w.remote()).get_backup("_forever_").unwrap(), Some(earlier), "the earlier backup stays");
}

#[test]
fn clearing_history_says_so_when_a_copy_here_cannot_go_yet() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    mac.idle().unwrap(); // the Mac's files from before the download
    let snapshot = fs::read_dir(mac.data_dir.join("backups")).unwrap().next().unwrap().unwrap().path();
    let held = undeletable(&snapshot);
    let err = mac.clear_history().unwrap_err();
    assert!(format!("{err:#}").contains("could not be removed"), "{err:#}");
    assert_eq!(kept_copies(&w), Vec::<String>::new(), "the stored versions went all the same");
    drop(held);
    mac.clear_history().unwrap();
    assert!(!snapshot.exists(), "clearing again finishes it");
}

#[test]
fn clearing_history_removes_every_earlier_version_but_the_latest_and_the_backup() {
    use hearthsync_core::sync::VersionKind;
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    pc.backup().unwrap();
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap(); // an earlier upload
    mac.idle().unwrap(); // the Mac's files from before the download
    earlier_upload(&w, pieces::now() - 3600);
    let kinds = |e: &Engine<FolderRemote>| e.history().unwrap().versions.into_iter().map(|v| v.kind).collect::<Vec<_>>();
    assert!(kinds(&mac).contains(&VersionKind::EarlierUpload) && kinds(&mac).contains(&VersionKind::BeforeDownload));

    mac.clear_history().unwrap();
    assert_eq!(kinds(&mac), [VersionKind::Latest, VersionKind::Backup]);
    assert_eq!(kinds(&pc), [VersionKind::Latest, VersionKind::Backup], "on every computer");
    // Pieces only the cleared versions used go once unused for the grace period (none here).
    let remote = FolderRemote(w.remote());
    let mut used: BTreeSet<String> = remote.head("_forever_").unwrap().sync.unwrap().pieces.into_values().collect();
    used.extend(remote.get_backup("_forever_").unwrap().unwrap().pieces.into_values());
    assert_eq!(remote.list_pieces("_forever_").unwrap().into_iter().collect::<BTreeSet<_>>(), used);
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate);
    assert_eq!(mac.idle().unwrap(), Outcome::UpToDate);
    mac.clear_history().unwrap(); // with nothing left to clear
    assert_eq!(pc.keep_days().unwrap(), 7, "History stays on");
}

#[test]
fn copies_from_before_downloads_go_once_older_than_history_goes_back() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let download = |text: &str| {
        pc.idle().unwrap(); // the Mac's uploads first
        write(&pc.flavour_dir, SV, text);
        pc.idle().unwrap();
        assert!(matches!(mac.idle().unwrap(), Outcome::Pulled { .. }));
    };
    let backups = mac.data_dir.join("backups");
    // Makes the Mac's newest snapshot 8 days old.
    let age_newest = || {
        let newest = fs::read_dir(&backups).unwrap().map(|e| e.unwrap().path()).max().unwrap();
        let old = backups.join(format!("_forever_-{}", pieces::now() - 8 * DAY));
        fs::rename(&newest, &old).unwrap();
        old
    };
    mac.set_keep_days(30).unwrap();
    download("x = 2"); // the Mac keeps its files from before the download
    let old = age_newest();
    download("x = 3");
    write(&mac.flavour_dir, SV, "x = 4");
    assert!(matches!(mac.idle().unwrap(), Outcome::Uploaded { .. }));
    assert!(old.exists(), "a month's History keeps it, after a download or an upload");

    mac.set_keep_days(7).unwrap();
    write(&mac.flavour_dir, SV, "x = 5");
    assert!(matches!(mac.idle().unwrap(), Outcome::Uploaded { .. }));
    assert!(!old.exists(), "older than a week's History, after an upload");
    let old = age_newest();
    download("x = 6");
    assert!(!old.exists(), "and after a download");
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 1, "the new one stays");
}

#[test]
fn a_computer_keeps_its_last_ten_copies_from_before_downloads() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let backups = mac.data_dir.join("backups");
    let now = pieces::now();
    let earlier: Vec<PathBuf> = (1..=10).map(|i| backups.join(format!("_forever_-{}", now - i * 60))).collect();
    for dir in &earlier {
        write(dir, "settings.zip", "zip");
    }
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    mac.idle().unwrap();
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 10);
    assert!(!earlier[9].exists() && earlier[8].exists(), "the oldest goes");
}

#[test]
fn copies_dated_ahead_of_the_clock_never_push_out_a_new_one() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    // Ten taken while the Mac's clock was days ahead, since set right.
    let backups = mac.data_dir.join("backups");
    let ahead = pieces::now() + 3 * DAY;
    let wrong: Vec<PathBuf> = (0..10).map(|i| backups.join(format!("_forever_-{}", ahead + i * 60))).collect();
    for dir in &wrong {
        write(dir, "settings.zip", "zip");
    }
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    mac.idle().unwrap();
    let new = |backups: &Path| fs::read_dir(backups).unwrap().map(|e| e.unwrap().path()).find(|p| !wrong.contains(p));
    assert!(new(&backups).is_some(), "the download's own copy stays");
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 10);
    assert!(!wrong[0].exists(), "one dated ahead goes instead");
    // And stays through the cleanup after an upload.
    write(&mac.flavour_dir, SV, "x = 3");
    assert!(matches!(mac.idle().unwrap(), Outcome::Uploaded { .. }));
    assert!(new(&backups).is_some());
}

/// Keeps `dir` from being deleted until what it returns is dropped: its `settings.zip` held open with no sharing on
/// Windows, the folder read-only elsewhere.
fn undeletable(dir: &Path) -> impl Sized {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).share_mode(0).open(dir.join("settings.zip")).unwrap()
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        struct Writable(PathBuf);
        impl Drop for Writable {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        Writable(dir.to_path_buf())
    }
}

#[test]
fn a_copy_that_cannot_be_deleted_yet_never_fails_the_download() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let old = mac.data_dir.join("backups").join(format!("_forever_-{}", pieces::now() - 8 * DAY));
    write(&old, "settings.zip", "zip");
    let held = undeletable(&old);
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    assert!(matches!(mac.idle().unwrap(), Outcome::Pulled { .. }));
    assert_eq!(mac.idle().unwrap(), Outcome::UpToDate, "the download counted");
    assert!(old.exists());
    drop(held);
    write(&mac.flavour_dir, SV, "x = 3");
    assert!(matches!(mac.idle().unwrap(), Outcome::Uploaded { .. }));
    assert!(!old.exists(), "a later cleanup takes it");
}

#[test]
fn transfers_leave_no_temporary_files() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w); // an upload on the PC, a download on the Mac
    let left = |e: &Engine<FolderRemote>| fs::read_dir(e.data_dir.join("tmp").join("_forever_")).unwrap().count();
    assert_eq!((left(&pc), left(&mac)), (0, 0));
    // Nor does a download that fails.
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    let settings = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap().pieces["settings"].clone();
    fs::write(w.remote().join("_forever_/pieces").join(format!("{settings}.zip")), b"not a zip").unwrap();
    assert!(mac.idle().is_err());
    assert_eq!(left(&mac), 0);

    hearthsync_core::sync::clear_scratch(&mac.data_dir).unwrap();
    assert!(!mac.data_dir.join("tmp").exists());
    hearthsync_core::sync::clear_scratch(&mac.data_dir).unwrap(); // with nothing to clear
}

/// Makes `link` a link to the directory `target`: a symlink on Unix, a junction on Windows (which needs no
/// special rights, and is what addon developers there use).
fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(made.status.success(), "mklink /J: {}", String::from_utf8_lossy(&made.stdout));
    }
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

#[test]
fn a_linked_addon_is_left_alone_both_ways() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    write(&mac.flavour_dir, "Interface/AddOns/Dev/Dev.toc", "## Title: Dev (Mac)");
    mac.idle().unwrap();
    let dev = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap().pieces["addon:Dev"].clone();

    // The PC links a working copy in: the Mac's Dev doesn't replace it...
    let work = w.tmp.path().join("work").join("Dev");
    write(&work, "Dev.toc", "## Title: Dev (working copy)");
    let linked = pc.flavour_dir.join("Interface").join("AddOns").join("Dev");
    link_dir(&work, &linked);
    pc.idle().unwrap();
    assert!(is_link(&linked), "the link is still there");
    assert_eq!(read(&work, "Dev.toc").as_deref(), Some("## Title: Dev (working copy)"));

    // ...and isn't uploaded in its place: the Mac's stays in the sync.
    pc.launch().unwrap();
    write(&pc.flavour_dir, SV, "x = pc");
    pc.exit().unwrap();
    let head = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap();
    assert_eq!(head.machine.name, "PC");
    assert_eq!(head.pieces["addon:Dev"], dev);
    mac.idle().unwrap();
    assert_eq!(read(&mac.flavour_dir, "Interface/AddOns/Dev/Dev.toc").as_deref(), Some("## Title: Dev (Mac)"));
}

#[test]
fn links_inside_a_piece_are_never_followed() {
    let w = World::new();
    let pc = w.machine("PC");
    let outside = w.tmp.path().join("outside");
    write(&outside, "secret.txt", "private");
    write(&pc.flavour_dir, SV, "x = 1");
    write(&pc.flavour_dir, TOC, "## Title: Mine");
    // A link inside an addon leaves the whole addon out: without what the link holds it would go up broken.
    write(&pc.flavour_dir, "Interface/AddOns/Libbed/Libbed.toc", "## Title: Libbed");
    link_dir(&outside, &pc.flavour_dir.join("Interface").join("AddOns").join("Libbed").join("Libs"));
    // Inside the settings a link is skipped, even one back up the tree (which used to recurse until it crashed).
    let me = pc.flavour_dir.join("WTF").join("Account").join("ME");
    link_dir(&outside, &me.join("Linked"));
    link_dir(&pc.flavour_dir.join("WTF"), &me.join("Loop"));
    pc.idle().unwrap();

    let head = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap();
    assert!(head.pieces.contains_key("addon:MyAddon") && !head.pieces.contains_key("addon:Libbed"), "{:?}", head.pieces.keys());
    for entry in fs::read_dir(w.remote().join("_forever_").join("pieces")).unwrap() {
        let mut zip = zip::ZipArchive::new(fs::File::open(entry.unwrap().path()).unwrap()).unwrap();
        let names: Vec<String> = (0..zip.len()).map(|i| zip.by_index(i).unwrap().name().unwrap().into_owned()).collect();
        assert!(names.iter().all(|n| !n.contains("secret") && !n.contains("Loop") && !n.contains("Linked")), "{names:?}");
    }
}

#[test]
fn a_download_doesnt_write_through_a_link() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    // On the Mac a directory inside the settings is a link to somewhere else.
    let elsewhere = w.tmp.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let linked = mac.flavour_dir.join("WTF").join("Account").join("ME").join("Linked");
    link_dir(&elsewhere, &linked);
    // The PC's next session puts a file there: the Mac takes the rest of the download, but not through the link.
    pc.launch().unwrap();
    write(&pc.flavour_dir, SV, "x = 2");
    write(&pc.flavour_dir, "WTF/Account/ME/Linked/new.lua", "y = 1");
    pc.exit().unwrap();
    assert!(matches!(mac.idle().unwrap(), Outcome::Pulled { .. }));
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 2"));
    assert!(!elsewhere.join("new.lua").exists(), "nothing written through the link");
    assert!(is_link(&linked));
}

#[test]
fn a_bad_record_is_refused_as_damaged_not_a_crash() {
    use hearthsync_core::errors::{ErrorKind, kind_of};
    let w = World::new();
    let (pc, _) = synced_pair(&w);
    let path = w.remote().join("_forever_").join("head.json");
    let good: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();

    // A hash too short to take the first 8 characters of (cutting it used to crash the upload replacing it).
    let mut head = good.clone();
    head["sync"]["hash"] = "abc".into();
    fs::write(&path, head.to_string()).unwrap();
    write(&pc.flavour_dir, SV, "x = 2");
    let err = pc.idle().unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Damaged, "{err:#}");

    // A piece named to land outside AddOns (in a record otherwise in order: its sync hash matches its pieces).
    let mut head = good.clone();
    let mut map: std::collections::BTreeMap<String, String> = serde_json::from_value(good["sync"]["pieces"].clone()).unwrap();
    map.insert("addon:../../evil".into(), "0".repeat(64));
    head["sync"]["hash"] = pieces::sync_hash(&map).into();
    head["sync"]["pieces"] = serde_json::to_value(&map).unwrap();
    fs::write(&path, head.to_string()).unwrap();
    assert_eq!(kind_of(&pc.idle().unwrap_err()), ErrorKind::Damaged);

    // Pieces swapped under the sync hash this computer already knows: it would look unchanged.
    let mut swapped = good.clone();
    let other = good["sync"]["pieces"]["addon:MyAddon"].clone();
    swapped["sync"]["pieces"]["settings"] = other;
    fs::write(&path, swapped.to_string()).unwrap();
    let err = pc.idle().unwrap_err();
    assert!(kind_of(&err) == ErrorKind::Damaged && format!("{err:#}").contains("is not the hash of its pieces"), "{err:#}");

    // A spare copy like that is passed over rather than stopping History or the cleanup.
    fs::write(&path, good.to_string()).unwrap();
    let bad = w.remote().join("_forever_").join("superseded");
    fs::create_dir_all(&bad).unwrap();
    fs::write(bad.join("Mac-1.json"), head["sync"].to_string()).unwrap();
    assert!(pc.history().unwrap().versions.iter().all(|v| v.id != "copy:Mac-1"));
    pc.remove_backup().unwrap();

    // A record far larger than any HearthSync writes isn't read at all.
    fs::File::create(&path).unwrap().set_len(17 << 20).unwrap();
    assert_eq!(kind_of(&FolderRemote(w.remote()).head("_forever_").unwrap_err()), ErrorKind::Damaged);
}

#[test]
fn a_piece_that_doesnt_match_its_scan_isnt_published() {
    use hearthsync_core::errors::{ErrorKind, kind_of};
    let w = World::new();
    let (pc, _) = synced_pair(&w);
    // The settings file written a while ago, so the scan remembers it (one written just now is read anew each time).
    let sv = pc.flavour_dir.join(SV);
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options().write(true).open(&sv).unwrap().set_modified(hour_ago).unwrap();
    pc.idle().unwrap();
    let before = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap();
    // The scan's memory says the settings file holds something else: as when a file changes between the scan and
    // the zip, or changes keeping its size and time. The zip wouldn't match the hash it would go out under.
    let cache = pc.data_dir.join("_forever_.hashes.json");
    let mut hashes: serde_json::Value = serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
    hashes["files"][SV][2] = "0".repeat(64).into();
    fs::write(&cache, hashes.to_string()).unwrap();
    let err = pc.idle().unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Busy, "{err:#}");
    assert_eq!(FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap(), before, "nothing published");
    // The next try reads that piece afresh: nothing really changed, so the sync is the same files (the head may be
    // written again, as after any session) and no earlier upload is kept.
    pc.idle().unwrap();
    let after = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap();
    assert_eq!((after.hash, after.pieces), (before.hash, before.pieces));
    assert!(FolderRemote(w.remote()).list_superseded("_forever_").unwrap().is_empty());
}

#[test]
fn links_above_the_synced_folders_are_followed() {
    // A client's WTF or Interface\AddOns can be a link (a test client sharing another's, a folder on another drive),
    // and so can the whole client folder: those are the user's own set-up, so HearthSync reads and writes where they
    // point. Only links inside the synced folders are left alone. (Junctions on Windows, symlinks elsewhere.)
    let w = World::new();
    let shared = w.tmp.path().join("shared");
    write(&shared, "WTF/Account/ME/SavedVariables/MyAddon.lua", "x = 1");
    write(&shared, "AddOns/MyAddon/MyAddon.toc", "## Title: Mine");
    let pc = w.machine("PC");
    fs::remove_dir_all(pc.flavour_dir.join("WTF")).unwrap();
    link_dir(&shared.join("WTF"), &pc.flavour_dir.join("WTF"));
    fs::create_dir_all(pc.flavour_dir.join("Interface")).unwrap();
    link_dir(&shared.join("AddOns"), &pc.flavour_dir.join("Interface").join("AddOns"));
    pc.idle().unwrap();
    let head = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap();
    assert!(head.pieces.contains_key("settings") && head.pieces.contains_key("addon:MyAddon"), "{:?}", head.pieces.keys());

    // The Mac's whole client folder is a link: it downloads through it...
    let real = w.machine("Mac").flavour_dir;
    let linked = w.tmp.path().join("MacClient");
    link_dir(&real, &linked);
    let mac = Engine { flavour_dir: linked, ..w.machine("Mac") };
    mac.idle().unwrap();
    assert_eq!(read(&real, SV).as_deref(), Some("x = 1"));
    assert_eq!(read(&real, TOC).as_deref(), Some("## Title: Mine"));

    // ...and its next session comes back to the PC, written where the PC's links point, which stay links.
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = mac");
    write(&mac.flavour_dir, TOC, "## Title: Mine, v2");
    mac.exit().unwrap();
    pc.idle().unwrap();
    assert_eq!(read(&shared, "WTF/Account/ME/SavedVariables/MyAddon.lua").as_deref(), Some("x = mac"));
    assert_eq!(read(&shared, "AddOns/MyAddon/MyAddon.toc").as_deref(), Some("## Title: Mine, v2"));
    assert!(is_link(&pc.flavour_dir.join("WTF")) && is_link(&pc.flavour_dir.join("Interface").join("AddOns")));
}

/// The storage folder as one computer meets it while another acts: `after_get` runs once a piece has been read (another
/// computer acting just then), removing a damaged copy fails when `removal_fails`, and when `blind` the storage can't
/// say which copy it read.
struct Meddled<'a> {
    inner: FolderRemote,
    after_get: &'a dyn Fn(),
    removal_fails: bool,
    blind: bool,
}

impl Remote for Meddled<'_> {
    fn head(&self, f: &str) -> Result<Head> {
        self.inner.head(f)
    }
    fn put_head(&self, f: &str, head: &Head) -> Result<()> {
        self.inner.put_head(f, head)
    }
    fn list_pieces(&self, f: &str) -> Result<BTreeSet<String>> {
        self.inner.list_pieces(f)
    }
    fn piece_sizes(&self, f: &str) -> Result<BTreeMap<String, u64>> {
        self.inner.piece_sizes(f)
    }
    fn get_piece(&self, f: &str, hash: &str, dest: &Path, bytes: &dyn Fn(u64, u64)) -> Result<PieceCopy> {
        let copy = self.inner.get_piece(f, hash, dest, bytes)?;
        (self.after_get)();
        Ok(if self.blind { PieceCopy(None) } else { copy })
    }
    fn put_piece(&self, f: &str, hash: &str, src: &Path, bytes: &dyn Fn(u64, u64)) -> Result<()> {
        self.inner.put_piece(f, hash, src, bytes)
    }
    fn delete_piece(&self, f: &str, hash: &str) -> Result<()> {
        self.inner.delete_piece(f, hash)
    }
    fn delete_damaged_piece(&self, f: &str, hash: &str, copy: &PieceCopy) -> Result<bool> {
        anyhow::ensure!(!self.removal_fails, "access denied");
        self.inner.delete_damaged_piece(f, hash, copy)
    }
    fn put_superseded(&self, f: &str, name: &str, sync: &SyncState) -> Result<()> {
        self.inner.put_superseded(f, name, sync)
    }
    fn list_superseded(&self, f: &str) -> Result<Vec<(String, SyncState)>> {
        self.inner.list_superseded(f)
    }
    fn delete_superseded(&self, f: &str, name: &str) -> Result<()> {
        self.inner.delete_superseded(f, name)
    }
    fn get_backup(&self, f: &str) -> Result<Option<SyncState>> {
        self.inner.get_backup(f)
    }
    fn put_backup(&self, f: &str, backup: &SyncState) -> Result<()> {
        self.inner.put_backup(f, backup)
    }
    fn delete_backup(&self, f: &str) -> Result<()> {
        self.inner.delete_backup(f)
    }
    fn get_history_length(&self, f: &str) -> Result<Option<HistoryLength>> {
        self.inner.get_history_length(f)
    }
    fn put_history_length(&self, f: &str, length: &HistoryLength) -> Result<()> {
        self.inner.put_history_length(f, length)
    }
}

/// `name`'s engine, on the storage as `Meddled` has it.
fn meddled<'a>(w: &World, name: &str, after_get: &'a dyn Fn(), removal_fails: bool, blind: bool) -> Engine<Meddled<'a>> {
    let e = w.machine(name);
    Engine {
        remote: Meddled { inner: e.remote, after_get, removal_fails, blind },
        flavour: e.flavour,
        flavour_dir: e.flavour_dir,
        data_dir: e.data_dir,
        me: e.me,
        options: e.options,
        progress: e.progress,
        gc_grace: e.gc_grace,
    }
}

/// The PC's latest settings piece, swapped for other bytes in the storage; its path, and the real piece kept aside.
fn damaged_settings(w: &World, pc: &Engine<FolderRemote>) -> (String, PathBuf, PathBuf) {
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    let settings = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap().pieces["settings"].clone();
    let piece = w.remote().join("_forever_").join("pieces").join(format!("{settings}.zip"));
    let good = w.tmp.path().join("good.zip");
    fs::copy(&piece, &good).unwrap();
    fs::remove_file(&piece).unwrap();
    fs::write(&piece, "not the piece").unwrap();
    (settings, piece, good)
}

#[test]
fn a_good_copy_put_back_while_a_damaged_one_was_read_stays() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let (settings, piece, good) = damaged_settings(&w, &pc);
    // The Mac reads the damaged copy; just then the PC puts the real piece back.
    let put_back = || FolderRemote(w.remote()).put_piece("_forever_", &settings, &good, &|_, _| {}).unwrap();
    let err = meddled(&w, "Mac", &put_back, false, false).idle().unwrap_err();
    assert!(format!("{err:#}").contains("another copy has arrived"), "{err:#}");
    // The good copy stayed, and the Mac gets it next time.
    assert_eq!(fs::read(&piece).unwrap(), fs::read(&good).unwrap());
    assert!(matches!(mac.idle().unwrap(), Outcome::Pulled { .. }));
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 2"));
}

#[test]
fn a_damaged_copy_that_cant_be_removed_says_so() {
    let w = World::new();
    let (pc, _mac) = synced_pair(&w);
    let (settings, piece, _good) = damaged_settings(&w, &pc);
    let err = meddled(&w, "Mac", &|| {}, true, false).idle().unwrap_err();
    let shown = format!("{err:#}");
    assert!(shown.contains("Could not be removed") && shown.contains("access denied"), "{shown}");
    assert!(FolderRemote(w.remote()).list_pieces("_forever_").unwrap().contains(&settings));
    assert_eq!(fs::read_to_string(&piece).unwrap(), "not the piece");

    // A storage that can't say which copy it read removes nothing, and says what to remove.
    let err = meddled(&w, "Mac", &|| {}, false, true).idle().unwrap_err();
    assert_eq!(hearthsync_core::errors::kind_of(&err), hearthsync_core::errors::ErrorKind::Damaged);
    assert!(format!("{err:#}").contains(&format!("remove _forever_/pieces/{settings}.zip by hand")), "{err:#}");
    assert_eq!(fs::read_to_string(&piece).unwrap(), "not the piece");
}

/// `e`'s client on the storage `remote` (an engine that can also delete the client's folder).
fn on<'a>(remote: &'a FolderRemote, e: &Engine<FolderRemote>) -> Engine<&'a FolderRemote> {
    Engine {
        remote,
        flavour: e.flavour.clone(),
        flavour_dir: e.flavour_dir.clone(),
        data_dir: e.data_dir.clone(),
        me: e.me.clone(),
        options: e.options.clone(),
        progress: None,
        gc_grace: e.gc_grace,
    }
}

#[test]
fn removing_the_uploads_keeps_the_backup() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let remote = FolderRemote(w.remote());
    let backup = pc.backup().unwrap();
    // A newer upload: the one before is kept in History, and the new settings piece isn't the backup's.
    write(&pc.flavour_dir, SV, "x = 2");
    pc.idle().unwrap();
    assert!(!remote.list_superseded("_forever_").unwrap().is_empty());

    on(&remote, &pc).remove_uploads().unwrap();
    assert_eq!(remote.head("_forever_").unwrap(), Head::default());
    assert!(remote.list_superseded("_forever_").unwrap().is_empty());
    assert_eq!(remote.list_pieces("_forever_").unwrap(), backup.pieces.values().cloned().collect::<BTreeSet<_>>());
    assert_eq!(remote.get_backup("_forever_").unwrap(), Some(backup));
    // The backup still loads.
    mac.restore().unwrap();
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 1"));

    // With no backup, the client's folder goes whole.
    remote.delete_backup("_forever_").unwrap();
    on(&remote, &pc).remove_uploads().unwrap();
    assert!(!w.remote().join("_forever_").exists());
}

#[test]
fn a_cancelled_backup_stops_and_leaves_no_backup() {
    use hearthsync_core::sync::{Progress, Step};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let w = World::new();
    let (pc, _mac) = synced_pair(&w);
    write(&pc.flavour_dir, "Interface/AddOns/Big/Big.toc", "## Title: Big");
    write(&pc.flavour_dir, "Interface/AddOns/Big/Big.lua", &"x".repeat(10_000));
    let request = Arc::new(AtomicBool::new(false));
    let stop = request.clone();
    // Cancel pressed as the new piece starts going up.
    let pc = Engine { progress: Some(Arc::new(move |p: &Progress| if p.step == Step::Uploading { stop.store(true, Ordering::SeqCst) })), ..pc };
    let pieces_before = w.piece_count();
    let err = cancel::scope(&request, || pc.backup()).unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Cancelled);
    let remote = FolderRemote(w.remote());
    assert!(remote.get_backup("_forever_").unwrap().is_none(), "no backup half made");
    assert_eq!(w.piece_count(), pieces_before, "the piece cut off isn't in the storage");
    // Asked again, without a Cancel, it backs up.
    request.store(false, Ordering::SeqCst);
    let pc = Engine { progress: None, ..pc };
    pc.backup().unwrap();
    assert!(remote.get_backup("_forever_").unwrap().is_some());
}

#[test]
fn a_clients_sizes_are_what_it_would_sync_and_send() {
    let w = World::new();
    let pc = w.machine("PC");
    write(&pc.flavour_dir, SV, &"MyAddonDB = { scale = 1.0, shown = true }\n".repeat(400));
    write(&pc.flavour_dir, TOC, "## Title: Mine");
    // Something that doesn't pack smaller.
    let noise: Vec<u8> = (0..20_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    fs::write(pc.flavour_dir.join("Interface/AddOns/MyAddon/sound.ogg"), &noise).unwrap();
    // Left out like in a sync: Config.wtf (outside WTF/Account) and a .bak beside a saved file.
    write(&pc.flavour_dir, "WTF/Config.wtf", "SET a 1");
    write(&pc.flavour_dir, "WTF/Account/ME/SavedVariables/MyAddon.lua.bak", "old");

    let mut cache = pieces::PackedCache::default();
    for key in [pieces::SETTINGS.to_string(), pieces::addon_key("MyAddon")] {
        let size = cache.piece_size(&pc.flavour_dir, &key).unwrap();
        let disk: u64 = pieces::files(&pc.flavour_dir, &key).unwrap().iter().map(|(_, p)| fs::metadata(p).unwrap().len()).sum();
        assert_eq!(size.disk, disk, "{key}: the files a sync takes, as they are");
        // What it packs to is what the piece built from it takes, to the byte or nearly.
        let zip = w.tmp.path().join("piece.zip");
        pieces::build(&pc.flavour_dir, &key, &zip).unwrap();
        let built = fs::metadata(&zip).unwrap().len();
        assert!(size.packed.abs_diff(built) <= built / 100 + 64, "{key}: about {} packed, built {built}", size.packed);
    }
    assert_eq!(cache.piece_size(&pc.flavour_dir, &pieces::addon_key("Gone")).unwrap(), pieces::PieceSize::default());
}

#[test]
fn clients_sharing_one_addons_folder_put_downloads_in_one_at_a_time() {
    // Classic and Classic Era reach one AddOns folder through links (players share addons that way), and their
    // workers sync at once: downloads of one addon to both, round after round, take turns instead of swapping in
    // each other's half-made folders.
    let tmp = TempDir::new().unwrap();
    let addons = tmp.path().join("AddOns");
    fs::create_dir_all(&addons).unwrap();
    let flavours: Vec<PathBuf> = ["_classic_", "_classic_era_"].iter().map(|f| tmp.path().join("game").join(f)).collect();
    for dir in &flavours {
        fs::create_dir_all(dir.join("Interface")).unwrap();
        link_dir(&addons, &dir.join("Interface").join("AddOns"));
    }
    let key = pieces::addon_key("X");
    let files = |v: usize| -> BTreeSet<String> { (0..40).map(|n| format!("v{v}-{n}.lua")).chain(["X.toc".to_string()]).collect() };
    let zips: Vec<PathBuf> = (0..2)
        .map(|v| {
            let source = tmp.path().join(format!("source{v}"));
            for name in files(v) {
                write(&source, &format!("Interface/AddOns/X/{name}"), &format!("{name} {}", "x".repeat(4000)));
            }
            let zip = tmp.path().join(format!("x{v}.zip"));
            pieces::build(&source, &key, &zip).unwrap();
            zip
        })
        .collect();
    let rounds = 30;
    // Meanwhile a client's pass starts, over and over: it puts back what an interrupted swap left (and mustn't take
    // a swap being made for one), then reads the addons, which once there are always whole.
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let passes = {
        let (dir, finished) = (flavours[1].clone(), finished.clone());
        std::thread::spawn(move || {
            let mut seen = false;
            while !finished.load(std::sync::atomic::Ordering::SeqCst) {
                let held = pieces::hold_for_reading(&dir).map_err(|e| format!("{e:#}"))?;
                pieces::recover_interrupted(&dir, &held).map_err(|e| format!("{e:#}"))?;
                match fs::read_dir(dir.join("Interface").join("AddOns").join("X")) {
                    Ok(entries) => {
                        let there: BTreeSet<String> = entries.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
                        if there != files(0) && there != files(1) {
                            return Err(format!("read part of X: {there:?}"));
                        }
                        seen = true;
                    }
                    Err(_) if seen => return Err("read X as gone".to_string()),
                    Err(_) => {}
                }
                drop(held);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Ok::<(), String>(())
        })
    };
    let together = std::sync::Arc::new(std::sync::Barrier::new(2));
    let workers: Vec<_> = (0..2)
        .map(|v| {
            let (dir, zip, key, together) = (flavours[v].clone(), zips[v].clone(), key.clone(), together.clone());
            let copies = tmp.path().join(format!("copies{v}"));
            std::thread::spawn(move || {
                fs::create_dir_all(&copies).unwrap();
                (0..rounds)
                    .map(|round| {
                        together.wait();
                        pieces::apply(&zip, &dir, &key, &copies.join(format!("{round}.zip"))).map_err(|e| format!("{e:#}"))
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let results: Vec<Vec<Result<(), String>>> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    finished.store(true, std::sync::atomic::Ordering::SeqCst);
    for (v, applied) in results.into_iter().enumerate() {
        for (round, applied) in applied.into_iter().enumerate() {
            assert!(applied.is_ok(), "client {v}, round {round}: {}", applied.unwrap_err());
        }
    }
    passes.join().unwrap().expect("a pass's recovery failed");
    // One whole version in place, and nothing half-made beside it.
    let listed = |dir: &Path| -> BTreeSet<String> {
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
    };
    let there = listed(&addons.join("X"));
    assert!(there == files(0) || there == files(1), "a mix of versions, or part of one: {there:?}");
    assert_eq!(listed(&addons), BTreeSet::from(["X".to_string()]), "a swap's leftovers");
}

#[test]
fn a_client_reads_a_shared_addons_folder_only_between_another_clients_swaps() {
    // Classic Era's scan has listed the AddOns folder it reaches through a link (Classic reaches it too) and is
    // about to read the addons when Classic starts swapping in a new X: the old one moved aside, the new one not in
    // yet. The swap waits for the scan, which finds X rather than taking it for deleted (and uploading a sync
    // without it).
    let w = World::new();
    let addons = w.tmp.path().join("AddOns");
    write(&addons, "X/X.toc", "## Title: X");
    let (checking, checking_rx) = std::sync::mpsc::channel();
    let (go, go_rx) = std::sync::mpsc::channel::<()>();
    let pause = std::sync::Mutex::new(Some((checking, go_rx)));
    let era = Engine {
        // At its first piece, the scan says so and waits to be let go.
        progress: Some(std::sync::Arc::new(move |p: &hearthsync_core::sync::Progress| {
            if p.step == hearthsync_core::sync::Step::Checking
                && let Some((checking, go)) = pause.lock().unwrap().take()
            {
                checking.send(()).unwrap();
                go.recv().unwrap();
            }
        })),
        ..w.machine("Era")
    };
    fs::create_dir_all(era.flavour_dir.join("Interface")).unwrap();
    link_dir(&addons, &era.flavour_dir.join("Interface").join("AddOns"));
    let classic = w.tmp.path().join("Classic").join("_classic_");
    fs::create_dir_all(classic.join("Interface")).unwrap();
    link_dir(&addons, &classic.join("Interface").join("AddOns"));

    let key = pieces::addon_key("X");
    let scan = std::thread::spawn(move || era.local().map(|local| local.contains_key(&key)).map_err(|e| format!("{e:#}")));
    checking_rx.recv().unwrap();
    // Classic's swap, as its download makes it, with X away for a second.
    let swap = {
        let (classic, addons) = (classic.clone(), addons.clone());
        std::thread::spawn(move || {
            let _held = pieces::hold_for_reading(&classic).unwrap();
            fs::rename(addons.join("X"), addons.join(".hearthsync-old-X")).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(1));
            write(&addons, ".hearthsync-new-X/X.toc", "## Title: X, new");
            fs::rename(addons.join(".hearthsync-new-X"), addons.join("X")).unwrap();
            fs::remove_dir_all(addons.join(".hearthsync-old-X")).unwrap();
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(300));
    go.send(()).unwrap();
    assert_eq!(scan.join().unwrap(), Ok(true), "the scan took X for deleted");
    swap.join().unwrap();
}

#[test]
fn a_cancel_stops_a_wait_for_a_shared_folder_and_leaves_nothing_held() {
    let w = World::new();
    let classic = w.tmp.path().join("Classic").join("_classic_");
    fs::create_dir_all(classic.join("Interface").join("AddOns")).unwrap();
    let busy = pieces::hold_for_reading(&classic).unwrap();
    // Another client waits for the folder, and is cancelled while it waits.
    let request = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waiting = {
        let (classic, request) = (classic.clone(), request.clone());
        std::thread::spawn(move || cancel::scope(&request, || pieces::hold_for_reading(&classic).map(|_| ())))
    };
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!waiting.is_finished(), "it didn't wait for the folder");
    request.store(true, std::sync::atomic::Ordering::SeqCst);
    let asked = std::time::Instant::now();
    let stopped = waiting.join().unwrap().unwrap_err();
    assert_eq!(kind_of(&stopped), ErrorKind::Cancelled, "{stopped:#}");
    assert!(asked.elapsed() < std::time::Duration::from_secs(1), "the Cancel took {:?}", asked.elapsed());
    // The holder lets go as usual, and the folder is free: the cancelled wait took nothing.
    drop(busy);
    drop(pieces::hold_for_reading(&classic).unwrap());
}

#[test]
fn a_hold_is_let_go_when_the_thread_holding_it_panics() {
    let w = World::new();
    let classic = w.tmp.path().join("Classic").join("_classic_");
    fs::create_dir_all(classic.join("Interface").join("AddOns")).unwrap();
    let crashed = {
        let classic = classic.clone();
        std::thread::spawn(move || {
            let _held = pieces::hold_for_reading(&classic).unwrap();
            panic!("a download failing badly, mid-swap");
        })
        .join()
    };
    assert!(crashed.is_err());
    let asked = std::time::Instant::now();
    drop(pieces::hold_for_reading(&classic).unwrap());
    assert!(asked.elapsed() < std::time::Duration::from_secs(1), "the folders stayed held");
}

#[test]
fn links_to_a_folder_that_is_not_there_are_refused_rather_than_read_as_empty() {
    // Two clients' AddOns lead to one folder on a drive that isn't connected. Neither downloads into it (their holds
    // couldn't tell they share it), and a scan doesn't read it as empty (every addon would look deleted).
    let w = World::new();
    let drive = w.tmp.path().join("drive");
    fs::create_dir_all(drive.join("AddOns")).unwrap();
    let pc = w.machine("PC");
    let classic = w.tmp.path().join("Classic").join("_classic_");
    for dir in [&pc.flavour_dir, &classic] {
        fs::create_dir_all(dir.join("Interface")).unwrap();
        link_dir(&drive.join("AddOns"), &dir.join("Interface").join("AddOns"));
    }
    let source = w.tmp.path().join("source");
    write(&source, "Interface/AddOns/X/X.toc", "## Title: X");
    let key = pieces::addon_key("X");
    let zip = w.tmp.path().join("x.zip");
    pieces::build(&source, &key, &zip).unwrap();
    fs::remove_dir_all(&drive).unwrap();

    let refused = |e: anyhow::Error| assert!(format!("{e:#}").contains("is a link to a folder that is not there"), "{e:#}");
    for dir in [&pc.flavour_dir, &classic] {
        refused(pieces::apply(&zip, dir, &key, &w.tmp.path().join("copy.zip")).unwrap_err());
    }
    refused(pc.local().unwrap_err());
    assert!(!drive.exists(), "a download made the missing folder");
}

/// A look that says yes to nothing (`sync --dry-run`) tells that the settings guard would ask, not just that an upload
/// would.
#[test]
fn a_preview_tells_of_the_settings_guard() {
    let w = World::new();
    let (_, mac) = rich_pair(&w);
    reset_and_play(&mac);
    let Outcome::Pending { action, .. } = mac.preview().unwrap() else { panic!("nothing would be asked") };
    assert_eq!(action, Action::UploadSmaller { files: 1, previous: 30 });
}

/// A session another computer overtook (it started WoW later) only goes up as a spare copy, replacing nothing: it's
/// kept without asking, even with every upload to be asked about first.
#[test]
fn an_overtaken_session_is_kept_without_asking() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    pc.launch().unwrap();
    mac.launch().unwrap();
    write(&pc.flavour_dir, SV, "x = overtaken");
    let asks_about_uploads = |a: &Action, _: &[String]| !matches!(a, Action::Upload | Action::UploadSmaller { .. });
    assert_eq!(pc.idle_with(asks_about_uploads).unwrap(), Outcome::Superseded { by: "Mac".into() });
    let spares = FolderRemote(w.remote()).list_superseded("_forever_").unwrap();
    assert!(spares.iter().any(|(_, s)| s.machine.name == "PC"), "the PC's session is kept as a spare copy");
}

/// The UI reset by renaming WTF while WoW is closed (a common fix), HearthSync looking before WoW starts again: the
/// storage keeps its settings, and the defaults WoW writes next wait for the settings guard.
#[test]
fn settings_moved_away_while_wow_is_closed_stay_in_the_storage() {
    let w = World::new();
    let (pc, mac) = rich_pair(&w);
    fs::rename(mac.flavour_dir.join("WTF"), mac.flavour_dir.join("WTF.old")).unwrap();
    let outcome = mac.idle().unwrap();
    let latest = FolderRemote(w.remote()).head("_forever_").unwrap().sync.unwrap();
    assert!(latest.pieces.contains_key("settings"), "the storage lost its settings ({outcome:?})");
    // WoW starts afresh and writes its defaults: held by the settings guard.
    mac.launch().unwrap();
    write(&mac.flavour_dir, "WTF/Account/ME/SavedVariables/Fresh.lua", "x = fresh");
    let asks_about_shrinking = |a: &Action, _: &[String]| !matches!(a, Action::UploadSmaller { .. });
    let held = mac.idle_with(asks_about_shrinking).unwrap();
    assert!(matches!(held, Outcome::Pending { action: Action::UploadSmaller { .. }, .. }), "{held:?}");
    // Nothing replaced the PC's settings.
    pc.idle().unwrap();
    assert_eq!(read(&pc.flavour_dir, "WTF/Account/ME/SavedVariables/Addon7.lua").as_deref(), Some("x = 1"));
    assert_eq!(read(&pc.flavour_dir, "WTF/Account/ME/SavedVariables/Fresh.lua"), None);
    // "Download instead" brings them back.
    assert!(matches!(mac.keep_remote().unwrap(), Outcome::Pulled { .. }));
    assert_eq!(read(&mac.flavour_dir, "WTF/Account/ME/SavedVariables/Addon7.lua").as_deref(), Some("x = 1"));
}
