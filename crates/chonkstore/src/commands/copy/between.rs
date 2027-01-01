//! Copying between two stores that a person names, each by a directory or the address of a bucket.

use std::path::{Path, PathBuf};
use std::{env, fs, process};

use super::{CopyReport, copy_into_directory, copy_store};
use crate::commands::Progress;
use crate::error::{Result, error};
use crate::model::Names;
use crate::store::{Openers, Store, StoreAddress};

/// The two stores of a [`copy_between`], as a person names them, and where a copy into a bucket
/// is staged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyRoute<'a> {
    /// The store to copy from: a directory laid out as a store is, such as a backup, or the
    /// address of a bucket, such as `gs://example-bucket`.
    pub from: &'a Path,
    /// The store to copy into, named as `from` is. A directory is created if it is missing.
    pub to: &'a Path,
    /// The directory in which a copy into a bucket makes its staging directory. Without it that
    /// is the system temp directory. A copy into a directory does not stage, and does not use it.
    pub staging: Option<&'a Path>,
}

/// Copies into the store that `route.to` names everything that the store `route.from` names has
/// and it lacks. It is the whole of the `copy` command but the printing, for a program that has a
/// command like it.
///
/// Each of the two is read with [`StoreAddress::parse`], so text with `://` in it is the address
/// of a bucket and any other text is the path of a directory. A bucket is opened with `openers`,
/// so a program reaches the storage services that its own openers reach.
///
/// The way into the destination follows from what it is:
///
/// - Into a directory, it is [`copy_into_directory`]: each thing is downloaded straight into the
///   directory, and nothing is staged.
/// - Into a bucket, it is [`copy_store`] through a staging directory that is made for this copy
///   and removed when the copy ends, whether or not it worked.
///
/// The staging directory is made in `route.staging`, or in the system temp directory without it.
/// Its name starts with the command of `names` and ends with the id of this process, as
/// `chonkstore-copy.4242`, so that two copies do not share one.
///
/// `progress` is told what [`copy_store`] tells it.
///
/// # Errors
///
/// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if either name is a
/// mistyped address, if `route.from` names a directory that is not there, or if no opener of
/// `openers` takes the scheme of an address. Otherwise it fails as [`copy_into_directory`] or
/// [`copy_store`] does.
///
/// A thing that could not be copied is not an error here: it is in the report, and
/// [`CopyReport::result`] makes it one.
///
/// # Examples
///
/// ```
/// use chonkstore::{CopyRoute, Names, Openers, copy_between};
///
/// let dir = tempfile::tempdir()?;
/// std::fs::create_dir(dir.path().join("backup"))?;
/// let route = CopyRoute {
///     from: &dir.path().join("backup"),
///     to: &dir.path().join("restored"),
///     staging: None,
/// };
///
/// let report = copy_between(&Openers::default(), &Names::default(), &route, &mut |progress| {
///     println!("{progress}");
/// })?;
/// print!("{report}");
/// report.result()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn copy_between(
    openers: &Openers,
    names: &Names,
    route: &CopyRoute<'_>,
    progress: &mut dyn FnMut(&Progress),
) -> Result<CopyReport> {
    let source = open_source(openers, route.from)?;
    match StoreAddress::parse(route.to)? {
        StoreAddress::Directory(directory) => {
            copy_into_directory(source.as_ref(), &directory, progress)
        }
        bucket @ StoreAddress::Bucket(_) => {
            let destination = openers.open_address(bucket)?;
            let staging = staging_dir(route.staging, names);
            let copied = copy_store(source.as_ref(), destination.as_ref(), &staging, progress);
            // The copy removes what it stages, so only the directory is left.
            let _ = fs::remove_dir_all(&staging);
            copied
        }
    }
}

/// Opens the store to copy from, which `from` names. A directory has to be there already: a copy
/// from a mistyped path would otherwise be a copy of nothing that succeeds.
fn open_source(openers: &Openers, from: &Path) -> Result<Box<dyn Store>> {
    match StoreAddress::parse(from)? {
        StoreAddress::Directory(directory) if !directory.is_dir() => Err(error!(
            InvalidInput,
            "{} is not a directory. The store to copy from is a directory laid out as the store \
             is, such as a backup, or the address of a bucket, such as gs://<bucket>",
            directory.display()
        )),
        address => openers.open_address(address),
    }
}

/// The staging directory of one copy into a bucket: a directory in `parent`, or in the system
/// temp directory without it, named for the command of `names` and the id of this process.
///
/// The command can be several words, or have in it a character that a file name cannot, so each
/// character of it that is not a letter, a digit, `.`, `_` or `-` is written as `-`.
pub(super) fn staging_dir(parent: Option<&Path>, names: &Names) -> PathBuf {
    let plain = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-');
    let command: String = names
        .command()
        .chars()
        .map(|c| if plain(c) { c } else { '-' })
        .collect();
    parent
        .map_or_else(env::temp_dir, Path::to_path_buf)
        .join(format!("{command}-copy.{}", process::id()))
}
