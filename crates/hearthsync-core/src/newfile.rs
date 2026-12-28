//! Writing a file where others write too (a shared storage folder, a game folder): through a new file nobody can
//! have prepared, renamed over the old one in one step.

use anyhow::Result;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// 32 hex digits nobody else can guess: the standard library seeds each `RandomState` from the system's random
/// source.
pub(crate) fn unguessable() -> String {
    use std::hash::{BuildHasher, Hasher};
    let state = std::collections::hash_map::RandomState::new();
    let half = |n: u64| {
        let mut hasher = state.build_hasher();
        hasher.write_u64(n);
        hasher.finish()
    };
    format!("{:016x}{:016x}", half(0), half(1))
}

/// Writes `name` in `dir` through `fill`: into a new file beside it, under a name nobody can guess that mustn't
/// exist yet (so nothing planted under a known name, a link or a second name for another file, catches the write),
/// then renamed over it, so nothing ever sees half a file. The new file's name ends in `tmp`.
pub(crate) fn write(dir: &Path, name: &str, tmp: &str, fill: impl FnOnce(&mut fs::File) -> Result<u64>) -> Result<u64> {
    let part = dir.join(format!("{name}.{}{tmp}", unguessable()));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&part)?;
    let written = fill(&mut file);
    drop(file);
    let renamed = written.and_then(|n| {
        fs::rename(&part, dir.join(name))?;
        Ok(n)
    });
    if renamed.is_err() {
        let _ = fs::remove_file(&part);
    }
    renamed
}

/// Removes the files in `dir` whose names end in `tmp` once they're a day old (plain files only, never a link):
/// what writes cut short (a crash, a computer turned off) left. As best it can, looking at no more than `most`
/// entries: any left over go another time.
pub(crate) fn clear_leftovers(dir: &Path, tmp: &str, most: usize) {
    let (Ok(list), Some(day_ago)) = (fs::read_dir(dir), SystemTime::now().checked_sub(Duration::from_secs(86_400))) else {
        return;
    };
    for path in list.take(most).flatten().map(|e| e.path()) {
        let leftover = path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(tmp));
        if leftover && fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|t| t < day_ago)) {
            let _ = fs::remove_file(&path);
        }
    }
}
