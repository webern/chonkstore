//! The git repository chonkstore runs in: its top directory, and running git in it.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Result, Traced, error};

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
            "the current directory is not in a git repository, which is where the lock files are"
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
