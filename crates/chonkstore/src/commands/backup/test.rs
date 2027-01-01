//! Backups of a local store into a directory, with no network.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::log::{FILE, HEADER, HEADER_START, VERSION, machine};
use super::{Backup, backup, copy_store};
use crate::cache::ListingCache;
use crate::commands::{check, count, fetch};
use crate::model::{Day, Key, Kind, Prefix, Sha256Hash};
use crate::repo::git;
use crate::store::{Checked, Download, LocalStore, Store, Stored, TransferError, Upload, Uploaded};
use crate::survey::Workspace;
use crate::tests::fixture::{Fixture, chain, commit_all, run_git};

const V1: [(&str, &[u8]); 3] = [
    ("work/meta.json", b"{}"),
    ("work/pages/p1.jpg", b"page one"),
    ("README", b"hello"),
];

/// The log of backups of the fixture, relative to the top of its repository.
const LOG: &str = "chonkstore/backups.log";

/// Makes the repository of the fixture a git repository with one commit, whose user is named, and
/// gives the commit.
fn committed(fixture: &Fixture) -> Result<String> {
    run_git(&fixture.repo, &["init", "-q"])?;
    run_git(
        &fixture.repo,
        &["config", "user.name", "Ada \"A\" Lovelace"],
    )?;
    commit_all(&fixture.repo, "lock")?;
    head(fixture)
}

fn head(fixture: &Fixture) -> Result<String> {
    let head = git(&fixture.repo, &["rev-parse", "HEAD"]).map_err(|traced| traced.error)?;
    Ok(String::from_utf8(head)?.trim().to_owned())
}

/// Backs up `store` into `directory`, and gives what the `chonkstore` command would print: each
/// line of progress, then the report. A backup that is not complete is an error, which has what
/// was printed after it.
fn backup_with(fixture: &Fixture, store: &dyn Store, directory: &Path) -> Result<String> {
    let workspace = Workspace {
        store,
        ..fixture.workspace()
    };
    let mut out = String::new();
    let report = backup(&workspace, directory, &mut |progress| {
        out.push_str(&progress.to_string());
        out.push('\n');
    });
    let report = report.map_err(|error| anyhow::anyhow!(chain(&error)))?;
    out.push_str(&report.to_string());
    match report.result() {
        Ok(()) => Ok(out),
        Err(error) => bail!("{error}\n{out}"),
    }
}

fn backup_into(fixture: &Fixture, directory: &Path) -> Result<String> {
    backup_with(fixture, &fixture.store, directory)
}

/// Copies `store` into `directory`, as a backup does.
fn copy(store: &dyn Store, directory: &Path) -> Result<()> {
    let report = copy_store(store, directory, &mut |_| {});
    let report = report.map_err(|error| anyhow::anyhow!(chain(&error)))?;
    Ok(report.result()?)
}

fn keys(store: &LocalStore, kind: Kind) -> Result<Vec<Stored>> {
    Ok(store.list(Prefix { kind, shard: None })?)
}

fn all_keys(store: &LocalStore) -> Result<Vec<Stored>> {
    let mut all = keys(store, Kind::Object)?;
    all.extend(keys(store, Kind::Listing)?);
    Ok(all)
}

/// The size of everything in `store`.
fn size(store: &LocalStore) -> Result<u64> {
    Ok(all_keys(store)?.iter().map(|stored| stored.size).sum())
}

/// The lines of the log after its header.
fn log_lines(fixture: &Fixture) -> Result<Vec<String>> {
    let text = fs::read_to_string(fixture.repo.join(LOG))?;
    let body = text.strip_prefix(HEADER).context("no header")?;
    Ok(body.lines().map(str::to_owned).collect())
}

/// `backups/<YYYYMMDD>-<8 hex>` in `directory`, for today and `commit`.
fn snapshot_dir(directory: &Path, commit: &str) -> Result<PathBuf> {
    let day = Day::today()?.to_string().replace('-', "");
    let commit = commit.get(..8).context("short commit")?;
    Ok(directory.join("backups").join(format!("{day}-{commit}")))
}

/// The first backup copies everything, takes a snapshot of the lock files and logs a line. The
/// second copies only what was published since.
#[test]
fn a_first_and_a_second_backup() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    fixture.describe("photos", &["*"])?;
    let commit = committed(&fixture)?;
    let directory = fixture.beside("backup");
    let target = LocalStore::new(&directory);

    let out = backup_into(&fixture, &directory)?;
    assert!(
        out.starts_with("backing up 3 objects and 2 listings, "),
        "{out}"
    );
    assert!(
        out.contains("(0 objects and 0 listings already there)\nadded 3 objects and 2 listings"),
        "{out}"
    );
    assert!(
        out.ends_with(&format!("added a line to {LOG}; commit it\n")),
        "{out}"
    );
    assert!(!out.contains("warning"), "{out}");
    assert_eq!(all_keys(&target)?, all_keys(&fixture.store)?);

    let snapshot = snapshot_dir(&directory, &commit)?;
    assert!(
        out.contains(&format!("copied chonkstore/ to {}\n", snapshot.display())),
        "{out}"
    );
    for name in ["photos.lock", "photos.toml"] {
        assert_eq!(
            fs::read(snapshot.join(name))?,
            fs::read(fixture.repo.join("chonkstore").join(name))?
        );
    }

    let day = Day::today()?;
    let identity = target.identity();
    let line = |objects: usize, listings: usize, bytes: u64, commit: &str| {
        format!(
            "{day} {commit} {objects} {listings} {bytes} {} \"Ada \\\"A\\\" Lovelace\" \
             {identity:?}",
            machine()
        )
    };
    let first_bytes = size(&fixture.store)?;
    assert_eq!(log_lines(&fixture)?, [line(3, 2, first_bytes, &commit)]);

    // Publishing a change adds one object and one listing, which are all the second run copies.
    fixture.publish(
        "photos",
        &["*"],
        &[("work/meta.json", b"{\"v\": 2}"), V1[1], V1[2]],
    )?;
    commit_all(&fixture.repo, "v2")?;
    let second = head(&fixture)?;
    let out = backup_into(&fixture, &directory)?;
    assert!(
        out.contains("(3 objects and 2 listings already there)\nadded 1 object and 1 listing"),
        "{out}"
    );
    assert_eq!(all_keys(&target)?, all_keys(&fixture.store)?);
    let second_bytes = size(&fixture.store)? - first_bytes;
    assert_eq!(
        log_lines(&fixture)?,
        [
            line(3, 2, first_bytes, &commit),
            line(1, 1, second_bytes, &second)
        ]
    );
    assert_eq!(fs::read_dir(directory.join("backups"))?.count(), 2);

    // A third, with nothing new, does not copy anything and still logs that the copy was found
    // whole.
    let out = backup_into(&fixture, &directory)?;
    assert!(
        out.contains(
            "(4 objects and 3 listings already there)\nadded 0 objects and 0 listings, 0 B"
        ),
        "{out}"
    );
    assert_eq!(log_lines(&fixture)?.last(), Some(&line(0, 0, 0, &second)));

    Ok(())
}

/// A backup is a store, and passes a deep check against the lock files it was taken of.
#[test]
fn a_backup_passes_a_deep_check() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    committed(&fixture)?;
    let directory = fixture.beside("backup");
    backup_into(&fixture, &directory)?;
    let target = LocalStore::new(&directory);
    let cache = ListingCache::new(&fixture.beside("check-caches"), &target);
    let workspace = Workspace {
        store: &target,
        cache: &cache,
        ..fixture.workspace()
    };
    check(&workspace, true)?.result()?;
    Ok(())
}

/// A second backup on the same day at the same commit replaces the snapshot of the first with the
/// files as they are now, and says when they are not committed.
#[test]
fn a_second_snapshot_on_the_same_day() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    fixture.describe("photos", &["*"])?;
    let commit = committed(&fixture)?;
    let directory = fixture.beside("backup");
    backup_into(&fixture, &directory)?;

    let description = fixture.repo.join("chonkstore/photos.toml");
    fs::write(&description, "about = \"Changed.\"\nsource = \"Here.\"\n")?;
    let out = backup_into(&fixture, &directory)?;
    assert!(
        out.contains("warning: chonkstore/ has changes that are not committed"),
        "{out}"
    );
    let snapshots: Vec<_> = fs::read_dir(directory.join("backups"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<_, _>>()?;
    let snapshot = snapshot_dir(&directory, &commit)?;
    assert_eq!(snapshots, std::slice::from_ref(&snapshot));
    assert_eq!(
        fs::read(snapshot.join("photos.toml"))?,
        fs::read(&description)?
    );
    // The log line of the first run is in the snapshot the second run took.
    let logged = fs::read_to_string(snapshot.join(FILE))?;
    assert_eq!(logged.lines().count(), 2, "{logged}");
    Ok(())
}

/// A log without its header, or with that of another version, stops a backup before it copies
/// anything.
#[test]
fn a_bad_log_header() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    committed(&fixture)?;
    fs::write(fixture.repo.join(LOG), "2026-12-13 something\n")?;
    let directory = fixture.beside("backup");
    let error = backup_into(&fixture, &directory)
        .err()
        .context("it backed up")?;
    let message = format!("{error:#}");
    assert!(
        message.contains("does not start with its header line"),
        "{message}"
    );
    assert!(!directory.exists());

    // A log of another version says which.
    assert!(HEADER.starts_with(&format!("{HEADER_START}{VERSION}:")));
    fs::write(
        fixture.repo.join(LOG),
        format!("{HEADER_START}7: date, commit\n"),
    )?;
    let error = backup_into(&fixture, &directory)
        .err()
        .context("it backed up")?;
    let message = format!("{error:#}");
    assert!(
        message.contains("this chonkstore writes version 1; the log is version 7"),
        "{message}"
    );
    Ok(())
}

/// A store that fails every second download it is asked for.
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
        let download = |(place, request): (usize, &Download)| {
            if place % 2 == 1 {
                return Err(TransferError::Other("the network went away".to_owned()));
            }
            let outcomes = self.store.download(std::slice::from_ref(request)).ok();
            outcomes
                .and_then(|mut outcomes| outcomes.pop())
                .unwrap_or(Err(TransferError::Other("no outcome".to_owned())))
        };
        Ok(requests.iter().enumerate().map(download).collect())
    }

    fn upload(&self, requests: &[Upload]) -> crate::Result<Vec<Result<Uploaded, TransferError>>> {
        self.store.upload(requests)
    }

    fn list(&self, prefix: Prefix) -> crate::Result<Vec<Stored>> {
        self.store.list(prefix)
    }
}

/// A backup whose transfers fail keeps what it copied, but no listing, since the objects of a
/// listing might be among the failures, and it does not log anything. Run again, it copies the
/// rest, sweeping away a temp file a stopped process left behind.
#[test]
fn a_backup_with_failed_transfers_runs_again() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    committed(&fixture)?;
    let directory = fixture.beside("backup");
    let target = LocalStore::new(&directory);

    let flaky = Flaky {
        store: fixture.store.clone(),
    };
    let error = backup_with(&fixture, &flaky, &directory)
        .err()
        .context("it finished")?;
    let message = format!("{error:#}");
    assert!(message.contains("run it again"), "{message}");
    assert!(message.contains("the network went away"), "{message}");
    assert!(
        message.contains("failed: 2 listings not copied, because an object failed"),
        "{message}"
    );
    assert!(!fixture.repo.join(LOG).exists());
    assert!(!directory.join("backups").exists());
    let got = keys(&target, Kind::Object)?.len();
    assert!(got > 0 && got < 3, "{got}");
    let listings = keys(&target, Kind::Listing)?;
    assert!(listings.is_empty(), "{listings:?}");

    let stray = target.temp_path(&Key {
        kind: Kind::Object,
        hash: Sha256Hash::of_bytes(b"stray"),
    })?;
    fs::write(&stray, b"str")?;

    let out = backup_into(&fixture, &directory)?;
    assert!(
        out.contains(&format!(
            "({} and 0 listings already there)\nadded {} and 2 listings",
            count(got as u64, "object"),
            count(3 - got as u64, "object")
        )),
        "{out}"
    );
    assert!(!stray.exists());
    assert_eq!(all_keys(&target)?, all_keys(&fixture.store)?);
    assert_eq!(log_lines(&fixture)?.len(), 1);
    Ok(())
}

/// An object the backup has at the wrong size is named, with what to do, and left alone.
#[test]
fn a_damaged_object_in_the_backup() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    committed(&fixture)?;
    let directory = fixture.beside("backup");
    backup_into(&fixture, &directory)?;
    let key = Key {
        kind: Kind::Object,
        hash: Sha256Hash::of_bytes(b"hello"),
    };
    let damaged = directory.join(key.to_string());
    fs::remove_file(&damaged)?;
    fs::write(&damaged, b"cut")?;

    let error = backup_into(&fixture, &directory)
        .err()
        .context("it backed up")?;
    let message = format!("{error:#}");
    assert!(
        message.contains(&format!(
            "failed: {} is 3 bytes here and 5 in the store. It is damaged: remove it, and run the \
             backup again",
            damaged.display()
        )),
        "{message}"
    );
    assert_eq!(fs::read(&damaged)?, b"cut");
    assert_eq!(log_lines(&fixture)?.len(), 1);

    fs::remove_file(&damaged)?;
    backup_into(&fixture, &directory)?;
    assert_eq!(fs::read(&damaged)?, b"hello");
    Ok(())
}

/// A store rebuilt from a backup directory serves a fetch: the store is lost, the backup is copied
/// into a new one, and a fresh worktree fetches every file from it.
#[test]
fn a_restore_serves_a_fetch() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let directory = fixture.beside("backup");
    copy(&fixture.store, &directory)?;
    fs::remove_dir_all(&fixture.store_dir)?;

    let rebuilt_dir = fixture.beside("rebuilt");
    copy(&LocalStore::new(&directory), &rebuilt_dir)?;

    let rebuilt = LocalStore::new(&rebuilt_dir);
    let cache = ListingCache::new(&fixture.beside("caches-2"), &rebuilt);
    let workspace = Workspace {
        store: &rebuilt,
        cache: &cache,
        ..fixture.workspace()
    };
    fetch(&workspace, &["photos"], None, &mut |_| {})?.result()?;
    for (path, bytes) in V1 {
        assert_eq!(
            fs::read(fixture.tree().root().join("photos").join(path))?,
            bytes
        );
    }
    Ok(())
}

/// Only one backup at a time goes into a directory, and the lock is let go of when a backup ends.
#[test]
fn one_backup_at_a_time() -> Result<()> {
    let fixture = Fixture::new()?;
    let dir = fixture.beside("backup");
    let held = Backup::open(&dir, &fixture.store)?;
    let error = Backup::open(&dir, &fixture.store)
        .err()
        .context("it opened")?;
    let message = error.to_string();
    assert!(
        message.contains("another chonkstore is backing up"),
        "{message}"
    );
    drop(held);
    Backup::open(&dir, &fixture.store)?;
    Ok(())
}

/// A backup into the directory of the store is refused.
#[test]
fn not_into_the_store() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let error = copy(&fixture.store, &fixture.store_dir)
        .err()
        .context("it copied")?;
    let message = format!("{error:#}");
    assert!(message.contains("is the store itself"), "{message}");
    Ok(())
}
