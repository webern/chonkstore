//! Finding the files of a chonk on disk.

use std::collections::BTreeSet;
use std::fs::{self, DirEntry, Metadata};
use std::io;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::error::{Result, error};
use crate::model::{ChonkPath, Names};

/// A file found on disk by [`walk`].
#[derive(Debug)]
pub struct Found {
    /// Its path in the chonk, in NFC.
    pub path: ChonkPath,
    /// Its path on disk, which may be spelled differently.
    pub disk: PathBuf,
    /// What the file system said of it when it was found.
    pub metadata: Metadata,
}

/// What [`walk`] found below a directory.
#[derive(Debug, Default)]
pub struct Walked {
    /// Every file that the ignore list does not name.
    pub files: Vec<Found>,
    /// Temp files that a fetch or a publish was writing, whose names end in the temp suffix of
    /// the program. One that nothing is still writing is left over from an interrupted run, and
    /// can be removed.
    pub temps: Vec<PathBuf>,
}

/// Every file below `dir` that `ignore` does not name, and every temp file, apart from each other.
///
/// `ignore` holds file names in Unicode NFC, as a description's `ignore` list does. Empty
/// directories are not stored, and so are not reported. A temp file is one whose name ends in the
/// temp suffix of `names`, the names the program goes by: a download in progress is not one of
/// the files of the chonk.
///
/// # Errors
///
/// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if it finds a symbolic
/// link, wherever it points, because a chonk holds files and nothing else. Anything else
/// that is neither a file nor a directory is refused in the same way, and so is a file whose path
/// [`ChonkPath::from_relative`] refuses.
///
/// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if a directory or a file's
/// metadata cannot be read.
///
/// The paths in the messages are relative to `dir`; the caller says what `dir` is.
pub fn walk(dir: &Path, ignore: &BTreeSet<String>, names: &Names) -> Result<Walked> {
    let mut walker = Walker {
        dir,
        ignore,
        names,
        pending: vec![PathBuf::new()],
        walked: Walked::default(),
    };
    while let Some(relative) = walker.pending.pop() {
        walker.read_dir(&relative)?;
    }
    Ok(walker.walked)
}

/// A walk in progress.
struct Walker<'a> {
    /// The directory being walked.
    dir: &'a Path,
    /// The file names to pass over.
    ignore: &'a BTreeSet<String>,
    /// The names the program goes by, which say how the name of a temp file ends.
    names: &'a Names,
    /// The directories found and not yet read, relative to `dir`.
    pending: Vec<PathBuf>,
    /// What has been found so far.
    walked: Walked,
}

impl Walker<'_> {
    /// Reads the directory at `relative`, a path relative to the directory being walked.
    fn read_dir(&mut self, relative: &Path) -> Result<()> {
        let failed = |error: io::Error| {
            error!(
                Unavailable,
                source = error,
                "reading the directory {}",
                shown(relative)
            )
        };
        for entry in fs::read_dir(self.dir.join(relative)).map_err(failed)? {
            self.take(&entry.map_err(failed)?, relative)?;
        }
        Ok(())
    }

    /// Sorts one entry of the directory at `relative`: a directory is read later, a file is
    /// kept, and anything else is refused.
    fn take(&mut self, entry: &DirEntry, relative: &Path) -> Result<()> {
        let child = relative.join(entry.file_name());
        // The metadata of the entry itself, not of what a link points at.
        let metadata = entry
            .metadata()
            .map_err(|e| error!(Unavailable, source = e, "reading {}", child.display()))?;
        let kind = metadata.file_type();
        if kind.is_symlink() {
            return Err(error!(
                InvalidInput,
                "{} is a symbolic link, which cannot be stored",
                child.display()
            ));
        }
        if kind.is_dir() {
            self.pending.push(child);
            return Ok(());
        }
        if !kind.is_file() {
            return Err(error!(
                InvalidInput,
                "{} is neither a file nor a directory",
                child.display()
            ));
        }
        self.take_file(entry, &child, metadata)
    }

    /// Keeps the file `entry`, whose path relative to the directory being walked is `child`,
    /// unless it is ignored.
    fn take_file(&mut self, entry: &DirEntry, child: &Path, metadata: Metadata) -> Result<()> {
        // The ignore list is checked against the bare name before the path rules, so that a name
        // the rules refuse, such as Finder's `Icon\r`, can be ignored.
        let name: Option<String> = entry.file_name().to_str().map(|name| name.nfc().collect());
        if name.as_ref().is_some_and(|name| self.names.is_temp(name)) {
            self.walked.temps.push(entry.path());
        } else if !name.is_some_and(|name| self.ignore.contains(&name)) {
            self.walked.files.push(Found {
                path: ChonkPath::from_relative(child)?,
                disk: entry.path(),
                metadata,
            });
        }
        Ok(())
    }
}

fn shown(relative: &Path) -> String {
    if relative.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        relative.display().to_string()
    }
}

/// Walks the directory `dir` and hashes every file in it that `ignore` does not name.
///
/// The paths in errors are relative to `dir`. Publishing walks and hashes as this does, but
/// trusts the local index for the files it recorded.
#[cfg(test)]
pub(crate) fn scan(dir: &Path, ignore: &BTreeSet<String>) -> Result<crate::model::FileSet> {
    let found = walk(dir, ignore, &Names::default())?.files;
    let disk_paths: Vec<PathBuf> = found.iter().map(|found| found.disk.clone()).collect();
    let entries = crate::model::hash_files::<()>(&disk_paths);
    let files = found
        .into_iter()
        .zip(entries)
        .map(|(Found { path, .. }, entry)| {
            let entry = entry.map_err(|e| error!(Unavailable, source = e, "hashing {path}"))?;
            Ok((path, entry))
        })
        .collect::<Result<Vec<_>>>()?;
    crate::model::FileSet::new(files)
}

#[cfg(test)]
mod test {
    use std::collections::BTreeSet;
    use std::fs;

    use anyhow::Result;

    use super::{scan, walk};
    use crate::model::{ChonkPath, FileEntry, FileSet, Names};

    fn entry(bytes: &[u8]) -> FileEntry {
        FileEntry::of_bytes(bytes)
    }

    #[test]
    fn scanning_finds_the_files_and_passes_over_ignored_names() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir_all(dir.path().join("work/pages"))?;
        fs::create_dir_all(dir.path().join("empty/inside"))?;
        fs::write(dir.path().join("work/meta.json"), b"{}")?;
        fs::write(dir.path().join("work/pages/p 1.jpg"), b"page")?;
        fs::write(dir.path().join("work/pages/.DS_Store"), b"junk")?;
        fs::write(dir.path().join("top.txt"), b"")?;
        let ignore = BTreeSet::from([".DS_Store".to_owned()]);
        let files = scan(dir.path(), &ignore)?;
        let expected = FileSet::new([
            (ChonkPath::new("work/meta.json")?, entry(b"{}")),
            (ChonkPath::new("work/pages/p 1.jpg")?, entry(b"page")),
            (ChonkPath::new("top.txt")?, entry(b"")),
        ])?;
        assert_eq!(files, expected);
        Ok(())
    }

    /// Finder's `Icon\r` breaks the path rules, so it can be in a chonk tree only if it is
    /// ignored, and then it is passed over before the rules are applied.
    #[test]
    fn scanning_ignores_names_the_path_rules_refuse() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("work"))?;
        fs::write(dir.path().join("work/Icon\r"), b"")?;
        fs::write(dir.path().join("work/meta.json"), b"{}")?;
        assert!(scan(dir.path(), &BTreeSet::new()).is_err());
        let ignore = BTreeSet::from(["Icon\r".to_owned()]);
        let files = scan(dir.path(), &ignore)?;
        assert_eq!(
            files,
            FileSet::new([(ChonkPath::new("work/meta.json")?, entry(b"{}"))])?
        );
        Ok(())
    }

    /// A download in progress into the chonk tree is not part of it.
    #[test]
    fn walking_reports_temp_files_apart_from_the_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("a.jpg"), b"a")?;
        let temp = dir.path().join(".a.jpg.123-0.chonkstore-part");
        fs::write(&temp, b"partial")?;
        let walked = walk(dir.path(), &BTreeSet::new(), &Names::default())?;
        let paths: Vec<&str> = walked.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a.jpg"]);
        assert_eq!(walked.temps, std::slice::from_ref(&temp));

        // A program with another temp suffix takes that file for one of the chonk.
        let names = Names::default().with_temp_suffix(".ourtool-part")?;
        let ours = dir.path().join(".a.jpg.123-0.ourtool-part");
        fs::write(&ours, b"partial")?;
        let walked = walk(dir.path(), &BTreeSet::new(), &names)?;
        assert_eq!(walked.files.len(), 2);
        assert_eq!(walked.temps, [ours]);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn walking_refuses_symbolic_links() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("real"), b"x")?;
        std::os::unix::fs::symlink("real", dir.path().join("link"))?;
        let error = walk(dir.path(), &BTreeSet::new(), &Names::default()).err();
        let message = error.map(|error| error.to_string()).unwrap_or_default();
        assert!(message.contains("link is a symbolic link"), "{message}");

        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("real"))?;
        std::os::unix::fs::symlink("real", dir.path().join("linked dir"))?;
        assert!(walk(dir.path(), &BTreeSet::new(), &Names::default()).is_err());
        Ok(())
    }
}
