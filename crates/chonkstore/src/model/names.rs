//! The names a program goes by: what a person types to run it, the environment variable it reads,
//! and what it calls the files it keeps in a worktree.

use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use super::path::ChonkPath;
use crate::error::{InContext, Result, error};

/// What a person types to run the `chonkstore` command, which is the command of [`Names::default`].
pub const DEFAULT_COMMAND: &str = "chonkstore";

/// The environment variable that the `chonkstore` command reads for a store to use instead of the
/// one in the settings, which is the variable of [`Names::default`].
pub const DEFAULT_STORE_ENV: &str = "CHONKSTORE_STORE";

/// The record directory of [`Names::default`]: the hidden directory of a chonk tree that holds the
/// local index of each chonk, and the file the lock of the worktree is held on.
pub const DEFAULT_STATE_DIR: &str = ".chonkstore";

/// How the name of a temp file ends with [`Names::default`].
///
/// It is also how the name of a temp file ends outside a worktree, whatever the names of the
/// program: in the directory of a [`LocalStore`](crate::LocalStore), in the listing cache and in a
/// backup directory. Programs that go by different names can share those, and each has to know
/// the temp files of the others.
pub const DEFAULT_TEMP_SUFFIX: &str = ".chonkstore-part";

/// The names a program goes by, in the messages it gives a person and in the worktree.
///
/// The `chonkstore` command goes by the names of [`Names::default`]. A program that has the
/// library inside it under a command of its own, such as `ourtool chonk fetch`, says so once, here,
/// and gives the names to its [`Locations`](crate::Locations). Everything that takes the locations
/// then speaks of that program and not of `chonkstore`.
///
/// Two of the names are what a message says:
///
/// - The command is what a person types before `fetch` or `publish`, so a message that advises a
///   fetch says `ourtool chonk fetch photos`.
/// - The variable is the environment variable that names a store to use instead of the one in
///   the settings. It is what [`Openers::open`](crate::Openers::open) reads.
///
/// The other two are what is on disk in a worktree, and a program whose worktrees already have
/// them under other names keeps those:
///
/// - The record directory is the hidden directory in the chonk tree where the local indexes are.
///   [`Names::with_state_dir`] sets it.
/// - The temp suffix ends the name of every temp file written in the chonk tree and the lock
///   directory. [`Names::with_temp_suffix`] sets it.
///
/// The names do not reach outside the worktree. The formats of the files, the layout of a store
/// and the temp files in a store directory, the listing cache or a backup directory are the same
/// for every program, so that programs with different names can share them.
///
/// # Examples
///
/// ```
/// use chonkstore::{Locations, Names};
///
/// let names = Names::new("ourtool chonk", "OURTOOL_CHONK_STORE")?
///     .with_state_dir(".ourtool")?
///     .with_temp_suffix(".ourtool-part")?;
/// let locations = Locations::default().with_names(names);
/// assert_eq!(locations.names().command(), "ourtool chonk");
/// assert_eq!(Locations::default().names().store_env(), "CHONKSTORE_STORE");
/// # Ok::<(), chonkstore::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    command: String,
    store_env: String,
    state_dir: String,
    temp_suffix: String,
}

impl Names {
    /// The names of a program that a person runs as `command`, and that reads the environment
    /// variable `store_env` for a store to use instead of the one in the settings. What it keeps
    /// on disk has the names of [`Names::default`].
    ///
    /// `command` is everything a person types before the name of a chonkstore command: one word,
    /// or several, as `ourtool chonk`.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `command` is
    /// empty, starts or ends with a space or has a control character in it, or if `store_env` is
    /// empty or has `=`, a space or a control character in it.
    pub fn new(command: &str, store_env: &str) -> Result<Self> {
        if command.is_empty() || command.trim() != command || command.contains(char::is_control) {
            return Err(error!(
                InvalidInput,
                "{command:?} cannot be the command a message names: it is empty, starts or ends \
                 with a space, or has a control character in it"
            ));
        }
        let bad = |c: char| c == '=' || c.is_whitespace() || c.is_control();
        if store_env.is_empty() || store_env.contains(bad) {
            return Err(error!(
                InvalidInput,
                "{store_env:?} cannot be the name of an environment variable: it is empty, or has \
                 `=`, a space or a control character in it"
            ));
        }
        Ok(Self {
            command: command.to_owned(),
            store_env: store_env.to_owned(),
            ..Self::default()
        })
    }

    /// The same names with `state_dir` as the record directory, which is a directory in the chonk
    /// tree.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `state_dir` is
    /// not one file name that starts with `.`. The name of a chonk may not start with `.`, so no
    /// chonk can then have the name of the record directory.
    pub fn with_state_dir(mut self, state_dir: &str) -> Result<Self> {
        file_name(state_dir).in_context(|| "the record directory")?;
        if !state_dir.starts_with('.') {
            return Err(error!(
                InvalidInput,
                "the record directory {state_dir:?} does not start with `.`, so a chonk could have \
                 its name"
            ));
        }
        state_dir.clone_into(&mut self.state_dir);
        Ok(self)
    }

    /// The same names with `temp_suffix` as the end of the name of every temp file written in a
    /// worktree.
    ///
    /// A file of a chonk whose name ends in the suffix is taken for a temp file, and is neither
    /// published nor kept, so the suffix should be one that no real file has.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if a name that ends
    /// in `temp_suffix` could not be a file name, as when the suffix is empty or has `/` in it.
    pub fn with_temp_suffix(mut self, temp_suffix: &str) -> Result<Self> {
        file_name(temp_suffix).in_context(|| "the temp suffix")?;
        temp_suffix.clone_into(&mut self.temp_suffix);
        Ok(self)
    }

    /// What a person types to run the program, before the name of a chonkstore command.
    #[must_use]
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The environment variable that names a store to use instead of the one in the settings: a
    /// directory, for a [`LocalStore`](crate::LocalStore), or the address of a bucket, such as
    /// `gs://example-bucket/tmp/run-1`.
    #[must_use]
    pub fn store_env(&self) -> &str {
        &self.store_env
    }

    /// The name of the record directory, which is in the chonk tree.
    #[must_use]
    pub fn state_dir(&self) -> &str {
        &self.state_dir
    }

    /// How the name of every temp file ends that is written in a worktree.
    #[must_use]
    pub fn temp_suffix(&self) -> &str {
        &self.temp_suffix
    }

    /// Whether `file_name` is the name of a temp file of a worktree, which is one that ends in
    /// the temp suffix.
    #[must_use]
    pub fn is_temp(&self, file_name: &str) -> bool {
        file_name.ends_with(&self.temp_suffix)
    }

    /// A new temp name beside `destination`, a file in a worktree, for bytes on their way to it.
    /// It is what a [`Download`](crate::Download) into a chonk tree has as its `temp`.
    ///
    /// The name is hidden and ends in the temp suffix. No two calls in this process give the same
    /// name, and the id of the process in it keeps it apart from the names of other processes.
    #[must_use]
    pub fn temp_path(&self, destination: &Path) -> PathBuf {
        temp_path(destination, &self.temp_suffix)
    }
}

/// The names the `chonkstore` command goes by: [`DEFAULT_COMMAND`], [`DEFAULT_STORE_ENV`],
/// [`DEFAULT_STATE_DIR`] and [`DEFAULT_TEMP_SUFFIX`].
impl Default for Names {
    fn default() -> Self {
        Self {
            command: DEFAULT_COMMAND.to_owned(),
            store_env: DEFAULT_STORE_ENV.to_owned(),
            state_dir: DEFAULT_STATE_DIR.to_owned(),
            temp_suffix: DEFAULT_TEMP_SUFFIX.to_owned(),
        }
    }
}

/// Checks that `text` is one file name: a path of one component that [`ChonkPath::new`] accepts
/// and that is already in Unicode NFC.
fn file_name(text: &str) -> Result<()> {
    let path = ChonkPath::new(text)?;
    if path.as_str() != text {
        return Err(error!(InvalidInput, "{text:?} is not in Unicode NFC"));
    }
    if text.contains('/') {
        return Err(error!(InvalidInput, "{text:?} has `/` in it"));
    }
    Ok(())
}

/// A new temp name beside `destination` that ends in `suffix`, as [`Names::temp_path`] gives it.
///
/// A leftover from an earlier process that had the same id could have the same name, which is why
/// temp files are opened with `File::create_new`, or checked before they are put in place.
pub(crate) fn temp_path(destination: &Path, suffix: &str) -> PathBuf {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let name = destination
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    destination.with_file_name(format!(".{name}.{}-{count}{suffix}", process::id()))
}

/// A new temp name beside `destination`, a file outside a worktree: in the directory of a local
/// store, in the listing cache or in a backup directory. It ends in [`DEFAULT_TEMP_SUFFIX`]
/// whatever the names of the program, because programs with different names share those places.
pub(crate) fn shared_temp_path(destination: &Path) -> PathBuf {
    temp_path(destination, DEFAULT_TEMP_SUFFIX)
}

#[cfg(test)]
mod test {
    use std::path::Path;

    use anyhow::Result;

    use super::{DEFAULT_STATE_DIR, DEFAULT_TEMP_SUFFIX, Names};

    #[test]
    fn a_program_keeps_the_names_it_is_given() -> Result<()> {
        let names = Names::new("ourtool chonk", "OURTOOL_STORE")?;
        assert_eq!(names.command(), "ourtool chonk");
        assert_eq!(names.store_env(), "OURTOOL_STORE");
        assert_eq!(names.state_dir(), DEFAULT_STATE_DIR);
        assert_eq!(names.temp_suffix(), DEFAULT_TEMP_SUFFIX);

        let names = names
            .with_state_dir(".ourtool")?
            .with_temp_suffix(".ourtool-part")?;
        assert_eq!(names.state_dir(), ".ourtool");
        let temp = names.temp_path(Path::new("/tree/photos/a.jpg"));
        assert_eq!(temp.parent(), Some(Path::new("/tree/photos")));
        let name = temp.file_name().and_then(|name| name.to_str());
        assert!(name.is_some_and(|name| names.is_temp(name) && name.starts_with(".a.jpg.")));
        assert_ne!(temp, names.temp_path(Path::new("/tree/photos/a.jpg")));
        assert!(!Names::default().is_temp(".a.jpg.1-0.ourtool-part"));
        Ok(())
    }

    #[test]
    fn names_that_could_not_be_used_are_refused() -> Result<()> {
        for (command, store_env) in [
            ("", "STORE"),
            (" ourtool", "STORE"),
            ("our\ntool", "STORE"),
            ("ourtool", ""),
            ("ourtool", "A=B"),
            ("ourtool", "A B"),
        ] {
            assert!(
                Names::new(command, store_env).is_err(),
                "{command:?} and {store_env:?} were accepted"
            );
        }
        for state_dir in ["", "records", ".", "..", ".a/b", "/.a"] {
            let named = Names::default().with_state_dir(state_dir);
            assert!(named.is_err(), "{state_dir:?} was accepted");
        }
        for temp_suffix in ["", "a/b", "-part\n"] {
            let named = Names::default().with_temp_suffix(temp_suffix);
            assert!(named.is_err(), "{temp_suffix:?} was accepted");
        }
        Names::default().with_temp_suffix("-part")?;
        Ok(())
    }
}
