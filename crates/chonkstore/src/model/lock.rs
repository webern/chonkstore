//! The lock file: one per chonk, in git, with one line per cut point.

use std::collections::{BTreeMap, BTreeSet};
use std::iter;

use super::cut::CutPoint;
use super::day::Day;
use super::hash::Sha256Hash;
use super::listing::Listing;
use super::path::ChonkPath;
use super::text::{body_lines, parse_count, split_field};
use crate::error::{InContext, Result, error};

const HEADER: &str = "# chonkstore lock 1: listing sha256, bytes, files, changed, path\n";

/// What git records about one cut point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockLine {
    /// The name of the cut point's listing in the store.
    pub listing: Sha256Hash,
    /// The total size of the cut point's files.
    pub bytes: u64,
    /// How many files the cut point holds.
    pub files: u64,
    /// The day the line last changed. Publishing the same files again leaves it alone.
    pub changed: Day,
}

/// A change to the lock line of one cut point, which says what the writer read there.
///
/// Whatever keeps the lock lines makes the change only if the line is still `expected`, so that a
/// writer cannot undo a change someone else made after it read the lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The cut point whose line changes.
    pub cut_point: CutPoint,
    /// The line the writer read, or `None` when the cut point did not have a line.
    pub expected: Option<LockLine>,
    /// The line to write, or `None` to remove the line.
    pub new: Option<LockLine>,
}

/// A chonk's lock file, `<chonk>.lock`: what git records of the chonk.
///
/// Its bytes are a header line, then one line per cut point: the listing's sha256, the total bytes,
/// the file count, the day the line changed, and the cut point's path, which is `.` for the root.
/// Fields are separated by one space, the path last so that it may hold spaces. Lines are sorted by
/// the bytes of the path and each ends in a newline. Two branches that change different cut points
/// change different lines, so git merges them.
///
/// ```text
/// # chonkstore lock 1: listing sha256, bytes, files, changed, path
/// 87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7 53 4 2026-12-12 album-a
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockFile {
    /// The line of each cut point.
    pub lines: BTreeMap<CutPoint, LockLine>,
}

impl LockFile {
    /// The bytes of the lock file, as git holds them.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let lines = self.lines.iter().map(|(cut_point, line)| {
            format!(
                "{} {} {} {} {cut_point}\n",
                line.listing, line.bytes, line.files, line.changed
            )
        });
        iter::once(HEADER.to_owned())
            .chain(lines)
            .collect::<String>()
            .into_bytes()
    }

    /// Reads a lock file, and refuses one whose bytes are not exactly what [`LockFile::to_bytes`]
    /// would write for it, so that a hand edit cannot leave git holding a second spelling of the
    /// same lock.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `bytes` are not a
    /// lock file in that one form. The message names the line.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut lines = BTreeMap::new();
        let mut previous: Option<CutPoint> = None;
        for (number, text) in body_lines(bytes, HEADER)? {
            let (cut_point, line) = parse_line(text).in_context(|| format!("line {number}"))?;
            if let Some(previous) = &previous
                && cut_point <= *previous
            {
                return Err(error!(
                    InvalidInput,
                    "line {number}: {cut_point} is out of order or repeated; lines are sorted by \
                     the bytes of the path"
                ));
            }
            previous = Some(cut_point.clone());
            lines.insert(cut_point, line);
        }
        let lock = Self { lines };
        if lock.to_bytes() != bytes {
            return Err(error!(
                InvalidInput,
                "it is not in the one form a lock file is written in"
            ));
        }
        Ok(lock)
    }

    /// The changes that turn these lines into those of `new`: one for each cut point whose line
    /// differs, which expects the line it has here.
    #[must_use]
    pub fn changes_to(&self, new: &Self) -> Vec<Change> {
        let cut_points: BTreeSet<&CutPoint> = self.lines.keys().chain(new.lines.keys()).collect();
        cut_points
            .into_iter()
            .map(|cut_point| Change {
                cut_point: cut_point.clone(),
                expected: self.lines.get(cut_point).copied(),
                new: new.lines.get(cut_point).copied(),
            })
            .filter(|change| change.expected != change.new)
            .collect()
    }

    /// Makes every one of `changes`, or none of them when a cut point does not have the line its
    /// change expects.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Conflict`](crate::ErrorKind::Conflict) if a line is not the one
    /// expected. The message names each such cut point.
    pub fn apply(&mut self, changes: &[Change]) -> Result<()> {
        let moved: Vec<&str> = changes
            .iter()
            .filter(|change| self.lines.get(&change.cut_point) != change.expected.as_ref())
            .map(|change| change.cut_point.as_str())
            .collect();
        if !moved.is_empty() {
            return Err(error!(
                Conflict,
                "someone else changed {} after it was read, so nothing was written. Run the \
                 command again",
                moved.join(", ")
            ));
        }
        for change in changes {
            match change.new {
                Some(line) => self.lines.insert(change.cut_point.clone(), line),
                None => self.lines.remove(&change.cut_point),
            };
        }
        Ok(())
    }

    /// The deepest cut point strictly above `path`: a directory above it, or the root when no
    /// directory above it is a cut point and the root is.
    #[must_use]
    pub fn cut_point_above(&self, path: &ChonkPath) -> Option<CutPoint> {
        CutPoint::deepest_above(path, |cut_point| self.lines.contains_key(cut_point))
    }

    /// Sets the line for `cut_point` to name `listing`.
    ///
    /// The day is `today` only if the listing differs from the one the line named, so publishing
    /// the same content twice gives the same line.
    pub fn record(&mut self, cut_point: CutPoint, listing: &Listing, today: Day) {
        let hash = listing.hash();
        let changed = match self.lines.get(&cut_point) {
            Some(old) if old.listing == hash => old.changed,
            _ => today,
        };
        let line = LockLine {
            listing: hash,
            bytes: listing.total_bytes(),
            files: listing.files.len() as u64,
            changed,
        };
        self.lines.insert(cut_point, line);
    }
}

fn parse_line(text: &str) -> Result<(CutPoint, LockLine)> {
    let (listing, rest) = split_field(text, "bytes")?;
    let (bytes, rest) = split_field(rest, "files")?;
    let (files, rest) = split_field(rest, "changed day")?;
    let (changed, path) = split_field(rest, "path")?;
    let line = LockLine {
        listing: listing.parse()?,
        bytes: parse_count(bytes, "bytes")?,
        files: parse_count(files, "file count")?,
        changed: changed.parse()?,
    };
    Ok((CutPoint::parse(path)?, line))
}

#[cfg(test)]
mod test {
    use anyhow::{Context, Result};

    use super::{LockFile, LockLine};
    use crate::ErrorKind;
    use crate::model::cut::CutPoint;
    use crate::model::day::Day;
    use crate::model::hash::Sha256Hash;
    use crate::model::listing::{ListedFile, Listing};
    use crate::model::path::ChonkPath;

    /// The sha256 of "a\n" and of "b\n", standing in for the names of two listings.
    const A: &str = "87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7";
    const B: &str = "0263829989b6fd954f72baaf2fc64bc2e2f01d692d4de72986ea808f6e99813f";

    /// A lock file with a root line, a path with a space and one that sorts before the root,
    /// written by hand.
    const GOLDEN: &str = "# chonkstore lock 1: listing sha256, bytes, files, changed, path\n\
        87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7 0 0 2026-12-01 -first\n\
        87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7 7 1 2026-12-01 .\n\
        87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7 53 4 2026-12-12 album-a\n\
        0263829989b6fd954f72baaf2fc64bc2e2f01d692d4de72986ea808f6e99813f 32 2 2026-12-12 field notes\n";

    fn line(listing: &str, bytes: u64, files: u64, changed: &str) -> Result<LockLine> {
        Ok(LockLine {
            listing: listing.parse()?,
            bytes,
            files,
            changed: changed.parse()?,
        })
    }

    fn golden() -> Result<LockFile> {
        let mut lock = LockFile::default();
        let lines = [
            ("field notes", line(B, 32, 2, "2026-12-12")?),
            ("album-a", line(A, 53, 4, "2026-12-12")?),
            (".", line(A, 7, 1, "2026-12-01")?),
            ("-first", line(A, 0, 0, "2026-12-01")?),
        ];
        for (path, line) in lines {
            lock.lines.insert(CutPoint::parse(path)?, line);
        }
        Ok(lock)
    }

    #[test]
    fn writes_the_golden_bytes() -> Result<()> {
        assert_eq!(String::from_utf8(golden()?.to_bytes())?, GOLDEN);
        assert_eq!(
            String::from_utf8(LockFile::default().to_bytes())?,
            super::HEADER
        );
        Ok(())
    }

    #[test]
    fn reads_what_it_writes() -> Result<()> {
        assert_eq!(LockFile::parse(GOLDEN.as_bytes())?, golden()?);
        assert_eq!(
            LockFile::parse(super::HEADER.as_bytes())?,
            LockFile::default()
        );
        Ok(())
    }

    #[test]
    fn refuses_any_other_spelling() {
        let header = super::HEADER;
        let bad = [
            (
                "unsorted",
                format!("{header}{A} 1 1 2026-12-12 b\n{A} 1 1 2026-12-12 a\n"),
            ),
            (
                "repeated",
                format!("{header}{A} 1 1 2026-12-12 a\n{A} 1 1 2026-12-12 a\n"),
            ),
            ("no newline", format!("{header}{A} 1 1 2026-12-12 a")),
            ("two spaces", format!("{header}{A} 1  1 2026-12-12 a\n")),
            ("missing field", format!("{header}{A} 1 2026-12-12 a\n")),
            ("bad day", format!("{header}{A} 1 1 2026-02-30 a\n")),
            ("short day", format!("{header}{A} 1 1 2026-2-3 a\n")),
            ("trailing slash", format!("{header}{A} 1 1 2026-12-12 a/\n")),
            (
                "decomposed",
                format!("{header}{A} 1 1 2026-12-12 fu\u{308}r\n"),
            ),
            ("dot slash", format!("{header}{A} 1 1 2026-12-12 ./a\n")),
            (
                "listing header",
                "# chonkstore listing 1: sha256, bytes, path\n".to_owned(),
            ),
        ];
        for (why, text) in bad {
            assert!(LockFile::parse(text.as_bytes()).is_err(), "accepted: {why}");
        }
    }

    /// The changes between two lock files turn the first into the second, and are refused, all
    /// of them, when a line they expect has changed.
    #[test]
    fn changes_are_made_only_to_the_lines_they_expect() -> Result<()> {
        let old = golden()?;
        let mut new = old.clone();
        new.lines.remove(&CutPoint::parse("album-a")?);
        new.lines.insert(
            CutPoint::parse("field notes")?,
            line(A, 1, 1, "2026-12-20")?,
        );
        new.lines
            .insert(CutPoint::parse("new")?, line(B, 2, 1, "2026-12-20")?);
        let changes = old.changes_to(&new);
        assert_eq!(changes.len(), 3);

        let mut applied = old.clone();
        applied.apply(&changes)?;
        assert_eq!(applied, new);

        let mut moved = old.clone();
        moved
            .lines
            .insert(CutPoint::parse("new")?, line(A, 9, 9, "2026-12-19")?);
        let before = moved.clone();
        let error = moved.apply(&changes).err().context("it was applied")?;
        assert_eq!(error.kind(), ErrorKind::Conflict);
        assert!(error.to_string().contains("changed new after"), "{error}");
        assert_eq!(moved, before);
        Ok(())
    }

    #[test]
    fn the_day_changes_only_with_the_listing() -> Result<()> {
        let mut listing = Listing::default();
        let entry = ListedFile {
            hash: Sha256Hash::of_bytes(b"x"),
            size: 1,
        };
        listing.files.insert(ChonkPath::new("a")?, entry);
        let cut_point = CutPoint::parse("work")?;
        let first: Day = "2026-12-01".parse()?;
        let later: Day = "2026-12-19".parse()?;

        let mut lock = LockFile::default();
        lock.record(cut_point.clone(), &listing, first);
        let recorded = lock.lines.get(&cut_point).copied();
        assert_eq!(
            recorded,
            Some(LockLine {
                listing: listing.hash(),
                bytes: 1,
                files: 1,
                changed: first
            })
        );

        let before = lock.to_bytes();
        lock.record(cut_point.clone(), &listing, later);
        assert_eq!(lock.to_bytes(), before);

        listing.files.insert(ChonkPath::new("b")?, entry);
        lock.record(cut_point.clone(), &listing, later);
        let recorded = lock.lines.get(&cut_point).copied();
        assert_eq!(
            recorded,
            Some(LockLine {
                listing: listing.hash(),
                bytes: 2,
                files: 2,
                changed: later
            })
        );
        Ok(())
    }
}
