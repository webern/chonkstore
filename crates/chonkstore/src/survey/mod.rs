//! What publishing one chonk would do: the files it would add, change and delete, the listings and
//! lock file it would write, and the objects the store would need. A status command prints a
//! survey, and a publish carries one out.

mod read;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chonkstore_storage::{Digest, UploadCheck};

use self::read::Read;
use crate::cache::ListingCache;
use crate::error::{InContext, Result, error};
use crate::model::{
    ChonkName, ChonkPath, CutPoint, Day, Description, FileSet, ListedFile, Listing, Locations,
    LockFile, Query, Sha256Hash, Within, hash_files_with,
};
use crate::records::Records;
use crate::store::{Store, UploadChecker};
use crate::tree::{ChonkTree, Fetched, Found, LocalIndex, Modified, Walked, walk};

/// The worktree a survey looks at, the records of its chonks, and the store it compares the
/// worktree with.
#[derive(Clone, Copy)]
pub struct Workspace<'a> {
    /// The top of the worktree.
    pub repo: &'a Path,
    /// Where the worktree keeps its lock directory and its chonk tree.
    pub locations: &'a Locations,
    /// The descriptions and the lock lines of the chonks. A caller that keeps them in git, as
    /// the `chonkstore` command does, gives a [`GitRecords`](crate::GitRecords) of `repo` and
    /// `locations`.
    pub records: &'a dyn Records,
    /// The store the chonks are published to.
    pub store: &'a dyn Store,
    /// The listing cache of that store.
    pub cache: &'a ListingCache,
}

impl Workspace<'_> {
    /// The chonk tree of the worktree.
    #[must_use]
    pub fn tree(&self) -> ChonkTree {
        ChonkTree::new(self.repo, self.locations)
    }
}

/// A file of the chonk tree, as a survey found it.
#[derive(Clone, Debug)]
pub struct Seen {
    /// Its sha256 and size: as it was hashed now, or as the local index recorded them when its size
    /// and modification time are what the index recorded.
    pub entry: ListedFile,
    /// The checksum that the store of the survey verifies an upload of the file against, when the
    /// survey hashed the file and the store asks for a checksum.
    ///
    /// It is `None` for a file the local index vouched for, which was not read, and for every
    /// file when the store does not verify a checksum. A publish works the checksum out when the
    /// file has to be uploaded.
    pub check: Option<Digest>,
    /// Where it is on disk.
    pub file: PathBuf,
    /// When it was last modified, before it was hashed. `None` for a file modified before 1970,
    /// which the local index cannot record.
    pub modified: Option<Modified>,
}

/// What publishing one chonk, or a part of one, would do.
#[derive(Debug)]
pub struct Survey {
    /// The chonk.
    pub chonk: ChonkName,
    /// Whether the chonk has a description and no lock file yet.
    pub is_new: bool,
    /// The part of the chonk it covers.
    within: Within,
    /// The lock file as it is.
    pub old: LockFile,
    /// The lock file as a publish would write it.
    pub lock: LockFile,
    /// The new listing of every cut point the publish would write a line for, changed or not.
    pub listings: BTreeMap<CutPoint, Listing>,
    /// The cut points whose lines the publish would rewrite or remove.
    pub involved: BTreeSet<CutPoint>,
    /// The files the publish would add, by path in the chonk.
    pub added: Vec<ChonkPath>,
    /// The files whose bytes the publish would change.
    pub changed: Vec<ChonkPath>,
    /// The files the publish would delete.
    pub deleted: Vec<ChonkPath>,
    /// Every file on disk in the cut points the publish would write.
    pub disk: BTreeMap<ChonkPath, Seen>,
    /// The paths in the chonk of every file the involved cut points hold, in the listings the lock
    /// file names now.
    pub before: BTreeSet<ChonkPath>,
    /// The local index of the chonk, as it was read.
    pub index: LocalIndex,
    /// The store the local index was written with, when it records files and it was not this
    /// store: the identity of another store, or "more than one store". The hashes it records are
    /// then not taken to be in this store.
    pub other_store: Option<String>,
    /// The objects taken to be in the store: those a listing that was read names, since a listing
    /// is uploaded only after its objects, and those the local index records, when it was written
    /// with this store, since it records only files fetched from it or published to it.
    known: BTreeSet<Sha256Hash>,
    /// Temp files found in the chonk tree, left over unless a fetch or a publish is running.
    pub temps: Vec<PathBuf>,
}

/// The cut points a survey covers: those at or below the path asked for, and the one holding it.
struct Scope {
    query: Query,
    holder: Option<CutPoint>,
}

impl Scope {
    fn new(query: &Query, description: &Description, tree: &ChonkTree, index: &LocalIndex) -> Self {
        let cuts = &description.cuts;
        let holder = match &query.within {
            Within::Path(path) => {
                let is_file =
                    index.files.contains_key(path) || tree.file(&query.chonk, path).is_file();
                Some(if is_file {
                    cuts.cut_point_of(path)
                } else {
                    cuts.cut_point_of_dir(path)
                })
            }
            Within::Chonk | Within::Root => None,
        };
        Self {
            query: query.clone(),
            holder,
        }
    }

    fn has(&self, cut_point: &CutPoint) -> bool {
        self.query.covers(cut_point) || self.holder.as_ref() == Some(cut_point)
    }

    fn is_whole(&self) -> bool {
        self.query.within == Within::Chonk
    }
}

/// What a survey starts from: the description, lock file and local index of the chonk, and which
/// of its cut points the query covers.
struct Start {
    chonk: ChonkName,
    locations: Locations,
    /// The lock lines of the chonk, as a message names them.
    lock_shown: String,
    tree: ChonkTree,
    description: Description,
    is_new: bool,
    old: LockFile,
    index: LocalIndex,
    scope: Scope,
    /// The checksum the store verifies an upload against, which is computed for each file that is
    /// hashed.
    asked: UploadCheck,
}

/// The files added, changed and deleted between two sets of files, each by path in the chonk.
struct Differences {
    added: Vec<ChonkPath>,
    changed: Vec<ChonkPath>,
    deleted: Vec<ChonkPath>,
}

impl Survey {
    /// Surveys the part of a chonk `query` names, in the worktree of `workspace`.
    ///
    /// It goes in phases:
    ///
    /// 1. The description, the lock file and the local index are read.
    /// 2. The survey stops when the base of a cut point, the listing it was last fetched or
    ///    published at, is not what the lock file names: the chonk tree is then older than the
    ///    lock file, and publishing it would undo a change someone else made.
    /// 3. The files on disk are found, and those the local index cannot vouch for are hashed.
    /// 4. The listings of the lock lines a publish could change are read, following files that
    ///    the cuts now group into other cut points.
    /// 5. The new file set is worked out, and [`Description::group`] gives its listings.
    /// 6. The new lock file is written, refusing what a chonkstore cannot hold.
    /// 7. The files before and after are compared.
    ///
    /// A file whose size and modification time are what the local index recorded is taken to be
    /// unchanged. `rehash` hashes every file instead.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if the chonk does not have
    /// a description, or the store lacks a listing the lock file names.
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the chonk tree is
    /// older than the lock file, if the chonk tree holds what a chonkstore cannot, such as a
    /// symbolic link or two names that differ only in case, or if the cuts have changed and the
    /// query is not the whole chonk.
    ///
    /// Fails as the [`Store`] does when it cannot be reached, and with
    /// [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if a file cannot be read.
    pub fn new(workspace: &Workspace<'_>, query: &Query, rehash: bool) -> Result<Self> {
        let start = Start::new(workspace, query)?;
        start.check_bases()?;
        let (disk, temps) = start.look(rehash)?;
        let read = Read::new(&start, &disk, workspace)?;
        let before = read.before();
        let after = start.after(&before, &disk)?;
        let listings = start.description.group(&after);
        let lock = start.new_lock(&read.involved, &listings)?;
        let differences = Differences::new(&before, &after);
        let (other_store, known) = start.known(&read, &workspace.store.identity());

        Ok(Self {
            chonk: start.chonk,
            is_new: start.is_new,
            within: start.scope.query.within,
            old: start.old,
            lock,
            listings,
            involved: read.involved,
            added: differences.added,
            changed: differences.changed,
            deleted: differences.deleted,
            disk,
            before: before.into_keys().collect(),
            index: start.index,
            other_store,
            known,
            temps,
        })
    }

    /// The objects the new listings name that the store may lack, each with a file on disk that
    /// holds its bytes: every hash that is not taken to be in the store. A hash is taken to be
    /// there when a listing that was read names it, or when the local index records it and was
    /// written with this store.
    #[must_use]
    pub fn new_objects(&self) -> BTreeMap<Sha256Hash, &ChonkPath> {
        let mut objects = BTreeMap::new();
        for (path, seen) in &self.disk {
            if !self.known.contains(&seen.entry.hash) {
                objects.entry(seen.entry.hash).or_insert(path);
            }
        }
        objects
    }

    /// The listings of the lines that would change.
    pub fn new_listings(&self) -> impl Iterator<Item = &Listing> {
        self.listings.iter().filter_map(|(cut_point, listing)| {
            let old = self.old.lines.get(cut_point).map(|line| line.listing);
            (old != self.lock.lines.get(cut_point).map(|line| line.listing)).then_some(listing)
        })
    }

    /// Whether the files or the lock file would change.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.lock != self.old
            || !self.added.is_empty()
            || !self.changed.is_empty()
            || !self.deleted.is_empty()
    }

    /// Brings the local index up to what was published to the store whose identity is `store`:
    /// the base of each published cut point is its new listing, and each file on disk in it is
    /// recorded as it was hashed. A cut point with no file here does not keep a base, so it is
    /// still one that was never fetched.
    ///
    /// After a publish of the whole chonk, every file the index records is in `store`, so the index
    /// names it. After a publish of a part, the files outside it are where they were: the index
    /// keeps naming `store` if it did, and otherwise does not name a store.
    pub fn record_published(&mut self, tree: &ChonkTree, store: String) {
        let index = &mut self.index;
        for cut_point in self.involved.iter().chain(self.listings.keys()) {
            index.bases.remove(cut_point);
        }
        if self.within == Within::Chonk {
            // A file recorded but gone from disk was deleted here, and the publish has deleted it
            // from the lock file too, or it was never there.
            index
                .files
                .retain(|path, _| tree.file(&self.chonk, path).exists());
        }
        for path in self.before.iter().chain(self.disk.keys()) {
            index.files.remove(path);
        }
        for (path, seen) in &self.disk {
            if let Some(modified) = seen.modified {
                let fetched = Fetched {
                    file: seen.entry,
                    modified,
                };
                index.files.insert(path.clone(), fetched);
            }
        }
        for (cut_point, listing) in &self.listings {
            let here = listing
                .files
                .keys()
                .any(|relative| self.disk.contains_key(&cut_point.file_path(relative)));
            if here {
                index.bases.insert(cut_point.clone(), listing.hash());
            }
        }
        if self.within == Within::Chonk || index.store.as_ref() == Some(&store) {
            index.store = Some(store);
        } else {
            index.store = None;
        }
    }
}

impl Start {
    /// Reads the description of the chonk, which it must have, its lock lines, or none for a new
    /// chonk, and its local index.
    fn new(workspace: &Workspace<'_>, query: &Query) -> Result<Self> {
        let records = workspace.records;
        let chonk = query.chonk.clone();
        let tree = workspace.tree();
        let description = records.description(&chonk)?.ok_or_else(|| {
            error!(
                NotFound,
                "the chonk {chonk} has no description. Write {} to say what it is, where it came \
                 from and where it is cut, with `about`, `source` and `cut`, before publishing it",
                records.description_shown(&chonk)
            )
        })?;
        let old = records.lines(&chonk, None)?;
        let is_new = old.is_none();
        let old = old.unwrap_or_default();
        let index = tree.load_index(&chonk)?;
        let scope = Scope::new(query, &description, &tree, &index);
        Ok(Self {
            lock_shown: records.lines_shown(&chonk),
            chonk,
            locations: workspace.locations.clone(),
            tree,
            description,
            is_new,
            old,
            index,
            scope,
            asked: workspace.store.upload_check(),
        })
    }

    /// Stops when a cut point in scope was fetched or published at a listing that is not the one
    /// its lock line names.
    fn check_bases(&self) -> Result<()> {
        let chonk = &self.chonk;
        let moved: Vec<String> = self
            .index
            .bases
            .iter()
            .filter(|(cut_point, base)| {
                self.scope.has(cut_point)
                    && self.old.lines.get(*cut_point).map(|line| line.listing) != Some(**base)
            })
            .map(|(cut_point, _)| format!("{chonk}/{cut_point}"))
            .collect();
        if moved.is_empty() {
            return Ok(());
        }
        Err(error!(
            InvalidInput,
            "{} has moved since these were fetched here, so the chonk tree is older than it: {}. \
             Bring them up to date with `{} fetch {}`, which leaves local edits alone, then try \
             again",
            self.lock_shown,
            moved.join(", "),
            self.locations.names().command(),
            moved.join(" ")
        ))
    }

    /// The files on disk in the cut points in scope, and the temp files left anywhere in the
    /// chonk.
    fn look(&self, rehash: bool) -> Result<(BTreeMap<ChonkPath, Seen>, Vec<PathBuf>)> {
        let chonk = &self.chonk;
        let dir = self.tree.chonk_dir(chonk);
        let shown = self.tree.chonk_shown(chonk);
        let walked = if dir.is_dir() {
            walk(&dir, &self.description.ignore, self.tree.names())
                .in_context(|| format!("in {shown}"))?
        } else {
            Walked::default()
        };
        let cuts = &self.description.cuts;
        let found = walked
            .files
            .into_iter()
            .filter(|found| self.scope.has(&cuts.cut_point_of(&found.path)));
        let disk = self.hash_found(found, rehash)?;
        Ok((disk, walked.temps))
    }

    /// The hash and size of each file found on disk.
    ///
    /// A file whose size and modification time are what the local index recorded takes the
    /// recorded hash, unless `rehash`. The others are hashed on as many threads as there are
    /// cores.
    fn hash_found(
        &self,
        found: impl Iterator<Item = Found>,
        rehash: bool,
    ) -> Result<BTreeMap<ChonkPath, Seen>> {
        let mut seen = BTreeMap::new();
        let mut to_hash = Vec::new();
        for Found {
            path,
            disk: file,
            metadata,
        } in found
        {
            let modified = Modified::of(&metadata).ok();
            match self.index.files.get(&path) {
                Some(fetched) if !rehash && fetched.matches(&metadata) => {
                    let found = Seen {
                        entry: fetched.file,
                        check: None,
                        file,
                        modified,
                    };
                    seen.insert(path, found);
                }
                _ => to_hash.push((path, file, modified)),
            }
        }
        let paths: Vec<PathBuf> = to_hash.iter().map(|(_, file, _)| file.clone()).collect();
        let entries = hash_files_with(&paths, || UploadChecker::new(self.asked));
        for ((path, file, modified), entry) in to_hash.into_iter().zip(entries) {
            let entry = entry.map_err(|e| {
                let shown = self.tree.shown(&self.chonk, &path);
                error!(Unavailable, source = e, "hashing {shown}")
            })?;
            let found = Seen {
                entry: ListedFile {
                    hash: entry.hash,
                    size: entry.size,
                },
                check: entry.checksum,
                file,
                modified,
            };
            seen.insert(path, found);
        }
        Ok(seen)
    }

    /// The files of the involved cut points as a publish would leave them: each on disk as it is
    /// there, each fetched and then deleted here left out, and each never fetched carried over as
    /// `before` has it.
    fn after(
        &self,
        before: &BTreeMap<ChonkPath, ListedFile>,
        disk: &BTreeMap<ChonkPath, Seen>,
    ) -> Result<FileSet<ListedFile>> {
        let mut after: BTreeMap<ChonkPath, ListedFile> = BTreeMap::new();
        for (path, entry) in before {
            if self.description.ignores(path) {
                continue;
            }
            match disk.get(path) {
                Some(seen) => {
                    after.insert(path.clone(), seen.entry);
                }
                // Fetched, then deleted here.
                None if self.index.files.contains_key(path) => {}
                // Never fetched, so carried over as it is.
                None => {
                    after.insert(path.clone(), *entry);
                }
            }
        }
        for (path, seen) in disk {
            after.insert(path.clone(), seen.entry);
        }
        FileSet::new(after).in_context(|| format!("in {}", self.tree.chonk_shown(&self.chonk)))
    }

    /// The lock file with a line for each of `listings`, dated today when it changes, and without
    /// the involved lines that have no listing now.
    fn new_lock(
        &self,
        involved: &BTreeSet<CutPoint>,
        listings: &BTreeMap<CutPoint, Listing>,
    ) -> Result<LockFile> {
        let today = Day::today()?;
        let mut lock = self.old.clone();
        for cut_point in involved {
            if !listings.contains_key(cut_point) {
                lock.lines.remove(cut_point);
            }
        }
        for (cut_point, listing) in listings {
            lock.record(cut_point.clone(), listing, today);
        }
        // Files are checked against each other only within the cut points involved, so two cut
        // points whose names differ only in case are caught here.
        let mut cases: BTreeMap<String, &CutPoint> = BTreeMap::new();
        for cut_point in lock.lines.keys() {
            if let Some(other) = cases.insert(cut_point.as_str().to_lowercase(), cut_point) {
                return Err(error!(
                    InvalidInput,
                    "in {}: {other} and {cut_point} differ only in case, and a Mac cannot hold both",
                    self.tree.chonk_shown(&self.chonk)
                ));
            }
        }
        Ok(lock)
    }

    /// The other store the local index was written with, if it was, and the objects taken to be
    /// in the store whose identity is `store`, as [`Survey`] describes both.
    fn known(&self, read: &Read, store: &str) -> (Option<String>, BTreeSet<Sha256Hash>) {
        let index = &self.index;
        let other_store =
            (index.store.as_deref() != Some(store) && !index.files.is_empty()).then(|| {
                index
                    .store
                    .clone()
                    .unwrap_or_else(|| "more than one store".to_owned())
            });
        let mut known: BTreeSet<Sha256Hash> = read
            .listings
            .values()
            .flat_map(|listing| listing.files.values().map(|entry| entry.hash))
            .collect();
        if other_store.is_none() {
            known.extend(index.files.values().map(|fetched| fetched.file.hash));
        }
        (other_store, known)
    }
}

impl Differences {
    /// The files added, changed and deleted between `before` and `after`.
    fn new(before: &BTreeMap<ChonkPath, ListedFile>, after: &FileSet<ListedFile>) -> Self {
        let mut added = Vec::new();
        let mut changed = Vec::new();
        for (path, entry) in after.files() {
            match before.get(path) {
                None => added.push(path.clone()),
                Some(old) if old.hash != entry.hash => changed.push(path.clone()),
                Some(_) => {}
            }
        }
        let deleted = before
            .keys()
            .filter(|path| !after.files().contains_key(*path))
            .cloned()
            .collect();
        Self {
            added,
            changed,
            deleted,
        }
    }
}

/// The chonks a command about `path` is about: the one it names, or with no path every chonk that
/// has a description, lock lines, files in the chonk tree or a local index.
///
/// # Errors
///
/// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `path` is not a path
/// that [`Query::parse`] accepts, or if a file or directory is named for something that cannot be
/// a chonk. Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if a directory
/// cannot be read, and as the [`Records`] of `workspace` do when they cannot be read.
pub fn queries(workspace: &Workspace<'_>, path: Option<&str>) -> Result<Vec<Query>> {
    if let Some(path) = path
        && let Some(query) = Query::parse(path, workspace.locations)?
    {
        return Ok(vec![query]);
    }
    let (records, tree) = (workspace.records, workspace.tree());
    let mut chonks: BTreeSet<ChonkName> = records.chonks(None)?.into_iter().collect();
    chonks.extend(records.described()?);
    let mut names: BTreeSet<String> = file_names(&tree.state_dir())?
        .iter()
        .filter_map(|name| name.strip_suffix(".index"))
        .map(str::to_owned)
        .collect();
    for name in file_names(tree.root())? {
        if !name.starts_with('.') && tree.root().join(&name).is_dir() {
            names.insert(name);
        }
    }
    for name in &names {
        chonks.insert(ChonkName::new(name)?);
    }
    Ok(chonks
        .into_iter()
        .map(|chonk| Query {
            chonk,
            within: Within::Chonk,
        })
        .collect())
}

/// The names in the directory `dir`, none when it is missing.
fn file_names(dir: &Path) -> Result<Vec<String>> {
    let unread = |e: io::Error| error!(Unavailable, source = e, "reading {}", dir.display());
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<_>>()
            .map_err(unread),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(unread(error)),
    }
}

#[cfg(test)]
mod test;
