//! Compression codecs shared by inputs (files, request bodies), dumps and backups:
//! gzip, xz, bzip2, zstd, brotli and the LZ4 frame format. Backed by
//! [`sparkles_io::codec`], preserving [`crate::Result`] signatures.

pub use sparkles_io::codec::{FinishWrite, Level};

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::path::Path;

/// A compression format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    #[default]
    None,
    Gzip,
    Xz,
    Bzip2,
    Zstd,
    Brotli,
    Lz4,
}

impl Codec {
    /// Number of bytes sufficient to identify every codec with a magic number.
    pub const MAGIC_LEN: usize = sparkles_io::codec::Codec::MAGIC_LEN;

    /// Maximum memory used by an xz decoder, independent of the output byte limit.
    pub const XZ_MEMORY_LIMIT: u64 = sparkles_io::codec::Codec::XZ_MEMORY_LIMIT;

    pub const ALL: [Codec; 7] = [
        Codec::None,
        Codec::Gzip,
        Codec::Xz,
        Codec::Bzip2,
        Codec::Zstd,
        Codec::Brotli,
        Codec::Lz4,
    ];

    #[inline]
    pub(crate) const fn to_io(self) -> sparkles_io::codec::Codec {
        match self {
            Codec::None => sparkles_io::codec::Codec::None,
            Codec::Gzip => sparkles_io::codec::Codec::Gzip,
            Codec::Xz => sparkles_io::codec::Codec::Xz,
            Codec::Bzip2 => sparkles_io::codec::Codec::Bzip2,
            Codec::Zstd => sparkles_io::codec::Codec::Zstd,
            Codec::Brotli => sparkles_io::codec::Codec::Brotli,
            Codec::Lz4 => sparkles_io::codec::Codec::Lz4,
        }
    }

    #[inline]
    pub(crate) const fn from_io(c: sparkles_io::codec::Codec) -> Self {
        match c {
            sparkles_io::codec::Codec::None => Codec::None,
            sparkles_io::codec::Codec::Gzip => Codec::Gzip,
            sparkles_io::codec::Codec::Xz => Codec::Xz,
            sparkles_io::codec::Codec::Bzip2 => Codec::Bzip2,
            sparkles_io::codec::Codec::Zstd => Codec::Zstd,
            sparkles_io::codec::Codec::Brotli => Codec::Brotli,
            sparkles_io::codec::Codec::Lz4 => Codec::Lz4,
        }
    }

    /// `none`, `gzip`/`gz`, `xz`, `bzip2`/`bz2`, `zstd`/`zst`, `brotli`/`br` or `lz4`.
    pub fn parse(s: &str) -> Result<Codec> {
        Ok(Self::from_io(sparkles_io::codec::Codec::parse(s)?))
    }

    pub fn name(self) -> &'static str {
        self.to_io().name()
    }

    /// The file extension, with its dot (empty for `None`).
    pub fn extension(self) -> &'static str {
        self.to_io().extension()
    }

    /// The HTTP `Content-Encoding` token (xz, bzip2 and LZ4 have none).
    pub fn content_encoding(self) -> Option<&'static str> {
        self.to_io().content_encoding()
    }

    /// The codec of an HTTP `Content-Encoding` token.
    pub fn from_content_encoding(s: &str) -> Option<Codec> {
        sparkles_io::codec::Codec::from_content_encoding(s).map(Self::from_io)
    }

    /// The codec named by a file's last extension (`data.ttl.zst`), if any.
    pub fn from_extension(path: &Path) -> Option<Codec> {
        sparkles_io::codec::Codec::from_extension(path).map(Self::from_io)
    }

    /// `name` without a codec extension.
    pub fn strip_extension(name: &str) -> &str {
        sparkles_io::codec::Codec::strip_extension(name)
    }

    /// The codec of a stream from its first bytes ([`MAGIC_LEN`](Self::MAGIC_LEN)
    /// are enough). Brotli has no magic number, so it is never detected.
    pub fn sniff(prefix: &[u8]) -> Option<Codec> {
        sparkles_io::codec::Codec::sniff(prefix).map(Self::from_io)
    }

    /// The codec of an input: an explicit choice is checked against the magic bytes;
    /// otherwise the magic bytes win over the extension.
    pub fn detect(
        explicit: Option<Codec>,
        prefix: &[u8],
        name: Option<&Path>,
    ) -> Result<(Codec, Option<String>)> {
        let (c, warn) = sparkles_io::codec::Codec::detect(explicit.map(Self::to_io), prefix, name)?;
        Ok((Self::from_io(c), warn))
    }

    /// How many times larger than the compressed size an input usually is (RDF text),
    /// for size estimates.
    pub fn expansion(self) -> u64 {
        self.to_io().expansion()
    }

    /// The most memory that a decoder of [`reader`](Self::reader) holds.
    pub(crate) fn decoder_bytes(self) -> Option<usize> {
        self.to_io().decoder_bytes()
    }

    /// Whether this build can read the codec.
    pub fn supported(self) -> bool {
        self.to_io().supported()
    }

    /// The default codec of N-Quads dumps and backups (`/$/backup`, `sparkles backup`):
    /// zstd (level 3) when built with the `zstd` feature, else gzip.
    pub fn dump_default() -> Codec {
        Self::from_io(sparkles_io::codec::Codec::dump_default())
    }

    /// A decompressing reader. Concatenated frames are read to the end. With `limit`,
    /// reading past `limit` decompressed bytes fails with
    /// [`crate::BudgetKind::DecompressedBytes`].
    pub fn reader<'a>(self, r: impl Read + 'a, limit: Option<u64>) -> Result<Box<dyn Read + 'a>> {
        Ok(self.to_io().reader_with_err::<Error>(r, limit)?)
    }

    /// [`reader`](Self::reader) for a reader that may move between threads, such as
    /// one an iterator keeps.
    pub fn reader_send<'a>(
        self,
        r: impl Read + Send + 'a,
        limit: Option<u64>,
    ) -> Result<Box<dyn Read + Send + 'a>> {
        Ok(self.to_io().reader_send_with_err::<Error>(r, limit)?)
    }

    /// A compressing writer. `level` is clamped to the codec's range (`None`: the
    /// default). `threads` enables multi-threaded compression where the codec supports
    /// it (zstd, xz).
    pub fn writer<'a>(
        self,
        w: impl Write + 'a,
        level: Option<Level>,
        threads: usize,
    ) -> Result<Box<dyn FinishWrite + 'a>> {
        Ok(self.to_io().writer(w, level, threads)?)
    }
}

impl std::fmt::Display for Codec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for Codec {
    type Err = Error;
    fn from_str(s: &str) -> Result<Codec> {
        Codec::parse(s)
    }
}

impl From<Codec> for sparkles_io::codec::Codec {
    fn from(c: Codec) -> Self {
        c.to_io()
    }
}

impl From<sparkles_io::codec::Codec> for Codec {
    fn from(c: sparkles_io::codec::Codec) -> Self {
        Codec::from_io(c)
    }
}

/// The engine error inside an I/O error from a [`Codec::reader`] (a budget), or the
/// I/O error itself.
pub fn io_error(e: io::Error) -> Error {
    if e.get_ref().is_some_and(|i| i.is::<Error>()) {
        match e.into_inner().map(|i| i.downcast::<Error>()) {
            Some(Ok(e)) => *e,
            Some(Err(i)) => Error::Io(io::Error::other(i)),
            None => unreachable!(),
        }
    } else if e.get_ref().is_some_and(|i| i.is::<sparkles_io::Error>()) {
        match e.into_inner().map(|i| i.downcast::<sparkles_io::Error>()) {
            Some(Ok(e)) => Error::from(*e),
            Some(Err(i)) => Error::Io(io::Error::other(i)),
            None => unreachable!(),
        }
    } else {
        Error::Io(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{Budget, BudgetKind};

    #[test]
    fn limited_readers_wrap_core_budget_error() {
        let mut reader = Codec::None.reader(b"ab".as_slice(), Some(1)).unwrap();
        let mut out = Vec::new();
        let err = reader.read_to_end(&mut out).unwrap_err();
        assert_eq!(out, b"a");
        assert!(matches!(
            err.get_ref()
                .and_then(|inner| inner.downcast_ref::<Error>()),
            Some(Error::BudgetExceeded(Budget {
                kind: BudgetKind::DecompressedBytes,
                limit: 1,
                requested: 2,
            }))
        ));

        let mut reader_send = Codec::None.reader_send(b"ab".as_slice(), Some(1)).unwrap();
        out.clear();
        let err = reader_send.read_to_end(&mut out).unwrap_err();
        assert_eq!(out, b"a");
        assert!(matches!(
            err.get_ref()
                .and_then(|inner| inner.downcast_ref::<Error>()),
            Some(Error::BudgetExceeded(Budget {
                kind: BudgetKind::DecompressedBytes,
                limit: 1,
                requested: 2,
            }))
        ));
    }
}
