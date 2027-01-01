//! The provider: the API of one storage service, as a [`Bucket`](crate::Bucket) needs it.
//!
//! A bucket knows what its caller wants done, an [`Operation`], and a
//! [`Transport`](crate::Transport) knows how to send an HTTP [`Request`]. A [`Provider`] stands
//! between them. It writes the request that asks its service for each operation, proves who is
//! asking in the way the service wants, and says what each answer means.
//!
//! [`GoogleCloudStorage`](crate::GoogleCloudStorage) is the provider of this crate. Another
//! service is added by implementing [`Provider`] for it, in this crate or in another, with a
//! [`Scheme`](crate::Scheme) of its own that [`Provider::scheme`] gives.

use std::path::PathBuf;

use crate::address::{BucketLocation, Scheme};
use crate::check::{Digest, UploadCheck};
use crate::error::Result;
use crate::transport::{Answer, Request};

/// One thing a [`Bucket`](crate::Bucket) asks of a storage service, for which a [`Provider`]
/// writes the request.
///
/// A name here is the whole name of the object in the bucket. When the bucket works under a root,
/// the root is in the name already.
///
/// More operations may be added, so a `match` on one needs an arm for the rest. A provider that
/// meets an operation it does not know gives an error in place of its requests.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Operation {
    /// Ask whether the bucket has an object. [`Provider::exists`] reads the answer.
    Exists {
        /// The whole name of the object.
        name: String,
    },
    /// Copy the bytes of an object into a file. [`Provider::downloaded`] reads the answer.
    Download {
        /// The whole name of the object.
        name: String,
        /// The file the bytes are written to, replacing what is there.
        into: PathBuf,
    },
    /// Store the bytes of a file as a new object, and only if the bucket does not have an object of
    /// that name. The service must leave an object that is there as it was, and should refuse bytes
    /// that do not have the checksum. [`Provider::uploaded`] reads the answer.
    Upload {
        /// The whole name of the object.
        name: String,
        /// The file whose bytes are stored.
        from: PathBuf,
        /// The checksum of the bytes the caller means to store, by the algorithm that
        /// [`Provider::upload_check`] asks for. It is `None` when the provider asks for
        /// [`UploadCheck::Unverified`], and only then.
        check: Option<Digest>,
    },
    /// Write one page of the names that start with a prefix into a file, in whatever form the
    /// service lists them. [`Provider::listed`] reads the answer, and
    /// [`Provider::page`] reads the file.
    List {
        /// The start of the whole names to list.
        prefix: String,
        /// `None` for the first page, and otherwise the [`Page::next`] of the page before.
        after: Option<PageToken>,
        /// The file the page is written to.
        into: PathBuf,
    },
}

/// How an upload ended, when it did not fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uploaded {
    /// The bucket did not have an object of that name, and now does.
    Created,
    /// The bucket had an object of that name already, and it was left as it was. Whether that is
    /// what the caller wanted depends on how it names things: for a name made from the hash of
    /// the bytes it is success.
    AlreadyPresent,
}

/// The mark a storage service gives for where the next page of a listing starts. It comes from
/// [`Page::next`] and goes back in the request for the next page, with the same prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageToken(String);

impl PageToken {
    /// The mark whose text is `text`, as a provider read it from the answer of its service.
    #[must_use]
    pub fn new(text: String) -> Self {
        Self(text)
    }

    /// The text of the mark, for a provider to send back to its service.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One page of a listing: some of the objects whose names start with a prefix, in the order of
/// their names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The objects of this page.
    pub objects: Vec<Listed>,
    /// What asks for the page after this one. `None` when this is the last.
    pub next: Option<PageToken>,
}

/// An object in a bucket, as a listing gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// The name of the object. A provider gives the whole name, and a
    /// [`Bucket`](crate::Bucket) gives its caller the name without the root when it has one.
    ///
    /// It is text and not an [`ObjectName`](crate::ObjectName), because a listing shows whatever
    /// is in the bucket, however it was named.
    pub name: String,
    /// How many bytes the object has.
    pub size: u64,
}

/// The API of one storage service: how to ask it for each [`Operation`], and what its answers
/// mean.
///
/// When a [`Bucket`](crate::Bucket) is built it gives the location of its address to
/// [`Provider::place`], which checks it by the rules of the service and gives back what the
/// provider wants to keep of it. After that the bucket uses its provider like this, for each run
/// of operations:
///
/// 1. It asks [`Provider::requests`] for the requests, and has its transport send them.
/// 2. It asks [`Provider::unauthorized`] about each answer. If the provider says the service did
///    not accept who was asking, the bucket calls [`Provider::renew`] and then does step 1 once
///    more for those operations alone.
/// 3. It gives each answer that is left to the method that reads the answer to that operation,
///    such as [`Provider::uploaded`].
///
/// So how a request proves who is asking, and how that proof is renewed, belong to the provider.
/// One service takes a token in a header, and another has each request signed with a key. The
/// bucket does not know which.
pub trait Provider {
    /// The scheme of the addresses of this service, such as [`Scheme::GS`]. A bucket refuses an
    /// address of another scheme.
    ///
    /// A provider chooses the text of its scheme, and makes it with [`Scheme::from_static`]. Two
    /// providers of one program should not choose the same text, because a program chooses its
    /// provider by the scheme of an address.
    fn scheme(&self) -> Scheme;

    /// Where a bucket of this service is, as the provider keeps it once it has checked it: the
    /// name of the bucket for most services, and for another a host and a port, say.
    /// [`Provider::place`] makes it and [`Provider::requests`] is given it.
    type Place;

    /// Checks `location`, the text of an address between `://` and the first slash, by the rules
    /// of this service, and gives what the requests are written from. A
    /// [`Bucket`](crate::Bucket) calls this once, when it is built.
    ///
    /// Nothing is asked of the service here.
    ///
    /// # Errors
    ///
    /// When `location` is not one the service can have, as with a name that is too short to be
    /// the name of a bucket there. The message says what is wrong with it, for a person.
    fn place(&self, location: &BucketLocation) -> Result<Self::Place>;

    /// Writes the request that asks the service for each of `operations` at `place`: its URL,
    /// its headers and its method. It gives one request per operation, in the same order.
    ///
    /// Each request carries whatever proves who is asking. The requests of one call may all carry
    /// the same proof, so the provider can get it once.
    ///
    /// # Errors
    ///
    /// When the requests cannot be authorized, as when nobody is signed in. The kind of the error
    /// tells the caller of the bucket what to do, and the bucket gives up the whole batch.
    fn requests(&self, place: &Self::Place, operations: &[Operation]) -> Result<Vec<Request>>;

    /// Which checksum the service verifies the bytes of an upload against. The caller of the
    /// bucket computes that one as it reads the file, and each [`Operation::Upload`] carries it.
    ///
    /// A provider asks for the strongest check its service makes, so that a file that changed
    /// after its caller hashed it is refused and not stored. One whose service does not check
    /// says [`UploadCheck::Unverified`].
    fn upload_check(&self) -> UploadCheck;

    /// Whether `answer` means that the service did not accept the proof of who was asking, and
    /// may accept a new one. An expired token is answered this way.
    ///
    /// A provider whose proof cannot be renewed always says `false`, and reads such an answer as a
    /// failure in the methods below.
    fn unauthorized(&self, answer: &Answer) -> bool;

    /// Drops the proof that the service did not accept and gets a new one, so that the next
    /// [`Provider::requests`] carry the new one.
    ///
    /// # Errors
    ///
    /// When a new proof cannot be had. The bucket gives up the whole batch with this error.
    fn renew(&self) -> Result<()>;

    /// Reads what answered an [`Operation::Exists`]: whether the bucket has the object.
    ///
    /// # Errors
    ///
    /// When the answer does not say either way.
    fn exists(&self, answer: &Answer) -> Result<bool>;

    /// Reads what answered an [`Operation::Download`]. `Ok` means the file holds the
    /// bytes of the object.
    ///
    /// # Errors
    ///
    /// When the object was not sent. The kind is
    /// [`ErrorKind::NotFound`](crate::ErrorKind::NotFound) when the bucket does not have it.
    fn downloaded(&self, answer: &Answer) -> Result<()>;

    /// Reads what answered an [`Operation::Upload`]: whether the bytes were stored, or
    /// an object of that name was there already.
    ///
    /// # Errors
    ///
    /// When neither is so, as when the service refused the bytes for their checksum.
    fn uploaded(&self, answer: &Answer) -> Result<Uploaded>;

    /// Reads what answered an [`Operation::List`]. `Ok` means the file holds a page
    /// for [`Provider::page`] to read.
    ///
    /// # Errors
    ///
    /// When the service did not send a page.
    fn listed(&self, answer: &Answer) -> Result<()>;

    /// Reads a page of a listing from `body`, the text the service answered an
    /// [`Operation::List`] with. The names in the page are whole names.
    ///
    /// # Errors
    ///
    /// When `body` is not a page of a listing, as when something between this machine and the
    /// service answered in its place.
    fn page(&self, body: &str) -> Result<Page>;
}

/// A boxed provider is one too, so that a caller can choose when it runs among providers that
/// keep the same [`Provider::Place`].
impl<P: Provider + ?Sized> Provider for Box<P> {
    type Place = P::Place;

    fn scheme(&self) -> Scheme {
        (**self).scheme()
    }

    fn place(&self, location: &BucketLocation) -> Result<Self::Place> {
        (**self).place(location)
    }

    fn requests(&self, place: &Self::Place, operations: &[Operation]) -> Result<Vec<Request>> {
        (**self).requests(place, operations)
    }

    fn upload_check(&self) -> UploadCheck {
        (**self).upload_check()
    }

    fn unauthorized(&self, answer: &Answer) -> bool {
        (**self).unauthorized(answer)
    }

    fn renew(&self) -> Result<()> {
        (**self).renew()
    }

    fn exists(&self, answer: &Answer) -> Result<bool> {
        (**self).exists(answer)
    }

    fn downloaded(&self, answer: &Answer) -> Result<()> {
        (**self).downloaded(answer)
    }

    fn uploaded(&self, answer: &Answer) -> Result<Uploaded> {
        (**self).uploaded(answer)
    }

    fn listed(&self, answer: &Answer) -> Result<()> {
        (**self).listed(answer)
    }

    fn page(&self, body: &str) -> Result<Page> {
        (**self).page(body)
    }
}
