//! The check of an upload: the checksum a storage service verifies the bytes it receives against.
//!
//! A caller hashes a file and then uploads it, and the file can change in between. So an upload
//! carries a checksum of the bytes the caller hashed, and the service refuses bytes that do not
//! have it. Bytes damaged on the way are refused the same way.
//!
//! Services verify different checksums: CRC-32C, MD5, SHA-1, SHA-256 and others, and some do not
//! verify any. So the provider of a service says which one it wants, as an [`UploadCheck`], and
//! the caller computes that one and puts it in the upload, as a [`Digest`].
//!
//! This crate computes CRC-32C, which is [`Algorithm::CRC32C`]. Another checksum is an
//! [`Algorithm`] that a provider makes from a [`CheckHasher`] of its own, and a caller computes
//! it without knowing which it is. SHA-256 is the one exception: the provider only names it, as
//! [`UploadCheck::Sha256`], because a caller that names its objects by their sha256 has it
//! already.

use std::fmt;

use crate::crc32c::{Crc32c, Crc32cHasher, base64};

/// A checksum being computed over some bytes, a piece at a time.
///
/// It is `Send` so that a caller can hash its files on other threads.
pub trait CheckHasher: Send {
    /// Takes in the next piece of the bytes.
    fn update(&mut self, bytes: &[u8]);

    /// The bytes of the checksum of everything taken in, in the order the provider that asked
    /// for it sends them.
    fn finish(self: Box<Self>) -> Vec<u8>;
}

/// [`Algorithm::CRC32C`] gives the four bytes of the CRC-32C, most significant first.
impl CheckHasher for Crc32cHasher {
    fn update(&mut self, bytes: &[u8]) {
        Self::update(self, bytes);
    }

    fn finish(self: Box<Self>) -> Vec<u8> {
        Self::finish(&self).to_be_bytes().to_vec()
    }
}

/// A checksum a caller can compute: its name, and what starts a [`CheckHasher`] of it.
///
/// Two algorithms are the same when their names are, so a provider gives its own a name that
/// says what it is, such as `md5`.
///
/// ```
/// use chonkstore_storage::{Algorithm, Digest};
///
/// let mut hasher = Algorithm::CRC32C.start();
/// hasher.update(b"hello ");
/// hasher.update(b"world");
/// let digest = Digest::new(Algorithm::CRC32C.name(), hasher.finish());
/// assert_eq!(digest.to_base64(), "yZRlqg==");
/// ```
#[derive(Clone, Copy)]
pub struct Algorithm {
    name: &'static str,
    start: fn() -> Box<dyn CheckHasher>,
}

impl Algorithm {
    /// CRC-32C (Castagnoli), whose digest is four bytes, most significant first.
    pub const CRC32C: Self = Self::new("crc32c", || Box::new(Crc32cHasher::default()));

    /// The algorithm called `name`, which `start` starts a hasher of.
    #[must_use]
    pub const fn new(name: &'static str, start: fn() -> Box<dyn CheckHasher>) -> Self {
        Self { name, start }
    }

    /// The name of the algorithm, which the [`Digest`] of an upload carries.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// A new hasher, which has not taken in any bytes.
    #[must_use]
    pub fn start(&self) -> Box<dyn CheckHasher> {
        (self.start)()
    }
}

impl fmt::Debug for Algorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Algorithm({})", self.name)
    }
}

/// Which checksum a storage service verifies the bytes of an upload against, as
/// [`Provider::upload_check`](crate::Provider::upload_check) says.
///
/// More ways may be added, so a `match` on one needs an arm for the rest. A caller that meets a
/// way it does not know sends its upload without a check, and the bucket refuses the upload.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum UploadCheck {
    /// The service does not verify the bytes, or verifies them without a checksum from the
    /// caller. An upload does not carry a [`Digest`].
    Unverified,
    /// The service verifies the SHA-256 of the bytes. This crate does not compute it. A caller
    /// that names its objects by their sha256 has it, and the rest compute it as they read the
    /// file. An upload carries [`Digest::sha256`].
    Sha256,
    /// The service verifies the checksum that this algorithm computes, which the caller computes
    /// as it reads the file. An upload carries a [`Digest`] with the name of the algorithm.
    Computed(Algorithm),
}

impl UploadCheck {
    /// The name of the algorithm whose [`Digest`] an upload has to carry, or `None` when the
    /// service does not verify the bytes.
    #[must_use]
    pub fn algorithm(&self) -> Option<&'static str> {
        match self {
            Self::Unverified => None,
            Self::Sha256 => Some(Digest::SHA256),
            Self::Computed(algorithm) => Some(algorithm.name()),
        }
    }
}

/// A finished checksum: the name of its algorithm and its bytes. An [`Upload`](crate::Upload)
/// carries the one its service verifies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Digest {
    algorithm: &'static str,
    bytes: Vec<u8>,
}

impl Digest {
    /// The name of SHA-256 as an algorithm, which is what [`UploadCheck::Sha256`] asks for.
    pub const SHA256: &'static str = "sha256";

    /// The checksum `bytes`, which the algorithm called `algorithm` computed.
    #[must_use]
    pub fn new(algorithm: &'static str, bytes: Vec<u8>) -> Self {
        Self { algorithm, bytes }
    }

    /// The SHA-256 `bytes`, for a service that asks for [`UploadCheck::Sha256`].
    #[must_use]
    pub fn sha256(bytes: [u8; 32]) -> Self {
        Self::new(Self::SHA256, bytes.to_vec())
    }

    /// The name of the algorithm that computed the checksum.
    #[must_use]
    pub fn algorithm(&self) -> &'static str {
        self.algorithm
    }

    /// The bytes of the checksum.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The bytes in base64 with `=` padding, as many services take a checksum in a header.
    #[must_use]
    pub fn to_base64(&self) -> String {
        base64(&self.bytes)
    }
}

/// The digest that [`Algorithm::CRC32C`] gives for the same bytes.
impl From<Crc32c> for Digest {
    fn from(crc32c: Crc32c) -> Self {
        Self::new(Algorithm::CRC32C.name(), crc32c.to_be_bytes().to_vec())
    }
}

#[cfg(test)]
mod test {
    use super::{Algorithm, Digest, UploadCheck};
    use crate::crc32c::Crc32c;

    /// What a caller computes a piece at a time is what the service is sent.
    #[test]
    fn the_crc32c_algorithm_gives_the_digest_of_a_crc32c() {
        let mut hasher = Algorithm::CRC32C.start();
        hasher.update(b"1234");
        hasher.update(b"56789");
        let digest = Digest::new(Algorithm::CRC32C.name(), hasher.finish());
        assert_eq!(digest, Digest::from(Crc32c::of_bytes(b"123456789")));
        assert_eq!(digest.to_base64(), "4waSgw==");
        assert_eq!(digest.algorithm(), "crc32c");
    }

    #[test]
    fn each_way_to_check_names_the_digest_it_takes() {
        assert_eq!(UploadCheck::Unverified.algorithm(), None);
        assert_eq!(UploadCheck::Sha256.algorithm(), Some("sha256"));
        let crc32c = UploadCheck::Computed(Algorithm::CRC32C);
        assert_eq!(crc32c.algorithm(), Some("crc32c"));
        assert_eq!(Digest::sha256([7; 32]).bytes(), [7; 32]);
    }
}
