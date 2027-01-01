//! Listing what the store holds, by real path. Down to the cut points only the lock lines are
//! read; below a cut point, the listing of the cut point is.

use std::fmt;

use super::{count, human_bytes};
use crate::cache::{ListingCache, Wanted};
use crate::error::{Result, error};
use crate::model::{
    ChonkName, ChonkPath, CutPoint, Locations, LockFile, LockLine, Part, Query, Within,
};
use crate::records::{Records, Revision, lines_of, lines_shown_at};
use crate::store::Store;

/// What [`ls`] found. Its `Display` is one line for each thing found, and a line of totals when
/// there is more than one.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Listed {
    /// Every chonk that has lock lines, sorted by name. This is what no path gives.
    Chonks {
        /// The chonks.
        chonks: Vec<ListedChonk>,
        /// The place the records are in, as they name it: for git the lock directory, relative
        /// to the top of the repository.
        records: String,
    },
    /// The cut points of one chonk at or below the path asked for, each with its lock line. There
    /// is none when the path was the chonk and its lock file is empty.
    CutPoints {
        /// The chonk.
        chonk: ChonkName,
        /// The lock lines of the chonk, as its records name them: for git the lock file, relative
        /// to the top of the repository.
        lock: String,
        /// The cut points, in the order of the lock file.
        cut_points: Vec<(CutPoint, LockLine)>,
    },
    /// The files at or below a path inside a cut point, from the listing of the cut point.
    Files {
        /// The chonk.
        chonk: ChonkName,
        /// Each file, by its path in the chonk, with its size in bytes.
        files: Vec<(ChonkPath, u64)>,
    },
}

/// One chonk, as its lock file sums it up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedChonk {
    /// The chonk.
    pub chonk: ChonkName,
    /// The size of all its files in bytes.
    pub bytes: u64,
    /// How many files it has.
    pub files: u64,
    /// How many cut points it has.
    pub cut_points: u64,
}

/// Lists the store below `path`, a chonk or any path in one, or every chonk when there is no
/// path.
///
/// It reads the lock lines in `records` as they are now, or as they were at the revision `rev`
/// names, which for records in git is a commit. `locations` names the chonk tree that `path` may
/// start with.
///
/// Down to the cut points the lock lines say everything, and no store is needed. `open_store` is
/// called only for a path below a cut point, and gives the store and its listing cache, through
/// which the listing of that cut point is read.
///
/// For a directory above cut points, only the cut points in it are listed. Files of the root cut
/// point that sit in that directory are named only in the listing of the root, so they are left
/// out.
///
/// # Errors
///
/// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if `rev` is not a revision, if
/// there is no such chonk, or if the chonk does not have anything at the path. Fails with
/// [`ErrorKind::Unsupported`](crate::ErrorKind::Unsupported) if `rev` is given and the records do
/// not keep history. Fails with
/// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `path` is not a path
/// [`Query::parse`] accepts. Fails as `open_store` and [`ListingCache::listings`] do when a listing
/// is needed.
pub fn ls(
    records: &dyn Records,
    locations: &Locations,
    path: Option<&str>,
    rev: Option<&str>,
    open_store: impl FnOnce() -> Result<(Box<dyn Store>, ListingCache)>,
) -> Result<Listed> {
    let at = rev.map(|rev| records.revision(rev)).transpose()?;
    let at = at.as_ref();
    let Some(query) = Query::parse(path.unwrap_or_default(), locations)? else {
        return every_chonk(records, at);
    };
    let lock = lines_of(records, &query.chonk, at)?;
    let lock_path = records.lines_shown(&query.chonk);
    let below = match in_lock(&query, &lock, &lock_path)? {
        Found::CutPoints(listed) => return Ok(listed),
        Found::Below(below) => below,
    };
    let (store, cache) = open_store()?;
    let chonk = &query.chonk;
    let cut_point = &below.cut_point;
    let wanted = Wanted {
        hash: below.line.listing,
        what: format!("{chonk}/{cut_point}"),
        lock: lines_shown_at(records, chonk, at),
    };
    let listings = cache.listings(store.as_ref(), &[wanted], locations.names())?;
    let listing = listings
        .get(&below.line.listing)
        .ok_or_else(|| error!(Bug, "the listing of {chonk}/{cut_point} was not read"))?;
    let files: Vec<(ChonkPath, u64)> = listing
        .files
        .iter()
        .filter(|(relative, _)| below.part.contains(relative))
        .map(|(relative, file)| (cut_point.file_path(relative), file.size))
        .collect();
    if files.is_empty() {
        return Err(error!(
            NotFound,
            "the cut point {chonk}/{cut_point} has nothing at {chonk}/{}",
            query.within.as_str()
        ));
    }
    Ok(Listed::Files {
        chonk: chonk.clone(),
        files,
    })
}

/// Every chonk that has lock lines in `records`, now or at the revision `at`, summed up.
fn every_chonk(records: &dyn Records, at: Option<&Revision>) -> Result<Listed> {
    let mut chonks = Vec::new();
    for chonk in records.chonks(at)? {
        let lock = lines_of(records, &chonk, at)?;
        chonks.push(ListedChonk {
            chonk,
            bytes: lock.lines.values().map(|line| line.bytes).sum(),
            files: lock.lines.values().map(|line| line.files).sum(),
            cut_points: lock.lines.len() as u64,
        });
    }
    Ok(Listed::Chonks {
        chonks,
        records: records.shown(),
    })
}

/// What a lock file says about a part of its chonk.
enum Found {
    /// The cut points in that part.
    CutPoints(Listed),
    /// That the part is below a cut point, whose files are named only in its listing.
    Below(Below),
}

/// A path below a cut point.
struct Below {
    cut_point: CutPoint,
    /// The lock line of the cut point.
    line: LockLine,
    /// Which files of the cut point the path asks for.
    part: Part,
}

/// The cut points of `lock` in the part of the chonk `query` asks for, or, for a path below a cut
/// point, that cut point. `lock_path` is how the records name the lock lines, for the messages.
fn in_lock(query: &Query, lock: &LockFile, lock_path: &str) -> Result<Found> {
    let chonk = &query.chonk;
    let cut_points: Vec<(CutPoint, LockLine)> = lock
        .lines
        .iter()
        .filter(|(cut_point, _)| query.covers(cut_point))
        .map(|(cut_point, line)| (cut_point.clone(), *line))
        .collect();
    let below = match &query.within {
        Within::Path(below) if cut_points.is_empty() => below,
        Within::Root if cut_points.is_empty() => {
            return Err(error!(
                NotFound,
                "{chonk} has no root cut point: {lock_path} names no files outside its other cut \
                 points"
            ));
        }
        _ => {
            return Ok(Found::CutPoints(Listed::CutPoints {
                chonk: chonk.clone(),
                lock: lock_path.to_owned(),
                cut_points,
            }));
        }
    };
    // With no cut point at or below the path, the only part is the cut point above it.
    query
        .parts(lock)
        .pop()
        .and_then(|(cut_point, part)| {
            let line = lock.lines.get(&cut_point).copied()?;
            Some(Found::Below(Below {
                cut_point,
                line,
                part,
            }))
        })
        .ok_or_else(|| error!(NotFound, "{lock_path} has nothing at {chonk}/{below}"))
}

impl fmt::Display for Listed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Chonks { chonks, records } => write_chonks(f, chonks, records),
            Self::CutPoints {
                chonk,
                lock,
                cut_points,
            } => write_cut_points(f, chonk, lock, cut_points),
            Self::Files { chonk, files } => write_files(f, chonk, files),
        }
    }
}

/// One line per chonk: its size, its files, its cut points and its name.
fn write_chonks(f: &mut fmt::Formatter<'_>, chonks: &[ListedChonk], records: &str) -> fmt::Result {
    for listed in chonks {
        writeln!(
            f,
            "{:>10}  {:>12}  {:>14}  {}",
            human_bytes(listed.bytes),
            count(listed.files, "file"),
            count(listed.cut_points, "cut point"),
            listed.chonk
        )?;
    }
    if chonks.len() > 1 {
        writeln!(
            f,
            "{:>10}  {:>12}  {:>14}  total",
            human_bytes(chonks.iter().map(|listed| listed.bytes).sum()),
            count(chonks.iter().map(|listed| listed.files).sum(), "file"),
            ""
        )?;
    }
    if chonks.is_empty() {
        writeln!(f, "no chonks: {records} has no lock files")?;
    }
    Ok(())
}

/// One line per cut point: its size, its files, the day it last changed and its path.
fn write_cut_points(
    f: &mut fmt::Formatter<'_>,
    chonk: &ChonkName,
    lock: &str,
    cut_points: &[(CutPoint, LockLine)],
) -> fmt::Result {
    if cut_points.is_empty() {
        return writeln!(f, "{chonk} is empty: {lock} has no cut points");
    }
    for (cut_point, line) in cut_points {
        writeln!(
            f,
            "{:>10}  {:>12}  {}  {chonk}/{cut_point}",
            human_bytes(line.bytes),
            count(line.files, "file"),
            line.changed
        )?;
    }
    if cut_points.len() > 1 {
        writeln!(
            f,
            "{:>10}  {:>12}  {:10}  total",
            human_bytes(cut_points.iter().map(|(_, line)| line.bytes).sum()),
            count(cut_points.iter().map(|(_, line)| line.files).sum(), "file"),
            ""
        )?;
    }
    Ok(())
}

/// One line per file: its size and its path.
fn write_files(
    f: &mut fmt::Formatter<'_>,
    chonk: &ChonkName,
    files: &[(ChonkPath, u64)],
) -> fmt::Result {
    for (path, size) in files {
        writeln!(f, "{:>10}  {chonk}/{path}", human_bytes(*size))?;
    }
    if files.len() > 1 {
        writeln!(
            f,
            "{:>10}  {}  total",
            human_bytes(files.iter().map(|(_, size)| size).sum()),
            count(files.len() as u64, "file")
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod test {
    use anyhow::{Context, Result, bail};

    use super::{Below, Found, Listed, ListedChonk, in_lock, ls};
    use crate::cache::ListingCache;
    use crate::model::{
        ChonkName, ChonkPath, CutPoint, Locations, LockFile, LockLine, Part, Query,
    };
    use crate::store::Store;
    use crate::tests::fixture::Fixture;

    const A: &str = "05bcc6e16dacdf5df4d1187ca127c5d51476a8f295e73eee5e0ad208bd66df11";

    fn lock(lines: &[(&str, u64, u64)]) -> Result<LockFile> {
        let mut lock = LockFile::default();
        for (path, bytes, files) in lines {
            let line = LockLine {
                listing: A.parse()?,
                bytes: *bytes,
                files: *files,
                changed: "2026-12-12".parse()?,
            };
            lock.lines.insert(CutPoint::parse(path)?, line);
        }
        Ok(lock)
    }

    fn photos() -> Result<LockFile> {
        lock(&[
            (".", 10, 1),
            ("album-a", 53, 4),
            ("summer trip", 2048, 2),
            ("prints/2024/roll1", 5 << 20, 30),
            ("prints/2024/roll2", 1, 1),
        ])
    }

    fn found(lock: &LockFile, query: &str) -> Result<Found> {
        let query = Query::parse(query, &Locations::default())?.context("no chonk")?;
        Ok(in_lock(&query, lock, "chonkstore/photos.lock")?)
    }

    /// What `ls` prints for `query` when the lock file alone answers it.
    fn listed(lock: &LockFile, query: &str) -> Result<String> {
        match found(lock, query)? {
            Found::CutPoints(listed) => Ok(listed.to_string()),
            Found::Below(Below { cut_point, .. }) => bail!("below the cut point {cut_point}"),
        }
    }

    #[test]
    fn a_whole_chonk() -> Result<()> {
        let out = listed(&photos()?, "photos")?;
        let expected = "      10 B        1 file  2026-12-12  photos/.\n\
                        \x20     53 B       4 files  2026-12-12  photos/album-a\n\
                        \x20  5.0 MiB      30 files  2026-12-12  photos/prints/2024/roll1\n\
                        \x20      1 B        1 file  2026-12-12  photos/prints/2024/roll2\n\
                        \x20  2.0 KiB       2 files  2026-12-12  photos/summer trip\n\
                        \x20  5.0 MiB      38 files              total\n";
        assert_eq!(out, expected);
        let empty = listed(&LockFile::default(), "photos")?;
        assert_eq!(
            empty,
            "photos is empty: chonkstore/photos.lock has no cut points\n"
        );
        Ok(())
    }

    #[test]
    fn the_root_cut_point() -> Result<()> {
        let out = listed(&photos()?, "photos/.")?;
        assert_eq!(out, "      10 B        1 file  2026-12-12  photos/.\n");
        let no_root = lock(&[("a", 1, 1)])?;
        assert!(listed(&no_root, "photos/.").is_err());
        Ok(())
    }

    #[test]
    fn a_directory_above_cut_points() -> Result<()> {
        let out = listed(&photos()?, "photos/prints")?;
        assert!(out.contains("photos/prints/2024/roll1\n"));
        assert!(out.contains("photos/prints/2024/roll2\n"));
        assert!(out.contains("31 files"));
        assert!(!out.contains("album-a"));
        // A name that only starts like a cut point is not above it.
        assert!(listed(&photos()?, "photos/prints/20").is_err());
        Ok(())
    }

    #[test]
    fn one_cut_point() -> Result<()> {
        let out = listed(&photos()?, "photos/summer trip")?;
        assert_eq!(
            out,
            "   2.0 KiB       2 files  2026-12-12  photos/summer trip\n"
        );
        Ok(())
    }

    /// Below a cut point, the lock file says only which cut point the path is in.
    #[test]
    fn below_a_cut_point() -> Result<()> {
        let below = |query: &str| -> Result<(String, Part)> {
            match found(&photos()?, query)? {
                Found::Below(Below {
                    cut_point, part, ..
                }) => Ok((cut_point.to_string(), part)),
                Found::CutPoints(listed) => bail!("listed cut points: {listed}"),
            }
        };
        let (cut_point, part) = below("photos/album-a/pages")?;
        assert_eq!(cut_point, "album-a");
        assert_eq!(part, Part::Within(ChonkPath::new("pages")?));
        // With a root cut point, any other path may be below it.
        assert_eq!(below("photos/README.txt")?.0, ".");
        // Without one, a path no cut point is above is not in the chonk.
        let no_root = lock(&[("a", 1, 1)])?;
        let error = listed(&no_root, "photos/b").err().context("it listed")?;
        let message = error.to_string();
        assert!(message.contains("has nothing at photos/b"), "{message}");
        Ok(())
    }

    /// Below a cut point, `ls` reads the listing from the store, and then from the cache.
    #[test]
    fn files_from_the_listing() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.publish(
            "photos",
            &["*"],
            &[
                ("work/meta.json", b"{}"),
                ("work/pages/p1.jpg", b"page one"),
                ("work/pages/p2.jpg", b"page two"),
                ("README", b"hello"),
            ],
        )?;
        let list = |path: &str| -> crate::Result<String> {
            let open = || -> crate::Result<(Box<dyn Store>, ListingCache)> {
                Ok((Box::new(fixture.store.clone()), fixture.cache.clone()))
            };
            let listed = ls(&fixture.records, &fixture.locations, Some(path), None, open)?;
            Ok(listed.to_string())
        };
        assert_eq!(
            list("photos/work/pages")?,
            "       8 B  photos/work/pages/p1.jpg\n\
             \x20      8 B  photos/work/pages/p2.jpg\n\
             \x20     16 B  2 files  total\n"
        );
        assert_eq!(
            list("photos/work/meta.json")?,
            "       2 B  photos/work/meta.json\n"
        );
        assert_eq!(list("photos/README")?, "       5 B  photos/README\n");
        assert!(list("photos/work/pages/p3.jpg").is_err());
        // The cut points themselves come from the lock file, and do not need a store.
        let never = || -> crate::Result<(Box<dyn Store>, ListingCache)> {
            Err(crate::Error::new(
                crate::ErrorKind::Bug,
                "the store was opened",
            ))
        };
        let listed = ls(
            &fixture.records,
            &fixture.locations,
            Some("photos"),
            None,
            never,
        )?;
        let out = listed.to_string();
        assert!(out.contains("photos/work\n"), "{out}");
        Ok(())
    }

    #[test]
    fn every_chonk() -> Result<()> {
        let chonk = |name: &str, bytes, files, cut_points| -> Result<ListedChonk> {
            Ok(ListedChonk {
                chonk: ChonkName::new(name)?,
                bytes,
                files,
                cut_points,
            })
        };
        let listed = Listed::Chonks {
            chonks: vec![
                chonk("drafts", 1024, 3, 1)?,
                chonk("photos", (5 << 20) + 2112, 38, 5)?,
            ],
            records: "chonkstore".to_owned(),
        };
        let expected = "   1.0 KiB       3 files     1 cut point  drafts\n\
                        \x20  5.0 MiB      38 files    5 cut points  photos\n\
                        \x20  5.0 MiB      41 files                  total\n";
        assert_eq!(listed.to_string(), expected);
        let none = Listed::Chonks {
            chonks: Vec::new(),
            records: "chonkstore".to_owned(),
        };
        assert!(none.to_string().contains("no lock files"));
        Ok(())
    }
}
