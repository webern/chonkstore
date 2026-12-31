//! chonkstore: keeps data too large for git in a bucket, with lock files in git.
//!
//! A chonk is a named tree of files, such as a training corpus. Its bytes are kept in a store,
//! where every object is named by the sha256 of its bytes. Git holds two small files per chonk:
//! a description, which a person writes, and a lock file, which says what the chonk holds at a
//! commit.
//!
//! The data model does not read a store, the network or git:
//!
//! - A [`Description`] says where a chonk is cut into [`CutPoint`]s, each a directory that is
//!   tracked as one unit.
//! - A [`Listing`] names every file below one cut point.
//! - A [`LockFile`] names the listing of each cut point.
//!
//! The same files always give the same listings and lock lines, byte for byte, on every machine.
//!
//! The chonk tree, [`ChonkTree`], is the directory of a worktree where the fetched files of each
//! chonk are. It has a [`LocalIndex`] per chonk, which records what was fetched.
//!
//! A repository says where its lock files and its chonk tree are with [`Locations`].
//!
//! # Examples
//!
//! Hashing two files, grouping them by a description, and writing the lock file that names their
//! listing:
//!
//! ```
//! use chonkstore::{ChonkPath, Description, FileSet, LockFile, hash_reader};
//!
//! let description = Description::parse(
//!     r#"
//!     about = "Scanned field notebooks."
//!     source = "The survey archive."
//!     cut = ["*"]
//!     "#,
//! )?;
//! let files = FileSet::new([
//!     (ChonkPath::new("notebook-a/meta.json")?, hash_reader::<()>(&b"{}"[..])?),
//!     (ChonkPath::new("notebook-a/p1.jpg")?, hash_reader::<()>(&b"page"[..])?),
//! ])?;
//!
//! let mut lock = LockFile::default();
//! for (cut_point, listing) in description.group(&files) {
//!     lock.record(cut_point, &listing, "2026-12-12".parse()?);
//! }
//! let text = String::from_utf8(lock.to_bytes())?;
//! assert!(text.ends_with(" 6 2 2026-12-12 notebook-a\n"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![cfg_attr(test, expect(clippy::disallowed_macros, reason = "tests assert"))]

mod cli;
#[cfg(test)]
mod determinism;
mod error;
mod model;
mod tree;

pub use cli::{Args, LogLevel};
pub use error::{Error, ErrorKind, Location, Result};
pub use model::{
    Checksum, ChonkName, ChonkPath, CutPattern, CutPoint, Cuts, DEFAULT_LOCK_DIR, DEFAULT_TREE_DIR,
    Day, Description, FileEntry, FileSet, Key, Kind, ListedFile, Listing, Locations, LockFile,
    LockLine, Part, Prefix, Query, Sha256Hash, Within, hash_files, hash_reader,
};
pub use tree::{
    ChonkTree, Fetched, FileLock, Found, LocalIndex, Modified, OnDisk, STATE_DIR, TEMP_SUFFIX,
    Walked, walk,
};
