//! The long help of the program and of each command. A person or an agent new to chonkstore learns
//! it from `--help`, so each text says what the command is for and ends in examples.

pub(super) const ABOUT: &str = "Keep data too large for git in a bucket, with lock files in git";

pub(super) const LONG_ABOUT: &str = "\
chonkstore keeps data too large or too restless for git, such as training corpora, in a bucket of
a cloud storage service. Every object in the bucket is named by the sha256 of its bytes and is
never changed. chonkstore adds objects, and never overwrites or deletes one.

Where things are, in a git repository:

  .chonks/<chonk>/...           The chonk tree: fetched files under their real names, as ordinary
                                files. Have git ignore it.
  .chonks/.chonkstore/          The record of what was fetched here. Not yours to edit.
  chonkstore/<chonk>.toml       The description of the chonk, written by hand: what it is, where
                                it came from, and its cut patterns.
  chonkstore/<chonk>.lock       The lock file of the chonk, written by chonkstore and committed:
                                one line per cut point, naming the listing of that cut point.
  chonkstore/store.toml         The address of the bucket, as `store = \"gs://<bucket>\"`.
  ~/.cache/chonkstore/          Listings already downloaded, shared by every worktree.

`chonkstore/` is the lock directory and `.chonks/` the tree directory. --lock-dir and --tree-dir,
or CHONKSTORE_LOCK_DIR and CHONKSTORE_TREE_DIR, name others, relative to the top of the
repository.

A chonk is a named top-level directory of the store, such as `photos`. A cut point is a directory
in a chonk that is tracked as one unit: its lock line gives the hash of its listing, its total
size, its file count and the day it last changed, however many files are below it. The listing,
an object in the store, names each file below the cut point. The root cut point, written `.`,
holds the files no other cut point is above.

A path argument names a chonk (`photos`), a cut point (`photos/album-a`), the root cut point
(`photos/.`), or a directory or file inside a chonk (`photos/album-a/pages`). A leading
`.chonks/` is allowed, so a path can be pasted from the chonk tree.

The usual work:

  1. chonkstore fetch <path>    Download what you need into .chonks/.
  2. Edit, add, move and delete files under .chonks/ as ordinary files. There is no unlock step.
  3. chonkstore status          See what changed, and how much a publish would upload.
  4. chonkstore publish         Upload the changes, then rewrite the lock files.
  5. git add chonkstore/...     Commit the lock files with the change that needs the data;
                                publish prints the exact command.

Nothing is fetched behind your back. Removing a fetched file with rm means delete it from the
chonk at the next publish; `drop` frees the disk space without deleting anything. A new chonk is
a new directory under .chonks/ and a description, chonkstore/<chonk>.toml, written before its
first publish. After a pull or checkout moves a lock file, status and publish stop and ask for a
fetch of the cut points that moved, so a publish never undoes the change of someone else.

Keeping the store safe: `check` confirms the store has everything the lock files name, and
`backup` copies the store into a directory, such as one a sync service keeps, and records the
copy in chonkstore/backups.log. `copy` copies one store into another, which is how a bucket is
restored from a backup.

The store is the bucket named in chonkstore/store.toml. CHONKSTORE_STORE, when set, names
another store instead: a directory laid out as the bucket is, or gs://<bucket>/<root> for a
prefix in a bucket, such as gs://<bucket>/tmp/<run> for a trial run of its own. Reading a gs://
bucket needs the Google Cloud CLI and `gcloud auth login` once on the machine; chonkstore asks
gcloud for a token as it needs one.";

pub(super) const EXAMPLES: &str = "\
Examples:
  chonkstore ls                         Every chonk, with its size, file count and cut points
  chonkstore ls photos                  The cut points of the chonk `photos`
  chonkstore ls photos/album-a/pages    The files in a directory of a cut point, with sizes
  chonkstore fetch photos/album-a       Download one cut point into .chonks/photos/album-a
  chonkstore fetch photos               Download all of `photos`
  chonkstore status                     What changed in the chonk tree
  chonkstore publish photos             Upload the changes to `photos` and rewrite its lock file
  chonkstore drop photos/album-a        Free the disk space one fetched cut point takes
  chonkstore check --deep               Confirm the store has every listing and object
  CHONKSTORE_STORE=/mnt/store chonkstore fetch photos
                                        Fetch from a store in a directory instead of the bucket
  chonkstore publish --help             More on `publish`, and likewise for every command";

pub(super) const LS_LONG_ABOUT: &str = "\
List the store by real path, with sizes and file counts.

With no path it prints one line per chonk: its size, its file count, its number of cut points and
its name. With a chonk, or a directory above cut points, it prints one line per cut point in it:
its size, its file count, the day its lock line last changed, and its path. Down to the cut points
it reads only the lock files in git, and needs no network.

With a cut point, or `<chonk>/.` for the root cut point, it prints the line of that cut point.
With a directory or file inside a cut point, it prints one line per file there, with its size,
from the listing of the cut point. A listing comes from the listing cache, or from the store when
the cache lacks it.

For a directory above cut points, the lines and their total cover only those cut points: files of
the root cut point that sit in the directory are not counted.

--rev reads the lock files as they were at a commit, through `git show`, so it lists what that
commit named.

The store is the bucket named in chonkstore/store.toml. CHONKSTORE_STORE, when set, names
another store instead: a directory laid out as the bucket is, or gs://<bucket>/<root> for a
prefix in a bucket. Reading a gs:// bucket needs `gcloud auth login` once on the machine.";

pub(super) const LS_EXAMPLES: &str = "\
Examples:
  chonkstore ls                              Every chonk
  chonkstore ls photos                       Every cut point of `photos`, with a total
  chonkstore ls photos/prints                The cut points under photos/prints
  chonkstore ls photos/album-a               One cut point
  chonkstore ls photos/album-a/pages         The files in one directory of that cut point
  chonkstore ls photos/.                     The root cut point of `photos`
  chonkstore ls .chonks/photos/album-a/      The same cut point, as pasted from the chonk tree
  chonkstore ls photos --rev origin/main     `photos` as origin/main names it";

pub(super) const FETCH_LONG_ABOUT: &str = "\
Download parts of the store into the chonk tree, .chonks/, as ordinary writable files under their
real names. The size and sha256 of each file are checked before it is put in place.

Each path names a chonk, a cut point, or a directory or file in one; only what it names is
downloaded. The total size is reported before it starts. A file already there and unchanged is
skipped, so an interrupted fetch can be run again and picks up where it stopped.

A file with local edits is never overwritten: it is left alone and listed. A fetch from the
working tree also brings cut points whose lock lines have moved up to date, updating previously
fetched files with no local edits and removing those the new listing lacks.

--rev fetches only the requested files from a commit. They count as local edits on top of what
the lock file of the working tree names, until they are deleted and fetched again without --rev.

The store is the bucket named in chonkstore/store.toml. CHONKSTORE_STORE, when set, names
another store instead: a directory laid out as the bucket is, or gs://<bucket>/<root> for a
prefix in a bucket. Reading a gs:// bucket needs `gcloud auth login` once on the machine.";

pub(super) const FETCH_EXAMPLES: &str = "\
Examples:
  chonkstore fetch photos/album-a                 One cut point
  chonkstore fetch photos/album-a/meta.json       One file
  chonkstore fetch photos/a photos/b              Two cut points in one run
  chonkstore fetch photos                         A whole chonk
  chonkstore fetch photos/album-a --rev HEAD~3    The files as three commits ago named them
  CHONKSTORE_STORE=gs://example-bucket/tmp/run-1 chonkstore fetch photos
                                                  From a prefix of a bucket";

pub(super) const STATUS_LONG_ABOUT: &str = "\
Show what differs between the chonk tree, .chonks/, and the lock files: each file added, changed
or deleted, by path, and how many files and bytes a publish would upload. It reads the store to
find which of those bytes it lacks, and changes nothing.

Only files that were fetched, or are new, are compared: a file never fetched here is not deleted
by its absence. A file whose size and modification time are what fetch recorded is taken as
unchanged without hashing it; --rehash hashes every file.

Without a path, every chonk is shown. A path selects whole cut points: those at or below it, and
the one it is in. Status stops when a lock file has moved since a cut point was fetched, after a
pull or a checkout, and says which fetch brings it up to date. It warns when a cut point passes
10,000 files or the lock files grow large for git.";

pub(super) const STATUS_EXAMPLES: &str = "\
Examples:
  chonkstore status                     Every chonk
  chonkstore status photos              One chonk
  chonkstore status photos/album-a      One cut point
  chonkstore status --rehash photos     Hash every file, trusting no recorded times";

pub(super) const PUBLISH_LONG_ABOUT: &str = "\
Upload what changed in the chonk tree, .chonks/, and rewrite the lock files to name it. It does
not commit: it prints the `git add` for the files to commit, with the change that needs the data.

In order: it uploads the files the store lacks, then the new listings, and only then rewrites the
lock files and its record of what is here. A failure at any step before the last leaves the lock
files as they were. What was uploaded stays in the store, harmless, and is not uploaded again.
Publishing what is already published rewrites nothing.

Files never fetched here are carried over from the old listing. Files fetched and then removed
are left out of the new listing; the store keeps every old version, which an older commit still
fetches. A chonk needs a description, chonkstore/<chonk>.toml, before its first publish. It
refuses symbolic links, and two paths that differ only in case.

Without a path, every chonk is published. A path selects whole cut points: those at or below it,
and the one it is in. Like status, it stops when a lock file has moved since a cut point was
fetched, and says which fetch brings it up to date. --rehash hashes every file.

Uploading to a gs:// bucket needs `gcloud auth login` once on the machine, and an account that
may add to the bucket. CHONKSTORE_STORE, when set, publishes to the store it names instead, such
as gs://<bucket>/tmp/<run> for a trial run. The lock files are rewritten either way, and lock
files from a trial name data the real store lacks, so they are not committed.";

pub(super) const PUBLISH_EXAMPLES: &str = "\
Examples:
  chonkstore publish                     Every chonk
  chonkstore publish photos              One chonk
  chonkstore publish photos/album-a      One cut point
  CHONKSTORE_STORE=gs://example-bucket/tmp/run-1 chonkstore publish photos
                                         Publish to a prefix of a bucket, as a trial";

pub(super) const DROP_LONG_ABOUT: &str = "\
Remove fetched files from the chonk tree, .chonks/, to free disk space, and forget them in the
record of what is here. The store and the lock files are not touched: a dropped file can be
fetched again, and the next publish carries it over as never fetched.

Dropping is not deleting. To delete a file from a chonk, remove it with rm and publish.

A file with changes not yet published, edited, deleted or new, refuses the whole drop before
anything is removed, since dropping it would lose the change. --force drops it anyway, throwing
the change away.";

pub(super) const DROP_EXAMPLES: &str = "\
Examples:
  chonkstore drop photos/album-a              One cut point
  chonkstore drop photos/album-a/original     One directory of it
  chonkstore drop photos                      A whole chonk
  chonkstore drop --force photos/album-a      Even with unpublished changes, which are lost";

pub(super) const CHECK_LONG_ABOUT: &str = "\
Confirm that the store has the listing of every line of every lock file in the working tree, and
with --deep, every object those listings name, at the size the listing gives. Each problem, a
missing, wrong-sized or unreadable listing or object, is named on a line of its own, and then the
command fails. It changes nothing. Objects are compared by name and size; their bytes are not
read.

The store is the bucket, the store CHONKSTORE_STORE names, or the directory --store names, such
as a backup.";

pub(super) const CHECK_EXAMPLES: &str = "\
Examples:
  chonkstore check                               Every listing is in the store
  chonkstore check --deep                        Every listing and every object
  chonkstore check --deep --store /mnt/backup    Check a backup instead of the store";

pub(super) const BACKUP_LONG_ABOUT: &str = "\
Make a directory a copy of the store, copying only what it lacks, so a later backup copies only
what the store gained since. The directory is laid out as the store is, so it is a store itself:
`chonkstore check --deep --store <directory>` checks it, and CHONKSTORE_STORE=<directory> fetches
from it.

Then it copies chonkstore/ into <directory>/backups/<YYYYMMDD>-<commit>/, so the backup can be
read without the repository, and appends a line to chonkstore/backups.log for you to commit. A
transfer that fails is listed and the command fails before those two steps; what was copied
stays, so running it again copies only the rest. A backup that finds nothing to copy still takes
the snapshot and logs its line, with counts of 0, as the record that the copy was whole on that
day.

Nothing else may write into the directory while a backup runs, such as a publish with
CHONKSTORE_STORE naming it. Two backups into one directory cannot run at once.";

pub(super) const BACKUP_EXAMPLES: &str = "\
Examples:
  chonkstore backup /mnt/backup                  Copy the store there, or update the copy
  chonkstore check --deep --store /mnt/backup    Then confirm the copy is whole
  git add chonkstore/backups.log                 Then commit the record of it";

pub(super) const COPY_LONG_ABOUT: &str = "\
Copy everything in one store into another: every object and every listing the first has ever
been given, whether or not a lock file names it. It is how a bucket is restored from a backup,
and how a store is moved to another bucket. It does not read a repository, so it runs anywhere.

<FROM> and <TO> each name a store: a directory laid out as the bucket is, such as a backup, or
the address of a bucket, gs://<bucket> or gs://<bucket>/<root>. Only what <TO> lacks is copied,
and nothing in it is overwritten or removed. So a copy can be run again, and one that stopped
half way is finished by running it again.

Into a bucket, the bytes go through a directory on this machine, a batch at a time: at most 500
objects and a gibibyte, unless one object alone is larger. So the disk need not hold the store.
The directory is made in the system temp directory, or in the one --staging names, and removed
at the end. Into a directory, each object is downloaded straight into it, and nothing else may
write into the directory meanwhile.

Either way the size and sha256 of each object are checked before it reaches <TO>. Objects are
copied before listings, and listings only when every object was, so <TO> never has a listing
whose objects it lacks. A transfer that fails is listed and the command fails; what was copied
stays.

Reading a gs:// bucket needs `gcloud auth login` once on the machine, and writing to one needs
an account that may add to it. Afterwards `chonkstore check --deep`, in a repository whose
store.toml names <TO>, confirms it has what the lock files name.";

pub(super) const COPY_EXAMPLES: &str = "\
Examples:
  chonkstore copy /mnt/backup gs://example-bucket           Restore a bucket from a backup
  chonkstore copy gs://old-bucket gs://new-bucket/chonks    Move a store to another bucket
  chonkstore copy gs://example-bucket /mnt/copy             Copy a bucket into a directory
  chonkstore copy --staging /mnt/scratch /mnt/backup gs://example-bucket
                                                            Stage on a disk that has the room";
