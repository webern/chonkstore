//! What differs between the chonk tree and the lock files, and what a publish would upload.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io;

use super::{count, human_bytes};
use crate::error::{Result, error};
use crate::model::{ChonkName, ChonkPath, CutPoint, Key, Kind, Locations, LockFile};
use crate::store::Store;
use crate::survey::{Survey, Workspace, queries};

/// A cut point with more files than this has a listing large enough to be slow to rewrite, which
/// happens whenever any one of its files changes.
const WARN_FILES: u64 = 10_000;

/// How many new or gone cut points the text of a status names, before it only counts them.
const MAX_NAMED: usize = 20;

/// Lock files larger than this in total are no longer small in git.
const WARN_LOCK_BYTES: u64 = 2_000_000;

/// What [`status`] found: what publishing each chonk would do. Its `Display` names each file
/// added, changed and deleted, and says how much a publish would upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusReport {
    /// Each chonk that was looked at, sorted by name.
    pub chonks: Vec<ChonkStatus>,
    /// Warnings about a chonkstore that is growing past what it is comfortable with: a cut point
    /// with too many files, or lock files too large for git, as they would be after a publish.
    pub warnings: Vec<String>,
}

/// What publishing one chonk, or the part of it that was asked for, would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChonkStatus {
    /// The chonk.
    pub chonk: ChonkName,
    /// Whether the chonk has a description and no lock file yet.
    pub is_new: bool,
    /// The files a publish would add, by path in the chonk.
    pub added: Vec<ChonkPath>,
    /// The files whose bytes a publish would change.
    pub changed: Vec<ChonkPath>,
    /// The files a publish would delete.
    pub deleted: Vec<ChonkPath>,
    /// The cut points a publish would give a lock line that do not have one now.
    pub new_cut_points: Vec<CutPoint>,
    /// The cut points whose lock lines a publish would remove.
    pub gone_cut_points: Vec<CutPoint>,
    /// The store the local index of the chonk was written with, when that is not the store of the
    /// workspace: its identity, or "more than one store". The store is then asked which objects
    /// it has, since the index says nothing about it.
    pub other_store: Option<String>,
    /// What a publish would upload, or `None` when the chonk does not have changes to publish.
    pub would_upload: Option<WouldUpload>,
    /// The chonk tree directory, relative to the top of the worktree, which the text puts before
    /// each path.
    pub tree_dir: String,
}

/// What a publish would upload: what the store was asked about and does not have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WouldUpload {
    /// How many data objects.
    pub objects: u64,
    /// The size of those objects in bytes.
    pub bytes: u64,
    /// How many listings.
    pub listings: u64,
}

/// Finds the added, changed and deleted files of `path`, a chonk or a part of one, or of every
/// chonk when there is no path, and what a publish would upload. It asks the store which objects
/// it lacks, and does not change anything.
///
/// A path selects whole cut points: those at or below it, and the one it is in. A file whose size
/// and modification time are what the local index recorded is taken to be unchanged; `rehash`
/// hashes every file instead.
///
/// # Errors
///
/// Fails as [`queries`] and [`Survey::new`] do, which includes a lock file that has moved since a
/// cut point was fetched. Fails as [`Store::exists`] does when the store cannot be asked.
pub fn status(workspace: &Workspace<'_>, path: Option<&str>, rehash: bool) -> Result<StatusReport> {
    let surveys = queries(workspace.repo, workspace.locations, path)?
        .iter()
        .map(|query| Survey::new(workspace, query, rehash))
        .collect::<Result<Vec<_>>>()?;
    let chonks = surveys
        .iter()
        .map(|survey| ChonkStatus::new(survey, workspace))
        .collect::<Result<Vec<_>>>()?;
    Ok(StatusReport {
        chonks,
        warnings: warnings(workspace, &surveys)?,
    })
}

impl ChonkStatus {
    /// Sums up `survey`, asking the store of `workspace` which of the new objects and listings it
    /// lacks.
    fn new(survey: &Survey, workspace: &Workspace<'_>) -> Result<Self> {
        let (old, new) = (&survey.old.lines, &survey.lock.lines);
        let would_upload = if survey.has_changes() {
            Some(WouldUpload::new(survey, workspace.store)?)
        } else {
            None
        };
        Ok(Self {
            chonk: survey.chonk.clone(),
            is_new: survey.is_new,
            added: survey.added.clone(),
            changed: survey.changed.clone(),
            deleted: survey.deleted.clone(),
            new_cut_points: new
                .keys()
                .filter(|cut_point| !old.contains_key(*cut_point))
                .cloned()
                .collect(),
            gone_cut_points: old
                .keys()
                .filter(|cut_point| !new.contains_key(*cut_point))
                .cloned()
                .collect(),
            other_store: survey.other_store.clone(),
            would_upload,
            tree_dir: workspace.locations.tree_dir().to_owned(),
        })
    }

    /// Whether a publish would change the files or the lock file of the chonk.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.would_upload.is_some()
    }
}

impl WouldUpload {
    /// Asks `store` which of the objects and listings that publishing `survey` needs it lacks.
    fn new(survey: &Survey, store: &dyn Store) -> Result<Self> {
        let objects = survey.new_objects();
        let keys: Vec<Key> = objects
            .keys()
            .map(|hash| Key {
                kind: Kind::Object,
                hash: *hash,
            })
            .chain(survey.new_listings().map(|listing| Key {
                kind: Kind::Listing,
                hash: listing.hash(),
            }))
            .collect();
        let present = store.exists(&keys)?;
        let missing: Vec<&Key> = keys.iter().filter(|key| !present.contains(key)).collect();
        let bytes = missing
            .iter()
            .filter_map(|key| objects.get(&key.hash))
            .filter_map(|path| survey.disk.get(*path))
            .map(|seen| seen.entry.size)
            .sum();
        let missing_objects = missing
            .iter()
            .filter(|key| key.kind == Kind::Object)
            .count();
        Ok(Self {
            objects: missing_objects as u64,
            bytes,
            listings: (missing.len() - missing_objects) as u64,
        })
    }
}

/// The warnings of a status, as they would be after publishing `surveys`. Lock files of chonks
/// that were not surveyed count at the size they have on disk.
fn warnings(workspace: &Workspace<'_>, surveys: &[Survey]) -> Result<Vec<String>> {
    let locations = workspace.locations;
    let surveyed: BTreeSet<&str> = surveys.iter().map(|survey| survey.chonk.as_str()).collect();
    let mut lock_bytes: u64 = surveys
        .iter()
        .map(|survey| survey.lock.to_bytes().len() as u64)
        .sum();
    let lock_dir = locations.lock_dir();
    let unread = |e: io::Error| error!(Unavailable, source = e, "reading {lock_dir}");
    let mut dir = workspace.repo.to_owned();
    dir.extend(lock_dir.split('/'));
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>().map_err(unread)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(unread(error)),
    };
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let other = name
            .strip_suffix(".lock")
            .is_some_and(|stem| !surveyed.contains(stem));
        if other {
            lock_bytes += entry.metadata().map_err(unread)?.len();
        }
    }
    let locks: Vec<(&ChonkName, &LockFile)> = surveys
        .iter()
        .map(|survey| (&survey.chonk, &survey.lock))
        .collect();
    Ok(scale_warnings(&locks, lock_bytes, locations))
}

/// The warnings for `locks`, the lock files of some chonks, when all the lock files in the lock
/// directory of `locations` come to `lock_bytes`.
fn scale_warnings(
    locks: &[(&ChonkName, &LockFile)],
    lock_bytes: u64,
    locations: &Locations,
) -> Vec<String> {
    let mut warnings: Vec<String> = locks
        .iter()
        .flat_map(|(chonk, lock)| {
            lock.lines
                .iter()
                .filter(|(_, line)| line.files > WARN_FILES)
                .map(move |(cut_point, line)| {
                    format!(
                        "{chonk}/{cut_point} has {} files. Its listing is rewritten whenever one \
                         of them changes; cut it into smaller cut points with `cut` in its \
                         description",
                        line.files
                    )
                })
        })
        .collect();
    if lock_bytes > WARN_LOCK_BYTES {
        warnings.push(format!(
            "the lock files in {} come to {}, more than git should carry; use fewer, larger cut \
             points",
            locations.lock_dir(),
            human_bytes(lock_bytes)
        ));
    }
    warnings
}

impl fmt::Display for StatusReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for chonk in &self.chonks {
            write!(f, "{chonk}")?;
        }
        for warning in &self.warnings {
            writeln!(f, "warning: {warning}")?;
        }
        Ok(())
    }
}

impl fmt::Display for ChonkStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let chonk = &self.chonk;
        match &self.would_upload {
            None => writeln!(f, "{chonk}: no changes")?,
            Some(_) => writeln!(
                f,
                "{chonk}{}: {} added, {} changed, {} deleted",
                if self.is_new { " (new)" } else { "" },
                self.added.len(),
                self.changed.len(),
                self.deleted.len()
            )?,
        }
        if let Some(other) = &self.other_store {
            writeln!(
                f,
                "  the local index was written with {other}, so the store is asked which objects \
                 it has"
            )?;
        }
        let Some(upload) = &self.would_upload else {
            return Ok(());
        };
        let files = [
            ("added", &self.added),
            ("changed", &self.changed),
            ("deleted", &self.deleted),
        ];
        for (word, path) in files
            .iter()
            .flat_map(|(word, paths)| paths.iter().map(move |path| (word, path)))
        {
            writeln!(f, "  {word:<8} {}/{chonk}/{path}", self.tree_dir)?;
        }
        write_cut_points(f, "new cut points", &self.new_cut_points)?;
        write_cut_points(f, "cut points gone", &self.gone_cut_points)?;
        writeln!(
            f,
            "  publishing would upload {}, {}, and {}",
            count(upload.objects, "object"),
            human_bytes(upload.bytes),
            count(upload.listings, "listing")
        )
    }
}

/// Names `cut_points` on a line that starts with `word`, or only counts them when there are many:
/// a long list of cut points says nothing a person would read, as when a chonk is new.
fn write_cut_points(
    f: &mut fmt::Formatter<'_>,
    word: &str,
    cut_points: &[CutPoint],
) -> fmt::Result {
    match cut_points.len() {
        0 => Ok(()),
        1..=MAX_NAMED => {
            let names: Vec<&str> = cut_points.iter().map(CutPoint::as_str).collect();
            writeln!(f, "  {word}: {}", names.join(", "))
        }
        many => writeln!(f, "  {word}: {many}"),
    }
}

#[cfg(test)]
mod test {
    use anyhow::Result;

    use super::scale_warnings;
    use crate::model::{ChonkName, CutPoint, Locations, LockFile, LockLine, Sha256Hash};

    #[test]
    fn warns_at_scale() -> Result<()> {
        let chonk = ChonkName::new("photos")?;
        let locations = Locations::default();
        let mut lock = LockFile::default();
        let line = |files| -> Result<LockLine> {
            Ok(LockLine {
                listing: Sha256Hash::of_bytes(b""),
                bytes: 1,
                files,
                changed: "2026-12-12".parse()?,
            })
        };
        lock.lines.insert(CutPoint::parse("small")?, line(10_000)?);
        let warnings = scale_warnings(&[(&chonk, &lock)], 2_000_000, &locations);
        assert!(warnings.is_empty(), "{warnings:?}");

        lock.lines.insert(CutPoint::parse("big")?, line(10_001)?);
        let warnings = scale_warnings(&[(&chonk, &lock)], 2_000_001, &locations);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].starts_with("photos/big has 10001 files"));
        assert!(warnings[1].contains("the lock files in chonkstore come to"));
        Ok(())
    }
}
