//! A store in a made-up storage service that is not reached with one HTTP request for each
//! operation, and so is not written as a provider and a transport. It implements the trait of
//! what a bucket does, [`Objects`], and a [`BucketStore`] over it publishes, copies and fetches
//! as over any other bucket.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chonkstore_storage::{
    self as storage, BucketAddress, Digest, Listed, ObjectName, Objects, Page, PageRequest,
    PageToken, Scheme, UploadCheck, Uploaded,
};

use super::fixture::Fixture;
use crate::cache::ListingCache;
use crate::commands::{copy_store, fetch, publish};
use crate::model::{Kind, Prefix, Sha256Hash};
use crate::store::{BucketStore, Store};
use crate::survey::Workspace;

/// The scheme of the addresses of [`Shelf`].
const SHELF: Scheme = Scheme::from_static("shelf").expect("`shelf` is a scheme");

/// How many names a page of a listing of a [`Shelf`] holds, which is few so that a listing has
/// several pages.
const PAGE: usize = 2;

/// A bucket of a made-up service that is reached at a host and a port, as
/// `shelf://<host>:<port>/<root>`, and keeps each object as a file. It stands for a service such
/// as SFTP, whose operations are not HTTP requests.
///
/// The service verifies the sha256 of an upload. The test keeps its files in `dir`.
struct Shelf {
    address: BucketAddress,
    /// The directory that holds the files of the bucket under its root.
    base: PathBuf,
}

impl Shelf {
    /// The bucket at `address`, whose files are kept under `dir`.
    fn new(address: &str, dir: &Path) -> Result<Self> {
        let address = BucketAddress::parse(address).context("no `://`")??;
        anyhow::ensure!(address.scheme == SHELF, "not a shelf");
        let (_host, port) = address
            .location
            .as_str()
            .split_once(':')
            .context("no port")?;
        port.parse::<u16>()?;
        let base = dir.join(address.full_name(""));
        Ok(Self { address, base })
    }

    /// Adds the file of `request` as its object, if the object is not there and the bytes have
    /// the sha256 the request carries.
    fn put(&self, request: &storage::Upload) -> io::Result<Uploaded> {
        let bytes = fs::read(&request.source)?;
        let sha256 = Digest::sha256(*Sha256Hash::of_bytes(&bytes).as_bytes());
        if request.check.as_ref() != Some(&sha256) {
            return Err(io::Error::other("the sha256 is wrong"));
        }
        let file = self.base.join(request.name.as_str());
        if file.exists() {
            return Ok(Uploaded::AlreadyPresent);
        }
        fs::create_dir_all(file.parent().unwrap_or(&self.base))?;
        fs::write(file, bytes)?;
        Ok(Uploaded::Created)
    }

    /// The page of the names that start with the prefix of `request`, after the name its token
    /// holds.
    fn page(&self, request: &PageRequest) -> io::Result<Page> {
        let mut objects = Vec::new();
        if self.base.is_dir() {
            list_files(&self.base, &self.base, &mut objects)?;
        }
        let after = request.after.as_ref().map(PageToken::as_str);
        objects.retain(|listed| {
            listed.name.starts_with(&request.prefix) && Some(listed.name.as_str()) > after
        });
        objects.sort_by(|a, b| a.name.cmp(&b.name));
        let more = objects.len() > PAGE;
        objects.truncate(PAGE);
        let last = objects.last().map(|listed| listed.name.clone());
        Ok(Page {
            objects,
            next: last.filter(|_| more).map(PageToken::new),
        })
    }
}

/// Adds every file under `dir` to `found`, named by its path from `base`.
fn list_files(base: &Path, dir: &Path, found: &mut Vec<Listed>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            list_files(base, &path, found)?;
            continue;
        }
        let name = path.strip_prefix(base).map_err(io::Error::other)?;
        found.push(Listed {
            name: name.to_string_lossy().into_owned(),
            size: path.metadata()?.len(),
        });
    }
    Ok(())
}

/// What an I/O error of the shelf is as an error of a bucket.
fn shelf_error(error: io::Error) -> storage::Error {
    let kind = match error.kind() {
        io::ErrorKind::NotFound => storage::ErrorKind::NotFound,
        _ => storage::ErrorKind::Failed,
    };
    storage::Error::new(kind, error.to_string()).with_source(error)
}

impl Objects for Shelf {
    fn address(&self) -> &BucketAddress {
        &self.address
    }

    fn upload_check(&self) -> UploadCheck {
        UploadCheck::Sha256
    }

    fn exists(&self, names: &[ObjectName]) -> storage::Result<Vec<storage::Result<bool>>> {
        let there = |name: &ObjectName| Ok(self.base.join(name.as_str()).is_file());
        Ok(names.iter().map(there).collect())
    }

    fn download(
        &self,
        requests: &[storage::Download],
    ) -> storage::Result<Vec<storage::Result<()>>> {
        let copy = |request: &storage::Download| {
            fs::copy(self.base.join(request.name.as_str()), &request.into)
                .map(drop)
                .map_err(shelf_error)
        };
        Ok(requests.iter().map(copy).collect())
    }

    fn upload(
        &self,
        requests: &[storage::Upload],
    ) -> storage::Result<Vec<storage::Result<Uploaded>>> {
        let put = |request| self.put(request).map_err(shelf_error);
        Ok(requests.iter().map(put).collect())
    }

    fn list_pages(&self, requests: &[PageRequest]) -> storage::Result<Vec<storage::Result<Page>>> {
        let page = |request| self.page(request).map_err(shelf_error);
        Ok(requests.iter().map(page).collect())
    }
}

/// Everything a store does goes through the four operations of the trait: a publish asks which
/// objects are there and uploads, a copy lists, and a fetch downloads. The address is one that
/// Google Cloud Storage could not have, and the files land under its root.
#[test]
fn a_bucket_store_works_over_a_bucket_that_is_not_http() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.describe("photos", &["*"])?;
    let files = [
        ("photos/album-a/p1.jpg", "page one"),
        ("photos/album-a/p2.jpg", "page two"),
        ("photos/README", "hello"),
    ];
    for (path, text) in files {
        fixture.write(path, text)?;
    }
    let nas = fixture.beside("nas");
    let store = BucketStore::new(Shelf::new("shelf://nas.local:22/srv/chonks", &nas)?);
    assert_eq!(store.identity(), "shelf://nas.local:22/srv/chonks");
    let cache = ListingCache::new(&fixture.beside("shelf-caches"), &store);
    let workspace = Workspace {
        store: &store,
        cache: &cache,
        ..fixture.workspace()
    };
    publish(&workspace, None, false, &mut |_| {})?;
    let all = Prefix {
        kind: Kind::Object,
        shard: None,
    };
    assert_eq!(store.list(all)?.len(), 3);
    let hello = Sha256Hash::of_bytes(b"hello");
    let object = format!("srv/chonks/objects/sha256/{:02x}/{hello}", hello.shard());
    assert_eq!(fs::read(nas.join(object))?, b"hello");

    // A second bucket of the service is filled from the first, and a worktree without the files
    // fetches them from it.
    let second = BucketStore::new(Shelf::new(
        "shelf://nas.local:2222",
        &fixture.beside("nas-2"),
    )?);
    copy_store(&store, &second, &fixture.beside("staging"), &mut |_| {})?.result()?;
    fs::remove_dir_all(fixture.tree().root())?;
    let cache = ListingCache::new(&fixture.beside("shelf-caches"), &second);
    let workspace = Workspace {
        store: &second,
        cache: &cache,
        ..fixture.workspace()
    };
    fetch(&workspace, &["photos"], None, &mut |_| {})?.result()?;
    for (path, text) in files {
        assert_eq!(fixture.read(path)?, text);
    }
    Ok(())
}
