//! Where a caller keeps its objects: which storage service, where in that service, and the root it
//! works under there.

use std::borrow::Cow;
use std::fmt;

use crate::name::InvalidName;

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
/// [`Scheme::GS`] is the scheme of the provider this crate has, and [`Scheme::LOCAL`] that of
/// the bucket it keeps in a directory for tests. A provider written in another crate makes its
/// own, which the compiler checks when it is a constant:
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

    /// `local`: a bucket kept in a directory of this machine, which [`Local`](crate::Local) is.
    pub const LOCAL: Self = Self(Cow::Borrowed("local"));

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

/// Where in a storage service a bucket is, as the text of an address between `://` and the first
/// slash says: `example-bucket` in `gs://example-bucket/tmp`. It displays as that text.
///
/// What this text means belongs to the service. For most it is the name of a bucket. For another
/// it is a host and a port, as in `sftp://nas.local:22/chonks`, or a container and an account, as
/// in `az://chonks@example`. So the only rules here are the ones an address needs to be read back
/// from its text: a location is not empty, and does not hold a slash, white space or a control
/// character.
///
/// Each [`Provider`](crate::Provider) checks a location by the rules of its own service, in
/// [`Provider::place`](crate::Provider::place), when a [`Bucket`](crate::Bucket) is built.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BucketLocation(String);

impl BucketLocation {
    /// Checks that `text` is a location, as the type describes one.
    ///
    /// # Errors
    ///
    /// When it is not.
    pub fn new(text: &str) -> Result<Self, InvalidName> {
        let fine = !text.is_empty()
            && !text
                .chars()
                .any(|c| c == '/' || c.is_whitespace() || c.is_control());
        if !fine {
            return Err(InvalidName::new(format!(
                "{text:?} does not say where a bucket is: what follows `://` must not be empty, \
                 and must have no white space and no control character before its first slash"
            )));
        }
        Ok(Self(text.to_owned()))
    }

    /// The location as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BucketLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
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
/// as `<scheme>://<location>` or `<scheme>://<location>/<root>`, such as
/// `gs://example-bucket/tmp/run-1`, which is also the text it is read from.
///
/// An address is read without knowing the service: the scheme is any scheme, and the location is
/// any [`BucketLocation`]. Whether the location is one the service can have, such as a name that
/// Google Cloud Storage gives a bucket, is for the provider of the service to say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketAddress {
    /// Which storage service the bucket is in.
    pub scheme: Scheme,
    /// Where in the service the bucket is, which for most services is its name.
    pub location: BucketLocation,
    /// The root the caller works under, or `None` for the top of the bucket.
    pub root: Option<BucketRoot>,
}

impl BucketAddress {
    /// Reads `<scheme>://<location>` or `<scheme>://<location>/<root>`. It gives `None` for text that
    /// does not have `://` in it, such as the path of a directory, which is not the address of a
    /// bucket.
    ///
    /// # Errors
    ///
    /// When the text before `://` is not a [`Scheme`], or what follows it is not a
    /// [`BucketLocation`], or not a root. A scheme that no provider takes is not an error here,
    /// and neither is a location its service cannot have: whoever builds the
    /// [`Bucket`](crate::Bucket) finds those out.
    #[must_use]
    pub fn parse(text: &str) -> Option<Result<Self, InvalidName>> {
        let (scheme, rest) = text.split_once("://")?;
        Some(Self::parse_parts(scheme, rest))
    }

    /// Reads an address from the text before its `://` and the text after it.
    fn parse_parts(scheme: &str, rest: &str) -> Result<Self, InvalidName> {
        let scheme = Scheme::new(scheme)?;
        let (location, root) = match rest.split_once('/') {
            None => (rest, None),
            Some((location, root)) => (location, Some(root)),
        };
        Ok(Self {
            scheme,
            location: BucketLocation::new(location)?,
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
        write!(f, "{}://{}", self.scheme, self.location)?;
        match &self.root {
            Some(root) => write!(f, "/{root}"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod test {
    use super::{BucketAddress, BucketLocation, BucketRoot, Scheme};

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
        let location = BucketLocation::new("example-bucket").unwrap();
        let top = BucketAddress {
            scheme: Scheme::GS,
            location: location.clone(),
            root: None,
        };
        let under = BucketAddress {
            scheme: Scheme::GS,
            location,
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
            "gs:///tmp",
            "gs://example bucket",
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

    /// The parser does not know the rules of any service, so a location is read whether it is the
    /// name of a bucket, a host and a port, or a container and an account.
    #[test]
    fn a_location_of_any_service_is_read() {
        for (text, location, root) in [
            (
                "sftp://nas.local:22/srv/chonks",
                "nas.local:22",
                Some("srv/chonks"),
            ),
            ("az://chonks@example", "chonks@example", None),
            ("gs://Not_A_Google_Name", "Not_A_Google_Name", None),
        ] {
            let address = BucketAddress::parse(text).and_then(Result::ok).unwrap();
            assert_eq!(address.location.as_str(), location);
            assert_eq!(
                address.root.as_ref().map(ToString::to_string).as_deref(),
                root
            );
            assert_eq!(address.to_string(), text);
        }
    }
}
