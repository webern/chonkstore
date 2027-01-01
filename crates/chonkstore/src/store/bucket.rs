//! The store as a bucket of a storage service, reached through the `chonkstore-storage` crate,
//! which signs in, sends the requests and says what each answer means.
//!
//! What is here is the use chonkstore makes of the bucket: which objects it asks for, and the
//! checking of what comes back.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::Path;

use chonkstore_storage::{
    self as storage, Listed, ObjectName, Objects, Page, PageRequest, RUN, UploadCheck,
};

use super::{Checked, Download, Store, Stored, TransferError, Upload, Uploaded, place_all};
use crate::error::{Error, ErrorKind, Result, error};
use crate::model::{Key, Kind, Prefix, Sha256Hash};

/// Above this many keys, [`Store::exists`] lists the store instead of asking about each key.
/// Listing gives about a thousand names a request.
const MOST_HEADS: usize = 100;

/// The store in the bucket `B`, which is anything that does what a bucket does with objects by
/// name: a [`Bucket`](storage::Bucket) built from a provider and a transport, or another
/// [`Objects`] that reaches its storage service some other way.
///
/// The bucket holds objects by name and knows nothing of chonkstore. What is here is the use
/// chonkstore makes of it: the names of the keys, asking about many keys at once, and the
/// checking of every download before it is placed.
///
/// When the address of the bucket has a root, every name the store reads, writes and lists is
/// under it, as `<root>/objects/sha256/...`, and nothing outside it is touched.
///
/// The bucket refuses an upload whose object exists already, which is success here because the
/// same name means the same bytes. It also refuses bytes that do not have the checksum the upload
/// carries, so a file that changed after it was hashed is not stored under the wrong name. Which
/// checksum that is, the bucket says.
///
/// The bucket deals with an expired sign-in itself, as the [`Store`] trait asks. A
/// [`Bucket`](storage::Bucket) has its provider renew the sign-in and sends the transfer again
/// once.
///
/// # Examples
///
/// A store in Google Cloud Storage, signed in by the Google Cloud CLI and sent by `curl`:
///
/// ```
/// use chonkstore::storage::{Bucket, BucketAddress, Curl, Gcloud, GoogleCloudStorage};
/// use chonkstore::{Advice, BucketStore, Store};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let address = BucketAddress::parse("gs://example-bucket").ok_or("not a bucket")??;
/// let bucket = Bucket::new(address, GoogleCloudStorage::new(Gcloud), Curl)?;
/// let store = BucketStore::new(bucket).with_advice(Advice::gcloud());
/// assert_eq!(store.identity(), "gs://example-bucket");
/// # Ok(())
/// # }
/// ```
pub struct BucketStore<B> {
    bucket: B,
    advice: Advice,
}

/// What a person can do when a bucket turns them away, in words for them. A [`BucketStore`] puts
/// it in the [`TransferError`] of each transfer that was turned away.
///
/// Only whoever chose how the store signs in knows what to say, so the advice of a store is empty
/// until [`BucketStore::with_advice`] sets it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Advice {
    /// What to do when the bucket refuses the account that is signed in, for
    /// [`TransferError::Denied`].
    pub denied: String,
    /// What to do when the bucket does not accept the sign-in, for
    /// [`TransferError::Unauthorized`].
    pub unauthorized: String,
}

impl Advice {
    /// The advice for a person who signs in with the Google Cloud CLI.
    #[must_use]
    pub fn gcloud() -> Self {
        Self {
            denied: "Check which account `gcloud auth list` shows as active, and ask the owner \
                     of the bucket for access"
                .to_owned(),
            unauthorized: "Run `gcloud auth login`, and try again".to_owned(),
        }
    }
}

/// The object in a bucket that holds `key`.
fn object_name(key: &Key) -> Result<ObjectName> {
    ObjectName::new(&key.to_string()).map_err(|e| {
        error!(
            Bug,
            source = e,
            "the key {key} is not the name of an object"
        )
    })
}

/// What the kind of an error of the bucket is as a kind of this crate.
fn kind_of(error: &storage::Error) -> ErrorKind {
    match error.kind() {
        storage::ErrorKind::NotFound => ErrorKind::NotFound,
        storage::ErrorKind::SignInNeeded => ErrorKind::SignInNeeded,
        storage::ErrorKind::Denied => ErrorKind::Denied,
        _ => ErrorKind::Unavailable,
    }
}

/// The failure of a whole batch: `doing` says what the store was doing, and the error of the
/// bucket is the source.
fn batch_error(doing: &str, error: storage::Error) -> Error {
    Error::new(kind_of(&error), doing).with_source(error)
}

/// Sets the outcome at `place` in `outcomes`, which every caller knows to be there.
fn set<T>(outcomes: &mut [T], place: usize, outcome: T) {
    if let Some(slot) = outcomes.get_mut(place) {
        *slot = outcome;
    }
}

impl<B: Objects> BucketStore<B> {
    /// The store in `bucket`, which the caller built: from the provider and the transport it
    /// chose, or as an [`Objects`] of its own.
    pub fn new(bucket: B) -> Self {
        Self {
            bucket,
            advice: Advice::default(),
        }
    }

    /// The same store, telling a person it turns away what `advice` says.
    #[must_use]
    pub fn with_advice(mut self, advice: Advice) -> Self {
        self.advice = advice;
        self
    }

    /// What an error of the bucket means for one transfer. The three kinds the store has words
    /// of its own for keep them, and the rest are shown as the bucket described them.
    fn transfer_error(&self, error: &storage::Error) -> TransferError {
        match error.kind() {
            storage::ErrorKind::NotFound => TransferError::NotFound,
            storage::ErrorKind::Denied => TransferError::Denied {
                advice: self.advice.denied.clone(),
            },
            storage::ErrorKind::SignInNeeded => TransferError::Unauthorized {
                advice: self.advice.unauthorized.clone(),
            },
            _ => TransferError::Other(error.to_string()),
        }
    }

    /// The failure of a question that the bucket had to answer in full, when one of its answers
    /// was the error `error`. `doing` says what was asked.
    fn refused(&self, doing: impl fmt::Display, error: &storage::Error) -> Error {
        Error::new(
            kind_of(error),
            format!("{doing}: {}", self.transfer_error(error)),
        )
    }

    /// Every name the bucket has under each of `prefixes`, with its size, asking for the first page
    /// of all of them at once, then the next page of each that has one, and so on.
    fn list_names(&self, prefixes: &[String]) -> Result<Vec<Listed>> {
        let mut names = Vec::new();
        let mut pending: Vec<PageRequest> = prefixes
            .iter()
            .map(|prefix| PageRequest {
                prefix: prefix.clone(),
                after: None,
            })
            .collect();
        while !pending.is_empty() {
            let pages = self.pages(&pending)?;
            pending = pending
                .into_iter()
                .zip(pages)
                .filter_map(|(asked, page)| {
                    names.extend(page.objects);
                    page.next.map(|next| PageRequest {
                        prefix: asked.prefix,
                        after: Some(next),
                    })
                })
                .collect();
        }
        Ok(names)
    }

    /// One page of each of `requests`, all of which the bucket has to give for any to count.
    fn pages(&self, requests: &[PageRequest]) -> Result<Vec<Page>> {
        let answers = self
            .bucket
            .list_pages(requests)
            .map_err(|e| batch_error("listing the store", e))?;
        requests
            .iter()
            .zip(answers)
            .map(|(request, page)| {
                page.map_err(|error| {
                    let address = self.bucket.address();
                    let doing = format!(
                        "listing {} in the bucket {}",
                        address.full_name(&request.prefix),
                        address.location
                    );
                    self.refused(doing, &error)
                })
            })
            .collect()
    }

    /// Which of `keys` the store has, found by listing every kind among them. It is how
    /// [`Store::exists`] answers for many keys.
    fn exists_by_listing(&self, keys: &[Key]) -> Result<BTreeSet<Key>> {
        let kinds: BTreeSet<Kind> = keys.iter().map(|key| key.kind).collect();
        let mut present = BTreeSet::new();
        for kind in kinds {
            let stored = self.list(Prefix { kind, shard: None })?;
            present.extend(stored.into_iter().map(|stored| stored.key));
        }
        Ok(keys
            .iter()
            .filter(|key| present.contains(key))
            .copied()
            .collect())
    }

    /// Asks the bucket for one run of downloads, checks and places those that came, and sets the
    /// outcome of each in `outcomes`. Each entry of `run` is the place of a request in `requests`
    /// and what the bucket is asked for it.
    fn download_run(
        &self,
        requests: &[Download],
        run: &[(usize, storage::Download)],
        outcomes: &mut [Result<Checked, TransferError>],
    ) -> Result<()> {
        let asked: Vec<storage::Download> = run.iter().map(|(_, asked)| asked.clone()).collect();
        let answers = self
            .bucket
            .download(&asked)
            .map_err(|e| batch_error("downloading from the store", e))?;
        let mut placing: Vec<(usize, &Download, &Path)> = Vec::new();
        for ((place, asked), answer) in run.iter().zip(answers) {
            let Some(request) = requests.get(*place) else {
                continue;
            };
            match answer {
                Ok(()) => placing.push((*place, request, asked.into.as_path())),
                Err(error) => set(outcomes, *place, Err(self.transfer_error(&error))),
            }
        }
        let pairs: Vec<(&Download, &Path)> = placing
            .iter()
            .map(|(_, request, temp)| (*request, *temp))
            .collect();
        for ((place, _, _), placed) in placing.iter().zip(place_all(&pairs)) {
            set(outcomes, *place, placed);
        }
        Ok(())
    }

    /// Every name under `prefix`, which names a whole kind. One request lists it when it fits on
    /// one page. A kind larger than that is listed again as its 256 shards, all at once, so that
    /// their pages come in parallel and not one after another.
    fn list_kind(&self, prefix: Prefix) -> Result<Vec<Listed>> {
        let first = PageRequest {
            prefix: prefix.to_string(),
            after: None,
        };
        let page = self
            .pages(&[first])?
            .pop()
            .ok_or_else(|| error!(Bug, "the bucket gave no page"))?;
        if page.next.is_none() {
            return Ok(page.objects);
        }
        let shards: Vec<String> = (0..=u8::MAX)
            .map(|shard| {
                let shard = Prefix {
                    kind: prefix.kind,
                    shard: Some(shard),
                };
                shard.to_string()
            })
            .collect();
        self.list_names(&shards)
    }
}

/// The key of `kind` that `listed` is, or `None` for anything that is not at the name its hash
/// gives, which is not a key of the store.
fn stored(kind: Kind, listed: &Listed) -> Option<Stored> {
    let name = listed.name.as_str();
    let hash: Sha256Hash = name.rsplit('/').next()?.parse().ok()?;
    let key = Key { kind, hash };
    (key.to_string() == name).then_some(Stored {
        key,
        size: listed.size,
    })
}

impl<B: Objects> Store for BucketStore<B> {
    /// The address of the bucket: `gs://<bucket>`, or `gs://<bucket>/<root>` for a store under a
    /// root.
    fn identity(&self) -> String {
        self.bucket.address().to_string()
    }

    fn exists(&self, keys: &[Key]) -> Result<BTreeSet<Key>> {
        if keys.len() > MOST_HEADS {
            return self.exists_by_listing(keys);
        }
        let objects: Vec<ObjectName> = keys.iter().map(object_name).collect::<Result<_>>()?;
        let answers = self
            .bucket
            .exists(&objects)
            .map_err(|e| batch_error("asking the store what it has", e))?;
        let mut present = BTreeSet::new();
        for (key, answer) in keys.iter().zip(answers) {
            match answer {
                Ok(true) => {
                    present.insert(*key);
                }
                Ok(false) => {}
                Err(error) => {
                    return Err(self.refused(format!("asking the bucket for {key}"), &error));
                }
            }
        }
        Ok(present)
    }

    /// The downloads are asked for [`RUN`] at a time, and those of each run are checked and placed
    /// as soon as the run is over, so a stop later on does not lose any of them. Every temp file
    /// is removed, whatever happens.
    fn download(&self, requests: &[Download]) -> Result<Vec<Result<Checked, TransferError>>> {
        let objects: Vec<ObjectName> = requests
            .iter()
            .map(|request| object_name(&request.key))
            .collect::<Result<_>>()?;
        let mut outcomes: Vec<Result<Checked, TransferError>> = Vec::with_capacity(requests.len());
        // The requests that are sent, by place in `requests`, and what the bucket is asked for
        // each: the object, into the temp file of the request.
        let mut sent: Vec<(usize, storage::Download)> = Vec::with_capacity(requests.len());
        for (place, (request, name)) in requests.iter().zip(objects).enumerate() {
            let prepared = match request.destination.parent() {
                Some(dir) => fs::create_dir_all(dir),
                None => Ok(()),
            };
            if let Err(error) = prepared {
                outcomes.push(Err(error.into()));
                continue;
            }
            let into = request.temp.clone();
            sent.push((place, storage::Download { name, into }));
            outcomes.push(Err(TransferError::Other("it was not sent".to_owned())));
        }
        let exchanged = sent
            .chunks(RUN)
            .try_for_each(|run| self.download_run(requests, run, &mut outcomes));
        // A temp file that was not placed is of no use.
        for (_, asked) in &sent {
            let _ = fs::remove_file(&asked.into);
        }
        exchanged?;
        Ok(outcomes)
    }

    /// The checksum the bucket says its storage service verifies.
    fn upload_check(&self) -> UploadCheck {
        self.bucket.upload_check()
    }

    fn upload(&self, requests: &[Upload]) -> Result<Vec<Result<Uploaded, TransferError>>> {
        let uploads: Vec<storage::Upload> = requests
            .iter()
            .map(|request| {
                Ok(storage::Upload {
                    name: object_name(&request.key)?,
                    source: request.source.clone(),
                    check: request.check.clone(),
                })
            })
            .collect::<Result<_>>()?;
        Ok(self
            .bucket
            .upload(&uploads)
            .map_err(|e| batch_error("uploading to the store", e))?
            .into_iter()
            .map(|outcome| outcome.map_err(|error| self.transfer_error(&error)))
            .collect())
    }

    fn list(&self, prefix: Prefix) -> Result<Vec<Stored>> {
        let names = if prefix.shard.is_some() {
            self.list_names(&[prefix.to_string()])?
        } else {
            self.list_kind(prefix)?
        };
        let mut stored: Vec<Stored> = names
            .iter()
            .filter_map(|listed| stored(prefix.kind, listed))
            .collect();
        stored.sort();
        Ok(stored)
    }
}

#[cfg(test)]
mod test {
    use std::cell::{Cell, RefCell};
    use std::error::Error as _;
    use std::fs;
    use std::rc::Rc;
    use std::time::Duration;

    use anyhow::{Context, Result};
    use chonkstore_storage::{
        Action, Answer, Bucket, BucketAddress, BucketLocation, BucketRoot, Crc32c, Error,
        ErrorKind, GoogleCloudStorage, RUN, Request, Scheme, Token, TokenSource, Transport,
    };

    use super::{Advice, BucketStore};
    use crate::model::{Key, Kind, Prefix, Sha256Hash, shared_temp_path};
    use crate::store::{Download, Store, Stored, TransferError, Upload, Uploaded};

    /// Gives `token-1`, `token-2` and so on, one more each time it is asked, and fails once it
    /// has given `last`, when there is one.
    #[derive(Default)]
    struct Counter {
        given: Rc<Cell<u32>>,
        last: Option<u32>,
    }

    impl TokenSource for Counter {
        fn token(&self) -> Result<Token, Error> {
            if self.last.is_some_and(|last| self.given.get() >= last) {
                return Err(Error::new(
                    ErrorKind::SignInNeeded,
                    "run `gcloud auth login`",
                ));
            }
            self.given.set(self.given.get() + 1);
            Ok(Token {
                secret: format!("token-{}", self.given.get()),
                expires_in: Some(Duration::from_secs(3600)),
            })
        }
    }

    /// Every batch of requests a [`Fake`] was given, in order.
    type Sent = Rc<RefCell<Vec<Vec<Request>>>>;

    /// A transport that answers each request with what `answer` says for its URL and token,
    /// writing the body to the file of a `GET`, and keeps every batch it was given.
    struct Fake<F> {
        answer: F,
        sent: Sent,
    }

    impl<F: Fn(&str, &str) -> (u16, String)> Transport for Fake<F> {
        fn send(&self, requests: &[Request]) -> Result<Vec<Result<Answer, Error>>, Error> {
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

    /// A store in the bucket `example-bucket` whose requests `answer` answers, with the count of
    /// the tokens it has asked for and the batches it has sent.
    struct Faked<F> {
        store: BucketStore<Bucket<GoogleCloudStorage<Counter>, Fake<F>>>,
        tokens_given: Rc<Cell<u32>>,
        sent: Sent,
    }

    fn faked<F: Fn(&str, &str) -> (u16, String)>(
        root: Option<&str>,
        last_token: Option<u32>,
        answer: F,
    ) -> Result<Faked<F>> {
        let tokens_given = Rc::new(Cell::new(0));
        let sent = Sent::default();
        Ok(Faked {
            store: BucketStore::new(Bucket::new(
                BucketAddress {
                    scheme: Scheme::GS,
                    location: BucketLocation::new("example-bucket")?,
                    root: root.map(BucketRoot::new).transpose()?,
                },
                GoogleCloudStorage::new(Counter {
                    given: tokens_given.clone(),
                    last: last_token,
                }),
                Fake {
                    answer,
                    sent: sent.clone(),
                },
            )?)
            .with_advice(Advice::gcloud()),
            tokens_given,
            sent,
        })
    }

    fn object(bytes: &[u8]) -> Key {
        Key {
            kind: Kind::Object,
            hash: Sha256Hash::of_bytes(bytes),
        }
    }

    /// What the store says for each kind of failure the bucket reports.
    #[test]
    fn what_the_buckets_errors_mean() -> Result<()> {
        let answer = |_: &str, _: &str| (200, String::new());
        let advised = faked(None, None, answer)?.store;
        let said = |kind: ErrorKind| {
            advised
                .transfer_error(&Error::new(kind, "HTTP 500"))
                .to_string()
        };
        assert!(said(ErrorKind::SignInNeeded).contains("gcloud auth login"));
        assert!(said(ErrorKind::Denied).contains("gcloud auth list"));
        assert!(matches!(
            advised.transfer_error(&Error::new(ErrorKind::NotFound, "gone")),
            TransferError::NotFound
        ));
        assert_eq!(said(ErrorKind::Failed), "the store answered: HTTP 500");
        assert_eq!(said(ErrorKind::Unavailable), "the store answered: HTTP 500");

        // A store that was not told how its person signs in says what happened and no more.
        let plain = advised.with_advice(Advice::default());
        assert_eq!(
            plain
                .transfer_error(&Error::new(ErrorKind::Denied, "HTTP 403"))
                .to_string(),
            "the store refused: the signed-in account lacks permission"
        );
        Ok(())
    }

    /// A token that has expired gets a 401. The bucket asks for a new token and sends only that
    /// transfer again, and both downloads are checked and placed.
    #[test]
    fn a_401_gets_a_new_token_and_one_retry() -> Result<()> {
        let faked = faked(None, None, |url: &str, token: &str| {
            if url.ends_with(&object(b"late").hash.to_string()) && token == "token-1" {
                (401, "expired".to_owned())
            } else if url.ends_with(&object(b"late").hash.to_string()) {
                (200, "late".to_owned())
            } else {
                (200, "early".to_owned())
            }
        })?;
        let dir = tempfile::tempdir()?;
        let requests = [
            Download {
                key: object(b"early"),
                size: Some(5),
                temp: shared_temp_path(&dir.path().join("a/early")),
                destination: dir.path().join("a/early"),
                flush: true,
            },
            Download {
                key: object(b"late"),
                size: Some(4),
                temp: shared_temp_path(&dir.path().join("late")),
                destination: dir.path().join("late"),
                flush: true,
            },
        ];
        let outcomes = faked.store.download(&requests)?;
        assert!(outcomes.iter().all(Result::is_ok), "{outcomes:?}");
        assert_eq!(fs::read(dir.path().join("a/early"))?, b"early");
        assert_eq!(fs::read(dir.path().join("late"))?, b"late");
        let sent = faked.sent.borrow();
        let batches: Vec<usize> = sent.iter().map(Vec::len).collect();
        assert_eq!(batches, [2, 1]);
        let retried = sent.get(1).and_then(|batch| batch.first());
        let retried = retried.context("no retry")?;
        assert_eq!(header(retried, "Authorization"), Some("Bearer token-2"));
        assert!(retried.url.ends_with(&object(b"late").to_string()));
        // Nothing but the two files is left behind.
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }

    /// A sign-in lost part way stops the batch once, keeping what the runs before it placed and
    /// leaving no temp file behind. Here the token expires after the first run, and no new one
    /// can be had.
    #[test]
    fn a_lost_sign_in_stops_the_batch() -> Result<()> {
        let names: Vec<String> = (0..=RUN).map(|n| format!("file{n}")).collect();
        let by_hash: std::collections::BTreeMap<String, String> = names
            .iter()
            .map(|name| (object(name.as_bytes()).hash.to_string(), name.clone()))
            .collect();
        let answered = Cell::new(0);
        let faked = faked(None, Some(1), move |url: &str, _: &str| {
            answered.set(answered.get() + 1);
            if answered.get() > RUN {
                return (401, String::new());
            }
            let hash = url.rsplit('/').next().unwrap_or_default();
            (200, by_hash.get(hash).cloned().unwrap_or_default())
        })?;
        let dir = tempfile::tempdir()?;
        let requests: Vec<Download> = names
            .iter()
            .map(|name| Download {
                key: object(name.as_bytes()),
                size: None,
                temp: shared_temp_path(&dir.path().join(name)),
                destination: dir.path().join(name),
                flush: true,
            })
            .collect();
        let error = faked
            .store
            .download(&requests)
            .err()
            .context("it went on")?;
        assert_eq!(error.kind(), crate::ErrorKind::SignInNeeded);
        let cause = error.source().context("the error has no source")?;
        assert!(cause.to_string().contains("gcloud auth login"), "{cause}");
        // The first run's files are in place, and nothing else is in the directory.
        assert_eq!(fs::read_dir(dir.path())?.count(), RUN);
        assert_eq!(fs::read_to_string(dir.path().join("file0"))?, "file0");
        Ok(())
    }

    /// A token refused even when new is a failure of that transfer, and the others go on.
    #[test]
    fn a_second_401_is_unauthorized() -> Result<()> {
        let faked = faked(None, None, |_: &str, _: &str| (401, String::new()))?;
        let dir = tempfile::tempdir()?;
        let outcomes = faked.store.download(&[Download {
            key: object(b"x"),
            size: None,
            temp: shared_temp_path(&dir.path().join("x")),
            destination: dir.path().join("x"),
            flush: true,
        }])?;
        assert!(matches!(
            outcomes.as_slice(),
            [Err(TransferError::Unauthorized { .. })]
        ));
        assert_eq!(faked.tokens_given.get(), 2);
        assert_eq!(fs::read_dir(dir.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn statuses() -> Result<()> {
        let present = object(b"present");
        let faked = faked(None, None, move |url: &str, _: &str| {
            let status = if url.ends_with(&present.hash.to_string()) {
                412
            } else if url.ends_with(&object(b"denied").hash.to_string()) {
                403
            } else {
                200
            };
            (status, String::new())
        })?;
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source");
        fs::write(&source, b"anything")?;
        let upload = |key: Key| Upload {
            key,
            source: source.clone(),
            check: Some(Crc32c::of_bytes(b"123456789").into()),
        };
        let outcomes = faked.store.upload(&[
            upload(object(b"new")),
            upload(present),
            upload(object(b"denied")),
        ])?;
        assert!(
            matches!(
                outcomes.as_slice(),
                [
                    Ok(Uploaded::Created),
                    Ok(Uploaded::AlreadyPresent),
                    Err(TransferError::Denied { .. })
                ]
            ),
            "{outcomes:?}"
        );
        {
            let sent = faked.sent.borrow();
            let first = sent.first().and_then(|batch| batch.first());
            let first = first.context("nothing was sent")?;
            assert_eq!(header(first, "x-goog-if-generation-match"), Some("0"));
            // The CRC-32C of "123456789", most significant byte first, in base64.
            assert_eq!(header(first, "x-goog-hash"), Some("crc32c=4waSgw=="));
        }

        // Downloaded bytes that are not what the key names are refused.
        let outcomes = faked.store.download(&[Download {
            key: object(b"something else"),
            size: None,
            temp: shared_temp_path(&dir.path().join("wrong")),
            destination: dir.path().join("wrong"),
            flush: true,
        }])?;
        assert!(matches!(
            outcomes.as_slice(),
            [Err(TransferError::WrongHash { .. })]
        ));
        assert!(!dir.path().join("wrong").exists());
        Ok(())
    }

    /// A whole kind that fits on one page is listed with one request.
    #[test]
    fn a_small_kind_is_one_request() -> Result<()> {
        let a = object(b"a");
        let b = object(b"b");
        let faked = faked(None, None, move |url: &str, _: &str| {
            let body = if url.ends_with("prefix=objects%2Fsha256%2F") {
                format!(
                    "<ListBucketResult><Contents><Key>{a}</Key><Size>1</Size></Contents>\
                     <Contents><Key>{b}</Key><Size>2</Size></Contents></ListBucketResult>"
                )
            } else {
                "<ListBucketResult></ListBucketResult>".to_owned()
            };
            (200, body)
        })?;
        let mut expected = vec![Stored { key: a, size: 1 }, Stored { key: b, size: 2 }];
        expected.sort();
        assert_eq!(
            faked.store.list(Prefix {
                kind: Kind::Object,
                shard: None,
            })?,
            expected
        );
        let batches: Vec<usize> = faked.sent.borrow().iter().map(Vec::len).collect();
        assert_eq!(batches, [1]);
        Ok(())
    }

    /// A whole kind with more than one page is listed again by shard, every shard at once in runs
    /// that share one token, following continuation tokens.
    #[test]
    fn a_large_kind_lists_every_shard_and_page() -> Result<()> {
        let a = object(b"a");
        let b = object(b"b");
        let faked = faked(None, None, move |url: &str, _: &str| {
            let page = |names: &[String], next: Option<&str>| {
                let mut xml = String::from("<ListBucketResult>");
                if let Some(next) = next {
                    xml += "<IsTruncated>true</IsTruncated>";
                    xml += &["<NextContinuationToken>", next, "</NextContinuationToken>"].concat();
                }
                for name in names {
                    xml += &["<Contents><Key>", name, "</Key><Size>3</Size></Contents>"].concat();
                }
                xml.push_str("</ListBucketResult>");
                xml
            };
            let shard =
                |key: &Key| format!("prefix=objects%2Fsha256%2F{:02x}%2F", key.hash.shard());
            let body = if url.ends_with("prefix=objects%2Fsha256%2F") {
                page(&[a.to_string()], Some("whole"))
            } else if url.contains(&shard(&a)) && !url.contains("continuation-token") {
                page(
                    &[a.to_string(), "objects/sha256/ca/not-a-key".to_owned()],
                    Some("t+1"),
                )
            } else if url.contains(&shard(&a)) && url.ends_with("continuation-token=t%2B1") {
                page(&[b.to_string()], None)
            } else {
                page(&[], None)
            };
            (200, body)
        })?;
        let keys = faked.store.list(Prefix {
            kind: Kind::Object,
            shard: None,
        })?;
        let mut expected = vec![Stored { key: a, size: 3 }, Stored { key: b, size: 3 }];
        expected.sort();
        assert_eq!(keys, expected);
        // The whole kind's first page, then 256 first pages in two runs, then one second page.
        let batches: Vec<usize> = faked.sent.borrow().iter().map(Vec::len).collect();
        assert_eq!(batches, [1, 200, 56, 1]);
        assert_eq!(faked.tokens_given.get(), 1);
        Ok(())
    }

    /// A listing the bucket refuses says which prefix it was and what to do.
    #[test]
    fn a_refused_listing_names_its_prefix() -> Result<()> {
        let faked = faked(None, None, |_: &str, _: &str| (403, String::new()))?;
        let refused = faked.store.list(Prefix {
            kind: Kind::Listing,
            shard: None,
        });
        let error = refused.err().context("it was listed")?;
        assert_eq!(error.kind(), crate::ErrorKind::Denied);
        let message = error.to_string();
        assert!(
            message.starts_with(
                "denied: listing listings/sha256/ in the bucket example-bucket: the store refused"
            ),
            "{message}"
        );
        let asked = faked.store.exists(&[object(b"a")]);
        let message = asked.err().context("it was answered")?.to_string();
        let expected = format!(
            "denied: asking the bucket for {}: the store refused",
            object(b"a")
        );
        assert!(message.starts_with(&expected), "{message}");
        Ok(())
    }

    /// A store under a root is another store than the one at the top of its bucket.
    #[test]
    fn a_root_is_part_of_a_store_s_identity() -> Result<()> {
        let answer = |_: &str, _: &str| (200, String::new());
        assert_eq!(
            faked(None, None, answer)?.store.identity(),
            "gs://example-bucket"
        );
        assert_eq!(
            faked(Some("tmp/run-1"), None, answer)?.store.identity(),
            "gs://example-bucket/tmp/run-1"
        );
        Ok(())
    }
}
