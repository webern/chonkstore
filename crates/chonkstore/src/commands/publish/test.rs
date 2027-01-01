//! Publishes to a local store from a chonk tree, and the status of the same tree, with no network.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Barrier;
use std::thread;

use anyhow::{Context, Result, bail};
use chonkstore_storage::{Digest, UploadCheck};

use super::publish;
use crate::cache::{ListingCache, Wanted};
use crate::commands::{fetch, status};
use crate::error::error;
use crate::model::DEFAULT_TEMP_SUFFIX as TEMP_SUFFIX;
use crate::model::{ChonkName, CutPoint, Key, Kind, Prefix, Sha256Hash};
use crate::records::GitRecords;
use crate::store::{Checked, Download, LocalStore, Store, Stored, TransferError, Upload, Uploaded};
use crate::survey::Workspace;
use crate::tests::fixture::{BYTE_SUM, Fixture, Verifying, chain, commit_all, run_git};

const V1: [(&str, &[u8]); 5] = [
    ("work/meta.json", b"{}"),
    ("work/pages/p1.jpg", b"page one"),
    ("work/pages/p2.jpg", b"page two"),
    ("other/x.txt", b"x"),
    ("README", b"hello"),
];

/// A fixture with `V1` published as the chonk `photos`, cut at `*`, and its description.
fn published() -> Result<Fixture> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["*"])?;
    fixture.publish("photos", &["*"], &V1)?;
    Ok(fixture)
}

/// Publishes from `workspace`, and gives what the `chonkstore` command would print: each line of
/// progress, then the report.
fn publish_in(workspace: &Workspace<'_>, path: Option<&str>, rehash: bool) -> Result<String> {
    let mut out = String::new();
    let report = publish(workspace, path, rehash, &mut |progress| {
        out.push_str(&progress.to_string());
        out.push('\n');
    });
    let report = report.map_err(|error| anyhow::anyhow!(chain(&error)))?;
    out.push_str(&report.to_string());
    Ok(out)
}

fn publish_with(fixture: &Fixture, store: &dyn Store, path: Option<&str>) -> Result<String> {
    let workspace = Workspace {
        store,
        ..fixture.workspace()
    };
    publish_in(&workspace, path, false)
}

fn publish_path(fixture: &Fixture, path: Option<&str>) -> Result<String> {
    publish_in(&fixture.workspace(), path, false)
}

fn status_in(workspace: &Workspace<'_>, path: Option<&str>, rehash: bool) -> Result<String> {
    let report = status(workspace, path, rehash);
    let report = report.map_err(|error| anyhow::anyhow!(chain(&error)))?;
    Ok(report.to_string())
}

fn status_of(fixture: &Fixture, path: Option<&str>, rehash: bool) -> Result<String> {
    status_in(&fixture.workspace(), path, rehash)
}

fn fetch_in(workspace: &Workspace<'_>, paths: &[&str], rev: Option<&str>) -> Result<()> {
    let report = fetch(workspace, paths, rev, &mut |_| {});
    let report = report.map_err(|error| anyhow::anyhow!(chain(&error)))?;
    report.result()?;
    Ok(())
}

fn fetch_paths(fixture: &Fixture, paths: &[&str]) -> Result<()> {
    fetch_in(&fixture.workspace(), paths, None)
}

/// Fetches all of `photos` into another repository that has the lock file of the fixture, and
/// gives the directory of the chonk there.
fn fetch_elsewhere(fixture: &Fixture) -> Result<std::path::PathBuf> {
    let other = fixture.another_repo("other")?;
    let lock = fixture.locations.lock_path(&ChonkName::new("photos")?);
    fs::copy(fixture.repo.join(&lock), other.join(&lock))?;
    let workspace = Workspace {
        repo: &other,
        records: &GitRecords::new(&other, &fixture.locations),
        ..fixture.workspace()
    };
    fetch_in(&workspace, &["photos"], None)?;
    Ok(other.join(".chonks/photos"))
}

/// The listing the lock file of `photos` names for `cut_point`, by path.
fn listing(fixture: &Fixture, cut_point: &str) -> Result<Vec<String>> {
    let lock = fixture.lock("photos")?;
    let line = lock
        .lines
        .get(&CutPoint::parse(cut_point)?)
        .context("no such line")?;
    let wanted = Wanted {
        hash: line.listing,
        what: format!("photos/{cut_point}"),
        lock: "chonkstore/photos.lock".to_owned(),
    };
    let listings = fixture
        .cache
        .listings(&fixture.store, &[wanted], fixture.locations.names())?;
    let listing = listings.get(&line.listing).context("not read")?;
    Ok(listing.files.keys().map(ToString::to_string).collect())
}

fn index_bytes(fixture: &Fixture) -> Result<Option<Vec<u8>>> {
    match fs::read(fixture.tree().index_path(&ChonkName::new("photos")?)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn error_of<T>(outcome: Result<T>) -> Result<String> {
    match outcome {
        Ok(_) => bail!("it succeeded"),
        Err(error) => Ok(format!("{error:#}")),
    }
}

fn remove(fixture: &Fixture, path: &str) -> Result<()> {
    Ok(fs::remove_file(fixture.tree().root().join(path))?)
}

#[test]
fn a_new_chonk_publishes_from_scratch() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["*"])?;
    for (path, bytes) in V1 {
        fixture.write(&format!("photos/{path}"), &String::from_utf8_lossy(bytes))?;
    }
    // A duplicate, which is one object.
    fixture.write("photos/other/y.txt", "x")?;
    let out = status_of(&fixture, None, false)?;
    assert!(
        out.starts_with("photos (new): 6 added, 0 changed, 0 deleted\n"),
        "{out}"
    );
    assert!(
        out.contains("publishing would upload 5 objects, 24 B, and 3 listings"),
        "{out}"
    );

    let out = publish_path(&fixture, None)?;
    assert!(out.starts_with("uploading 5 objects, 24 B\n"), "{out}");
    assert!(
        out.contains("photos: 6 added, 0 changed, 0 deleted\n"),
        "{out}"
    );
    assert!(
        out.contains("git add chonkstore/photos.lock chonkstore/photos.toml"),
        "{out}"
    );
    assert_eq!(fixture.objects()?, 5);
    assert_eq!(listing(&fixture, "other")?, ["x.txt", "y.txt"]);
    assert_eq!(listing(&fixture, ".")?, ["README"]);
    assert_eq!(status_of(&fixture, None, false)?, "photos: no changes\n");

    // What was published fetches into another worktree, byte for byte.
    let other = fetch_elsewhere(&fixture)?;
    assert_eq!(fs::read(other.join("work/pages/p2.jpg"))?, b"page two");
    Ok(())
}

/// Publish names for `git add` only the files git sees as changed or untracked: not a description
/// already committed, but the description of a chonk new to git.
#[test]
fn publish_suggests_what_git_has_not_got() -> Result<()> {
    let fixture = Fixture::new()?;
    run_git(&fixture.repo, &["init", "-q"])?;
    fixture.describe("photos", &["*"])?;
    commit_all(&fixture.repo, "describe photos")?;
    fixture.describe("parts", &["*"])?;
    fixture.write("photos/work/a.txt", "a")?;
    fixture.write("parts/work/b.txt", "b")?;
    let out = publish_path(&fixture, None)?;
    assert!(
        out.ends_with(
            "git add chonkstore/parts.lock chonkstore/parts.toml chonkstore/photos.lock\n"
        ),
        "{out}"
    );
    Ok(())
}

#[test]
fn status_shows_what_changed() -> Result<()> {
    let fixture = published()?;
    fetch_paths(&fixture, &["photos/work"])?;
    assert_eq!(status_of(&fixture, None, false)?, "photos: no changes\n");

    fixture.write("photos/work/meta.json", "{\"v\": 2}")?;
    remove(&fixture, "photos/work/pages/p2.jpg")?;
    fixture.write("photos/work/pages/p3.jpg", "page one")?;
    fixture.write("photos/new/a.txt", "new")?;
    fixture.write("photos/work/.DS_Store", "ignored")?;
    let out = status_of(&fixture, None, false)?;
    assert_eq!(
        out,
        "photos: 2 added, 1 changed, 1 deleted\n\
         \x20 added    .chonks/photos/new/a.txt\n\
         \x20 added    .chonks/photos/work/pages/p3.jpg\n\
         \x20 changed  .chonks/photos/work/meta.json\n\
         \x20 deleted  .chonks/photos/work/pages/p2.jpg\n\
         \x20 new cut points: new\n\
         \x20 publishing would upload 2 objects, 11 B, and 2 listings\n"
    );
    // Status does not change anything.
    assert_eq!(status_of(&fixture, None, false)?, out);
    assert_eq!(
        status_of(&fixture, Some("photos/other"), false)?,
        "photos: no changes\n"
    );
    Ok(())
}

/// A file never fetched is carried over into the new listing; a file fetched and then deleted is
/// left out of it.
#[test]
fn never_fetched_files_survive_and_deleted_ones_go() -> Result<()> {
    let fixture = published()?;
    fetch_paths(&fixture, &["photos/work/pages/p1.jpg"])?;
    let before = fixture.lock("photos")?;
    remove(&fixture, "photos/work/pages/p1.jpg")?;
    fixture.write("photos/work/new.txt", "new")?;
    let stale = format!("photos/work/.new.txt.1-1{TEMP_SUFFIX}");
    fixture.write(&stale, "left over")?;

    publish_path(&fixture, Some("photos"))?;
    assert_eq!(
        listing(&fixture, "work")?,
        ["meta.json", "new.txt", "pages/p2.jpg"]
    );
    let after = fixture.lock("photos")?;
    for cut_point in [".", "other"] {
        let cut_point = CutPoint::parse(cut_point)?;
        assert_eq!(after.lines.get(&cut_point), before.lines.get(&cut_point));
    }
    assert!(!fixture.exists(&stale));
    assert_eq!(status_of(&fixture, None, false)?, "photos: no changes\n");
    Ok(())
}

/// Publishing what is already published writes nothing to git and nothing to the store.
#[test]
fn an_unchanged_republish_changes_nothing() -> Result<()> {
    let fixture = published()?;
    fetch_paths(&fixture, &["photos"])?;
    let lock = fixture.lock_bytes("photos")?;
    let objects = fixture.objects()?;
    assert_eq!(publish_path(&fixture, None)?, "nothing to publish\n");
    assert_eq!(
        publish_in(&fixture.workspace(), None, true)?,
        "nothing to publish\n"
    );
    assert_eq!(fixture.lock_bytes("photos")?, lock);
    assert_eq!(fixture.objects()?, objects);

    // A change and its undoing give back the same lock file, but for the day it changed.
    fixture.write("photos/README", "changed")?;
    publish_path(&fixture, None)?;
    assert_ne!(fixture.lock_bytes("photos")?, lock);
    fixture.write("photos/README", "hello")?;
    publish_path(&fixture, None)?;
    let lines = |bytes: Option<Vec<u8>>| -> Vec<String> {
        String::from_utf8_lossy(&bytes.unwrap_or_default())
            .lines()
            .map(|line| line.split(' ').skip(4).collect::<Vec<_>>().join(" "))
            .collect()
    };
    assert_eq!(lines(fixture.lock_bytes("photos")?), lines(lock));
    Ok(())
}

/// Where a failure is injected into a local store.
#[derive(Clone, Copy, Debug)]
enum Fail {
    Exists,
    Objects,
    Listings,
}

struct Failing {
    store: LocalStore,
    fail: Fail,
}

impl Store for Failing {
    fn identity(&self) -> String {
        self.store.identity()
    }

    fn exists(&self, keys: &[Key]) -> crate::Result<BTreeSet<Key>> {
        if matches!(self.fail, Fail::Exists) {
            return Err(error!(Unavailable, "the network went away"));
        }
        self.store.exists(keys)
    }

    fn download(
        &self,
        requests: &[Download],
    ) -> crate::Result<Vec<Result<Checked, TransferError>>> {
        self.store.download(requests)
    }

    fn upload(&self, requests: &[Upload]) -> crate::Result<Vec<Result<Uploaded, TransferError>>> {
        let failing = match self.fail {
            Fail::Exists => None,
            Fail::Objects => Some(Kind::Object),
            Fail::Listings => Some(Kind::Listing),
        };
        let upload = |(place, request): (usize, &Upload)| {
            // The first of a batch fails, and the rest go through.
            if Some(request.key.kind) == failing && place == 0 {
                return Err(TransferError::Other("the network went away".to_owned()));
            }
            let outcomes = self.store.upload(std::slice::from_ref(request)).ok();
            outcomes
                .and_then(|mut outcomes| outcomes.pop())
                .unwrap_or(Err(TransferError::Other("no outcome".to_owned())))
        };
        Ok(requests.iter().enumerate().map(upload).collect())
    }

    fn list(&self, prefix: Prefix) -> crate::Result<Vec<Stored>> {
        self.store.list(prefix)
    }
}

/// Whether a temp file is in the state directory of the chonk tree.
fn temp_file_left(fixture: &Fixture) -> Result<bool> {
    let entries = fs::read_dir(fixture.tree().state_dir())?.collect::<std::io::Result<Vec<_>>>()?;
    Ok(entries
        .iter()
        .any(|entry| entry.file_name().to_string_lossy().ends_with(TEMP_SUFFIX)))
}

/// A failure at any step before the lock file is rewritten leaves the lock file and the local
/// index byte for byte as they were, and the same publish run again finishes the job.
#[test]
fn a_failure_leaves_the_lock_file_alone() -> Result<()> {
    for fail in [Fail::Exists, Fail::Objects, Fail::Listings] {
        let fixture = published()?;
        fetch_paths(&fixture, &["photos/work"])?;
        fixture.write("photos/work/meta.json", "{\"v\": 2}")?;
        fixture.write("photos/work/a.txt", "a")?;
        fixture.write("photos/other/b.txt", "b")?;
        let lock = fixture.lock_bytes("photos")?;
        let index = index_bytes(&fixture)?;
        let failing = Failing {
            store: fixture.store.clone(),
            fail,
        };
        let message = error_of(publish_with(&fixture, &failing, None))?;
        assert!(
            message.contains("the network went away"),
            "{fail:?}: {message}"
        );
        assert_eq!(fixture.lock_bytes("photos")?, lock, "{fail:?}");
        assert_eq!(index_bytes(&fixture)?, index, "{fail:?}");
        assert!(!temp_file_left(&fixture)?, "{fail:?}");

        publish_path(&fixture, None)?;
        assert_ne!(fixture.lock_bytes("photos")?, lock, "{fail:?}");
        assert_eq!(listing(&fixture, "other")?, ["b.txt", "x.txt"], "{fail:?}");
        assert_eq!(status_of(&fixture, None, false)?, "photos: no changes\n");
    }
    Ok(())
}

/// When someone else's publish moves a lock line after it was fetched here, status and publish
/// stop until a fetch brings the cut point up to it, and then the local edits are published on top
/// of their change.
#[test]
fn a_moved_lock_line_stops_until_fetched() -> Result<()> {
    let fixture = published()?;
    fetch_paths(&fixture, &["photos/work"])?;
    fixture.write("photos/work/meta.json", "{\"mine\": true}")?;
    let mut theirs = V1;
    theirs[1] = ("work/pages/p1.jpg", b"their page one");
    fixture.publish("photos", &["*"], &theirs)?;
    let lock = fixture.lock_bytes("photos")?;

    let message = error_of(status_of(&fixture, None, false))?;
    assert!(
        message.contains("chonkstore fetch photos/work"),
        "{message}"
    );
    let message = error_of(publish_path(&fixture, None))?;
    assert!(
        message.contains("chonkstore fetch photos/work"),
        "{message}"
    );
    assert_eq!(fixture.lock_bytes("photos")?, lock);
    // Other cut points are not held up.
    publish_path(&fixture, Some("photos/other"))?;

    fetch_paths(&fixture, &["photos/work"])?;
    let out = status_of(&fixture, None, false)?;
    assert!(
        out.contains("changed  .chonks/photos/work/meta.json"),
        "{out}"
    );
    publish_path(&fixture, None)?;
    let other = fetch_elsewhere(&fixture)?;
    let read = |path: &str| fs::read_to_string(other.join(path));
    assert_eq!(read("work/meta.json")?, "{\"mine\": true}");
    assert_eq!(read("work/pages/p1.jpg")?, "their page one");
    Ok(())
}

/// Changing `cut` regroups the files at the next publish, whether or not they were fetched, and
/// uploads listings but no data.
#[test]
fn a_new_cut_regroups_without_uploading_data() -> Result<()> {
    let fixture = published()?;
    fetch_paths(&fixture, &["photos/other"])?;
    let objects = fixture.objects()?;
    fixture.describe("photos", &["*", "work/pages"])?;

    let message = error_of(publish_path(&fixture, Some("photos/work")))?;
    assert!(message.contains("Publish all of it at once"), "{message}");
    let out = status_of(&fixture, None, false)?;
    assert!(out.contains("new cut points: work/pages"), "{out}");
    assert!(out.contains("0 added, 0 changed, 0 deleted"), "{out}");
    assert!(
        out.contains("upload 0 objects, 0 B, and 2 listings"),
        "{out}"
    );

    publish_path(&fixture, None)?;
    assert_eq!(fixture.objects()?, objects);
    assert_eq!(listing(&fixture, "work")?, ["meta.json"]);
    assert_eq!(listing(&fixture, "work/pages")?, ["p1.jpg", "p2.jpg"]);
    assert_eq!(status_of(&fixture, None, false)?, "photos: no changes\n");

    // And back again.
    fixture.describe("photos", &["*"])?;
    publish_path(&fixture, None)?;
    assert_eq!(
        listing(&fixture, "work")?,
        ["meta.json", "pages/p1.jpg", "pages/p2.jpg"]
    );
    assert_eq!(fixture.lock("photos")?.lines.len(), 3);
    assert_eq!(fixture.objects()?, objects);
    Ok(())
}

/// A regroup of a fetched cut point keeps a file deleted here deleted.
#[test]
fn a_regroup_keeps_a_local_deletion() -> Result<()> {
    let fixture = published()?;
    fetch_paths(&fixture, &["photos/work"])?;
    remove(&fixture, "photos/work/pages/p1.jpg")?;
    fixture.describe("photos", &["*", "work/pages"])?;
    let out = status_of(&fixture, None, false)?;
    assert!(out.contains("0 added, 0 changed, 1 deleted"), "{out}");
    assert!(
        out.contains("deleted  .chonks/photos/work/pages/p1.jpg"),
        "{out}"
    );

    publish_path(&fixture, None)?;
    assert_eq!(listing(&fixture, "work")?, ["meta.json"]);
    assert_eq!(listing(&fixture, "work/pages")?, ["p2.jpg"]);
    assert_eq!(status_of(&fixture, None, false)?, "photos: no changes\n");
    Ok(())
}

/// A new cut pattern takes files that were at the root, never fetched, into a cut point of their
/// own, without uploading their bytes.
#[test]
fn a_new_cut_takes_files_from_the_root() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["work"])?;
    fixture.publish("photos", &["work"], &V1)?;
    assert_eq!(listing(&fixture, ".")?, ["README", "other/x.txt"]);
    let objects = fixture.objects()?;

    fixture.describe("photos", &["work", "other"])?;
    let out = status_of(&fixture, None, false)?;
    assert!(out.contains("new cut points: other"), "{out}");
    assert!(
        out.contains("upload 0 objects, 0 B, and 2 listings"),
        "{out}"
    );
    publish_path(&fixture, None)?;
    assert_eq!(listing(&fixture, ".")?, ["README"]);
    assert_eq!(listing(&fixture, "other")?, ["x.txt"]);
    assert_eq!(fixture.objects()?, objects);
    assert_eq!(status_of(&fixture, None, false)?, "photos: no changes\n");
    Ok(())
}

/// A publish that rewrote the lock file but was stopped before it saved the local index leaves the
/// bases of the index behind the lock file. Status then asks for a fetch, which finds the files
/// already as the lock file has them, and after it there is nothing to publish.
#[test]
fn a_crash_before_the_index_is_saved_needs_a_fetch() -> Result<()> {
    let fixture = published()?;
    fetch_paths(&fixture, &["photos"])?;
    fixture.write("photos/work/meta.json", "{\"v\": 2}")?;
    let index = index_bytes(&fixture)?.context("no index")?;
    publish_path(&fixture, None)?;
    fs::write(fixture.tree().index_path(&ChonkName::new("photos")?), index)?;

    let message = error_of(status_of(&fixture, None, false))?;
    assert!(
        message.contains("chonkstore fetch photos/work"),
        "{message}"
    );
    fetch_paths(&fixture, &["photos"])?;
    assert_eq!(fixture.read("photos/work/meta.json")?, "{\"v\": 2}");
    assert_eq!(status_of(&fixture, None, false)?, "photos: no changes\n");
    Ok(())
}

/// Copies everything in the store at `from` but `without` into `to`.
fn copy_store_without(from: &Path, to: &LocalStore, without: Key) -> Result<()> {
    let source = LocalStore::new(from);
    let mut keys = Vec::new();
    for kind in [Kind::Object, Kind::Listing] {
        let stored = source.list(Prefix { kind, shard: None })?;
        keys.extend(stored.into_iter().map(|stored| stored.key));
    }
    for key in keys.into_iter().filter(|key| *key != without) {
        let source = from.join(key.to_string());
        let request = Upload {
            key,
            check: None,
            source,
        };
        if let Some(Err(error)) = to.upload(&[request])?.pop() {
            bail!("copying {key}: {error}");
        }
    }
    Ok(())
}

/// The local index vouches for its files only in the store it was written with, and a listing
/// cached from one store says nothing of another.
///
/// Here the second store has every object and listing the lock file names, but not the bytes of a
/// file fetched from an older commit, which only the index records. Pointed at it, status says the
/// index is from another store, and publish uploads those bytes. That store verifies a checksum
/// that has to be computed, so the file is read again for it. Pointed at an empty store, the
/// publish stops at the listings.
#[test]
fn another_store_is_asked_what_it_has() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["*"])?;
    run_git(&fixture.repo, &["init", "-q"])?;
    fixture.publish("photos", &["*"], &V1)?;
    commit_all(&fixture.repo, "v1")?;
    fixture.publish("photos", &["*"], &[("README", b"hello again")])?;
    fetch_in(&fixture.workspace(), &["photos/README"], Some("HEAD"))?;
    let old_readme = Key {
        kind: Kind::Object,
        hash: Sha256Hash::of_bytes(b"hello"),
    };

    // A copy of the store as the lock file has it now, without the old README.
    let other = LocalStore::new(fixture.beside("other-store"));
    copy_store_without(&fixture.store_dir, &other, old_readme)?;
    let other = Verifying::new(other, UploadCheck::Computed(BYTE_SUM));
    let caches = fixture.beside("other-caches");
    let cache = ListingCache::new(&caches, &other);
    assert_ne!(cache.root(), fixture.cache.root());
    let workspace = Workspace {
        store: &other,
        cache: &cache,
        ..fixture.workspace()
    };

    let out = status_in(&workspace, None, false)?;
    assert!(
        out.contains(&format!(
            "the local index was written with {}, so the store is asked",
            fixture.store.identity()
        )),
        "{out}"
    );
    assert!(out.contains("upload 1 object, 5 B"), "{out}");
    publish_in(&workspace, None, false)?;
    assert!(other.exists(&[old_readme])?.contains(&old_readme));
    // The sum of the bytes of "hello" is 532, which is 20 and then 2 times 256.
    let sum = Digest::new("byte-sum", vec![20, 2, 0, 0, 0, 0, 0, 0]);
    assert_eq!(other.carried.borrow().first(), Some(&Some(sum)));
    assert_eq!(status_in(&workspace, None, false)?, "photos: no changes\n");

    let empty = LocalStore::new(fixture.beside("empty"));
    let cache = ListingCache::new(&caches, &empty);
    let workspace = Workspace {
        store: &empty,
        cache: &cache,
        ..fixture.workspace()
    };
    let message = error_of(publish_in(&workspace, None, false))?;
    assert!(message.contains("the store has no listing"), "{message}");
    Ok(())
}

/// A path publishes only the cut points it touches.
#[test]
fn a_path_publishes_its_cut_points() -> Result<()> {
    let fixture = published()?;
    fetch_paths(&fixture, &["photos"])?;
    fixture.write("photos/work/pages/p1.jpg", "edited")?;
    fixture.write("photos/other/x.txt", "edited")?;
    fixture.write("photos/README", "edited")?;
    let before = fixture.lock("photos")?;
    publish_path(&fixture, Some("photos/work/pages"))?;
    let after = fixture.lock("photos")?;
    let changed: Vec<String> = after
        .lines
        .iter()
        .filter(|(cut_point, line)| before.lines.get(*cut_point) != Some(*line))
        .map(|(cut_point, _)| cut_point.to_string())
        .collect();
    assert_eq!(changed, ["work"]);
    publish_path(&fixture, Some("photos/README"))?;
    let out = status_of(&fixture, None, false)?;
    assert!(out.starts_with("photos: 0 added, 1 changed"), "{out}");
    assert!(out.contains("changed  .chonks/photos/other/x.txt"), "{out}");
    Ok(())
}

#[test]
fn refuses_what_the_store_cannot_hold() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.write("photos/a.txt", "a")?;
    let message = error_of(publish_path(&fixture, None))?;
    assert!(
        message.contains("has no description. Write chonkstore/photos.toml"),
        "{message}"
    );
    assert!(error_of(status_of(&fixture, None, false))?.contains("has no description"));

    let fixture = published()?;
    let chonk = fixture.tree().root().join("photos");
    fixture.write("photos/work/META.json", "{}")?;
    let message = error_of(publish_path(&fixture, None))?;
    assert!(message.contains("differ only in case"), "{message}");
    // On a file system that ignores case, `work` would take in `Work/x.txt`.
    fs::remove_dir_all(chonk.join("work"))?;
    fixture.write("photos/Work/x.txt", "x")?;
    let message = error_of(publish_path(&fixture, None))?;
    assert!(message.contains("differ only in case"), "{message}");
    fs::remove_dir_all(chonk.join("Work"))?;

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("a.txt", chonk.join("link"))?;
        let message = error_of(publish_path(&fixture, None))?;
        assert!(message.contains("link is a symbolic link"), "{message}");
        fs::remove_file(chonk.join("link"))?;
    }
    assert_eq!(
        fixture.lock_bytes("photos")?,
        Some(fixture.lock("photos")?.to_bytes())
    );
    assert_eq!(publish_path(&fixture, None)?, "nothing to publish\n");
    Ok(())
}

/// A file whose size and modification time are what the index recorded is taken as it was, unless
/// asked to hash everything.
#[test]
fn rehash_reads_every_file() -> Result<()> {
    let fixture = published()?;
    fetch_paths(&fixture, &["photos/README"])?;
    let path = fixture.tree().root().join("photos/README");
    let modified = fs::metadata(&path)?.modified()?;
    fs::write(&path, "jello")?;
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(modified)?;
    assert_eq!(status_of(&fixture, None, false)?, "photos: no changes\n");
    let out = status_of(&fixture, None, true)?;
    assert!(out.contains("changed  .chonks/photos/README"), "{out}");
    Ok(())
}

/// Writes the description of `photos` and 200 small files of it, in seven directories, in `repo`.
fn write_many(fixture: &Fixture, repo: &Path) -> Result<()> {
    let description = fixture
        .locations
        .description_path(&ChonkName::new("photos")?);
    fs::write(
        repo.join(description),
        "about = \"a\"\nsource = \"b\"\ncut = [\"*\"]\n",
    )?;
    for index in 0..200 {
        let file = repo.join(format!(".chonks/photos/w{}/f{index}.txt", index % 7));
        fs::create_dir_all(file.parent().context("no parent")?)?;
        fs::write(file, format!("file {index}"))?;
    }
    Ok(())
}

/// Two worktrees publishing the same files at the same moment both succeed, write the same lock
/// file, and store each object once.
#[test]
fn two_publishes_at_once_do_no_harm() -> Result<()> {
    let fixture = Fixture::new()?;
    let repos = [fixture.another_repo("one")?, fixture.another_repo("two")?];
    for repo in &repos {
        write_many(&fixture, repo)?;
    }
    let barrier = Barrier::new(repos.len());
    let publish_from = |repo: &Path| -> Result<String> {
        let store = LocalStore::new(&fixture.store_dir);
        let cache = fixture.cache.clone();
        let workspace = Workspace {
            repo,
            locations: &fixture.locations,
            records: &GitRecords::new(repo, &fixture.locations),
            store: &store,
            cache: &cache,
        };
        barrier.wait();
        publish_in(&workspace, None, false)
    };
    let outcomes: Vec<Result<String>> = thread::scope(|scope| {
        let workers: Vec<_> = repos
            .iter()
            .map(|repo| scope.spawn(|| publish_from(repo)))
            .collect();
        let joined = workers.into_iter().map(|worker| {
            let outcome = worker.join();
            outcome.unwrap_or_else(|_| Err(anyhow::anyhow!("a publish panicked")))
        });
        joined.collect()
    });
    for outcome in outcomes {
        outcome?;
    }
    let [one, two] = &repos;
    let lock = fixture.locations.lock_path(&ChonkName::new("photos")?);
    assert_eq!(fs::read(one.join(&lock))?, fs::read(two.join(&lock))?);
    assert_eq!(fixture.objects()?, 200);
    Ok(())
}

/// Only one chonkstore at a time writes to the chonk tree and the local indexes of a worktree.
#[test]
fn one_publish_at_a_time() -> Result<()> {
    let fixture = published()?;
    let lock = fixture.tree().lock()?;
    let message = error_of(publish_path(&fixture, None))?;
    assert!(
        message.contains("another chonkstore (process "),
        "{message}"
    );
    drop(lock);
    publish_path(&fixture, None)?;
    Ok(())
}
