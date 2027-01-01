//! The transport: what sends HTTP requests and says how each was answered.

mod curl;
#[cfg(feature = "https")]
mod form;
#[cfg(feature = "https")]
pub(crate) mod https;

use std::path::PathBuf;

pub use self::curl::Curl;
#[cfg(feature = "https")]
pub(crate) use self::form::Form;
#[cfg(feature = "https")]
pub use self::https::Https;
use crate::error::Result;

/// One HTTP request to send.
///
/// It has no `Debug`, because its headers can hold a secret such as an access token, which must
/// not reach a log.
#[derive(Clone)]
pub struct Request {
    /// The whole URL, with whatever it needs escaped already.
    pub url: String,
    /// The headers to send, in this order. The transport adds what HTTP itself needs, such as
    /// `Host` and `Content-Length`.
    pub headers: Vec<Header>,
    /// The method, and where the body comes from or goes to.
    pub action: Action,
}

/// One header of a [`Request`], sent as `<name>: <value>`.
#[derive(Clone)]
pub struct Header {
    /// The name of the header, such as `Authorization`.
    pub name: &'static str,
    /// The value of the header, which can be a secret.
    pub value: String,
}

/// The method of a [`Request`], and where its body comes from or goes to.
///
/// More actions may be added, so a `match` on one needs an arm for the rest. A transport that
/// meets an action it does not know answers that request with an error.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Action {
    /// `HEAD`. The answer does not have a body.
    Head,
    /// `GET`, with the body of the answer written to a file.
    Get {
        /// The file the body is written to, replacing what is there. The body is written whatever
        /// the status, so after a 404 the file holds an error page.
        into: PathBuf,
    },
    /// `PUT`, with the bytes of a file as the body. The body of the answer is dropped.
    Put {
        /// The file whose bytes are sent.
        from: PathBuf,
    },
}

/// How a [`Request`] was answered: the HTTP status, whatever it is.
///
/// More of the answer may be added, such as its headers. So a transport makes one with
/// [`Answer::new`], and a pattern that takes one apart ends with `..`.
///
/// ```
/// use chonkstore_storage::Answer;
///
/// let answer = Answer::new(404);
/// assert_eq!(answer.status, 404);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Answer {
    /// The HTTP status, such as 200 or 404.
    pub status: u16,
}

impl Answer {
    /// An answer with the HTTP status `status`.
    #[must_use]
    pub fn new(status: u16) -> Self {
        Self { status }
    }
}

/// Sends HTTP requests, as [`Curl`] does with the `curl` program.
///
/// A [`Provider`](crate::Provider) decides what to ask and what an answer means. A transport only
/// sends, and knows nothing about any storage service.
pub trait Transport {
    /// Sends every request, in any order or all at once, and gives one answer per request, in
    /// the order of `requests`.
    ///
    /// An answer is an [`Answer`] when a status came, whatever it is: a 404 or a 500 is `Ok`. It
    /// is an error when no status came, of the kind
    /// [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) when the network is why.
    ///
    /// A transport may send a request again when the first try got no answer. The requests of a
    /// [`Bucket`](crate::Bucket) are safe to repeat: an upload that did arrive the first time is
    /// refused the second, because the object is there by then, and the bucket reads that as the
    /// object being there already.
    ///
    /// # Errors
    ///
    /// When the batch could not be sent, as when the program that sends cannot be run.
    fn send(&self, requests: &[Request]) -> Result<Vec<Result<Answer>>>;
}

/// A boxed transport is one too, so that a caller can choose its transport when it runs.
impl<X: Transport + ?Sized> Transport for Box<X> {
    fn send(&self, requests: &[Request]) -> Result<Vec<Result<Answer>>> {
        (**self).send(requests)
    }
}
