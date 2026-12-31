//! Where a caller keeps its objects: which storage service, which bucket there, and the root it
//! works under in that bucket.

use std::fmt;

use crate::name::{BucketName, InvalidName};

/// Which storage service an address is in, as the text before `://` says: `gs` in
/// `gs://example-bucket`.
///
/// A caller that is given an address as text reads the scheme to choose the
/// [`Provider`](crate::Provider) that speaks to that service. Each provider says which scheme is
/// its own with [`Provider::scheme`](crate::Provider::scheme).
///
/// A new service is added here as a variant, with its text in [`Scheme::as_str`] and its entry
/// in the list that [`BucketAddress::parse`] reads from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scheme {
    /// `gs`: Google Cloud Storage, which
    /// [`GoogleCloudStorage`](crate::GoogleCloudStorage) speaks to.
    Gs,
}

impl Scheme {
    /// Every scheme, which is what an address is read against.
    const ALL: [Self; 1] = [Self::Gs];

    /// The scheme as an address writes it, without the `://`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gs => "gs",
        }
    }
}

impl fmt::Display for Scheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A prefix that everything a caller does in a bucket is kept under, such as `tmp/run-1`. It
/// displays as that text.
///
/// It is made of parts between slashes, each of letters, digits, `-`, `_` and `.`, with no part
/// that is `.` or `..`, and it does not start or end with a slash. So the names under it are
/// exactly the names that start with it and a slash, and a shell or a command-line tool takes it
/// as plain text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketRoot(String);

impl BucketRoot {
    /// Checks that `text` is a root, as the type describes one.
    ///
    /// # Errors
    ///
    /// When it is not.
    pub fn new(text: &str) -> Result<Self, InvalidName> {
        let fine = text.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        });
        if !fine {
            return Err(InvalidName::new(format!(
                "{text:?} is not a root in a bucket: it must be parts between slashes, each of \
                 letters, digits, `-`, `_` and `.`, with no empty part, no part that is `.` or \
                 `..`, and no slash at either end"
            )));
        }
        Ok(Self(text.to_owned()))
    }
}

impl fmt::Display for BucketRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A bucket in a storage service, and the root in it when the caller works under one. It displays
/// as `<scheme>://<bucket>` or `<scheme>://<bucket>/<root>`, such as
/// `gs://example-bucket/tmp/run-1`, which is also the text it is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketAddress {
    /// Which storage service the bucket is in.
    pub scheme: Scheme,
    /// The bucket.
    pub bucket: BucketName,
    /// The root the caller works under, or `None` for the top of the bucket.
    pub root: Option<BucketRoot>,
}

impl BucketAddress {
    /// Reads `<scheme>://<bucket>` or `<scheme>://<bucket>/<root>`. It gives `None` for text that
    /// does not have `://` in it, such as the path of a directory, which is not the address of a
    /// bucket.
    ///
    /// # Errors
    ///
    /// When the scheme is not one of [`Scheme`], or what follows it is not the name of a bucket,
    /// or not a root.
    #[must_use]
    pub fn parse(text: &str) -> Option<Result<Self, InvalidName>> {
        let (scheme, rest) = text.split_once("://")?;
        Some(Self::parse_parts(scheme, rest))
    }

    /// Reads an address from the text before its `://` and the text after it.
    fn parse_parts(scheme: &str, rest: &str) -> Result<Self, InvalidName> {
        let known = Scheme::ALL
            .into_iter()
            .find(|known| known.as_str() == scheme);
        let scheme = known.ok_or_else(|| {
            let all = Scheme::ALL.map(|known| format!("`{known}://`")).join(", ");
            InvalidName::new(format!(
                "`{scheme}://` is not a kind of bucket address this program knows. It knows {all}"
            ))
        })?;
        let (bucket, root) = match rest.split_once('/') {
            None => (rest, None),
            Some((bucket, root)) => (bucket, Some(root)),
        };
        Ok(Self {
            scheme,
            bucket: BucketName::new(bucket)?,
            root: root.map(BucketRoot::new).transpose()?,
        })
    }

    /// The whole name in the bucket of what is called `name` under the root. `name` can also be
    /// the start of a name, as a listing takes.
    #[must_use]
    pub fn full_name(&self, name: &str) -> String {
        match &self.root {
            Some(root) => format!("{root}/{name}"),
            None => name.to_owned(),
        }
    }

    /// What the object whose whole name is `full` is called under the root, or `None` when it is
    /// not under the root. It undoes [`BucketAddress::full_name`].
    pub(crate) fn name_under<'a>(&self, full: &'a str) -> Option<&'a str> {
        match &self.root {
            Some(root) => full.strip_prefix(root.0.as_str())?.strip_prefix('/'),
            None => Some(full),
        }
    }
}

impl fmt::Display for BucketAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme, self.bucket)?;
        match &self.root {
            Some(root) => write!(f, "/{root}"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod test {
    use super::{BucketAddress, BucketRoot, Scheme};
    use crate::name::BucketName;

    #[test]
    fn roots() {
        for good in ["tmp", "tmp/run-1", "tmp/test-17/a_B.c"] {
            assert_eq!(
                BucketRoot::new(good).map(|root| root.to_string()),
                Ok(good.to_owned())
            );
        }
        for bad in [
            "", "/tmp", "tmp/", "tmp//a", "tmp/../x", "..", "./tmp", "tmp/\\x", "tmp/a b", "tmp/*",
            "tmp/$x",
        ] {
            assert!(BucketRoot::new(bad).is_err(), "{bad:?} was accepted");
        }
    }

    /// What is read as an address displays as the text it was read from.
    #[test]
    fn addresses() {
        let bucket = BucketName::new("example-bucket").unwrap();
        let top = BucketAddress {
            scheme: Scheme::Gs,
            bucket: bucket.clone(),
            root: None,
        };
        let under = BucketAddress {
            scheme: Scheme::Gs,
            bucket,
            root: Some(BucketRoot::new("tmp/run-1").unwrap()),
        };
        for (text, address) in [
            ("gs://example-bucket", top),
            ("gs://example-bucket/tmp/run-1", under),
        ] {
            assert_eq!(address.to_string(), text);
            assert_eq!(BucketAddress::parse(text), Some(Ok(address)));
        }
        assert_eq!(BucketAddress::parse("/some/dir"), None);
        assert_eq!(BucketAddress::parse("some/dir"), None);
        for bad in [
            "gs://",
            "gs://Example",
            "gs://example-bucket/",
            "gs://example-bucket/a/../b",
            "ftp://example-bucket",
            "GS://example-bucket",
        ] {
            assert!(
                BucketAddress::parse(bad).is_some_and(|parsed| parsed.is_err()),
                "{bad:?} was accepted"
            );
        }
    }

    /// An address of a service that is not known says which ones are.
    #[test]
    fn an_unknown_scheme_names_the_known_ones() {
        let message = BucketAddress::parse("ftp://example-bucket")
            .and_then(Result::err)
            .map(|error| error.to_string());
        assert_eq!(
            message.as_deref(),
            Some("`ftp://` is not a kind of bucket address this program knows. It knows `gs://`")
        );
    }
}
