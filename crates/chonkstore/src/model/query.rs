//! A path argument of a chonkstore command: a chonk, or a cut point, directory or file in one.

use super::cut::CutPoint;
use super::locations::Locations;
use super::lock::LockFile;
use super::path::{ChonkName, ChonkPath};
use crate::error::Result;

/// A chonk, and the part of it asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// The chonk.
    pub chonk: ChonkName,
    /// The part of it.
    pub within: Within,
}

/// What part of a chonk was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Within {
    /// All of it.
    Chonk,
    /// Its root cut point, asked for as `<chonk>/.`.
    Root,
    /// A cut point, a directory above cut points, or a directory or file below a cut point.
    Path(ChonkPath),
}

impl Within {
    /// The part as a path in the chonk, written after `<chonk>/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Chonk => "",
            Self::Root => ".",
            Self::Path(path) => path.as_str(),
        }
    }
}

/// Which files of one cut point a query asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// Every file of the cut point.
    Whole,
    /// Only the files at or below this path, relative to the cut point. The path may name a
    /// directory or a single file.
    Within(ChonkPath),
}

impl Part {
    /// Whether the file at `relative`, a path in the cut point's listing, is asked for.
    #[must_use]
    pub fn contains(&self, relative: &ChonkPath) -> bool {
        match self {
            Self::Whole => true,
            Self::Within(path) => relative.is_within(path),
        }
    }
}

impl Query {
    /// Splits what was asked for into a chonk and a part of it. Empty text asks for every
    /// chonk, and gives `None`.
    ///
    /// A leading chonk tree directory, which `locations` names, and a trailing `/` are allowed, so
    /// that a path can be pasted from the chonk tree. `<chonk>/.` asks for the root cut point.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the first
    /// component is not a chonk name that [`ChonkName::new`] accepts, or the rest is not a path
    /// that [`ChonkPath::new`] accepts.
    ///
    /// # Examples
    ///
    /// ```
    /// use chonkstore::{Locations, Query, Within};
    ///
    /// let locations = Locations::default();
    /// let query = Query::parse(".chonks/photos/album-a/", &locations)?;
    /// let query = query.expect("the text names a chonk");
    /// assert_eq!(query.chonk.as_str(), "photos");
    /// assert_eq!(query.within.as_str(), "album-a");
    /// assert_eq!(Query::parse("", &locations)?, None);
    /// # Ok::<(), chonkstore::Error>(())
    /// ```
    pub fn parse(text: &str, locations: &Locations) -> Result<Option<Self>> {
        let tree_dir = locations.tree_dir();
        let text = text.strip_prefix("./").unwrap_or(text);
        let text = text.trim_end_matches('/');
        if text == tree_dir {
            return Ok(None);
        }
        let text = text
            .strip_prefix(tree_dir)
            .and_then(|rest| rest.strip_prefix('/'))
            .unwrap_or(text);
        if text.is_empty() {
            return Ok(None);
        }
        if let Some(chonk) = text.strip_suffix("/.")
            && !chonk.contains('/')
        {
            let chonk = ChonkName::new(chonk)?;
            return Ok(Some(Self {
                chonk,
                within: Within::Root,
            }));
        }
        let path = ChonkPath::new(text)?;
        let mut components = path.components();
        let chonk = ChonkName::new(components.next().unwrap_or_default())?;
        let rest: Vec<&str> = components.collect();
        let within = if rest.is_empty() {
            Within::Chonk
        } else {
            Within::Path(ChonkPath::new(&rest.join("/"))?)
        };
        Ok(Some(Self { chonk, within }))
    }

    /// Whether the cut point `cut_point` lies in the part asked for, so that all of it is asked
    /// for.
    #[must_use]
    pub fn covers(&self, cut_point: &CutPoint) -> bool {
        match (&self.within, cut_point) {
            (Within::Chonk, _) | (Within::Root, CutPoint::Root) => true,
            (Within::Root, CutPoint::Dir(_)) | (Within::Path(_), CutPoint::Root) => false,
            (Within::Path(below), CutPoint::Dir(dir)) => dir.is_within(below),
        }
    }

    /// The cut points of `lock` that hold files the query asks for, and which of their files.
    ///
    /// Those at or below the query are asked for whole. Unless the query's path is a cut point
    /// itself, the deepest cut point above it, which is the root when no directory above it is
    /// one, holds the files at or below the path that no deeper cut point takes.
    #[must_use]
    pub fn parts(&self, lock: &LockFile) -> Vec<(CutPoint, Part)> {
        let mut parts: Vec<(CutPoint, Part)> = lock
            .lines
            .keys()
            .filter(|cut_point| self.covers(cut_point))
            .map(|cut_point| (cut_point.clone(), Part::Whole))
            .collect();
        if let Within::Path(below) = &self.within
            && !lock.lines.contains_key(&CutPoint::Dir(below.clone()))
            && let Some(above) = lock.cut_point_above(below)
            && let Some(relative) = above.relative(below)
        {
            parts.push((above, Part::Within(relative)));
        }
        parts
    }
}

#[cfg(test)]
mod test {
    use anyhow::{Context, Result};

    use super::{Part, Query, Within};
    use crate::model::cut::CutPoint;
    use crate::model::locations::Locations;
    use crate::model::lock::{LockFile, LockLine};
    use crate::model::path::ChonkPath;

    const A: &str = "87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7";

    fn lock(paths: &[&str]) -> Result<LockFile> {
        let mut lock = LockFile::default();
        for path in paths {
            let line = LockLine {
                listing: A.parse()?,
                bytes: 1,
                files: 1,
                changed: "2026-12-12".parse()?,
            };
            lock.lines.insert(CutPoint::parse(path)?, line);
        }
        Ok(lock)
    }

    fn parts(query: &str, lock: &LockFile) -> Result<Vec<String>> {
        let query = Query::parse(query, &Locations::default())?.context("no chonk")?;
        Ok(query
            .parts(lock)
            .into_iter()
            .map(|(cut_point, part)| match part {
                Part::Whole => format!("{cut_point}"),
                Part::Within(path) => format!("{cut_point} within {path}"),
            })
            .collect())
    }

    #[test]
    fn text_is_split_into_a_chonk_and_a_part() -> Result<()> {
        let locations = Locations::default();
        let parse = |text: &str| Query::parse(text, &locations);
        assert!(parse("")?.is_none());
        assert!(parse(".chonks/")?.is_none());
        assert!(parse("./.chonks")?.is_none());
        let query = parse(".chonks/photos/a b/")?.context("no chonk")?;
        assert_eq!(query.chonk.to_string(), "photos");
        assert_eq!(query.within, Within::Path(ChonkPath::new("a b")?));
        let query = parse("photos")?.context("no chonk")?;
        assert_eq!(query.chonk.to_string(), "photos");
        assert_eq!(query.within, Within::Chonk);
        let query = parse("photos/.")?.context("no chonk")?;
        assert_eq!(query.chonk.to_string(), "photos");
        assert_eq!(query.within, Within::Root);
        assert!(parse("photos/a/.").is_err());
        assert!(parse("/photos").is_err());
        assert!(parse("photos/../x").is_err());
        assert!(parse(".hidden").is_err());
        Ok(())
    }

    /// The chonk tree a path is pasted from is the one the caller's locations name.
    #[test]
    fn the_chonk_tree_of_the_locations_is_the_prefix_that_is_allowed() -> Result<()> {
        let locations = Locations::new("locks", "data/tree")?;
        let query = Query::parse("data/tree/photos/a", &locations)?.context("no chonk")?;
        assert_eq!(query.chonk.to_string(), "photos");
        assert_eq!(query.within, Within::Path(ChonkPath::new("a")?));
        assert!(Query::parse("data/tree/", &locations)?.is_none());
        // A name that only starts like the chonk tree is a chonk.
        let query = Query::parse("data/treehouse", &locations)?.context("no chonk")?;
        assert_eq!(query.chonk.to_string(), "data");
        // The default chonk tree is not this repository's, and a chonk may not start with `.`.
        assert!(Query::parse(".chonks/photos", &locations).is_err());
        Ok(())
    }

    #[test]
    fn each_kind_of_path_asks_for_its_cut_points() -> Result<()> {
        let lock = lock(&[".", "a", "a/b/c", "d"])?;
        assert_eq!(parts("s", &lock)?, [".", "a", "a/b/c", "d"]);
        assert_eq!(parts("s/.", &lock)?, ["."]);
        // A cut point, with a deeper one below it.
        assert_eq!(parts("s/a", &lock)?, ["a", "a/b/c"]);
        // A directory above a cut point, in another cut point's files.
        assert_eq!(parts("s/a/b", &lock)?, ["a/b/c", "a within b"]);
        // A file below a cut point.
        assert_eq!(parts("s/d/x.txt", &lock)?, ["d within x.txt"]);
        // A path no directory above is cut at falls to the root.
        assert_eq!(parts("s/e/f", &lock)?, [". within e/f"]);
        let rootless = parts("s/e", &self::lock(&["a"])?)?;
        assert!(rootless.is_empty(), "{rootless:?}");
        Ok(())
    }
}
