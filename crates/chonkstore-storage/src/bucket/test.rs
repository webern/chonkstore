//! The bucket and the provider of Google Cloud Storage against a transport that answers from a
//! closure, with no network.

use std::cell::{Cell, RefCell};
use std::fs;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result};

use super::{Bucket, Download, PageRequest, RUN, Upload};
use crate::address::{BucketAddress, BucketLocation, Scheme};
use crate::check::{Algorithm, CheckHasher, Digest, UploadCheck};
use crate::crc32c::Crc32c;
use crate::error::{self, Error, ErrorKind};
use crate::google::GoogleCloudStorage;
use crate::name::ObjectName;
use crate::provider::{Listed, Operation, Page, Provider, Uploaded};
use crate::token::{Token, TokenSource};
use crate::transport::{Action, Answer, Header, Request, Transport};

/// Gives `token-1`, `token-2` and so on, one more each time it is asked, and fails once it has
/// given `last`, when there is one.
#[derive(Default)]
struct Counter {
    given: Cell<u32>,
    last: Option<u32>,
}

impl TokenSource for Counter {
    fn token(&self) -> error::Result<Token> {
        if self.last.is_some_and(|last| self.given.get() >= last) {
            return Err(Error::new(ErrorKind::SignInNeeded, "sign in again"));
        }
        self.given.set(self.given.get() + 1);
        Ok(Token {
            secret: format!("token-{}", self.given.get()),
            expires_in: Some(Duration::from_secs(3600)),
        })
    }
}

/// A transport that answers each request with what `answer` says for its URL and token, writing
/// the body to the file of a `GET`, and keeps every batch it was given.
struct Fake<F> {
    answer: F,
    sent: RefCell<Vec<Vec<Request>>>,
}

impl<F: Fn(&str, &str) -> (u16, String)> Transport for Fake<F> {
    fn send(&self, requests: &[Request]) -> error::Result<Vec<error::Result<Answer>>> {
        self.sent.borrow_mut().push(requests.to_vec());
        requests
            .iter()
            .map(|request| {
                let token = header(request, "Authorization")
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .ok_or_else(|| Error::new(ErrorKind::Failed, "no token"))?;
                let (status, body) = (self.answer)(&request.url, token);
                if let Action::Get { into } = &request.action {
                    fs::write(into, body)
                        .map_err(|error| Error::new(ErrorKind::Failed, error.to_string()))?;
                }
                Ok(Ok(Answer::new(status)))
            })
            .collect()
    }
}

fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|header| header.name == name)
        .map(|header| header.value.as_str())
}

/// The top of the bucket that the tests ask.
fn address() -> Result<BucketAddress> {
    Ok(BucketAddress {
        scheme: Scheme::GS,
        location: BucketLocation::new("example-bucket")?,
        root: None,
    })
}

type Google<F> = Bucket<GoogleCloudStorage<Counter>, Fake<F>>;

fn bucket<F: Fn(&str, &str) -> (u16, String)>(answer: F) -> Result<Google<F>> {
    Ok(Bucket::new(
        address()?,
        GoogleCloudStorage::new(Counter::default()),
        Fake {
            answer,
            sent: RefCell::new(Vec::new()),
        },
    )?)
}

fn download(name: &str, dir: &std::path::Path) -> Result<Download> {
    Ok(Download {
        name: ObjectName::new(name)?,
        into: dir.join(name),
    })
}

/// A token that has expired gets a 401. The bucket asks for a new token and sends only that
/// request again, and the batch succeeds.
#[test]
fn a_401_gets_a_new_token_and_one_retry() -> Result<()> {
    let bucket = bucket(|url: &str, token: &str| {
        if url.ends_with("/late") && token == "token-1" {
            (401, "expired".to_owned())
        } else if url.ends_with("/late") {
            (200, "late".to_owned())
        } else {
            (200, "early".to_owned())
        }
    })?;
    let dir = tempfile::tempdir()?;
    let requests = [
        download("early", dir.path())?,
        download("late", dir.path())?,
    ];
    let outcomes = bucket.download(&requests)?;
    assert!(outcomes.iter().all(Result::is_ok), "{outcomes:?}");
    assert_eq!(fs::read(dir.path().join("early"))?, b"early");
    assert_eq!(fs::read(dir.path().join("late"))?, b"late");
    let sent = bucket.transport.sent.borrow();
    assert_eq!(sent.len(), 2);
    let retried = sent.get(1).context("no retry")?;
    assert_eq!(retried.len(), 1);
    let again = retried.first().context("no retry")?;
    assert!(again.url.ends_with("/example-bucket/late"), "{}", again.url);
    assert_eq!(header(again, "Authorization"), Some("Bearer token-2"));
    Ok(())
}

/// A sign-in lost part way stops the batch with the error the token source gave, and removes
/// every file of the batch. Here the token expires after the first run, and no new one can be
/// had.
#[test]
fn a_lost_sign_in_stops_the_batch() -> Result<()> {
    let answered = Cell::new(0);
    let mut bucket = bucket(move |_: &str, _: &str| {
        answered.set(answered.get() + 1);
        if answered.get() > RUN {
            (401, String::new())
        } else {
            (200, "bytes".to_owned())
        }
    })?;
    bucket.provider.tokens.source.last = Some(1);
    let dir = tempfile::tempdir()?;
    let requests: Vec<Download> = (0..=RUN)
        .map(|n| download(&format!("file{n}"), dir.path()))
        .collect::<Result<_>>()?;
    let error = bucket.download(&requests).err().context("it went on")?;
    assert_eq!(error.kind(), ErrorKind::SignInNeeded);
    assert_eq!(error.to_string(), "sign in again");
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}

/// Gives tokens that say when they were given, by a clock that counts the requests a fake bucket
/// has answered.
struct Clock {
    now: Rc<Cell<u64>>,
}

impl TokenSource for Clock {
    fn token(&self) -> error::Result<Token> {
        Ok(Token {
            secret: format!("given-at-{}", self.now.get()),
            expires_in: Some(Duration::from_secs(3600)),
        })
    }
}

/// An upload that outlives one token finishes anyway: a request whose token expired part way
/// through a run is sent again with a new one, which the runs after it use. Here a token lasts
/// for 150 requests, as a real one lasts an hour, and the bucket answers 401 once it has expired.
#[test]
fn an_upload_outlives_its_token() -> Result<()> {
    const LIFETIME: u64 = 150;
    let now = Rc::new(Cell::new(0u64));
    let clock = now.clone();
    let bucket = Bucket::new(
        address()?,
        GoogleCloudStorage::new(Clock { now: now.clone() }),
        Fake {
            answer: move |_: &str, token: &str| {
                let given: u64 = token
                    .strip_prefix("given-at-")
                    .and_then(|given| given.parse().ok())
                    .unwrap_or_default();
                let at = clock.get();
                clock.set(at + 1);
                if at - given >= LIFETIME {
                    (401, String::new())
                } else {
                    (200, String::new())
                }
            },
            sent: RefCell::new(Vec::new()),
        },
    )?;
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    fs::write(&source, b"anything")?;
    let requests: Vec<Upload> = (0..450u32)
        .map(|index| {
            Ok(Upload {
                name: ObjectName::new(&format!("object-{index}"))?,
                source: source.clone(),
                check: Some(Crc32c::of_bytes(b"anything").into()),
            })
        })
        .collect::<Result<_>>()?;
    let outcomes = bucket.upload(&requests)?;
    assert_eq!(outcomes.len(), requests.len());
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, Ok(Uploaded::Created))),
        "{outcomes:?}"
    );
    // Three runs, two of which outlived their token and sent the rest again with a new one.
    assert_eq!(bucket.transport.sent.borrow().len(), 5);
    assert!(now.get() > requests.len() as u64);
    Ok(())
}

/// A token refused even when new is a failure of that request, which says to sign in.
#[test]
fn a_second_401_needs_a_sign_in() -> Result<()> {
    let bucket = bucket(|_: &str, _: &str| (401, String::new()))?;
    let dir = tempfile::tempdir()?;
    let outcomes = bucket.download(&[download("x", dir.path())?])?;
    let kinds: Vec<_> = outcomes
        .iter()
        .map(|outcome| outcome.as_ref().map_err(Error::kind))
        .collect();
    assert_eq!(kinds, [Err(ErrorKind::SignInNeeded)]);
    assert_eq!(bucket.provider.tokens.source.given.get(), 2);
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}

/// What each status means for an upload, and the headers that make the bucket refuse to overwrite
/// and refuse bytes that are not the ones meant.
#[test]
fn uploads() -> Result<()> {
    let bucket = bucket(|url: &str, _: &str| {
        let status = match url.rsplit('/').next() {
            Some("present") => 412,
            Some("denied") => 403,
            Some("busy") => 503,
            Some("odd") => 400,
            _ => 200,
        };
        (status, String::new())
    })?;
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    fs::write(&source, b"anything")?;
    let requests: Vec<Upload> = ["a b/new", "present", "denied", "busy", "odd"]
        .iter()
        .map(|name| {
            Ok(Upload {
                name: ObjectName::new(name)?,
                source: source.clone(),
                check: Some(Crc32c::of_bytes(b"123456789").into()),
            })
        })
        .collect::<Result<_>>()?;
    let outcomes: Vec<_> = bucket
        .upload(&requests)?
        .into_iter()
        .map(|outcome| outcome.map_err(|error| (error.kind(), error.to_string())))
        .collect();
    assert_eq!(
        outcomes,
        [
            Ok(Uploaded::Created),
            Ok(Uploaded::AlreadyPresent),
            Err((
                ErrorKind::Denied,
                "the bucket refused: the signed-in account lacks permission".to_owned()
            )),
            Err((ErrorKind::Unavailable, "HTTP 503".to_owned())),
            Err((ErrorKind::Failed, "HTTP 400".to_owned())),
        ]
    );
    let sent = bucket.transport.sent.borrow();
    let first = sent
        .first()
        .and_then(|batch| batch.first())
        .context("nothing was sent")?;
    assert_eq!(
        first.url,
        "https://storage.googleapis.com/example-bucket/a%20b/new"
    );
    assert_eq!(first.action, Action::Put { from: source });
    let headers: Vec<String> = first
        .headers
        .iter()
        .map(|header| format!("{}: {}", header.name, header.value))
        .collect();
    assert_eq!(
        headers,
        [
            "Authorization: Bearer token-1",
            "x-goog-if-generation-match: 0",
            "x-goog-hash: crc32c=4waSgw==",
        ]
    );
    Ok(())
}

/// An object that is not there is an answer to `exists` and a failure of a download, whose file
/// does not keep the error page.
#[test]
fn an_object_that_is_not_there() -> Result<()> {
    let bucket = bucket(|url: &str, _: &str| {
        if url.ends_with("/here") {
            (200, "bytes".to_owned())
        } else if url.ends_with("/denied") {
            (403, "<Error/>".to_owned())
        } else {
            (404, "<Error/>".to_owned())
        }
    })?;
    let names = [
        ObjectName::new("here")?,
        ObjectName::new("gone")?,
        ObjectName::new("denied")?,
    ];
    let exists: Vec<_> = bucket
        .exists(&names)?
        .into_iter()
        .map(|outcome| outcome.map_err(|error| error.kind()))
        .collect();
    assert_eq!(exists, [Ok(true), Ok(false), Err(ErrorKind::Denied)]);
    let sent = bucket.transport.sent.borrow();
    let asked = sent.first().context("nothing was sent")?;
    assert!(asked.iter().all(|request| request.action == Action::Head));
    drop(sent);

    let dir = tempfile::tempdir()?;
    let outcomes: Vec<_> = bucket
        .download(&[download("here", dir.path())?, download("gone", dir.path())?])?
        .into_iter()
        .map(|outcome| outcome.map_err(|error| error.kind()))
        .collect();
    assert_eq!(outcomes, [Ok(()), Err(ErrorKind::NotFound)]);
    assert_eq!(fs::read(dir.path().join("here"))?, b"bytes");
    assert!(!dir.path().join("gone").exists());
    Ok(())
}

/// Pages are asked for by prefix and by the token of the page before, and each is answered on
/// its own.
#[test]
fn pages_of_a_listing() -> Result<()> {
    let bucket = bucket(|url: &str, _: &str| {
        if url.ends_with("prefix=scans%2F") {
            let page = "<ListBucketResult><IsTruncated>true</IsTruncated>\
                        <NextContinuationToken>t+1</NextContinuationToken>\
                        <Contents><Key>scans/a</Key><Size>3</Size></Contents></ListBucketResult>";
            (200, page.to_owned())
        } else if url.ends_with("prefix=scans%2F&continuation-token=t%2B1") {
            let page = "<ListBucketResult><Contents><Key>scans/b</Key><Size>4</Size></Contents>\
                        </ListBucketResult>";
            (200, page.to_owned())
        } else if url.ends_with("prefix=private%2F") {
            (403, "<Error/>".to_owned())
        } else {
            (200, "<html>a proxy's page</html>".to_owned())
        }
    })?;
    let ask = |prefix: &str, after| PageRequest {
        prefix: prefix.to_owned(),
        after,
    };
    let mut first = bucket.list_pages(&[ask("scans/", None), ask("private/", None)])?;
    let denied = first.pop().context("no second page")?;
    assert_eq!(
        denied.err().map(|error| error.kind()),
        Some(ErrorKind::Denied)
    );
    let page = first.pop().context("no first page")??;
    assert_eq!(
        page.objects,
        [Listed {
            name: "scans/a".to_owned(),
            size: 3
        }]
    );
    assert!(page.next.is_some());

    let mut second = bucket.list_pages(&[ask("scans/", page.next)])?;
    let page = second.pop().context("no page")??;
    assert_eq!(
        page.objects,
        [Listed {
            name: "scans/b".to_owned(),
            size: 4
        }]
    );
    assert_eq!(page.next, None);

    // An answer that is not a listing fails the whole call, and says which listing it was.
    let unread = bucket.list_pages(&[ask("other/", None)]);
    let error = unread.err().context("it was read")?;
    assert_eq!(error.kind(), ErrorKind::Failed);
    assert_eq!(error.to_string(), "reading the bucket's list of other/");
    Ok(())
}

/// With a root, every request is for a name under it, and a listing gives names without it. A
/// name outside the root is not the caller's, and is left out.
#[test]
fn a_root_holds_everything() -> Result<()> {
    let mut bucket = bucket(|url: &str, _: &str| {
        let body = if url.contains("list-type=2") {
            "<ListBucketResult>\
             <Contents><Key>tmp/run-1/scans/a</Key><Size>3</Size></Contents>\
             <Contents><Key>tmp/run-10/scans/b</Key><Size>3</Size></Contents>\
             <Contents><Key>scans/c</Key><Size>3</Size></Contents></ListBucketResult>"
        } else {
            ""
        };
        (200, body.to_owned())
    })?;
    bucket.address =
        BucketAddress::parse("gs://example-bucket/tmp/run-1").context("not an address")??;
    let dir = tempfile::tempdir()?;
    let name = ObjectName::new("scans/a")?;
    let source = dir.path().join("source");
    fs::write(&source, "abc")?;

    bucket.exists(std::slice::from_ref(&name))?;
    bucket.upload(&[Upload {
        name: name.clone(),
        source,
        check: Some(Crc32c::of_bytes(b"abc").into()),
    }])?;
    bucket.download(&[Download {
        name,
        into: dir.path().join("a"),
    }])?;
    let page = bucket
        .list_pages(&[PageRequest {
            prefix: "scans/".to_owned(),
            after: None,
        }])?
        .pop()
        .context("no page")??;
    assert_eq!(
        page.objects,
        [Listed {
            name: "scans/a".to_owned(),
            size: 3
        }]
    );

    let host = "https://storage.googleapis.com/example-bucket";
    let object = format!("{host}/tmp/run-1/scans/a");
    let sent = bucket.transport.sent.borrow();
    let urls: Vec<&str> = sent
        .iter()
        .flatten()
        .map(|request| request.url.as_str())
        .collect();
    assert_eq!(
        urls,
        [
            object.as_str(),
            object.as_str(),
            object.as_str(),
            format!("{host}?list-type=2&prefix=tmp%2Frun-1%2Fscans%2F").as_str(),
        ]
    );
    Ok(())
}

/// A transport that answers fewer requests than it was given.
struct Short;

impl Transport for Short {
    fn send(&self, _: &[Request]) -> error::Result<Vec<error::Result<Answer>>> {
        Ok(vec![Ok(Answer::new(200))])
    }
}

/// Every request gets an outcome, even from a transport that gave too few.
#[test]
fn a_transport_that_gives_too_few_answers() -> Result<()> {
    let bucket = Bucket::new(
        address()?,
        GoogleCloudStorage::new(Counter::default()),
        Short,
    )?;
    let outcomes = bucket.exists(&[ObjectName::new("a")?, ObjectName::new("b")?])?;
    let kinds: Vec<_> = outcomes
        .into_iter()
        .map(|outcome| outcome.map_err(|error| error.kind()))
        .collect();
    assert_eq!(kinds, [Ok(true), Err(ErrorKind::Failed)]);
    Ok(())
}

/// An address says which service its bucket is in, so a bucket is not built from an address of
/// one service and the provider of another.
#[test]
fn a_bucket_refuses_an_address_of_another_scheme() -> Result<()> {
    let elsewhere =
        BucketAddress::parse("made-up://example-bucket").context("not an address")??;
    let error = Bucket::new(
        elsewhere,
        GoogleCloudStorage::new(Counter::default()),
        Short,
    )
    .err()
    .context("the bucket was built")?;
    assert_eq!(error.kind(), ErrorKind::Failed);
    assert_eq!(
        error.to_string(),
        "made-up://example-bucket is not an address of the storage service this bucket was \
         given, whose addresses start with `gs://`"
    );
    Ok(())
}

/// The provider of a made-up service that is unlike Cloud Storage. It is reached at a host and a
/// port, which its addresses give as `keyed://<host>:<port>`. A request carries a key in a header
/// of its own, the service answers 419 to a key it no longer accepts, and it answers an upload
/// with 201 when it stored the bytes and 409 when the object was there.
///
/// The service checks an upload against the sum of its bytes, which is [`BYTE_SUM`] and is sent
/// in the header `x-sum`, unless the provider was made with `unverified`.
#[derive(Default)]
struct Keyed {
    /// How many times the key has been renewed. The key is `key-<renewals>`.
    renewals: Cell<u32>,
    /// Whether the service does not check the bytes of an upload.
    unverified: bool,
}

/// The checksum of the made-up service: every byte added up, as eight bytes, least significant
/// first. No storage service checks it, and this crate knows it only as an [`Algorithm`].
const BYTE_SUM: Algorithm = Algorithm::new("byte-sum", || Box::new(ByteSum(0)));

struct ByteSum(u64);

impl CheckHasher for ByteSum {
    fn update(&mut self, bytes: &[u8]) {
        self.0 += bytes.iter().map(|byte| u64::from(*byte)).sum::<u64>();
    }

    fn finish(self: Box<Self>) -> Vec<u8> {
        self.0.to_le_bytes().to_vec()
    }
}

/// The [`BYTE_SUM`] of `bytes`, computed the way a caller of a bucket computes whichever
/// checksum it is asked for.
fn byte_sum(bytes: &[u8]) -> Digest {
    let mut hasher = BYTE_SUM.start();
    hasher.update(bytes);
    Digest::new(BYTE_SUM.name(), hasher.finish())
}

/// The scheme of the addresses of [`Keyed`].
const KEYED: Scheme = Scheme::from_static("keyed").expect("`keyed` is a scheme");

/// Where the service of [`Keyed`] listens.
struct HostAndPort {
    host: String,
    port: u16,
}

impl Provider for Keyed {
    type Place = HostAndPort;

    fn scheme(&self) -> Scheme {
        KEYED
    }

    fn place(&self, location: &BucketLocation) -> error::Result<HostAndPort> {
        let refused = || {
            let message = format!("{location} is not `<host>:<port>`");
            Error::new(ErrorKind::Failed, message)
        };
        let (host, port) = location.as_str().split_once(':').ok_or_else(refused)?;
        Ok(HostAndPort {
            host: host.to_owned(),
            port: port.parse().map_err(|_| refused())?,
        })
    }

    fn requests(
        &self,
        place: &HostAndPort,
        operations: &[Operation],
    ) -> error::Result<Vec<Request>> {
        let HostAndPort { host, port } = place;
        let request = |operation: &Operation| match operation {
            Operation::Upload { name, from, check } => {
                let mut headers = vec![Header {
                    name: "x-key",
                    value: format!("key-{}", self.renewals.get()),
                }];
                headers.extend(check.iter().map(|digest| Header {
                    name: "x-sum",
                    value: format!("{}={:?}", digest.algorithm(), digest.bytes()),
                }));
                Ok(Request {
                    url: format!("https://{host}:{port}/{name}"),
                    headers,
                    action: Action::Put { from: from.clone() },
                })
            }
            _ => Err(Error::new(ErrorKind::Failed, "the test only uploads")),
        };
        operations.iter().map(request).collect()
    }

    fn upload_check(&self) -> UploadCheck {
        if self.unverified {
            UploadCheck::Unverified
        } else {
            UploadCheck::Computed(BYTE_SUM)
        }
    }

    fn unauthorized(&self, answer: &Answer) -> bool {
        answer.status == 419
    }

    fn renew(&self) -> error::Result<()> {
        self.renewals.set(self.renewals.get() + 1);
        Ok(())
    }

    fn exists(&self, answer: &Answer) -> error::Result<bool> {
        Ok(answer.status == 204)
    }

    fn downloaded(&self, _: &Answer) -> error::Result<()> {
        Ok(())
    }

    fn uploaded(&self, answer: &Answer) -> error::Result<Uploaded> {
        match answer.status {
            201 => Ok(Uploaded::Created),
            409 => Ok(Uploaded::AlreadyPresent),
            status => Err(Error::new(ErrorKind::Failed, format!("HTTP {status}"))),
        }
    }

    fn listed(&self, _: &Answer) -> error::Result<()> {
        Ok(())
    }

    fn page(&self, _: &str) -> error::Result<Page> {
        Ok(Page {
            objects: Vec::new(),
            next: None,
        })
    }
}

/// The made-up service that [`Keyed`] speaks to. It accepts any key but the first, and keeps the
/// key of every request it was sent.
#[derive(Default)]
struct KeyedService {
    keys: RefCell<Vec<String>>,
    urls: RefCell<Vec<String>>,
    /// The `x-sum` header of each request, or `None` for a request that did not have one.
    sums: RefCell<Vec<Option<String>>>,
}

impl Transport for KeyedService {
    fn send(&self, requests: &[Request]) -> error::Result<Vec<error::Result<Answer>>> {
        Ok(requests
            .iter()
            .map(|request| {
                let key = header(request, "x-key").unwrap_or_default();
                self.keys.borrow_mut().push(key.to_owned());
                self.urls.borrow_mut().push(request.url.clone());
                let sum = header(request, "x-sum").map(ToOwned::to_owned);
                self.sums.borrow_mut().push(sum);
                let status = match (key, request.url.ends_with("/present")) {
                    ("key-0", _) => 419,
                    (_, true) => 409,
                    (_, false) => 201,
                };
                Ok(Answer::new(status))
            })
            .collect())
    }
}

/// The bucket leaves to its provider how a request proves who is asking, which status means that
/// the proof was not accepted, and which statuses mean an upload was stored or was there already.
#[test]
fn a_provider_that_is_unlike_cloud_storage() -> Result<()> {
    let address = BucketAddress::parse("keyed://vault.example:8443/tmp").context("no `://`")??;
    let bucket = Bucket::new(address, Keyed::default(), KeyedService::default())?;
    let upload = |name: &str| {
        Ok(Upload {
            name: ObjectName::new(name)?,
            source: "unread".into(),
            check: Some(byte_sum(b"")),
        })
    };
    let requests: Vec<Upload> = ["new", "present"]
        .into_iter()
        .map(upload)
        .collect::<Result<_>>()?;
    let outcomes: Vec<_> = bucket
        .upload(&requests)?
        .into_iter()
        .map(|outcome| outcome.map_err(|error| error.kind()))
        .collect();
    assert_eq!(
        outcomes,
        [Ok(Uploaded::Created), Ok(Uploaded::AlreadyPresent)]
    );
    assert_eq!(
        *bucket.transport.keys.borrow(),
        ["key-0", "key-0", "key-1", "key-1"]
    );
    assert_eq!(
        bucket.transport.urls.borrow().last().map(String::as_str),
        Some("https://vault.example:8443/tmp/present")
    );
    Ok(())
}

/// An upload of a file that the transports of these tests do not read, which carries `check`.
fn upload(name: &str, check: Option<Digest>) -> Result<Upload> {
    Ok(Upload {
        name: ObjectName::new(name)?,
        source: "unread".into(),
        check,
    })
}

/// The provider says which checksum its service verifies, and the bucket sends an upload only
/// when it carries that one. So bytes that the service could not check are never stored, and the
/// other uploads of the batch go on.
#[test]
fn an_upload_carries_the_check_its_provider_asks_for() -> Result<()> {
    let address = BucketAddress::parse("keyed://vault.example:8443").context("no `://`")??;
    let keyed = Keyed {
        renewals: Cell::new(1),
        unverified: false,
    };
    let bucket = Bucket::new(address, keyed, KeyedService::default())?;
    assert_eq!(bucket.upload_check().algorithm(), Some("byte-sum"));
    let requests = [
        upload("unchecked", None)?,
        upload("summed", Some(byte_sum(b"abc")))?,
        upload("other", Some(Crc32c::of_bytes(b"abc").into()))?,
    ];
    let outcomes = bucket.upload(&requests)?;
    let kinds: Vec<_> = outcomes
        .iter()
        .map(|outcome| outcome.as_ref().map_err(Error::kind))
        .collect();
    assert_eq!(
        kinds,
        [
            Err(ErrorKind::Failed),
            Ok(&Uploaded::Created),
            Err(ErrorKind::Failed)
        ]
    );
    let refused = outcomes.first().and_then(|outcome| outcome.as_ref().err());
    assert_eq!(
        refused.map(ToString::to_string).as_deref(),
        Some(
            "the upload of unchecked does not carry the byte-sum of its bytes, which the storage \
             service checks an upload against"
        )
    );
    // 97 + 98 + 99 is 294, which is 38 and then 1 times 256.
    assert_eq!(
        *bucket.transport.sums.borrow(),
        [Some("byte-sum=[38, 1, 0, 0, 0, 0, 0, 0]".to_owned())]
    );
    Ok(())
}

/// A provider whose service does not check an upload is not sent a checksum, whatever the upload
/// carries.
#[test]
fn a_provider_that_asks_for_no_check_is_sent_none() -> Result<()> {
    let address = BucketAddress::parse("keyed://vault.example:8443").context("no `://`")??;
    let keyed = Keyed {
        renewals: Cell::new(1),
        unverified: true,
    };
    let bucket = Bucket::new(address, keyed, KeyedService::default())?;
    assert_eq!(bucket.upload_check().algorithm(), None);
    let requests = [
        upload("bare", None)?,
        upload("summed", Some(byte_sum(b"abc")))?,
    ];
    let outcomes = bucket.upload(&requests)?;
    assert!(outcomes.iter().all(Result::is_ok), "{outcomes:?}");
    assert_eq!(*bucket.transport.sums.borrow(), [None, None]);
    Ok(())
}

/// Cloud Storage checks the CRC-32C of an upload, so an upload without it is not sent.
#[test]
fn cloud_storage_refuses_an_upload_without_its_crc32c() -> Result<()> {
    let bucket = bucket(|_: &str, _: &str| (200, String::new()))?;
    assert_eq!(bucket.upload_check().algorithm(), Some("crc32c"));
    let outcomes = bucket.upload(&[Upload {
        name: ObjectName::new("a")?,
        source: "unread".into(),
        check: Some(Digest::sha256([0; 32])),
    }])?;
    let kinds: Vec<_> = outcomes
        .iter()
        .map(|o| o.as_ref().map_err(Error::kind))
        .collect();
    assert_eq!(kinds, [Err(ErrorKind::Failed)]);
    assert!(bucket.transport.sent.borrow().is_empty());
    Ok(())
}

/// What follows `://` in an address is checked by the provider, by the rules of its own service.
/// So each of two services refuses what the other takes.
#[test]
fn each_provider_checks_the_location_of_its_addresses() -> Result<()> {
    let refused = |text: &str| -> Result<String> {
        let address = BucketAddress::parse(text).context("no `://`")??;
        let built = if address.scheme == KEYED {
            Bucket::new(address, Keyed::default(), Short).err()
        } else {
            Bucket::new(address, GoogleCloudStorage::new(Counter::default()), Short).err()
        };
        let error = built.context("the bucket was built")?;
        assert_eq!(error.kind(), ErrorKind::Failed);
        Ok(error.to_string())
    };
    assert_eq!(
        refused("keyed://example-bucket")?,
        "example-bucket is not `<host>:<port>`"
    );
    assert_eq!(
        refused("gs://vault.example:8443")?,
        "\"vault.example:8443\" is not a bucket name"
    );
    assert_eq!(refused("gs://a")?, "\"a\" is not a bucket name");
    Ok(())
}
