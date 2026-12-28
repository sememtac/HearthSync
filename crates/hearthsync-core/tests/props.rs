//! Property-based tests: generated records, archives, folder trees and History sets, each checked against a rule
//! that has to hold for every one of them (proptest; hand-written cases are in sync.rs).

use hearthsync_core::pieces::{self, HashCache};
use hearthsync_core::sync::{
    AHEAD_KEPT, CLAIM_ABANDONED, CLOCK_AHEAD, Claim, Engine, FolderRemote, HISTORY_MAX, Head, KEEP_MONTH, KEEP_WEEK, Machine,
    Options, Remote, SyncState,
};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const DAY: i64 = 86_400;

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// One computer on a shared folder in `tmp`, as in sync.rs.
fn machine(tmp: &Path, name: &str) -> Engine<FolderRemote> {
    let base = tmp.join(name);
    let flavour_dir = base.join("_forever_");
    fs::create_dir_all(flavour_dir.join("WTF")).unwrap();
    Engine {
        remote: FolderRemote(tmp.join("remote")),
        flavour: "_forever_".into(),
        flavour_dir,
        data_dir: base.join("data"),
        me: Machine { id: format!("id-{name}"), name: name.into() },
        options: Options::default(),
        progress: None,
        gc_grace: 0,
    }
}

/// A PC that has uploaded its settings and one addon.
fn uploaded(tmp: &Path) -> Engine<FolderRemote> {
    let pc = machine(tmp, "PC");
    write(&pc.flavour_dir, "WTF/Account/ME/SavedVariables/MyAddon.lua", "x = 1");
    write(&pc.flavour_dir, "Interface/AddOns/MyAddon/MyAddon.toc", "## Title: Mine");
    pc.idle().unwrap();
    pc
}

fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_sync(s: &SyncState) -> bool {
    is_hash(&s.hash) && s.pieces.iter().all(|(k, h)| pieces::is_key(k) && is_hash(h)) && s.hash == pieces::sync_hash(&s.pieces)
}

/// A name Windows keeps for a device, which no file can have there: never generated, so no test writes to a printer.
fn device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let digit = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    let numbered = digit.is_some_and(|d| d.chars().count() == 1 && d.chars().all(|c| c.is_ascii_digit() || "¹²³".contains(c)));
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered
}

/// A time as the storage could hold one: anything at all, the extremes, or around now.
fn any_time() -> impl Strategy<Value = i64> {
    let now = pieces::now();
    prop_oneof![
        2 => any::<i64>(),
        1 => prop::sample::select(vec![i64::MIN, i64::MIN + 1, -1, 0, i64::MAX - 1, i64::MAX]),
        3 => (now - 3 * DAY)..(now + 3 * DAY),
    ]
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

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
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

// 1. Records: the checks on a sync accept exactly the valid ones, and nothing in head.json makes the engine panic.

fn piece_key() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => valid_key(),
        1 => prop::sample::select(vec![
            "addon:../x", "addon:..", "addon:.", "addon:", "addon:a/b", "addon:a\\b", "addon:C:x", "Interface", "settings2", "",
            "addon:.. ", "addon:...", "addon:Big.", "addon:Big ", "addon:a?b",
        ])
        .prop_map(String::from),
    ]
}

fn valid_key() -> impl Strategy<Value = String> {
    prop_oneof![Just("settings".to_string()), "[A-Za-z0-9_!]{1,12}".prop_map(|name| format!("addon:{name}"))]
}

fn field_name() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => prop::sample::select(vec![
            "claim", "sync", "machine", "id", "name", "session_start", "created_at", "pieces", "hash", "settings_files",
            "parent", "released",
        ])
        .prop_map(String::from),
        1 => "[a-z_]{1,8}",
    ]
}

/// A JSON value of any shape, with strings like the ones records hold (hashes, piece names) mixed in.
fn any_json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        "[0-9a-f]{0,70}".prop_map(Value::from),
        piece_key().prop_map(Value::from),
        "\\PC{0,10}".prop_map(Value::from),
    ];
    leaf.prop_recursive(4, 48, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
            prop::collection::btree_map(field_name(), inner, 0..6).prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

/// A head that's valid, or broken the way a damaged or hostile one could be (a bad piece name or hash, a sync hash
/// that isn't its pieces'), with whether it's valid. Its times, and its claim's when it has one, can be anything:
/// they're the storage's word.
fn near_valid_head() -> impl Strategy<Value = (Value, bool)> {
    let hash = prop_oneof![4 => "[0-9a-f]{64}", 1 => "[0-9a-fA-F]{0,70}"];
    let map = prop::collection::btree_map(piece_key(), hash, 0..5);
    let claim = prop_oneof![
        Just(Value::Null),
        (any_time(), any::<bool>()).prop_map(|(start, released)| {
            json!({"machine": {"id": "id-Mac", "name": "Mac"}, "session_start": start, "released": released})
        }),
    ];
    (map, any::<bool>(), "[0-9a-f]{64}", any_time(), any_time(), "\\PC{0,12}", claim).prop_map(
        |(map, right, other, start, created, name, claim)| {
            let hash = if right { pieces::sync_hash(&map) } else { other };
            let valid = map.iter().all(|(k, h)| pieces::is_key(k) && is_hash(h)) && hash == pieces::sync_hash(&map);
            let sync = json!({"machine": {"id": "id-X", "name": name}, "session_start": start, "created_at": created, "pieces": map, "hash": hash});
            (json!({"claim": claim, "sync": sync}), valid)
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn a_record_is_accepted_exactly_when_it_is_valid((head, valid) in near_valid_head()) {
        prop_assert_eq!(serde_json::from_value::<Head>(head.clone()).is_ok(), valid, "{}", head);
    }

    #[test]
    fn whatever_a_record_holds_it_is_valid_or_refused(value in any_json()) {
        if let Ok(Head { sync: Some(sync), .. }) = serde_json::from_value::<Head>(value.clone()) {
            prop_assert!(valid_sync(&sync), "{}", value);
        }
        if let Ok(sync) = serde_json::from_value::<SyncState>(value.clone()) {
            prop_assert!(valid_sync(&sync), "{}", value);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn a_claim_counts_as_playing_exactly_within_its_window(start in any_time(), now in any_time(), released in any::<bool>()) {
        let claim = Claim { machine: Machine { id: "id-Mac".into(), name: "Mac".into() }, session_start: start, released };
        // The rule in arithmetic that can't overflow: not released, not further ahead than a clock could be off, and
        // not abandoned.
        let (s, n) = (i128::from(start), i128::from(now));
        let playing = !released && s <= n + i128::from(CLOCK_AHEAD) && n - s < i128::from(CLAIM_ABANDONED);
        prop_assert_eq!(claim.active_at(now), playing, "a claim from {} at {}", start, now);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(40))]

    #[test]
    fn the_engine_survives_any_head(content in prop_oneof![
        any_json().prop_map(|v| v.to_string().into_bytes()),
        near_valid_head().prop_map(|(v, _)| v.to_string().into_bytes()),
        prop::collection::vec(any::<u8>(), 0..200),
    ]) {
        let tmp = TempDir::new().unwrap();
        let pc = uploaded(tmp.path());
        fs::write(tmp.path().join("remote").join("_forever_").join("head.json"), &content).unwrap();
        // An answer or an error, never a panic.
        let _ = pc.idle();
        let _ = pc.history();
    }
}

// 2. Archives: whatever names a piece's entries have, applying it changes nothing outside the piece's own folder
// (and the backup it makes first).

/// A file or folder name every computer can hold.
fn plain_name() -> impl Strategy<Value = String> {
    "[A-Za-z0-9_]{1,8}".prop_filter("a device name", |s| !device_name(s))
}

/// Entry names for the piece whose folder is `own`: mostly inside it, with steps up and odd names mixed in.
fn entry_name(own: &'static str) -> impl Strategy<Value = String> {
    let segment = prop_oneof![
        6 => plain_name(),
        3 => Just("..".to_string()),
        // Odd names, some only to Windows: it drops a trailing dot or space from the last name in a path.
        3 => prop::sample::select(vec![".", "", "C:", "a\\b", "x:y", ".. ", "...", ". ", "a.", "x "]).prop_map(String::from),
        1 => "\\PL{1,4}",
    ];
    let root = prop_oneof![
        12 => Just(own),
        1 => Just("Interface/AddOns/Other"),
        1 => Just("Interface/AddOns"),
        1 => Just("WTF"),
        1 => Just(""),
        1 => Just("C:"),
        1 => Just("\\\\server\\share"),
    ];
    (root, prop::collection::vec(segment, 0..4)).prop_map(|(root, segments)| {
        let mut parts = vec![root.to_string()];
        parts.extend(segments);
        parts.join("/")
    })
}

/// A piece (the settings, or the addon Big): files plainly inside its folder, and one named any way at all. A
/// piece with any entry outside is refused whole, so the others stay plain for that one to get as far as writing.
fn hostile_piece() -> impl Strategy<Value = (bool, Vec<(String, Vec<u8>)>)> {
    any::<bool>().prop_flat_map(|settings| {
        let own = if settings { "WTF/Account" } else { "Interface/AddOns/Big" };
        let data = || prop::collection::vec(any::<u8>(), 0..48);
        let plain = prop::collection::vec((plain_name().prop_map(move |name| format!("{own}/{name}")), data()), 0..3);
        (Just(settings), plain, entry_name(own), data()).prop_map(|(settings, mut entries, odd, data)| {
            entries.push((odd, data));
            (settings, entries)
        })
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn a_piece_never_writes_outside_its_folder((settings, entries) in hostile_piece()) {
        let tmp = TempDir::new().unwrap();
        let game = tmp.path().join("game");
        write(&game, "Interface/AddOns/Big/Big.toc", "## Title: Big");
        write(&game, "Interface/AddOns/Other/Other.toc", "## Title: Other");
        write(&game, "WTF/Account/ME/SavedVariables/Big.lua", "x = 1");
        write(&game, "WTF/Config.wtf", "SET gxApi \"d3d11\"");
        write(tmp.path(), "outside/keep.txt", "untouched");
        let zip = tmp.path().join("piece.zip");
        {
            let mut out = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
            for (name, data) in &entries {
                if out.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).is_ok() {
                    out.write_all(data).unwrap();
                }
            }
            out.finish().unwrap();
        }
        let before = snapshot(tmp.path());
        let (key, own) = if settings {
            ("settings", game.join("WTF").join("Account"))
        } else {
            ("addon:Big", game.join("Interface").join("AddOns").join("Big"))
        };
        let backup = tmp.path().join("backup.zip");
        let _ = pieces::apply(&zip, &game, key, &backup);
        let after = snapshot(tmp.path());
        for (path, data) in &after {
            if before.get(path) != Some(data) && *path != backup {
                prop_assert!(path.starts_with(&own), "{} changed, outside {}", path.display(), own.display());
            }
        }
        for path in before.keys().filter(|p| !after.contains_key(*p)) {
            prop_assert!(path.starts_with(&own), "{} went, outside {}", path.display(), own.display());
        }
    }
}

// 3. Folder trees with links: scanning always ends, never goes through a link below the synced folder (nor
// through a linked addon folder), and the linked-addon test agrees with what's there.

#[derive(Debug, Clone)]
enum Made {
    Dir,
    File,
    /// A link to: 0 somewhere outside, 1 the client folder, 2 the piece's own folder (a loop), 3 the folder
    /// holding it.
    Link(u8),
}

fn tree() -> impl Strategy<Value = Vec<(bool, Vec<&'static str>, Made)>> {
    let made = prop_oneof![3 => Just(Made::Dir), 3 => Just(Made::File), 2 => (0u8..4).prop_map(Made::Link)];
    let path = prop::collection::vec(prop::sample::select(vec!["a", "b", "c"]), 0..3);
    prop::collection::vec((any::<bool>(), path, made), 0..8)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn scanning_never_follows_a_link(
        addon_link in prop::option::weighted(0.4, prop_oneof![2 => Just(0u8), 1 => Just(1u8), 1 => Just(2u8)]),
        ops in tree(),
    ) {
        let tmp = TempDir::new().unwrap();
        let game = tmp.path().join("game");
        let outside = tmp.path().join("outside");
        write(&outside, "secret.txt", "private");
        let addon = game.join("Interface").join("AddOns").join("Tree");
        let account = game.join("WTF").join("Account");
        fs::create_dir_all(&addon).unwrap();
        fs::create_dir_all(&account).unwrap();
        // The addon folder can itself be a link: to somewhere outside (most often), the client folder or AddOns.
        if let Some(to) = addon_link {
            let target = match to { 0 => outside.clone(), 1 => game.clone(), _ => game.join("Interface").join("AddOns") };
            fs::remove_dir(&addon).unwrap();
            link_dir(&target, &addon);
        }
        for (in_addon, path, made) in &ops {
            let root = if *in_addon { &addon } else { &account };
            let place = path.iter().fold(root.clone(), |p, part| p.join(part));
            // Already there, inside a link (its target isn't ours to change), or under a file: skipped.
            let blocked = place.ancestors().skip(1).take_while(|p| p.starts_with(root)).any(|p| is_link(p) || p.is_file());
            if fs::symlink_metadata(&place).is_ok() || blocked {
                continue;
            }
            fs::create_dir_all(place.parent().unwrap()).unwrap();
            match made {
                Made::Dir => fs::create_dir_all(&place).unwrap(),
                Made::File => fs::write(&place, "x").unwrap(),
                Made::Link(to) => {
                    let target = match to {
                        0 => outside.clone(),
                        1 => game.clone(),
                        2 => root.clone(),
                        _ => root.parent().unwrap().to_path_buf(),
                    };
                    link_dir(&target, &place);
                }
            }
        }
        for (key, root) in [("addon:Tree", &addon), ("settings", &account)] {
            let listed = pieces::files(&game, key).unwrap();
            for (_, path) in &listed {
                prop_assert!(path.starts_with(root), "{} isn't under {}", path.display(), root.display());
                let below: Vec<&Path> = path.ancestors().take_while(|p| *p != root.as_path()).collect();
                prop_assert!(below.iter().all(|p| !is_link(p)), "{} goes through a link", path.display());
            }
            HashCache::default().piece_hash(&game, key).unwrap();
        }
        if is_link(&addon) {
            prop_assert!(pieces::files(&game, "addon:Tree").unwrap().is_empty(), "a linked addon folder lists files");
        }
        prop_assert_eq!(pieces::linked(&game, "addon:Tree"), is_link(&addon) || holds_link(&addon));
    }
}

/// Whether there's a link anywhere in `dir`, not following any.
fn holds_link(dir: &Path) -> bool {
    fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let kind = e.file_type().unwrap();
        kind.is_symlink() || (kind.is_dir() && holds_link(&e.path()))
    })
}

// 4. History cleanup keeps exactly what's promised: the newest 5 earlier uploads whatever their age, then the
// newest of each day (UTC) for a week and of each week (UTC) after that, within how far back History goes; the
// newest 5 spare copies; and every piece the latest sync uses.

/// An age in seconds, kept an hour clear of the 7 and 30 day lines (the engine's clock reads a moment later).
fn age() -> impl Strategy<Value = i64> {
    (60i64..45 * DAY).prop_filter("clear of a line", |a| (a - 7 * DAY).abs() > 3600 && (a - 30 * DAY).abs() > 3600)
}

/// What cleanup keeps of these earlier uploads (name, when made): the rule, written out again.
fn expected_earlier(uploads: &[(String, i64)], now: i64, keep_days: u32) -> BTreeSet<String> {
    let mut newest_first = uploads.to_vec();
    newest_first.sort_by_key(|(_, made)| std::cmp::Reverse(*made));
    let mut slots = BTreeSet::new();
    let mut kept = BTreeSet::new();
    for (rank, (name, made)) in newest_first.iter().enumerate() {
        let age = now.saturating_sub(*made).max(0);
        let slot = if age < 7 * DAY {
            Some((0, made.div_euclid(DAY)))
        } else if age < i64::from(keep_days) * DAY {
            Some((1, made.div_euclid(7 * DAY)))
        } else {
            None
        };
        let newest_in_slot = slot.is_some_and(|s| slots.insert(s));
        if rank < 5 || newest_in_slot {
            kept.insert(name.clone());
        }
    }
    kept
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(40))]

    #[test]
    fn cleanup_keeps_exactly_what_history_promises(
        earlier in prop::collection::btree_set(age(), 0..14),
        spares in prop::collection::btree_set(age(), 0..8),
        month in any::<bool>(),
    ) {
        let tmp = TempDir::new().unwrap();
        let pc = uploaded(tmp.path());
        let remote = FolderRemote(tmp.path().join("remote"));
        let latest = remote.head("_forever_").unwrap().sync.unwrap();
        let keep_days = if month { KEEP_MONTH } else { KEEP_WEEK };
        pc.set_keep_days(keep_days).unwrap();
        let now = pieces::now();
        let record = |name: String, made: i64| {
            let mut sync = latest.clone();
            sync.created_at = made;
            remote.put_superseded("_forever_", &name, &sync).unwrap();
            (name, made)
        };
        let earlier: Vec<(String, i64)> =
            earlier.iter().map(|age| record(format!("upload.PC-{}-{}", now - age, &latest.hash[..8]), now - age)).collect();
        let spares: Vec<(String, i64)> = spares.iter().map(|age| record(format!("Mac-{}", now - age), now - age)).collect();

        pc.remove_backup().unwrap(); // a cleanup

        let left: BTreeSet<String> = remote.list_superseded("_forever_").unwrap().into_iter().map(|(n, _)| n).collect();
        let earlier_left: BTreeSet<String> = left.iter().filter(|n| n.starts_with("upload.")).cloned().collect();
        prop_assert_eq!(earlier_left, expected_earlier(&earlier, now, keep_days));
        let mut newest_spares = spares.clone();
        newest_spares.sort_by_key(|(_, made)| std::cmp::Reverse(*made));
        let expected_spares: BTreeSet<String> = newest_spares.into_iter().take(5).map(|(n, _)| n).collect();
        let spares_left: BTreeSet<String> = left.iter().filter(|n| !n.starts_with("upload.")).cloned().collect();
        prop_assert_eq!(spares_left, expected_spares);
        let stored = remote.list_pieces("_forever_").unwrap();
        prop_assert!(latest.pieces.values().all(|h| stored.contains(h)), "a piece of the latest sync went");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn cleanup_takes_whatever_time_a_record_holds(times in prop::collection::vec(any_time(), 1..8)) {
        let tmp = TempDir::new().unwrap();
        let pc = uploaded(tmp.path());
        let remote = FolderRemote(tmp.path().join("remote"));
        let latest = remote.head("_forever_").unwrap().sync.unwrap();
        for (i, made) in times.iter().enumerate() {
            let sync = SyncState { created_at: *made, session_start: *made, ..latest.clone() };
            remote.put_superseded("_forever_", &format!("upload.Mac-{i}-{}", &latest.hash[..8]), &sync).unwrap();
            remote.put_superseded("_forever_", &format!("Mac-{i}"), &sync).unwrap();
        }
        let now = pieces::now();
        // A cleanup, then History: answers either way, never a panic, and the latest sync keeps its pieces.
        pc.remove_backup().unwrap();
        pc.history().unwrap();
        let stored = remote.list_pieces("_forever_").unwrap();
        prop_assert!(latest.pieces.values().all(|h| stored.contains(h)), "a piece of the latest sync went");
        // And History keeps no more than it promises, whatever the times say (a minute's grace for the clock
        // moving on during the cleanup).
        let left = remote.list_superseded("_forever_").unwrap();
        prop_assert!(left.len() <= HISTORY_MAX);
        let ahead = left.iter().filter(|(_, s)| s.created_at > now.saturating_add(CLOCK_AHEAD + 60)).count();
        prop_assert!(ahead <= AHEAD_KEPT, "{} kept from ahead", ahead);
    }
}
