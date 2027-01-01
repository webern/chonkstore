# The chonkstore of a project

This is for the person who sets up and looks after the store of a project. `chonkstore --help`
explains the terms, the usual work, which store `CHONKSTORE_STORE` selects and where chonkstore
keeps its own files, and the `--help` of each command says the rest. This document covers what
`--help` does not: the description format, the bucket, access, backups and cleaning up.

The names here are placeholders: `<bucket>` for the bucket, `<project>` for its cloud project, and
`photos` for a chonk.

## The parts

A store has three parts:

- A private bucket that holds the bytes. Every object in it is named by the sha256 of its bytes and
  is not changed after it is written.
- The lock directory, `chonkstore/` in git. `store.toml` gives the address of the bucket. Each
  chonk has a description, `<chonk>.toml`, written by hand, and a lock file, `<chonk>.lock`,
  written by `chonkstore publish`. `backups.log` records each backup.
- The `chonkstore` command, which moves data between the bucket and the chonk tree, `.chonks/` at
  the top of each worktree.

The descriptions and the lock files are the records of the chonks. The `chonkstore` command keeps
them in git. A program built on the library can keep them somewhere else by implementing its
`Records` trait, and the lock directory then holds only `store.toml` and `backups.log`.

The start of the address says which storage service the bucket is in. The `chonkstore` command
opens `gs://`, which is Google Cloud Storage, and this document is about such a bucket. A program
built on the library can
[add another service](../crates/chonkstore-storage/README.md#having-chonkstore-use-it).

What follows `://` is for that service to read. For `gs://` it is the name of the bucket, and
another service reads whatever says where its bucket is, such as a host and a port.

A service that has to be told more than the address, the endpoint of its server say, takes it from
a table of `store.toml` that is named for the start of the address:

```toml
store = "s3://<bucket>"

[s3]
endpoint = "https://nas.example:9000"
```

Whatever opens the store says which keys its table has, and a key that nothing reads is an error.
The table of `gs://` is empty. `store.toml` is committed, so a password, a key or a token does not go in it.

The command also opens `local://<name>`, a bucket that is the directory `<name>` below the `dir`
of a `[local]` table. It is for tests, and data is not kept in it.

## Getting started on a machine

1. Install the [Google Cloud CLI](https://cloud.google.com/sdk/docs/install) and sign in once with
   `gcloud auth login`. chonkstore asks `gcloud` for a short-lived token whenever it needs one.
   There are no key files.
2. Ask the owner of the bucket to add your Google account, as the Access section says.
3. Run `chonkstore ls` to see what is there, and `chonkstore --help` for the usual work.

## The description of a chonk

A new chonk is a new directory under `.chonks/` and its description, `chonkstore/<chonk>.toml`,
written before its first publish:

```toml
about = "Scanned photo albums: originals, page images and metadata."   # required
source = "The family archive. Each album keeps its source in meta.json."   # required
cut = ["*"]               # every directory directly under the chonk is a cut point
ignore = [".DS_Store"]    # file names left out of a publish

[notes]                   # optional, one note per path
"album-a" = "Water damaged; pages 3 to 5 are missing."
```

A cut pattern matches directories relative to the chonk, and `*` matches one path component, so
`["scans/*", "prints/*/*"]` cuts at different depths. A file belongs to the deepest cut point above
it, or to the root cut point, `.`, when no cut point is above it. Keep cut points to tens or low
thousands of files: a listing is rewritten whole when one file below it changes.

Changing `cut` regroups the files at the next publish of the whole chonk. That uploads new listings
and no data.

## The bucket

A bucket in a cloud project of its own keeps its cost and its access apart from everything else.
This command creates one with settings that suit a store:

```bash
gcloud storage buckets create gs://<bucket> --project=<project> \
  --location=<region> --default-storage-class=STANDARD \
  --uniform-bucket-level-access --public-access-prevention --soft-delete-duration=0
```

| Setting                  | Value                     | Why                                              |
|--------------------------|---------------------------|--------------------------------------------------|
| Location                 | one region, near you      | Nearest is fastest, and one region is cheapest.  |
| Storage class            | Standard                  | Colder classes charge for each read.             |
| Access control           | Uniform bucket-level      | Access is granted on the whole bucket.           |
| Public access prevention | Enforced                  | Objects cannot be made public by mistake.        |
| Soft delete              | Off                       | A backup is the undo; see Cleaning up.           |
| Versioning               | Off (the default)         | Objects are not overwritten.                     |
| Lifecycle                | Delete `tmp/` after a day | The scratch area. The rest does not expire.      |

Inside the bucket, or under the root that `store.toml` names, `objects/sha256/<2 hex>/<sha256>` are
the bytes of the files and `listings/sha256/<2 hex>/<sha256>` are the listings. Nobody is expected
to browse it: `chonkstore ls` shows it by real path.

The sha256 in the name of an object is that of all the bytes of its file, however a store comes to
hold those bytes. A store that kept a large file as several pieces would still name it by the hash
of the whole file, so the listings and the lock files would not change.

`gcloud storage buckets describe gs://<bucket>` shows the settings, and
`gcloud storage buckets get-iam-policy gs://<bucket>` who may use it.

### A scratch area

A prefix whose objects expire is useful for tests and trials against the real bucket. With the
lifecycle rule below, everything under `gs://<bucket>/tmp/` is deleted once it is a day old. Each
trial writes under a prefix of its own, with `CHONKSTORE_STORE=gs://<bucket>/tmp/<run>`.

The rule is this JSON, saved to a file and applied with
`gcloud storage buckets update gs://<bucket> --lifecycle-file=<file>`:

```json
{"rule":[{"action":{"type":"Delete"},"condition":{"age":1,"matchesPrefix":["tmp/"]}}]}
```

A trial publish rewrites the lock files to name data the real store lacks. Put them back afterwards
with `git checkout -- chonkstore/`. chonkstore keeps its listing cache apart for each store, and
its record of what was fetched says which store it was written with, so switching stores cannot
produce a lock file that names data the store lacks.

## Access

Each person gets two roles on the bucket for their ordinary Google account. Storage Object Viewer
reads and lists, and Storage Object Creator adds. Neither allows deleting or overwriting, so the
storage service enforces write-once for them as well as chonkstore does. They do not need a cloud
project of their own.

To add a person, the owner runs:

```bash
gcloud storage buckets add-iam-policy-binding gs://<bucket> \
  --member=user:<google account> --role=roles/storage.objectViewer
gcloud storage buckets add-iam-policy-binding gs://<bucket> \
  --member=user:<google account> --role=roles/storage.objectCreator
```

The person then runs `gcloud auth login` on each machine, signing in as that account. To remove
someone, `remove-iam-policy-binding` takes the same arguments.

The Owners and Editors of the project can delete objects, through the bindings every bucket
carries, which `get-iam-policy` lists. For them write-once is enforced by chonkstore alone.

## Backups

The bucket could be lost, so each person is encouraged to keep a copy with `chonkstore backup`,
in a directory that a sync service or another disk keeps. Its `--help` shows how, and how to check
the copy.

The backup directory is a store itself, laid out as the bucket is. It holds every object ever
published, and not only what the main branch names. A second backup copies only what the bucket
gained since. Each backup also copies the lock directory into `backups/` in the directory, under
the day and the commit the repository is at, and appends a line to `chonkstore/backups.log`, whose
header comment names its fields. Commit the log,
so that anyone looking for lost data can see whose machine holds which copy.

A storage service charges for each byte downloaded, so the first backup of a large store can cost
more than months of storing it.

### Restoring

A restore is a copy between stores, and `chonkstore copy <from> <to>` makes one. Each of the two is
a directory laid out as the bucket is, such as a backup, or the address of a bucket. Its `--help`
has the details.

Into the bucket, the owner copies the backup back, and then a deep check confirms the result:

```bash
chonkstore copy <backup directory> gs://<bucket>
chonkstore check --deep
```

The copy adds what the bucket lacks, and does not overwrite or remove anything. It checks the size
and sha256 of each object before it uploads it, so a damaged file of the backup is named and not
copied. It can be run again, and one that stopped half way goes on from where it stopped.

The bytes pass through a directory on the machine, a gibibyte or so at a time, so the disk does
not have to hold the store. `--staging <directory>` puts it on a disk that has the room.

The same command moves a store to another bucket, `chonkstore copy gs://<old> gs://<new>`, and
copies a backup into a new directory, `chonkstore copy <backup directory> <new directory>`. Neither
writes to `backups.log`. A program calls `copy_store` of the library.

Try a restore into a prefix of the scratch area before it is needed:
`chonkstore copy <backup directory> gs://<bucket>/tmp/<run>`.

## Cleaning up

chonkstore does not have a deletion command, and objects outside a scratch area are not deleted
automatically. A project decides for itself how long to keep data that no commit needs, and its
owner deletes by hand. The steps below find what is unreferenced, with two years as the example.

Before starting, ask everyone to push their branches. A publish whose lock file is only on a
laptop names listings that git does not know about.

Decide which listings are kept first, and then which objects:

1. Every listing named by a lock file at any branch tip, tag or open pull-request head.
2. Every listing named by any commit in the last two years, merge commits included. Search every
   path a lock file has had, and not only the lock directory of today.
3. Every listing written to the bucket in the last two years, whether or not a commit names it. It
   may be a publish not yet pushed.
4. Every object named by any listing kept by the first three rules. The age of an object does not
   matter: publish reuses objects the store already has, so a new listing can name an old object.

Everything else is a candidate.

A sketch of the commands, to adapt and not to run as they are:

```bash
git clone --mirror <repository> repo.git                    # every ref, pull requests too
git -C repo.git log --all --diff-merges=separate --since=2.years -p -- '*.lock'  # lock lines
git -C repo.git grep -h -E '^[0-9a-f]{64} ' <refs> -- '*.lock'   # lock lines at each tip
gcloud storage ls -l 'gs://<bucket>/listings/**'            # listings, with their dates
gcloud storage rsync --recursive gs://<bucket>/listings listings   # to read kept listings
gcloud storage ls -l 'gs://<bucket>/objects/**'             # every object
```

A lock line starts with the sha256 of its listing, and a listing line with the sha256 of its
object. A lock line removed in a commit counts as named by that commit.

The deletion is permanent when soft delete and versioning are off, since the bucket does not keep a
copy.

- Take a backup first, and confirm that every candidate is present in it, with `test -f` on its
  path under the backup directory, before deleting anything.
- Run the deletion soon after collecting the refs, so that little is published in between.
- The owner runs the deletion in person. An agent working in the session of the owner has the
  rights of the owner, and does not run it.
- Then `chonkstore check --deep` on the main branch confirms the store still has what it names.

A commit whose data was deleted can still be fetched from a backup, with
`CHONKSTORE_STORE=<backup directory>`.
