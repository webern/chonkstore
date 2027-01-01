//! Writing a file of a worktree so that an interruption cannot leave half of it.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use crate::error::{Result, error};
use crate::model::Names;

/// Writes `bytes` to `path`, a file in a worktree, through a temp file beside it, flushed and then
/// renamed into place, so that an interruption leaves either the old file or the new one. The
/// directory is flushed too, so that the rename itself survives a crash.
///
/// The temp file has the temp suffix of `names`, the names the program goes by.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8], names: &Names) -> Result<()> {
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)
        .map_err(|e| error!(Unavailable, source = e, "creating {}", dir.display()))?;
    let temp = names.temp_path(path);
    let written = File::create_new(&temp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    let outcome = written.and_then(|()| fs::rename(&temp, path));
    if outcome.is_err() {
        let _ = fs::remove_file(&temp);
    }
    outcome.map_err(|e| error!(Unavailable, source = e, "writing {}", path.display()))?;
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| error!(Unavailable, source = e, "flushing {}", dir.display()))
}
