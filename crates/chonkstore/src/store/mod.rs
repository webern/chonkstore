//! The store: where a chonkstore keeps its bytes, behind the [`Store`] trait.
//!
//! A store is append-only. Every object in it is named by the sha256 of its bytes and never
//! changes after it is written, so the same name always means the same bytes. [`Key`] says how
//! the names are laid out.
//!
//! There are two stores here. [`BucketStore`] keeps the bytes in a bucket of a cloud storage
//! service, through the `chonkstore-storage` crate. [`LocalStore`] keeps them in a directory laid
//! out the same way, which is what tests and backups use.
//!
//! A test of what the bucket store does, or of a program that opens its store from its settings,
//! uses a [`BucketStore`] over a [`Local`](chonkstore_storage::Local): a bucket that is a
//! directory, at an address that starts with `local://`, which [`LocalOpener`] opens.
//!
//! A program that takes the store from its settings and its environment calls [`open`], which
//! chooses what reaches the bucket by the scheme of its address. Each scheme has an [`Opener`],
//! and a program that reaches a storage service this crate does not know gives [`Openers`] an
//! opener for it. What the settings say beyond the address, in the table named for the scheme,
//! is handed to the opener as [`ProviderSettings`]. A program can also build a [`BucketStore`]
//! itself, from the provider and the transport it brings, or from a bucket of its own making.

mod bucket;
mod check;
mod local;
mod open;
mod opener;
mod settings;
mod transfer;

use std::collections::BTreeSet;

pub use bucket::{Advice, BucketStore};
pub use check::UploadChecker;
use chonkstore_storage::UploadCheck;
/// How an upload succeeded: the store did not have the key and now does, or it had the key
/// already. The same name means the same bytes, so the second is success too, and the copy in
/// the store was left alone.
pub use chonkstore_storage::Uploaded;
pub use local::LocalStore;
pub use open::{StoreAddress, open, open_address};
pub use opener::{GcloudOpener, LocalOpener, Opener, Openers};
pub use settings::{ProviderSettings, SETTINGS_FILE, Settings};
pub(crate) use transfer::flush_all;
pub use transfer::{Checked, Download, TransferError, Upload, place_all};

use crate::error::Result;
use crate::model::{Key, Prefix};

/// One thing in the store, with its size, as [`Store::list`] gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Stored {
    /// Its name in the store.
    pub key: Key,
    /// How many bytes it has.
    pub size: u64,
}

/// Where a chonkstore keeps its bytes: a bucket, or a directory laid out like one.
///
/// Each operation takes a batch, because a remote store does its transfers many at a time. It
/// answers each transfer on its own, in the order asked, so that one failure does not hide which
/// others succeeded.
///
/// The outer `Err` of an operation is a failure of the whole batch, such as a sign-in that cannot
/// be had or a network that cannot be reached. It is reported once, and the caller stops.
/// Transfers a store finished before it stopped are complete: a download is in place at its
/// destination, checked, and an upload is in the store. Temp files are removed either way.
///
/// The store never overwrites. An upload of a key that is already there succeeds as
/// [`Uploaded::AlreadyPresent`] and leaves the stored bytes as they were.
///
/// A store that signs in deals with an expired sign-in itself: it renews the sign-in and sends
/// the transfer again. [`TransferError::Unauthorized`] means that did not help.
///
/// A store written outside this crate downloads each key to the `temp` of its [`Download`] and
/// hands the temp files to [`place_all`], which is the only way to make the [`Checked`] that
/// [`Store::download`] answers with.
pub trait Store {
    /// Which store this is, as `gs://<bucket>` or the canonical path of the directory of a local
    /// store.
    ///
    /// What one store holds says nothing about another, so whatever chonkstore remembers about
    /// the contents of a store is kept under this name.
    fn identity(&self) -> String;

    /// Which of `keys` the store has.
    ///
    /// # Errors
    ///
    /// Fails when the store could not answer for every key.
    fn exists(&self, keys: &[Key]) -> Result<BTreeSet<Key>>;

    /// Copies each key to its destination, through a temp file beside it that is checked and
    /// placed by [`place_all`]. One outcome per request, in order.
    ///
    /// # Errors
    ///
    /// Fails when the whole batch failed, as the trait describes.
    fn download(&self, requests: &[Download]) -> Result<Vec<Result<Checked, TransferError>>>;

    /// Which checksum the store verifies the bytes of an upload against, which each [`Upload`]
    /// then carries. A caller computes it with an [`UploadChecker`] while it hashes the file.
    ///
    /// The default is [`UploadCheck::Unverified`], for a store that does not take a checksum, as
    /// one that hashes the bytes itself before it keeps them.
    fn upload_check(&self) -> UploadCheck {
        UploadCheck::Unverified
    }

    /// Copies each source file into the store. One outcome per request, in order.
    ///
    /// A store that verifies a checksum refuses an upload that does not carry it.
    ///
    /// # Errors
    ///
    /// Fails when the whole batch failed, as the trait describes.
    fn upload(&self, requests: &[Upload]) -> Result<Vec<Result<Uploaded, TransferError>>>;

    /// Everything under `prefix`, with its size, sorted by key. Listing both kinds gives every
    /// listing and object the store has ever been given, with or without git.
    ///
    /// # Errors
    ///
    /// Fails when the store could not be listed in full.
    fn list(&self, prefix: Prefix) -> Result<Vec<Stored>>;
}
