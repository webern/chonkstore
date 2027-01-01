//! The chonk description: a TOML file in git that says what a chonk is, where it came from, and
//! where its cut points fall.

use std::collections::{BTreeMap, BTreeSet};

use toml::{Table, Value};
use unicode_normalization::UnicodeNormalization;

use super::cut::{CutPattern, CutPoint, Cuts};
use super::files::FileSet;
use super::listing::{ListedFile, Listing};
use super::path::ChonkPath;
use crate::error::{InContext, Result, error};

/// A chonk's description, written by a person or an agent. In git it is the file `<chonk>.toml` in
/// the lock directory.
///
/// ```toml
/// about = "Scanned field notebooks: originals, page images and metadata."
/// source = "The survey archive. Each notebook's meta.json keeps where it was scanned."
/// cut = ["*"]
/// ignore = [".DS_Store"]
///
/// [notes]
/// "notebook-a" = "Water damaged; pages 3 to 5 are missing."
/// ```
///
/// `about` and `source` are required. A key it does not know is refused, so that a misspelt `cut`
/// is an error and not a chonk with no cut points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    /// What the chonk is.
    pub about: String,
    /// Where it came from.
    pub source: String,
    /// Where it is cut into cut points.
    pub cuts: Cuts,
    /// File names that are never published, wherever they are. Each is in Unicode NFC.
    pub ignore: BTreeSet<String>,
    /// Notes on individual paths in the chonk.
    pub notes: BTreeMap<ChonkPath, String>,
}

impl Description {
    /// Reads a description from the text of its file.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `text` is not
    /// TOML, lacks `about` or `source`, has a key or a value it does not understand, or names a
    /// cut pattern, an ignored name or a path that breaks their rules.
    pub fn parse(text: &str) -> Result<Self> {
        let mut table = text
            .parse::<Table>()
            .map_err(|error| error!(InvalidInput, source = error, "it is not valid TOML"))?;
        let about = required_text(&mut table, "about")?;
        let source = required_text(&mut table, "source")?;
        let cuts = Cuts {
            patterns: strings(&mut table, "cut")?
                .iter()
                .map(|pattern| CutPattern::new(pattern))
                .collect::<Result<_>>()?,
        };
        let ignore = strings(&mut table, "ignore")?
            .iter()
            .map(|name| ignored_name(name))
            .collect::<Result<_>>()?;
        let notes = notes(&mut table)?;
        if let Some(key) = table.keys().next() {
            return Err(error!(
                InvalidInput,
                "unknown key `{key}`; a chonk description has about, source, cut, ignore and notes"
            ));
        }
        Ok(Self {
            about,
            source,
            cuts,
            ignore,
            notes,
        })
    }

    /// Whether a file at `path` is never published, because its name is in `ignore`.
    #[must_use]
    pub fn ignores(&self, path: &ChonkPath) -> bool {
        self.ignore.contains(path.file_name())
    }

    /// Sorts the files the description does not ignore into one listing per cut point.
    #[must_use]
    pub fn group<E: Copy + Into<ListedFile>>(
        &self,
        files: &FileSet<E>,
    ) -> BTreeMap<CutPoint, Listing> {
        self.cuts
            .group(files.files().iter().filter(|(path, _)| !self.ignores(path)))
    }
}

fn required_text(table: &mut Table, key: &str) -> Result<String> {
    match table.remove(key) {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text),
        Some(Value::String(_)) => Err(error!(InvalidInput, "`{key}` is empty")),
        Some(_) => Err(error!(InvalidInput, "`{key}` is not a string")),
        None => Err(error!(
            InvalidInput,
            "`{key}` is missing, and every chonk description needs one"
        )),
    }
}

fn strings(table: &mut Table, key: &str) -> Result<Vec<String>> {
    match table.remove(key) {
        None => Ok(Vec::new()),
        Some(Value::Array(values)) => values
            .into_iter()
            .map(|value| match value {
                Value::String(text) => Ok(text),
                _ => Err(error!(
                    InvalidInput,
                    "`{key}` holds something that is not a string"
                )),
            })
            .collect(),
        Some(_) => Err(error!(InvalidInput, "`{key}` is not a list of strings")),
    }
}

/// The `notes` table: a note for each path it names.
fn notes(table: &mut Table) -> Result<BTreeMap<ChonkPath, String>> {
    match table.remove("notes") {
        None => Ok(BTreeMap::new()),
        Some(Value::Table(notes)) => notes
            .into_iter()
            .map(|(path, note)| {
                let Value::String(note) = note else {
                    return Err(error!(
                        InvalidInput,
                        "`notes`: the note for {path:?} is not a string"
                    ));
                };
                let path = ChonkPath::new(&path).in_context(|| "`notes`")?;
                Ok((path, note))
            })
            .collect(),
        Some(_) => Err(error!(InvalidInput, "`notes` is not a table")),
    }
}

/// An entry of `ignore`: one file name, compared in NFC as paths are.
///
/// It may hold a character the path rules refuse, such as the carriage return in `Icon\r`, the
/// file Finder keeps a folder's custom icon in: such a file is never published, so ignoring it is
/// the only way a chonk tree can hold one.
fn ignored_name(name: &str) -> Result<String> {
    let name: String = name.nfc().collect();
    match name.as_str() {
        "" | "." | ".." => Err(error!(
            InvalidInput,
            "`ignore`: {name:?} is not a file name"
        )),
        _ if name.contains('/') => Err(error!(
            InvalidInput,
            "`ignore`: {name:?} is a path; ignore lists file names"
        )),
        _ => Ok(name),
    }
}

#[cfg(test)]
mod test {
    use anyhow::Result;

    use super::Description;
    use crate::model::path::ChonkPath;

    const EXAMPLE: &str = r#"
about = "Scanned field notebooks: originals, page images and metadata."
source = "The survey archive. Each notebook's meta.json keeps where it was scanned."
cut = ["*"]
ignore = [".DS_Store"]

[notes]
"notebook-a" = "Water damaged; pages 3 to 5 are missing."
"#;

    #[test]
    fn reads_the_example() -> Result<()> {
        let description = Description::parse(EXAMPLE)?;
        assert!(description.about.starts_with("Scanned field"));
        assert!(description.source.starts_with("The survey"));
        assert_eq!(description.cuts.patterns.len(), 1);
        assert!(description.ignores(&ChonkPath::new("a/b/.DS_Store")?));
        assert!(description.ignores(&ChonkPath::new(".DS_Store")?));
        assert!(!description.ignores(&ChonkPath::new(".DS_Store/x")?));
        assert_eq!(
            description
                .notes
                .get(&ChonkPath::new("notebook-a")?)
                .map(String::as_str),
            Some("Water damaged; pages 3 to 5 are missing.")
        );
        Ok(())
    }

    #[test]
    fn only_about_and_source_are_required() -> Result<()> {
        let description = Description::parse("about = \"a\"\nsource = \"b\"\n")?;
        let patterns = &description.cuts.patterns;
        assert!(patterns.is_empty(), "{patterns:?}");
        assert!(description.ignore.is_empty());
        assert!(description.notes.is_empty());
        Ok(())
    }

    #[test]
    fn ignored_names_are_compared_in_nfc() -> Result<()> {
        let description =
            Description::parse("about = \"a\"\nsource = \"b\"\nignore = [\"fu\u{308}r.txt\"]\n")?;
        assert!(description.ignores(&ChonkPath::new("x/f\u{fc}r.txt")?));
        Ok(())
    }

    #[test]
    fn ignored_names_may_break_the_path_rules() -> Result<()> {
        let description =
            Description::parse("about = \"a\"\nsource = \"b\"\nignore = [\"Icon\\r\"]\n")?;
        assert!(description.ignore.contains("Icon\r"));
        Ok(())
    }

    #[test]
    fn refuses_what_it_does_not_understand() {
        let bad = [
            ("no about", "source = \"b\"\n"),
            ("no source", "about = \"a\"\n"),
            ("empty about", "about = \" \"\nsource = \"b\"\n"),
            ("about not a string", "about = 1\nsource = \"b\"\n"),
            (
                "misspelt key",
                "about = \"a\"\nsource = \"b\"\ncuts = [\"*\"]\n",
            ),
            (
                "cut not a list",
                "about = \"a\"\nsource = \"b\"\ncut = \"*\"\n",
            ),
            (
                "cut holds a number",
                "about = \"a\"\nsource = \"b\"\ncut = [1]\n",
            ),
            (
                "bad pattern",
                "about = \"a\"\nsource = \"b\"\ncut = [\"../*\"]\n",
            ),
            (
                "ignore holds a path",
                "about = \"a\"\nsource = \"b\"\nignore = [\"a/b\"]\n",
            ),
            (
                "ignore holds dot dot",
                "about = \"a\"\nsource = \"b\"\nignore = [\"..\"]\n",
            ),
            (
                "ignore holds nothing",
                "about = \"a\"\nsource = \"b\"\nignore = [\"\"]\n",
            ),
            (
                "note not a string",
                "about = \"a\"\nsource = \"b\"\n[notes]\na = 1\n",
            ),
            (
                "note on a bad path",
                "about = \"a\"\nsource = \"b\"\n[notes]\n\"/a\" = \"x\"\n",
            ),
            ("not toml", "about = \n"),
        ];
        for (why, text) in bad {
            assert!(Description::parse(text).is_err(), "accepted: {why}");
        }
    }
}
