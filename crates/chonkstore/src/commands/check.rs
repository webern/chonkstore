//! Checking whether the store has everything the lock files name.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::{count, human_bytes};
use crate::cache::Wanted;
use crate::error::{Result, error};
use crate::model::{ChonkName, CutPoint, Key, Kind, Listing, LockLine, Prefix, Sha256Hash};
use crate::repo::LockFiles;
use crate::survey::Workspace;

/// What a [`check`] looked at and what it found wrong. Its `Display` is one line for each
/// problem, or one line that says everything is there.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "a check that found problems says so only in its report; see `result`"]
pub struct CheckReport {
    /// The identity of the store that was checked.
    pub store: String,
    /// How many chonks have a lock file with at least one line.
    pub chonks: u64,
    /// How many different listings the lock files name.
    pub listings: u64,
    /// How many different objects the listings that could be read name, and their size in bytes.
    /// `None` for a check that was not deep.
    pub objects: Option<(u64, u64)>,
    /// Each problem found: a listing of a cut point, or an object of a file, that is missing, the
    /// wrong size or unreadable.
    pub problems: Vec<String>,
}

impl CheckReport {
    /// What was checked, as `2 listings of 1 chonk in /mnt/store`.
    fn summary(&self) -> String {
        let summary = format!(
            "{} of {} in {}",
            count(self.listings, "listing"),
            count(self.chonks, "chonk"),
            self.store
        );
        match self.objects {
            None => summary,
            Some((objects, bytes)) => format!(
                "{summary}, and the {} they name, {}",
                count(objects, "object"),
                human_bytes(bytes)
            ),
        }
    }

    /// Nothing, or the error that says how many problems were found.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if the report has problems.
    /// The message counts them and does not name them: the text of the report does.
    pub fn result(&self) -> Result<()> {
        if self.problems.is_empty() {
            return Ok(());
        }
        Err(error!(
            NotFound,
            "checked {}: {}, each a listing of a cut point or an object of a file that is \
             missing, the wrong size or unreadable",
            self.summary(),
            count(self.problems.len() as u64, "problem")
        ))
    }
}

impl fmt::Display for CheckReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.problems.is_empty() {
            return writeln!(f, "checked {}: all there", self.summary());
        }
        for problem in &self.problems {
            writeln!(f, "{problem}")?;
        }
        Ok(())
    }
}

/// One line of a lock file, with the chonk and the cut point it is the line of.
struct Entry {
    chonk: ChonkName,
    cut_point: CutPoint,
    /// The line itself.
    line: LockLine,
}

impl Entry {
    /// The cut point as a check names it: `photos/album`, or `photos` for the root cut point of
    /// the chonk.
    fn shown(&self) -> String {
        match &self.cut_point {
            CutPoint::Root => self.chonk.to_string(),
            CutPoint::Dir(dir) => format!("{}/{dir}", self.chonk),
        }
    }

    fn key(&self) -> Key {
        Key {
            kind: Kind::Listing,
            hash: self.line.listing,
        }
    }
}

/// Checks that the store of `workspace` has the listing of every line of every lock file in the
/// working tree, and with `deep`, every object those listings name, at the size the listing
/// gives. It does not change anything.
///
/// A deep check also compares the size of each listing in the store with the size of the listing
/// that has its hash. It reads the listings through the listing cache of the workspace, which
/// checks each one against its hash. Objects are compared by name and size; their bytes are not
/// read.
///
/// A listing that cannot be read is a problem, and the check goes on with the rest.
///
/// # Errors
///
/// Fails as [`LockFiles::read`] does when a lock file cannot be read, and as the
/// [`Store`](crate::Store) does when it cannot be asked or listed.
///
/// A problem the check finds is not an error here: it is in the report, and
/// [`CheckReport::result`] makes it one.
pub fn check(workspace: &Workspace<'_>, deep: bool) -> Result<CheckReport> {
    let store = workspace.store;
    let lines = lock_lines(workspace)?;
    let keys: BTreeSet<Key> = lines.iter().map(Entry::key).collect();
    // Deep lists the listings, which gives their sizes too; a plain check asks only about those
    // the lock files name.
    let listing_sizes: Option<BTreeMap<Key, u64>> = if deep {
        let all = Prefix {
            kind: Kind::Listing,
            shard: None,
        };
        let stored = store.list(all)?.into_iter();
        Some(stored.map(|stored| (stored.key, stored.size)).collect())
    } else {
        None
    };
    let present: BTreeSet<Key> = match &listing_sizes {
        Some(sizes) => sizes.keys().copied().collect(),
        None => store.exists(&keys.iter().copied().collect::<Vec<_>>())?,
    };

    let chonks: BTreeSet<&ChonkName> = lines.iter().map(|line| &line.chonk).collect();
    let mut report = CheckReport {
        store: store.identity(),
        chonks: chonks.len() as u64,
        listings: keys.len() as u64,
        objects: None,
        problems: Vec::new(),
    };
    let mut wanted = Vec::new();
    for line in &lines {
        let lock = workspace.locations.lock_path(&line.chonk);
        if present.contains(&line.key()) {
            wanted.push(Wanted {
                hash: line.line.listing,
                what: line.shown(),
                lock,
            });
        } else {
            report.problems.push(format!(
                "missing: the listing of {}, {}, named in {lock}",
                line.shown(),
                line.line.listing
            ));
        }
    }
    if let Some(sizes) = &listing_sizes {
        let listings = read_listings(workspace, &wanted, &mut report.problems);
        Deep::new(workspace, sizes)?.check(&lines, &listings, &mut report);
    }
    Ok(report)
}

/// Every line of every lock file in the working tree of `workspace`.
fn lock_lines(workspace: &Workspace<'_>) -> Result<Vec<Entry>> {
    let locks = LockFiles::new(workspace.repo, workspace.locations, None)?;
    let mut lines = Vec::new();
    for chonk in locks.chonks()? {
        let lock = locks.read(&chonk)?;
        lines.extend(lock.lines.into_iter().map(|(cut_point, line)| Entry {
            chonk: chonk.clone(),
            cut_point,
            line,
        }));
    }
    Ok(lines)
}

/// The listings `wanted` names, read through the listing cache of `workspace`. Those that cannot
/// be read are each named in `problems` and left out, so that one bad listing does not stop the
/// check of the rest.
fn read_listings(
    workspace: &Workspace<'_>,
    wanted: &[Wanted],
    problems: &mut Vec<String>,
) -> BTreeMap<Sha256Hash, Listing> {
    let (cache, store) = (workspace.cache, workspace.store);
    let names = workspace.locations.names();
    if let Ok(listings) = cache.listings(store, wanted, names) {
        return listings;
    }
    // Something failed. Read them one at a time to find which.
    let mut listings = BTreeMap::new();
    for one in wanted {
        if listings.contains_key(&one.hash) {
            continue;
        }
        match cache.listings(store, std::slice::from_ref(one), names) {
            Ok(read) => listings.extend(read),
            Err(error) => {
                // The message of the cache has a line per listing; this one is about one.
                let reason = error.to_string();
                let reason: Vec<&str> = reason.split_whitespace().collect();
                problems.push(format!(
                    "unreadable: the listing of {}, {}: {}",
                    one.what,
                    one.hash,
                    reason.join(" ")
                ));
            }
        }
    }
    listings
}

/// What a deep check compares the listings with: the size of everything in the store.
struct Deep<'a> {
    /// The size of each listing in the store.
    listing_sizes: &'a BTreeMap<Key, u64>,
    /// The size of each object in the store.
    stored: BTreeMap<Sha256Hash, u64>,
}

impl<'a> Deep<'a> {
    /// Lists the objects of the store of `workspace`.
    fn new(workspace: &Workspace<'_>, listing_sizes: &'a BTreeMap<Key, u64>) -> Result<Self> {
        let all = Prefix {
            kind: Kind::Object,
            shard: None,
        };
        let stored = workspace.store.list(all)?.into_iter();
        Ok(Self {
            listing_sizes,
            stored: stored
                .map(|stored| (stored.key.hash, stored.size))
                .collect(),
        })
    }

    /// Compares each of `listings`, the listings of `lines` that could be read, and each object
    /// they name, with the store. It adds what is wrong to the problems of `report`, and sets the
    /// objects it counted.
    fn check(
        &self,
        lines: &[Entry],
        listings: &BTreeMap<Sha256Hash, Listing>,
        report: &mut CheckReport,
    ) {
        let mut named: BTreeMap<Sha256Hash, u64> = BTreeMap::new();
        let mut sized = BTreeSet::new();
        for line in lines {
            let Some(listing) = listings.get(&line.line.listing) else {
                continue;
            };
            let actual = listing.to_bytes().len() as u64;
            if let Some(size) = self.listing_sizes.get(&line.key())
                && *size != actual
                && sized.insert(line.key())
            {
                report.problems.push(format!(
                    "wrong size: the listing of {}, {}, is {size} bytes in the store, and {actual} \
                     as its hash says",
                    line.shown(),
                    line.line.listing
                ));
            }
            named.extend(listing.files.values().map(|file| (file.hash, file.size)));
            report.problems.extend(self.object_problems(line, listing));
        }
        report.objects = Some((named.len() as u64, named.values().sum()));
    }

    /// What is wrong with the objects of the files of `listing`, the listing of `line`.
    fn object_problems(&self, line: &Entry, listing: &Listing) -> Vec<String> {
        let mut problems = Vec::new();
        for (path, file) in &listing.files {
            let shown = format!("{}/{}", line.chonk, line.cut_point.file_path(path));
            match self.stored.get(&file.hash) {
                None => problems.push(format!("missing: the object of {shown}, {}", file.hash)),
                Some(size) if *size != file.size => problems.push(format!(
                    "wrong size: the object of {shown}, {}, is {size} bytes in the store, and {} in \
                     the listing",
                    file.hash, file.size
                )),
                Some(_) => {}
            }
        }
        problems
    }
}

#[cfg(test)]
mod test {
    use std::fs;

    use anyhow::{Context, Result};

    use super::{CheckReport, check};
    use crate::model::{CutPoint, Key, Kind, Sha256Hash};
    use crate::store::{LocalStore, Store};
    use crate::survey::Workspace;
    use crate::tests::fixture::Fixture;

    const FILES: [(&str, &[u8]); 3] = [
        ("work/meta.json", b"{}"),
        ("work/pages/p1.jpg", b"page one"),
        ("README", b"hello"),
    ];

    /// What check prints, and its error as text when it found problems.
    fn checked(report: &CheckReport) -> (String, Option<String>) {
        let out = report.to_string();
        (out, report.result().err().map(|e| e.to_string()))
    }

    fn run(fixture: &Fixture, deep: bool) -> Result<(String, Option<String>)> {
        Ok(checked(&check(&fixture.workspace(), deep)?))
    }

    fn object(bytes: &[u8]) -> Key {
        Key {
            kind: Kind::Object,
            hash: Sha256Hash::of_bytes(bytes),
        }
    }

    #[test]
    fn a_whole_store_passes() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.publish("photos", &["*"], &FILES)?;
        let (out, error) = run(&fixture, false)?;
        assert_eq!(error, None);
        assert_eq!(
            out,
            format!(
                "checked 2 listings of 1 chonk in {}: all there\n",
                fixture.store.identity()
            )
        );
        let (out, error) = run(&fixture, true)?;
        assert_eq!(error, None);
        assert!(
            out.ends_with(", and the 3 objects they name, 15 B: all there\n"),
            "{out}"
        );
        Ok(())
    }

    /// A missing listing fails both checks, and names the cut point and lock file. A missing
    /// object fails only the deep one, which names the file.
    #[test]
    fn missing_things_fail() -> Result<()> {
        let fixture = Fixture::new()?;
        let lock = fixture.publish("photos", &["*"], &FILES)?;
        fs::remove_file(fixture.store_dir.join(object(b"page one").to_string()))?;
        let (_, error) = run(&fixture, false)?;
        assert_eq!(error, None);
        let (out, error) = run(&fixture, true)?;
        assert_eq!(
            out,
            format!(
                "missing: the object of photos/work/pages/p1.jpg, {}\n",
                object(b"page one").hash
            )
        );
        assert!(error.context("it passed")?.contains(": 1 problem, each a"));

        let root = lock
            .lines
            .get(&CutPoint::Root)
            .map(|line| line.listing)
            .context("no root line")?;
        let listing = Key {
            kind: Kind::Listing,
            hash: root,
        };
        fs::remove_file(fixture.store_dir.join(listing.to_string()))?;
        for deep in [false, true] {
            let (out, error) = run(&fixture, deep)?;
            assert!(
                out.starts_with(&format!(
                    "missing: the listing of photos, {root}, named in chonkstore/photos.lock\n"
                )),
                "{out}"
            );
            assert!(error.is_some());
        }
        Ok(())
    }

    /// An object of the wrong size is found by the deep check, which compares sizes, and not by
    /// the plain one.
    #[test]
    fn deep_finds_the_wrong_size() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.publish("photos", &["*"], &FILES)?;
        let path = fixture.store_dir.join(object(b"hello").to_string());
        fs::remove_file(&path)?;
        fs::write(&path, b"hello, truncated or not")?;
        let (_, error) = run(&fixture, false)?;
        assert_eq!(error, None);
        let (out, error) = run(&fixture, true)?;
        assert_eq!(
            out,
            format!(
                "wrong size: the object of photos/README, {}, is 23 bytes in the store, and 5 in \
                 the listing\n",
                object(b"hello").hash
            )
        );
        assert!(error.is_some());
        Ok(())
    }

    /// A listing whose size in the store differs from the listing its hash names is found by the
    /// deep check. One that cannot be read is named, and the check goes on with the rest.
    #[test]
    fn deep_checks_listings_and_goes_on_past_a_bad_one() -> Result<()> {
        let fixture = Fixture::new()?;
        let lock = fixture.publish("photos", &["*"], &FILES)?;
        // Reads every listing into the cache.
        assert_eq!(run(&fixture, true)?.1, None);
        let root = lock
            .lines
            .get(&CutPoint::Root)
            .map(|line| line.listing)
            .context("no root line")?;
        let key = Key {
            kind: Kind::Listing,
            hash: root,
        };
        let stored = fixture.store_dir.join(key.to_string());
        let bytes = fs::read(&stored)?;
        fs::remove_file(&stored)?;
        fs::write(&stored, [bytes.as_slice(), b"more"].concat())?;
        let (out, error) = run(&fixture, true)?;
        assert_eq!(
            out,
            format!(
                "wrong size: the listing of photos, {root}, is {} bytes in the store, and {} as \
                 its hash says\n",
                bytes.len() + 4,
                bytes.len()
            )
        );
        assert!(error.is_some());

        // With the cache gone the damaged listing must come from the store, which fails its hash
        // check. The other cut point is still checked.
        fs::remove_dir_all(fixture.cache.root())?;
        fs::remove_file(fixture.store_dir.join(object(b"page one").to_string()))?;
        let (out, error) = run(&fixture, true)?;
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        let unreadable = format!("unreadable: the listing of photos, {root}: ");
        assert!(
            lines.iter().any(|line| line.starts_with(&unreadable)),
            "{out}"
        );
        let missing = format!(
            "missing: the object of photos/work/pages/p1.jpg, {}",
            object(b"page one").hash
        );
        assert!(lines.contains(&missing.as_str()), "{out}");
        assert!(error.context("it passed")?.contains(": 2 problems"));
        Ok(())
    }

    /// A store that lacks everything fails, and one with no lock files to check passes.
    #[test]
    fn an_empty_store() -> Result<()> {
        let fixture = Fixture::new()?;
        let (out, error) = run(&fixture, true)?;
        assert_eq!(error, None, "{out}");
        fixture.publish("photos", &["*"], &FILES)?;
        let empty = LocalStore::new(fixture.beside("empty"));
        let workspace = Workspace {
            store: &empty,
            ..fixture.workspace()
        };
        let (out, error) = checked(&check(&workspace, true)?);
        assert!(error.is_some());
        assert_eq!(out.lines().count(), 2);
        Ok(())
    }
}
