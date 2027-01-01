//! Copies between local stores, with no network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use anyhow::{Context, Result};
use chonkstore_storage::{BucketAddress, Scheme};

use super::between::staging_dir;
use super::{
    BATCH, BATCH_BYTES, CopyRoute, Directory, batches, copy_between, copy_into_directory,
    copy_store,
};
use crate::ErrorKind;
use crate::cache::ListingCache;
use crate::commands::fetch;
use crate::model::{Key, Kind, Names, Prefix, Sha256Hash};
use crate::store::{LocalStore, Opener, Openers, ProviderSettings, Store, Stored};
use crate::survey::Workspace;
use crate::tests::fixture::{Fixture, Flaky, chain};

const V1: [(&str, &[u8]); 3] = [
    ("work/meta.json", b"{}"),
    ("work/pages/p1.jpg", b"page one"),
    ("README", b"hello"),
];

/// Copies `from` into `to` through the staging directory `staging`, and gives what the
/// `chonkstore` command would print: each line of progress, then the report.
fn copy(from: &dyn Store, to: &dyn Store, staging: &Path) -> Result<String> {
    let mut out = String::new();
    let report = copy_store(from, to, staging, &mut |progress| {
        out.push_str(&progress.to_string());
        out.push('\n');
    });
    let report = report.map_err(|error| anyhow::anyhow!(chain(&error)))?;
    out.push_str(&report.to_string());
    Ok(out)
}

/// Everything in `store`, objects and then listings.
fn all_keys(store: &dyn Store) -> Result<Vec<Stored>> {
    let mut all = Vec::new();
    for kind in [Kind::Object, Kind::Listing] {
        all.extend(store.list(Prefix { kind, shard: None })?);
    }
    Ok(all)
}

/// A store is lost and rebuilt from a backup directory, through a staging directory as a bucket
/// is, and a fresh worktree fetches every file from it. The copy does not leave a file in the
/// staging directory, and a second copy does not add anything.
#[test]
fn a_store_restored_from_a_backup_serves_a_fetch() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let backup_dir = fixture.beside("backup");
    copy_into_directory(&fixture.store, &backup_dir, &mut |_| {})?.result()?;
    fs::remove_dir_all(&fixture.store_dir)?;

    let backup = LocalStore::new(&backup_dir);
    let rebuilt = LocalStore::new(fixture.beside("rebuilt"));
    let staging = fixture.beside("staging");
    let out = copy(&backup, &rebuilt, &staging)?;
    let size = size_of(&backup)?;
    let expected = format!(
        "copying 3 objects and 2 listings, {size}, from {} to {} (0 objects and 0 listings \
         already there)\nadded 3 objects and 2 listings, {size}\n",
        backup.identity(),
        rebuilt.identity()
    );
    assert_eq!(out, expected);
    assert_eq!(all_keys(&rebuilt)?, all_keys(&backup)?);
    assert_eq!(fs::read_dir(&staging)?.count(), 0);

    let again = copy(&backup, &rebuilt, &staging)?;
    assert!(
        again.ends_with("already there)\nadded 0 objects and 0 listings, 0 B\n"),
        "{again}"
    );

    let cache = ListingCache::new(&fixture.beside("caches-2"), &rebuilt);
    let workspace = Workspace {
        store: &rebuilt,
        cache: &cache,
        ..fixture.workspace()
    };
    fetch(&workspace, &["photos"], None, &mut |_| {})?.result()?;
    for (path, bytes) in V1 {
        let file = fixture.tree().root().join("photos").join(path);
        assert_eq!(fs::read(file)?, bytes);
    }
    Ok(())
}

/// The size of everything in `store`, as a report shows it.
fn size_of(store: &dyn Store) -> Result<String> {
    let bytes: u64 = all_keys(store)?.iter().map(|stored| stored.size).sum();
    Ok(crate::commands::human_bytes(bytes))
}

/// A copy whose downloads fail keeps what it copied, but no listing, since the objects of a
/// listing might be among the failures. Run again, it copies the rest.
#[test]
fn a_copy_with_failed_transfers_runs_again() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let to = LocalStore::new(fixture.beside("to"));
    let staging = fixture.beside("staging");
    let flaky = Flaky {
        store: fixture.store.clone(),
    };

    let report = copy_store(&flaky, &to, &staging, &mut |_| {})?;
    assert!(report.result().is_err());
    let text = report.to_string();
    assert!(text.contains("the network went away"), "{text}");
    assert!(
        text.contains("failed: 2 listings not copied, because an object failed"),
        "{text}"
    );
    let got = all_keys(&to)?;
    assert!(!got.is_empty() && got.len() < 3, "{got:?}");
    assert!(got.iter().all(|stored| stored.key.kind == Kind::Object));
    assert_eq!(fs::read_dir(&staging)?.count(), 0);

    copy_store(&fixture.store, &to, &staging, &mut |_| {})?.result()?;
    assert_eq!(all_keys(&to)?, all_keys(&fixture.store)?);
    Ok(())
}

/// Bytes that are not what their name says do not reach the destination: an object of the source
/// that was changed without changing its size fails its check, and is not copied.
#[test]
fn damaged_bytes_are_not_copied() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let key = Key {
        kind: Kind::Object,
        hash: Sha256Hash::of_bytes(b"hello"),
    };
    let damaged = fixture.store_dir.join(key.to_string());
    fs::remove_file(&damaged)?;
    fs::write(&damaged, b"jello")?;
    let to = LocalStore::new(fixture.beside("to"));

    let report = copy_store(&fixture.store, &to, &fixture.beside("staging"), &mut |_| {})?;
    let text = report.to_string();
    assert!(
        text.contains(&format!("failed: {key}: its bytes have the sha256 ")),
        "{text}"
    );
    assert!(to.exists(&[key])?.is_empty());
    assert_eq!(report.copied.objects, 2);
    assert_eq!(report.copied.listings, 0);

    // What the destination has at another size than the source is named, and left as it is.
    let other = Key {
        kind: Kind::Object,
        hash: Sha256Hash::of_bytes(b"{}"),
    };
    let short = fixture.beside("to").join(other.to_string());
    fs::remove_file(&short)?;
    fs::write(&short, b"{")?;
    let report = copy_store(&fixture.store, &to, &fixture.beside("staging"), &mut |_| {})?;
    let text = report.to_string();
    let expected = format!(
        "failed: {other} in {} is 1 bytes, and 2 bytes in",
        to.identity()
    );
    assert!(text.contains(&expected), "{text}");
    assert_eq!(fs::read(&short)?, b"{");
    Ok(())
}

/// A store is not copied into itself, whichever way the copy goes in.
#[test]
fn not_into_the_store_itself() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let same = LocalStore::new(&fixture.store_dir);
    let staged = copy_store(
        &fixture.store,
        &same,
        &fixture.beside("staging"),
        &mut |_| {},
    );
    let direct = copy_into_directory(&fixture.store, &fixture.store_dir, &mut |_| {});
    for error in [staged.err(), direct.err()] {
        let message = error.context("it copied")?.to_string();
        assert!(message.contains("is the store itself"), "{message}");
    }
    Ok(())
}

/// Only one copy at a time goes straight into a directory, and the lock is let go of when it
/// ends.
#[test]
fn one_copy_into_a_directory_at_a_time() -> Result<()> {
    let fixture = Fixture::new()?;
    let dir = fixture.beside("backup");
    let held = Directory::open(&dir, &fixture.store)?;
    let error = Directory::open(&dir, &fixture.store)
        .err()
        .context("it opened")?;
    let message = error.to_string();
    assert!(message.contains("another backup or copy into"), "{message}");
    drop(held);
    Directory::open(&dir, &fixture.store)?;
    Ok(())
}

/// A batch is bounded by how many things it has and by their size, and always has one thing.
#[test]
fn batches_are_bounded_by_count_and_by_bytes() {
    let stored = |size| Stored {
        key: Key {
            kind: Kind::Object,
            hash: Sha256Hash::of_bytes(b"x"),
        },
        size,
    };
    let sizes =
        |wanted: &[Stored]| -> Vec<usize> { batches(wanted).iter().map(|b| b.len()).collect() };
    assert_eq!(sizes(&[]), Vec::<usize>::new());
    assert_eq!(sizes(&vec![stored(1); BATCH + 1]), [BATCH, 1]);
    let half = BATCH_BYTES / 2;
    let large = [
        stored(half),
        stored(half),
        stored(1),
        stored(BATCH_BYTES * 3),
        stored(1),
    ];
    assert_eq!(sizes(&large), [2, 1, 1, 1]);
}

/// The opener of a made-up storage service whose addresses start with `fake://`, which keeps the
/// bucket at `<location>` in the directory `<dir>/<location>`. With it a copy into a bucket runs
/// without a network.
struct Fake {
    dir: PathBuf,
}

impl Opener for Fake {
    fn scheme(&self) -> Scheme {
        Scheme::from_static("fake").expect("`fake` is a scheme")
    }

    fn open(
        &self,
        address: BucketAddress,
        _settings: &mut ProviderSettings,
    ) -> crate::Result<Box<dyn Store>> {
        let dir = self.dir.join(address.location.as_str());
        Ok(Box::new(LocalStore::new(dir)))
    }
}

/// A copy between two stores that are named as a person names them opens a bucket with the
/// openers of the program, stages a copy into a bucket in a directory that is gone afterwards,
/// and copies into a directory without staging.
#[test]
fn a_copy_between_two_named_stores_opens_and_stages_as_needed() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.publish("photos", &["*"], &V1)?;
    let openers = Openers::empty().with(Fake {
        dir: fixture.beside("buckets"),
    });
    let names = Names::default();
    let staging = fixture.beside("scratch");
    fs::create_dir(&staging)?;
    let between = |from: &Path, to: &Path| {
        let route = CopyRoute {
            from,
            to,
            staging: Some(&staging),
        };
        copy_between(&openers, &names, &route, &mut |_| {})
    };

    let bucket = Path::new("fake://example-bucket");
    let report = between(&fixture.store_dir, bucket)?;
    report.result()?;
    assert_eq!((report.copied.objects, report.copied.listings), (3, 2));
    let in_bucket = LocalStore::new(fixture.beside("buckets/example-bucket"));
    assert_eq!(all_keys(&in_bucket)?, all_keys(&fixture.store)?);
    // The directory that was given to stage in is left, and what was made in it is not.
    assert_eq!(fs::read_dir(&staging)?.count(), 0);

    let copy_dir = fixture.beside("copy");
    between(bucket, &copy_dir)?.result()?;
    assert_eq!(
        all_keys(&LocalStore::new(&copy_dir))?,
        all_keys(&fixture.store)?
    );
    Ok(())
}

/// What cannot be a copy is refused before anything is written: a source directory that is not
/// there, a mistyped address, and a bucket that no opener of the program opens.
#[test]
fn a_copy_between_stores_that_cannot_be_opened_is_refused() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::create_dir_all(&fixture.store_dir)?;
    let (openers, names) = (Openers::empty(), Names::default());
    let missing = fixture.beside("missing");
    let to = fixture.beside("to");
    let refusal = |from: &Path, to: &Path| -> Result<String> {
        let route = CopyRoute {
            from,
            to,
            staging: None,
        };
        let error = copy_between(&openers, &names, &route, &mut |_| {}).err();
        let error = error.context("it copied")?;
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        Ok(error.to_string())
    };

    let expected = format!(
        "invalid input: {} is not a directory. The store to copy from is a directory laid out as \
         the store is, such as a backup, or the address of a bucket, such as gs://<bucket>",
        missing.display()
    );
    assert_eq!(refusal(&missing, &to)?, expected);
    assert!(!to.exists());

    let mistyped = refusal(&fixture.store_dir, Path::new("gs://example-bucket/"))?;
    assert!(
        mistyped.contains("is not the address of a store"),
        "{mistyped}"
    );
    let unknown = refusal(&fixture.store_dir, Path::new("gs://example-bucket"))?;
    assert!(unknown.contains("It knows no kind of bucket"), "{unknown}");
    Ok(())
}

/// The staging directory is named for the command of the program, which may be several words,
/// and for this process.
#[test]
fn the_staging_directory_is_named_for_the_program() -> Result<()> {
    let id = process::id();
    let parent = Path::new("/mnt/scratch");
    assert_eq!(
        staging_dir(Some(parent), &Names::default()),
        parent.join(format!("chonkstore-copy.{id}"))
    );
    let ours = Names::new("./our tool chonk", "OURTOOL_STORE")?;
    assert_eq!(
        staging_dir(Some(parent), &ours),
        parent.join(format!(".-our-tool-chonk-copy.{id}"))
    );
    assert!(staging_dir(None, &ours).starts_with(std::env::temp_dir()));
    Ok(())
}
