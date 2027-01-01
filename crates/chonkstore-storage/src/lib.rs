//! Reads and adds objects in a bucket of a cloud storage service.
//!
//! A [`Bucket`] asks whether objects are there, downloads them to files, adds files as new
//! objects, and lists names by prefix. It never overwrites or deletes. Object names are whatever
//! the caller makes them: this crate knows nothing of how a caller lays out its part of the
//! bucket. A [`BucketAddress`] says which service and which bucket, and can name a root that
//! everything the caller does is kept under.
//!
//! A bucket is built from two things its caller chooses:
//!
//! - a [`Provider`], which knows the API of one storage service: the request that asks for each
//!   operation, how a request proves who is asking, and what each answer means.
//!   [`GoogleCloudStorage`] is the one this crate has, for addresses that start with `gs://`.
//! - a [`Transport`], which sends HTTP requests and knows nothing of any storage service.
//!   [`Curl`] runs the `curl` program.
//!
//! A provider whose service takes an access token is in turn built from a [`TokenSource`], which
//! signs in. [`Gcloud`] asks the Google Cloud CLI.
//!
//! So a program reads an address, chooses the provider by the [`Scheme`] of the address, and has
//! a bucket:
//!
//! ```
//! use chonkstore_storage::{Bucket, BucketAddress, Curl, Gcloud, GoogleCloudStorage, Scheme};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let address = BucketAddress::parse("gs://example-bucket/tmp/run-1").ok_or("not a bucket")??;
//! let bucket = match address.scheme {
//!     Scheme::Gs => Bucket::new(address, GoogleCloudStorage::new(Gcloud), Curl)?,
//! };
//! assert_eq!(bucket.address().to_string(), "gs://example-bucket/tmp/run-1");
//! # Ok(())
//! # }
//! ```
//!
//! Every failure is an [`Error`], whose [`ErrorKind`] says what the caller can do about it.

#![cfg_attr(test, expect(clippy::disallowed_macros, reason = "tests assert"))]

mod address;
mod bucket;
mod crc32c;
mod error;
mod google;
mod name;
mod provider;
mod token;
mod transport;

pub use self::address::{BucketAddress, BucketRoot, Scheme};
pub use self::bucket::{Bucket, Download, PageRequest, RUN, Upload};
pub use self::crc32c::{Crc32c, Crc32cHasher};
pub use self::error::{Error, ErrorKind, Location, Result};
pub use self::google::{Gcloud, GoogleCloudStorage};
pub use self::name::{BucketName, InvalidName, ObjectName};
pub use self::provider::{Listed, Operation, Page, PageToken, Provider, Uploaded};
pub use self::token::{Token, TokenSource};
pub use self::transport::{Action, Curl, Header, Request, Transport};
