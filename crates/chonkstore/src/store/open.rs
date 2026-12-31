//! Choosing the store a program uses, and opening it.

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use chonkstore_storage::{Bucket, BucketAddress, Curl, Gcloud, GoogleCloudStorage, Scheme};

use super::Store;
use super::bucket::{Advice, BucketStore};
use super::local::LocalStore;
use super::settings::{STORE_ENV, Settings};
use crate::error::{Error, ErrorKind, Result, error};
use crate::model::Locations;

/// Which store to use: a directory on this machine, or a bucket.
///
/// It displays as the path of the directory or the address of the bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreAddress {
    /// A directory laid out as a bucket is, for a [`LocalStore`].
    Directory(PathBuf),
    /// A bucket, and the root in it when the store is not at the top, for a [`BucketStore`].
    Bucket(BucketAddress),
}

impl StoreAddress {
    /// Reads text that names a store. Text with `://` in it is the address of a bucket, and any
    /// other text is the path of a directory. Whether the directory exists is not checked here.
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

    /// The store a program uses in the repository at `repo`: what `env` names, which is the value
    /// of [`STORE_ENV`], when it is set and not empty, and otherwise the bucket in the settings
    /// file of the repository.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if `env` is a
    /// mistyped address or a directory that does not exist. Without `env` it fails as
    /// [`Settings::load`] does.
    pub fn choose(env: Option<OsString>, repo: &Path, locations: &Locations) -> Result<Self> {
        let Some(value) = env.filter(|value| !value.is_empty()) else {
            return Ok(Self::Bucket(Settings::load(repo, locations)?.store));
        };
        let unset = format!(
            "It names a directory, or the address of a bucket such as gs://<bucket>/<root>, to \
             use as the store instead of the one in {}; unset it to use that one",
            Settings::path(locations)
        );
        match Self::parse(value.as_ref()) {
            Ok(Self::Directory(dir)) if !dir.is_dir() => Err(error!(
                InvalidInput,
                "{STORE_ENV} is set to {}, which is not a directory. {unset}",
                dir.display()
            )),
            Ok(address) => Ok(address),
            Err(error) => Err(Error::new(
                ErrorKind::InvalidInput,
                format!("{STORE_ENV} is set to {}. {unset}", value.display()),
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
/// environment variable [`STORE_ENV`] names when it is set, and otherwise the bucket in the
/// settings file of the repository. It is [`StoreAddress::choose`], then [`open_address`].
///
/// # Errors
///
/// Fails as [`StoreAddress::choose`] and [`open_address`] do.
pub fn open(repo: &Path, locations: &Locations) -> Result<Box<dyn Store>> {
    open_address(StoreAddress::choose(
        env::var_os(STORE_ENV),
        repo,
        locations,
    )?)
}

/// Opens the store at `address` the way the `chonkstore` command reaches it.
///
/// A directory is a [`LocalStore`]. A bucket is a [`BucketStore`], whose provider is chosen by
/// the scheme of the address. A `gs://` bucket is Google Cloud Storage, signed in to by the
/// Google Cloud CLI.
///
/// Every request is sent by the `curl` program.
///
/// A program that reaches its bucket another way, with its own sign-in or without running
/// programs, builds its [`BucketStore`] itself.
///
/// # Errors
///
/// Fails with [`ErrorKind::Bug`] if the provider chosen for a scheme does not take addresses of
/// that scheme. Nothing is asked of the store here, so a bucket that cannot be reached, or a
/// person who is not signed in, is the error of the first operation.
pub fn open_address(address: StoreAddress) -> Result<Box<dyn Store>> {
    match address {
        StoreAddress::Directory(dir) => Ok(Box::new(LocalStore::new(dir))),
        StoreAddress::Bucket(address) => open_bucket(address),
    }
}

/// Opens the bucket at `address`. This is the one place that says which provider, which token
/// source and which transport the `chonkstore` command uses.
///
/// To add a storage service, give its scheme an arm here that builds its provider. To offer
/// another token source or transport, choose it here, by a setting or by what the machine has:
/// `TokenSource` and `Transport` are implemented for a box, so the choice can be made when the
/// program runs.
fn open_bucket(address: BucketAddress) -> Result<Box<dyn Store>> {
    let transport = Curl;
    let mismatched = |e: chonkstore_storage::Error| error!(Bug, source = e, "opening the store");
    match address.scheme {
        Scheme::Gs => {
            let provider = GoogleCloudStorage::new(Gcloud);
            let bucket = Bucket::new(address, provider, transport).map_err(mismatched)?;
            Ok(Box::new(
                BucketStore::new(bucket).with_advice(Advice::gcloud()),
            ))
        }
    }
}

#[cfg(test)]
mod test {
    use std::ffi::OsString;
    use std::fs;

    use anyhow::{Context, Result};

    use super::{StoreAddress, open_address};
    use crate::model::Locations;
    use crate::store::{STORE_ENV, Settings};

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
            "s4://example-bucket",
        ] {
            let error = choose(Some(bad.into())).err();
            let message = error.context(format!("{bad} was accepted"))?.to_string();
            assert!(message.contains(STORE_ENV), "{message}");
        }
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
