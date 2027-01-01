//! The snapshot a backup takes of the lock directory, so that the backup can be read without the
//! repository.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use super::{Backup, unavailable};
use crate::error::{Result, Traced};
use crate::model::{DEFAULT_TEMP_SUFFIX, Day, shared_temp_path};
use crate::store::flush_all;

impl Backup {
    /// Copies the files of `lock_dir`, the lock directory of the repository at `repo`, into
    /// `backups/<YYYYMMDD>-<8 hex of commit>/` in the backup directory, and gives that directory.
    ///
    /// The files are written to a temp directory beside it, flushed, and renamed into place, so a
    /// snapshot is whole or absent. A second backup on the same day at the same commit replaces
    /// the snapshot of the first with the files as they are now, which can differ: the log has a
    /// line more, and files not committed may have changed.
    pub(super) fn snapshot(
        &self,
        repo: &Path,
        lock_dir: &str,
        day: Day,
        commit: &str,
    ) -> Result<PathBuf> {
        let name = format!(
            "{}-{}",
            day.to_string().replace('-', ""),
            commit.get(..8).unwrap_or(commit)
        );
        let backups = self.root.join("backups");
        let mut source = repo.to_owned();
        source.extend(lock_dir.split('/'));
        let snapshot = backups.join(&name);
        let taken = sweep(&backups)
            .and_then(|()| copy_dir(&source, &shared_temp_path(&snapshot)))
            .and_then(|temp| replace(&backups, &temp, &snapshot));
        taken.map_err(unavailable(format_args!(
            "copying {lock_dir}/ to {}",
            snapshot.display()
        )))?;
        Ok(snapshot)
    }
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

/// Copies the files of the directory `source` into the new directory `temp`, flushes them and the
/// directory to disk, and gives `temp` back. Directories in `source` are passed over.
fn copy_dir(source: &Path, temp: &Path) -> Result<PathBuf, Traced> {
    fs::create_dir(temp)?;
    let mut written = Vec::new();
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            let copy = temp.join(entry.file_name());
            fs::copy(entry.path(), &copy)?;
            written.push(copy);
        }
    }
    written.push(temp.to_owned());
    let paths: Vec<&Path> = written.iter().map(PathBuf::as_path).collect();
    for flushed in flush_all(&paths) {
        flushed?;
    }
    Ok(temp.to_owned())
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
