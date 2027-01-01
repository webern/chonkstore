//! The files of a chonk, checked against the rules a chonk tree has to keep.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::iter;

use super::hash::FileEntry;
use super::path::ChonkPath;
use crate::error::{Result, error};
#[cfg(doc)]
use crate::model::listing::ListedFile;

/// Every file of a chonk, by path in the chonk, with its hash and size: a [`FileEntry`] when the
/// files were hashed from disk, or a [`ListedFile`] when some of them are known from a listing.
///
/// No two paths are the same once normalized to NFC, none differ only in case, and no path is both
/// a file and a directory. A Mac could not hold such a set in one directory, so a set that
/// broke these rules could be published but never fetched intact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSet<E = FileEntry> {
    files: BTreeMap<ChonkPath, E>,
}

impl<E> FileSet<E> {
    /// Checks `files` against the rules and keeps them.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if a path is given
    /// twice, if two paths differ only in case, or if a path is both a file and a directory above
    /// another file.
    pub fn new(files: impl IntoIterator<Item = (ChonkPath, E)>) -> Result<Self> {
        let mut set = BTreeMap::new();
        for (path, entry) in files {
            match set.entry(path) {
                Entry::Occupied(occupied) => {
                    return Err(error!(
                        InvalidInput,
                        "{} is on disk twice, once composed (NFC) and once decomposed (NFD); the \
                         chonkstore stores both as one name. Rename one.",
                        occupied.key()
                    ));
                }
                Entry::Vacant(vacant) => {
                    vacant.insert(entry);
                }
            }
        }
        check_case_and_kind(set.keys())?;
        Ok(Self { files: set })
    }

    /// The files, by path in the chonk.
    #[must_use]
    pub fn files(&self) -> &BTreeMap<ChonkPath, E> {
        &self.files
    }
}

/// Refuses two paths that a file system ignoring case would take for one, and a path that is both
/// a file and a directory above another file.
fn check_case_and_kind<'a>(files: impl Iterator<Item = &'a ChonkPath>) -> Result<()> {
    // By case key: the path as first seen, and whether it is a directory.
    let mut seen: HashMap<String, (ChonkPath, bool)> = HashMap::new();
    // Each file, then each directory above it.
    let named = files.flat_map(|file| {
        iter::once((file.clone(), false)).chain(file.ancestors().map(|dir| (dir, true)))
    });
    for (path, is_dir) in named {
        match seen.get(&path.case_key()) {
            None => {
                seen.insert(path.case_key(), (path, is_dir));
            }
            Some((other, _)) if *other != path => {
                return Err(error!(
                    InvalidInput,
                    "{other} and {path} differ only in case, and a Mac cannot hold both"
                ));
            }
            Some((_, other_is_dir)) if *other_is_dir != is_dir => {
                return Err(error!(
                    InvalidInput,
                    "{path} is both a file and a directory"
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use anyhow::Result;

    use super::FileSet;
    use crate::model::hash::FileEntry;
    use crate::model::path::ChonkPath;

    fn set(paths: &[&str]) -> Result<FileSet> {
        let files = paths
            .iter()
            .map(|path| Ok((ChonkPath::new(path)?, FileEntry::of_bytes(path.as_bytes()))))
            .collect::<Result<Vec<_>>>()?;
        Ok(FileSet::new(files)?)
    }

    #[test]
    fn accepts_a_tidy_tree() -> Result<()> {
        let files = set(&["a/b", "a/c", "b", "A b/c", "f\u{fc}r", "fur"])?;
        assert_eq!(files.files().len(), 6);
        Ok(())
    }

    #[test]
    fn refuses_names_that_are_one_once_normalized() {
        assert!(set(&["fu\u{308}r", "f\u{fc}r"]).is_err());
        assert!(set(&["a/fu\u{308}r/x", "a/f\u{fc}r/x"]).is_err());
    }

    #[test]
    fn refuses_names_that_differ_only_in_case() {
        assert!(set(&["readme", "README"]).is_err());
        assert!(set(&["Work/a", "work/b"]).is_err());
        assert!(set(&["a/Work/x", "a/work/y"]).is_err());
        assert!(set(&["f\u{fc}r", "F\u{dc}R"]).is_err());
    }

    #[test]
    fn refuses_a_path_that_is_a_file_and_a_directory() {
        assert!(set(&["a", "a/b"]).is_err());
        assert!(set(&["a/b/c", "a/b"]).is_err());
        assert!(set(&["a/b/c", "A/b"]).is_err());
    }
}
