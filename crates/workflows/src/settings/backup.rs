//! Backups of the settings file and recovery from them.
//!
//! Every [`Settings::save`](super::Settings::save) first keeps the file it is about to
//! replace:
//!
//! * `<file>.bak`: the previous version, refreshed on every save that changes something.
//! * `<file>.weekly`: refreshed with the previous version when missing or older than
//!   [`WEEKLY_MAX_AGE`], so a bad change that was saved several times in a row still leaves
//!   an older copy behind.
//!
//! A file that is not valid TOML is never copied over a backup. Backups are best effort: a
//! failure is logged and never stops the save itself.
//!
//! When the main file cannot be parsed, [`Settings::load_or_recover`](super::Settings::load_or_recover)
//! moves it aside to `<file>.corrupt-<unix time>` (never deleted, never overwritten) and
//! restores `.bak`, then `.weekly`, before falling back to defaults.

use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use super::io::atomic_write;

/// How old the weekly copy may get before a save replaces it.
pub const WEEKLY_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!("{name}{suffix}"))
}

/// `<file>.bak`.
pub fn bak_path(path: &Path) -> PathBuf {
    sibling(path, ".bak")
}

/// `<file>.weekly`.
pub fn weekly_path(path: &Path) -> PathBuf {
    sibling(path, ".weekly")
}

/// Keeps the current contents of `path` as backups before it is replaced by `new_text`.
/// Returns what went wrong, for the log; the caller saves regardless.
pub(super) fn rotate_before_save(path: &Path, new_text: &str, now: SystemTime) -> Vec<String> {
    let mut problems = Vec::new();
    let previous = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return problems,
        Err(e) => {
            problems.push(format!("cannot read {} to back it up: {e}", path.display()));
            return problems;
        }
    };
    // Never let a broken file replace a good backup.
    if previous.parse::<toml::Table>().is_err() {
        problems.push(format!("{} is not valid TOML, so it was not backed up", path.display()));
        return problems;
    }
    let bak = bak_path(path);
    if previous != new_text
        && let Err(e) = atomic_write(&bak, previous.as_bytes())
    {
        problems.push(format!("cannot write {}: {e}", bak.display()));
    }
    let weekly = weekly_path(path);
    let due = match std::fs::metadata(&weekly).and_then(|m| m.modified()) {
        Ok(modified) => now.duration_since(modified).is_ok_and(|age| age >= WEEKLY_MAX_AGE),
        Err(_) => true,
    };
    if due && let Err(e) = atomic_write(&weekly, previous.as_bytes()) {
        problems.push(format!("cannot write {}: {e}", weekly.display()));
    }
    problems
}

/// Moves an unreadable settings file to `<file>.corrupt-<stamp>` (with `-2`, `-3`, ... if
/// that exists) and returns the new path. Never overwrites anything.
pub(super) fn move_aside(path: &Path, now: SystemTime) -> std::io::Result<PathBuf> {
    let stamp = now.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let base = sibling(path, &format!(".corrupt-{stamp}"));
    let mut target = base.clone();
    for n in 2.. {
        if !target.exists() {
            break;
        }
        target = sibling(&base, &format!("-{n}"));
    }
    std::fs::rename(path, &target)?;
    Ok(target)
}

/// The backups to try, in order.
pub(super) fn candidates(path: &Path) -> [PathBuf; 2] {
    [bak_path(path), weekly_path(path)]
}
