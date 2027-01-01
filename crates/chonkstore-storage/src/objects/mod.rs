//! What a bucket does with objects by name, as a trait, so that a storage service can be reached
//! in more than one way.
//!
//! A storage service is added at one of two levels:
//!
//! - A service where each operation is one HTTP request implements
//!   [`Provider`](crate::Provider), which writes the request and reads its answer. A
//!   [`Bucket`](crate::Bucket) does the rest: it sends in runs, renews a sign-in the service
//!   refused, keeps every name under the root, and reads the pages of a listing.
//! - A service that does not fit that implements [`Objects`] itself. It may take several requests
//!   for one operation, as an upload in parts does, or ask the service where to send before it
//!   sends, or not speak HTTP at all, as SFTP does not.
//!
//! A [`Bucket`](crate::Bucket) is an [`Objects`], so a caller written against the trait takes
//! either.

use crate::address::BucketAddress;
use crate::bucket::{Download, PageRequest, Upload};
use crate::check::UploadCheck;
use crate::error::Result;
use crate::name::ObjectName;
use crate::provider::{Page, Uploaded};

/// The objects of one bucket, by name: which are there, downloading them, adding them, and
/// listing them.
///
/// Each operation takes a batch and answers each request of it on its own, in the order asked,
/// so that one failure does not hide which others succeeded. The outer `Err` of an operation is a
/// failure of the whole batch, such as a sign-in that cannot be had or a network that cannot be
/// reached. Requests that were answered before that have taken effect: an upload that was
/// accepted is stored.
///
/// The one who implements this promises its callers what a [`Bucket`](crate::Bucket) does:
///
/// - It never overwrites or deletes. An upload of a name that is there already leaves the object
///   as it was and answers [`Uploaded::AlreadyPresent`].
/// - When its address has a root, every name a caller gives or is given is a name under that
///   root, and nothing outside the root is read, added or listed.
/// - It deals with a sign-in the service no longer accepts itself, and an error of the kind
///   [`ErrorKind::SignInNeeded`](crate::ErrorKind::SignInNeeded) means it could not.
/// - The kind of each error says what the caller can do, as
///   [`ErrorKind`](crate::ErrorKind) describes.
pub trait Objects {
    /// Where the bucket is, and the root it works under. A caller shows it to a person, and
    /// tells one bucket from another by it.
    fn address(&self) -> &BucketAddress;

    /// Which checksum an [`Upload`] has to carry: the one the storage service verifies the bytes
    /// it receives against, or [`UploadCheck::Unverified`] when it does not verify one.
    fn upload_check(&self) -> UploadCheck;

    /// Whether the bucket has each of `names`. One outcome per name, in order.
    ///
    /// # Errors
    ///
    /// When the whole batch failed, as the trait describes.
    fn exists(&self, names: &[ObjectName]) -> Result<Vec<Result<bool>>>;

    /// Copies each object into its file, replacing what is there. One outcome per request, in
    /// order.
    ///
    /// The bytes need not be checked against anything: a caller that knows what they should be
    /// checks them before it relies on the file. The file of a download that failed is removed.
    ///
    /// # Errors
    ///
    /// When the whole batch failed, as the trait describes. Every file of the batch is removed
    /// then, those already downloaded among them.
    fn download(&self, requests: &[Download]) -> Result<Vec<Result<()>>>;

    /// Adds each source file to the bucket as its object, and only if no object has that name.
    /// One outcome per request, in order.
    ///
    /// An upload that does not carry the checksum [`Objects::upload_check`] asks for is refused,
    /// so that bytes the service cannot verify are not stored. An object appears under its name
    /// whole or not at all, however many requests the upload takes.
    ///
    /// # Errors
    ///
    /// When the whole batch failed, as the trait describes.
    fn upload(&self, requests: &[Upload]) -> Result<Vec<Result<Uploaded>>>;

    /// One page of each listing asked for. One outcome per request, in order.
    ///
    /// A page holds some of the names that start with the prefix, in the order of their names,
    /// with the size of each. To list everything under a prefix, a caller asks for its first
    /// page, then for the page after each page that has a [`Page::next`].
    ///
    /// # Errors
    ///
    /// When the whole batch failed, as the trait describes, or when what the service answered
    /// one of the requests with could not be read as a page.
    fn list_pages(&self, requests: &[PageRequest]) -> Result<Vec<Result<Page>>>;
}

/// A boxed bucket is one too, so that a caller can choose when it runs how its bucket is reached.
impl<B: Objects + ?Sized> Objects for Box<B> {
    fn address(&self) -> &BucketAddress {
        (**self).address()
    }

    fn upload_check(&self) -> UploadCheck {
        (**self).upload_check()
    }

    fn exists(&self, names: &[ObjectName]) -> Result<Vec<Result<bool>>> {
        (**self).exists(names)
    }

    fn download(&self, requests: &[Download]) -> Result<Vec<Result<()>>> {
        (**self).download(requests)
    }

    fn upload(&self, requests: &[Upload]) -> Result<Vec<Result<Uploaded>>> {
        (**self).upload(requests)
    }

    fn list_pages(&self, requests: &[PageRequest]) -> Result<Vec<Result<Page>>> {
        (**self).list_pages(requests)
    }
}
