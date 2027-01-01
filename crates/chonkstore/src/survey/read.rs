//! The part of a survey that reads the listings the lock file names, to learn which files a
//! publish would take from them.

use std::collections::{BTreeMap, BTreeSet};

use super::{Seen, Start, Workspace};
use crate::cache::Wanted;
use crate::error::{Result, error};
use crate::model::{ChonkPath, CutPoint, ListedFile, Listing};

/// The listings of the lines of the lock file that a survey read, and which of those lines a
/// publish would rewrite or remove.
pub(super) struct Read {
    /// The listing of each line that was read, as the lock file names it now.
    pub(super) listings: BTreeMap<CutPoint, Listing>,
    /// The cut points whose lines a publish would rewrite or remove.
    pub(super) involved: BTreeSet<CutPoint>,
    /// Each file the cuts now group into another cut point than the one whose listing holds it,
    /// described for the message that refuses to move files in a part of a chonk.
    regrouped: Vec<String>,
}

impl Read {
    /// Reads the listing of each lock line a publish could change, from the cache or the store of
    /// `workspace`:
    ///
    /// - every line in scope that a file on disk or in the local index falls in,
    /// - every line a file on disk would now be grouped into,
    /// - every line whose files the cuts might move, even outside the path asked for, to find
    ///   out whether they do.
    ///
    /// A line in scope is involved. So is a line a file moves out of, and the line it moves into,
    /// which is read in a later round. Moving files is refused unless the survey covers the whole
    /// chonk.
    pub(super) fn new(
        start: &Start,
        disk: &BTreeMap<ChonkPath, Seen>,
        workspace: &Workspace<'_>,
    ) -> Result<Self> {
        let mut read = Self {
            listings: BTreeMap::new(),
            involved: BTreeSet::new(),
            regrouped: Vec::new(),
        };
        // Each round reads the lines the one before found. A file the cuts move goes into another
        // line, which must be read to write it anew, and whose own files the cuts may move into a
        // line not read yet, so the rounds go on until one does not find anything new.
        let mut wanted = first_wanted(start, disk);
        while !wanted.is_empty() {
            wanted = read.round(start, &wanted, workspace)?;
        }
        if !read.regrouped.is_empty() && !start.scope.is_whole() {
            let chonk = &start.chonk;
            return Err(error!(
                InvalidInput,
                "the `cut` of {chonk} has changed since it was published, so its files are grouped \
                 into other cut points ({}{}). Publish all of it at once, with `{} publish \
                 {chonk}`",
                read.regrouped
                    .first()
                    .map(String::as_str)
                    .unwrap_or_default(),
                if read.regrouped.len() > 1 {
                    ", …"
                } else {
                    ""
                },
                start.locations.names().command()
            ));
        }
        Ok(read)
    }

    /// Reads the listings of the cut points in `round`, and gives the cut points that have to be
    /// read in the next round: those a file of this round moves into that were not read yet.
    fn round(
        &mut self,
        start: &Start,
        round: &BTreeSet<CutPoint>,
        workspace: &Workspace<'_>,
    ) -> Result<BTreeSet<CutPoint>> {
        let chonk = &start.chonk;
        let asked = round
            .iter()
            .map(|cut_point| {
                let line =
                    start.old.lines.get(cut_point).ok_or_else(|| {
                        error!(Bug, "{chonk}/{cut_point} has no lock line to read")
                    })?;
                Ok(Wanted {
                    hash: line.listing,
                    what: format!("{chonk}/{cut_point}"),
                    lock: start.lock_shown.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let listings =
            workspace
                .cache
                .listings(workspace.store, &asked, start.locations.names())?;
        let mut more = BTreeSet::new();
        for (cut_point, asked) in round.iter().zip(&asked) {
            let listing = listings
                .get(&asked.hash)
                .ok_or_else(|| error!(Bug, "the listing of {chonk}/{cut_point} was not read"))?;
            if start.scope.has(cut_point) {
                self.involved.insert(cut_point.clone());
            }
            let moved_into = self.follow_moves(start, cut_point, listing);
            more.extend(
                moved_into
                    .into_iter()
                    .filter(|owner| !self.listings.contains_key(owner) && !round.contains(owner)),
            );
            self.listings.insert(cut_point.clone(), listing.clone());
        }
        Ok(more)
    }

    /// Notes each file of `listing`, the listing of `cut_point`, that the cuts now group into
    /// another cut point, and gives the cut points such files move into that have a lock line.
    /// Both ends of a move are involved.
    fn follow_moves(
        &mut self,
        start: &Start,
        cut_point: &CutPoint,
        listing: &Listing,
    ) -> BTreeSet<CutPoint> {
        let mut moved_into = BTreeSet::new();
        for relative in listing.files.keys() {
            let path = cut_point.file_path(relative);
            let owner = start.description.cuts.cut_point_of(&path);
            if owner == *cut_point || start.description.ignores(&path) {
                continue;
            }
            self.regrouped.push(format!(
                "{} moves from {cut_point} to {owner}",
                start.tree.shown(&start.chonk, &path)
            ));
            self.involved.insert(cut_point.clone());
            if start.old.lines.contains_key(&owner) {
                self.involved.insert(owner.clone());
                moved_into.insert(owner);
            }
        }
        moved_into
    }

    /// Every file of the involved cut points, by its path in the chonk, as the listings read have
    /// it.
    pub(super) fn before(&self) -> BTreeMap<ChonkPath, ListedFile> {
        self.involved
            .iter()
            .filter_map(|cut_point| Some((cut_point, self.listings.get(cut_point)?)))
            .flat_map(|(cut_point, listing)| {
                listing
                    .files
                    .iter()
                    .map(move |(relative, entry)| (cut_point.file_path(relative), *entry))
            })
            .collect()
    }
}

/// The cut points whose listings the first round reads, as [`Read::new`] lists them.
fn first_wanted(start: &Start, disk: &BTreeMap<ChonkPath, Seen>) -> BTreeSet<CutPoint> {
    let cuts = &start.description.cuts;
    let old = &start.old;
    let old_owner = |path: &ChonkPath| {
        CutPoint::deepest_above(path, |cut_point| old.lines.contains_key(cut_point))
    };
    let mut wanted: BTreeSet<CutPoint> = old
        .lines
        .keys()
        .filter(|cut_point| !cuts.keeps(cut_point))
        .cloned()
        .collect();
    wanted.extend(
        start
            .index
            .bases
            .keys()
            .filter(|cut_point| start.scope.has(cut_point) && old.lines.contains_key(*cut_point))
            .cloned(),
    );
    for path in start.index.files.keys().chain(disk.keys()) {
        if let Some(owner) = old_owner(path)
            && start.scope.has(&owner)
        {
            wanted.insert(owner);
        }
    }
    for path in disk.keys() {
        let owner = cuts.cut_point_of(path);
        if old.lines.contains_key(&owner) {
            wanted.insert(owner);
        }
    }
    wanted
}
