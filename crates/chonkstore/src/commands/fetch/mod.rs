//! Fetching: downloading parts of the store into the chonk tree.
//!
//! A fetch goes in three steps. [`Asked`] reads the lock lines and the local index, and says which
//! listings are needed. With the listings read, it becomes a [`Plan`], which says what to do with
//! every file the fetch touches. The plan is then carried out.

mod carry;
mod plan;
#[cfg(test)]
mod test;

use std::fmt;

use self::carry::Plan;
use self::plan::{Asked, Source};
use super::{Progress, by_chonk, count};
use crate::cache::Wanted;
use crate::error::{Result, error};
use crate::survey::Workspace;

/// What a [`fetch`] did. Its `Display` names each file that was left alone, one a line, and is
/// empty when there is none: the [`Progress`] of the fetch has said the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "a fetch that could not get every file says so only in its report; see `result`"]
pub struct FetchReport {
    /// How many files the fetch set out to download.
    pub files: u64,
    /// The size of those files in bytes.
    pub bytes: u64,
    /// How many of them it downloaded and put in place.
    pub fetched: u64,
    /// How many of the files asked for were in the chonk tree already, with the right bytes.
    pub already_here: u64,
    /// The files that were not touched because replacing them would lose something.
    pub left_alone: Vec<LeftAlone>,
    /// The files that could not be fetched, each as its path and what went wrong. Running the
    /// same fetch again tries them again.
    pub failures: Vec<String>,
}

/// A file a fetch did not touch, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftAlone {
    /// The file, relative to the top of the worktree, as `.chonks/photos/album/meta.json`.
    pub path: String,
    /// Why it was left alone, such as that it has local edits.
    pub why: String,
}

impl FetchReport {
    /// Nothing, or the error that names every file that could not be fetched.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the report has
    /// failures.
    pub fn result(&self) -> Result<()> {
        if self.failures.is_empty() {
            return Ok(());
        }
        Err(error!(
            Unavailable,
            "{} could not be fetched; run the same fetch again to retry them:\n  {}",
            count(self.failures.len() as u64, "file"),
            self.failures.join("\n  ")
        ))
    }
}

impl fmt::Display for FetchReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for left in &self.left_alone {
            writeln!(f, "left alone: {}: {}", left.path, left.why)?;
        }
        Ok(())
    }
}

/// Fetches each of `paths`, a chonk or a cut point, directory or file in one, into the chonk tree
/// of `workspace`. It holds the lock of the worktree while it runs.
///
/// A file already there with the bytes the listing names is left as it is, so a fetch that was
/// interrupted can be run again. A file with local edits is never overwritten: it is left alone
/// and named in the report.
///
/// A fetch from the working tree also brings a cut point whose lock line has moved up to date:
/// every previously fetched file with no local edits is updated, or removed when the new listing
/// does not have it, whether or not `paths` named it.
///
/// With `rev`, only the requested files are fetched, from the listings the lock lines named at
/// that revision, which for records in git is a commit. The base of each cut point still comes
/// from the lock lines as they are now, so
/// fetched bytes that differ from the current version count as local edits: a later fetch leaves
/// them alone, and a publish would publish them.
///
/// `progress` is told how much there is to download before it starts, and how far it has got
/// after each batch when there is more than one.
///
/// # Errors
///
/// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if a path does not name
/// a chonk, or if `rev` is given and a cut point has moved since it was fetched. Fails with
/// [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if there is no such revision, no such
/// chonk, or nothing at a path. Fails with
/// [`ErrorKind::Unsupported`](crate::ErrorKind::Unsupported) if `rev` is given and the records of
/// the workspace do not keep history. Fails as the [`Store`](crate::Store) does when a whole batch failed, and
/// with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if another chonkstore holds the
/// lock of the worktree or the local index cannot be read or written.
///
/// A file that could not be downloaded is not an error here: it is in the report, and
/// [`FetchReport::result`] makes it one.
pub fn fetch<S: AsRef<str>>(
    workspace: &Workspace<'_>,
    paths: &[S],
    rev: Option<&str>,
    progress: &mut dyn FnMut(&Progress),
) -> Result<FetchReport> {
    let (records, locations) = (workspace.records, workspace.locations);
    let source = Source {
        records,
        at: rev.map(|rev| records.revision(rev)).transpose()?,
    };
    let tree = workspace.tree();
    let _lock = tree.lock()?;

    let mut asked = Vec::new();
    for (chonk, queries) in by_chonk(paths, locations)? {
        asked.push(Asked::new(workspace, &source, chonk, &queries)?);
    }
    let wanted: Vec<Wanted> = asked.iter().flat_map(Asked::listings_wanted).collect();
    let listings = workspace
        .cache
        .listings(workspace.store, &wanted, locations.names())?;
    let mut plans = asked
        .into_iter()
        .map(|asked| asked.plan(&listings))
        .collect::<Result<Vec<_>>>()?;

    let files: u64 = plans.iter().map(Plan::files).sum();
    let mut report = FetchReport {
        files,
        bytes: plans.iter().map(Plan::bytes).sum(),
        fetched: 0,
        already_here: plans.iter().map(Plan::already_here).sum(),
        left_alone: Vec::new(),
        failures: Vec::new(),
    };
    progress(&Progress::Fetching {
        files,
        bytes: report.bytes,
        already_here: report.already_here,
    });
    for plan in &mut plans {
        plan.carry_out(workspace.store, &mut report, progress)?;
    }
    report.left_alone = plans.iter().flat_map(Plan::left_alone).collect();
    Ok(report)
}
