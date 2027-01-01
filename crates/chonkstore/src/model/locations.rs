//! Where a repository keeps the two things chonkstore reads and writes in it: the lock directory,
//! which is in git, and the chonk tree, which is not.

use super::names::Names;
use super::path::{ChonkName, ChonkPath};
use crate::error::{InContext, Result, error};

/// The lock directory, when the caller does not name another.
pub const DEFAULT_LOCK_DIR: &str = "chonkstore";

/// The directory of the chonk tree, when the caller does not name another.
pub const DEFAULT_TREE_DIR: &str = ".chonks";

/// Where a repository keeps its lock directory and its chonk tree, each as a path relative to the
/// top of the repository.
///
/// The lock directory is in git. It holds the settings file, which names the store, and the log
/// of backups. When the records of the chonks are kept in git, which is what
/// [`GitRecords`](crate::GitRecords) does, it also holds two files per chonk: the description,
/// `<chonk>.toml`, and the lock file, `<chonk>.lock`. The chonk tree is ignored by git. It holds
/// the fetched files of each chonk under `<chonk>/`, and what chonkstore records about them.
///
/// Both paths are separated by `/`, and neither is inside the other. Messages show a file by
/// these paths, so they read the same on every machine.
///
/// The locations also carry the [`Names`] the program goes by, since everything that is given the
/// locations writes messages or files that use them. They are the names of the `chonkstore`
/// command unless [`Locations::with_names`] gives others.
///
/// # Examples
///
/// ```
/// use chonkstore::{ChonkName, Locations};
///
/// let locations = Locations::new("data/locks", "data/tree")?;
/// let chonk = ChonkName::new("photos")?;
/// assert_eq!(locations.lock_path(&chonk), "data/locks/photos.lock");
/// assert_eq!(Locations::default().tree_dir(), ".chonks");
/// # Ok::<(), chonkstore::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locations {
    lock_dir: String,
    tree_dir: String,
    names: Names,
}

impl Locations {
    /// The locations `lock_dir` and `tree_dir`, each relative to the top of the repository, with
    /// the names of the `chonkstore` command.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if either is not a
    /// path that [`ChonkPath::new`] accepts and that is already in Unicode NFC, or if one is the
    /// other or inside it.
    pub fn new(lock_dir: &str, tree_dir: &str) -> Result<Self> {
        let lock = relative_dir(lock_dir).in_context(|| "the lock directory")?;
        let tree = relative_dir(tree_dir).in_context(|| "the chonk tree")?;
        if lock.is_within(&tree) || tree.is_within(&lock) {
            return Err(error!(
                InvalidInput,
                "the lock directory {lock_dir:?} and the chonk tree {tree_dir:?} overlap; neither \
                 may be inside the other"
            ));
        }
        Ok(Self {
            lock_dir: lock_dir.to_owned(),
            tree_dir: tree_dir.to_owned(),
            names: Names::default(),
        })
    }

    /// The same locations for a program that goes by `names`: its messages name its command and
    /// its environment variable, and its chonk tree has its record directory and its temp files.
    #[must_use]
    pub fn with_names(mut self, names: Names) -> Self {
        self.names = names;
        self
    }

    /// The names the program goes by.
    #[must_use]
    pub fn names(&self) -> &Names {
        &self.names
    }

    /// The lock directory.
    #[must_use]
    pub fn lock_dir(&self) -> &str {
        &self.lock_dir
    }

    /// The directory of the chonk tree.
    #[must_use]
    pub fn tree_dir(&self) -> &str {
        &self.tree_dir
    }

    /// The lock file that `chonk` has when the records are kept in git, as
    /// `chonkstore/photos.lock`.
    #[must_use]
    pub fn lock_path(&self, chonk: &ChonkName) -> String {
        format!("{}/{chonk}.lock", self.lock_dir)
    }

    /// The description file that `chonk` has when the records are kept in git, as
    /// `chonkstore/photos.toml`.
    #[must_use]
    pub fn description_path(&self, chonk: &ChonkName) -> String {
        format!("{}/{chonk}.toml", self.lock_dir)
    }
}

/// [`DEFAULT_LOCK_DIR`] and [`DEFAULT_TREE_DIR`], with the names of the `chonkstore` command.
impl Default for Locations {
    fn default() -> Self {
        Self {
            lock_dir: DEFAULT_LOCK_DIR.to_owned(),
            tree_dir: DEFAULT_TREE_DIR.to_owned(),
            names: Names::default(),
        }
    }
}

fn relative_dir(text: &str) -> Result<ChonkPath> {
    let path = ChonkPath::new(text)?;
    if path.as_str() != text {
        return Err(error!(InvalidInput, "{text:?} is not in Unicode NFC"));
    }
    Ok(path)
}

#[cfg(test)]
mod test {
    use anyhow::Result;

    use super::{DEFAULT_LOCK_DIR, DEFAULT_TREE_DIR, Locations};
    use crate::model::path::ChonkName;

    #[test]
    fn the_defaults_are_valid_locations() -> Result<()> {
        assert_eq!(
            Locations::new(DEFAULT_LOCK_DIR, DEFAULT_TREE_DIR)?,
            Locations::default()
        );
        Ok(())
    }

    #[test]
    fn a_chonk_has_its_two_files_in_the_lock_directory() -> Result<()> {
        let locations = Locations::new("tools/locks", ".data")?;
        let chonk = ChonkName::new("photos")?;
        assert_eq!(locations.lock_path(&chonk), "tools/locks/photos.lock");
        assert_eq!(
            locations.description_path(&chonk),
            "tools/locks/photos.toml"
        );
        Ok(())
    }

    #[test]
    fn directories_outside_the_repository_or_inside_each_other_are_refused() {
        for (lock_dir, tree_dir) in [
            ("", ".chonks"),
            ("locks", ""),
            ("/locks", ".chonks"),
            ("../locks", ".chonks"),
            ("locks/", ".chonks"),
            ("locks", "./tree"),
            ("same", "same"),
            ("data", "data/tree"),
            ("data/locks", "data"),
            ("Cre\u{300}me", ".chonks"),
        ] {
            assert!(
                Locations::new(lock_dir, tree_dir).is_err(),
                "{lock_dir:?} and {tree_dir:?} were accepted"
            );
        }
    }
}
