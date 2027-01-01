//! Reads and adds objects in a bucket of a cloud storage service.
//!
//! A [`Bucket`] asks whether objects are there, downloads them to files, adds files as new
//! objects, and lists names by prefix. It never overwrites or deletes. Object names are whatever
//! the caller makes them: this crate knows nothing of how a caller lays out its part of the
//! bucket. A [`BucketAddress`] says which service and where in it the bucket is, and can name a
//! root that everything the caller does is kept under.
//!
//! A bucket is built from two things its caller chooses:
//!
//! - a [`Provider`], which knows the API of one storage service: the request that asks for each
//!   operation, how a request proves who is asking, and what each answer means.
//!   [`GoogleCloudStorage`] is the one this crate has, for addresses that start with `gs://`.
//! - a [`Transport`], which sends HTTP requests and knows nothing of any storage service.
//!   [`Curl`] runs the `curl` program. `Https`, which the cargo feature `https` adds, sends them
//!   from Rust.
//!
//! A provider whose service takes an access token is in turn built from a [`TokenSource`], which
//! signs in. [`Gcloud`] asks the Google Cloud CLI. `SignIn`, which the cargo feature `https` adds,
//! signs a person in to Google from an app.
//!
//! An app on a phone cannot run a program. It signs in with `SignIn` and sends with `Https`.
//! Everything else is the same there: the requests, the renewing of a sign-in the bucket refuses,
//! and what each answer means.
//!
//! So a program reads an address, chooses the provider by the [`Scheme`] of the address, and has
//! a bucket:
//!
//! ```
//! use chonkstore_storage::{Bucket, BucketAddress, Curl, Gcloud, GoogleCloudStorage, Scheme};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let address = BucketAddress::parse("gs://example-bucket/tmp/run-1").ok_or("not a bucket")??;
//! let bucket = if address.scheme == Scheme::GS {
//!     Bucket::new(address, GoogleCloudStorage::new(Gcloud), Curl)?
//! } else {
//!     return Err(format!("nothing here speaks to `{}://`", address.scheme).into());
//! };
//! assert_eq!(bucket.address().to_string(), "gs://example-bucket/tmp/run-1");
//! # Ok(())
//! # }
//! ```
//!
//! A caller that should not know how its bucket is reached is written against [`Objects`], the
//! trait of what a bucket does. A [`Bucket`] is one, and a storage service whose operations are
//! not one HTTP request each implements the trait itself, without a [`Provider`] or a
//! [`Transport`].
//!
//! [`Local`] is such an [`Objects`], and it is for tests. It keeps a bucket in a directory of
//! this machine, at an address that starts with `local://`, and does not need a network or a
//! sign-in. It verifies the checksum of each upload and lists in pages, as a storage service does, so a
//! program that is written against [`Objects`] is tested against it in a temp directory:
//!
//! ```
//! use chonkstore_storage::{BucketAddress, Local, Objects, PageRequest};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let dir = tempfile::tempdir()?;
//! let address = BucketAddress::parse("local://example-bucket/tmp/run-1").ok_or("not a bucket")??;
//! let bucket = Local::new(address, dir.path())?;
//! let everything = PageRequest { prefix: String::new(), after: None };
//! let pages = bucket.list_pages(&[everything])?;
//! assert!(matches!(pages.as_slice(), [Ok(page)] if page.objects.is_empty()));
//! # Ok(())
//! # }
//! ```
//!
//! A scheme is any text of the right shape, so a provider written in another crate brings a
//! scheme of its own, and an address of that scheme is read as any other is. What follows the
//! scheme, the [`BucketLocation`], is checked by the provider, so each service has its own rules
//! for it: the names Google Cloud Storage gives buckets are the rules of [`GoogleCloudStorage`],
//! and a provider that is reached at a host and a port takes those.
//!
//! Every failure is an [`Error`], whose [`ErrorKind`] says what the caller can do about it.

#![cfg_attr(test, expect(clippy::disallowed_macros, reason = "tests assert"))]

mod address;
mod bucket;
mod check;
mod crc32c;
mod error;
mod google;
mod local;
mod name;
mod objects;
mod provider;
mod token;
mod transport;

pub use self::address::{BucketAddress, BucketLocation, BucketRoot, Scheme};
pub use self::bucket::{Bucket, Download, PageRequest, RUN, Upload};
pub use self::check::{Algorithm, CheckHasher, Digest, UploadCheck};
pub use self::crc32c::{Crc32c, Crc32cHasher};
pub use self::error::{Error, ErrorKind, Location, Result};
pub use self::google::{BucketName, Gcloud, GoogleCloudStorage};
#[cfg(feature = "https")]
pub use self::google::{ClientId, Keep, SignIn, SignInRequest};
pub use self::local::Local;
pub use self::name::{InvalidName, ObjectName};
pub use self::objects::Objects;
pub use self::provider::{Listed, Operation, Page, PageToken, Provider, Uploaded};
pub use self::token::{Token, TokenSource};
#[cfg(feature = "https")]
pub use self::transport::Https;
pub use self::transport::{Action, Answer, Curl, Header, Request, Transport};
