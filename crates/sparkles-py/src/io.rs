//! RDF formats, inputs and outputs: `RdfFormat`, `parse`, `serialize`, and the sources
//! and sinks that `Dataset.load` and `Dataset.dump` share with them.
//!
//! Besides oxrdfio's syntaxes, `RdfFormat` names Jena's TriX, RDF Thrift, RDF Protobuf
//! and RDF/JSON ([`sparkles::jena_formats`]). An input in one of them is read by the
//! engine's reader on a thread of its own as it streams, and `parse` takes the N-Quads
//! it writes through a pipe. `Dataset.load` hands the path, the bytes or the file object
//! to the loader, which reads these syntaxes as it reads the others. A file object is a
//! [`SourceData::Reader`] that the loader reads once as it arrives, with no temporary
//! copy. An output is written by the engine's writer.

use crate::errors::{EngineResult, invalid};
use crate::export;
use crate::results::PyQuadIterator;
use crate::terms::{PyQuad, PyTriple};
use oxrdf::{GraphName, GraphNameRef, NamedNode, Quad, QuadRef, TripleRef};
use oxrdfio::{JsonLdProfileSet, RdfFormat, RdfSerializer};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};
use sparkles::codec::Codec;
use sparkles::io::{RdfSyntax, Source, SourceData};
use sparkles::jena_formats::{JenaFormat, RdfWriter};
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ----------------------------------------------------------------------- formats ----

/// A syntax: one of oxrdfio's, or one of Jena's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fmt {
    Rdf(RdfFormat),
    Jena(JenaFormat),
}

impl From<Fmt> for RdfSyntax {
    fn from(f: Fmt) -> RdfSyntax {
        match f {
            Fmt::Rdf(f) => RdfSyntax::Rdf(f),
            Fmt::Jena(j) => RdfSyntax::Jena(j),
        }
    }
}

impl Fmt {
    pub fn name(self) -> &'static str {
        match self {
            Fmt::Rdf(f) => f.name(),
            Fmt::Jena(j) => j.name(),
        }
    }

    pub fn supports_datasets(self) -> bool {
        match self {
            Fmt::Rdf(f) => f.supports_datasets(),
            Fmt::Jena(j) => j.quads(),
        }
    }

    /// The format of a file path, past a compression extension.
    pub fn of_path(p: &Path) -> Option<Fmt> {
        JenaFormat::from_path(p)
            .map(Fmt::Jena)
            .or_else(|| sparkles::io::format_for_path(p).map(|(f, _)| Fmt::Rdf(f)))
    }
}

/// The format where only oxrdfio's syntaxes are read (shapes, schemas).
pub fn rdf_only(f: Option<Fmt>, what: &str) -> PyResult<Option<RdfFormat>> {
    match f {
        None => Ok(None),
        Some(Fmt::Rdf(f)) => Ok(Some(f)),
        Some(Fmt::Jena(j)) => Err(PyValueError::new_err(format!(
            "{what} are not read in {}",
            j.name()
        ))),
    }
}

/// An RDF serialization format.
#[pyclass(
    frozen,
    eq,
    hash,
    module = "sparkles",
    name = "RdfFormat",
    skip_from_py_object
)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PyRdfFormat {
    pub inner: Fmt,
}

impl Hash for PyRdfFormat {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.inner.name().hash(h)
    }
}

const JSON_LD: RdfFormat = RdfFormat::JsonLd {
    profile: JsonLdProfileSet::empty(),
};

#[pymethods]
impl PyRdfFormat {
    #[classattr]
    const TURTLE: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Rdf(RdfFormat::Turtle),
    };
    #[classattr]
    const N_TRIPLES: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Rdf(RdfFormat::NTriples),
    };
    #[classattr]
    const N_QUADS: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Rdf(RdfFormat::NQuads),
    };
    #[classattr]
    const TRIG: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Rdf(RdfFormat::TriG),
    };
    #[classattr]
    const N3: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Rdf(RdfFormat::N3),
    };
    #[classattr]
    const RDF_XML: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Rdf(RdfFormat::RdfXml),
    };
    #[classattr]
    const JSON_LD: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Rdf(JSON_LD),
    };
    #[classattr]
    const TRIX: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Jena(JenaFormat::TriX),
    };
    #[classattr]
    const RDF_THRIFT: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Jena(JenaFormat::Thrift),
    };
    #[classattr]
    const RDF_PROTOBUF: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Jena(JenaFormat::Protobuf),
    };
    #[classattr]
    const RDF_JSON: PyRdfFormat = PyRdfFormat {
        inner: Fmt::Jena(JenaFormat::RdfJson),
    };

    #[getter]
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    #[getter]
    fn media_type(&self) -> &'static str {
        match self.inner {
            Fmt::Rdf(f) => f.media_type(),
            Fmt::Jena(j) => j.media_type(),
        }
    }

    #[getter]
    fn file_extension(&self) -> &'static str {
        match self.inner {
            Fmt::Rdf(f) => f.file_extension(),
            Fmt::Jena(j) => j.file_extension(),
        }
    }

    /// The IRI of the format's specification.
    #[getter]
    fn iri(&self) -> &'static str {
        match self.inner {
            Fmt::Rdf(f) => f.iri(),
            Fmt::Jena(JenaFormat::TriX) => "http://www.w3.org/2004/03/trix/",
            Fmt::Jena(JenaFormat::RdfJson) => "https://www.w3.org/TR/rdf-json/",
            Fmt::Jena(_) => "https://jena.apache.org/documentation/io/rdf-binary.html",
        }
    }

    #[getter]
    fn supports_datasets(&self) -> bool {
        self.inner.supports_datasets()
    }

    /// The format of a file extension such as `ttl` or `.nq`, or `None`.
    #[staticmethod]
    fn from_extension(extension: &str) -> Option<PyRdfFormat> {
        let ext = extension.trim_start_matches('.');
        Fmt::of_path(Path::new(&format!("x.{ext}"))).map(|inner| PyRdfFormat { inner })
    }

    /// The format of a media type such as `text/turtle`, or `None`.
    #[staticmethod]
    fn from_media_type(media_type: &str) -> Option<PyRdfFormat> {
        sparkles::io::format_for_media_type(media_type)
            .map(Fmt::Rdf)
            .or_else(|| JenaFormat::from_media_type(media_type).map(Fmt::Jena))
            .map(|inner| PyRdfFormat { inner })
    }

    fn __str__(&self) -> &'static str {
        self.inner.name()
    }

    fn __repr__(&self) -> String {
        let attr = match self.inner {
            Fmt::Rdf(RdfFormat::Turtle) => "TURTLE",
            Fmt::Rdf(RdfFormat::NTriples) => "N_TRIPLES",
            Fmt::Rdf(RdfFormat::NQuads) => "N_QUADS",
            Fmt::Rdf(RdfFormat::TriG) => "TRIG",
            Fmt::Rdf(RdfFormat::N3) => "N3",
            Fmt::Rdf(RdfFormat::RdfXml) => "RDF_XML",
            Fmt::Rdf(_) => "JSON_LD",
            Fmt::Jena(JenaFormat::TriX) => "TRIX",
            Fmt::Jena(JenaFormat::Thrift) => "RDF_THRIFT",
            Fmt::Jena(JenaFormat::Protobuf) => "RDF_PROTOBUF",
            Fmt::Jena(JenaFormat::RdfJson) => "RDF_JSON",
        };
        format!("RdfFormat.{attr}")
    }
}

/// A `format` argument: an `RdfFormat`, or a name, extension or media type.
pub fn format_from_py(ob: Option<&Bound<'_, PyAny>>) -> PyResult<Option<Fmt>> {
    let Some(ob) = ob.filter(|o| !o.is_none()) else {
        return Ok(None);
    };
    if let Ok(f) = ob.cast::<PyRdfFormat>() {
        return Ok(Some(f.get().inner));
    }
    let Ok(s) = ob.cast::<PyString>() else {
        return Err(PyTypeError::new_err("format must be an RdfFormat or a str"));
    };
    let s = s.to_str()?;
    let found = sparkles::sparql::results::rdf_format_from_name(s)
        .or_else(|| sparkles::io::format_for_media_type(s))
        .map(Fmt::Rdf)
        .or_else(|| JenaFormat::from_name(s).map(Fmt::Jena))
        .or_else(|| PyRdfFormat::from_extension(s).map(|f| f.inner))
        .or_else(|| match s.to_ascii_lowercase().as_str() {
            "n-triples" => Some(Fmt::Rdf(RdfFormat::NTriples)),
            "n-quads" => Some(Fmt::Rdf(RdfFormat::NQuads)),
            "rdf/xml" | "rdf-xml" => Some(Fmt::Rdf(RdfFormat::RdfXml)),
            "n3" => Some(Fmt::Rdf(RdfFormat::N3)),
            _ => None,
        });
    match found {
        Some(f) => Ok(Some(f)),
        None => Err(PyValueError::new_err(format!("unknown RDF format {s:?}"))),
    }
}

pub fn codec_from_py(py: Python<'_>, s: Option<&str>) -> PyResult<Option<Codec>> {
    s.map(|s| Codec::parse(s).py(py)).transpose()
}

// ------------------------------------------------------------------------ inputs ----

/// Keep the native path for I/O. Resolve relative IRIs against an escaped URL,
/// including for verbatim drive and UNC paths returned by Windows canonicalization.
fn file_url(path: &Path) -> sparkles::Result<String> {
    let abs = path.canonicalize().or_else(|_| std::path::absolute(path))?;
    let url = url::Url::from_file_path(&abs).map_err(|()| {
        sparkles::Error::invalid(format!("cannot form a file URL for {}", path.display()))
    })?;
    // WHATWG URLs allow these characters in paths, but RDF IRIs do not.
    // Escape only the path so an IPv6 authority keeps its brackets.
    if url.path().contains(['[', ']', '|']) {
        let path = url
            .path()
            .replace('[', "%5B")
            .replace(']', "%5D")
            .replace('|', "%7C");
        return Ok(format!("{}{path}", &url[..url::Position::BeforePath]));
    }
    Ok(url.into())
}

/// The base URL for a file path unless the caller supplied an explicit base.
fn path_base_url(path: &Path, explicit: Option<&str>) -> sparkles::Result<Option<String>> {
    if explicit.is_some() {
        return Ok(None);
    }
    file_url(path).map(Some)
}

/// A source from `input` (str, bytes or a file object) or `path`. A file object is a
/// stream the loader reads once, as it arrives.
#[allow(clippy::too_many_arguments)]
pub fn source_from_py(
    py: Python<'_>,
    input: Option<&Bound<'_, PyAny>>,
    format: Option<&Bound<'_, PyAny>>,
    path: Option<PathBuf>,
    base_iri: Option<String>,
    graph: Option<NamedNode>,
    compression: Option<&str>,
    lenient: bool,
) -> PyResult<Source> {
    // Jena's syntaxes load as the W3C ones do, straight from the path, the bytes or the
    // stream
    let format: Option<RdfSyntax> = format_from_py(format)?.map(Into::into);
    let input = input.filter(|i| !i.is_none());
    let mut src = match (input, path) {
        (Some(_), Some(_)) => return Err(PyValueError::new_err("give input or path, not both")),
        (None, None) => return Err(PyValueError::new_err("give input or path")),
        (None, Some(p)) => {
            if !p.exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("No such file: {}", p.display()),
                )
                .into());
            }
            let syntax = format
                .or_else(|| RdfSyntax::from_path(&p))
                .ok_or_else(|| {
                    sparkles::Error::invalid(format!(
                        "cannot determine RDF format of {}",
                        p.display()
                    ))
                })
                .py(py)?;
            let mut src = Source::from_bytes(Vec::new(), syntax, graph);
            src.base = path_base_url(&p, base_iri.as_deref()).py(py)?;
            src.name = p.display().to_string();
            src.data = SourceData::File(p);
            src
        }
        (Some(i), None) if is_file_object(i)? => {
            let Some(f) = format else {
                return Err(PyValueError::new_err(
                    "format is required when loading from input",
                ));
            };
            let mut src = Source::from_reader(PyFileReader::new(i.clone().unbind()), f, graph);
            src.name = "<file object>".into();
            src
        }
        (Some(i), None) => {
            let Some(f) = format else {
                return Err(PyValueError::new_err(
                    "format is required when loading from input",
                ));
            };
            Source::from_bytes(input_bytes(i)?, f, graph)
        }
    };
    if base_iri.is_some() {
        src.base = base_iri;
    }
    src.compression = codec_from_py(py, compression)?;
    src.lenient = lenient;
    Ok(src)
}

/// The decompressed bytes of an input in one of Jena's syntaxes, its name for errors, and
/// the base its path gives when `explicit_base` is `None`.
fn jena_raw(
    py: Python<'_>,
    input: Option<&Bound<'_, PyAny>>,
    path: Option<PathBuf>,
    compression: Option<&str>,
    explicit_base: Option<&str>,
) -> PyResult<(Box<dyn Read + Send>, String, Option<String>)> {
    let explicit = codec_from_py(py, compression)?;
    Ok(match (input, path) {
        (Some(_), Some(_)) => return Err(PyValueError::new_err("give input or path, not both")),
        (None, None) => return Err(PyValueError::new_err("give input or path")),
        (None, Some(p)) => {
            if !p.exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("No such file: {}", p.display()),
                )
                .into());
            }
            let mut src = Source::from_bytes(Vec::new(), RdfFormat::NQuads, None);
            src.data = SourceData::File(p.clone());
            src.name = p.display().to_string();
            src.compression = explicit;
            let codec = src.codec().py(py)?;
            let f = std::fs::File::open(&p)?;
            let base = path_base_url(&p, explicit_base).py(py)?;
            (
                codec
                    .reader_send(std::io::BufReader::with_capacity(1 << 16, f), None)
                    .py(py)?,
                p.display().to_string(),
                base,
            )
        }
        (Some(i), None) if is_file_object(i)? => {
            let mut r = PyFileReader::new(i.clone().unbind());
            let name = "<file object>".to_string();
            let (codec, head) = py
                .detach(|| -> sparkles::Result<_> {
                    let (sniffed, head) = sparkles::io::sniff_codec(&mut r, None, &name)?;
                    let codec = match explicit {
                        Some(c) => Codec::detect(Some(c), &head, None)?.0,
                        None => sniffed,
                    };
                    Ok((codec, head))
                })
                .py(py)?;
            (
                codec
                    .reader_send(std::io::Cursor::new(head).chain(r), None)
                    .py(py)?,
                name,
                None,
            )
        }
        (Some(i), None) => {
            let bytes = input_bytes(i)?;
            let codec = explicit
                .or_else(|| Codec::sniff(&bytes))
                .unwrap_or(Codec::None);
            (
                codec
                    .reader_send(std::io::Cursor::new(bytes), None)
                    .py(py)?,
                "<input>".to_string(),
                None,
            )
        }
    })
}

/// N-Quads from a thread that reads an input in one of Jena's syntaxes with the
/// engine's reader, through a pipe, so the input is never held whole: TriX, RDF Thrift
/// and RDF Protobuf are read as they arrive (RDF/JSON's reader reads its document
/// first). The reader's error ends the stream as an I/O error.
struct Transcoded {
    pipe: std::io::PipeReader,
    worker: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl Transcoded {
    fn start(
        fmt: JenaFormat,
        raw: Box<dyn Read + Send>,
        base: Option<String>,
        name: String,
    ) -> std::io::Result<Transcoded> {
        let (pipe, w) = std::io::pipe()?;
        let worker = std::thread::spawn(move || -> Result<(), String> {
            let mut w = BufWriter::with_capacity(1 << 16, w);
            sparkles::jena_formats::transcode_with_base(fmt, raw, true, &mut w, base.as_deref())
                .map_err(|e| format!("{name}: {}: {e}", fmt.name()))?;
            w.flush().map_err(|e| e.to_string())
        });
        Ok(Transcoded {
            pipe,
            worker: Some(worker),
        })
    }
}

impl Read for Transcoded {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.pipe.read(buf)?;
        if n == 0
            && !buf.is_empty()
            && let Some(worker) = self.worker.take()
        {
            match worker.join() {
                Ok(Ok(())) => {}
                // a syntax error, as the parsers report theirs
                Ok(Err(e)) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        sparkles::Error::RdfParse(e),
                    ));
                }
                Err(_) => return Err(std::io::Error::other("the reading thread panicked")),
            }
        }
        Ok(n)
    }
}

/// Whether `input` is a file object rather than `str` or bytes.
pub fn is_file_object(input: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(input.cast::<PyString>().is_err()
        && input.cast::<PyBytes>().is_err()
        && input.hasattr("read")?)
}

/// Bytes asked of a Python file object by each call of its `read`, with the GIL held.
const PY_READ_BYTES: usize = 64 << 10;

/// A Python file object as a `Read`: each read takes the GIL to call `read` for at most
/// [`PY_READ_BYTES`] bytes, or characters of a text-mode file, whose `str` is encoded as
/// UTF-8. An exception that `read` raises is the error of the read, so that it reaches
/// Python as itself. With a cancellation flag, a read after the flag is set fails with
/// [`sparkles::Error::Cancelled`], which stops the parser that reads it.
pub struct PyFileReader {
    obj: Py<PyAny>,
    /// encoded characters of a text-mode read that did not fit the caller's buffer
    pending: Vec<u8>,
    pos: usize,
    signals: Option<Arc<crate::interrupt::StreamSignals>>,
    #[cfg(not(unix))]
    reads: u8,
}

impl PyFileReader {
    pub fn new(obj: Py<PyAny>) -> Self {
        PyFileReader {
            obj,
            pending: Vec::new(),
            pos: 0,
            signals: None,
            #[cfg(not(unix))]
            reads: 0,
        }
    }

    /// The reader of a request that [`crate::interrupt::run_stream`] runs: its reads fail
    /// once the request is cancelled, and it makes a checkpoint when a signal is pending.
    /// The request's publication hook makes the last one (see
    /// [`crate::interrupt::StreamSignals::publish_hook`]).
    pub fn with_signals(mut self, signals: Arc<crate::interrupt::StreamSignals>) -> Self {
        self.signals = Some(signals);
        self
    }

    fn cancelled() -> std::io::Error {
        std::io::Error::other(sparkles::Error::Cancelled)
    }
}

impl Read for PyFileReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.pos < self.pending.len() {
            let n = buf.len().min(self.pending.len() - self.pos);
            buf[..n].copy_from_slice(&self.pending[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        if let Some(signals) = &self.signals {
            // A read in a tight loop could keep the GIL from the main thread, which must
            // run the handlers of a pending signal.
            #[cfg(unix)]
            let check = signals.pending();
            // Without the Unix wakeup descriptor, fast streams can make many
            // calls between main-thread polls. Bound the gap to 16 reads.
            #[cfg(not(unix))]
            let check = {
                self.reads = self.reads.wrapping_add(1);
                self.reads.is_multiple_of(16)
            };
            if signals.cancelled() || (check && signals.checkpoint()) {
                return Err(Self::cancelled());
            }
            if signals.timed_out() {
                return Err(std::io::Error::other(sparkles::Error::Timeout));
            }
        }
        let want = buf.len().min(PY_READ_BYTES);
        let n = Python::attach(|py| -> PyResult<usize> {
            let data = self.obj.bind(py).call_method1("read", (want,))?;
            let mut put = |bytes: &[u8]| {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                if n < bytes.len() {
                    self.pending.clear();
                    self.pending.extend_from_slice(&bytes[n..]);
                    self.pos = 0;
                }
                n
            };
            if let Ok(b) = data.cast::<PyBytes>() {
                return Ok(put(b.as_bytes()));
            }
            if let Ok(s) = data.cast::<PyString>() {
                return Ok(put(s.to_str()?.as_bytes()));
            }
            if data.is_none() {
                return Ok(0);
            }
            Ok(put(&data.extract::<Vec<u8>>()?))
        })
        .map_err(std::io::Error::other)?;
        if let Some(signals) = &self.signals {
            if signals.cancelled() {
                return Err(Self::cancelled());
            }
            if signals.timed_out() {
                return Err(std::io::Error::other(sparkles::Error::Timeout));
            }
        }
        Ok(n)
    }
}

type StreamParser = oxrdfio::ReaderQuadParser<sparkles::nesting::Guarded<Box<dyn Read + Send>>>;

/// Quads parsed as they are read: from a file, bytes or a Python file object, through
/// its codec.
pub struct QuadStream {
    parser: StreamParser,
    name: String,
}

impl Iterator for QuadStream {
    type Item = sparkles::Result<Quad>;

    fn next(&mut self) -> Option<Self::Item> {
        let r = self.parser.next()?;
        Some(r.map_err(|e| match e {
            oxrdfio::RdfParseError::Io(io) => sparkles::codec::io_error(io),
            e => sparkles::Error::RdfParse(format!("{}: {e}", self.name)),
        }))
    }
}

/// A streaming parse of `input` (str, bytes or a file object) or `path`, with the
/// arguments of `parse` and `Dataset.load`.
#[allow(clippy::too_many_arguments)]
pub fn quad_stream(
    py: Python<'_>,
    input: Option<&Bound<'_, PyAny>>,
    format: Option<&Bound<'_, PyAny>>,
    path: Option<PathBuf>,
    base_iri: Option<String>,
    graph: Option<NamedNode>,
    compression: Option<&str>,
    lenient: bool,
) -> PyResult<QuadStream> {
    let input = input.filter(|i| !i.is_none());
    let explicit = codec_from_py(py, compression)?;
    let (reader, format, base, graph, name): (Box<dyn Read + Send>, _, _, _, String) = match input {
        Some(i) if path.is_none() && is_file_object(i)? => {
            let f = match format_from_py(format)? {
                None => {
                    return Err(PyValueError::new_err(
                        "format is required when reading from input",
                    ));
                }
                Some(Fmt::Jena(j)) => {
                    return jena_stream(
                        py,
                        j,
                        Some(i),
                        None,
                        base_iri,
                        graph,
                        compression,
                        lenient,
                    );
                }
                Some(Fmt::Rdf(f)) => f,
            };
            let mut r = PyFileReader::new(i.clone().unbind());
            let name = "<file object>".to_string();
            let (codec, head) = py
                .detach(|| -> sparkles::Result<_> {
                    let (sniffed, head) = sparkles::io::sniff_codec(&mut r, None, &name)?;
                    let codec = match explicit {
                        Some(c) => Codec::detect(Some(c), &head, None)?.0,
                        None => sniffed,
                    };
                    Ok((codec, head))
                })
                .py(py)?;
            let r = codec
                .reader_send(std::io::Cursor::new(head).chain(r), None)
                .py(py)?;
            (r, f, base_iri, graph, name)
        }
        _ => {
            // Jena's syntaxes, by name or by the path's extension, stream through the
            // engine's reader
            let jena = match format_from_py(format)? {
                Some(Fmt::Jena(j)) => Some(j),
                Some(Fmt::Rdf(_)) => None,
                None => path.as_deref().and_then(JenaFormat::from_path),
            };
            if let Some(j) = jena {
                return jena_stream(py, j, input, path, base_iri, graph, compression, lenient);
            }
            let src = source_from_py(
                py,
                input,
                format,
                path,
                base_iri,
                graph,
                compression,
                lenient,
            )?;
            let Some(rdf) = src.format.rdf() else {
                return Err(PyValueError::new_err(format!(
                    "{} is read by its own reader",
                    src.format.name()
                )));
            };
            let codec = src.codec().py(py)?;
            let raw: Box<dyn Read + Send> = match src.data {
                SourceData::File(p) => Box::new(std::fs::File::open(p)?),
                SourceData::Bytes(b) => Box::new(std::io::Cursor::new(b)),
                // a file object takes the branch above
                SourceData::Reader(_) => {
                    return Err(PyValueError::new_err("a file object is read above"));
                }
            };
            let r = codec.reader_send(raw, None).py(py)?;
            (r, rdf, src.base, src.graph, src.name)
        }
    };
    stream_of(py, reader, format, base, graph, lenient, name)
}

/// A streaming parse of an input in one of Jena's syntaxes: the engine's reader runs on
/// its own thread and hands N-Quads to the parser through a pipe.
#[allow(clippy::too_many_arguments)]
fn jena_stream(
    py: Python<'_>,
    fmt: JenaFormat,
    input: Option<&Bound<'_, PyAny>>,
    path: Option<PathBuf>,
    base_iri: Option<String>,
    graph: Option<NamedNode>,
    compression: Option<&str>,
    lenient: bool,
) -> PyResult<QuadStream> {
    let (raw, name, base) = jena_raw(py, input, path, compression, base_iri.as_deref())?;
    let r = Transcoded::start(fmt, raw, base_iri.or(base), name.clone())?;
    stream_of(
        py,
        Box::new(r),
        RdfFormat::NQuads,
        None,
        graph,
        lenient,
        name,
    )
}

/// A streaming parse of `reader` in `format`.
fn stream_of(
    py: Python<'_>,
    reader: Box<dyn Read + Send>,
    format: RdfFormat,
    base: Option<String>,
    graph: Option<NamedNode>,
    lenient: bool,
    name: String,
) -> PyResult<QuadStream> {
    let mut parser = oxrdfio::RdfParser::from_format(format);
    if let Some(b) = base {
        parser = parser
            .with_base_iri(b)
            .map_err(|e| invalid(py, e.to_string()))?;
    }
    if let Some(g) = graph {
        parser = parser.with_default_graph(GraphName::NamedNode(g));
    }
    if lenient {
        parser = parser.lenient();
    }
    let guarded = sparkles::nesting::Guarded::rdf(reader, format, &name);
    Ok(QuadStream {
        parser: parser.for_reader(guarded),
        name,
    })
}

/// The bytes of a `str`, `bytes`-like or file object (read whole).
fn input_bytes(i: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
    if let Ok(s) = i.cast::<PyString>() {
        return Ok(s.to_str()?.as_bytes().to_vec());
    }
    if let Ok(b) = i.cast::<PyBytes>() {
        return Ok(b.as_bytes().to_vec());
    }
    if i.hasattr("read")? {
        let data = i.call_method0("read")?;
        return input_bytes(&data);
    }
    if let Ok(v) = i.extract::<Vec<u8>>() {
        return Ok(v);
    }
    Err(PyTypeError::new_err(
        "input must be str, bytes or a file object with read()",
    ))
}

// ------------------------------------------------------------------------ tables ----

/// Whether a load reads a CSV or TSV table: `format` names one (`"csv"`, `"tsv"` or a
/// media type), or there is no format and the path's extension is `.csv`, `.tsv` or
/// `.tab` (before a compression extension).
pub fn table_kind(
    format: Option<&Bound<'_, PyAny>>,
    path: Option<&Path>,
) -> PyResult<Option<sparkles::tabular::TabularKind>> {
    use sparkles::tabular::TabularKind;
    match format.filter(|f| !f.is_none()) {
        Some(f) => {
            let Ok(s) = f.cast::<PyString>() else {
                return Ok(None);
            };
            let s = s.to_str()?;
            Ok(match s.to_ascii_lowercase().as_str() {
                "csv" => Some(TabularKind::Csv),
                "tsv" | "tab" => Some(TabularKind::Tsv),
                other => sparkles::tabular::tabular_media_type(other),
            })
        }
        None => Ok(path.and_then(sparkles::tabular::tabular_kind)),
    }
}

/// How a table maps to triples (spec C05).
pub struct TableArgs {
    pub kind: sparkles::tabular::TabularKind,
    /// a CSVW metadata file
    pub mapping: Option<PathBuf>,
    /// a SPARQL CONSTRUCT template run for each row
    pub template: Option<PathBuf>,
    /// the dataset the template's `WHERE` clause reads
    pub lookup: Option<sparkles::Dataset>,
    /// the column that names each row's subject in the default mapping
    pub key: Option<String>,
    /// the default mapping's namespace
    pub base: Option<String>,
    pub compression: Option<Codec>,
}

struct ControlledReader {
    inner: Box<dyn Read + Send>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    additional: Option<sparkles::task::Cancellation>,
    deadline: Option<std::time::Instant>,
}

impl Read for ControlledReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.load(std::sync::atomic::Ordering::Relaxed)
            || self
                .additional
                .as_ref()
                .is_some_and(|extra| extra.check().is_err())
        {
            return Err(std::io::Error::other(sparkles::Error::Cancelled));
        }
        if self
            .deadline
            .is_some_and(|d| std::time::Instant::now() >= d)
        {
            return Err(std::io::Error::other(sparkles::Error::Timeout));
        }
        self.inner.read(buf)
    }
}

/// Supply the document URL to the CSVW and template parsers directly. The
/// engine's path helpers construct their own base from native path separators.
fn read_mapping<T>(
    path: &Path,
    parse: impl FnOnce(&str, Option<&str>) -> sparkles::Result<T>,
) -> sparkles::Result<Arc<T>> {
    use sparkles::Error;
    let text = std::fs::read_to_string(path).map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", path.display()),
        ))
    })?;
    parse(&text, Some(&file_url(path)?))
        .map(Arc::new)
        .map_err(|e| match e {
            Error::Invalid(m) => Error::invalid(format!("{}: {m}", path.display())),
            Error::SparqlSyntax(s) => Error::invalid(format!("{}: {s}", path.display())),
            e => e,
        })
}

fn read_metadata(path: &Path) -> sparkles::Result<Arc<sparkles::tabular::Metadata>> {
    read_mapping(path, |text, base| {
        sparkles::tabular::csvw::parse(text, base).map_err(sparkles::Error::invalid)
    })
}

/// Convert a table from `input` (str, bytes or a file object) or `path` into a
/// temporary N-Triples file, and hand it to `load` as a source into `graph`. Warnings of
/// the conversion become Python warnings.
#[allow(clippy::too_many_arguments)]
pub fn load_table(
    py: Python<'_>,
    input: Option<&Bound<'_, PyAny>>,
    path: Option<&Path>,
    args: &TableArgs,
    graph: Option<NamedNode>,
    cancel: Option<&Bound<'_, PyAny>>,
    progress: Option<&Bound<'_, PyAny>>,
    timeout: Option<f64>,
    load: impl FnOnce(
        Source,
        &sparkles::task::Control,
        Option<sparkles::task::Cancellation>,
        Option<sparkles::guard::PublishHook>,
    ) -> sparkles::Result<u64>
    + Send
    + 'static,
) -> PyResult<u64> {
    use sparkles::tabular::{self, Mapping, Options};
    use std::sync::Arc;
    let input = input.filter(|i| !i.is_none());
    if args.lookup.is_some() && args.template.is_none() {
        return Err(PyValueError::new_err("lookup needs a template"));
    }
    let flag = crate::interrupt::flag(cancel)?;
    let extra = crate::interrupt::additional(cancel)?;
    let deadline = crate::interrupt::parse_deadline(timeout)?;
    let metadata = args
        .mapping
        .as_deref()
        .map(read_metadata)
        .transpose()
        .py(py)?;
    let mapping = match (&args.template, metadata) {
        (Some(t), metadata) => Mapping::Template {
            template: read_mapping(t, tabular::Template::parse).py(py)?,
            metadata,
        },
        (None, Some(m)) => Mapping::Csvw(m),
        (None, None) => {
            // a CSVW metadata file next to the table, as `sparkles load` finds it
            let beside = path.map(|p| {
                let mut s = p.as_os_str().to_owned();
                s.push("-metadata.json");
                PathBuf::from(s)
            });
            match beside.filter(|b| b.is_file() && args.key.is_none()) {
                Some(b) => Mapping::Csvw(read_metadata(&b).py(py)?),
                None => Mapping::Default {
                    key: args.key.clone(),
                },
            }
        }
    };
    enum TableInput {
        Reader(Box<dyn Read + Send>),
        FileObject {
            obj: Py<PyAny>,
            signals: Arc<crate::interrupt::StreamSignals>,
            explicit: Option<Codec>,
        },
    }
    let (table_input, signals, mut opts) = match (input, path) {
        (Some(_), Some(_)) => return Err(PyValueError::new_err("give input or path, not both")),
        (None, None) => return Err(PyValueError::new_err("give input or path")),
        (None, Some(p)) => {
            if !p.exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("No such file: {}", p.display()),
                )
                .into());
            }
            let f = std::fs::File::open(p)?;
            let mut src = Source::from_bytes(Vec::new(), RdfFormat::NTriples, None);
            src.data = SourceData::File(p.to_path_buf());
            src.name = p.display().to_string();
            src.compression = args.compression;
            let codec = src.codec().py(py)?;
            let r = codec
                .reader_send(std::io::BufReader::with_capacity(1 << 16, f), None)
                .py(py)?;
            let mut opts = Options::new(mapping, src.name);
            opts.file_url = Some(file_url(p).py(py)?);
            (TableInput::Reader(r), None, opts)
        }
        (Some(i), None) if is_file_object(i)? => {
            let signals =
                crate::interrupt::StreamSignals::new_with(flag.clone(), extra.clone(), deadline);
            (
                TableInput::FileObject {
                    obj: i.clone().unbind(),
                    signals: signals.clone(),
                    explicit: args.compression,
                },
                Some(signals),
                Options::new(mapping, "<input>"),
            )
        }
        (Some(i), None) => {
            let (r, _, _) = jena_raw(
                py,
                Some(i),
                None,
                args.compression.map(Codec::name),
                args.base.as_deref(),
            )?;
            (
                TableInput::Reader(r),
                None,
                Options::new(mapping, "<input>"),
            )
        }
    };
    opts.tsv = args.kind == tabular::TabularKind::Tsv;
    opts.base = args.base.clone();
    let lookup = args.lookup.clone();
    let name = opts.name.clone();
    let warn_name = name.clone();
    let hook = signals
        .as_ref()
        .map(crate::interrupt::StreamSignals::publish_hook);
    let read_extra = extra.clone();
    let write_extra = extra.clone();
    let (n, warnings) = crate::interrupt::controlled_write_stream(
        py,
        flag,
        extra,
        signals,
        progress,
        deadline,
        move |ctl| {
            ctl.progress.report(0.0, "loading table");
            ctl.check()?;
            if let Some(extra) = &read_extra {
                extra.check()?;
            }
            let ctl_check = ctl.clone();
            let check_extra = read_extra.clone();
            opts.with_controls(
                Some(ctl.cancel.flag()),
                read_extra.clone(),
                ctl.deadline,
                move || {
                    ctl_check.check()?;
                    if let Some(extra) = &check_extra {
                        extra.check()?;
                    }
                    Ok(())
                },
            );
            let reader: Box<dyn Read + Send> = match table_input {
                TableInput::Reader(inner) => Box::new(ControlledReader {
                    inner,
                    cancel: ctl.cancel.flag(),
                    additional: read_extra.clone(),
                    deadline: ctl.deadline,
                }),
                TableInput::FileObject {
                    obj,
                    signals,
                    explicit,
                } => {
                    let mut r = PyFileReader::new(obj).with_signals(signals);
                    let (sniffed, head) = sparkles::io::sniff_codec(&mut r, None, "<file object>")?;
                    let codec = match explicit {
                        Some(c) => Codec::detect(Some(c), &head, None)?.0,
                        None => sniffed,
                    };
                    codec.reader_send(std::io::Cursor::new(head).chain(r), None)?
                }
            };
            let linked = lookup.is_some();
            opts.lookup = lookup.map(|ds| {
                let snapshot = ds.snapshot();
                tabular::template::Lookup {
                    prefixes: ds.prefixes().into_iter().collect(),
                    commit: snapshot.commit,
                    snapshot,
                    graphs: None,
                }
            });
            let (tmp, stats) = tabular::to_ntriples_file(reader, &opts, None)?;
            ctl.check()?;
            if let Some(extra) = &read_extra {
                extra.check()?;
            }
            ctl.progress.report(0.5, "loading converted table");
            let mut src = tabular::source(&tmp, graph, &name);
            if linked {
                src.stored_nodes = Some(tabular::template::lookup_id);
            }
            let n = load(src, &ctl, write_extra, hook)?;
            ctl.progress.report(1.0, "loaded table");
            Ok((n, stats.warnings))
        },
    )?;
    for w in &warnings {
        PyErr::warn(
            py,
            &py.get_type::<pyo3::exceptions::PyUserWarning>(),
            &std::ffi::CString::new(format!("{warn_name}: {w}")).unwrap_or_default(),
            1,
        )?;
    }
    Ok(n)
}

// ----------------------------------------------------------------------- outputs ----

/// Where `dump` and `serialize` write.
pub enum Output {
    /// returned as `bytes`
    Bytes,
    Path(PathBuf),
    /// a Python object with `write`
    File(Py<PyAny>),
}

pub fn output_from_py(ob: Option<&Bound<'_, PyAny>>) -> PyResult<Output> {
    let Some(ob) = ob.filter(|o| !o.is_none()) else {
        return Ok(Output::Bytes);
    };
    if ob.hasattr("write")? {
        return Ok(Output::File(ob.clone().unbind()));
    }
    ob.extract::<PathBuf>()
        .map(Output::Path)
        .map_err(|_| PyTypeError::new_err("output must be a path or a binary file object"))
}

/// A Python file object as a `Write`: each call takes the GIL to call `write`.
struct PyFileWriter<'a> {
    stream: Py<PyAny>,
    check: &'a dyn Fn() -> sparkles::Result<()>,
    written: bool,
}

impl Write for PyFileWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // A short write retries within write_all, before the next encoder poll.
        (self.check)().map_err(std::io::Error::other)?;
        // A caller can consume a prefix and raise before returning a count.
        self.written |= !buf.is_empty();
        Python::attach(|py| {
            let n = self
                .stream
                .bind(py)
                .call_method1("write", (PyBytes::new(py, buf),))
                .and_then(|n| n.extract::<usize>())
                .map_err(std::io::Error::other)?;
            if n > buf.len() {
                return Err(std::io::Error::other("invalid stream write count"));
            }
            Ok(n)
        })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Keep the native byte frame under the query's account through the Python copy.
/// File and path outputs stream directly, without a collected frame.
pub(crate) fn write_query(
    out: Output,
    budget: &sparkles::sparql::output::OutputBudget,
    check: &dyn Fn() -> sparkles::Result<()>,
    write: impl FnOnce(&mut dyn Write) -> sparkles::Result<u64>,
) -> sparkles::Result<Option<sparkles::sparql::output::OwnedBytes>> {
    if !matches!(out, Output::Bytes) {
        write_checked(out, None, export::DEFAULT_LIMIT, check, write)?;
        return Ok(None);
    }
    struct Limited<'a> {
        sink: &'a mut dyn Write,
        remaining: usize,
    }
    impl Write for Limited<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.remaining {
                return Err(std::io::Error::other(format!(
                    "collected output exceeds {} bytes, use a path or stream",
                    export::DEFAULT_LIMIT
                )));
            }
            self.sink.write_all(bytes)?;
            self.remaining -= bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.sink.flush()
        }
    }
    check()?;
    let mut failed = None;
    let bytes = budget.native_budget()?.encode_bytes(|sink| {
        let sink = Limited {
            sink,
            remaining: export::DEFAULT_LIMIT,
        };
        // Preserve engine errors across the native writer's io::Result boundary.
        if let Err(error) = export::encode(sink, Default::default(), check, write) {
            failed = Some(error);
        }
        Ok(())
    })?;
    if let Some(error) = failed {
        return Err(error);
    }
    Ok(Some(bytes))
}

/// Write to `out`, without the GIL unless `out` is a Python file object: `f` gets a
/// writer and returns a count. Returns the bytes for `Output::Bytes`.
pub fn write_output<'py>(
    py: Python<'py>,
    out: Output,
    codec: Option<Codec>,
    f: impl FnOnce(&mut dyn Write) -> sparkles::Result<u64> + Send,
) -> PyResult<Option<Bound<'py, PyBytes>>> {
    let buf = py.detach(|| write_to(out, codec, f)).py(py)?;
    Ok(buf.map(|buf| PyBytes::new(py, &buf)))
}

/// Write to `out` on the calling thread, which must not hold the GIL. A Python file
/// object takes the GIL for each write. Returns the bytes for `Output::Bytes`.
pub fn write_to(
    out: Output,
    codec: Option<Codec>,
    f: impl FnOnce(&mut dyn Write) -> sparkles::Result<u64>,
) -> sparkles::Result<Option<Vec<u8>>> {
    write_checked(out, codec, export::DEFAULT_LIMIT, &|| Ok(()), f)
}

pub fn write_checked(
    out: Output,
    codec: Option<Codec>,
    limit: usize,
    check: &dyn Fn() -> sparkles::Result<()>,
    f: impl FnOnce(&mut dyn Write) -> sparkles::Result<u64>,
) -> sparkles::Result<Option<Vec<u8>>> {
    check()?;
    match out {
        Output::Bytes => {
            let mut buf = export::Collected::new(limit);
            export::encode(&mut buf, codec.unwrap_or_default(), check, f)?;
            Ok(Some(buf.bytes))
        }
        Output::Path(p) => {
            let codec = codec
                .or_else(|| Codec::from_extension(&p))
                .unwrap_or_default();
            export::publish(&p, codec, check, f)?;
            Ok(None)
        }
        Output::File(obj) => {
            let mut sink = PyFileWriter {
                stream: obj,
                check,
                written: false,
            };
            export::encode(&mut sink, codec.unwrap_or_default(), check, f).map_err(
                |e| match e {
                    sparkles::Error::Cancelled | sparkles::Error::Timeout if sink.written => {
                        let error = sparkles::error::ComponentError::new(
                            "export",
                            e.code(),
                            format!("stream may contain partial output: {e}"),
                        )
                        .with_source(e);
                        sparkles::Error::Component(Box::new(error))
                    }
                    sparkles::Error::Io(io) => sparkles::Error::Io(std::io::Error::new(
                        io.kind(),
                        format!("stream may contain partial output: {io}"),
                    )),
                    other => other,
                },
            )?;
            Ok(None)
        }
    }
}

/// The format of an output path (`out.nq.zst` is N-Quads), if any.
pub fn format_of_output(out: &Output) -> Option<Fmt> {
    match out {
        Output::Path(p) => Fmt::of_path(p),
        _ => None,
    }
}

/// Visit one borrowed quad at a time so a cursor can release its batch as
/// soon as the writer has consumed the last row.
pub fn serialize_quads(
    w: &mut dyn Write,
    format: Fmt,
    prefixes: BTreeMap<String, String>,
    strict: bool,
    visit: impl FnOnce(&mut dyn FnMut(QuadRef<'_>) -> sparkles::Result<()>) -> sparkles::Result<()>,
) -> sparkles::Result<u64> {
    let mut n = 0;
    let datasets = format.supports_datasets();
    let mut check = |q: QuadRef<'_>| {
        if strict && !datasets && q.graph_name != GraphNameRef::DefaultGraph {
            return Err(sparkles::Error::invalid(format!(
                "{} has no named graphs: {q}",
                format.name()
            )));
        }
        n += 1;
        Ok(())
    };
    match format {
        Fmt::Rdf(fmt) => {
            let ser = sparkles::io::with_prefixes(RdfSerializer::from_format(fmt), prefixes);
            let mut out = ser.for_writer(w);
            visit(&mut |q| {
                check(q)?;
                if datasets {
                    out.serialize_quad(q)?;
                } else {
                    out.serialize_triple(TripleRef::from(q))?;
                }
                Ok(())
            })?;
            out.finish()?;
        }
        Fmt::Jena(fmt) => {
            let mut out = RdfWriter::new(fmt, w);
            visit(&mut |q| {
                check(q)?;
                out.quad_ref(q)?;
                Ok(())
            })?;
            out.finish()?;
        }
    }
    Ok(n)
}

// ----------------------------------------------------------------- parse/serialize ----

/// Parse RDF without a dataset: an iterator of `Quad` (triples are in the default
/// graph).
#[pyfunction]
#[pyo3(signature = (input = None, format = None, *, path = None, base_iri = None, compression = None, lenient = false))]
pub fn parse(
    py: Python<'_>,
    input: Option<&Bound<'_, PyAny>>,
    format: Option<&Bound<'_, PyAny>>,
    path: Option<PathBuf>,
    base_iri: Option<String>,
    compression: Option<&str>,
    lenient: bool,
) -> PyResult<PyQuadIterator> {
    let stream = quad_stream(
        py,
        input,
        format,
        path,
        base_iri,
        None,
        compression,
        lenient,
    )?;
    Ok(PyQuadIterator::from_stream(Box::new(stream)))
}

/// Serialize triples or quads; returns bytes when `output` is `None`.
#[pyfunction]
#[pyo3(signature = (input, output = None, format = None, *, prefixes = None))]
pub fn serialize<'py>(
    py: Python<'py>,
    input: &Bound<'py, PyAny>,
    output: Option<&Bound<'py, PyAny>>,
    format: Option<&Bound<'py, PyAny>>,
    prefixes: Option<BTreeMap<String, String>>,
) -> PyResult<Option<Bound<'py, PyBytes>>> {
    let out = output_from_py(output)?;
    let format = match format_from_py(format)?.or_else(|| format_of_output(&out)) {
        Some(f) => f,
        None => {
            return Err(invalid(
                py,
                "give a format (or an output path with an extension)",
            ));
        }
    };
    // the input is Python objects: convert them all with the GIL held
    let mut quads = Vec::new();
    for item in input.try_iter()? {
        let item = item?;
        let q = if let Ok(q) = item.cast::<PyQuad>() {
            q.get().inner.clone()
        } else if let Ok(t) = item.cast::<PyTriple>() {
            t.get().inner.clone().in_graph(GraphName::DefaultGraph)
        } else {
            return Err(PyTypeError::new_err(
                "serialize takes Triple or Quad objects",
            ));
        };
        quads.push(q);
    }
    let prefixes = prefixes.unwrap_or_default();
    write_output(py, out, None, move |w| {
        serialize_quads(w, format, prefixes, true, |emit| {
            for q in quads {
                emit(q.as_ref())?;
            }
            Ok(())
        })
    })
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyRdfFormat>()?;
    m.add_function(wrap_pyfunction!(parse, m)?)?;
    m.add_function(wrap_pyfunction!(serialize, m)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_falls_back_to_absolute_path_and_escapes() {
        let rel = Path::new("missing-[dir]/file|name.ttl");
        assert!(rel.canonicalize().is_err());
        let expected_path = std::path::absolute(rel).unwrap();
        let url = file_url(rel).unwrap();
        assert!(url.starts_with("file:///"), "{url}");
        assert!(url.ends_with("missing-%5Bdir%5D/file%7Cname.ttl"), "{url}");
        assert!(expected_path.is_absolute());
    }

    #[test]
    fn path_base_url_skips_derivation_when_explicit_base_given() {
        let rel = Path::new("missing.ttl");
        assert_eq!(
            path_base_url(rel, Some("https://example.org/")).unwrap(),
            None
        );
        assert!(path_base_url(rel, None).unwrap().is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn file_url_handles_unlinked_proc_fd() {
        use std::os::unix::io::AsRawFd;
        let file = tempfile::tempfile().unwrap();
        let fd_path = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
        assert!(fd_path.canonicalize().is_err());
        assert_eq!(
            file_url(&fd_path).unwrap(),
            format!("file:///proc/self/fd/{}", file.as_raw_fd())
        );
    }

    #[cfg(windows)]
    #[test]
    fn file_url_handles_verbatim_and_rejects_device_namespace() {
        assert_eq!(
            file_url(Path::new(r"\\?\C:\RDF [1]\a|b.ttl")).unwrap(),
            "file:///C:/RDF%20%5B1%5D/a%7Cb.ttl"
        );
        assert_eq!(
            file_url(Path::new(r"\\?\UNC\server\share\a [b].ttl")).unwrap(),
            "file://server/share/a%20%5Bb%5D.ttl"
        );
        let device = Path::new(r"\\.\COM1");
        assert!(file_url(device).is_err());
        assert_eq!(
            path_base_url(device, Some("https://example.org/")).unwrap(),
            None
        );
    }
}
