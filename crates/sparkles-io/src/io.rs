//! RDF input: format detection and (parallel) parsing of sources (RIOT equivalent).

use crate::codec::Codec;
use crate::jena_formats::JenaFormat;
use crate::mapping::map_published;
use crate::{Error, FromIoError, Result};
use memmap2::Mmap;
use oxrdf::{GraphName, NamedNode, Quad};
pub use oxrdfio::RdfFormat;
use oxrdfio::RdfParser;
use parking_lot::{Condvar, Mutex};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[cfg(test)]
mod rdfxml_entity_tests;
#[cfg(test)]
mod rdfxml_parallel_tests;
mod rdfxml_split;
mod rdfxml_stream;

/// Minimum bytes per chunk before splitting a document for parallel parsing.
const PARALLEL_MIN_CHUNK: usize = 1 << 20;

/// Input parsing policy. Streaming avoids a whole decompressed document buffer;
/// individual terms and syntax-specific parser state still occupy memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParseMode {
    /// Keep the parallel mapped-file path for uncompressed line formats and
    /// Turtle. Compressed line formats use bounded parallel blocks. Other inputs
    /// buffer at most 128 MiB for Turtle/TriG or 8 MiB for other syntaxes
    /// before selecting a reader parser; sources can override this allowance.
    /// A [`SourceData::Reader`] stream of a line-based syntax is parsed in bounded
    /// parallel blocks whatever its compression, and other streams are probed like
    /// compressed documents. An RDF/XML document past the allowance is cut between the
    /// children of its root as it is read, and the pieces are parsed in parallel with at
    /// most 64 MiB of them in memory.
    #[default]
    Auto,
    /// Parse directly from a reader, one quad at a time, in every RDF syntax.
    Streaming,
    /// Use the whole-document slice parser, decompressing into memory if needed.
    Buffered,
}

impl std::str::FromStr for ParseMode {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "streaming" => Ok(Self::Streaming),
            "buffered" => Ok(Self::Buffered),
            _ => Err(Error::invalid(
                "parse mode must be auto, streaming or buffered",
            )),
        }
    }
}

/// Input buffering for reader parsing. The syntax parser retains its own token limits.
const INPUT_BUFFER_BYTES: usize = 128 << 10;
const AUTO_BUFFER_BYTES: usize = 8 << 20;
const TURTLE_AUTO_BUFFER_BYTES: usize = 128 << 20;

pub enum SourceData {
    File(PathBuf),
    Bytes(Vec<u8>),
    /// A stream that is read once, from start to end, such as a socket or a Python file
    /// object. The loader reads it as it arrives and never copies it to a temporary file.
    /// Compression detection reads its first bytes ahead, and automatic parsing of a
    /// syntax that is not line-based reads at most the source's buffering allowance ahead.
    /// A second read of the source fails with [`Error::Invalid`].
    Reader(ReaderSource),
}

impl SourceData {
    /// A source read once from `reader` (see [`SourceData::Reader`]).
    pub fn reader(reader: impl Read + Send + 'static) -> SourceData {
        SourceData::Reader(ReaderSource::new(reader))
    }
}

/// The stream of a [`SourceData::Reader`], with the bytes read ahead of the parser.
pub struct ReaderSource(Mutex<ReaderState>);

struct ReaderState {
    /// bytes read ahead, which come before the rest of `reader`
    head: Vec<u8>,
    /// `None` once the parser has taken the stream
    reader: Option<Box<dyn Read + Send>>,
    /// `reader` and `head` hold the decompressed stream (see [`ReaderSource::decode_with_check`])
    decoded: bool,
    /// the write controls of the raw stream, which apply once it is decoded
    controls: Controls,
}

/// A cancellation/deadline check callback that returns `Err(io::Error::other(...))`
/// when a write should stop.
pub type CheckFn = Arc<dyn Fn() -> std::io::Result<()> + Send + Sync>;

/// Receives the number of raw bytes read from a stream since its last call.
#[doc(hidden)]
pub type MeterFn = Arc<dyn Fn(u64) + Send + Sync>;

/// The write controls of a [`ReaderSource`], shared with its [`Controlled`] stream.
type Controls = Arc<Mutex<ReadControls>>;

#[derive(Default)]
struct ReadControls {
    /// checked before every read
    check: Option<CheckFn>,
    on_read: Option<MeterFn>,
    /// The stream is read under the lock of its [`ReaderState`], so its reports wait in
    /// `unreported` until [`ReaderSource::with_state`] has released that lock.
    held: bool,
    unreported: u64,
}

/// Raw bytes a reader takes between two reports, so that a source read in small pieces
/// does not pay for a report on each.
const METER_BYTES: u64 = 64 << 10;

/// A raw stream that checks the write controls before every read, beneath the decoder,
/// which can make many reads of its own, such as through a long gzip header.
struct Controlled {
    inner: Box<dyn Read + Send>,
    controls: Controls,
    /// bytes read and not yet reported
    pending: u64,
}

impl Controlled {
    /// Report the pending bytes. They are kept while the stream has no meter. The meter
    /// runs without a lock of the source, since it can lead to an observer that asks the
    /// source for its codec.
    fn report(&mut self) {
        if self.pending == 0 {
            return;
        }
        let on_read = {
            let mut controls = self.controls.lock();
            let Some(on_read) = controls.on_read.clone() else {
                return;
            };
            if controls.held {
                controls.unreported += std::mem::take(&mut self.pending);
                return;
            }
            on_read
        };
        on_read(std::mem::take(&mut self.pending));
    }
}

impl Read for Controlled {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // One lock serves the check and the meter, so a stream without a meter takes no
        // second one.
        let metered = {
            let controls = self.controls.lock();
            if let Some(check) = &controls.check {
                check()?;
            }
            controls.on_read.is_some()
        };
        let n = self.inner.read(buf)?;
        self.pending += n as u64;
        if metered && (n == 0 || self.pending >= METER_BYTES) {
            self.report();
        }
        Ok(n)
    }
}

impl Drop for Controlled {
    fn drop(&mut self) {
        self.report();
    }
}

impl ReaderState {
    /// Read ahead until `until` bytes are held, of the `n` that the caller wants in all.
    fn read_ahead<E: FromIoError>(
        &mut self,
        until: usize,
        n: usize,
        check: &dyn Fn() -> std::result::Result<(), E>,
    ) -> std::result::Result<usize, E> {
        let ReaderState { head, reader, .. } = self;
        let Some(reader) = reader.as_mut() else {
            return Err(E::from(Error::invalid(
                "a reader source can be read only once",
            )));
        };
        while head.len() < until {
            check()?;
            let start = head.len();
            let target = start + (until - start).min(INPUT_BUFFER_BYTES);
            if target > head.capacity() {
                let cap = head.capacity().saturating_mul(2).max(target).min(n);
                head.reserve_exact(cap - head.len());
            }
            head.resize(target, 0);
            match reader.read(&mut head[start..]) {
                Ok(k) => {
                    head.truncate(start + k);
                    if k == 0 {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => head.truncate(start),
                Err(e) => {
                    head.truncate(start);
                    return Err(E::from_io_error(e));
                }
            }
        }
        Ok(head.len())
    }

    /// See [`ReaderSource::decode_with_check`].
    fn decode(
        &mut self,
        codec: Codec,
        max_decompressed: Option<u64>,
        check: CheckFn,
    ) -> Result<()> {
        self.controls.lock().check = Some(check);
        if self.decoded {
            return Ok(());
        }
        let Some(reader) = self.reader.take() else {
            return Err(Error::invalid("a reader source can be read only once"));
        };
        let head = std::mem::take(&mut self.head);
        let raw = Controlled {
            inner: reader,
            controls: self.controls.clone(),
            pending: head.len() as u64,
        };
        let replayed = PrefixReader {
            prefix: Some(Cursor::new(head)),
            reader: raw,
        };
        self.reader = Some(if codec == Codec::None {
            Box::new(replayed)
        } else {
            codec.reader_send(replayed, max_decompressed)?
        });
        self.decoded = true;
        Ok(())
    }
}

impl ReaderSource {
    pub fn new(reader: impl Read + Send + 'static) -> ReaderSource {
        ReaderSource(Mutex::new(ReaderState {
            head: Vec::new(),
            reader: Some(Box::new(reader)),
            decoded: false,
            controls: Arc::default(),
        }))
    }

    /// A stream whose compression has already been decoded (such as an HTTP `LOAD` body
    /// decoded under its outbound response budget). Every read still checks the write
    /// controls once [`decode_with_check`](Self::decode_with_check) installs them.
    #[doc(hidden)]
    pub fn new_decoded(reader: impl Read + Send + 'static) -> ReaderSource {
        let controls: Controls = Arc::default();
        let raw = Controlled {
            inner: Box::new(reader),
            controls: Arc::clone(&controls),
            pending: 0,
        };
        ReaderSource(Mutex::new(ReaderState {
            head: Vec::new(),
            reader: Some(Box::new(raw)),
            decoded: true,
            controls,
        }))
    }

    /// Report the bytes of the raw stream to `on_read` as they are read, before they are
    /// decompressed. It takes effect with [`decode_with_check`](Self::decode_with_check),
    /// which also counts the bytes that were read ahead before it.
    #[doc(hidden)]
    pub fn meter(&self, on_read: MeterFn) {
        self.0.lock().controls.lock().on_read = Some(on_read);
    }

    /// Whether [`meter`](Self::meter) has been set.
    #[doc(hidden)]
    pub fn metered(&self) -> bool {
        self.0.lock().controls.lock().on_read.is_some()
    }

    /// Run `f`, which may read the stream, under the lock of the state. The bytes it reads
    /// are reported to the meter after the lock is released.
    fn with_state<T>(&self, f: impl FnOnce(&mut ReaderState) -> T) -> T {
        let mut state = self.0.lock();
        state.controls.lock().held = true;
        let out = f(&mut state);
        let (on_read, n) = {
            let mut controls = state.controls.lock();
            controls.held = false;
            let n = std::mem::take(&mut controls.unreported);
            (controls.on_read.clone(), n)
        };
        drop(state);
        if n > 0
            && let Some(on_read) = on_read
        {
            on_read(n);
        }
        out
    }

    /// The first `n` bytes of the stream (fewer at its end), kept to be read again.
    fn peek<E: FromIoError>(&self, n: usize) -> std::result::Result<Vec<u8>, E> {
        self.with_state(|state| -> std::result::Result<Vec<u8>, E> {
            let len = state.read_ahead(n, n, &|| Ok(()))?;
            Ok(state.head[..n.min(len)].to_vec())
        })
    }

    /// Read ahead until `n` bytes are held or the stream ends, and return how many are
    /// held. The bytes are kept to be read again. `check` runs before each read, so that
    /// a write's cancellation and deadline stop a slow stream.
    #[doc(hidden)]
    pub fn read_ahead<E: FromIoError>(
        &self,
        n: usize,
        check: &dyn Fn() -> std::result::Result<(), E>,
    ) -> std::result::Result<usize, E> {
        loop {
            let (held, until) = self.with_state(|state| {
                // A metered stream is read in steps, which are reported in between.
                let until = if state.controls.lock().on_read.is_some() {
                    n.min(state.head.len().saturating_add(INPUT_BUFFER_BYTES))
                } else {
                    n
                };
                state.read_ahead(until, n, check).map(|held| (held, until))
            })?;
            if until == n || held < until {
                return Ok(held);
            }
        }
    }

    /// Put the decompressing reader of `codec` in front of the stream, with the bytes
    /// read ahead replayed into it, so that later reads ahead count decoded bytes. The
    /// source's compression is then [`Codec::None`]. Every later read of the raw stream,
    /// including the decoder's own, first checks `check`. A second call only replaces
    /// the check.
    #[doc(hidden)]
    pub fn decode_with_check(
        &self,
        codec: Codec,
        max_decompressed: Option<u64>,
        check: CheckFn,
    ) -> Result<()> {
        self.with_state(|state| state.decode(codec, max_decompressed, check))
    }

    #[doc(hidden)]
    pub fn decoded(&self) -> bool {
        self.0.lock().decoded
    }

    #[doc(hidden)]
    pub fn head_capacity(&self) -> usize {
        self.0.lock().head.capacity()
    }

    /// The whole stream, from its first byte. A second call fails.
    fn take(&self) -> Result<Box<dyn Read + Send>> {
        let mut state = self.0.lock();
        let Some(reader) = state.reader.take() else {
            return Err(Error::invalid("a reader source can be read only once"));
        };
        let head = std::mem::take(&mut state.head);
        if head.is_empty() {
            return Ok(reader);
        }
        Ok(Box::new(PrefixReader {
            prefix: Some(Cursor::new(head)),
            reader,
        }))
    }
}

/// A W3C syntax or one of Jena's. Both [`RdfFormat`] and [`JenaFormat`] convert into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdfSyntax {
    Rdf(RdfFormat),
    Jena(JenaFormat),
    /// The OWL 2 functional-style syntax, read as the triples its axioms map to (OWL 2
    /// Mapping to RDF Graphs §2). It is an input syntax only: no writer produces it.
    OwlFunctional,
}

/// The names, file extensions and media type of the OWL 2 functional-style syntax.
const OFN_NAMES: &[&str] = &["ofn", "owl-functional", "functional", "owl/functional"];
const OFN_EXTENSIONS: &[&str] = &["ofn"];
/// The media type of the W3C OWL 2 functional-style syntax note.
pub const OFN_MEDIA_TYPE: &str = "text/owl-functional";

fn ofn_extension(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, e)| OFN_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

#[doc(hidden)]
pub fn rdf_format_from_name(s: &str) -> Option<RdfFormat> {
    let base = s.split(';').next()?.trim().to_ascii_lowercase();
    match base.as_str() {
        "application/ld+json" => return format_for_media_type(s),
        "application/json" | "application/xml" | "text/xml" => return None,
        _ => {}
    }
    crate::syntaxes::by_name(&base)
        .or_else(|| crate::syntaxes::by_media_type(&base))
        .filter(|f| *f != RdfFormat::N3)
}

impl RdfSyntax {
    /// The syntax of a file path by its extension, looking past a compression extension
    /// (`data.trix.gz`, `data.ttl.zst`).
    pub fn from_path(path: &Path) -> Option<RdfSyntax> {
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && ofn_extension(Codec::strip_extension(name))
        {
            return Some(RdfSyntax::OwlFunctional);
        }
        JenaFormat::from_path(path)
            .map(RdfSyntax::Jena)
            .or_else(|| format_for_path(path).map(|(f, _)| RdfSyntax::Rdf(f)))
    }

    /// The syntax of a media type or a format name (`ttl`, `nquads`, `trix`, `thrift`,
    /// `rdf/json`, `application/rdf+protobuf`, …), in any case. A media type may carry
    /// parameters.
    pub fn from_name(name: &str) -> Option<RdfSyntax> {
        let lower = name.trim().to_ascii_lowercase();
        let base = lower.split(';').next().unwrap_or("").trim();
        if OFN_NAMES.contains(&base) || base == OFN_MEDIA_TYPE {
            return Some(RdfSyntax::OwlFunctional);
        }
        JenaFormat::from_name(name)
            .map(RdfSyntax::Jena)
            .or_else(|| {
                rdf_format_from_name(name)
                    .or_else(|| format_for_media_type(name))
                    .map(RdfSyntax::Rdf)
            })
    }

    /// The syntax of a file extension without its dot (`ttl`, `nq`, `trix`, `rt`, `rj`).
    pub fn from_extension(ext: &str) -> Option<RdfSyntax> {
        let ext = ext.trim_start_matches('.').to_ascii_lowercase();
        if OFN_EXTENSIONS.contains(&ext.as_str()) {
            return Some(RdfSyntax::OwlFunctional);
        }
        JenaFormat::from_file_name(&format!("x.{ext}"))
            .map(RdfSyntax::Jena)
            .or_else(|| {
                format_for_path(Path::new(&format!("x.{ext}"))).map(|(f, _)| RdfSyntax::Rdf(f))
            })
    }

    /// The W3C syntax, when it is one.
    pub fn rdf(self) -> Option<RdfFormat> {
        match self {
            RdfSyntax::Rdf(f) => Some(f),
            RdfSyntax::Jena(_) | RdfSyntax::OwlFunctional => None,
        }
    }

    /// Jena's syntax, when it is one.
    pub fn jena(self) -> Option<JenaFormat> {
        match self {
            RdfSyntax::Rdf(_) | RdfSyntax::OwlFunctional => None,
            RdfSyntax::Jena(j) => Some(j),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RdfSyntax::Rdf(f) => f.name(),
            RdfSyntax::Jena(j) => j.name(),
            RdfSyntax::OwlFunctional => "OWL functional-style syntax",
        }
    }

    /// The media type, without parameters.
    pub fn media_type(self) -> &'static str {
        match self {
            RdfSyntax::Rdf(f) => f.media_type(),
            RdfSyntax::Jena(j) => j.media_type(),
            RdfSyntax::OwlFunctional => OFN_MEDIA_TYPE,
        }
    }

    /// Whether the syntax holds named graphs.
    pub fn supports_datasets(self) -> bool {
        match self {
            RdfSyntax::Rdf(f) => f.supports_datasets(),
            RdfSyntax::Jena(j) => j.quads(),
            RdfSyntax::OwlFunctional => false,
        }
    }
}

impl From<RdfFormat> for RdfSyntax {
    fn from(f: RdfFormat) -> RdfSyntax {
        RdfSyntax::Rdf(f)
    }
}

impl From<JenaFormat> for RdfSyntax {
    fn from(j: JenaFormat) -> RdfSyntax {
        RdfSyntax::Jena(j)
    }
}

pub struct Source {
    pub data: SourceData,
    pub format: RdfSyntax,
    /// The compression of the data: `None` detects it (magic bytes, then the file
    /// extension); a codec is checked against the magic bytes.
    pub compression: Option<Codec>,
    /// How the input is parsed. Automatic selection preserves parallel parsing
    /// without allocating an arbitrarily large decompressed document.
    pub parse_mode: ParseMode,
    /// Automatic whole-document buffering allowance in decoded bytes. None selects
    /// 128 MiB for Turtle/TriG or 8 MiB for other syntaxes; zero skips probing.
    /// Applies to bulk parsing of compressed structured documents and plain
    /// non-splittable files. Mapped parallel input and compressed line blocks keep
    /// their existing paths. Transaction callbacks use a reader in automatic mode.
    /// This is per source, not a shared memory budget for concurrent loads.
    pub auto_buffer_bytes: Option<usize>,
    /// Fail past this many decompressed bytes (input bytes for plain data).
    pub max_decompressed: Option<u64>,
    /// Load triples into this graph (default graph if `None`). Named graphs from quad
    /// formats are kept.
    pub graph: Option<NamedNode>,
    pub base: Option<String>,
    /// Human-readable name for errors.
    pub name: String,
    /// Skip the validation of IRIs and language tags (oxttl's lenient mode), for data
    /// such as DBpedia's whose IRIs are not all valid RFC 3987 IRIs. Syntax errors still
    /// fail.
    pub lenient: bool,
    /// The source is one graph, as the body of a Graph Store write is. A quad in a named
    /// graph in one of Jena's syntaxes is then a parse error, as Jena's graph readers
    /// refuse it. The W3C quad syntaxes keep their named graphs either way.
    pub triples_only: bool,
}

/// A zero-copy borrowed view of a [`Source`], used by facade crates (`sparkles-core`)
/// that wrap `Source` with their own `Codec` and `ParseMode` facade types.
#[doc(hidden)]
pub struct SourceRef<'a> {
    pub data: &'a SourceData,
    pub format: RdfSyntax,
    pub compression: Option<Codec>,
    pub parse_mode: ParseMode,
    pub auto_buffer_bytes: Option<usize>,
    pub max_decompressed: Option<u64>,
    pub graph: Option<&'a NamedNode>,
    pub base: Option<&'a str>,
    pub name: &'a str,
    pub lenient: bool,
    pub triples_only: bool,
    /// Called with the number of input bytes consumed since the last call, from the
    /// threads that read or parse the source. A reader reports the raw input in steps of
    /// 64 KiB, before it is decompressed, and a parser of a mapped document estimates its position every
    /// 65,536 quads, so the sum approximates the source's stored length.
    pub on_read: Option<OnRead<'a>>,
}

/// The callback of [`SourceRef::on_read`].
#[doc(hidden)]
pub type OnRead<'a> = &'a (dyn Fn(u64) + Sync);

/// A reader that reports the bytes it reads (see [`SourceRef::on_read`]).
struct Metered<'a, R> {
    inner: R,
    on_read: OnRead<'a>,
    /// bytes read and not yet reported
    pending: u64,
}

impl<R> Metered<'_, R> {
    fn report(&mut self) {
        if self.pending > 0 {
            (self.on_read)(std::mem::take(&mut self.pending));
        }
    }
}

impl<R: Read> Read for Metered<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pending += n as u64;
        if n == 0 || self.pending >= METER_BYTES {
            self.report();
        }
        Ok(n)
    }
}

impl<R> Drop for Metered<'_, R> {
    fn drop(&mut self) {
        self.report();
    }
}

/// Quads a slice parser yields between two reports of its estimated position.
const METER_QUADS: u32 = 1 << 16;

/// Estimates how far a slice parser has come. The parsers do not expose their offset, so
/// the length of a quad is estimated from the line length of a sample, since serializers
/// write about one triple on a line. A report never takes more than half of what is left,
/// which keeps the sum below the slice's length until [`finish`](Self::finish).
struct SliceMeter<'a> {
    on_read: Option<OnRead<'a>>,
    left: u64,
    step: u64,
    quads: u32,
}

impl<'a> SliceMeter<'a> {
    /// A meter of `len` bytes that look like the middle of `sample`.
    fn new(on_read: Option<OnRead<'a>>, sample: &[u8], len: usize) -> Self {
        let step = if on_read.is_some() {
            let mid = sample.len() / 2;
            let sample = &sample[mid..sample.len().min(mid + (64 << 10))];
            let lines = memchr::memchr_iter(b'\n', sample).count().max(1);
            (sample.len() / lines).clamp(16, 4096) as u64 * u64::from(METER_QUADS)
        } else {
            0
        };
        Self {
            on_read,
            left: len as u64,
            step,
            quads: 0,
        }
    }

    #[inline]
    fn quad(&mut self) {
        if let Some(on_read) = self.on_read {
            self.quads += 1;
            if self.quads == METER_QUADS {
                self.quads = 0;
                let n = self.step.min(self.left / 2);
                self.left -= n;
                on_read(n);
            }
        }
    }

    fn finish(self) {
        if let Some(on_read) = self.on_read {
            on_read(self.left);
        }
    }
}

impl SourceRef<'_> {
    fn buffer_limit(&self) -> usize {
        self.auto_buffer_bytes.unwrap_or(match self.format.rdf() {
            Some(RdfFormat::Turtle | RdfFormat::TriG) => TURTLE_AUTO_BUFFER_BYTES,
            _ => AUTO_BUFFER_BYTES,
        })
    }

    fn rdf_format(&self) -> Result<RdfFormat> {
        self.format.rdf().ok_or_else(|| {
            Error::Unsupported(format!(
                "{}: {} has no document parser",
                self.name,
                self.format.name()
            ))
        })
    }

    /// Detect the data's compression (see [`Source::codec`]).
    pub fn codec<E: FromIoError>(&self) -> std::result::Result<Codec, E> {
        let mut prefix = [0u8; Codec::MAGIC_LEN];
        let (n, path) = match self.data {
            SourceData::Bytes(b) => {
                let n = b.len().min(prefix.len());
                prefix[..n].copy_from_slice(&b[..n]);
                (n, None)
            }
            SourceData::File(p) => {
                let mut f = File::open(p).map_err(Error::from)?;
                let mut n = 0;
                while n < prefix.len() {
                    match f.read(&mut prefix[n..]) {
                        Ok(0) => break,
                        Ok(k) => n += k,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e) => return Err(E::from(Error::from(e))),
                    }
                }
                (n, Some(p.as_path()))
            }
            // a decoded stream holds the decompressed bytes
            SourceData::Reader(r) if r.decoded() => return Ok(Codec::None),
            SourceData::Reader(r) => {
                let head = r.peek::<E>(prefix.len())?;
                prefix[..head.len()].copy_from_slice(&head);
                (head.len(), None)
            }
        };
        let (codec, warning) = Codec::detect(self.compression, &prefix[..n], path)?;
        if let Some(w) = warning {
            tracing::warn!(target: "sparkles::io", "{w}");
        }
        if !codec.supported() {
            return Err(E::from(Error::Unsupported(format!(
                "{}: built without {}",
                self.name,
                codec.name()
            ))));
        }
        Ok(codec)
    }
}

impl Source {
    #[doc(hidden)]
    pub fn as_source_ref(&self) -> SourceRef<'_> {
        SourceRef {
            data: &self.data,
            format: self.format,
            compression: self.compression,
            parse_mode: self.parse_mode,
            auto_buffer_bytes: self.auto_buffer_bytes,
            max_decompressed: self.max_decompressed,
            graph: self.graph.as_ref(),
            base: self.base.as_deref(),
            name: &self.name,
            lenient: self.lenient,
            triples_only: self.triples_only,
            on_read: None,
        }
    }

    pub fn from_path(path: &Path, graph: Option<NamedNode>) -> Result<Source> {
        let format = RdfSyntax::from_path(path).ok_or_else(|| {
            Error::invalid(format!("cannot determine RDF format of {}", path.display()))
        })?;
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Ok(Source {
            data: SourceData::File(path.to_path_buf()),
            format,
            compression: None,
            parse_mode: ParseMode::Auto,
            auto_buffer_bytes: None,
            max_decompressed: None,
            graph,
            base: Some(format!("file://{}", abs.display())),
            name: path.display().to_string(),
            lenient: false,
            triples_only: false,
        })
    }

    pub fn from_bytes(
        bytes: Vec<u8>,
        format: impl Into<RdfSyntax>,
        graph: Option<NamedNode>,
    ) -> Source {
        Source {
            data: SourceData::Bytes(bytes),
            format: format.into(),
            compression: None,
            parse_mode: ParseMode::Auto,
            auto_buffer_bytes: None,
            max_decompressed: None,
            graph,
            base: None,
            name: "<request body>".into(),
            lenient: false,
            triples_only: false,
        }
    }

    /// A source read once from `reader`, as [`SourceData::Reader`] describes.
    pub fn from_reader(
        reader: impl Read + Send + 'static,
        format: impl Into<RdfSyntax>,
        graph: Option<NamedNode>,
    ) -> Source {
        let mut src = Source::from_bytes(Vec::new(), format, graph);
        src.data = SourceData::reader(reader);
        src.name = "<reader>".into();
        src
    }

    /// A source read once from an already-decompressed `reader`.
    #[doc(hidden)]
    pub fn from_decoded_reader(
        reader: impl Read + Send + 'static,
        format: impl Into<RdfSyntax>,
        graph: Option<NamedNode>,
    ) -> Source {
        let mut src = Source::from_bytes(Vec::new(), format, graph);
        src.data = SourceData::Reader(ReaderSource::new_decoded(reader));
        src.name = "<reader>".into();
        src
    }

    /// The data's compression: the explicit choice (checked against the magic bytes),
    /// else the magic bytes, else the file extension. Logs a warning when the file
    /// name and the data disagree.
    pub fn codec(&self) -> Result<Codec> {
        self.as_source_ref().codec::<Error>()
    }
}

/// The compression of a stream, detected like [`Source::codec`] (magic bytes, then the
/// name `path`, which may be a URL path), and the bytes read from `r` to tell: they come
/// before the rest of `r`.
pub fn sniff_codec(r: &mut impl Read, path: Option<&Path>, name: &str) -> Result<(Codec, Vec<u8>)> {
    sniff_codec_with(r, path, name)
}

#[doc(hidden)]
pub fn sniff_codec_with<E: FromIoError>(
    r: &mut impl Read,
    path: Option<&Path>,
    name: &str,
) -> std::result::Result<(Codec, Vec<u8>), E> {
    let mut head = [0u8; Codec::MAGIC_LEN];
    let mut n = 0;
    while n < head.len() {
        match r.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(E::from_io_error(e)),
        }
    }
    let (codec, warning) = Codec::detect(None, &head[..n], path)?;
    if let Some(w) = warning {
        tracing::warn!(target: "sparkles::io", "{w}");
    }
    if !codec.supported() {
        return Err(E::from(Error::Unsupported(format!(
            "{name}: built without {}",
            codec.name()
        ))));
    }
    Ok((codec, head[..n].to_vec()))
}

/// `ser` with these prefixes (for the formats that use them), leaving out the ones
/// whose IRI does not parse. Each prefix is added in place: the serializer is not copied
/// once per prefix.
pub fn with_prefixes(
    mut ser: oxrdfio::RdfSerializer,
    prefixes: impl IntoIterator<Item = (String, String)>,
) -> oxrdfio::RdfSerializer {
    if !matches!(
        ser.format(),
        RdfFormat::Turtle | RdfFormat::TriG | RdfFormat::RdfXml
    ) {
        return ser;
    }
    for (p, ns) in prefixes {
        if oxiri::Iri::parse(ns.as_str()).is_err() {
            continue;
        }
        ser = ser.with_prefix(p, ns).expect("a checked IRI");
    }
    ser
}

/// Guess the format (and compression) from a file name like `data.ttl.gz` or
/// `data.nq.zst`.
pub fn format_for_path(path: &Path) -> Option<(RdfFormat, Option<Codec>)> {
    let codec = Codec::from_extension(path);
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let name = Codec::strip_extension(&name);
    let ext = name.rsplit('.').next()?;
    let f = crate::syntaxes::by_extension(ext).or_else(|| RdfFormat::from_extension(ext))?;
    Some((f, codec))
}

/// Parse a media type into an RDF format. JSON-LD profile parameters are retained,
/// including `http://www.w3.org/ns/json-ld#streaming`.
pub fn format_for_media_type(mt: &str) -> Option<RdfFormat> {
    let base = mt.split(';').next()?.trim().to_ascii_lowercase();
    // Jena reads N3 as Turtle (`text/rdf+n3` is its N3 media type)
    if matches!(base.as_str(), "text/rdf+n3" | "text/n3" | "application/n3") {
        return Some(RdfFormat::Turtle);
    }
    match crate::syntaxes::by_media_type(&base) {
        Some(RdfFormat::JsonLd { .. }) => {
            let mut profile = oxrdfio::JsonLdProfileSet::empty();
            for param in mt.split(';').skip(1) {
                if let Some((key, value)) = param.split_once('=')
                    && key.trim().eq_ignore_ascii_case("profile")
                {
                    for iri in value.trim().trim_matches('"').split_ascii_whitespace() {
                        if let Some(p) = oxrdfio::JsonLdProfile::from_iri(iri) {
                            profile |= p;
                        }
                    }
                }
            }
            Some(RdfFormat::JsonLd { profile })
        }
        Some(f) => Some(f),
        None => RdfFormat::from_media_type(&base),
    }
}

enum Loaded<'a> {
    Map(Mmap),
    Vec(Vec<u8>),
    Slice(&'a [u8]),
}
impl AsRef<[u8]> for Loaded<'_> {
    fn as_ref(&self) -> &[u8] {
        match self {
            Loaded::Map(m) => m,
            Loaded::Vec(v) => v,
            Loaded::Slice(s) => s,
        }
    }
}

/// `raw`, reporting its reads when the source is observed.
fn metered<'a>(src: &SourceRef<'a>, raw: impl Read + Send + 'a) -> Box<dyn Read + Send + 'a> {
    match src.on_read {
        Some(on_read) => Box::new(Metered {
            inner: raw,
            on_read,
            pending: 0,
        }),
        None => Box::new(raw),
    }
}

fn load_bytes<'a, E: FromIoError>(src: &'a SourceRef<'a>) -> std::result::Result<Loaded<'a>, E> {
    let codec = src.codec::<E>()?;
    if codec == Codec::None
        && let Some(limit) = src.max_decompressed
    {
        let requested = match src.data {
            SourceData::Bytes(b) => b.len() as u64,
            SourceData::File(p) => std::fs::metadata(p).map_err(Error::from)?.len(),
            // the codec's reader holds a stream of unknown length to the limit
            SourceData::Reader(_) => 0,
        };
        if requested > limit {
            return Err(E::from(Error::DecompressedBytesExceeded {
                limit,
                requested,
            }));
        }
    }
    let inflate = |r: &mut dyn Read| -> std::result::Result<Loaded<'a>, E> {
        let mut out = Vec::new();
        codec
            .reader(r, src.max_decompressed)?
            .read_to_end(&mut out)
            .map_err(E::from_io_error)?;
        Ok(Loaded::Vec(out))
    };
    match src.data {
        SourceData::Bytes(b) if codec == Codec::None => Ok(Loaded::Slice(b)),
        SourceData::Bytes(b) => inflate(&mut metered(src, &b[..])),
        SourceData::Reader(r) => {
            let raw = metered(src, r.take()?);
            buffer_stream(src, codec.reader(raw, src.max_decompressed)?)
        }
        SourceData::File(p) => {
            let mut f = File::open(p).map_err(Error::from)?;
            if codec != Codec::None {
                inflate(&mut metered(src, &mut f))
            } else if f.metadata().map_err(Error::from)?.len() == 0 {
                Ok(Loaded::Vec(Vec::new()))
            } else {
                // SAFETY: the parse only reads this input file, and the mapping goes away
                // when it ends. Assumes that nothing in this or another process modifies
                // or truncates the user's file until then.
                Ok(Loaded::Map(unsafe {
                    map_published(&f).map_err(Error::from)?
                }))
            }
        }
    }
}

/// The decoded bytes of a stream for the whole-document parser: in memory up to the
/// source's buffering allowance, and in an unnamed temporary file that is mapped beyond
/// it, so that a large stream does not have to fit in memory. The file is in the system's
/// temporary directory and is removed when the parse ends, or by the system if the
/// process dies.
fn buffer_stream<'a, E: FromIoError>(
    src: &SourceRef<'_>,
    mut decoded: impl Read,
) -> std::result::Result<Loaded<'a>, E> {
    use std::io::Write;
    let limit = src.buffer_limit();
    let mut head = Vec::new();
    (&mut decoded)
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut head)
        .map_err(E::from_io_error)?;
    if head.len() <= limit {
        return Ok(Loaded::Vec(head));
    }
    let mut spill = tempfile::tempfile().map_err(Error::from)?;
    spill.write_all(&head).map_err(Error::from)?;
    drop(head);
    std::io::copy(&mut decoded, &mut spill).map_err(E::from_io_error)?;
    spill.flush().map_err(Error::from)?;
    // SAFETY: `spill` is a private temporary file, unlinked on Unix when supported and
    // exclusive with delete-on-close on Windows. It is flushed here, never written again
    // and closed when this function returns.
    Ok(Loaded::Map(unsafe {
        map_published(&spill).map_err(Error::from)?
    }))
}

/// Receives parsed quads; one sink per parallel chunk.
pub trait QuadSink<E = Error>: Send {
    fn quad(&mut self, q: Quad) -> std::result::Result<(), E>;
    fn finish(self) -> std::result::Result<(), E>;

    /// Called now and then while the parser works without handing on quads. An error stops
    /// it, as one from [`quad`](Self::quad) does.
    fn poll(&mut self) -> std::result::Result<(), E> {
        Ok(())
    }
}

/// Parse a source, splitting line-based and Turtle documents into chunks parsed in
/// parallel (QLever-style parallel parsing). `make_sink` is called once per chunk.
/// Returns the prefixes declared in the document.
///
/// Every syntax supports reader parsing. Automatic selection keeps the parallel
/// mapped-file path for uncompressed line formats and Turtle, and bounded blocks
/// for compressed line formats. Other compressed documents are buffered only up to
/// the source's buffering allowance, then parsed incrementally. Ordinary JSON-LD may retain an
/// object to resolve late contexts; its streaming profile avoids that reordering.
pub fn parse_source<S: QuadSink, F: Fn() -> S + Sync>(
    src: &Source,
    parallelism: usize,
    make_sink: F,
) -> Result<BTreeMap<String, String>> {
    parse_source_ref(&src.as_source_ref(), parallelism, make_sink)
}

#[doc(hidden)]
pub fn parse_source_ref<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    parallelism: usize,
    make_sink: F,
) -> std::result::Result<BTreeMap<String, String>, E> {
    let rung = Rung::of(src);
    match rung {
        Rung::Jena(j) => {
            // Thrift and Protobuf streams have no record boundaries to split at, and
            // TriX and RDF/JSON are documents: one decoder feeds the loader's sinks.
            parse_jena_bulk(src, j, parallelism, make_sink)?;
            return Ok(BTreeMap::new());
        }
        Rung::Ofn => {
            let mut prefixes = BTreeMap::new();
            pipe_quads(parallelism, make_sink, |emit| {
                prefixes = parse_ofn(src, Default::default(), emit)?;
                Ok(())
            })?;
            return Ok(prefixes);
        }
        Rung::Buffered | Rung::Rdf => {}
    }
    let format = src.rdf_format()?;
    let parser = source_parser(src)?;
    let codec = src.codec::<E>()?;
    let buffer_limit = src.buffer_limit();
    let line_based = matches!(format, RdfFormat::NTriples | RdfFormat::NQuads);
    if src.parse_mode == ParseMode::Streaming {
        let mut sink = make_sink();
        let prefixes = parse_reader(src, parser, source_reader(src, codec)?, |q| sink.quad(q))?;
        sink.finish()?;
        return Ok(prefixes);
    }
    let reader = matches!(src.data, SourceData::Reader(_));
    // a stream of line-based syntax is cut into bounded newline-delimited chunks as it
    // arrives and parsed in parallel under a shared in-flight byte cap, whatever its codec.
    // Lenient mode tracks literal and IRI boundaries across reads.
    if src.parse_mode == ParseMode::Auto
        && line_based
        && (codec != Codec::None || reader || src.lenient)
    {
        let workers = parallelism.max(1);
        let max_in_flight = stream_in_flight_limit(workers, STREAM_CHUNK_BYTES);
        parse_stream(
            src,
            parser,
            workers,
            STREAM_CHUNK_BYTES,
            max_in_flight,
            make_sink,
        )?;
        return Ok(BTreeMap::new());
    }
    let splittable = !src.lenient
        && matches!(
            format,
            RdfFormat::NTriples | RdfFormat::NQuads | RdfFormat::Turtle | RdfFormat::TriG
        );
    let mapped_size = match src.data {
        SourceData::File(p) if codec == Codec::None => {
            Some(std::fs::metadata(p).map_err(Error::from)?.len())
        }
        _ => None,
    };
    // a plain RDF/XML file past the buffering cutoff is cut from its mapping, and one that
    // cannot be cut is streamed below
    if format == RdfFormat::RdfXml
        && rung == Rung::Rdf
        && let Some(size) = mapped_size.filter(|n| *n >= buffer_limit as u64)
    {
        let n = xml_pieces(src, usize::try_from(size).unwrap_or(0), parallelism);
        if n > 1 {
            let bytes = load_bytes::<E>(src)?;
            if let Some(pieces) = cut_rdfxml(src, bytes.as_ref(), n) {
                // the mapping has no reader that reports its bytes
                return parse_rdfxml_pieces(src, &pieces, src.on_read, make_sink);
            }
        }
    }
    // a buffered source is parsed from the whole document, after the checks above
    if rung == Rung::Buffered {
        return parse_slice(
            src,
            parser,
            load_bytes::<E>(src)?.as_ref(),
            codec == Codec::None && !reader,
            parallelism,
            PARALLEL_MIN_CHUNK,
            make_sink,
        );
    }
    // a compressed or streamed RDF/XML document past the cutoff is cut as it is read. The
    // thread that reads it waits for the pool, so a worker of the pool does not do that.
    let stream_rdfxml = format == RdfFormat::RdfXml
        && !src.lenient
        && parallelism > 1
        && rayon::current_thread_index().is_none()
        && rayon::current_num_threads() > 1;
    let mut from_reader = false;
    let bytes = if (codec == Codec::None
        && !reader
        && (splittable || matches!(src.data, SourceData::Bytes(_))))
        || mapped_size.is_some_and(|n| n < buffer_limit as u64)
    {
        load_bytes::<E>(src)?
    } else if stream_rdfxml && buffer_limit == 0 && (codec != Codec::None || reader) {
        let limits = rdfxml_stream::Limits::new(parallelism);
        return rdfxml_stream::parse(src, source_reader(src, codec)?, limits, make_sink);
    } else if (codec == Codec::None && !reader) || buffer_limit == 0 {
        let mut sink = make_sink();
        let prefixes = parse_reader(src, parser, source_reader(src, codec)?, |q| sink.quad(q))?;
        sink.finish()?;
        return Ok(prefixes);
    } else {
        // Probe the *decompressed* size, never an estimated compression ratio.
        // Replay the prefix into the same decoder when the input is large.
        let mut reader = source_reader(src, codec)?;
        let mut head = Vec::with_capacity(INPUT_BUFFER_BYTES.min(buffer_limit));
        let mut block = vec![0u8; INPUT_BUFFER_BYTES];
        while head.len() < buffer_limit {
            let remaining = (buffer_limit - head.len()).min(block.len());
            match reader.read(&mut block[..remaining]) {
                Ok(0) => break,
                Ok(n) => {
                    if head.len() + n > head.capacity() {
                        let capacity = head
                            .capacity()
                            .saturating_mul(2)
                            .max(head.len() + n)
                            .min(buffer_limit);
                        head.reserve_exact(capacity - head.len());
                    }
                    head.extend_from_slice(&block[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(E::from_io_error(e)),
            }
        }
        if head.len() == buffer_limit {
            let reader = PrefixReader {
                prefix: Some(Cursor::new(head)),
                reader,
            };
            if stream_rdfxml {
                let limits = rdfxml_stream::Limits::new(parallelism);
                return rdfxml_stream::parse(src, reader, limits, make_sink);
            }
            let mut sink = make_sink();
            let prefixes = parse_reader(src, parser, reader, |q| sink.quad(q))?;
            sink.finish()?;
            return Ok(prefixes);
        }
        from_reader = true;
        Loaded::Vec(head)
    };
    parse_slice(
        src,
        parser,
        bytes.as_ref(),
        !from_reader,
        parallelism,
        PARALLEL_MIN_CHUNK,
        make_sink,
    )
}

fn source_parser(src: &SourceRef<'_>) -> Result<RdfParser> {
    let mut parser = rdf_parser(src.rdf_format()?, src.base)?;
    if let Some(g) = src.graph {
        parser = parser.with_default_graph(GraphName::NamedNode(g.clone()));
    }
    if src.lenient {
        parser = parser.lenient();
    }
    Ok(parser)
}

fn rdf_parser(format: RdfFormat, base: Option<&str>) -> Result<RdfParser> {
    let mut parser = RdfParser::from_format(format);
    if let Some(base) = base {
        parser = parser
            .with_base_iri(base)
            .map_err(|e| Error::invalid(e.to_string()))?;
    }
    Ok(parser)
}

fn source_reader<'a>(src: &'a SourceRef<'a>, codec: Codec) -> Result<Box<dyn Read + 'a>> {
    let raw: Box<dyn Read + 'a> = match src.data {
        SourceData::File(p) => metered(src, File::open(p)?),
        SourceData::Bytes(b) => metered(src, b.as_slice()),
        SourceData::Reader(r) => metered(src, r.take()?),
    };
    // A smaller byte budget must still allow early quads to reach the sink.
    let capacity = src.max_decompressed.map_or(INPUT_BUFFER_BYTES, |limit| {
        limit.min(INPUT_BUFFER_BYTES as u64).max(1) as usize
    });
    Ok(Box::new(BufReader::with_capacity(
        capacity,
        codec.reader(raw, src.max_decompressed)?,
    )))
}

/// Release the decoded probe as soon as replay is complete, instead of retaining
/// a potentially 128 MiB prefix throughout the remaining parse.
struct PrefixReader<R> {
    prefix: Option<Cursor<Vec<u8>>>,
    reader: R,
}

impl<R: Read> Read for PrefixReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if let Some(prefix) = &mut self.prefix {
            let n = prefix.read(buf)?;
            if prefix.position() == prefix.get_ref().len() as u64 {
                self.prefix = None;
            }
            if n > 0 {
                return Ok(n);
            }
        }
        self.reader.read(buf)
    }
}

/// The triples of a source in a W3C syntax of one graph (Turtle, N-Triples, RDF/XML or
/// N3), in document order, and the prefixes it declares, for a reader that keeps the
/// triples in memory instead of loading them. A source in another syntax is refused.
///
/// The document is held in memory, mapped for a plain file. Turtle and N-Triples are cut
/// into chunks as the loader cuts them. An RDF/XML document whose root is `rdf:RDF` is cut
/// between its top-level elements (see `rdfxml_split`), and when a piece fails to parse
/// the whole document is parsed as one, whose triples or error are the answer. The
/// chunks are parsed on up to `parallelism` threads and joined in order. An error names
/// the source as the loader's do, but its text can differ from the loader's for the same
/// input, and so a caller that must report the loader's error asks the loader for it.
pub fn parse_triples(
    src: &Source,
    parallelism: usize,
) -> Result<(Vec<oxrdf::Triple>, BTreeMap<String, String>)> {
    parse_triples_ref(&src.as_source_ref(), parallelism)
}

#[doc(hidden)]
pub fn parse_triples_ref<E: FromIoError>(
    src: &SourceRef<'_>,
    parallelism: usize,
) -> std::result::Result<(Vec<oxrdf::Triple>, BTreeMap<String, String>), E> {
    let format = src.format.rdf().filter(|f| !f.supports_datasets());
    let Some(format) = format else {
        return Err(E::from(Error::Unsupported(format!(
            "{}: {} is not a syntax of one graph",
            src.name,
            src.format.name()
        ))));
    };
    let bytes = load_bytes::<E>(src)?;
    let slice = bytes.as_ref();
    crate::nesting::check(format, slice, src.name)?;
    let parser = source_parser(src)?;
    let err = |e: &dyn std::fmt::Display| E::from(Error::RdfParse(format!("{}: {e}", src.name)));
    let triple = |q: Quad| oxrdf::Triple::new(q.subject, q.predicate, q.object);
    let whole = |parser: RdfParser| -> std::result::Result<(Vec<oxrdf::Triple>, BTreeMap<String, String>), E> {
        if format == RdfFormat::NTriples {
            let mut out = Vec::new();
            crate::fast_nt::parse_lines_owned(
                slice,
                &[],
                format,
                &parser,
                src.graph,
                src.lenient,
                true,
                None,
                err,
                |q| {
                    out.push(triple(q));
                    Ok(())
                },
            )?;
            return Ok((out, BTreeMap::new()));
        }
        if format == RdfFormat::Turtle {
            let mut out = Vec::new();
            let prefixes = crate::fast_ttl::parse_ttl_slice_owned(
                slice,
                format,
                &parser,
                src.graph,
                src.base,
                src.lenient,
                src.name,
                |q| {
                    out.push(triple(q));
                    Ok(())
                },
            )?;
            return Ok((out, prefixes));
        }
        let mut p = parser.for_slice(slice);
        let mut out = Vec::new();
        for q in p.by_ref() {
            out.push(triple(q.map_err(|e| err(&e))?));
        }
        let prefixes = p
            .prefixes()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Ok((out, prefixes))
    };
    let n = (slice.len() / TRIPLES_MIN_CHUNK).clamp(1, parallelism.max(1));
    if n == 1 {
        return whole(parser);
    }
    // the triples of a chunk and the prefixes it ends with
    type Part = (Vec<oxrdf::Triple>, Vec<(String, String)>);
    match format {
        RdfFormat::NTriples if !src.lenient => {
            let parts: Vec<Vec<oxrdf::Triple>> = crate::fast_nt::split_line_chunks(slice, n)
                .into_par_iter()
                .map(|(chunk_start, chunk)| -> std::result::Result<_, E> {
                    let mut out = Vec::new();
                    crate::fast_nt::parse_lines_owned(
                        chunk,
                        &slice[..chunk_start],
                        format,
                        &parser,
                        src.graph,
                        false,
                        chunk_start == 0,
                        None,
                        err,
                        |q| {
                            out.push(triple(q));
                            Ok(())
                        },
                    )?;
                    Ok(out)
                })
                .collect::<std::result::Result<_, E>>()?;
            let mut triples = Vec::with_capacity(parts.iter().map(Vec::len).sum());
            for t in parts {
                triples.extend(t);
            }
            Ok((triples, BTreeMap::new()))
        }
        RdfFormat::Turtle if !src.lenient => {
            if let Some(split) = crate::fast_ttl::split_ttl_trig(slice, false, false, src.base, n) {
                let prefixes_ref = &split.prefixes;
                let base_ref = &split.base;
                let parts: Vec<Vec<oxrdf::Triple>> = split
                    .chunks
                    .into_par_iter()
                    .map(|chunk| -> std::result::Result<_, E> {
                        let mut out = Vec::new();
                        crate::fast_ttl::parse_ttl_chunk_owned(
                            chunk,
                            false,
                            src.graph,
                            src.name,
                            prefixes_ref.clone(),
                            base_ref.clone(),
                            |q| {
                                out.push(triple(q));
                                Ok(())
                            },
                        )?;
                        Ok(out)
                    })
                    .collect::<std::result::Result<_, E>>()?;
                let mut triples = Vec::with_capacity(parts.iter().map(Vec::len).sum());
                for t in parts {
                    triples.extend(t);
                }
                return Ok((triples, split.prefixes.to_btree_map()));
            }
            whole(parser)
        }
        RdfFormat::NTriples | RdfFormat::Turtle => {
            let parts: Vec<Part> = parser
                .split_slice_for_parallel_parsing(slice, n)
                .into_par_iter()
                .map(|mut p| -> std::result::Result<_, E> {
                    let mut out = Vec::new();
                    for q in p.by_ref() {
                        out.push(triple(q.map_err(|e| err(&e))?));
                    }
                    let prefixes = p
                        .prefixes()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect();
                    Ok((out, prefixes))
                })
                .collect::<std::result::Result<_, E>>()?;
            let mut prefixes = BTreeMap::new();
            let mut triples = Vec::with_capacity(parts.iter().map(|p| p.0.len()).sum());
            for (t, p) in parts {
                triples.extend(t);
                prefixes.extend(p);
            }
            Ok((triples, prefixes))
        }
        RdfFormat::RdfXml => {
            let Some(pieces) = cut_rdfxml(src, slice, n) else {
                return whole(parser);
            };
            let last = pieces.len() - 1;
            let parts: Vec<Option<Part>> = (0..pieces.len())
                .into_par_iter()
                .map(|i| {
                    let mut p = pieces.fragments().for_reader(i, pieces.reader(i));
                    let mut out = Vec::new();
                    for t in p.by_ref() {
                        if pieces.fragments().is_over_budget() {
                            return None;
                        }
                        out.push(t.ok()?);
                    }
                    // the last piece ends as the document does, so its prefixes are the
                    // ones a parse of the whole document ends with
                    let prefixes = if i == last {
                        p.prefixes()
                            .map(|(k, v)| (k.to_string(), v.to_string()))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    Some((out, prefixes))
                })
                .collect();
            // the parse of the whole document finds its first error, with nothing kept of
            // what the pieces expanded
            if parts.iter().any(Option::is_none) || pieces.fragments().repeats_id_in().is_some() {
                drop(parts);
                return whole(parser);
            }
            let mut prefixes = BTreeMap::new();
            let mut triples = Vec::new();
            for (t, p) in parts.into_iter().flatten() {
                triples.extend(t);
                prefixes.extend(p);
            }
            Ok((triples, prefixes))
        }
        _ => whole(parser),
    }
}

/// The fewest bytes of a chunk of [`parse_triples`]: the loader's, and fewer in tests so
/// that small documents are cut.
const TRIPLES_MIN_CHUNK: usize = if cfg!(test) { 512 } else { PARALLEL_MIN_CHUNK };

/// The functional-style document of a source, read on up to `threads` threads, with the
/// errors the loader reports for it, and whether its text has `_:`, which every anonymous
/// individual is written with.
pub fn read_ofn(
    src: &Source,
    threads: usize,
) -> Result<(sparkles_ontology::ofn_read::Document, bool)> {
    read_ofn_ref(&src.as_source_ref(), threads)
}

#[doc(hidden)]
pub fn read_ofn_ref<E: FromIoError>(
    src: &SourceRef<'_>,
    threads: usize,
) -> std::result::Result<(sparkles_ontology::ofn_read::Document, bool), E> {
    read_ofn_ref_with_options(src, threads, Default::default())
}

#[doc(hidden)]
pub fn read_ofn_ref_with_options<E: FromIoError>(
    src: &SourceRef<'_>,
    threads: usize,
    options: sparkles_ontology::ofn_read::ParseOptions,
) -> std::result::Result<(sparkles_ontology::ofn_read::Document, bool), E> {
    let bytes = load_bytes::<E>(src)?;
    let text = std::str::from_utf8(bytes.as_ref()).map_err(|e| {
        E::from(Error::RdfParse(format!(
            "{}: the functional-style document is not UTF-8: {e}",
            src.name
        )))
    })?;
    let blank = memchr::memmem::find(text.as_bytes(), b"_:").is_some();
    let doc = sparkles_ontology::ofn_read::parse_parallel_with_options(text, threads, options)
        .map_err(|e| {
            E::from(Error::RdfParse(format!(
                "{}: OWL functional-style syntax, {e}",
                src.name
            )))
        })?;
    Ok((doc, blank))
}

/// Parse one source into a synchronous callback, without collecting its quads.
/// Useful for transactions whose mutable writer cannot be sent to parser workers.
/// Automatic mode uses the reader path here; explicit buffered mode is respected.
pub fn parse_source_into(
    src: &Source,
    sink: impl FnMut(Quad) -> Result<()>,
) -> Result<BTreeMap<String, String>> {
    parse_source_into_ref(&src.as_source_ref(), sink)
}

#[doc(hidden)]
pub fn parse_source_into_ref<E: FromIoError>(
    src: &SourceRef<'_>,
    mut sink: impl FnMut(Quad) -> std::result::Result<(), E>,
) -> std::result::Result<BTreeMap<String, String>, E> {
    match Rung::of(src) {
        Rung::Jena(j) => {
            parse_jena(src, j, false, |q, _| sink(q))?;
            Ok(BTreeMap::new())
        }
        Rung::Ofn => parse_ofn(src, Default::default(), &mut |q, _| sink(q)),
        Rung::Buffered => {
            let bytes = load_bytes::<E>(src)?;
            crate::nesting::check(src.rdf_format()?, bytes.as_ref(), src.name)?;
            parse_whole_slice(src, source_parser(src)?, bytes.as_ref(), sink)
        }
        Rung::Rdf => parse_reader(
            src,
            source_parser(src)?,
            source_reader(src, src.codec::<E>()?)?,
            sink,
        ),
    }
}

/// The first rungs of the ladders of [`parse_source`] and [`parse_source_into`], which
/// the second takes alone. Jena's syntaxes and the OWL functional-style syntax have
/// readers of their own, and a buffered source is parsed from the whole document in
/// memory. [`parse_source`] chooses among more paths for the other sources of a W3C
/// syntax, and [`parse_source_into`] reads them with the reader parser.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rung {
    Jena(JenaFormat),
    Ofn,
    Buffered,
    Rdf,
}

impl Rung {
    fn of(src: &SourceRef<'_>) -> Rung {
        if let Some(j) = src.format.jena() {
            Rung::Jena(j)
        } else if src.format == RdfSyntax::OwlFunctional {
            Rung::Ofn
        } else if src.parse_mode == ParseMode::Buffered {
            Rung::Buffered
        } else {
            Rung::Rdf
        }
    }
}

/// Read a source in one of Jena's syntaxes into a callback, straight from the
/// decompressing reader. A TriX document resolves relative IRIs against the source's
/// base, and triples in the default graph go to the source's graph, as the W3C syntaxes
/// do. Byte budgets and codec failures keep their own errors.
///
/// The callback also gets the quad's size as an N-Quads line, the measure of the
/// source's expansion. The input-byte cap of [`Source::max_decompressed`] does not bound a
/// Protobuf or Thrift body whose prefixes or repeated terms expand into much larger
/// quads, so the sum of those sizes is held to the same cap and fails with the same
/// error. The size is computed only when the cap or the caller needs it.
fn parse_jena<E: FromIoError>(
    src: &SourceRef<'_>,
    format: JenaFormat,
    sized: bool,
    mut sink: impl FnMut(Quad, u64) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    let mut expansion = crate::jena_formats::Expansion::new(src.max_decompressed);
    let measure = sized || expansion.is_limited();
    crate::jena_formats::read_into_with(
        format,
        source_reader(src, src.codec::<E>()?)?,
        src.base,
        src.name,
        |mut q| {
            if src.triples_only && q.graph_name != GraphName::DefaultGraph {
                return Err(E::from(Error::RdfParse(format!(
                    "{}: {} body for a graph holds a quad in graph {}",
                    src.name,
                    format.name(),
                    q.graph_name
                ))));
            }
            if let (GraphName::DefaultGraph, Some(g)) = (&q.graph_name, src.graph) {
                q.graph_name = GraphName::NamedNode(g.clone());
            }
            let bytes = if measure {
                crate::jena_formats::nquads_len(&q)
            } else {
                0
            };
            expansion.add(bytes)?;
            sink(q, bytes)
        },
    )
}

/// Read a source in the OWL 2 functional-style syntax: decode the document, read its
/// axioms one at a time and hand on the triples each maps to (OWL 2 Mapping to RDF
/// Graphs §2), in the source's graph. The document's bytes are held while it is read,
/// as for the other whole-document syntaxes, and one axiom's triples at a time. A blank
/// node the mapping generates and an anonymous individual are each one blank node for
/// the whole document. The triples count against [`Source::max_decompressed`] as
/// N-Quads lines, as a Jena body's quads do, since a short axiom can map to many
/// triples. Returns the document's prefix declarations.
#[doc(hidden)]
pub fn parse_ofn<E: FromIoError>(
    src: &SourceRef<'_>,
    options: sparkles_ontology::ofn_read::ParseOptions,
    sink: &mut dyn FnMut(Quad, u64) -> std::result::Result<(), E>,
) -> std::result::Result<BTreeMap<String, String>, E> {
    let bytes = load_bytes::<E>(src)?;
    let text = std::str::from_utf8(bytes.as_ref()).map_err(|e| {
        E::from(Error::RdfParse(format!(
            "{}: the functional-style document is not UTF-8: {e}",
            src.name
        )))
    })?;
    let failed = |e: sparkles_ontology::ofn_read::ParseError| {
        E::from(Error::RdfParse(format!(
            "{}: OWL functional-style syntax, {e}",
            src.name
        )))
    };
    let mut reader =
        sparkles_ontology::ofn_read::Reader::new_with_options(text, options).map_err(failed)?;
    let header = reader.header().clone();
    map_ontology(
        &header,
        reader.by_ref().map(|ax| ax.map_err(failed)),
        src.graph,
        src.max_decompressed,
        sink,
    )?;
    Ok(reader.prefixes().iter().cloned().collect())
}

/// Map the header and each axiom of an OWL document to quads, keeping blank
/// node identities consistent throughout the document.
pub fn map_ontology<E: FromIoError>(
    header: &sparkles_ontology::Header,
    axioms: impl Iterator<Item = std::result::Result<sparkles_ontology::Axiom, E>>,
    graph: Option<&NamedNode>,
    max_decompressed: Option<u64>,
    sink: &mut dyn FnMut(Quad, u64) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    use oxrdf::{BlankNode, NamedOrBlankNode, Term};
    use rustc_hash::FxHashMap;
    let graph = match graph {
        Some(g) => GraphName::NamedNode(g.clone()),
        None => GraphName::DefaultGraph,
    };
    let mut expansion = crate::jena_formats::Expansion::new(max_decompressed);
    // The writer labels the nodes it generates `g(<n>`, which no label of the document
    // can be, since `(` ends one. The output labels generated nodes `o<n>` and
    // anonymous individuals `a<n>`, so the two never meet.
    let mut generated = 0u64;
    let mut fresh = move || {
        generated += 1;
        BlankNode::new_unchecked(format!("g({generated}"))
    };
    let mut anonymous: FxHashMap<String, BlankNode> = FxHashMap::default();
    let mut rename = |b: BlankNode| -> BlankNode {
        if let Some(n) = b.as_str().strip_prefix("g(") {
            return BlankNode::new_unchecked(format!("o{n}"));
        }
        let n = anonymous.len();
        anonymous
            .entry(b.into_string())
            .or_insert_with(|| BlankNode::new_unchecked(format!("a{n}")))
            .clone()
    };
    let mut emit = |t: oxrdf::Triple, rename: &mut dyn FnMut(BlankNode) -> BlankNode| {
        let subject = match t.subject {
            NamedOrBlankNode::BlankNode(b) => NamedOrBlankNode::BlankNode(rename(b)),
            s => s,
        };
        let object = match t.object {
            Term::BlankNode(b) => Term::BlankNode(rename(b)),
            o => o,
        };
        let q = Quad::new(subject, t.predicate, object, graph.clone());
        let size = crate::jena_formats::nquads_len(&q);
        expansion.add(size)?;
        sink(q, size)
    };
    let mut w = sparkles_ontology::write::Writer::new(&mut fresh);
    let node: NamedOrBlankNode = match &header.iri {
        Some(i) => i.clone().into(),
        None => BlankNode::new_unchecked("g(0").into(),
    };
    w.header(header, &node);
    for t in std::mem::take(&mut w.triples) {
        emit(t, &mut rename)?;
    }
    for ax in axioms {
        w.axiom(&ax?);
        for t in std::mem::take(&mut w.triples) {
            emit(t, &mut rename)?;
        }
    }
    Ok(())
}

/// Quads a decoder hands to the sinks at once.
const JENA_BATCH: usize = 4096;

/// Decoded bytes, as N-Quads lines, at which a batch goes to the sinks before it holds
/// [`JENA_BATCH`] quads. A quad that is larger alone goes in a batch of its own. The
/// quads in flight are then at most `3 * workers + 1` batches of this size and one quad
/// each, however large the literals are.
const JENA_BATCH_BYTES: u64 = 1 << 20;

/// Read a source in one of Jena's syntaxes with one decoder, and encode its quads on
/// `parallelism` sinks. A Thrift or Protobuf stream has no record boundaries to split
/// at, so the decoder runs alone on the calling thread and passes batches of quads through
/// a bounded channel to sinks that each run on a thread of their own. The loader's
/// encoding and sorting are most of the work, so they stay parallel.
fn parse_jena_bulk<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    format: JenaFormat,
    parallelism: usize,
    make_sink: F,
) -> std::result::Result<(), E> {
    pipe_quads(parallelism, make_sink, |emit| {
        parse_jena(src, format, true, emit)
    })
}

/// Run `decode` on the calling thread and hand the quads it emits, with their sizes in
/// bytes, to `parallelism` sinks in batches that hold at most [`JENA_BATCH`] quads or
/// [`JENA_BATCH_BYTES`] bytes. A sink that fails stops the decoder at its next quad, and
/// the first failure is the error returned.
#[doc(hidden)]
pub fn pipe_quads<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    parallelism: usize,
    make_sink: F,
    decode: impl FnOnce(
        &mut dyn FnMut(Quad, u64) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    let workers = parallelism.max(1);
    if workers == 1 {
        let mut sink = make_sink();
        decode(&mut |q, _| sink.quad(q))?;
        return sink.finish();
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<Quad>>(workers * 2);
    let rx = Mutex::new(rx);
    let failed = AtomicBool::new(false);
    let failure: Mutex<Option<E>> = Mutex::new(None);
    let fail = |e: E| {
        failure.lock().get_or_insert(e);
        // the decoder looks at this before every quad
        failed.store(true, Ordering::Release);
    };
    let mut decoded = Ok(());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut sink = make_sink();
                let mut broken = false;
                loop {
                    // one sink waits for the next batch while the others encode
                    let Ok(batch) = rx.lock().recv() else { break };
                    if broken {
                        // keep draining, so that the decoder never blocks on a full channel
                        continue;
                    }
                    for q in batch {
                        if let Err(e) = sink.quad(q) {
                            fail(e);
                            broken = true;
                            break;
                        }
                    }
                }
                if !broken && let Err(e) = sink.finish() {
                    fail(e);
                }
            });
        }
        let mut batch = Vec::with_capacity(JENA_BATCH);
        let mut batch_bytes = 0u64;
        decoded = decode(&mut |q, bytes| {
            if failed.load(Ordering::Acquire) {
                // a sink failed: stop decoding, its error is the one to report
                return Err(E::from(Error::Cancelled));
            }
            batch.push(q);
            batch_bytes += bytes;
            if batch.len() == JENA_BATCH || batch_bytes >= JENA_BATCH_BYTES {
                let full = std::mem::replace(&mut batch, Vec::with_capacity(JENA_BATCH));
                batch_bytes = 0;
                tx.send(full).map_err(|_| E::from(Error::Cancelled))?;
            }
            Ok(())
        });
        if decoded.is_ok() && !batch.is_empty() {
            let _ = tx.send(batch);
        }
        drop(tx);
    });
    match (failure.into_inner(), decoded) {
        (Some(e), _) => Err(e),
        (None, decoded) => decoded,
    }
}

/// Parse a borrowed, already-decoded RDF stream with the strict reader and nesting
/// guard used by the loader. Reader and sink errors keep their original types.
pub fn parse_rdf_reader(
    reader: impl Read,
    format: RdfFormat,
    base: Option<&str>,
    name: &str,
    sink: impl FnMut(Quad) -> Result<()>,
) -> Result<BTreeMap<String, String>> {
    parse_rdf_reader_err(reader, format, base, name, sink)
}

#[doc(hidden)]
pub fn parse_rdf_reader_err<E: FromIoError>(
    reader: impl Read,
    format: RdfFormat,
    base: Option<&str>,
    name: &str,
    sink: impl FnMut(Quad) -> std::result::Result<(), E>,
) -> std::result::Result<BTreeMap<String, String>, E> {
    parse_rdf_reader_with(reader, format, name, rdf_parser(format, base)?, sink)
}

fn parse_reader<E: FromIoError>(
    src: &SourceRef<'_>,
    parser: RdfParser,
    reader: impl Read,
    sink: impl FnMut(Quad) -> std::result::Result<(), E>,
) -> std::result::Result<BTreeMap<String, String>, E> {
    parse_rdf_reader_with(reader, src.rdf_format()?, src.name, parser, sink)
}

fn parse_rdf_reader_with<E: FromIoError>(
    reader: impl Read,
    format: RdfFormat,
    name: &str,
    parser: RdfParser,
    mut sink: impl FnMut(Quad) -> std::result::Result<(), E>,
) -> std::result::Result<BTreeMap<String, String>, E> {
    let mut parsed = parser.for_reader(crate::nesting::Guarded::<_, Error>::rdf(
        reader, format, name,
    ));
    for q in parsed.by_ref() {
        let q = q.map_err(|e| match e {
            oxrdfio::RdfParseError::Io(e) => E::from_io_error(e),
            e => E::from(Error::RdfParse(format!("{name}: {e}"))),
        })?;
        sink(q)?;
    }
    Ok(parsed
        .prefixes()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect())
}

/// Parse a whole document in memory. `meter` says that no reader reported the document's
/// bytes, so its position is estimated from the quads parsed. A document that is cut for
/// parallel parsing gets pieces of at least `min_chunk` bytes.
#[allow(clippy::too_many_arguments)]
fn parse_slice<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    parser: RdfParser,
    slice: &[u8],
    meter: bool,
    parallelism: usize,
    min_chunk: usize,
    make_sink: F,
) -> std::result::Result<BTreeMap<String, String>, E> {
    let format = src.rdf_format()?;
    let on_read = src.on_read.filter(|_| meter);
    if format == RdfFormat::RdfXml
        && let Some(pieces) = cut_rdfxml(src, slice, xml_pieces(src, slice.len(), parallelism))
    {
        return parse_rdfxml_pieces(src, &pieces, on_read, make_sink);
    }
    crate::nesting::check(format, slice, src.name)?;
    let prefixes = Mutex::new(BTreeMap::new());
    let splittable = !src.lenient
        && matches!(
            format,
            RdfFormat::NTriples | RdfFormat::NQuads | RdfFormat::Turtle | RdfFormat::TriG
        );
    let n = if splittable {
        (slice.len() / min_chunk.max(1)).clamp(1, parallelism.max(1))
    } else {
        1
    };
    let err = |e: &dyn std::fmt::Display| E::from(Error::RdfParse(format!("{}: {e}", src.name)));
    if n > 1 {
        if matches!(format, RdfFormat::NTriples | RdfFormat::NQuads) {
            let chunks = crate::fast_nt::split_line_chunks(slice, n);
            chunks.into_par_iter().try_for_each(
                |(chunk_start, chunk)| -> std::result::Result<(), E> {
                    let mut sink = make_sink();
                    let mut meter = SliceMeter::new(on_read, chunk, chunk.len());
                    crate::fast_nt::parse_lines_owned(
                        chunk,
                        &slice[..chunk_start],
                        format,
                        &parser,
                        src.graph,
                        false,
                        chunk_start == 0,
                        None,
                        err,
                        |q| {
                            meter.quad();
                            sink.quad(q)
                        },
                    )?;
                    meter.finish();
                    sink.finish()
                },
            )?;
            return Ok(BTreeMap::new());
        }
        if matches!(format, RdfFormat::Turtle | RdfFormat::TriG)
            && let Some(split) = crate::fast_ttl::split_ttl_trig(
                slice,
                format == RdfFormat::TriG,
                false,
                src.base,
                n,
            )
        {
            let trig = format == RdfFormat::TriG;
            let prefixes_ref = &split.prefixes;
            let base_ref = &split.base;
            let preamble_len = split.preamble_len;
            split.chunks.into_par_iter().enumerate().try_for_each(
                |(i, chunk)| -> std::result::Result<(), E> {
                    let mut sink = make_sink();
                    let share = chunk.len() + if i == 0 { preamble_len } else { 0 };
                    let mut meter = SliceMeter::new(on_read, chunk.as_bytes(), share);
                    crate::fast_ttl::parse_ttl_chunk_owned(
                        chunk,
                        trig,
                        src.graph,
                        src.name,
                        prefixes_ref.clone(),
                        base_ref.clone(),
                        |q| {
                            meter.quad();
                            sink.quad(q)
                        },
                    )?;
                    meter.finish();
                    sink.finish()
                },
            )?;
            return Ok(split.prefixes.to_btree_map());
        }
        let parsers = parser.split_slice_for_parallel_parsing(slice, n);
        let share = slice.len() / parsers.len().max(1);
        parsers
            .into_par_iter()
            .try_for_each(|mut p| -> std::result::Result<(), E> {
                let mut sink = make_sink();
                let mut meter = SliceMeter::new(on_read, slice, share);
                for q in p.by_ref() {
                    sink.quad(q.map_err(|e| err(&e))?)?;
                    meter.quad();
                }
                meter.finish();
                let mut pm = prefixes.lock();
                for (k, v) in p.prefixes() {
                    pm.insert(k.to_string(), v.to_string());
                }
                // A bulk sink can enter another Rayon pool during finish. The
                // waiting worker may run a sibling chunk that needs this lock.
                drop(pm);
                sink.finish()
            })?;
        Ok(prefixes.into_inner())
    } else {
        let mut sink = make_sink();
        let mut meter = SliceMeter::new(on_read, slice, slice.len());
        let prefixes = parse_whole_slice(src, parser, slice, |q| {
            meter.quad();
            sink.quad(q)
        })?;
        meter.finish();
        sink.finish()?;
        Ok(prefixes)
    }
}

/// The fewest bytes of an RDF/XML document for each piece the loader cuts it into, and
/// fewer in tests so that small documents are cut.
const XML_MIN_CHUNK: usize = if cfg!(test) { 512 } else { 2 << 20 };

/// The most pieces the loader cuts an RDF/XML document of `bytes` into. One is a document
/// that is parsed whole, as a lenient one is.
fn xml_pieces(src: &SourceRef<'_>, bytes: usize, parallelism: usize) -> usize {
    if src.lenient {
        1
    } else {
        parallelism.min(bytes / XML_MIN_CHUNK).max(1)
    }
}

/// The parser of the RDF/XML document `src`, or `None` for a base that it refuses.
fn rdfxml_parser(src: &SourceRef<'_>) -> Option<oxrdfxml::RdfXmlParser> {
    let mut parser = oxrdfxml::RdfXmlParser::new();
    if let Some(base) = src.base {
        parser = parser.with_base_iri(base).ok()?;
    }
    if src.lenient {
        parser = parser.lenient();
    }
    Some(parser)
}

/// Cut the RDF/XML document `doc` of `src` into at most `n` pieces (see `rdfxml_split`).
fn cut_rdfxml<'a>(
    src: &SourceRef<'_>,
    doc: &'a [u8],
    n: usize,
) -> Option<rdfxml_split::Pieces<'a>> {
    rdfxml_split::Pieces::cut(rdfxml_parser(src)?, doc, n)
}

/// A reader of one piece of a document that asks `poll` before each read whether to go on,
/// so that a long run without a triple can be stopped too. The parser asks for at most a
/// few KiB at a time.
struct Polled<R, P> {
    inner: R,
    poll: P,
}

impl<R: Read, P: FnMut() -> std::io::Result<()>> Read for Polled<R, P> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (self.poll)()?;
        self.inner.read(buf)
    }
}

/// The error of the loader for an error in the RDF/XML document `src`.
fn rdfxml_error<E: FromIoError>(src: &SourceRef<'_>, e: oxrdfxml::RdfXmlParseError) -> E {
    match e {
        oxrdfxml::RdfXmlParseError::Io(e) => E::from_io_error(e),
        e => E::from(Error::RdfParse(format!("{}: {e}", src.name))),
    }
}

/// How the parse of one piece of an RDF/XML document ended.
enum ParsedPiece<E> {
    /// with these prefixes in scope
    Complete(BTreeMap<String, String>),
    /// before its end, when it was told to
    Stopped,
    /// with an error of the document or its reader
    Invalid(E),
    SinkFailed(E),
}

/// Whether the piece at `i` is to stop: the ones from `stop_from` on are, and so are the
/// ones after an `rdf:ID` that repeats an earlier one.
fn is_stopped(stop_from: &AtomicUsize, fragments: &oxrdfxml::RdfXmlFragments, i: usize) -> bool {
    stop_from.load(Ordering::Relaxed) <= i
        || fragments.repeats_id_in().is_some_and(|piece| piece < i)
}

/// Parse the piece at `i` of the RDF/XML document `src`, which `reader` reads, and hand its
/// quads to `quad`. `stopped` is asked before each read and each quad.
fn parse_rdfxml_piece<E: FromIoError>(
    src: &SourceRef<'_>,
    fragments: &oxrdfxml::RdfXmlFragments,
    i: usize,
    reader: impl Read,
    stopped: impl Fn() -> bool,
    mut quad: impl FnMut(Quad) -> std::result::Result<(), E>,
) -> ParsedPiece<E> {
    let graph = match src.graph {
        Some(g) => GraphName::NamedNode(g.clone()),
        None => GraphName::DefaultGraph,
    };
    let reader = Polled {
        inner: reader,
        poll: || {
            if stopped() {
                Err(std::io::Error::other(Error::Cancelled))
            } else {
                Ok(())
            }
        },
    };
    let mut parser = fragments.for_reader(
        i,
        crate::nesting::Guarded::<_, Error>::rdf(reader, RdfFormat::RdfXml, src.name),
    );
    for t in parser.by_ref() {
        // checked before the result, which is the reader's own error in a stopped piece
        // and must not hide the error that stopped it
        if stopped() {
            return ParsedPiece::Stopped;
        }
        match t {
            Ok(t) => {
                if let Err(e) = quad(t.in_graph(graph.clone())) {
                    return ParsedPiece::SinkFailed(e);
                }
            }
            Err(e) => return ParsedPiece::Invalid(rdfxml_error(src, e)),
        }
    }
    if stopped() {
        return ParsedPiece::Stopped;
    }
    ParsedPiece::Complete(
        parser
            .prefixes()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
    )
}

/// Parse the pieces of an RDF/XML document in parallel, with one sink for each, and
/// return the prefixes the document ends with. No quad is handed on twice, since a sink
/// may already have handed on what it got.
///
/// A syntax error stops the pieces after the one that has it, and the pieces before it go
/// on, so the error reported is the first in the document. So does an `rdf:ID` that
/// repeats one of an earlier piece, whichever of the two is read first. A piece that the
/// shared entity budget refuses, before it expands the value, stops the pieces after it
/// too. Which error comes first is then found by [`first_rdfxml_error`]. A sink that fails,
/// which is also how a load is cancelled or refused for its memory, stops every piece.
///
/// `on_read` is given when no reader reported the document's bytes. Each piece then
/// estimates its position in its own share of them.
fn parse_rdfxml_pieces<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    pieces: &rdfxml_split::Pieces<'_>,
    on_read: Option<OnRead<'_>>,
    make_sink: F,
) -> std::result::Result<BTreeMap<String, String>, E> {
    let fragments = pieces.fragments();
    // the pieces from this one on are to stop
    let stop_from = AtomicUsize::new(usize::MAX);
    let sink_failed = |e: E| {
        stop_from.store(0, Ordering::Relaxed);
        e
    };
    // the first piece that failed while the document was over the entity budget, and its
    // sink, which can stop the search for the first error
    let refused: Mutex<Option<(usize, S)>> = Mutex::new(None);
    // the prefixes a piece ends with, or `None` for a piece that was stopped or refused
    type Parsed = Option<BTreeMap<String, String>>;
    let parse = |i: usize| -> std::result::Result<Parsed, E> {
        let stopped = || is_stopped(&stop_from, fragments, i);
        if stopped() {
            return Ok(None);
        }
        let mut sink = make_sink();
        let (run, share) = pieces.share(i);
        let mut meter = SliceMeter::new(on_read, run, share);
        let parsed = parse_rdfxml_piece(src, fragments, i, pieces.reader(i), stopped, |q| {
            sink.quad(q)?;
            meter.quad();
            Ok(())
        });
        match parsed {
            ParsedPiece::Complete(prefixes) => {
                meter.finish();
                sink.finish().map_err(sink_failed)?;
                Ok(Some(prefixes))
            }
            ParsedPiece::Stopped => Ok(None),
            ParsedPiece::Invalid(e) => {
                stop_from.fetch_min(i + 1, Ordering::Relaxed);
                if fragments.is_over_budget() {
                    let mut first = refused.lock();
                    if first.as_ref().is_none_or(|(j, _)| i < *j) {
                        let later = first.replace((i, sink));
                        drop(first);
                        drop(later);
                    }
                    return Ok(None);
                }
                Err(e)
            }
            ParsedPiece::SinkFailed(e) => Err(sink_failed(e)),
        }
    };
    let parsed: Vec<_> = (0..pieces.len()).into_par_iter().map(parse).collect();
    // with a sink that failed, its error is in `parsed`, maybe after pieces it stopped
    let sink_failed = stop_from.load(Ordering::Relaxed) == 0;
    let mut refused = refused.into_inner().filter(|_| !sink_failed);
    let mut repeated = fragments.repeated_id().filter(|_| !sink_failed);
    let mut prefixes = BTreeMap::new();
    for (i, piece) in parsed.into_iter().enumerate() {
        // the pieces before the first one that is refused or has an error are complete
        if let Some((_, sink)) = refused.take_if(|(j, _)| *j == i) {
            return Err(first_rdfxml_error(
                src,
                fragments,
                i..pieces.len(),
                |i| pieces.reader(i),
                sink,
            ));
        }
        // it comes before any other error of its piece
        if let Some((_, e)) = repeated.take_if(|(j, _)| *j == i) {
            return Err(rdfxml_error(src, e.into()));
        }
        if let Some(last) = piece? {
            prefixes = last;
        }
    }
    Ok(prefixes)
}

/// The first error of an RDF/XML document that is refused, of which the pieces before
/// `pieces` are complete and `reader` reads the others.
///
/// The entity budget may have gone to later pieces, and a later piece may have read an
/// `rdf:ID` first, so the rest is parsed again in order, with what the complete pieces
/// left, and the triples are dropped at once. `sink` is one that got quads in the first
/// parse. It gets no more, but it can stop the parse.
fn first_rdfxml_error<E: FromIoError, S: QuadSink<E>, R: Read>(
    src: &SourceRef<'_>,
    fragments: &oxrdfxml::RdfXmlFragments,
    pieces: std::ops::Range<usize>,
    reader: impl Fn(usize) -> R,
    mut sink: S,
) -> E {
    fragments.restart(pieces.start);
    for i in pieces {
        let mut stopped = None;
        let reader = Polled {
            inner: reader(i),
            poll: || {
                sink.poll().map_err(|e| {
                    stopped = Some(e);
                    std::io::Error::other(Error::Cancelled)
                })
            },
        };
        let mut parser = fragments.for_reader(
            i,
            crate::nesting::Guarded::<_, Error>::rdf(reader, RdfFormat::RdfXml, src.name),
        );
        let refused = parser.find_map(std::result::Result::err);
        drop(parser);
        if let Some(e) = stopped {
            return e;
        }
        if let Some(e) = refused {
            return rdfxml_error(src, e);
        }
    }
    // not reached, since the document that was refused has an error in order too
    E::from(Error::RdfParse(format!(
        "{}: the document was refused, but no error was found in it",
        src.name
    )))
}

/// Parse all of `slice` as one document into `sink` and return its prefixes. The caller
/// has checked its nesting.
fn parse_whole_slice<E: FromIoError>(
    src: &SourceRef<'_>,
    parser: RdfParser,
    slice: &[u8],
    mut sink: impl FnMut(Quad) -> std::result::Result<(), E>,
) -> std::result::Result<BTreeMap<String, String>, E> {
    let format = src.rdf_format()?;
    if matches!(format, RdfFormat::NTriples | RdfFormat::NQuads) {
        let err =
            |e: &dyn std::fmt::Display| E::from(Error::RdfParse(format!("{}: {e}", src.name)));
        crate::fast_nt::parse_lines_owned(
            slice,
            &[],
            format,
            &parser,
            src.graph,
            src.lenient,
            true,
            None,
            err,
            sink,
        )?;
        return Ok(BTreeMap::new());
    }
    if matches!(format, RdfFormat::Turtle | RdfFormat::TriG) {
        return crate::fast_ttl::parse_ttl_slice_owned(
            slice,
            format,
            &parser,
            src.graph,
            src.base,
            src.lenient,
            src.name,
            sink,
        );
    }
    let mut parsed = parser.for_slice(slice);
    for q in parsed.by_ref() {
        sink(q.map_err(|e| E::from(Error::RdfParse(format!("{}: {e}", src.name))))?)?;
    }
    Ok(parsed
        .prefixes()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect())
}

/// Target decompressed bytes per newline-delimited chunk on a streamed N-Triples or
/// N-Quads source. Smaller chunks let worker threads start parsing as soon as the first
/// chunk is decompressed and overlap decompression with parallel parsing without
/// per-block barriers.
const STREAM_CHUNK_BYTES: usize = 2 << 20;

/// Maximum shared in-flight bytes across the reader buffer, queued chunks and chunks
/// actively parsed by workers on a streamed N-Triples or N-Quads source.
const STREAM_MAX_IN_FLIGHT_BYTES: usize = 64 << 20;

/// Compute the shared in-flight byte cap for `workers` parser threads and `chunk_bytes`
/// chunks: two chunks for a single worker (one parsed while one fills), scaling with
/// `workers + 2` up to [`STREAM_MAX_IN_FLIGHT_BYTES`].
fn stream_in_flight_limit(workers: usize, chunk_bytes: usize) -> usize {
    let workers = workers.max(1);
    let chunk_bytes = chunk_bytes.max(1);
    let min_two = chunk_bytes.saturating_mul(2);
    if workers == 1 {
        return min_two;
    }
    workers
        .saturating_add(2)
        .saturating_mul(chunk_bytes)
        .min(STREAM_MAX_IN_FLIGHT_BYTES.max(min_two))
        .max(min_two)
}

/// The first room a chunk buffer gets. A buffer grows by doubling up to the chunk size
/// as the input fills it, so a small input never allocates or zeroes a whole chunk.
const BLOCK_START: usize = 64 << 10;

/// Worker slots that several line streams share, so that streams read at the same time
/// have at most as many chunks parsed at once as one stream would.
///
/// Only a stream's reader waits for a slot, never a Rayon worker, and a task that holds
/// one always runs to its end, so the readers cannot block each other for good.
#[doc(hidden)]
pub struct LineWorkers {
    free: Mutex<usize>,
    freed: Condvar,
}

impl LineWorkers {
    pub fn new(workers: usize) -> Self {
        LineWorkers {
            free: Mutex::new(workers.max(1)),
            freed: Condvar::new(),
        }
    }

    /// Wait for a free slot, which is taken until the guard is dropped.
    fn acquire(&self) -> LineWorker<'_> {
        let mut free = self.free.lock();
        while *free == 0 {
            self.freed.wait(&mut free);
        }
        *free -= 1;
        LineWorker(self)
    }
}

struct LineWorker<'a>(&'a LineWorkers);

impl Drop for LineWorker<'_> {
    fn drop(&mut self) {
        *self.0.free.lock() += 1;
        self.0.freed.notify_one();
    }
}

struct StreamChunk {
    offset: u64,
    bytes: Vec<u8>,
    /// Bytes reserved against the shared in-flight budget for this chunk.
    reserved: usize,
}

struct StreamState<E> {
    spare: Vec<Vec<u8>>,
    /// Bytes reserved by chunks currently dispatched to worker tasks.
    worker_bytes: usize,
    /// Bytes reserved by the reader's active buffer(s).
    reader_bytes: usize,
    /// Number of currently dispatched (in-flight) chunk tasks (`<= max_workers`).
    active_workers: usize,
    /// First error observed from the reader, parser, or sink.
    error: Option<E>,
}

enum CarryBuffer {
    /// Normal chunk carry-over within `max_in_flight`: `ready` keeps its existing
    /// reservation and `next` holds `next_reserved`.
    Normal { next: Vec<u8>, next_reserved: usize },
    /// Oversized chunk carry-over: `ready`'s reservation is shrunk to `ready_reserved`
    /// (`cut`) and `next` takes `carry_reserved` (`carried`), keeping total reserved
    /// bytes `<= prev_reader_bytes` (so lines fitting under `max_in_flight` never exceed
    /// the cap).
    Split {
        next: Vec<u8>,
        ready_reserved: usize,
        carry_reserved: usize,
    },
}

/// Bounded-memory coordinator shared between the calling reader thread and non-blocking
/// per-chunk Rayon worker tasks.
///
/// Only the non-Rayon reader thread ever waits on `reader_cv`; Rayon worker tasks never
/// park on a `Condvar`, so Rayon work-stealing inside sinks (such as `Builder`'s batch
/// sorting) cannot deadlock. Enforces a shared in-flight byte cap
/// (`reader_bytes + worker_bytes <= max_in_flight`) and caps concurrent chunk tasks at
/// `max_workers`, bypassing the byte cap only when a single line exceeds `max_in_flight`
/// after all worker tasks have drained (`worker_bytes == 0 && active_workers == 0`).
struct StreamCoordinator<E> {
    lenient: bool,
    record_limit: Option<RecordLimit<E>>,
    chunk_bytes: usize,
    max_in_flight: usize,
    max_workers: usize,
    max_spare: usize,
    cancelled: AtomicBool,
    state: Mutex<StreamState<E>>,
    reader_cv: Condvar,
}

impl<E> StreamCoordinator<E> {
    fn new(
        chunk_bytes: usize,
        max_in_flight: usize,
        max_workers: usize,
        initial_reader_bytes: usize,
    ) -> Self {
        let chunk_bytes = chunk_bytes.max(1);
        let max_in_flight = max_in_flight.max(chunk_bytes.saturating_mul(2));
        let max_workers = max_workers.max(1);
        let max_spare = (max_in_flight / chunk_bytes).clamp(2, 32);
        StreamCoordinator {
            lenient: false,
            record_limit: None,
            chunk_bytes,
            max_in_flight,
            max_workers,
            max_spare,
            cancelled: AtomicBool::new(false),
            state: Mutex::new(StreamState {
                spare: Vec::new(),
                worker_bytes: 0,
                reader_bytes: initial_reader_bytes,
                active_workers: 0,
                error: None,
            }),
            reader_cv: Condvar::new(),
        }
    }

    #[inline]
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn fail(&self, err: E) {
        let mut state = self.state.lock();
        state.error.get_or_insert(err);
        self.cancelled.store(true, Ordering::Release);
        state.reader_bytes = 0;
        self.reader_cv.notify_all();
    }

    /// Record the first error, mark cancelled, release the failed chunk's budget and
    /// worker slot, and wake the reader under one lock so the reader cannot wake and
    /// issue another read before observing cancellation.
    fn fail_and_release(&self, err: E, bytes: Vec<u8>, reserved: usize) {
        {
            let mut state = self.state.lock();
            state.error.get_or_insert(err);
            self.cancelled.store(true, Ordering::Release);
            state.worker_bytes = state.worker_bytes.saturating_sub(reserved);
            state.active_workers = state.active_workers.saturating_sub(1);
            self.reader_cv.notify_all();
        }
        drop(bytes);
    }

    fn cancel_on_panic(&self) {
        let mut state = self.state.lock();
        self.cancelled.store(true, Ordering::Release);
        state.reader_bytes = 0;
        self.reader_cv.notify_all();
    }

    /// Mark cancelled and release a panicked worker task's budget and slot under one
    /// lock so the reader observes cancellation before waking.
    fn cancel_on_panic_and_release(&self, bytes: Vec<u8>, reserved: usize) {
        {
            let mut state = self.state.lock();
            self.cancelled.store(true, Ordering::Release);
            state.worker_bytes = state.worker_bytes.saturating_sub(reserved);
            state.active_workers = state.active_workers.saturating_sub(1);
            self.reader_cv.notify_all();
        }
        drop(bytes);
    }

    /// Reserve `extra` additional bytes for the reader's active buffer.
    /// When `allow_oversize_bypass` is true (a single line exceeds `chunk_bytes` with no
    /// line break yet), the cap is bypassed only once all worker tasks have drained
    /// (`worker_bytes == 0 && active_workers == 0`). Normal chunk reservations
    /// (`allow_oversize_bypass == false`) strictly obey `max_in_flight`.
    fn acquire_extra(&self, extra: usize, allow_oversize_bypass: bool) -> bool {
        let mut state = self.state.lock();
        while !self.is_cancelled()
            && state
                .reader_bytes
                .saturating_add(state.worker_bytes)
                .saturating_add(extra)
                > self.max_in_flight
            && !(allow_oversize_bypass && state.worker_bytes == 0 && state.active_workers == 0)
        {
            self.reader_cv.wait(&mut state);
        }
        if self.is_cancelled() {
            return false;
        }
        state.reader_bytes = state.reader_bytes.saturating_add(extra);
        true
    }

    /// Acquire a fresh chunk buffer when the reader holds no active buffer, strictly
    /// enforcing `reader_bytes + worker_bytes + need <= max_in_flight`.
    fn acquire_buffer(&self, need: usize) -> Option<Vec<u8>> {
        let mut state = self.state.lock();
        while !self.is_cancelled()
            && state
                .reader_bytes
                .saturating_add(state.worker_bytes)
                .saturating_add(need)
                > self.max_in_flight
        {
            self.reader_cv.wait(&mut state);
        }
        if self.is_cancelled() {
            return None;
        }
        state.reader_bytes = state.reader_bytes.saturating_add(need);
        Some(state.spare.pop().unwrap_or_default())
    }

    /// Acquire a carry-over buffer while `active` (`state.reader_bytes`) is still held.
    ///
    /// When a full `chunk_bytes` reservation fits with `active` inside `max_in_flight`
    /// (every normal chunk), strictly wait for `reader_bytes + worker_bytes + full_need
    /// <= max_in_flight` and recycle from `spare`. When `active` itself leaves less than
    /// `full_need` headroom under `max_in_flight`, drain all worker tasks first and split
    /// `active`'s existing reservation into `cut` (for `ready`) + `carried` (for `next`)
    /// so `reader_bytes + worker_bytes` never exceeds `max_in_flight` for lines fitting
    /// under the cap.
    fn acquire_carry_buffer(&self, cut: usize, carried: usize) -> Option<CarryBuffer> {
        let full_need = carried.max(self.chunk_bytes);
        let mut state = self.state.lock();
        if state.reader_bytes.saturating_add(full_need) <= self.max_in_flight {
            while !self.is_cancelled()
                && state
                    .reader_bytes
                    .saturating_add(state.worker_bytes)
                    .saturating_add(full_need)
                    > self.max_in_flight
            {
                self.reader_cv.wait(&mut state);
            }
            if self.is_cancelled() {
                return None;
            }
            state.reader_bytes = state.reader_bytes.saturating_add(full_need);
            return Some(CarryBuffer::Normal {
                next: state.spare.pop().unwrap_or_default(),
                next_reserved: full_need,
            });
        }
        while !self.is_cancelled() && (state.worker_bytes > 0 || state.active_workers > 0) {
            self.reader_cv.wait(&mut state);
        }
        if self.is_cancelled() {
            return None;
        }
        state.reader_bytes = cut.saturating_add(carried);
        Some(CarryBuffer::Split {
            next: Vec::with_capacity(carried),
            ready_reserved: cut,
            carry_reserved: carried,
        })
    }

    /// Wait for an available worker slot (`active_workers < max_workers`) and transfer
    /// `ready_reserved` from `reader_bytes` to `worker_bytes`, leaving `new_reader_bytes`
    /// reserved on the reader. Returns `false` if cancelled.
    fn acquire_worker_slot_and_transfer(
        &self,
        ready_reserved: usize,
        new_reader_bytes: usize,
    ) -> bool {
        let mut state = self.state.lock();
        while !self.is_cancelled() && state.active_workers >= self.max_workers {
            self.reader_cv.wait(&mut state);
        }
        if self.is_cancelled() {
            state.reader_bytes = 0;
            return false;
        }
        state.reader_bytes = new_reader_bytes;
        state.worker_bytes = state.worker_bytes.saturating_add(ready_reserved);
        state.active_workers += 1;
        true
    }

    fn release_chunk(&self, mut bytes: Vec<u8>, reserved: usize) {
        let mut drop_buf = None;
        {
            let mut state = self.state.lock();
            state.worker_bytes = state.worker_bytes.saturating_sub(reserved);
            state.active_workers = state.active_workers.saturating_sub(1);
            if !self.is_cancelled()
                && bytes.capacity() <= self.chunk_bytes
                && state.spare.len() < self.max_spare
            {
                bytes.clear();
                state.spare.push(bytes);
            } else {
                drop_buf = Some(bytes);
            }
            self.reader_cv.notify_all();
        }
        drop(drop_buf);
    }

    fn take_error(&self) -> Option<E> {
        self.state.lock().error.take()
    }
}

struct DispatchGuard<'a, E> {
    coord: &'a StreamCoordinator<E>,
    finished: bool,
}

impl<E> Drop for DispatchGuard<'_, E> {
    fn drop(&mut self) {
        if !self.finished {
            self.coord.cancel_on_panic();
        }
    }
}

struct ChunkLease<'a, E> {
    coord: &'a StreamCoordinator<E>,
    chunk: Option<StreamChunk>,
}

impl<E> Drop for ChunkLease<'_, E> {
    fn drop(&mut self) {
        if let Some(chunk) = self.chunk.take() {
            self.coord
                .cancel_on_panic_and_release(chunk.bytes, chunk.reserved);
        }
    }
}

// In lenient N-Triples and N-Quads a literal or IRI may contain raw
// line breaks. Track only the delimiters needed to recognize record ends.
// The RDF parser still validates the syntax, including escape sequences.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub enum Lexeme {
    Outside,
    Less,
    Iri,
    Literal,
    Escape,
    Comment,
}

impl Lexeme {
    // Skip the bodies of IRIs, literals and comments. A span without a
    // delimiter leaves the state intact for the next read.
    fn next_record(&mut self, bytes: &[u8]) -> Option<usize> {
        let mut i = 0;
        while i < bytes.len() {
            i += match self {
                Self::Iri => memchr::memchr(b'>', &bytes[i..])?,
                Self::Literal => memchr::memchr2(b'"', b'\\', &bytes[i..])?,
                Self::Comment => memchr::memchr2(b'\r', b'\n', &bytes[i..])?,
                _ => 0,
            };
            if self.ends_record(bytes[i]) {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    pub fn ends_record(&mut self, byte: u8) -> bool {
        use Lexeme::*;
        *self = match (*self, byte) {
            (Outside | Comment, b'\r' | b'\n') => {
                *self = Outside;
                return true;
            }
            (Outside, b'#') => Comment,
            (Outside, b'<') => Less,
            (Less, b'<') => Outside, // start of a triple term
            (Less | Iri, b'>') => Outside,
            (Less, _) => Iri,
            (Outside, b'"') | (Escape, _) => Literal,
            (Literal, b'\\') => Escape,
            (Literal, b'"') => Outside,
            (state, _) => state,
        };
        false
    }
}

// The builder supplies its own typed memory error.
type RecordLimit<E> = (usize, fn(usize, usize) -> E);

/// The prefix already searched without finding a split in this chunk.
#[derive(Default)]
struct LineSplit {
    searched: usize,
    state: Option<Lexeme>,
}

impl LineSplit {
    fn new(lenient: bool) -> Self {
        Self {
            searched: 0,
            state: lenient.then_some(Lexeme::Outside),
        }
    }

    /// Search only newly filled bytes. A trailing CR must wait for the next byte
    /// so a CRLF pair stays together. A successful split starts a new buffer.
    fn find<E>(
        &mut self,
        buf: &[u8],
        eof: bool,
        limit: Option<RecordLimit<E>>,
    ) -> std::result::Result<Option<usize>, E> {
        let end = buf.len() - usize::from(!eof && buf.last() == Some(&b'\r'));
        let window = &buf[self.searched..end];
        #[cfg(test)]
        SPLIT_SEARCH_BYTES.with(|n| n.set(n.get() + window.len()));
        let cut = if let Some(state) = &mut self.state {
            // Until the first boundary the record includes the prefix
            // searched on earlier reads. After a split the suffix is copied
            // to the start of the next buffer and scanned from Outside.
            let mut start = 0;
            let mut from = self.searched;
            while let Some(n) = state.next_record(&buf[from..end]) {
                let at = from + n;
                if let Some((max, error)) = limit
                    && at - start > max
                {
                    return Err(error(max, at - start));
                }
                start = at + 1;
                from = start;
            }
            if let Some((max, error)) = limit
                && end - start > max
            {
                return Err(error(max, end - start));
            }
            if start != 0 {
                *state = Lexeme::Outside;
                Some(start)
            } else {
                None
            }
        } else {
            memchr::memrchr2(b'\n', b'\r', window).map(|i| self.searched + i + 1)
        };
        self.searched = if cut.is_some() { 0 } else { end };
        Ok(cut)
    }
}

#[cfg(test)]
thread_local! {
    static SPLIT_SEARCH_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

type LinePrefix<S, E> = fn(&mut S, &[u8], Option<&AtomicBool>) -> std::result::Result<usize, E>;

#[allow(clippy::too_many_arguments)]
fn parse_line_chunk<E: FromIoError, S: QuadSink<E>>(
    src: &SourceRef<'_>,
    format: RdfFormat,
    parser: &RdfParser,
    start: u64,
    bytes: &[u8],
    sink: &mut S,
    cancelled: Option<&AtomicBool>,
    prefix: Option<LinePrefix<S, E>>,
) -> std::result::Result<(), E> {
    crate::nesting::check(format, bytes, src.name)?;
    let used = match prefix {
        Some(consume) => consume(sink, bytes, cancelled)?,
        None => 0,
    };
    if used == bytes.len() {
        return Ok(());
    }
    let bytes = bytes
        .get(used..)
        .ok_or_else(|| Error::invalid("invalid line prefix length"))?;
    let start = start + used as u64;
    let err = |e: &dyn std::fmt::Display| {
        E::from(Error::RdfParse(format!(
            "{} (in the decompressed bytes from offset {start}): {e}",
            src.name
        )))
    };
    crate::fast_nt::parse_lines_owned(
        bytes,
        &[],
        format,
        parser,
        src.graph,
        src.lenient,
        start == 0,
        cancelled,
        err,
        |q| sink.quad(q),
    )
}

fn open_stream_reader<'a, E: FromIoError>(
    src: &'a SourceRef<'a>,
    codec: Codec,
) -> std::result::Result<Box<dyn Read + Send + 'a>, E> {
    let raw: Box<dyn Read + Send + 'a> = match src.data {
        SourceData::File(p) => metered(src, File::open(p).map_err(Error::from)?),
        SourceData::Bytes(b) => metered(src, &b[..]),
        SourceData::Reader(r) => metered(src, r.take()?),
    };
    Ok(codec.reader_send(raw, src.max_decompressed)?)
}

/// Parse a line-oriented stream inline on the calling thread, reusing one buffer and
/// one sink. Used when already executing inside a Rayon worker thread so no Rayon task
/// ever parks on a `Condvar`.
#[allow(clippy::too_many_arguments)]
fn parse_stream_inline<E: FromIoError, S: QuadSink<E>>(
    src: &SourceRef<'_>,
    format: RdfFormat,
    parser: &RdfParser,
    mut r: Box<dyn Read + Send + '_>,
    mut buf: Vec<u8>,
    mut cut: usize,
    mut filled: usize,
    chunk_bytes: usize,
    record_limit: Option<RecordLimit<E>>,
    prefix: Option<LinePrefix<S, E>>,
    mut sink: S,
) -> std::result::Result<(), E> {
    let mut offset = 0u64;
    let mut eof = false;
    loop {
        if cut > 0 {
            parse_line_chunk(
                src,
                format,
                parser,
                offset,
                &buf[..cut],
                &mut sink,
                None,
                prefix,
            )?;
            offset += cut as u64;
        }
        if eof {
            return sink.finish();
        }
        let carried = filled - cut;
        if carried > 0 {
            if buf.capacity() > chunk_bytes.saturating_mul(2) && carried <= chunk_bytes {
                // Release an oversized single-line buffer instead of keeping it until EOF.
                let mut fresh = Vec::with_capacity(chunk_bytes);
                fresh.extend_from_slice(&buf[cut..filled]);
                buf = fresh;
            } else {
                buf.copy_within(cut..filled, 0);
            }
        } else if buf.capacity() > chunk_bytes {
            buf = Vec::new();
        }
        filled = carried;
        let mut target = carried.max(chunk_bytes);
        let mut split = LineSplit::new(src.lenient);
        cut = loop {
            while filled < target && !eof {
                if filled == buf.len() {
                    let grown = buf
                        .len()
                        .saturating_mul(2)
                        .max(BLOCK_START)
                        .max(buf.capacity())
                        .min(target);
                    if grown > buf.capacity() {
                        buf.reserve_exact(grown - buf.len());
                    }
                    buf.resize(grown, 0);
                }
                let end = filled.saturating_add(INPUT_BUFFER_BYTES).min(buf.len());
                match r.read(&mut buf[filled..end]) {
                    Ok(0) => eof = true,
                    Ok(k) => filled += k,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(E::from_io_error(e)),
                }
            }
            match split.find(&buf[..filled], eof, record_limit)? {
                _ if eof => break filled,
                Some(pos) => break pos,
                None => target = filled.saturating_add(chunk_bytes),
            }
        };
    }
}

/// Parse compressed or streamed N-Triples / N-Quads in bounded newline-delimited chunks.
///
/// The first chunk is read synchronously so small documents parse directly on the calling
/// thread with one sink and no task dispatch overhead. For larger streams called from
/// outside Rayon, the calling thread continuously reads and dispatches ready chunks as
/// non-blocking per-chunk tasks inside `rayon::in_place_scope` under a shared
/// `max_in_flight_bytes` cap and bounded `parallelism` active tasks, reusing at most
/// `parallelism` sinks. No Rayon task ever parks on a `Condvar`. When already executing
/// inside a Rayon worker thread or when the Rayon pool has at most one thread, parsing
/// continues inline chunk-by-chunk to avoid blocking any Rayon worker.
/// N-Triples / N-Quads blank node labels remain exact across chunk boundaries so the
/// sink's document-scoped label mapping preserves blank node identity.
fn parse_stream<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    parser: RdfParser,
    parallelism: usize,
    chunk_bytes: usize,
    max_in_flight_bytes: usize,
    make_sink: F,
) -> std::result::Result<(), E> {
    let codec = src.codec::<E>()?;
    parse_decoded_stream(
        src,
        parser,
        open_stream_reader::<E>(src, codec)?,
        parallelism,
        chunk_bytes,
        max_in_flight_bytes,
        None,
        None,
        None,
        make_sink,
    )
}

/// A borrowed sink that also advances a meter.
struct MeteredSink<'a, 'b, S> {
    inner: &'a mut S,
    meter: SliceMeter<'b>,
}

impl<E, S: QuadSink<E>> QuadSink<E> for MeteredSink<'_, '_, S> {
    #[inline]
    fn quad(&mut self, q: Quad) -> std::result::Result<(), E> {
        self.meter.quad();
        self.inner.quad(q)
    }

    fn finish(self) -> std::result::Result<(), E> {
        self.meter.finish();
        Ok(())
    }
}

/// Give each worker a complete range of strict records. The caller checks
/// record lengths and may consume a proven subset directly before falling
/// back to the ordinary parser for the unconsumed suffix.
#[doc(hidden)]
pub fn parse_mapped_lines<E: FromIoError, S: QuadSink<E>>(
    src: &SourceRef<'_>,
    workers: usize,
    make_sink: impl Fn() -> S + Sync,
    consume: impl Fn(&mut S, &[u8]) -> std::result::Result<usize, E> + Sync,
) -> std::result::Result<(), E> {
    let format = src.rdf_format()?;
    let parser = source_parser(src)?;
    let input = load_bytes::<E>(src)?;
    let data = input.as_ref();
    let mut start = 0;
    let mut chunks = Vec::new();
    for i in 1..workers {
        let at = data.len() / workers * i;
        if at < start {
            continue;
        }
        let Some(n) = memchr::memchr2(b'\n', b'\r', &data[at..]) else {
            break;
        };
        let mut end = at + n + 1;
        if data[end - 1] == b'\r' && data.get(end) == Some(&b'\n') {
            end += 1;
        }
        chunks.push((start, &data[start..end]));
        start = end;
    }
    if start < data.len() {
        chunks.push((start, &data[start..]));
    }
    chunks.into_par_iter().try_for_each(|(start, bytes)| {
        let mut sink = make_sink();
        let used = consume(&mut sink, bytes)?;
        if used < bytes.len() {
            let rest = &bytes[used..];
            let mut sink = MeteredSink {
                inner: &mut sink,
                meter: SliceMeter::new(src.on_read, rest, rest.len()),
            };
            parse_line_chunk(
                src,
                format,
                &parser,
                (start + used) as u64,
                rest,
                &mut sink,
                None,
                None,
            )?;
            sink.meter.finish();
        }
        sink.finish()
    })
}

/// The bulk loader wraps the decoded N-Triples or N-Quads reader before
/// any parser or chunk buffer sees it. Borrow byte sources without copying.
#[doc(hidden)]
pub fn parse_line_stream_ref<'a, E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &'a SourceRef<'a>,
    parallelism: usize,
    wrap: impl FnOnce(Box<dyn Read + Send + 'a>) -> Box<dyn Read + Send + 'a>,
    make_sink: F,
) -> std::result::Result<BTreeMap<String, String>, E> {
    parse_line_stream_with_prefix_ref(src, parallelism, wrap, None, None, make_sink)
}

/// Like [`parse_line_stream_ref`], allowing the caller to consume a proven prefix of
/// each decoded chunk directly before handing any remaining suffix to the RDF parser.
///
/// With `shared`, which applies to [`ParseMode::Auto`], other streams are parsed at the
/// same time on the same worker slots. A sink then takes one chunk and is finished before
/// its slot is free, so that all the streams together have at most one sink per slot.
#[doc(hidden)]
pub fn parse_line_stream_with_prefix_ref<
    'a,
    E: FromIoError,
    S: QuadSink<E>,
    F: Fn() -> S + Sync,
>(
    src: &'a SourceRef<'a>,
    parallelism: usize,
    wrap: impl FnOnce(Box<dyn Read + Send + 'a>) -> Box<dyn Read + Send + 'a>,
    prefix: Option<LinePrefix<S, E>>,
    shared: Option<&LineWorkers>,
    make_sink: F,
) -> std::result::Result<BTreeMap<String, String>, E> {
    let parser = source_parser(src)?;
    let reader = wrap(open_stream_reader::<E>(src, src.codec::<E>()?)?);
    if src.parse_mode == ParseMode::Buffered {
        return parse_slice(
            src,
            parser,
            buffer_stream::<E>(src, reader)?.as_ref(),
            false,
            parallelism,
            PARALLEL_MIN_CHUNK,
            make_sink,
        );
    }
    if src.parse_mode == ParseMode::Streaming {
        let mut sink = make_sink();
        let prefixes = parse_reader(src, parser, reader, |q| sink.quad(q))?;
        sink.finish()?;
        return Ok(prefixes);
    }
    parse_decoded_stream(
        src,
        parser,
        reader,
        parallelism,
        STREAM_CHUNK_BYTES,
        stream_in_flight_limit(parallelism.max(1), STREAM_CHUNK_BYTES),
        None,
        prefix,
        shared,
        make_sink,
    )?;
    Ok(BTreeMap::new())
}

/// Parse an automatic lenient line stream, enforcing the builder's decoded
/// record budget in the same lexical pass that finds safe chunk boundaries.
#[doc(hidden)]
pub fn parse_lenient_lines_ref<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    parallelism: usize,
    limit: usize,
    exceeded: fn(usize, usize) -> E,
    make_sink: F,
) -> std::result::Result<(), E> {
    parse_lenient_lines_with_prefix(src, parallelism, limit, exceeded, None, None, make_sink)
}

/// Consume complete records at the start of each admitted chunk directly.
/// The ordinary RDF parser receives the untouched suffix on the same sink. `shared` is
/// that of [`parse_line_stream_with_prefix_ref`].
#[doc(hidden)]
pub fn parse_lenient_lines_with_prefix<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    parallelism: usize,
    limit: usize,
    exceeded: fn(usize, usize) -> E,
    prefix: Option<LinePrefix<S, E>>,
    shared: Option<&LineWorkers>,
    make_sink: F,
) -> std::result::Result<(), E> {
    if !src.lenient
        || src.parse_mode != ParseMode::Auto
        || !matches!(src.rdf_format()?, RdfFormat::NTriples | RdfFormat::NQuads)
    {
        return Err(Error::invalid("expected an automatic lenient line stream").into());
    }
    parse_decoded_stream(
        src,
        source_parser(src)?,
        open_stream_reader::<E>(src, src.codec::<E>()?)?,
        parallelism,
        STREAM_CHUNK_BYTES,
        stream_in_flight_limit(parallelism, STREAM_CHUNK_BYTES),
        Some((limit, exceeded)),
        prefix,
        shared,
        make_sink,
    )
}

#[allow(clippy::too_many_arguments)]
fn parse_decoded_stream<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    parser: RdfParser,
    mut r: Box<dyn Read + Send + '_>,
    parallelism: usize,
    chunk_bytes: usize,
    max_in_flight_bytes: usize,
    record_limit: Option<RecordLimit<E>>,
    prefix: Option<LinePrefix<S, E>>,
    shared: Option<&LineWorkers>,
    make_sink: F,
) -> std::result::Result<(), E> {
    let format = src.rdf_format()?;
    let workers = parallelism.max(1);
    let chunk_bytes = chunk_bytes.max(1);
    let effective_max_in_flight = max_in_flight_bytes.max(chunk_bytes.saturating_mul(2));

    // Read the first newline-delimited chunk before dispatching tasks so small inputs
    // finish with zero task-dispatch overhead and a single sink.
    let mut buf = Vec::new();
    let mut filled = 0usize;
    let mut target = chunk_bytes;
    let mut eof = false;
    let mut split = LineSplit::new(src.lenient);
    let cut = loop {
        while filled < target && !eof {
            if filled == buf.len() {
                let grown = buf
                    .len()
                    .saturating_mul(2)
                    .max(BLOCK_START)
                    .max(buf.capacity())
                    .min(target);
                if grown > buf.capacity() {
                    buf.reserve_exact(grown - buf.len());
                }
                buf.resize(grown, 0);
            }
            let end = filled.saturating_add(INPUT_BUFFER_BYTES).min(buf.len());
            match r.read(&mut buf[filled..end]) {
                Ok(0) => eof = true,
                Ok(k) => filled += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(E::from_io_error(e)),
            }
        }
        match split.find(&buf[..filled], eof, record_limit)? {
            _ if eof => break filled,
            Some(pos) => break pos,
            None => {
                target = filled.saturating_add(chunk_bytes);
            }
        }
    };

    if eof {
        buf.truncate(filled);
        if buf.is_empty() {
            return Ok(());
        }
        // The sink is dropped or finished before the slot is free.
        let _worker = shared.map(LineWorkers::acquire);
        let mut sink = make_sink();
        parse_line_chunk(src, format, &parser, 0, &buf, &mut sink, None, prefix)?;
        return sink.finish();
    }

    // Never park a Rayon worker thread on a Condvar, and never dispatch to Rayon when
    // only one worker was requested (such as concurrent single-worker document slots):
    // parse remaining chunks inline on the caller thread.
    if workers <= 1 || rayon::current_thread_index().is_some() || rayon::current_num_threads() <= 1
    {
        let _worker = shared.map(LineWorkers::acquire);
        let sink = make_sink();
        return parse_stream_inline(
            src,
            format,
            &parser,
            r,
            buf,
            cut,
            filled,
            chunk_bytes,
            record_limit,
            prefix,
            sink,
        );
    }

    let first_reserved = target;
    let carried = filled - cut;
    let (chunk0_reserved, next_buf, next_filled, next_reserved) = if carried > 0 {
        let full_need = carried.max(chunk_bytes);
        if first_reserved.saturating_add(full_need) <= effective_max_in_flight {
            let mut next = Vec::new();
            next.reserve_exact(carried.max(BLOCK_START.min(chunk_bytes)));
            next.extend_from_slice(&buf[cut..filled]);
            buf.truncate(cut);
            (first_reserved, Some(next), carried, full_need)
        } else {
            // Chunk 0 leaves less than `full_need` headroom: shrink chunk 0 to `cut`
            // and transfer `carried` bytes of its reservation to `next` so lines fitting
            // under `effective_max_in_flight` never exceed the shared cap.
            let mut next = Vec::with_capacity(carried);
            next.extend_from_slice(&buf[cut..filled]);
            buf.truncate(cut);
            buf.shrink_to_fit();
            (cut, Some(next), carried, carried)
        }
    } else {
        buf.truncate(cut);
        (first_reserved, None, 0, 0)
    };
    let next_offset = buf.len() as u64;
    let chunk0 = StreamChunk {
        offset: 0,
        bytes: buf,
        reserved: chunk0_reserved,
    };

    let mut coord = StreamCoordinator::new(
        chunk_bytes,
        effective_max_in_flight,
        workers,
        chunk0.reserved.saturating_add(next_reserved),
    );
    coord.lenient = src.lenient;
    coord.record_limit = record_limit;
    let sink_pool: Mutex<Vec<S>> = Mutex::new(Vec::with_capacity(workers));

    // Use `in_place_scope` so the reader/dispatcher stays on the calling non-Rayon OS
    // thread and never occupies a Rayon worker thread while waiting on `reader_cv`.
    rayon::in_place_scope(|scope| {
        let coord_ref = &coord;
        let sink_pool_ref = &sink_pool;
        let parser_ref = &parser;
        let make_sink_ref = &make_sink;
        // Guard inside the scope closure around dispatch so any unwind cancels
        // in-flight tasks before `rayon::in_place_scope` joins.
        let mut dispatch_guard = DispatchGuard {
            coord: coord_ref,
            finished: false,
        };
        let dispatch = |chunk: StreamChunk, new_reader_bytes: usize| -> bool {
            if !coord_ref.acquire_worker_slot_and_transfer(chunk.reserved, new_reader_bytes) {
                drop(chunk);
                return false;
            }
            // Tasks of the other streams never wait, so one of them frees a slot even
            // when this stream is cancelled meanwhile. The task then ends at once.
            let worker = shared.map(LineWorkers::acquire);
            scope.spawn(move |_| {
                // Dropped after the sink and the chunk, also in a panic.
                let _worker = worker;
                let mut lease = ChunkLease {
                    coord: coord_ref,
                    chunk: Some(chunk),
                };
                if coord_ref.is_cancelled() {
                    let c = lease.chunk.take().unwrap();
                    coord_ref.release_chunk(c.bytes, c.reserved);
                    return;
                }
                let existing = sink_pool_ref.lock().pop();
                let mut sink = existing.unwrap_or_else(make_sink_ref);
                let res = {
                    let c = lease.chunk.as_ref().unwrap();
                    parse_line_chunk(
                        src,
                        format,
                        parser_ref,
                        c.offset,
                        &c.bytes,
                        &mut sink,
                        Some(&coord_ref.cancelled),
                        prefix,
                    )
                };
                // Return the sink BEFORE releasing the worker slot so the next task
                // claiming this slot always reuses it (`sinks <= workers`).
                let res = res.and_then(|()| {
                    if coord_ref.is_cancelled() {
                        drop(sink);
                    } else if shared.is_some() {
                        sink.finish()?;
                    } else {
                        sink_pool_ref.lock().push(sink);
                    }
                    Ok(())
                });
                let c = lease.chunk.take().unwrap();
                match res {
                    Ok(()) => {
                        coord_ref.release_chunk(c.bytes, c.reserved);
                    }
                    Err(e) => {
                        coord_ref.fail_and_release(e, c.bytes, c.reserved);
                    }
                }
            });
            true
        };

        if dispatch(chunk0, next_reserved)
            && let Err(e) = read_and_dispatch_chunks(
                r,
                coord_ref,
                next_buf,
                next_filled,
                next_reserved,
                next_offset,
                dispatch,
            )
        {
            coord_ref.fail(e);
        }
        dispatch_guard.finished = true;
    });

    if let Some(err) = coord.take_error() {
        return Err(err);
    }
    sink_pool
        .into_inner()
        .into_par_iter()
        .try_for_each(QuadSink::finish)
}

/// Continuously read newline-delimited chunks from `r` and pass each ready chunk with the
/// reader's remaining byte reservation to `on_chunk`, respecting `coord`'s shared
/// in-flight byte cap and stopping immediately on cancellation or EOF.
fn read_and_dispatch_chunks<E: FromIoError>(
    mut r: Box<dyn Read + Send + '_>,
    coord: &StreamCoordinator<E>,
    mut buf: Option<Vec<u8>>,
    mut filled: usize,
    mut reserved: usize,
    mut offset: u64,
    mut on_chunk: impl FnMut(StreamChunk, usize) -> bool,
) -> std::result::Result<(), E> {
    let chunk_bytes = coord.chunk_bytes;
    let mut target = reserved.max(chunk_bytes);
    let mut split = LineSplit::new(coord.lenient);
    let mut eof = false;
    loop {
        let active = match buf.as_mut() {
            Some(b) => {
                if reserved < target {
                    let extra = target - reserved;
                    if !coord.acquire_extra(extra, false) {
                        return Ok(());
                    }
                    reserved = target;
                }
                b
            }
            None => {
                let Some(mut b) = coord.acquire_buffer(chunk_bytes) else {
                    return Ok(());
                };
                b.clear();
                reserved = chunk_bytes;
                target = chunk_bytes;
                filled = 0;
                buf = Some(b);
                buf.as_mut().unwrap()
            }
        };
        while filled < target && !eof {
            if coord.is_cancelled() {
                return Ok(());
            }
            if filled == active.len() {
                let grown = active
                    .len()
                    .saturating_mul(2)
                    .max(BLOCK_START)
                    .max(active.capacity())
                    .min(target);
                if grown > active.capacity() {
                    active.reserve_exact(grown - active.len());
                }
                active.resize(grown, 0);
            }
            let end = filled.saturating_add(INPUT_BUFFER_BYTES).min(active.len());
            match r.read(&mut active[filled..end]) {
                Ok(0) => eof = true,
                Ok(k) => filled += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(E::from_io_error(e)),
            }
        }
        if coord.is_cancelled() {
            return Ok(());
        }
        let cut = match split.find(&active[..filled], eof, coord.record_limit)? {
            _ if eof => filled,
            Some(pos) => pos,
            // a line longer than a chunk: reserve extra budget and read on
            None => {
                let next_target = filled.saturating_add(chunk_bytes);
                let extra = next_target.saturating_sub(reserved);
                if extra > 0 {
                    if !coord.acquire_extra(extra, true) {
                        return Ok(());
                    }
                    reserved = reserved.saturating_add(extra);
                }
                target = next_target;
                continue;
            }
        };
        if eof {
            let mut last = buf.take().unwrap();
            last.truncate(filled);
            if !last.is_empty() {
                let _ = on_chunk(
                    StreamChunk {
                        offset,
                        bytes: last,
                        reserved,
                    },
                    0,
                );
            } else {
                coord.state.lock().reader_bytes = 0;
            }
            return Ok(());
        }
        let carried = filled - cut;
        if carried == 0 {
            let mut ready = buf.take().unwrap();
            ready.truncate(cut);
            let len = ready.len() as u64;
            if !on_chunk(
                StreamChunk {
                    offset,
                    bytes: ready,
                    reserved,
                },
                0,
            ) {
                return Ok(());
            }
            offset += len;
            filled = 0;
            reserved = 0;
            target = chunk_bytes;
        } else {
            let Some(carry) = coord.acquire_carry_buffer(cut, carried) else {
                return Ok(());
            };
            let (mut next, ready_reserved, next_reserved, shrink_ready) = match carry {
                CarryBuffer::Normal {
                    next,
                    next_reserved,
                } => (next, reserved, next_reserved, false),
                CarryBuffer::Split {
                    next,
                    ready_reserved,
                    carry_reserved,
                } => (next, ready_reserved, carry_reserved, true),
            };
            next.clear();
            let init_cap = if next_reserved >= chunk_bytes {
                carried.max(BLOCK_START.min(chunk_bytes))
            } else {
                carried
            };
            if init_cap > next.capacity() {
                next.reserve_exact(init_cap);
            }
            next.extend_from_slice(&active[cut..filled]);
            let mut ready = buf.replace(next).unwrap();
            ready.truncate(cut);
            if shrink_ready {
                ready.shrink_to_fit();
            }
            let len = ready.len() as u64;
            if !on_chunk(
                StreamChunk {
                    offset,
                    bytes: ready,
                    reserved: ready_reserved,
                },
                next_reserved,
            ) {
                return Ok(());
            }
            offset += len;
            filled = carried;
            reserved = next_reserved;
            target = next_reserved.max(chunk_bytes);
        }
    }
}

/// Parse the N-Triples or N-Quads of `src` in blocks of `block` bytes as automatic mode
/// parses a stream, with one parser per block. For tests of the block reader's memory.
#[cfg(any(test, feature = "failpoints"))]
#[doc(hidden)]
pub fn parse_lines_in_blocks<S: QuadSink, F: Fn() -> S + Sync>(
    src: &Source,
    parallelism: usize,
    block: usize,
    make_sink: F,
) -> Result<()> {
    parse_lines_in_blocks_ref(&src.as_source_ref(), parallelism, block, make_sink)
}

#[cfg(any(test, feature = "failpoints"))]
#[doc(hidden)]
pub fn parse_lines_in_blocks_ref<E: FromIoError, S: QuadSink<E>, F: Fn() -> S + Sync>(
    src: &SourceRef<'_>,
    parallelism: usize,
    block: usize,
    make_sink: F,
) -> std::result::Result<(), E> {
    let workers = parallelism.max(1);
    let max_in_flight = workers.saturating_add(1).saturating_mul(block.max(1));
    parse_stream(
        src,
        source_parser(src)?,
        workers,
        block,
        max_in_flight,
        make_sink,
    )
}

/// Parse `src` from memory as [`parse_source`] does in buffered mode, cutting it into pieces
/// of at least `min_chunk` bytes. For tests that need a small document to be cut.
#[cfg(feature = "failpoints")]
#[doc(hidden)]
pub fn parse_source_in_chunks<S: QuadSink, F: Fn() -> S + Sync>(
    src: &Source,
    parallelism: usize,
    min_chunk: usize,
    make_sink: F,
) -> Result<BTreeMap<String, String>> {
    let src = src.as_source_ref();
    parse_slice(
        &src,
        source_parser(&src)?,
        load_bytes::<Error>(&src)?.as_ref(),
        true,
        parallelism,
        min_chunk,
        make_sink,
    )
}

/// Parse a source fully into memory (small inputs: updates, uploads, rule files).
pub fn parse_to_vec(src: &Source) -> Result<(Vec<Quad>, BTreeMap<String, String>)> {
    parse_to_vec_ref(&src.as_source_ref())
}

#[doc(hidden)]
pub fn parse_to_vec_ref<E: FromIoError>(
    src: &SourceRef<'_>,
) -> std::result::Result<(Vec<Quad>, BTreeMap<String, String>), E> {
    struct VecSink<'a>(&'a Mutex<Vec<Quad>>, Vec<Quad>);
    impl<E> QuadSink<E> for VecSink<'_> {
        fn quad(&mut self, q: Quad) -> std::result::Result<(), E> {
            self.1.push(q);
            Ok(())
        }
        fn finish(self) -> std::result::Result<(), E> {
            self.0.lock().extend(self.1);
            Ok(())
        }
    }
    let out = Mutex::new(Vec::new());
    let prefixes = parse_source_ref(src, 1, || VecSink(&out, Vec::new()))?;
    Ok((out.into_inner(), prefixes))
}

/// Well-known prefixes (Jena's `PrefixMapping.Standard` + common vocabularies).
pub fn standard_prefixes() -> BTreeMap<String, String> {
    [
        ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
        ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
        ("owl", "http://www.w3.org/2002/07/owl#"),
        ("xsd", "http://www.w3.org/2001/XMLSchema#"),
        ("dc", "http://purl.org/dc/elements/1.1/"),
        ("dcterms", "http://purl.org/dc/terms/"),
        ("foaf", "http://xmlns.com/foaf/0.1/"),
        ("skos", "http://www.w3.org/2004/02/skos/core#"),
        ("schema", "http://schema.org/"),
        ("sh", "http://www.w3.org/ns/shacl#"),
        ("prov", "http://www.w3.org/ns/prov#"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}

/// The namespaces Sparkles defines or serves itself: its vector functions, history and
/// path search, the agent memory vocabulary, the assembler of the JVM bindings, and
/// Jena's full-text search.
pub const SPARKLES_PREFIXES: [(&str, &str); 6] = [
    ("spk", "urn:x-sparkles:"),
    ("hist", "urn:x-sparkles:history#"),
    ("path", "urn:x-sparkles:path#"),
    ("mem", "urn:x-sparkles:mem:"),
    ("sparkles", "urn:x-sparkles:assembler#"),
    ("text", "http://jena.apache.org/text#"),
];

/// The well-known prefixes of spec C20 §3.1: [`standard_prefixes`] and
/// [`SPARKLES_PREFIXES`]. They are the first layer of a dataset's effective prefixes.
pub fn well_known_prefixes() -> BTreeMap<String, String> {
    let mut m = standard_prefixes();
    m.extend(
        SPARKLES_PREFIXES
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string())),
    );
    m
}

/// A syntax that [`check_data`] reads: one of oxrdfio's, or one of Jena's that
/// [`crate::jena_formats`] reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DataSyntax {
    Rdf(RdfFormat),
    Jena(crate::jena_formats::JenaFormat),
}

impl DataSyntax {
    /// A syntax by Jena's name, in any case: `Turtle`, `TTL`, `N-Triples`, `NT`,
    /// `N-Quads`, `NQ`, `TriG`, `RDF/XML`, `JSON-LD`, `N3`, `RDF/JSON` or `TriX`.
    pub fn from_name(name: &str) -> Option<DataSyntax> {
        use crate::jena_formats::JenaFormat;
        if let Some(f) = crate::syntaxes::by_name(name) {
            return Some(DataSyntax::Rdf(f));
        }
        match name.to_ascii_lowercase().as_str() {
            "rdf/json" | "rdfjson" | "rj" => Some(DataSyntax::Jena(JenaFormat::RdfJson)),
            "trix" => Some(DataSyntax::Jena(JenaFormat::TriX)),
            _ => None,
        }
    }
}

/// A syntax error of RDF data, with its 1-based line and column when the parser gives
/// them.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct DataIssue {
    pub message: String,
    pub line: Option<u64>,
    pub column: Option<u64>,
}

/// The first syntax error of `text` in `syntax`, with relative IRIs resolved against
/// `base`, or `None` when the data parses. Parsing stops at the first error.
pub fn check_data(syntax: DataSyntax, text: &str, base: Option<&str>) -> Option<DataIssue> {
    match syntax {
        DataSyntax::Rdf(f) => {
            if matches!(f, RdfFormat::NTriples | RdfFormat::NQuads) {
                return crate::fast_nt::check_lines_fast(f, text);
            }
            let mut parser = RdfParser::from_format(f);
            if let Some(b) = base {
                parser = parser.with_base_iri(b).ok()?;
            }
            for q in parser.for_slice(text.as_bytes()) {
                if let Err(e) = q {
                    let at = e.location().map(|l| l.start);
                    return Some(DataIssue {
                        message: e.to_string(),
                        line: at.map(|p| p.line + 1),
                        column: at.map(|p| p.column + 1),
                    });
                }
            }
            None
        }
        DataSyntax::Jena(j) => {
            crate::jena_formats::transcode(j, text.as_bytes(), true, std::io::sink())
                .err()
                .map(|e| DataIssue {
                    message: e.to_string(),
                    line: None,
                    column: None,
                })
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn replay_releases_probe_and_preserves_empty_reads() {
        use super::PrefixReader;
        use std::io::{Cursor, Read};
        let mut reader = PrefixReader {
            prefix: Some(Cursor::new(b"head".to_vec())),
            reader: Cursor::new(b"tail"),
        };
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        assert!(reader.prefix.is_some());
        let mut block = [0; 4];
        assert_eq!(reader.read(&mut block).unwrap(), 4);
        assert_eq!(&block, b"head");
        assert!(reader.prefix.is_none());
        assert_eq!(reader.read(&mut block).unwrap(), 4);
        assert_eq!(&block, b"tail");
        assert_eq!(reader.read(&mut block).unwrap(), 0);
    }

    use super::*;

    #[test]
    fn serializers_take_every_valid_prefix() {
        let many = (0..5000).map(|i| (format!("p{i}"), format!("http://p{i}.example/")));
        let bad = [("bad".to_string(), "not an IRI".to_string())];
        for format in [RdfFormat::Turtle, RdfFormat::TriG, RdfFormat::RdfXml] {
            let ser = with_prefixes(
                oxrdfio::RdfSerializer::from_format(format),
                many.clone().chain(bad.clone()),
            );
            let mut w = ser.for_writer(Vec::new());
            let s = oxrdf::NamedNodeRef::new_unchecked("http://p4999.example/s");
            w.serialize_triple(oxrdf::TripleRef::new(s, s, s)).unwrap();
            let out = String::from_utf8(w.finish().unwrap()).unwrap();
            assert!(out.contains("p4999"), "{format}");
            assert!(!out.contains("bad"), "{format}");
        }
        // formats without prefixes are left as they are
        let ser = with_prefixes(
            oxrdfio::RdfSerializer::from_format(RdfFormat::NTriples),
            many,
        );
        assert_eq!(ser.format(), RdfFormat::NTriples);
    }

    struct Collect<'a>(&'a Mutex<Vec<String>>, Vec<String>, &'a Mutex<usize>);
    impl QuadSink for Collect<'_> {
        fn quad(&mut self, q: Quad) -> Result<()> {
            self.1.push(q.to_string());
            Ok(())
        }
        fn finish(self) -> Result<()> {
            *self.2.lock() += 1;
            self.0.lock().extend(self.1);
            Ok(())
        }
    }

    #[test]
    fn parallel_slice_sinks_can_finish_concurrently() {
        struct Sink<'a>(&'a Mutex<usize>, &'a Condvar);
        impl QuadSink for Sink<'_> {
            fn quad(&mut self, _: Quad) -> Result<()> {
                Ok(())
            }

            fn finish(self) -> Result<()> {
                // A sink can yield to another chunk during a cross-pool Rayon
                // install. Require that chunk to be able to finish as well.
                let mut entered = self.0.lock();
                *entered += 1;
                self.1.notify_all();
                self.1
                    .wait_while_for(&mut entered, |n| *n < 2, std::time::Duration::from_secs(10));
                assert_eq!(*entered, 2, "another sink could not enter finish");
                Ok(())
            }
        }

        let mut data = vec![b' '; 2 * PARALLEL_MIN_CHUNK];
        data[PARALLEL_MIN_CHUNK] = b'\n';
        let src = Source::from_bytes(data, RdfFormat::NTriples, None);
        let entered = Mutex::new(0);
        let ready = Condvar::new();
        rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap()
            .install(|| parse_source(&src, 2, || Sink(&entered, &ready)))
            .unwrap();
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut w = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut w, data).unwrap();
        w.finish().unwrap()
    }

    /// The quads, the prefixes and the number of sinks of both entry points for every
    /// combination of syntax, parse mode, codec and kind of data agree.
    #[test]
    fn entry_points_agree_on_every_rung() {
        let ttl = "@prefix e: <http://e/> .\ne:s e:p e:o , e:o2 .\n_:b e:q \"x\" .\n";
        let nt = "<http://e/s> <http://e/p> <http://e/o> .\n_:b <http://e/q> \"x\" .\n";
        let dir = tempfile::tempdir().unwrap();
        let mut sinks_seen = Vec::new();
        for (format, doc, ext) in [
            (RdfFormat::Turtle, ttl, "ttl"),
            (RdfFormat::NTriples, nt, "nt"),
        ] {
            let mut want: Vec<String> = RdfParser::from_format(format)
                .for_slice(doc.as_bytes())
                .map(|q| q.unwrap().to_string())
                .collect();
            want.sort();
            // a blank node's label differs between parses, so compare without them
            let strip = |v: &mut Vec<String>| {
                for q in v.iter_mut() {
                    *q = q
                        .split_whitespace()
                        .filter(|t| !t.starts_with("_:"))
                        .collect();
                }
                v.sort();
            };
            strip(&mut want);
            for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
                for gz in [false, true] {
                    for data in ["bytes", "file", "reader"] {
                        let body = if gz {
                            gzip(doc.as_bytes())
                        } else {
                            doc.as_bytes().to_vec()
                        };
                        let make = || match data {
                            "bytes" => Source::from_bytes(body.clone(), format, None),
                            "file" => {
                                let p = dir.path().join(format!("d{gz}.{ext}"));
                                std::fs::write(&p, &body).unwrap();
                                let mut s = Source::from_path(&p, None).unwrap();
                                s.base = None;
                                s
                            }
                            _ => Source::from_reader(
                                std::io::Cursor::new(body.clone()),
                                format,
                                None,
                            ),
                        };
                        let case = format!("{format} {mode:?} gz={gz} {data}");
                        let mut src = make();
                        src.parse_mode = mode;
                        let (all, finished) = (Mutex::new(Vec::new()), Mutex::new(0));
                        let prefixes =
                            parse_source(&src, 3, || Collect(&all, Vec::new(), &finished)).unwrap();
                        let mut got = all.into_inner();
                        strip(&mut got);
                        assert_eq!(got, want, "{case}");
                        let mut src = make();
                        src.parse_mode = mode;
                        let mut into = Vec::new();
                        let into_prefixes = parse_source_into(&src, |q| {
                            into.push(q.to_string());
                            Ok(())
                        })
                        .unwrap();
                        strip(&mut into);
                        assert_eq!(into, want, "{case}");
                        assert_eq!(into_prefixes, prefixes, "{case}");
                        sinks_seen.push((case, prefixes.len(), finished.into_inner()));
                    }
                }
            }
        }
        // a document this small takes one sink on every rung, and the Turtle document
        // declares one prefix
        for (case, prefixes, sinks) in sinks_seen {
            assert_eq!(prefixes, usize::from(case.starts_with("Turtle")), "{case}");
            assert_eq!(sinks, 1, "{case}");
        }
    }

    #[test]
    fn compressed_line_formats_parse_in_blocks() {
        let mut nt = String::new();
        for i in 0..2000 {
            nt += &format!("<http://e/s{i}> <http://e/p> \"line {i}\\nmore\" .\n");
            nt += &format!("_:b{} <http://e/q> <http://e/o{i}> .\n", i % 7);
        }
        // a line longer than a block, and no line break at the end
        nt += &format!("<http://e/long> <http://e/p> \"{}\" .\n", "x".repeat(5000));
        nt += "<http://e/last> <http://e/p> <http://e/o> .";
        let mut want: Vec<String> = RdfParser::from_format(RdfFormat::NTriples)
            .for_slice(nt.as_bytes())
            .map(|q| q.unwrap().to_string())
            .collect();
        want.sort();
        assert_eq!(want.len(), 4002);
        let src = Source::from_bytes(gzip(nt.as_bytes()), RdfFormat::NTriples, None);
        for (chunk_bytes, max_in_flight, threads) in
            [(300, 1200, 3), (1 << 20, 2 << 20, 4), (64, 128, 1)]
        {
            let (out, finished) = (Mutex::new(Vec::new()), Mutex::new(0));
            let parser = RdfParser::from_format(RdfFormat::NTriples);
            parse_stream(
                &src.as_source_ref(),
                parser,
                threads,
                chunk_bytes,
                max_in_flight,
                || Collect(&out, Vec::new(), &finished),
            )
            .unwrap();
            let mut got = out.into_inner();
            got.sort();
            assert_eq!(got, want, "chunk {chunk_bytes}");
            // one sink per parallel slot, kept across chunks
            assert!(*finished.lock() <= threads);
        }
        // the public entry point takes the same path, and reports parse errors
        let (out, finished) = (Mutex::new(Vec::new()), Mutex::new(0));
        parse_source(&src, 4, || Collect(&out, Vec::new(), &finished)).unwrap();
        assert_eq!(out.into_inner().len(), 4002);
        let bad = Source::from_bytes(
            gzip(b"<http://e/s> <http://e/p> .\n"),
            RdfFormat::NTriples,
            None,
        );
        let (out, finished) = (Mutex::new(Vec::new()), Mutex::new(0));
        let e = parse_source(&bad, 4, || Collect(&out, Vec::new(), &finished)).unwrap_err();
        assert!(e.to_string().contains("offset 0"), "{e}");
    }

    #[test]
    fn lenient_sources_take_invalid_iris() {
        let nt = "<http://e/s> <http://e/p> <http://e/a\u{fffd}b> .\n";
        for compressed in [false, true] {
            let data = if compressed {
                gzip(nt.as_bytes())
            } else {
                nt.as_bytes().to_vec()
            };
            let mut src = Source::from_bytes(data, RdfFormat::NTriples, None);
            let (out, finished) = (Mutex::new(Vec::new()), Mutex::new(0));
            assert!(parse_source(&src, 2, || Collect(&out, Vec::new(), &finished)).is_err());
            src.lenient = true;
            let (out, finished) = (Mutex::new(Vec::new()), Mutex::new(0));
            parse_source(&src, 2, || Collect(&out, Vec::new(), &finished)).unwrap();
            assert_eq!(
                out.into_inner(),
                ["<http://e/s> <http://e/p> <http://e/a\u{fffd}b>"]
            );
        }
    }
    /// A stream that hands out `data` in pieces of at most `piece` bytes, then fails with
    /// `fail` if there is one.
    struct Trickle {
        data: Vec<u8>,
        pos: usize,
        piece: usize,
        fail: Option<std::io::ErrorKind>,
    }

    impl Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.piece).min(self.data.len() - self.pos);
            if n == 0
                && !buf.is_empty()
                && let Some(kind) = self.fail
            {
                return Err(std::io::Error::new(kind, "the stream broke"));
            }
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    fn trickle(data: Vec<u8>) -> Trickle {
        Trickle {
            data,
            pos: 0,
            piece: 1000,
            fail: None,
        }
    }

    fn collect_reader(src: &Source, threads: usize) -> Result<(Vec<String>, usize)> {
        let (out, finished) = (Mutex::new(Vec::new()), Mutex::new(0));
        parse_source(src, threads, || Collect(&out, Vec::new(), &finished))?;
        let mut got = out.into_inner();
        got.sort();
        Ok((got, finished.into_inner()))
    }

    #[test]
    fn split_escapes_and_decoded_limits_agree_across_source_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("limit.nt");
        let document = b"<urn:s> <urn:p> \"a\\u0062c\" .\r\n";
        std::fs::write(&path, document).unwrap();
        let expected = vec!["<urn:s> <urn:p> \"abc\""];
        // Input limits count decoded bytes, including CRLF. A reader may
        // split an escape anywhere and a mapped file can reject before parsing.
        for mode in [ParseMode::Streaming, ParseMode::Buffered, ParseMode::Auto] {
            for kind in ["bytes", "reader", "gzip", "file"] {
                for fits in [true, false] {
                    let mut src = match kind {
                        "file" => Source::from_path(&path, None).unwrap(),
                        "reader" => {
                            let mut stream = trickle(document.to_vec());
                            stream.piece = 1;
                            Source::from_reader(stream, RdfFormat::NTriples, None)
                        }
                        "gzip" => Source::from_reader(
                            Cursor::new(gzip(document)),
                            RdfFormat::NTriples,
                            None,
                        ),
                        _ => Source::from_bytes(document.to_vec(), RdfFormat::NTriples, None),
                    };
                    src.parse_mode = mode;
                    src.max_decompressed = Some(document.len() as u64 - u64::from(!fits));
                    let got = collect_reader(&src, 3);
                    if fits {
                        assert_eq!(got.unwrap().0, expected, "{mode:?} {kind}");
                    } else {
                        assert!(
                            matches!(got, Err(Error::DecompressedBytesExceeded { .. })),
                            "{mode:?} {kind}: {got:?}"
                        );
                    }
                }
            }
        }
        let json = br#"{"urn:s":{"urn:p":[{"type":"literal","value":"abc"}]}}"#;
        for threads in [1, 3] {
            let src = Source::from_bytes(json.to_vec(), JenaFormat::RdfJson, None);
            assert_eq!(collect_reader(&src, threads).unwrap().0, expected);
        }
    }

    #[test]
    fn reader_and_slice_report_the_same_excess_triple_depth() {
        let depth = crate::nesting::MAX_TRIPLE_TERMS + 1;
        let data = format!(
            "<urn:s> <urn:p> {}<urn:o>{} .",
            "<<( <urn:s> <urn:p> ".repeat(depth),
            " )>>".repeat(depth)
        );
        let mut stream = trickle(data.as_bytes().to_vec());
        stream.piece = 1;
        let format = RdfFormat::NTriples;
        let expected = crate::nesting::check(format, data.as_bytes(), "depth.nt").unwrap_err();
        let err = parse_rdf_reader(stream, format, None, "depth.nt", |_| Ok(())).unwrap_err();
        assert_eq!(err.to_string(), expected.to_string());
    }

    #[test]
    fn auto_buffers_large_trig_and_lenient_turtle_tokens_below_cutoff() {
        for format in [RdfFormat::TriG, RdfFormat::Turtle] {
            let mut data = b"<urn:s> <urn:p> \"".to_vec();
            data.resize(data.len() + (16 << 20) + 1, b'x');
            data.extend_from_slice(b"\" .\n");
            let mut src = Source::from_reader(Cursor::new(data), format, None);
            src.lenient = format == RdfFormat::Turtle;
            let (quads, _) = collect_reader(&src, 4).unwrap();
            assert_eq!(quads.len(), 1);
            assert!(quads[0].len() > 16 << 20);
        }
    }

    #[test]
    fn bulk_xml_with_a_long_prolog_is_parsed_whole() {
        for (padding, sinks) in [(0, 2), (2 << 20, 1), (4 << 20, 1)] {
            let mut data = b"<!--".to_vec();
            data.resize(data.len() + padding, b'x');
            data.extend_from_slice(br#"--><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:e="urn:e:">"#);
            for _ in 0..4 {
                data.extend_from_slice(br#"<rdf:Description rdf:about="urn:s"><e:p>v</e:p><!--"#);
                data.resize(data.len() + (1 << 20), b'x');
                data.extend_from_slice(b"--></rdf:Description>");
            }
            data.extend_from_slice(b"</rdf:RDF>");
            let src = Source::from_bytes(data, RdfFormat::RdfXml, None);
            let (rows, finished) = collect_reader(&src, 2).unwrap();
            assert_eq!(rows.len(), 4);
            assert_eq!(finished, sinks, "padding {padding}");
        }
    }

    #[test]
    fn reader_sources_parse_once_in_every_mode() {
        let mut nt = String::new();
        for i in 0..3000 {
            nt += &format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n");
        }
        let mut want: Vec<String> = RdfParser::from_format(RdfFormat::NTriples)
            .for_slice(nt.as_bytes())
            .map(|q| q.unwrap().to_string())
            .collect();
        want.sort();
        let turtle = format!("@prefix e: <http://e/> .\n{nt}");
        for (format, data) in [
            (RdfFormat::NTriples, nt.as_bytes().to_vec()),
            (RdfFormat::NTriples, gzip(nt.as_bytes())),
            (RdfFormat::NQuads, nt.as_bytes().to_vec()),
            (RdfFormat::Turtle, turtle.as_bytes().to_vec()),
            (RdfFormat::Turtle, gzip(turtle.as_bytes())),
        ] {
            for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
                for allowance in [None, Some(0), Some(100)] {
                    let mut src = Source::from_reader(trickle(data.clone()), format, None);
                    src.parse_mode = mode;
                    src.auto_buffer_bytes = allowance;
                    let (got, _) = collect_reader(&src, 4).unwrap();
                    assert_eq!(got, want, "{format} {mode:?} {allowance:?}");
                    // the stream was taken: a second parse is refused
                    let again = collect_reader(&src, 4).unwrap_err();
                    assert!(again.to_string().contains("only once"), "{again}");
                }
            }
        }
        // the transaction path takes the stream too
        let src = Source::from_reader(trickle(gzip(nt.as_bytes())), RdfFormat::NTriples, None);
        let mut n = 0;
        parse_source_into(&src, |_| {
            n += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 3000);
    }

    // Two tests waiting for a second sink at once could occupy both workers.
    // Take this lock on the test thread before dispatching any chunks.
    static OVERLAP_TEST: Mutex<()> = Mutex::new(());

    #[derive(Default)]
    struct StreamSinks {
        started: Mutex<usize>,
        second: Condvar,
        finished: Mutex<Vec<Vec<String>>>,
    }

    struct StreamSink<'a>(&'a StreamSinks, Vec<String>);

    impl QuadSink for StreamSink<'_> {
        fn quad(&mut self, q: Quad) -> Result<()> {
            let Self(sinks, batch) = self;
            if batch.is_empty() {
                let parallel = rayon::current_num_threads() > 1;
                assert_eq!(rayon::current_thread_index().is_some(), parallel);
                let mut started = sinks.started.lock();
                *started += 1;
                // Hold the first sink in use until a different sink parses a quad.
                // A serialized parser must fail promptly instead of hanging the suite.
                if *started == 2 {
                    sinks.second.notify_one();
                } else if parallel && *started == 1 {
                    sinks.second.wait_while_for(
                        &mut started,
                        |n| *n < 2,
                        std::time::Duration::from_secs(10),
                    );
                    if *started < 2 {
                        return Err(Error::invalid("no second stream sink parsed a quad"));
                    }
                }
            }
            batch.push(q.to_string());
            Ok(())
        }

        fn finish(self) -> Result<()> {
            self.0.finished.lock().push(self.1);
            Ok(())
        }
    }

    impl StreamSinks {
        fn into_batches(self) -> Vec<Vec<String>> {
            let batches = self.finished.into_inner();
            assert!(batches.iter().all(|batch| !batch.is_empty()));
            assert_eq!(batches.len(), self.started.into_inner());
            if rayon::current_num_threads() > 1 {
                assert!((2..=4).contains(&batches.len()), "{} sinks", batches.len());
            } else {
                assert_eq!(batches.len(), 1);
            }
            batches
        }
    }

    #[test]
    fn a_line_based_reader_source_is_parsed_in_parallel_blocks() {
        let _guard = OVERLAP_TEST.lock();
        let line = "<http://e/s> <http://e/p> \"a literal of some length to fill a block\" .\n";
        let lines = 2 * STREAM_CHUNK_BYTES / line.len() + 1000;
        let src = Source::from_reader(
            trickle(line.repeat(lines).into_bytes()),
            RdfFormat::NTriples,
            None,
        );
        let sinks = StreamSinks::default();
        parse_source(&src, 4, || StreamSink(&sinks, Vec::new())).unwrap();
        assert_eq!(
            sinks.into_batches().iter().map(Vec::len).sum::<usize>(),
            lines
        );
    }

    #[test]
    fn streams_that_share_workers_use_one_sink_per_slot() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counted<'a> {
            live: &'a AtomicUsize,
            quads: &'a AtomicUsize,
        }
        impl QuadSink for Counted<'_> {
            fn quad(&mut self, q: Quad) -> Result<()> {
                self.quads.fetch_add(1, Ordering::Relaxed);
                match q.predicate.as_str() {
                    "http://e/panic" => panic!("in a sink"),
                    _ => Ok(()),
                }
            }
            fn finish(self) -> Result<()> {
                Ok(())
            }
        }
        impl Drop for Counted<'_> {
            fn drop(&mut self) {
                self.live.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let line = "<http://e/s> <http://e/p> \"some literal\" .\n";
        let lines = 5 * STREAM_CHUNK_BYTES / line.len();
        let good = line.repeat(lines);
        let small = line.repeat(3);
        let broken = format!("{good}broken\n");
        let panics = format!("{good}<http://e/s> <http://e/panic> <http://e/o> .\n");
        let workers = LineWorkers::new(2);
        let (live, most, quads) = Default::default();
        let (live, most, quads): (&AtomicUsize, &AtomicUsize, &AtomicUsize) =
            (&live, &most, &quads);
        let parse = |data: &str| {
            let src = Source::from_reader(
                std::io::Cursor::new(data.as_bytes().to_vec()),
                RdfFormat::NTriples,
                None,
            );
            parse_line_stream_with_prefix_ref::<Error, _, _>(
                &src.as_source_ref(),
                4,
                |r| r,
                None,
                Some(&workers),
                || {
                    most.fetch_max(live.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    Counted { live, quads }
                },
            )
        };
        std::thread::scope(|s| {
            for data in [&good, &small, &good] {
                s.spawn(|| parse(data).unwrap());
            }
        });
        assert_eq!(quads.load(Ordering::Relaxed), 2 * lines + 3);
        // Errors and panics free their slots too.
        std::thread::scope(|s| {
            let failed = s.spawn(|| parse(&broken));
            let panicked = s.spawn(|| parse(&panics));
            assert!(failed.join().unwrap().is_err());
            assert!(!matches!(panicked.join(), Ok(Ok(_))));
        });
        assert!(most.load(Ordering::SeqCst) <= 2);
        assert_eq!(live.load(Ordering::SeqCst), 0);
        assert_eq!(*workers.free.lock(), 2);
    }

    #[test]
    fn block_reading_starts_small_and_obeys_shared_in_flight_cap() {
        use std::sync::mpsc::{TryRecvError, channel};
        use std::time::Duration;
        // a tiny stream fills a small buffer, not a whole chunk
        let src = Source::from_reader(
            trickle(b"<http://e/s> <http://e/p> <http://e/o> .\n".to_vec()),
            RdfFormat::NTriples,
            None,
        );
        let coord = StreamCoordinator::<Error>::new(256 << 20, 512 << 20, 1, 0);
        let src_ref = src.as_source_ref();
        let r = open_stream_reader::<Error>(&src_ref, Codec::None).unwrap();
        let mut emitted = Vec::new();
        read_and_dispatch_chunks(r, &coord, None, 0, 0, 0, |chunk, new_reader| {
            let ok = coord.acquire_worker_slot_and_transfer(chunk.reserved, new_reader);
            if ok {
                emitted.push(chunk);
            }
            ok
        })
        .unwrap();
        assert_eq!(emitted.len(), 1);
        let first = emitted.pop().unwrap();
        assert!(
            first.bytes.capacity() <= BLOCK_START,
            "{}",
            first.bytes.capacity()
        );
        coord.release_chunk(first.bytes, first.reserved);

        // a parser that holds a chunk at the shared byte cap stalls the reader until
        // bytes are released
        let line = b"<http://e/s> <http://e/p> \"some literal\" .\n";
        let data = line.repeat(64 * 1024 / line.len() * 10);
        let src = Source::from_bytes(data, RdfFormat::NTriples, None);
        let chunk_bytes = 64 << 10;
        let max_in_flight = 2 * chunk_bytes;
        let coord = StreamCoordinator::<Error>::new(chunk_bytes, max_in_flight, 4, 0);
        let src_ref = src.as_source_ref();
        let r = open_stream_reader::<Error>(&src_ref, Codec::None).unwrap();
        let (tx, rx) = channel::<StreamChunk>();
        std::thread::scope(|scope| {
            let coord_ref = &coord;
            scope.spawn(move || {
                read_and_dispatch_chunks(r, coord_ref, None, 0, 0, 0, |chunk, new_reader| {
                    if !coord_ref.acquire_worker_slot_and_transfer(chunk.reserved, new_reader) {
                        return false;
                    }
                    tx.send(chunk).is_ok()
                })
                .unwrap();
                drop(tx);
            });
            let held = rx.recv().unwrap();
            std::thread::sleep(Duration::from_millis(150));
            assert!(
                matches!(rx.try_recv(), Err(TryRecvError::Empty)),
                "reader dispatched a second chunk while in-flight budget was full"
            );
            {
                let state = coord.state.lock();
                assert!(
                    state.reader_bytes + state.worker_bytes <= max_in_flight,
                    "in-flight bytes {} exceeded cap {max_in_flight}",
                    state.reader_bytes + state.worker_bytes
                );
            }
            coord.release_chunk(held.bytes, held.reserved);
            let mut chunks = 1;
            for c in rx {
                chunks += 1;
                coord.release_chunk(c.bytes, c.reserved);
            }
            assert!(chunks >= 4, "{chunks}");
        });
    }

    #[test]
    fn parallel_stream_matches_serial_with_crlf_comments_blank_lines_and_cross_chunk_bnodes() {
        // Build mixed CRLF/LF N-Triples and N-Quads documents with comments, blank lines,
        // escaped newlines, oversized lines, and shared blank node labels across many chunks.
        let mut nt = String::new();
        let mut nq = String::new();
        nt.push_str("# leading comment\r\n\r\n   \t  \n");
        nq.push_str("# leading nquads comment\r\n\n");
        for i in 0..4000 {
            let eol = if i % 2 == 0 { "\r\n" } else { "\n" };
            let b = format!("_:shared{}", i % 11);
            let b2 = format!("_:other{}", i % 5);
            if i % 50 == 0 {
                nt.push_str(&format!("# mid-stream comment {i}{eol}{eol}"));
                nq.push_str(&format!("# mid-stream comment {i}{eol}  \t{eol}"));
            }
            nt.push_str(&format!(
                "{b} <http://e/p{}> \"val {i}\\nline2\" .{eol}",
                i % 3
            ));
            nt.push_str(&format!("<http://e/s{i}> <http://e/link> {b} .{eol}"));
            let graph = match i % 3 {
                0 => String::new(),
                1 => format!(" <http://e/g{}>", i % 4),
                _ => format!(" {b2}"),
            };
            nq.push_str(&format!(
                "{b} <http://e/p{}> \"val {i}\\r\\n\" {graph} .{eol}",
                i % 3
            ));
        }
        // Oversized single line larger than chunk_bytes AND max_in_flight, followed by a
        // final line with no trailing newline.
        let huge_lit = "x".repeat(32_000);
        nt.push_str(&format!("_:shared0 <http://e/huge> \"{huge_lit}\" .\r\n"));
        nt.push_str("_:shared0 <http://e/end> <http://e/ok> .");
        nq.push_str(&format!(
            "_:shared0 <http://e/huge> \"{huge_lit}\" _:other0 .\r\n"
        ));
        nq.push_str("_:shared0 <http://e/end> <http://e/ok> <http://e/g0> .");

        for (format, doc) in [(RdfFormat::NTriples, nt), (RdfFormat::NQuads, nq)] {
            // Serial reference using ParseMode::Streaming.
            let mut serial_src = Source::from_bytes(gzip(doc.as_bytes()), format, None);
            serial_src.parse_mode = ParseMode::Streaming;
            let (serial_out, serial_finished) = (Mutex::new(Vec::new()), Mutex::new(0));
            parse_source(&serial_src, 1, || {
                Collect(&serial_out, Vec::new(), &serial_finished)
            })
            .unwrap();
            let mut want = serial_out.into_inner();
            want.sort();

            // Small chunks spread blank node labels across chunk boundaries.
            for compressed in [true, false] {
                let bytes = if compressed {
                    gzip(doc.as_bytes())
                } else {
                    doc.as_bytes().to_vec()
                };
                // Trickle with odd piece size (137 bytes) so read boundaries fall mid-CRLF.
                let mut reader = trickle(bytes);
                reader.piece = 137;
                let src = Source::from_reader(reader, format, None);
                let parser = source_parser(&src.as_source_ref()).unwrap();
                let _guard = OVERLAP_TEST.lock();
                let sinks = StreamSinks::default();
                parse_stream(&src.as_source_ref(), parser, 4, 2048, 8192, || {
                    StreamSink(&sinks, Vec::new())
                })
                .unwrap();
                let mut got: Vec<_> = sinks.into_batches().into_iter().flatten().collect();
                got.sort();
                assert_eq!(got, want, "{format} compressed={compressed}");
            }
        }
    }

    #[test]
    fn parallel_stream_shuts_down_cleanly_on_mid_stream_parse_error_and_sink_cancel() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        // 1. Mid-stream syntax error stops workers cleanly, does not call finish(), and
        //    stops reading before draining the huge tail of the stream.
        let mut nt = String::new();
        for i in 0..2000 {
            nt.push_str(&format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"));
        }
        let bad_offset = nt.len();
        nt.push_str("<http://e/bad> <http://e/missing_object> .\n");
        for i in 2000..40_000 {
            nt.push_str(&format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"));
        }
        struct CountingReader {
            data: Vec<u8>,
            pos: usize,
            read_bytes: Arc<AtomicUsize>,
        }
        impl Read for CountingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(4096).min(self.data.len() - self.pos);
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                self.read_bytes.fetch_add(n, Ordering::Relaxed);
                Ok(n)
            }
        }
        struct NoFinishOnError<'a>(&'a AtomicBool);
        impl QuadSink for NoFinishOnError<'_> {
            fn quad(&mut self, _: Quad) -> Result<()> {
                Ok(())
            }
            fn finish(self) -> Result<()> {
                self.0.store(true, Ordering::SeqCst);
                Ok(())
            }
        }

        let read_bytes = Arc::new(AtomicUsize::new(0));
        let finish_called = AtomicBool::new(false);
        let src = Source::from_reader(
            CountingReader {
                data: nt.clone().into_bytes(),
                pos: 0,
                read_bytes: Arc::clone(&read_bytes),
            },
            RdfFormat::NTriples,
            None,
        );
        let parser = source_parser(&src.as_source_ref()).unwrap();
        let err = parse_stream(&src.as_source_ref(), parser, 4, 4096, 16_384, || {
            NoFinishOnError(&finish_called)
        })
        .unwrap_err();
        assert!(matches!(err, Error::RdfParse(_)), "{err:?}");
        assert!(
            err.to_string().contains("offset "),
            "expected decompressed offset in error: {err}"
        );
        assert!(
            !finish_called.load(Ordering::SeqCst),
            "sink.finish() must not run after a parse error"
        );
        assert!(
            read_bytes.load(Ordering::Relaxed) < nt.len(),
            "reader drained entire {} bytes despite parse error at {bad_offset}",
            nt.len()
        );

        // 2. Sink error mid-stream cancels reader immediately without deadlock or finish().
        let read_bytes2 = Arc::new(AtomicUsize::new(0));
        let finish_called2 = AtomicBool::new(false);
        let seen = AtomicUsize::new(0);
        struct FailAfter<'a>(&'a AtomicUsize, &'a AtomicBool);
        impl QuadSink for FailAfter<'_> {
            fn quad(&mut self, _: Quad) -> Result<()> {
                if self.0.fetch_add(1, Ordering::Relaxed) >= 50 {
                    return Err(Error::Cancelled);
                }
                Ok(())
            }
            fn finish(self) -> Result<()> {
                self.1.store(true, Ordering::SeqCst);
                Ok(())
            }
        }
        let valid_nt = "<http://e/s> <http://e/p> \"payload\" .\n".repeat(40_000);
        let src2 = Source::from_reader(
            CountingReader {
                data: valid_nt.clone().into_bytes(),
                pos: 0,
                read_bytes: Arc::clone(&read_bytes2),
            },
            RdfFormat::NTriples,
            None,
        );
        let parser2 = source_parser(&src2.as_source_ref()).unwrap();
        let err2 = parse_stream(&src2.as_source_ref(), parser2, 4, 4096, 16_384, || {
            FailAfter(&seen, &finish_called2)
        })
        .unwrap_err();
        assert!(matches!(err2, Error::Cancelled), "{err2:?}");
        assert!(
            !finish_called2.load(Ordering::SeqCst),
            "sink.finish() must not run after sink cancellation"
        );
        assert!(
            read_bytes2.load(Ordering::Relaxed) < valid_nt.len() / 2,
            "reader kept reading ({} of {} bytes) after sink cancelled",
            read_bytes2.load(Ordering::Relaxed),
            valid_nt.len()
        );
    }

    #[test]
    fn long_lines_search_only_new_bytes_in_each_stream_loop() {
        let run = || {
            let chunk = 128;
            let prefix = "<http://e/s> <http://e/p> \"";
            let literal = "x".repeat(128 * chunk - prefix.len() - 4);
            // End the first refill on CR. The next one starts with LF and
            // carries part of another long line into the next chunk.
            let line = format!("{prefix}{literal}\" .");
            let doc = format!("{line}\r\n{line}\r{line}");
            let mut reader = trickle(doc.as_bytes().to_vec());
            reader.piece = 7;
            let src = Source::from_reader(reader, RdfFormat::NTriples, None);
            let src = src.as_source_ref();
            let (out, finished) = (Mutex::new(Vec::new()), Mutex::new(0));
            SPLIT_SEARCH_BYTES.with(|n| n.set(0));
            parse_stream(
                &src,
                source_parser(&src).unwrap(),
                2,
                chunk,
                4 * chunk,
                || Collect(&out, Vec::new(), &finished),
            )
            .unwrap();
            assert_eq!(out.into_inner().len(), 3);
            let searched = SPLIT_SEARCH_BYTES.with(|n| n.get());
            assert!(
                searched <= doc.len() + 2 * chunk,
                "{searched} bytes searched"
            );
        };
        run();
        rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap()
            .install(run);
    }

    #[test]
    fn lenient_split_counts_lexical_records_across_reads_and_at_eof() {
        fn exceeded(max: usize, actual: usize) -> (usize, usize) {
            (max, actual)
        }
        let row = b"<urn:s#x\n> <urn:p> <<( <urn:s> <urn:p> \"a\\\"\nb\r#c\" )>> .";
        let mut bytes = row.to_vec();
        bytes.extend_from_slice(b"\r\n# \"<ignored>\n");
        bytes.extend_from_slice(row);
        // Exercise every seam, including an escape and the CRLF pair.
        for seam in 0..=bytes.len() {
            let mut split = LineSplit::new(true);
            let limit: Option<RecordLimit<_>> = Some((row.len(), exceeded));
            let cut = split
                .find(&bytes[..seam], false, limit)
                .unwrap()
                .unwrap_or(0);
            let last = bytes.len() - row.len();
            assert!([0, row.len() + 2, last].contains(&cut));
            let next = split.find(&bytes[cut..], true, limit).unwrap().unwrap_or(0);
            assert_eq!(cut + next, last);
        }
        for tail in [b"\n".as_slice(), b"\r", b""] {
            let mut split = LineSplit::new(true);
            let limit: Option<RecordLimit<_>> = Some((row.len() - 1, exceeded));
            assert_eq!(split.find(&row[..row.len() - 1], false, limit), Ok(None));
            let mut full = row.to_vec();
            full.extend_from_slice(tail);
            assert_eq!(
                split.find(&full, true, limit),
                Err((row.len() - 1, row.len()))
            );
        }
    }

    #[test]
    fn find_line_split_handles_lf_crlf_and_bare_cr() {
        let find_line_split =
            |buf: &[u8]| LineSplit::default().find::<()>(buf, false, None).unwrap();
        assert_eq!(find_line_split(b""), None);
        assert_eq!(find_line_split(b"no-eol"), None);
        assert_eq!(find_line_split(b"a\nb\n"), Some(4));
        assert_eq!(find_line_split(b"a\r\nb\r\n"), Some(6));
        // Trailing `\r` may start a `\r\n` pair: fall back to the earlier EOL.
        assert_eq!(find_line_split(b"a\r\nb\r"), Some(3));
        assert_eq!(find_line_split(b"a\rb\r"), Some(2));
        assert_eq!(find_line_split(b"a\r\r"), Some(2));
        // Bare `\r` followed by another byte already in the buffer splits immediately.
        assert_eq!(find_line_split(b"a\rb"), Some(2));
        // Single line ending on `\r` with no earlier EOL waits for next byte or EOF.
        assert_eq!(find_line_split(b"abc\r"), None);
        assert_eq!(find_line_split(b"\r"), None);
        assert_eq!(find_line_split(b"\r\r"), Some(1));
    }

    #[test]
    fn cr_only_line_streams_split_across_chunks_without_buffering_to_eof() {
        let mut nt = String::new();
        for i in 0..2000 {
            nt.push_str(&format!("_:b{} <http://e/p> \"cr-{i}\" .\r", i % 9));
        }
        assert!(!nt.contains('\n'));
        let mut serial_src = Source::from_bytes(gzip(nt.as_bytes()), RdfFormat::NTriples, None);
        serial_src.parse_mode = ParseMode::Streaming;
        let (serial_out, serial_fin) = (Mutex::new(Vec::new()), Mutex::new(0));
        parse_source(&serial_src, 1, || {
            Collect(&serial_out, Vec::new(), &serial_fin)
        })
        .unwrap();
        let mut want = serial_out.into_inner();
        want.sort();

        // Confirm chunks actually split mid-stream rather than buffering to EOF.
        let coord = StreamCoordinator::<Error>::new(512, 2048, 4, 0);
        let src_ref_owner = Source::from_bytes(nt.clone().into_bytes(), RdfFormat::NTriples, None);
        let src_ref = src_ref_owner.as_source_ref();
        let r = open_stream_reader::<Error>(&src_ref, Codec::None).unwrap();
        let mut chunk_count = 0usize;
        read_and_dispatch_chunks(r, &coord, None, 0, 0, 0, |c, new_reader| {
            if !coord.acquire_worker_slot_and_transfer(c.reserved, new_reader) {
                return false;
            }
            chunk_count += 1;
            coord.release_chunk(c.bytes, c.reserved);
            true
        })
        .unwrap();
        assert!(
            chunk_count > 10,
            "CR-only stream buffered instead of splitting: {chunk_count} chunks"
        );

        let src = Source::from_bytes(gzip(nt.as_bytes()), RdfFormat::NTriples, None);
        let (out, finished) = (Mutex::new(Vec::new()), Mutex::new(0));
        let parser = source_parser(&src.as_source_ref()).unwrap();
        parse_stream(&src.as_source_ref(), parser, 4, 1024, 4096, || {
            Collect(&out, Vec::new(), &finished)
        })
        .unwrap();
        let mut got = out.into_inner();
        got.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn lenient_stream_with_raw_newline_in_literal_parses_identically_to_serial() {
        // Lenient oxttl accepts raw LF/CR inside quoted string literals; splitting
        // statelessly on `\n` would break these across chunk boundaries.
        let mut nt = String::new();
        for i in 0..500 {
            nt.push_str(&format!(
                "<http://e/s{i}> <http://e/p> \"line {i} part 1\nline {i} part 2\rpart 3\" .\n"
            ));
        }
        let gz = gzip(nt.as_bytes());
        let mut serial_src = Source::from_bytes(gz.clone(), RdfFormat::NTriples, None);
        serial_src.lenient = true;
        serial_src.parse_mode = ParseMode::Streaming;
        let (serial_out, serial_fin) = (Mutex::new(Vec::new()), Mutex::new(0));
        parse_source(&serial_src, 1, || {
            Collect(&serial_out, Vec::new(), &serial_fin)
        })
        .unwrap();
        let mut want = serial_out.into_inner();
        want.sort();
        assert_eq!(want.len(), 500);

        // Auto mode (compressed) + direct parse_stream + plain slice path must all match.
        let mut auto_src = Source::from_bytes(gz, RdfFormat::NTriples, None);
        auto_src.lenient = true;
        let (out, fin) = (Mutex::new(Vec::new()), Mutex::new(0));
        parse_source(&auto_src, 4, || Collect(&out, Vec::new(), &fin)).unwrap();
        let mut got = out.into_inner();
        got.sort();
        assert_eq!(got, want);

        let mut direct_src =
            Source::from_reader(trickle(nt.clone().into_bytes()), RdfFormat::NTriples, None);
        direct_src.lenient = true;
        let (out2, fin2) = (Mutex::new(Vec::new()), Mutex::new(0));
        let parser = source_parser(&direct_src.as_source_ref()).unwrap();
        parse_stream(&direct_src.as_source_ref(), parser, 4, 256, 512, || {
            Collect(&out2, Vec::new(), &fin2)
        })
        .unwrap();
        let mut got2 = out2.into_inner();
        got2.sort();
        assert_eq!(got2, want);
    }

    #[test]
    fn parallel_stream_inside_single_thread_rayon_pool_does_not_deadlock() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut nt = String::new();
        for i in 0..2000 {
            nt.push_str(&format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"));
        }
        let gz = gzip(nt.as_bytes());

        struct RayonSink<'a>(&'a AtomicUsize);
        impl QuadSink for RayonSink<'_> {
            fn quad(&mut self, _: Quad) -> Result<()> {
                let n = self.0.fetch_add(1, Ordering::Relaxed);
                if n.is_multiple_of(64) {
                    // Mimic `Builder::write_batch` submitting parallel Rayon work from a sink.
                    let (a, b) = rayon::join(|| 1usize, || 2usize);
                    assert_eq!(a + b, 3);
                }
                Ok(())
            }
            fn finish(self) -> Result<()> {
                let (a, b) = rayon::join(|| 3usize, || 4usize);
                assert_eq!(a + b, 7);
                Ok(())
            }
        }

        // Single-thread Rayon pool: calling parse_stream with workers > 1 must not deadlock.
        let pool1 = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let count1 = AtomicUsize::new(0);
        pool1.install(|| {
            let src = Source::from_bytes(gz.clone(), RdfFormat::NTriples, None);
            let parser = source_parser(&src.as_source_ref()).unwrap();
            parse_stream(&src.as_source_ref(), parser, 4, 2048, 8192, || {
                RayonSink(&count1)
            })
            .unwrap();
        });
        assert_eq!(count1.load(Ordering::Relaxed), 2000);

        // Two concurrent loads saturating a 2-thread Rayon pool must also complete cleanly.
        let pool2 = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let count_a = AtomicUsize::new(0);
        let count_b = AtomicUsize::new(0);
        pool2.install(|| {
            rayon::join(
                || {
                    let src = Source::from_bytes(gz.clone(), RdfFormat::NTriples, None);
                    let parser = source_parser(&src.as_source_ref()).unwrap();
                    parse_stream(&src.as_source_ref(), parser, 4, 2048, 8192, || {
                        RayonSink(&count_a)
                    })
                    .unwrap();
                },
                || {
                    let src = Source::from_bytes(gz.clone(), RdfFormat::NTriples, None);
                    let parser = source_parser(&src.as_source_ref()).unwrap();
                    parse_stream(&src.as_source_ref(), parser, 4, 2048, 8192, || {
                        RayonSink(&count_b)
                    })
                    .unwrap();
                },
            );
        });
        assert_eq!(count_a.load(Ordering::Relaxed), 2000);
        assert_eq!(count_b.load(Ordering::Relaxed), 2000);

        // Non-Rayon caller with sink actively triggering Rayon work-stealing (`yield_now`
        // + `rayon::join`): sibling chunk tasks must never park on a Condvar or deadlock.
        struct StealingRayonSink<'a>(&'a AtomicUsize);
        impl QuadSink for StealingRayonSink<'_> {
            fn quad(&mut self, _: Quad) -> Result<()> {
                let n = self.0.fetch_add(1, Ordering::Relaxed);
                if n.is_multiple_of(32) {
                    let (a, b) = rayon::join(
                        || {
                            let _ = rayon::yield_now();
                            1usize
                        },
                        || {
                            let _ = rayon::yield_now();
                            2usize
                        },
                    );
                    assert_eq!(a + b, 3);
                }
                Ok(())
            }
            fn finish(self) -> Result<()> {
                Ok(())
            }
        }
        let stolen_count = AtomicUsize::new(0);
        let src_steal = Source::from_bytes(gz, RdfFormat::NTriples, None);
        let parser_steal = source_parser(&src_steal.as_source_ref()).unwrap();
        parse_stream(
            &src_steal.as_source_ref(),
            parser_steal,
            4,
            1024,
            4096,
            || StealingRayonSink(&stolen_count),
        )
        .unwrap();
        assert_eq!(stolen_count.load(Ordering::Relaxed), 2000);

        // Inline fallback also handles an oversized line + carry-over followed by normal
        // lines cleanly without retaining the oversized buffer.
        let mut oversized_doc = format!("<http://e/big> <http://e/p> \"{}\" .\n", "z".repeat(8000));
        for i in 0..200 {
            oversized_doc.push_str(&format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"));
        }
        let oversized_gz = gzip(oversized_doc.as_bytes());
        let inline_count = AtomicUsize::new(0);
        pool1.install(|| {
            let src = Source::from_bytes(oversized_gz, RdfFormat::NTriples, None);
            let parser = source_parser(&src.as_source_ref()).unwrap();
            parse_stream(&src.as_source_ref(), parser, 4, 1024, 4096, || {
                RayonSink(&inline_count)
            })
            .unwrap();
        });
        assert_eq!(inline_count.load(Ordering::Relaxed), 201);
    }

    #[test]
    fn oversized_chunk_carryover_waits_for_worker_before_expanding_next_chunk() {
        use std::sync::mpsc::{TryRecvError, channel};
        use std::time::Duration;

        // 1. Line of 2000 bytes + 48-byte carry against `chunk_bytes = 1024`,
        //    `max_in_flight = 2048`: every line fits under `max_in_flight`, so
        //    `reader_bytes + worker_bytes` must NEVER exceed 2048 (never 2096).
        let line_2000 = format!("<http://e/m> <http://e/p> \"{}\" .\n", "a".repeat(1969));
        assert_eq!(line_2000.len(), 2000);
        let mut cap_doc = line_2000;
        for i in 0..80 {
            cap_doc.push_str(&format!("<http://e/s{i:03}> <http://e/p> \"v{i:03}\" .\n"));
        }
        let chunk_bytes = 1024;
        let max_in_flight = 2048;
        let cap_coord = StreamCoordinator::<Error>::new(chunk_bytes, max_in_flight, 2, 0);
        let cap_src = Source::from_bytes(cap_doc.into_bytes(), RdfFormat::NTriples, None);
        let cap_ref = cap_src.as_source_ref();
        let cap_r = open_stream_reader::<Error>(&cap_ref, Codec::None).unwrap();
        read_and_dispatch_chunks(cap_r, &cap_coord, None, 0, 0, 0, |c, new_reader| {
            if !cap_coord.acquire_worker_slot_and_transfer(c.reserved, new_reader) {
                return false;
            }
            {
                let state = cap_coord.state.lock();
                assert!(
                    state.reader_bytes + state.worker_bytes <= max_in_flight,
                    "carry-over exceeded cap: {} + {} > {max_in_flight}",
                    state.reader_bytes,
                    state.worker_bytes
                );
            }
            cap_coord.release_chunk(c.bytes, c.reserved);
            true
        })
        .unwrap();

        // 2. First line is > max_in_flight (3000 bytes vs cap 2048, chunk 1024), followed
        //    by normal lines so the first chunk has a non-empty carry-over.
        let mut data = format!("<http://e/big> <http://e/p> \"{}\" .\n", "x".repeat(3000));
        for i in 0..200 {
            data.push_str(&format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"));
        }
        let coord = StreamCoordinator::<Error>::new(chunk_bytes, max_in_flight, 2, 0);
        let src = Source::from_bytes(data.into_bytes(), RdfFormat::NTriples, None);
        let src_ref = src.as_source_ref();
        let r = open_stream_reader::<Error>(&src_ref, Codec::None).unwrap();
        let (tx, rx) = channel::<StreamChunk>();

        std::thread::scope(|scope| {
            let coord_ref = &coord;
            scope.spawn(move || {
                read_and_dispatch_chunks(r, coord_ref, None, 0, 0, 0, |c, new_reader| {
                    if !coord_ref.acquire_worker_slot_and_transfer(c.reserved, new_reader) {
                        return false;
                    }
                    tx.send(c).is_ok()
                })
                .unwrap();
                drop(tx);
            });
            let big = rx.recv().unwrap();
            assert!(big.bytes.len() > 3000);
            std::thread::sleep(Duration::from_millis(120));
            assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
            {
                let state = coord.state.lock();
                // While the oversized chunk is held by the worker, the reader must NOT
                // expand the carry-over buffer to a full `chunk_bytes` or dispatch chunk 2.
                assert!(
                    state.reader_bytes < chunk_bytes,
                    "reader reserved {} >= chunk_bytes {chunk_bytes} while oversized chunk was held",
                    state.reader_bytes
                );
            }
            coord.release_chunk(big.bytes, big.reserved);
            // Oversized buffer must be dropped, not recycled into `spare`.
            assert!(coord.state.lock().spare.is_empty());

            // Subsequent normal chunks must strictly stay within `max_in_flight`.
            for c in rx {
                {
                    let state = coord.state.lock();
                    assert!(
                        state.reader_bytes + state.worker_bytes <= max_in_flight,
                        "normal chunks exceeded cap: {} + {} > {max_in_flight}",
                        state.reader_bytes,
                        state.worker_bytes
                    );
                }
                coord.release_chunk(c.bytes, c.reserved);
            }
        });
    }

    #[test]
    fn worker_failure_sets_cancelled_before_waking_reader_and_panics_do_not_strand_reader() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc::channel;
        use std::time::Duration;

        // 1. Reader blocked at byte cap must observe `cancelled == true` on wake from
        //    `fail_and_release`, issuing zero further reads.
        let chunk_bytes = 512;
        let max_in_flight = 1024;
        let coord = StreamCoordinator::<Error>::new(chunk_bytes, max_in_flight, 2, 0);
        let reads_after_fail = Arc::new(AtomicUsize::new(0));
        let failed_flag = Arc::new(AtomicBool::new(false));

        struct WatchingReader {
            line: Vec<u8>,
            pos: usize,
            failed: Arc<AtomicBool>,
            reads_after_fail: Arc<AtomicUsize>,
        }
        impl Read for WatchingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.failed.load(Ordering::SeqCst) {
                    self.reads_after_fail.fetch_add(1, Ordering::SeqCst);
                }
                let mut written = 0;
                while written < buf.len() {
                    let take = (buf.len() - written).min(self.line.len() - self.pos);
                    buf[written..written + take]
                        .copy_from_slice(&self.line[self.pos..self.pos + take]);
                    written += take;
                    self.pos = (self.pos + take) % self.line.len();
                }
                Ok(written)
            }
        }

        let watcher = WatchingReader {
            line: b"<http://e/s> <http://e/p> \"repeat\" .\n".to_vec(),
            pos: 0,
            failed: Arc::clone(&failed_flag),
            reads_after_fail: Arc::clone(&reads_after_fail),
        };
        let (tx, rx) = channel::<StreamChunk>();
        std::thread::scope(|scope| {
            let coord_ref = &coord;
            scope.spawn(move || {
                read_and_dispatch_chunks(
                    Box::new(watcher),
                    coord_ref,
                    None,
                    0,
                    0,
                    0,
                    |c, new_reader| {
                        if !coord_ref.acquire_worker_slot_and_transfer(c.reserved, new_reader) {
                            return false;
                        }
                        tx.send(c).is_ok()
                    },
                )
                .unwrap();
                drop(tx);
            });
            let c0 = rx.recv().unwrap();
            // Let reader fill buffer 2 and block waiting for budget on `reader_cv`.
            std::thread::sleep(Duration::from_millis(80));
            failed_flag.store(true, Ordering::SeqCst);
            coord.fail_and_release(Error::Cancelled, c0.bytes, c0.reserved);
        });
        assert_eq!(
            reads_after_fail.load(Ordering::SeqCst),
            0,
            "reader performed reads after fail_and_release"
        );

        // 2. A panicking sink/worker must cancel the coordinator and exit promptly even
        //    against an infinite stream (no stranded reader thread).
        struct InfiniteNt {
            line: Vec<u8>,
            pos: usize,
        }
        impl Read for InfiniteNt {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let mut written = 0;
                while written < buf.len() {
                    let take = (buf.len() - written).min(self.line.len() - self.pos);
                    buf[written..written + take]
                        .copy_from_slice(&self.line[self.pos..self.pos + take]);
                    written += take;
                    self.pos = (self.pos + take) % self.line.len();
                }
                Ok(written)
            }
        }
        struct PanicSink;
        impl QuadSink for PanicSink {
            fn quad(&mut self, _: Quad) -> Result<()> {
                panic!("simulated worker panic");
            }
            fn finish(self) -> Result<()> {
                Ok(())
            }
        }
        let inf = Source::from_reader(
            InfiniteNt {
                line: b"<http://e/s> <http://e/p> \"inf\" .\n".to_vec(),
                pos: 0,
            },
            RdfFormat::NTriples,
            None,
        );
        let parser = source_parser(&inf.as_source_ref()).unwrap();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = parse_stream(&inf.as_source_ref(), parser, 4, 1024, 4096, || PanicSink);
        }));
        assert!(panicked.is_err(), "expected worker panic to propagate");

        // 3. Panicking inside `make_sink` (before parsing starts) must also cancel the
        //    reader thread cleanly without hanging.
        let inf2 = Source::from_reader(
            InfiniteNt {
                line: b"<http://e/s> <http://e/p> \"inf2\" .\n".to_vec(),
                pos: 0,
            },
            RdfFormat::NTriples,
            None,
        );
        let parser2 = source_parser(&inf2.as_source_ref()).unwrap();
        let panicked2 = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = parse_stream(
                &inf2.as_source_ref(),
                parser2,
                4,
                1024,
                4096,
                || -> PanicSink {
                    panic!("simulated make_sink panic");
                },
            );
        }));
        assert!(panicked2.is_err(), "expected make_sink panic to propagate");
    }

    #[test]
    fn a_buffered_stream_past_its_allowance_is_parsed_from_a_temporary_file() {
        let mut nt = String::new();
        for i in 0..2000 {
            nt += &format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n");
        }
        for format in [RdfFormat::NTriples, RdfFormat::Turtle, RdfFormat::RdfXml] {
            let data = if format == RdfFormat::RdfXml {
                let (quads, _) = parse_to_vec(&Source::from_bytes(
                    nt.clone().into_bytes(),
                    RdfFormat::NTriples,
                    None,
                ))
                .unwrap();
                let mut w = oxrdfio::RdfSerializer::from_format(format).for_writer(Vec::new());
                for q in &quads {
                    w.serialize_triple(oxrdf::TripleRef::new(&q.subject, &q.predicate, &q.object))
                        .unwrap();
                }
                w.finish().unwrap()
            } else {
                nt.clone().into_bytes()
            };
            for allowance in [Some(100), Some(1 << 30), Some(usize::MAX)] {
                let mut src = Source::from_reader(trickle(gzip(&data)), format, None);
                src.parse_mode = ParseMode::Buffered;
                src.auto_buffer_bytes = allowance;
                let (got, _) = collect_reader(&src, 4).unwrap();
                assert_eq!(got.len(), 2000, "{format} {allowance:?}");
            }
        }
    }

    #[test]
    fn a_reader_source_keeps_the_error_of_its_stream() {
        let nt = b"<http://e/s> <http://e/p> <http://e/o> .\n".repeat(100);
        for format in [RdfFormat::NTriples, RdfFormat::Turtle, RdfFormat::RdfXml] {
            let mut stream = trickle(nt.clone());
            stream.fail = Some(std::io::ErrorKind::ConnectionReset);
            let src = Source::from_reader(stream, format, None);
            match collect_reader(&src, 2) {
                Err(Error::Io(e)) => {
                    assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset, "{format}")
                }
                other => panic!("{format}: {other:?}"),
            }
        }
        // an engine error inside the stream's error comes out as itself
        struct Cancelled;
        impl Read for Cancelled {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other(Error::Cancelled))
            }
        }
        let src = Source::from_reader(Cancelled, RdfFormat::NTriples, None);
        assert!(matches!(collect_reader(&src, 2), Err(Error::Cancelled)));
    }

    fn probe_quad(i: u64) -> Quad {
        let n = |s: &str| NamedNode::new(format!("http://e/{s}")).unwrap();
        Quad::new(n(&format!("s{i}")), n("p"), n("o"), GraphName::DefaultGraph)
    }

    /// A sink that runs `on_quad` for each quad.
    struct Probe<F>(F);

    impl<F: FnMut() -> Result<()> + Send> QuadSink for Probe<F> {
        fn quad(&mut self, _: Quad) -> Result<()> {
            (self.0)()
        }
        fn finish(self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failing_sink_stops_the_decoder_at_once() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let emitted = AtomicU64::new(0);
        let total = 2_000_000;
        let result = pipe_quads(
            4,
            || Probe(|| Err(Error::Unsupported("sink failed".into()))),
            |emit| {
                for i in 0..total {
                    emitted.fetch_add(1, Ordering::Relaxed);
                    emit(probe_quad(i), 100)?;
                }
                Ok(())
            },
        );
        assert!(
            matches!(&result, Err(Error::Unsupported(m)) if m == "sink failed"),
            "{result:?}"
        );
        // the channel and the batches under way hold at most a few dozen thousand quads
        let n = emitted.load(Ordering::Relaxed);
        assert!(n < 200_000, "the decoder went on to {n} of {total} quads");
    }

    #[test]
    fn batches_in_flight_are_bounded_by_bytes() {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        let (emitted, release, stalled) =
            (AtomicU64::new(0), AtomicBool::new(false), AtomicU64::new(0));
        let workers = 2u64;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                // wait until the decoder has stopped for want of room
                let (mut last, mut steady) = (u64::MAX, 0);
                while steady < 6 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    let now = emitted.load(Ordering::Relaxed);
                    steady = if now == last { steady + 1 } else { 0 };
                    last = now;
                }
                stalled.store(last, Ordering::Relaxed);
                release.store(true, Ordering::Relaxed);
            });
            pipe_quads(
                workers as usize,
                || {
                    Probe(|| {
                        while !release.load(Ordering::Relaxed) {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Ok(())
                    })
                },
                |emit| {
                    // quads of 1 MiB each, which a count of 4096 quads would batch into 4 GiB
                    for i in 0..100 {
                        emitted.fetch_add(1, Ordering::Relaxed);
                        emit(probe_quad(i), JENA_BATCH_BYTES)?;
                    }
                    Ok(())
                },
            )
            .unwrap();
        });
        // the channel, a batch in each sink and the one being filled
        let held = stalled.load(Ordering::Relaxed);
        assert!(held <= 3 * workers + 2, "{held} quads of 1 MiB were held");
    }

    // item 1743: the RDF/XML reader (vendor/oxrdfxml) writes `rdf:parseType="Literal"`
    // content as its exclusive canonical form from the events it reads (RDF/XML 2004
    // §7.2.17), on every loader path. Comments, processing instructions and character
    // references are kept, a literal line break is normalized, and a namespace declared on
    // the literal's own element is written once. An `rdf:datatype` literal keeps its
    // lexical form (§7.2.16), as Turtle and N-Triples keep theirs.
    #[test]
    fn rdf_xml_parse_type_literal_content_is_canonical_on_every_path() {
        use sparkles_ontology::xml_literal::lexical;
        let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
        let xhtml = "http://www.w3.org/1999/xhtml";
        let doc = format!(
            "<?xml version=\"1.0\"?>\n\
             <!DOCTYPE rdf:RDF [<!ENTITY rdf \"{rdf}\">]>\n\
             <rdf:RDF xmlns:rdf=\"{rdf}\" xmlns:ex=\"http://example.org/\" xmlns:h=\"{xhtml}\">\n\
               <rdf:Description rdf:about=\"http://example.org/s\">\n\
                 <ex:img rdf:parseType=\"Literal\"><h:img  title='Venn' src=\"vn.png\"\n\
                   alt=\"Venn diagram\"/> &#x61; <h:b>x</h:b></ex:img>\n\
                 <ex:kept rdf:parseType=\"Literal\"><a><!--keep--><?pi  data?>&#xD;\r\n<![CDATA[<&>]]></a></ex:kept>\n\
                 <ex:local rdf:parseType=\"Literal\"><p:a xmlns:p=\"urn:p\" p:y=\"2\" x=\"1\"><p:b/></p:a></ex:local>\n\
                 <ex:default rdf:parseType=\"Literal\"><a xmlns=\"urn:d\"><b xmlns=\"\"/></a></ex:default>\n\
                 <ex:typed rdf:datatype=\"&rdf;XMLLiteral\">&lt;a/&gt;</ex:typed>\n\
               </rdf:Description>\n\
             </rdf:RDF>\n"
        );
        let xml = |p: &str, v: &str| {
            let l = oxrdf::Literal::new_typed_literal(v, oxrdf::vocab::rdf::XML_LITERAL);
            format!("<http://example.org/s> <http://example.org/{p}> {l}")
        };
        let canonical = [
            (
                "img",
                format!(
                    "<h:img xmlns:h=\"{xhtml}\" alt=\"Venn diagram\" src=\"vn.png\" \
                     title=\"Venn\"></h:img> a <h:b xmlns:h=\"{xhtml}\">x</h:b>"
                ),
            ),
            (
                "kept",
                "<a><!--keep--><?pi data?>&#xD;\n&lt;&amp;&gt;</a>".to_owned(),
            ),
            (
                "local",
                "<p:a xmlns:p=\"urn:p\" x=\"1\" p:y=\"2\"><p:b></p:b></p:a>".to_owned(),
            ),
            (
                "default",
                "<a xmlns=\"urn:d\"><b xmlns=\"\"></b></a>".to_owned(),
            ),
        ];
        for (_, form) in &canonical {
            assert!(lexical(form), "{form:?}");
        }
        assert!(!lexical("<a/>"));
        let mut want: Vec<String> = canonical.iter().map(|(p, v)| xml(p, v)).collect();
        want.push(xml("typed", "<a/>"));
        want.sort();
        let sorted = |quads: Vec<Quad>| {
            let mut got: Vec<String> = quads.iter().map(ToString::to_string).collect();
            got.sort();
            got
        };
        for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
            let mut src = Source::from_bytes(doc.clone().into_bytes(), RdfFormat::RdfXml, None);
            src.parse_mode = mode;
            let (quads, _) = parse_to_vec(&src).unwrap();
            assert_eq!(sorted(quads), want, "{mode:?}");
            let mut src =
                Source::from_reader(trickle(doc.clone().into_bytes()), RdfFormat::RdfXml, None);
            src.parse_mode = mode;
            let (got, _) = collect_reader(&src, 2).unwrap();
            assert_eq!(got, want, "{mode:?}");
        }
        let src = Source::from_bytes(doc.clone().into_bytes(), RdfFormat::RdfXml, None);
        let (triples, _) = parse_triples(&src, 4).unwrap();
        let mut got: Vec<String> = triples.iter().map(ToString::to_string).collect();
        got.sort();
        assert_eq!(got, want);
        let mut quads = Vec::new();
        parse_rdf_reader(doc.as_bytes(), RdfFormat::RdfXml, None, "doc", |q| {
            quads.push(q);
            Ok(())
        })
        .unwrap();
        assert_eq!(sorted(quads), want);
        // the explicit spelling in Turtle and N-Triples is the same term as in RDF/XML
        let typed = format!(
            "<http://example.org/s> <http://example.org/typed> \"<a/>\"^^<{rdf}XMLLiteral> ."
        );
        for format in [RdfFormat::Turtle, RdfFormat::NTriples] {
            let src = Source::from_bytes(typed.clone().into_bytes(), format, None);
            let (quads, _) = parse_to_vec(&src).unwrap();
            assert_eq!(sorted(quads), [xml("typed", "<a/>")], "{format:?}");
        }
    }

    // where canonicalization fails, on a relative namespace URI (Canonical XML 1.0 §2.1)
    // or past the size bound of four times the content plus 1,024 bytes, the literal keeps
    // the spelling the upstream reader writes, which is outside the lexical space
    #[test]
    fn rdf_xml_literal_content_without_a_canonical_form_keeps_its_spelling() {
        use sparkles_ontology::xml_literal::lexical;
        let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
        let long = format!("urn:{}", "n".repeat(200));
        let doc = format!(
            "<rdf:RDF xmlns:rdf=\"{rdf}\" xmlns:ex=\"http://example.org/\" xmlns:p=\"{long}\">\n\
               <rdf:Description rdf:about=\"http://example.org/s\">\n\
                 <ex:rel rdf:parseType=\"Literal\"><q:a xmlns:q=\"relative\"/></ex:rel>\n\
                 <ex:big rdf:parseType=\"Literal\"><x>{}</x></ex:big>\n\
               </rdf:Description>\n\
             </rdf:RDF>\n",
            "<p:b/>".repeat(100)
        );
        let (quads, _) = parse_to_vec(&Source::from_bytes(
            doc.into_bytes(),
            RdfFormat::RdfXml,
            None,
        ))
        .unwrap();
        assert_eq!(quads.len(), 2);
        for q in quads {
            let oxrdf::Term::Literal(l) = &q.object else {
                panic!("a literal");
            };
            let v = l.value();
            assert!(!lexical(v), "{v:?}");
            if q.predicate.as_str().ends_with("rel") {
                assert!(v.starts_with("<q:a xmlns:q=\"relative\""), "{v:?}");
                assert_eq!(v.matches("xmlns:q=").count(), 1, "{v:?}");
            } else {
                // the declarations in scope are written once, on the top element
                assert!(v.starts_with("<x xmlns:"), "{v:?}");
                assert_eq!(v.matches(&long).count(), 1, "{v:?}");
                assert_eq!(v.matches("<p:b>").count(), 100, "{v:?}");
            }
        }
    }

    #[test]
    fn on_read_counts_the_stored_bytes_of_each_path() {
        use std::sync::atomic::{AtomicU64, Ordering};
        struct Discard;
        impl QuadSink for Discard {
            fn quad(&mut self, _: Quad) -> Result<()> {
                Ok(())
            }
            fn finish(self) -> Result<()> {
                Ok(())
            }
        }
        // Enough rows for a report in the middle of each chunk, and enough bytes for two.
        let text = "<urn:some-subject> <urn:some-predicate> \"a value with some text\" .\n"
            .repeat(300_000)
            .into_bytes();
        assert!(text.len() > 2 * PARALLEL_MIN_CHUNK);
        for format in [RdfFormat::NTriples, RdfFormat::Turtle, RdfFormat::TriG] {
            for (stream, threads) in [(false, 1), (false, 2), (true, 2)] {
                let src = if stream {
                    Source::from_reader(Cursor::new(text.clone()), format, None)
                } else {
                    Source::from_bytes(text.clone(), format, None)
                };
                let (bytes, calls) = (AtomicU64::new(0), AtomicU64::new(0));
                let on_read = |n: u64| {
                    bytes.fetch_add(n, Ordering::Relaxed);
                    calls.fetch_add(1, Ordering::Relaxed);
                };
                let mut input = src.as_source_ref();
                input.on_read = Some(&on_read);
                parse_source_ref::<Error, _, _>(&input, threads, || Discard).unwrap();
                let what = format!("{format:?} stream={stream} threads={threads}");
                assert_eq!(bytes.load(Ordering::Relaxed), text.len() as u64, "{what}");
                assert!(calls.load(Ordering::Relaxed) > 2, "{what}");
            }
        }
    }

    /// Hands out one byte at a time.
    fn drip(data: Vec<u8>) -> Trickle {
        Trickle {
            piece: 1,
            ..trickle(data)
        }
    }

    #[test]
    fn a_reader_reports_short_reads_in_batches() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let len = 2 * METER_BYTES + 5;
        let (bytes, calls) = (AtomicU64::new(0), AtomicU64::new(0));
        let on_read = |n: u64| {
            bytes.fetch_add(n, Ordering::Relaxed);
            calls.fetch_add(1, Ordering::Relaxed);
        };
        let mut reader = Metered {
            inner: drip(vec![0; len as usize]),
            on_read: &on_read,
            pending: 0,
        };
        std::io::copy(&mut reader, &mut std::io::sink()).unwrap();
        assert_eq!(bytes.load(Ordering::Relaxed), len);
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        // A reader dropped before its end reports what it has read.
        drop(reader);
        let mut reader = Metered {
            inner: &[0u8; 100][..],
            on_read: &on_read,
            pending: 0,
        };
        reader.read_exact(&mut [0; 7]).unwrap();
        drop(reader);
        assert_eq!(bytes.load(Ordering::Relaxed), len + 7);
    }

    #[test]
    fn a_stream_meter_counts_compressed_bytes_and_those_read_ahead() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let mut gz = Vec::new();
        let mut w = Codec::Gzip.writer(&mut gz, None, 1).unwrap();
        std::io::Write::write_all(&mut w, &vec![b'a'; 1 << 20]).unwrap();
        w.finish().unwrap();
        let len = gz.len() as u64;
        let reader = ReaderSource::new(drip(gz));
        assert!(!reader.metered());
        reader.read_ahead::<Error>(4, &|| Ok(())).unwrap();
        let (bytes, calls) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (b, c) = (bytes.clone(), calls.clone());
        reader.meter(Arc::new(move |n| {
            b.fetch_add(n, Ordering::Relaxed);
            c.fetch_add(1, Ordering::Relaxed);
        }));
        assert!(reader.metered());
        reader
            .decode_with_check(Codec::Gzip, None, Arc::new(|| Ok(())))
            .unwrap();
        let mut decoded = reader.take().unwrap();
        assert_eq!(
            std::io::copy(&mut decoded, &mut std::io::sink()).unwrap(),
            1 << 20
        );
        drop(decoded);
        assert_eq!(bytes.load(Ordering::Relaxed), len);
        assert!(calls.load(Ordering::Relaxed) <= len / METER_BYTES + 2);
    }

    #[test]
    fn a_meter_can_use_its_source_while_the_stream_is_read_ahead() {
        use std::sync::atomic::{AtomicU64, Ordering};
        const LEN: usize = 1 << 20;
        // A deadlock leaves the thread behind, and the test fails instead of hanging.
        let (send, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for decoded in [false, true] {
                let stream = trickle(vec![b' '; LEN]);
                let src = Arc::new(if decoded {
                    Source::from_decoded_reader(stream, RdfFormat::Turtle, None)
                } else {
                    Source::from_reader(stream, RdfFormat::Turtle, None)
                });
                let SourceData::Reader(reader) = &src.data else {
                    panic!("a reader");
                };
                let (bytes, calls) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
                let (b, c, observed) = (bytes.clone(), calls.clone(), Arc::downgrade(&src));
                reader.meter(Arc::new(move |n| {
                    let src = observed.upgrade().unwrap();
                    assert_eq!(src.codec().unwrap(), Codec::None);
                    let SourceData::Reader(reader) = &src.data else {
                        panic!("a reader");
                    };
                    assert!(reader.metered());
                    b.fetch_add(n, Ordering::Relaxed);
                    c.fetch_add(1, Ordering::Relaxed);
                }));
                reader
                    .decode_with_check(Codec::None, None, Arc::new(|| Ok(())))
                    .unwrap();
                let half = LEN / 2;
                assert_eq!(reader.read_ahead::<Error>(half, &|| Ok(())).unwrap(), half);
                // The reports come while the stream is read ahead, not only at its end.
                assert!(calls.load(Ordering::Relaxed) > 1);
                let seen = bytes.load(Ordering::Relaxed);
                assert!(seen > 0 && seen <= half as u64, "{seen}");
                let mut rest = reader.take().unwrap();
                let read = std::io::copy(&mut rest, &mut std::io::sink()).unwrap();
                drop(rest);
                assert_eq!(read, LEN as u64);
                assert_eq!(bytes.load(Ordering::Relaxed), LEN as u64);
            }
            send.send(()).unwrap();
        });
        done.recv_timeout(std::time::Duration::from_secs(60))
            .expect("the meter runs without a lock of its source");
    }

    #[test]
    fn a_meter_reports_its_whole_length_however_wrong_the_estimate() {
        use std::sync::atomic::{AtomicU64, Ordering};
        for (sample, len) in [("a\n", 10), ("no line end at all", 1 << 30), ("", 0)] {
            let bytes = AtomicU64::new(0);
            let on_read = |n: u64| {
                bytes.fetch_add(n, Ordering::Relaxed);
            };
            let mut meter = SliceMeter::new(Some(&on_read), sample.as_bytes(), len);
            for _ in 0..3 * METER_QUADS {
                meter.quad();
            }
            assert!(bytes.load(Ordering::Relaxed) <= len as u64);
            meter.finish();
            assert_eq!(bytes.load(Ordering::Relaxed), len as u64);
        }
    }
}
