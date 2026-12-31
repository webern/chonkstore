//! The requests a [`Store`] takes, why one of them fails, and the checking of downloaded bytes
//! before they reach their destination.

use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;

use chonkstore_storage::{Crc32c, Crc32cHasher};

#[cfg(doc)]
use super::{LocalStore, Store};
use crate::model::{Checksum, Key, Sha256Hash, hash_reader};
#[cfg(doc)]
use crate::tree::TEMP_SUFFIX;
use crate::tree::temp_name;

/// The CRC-32C that an [`Upload`] carries, computed while a file is read for its sha256.
impl Checksum for Crc32cHasher {
    type Sum = Crc32c;

    fn update(&mut self, bytes: &[u8]) {
        Crc32cHasher::update(self, bytes);
    }

    fn finish(self) -> Crc32c {
        Crc32cHasher::finish(&self)
    }
}

/// A request to copy `key` out of the store to `destination`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    /// What to copy.
    pub key: Key,
    /// The size the bytes must have, when it is known. The size of a listing is not in the lock
    /// file.
    pub size: Option<u64>,
    /// The file the bytes end up in, replacing what is there.
    pub destination: PathBuf,
    /// Whether the bytes are flushed to disk before they are renamed to the destination, so that
    /// after a crash the destination holds the checked bytes or does not exist.
    ///
    /// A flush costs tens of milliseconds on a Mac. A caller that flushes many files together
    /// later, before it relies on them, or that checks the bytes again whenever it reads them,
    /// says `false`.
    pub flush: bool,
}

impl Download {
    /// A name beside the destination to write the bytes to before they are checked, so that the
    /// destination only ever holds checked bytes. It ends in [`TEMP_SUFFIX`], so a walk of the
    /// chonk tree passes over it, and no two calls in this process give the same name.
    ///
    /// A leftover from an earlier process with the same id could have the same name, and a store
    /// may truncate it instead of refusing it. That is harmless, because the bytes are checked
    /// before they are placed.
    #[must_use]
    pub fn temp_path(&self) -> PathBuf {
        let name = self
            .destination
            .file_name()
            .map_or_default(|name| name.to_string_lossy().into_owned());
        self.destination.with_file_name(temp_name(&name))
    }

    /// [`place_all`] for one download, for tests.
    #[cfg(test)]
    pub(crate) fn place(&self, temp: &Path) -> Result<Checked, TransferError> {
        place_all(&[(self, temp)])
            .pop()
            .unwrap_or(Err(TransferError::Other("no outcome".to_owned())))
    }

    /// Checks that the file at `temp` has the size and sha256 the request names.
    fn check(&self, temp: &Path) -> Result<(), TransferError> {
        let actual = hash_reader::<()>(File::open(temp)?)?;
        if let Some(size) = self.size
            && size != actual.size
        {
            return Err(TransferError::WrongSize {
                expected: size,
                actual: actual.size,
            });
        }
        if actual.hash != self.key.hash {
            return Err(TransferError::WrongHash {
                actual: actual.hash,
            });
        }
        Ok(())
    }
}

/// Checks the bytes of each download in a batch and renames them to their destinations. Each
/// entry is a request and the temp file its bytes were written to. One outcome per download, in
/// order.
///
/// Each temp file is checked against the size and sha256 its request names. The files whose
/// requests say to flush are flushed all together, on several threads, and only then is each
/// renamed to its destination, replacing whatever was there. So a destination never holds bytes
/// that were not checked, nor, when flushed, bytes a crash could lose. Bytes that fail are removed
/// and their destination is left as it was.
#[must_use]
pub fn place_all(placing: &[(&Download, &Path)]) -> Vec<Result<Checked, TransferError>> {
    let mut outcomes: Vec<Result<(), TransferError>> = placing
        .iter()
        .map(|(request, temp)| request.check(temp))
        .collect();
    let to_flush: Vec<(usize, &Path)> = placing
        .iter()
        .zip(&outcomes)
        .enumerate()
        .filter(|(_, ((request, _), outcome))| request.flush && outcome.is_ok())
        .map(|(place, ((_, temp), _))| (place, *temp))
        .collect();
    let paths: Vec<&Path> = to_flush.iter().map(|(_, temp)| *temp).collect();
    for ((place, _), flushed) in to_flush.iter().zip(flush_all(&paths)) {
        if let (Err(error), Some(outcome)) = (flushed, outcomes.get_mut(*place)) {
            *outcome = Err(error.into());
        }
    }
    placing
        .iter()
        .zip(outcomes)
        .map(|((request, temp), outcome)| {
            let placed = outcome
                .and_then(|()| Ok(fs::rename(temp, &request.destination)?))
                .map(|()| Checked {
                    key: request.key,
                    path: request.destination.clone(),
                });
            if placed.is_err() {
                // The temp file is of no use now, and may be missing already.
                let _ = fs::remove_file(temp);
            }
            placed
        })
        .collect()
}

/// A file whose bytes chonkstore has read and found to have the sha256 its key names.
///
/// Only [`place_all`] makes one, right after that check, so holding one is proof of it.
/// [`LocalStore::put_checked`] takes them, and puts their bytes in place without reading them
/// again.
#[derive(Debug)]
pub struct Checked {
    pub(super) key: Key,
    pub(super) path: PathBuf,
}

/// How many threads [`flush_all`] flushes on at most.
const FLUSH_THREADS: usize = 32;

/// Flushes each file or directory in `paths` to disk, several at once, with one outcome per path
/// in order.
///
/// A flush waits for the disk, not the processor: on a Mac each is a full flush of the cache of
/// the drive, tens of milliseconds whatever the size of the file. Flushes on several threads at
/// once overlap, so a batch of many small files costs far less than flushing them one after
/// another.
pub(crate) fn flush_all(paths: &[&Path]) -> Vec<io::Result<()>> {
    let flush = |path: &Path| File::open(path).and_then(|file| file.sync_all());
    if paths.len() <= 1 {
        return paths.iter().map(|path| flush(path)).collect();
    }
    let threads = paths.len().min(FLUSH_THREADS);
    let per_thread = paths.len().div_ceil(threads);
    thread::scope(|scope| {
        let handles: Vec<_> = paths
            .chunks(per_thread)
            .map(|chunk| {
                scope.spawn(move || chunk.iter().map(|path| flush(path)).collect::<Vec<_>>())
            })
            .collect();
        handles
            .into_iter()
            .zip(paths.chunks(per_thread))
            .flat_map(|(handle, chunk)| {
                handle.join().unwrap_or_else(|_| {
                    chunk
                        .iter()
                        .map(|_| Err(io::Error::other("a flush thread panicked")))
                        .collect::<Vec<_>>()
                })
            })
            .collect()
    })
}

/// A request to copy the file at `source` into the store as `key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    /// The name the bytes are to have in the store.
    pub key: Key,
    /// The file whose bytes are stored.
    pub source: PathBuf,
    /// The CRC-32C of the bytes that were hashed to give `key`. A bucket cannot compute a
    /// sha256, but it refuses an upload whose bytes do not have this CRC-32C, so a file that
    /// changed after it was hashed is not stored under the wrong name.
    ///
    /// Hashing a file with [`hash_files`](crate::hash_files) and the checksum
    /// [`Crc32cHasher`] gives it together with the sha256, in one read.
    pub crc32c: Crc32c,
}

/// Why one transfer failed. Each transfer in a batch fails or succeeds on its own.
#[derive(Debug)]
#[non_exhaustive]
pub enum TransferError {
    /// The store does not have the key.
    NotFound,
    /// The store refused, because whoever is signed in lacks the permission, such as the right to
    /// read the bucket or to add to it.
    Denied {
        /// What the person can do about it, as the store was told when it was opened. It is
        /// empty when the store was not told.
        advice: String,
    },
    /// The store did not accept the sign-in, even after renewing it and trying again.
    Unauthorized {
        /// What the person can do about it, as the store was told when it was opened. It is
        /// empty when the store was not told.
        advice: String,
    },
    /// The bytes were not the size the request named.
    WrongSize {
        /// The size the request named.
        expected: u64,
        /// The size the bytes have.
        actual: u64,
    },
    /// The bytes did not have the sha256 their key names.
    WrongHash {
        /// The sha256 the bytes have.
        actual: Sha256Hash,
    },
    /// A local file could not be read or written.
    Io(io::Error),
    /// The store gave an answer that means none of the above, described for a person.
    Other(String),
}

impl fmt::Display for TransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let with_advice = |f: &mut fmt::Formatter<'_>, what: &str, advice: &str| {
            if advice.is_empty() {
                f.write_str(what)
            } else {
                write!(f, "{what}. {advice}")
            }
        };
        match self {
            Self::NotFound => f.write_str("the store does not have it"),
            Self::Denied { advice } => with_advice(
                f,
                "the store refused: the signed-in account lacks permission",
                advice,
            ),
            Self::Unauthorized { advice } => with_advice(
                f,
                "the store did not accept the sign-in, even after renewing it",
                advice,
            ),
            Self::WrongSize { expected, actual } => {
                write!(f, "it should be {expected} bytes but is {actual}")
            }
            Self::WrongHash { actual } => write!(f, "its bytes have the sha256 {actual}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Other(answer) => write!(f, "the store answered: {answer}"),
        }
    }
}

impl std::error::Error for TransferError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for TransferError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[cfg(test)]
mod test {
    use std::fs;

    use anyhow::Result;
    use chonkstore_storage::{Crc32c, Crc32cHasher};

    use super::{Download, TransferError};
    use crate::model::{Key, Kind, hash_reader};

    const HELLO: &str = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";

    #[test]
    fn placing_checks_size_and_hash() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let request = Download {
            key: Key {
                kind: Kind::Object,
                hash: HELLO.parse()?,
            },
            size: Some(6),
            destination: dir.path().join("hello.txt"),
            flush: true,
        };
        let first = request.temp_path();
        assert_ne!(first, request.temp_path());
        assert_eq!(first.parent(), Some(dir.path()));

        fs::write(&first, b"hello!")?;
        assert!(matches!(
            request.place(&first),
            Err(TransferError::WrongHash { .. })
        ));
        assert!(!first.exists());
        assert!(!request.destination.exists());

        fs::write(&first, b"hello\n\n")?;
        let outcome = request.place(&first);
        assert!(matches!(
            outcome,
            Err(TransferError::WrongSize {
                expected: 6,
                actual: 7
            })
        ));
        assert!(!first.exists());

        fs::write(&request.destination, b"stale")?;
        fs::write(&first, b"hello\n")?;
        assert!(request.place(&first).is_ok());
        assert!(!first.exists());
        assert_eq!(fs::read(&request.destination)?, b"hello\n");
        Ok(())
    }

    /// One read of a file gives the sha256 that names it and the CRC-32C its upload carries.
    #[test]
    fn hashing_gives_the_crc32c_of_an_upload() -> Result<()> {
        let entry = hash_reader::<Crc32cHasher>(&b"hello\n"[..])?;
        assert_eq!(entry.hash.to_string(), HELLO);
        assert_eq!(entry.checksum, Crc32c::of_bytes(b"hello\n"));
        Ok(())
    }
}
