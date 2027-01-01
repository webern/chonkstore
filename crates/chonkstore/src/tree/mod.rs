//! The chonk tree: the directory of a worktree where fetched chonks are ordinary files under their
//! real names, and where chonkstore keeps its local indexes.

mod index;
mod temp;
mod walk;

use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;

pub use index::{Fetched, LocalIndex, Modified};
pub(crate) use temp::write_atomically;
#[cfg(test)]
pub(crate) use walk::scan;
pub use walk::{Found, Walked, walk};

use crate::error::{Error, InContext, Result, error};
use crate::model::{ChonkName, ChonkPath, ListedFile, Locations, Names, hash_files};

/// The chonk tree of one worktree.
///
/// A chonk's files are at `<tree>/<chonk>/<path>`, where `<tree>` is the chonk tree directory that
/// the caller's [`Locations`] name, `.chonks` unless they say otherwise.
///
/// The records of the tree are in its record directory, `<tree>/<records>/`: the local index of
/// each chonk, `<chonk>.index`, and the file the lock of the worktree is held on. `<records>` is
/// the record directory of the [`Names`] the locations carry, `.chonkstore` unless they say
/// otherwise. No chonk can have that name, because the name of a chonk may not start with `.`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChonkTree {
    /// The chonk tree's directory on disk.
    root: PathBuf,
    /// The chonk tree's directory relative to the top of the worktree, as messages show it.
    shown: String,
    /// The names the program goes by, which say what the record directory and the temp files of
    /// the tree are called.
    names: Names,
}

/// What is on disk where a chonk's file belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnDisk {
    /// Nothing.
    Missing,
    /// A file, with the hash and size of its bytes.
    File(ListedFile),
    /// A directory or anything else that is not a file.
    Other,
}

impl ChonkTree {
    /// The chonk tree of the worktree at `worktree`, in the directory `locations` names.
    #[must_use]
    pub fn new(worktree: &Path, locations: &Locations) -> Self {
        let mut root = worktree.to_owned();
        root.extend(locations.tree_dir().split('/'));
        Self {
            root,
            shown: locations.tree_dir().to_owned(),
            names: locations.names().clone(),
        }
    }

    /// The names the program goes by, as the locations the tree was made from carry them.
    #[must_use]
    pub fn names(&self) -> &Names {
        &self.names
    }

    /// The chonk tree's directory on disk.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The record directory on disk: the directory in the chonk tree that holds the local index
    /// of each chonk and the file the lock of the worktree is held on.
    #[must_use]
    pub fn state_dir(&self) -> PathBuf {
        self.root.join(self.names.state_dir())
    }

    /// Where the file at `path` in `chonk` is on disk.
    #[must_use]
    pub fn file(&self, chonk: &ChonkName, path: &ChonkPath) -> PathBuf {
        let mut file = self.chonk_dir(chonk);
        file.extend(path.components());
        file
    }

    /// The file at `path` in `chonk` as messages show it: relative to the top of the worktree, as
    /// `.chonks/photos/album/meta.json`.
    #[must_use]
    pub fn shown(&self, chonk: &ChonkName, path: &ChonkPath) -> String {
        format!("{}/{chonk}/{path}", self.shown)
    }

    /// The directory of `chonk` as messages show it, as `.chonks/photos`.
    #[must_use]
    pub fn chonk_shown(&self, chonk: &ChonkName) -> String {
        format!("{}/{chonk}", self.shown)
    }

    /// The local index of `chonk` as messages show it, as `.chonks/.chonkstore/photos.index`.
    #[must_use]
    pub fn index_shown(&self, chonk: &ChonkName) -> String {
        format!("{}/{}/{chonk}.index", self.shown, self.names.state_dir())
    }

    /// Where the chonk's files are on disk.
    #[must_use]
    pub fn chonk_dir(&self, chonk: &ChonkName) -> PathBuf {
        self.root.join(chonk.as_str())
    }

    /// Takes the worktree's lock, which every command that writes to the chonk tree or a local
    /// index holds while it runs, so that two at once cannot lose each other's records.
    ///
    /// It is an operating-system lock on the file `lock` in the record directory, which holds the
    /// id of the process that took it, for the message another one gets. The operating system
    /// lets go of the lock when the process ends, however it ends, so the file left behind is
    /// harmless.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if another process
    /// holds the lock, or if the lock file cannot be created, locked or written.
    pub fn lock(&self) -> Result<FileLock> {
        let dir = self.state_dir();
        let shown = format!("{}/{}/lock", self.shown, self.names.state_dir());
        fs::create_dir_all(&dir)
            .map_err(|e| error!(Unavailable, source = e, "creating {}", dir.display()))?;
        let path = dir.join("lock");
        let mut file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| error!(Unavailable, source = e, "opening {shown}"))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let holder = fs::read_to_string(&path).unwrap_or_default();
                return Err(error!(
                    Unavailable,
                    "another {} (process {}) is fetching, publishing or dropping in this worktree. \
                     Run one at a time",
                    self.names.command(),
                    holder.trim()
                ));
            }
            Err(TryLockError::Error(e)) => {
                return Err(error!(Unavailable, source = e, "locking {shown}"));
            }
        }
        file.set_len(0)
            .and_then(|()| writeln!(file, "{}", process::id()))
            .map_err(|e| error!(Unavailable, source = e, "writing {shown}"))?;
        Ok(FileLock { file })
    }

    /// Where the local index of `chonk` is on disk.
    #[must_use]
    pub fn index_path(&self, chonk: &ChonkName) -> PathBuf {
        self.state_dir().join(format!("{chonk}.index"))
    }

    /// The local index of `chonk`, or an empty one when it does not have one yet.
    ///
    /// An index file whose first line is not the one this program writes is in another format,
    /// which a program of another version writes. It is not read and not replaced, because it is
    /// the only record of what was fetched: without it a publish cannot tell a chonk tree that is
    /// older than the lock lines from one a person edited. The error says how to make a new one.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the file is in
    /// another format, with a message that names the file to delete and the fetch to run after,
    /// or if it is in this format and is damaged, with a message that names the line. Fails with
    /// [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the file is there and cannot
    /// be read.
    pub fn load_index(&self, chonk: &ChonkName) -> Result<LocalIndex> {
        let path = self.index_path(chonk);
        let Some(bytes) = index::read(&path)? else {
            return Ok(LocalIndex::default());
        };
        if !index::has_header(&bytes) {
            return Err(self.other_format(chonk, &bytes));
        }
        LocalIndex::parse(&bytes).in_context(|| format!("reading {}", path.display()))
    }

    /// The error for the index file of `chonk` when its `bytes` do not start with the first line
    /// this program writes. It tells a person to delete the file and fetch again.
    fn other_format(&self, chonk: &ChonkName, bytes: &[u8]) -> Error {
        let shown = self.index_shown(chonk);
        error!(
            InvalidInput,
            "{shown} is not in the format this program reads: its first line is {:?}, and not \
             {:?}. A program of another version may have fetched here. Delete {shown}, then fetch \
             again what was fetched of the chonk, as `{} fetch {chonk}` does for all of it. The \
             fetch hashes the files that are here, downloads only the ones that are missing, and \
             leaves alone a file that differs from the lock file",
            index::first_line(bytes),
            index::header(),
            self.names.command()
        )
    }

    /// Writes the local index of `chonk`.
    ///
    /// # Errors
    ///
    /// Fails as [`LocalIndex::save`] does.
    pub fn save_index(&self, chonk: &ChonkName, index: &LocalIndex) -> Result<()> {
        index.save(&self.index_path(chonk), &self.names)
    }

    /// What is on disk at each of `files` in `chonk`, one answer per file, in order.
    ///
    /// Each file is given with its record in the local index, if it has one. A file whose size and
    /// modification time match its record is taken to hold the recorded bytes. Every other file is
    /// hashed, all of them together on as many threads as there are cores.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if a file's metadata
    /// or bytes cannot be read.
    pub fn on_disk(
        &self,
        chonk: &ChonkName,
        files: &[(&ChonkPath, Option<&Fetched>)],
    ) -> Result<Vec<OnDisk>> {
        let mut answers = Vec::with_capacity(files.len());
        let mut to_hash = Vec::new();
        for (index, (path, fetched)) in files.iter().enumerate() {
            let known = self.known_without_hashing(chonk, path, *fetched)?;
            if known.is_none() {
                to_hash.push((index, path));
            }
            // `Missing` stands in for a file to hash until its hash is known.
            answers.push(known.unwrap_or(OnDisk::Missing));
        }
        let paths: Vec<PathBuf> = to_hash
            .iter()
            .map(|(_, path)| self.file(chonk, path))
            .collect();
        for ((index, path), entry) in to_hash.iter().zip(hash_files::<()>(&paths)) {
            let entry = entry.map_err(|e| {
                error!(
                    Unavailable,
                    source = e,
                    "hashing {}",
                    self.shown(chonk, path)
                )
            })?;
            if let Some(answer) = answers.get_mut(*index) {
                *answer = OnDisk::File(entry.into());
            }
        }
        Ok(answers)
    }

    /// What is on disk at `path` in `chonk`, when that can be said without reading the file's
    /// bytes, and `None` when the file there has to be hashed. `fetched` is the file's record in
    /// the local index, if it has one.
    fn known_without_hashing(
        &self,
        chonk: &ChonkName,
        path: &ChonkPath,
        fetched: Option<&Fetched>,
    ) -> Result<Option<OnDisk>> {
        let metadata = match fs::symlink_metadata(self.file(chonk, path)) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Some(OnDisk::Missing));
            }
            // A file above it in the way says that nothing is at the path.
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                return Ok(Some(OnDisk::Other));
            }
            Err(e) => {
                let shown = self.shown(chonk, path);
                return Err(error!(Unavailable, source = e, "reading {shown}"));
            }
        };
        if !metadata.is_file() {
            return Ok(Some(OnDisk::Other));
        }
        Ok(fetched
            .filter(|fetched| fetched.matches(&metadata))
            .map(|fetched| OnDisk::File(fetched.file)))
    }

    /// Removes each directory above the file at `path` in `chonk` that is now empty, up to but not
    /// including the chonk's directory.
    pub fn remove_empty_parents(&self, chonk: &ChonkName, path: &ChonkPath) {
        let top = self.chonk_dir(chonk);
        let file = self.file(chonk, path);
        let mut dir = file.parent();
        while let Some(current) = dir {
            if current == top || !current.starts_with(&top) || fs::remove_dir(current).is_err() {
                break;
            }
            dir = current.parent();
        }
    }
}

/// An operating-system lock on an open file, such as the worktree's from [`ChonkTree::lock`], held
/// until it is dropped.
///
/// Dropping it unlocks the file before closing it. Closing alone is not enough: the lock belongs
/// to the open file, which a process being started on another thread shares until it runs its
/// program, so a close at that moment would leave the lock held a little longer.
#[derive(Debug)]
pub struct FileLock {
    file: File,
}

impl FileLock {
    /// Takes the lock on `file`, without waiting for it.
    ///
    /// # Errors
    ///
    /// Fails with [`TryLockError::WouldBlock`] if the lock is held through another open file, and
    /// with the other variant if the file cannot be locked.
    pub(crate) fn take(file: File) -> std::result::Result<Self, TryLockError> {
        file.try_lock()?;
        Ok(Self { file })
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod test {
    use std::fs;
    use std::path::Path;

    use anyhow::Result;

    use super::{ChonkTree, Fetched, Modified, OnDisk};
    use crate::ErrorKind;
    use crate::model::{ChonkName, ChonkPath, ListedFile, Locations, Names, Sha256Hash};

    fn listed(bytes: &[u8]) -> ListedFile {
        ListedFile {
            hash: Sha256Hash::of_bytes(bytes),
            size: bytes.len() as u64,
        }
    }

    /// Nothing in the tree is at a fixed place: the caller's locations say where it is, on disk
    /// and in messages.
    #[test]
    fn paths_follow_the_locations() -> Result<()> {
        let chonk = ChonkName::new("photos")?;
        let path = ChonkPath::new("album/meta.json")?;
        let worktree = Path::new("/work");

        let tree = ChonkTree::new(worktree, &Locations::default());
        assert_eq!(tree.root(), Path::new("/work/.chonks"));
        assert_eq!(
            tree.file(&chonk, &path),
            Path::new("/work/.chonks/photos/album/meta.json")
        );
        assert_eq!(tree.shown(&chonk, &path), ".chonks/photos/album/meta.json");
        assert_eq!(
            tree.index_path(&chonk),
            Path::new("/work/.chonks/.chonkstore/photos.index")
        );
        assert_eq!(tree.index_shown(&chonk), ".chonks/.chonkstore/photos.index");

        let tree = ChonkTree::new(worktree, &Locations::new("locks", "data/tree")?);
        assert_eq!(tree.chonk_dir(&chonk), Path::new("/work/data/tree/photos"));
        assert_eq!(tree.chonk_shown(&chonk), "data/tree/photos");
        assert_eq!(
            tree.index_shown(&chonk),
            "data/tree/.chonkstore/photos.index"
        );

        // A program that goes by other names has its own record directory.
        let names = Names::default().with_state_dir(".ourtool")?;
        let tree = ChonkTree::new(worktree, &Locations::default().with_names(names));
        assert_eq!(
            tree.index_path(&chonk),
            Path::new("/work/.chonks/.ourtool/photos.index")
        );
        assert_eq!(tree.index_shown(&chonk), ".chonks/.ourtool/photos.index");
        Ok(())
    }

    #[test]
    fn the_lock_is_held_by_one_at_a_time() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tree = ChonkTree::new(dir.path(), &Locations::default());
        let held = tree.lock()?;
        let second = tree.lock().err();
        assert_eq!(
            second.as_ref().map(crate::Error::kind),
            Some(ErrorKind::Unavailable)
        );
        let message = second.map(|error| error.to_string()).unwrap_or_default();
        let holder = format!("process {}", std::process::id());
        assert!(message.contains(&holder), "{message}");
        drop(held);
        // The file is left behind, as a chonkstore that was killed leaves it, and is no obstacle.
        assert!(tree.state_dir().join("lock").exists());

        // A process being started holds a copy of every open file until it runs its program. The
        // copy here stands in for one, and the lock is let go of all the same.
        let held = tree.lock()?;
        let copy = held.file.try_clone()?;
        drop(held);
        assert!(tree.lock().is_ok());
        drop(copy);
        Ok(())
    }

    /// A file the local index vouches for is not read, and every other file is hashed.
    #[test]
    fn on_disk_trusts_a_matching_record_and_hashes_the_rest() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tree = ChonkTree::new(dir.path(), &Locations::default());
        let chonk = ChonkName::new("photos")?;
        let paths = [
            "a/changed",
            "a/recorded",
            "a/plain",
            "a/missing",
            "a",
            "a/plain/x",
        ]
        .map(ChonkPath::new)
        .into_iter()
        .collect::<crate::Result<Vec<_>>>()?;
        fs::create_dir_all(tree.chonk_dir(&chonk).join("a"))?;
        for (path, bytes) in [("changed", "new"), ("recorded", "same"), ("plain", "plain")] {
            fs::write(tree.chonk_dir(&chonk).join("a").join(path), bytes)?;
        }
        let record = |path: &ChonkPath, file: ListedFile| -> Result<Fetched> {
            let metadata = fs::metadata(tree.file(&chonk, path))?;
            Ok(Fetched {
                file,
                modified: Modified::of(&metadata)?,
            })
        };
        // The record of `changed` has another size, so the file is hashed. The record of
        // `recorded` matches, so its hash is believed, even though it is not the file's.
        let changed = record(&paths[0], listed(b"older"))?;
        let recorded = record(&paths[1], listed(b"lies"))?;
        let files = [
            (&paths[0], Some(&changed)),
            (&paths[1], Some(&recorded)),
            (&paths[2], None),
            (&paths[3], None),
            (&paths[4], None),
            (&paths[5], None),
        ];
        assert_eq!(
            tree.on_disk(&chonk, &files)?,
            [
                OnDisk::File(listed(b"new")),
                OnDisk::File(listed(b"lies")),
                OnDisk::File(listed(b"plain")),
                OnDisk::Missing,
                OnDisk::Other,
                OnDisk::Other,
            ]
        );
        Ok(())
    }

    #[test]
    fn empty_parents_are_removed_up_to_the_chonk() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tree = ChonkTree::new(dir.path(), &Locations::default());
        let chonk = ChonkName::new("photos")?;
        let top = tree.chonk_dir(&chonk);
        fs::create_dir_all(top.join("a/b/c"))?;
        fs::write(top.join("a/keep"), b"x")?;
        tree.remove_empty_parents(&chonk, &ChonkPath::new("a/b/c/gone.jpg")?);
        assert!(!top.join("a/b").exists());
        assert!(top.join("a/keep").exists());

        fs::remove_file(top.join("a/keep"))?;
        tree.remove_empty_parents(&chonk, &ChonkPath::new("a/keep")?);
        assert!(!top.join("a").exists());
        assert!(top.exists());
        Ok(())
    }
}
