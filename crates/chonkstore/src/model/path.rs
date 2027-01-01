//! The names the chonkstore gives to chonks and to the files in them.

use std::fmt;
use std::path::{Component, Path};

use unicode_normalization::UnicodeNormalization;

use crate::error::{InContext, Result, error};

/// A path inside a chonk, or inside one of its cut points, in the one form the store writes it.
///
/// The form is relative, separated by `/`, and in Unicode NFC. Every component is non-empty and is
/// neither `.` nor `..`, and no character is a control character. A Mac hands back names in a
/// decomposed form (NFD) when they were created that way, so every name is normalized as it comes
/// in. That is what makes the same files give the same listing on every machine.
///
/// Paths order by their bytes, which is the order lock files and listings are sorted in.
///
/// # Examples
///
/// ```
/// use chonkstore::ChonkPath;
///
/// let path = ChonkPath::new("album/pages/p 1.jpg")?;
/// assert_eq!(path.file_name(), "p 1.jpg");
/// assert!(ChonkPath::new("album/../secrets").is_err());
/// # Ok::<(), chonkstore::Error>(())
/// ```
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChonkPath(String);

impl ChonkPath {
    /// Normalizes `text` to NFC and checks it against the path rules.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `text` is empty or
    /// absolute, holds a control character, or has a component that is empty, `.` or `..`.
    pub fn new(text: &str) -> Result<Self> {
        let normalized: String = text.nfc().collect();
        if normalized.is_empty() {
            return Err(error!(
                InvalidInput,
                "a path in the chonkstore cannot be empty"
            ));
        }
        if let Some(bad) = normalized.chars().find(|c| c.is_control()) {
            return Err(error!(
                InvalidInput,
                "{text:?} contains the control character {bad:?}, which the chonkstore refuses"
            ));
        }
        if normalized.starts_with('/') {
            return Err(error!(
                InvalidInput,
                "{text:?} is absolute; a path in the chonkstore is relative"
            ));
        }
        for component in normalized.split('/') {
            match component {
                "" => {
                    return Err(error!(
                        InvalidInput,
                        "{text:?} has an empty component; it may not start or end with `/` or \
                         hold `//`"
                    ));
                }
                "." | ".." => {
                    return Err(error!(
                        InvalidInput,
                        "{text:?} has a `{component}` component, which the chonkstore refuses"
                    ));
                }
                _ => {}
            }
        }
        Ok(Self(normalized))
    }

    /// The path of a file found on disk, given relative to the directory it was found in.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `relative` is
    /// absolute, holds a `.` or `..` component, is not UTF-8, or breaks a rule of
    /// [`ChonkPath::new`].
    pub fn from_relative(relative: &Path) -> Result<Self> {
        let mut components = Vec::new();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(error!(
                    InvalidInput,
                    "{} is not a plain relative path",
                    relative.display()
                ));
            };
            let name = name
                .to_str()
                .ok_or_else(|| error!(InvalidInput, "{} is not valid UTF-8", relative.display()))?;
            components.push(name);
        }
        Self::new(&components.join("/"))
    }

    /// The path as text, in NFC and separated by `/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The components of the path, first to last.
    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    /// The last component.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    /// Every directory above this path, nearest first: `a/b` and `a` for `a/b/c`.
    pub fn ancestors(&self) -> impl Iterator<Item = ChonkPath> {
        std::iter::successors(Some(self.as_str()), |path| {
            path.rsplit_once('/').map(|(dir, _)| dir)
        })
        .skip(1)
        .map(|dir| ChonkPath(dir.to_owned()))
    }

    /// What is left of this path below `dir`, if `dir` is above it.
    #[must_use]
    pub fn strip_prefix(&self, dir: &ChonkPath) -> Option<ChonkPath> {
        let rest = self.0.strip_prefix(dir.as_str())?.strip_prefix('/')?;
        Some(ChonkPath(rest.to_owned()))
    }

    /// `relative` below this path.
    #[must_use]
    pub fn join(&self, relative: &ChonkPath) -> ChonkPath {
        ChonkPath(format!("{}/{}", self.0, relative.0))
    }

    /// Whether this path is `dir` or below it.
    #[must_use]
    pub fn is_within(&self, dir: &ChonkPath) -> bool {
        self == dir || self.strip_prefix(dir).is_some()
    }

    /// The path as a file system that ignores case sees it. A Mac's does, so two paths with the
    /// same key cannot both exist in one chonk tree.
    ///
    /// It lowercases, which is not quite the case folding APFS does: a few letters fold to more
    /// than their lowercase, such as `ß` to `ss`, and two names that differ only that way are not
    /// caught here. On a Mac the second of them would replace the first when fetched.
    #[must_use]
    pub fn case_key(&self) -> String {
        self.0.to_lowercase().nfc().collect()
    }
}

impl fmt::Display for ChonkPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ChonkPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

/// The name of a chonk: one path component that does not start with `.`.
///
/// It names the chonk's directory in the chonk tree, and its two files in git, `<name>.lock` and
/// `<name>.toml`. A leading `.` is refused so that no chonk can take the name of the hidden
/// directory in the chonk tree where chonkstore keeps its records.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChonkName(String);

impl ChonkName {
    /// Checks `text` against the rules for a chonk's name. Unlike a path, it must already be NFC,
    /// because it is also a file name in git and is looked up as it is written.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `text` is not one
    /// path component in NFC, breaks a rule of [`ChonkPath::new`], or starts with `.`.
    pub fn new(text: &str) -> Result<Self> {
        let not_a_name = || format!("{text:?} is not a chonk name");
        let path = ChonkPath::new(text).in_context(not_a_name)?;
        if path.as_str() != text {
            return Err(error!(InvalidInput, "it is not in Unicode NFC").in_context(not_a_name()));
        }
        if text.contains('/') {
            return Err(
                error!(InvalidInput, "it must be a single path component").in_context(not_a_name())
            );
        }
        if text.starts_with('.') {
            return Err(error!(InvalidInput, "it may not start with `.`").in_context(not_a_name()));
        }
        Ok(Self(text.to_owned()))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChonkName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ChonkName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod test {
    use std::path::Path;

    use anyhow::Result;

    use super::{ChonkName, ChonkPath};

    #[test]
    fn names_are_stored_in_nfc() -> Result<()> {
        // "Crème/naïve" with è and ï decomposed into a letter and a combining mark.
        let decomposed = "Cre\u{300}me/nai\u{308}ve";
        let composed = "Cr\u{e8}me/na\u{ef}ve";
        assert_ne!(decomposed, composed);
        assert_eq!(ChonkPath::new(decomposed)?.as_str(), composed);
        assert_eq!(ChonkPath::new(decomposed)?, ChonkPath::new(composed)?);
        // Hangul syllables decompose into jamo.
        assert_eq!(ChonkPath::new("\u{1100}\u{1161}")?.as_str(), "\u{ac00}");
        Ok(())
    }

    #[test]
    fn paths_that_break_the_rules_are_refused() -> Result<()> {
        for good in [
            "a",
            "a/b",
            "a b/c d.pdf",
            "back\\slash",
            ".rotated",
            "..hidden",
            "a/.b/c",
        ] {
            assert_eq!(ChonkPath::new(good)?.as_str(), good);
        }
        for bad in [
            "", "/a", "a/", "a//b", ".", "..", "a/./b", "a/../b", "./a", "a/..", "a\nb", "a\rb",
            "a\0b", "a\tb",
        ] {
            assert!(ChonkPath::new(bad).is_err(), "{bad:?} was accepted");
        }
        Ok(())
    }

    #[test]
    fn a_relative_file_system_path_becomes_a_path() -> Result<()> {
        assert_eq!(
            ChonkPath::from_relative(Path::new("a/b c/d"))?.as_str(),
            "a/b c/d"
        );
        assert!(ChonkPath::from_relative(Path::new("/a")).is_err());
        assert!(ChonkPath::from_relative(Path::new("../a")).is_err());
        Ok(())
    }

    #[test]
    fn ancestors_prefixes_and_names_follow_the_components() -> Result<()> {
        let path = ChonkPath::new("a/b c/d.pdf")?;
        let ancestors: Vec<String> = path.ancestors().map(|a| a.to_string()).collect();
        assert_eq!(ancestors, ["a/b c", "a"]);
        assert_eq!(path.file_name(), "d.pdf");
        assert_eq!(ChonkPath::new("top")?.file_name(), "top");
        assert_eq!(ChonkPath::new("top")?.ancestors().count(), 0);

        let dir = ChonkPath::new("a")?;
        let rest = path.strip_prefix(&dir);
        assert_eq!(rest.as_ref().map(ChonkPath::as_str), Some("b c/d.pdf"));
        assert!(path.strip_prefix(&ChonkPath::new("a/b")?).is_none());
        assert!(path.strip_prefix(&path).is_none());
        assert!(path.is_within(&path));
        assert!(path.is_within(&dir));
        assert!(!dir.is_within(&path));
        assert_eq!(dir.join(&ChonkPath::new("b c/d.pdf")?), path);
        Ok(())
    }

    #[test]
    fn chonk_names_are_one_plain_component() -> Result<()> {
        assert_eq!(ChonkName::new("photos")?.to_string(), "photos");
        for bad in ["", ".hidden", "a/b", "a\nb", "Cre\u{300}me", ".."] {
            assert!(ChonkName::new(bad).is_err(), "{bad:?} was accepted");
        }
        let message = ChonkName::new("a/b").err().map(|error| error.to_string());
        assert_eq!(
            message.as_deref(),
            Some("invalid input: \"a/b\" is not a chonk name: it must be a single path component")
        );
        Ok(())
    }
}
