//! The listing: every file below one cut point, with each file's hash and size.

use std::collections::BTreeMap;
use std::iter;

use super::hash::{FileEntry, Sha256Hash};
use super::path::ChonkPath;
use super::text::{body_lines, parse_count, split_field};
use crate::error::{InContext, Result, error};

const HEADER: &str = "# chonkstore listing 1: sha256, bytes, path\n";

/// Every file below one cut point, by path relative to the cut point.
///
/// A listing is stored in the bucket as an object named by the sha256 of its bytes, and a lock file
/// names it by that hash. Its bytes are a header line, then one line per file: sha256, size and
/// path, separated by one space and sorted by the bytes of the path, each ending in a newline. The
/// same set of files therefore always gives the same bytes, and so the same hash.
///
/// ```text
/// # chonkstore listing 1: sha256, bytes, path
/// 5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03 6 meta.json
/// e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 0 original/scan.pdf
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// Each file, by its path relative to the cut point.
    pub files: BTreeMap<ChonkPath, ListedFile>,
}

/// What a listing records of a file: the sha256 of its bytes, which is its object's name, and its
/// size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListedFile {
    /// The sha256 of the file's bytes.
    pub hash: Sha256Hash,
    /// How many bytes the file has.
    pub size: u64,
}

impl<S> From<FileEntry<S>> for ListedFile {
    fn from(entry: FileEntry<S>) -> Self {
        Self {
            hash: entry.hash,
            size: entry.size,
        }
    }
}

impl Listing {
    /// The bytes of the listing, as the store holds them.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let lines = self
            .files
            .iter()
            .map(|(path, entry)| format!("{} {} {path}\n", entry.hash, entry.size));
        iter::once(HEADER.to_owned())
            .chain(lines)
            .collect::<String>()
            .into_bytes()
    }

    /// The listing's name in the store: the sha256 of its bytes.
    #[must_use]
    pub fn hash(&self) -> Sha256Hash {
        Sha256Hash::of_bytes(&self.to_bytes())
    }

    /// The total size of the files.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.files.values().map(|entry| entry.size).sum()
    }

    /// Reads a listing, and refuses one whose bytes are not exactly what [`Listing::to_bytes`]
    /// would write for it.
    ///
    /// The hash of a listing is the hash of its bytes, so a listing with the same files in another
    /// spelling would be another listing. Refusing other spellings keeps the two the same thing.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `bytes` are not a
    /// listing in that one form. The message names the line.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut previous: Option<ChonkPath> = None;
        for (number, line) in body_lines(bytes, HEADER)? {
            let (path, entry) = parse_line(line).in_context(|| format!("line {number}"))?;
            if let Some(previous) = &previous
                && path <= *previous
            {
                return Err(error!(
                    InvalidInput,
                    "line {number}: {path} is out of order or repeated; lines are sorted by the \
                     bytes of the path"
                ));
            }
            previous = Some(path.clone());
            files.insert(path, entry);
        }
        let listing = Self { files };
        if listing.to_bytes() != bytes {
            return Err(error!(
                InvalidInput,
                "it is not in the one form a listing is written in"
            ));
        }
        Ok(listing)
    }
}

fn parse_line(line: &str) -> Result<(ChonkPath, ListedFile)> {
    let (hash, rest) = split_field(line, "size")?;
    let (size, path) = split_field(rest, "path")?;
    let hash: Sha256Hash = hash.parse()?;
    let size = parse_count(size, "size")?;
    let parsed = ChonkPath::new(path)?;
    if parsed.as_str() != path {
        return Err(error!(InvalidInput, "{path:?} is not in Unicode NFC"));
    }
    Ok((parsed, ListedFile { hash, size }))
}

#[cfg(test)]
mod test {
    use anyhow::{Context, Result};

    use super::{HEADER, ListedFile, Listing};
    use crate::model::hash::Sha256Hash;
    use crate::model::path::ChonkPath;

    const HELLO: &str = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    /// The bytes of a listing, written out by hand from the format rather than by the code.
    const GOLDEN: &str = "# chonkstore listing 1: sha256, bytes, path\n\
        5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03 6 a b/c.txt\n\
        e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 0 a/b.txt\n\
        5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03 6 f\u{fc}r.txt\n";

    /// The sha256 of `GOLDEN`, from `shasum -a 256`. If this changes, every listing in a store
    /// would get a new name: the format has changed, and needs a new version number in its header.
    const GOLDEN_HASH: &str = "593ec9c29b8ae40b0bfde34a86258e59423e9e32ba74d503bc089cc570330942";

    fn golden() -> Result<Listing> {
        let mut listing = Listing::default();
        // Inserted out of order, and the ü decomposed, as a Mac might give it.
        let hello = ListedFile {
            hash: HELLO.parse()?,
            size: 6,
        };
        let empty = ListedFile {
            hash: EMPTY.parse()?,
            size: 0,
        };
        listing
            .files
            .insert(ChonkPath::new("fu\u{308}r.txt")?, hello);
        listing.files.insert(ChonkPath::new("a/b.txt")?, empty);
        listing.files.insert(ChonkPath::new("a b/c.txt")?, hello);
        Ok(listing)
    }

    #[test]
    fn writes_the_golden_bytes() -> Result<()> {
        let listing = golden()?;
        assert_eq!(String::from_utf8(listing.to_bytes())?, GOLDEN);
        assert_eq!(listing.hash().to_string(), GOLDEN_HASH);
        assert_eq!(listing.hash(), Sha256Hash::of_bytes(GOLDEN.as_bytes()));
        assert_eq!(listing.total_bytes(), 12);
        Ok(())
    }

    #[test]
    fn reads_what_it_writes() -> Result<()> {
        let listing = golden()?;
        assert_eq!(Listing::parse(&listing.to_bytes())?, listing);
        let empty = Listing::default();
        assert_eq!(Listing::parse(&empty.to_bytes())?, empty);
        Ok(())
    }

    #[test]
    fn refuses_any_other_spelling() -> Result<()> {
        let short = HELLO.get(1..).context("HELLO is empty")?;
        let line_a = format!("{HELLO} 6 a\n");
        let line_b = format!("{HELLO} 6 b\n");
        let header = HEADER;
        let bad = [
            ("no header", line_a.clone()),
            (
                "another version",
                format!("# chonkstore listing 2: sha256, bytes, path\n{line_a}"),
            ),
            ("no final newline", format!("{header}{}", line_a.trim_end())),
            ("unsorted", format!("{header}{line_b}{line_a}")),
            ("repeated", format!("{header}{line_a}{line_a}")),
            ("two spaces", format!("{header}{HELLO}  6 a\n")),
            ("leading zero", format!("{header}{HELLO} 06 a\n")),
            (
                "uppercase hash",
                format!("{header}{} 6 a\n", HELLO.to_uppercase()),
            ),
            ("short hash", format!("{header}{short} 6 a\n")),
            ("no path", format!("{header}{HELLO} 6\n")),
            ("empty path", format!("{header}{HELLO} 6 \n")),
            ("blank line", format!("{header}{line_a}\n")),
            ("decomposed", format!("{header}{HELLO} 6 fu\u{308}r\n")),
            ("absolute", format!("{header}{HELLO} 6 /a\n")),
            ("dot dot", format!("{header}{HELLO} 6 a/../b\n")),
            ("carriage return", format!("{header}{HELLO} 6 a\r\n")),
        ];
        for (why, text) in bad {
            assert!(Listing::parse(text.as_bytes()).is_err(), "accepted: {why}");
        }
        Ok(())
    }

    #[test]
    fn an_error_names_the_line() {
        let text = format!("{HEADER}{HELLO} 6 a\n{HELLO} 06 b\n");
        let message = Listing::parse(text.as_bytes())
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            message.as_deref(),
            Some("invalid input: line 3: its size \"06\" is not a plain decimal number")
        );
    }
}
