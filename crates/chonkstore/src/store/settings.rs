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
//! What opens the store may need to be told more than the address: the endpoint of a server that
//! is not the usual one of its service, a region, an account. Those go in one table, named for
//! the scheme of the address, and are handed to the [`Opener`](super::Opener) of that scheme as
//! [`ProviderSettings`]:
//!
//! ```toml
//! store = "s3://example-bucket"
//!
//! [s3]
//! endpoint = "https://nas.example:9000"
//! ```
//!
//! The file is committed, so it is no place for a password, a key or a token. An opener takes
//! those from where the machine keeps secrets, or signs a person in.
//!
//! A person who is trying something out sets an environment variable to work somewhere else:
//! the one the [`Names`](crate::Names) of the program name, which is `CHONKSTORE_STORE` for the
//! `chonkstore` command. [`Openers::open`](super::Openers::open) reads both.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use chonkstore_storage::{BucketAddress, Scheme};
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
/// assert!(settings.provider.is_empty());
/// # Ok::<(), chonkstore::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The bucket the store is in, and the root in it when the store is not at the top. Its
    /// scheme says which storage service the bucket is in, and may be one that nothing in the
    /// program opens: [`Openers`](super::Openers) reports that when the store is opened.
    pub store: BucketAddress,
    /// What the table named for the scheme of `store` says, for whatever opens the store. It is
    /// empty when the file does not have that table.
    pub provider: ProviderSettings,
}

/// The settings of a store that are for whatever opens it, such as the endpoint of its server:
/// the keys of the table of the settings file that is named for the scheme of the address, with
/// the text each is set to.
///
/// An [`Opener`](super::Opener) is handed them when it opens the store, and takes each key it
/// knows with [`ProviderSettings::take`]. A key that is still there when the opener is done is
/// one that nothing reads, and [`Openers`](super::Openers) refuses to open the store for it, so
/// that a setting without an effect, a misspelt one say, is reported.
///
/// The settings file is committed, so these are never secrets.
///
/// # Examples
///
/// ```
/// use chonkstore::Settings;
///
/// let text = "store = \"s3://example-bucket\"\n[s3]\nendpoint = \"https://nas.example:9000\"\n";
/// let mut settings = Settings::parse(text)?.provider;
/// assert_eq!(settings.take("endpoint").as_deref(), Some("https://nas.example:9000"));
/// assert_eq!(settings.take("region"), None);
/// assert!(settings.is_empty());
/// # Ok::<(), chonkstore::Error>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderSettings {
    /// The text each key is set to, less the keys that were taken.
    values: BTreeMap<String, String>,
}

impl ProviderSettings {
    /// No settings, which is what a store has when nothing but its address is known, as when an
    /// environment variable names it.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Takes the text that `key` is set to, or gives `None` when the settings do not have the
    /// key. A key that was taken is not there to take again.
    pub fn take(&mut self, key: &str) -> Option<String> {
        self.values.remove(key)
    }

    /// Whether no key is left: there were none, or every one was taken.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The keys that are left, in the order of their names.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.values.keys().map(String::as_str)
    }

    /// Reads the settings from `table`, the table of the settings file named for `scheme`.
    fn from_table(scheme: &Scheme, table: Table) -> Result<Self> {
        let text = |(key, value): (String, Value)| match value {
            Value::String(text) => Ok((key, text)),
            _ => Err(error!(
                InvalidInput,
                "`{key}` in `[{scheme}]` is not a string"
            )),
        };
        Ok(Self {
            values: table.into_iter().map(text).collect::<Result<_>>()?,
        })
    }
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
    /// TOML, if `store` is missing or is not the address of a bucket, or if the table named for
    /// the scheme of the address is not a table of strings.
    ///
    /// It fails the same way if the file has any other key, so that a setting without an effect
    /// is reported. The keys inside the table belong to whatever opens the store, which is not
    /// known here, so a key there that nothing reads is reported when the store is opened.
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
        let scheme = &store.scheme;
        let provider = match table.remove(scheme.as_str()) {
            Some(Value::Table(table)) => ProviderSettings::from_table(scheme, table)?,
            Some(_) => return Err(error!(InvalidInput, "`{scheme}` is not a table")),
            None => ProviderSettings::none(),
        };
        if let Some(key) = table.keys().next() {
            return Err(error!(
                InvalidInput,
                "unknown key `{key}`; the settings of a store have only `store`, and the table \
                 `[{scheme}]` for what opens a `{scheme}://` store"
            ));
        }
        Ok(Self { store, provider })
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
            "store = \"gs:// a\"\n",
            "store = \"gs://example-bucket/root/\"\n",
            "store = 3\n",
            "bucket = \"example-bucket\"\n",
            "store",
        ] {
            assert!(Settings::parse(bad).is_err(), "{bad:?} was read");
        }
        Ok(())
    }

    /// The table named for the scheme of the address is for whatever opens the store. Every
    /// other key is one that nothing reads, a table for another scheme among them.
    #[test]
    fn the_settings_keep_one_table_for_what_opens_the_store() -> Result<()> {
        let store = "store = \"s4://nas.example:9000/chonks\"\n";
        let mut provider = Settings::parse(&format!(
            "{store}[s4]\nendpoint = \"https://nas.example\"\nregion = \"home\"\n"
        ))?
        .provider;
        assert_eq!(provider.keys().collect::<Vec<_>>(), ["endpoint", "region"]);
        assert_eq!(provider.take("region").as_deref(), Some("home"));
        assert_eq!(provider.take("region"), None);
        assert_eq!(provider.keys().collect::<Vec<_>>(), ["endpoint"]);
        assert!(Settings::parse(store)?.provider.is_empty());

        let refused = |rest: &str| {
            let error = Settings::parse(&format!("{store}{rest}")).err();
            error.map(|error| error.to_string()).unwrap_or_default()
        };
        let unknown = "invalid input: unknown key `region`; the settings of a store have only \
                       `store`, and the table `[s4]` for what opens a `s4://` store";
        assert_eq!(refused("region = \"x\"\n"), unknown);
        assert_eq!(
            refused("[gs]\nendpoint = \"x\"\n"),
            unknown.replace("`region`", "`gs`")
        );
        assert_eq!(
            refused("s4 = \"x\"\n"),
            "invalid input: `s4` is not a table"
        );
        assert_eq!(
            refused("[s4]\nport = 9000\n"),
            "invalid input: `port` in `[s4]` is not a string"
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
