//! The bucket: asking whether objects are there, downloading them, adding them and listing them,
//! through whichever [`Provider`] and [`Transport`] its caller chose.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::address::BucketAddress;
use crate::check::{Digest, UploadCheck};
use crate::error::{Error, ErrorKind, Result, error};
use crate::name::ObjectName;
use crate::objects::Objects;
use crate::provider::{Listed, Operation, Page, PageToken, Provider, Uploaded};
use crate::transport::{Answer, Transport};

/// How many requests of a batch are sent at a time. The provider authorizes the requests of one
/// run together, so with a provider that uses an access token they all carry the token the run
/// started with, which has at least five minutes left then.
///
/// A caller that wants to act on some answers before the rest are asked for, as when it keeps what
/// was downloaded before a sign-in was lost, gives a batch this many requests at a time.
pub const RUN: usize = 200;

/// A request to copy the object `name` out of the bucket into the file `into`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    /// The object to copy.
    pub name: ObjectName,
    /// The file the bytes are written to, replacing what is there. Its directory must exist.
    pub into: PathBuf,
}

/// A request to add the bytes of the file `source` to the bucket as the object `name`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    /// The name the object is to have.
    pub name: ObjectName,
    /// The file whose bytes are stored.
    pub source: PathBuf,
    /// The checksum of the bytes the caller means to store, by the algorithm that
    /// [`Bucket::upload_check`] asks for. The storage service refuses an upload whose bytes do
    /// not have it, so a file that changed after the caller read it is not stored.
    ///
    /// It is `None` for a bucket that asks for [`UploadCheck::Unverified`]. A bucket that asks
    /// for a checksum refuses an upload that does not carry that one, and does not send it.
    pub check: Option<Digest>,
}

/// A request for one page of the names in the bucket that start with `prefix`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageRequest {
    /// The start of the names to list, such as `scans/2026/`. An empty prefix lists the bucket.
    pub prefix: String,
    /// `None` for the first page, and otherwise [`Page::next`] of the page before.
    pub after: Option<PageToken>,
}

/// A bucket in the storage service that the provider `P` speaks to, reached over the transport
/// `X`. It is the [`Objects`] of a service where each operation is one HTTP request.
///
/// Each operation takes a batch and answers each request of it on its own, in the order asked, so
/// that one failure does not hide which others succeeded. The outer `Err` of an operation is a
/// failure of the whole batch, such as a sign-in that cannot be had or a transport that cannot
/// send. Requests the bucket answered before that have taken effect: an upload it accepted is
/// stored.
///
/// A batch goes to the transport [`RUN`] requests at a time. When the provider says that the
/// service did not accept who was asking, as with an access token that has expired, the bucket
/// has the provider renew its sign-in and sends that request again, once. An error of the kind
/// [`ErrorKind::SignInNeeded`] on one request means that did not help.
///
/// The bucket never overwrites: an upload says to store the bytes only if no object has that
/// name.
///
/// When its address has a root, every name a caller gives or is given is a name under that root,
/// and nothing outside the root is read, added or listed. So the same caller works at the top of
/// a bucket or in a corner of it without knowing which.
pub struct Bucket<P: Provider, X> {
    address: BucketAddress,
    /// The location of the address, as the provider keeps it once it has checked it.
    place: P::Place,
    provider: P,
    transport: X,
}

impl<P: Provider, X: Transport> Bucket<P, X> {
    /// The bucket at `address`, in the service that `provider` speaks to.
    ///
    /// # Errors
    ///
    /// When the scheme of `address` is not the scheme of `provider`, as with a `gs://` address
    /// and the provider of another service, or when the location of `address` is not one the
    /// service of `provider` can have, as [`Provider::place`] says.
    pub fn new(address: BucketAddress, provider: P, transport: X) -> Result<Self> {
        if address.scheme != provider.scheme() {
            return Err(error!(
                Failed,
                "{address} is not an address of the storage service this bucket was given, whose \
                 addresses start with `{}://`",
                provider.scheme()
            ));
        }
        let place = provider.place(&address.location)?;
        Ok(Self {
            address,
            place,
            provider,
            transport,
        })
    }

    /// Where the bucket is, and the root it works under.
    pub fn address(&self) -> &BucketAddress {
        &self.address
    }

    /// Which checksum an [`Upload`] to this bucket has to carry, which is what its provider says
    /// the storage service verifies.
    pub fn upload_check(&self) -> UploadCheck {
        self.provider.upload_check()
    }

    /// Whether the bucket has each of `names`. One outcome per name, in order.
    ///
    /// # Errors
    ///
    /// When the batch could not be sent, as the type describes.
    pub fn exists(&self, names: &[ObjectName]) -> Result<Vec<Result<bool>>> {
        let operations: Vec<Operation> = names
            .iter()
            .map(|name| Operation::Exists {
                name: self.full_name(name),
            })
            .collect();
        Ok(self
            .exchange(&operations)?
            .into_iter()
            .map(|answer| self.provider.exists(&answer?))
            .collect())
    }

    /// Copies each object into its file. One outcome per request, in order.
    ///
    /// The bytes are not checked against anything: a caller that knows what they should be checks
    /// them before it relies on the file. The file of a download that failed is removed.
    ///
    /// # Errors
    ///
    /// When the batch could not be sent, as the type describes. Every file of the batch is
    /// removed then, those already downloaded among them.
    pub fn download(&self, requests: &[Download]) -> Result<Vec<Result<()>>> {
        let operations: Vec<Operation> = requests
            .iter()
            .map(|request| Operation::Download {
                name: self.full_name(&request.name),
                into: request.into.clone(),
            })
            .collect();
        // What a failed download leaves in its file is an error page or part of the object, and
        // the file may be missing.
        let remove = |request: &Download| {
            let _ = fs::remove_file(&request.into);
        };
        let answers = self
            .exchange(&operations)
            .inspect_err(|_| requests.iter().for_each(remove))?;
        Ok(requests
            .iter()
            .zip(answers)
            .map(|(request, answer)| {
                answer
                    .and_then(|answer| self.provider.downloaded(&answer))
                    .inspect_err(|_| remove(request))
            })
            .collect())
    }

    /// Adds each source file to the bucket as its object. One outcome per request, in order.
    ///
    /// An upload that does not carry the checksum [`Bucket::upload_check`] asks for is not sent,
    /// and its outcome is an error, so that bytes the service cannot verify are not stored.
    ///
    /// # Errors
    ///
    /// When the batch could not be sent, as the type describes.
    pub fn upload(&self, requests: &[Upload]) -> Result<Vec<Result<Uploaded>>> {
        let asked = self.provider.upload_check();
        let prepared: Vec<Result<Operation>> = requests
            .iter()
            .map(|request| {
                Ok(Operation::Upload {
                    name: self.full_name(&request.name),
                    from: request.source.clone(),
                    check: carried(asked, request)?,
                })
            })
            .collect();
        let operations: Vec<Operation> = prepared
            .iter()
            .filter_map(|operation| operation.as_ref().ok().cloned())
            .collect();
        let mut answers = self.exchange(&operations)?.into_iter();
        Ok(prepared
            .into_iter()
            .map(|operation| {
                operation?;
                let answer = answers
                    .next()
                    .ok_or_else(|| error!(Failed, "the upload was not answered"))?;
                self.provider.uploaded(&answer?)
            })
            .collect())
    }

    /// One page of each listing asked for, all asked at once. One outcome per request, in order.
    ///
    /// To list everything under a prefix, ask for its first page, then for the page after each
    /// page that has a [`Page::next`].
    ///
    /// # Errors
    ///
    /// When the batch could not be sent, as the type describes, or when what the bucket answered
    /// one of the requests with could not be read as a page.
    pub fn list_pages(&self, requests: &[PageRequest]) -> Result<Vec<Result<Page>>> {
        in_temp_dir(|dir| {
            let files: Vec<PathBuf> = (0..requests.len())
                .map(|place| dir.join(format!("{place}.page")))
                .collect();
            let operations: Vec<Operation> = requests
                .iter()
                .zip(&files)
                .map(|(request, file)| Operation::List {
                    prefix: self.address.full_name(&request.prefix),
                    after: request.after.clone(),
                    into: file.clone(),
                })
                .collect();
            let answers = self.exchange(&operations)?;
            requests
                .iter()
                .zip(&files)
                .zip(answers)
                .map(|((request, file), answer)| self.read_page(request, file, answer))
                .collect()
        })
    }

    /// The page that `file` holds, which the bucket sent for `request` when `answer` is one the
    /// provider takes as success. The inner `Err` is a request the bucket did not answer with
    /// a page, and the outer `Err` is a page that could not be read.
    fn read_page(
        &self,
        request: &PageRequest,
        file: &Path,
        answer: Result<Answer>,
    ) -> Result<Result<Page>> {
        if let Err(error) = answer.and_then(|answer| self.provider.listed(&answer)) {
            return Ok(Err(error));
        }
        let unread = || {
            Error::new(
                ErrorKind::Failed,
                format!("reading the bucket's list of {}", request.prefix),
            )
        };
        let body = fs::read_to_string(file).map_err(|error| unread().with_source(error))?;
        let page = self
            .provider
            .page(&body)
            .map_err(|error| unread().with_source(error))?;
        Ok(Ok(self.under_root(page)))
    }

    /// The whole name in the bucket of the object called `name` under the root.
    fn full_name(&self, name: &ObjectName) -> String {
        self.address.full_name(name.as_str())
    }

    /// `page` with the name of each object as it is under the root. An object that is not under
    /// the root is left out.
    fn under_root(&self, page: Page) -> Page {
        let objects = page
            .objects
            .into_iter()
            .filter_map(|listed| {
                Some(Listed {
                    name: self.address.name_under(&listed.name)?.to_owned(),
                    size: listed.size,
                })
            })
            .collect();
        Page {
            objects,
            next: page.next,
        }
    }

    /// What answered each of `operations`, in order, sent in runs of [`RUN`].
    ///
    /// A sign-in that cannot be had, or a transport that cannot send, stops everything: the runs
    /// after it are never sent.
    fn exchange(&self, operations: &[Operation]) -> Result<Vec<Result<Answer>>> {
        let mut all = Vec::with_capacity(operations.len());
        for run in operations.chunks(RUN) {
            all.extend(self.run(run)?);
        }
        Ok(all)
    }

    /// What answered each operation of one run.
    ///
    /// An operation whose answer the provider calls unauthorized is sent again once, in a run of
    /// its own, after the provider has renewed its sign-in. One that is unauthorized even then
    /// gets an error of the kind [`ErrorKind::SignInNeeded`] in place of its answer.
    fn run(&self, operations: &[Operation]) -> Result<Vec<Result<Answer>>> {
        let unauthorized = |answer: &Result<Answer>| matches!(answer, Ok(answer) if self.provider.unauthorized(answer));
        let mut answers = self.once(operations)?;
        let refused: Vec<usize> = answers
            .iter()
            .enumerate()
            .filter(|(_, answer)| unauthorized(answer))
            .map(|(place, _)| place)
            .collect();
        if !refused.is_empty() {
            self.provider.renew()?;
            let again: Vec<Operation> = refused
                .iter()
                .filter_map(|place| operations.get(*place).cloned())
                .collect();
            let retried = self.once(&again)?;
            for (place, answer) in refused.into_iter().zip(retried) {
                if let Some(slot) = answers.get_mut(place) {
                    *slot = answer;
                }
            }
        }
        for answer in &mut answers {
            if unauthorized(answer) {
                *answer = Err(error!(
                    SignInNeeded,
                    "the bucket did not accept the sign-in, even after renewing it"
                ));
            }
        }
        Ok(answers)
    }

    /// Has the provider write the requests for `operations` and the transport send them, and
    /// gives exactly one answer for each, whatever the transport gave.
    fn once(&self, operations: &[Operation]) -> Result<Vec<Result<Answer>>> {
        let requests = self.provider.requests(&self.place, operations)?;
        if requests.len() != operations.len() {
            return Err(error!(
                Failed,
                "the provider wrote {} requests for {} operations",
                requests.len(),
                operations.len()
            ));
        }
        let mut answers = self.transport.send(&requests)?;
        answers.truncate(requests.len());
        answers.resize_with(requests.len(), || {
            Err(error!(
                Failed,
                "the transport gave no answer for this request"
            ))
        });
        Ok(answers)
    }
}

/// What a bucket built from a provider and a transport does is what [`Objects`] asks for, so a
/// caller written against the trait takes one.
impl<P: Provider, X: Transport> Objects for Bucket<P, X> {
    fn address(&self) -> &BucketAddress {
        Self::address(self)
    }

    fn upload_check(&self) -> UploadCheck {
        Self::upload_check(self)
    }

    fn exists(&self, names: &[ObjectName]) -> Result<Vec<Result<bool>>> {
        Self::exists(self, names)
    }

    fn download(&self, requests: &[Download]) -> Result<Vec<Result<()>>> {
        Self::download(self, requests)
    }

    fn upload(&self, requests: &[Upload]) -> Result<Vec<Result<Uploaded>>> {
        Self::upload(self, requests)
    }

    fn list_pages(&self, requests: &[PageRequest]) -> Result<Vec<Result<Page>>> {
        Self::list_pages(self, requests)
    }
}

/// The checksum that the upload `request` gives the storage service, which asked for `asked`:
/// the one `request` carries, or `None` for a service that does not verify.
///
/// # Errors
///
/// When the service asked for a checksum and `request` does not carry that one.
pub(crate) fn carried(asked: UploadCheck, request: &Upload) -> Result<Option<Digest>> {
    let Some(algorithm) = asked.algorithm() else {
        return Ok(None);
    };
    match &request.check {
        Some(digest) if digest.algorithm() == algorithm => Ok(Some(digest.clone())),
        _ => Err(error!(
            Failed,
            "the upload of {} does not carry the {algorithm} of its bytes, which the storage \
             service checks an upload against",
            request.name
        )),
    }
}

/// Runs `work` with a new directory in the temp directory of the system, which is removed
/// afterwards, whatever `work` gives. The pages of a listing are written there.
fn in_temp_dir<R>(work: impl FnOnce(&Path) -> Result<R>) -> Result<R> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    // The process id keeps the name apart from the directories of other processes, and the count
    // from those of the other listings of this one.
    let dir = env::temp_dir().join(format!(".chonkstore-list.{}-{count}", process::id()));
    fs::create_dir(&dir).map_err(|e| error!(Failed, source = e, "creating {}", dir.display()))?;
    let outcome = work(&dir);
    let _ = fs::remove_dir_all(&dir);
    outcome
}

#[cfg(test)]
mod test;
