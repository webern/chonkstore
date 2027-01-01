//! Computing the check of an upload while a file is read for its sha256.
//!
//! A store may verify the bytes of an upload against a checksum, so that a file that changed
//! after it was hashed is refused and not stored under the wrong name. Which checksum that is
//! depends on the store, which says so with [`Store::upload_check`]. An [`UploadChecker`]
//! computes whichever one was asked for, in the read that computes the sha256.

use chonkstore_storage::{CheckHasher, Digest, UploadCheck};

#[cfg(doc)]
use super::{Store, Upload};
use crate::model::{Checksum, Sha256Hash};

/// The [`Checksum`] that computes the check a store asked for, whichever that is. Its sum is
/// the `check` of an [`Upload`]: the [`Digest`] the store verifies, or `None` for a store that
/// does not verify one.
///
/// A store that asks for the sha256 is given the one the read computed, so that it is not
/// computed twice.
///
/// # Examples
///
/// ```
/// use chonkstore::{LocalStore, Store, UploadChecker, hash_reader_with};
///
/// let store = LocalStore::new("/tmp/store");
/// let checker = UploadChecker::new(store.upload_check());
/// let entry = hash_reader_with(&b"hello\n"[..], checker)?;
/// // A store in a directory hashes what it is given, and does not ask for a check.
/// assert_eq!(entry.checksum, None);
/// # Ok::<(), std::io::Error>(())
/// ```
pub struct UploadChecker {
    asked: UploadCheck,
    /// What computes the checksum, when the store asked for one that has to be computed.
    hasher: Option<Box<dyn CheckHasher>>,
}

impl UploadChecker {
    /// A new checker for a store that asked for `asked`.
    #[must_use]
    pub fn new(asked: UploadCheck) -> Self {
        let hasher = match asked {
            UploadCheck::Computed(algorithm) => Some(algorithm.start()),
            _ => None,
        };
        Self { asked, hasher }
    }

    /// Whether the check can be had only by reading the bytes. It is `false` for a store that
    /// does not verify, and for one that verifies the sha256, which names the bytes already.
    #[must_use]
    pub fn reads(&self) -> bool {
        self.hasher.is_some()
    }

    /// The check a store that asked for `asked` verifies an upload of `bytes` against. `sha256`
    /// is the sha256 of `bytes`, which the caller has already.
    #[must_use]
    pub fn of_bytes(asked: UploadCheck, bytes: &[u8], sha256: &Sha256Hash) -> Option<Digest> {
        let mut checker = Self::new(asked);
        checker.update(bytes);
        checker.finish(sha256)
    }
}

impl Checksum for UploadChecker {
    type Sum = Option<Digest>;

    fn update(&mut self, bytes: &[u8]) {
        if let Some(hasher) = &mut self.hasher {
            hasher.update(bytes);
        }
    }

    /// A way of checking that this crate does not know gives `None`, and the store then refuses
    /// the upload, because it does not carry what the store verifies.
    fn finish(self, sha256: &Sha256Hash) -> Option<Digest> {
        match (self.asked, self.hasher) {
            (UploadCheck::Computed(algorithm), Some(hasher)) => {
                Some(Digest::new(algorithm.name(), hasher.finish()))
            }
            (UploadCheck::Sha256, _) => Some(Digest::sha256(*sha256.as_bytes())),
            _ => None,
        }
    }
}

#[cfg(test)]
mod test {
    use anyhow::Result;
    use chonkstore_storage::{Algorithm, Crc32c, Digest, UploadCheck};

    use super::UploadChecker;
    use crate::model::{Sha256Hash, hash_reader_with};

    /// One read of a file gives the sha256 that names it and the check its upload carries,
    /// whichever the store asked for.
    #[test]
    fn hashing_gives_the_check_of_an_upload() -> Result<()> {
        let hello = Sha256Hash::of_bytes(b"hello\n");
        let check = |asked: UploadCheck| -> Result<Option<Digest>> {
            let entry = hash_reader_with(&b"hello\n"[..], UploadChecker::new(asked))?;
            assert_eq!(entry.hash, hello);
            assert_eq!(
                entry.checksum,
                UploadChecker::of_bytes(asked, b"hello\n", &hello)
            );
            Ok(entry.checksum)
        };
        assert_eq!(
            check(UploadCheck::Computed(Algorithm::CRC32C))?,
            Some(Crc32c::of_bytes(b"hello\n").into())
        );
        assert_eq!(
            check(UploadCheck::Sha256)?,
            Some(Digest::sha256(*hello.as_bytes()))
        );
        assert_eq!(check(UploadCheck::Unverified)?, None);
        assert!(UploadChecker::new(UploadCheck::Computed(Algorithm::CRC32C)).reads());
        assert!(!UploadChecker::new(UploadCheck::Sha256).reads());
        Ok(())
    }
}
