//! RDF input: format detection and (parallel) parsing of sources (RIOT equivalent).
//! Backed by [`sparkles_io::io`], preserving [`crate::Result`] signatures.

pub use oxrdfio::RdfFormat;
pub use sparkles_io::io::{
    DataIssue, DataSyntax, OFN_MEDIA_TYPE, RdfSyntax, ReaderSource, SPARKLES_PREFIXES, SourceData,
    check_data, format_for_media_type, standard_prefixes, well_known_prefixes, with_prefixes,
};

use crate::codec::Codec;
use crate::error::{Error, Result};
use oxrdf::{NamedNode, Quad};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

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
    /// compressed documents.
    #[default]
    Auto,
    /// Parse directly from a reader, one quad at a time, in every RDF syntax.
    Streaming,
    /// Use the whole-document slice parser, decompressing into memory if needed.
    Buffered,
}

impl ParseMode {
    #[inline]
    const fn to_io(self) -> sparkles_io::io::ParseMode {
        match self {
            ParseMode::Auto => sparkles_io::io::ParseMode::Auto,
            ParseMode::Streaming => sparkles_io::io::ParseMode::Streaming,
            ParseMode::Buffered => sparkles_io::io::ParseMode::Buffered,
        }
    }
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

impl Source {
    /// Dataset dumps include the runs graph for inspection. Its records have
    /// authority only in their original history, never as imported RDF.
    pub(crate) fn skip_dump_record(&self, q: &Quad) -> bool {
        matches!(self.format, RdfSyntax::Rdf(RdfFormat::NQuads))
            && self.graph.is_none()
            && !self.triples_only
            && matches!(&q.graph_name, oxrdf::GraphName::NamedNode(g) if g.as_str() == crate::guard::RUNS_GRAPH)
    }

    #[inline]
    pub(crate) fn as_io_ref(&self) -> sparkles_io::io::SourceRef<'_> {
        sparkles_io::io::SourceRef {
            data: &self.data,
            format: self.format,
            compression: self.compression.map(Codec::to_io),
            parse_mode: self.parse_mode.to_io(),
            auto_buffer_bytes: self.auto_buffer_bytes,
            max_decompressed: self.max_decompressed,
            graph: self.graph.as_ref(),
            base: self.base.as_deref(),
            name: &self.name,
            lenient: self.lenient,
            triples_only: self.triples_only,
        }
    }

    pub fn from_path(path: &Path, graph: Option<NamedNode>) -> Result<Source> {
        let s = sparkles_io::io::Source::from_path(path, graph)?;
        Ok(Source {
            data: s.data,
            format: s.format,
            compression: s.compression.map(Codec::from_io),
            parse_mode: ParseMode::Auto,
            auto_buffer_bytes: s.auto_buffer_bytes,
            max_decompressed: s.max_decompressed,
            graph: s.graph,
            base: s.base,
            name: s.name,
            lenient: s.lenient,
            triples_only: s.triples_only,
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
    pub(crate) fn from_decoded_reader(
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
        Ok(Codec::from_io(self.as_io_ref().codec::<Error>()?))
    }
}

/// Put the decompressing reader of `codec` in front of `reader`, checking `controls`
/// before every read of the raw stream.
pub(crate) fn decode_reader_source(
    reader: &ReaderSource,
    codec: Codec,
    max_decompressed: Option<u64>,
    controls: &crate::guard::WriteOptions,
) -> Result<()> {
    let controls = controls.clone();
    let check: sparkles_io::io::CheckFn =
        Arc::new(move || controls.check().map_err(std::io::Error::other));
    Ok(reader.decode_with_check(codec.to_io(), max_decompressed, check)?)
}

/// The compression of a stream, detected like [`Source::codec`] (magic bytes, then the
/// name `path`, which may be a URL path), and the bytes read from `r` to tell: they come
/// before the rest of `r`.
pub fn sniff_codec(r: &mut impl Read, path: Option<&Path>, name: &str) -> Result<(Codec, Vec<u8>)> {
    let (codec, head) = sparkles_io::io::sniff_codec_with::<Error>(r, path, name)?;
    Ok((Codec::from_io(codec), head))
}

/// Guess the format (and compression) from a file name like `data.ttl.gz` or
/// `data.nq.zst`.
pub fn format_for_path(path: &Path) -> Option<(RdfFormat, Option<Codec>)> {
    let (f, c) = sparkles_io::io::format_for_path(path)?;
    Some((f, c.map(Codec::from_io)))
}

/// Receives parsed quads; one sink per parallel chunk.
pub trait QuadSink: Send {
    fn quad(&mut self, q: Quad) -> Result<()>;
    fn finish(self) -> Result<()>;
}

pub(crate) struct SinkAdapter<S>(pub(crate) S);

impl<S: QuadSink> sparkles_io::io::QuadSink<Error> for SinkAdapter<S> {
    #[inline]
    fn quad(&mut self, q: Quad) -> Result<()> {
        self.0.quad(q)
    }

    #[inline]
    fn finish(self) -> Result<()> {
        self.0.finish()
    }
}

/// Parse a source, splitting line-based and Turtle documents into chunks parsed in
/// parallel (QLever-style parallel parsing). `make_sink` is called once per chunk.
/// Returns the prefixes declared in the document.
pub fn parse_source<S: QuadSink, F: Fn() -> S + Sync>(
    src: &Source,
    parallelism: usize,
    make_sink: F,
) -> Result<BTreeMap<String, String>> {
    sparkles_io::io::parse_source_ref(&src.as_io_ref(), parallelism, || SinkAdapter(make_sink()))
}

/// The triples of a source in a W3C syntax of one graph (Turtle, N-Triples, RDF/XML or
/// N3), in document order, and the prefixes it declares.
pub fn parse_triples(
    src: &Source,
    parallelism: usize,
) -> Result<(Vec<oxrdf::Triple>, BTreeMap<String, String>)> {
    sparkles_io::io::parse_triples_ref(&src.as_io_ref(), parallelism)
}

/// The functional-style document of a source, read on up to `threads` threads, with the
/// errors the loader reports for it, and whether its text has `_:`, which every anonymous
/// individual is written with.
pub fn read_ofn(
    src: &Source,
    threads: usize,
) -> Result<(sparkles_io::sparkles_ontology::ofn_read::Document, bool)> {
    sparkles_io::io::read_ofn_ref(&src.as_io_ref(), threads)
}

/// Read a functional-style document with explicit reader options.
pub fn read_ofn_with_options(
    src: &Source,
    threads: usize,
    options: sparkles_io::sparkles_ontology::ofn_read::ParseOptions,
) -> Result<(sparkles_io::sparkles_ontology::ofn_read::Document, bool)> {
    sparkles_io::io::read_ofn_ref_with_options(&src.as_io_ref(), threads, options)
}

/// Stream a functional-style source into a temporary ontology dataset.
pub fn parse_ofn_into(
    src: &Source,
    options: sparkles_io::sparkles_ontology::ofn_read::ParseOptions,
    mut sink: impl FnMut(Quad) -> Result<()>,
) -> Result<BTreeMap<String, String>> {
    sparkles_io::io::parse_ofn(&src.as_io_ref(), options, &mut |q, _| sink(q))
}

pub use sparkles_io::io::map_ontology;

/// Parse one source into a synchronous callback, without collecting its quads.
pub fn parse_source_into(
    src: &Source,
    sink: impl FnMut(Quad) -> Result<()>,
) -> Result<BTreeMap<String, String>> {
    sparkles_io::io::parse_source_into_ref(&src.as_io_ref(), sink)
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
    sparkles_io::io::parse_rdf_reader_err(reader, format, base, name, sink)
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
    sparkles_io::io::parse_lines_in_blocks_ref(&src.as_io_ref(), parallelism, block, || {
        SinkAdapter(make_sink())
    })
}

/// Parse a source fully into memory (small inputs: updates, uploads, rule files).
pub fn parse_to_vec(src: &Source) -> Result<(Vec<Quad>, BTreeMap<String, String>)> {
    sparkles_io::io::parse_to_vec_ref(&src.as_io_ref())
}
