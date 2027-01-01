//! Fetches from a local store into a chonk tree, with no network.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use super::fetch;
use crate::ErrorKind;
use crate::model::{ChonkName, ChonkPath, CutPoint, Key, Prefix};
use crate::model::{DEFAULT_STATE_DIR as STATE_DIR, DEFAULT_TEMP_SUFFIX as TEMP_SUFFIX};
use crate::store::{Checked, Download, LocalStore, Store, Stored, TransferError, Upload, Uploaded};
use crate::survey::Workspace;
use crate::tests::fixture::{Fixture, commit_all, run_git};
use crate::tree::LocalIndex;

const V1: [(&str, &[u8]); 5] = [
    ("work/meta.json", b"{}"),
    ("work/pages/p1.jpg", b"page one"),
    ("work/pages/p2.jpg", b"page two"),
    ("other/x.txt", b"x"),
    ("README", b"hello"),
];

/// Fetches `paths` from `store`, and gives what the `chonkstore` command would print: each line
/// of progress, then the report. A file that could not be fetched is an error.
fn fetch_with(
    fixture: &Fixture,
    store: &dyn Store,
    paths: &[&str],
    rev: Option<&str>,
) -> crate::Result<String> {
    let workspace = Workspace {
        store,
        ..fixture.workspace()
    };
    let mut out = String::new();
    let report = fetch(&workspace, paths, rev, &mut |progress| {
        out.push_str(&progress.to_string());
        out.push('\n');
    })?;
    out.push_str(&report.to_string());
    report.result()?;
    Ok(out)
}

fn fetch_paths(fixture: &Fixture, paths: &[&str]) -> crate::Result<String> {
    fetch_with(fixture, &fixture.store, paths, None)
}

fn index(fixture: &Fixture) -> Result<LocalIndex> {
    Ok(fixture.tree().load_index(&ChonkName::new("photos")?)?)
}

/// Adds every file under `dir` to `found`, by path relative to `root`, with the state directory
/// of chonkstore left out.
fn files_under(root: &Path, dir: &Path, found: &mut BTreeSet<String>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == STATE_DIR {
            continue;
        }
        if entry.file_type()?.is_dir() {
            files_under(root, &entry.path(), found)?;
        } else {
            let relative = entry.path().strip_prefix(root)?.to_owned();
            found.insert(relative.to_string_lossy().into_owned());
        }
    }
    Ok(())
}

fn tree(fixture: &Fixture) -> Result<Vec<String>> {
    let mut found = BTreeSet::new();
    let tree = fixture.tree();
    files_under(tree.root(), tree.root(), &mut found)?;
    Ok(found.into_iter().collect())
}

#[test]
fn each_kind_of_path() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;

    let out = fetch_paths(&fixture, &["photos/work/pages/p1.jpg"])?;
    assert_eq!(out, "fetching 1 file, 8 B (0 files already here)\n");
    assert_eq!(tree(&fixture)?, ["photos/work/pages/p1.jpg"]);
    assert_eq!(fixture.read("photos/work/pages/p1.jpg")?, "page one");

    let out = fetch_paths(&fixture, &[".chonks/photos/work/pages/"])?;
    assert_eq!(out, "fetching 1 file, 8 B (1 file already here)\n");
    assert_eq!(
        tree(&fixture)?,
        ["photos/work/pages/p1.jpg", "photos/work/pages/p2.jpg"]
    );

    fetch_paths(&fixture, &["photos/work"])?;
    assert!(fixture.exists("photos/work/meta.json"));
    assert!(!fixture.exists("photos/other"));

    fetch_paths(&fixture, &["photos/."])?;
    assert_eq!(tree(&fixture)?.len(), 4);

    let out = fetch_paths(&fixture, &["photos"])?;
    assert_eq!(out, "fetching 1 file, 1 B (4 files already here)\n");
    assert_eq!(tree(&fixture)?.len(), 5);
    assert_eq!(index(&fixture)?.files.len(), 5);
    assert_eq!(index(&fixture)?.bases.len(), 3);

    for nothing in [
        "photos/work/nothing",
        "photos/nothing/at/all",
        "other-chonk",
    ] {
        let error = fetch_paths(&fixture, &[nothing]).err();
        let kind = error.as_ref().map(crate::Error::kind);
        assert_eq!(kind, Some(ErrorKind::NotFound), "{nothing}: {error:?}");
    }
    assert!(fetch_paths(&fixture, &[""]).is_err());
    Ok(())
}

/// A local store that fails every second object it is asked to download, and serves listings as
/// they are.
struct Flaky {
    store: LocalStore,
}

impl Store for Flaky {
    fn identity(&self) -> String {
        self.store.identity()
    }

    fn exists(&self, keys: &[Key]) -> crate::Result<BTreeSet<Key>> {
        self.store.exists(keys)
    }

    fn download(
        &self,
        requests: &[Download],
    ) -> crate::Result<Vec<Result<Checked, TransferError>>> {
        let mut outcomes = self.store.download(requests)?;
        let objects = outcomes
            .iter_mut()
            .zip(requests)
            .filter(|(_, request)| request.size.is_some());
        for (_, (outcome, request)) in objects.enumerate().filter(|(place, _)| place % 2 == 1) {
            let _ = fs::remove_file(&request.destination);
            *outcome = Err(TransferError::Other("the network went away".to_owned()));
        }
        Ok(outcomes)
    }

    fn upload(&self, requests: &[Upload]) -> crate::Result<Vec<Result<Uploaded, TransferError>>> {
        self.store.upload(requests)
    }

    fn list(&self, prefix: Prefix) -> crate::Result<Vec<Stored>> {
        self.store.list(prefix)
    }
}

/// A fetch that fails part way keeps what it got, and running it again gets only the rest. So
/// does one whose index was lost after the files were in place.
#[test]
fn an_interrupted_fetch_runs_again() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let flaky = Flaky {
        store: fixture.store.clone(),
    };
    let error = fetch_with(&fixture, &flaky, &["photos"], None)
        .err()
        .context("it fetched")?;
    let message = error.to_string();
    assert!(message.contains("the network went away"), "{message}");
    let got = tree(&fixture)?.len();
    assert!(got > 0 && got < 5, "{got}");
    assert_eq!(index(&fixture)?.files.len(), got);

    let out = fetch_paths(&fixture, &["photos"])?;
    assert!(
        out.starts_with(&format!("fetching {} file", 5 - got)),
        "{out}"
    );
    assert_eq!(tree(&fixture)?.len(), 5);

    fs::remove_file(fixture.tree().index_path(&ChonkName::new("photos")?))?;
    let out = fetch_paths(&fixture, &["photos"])?;
    assert_eq!(out, "fetching 0 files, 0 B (5 files already here)\n");
    assert_eq!(index(&fixture)?.files.len(), 5);
    Ok(())
}

/// The listing cache holds nothing the store does not.
#[test]
fn deleting_the_cache_loses_nothing() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    fetch_paths(&fixture, &["photos/work"])?;
    fs::remove_dir_all(fixture.cache.root())?;
    fs::remove_file(fixture.tree().root().join("photos/work/meta.json"))?;
    fetch_paths(&fixture, &["photos"])?;
    assert_eq!(tree(&fixture)?.len(), 5);
    Ok(())
}

/// When the lock file moves, files with no local edits follow it, even those not named in this
/// fetch, and the base moves with them.
#[test]
fn a_moved_lock_line_updates_what_was_not_edited() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    fetch_paths(&fixture, &["photos/work"])?;
    let v2 = fixture.publish(
        "photos",
        &["*"],
        &[
            ("work/meta.json", b"{\"v\": 2}"),
            ("work/pages/p1.jpg", b"page one"),
            ("work/pages/p3.jpg", b"page three"),
            ("other/x.txt", b"x"),
            ("README", b"hello"),
        ],
    )?;
    let out = fetch_paths(&fixture, &["photos/work/pages/p3.jpg"])?;
    assert!(!out.contains("left alone"), "{out}");
    assert_eq!(
        tree(&fixture)?,
        [
            "photos/work/meta.json",
            "photos/work/pages/p1.jpg",
            "photos/work/pages/p3.jpg"
        ]
    );
    assert_eq!(fixture.read("photos/work/meta.json")?, "{\"v\": 2}");
    let work = CutPoint::parse("work")?;
    let line = v2.lines.get(&work).context("no line for work")?;
    assert_eq!(index(&fixture)?.bases.get(&work), Some(&line.listing));
    let gone = ChonkPath::new("work/pages/p2.jpg")?;
    assert!(!index(&fixture)?.files.contains_key(&gone));
    Ok(())
}

/// A file with local edits is never overwritten, when the lock file moves or when it does not,
/// and is named instead.
#[test]
fn local_edits_are_left_alone() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    fetch_paths(&fixture, &["photos/work"])?;
    fixture.write("photos/work/pages/p1.jpg", "my own page one")?;
    fixture.write("photos/work/pages/p2.jpg", "my own page two")?;

    let out = fetch_paths(&fixture, &["photos/work"])?;
    assert!(
        out.contains("left alone: .chonks/photos/work/pages/p1.jpg: it has local edits"),
        "{out}"
    );

    fixture.publish(
        "photos",
        &["*"],
        &[
            ("work/meta.json", b"{\"v\": 2}"),
            ("work/pages/p1.jpg", b"their page one"),
            ("other/x.txt", b"x"),
            ("README", b"hello"),
        ],
    )?;
    let out = fetch_paths(&fixture, &["photos/work"])?;
    assert!(
        out.contains("left alone: .chonks/photos/work/pages/p1.jpg: it has local edits"),
        "{out}"
    );
    assert!(
        out.contains(
            "left alone: .chonks/photos/work/pages/p2.jpg: it has local edits, and the lock file \
             no longer has it"
        ),
        "{out}"
    );
    assert_eq!(fixture.read("photos/work/pages/p1.jpg")?, "my own page one");
    assert_eq!(fixture.read("photos/work/pages/p2.jpg")?, "my own page two");
    assert_eq!(fixture.read("photos/work/meta.json")?, "{\"v\": 2}");

    // A file chonkstore never fetched is not overwritten either.
    fixture.write("photos/README", "mine")?;
    let out = fetch_paths(&fixture, &["photos/README"])?;
    assert!(
        out.contains("a file that was not fetched is in its place"),
        "{out}"
    );
    assert_eq!(fixture.read("photos/README")?, "mine");
    Ok(())
}

/// A revision fetches what the lock file of an older commit names, as local edits on top of the
/// current version: the base stays that of the working tree, and a plain fetch leaves the files
/// alone until they are deleted and fetched again.
#[test]
fn an_older_commit() -> Result<()> {
    let fixture = Fixture::new()?;
    run_git(&fixture.repo, &["init", "-q"])?;
    fixture.publish("photos", &["*"], &V1)?;
    commit_all(&fixture.repo, "v1")?;
    let v2 = fixture.publish("photos", &["*"], &[("README", b"hello again")])?;

    fetch_with(&fixture, &fixture.store, &["photos/README"], Some("HEAD"))?;
    assert_eq!(fixture.read("photos/README")?, "hello");
    let root = v2.lines.get(&CutPoint::Root).context("no root line")?;
    assert_eq!(
        index(&fixture)?.bases.get(&CutPoint::Root),
        Some(&root.listing)
    );

    let out = fetch_paths(&fixture, &["photos/README"])?;
    assert!(
        out.contains("left alone: .chonks/photos/README: it has local edits"),
        "{out}"
    );
    assert_eq!(fixture.read("photos/README")?, "hello");

    fs::remove_file(fixture.tree().root().join("photos/README"))?;
    fetch_paths(&fixture, &["photos/README"])?;
    assert_eq!(fixture.read("photos/README")?, "hello again");

    // A cut point whose lock line moved since it was fetched is brought up to it first.
    fixture.publish("photos", &["*"], &[("README", b"hello a third time")])?;
    let error = fetch_with(&fixture, &fixture.store, &["photos/README"], Some("HEAD"))
        .err()
        .context("it fetched")?;
    let message = error.to_string();
    assert!(message.contains("has moved"), "{message}");
    assert!(message.contains("`chonkstore fetch photos/.`"), "{message}");
    Ok(())
}

#[test]
fn fetching_an_older_file_leaves_its_neighbors_alone() -> Result<()> {
    let fixture = Fixture::new()?;
    run_git(&fixture.repo, &["init", "-q"])?;
    fixture.publish("photos", &["*"], &V1)?;
    commit_all(&fixture.repo, "v1")?;
    fixture.publish(
        "photos",
        &["*"],
        &[
            ("work/meta.json", b"{\"v\": 2}"),
            ("work/pages/p1.jpg", b"page one, revised"),
            ("work/pages/p3.jpg", b"page three"),
        ],
    )?;
    fetch_paths(&fixture, &["photos/work"])?;
    let before = index(&fixture)?;

    fetch_with(
        &fixture,
        &fixture.store,
        &["photos/work/meta.json"],
        Some("HEAD"),
    )?;

    assert_eq!(fixture.read("photos/work/meta.json")?, "{}");
    let after = index(&fixture)?;
    assert_eq!(after.bases, before.bases);
    for (relative, bytes) in [
        ("work/pages/p1.jpg", "page one, revised"),
        ("work/pages/p3.jpg", "page three"),
    ] {
        assert_eq!(fixture.read(&format!("photos/{relative}"))?, bytes);
        let path = ChonkPath::new(relative)?;
        assert_eq!(after.files.get(&path), before.files.get(&path));
    }
    Ok(())
}

/// A new cut point carved out of a fetched one moves the lock line of the old one. A fetch of part
/// of the old one leaves the files that moved to the new one where they are.
#[test]
fn a_regrouping_keeps_files_that_moved_to_a_new_cut_point() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    fetch_paths(&fixture, &["photos"])?;
    fixture.publish("photos", &["*", "work/pages"], &V1)?;
    let out = fetch_paths(&fixture, &["photos/work/meta.json"])?;
    assert!(!out.contains("left alone"), "{out}");
    assert_eq!(tree(&fixture)?.len(), 5);
    assert_eq!(index(&fixture)?.files.len(), 5);

    // A file of the new cut point was fetched from the old one, whose listing says what it held,
    // so it is updated and not taken for an edit.
    let mut v2 = V1;
    v2[1] = ("work/pages/p1.jpg", b"page one, again");
    fixture.publish("photos", &["*", "work/pages"], &v2)?;
    let out = fetch_paths(&fixture, &["photos/work/pages"])?;
    assert!(!out.contains("left alone"), "{out}");
    assert_eq!(fixture.read("photos/work/pages/p1.jpg")?, "page one, again");
    Ok(())
}

/// Temp files an interrupted fetch left behind are swept away by the next fetch that writes
/// beside them.
#[test]
fn leftover_temp_files_are_swept() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let leftover = format!("photos/work/pages/.p2.jpg.1-0{TEMP_SUFFIX}");
    fixture.write(&leftover, "half a page")?;
    fetch_paths(&fixture, &["photos/work/pages"])?;
    assert!(!fixture.exists(&leftover));
    assert_eq!(tree(&fixture)?.len(), 2);
    Ok(())
}

/// Only one chonkstore at a time writes to the chonk tree and the local indexes of a worktree.
#[test]
fn one_fetch_at_a_time() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let lock = fixture.tree().lock()?;
    let error = fetch_paths(&fixture, &["photos"])
        .err()
        .context("it fetched")?;
    let message = error.to_string();
    assert!(
        message.contains("another chonkstore (process "),
        "{message}"
    );
    drop(lock);
    fetch_paths(&fixture, &["photos"])?;
    Ok(())
}
