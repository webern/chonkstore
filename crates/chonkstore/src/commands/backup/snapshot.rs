//! The snapshot a backup takes of the records of the chonks, so that the backup can be read
//! without them.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use super::unavailable;
use crate::error::{InContext, Result, Traced};
use crate::model::{DEFAULT_TEMP_SUFFIX, Day, shared_temp_path};
use crate::records::{Exported, Records};
use crate::store::flush_all;

/// Has `records` copy themselves into `backups/<YYYYMMDD>-<first 8 characters of state>/` in the
/// backup directory `root`, and gives that directory and what the records say they copied.
/// `state` is what names the state of the records, which for git is the hash of a commit.
///
/// The files are written to a temp directory beside it, flushed, and renamed into place, so a
/// snapshot is whole or absent. A second backup on the same day at the same state replaces the
/// snapshot of the first with the records as they are now, which can differ: for records in git
/// the log has a line more, and files not committed may have changed.
pub(super) fn take(
    root: &Path,
    records: &dyn Records,
    day: Day,
    state: &str,
) -> Result<(PathBuf, Exported)> {
    let name = format!(
        "{}-{}",
        day.to_string().replace('-', ""),
        state.get(..8).unwrap_or(state)
    );
    let backups = root.join("backups");
    let snapshot = backups.join(&name);
    let temp = shared_temp_path(&snapshot);
    let failed = || format!("taking the snapshot {}", snapshot.display());
    sweep(&backups)
        .and_then(|()| Ok(fs::create_dir(&temp)?))
        .map_err(unavailable(failed()))?;
    let exported = records.export(&temp).in_context(failed)?;
    flush_dir(&temp)
        .and_then(|()| replace(&backups, &temp, &snapshot))
        .map_err(unavailable(failed()))?;
    Ok((snapshot, exported))
}

/// Creates `backups`, and removes the temp directories a backup that was stopped left in it, which
/// are those whose names end in [`DEFAULT_TEMP_SUFFIX`]. The backup that calls this holds the
/// lock, so none of them is in use.
fn sweep(backups: &Path) -> Result<(), Traced> {
    fs::create_dir_all(backups)?;
    for entry in fs::read_dir(backups)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .ends_with(DEFAULT_TEMP_SUFFIX)
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Flushes the files of the directory `temp`, and the directory, to disk.
fn flush_dir(temp: &Path) -> Result<(), Traced> {
    let mut written = Vec::new();
    for entry in fs::read_dir(temp)? {
        written.push(entry?.path());
    }
    written.push(temp.to_owned());
    let paths: Vec<&Path> = written.iter().map(PathBuf::as_path).collect();
    for flushed in flush_all(&paths) {
        flushed?;
    }
    Ok(())
}

/// Renames `temp` to `snapshot`, both in `backups`, moving aside and then removing a snapshot
/// that is there already.
fn replace(backups: &Path, temp: &Path, snapshot: &Path) -> Result<(), Traced> {
    let old = shared_temp_path(snapshot);
    let replacing = snapshot.exists();
    if replacing {
        fs::rename(snapshot, &old)?;
    }
    fs::rename(temp, snapshot)?;
    File::open(backups).and_then(|dir| dir.sync_all())?;
    if replacing {
        fs::remove_dir_all(&old)?;
    }
    Ok(())
}
