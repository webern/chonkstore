//! Google Cloud Storage: its [`Provider`], and where its access tokens come from.
//!
//! [`GoogleCloudStorage`] speaks the XML API of Cloud Storage, and proves who is asking with an
//! access token from a [`TokenSource`]. [`Gcloud`] is the token source that asks the Google Cloud
//! CLI. `SignIn`, which the cargo feature `https` adds, is the one that signs a person in to Google
//! from an app.

mod bucket_name;
mod gcloud;
#[cfg(feature = "https")]
mod sign_in;
mod xml;

pub use self::bucket_name::BucketName;
pub use self::gcloud::Gcloud;
#[cfg(feature = "https")]
pub use self::sign_in::{ClientId, Keep, SignIn, SignInRequest};
use self::xml::{list_url, object_url, parse_page};
use crate::address::{BucketLocation, Scheme};
use crate::check::{Algorithm, Digest, UploadCheck};
use crate::error::{Error, ErrorKind, Result, error};
use crate::provider::{Operation, Page, Provider, Uploaded};
use crate::token::{TokenSource, Tokens};
use crate::transport::{Action, Answer, Header, Request};

/// Google Cloud Storage, reached with access tokens from `T`. Its addresses are
/// `gs://<bucket>`, where the bucket is a [`BucketName`].
///
/// It keeps the token its source gives and reuses it until five minutes before the token
/// expires. The requests of one run all carry the same token. When Cloud Storage answers 401, as
/// it does once a token has expired, the token is dropped and the source is asked for a new one.
///
/// An upload is sent with `x-goog-if-generation-match: 0`, which has Cloud Storage store the
/// bytes only when no object has that name and answer 412 otherwise, and with the CRC-32C of the
/// bytes in `x-goog-hash`, which has it refuse bytes that do not match.
pub struct GoogleCloudStorage<T> {
    pub(crate) tokens: Tokens<T>,
}

impl<T: TokenSource> GoogleCloudStorage<T> {
    /// Cloud Storage as the person that `source` gives tokens for. The source is not asked for
    /// one until the first request.
    pub fn new(source: T) -> Self {
        Self {
            tokens: Tokens::new(source),
        }
    }
}

impl<T: TokenSource> Provider for GoogleCloudStorage<T> {
    type Place = BucketName;

    fn scheme(&self) -> Scheme {
        Scheme::GS
    }

    fn place(&self, location: &BucketLocation) -> Result<BucketName> {
        BucketName::new(location.as_str()).map_err(|e| Error::new(ErrorKind::Failed, e.to_string()))
    }

    fn requests(&self, bucket: &BucketName, operations: &[Operation]) -> Result<Vec<Request>> {
        let token = self.tokens.current()?;
        operations
            .iter()
            .map(|operation| request(bucket, operation, &token))
            .collect()
    }

    fn upload_check(&self) -> UploadCheck {
        UploadCheck::Computed(Algorithm::CRC32C)
    }

    fn unauthorized(&self, answer: &Answer) -> bool {
        answer.status == 401
    }

    fn renew(&self) -> Result<()> {
        self.tokens.renewed().map(drop)
    }

    fn exists(&self, answer: &Answer) -> Result<bool> {
        match answer.status {
            200 => Ok(true),
            404 => Ok(false),
            status => Err(failure(status)),
        }
    }

    fn downloaded(&self, answer: &Answer) -> Result<()> {
        match answer.status {
            200 => Ok(()),
            status => Err(failure(status)),
        }
    }

    fn uploaded(&self, answer: &Answer) -> Result<Uploaded> {
        match answer.status {
            200 => Ok(Uploaded::Created),
            412 => Ok(Uploaded::AlreadyPresent),
            status => Err(failure(status)),
        }
    }

    fn listed(&self, answer: &Answer) -> Result<()> {
        self.downloaded(answer)
    }

    fn page(&self, body: &str) -> Result<Page> {
        parse_page(body).map_err(|e| {
            error!(
                Failed,
                source = e,
                "what Cloud Storage answered is not a page of a listing"
            )
        })
    }
}

/// The request that asks Cloud Storage for `operation` in `bucket`, as whoever `token` belongs
/// to.
///
/// # Errors
///
/// When `operation` is an upload that does not carry the CRC-32C of its bytes.
fn request(bucket: &BucketName, operation: &Operation, token: &str) -> Result<Request> {
    let mut headers = vec![Header {
        name: "Authorization",
        value: format!("Bearer {token}"),
    }];
    let (url, action) = match operation {
        Operation::Exists { name } => (object_url(bucket, name), Action::Head),
        Operation::Download { name, into } => {
            (object_url(bucket, name), Action::Get { into: into.clone() })
        }
        Operation::Upload { name, from, check } => {
            headers.extend(upload_headers(check.as_ref())?);
            (object_url(bucket, name), Action::Put { from: from.clone() })
        }
        Operation::List {
            prefix,
            after,
            into,
        } => (
            list_url(bucket, prefix, after.as_ref()),
            Action::Get { into: into.clone() },
        ),
    };
    Ok(Request {
        url,
        headers,
        action,
    })
}

/// The headers that make a `PUT` an upload that does not overwrite, of bytes that have the
/// CRC-32C `check`.
///
/// # Errors
///
/// When `check` is not a CRC-32C, which is the checksum [`GoogleCloudStorage`] asks for.
fn upload_headers(check: Option<&Digest>) -> Result<[Header; 2]> {
    let crc32c = check
        .filter(|digest| digest.algorithm() == Algorithm::CRC32C.name())
        .ok_or_else(|| {
            error!(
                Failed,
                "an upload to Cloud Storage has to carry the CRC-32C of its bytes"
            )
        })?;
    Ok([
        // Cloud Storage stores the bytes only when the object does not have a generation yet,
        // which is to say when it does not exist.
        Header {
            name: "x-goog-if-generation-match",
            value: "0".to_owned(),
        },
        Header {
            name: "x-goog-hash",
            value: format!("crc32c={}", crc32c.to_base64()),
        },
    ])
}

/// The error for a status that is not one the operation succeeds with.
///
/// A 401 is not read here as a lost sign-in. A [`Bucket`](crate::Bucket) asks
/// [`Provider::unauthorized`] about a status first, and has the token renewed.
fn failure(status: u16) -> Error {
    let (kind, message) = match status {
        403 => (
            ErrorKind::Denied,
            "the bucket refused: the signed-in account lacks permission".to_owned(),
        ),
        404 => (
            ErrorKind::NotFound,
            "the bucket has no object of that name".to_owned(),
        ),
        // A request that timed out, too many requests, or a fault on the side of Google.
        408 | 429 | 500..=599 => (ErrorKind::Unavailable, format!("HTTP {status}")),
        _ => (ErrorKind::Failed, format!("HTTP {status}")),
    };
    Error::new(kind, message)
}
