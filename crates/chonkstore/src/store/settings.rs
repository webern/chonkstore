//! The settings of a repository, which name the store its chonks are kept in.
//!
//! The settings are the file `store.toml` in the lock directory of the repository, in git:
//!
//! ```toml
//! store = "gs://example-bucket"
//! ```
//!
//! Every program that uses the store reads the file through [`Settings`], so that they agree on
//! which store it is.
//!
//! A person who is trying something out sets an environment variable to work somewhere else:
//! the one the [`Names`](crate::Names) of the program name, which is `CHONKSTORE_STORE` for the
//! `chonkstore` command. [`Openers::open`](super::Openers::open) reads both.

use std::fs;
use std::path::Path;

use chonkstore_storage::BucketAddress;
use toml::{Table, Value};

use crate::error::{InContext, Result, error};
use crate::model::Locations;

/// The name of the settings file, which is in the lock directory. No chonk can be named `store`,
/// because its description would be this file.
pub const SETTINGS_FILE: &str = "store.toml";

/// What the settings file of a repository says.
///
/// # Examples
///
/// ```
/// use chonkstore::Settings;
///
/// let settings = Settings::parse("store = \"gs://example-bucket/chonks\"\n")?;
/// assert_eq!(settings.store.to_string(), "gs://example-bucket/chonks");
/// # Ok::<(), chonkstore::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The bucket the store is in, and the root in it when the store is not at the top. Its
    /// scheme says which storage service the bucket is in, and may be one that nothing in the
    /// program opens: [`Openers`](super::Openers) reports that when the store is opened.
    pub store: BucketAddress,
}

impl Settings {
    /// Where the settings file is, relative to the top of the repository, as
    /// `chonkstore/store.toml`.
    #[must_use]
    pub fn path(locations: &Locations) -> String {
        format!("{}/{SETTINGS_FILE}", locations.lock_dir())
    }

    /// Reads the settings from the text of the settings file.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::InvalidInput`](crate::ErrorKind::InvalidInput) if the text is not
    /// TOML, if `store` is missing or is not the address of a bucket, or if the file has any
    /// other key, so that a setting without an effect is reported.
    pub fn parse(text: &str) -> Result<Self> {
        let mut table: Table = text.parse().map_err(|e: toml::de::Error| {
            error!(InvalidInput, source = e, "it is not valid TOML")
        })?;
        let store = match table.remove("store") {
            Some(Value::String(text)) => bucket_address(&text)?,
            Some(_) => return Err(error!(InvalidInput, "`store` is not a string")),
            None => {
                return Err(error!(
                    InvalidInput,
                    "`store` is missing. It names the bucket the store is in, as `store = \
                     \"gs://<bucket>\"`"
                ));
            }
        };
        if let Some(key) = table.keys().next() {
            return Err(error!(
                InvalidInput,
                "unknown key `{key}`; the settings of a store have only `store`"
            ));
        }
        Ok(Self { store })
    }

    /// The settings of the repository at `repo`, from the settings file in the lock directory
    /// that `locations` names.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) if the repository does not
    /// have a settings file, with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if
    /// the file cannot be read, and otherwise as [`Settings::parse`] does. The message for a
    /// missing file names the environment variable of the names that `locations` carry, as the
    /// other way to say which store to use.
    pub fn load(repo: &Path, locations: &Locations) -> Result<Self> {
        let shown = Self::path(locations);
        let text = match fs::read_to_string(repo.join(&shown)) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(error!(
                    NotFound,
                    source = e,
                    "there is no {shown}, which names the store. Write it, as `store = \
                     \"gs://<bucket>\"`, or set {}",
                    locations.names().store_env()
                ));
            }
            Err(e) => return Err(error!(Unavailable, source = e, "reading {shown}")),
        };
        Self::parse(&text).in_context(|| format!("reading {shown}"))
    }
}

/// Reads the `store` of the settings, which must be the address of a bucket.
fn bucket_address(text: &str) -> Result<BucketAddress> {
    match BucketAddress::parse(text) {
        Some(Ok(address)) => Ok(address),
        Some(Err(e)) => Err(error!(InvalidInput, source = e, "`store` is {text:?}")),
        None => Err(error!(
            InvalidInput,
            "`store` is {text:?}, which is not the address of a bucket, such as `gs://<bucket>` \
             or `gs://<bucket>/<root>`"
        )),
    }
}

#[cfg(test)]
mod test {
    use anyhow::{Context, Result};
    use chonkstore_storage::BucketAddress;

    use super::Settings;
    use crate::ErrorKind;
    use crate::model::{Locations, Names};

    #[test]
    fn the_settings_name_the_store_by_address() -> Result<()> {
        // Whether anything opens a bucket of the scheme is not the business of the settings.
        for address in [
            "gs://example-bucket",
            "gs://example-bucket/chonks/v1",
            "s4://example-bucket",
        ] {
            let settings = Settings::parse(&format!("# a comment\nstore = \"{address}\"\n"))?;
            let expected = BucketAddress::parse(address).context("not an address")??;
            assert_eq!(settings.store, expected);
        }
        for bad in [
            "",
            "store = \"example-bucket\"\n",
            "store = \"/a/directory\"\n",
            "store = \"GS://example-bucket\"\n",
            "store = \"gs://a\"\n",
            "store = \"gs://example-bucket/root/\"\n",
            "store = 3\n",
            "bucket = \"example-bucket\"\n",
            "store",
        ] {
            assert!(Settings::parse(bad).is_err(), "{bad:?} was read");
        }
        let unknown = Settings::parse("store = \"gs://example-bucket\"\nregion = \"x\"\n");
        assert_eq!(
            unknown.err().map(|error| error.to_string()).as_deref(),
            Some("invalid input: unknown key `region`; the settings of a store have only `store`")
        );
        Ok(())
    }

    #[test]
    fn a_repository_without_settings_says_where_to_write_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let names = Names::new("ourtool chonk", "OURTOOL_STORE")?;
        let locations = Locations::new("data/locks", ".chonks")?.with_names(names);
        let error = Settings::load(dir.path(), &locations)
            .err()
            .context("settings were read")?;
        assert_eq!(error.kind(), ErrorKind::NotFound);
        let message = error.to_string();
        assert!(message.contains("data/locks/store.toml"), "{message}");
        assert!(message.ends_with("or set OURTOOL_STORE"), "{message}");
        Ok(())
    }
}
