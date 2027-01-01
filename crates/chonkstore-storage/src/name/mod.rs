//! The names of the objects in a bucket, checked when they are made, and why some text is not a
//! name.

use std::fmt;

/// Why some text is not the name it was meant to be, in words for a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidName(String);

impl InvalidName {
    /// An error whose text is `message`, which says what is wrong with the name.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for InvalidName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidName {}

/// The longest name an object is given, in bytes.
const LONGEST_OBJECT_NAME: usize = 1024;

/// The whole name of an object in a bucket, such as `scans/2026/page-1.png`. It displays as that
/// text.
///
/// A bucket does not have directories: the `/` is part of the name. A name here is still made of
/// parts between slashes, with no empty part, no part that is `.` or `..`, and no control
/// character, and is at most 1024 bytes long. So it does not start or end with a slash, and it
/// means the same thing as a URL path, as a local path, and to a command-line tool.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectName(String);

impl ObjectName {
    /// Checks that `text` is an object name, as the type describes one.
    ///
    /// # Errors
    ///
    /// When it is not.
    pub fn new(text: &str) -> Result<Self, InvalidName> {
        let parts_are_fine = text.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.chars().any(char::is_control)
        });
        if !parts_are_fine || text.len() > LONGEST_OBJECT_NAME {
            return Err(InvalidName(format!(
                "{text:?} is not an object name: it must have no empty part between slashes, no \
                 part that is `.` or `..`, no control character, and at most \
                 {LONGEST_OBJECT_NAME} bytes"
            )));
        }
        Ok(Self(text.to_owned()))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ObjectName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod test {
    use super::ObjectName;

    #[test]
    fn object_names() {
        for good in [
            "a",
            "objects/sha256/4a/4a7e",
            "scans/2026/page 1 (final).png",
            "tmp/run-1/x",
            ".hidden/...",
        ] {
            assert_eq!(
                ObjectName::new(good).map(|name| name.to_string()),
                Ok(good.to_owned())
            );
        }
        let long = "a".repeat(1025);
        for bad in [
            "",
            "/a",
            "a/",
            "a//b",
            "a/../b",
            "..",
            "./a",
            "a\nb",
            long.as_str(),
        ] {
            assert!(ObjectName::new(bad).is_err(), "{bad:?} was accepted");
        }
        assert!(ObjectName::new(&"a".repeat(1024)).is_ok());
    }
}
