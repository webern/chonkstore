//! The public error type, sorted by what a caller can do about a failure, and in [`traced`] the
//! error type for private functions.

mod traced;

use std::error::Error as StdError;
use std::fmt;

pub(crate) use traced::{Traced, error};

/// The result returned by public functions in this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why an operation on a bucket failed.
///
/// Decide what to do about an error with [`Error::kind`]. The text the error displays says what
/// happened, in words for a person, and is shown to them as it is. Its wording is not stable. The
/// underlying cause, if there is one, is available from [`source`](StdError::source), and its type
/// is not stable either.
///
/// Errors can be constructed freely. A [`TokenSource`](crate::TokenSource), a
/// [`Transport`](crate::Transport) or a [`Provider`](crate::Provider) written outside this crate
/// reports its failures this way, and so does a test that mocks one:
///
/// ```
/// use chonkstore_storage::{Error, ErrorKind};
///
/// let error = Error::new(ErrorKind::SignInNeeded, "nobody is signed in");
/// assert_eq!(error.kind(), ErrorKind::SignInNeeded);
/// assert_eq!(error.to_string(), "nobody is signed in");
/// ```
#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    message: String,
    source: Option<Box<dyn StdError + Send + Sync>>,
    location: Location,
}

/// A place in the source code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Location {
    /// The path of the file. For code in this crate it is relative to the root of the crate, or to
    /// the root of the workspace when built from there.
    pub file: &'static str,
    /// The line number, starting at 1.
    pub line: u32,
}

/// What the caller of a failed operation can do about it.
///
/// More kinds may be added, so a `match` on one needs an arm for the rest. Treat a kind you do
/// not know as [`ErrorKind::Failed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The bucket does not have an object of that name. Nothing is wrong with the bucket or the
    /// sign-in, so a caller that only asked whether the object is there has its answer.
    NotFound,
    /// There is no sign-in the bucket accepts, and the person has to sign in before anything will
    /// work.
    ///
    /// The provider could not authorize a request, or the bucket refused the authorization even
    /// after the provider renewed it. Sending the same request again without a new sign-in gets
    /// the same answer.
    SignInNeeded,
    /// The bucket knows who is signed in and refuses them, because their account lacks the
    /// permission. Signing in again as the same person does not help: the owner of the bucket has
    /// to grant access, or the person has to sign in as someone else.
    Denied,
    /// The bucket could not be reached, or said to come back later. Nothing is wrong with the
    /// request or the sign-in, so the same request may work later with nothing changed.
    Unavailable,
    /// Anything else, such as an answer from the bucket that this crate does not understand, or a
    /// program that could not be run. There is nothing to do but report it.
    Failed,
}

impl Error {
    /// Creates an error without an underlying cause, located where this is called.
    #[track_caller]
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            source: None,
            location: Location::caller(),
        }
    }

    /// Creates an error that takes over the location of `traced` and has its error as the source.
    pub(crate) fn from_traced(kind: ErrorKind, message: String, traced: Traced) -> Self {
        Self {
            kind,
            message,
            source: Some(traced.error.into()),
            location: traced.location,
        }
    }

    /// Sets the underlying cause, which is then returned by [`source`](StdError::source).
    #[must_use]
    pub fn with_source(mut self, source: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// What the caller can do about the failure.
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// Where in the source code the error began. This is for diagnostics and is not stable.
    #[must_use]
    pub fn location(&self) -> Location {
        self.location
    }
}

impl Location {
    /// The place that called the current `#[track_caller]` function.
    #[track_caller]
    pub(crate) fn caller() -> Self {
        let caller = std::panic::Location::caller();
        let file = caller.file();
        // Cargo compiles dependencies by absolute path, which would show the home directory of
        // whoever built the program.
        let file = file
            .strip_prefix(env!("CARGO_MANIFEST_DIR"))
            .map_or(file, |rest| rest.trim_start_matches(['/', '\\']));
        Self {
            file,
            line: caller.line(),
        }
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.file, self.line)
    }
}

// The text is the message alone, because it is shown to a person as it is. The source is left out
// because error reporters print the whole source chain, and would otherwise print it twice.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn StdError + 'static))
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "not found",
            Self::SignInNeeded => "sign-in needed",
            Self::Denied => "denied",
            Self::Unavailable => "unavailable",
            Self::Failed => "failed",
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::io;

    #[test]
    fn source_returns_the_held_error() {
        let cause = io::Error::new(io::ErrorKind::TimedOut, "timed out");
        let error =
            Error::new(ErrorKind::Unavailable, "cannot reach the bucket").with_source(cause);
        let source = error.source().and_then(|s| s.downcast_ref::<io::Error>());
        assert_eq!(source.map(io::Error::kind), Some(io::ErrorKind::TimedOut));
    }

    #[test]
    fn display_is_the_message_without_the_source() {
        let error = Error::new(ErrorKind::Denied, "refused").with_source("HTTP 403");
        assert_eq!(error.to_string(), "refused");
        assert!(Error::new(ErrorKind::Failed, "oops").source().is_none());
    }

    #[test]
    fn error_is_send_sync_and_static() {
        fn check<T: Send + Sync + 'static>() {}
        check::<Error>();
    }
}
