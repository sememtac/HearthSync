//! The shared directory as hostile ground: other computers and their sync programs write in it, so nothing planted
//! in HearthSync's folder there (a link, a device, a pipe, a huge file) may turn a read or a write into one somewhere
//! else on this computer.

use hearthsync_core::cancel;
use hearthsync_core::errors::{ErrorKind, kind_of};
use hearthsync_core::folder::FolderRemote;
use hearthsync_core::pieces;
use hearthsync_core::storage::{MAX_RECORD_BYTES, Storage};
use hearthsync_core::sync::{Head, HistoryLength, PieceCopy, Remote, SyncState};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const F: &str = "_forever_";

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The storage in a scratch folder: HearthSync's folder inside a chosen one, as the app sets it up.
fn storage(tmp: &TempDir) -> (FolderRemote, PathBuf) {
    let root = tmp.path().join("chosen").join("HearthSync");
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    (FolderRemote(root.clone()), root)
}

/// Makes `link` a link to the directory `target`: a symlink on Unix, a junction on Windows (no special rights needed).
fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(made.status.success(), "mklink /J: {}", String::from_utf8_lossy(&made.stdout));
    }
}

/// Makes `link` a link to the file `target` if this computer allows it (Windows asks for Developer Mode or an
/// administrator); whether it did. GitHub's machines allow it, so there (`CI`) the tests that need one never skip.
fn link_file(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(target, link);
    match made {
        Ok(()) => true,
        Err(e) if std::env::var_os("CI").is_some() => panic!("a file link can't be made here: {e}"),
        Err(_) => {
            eprintln!("skipped: this computer doesn't allow file links");
            false
        }
    }
}

/// Every file under `root` with its contents, not following links. Anything it can't read fails the test, rather
/// than going missing from a snapshot meant to show nothing changed.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                walk(&entry.path(), out);
            } else if kind.is_file() {
                out.insert(entry.path(), fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &mut out);
    out
}

/// A sync record in order (its hash is its pieces').
fn a_sync() -> SyncState {
    let map = BTreeMap::from([("settings".to_string(), "a".repeat(64))]);
    serde_json::from_value(json!({
        "machine": {"id": "id-PC", "name": "PC"}, "session_start": 1, "created_at": 2,
        "pieces": map, "hash": pieces::sync_hash(&map),
    }))
    .unwrap()
}

fn damaged<T>(result: anyhow::Result<T>) -> bool {
    result.is_err_and(|e| kind_of(&e) == ErrorKind::Damaged)
}

/// Runs every storage operation once, whatever each answers; the ones refused as damaged.
fn try_everything(remote: &FolderRemote, scratch: &Path) -> Vec<&'static str> {
    let piece = scratch.join("piece.zip");
    write(&piece, "piece bytes");
    let hash = "b".repeat(64);
    let sync = a_sync();
    let results = [
        ("head", damaged(remote.head(F))),
        ("put_head", damaged(remote.put_head(F, &Head::default()))),
        ("list_pieces", damaged(remote.list_pieces(F))),
        ("piece_sizes", damaged(remote.piece_sizes(F))),
        ("put_piece", damaged(remote.put_piece(F, &hash, &piece, &|_, _| {}))),
        ("get_piece", damaged(remote.get_piece(F, &hash, &scratch.join("got.zip"), &|_, _| {}))),
        ("delete_piece", damaged(remote.delete_piece(F, &hash))),
        ("put_superseded", damaged(remote.put_superseded(F, "Mac-1", &sync))),
        ("list_superseded", damaged(remote.list_superseded(F))),
        ("delete_superseded", damaged(remote.delete_superseded(F, "Mac-1"))),
        ("put_backup", damaged(remote.put_backup(F, &sync))),
        ("get_backup", damaged(remote.get_backup(F))),
        ("delete_backup", damaged(remote.delete_backup(F))),
        ("put_history_length", damaged(remote.put_history_length(F, &HistoryLength { keep_days: 30 }))),
        ("get_history_length", damaged(remote.get_history_length(F))),
        ("delete_flavour", damaged(remote.delete_flavour(F))),
    ];
    results.into_iter().filter(|(_, refused)| *refused).map(|(name, _)| name).collect()
}

#[test]
fn a_linked_folder_in_the_storage_is_refused_and_nothing_outside_changes() {
    let all = [
        "head", "put_head", "list_pieces", "piece_sizes", "put_piece", "get_piece", "delete_piece", "put_superseded",
        "list_superseded", "delete_superseded", "put_backup", "get_backup", "delete_backup", "put_history_length",
        "get_history_length", "delete_flavour",
    ];
    let cases: [(&str, &[&str]); 5] = [
        ("", &all),
        (F, &all),
        ("_forever_/pieces", &["list_pieces", "piece_sizes", "put_piece", "get_piece", "delete_piece"]),
        ("_forever_/superseded", &["put_superseded", "list_superseded", "delete_superseded"]),
        ("_forever_/backup", &["put_backup", "get_backup", "delete_backup"]),
    ];
    for (linked, refused) in cases {
        let tmp = TempDir::new().unwrap();
        let (remote, root) = storage(&tmp);
        // Somewhere else on this computer, holding what HearthSync's folders hold, so a followed link would find
        // something to read, replace or delete at any level.
        let outside = tmp.path().join("outside");
        let piece_name = format!("{}.zip", "b".repeat(64));
        for dir in [outside.clone(), outside.join(F), outside.join("pieces"), outside.join("superseded"), outside.join("backup")] {
            for name in ["head.json", "history.json", "backup.json", "Mac-1.json", piece_name.as_str(), "keep.txt"] {
                write(&dir.join(name), "someone else's file");
            }
        }
        let place = linked.split('/').filter(|p| !p.is_empty()).fold(root.clone(), |p, part| p.join(part));
        fs::create_dir_all(place.parent().unwrap()).unwrap();
        link_dir(&outside, &place);
        let before = snapshot(&outside);

        let damaged = try_everything(&remote, tmp.path());

        assert_eq!(snapshot(&outside), before, "with {linked:?} linked, something outside changed");
        for op in refused {
            assert!(damaged.contains(op), "with {linked:?} linked, {op} wasn't refused (refused: {damaged:?})");
        }
    }
}

#[test]
fn a_link_planted_where_files_used_to_be_written_catches_nothing() {
    let tmp = TempDir::new().unwrap();
    let (remote, root) = storage(&tmp);
    let victim = tmp.path().join("outside").join("victim.txt");
    write(&victim, "precious");
    let hash = "b".repeat(64);
    let flavour = root.join(F);
    // Before 0.6.6 every file was written through one known name beside it.
    let planted = [
        flavour.join("head.hearthsync-tmp"),
        flavour.join("history.hearthsync-tmp"),
        flavour.join("pieces").join(format!("{hash}.hearthsync-tmp")),
        flavour.join("backup").join("backup.hearthsync-tmp"),
        flavour.join("superseded").join("Mac-1.hearthsync-tmp"),
    ];
    for link in &planted {
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        if !link_file(&victim, link) {
            return;
        }
    }
    let piece = tmp.path().join("piece.zip");
    write(&piece, "piece bytes");

    remote.put_head(F, &Head::default()).unwrap();
    remote.put_history_length(F, &HistoryLength { keep_days: 30 }).unwrap();
    remote.put_piece(F, &hash, &piece, &|_, _| {}).unwrap();
    remote.put_backup(F, &a_sync()).unwrap();
    remote.put_superseded(F, "Mac-1", &a_sync()).unwrap();

    assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
    assert_eq!(fs::read(flavour.join("pieces").join(format!("{hash}.zip"))).unwrap(), b"piece bytes");
    assert_eq!(remote.get_history_length(F).unwrap(), Some(HistoryLength { keep_days: 30 }));
    assert_eq!(remote.get_backup(F).unwrap(), Some(a_sync()));
    // And nothing half-written is left beside them: the only temporary names are the planted links.
    let left: Vec<PathBuf> = snapshot(&root).into_keys().filter(|p| p.to_string_lossy().ends_with(".hearthsync-tmp")).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_record_or_piece_that_is_a_link_is_refused_not_read() {
    let tmp = TempDir::new().unwrap();
    let (remote, root) = storage(&tmp);
    let record = tmp.path().join("outside").join("record.json");
    write(&record, &serde_json::to_string(&a_sync()).unwrap());
    let elsewhere = tmp.path().join("outside").join("piece.zip");
    write(&elsewhere, "someone else's file");
    let hash = "c".repeat(64);
    let flavour = root.join(F);
    for dir in ["superseded", "backup", "pieces"] {
        fs::create_dir_all(flavour.join(dir)).unwrap();
    }
    for (link, target) in [
        (flavour.join("head.json"), &record),
        (flavour.join("history.json"), &record),
        (flavour.join("backup").join("backup.json"), &record),
        (flavour.join("superseded").join("Mac-1.json"), &record),
        (flavour.join("pieces").join(format!("{hash}.zip")), &elsewhere),
    ] {
        if !link_file(target, &link) {
            return;
        }
    }
    let got = tmp.path().join("got.zip");

    assert!(damaged(remote.head(F)), "head");
    assert!(damaged(remote.get_history_length(F)), "history length");
    assert!(damaged(remote.get_backup(F)), "backup");
    assert!(remote.list_superseded(F).unwrap().is_empty(), "a linked spare copy is skipped");
    assert!(damaged(remote.get_piece(F, &hash, &got, &|_, _| {})), "piece");
    assert!(!got.exists(), "nothing downloaded from where the link points");
    assert!(remote.piece_sizes(F).unwrap().is_empty(), "a link has no size of its own");
}

#[test]
fn only_a_plain_file_counts_as_a_piece_and_what_sits_in_its_place_is_cleared() {
    let tmp = TempDir::new().unwrap();
    let (remote, root) = storage(&tmp);
    let pieces = root.join(F).join("pieces");
    let (folder, linked) = ("c".repeat(64), "d".repeat(64));
    write(&pieces.join(format!("{folder}.zip")).join("inside.txt"), "x");
    let outside = tmp.path().join("outside");
    write(&outside.join("keep.txt"), "keep");
    link_dir(&outside, &pieces.join(format!("{linked}.zip")));
    assert!(remote.list_pieces(F).unwrap().is_empty(), "neither a folder nor a link is a piece");

    let piece = tmp.path().join("piece.zip");
    write(&piece, "piece bytes");
    for hash in [&folder, &linked] {
        remote.put_piece(F, hash, &piece, &|_, _| {}).unwrap();
    }

    assert_eq!(remote.list_pieces(F).unwrap(), BTreeSet::from([folder.clone(), linked.clone()]));
    assert_eq!(fs::read(pieces.join(format!("{linked}.zip"))).unwrap(), b"piece bytes");
    assert_eq!(fs::read_to_string(outside.join("keep.txt")).unwrap(), "keep", "the link went, not what it led to");
    let aside = moved_aside(&pieces, &folder);
    assert_eq!(fs::read_to_string(aside.join("inside.txt")).unwrap(), "x", "the folder was moved aside, not deleted");
}

/// The one folder moved aside from under the piece `hash`'s name.
fn moved_aside(pieces: &Path, hash: &str) -> PathBuf {
    let aside: Vec<PathBuf> = fs::read_dir(pieces)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(&format!("{hash}.zip.")))
        .collect();
    assert_eq!(aside.len(), 1, "{aside:?}");
    assert!(aside[0].to_string_lossy().ends_with(".hearthsync-aside"), "{aside:?}");
    aside[0].clone()
}

#[test]
fn removing_a_piece_clears_what_sits_in_its_place_but_deletes_nothing_inside() {
    let tmp = TempDir::new().unwrap();
    let (remote, root) = storage(&tmp);
    let pieces = root.join(F).join("pieces");
    let (empty, full, linked) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
    fs::create_dir_all(pieces.join(format!("{empty}.zip"))).unwrap();
    write(&pieces.join(format!("{full}.zip")).join("deep").join("inside.txt"), "keep me");
    let outside = tmp.path().join("outside");
    write(&outside.join("keep.txt"), "keep");
    link_dir(&outside, &pieces.join(format!("{linked}.zip")));

    for hash in [&empty, &full, &linked] {
        remote.delete_piece(F, hash).unwrap();
        assert!(fs::symlink_metadata(pieces.join(format!("{hash}.zip"))).is_err(), "something still under the name");
    }
    // The link went, not what it led to; the empty folder went; the one holding files was moved aside, whole.
    assert_eq!(fs::read_to_string(outside.join("keep.txt")).unwrap(), "keep");
    assert_eq!(fs::read_to_string(moved_aside(&pieces, &full).join("deep").join("inside.txt")).unwrap(), "keep me");
    assert_eq!(fs::read_dir(&pieces).unwrap().count(), 1, "only the folder moved aside is left");
    assert!(remote.list_pieces(F).unwrap().is_empty());
}

#[test]
fn a_damaged_copy_is_removed_only_while_it_is_the_one_read() {
    let tmp = TempDir::new().unwrap();
    let (remote, root) = storage(&tmp);
    let hash = "e".repeat(64);
    let path = root.join(F).join("pieces").join(format!("{hash}.zip"));
    write(&path, "damaged");
    let got = tmp.path().join("got.zip");
    let read = remote.get_piece(F, &hash, &got, &|_, _| {}).unwrap();

    // Another computer puts the piece back meanwhile, as every computer writes one (a new file): it stays.
    let good = tmp.path().join("good.zip");
    write(&good, "the real piece");
    remote.put_piece(F, &hash, &good, &|_, _| {}).unwrap();
    assert!(!remote.delete_damaged_piece(F, &hash, &read).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), "the real piece");

    // Still the copy read: it goes.
    let read = remote.get_piece(F, &hash, &got, &|_, _| {}).unwrap();
    assert!(remote.delete_damaged_piece(F, &hash, &read).unwrap());
    assert!(!path.exists());
    // Gone already, or a copy the storage couldn't tell apart: nothing removed.
    assert!(!remote.delete_damaged_piece(F, &hash, &read).unwrap());
    write(&path, "damaged");
    assert!(!remote.delete_damaged_piece(F, &hash, &PieceCopy(None)).unwrap());
    assert!(path.exists());
}

#[cfg(unix)]
#[test]
fn a_record_that_is_an_endless_device_or_a_pipe_is_refused_at_once() {
    let tmp = TempDir::new().unwrap();
    let (remote, root) = storage(&tmp);
    let head = root.join(F).join("head.json");
    fs::create_dir_all(head.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/dev/zero", &head).unwrap();
    assert!(damaged(remote.head(F)), "a link to a device that never ends");

    fs::remove_file(&head).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&head).status().unwrap().success());
    // Asked on another thread: a read waiting on the pipe would never come back.
    let (answer, answered) = std::sync::mpsc::channel();
    let remote = FolderRemote(root.clone());
    std::thread::spawn(move || answer.send(remote.head(F).map(|_| ()).map_err(|e| kind_of(&e))));
    let kind = answered.recv_timeout(Duration::from_secs(10)).expect("the pipe held the read up");
    assert_eq!(kind, Err(ErrorKind::Damaged), "a pipe");
}

#[test]
fn a_record_too_large_to_be_hearthsyncs_is_refused() {
    let tmp = TempDir::new().unwrap();
    let (remote, root) = storage(&tmp);
    remote.put_head(F, &Head::default()).unwrap();
    // Valid JSON padded past the cap, so only the cap refuses it.
    let mut big = b"{}".to_vec();
    big.resize(MAX_RECORD_BYTES as usize + 1, b' ');
    fs::write(root.join(F).join("head.json"), &big).unwrap();
    let err = remote.head(F).unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Damaged);
    assert!(format!("{err:#}").contains("too large"), "{err:#}");
    big.truncate(MAX_RECORD_BYTES as usize);
    fs::write(root.join(F).join("head.json"), &big).unwrap();
    assert_eq!(remote.head(F).unwrap(), Head::default(), "one byte less is read");
}

#[test]
fn leftovers_of_writes_cut_short_are_cleared_once_a_day_old() {
    let tmp = TempDir::new().unwrap();
    let (remote, root) = storage(&tmp);
    remote.put_head(F, &Head::default()).unwrap();
    let flavour = root.join(F);
    let old = flavour.join("head.json.0123456789abcdef.hearthsync-tmp");
    let fresh = flavour.join("head.json.fedcba9876543210.hearthsync-tmp");
    let before_066 = flavour.join("head.hearthsync-tmp");
    let old_piece = flavour.join("pieces").join(format!("{}.zip.0123456789abcdef.hearthsync-tmp", "b".repeat(64)));
    for path in [&old, &fresh, &before_066, &old_piece] {
        write(path, "half a file");
    }
    let two_days_ago = SystemTime::now() - Duration::from_secs(2 * 86_400);
    for path in [&old, &before_066, &old_piece] {
        fs::File::options().write(true).open(path).unwrap().set_modified(two_days_ago).unwrap();
    }

    // A write doesn't look through the folder (one holding very many files would make every write slow)...
    remote.put_head(F, &Head::default()).unwrap();
    assert!(old.exists());
    // ...the cleanup does.
    remote.tidy(F);

    assert!(!old.exists() && !before_066.exists() && !old_piece.exists(), "day-old leftovers are cleared");
    assert!(fresh.exists(), "a write still under way (on another computer, say) is left alone");
}

#[test]
fn a_cancelled_transfer_stops_and_leaves_nothing_in_the_storage() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    let tmp = TempDir::new().unwrap();
    let (remote, root) = storage(&tmp);
    let hash = "f".repeat(64);
    let src = tmp.path().join("piece.zip");
    write(&src, "piece bytes");
    let request = Arc::new(AtomicBool::new(true));
    let err = cancel::scope(&request, || remote.put_piece(F, &hash, &src, &|_, _| {})).unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Cancelled);
    let pieces = root.join(F).join("pieces");
    assert_eq!(fs::read_dir(&pieces).unwrap().count(), 0, "no piece, and no half-written file");

    write(&pieces.join(format!("{hash}.zip")), "piece bytes");
    let err = cancel::scope(&request, || remote.get_piece(F, &hash, &tmp.path().join("got.zip"), &|_, _| {})).unwrap_err();
    assert_eq!(kind_of(&err), ErrorKind::Cancelled);
}
