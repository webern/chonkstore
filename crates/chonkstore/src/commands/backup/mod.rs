//! Backing up: making a directory a copy of the store, and recording that it was done.
//!
//! The directory has the layout of the store, so it is a local store, and a later backup into it
//! copies only what the store has gained since. Beside the copy, `backups/<YYYYMMDD>-<state>/`
//! keeps the records of the chonks as they were, so the backup can be read without them. The
//! state is what the records say names the state they are in, which for git is the commit.

mod log;
mod snapshot;
#[cfg(test)]
mod test;

use std::fmt;
use std::path::{Path, PathBuf};

use self::log::Record;
use super::copy::{Copied, Directory, Plan, Target};
use super::{Progress, counts, human_bytes};
use crate::error::{Result, Traced, error};
use crate::model::Day;
#[cfg(doc)]
use crate::records::Records;
#[cfg(doc)]
use crate::store::{LocalStore, Store};
use crate::survey::Workspace;

/// What a [`backup`] did. Its `Display` says what was added, names each failure, and says where
/// the snapshot is and that the log gained a line.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "a backup that could not copy everything says so only in its report; see `result`"]
pub struct BackupReport {
    /// What was added to the directory.
    pub copied: Copied,
    /// Each transfer that failed, and each thing the directory holds at another size than the
    /// store does. When there is any, the copy is not complete, and a backup stops before it
    /// takes its snapshot and writes its log line.
    pub failures: Vec<String>,
    /// What a backup copied into its snapshot, as the records name it: for git the lock
    /// directory of the repository, as `chonkstore/`. `None` when the copy had failures.
    pub exported: Option<String>,
    /// Where a backup put its snapshot of the records. `None` when the copy had failures.
    pub snapshot: Option<PathBuf>,
    /// What the records warn of about the snapshot: for git, that the lock directory had changes
    /// that were not committed when the snapshot was taken, so the snapshot holds them under the
    /// name of a commit they are not in.
    pub warning: Option<String>,
    /// The log of backups that gained a line, relative to the top of the repository. `None` when
    /// the copy had failures.
    pub log: Option<String>,
}

impl BackupReport {
    /// Nothing, or the error that says the copy is not complete.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the report has
    /// failures. The message does not name them: the text of the report does.
    pub fn result(&self) -> Result<()> {
        if self.failures.is_empty() {
            return Ok(());
        }
        Err(error!(
            Unavailable,
            "the backup is not complete. What was copied stays; run it again to copy the rest"
        ))
    }
}

impl fmt::Display for BackupReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "added {}, {}",
            counts(self.copied.objects, self.copied.listings),
            human_bytes(self.copied.bytes)
        )?;
        for failure in &self.failures {
            writeln!(f, "failed: {failure}")?;
        }
        let exported = self.exported.as_deref().unwrap_or_default();
        if let Some(snapshot) = &self.snapshot {
            writeln!(f, "copied {exported} to {}", snapshot.display())?;
        }
        if let Some(warning) = &self.warning {
            writeln!(f, "warning: {warning}")?;
        }
        if let Some(log) = &self.log {
            writeln!(f, "added a line to {log}; commit it")?;
        }
        Ok(())
    }
}

/// Copies into `directory` everything in the store of `workspace` that it lacks, as
/// [`copy_into_directory`](crate::copy_into_directory) does, then has the records of the
/// workspace copy themselves into it as a snapshot, with [`Records::export`], and appends a line
/// to the log of backups, `backups.log` in the lock directory of the repository. The listing
/// cache of the workspace is not used.
///
/// The snapshot and the line are named for the state [`Records::state`] gives, which for records
/// in git is the commit the repository is at. The log is a file of the repository wherever the
/// records are kept, as the settings file is.
///
/// The directory is created if it is missing. It is laid out as the store is, so it is a store
/// itself, which a [`LocalStore`] reads.
///
/// A backup that finds nothing to copy still takes its snapshot and logs its line, because the
/// line records that on that day the directory was found to hold everything the store had.
///
/// A transfer that fails is named in the report, and the backup stops before the snapshot and
/// the log line. What was copied stays, so running it again copies only the rest.
///
/// Nothing else may write into the directory while a backup runs. Two backups into one directory
/// cannot run at once: the second fails.
///
/// `progress` is told how much there is to copy before it starts, and how far it has got after
/// each batch when there is more than one.
///
/// # Errors
///
/// Fails as [`Records::state`] does, which for records in git is with
/// [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if the repository does not have a commit.
/// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the log is not a
/// log of backups this version writes, or `directory` is the store itself. Fails as the
/// [`Store`] does when it cannot be listed or a whole batch failed, and with
/// [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if another backup holds the
/// directory, or the directory, the snapshot or the log cannot be written.
pub fn backup(
    workspace: &Workspace<'_>,
    directory: &Path,
    progress: &mut dyn FnMut(&Progress),
) -> Result<BackupReport> {
    let (repo, store) = (workspace.repo, workspace.store);
    let lock_dir = workspace.locations.lock_dir();
    let names = workspace.locations.names();
    let commit = workspace.records.state()?;
    let log = format!("{lock_dir}/{}", log::FILE);
    let old_log = Record::read_log(&repo.join(&log), &log, names)?;
    let backup = Directory::open(directory, store)?;
    let plan = Plan::new(store, &backup)?;
    progress(&Progress::BackingUp {
        objects: plan.objects.len() as u64,
        listings: plan.listings.len() as u64,
        bytes: plan.bytes(),
        from: store.identity(),
        objects_here: plan.objects_there,
        listings_here: plan.listings_there,
    });
    let copy = plan.carry_out(store, &backup, progress)?;
    let mut report = BackupReport {
        copied: copy.copied,
        failures: copy.failures,
        exported: None,
        snapshot: None,
        warning: None,
        log: None,
    };
    if !report.failures.is_empty() {
        return Ok(report);
    }
    let day = Day::today()?;

    let (snapshot, exported) = snapshot::take(backup.root(), workspace.records, day, &commit)?;
    report.snapshot = Some(snapshot);
    report.exported = Some(exported.shown);
    report.warning = exported.warning;

    let record = Record {
        day,
        commit,
        copied: report.copied,
        machine: log::machine(),
        person: log::person(repo),
        destination: backup.store().identity(),
    };
    record.append(&repo.join(&log), old_log, names)?;
    report.log = Some(log);
    Ok(report)
}

/// Makes a public error of a failure in a private function of this module.
fn unavailable(what: impl fmt::Display) -> impl FnOnce(Traced) -> crate::Error {
    move |e| error!(Unavailable, source = e, "{what}")
}
