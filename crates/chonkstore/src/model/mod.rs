//! The data model: the names, files and formats of the chonkstore, and the rules that make them
//! the same on every machine.
//!
//! A chonk is a named tree of files that is too large for git. Its description says where it is
//! cut into cut points, each a directory that is tracked as one unit. A listing names every file
//! below one cut point by the sha256 of its bytes, and the chonk's lock file, which is in git, has
//! one line per cut point that names its listing. The listings and the files' bytes are in a
//! store.
//!
//! The same set of files always gives the same listings and lock lines, byte for byte, on any
//! machine and whatever order the files were found in. Everything else depends on that.
//!
//! This module does not read a store, the network or git.

mod cut;
mod day;
mod description;
mod files;
mod hash;
mod key;
mod listing;
mod locations;
mod lock;
mod names;
mod path;
mod query;
mod text;

pub use cut::{CutPattern, CutPoint, Cuts};
pub use day::Day;
pub use description::Description;
pub use files::FileSet;
pub use hash::{
    Checksum, FileEntry, Sha256Hash, hash_files, hash_files_with, hash_reader, hash_reader_with,
};
pub use key::{Key, Kind, Prefix};
pub use listing::{ListedFile, Listing};
pub use locations::{DEFAULT_LOCK_DIR, DEFAULT_TREE_DIR, Locations};
pub use lock::{Change, LockFile, LockLine};
pub(crate) use names::shared_temp_path;
pub use names::{
    DEFAULT_COMMAND, DEFAULT_STATE_DIR, DEFAULT_STORE_ENV, DEFAULT_TEMP_SUFFIX, Names,
};
pub use path::{ChonkName, ChonkPath};
pub use query::{Part, Query, Within};
pub(crate) use text::{body_lines, human_bytes, parse_count, split_field};
