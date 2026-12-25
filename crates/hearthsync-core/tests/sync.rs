use hearthsync_core::bundle::{self, Manifest};
use hearthsync_core::sync::{Engine, FolderRemote, Machine, Outcome};
use std::fs;
use std::path::Path;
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
    _tmp: TempDir,
    remote: std::path::PathBuf,
}

impl World {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let remote = tmp.path().join("remote");
        World { remote, _tmp: tmp }
    }

    fn machine(&self, name: &str) -> Engine<FolderRemote> {
        let base = self.remote.parent().unwrap().join(name);
        let flavour_dir = base.join("_forever_");
        fs::create_dir_all(flavour_dir.join("WTF")).unwrap();
        Engine {
            remote: FolderRemote(self.remote.clone()),
            flavour: "_forever_".into(),
            flavour_dir,
            data_dir: base.join("data"),
            me: Machine { id: format!("id-{name}"), name: name.into() },
            addons: vec!["MyAddon".into()],
        }
    }
}

const SV: &str = "WTF/Account/ME/SavedVariables/MyAddon.lua";

#[test]
fn first_upload_then_pull_on_the_other_machine() {
    let w = World::new();
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    write(&pc.flavour_dir, SV, "x = 1");
    write(&pc.flavour_dir, "Interface/AddOns/MyAddon/MyAddon.toc", "## Title: Mine");
    write(&pc.flavour_dir, "WTF/Config.wtf", "SET GxApi \"d3d11\"");
    write(&pc.flavour_dir, "WTF/Account/ME/SavedVariables/MyAddon.lua.bak", "old");

    assert_eq!(pc.idle().unwrap(), Outcome::Uploaded);
    assert_eq!(mac.idle().unwrap(), Outcome::Pulled { from: "PC".into() });
    assert_eq!(read(&mac.flavour_dir, SV).as_deref(), Some("x = 1"));
    assert!(read(&mac.flavour_dir, "Interface/AddOns/MyAddon/MyAddon.toc").is_some());
    assert_eq!(read(&mac.flavour_dir, "WTF/Config.wtf"), None, "Config.wtf never syncs");
    assert_eq!(read(&mac.flavour_dir, "WTF/Account/ME/SavedVariables/MyAddon.lua.bak"), None);
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate);
    assert_eq!(mac.idle().unwrap(), Outcome::UpToDate);
}

#[test]
fn a_session_uploads_on_exit_and_the_other_machine_pulls_it() {
    let w = World::new();
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    write(&pc.flavour_dir, SV, "x = 1");
    pc.idle().unwrap();
    mac.idle().unwrap();

    assert_eq!(mac.launch().unwrap(), Outcome::Claimed { warnings: vec![] });
    assert_eq!(pc.idle().unwrap(), Outcome::UpToDate, "nothing new while the Mac plays");
    write(&mac.flavour_dir, SV, "x = 2");
    assert_eq!(mac.exit().unwrap(), Outcome::Uploaded);
    assert_eq!(pc.idle().unwrap(), Outcome::Pulled { from: "Mac".into() });
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 2"));
}

#[test]
fn the_newer_login_wins_and_the_kicked_session_is_kept_aside() {
    let w = World::new();
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    write(&pc.flavour_dir, SV, "x = 1");
    pc.idle().unwrap();
    mac.idle().unwrap();

    pc.launch().unwrap();
    let Outcome::Claimed { warnings } = mac.launch().unwrap() else { panic!() };
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    write(&pc.flavour_dir, SV, "x = kicked");
    assert_eq!(pc.exit().unwrap(), Outcome::Superseded { by: "Mac".into() });
    let names: Vec<_> = fs::read_dir(w.remote.join("_forever_/superseded")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "{names:?}");

    write(&mac.flavour_dir, SV, "x = winner");
    assert_eq!(mac.exit().unwrap(), Outcome::Uploaded);
    assert_eq!(pc.idle().unwrap(), Outcome::Pulled { from: "Mac".into() });
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = winner"));
}

#[test]
fn a_character_on_only_one_machine_survives_a_pull() {
    let w = World::new();
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    write(&pc.flavour_dir, SV, "x = 1");
    pc.idle().unwrap();
    mac.idle().unwrap();

    write(&pc.flavour_dir, "WTF/Account/ME/Realm/PcOnly/AddOns.txt", "MyAddon: enabled");
    mac.launch().unwrap();
    write(&mac.flavour_dir, SV, "x = 2");
    mac.exit().unwrap();
    // The PC played without the app running (no launch seen), then the Mac's session landed: the Mac wins,
    // and the PC's files are kept in a superseded copy and a local backup.
    pc.idle().unwrap();
    assert_eq!(read(&pc.flavour_dir, SV).as_deref(), Some("x = 2"));
    assert!(read(&pc.flavour_dir, "WTF/Account/ME/Realm/PcOnly/AddOns.txt").is_some());
    assert_eq!(fs::read_dir(pc.data_dir.join("backups")).unwrap().count(), 1);
}

#[test]
fn an_unseen_local_session_uploads_when_nothing_changed_remotely() {
    let w = World::new();
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    write(&pc.flavour_dir, SV, "x = 1");
    pc.idle().unwrap();
    mac.idle().unwrap();
    write(&mac.flavour_dir, SV, "x = played offline");
    assert_eq!(mac.idle().unwrap(), Outcome::Uploaded);
    assert_eq!(pc.idle().unwrap(), Outcome::Pulled { from: "Mac".into() });
}

#[test]
fn an_addon_folder_is_replaced_whole() {
    let w = World::new();
    let (pc, mac) = (w.machine("PC"), w.machine("Mac"));
    write(&pc.flavour_dir, "Interface/AddOns/MyAddon/New.lua", "new");
    write(&mac.flavour_dir, "Interface/AddOns/MyAddon/Dropped.lua", "stale");
    write(&mac.flavour_dir, "Interface/AddOns/Other/Other.lua", "untouched");
    pc.idle().unwrap();
    mac.idle().unwrap();
    assert!(read(&mac.flavour_dir, "Interface/AddOns/MyAddon/New.lua").is_some());
    assert_eq!(read(&mac.flavour_dir, "Interface/AddOns/MyAddon/Dropped.lua"), None);
    assert!(read(&mac.flavour_dir, "Interface/AddOns/Other/Other.lua").is_some());
}

#[test]
fn a_bundle_cannot_write_outside_its_folders() {
    let tmp = TempDir::new().unwrap();
    let evil = tmp.path().join("evil.zip");
    {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(fs::File::create(&evil).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        let m = Manifest {
            format: 1, machine_id: "x".into(), machine_name: "x".into(), flavour: "_forever_".into(),
            session_start: 0, created_at: 0, content_hash: String::new(), addons: vec![],
        };
        zip.start_file("hearthsync.json", opts).unwrap();
        zip.write_all(&serde_json::to_vec(&m).unwrap()).unwrap();
        zip.start_file("files/WTF/Config.wtf", opts).unwrap();
        zip.write_all(b"SET evil 1").unwrap();
        zip.finish().unwrap();
    }
    let dir = tmp.path().join("_forever_");
    fs::create_dir_all(dir.join("WTF")).unwrap();
    assert!(bundle::apply(&evil, &dir, &tmp.path().join("backup.zip")).is_err());
    assert_eq!(read(&dir, "WTF/Config.wtf"), None);
}
