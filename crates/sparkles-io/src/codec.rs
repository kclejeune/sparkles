//! Compression codecs shared by inputs (files, request bodies), dumps and backups:
//! gzip, xz, bzip2, zstd, brotli and the LZ4 frame format.
//!
//! gzip, xz, bzip2 and LZ4 are always built. xz statically links liblzma; bzip2
//! uses the Rust libbz2 implementation. zstd (`zstd` feature, libzstd) and brotli (`brotli`
//! feature, pure Rust) are optional in the library and enabled by the server; without
//! them their inputs fail with [`Error::Unsupported`].

use crate::{Error, Result};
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

/// A codec-specific level, clamped to the codec's range (gzip 0–9, zstd −7–22,
/// brotli 0–11, xz 0–9, bzip2 1–9; LZ4 has none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level(pub i32);

/// A compressing writer; [`finish`](FinishWrite::finish) writes the frame footer and
/// flushes. Dropping one without finishing may leave a truncated stream.
pub trait FinishWrite: Write {
    fn finish(self: Box<Self>) -> io::Result<()>;
}

impl Codec {
    /// Number of bytes sufficient to identify every codec with a magic number.
    /// bzip2 needs the most: its 4-byte header and the 6-byte magic that follows.
    pub const MAGIC_LEN: usize = 10;

    /// Maximum memory used by an xz decoder, independent of the output byte limit.
    /// This accommodates every standard xz preset, including level 9, while
    /// rejecting inputs that demand unusually large custom dictionaries.
    pub const XZ_MEMORY_LIMIT: u64 = 256 << 20;

    pub const ALL: [Codec; 7] = [
        Codec::None,
        Codec::Gzip,
        Codec::Xz,
        Codec::Bzip2,
        Codec::Zstd,
        Codec::Brotli,
        Codec::Lz4,
    ];

    /// `none`, `gzip`/`gz`, `xz`, `bzip2`/`bz2`, `zstd`/`zst`, `brotli`/`br` or `lz4`.
    pub fn parse(s: &str) -> Result<Codec> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "none" | "identity" => Codec::None,
            "gzip" | "gz" => Codec::Gzip,
            "xz" => Codec::Xz,
            "bzip2" | "bz2" => Codec::Bzip2,
            "zstd" | "zst" => Codec::Zstd,
            "brotli" | "br" => Codec::Brotli,
            "lz4" => Codec::Lz4,
            _ => {
                return Err(Error::invalid(format!(
                    "unknown compression {s:?} (none, gzip, xz, bzip2, zstd, brotli, lz4)"
                )));
            }
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Codec::None => "none",
            Codec::Gzip => "gzip",
            Codec::Xz => "xz",
            Codec::Bzip2 => "bzip2",
            Codec::Zstd => "zstd",
            Codec::Brotli => "brotli",
            Codec::Lz4 => "lz4",
        }
    }

    /// The file extension, with its dot (empty for `None`).
    pub fn extension(self) -> &'static str {
        match self {
            Codec::None => "",
            Codec::Gzip => ".gz",
            Codec::Xz => ".xz",
            Codec::Bzip2 => ".bz2",
            Codec::Zstd => ".zst",
            Codec::Brotli => ".br",
            Codec::Lz4 => ".lz4",
        }
    }

    /// The HTTP `Content-Encoding` token (xz, bzip2 and LZ4 have none).
    pub fn content_encoding(self) -> Option<&'static str> {
        match self {
            Codec::Gzip => Some("gzip"),
            Codec::Zstd => Some("zstd"),
            Codec::Brotli => Some("br"),
            Codec::None | Codec::Xz | Codec::Bzip2 | Codec::Lz4 => None,
        }
    }

    /// The codec of an HTTP `Content-Encoding` token.
    pub fn from_content_encoding(s: &str) -> Option<Codec> {
        match s.trim().to_ascii_lowercase().as_str() {
            "gzip" | "x-gzip" => Some(Codec::Gzip),
            "zstd" => Some(Codec::Zstd),
            "br" => Some(Codec::Brotli),
            "identity" => Some(Codec::None),
            _ => None,
        }
    }

    /// The codec named by a file's last extension (`data.ttl.zst`), if any.
    pub fn from_extension(path: &Path) -> Option<Codec> {
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        Codec::ALL
            .into_iter()
            .find(|c| *c != Codec::None && name.ends_with(c.extension()))
    }

    /// `name` without a codec extension.
    pub fn strip_extension(name: &str) -> &str {
        let lower = name.to_ascii_lowercase();
        for c in Codec::ALL {
            if c != Codec::None && lower.ends_with(c.extension()) {
                return &name[..name.len() - c.extension().len()];
            }
        }
        name
    }

    /// The codec of a stream from its first bytes ([`MAGIC_LEN`](Self::MAGIC_LEN)
    /// are enough). Brotli has no magic
    /// number, so it is never detected.
    pub fn sniff(prefix: &[u8]) -> Option<Codec> {
        match prefix {
            [0x1f, 0x8b, ..] => Some(Codec::Gzip),
            [0xfd, b'7', b'z', b'X', b'Z', 0x00, ..] => Some(Codec::Xz),
            // The 4-byte header alone is printable text that a CSV or Turtle file can
            // start with, so the magic of the first block (the digits of pi) or of
            // the end of an empty stream (those of the square root of pi) must follow.
            [b'B', b'Z', b'h', b'1'..=b'9', rest @ ..]
                if rest.starts_with(&[0x31, 0x41, 0x59, 0x26, 0x53, 0x59])
                    || rest.starts_with(&[0x17, 0x72, 0x45, 0x38, 0x50, 0x90]) =>
            {
                Some(Codec::Bzip2)
            }
            [0x28, 0xb5, 0x2f, 0xfd, ..] => Some(Codec::Zstd),
            // zstd skippable frame: 0x184D2A5?
            [b0, 0x2a, 0x4d, 0x18, ..] if b0 & 0xf0 == 0x50 => Some(Codec::Zstd),
            [0x04, 0x22, 0x4d, 0x18, ..] => Some(Codec::Lz4),
            _ => None,
        }
    }

    /// The codec of an input: an explicit choice is checked against the magic bytes;
    /// otherwise the magic bytes win over the extension. Returns the codec and, when
    /// the extension disagrees with the data, a warning.
    pub fn detect(
        explicit: Option<Codec>,
        prefix: &[u8],
        name: Option<&Path>,
    ) -> Result<(Codec, Option<String>)> {
        let sniffed = Codec::sniff(prefix);
        let by_name = name.and_then(Codec::from_extension);
        let label = || {
            name.map(|p| p.display().to_string())
                .unwrap_or_else(|| "input".into())
        };
        if let Some(c) = explicit {
            return match sniffed {
                Some(s) if s != c => Err(Error::invalid(format!(
                    "{} is {} data, not {}",
                    label(),
                    s.name(),
                    c.name()
                ))),
                None if c != Codec::None && c != Codec::Brotli => Err(Error::invalid(format!(
                    "{} is not {} data",
                    label(),
                    c.name()
                ))),
                _ => Ok((c, None)),
            };
        }
        match (sniffed, by_name) {
            (Some(s), Some(n)) if s != n => Ok((
                s,
                Some(format!(
                    "{} is named like {} but holds {} data; reading it as {}",
                    label(),
                    n.name(),
                    s.name(),
                    s.name()
                )),
            )),
            (Some(s), _) => Ok((s, None)),
            (None, Some(Codec::Brotli)) => Ok((Codec::Brotli, None)),
            (None, Some(n)) => Ok((
                Codec::None,
                Some(format!(
                    "{} is named like {} but is not; reading it uncompressed",
                    label(),
                    n.name()
                )),
            )),
            (None, None) => Ok((Codec::None, None)),
        }
    }

    /// How many times larger than the compressed size an input usually is (RDF text),
    /// for size estimates.
    pub fn expansion(self) -> u64 {
        match self {
            Codec::None => 1,
            Codec::Gzip => 8,
            Codec::Xz | Codec::Bzip2 | Codec::Zstd | Codec::Brotli => 10,
            Codec::Lz4 => 4,
        }
    }

    /// The most memory that a decoder of [`reader`](Self::reader) holds, whatever its input
    /// declares. The window of a format is most of it. `None` for Brotli, whose decoder
    /// accepts large windows of up to 1 GiB, too much to plan several decoders with.
    pub fn decoder_bytes(self) -> Option<usize> {
        const MIB: usize = 1 << 20;
        Some(match self {
            Codec::None => 0,
            // a window of 32 KiB and the input buffers
            Codec::Gzip => MIB,
            Codec::Xz => Self::XZ_MEMORY_LIMIT as usize,
            // four bytes for each byte of a block of 900 kB
            Codec::Bzip2 => 4 * MIB,
            // libzstd refuses windows above 128 MiB unless it is told otherwise
            Codec::Zstd => 129 * MIB,
            Codec::Brotli => return None,
            // two blocks of 8 MiB in the legacy frames, or three of 4 MiB
            Codec::Lz4 => 17 * MIB,
        })
    }

    /// Whether this build can read the codec.
    // without the zstd and brotli features both arms are `false` and clippy asks for
    // `matches!`, which would hide the per-feature mapping
    #[allow(clippy::match_like_matches_macro)]
    pub fn supported(self) -> bool {
        match self {
            Codec::Zstd => cfg!(feature = "zstd"),
            Codec::Brotli => cfg!(feature = "brotli"),
            _ => true,
        }
    }

    /// The default codec of N-Quads dumps and backups (`/$/backup`, `sparkles backup`):
    /// zstd (level 3) when built with the `zstd` feature, else gzip.
    pub fn dump_default() -> Codec {
        if cfg!(feature = "zstd") {
            Codec::Zstd
        } else {
            Codec::Gzip
        }
    }

    fn unsupported(self) -> Error {
        Error::Unsupported(format!("built without {}", self.name()))
    }

    /// A decompressing reader. Concatenated frames are read to the end. With `limit`,
    /// reading past `limit` decompressed bytes fails with
    /// [`Error::DecompressedBytesExceeded`].
    /// xz also limits decoder working memory to [`XZ_MEMORY_LIMIT`](Self::XZ_MEMORY_LIMIT).
    pub fn reader<'a>(self, r: impl Read + 'a, limit: Option<u64>) -> Result<Box<dyn Read + 'a>> {
        self.reader_with_err::<Error>(r, limit)
    }

    /// Like [`reader`](Self::reader), wrapping over-limit errors as `E` inside the
    /// returned `io::Error`.
    #[doc(hidden)]
    pub fn reader_with_err<'a, E>(
        self,
        r: impl Read + 'a,
        limit: Option<u64>,
    ) -> Result<Box<dyn Read + 'a>>
    where
        E: From<Error> + std::error::Error + Send + Sync + 'static,
    {
        let r: Box<dyn Read + 'a> = match self {
            Codec::None => Box::new(r),
            Codec::Gzip => Box::new(flate2::read::MultiGzDecoder::new(io::BufReader::new(r))),
            Codec::Xz => Box::new(xz_reader(r)?),
            Codec::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
            Codec::Lz4 => Box::new(Lz4Frames(Some(lz4_flex::frame::FrameDecoder::new(
                io::BufReader::new(r),
            )))),
            #[cfg(feature = "zstd")]
            Codec::Zstd => Box::new(zstd::stream::read::Decoder::new(r)?),
            #[cfg(feature = "brotli")]
            Codec::Brotli => Box::new(brotli::Decompressor::new(r, 64 << 10)),
            #[allow(unreachable_patterns)]
            c => return Err(c.unsupported()),
        };
        Ok(match limit {
            Some(limit) => Box::new(LimitedRead::<_, E> {
                inner: r,
                read: 0,
                limit,
                _err: std::marker::PhantomData,
            }),
            None => r,
        })
    }

    /// [`reader`](Self::reader) for a reader that may move between threads, such as
    /// one an iterator keeps.
    pub fn reader_send<'a>(
        self,
        r: impl Read + Send + 'a,
        limit: Option<u64>,
    ) -> Result<Box<dyn Read + Send + 'a>> {
        self.reader_send_with_err::<Error>(r, limit)
    }

    /// Like [`reader_send`](Self::reader_send), wrapping over-limit errors as `E`
    /// inside the returned `io::Error`.
    #[doc(hidden)]
    pub fn reader_send_with_err<'a, E>(
        self,
        r: impl Read + Send + 'a,
        limit: Option<u64>,
    ) -> Result<Box<dyn Read + Send + 'a>>
    where
        E: From<Error> + std::error::Error + Send + Sync + 'static,
    {
        let r: Box<dyn Read + Send + 'a> = match self {
            Codec::None => Box::new(r),
            Codec::Gzip => Box::new(flate2::read::MultiGzDecoder::new(io::BufReader::new(r))),
            Codec::Xz => Box::new(xz_reader(r)?),
            Codec::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
            Codec::Lz4 => Box::new(Lz4Frames(Some(lz4_flex::frame::FrameDecoder::new(
                io::BufReader::new(r),
            )))),
            #[cfg(feature = "zstd")]
            Codec::Zstd => Box::new(zstd::stream::read::Decoder::new(r)?),
            #[cfg(feature = "brotli")]
            Codec::Brotli => Box::new(brotli::Decompressor::new(r, 64 << 10)),
            #[allow(unreachable_patterns)]
            c => return Err(c.unsupported()),
        };
        Ok(match limit {
            Some(limit) => Box::new(LimitedRead::<_, E> {
                inner: r,
                read: 0,
                limit,
                _err: std::marker::PhantomData,
            }),
            None => r,
        })
    }

    /// A compressing writer at `level` (the codec's default if `None`); zstd and gzip
    /// use `threads` workers when more than one.
    pub fn writer<'a>(
        self,
        w: impl Write + 'a,
        level: Option<Level>,
        threads: usize,
    ) -> Result<Box<dyn FinishWrite + 'a>> {
        let _ = threads;
        Ok(match self {
            Codec::None => Box::new(Plain(w)),
            Codec::Gzip => {
                let l = level.map_or(6, |l| l.0.clamp(0, 9)) as u32;
                if threads > 1 {
                    Box::new(ParGzEncoder::new(w, l, threads))
                } else {
                    Box::new(flate2::write::GzEncoder::new(
                        w,
                        flate2::Compression::new(l),
                    ))
                }
            }
            Codec::Lz4 => Box::new(lz4_flex::frame::FrameEncoder::new(w)),
            Codec::Xz => Box::new(liblzma::write::XzEncoder::new(
                w,
                level.map_or(6, |l| l.0.clamp(0, 9)) as u32,
            )),
            Codec::Bzip2 => Box::new(bzip2::write::BzEncoder::new(
                w,
                bzip2::Compression::new(level.map_or(6, |l| l.0.clamp(1, 9)) as u32),
            )),
            #[cfg(feature = "zstd")]
            Codec::Zstd => {
                let l = level.map_or(3, |l| l.0.clamp(-7, 22));
                let mut e = zstd::stream::write::Encoder::new(w, l)?;
                if threads > 1 {
                    e.multithread(threads as u32)?;
                }
                // Buffer writes ahead of libzstd so small serializer writes do not
                // incur per-token C stream transitions.
                Box::new(BufferedZstd(io::BufWriter::with_capacity(256 << 10, e)))
            }
            #[cfg(feature = "brotli")]
            Codec::Brotli => {
                let q = level.map_or(5, |l| l.0.clamp(0, 11)) as u32;
                Box::new(brotli::CompressorWriter::new(w, 64 << 10, q, 22))
            }
            #[allow(unreachable_patterns)]
            c => return Err(c.unsupported()),
        })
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

struct Plain<W>(W);

impl<W: Write> Write for Plain<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl<W: Write> FinishWrite for Plain<W> {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.0.flush()
    }
}

impl<W: Write> FinishWrite for flate2::write::GzEncoder<W> {
    fn finish(self: Box<Self>) -> io::Result<()> {
        (*self).finish()?.flush()
    }
}

/// Chunk size compressed per independent RFC 1952 gzip member by [`ParGzEncoder`].
const GZIP_CHUNK_BYTES: usize = 256 << 10;

/// Deterministic parallel multi-member gzip writer (RFC 1952 concatenated members).
///
/// Buffers input into fixed-size chunks, compresses full batches in parallel with Rayon,
/// and writes the resulting members in exact input order. Small inputs (at most one
/// chunk) emit a single standard gzip member on the calling thread.
struct ParGzEncoder<W: Write> {
    inner: W,
    level: u32,
    max_batch: usize,
    pending: Vec<Vec<u8>>,
    cur: Vec<u8>,
    wrote_any: bool,
    poisoned: bool,
}

impl<W: Write> ParGzEncoder<W> {
    fn new(inner: W, level: u32, threads: usize) -> Self {
        let max_batch = threads.clamp(2, 16);
        Self {
            inner,
            level,
            max_batch,
            pending: Vec::with_capacity(max_batch),
            cur: Vec::new(),
            wrote_any: false,
            poisoned: false,
        }
    }

    #[inline]
    fn check_poisoned(&self) -> io::Result<()> {
        if self.poisoned {
            Err(io::Error::other(
                "parallel gzip encoder failed on an earlier write",
            ))
        } else {
            Ok(())
        }
    }

    fn compress_one(chunk: &[u8], level: u32) -> io::Result<Vec<u8>> {
        let mut enc = flate2::write::GzEncoder::new(
            Vec::with_capacity(chunk.len() / 3 + 64),
            flate2::Compression::new(level),
        );
        enc.write_all(chunk)?;
        enc.finish()
    }

    fn drain_batch(&mut self) -> io::Result<()> {
        self.check_poisoned()?;
        if self.pending.is_empty() {
            return Ok(());
        }
        let level = self.level;
        if self.pending.len() == 1 {
            let chunk = self.pending.pop().unwrap();
            let compressed = match Self::compress_one(&chunk, level) {
                Ok(c) => c,
                Err(e) => {
                    self.poisoned = true;
                    return Err(e);
                }
            };
            if let Err(e) = self.inner.write_all(&compressed) {
                self.poisoned = true;
                return Err(e);
            }
            self.wrote_any = true;
            return Ok(());
        }
        use rayon::prelude::*;
        let batch = std::mem::take(&mut self.pending);
        let compressed: io::Result<Vec<Vec<u8>>> = batch
            .into_par_iter()
            .map(|chunk| Self::compress_one(&chunk, level))
            .collect();
        let members = match compressed {
            Ok(m) => m,
            Err(e) => {
                self.poisoned = true;
                return Err(e);
            }
        };
        for member in members {
            if let Err(e) = self.inner.write_all(&member) {
                self.poisoned = true;
                return Err(e);
            }
        }
        self.wrote_any = true;
        Ok(())
    }
}

impl<W: Write> Write for ParGzEncoder<W> {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        self.check_poisoned()?;
        let total = buf.len();
        while !buf.is_empty() {
            if self.cur.is_empty() && buf.len() >= GZIP_CHUNK_BYTES {
                self.pending.push(buf[..GZIP_CHUNK_BYTES].to_vec());
                buf = &buf[GZIP_CHUNK_BYTES..];
                if self.pending.len() >= self.max_batch {
                    self.drain_batch()?;
                }
                continue;
            }
            if self.cur.capacity() < GZIP_CHUNK_BYTES {
                self.cur
                    .reserve(GZIP_CHUNK_BYTES.saturating_sub(self.cur.len()));
            }
            let take = (GZIP_CHUNK_BYTES - self.cur.len()).min(buf.len());
            self.cur.extend_from_slice(&buf[..take]);
            buf = &buf[take..];
            if self.cur.len() == GZIP_CHUNK_BYTES {
                let full = std::mem::take(&mut self.cur);
                self.pending.push(full);
                if self.pending.len() >= self.max_batch {
                    self.drain_batch()?;
                }
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check_poisoned()?;
        if !self.cur.is_empty() {
            let tail = std::mem::take(&mut self.cur);
            self.pending.push(tail);
        }
        self.drain_batch()?;
        if let Err(e) = self.inner.flush() {
            self.poisoned = true;
            return Err(e);
        }
        Ok(())
    }
}

impl<W: Write> FinishWrite for ParGzEncoder<W> {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.check_poisoned()?;
        if !self.cur.is_empty() {
            let tail = std::mem::take(&mut self.cur);
            self.pending.push(tail);
        }
        self.drain_batch()?;
        if !self.wrote_any {
            // An empty gzip stream must still emit one valid empty member.
            let empty = match Self::compress_one(&[], self.level) {
                Ok(c) => c,
                Err(e) => {
                    self.poisoned = true;
                    return Err(e);
                }
            };
            if let Err(e) = self.inner.write_all(&empty) {
                self.poisoned = true;
                return Err(e);
            }
        }
        if let Err(e) = self.inner.flush() {
            self.poisoned = true;
            return Err(e);
        }
        Ok(())
    }
}

impl<W: Write> FinishWrite for lz4_flex::frame::FrameEncoder<W> {
    fn finish(self: Box<Self>) -> io::Result<()> {
        (*self).finish().map_err(io::Error::other)?.flush()
    }
}

impl<W: Write> FinishWrite for liblzma::write::XzEncoder<W> {
    fn finish(self: Box<Self>) -> io::Result<()> {
        (*self).finish()?.flush()
    }
}

impl<W: Write> FinishWrite for bzip2::write::BzEncoder<W> {
    fn finish(self: Box<Self>) -> io::Result<()> {
        (*self).finish()?.flush()
    }
}

fn xz_reader<R: Read>(r: R) -> io::Result<liblzma::read::XzDecoder<R>> {
    let stream = liblzma::stream::Stream::new_stream_decoder(
        Codec::XZ_MEMORY_LIMIT,
        liblzma::stream::CONCATENATED,
    )?;
    Ok(liblzma::read::XzDecoder::new_stream(r, stream))
}

#[cfg(feature = "zstd")]
struct BufferedZstd<'a, W: Write>(io::BufWriter<zstd::stream::write::Encoder<'a, W>>);

#[cfg(feature = "zstd")]
impl<W: Write> Write for BufferedZstd<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.0.write_all(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(feature = "zstd")]
impl<W: Write> FinishWrite for BufferedZstd<'_, W> {
    fn finish(self: Box<Self>) -> io::Result<()> {
        let encoder = self.0.into_inner().map_err(|e| e.into_error())?;
        encoder.finish()?.flush()
    }
}

#[cfg(feature = "zstd")]
impl<W: Write> FinishWrite for zstd::stream::write::Encoder<'_, W> {
    fn finish(self: Box<Self>) -> io::Result<()> {
        (*self).finish()?.flush()
    }
}

#[cfg(feature = "brotli")]
impl<W: Write> FinishWrite for brotli::CompressorWriter<W> {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.flush()?;
        // `into_inner` writes the final meta-block
        self.into_inner().flush()
    }
}

/// Reads LZ4 frames one after another (the frame decoder stops after one).
struct Lz4Frames<R: io::BufRead>(Option<lz4_flex::frame::FrameDecoder<R>>);

impl<R: io::BufRead> Read for Lz4Frames<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let Some(d) = &mut self.0 else { return Ok(0) };
            let n = d.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            // the end of a frame: another one follows unless the input is done
            let mut r = self.0.take().expect("decoder").into_inner();
            if r.fill_buf()?.is_empty() {
                return Ok(0);
            }
            self.0 = Some(lz4_flex::frame::FrameDecoder::new(r));
        }
    }
}

/// Fails once more than `limit` bytes were read.
struct LimitedRead<R, E = Error> {
    inner: R,
    read: u64,
    limit: u64,
    _err: std::marker::PhantomData<fn() -> E>,
}

impl<R: Read, E> Read for LimitedRead<R, E>
where
    E: From<Error> + std::error::Error + Send + Sync + 'static,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // Return all bytes within the budget even when a buffered consumer asks
        // for more. Once exhausted, probe a single byte to distinguish EOF from
        // an over-limit stream without substantial decoder read-ahead.
        if self.read <= self.limit {
            let remaining = self.limit - self.read;
            let len = remaining.max(1).min(buf.len() as u64) as usize;
            let n = self.inner.read(&mut buf[..len])?;
            self.read = self.read.saturating_add(n as u64);
            if self.read <= self.limit {
                return Ok(n);
            }
        }
        Err(io::Error::other(E::from(
            Error::DecompressedBytesExceeded {
                limit: self.limit,
                requested: self.read,
            },
        )))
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
    } else {
        Error::Io(e)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_brotli_decoders_have_no_planned_bound() {
        for codec in Codec::ALL {
            assert_eq!(codec.decoder_bytes().is_none(), codec == Codec::Brotli);
        }
    }

    #[test]
    fn buffered_reads_return_remaining_budget_and_distinguish_eof() {
        for data in [b"abc".as_slice(), b"abcd".as_slice()] {
            let mut limited = Codec::None.reader(data, Some(3)).unwrap();
            let mut large = [0; 128 << 10];
            assert_eq!(limited.read(&mut large).unwrap(), 3);
            assert_eq!(&large[..3], b"abc");
            assert_eq!(limited.read(&mut []).unwrap(), 0);
            if data.len() == 3 {
                assert_eq!(limited.read(&mut large).unwrap(), 0);
            } else {
                let error = io_error(limited.read(&mut large).unwrap_err());
                assert!(matches!(
                    error,
                    Error::DecompressedBytesExceeded {
                        limit: 3,
                        requested: 4,
                    }
                ));
                assert!(limited.read(&mut large).is_err());
                assert_eq!(limited.read(&mut []).unwrap(), 0);
            }
        }
    }

    use super::*;

    fn roundtrip(c: Codec) {
        let data: Vec<u8> = (0..200_000u32)
            .flat_map(|i| format!("<s{i}> <p> \"o {}\" .\n", i % 97).into_bytes())
            .collect();
        let mut out = Vec::new();
        let mut w = c.writer(&mut out, None, 2).unwrap();
        w.write_all(&data).unwrap();
        w.finish().unwrap();
        if c != Codec::None {
            assert!(out.len() < data.len() / 3, "{c}: {}", out.len());
        }
        if c != Codec::Brotli {
            assert_eq!(Codec::sniff(&out), (c != Codec::None).then_some(c));
        }
        // two concatenated frames decode to both (brotli has no frames)
        let mut two = out.clone();
        if c != Codec::Brotli {
            two.extend_from_slice(&out);
        }
        let copies = if c == Codec::Brotli { 1 } else { 2 };
        let mut back = Vec::new();
        c.reader(&two[..], None)
            .unwrap()
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back.len(), data.len() * copies, "{c}");
        assert_eq!(&back[..data.len()], &data[..]);
        let mut send_back = Vec::new();
        c.reader_send(&two[..], None)
            .unwrap()
            .read_to_end(&mut send_back)
            .unwrap();
        assert_eq!(send_back, back, "Send reader: {c}");
        // a limit below the decompressed size is a budget error
        let e = c
            .reader(&out[..], Some(1000))
            .unwrap()
            .read_to_end(&mut Vec::new())
            .unwrap_err();
        assert!(
            matches!(io_error(e), Error::DecompressedBytesExceeded { .. }),
            "{c}"
        );
    }

    #[test]
    fn roundtrips() {
        for c in Codec::ALL {
            if c.supported() {
                roundtrip(c);
            }
        }
    }

    #[test]
    fn names_and_detection() {
        let p = Path::new;
        assert_eq!(Codec::from_extension(p("a.ttl.ZST")), Some(Codec::Zstd));
        assert_eq!(Codec::from_extension(p("a.nq.gz")), Some(Codec::Gzip));
        assert_eq!(Codec::from_extension(p("a.rdf.XZ")), Some(Codec::Xz));
        assert_eq!(Codec::from_extension(p("a.nt.bz2")), Some(Codec::Bzip2));
        assert_eq!(Codec::from_extension(p("a.ttl")), None);
        assert_eq!(Codec::strip_extension("a.ttl.br"), "a.ttl");
        assert_eq!(Codec::strip_extension("a.rdf.XZ"), "a.rdf");
        assert_eq!(Codec::strip_extension("a.nt.bz2"), "a.nt");
        assert_eq!(Codec::parse("zst").unwrap(), Codec::Zstd);
        assert_eq!(Codec::parse("xz").unwrap(), Codec::Xz);
        assert_eq!(Codec::parse("BZ2").unwrap(), Codec::Bzip2);
        assert_eq!(Codec::parse("bzip2").unwrap(), Codec::Bzip2);
        assert_eq!(Codec::sniff(b"\xfd7zXZ\0"), Some(Codec::Xz));
        assert_eq!(Codec::sniff(b"\xfd7zX"), None);
        assert_eq!(
            Codec::sniff(b"BZh91AY&SY\x01\x02"),
            Some(Codec::Bzip2),
            "first block"
        );
        assert_eq!(
            Codec::sniff(b"BZh9\x17\x72\x45\x38\x50\x90\0\0\0\0"),
            Some(Codec::Bzip2),
            "empty stream"
        );
        assert_eq!(Codec::sniff(b"BZh9"), None);
        assert_eq!(Codec::sniff(b"BZh0"), None);
        // a CSV header that starts like a bzip2 header is text
        let csv = b"BZh1,count\nx,1\n";
        assert_eq!(Codec::sniff(csv), None);
        assert_eq!(
            Codec::detect(None, &csv[..Codec::MAGIC_LEN], Some(p("x.csv"))).unwrap(),
            (Codec::None, None)
        );
        assert_eq!(Codec::Xz.content_encoding(), None);
        assert_eq!(Codec::Bzip2.content_encoding(), None);
        assert_eq!(Codec::from_content_encoding("xz"), None);
        assert!(Codec::parse("compress").is_err());
        let gz = [0x1f, 0x8b, 8, 0];
        // magic wins over the name, with a warning
        let (c, warn) = Codec::detect(None, &gz, Some(p("x.ttl.zst"))).unwrap();
        assert_eq!(c, Codec::Gzip);
        assert!(warn.unwrap().contains("gzip"));
        // an explicit codec that disagrees with the data is an error
        assert!(Codec::detect(Some(Codec::Brotli), &gz, None).is_err());
        assert!(Codec::detect(Some(Codec::Zstd), b"<a> ", None).is_err());
        assert!(Codec::detect(Some(Codec::Xz), &gz, None).is_err());
        assert_eq!(
            Codec::detect(None, b"\xfd7zXZ\0", Some(p("x.rdf.bz2")))
                .unwrap()
                .0,
            Codec::Xz
        );
        // brotli only by name or choice
        assert_eq!(
            Codec::detect(None, b"\x0b\x02", Some(p("x.nt.br")))
                .unwrap()
                .0,
            Codec::Brotli
        );
        assert_eq!(
            Codec::detect(None, b"<a> <b>", None).unwrap(),
            (Codec::None, None)
        );
    }

    fn compressed(c: Codec, data: &[u8], level: Option<Level>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut writer = c.writer(&mut out, level, 1).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap();
        out
    }

    struct ShortReads<R>(R);

    impl<R: Read> Read for ShortReads<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = buf.len().min(1);
            self.0.read(&mut buf[..len])
        }
    }

    #[test]
    fn real_bzip2_streams_are_sniffed_at_every_level() {
        for level in [1, 9] {
            for data in [&b""[..], b"<a> <b> <c> .\n"] {
                let out = compressed(Codec::Bzip2, data, Some(Level(level)));
                assert_eq!(
                    Codec::sniff(&out[..Codec::MAGIC_LEN]),
                    Some(Codec::Bzip2),
                    "level {level}, {} bytes",
                    data.len()
                );
            }
        }
    }

    #[test]
    fn xz_and_bzip2_read_all_members_from_fragmented_input() {
        for c in [Codec::Xz, Codec::Bzip2] {
            let mut input = compressed(c, b"first", None);
            // xz permits padding between streams, in multiples of four bytes.
            if c == Codec::Xz {
                input.extend_from_slice(&[0; 4]);
            }
            input.extend(compressed(c, b"second", None));
            let mut reader = c.reader_send(ShortReads(&input[..]), Some(11)).unwrap();
            let mut output = String::new();
            reader.read_to_string(&mut output).unwrap();
            assert_eq!(output, "firstsecond", "{c}");
        }
    }

    #[test]
    fn xz_and_bzip2_reject_truncated_members_and_trailing_garbage() {
        for c in [Codec::Xz, Codec::Bzip2] {
            let first = compressed(c, b"first", None);
            let second = compressed(c, b"second", None);
            let mut truncated = first.clone();
            truncated.extend_from_slice(&second[..second.len() - 2]);
            let mut garbage = first;
            garbage.extend_from_slice(b"not a compressed stream");
            for input in [truncated, garbage] {
                assert!(
                    c.reader(&input[..], None)
                        .unwrap()
                        .read_to_end(&mut Vec::new())
                        .is_err(),
                    "{c} must not silently accept a broken later member"
                );
            }
        }
    }

    #[test]
    fn xz_and_bzip2_levels_are_clamped_and_finished() {
        for c in [Codec::Xz, Codec::Bzip2] {
            for level in [-1, 10] {
                let out = compressed(c, b"complete archive", Some(Level(level)));
                let mut back = Vec::new();
                c.reader(&out[..], None)
                    .unwrap()
                    .read_to_end(&mut back)
                    .unwrap();
                assert_eq!(back, b"complete archive", "{c}, level {level}");
            }
        }
    }

    #[test]
    fn xz_and_bzip2_produce_output_before_consuming_the_input() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Counted<R> {
            reader: R,
            consumed: Arc<AtomicUsize>,
        }
        impl<R: Read> Read for Counted<R> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.reader.read(buf)?;
                self.consumed.fetch_add(n, Ordering::Relaxed);
                Ok(n)
            }
        }

        // Incompressible input spanning many bzip2 blocks. A single highly
        // compressible block would not distinguish incremental reading from
        // eagerly consuming the entire compressed source.
        let mut seed = 0x12345678u32;
        let input: Vec<u8> = (0..2 << 20)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        for c in [Codec::Xz, Codec::Bzip2] {
            let archive = compressed(c, &input, Some(Level(0)));
            let consumed = Arc::new(AtomicUsize::new(0));
            let mut reader = c
                .reader_send(
                    Counted {
                        reader: &archive[..],
                        consumed: consumed.clone(),
                    },
                    None,
                )
                .unwrap();
            assert_eq!(consumed.load(Ordering::Relaxed), 0, "{c}");
            let mut byte = [0];
            reader.read_exact(&mut byte).unwrap();
            assert_eq!(byte[0], input[0], "{c}");
            assert!(
                consumed.load(Ordering::Relaxed) < archive.len() / 2,
                "{c} consumed the input before producing output"
            );
        }
    }

    #[test]
    fn xz_dictionary_memory_is_capped_before_allocation() {
        let mut archive = compressed(Codec::Xz, b"small output", Some(Level(0)));
        let header_len = (usize::from(archive[12]) + 1) * 4;
        let header = &mut archive[12..12 + header_len];
        // An ordinary xz encoder writes one LZMA2 filter with one property byte.
        assert_eq!(&header[1..4], &[0, 0x21, 1]);
        header[4] = 40; // Valid LZMA2 property requesting a 4 GiB dictionary.
        let crc_offset = header_len - 4;
        // XZ block-header CRC32 (IEEE): recompute it so the decoder reaches the
        // dictionary limit rather than rejecting a malformed header checksum.
        let mut crc = !0u32;
        for &byte in &header[..crc_offset] {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        header[crc_offset..].copy_from_slice(&(!crc).to_le_bytes());
        let error = Codec::Xz
            .reader(&archive[..], None)
            .unwrap()
            .read_to_end(&mut Vec::new())
            .unwrap_err();
        assert!(error.to_string().contains("memory"), "{error}");
    }

    #[test]
    fn par_gzip_roundtrip_and_determinism() {
        // Test empty, small (< 1 chunk), exact chunk boundary, and multi-chunk inputs
        // with various write slice sizes.
        let mut big = Vec::with_capacity(GZIP_CHUNK_BYTES * 3 + 12345);
        for i in 0..80_000u32 {
            big.extend_from_slice(
                format!("<http://e/s{i}> <http://e/p> \"value {i}\" .\n").as_bytes(),
            );
        }
        assert!(big.len() > GZIP_CHUNK_BYTES * 3);

        for data in [
            &[][..],
            b"hello world"[..].as_ref(),
            &big[..GZIP_CHUNK_BYTES],
            &big[..],
        ] {
            let mut out1 = Vec::new();
            let mut w1 = Codec::Gzip.writer(&mut out1, None, 4).unwrap();
            for chunk in data.chunks(13_337) {
                w1.write_all(chunk).unwrap();
            }
            w1.finish().unwrap();

            let mut out2 = Vec::new();
            let mut w2 = Codec::Gzip.writer(&mut out2, None, 4).unwrap();
            w2.write_all(data).unwrap();
            w2.finish().unwrap();

            assert_eq!(
                out1, out2,
                "parallel gzip must be byte-for-byte deterministic"
            );
            assert_eq!(Codec::sniff(&out1), Some(Codec::Gzip));
            let mut decoded = Vec::new();
            Codec::Gzip
                .reader(&out1[..], None)
                .unwrap()
                .read_to_end(&mut decoded)
                .unwrap();
            assert_eq!(decoded, data);
        }
    }

    #[test]
    fn par_gzip_flush_makes_buffered_bytes_visible() {
        use std::cell::RefCell;
        use std::rc::Rc;

        struct SharedBuf(Rc<RefCell<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.borrow_mut().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let out = Rc::new(RefCell::new(Vec::new()));
        let mut w = Codec::Gzip.writer(SharedBuf(out.clone()), None, 4).unwrap();
        let part1 = b"first flushed chunk before finish";
        w.write_all(part1).unwrap();
        // Before flush, small input is buffered.
        assert!(out.borrow().is_empty());
        w.flush().unwrap();
        // After flush, a complete gzip member must be visible in the sink.
        let flushed = out.borrow().clone();
        assert!(!flushed.is_empty());
        let mut back = Vec::new();
        Codec::Gzip
            .reader(&flushed[..], None)
            .unwrap()
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, part1);

        // Subsequent writes + finish produce valid concatenated members.
        let part2 = vec![b'x'; GZIP_CHUNK_BYTES + 123];
        w.write_all(&part2).unwrap();
        w.finish().unwrap();
        let full = out.borrow().clone();
        let mut decoded = Vec::new();
        Codec::Gzip
            .reader(&full[..], None)
            .unwrap()
            .read_to_end(&mut decoded)
            .unwrap();
        let mut expected = part1.to_vec();
        expected.extend_from_slice(&part2);
        assert_eq!(decoded, expected);
    }

    #[test]
    fn par_gzip_poisoned_after_sink_error() {
        struct ShortThenWouldBlock {
            writes: usize,
        }
        impl Write for ShortThenWouldBlock {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                if self.writes == 1 {
                    // Partial short write, then write_all calls write() again.
                    Ok(buf.len().min(4))
                } else {
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "would block"))
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut w = Codec::Gzip
            .writer(ShortThenWouldBlock { writes: 0 }, None, 4)
            .unwrap();
        w.write_all(b"payload that fails on flush").unwrap();
        assert_eq!(
            w.flush().unwrap_err().kind(),
            io::ErrorKind::WouldBlock,
            "flush must report the sink error"
        );
        // After poisoning, every subsequent write/flush/finish MUST fail rather than
        // reporting Ok on a damaged stream.
        assert!(w.write_all(b"more").is_err());
        assert!(w.flush().is_err());
        assert!(w.finish().is_err());
    }
}
