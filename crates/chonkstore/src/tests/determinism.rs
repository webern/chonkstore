//! Tests of the property the whole chonkstore stands on: the same set of files gives the same
//! listings and the same lock lines, byte for byte, whatever order the files were found in and
//! whatever Unicode form the file system handed their names back in.
//!
//! If this broke, two machines holding the same files would publish different listings, git would
//! show changes where there are none, and the branches that carry them would conflict.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use unicode_normalization::UnicodeNormalization;

use crate::model::{
    ChonkPath, CutPattern, Cuts, Day, Description, FileEntry, FileSet, ListedFile, LockFile,
};
use crate::tree::scan;

/// What publishing a chonk would write: each cut point's listing, then the lock file, as bytes.
type Output = Vec<(String, Vec<u8>)>;

const DESCRIPTION: &str = r#"
about = "A tree for testing."
source = "Written by the test."
cut = ["*", "*/pages", "drafts/*"]
ignore = [".DS_Store"]
"#;

/// Album directories, cut at `*`. Their names have spaces, letters that decompose in NFD, Hangul,
/// and a leading `-` that sorts before the root's `.`.
const ALBUMS: [&str; 6] = [
    "album-a",
    "field notes",
    "Cr\u{e8}me br\u{fb}l\u{e9}e No. 9",
    "\u{d55c}\u{ae00}",
    "-dash",
    "z",
];

/// The files of every album. `pages/` is a cut point of its own, nested in the album's.
const ALBUM_FILES: [&str; 7] = [
    "meta.json",
    "original/scan.pdf",
    "original/p001.jpg",
    "pages/p001.jpg",
    "pages/p 002.jpg",
    "pages/.DS_Store",
    ".rotated",
];

/// Files outside the albums: at the root, which no pattern cuts, and under `drafts/`, which is
/// cut at two depths.
const OTHER_FILES: [&str; 7] = [
    "README.txt",
    "\u{c9}t\u{e9} notes.txt",
    ".DS_Store",
    "drafts/index.json",
    "drafts/Ana/sketch 1.png",
    "drafts/Ana/pages/x.png",
    "drafts/No\u{eb}l/na\u{ef}ve plan.png",
];

/// Every file of the test tree, by NFC path, with its bytes. An album's first page and its
/// original's are the same bytes, as two files of a real chonk often are.
fn tree() -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    for (album, file) in ALBUMS
        .iter()
        .flat_map(|album| ALBUM_FILES.iter().map(move |file| (album, file)))
    {
        let path = format!("{album}/{file}");
        let bytes = if file.ends_with("p001.jpg") {
            format!("first page of {album}").into_bytes()
        } else {
            format!("the bytes of {path}").into_bytes()
        };
        files.push((path, bytes));
    }
    for file in OTHER_FILES {
        files.push((file.to_owned(), format!("the bytes of {file}").into_bytes()));
    }
    files
}

/// A small, seeded pseudo-random generator, so that every run tries the same permutations.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for index in (1..items.len()).rev() {
            items.swap(index, self.below(index + 1));
        }
    }

    /// `path` in NFD, in NFC, or with some components one way and some the other, as a tree
    /// copied from several places might be.
    fn respell(&mut self, path: &str) -> String {
        match self.below(3) {
            0 => path.nfd().collect(),
            1 => path.nfc().collect(),
            _ => path
                .split('/')
                .map(|part| {
                    if self.below(2) == 0 {
                        part.nfd().collect()
                    } else {
                        part.to_owned()
                    }
                })
                .collect::<Vec<String>>()
                .join("/"),
        }
    }
}

fn entry(bytes: &[u8]) -> FileEntry {
    FileEntry::of_bytes(bytes)
}

fn file_set(files: &[(String, Vec<u8>)]) -> Result<FileSet> {
    let files = files
        .iter()
        .map(|(path, bytes)| Ok((ChonkPath::new(path)?, entry(bytes))))
        .collect::<Result<Vec<_>>>()?;
    Ok(FileSet::new(files)?)
}

/// Publishes a set of files on paper: groups them by `description` and records each cut point's
/// listing in a new lock file on a fixed day.
fn publish(description: &Description, files: &FileSet) -> Result<Output> {
    let day: Day = "2026-12-12".parse()?;
    let mut lock = LockFile::default();
    let mut output = Vec::new();
    for (cut_point, listing) in description.group(files) {
        output.push((cut_point.to_string(), listing.to_bytes()));
        lock.record(cut_point, &listing, day);
    }
    output.push(("lock".to_owned(), lock.to_bytes()));
    Ok(output)
}

fn baseline() -> Result<(Description, Output)> {
    let description = Description::parse(DESCRIPTION)?;
    let output = publish(&description, &file_set(&tree())?)?;
    Ok((description, output))
}

/// The baseline is what the format says it should be, so that the tests below compare against
/// something right and not only against something stable.
#[test]
fn the_tree_is_cut_where_the_description_says() -> Result<()> {
    let (_, output) = baseline()?;
    let cut_points: Vec<&str> = output.iter().map(|(name, _)| name.as_str()).collect();
    let pages: Vec<String> = ALBUMS
        .iter()
        .map(|album| format!("{album}/pages"))
        .collect();
    let mut expected = vec![".", "drafts", "drafts/Ana", "drafts/No\u{eb}l"];
    expected.extend(ALBUMS);
    expected.extend(pages.iter().map(String::as_str));
    expected.sort_unstable();
    expected.push("lock");
    assert_eq!(cut_points, expected);

    let listing = |name: &str| -> Result<String> {
        let (_, bytes) = output
            .iter()
            .find(|(cut_point, _)| cut_point == name)
            .context(name.to_owned())?;
        Ok(String::from_utf8(bytes.clone())?)
    };
    let root = listing(".")?;
    let readme = entry(b"the bytes of README.txt");
    let summer = entry("the bytes of \u{c9}t\u{e9} notes.txt".as_bytes());
    assert_eq!(
        root,
        format!(
            "# chonkstore listing 1: sha256, bytes, path\n\
             {} {} README.txt\n\
             {} {} \u{c9}t\u{e9} notes.txt\n",
            readme.hash, readme.size, summer.hash, summer.size
        )
    );
    let album = listing("album-a")?;
    assert!(album.contains(" .rotated\n"));
    assert!(album.contains(" meta.json\n"));
    assert!(album.contains(" original/p001.jpg\n"));
    assert!(!album.contains("pages/"));
    let ana = listing("drafts/Ana")?;
    assert!(ana.contains(" pages/x.png\n"));
    assert!(ana.contains(" sketch 1.png\n"));
    assert!(listing("drafts")?.ends_with(" index.json\n"));
    for (_, bytes) in &output {
        assert!(!String::from_utf8_lossy(bytes).contains(".DS_Store"));
    }
    Ok(())
}

/// Any discovery order, with any mix of NFC and NFD names, gives the same bytes.
#[test]
fn order_and_normalization_do_not_matter() -> Result<()> {
    let (description, expected) = baseline()?;
    let files = tree();
    for seed in 1..=300u64 {
        let mut rng = XorShift(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut shuffled: Vec<(String, Vec<u8>)> = files
            .iter()
            .map(|(path, bytes)| (rng.respell(path), bytes.clone()))
            .collect();
        rng.shuffle(&mut shuffled);
        let output = publish(&description, &file_set(&shuffled)?)?;
        ensure!(output == expected, "seed {seed} gave other bytes");
    }
    Ok(())
}

/// The NFD names really are different strings, so the test above tests something.
#[test]
fn the_tree_has_names_that_decompose() {
    let decomposing = tree()
        .iter()
        .filter(|(path, _)| path.nfd().collect::<String>() != *path)
        .count();
    assert!(decomposing >= 2 * ALBUM_FILES.len() + 2);
}

/// Writes `files` under `root`, with each name spelled as `spell` says.
fn write_tree(
    root: &Path,
    files: &[(String, Vec<u8>)],
    spell: impl Fn(&str) -> String,
) -> Result<()> {
    for (path, bytes) in files {
        let on_disk = root.join(spell(path));
        if let Some(parent) = on_disk.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(on_disk, bytes)?;
    }
    Ok(())
}

/// Real files on disk, named in NFC or in NFD, walked and hashed on several threads, give the
/// same bytes as the tree in memory.
#[test]
fn files_on_disk_give_the_same_bytes() -> Result<()> {
    let (description, expected) = baseline()?;
    let files = tree();
    let dir = tempfile::tempdir()?;
    let composed = dir.path().join("nfc");
    let decomposed = dir.path().join("nfd");
    write_tree(&composed, &files, |path| path.nfc().collect())?;
    write_tree(&decomposed, &files, |path| path.nfd().collect())?;

    for root in [&composed, &decomposed] {
        let scanned = scan(root, &description.ignore)?;
        assert_eq!(
            publish(&description, &scanned)?,
            expected,
            "{}",
            root.display()
        );
    }
    Ok(())
}

/// Every file of `listings`, by its path in the chonk. A file in two listings is an error.
fn flatten(
    listings: &BTreeMap<crate::CutPoint, crate::Listing>,
) -> Result<BTreeMap<ChonkPath, ListedFile>> {
    let mut flattened = BTreeMap::new();
    let files = listings.iter().flat_map(|(cut_point, listing)| {
        let in_chonk = |(relative, entry)| (cut_point.file_path(relative), entry);
        listing.files.iter().map(in_chonk)
    });
    for (path, entry) in files {
        ensure!(
            flattened.insert(path.clone(), *entry).is_none(),
            "{path} is in two listings"
        );
    }
    Ok(flattened)
}

/// Changing `cut` regroups the same files into other listings: every file keeps its path in the
/// chonk and its hash, so a regrouping does not upload any data.
#[test]
fn recutting_moves_no_data() -> Result<()> {
    let description = Description::parse(DESCRIPTION)?;
    let files = file_set(&tree())?;
    let published: BTreeMap<ChonkPath, ListedFile> = files
        .files()
        .iter()
        .filter(|(path, _)| !description.ignores(path))
        .map(|(path, entry)| (path.clone(), ListedFile::from(*entry)))
        .collect();

    let mut previous_cut_points = None;
    for patterns in [
        vec![],
        vec!["*"],
        vec!["*", "*/pages", "drafts/*"],
        vec!["*/*"],
    ] {
        let cuts = Cuts {
            patterns: patterns
                .iter()
                .map(|pattern| CutPattern::new(pattern))
                .collect::<crate::Result<_>>()?,
        };
        let recut = Description {
            cuts,
            ..description.clone()
        };
        let listings = recut.group(&files);
        assert_eq!(flatten(&listings)?, published, "cut = {patterns:?}");
        let cut_points: BTreeSet<String> = listings.keys().map(ToString::to_string).collect();
        assert_ne!(
            Some(&cut_points),
            previous_cut_points.as_ref(),
            "cut = {patterns:?} changed nothing"
        );
        previous_cut_points = Some(cut_points);
    }
    Ok(())
}
