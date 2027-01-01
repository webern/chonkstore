//! The bucket store over a bucket that is a directory, a [`Local`]: what the store does with a
//! bucket, and a repository whose settings name a `local://` address, with no network.

use std::collections::BTreeSet;
use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;

use anyhow::{Context, Result};
use chonkstore_storage::{BucketAddress, Local};

use super::fixture::Fixture;
use crate::cache::ListingCache;
use crate::commands::{fetch, publish, status};
use crate::model::{Key, Kind, Prefix, Sha256Hash, shared_temp_path};
use crate::store::{
    BucketStore, Download, Openers, Settings, Store, Stored, TransferError, Upload, UploadChecker,
    Uploaded,
};
use crate::survey::Workspace;

/// The store in the bucket at `address`, which is kept below `dir` and lists one name a page.
fn store(dir: &Path, address: &str) -> Result<BucketStore<Local>> {
    let address = BucketAddress::parse(address).context("not an address")??;
    let bucket = Local::new(address, dir.join("buckets"))?.with_page_size(NonZeroUsize::MIN);
    Ok(BucketStore::new(bucket))
}

/// The key of the data object whose bytes are `bytes`.
fn object(bytes: &[u8]) -> Key {
    Key {
        kind: Kind::Object,
        hash: Sha256Hash::of_bytes(bytes),
    }
}

/// Uploads `bytes` to `store` from a file in `dir`, with the check `store` asks for.
fn upload(store: &dyn Store, dir: &Path, bytes: &[u8]) -> Result<Uploaded> {
    let key = object(bytes);
    let source = dir.join("source");
    fs::write(&source, bytes)?;
    let request = Upload {
        key,
        source,
        check: UploadChecker::of_bytes(store.upload_check(), bytes, &key.hash),
    };
    Ok(store.upload(&[request])?.pop().context("no outcome")??)
}

/// Everything the bucket store does, under a root: it adds an object once, finds it, downloads
/// it, and lists a kind that takes many pages, some of them the second page of a shard.
#[test]
fn a_bucket_store_adds_finds_downloads_and_lists_under_its_root() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = store(dir.path(), "local://example/tmp/run-1")?;
    assert_eq!(store.identity(), "local://example/tmp/run-1");
    // More objects than there are shards, so one shard has two, and a page holds one.
    let contents: Vec<String> = (0..300).map(|count| format!("object {count}")).collect();
    for bytes in &contents {
        assert_eq!(
            upload(&store, dir.path(), bytes.as_bytes())?,
            Uploaded::Created
        );
    }
    assert_eq!(
        upload(&store, dir.path(), b"object 0")?,
        Uploaded::AlreadyPresent
    );

    let keys: BTreeSet<Key> = contents
        .iter()
        .map(|bytes| object(bytes.as_bytes()))
        .collect();
    let prefix = Prefix {
        kind: Kind::Object,
        shard: None,
    };
    let listed: Vec<Stored> = store.list(prefix)?;
    assert_eq!(
        listed
            .iter()
            .map(|stored| stored.key)
            .collect::<BTreeSet<_>>(),
        keys
    );
    assert!(listed.iter().all(|stored| stored.size >= 8));
    assert!(listed.is_sorted());

    // A few keys are asked about one at a time, and many are looked up in a listing.
    let (here, absent) = (object(b"object 7"), object(b"never uploaded"));
    assert_eq!(store.exists(&[here, absent])?, BTreeSet::from([here]));
    let mut asked: Vec<Key> = keys.iter().copied().collect();
    asked.push(absent);
    assert_eq!(store.exists(&asked)?, keys);

    let destination = dir.path().join("downloaded");
    let download = |key: Key| Download {
        key,
        size: None,
        temp: shared_temp_path(&destination),
        destination: destination.clone(),
        flush: false,
    };
    let outcomes = store.download(&[download(here), download(absent)])?;
    assert!(matches!(
        outcomes.as_slice(),
        [Ok(_), Err(TransferError::NotFound)]
    ));
    assert_eq!(fs::read(&destination)?, b"object 7");

    // The objects are files below the root, and the top of the bucket is another store.
    let file = dir.path().join(format!("buckets/example/tmp/run-1/{here}"));
    assert_eq!(fs::read(file)?, b"object 7");
    let top = self::store(dir.path(), "local://example")?;
    assert_eq!(top.list(prefix)?, []);
    Ok(())
}

/// A file that changed after it was hashed does not have the checksum its upload carries, and
/// the bucket refuses it as a storage service does.
#[test]
fn a_file_that_changed_after_it_was_hashed_is_not_stored() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = store(dir.path(), "local://example")?;
    let key = object(b"what was hashed");
    let source = dir.path().join("source");
    fs::write(&source, "what the file holds now")?;
    let request = Upload {
        key,
        source,
        check: UploadChecker::of_bytes(store.upload_check(), b"what was hashed", &key.hash),
    };
    let outcome = store.upload(&[request])?.pop().context("no outcome")?;
    assert!(matches!(outcome, Err(TransferError::Other(_))));
    assert_eq!(store.exists(&[key])?, BTreeSet::new());
    Ok(())
}

/// A program that opens its store from the settings of its repository publishes to a directory
/// and fetches from it, when the settings name a `local://` address and the directory.
#[test]
fn settings_that_name_a_local_bucket_open_a_store_to_publish_to_and_fetch_from() -> Result<()> {
    let fixture = Fixture::new()?;
    let buckets = fixture.beside("buckets");
    let text = format!(
        "store = \"local://example/chonks\"\n[local]\ndir = '{}'\n",
        buckets.display()
    );
    fs::write(fixture.repo.join(Settings::path(&fixture.locations)), text)?;
    let open = |env: Option<&str>| {
        Openers::default().open_chosen(env.map(Into::into), &fixture.repo, &fixture.locations)
    };
    let store = open(None)?;
    assert_eq!(store.identity(), "local://example/chonks");
    let workspace = Workspace {
        store: store.as_ref(),
        cache: &ListingCache::new(&fixture.beside("local-caches"), store.as_ref()),
        ..fixture.workspace()
    };

    fixture.describe("photos", &["*"])?;
    fixture.write("photos/album-a/p1.jpg", "page one")?;
    publish(&workspace, None, false, &mut |_| {})?;
    assert_eq!(
        status(&workspace, None, false)?.to_string(),
        "photos: no changes\n"
    );
    assert!(buckets.join("example/chonks/objects/sha256").is_dir());

    fs::remove_file(fixture.tree().root().join("photos/album-a/p1.jpg"))?;
    fetch(&workspace, &["photos"], None, &mut |_| {})?.result()?;
    assert_eq!(fixture.read("photos/album-a/p1.jpg")?, "page one");

    // A trial under another root, which the environment variable names, is in the same directory.
    let trial = open(Some("local://example/tmp/run-1"))?;
    assert_eq!(trial.identity(), "local://example/tmp/run-1");
    let objects = Prefix {
        kind: Kind::Object,
        shard: None,
    };
    assert_eq!(trial.list(objects)?, []);
    assert_eq!(store.list(objects)?.len(), 1);
    Ok(())
}

/// The directory is a setting the opener needs, and the name after `local://` has to be one a
/// directory can have.
#[test]
fn a_local_bucket_without_a_directory_or_with_a_bad_name_is_not_opened() -> Result<()> {
    let refusal = |text: &str| -> Result<String> {
        let error = Openers::default()
            .open_settings(Settings::parse(text)?)
            .err();
        Ok(super::fixture::chain(&error.context("a store was opened")?))
    };
    assert_eq!(
        refusal("store = \"local://example\"\n")?,
        "invalid input: a `local://` store is kept in a directory, which `dir` in the `[local]` \
         table of the settings file names, and no `dir` is set"
    );
    let bad = refusal("store = \"local://..\"\n[local]\ndir = \"/tmp/buckets\"\n")?;
    assert!(bad.contains("\"..\" cannot name a bucket"), "{bad}");
    Ok(())
}
