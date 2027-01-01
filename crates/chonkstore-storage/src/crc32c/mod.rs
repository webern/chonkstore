//! CRC-32C, the checksum Google Cloud Storage checks an upload against.
//!
//! An upload to a service that verifies CRC-32C carries the CRC-32C of the bytes its caller means
//! to store, as [`UploadCheck`](crate::UploadCheck) describes. Google Cloud Storage takes it in an
//! `x-goog-hash: crc32c=<base64>` header, and Amazon S3 has a header of the same kind.
//!
//! A caller that reads a file to hash it some other way can compute the CRC-32C in the same pass,
//! with [`Crc32cHasher`], or with [`Algorithm::CRC32C`](crate::Algorithm::CRC32C) when it
//! computes whichever checksum a provider asks for.

use std::fmt;

/// The reversed Castagnoli polynomial.
const POLYNOMIAL: u32 = 0x82f6_3b78;

/// Eight tables for reading eight bytes at a time ("slicing by eight"): `TABLES[0]` is the usual
/// byte-at-a-time table, and `TABLES[k]` advances a byte through `k` further zero bytes.
const TABLES: [[u32; 256]; 8] = tables();

/// The CRC-32C state after the one byte `byte` has gone through all eight of its bits.
const fn after_eight_bits(byte: u32) -> u32 {
    let mut crc = byte;
    let mut bit = 0;
    while bit < 8 {
        crc = if crc & 1 == 1 {
            (crc >> 1) ^ POLYNOMIAL
        } else {
            crc >> 1
        };
        bit += 1;
    }
    crc
}

/// The usual byte-at-a-time table, which is `TABLES[0]`.
#[expect(
    clippy::indexing_slicing,
    reason = "in range: `byte` is below 256, which is the length of the table. Const code cannot \
              use `get` or an iterator, and the only call builds `TABLES` while the crate \
              compiles, where an index out of range would stop the build"
)]
const fn first_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut byte: u32 = 0;
    while byte < 256 {
        table[byte as usize] = after_eight_bits(byte);
        byte += 1;
    }
    table
}

/// The table that advances a byte through one more zero byte than `previous` does. `first` is
/// the byte-at-a-time table.
#[expect(
    clippy::indexing_slicing,
    reason = "in range: `byte` and a value masked to eight bits are below 256, which is the \
              length of each table. Const code cannot use `get` or an iterator, and the only \
              call builds `TABLES` while the crate compiles, where an index out of range would \
              stop the build"
)]
const fn next_table(previous: &[u32; 256], first: &[u32; 256]) -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut byte = 0;
    while byte < 256 {
        let before = previous[byte];
        table[byte] = (before >> 8) ^ first[(before & 0xff) as usize];
        byte += 1;
    }
    table
}

#[expect(
    clippy::indexing_slicing,
    reason = "in range: `slice` runs from 1 to 7 and there are eight tables. Const code cannot \
              use `get` or an iterator, and the only call builds `TABLES` while the crate \
              compiles, where an index out of range would stop the build"
)]
const fn tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    tables[0] = first_table();
    let mut slice = 1;
    while slice < 8 {
        tables[slice] = next_table(&tables[slice - 1], &tables[0]);
        slice += 1;
    }
    tables
}

/// The CRC-32C (Castagnoli) of some bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Crc32c(u32);

impl Crc32c {
    /// The CRC-32C of `bytes`.
    #[must_use]
    pub fn of_bytes(bytes: &[u8]) -> Self {
        let mut hasher = Crc32cHasher::default();
        hasher.update(bytes);
        hasher.finish()
    }

    /// The four bytes of the checksum, most significant first.
    #[must_use]
    pub fn to_be_bytes(self) -> [u8; 4] {
        self.0.to_be_bytes()
    }

    /// The checksum as HTTP headers carry it: its four bytes, most significant first, in base64
    /// with `=` padding. `x-goog-hash: crc32c=` takes this value.
    #[must_use]
    pub fn to_base64(self) -> String {
        base64(&self.0.to_be_bytes())
    }
}

impl fmt::Debug for Crc32c {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Crc32c({:08x})", self.0)
    }
}

/// A CRC-32C computed a piece at a time: [`Crc32cHasher::update`] with each piece in order, then
/// [`Crc32cHasher::finish`].
pub struct Crc32cHasher {
    state: u32,
}

impl Default for Crc32cHasher {
    fn default() -> Self {
        Self { state: !0 }
    }
}

impl Crc32cHasher {
    /// Takes in the next piece of the bytes.
    #[expect(
        clippy::indexing_slicing,
        reason = "in range: every table has 256 entries and every index is below 256, being a \
                  `u8`, or a `u32` masked to eight bits, or a `u32` shifted down to its top eight. \
                  `get` would need a value to give for an index that cannot happen, and this loop \
                  reads every byte of every file a caller uploads"
    )]
    pub fn update(&mut self, bytes: &[u8]) {
        let [t0, t1, t2, t3, t4, t5, t6, t7] = &TABLES;
        let mut crc = self.state;
        let (words, rest) = bytes.as_chunks::<8>();
        for &[b0, b1, b2, b3, b4, b5, b6, b7] in words {
            let low = crc ^ u32::from_le_bytes([b0, b1, b2, b3]);
            crc = t7[(low & 0xff) as usize]
                ^ t6[((low >> 8) & 0xff) as usize]
                ^ t5[((low >> 16) & 0xff) as usize]
                ^ t4[(low >> 24) as usize]
                ^ t3[usize::from(b4)]
                ^ t2[usize::from(b5)]
                ^ t1[usize::from(b6)]
                ^ t0[usize::from(b7)];
        }
        for byte in rest {
            crc = (crc >> 8) ^ t0[((crc ^ u32::from(*byte)) & 0xff) as usize];
        }
        self.state = crc;
    }

    /// The CRC-32C of every byte given so far.
    #[must_use]
    pub fn finish(&self) -> Crc32c {
        Crc32c(!self.state)
    }
}

/// Standard base64, with `=` padding, as HTTP headers use it.
pub(crate) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    #[expect(
        clippy::indexing_slicing,
        reason = "in range: the index is masked to six bits, so it is at most 63, and the \
                  alphabet has 64 letters"
    )]
    let digit = |value: u32| char::from(ALPHABET[(value & 63) as usize]);
    let mut text = String::new();
    for group in bytes.chunks(3) {
        let [a, b, c] = [0, 1, 2].map(|index| group.get(index).copied().map_or(0, u32::from));
        let bits = a << 16 | b << 8 | c;
        text.push(digit(bits >> 18));
        text.push(digit(bits >> 12));
        text.push(if group.len() > 1 {
            digit(bits >> 6)
        } else {
            '='
        });
        text.push(if group.len() > 2 { digit(bits) } else { '=' });
    }
    text
}

#[cfg(test)]
mod test {
    use super::{Crc32c, Crc32cHasher, base64};

    /// The check value of CRC-32C, and the test vectors of RFC 3720, appendix B.4.
    #[test]
    fn known_vectors() {
        assert_eq!(Crc32c::of_bytes(b"123456789"), Crc32c(0xe306_9283));
        assert_eq!(Crc32c::of_bytes(b""), Crc32c(0));
        assert_eq!(Crc32c::of_bytes(&[0u8; 32]), Crc32c(0x8a91_36aa));
        assert_eq!(Crc32c::of_bytes(&[0xffu8; 32]), Crc32c(0x62a8_ab43));
        let ascending: Vec<u8> = (0..32).collect();
        assert_eq!(Crc32c::of_bytes(&ascending), Crc32c(0x46dd_794e));
        let descending: Vec<u8> = (0..32).rev().collect();
        assert_eq!(Crc32c::of_bytes(&descending), Crc32c(0x113f_db5c));
    }

    /// Bytes fed in pieces of any size give the same answer as all at once, so the eight-byte path
    /// and the byte-at-a-time path agree.
    #[test]
    fn pieces_agree_with_the_whole() {
        let bytes: Vec<u8> = (0..1000u32).map(|n| (n * 7).to_le_bytes()[0]).collect();
        let whole = Crc32c::of_bytes(&bytes);
        for piece in [1, 3, 7, 8, 9, 64, 999] {
            let mut hasher = Crc32cHasher::default();
            bytes.chunks(piece).for_each(|chunk| hasher.update(chunk));
            assert_eq!(hasher.finish(), whole, "pieces of {piece}");
        }
    }

    #[test]
    fn base64_as_headers_write_it() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(base64(b"abcdef"), "YWJjZGVm");
        // An example from the documentation of Cloud Storage: the CRC-32C of "hello world" is
        // yZRlqg==.
        assert_eq!(Crc32c::of_bytes(b"hello world").to_base64(), "yZRlqg==");
        assert_eq!(Crc32c(0xe306_9283).to_base64(), "4waSgw==");
    }
}
