//! The records as files in a git repository: a lock file and a description per chonk, in the lock
//! directory of the working tree or of a commit.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{BACKUPS_LOG, Exported, Records, Revision};
use crate::error::{InContext, Result, Traced, error};
use crate::model::{Change, ChonkName, Description, Locations, LockFile, human_bytes};
use crate::repo::git;
use crate::store::SETTINGS_FILE;
use crate::tree::write_atomically;

/// Lock files larger than this in total are no longer small in git.
const WARN_LOCK_BYTES: u64 = 2_000_000;

/// The records of the chonks as files in the lock directory of a git repository, which is where
/// the `chonkstore` command keeps them.
///
/// A chonk has two files there: its description, `<chonk>.toml`, which a person writes, and its
/// lock file, `<chonk>.lock`, which holds all its lock lines. They are read and written in the
/// working tree, and committed by the person with the change that needs the data. A
/// [`Revision`] is a commit, and the lock files are read at one without checking it out.
///
/// Two people who publish from two clones each write their own working tree, and git merges the
/// lock files, or reports the conflict, when their branches meet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitRecords {
    /// The top of the working tree.
    repo: PathBuf,
    locations: Locations,
}

impl GitRecords {
    /// The records of the repository whose working tree has its top at `repo`, in the lock
    /// directory `locations` names.
    #[must_use]
    pub fn new(repo: &Path, locations: &Locations) -> Self {
        Self {
            repo: repo.to_owned(),
            locations: locations.clone(),
        }
    }

    /// The lock directory, as a path on disk.
    fn lock_dir(&self) -> PathBuf {
        let mut dir = self.repo.clone();
        dir.extend(self.locations.lock_dir().split('/'));
        dir
    }

    /// The name and the size of every file in the lock directory of the working tree, none when
    /// there is no such directory.
    fn files_in_working_tree(&self) -> Result<Vec<(String, u64)>> {
        let lock_dir = self.locations.lock_dir();
        let unread = |e: io::Error| error!(Unavailable, source = e, "reading {lock_dir}");
        let entries = match fs::read_dir(self.lock_dir()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(unread(error)),
        };
        entries
            .map(|entry| {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                Ok((name, entry.metadata()?.len()))
            })
            .collect::<io::Result<_>>()
            .map_err(unread)
    }

    /// The name of every file in the lock directory as it was at `commit`.
    fn names_at(&self, commit: &str) -> Result<Vec<String>> {
        let lock_dir = self.locations.lock_dir();
        let dir = format!("{lock_dir}/");
        let output = git(
            &self.repo,
            &["ls-tree", "-z", "--name-only", commit, "--", &dir],
        )
        .map_err(|e| error!(Unavailable, source = e, "reading {lock_dir}"))?;
        Ok(output
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .map(|name| {
                let name = String::from_utf8_lossy(name);
                name.rsplit('/').next().unwrap_or_default().to_owned()
            })
            .collect())
    }

    /// The name of every file in the lock directory, in the working tree or at the commit `at`.
    fn names(&self, at: Option<&Revision>) -> Result<Vec<String>> {
        match at {
            Some(at) => self.names_at(&at.id),
            None => Ok(self
                .files_in_working_tree()?
                .into_iter()
                .map(|(name, _)| name)
                .collect()),
        }
    }

    /// The bytes of the lock file of `chonk`, in the working tree or at the commit `at`, or `None`
    /// when it is not there.
    fn lock_bytes(
        &self,
        chonk: &ChonkName,
        at: Option<&Revision>,
    ) -> Result<Option<Vec<u8>>, Traced> {
        let path = self.locations.lock_path(chonk);
        let Some(at) = at else {
            return match fs::read(self.repo.join(&path)) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            };
        };
        let names = self.names_at(&at.id).map_err(anyhow::Error::new)?;
        if !names.contains(&format!("{chonk}.lock")) {
            return Ok(None);
        }
        git(&self.repo, &["show", &format!("{}:{path}", at.id)]).map(Some)
    }

    /// Those of `paths`, relative to the top of the repository, that git reports as changed or
    /// untracked, in order. Where git cannot say, as outside a repository, every path is kept.
    fn not_committed(&self, paths: Vec<String>) -> Vec<String> {
        let status = |path: &str| {
            git(
                &self.repo,
                &[
                    "--literal-pathspecs",
                    "status",
                    "--porcelain",
                    "--untracked-files=normal",
                    "--",
                    path,
                ],
            )
        };
        paths
            .into_iter()
            .filter(|path| status(path).map_or(true, |status| !status.is_empty()))
            .collect()
    }
}

impl Records for GitRecords {
    fn shown(&self) -> String {
        self.locations.lock_dir().to_owned()
    }

    fn origin(&self, at: Option<&Revision>) -> String {
        match at {
            None => "the working tree".to_owned(),
            Some(at) => format!("commit {}", at.name),
        }
    }

    fn lines_shown(&self, chonk: &ChonkName) -> String {
        self.locations.lock_path(chonk)
    }

    fn description_shown(&self, chonk: &ChonkName) -> String {
        self.locations.description_path(chonk)
    }

    /// The commit that `name` names.
    fn revision(&self, name: &str) -> Result<Revision> {
        let resolved = git(
            &self.repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{name}^{{commit}}"),
            ],
        );
        let output =
            resolved.map_err(|e| error!(NotFound, source = e, "there is no commit {name:?}"))?;
        Ok(Revision {
            name: name.to_owned(),
            id: String::from_utf8_lossy(&output).trim().to_owned(),
        })
    }

    /// Every chonk with a lock file.
    ///
    /// # Errors
    ///
    /// As [`Records::chonks`] does, and with
    /// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if a lock file is named for
    /// something that cannot be a chonk.
    fn chonks(&self, at: Option<&Revision>) -> Result<Vec<ChonkName>> {
        let lock_dir = self.locations.lock_dir();
        let mut chonks = self
            .names(at)?
            .iter()
            .filter_map(|name| name.strip_suffix(".lock"))
            .map(|stem| ChonkName::new(stem).in_context(|| format!("{lock_dir}/{stem}.lock")))
            .collect::<Result<Vec<_>>>()?;
        chonks.sort();
        Ok(chonks)
    }

    fn lines(&self, chonk: &ChonkName, at: Option<&Revision>) -> Result<Option<LockFile>> {
        let shown = super::lines_shown_at(self, chonk, at);
        let bytes = self
            .lock_bytes(chonk, at)
            .map_err(|e| error!(Unavailable, source = e, "reading {shown}"))?;
        bytes
            .map(|bytes| LockFile::parse(&bytes).in_context(|| format!("reading {shown}")))
            .transpose()
    }

    /// Every chonk with a description file. The settings file names the store, and is not the
    /// description of a chonk, so it is left out.
    ///
    /// # Errors
    ///
    /// As [`Records::described`] does, and with
    /// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if a description is named for
    /// something that cannot be a chonk.
    fn described(&self) -> Result<Vec<ChonkName>> {
        self.names(None)?
            .iter()
            .filter(|name| *name != SETTINGS_FILE)
            .filter_map(|name| name.strip_suffix(".toml"))
            .map(ChonkName::new)
            .collect()
    }

    fn description(&self, chonk: &ChonkName) -> Result<Option<Description>> {
        let shown = self.locations.description_path(chonk);
        match fs::read_to_string(self.repo.join(&shown)) {
            Ok(text) => Ok(Some(
                Description::parse(&text).in_context(|| format!("reading {shown}"))?,
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error!(Unavailable, source = error, "reading {shown}")),
        }
    }

    /// Replaces the lock file of `chonk` in the working tree with one that has `changes` made,
    /// through a temp file, so that an interruption leaves the old file or the new one.
    ///
    /// The lock file is read again first, and the write is refused when a line is not the one its
    /// change expects. That catches a pull, a checkout or an edit made while a publish was
    /// uploading. It does not see another clone: what two people publish meets when git merges
    /// their branches.
    fn write(&self, chonk: &ChonkName, changes: &[Change]) -> Result<()> {
        let path = self.locations.lock_path(chonk);
        let mut lock = self.lines(chonk, None)?.unwrap_or_default();
        lock.apply(changes).in_context(|| &path)?;
        write_atomically(
            &self.repo.join(&path),
            &lock.to_bytes(),
            self.locations.names(),
        )
    }

    /// Names the lock files of `chonks`, and their descriptions, that git reports as changed or
    /// untracked, for the person to commit. Outside a git repository, every one is named.
    fn after_write(&self, chonks: &[ChonkName]) -> Option<String> {
        let written = chonks.iter().flat_map(|chonk| {
            [
                self.locations.lock_path(chonk),
                self.locations.description_path(chonk),
            ]
        });
        let to_commit = self.not_committed(written.collect());
        Some(if to_commit.is_empty() {
            "the lock files are as committed, so there is nothing to commit".to_owned()
        } else {
            format!(
                "commit the lock files with the change that needs them:\n  git add {}",
                to_commit.join(" ")
            )
        })
    }

    /// Warns when the lock files come to more than git should carry. The lock files of the chonks
    /// of `after` count at the size they would be written at, and the others at the size they
    /// have in the working tree.
    fn size_warning(&self, after: &[(&ChonkName, &LockFile)]) -> Result<Option<String>> {
        let mut lock_bytes: u64 = after
            .iter()
            .map(|(_, lock)| lock.to_bytes().len() as u64)
            .sum();
        for (name, size) in self.files_in_working_tree()? {
            let other = name
                .strip_suffix(".lock")
                .is_some_and(|stem| !after.iter().any(|(chonk, _)| chonk.as_str() == stem));
            if other {
                lock_bytes += size;
            }
        }
        Ok(too_large(lock_bytes, self.locations.lock_dir()))
    }

    /// The full hash of the commit the repository is at.
    fn state(&self) -> Result<String> {
        let commit = git(&self.repo, &["rev-parse", "HEAD"])
            .map_err(|e| error!(NotFound, source = e, "a backup is named for a commit"))?;
        Ok(String::from_utf8_lossy(&commit).trim().to_owned())
    }

    /// Copies the files of the lock directory of the working tree, which are the lock files, the
    /// descriptions, the settings file and the log of backups. Directories in it are passed
    /// over.
    ///
    /// It warns when the lock directory has changes that are not committed, other than to the
    /// log of backups, which every backup adds a line to.
    fn export(&self, into: &Path) -> Result<Exported> {
        let lock_dir = self.locations.lock_dir();
        let copy = || -> Result<Vec<u8>, Traced> {
            for entry in fs::read_dir(self.lock_dir())? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    fs::copy(entry.path(), into.join(entry.file_name()))?;
                }
            }
            let log = format!(":!{lock_dir}/{BACKUPS_LOG}");
            git(&self.repo, &["status", "--porcelain", "--", lock_dir, &log])
        };
        let changes = copy().map_err(|e| error!(Unavailable, source = e, "copying {lock_dir}/"))?;
        let warning = (!changes.is_empty()).then(|| {
            format!(
                "{lock_dir}/ has changes that are not committed. The snapshot holds them, under \
                 the name of the commit they are not in"
            )
        });
        Ok(Exported {
            shown: format!("{lock_dir}/"),
            warning,
        })
    }
}

/// The warning for lock files in `lock_dir` that come to `lock_bytes`, when that is too much.
fn too_large(lock_bytes: u64, lock_dir: &str) -> Option<String> {
    (lock_bytes > WARN_LOCK_BYTES).then(|| {
        format!(
            "the lock files in {lock_dir} come to {}, more than git should carry; use fewer, \
             larger cut points",
            human_bytes(lock_bytes)
        )
    })
}

#[cfg(test)]
mod test {
    use std::fs;

    use anyhow::{Context, Result};

    use super::{GitRecords, too_large};
    use crate::ErrorKind;
    use crate::model::{ChonkName, CutPoint, Locations, LockFile, LockLine};
    use crate::records::{Records, lines_of};
    use crate::tests::fixture::{commit_all, run_git as run};

    const A: &str = "05bcc6e16dacdf5df4d1187ca127c5d51476a8f295e73eee5e0ad208bd66df11";

    fn lock(lines: &[(&str, u64, u64)]) -> Result<LockFile> {
        let mut lock = LockFile::default();
        for (path, bytes, files) in lines {
            let line = LockLine {
                listing: A.parse()?,
                bytes: *bytes,
                files: *files,
                changed: "2026-12-12".parse()?,
            };
            lock.lines.insert(CutPoint::parse(path)?, line);
        }
        Ok(lock)
    }

    /// The working tree and an older commit each give their own lock file.
    #[test]
    fn reads_the_working_tree_or_a_commit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().to_owned();
        run(&repo, &["init", "-q"])?;
        let locations = Locations::new("data/locks", ".chonks")?;
        let lock_dir = repo.join("data/locks");
        fs::create_dir_all(&lock_dir)?;
        let old = lock(&[("a", 1, 1)])?;
        fs::write(lock_dir.join("photos.lock"), old.to_bytes())?;
        fs::write(
            lock_dir.join("photos.toml"),
            "about = \"a\"\nsource = \"b\"\n",
        )?;
        commit_all(&repo, "old")?;
        let new = lock(&[("a", 2, 2), ("b", 1, 1)])?;
        fs::write(lock_dir.join("photos.lock"), new.to_bytes())?;
        fs::write(lock_dir.join("other.lock"), LockFile::default().to_bytes())?;

        let photos = ChonkName::new("photos")?;
        let other = ChonkName::new("other")?;
        let records = GitRecords::new(&repo, &locations);
        assert_eq!(records.chonks(None)?, [other.clone(), photos.clone()]);
        assert_eq!(records.lines(&photos, None)?, Some(new));

        let head = records.revision("HEAD")?;
        let at_head = Some(&head);
        assert_eq!(records.chonks(at_head)?, std::slice::from_ref(&photos));
        assert_eq!(records.lines(&photos, at_head)?, Some(old));
        let error = lines_of(&records, &other, at_head).err();
        let error = error.context("it read a chonk the commit lacks")?;
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert!(error.to_string().contains("commit HEAD has no"), "{error}");

        let unknown = records.revision("no-such-branch").err();
        assert_eq!(unknown.map(|e| e.kind()), Some(ErrorKind::NotFound));

        fs::write(lock_dir.join("photos.lock"), b"# not a lock file\n")?;
        let unread = records.lines(&photos, None).err().context("it read")?;
        let message = unread.to_string();
        assert!(message.contains("data/locks/photos.lock"), "{message}");
        Ok(())
    }

    /// The description is found in the lock directory the caller names, the settings file is not
    /// taken for one, and an error says which file it is about.
    #[test]
    fn reads_descriptions_from_the_lock_directory() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let locations = Locations::new("tools/locks", ".data")?;
        let records = GitRecords::new(repo.path(), &locations);
        let chonk = ChonkName::new("photos")?;
        assert_eq!(records.description(&chonk)?, None);
        assert_eq!(records.described()?, []);

        let dir = repo.path().join("tools/locks");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("photos.toml"), "about = \"a\"\nsource = \"b\"\n")?;
        fs::write(dir.join("store.toml"), "store = \"gs://example\"\n")?;
        assert!(records.description(&chonk)?.is_some());
        assert_eq!(records.described()?, std::slice::from_ref(&chonk));

        fs::write(dir.join("photos.toml"), "about = 1\n")?;
        let message = records.description(&chonk).err().map(|e| e.to_string());
        assert_eq!(
            message.as_deref(),
            Some("invalid input: reading tools/locks/photos.toml: `about` is not a string")
        );
        Ok(())
    }

    #[test]
    fn lock_files_too_large_for_git_are_warned_about() {
        assert_eq!(too_large(2_000_000, "chonkstore"), None);
        let warning = too_large(2_000_001, "chonkstore").unwrap_or_default();
        assert!(warning.contains("chonkstore come to 1.9 MiB"), "{warning}");
    }
}
