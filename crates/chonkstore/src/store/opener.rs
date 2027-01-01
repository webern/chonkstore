//! Choosing what reaches a bucket by the scheme of its address.
//!
//! The address of a bucket starts with a scheme, such as the `gs` of `gs://example-bucket`, which
//! says which storage service the bucket is in. An [`Opener`] builds the store for the addresses
//! of one scheme, and [`Openers`] is the set of them that a program chooses from.
//!
//! This crate has two. [`GcloudOpener`] opens a `gs://` bucket of Google Cloud Storage, and
//! [`LocalOpener`] opens a `local://` bucket, which is a directory of this machine that a test
//! uses in place of a storage service. A storage service that this crate does not know is added
//! from any crate: it implements [`Opener`], and the program that wants it adds it to its
//! [`Openers`].

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::path::Path;

use chonkstore_storage::{Bucket, BucketAddress, Curl, Gcloud, GoogleCloudStorage, Local, Scheme};

use super::Store;
use super::bucket::{Advice, BucketStore};
use super::local::LocalStore;
use super::open::StoreAddress;
use super::settings::{ProviderSettings, Settings};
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
/// The settings file of a repository can say more than the address, in a table named for the
/// scheme. An opener is handed that table as [`ProviderSettings`] and takes from it the keys it
/// knows. The keys are the opener's to name and to document. They are never secrets, because the
/// file is committed.
///
/// # Examples
///
/// A made-up service whose addresses start with `fake://`, which keeps each bucket in a
/// directory that the settings name. The settings of a repository name such a bucket, and it
/// opens as any other does:
///
/// ```
/// use std::path::PathBuf;
///
/// use chonkstore::{
///     BucketAddress, Error, ErrorKind, LocalStore, Opener, Openers, ProviderSettings, Result,
///     Scheme, Settings, Store,
/// };
///
/// const FAKE: Scheme = Scheme::from_static("fake").expect("`fake` is a scheme");
///
/// /// Keeps the bucket `<name>` in the directory `<dir>/<name>`, where `dir` is a setting.
/// struct Fake;
///
/// impl Opener for Fake {
///     fn scheme(&self) -> Scheme {
///         FAKE
///     }
///
///     fn open(
///         &self,
///         address: BucketAddress,
///         settings: &mut ProviderSettings,
///     ) -> Result<Box<dyn Store>> {
///         let dir = settings
///             .take("dir")
///             .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "`[fake]` has no `dir`"))?;
///         let dir = PathBuf::from(dir).join(address.location.as_str());
///         Ok(Box::new(LocalStore::new(dir)))
///     }
/// }
///
/// let dir = tempfile::tempdir()?;
/// std::fs::create_dir(dir.path().join("example-bucket"))?;
/// let openers = Openers::default().with(Fake);
///
/// let text = format!(
///     "store = \"fake://example-bucket\"\n[fake]\ndir = '{}'\n",
///     dir.path().display()
/// );
/// let store = openers.open_settings(Settings::parse(&text)?)?;
/// assert!(store.identity().ends_with("example-bucket"));
///
/// // A key the opener does not take is refused, and not passed over.
/// let unread = openers.open_settings(Settings::parse(&format!("{text}dri = 'x'\n"))?);
/// assert!(unread.is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub trait Opener {
    /// The scheme of the addresses this opener takes, such as [`Scheme::GS`]. An [`Openers`]
    /// gives it no address of another scheme.
    fn scheme(&self) -> Scheme;

    /// Builds the store for the bucket at `address`, and the root in it when the address has one.
    ///
    /// `settings` are what the settings file says for the scheme of this opener, and are empty
    /// when it says nothing. The opener takes every key it knows with
    /// [`ProviderSettings::take`], whether or not it needs the key this time. An [`Openers`]
    /// refuses to open the store when a key is left, so an opener with no settings leaves
    /// `settings` alone.
    ///
    /// Nothing should be asked of the bucket here, so that a program can open its store without a
    /// network or a sign-in. A bucket that cannot be reached is the error of the first operation.
    ///
    /// # Errors
    ///
    /// When the store cannot be built, as when the scheme of `address` is not the scheme of this
    /// opener, when what follows the scheme is not a place its storage service can have, or when
    /// a setting it needs is missing or cannot be used.
    fn open(
        &self,
        address: BucketAddress,
        settings: &mut ProviderSettings,
    ) -> Result<Box<dyn Store>>;
}

/// Opens a `gs://` bucket the way the `chonkstore` command reaches it: as Google Cloud Storage,
/// signed in to by the Google Cloud CLI, with every request sent by the `curl` program.
///
/// A person the bucket turns away is told what to do with `gcloud`, which is [`Advice::gcloud`].
///
/// It does not have settings and does not take any, so a `[gs]` table with a key in it is
/// refused when the store is opened.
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

    fn open(
        &self,
        address: BucketAddress,
        _settings: &mut ProviderSettings,
    ) -> Result<Box<dyn Store>> {
        let bucket = Bucket::new(address, GoogleCloudStorage::new(Gcloud), Curl)
            .map_err(|e| error!(InvalidInput, source = e, "opening the store"))?;
        Ok(Box::new(
            BucketStore::new(bucket).with_advice(Advice::gcloud()),
        ))
    }
}

/// Opens a `local://` bucket, which is a directory of this machine: a
/// [`Local`](crate::storage::Local), for tests. It does not need a network or a sign-in.
///
/// A program that opens its store through [`Openers`] and a settings file is tested with it as
/// it is, by a settings file that names a `local://` address and a temp directory. The store is
/// a [`BucketStore`], so everything the program does with a bucket is done: the names of the
/// objects, the root of the address, the checksum of each upload and the pages of a listing.
///
/// It has one setting, `dir`, which it needs: the directory the buckets are kept in. The bucket
/// at `local://<name>` is the directory `<dir>/<name>`, which the first upload makes. A `dir`
/// that is not absolute is taken from the directory the program runs in.
///
/// ```toml
/// store = "local://example-bucket"
///
/// [local]
/// dir = "/tmp/buckets"
/// ```
///
/// An address that the environment variable of the program names is opened with the `dir` of
/// the settings file, when the file names a `local://` address too.
///
/// # Examples
///
/// ```
/// use chonkstore::{Openers, Settings, Store};
///
/// let dir = tempfile::tempdir()?;
/// let text = format!(
///     "store = \"local://example-bucket/chonks\"\n[local]\ndir = '{}'\n",
///     dir.path().display()
/// );
/// let store = Openers::default().open_settings(Settings::parse(&text)?)?;
/// assert_eq!(store.identity(), "local://example-bucket/chonks");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalOpener;

impl Opener for LocalOpener {
    fn scheme(&self) -> Scheme {
        Scheme::LOCAL
    }

    fn open(
        &self,
        address: BucketAddress,
        settings: &mut ProviderSettings,
    ) -> Result<Box<dyn Store>> {
        let dir = settings.take("dir").ok_or_else(|| {
            error!(
                InvalidInput,
                "a `local://` store is kept in a directory, which `dir` in the `[local]` table \
                 of the settings file names, and no `dir` is set"
            )
        })?;
        let bucket = Local::new(address, dir)
            .map_err(|e| error!(InvalidInput, source = e, "opening the store"))?;
        Ok(Box::new(BucketStore::new(bucket)))
    }
}

/// The openers a program chooses from when it opens a store, one for each scheme.
///
/// [`Openers::default`] is the set the `chonkstore` command uses, which has [`GcloudOpener`] for
/// `gs://` and [`LocalOpener`] for `local://`. A program that also reaches another storage
/// service adds the opener of that service with [`Openers::with`], as the example of [`Opener`]
/// does. The default set is built the same way:
///
/// ```
/// use chonkstore::{GcloudOpener, LocalOpener, Openers};
///
/// let openers = Openers::empty().with(GcloudOpener).with(LocalOpener);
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
    /// the opener for the scheme of its address builds, which is not handed any settings.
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
            StoreAddress::Bucket(address) => self.open_bucket(address, ProviderSettings::none()),
        }
    }

    /// Opens the store that `settings` name: the bucket at their address, built by the opener for
    /// its scheme, which is handed the settings the file has for it.
    ///
    /// # Errors
    ///
    /// Fails as [`Openers::open_address`] does, and with
    /// [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the opener left a key of
    /// the settings untaken, which is a key that nothing reads.
    pub fn open_settings(&self, settings: Settings) -> Result<Box<dyn Store>> {
        self.open_bucket(settings.store, settings.provider)
    }

    /// Opens the bucket at `address` with the opener for its scheme, which is handed `settings`,
    /// and refuses a key of them that the opener did not take.
    fn open_bucket(
        &self,
        address: BucketAddress,
        mut settings: ProviderSettings,
    ) -> Result<Box<dyn Store>> {
        let scheme = address.scheme.clone();
        let store = self.opener(&scheme)?.open(address, &mut settings)?;
        if let Some(key) = settings.keys().next() {
            return Err(error!(
                InvalidInput,
                "unknown key `{key}` in `[{scheme}]`; what opens a `{scheme}://` store does not \
                 read it"
            ));
        }
        Ok(store)
    }

    /// Opens the store a program uses in the repository at `repo`, as [`Openers::open`] does, with
    /// the value of the environment variable given as `env` and not read from the environment:
    /// what `env` names when it is set and not empty, and otherwise the bucket in the settings
    /// file of the repository. It is [`StoreAddress::choose`], then [`Openers::open_address`],
    /// but for the settings.
    ///
    /// The opener is handed the settings that the settings file has for it. That is so for a
    /// bucket that `env` names too, when the file names a bucket of the same scheme, so that a
    /// trial under another root is reached the way the store of the repository is.
    ///
    /// A program that takes the store to use from somewhere other than its environment, such as
    /// an argument, gives it here.
    ///
    /// # Errors
    ///
    /// Fails as [`StoreAddress::choose`] and [`Openers::open_settings`] do. When a bucket cannot
    /// be opened, as when no opener of the set takes the scheme of its address, the error also
    /// says whether the environment variable or the settings file named it, and names the
    /// variable as the names of `locations` do.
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
        let (address, settings) = StoreAddress::choose_with_settings(env, repo, locations)?;
        match address {
            StoreAddress::Bucket(bucket) => {
                let shown = bucket.to_string();
                self.open_bucket(bucket, settings)
                    .in_context(|| format!("{named_by} names the store {shown}"))
            }
            directory @ StoreAddress::Directory(_) => self.open_address(directory),
        }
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

/// The set the `chonkstore` command uses: [`GcloudOpener`], for `gs://`, and [`LocalOpener`], for
/// `local://`.
impl Default for Openers {
    fn default() -> Self {
        Self::empty().with(GcloudOpener).with(LocalOpener)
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
    use crate::store::{LocalStore, ProviderSettings, Settings, Store, StoreAddress};

    /// The opener of a made-up storage service, which keeps the bucket at `<location>` in the
    /// directory `<dir>/<location>`, or in `<dir>/<shelf>/<location>` when its settings have a
    /// `shelf`. It does not use any of the code that reaches Google Cloud Storage, and its
    /// locations are not held to the rules of any service.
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

        fn open(
            &self,
            address: BucketAddress,
            settings: &mut ProviderSettings,
        ) -> crate::Result<Box<dyn Store>> {
            let on_shelf = settings.take("shelf").unwrap_or_default();
            let dir = self.dir.join(on_shelf).join(address.location.as_str());
            fs::create_dir_all(&dir).map_err(|e| {
                crate::Error::new(ErrorKind::Unavailable, "making the bucket").with_source(e)
            })?;
            Ok(Box::new(LocalStore::new(dir)))
        }
    }

    /// A repository in `dir` whose settings name `store`.
    fn repo_with_settings(dir: &Path, store: &str) -> Result<Locations> {
        repo_with_settings_file(dir, &format!("store = \"{store}\"\n"))
    }

    /// A repository in `dir` whose settings file holds `text`.
    fn repo_with_settings_file(dir: &Path, text: &str) -> Result<Locations> {
        let locations = Locations::default();
        fs::create_dir_all(dir.join(locations.lock_dir()))?;
        fs::write(dir.join(Settings::path(&locations)), text)?;
        Ok(locations)
    }

    /// The message of the error that opening the store of the repository at `repo` gives, with
    /// `env` as the value of the environment variable.
    fn refusal(
        openers: &Openers,
        env: Option<&str>,
        repo: &Path,
        locations: &Locations,
    ) -> Result<String> {
        let error = openers
            .open_chosen(env.map(Into::into), repo, locations)
            .err()
            .context("a store was opened")?;
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        Ok(error.to_string())
    }

    /// An address is not held to the rules Google Cloud Storage has for the name of a bucket,
    /// and what the settings file says for the scheme reaches the opener of that scheme.
    #[test]
    fn the_settings_of_a_scheme_reach_its_opener() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let text = "store = \"fake://nas.local:22/chonks\"\n[fake]\nshelf = \"upper\"\n";
        let locations = repo_with_settings_file(dir.path(), text)?;
        let buckets = dir.path().join("buckets");
        let openers = Openers::default().with(Fake::new("fake", &buckets)?);
        let identity = |env: Option<&str>| -> Result<String> {
            let store = openers.open_chosen(env.map(Into::into), dir.path(), &locations)?;
            Ok(store.identity())
        };
        let under_upper = |dir: &str| -> Result<String> {
            let dir = buckets.join("upper").join(dir).canonicalize()?;
            Ok(dir.display().to_string())
        };
        assert_eq!(identity(None)?, under_upper("nas.local:22")?);
        // A trial in another place of the same service is reached the same way.
        assert_eq!(
            identity(Some("fake://Other_Place/tmp"))?,
            under_upper("Other_Place")?
        );
        // The settings are for `fake://`, so a store of another scheme is not handed them.
        assert_eq!(
            identity(Some("gs://example-bucket"))?,
            "gs://example-bucket"
        );
        Ok(())
    }

    /// A key in the table of a scheme that the opener does not take does not change anything, so
    /// the store is not opened. The opener of `gs://` does not take any key.
    #[test]
    fn a_setting_that_no_opener_reads_is_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let openers = Openers::default().with(Fake::new("fake", dir.path())?);
        let text = "store = \"fake://nas.local:22\"\n[fake]\nshelf = \"upper\"\nshlef = \"x\"\n";
        let locations = repo_with_settings_file(dir.path(), text)?;
        assert_eq!(
            refusal(&openers, None, dir.path(), &locations)?,
            "invalid input: chonkstore/store.toml names the store fake://nas.local:22: unknown \
             key `shlef` in `[fake]`; what opens a `fake://` store does not read it"
        );
        let text = "store = \"gs://example-bucket\"\n[gs]\nregion = \"x\"\n";
        let locations = repo_with_settings_file(dir.path(), text)?;
        assert_eq!(
            refusal(&openers, None, dir.path(), &locations)?,
            "invalid input: chonkstore/store.toml names the store gs://example-bucket: unknown \
             key `region` in `[gs]`; what opens a `gs://` store does not read it"
        );
        let empty = "store = \"gs://example-bucket\"\n[gs]\n";
        let locations = repo_with_settings_file(dir.path(), empty)?;
        let store = openers.open_chosen(None, dir.path(), &locations)?;
        assert_eq!(store.identity(), "gs://example-bucket");
        Ok(())
    }

    /// The names Google Cloud Storage gives buckets are the rules of its own addresses, and are
    /// checked when a `gs://` store is opened.
    #[test]
    fn a_gs_address_must_name_a_bucket_of_google_cloud_storage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let locations = repo_with_settings(dir.path(), "gs://a")?;
        let error = Openers::default()
            .open_chosen(None, dir.path(), &locations)
            .err()
            .context("a store was opened")?;
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(
            error.to_string(),
            "invalid input: chonkstore/store.toml names the store gs://a: opening the store"
        );
        let cause = std::error::Error::source(&error).context("the error has no source")?;
        assert_eq!(cause.to_string(), "\"a\" is not a bucket name");
        Ok(())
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
        let message = |env: Option<&str>| refusal(&openers, env, dir.path(), &locations);
        assert_eq!(
            message(None)?,
            "invalid input: chonkstore/store.toml names the store s4://example-bucket: `s4://` \
             is not a kind of bucket address this program knows. It knows `fake://`, `gs://`, `local://`"
        );
        assert_eq!(
            message(Some("ftp://other-bucket/tmp"))?,
            "invalid input: CHONKSTORE_STORE names the store ftp://other-bucket/tmp: `ftp://` is \
             not a kind of bucket address this program knows. It knows `fake://`, `gs://`, `local://`"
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
