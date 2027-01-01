# chonkstore-storage

chonkstore-storage reads and adds objects in a bucket of a cloud storage service. The `chonkstore`
crate uses it to reach its bucket, and it is a crate of its own so that other tools can reach a
bucket the same way.

## What it does

A `Bucket` answers four questions about a batch of objects at once: which of them are there, what
their bytes are, whether these files can be added as new objects, and which names start with a
prefix. Each request of a batch is answered on its own, in the order asked.

It adds and never overwrites or deletes. An upload of a name the bucket has already is answered
`AlreadyPresent`, and the object stays as it was.

An upload carries a checksum of the bytes its caller read, and the storage service refuses bytes
that do not have it. So a file that changed after its caller hashed it, or bytes damaged on the
way, are not stored. Services verify different checksums, so the bucket says which one its service
takes, as an `UploadCheck`, and the caller computes that one while it reads the file.
`Algorithm::CRC32C` is the one this crate computes.

Object names are the caller's business. chonkstore names objects by the sha256 of their bytes, and
that naming is in the `chonkstore` crate. Another caller keeps its objects under a prefix of its
own.

A bucket is reached at a `BucketAddress`, such as `gs://<bucket>` or `gs://<bucket>/<root>`. The
text before `://` is the `Scheme`, which says which storage service the bucket is in. A scheme is
any lowercase text of the shape a URL gives one, so an address is read whether or not this crate has
a provider for its service.

What follows the scheme, up to the first slash, is the `BucketLocation`: where in the service the
bucket is. Its meaning belongs to the service. For Google Cloud Storage it is the name of a bucket,
and for another service it can be a host and a port, as in `sftp://nas.local:22/chonks`. The
provider checks it by the rules of its service when the bucket is built.

With a root, every name is a name under it and nothing outside it is touched, so a trial runs the
same code as the real thing in a corner of the bucket.

## What a caller brings

A bucket is built from a provider and a transport. A provider whose service takes an access token
is built from a token source.

| Trait         | What it does                          | What the crate has                                 |
|---------------|---------------------------------------|----------------------------------------------------|
| `Objects`     | does what a bucket does, by name      | `Bucket`, built from a provider and a transport    |
|               |                                       | `Local`, a bucket in a directory, for tests        |
| `Provider`    | speaks the API of one storage service | `GoogleCloudStorage`, for `gs://`                  |
| `Transport`   | sends HTTP requests                   | `Curl`, which runs the `curl` program              |
|               |                                       | `Https`, which sends from Rust                     |
| `TokenSource` | gives an access token                 | `Gcloud`, which asks the Google Cloud CLI          |
|               |                                       | `SignIn`, which signs a person in to Google        |

`Https` and `SignIn` are behind the cargo feature `https`, which is off by default. An app that
cannot run a program, as on a phone, signs in with `SignIn` and sends with `Https`. It uses the rest
of the crate as a program on a laptop does.

The provider writes the request for each operation, proves who is asking in the way its service
wants, and says what each answer means. The bucket sends a batch in runs, and when the provider says
the service did not accept who was asking, has the provider renew its sign-in and sends that request
once more. The transport knows nothing of any storage service.

## Adding a provider, a token source or a transport

A storage service is added at one of two levels, and each is a trait.

| Level      | What it is                                   | Use it when                               |
|------------|----------------------------------------------|-------------------------------------------|
| `Provider` | the requests of a service, and their answers | one operation is one HTTP request         |
| `Objects`  | what a bucket does with objects by name      | the service does not fit one request each |

`Provider` is the short way. The provider writes the HTTP request that asks its service for each
operation and says what the answer means. `Bucket` does the rest for it: it sends a batch in runs,
has a refused sign-in renewed and sends once more, keeps every name under the root of the address,
and reads the pages of a listing. Google Cloud Storage is reached this way, and so is any service
that answers whether an object is there, a download, an upload that does not overwrite and a page
of a listing with one request each.

`Objects` is for the rest. It has the four operations of a bucket, each on a batch of names: which
are there, download, upload if absent, and one page of a listing. Whoever implements it decides
how each is done, so an operation can take several requests, as an upload in parts does, or ask the
service where to send before it sends, or not be HTTP, as with SFTP. The trait says what its
callers rely on, such as an upload that leaves an object that is there as it was. A `Bucket` is an
`Objects`, and a caller written against the trait, as `BucketStore` of the `chonkstore` crate is,
takes either.

With a `Provider`, each of these is a new type that implements a trait, and the rest of the crate
does not change:

- A storage service: implement `Provider` for it, and choose the scheme of its addresses, which
  `Provider::scheme` gives. `Scheme::from_static("s3")` makes one, and as a constant it is checked
  when the program is compiled. `src/google/` is the one to read first. A provider decides three
  more things:
  - `Provider::place` checks what follows the scheme in an address by the rules of the service,
    and gives the type the provider writes its requests from, its `Provider::Place`.
  - How requests are authorized, so a service that signs each request with a key fits as well as
    one that takes a token.
  - `Provider::upload_check` says which checksum the service verifies an upload against:
    `UploadCheck::Sha256`, an `Algorithm` such as `Algorithm::CRC32C`, or `UploadCheck::Unverified`
    for a service that does not verify one. A checksum this crate does not compute is an
    `Algorithm` the provider makes from a `CheckHasher` of its own, which can be in the crate of
    the provider with the hash library it needs.
- A way to sign in: implement `TokenSource`, which gives an access token and says how long it has
  left. The provider keeps the token and asks for a new one when it is about to expire or the
  service refuses it. `Gcloud` is the short example, and `SignIn` the long one.
- A way to send requests: implement `Transport`, which sends a batch of HTTP requests and gives an
  `Answer` for each, made with `Answer::new` from the HTTP status. It does not know which service
  it is talking to. `Curl` and `Https` are the two examples.

The types a provider and a transport pass between them can be added to: `Action`, `Operation` and
`Answer` are marked `#[non_exhaustive]`. So a `match` on an `Action` or an `Operation` has an arm
for the ones it does not know, which gives an error, and an `Answer` is read by its fields.

The tests of a provider run against a transport that the test writes, which answers from memory, so
they need no network. A new provider is tested the same way.

None of these has to be in this crate. A crate of its own that depends on this one implements the
trait, and a `Bucket` takes it as it takes the ones here. An `Objects` is tested against a stand-in
for its service that the test writes.

### Having chonkstore use it

The `chonkstore` crate chooses what reaches a bucket by the scheme of its address. Its `Opener`
trait has two methods: `scheme`, which says which addresses an opener takes, and `open`, which
builds the store for one address and the settings that go with it. `Openers` is the set a program
chooses from. The default set is what the `chonkstore` command uses. It has `GcloudOpener`, which
opens `gs://` with `GoogleCloudStorage`, `Gcloud` and `Curl`, and `LocalOpener`, which opens
`local://` as a `Local`.

So a provider in another crate reaches chonkstore in three steps, none of which changes this
repository:

1. Implement `Provider` for the service, with a scheme of its own, or implement `Objects` when
   the service does not fit a provider.
2. Implement `Opener` for that scheme. Its `open` builds a `Bucket` from the provider and a
   transport, and hands it to `BucketStore::new`. An `Objects` is handed to `BucketStore::new` as
   it is.
3. In the program, open the store with `Openers::default().with(<the opener>)`. A `store.toml` that
   names an address of the new scheme then opens through it.

```rust
use chonkstore::storage::{Bucket, Curl};
use chonkstore::{
    BucketAddress, BucketStore, Error, ErrorKind, Opener, Openers, ProviderSettings, Result,
    Scheme, Store,
};

const S3: Scheme = Scheme::from_static("s3").expect("`s3` is a scheme");

struct S3Opener;

impl Opener for S3Opener {
    fn scheme(&self) -> Scheme {
        S3
    }

    fn open(
        &self,
        address: BucketAddress,
        settings: &mut ProviderSettings,
    ) -> Result<Box<dyn Store>> {
        // `S3Provider` is the `Provider` of step 1, whose `scheme` also gives `S3`.
        let provider = S3Provider::new(settings.take("endpoint"), settings.take("region"));
        let bucket = Bucket::new(address, provider, Curl)
            .map_err(|e| Error::new(ErrorKind::InvalidInput, "opening the store").with_source(e))?;
        Ok(Box::new(BucketStore::new(bucket)))
    }
}

let store = Openers::default().with(S3Opener).open(&repo, &locations)?;
```

The `settings` are what `store.toml` says beyond the address, in the one table it may have, which
is named for the scheme:

```toml
store = "s3://example-bucket"

[s3]
endpoint = "https://nas.example:9000"
region = "home"
```

The keys of the table are the opener's to name. It takes each key it knows with
`ProviderSettings::take`, and `Openers` refuses to open the store when a key is left, so a misspelt
key is reported and not passed over. An opener with no settings, as `GcloudOpener` is, takes none.
When `CHONKSTORE_STORE` names a bucket of the scheme that `store.toml` names, its opener is handed
the same table.

`store.toml` is committed, so a secret does not go in it. An opener takes a password, a key or a
token from wherever the machine keeps secrets, or signs a person in, as a `TokenSource` does.

An address whose scheme no opener of the set takes is an error that names the schemes the set does
take. A set has one opener for a scheme, and adding a second replaces the first. So a program that
reaches `gs://` its own way, with `SignIn` and `Https` say, adds its own opener for `Scheme::GS` in
place of `GcloudOpener`. `TokenSource` and `Transport` are implemented for a box, so an opener can
choose which to use when it runs.

A program can also leave `Openers` aside, build a `Bucket` from the provider and the transport it
brings, or an `Objects` of its own, and hand it to `BucketStore::new` itself.

## Signing in from an app

`SignIn` gives the app the address of the sign-in page of Google to show, and trades what comes back
for the tokens. The app brings a `Keep`, which stores one of them, the refresh token, between runs.
That belongs where the system keeps passwords.

`src/google/sign_in/mod.rs` starts with the steps and the documents they follow. The tests check
that no secret is in an error or in the log.

## Sending from Rust

`Https` is built on `ureq`, with `rustls` for TLS and `ring` for the cryptography under it. The
feature is off by default so that a program that sends with `Curl` does not compile a TLS library.

The certificate of a server is checked against the root certificates that Mozilla publishes, which
the crate `webpki-roots` compiles in. So the list of a program is as old as its build, and moving to
a newer `webpki-roots` is what renews it. A server whose certificate is refused is not asked a
second time.

`ureq` writes the bytes of each request to the `log` crate at the trace level, and the access token
is among them. So the feature `https` also compiles the trace level out of `log`. That holds for the
whole program: with `https` on, no crate in it can write a trace line through `log`. The other
levels of `log` work as before, and so does all of `tracing`.

## A bucket in a directory, for tests

`Local` is an `Objects` that keeps its objects as files, at an address that starts with
`local://`. It is for the tests of this crate and of the programs that use it. It does not need a
network or a sign-in, and the code under test runs as it does against a storage service.

It is built from an address and a directory. The bucket at `local://<name>` is the subdirectory
`<name>` of that directory, and an object is the file at its whole name below it, the root of the
address included. So a test reads what was uploaded with `std::fs`, or puts a file there.

```rust
use chonkstore_storage::{BucketAddress, Local};

let dir = tempfile::tempdir()?;
let address = BucketAddress::parse("local://example-bucket/tmp/run-1").ok_or("not a bucket")??;
let bucket = Local::new(address, dir.path())?;
```

It does what a storage service does where that costs little:

- An upload of a name that is there already is answered `AlreadyPresent`. Each object is put in
  place with a hard link, which fails when the name exists.
- It asks each upload for the CRC-32C of its bytes, and refuses bytes that do not have it.
- A listing comes in pages of a thousand names, in the order of the names. `Local::with_page_size`
  makes the pages small, so that a test with a few objects reads several.

It cannot fail on purpose: a test of what a program does when its bucket fails writes an `Objects`
or a `Transport` that fails. The documentation of `Local` says where a file system differs from a
storage service.

The `chonkstore` crate opens a `local://` address with `LocalOpener`, which is in its default set.
It takes the directory from `store.toml`:

```toml
store = "local://example-bucket"

[local]
dir = "/tmp/buckets"
```

## Testing

`cargo test` runs the tests without a network, and without running `curl` or `gcloud`. `Https` and
`SignIn` have their tests in the feature `https`, and they send to a server that the test starts on
the same machine, most of them over plain HTTP. One has a server whose certificate is not to be
trusted, and fails if certificates are not checked. They do not cover a TLS connection that
succeeds.

## Errors

Every failure is an `Error` with a `kind` that says what the caller can do.

| Kind           | What happened                                   | What to do                     |
|----------------|-------------------------------------------------|--------------------------------|
| `NotFound`     | the bucket does not have the object             | treat the object as absent     |
| `SignInNeeded` | no sign-in could be had, or the bucket refused it | ask the person to sign in    |
| `Denied`       | the account lacks the permission                | ask the owner of the bucket    |
| `Unavailable`  | the bucket was not reached, or said to wait     | send the same request later    |
| `Failed`       | anything else                                   | report it                      |

The text of an error is written for a person. The types underneath, such as an I/O error, are not
part of the interface of the crate.
