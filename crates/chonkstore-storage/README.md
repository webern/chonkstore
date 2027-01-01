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

Object names are the caller's business. chonkstore names objects by the sha256 of their bytes, and
that naming is in the `chonkstore` crate. Another caller keeps its objects under a prefix of its
own.

A bucket is reached at a `BucketAddress`, such as `gs://<bucket>` or `gs://<bucket>/<root>`. The
text before `://` is the `Scheme`, which says which storage service the bucket is in. With a root,
every name is a name under it and nothing outside it is touched, so a trial runs the same code as
the real thing in a corner of the bucket.

## What a caller brings

A bucket is built from a provider and a transport. A provider whose service takes an access token
is built from a token source.

| Trait         | What it does                          | What the crate has                                 |
|---------------|---------------------------------------|----------------------------------------------------|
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

Each of the three is a trait, and a new one is a new type that implements it. The rest of the crate
does not change.

- A storage service: implement `Provider` for it, and add its scheme to `Scheme`. Its provider
  decides how requests are authorized, so a service that signs each request with a key fits as well
  as one that takes a token. `src/google/` is the one to read first.
- A way to sign in: implement `TokenSource`, which gives an access token and says how long it has
  left. The provider keeps the token and asks for a new one when it is about to expire or the
  service refuses it. `Gcloud` is the short example, and `SignIn` the long one.
- A way to send requests: implement `Transport`, which sends a batch of HTTP requests and gives an
  answer for each. It does not know which service it is talking to. `Curl` and `Https` are the two
  examples.

The tests of a provider run against a transport that the test writes, which answers from memory, so
they need no network. A new provider is tested the same way.

The `chonkstore` command chooses among them in one function, `open_bucket` in
`crates/chonkstore/src/store/open.rs`. It builds the provider for the scheme of the address, with
`Gcloud` and `Curl`. A new scheme gets an arm there. `TokenSource` and `Transport` are implemented
for a box, so a program can choose which to use when it runs.

A program with its own needs does not go through that function. It builds a `Bucket` from the
provider and the transport it brings, and hands it to `BucketStore::new` of the `chonkstore` crate.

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
