//! Copying into any store, through a staging directory on this machine.

use std::fs;
use std::path::{Path, PathBuf};

use chonkstore_storage::Digest;

use super::Target;
use crate::error::{InContext, Result, error};
use crate::model::{FileEntry, Key, hash_files_with, shared_temp_path};
use crate::store::{Download, Store, Stored, TransferError, Upload, UploadChecker, Uploaded};

/// A store being copied into through a staging directory.
///
/// A store takes an upload from a file, and gives a download to a file, so the bytes of each
/// thing rest in the staging directory on their way. A batch is downloaded, uploaded and then
/// removed, so the directory holds one batch at most.
///
/// The bytes are checked twice. A download is placed only when its bytes have the size and the
/// sha256 that name it. The staged file is then read again for the checksum the destination
/// verifies an upload against, and the sha256 of that read must be the same, so the checksum is
/// of the bytes that were checked.
pub(super) struct Staged<'a> {
    destination: &'a dyn Store,
    staging: &'a Path,
}

impl<'a> Staged<'a> {
    /// Takes `destination` to copy `source` into, through the directory `staging`, which is
    /// created if it is missing. It is refused if the destination is `source` itself.
    pub(super) fn new(
        source: &dyn Store,
        destination: &'a dyn Store,
        staging: &'a Path,
    ) -> Result<Self> {
        let to = destination.identity();
        if to == source.identity() {
            return Err(error!(
                InvalidInput,
                "{to} is the store itself; copy it into another store"
            ));
        }
        fs::create_dir_all(staging)
            .map_err(|e| error!(Unavailable, source = e, "creating {}", staging.display()))?;
        Ok(Self {
            destination,
            staging,
        })
    }

    /// Where `key` rests in the staging directory.
    fn staged(&self, key: &Key) -> PathBuf {
        self.staging.join(key.to_string().replace('/', "-"))
    }

    /// Downloads `batch` from `source` into the files `staged`, one for each, and uploads those
    /// that arrived to the destination. One outcome per thing, in order.
    fn through(
        &self,
        source: &dyn Store,
        batch: &[Stored],
        staged: &[PathBuf],
    ) -> Result<Vec<Result<Uploaded, TransferError>>> {
        let requests: Vec<Download> = batch
            .iter()
            .zip(staged)
            .map(|(stored, path)| Download {
                key: stored.key,
                size: Some(stored.size),
                temp: shared_temp_path(path),
                destination: path.clone(),
                // The file is read again before it is uploaded, and is removed after.
                flush: false,
            })
            .collect();
        let downloaded = source
            .download(&requests)
            .in_context(|| format!("downloading from {}", source.identity()))?;
        let mut outcomes = Vec::with_capacity(batch.len());
        let mut arrived = Vec::new();
        let mut places = Vec::new();
        for (place, (outcome, path)) in downloaded.into_iter().zip(staged).enumerate() {
            match outcome {
                Ok(_) => {
                    arrived.push(path.clone());
                    places.push(place);
                    outcomes.push(Err(TransferError::Other("it was not uploaded".to_owned())));
                }
                Err(error) => outcomes.push(Err(error)),
            }
        }
        let mut uploads = Vec::new();
        let mut sent = Vec::new();
        let asked = self.destination.upload_check();
        let hashed = hash_files_with(&arrived, || UploadChecker::new(asked));
        for ((place, path), entry) in places.into_iter().zip(arrived).zip(hashed) {
            let upload = batch
                .get(place)
                .map(|stored| upload_of(stored.key, path, entry));
            match upload {
                Some(Ok(upload)) => {
                    uploads.push(upload);
                    sent.push(place);
                }
                Some(Err(error)) => set(&mut outcomes, place, Err(error)),
                None => {}
            }
        }
        let to = self.destination;
        let uploaded = to
            .upload(&uploads)
            .in_context(|| format!("uploading to {}", to.identity()))?;
        for (place, outcome) in sent.into_iter().zip(uploaded) {
            set(&mut outcomes, place, outcome);
        }
        Ok(outcomes)
    }
}

impl Target for Staged<'_> {
    fn store(&self) -> &dyn Store {
        self.destination
    }

    fn shown(&self, key: &Key) -> String {
        format!("{key} in {}", self.destination.identity())
    }

    /// Copies the batch through the staging directory, and removes its files from there whether
    /// or not it worked.
    fn take(
        &self,
        source: &dyn Store,
        batch: &[Stored],
    ) -> Result<Vec<Result<Uploaded, TransferError>>> {
        let staged: Vec<PathBuf> = batch
            .iter()
            .map(|stored| self.staged(&stored.key))
            .collect();
        let outcomes = self.through(source, batch, &staged);
        for path in &staged {
            // A file that was never downloaded is not there to remove.
            let _ = fs::remove_file(path);
        }
        outcomes
    }
}

/// The upload of the staged file at `path` as `key`. `entry` is what reading the file gave: its
/// sha256, which must be the one `key` names, and the check the upload carries.
fn upload_of(
    key: Key,
    path: PathBuf,
    entry: std::io::Result<FileEntry<Option<Digest>>>,
) -> Result<Upload, TransferError> {
    let entry = entry?;
    if entry.hash != key.hash {
        return Err(TransferError::WrongHash { actual: entry.hash });
    }
    Ok(Upload {
        key,
        source: path,
        check: entry.checksum,
    })
}

/// Sets the outcome at `place` of `outcomes`.
fn set<T>(outcomes: &mut [T], place: usize, outcome: T) {
    if let Some(slot) = outcomes.get_mut(place) {
        *slot = outcome;
    }
}
