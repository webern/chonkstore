//! The records of the chonks: what says which bytes each chonk means now.
//!
//! Each chonk has two records. Its description is written by a person, and says what the chonk is
//! and where it is cut into cut points. Its lock lines, one per cut point, each name the listing
//! of that cut point in the store. Both are small, and the lock lines change with every publish.
//!
//! The commands reach the records through the [`Records`] trait. [`GitRecords`] keeps them as
//! files in a directory of a git repository, which is what the `chonkstore` command does.

mod git;

use std::path::Path;

pub use git::GitRecords;

use crate::error::{Result, error};
use crate::model::{Change, ChonkName, Description, LockFile};

/// The name of the log of backups, a file in the lock directory of a repository.
pub(crate) const BACKUPS_LOG: &str = "backups.log";

/// An earlier state of the records, which [`Records::revision`] found from the name a person gave
/// it. Only records that keep history have revisions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    /// How the person named it, such as `HEAD~2` or `main`.
    pub name: String,
    /// What the records resolved that name to, which names the same state from then on: for git,
    /// the full hash of the commit.
    pub id: String,
}

/// What [`Records::export`] copied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exported {
    /// What was copied, as a message names it, such as `chonkstore/`.
    pub shown: String,
    /// A warning for the person, when the copy holds something that the state
    /// [`Records::state`] names does not: for git, changes that are not committed.
    pub warning: Option<String>,
}

/// Where the descriptions and the lock lines of the chonks are kept.
///
/// [`GitRecords`] keeps them as files in git. An implementation for a database keeps a
/// description per chonk and one lock line per cut point, and is given to the commands in a
/// [`Workspace`](crate::Workspace) in place of it.
///
/// The methods fall into five groups:
///
///   - Reading: [`chonks`](Self::chonks), [`lines`](Self::lines), [`described`](Self::described)
///     and [`description`](Self::description). The lock lines can also be read as they were at a
///     [`Revision`], by records that keep history.
///   - Writing lock lines: [`write`](Self::write), which changes a line only if it is still the
///     one the writer read. Descriptions are not written through this trait: a person writes
///     them, with whatever the implementation gives them for it, and no command does.
///   - Naming a record in a message: [`shown`](Self::shown), [`origin`](Self::origin),
///     [`lines_shown`](Self::lines_shown) and [`description_shown`](Self::description_shown).
///   - Telling the person what the place the records are in asks of them:
///     [`after_write`](Self::after_write) and [`size_warning`](Self::size_warning).
///   - Recording which state of the records a backup covers: [`state`](Self::state) and
///     [`export`](Self::export).
///
/// # Examples
///
/// The lock lines of a chonk are written one cut point at a time, and a change that expects a
/// line that is no longer there is refused.
///
/// ```
/// use chonkstore::{
///     Change, ChonkName, CutPoint, ErrorKind, GitRecords, Locations, LockLine, Records,
///     Sha256Hash,
/// };
///
/// let repo = tempfile::tempdir()?;
/// let records = GitRecords::new(repo.path(), &Locations::default());
/// let photos = ChonkName::new("photos")?;
/// assert_eq!(records.lines_shown(&photos), "chonkstore/photos.lock");
/// assert_eq!(records.lines(&photos, None)?, None);
///
/// let line = LockLine {
///     listing: Sha256Hash::of_bytes(b"a listing"),
///     bytes: 53,
///     files: 4,
///     changed: "2026-12-12".parse()?,
/// };
/// let add = Change {
///     cut_point: CutPoint::parse("album-a")?,
///     expected: None,
///     new: Some(line),
/// };
/// records.write(&photos, std::slice::from_ref(&add))?;
/// assert_eq!(records.chonks(None)?, [photos.clone()]);
///
/// // The same change again expects no line where there now is one.
/// let again = records.write(&photos, &[add]).err().map(|error| error.kind());
/// assert_eq!(again, Some(ErrorKind::Conflict));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub trait Records {
    /// The place the records are in, as a message names it: for git the lock directory, such as
    /// `chonkstore`.
    fn shown(&self) -> String;

    /// What the lock lines are read from, as a message names it: the records as they are now
    /// when `at` is `None`, which for git is `the working tree`, or the revision `at`, which for
    /// git is `commit HEAD~2`.
    fn origin(&self, at: Option<&Revision>) -> String;

    /// The lock lines of `chonk`, as a message names them: for git the lock file, such as
    /// `chonkstore/photos.lock`. The chonk need not have any.
    fn lines_shown(&self, chonk: &ChonkName) -> String;

    /// The description of `chonk`, as a message names it: for git the file a person writes, such
    /// as `chonkstore/photos.toml`. The chonk need not have one.
    fn description_shown(&self, chonk: &ChonkName) -> String;

    /// The revision that `name` names, for reading the lock lines as they were at it.
    ///
    /// Records that do not keep history leave this as it is, and every such read is refused.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unsupported`](crate::ErrorKind::Unsupported) if the records do not
    /// keep history, and with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if they do and
    /// `name` does not name a revision.
    fn revision(&self, name: &str) -> Result<Revision> {
        Err(error!(
            Unsupported,
            "{} does not keep the lock lines as they were earlier, so they cannot be read at \
             {name:?}",
            self.shown()
        ))
    }

    /// Every chonk that has lock lines, now or at the revision `at`, sorted by name.
    ///
    /// `at` is a revision that [`Records::revision`] of these records gave.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the records cannot
    /// be read.
    fn chonks(&self, at: Option<&Revision>) -> Result<Vec<ChonkName>>;

    /// The lock line of every cut point of `chonk`, now or at the revision `at`, or `None` when
    /// lock lines are not recorded for the chonk.
    ///
    /// Whether a chonk whose last line was removed still has lock lines, though none, is up to
    /// the implementation. For git it has: its lock file is there, and is empty.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the records cannot
    /// be read, and with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if what was
    /// read is not lock lines.
    fn lines(&self, chonk: &ChonkName, at: Option<&Revision>) -> Result<Option<LockFile>>;

    /// Every chonk that has a description now, in any order.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the records cannot
    /// be read.
    fn described(&self) -> Result<Vec<ChonkName>>;

    /// The description of `chonk` as it is now, or `None` when it does not have one.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the records cannot
    /// be read, and with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if what was
    /// read is not a description.
    fn description(&self, chonk: &ChonkName) -> Result<Option<Description>>;

    /// Makes `changes` to the lock lines of `chonk`: all of them, or none.
    ///
    /// Each change says which line its writer read at the cut point. When any of those lines is
    /// no longer what is recorded, someone else has changed it since, and nothing is written. How
    /// sure that check is depends on the implementation. A database makes it part of the write.
    /// [`GitRecords`] reads the lock file of the working tree again just before it replaces it,
    /// and leaves two people who publish from two clones to the merge in git.
    ///
    /// Cut points that `changes` does not name are left as they are, so two writers who change
    /// different cut points of one chonk do not refuse each other.
    ///
    /// [`LockFile::apply`] makes the changes to lock lines held in memory, with the same check.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Conflict`](crate::ErrorKind::Conflict) if a line is not the one its
    /// change expects, and with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the
    /// records cannot be read or written.
    fn write(&self, chonk: &ChonkName, changes: &[Change]) -> Result<()>;

    /// What the person has to do now that the lock lines of `chonks` have been written, as the
    /// words a publish prints after `published; `, or `None` when there is nothing to say.
    ///
    /// For git it names the files to commit, as `commit the lock files with the change that needs
    /// them:` and a `git add` line.
    fn after_write(&self, chonks: &[ChonkName]) -> Option<String>;

    /// A warning for the person when the lock lines would be more than the place they are kept
    /// in should hold, once each chonk of `after` has the lock lines beside it there.
    ///
    /// Records with no such limit leave this as it is. Git has one, because every clone carries
    /// every lock file.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the records cannot
    /// be read.
    fn size_warning(&self, after: &[(&ChonkName, &LockFile)]) -> Result<Option<String>> {
        let _ = after;
        Ok(None)
    }

    /// What names the state the records are in now, which a backup is named for and its line in
    /// the log of backups records: for git, the full hash of the commit the repository is at.
    ///
    /// A backup asks for it before it copies anything.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if the records are not in a
    /// state that has a name, as a git repository without a commit is not, and with
    /// [`ErrorKind::Unsupported`](crate::ErrorKind::Unsupported) if they never are.
    fn state(&self) -> Result<String>;

    /// Copies every record, as it is now, into the directory `into` as files, so that a backup
    /// can be read without these records. The directory is there and is empty, and the caller
    /// flushes what is written to it.
    ///
    /// The files of a chonk should be the ones [`GitRecords`] keeps, so that a copy reads the
    /// same wherever it came from: `<chonk>.lock` with the bytes [`LockFile::to_bytes`] gives,
    /// and `<chonk>.toml` with its description.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the records cannot
    /// be read or the files cannot be written.
    fn export(&self, into: &Path) -> Result<Exported>;
}

/// The lock lines of `chonk` in `records`, now or at the revision `at`, for a caller that was
/// asked for that chonk by name.
///
/// # Errors
///
/// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if the chonk does not have
/// lock lines, and otherwise as [`Records::lines`] does.
pub(crate) fn lines_of(
    records: &dyn Records,
    chonk: &ChonkName,
    at: Option<&Revision>,
) -> Result<LockFile> {
    records.lines(chonk, at)?.ok_or_else(|| {
        error!(
            NotFound,
            "there is no chonk named {chonk}: {} has no {}",
            records.origin(at),
            records.lines_shown(chonk)
        )
    })
}

/// The lock lines of `chonk` in `records`, as a message names them when they are read at the
/// revision `at`: `chonkstore/photos.lock`, or `chonkstore/photos.lock at commit HEAD~2`.
pub(crate) fn lines_shown_at(
    records: &dyn Records,
    chonk: &ChonkName,
    at: Option<&Revision>,
) -> String {
    let lines = records.lines_shown(chonk);
    match at {
        None => lines,
        Some(at) => format!("{lines} at {}", records.origin(Some(at))),
    }
}
