//! The bucket in a directory, in a temp directory.

use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;

use anyhow::{Context, Result};

use super::Local;
use crate::address::BucketAddress;
use crate::bucket::{Download, PageRequest, Upload};
use crate::check::Digest;
use crate::crc32c::Crc32c;
use crate::error::{self, ErrorKind};
use crate::name::ObjectName;
use crate::objects::Objects;
use crate::provider::Uploaded;

/// The bucket at the address `address`, kept below `dir`.
fn bucket(dir: &Path, address: &str) -> Result<Local> {
    let address = BucketAddress::parse(address).context("not an address")??;
    Ok(Local::new(address, dir.join("buckets"))?)
}

/// Uploads `bytes` to `bucket` as the object `name`, from a file in `dir`, carrying `check`.
fn upload_checked(
    bucket: &Local,
    dir: &Path,
    name: &str,
    bytes: &[u8],
    check: Option<Digest>,
) -> Result<error::Result<Uploaded>> {
    let source = dir.join("source");
    fs::write(&source, bytes)?;
    let request = Upload {
        name: ObjectName::new(name)?,
        source,
        check,
    };
    bucket.upload(&[request])?.pop().context("no outcome")
}

/// Uploads `bytes` to `bucket` as the object `name`, carrying the CRC-32C of `bytes`.
fn upload(bucket: &Local, dir: &Path, name: &str, bytes: &[u8]) -> Result<Uploaded> {
    let check = Some(Crc32c::of_bytes(bytes).into());
    Ok(upload_checked(bucket, dir, name, bytes, check)??)
}

/// The names and sizes of every page of the listing of `prefix` in `bucket`, a page at a time.
fn pages(bucket: &Local, prefix: &str) -> Result<Vec<Vec<(String, u64)>>> {
    let mut pages = Vec::new();
    let mut after = None;
    loop {
        let request = PageRequest {
            prefix: prefix.to_owned(),
            after,
        };
        let page = bucket.list_pages(&[request])?.pop().context("no page")??;
        pages.push(
            page.objects
                .into_iter()
                .map(|listed| (listed.name, listed.size))
                .collect(),
        );
        after = page.next;
        if after.is_none() {
            return Ok(pages);
        }
    }
}

#[test]
fn an_object_is_added_once_and_never_replaced() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let bucket = bucket(dir.path(), "local://example/tmp/run-1")?;
    let name = "scans/page-1.png";
    assert_eq!(
        upload(&bucket, dir.path(), name, b"first")?,
        Uploaded::Created
    );
    assert_eq!(
        upload(&bucket, dir.path(), name, b"second")?,
        Uploaded::AlreadyPresent
    );
    let file = dir
        .path()
        .join("buckets/example/tmp/run-1/scans/page-1.png");
    assert_eq!(fs::read(file)?, b"first");
    // The temp file of each upload is gone, and the bucket is all the directory holds.
    let left: Vec<_> = fs::read_dir(dir.path().join("buckets"))?
        .map(|entry| Ok(entry?.file_name()))
        .collect::<Result<_>>()?;
    assert_eq!(left, ["example"]);
    Ok(())
}

#[test]
fn what_is_there_is_found_and_downloaded() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let bucket = bucket(dir.path(), "local://example/tmp")?;
    upload(&bucket, dir.path(), "a/b", b"hello")?;
    // `a` starts the name of an object and is not one, and `a/b/c` is below one.
    let names = ["a/b", "a", "a/b/c", "missing"].map(ObjectName::new);
    let names = names.into_iter().collect::<Result<Vec<_>, _>>()?;
    let there: Vec<bool> = bucket
        .exists(&names)?
        .into_iter()
        .collect::<Result<_, _>>()?;
    assert_eq!(there, [true, false, false, false]);

    let into = dir.path().join("download");
    let download = |name: &str| -> Result<error::Result<()>> {
        let request = Download {
            name: ObjectName::new(name)?,
            into: into.clone(),
        };
        bucket.download(&[request])?.pop().context("no outcome")
    };
    fs::write(&into, "what was there before")?;
    download("a/b")??;
    assert_eq!(fs::read(&into)?, b"hello");
    let missing = download("missing")?.err().context("it was downloaded")?;
    assert_eq!(missing.kind(), ErrorKind::NotFound);
    assert!(!into.exists(), "the file of a failed download was left");
    Ok(())
}

/// An upload has to carry the CRC-32C of the bytes its file has when it is copied.
#[test]
fn bytes_that_do_not_have_the_checksum_are_not_stored() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let bucket = bucket(dir.path(), "local://example")?;
    assert_eq!(bucket.upload_check().algorithm(), Some("crc32c"));
    let of_other_bytes = Some(Crc32c::of_bytes(b"what the caller hashed").into());
    for check in [None, Some(Digest::sha256([0; 32])), of_other_bytes] {
        let refused = upload_checked(&bucket, dir.path(), "x", b"what the file holds now", check)?
            .err()
            .context("it was stored")?;
        assert_eq!(refused.kind(), ErrorKind::Failed);
    }
    assert!(!dir.path().join("buckets/example/x").exists());
    Ok(())
}

#[test]
fn a_listing_comes_in_pages_in_the_order_of_the_names() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let two = NonZeroUsize::new(2).context("two is not zero")?;
    let under = bucket(dir.path(), "local://example/tmp/run-1")?.with_page_size(two);
    assert_eq!(pages(&under, "")?, [[]]);
    for (name, bytes) in [
        ("b", "22"),
        ("a/2", "4444"),
        ("c", ""),
        ("a/1", "1"),
        ("a-", "-"),
    ] {
        upload(&under, dir.path(), name, bytes.as_bytes())?;
    }
    let listed = |name: &str, size| (name.to_owned(), size);
    assert_eq!(
        pages(&under, "")?,
        [
            vec![listed("a-", 1), listed("a/1", 1)],
            vec![listed("a/2", 4), listed("b", 2)],
            vec![listed("c", 0)],
        ]
    );
    assert_eq!(pages(&under, "a/")?, [[listed("a/1", 1), listed("a/2", 4)]]);
    assert_eq!(pages(&under, "a")?.concat().len(), 3);
    assert_eq!(pages(&under, "d")?, [[]]);

    // Nothing outside the root is listed, and the top of the bucket has every name in full.
    let top = bucket(dir.path(), "local://example")?;
    upload(&top, dir.path(), "tmp/other", b"x")?;
    upload(&top, dir.path(), "a/0", b"x")?;
    assert_eq!(pages(&under, "")?.concat().len(), 5);
    let names: Vec<String> = pages(&top, "")?.concat().into_iter().map(|l| l.0).collect();
    assert_eq!(
        names,
        [
            "a/0",
            "tmp/other",
            "tmp/run-1/a-",
            "tmp/run-1/a/1",
            "tmp/run-1/a/2",
            "tmp/run-1/b",
            "tmp/run-1/c"
        ]
    );
    // Another name after `local://` is another bucket.
    assert_eq!(pages(&bucket(dir.path(), "local://other")?, "")?, [[]]);
    Ok(())
}

#[test]
fn an_address_must_be_local_and_name_a_directory() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for good in ["local://example", "local://Run_1.b-2/tmp"] {
        assert_eq!(bucket(dir.path(), good)?.address().to_string(), good);
    }
    for bad in [
        "gs://example",
        "local://..",
        "local://.hidden",
        "local://nas:22",
    ] {
        assert!(bucket(dir.path(), bad).is_err(), "{bad} was accepted");
    }
    Ok(())
}
