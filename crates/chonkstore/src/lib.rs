//! chonkstore: keeps data too large for git in a bucket, with lock files in git.
//!
//! A chonk is a named tree of files, such as a training corpus. Its bytes are kept in a store,
//! where every object is named by the sha256 of its bytes. Two small records per chonk say what
//! it is and which bytes it means now: a description, which a person writes, and its lock lines.
//! The `chonkstore` command keeps them in git, as two files per chonk, so that a commit says what
//! the chonk holds at it.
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
//! A repository says where its lock directory and its chonk tree are with [`Locations`]. The
//! locations also carry the [`Names`] the program goes by: a program that has this library inside
//! it under a command of its own gives its names once, and the messages then name its command and
//! its environment variable, and its worktrees keep the names they have on disk.
//!
//! The bytes are behind the [`Store`] trait. [`BucketStore`] keeps them in a bucket of a cloud
//! storage service, and [`LocalStore`] in a directory. [`open`] gives the store that the
//! [`Settings`] of a repository name, or the one the environment variable of the program names,
//! reached the way the `chonkstore` command reaches it.
//!
//! What reaches a bucket is chosen by the scheme of its address, such as `gs://`. An [`Opener`]
//! builds the store for one scheme, and a program that has a storage service of its own, or its
//! own way to sign in or to send requests, gives [`Openers`] an opener for it. The opener builds
//! a [`BucketStore`] from the provider and the transport it brings, which are traits of the
//! [`storage`] crate. A storage service whose operations are not one HTTP request each is a
//! bucket of its own making, an [`Objects`](storage::Objects), and a [`BucketStore`] is built
//! from that as well.
//!
//! A program that is built on this library tests what it does with a bucket against
//! [`storage::Local`], a bucket that is a directory, without a network or a sign-in. It builds a
//! [`BucketStore`] over one, or names a `local://` address in the settings of a test repository,
//! which [`LocalOpener`] opens.
//!
//! The descriptions and the lock lines are behind the [`Records`] trait. [`GitRecords`] keeps them
//! as files in the lock directory of a git repository, and reads the lock files of the working
//! tree or of a commit. A program that keeps them somewhere else, such as a database, implements
//! the trait for that place. Through it the lock lines are read per chonk and written per cut
//! point, each [`Change`] only if the line is still the one its writer read, and the
//! implementation says how a message names a record and what a person has to do after a write.
//!
//! On top of the store and the records:
//!
//! - A [`ListingCache`] keeps the listings this machine has read from one store.
//! - A [`Survey`] says what publishing a chonk would do.
//!
//! The work of the `chonkstore` command is a function for each of its commands, which takes a
//! [`Workspace`], the worktree with its records and its store, and returns a report that a
//! caller reads or prints: [`ls`], [`status`],
//! [`fetch`], [`publish`], [`drop_fetched`], [`check`] and [`backup`]. One that moves many files
//! tells the caller how far it has got with a [`Progress`].
//!
//! [`copy_store`] does not need a worktree: it copies everything one store holds into another,
//! which is how a bucket is restored from a backup or moved.
//! [`copy_between`] is the same copy between two stores a person names, each by a directory or
//! the address of a bucket, which is what the `copy` command runs.
//!
//! # Features
//!
//! - `cli`, on by default: the `chonkstore` command. A program that uses the library alone says
//!   `default-features = false`, and does not compile the command or the crates only it uses.
//!
//! # Examples
//!
//! Publishing a new chonk to a store in a directory, from a repository in a temp directory. A
//! program in a real repository finds the repository with [`repo_root`], opens its store with
//! [`open`], and takes the listing cache of the machine with [`ListingCache::from_env`].
//!
//! ```
//! use std::fs;
//!
//! use chonkstore::{GitRecords, ListingCache, LocalStore, Locations, Workspace, publish, status};
//!
//! let dir = tempfile::tempdir()?;
//! let repo = dir.path().join("repo");
//! let locations = Locations::default();
//!
//! // The description of the chonk `photos`, which a person writes, and one file of it.
//! fs::create_dir_all(repo.join("chonkstore"))?;
//! fs::write(
//!     repo.join("chonkstore/photos.toml"),
//!     "about = \"Scanned albums.\"\nsource = \"The archive.\"\ncut = [\"*\"]\n",
//! )?;
//! fs::create_dir_all(repo.join(".chonks/photos/album-a"))?;
//! fs::write(repo.join(".chonks/photos/album-a/p1.jpg"), "page one")?;
//!
//! let store = LocalStore::new(dir.path().join("store"));
//! let cache = ListingCache::new(&dir.path().join("caches"), &store);
//! let records = GitRecords::new(&repo, &locations);
//! let workspace = Workspace {
//!     repo: &repo,
//!     locations: &locations,
//!     records: &records,
//!     store: &store,
//!     cache: &cache,
//! };
//!
//! let report = publish(&workspace, None, false, &mut |progress| println!("{progress}"))?;
//! assert_eq!(report.rewritten, ["chonkstore/photos.lock"]);
//! assert_eq!(
//!     status(&workspace, None, false)?.to_string(),
//!     "photos: no changes\n"
//! );
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! The data model on its own: hashing two files, grouping them by a description, and writing the
//! lock file that names their listing.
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

mod cache;
mod commands;
mod error;
mod model;
mod records;
mod repo;
mod store;
mod survey;
#[cfg(test)]
mod tests;
mod tree;

/// The crate that reaches a bucket: the [`Objects`](storage::Objects) trait that a
/// [`BucketStore`] is built over, the [`Provider`](storage::Provider),
/// [`Transport`](storage::Transport) and [`TokenSource`](storage::TokenSource) traits that its
/// [`Bucket`](storage::Bucket) is built from, and the ones it has.
pub use chonkstore_storage as storage;
pub use chonkstore_storage::{BucketAddress, Digest, Scheme, UploadCheck};

pub use cache::{ListingCache, Wanted};

pub use commands::{
    BackupReport, CheckReport, ChonkStatus, Copied, CopyReport, CopyRoute, DropReport, FetchReport,
    LeftAlone, Listed, ListedChonk, Progress, PublishReport, PublishedChonk, StatusReport,
    WouldUpload, backup, check, copy_between, copy_into_directory, copy_store, drop_fetched, fetch,
    ls, publish, status,
};
pub use error::{Error, ErrorKind, Location, Result};
pub use model::{
    Change, Checksum, ChonkName, ChonkPath, CutPattern, CutPoint, Cuts, DEFAULT_COMMAND,
    DEFAULT_LOCK_DIR, DEFAULT_STATE_DIR, DEFAULT_STORE_ENV, DEFAULT_TEMP_SUFFIX, DEFAULT_TREE_DIR,
    Day, Description, FileEntry, FileSet, Key, Kind, ListedFile, Listing, Locations, LockFile,
    LockLine, Names, Part, Prefix, Query, Sha256Hash, Within, hash_files, hash_files_with,
    hash_reader, hash_reader_with,
};
pub use records::{Exported, GitRecords, Records, Revision};
pub use repo::repo_root;
pub use store::{
    Advice, BucketStore, Checked, Download, GcloudOpener, LocalOpener, LocalStore, Opener, Openers,
    ProviderSettings, SETTINGS_FILE, Settings, Store, StoreAddress, Stored, TransferError, Upload,
    UploadChecker, Uploaded, open, open_address, place_all,
};
pub use survey::{Seen, Survey, Workspace, queries};
pub use tree::{ChonkTree, Fetched, FileLock, Found, LocalIndex, Modified, OnDisk, Walked, walk};
