//! A bucket that is a directory of this machine, for tests that need a bucket without a network.
//!
//! [`Local`] is an [`Objects`] whose objects are files. A test builds one in a temp directory and
//! hands it to the code that would be handed a [`Bucket`](crate::Bucket) otherwise, which then
//! runs as it does against a storage service: the names, the root of the address, the checksum
//! of each upload and the pages of a listing are all as they are there.

use std::fs::{self, DirEntry, File};
use std::io::{self, Read, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::address::{BucketAddress, Scheme};
use crate::bucket::{Download, PageRequest, Upload, carried};
use crate::check::{Algorithm, Digest, UploadCheck};
use crate::error::{Result, Traced, error};
use crate::name::ObjectName;
use crate::objects::Objects;
use crate::provider::{Listed, Page, PageToken, Uploaded};

/// How many names a page of a listing holds, unless [`Local::with_page_size`] says otherwise.
/// It is what Google Cloud Storage gives.
const PAGE_SIZE: usize = 1000;

/// A bucket kept in a directory of this machine, whose addresses start with `local://`. It is
/// for tests, of this crate and of the programs that use it: it does not need a network or a
/// sign-in.
///
/// It is built from an address and a directory. The directory stands for the storage service, and
/// the bucket at `local://<name>` is its subdirectory `<name>`. So two addresses with different
/// names are two buckets, and one directory can hold several. An object is the file at its whole
/// name below the bucket, with each slash of the name a directory:
///
/// ```text
/// local://example/tmp/run-1  and the object  scans/page-1.png
/// <dir>/example/tmp/run-1/scans/page-1.png
/// ```
///
/// It keeps what the [`Objects`] trait promises, in the ways a storage service does:
///
/// - It never overwrites or deletes. An upload is copied to a temp file in `<dir>` and then
///   hard-linked to its name. Creating a hard link fails when the name exists, so an object that
///   is there already is left as it was, and a name holds a whole object or is not there.
/// - It asks each upload for the CRC-32C of its bytes, computes the CRC-32C of what it copies,
///   and refuses bytes that do not have the one the upload carries.
/// - A listing comes in pages, in the order of the names. [`Local::with_page_size`] makes the
///   pages small, so that a test with a handful of objects reads several.
///
/// A file that something else puts below the bucket is an object too, so a test can put one
/// there, or read what was uploaded, with `std::fs`.
///
/// It differs from a storage service where a file system does:
///
/// - A name cannot be both an object and the start of other names: with the object `a` there,
///   an upload of `a/b` fails. A file system that does not tell `A` from `a` takes them for one
///   name. Each part of a name can be as long as the file system lets the name of a file be.
/// - The directory must be on a file system that supports hard links.
/// - Nothing is flushed to disk, so what a crash of the machine leaves is not known.
///
/// # Examples
///
/// ```
/// use chonkstore_storage::{
///     BucketAddress, Crc32c, Local, ObjectName, Objects, Upload, Uploaded,
/// };
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let dir = tempfile::tempdir()?;
/// let address = BucketAddress::parse("local://example/tmp/run-1").ok_or("not a bucket")??;
/// let bucket = Local::new(address, dir.path())?;
///
/// let source = dir.path().join("source");
/// std::fs::write(&source, "hello")?;
/// let upload = Upload {
///     name: ObjectName::new("greetings/hello.txt")?,
///     source,
///     check: Some(Crc32c::of_bytes(b"hello").into()),
/// };
/// let outcomes = bucket.upload(&[upload.clone()])?;
/// assert!(matches!(outcomes.as_slice(), [Ok(Uploaded::Created)]));
/// let outcomes = bucket.upload(&[upload])?;
/// assert!(matches!(outcomes.as_slice(), [Ok(Uploaded::AlreadyPresent)]));
///
/// let file = dir.path().join("example/tmp/run-1/greetings/hello.txt");
/// assert_eq!(std::fs::read_to_string(file)?, "hello");
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct Local {
    address: BucketAddress,
    /// The directory that stands for the storage service. The temp file of each upload is made
    /// here, outside every bucket, so that no listing shows one.
    dir: PathBuf,
    /// The directory of the bucket, which is `dir` with the location of the address.
    bucket: PathBuf,
    /// How many names a page of a listing holds. It is not zero.
    page_size: usize,
}

impl Local {
    /// The bucket at `address`, kept below the directory `dir`. Neither `dir` nor the directory
    /// of the bucket need exist: the first upload makes them, and until then the bucket is empty.
    ///
    /// # Errors
    ///
    /// When the scheme of `address` is not [`Scheme::LOCAL`], or when what follows the scheme
    /// cannot be the name of the directory of a bucket. Such a name starts with a letter or a
    /// digit, and has only letters, digits, `-`, `_` and `.` after it.
    pub fn new(address: BucketAddress, dir: impl Into<PathBuf>) -> Result<Self> {
        if address.scheme != Scheme::LOCAL {
            return Err(error!(
                Failed,
                "{address} is not the address of a bucket in a directory, which starts with \
                 `{}://`",
                Scheme::LOCAL
            ));
        }
        let location = address.location.as_str();
        if !names_a_directory(location) {
            return Err(error!(
                Failed,
                "{location:?} cannot name a bucket in a directory: it must start with a letter \
                 or a digit, and have only letters, digits, `-`, `_` and `.` after it"
            ));
        }
        let dir = dir.into();
        Ok(Self {
            bucket: dir.join(location),
            dir,
            address,
            page_size: PAGE_SIZE,
        })
    }

    /// The same bucket, with `page_size` names on each page of a listing. A bucket gives a
    /// thousand until it is told otherwise.
    #[must_use]
    pub fn with_page_size(mut self, page_size: NonZeroUsize) -> Self {
        self.page_size = page_size.get();
        self
    }

    /// The file that holds the object called `name` under the root.
    fn path(&self, name: &ObjectName) -> PathBuf {
        self.bucket.join(self.address.full_name(name.as_str()))
    }

    /// Copies the object of `request` into its file.
    fn fetch(&self, request: &Download) -> Result<()> {
        let object = self.path(&request.name);
        let there = is_object(&object)
            .map_err(|e| error!(Failed, source = e, "looking for {}", object.display()))?;
        if !there {
            return Err(error!(
                NotFound,
                "the bucket {} has no object named {}", self.address, request.name
            ));
        }
        fs::copy(&object, &request.into).map_err(|e| {
            error!(
                Failed,
                source = e,
                "copying {} to {}",
                object.display(),
                request.into.display()
            )
        })?;
        Ok(())
    }

    /// Adds the source file of `request` as its object, unless an object has that name. The
    /// bytes go to a temp file first, which is removed whatever happens.
    fn add(&self, request: &Upload) -> Result<Uploaded> {
        let check = carried(self.upload_check(), request)?;
        let object = self.path(&request.name);
        let temp = self.temp_path();
        let outcome = stage(&request.source, &temp, &object)
            .map_err(|e| error!(Failed, source = e, "uploading {}", request.name))
            .and_then(|computed| verify(request, check.as_ref(), &computed))
            .and_then(|()| link(&temp, &object));
        let _ = fs::remove_file(&temp);
        outcome
    }

    /// A name in the directory that stands for the storage service, which no other upload has.
    fn temp_path(&self) -> PathBuf {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        // The process id keeps the name apart from the uploads of other processes, and the count
        // from the other uploads of this one.
        self.dir
            .join(format!(".chonkstore-upload.{}-{count}", process::id()))
    }

    /// The page of names that `request` asks for.
    ///
    /// The mark for the page after it is the whole name of its last object, and the page after
    /// a mark starts with the first name that sorts after the mark. Every page reads the
    /// directories again.
    fn page(&self, request: &PageRequest) -> Result<Page> {
        let prefix = self.address.full_name(&request.prefix);
        let mut found = Vec::new();
        collect(&self.bucket, "", &prefix, &mut found)
            .map_err(|e| error!(Failed, source = e, "listing {prefix} in {}", self.address))?;
        found.sort_by(|a, b| a.name.cmp(&b.name));
        let after = request.after.as_ref().map(PageToken::as_str);
        let mut rest = found
            .into_iter()
            .filter(|listed| after.is_none_or(|after| listed.name.as_str() > after));
        let objects: Vec<Listed> = rest.by_ref().take(self.page_size).collect();
        let next = objects
            .last()
            .filter(|_| rest.next().is_some())
            .map(|last| PageToken::new(last.name.clone()));
        Ok(Page {
            objects: objects
                .iter()
                .filter_map(|listed| self.under_root(listed))
                .collect(),
            next,
        })
    }

    /// `listed` with its name as it is under the root, or `None` when it is not under the root.
    fn under_root(&self, listed: &Listed) -> Option<Listed> {
        Some(Listed {
            name: self.address.name_under(&listed.name)?.to_owned(),
            size: listed.size,
        })
    }
}

/// A bucket in a directory does what [`Objects`] asks for. It does not sign in and does not
/// reach anything, so an operation does not fail as a whole batch: each request is answered on
/// its own.
impl Objects for Local {
    fn address(&self) -> &BucketAddress {
        &self.address
    }

    /// CRC-32C, which is what Google Cloud Storage verifies, so that a caller computes a
    /// checksum for this bucket as it does for that one.
    fn upload_check(&self) -> UploadCheck {
        UploadCheck::Computed(Algorithm::CRC32C)
    }

    fn exists(&self, names: &[ObjectName]) -> Result<Vec<Result<bool>>> {
        let has = |name: &ObjectName| {
            let object = self.path(name);
            is_object(&object)
                .map_err(|e| error!(Failed, source = e, "looking for {}", object.display()))
        };
        Ok(names.iter().map(has).collect())
    }

    fn download(&self, requests: &[Download]) -> Result<Vec<Result<()>>> {
        let fetch = |request: &Download| {
            // What a failed download leaves in its file is part of the object or what was there
            // before, and the file may be missing.
            self.fetch(request).inspect_err(|_| {
                let _ = fs::remove_file(&request.into);
            })
        };
        Ok(requests.iter().map(fetch).collect())
    }

    fn upload(&self, requests: &[Upload]) -> Result<Vec<Result<Uploaded>>> {
        Ok(requests.iter().map(|request| self.add(request)).collect())
    }

    fn list_pages(&self, requests: &[PageRequest]) -> Result<Vec<Result<Page>>> {
        Ok(requests.iter().map(|request| self.page(request)).collect())
    }
}

/// Whether `location`, the text of an address between `://` and the first slash, can be the name
/// of the directory of a bucket: a letter or a digit, then letters, digits, `-`, `_` and `.`.
///
/// So it is not `.` or `..`, which would be another directory, and it does not start with a dot,
/// as the temp file of an upload does.
fn names_a_directory(location: &str) -> bool {
    let fine = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
    location.bytes().all(fine) && location.starts_with(|first: char| first.is_ascii_alphanumeric())
}

/// Whether `path` is a file, which is what an object is. A directory there is the start of the
/// names of other objects.
fn is_object(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        // `NotADirectory` is a name below a file, as `a/b` is when `a` is an object.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Copies the file `source` to `temp`, and makes the directory that `object` is kept in. It
/// gives the bytes of the CRC-32C of what it copied, as [`Algorithm::CRC32C`] computes them.
fn stage(source: &Path, temp: &Path, object: &Path) -> Result<Vec<u8>, Traced> {
    if let Some(dir) = object.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut source = File::open(source)?;
    let mut copy = File::create(temp)?;
    let mut hasher = Algorithm::CRC32C.start();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = source.read(&mut buffer)?;
        let Some(piece) = buffer.get(..read).filter(|piece| !piece.is_empty()) else {
            break;
        };
        hasher.update(piece);
        copy.write_all(piece)?;
    }
    Ok(hasher.finish())
}

/// Checks that `computed`, the checksum of the bytes that were copied for `request`, is the one
/// that `check` says the caller meant to store.
///
/// # Errors
///
/// When it is not, as when the file changed after the caller read it.
fn verify(request: &Upload, check: Option<&Digest>, computed: &[u8]) -> Result<()> {
    if check.map(Digest::bytes) == Some(computed) {
        return Ok(());
    }
    Err(error!(
        Failed,
        "the bytes of {} do not have the crc32c its upload carries, so they were not stored",
        request.name
    ))
}

/// Hard-links `temp` to `object`, unless that name is taken.
fn link(temp: &Path, object: &Path) -> Result<Uploaded> {
    match fs::hard_link(temp, object) {
        Ok(()) => Ok(Uploaded::Created),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(Uploaded::AlreadyPresent),
        Err(error) => Err(error!(
            Failed,
            source = error,
            "hard-linking {} to {}. A bucket in a directory puts each object in place with a \
             hard link, so that it never overwrites one, and its directory must be on a file \
             system that supports hard links",
            temp.display(),
            object.display()
        )),
    }
}

/// Adds to `found` every file below the directory `dir` whose whole name starts with `prefix`.
///
/// `within` is the name of `dir` in the bucket with a slash after it, or empty for the directory
/// of the bucket, which may be missing.
fn collect(dir: &Path, within: &str, prefix: &str, found: &mut Vec<Listed>) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        visit(&entry?, within, prefix, found)?;
    }
    Ok(())
}

/// Adds `entry` to `found` when it is a file whose whole name starts with `prefix`, and reads it
/// with [`collect`] when it is a directory that can hold such a file. `within` is as [`collect`]
/// takes it. A name that is not Unicode is passed over.
fn visit(entry: &DirEntry, within: &str, prefix: &str, found: &mut Vec<Listed>) -> io::Result<()> {
    let part = entry.file_name();
    let Some(part) = part.to_str() else {
        return Ok(());
    };
    let name = format!("{within}{part}");
    let metadata = fs::metadata(entry.path())?;
    if !metadata.is_dir() {
        if name.starts_with(prefix) {
            let size = metadata.len();
            found.push(Listed { name, size });
        }
        return Ok(());
    }
    let below = format!("{name}/");
    if below.starts_with(prefix) || prefix.starts_with(&below) {
        collect(&entry.path(), &below, prefix, found)?;
    }
    Ok(())
}

#[cfg(test)]
mod test;
