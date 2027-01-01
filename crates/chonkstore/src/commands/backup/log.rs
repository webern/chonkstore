//! The log of backups: a file in the lock directory that gains a line for each backup, and is
//! committed, so that git keeps where every backup went, and who took it on which machine.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

use super::Copied;
use crate::error::{Result, error};
use crate::model::Day;
use crate::model::Names;
use crate::records::BACKUPS_LOG;
use crate::repo::git;
use crate::tree::write_atomically;

/// The name of the log, in the lock directory.
pub(super) const FILE: &str = BACKUPS_LOG;

/// The version of the format of the log, which its header names.
pub(super) const VERSION: u32 = 1;

/// What the header of the log starts with, before its version.
pub(super) const HEADER_START: &str = "# chonkstore backups ";

/// The first line of the log.
pub(super) const HEADER: &str = "# chonkstore backups 1: date, commit, objects added, listings \
                                 added, bytes added, machine, \"person\", \"destination\"\n";

/// One line of the log:
///
/// ```text
/// # chonkstore backups 1: date, commit, objects added, listings added, bytes added, machine, "person", "destination"
/// 2026-12-13 0b5660683... 1204 31 345678901 laptop.local "Ada Lovelace" "/mnt/backup/chonkstore"
/// ```
///
/// Objects added counts data objects only, and listings added the listings; bytes added is the
/// size of both. A line whose counts are 0 is a backup that found the directory already held
/// everything the store had, which is worth recording too.
///
/// Fields are separated by one space. The person and the destination may hold spaces, so each is
/// written as Rust's `{:?}` writes a string: in double quotes, with `"` and `\` escaped by a `\`,
/// and control and unprintable characters written as escapes such as `\t` or `\u{200b}`. The log
/// is only ever appended to.
pub(super) struct Record {
    pub(super) day: Day,
    /// What named the state the records of the chonks were in: for records in git, the full hash
    /// of the commit the repository was at.
    pub(super) commit: String,
    pub(super) copied: Copied,
    /// The host name of the machine that took the backup.
    pub(super) machine: String,
    /// The git `user.name` of whoever took it.
    pub(super) person: String,
    /// The identity of the directory, as a local store.
    pub(super) destination: String,
}

impl Record {
    fn line(&self) -> String {
        format!(
            "{} {} {} {} {} {} {:?} {:?}\n",
            self.day,
            self.commit,
            self.copied.objects,
            self.copied.listings,
            self.copied.bytes,
            self.machine,
            self.person,
            self.destination
        )
    }

    /// The bytes of the log at `path`, or its header alone when it is missing. `shown` is the log
    /// as a message names it, and `names` are the names the program goes by.
    ///
    /// It is read before a backup starts, so that a log the backup could not add to stops it
    /// before it copies anything.
    pub(super) fn read_log(path: &Path, shown: &str, names: &Names) -> Result<Vec<u8>> {
        let log = match fs::read(path) {
            Ok(log) => log,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(HEADER.as_bytes().to_vec());
            }
            Err(e) => return Err(error!(Unavailable, source = e, "reading {shown}")),
        };
        let version = log
            .strip_prefix(HEADER_START.as_bytes())
            .and_then(|rest| rest.split(|byte| *byte == b':').next())
            .and_then(|version| std::str::from_utf8(version).ok()?.parse::<u32>().ok());
        if let Some(version) = version
            && version != VERSION
        {
            return Err(error!(
                InvalidInput,
                "{shown} is in another format: this {} writes version {VERSION}; the log is \
                 version {version}",
                names.command()
            ));
        }
        if !log.starts_with(HEADER.as_bytes()) || !log.ends_with(b"\n") {
            return Err(error!(
                InvalidInput,
                "{shown} does not start with its header line, `{}`, or does not end in a newline. \
                 Mend it, from the history in git if need be, and run the backup again",
                HEADER.trim_end()
            ));
        }
        Ok(log)
    }

    /// Writes the log at `path` as `old_log`, the bytes [`Record::read_log`] gave, with the line
    /// of this record after them. The log is in a worktree, so its temp file has the temp suffix
    /// of `names`.
    pub(super) fn append(&self, path: &Path, mut old_log: Vec<u8>, names: &Names) -> Result<()> {
        old_log.extend_from_slice(self.line().as_bytes());
        write_atomically(path, &old_log, names)
    }
}

/// The git `user.name` of the repository at `repo`, or `unknown`.
pub(super) fn person(repo: &Path) -> String {
    git(repo, &["config", "user.name"])
        .ok()
        .map(|name| String::from_utf8_lossy(&name).trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The host name of this machine, or `unknown`.
pub(super) fn machine() -> String {
    Command::new("hostname")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|name| !name.is_empty() && !name.contains(char::is_whitespace))
        .unwrap_or_else(|| "unknown".to_owned())
}
