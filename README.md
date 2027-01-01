# chonkstore

chonkstore keeps data that is too large for git in a bucket, where every object is named by the
sha256 of its bytes. Git holds small lock files that say which objects a commit needs. It is for
data such as training corpora: large, changed now and then, and wanted by the code at a known
version.

It is a command, `chonkstore`, and a Rust library of the same name that does everything the command
does.

## How it works

A chonk is a named tree of files, such as `photos`. A repository that uses chonkstore has two
directories for it:

```text
chonkstore/            the lock directory, in git
  store.toml           the address of the bucket
  photos.toml          the description of the chonk `photos`, written by hand
  photos.lock          its lock file, written by `chonkstore publish`
.chonks/               the chonk tree, which git ignores
  photos/...           the fetched files of `photos`, as ordinary files
```

A chonk is cut into cut points, each a directory that is tracked as one unit. The lock file has one
line per cut point, which names a listing in the bucket, and the listing names every file below the
cut point. So a lock file stays small however many files the chonk has, and a person fetches only
the cut points they need.

chonkstore adds objects to the bucket. It does not overwrite or delete one, so a commit from last
year still fetches the files it named.

## Install

```sh
cargo install chonkstore
```

It runs `git`, and `curl` to reach a bucket. A `gs://` bucket also needs the
[Google Cloud CLI](https://cloud.google.com/sdk/docs/install), which chonkstore asks for an access
token.

## Setting up a store

1. Create a bucket. [The chonkstore of a project](docs/chonkstore.md) has the settings that suit
   one, and how to give people access.
2. Write `chonkstore/store.toml` at the top of the repository, and commit it:

   ```toml
   store = "gs://<bucket>"
   ```

   `gs://<bucket>/<root>` keeps the store under a prefix of the bucket.
3. Add `.chonks/` to `.gitignore`.
4. On each machine, sign in once with `gcloud auth login`. There are no key files.

The environment variable `CHONKSTORE_STORE` names another store for one command: a directory laid
out as the bucket is, or the address of a bucket. A store in a directory works without a bucket or a
sign-in, so it is the way to try chonkstore out:

```sh
CHONKSTORE_STORE=/tmp/store chonkstore status
```

`--lock-dir` and `--tree-dir`, or `CHONKSTORE_LOCK_DIR` and `CHONKSTORE_TREE_DIR`, name other
directories than `chonkstore/` and `.chonks/`.

## The usual work

A new chonk is a new directory under `.chonks/` and a description, `chonkstore/<chonk>.toml`:

```toml
about = "Scanned photo albums: originals and page images."
source = "The family archive."
cut = ["*"]
```

Then:

```sh
chonkstore status                 # what changed, and how much a publish would upload
chonkstore publish                # upload the changes, then rewrite the lock files
git add chonkstore/photos.lock chonkstore/photos.toml
git commit -m "add the photos"
```

Someone else, after pulling that commit:

```sh
chonkstore ls                     # every chonk, with its size and file count
chonkstore ls photos              # the cut points of `photos`
chonkstore fetch photos/album-a   # download one cut point into .chonks/photos/album-a
```

They edit, add and delete files under `.chonks/` as ordinary files, and publish the same way.
After a pull moves a lock file, `status` and `publish` stop and ask for a fetch of the cut points
that moved, so a publish does not undo the change of someone else.

What was fetched into a chonk is recorded in its local index, `.chonks/.chonkstore/<chonk>.index`.
A command that finds that file in a format it does not read, as another version of chonkstore can
leave it, stops and names it. Delete the file and fetch again: the fetch hashes the files that are
there and downloads only the ones that are missing.

| Command   | What it does                                                         |
|-----------|----------------------------------------------------------------------|
| `ls`      | lists the store by real path, with sizes and file counts             |
| `fetch`   | downloads parts of the store into the chonk tree                     |
| `status`  | shows what differs between the chonk tree and the lock files         |
| `publish` | uploads what changed, then rewrites the lock files                   |
| `drop`    | removes fetched files to free disk space, without deleting anything  |
| `check`   | confirms that the store has everything the lock files name           |
| `backup`  | makes a directory a copy of the store, copying only what it lacks    |
| `copy`    | copies one store into another, such as a backup into a bucket        |

`chonkstore --help` explains the terms and the work in full, and `chonkstore <command> --help` each
command, with examples.

## The library

The `chonkstore` crate has a function for each command, which returns a report to read or print,
and the types under them. Its documentation starts with an example. The
[`chonkstore-storage`](crates/chonkstore-storage/README.md) crate reaches the bucket.

The command is behind the cargo feature `cli`, which is on by default, so that
`cargo install chonkstore` builds it. A program that uses the library alone turns the feature off,
and does not compile the command or the crates only the command uses, such as `clap`:

```sh
cargo add chonkstore --no-default-features
```

The storage service of a store is chosen by the scheme of its address, and `gs://` is the one
chonkstore comes with. Another service, a way to sign in or a way to send requests is added from any
crate, without a change to this repository: the crate implements the `Opener` trait for its scheme,
and a program gives it to `Openers` when it opens the store. The README of `chonkstore-storage` has
the steps.

chonkstore also opens `local://`, a bucket that is a directory of the machine, which is for tests.
A program built on the library points the settings of a test repository at a temp directory, and
its tests do not need a network or a sign-in.

The descriptions and the lock lines of the chonks are reached through the `Records` trait.
`GitRecords` keeps them as the files in git this README describes, and a program hands it to each
command in the `Workspace`. A program that keeps them somewhere else, such as a database,
implements `Records` for that place: it reads the lock lines of a chonk, writes them one cut point
at a time and only where nobody else has changed a line in between, and says how its messages name
a record.

A program can have the library inside it under a command of its own, as `ourtool chonk fetch`. It
says once what it is called, in the `Names` it gives its `Locations`: the command a person types,
the environment variable that names another store, and what the record directory and the temp
files of a chonk tree are called. Messages then name that command and that variable, and a
worktree keeps the names it has on disk.

```rust
use chonkstore::{Locations, Names, Openers, repo_root};

let names = Names::new("ourtool chonk", "OURTOOL_CHONK_STORE")?;
let locations = Locations::default().with_names(names);
// The store `OURTOOL_CHONK_STORE` names, or the one in the settings of the repository.
let store = Openers::default().open(&repo_root()?, &locations)?;
```

## Documentation

- [The chonkstore of a project](docs/chonkstore.md): descriptions, the bucket, access, backups and
  cleaning up.
- [chonkstore-storage](crates/chonkstore-storage/README.md): the crate that reaches a bucket.

## Build

- `make help` lists the targets.
- `make test-fast` runs the tests to use after every edit; `make test` adds the slow ones.
- `make ci` is the gate CI runs.

> Disclaimer: This is almost entirely LLM-written. I used to write code by hand, but here we are.
