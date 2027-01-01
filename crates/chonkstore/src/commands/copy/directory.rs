//! Copying into a directory laid out as a store, which is how a backup is made.

use std::fs::{self, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use super::Target;
use crate::error::{InContext, Result, error};
use crate::model::{Key, shared_temp_path};
use crate::store::{Download, LocalStore, Store, Stored, TransferError, Uploaded};
use crate::tree::FileLock;

/// The file in a directory that a copy into it holds an operating-system lock on while it runs.
const LOCK_FILE: &str = ".chonkstore-lock";

/// A directory being made a copy of a store.
///
/// This process holds it, through an operating-system lock on [`LOCK_FILE`] in the directory,
/// until the value is dropped, so two copies into one directory cannot run at once and sweep away
/// each other's temp files. The operating system releases the lock when the process ends, so a
/// file left behind is harmless.
///
/// Each thing is downloaded to a temp name in the directory it belongs in, checked there, and
/// hard-linked to its real name, so it is written once.
pub(in crate::commands) struct Directory {
    store: LocalStore,
    root: PathBuf,
    _lock: FileLock,
}

impl Directory {
    /// Takes `directory`, creating it if it is missing, to copy `source` into. It is refused if it
    /// is `source` itself. Temp files a stopped copy left in it are swept away.
    pub(in crate::commands) fn open(directory: &Path, source: &dyn Store) -> Result<Self> {
        let shown = directory.display();
        fs::create_dir_all(directory)
            .map_err(|e| error!(Unavailable, source = e, "creating {shown}"))?;
        let store = LocalStore::new(directory);
        if store.identity() == source.identity() {
            return Err(error!(
                InvalidInput,
                "{shown} is the store itself; copy it into another directory"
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
                    "another backup or copy into {shown} is running. Run one at a time"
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

    /// The directory.
    pub(in crate::commands) fn root(&self) -> &Path {
        &self.root
    }
}

impl Target for Directory {
    fn store(&self) -> &dyn Store {
        &self.store
    }

    fn shown(&self, key: &Key) -> String {
        self.root.join(key.to_string()).display().to_string()
    }

    /// Downloads the batch to temp names in the directory, and puts the files that arrived and
    /// passed their checks in place.
    fn take(
        &self,
        source: &dyn Store,
        batch: &[Stored],
    ) -> Result<Vec<Result<Uploaded, TransferError>>> {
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
        let downloaded = source
            .download(&requests)
            .in_context(|| format!("downloading from {}", source.identity()))?;
        let mut outcomes = Vec::with_capacity(batch.len());
        let mut checked = Vec::new();
        let mut places = Vec::new();
        for (place, outcome) in downloaded.into_iter().enumerate() {
            match outcome {
                Ok(file) => {
                    checked.push(file);
                    places.push(place);
                    outcomes.push(Err(TransferError::Other("it was not put".to_owned())));
                }
                Err(error) => outcomes.push(Err(error)),
            }
        }
        for (place, put) in places.into_iter().zip(self.store.put_checked(&checked)) {
            if let Some(outcome) = outcomes.get_mut(place) {
                *outcome = put;
            }
        }
        Ok(outcomes)
    }
}
