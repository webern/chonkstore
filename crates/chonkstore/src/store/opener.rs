//! Choosing what reaches a bucket by the scheme of its address.
//!
//! The address of a bucket starts with a scheme, such as the `gs` of `gs://example-bucket`, which
//! says which storage service the bucket is in. An [`Opener`] builds the store for the addresses
//! of one scheme, and [`Openers`] is the set of them that a program chooses from.
//!
//! [`GcloudOpener`] is the one this crate has. A storage service that this crate does not know is
//! added from any crate: it implements [`Opener`], and the program that wants it adds it to its
//! [`Openers`].

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::path::Path;

use chonkstore_storage::{Bucket, BucketAddress, Curl, Gcloud, GoogleCloudStorage, Scheme};

use super::Store;
use super::bucket::{Advice, BucketStore};
use super::local::LocalStore;
use super::open::StoreAddress;
use super::settings::Settings;
use crate::error::{InContext, Result, error};
use crate::model::Locations;

/// Builds the store for the bucket addresses of one scheme.
///
/// An opener decides everything about how its buckets are reached: which
/// [`Provider`](crate::storage::Provider) speaks to the storage service, how a person signs in,
/// and what sends the requests. Most build a [`BucketStore`], and one may return any [`Store`].
///
/// A program gives its openers to an [`Openers`], which reads the scheme of an address and calls
/// the opener of that scheme.
///
/// # Examples
///
/// A made-up service whose addresses start with `fake://`, which keeps each bucket in a
/// directory. The settings of a repository name such a bucket, and it opens as any other does:
///
/// ```
/// use std::path::PathBuf;
///
/// use chonkstore::{
///     BucketAddress, LocalStore, Opener, Openers, Result, Scheme, Settings, Store, StoreAddress,
/// };
///
/// const FAKE: Scheme = Scheme::from_static("fake").expect("`fake` is a scheme");
///
/// /// Keeps the bucket `<name>` in the directory `<dir>/<name>`.
/// struct Fake {
///     dir: PathBuf,
/// }
///
/// impl Opener for Fake {
///     fn scheme(&self) -> Scheme {
///         FAKE
///     }
///
///     fn open(&self, address: BucketAddress) -> Result<Box<dyn Store>> {
///         Ok(Box::new(LocalStore::new(self.dir.join(address.bucket.as_str()))))
///     }
/// }
///
/// let dir = tempfile::tempdir()?;
/// std::fs::create_dir(dir.path().join("example-bucket"))?;
/// let openers = Openers::default().with(Fake { dir: dir.path().to_owned() });
///
/// let settings = Settings::parse("store = \"fake://example-bucket\"\n")?;
/// let store = openers.open_address(StoreAddress::Bucket(settings.store))?;
/// assert!(store.identity().ends_with("example-bucket"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub trait Opener {
    /// The scheme of the addresses this opener takes, such as [`Scheme::GS`]. An [`Openers`]
    /// gives it no address of another scheme.
    fn scheme(&self) -> Scheme;

    /// Builds the store for the bucket at `address`, and the root in it when the address has one.
    ///
    /// Nothing should be asked of the bucket here, so that a program can open its store without a
    /// network or a sign-in. A bucket that cannot be reached is the error of the first operation.
    ///
    /// # Errors
    ///
    /// When the store cannot be built, as when the scheme of `address` is not the scheme of this
    /// opener.
    fn open(&self, address: BucketAddress) -> Result<Box<dyn Store>>;
}

/// Opens a `gs://` bucket the way the `chonkstore` command reaches it: as Google Cloud Storage,
/// signed in to by the Google Cloud CLI, with every request sent by the `curl` program.
///
/// A person the bucket turns away is told what to do with `gcloud`, which is [`Advice::gcloud`].
///
/// A program that reaches Google Cloud Storage another way, with its own sign-in or without
/// running programs, writes an [`Opener`] of its own for [`Scheme::GS`] and gives it to its
/// [`Openers`] in place of this one.
#[derive(Clone, Copy, Debug, Default)]
pub struct GcloudOpener;

impl Opener for GcloudOpener {
    fn scheme(&self) -> Scheme {
        Scheme::GS
    }

    fn open(&self, address: BucketAddress) -> Result<Box<dyn Store>> {
        let bucket = Bucket::new(address, GoogleCloudStorage::new(Gcloud), Curl)
            .map_err(|e| error!(InvalidInput, source = e, "opening the store"))?;
        Ok(Box::new(
            BucketStore::new(bucket).with_advice(Advice::gcloud()),
        ))
    }
}

/// The openers a program chooses from when it opens a store, one for each scheme.
///
/// [`Openers::default`] is the set the `chonkstore` command uses, which has [`GcloudOpener`] for
/// `gs://`. A program that also reaches another storage service adds the opener of that service
/// with [`Openers::with`], as the example of [`Opener`] does. The default set is built the same
/// way:
///
/// ```
/// use chonkstore::{GcloudOpener, Openers};
///
/// let openers = Openers::empty().with(GcloudOpener);
/// ```
///
/// A set has one opener for a scheme. Adding an opener for a scheme the set already has replaces
/// the one that was there, so a program can replace an opener of the default set with its own.
pub struct Openers {
    /// The opener of each scheme, by the scheme it gives.
    by_scheme: BTreeMap<Scheme, Box<dyn Opener>>,
}

impl Openers {
    /// A set with no opener in it, which opens directories and no bucket until openers are added
    /// with [`Openers::with`].
    #[must_use]
    pub fn empty() -> Self {
        Self {
            by_scheme: BTreeMap::new(),
        }
    }

    /// The same set with `opener` in it, for the addresses of the scheme `opener` gives. It takes
    /// the place of an opener the set had for that scheme.
    #[must_use]
    pub fn with(mut self, opener: impl Opener + 'static) -> Self {
        self.by_scheme.insert(opener.scheme(), Box::new(opener));
        self
    }

    /// Opens the store a program uses in the repository at `repo`: what its environment variable
    /// names when it is set, and otherwise the bucket in the settings file of the repository.
    ///
    /// The variable is the one the names of `locations` name: `CHONKSTORE_STORE`, unless the
    /// program goes by other [`Names`](crate::Names). It is read here, and the rest is
    /// [`Openers::open_chosen`].
    ///
    /// # Errors
    ///
    /// Fails as [`Openers::open_chosen`] does.
    ///
    /// # Examples
    ///
    /// A program that is run as `ourtool chonk` and reads `OURTOOL_CHONK_STORE` opens its store
    /// as the `chonkstore` command opens its own:
    ///
    /// ```no_run
    /// use chonkstore::{Locations, Names, Openers, repo_root};
    ///
    /// let names = Names::new("ourtool chonk", "OURTOOL_CHONK_STORE")?;
    /// let locations = Locations::default().with_names(names);
    /// let store = Openers::default().open(&repo_root()?, &locations)?;
    /// # Ok::<(), chonkstore::Error>(())
    /// ```
    pub fn open(&self, repo: &Path, locations: &Locations) -> Result<Box<dyn Store>> {
        let env = env::var_os(locations.names().store_env());
        self.open_chosen(env, repo, locations)
    }

    /// Opens the store at `address`. A directory is a [`LocalStore`], and a bucket is whatever
    /// the opener for the scheme of its address builds.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if no opener of the
    /// set takes the scheme of the address, with a message that names the schemes the set does
    /// take. Otherwise it fails as the opener does.
    ///
    /// Nothing is asked of the store here, so a bucket that cannot be reached, or a person who is
    /// not signed in, is the error of the first operation.
    pub fn open_address(&self, address: StoreAddress) -> Result<Box<dyn Store>> {
        match address {
            StoreAddress::Directory(dir) => Ok(Box::new(LocalStore::new(dir))),
            StoreAddress::Bucket(address) => self.opener(&address.scheme)?.open(address),
        }
    }

    /// Opens the store a program uses in the repository at `repo`, as [`Openers::open`] does, with
    /// the value of the environment variable given as `env` and not read from the environment:
    /// what `env` names when it is set and not empty, and otherwise the bucket in the settings
    /// file of the repository. It is [`StoreAddress::choose`], then [`Openers::open_address`].
    ///
    /// A program that takes the store to use from somewhere other than its environment, such as
    /// an argument, gives it here.
    ///
    /// # Errors
    ///
    /// Fails as [`StoreAddress::choose`] and [`Openers::open_address`] do. When no opener of the
    /// set takes the scheme of the address, the error also says whether the environment variable
    /// or the settings file named it, and names the variable as the names of `locations` do.
    pub fn open_chosen(
        &self,
        env: Option<OsString>,
        repo: &Path,
        locations: &Locations,
    ) -> Result<Box<dyn Store>> {
        let named_by = match env.as_ref().filter(|value| !value.is_empty()) {
            Some(_) => locations.names().store_env().to_owned(),
            None => Settings::path(locations),
        };
        let address = StoreAddress::choose(env, repo, locations)?;
        if let StoreAddress::Bucket(bucket) = &address {
            self.opener(&bucket.scheme)
                .in_context(|| format!("{named_by} names the store {bucket}"))?;
        }
        self.open_address(address)
    }

    /// The opener of the set for addresses of `scheme`.
    fn opener(&self, scheme: &Scheme) -> Result<&dyn Opener> {
        if let Some(opener) = self.by_scheme.get(scheme) {
            return Ok(opener.as_ref());
        }
        let known: Vec<String> = self
            .by_scheme
            .keys()
            .map(|known| format!("`{known}://`"))
            .collect();
        let known = if known.is_empty() {
            "no kind of bucket address".to_owned()
        } else {
            known.join(", ")
        };
        Err(error!(
            InvalidInput,
            "`{scheme}://` is not a kind of bucket address this program knows. It knows {known}"
        ))
    }
}

/// The set the `chonkstore` command uses: [`GcloudOpener`], for `gs://`.
impl Default for Openers {
    fn default() -> Self {
        Self::empty().with(GcloudOpener)
    }
}

#[cfg(test)]
mod test {
    use std::fs;
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result};
    use chonkstore_storage::{BucketAddress, Scheme};

    use super::{Opener, Openers};
    use crate::ErrorKind;
    use crate::model::Locations;
    use crate::store::{LocalStore, Settings, Store, StoreAddress};

    /// The opener of a made-up storage service, which keeps the bucket `<name>` in the directory
    /// `<dir>/<name>`. It does not use any of the code that reaches Google Cloud Storage.
    struct Fake {
        scheme: Scheme,
        dir: PathBuf,
    }

    impl Fake {
        fn new(scheme: &str, dir: &Path) -> Result<Self> {
            Ok(Self {
                scheme: Scheme::new(scheme)?,
                dir: dir.to_owned(),
            })
        }
    }

    impl Opener for Fake {
        fn scheme(&self) -> Scheme {
            self.scheme.clone()
        }

        fn open(&self, address: BucketAddress) -> crate::Result<Box<dyn Store>> {
            let dir = self.dir.join(address.bucket.as_str());
            fs::create_dir_all(&dir).map_err(|e| {
                crate::Error::new(ErrorKind::Unavailable, "making the bucket").with_source(e)
            })?;
            Ok(Box::new(LocalStore::new(dir)))
        }
    }

    /// A repository in `dir` whose settings name `store`.
    fn repo_with_settings(dir: &Path, store: &str) -> Result<Locations> {
        let locations = Locations::default();
        fs::create_dir_all(dir.join(locations.lock_dir()))?;
        fs::write(
            dir.join(Settings::path(&locations)),
            format!("store = \"{store}\"\n"),
        )?;
        Ok(locations)
    }

    /// A storage service this crate has never heard of is reached by adding its opener.
    #[test]
    fn settings_that_name_a_made_up_scheme_open_through_its_opener() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let locations = repo_with_settings(dir.path(), "fake://example-bucket")?;
        let buckets = dir.path().join("buckets");
        let openers = Openers::default().with(Fake::new("fake", &buckets)?);
        let store = openers.open_chosen(None, dir.path(), &locations)?;
        let expected = buckets.join("example-bucket").canonicalize()?;
        assert_eq!(store.identity(), expected.display().to_string());
        // The openers that were there still open their own.
        let google =
            openers.open_chosen(Some("gs://example-bucket".into()), dir.path(), &locations)?;
        assert_eq!(google.identity(), "gs://example-bucket");
        Ok(())
    }

    #[test]
    fn a_scheme_without_an_opener_names_the_ones_that_have_one() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let locations = repo_with_settings(dir.path(), "s4://example-bucket")?;
        let openers = Openers::default().with(Fake::new("fake", dir.path())?);
        let message = |env: Option<&str>| -> Result<String> {
            let error = openers
                .open_chosen(env.map(Into::into), dir.path(), &locations)
                .err()
                .context("a store was opened")?;
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            Ok(error.to_string())
        };
        assert_eq!(
            message(None)?,
            "invalid input: chonkstore/store.toml names the store s4://example-bucket: `s4://` \
             is not a kind of bucket address this program knows. It knows `fake://`, `gs://`"
        );
        assert_eq!(
            message(Some("ftp://other-bucket/tmp"))?,
            "invalid input: CHONKSTORE_STORE names the store ftp://other-bucket/tmp: `ftp://` is \
             not a kind of bucket address this program knows. It knows `fake://`, `gs://`"
        );
        let address = StoreAddress::parse("gs://example-bucket".as_ref())?;
        let none = Openers::empty().open_address(address).err();
        assert_eq!(
            none.context("a store was opened")?.to_string(),
            "invalid input: `gs://` is not a kind of bucket address this program knows. It knows \
             no kind of bucket address"
        );
        Ok(())
    }

    #[test]
    fn a_second_opener_for_a_scheme_replaces_the_first() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let openers = Openers::default()
            .with(Fake::new("gs", &dir.path().join("first"))?)
            .with(Fake::new("gs", &dir.path().join("second"))?);
        let store = openers.open_address(StoreAddress::parse("gs://example-bucket".as_ref())?)?;
        let expected = dir.path().join("second/example-bucket").canonicalize()?;
        assert_eq!(store.identity(), expected.display().to_string());
        assert!(!dir.path().join("first").exists());
        Ok(())
    }
}
