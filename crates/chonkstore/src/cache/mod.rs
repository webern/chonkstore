//! The listing cache: listings downloaded from a store, kept on this machine and shared by all
//! its worktrees.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::{Error, ErrorKind, InContext, Result, error};
use crate::model::{Key, Kind, Listing, Names, Sha256Hash, shared_temp_path};
use crate::store::{Download, Store, TransferError};

/// The listings of one store that this machine has read, in `~/.cache/chonkstore/<store>/`, or
/// the same below `$XDG_CACHE_HOME` when that is set.
///
/// It is laid out as the store is: `listings/sha256/<2 hex>/<hash>`. `<store>` is the first 16 hex
/// digits of the sha256 of the identity of the store, such as `gs://example-bucket`.
///
/// Each store has its own cache because a listing in the cache is taken to be in the store it came
/// from, and its objects with it: a survey uploads only the objects no listing it read names. A
/// listing cached from one store says nothing about another.
///
/// It holds listings only, which are a few kilobytes each. Every listing read from it is checked
/// against its hash, and one that does not match is downloaded again, so deleting the cache, or
/// any file in it, does not lose anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListingCache {
    root: PathBuf,
}

/// A listing to read, and what needs it, for the message when the store does not have it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    /// The hash of the listing.
    pub hash: Sha256Hash,
    /// The cut point whose lock line names the listing, as `photos/album-a`.
    pub what: String,
    /// The lock file, as `chonkstore/photos.lock`.
    pub lock: String,
}

impl ListingCache {
    /// The cache of `store` where the environment of this machine puts it.
    ///
    /// It follows the XDG convention on a Mac too, and does not use `~/Library/Caches`, so that
    /// it is in the same place on a Mac and on Linux.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`] if neither `XDG_CACHE_HOME` nor `HOME` is set to an
    /// absolute path.
    pub fn from_env(store: &dyn Store) -> Result<Self> {
        let home = cache_home(env::var_os("XDG_CACHE_HOME"), env::var_os("HOME"))?;
        Ok(Self::new(&home.join("chonkstore"), store))
    }

    /// The cache of `store` in the directory `caches`, which holds one cache for each store.
    #[must_use]
    pub fn new(caches: &Path, store: &dyn Store) -> Self {
        let identity = Sha256Hash::of_bytes(store.identity().as_bytes()).to_string();
        Self {
            root: caches.join(identity.get(..16).unwrap_or(&identity)),
        }
    }

    /// The directory of this cache.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the listing whose hash is `hash` is kept.
    fn path(&self, hash: Sha256Hash) -> PathBuf {
        let key = Key {
            kind: Kind::Listing,
            hash,
        };
        self.root.join(key.to_string())
    }

    /// The listings `wanted` names, from the cache, or downloaded from `store` into it.
    ///
    /// `names` are the names the program goes by. The message for a listing the store lacks names
    /// their environment variable, since a variable that points at another store is one way to
    /// get there.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::NotFound`] if the store lacks one of the listings, and names what
    /// needs each one that is missing. Fails as [`Store::download`] does when the store could not
    /// be asked, and with [`ErrorKind::Unavailable`] if a listing could not be downloaded or the
    /// cache could not be read or written. A listing whose bytes are not a listing is
    /// [`ErrorKind::InvalidInput`].
    pub fn listings(
        &self,
        store: &dyn Store,
        wanted: &[Wanted],
        names: &Names,
    ) -> Result<BTreeMap<Sha256Hash, Listing>> {
        let hashes: BTreeSet<Sha256Hash> = wanted.iter().map(|wanted| wanted.hash).collect();
        let mut found = BTreeMap::new();
        let mut downloads = Vec::new();
        for hash in hashes {
            match self.cached(hash)? {
                Some(listing) => {
                    found.insert(hash, listing);
                }
                None => downloads.push(self.download_of(hash)?),
            }
        }
        let outcomes = store
            .download(&downloads)
            .in_context(|| "downloading listings from the store")?;
        let mut missing = Missing::new(names);
        for (request, outcome) in downloads.iter().zip(outcomes) {
            let hash = request.key.hash;
            match outcome {
                Ok(_) => {
                    let bytes = fs::read(&request.destination).map_err(|e| {
                        let path = request.destination.display();
                        error!(Unavailable, source = e, "reading {path}")
                    })?;
                    found.insert(hash, parse(&bytes, hash)?);
                }
                Err(error) => missing.add(hash, wanted, &error),
            }
        }
        missing.into_result()?;
        Ok(found)
    }

    /// The listing whose hash is `hash`, when the cache has it and its bytes still have that
    /// hash. A damaged copy is `None`, and is downloaded again over the top.
    fn cached(&self, hash: Sha256Hash) -> Result<Option<Listing>> {
        let path = self.path(hash);
        match fs::read(&path) {
            Ok(bytes) if Sha256Hash::of_bytes(&bytes) == hash => Ok(Some(parse(&bytes, hash)?)),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(error!(
                Unavailable,
                source = e,
                "reading {}",
                path.display()
            )),
        }
    }

    /// The request that downloads the listing whose hash is `hash` into the cache, whose
    /// directory for it is created here.
    fn download_of(&self, hash: Sha256Hash) -> Result<Download> {
        let path = self.path(hash);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)
                .map_err(|e| error!(Unavailable, source = e, "creating {}", dir.display()))?;
        }
        Ok(Download {
            key: Key {
                kind: Kind::Listing,
                hash,
            },
            size: None,
            temp: shared_temp_path(&path),
            destination: path,
            // A copy lost or torn by a crash fails its hash check and is downloaded again.
            flush: false,
        })
    }

    /// Keeps `listing`, which was just published, so that the next command to read it need not
    /// download it.
    ///
    /// It is written to a temp name and renamed, but not flushed to disk: a flush costs tens of
    /// milliseconds on a Mac, a publish can write thousands of listings, and a copy lost or torn
    /// by a crash fails its hash check when it is read and is downloaded again.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`] if the cache cannot be written. Nothing is lost
    /// then, so a caller may go on.
    pub fn put(&self, listing: &Listing) -> Result<()> {
        let path = self.path(listing.hash());
        let dir = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(dir)
            .map_err(|e| error!(Unavailable, source = e, "creating {}", dir.display()))?;
        let temp = shared_temp_path(&path);
        let written = fs::write(&temp, listing.to_bytes()).and_then(|()| fs::rename(&temp, &path));
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        written.map_err(|e| error!(Unavailable, source = e, "writing {}", path.display()))
    }
}

/// The listings a store did not give, each as a line of the message, and whether every one of
/// them is a listing the store does not have.
struct Missing<'a> {
    lines: Vec<String>,
    another_failure: bool,
    /// The environment variable that names a store to use instead of the one in the settings.
    store_env: &'a str,
}

impl<'a> Missing<'a> {
    /// No listings yet, for a program that goes by `names`.
    fn new(names: &'a Names) -> Self {
        Self {
            lines: Vec::new(),
            another_failure: false,
            store_env: names.store_env(),
        }
    }

    /// Notes that the listing whose hash is `hash` was not downloaded, because of `error`. The
    /// entries of `wanted` say what needs it.
    fn add(&mut self, hash: Sha256Hash, wanted: &[Wanted], error: &TransferError) {
        let needs = wanted
            .iter()
            .filter(|wanted| wanted.hash == hash)
            .map(|wanted| format!("{}, in {}", wanted.what, wanted.lock))
            .collect::<Vec<_>>()
            .join("; ");
        if matches!(error, TransferError::NotFound) {
            self.lines.push(format!(
                "the store has no listing {hash}, which {needs} names. Either the lock file was \
                 committed without a publish, or {} points at another store",
                self.store_env
            ));
        } else {
            self.another_failure = true;
            self.lines
                .push(format!("the listing {hash} of {needs}: {error}"));
        }
    }

    /// The error that names every listing noted, or `Ok` when there is none.
    fn into_result(self) -> Result<()> {
        if self.lines.is_empty() {
            return Ok(());
        }
        let kind = if self.another_failure {
            ErrorKind::Unavailable
        } else {
            ErrorKind::NotFound
        };
        Err(Error::new(
            kind,
            format!(
                "could not get listings from the store:\n  {}",
                self.lines.join("\n  ")
            ),
        ))
    }
}

fn parse(bytes: &[u8], hash: Sha256Hash) -> Result<Listing> {
    Listing::parse(bytes).in_context(|| format!("reading the listing {hash}"))
}

/// The directory for caches: `$XDG_CACHE_HOME`, when it is set to an absolute path, as the XDG
/// specification asks, or else `$HOME/.cache`.
fn cache_home(xdg: Option<OsString>, home: Option<OsString>) -> Result<PathBuf> {
    if let Some(xdg) = xdg.map(PathBuf::from)
        && xdg.is_absolute()
    {
        return Ok(xdg);
    }
    match home.map(PathBuf::from) {
        Some(home) if home.is_absolute() => Ok(home.join(".cache")),
        _ => Err(error!(
            Unavailable,
            "HOME is not set to an absolute path, so there is nowhere to cache listings"
        )),
    }
}

#[cfg(test)]
mod test {
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;

    use anyhow::{Context, Result};
    use chonkstore_storage::Crc32c;

    use super::{ListingCache, Wanted, cache_home};
    use crate::ErrorKind;
    use crate::model::{ChonkPath, Key, Kind, ListedFile, Listing, Names, Sha256Hash};
    use crate::store::{LocalStore, Store, Upload};

    #[test]
    fn where_the_cache_is() -> Result<()> {
        let os = |text: &str| Some(OsString::from(text));
        assert_eq!(cache_home(os("/x"), os("/home/me"))?, PathBuf::from("/x"));
        assert_eq!(
            cache_home(os("relative"), os("/home/me"))?,
            PathBuf::from("/home/me/.cache")
        );
        assert_eq!(
            cache_home(None, os("/home/me"))?,
            PathBuf::from("/home/me/.cache")
        );
        assert!(cache_home(None, None).is_err());
        Ok(())
    }

    /// A listing is read from the store once, then from the cache. A damaged copy in the cache is
    /// replaced, and a deleted cache costs nothing but a download.
    #[test]
    fn reads_through_and_checks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = LocalStore::new(dir.path().join("store"));
        let mut listing = Listing::default();
        listing.files.insert(
            ChonkPath::new("a")?,
            ListedFile {
                hash: Sha256Hash::of_bytes(b"a"),
                size: 1,
            },
        );
        let hash = listing.hash();
        let source = dir.path().join("listing");
        fs::write(&source, listing.to_bytes())?;
        let key = Key {
            kind: Kind::Listing,
            hash,
        };
        let crc32c = Crc32c::of_bytes(&listing.to_bytes());
        store.upload(&[Upload {
            key,
            source,
            crc32c,
        }])?;
        let wanted = |hash| Wanted {
            hash,
            what: "photos/album-a".to_owned(),
            lock: "chonkstore/photos.lock".to_owned(),
        };
        let names = Names::new("ourtool chonk", "OURTOOL_STORE")?;

        let cache = ListingCache::new(&dir.path().join("caches"), &store);
        assert_eq!(
            cache
                .listings(&store, &[wanted(hash), wanted(hash)], &names)?
                .get(&hash),
            Some(&listing)
        );
        let cached = cache.root().join(key.to_string());
        assert_eq!(fs::read(&cached)?, listing.to_bytes());

        // Served from the cache: an empty store does not matter.
        let empty = LocalStore::new(dir.path().join("empty"));
        assert_eq!(
            cache.listings(&empty, &[wanted(hash)], &names)?.get(&hash),
            Some(&listing)
        );
        // But the empty store has a cache of its own, which lacks the listing, as the store does.
        let other = ListingCache::new(&dir.path().join("caches"), &empty);
        assert_ne!(other.root(), cache.root());
        assert!(other.listings(&empty, &[wanted(hash)], &names).is_err());

        fs::write(&cached, b"damaged")?;
        assert_eq!(
            cache.listings(&store, &[wanted(hash)], &names)?.get(&hash),
            Some(&listing)
        );
        assert_eq!(fs::read(&cached)?, listing.to_bytes());

        fs::remove_dir_all(cache.root())?;
        assert_eq!(
            cache.listings(&store, &[wanted(hash)], &names)?.get(&hash),
            Some(&listing)
        );

        let missing = Sha256Hash::of_bytes(b"never published");
        let error = cache
            .listings(&store, &[wanted(missing)], &names)
            .err()
            .context("it was found")?;
        assert_eq!(error.kind(), ErrorKind::NotFound);
        let message = error.to_string();
        assert!(
            message.contains("which photos/album-a, in chonkstore/photos.lock names"),
            "{message}"
        );
        assert!(
            message.contains("committed without a publish, or OURTOOL_STORE points at another"),
            "{message}"
        );
        Ok(())
    }

    /// A listing that was just published is read back without asking the store.
    #[test]
    fn a_put_listing_is_served_from_the_cache() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let empty = LocalStore::new(dir.path().join("store"));
        let cache = ListingCache::new(&dir.path().join("caches"), &empty);
        let listing = Listing::default();
        cache.put(&listing)?;
        let wanted = Wanted {
            hash: listing.hash(),
            what: "photos/.".to_owned(),
            lock: "chonkstore/photos.lock".to_owned(),
        };
        let read = cache.listings(&empty, &[wanted], &Names::default())?;
        assert_eq!(read.get(&listing.hash()), Some(&listing));
        Ok(())
    }
}
