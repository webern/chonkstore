//! Uploads to a store that verifies a checksum this crate does not have, or the sha256, or does
//! not verify one: what is published or copied carries what the store asks for, computed in the
//! read that hashes the file.

use anyhow::{Context, Result};
use chonkstore_storage::{Digest, UploadCheck};

use super::fixture::{BYTE_SUM, Fixture, Verifying};
use crate::commands::{copy_store, publish};
use crate::model::{Key, Kind, Sha256Hash, hash_files_with};
use crate::store::{LocalStore, Store, Upload, UploadChecker, Uploaded};
use crate::survey::Workspace;

/// A fixture with two files of the chonk `photos` on disk, not published, and a store in the
/// directory of the store of the fixture that verifies `asked`.
fn unpublished(asked: UploadCheck) -> Result<(Fixture, Verifying)> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["*"])?;
    fixture.write("photos/album-a/p1.jpg", "page one")?;
    fixture.write("photos/README", "hello")?;
    let store = Verifying::new(LocalStore::new(&fixture.store_dir), asked);
    Ok((fixture, store))
}

/// Publishes the chonk tree of `fixture` to `store`, and gives what each upload carried. The
/// store refuses an upload whose check is not that of its bytes, so the publish fails on one.
fn published_checks(fixture: &Fixture, store: &Verifying) -> Result<Vec<Option<Digest>>> {
    let workspace = Workspace {
        store,
        ..fixture.workspace()
    };
    publish(&workspace, None, false, &mut |_| {})?;
    assert_eq!(fixture.objects()?, 2);
    Ok(store.carried.borrow().clone())
}

/// Two objects and two listings are uploaded, and each carries the checksum the store made up.
#[test]
fn a_publish_carries_a_checksum_that_only_the_store_knows() -> Result<()> {
    let (fixture, store) = unpublished(UploadCheck::Computed(BYTE_SUM))?;
    let carried = published_checks(&fixture, &store)?;
    let algorithms: Vec<_> = carried
        .iter()
        .map(|check| check.as_ref().map(Digest::algorithm))
        .collect();
    assert_eq!(algorithms, [Some("byte-sum"); 4]);
    Ok(())
}

/// A store that verifies the sha256 is sent the hash that names each object and listing.
#[test]
fn a_publish_to_a_store_that_verifies_sha256_carries_the_key() -> Result<()> {
    let (fixture, store) = unpublished(UploadCheck::Sha256)?;
    let carried = published_checks(&fixture, &store)?;
    let hello = Digest::sha256(*Sha256Hash::of_bytes(b"hello").as_bytes());
    assert!(carried.contains(&Some(hello)), "{carried:?}");
    let algorithms: Vec<_> = carried
        .iter()
        .map(|check| check.as_ref().map(Digest::algorithm))
        .collect();
    assert_eq!(algorithms, [Some("sha256"); 4]);
    Ok(())
}

/// A store that does not verify a checksum is not sent one.
#[test]
fn a_publish_to_a_store_that_does_not_verify_carries_no_check() -> Result<()> {
    let (fixture, store) = unpublished(UploadCheck::Unverified)?;
    assert_eq!(
        published_checks(&fixture, &store)?,
        [None, None, None, None]
    );
    Ok(())
}

/// A copy computes the checksum its destination verifies, which need not be that of the source.
#[test]
fn a_copy_carries_the_check_of_its_destination() -> Result<()> {
    let (fixture, source) = unpublished(UploadCheck::Sha256)?;
    published_checks(&fixture, &source)?;
    let destination = Verifying::new(
        LocalStore::new(fixture.beside("copy")),
        UploadCheck::Computed(BYTE_SUM),
    );
    let report = copy_store(
        &source,
        &destination,
        &fixture.beside("staging"),
        &mut |_| {},
    )?;
    report.result()?;
    let carried = destination.carried.borrow();
    assert_eq!(carried.len(), 4);
    assert!(
        carried
            .iter()
            .all(|check| check.as_ref().map(Digest::algorithm) == Some("byte-sum")),
        "{carried:?}"
    );
    Ok(())
}

/// The check is of the bytes that were hashed, so a file that changed after it was hashed is
/// refused by a store that verifies, and is not stored under the name of the bytes it had.
#[test]
fn a_file_that_changed_after_it_was_hashed_is_refused() -> Result<()> {
    let (fixture, store) = unpublished(UploadCheck::Computed(BYTE_SUM))?;
    let source = fixture.tree().root().join("photos/README");
    let asked = store.upload_check();
    let hashed = hash_files_with(std::slice::from_ref(&source), || UploadChecker::new(asked));
    let entry = hashed.into_iter().next().context("no outcome")??;
    let upload = Upload {
        key: Key {
            kind: Kind::Object,
            hash: entry.hash,
        },
        source,
        check: entry.checksum,
    };
    fixture.write("photos/README", "olleh")?;
    let refused = store.upload(std::slice::from_ref(&upload))?;
    assert!(matches!(refused.as_slice(), [Err(_)]), "{refused:?}");
    assert!(store.exists(&[upload.key])?.is_empty());

    fixture.write("photos/README", "hello")?;
    let stored = store.upload(&[upload])?;
    assert!(
        matches!(stored.as_slice(), [Ok(Uploaded::Created)]),
        "{stored:?}"
    );
    Ok(())
}
