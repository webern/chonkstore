//! Publishing: uploading what changed in the chonk tree, then rewriting the lock files to name it.

#[cfg(test)]
mod test;

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use chonkstore_storage::{Digest, UploadCheck};

use super::{BATCH, Progress, count};
use crate::error::{InContext, Result, error};
use crate::model::{
    Checksum, ChonkName, ChonkPath, Key, Kind, Listing, Sha256Hash, hash_reader_with,
};
use crate::repo::git;
use crate::store::{Store, Upload, UploadChecker};
use crate::survey::{Survey, Workspace, queries};
use crate::tree::{ChonkTree, write_atomically};

/// What a [`publish`] did. Its `Display` is a line for each chonk, and then what to commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishReport {
    /// Each chonk that was looked at, when anything was published. It is empty when there was
    /// nothing to publish, and then nothing was uploaded or written.
    pub chonks: Vec<PublishedChonk>,
    /// The lock files that were rewritten, relative to the top of the repository.
    pub rewritten: Vec<String>,
    /// The lock files that were rewritten, and the descriptions of their chonks, that git reports
    /// as changed or untracked, relative to the top of the repository. They are to be committed
    /// with the change that needs the data. Outside a git repository, every one is named.
    pub to_commit: Vec<String>,
}

/// What publishing did to one chonk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedChonk {
    /// The chonk.
    pub chonk: ChonkName,
    /// How many files were added.
    pub added: u64,
    /// How many files had their bytes changed.
    pub changed: u64,
    /// How many files were deleted.
    pub deleted: u64,
}

impl fmt::Display for PublishReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.chonks.is_empty() {
            return writeln!(f, "nothing to publish");
        }
        for published in &self.chonks {
            writeln!(
                f,
                "{}: {} added, {} changed, {} deleted",
                published.chonk, published.added, published.changed, published.deleted
            )?;
        }
        if self.rewritten.is_empty() {
            writeln!(f, "the lock files are unchanged")
        } else if self.to_commit.is_empty() {
            writeln!(
                f,
                "published; the lock files are as committed, so there is nothing to commit"
            )
        } else {
            writeln!(
                f,
                "published; commit the lock files with the change that needs them:\n  git add {}",
                self.to_commit.join(" ")
            )
        }
    }
}

/// Publishes `path`, a chonk or a part of one, or every chonk when there is no path, from the
/// chonk tree of `workspace`. It holds the lock of the worktree while it runs.
///
/// A path selects whole cut points: those at or below it, and the one it is in. `rehash` hashes
/// every file, where otherwise a file whose size and modification time are what the local index
/// recorded is taken to be unchanged.
///
/// It goes in order:
///
/// 1. A [`Survey`] of each chonk works out the new files of every cut point that is fetched or
///    new.
/// 2. The objects the store lacks are uploaded.
/// 3. The new listings are uploaded.
/// 4. The lock files and the local indexes are rewritten.
///
/// A failure before the lock files are rewritten leaves them as they were, byte for byte, and the
/// local indexes too. What was uploaded stays in the store, where it does no harm, and is not
/// uploaded again by the next publish. Publishing what is already published does not rewrite
/// anything.
///
/// It does not commit. The report names the files to commit.
///
/// `progress` is told how much there is to upload before it starts, and how far it has got after
/// each batch when there is more than one.
///
/// # Errors
///
/// Fails as [`queries`] and [`Survey::new`] do. Fails as the [`Store`] does when it cannot be
/// reached, and with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if an object or a
/// listing could not be uploaded, if a file changed while it was being published, if another
/// chonkstore holds the lock of the worktree, or if a lock file or a local index cannot be
/// written.
pub fn publish(
    workspace: &Workspace<'_>,
    path: Option<&str>,
    rehash: bool,
    progress: &mut dyn FnMut(&Progress),
) -> Result<PublishReport> {
    let (repo, store) = (workspace.repo, workspace.store);
    let tree = workspace.tree();
    let _lock = tree.lock()?;

    let mut surveys = queries(repo, workspace.locations, path)?
        .iter()
        .map(|query| Survey::new(workspace, query, rehash))
        .collect::<Result<Vec<_>>>()?;
    // A temp file is left over from a chonkstore that was interrupted, since this one holds the
    // lock of the worktree and no other can be writing.
    for temp in surveys.iter().flat_map(|survey| &survey.temps) {
        let _ = fs::remove_file(temp);
    }
    let mut report = PublishReport {
        chonks: Vec::new(),
        rewritten: Vec::new(),
        to_commit: Vec::new(),
    };
    if !surveys.iter().any(Survey::has_changes) {
        return Ok(report);
    }

    upload_objects(&surveys, &tree, store, progress)?;
    upload_listings(&surveys, workspace)?;

    let mut written = Vec::new();
    for survey in &mut surveys {
        let lock_path = workspace.locations.lock_path(&survey.chonk);
        if survey.lock != survey.old {
            write_atomically(
                &repo.join(&lock_path),
                &survey.lock.to_bytes(),
                tree.names(),
            )?;
            report.rewritten.push(lock_path.clone());
            written.push(lock_path);
            written.push(workspace.locations.description_path(&survey.chonk));
        }
        survey.record_published(&tree, store.identity());
        tree.save_index(&survey.chonk, &survey.index)?;
        report.chonks.push(PublishedChonk {
            chonk: survey.chonk.clone(),
            added: survey.added.len() as u64,
            changed: survey.changed.len() as u64,
            deleted: survey.deleted.len() as u64,
        });
    }
    report.to_commit = not_committed(repo, written);
    Ok(report)
}

/// Those of `paths`, relative to the repository at `repo`, that git reports as changed or
/// untracked, in order. Where git cannot say, as outside a repository, every path is kept.
fn not_committed(repo: &Path, paths: Vec<String>) -> Vec<String> {
    let status = |path: &str| {
        git(
            repo,
            &[
                "--literal-pathspecs",
                "status",
                "--porcelain",
                "--untracked-files=normal",
                "--",
                path,
            ],
        )
    };
    paths
        .into_iter()
        .filter(|path| status(path).map_or(true, |status| !status.is_empty()))
        .collect()
}

/// The objects to upload, and what a person is told about them.
#[derive(Default)]
struct ObjectUploads {
    requests: Vec<Upload>,
    /// The file each request reads, as a message shows it, in the order of the requests.
    shown: Vec<String>,
    /// The size of all of them.
    bytes: u64,
}

impl ObjectUploads {
    /// Asks `store` which of the objects the surveys need it lacks, and makes a request for each,
    /// from one file on disk that holds its bytes.
    fn new(surveys: &[Survey], tree: &ChonkTree, store: &dyn Store) -> Result<Self> {
        // One file on disk for each object, wherever in the surveys it is.
        let mut sources: BTreeMap<Sha256Hash, (&Survey, &ChonkPath)> = BTreeMap::new();
        let new_objects = surveys.iter().flat_map(|survey| {
            let objects = survey.new_objects().into_iter();
            objects.map(move |(hash, path)| (hash, (survey, path)))
        });
        for (hash, source) in new_objects {
            sources.entry(hash).or_insert(source);
        }
        let keys: Vec<Key> = sources
            .keys()
            .map(|hash| Key {
                kind: Kind::Object,
                hash: *hash,
            })
            .collect();
        let present = store
            .exists(&keys)
            .in_context(|| "asking the store which objects it has")?;
        let asked = store.upload_check();
        let mut uploads = Self::default();
        for (hash, (survey, path)) in &sources {
            let key = Key {
                kind: Kind::Object,
                hash: *hash,
            };
            if present.contains(&key) {
                continue;
            }
            let shown = tree.shown(&survey.chonk, path);
            let seen = survey
                .disk
                .get(*path)
                .ok_or_else(|| error!(Bug, "{shown} was not found"))?;
            let check = match &seen.check {
                Some(check) => Some(check.clone()),
                None => check_of(asked, &seen.file, key.hash, &shown)?,
            };
            uploads.bytes += seen.entry.size;
            uploads.shown.push(shown);
            uploads.requests.push(Upload {
                key,
                source: seen.file.clone(),
                check,
            });
        }
        Ok(uploads)
    }
}

/// Uploads the objects the surveys need that the store lacks. Every upload is tried, and any that
/// failed are named in the error.
fn upload_objects(
    surveys: &[Survey],
    tree: &ChonkTree,
    store: &dyn Store,
    progress: &mut dyn FnMut(&Progress),
) -> Result<()> {
    let uploads = ObjectUploads::new(surveys, tree, store)?;
    let requests = &uploads.requests;
    if requests.is_empty() {
        return Ok(());
    }
    progress(&Progress::Uploading {
        objects: requests.len() as u64,
        bytes: uploads.bytes,
    });
    let mut failures = Vec::new();
    let mut done = 0;
    for (batch, shown) in requests.chunks(BATCH).zip(uploads.shown.chunks(BATCH)) {
        let outcomes = store.upload(batch).in_context(|| {
            "uploading to the store, so nothing was published and the lock files are as they were"
        })?;
        let failed = shown.iter().zip(outcomes).filter_map(|(shown, outcome)| {
            let error = outcome.err()?;
            Some(format!("{shown}: {error}"))
        });
        failures.extend(failed);
        done += batch.len();
        if requests.len() > BATCH {
            progress(&Progress::Transferred {
                done: done as u64,
                of: requests.len() as u64,
            });
        }
    }
    if failures.is_empty() {
        return Ok(());
    }
    Err(error!(
        Unavailable,
        "{} could not be uploaded, so nothing was published and the lock files are as they were. \
         Run the same publish again to retry; what was uploaded is not uploaded again:\n  {}",
        count(failures.len() as u64, "file"),
        failures.join("\n  ")
    ))
}

/// The check that a store which asked for `asked` verifies an upload of the file at `disk`
/// against. The survey did not read the file, because the local index said it has the sha256
/// `hash`. `shown` is the file as a message shows it.
///
/// A store that does not verify a checksum, or verifies the sha256, has its answer without a
/// read. For any other the file is read, only for this, and refused if it is not what the index
/// said.
fn check_of(
    asked: UploadCheck,
    disk: &Path,
    hash: Sha256Hash,
    shown: &str,
) -> Result<Option<Digest>> {
    let checker = UploadChecker::new(asked);
    if !checker.reads() {
        return Ok(checker.finish(&hash));
    }
    let entry = File::open(disk)
        .and_then(|file| hash_reader_with(file, checker))
        .map_err(|e| error!(Unavailable, source = e, "reading {shown}"))?;
    if entry.hash != hash {
        return Err(error!(
            Unavailable,
            "{shown} changed while it was being published; publish again"
        ));
    }
    Ok(entry.checksum)
}

/// Uploads the listing of every lock line that changes, through temp files in the record
/// directory of the chonk tree, and keeps each in the listing cache.
fn upload_listings(surveys: &[Survey], workspace: &Workspace<'_>) -> Result<()> {
    let tree = workspace.tree();
    let dir = tree.state_dir();
    fs::create_dir_all(&dir)
        .map_err(|e| error!(Unavailable, source = e, "creating {}", dir.display()))?;
    let listings: BTreeMap<Sha256Hash, &Listing> = surveys
        .iter()
        .flat_map(Survey::new_listings)
        .map(|listing| (listing.hash(), listing))
        .collect();
    let mut written = Vec::new();
    let outcome = send_listings(&tree, &listings, workspace.store, &mut written);
    for temp in written {
        let _ = fs::remove_file(temp);
    }
    outcome?;
    for listing in listings.values() {
        // The cache only saves a download, so a failure to fill it is no failure of the publish.
        let _ = workspace.cache.put(listing);
    }
    Ok(())
}

/// Writes each of `listings` to a temp file in the record directory of `tree`, whose path is added
/// to `written` so that the caller can remove it, and uploads them all to `store`.
fn send_listings(
    tree: &ChonkTree,
    listings: &BTreeMap<Sha256Hash, &Listing>,
    store: &dyn Store,
    written: &mut Vec<PathBuf>,
) -> Result<()> {
    let asked = store.upload_check();
    let mut requests = Vec::new();
    for (hash, listing) in listings {
        let bytes = listing.to_bytes();
        let source = tree.names().temp_path(&tree.state_dir().join("listing"));
        written.push(source.clone());
        fs::write(&source, &bytes)
            .map_err(|e| error!(Unavailable, source = e, "writing {}", source.display()))?;
        requests.push(Upload {
            key: Key {
                kind: Kind::Listing,
                hash: *hash,
            },
            source,
            check: UploadChecker::of_bytes(asked, &bytes, hash),
        });
    }
    let outcomes = store.upload(&requests).in_context(|| {
        "uploading the listings to the store, so nothing was published and the lock files are as \
         they were"
    })?;
    let failures: Vec<String> = requests
        .iter()
        .zip(outcomes)
        .filter_map(|(request, outcome)| {
            let error = outcome.err()?;
            Some(format!("the listing {}: {error}", request.key.hash))
        })
        .collect();
    if failures.is_empty() {
        return Ok(());
    }
    Err(error!(
        Unavailable,
        "{} could not be uploaded, so nothing was published and the lock files are as they were. \
         Run the same publish again to retry:\n  {}",
        count(failures.len() as u64, "listing"),
        failures.join("\n  ")
    ))
}
