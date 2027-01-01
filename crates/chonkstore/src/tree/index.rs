//! The local index: what chonkstore has fetched into one chonk of a worktree's chonk tree.

use std::collections::BTreeMap;
use std::fs::{self, Metadata};
use std::io;
use std::iter;
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::temp::write_atomically;
use crate::error::{InContext, Result, error};
use crate::model::{
    ChonkPath, CutPoint, ListedFile, Names, Sha256Hash, body_lines, parse_count, split_field,
};

const HEADER: &str = "# chonkstore index 1: the store line, base lines, then file lines\n";

/// When a file was last modified, in nanoseconds since 1970 began.
///
/// A file whose size and modification time are what the index recorded is taken to hold the bytes
/// the index recorded, without hashing it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modified(u128);

impl Modified {
    /// The modification time `metadata` gives.
    ///
    /// # Errors
    ///
    /// Fails if the file system does not keep modification times, or if the file was modified
    /// before 1970. Such a file cannot be recorded, and is hashed every time.
    pub fn of(metadata: &Metadata) -> io::Result<Self> {
        let since = metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_err(|_| io::Error::other("the file was modified before 1970"))?;
        Ok(Self(since.as_nanos()))
    }
}

/// What the index records of one file chonkstore fetched: the bytes it wrote, and when the file
/// was last modified once they were written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fetched {
    /// The hash and size of the bytes that were written.
    pub file: ListedFile,
    /// When the file was last modified, right after they were written.
    pub modified: Modified,
}

impl Fetched {
    /// Whether a file with `metadata` is taken to be unchanged since it was recorded.
    #[must_use]
    pub fn matches(&self, metadata: &Metadata) -> bool {
        metadata.len() == self.file.size
            && Modified::of(metadata).is_ok_and(|modified| modified == self.modified)
    }
}

/// The local index of one chonk, `<chonk>.index` in the hidden directory of the chonk tree: what
/// was fetched into that chonk.
///
/// It tells a file that was never fetched from one that was fetched and then deleted, and it lets
/// chonkstore find changed files without hashing every file.
///
/// Its bytes are a header line, then a line naming the store the files were fetched from and
/// published to, then a line per cut point that has been fetched, giving the hash of the listing
/// it was fetched from (its base), then a line per fetched file, with its path in the chonk last:
///
/// ```text
/// # chonkstore index 1: the store line, base lines, then file lines
/// store gs://example-bucket
/// base 87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7 album-a
/// file 5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03 6 1765540800000000000 album-a/meta.json
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalIndex {
    /// The store every recorded file is known to be in, by the name the store gives itself: none
    /// for an index that does not record any files. Only in that store is a recorded hash taken
    /// to be present without asking.
    pub store: Option<String>,
    /// The listing each fetched cut point was last brought up to.
    pub bases: BTreeMap<CutPoint, Sha256Hash>,
    /// Every fetched file, by path in the chonk.
    pub files: BTreeMap<ChonkPath, Fetched>,
}

impl LocalIndex {
    /// The bytes of the index, as its file holds them.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let store = self.store.iter().map(|store| format!("store {store}\n"));
        let bases = self
            .bases
            .iter()
            .map(|(cut_point, base)| format!("base {base} {cut_point}\n"));
        let files = self.files.iter().map(|(path, fetched)| {
            format!(
                "file {} {} {} {path}\n",
                fetched.file.hash, fetched.file.size, fetched.modified.0
            )
        });
        iter::once(HEADER.to_owned())
            .chain(store)
            .chain(bases)
            .chain(files)
            .collect::<String>()
            .into_bytes()
    }

    /// Reads an index from the bytes of its file.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `bytes` are not
    /// an index. The message names the line.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut index = Self::default();
        for (number, line) in body_lines(bytes, HEADER)? {
            index
                .parse_line(line)
                .in_context(|| format!("line {number}"))?;
        }
        Ok(index)
    }

    fn parse_line(&mut self, line: &str) -> Result<()> {
        let (kind, rest) = split_field(line, "hash")?;
        match kind {
            "store" if self.store.is_none() && self.bases.is_empty() && self.files.is_empty() => {
                self.store = Some(rest.to_owned());
            }
            "base" => {
                let (hash, cut_point) = split_field(rest, "cut point")?;
                self.bases
                    .insert(CutPoint::parse(cut_point)?, hash.parse()?);
            }
            "file" => {
                let (path, fetched) = parse_file(rest)?;
                self.files.insert(path, fetched);
            }
            _ => {
                return Err(error!(
                    InvalidInput,
                    "it starts with {kind:?}, and not with store, base or file, in that order"
                ));
            }
        }
        Ok(())
    }

    /// The index at `path`, or an empty one when there is no file there yet.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the file is not
    /// an index, and with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if it is there
    /// and cannot be read.
    pub fn load(path: &Path) -> Result<Self> {
        match read(path)? {
            Some(bytes) => Self::parse(&bytes).in_context(|| format!("reading {}", path.display())),
            None => Ok(Self::default()),
        }
    }

    /// Writes the index to `path` through a temp file beside it, so that an interruption leaves
    /// either the old index or the new one. The temp file has the temp suffix of `names`.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the directory
    /// cannot be created or the file cannot be written.
    pub fn save(&self, path: &Path, names: &Names) -> Result<()> {
        write_atomically(path, &self.to_bytes(), names)
    }

    /// The cut point that owns the file at `path`: the deepest of this index's bases, and of
    /// `others`, above it.
    #[must_use]
    pub fn owner(&self, path: &ChonkPath, others: &[&CutPoint]) -> Option<CutPoint> {
        CutPoint::deepest_above(path, |cut_point| {
            self.bases.contains_key(cut_point) || others.contains(&cut_point)
        })
    }
}

/// The bytes of the index file at `path`, or `None` when there is no file there.
pub(super) fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(error!(
            Unavailable,
            source = e,
            "reading {}",
            path.display()
        )),
    }
}

/// The first line of an index as this program writes it, without its newline. It names the
/// format, so a file that starts with another line is in a format this program does not read.
pub(super) fn header() -> &'static str {
    HEADER.trim_end()
}

/// Whether `bytes` start with the first line of an index as this program writes it. Bytes that do
/// not are no index of this format, and bytes that do are an index or a damaged one.
pub(super) fn has_header(bytes: &[u8]) -> bool {
    bytes.starts_with(HEADER.as_bytes())
}

/// The first line of `bytes` for a message, cut to its first 80 characters so that a file that is
/// not text does not fill the screen.
pub(super) fn first_line(bytes: &[u8]) -> String {
    let line = bytes
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    String::from_utf8_lossy(line).chars().take(80).collect()
}

/// Reads what follows `file ` on a file line: the hash, the size, the modification time and the
/// path.
fn parse_file(rest: &str) -> Result<(ChonkPath, Fetched)> {
    let (hash, rest) = split_field(rest, "size")?;
    let (size, rest) = split_field(rest, "modification time")?;
    let (modified, path) = split_field(rest, "path")?;
    let nanoseconds = modified.parse::<u128>().map_err(|e| {
        error!(
            InvalidInput,
            source = e,
            "{modified:?} is not a modification time"
        )
    })?;
    let fetched = Fetched {
        file: ListedFile {
            hash: hash.parse()?,
            size: parse_count(size, "size")?,
        },
        modified: Modified(nanoseconds),
    };
    Ok((ChonkPath::new(path)?, fetched))
}

#[cfg(test)]
mod test {
    use std::fs;

    use anyhow::Result;

    use super::{Fetched, HEADER, LocalIndex, Modified};
    use crate::model::{ChonkPath, CutPoint, ListedFile, Names, Sha256Hash};

    #[test]
    fn saves_and_loads() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(".chonkstore/photos.index");
        assert_eq!(LocalIndex::load(&path)?, LocalIndex::default());

        let mut index = LocalIndex {
            store: Some("/mnt/a store".to_owned()),
            ..LocalIndex::default()
        };
        index
            .bases
            .insert(CutPoint::parse("a b")?, Sha256Hash::of_bytes(b"listing"));
        index
            .bases
            .insert(CutPoint::Root, Sha256Hash::of_bytes(b"root"));
        let fetched = Fetched {
            file: ListedFile {
                hash: Sha256Hash::of_bytes(b"x"),
                size: 1,
            },
            modified: Modified(1_765_540_800_123_456_789),
        };
        index.files.insert(ChonkPath::new("a b/c d.txt")?, fetched);
        index.files.insert(ChonkPath::new("README")?, fetched);
        index.save(&path, &Names::default())?;
        assert_eq!(LocalIndex::load(&path)?, index);
        // Only the index is left in its directory: the temp file was renamed into place.
        let names: Vec<_> = fs::read_dir(dir.path().join(".chonkstore"))?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_>>()?;
        assert_eq!(names, ["photos.index"]);

        fs::write(&path, format!("{HEADER}more\n"))?;
        assert!(LocalIndex::load(&path).is_err());
        Ok(())
    }

    #[test]
    fn the_owner_is_the_deepest_cut_point_above() -> Result<()> {
        let mut index = LocalIndex::default();
        index
            .bases
            .insert(CutPoint::parse("a")?, Sha256Hash::of_bytes(b""));
        let deep = CutPoint::parse("a/b")?;
        let owner = |path: &str| -> Result<Option<String>> {
            Ok(index
                .owner(&ChonkPath::new(path)?, &[&deep])
                .map(|cut_point| cut_point.to_string()))
        };
        assert_eq!(owner("a/x")?.as_deref(), Some("a"));
        assert_eq!(owner("a/b/x")?.as_deref(), Some("a/b"));
        assert_eq!(owner("c/x")?, None);
        Ok(())
    }
}
