//! Copying a store: putting into one store everything another holds that it lacks.
//!
//! A store is append-only, and each thing in it is named by the sha256 of its bytes. So a copy
//! never overwrites, copying twice does what copying once does, and a copy that stopped half way
//! is finished by running it again.
//!
//! A copy works out a [`Plan`], which is what the destination lacks, and carries it out in
//! batches through a [`Target`], which is the destination and the way into it:
//!
//! - [`Directory`] is a directory laid out as a store, which each thing is downloaded straight
//!   into. A backup copies into one.
//! - [`Staged`] is any store. Each batch is downloaded into a staging directory, uploaded from
//!   there, and removed, so the disk never holds more than a batch.
//!
//! Either way the bytes of each thing are checked against the sha256 that names it before they
//! reach the destination.

mod between;
mod directory;
mod staged;
#[cfg(test)]
mod test;

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

pub use self::between::{CopyRoute, copy_between};
pub(super) use self::directory::Directory;
use self::staged::Staged;
use super::{BATCH, Progress, count, counts, human_bytes};
use crate::error::{InContext, Result, error};
use crate::model::{Key, Kind, Prefix};
use crate::store::{Store, Stored, TransferError, Uploaded};

/// How many bytes a copy hands to the stores at a time, at most, unless one thing alone is
/// larger. It is what a copy through a staging directory needs of the disk.
const BATCH_BYTES: u64 = 1 << 30;

/// What a copy added to its destination.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Copied {
    /// How many data objects were added, not counting listings.
    pub objects: u64,
    /// How many listings were added.
    pub listings: u64,
    /// The size of both in bytes.
    pub bytes: u64,
}

/// What a [`copy_store`], a [`copy_into_directory`] or a [`copy_between`] did. Its `Display` says what was added and
/// names each failure.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "a copy that could not copy everything says so only in its report; see `result`"]
pub struct CopyReport {
    /// What was added to the destination.
    pub copied: Copied,
    /// Each transfer that failed, and each thing the destination holds at another size than the
    /// source does. When there is any, the copy is not complete.
    pub failures: Vec<String>,
}

impl CopyReport {
    /// Nothing, or the error that says the copy is not complete.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the report has
    /// failures. The message does not name them: the text of the report does.
    pub fn result(&self) -> Result<()> {
        if self.failures.is_empty() {
            return Ok(());
        }
        Err(error!(
            Unavailable,
            "the copy is not complete. What was copied stays; run it again to copy the rest"
        ))
    }
}

impl fmt::Display for CopyReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "added {}, {}",
            counts(self.copied.objects, self.copied.listings),
            human_bytes(self.copied.bytes)
        )?;
        for failure in &self.failures {
            writeln!(f, "failed: {failure}")?;
        }
        Ok(())
    }
}

/// Copies into `destination` everything in `source` that it lacks: every object and every
/// listing the source has ever been given, whether or not a lock file names it.
///
/// It is how a bucket is restored from a backup directory, and how a store is moved to another
/// bucket. Nothing in the destination is overwritten or removed, so a copy can be run again, and
/// a copy into a store that already holds other things adds to them.
///
/// The bytes go through `staging`, a directory on this machine, which is created if it is
/// missing. A batch is downloaded into it, each file is checked against the sha256 that names
/// it, the batch is uploaded, and its files are removed. A batch is at most 500 things and at
/// most a gibibyte, unless one thing alone is larger, so that is the room `staging` needs.
///
/// The destination never has a listing whose objects it lacks: objects are copied first, and
/// listings only when every object was.
///
/// A transfer that fails is named in the report, and the copy goes on with the rest. What was
/// copied stays, so running it again copies only what is still missing.
///
/// `progress` is told how much there is to copy before it starts, and how far it has got after
/// each batch when there is more than one.
///
/// # Errors
///
/// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `destination` is
/// `source` itself. Fails as the [`Store`]s do when one cannot be listed or a whole batch failed,
/// and with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if `staging` cannot be
/// written.
///
/// A thing that could not be copied is not an error here: it is in the report, and
/// [`CopyReport::result`] makes it one.
///
/// # Examples
///
/// ```
/// use chonkstore::{LocalStore, copy_store};
///
/// let dir = tempfile::tempdir()?;
/// let backup = LocalStore::new(dir.path().join("backup"));
/// let restored = LocalStore::new(dir.path().join("restored"));
///
/// let report = copy_store(&backup, &restored, &dir.path().join("staging"), &mut |_| {})?;
/// report.result()?;
/// assert_eq!(report.to_string(), "added 0 objects and 0 listings, 0 B\n");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn copy_store(
    source: &dyn Store,
    destination: &dyn Store,
    staging: &Path,
    progress: &mut dyn FnMut(&Progress),
) -> Result<CopyReport> {
    let target = Staged::new(source, destination, staging)?;
    copy_to(source, &target, progress)
}

/// Makes `directory` a copy of `source`, as [`copy_store`] does into the
/// [`LocalStore`](crate::LocalStore) of that directory, without a staging directory: each thing
/// is downloaded straight into the directory, checked there, and put in place.
///
/// The directory is created if it is missing. Temp files that a stopped copy left in it are
/// removed first, so nothing else may write into the directory while this runs, and two copies
/// into one directory cannot run at once: the second fails.
///
/// This is the whole of the data of a [`backup`](crate::backup), without the snapshot and the
/// log line.
///
/// # Errors
///
/// Fails as [`copy_store`] does, and with
/// [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if another copy holds the directory
/// or the directory cannot be written.
pub fn copy_into_directory(
    source: &dyn Store,
    directory: &Path,
    progress: &mut dyn FnMut(&Progress),
) -> Result<CopyReport> {
    let target = Directory::open(directory, source)?;
    copy_to(source, &target, progress)
}

/// Copies what `target` lacks of `source`, telling `progress` what there is to copy first.
fn copy_to(
    source: &dyn Store,
    target: &dyn Target,
    progress: &mut dyn FnMut(&Progress),
) -> Result<CopyReport> {
    let plan = Plan::new(source, target)?;
    progress(&Progress::Copying {
        objects: plan.objects.len() as u64,
        listings: plan.listings.len() as u64,
        bytes: plan.bytes(),
        from: source.identity(),
        to: target.store().identity(),
        objects_there: plan.objects_there,
        listings_there: plan.listings_there,
    });
    plan.carry_out(source, target, progress)
}

/// The destination of a copy, and the way the bytes get into it.
pub(super) trait Target {
    /// The store that is copied into.
    fn store(&self) -> &dyn Store;

    /// `key` in the destination, as a message names it.
    fn shown(&self, key: &Key) -> String;

    /// Copies each of `batch` from `source` into the destination, checking its bytes against
    /// the sha256 that names it on the way. One outcome per thing, in order.
    ///
    /// The outer error is a failure of the whole batch, as a [`Store`] gives it.
    fn take(
        &self,
        source: &dyn Store,
        batch: &[Stored],
    ) -> Result<Vec<Result<Uploaded, TransferError>>>;
}

/// What a destination lacks of a source, which is what a copy has to do.
pub(super) struct Plan {
    /// The data objects to copy.
    pub(super) objects: Vec<Stored>,
    /// The listings to copy.
    pub(super) listings: Vec<Stored>,
    /// How many data objects of the source the destination has already.
    pub(super) objects_there: u64,
    /// How many listings of the source the destination has already.
    pub(super) listings_there: u64,
    /// Each thing the destination has at another size than the source does.
    failures: Vec<String>,
}

impl Plan {
    /// Lists `source` and the store of `target`, and works out what the second lacks.
    ///
    /// The listings of the source are listed before its objects. A publish uploads the objects of
    /// a listing before the listing, so every object of a listing seen here is in the list of
    /// objects, even while a publish into the source runs.
    ///
    /// Something the destination has at a size other than that of the source is a failure that
    /// names it, and it is never overwritten.
    pub(super) fn new(source: &dyn Store, target: &dyn Target) -> Result<Self> {
        let all = |kind| Prefix { kind, shard: None };
        let listed = |kind| {
            let from = source.identity();
            source
                .list(all(kind))
                .in_context(|| format!("listing {from}"))
        };
        let listings = listed(Kind::Listing)?;
        let objects = listed(Kind::Object)?;
        let mut there: BTreeMap<Key, u64> = BTreeMap::new();
        for kind in [Kind::Object, Kind::Listing] {
            let to = target.store();
            let stored = to
                .list(all(kind))
                .in_context(|| format!("listing {}", to.identity()))?;
            there.extend(stored.into_iter().map(|stored| (stored.key, stored.size)));
        }
        let mut plan = Self {
            objects: Vec::new(),
            listings: Vec::new(),
            objects_there: 0,
            listings_there: 0,
            failures: Vec::new(),
        };
        let from = source.identity();
        for item in objects.iter().chain(&listings) {
            match there.get(&item.key) {
                None => plan.lacks(*item),
                Some(size) if *size == item.size => plan.has(item.key.kind),
                Some(size) => plan.failures.push(damaged(target, item, *size, &from)),
            }
        }
        Ok(plan)
    }

    /// Notes that the destination lacks `item`.
    fn lacks(&mut self, item: Stored) {
        match item.key.kind {
            Kind::Object => self.objects.push(item),
            Kind::Listing => self.listings.push(item),
        }
    }

    /// Notes that the destination has a thing of `kind` that the source has.
    fn has(&mut self, kind: Kind) {
        match kind {
            Kind::Object => self.objects_there += 1,
            Kind::Listing => self.listings_there += 1,
        }
    }

    /// The size in bytes of everything there is to copy.
    pub(super) fn bytes(&self) -> u64 {
        let both = self.objects.iter().chain(&self.listings);
        both.map(|stored| stored.size).sum()
    }

    /// Copies what the plan names from `source` into `target`, in batches, and reports what was
    /// added and what failed.
    ///
    /// Objects are copied first, and listings only when every object was, so the destination
    /// never has a listing whose objects it lacks.
    ///
    /// # Errors
    ///
    /// Fails when a whole batch failed, which stops the copy.
    pub(super) fn carry_out(
        self,
        source: &dyn Store,
        target: &dyn Target,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<CopyReport> {
        let of = (self.objects.len() + self.listings.len()) as u64;
        let mut run = Run {
            source,
            target,
            copied: Copied::default(),
            failures: self.failures,
            done: 0,
            of,
            many: batches(&self.objects).len() > 1 || batches(&self.listings).len() > 1,
        };
        run.transfer(&self.objects, progress)?;
        if run.failures.is_empty() {
            run.transfer(&self.listings, progress)?;
        } else if !self.listings.is_empty() {
            run.failures.push(format!(
                "{} not copied, because an object failed and a listing must not be here without \
                 its objects",
                count(self.listings.len() as u64, "listing")
            ));
        }
        Ok(CopyReport {
            copied: run.copied,
            failures: run.failures,
        })
    }
}

/// The failure that names `item`, which the destination of `target` has at `size` bytes and the
/// store `from` at another size.
fn damaged(target: &dyn Target, item: &Stored, size: u64, from: &str) -> String {
    format!(
        "{} is {size} bytes, and {} bytes in {from}. One of the two is damaged. Nothing is \
         overwritten: remove the damaged one, and copy again",
        target.shown(&item.key),
        item.size
    )
}

/// Cuts `wanted` into the batches a copy hands to the stores: each at most [`BATCH`] things and
/// at most [`BATCH_BYTES`] bytes, unless one thing alone is larger.
fn batches(wanted: &[Stored]) -> Vec<&[Stored]> {
    let mut batches = Vec::new();
    let mut start = 0;
    let mut bytes = 0_u64;
    for (place, stored) in wanted.iter().enumerate() {
        let too_many = place - start >= BATCH;
        let too_large = place > start && bytes.saturating_add(stored.size) > BATCH_BYTES;
        if too_many || too_large {
            batches.push(wanted.get(start..place).unwrap_or_default());
            start = place;
            bytes = 0;
        }
        bytes = bytes.saturating_add(stored.size);
    }
    if start < wanted.len() {
        batches.push(wanted.get(start..).unwrap_or_default());
    }
    batches
}

/// A copy in progress: where it copies from and into, and what it has done so far.
struct Run<'a> {
    source: &'a dyn Store,
    target: &'a dyn Target,
    copied: Copied,
    failures: Vec<String>,
    /// How many transfers have been tried.
    done: u64,
    /// How many transfers there are in all.
    of: u64,
    /// Whether the objects or the listings take more than one batch, and so whether the caller
    /// is told how far the copy has got.
    many: bool,
}

impl Run<'_> {
    /// Copies each of `wanted`, in batches, counting what was added and naming each failure. A
    /// failure of a whole batch stops it.
    fn transfer(&mut self, wanted: &[Stored], progress: &mut dyn FnMut(&Progress)) -> Result<()> {
        for batch in batches(wanted) {
            let outcomes = self.target.take(self.source, batch)?;
            self.note(batch, outcomes);
            self.done += batch.len() as u64;
            if self.many {
                progress(&Progress::Transferred {
                    done: self.done,
                    of: self.of,
                });
            }
        }
        Ok(())
    }

    /// Counts each of `batch` that was added, and names each that failed. `outcomes` has one
    /// outcome per thing, in order.
    fn note(&mut self, batch: &[Stored], outcomes: Vec<Result<Uploaded, TransferError>>) {
        for (stored, outcome) in batch.iter().zip(outcomes) {
            match outcome {
                Ok(Uploaded::Created) => self.count(stored),
                Ok(Uploaded::AlreadyPresent) => {}
                Err(error) => self.failures.push(format!("{}: {error}", stored.key)),
            }
        }
    }

    /// Counts `stored` as copied.
    fn count(&mut self, stored: &Stored) {
        match stored.key.kind {
            Kind::Object => self.copied.objects += 1,
            Kind::Listing => self.copied.listings += 1,
        }
        self.copied.bytes += stored.size;
    }
}
