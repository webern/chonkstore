//! The names of the things a store holds.
//!
//! Every object in a store is named by the sha256 of its bytes and never changes after it is
//! written, so the same name always means the same bytes. Listings and data objects sit under
//! their own prefixes:
//!
//! ```text
//! objects/sha256/58/5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03
//! listings/sha256/87/87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7
//! ```
//!
//! The hash in a name is the sha256 of all the bytes of the file or listing, however a store
//! comes to hold those bytes. A store that kept a large file as several pieces would still name
//! it by the hash of the whole, so a listing or a lock file never says how a store holds a file.

use std::fmt;

use super::hash::Sha256Hash;

/// The kinds of thing the store holds, of which there are two.
///
/// More kinds may be added, so a `match` on one needs an arm for the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Kind {
    /// A file's bytes.
    Object,
    /// A listing: the files below one cut point.
    Listing,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Object => "objects/sha256",
            Self::Listing => "listings/sha256",
        }
    }
}

/// The name of one thing in the store.
///
/// It is displayed as its path in the store: the kind's prefix, the first byte of the hash as two
/// hex digits, then the whole hash.
///
/// # Examples
///
/// ```
/// use chonkstore::{Key, Kind, Sha256Hash};
///
/// let key = Key {
///     kind: Kind::Object,
///     hash: Sha256Hash::of_bytes(b"hello\n"),
/// };
/// assert!(key.to_string().starts_with("objects/sha256/58/5891b5b5"));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    /// Whether it is a file's bytes or a listing.
    pub kind: Kind,
    /// The sha256 of its bytes.
    pub hash: Sha256Hash,
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{:02x}/{}",
            self.kind.prefix(),
            self.hash.shard(),
            self.hash
        )
    }
}

/// A part of the store to list: every key of one kind, or only those whose hash starts with one
/// byte, so that a large list request can be split into 256 smaller ones.
///
/// It is displayed as its path in the store, `objects/sha256/` or `objects/sha256/4a/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefix {
    /// The kind of thing to list.
    pub kind: Kind,
    /// The first byte of the hashes to list, or `None` for every hash.
    pub shard: Option<u8>,
}

impl fmt::Display for Prefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.shard {
            None => write!(f, "{}/", self.kind.prefix()),
            Some(shard) => write!(f, "{}/{shard:02x}/", self.kind.prefix()),
        }
    }
}

#[cfg(test)]
mod test {
    use anyhow::Result;

    use super::{Key, Kind, Prefix};
    use crate::model::hash::Sha256Hash;

    const HELLO: &str = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";

    #[test]
    fn keys_and_prefixes_are_paths_in_the_store_layout() -> Result<()> {
        let hash: Sha256Hash = HELLO.parse()?;
        let object = Key {
            kind: Kind::Object,
            hash,
        };
        let listing = Key {
            kind: Kind::Listing,
            hash,
        };
        assert_eq!(object.to_string(), format!("objects/sha256/58/{HELLO}"));
        assert_eq!(listing.to_string(), format!("listings/sha256/58/{HELLO}"));
        let all = Prefix {
            kind: Kind::Object,
            shard: None,
        };
        let shard = Prefix {
            kind: Kind::Listing,
            shard: Some(0x0a),
        };
        assert_eq!(all.to_string(), "objects/sha256/");
        assert_eq!(shard.to_string(), "listings/sha256/0a/");
        Ok(())
    }
}
