//! sha256, which names every object and listing in the chonkstore, and hashing many files at once.

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::num::NonZero;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use sha2::{Digest, Sha256};

use crate::error::{Error, Result, error};

/// How much of a file is read at a time while hashing it.
const READ_BUFFER_BYTES: usize = 1 << 20;

/// The sha256 of some bytes, written as 64 lowercase hex digits.
///
/// Every object in the store is named by the sha256 of its bytes, and so is every listing.
///
/// # Examples
///
/// ```
/// use chonkstore::Sha256Hash;
///
/// let hash = Sha256Hash::of_bytes(b"hello\n");
/// let text = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";
/// assert_eq!(hash.to_string(), text);
/// assert_eq!(text.parse::<Sha256Hash>()?, hash);
/// # Ok::<(), chonkstore::Error>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sha256Hash([u8; 32]);

impl Sha256Hash {
    /// The sha256 of `bytes`.
    #[must_use]
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// The 32 bytes of the hash, for a store that is sent the sha256 of an upload.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The first byte, which names the directory an object is kept in. It is the `58` in
    /// `objects/sha256/58/5891b5b5...`.
    #[must_use]
    pub fn shard(&self) -> u8 {
        self.0[0]
    }
}

impl fmt::Display for Sha256Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Sha256Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Parses exactly 64 lowercase hex digits. Uppercase is refused, so a hash has one spelling and a
/// file that holds one has one set of bytes.
impl FromStr for Sha256Hash {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let invalid = || {
            error!(
                InvalidInput,
                "{text:?} is not a sha256: it must be 64 lowercase hex digits"
            )
        };
        if text.len() != 64 {
            return Err(invalid());
        }
        let mut bytes = [0u8; 32];
        let (pairs, _) = text.as_bytes().as_chunks::<2>();
        for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
            match (hex_value(*high), hex_value(*low)) {
                (Some(high), Some(low)) => *byte = high << 4 | low,
                _ => return Err(invalid()),
            }
        }
        Ok(Self(bytes))
    }
}

fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

/// A second checksum that is computed while a file is read for its sha256, so that the file is
/// read once.
///
/// A store may need a checksum of its own for an upload. A bucket, for example, may not compute
/// a sha256, but refuse bytes whose CRC-32C is not the one sent with them, and so refuse a file
/// that changed after it was hashed. Which checksum that is depends on the store, so
/// [`UploadChecker`](crate::UploadChecker) is the `Checksum` that computes whichever one a store
/// asks for.
///
/// A checksum that starts the same way every time is `Default`, and is named in [`hash_files`]
/// or [`hash_reader`]. A caller that needs only the sha256 names `()`. One that has to be told
/// something to start is given to [`hash_files_with`] or [`hash_reader_with`].
pub trait Checksum {
    /// The finished checksum. It is `Send` because [`hash_files`] computes it on another thread.
    type Sum: Send;

    /// Takes the next bytes of the file.
    fn update(&mut self, bytes: &[u8]);

    /// The checksum of every byte taken so far. `sha256` is the sha256 of the same bytes, which
    /// the same read computed, for a checksum that is the sha256 or is made from it.
    fn finish(self, sha256: &Sha256Hash) -> Self::Sum;
}

/// No second checksum.
impl Checksum for () {
    type Sum = ();

    fn update(&mut self, _bytes: &[u8]) {}

    fn finish(self, _sha256: &Sha256Hash) -> Self::Sum {}
}

/// A file's bytes as hashed from disk: their sha256, how many there are, and the second checksum
/// that was asked for, which is `()` when none was.
///
/// A listing keeps only the sha256 and the size. The second checksum is for an upload; see
/// [`Checksum`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileEntry<S = ()> {
    /// The sha256 of the bytes.
    pub hash: Sha256Hash,
    /// How many bytes there are.
    pub size: u64,
    /// The second checksum of the bytes.
    pub checksum: S,
}

impl FileEntry {
    /// The entry of a file that holds `bytes`.
    #[cfg(test)]
    pub(crate) fn of_bytes(bytes: &[u8]) -> Self {
        Self {
            hash: Sha256Hash::of_bytes(bytes),
            size: bytes.len() as u64,
            checksum: (),
        }
    }
}

/// Hashes everything `reader` gives until it ends, computing the sha256 and the checksum `C` in
/// one pass.
///
/// # Errors
///
/// Fails with the error of `reader` when a read fails. A read that was interrupted is tried again.
///
/// # Examples
///
/// ```
/// let entry = chonkstore::hash_reader::<()>(&b"hello\n"[..])?;
/// assert_eq!(entry.size, 6);
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn hash_reader<C: Checksum + Default>(reader: impl Read) -> io::Result<FileEntry<C::Sum>> {
    hash_reader_with(reader, C::default())
}

/// Hashes everything `reader` gives until it ends, as [`hash_reader`] does, computing the
/// checksum with `checksum`, which is new and has not taken any bytes.
///
/// # Errors
///
/// Fails as [`hash_reader`] does.
pub fn hash_reader_with<C: Checksum>(
    mut reader: impl Read,
    checksum: C,
) -> io::Result<FileEntry<C::Sum>> {
    let mut buffer = vec![0u8; READ_BUFFER_BYTES];
    hash_into(&mut reader, &mut buffer, checksum)
}

/// Hashes everything `reader` gives until it ends, reading into `buffer`, and computes the
/// sha256 and the checksum of `checksum` in one pass.
fn hash_into<C: Checksum>(
    reader: &mut impl Read,
    buffer: &mut [u8],
    mut checksum: C,
) -> io::Result<FileEntry<C::Sum>> {
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    loop {
        let read = match reader.read(buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let chunk = buffer.get(..read).unwrap_or_default();
        hasher.update(chunk);
        checksum.update(chunk);
        size += chunk.len() as u64;
    }
    let hash = Sha256Hash(hasher.finalize().into());
    Ok(FileEntry {
        hash,
        size,
        checksum: checksum.finish(&hash),
    })
}

/// One file's outcome from [`hash_files`], with the place of its path in the list that was asked
/// for.
type Outcome<S> = (usize, io::Result<FileEntry<S>>);

/// Hashes each file in `paths` and gives one outcome per path, in the same order.
///
/// The files are shared out among as many threads as the machine has cores, because one core of a
/// processor that does not have sha256 instructions hashes only a few hundred megabytes a second.
/// The size is what was read, not what the file system reported beforehand.
///
/// The outcomes carry no path, so that the caller can name each file the way its error messages do.
#[must_use]
pub fn hash_files<C: Checksum + Default>(paths: &[PathBuf]) -> Vec<io::Result<FileEntry<C::Sum>>> {
    hash_files_with(paths, C::default)
}

/// Hashes each file in `paths`, as [`hash_files`] does, computing the checksum of each with what
/// `start` gives, which is called once for each file.
#[must_use]
pub fn hash_files_with<C: Checksum>(
    paths: &[PathBuf],
    start: impl Fn() -> C + Sync,
) -> Vec<io::Result<FileEntry<C::Sum>>> {
    let start = &start;
    let threads = thread::available_parallelism()
        .map_or(1, NonZero::get)
        .min(paths.len())
        .max(1);
    let next = AtomicUsize::new(0);
    let done: Vec<Outcome<C::Sum>> = thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| scope.spawn(|| hash_until_none_are_left(paths, &next, start)))
            .collect();
        // A worker that panicked leaves its files without an outcome, and they are reported as
        // failures below.
        workers
            .into_iter()
            .filter_map(|worker| worker.join().ok())
            .flatten()
            .collect()
    });
    let mut outcomes: Vec<Option<io::Result<FileEntry<C::Sum>>>> =
        paths.iter().map(|_| None).collect();
    for (index, outcome) in done {
        if let Some(slot) = outcomes.get_mut(index) {
            *slot = Some(outcome);
        }
    }
    outcomes
        .into_iter()
        .map(|outcome| {
            outcome.unwrap_or_else(|| Err(io::Error::other("the thread hashing this file stopped")))
        })
        .collect()
}

/// What one thread of [`hash_files_with`] does: it takes the next path that no thread has taken,
/// which `next` counts, hashes the file there with a checksum from `start`, and goes on until
/// every path is taken.
fn hash_until_none_are_left<C: Checksum>(
    paths: &[PathBuf],
    next: &AtomicUsize,
    start: &(impl Fn() -> C + Sync),
) -> Vec<Outcome<C::Sum>> {
    let mut buffer = vec![0u8; READ_BUFFER_BYTES];
    let mut done = Vec::new();
    loop {
        let index = next.fetch_add(1, Ordering::Relaxed);
        let Some(path) = paths.get(index) else {
            break;
        };
        let outcome =
            File::open(path).and_then(|mut file| hash_into(&mut file, &mut buffer, start()));
        done.push((index, outcome));
    }
    done
}

#[cfg(test)]
mod test {
    use std::fs;

    use anyhow::{Context, Result};

    use super::{Checksum, FileEntry, Sha256Hash, hash_files, hash_reader};

    /// The sha256 of "hello\n", from `printf 'hello\n' | shasum -a 256`.
    const HELLO: &str = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";

    /// The sha256 of no bytes.
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    /// A checksum that adds the bytes up, to show that a second checksum sees every byte once.
    #[derive(Default)]
    struct ByteSum(u64);

    impl Checksum for ByteSum {
        type Sum = u64;

        fn update(&mut self, bytes: &[u8]) {
            self.0 += bytes.iter().map(|byte| u64::from(*byte)).sum::<u64>();
        }

        fn finish(self, _sha256: &Sha256Hash) -> u64 {
            self.0
        }
    }

    #[test]
    fn known_bytes_give_their_known_hashes() -> Result<()> {
        assert_eq!(Sha256Hash::of_bytes(b"hello\n").to_string(), HELLO);
        assert_eq!(Sha256Hash::of_bytes(b"").to_string(), EMPTY);
        let entry = hash_reader::<ByteSum>(&b"hello\n"[..])?;
        assert_eq!(entry.hash.to_string(), HELLO);
        assert_eq!(entry.size, 6);
        assert_eq!(entry.checksum, 542);
        Ok(())
    }

    #[test]
    fn hex_round_trips_and_other_spellings_are_refused() -> Result<()> {
        let hash: Sha256Hash = HELLO.parse()?;
        assert_eq!(hash.to_string(), HELLO);
        assert_eq!(hash.shard(), 0x58);
        assert!(HELLO.to_uppercase().parse::<Sha256Hash>().is_err());
        let short = HELLO.get(1..).context("HELLO is empty")?;
        assert!(short.parse::<Sha256Hash>().is_err());
        assert!(format!("{HELLO}0").parse::<Sha256Hash>().is_err());
        assert!(format!("g{short}").parse::<Sha256Hash>().is_err());
        Ok(())
    }

    /// Many files on several threads give each file its own answer, in the order asked.
    #[test]
    fn hashing_many_files_agrees_with_hashing_one() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut paths = Vec::new();
        let mut expected = Vec::new();
        for index in 0..30u32 {
            let path = dir.path().join(format!("file{index}"));
            // Some files span several read buffers.
            let bytes: Vec<u8> = (0..index * 50_000).map(|byte| (byte % 251) as u8).collect();
            fs::write(&path, &bytes)?;
            expected.push(FileEntry {
                hash: Sha256Hash::of_bytes(&bytes),
                size: bytes.len() as u64,
                checksum: bytes.iter().map(|byte| u64::from(*byte)).sum::<u64>(),
            });
            paths.push(path);
        }
        paths.push(dir.path().join("missing"));
        let outcomes = hash_files::<ByteSum>(&paths);
        assert_eq!(outcomes.len(), 31);
        for (outcome, expected) in outcomes.iter().zip(&expected) {
            let entry = outcome.as_ref().ok().context("a file failed to hash")?;
            assert_eq!(entry, expected);
        }
        assert!(outcomes.last().is_some_and(Result::is_err));
        assert!(hash_files::<()>(&[]).is_empty());
        Ok(())
    }
}
