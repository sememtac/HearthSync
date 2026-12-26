use hearthsync_core::pieces;
use hearthsync_core::sync::{Engine, FolderRemote, Machine, Options, Outcome, Remote};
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
            version: "1.0.0".into(),
            flavour_dir,
            data_dir: base.join("data"),
            me: Machine { id: format!("id-{name}"), name: name.into() },
            options,
            progress: None,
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
    assert_eq!(w.piece_count(), 2, "the replaced settings piece was cleaned up");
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
    assert_eq!(FolderRemote(w.remote()).list_superseded("_forever_/1.0.0").unwrap().len(), 1);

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
    let head = FolderRemote(w.remote()).head("_forever_/1.0.0").unwrap();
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
    assert_eq!(mac.idle_with(|_| false).unwrap(), Outcome::Pending { action: Action::Upload });
    assert_eq!(mac.idle_with(|_| true).unwrap(), Outcome::Uploaded { pieces: 1 });

    let pending = Outcome::Pending { action: Action::Download { from: "Mac".into() } };
    assert_eq!(pc.idle_with(|a| *a == Action::Upload).unwrap(), pending);
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 1"), "untouched while pending");
    assert_eq!(pc.idle().unwrap(), Outcome::Pulled { from: "Mac".into(), pieces: 1 });
}

#[test]
fn each_game_version_keeps_its_own_sync() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    let mut mac_new = w.machine("Mac");
    mac_new.version = "1.1.0".into();
    // The Mac patched first and plays: its session lands under 1.1.0, not 1.0.0.
    mac_new.launch().unwrap();
    write(&mac_new.flavour_dir, SV, "x = patched");
    mac_new.exit().unwrap();
    let remote = FolderRemote(w.remote());
    assert_eq!(remote.list_versions("_forever_").unwrap(), vec!["1.0.0".to_string(), "1.1.0".to_string()]);
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate, "the PC on 1.0.0 doesn't see the 1.1.0 session");
    drop(mac);
}

#[test]
fn a_new_game_version_starts_from_the_latest_sync() {
    let w = World::new();
    let (pc, mac) = synced_pair(&w);
    pc.launch().unwrap();
    write(&pc.flavour_dir, SV, "x = last before patch");
    pc.exit().unwrap();
    // Patch day: the Mac, which never downloaded the PC's last session, is first on 1.1.0. It must pull
    // the PC's settings, not upload its own older ones.
    let mut mac_new = w.machine("Mac");
    mac_new.version = "1.1.0".into();
    assert_eq!(mac_new.idle().unwrap(), Outcome::Pulled { from: "PC".into(), pieces: 1 });
    assert_eq!(read(&mac_new.flavour_dir, SV).as_deref(), Some("x = last before patch"));
    drop(mac);
}

#[test]
fn pieces_are_shared_across_game_versions() {
    let w = World::new();
    let (pc, _mac) = synced_pair(&w);
    let before = w.piece_count();
    let mut pc_new = w.machine("PC");
    pc_new.version = "1.1.0".into();
    pc_new.launch().unwrap();
    assert_eq!(pc_new.exit().unwrap(), Outcome::Uploaded { pieces: 0 }, "nothing changed, nothing re-uploaded");
    assert_eq!(w.piece_count(), before);
    drop(pc);
}
