//! A sync is made of pieces: one for the settings (WTF/Account) and one per addon folder. Each piece is a
//! zip named by the hash of its files, so a piece that didn't change is never uploaded or downloaded again.

use crate::errors::{ErrorKind, StorageError};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use zip::write::SimpleFileOptions;

pub const SETTINGS: &str = "settings";
const ADDON: &str = "addon:";

pub fn addon_key(name: &str) -> String {
    format!("{ADDON}{name}")
}

pub fn addon_name(key: &str) -> Option<&str> {
    key.strip_prefix(ADDON)
}

/// The folder a piece covers, relative to the flavour folder. Config.wtf is never part of a piece: it holds
/// each machine's graphics settings.
fn prefix(key: &str) -> Result<String> {
    if key == SETTINGS {
        return Ok("WTF/Account".into());
    }
    match addon_name(key) {
        Some(name) if !name.is_empty() && !name.contains(['/', '\\', ':']) && name != "." && name != ".." => {
            Ok(format!("Interface/AddOns/{name}"))
        }
        _ => bail!("not a piece: {key}"),
    }
}

fn dir_of(flavour_dir: &Path, prefix: &str) -> PathBuf {
    prefix.split('/').fold(flavour_dir.to_path_buf(), |p, part| p.join(part))
}

/// Files a client writes beside the real ones (WoW's backups, Finder's metadata). Never synced.
fn skipped(name: &str) -> bool {
    name.ends_with(".bak") || name.ends_with(".old") || name == ".DS_Store" || name.starts_with("._")
}

fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let child = format!("{rel}/{name}");
        if path.is_dir() {
            walk(&path, &child, out)?;
        } else if !skipped(&name) {
            out.push((child, path));
        }
    }
    Ok(())
}

/// The files of one piece: paths relative to the flavour folder with forward slashes, sorted.
pub fn files(flavour_dir: &Path, key: &str) -> Result<Vec<(String, PathBuf)>> {
    let prefix = prefix(key)?;
    let dir = dir_of(flavour_dir, &prefix);
    let mut out = Vec::new();
    if dir.is_dir() {
        walk(&dir, &prefix, &mut out)?;
    }
    Ok(out)
}

/// Remembers each file's hash by size and modification time, so checking 500 MB of addons for changes
/// reads only the files that changed.
#[derive(Serialize, Deserialize, Default)]
pub struct HashCache {
    files: HashMap<String, (u64, u128, String)>,
    /// Files looked at in this scan; the others are gone and drop out on save.
    #[serde(skip)]
    seen: HashSet<String>,
    /// Whether anything changed since loading, so an unchanged cache isn't written again.
    #[serde(skip)]
    changed: bool,
}

impl HashCache {
    pub fn load(path: &Path) -> HashCache {
        fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Writes the cache after a full scan: files not seen in it are gone and drop out; nothing is written
    /// when nothing changed.
    pub fn save(&mut self, path: &Path) -> Result<()> {
        let before = self.files.len();
        let seen = &self.seen;
        self.files.retain(|rel, _| seen.contains(rel));
        if !self.changed && self.files.len() == before && path.exists() {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(path, serde_json::to_vec(self)?)?;
        self.changed = false;
        Ok(())
    }

    fn file_hash(&mut self, rel: &str, path: &Path) -> Result<String> {
        self.seen.insert(rel.to_string());
        let meta = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
        let mtime = meta.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        if let Some((size, time, hash)) = self.files.get(rel) {
            if *size == meta.len() && *time == mtime {
                return Ok(hash.clone());
            }
        }
        let mut hasher = Sha256::new();
        let mut f = fs::File::open(path)?;
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let hash = hex::encode(hasher.finalize());
        self.files.insert(rel.to_string(), (meta.len(), mtime, hash.clone()));
        self.changed = true;
        Ok(hash)
    }

    /// One hash over a piece's paths and contents; None when the piece has no files.
    pub fn piece_hash(&mut self, flavour_dir: &Path, key: &str) -> Result<Option<String>> {
        let files = files(flavour_dir, key)?;
        if files.is_empty() {
            return Ok(None);
        }
        let mut all = Sha256::new();
        for (rel, path) in &files {
            all.update(rel.as_bytes());
            all.update([0]);
            all.update(self.file_hash(rel, path)?.as_bytes());
            all.update([b'\n']);
        }
        Ok(Some(hex::encode(all.finalize())))
    }
}

/// Zips one piece into `out`, written atomically.
pub fn build(flavour_dir: &Path, key: &str, out: &Path) -> Result<()> {
    let part = out.with_extension("part");
    {
        let mut zip = zip::ZipWriter::new(fs::File::create(&part)?);
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (rel, path) in files(flavour_dir, key)? {
            zip.start_file(rel, options)?;
            std::io::copy(&mut fs::File::open(path)?, &mut zip)?;
        }
        zip.finish()?;
    }
    fs::rename(&part, out)?;
    Ok(())
}

/// Checks a downloaded piece against the hash it's named by (the hash `HashCache::piece_hash` gives its files,
/// over the files in the order they were packed) before anything is applied: a piece damaged on the way, or
/// packed from files that changed meanwhile, is refused as damaged rather than put into the game.
pub fn verify(piece: &Path, key: &str, hash: &str) -> Result<()> {
    let bad = |why: String| StorageError::new(ErrorKind::Damaged, format!("piece {key} {why}; not applied"));
    let mut zip = zip::ZipArchive::new(fs::File::open(piece)?).map_err(|e| bad(format!("isn't readable ({e})")))?;
    let mut all = Sha256::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| bad(format!("isn't readable ({e})")))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(|e| bad(format!("isn't readable ({e})")))?.into_owned();
        let mut file = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = entry.read(&mut buf).map_err(|e| bad(format!("isn't readable ({e})")))?;
            if n == 0 {
                break;
            }
            file.update(&buf[..n]);
        }
        all.update(name.as_bytes());
        all.update([0]);
        all.update(hex::encode(file.finalize()).as_bytes());
        all.update([b'\n']);
    }
    if hex::encode(all.finalize()) != hash {
        return Err(bad("doesn't match its name".into()).into());
    }
    Ok(())
}

fn inside(rel: &str, prefix: &str) -> bool {
    let Some(rest) = rel.strip_prefix(prefix).and_then(|r| r.strip_prefix('/')) else { return false };
    !rest.is_empty()
        && rest.split('/').all(|p| !p.is_empty() && p != "." && p != ".." && !p.contains('\\') && !p.contains(':'))
}

/// Puts a downloaded piece into the flavour folder, backing up what it replaces into `backup` first. An
/// addon piece replaces the local folder whole (a new version may have dropped files); the settings piece is
/// overlaid and deletes nothing, so a character played on only one machine survives.
pub fn apply(piece: &Path, flavour_dir: &Path, key: &str, backup: &Path) -> Result<()> {
    let prefix = prefix(key)?;
    let mut zip = zip::ZipArchive::new(fs::File::open(piece)?)?;
    let mut entries = Vec::new();
    for i in 0..zip.len() {
        let name = zip.by_index(i)?.name()?.into_owned();
        if name.ends_with('/') {
            continue;
        }
        if !inside(&name, &prefix) {
            bail!("piece {key} has a file outside {prefix}: {name}");
        }
        entries.push((i, name));
    }

    if !files(flavour_dir, key)?.is_empty() {
        build(flavour_dir, key, backup).context("backing up before applying")?;
    }
    let dir = dir_of(flavour_dir, &prefix);
    if key == SETTINGS {
        // Overlaid file by file; each file is written beside its target and renamed over it.
        for (i, rel) in entries {
            let dest = dir_of(flavour_dir, &rel);
            fs::create_dir_all(dest.parent().unwrap())?;
            let part = dest.with_file_name(format!("{}.hearthsync-part", dest.file_name().unwrap().to_string_lossy()));
            std::io::copy(&mut zip.by_index(i)?, &mut fs::File::create(&part)?)?;
            fs::rename(&part, &dest)?;
        }
        return Ok(());
    }

    // An addon folder is unpacked next to the old one, then swapped in: a failure partway (a full disk, a
    // crash) leaves the old folder as it was.
    let parent = dir.parent().context("addon directory has no parent")?;
    let name = dir.file_name().context("addon directory has no name")?.to_string_lossy().into_owned();
    let staging = parent.join(format!(".hearthsync-new-{name}"));
    let old = parent.join(format!(".hearthsync-old-{name}"));
    recover_swap(&dir, &old);
    let _ = fs::remove_dir_all(&staging);
    let mut unpack = || -> Result<()> {
        for (i, rel) in &entries {
            let inner = rel.strip_prefix(&prefix).unwrap_or(rel).trim_start_matches('/');
            let dest = inner.split('/').fold(staging.clone(), |p, part| p.join(part));
            fs::create_dir_all(dest.parent().unwrap())?;
            std::io::copy(&mut zip.by_index(*i)?, &mut fs::File::create(&dest)?)?;
        }
        Ok(())
    };
    if let Err(e) = unpack() {
        let _ = fs::remove_dir_all(&staging);
        return Err(e.context(format!("unpacking {name}")));
    }
    if dir.exists() {
        fs::rename(&dir, &old).with_context(|| format!("moving the old {name} aside"))?;
    }
    if let Err(e) = fs::rename(&staging, &dir) {
        let _ = fs::rename(&old, &dir);
        let _ = fs::remove_dir_all(&staging);
        return Err(anyhow::Error::from(e).context(format!("putting the new {name} in place")));
    }
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

/// Undoes or finishes every addon swap a crash interrupted, and drops half-unpacked copies. Runs before the
/// addons are looked at, so an interrupted swap never looks like an uninstalled addon.
pub fn recover_interrupted(flavour_dir: &Path) {
    let addons = flavour_dir.join("Interface").join("AddOns");
    let Ok(entries) = fs::read_dir(&addons) else { return };
    for entry in entries.filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(addon) = name.strip_prefix(".hearthsync-old-") {
            recover_swap(&addons.join(addon), &entry.path());
        } else if name.starts_with(".hearthsync-new-") {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Finishes or undoes a swap a crash interrupted: the old folder comes back if the new one never landed.
fn recover_swap(dir: &Path, old: &Path) {
    if old.is_dir() {
        if dir.is_dir() {
            let _ = fs::remove_dir_all(old);
        } else {
            let _ = fs::rename(old, dir);
        }
    }
}

/// One hash for a whole sync: equal hashes mean the same pieces.
pub fn sync_hash(pieces: &BTreeMap<String, String>) -> String {
    let mut all = Sha256::new();
    for (key, hash) in pieces {
        all.update(key.as_bytes());
        all.update([0]);
        all.update(hash.as_bytes());
        all.update([b'\n']);
    }
    hex::encode(all.finalize())
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
