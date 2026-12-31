//! Temp files, and writing a file so that an interruption cannot leave half of it.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Result, error};

/// How the name of every temp file ends that chonkstore writes on its way into a store or a chonk
/// tree.
///
/// A walk of a chonk tree passes over a file with this ending, so a download in progress is not
/// taken for one of the chonk's files.
pub const TEMP_SUFFIX: &str = ".chonkstore-part";

/// A hidden temp name derived from `name`, ending in [`TEMP_SUFFIX`].
///
/// A count makes it unique in this process, and the process id keeps it apart from other
/// processes running at the same time. One left behind by an earlier process that had the same id
/// could have the same name, which is why temp files are opened with `File::create_new`.
pub(crate) fn temp_name(name: &str) -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    format!(".{name}.{}-{count}{TEMP_SUFFIX}", process::id())
}

/// Writes `bytes` to `path` through a temp file beside it, flushed and then renamed into place, so
/// that an interruption leaves either the old file or the new one. The directory is flushed too, so
/// that the rename itself survives a crash.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)
        .map_err(|e| error!(Unavailable, source = e, "creating {}", dir.display()))?;
    let name = path
        .file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned());
    let temp = dir.join(temp_name(&name));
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
