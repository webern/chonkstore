//! Working out what a fetch does: which listings it needs, and what happens to each file.

use std::collections::{BTreeMap, BTreeSet};

use super::carry::{Plan, ToDownload};
use crate::cache::Wanted;
use crate::error::{Result, error};
use crate::model::{
    ChonkName, ChonkPath, CutPoint, ListedFile, Listing, LockFile, Part, Query, Sha256Hash,
};
use crate::records::{Records, Revision, lines_of, lines_shown_at};
use crate::survey::Workspace;
use crate::tree::{ChonkTree, Fetched, LocalIndex, OnDisk};

/// Where a fetch reads its lock lines.
pub(super) struct Source<'a> {
    /// The records of the chonks.
    pub(super) records: &'a dyn Records,
    /// The revision the files come from, when that is not the lock lines as they are now.
    pub(super) at: Option<Revision>,
}

impl Source<'_> {
    /// The lock lines of `chonk` that a fetch reads, twice: those the files come from, and those
    /// the chonk has now, which are none when it does not have lock lines now.
    fn lock_files(&self, chonk: &ChonkName) -> Result<(LockFile, LockFile)> {
        let Some(at) = &self.at else {
            let lock = lines_of(self.records, chonk, None)?;
            return Ok((lock.clone(), lock));
        };
        let content = lines_of(self.records, chonk, Some(at))?;
        let current = self.records.lines(chonk, None)?.unwrap_or_default();
        Ok((content, current))
    }
}

/// What one cut point is to be brought to.
pub(super) struct Target {
    /// The listing the files come from: the one its lock line names, at the commit asked for if
    /// there was one. `None` for a cut point the lock file no longer has.
    pub(super) content: Option<Sha256Hash>,
    /// The base the cut point gets: the listing its line in the lock file of the working tree
    /// names, or `None` when it does not have a line there.
    pub(super) base: Option<Sha256Hash>,
}

/// What was asked of one chonk, before its listings are read.
pub(super) struct Asked {
    chonk: ChonkName,
    tree: ChonkTree,
    /// The lock lines of the chonk as they are now, as the records name them.
    lock_path: String,
    /// The lock lines the files come from, as the records name them: `lock_path`, or for a fetch
    /// from a revision, that with the revision after it.
    content_path: String,
    index: LocalIndex,
    targets: BTreeMap<CutPoint, Target>,
    /// Which files of each cut point were asked for.
    wanted: BTreeMap<CutPoint, Vec<Part>>,
    /// Each query, with the parts of cut points it asks for.
    queries: Vec<(Query, Vec<(CutPoint, Part)>)>,
    /// Every cut point of the lock file of the working tree. They decide which cut point a
    /// fetched file belongs to.
    cut_points: Vec<CutPoint>,
    /// The revision the files come from, as the caller named it, if they do not come from the
    /// lock lines as they are now.
    rev: Option<String>,
}

/// A file the fetch touches.
struct Candidate {
    cut_point: CutPoint,
    /// The file as the listing it comes from names it, if it does.
    new: Option<ListedFile>,
    /// Whether the fetch asked for it, and does not only have to bring it up to date.
    wanted: bool,
}

impl Asked {
    /// Reads the lock files and the local index of `chonk`, and works out which cut points the
    /// `queries` touch.
    pub(super) fn new(
        workspace: &Workspace<'_>,
        source: &Source<'_>,
        chonk: ChonkName,
        queries: &[Query],
    ) -> Result<Self> {
        // `content` is the lock file the files come from, and `current` that of the working tree.
        let (content, current) = source.lock_files(&chonk)?;
        let tree = workspace.tree();
        let index = tree.load_index(&chonk)?;
        let mut wanted: BTreeMap<CutPoint, Vec<Part>> = BTreeMap::new();
        let mut asked = Vec::new();
        for query in queries {
            let parts = query.parts(&content);
            asked.push((query.clone(), parts));
        }
        for (cut_point, part) in asked.iter().flat_map(|(_, parts)| parts) {
            wanted
                .entry(cut_point.clone())
                .or_default()
                .push(part.clone());
        }
        let line_of = |lock: &LockFile, cut_point: &CutPoint| {
            lock.lines.get(cut_point).map(|line| line.listing)
        };
        let mut targets: BTreeMap<CutPoint, Target> = wanted
            .keys()
            .map(|cut_point| {
                let target = Target {
                    content: line_of(&content, cut_point),
                    base: line_of(&current, cut_point),
                };
                (cut_point.clone(), target)
            })
            .collect();
        // A cut point that was fetched and that the lock file no longer has is brought up to the
        // lock file too, as one with no files. Not from another commit, which says nothing about
        // what the lock file of the working tree has.
        let gone = index.bases.keys().filter(|cut_point| {
            source.at.is_none()
                && !current.lines.contains_key(*cut_point)
                && queries.iter().any(|query| query.covers(cut_point))
        });
        for cut_point in gone {
            let target = Target {
                content: None,
                base: None,
            };
            targets.insert(cut_point.clone(), target);
        }
        Ok(Self {
            lock_path: source.records.lines_shown(&chonk),
            content_path: lines_shown_at(source.records, &chonk, source.at.as_ref()),
            chonk,
            tree,
            index,
            targets,
            wanted,
            queries: asked,
            cut_points: current.lines.keys().cloned().collect(),
            rev: source.at.as_ref().map(|at| at.name.clone()),
        })
    }

    /// The listings the plan needs: the content of each cut point, and the listing it was last
    /// fetched from, which tells a file nobody edited from one somebody did.
    pub(super) fn listings_wanted(&self) -> Vec<Wanted> {
        let chonk = &self.chonk;
        let lock = &self.content_path;
        let mut wanted: Vec<Wanted> = self
            .targets
            .iter()
            .filter_map(|(cut_point, target)| {
                Some(Wanted {
                    hash: target.content?,
                    what: format!("{chonk}/{cut_point}"),
                    lock: lock.clone(),
                })
            })
            .collect();
        // The base listing of a file is that of the deepest cut point above it that was fetched,
        // which a regrouping can make another cut point than the one it now belongs to.
        let bases =
            self.index.bases.iter().filter(|(cut_point, _)| {
                self.targets.keys().any(|target| target.overlaps(cut_point))
            });
        wanted.extend(bases.map(|(cut_point, base)| Wanted {
            hash: *base,
            what: format!("the version of {chonk}/{cut_point} last fetched here"),
            lock: self.tree.index_shown(chonk),
        }));
        wanted
    }

    /// Works out what to do with every file the fetch touches, by comparing what is on disk, what
    /// the local index recorded, and what `listings` name.
    pub(super) fn plan(self, listings: &BTreeMap<Sha256Hash, Listing>) -> Result<Plan> {
        let planner = Planner {
            asked: &self,
            listings,
        };
        planner.check_bases()?;
        planner.check_found()?;
        let candidates = planner.candidates()?;
        let looked: Vec<(&ChonkPath, Option<&Fetched>)> = candidates
            .keys()
            .map(|path| (path, self.index.files.get(path)))
            .collect();
        let disk = self.tree.on_disk(&self.chonk, &looked)?;
        let in_base = candidates
            .keys()
            .map(|path| planner.in_base(path))
            .collect::<Result<Vec<_>>>()?;

        let mut plan = Plan::new(self.chonk, self.tree, self.index, self.targets);
        for (((path, candidate), disk), in_base) in candidates.into_iter().zip(disk).zip(in_base) {
            plan.decide(path, candidate, disk, in_base);
        }
        Ok(plan)
    }
}

/// What was asked of a chonk, together with the listings that were read for it.
struct Planner<'a> {
    asked: &'a Asked,
    listings: &'a BTreeMap<Sha256Hash, Listing>,
}

impl Planner<'_> {
    fn listing(&self, hash: &Sha256Hash) -> Result<&Listing> {
        let chonk = &self.asked.chonk;
        self.listings
            .get(hash)
            .ok_or_else(|| error!(Bug, "the listing {hash} for {chonk} was not read"))
    }

    /// The listing the files of `cut_point` come from, or `None` when the lock file does not have
    /// the cut point.
    fn content_of(&self, cut_point: &CutPoint) -> Result<Option<&Listing>> {
        let content = self.asked.targets.get(cut_point).and_then(|t| t.content);
        content.as_ref().map(|hash| self.listing(hash)).transpose()
    }

    /// From another commit, a cut point must start from its current lock line, or the files
    /// fetched would be taken for edits on top of a version that is not the current one.
    fn check_bases(&self) -> Result<()> {
        let asked = self.asked;
        let Some(rev) = &asked.rev else {
            return Ok(());
        };
        let moved = asked.targets.iter().find(|(cut_point, target)| {
            let base = asked.index.bases.get(*cut_point);
            base.is_some_and(|base| Some(*base) != target.base)
        });
        match moved {
            None => Ok(()),
            Some((cut_point, _)) => Err(error!(
                InvalidInput,
                "{chonk}/{cut_point} has moved in {} since it was fetched here. Run `{} fetch \
                 {chonk}/{cut_point}` first, then fetch it from {rev}",
                asked.lock_path,
                asked.tree.names().command(),
                chonk = asked.chonk
            )),
        }
    }

    /// Fails when the listings do not have anything a query names.
    fn check_found(&self) -> Result<()> {
        for (query, parts) in &self.asked.queries {
            if !self.any_file_in(parts)? {
                return Err(error!(
                    NotFound,
                    "{} has nothing at {}/{}",
                    self.asked.lock_path,
                    self.asked.chonk,
                    query.within.as_str()
                ));
            }
        }
        Ok(())
    }

    /// Whether a listing has a file in any of `parts`, each a part of a cut point.
    fn any_file_in(&self, parts: &[(CutPoint, Part)]) -> Result<bool> {
        for (cut_point, part) in parts {
            let found = self.content_of(cut_point)?.is_some_and(|listing| {
                listing.files.keys().any(|relative| part.contains(relative))
            });
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The cut points that were fetched here at another listing than their lock line now names.
    /// A fetch from another commit does not move anything.
    fn moved(&self) -> BTreeSet<&CutPoint> {
        let asked = self.asked;
        asked
            .targets
            .iter()
            .filter(|(cut_point, target)| {
                let base = asked.index.bases.get(*cut_point);
                asked.rev.is_none() && base.is_some_and(|base| Some(*base) != target.base)
            })
            .map(|(cut_point, _)| cut_point)
            .collect()
    }

    /// Every file the fetch touches: those asked for, and those of a cut point that has moved
    /// that were fetched before.
    fn candidates(&self) -> Result<BTreeMap<ChonkPath, Candidate>> {
        let asked = self.asked;
        let moved = self.moved();
        let mut candidates: BTreeMap<ChonkPath, Candidate> = BTreeMap::new();
        for cut_point in asked.targets.keys() {
            if let Some(listing) = self.content_of(cut_point)? {
                self.add_listed(
                    cut_point,
                    listing,
                    moved.contains(cut_point),
                    &mut candidates,
                );
            }
        }
        if moved.is_empty() {
            return Ok(candidates);
        }
        // The files fetched from a cut point that has moved, and that its new listing does not
        // have. Which cut point a file belongs to is decided by every cut point of the lock file,
        // not only those this fetch touches, so that a file a regrouping moved into a new cut
        // point is not taken for one its old cut point dropped.
        let lock_cut_points: Vec<&CutPoint> = asked.cut_points.iter().collect();
        for path in asked.index.files.keys() {
            let owner = asked.index.owner(path, &lock_cut_points);
            if let Some(owner) = owner.filter(|owner| moved.contains(owner))
                && !candidates.contains_key(path)
            {
                let candidate = Candidate {
                    cut_point: owner,
                    new: None,
                    wanted: false,
                };
                candidates.insert(path.clone(), candidate);
            }
        }
        Ok(candidates)
    }

    /// Adds the files of `listing`, the content of `cut_point`, that were asked for, and when the
    /// cut point has `moved`, those that were fetched before.
    fn add_listed(
        &self,
        cut_point: &CutPoint,
        listing: &Listing,
        moved: bool,
        candidates: &mut BTreeMap<ChonkPath, Candidate>,
    ) {
        let asked = self.asked;
        let parts = asked.wanted.get(cut_point).map_or(&[][..], Vec::as_slice);
        for (relative, file) in &listing.files {
            let path = cut_point.file_path(relative);
            let is_wanted = parts.iter().any(|part| part.contains(relative));
            if is_wanted || (moved && asked.index.files.contains_key(&path)) {
                let candidate = Candidate {
                    cut_point: cut_point.clone(),
                    new: Some(*file),
                    wanted: is_wanted,
                };
                candidates.insert(path, candidate);
            }
        }
    }

    /// The hash the file at `path` had when it was last fetched, which says what a file nobody
    /// edited holds. That is in the listing of the deepest cut point above it that was fetched.
    ///
    /// When a regrouping has put the file in a deeper cut point that was never fetched, that
    /// listing may have moved on without it, and only the record of the file in the local index
    /// is left to say what it held.
    fn in_base(&self, path: &ChonkPath) -> Result<Option<Sha256Hash>> {
        let asked = self.asked;
        let fetched_owner = asked.index.owner(path, &[]);
        let lock_owner =
            CutPoint::deepest_above(path, |cut_point| asked.cut_points.contains(cut_point));
        let regrouped = match (&lock_owner, &fetched_owner) {
            (Some(CutPoint::Dir(lock)), Some(CutPoint::Dir(fetched))) => {
                lock != fetched && lock.is_within(fetched)
            }
            (Some(CutPoint::Dir(_)), Some(CutPoint::Root)) => true,
            _ => false,
        };
        if regrouped {
            return Ok(asked.index.files.get(path).map(|fetched| fetched.file.hash));
        }
        let Some(owner) = fetched_owner else {
            return Ok(None);
        };
        let (Some(base), Some(relative)) = (asked.index.bases.get(&owner), owner.relative(path))
        else {
            return Ok(None);
        };
        Ok(self
            .listing(base)?
            .files
            .get(&relative)
            .map(|file| file.hash))
    }
}

impl Plan {
    /// Decides what to do with the file at `path`, given what is on `disk` and `in_base`, the
    /// hash that the listing it was last fetched from names for it.
    ///
    /// A file is untouched when it holds what was fetched, and what was fetched is what the base
    /// names. Only an untouched file is replaced or removed. A file fetched from another commit
    /// holds what was fetched but not what the base names, so it counts as a local edit.
    fn decide(
        &mut self,
        path: ChonkPath,
        candidate: Candidate,
        disk: OnDisk,
        in_base: Option<Sha256Hash>,
    ) {
        let current = match disk {
            OnDisk::Missing => None,
            OnDisk::File(file) => Some(file),
            OnDisk::Other => {
                self.edits
                    .push((path, "something that is not a file is in its place"));
                return;
            }
        };
        let recorded = self.index.files.get(&path).map(|fetched| fetched.file.hash);
        let Candidate {
            cut_point,
            new,
            wanted,
        } = candidate;
        let untouched = current
            .is_some_and(|current| Some(current.hash) == recorded && Some(current.hash) == in_base);
        let download = |file| ToDownload {
            cut_point: cut_point.clone(),
            path: path.clone(),
            file,
        };
        match (new, current) {
            (Some(new), Some(current)) if new.hash == current.hash => self.keeps.push((path, new)),
            (None, None) => self.forget.push(path),
            (Some(file), None) if wanted => self.downloads.push(download(file)),
            (Some(_), None) => self.edits.push((path, "it was deleted here")),
            (None, Some(_)) if untouched => self.removals.push((cut_point, path)),
            (None, Some(_)) => self.edits.push((
                path,
                "it has local edits, and the lock file no longer has it",
            )),
            (Some(file), Some(_)) if untouched => self.downloads.push(download(file)),
            (Some(_), Some(_)) if recorded.is_none() => self
                .edits
                .push((path, "a file that was not fetched is in its place")),
            (Some(_), Some(_)) => self.edits.push((path, "it has local edits")),
        }
    }
}
