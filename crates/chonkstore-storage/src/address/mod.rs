//! Where a caller keeps its objects: which storage service, which bucket there, and the root it
//! works under in that bucket.

use std::borrow::Cow;
use std::fmt;

use crate::name::{BucketName, InvalidName};

/// Which storage service an address is in, as the text before `://` says: `gs` in
/// `gs://example-bucket`. It displays as that text.
///
/// A scheme is a lowercase letter followed by lowercase letters, digits, `+`, `-` and `.`, which
/// is how a URL writes one. Any such text is a scheme, whether or not a
/// [`Provider`](crate::Provider) for it exists: an address can be read before anyone has decided
/// what will speak to its service.
///
/// A caller that is given an address as text reads the scheme to choose the provider that speaks
/// to that service. Each provider says which scheme is its own with
/// [`Provider::scheme`](crate::Provider::scheme), and a [`Bucket`](crate::Bucket) refuses an
/// address whose scheme is not that of its provider.
///
/// [`Scheme::GS`] is the scheme of the provider this crate has. A provider written in another
/// crate makes its own, which the compiler checks when it is a constant:
///
/// ```
/// use chonkstore_storage::Scheme;
///
/// const S3: Scheme = Scheme::from_static("s3").expect("`s3` is a scheme");
/// assert_eq!(S3.to_string(), "s3");
/// assert_eq!(Scheme::new("s3"), Ok(S3));
/// assert!(Scheme::new("S3").is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scheme(Cow<'static, str>);

impl Scheme {
    /// `gs`: Google Cloud Storage, which [`GoogleCloudStorage`](crate::GoogleCloudStorage)
    /// speaks to.
    pub const GS: Self = Self(Cow::Borrowed("gs"));

    /// Checks that `text` is a scheme, as the type describes one. This is for text that is read
    /// when the program runs, such as the start of an address.
    ///
    /// # Errors
    ///
    /// When it is not.
    pub fn new(text: &str) -> Result<Self, InvalidName> {
        if !well_formed(text.as_bytes()) {
            return Err(InvalidName::new(format!(
                "`{text}://` cannot start the address of a bucket: what is before `://` says \
                 which storage service the bucket is in, as `gs` does, and must be a lowercase \
                 letter followed by lowercase letters, digits, `+`, `-` and `.`"
            )));
        }
        Ok(Self(Cow::Owned(text.to_owned())))
    }

    /// The scheme whose text is `text`, or `None` when `text` is not a scheme, as the type
    /// describes one. This is for a scheme that is written in the source code, and it can make a
    /// constant, as the example of the type does.
    #[must_use]
    pub const fn from_static(text: &'static str) -> Option<Self> {
        if well_formed(text.as_bytes()) {
            Some(Self(Cow::Borrowed(text)))
        } else {
            None
        }
    }

    /// The scheme as an address writes it, without the `://`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether `text` is a lowercase letter followed by lowercase letters, digits, `+`, `-` and `.`.
const fn well_formed(text: &[u8]) -> bool {
    let [first, rest @ ..] = text else {
        return false;
    };
    let mut fine = first.is_ascii_lowercase();
    let mut rest = rest;
    while let [byte, after @ ..] = rest {
        fine = fine
            && (byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'+' | b'-' | b'.'));
        rest = after;
    }
    fine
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
    /// When the text before `://` is not a [`Scheme`], or what follows it is not the name of a
    /// bucket, or not a root. A scheme that no provider takes is not an error here: whoever builds
    /// the [`Bucket`](crate::Bucket) finds that out.
    #[must_use]
    pub fn parse(text: &str) -> Option<Result<Self, InvalidName>> {
        let (scheme, rest) = text.split_once("://")?;
        Some(Self::parse_parts(scheme, rest))
    }

    /// Reads an address from the text before its `://` and the text after it.
    fn parse_parts(scheme: &str, rest: &str) -> Result<Self, InvalidName> {
        let scheme = Scheme::new(scheme)?;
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
            scheme: Scheme::GS,
            bucket: bucket.clone(),
            root: None,
        };
        let under = BucketAddress {
            scheme: Scheme::GS,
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
            "GS://example-bucket",
            "://example-bucket",
            "3d://example-bucket",
            "g s://example-bucket",
        ] {
            assert!(
                BucketAddress::parse(bad).is_some_and(|parsed| parsed.is_err()),
                "{bad:?} was accepted"
            );
        }
    }

    /// The parser does not know which services have a provider, so any scheme is read.
    #[test]
    fn an_address_of_any_scheme_is_read() {
        let address = BucketAddress::parse("made-up+v2://example-bucket/tmp")
            .and_then(Result::ok)
            .unwrap();
        assert_eq!(address.scheme.as_str(), "made-up+v2");
        assert_eq!(address.to_string(), "made-up+v2://example-bucket/tmp");
        assert_eq!(Scheme::new("gs"), Ok(Scheme::GS));
        assert_eq!(Scheme::from_static("Gs"), None);
    }
}
