//! Choosing the store a program uses, and opening it.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};

use chonkstore_storage::BucketAddress;

use super::Store;
use super::opener::Openers;
use super::settings::{ProviderSettings, Settings};
use crate::error::{Error, ErrorKind, Result, error};
use crate::model::Locations;

/// Which store to use: a directory on this machine, or a bucket.
///
/// It displays as the path of the directory or the address of the bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreAddress {
    /// A directory laid out as a bucket is, for a [`LocalStore`](super::LocalStore).
    Directory(PathBuf),
    /// A bucket, and the root in it when the store is not at the top. Its scheme says which
    /// storage service it is in, and so which [`Opener`](super::Opener) builds its store.
    Bucket(BucketAddress),
}

impl StoreAddress {
    /// Reads text that names a store. Text with `://` in it is the address of a bucket, and any
    /// other text is the path of a directory. Whether the directory exists is not checked here,
    /// and neither is whether anything opens a bucket of that scheme.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the text has
    /// `://` in it and is not the address of a bucket, so that a mistyped address is an error and
    /// not a directory.
    ///
    /// # Examples
    ///
    /// ```
    /// use chonkstore::StoreAddress;
    ///
    /// let bucket = StoreAddress::parse("gs://example-bucket/tmp/run-1".as_ref())?;
    /// assert!(matches!(bucket, StoreAddress::Bucket(_)));
    /// let directory = StoreAddress::parse("/mnt/backup".as_ref())?;
    /// assert!(matches!(directory, StoreAddress::Directory(_)));
    /// # Ok::<(), chonkstore::Error>(())
    /// ```
    pub fn parse(text: &Path) -> Result<Self> {
        match text.to_str().and_then(BucketAddress::parse) {
            Some(Ok(address)) => Ok(Self::Bucket(address)),
            Some(Err(e)) => Err(error!(
                InvalidInput,
                source = e,
                "{} is not the address of a store",
                text.display()
            )),
            None => Ok(Self::Directory(text.to_owned())),
        }
    }

    /// The store a program uses in the repository at `repo`: what `env` names, when it is set and
    /// not empty, and otherwise the bucket in the settings file of the repository.
    ///
    /// `env` is the value of the environment variable that the names of `locations` name, which
    /// is `CHONKSTORE_STORE` unless the program goes by other [`Names`](crate::Names). The caller
    /// reads it, and the messages here name the variable. [`Openers::open`] reads it and opens
    /// the store in one call.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `env` is a
    /// mistyped address or a directory that does not exist. Without `env` it fails as
    /// [`Settings::load`] does.
    pub fn choose(env: Option<OsString>, repo: &Path, locations: &Locations) -> Result<Self> {
        Self::choose_with_settings(env, repo, locations).map(|(address, _)| address)
    }

    /// The store that [`StoreAddress::choose`] gives, with the settings for whatever opens it.
    ///
    /// A store the settings file names has the settings the file gives. A bucket that `env` names
    /// has them too when the file names a bucket of the same scheme, so that a trial in another
    /// bucket of a service, or under another root, is reached the way the store of the repository
    /// is. Any other store that `env` names is opened with empty settings, and the settings file
    /// need not be there or be readable.
    ///
    /// # Errors
    ///
    /// Fails as [`StoreAddress::choose`] does.
    pub(super) fn choose_with_settings(
        env: Option<OsString>,
        repo: &Path,
        locations: &Locations,
    ) -> Result<(Self, ProviderSettings)> {
        let Some(value) = env.filter(|value| !value.is_empty()) else {
            let settings = Settings::load(repo, locations)?;
            return Ok((Self::Bucket(settings.store), settings.provider));
        };
        let address = Self::named_by_env(&value, locations)?;
        let provider = match &address {
            Self::Directory(_) => None,
            Self::Bucket(bucket) => Settings::load(repo, locations)
                .ok()
                .filter(|settings| settings.store.scheme == bucket.scheme)
                .map(|settings| settings.provider),
        };
        Ok((address, provider.unwrap_or_default()))
    }

    /// The store that `value` names, which is what the environment variable of the names of
    /// `locations` is set to.
    fn named_by_env(value: &OsStr, locations: &Locations) -> Result<Self> {
        let variable = locations.names().store_env();
        let unset = format!(
            "It names a directory, or the address of a bucket such as gs://<bucket>/<root>, to \
             use as the store instead of the one in {}; unset it to use that one",
            Settings::path(locations)
        );
        match Self::parse(value.as_ref()) {
            Ok(Self::Directory(dir)) if !dir.is_dir() => Err(error!(
                InvalidInput,
                "{variable} is set to {}, which is not a directory. {unset}",
                dir.display()
            )),
            Ok(address) => Ok(address),
            Err(error) => Err(Error::new(
                ErrorKind::InvalidInput,
                format!("{variable} is set to {}. {unset}", value.display()),
            )
            .with_source(error)),
        }
    }
}

impl fmt::Display for StoreAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory(dir) => write!(f, "{}", dir.display()),
            Self::Bucket(address) => write!(f, "{address}"),
        }
    }
}

/// Opens the store that the `chonkstore` command uses in the repository at `repo`: what the
/// environment variable of the names of `locations` names when it is set, which is
/// `CHONKSTORE_STORE` unless the program goes by other [`Names`](crate::Names), and otherwise the
/// bucket in the settings file of the repository.
///
/// It is [`Openers::open`] of the default set of openers, which reaches a `gs://` bucket with
/// [`GcloudOpener`](super::GcloudOpener). A program that reaches another storage service, or
/// reaches `gs://` another way, calls [`Openers::open`] of a set of its own.
///
/// # Errors
///
/// Fails as [`Openers::open`] does.
pub fn open(repo: &Path, locations: &Locations) -> Result<Box<dyn Store>> {
    Openers::default().open(repo, locations)
}

/// Opens the store at `address` the way the `chonkstore` command reaches it.
///
/// A directory is a [`LocalStore`](super::LocalStore). A bucket is opened by the opener for the
/// scheme of its address in the default set of openers, which has
/// [`GcloudOpener`](super::GcloudOpener) for `gs://`: Google Cloud Storage, signed in to by the
/// Google Cloud CLI, with every request sent by the `curl` program.
///
/// It is [`Openers::open_address`] of that set. A program that reaches another storage service,
/// or reaches its bucket another way, calls [`Openers::open_address`] of a set of its own, or
/// builds its [`BucketStore`](super::BucketStore) itself.
///
/// # Errors
///
/// Fails as [`Openers::open_address`] does.
pub fn open_address(address: StoreAddress) -> Result<Box<dyn Store>> {
    Openers::default().open_address(address)
}

#[cfg(test)]
mod test {
    use std::ffi::OsString;
    use std::fs;

    use anyhow::{Context, Result};

    use super::{StoreAddress, open_address};
    use crate::model::{Locations, Names};
    use crate::store::Settings;

    fn bucket(text: &str) -> Result<StoreAddress> {
        Ok(StoreAddress::parse(text.as_ref())?)
    }

    #[test]
    fn choosing_the_store() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path();
        let locations = Locations::default();
        let choose = |env: Option<OsString>| StoreAddress::choose(env, repo, &locations);
        // With no settings file and nothing in the environment there is no store.
        assert!(choose(None).is_err());
        fs::create_dir_all(repo.join(locations.lock_dir()))?;
        fs::write(
            repo.join(Settings::path(&locations)),
            "store = \"gs://example-bucket\"\n",
        )?;
        assert_eq!(choose(None)?, bucket("gs://example-bucket")?);
        assert_eq!(
            choose(Some(OsString::new()))?,
            bucket("gs://example-bucket")?
        );
        assert_eq!(
            choose(Some(repo.as_os_str().to_owned()))?,
            StoreAddress::Directory(repo.to_owned())
        );
        assert!(choose(Some(repo.join("missing").into_os_string())).is_err());
        let trial = "gs://example-bucket/tmp/run-1";
        assert_eq!(choose(Some(trial.into()))?, bucket(trial)?);
        assert_eq!(bucket(trial)?.to_string(), trial);
        assert_eq!(
            choose(Some("gs://other-bucket".into()))?,
            bucket("gs://other-bucket")?
        );
        // A mistyped address is an error, and not the store of the settings or a directory.
        for bad in [
            "gs://example-bucket/tmp/",
            "gs://example-bucket//tmp",
            "gs://example-bucket/../x",
            "GS://example-bucket",
        ] {
            let error = choose(Some(bad.into())).err();
            let message = error.context(format!("{bad} was accepted"))?.to_string();
            assert!(message.contains("CHONKSTORE_STORE is set to"), "{message}");
        }
        // A program that reads another variable is told of its own.
        let ours = locations
            .clone()
            .with_names(Names::new("ourtool chonk", "OURTOOL_STORE")?);
        let missing = repo.join("missing").into_os_string();
        let error = StoreAddress::choose(Some(missing), repo, &ours).err();
        let message = error.context("a missing directory was chosen")?.to_string();
        assert!(message.contains("OURTOOL_STORE is set to"), "{message}");
        assert!(!message.contains("CHONKSTORE"), "{message}");
        Ok(())
    }

    /// Opening does not ask the store anything, so it works without a network or a sign-in.
    #[test]
    fn each_kind_of_address_opens_its_store() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let local = open_address(StoreAddress::Directory(dir.path().to_owned()))?;
        assert_eq!(
            local.identity(),
            dir.path().canonicalize()?.display().to_string()
        );
        let remote = open_address(bucket("gs://example-bucket/tmp/run-1")?)?;
        assert_eq!(remote.identity(), "gs://example-bucket/tmp/run-1");
        Ok(())
    }
}
