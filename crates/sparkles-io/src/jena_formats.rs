//! RDF syntaxes Jena speaks that the Rust RDF crates do not: RDF Thrift and RDF
//! Protobuf, Jena's binary encodings, RDF/JSON, and TriX (whose reader and writer are
//! [`crate::trix`]). `RDFConnectionFuseki` sends graphs
//! and datasets in RDF Thrift and asks for RDF Thrift back, and for SELECT results in
//! SPARQL Results Thrift.
//!
//! The loader reads these syntaxes straight from their streams through [`read`]. Request
//! bodies that are not loaded can be rewritten as N-Quads or N-Triples with
//! [`transcode`]. Responses are written by [`RdfWriter`] and [`ThriftResults`].
//!
//! The encodings follow Jena's `BinaryRDF.thrift` (the Thrift compact protocol, one
//! `RDF_StreamRow` after another) and `binary-rdf.proto` (length-delimited
//! `RDF_StreamRow` messages). Readers accept every form Jena writes: prefix names,
//! values (`valInteger`, `valDouble`, `valDecimal`) and triple terms. Writers write
//! full IRIs and literals, as Jena's default `RDF_THRIFT` and `RDF_PROTO` formats do.

use crate::fast_validate::{
    BorrowedGraphName, BorrowedLiteral, BorrowedQuad, BorrowedSubject, BorrowedTerm,
    fast_valid_lang_tag, fast_valid_strict_iri,
};
use oxrdf::vocab::xsd;
use oxrdf::{
    BaseDirection, BlankNode, GraphName, GraphNameRef, Literal, NamedNode, NamedOrBlankNode,
    NamedOrBlankNodeRef, Quad, QuadRef, Term, TermRef, Triple, TripleRef,
};
use rustc_hash::FxHashMap;
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};

/// A syntax of this module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JenaFormat {
    Thrift,
    Protobuf,
    RdfJson,
    TriX,
}

impl JenaFormat {
    pub fn from_media_type(ct: &str) -> Option<JenaFormat> {
        let base = ct.split(';').next()?.trim().to_ascii_lowercase();
        Some(match base.as_str() {
            "application/rdf+thrift" => JenaFormat::Thrift,
            "application/rdf+protobuf" | "application/x-protobuf" => JenaFormat::Protobuf,
            "application/rdf+json" => JenaFormat::RdfJson,
            "application/trix+xml" | "application/trix" => JenaFormat::TriX,
            _ => return None,
        })
    }

    /// The format of a file name's extension (Jena's: `rt`, `trdf`, `rpb`, `pbrdf`, `rj`,
    /// `trix`).
    pub fn from_file_name(name: &str) -> Option<JenaFormat> {
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        Some(match ext.as_str() {
            "rt" | "trdf" => JenaFormat::Thrift,
            "rpb" | "pbrdf" => JenaFormat::Protobuf,
            "rj" => JenaFormat::RdfJson,
            "trix" => JenaFormat::TriX,
            _ => return None,
        })
    }

    /// The format of a file path, looking past a compression extension
    /// (`data.trix.gz`).
    pub fn from_path(path: &std::path::Path) -> Option<JenaFormat> {
        let name = path.file_name()?.to_str()?;
        JenaFormat::from_file_name(crate::codec::Codec::strip_extension(name))
    }

    /// The format by one of the names `sparkles convert --syntax` and `?format=` take,
    /// or by media type.
    pub fn from_name(name: &str) -> Option<JenaFormat> {
        Some(match name.to_ascii_lowercase().as_str() {
            "trix" => JenaFormat::TriX,
            "thrift" | "rdf-thrift" | "rt" | "trdf" => JenaFormat::Thrift,
            "protobuf" | "rdf-protobuf" | "rpb" | "pbrdf" => JenaFormat::Protobuf,
            "rdf/json" | "rdfjson" | "rdf-json" | "json-rdf" | "rj" => JenaFormat::RdfJson,
            other => return JenaFormat::from_media_type(other),
        })
    }

    /// Whether the format holds named graphs (RDF/JSON holds one graph).
    pub fn quads(self) -> bool {
        self != JenaFormat::RdfJson
    }

    pub fn file_extension(self) -> &'static str {
        match self {
            JenaFormat::Thrift => "rt",
            JenaFormat::Protobuf => "rpb",
            JenaFormat::RdfJson => "rj",
            JenaFormat::TriX => crate::trix::FILE_EXTENSION,
        }
    }

    pub fn media_type(self) -> &'static str {
        match self {
            JenaFormat::Thrift => "application/rdf+thrift",
            JenaFormat::Protobuf => "application/rdf+protobuf",
            JenaFormat::RdfJson => "application/rdf+json",
            JenaFormat::TriX => crate::trix::MEDIA_TYPE,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            JenaFormat::Thrift => "RDF Thrift",
            JenaFormat::Protobuf => "RDF Protobuf",
            JenaFormat::RdfJson => "RDF/JSON",
            JenaFormat::TriX => "TriX",
        }
    }
}

/// A malformed body.
#[derive(Debug)]
pub struct DecodeError(pub String);

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DecodeError {}

type Res<T> = Result<T, DecodeError>;

fn bad<T>(msg: impl Into<String>) -> Res<T> {
    Err(DecodeError(msg.into()))
}

impl From<crate::trix::TrixError> for DecodeError {
    fn from(e: crate::trix::TrixError) -> DecodeError {
        DecodeError(e.to_string())
    }
}

impl From<io::Error> for DecodeError {
    fn from(e: io::Error) -> DecodeError {
        DecodeError(format!("cannot read the body: {e}"))
    }
}

/// Read `input` in `fmt` and write it to `out` as N-Quads, or as N-Triples when
/// `quads` is false (then a quad in a named graph is an error). Returns the number of
/// statements.
pub fn transcode(
    fmt: JenaFormat,
    input: impl Read,
    quads: bool,
    out: impl Write,
) -> Result<u64, DecodeError> {
    transcode_with_base(fmt, input, quads, out, None)
}

/// [`transcode`], resolving the relative IRIs of a TriX document against `base` (the
/// other formats hold absolute IRIs only).
pub fn transcode_with_base(
    fmt: JenaFormat,
    input: impl Read,
    quads: bool,
    out: impl Write,
    base: Option<&str>,
) -> Result<u64, DecodeError> {
    let target = if quads {
        oxrdfio::RdfFormat::NQuads
    } else {
        oxrdfio::RdfFormat::NTriples
    };
    let mut ser = oxrdfio::RdfSerializer::from_format(target).for_writer(out);
    let mut n = 0u64;
    read(fmt, input, base, &mut |q: Quad| -> Res<()> {
        if !quads && q.graph_name != GraphName::DefaultGraph {
            return bad(format!(
                "{} body for a graph holds a quad in graph {}",
                fmt.name(),
                q.graph_name
            ));
        }
        ser.serialize_quad(&q)?;
        n += 1;
        Ok(())
    })?;
    ser.finish()?;
    Ok(n)
}

/// Read `input` in `fmt` and pass each quad to `sink` as it is decoded, without
/// collecting them. A relative IRI of a TriX document is resolved against `base` (the
/// other formats hold absolute IRIs only). A blank node label is one blank node for the
/// whole stream. RDF Thrift and RDF Protobuf errors name the number of statements read
/// before the fault, and TriX and RDF/JSON errors name a line and column.
pub fn read(
    fmt: JenaFormat,
    input: impl Read,
    base: Option<&str>,
    sink: &mut dyn FnMut(Quad) -> Result<(), DecodeError>,
) -> Result<(), DecodeError> {
    let mut n = 0u64;
    let mut counted = |q: Quad| -> Res<()> {
        sink(q)?;
        n += 1;
        Ok(())
    };
    let late = |e: DecodeError, n: u64| DecodeError(format!("{e} (after {n} statements)"));
    match fmt {
        JenaFormat::Thrift => ThriftReader::new(input)
            .read_stream(&mut counted)
            .map_err(|e| late(e, n)),
        JenaFormat::Protobuf => ProtoReader::new(input)
            .read_stream(&mut counted)
            .map_err(|e| late(e, n)),
        JenaFormat::RdfJson => read_rdf_json(input, &mut counted),
        JenaFormat::TriX => crate::trix::parse(BufReader::new(input), base, &mut counted),
    }
}

/// [`read`] for the loaders. The sink's own errors and the reader's I/O errors (a byte
/// budget, a codec failure) come back as they were, and a malformed body is a parse
/// error that names `name` and the syntax.
pub fn read_into(
    fmt: JenaFormat,
    input: impl Read,
    base: Option<&str>,
    name: &str,
    sink: impl FnMut(Quad) -> crate::Result<()>,
) -> crate::Result<()> {
    read_into_with(fmt, input, base, name, sink)
}

/// [`read_into`] generic over any error type implementing [`crate::FromIoError`].
pub fn read_into_with<E: crate::FromIoError>(
    fmt: JenaFormat,
    input: impl Read,
    base: Option<&str>,
    name: &str,
    mut sink: impl FnMut(Quad) -> Result<(), E>,
) -> Result<(), E> {
    use std::cell::RefCell;
    struct Capture<'a, R> {
        inner: R,
        failure: &'a RefCell<Option<io::Error>>,
    }
    impl<R: Read> Read for Capture<'_, R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.inner.read(buf) {
                Err(e) if e.kind() != io::ErrorKind::Interrupted => {
                    let copy = io::Error::new(e.kind(), e.to_string());
                    *self.failure.borrow_mut() = Some(e);
                    Err(copy)
                }
                other => other,
            }
        }
    }
    let io_failure = RefCell::new(None);
    let sink_failure = RefCell::new(None);
    let reader = Capture {
        inner: input,
        failure: &io_failure,
    };
    let result = read(fmt, reader, base, &mut |q| {
        sink(q).map_err(|e| {
            *sink_failure.borrow_mut() = Some(e);
            DecodeError(String::new())
        })
    });
    let Err(e) = result else { return Ok(()) };
    if let Some(e) = sink_failure.into_inner() {
        return Err(e);
    }
    if let Some(e) = io_failure.into_inner() {
        return Err(E::from_io_error(e));
    }
    // TriX errors already begin with the syntax's name
    let detail =
        e.0.strip_prefix(&format!("{}: ", fmt.name()))
            .unwrap_or(&e.0);
    Err(E::from(crate::Error::RdfParse(format!(
        "{name}: {}: {detail}",
        fmt.name()
    ))))
}

// --------------------------------------------------------------- terms ------

/// Turns wire terms into RDF terms: prefix names expanded with the stream's prefixes,
/// blank node labels mapped to blank nodes (one per label).
#[derive(Default)]
struct Terms {
    prefixes: FxHashMap<String, String>,
    bnodes: FxHashMap<String, BlankNode>,
    stored_labels: bool,
}

impl Terms {
    #[inline]
    fn named_node(s: String) -> Res<NamedNode> {
        if fast_valid_strict_iri(&s) {
            return Ok(NamedNode::new_unchecked(s));
        }
        NamedNode::new(s).map_err(|e| DecodeError(format!("invalid IRI: {e}")))
    }

    #[inline]
    fn named_node_str(s: &str) -> Res<NamedNode> {
        if fast_valid_strict_iri(s) {
            return Ok(NamedNode::new_unchecked(s));
        }
        NamedNode::new(s).map_err(|e| DecodeError(format!("invalid IRI: {e}")))
    }

    /// An IRI, or a blank node for Jena's `_:label` form (`RiotLib.createIRIorBNode`).
    #[inline]
    fn iri(&mut self, s: String) -> Res<Term> {
        if let Some(label) = s.strip_prefix("_:") {
            return Ok(Term::BlankNode(self.bnode_str(label)?));
        }
        Self::named_node(s).map(Term::NamedNode)
    }

    #[inline]
    fn iri_str(&mut self, s: &str) -> Res<Term> {
        if let Some(label) = s.strip_prefix("_:") {
            return Ok(Term::BlankNode(self.bnode_str(label)?));
        }
        Self::named_node_str(s).map(Term::NamedNode)
    }

    #[inline]
    fn bnode(&mut self, label: String) -> Res<BlankNode> {
        if self.stored_labels {
            return BlankNode::new(label).map_err(|e| DecodeError(e.to_string()));
        }
        if let Some(existing) = self.bnodes.get(&label) {
            return Ok(existing.clone());
        }
        let b = BlankNode::default();
        self.bnodes.insert(label, b.clone());
        Ok(b)
    }

    #[inline]
    fn bnode_str(&mut self, label: &str) -> Res<BlankNode> {
        if self.stored_labels {
            return BlankNode::new(label).map_err(|e| DecodeError(e.to_string()));
        }
        if let Some(existing) = self.bnodes.get(label) {
            return Ok(existing.clone());
        }
        let b = BlankNode::default();
        self.bnodes.insert(label.to_owned(), b.clone());
        Ok(b)
    }

    #[inline]
    fn expand(&self, prefix: &str, local: &str) -> Res<String> {
        match self.prefixes.get(prefix) {
            Some(ns) => {
                let mut out = String::with_capacity(ns.len() + local.len());
                out.push_str(ns);
                out.push_str(local);
                Ok(out)
            }
            None => bad(format!("undeclared prefix '{prefix}:'")),
        }
    }

    #[inline]
    fn prefix_name(&mut self, prefix: &str, local: &str) -> Res<Term> {
        let iri = self.expand(prefix, local)?;
        self.iri(iri)
    }

    #[inline]
    fn literal(
        &self,
        lex: String,
        lang: Option<String>,
        dir: Option<&str>,
        datatype: Option<String>,
        dt_prefix: Option<(&str, &str)>,
    ) -> Res<Term> {
        let lang = lang.filter(|l| !l.is_empty());
        if let Some(lang) = lang {
            let dir = match dir.filter(|d| !d.is_empty()) {
                None => None,
                Some("ltr") => Some(BaseDirection::Ltr),
                Some("rtl") => Some(BaseDirection::Rtl),
                Some(d) => return bad(format!("invalid base direction '{d}'")),
            };
            if fast_valid_lang_tag(&lang) {
                return Ok(Term::Literal(match dir {
                    Some(d) => {
                        Literal::new_directional_language_tagged_literal_unchecked(lex, lang, d)
                    }
                    None => Literal::new_language_tagged_literal_unchecked(lex, lang),
                }));
            }
            let lit = match dir {
                Some(d) => Literal::new_directional_language_tagged_literal(lex, lang, d),
                None => Literal::new_language_tagged_literal(lex, lang),
            };
            return Ok(Term::Literal(
                lit.map_err(|e| DecodeError(format!("invalid language tag: {e}")))?,
            ));
        }
        let dt = match (datatype.filter(|d| !d.is_empty()), dt_prefix) {
            (Some(d), _) => Some(d),
            (None, Some((p, l))) => Some(self.expand(p, l)?),
            (None, None) => None,
        };
        match dt {
            None => Ok(Term::Literal(Literal::new_simple_literal(lex))),
            Some(d) => {
                if d == xsd::STRING.as_str() {
                    return Ok(Term::Literal(Literal::new_simple_literal(lex)));
                }
                let d = if fast_valid_strict_iri(&d) {
                    NamedNode::new_unchecked(d)
                } else {
                    NamedNode::new(d)
                        .map_err(|e| DecodeError(format!("invalid datatype IRI: {e}")))?
                };
                Ok(Term::Literal(Literal::new_typed_literal(lex, d)))
            }
        }
    }

    #[inline]
    fn make_triple(s: Term, p: Term, o: Term) -> Res<Triple> {
        let subject = match s {
            Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
            Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
            t => return bad(format!("subject {t} is neither an IRI nor a blank node")),
        };
        let predicate = match p {
            Term::NamedNode(n) => n,
            t => return bad(format!("predicate {t} is not an IRI")),
        };
        Ok(Triple {
            subject,
            predicate,
            object: o,
        })
    }

    #[inline]
    fn make_quad(s: Term, p: Term, o: Term, g: Option<Term>) -> Res<Quad> {
        let t = Self::make_triple(s, p, o)?;
        let graph_name = match g {
            None => GraphName::DefaultGraph,
            Some(g) => match g {
                Term::NamedNode(n) if is_default_graph(n.as_str()) => GraphName::DefaultGraph,
                Term::NamedNode(n) => GraphName::NamedNode(n),
                Term::BlankNode(b) => GraphName::BlankNode(b),
                t => return bad(format!("graph name {t} is neither an IRI nor a blank node")),
            },
        };
        Ok(Quad {
            subject: t.subject,
            predicate: t.predicate,
            object: t.object,
            graph_name,
        })
    }
}

/// The size of `q` as an N-Quads line in bytes, which is the length of `format!("{q} .\n")`
/// as OxRDF writes it. It is the measure of how far a decoded body has expanded, for the
/// loaders' byte cap and for the size of a batch of quads, and it takes one pass over
/// each literal's bytes and nothing else.
pub fn nquads_len(q: &Quad) -> u64 {
    fn iri(s: &str) -> u64 {
        s.len() as u64 + 2
    }
    fn lexical(s: &str) -> u64 {
        // The escapes of OxRDF's `print_quoted_str`, which writes every line of N-Quads
        // here. Backspace, tab, line feed, form feed, carriage return, the quote and the
        // backslash take two bytes. The other control characters, DEL and the two
        // noncharacters U+FFFE and U+FFFF take six, where U+FFFE and U+FFFF are three
        // bytes of UTF-8. Anything else is written as it is.
        let bytes = s.as_bytes();
        let mut n = 2u64;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            i += 1;
            n += match b {
                b'\x08' | b'\t' | b'\n' | b'\x0c' | b'\r' | b'"' | b'\\' => 2,
                0..0x20 | 0x7f => 6,
                0xEF if matches!(bytes.get(i..i + 2), Some([0xBF, 0xBE | 0xBF])) => {
                    i += 2;
                    6
                }
                _ => 1,
            };
        }
        n
    }
    fn literal(l: &Literal) -> u64 {
        let base = lexical(l.value());
        match l.language() {
            Some(tag) => base + 1 + tag.len() as u64 + l.direction().map_or(0, |_| 5),
            None if l.datatype() == xsd::STRING => base,
            None => base + 2 + iri(l.datatype().as_str()),
        }
    }
    fn term(t: &Term) -> u64 {
        match t {
            Term::NamedNode(n) => iri(n.as_str()),
            Term::BlankNode(b) => 2 + b.as_str().len() as u64,
            Term::Literal(l) => literal(l),
            Term::Triple(t) => triple(t),
        }
    }
    fn subject(s: &NamedOrBlankNode) -> u64 {
        match s {
            NamedOrBlankNode::NamedNode(n) => iri(n.as_str()),
            NamedOrBlankNode::BlankNode(b) => 2 + b.as_str().len() as u64,
        }
    }
    // `<<( s p o )>>` with its spaces
    fn triple(t: &Triple) -> u64 {
        10 + subject(&t.subject) + iri(t.predicate.as_str()) + term(&t.object)
    }
    let graph = match &q.graph_name {
        GraphName::DefaultGraph => 0,
        GraphName::NamedNode(n) => 1 + iri(n.as_str()),
        GraphName::BlankNode(b) => 3 + b.as_str().len() as u64,
    };
    // three spaces, the dot and the line break
    5 + subject(&q.subject) + iri(q.predicate.as_str()) + term(&q.object) + graph
}

/// The running size of the quads of one body as N-Quads, held to a limit. A Protobuf or
/// Thrift body can expand far past its own size through a prefix or a repeated term, so a
/// cap on the bytes read does not bound what the loader receives.
pub struct Expansion {
    limit: Option<u64>,
    total: u64,
}

impl Expansion {
    pub fn new(limit: Option<u64>) -> Expansion {
        Expansion { limit, total: 0 }
    }

    /// Whether anything is measured, which the callers use to skip the sizes.
    pub fn is_limited(&self) -> bool {
        self.limit.is_some()
    }

    /// Add a quad of `bytes` bytes, failing once the total passes the limit.
    pub fn add(&mut self, bytes: u64) -> crate::Result<()> {
        self.total = self.total.saturating_add(bytes);
        match self.limit {
            Some(limit) if self.total > limit => Err(crate::Error::DecompressedBytesExceeded {
                limit,
                requested: self.total,
            }),
            _ => Ok(()),
        }
    }
}

/// Jena's names for the default graph.
fn is_default_graph(iri: &str) -> bool {
    matches!(iri, "urn:x-arq:DefaultGraph" | "urn:x-arq:DefaultGraphNode")
}

/// A lexical form of an `xsd:double`.
fn double_lexical(d: f64) -> String {
    if d.is_nan() {
        "NaN".into()
    } else if d.is_infinite() {
        if d > 0.0 { "INF" } else { "-INF" }.into()
    } else {
        // the canonical form: a mantissa with a decimal point
        let s = format!("{d:E}");
        match s.split_once('E') {
            Some((m, e)) if !m.contains('.') => format!("{m}.0E{e}"),
            _ => s,
        }
    }
}

/// The largest scale of a decimal, in either direction. The plain lexical form has a digit
/// for each unit of the scale, so the scale alone would size an allocation of up to 2 GiB.
pub(crate) const MAX_DECIMAL_SCALE: i64 = 1000;

/// The plain decimal `value × 10^-scale` (Java's `BigDecimal.toPlainString`), or `None` for
/// a scale outside ±[`MAX_DECIMAL_SCALE`]. The scale is an `i64`, as the readers decode it,
/// so that one past 32 bits is refused and does not wrap.
pub(crate) fn plain_decimal(value: i64, scale: i64) -> Option<String> {
    if !(-MAX_DECIMAL_SCALE..=MAX_DECIMAL_SCALE).contains(&scale) {
        return None;
    }
    if value == 0 && scale < 0 {
        return Some("0".into());
    }
    let neg = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut s = if scale <= 0 {
        format!("{digits}{}", "0".repeat(scale.unsigned_abs() as usize))
    } else {
        let scale = scale as usize;
        let padded = if digits.len() <= scale {
            format!("{}{digits}", "0".repeat(scale + 1 - digits.len()))
        } else {
            digits
        };
        let (int, frac) = padded.split_at(padded.len() - scale);
        format!("{int}.{frac}")
    };
    if neg {
        s.insert(0, '-');
    }
    Some(s)
}

fn decimal_lexical(value: i64, scale: i64) -> Res<String> {
    plain_decimal(value, scale).ok_or_else(|| {
        DecodeError(format!(
            "a decimal scale of {scale} is outside ±{MAX_DECIMAL_SCALE}"
        ))
    })
}

// --------------------------------------------------- Thrift compact protocol ------

mod ttype {
    pub const TRUE: u8 = 1;
    pub const FALSE: u8 = 2;
    pub const BYTE: u8 = 3;
    pub const I16: u8 = 4;
    pub const I32: u8 = 5;
    pub const I64: u8 = 6;
    pub const DOUBLE: u8 = 7;
    pub const BINARY: u8 = 8;
    pub const LIST: u8 = 9;
    pub const SET: u8 = 10;
    pub const MAP: u8 = 11;
    pub const STRUCT: u8 = 12;
}

/// The longest string a body may hold (a guard against a corrupt length).
const MAX_STRING: u64 = 1 << 30;
/// How deeply terms may nest (triple terms in triple terms).
const MAX_DEPTH: usize = 64;

/// Read one archive block, preserving stored labels. The archive builder
/// independently validates each label and its allocation range.
#[doc(hidden)]
pub fn read_archive_block(input: &[u8], sink: &mut dyn FnMut(Quad) -> Res<()>) -> Res<()> {
    ThriftSliceReader::new(input).read_stream_with_labels(sink, true)
}

/// Read an in-memory RDF Thrift slice directly without `BufReader` buffering overhead.
pub fn read_thrift_slice(input: &[u8], sink: &mut dyn FnMut(Quad) -> Res<()>) -> Res<()> {
    let mut n = 0u64;
    let mut counted = |q: Quad| -> Res<()> {
        sink(q)?;
        n += 1;
        Ok(())
    };
    ThriftSliceReader::new(input)
        .read_stream_with_labels(&mut counted, false)
        .map_err(|e| DecodeError(format!("{e} (after {n} statements)")))
}

/// Zero-allocation borrowed RDF Thrift slice reader.
///
/// Borrows IRIs, blank node labels, and escape-free literals directly from `input` with
/// zero per-quad heap allocations. Expands prefixed names and value types (`valInteger`,
/// `valDouble`, `valDecimal`) into reusable scratch buffers.
pub fn read_thrift_slice_borrowed(
    input: &[u8],
    sink: &mut dyn FnMut(BorrowedQuad<'_>) -> Res<()>,
) -> Res<()> {
    let mut n = 0u64;
    let mut counted = |q: BorrowedQuad<'_>| -> Res<()> {
        sink(q)?;
        n += 1;
        Ok(())
    };
    ThriftSliceReader::new(input)
        .read_stream_borrowed(&mut counted)
        .map_err(|e| DecodeError(format!("{e} (after {n} statements)")))
}

/// Direct zero-copy slice decoder for Thrift compact protocol (`&'a [u8]`).
struct ThriftSliceReader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> ThriftSliceReader<'a> {
    #[inline]
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    #[inline]
    fn at_end(&self) -> bool {
        self.pos >= self.b.len()
    }

    #[inline]
    fn byte(&mut self) -> Res<u8> {
        if self.pos < self.b.len() {
            let v = self.b[self.pos];
            self.pos += 1;
            Ok(v)
        } else {
            bad("truncated RDF Thrift body")
        }
    }

    #[inline]
    fn varint(&mut self) -> Res<u64> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut v = u64::from(first & 0x7f);
        for shift in (7..63).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        // the tenth byte holds the last bit
        match self.byte()? {
            b @ 0..=1 => Ok(v | u64::from(b) << 63),
            _ => bad("malformed varint in RDF Thrift body"),
        }
    }

    #[inline]
    fn zigzag(&mut self) -> Res<i64> {
        let v = self.varint()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    #[inline]
    fn bytes_slice(&mut self) -> Res<&'a [u8]> {
        let n = self.varint()?;
        if n > MAX_STRING {
            return bad("string too long in RDF Thrift body");
        }
        let n = n as usize;
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| DecodeError("truncated RDF Thrift body".into()))?;
        let slice = &self.b[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    fn str_slice(&mut self) -> Res<&'a str> {
        std::str::from_utf8(self.bytes_slice()?)
            .map_err(|_| DecodeError("invalid UTF-8 in RDF Thrift body".into()))
    }

    #[inline]
    fn field(&mut self, last: &mut i16) -> Res<Option<(i16, u8)>> {
        let b = self.byte()?;
        if b == 0 {
            return Ok(None);
        }
        let ty = b & 0x0f;
        let delta = (b >> 4) as i16;
        let id = if delta == 0 {
            i16::try_from(self.zigzag()?).ok()
        } else {
            last.checked_add(delta)
        };
        let Some(id) = id else {
            return bad("a field id out of range in RDF Thrift body");
        };
        *last = id;
        Ok(Some((id, ty)))
    }

    #[inline]
    fn list_header(&mut self) -> Res<(u64, u8)> {
        let b = self.byte()?;
        let n = (b >> 4) as u64;
        let n = if n == 15 { self.varint()? } else { n };
        Ok((n, b & 0x0f))
    }

    #[inline]
    fn double(&mut self) -> Res<f64> {
        let end = self
            .pos
            .checked_add(8)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| DecodeError("truncated RDF Thrift body".into()))?;
        let arr: [u8; 8] = self.b[self.pos..end].try_into().unwrap();
        self.pos = end;
        Ok(f64::from_le_bytes(arr))
    }

    fn skip(&mut self, ty: u8, depth: usize) -> Res<()> {
        if depth > MAX_DEPTH {
            return bad("RDF Thrift body nests too deeply");
        }
        match ty {
            ttype::TRUE | ttype::FALSE => {}
            ttype::BYTE => {
                self.byte()?;
            }
            ttype::I16 | ttype::I32 | ttype::I64 => {
                self.varint()?;
            }
            ttype::DOUBLE => {
                let _ = self.double()?;
            }
            ttype::BINARY => {
                let _ = self.bytes_slice()?;
            }
            ttype::LIST | ttype::SET => {
                let (n, et) = self.list_header()?;
                for _ in 0..n {
                    self.skip_element(et, depth + 1)?;
                }
            }
            ttype::MAP => {
                let n = self.varint()?;
                if n > 0 {
                    let kv = self.byte()?;
                    for _ in 0..n {
                        self.skip_element(kv >> 4, depth + 1)?;
                        self.skip_element(kv & 0x0f, depth + 1)?;
                    }
                }
            }
            ttype::STRUCT => {
                let mut last = 0;
                while let Some((_, t)) = self.field(&mut last)? {
                    self.skip(t, depth + 1)?;
                }
            }
            t => return bad(format!("unknown Thrift type {t} in RDF Thrift body")),
        }
        Ok(())
    }

    fn skip_element(&mut self, ty: u8, depth: usize) -> Res<()> {
        if ty == ttype::TRUE || ty == ttype::FALSE {
            self.byte()?;
            return Ok(());
        }
        self.skip(ty, depth)
    }

    #[inline]
    fn read_single_str(&mut self, depth: usize) -> Res<&'a str> {
        let mut s = "";
        let mut last = 0;
        while let Some((id, ty)) = self.field(&mut last)? {
            if id == 1 && ty == ttype::BINARY {
                s = self.str_slice()?;
            } else {
                self.skip(ty, depth + 1)?;
            }
        }
        Ok(s)
    }

    #[inline]
    fn read_pair_str(&mut self, depth: usize) -> Res<(&'a str, &'a str)> {
        let (mut a, mut b) = ("", "");
        let mut last = 0;
        while let Some((id, ty)) = self.field(&mut last)? {
            match (id, ty) {
                (1, ttype::BINARY) => a = self.str_slice()?,
                (2, ttype::BINARY) => b = self.str_slice()?,
                _ => self.skip(ty, depth + 1)?,
            }
        }
        Ok((a, b))
    }

    fn read_term(&mut self, terms: &mut Terms, depth: usize) -> Res<Term> {
        if depth > MAX_DEPTH {
            return bad("RDF Thrift body nests too deeply");
        }
        let mut last = 0;
        let mut out: Option<Term> = None;
        while let Some((id, ty)) = self.field(&mut last)? {
            let t = match (id, ty) {
                (1, ttype::STRUCT) => {
                    let s = self.read_single_str(depth)?;
                    terms.iri_str(s)?
                }
                (2, ttype::STRUCT) => {
                    let l = self.read_single_str(depth)?;
                    Term::BlankNode(terms.bnode_str(l)?)
                }
                (3, ttype::STRUCT) => self.read_literal(terms, depth)?,
                (4, ttype::STRUCT) => {
                    let (p, l) = self.read_pair_str(depth)?;
                    terms.prefix_name(p, l)?
                }
                (5, ttype::STRUCT) => {
                    self.skip(ty, depth)?;
                    return bad("a variable in RDF data");
                }
                (6, ttype::STRUCT) => {
                    self.skip(ty, depth)?;
                    return bad("ANY in RDF data");
                }
                (7, ttype::STRUCT) => {
                    self.skip(ty, depth)?;
                    return bad("an undefined term in RDF data");
                }
                (8, ttype::STRUCT) => {
                    self.skip(ty, depth)?;
                    return bad("a repeated term in RDF data");
                }
                (9, ttype::STRUCT) => {
                    let [s, p, o, _] = self.read_statement(terms, depth + 1)?;
                    let (Some(s), Some(p), Some(o)) = (s, p, o) else {
                        return bad("a missing term in triple term");
                    };
                    Term::Triple(Box::new(Terms::make_triple(s, p, o)?))
                }
                (10, ttype::I64) => {
                    let i = self.zigzag()?;
                    Term::Literal(Literal::new_typed_literal(i.to_string(), xsd::INTEGER))
                }
                (11, ttype::DOUBLE) => {
                    let d = self.double()?;
                    Term::Literal(Literal::new_typed_literal(double_lexical(d), xsd::DOUBLE))
                }
                (12, ttype::STRUCT) => {
                    let (mut value, mut scale) = (0i64, 0i64);
                    let mut l = 0;
                    while let Some((fid, fty)) = self.field(&mut l)? {
                        match (fid, fty) {
                            (1, ttype::I64) => value = self.zigzag()?,
                            (2, ttype::I32) => scale = self.zigzag()?,
                            _ => self.skip(fty, depth + 1)?,
                        }
                    }
                    Term::Literal(Literal::new_typed_literal(
                        decimal_lexical(value, scale)?,
                        xsd::DECIMAL,
                    ))
                }
                _ => {
                    self.skip(ty, depth)?;
                    continue;
                }
            };
            out = Some(t);
        }
        out.ok_or_else(|| DecodeError("an empty term in RDF Thrift body".into()))
    }

    fn read_literal(&mut self, terms: &Terms, depth: usize) -> Res<Term> {
        let (mut lex, mut lang, mut dir, mut datatype, mut dt_prefix) =
            ("", None, None, None, None);
        let mut last = 0;
        while let Some((id, ty)) = self.field(&mut last)? {
            match (id, ty) {
                (1, ttype::BINARY) => lex = self.str_slice()?,
                (2, ttype::BINARY) => lang = Some(self.str_slice()?),
                (3, ttype::BINARY) => datatype = Some(self.str_slice()?),
                (5, ttype::BINARY) => dir = Some(self.str_slice()?),
                (4, ttype::STRUCT) => {
                    dt_prefix = Some(self.read_pair_str(depth + 1)?);
                }
                _ => self.skip(ty, depth + 1)?,
            }
        }
        terms.literal(
            lex.to_owned(),
            lang.map(str::to_owned),
            dir,
            datatype.map(str::to_owned),
            dt_prefix,
        )
    }

    fn read_statement(&mut self, terms: &mut Terms, depth: usize) -> Res<[Option<Term>; 4]> {
        let mut out = [None, None, None, None];
        let mut last = 0;
        while let Some((id, ty)) = self.field(&mut last)? {
            match (id, ty) {
                (1..=4, ttype::STRUCT) => {
                    out[id as usize - 1] = Some(self.read_term(terms, depth + 1)?)
                }
                _ => self.skip(ty, depth)?,
            }
        }
        Ok(out)
    }

    fn read_stream_with_labels(
        &mut self,
        sink: &mut dyn FnMut(Quad) -> Res<()>,
        stored_labels: bool,
    ) -> Res<()> {
        let mut terms = Terms {
            stored_labels,
            ..Default::default()
        };
        while !self.at_end() {
            let mut last = 0;
            while let Some((id, ty)) = self.field(&mut last)? {
                match (id, ty) {
                    (1, ttype::STRUCT) if stored_labels => {
                        return bad("prefix declaration in archive data block");
                    }
                    (1, ttype::STRUCT) => {
                        let (p, ns) = self.read_pair_str(0)?;
                        terms.prefixes.insert(p.to_owned(), ns.to_owned());
                    }
                    (2 | 3, ttype::STRUCT) => {
                        let [s, p, o, g] = self.read_statement(&mut terms, 0)?;
                        let (Some(s), Some(p), Some(o)) = (s, p, o) else {
                            return bad("a statement without subject, predicate or object");
                        };
                        sink(Terms::make_quad(s, p, o, g)?)?;
                    }
                    _ => self.skip(ty, 0)?,
                }
            }
        }
        Ok(())
    }

    /// Decode one term into reusable scratch buffers, returning a compact slot descriptor
    /// that borrows from either `self.b` (`'a`) or the caller's scratch buffers.
    fn decode_slot(
        &mut self,
        prefixes: &FxHashMap<&'a str, &'a str>,
        val_buf: &mut String,
        dt_buf: &mut String,
        lang_buf: &mut String,
    ) -> Res<DecodedSlot<'a>> {
        let mut last = 0;
        let mut out: Option<DecodedSlot<'a>> = None;
        while let Some((id, ty)) = self.field(&mut last)? {
            let slot = match (id, ty) {
                (1, ttype::STRUCT) => {
                    let s = self.read_single_str(0)?;
                    if let Some(label) = s.strip_prefix("_:") {
                        DecodedSlot::BlankSlice(label)
                    } else {
                        if !fast_valid_strict_iri(s) && oxiri::Iri::parse(s).is_err() {
                            return bad(format!("invalid IRI: {s}"));
                        }
                        DecodedSlot::IriSlice(s)
                    }
                }
                (2, ttype::STRUCT) => DecodedSlot::BlankSlice(self.read_single_str(0)?),
                (3, ttype::STRUCT) => {
                    let (mut lex, mut lang, mut dir, mut datatype, mut dt_prefix) =
                        ("", None, None, None, None);
                    let mut ll = 0;
                    while let Some((lid, lty)) = self.field(&mut ll)? {
                        match (lid, lty) {
                            (1, ttype::BINARY) => lex = self.str_slice()?,
                            (2, ttype::BINARY) => lang = Some(self.str_slice()?),
                            (3, ttype::BINARY) => datatype = Some(self.str_slice()?),
                            (5, ttype::BINARY) => dir = Some(self.str_slice()?),
                            (4, ttype::STRUCT) => dt_prefix = Some(self.read_pair_str(1)?),
                            _ => self.skip(lty, 1)?,
                        }
                    }
                    let lang = lang.filter(|l| !l.is_empty());
                    if let Some(l) = lang {
                        let d = match dir.filter(|d| !d.is_empty()) {
                            None => None,
                            Some("ltr") => Some(BaseDirection::Ltr),
                            Some("rtl") => Some(BaseDirection::Rtl),
                            Some(d) => return bad(format!("invalid base direction '{d}'")),
                        };
                        if fast_valid_lang_tag(l) {
                            DecodedSlot::LitLangSlice(lex, l, d)
                        } else {
                            let checked = oxrdf::Literal::new_language_tagged_literal("", l)
                                .map_err(|e| DecodeError(format!("invalid language tag: {e}")))?;
                            lang_buf.clear();
                            lang_buf.push_str(checked.language().unwrap_or(l));
                            DecodedSlot::LitLangBuf(lex, d)
                        }
                    } else if let Some(dt) = datatype.filter(|d| !d.is_empty()) {
                        if dt == xsd::STRING.as_str() {
                            DecodedSlot::LitSimpleSlice(lex)
                        } else {
                            if !fast_valid_strict_iri(dt) && oxiri::Iri::parse(dt).is_err() {
                                return bad(format!("invalid datatype IRI: {dt}"));
                            }
                            DecodedSlot::LitTypedSlice(lex, dt)
                        }
                    } else if let Some((p, loc)) = dt_prefix {
                        let Some(&ns) = prefixes.get(p) else {
                            return bad(format!("undeclared prefix '{p}:'"));
                        };
                        dt_buf.clear();
                        dt_buf.push_str(ns);
                        dt_buf.push_str(loc);
                        if !fast_valid_strict_iri(dt_buf)
                            && oxiri::Iri::parse(dt_buf.as_str()).is_err()
                        {
                            return bad(format!("invalid datatype IRI: {dt_buf}"));
                        }
                        if dt_buf == xsd::STRING.as_str() {
                            DecodedSlot::LitSimpleSlice(lex)
                        } else {
                            DecodedSlot::LitTypedDtBuf(lex)
                        }
                    } else {
                        DecodedSlot::LitSimpleSlice(lex)
                    }
                }
                (4, ttype::STRUCT) => {
                    let (p, l) = self.read_pair_str(0)?;
                    let Some(&ns) = prefixes.get(p) else {
                        return bad(format!("undeclared prefix '{p}:'"));
                    };
                    val_buf.clear();
                    val_buf.push_str(ns);
                    val_buf.push_str(l);
                    if val_buf.starts_with("_:") {
                        DecodedSlot::BlankBuf
                    } else {
                        if !fast_valid_strict_iri(val_buf)
                            && oxiri::Iri::parse(val_buf.as_str()).is_err()
                        {
                            return bad(format!("invalid IRI: {val_buf}"));
                        }
                        DecodedSlot::IriBuf
                    }
                }
                (9, ttype::STRUCT) => {
                    return bad("triple terms require owned Thrift reader");
                }
                (10, ttype::I64) => {
                    use std::fmt::Write as _;
                    let i = self.zigzag()?;
                    val_buf.clear();
                    let _ = write!(val_buf, "{i}");
                    DecodedSlot::LitValBuf(xsd::INTEGER.as_str())
                }
                (11, ttype::DOUBLE) => {
                    let d = self.double()?;
                    val_buf.clear();
                    val_buf.push_str(&double_lexical(d));
                    DecodedSlot::LitValBuf(xsd::DOUBLE.as_str())
                }
                (12, ttype::STRUCT) => {
                    let (mut value, mut scale) = (0i64, 0i64);
                    let mut l = 0;
                    while let Some((fid, fty)) = self.field(&mut l)? {
                        match (fid, fty) {
                            (1, ttype::I64) => value = self.zigzag()?,
                            (2, ttype::I32) => scale = self.zigzag()?,
                            _ => self.skip(fty, 1)?,
                        }
                    }
                    val_buf.clear();
                    val_buf.push_str(&decimal_lexical(value, scale)?);
                    DecodedSlot::LitValBuf(xsd::DECIMAL.as_str())
                }
                (5..=8, ttype::STRUCT) => {
                    self.skip(ty, 0)?;
                    return bad("non-RDF term in RDF data");
                }
                _ => {
                    self.skip(ty, 0)?;
                    continue;
                }
            };
            out = Some(slot);
        }
        out.ok_or_else(|| DecodeError("an empty term in RDF Thrift body".into()))
    }

    fn read_stream_borrowed(
        &mut self,
        sink: &mut dyn FnMut(BorrowedQuad<'_>) -> Res<()>,
    ) -> Res<()> {
        let mut prefixes: FxHashMap<&'a str, &'a str> = FxHashMap::default();
        let (mut sb, mut pb, mut ob, mut dtb, mut lb, mut gb, mut d1, mut d2) = (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        );
        while !self.at_end() {
            let mut last = 0;
            while let Some((id, ty)) = self.field(&mut last)? {
                match (id, ty) {
                    (1, ttype::STRUCT) => {
                        let (p, ns) = self.read_pair_str(0)?;
                        prefixes.insert(p, ns);
                    }
                    (2 | 3, ttype::STRUCT) => {
                        let (mut s_slot, mut p_slot, mut o_slot, mut g_slot) =
                            (None, None, None, None);
                        let mut sl = 0;
                        while let Some((sid, sty)) = self.field(&mut sl)? {
                            match (sid, sty) {
                                (1, ttype::STRUCT) => {
                                    s_slot = Some(
                                        self.decode_slot(&prefixes, &mut sb, &mut d1, &mut d2)?,
                                    );
                                }
                                (2, ttype::STRUCT) => {
                                    p_slot = Some(
                                        self.decode_slot(&prefixes, &mut pb, &mut d1, &mut d2)?,
                                    );
                                }
                                (3, ttype::STRUCT) => {
                                    o_slot = Some(
                                        self.decode_slot(&prefixes, &mut ob, &mut dtb, &mut lb)?,
                                    );
                                }
                                (4, ttype::STRUCT) => {
                                    g_slot = Some(
                                        self.decode_slot(&prefixes, &mut gb, &mut d1, &mut d2)?,
                                    );
                                }
                                _ => self.skip(sty, 1)?,
                            }
                        }
                        let (Some(s_slot), Some(p_slot), Some(o_slot)) = (s_slot, p_slot, o_slot)
                        else {
                            return bad("a statement without subject, predicate or object");
                        };
                        let subject = match s_slot.as_term(&sb, &d1, &d2) {
                            BorrowedTerm::NamedNode(n) => BorrowedSubject::NamedNode(n),
                            BorrowedTerm::BlankNode(b) => BorrowedSubject::BlankNode(b),
                            _ => return bad("subject is neither an IRI nor a blank node"),
                        };
                        let predicate = match p_slot.as_term(&pb, &d1, &d2) {
                            BorrowedTerm::NamedNode(n) => n,
                            _ => return bad("predicate is not an IRI"),
                        };
                        let object = o_slot.as_term(&ob, &dtb, &lb);
                        let graph_name = match g_slot {
                            None => BorrowedGraphName::DefaultGraph,
                            Some(gs) => match gs.as_term(&gb, &d1, &d2) {
                                BorrowedTerm::NamedNode(n) if is_default_graph(n) => {
                                    BorrowedGraphName::DefaultGraph
                                }
                                BorrowedTerm::NamedNode(n) => BorrowedGraphName::NamedNode(n),
                                BorrowedTerm::BlankNode(b) => BorrowedGraphName::BlankNode(b),
                                _ => return bad("graph name is neither an IRI nor a blank node"),
                            },
                        };
                        sink(BorrowedQuad {
                            subject,
                            predicate,
                            object,
                            graph_name,
                        })?;
                    }
                    _ => self.skip(ty, 0)?,
                }
            }
        }
        Ok(())
    }
}

enum DecodedSlot<'a> {
    IriSlice(&'a str),
    IriBuf,
    BlankSlice(&'a str),
    BlankBuf,
    LitSimpleSlice(&'a str),
    LitLangSlice(&'a str, &'a str, Option<BaseDirection>),
    LitLangBuf(&'a str, Option<BaseDirection>),
    LitTypedSlice(&'a str, &'a str),
    LitTypedDtBuf(&'a str),
    LitValBuf(&'static str),
}

impl<'a> DecodedSlot<'a> {
    #[inline]
    fn as_term<'s>(&self, val_buf: &'s str, dt_buf: &'s str, lang_buf: &'s str) -> BorrowedTerm<'s>
    where
        'a: 's,
    {
        match *self {
            DecodedSlot::IriSlice(s) => BorrowedTerm::NamedNode(s),
            DecodedSlot::IriBuf => BorrowedTerm::NamedNode(val_buf),
            DecodedSlot::BlankSlice(b) => BorrowedTerm::BlankNode(b),
            DecodedSlot::BlankBuf => {
                BorrowedTerm::BlankNode(val_buf.strip_prefix("_:").unwrap_or(val_buf))
            }
            DecodedSlot::LitSimpleSlice(v) => BorrowedTerm::Literal(BorrowedLiteral::Simple(v)),
            DecodedSlot::LitLangSlice(v, l, d) => {
                BorrowedTerm::Literal(BorrowedLiteral::LanguageTagged {
                    value: v,
                    language: l,
                    direction: d,
                })
            }
            DecodedSlot::LitLangBuf(v, d) => {
                BorrowedTerm::Literal(BorrowedLiteral::LanguageTagged {
                    value: v,
                    language: lang_buf,
                    direction: d,
                })
            }
            DecodedSlot::LitTypedSlice(v, dt) => BorrowedTerm::Literal(BorrowedLiteral::Typed {
                value: v,
                datatype: dt,
            }),
            DecodedSlot::LitTypedDtBuf(v) => BorrowedTerm::Literal(BorrowedLiteral::Typed {
                value: v,
                datatype: dt_buf,
            }),
            DecodedSlot::LitValBuf(dt) => BorrowedTerm::Literal(BorrowedLiteral::Typed {
                value: val_buf,
                datatype: dt,
            }),
        }
    }
}

struct ThriftReader<R> {
    r: BufReader<R>,
}

impl<R: Read> ThriftReader<R> {
    fn new(r: R) -> Self {
        ThriftReader {
            r: BufReader::with_capacity(64 << 10, r),
        }
    }

    #[inline]
    fn at_end(&mut self) -> Res<bool> {
        if !self.r.buffer().is_empty() {
            return Ok(false);
        }
        Ok(self.r.fill_buf()?.is_empty())
    }

    #[inline]
    fn byte(&mut self) -> Res<u8> {
        let buf = self.r.buffer();
        if !buf.is_empty() {
            let b = buf[0];
            self.r.consume(1);
            return Ok(b);
        }
        self.byte_slow()
    }

    #[cold]
    fn byte_slow(&mut self) -> Res<u8> {
        let buf = self.r.fill_buf()?;
        if buf.is_empty() {
            return bad("truncated RDF Thrift body");
        }
        let b = buf[0];
        self.r.consume(1);
        Ok(b)
    }

    #[inline]
    fn varint(&mut self) -> Res<u64> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        let mut v = u64::from(first & 0x7f);
        for shift in (7..63).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        // the tenth byte holds the last bit
        match self.byte()? {
            b @ 0..=1 => Ok(v | u64::from(b) << 63),
            _ => bad("malformed varint in RDF Thrift body"),
        }
    }

    #[inline]
    fn zigzag(&mut self) -> Res<i64> {
        let v = self.varint()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    fn skip_binary(&mut self) -> Res<()> {
        let mut remaining = self.varint()?;
        if remaining > MAX_STRING {
            return bad("string too long in RDF Thrift body");
        }
        while remaining > 0 {
            let buf = self.r.fill_buf()?;
            if buf.is_empty() {
                return bad("truncated RDF Thrift body");
            }
            let take = (buf.len() as u64).min(remaining) as usize;
            self.r.consume(take);
            remaining -= take as u64;
        }
        Ok(())
    }

    #[inline]
    fn string(&mut self) -> Res<String> {
        let n = self.varint()?;
        if n > MAX_STRING {
            return bad("string too long in RDF Thrift body");
        }
        let n_usize = n as usize;
        let buf = self.r.buffer();
        if buf.len() >= n_usize {
            let s = std::str::from_utf8(&buf[..n_usize])
                .map_err(|_| DecodeError("invalid UTF-8 in RDF Thrift body".into()))?
                .to_owned();
            self.r.consume(n_usize);
            return Ok(s);
        }
        self.string_slow(n)
    }

    #[cold]
    fn string_slow(&mut self, n: u64) -> Res<String> {
        let mut raw = Vec::with_capacity((n as usize).min(64 << 10));
        (&mut self.r).take(n).read_to_end(&mut raw)?;
        if raw.len() as u64 != n {
            return bad("truncated RDF Thrift body");
        }
        String::from_utf8(raw).map_err(|_| DecodeError("invalid UTF-8 in RDF Thrift body".into()))
    }

    /// The next field of a struct (`None` at its end): its id and type.
    #[inline]
    fn field(&mut self, last: &mut i16) -> Res<Option<(i16, u8)>> {
        let b = self.byte()?;
        if b == 0 {
            return Ok(None);
        }
        let ty = b & 0x0f;
        let delta = (b >> 4) as i16;
        let id = if delta == 0 {
            i16::try_from(self.zigzag()?).ok()
        } else {
            last.checked_add(delta)
        };
        let Some(id) = id else {
            return bad("a field id out of range in RDF Thrift body");
        };
        *last = id;
        Ok(Some((id, ty)))
    }

    fn skip(&mut self, ty: u8, depth: usize) -> Res<()> {
        if depth > MAX_DEPTH {
            return bad("RDF Thrift body nests too deeply");
        }
        match ty {
            ttype::TRUE | ttype::FALSE => {}
            ttype::BYTE => {
                self.byte()?;
            }
            ttype::I16 | ttype::I32 | ttype::I64 => {
                self.varint()?;
            }
            ttype::DOUBLE => {
                let mut b = [0u8; 8];
                self.r.read_exact(&mut b)?;
            }
            ttype::BINARY => {
                self.skip_binary()?;
            }
            ttype::LIST | ttype::SET => {
                let (n, et) = self.list_header()?;
                for _ in 0..n {
                    self.skip_element(et, depth + 1)?;
                }
            }
            ttype::MAP => {
                let n = self.varint()?;
                if n > 0 {
                    let kv = self.byte()?;
                    for _ in 0..n {
                        self.skip_element(kv >> 4, depth + 1)?;
                        self.skip_element(kv & 0x0f, depth + 1)?;
                    }
                }
            }
            ttype::STRUCT => {
                let mut last = 0;
                while let Some((_, t)) = self.field(&mut last)? {
                    self.skip(t, depth + 1)?;
                }
            }
            t => return bad(format!("unknown Thrift type {t} in RDF Thrift body")),
        }
        Ok(())
    }

    /// Skip an element of a list, a set or a map. A boolean, which a struct holds in its
    /// field header, is a byte here, so every element reads input and a container cannot
    /// outlast the body.
    fn skip_element(&mut self, ty: u8, depth: usize) -> Res<()> {
        if ty == ttype::TRUE || ty == ttype::FALSE {
            self.byte()?;
            return Ok(());
        }
        self.skip(ty, depth)
    }

    fn list_header(&mut self) -> Res<(u64, u8)> {
        let b = self.byte()?;
        let n = (b >> 4) as u64;
        let n = if n == 15 { self.varint()? } else { n };
        Ok((n, b & 0x0f))
    }

    fn double(&mut self) -> Res<f64> {
        let mut b = [0u8; 8];
        self.r.read_exact(&mut b)?;
        Ok(f64::from_le_bytes(b))
    }

    #[inline]
    fn single_string(&mut self, depth: usize) -> Res<String> {
        let mut out = String::new();
        let mut last = 0;
        while let Some((id, ty)) = self.field(&mut last)? {
            if id == 1 && ty == ttype::BINARY {
                out = self.string()?;
            } else {
                self.skip(ty, depth + 1)?;
            }
        }
        Ok(out)
    }

    #[inline]
    fn pair_strings(&mut self, depth: usize) -> Res<(String, String)> {
        let (mut a, mut b) = (String::new(), String::new());
        let mut last = 0;
        while let Some((id, ty)) = self.field(&mut last)? {
            match (id, ty) {
                (1, ttype::BINARY) => a = self.string()?,
                (2, ttype::BINARY) => b = self.string()?,
                _ => self.skip(ty, depth + 1)?,
            }
        }
        Ok((a, b))
    }

    fn term(&mut self, terms: &mut Terms, depth: usize) -> Res<Term> {
        if depth > MAX_DEPTH {
            return bad("RDF Thrift body nests too deeply");
        }
        let mut last = 0;
        let mut term: Option<Term> = None;
        while let Some((id, ty)) = self.field(&mut last)? {
            let t = match (id, ty) {
                (1, ttype::STRUCT) => {
                    let s = self.single_string(depth)?;
                    terms.iri(s)?
                }
                (2, ttype::STRUCT) => {
                    let l = self.single_string(depth)?;
                    Term::BlankNode(terms.bnode(l)?)
                }
                (3, ttype::STRUCT) => self.literal(terms, depth)?,
                (4, ttype::STRUCT) => {
                    let (p, l) = self.pair_strings(depth)?;
                    terms.prefix_name(&p, &l)?
                }
                (5, ttype::STRUCT) => {
                    self.skip(ty, depth)?;
                    return bad("a variable in RDF data");
                }
                (6, ttype::STRUCT) => {
                    self.skip(ty, depth)?;
                    return bad("ANY in RDF data");
                }
                (7, ttype::STRUCT) => {
                    self.skip(ty, depth)?;
                    return bad("an undefined term in RDF data");
                }
                (8, ttype::STRUCT) => {
                    self.skip(ty, depth)?;
                    return bad("a repeated term in RDF data");
                }
                (9, ttype::STRUCT) => {
                    let [s, p, o, _] = self.statement(terms, depth + 1)?;
                    let (Some(s), Some(p), Some(o)) = (s, p, o) else {
                        return bad("a missing term in triple term");
                    };
                    Term::Triple(Box::new(Terms::make_triple(s, p, o)?))
                }
                (10, ttype::I64) => {
                    let i = self.zigzag()?;
                    Term::Literal(Literal::new_typed_literal(i.to_string(), xsd::INTEGER))
                }
                (11, ttype::DOUBLE) => {
                    let d = self.double()?;
                    Term::Literal(Literal::new_typed_literal(double_lexical(d), xsd::DOUBLE))
                }
                (12, ttype::STRUCT) => {
                    let (mut value, mut scale) = (0i64, 0i64);
                    let mut l = 0;
                    while let Some((fid, fty)) = self.field(&mut l)? {
                        match (fid, fty) {
                            (1, ttype::I64) => value = self.zigzag()?,
                            (2, ttype::I32) => scale = self.zigzag()?,
                            _ => self.skip(fty, depth + 1)?,
                        }
                    }
                    Term::Literal(Literal::new_typed_literal(
                        decimal_lexical(value, scale)?,
                        xsd::DECIMAL,
                    ))
                }
                _ => {
                    self.skip(ty, depth)?;
                    continue;
                }
            };
            term = Some(t);
        }
        term.ok_or_else(|| DecodeError("an empty term in RDF Thrift body".into()))
    }

    fn literal(&mut self, terms: &Terms, depth: usize) -> Res<Term> {
        let (mut lex, mut lang, mut dir, mut datatype, mut dt_prefix) =
            (String::new(), None, None, None, None);
        let mut last = 0;
        while let Some((id, ty)) = self.field(&mut last)? {
            match (id, ty) {
                (1, ttype::BINARY) => lex = self.string()?,
                (2, ttype::BINARY) => lang = Some(self.string()?),
                (3, ttype::BINARY) => datatype = Some(self.string()?),
                (5, ttype::BINARY) => dir = Some(self.string()?),
                (4, ttype::STRUCT) => {
                    dt_prefix = Some(self.pair_strings(depth + 1)?);
                }
                _ => self.skip(ty, depth + 1)?,
            }
        }
        terms.literal(
            lex,
            lang,
            dir.as_deref(),
            datatype,
            dt_prefix.as_ref().map(|(p, l)| (p.as_str(), l.as_str())),
        )
    }

    /// An `RDF_Triple` or `RDF_Quad`: S, P, O and G.
    fn statement(&mut self, terms: &mut Terms, depth: usize) -> Res<[Option<Term>; 4]> {
        let mut out = [None, None, None, None];
        let mut last = 0;
        while let Some((id, ty)) = self.field(&mut last)? {
            match (id, ty) {
                (1..=4, ttype::STRUCT) => {
                    out[id as usize - 1] = Some(self.term(terms, depth + 1)?);
                }
                _ => self.skip(ty, depth)?,
            }
        }
        Ok(out)
    }

    fn read_stream(&mut self, sink: &mut dyn FnMut(Quad) -> Res<()>) -> Res<()> {
        self.read_stream_with_labels(sink, false)
    }

    fn read_stream_with_labels(
        &mut self,
        sink: &mut dyn FnMut(Quad) -> Res<()>,
        stored_labels: bool,
    ) -> Res<()> {
        let mut terms = Terms {
            stored_labels,
            ..Default::default()
        };
        while !self.at_end()? {
            let mut last = 0;
            while let Some((id, ty)) = self.field(&mut last)? {
                match (id, ty) {
                    (1, ttype::STRUCT) if stored_labels => {
                        // SPKX stores prefixes once in its header. Reject a
                        // declaration before decoding or retaining its strings.
                        return bad("prefix declaration in archive data block");
                    }
                    (1, ttype::STRUCT) => {
                        let (p, ns) = self.pair_strings(0)?;
                        terms.prefixes.insert(p, ns);
                    }
                    (2 | 3, ttype::STRUCT) => {
                        let [s, p, o, g] = self.statement(&mut terms, 0)?;
                        let (Some(s), Some(p), Some(o)) = (s, p, o) else {
                            return bad("a statement without subject, predicate or object");
                        };
                        sink(Terms::make_quad(s, p, o, g)?)?;
                    }
                    _ => self.skip(ty, 0)?,
                }
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ Protobuf ------

struct ProtoReader<R> {
    r: BufReader<R>,
}

/// A protobuf message being read from a slice.
struct Msg<'a> {
    b: &'a [u8],
}

enum Field<'a> {
    Varint(u64),
    Fixed64([u8; 8]),
    Bytes(&'a [u8]),
    Fixed32,
}

#[inline]
fn proto_varint(b: &mut &[u8]) -> Res<u64> {
    let Some((&first, rest)) = b.split_first() else {
        return bad("truncated RDF Protobuf message");
    };
    *b = rest;
    if first < 0x80 {
        return Ok(u64::from(first));
    }
    let mut v = u64::from(first & 0x7f);
    for shift in (7..64).step_by(7) {
        let Some((&x, rest)) = b.split_first() else {
            return bad("truncated RDF Protobuf message");
        };
        *b = rest;
        // the tenth byte holds the last bit
        if shift == 63 && x > 1 {
            break;
        }
        v |= u64::from(x & 0x7f) << shift;
        if x & 0x80 == 0 {
            return Ok(v);
        }
    }
    bad("malformed varint in RDF Protobuf body")
}

#[inline]
fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

impl<'a> Msg<'a> {
    #[inline]
    fn next(&mut self) -> Res<Option<(u64, Field<'a>)>> {
        if self.b.is_empty() {
            return Ok(None);
        }
        let key = proto_varint(&mut self.b)?;
        let field = match key & 7 {
            0 => Field::Varint(proto_varint(&mut self.b)?),
            1 => {
                if self.b.len() < 8 {
                    return bad("truncated RDF Protobuf message");
                }
                let (x, rest) = self.b.split_at(8);
                self.b = rest;
                Field::Fixed64(x.try_into().unwrap())
            }
            2 => {
                let n = proto_varint(&mut self.b)? as usize;
                if self.b.len() < n {
                    return bad("truncated RDF Protobuf message");
                }
                let (x, rest) = self.b.split_at(n);
                self.b = rest;
                Field::Bytes(x)
            }
            5 => {
                if self.b.len() < 4 {
                    return bad("truncated RDF Protobuf message");
                }
                self.b = &self.b[4..];
                Field::Fixed32
            }
            w => return bad(format!("unsupported protobuf wire type {w}")),
        };
        Ok(Some((key >> 3, field)))
    }
}

#[inline]
fn utf8_str(b: &[u8]) -> Res<&str> {
    std::str::from_utf8(b).map_err(|_| DecodeError("invalid UTF-8 in RDF Protobuf body".into()))
}

#[inline]
fn proto_single_str(b: &[u8]) -> Res<&str> {
    let mut m = Msg { b };
    let mut s = "";
    while let Some((n, f)) = m.next()? {
        if let (1, Field::Bytes(x)) = (n, f) {
            s = utf8_str(x)?;
        }
    }
    Ok(s)
}

#[inline]
fn proto_pair_str(b: &[u8]) -> Res<(&str, &str)> {
    let mut m = Msg { b };
    let (mut a, mut c) = ("", "");
    while let Some((n, f)) = m.next()? {
        match (n, f) {
            (1, Field::Bytes(x)) => a = utf8_str(x)?,
            (2, Field::Bytes(x)) => c = utf8_str(x)?,
            _ => {}
        }
    }
    Ok((a, c))
}

fn proto_term(terms: &mut Terms, b: &[u8], depth: usize) -> Res<Term> {
    if depth > MAX_DEPTH {
        return bad("RDF Protobuf body nests too deeply");
    }
    let mut m = Msg { b };
    let mut term = None;
    while let Some((n, f)) = m.next()? {
        let t = match (n, f) {
            (1, Field::Bytes(x)) => terms.iri_str(proto_single_str(x)?)?,
            (2, Field::Bytes(x)) => Term::BlankNode(terms.bnode_str(proto_single_str(x)?)?),
            (3, Field::Bytes(x)) => proto_literal(terms, x)?,
            (4, Field::Bytes(x)) => {
                let (p, l) = proto_pair_str(x)?;
                terms.prefix_name(p, l)?
            }
            (5, _) => return bad("a variable in RDF data"),
            (6, Field::Bytes(x)) => {
                let [s, p, o, _] = proto_statement(terms, x, depth + 1)?;
                let (Some(s), Some(p), Some(o)) = (s, p, o) else {
                    return bad("a missing term in triple term");
                };
                Term::Triple(Box::new(Terms::make_triple(s, p, o)?))
            }
            (7, _) => return bad("ANY in RDF data"),
            (8, _) => return bad("an undefined term in RDF data"),
            (9, _) => return bad("a repeated term in RDF data"),
            (20, Field::Varint(v)) => Term::Literal(Literal::new_typed_literal(
                unzigzag(v).to_string(),
                xsd::INTEGER,
            )),
            (21, Field::Fixed64(x)) => Term::Literal(Literal::new_typed_literal(
                double_lexical(f64::from_le_bytes(x)),
                xsd::DOUBLE,
            )),
            (22, Field::Bytes(x)) => {
                let mut d = Msg { b: x };
                let (mut value, mut scale) = (0i64, 0i64);
                while let Some((dn, df)) = d.next()? {
                    match (dn, df) {
                        (1, Field::Varint(v)) => value = unzigzag(v),
                        (2, Field::Varint(v)) => scale = unzigzag(v),
                        _ => {}
                    }
                }
                Term::Literal(Literal::new_typed_literal(
                    decimal_lexical(value, scale)?,
                    xsd::DECIMAL,
                ))
            }
            _ => continue,
        };
        term = Some(t);
    }
    term.ok_or_else(|| DecodeError("an empty term in RDF Protobuf body".into()))
}

fn proto_literal(terms: &Terms, b: &[u8]) -> Res<Term> {
    let mut m = Msg { b };
    let (mut lex, mut lang, mut dir, mut datatype, mut dt_prefix) = ("", None, None, None, None);
    while let Some((n, f)) = m.next()? {
        match (n, f) {
            (1, Field::Bytes(x)) => lex = utf8_str(x)?,
            (2, Field::Bytes(x)) => lang = Some(utf8_str(x)?),
            (5, Field::Bytes(x)) => {
                let ld = utf8_str(x)?;
                match ld.split_once("--") {
                    Some((l, d)) => {
                        lang = Some(l);
                        dir = Some(d);
                    }
                    None => return bad(format!("invalid language and direction '{ld}'")),
                }
            }
            (3, Field::Bytes(x)) => datatype = Some(utf8_str(x)?),
            (4, Field::Bytes(x)) => {
                dt_prefix = Some(proto_pair_str(x)?);
            }
            _ => {}
        }
    }
    terms.literal(
        lex.to_owned(),
        lang.map(str::to_owned),
        dir,
        datatype.map(str::to_owned),
        dt_prefix,
    )
}

fn proto_statement(terms: &mut Terms, b: &[u8], depth: usize) -> Res<[Option<Term>; 4]> {
    let mut m = Msg { b };
    let mut out = [None, None, None, None];
    while let Some((n, f)) = m.next()? {
        if let (1..=4, Field::Bytes(x)) = (n, f) {
            out[n as usize - 1] = Some(proto_term(terms, x, depth + 1)?);
        }
    }
    Ok(out)
}

impl<R: Read> ProtoReader<R> {
    fn new(r: R) -> Self {
        ProtoReader {
            r: BufReader::with_capacity(64 << 10, r),
        }
    }

    #[inline]
    fn byte(&mut self) -> Res<u8> {
        let buf = self.r.buffer();
        if !buf.is_empty() {
            let b = buf[0];
            self.r.consume(1);
            return Ok(b);
        }
        let buf = self.r.fill_buf()?;
        if buf.is_empty() {
            return bad("truncated RDF Protobuf body");
        }
        let b = buf[0];
        self.r.consume(1);
        Ok(b)
    }

    /// The next length-delimited message, `false` at the end.
    fn message(&mut self, buf: &mut Vec<u8>) -> Res<bool> {
        if self.r.buffer().is_empty() && self.r.fill_buf()?.is_empty() {
            return Ok(false);
        }
        let first = self.byte()?;
        let n = if first < 0x80 {
            u64::from(first)
        } else {
            let mut v = u64::from(first & 0x7f);
            let mut shift = 7;
            loop {
                let b = self.byte()?;
                // the tenth byte holds the last bit
                if shift == 63 && b > 1 {
                    return bad("malformed varint in RDF Protobuf body");
                }
                v |= u64::from(b & 0x7f) << shift;
                if b & 0x80 == 0 {
                    break v;
                }
                shift += 7;
            }
        };
        if n > MAX_STRING {
            return bad("message too long in RDF Protobuf body");
        }
        let n_usize = n as usize;
        buf.clear();
        let avail = self.r.buffer();
        if avail.len() >= n_usize {
            buf.extend_from_slice(&avail[..n_usize]);
            self.r.consume(n_usize);
            return Ok(true);
        }
        buf.reserve(n_usize.min(64 << 10));
        (&mut self.r).take(n).read_to_end(buf)?;
        if buf.len() as u64 != n {
            return bad("truncated RDF Protobuf body");
        }
        Ok(true)
    }

    fn read_stream(&mut self, sink: &mut dyn FnMut(Quad) -> Res<()>) -> Res<()> {
        let mut terms = Terms::default();
        let mut buf = Vec::with_capacity(1024);
        while self.message(&mut buf)? {
            let mut m = Msg { b: &buf };
            while let Some((n, f)) = m.next()? {
                match (n, f) {
                    (1, Field::Bytes(x)) => {
                        let (p, ns) = proto_pair_str(x)?;
                        terms.prefixes.insert(p.to_owned(), ns.to_owned());
                    }
                    (2 | 3, Field::Bytes(x)) => {
                        let [s, p, o, g] = proto_statement(&mut terms, x, 0)?;
                        let (Some(s), Some(p), Some(o)) = (s, p, o) else {
                            return bad("a statement without subject, predicate or object");
                        };
                        sink(Terms::make_quad(s, p, o, g)?)?;
                    }
                    // the base IRI: Jena resolves nothing against it either
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ RDF/JSON ------

fn read_rdf_json(input: impl Read, sink: &mut dyn FnMut(Quad) -> Res<()>) -> Res<()> {
    rdf_json::read(input, sink)
}

/// Consume the nested subject/predicate/object containers without retaining them.
/// Repeated container keys (nonconforming RDF/JSON) contribute every statement; term
/// fields retain the old last-value behavior. No graph-wide key set is allocated.
mod rdf_json {
    use super::*;
    use serde::de::{
        self, Deserialize, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor,
    };
    use std::fmt;

    struct Context<'a> {
        terms: Terms,
        sink: &'a mut dyn FnMut(Quad) -> Res<()>,
        failure: Option<DecodeError>,
    }

    impl Context<'_> {
        fn parse_subject<E: de::Error>(&mut self, s: &str) -> Result<NamedOrBlankNode, E> {
            let res = match s.strip_prefix("_:") {
                Some(label) => self.terms.bnode_str(label).map(NamedOrBlankNode::BlankNode),
                None => Terms::named_node_str(s).map(NamedOrBlankNode::NamedNode),
            };
            res.map_err(|error| {
                let message = error.to_string();
                self.failure = Some(error);
                E::custom(message)
            })
        }

        fn parse_predicate<E: de::Error>(&mut self, p: &str) -> Result<NamedNode, E> {
            Terms::named_node_str(p).map_err(|error| {
                let message = error.to_string();
                self.failure = Some(error);
                E::custom(message)
            })
        }

        fn emit<E: de::Error>(
            &mut self,
            subject: NamedOrBlankNode,
            predicate: NamedNode,
            object: JsonObject,
        ) -> Result<(), E> {
            let obj_term = match object {
                JsonObject::Uri(v) => self.terms.iri(v),
                JsonObject::BNode(l) => self.terms.bnode(l).map(Term::BlankNode),
                JsonObject::Literal {
                    lex,
                    lang,
                    dir,
                    datatype,
                } => self
                    .terms
                    .literal(lex, lang, dir.as_deref(), datatype, None),
            };
            let result = obj_term.and_then(|object| {
                (self.sink)(Quad {
                    subject,
                    predicate,
                    object,
                    graph_name: GraphName::DefaultGraph,
                })
            });
            result.map_err(|error| {
                let message = error.to_string();
                self.failure = Some(error);
                E::custom(message)
            })
        }
    }

    enum JsonObject {
        Uri(String),
        BNode(String),
        Literal {
            lex: String,
            lang: Option<String>,
            dir: Option<String>,
            datatype: Option<String>,
        },
    }

    struct Subjects<'a, 'sink>(&'a mut Context<'sink>);

    impl<'de> DeserializeSeed<'de> for Subjects<'_, '_> {
        type Value = ();
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            d.deserialize_map(self)
        }
    }

    impl<'de> Visitor<'de> for Subjects<'_, '_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("RDF/JSON: the document is not an object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(subject) = map.next_key::<String>()? {
                let mut parsed_subject = None;
                map.next_value_seed(Predicates {
                    context: self.0,
                    subject: &subject,
                    parsed_subject: &mut parsed_subject,
                })?;
            }
            Ok(())
        }
    }

    struct Predicates<'a, 'sink> {
        context: &'a mut Context<'sink>,
        subject: &'a str,
        parsed_subject: &'a mut Option<NamedOrBlankNode>,
    }

    impl<'de> DeserializeSeed<'de> for Predicates<'_, '_> {
        type Value = ();
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            d.deserialize_map(self)
        }
    }

    impl<'de> Visitor<'de> for Predicates<'_, '_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                f,
                "RDF/JSON: the value of subject {} is not an object",
                self.subject
            )
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(predicate) = map.next_key::<String>()? {
                map.next_value_seed(Objects {
                    context: self.context,
                    subject: self.subject,
                    parsed_subject: self.parsed_subject,
                    predicate: &predicate,
                })?;
            }
            Ok(())
        }
    }

    struct Objects<'a, 'sink> {
        context: &'a mut Context<'sink>,
        subject: &'a str,
        parsed_subject: &'a mut Option<NamedOrBlankNode>,
        predicate: &'a str,
    }

    impl<'de> DeserializeSeed<'de> for Objects<'_, '_> {
        type Value = ();
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            d.deserialize_seq(self)
        }
    }

    impl<'de> Visitor<'de> for Objects<'_, '_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                f,
                "RDF/JSON: the value of predicate {} is not an array",
                self.predicate
            )
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            let mut parsed_pred: Option<NamedNode> = None;
            while let Some(object) = seq.next_element::<Object>()? {
                let subj = match self.parsed_subject {
                    Some(s) => s.clone(),
                    None => {
                        let s = self.context.parse_subject(self.subject)?;
                        *self.parsed_subject = Some(s.clone());
                        s
                    }
                };
                let pred = match &parsed_pred {
                    Some(p) => p.clone(),
                    None => {
                        let p = self.context.parse_predicate(self.predicate)?;
                        parsed_pred = Some(p.clone());
                        p
                    }
                };
                self.context.emit(subj, pred, object.0)?;
            }
            Ok(())
        }
    }

    /// Zero-allocation field key recognizer for RDF/JSON object maps.
    enum FieldKey {
        Value,
        Type,
        Lang,
        Direction,
        Datatype,
        Other,
    }

    impl<'de> Deserialize<'de> for FieldKey {
        fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct KeyVisitor;
            impl Visitor<'_> for KeyVisitor {
                type Value = FieldKey;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a string field name")
                }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<FieldKey, E> {
                    Ok(match v {
                        "value" => FieldKey::Value,
                        "type" => FieldKey::Type,
                        "lang" => FieldKey::Lang,
                        "direction" => FieldKey::Direction,
                        "datatype" => FieldKey::Datatype,
                        _ => FieldKey::Other,
                    })
                }
            }
            d.deserialize_str(KeyVisitor)
        }
    }

    /// Preserve `Value::as_str` for known fields while discarding other JSON values
    /// incrementally. Even a large extension field must not become a retained tree.
    struct StringField(Option<String>);

    impl<'de> Deserialize<'de> for StringField {
        fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_any(StringField(None))
        }
    }

    impl<'de> Visitor<'de> for StringField {
        type Value = StringField;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON value")
        }
        fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
            Ok(StringField(Some(value.to_owned())))
        }
        fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
            Ok(StringField(Some(value)))
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(self)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(self)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(self)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(self)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(self)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(self)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(self)
        }
    }

    struct Object(JsonObject);

    impl<'de> Deserialize<'de> for Object {
        fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct Fields;
            impl<'de> Visitor<'de> for Fields {
                type Value = Object;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("RDF/JSON: an object without value")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Object, A::Error> {
                    let (mut value, mut kind, mut lang, mut dir, mut datatype) =
                        (None, None, None, None, None);
                    while let Some(key) = map.next_key::<FieldKey>()? {
                        let field = match key {
                            FieldKey::Value => &mut value,
                            FieldKey::Type => &mut kind,
                            FieldKey::Lang => &mut lang,
                            FieldKey::Direction => &mut dir,
                            FieldKey::Datatype => &mut datatype,
                            FieldKey::Other => {
                                map.next_value::<IgnoredAny>()?;
                                continue;
                            }
                        };
                        *field = map.next_value::<StringField>()?.0;
                    }
                    let value = value
                        .ok_or_else(|| de::Error::custom("RDF/JSON: an object without value"))?;
                    Ok(Object(match kind.as_deref() {
                        Some("uri") => JsonObject::Uri(value),
                        Some("bnode") => {
                            let b = match value.strip_prefix("_:") {
                                Some(stripped) => stripped.to_owned(),
                                None => value,
                            };
                            JsonObject::BNode(b)
                        }
                        Some("literal") => JsonObject::Literal {
                            lex: value,
                            lang,
                            dir,
                            datatype,
                        },
                        kind => {
                            return Err(de::Error::custom(format!(
                                "RDF/JSON: unknown object type {kind:?}"
                            )));
                        }
                    }))
                }
            }
            d.deserialize_map(Fields)
        }
    }

    pub(super) fn read(input: impl Read, sink: &mut dyn FnMut(Quad) -> Res<()>) -> Res<()> {
        let mut context = Context {
            terms: Terms::default(),
            sink,
            failure: None,
        };
        let mut reader =
            serde_json::Deserializer::from_reader(BufReader::with_capacity(64 << 10, input));
        Subjects(&mut context)
            .deserialize(&mut reader)
            .and_then(|()| reader.end())
            .map_err(|error| {
                context
                    .failure
                    .take()
                    .unwrap_or_else(|| DecodeError(format!("invalid RDF/JSON: {error}")))
            })
    }
}

// ------------------------------------------------------------------- writers ------

/// Writes Thrift compact-protocol values into a reusable single-statement byte buffer
/// before flushing to `W`.
struct TOut<W> {
    w: W,
    buf: Vec<u8>,
    /// the last field id of each open struct (inline for normal nesting depth)
    inline: [i16; 8],
    depth: usize,
    overflow: Vec<i16>,
}

impl<W: Write> TOut<W> {
    fn new(w: W) -> Self {
        TOut {
            w,
            buf: Vec::new(),
            inline: [0; 8],
            depth: 1,
            overflow: Vec::new(),
        }
    }

    #[inline]
    fn flush_buf(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            let r = self.w.write_all(&self.buf);
            self.buf.clear();
            r?;
        }
        Ok(())
    }

    #[inline]
    fn varint(&mut self, mut v: u64) {
        let mut tmp = [0u8; 10];
        let mut i = 0;
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                tmp[i] = b;
                i += 1;
                break;
            }
            tmp[i] = b | 0x80;
            i += 1;
        }
        self.buf.extend_from_slice(&tmp[..i]);
    }

    #[inline]
    fn zigzag(&mut self, v: i64) {
        self.varint(((v << 1) ^ (v >> 63)) as u64);
    }

    #[inline]
    fn field(&mut self, id: i16, ty: u8) {
        let last = if self.depth <= self.inline.len() {
            &mut self.inline[self.depth - 1]
        } else {
            self.overflow.last_mut().expect("an open struct")
        };
        let delta = id - *last;
        *last = id;
        if (1..=15).contains(&delta) {
            self.buf.push(((delta as u8) << 4) | ty);
        } else {
            self.buf.push(ty);
            self.zigzag(i64::from(id));
        }
    }

    #[inline]
    fn begin(&mut self) {
        if self.depth < self.inline.len() {
            self.inline[self.depth] = 0;
        } else {
            self.overflow.push(0);
        }
        self.depth += 1;
    }

    #[inline]
    fn end(&mut self) {
        debug_assert!(self.depth > 0, "closing without an open struct");
        self.depth -= 1;
        if self.depth >= self.inline.len() {
            self.overflow.pop();
        }
        self.buf.push(0);
    }

    #[inline]
    fn string_field(&mut self, id: i16, s: &str) {
        self.field(id, ttype::BINARY);
        self.varint(s.len() as u64);
        self.buf.extend_from_slice(s.as_bytes());
    }

    /// A struct field holding one string (`RDF_IRI`, `RDF_BNode`, `RDF_VAR`).
    #[inline]
    fn wrapped_string(&mut self, id: i16, s: &str) {
        self.field(id, ttype::STRUCT);
        self.begin();
        self.string_field(1, s);
        self.end();
    }

    /// An `RDF_Term` (a struct whose one field is the term's kind).
    #[inline]
    fn term(&mut self, t: TermRef<'_>) {
        self.begin();
        match t {
            TermRef::NamedNode(n) => self.wrapped_string(1, n.as_str()),
            TermRef::BlankNode(b) => self.wrapped_string(2, b.as_str()),
            TermRef::Literal(l) => {
                self.field(3, ttype::STRUCT);
                self.begin();
                self.string_field(1, l.value());
                if let Some(lang) = l.language() {
                    self.string_field(2, lang);
                    if let Some(d) = l.direction() {
                        self.string_field(5, direction(d));
                    }
                } else if l.datatype() != xsd::STRING {
                    self.string_field(3, l.datatype().as_str());
                }
                self.end();
            }
            TermRef::Triple(t) => {
                self.field(9, ttype::STRUCT);
                self.triple_body(t.as_ref());
            }
        }
        self.end();
    }

    #[inline]
    fn undef(&mut self) {
        self.begin();
        self.field(7, ttype::STRUCT);
        self.begin();
        self.end();
        self.end();
    }

    /// The fields of an `RDF_Triple` (S, P, O) as a struct.
    #[inline]
    fn triple_body(&mut self, t: TripleRef<'_>) {
        self.begin();
        self.field(1, ttype::STRUCT);
        self.term(t.subject.into());
        self.field(2, ttype::STRUCT);
        self.term(t.predicate.into());
        self.field(3, ttype::STRUCT);
        self.term(t.object);
        self.end();
    }

    #[inline]
    fn reset_struct(&mut self) {
        self.inline[0] = 0;
        self.depth = 1;
        self.overflow.clear();
    }
}

fn direction(d: BaseDirection) -> &'static str {
    match d {
        BaseDirection::Ltr => "ltr",
        BaseDirection::Rtl => "rtl",
    }
}

/// Zero-allocation length calculation and single-pass encoding for RDF Protobuf messages.
#[inline]
fn pb_varint_len(v: u64) -> usize {
    (((64 - v.leading_zeros()).max(1) + 6) / 7) as usize
}

#[inline]
fn pb_bytes_len(field: u64, len: usize) -> usize {
    pb_varint_len((field << 3) | 2) + pb_varint_len(len as u64) + len
}

#[inline]
fn pb_msg_len(field: u64, inner: usize) -> usize {
    pb_varint_len((field << 3) | 2) + pb_varint_len(inner as u64) + inner
}

fn pb_term_inner_len(t: TermRef<'_>) -> usize {
    match t {
        TermRef::NamedNode(n) => pb_msg_len(1, pb_bytes_len(1, n.as_str().len())),
        TermRef::BlankNode(b) => pb_msg_len(2, pb_bytes_len(1, b.as_str().len())),
        TermRef::Literal(l) => {
            let mut inner = pb_bytes_len(1, l.value().len());
            if let Some(lang) = l.language() {
                match l.direction() {
                    Some(d) => inner += pb_bytes_len(5, lang.len() + 2 + direction(d).len()),
                    None => inner += pb_bytes_len(2, lang.len()),
                }
            } else if l.datatype() != xsd::STRING {
                inner += pb_bytes_len(3, l.datatype().as_str().len());
            } else {
                // `simple = true`: tag (9 << 3) + value 1 = 2 bytes
                inner += 2;
            }
            pb_msg_len(3, inner)
        }
        TermRef::Triple(t) => pb_msg_len(6, pb_triple_inner_len(t.as_ref())),
    }
}

fn pb_triple_inner_len(t: TripleRef<'_>) -> usize {
    pb_msg_len(1, pb_term_inner_len(t.subject.into()))
        + pb_msg_len(2, pb_term_inner_len(t.predicate.into()))
        + pb_msg_len(3, pb_term_inner_len(t.object))
}

#[inline]
fn pb_write_varint(b: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            b.push(byte);
            return;
        }
        b.push(byte | 0x80);
    }
}

#[inline]
fn pb_write_bytes(b: &mut Vec<u8>, field: u64, x: &[u8]) {
    pb_write_varint(b, (field << 3) | 2);
    pb_write_varint(b, x.len() as u64);
    b.extend_from_slice(x);
}

#[inline]
fn pb_write_msg_header(b: &mut Vec<u8>, field: u64, inner_len: usize) {
    pb_write_varint(b, (field << 3) | 2);
    pb_write_varint(b, inner_len as u64);
}

fn pb_write_term(b: &mut Vec<u8>, field: u64, t: TermRef<'_>) {
    let inner = pb_term_inner_len(t);
    pb_write_msg_header(b, field, inner);
    match t {
        TermRef::NamedNode(n) => {
            let s = n.as_str().as_bytes();
            pb_write_msg_header(b, 1, pb_bytes_len(1, s.len()));
            pb_write_bytes(b, 1, s);
        }
        TermRef::BlankNode(bn) => {
            let s = bn.as_str().as_bytes();
            pb_write_msg_header(b, 2, pb_bytes_len(1, s.len()));
            pb_write_bytes(b, 1, s);
        }
        TermRef::Literal(l) => {
            let val = l.value().as_bytes();
            let mut lit_inner = pb_bytes_len(1, val.len());
            if let Some(lang) = l.language() {
                match l.direction() {
                    Some(d) => lit_inner += pb_bytes_len(5, lang.len() + 2 + direction(d).len()),
                    None => lit_inner += pb_bytes_len(2, lang.len()),
                }
            } else if l.datatype() != xsd::STRING {
                lit_inner += pb_bytes_len(3, l.datatype().as_str().len());
            } else {
                lit_inner += 2;
            }
            pb_write_msg_header(b, 3, lit_inner);
            pb_write_bytes(b, 1, val);
            if let Some(lang) = l.language() {
                match l.direction() {
                    Some(d) => {
                        let dir = direction(d).as_bytes();
                        let total = lang.len() + 2 + dir.len();
                        pb_write_varint(b, (5 << 3) | 2);
                        pb_write_varint(b, total as u64);
                        b.extend_from_slice(lang.as_bytes());
                        b.extend_from_slice(b"--");
                        b.extend_from_slice(dir);
                    }
                    None => pb_write_bytes(b, 2, lang.as_bytes()),
                }
            } else if l.datatype() != xsd::STRING {
                pb_write_bytes(b, 3, l.datatype().as_str().as_bytes());
            } else {
                pb_write_varint(b, 9 << 3);
                pb_write_varint(b, 1);
            }
        }
        TermRef::Triple(t) => {
            let tr_inner = pb_triple_inner_len(t.as_ref());
            pb_write_msg_header(b, 6, tr_inner);
            pb_write_triple_body(b, t.as_ref());
        }
    }
}

fn pb_write_triple_body(b: &mut Vec<u8>, t: TripleRef<'_>) {
    pb_write_term(b, 1, t.subject.into());
    pb_write_term(b, 2, t.predicate.into());
    pb_write_term(b, 3, t.object);
}

/// Writes triples or quads in one of this module's syntaxes.
pub struct RdfWriter<W: Write> {
    fmt: JenaFormat,
    w: W,
    /// Reusable output buffer for Thrift and Protobuf binary rows.
    buf: Vec<u8>,
    /// RDF/JSON: subject → predicate → objects, written at the end
    json: BTreeMap<String, BTreeMap<String, Vec<serde_json::Value>>>,
    trix: crate::trix::TrixSerializer,
}

impl<W: Write> RdfWriter<W> {
    pub fn new(fmt: JenaFormat, w: W) -> Self {
        RdfWriter {
            fmt,
            w,
            buf: Vec::new(),
            json: BTreeMap::new(),
            trix: crate::trix::TrixSerializer::new(),
        }
    }

    #[inline]
    fn flush_buf(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            let r = self.w.write_all(&self.buf);
            self.buf.clear();
            r?;
        }
        Ok(())
    }

    pub fn triple(&mut self, t: &Triple) -> io::Result<()> {
        self.triple_ref(t.as_ref())
    }

    fn triple_ref(&mut self, t: TripleRef<'_>) -> io::Result<()> {
        match self.fmt {
            JenaFormat::Thrift => {
                let mut o = TOut {
                    w: &mut self.w,
                    buf: std::mem::take(&mut self.buf),
                    inline: [0; 8],
                    depth: 1,
                    overflow: Vec::new(),
                };
                o.field(2, ttype::STRUCT);
                o.triple_body(t);
                o.end();
                let r = o.flush_buf();
                self.buf = o.buf;
                r
            }
            JenaFormat::Protobuf => {
                let triple_len = pb_triple_inner_len(t);
                let row_len = pb_msg_len(2, triple_len);
                pb_write_varint(&mut self.buf, row_len as u64);
                pb_write_msg_header(&mut self.buf, 2, triple_len);
                pb_write_triple_body(&mut self.buf, t);
                self.flush_buf()
            }
            JenaFormat::RdfJson => {
                let s = match t.subject {
                    NamedOrBlankNodeRef::NamedNode(n) => n.as_str().to_string(),
                    NamedOrBlankNodeRef::BlankNode(b) => format!("_:{}", b.as_str()),
                };
                let o = rdf_json_object(t.object)?;
                self.json
                    .entry(s)
                    .or_default()
                    .entry(t.predicate.as_str().to_string())
                    .or_default()
                    .push(o);
                Ok(())
            }
            JenaFormat::TriX => self.trix.triple(&mut self.w, t),
        }
    }

    /// A quad. RDF/JSON holds one graph: the graph name is dropped.
    pub fn quad(&mut self, q: &Quad) -> io::Result<()> {
        self.quad_ref(q.as_ref())
    }

    /// Write a borrowed quad without copying the terms into a temporary triple.
    pub fn quad_ref(&mut self, q: QuadRef<'_>) -> io::Result<()> {
        let t = TripleRef::from(q);
        let g: Option<TermRef<'_>> = match q.graph_name {
            GraphNameRef::DefaultGraph => None,
            GraphNameRef::NamedNode(n) => Some(n.into()),
            GraphNameRef::BlankNode(b) => Some(b.into()),
        };
        match self.fmt {
            JenaFormat::RdfJson => self.triple_ref(t),
            JenaFormat::TriX => self.trix.quad(&mut self.w, q),
            JenaFormat::Thrift => {
                let mut o = TOut {
                    w: &mut self.w,
                    buf: std::mem::take(&mut self.buf),
                    inline: [0; 8],
                    depth: 1,
                    overflow: Vec::new(),
                };
                o.field(3, ttype::STRUCT);
                o.begin();
                o.field(1, ttype::STRUCT);
                o.term(t.subject.into());
                o.field(2, ttype::STRUCT);
                o.term(t.predicate.into());
                o.field(3, ttype::STRUCT);
                o.term(t.object);
                if let Some(g) = g {
                    o.field(4, ttype::STRUCT);
                    o.term(g);
                }
                o.end();
                o.end();
                let r = o.flush_buf();
                self.buf = o.buf;
                r
            }
            JenaFormat::Protobuf => {
                let mut quad_len = pb_triple_inner_len(t);
                if let Some(g) = g {
                    quad_len += pb_msg_len(4, pb_term_inner_len(g));
                }
                let row_len = pb_msg_len(3, quad_len);
                pb_write_varint(&mut self.buf, row_len as u64);
                pb_write_msg_header(&mut self.buf, 3, quad_len);
                pb_write_triple_body(&mut self.buf, t);
                if let Some(g) = g {
                    pb_write_term(&mut self.buf, 4, g);
                }
                self.flush_buf()
            }
        }
    }

    pub fn finish(self) -> io::Result<W> {
        self.finish_counted(|_| {})
    }

    /// [`finish`](Self::finish), calling `done` with the number of triples of each
    /// RDF/JSON subject once its bytes are written, so that a caller can count the
    /// triples that a writer failing partway, or on its flush, took.
    pub fn finish_counted(mut self, mut done: impl FnMut(u64)) -> io::Result<W> {
        self.flush_buf()?;
        if self.fmt == JenaFormat::RdfJson {
            // the bytes of `serde_json::to_writer` on the whole map, one subject at a time
            self.w.write_all(b"{")?;
            for (i, (s, preds)) in std::mem::take(&mut self.json).into_iter().enumerate() {
                if i > 0 {
                    self.w.write_all(b",")?;
                }
                serde_json::to_writer(&mut self.w, &s).map_err(io::Error::other)?;
                self.w.write_all(b":")?;
                let n = preds.values().map(|os| os.len() as u64).sum();
                serde_json::to_writer(&mut self.w, &preds).map_err(io::Error::other)?;
                done(n);
            }
            self.w.write_all(b"}")?;
        }
        if self.fmt == JenaFormat::TriX {
            self.trix.finish(&mut self.w)?;
        }
        self.w.flush()?;
        Ok(self.w)
    }
}

fn rdf_json_object(t: TermRef<'_>) -> io::Result<serde_json::Value> {
    use serde_json::json;
    Ok(match t {
        TermRef::NamedNode(n) => json!({ "type": "uri", "value": n.as_str() }),
        TermRef::BlankNode(b) => json!({ "type": "bnode", "value": format!("_:{}", b.as_str()) }),
        TermRef::Literal(l) => {
            let mut o = serde_json::Map::new();
            o.insert("type".into(), "literal".into());
            o.insert("value".into(), l.value().into());
            if let Some(lang) = l.language() {
                o.insert("lang".into(), lang.into());
                if let Some(d) = l.direction() {
                    o.insert("direction".into(), direction(d).into());
                }
            } else {
                o.insert("datatype".into(), l.datatype().as_str().into());
            }
            serde_json::Value::Object(o)
        }
        TermRef::Triple(_) => {
            return Err(crate::Unrepresentable::error(
                io::ErrorKind::Other,
                "RDF/JSON cannot hold a triple term",
            ));
        }
    })
}

/// SPARQL results in Jena's Thrift encoding (`application/sparql-results+thrift`): an
/// `RDF_VarTuple` of the variables, then an `RDF_DataTuple` per row.
pub struct ThriftResults<W: Write> {
    out: TOut<W>,
}

pub const RESULTS_THRIFT: &str = "application/sparql-results+thrift";

impl<W: Write> ThriftResults<W> {
    pub fn new(w: W, vars: &[String]) -> io::Result<Self> {
        let mut out = TOut::new(w);
        out.field(1, ttype::LIST);
        list_header(&mut out, vars.len(), ttype::STRUCT);
        for v in vars {
            out.begin();
            out.string_field(1, v);
            out.end();
        }
        out.end();
        out.flush_buf()?;
        Ok(ThriftResults { out })
    }

    /// Resume writing `RDF_DataTuple` rows to `w` after the `RDF_VarTuple` header has
    /// already been emitted.
    #[doc(hidden)]
    pub fn resume(w: W) -> Self {
        ThriftResults { out: TOut::new(w) }
    }

    pub fn row(&mut self, row: &[Option<Term>]) -> io::Result<()> {
        self.row_cells(row.len(), row.iter().map(Option::as_ref))
    }

    /// A row of `width` cells, each a term or unbound. `cells` yields exactly `width`
    /// items.
    pub fn row_cells<'t>(
        &mut self,
        width: usize,
        cells: impl IntoIterator<Item = Option<&'t Term>>,
    ) -> io::Result<()> {
        self.out.reset_struct();
        self.out.begin();
        self.out.field(1, ttype::LIST);
        list_header(&mut self.out, width, ttype::STRUCT);
        for t in cells {
            match t {
                Some(t) => self.out.term(t.as_ref()),
                None => self.out.undef(),
            }
        }
        self.out.end();
        self.out.flush_buf()
    }

    /// The writer the rows go to, for a flush between rows.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.out.w
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.out.flush_buf()?;
        self.out.w.flush()?;
        Ok(self.out.w)
    }
}

fn list_header<W: Write>(out: &mut TOut<W>, n: usize, ty: u8) {
    if n < 15 {
        out.buf.push(((n as u8) << 4) | ty);
    } else {
        out.buf.push(0xf0 | ty);
        out.varint(n as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Quad> {
        let ex = |s: &str| NamedNode::new(format!("http://example.org/{s}")).unwrap();
        let b = BlankNode::new("b0").unwrap();
        let t = Triple {
            subject: ex("s").into(),
            predicate: ex("p"),
            object: Literal::new_simple_literal("x").into(),
        };
        vec![
            Quad::new(
                ex("s"),
                ex("p"),
                Literal::new_simple_literal("plain"),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                ex("s"),
                ex("p"),
                Literal::new_typed_literal("42", xsd::INTEGER),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                ex("s"),
                ex("p"),
                Literal::new_language_tagged_literal("hola", "es").unwrap(),
                ex("g"),
            ),
            Quad::new(
                b.clone(),
                ex("p"),
                Literal::new_directional_language_tagged_literal("x", "ar", BaseDirection::Rtl)
                    .unwrap(),
                ex("g"),
            ),
            Quad::new(
                b,
                ex("q"),
                Term::Triple(Box::new(t)),
                GraphName::DefaultGraph,
            ),
            Quad::new(ex("s"), ex("p"), ex("o"), BlankNode::new("g1").unwrap()),
        ]
    }

    fn roundtrip(fmt: JenaFormat) {
        let mut w = RdfWriter::new(fmt, Vec::new());
        for q in sample() {
            w.quad(&q).unwrap();
        }
        let bytes = w.finish().unwrap();
        let mut out = Vec::new();
        let n = transcode(fmt, &bytes[..], true, &mut out).unwrap();
        assert_eq!(n, 6);
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("\"42\"^^<http://www.w3.org/2001/XMLSchema#integer>"),
            "{text}"
        );
        assert!(
            text.contains("\"hola\"@es <http://example.org/g>"),
            "{text}"
        );
        assert!(text.contains("\"x\"@ar--rtl"), "{text}");
        assert!(
            text.contains("<<( <http://example.org/s> <http://example.org/p> \"x\" )>>"),
            "{text}"
        );
        // the blank node subject of two quads stays one node
        let bnodes: std::collections::HashSet<&str> = text
            .lines()
            .filter(|l| l.starts_with("_:"))
            .map(|l| l.split(' ').next().unwrap())
            .collect();
        assert_eq!(bnodes.len(), 1, "{text}");
    }

    #[test]
    fn thrift_roundtrip() {
        roundtrip(JenaFormat::Thrift);
    }

    #[test]
    fn protobuf_roundtrip() {
        roundtrip(JenaFormat::Protobuf);
    }

    #[test]
    fn rdf_writer_flushes_each_statement_and_propagates_first_write_error() {
        struct BrokenPipeWriter;
        impl Write for BrokenPipeWriter {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let q = &sample()[0];
        let t = Triple::new(q.subject.clone(), q.predicate.clone(), q.object.clone());
        for fmt in [JenaFormat::Thrift, JenaFormat::Protobuf] {
            // Bytes must reach the sink immediately on each statement, before finish().
            let mut sink = Vec::new();
            let mut w = RdfWriter::new(fmt, &mut sink);
            w.quad(q).unwrap();
            drop(w);
            assert!(
                !sink.is_empty(),
                "{fmt:?} retained bytes across quad() instead of writing to sink"
            );

            let mut sink = Vec::new();
            let mut w = RdfWriter::new(fmt, &mut sink);
            w.triple(&t).unwrap();
            drop(w);
            assert!(
                !sink.is_empty(),
                "{fmt:?} retained bytes across triple() instead of writing to sink"
            );

            // BrokenPipe on first write must fail immediately on quad()/triple().
            let mut bw = RdfWriter::new(fmt, BrokenPipeWriter);
            assert_eq!(bw.quad(q).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
            let mut bw = RdfWriter::new(fmt, BrokenPipeWriter);
            assert_eq!(bw.triple(&t).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        }
    }

    #[test]
    fn rdf_json_roundtrip() {
        let mut w = RdfWriter::new(JenaFormat::RdfJson, Vec::new());
        for q in sample().into_iter().take(4) {
            w.quad(&q).unwrap();
        }
        let bytes = w.finish().unwrap();
        let mut out = Vec::new();
        assert_eq!(
            transcode(JenaFormat::RdfJson, &bytes[..], false, &mut out).unwrap(),
            4
        );
    }

    #[test]
    fn rdf_json_emits_before_reading_the_rest_of_an_object_array() {
        use std::cell::Cell;

        struct Gated<'a> {
            first: &'a [u8],
            rest: &'a [u8],
            emitted: &'a Cell<usize>,
        }
        impl Read for Gated<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if !self.first.is_empty() {
                    return self.first.read(out);
                }
                if self.emitted.get() == 0 {
                    return Err(io::Error::other(
                        "read ahead before emitting the first quad",
                    ));
                }
                self.rest.read(out)
            }
        }
        let emitted = Cell::new(0);
        let input = Gated {
            first: br#"{"http://e/s":{"http://e/p":[{"type":"literal","value":"first"},"#,
            rest: br#"{"type":"literal","value":"second"}]}}"#,
            emitted: &emitted,
        };
        read_rdf_json(input, &mut |_| {
            emitted.set(emitted.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(emitted.get(), 2);
    }

    #[test]
    fn rdf_json_repeated_containers_contribute_all_statements() {
        // The RDF/JSON Note specifies unique container keys. Retain every occurrence
        // leniently, rather than buffering a graph to discard overwritten containers.
        let input = br#"{
            "http://e/s":{"http://e/p":[{"type":"literal","value":"a"}],
                          "http://e/p":[{"type":"literal","value":"b"}]},
            "http://e/s":{"http://e/p":[{"type":"literal","value":"c"}]}
        }"#;
        let mut out = Vec::new();
        assert_eq!(
            transcode(JenaFormat::RdfJson, &input[..], false, &mut out).unwrap(),
            3
        );
        let text = String::from_utf8(out).unwrap();
        for value in ["a", "b", "c"] {
            assert!(text.contains(&format!("\"{value}\"")), "{text}");
        }
    }

    #[test]
    fn rdf_json_term_fields_keep_last_values_and_ignore_extensions() {
        let input = br#"{"_:b":{"http://e/p":[
            {"type":"uri","type":"literal","value":"discarded","value":false,
             "value":"kept","lang":[{"ignored":"extension"}],"datatype":null,
             "other":{"nested":[1,true,null,{"value":"ignored"}]}}
        ],"http://e/q":[{"type":"bnode","value":"_:b"}]}}"#;
        let mut quads = Vec::new();
        read_rdf_json(&input[..], &mut |q| {
            quads.push(q);
            Ok(())
        })
        .unwrap();
        assert_eq!(quads.len(), 2);
        assert_eq!(quads[0].object, Literal::new_simple_literal("kept").into());
        let NamedOrBlankNode::BlankNode(subject) = &quads[0].subject else {
            panic!("expected blank subject");
        };
        assert_eq!(quads[1].subject, quads[0].subject);
        assert_eq!(quads[1].object, Term::BlankNode(subject.clone()));
    }

    #[test]
    fn rdf_json_validates_shapes_terms_and_document_end() {
        for (input, expected) in [
            ("[]", "document is not an object"),
            (
                r#"{"http://e/s":[]}"#,
                "value of subject http://e/s is not an object",
            ),
            (
                r#"{"http://e/s":{"http://e/p":{}}}"#,
                "value of predicate http://e/p is not an array",
            ),
            (
                r#"{"http://e/s":{"http://e/p":[{"type":"literal"}]}}"#,
                "an object without value",
            ),
            (
                r#"{"http://e/s":{"http://e/p":[null]}}"#,
                "an object without value",
            ),
            (
                r#"{"http://e/s":{"http://e/p":[{"type":"literal","value":"x","value":false}]}}"#,
                "an object without value",
            ),
            (
                r#"{"http://e/s":{"http://e/p":[{"type":"literal","type":null,"value":"x"}]}}"#,
                "unknown object type None",
            ),
            (
                r#"{"http://e/s":{"http://e/p":[{"type":"other","value":"x"}]}}"#,
                "unknown object type",
            ),
            (
                r#"{"relative":{"http://e/p":[{"type":"literal","value":"x"}]}}"#,
                "invalid IRI",
            ),
            (
                r#"{"http://e/s":{"relative":[{"type":"literal","value":"x"}]}}"#,
                "invalid IRI",
            ),
            (
                r#"{"http://e/s":{"http://e/p":[{"type":"uri","value":"relative"}]}}"#,
                "invalid IRI",
            ),
            (
                r#"{"http://e/s":{"http://e/p":[{"type":"literal","value":"x","lang":"!"}]}}"#,
                "invalid language tag",
            ),
            (
                r#"{"http://e/s":{"http://e/p":[{"type":"literal","value":"x","datatype":"relative"}]}}"#,
                "invalid datatype IRI",
            ),
            (
                r#"{"http://e/s":{"http://e/p":[{"type":"literal","value":"x","lang":"en","direction":"up"}]}}"#,
                "invalid base direction",
            ),
            ("{} true", "trailing characters"),
        ] {
            let error = read_rdf_json(input.as_bytes(), &mut |_| Ok(())).unwrap_err();
            assert!(error.to_string().contains(expected), "{input}: {error}");
        }
    }

    #[test]
    fn rdf_json_stops_on_sink_failure_and_rejects_a_malformed_tail() {
        let input = br#"{"http://e/s":{"http://e/p":[{"type":"literal","value":"x"},"#;
        let mut emitted = 0;
        let error = read_rdf_json(&input[..], &mut |_| {
            emitted += 1;
            bad("sink refused the quad")
        })
        .unwrap_err();
        assert_eq!(emitted, 1);
        assert_eq!(error.to_string(), "sink refused the quad");
        emitted = 0;
        assert!(
            read_rdf_json(&input[..], &mut |_| {
                emitted += 1;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(emitted, 1);
    }

    /// A Thrift stream as Jena writes it, with a prefix declaration, a prefix name,
    /// values and a quad (bytes from Jena 6's `RDFFormat.RDF_THRIFT_VALUES`).
    #[test]
    fn thrift_values_and_prefix_names() {
        let mut o = TOut::new(Vec::new());
        // prefixDecl ex: <http://example.org/>
        o.field(1, ttype::STRUCT);
        o.begin();
        o.string_field(1, "ex");
        o.string_field(2, "http://example.org/");
        o.end();
        o.end();
        o.flush_buf().unwrap();
        // Ordinary Thrift accepts this declaration. An archive block must
        // reject it even before the declaration's strings are available.
        for bytes in [&o.w[..1], &o.w[..]] {
            let error = read_archive_block(bytes, &mut |_| unreachable!()).unwrap_err();
            assert!(error.0.contains("prefix declaration"), "{error:?}");
        }
        // triple ex:s ex:p 42 (valInteger), then ex:s ex:p 1.50 (valDecimal), 2.5 (valDouble)
        for value in 0..3 {
            o.reset_struct();
            o.field(2, ttype::STRUCT);
            o.begin();
            for (fid, local) in [(1, "s"), (2, "p")] {
                o.field(fid, ttype::STRUCT);
                o.begin();
                o.field(4, ttype::STRUCT);
                o.begin();
                o.string_field(1, "ex");
                o.string_field(2, local);
                o.end();
                o.end();
            }
            o.field(3, ttype::STRUCT);
            o.begin();
            match value {
                0 => {
                    o.field(10, ttype::I64);
                    o.zigzag(42);
                }
                1 => {
                    o.field(12, ttype::STRUCT);
                    o.begin();
                    o.field(1, ttype::I64);
                    o.zigzag(150);
                    o.field(2, ttype::I32);
                    o.zigzag(2);
                    o.end();
                }
                _ => {
                    o.field(11, ttype::DOUBLE);
                    o.buf.extend_from_slice(&2.5f64.to_le_bytes());
                }
            }
            o.end();
            o.end();
            o.end();
        }
        o.flush_buf().unwrap();
        let mut out = Vec::new();
        transcode(JenaFormat::Thrift, &o.w[..], false, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("<http://example.org/s> <http://example.org/p> \"42\"^^<http://www.w3.org/2001/XMLSchema#integer>"), "{text}");
        assert!(
            text.contains("\"1.50\"^^<http://www.w3.org/2001/XMLSchema#decimal>"),
            "{text}"
        );
        assert!(
            text.contains("\"2.5E0\"^^<http://www.w3.org/2001/XMLSchema#double>"),
            "{text}"
        );
    }

    #[test]
    fn named_graph_quads_are_refused_for_a_graph() {
        let mut w = RdfWriter::new(JenaFormat::Thrift, Vec::new());
        for q in sample() {
            w.quad(&q).unwrap();
        }
        let bytes = w.finish().unwrap();
        let e = transcode(JenaFormat::Thrift, &bytes[..], false, Vec::new()).unwrap_err();
        assert!(e.0.contains("graph"), "{e}");
    }

    #[test]
    fn truncated_bodies_are_errors() {
        let mut w = RdfWriter::new(JenaFormat::Thrift, Vec::new());
        w.quad(&sample()[0]).unwrap();
        let bytes = w.finish().unwrap();
        assert!(
            transcode(
                JenaFormat::Thrift,
                &bytes[..bytes.len() - 3],
                true,
                Vec::new()
            )
            .is_err()
        );
        let mut w = RdfWriter::new(JenaFormat::Protobuf, Vec::new());
        w.quad(&sample()[0]).unwrap();
        let bytes = w.finish().unwrap();
        assert!(
            transcode(
                JenaFormat::Protobuf,
                &bytes[..bytes.len() - 3],
                true,
                Vec::new()
            )
            .is_err()
        );
    }

    fn decode(fmt: JenaFormat, bytes: &[u8]) -> Result<String, String> {
        let mut out = Vec::new();
        transcode(fmt, bytes, true, &mut out).map_err(|e| e.0)?;
        Ok(String::from_utf8(out).unwrap())
    }

    /// What each reader of the format makes of `bytes`, as N-Quads.
    fn readings(fmt: JenaFormat, bytes: &[u8]) -> Vec<Result<String, String>> {
        let mut all = vec![decode(fmt, bytes)];
        if fmt == JenaFormat::Thrift {
            let mut owned = String::new();
            let answer = read_thrift_slice(bytes, &mut |q| {
                owned.push_str(&format!("{q} .\n"));
                Ok(())
            });
            all.push(answer.map(|()| owned).map_err(|e| e.0));
            let mut borrowed = String::new();
            let answer = read_thrift_slice_borrowed(bytes, &mut |q| {
                borrowed.push_str(&format!("{} .\n", q.into_owned()));
                Ok(())
            });
            all.push(answer.map(|()| borrowed).map_err(|e| e.0));
        }
        all
    }

    /// `<urn:s> <urn:p>` and the decimal `value × 10^-scale`, as Jena's value formats
    /// write it.
    fn decimal_row(fmt: JenaFormat, value: i64, scale: i64) -> Vec<u8> {
        let zigzag = |v: i64| ((v << 1) ^ (v >> 63)) as u64;
        if fmt == JenaFormat::Protobuf {
            let pb_msg = |field: u64, inner: &[u8], out: &mut Vec<u8>| {
                pb_write_bytes(out, field, inner);
            };
            let iri = |s: &str| {
                let mut inner = Vec::new();
                pb_write_bytes(&mut inner, 1, s.as_bytes());
                let mut t = Vec::new();
                pb_msg(1, &inner, &mut t);
                t
            };
            let mut dec = Vec::new();
            pb_write_varint(&mut dec, 1 << 3);
            pb_write_varint(&mut dec, zigzag(value));
            pb_write_varint(&mut dec, 2 << 3);
            pb_write_varint(&mut dec, zigzag(scale));
            let mut obj = Vec::new();
            pb_msg(22, &dec, &mut obj);
            let mut triple = Vec::new();
            pb_write_bytes(&mut triple, 1, &iri("urn:s"));
            pb_write_bytes(&mut triple, 2, &iri("urn:p"));
            pb_msg(3, &obj, &mut triple);
            let mut row = Vec::new();
            pb_msg(2, &triple, &mut row);
            let mut out = Vec::new();
            pb_write_varint(&mut out, row.len() as u64);
            out.extend(row);
            return out;
        }
        let mut o = TOut::new(Vec::new());
        o.field(2, ttype::STRUCT);
        o.begin();
        for (id, iri) in [(1, "urn:s"), (2, "urn:p")] {
            o.field(id, ttype::STRUCT);
            o.begin();
            o.wrapped_string(1, iri);
            o.end();
        }
        o.field(3, ttype::STRUCT);
        o.begin();
        o.field(12, ttype::STRUCT);
        o.begin();
        o.field(1, ttype::I64);
        o.zigzag(value);
        o.field(2, ttype::I32);
        o.zigzag(scale);
        for _ in 0..3 {
            o.end();
        }
        // the end of the row
        o.buf.push(0);
        o.flush_buf().unwrap();
        o.w
    }

    /// The scale is four bytes in the body and one digit per unit in the lexical form, so
    /// a statement of some 30 bytes could ask for a string of 2 GiB.
    #[test]
    fn a_decimal_scale_does_not_size_an_allocation() {
        for fmt in [JenaFormat::Thrift, JenaFormat::Protobuf] {
            for (scale, lexical) in [(2, "1.50"), (0, "150"), (-2, "15000")] {
                for text in readings(fmt, &decimal_row(fmt, 150, scale)) {
                    let text = text.unwrap();
                    assert!(text.contains(&format!("\"{lexical}\"")), "{text}");
                }
            }
            for scale in [1000, -1000] {
                for text in readings(fmt, &decimal_row(fmt, 1, scale)) {
                    assert!(text.is_ok());
                }
                for text in readings(fmt, &decimal_row(fmt, 0, scale)) {
                    assert_eq!(text.unwrap().contains("\"0\""), scale < 0);
                }
            }
            // the last three are 0, 2 and -2 when they are cut to 32 bits
            for scale in [
                1001,
                -1001,
                i32::MAX.into(),
                i32::MIN.into(),
                i64::MAX,
                i64::MIN,
                1 << 32,
                (1 << 32) + 2,
                -(1 << 32) - 2,
            ] {
                for text in readings(fmt, &decimal_row(fmt, 1, scale)) {
                    let e = text.unwrap_err();
                    assert!(e.contains("decimal scale"), "{scale}: {e}");
                }
            }
        }
    }

    /// A varint has 64 bits, so its tenth byte is 0 or 1. The other bits of that byte are
    /// refused and not dropped.
    #[test]
    fn a_varint_past_64_bits_is_an_error() {
        for fmt in [JenaFormat::Thrift, JenaFormat::Protobuf] {
            // the zigzag form of i64::MIN is ten bytes, of which the last is 1
            let valid = decimal_row(fmt, i64::MIN, 0);
            let at = valid.windows(2).position(|w| w == [0xff, 1]).unwrap() + 1;
            for text in readings(fmt, &valid) {
                assert!(text.unwrap().contains("\"-9223372036854775808\""));
            }
            for last in [2, 3, 0x7e, 0x7f, 0x80, 0x81, 0xff] {
                let mut bytes = valid.clone();
                bytes[at] = last;
                for text in readings(fmt, &bytes) {
                    let e = text.unwrap_err();
                    assert!(e.contains("malformed varint"), "{last:#x}: {e}");
                }
            }
        }
    }

    #[test]
    fn a_protobuf_message_length_past_64_bits_is_an_error() {
        let row = decimal_row(JenaFormat::Protobuf, 1, 0);
        // the length of the row in ten bytes, the last of them 0
        let long = |last: u8| {
            let mut bytes = vec![row[0] | 0x80];
            bytes.extend([0x80; 8]);
            bytes.push(last);
            bytes.extend(&row[1..]);
            bytes
        };
        assert!(row[0] < 0x80);
        assert!(decode(JenaFormat::Protobuf, &long(0)).is_ok());
        for last in [2, 0x7e, 0x80, 0x81, 0xff] {
            let e = decode(JenaFormat::Protobuf, &long(last)).unwrap_err();
            assert!(e.contains("malformed varint"), "{last:#x}: {e}");
        }
    }

    /// The booleans of a skipped map are a byte each, as those of a list are. Read as
    /// nothing, a map of 2^62 of them kept the reader busy without any input.
    #[test]
    fn a_skipped_thrift_map_of_booleans_reads_its_entries() {
        let map = |n: u64, entries: usize| {
            let mut o = TOut::new(Vec::new());
            o.field(15, ttype::MAP);
            o.varint(n);
            o.buf.push(ttype::TRUE << 4 | ttype::FALSE);
            o.buf.extend(std::iter::repeat_n(ttype::TRUE, 2 * entries));
            // the end of the row
            o.buf.push(0);
            o.flush_buf().unwrap();
            o.w
        };
        assert_eq!(decode(JenaFormat::Thrift, &map(3, 3)).unwrap(), "");
        for n in [1000, 1 << 62] {
            let e = decode(JenaFormat::Thrift, &map(n, 3)).unwrap_err();
            assert!(e.contains("truncated"), "{n}: {e}");
        }
    }

    /// A field id is a `short`: one past it is an error and not an overflow.
    #[test]
    fn thrift_field_ids_out_of_range_are_errors() {
        let long = |id: i64| {
            let mut o = TOut::new(Vec::new());
            o.buf.push(ttype::TRUE);
            o.zigzag(id);
            o.flush_buf().unwrap();
            o.w
        };
        let mut past = long(i16::MAX.into());
        past.extend([0xf0 | ttype::TRUE, 0]);
        // 65,538 is 2, a triple, when it is truncated to 16 bits
        let mut truncated = long(65_538);
        truncated.push(0);
        for bytes in [past, truncated] {
            let e = decode(JenaFormat::Thrift, &bytes).unwrap_err();
            assert!(e.contains("field id"), "{e}");
        }
    }

    #[test]
    fn decimals() {
        assert_eq!(decimal_lexical(150, 2).unwrap(), "1.50");
        assert_eq!(decimal_lexical(-5, 3).unwrap(), "-0.005");
        assert_eq!(decimal_lexical(42, 0).unwrap(), "42");
        assert_eq!(decimal_lexical(42, -2).unwrap(), "4200");
        assert_eq!(decimal_lexical(0, 0).unwrap(), "0");
        assert_eq!(decimal_lexical(0, -1000).unwrap(), "0");
        assert_eq!(decimal_lexical(0, 2).unwrap(), "0.00");
        assert_eq!(
            decimal_lexical(i64::MIN, 0).unwrap(),
            "-9223372036854775808"
        );
        assert_eq!(
            decimal_lexical(i64::MIN, 19).unwrap(),
            "-0.9223372036854775808"
        );
        assert_eq!(decimal_lexical(1, 1000).unwrap().len(), 1002);
        assert_eq!(decimal_lexical(1, -1000).unwrap().len(), 1001);
        for scale in [1001, -1001, 1 << 32, i64::MIN] {
            assert!(decimal_lexical(0, scale).is_err());
        }
        assert_eq!(double_lexical(3.5), "3.5E0");
        assert_eq!(double_lexical(100.0), "1.0E2");
        assert_eq!(double_lexical(-0.001), "-1.0E-3");
    }

    fn line_len(q: &Quad) -> u64 {
        format!("{q} .\n").len() as u64
    }

    #[test]
    fn nquads_len_is_the_serialized_line_for_every_kind_of_term() {
        let ex = |s: &str| NamedNode::new(format!("http://example.org/{s}")).unwrap();
        let mut quads = sample();
        let nasty = "a\"b\\c\nd\re\tf\u{1}g\u{7f}h \u{e9}\u{1f600}\u{8}\u{c}\u{fffe}\u{ffff}";
        for object in [
            Term::from(Literal::new_simple_literal(nasty)),
            Literal::new_language_tagged_literal(nasty, "en-GB")
                .unwrap()
                .into(),
            Literal::new_typed_literal(nasty, ex("dt")).into(),
            ex("o").into(),
            BlankNode::new("b9").unwrap().into(),
        ] {
            for graph in [
                GraphName::DefaultGraph,
                GraphName::NamedNode(ex("g")),
                GraphName::BlankNode(BlankNode::new("g1").unwrap()),
            ] {
                quads.push(Quad::new(ex("s"), ex("p"), object.clone(), graph));
            }
        }
        for q in quads {
            assert_eq!(nquads_len(&q), line_len(&q), "{q}");
        }
    }

    /// Every character class: each code point below U+3000, the edges of the planes and
    /// the noncharacters, alone and repeated, in a plain, a tagged and a typed literal.
    #[test]
    fn nquads_len_matches_oxrdf_for_every_code_point_class() {
        let ex = |s: &str| NamedNode::new(format!("http://example.org/{s}")).unwrap();
        let points = (0..0x3000u32)
            .chain([0xD7FF, 0xE000, 0xFDD0, 0xFDEF, 0xFFFD, 0xFFFE, 0xFFFF])
            .chain([0x10000, 0x1FFFE, 0x1FFFF, 0x10FFFF]);
        for c in points.filter_map(char::from_u32) {
            for text in [
                c.to_string(),
                format!("x{c}{c}y"),
                c.to_string().repeat(37),
                format!("{c}\u{ffff}{c}\u{fffe}\u{ffff}"),
            ] {
                for object in [
                    Term::from(Literal::new_simple_literal(&text)),
                    Literal::new_language_tagged_literal(&text, "de")
                        .unwrap()
                        .into(),
                    Literal::new_typed_literal(&text, ex("dt")).into(),
                ] {
                    let q = Quad::new(ex("s"), ex("p"), object, GraphName::DefaultGraph);
                    assert_eq!(nquads_len(&q), line_len(&q), "U+{:04X}", c as u32);
                }
            }
        }
    }

    mod property {
        use super::*;
        use proptest::prelude::*;

        /// Text that leans on the characters with escapes.
        fn text() -> impl Strategy<Value = String> {
            let special = prop::sample::select(vec![
                '"',
                '\\',
                '\n',
                '\r',
                '\t',
                '\u{8}',
                '\u{c}',
                '\u{0}',
                '\u{1f}',
                '\u{7f}',
                '\u{fffe}',
                '\u{ffff}',
                '\u{fffd}',
                '\u{e9}',
                '\u{20ac}',
                '\u{1f600}',
                'a',
                ' ',
            ]);
            prop::collection::vec(prop_oneof![3 => special, 1 => any::<char>()], 0..64)
                .prop_map(|v| v.into_iter().collect())
        }

        fn iri() -> impl Strategy<Value = NamedNode> {
            "http://[a-z]{1,8}\\.example/[a-zA-Z0-9/._~-]{0,40}"
                .prop_map(|s| NamedNode::new(s).unwrap())
        }

        fn bnode() -> impl Strategy<Value = BlankNode> {
            "[a-z][a-z0-9]{0,10}".prop_map(|s| BlankNode::new(s).unwrap())
        }

        fn literal() -> impl Strategy<Value = Literal> {
            (text(), 0..3u8, iri(), "[a-z]{2,3}(-[A-Z]{2})?").prop_map(|(t, kind, dt, lang)| {
                match kind {
                    0 => Literal::new_simple_literal(t),
                    1 => Literal::new_language_tagged_literal(t, lang).unwrap(),
                    _ => Literal::new_typed_literal(t, dt),
                }
            })
        }

        fn object() -> impl Strategy<Value = Term> {
            let leaf = prop_oneof![
                iri().prop_map(Term::from),
                bnode().prop_map(Term::from),
                literal().prop_map(Term::from),
            ];
            leaf.prop_recursive(2, 8, 1, |inner| {
                (
                    prop_oneof![
                        iri().prop_map(NamedOrBlankNode::from),
                        bnode().prop_map(NamedOrBlankNode::from)
                    ],
                    iri(),
                    inner,
                )
                    .prop_map(|(subject, predicate, object)| {
                        Term::Triple(Box::new(Triple {
                            subject,
                            predicate,
                            object,
                        }))
                    })
            })
        }

        fn quad() -> impl Strategy<Value = Quad> {
            (
                prop_oneof![
                    iri().prop_map(NamedOrBlankNode::from),
                    bnode().prop_map(NamedOrBlankNode::from)
                ],
                iri(),
                object(),
                prop_oneof![
                    Just(GraphName::DefaultGraph),
                    iri().prop_map(GraphName::from),
                    bnode().prop_map(GraphName::from),
                ],
            )
                .prop_map(|(s, p, o, g)| Quad::new(s, p, o, g))
        }

        proptest! {
            /// The size is never below the line and is exactly its length.
            #[test]
            fn nquads_len_is_never_below_the_line(q in quad()) {
                let (n, line) = (nquads_len(&q), format!("{q} .\n").len() as u64);
                prop_assert!(n >= line, "{} < {} for {}", n, line, q);
                prop_assert!(n <= line, "{} > {} for {}", n, line, q);
            }
        }
    }
}
