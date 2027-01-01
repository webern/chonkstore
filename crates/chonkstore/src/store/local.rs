//! A store in a local directory, laid out as a bucket is. Tests use it, and so does a backup.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use super::{
    Checked, Download, Store, Stored, TransferError, Upload, Uploaded, flush_all, place_all,
};
use crate::error::{Result, error};
use crate::model::{
    DEFAULT_TEMP_SUFFIX, Key, Kind, Prefix, Sha256Hash, hash_reader, shared_temp_path,
};

/// A directory with the layout of a bucket: `objects/sha256/<2 hex>/<hash>` and
/// `listings/sha256/<2 hex>/<hash>`.
///
/// An upload is copied to a hidden temp name in the directory of the object and checked against
/// its key, then hard-linked to its real name. Creating a hard link fails when the name exists, so
/// an object that is there already, or that another process put there a moment before, is never
/// overwritten. The directory must therefore be on a file system that supports hard links.
///
/// The temp files of a batch are flushed to disk together, before any is linked, and the
/// directories they were linked in are flushed after, with every directory above them up to the
/// parent of the store, any of which may have just been made. So after a crash a real name holds
/// checked bytes or is not there, and once a batch has succeeded its objects stay.
///
/// The CRC-32C of an upload is not checked here: the sha256 is, which is stronger.
#[derive(Clone, Debug)]
pub struct LocalStore {
    root: PathBuf,
}

impl LocalStore {
    /// The store in the directory `root`, which need not exist yet: the first upload makes it.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, key: &Key) -> PathBuf {
        self.root.join(key.to_string())
    }

    /// A new temp name in the directory `key` is kept in, for bytes on their way to becoming `key`
    /// through [`LocalStore::put_checked`]. Being in that directory puts it on the same file
    /// system, as a hard link needs. The directory is created if it is missing.
    ///
    /// A backup downloads from another store to this name, and then puts the checked file in
    /// place without copying it again.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created.
    pub fn temp_path(&self, key: &Key) -> io::Result<PathBuf> {
        let destination = self.path(key);
        let dir = destination.parent().unwrap_or(&self.root);
        fs::create_dir_all(dir)?;
        Ok(shared_temp_path(&destination))
    }

    /// Takes each file of `checked` into the store as its key, without copying it again. Each is
    /// at a name [`LocalStore::temp_path`] gave, on the file system of the store. One outcome per
    /// file, in order, and every temp file is removed.
    ///
    /// The files are flushed to disk all together first, then each is hard-linked to its real name,
    /// then the directories that gained a name are flushed, with the directories above them. It
    /// never overwrites: a key the store has already keeps its bytes, and its answer is
    /// [`Uploaded::AlreadyPresent`].
    #[must_use]
    pub fn put_checked(&self, checked: &[Checked]) -> Vec<Result<Uploaded, TransferError>> {
        let temps: Vec<&Path> = checked.iter().map(|file| file.path.as_path()).collect();
        let mut outcomes: Vec<Result<Uploaded, TransferError>> = checked
            .iter()
            .zip(flush_all(&temps))
            .map(|(file, flushed)| {
                flushed?;
                self.link(&file.key, &file.path)
            })
            .collect();
        for file in checked {
            // The temp name is only a way to the real one, whether the link was made or not.
            let _ = fs::remove_file(&file.path);
        }
        self.flush_dirs(checked, &mut outcomes);
        outcomes
    }

    /// Flushes each directory that gained a name when `checked` was linked, and every directory
    /// above it up to the parent of the store, since [`LocalStore::temp_path`] may have made any
    /// of them. An object below a directory that could not be flushed has its outcome changed to
    /// that failure.
    fn flush_dirs(&self, checked: &[Checked], outcomes: &mut [Result<Uploaded, TransferError>]) {
        let dirs: BTreeSet<PathBuf> = checked
            .iter()
            .zip(outcomes.iter())
            .filter(|(_, outcome)| matches!(outcome, Ok(Uploaded::Created)))
            .flat_map(|(file, _)| self.dirs_above(&file.key))
            .collect();
        let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
        for (dir, flushed) in dirs.iter().zip(flush_all(&dirs)) {
            if let Err(error) = flushed {
                self.fail_below(dir, &error, checked, outcomes);
            }
        }
    }

    /// The directory `key` is kept in, and every directory above it up to the parent of the
    /// store.
    fn dirs_above(&self, key: &Key) -> Vec<PathBuf> {
        let top = self.root.parent().unwrap_or(&self.root);
        let mut dirs = Vec::new();
        for dir in self.path(key).ancestors().skip(1) {
            dirs.push(dir.to_path_buf());
            if dir == top {
                break;
            }
        }
        dirs
    }

    /// Changes the outcome of each object that was linked below `dir` to say that `dir` could not
    /// be flushed, which is the failure `error`.
    fn fail_below(
        &self,
        dir: &Path,
        error: &io::Error,
        checked: &[Checked],
        outcomes: &mut [Result<Uploaded, TransferError>],
    ) {
        for (file, outcome) in checked.iter().zip(outcomes) {
            if matches!(outcome, Ok(Uploaded::Created)) && self.path(&file.key).starts_with(dir) {
                *outcome = Err(TransferError::Io(io::Error::new(
                    error.kind(),
                    format!("flushing {}: {error}", dir.display()),
                )));
            }
        }
    }

    /// Hard-links `temp` to the real name of `key`, unless that name is taken.
    fn link(&self, key: &Key, temp: &Path) -> Result<Uploaded, TransferError> {
        let destination = self.path(key);
        match fs::hard_link(temp, &destination) {
            Ok(()) => Ok(Uploaded::Created),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Ok(Uploaded::AlreadyPresent)
            }
            Err(error) => Err(TransferError::Io(io::Error::new(
                error.kind(),
                format!(
                    "could not hard-link {} to {}: {error}. A local store puts each object in place \
                     with a hard link, so that it never overwrites one; its directory must be on a \
                     file system that supports hard links, and the temp file on the same one",
                    temp.display(),
                    destination.display()
                ),
            ))),
        }
    }

    /// Copies the source of `request` to a temp file in the store, checked against its key, ready
    /// for [`LocalStore::put_checked`]. None when the store has the key already.
    fn stage(&self, request: &Upload) -> Result<Option<Checked>, TransferError> {
        if self.path(&request.key).try_exists()? {
            return Ok(None);
        }
        let temp = self.temp_path(&request.key)?;
        match copy_checked(&request.source, &temp, &request.key) {
            Ok(checked) => Ok(Some(checked)),
            Err(error) => {
                let _ = fs::remove_file(&temp);
                Err(error)
            }
        }
    }

    /// Copies the key of `request` to its temp file, ready for [`place_all`].
    fn copy_out(&self, request: &Download) -> Result<(), TransferError> {
        let temp = &request.temp;
        let source = match File::open(self.path(&request.key)) {
            Ok(source) => source,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(TransferError::NotFound);
            }
            Err(error) => return Err(error.into()),
        };
        if let Some(dir) = request.destination.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = File::create_new(temp)?;
        if let Err(error) = io::copy(&mut &source, &mut file) {
            let _ = fs::remove_file(temp);
            return Err(error.into());
        }
        Ok(())
    }

    /// Removes the temp files a process that was stopped left in the directories of the store.
    ///
    /// Nothing else may be writing to the store while it runs, or its temp files would go too. A
    /// backup sweeps the directory it copies into, so publishing into a backup directory, with
    /// the environment variable of the program naming it, while a backup into it runs is not
    /// supported.
    ///
    /// A temp file here is one whose name ends in [`DEFAULT_TEMP_SUFFIX`], whatever names the
    /// program goes by.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if a directory of the
    /// store cannot be read or a temp file cannot be removed.
    pub fn sweep(&self) -> Result<()> {
        for prefix in [Kind::Object, Kind::Listing].into_iter().flat_map(shards) {
            sweep_dir(&self.root.join(prefix.to_string()))?;
        }
        Ok(())
    }

    /// The keys in one shard directory, `objects/sha256/4a/` say, with their sizes. Hidden names
    /// are uploads in progress and are passed over, as is anything else that is not a key of this
    /// shard.
    fn list_shard(&self, kind: Kind, shard: u8, into: &mut Vec<Stored>) -> Result<()> {
        let prefix = Prefix {
            kind,
            shard: Some(shard),
        };
        let dir = self.root.join(prefix.to_string());
        let unlisted = |e: io::Error| error!(Unavailable, source = e, "listing {}", dir.display());
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(unlisted(error)),
        };
        for entry in entries {
            let entry = entry.map_err(unlisted)?;
            let name = entry.file_name();
            let Some(hash) = name
                .to_str()
                .and_then(|name| name.parse::<Sha256Hash>().ok())
            else {
                continue;
            };
            if hash.shard() == shard {
                let size = entry
                    .metadata()
                    .map_err(|e| {
                        error!(
                            Unavailable,
                            source = e,
                            "reading {}",
                            entry.path().display()
                        )
                    })?
                    .len();
                into.push(Stored {
                    key: Key { kind, hash },
                    size,
                });
            }
        }
        Ok(())
    }
}

/// Removes the temp files in `dir`, one of the shard directories of the store, which may be
/// missing.
fn sweep_dir(dir: &Path) -> Result<()> {
    let unread = |e: io::Error| error!(Unavailable, source = e, "reading {}", dir.display());
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(unread(error)),
    };
    for entry in entries {
        let entry = entry.map_err(unread)?;
        if entry
            .file_name()
            .to_string_lossy()
            .ends_with(DEFAULT_TEMP_SUFFIX)
        {
            let path = entry.path();
            fs::remove_file(&path)
                .map_err(|e| error!(Unavailable, source = e, "removing {}", path.display()))?;
        }
    }
    Ok(())
}

/// The 256 prefixes that between them hold every key of `kind`, one for each first byte of a
/// hash.
fn shards(kind: Kind) -> impl Iterator<Item = Prefix> {
    (0..=u8::MAX).map(move |shard| Prefix {
        kind,
        shard: Some(shard),
    })
}

impl Store for LocalStore {
    /// The canonical path of the directory, so that two ways of naming it give one identity. A
    /// directory not made yet is named by the canonical path of its nearest existing ancestor, so
    /// that it keeps its identity once its first upload makes it.
    fn identity(&self) -> String {
        let mut missing = Vec::new();
        let mut existing = self.root.as_path();
        let canonical = loop {
            if let Ok(canonical) = existing.canonicalize() {
                break canonical;
            }
            match (existing.parent(), existing.file_name()) {
                (Some(parent), Some(name)) => {
                    missing.push(name);
                    existing = parent;
                }
                _ => break existing.to_path_buf(),
            }
        };
        let mut path = canonical;
        path.extend(missing.iter().rev());
        path.display().to_string()
    }

    fn exists(&self, keys: &[Key]) -> Result<BTreeSet<Key>> {
        let mut present = BTreeSet::new();
        for key in keys {
            let path = self.path(key);
            let exists = path
                .try_exists()
                .map_err(|e| error!(Unavailable, source = e, "looking for {}", path.display()))?;
            if exists {
                present.insert(*key);
            }
        }
        Ok(present)
    }

    /// Never fails as a whole: every failure here belongs to one transfer. The batch is placed
    /// together, so the downloads that are to be flushed are flushed all at once.
    fn download(&self, requests: &[Download]) -> Result<Vec<Result<Checked, TransferError>>> {
        let copies: Vec<Result<(), TransferError>> = requests
            .iter()
            .map(|request| self.copy_out(request))
            .collect();
        let places: Vec<usize> = (0..requests.len())
            .filter(|place| copies.get(*place).is_some_and(Result::is_ok))
            .collect();
        let mut outcomes: Vec<Result<Checked, TransferError>> = copies
            .into_iter()
            .map(|copy| copy.and(Err(TransferError::Other("it was not placed".to_owned()))))
            .collect();
        let placing: Vec<(&Download, &Path)> = places
            .iter()
            .filter_map(|place| requests.get(*place))
            .map(|request| (request, request.temp.as_path()))
            .collect();
        for (place, placed) in places.iter().zip(place_all(&placing)) {
            if let Some(outcome) = outcomes.get_mut(*place) {
                *outcome = placed;
            }
        }
        Ok(outcomes)
    }

    /// Never fails as a whole: every failure here belongs to one transfer. The batch is put in
    /// place together, by [`LocalStore::put_checked`].
    fn upload(&self, requests: &[Upload]) -> Result<Vec<Result<Uploaded, TransferError>>> {
        let mut outcomes = Vec::with_capacity(requests.len());
        let mut staged = Vec::new();
        let mut places = Vec::new();
        for (place, request) in requests.iter().enumerate() {
            match self.stage(request) {
                Ok(Some(temp)) => {
                    staged.push(temp);
                    places.push(place);
                    outcomes.push(Err(TransferError::Other("it was not put".to_owned())));
                }
                Ok(None) => outcomes.push(Ok(Uploaded::AlreadyPresent)),
                Err(error) => outcomes.push(Err(error)),
            }
        }
        for (place, put) in places.into_iter().zip(self.put_checked(&staged)) {
            if let Some(outcome) = outcomes.get_mut(place) {
                *outcome = put;
            }
        }
        Ok(outcomes)
    }

    fn list(&self, prefix: Prefix) -> Result<Vec<Stored>> {
        let mut stored = Vec::new();
        match prefix.shard {
            Some(shard) => self.list_shard(prefix.kind, shard, &mut stored)?,
            None => {
                for shard in 0..=u8::MAX {
                    self.list_shard(prefix.kind, shard, &mut stored)?;
                }
            }
        }
        stored.sort();
        Ok(stored)
    }
}

/// Copies `source` to a new file at `temp`, and fails unless its bytes have the sha256 `key` names.
/// A source that changed after it was hashed is caught here, and is not stored under a name that
/// does not match it. The copy is not flushed: [`LocalStore::put_checked`] flushes a batch at once.
fn copy_checked(source: &Path, temp: &Path, key: &Key) -> Result<Checked, TransferError> {
    let mut writer = File::create_new(temp)?;
    let copied = hash_reader::<()>(Tee {
        reader: File::open(source)?,
        writer: &mut writer,
    })?;
    if copied.hash != key.hash {
        return Err(TransferError::WrongHash {
            actual: copied.hash,
        });
    }
    Ok(Checked {
        key: *key,
        path: temp.to_owned(),
    })
}

/// A reader that writes everything it reads to `writer` too.
struct Tee<R, W> {
    reader: R,
    writer: W,
}

impl<R: Read, W: Write> Read for Tee<R, W> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.reader.read(buffer)?;
        self.writer
            .write_all(buffer.get(..read).unwrap_or_default())?;
        Ok(read)
    }
}

#[cfg(test)]
mod test {
    use std::fs;
    use std::path::Path;

    use anyhow::{Context, Result, bail};
    use chonkstore_storage::Crc32c;

    use super::LocalStore;
    use crate::model::{Key, Kind, Prefix, Sha256Hash, shared_temp_path};
    use crate::store::{Checked, Download, Store, Stored, TransferError, Upload, Uploaded};

    fn object(bytes: &[u8]) -> Key {
        Key {
            kind: Kind::Object,
            hash: Sha256Hash::of_bytes(bytes),
        }
    }

    fn upload_one(store: &LocalStore, key: Key, source: &Path) -> Result<Uploaded> {
        let request = Upload {
            key,
            source: source.to_owned(),
            crc32c: Crc32c::of_bytes(&fs::read(source)?),
        };
        match store.upload(&[request])?.pop() {
            Some(Ok(uploaded)) => Ok(uploaded),
            Some(Err(error)) => bail!("upload failed: {error}"),
            None => bail!("no outcome"),
        }
    }

    /// Every name under `dir`, so a test can see that nothing was left behind.
    fn names_under(dir: &Path) -> Result<Vec<String>> {
        let mut names = Vec::new();
        add_names(dir, dir, &mut names)?;
        names.sort();
        Ok(names)
    }

    /// Adds to `names` the path, relative to `top`, of every file in `dir` and below it.
    fn add_names(top: &Path, dir: &Path, names: &mut Vec<String>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                add_names(top, &entry.path(), names)?;
            } else {
                let relative = entry.path().strip_prefix(top)?.to_owned();
                names.push(relative.to_string_lossy().into_owned());
            }
        }
        Ok(())
    }

    /// Two names for one directory give one identity, before the directory is made and after.
    #[test]
    fn one_identity_for_one_directory() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let roundabout = LocalStore::new(dir.path().join("a/../store"));
        fs::create_dir(dir.path().join("a"))?;
        let before = roundabout.identity();
        fs::create_dir(dir.path().join("store"))?;
        let direct = LocalStore::new(dir.path().join("store"));
        assert_eq!(before, direct.identity());
        assert_eq!(
            direct.identity(),
            dir.path()
                .canonicalize()?
                .join("store")
                .display()
                .to_string()
        );
        assert_ne!(direct.identity(), LocalStore::new(dir.path()).identity());
        Ok(())
    }

    #[test]
    fn uploads_into_the_store_layout() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = LocalStore::new(dir.path().join("store"));
        let source = dir.path().join("hello");
        fs::write(&source, b"hello\n")?;
        let key = object(b"hello\n");

        assert!(store.exists(&[key])?.is_empty());
        assert_eq!(upload_one(&store, key, &source)?, Uploaded::Created);
        assert_eq!(store.exists(&[key])?.into_iter().collect::<Vec<_>>(), [key]);
        assert_eq!(names_under(&dir.path().join("store"))?, [key.to_string()]);
        assert_eq!(
            fs::read(dir.path().join("store").join(key.to_string()))?,
            b"hello\n"
        );
        Ok(())
    }

    /// An upload of a key the store has is success, and the stored bytes stay as they were even
    /// when the source would say otherwise.
    #[test]
    fn never_overwrites() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = LocalStore::new(dir.path().join("store"));
        let source = dir.path().join("hello");
        fs::write(&source, b"hello\n")?;
        let key = object(b"hello\n");
        assert_eq!(upload_one(&store, key, &source)?, Uploaded::Created);

        fs::write(&source, b"changed")?;
        assert_eq!(upload_one(&store, key, &source)?, Uploaded::AlreadyPresent);
        assert_eq!(
            fs::read(dir.path().join("store").join(key.to_string()))?,
            b"hello\n"
        );
        assert_eq!(names_under(&dir.path().join("store"))?, [key.to_string()]);
        Ok(())
    }

    #[test]
    fn refuses_a_source_that_does_not_match_its_key() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = LocalStore::new(dir.path().join("store"));
        let source = dir.path().join("liar");
        fs::write(&source, b"not hello")?;
        let key = object(b"hello\n");
        let crc32c = Crc32c::of_bytes(b"not hello");
        let outcome = store.upload(&[Upload {
            key,
            source,
            crc32c,
        }])?;
        assert!(matches!(
            outcome.as_slice(),
            [Err(TransferError::WrongHash { .. })]
        ));
        assert!(store.exists(&[key])?.is_empty());
        let names = names_under(&dir.path().join("store"))?;
        assert!(names.is_empty(), "{names:?}");
        Ok(())
    }

    #[test]
    fn answers_each_transfer_of_a_batch_on_its_own() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = LocalStore::new(dir.path().join("store"));
        let good = dir.path().join("good");
        fs::write(&good, b"good")?;
        let requests = [
            Upload {
                key: object(b"good"),
                source: good.clone(),
                crc32c: Crc32c::of_bytes(b"good"),
            },
            Upload {
                key: object(b"missing"),
                source: dir.path().join("missing"),
                crc32c: Crc32c::of_bytes(b"missing"),
            },
            Upload {
                key: object(b"good"),
                source: good,
                crc32c: Crc32c::of_bytes(b"good"),
            },
        ];
        let outcomes = store.upload(&requests)?;
        assert!(matches!(
            outcomes.as_slice(),
            [
                Ok(Uploaded::Created),
                Err(TransferError::Io(_)),
                Ok(Uploaded::AlreadyPresent)
            ]
        ));
        Ok(())
    }

    #[test]
    fn downloads_and_checks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = LocalStore::new(dir.path().join("store"));
        let source = dir.path().join("hello");
        fs::write(&source, b"hello\n")?;
        let key = object(b"hello\n");
        upload_one(&store, key, &source)?;

        let tree = dir.path().join("tree");
        let requests = [
            Download {
                key,
                size: Some(6),
                temp: shared_temp_path(&tree.join("a b/hello.txt")),
                destination: tree.join("a b/hello.txt"),
                flush: true,
            },
            Download {
                key,
                size: None,
                temp: shared_temp_path(&tree.join("again.txt")),
                destination: tree.join("again.txt"),
                flush: true,
            },
            Download {
                key: object(b"absent"),
                size: Some(6),
                temp: shared_temp_path(&tree.join("absent")),
                destination: tree.join("absent"),
                flush: true,
            },
            Download {
                key,
                size: Some(7),
                temp: shared_temp_path(&tree.join("wrong size")),
                destination: tree.join("wrong size"),
                flush: true,
            },
        ];
        let outcomes = store.download(&requests)?;
        assert!(matches!(
            outcomes.as_slice(),
            [
                Ok(_),
                Ok(_),
                Err(TransferError::NotFound),
                Err(TransferError::WrongSize { .. })
            ]
        ));
        assert_eq!(fs::read(tree.join("a b/hello.txt"))?, b"hello\n");
        assert_eq!(names_under(&tree)?, ["a b/hello.txt", "again.txt"]);
        Ok(())
    }

    /// An object that rotted in the store is refused, and nothing is left at the destination.
    #[test]
    fn refuses_a_corrupt_object() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = LocalStore::new(dir.path().join("store"));
        let source = dir.path().join("hello");
        fs::write(&source, b"hello\n")?;
        let key = object(b"hello\n");
        upload_one(&store, key, &source)?;
        fs::write(dir.path().join("store").join(key.to_string()), b"jello\n")?;

        let tree = dir.path().join("tree");
        let request = Download {
            key,
            size: Some(6),
            temp: shared_temp_path(&tree.join("hello.txt")),
            destination: tree.join("hello.txt"),
            flush: true,
        };
        let outcome = store.download(&[request])?;
        assert!(matches!(
            outcome.as_slice(),
            [Err(TransferError::WrongHash { .. })]
        ));
        let names = names_under(&tree)?;
        assert!(names.is_empty(), "{names:?}");
        Ok(())
    }

    /// A backup downloads from one store straight into another: into a temp name in the backup,
    /// checked there, then put in place without a second copy and without overwriting.
    #[test]
    fn downloads_straight_into_another_store() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bucket = LocalStore::new(dir.path().join("bucket"));
        let backup = LocalStore::new(dir.path().join("backup"));
        let source = dir.path().join("hello");
        fs::write(&source, b"hello\n")?;
        let key = object(b"hello\n");
        upload_one(&bucket, key, &source)?;

        for expected in [Uploaded::Created, Uploaded::AlreadyPresent] {
            let temp = backup.temp_path(&key)?;
            let request = Download {
                key,
                size: Some(6),
                temp: shared_temp_path(&temp.clone()),
                destination: temp.clone(),
                flush: false,
            };
            let checked = bucket
                .download(std::slice::from_ref(&request))?
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            let put = backup.put_checked(&checked);
            assert!(
                matches!(put.as_slice(), [Ok(uploaded)] if *uploaded == expected),
                "{put:?}"
            );
            assert!(!temp.exists());
        }
        assert_eq!(names_under(&dir.path().join("backup"))?, [key.to_string()]);
        assert_eq!(
            fs::read(dir.path().join("backup").join(key.to_string()))?,
            b"hello\n"
        );

        // Bytes already in place are not overwritten by a later put, and a batch answers each of
        // its files on its own. Only a test can make a Checked whose bytes were not checked.
        let other = object(b"other");
        let taken = backup.temp_path(&key)?;
        fs::write(&taken, b"other")?;
        let fresh = backup.temp_path(&other)?;
        fs::write(&fresh, b"other")?;
        let put = backup.put_checked(&[
            Checked {
                key,
                path: taken.clone(),
            },
            Checked {
                key: other,
                path: fresh.clone(),
            },
        ]);
        assert!(
            matches!(
                put.as_slice(),
                [Ok(Uploaded::AlreadyPresent), Ok(Uploaded::Created)]
            ),
            "{put:?}"
        );
        assert_eq!(
            fs::read(dir.path().join("backup").join(key.to_string()))?,
            b"hello\n"
        );
        assert!(!taken.exists() && !fresh.exists());
        assert_eq!(names_under(&dir.path().join("backup"))?.len(), 2);
        Ok(())
    }

    /// A stopped process's temp files are swept away, and nothing else is.
    #[test]
    fn sweeps_leftover_temp_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = LocalStore::new(dir.path().join("store"));
        let source = dir.path().join("hello");
        fs::write(&source, b"hello\n")?;
        let key = object(b"hello\n");
        upload_one(&store, key, &source)?;
        let leftover = store.temp_path(&object(b"partial"))?;
        fs::write(&leftover, b"part")?;
        store.sweep()?;
        assert_eq!(names_under(&dir.path().join("store"))?, [key.to_string()]);
        Ok(())
    }

    #[test]
    fn lists_by_prefix() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("store");
        let store = LocalStore::new(&root);
        let listed = store.list(Prefix {
            kind: Kind::Object,
            shard: None,
        })?;
        assert!(listed.is_empty(), "{listed:?}");

        let mut objects = Vec::new();
        for index in 0..40u32 {
            let bytes = index.to_string();
            let source = dir.path().join(&bytes);
            fs::write(&source, &bytes)?;
            let key = object(bytes.as_bytes());
            upload_one(&store, key, &source)?;
            objects.push(Stored {
                key,
                size: bytes.len() as u64,
            });
        }
        let listing = Key {
            kind: Kind::Listing,
            hash: Sha256Hash::of_bytes(b"listing"),
        };
        let source = dir.path().join("listing");
        fs::write(&source, b"listing")?;
        upload_one(&store, listing, &source)?;
        // An upload in progress, and a stray file, are not keys.
        let shard_dir = root.join(
            Prefix {
                kind: Kind::Object,
                shard: Some(objects[0].key.hash.shard()),
            }
            .to_string(),
        );
        fs::write(
            shard_dir.join(format!(".{}.1-1.chonkstore-part", objects[0].key.hash)),
            b"partial",
        )?;
        fs::write(shard_dir.join("notes.txt"), b"stray")?;

        objects.sort();
        assert_eq!(
            store.list(Prefix {
                kind: Kind::Object,
                shard: None
            })?,
            objects
        );
        assert_eq!(
            store.list(Prefix {
                kind: Kind::Listing,
                shard: None
            })?,
            [Stored {
                key: listing,
                size: 7
            }]
        );
        let shard = objects
            .first()
            .map(|stored| stored.key.hash.shard())
            .context("no objects")?;
        let in_shard: Vec<Stored> = objects
            .iter()
            .copied()
            .filter(|stored| stored.key.hash.shard() == shard)
            .collect();
        assert_eq!(
            store.list(Prefix {
                kind: Kind::Object,
                shard: Some(shard)
            })?,
            in_shard
        );
        Ok(())
    }
}
