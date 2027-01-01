//! Dropping: removing fetched files from the chonk tree to free disk space, without touching the
//! store or the lock files.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;

use super::{by_chonk, count, human_bytes};
use crate::cache::Wanted;
use crate::error::{InContext, Result, error};
use crate::model::{ChonkName, ChonkPath, CutPoint, Description, Query, Sha256Hash, Within};
use crate::survey::Workspace;
use crate::tree::{ChonkTree, Fetched, LocalIndex, OnDisk, walk};

/// What a drop removed. Its `Display` is one line that says how many files and how many bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DropReport {
    /// How many files were removed from the chonk tree.
    pub files: u64,
    /// Their size in bytes.
    pub bytes: u64,
}

impl fmt::Display for DropReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "dropped {}, {}",
            count(self.files, "file"),
            human_bytes(self.bytes)
        )
    }
}

/// Drops each of `paths`, a chonk or a cut point, directory or file in one, from the chonk tree
/// of `workspace`. It holds the lock of the worktree while it runs.
///
/// The fetched files there are removed, the local index forgets them, and it forgets the base of
/// every cut point left with no fetched file. Directories left empty are removed.
///
/// Dropping is not deleting: the next publish treats a dropped file as one never fetched, and
/// keeps it as the lock file has it. A change not yet published would therefore be lost: a file
/// that differs from the base listing of its cut point, a file fetched and then deleted, or a new
/// file. Unless `force`, any such file stops the whole drop before anything is removed. The base
/// listings are read from the listing cache, or from the store when the cache lacks them.
///
/// # Errors
///
/// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if a path does not name
/// a chonk, or if a file has unpublished changes and `force` is not set; the message names each
/// such file. Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if nothing is fetched
/// at a path. Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if another
/// chonkstore holds the lock of the worktree, or a file cannot be read or removed.
pub fn drop_fetched<S: AsRef<str>>(
    workspace: &Workspace<'_>,
    paths: &[S],
    force: bool,
) -> Result<DropReport> {
    let tree = workspace.tree();
    let _lock = tree.lock()?;
    let mut plans = Vec::new();
    for (chonk, queries) in by_chonk(paths, workspace.locations)? {
        plans.push(Plan::new(workspace, &tree, chonk, &queries)?);
    }
    let unpublished: Vec<String> = plans
        .iter()
        .flat_map(|plan| {
            plan.unpublished
                .iter()
                .map(|(path, why)| format!("{}: {why}", tree.shown(&plan.chonk, path)))
        })
        .collect();
    if !unpublished.is_empty() && !force {
        return Err(error!(
            InvalidInput,
            "{} unpublished changes that dropping would lose, so nothing was dropped. Publish them \
             first, or drop with --force to throw them away:\n  {}",
            if unpublished.len() == 1 {
                "1 file has".to_owned()
            } else {
                format!("{} files have", unpublished.len())
            },
            unpublished.join("\n  ")
        ));
    }
    let mut report = DropReport { files: 0, bytes: 0 };
    for plan in &mut plans {
        plan.carry_out(&tree, &mut report)?;
    }
    Ok(report)
}

/// What dropping does to one chonk.
struct Plan {
    chonk: ChonkName,
    index: LocalIndex,
    /// Every file the index records within the paths dropped.
    recorded: Vec<ChonkPath>,
    /// Every file on disk within the paths dropped, recorded or not, with its size.
    on_disk: Vec<(ChonkPath, u64)>,
    /// The files with unpublished changes, and what the change is.
    unpublished: Vec<(ChonkPath, &'static str)>,
}

impl Plan {
    /// Finds the files of `chonk` that `queries` name, recorded in the local index or new on
    /// disk, and which of them have changes that are not published.
    fn new(
        workspace: &Workspace<'_>,
        tree: &ChonkTree,
        chonk: ChonkName,
        queries: &[Query],
    ) -> Result<Self> {
        let index = tree.load_index(&chonk)?;
        let within = |path: &ChonkPath| {
            queries.iter().any(|query| match &query.within {
                Within::Chonk => true,
                Within::Root => index.owner(path, &[]) == Some(CutPoint::Root),
                Within::Path(dir) => path.is_within(dir),
            })
        };
        let recorded: Vec<ChonkPath> = index.files.keys().filter(|p| within(p)).cloned().collect();
        let new: Vec<(ChonkPath, u64)> = files_on_disk(workspace, tree, &chonk)?
            .into_iter()
            .filter(|(path, _)| within(path) && !index.files.contains_key(path))
            .collect();
        if recorded.is_empty() && new.is_empty() {
            let asked: Vec<String> = queries
                .iter()
                .map(|query| format!("{}/{}", tree.chonk_shown(&chonk), query.within.as_str()))
                .collect();
            return Err(error!(
                NotFound,
                "nothing is fetched at {}",
                asked.join(", ")
            ));
        }

        let base_hashes = base_hashes(workspace, &chonk, &index, &recorded)?;
        let looked: Vec<(&ChonkPath, Option<&Fetched>)> = recorded
            .iter()
            .map(|path| (path, index.files.get(path)))
            .collect();
        let disk = tree.on_disk(&chonk, &looked)?;
        let mut unpublished = Vec::new();
        let mut on_disk = Vec::new();
        for ((path, disk), base_hash) in recorded.iter().zip(disk).zip(base_hashes) {
            let change = match disk {
                OnDisk::File(entry) => {
                    on_disk.push((path.clone(), entry.size));
                    (Some(entry.hash) != base_hash).then_some("it has local edits")
                }
                OnDisk::Missing => Some("it was deleted here"),
                OnDisk::Other => Some("something that is not a file is in its place"),
            };
            unpublished.extend(change.map(|why| (path.clone(), why)));
        }
        for (path, size) in new {
            unpublished.push((path.clone(), "it is new, and not published"));
            on_disk.push((path, size));
        }
        Ok(Self {
            chonk,
            index,
            recorded,
            on_disk,
            unpublished,
        })
    }

    /// Saves the index without the dropped files, then removes them, and adds how many files were
    /// removed and their size to `report`.
    ///
    /// The index goes first so that a drop cut short does not leave a deletion behind: a file the
    /// index has forgotten but that is still on disk is compared with its listing entry at the
    /// next publish, and counts as unchanged when it matches, while a file removed but still
    /// recorded would count as deleted here.
    fn carry_out(&mut self, tree: &ChonkTree, report: &mut DropReport) -> Result<()> {
        let emptied: BTreeSet<CutPoint> = self
            .recorded
            .iter()
            .filter_map(|path| self.index.owner(path, &[]))
            .collect();
        for path in &self.recorded {
            self.index.files.remove(path);
        }
        // A cut point with no fetched file left is one that was never fetched.
        let held: BTreeSet<CutPoint> = self
            .index
            .files
            .keys()
            .filter_map(|path| self.index.owner(path, &[]))
            .collect();
        for cut_point in emptied.difference(&held) {
            self.index.bases.remove(cut_point);
        }
        if self.index.files.is_empty() && self.index.bases.is_empty() {
            self.index.store = None;
        }
        tree.save_index(&self.chonk, &self.index)?;
        for (path, size) in &self.on_disk {
            fs::remove_file(tree.file(&self.chonk, path)).map_err(|e| {
                let shown = tree.shown(&self.chonk, path);
                error!(Unavailable, source = e, "removing {shown}")
            })?;
            tree.remove_empty_parents(&self.chonk, path);
            report.files += 1;
            report.bytes += size;
        }
        Ok(())
    }
}

/// Every file on disk in `chonk`, by its path in the chonk, with its size. The names the
/// description of the chonk ignores are left out, when it has a description.
fn files_on_disk(
    workspace: &Workspace<'_>,
    tree: &ChonkTree,
    chonk: &ChonkName,
) -> Result<Vec<(ChonkPath, u64)>> {
    let dir = tree.chonk_dir(chonk);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let description = Description::load(workspace.repo, workspace.locations, chonk)?;
    let ignore = description.map_or_default(|description| description.ignore);
    let walked = walk(&dir, &ignore, tree.names())
        .in_context(|| format!("in {}", tree.chonk_shown(chonk)))?;
    Ok(walked
        .files
        .into_iter()
        .map(|found| (found.path, found.metadata.len()))
        .collect())
}

/// The hash each of `recorded`, files the local index `index` of `chonk` records, has in the
/// listing its cut point was last fetched or published at, one answer per file, in order. `None`
/// for a file that listing does not have.
fn base_hashes(
    workspace: &Workspace<'_>,
    chonk: &ChonkName,
    index: &LocalIndex,
    recorded: &[ChonkPath],
) -> Result<Vec<Option<Sha256Hash>>> {
    let owners: Vec<Option<CutPoint>> =
        recorded.iter().map(|path| index.owner(path, &[])).collect();
    let wanted: Vec<Wanted> = owners
        .iter()
        .flatten()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|cut_point| {
            Some(Wanted {
                hash: *index.bases.get(cut_point)?,
                what: format!("{chonk}/{cut_point}"),
                lock: workspace.locations.lock_path(chonk),
            })
        })
        .collect();
    let listings =
        workspace
            .cache
            .listings(workspace.store, &wanted, workspace.locations.names())?;
    let base_hash = |path: &ChonkPath, owner: &Option<CutPoint>| {
        let owner = owner.as_ref()?;
        let listing = listings.get(index.bases.get(owner)?)?;
        Some(listing.files.get(&owner.relative(path)?)?.hash)
    };
    Ok(recorded
        .iter()
        .zip(&owners)
        .map(|(path, owner)| base_hash(path, owner))
        .collect())
}

#[cfg(test)]
mod test {
    use std::fs;

    use anyhow::{Context, Result, bail};

    use super::{DropReport, drop_fetched};
    use crate::commands::{fetch, publish, status};
    use crate::model::{ChonkName, CutPoint};
    use crate::tests::fixture::{Fixture, chain, commit_all, run_git};
    use crate::tree::LocalIndex;

    const FILES: [(&str, &[u8]); 4] = [
        ("work/meta.json", b"{}"),
        ("work/pages/p1.jpg", b"page one"),
        ("other/x.txt", b"x"),
        ("README", b"hello"),
    ];

    /// A fixture with `FILES` published as `photos` and all of it fetched.
    fn fetched() -> Result<Fixture> {
        let fixture = Fixture::new()?;
        fixture.describe("photos", &["*"])?;
        fixture.publish("photos", &["*"], &FILES)?;
        fetch(&fixture.workspace(), &["photos"], None, &mut |_| {})?.result()?;
        Ok(fixture)
    }

    fn drop_paths(fixture: &Fixture, paths: &[&str], force: bool) -> crate::Result<DropReport> {
        drop_fetched(&fixture.workspace(), paths, force)
    }

    fn index(fixture: &Fixture) -> Result<LocalIndex> {
        Ok(fixture.tree().load_index(&ChonkName::new("photos")?)?)
    }

    /// Dropping frees the disk and forgets the files, and the next publish carries them over as
    /// files never fetched.
    #[test]
    fn drops_what_was_fetched() -> Result<()> {
        let fixture = fetched()?;
        let lock = fixture.lock_bytes("photos")?;
        assert_eq!(
            drop_paths(&fixture, &["photos/work"], false)?.to_string(),
            "dropped 2 files, 10 B\n"
        );
        assert!(!fixture.exists("photos/work"));
        assert!(fixture.exists("photos/other/x.txt"));
        let after = index(&fixture)?;
        assert_eq!(after.files.len(), 2);
        assert!(!after.bases.contains_key(&CutPoint::parse("work")?));
        assert!(after.bases.contains_key(&CutPoint::Root));

        drop_paths(&fixture, &["photos/."], false)?;
        assert!(!fixture.exists("photos/README"));
        assert!(!index(&fixture)?.bases.contains_key(&CutPoint::Root));

        let published = publish(&fixture.workspace(), None, false, &mut |_| {})?;
        assert_eq!(published.to_string(), "nothing to publish\n");
        assert_eq!(fixture.lock_bytes("photos")?, lock);
        if drop_paths(&fixture, &["photos/work"], false).is_ok() {
            bail!("dropped what was not there");
        }
        Ok(())
    }

    /// A drop that fails partway, here at a file in a read-only directory, leaves the files it did
    /// not remove looking unchanged, not deleted.
    #[cfg(unix)]
    #[test]
    fn a_failed_drop_deletes_nothing() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let fixture = fetched()?;
        let pages = fixture.tree().root().join("photos/work/pages");
        fs::set_permissions(&pages, fs::Permissions::from_mode(0o555))?;
        // Root, as tests often are in a Linux container, ignores the permissions of a directory,
        // so the removal this test needs refused would succeed. Creating a file there shows which.
        let probe = pages.join("probe");
        if fs::write(&probe, b"").is_ok() {
            fs::remove_file(&probe)?;
            fs::set_permissions(&pages, fs::Permissions::from_mode(0o755))?;
            return Ok(());
        }
        let dropped = drop_paths(&fixture, &["photos"], false);
        fs::set_permissions(&pages, fs::Permissions::from_mode(0o755))?;
        let error = dropped
            .err()
            .context("it dropped a file in a read-only directory")?;
        let message = chain(&error);
        assert!(
            message.contains("removing .chonks/photos/work/pages/p1.jpg"),
            "{message}"
        );
        assert!(fixture.exists("photos/work/pages/p1.jpg"));
        assert_eq!(index(&fixture)?, LocalIndex::default());

        let report = status(&fixture.workspace(), None, false)?;
        assert_eq!(report.to_string(), "photos: no changes\n");
        Ok(())
    }

    /// An edited, deleted or new file refuses the drop, and nothing is removed, unless forced.
    #[test]
    fn keeps_unpublished_changes_unless_forced() -> Result<()> {
        for change in ["edited", "deleted", "new"] {
            let fixture = fetched()?;
            match change {
                "edited" => fixture.write("photos/work/meta.json", "{\"v\": 2}")?,
                "deleted" => fs::remove_file(fixture.tree().root().join("photos/work/meta.json"))?,
                _ => fixture.write("photos/work/new.txt", "new")?,
            }
            let error = drop_paths(&fixture, &["photos"], false)
                .err()
                .with_context(|| format!("{change}: it dropped"))?;
            let message = error.to_string();
            assert!(
                message.contains(".chonks/photos/work/"),
                "{change}: {message}"
            );
            assert!(fixture.exists("photos/work/pages/p1.jpg"), "{change}");
            assert_eq!(index(&fixture)?.files.len(), 4, "{change}");

            drop_paths(&fixture, &["photos"], true)?;
            assert!(!fixture.exists("photos/work"), "{change}");
            assert_eq!(index(&fixture)?, LocalIndex::default(), "{change}");
        }
        Ok(())
    }

    /// A file fetched from an older commit differs from what the lock file names, so it is an
    /// unpublished change, though it is what was fetched.
    #[test]
    fn a_file_from_an_older_commit_is_a_change() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.describe("photos", &["*"])?;
        run_git(&fixture.repo, &["init", "-q"])?;
        fixture.publish("photos", &["*"], &FILES)?;
        commit_all(&fixture.repo, "v1")?;
        fixture.publish("photos", &["*"], &[("README", b"hello again")])?;
        let workspace = fixture.workspace();
        fetch(&workspace, &["photos/README"], Some("HEAD"), &mut |_| {})?.result()?;
        assert_eq!(fixture.read("photos/README")?, "hello");
        let error = drop_paths(&fixture, &["photos/README"], false)
            .err()
            .context("it dropped")?;
        let message = error.to_string();
        assert!(
            message.contains(".chonks/photos/README: it has local edits"),
            "{message}"
        );
        Ok(())
    }
}
