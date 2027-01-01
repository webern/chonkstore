//! Backing up: making a directory a copy of the store, and recording that it was done.
//!
//! The directory has the layout of the store, so it is a local store, and a later backup into it
//! copies only what the store has gained since. Beside the copy, `backups/<YYYYMMDD>-<commit>/`
//! keeps the lock files and descriptions as they were, so the backup can be read without the
//! repository.

mod log;
mod snapshot;
#[cfg(test)]
mod test;

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use self::log::Record;
use super::{BATCH, Progress, count, counts, human_bytes};
use crate::error::{InContext, Result, Traced, error};
use crate::model::{Day, Key, Kind, Prefix, shared_temp_path};
use crate::repo::git;
use crate::store::{Download, LocalStore, Store, Stored, Uploaded};
use crate::survey::Workspace;
use crate::tree::FileLock;

/// The file in a backup directory that a backup holds an operating-system lock on while it runs.
const LOCK_FILE: &str = ".chonkstore-lock";

/// What a copy added to a directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Copied {
    /// How many data objects were added, not counting listings.
    pub objects: u64,
    /// How many listings were added.
    pub listings: u64,
    /// The size of both in bytes.
    pub bytes: u64,
}

/// What a [`backup`] or a [`copy_store`] did. Its `Display` says what was added, names each
/// failure, and for a backup says where the snapshot is and that the log gained a line.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "a backup that could not copy everything says so only in its report; see `result`"]
pub struct BackupReport {
    /// What was added to the directory.
    pub copied: Copied,
    /// Each transfer that failed, and each thing the directory holds at another size than the
    /// store does. When there is any, the copy is not complete, and a backup stops before it
    /// takes its snapshot and writes its log line.
    pub failures: Vec<String>,
    /// The lock directory of the repository, relative to its top, which a backup copies into its
    /// snapshot. `None` for a [`copy_store`].
    pub lock_dir: Option<String>,
    /// Where a backup put its snapshot of the lock directory. `None` when the copy had failures,
    /// and for a [`copy_store`].
    pub snapshot: Option<PathBuf>,
    /// Whether the lock directory had changes that were not committed when the snapshot was
    /// taken. The snapshot then holds them, under the name of a commit they are not in.
    pub uncommitted: bool,
    /// The log of backups that gained a line, relative to the top of the repository. `None` when
    /// the copy had failures, and for a [`copy_store`].
    pub log: Option<String>,
}

impl BackupReport {
    /// The report of a copy that added `copied` and had `failures`.
    fn of_copy(copied: Copied, failures: Vec<String>) -> Self {
        Self {
            copied,
            failures,
            lock_dir: None,
            snapshot: None,
            uncommitted: false,
            log: None,
        }
    }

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
        let lock_dir = self.lock_dir.as_deref().unwrap_or_default();
        if let Some(snapshot) = &self.snapshot {
            writeln!(f, "copied {lock_dir}/ to {}", snapshot.display())?;
        }
        if self.uncommitted {
            writeln!(
                f,
                "warning: {lock_dir}/ has changes that are not committed. The snapshot holds them, \
                 under the name of the commit they are not in"
            )?;
        }
        if let Some(log) = &self.log {
            writeln!(f, "added a line to {log}; commit it")?;
        }
        Ok(())
    }
}

/// Copies into `directory` everything in the store of `workspace` that it lacks, then copies the
/// lock directory of the repository into it as a snapshot, and appends a line to the log of
/// backups, `backups.log` in the lock directory. The listing cache of the workspace is not used.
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
/// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if the repository does not have
/// a commit. Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the log is
/// not a log of backups this version writes, or `directory` is the store itself. Fails as the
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
    let commit = git(repo, &["rev-parse", "HEAD"])
        .map_err(|e| error!(NotFound, source = e, "a backup is named for a commit"))?;
    let commit = String::from_utf8_lossy(&commit).trim().to_owned();
    let log = format!("{lock_dir}/{}", log::FILE);
    let old_log = Record::read_log(&repo.join(&log), &log, names)?;
    let backup = Backup::open(directory, store)?;
    let mut report = backup.copy_from(store, progress)?;
    if !report.failures.is_empty() {
        return Ok(report);
    }
    let day = Day::today()?;

    report.lock_dir = Some(lock_dir.to_owned());
    report.snapshot = Some(backup.snapshot(repo, lock_dir, day, &commit)?);
    let changes = git(
        repo,
        &["status", "--porcelain", "--", lock_dir, &format!(":!{log}")],
    );
    let changes = changes.map_err(|e| error!(Unavailable, source = e, "asking git for changes"))?;
    report.uncommitted = !changes.is_empty();

    let record = Record {
        day,
        commit,
        copied: report.copied,
        machine: log::machine(),
        person: log::person(repo),
        destination: backup.store.identity(),
    };
    record.append(&repo.join(&log), old_log, names)?;
    report.log = Some(log);
    Ok(report)
}

/// Makes `directory` a copy of `source`, with the same objects and listings, downloading only
/// what it lacks. The directory is created if it is missing.
///
/// This is the whole of the data of a backup, without the snapshot and the log line. It is also a
/// restore into a local store, which is the same copy made from a backup.
///
/// # Errors
///
/// Fails as [`backup`] does for the directory and the store.
pub fn copy_store(
    source: &dyn Store,
    directory: &Path,
    progress: &mut dyn FnMut(&Progress),
) -> Result<BackupReport> {
    Backup::open(directory, source)?.copy_from(source, progress)
}

/// A directory being made a copy of a store.
///
/// This process holds it, through an operating-system lock on [`LOCK_FILE`] in the directory,
/// until the value is dropped, so two backups into one directory cannot run at once and sweep away
/// each other's temp files. The operating system releases the lock when the process ends, so a
/// file left behind is harmless.
struct Backup {
    store: LocalStore,
    root: PathBuf,
    _lock: FileLock,
}

/// What a directory lacks of one kind of thing a store holds, and how many of them it has.
struct Lacking {
    lacking: Vec<Stored>,
    present: u64,
}

impl Backup {
    /// Takes `directory`, creating it if it is missing, to copy `source` into. It is refused if it
    /// is `source` itself. Temp files a stopped backup left in it are swept away.
    fn open(directory: &Path, source: &dyn Store) -> Result<Self> {
        let shown = directory.display();
        fs::create_dir_all(directory)
            .map_err(|e| error!(Unavailable, source = e, "creating {shown}"))?;
        let store = LocalStore::new(directory);
        if store.identity() == source.identity() {
            return Err(error!(
                InvalidInput,
                "{shown} is the store itself; back it up into another directory"
            ));
        }
        let path = directory.join(LOCK_FILE);
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| error!(Unavailable, source = e, "opening {}", path.display()))?;
        let lock = match FileLock::take(file) {
            Ok(lock) => lock,
            Err(TryLockError::WouldBlock) => {
                return Err(error!(
                    Unavailable,
                    "another backup into {shown} is running. Run one at a time"
                ));
            }
            Err(TryLockError::Error(e)) => {
                return Err(error!(
                    Unavailable,
                    source = e,
                    "locking {}",
                    path.display()
                ));
            }
        };
        store.sweep()?;
        Ok(Self {
            store,
            root: directory.to_owned(),
            _lock: lock,
        })
    }

    /// Makes the directory a copy of `source`, downloading only what it lacks.
    ///
    /// The directory never has a listing whose objects it lacks, even while a publish into
    /// `source` runs. The listings of the source are listed before its objects, and a publish
    /// uploads the objects of a listing before the listing, so every object of a listing seen is
    /// in the list of objects. Objects are copied first, and listings only when every object was.
    ///
    /// Something the directory has at a size other than that of the source is a failure that
    /// names it, and it is never overwritten.
    fn copy_from(
        &self,
        source: &dyn Store,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<BackupReport> {
        let all = |kind| Prefix { kind, shard: None };
        let listed = |kind| source.list(all(kind)).in_context(|| "listing the store");
        let listings = listed(Kind::Listing)?;
        let objects = listed(Kind::Object)?;
        let mut here: BTreeMap<Key, u64> = BTreeMap::new();
        for kind in [Kind::Object, Kind::Listing] {
            let stored = self.store.list(all(kind))?.into_iter();
            here.extend(stored.map(|stored| (stored.key, stored.size)));
        }

        let mut failures = Vec::new();
        let objects = self.lacking(&objects, &here, &mut failures);
        let listings = self.lacking(&listings, &here, &mut failures);
        let both = objects.lacking.iter().chain(&listings.lacking);
        progress(&Progress::BackingUp {
            objects: objects.lacking.len() as u64,
            listings: listings.lacking.len() as u64,
            bytes: both.map(|stored| stored.size).sum(),
            from: source.identity(),
            objects_here: objects.present,
            listings_here: listings.present,
        });

        let of = (objects.lacking.len() + listings.lacking.len()) as u64;
        let mut transfer = Transfer {
            source,
            copied: Copied::default(),
            failures,
            done: 0,
            of,
        };
        self.transfer(&objects.lacking, &mut transfer, progress)?;
        if transfer.failures.is_empty() {
            self.transfer(&listings.lacking, &mut transfer, progress)?;
        } else if !listings.lacking.is_empty() {
            transfer.failures.push(format!(
                "{} not copied, because an object failed and a listing must not be here without \
                 its objects",
                count(listings.lacking.len() as u64, "listing")
            ));
        }
        Ok(BackupReport::of_copy(transfer.copied, transfer.failures))
    }

    /// What the directory, which holds `here`, lacks of `stored`. Anything it has at another size
    /// is added to `failures`.
    fn lacking(
        &self,
        stored: &[Stored],
        here: &BTreeMap<Key, u64>,
        failures: &mut Vec<String>,
    ) -> Lacking {
        let mut lacking = Vec::new();
        let mut present = 0;
        for item in stored {
            match here.get(&item.key) {
                None => lacking.push(*item),
                Some(size) if *size == item.size => present += 1,
                Some(size) => failures.push(format!(
                    "{} is {size} bytes here and {} in the store. It is damaged: remove it, and \
                     run the backup again",
                    self.root.join(item.key.to_string()).display(),
                    item.size
                )),
            }
        }
        Lacking { lacking, present }
    }

    /// Downloads each of `wanted` from the source of `transfer` into the directory, in batches,
    /// adding to what `transfer` copied and naming each failure in it. A failure of a whole batch
    /// stops it.
    fn transfer(
        &self,
        wanted: &[Stored],
        transfer: &mut Transfer<'_>,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<()> {
        for batch in wanted.chunks(BATCH) {
            self.transfer_batch(batch, transfer)?;
            transfer.done += batch.len() as u64;
            if transfer.of > BATCH as u64 {
                progress(&Progress::Transferred {
                    done: transfer.done,
                    of: transfer.of,
                });
            }
        }
        Ok(())
    }

    /// Downloads one batch to temp names in the directory, and puts the files that arrived and
    /// passed their checks in place.
    fn transfer_batch(&self, batch: &[Stored], transfer: &mut Transfer<'_>) -> Result<()> {
        let requests = batch
            .iter()
            .map(|stored| {
                let destination = self.store.temp_path(&stored.key)?;
                Ok(Download {
                    key: stored.key,
                    size: Some(stored.size),
                    temp: shared_temp_path(&destination),
                    destination,
                    // `put_checked` flushes the whole batch before it puts any in place.
                    flush: false,
                })
            })
            .collect::<io::Result<Vec<_>>>()
            .map_err(|e| {
                let root = self.root.display();
                error!(Unavailable, source = e, "creating directories in {root}")
            })?;
        let outcomes = transfer
            .source
            .download(&requests)
            .in_context(|| "downloading from the store")?;
        let mut checked = Vec::new();
        let mut placed = Vec::new();
        for (stored, outcome) in batch.iter().zip(outcomes) {
            match outcome {
                Ok(file) => {
                    checked.push(file);
                    placed.push(stored);
                }
                Err(error) => transfer.failures.push(format!("{}: {error}", stored.key)),
            }
        }
        let puts = self.store.put_checked(&checked);
        for (stored, put) in placed.into_iter().zip(puts) {
            match put {
                Ok(Uploaded::Created) => transfer.count(stored),
                Ok(Uploaded::AlreadyPresent) => {}
                Err(error) => transfer.failures.push(format!("{}: {error}", stored.key)),
            }
        }
        Ok(())
    }
}

/// A copy in progress: where it copies from, and what it has done so far.
struct Transfer<'a> {
    source: &'a dyn Store,
    copied: Copied,
    failures: Vec<String>,
    /// How many transfers have been tried.
    done: u64,
    /// How many transfers there are in all.
    of: u64,
}

impl Transfer<'_> {
    /// Counts `stored` as copied.
    fn count(&mut self, stored: &Stored) {
        match stored.key.kind {
            Kind::Object => self.copied.objects += 1,
            Kind::Listing => self.copied.listings += 1,
        }
        self.copied.bytes += stored.size;
    }
}

/// Makes a public error of a failure in a private function of this module.
fn unavailable(what: impl fmt::Display) -> impl FnOnce(Traced) -> crate::Error {
    move |e| error!(Unavailable, source = e, "{what}")
}
