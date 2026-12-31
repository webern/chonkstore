//! The repository chonkstore runs in: its top directory, git, and the lock files of the chonks,
//! in the working tree or at a commit.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{InContext, Result, Traced, error};
use crate::model::{ChonkName, Locations, LockFile};

/// Where lock files are read from: the working tree of a repository, or one of its commits.
///
/// A command that takes a revision reads the lock files as they were at that commit, to fetch
/// what the commit needs without checking it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockFiles {
    /// The top of the working tree.
    repo: PathBuf,
    locations: Locations,
    at: At,
}

/// Which lock files of a repository [`LockFiles`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
enum At {
    /// Those in the working tree.
    WorkingTree,
    /// Those of a commit: `rev` is how the caller named it, and `commit` is its full hash.
    Commit { rev: String, commit: String },
}

impl LockFiles {
    /// The lock files of the repository at `repo`, in the lock directory `locations` names: in
    /// its working tree, or at the commit `rev`.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if `rev` does not name a
    /// commit of the repository.
    pub fn new(repo: &Path, locations: &Locations, rev: Option<&str>) -> Result<Self> {
        let at = match rev {
            None => At::WorkingTree,
            Some(rev) => At::Commit {
                rev: rev.to_owned(),
                commit: resolve(repo, rev)?,
            },
        };
        Ok(Self {
            repo: repo.to_owned(),
            locations: locations.clone(),
            at,
        })
    }

    /// The working tree or the commit, as an error message names it.
    #[must_use]
    pub fn origin(&self) -> String {
        match &self.at {
            At::WorkingTree => "the working tree".to_owned(),
            At::Commit { rev, .. } => format!("commit {rev}"),
        }
    }

    /// Every chonk with a lock file, sorted by name.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the lock directory
    /// cannot be read, and with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if a
    /// lock file is named for something that cannot be a chonk.
    pub fn chonks(&self) -> Result<Vec<ChonkName>> {
        let lock_dir = self.locations.lock_dir();
        let names = match &self.at {
            At::WorkingTree => self.names_in_working_tree(),
            At::Commit { commit, .. } => self.names_at(commit),
        }
        .map_err(|e| error!(Unavailable, source = e, "reading {lock_dir}"))?;
        let mut chonks = names
            .iter()
            .filter_map(|name| name.strip_suffix(".lock"))
            .map(|stem| ChonkName::new(stem).in_context(|| format!("{lock_dir}/{stem}.lock")))
            .collect::<Result<Vec<_>>>()?;
        chonks.sort();
        Ok(chonks)
    }

    /// The name of every file in the lock directory of the working tree, none when there is no
    /// such directory.
    fn names_in_working_tree(&self) -> Result<Vec<String>, Traced> {
        match fs::read_dir(self.repo.join(self.locations.lock_dir())) {
            Ok(entries) => Ok(entries
                .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
                .collect::<io::Result<_>>()?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    /// The name of every file in the lock directory as it was at `commit`.
    fn names_at(&self, commit: &str) -> Result<Vec<String>, Traced> {
        let dir = format!("{}/", self.locations.lock_dir());
        let output = git(
            &self.repo,
            &["ls-tree", "-z", "--name-only", commit, "--", &dir],
        )?;
        Ok(output
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .map(|name| {
                let name = String::from_utf8_lossy(name);
                name.rsplit('/').next().unwrap_or_default().to_owned()
            })
            .collect())
    }

    /// The lock file of `chonk`, which must be a chonk.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if `chonk` does not have a
    /// lock file, and otherwise as [`LockFiles::chonks`] and [`LockFiles::read`] do.
    pub fn read_chonk(&self, chonk: &ChonkName) -> Result<LockFile> {
        if !self.chonks()?.contains(chonk) {
            return Err(error!(
                NotFound,
                "there is no chonk named {chonk}: {} has no {}",
                self.origin(),
                self.locations.lock_path(chonk)
            ));
        }
        self.read(chonk)
    }

    /// The lock file of `chonk`.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the lock file
    /// cannot be read, which is also what a chonk without one gives, and with
    /// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if its bytes are not a lock
    /// file.
    pub fn read(&self, chonk: &ChonkName) -> Result<LockFile> {
        let path = self.locations.lock_path(chonk);
        let (bytes, shown) = match &self.at {
            At::WorkingTree => (
                fs::read(self.repo.join(&path)).map_err(Traced::from),
                path.clone(),
            ),
            At::Commit { rev, commit } => (
                git(&self.repo, &["show", &format!("{commit}:{path}")]),
                format!("{path} at commit {rev}"),
            ),
        };
        let bytes = bytes.map_err(|e| error!(Unavailable, source = e, "reading {shown}"))?;
        LockFile::parse(&bytes).in_context(|| format!("reading {shown}"))
    }
}

/// The full hash of the commit that `rev` names in the repository at `repo`.
fn resolve(repo: &Path, rev: &str) -> Result<String> {
    let resolved = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    );
    let output =
        resolved.map_err(|e| error!(NotFound, source = e, "there is no commit {rev:?}"))?;
    Ok(String::from_utf8_lossy(&output).trim().to_owned())
}

/// The top of the git working tree the current directory is in.
///
/// # Errors
///
/// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if the current directory is not
/// in a git working tree, or git cannot be run.
pub fn repo_root() -> Result<PathBuf> {
    let output = git(Path::new("."), &["rev-parse", "--show-toplevel"]).map_err(|e| {
        error!(
            NotFound,
            source = e,
            "chonkstore reads the lock files in git, and must be run inside a git repository"
        )
    })?;
    Ok(PathBuf::from(String::from_utf8_lossy(&output).trim_end()))
}

/// Runs git in `repo` and gives its standard output, or fails with its standard error.
pub(crate) fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, Traced> {
    // A hook, or a test run from one, can have these set, and they would point git at another
    // repository than the one named here.
    let output = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| anyhow::Error::new(e).context("running git"))?;
    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod test {
    use std::fs;
    use std::path::Path;

    use anyhow::{Context, Result};

    use super::{LockFiles, git};
    use crate::ErrorKind;
    use crate::error::Traced;
    use crate::model::{ChonkName, CutPoint, Locations, LockFile, LockLine};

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

    /// Runs git in `repo` for a test, which fails with what git said.
    fn run(repo: &Path, args: &[&str]) -> Result<()> {
        git(repo, args)
            .map(drop)
            .map_err(|Traced { error, .. }| error)
    }

    /// Commits everything in `repo`, as a test user.
    fn commit_all(repo: &Path, message: &str) -> Result<()> {
        run(repo, &["add", "-A"])?;
        let user = ["-c", "user.name=test", "-c", "user.email=test@example.com"];
        let commit = ["commit", "-q", "-m", message];
        run(repo, &[&user[..], &commit[..]].concat())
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
        let working = LockFiles::new(&repo, &locations, None)?;
        assert_eq!(
            working.chonks()?,
            [ChonkName::new("other")?, photos.clone()]
        );
        assert_eq!(working.read(&photos)?, new);

        let at_head = LockFiles::new(&repo, &locations, Some("HEAD"))?;
        assert_eq!(at_head.chonks()?, std::slice::from_ref(&photos));
        assert_eq!(at_head.read(&photos)?, old);
        let other = at_head.read_chonk(&ChonkName::new("other")?);
        let error = other.err().context("it read a chonk the commit lacks")?;
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert!(error.to_string().contains("commit HEAD has no"), "{error}");

        assert!(LockFiles::new(&repo, &locations, Some("no-such-branch")).is_err());

        fs::write(lock_dir.join("photos.lock"), b"# not a lock file\n")?;
        let message = working.read(&photos).err().context("it read")?.to_string();
        assert!(message.contains("data/locks/photos.lock"), "{message}");
        Ok(())
    }
}
