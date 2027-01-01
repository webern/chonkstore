//! The name of a bucket in Google Cloud Storage, checked when it is made.

use std::fmt;

use crate::name::InvalidName;

/// The name of a bucket in Google Cloud Storage: 3 to 63 lowercase letters, digits, `-`, `_` and
/// `.`, starting and ending with a letter or digit. It displays as the bare name, with no scheme
/// such as `gs://`.
///
/// It is what [`GoogleCloudStorage`](crate::GoogleCloudStorage) makes of the
/// [`BucketLocation`](crate::BucketLocation) of a `gs://` address. The rules are those of Cloud
/// Storage, and another service checks its locations by its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BucketName(String);

impl BucketName {
    /// Checks that `text` is a bucket name, as the type describes one.
    ///
    /// # Errors
    ///
    /// When it is not.
    pub fn new(text: &str) -> Result<Self, InvalidName> {
        let allowed = text.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
        });
        let ends = |byte: Option<u8>| byte.is_some_and(|byte| byte.is_ascii_alphanumeric());
        if !(3..=63).contains(&text.len())
            || !allowed
            || !ends(text.bytes().next())
            || !ends(text.bytes().last())
        {
            return Err(InvalidName::new(format!("{text:?} is not a bucket name")));
        }
        Ok(Self(text.to_owned()))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BucketName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod test {
    use super::BucketName;

    #[test]
    fn bucket_names() {
        for good in ["example-bucket", "abc", "a.b_c-9"] {
            assert_eq!(
                BucketName::new(good).map(|name| name.to_string()),
                Ok(good.to_owned())
            );
        }
        for bad in [
            "Example",
            "-example",
            "example-",
            "a b c",
            "example/x",
            "ab",
            "",
        ] {
            assert!(BucketName::new(bad).is_err(), "{bad:?} was accepted");
        }
        let message = BucketName::new("a").err().map(|error| error.to_string());
        assert_eq!(message.as_deref(), Some("\"a\" is not a bucket name"));
    }
}
