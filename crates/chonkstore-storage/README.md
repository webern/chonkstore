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

| Trait         | What it does                               | What the crate has                       |
|---------------|--------------------------------------------|------------------------------------------|
| `Provider`    | speaks the API of one storage service      | `GoogleCloudStorage`, for `gs://`        |
| `Transport`   | sends HTTP requests                        | `Curl`, which runs the `curl` program    |
| `TokenSource` | gives an access token                      | `Gcloud`, which asks the Google Cloud CLI |

The provider writes the request for each operation, proves who is asking in the way its service
wants, and says what each answer means. The bucket sends a batch in runs, and when the provider says
the service did not accept who was asking, has the provider renew its sign-in and sends that request
once more. The transport knows nothing of any storage service.

To add a storage service, implement `Provider` for it, and add its scheme to `Scheme`. Its
provider decides how requests are authorized, so a service that signs each request with a key fits
as well as one that takes a token.

## Testing

`cargo test` runs the tests without a network, and without running `curl` or `gcloud`.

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
