//! The single sync file: a zip of the collected files under `files/`, plus `hearthsync.json` describing it.

use crate::game;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

const MANIFEST: &str = "hearthsync.json";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Manifest {
    pub format: u32,
    pub machine_id: String,
    pub machine_name: String,
    pub flavour: String,
    /// When the WoW session these settings came from started (unix seconds).
    pub session_start: i64,
    pub created_at: i64,
    pub content_hash: String,
    pub addons: Vec<String>,
}

/// Zips what `game::collect` finds into `out`, written atomically.
pub fn build(flavour_dir: &Path, addons: &[String], mut manifest: Manifest, out: &Path) -> Result<Manifest> {
    let files = game::collect(flavour_dir, addons)?;
    manifest.format = 1;
    manifest.addons = addons.to_vec();
    manifest.content_hash = game::content_hash(&files)?;

    let part = out.with_extension("part");
    {
        let mut zip = zip::ZipWriter::new(fs::File::create(&part)?);
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file(MANIFEST, options)?;
        zip.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
        for (rel, path) in &files {
            zip.start_file(format!("files/{rel}"), options)?;
            std::io::copy(&mut fs::File::open(path)?, &mut zip)?;
        }
        zip.finish()?;
    }
    fs::rename(&part, out)?;
    Ok(manifest)
}

pub fn read_manifest(bundle: &Path) -> Result<Manifest> {
    let mut zip = zip::ZipArchive::new(fs::File::open(bundle)?)?;
    let mut text = String::new();
    zip.by_name(MANIFEST)?.read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text)?)
}

/// Only WTF/Account and the listed addon folders may be written; anything else in a bundle is refused.
fn allowed(rel: &str, addons: &[String]) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains('\\') || p.contains(':')) {
        return false;
    }
    match parts.as_slice() {
        ["WTF", "Account", _, ..] => true,
        ["Interface", "AddOns", name, _, ..] => addons.iter().any(|a| a == name),
        _ => false,
    }
}

/// Puts a bundle's files into the flavour folder. Backs up what it will touch to `backup` first. Addon
/// folders in the bundle replace the local ones whole (a new version may have dropped files); WTF files are
/// overlaid and nothing else is deleted, so a character played on only one machine survives.
pub fn apply(bundle: &Path, flavour_dir: &Path, backup: &Path) -> Result<Manifest> {
    let manifest = read_manifest(bundle)?;
    let mut zip = zip::ZipArchive::new(fs::File::open(bundle)?)?;
    let mut entries = Vec::new();
    for i in 0..zip.len() {
        let name = zip.by_index(i)?.name()?.into_owned();
        if let Some(rel) = name.strip_prefix("files/") {
            if !allowed(rel, &manifest.addons) {
                bail!("bundle has a file outside WTF/Account and its addon folders: {name}");
            }
            entries.push((i, rel.to_string()));
        }
    }

    let backup_manifest = Manifest { session_start: 0, created_at: now(), ..manifest.clone() };
    build(flavour_dir, &manifest.addons, backup_manifest, backup).context("backing up before applying")?;

    for name in &manifest.addons {
        let dir = flavour_dir.join("Interface").join("AddOns").join(name);
        if dir.is_dir() {
            fs::remove_dir_all(&dir)?;
        }
    }
    for (i, rel) in entries {
        let dest: PathBuf = rel.split('/').fold(flavour_dir.to_path_buf(), |p, part| p.join(part));
        fs::create_dir_all(dest.parent().unwrap())?;
        let part = dest.with_file_name(format!("{}.hearthsync-part", dest.file_name().unwrap().to_string_lossy()));
        std::io::copy(&mut zip.by_index(i)?, &mut fs::File::create(&part)?)?;
        fs::rename(&part, &dest)?;
    }
    Ok(manifest)
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
