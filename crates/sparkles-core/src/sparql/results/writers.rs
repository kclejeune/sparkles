//! One writer per result format family over the sources of [`super::source`], and the
//! entry that every caller writes a result through.

use super::cache::FormatCache;
use super::encode::{Csv, Json, Tsv, WireFormat, Xml};
use super::rowout::Explicit;
use super::source::{
    BatchVisitor, CellView, CursorGraph, CursorSolutions, EagerGraph, EagerMode, EagerSolutions,
    GraphSource, NativeGraphLayout, RowBatch, RowView, ScratchCell, SolutionSource, Statement,
    StatementVisitor,
};
use super::{
    NativeJsonMetadata, NativeTerm, RowCount, RowOut, Shared, SolutionsFormat, io, json,
    write_buffered,
};
use crate::error::{Error, Result};
use crate::jena_formats::{JenaFormat, ThriftResults};
use crate::sparql::{CursorStats, GraphCursor, QueryCursor, QueryKind, QueryResult};
use oxrdfio::RdfFormat;
use sparesults::{QueryResultsFormat, QueryResultsSerializer};
use std::cell::{Cell, RefCell};
use std::io::Write;
use std::time::Instant;

/// What a result is written from.
pub enum Source<'a> {
    /// A complete result of any query form.
    Result(&'a QueryResult),
    /// A SELECT cursor.
    Select(&'a mut QueryCursor),
    /// A CONSTRUCT or DESCRIBE cursor.
    Graph(&'a mut GraphCursor),
}

/// The syntax a result is written in. [`SolutionsFormat::Sparkles`] is the native JSON
/// document for every query form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Solutions(SolutionsFormat),
    /// Jena's SPARQL Results Thrift (`application/sparql-results+thrift`), which holds
    /// SELECT results only. An ASK result is written in another format by the caller.
    ResultsThrift,
    Rdf(RdfFormat),
    Jena(crate::jena_formats::JenaFormat),
}

/// How a result is written.
pub struct WriteOptions<'a> {
    pub format: Format,
    /// the rows, or the statements of a cursor's graph, to write at most. A complete
    /// graph result is written whole in the RDF and Jena formats.
    pub send: Option<usize>,
    /// The namespace prefixes of a graph result, in order. A cursor declares those that
    /// are valid in every format that has prefixes. A complete result declares them in
    /// Turtle, TriG and RDF/XML only, and fails on an invalid one.
    pub prefixes: &'a [(String, String)],
    /// the native document's request metadata
    pub metadata: Option<NativeJsonMetadata<'a>>,
    /// counts the rows that reached the writer whole, and records their ends in its
    /// ledger when it has one
    pub rows: &'a RowCount,
}

impl<'a> WriteOptions<'a> {
    /// Options for `format` with no `send`, prefixes or metadata.
    pub fn new(format: Format, rows: &'a RowCount) -> Self {
        WriteOptions {
            format,
            send: None,
            prefixes: &[],
            metadata: None,
            rows,
        }
    }
}

/// Write `source` to `writer` as `options` say. The output goes through the writers'
/// buffer, so `options.rows` counts the complete rows the supplied writer has
/// accepted, even if that writer retains them in its own buffer. A cursor's
/// statistics are returned after a whole output. An output error is recorded on
/// the cursor. Use [`write_with_completion`] to run a check after the final drain.
pub fn write(
    source: Source<'_>,
    options: WriteOptions<'_>,
    writer: &mut dyn Write,
) -> Result<Option<CursorStats>> {
    write_output(source, options, writer)
}

/// Write a result and run `complete` once on the supplied writer after successful
/// serialization, including its final drain and row accounting. A completion error
/// is returned in place of statistics and recorded on a cursor's output path.
/// Serialization or sink errors skip the callback and are returned unchanged.
///
/// This adds no write or flush of its own. A callback can inspect a known writer
/// layout, for example by invoking
/// [`LimitedWriter::check_completion`](super::LimitedWriter::check_completion)
/// directly or via a surrounding `BufWriter`'s `get_mut()`. The flushes that
/// serialization makes itself remain, such as the one after a cursor's first batch and
/// the one at the end of SPARQL Results Thrift and the Jena graph formats, so an
/// adapter's check can fail there first and skip the callback.
///
/// The dispatch and the drivers above the encoders are generic over the writer and the
/// callback, so each distinct callback type instantiates them once. The encoders take
/// the engine's own buffer and are compiled once in this crate.
pub fn write_with_completion<W: Write>(
    source: Source<'_>,
    options: WriteOptions<'_>,
    writer: &mut W,
    complete: impl FnOnce(&mut W) -> Result<()>,
) -> Result<Option<CursorStats>> {
    write_output(source, options, Completion { writer, complete })
}

// The policy stays at the driver boundary. Both paths give RowOut the same
// erased byte writer, and the plain path has no completion state.
trait Output {
    fn writer(&mut self) -> &mut dyn Write;
    fn complete(self) -> Result<()>;
}

impl Output for &mut dyn Write {
    fn writer(&mut self) -> &mut dyn Write {
        *self
    }

    fn complete(self) -> Result<()> {
        Ok(())
    }
}

struct Completion<'a, W, F> {
    writer: &'a mut W,
    complete: F,
}

impl<W: Write, F: FnOnce(&mut W) -> Result<()>> Output for Completion<'_, W, F> {
    fn writer(&mut self) -> &mut dyn Write {
        self.writer
    }

    fn complete(self) -> Result<()> {
        (self.complete)(self.writer)
    }
}

fn write_output(
    source: Source<'_>,
    options: WriteOptions<'_>,
    writer: impl Output,
) -> Result<Option<CursorStats>> {
    let WriteOptions {
        format,
        send,
        prefixes,
        metadata,
        rows,
    } = options;
    match (source, format) {
        (Source::Result(r), Format::Solutions(SolutionsFormat::Sparkles))
            if matches!(r.kind, QueryKind::Select | QueryKind::Ask) =>
        {
            let mut source = EagerSolutions {
                r,
                mode: EagerMode::Scratch,
            };
            solutions(&mut source, writer, rows, |s, out, _| {
                native(s, out, send, metadata)
            })
        }
        (Source::Result(r), Format::Solutions(SolutionsFormat::Sparkles)) => {
            graphs(&mut EagerGraph { r }, writer, rows, |s, out, staged| {
                native_graph(s, out, staged, send, metadata)
            })
        }
        (Source::Result(r), Format::Solutions(fmt)) => {
            let wire =
                WireFormat::from_solutions(fmt).expect("Sparkles is handled in the arm above");
            let mut source = EagerSolutions {
                r,
                mode: EagerMode::Chunks(wire),
            };
            solutions(&mut source, writer, rows, |s, out, _| {
                select(s, fmt, out, send)
            })
        }
        // a complete graph result is written whole in the RDF and Jena formats
        (Source::Result(r), Format::Rdf(fmt)) => {
            graphs(&mut EagerGraph { r }, writer, rows, |s, out, staged| {
                rdf(s, fmt, prefixes, out, staged, None)
            })
        }
        (Source::Result(r), Format::Jena(fmt)) => {
            graphs(&mut EagerGraph { r }, writer, rows, |s, out, staged| {
                jena(s, fmt, out, staged, None)
            })
        }
        (Source::Result(r), Format::ResultsThrift) if r.kind == QueryKind::Select => {
            // row by row into one scratch row with each row's control check and no
            // prefetch, as the server wrote it before
            let mut source = EagerSolutions {
                r,
                mode: EagerMode::Rows,
            };
            solutions(&mut source, writer, rows, |s, out, _| thrift(s, out, send))
        }
        (Source::Select(cursor), Format::ResultsThrift) => {
            let mut source = CursorSolutions { cursor };
            solutions(&mut source, writer, rows, |s, out, _| thrift(s, out, send))
        }
        (_, Format::ResultsThrift) => Err(Error::invalid(
            "SPARQL Results Thrift holds SELECT results only",
        )),
        (Source::Select(cursor), Format::Solutions(fmt)) => {
            let mut source = CursorSolutions { cursor };
            if fmt == SolutionsFormat::Sparkles {
                solutions(&mut source, writer, rows, |s, out, _| {
                    native(s, out, send, metadata)
                })
            } else {
                solutions(&mut source, writer, rows, |s, out, _| {
                    select(s, fmt, out, send)
                })
            }
        }
        (Source::Graph(cursor), Format::Solutions(SolutionsFormat::Sparkles)) => graphs(
            &mut CursorGraph { cursor },
            writer,
            rows,
            |s, out, staged| native_graph(s, out, staged, send, metadata),
        ),
        (Source::Graph(cursor), Format::Rdf(fmt)) => graphs(
            &mut CursorGraph { cursor },
            writer,
            rows,
            |s, out, staged| rdf(s, fmt, prefixes, out, staged, send),
        ),
        (Source::Graph(cursor), Format::Jena(fmt)) => graphs(
            &mut CursorGraph { cursor },
            writer,
            rows,
            |s, out, staged| jena(s, fmt, out, staged, send),
        ),
        (Source::Select(_), _) => Err(Error::invalid(
            "a SELECT cursor is written in a result format",
        )),
        (Source::Graph(_), Format::Solutions(_)) => Err(Error::invalid(
            "a graph cursor is written in an RDF syntax or the native document",
        )),
    }
}

/// Run `write` on `source` into the writers' buffer, failing the source with its error.
fn solutions<S: SolutionSource>(
    source: &mut S,
    mut output: impl Output,
    rows: &RowCount,
    mut write: impl FnMut(&mut S, &mut RowOut<'_>, &Cell<u64>) -> Result<()>,
) -> Result<Option<CursorStats>> {
    let ctx = source.ctx();
    let result = write_buffered(output.writer(), rows, Some(ctx), &mut |out, staged| {
        write(source, out, staged)
    })
    .and_then(|()| output.complete());
    match result {
        Ok(()) => Ok(source.stats()),
        Err(error) => {
            source.fail_output(&error);
            Err(error)
        }
    }
}

/// The SPARQL result formats, from either source, a SELECT through the engine's encoders
/// and an ASK through sparesults. ASK in CSV and TSV is written as Jena writes it, a column
/// `_askResult` that its clients read.
fn select<S: SolutionSource>(
    source: &mut S,
    fmt: SolutionsFormat,
    out: &mut RowOut<'_>,
    send: Option<usize>,
) -> Result<()> {
    source.start()?;
    if let Some(boolean) = source.boolean() {
        match fmt {
            SolutionsFormat::Csv => write!(out, "_askResult\r\n{boolean}\r\n").map_err(io)?,
            SolutionsFormat::Tsv => write!(out, "?_askResult\n{boolean}\n").map_err(io)?,
            SolutionsFormat::Json | SolutionsFormat::Xml => {
                let format = if fmt == SolutionsFormat::Json {
                    QueryResultsFormat::Json
                } else {
                    QueryResultsFormat::Xml
                };
                QueryResultsSerializer::from_format(format)
                    .serialize_boolean_to_writer(out, boolean)
                    .map_err(io)?;
            }
            SolutionsFormat::Sparkles => unreachable!("the native document has its own writer"),
        }
        return Ok(());
    }
    let cache = if source.known_rows(send).is_none_or(|n| n > 1) {
        FormatCache::new_borrowed(out.ctx())
    } else {
        FormatCache::disabled()
    };
    match fmt {
        SolutionsFormat::Tsv => {
            encoded(source, out, send, Tsv::header, Tsv::with_cache(cache), None)
        }
        SolutionsFormat::Csv => {
            encoded(source, out, send, Csv::header, Csv::with_cache(cache), None)
        }
        SolutionsFormat::Json => {
            let json = Json::new_with_cache(out.ctx(), source.variables(), cache)?;
            encoded(source, out, send, Json::header, json, Some(Json::footer))
        }
        SolutionsFormat::Xml => {
            let xml = Xml::new_with_cache(out.ctx(), source.variables(), cache)?;
            encoded(source, out, send, Xml::header, xml, Some(Xml::footer))
        }
        SolutionsFormat::Sparkles => unreachable!("the native document has its own writer"),
    }
}

trait RowEncoder {
    const WIRE_FORMAT: WireFormat;
    fn cache(&self) -> &FormatCache<'_>;
    fn release_cache(&mut self) -> bool;
    /// The bytes that the next row leaves out of a row rendered ahead of the writer.
    #[inline]
    fn rendered_skip(&self) -> usize {
        0
    }
    /// A rendered row was written.
    #[inline]
    fn rendered_written(&mut self) {}
    fn row(
        &mut self,
        out: &mut Explicit<'_, '_>,
        row: RowView<'_>,
        width: usize,
    ) -> std::io::Result<()>;
}

impl RowEncoder for Tsv<'_> {
    const WIRE_FORMAT: WireFormat = WireFormat::Tsv;

    #[inline]
    fn cache(&self) -> &FormatCache<'_> {
        Tsv::cache(self)
    }

    #[inline]
    fn release_cache(&mut self) -> bool {
        Tsv::cache_mut(self).release_and_disable()
    }

    #[inline]
    fn row(
        &mut self,
        out: &mut Explicit<'_, '_>,
        row: RowView<'_>,
        width: usize,
    ) -> std::io::Result<()> {
        Tsv::row(self, out, row, width)
    }
}

impl RowEncoder for Csv<'_> {
    const WIRE_FORMAT: WireFormat = WireFormat::Csv;

    #[inline]
    fn cache(&self) -> &FormatCache<'_> {
        Csv::cache(self)
    }

    #[inline]
    fn release_cache(&mut self) -> bool {
        Csv::cache_mut(self).release_and_disable()
    }

    #[inline]
    fn row(
        &mut self,
        out: &mut Explicit<'_, '_>,
        row: RowView<'_>,
        width: usize,
    ) -> std::io::Result<()> {
        Csv::row(self, out, row, width)
    }
}

impl RowEncoder for Json<'_> {
    const WIRE_FORMAT: WireFormat = WireFormat::Json;

    #[inline]
    fn cache(&self) -> &FormatCache<'_> {
        Json::cache(self)
    }

    #[inline]
    fn release_cache(&mut self) -> bool {
        Json::cache_mut(self).release_and_disable()
    }

    #[inline]
    fn row(
        &mut self,
        out: &mut Explicit<'_, '_>,
        row: RowView<'_>,
        width: usize,
    ) -> std::io::Result<()> {
        Json::row(self, out, row, width)
    }

    #[inline]
    fn rendered_skip(&self) -> usize {
        Json::rendered_skip(self)
    }

    #[inline]
    fn rendered_written(&mut self) {
        Json::rendered_written(self)
    }
}

impl RowEncoder for Xml<'_> {
    const WIRE_FORMAT: WireFormat = WireFormat::Xml;
    #[inline]
    fn cache(&self) -> &FormatCache<'_> {
        Xml::cache(self)
    }

    #[inline]
    fn release_cache(&mut self) -> bool {
        Xml::cache_mut(self).release_and_disable()
    }

    #[inline]
    fn row(
        &mut self,
        out: &mut Explicit<'_, '_>,
        row: RowView<'_>,
        width: usize,
    ) -> std::io::Result<()> {
        Xml::row(self, out, row, width)
    }
}

#[inline]
fn is_memory_budget(error: &Error) -> bool {
    crate::sparql::ctx::is_memory_refusal(error)
}

/// A SELECT in a format the engine encodes, its header, its rows, each marked in the
/// explicit mode, and its footer. The row encoder is monomorphized per format so each
/// format compiles its own loop.
fn encoded<S: SolutionSource, E: RowEncoder>(
    source: &mut S,
    out: &mut RowOut<'_>,
    send: Option<usize>,
    header: fn(&mut Explicit<'_, '_>, &[String]) -> std::io::Result<()>,
    encoder: E,
    footer: Option<fn(&mut Explicit<'_, '_>) -> std::io::Result<()>>,
) -> Result<()> {
    let width = source.variables().len();
    let mut out = Explicit::new(out);
    header(&mut out, source.variables()).map_err(io)?;
    let mut rows = EncodedRows {
        out,
        width,
        flush: S::FLUSH_FIRST,
        encoder,
    };
    source.drive(send, &mut rows)?;
    if let Some(footer) = footer {
        footer(&mut rows.out).map_err(io)?;
    }
    Ok(())
}

/// The rows of a format the engine encodes, each marked in the explicit mode.
struct EncodedRows<'o, 'a, E> {
    out: Explicit<'o, 'a>,
    width: usize,
    /// flush after the first batch
    flush: bool,
    encoder: E,
}

impl<E: RowEncoder> BatchVisitor for EncodedRows<'_, '_, E> {
    fn release_optional_cache(&mut self) -> bool {
        self.encoder.release_cache()
    }

    fn wire_format(&self) -> Option<WireFormat> {
        Some(E::WIRE_FORMAT)
    }

    fn batch<B: RowBatch>(&mut self, batch: &mut B) -> Result<()> {
        for i in 0..batch.len() {
            if self.rendered_row(batch, i)? {
                continue;
            }
            // A refusal of memory gives back the batch's rendered rows first and then the
            // format cache, and retries the row after each.
            loop {
                let row = match batch.row_cached(i, self.encoder.cache()) {
                    Ok(row) => row,
                    Err(error) => {
                        if is_memory_budget(&error) && self.release(batch) {
                            continue;
                        }
                        return Err(error);
                    }
                };
                if let Err(error) = self.out.begin_row() {
                    if is_memory_budget(&error) && self.release(batch) {
                        continue;
                    }
                    return Err(error);
                }
                if let Err(err) = self.encoder.row(&mut self.out, row, self.width) {
                    if (batch.has_rendered() || self.encoder.cache().has_charge())
                        && self.out.recover_memory_refusal()
                    {
                        self.release(batch);
                        continue;
                    }
                    return Err(io(err));
                }
                self.out.end_row(1).map_err(io)?;
                break;
            }
        }
        if std::mem::take(&mut self.flush) {
            self.out.flush().map_err(io)?;
        }
        Ok(())
    }
}

impl<E: RowEncoder> EncodedRows<'_, '_, E> {
    /// Give back the memory of the batch's rendered rows, or else of the format cache.
    /// Returns whether either held any.
    #[cold]
    fn release<B: RowBatch>(&mut self, batch: &mut B) -> bool {
        batch.release_rendered() || self.encoder.release_cache()
    }

    /// Write row `i` from the bytes the source rendered for it, when it rendered them.
    /// A refusal of memory gives back the batch's rendered rows and leaves the row to the
    /// encoder's own path, which retries it as it retries any row.
    #[inline]
    fn rendered_row<B: RowBatch>(&mut self, batch: &mut B, i: usize) -> Result<bool> {
        let Some(bytes) = batch.rendered(i)? else {
            return Ok(false);
        };
        if let Err(error) = self.out.begin_row() {
            if is_memory_budget(&error) {
                batch.release_rendered();
                return Ok(false);
            }
            return Err(error);
        }
        let skip = self.encoder.rendered_skip();
        if let Err(err) = self.out.write_all(&bytes[skip..]) {
            if self.out.recover_memory_refusal() {
                batch.release_rendered();
                return Ok(false);
            }
            return Err(io(err));
        }
        self.out.end_row(1).map_err(io)?;
        self.encoder.rendered_written();
        Ok(true)
    }
}

/// SPARQL Results Thrift of a SELECT, from either source: the variables as one piece,
/// then a data tuple per row, each handed on whole in the explicit mode.
fn thrift<S: SolutionSource>(
    source: &mut S,
    out: &mut RowOut<'_>,
    send: Option<usize>,
) -> Result<()> {
    source.start()?;
    out.begin_piece();
    let mut thrift = ThriftResults::new(Explicit::new(out), source.variables()).map_err(io)?;
    thrift.get_mut().end_piece().map_err(io)?;
    let mut rows = ThriftRows {
        width: source.variables().len(),
        out: thrift,
        flush: S::FLUSH_FIRST,
    };
    source.drive(send, &mut rows)?;
    rows.out.finish().map_err(io)?;
    Ok(())
}

struct ThriftRows<'o, 'a> {
    out: ThriftResults<Explicit<'o, 'a>>,
    width: usize,
    /// flush after the first batch
    flush: bool,
}

impl BatchVisitor for ThriftRows<'_, '_> {
    fn batch<B: RowBatch>(&mut self, batch: &mut B) -> Result<()> {
        for i in 0..batch.len() {
            let row = batch.row(i)?;
            self.out.get_mut().begin_row()?;
            match row {
                RowView::Dense(terms) => self.out.row(terms),
                #[cfg(test)]
                RowView::Sparse(terms) => {
                    let mut bound = terms.iter().peekable();
                    self.out.row_cells(
                        self.width,
                        (0..self.width)
                            .map(|c| bound.next_if(|(col, _)| *col == c).map(|(_, t)| t.as_ref())),
                    )
                }
                RowView::Cells(cells) => {
                    let mut bound = cells.iter().peekable();
                    self.out.row_cells(
                        self.width,
                        (0..self.width).map(|c| {
                            bound
                                .next_if(|(col, _)| *col == c)
                                .map(|(_, cell)| match cell {
                                    CellView::Term { term, .. } => term.as_ref(),
                                    CellView::Cached(_)
                                    | CellView::Wire { .. }
                                    | CellView::WireDirect(_)
                                    | CellView::RawKey { .. }
                                    | CellView::Inline(_) => {
                                        unreachable!("Thrift does not use FormatCache")
                                    }
                                })
                        }),
                    )
                }
                RowView::ScratchCells { cells, .. } => {
                    let mut bound = cells.iter().peekable();
                    self.out.row_cells(
                        self.width,
                        (0..self.width).map(|c| {
                            bound
                                .next_if(|(col, _)| *col == c)
                                .map(|(_, cell)| match cell {
                                    ScratchCell::Term { term, .. } => term.as_ref(),
                                    ScratchCell::Cached(_)
                                    | ScratchCell::Wire(_)
                                    | ScratchCell::RawKey { .. }
                                    | ScratchCell::Inline(_) => {
                                        unreachable!("Thrift does not use FormatCache")
                                    }
                                })
                        }),
                    )
                }
            }
            .map_err(io)?;
            self.out.get_mut().end_row(1).map_err(io)?;
        }
        // the first batch's rows reach a writer that commits on a flush
        if std::mem::take(&mut self.flush) {
            self.out.get_mut().flush().map_err(io)?;
        }
        Ok(())
    }
}

/// The native JSON document of a SELECT or ASK, from either source. Its rows are
/// written by hand, cell by cell, each handed on whole in the explicit mode, and the
/// source writes its own `meta` member.
fn native<S: SolutionSource>(
    source: &mut S,
    out: &mut RowOut<'_>,
    send: Option<usize>,
    metadata: Option<NativeJsonMetadata<'_>>,
) -> Result<()> {
    let started = Instant::now();
    let initial_exec = source.exec_ms();
    source.start()?;
    if let Some(boolean) = source.boolean() {
        out.write_all(b"{\"queryType\":\"ASK\",\"boolean\":")?;
        out.write_all(if boolean { b"true" } else { b"false" })?;
        return source.native_trailer(out, None, send, metadata, started, initial_exec);
    }
    let mut explicit = Explicit::new(&mut *out);
    explicit.begin_piece();
    explicit.write_all(b"{\"queryType\":\"SELECT\",\"vars\":")?;
    json(&mut explicit, &source.variables())?;
    explicit.write_all(b",\"rows\":[")?;
    explicit.end_piece()?;
    let mut rows = NativeRows {
        width: source.variables().len(),
        out: explicit,
        sent: 0,
        flush: S::FLUSH_FIRST,
    };
    source.drive(send, &mut rows)?;
    let sent = rows.sent;
    out.write_all(b"]")?;
    source.native_trailer(out, Some(sent), send, metadata, started, initial_exec)
}

struct NativeRows<'o, 'w> {
    out: Explicit<'o, 'w>,
    width: usize,
    sent: u64,
    /// flush after the first batch
    flush: bool,
}

impl BatchVisitor for NativeRows<'_, '_> {
    fn batch<B: RowBatch>(&mut self, batch: &mut B) -> Result<()> {
        let out = &mut self.out;
        for i in 0..batch.len() {
            let row = batch.row(i)?;
            out.begin_row()?;
            if self.sent > 0 {
                out.write_all(b",")?;
            }
            out.write_all(b"[")?;
            match row {
                RowView::Dense(terms) => {
                    for (c, term) in terms.iter().enumerate() {
                        if c > 0 {
                            out.write_all(b",")?;
                        }
                        json(&mut *out, &term.as_ref().map(|t| NativeTerm(t.as_ref())))?;
                    }
                }
                #[cfg(test)]
                RowView::Sparse(terms) => {
                    let mut bound = terms.iter().peekable();
                    for c in 0..self.width {
                        if c > 0 {
                            out.write_all(b",")?;
                        }
                        let term = bound
                            .next_if(|(col, _)| *col == c)
                            .map(|(_, t)| NativeTerm(t.as_ref().as_ref()));
                        json(&mut *out, &term)?;
                    }
                }
                RowView::Cells(cells) => {
                    let mut bound = cells.iter().peekable();
                    for c in 0..self.width {
                        if c > 0 {
                            out.write_all(b",")?;
                        }
                        let term =
                            bound
                                .next_if(|(col, _)| *col == c)
                                .map(|(_, cell)| match cell {
                                    CellView::Term { term, .. } => {
                                        NativeTerm(term.as_ref().as_ref())
                                    }
                                    CellView::Cached(_)
                                    | CellView::Wire { .. }
                                    | CellView::WireDirect(_)
                                    | CellView::RawKey { .. }
                                    | CellView::Inline(_) => {
                                        unreachable!("Native JSON does not use FormatCache")
                                    }
                                });
                        json(&mut *out, &term)?;
                    }
                }
                RowView::ScratchCells { cells, .. } => {
                    let mut bound = cells.iter().peekable();
                    for c in 0..self.width {
                        if c > 0 {
                            out.write_all(b",")?;
                        }
                        let term =
                            bound
                                .next_if(|(col, _)| *col == c)
                                .map(|(_, cell)| match cell {
                                    ScratchCell::Term { term, .. } => {
                                        NativeTerm(term.as_ref().as_ref())
                                    }
                                    ScratchCell::Cached(_)
                                    | ScratchCell::Wire(_)
                                    | ScratchCell::RawKey { .. }
                                    | ScratchCell::Inline(_) => {
                                        unreachable!("Native JSON does not use FormatCache")
                                    }
                                });
                        json(&mut *out, &term)?;
                    }
                }
            }
            out.write_all(b"]")?;
            out.end_row(1)?;
            self.sent += 1;
        }
        // the first batch's rows reach a writer that commits on a flush
        if std::mem::take(&mut self.flush) {
            out.flush()?;
        }
        Ok(())
    }
}

/// Run `write` on a graph source into the writers' buffer, on the source's stack, failing
/// the source with its error.
fn graphs<S: GraphSource>(
    source: &mut S,
    mut output: impl Output,
    rows: &RowCount,
    mut write: impl FnMut(&mut S, &mut RowOut<'_>, &Cell<u64>) -> Result<()>,
) -> Result<Option<CursorStats>> {
    let ctx = source.ctx();
    let depth = source.stack_depth();
    let result = write_buffered(
        output.writer(),
        rows,
        Some(ctx),
        &mut |out, staged| match depth {
            Some(depth) => crate::sparql::depth::with_stack(depth, || write(source, out, staged)),
            None => write(source, out, staged),
        },
    )
    .and_then(|()| output.complete());
    match result {
        Ok(()) => Ok(source.stats()),
        Err(error) => {
            source.fail_output(&error);
            Err(error)
        }
    }
}

/// The oxrdfio formats from either source. A format without datasets leaves out the
/// named-graph quads, as Fuseki writes it.
fn rdf<S: GraphSource>(
    source: &mut S,
    format: RdfFormat,
    prefixes: &[(String, String)],
    out: &mut RowOut<'_>,
    staged: &Cell<u64>,
    send: Option<usize>,
) -> Result<()> {
    let _charge = source.charge(
        (128 << 10)
            + prefixes
                .iter()
                .map(|(a, b)| (a.len() + b.len()) as u64 * 4 + 128)
                .sum::<u64>(),
    )?;
    let serializer = source.serializer(format, prefixes)?;
    let datasets = format.supports_datasets();
    if S::FLUSH_FIRST {
        // the serializer holds the writer, and the first batch's flush goes past it
        let shared = RefCell::new(out);
        let mut rows = RdfRows {
            writer: serializer.for_writer(Shared(&shared)),
            datasets,
            staged,
            flush: Some(|| shared.borrow_mut().flush()),
        };
        source.drive(send, &mut rows)?;
        rows.writer.finish().map_err(io)?;
    } else {
        let mut rows = RdfRows {
            writer: serializer.for_writer(out),
            datasets,
            staged,
            flush: None::<fn() -> std::io::Result<()>>,
        };
        source.drive(send, &mut rows)?;
        rows.writer.finish().map_err(io)?;
    }
    Ok(())
}

struct RdfRows<'v, W: Write, F> {
    writer: oxrdfio::WriterQuadSerializer<W>,
    datasets: bool,
    staged: &'v Cell<u64>,
    /// the flush after the first batch
    flush: Option<F>,
}

impl<W: Write, F: FnOnce() -> std::io::Result<()>> StatementVisitor for RdfRows<'_, W, F> {
    #[inline]
    fn statement(&mut self, statement: Statement<'_>) -> Result<()> {
        match statement {
            Statement::Triple(t) => self.writer.serialize_triple(t),
            Statement::Quad(q) if self.datasets || q.graph_name.is_default_graph() => {
                self.writer.serialize_quad(q)
            }
            Statement::Quad(_) => return Ok(()),
        }
        .map_err(io)?;
        self.staged.set(self.staged.get() + 1);
        Ok(())
    }

    fn first_batch(&mut self) -> Result<()> {
        match self.flush.take() {
            Some(flush) => flush().map_err(io),
            None => Ok(()),
        }
    }
}

/// Jena's syntaxes from either source. TriX, RDF Thrift and RDF Protobuf also hold the
/// quads, each statement in the message of its own kind, and RDF/JSON, which holds one
/// graph, the default graph only.
fn jena<S: GraphSource>(
    source: &mut S,
    format: JenaFormat,
    out: &mut RowOut<'_>,
    staged: &Cell<u64>,
    send: Option<usize>,
) -> Result<()> {
    let charge = source.charge(128 << 10)?;
    // RDF/JSON groups the triples by subject and writes them all at the end, so they
    // count by subject as `finish_counted` writes them
    let deferred = format == JenaFormat::RdfJson;
    if S::FLUSH_FIRST {
        // the writer holds the output, and the first batch's flush goes past it
        let shared = RefCell::new(out);
        let mut rows = JenaRows::<S, _, _> {
            writer: crate::jena_formats::RdfWriter::new(format, Shared(&shared)),
            format,
            deferred,
            charge,
            staged,
            flush: Some(|| shared.borrow_mut().flush()),
        };
        source.drive(send, &mut rows)?;
        rows.writer
            .finish_counted(|n| staged.set(staged.get() + n))
            .map_err(io)?;
    } else {
        let mut rows = JenaRows::<S, _, _> {
            writer: crate::jena_formats::RdfWriter::new(format, out),
            format,
            deferred,
            charge,
            staged,
            flush: None::<fn() -> std::io::Result<()>>,
        };
        source.drive(send, &mut rows)?;
        rows.writer
            .finish_counted(|n| staged.set(staged.get() + n))
            .map_err(io)?;
    }
    Ok(())
}

struct JenaRows<'v, S: GraphSource, W: Write, F> {
    writer: crate::jena_formats::RdfWriter<W>,
    format: JenaFormat,
    deferred: bool,
    charge: S::Charge,
    staged: &'v Cell<u64>,
    /// the flush after the first batch
    flush: Option<F>,
}

impl<S: GraphSource, W: Write, F: FnOnce() -> std::io::Result<()>> StatementVisitor
    for JenaRows<'_, S, W, F>
{
    #[inline]
    fn statement(&mut self, statement: Statement<'_>) -> Result<()> {
        if self.format == JenaFormat::RdfJson {
            S::keep(&mut self.charge, statement)?;
        }
        match statement {
            Statement::Triple(t) => self.writer.triple(t).map_err(io)?,
            // a default-graph statement is a triple whichever source produced it
            Statement::Quad(q) if self.format.quads() && !q.graph_name.is_default_graph() => {
                self.writer.quad(q).map_err(io)?
            }
            Statement::Quad(q) if q.graph_name.is_default_graph() => self
                .writer
                .triple(&oxrdf::Triple::new(
                    q.subject.clone(),
                    q.predicate.clone(),
                    q.object.clone(),
                ))
                .map_err(io)?,
            Statement::Quad(_) => return Ok(()),
        }
        if !self.deferred {
            self.staged.set(self.staged.get() + 1);
        }
        Ok(())
    }

    fn first_batch(&mut self) -> Result<()> {
        match self.flush.take() {
            Some(flush) => flush().map_err(io),
            None => Ok(()),
        }
    }
}

/// The native document of a CONSTRUCT or DESCRIBE from either source, in the source's
/// layout. Its statements are written by hand, cell by cell.
fn native_graph<S: GraphSource>(
    source: &mut S,
    out: &mut RowOut<'_>,
    staged: &Cell<u64>,
    send: Option<usize>,
    metadata: Option<NativeJsonMetadata<'_>>,
) -> Result<()> {
    let started = Instant::now();
    source.native_start()?;
    let _charge = source.charge(4096)?;
    let layout = source.native_layout();
    out.write_all(b"{\"queryType\":")?;
    json(&mut *out, &source.kind())?;
    out.write_all(b",\"triples\":[")?;
    let mut rows = NativeGraphRows {
        out: &mut *out,
        staged,
        in_triples: true,
        fold_default: layout == NativeGraphLayout::Streamed,
        section: 0,
        sent: 0,
        flush: S::FLUSH_FIRST,
    };
    source.drive(send, &mut rows)?;
    let (sent, in_triples) = (rows.sent, rows.in_triples);
    out.write_all(b"]")?;
    if in_triples && layout == (NativeGraphLayout::Split { quads: true }) {
        out.write_all(b",\"quads\":[]")?;
    }
    source.native_trailer(out, sent, send, metadata, started)
}

struct NativeGraphRows<'o, 'w> {
    out: &'o mut RowOut<'w>,
    staged: &'o Cell<u64>,
    /// the statements go into `triples`, until the first quad of a split layout
    in_triples: bool,
    /// a default-graph quad goes into `triples` while it is open, for a cursor's layout
    fold_default: bool,
    /// the statements written into the open array
    section: u64,
    sent: u64,
    /// flush after the first batch
    flush: bool,
}

impl StatementVisitor for NativeGraphRows<'_, '_> {
    #[inline]
    fn statement(&mut self, statement: Statement<'_>) -> Result<()> {
        let out = &mut *self.out;
        match statement {
            Statement::Triple(t) => {
                if self.section > 0 {
                    out.write_all(b",")?;
                }
                let t = t.as_ref();
                if self.in_triples {
                    json(
                        &mut *out,
                        &[
                            NativeTerm(t.subject.into()),
                            NativeTerm(t.predicate.into()),
                            NativeTerm(t.object),
                        ],
                    )?;
                } else {
                    json(
                        &mut *out,
                        &[
                            Some(NativeTerm(t.subject.into())),
                            Some(NativeTerm(t.predicate.into())),
                            Some(NativeTerm(t.object)),
                            None,
                        ],
                    )?;
                }
            }
            // a cursor's default-graph statement belongs in `triples` while it is open
            Statement::Quad(q)
                if self.fold_default && self.in_triples && q.graph_name.is_default_graph() =>
            {
                if self.section > 0 {
                    out.write_all(b",")?;
                }
                let q = q.as_ref();
                json(
                    &mut *out,
                    &[
                        NativeTerm(q.subject.into()),
                        NativeTerm(q.predicate.into()),
                        NativeTerm(q.object),
                    ],
                )?;
            }
            Statement::Quad(q) => {
                if std::mem::take(&mut self.in_triples) {
                    out.write_all(b"],\"quads\":[")?;
                    self.section = 0;
                }
                if self.section > 0 {
                    out.write_all(b",")?;
                }
                let q = q.as_ref();
                let graph = match q.graph_name {
                    oxrdf::GraphNameRef::NamedNode(n) => Some(NativeTerm(n.into())),
                    oxrdf::GraphNameRef::BlankNode(b) => Some(NativeTerm(b.into())),
                    oxrdf::GraphNameRef::DefaultGraph => None,
                };
                json(
                    &mut *out,
                    &[
                        Some(NativeTerm(q.subject.into())),
                        Some(NativeTerm(q.predicate.into())),
                        Some(NativeTerm(q.object)),
                        graph,
                    ],
                )?;
            }
        }
        self.staged.set(self.staged.get() + 1);
        self.section += 1;
        self.sent += 1;
        Ok(())
    }

    fn first_batch(&mut self) -> Result<()> {
        // the first batch's statements reach a writer that commits on a flush
        if std::mem::take(&mut self.flush) {
            self.out.flush()?;
        }
        Ok(())
    }
}

/// Test-only SELECT writer exposing `FormatCache` limits and inspection of cached IDs
/// right before the encoder drops, so differential tests compare cached vs uncached
/// serialization through the exact production `EagerSolutions` and `CursorSolutions`
/// drivers.
#[cfg(test)]
pub(super) fn write_select_with_limits(
    source: Source<'_>,
    fmt: SolutionsFormat,
    limits: Option<super::cache::CacheLimits>,
    probe_ids: &[crate::id::Id],
    writer: &mut dyn Write,
) -> Result<(super::cache::CacheStats, Vec<bool>)> {
    fn run<S: SolutionSource>(
        source: &mut S,
        fmt: SolutionsFormat,
        limits: Option<super::cache::CacheLimits>,
        probe_ids: &[crate::id::Id],
        out: &mut RowOut<'_>,
    ) -> Result<(super::cache::CacheStats, Vec<bool>)> {
        source.start()?;
        let cache = match limits {
            Some(limits) => FormatCache::with_limits_borrowed(out.ctx(), limits),
            None => FormatCache::disabled(),
        };
        let width = source.variables().len();
        let mut explicit = Explicit::new(out);
        let inspect = |c: &FormatCache<'_>| {
            (
                c.stats(),
                probe_ids.iter().map(|&id| c.contains_id(id)).collect(),
            )
        };
        match fmt {
            SolutionsFormat::Tsv => {
                Tsv::header(&mut explicit, source.variables()).map_err(io)?;
                let mut rows = EncodedRows {
                    out: explicit,
                    width,
                    flush: S::FLUSH_FIRST,
                    encoder: Tsv::with_cache(cache),
                };
                source.drive(None, &mut rows)?;
                Ok(inspect(rows.encoder.cache()))
            }
            SolutionsFormat::Csv => {
                Csv::header(&mut explicit, source.variables()).map_err(io)?;
                let mut rows = EncodedRows {
                    out: explicit,
                    width,
                    flush: S::FLUSH_FIRST,
                    encoder: Csv::with_cache(cache),
                };
                source.drive(None, &mut rows)?;
                Ok(inspect(rows.encoder.cache()))
            }
            SolutionsFormat::Json => {
                let json = Json::new_with_cache(explicit.ctx(), source.variables(), cache)?;
                Json::header(&mut explicit, source.variables()).map_err(io)?;
                let mut rows = EncodedRows {
                    out: explicit,
                    width,
                    flush: S::FLUSH_FIRST,
                    encoder: json,
                };
                source.drive(None, &mut rows)?;
                Json::footer(&mut rows.out).map_err(io)?;
                Ok(inspect(rows.encoder.cache()))
            }
            SolutionsFormat::Xml => {
                let xml = Xml::new_with_cache(explicit.ctx(), source.variables(), cache)?;
                Xml::header(&mut explicit, source.variables()).map_err(io)?;
                let mut rows = EncodedRows {
                    out: explicit,
                    width,
                    flush: S::FLUSH_FIRST,
                    encoder: xml,
                };
                source.drive(None, &mut rows)?;
                Xml::footer(&mut rows.out).map_err(io)?;
                Ok(inspect(rows.encoder.cache()))
            }
            SolutionsFormat::Sparkles => unreachable!("native JSON uses its own writer"),
        }
    }

    let rows = RowCount::new();
    let mut result_info = None;
    match source {
        Source::Result(r) => {
            let wire = WireFormat::from_solutions(fmt).expect("native JSON uses its own writer");
            let mut src = EagerSolutions {
                r,
                mode: EagerMode::Chunks(wire),
            };
            let ctx = src.ctx();
            write_buffered(writer, &rows, Some(ctx), &mut |out, _| {
                result_info = Some(run(&mut src, fmt, limits, probe_ids, out)?);
                Ok(())
            })?;
        }
        Source::Select(cursor) => {
            let mut src = CursorSolutions { cursor };
            let ctx = src.ctx();
            write_buffered(writer, &rows, Some(ctx), &mut |out, _| {
                result_info = Some(run(&mut src, fmt, limits, probe_ids, out)?);
                Ok(())
            })?;
        }
        Source::Graph(_) => unreachable!("SELECT sources only"),
    }
    Ok(result_info.expect("result info captured"))
}

#[cfg(test)]
mod rendered_release_tests {
    use super::*;
    use crate::sparql::ctx::Charge;

    /// A batch of one-column rows that are all unbound, each rendered as its line end,
    /// whose rendered rows hold a charge on the query until the writer gives them back.
    struct Rendered<'c> {
        rows: usize,
        rendered: Option<Charge<'c>>,
        released: bool,
    }

    impl RowBatch for Rendered<'_> {
        fn len(&self) -> usize {
            self.rows
        }

        fn row(&mut self, _i: usize) -> Result<RowView<'_>> {
            Ok(RowView::Cells(&[]))
        }

        fn row_cached(&mut self, _i: usize, _cache: &FormatCache<'_>) -> Result<RowView<'_>> {
            Ok(RowView::Cells(&[]))
        }

        fn rendered(&mut self, _i: usize) -> Result<Option<&[u8]>> {
            Ok(self.rendered.as_ref().map(|_| &b"\n"[..]))
        }

        fn has_rendered(&self) -> bool {
            self.rendered.is_some()
        }

        fn release_rendered(&mut self) -> bool {
            let held = self.rendered.take().is_some();
            self.released |= held;
            held
        }
    }

    /// When a batch's rendered rows fit but leave no room for the writer's row marks to
    /// grow, the writer gives the rendered rows back and writes the rest of the batch from
    /// its cells, instead of failing on a budget that the per-cell path fits in.
    #[test]
    fn a_refused_mark_growth_releases_the_rendered_rows() {
        let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
        let r = crate::sparql::query(
            store.snapshot(),
            "SELECT ?x WHERE { VALUES ?x { UNDEF } }",
            &crate::sparql::QueryOptions {
                no_cache: true,
                max_memory_bytes: Some(64 << 20),
                ..Default::default()
            },
        )
        .unwrap();
        let ctx = r.inner.ctx.clone();
        let rows = 5_000;
        let count = RowCount::new();
        let mut sink = Vec::new();
        let mut released = false;
        write_buffered(&mut sink, &count, Some(ctx.clone()), &mut |out, _| {
            let mut explicit = Explicit::new(out);
            Tsv::header(&mut explicit, &["x".to_string()]).map_err(io)?;
            // the rendered rows take all but a little of the room, too little for the
            // marks of the buffer's one-byte rows
            let room = ctx.memory_remaining();
            let mut batch = Rendered {
                rows,
                rendered: Some(ctx.charge(room - 1024)?),
                released: false,
            };
            let mut encoded = EncodedRows {
                out: explicit,
                width: 1,
                flush: false,
                encoder: Tsv::with_cache(FormatCache::disabled()),
            };
            let written = encoded.batch(&mut batch);
            released = batch.released;
            written
        })
        .unwrap();
        assert!(released, "the writer gave the rendered rows back");
        let mut want = b"?x\n".to_vec();
        want.extend(std::iter::repeat_n(b'\n', rows));
        assert_eq!(sink, want);
        assert_eq!(count.get(), rows as u64);
    }
}
