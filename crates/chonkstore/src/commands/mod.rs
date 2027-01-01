//! The commands: what a person does with a chonkstore, each as a function a program can call.
//!
//! Each command takes its inputs as values, does the work, and returns a report. The report holds
//! what happened as fields a caller can read, and its `Display` is the text the `chonkstore`
//! command prints for a person.
//!
//! Most commands work in a [`Workspace`](crate::Workspace): a worktree, and the store and listing
//! cache its chonks are published to.
//!
//! A command that moves many files says how far it has got while it works, through the function
//! the caller passes as `progress`, which is given each [`Progress`] as it happens. A caller that
//! does not want them passes `&mut |_| {}`.
//!
//! A command that can do part of its work and fail at the rest, such as a fetch that could not
//! download two files of a hundred, returns its report all the same, with the failures in it. The
//! `result` of such a report is an error when anything failed, so that a caller
//! cannot take a report with failures for a success by accident.

mod backup;
mod check;
mod copy;
mod drop;
mod fetch;
mod ls;
mod publish;
mod status;

use std::collections::BTreeMap;
use std::fmt;

pub use backup::{BackupReport, backup};
pub use check::{CheckReport, check};
pub use copy::{Copied, CopyReport, copy_into_directory, copy_store};
pub use drop::{DropReport, drop_fetched};
pub use fetch::{FetchReport, LeftAlone, fetch};
pub use ls::{Listed, ListedChonk, ls};
pub use publish::{PublishReport, PublishedChonk, publish};
pub use status::{ChonkStatus, StatusReport, WouldUpload, status};

use crate::error::{Result, error};
use crate::model::{ChonkName, Locations, Query};

/// How many transfers a command hands to the store at a time. After each batch the command
/// records what it finished and reports its progress.
const BATCH: usize = 500;

/// A step of a long command, told to the caller as it happens.
///
/// Its `Display` is the line the `chonkstore` command prints for it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Progress {
    /// A fetch has worked out what to download, and is about to start.
    Fetching {
        /// How many files it will download.
        files: u64,
        /// Their size in bytes.
        bytes: u64,
        /// How many of the files asked for are in the chonk tree already, with the right bytes.
        already_here: u64,
    },
    /// A publish has asked the store which objects it lacks, and is about to upload them.
    Uploading {
        /// How many objects it will upload.
        objects: u64,
        /// Their size in bytes.
        bytes: u64,
    },
    /// A backup has compared the store with the directory, and is about to copy what the
    /// directory lacks.
    BackingUp {
        /// How many data objects it will copy.
        objects: u64,
        /// How many listings it will copy.
        listings: u64,
        /// The size of both in bytes.
        bytes: u64,
        /// The identity of the store they come from.
        from: String,
        /// How many data objects the directory has already.
        objects_here: u64,
        /// How many listings the directory has already.
        listings_here: u64,
    },
    /// A copy has compared the two stores, and is about to copy what the destination lacks.
    Copying {
        /// How many data objects it will copy.
        objects: u64,
        /// How many listings it will copy.
        listings: u64,
        /// The size of both in bytes.
        bytes: u64,
        /// The identity of the store they come from.
        from: String,
        /// The identity of the store they go to.
        to: String,
        /// How many data objects the destination has already.
        objects_there: u64,
        /// How many listings the destination has already.
        listings_there: u64,
    },
    /// A batch of transfers has finished. It is told only when there is more than one batch.
    Transferred {
        /// How many transfers have been tried so far.
        done: u64,
        /// How many there are in all.
        of: u64,
    },
}

impl fmt::Display for Progress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetching {
                files,
                bytes,
                already_here,
            } => write!(
                f,
                "fetching {}, {} ({} already here)",
                count(*files, "file"),
                human_bytes(*bytes),
                count(*already_here, "file")
            ),
            Self::Uploading { objects, bytes } => write!(
                f,
                "uploading {}, {}",
                count(*objects, "object"),
                human_bytes(*bytes)
            ),
            Self::BackingUp {
                objects,
                listings,
                bytes,
                from,
                objects_here,
                listings_here,
            } => write!(
                f,
                "backing up {}, {}, from {from} ({} already there)",
                counts(*objects, *listings),
                human_bytes(*bytes),
                counts(*objects_here, *listings_here)
            ),
            Self::Copying {
                objects,
                listings,
                bytes,
                from,
                to,
                objects_there,
                listings_there,
            } => write!(
                f,
                "copying {}, {}, from {from} to {to} ({} already there)",
                counts(*objects, *listings),
                human_bytes(*bytes),
                counts(*objects_there, *listings_there)
            ),
            Self::Transferred { done, of } => write!(f, "  {done} of {of}"),
        }
    }
}

/// The queries that `paths` name, grouped by chonk. Each path names a chonk, or a cut point,
/// directory or file in one.
fn by_chonk<S: AsRef<str>>(
    paths: &[S],
    locations: &Locations,
) -> Result<BTreeMap<ChonkName, Vec<Query>>> {
    let mut by_chonk: BTreeMap<ChonkName, Vec<Query>> = BTreeMap::new();
    for text in paths {
        let text = text.as_ref();
        let Some(query) = Query::parse(text, locations)? else {
            return Err(error!(
                InvalidInput,
                "{text:?} is not a chonk; name a chonk, or a path in one, such as photos/album-a"
            ));
        };
        by_chonk.entry(query.chonk.clone()).or_default().push(query);
    }
    Ok(by_chonk)
}

/// A number of things, as `1 file` or `3 files`.
fn count(n: u64, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// How many objects and listings, as `3 objects and 1 listing`.
fn counts(objects: u64, listings: u64) -> String {
    format!(
        "{} and {}",
        count(objects, "object"),
        count(listings, "listing")
    )
}

/// A size for people: bytes below a KiB, then one decimal place in the largest binary unit.
fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "the size is shown to one decimal place of its unit, and an f64 holds 53 bits, so \
                  what the cast rounds away is far too small to show"
    )]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS.get(unit).unwrap_or(&"PiB"))
}

#[cfg(test)]
mod test {
    use super::{Progress, human_bytes};

    #[test]
    fn sizes_are_shown_in_binary_units() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.0 KiB");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(343 << 20), "343.0 MiB");
        assert_eq!(human_bytes(500 << 30), "500.0 GiB");
    }

    #[test]
    fn progress_is_shown_as_a_line() {
        let fetching = Progress::Fetching {
            files: 1,
            bytes: 8,
            already_here: 0,
        };
        assert_eq!(
            fetching.to_string(),
            "fetching 1 file, 8 B (0 files already here)"
        );
        let transferred = Progress::Transferred {
            done: 500,
            of: 1200,
        };
        assert_eq!(transferred.to_string(), "  500 of 1200");
    }
}
