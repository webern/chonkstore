//! Cut points: the directories of a chonk that are each tracked as one unit, with one lock line.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use super::listing::{ListedFile, Listing};
use super::path::ChonkPath;
use crate::error::{InContext, Result, error};

/// A directory inside a chonk that is tracked as one unit, or the chonk's root.
///
/// The root cut point holds every file that no matching directory is above. A lock file writes it
/// as `.`, and cut points sort by the bytes of what the lock file writes.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum CutPoint {
    /// The root of the chonk.
    Root,
    /// A directory of the chonk, by its path in the chonk.
    Dir(ChonkPath),
}

impl CutPoint {
    /// Reads a cut point as a lock file writes it.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `text` is neither
    /// `.` nor a path that [`ChonkPath::new`] accepts and that is already in Unicode NFC.
    pub fn parse(text: &str) -> Result<Self> {
        if text == "." {
            return Ok(Self::Root);
        }
        let path = ChonkPath::new(text)?;
        if path.as_str() != text {
            return Err(error!(InvalidInput, "{text:?} is not in Unicode NFC"));
        }
        Ok(Self::Dir(path))
    }

    /// The deepest of the cut points `is_one` accepts that is above `path`: a directory above it,
    /// or the root when no directory is one.
    pub fn deepest_above(path: &ChonkPath, is_one: impl Fn(&CutPoint) -> bool) -> Option<CutPoint> {
        path.ancestors()
            .map(CutPoint::Dir)
            .chain([CutPoint::Root])
            .find(|cut_point| is_one(cut_point))
    }

    /// Whether one of the two is at or above the other.
    #[must_use]
    pub fn overlaps(&self, other: &CutPoint) -> bool {
        match (self, other) {
            (Self::Root, _) | (_, Self::Root) => true,
            (Self::Dir(one), Self::Dir(other)) => one.is_within(other) || other.is_within(one),
        }
    }

    /// The cut point as a lock file writes it: `.` for the root, and otherwise the path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Root => ".",
            Self::Dir(path) => path.as_str(),
        }
    }

    /// The path in this cut point's listing of the file at `path` in the chonk, if it is below the
    /// cut point. It undoes [`CutPoint::file_path`].
    #[must_use]
    pub fn relative(&self, path: &ChonkPath) -> Option<ChonkPath> {
        match self {
            Self::Root => Some(path.clone()),
            Self::Dir(dir) => path.strip_prefix(dir),
        }
    }

    /// The path in the chonk of a file whose path in this cut point's listing is `relative`.
    #[must_use]
    pub fn file_path(&self, relative: &ChonkPath) -> ChonkPath {
        match self {
            Self::Root => relative.clone(),
            Self::Dir(dir) => dir.join(relative),
        }
    }
}

impl Ord for CutPoint {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl PartialOrd for CutPoint {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for CutPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for CutPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// One component of a cut pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    /// `*`, which matches any one component.
    Any,
    /// A name, which matches only itself.
    Name(String),
}

/// A pattern from a chonk description's `cut` list, such as `*` or `printed/*/*`.
///
/// It matches a directory with as many components as it has, each matching in turn. A `*` is a
/// whole component: `p*` is refused rather than read as a prefix, so that a pattern means one thing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutPattern {
    text: String,
    parts: Vec<Part>,
}

impl CutPattern {
    /// Reads a pattern as a description writes it.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `text` is not a
    /// path that [`ChonkPath::new`] accepts, or if a component holds a `*` and anything else.
    pub fn new(text: &str) -> Result<Self> {
        let pattern = || format!("the cut pattern {text:?}");
        let path = ChonkPath::new(text).in_context(pattern)?;
        let parts = path
            .components()
            .map(|component| match component {
                "*" => Ok(Part::Any),
                name if name.contains('*') => Err(error!(
                    InvalidInput,
                    "a `*` must be a whole component, as in `a/*`"
                )
                .in_context(pattern())),
                name => Ok(Part::Name(name.to_owned())),
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            text: path.as_str().to_owned(),
            parts,
        })
    }

    fn matches(&self, dir: &ChonkPath) -> bool {
        dir.components().count() == self.parts.len() && self.starts_like(dir)
    }

    /// Whether the pattern could match a directory strictly below `dir`: it is longer than `dir`,
    /// and its first components match those of `dir`.
    fn reaches_below(&self, dir: &ChonkPath) -> bool {
        self.parts.len() > dir.components().count() && self.starts_like(dir)
    }

    /// Whether each component of `dir` matches the pattern's component in the same place.
    fn starts_like(&self, dir: &ChonkPath) -> bool {
        self.parts
            .iter()
            .zip(dir.components())
            .all(|(part, component)| match part {
                Part::Any => true,
                Part::Name(name) => name == component,
            })
    }
}

impl fmt::Display for CutPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// Where a chonk is cut into cut points: the patterns of its description's `cut` list.
///
/// # Examples
///
/// ```
/// use chonkstore::{ChonkPath, CutPattern, Cuts};
///
/// let cuts = Cuts {
///     patterns: vec![CutPattern::new("*")?],
/// };
/// let cut_point = cuts.cut_point_of(&ChonkPath::new("album/pages/p1.jpg")?);
/// assert_eq!(cut_point.as_str(), "album");
/// # Ok::<(), chonkstore::Error>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cuts {
    /// The patterns, in any order.
    pub patterns: Vec<CutPattern>,
}

impl Cuts {
    /// The cut point a file belongs to: the deepest directory above it that a pattern matches, or
    /// the root when none does. Every file belongs to exactly one.
    #[must_use]
    pub fn cut_point_of(&self, file: &ChonkPath) -> CutPoint {
        file.ancestors()
            .find(|dir| self.patterns.iter().any(|pattern| pattern.matches(dir)))
            .map_or(CutPoint::Root, CutPoint::Dir)
    }

    /// The cut point that holds the directory `dir` and the files directly in it: `dir` itself when
    /// a pattern matches it, or else the cut point a file in it belongs to.
    #[must_use]
    pub fn cut_point_of_dir(&self, dir: &ChonkPath) -> CutPoint {
        std::iter::once(dir.clone())
            .chain(dir.ancestors())
            .find(|dir| self.patterns.iter().any(|pattern| pattern.matches(dir)))
            .map_or(CutPoint::Root, CutPoint::Dir)
    }

    /// Whether every file that could be below `cut_point` belongs to it under these cuts, which is
    /// known without asking which files those are.
    ///
    /// It is true for a directory a pattern matches when no pattern could match a directory below
    /// it. It is never true of the root, whose files could be anywhere. A cut point it is false for
    /// may still keep all of its files, and only its listing can tell.
    #[must_use]
    pub fn keeps(&self, cut_point: &CutPoint) -> bool {
        let CutPoint::Dir(dir) = cut_point else {
            return false;
        };
        self.patterns.iter().any(|pattern| pattern.matches(dir))
            && !self
                .patterns
                .iter()
                .any(|pattern| pattern.reaches_below(dir))
    }

    /// Sorts `files`, by path in the chonk, into one listing per cut point. A cut point with no
    /// files does not have a listing.
    pub fn group<'a, E: Copy + Into<ListedFile> + 'a>(
        &self,
        files: impl IntoIterator<Item = (&'a ChonkPath, &'a E)>,
    ) -> BTreeMap<CutPoint, Listing> {
        let mut listings: BTreeMap<CutPoint, Listing> = BTreeMap::new();
        for (path, entry) in files {
            let cut_point = self.cut_point_of(path);
            let relative = cut_point.relative(path);
            // cut_point_of only ever answers a directory above the path, so there is always a
            // relative path.
            if let Some(relative) = relative {
                listings
                    .entry(cut_point)
                    .or_default()
                    .files
                    .insert(relative, (*entry).into());
            }
        }
        listings
    }
}

#[cfg(test)]
mod test {
    use anyhow::Result;

    use super::{CutPattern, CutPoint, Cuts};
    use crate::model::path::ChonkPath;

    fn cuts(patterns: &[&str]) -> Result<Cuts> {
        Ok(Cuts {
            patterns: patterns
                .iter()
                .map(|pattern| CutPattern::new(pattern))
                .collect::<crate::Result<_>>()?,
        })
    }

    fn cut_point_of(cuts: &Cuts, file: &str) -> Result<String> {
        Ok(cuts.cut_point_of(&ChonkPath::new(file)?).to_string())
    }

    #[test]
    fn a_star_must_be_a_whole_component() -> Result<()> {
        for good in ["*", "a", "a/*", "*/pages", "printed/*/*", "a b/*"] {
            assert_eq!(CutPattern::new(good)?.to_string(), good);
        }
        for bad in ["", ".", "/*", "*/", "a/../b", "p*", "*.pdf", "**"] {
            assert!(CutPattern::new(bad).is_err(), "{bad:?} was accepted");
        }
        Ok(())
    }

    #[test]
    fn one_star_cuts_every_top_level_directory() -> Result<()> {
        let cuts = cuts(&["*"])?;
        assert_eq!(cut_point_of(&cuts, "album-a/meta.json")?, "album-a");
        assert_eq!(cut_point_of(&cuts, "album-a/pages/p001.jpg")?, "album-a");
        assert_eq!(cut_point_of(&cuts, "a b/c d/e f")?, "a b");
        assert_eq!(cut_point_of(&cuts, "README.txt")?, ".");
        Ok(())
    }

    #[test]
    fn different_depths_in_different_places() -> Result<()> {
        let cuts = cuts(&["drafts/*", "printed/*/*"])?;
        assert_eq!(cut_point_of(&cuts, "drafts/ana/a.png")?, "drafts/ana");
        assert_eq!(cut_point_of(&cuts, "drafts/ana/x/a.png")?, "drafts/ana");
        assert_eq!(
            cut_point_of(&cuts, "printed/2024/may/p1.jpg")?,
            "printed/2024/may"
        );
        // Above the depth the pattern names, nothing matches.
        assert_eq!(cut_point_of(&cuts, "printed/2024/notes.txt")?, ".");
        assert_eq!(cut_point_of(&cuts, "drafts/index.json")?, ".");
        assert_eq!(cut_point_of(&cuts, "other/ana/a.png")?, ".");
        Ok(())
    }

    #[test]
    fn the_deepest_match_wins() -> Result<()> {
        let cuts = cuts(&["*", "*/pages"])?;
        assert_eq!(cut_point_of(&cuts, "work/pages/p001.jpg")?, "work/pages");
        assert_eq!(
            cut_point_of(&cuts, "work/pages/big/p001.jpg")?,
            "work/pages"
        );
        assert_eq!(cut_point_of(&cuts, "work/meta.json")?, "work");
        assert_eq!(cut_point_of(&cuts, "work/original/scan.pdf")?, "work");
        // The order of the patterns does not matter.
        let reversed = super::Cuts {
            patterns: cuts.patterns.iter().rev().cloned().collect(),
        };
        assert_eq!(
            cut_point_of(&reversed, "work/pages/p001.jpg")?,
            "work/pages"
        );
        Ok(())
    }

    #[test]
    fn no_patterns_put_everything_at_the_root() -> Result<()> {
        let cuts = Cuts::default();
        assert_eq!(cut_point_of(&cuts, "a/b/c")?, ".");
        Ok(())
    }

    /// A pattern names a directory: a file with the pattern's name is not a cut point.
    #[test]
    fn a_file_is_never_a_cut_point() -> Result<()> {
        let cuts = cuts(&["*"])?;
        assert_eq!(cut_point_of(&cuts, "lonely.txt")?, ".");
        Ok(())
    }

    #[test]
    fn cut_points_sort_by_what_the_lock_file_writes() -> Result<()> {
        let mut cut_points = [
            CutPoint::parse("b")?,
            CutPoint::Root,
            CutPoint::parse("a b")?,
            CutPoint::parse("-x")?,
            CutPoint::parse("a/b")?,
        ];
        cut_points.sort();
        let written: Vec<&str> = cut_points.iter().map(CutPoint::as_str).collect();
        // A space and a dash sort before `.`, and a space before `/`.
        assert_eq!(written, ["-x", ".", "a b", "a/b", "b"]);
        assert!(CutPoint::parse("Cre\u{300}me").is_err());
        Ok(())
    }

    #[test]
    fn file_paths_come_back_from_listings() -> Result<()> {
        let relative = ChonkPath::new("pages/p1.jpg")?;
        assert_eq!(CutPoint::Root.file_path(&relative).as_str(), "pages/p1.jpg");
        let dir = CutPoint::parse("work")?;
        assert_eq!(dir.file_path(&relative).as_str(), "work/pages/p1.jpg");
        Ok(())
    }

    #[test]
    fn a_cut_point_keeps_its_files_when_no_pattern_reaches_below_it() -> Result<()> {
        let keeps = |patterns: &[&str], cut_point: &str| -> Result<bool> {
            Ok(cuts(patterns)?.keeps(&CutPoint::parse(cut_point)?))
        };
        assert!(keeps(&["*"], "work")?);
        assert!(!keeps(&["*"], ".")?);
        assert!(!keeps(&["*"], "a/b")?);
        assert!(!keeps(&["printed/*"], "work")?);
        assert!(!keeps(&["*", "work/pages"], "work")?);
        assert!(keeps(&["*", "work/pages"], "other")?);
        assert!(keeps(&["*", "work/pages"], "work/pages")?);
        assert!(keeps(&["drafts/*", "printed/*/*"], "drafts/a")?);
        assert!(!keeps(&["*", "*/*"], "a")?);

        let cuts = cuts(&["*", "work/pages"])?;
        let of_dir = |dir: &str| -> Result<String> {
            Ok(cuts.cut_point_of_dir(&ChonkPath::new(dir)?).to_string())
        };
        assert_eq!(of_dir("work")?, "work");
        assert_eq!(of_dir("work/pages")?, "work/pages");
        assert_eq!(of_dir("work/pages/big")?, "work/pages");
        assert_eq!(of_dir("work/original")?, "work");
        Ok(())
    }
}
