//! Resumable cursor writers that can drain a query in place up to a byte threshold and
//! move across threads to a streaming producer if the body grows past it (item 534).

use super::cache::FormatCache;
use super::encode::{
    Csv, Json, SizeLimit, Tsv, WireFormat, Xml, json_escape_len, text_key_as_term_ref,
    with_inline_term_ref,
};
use super::rowout::{
    Explicit, FIRST_MARKS, LEDGER_MARK_BYTES, MARK_BYTES, OUTPUT_BUFFER, write_buffered_counted,
};
use super::source::{
    CellView, CursorCharge, CursorRows, RowBatch, RowView, ScratchCell,
    write_graph_cursor_native_trailer, write_select_cursor_native_trailer,
};
use super::{
    Format, NativeJsonMetadata, NativeTerm, RowCharge, RowCount, RowLedger, RowOut,
    SolutionsFormat, io, json,
};
use crate::error::{Error, Result};
use crate::jena_formats::{JenaFormat, RdfWriter, ThriftResults};
use crate::sparql::ctx::{Ctx, OwnedCharge};
use crate::sparql::cursor::{DecodedBatch, TermCache, WireBatchCache, WireDecodedBatch};
use crate::sparql::{CursorStats, GraphBatch, GraphCursor, QueryBatch, QueryCursor};
use oxrdf::Quad;
use parking_lot::Mutex;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Owned version of [`NativeJsonMetadata`] so a resumable cursor writer can move across
/// threads between batches.
#[derive(Clone)]
pub struct OwnedNativeJsonMetadata {
    pub commit: u64,
    pub dataset_id: String,
    pub io: Option<Arc<crate::ioacct::Profile>>,
    pub read_receipt: Option<Arc<crate::read_receipt::ReadReceiptV1>>,
}

impl OwnedNativeJsonMetadata {
    fn as_ref(&self) -> NativeJsonMetadata<'_> {
        NativeJsonMetadata {
            commit: self.commit,
            dataset_id: &self.dataset_id,
            io: self.io.as_deref(),
            read_receipt: self.read_receipt.as_deref(),
        }
    }
}

/// Owned options for a resumable [`CursorWriter`].
pub struct CursorWriteOptions {
    pub format: Format,
    pub send: Option<usize>,
    pub prefixes: Vec<(String, String)>,
    pub metadata: Option<OwnedNativeJsonMetadata>,
    pub ledger: Option<RowLedger>,
}

/// Result of writing a cursor up to a byte threshold in place.
pub enum WriteStep {
    /// The cursor finished (or reached `send`) and its complete body, including any
    /// footer or native trailer, was written.
    Done(CursorStats),
    /// Output crossed the byte threshold before completing. Move the writer to a
    /// background streaming task and call [`CursorWriter::finish`] to stream the rest.
    Paused,
}

/// Resumable writer for either a `SELECT` or a graph (`CONSTRUCT`/`DESCRIBE`) cursor.
pub enum CursorWriter<W: Write + Send + 'static> {
    Select(Box<SelectWriter>),
    Graph(Box<GraphWriter<W>>),
}

impl<W: Write + Send + 'static> CursorWriter<W> {
    pub fn select(cursor: QueryCursor, options: CursorWriteOptions) -> Self {
        Self::Select(Box::new(SelectWriter::new(cursor, options)))
    }

    pub fn graph(cursor: GraphCursor, options: CursorWriteOptions) -> Self {
        Self::Graph(Box::new(GraphWriter::new(cursor, options)))
    }

    /// Pull and serialize rows/statements into `writer` until the cursor ends or total
    /// output exceeds `limit_bytes`. Keeps `writer` inside the caller's `Option<W>` across
    /// normal returns and panic unwinds so the caller can always recover it.
    pub fn write_until(&mut self, writer: &mut Option<W>, limit_bytes: u64) -> Result<WriteStep> {
        match self {
            Self::Select(s) => {
                let w = writer.as_mut().expect("cursor writer present");
                s.write_until(w, limit_bytes)
            }
            Self::Graph(g) => g.write_until(writer, limit_bytes),
        }
    }

    /// Finish writing all remaining rows/statements and the format footer/trailer into
    /// `writer`, using full decode-ahead parallelism on `SELECT` cursors. Keeps `writer`
    /// inside the caller's `Option<W>` across normal returns and panic unwinds.
    pub fn finish(&mut self, writer: &mut Option<W>) -> Result<CursorStats> {
        match self {
            Self::Select(s) => {
                let w = writer.as_mut().expect("cursor writer present");
                s.finish(w)
            }
            Self::Graph(g) => g.finish(writer),
        }
    }

    /// Rows/statements whose complete bytes have been accepted by the caller's writer.
    pub fn rows_written(&self) -> u64 {
        match self {
            Self::Select(s) => s.rows_written(),
            Self::Graph(g) => g.rows_written(),
        }
    }

    /// Current cursor statistics.
    pub fn stats(&self) -> CursorStats {
        match self {
            Self::Select(s) => s.cursor.stats(),
            Self::Graph(g) => g.cursor.stats(),
        }
    }

    /// The cursor's plan as it stands.
    pub fn plan(&self) -> &crate::sparql::CursorPlan {
        match self {
            Self::Select(s) => s.cursor.plan(),
            Self::Graph(g) => g.cursor.plan(),
        }
    }

    /// Serialized cursor plan for a failed Sparkles native JSON response.
    pub fn plan_value(&self) -> Option<serde_json::Value> {
        match self {
            Self::Select(s) => crate::sparql::depth::with_stack(s.cursor.stack_depth(), || {
                serde_json::to_value(s.cursor.plan()).ok()
            }),
            Self::Graph(g) => crate::sparql::depth::with_stack(g.cursor.stack_depth(), || {
                serde_json::to_value(g.cursor.plan()).ok()
            }),
        }
    }

    /// Mark the cursor failed when the transport fails outside the writer (for example,
    /// during hand-off channel setup before [`Self::finish`] runs).
    pub fn fail_output(&mut self, error: &Error) {
        match self {
            Self::Select(s) => s.cursor.fail_output(error),
            Self::Graph(g) => g.cursor.fail_output(error),
        }
    }
}

struct PendingSelectBatch {
    // Drop the term/wire cache before the batch backing, and both before the cursor.
    cache: Option<TermCache>,
    wire: Option<WireBatchCache>,
    batch: QueryBatch,
    next_row: usize,
    end_row: usize,
}

enum SelectState {
    Pending {
        format: Format,
        started: Instant,
        initial_exec: f64,
    },
    Tsv(Tsv<'static>),
    Csv(Csv<'static>),
    Json(Json<'static>),
    Xml(Xml<'static>),
    Thrift,
    Native {
        sent: u64,
        started: Instant,
        initial_exec: f64,
    },
}

impl SelectState {
    fn wire_format(&self) -> Option<WireFormat> {
        match self {
            SelectState::Tsv(_) => Some(WireFormat::Tsv),
            SelectState::Csv(_) => Some(WireFormat::Csv),
            SelectState::Json(_) => Some(WireFormat::Json),
            SelectState::Xml(_) => Some(WireFormat::Xml),
            SelectState::Pending { .. } | SelectState::Thrift | SelectState::Native { .. } => None,
        }
    }

    fn cache(&self) -> Option<&FormatCache<'static>> {
        match self {
            SelectState::Tsv(enc) => Some(enc.cache()),
            SelectState::Csv(enc) => Some(enc.cache()),
            SelectState::Json(enc) => Some(enc.cache()),
            SelectState::Xml(enc) => Some(enc.cache()),
            SelectState::Pending { .. } | SelectState::Thrift | SelectState::Native { .. } => None,
        }
    }

    fn cache_mut(&mut self) -> Option<&mut FormatCache<'static>> {
        match self {
            SelectState::Tsv(enc) => Some(enc.cache_mut()),
            SelectState::Csv(enc) => Some(enc.cache_mut()),
            SelectState::Json(enc) => Some(enc.cache_mut()),
            SelectState::Xml(enc) => Some(enc.cache_mut()),
            SelectState::Pending { .. } | SelectState::Thrift | SelectState::Native { .. } => None,
        }
    }

    fn has_cache_charge(&self) -> bool {
        self.cache().is_some_and(FormatCache::has_charge)
    }

    fn release_cache(&mut self) -> bool {
        self.cache_mut()
            .is_some_and(FormatCache::release_and_disable)
    }
}

#[inline]
fn is_memory_budget(error: &Error) -> bool {
    crate::sparql::ctx::is_memory_refusal(error)
}

/// Resumable writer for a `SELECT` cursor.
pub struct SelectWriter {
    // Drop pending batch and owned encoder charges before the cursor.
    pending: Option<PendingSelectBatch>,
    state: SelectState,
    cursor: QueryCursor,
    send: Option<usize>,
    remaining: usize,
    metadata: Option<OwnedNativeJsonMetadata>,
    ledger: Option<RowLedger>,
    rows_written: u64,
    emitted_bytes: u64,
    header_written: bool,
    rows_done: bool,
    finished: bool,
}

impl SelectWriter {
    pub fn new(cursor: QueryCursor, options: CursorWriteOptions) -> Self {
        let initial_exec = cursor.stats().timing.exec_ms;
        Self {
            pending: None,
            state: SelectState::Pending {
                format: options.format,
                started: Instant::now(),
                initial_exec,
            },
            cursor,
            send: options.send,
            remaining: options.send.unwrap_or(usize::MAX),
            metadata: options.metadata,
            ledger: options.ledger,
            rows_written: 0,
            emitted_bytes: 0,
            header_written: false,
            rows_done: false,
            finished: false,
        }
    }

    fn ensure_initialized(&mut self) -> Result<()> {
        let SelectState::Pending {
            format,
            started,
            initial_exec,
        } = self.state
        else {
            return Ok(());
        };
        let ctx = self.cursor.output_ctx();
        self.state = match format {
            Format::Solutions(SolutionsFormat::Tsv) => SelectState::Tsv(Tsv::new_owned(&ctx)),
            Format::Solutions(SolutionsFormat::Csv) => SelectState::Csv(Csv::new_owned(&ctx)),
            Format::Solutions(SolutionsFormat::Json) => {
                SelectState::Json(Json::new_owned(&ctx, self.cursor.variables())?)
            }
            Format::Solutions(SolutionsFormat::Xml) => {
                SelectState::Xml(Xml::new_owned(&ctx, self.cursor.variables())?)
            }
            Format::Solutions(SolutionsFormat::Sparkles) => SelectState::Native {
                sent: 0,
                started,
                initial_exec,
            },
            Format::ResultsThrift => SelectState::Thrift,
            Format::Rdf(_) | Format::Jena(_) => {
                return Err(Error::invalid(
                    "a SELECT cursor is written in a result format",
                ));
            }
        };
        Ok(())
    }

    pub fn rows_written(&self) -> u64 {
        self.rows_written
    }

    pub fn write_until(&mut self, writer: &mut dyn Write, limit_bytes: u64) -> Result<WriteStep> {
        if self.finished {
            return Ok(if self.emitted_bytes > limit_bytes {
                WriteStep::Paused
            } else {
                WriteStep::Done(self.cursor.stats())
            });
        }
        if let Err(error) = self.ensure_initialized() {
            self.cursor.fail_output(&error);
            return Err(error);
        }
        let ctx = self.cursor.output_ctx();
        let count = match &self.ledger {
            Some(l) => RowCount::with_ledger(l.clone()),
            None => RowCount::new(),
        };
        let mut paused = false;
        let result = write_buffered_counted(writer, &count, Some(ctx), &mut |out, _| {
            self.cursor.check()?;
            self.write_header_if_needed(out)?;
            if self
                .emitted_bytes
                .saturating_add(out.written_and_buffered())
                > limit_bytes
            {
                paused = true;
                return Ok(());
            }
            if !self.rows_done {
                let mut row_charge = RowCharge::default();
                // Finish any batch that paused on an earlier `write_until` call.
                if let Some(pending) = self.pending.take()
                    && self.write_pending_until(pending, out, &mut row_charge, limit_bytes)?
                {
                    paused = true;
                    return Ok(());
                }
                while self.remaining > 0 {
                    let Some(batch) = self.cursor.next_batch_at_most(self.remaining)? else {
                        break;
                    };
                    let (cache, wire) = match self.state.wire_format() {
                        Some(fmt) => (None, batch.wire_cache(fmt)?),
                        None => (batch.term_cache()?, None),
                    };
                    let end_row = batch.len().min(self.remaining);
                    let pending = PendingSelectBatch {
                        cache,
                        wire,
                        batch,
                        next_row: 0,
                        end_row,
                    };
                    if self.write_pending_until(pending, out, &mut row_charge, limit_bytes)? {
                        paused = true;
                        return Ok(());
                    }
                }
                drop(row_charge);
                self.rows_done = true;
            }
            if self.remaining == 0 {
                self.cursor.enough();
            }
            self.cursor.check()?;
            let current = self
                .emitted_bytes
                .saturating_add(out.written_and_buffered());
            if current.saturating_add(select_footer_min_bytes(&self.state)) > limit_bytes {
                paused = true;
                return Ok(());
            }
            self.write_footer(out)?;
            self.finished = true;
            Ok(())
        });
        self.rows_written += count.get();
        match result {
            Ok(taken) => {
                self.emitted_bytes = self.emitted_bytes.saturating_add(taken);
                if paused || self.emitted_bytes > limit_bytes {
                    Ok(WriteStep::Paused)
                } else {
                    Ok(WriteStep::Done(self.cursor.stats()))
                }
            }
            Err(error) => {
                self.cursor.fail_output(&error);
                Err(error)
            }
        }
    }

    pub fn finish(&mut self, writer: &mut dyn Write) -> Result<CursorStats> {
        if self.finished {
            return Ok(self.cursor.stats());
        }
        if let Err(error) = self.ensure_initialized() {
            self.cursor.fail_output(&error);
            return Err(error);
        }
        let ctx = self.cursor.output_ctx();
        let count = match &self.ledger {
            Some(l) => RowCount::with_ledger(l.clone()),
            None => RowCount::new(),
        };
        let result = write_buffered_counted(writer, &count, Some(ctx), &mut |out, _| {
            self.cursor.check()?;
            self.write_header_if_needed(out)?;
            if !self.rows_done {
                let mut row_charge = RowCharge::default();
                let width = self.cursor.variables().len();
                if let Some(PendingSelectBatch {
                    cache,
                    wire,
                    batch,
                    next_row,
                    end_row,
                }) = self.pending.take()
                {
                    let decoded = cache.map(|c| DecodedBatch::new(&batch, c));
                    let mut wire_decoded = wire.map(|w| WireDecodedBatch::new(&batch, w));
                    let rendered = wire_decoded.as_mut().and_then(|w| w.take_rendered());
                    let had_rendered = rendered.is_some();
                    let mut rows = if let Some(w) = wire_decoded.as_ref() {
                        match CursorRows::new_wire(
                            &self.cursor,
                            &batch,
                            Some(w),
                            rendered,
                            &mut row_charge,
                            end_row,
                        ) {
                            Ok(rows) => rows,
                            // the rendered rows went with the refused rows
                            Err(error)
                                if is_memory_budget(&error)
                                    && (had_rendered || self.state.release_cache()) =>
                            {
                                CursorRows::new_wire(
                                    &self.cursor,
                                    &batch,
                                    Some(w),
                                    None,
                                    &mut row_charge,
                                    end_row,
                                )?
                            }
                            Err(error) => return Err(error),
                        }
                    } else {
                        match CursorRows::new(
                            &self.cursor,
                            &batch,
                            decoded.as_ref(),
                            &mut row_charge,
                            end_row,
                        ) {
                            Ok(rows) => rows,
                            Err(error)
                                if is_memory_budget(&error) && self.state.release_cache() =>
                            {
                                CursorRows::new(
                                    &self.cursor,
                                    &batch,
                                    decoded.as_ref(),
                                    &mut row_charge,
                                    end_row,
                                )?
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    let mut explicit = Explicit::new(&mut *out);
                    for i in next_row..end_row {
                        write_batch_select_row(
                            &mut self.state,
                            &mut rows,
                            i,
                            &mut explicit,
                            width,
                        )?;
                        self.remaining -= 1;
                    }
                    drop(rows);
                    drop(wire_decoded);
                    drop(decoded);
                    drop(batch);
                }
                if self.remaining > 0 {
                    let send_left = self.send.map(|_| self.remaining);
                    let mut left = self.remaining;
                    let state = &mut self.state;
                    let remaining = if let Some(fmt) = state.wire_format() {
                        self.cursor.for_each_wire_decoded(
                            send_left,
                            fmt,
                            |cursor, batch, mut wire| {
                                let len = batch.len().min(left);
                                let rendered = wire.as_mut().and_then(|w| w.take_rendered());
                                let had_rendered = rendered.is_some();
                                let wire = wire.map(|w| &*w);
                                let mut rows = match CursorRows::new_wire(
                                    cursor,
                                    batch,
                                    wire,
                                    rendered,
                                    &mut row_charge,
                                    len,
                                ) {
                                    Ok(rows) => rows,
                                    // the rendered rows went with the refused rows
                                    Err(error)
                                        if is_memory_budget(&error)
                                            && (had_rendered || state.release_cache()) =>
                                    {
                                        CursorRows::new_wire(
                                            cursor,
                                            batch,
                                            wire,
                                            None,
                                            &mut row_charge,
                                            len,
                                        )?
                                    }
                                    Err(error) => return Err(error),
                                };
                                let mut explicit = Explicit::new(&mut *out);
                                for i in 0..len {
                                    write_batch_select_row(
                                        state,
                                        &mut rows,
                                        i,
                                        &mut explicit,
                                        width,
                                    )?;
                                }
                                left -= len;
                                Ok(())
                            },
                        )?
                    } else {
                        self.cursor
                            .for_each_decoded(send_left, |cursor, batch, decoded| {
                                let len = batch.len().min(left);
                                let mut rows =
                                    CursorRows::new(cursor, batch, decoded, &mut row_charge, len)?;
                                let mut explicit = Explicit::new(&mut *out);
                                for i in 0..len {
                                    write_batch_select_row(
                                        state,
                                        &mut rows,
                                        i,
                                        &mut explicit,
                                        width,
                                    )?;
                                }
                                left -= len;
                                Ok(())
                            })?
                    };
                    self.remaining = remaining;
                }
                drop(row_charge);
                self.rows_done = true;
            }
            if self.remaining == 0 {
                self.cursor.enough();
            }
            self.cursor.check()?;
            self.write_footer(out)?;
            self.finished = true;
            Ok(())
        });
        self.rows_written += count.get();
        match result {
            Ok(taken) => {
                self.emitted_bytes = self.emitted_bytes.saturating_add(taken);
                Ok(self.cursor.stats())
            }
            Err(error) => {
                self.cursor.fail_output(&error);
                Err(error)
            }
        }
    }

    fn write_header_if_needed(&mut self, out: &mut RowOut<'_>) -> Result<()> {
        if self.header_written {
            return Ok(());
        }
        self.cursor.check()?;
        let vars = self.cursor.variables();
        match &self.state {
            SelectState::Pending { .. } => unreachable!("select writer initialized"),
            SelectState::Tsv(_) => {
                let mut explicit = Explicit::new(out);
                Tsv::header(&mut explicit, vars).map_err(io)?;
            }
            SelectState::Csv(_) => {
                let mut explicit = Explicit::new(out);
                Csv::header(&mut explicit, vars).map_err(io)?;
            }
            SelectState::Json(_) => {
                let mut explicit = Explicit::new(out);
                Json::header(&mut explicit, vars).map_err(io)?;
            }
            SelectState::Xml(_) => {
                let mut explicit = Explicit::new(out);
                Xml::header(&mut explicit, vars).map_err(io)?;
            }
            SelectState::Thrift => {
                out.begin_piece();
                let mut thrift = ThriftResults::new(Explicit::new(out), vars).map_err(io)?;
                thrift.get_mut().end_piece().map_err(io)?;
            }
            SelectState::Native { .. } => {
                let mut explicit = Explicit::new(out);
                explicit.begin_piece();
                explicit.write_all(b"{\"queryType\":\"SELECT\",\"vars\":")?;
                json(&mut explicit, &vars)?;
                explicit.write_all(b",\"rows\":[")?;
                explicit.end_piece()?;
            }
        }
        self.header_written = true;
        Ok(())
    }

    /// Write rows of `pending` until it ends or `limit_bytes` is exceeded.
    /// Returns `Ok(true)` if paused (saving any remaining rows into `self.pending`).
    fn write_pending_until(
        &mut self,
        pending: PendingSelectBatch,
        out: &mut RowOut<'_>,
        row_charge: &mut RowCharge,
        limit_bytes: u64,
    ) -> Result<bool> {
        let PendingSelectBatch {
            cache,
            wire,
            batch,
            next_row,
            end_row,
        } = pending;
        let width = self.cursor.variables().len();
        let decoded = cache.map(|c| DecodedBatch::new(&batch, c));
        let wire_decoded = wire.map(|w| WireDecodedBatch::new(&batch, w));
        let mut rows = if let Some(w) = wire_decoded.as_ref() {
            // this path writes each row from its cells, and the rendered rows stay with
            // the batch for the rest of it
            match CursorRows::new_wire(&self.cursor, &batch, Some(w), None, row_charge, end_row) {
                Ok(rows) => rows,
                Err(error) if is_memory_budget(&error) && self.state.release_cache() => {
                    CursorRows::new_wire(&self.cursor, &batch, Some(w), None, row_charge, end_row)?
                }
                Err(error) => return Err(error),
            }
        } else {
            match CursorRows::new(&self.cursor, &batch, decoded.as_ref(), row_charge, end_row) {
                Ok(rows) => rows,
                Err(error) if is_memory_budget(&error) && self.state.release_cache() => {
                    CursorRows::new(&self.cursor, &batch, decoded.as_ref(), row_charge, end_row)?
                }
                Err(error) => return Err(error),
            }
        };
        let mut explicit = Explicit::new(&mut *out);
        for i in next_row..end_row {
            let mut retried = false;
            loop {
                let row = match self.state.cache() {
                    Some(cache) => match rows.row_cached(i, cache) {
                        Ok(row) => row,
                        Err(error)
                            if !retried
                                && is_memory_budget(&error)
                                && self.state.release_cache() =>
                        {
                            retried = true;
                            continue;
                        }
                        Err(error) => return Err(error),
                    },
                    None => rows.row(i)?,
                };
                let current = self
                    .emitted_bytes
                    .saturating_add(explicit.written_and_buffered());
                let available = limit_bytes.saturating_sub(current);
                if !select_row_fits(&self.state, &row, width, available) {
                    drop(rows);
                    let cache = decoded.map(DecodedBatch::into_cache);
                    let wire = wire_decoded.map(WireDecodedBatch::into_cache);
                    self.pending = Some(PendingSelectBatch {
                        cache,
                        wire,
                        batch,
                        next_row: i,
                        end_row,
                    });
                    return Ok(true);
                }
                match write_select_row(&mut self.state, &mut explicit, row, width) {
                    Ok(()) => break,
                    Err(error)
                        if !retried
                            && self.state.has_cache_charge()
                            && (is_memory_budget(&error) || explicit.recover_memory_refusal()) =>
                    {
                        let _ = explicit.recover_memory_refusal();
                        self.state.release_cache();
                        retried = true;
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            self.remaining -= 1;
            if self
                .emitted_bytes
                .saturating_add(explicit.written_and_buffered())
                > limit_bytes
            {
                drop(rows);
                let cache = decoded.map(DecodedBatch::into_cache);
                let wire = wire_decoded.map(WireDecodedBatch::into_cache);
                if i + 1 < end_row {
                    self.pending = Some(PendingSelectBatch {
                        cache,
                        wire,
                        batch,
                        next_row: i + 1,
                        end_row,
                    });
                }
                return Ok(true);
            }
        }
        drop(rows);
        drop(wire_decoded);
        drop(decoded);
        drop(batch);
        Ok(false)
    }

    fn write_footer(&mut self, out: &mut RowOut<'_>) -> Result<()> {
        match &self.state {
            SelectState::Pending { .. } => unreachable!("select writer initialized"),
            SelectState::Tsv(_) | SelectState::Csv(_) => Ok(()),
            SelectState::Json(_) => {
                let mut explicit = Explicit::new(out);
                Json::footer(&mut explicit).map_err(io)
            }
            SelectState::Xml(_) => {
                let mut explicit = Explicit::new(out);
                Xml::footer(&mut explicit).map_err(io)
            }
            SelectState::Thrift => {
                let thrift = ThriftResults::resume(Explicit::new(out));
                thrift.finish().map_err(io).map(drop)
            }
            SelectState::Native {
                sent,
                started,
                initial_exec,
            } => {
                out.write_all(b"]")?;
                write_select_cursor_native_trailer(
                    &self.cursor,
                    out,
                    *sent,
                    self.metadata.as_ref().map(OwnedNativeJsonMetadata::as_ref),
                    *started,
                    *initial_exec,
                )
            }
        }
    }
}

#[derive(Clone, Copy)]
enum LiteralMetaMode {
    /// Format omits literal language tags and datatype IRIs (CSV).
    None,
    /// Format omits datatype IRIs only for Turtle/TSV shorthand XSD literals.
    NonTurtleShorthand,
    /// Format emits language tags and every non-`xsd:string` datatype IRI.
    All,
}

#[inline]
fn is_turtle_shorthand_datatype(datatype: oxrdf::NamedNodeRef<'_>) -> bool {
    matches!(
        datatype,
        oxrdf::vocab::xsd::STRING
            | oxrdf::vocab::xsd::BOOLEAN
            | oxrdf::vocab::xsd::INTEGER
            | oxrdf::vocab::xsd::DECIMAL
            | oxrdf::vocab::xsd::DOUBLE
    )
}

/// Cheap O(terms) `(min_bytes, max_bytes)` bounds for encoding `term` without scanning
/// string bytes. `min_bytes` is a strict lower bound; `max_bytes` is a strict upper bound
/// for any format whose per-byte escaping factor is at most `escape_factor`.
fn term_ref_size_bounds(
    term: oxrdf::TermRef<'_>,
    meta: LiteralMetaMode,
    escape_factor: u64,
    depth: usize,
) -> (u64, u64) {
    match term {
        oxrdf::TermRef::NamedNode(n) => {
            let len = n.as_str().len() as u64;
            (len, len.saturating_mul(escape_factor).saturating_add(32))
        }
        oxrdf::TermRef::BlankNode(b) => {
            let len = b.as_str().len() as u64;
            (len, len.saturating_mul(escape_factor).saturating_add(32))
        }
        oxrdf::TermRef::Literal(l) => {
            let val = l.value().len() as u64;
            let (min_meta, max_meta) = match meta {
                LiteralMetaMode::None => (0u64, 0u64),
                LiteralMetaMode::NonTurtleShorthand => {
                    if let Some(language) = l.language() {
                        let n = language.len() as u64;
                        (n, n)
                    } else if l.datatype() == oxrdf::vocab::xsd::STRING {
                        (0, 0)
                    } else {
                        let dt = l.datatype().as_str().len() as u64;
                        if is_turtle_shorthand_datatype(l.datatype()) {
                            (0, dt)
                        } else {
                            (dt, dt)
                        }
                    }
                }
                LiteralMetaMode::All => {
                    let n = if let Some(language) = l.language() {
                        language.len() as u64
                    } else if l.datatype() != oxrdf::vocab::xsd::STRING {
                        l.datatype().as_str().len() as u64
                    } else {
                        0
                    };
                    (n, n)
                }
            };
            let min = val.saturating_add(min_meta);
            let max = val
                .saturating_add(max_meta)
                .saturating_mul(escape_factor)
                .saturating_add(128);
            (min, max)
        }
        oxrdf::TermRef::Triple(t) => {
            let (s_min, s_max) =
                term_ref_size_bounds(t.subject.as_ref().into(), meta, escape_factor, depth + 1);
            let (p_min, p_max) =
                term_ref_size_bounds(t.predicate.as_ref().into(), meta, escape_factor, depth + 1);
            let (o_min, o_max) =
                term_ref_size_bounds(t.object.as_ref(), meta, escape_factor, depth + 1);
            let frame = 128u64.saturating_add((depth as u64).saturating_mul(16));
            (
                s_min.saturating_add(p_min).saturating_add(o_min),
                s_max
                    .saturating_add(p_max)
                    .saturating_add(o_max)
                    .saturating_add(frame),
            )
        }
    }
}

fn select_row_size_bounds(state: &SelectState, row: &RowView<'_>, width: usize) -> (u64, u64) {
    let (meta, escape_factor, base_max) = match state {
        SelectState::Pending { .. } => unreachable!("select writer initialized"),
        SelectState::Tsv(_) => (
            LiteralMetaMode::NonTurtleShorthand,
            2u64,
            (width as u64).saturating_add(1),
        ),
        SelectState::Csv(_) => (LiteralMetaMode::None, 2, (width as u64).saturating_add(2)),
        SelectState::Json(_) => (LiteralMetaMode::All, 6, 3),
        SelectState::Xml(_) => (LiteralMetaMode::All, 6, 17),
        SelectState::Thrift => (
            LiteralMetaMode::All,
            1,
            16u64.saturating_add((width as u64).saturating_mul(4)),
        ),
        SelectState::Native { .. } => (
            LiteralMetaMode::All,
            6,
            4u64.saturating_add((width as u64).saturating_mul(5)),
        ),
    };
    let cell_overhead = |col: usize| -> u64 {
        match state {
            SelectState::Json(enc) => (enc.key_len(col) as u64).saturating_add(1),
            SelectState::Xml(enc) => (enc.tag_len_at(col) as u64).saturating_add(10),
            _ => 0,
        }
    };
    let mut min = 0u64;
    let mut max = base_max;
    match row {
        RowView::Dense(terms) => {
            for (c, term) in terms.iter().enumerate() {
                if let Some(t) = term {
                    let (t_min, t_max) = term_ref_size_bounds(t.as_ref(), meta, escape_factor, 0);
                    min = min.saturating_add(t_min);
                    max = max.saturating_add(t_max).saturating_add(cell_overhead(c));
                }
            }
        }
        #[cfg(test)]
        RowView::Sparse(terms) => {
            for (c, t) in *terms {
                let (t_min, t_max) =
                    term_ref_size_bounds(t.as_ref().as_ref(), meta, escape_factor, 0);
                min = min.saturating_add(t_min);
                max = max.saturating_add(t_max).saturating_add(cell_overhead(*c));
            }
        }
        RowView::Cells(cells) => {
            for (c, cell) in *cells {
                let (t_min, t_max) = match cell {
                    CellView::Cached(span) => (span.len as u64, span.len as u64),
                    CellView::Wire { bytes, .. } | CellView::WireDirect(bytes) => {
                        (bytes.len() as u64, bytes.len() as u64)
                    }
                    CellView::RawKey { key, .. } => text_key_as_term_ref(key)
                        .map_or((0, 0), |t| term_ref_size_bounds(t, meta, escape_factor, 0)),
                    CellView::Inline(id) => with_inline_term_ref(*id, |t| {
                        term_ref_size_bounds(t, meta, escape_factor, 0)
                    })
                    .unwrap_or((0, 0)),
                    CellView::Term { term, .. } => {
                        term_ref_size_bounds(term.as_ref().as_ref(), meta, escape_factor, 0)
                    }
                };
                min = min.saturating_add(t_min);
                max = max.saturating_add(t_max).saturating_add(cell_overhead(*c));
            }
        }
        RowView::ScratchCells { cells, raw_keys } => {
            for (c, cell) in *cells {
                let (t_min, t_max) = match cell.as_cell_view(raw_keys) {
                    CellView::Cached(span) => (span.len as u64, span.len as u64),
                    CellView::Wire { bytes, .. } | CellView::WireDirect(bytes) => {
                        (bytes.len() as u64, bytes.len() as u64)
                    }
                    CellView::RawKey { key, .. } => text_key_as_term_ref(key)
                        .map_or((0, 0), |t| term_ref_size_bounds(t, meta, escape_factor, 0)),
                    CellView::Inline(id) => with_inline_term_ref(id, |t| {
                        term_ref_size_bounds(t, meta, escape_factor, 0)
                    })
                    .unwrap_or((0, 0)),
                    CellView::Term { term, .. } => {
                        term_ref_size_bounds(term.as_ref().as_ref(), meta, escape_factor, 0)
                    }
                };
                min = min.saturating_add(t_min);
                max = max.saturating_add(t_max).saturating_add(cell_overhead(*c));
            }
        }
    }
    (min, max)
}

/// Check whether encoding `row` fits within `available` bytes. Uses O(cols) length bounds
/// to accept normal small rows and reject obviously oversized rows without scanning string
/// contents, falling back to an exact zero-allocation encoder probe only when a row could
/// cross `available`.
fn select_row_fits(state: &SelectState, row: &RowView<'_>, width: usize, available: u64) -> bool {
    let (min_bytes, max_bytes) = select_row_size_bounds(state, row, width);
    if min_bytes > available {
        return false;
    }
    if max_bytes <= available {
        return true;
    }
    match state {
        SelectState::Pending { .. } => unreachable!("select writer initialized"),
        SelectState::Tsv(enc) => enc.row_fits(row, width, available),
        SelectState::Csv(enc) => enc.row_fits(row, width, available),
        SelectState::Json(enc) => enc.row_fits(row, available),
        SelectState::Xml(enc) => enc.row_fits(row, available),
        SelectState::Thrift => write_thrift_row(&mut SizeLimit::new(available), row, width).is_ok(),
        SelectState::Native { sent, .. } => {
            write_native_select_row(&mut SizeLimit::new(available), row, width, *sent == 0).is_ok()
        }
    }
}

fn select_footer_min_bytes(state: &SelectState) -> u64 {
    match state {
        SelectState::Pending { .. }
        | SelectState::Tsv(_)
        | SelectState::Csv(_)
        | SelectState::Thrift => 0,
        SelectState::Json(_) => 3,
        SelectState::Xml(_) => 19,
        SelectState::Native { .. } => 10,
    }
}

fn write_thrift_row(out: &mut impl Write, row: &RowView<'_>, width: usize) -> std::io::Result<()> {
    let mut thrift = ThriftResults::resume(out);
    match row {
        RowView::Dense(terms) => thrift.row(terms),
        #[cfg(test)]
        RowView::Sparse(terms) => {
            let mut bound = terms.iter().peekable();
            thrift.row_cells(
                width,
                (0..width).map(|c| bound.next_if(|(col, _)| *col == c).map(|(_, t)| t.as_ref())),
            )
        }
        RowView::Cells(cells) => {
            let mut bound = cells.iter().peekable();
            thrift.row_cells(
                width,
                (0..width).map(|c| {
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
            thrift.row_cells(
                width,
                (0..width).map(|c| {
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
}

fn write_native_select_row(
    out: &mut impl Write,
    row: &RowView<'_>,
    width: usize,
    first: bool,
) -> Result<()> {
    if !first {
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
            for c in 0..width {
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
            for c in 0..width {
                if c > 0 {
                    out.write_all(b",")?;
                }
                let term = bound
                    .next_if(|(col, _)| *col == c)
                    .map(|(_, cell)| match cell {
                        CellView::Term { term, .. } => NativeTerm(term.as_ref().as_ref()),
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
            for c in 0..width {
                if c > 0 {
                    out.write_all(b",")?;
                }
                let term = bound
                    .next_if(|(col, _)| *col == c)
                    .map(|(_, cell)| match cell {
                        ScratchCell::Term { term, .. } => NativeTerm(term.as_ref().as_ref()),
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
    Ok(())
}

fn write_batch_select_row(
    state: &mut SelectState,
    rows: &mut CursorRows<'_>,
    i: usize,
    out: &mut Explicit<'_, '_>,
    width: usize,
) -> Result<()> {
    if state.wire_format().is_some() && write_rendered_select_row(state, rows, i, out)? {
        return Ok(());
    }
    // A refusal of memory gives back the batch's rendered rows first and then the format
    // cache, and retries the row after each.
    let release = |state: &mut SelectState, rows: &mut CursorRows<'_>| {
        rows.release_rendered() || state.release_cache()
    };
    loop {
        let row = match state.cache() {
            Some(cache) => match rows.row_cached(i, cache) {
                Ok(row) => row,
                Err(error) => {
                    if is_memory_budget(&error) && release(state, rows) {
                        continue;
                    }
                    return Err(error);
                }
            },
            None => match rows.row(i) {
                Ok(row) => row,
                Err(error) => {
                    if is_memory_budget(&error) && release(state, rows) {
                        continue;
                    }
                    return Err(error);
                }
            },
        };
        match write_select_row(state, out, row, width) {
            Ok(()) => return Ok(()),
            Err(error)
                if (rows.has_rendered() || state.has_cache_charge())
                    && (is_memory_budget(&error) || out.recover_memory_refusal()) =>
            {
                let _ = out.recover_memory_refusal();
                release(state, rows);
                continue;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Write row `i` of a batch from the bytes the cursor rendered for it, when it rendered
/// them. A refusal of memory gives back the batch's rendered rows and leaves the row to
/// the encoder's own path, which retries it as it retries any row.
#[inline]
fn write_rendered_select_row(
    state: &mut SelectState,
    rows: &mut CursorRows<'_>,
    i: usize,
    out: &mut Explicit<'_, '_>,
) -> Result<bool> {
    let Some(bytes) = rows.rendered(i)? else {
        return Ok(false);
    };
    if let Err(error) = out.begin_row() {
        if is_memory_budget(&error) {
            rows.release_rendered();
            return Ok(false);
        }
        return Err(error);
    }
    let skip = match state {
        SelectState::Json(enc) => enc.rendered_skip(),
        _ => 0,
    };
    if let Err(err) = out.write_all(&bytes[skip..]) {
        if out.recover_memory_refusal() {
            rows.release_rendered();
            return Ok(false);
        }
        return Err(io(err));
    }
    out.end_row(1).map_err(io)?;
    if let SelectState::Json(enc) = state {
        enc.rendered_written();
    }
    Ok(true)
}

fn write_select_row(
    state: &mut SelectState,
    out: &mut Explicit<'_, '_>,
    row: RowView<'_>,
    width: usize,
) -> Result<()> {
    out.begin_row()?;
    match state {
        SelectState::Pending { .. } => unreachable!("select writer initialized"),
        SelectState::Tsv(enc) => enc.row(out, row, width).map_err(io)?,
        SelectState::Csv(enc) => enc.row(out, row, width).map_err(io)?,
        SelectState::Json(enc) => enc.row(out, row, width).map_err(io)?,
        SelectState::Xml(enc) => enc.row(out, row, width).map_err(io)?,
        SelectState::Thrift => write_thrift_row(out, &row, width).map_err(io)?,
        SelectState::Native { sent, .. } => {
            write_native_select_row(out, &row, width, *sent == 0)?;
            *sent += 1;
        }
    }
    out.end_row(1).map_err(io)
}

// ------------------------------------------------------------------ graph ------

type SinkSlot<W> = Arc<Mutex<Option<W>>>;

struct SlotGuard<'a, W> {
    slot: &'a SinkSlot<W>,
    out: &'a mut Option<W>,
}

impl<'a, W> SlotGuard<'a, W> {
    fn install(slot: &'a SinkSlot<W>, out: &'a mut Option<W>) -> Self {
        let w = out.take().expect("graph writer sink present");
        *slot.lock() = Some(w);
        Self { slot, out }
    }
}

impl<W> Drop for SlotGuard<'_, W> {
    fn drop(&mut self) {
        if let Some(w) = self.slot.lock().take() {
            *self.out = Some(w);
        }
    }
}

/// Inner state of [`GraphSink`]: drop settles only the ledger and never writes to the
/// external writer, so an inner-writer panic during unwind cannot double-panic/abort.
struct GraphSinkInner<W: Write + Send + 'static> {
    // Drop buffer and marks before their OwnedCharge.
    buf: Vec<u8>,
    marks: Vec<(usize, u64)>,
    charge: Option<OwnedCharge>,
    slot: SinkSlot<W>,
    ctx: Arc<Ctx>,
    staged: Arc<AtomicU64>,
    rows_taken: Arc<AtomicU64>,
    progress_bytes: Arc<AtomicU64>,
    refused: Arc<Mutex<Option<Error>>>,
    ledger: Option<RowLedger>,
    rows: u64,
    base: u64,
    taken: u64,
    failed: bool,
}

impl<W: Write + Send + 'static> Drop for GraphSinkInner<W> {
    fn drop(&mut self) {
        if let Some(ledger) = &self.ledger {
            ledger.settle();
        }
    }
}

/// Owned, `Send` staged-mode row buffer for graph serializers (`oxrdfio` and Jena) that
/// own their `Write` sink and move across threads on hand-off.
struct GraphSink<W: Write + Send + 'static>(Arc<Mutex<GraphSinkInner<W>>>);

impl<W: Write + Send + 'static> Clone for GraphSink<W> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<W: Write + Send + 'static> GraphSink<W> {
    fn new(
        slot: SinkSlot<W>,
        ctx: Arc<Ctx>,
        staged: Arc<AtomicU64>,
        rows_taken: Arc<AtomicU64>,
        progress_bytes: Arc<AtomicU64>,
        refused: Arc<Mutex<Option<Error>>>,
        ledger: Option<RowLedger>,
    ) -> Self {
        let base = ledger.as_ref().map_or(0, RowLedger::start);
        Self(Arc::new(Mutex::new(GraphSinkInner {
            buf: Vec::new(),
            marks: Vec::new(),
            charge: None,
            slot,
            ctx,
            staged,
            rows_taken,
            progress_bytes,
            refused,
            ledger,
            rows: 0,
            base,
            taken: 0,
            failed: false,
        })))
    }

    fn finish_drain(self) -> Result<()> {
        let mut inner = self.0.lock();
        let written = match inner.note() {
            Ok(()) => inner.drain(),
            Err(e) => {
                if !inner.failed {
                    let _ = inner.drain();
                }
                Err(e)
            }
        };
        written.map_err(|e| inner.refused.lock().take().unwrap_or(Error::Io(e)))
    }

    /// Explicit error-path drainage (called on normal `Err` return, never from `Drop`).
    fn drain_on_error(&self) {
        let mut inner = self.0.lock();
        if !inner.failed && inner.slot.lock().is_some() {
            let _ = inner.note();
            if !inner.buf.is_empty() || !inner.marks.is_empty() {
                let _ = inner.drain();
            }
        }
    }

    fn taken(&self) -> u64 {
        self.0.lock().taken
    }
}

impl<W: Write + Send + 'static> GraphSinkInner<W> {
    fn held(&self, buf: usize, marks: usize) -> u64 {
        let slot = if self.ledger.is_some() {
            MARK_BYTES + LEDGER_MARK_BYTES
        } else {
            MARK_BYTES
        };
        buf as u64 + marks as u64 * slot
    }

    fn cover(&mut self, bytes: u64) -> Result<()> {
        match &mut self.charge {
            Some(c) if c.bytes() >= bytes => Ok(()),
            Some(c) => c.resize(bytes),
            None => {
                self.charge = Some(OwnedCharge::new(&self.ctx, bytes)?);
                Ok(())
            }
        }
    }

    fn reserve_pending(&self, marks: usize) {
        if let Some(ledger) = &self.ledger {
            ledger.reserve_pending(marks);
        }
    }

    #[cold]
    fn refuse(&self, e: Error) -> std::io::Error {
        let io_err = std::io::Error::other(e.to_string());
        self.refused.lock().get_or_insert(e);
        io_err
    }

    #[cold]
    fn start(&mut self) -> std::io::Result<()> {
        let marks = self.marks.capacity().max(FIRST_MARKS);
        if let Err(e) = self.cover(self.held(OUTPUT_BUFFER, marks)) {
            return Err(self.refuse(e));
        }
        self.buf.reserve_exact(OUTPUT_BUFFER);
        self.marks.reserve_exact(marks - self.marks.len());
        self.reserve_pending(marks);
        Ok(())
    }

    #[cold]
    fn grow_marks(&mut self) -> std::io::Result<()> {
        let old = self.marks.capacity();
        let marks = (old * 2).max(FIRST_MARKS);
        let held = self.held(self.buf.capacity(), marks);
        let overlap = old as u64 * MARK_BYTES.max(LEDGER_MARK_BYTES);
        if let Err(e) = self.cover(held + overlap) {
            return Err(self.refuse(e));
        }
        self.marks.reserve_exact(marks - self.marks.len());
        self.reserve_pending(marks);
        if let Some(charge) = &mut self.charge
            && let Err(e) = charge.resize(held)
        {
            return Err(self.refuse(e));
        }
        Ok(())
    }

    fn push_mark(&mut self, n: u64) {
        let offset = self.buf.len();
        match self.marks.last_mut() {
            Some(last) if last.0 == offset => last.1 += n,
            _ => self.marks.push((offset, n)),
        }
    }

    #[inline]
    fn note(&mut self) -> std::io::Result<()> {
        let rows = self.staged.load(Ordering::Relaxed);
        if rows != self.rows {
            let n = rows - self.rows;
            self.rows = rows;
            if self.marks.capacity() == 0 {
                self.grow_marks()?;
            }
            self.push_mark(n);
            if self.marks.len() >= self.marks.capacity() {
                self.grow_marks()?;
            }
        }
        Ok(())
    }

    fn register(&mut self) -> std::io::Result<()> {
        if let Some(ledger) = &self.ledger
            && !self.marks.is_empty()
            && let Err(error) =
                ledger.register(self.base + self.taken, &self.marks, Some(&self.ctx))
        {
            self.failed = true;
            return Err(self.refuse(error));
        }
        Ok(())
    }

    fn drain(&mut self) -> std::io::Result<()> {
        if self.failed {
            return Err(std::io::Error::other("the output already failed"));
        }
        self.register()?;
        let end = self.buf.len();
        let mut done = 0;
        let mut mark = 0;
        let mut guard = self.slot.lock();
        let inner = guard.as_mut().expect("sink writer installed during drain");
        loop {
            while let Some(&(at, n)) = self.marks.get(mark)
                && at <= done
            {
                self.rows_taken.fetch_add(n, Ordering::Relaxed);
                mark += 1;
            }
            if done == end {
                break;
            }
            match inner.write(&self.buf[done..end]) {
                Ok(0) => {
                    self.failed = true;
                    self.marks.clear();
                    return Err(std::io::ErrorKind::WriteZero.into());
                }
                Ok(n) => {
                    done += n;
                    self.taken += n as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.failed = true;
                    self.marks.clear();
                    return Err(e);
                }
            }
        }
        self.buf.clear();
        self.marks.clear();
        self.progress_bytes.store(self.taken, Ordering::Relaxed);
        Ok(())
    }

    fn write_slice(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.note()?;
        if b.len() <= self.buf.capacity() - self.buf.len() {
            self.buf.extend_from_slice(b);
            self.progress_bytes.store(
                self.taken.saturating_add(self.buf.len() as u64),
                Ordering::Relaxed,
            );
            return Ok(b.len());
        }
        if self.buf.capacity() == 0 {
            self.start()?;
            if !self.marks.is_empty() {
                self.drain()?;
            }
            if b.len() < OUTPUT_BUFFER {
                self.buf.extend_from_slice(b);
                self.progress_bytes.store(
                    self.taken.saturating_add(self.buf.len() as u64),
                    Ordering::Relaxed,
                );
                return Ok(b.len());
            }
        }
        self.drain()?;
        if b.len() >= OUTPUT_BUFFER {
            let mut guard = self.slot.lock();
            let inner = guard.as_mut().expect("sink writer installed during write");
            let r = inner.write_all(b);
            self.failed |= r.is_err();
            r?;
            self.taken += b.len() as u64;
            self.progress_bytes.store(self.taken, Ordering::Relaxed);
        } else {
            self.buf.extend_from_slice(b);
            self.progress_bytes.store(
                self.taken.saturating_add(self.buf.len() as u64),
                Ordering::Relaxed,
            );
        }
        Ok(b.len())
    }

    fn flush_inner(&mut self) -> std::io::Result<()> {
        self.note()?;
        self.drain()?;
        let mut guard = self.slot.lock();
        guard
            .as_mut()
            .expect("sink writer installed during flush")
            .flush()
    }
}

impl<W: Write + Send + 'static> Write for GraphSink<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().write_slice(b)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.lock().flush_inner()
    }
}

struct PendingGraphBatch {
    batch: GraphBatch,
    next: usize,
}

enum GraphState<W: Write + Send + 'static> {
    Pending {
        format: Format,
        prefixes: Vec<(String, String)>,
    },
    Native {
        _charge: OwnedCharge,
        sent: u64,
        header_written: bool,
        named_graphs: bool,
    },
    Rdf {
        serializer: Option<Box<oxrdfio::WriterQuadSerializer<GraphSink<W>>>>,
        sink: GraphSink<W>,
        _charge: OwnedCharge,
        format: oxrdfio::RdfFormat,
        datasets: bool,
        prefixes: Vec<(String, String)>,
        max_prefix_name_bytes: u64,
        header_bytes: u64,
        rdfxml_subject: Option<oxrdf::NamedOrBlankNode>,
        rdfxml_close_tag_bytes: u64,
        slot: SinkSlot<W>,
        staged: Arc<AtomicU64>,
        rows_taken: Arc<AtomicU64>,
        progress_bytes: Arc<AtomicU64>,
        refused: Arc<Mutex<Option<Error>>>,
    },
    Jena {
        writer: Option<RdfWriter<GraphSink<W>>>,
        sink: GraphSink<W>,
        charge: CursorCharge,
        format: JenaFormat,
        deferred: bool,
        deferred_output_bytes: u64,
        slot: SinkSlot<W>,
        staged: Arc<AtomicU64>,
        rows_taken: Arc<AtomicU64>,
        progress_bytes: Arc<AtomicU64>,
        refused: Arc<Mutex<Option<Error>>>,
    },
}

/// Resumable writer for a `CONSTRUCT` or `DESCRIBE` cursor.
pub struct GraphWriter<W: Write + Send + 'static> {
    // Drop pending batch and serializer/sink charges before the cursor.
    pending: Option<PendingGraphBatch>,
    state: GraphState<W>,
    cursor: GraphCursor,
    send: Option<usize>,
    sent: usize,
    metadata: Option<OwnedNativeJsonMetadata>,
    ledger: Option<RowLedger>,
    rows_written: u64,
    emitted_bytes: u64,
    rows_done: bool,
    finished: bool,
}

impl<W: Write + Send + 'static> GraphWriter<W> {
    pub fn new(cursor: GraphCursor, options: CursorWriteOptions) -> Self {
        Self {
            pending: None,
            state: GraphState::Pending {
                format: options.format,
                prefixes: options.prefixes,
            },
            cursor,
            send: options
                .send
                .filter(|_| matches!(options.format, Format::Solutions(SolutionsFormat::Sparkles))),
            sent: 0,
            metadata: options.metadata,
            ledger: options.ledger,
            rows_written: 0,
            emitted_bytes: 0,
            rows_done: false,
            finished: false,
        }
    }

    fn ensure_initialized(&mut self) -> Result<()> {
        let (format, prefixes) = match &mut self.state {
            GraphState::Pending { format, prefixes } => (*format, std::mem::take(prefixes)),
            _ => return Ok(()),
        };
        let ctx = self.cursor.output_ctx();
        self.state = match format {
            Format::Solutions(SolutionsFormat::Sparkles) => {
                self.cursor.check()?;
                let charge = self.cursor.charge(4096)?;
                GraphState::Native {
                    _charge: charge,
                    sent: 0,
                    header_written: false,
                    named_graphs: self.cursor.named_graphs(),
                }
            }
            Format::Rdf(format) => {
                let bytes = (128 << 10)
                    + prefixes
                        .iter()
                        .map(|(a, b)| (a.len() + b.len()) as u64 * 4 + 128)
                        .sum::<u64>();
                let charge = self.cursor.charge(bytes)?;
                let slot: SinkSlot<W> = Arc::new(Mutex::new(None));
                let staged = Arc::new(AtomicU64::new(0));
                let rows_taken = Arc::new(AtomicU64::new(0));
                let progress_bytes = Arc::new(AtomicU64::new(0));
                let refused: Arc<Mutex<Option<Error>>> = Arc::new(Mutex::new(None));
                let sink = GraphSink::new(
                    slot.clone(),
                    ctx,
                    staged.clone(),
                    rows_taken.clone(),
                    progress_bytes.clone(),
                    refused.clone(),
                    self.ledger.clone(),
                );
                let valid_prefixes: Vec<(String, String)> = if matches!(
                    format,
                    oxrdfio::RdfFormat::Turtle
                        | oxrdfio::RdfFormat::TriG
                        | oxrdfio::RdfFormat::N3
                        | oxrdfio::RdfFormat::RdfXml
                ) {
                    prefixes
                        .iter()
                        .filter(|(_, ns)| oxiri::Iri::parse(ns.as_str()).is_ok())
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                let max_prefix_name_bytes = valid_prefixes
                    .iter()
                    .map(|(name, _)| name.len() as u64)
                    .max()
                    .unwrap_or(0)
                    .max(8);
                let header_bytes = match format {
                    // Built-in XML declaration + `\n` + `<rdf:RDF>` start tag with `rdf` (56 B)
                    // and `its` (42 B) namespace bindings is 146 bytes before custom prefixes.
                    oxrdfio::RdfFormat::RdfXml => 146u64.saturating_add(
                        valid_prefixes
                            .iter()
                            .map(|(name, ns)| {
                                (name.len() as u64)
                                    .saturating_add(ns.len() as u64)
                                    .saturating_mul(6)
                                    .saturating_add(16)
                            })
                            .sum::<u64>(),
                    ),
                    oxrdfio::RdfFormat::Turtle
                    | oxrdfio::RdfFormat::TriG
                    | oxrdfio::RdfFormat::N3 => valid_prefixes
                        .iter()
                        .map(|(name, ns)| {
                            (name.len() as u64)
                                .saturating_add(ns.len() as u64)
                                .saturating_add(16)
                        })
                        .sum::<u64>(),
                    _ => 0,
                };
                let turtle_prefixes = if matches!(
                    format,
                    oxrdfio::RdfFormat::Turtle | oxrdfio::RdfFormat::TriG | oxrdfio::RdfFormat::N3
                ) {
                    valid_prefixes
                } else {
                    Vec::new()
                };
                let serializer =
                    crate::io::with_prefixes(oxrdfio::RdfSerializer::from_format(format), prefixes)
                        .for_writer(sink.clone());
                GraphState::Rdf {
                    serializer: Some(Box::new(serializer)),
                    sink,
                    _charge: charge,
                    format,
                    datasets: format.supports_datasets(),
                    prefixes: turtle_prefixes,
                    max_prefix_name_bytes,
                    header_bytes,
                    rdfxml_subject: None,
                    rdfxml_close_tag_bytes: 0,
                    slot,
                    staged,
                    rows_taken,
                    progress_bytes,
                    refused,
                }
            }
            Format::Jena(format) => {
                let bytes = 128 << 10;
                let charge = CursorCharge {
                    charge: self.cursor.charge(bytes)?,
                    bytes,
                };
                let slot: SinkSlot<W> = Arc::new(Mutex::new(None));
                let staged = Arc::new(AtomicU64::new(0));
                let rows_taken = Arc::new(AtomicU64::new(0));
                let progress_bytes = Arc::new(AtomicU64::new(0));
                let refused: Arc<Mutex<Option<Error>>> = Arc::new(Mutex::new(None));
                let sink = GraphSink::new(
                    slot.clone(),
                    ctx,
                    staged.clone(),
                    rows_taken.clone(),
                    progress_bytes.clone(),
                    refused.clone(),
                    self.ledger.clone(),
                );
                let writer = RdfWriter::new(format, sink.clone());
                GraphState::Jena {
                    writer: Some(writer),
                    sink,
                    charge,
                    format,
                    deferred: format == JenaFormat::RdfJson,
                    deferred_output_bytes: 0,
                    slot,
                    staged,
                    rows_taken,
                    progress_bytes,
                    refused,
                }
            }
            Format::Solutions(_) | Format::ResultsThrift => {
                return Err(Error::invalid(
                    "a graph cursor is written in an RDF syntax or the native document",
                ));
            }
        };
        Ok(())
    }

    pub fn rows_written(&self) -> u64 {
        match &self.state {
            GraphState::Pending { .. } | GraphState::Native { .. } => self.rows_written,
            GraphState::Rdf { rows_taken, .. } | GraphState::Jena { rows_taken, .. } => {
                rows_taken.load(Ordering::Relaxed)
            }
        }
    }

    pub fn write_until(&mut self, writer: &mut Option<W>, limit_bytes: u64) -> Result<WriteStep> {
        if self.finished {
            let final_bytes = self.total_emitted_bytes();
            return Ok(if final_bytes > limit_bytes {
                WriteStep::Paused
            } else {
                WriteStep::Done(self.cursor.stats())
            });
        }
        let depth = self.cursor.stack_depth();
        crate::sparql::depth::with_stack(depth, || self.drive(writer, Some(limit_bytes)))
    }

    pub fn finish(&mut self, writer: &mut Option<W>) -> Result<CursorStats> {
        if self.finished {
            return Ok(self.cursor.stats());
        }
        let depth = self.cursor.stack_depth();
        let res = crate::sparql::depth::with_stack(depth, || self.drive(writer, None));
        res.map(|step| match step {
            WriteStep::Done(stats) => stats,
            WriteStep::Paused => unreachable!("finish runs without a byte pause limit"),
        })
    }

    fn total_emitted_bytes(&self) -> u64 {
        match &self.state {
            GraphState::Pending { .. } | GraphState::Native { .. } => self.emitted_bytes,
            GraphState::Rdf { sink, .. } | GraphState::Jena { sink, .. } => sink.taken(),
        }
    }

    fn drive(&mut self, writer: &mut Option<W>, limit_bytes: Option<u64>) -> Result<WriteStep> {
        if let Err(error) = self.ensure_initialized() {
            self.cursor.fail_output(&error);
            return Err(error);
        }
        if matches!(self.state, GraphState::Native { .. }) {
            let w = writer.as_mut().expect("graph writer present");
            return self.drive_native(w, limit_bytes);
        }
        let slot = match &self.state {
            GraphState::Rdf { slot, .. } | GraphState::Jena { slot, .. } => slot.clone(),
            GraphState::Pending { .. } | GraphState::Native { .. } => unreachable!(),
        };
        let _guard = SlotGuard::install(&slot, writer);
        self.drive_sink(limit_bytes)
    }

    fn drive_native(
        &mut self,
        writer: &mut dyn Write,
        limit_bytes: Option<u64>,
    ) -> Result<WriteStep> {
        let ctx = self.cursor.output_ctx();
        let count = match &self.ledger {
            Some(l) => RowCount::with_ledger(l.clone()),
            None => RowCount::new(),
        };
        let mut paused = false;
        let result = write_buffered_counted(writer, &count, Some(ctx), &mut |out, staged| {
            let GraphState::Native {
                sent,
                header_written,
                named_graphs,
                ..
            } = &mut self.state
            else {
                unreachable!()
            };
            if !*header_written {
                out.write_all(b"{\"queryType\":")?;
                json(&mut *out, &self.cursor.kind())?;
                out.write_all(super::native_graph_header(*named_graphs))?;
                *header_written = true;
                if limit_bytes.is_some_and(|l| {
                    self.emitted_bytes
                        .saturating_add(out.written_and_buffered())
                        > l
                }) {
                    paused = true;
                    return Ok(());
                }
            }
            if !self.rows_done {
                if let Some(PendingGraphBatch { batch, next }) = self.pending.take() {
                    for (offset, quad) in batch.quads()[next..].iter().enumerate() {
                        if self.send.is_some_and(|max| self.sent == max) {
                            break;
                        }
                        if self.sent.is_multiple_of(1024) {
                            self.cursor.check()?;
                        }
                        let current = self
                            .emitted_bytes
                            .saturating_add(out.written_and_buffered());
                        if limit_bytes.is_some_and(|l| {
                            !native_quad_fits(quad, *sent, *named_graphs, l.saturating_sub(current))
                        }) {
                            let next_idx = next + offset;
                            self.pending = Some(PendingGraphBatch {
                                batch,
                                next: next_idx,
                            });
                            paused = true;
                            return Ok(());
                        }
                        write_native_statement(out, quad, *sent, *named_graphs)?;
                        staged.set(staged.get() + 1);
                        *sent += 1;
                        self.sent += 1;
                        if limit_bytes.is_some_and(|l| {
                            self.emitted_bytes
                                .saturating_add(out.written_and_buffered())
                                > l
                        }) {
                            let next_idx = next + offset + 1;
                            if next_idx < batch.len() && self.send.is_none_or(|max| self.sent < max)
                            {
                                self.pending = Some(PendingGraphBatch {
                                    batch,
                                    next: next_idx,
                                });
                            }
                            paused = true;
                            return Ok(());
                        }
                    }
                }
                while self.send.is_none_or(|max| self.sent < max) {
                    let Some(batch) = self.cursor.next_at_most(
                        self.send
                            .map_or(usize::MAX, |max| max.saturating_sub(self.sent)),
                    )?
                    else {
                        break;
                    };
                    for (i, quad) in batch.quads().iter().enumerate() {
                        if self.send.is_some_and(|max| self.sent == max) {
                            break;
                        }
                        if self.sent.is_multiple_of(1024) {
                            self.cursor.check()?;
                        }
                        let current = self
                            .emitted_bytes
                            .saturating_add(out.written_and_buffered());
                        if limit_bytes.is_some_and(|l| {
                            !native_quad_fits(quad, *sent, *named_graphs, l.saturating_sub(current))
                        }) {
                            self.pending = Some(PendingGraphBatch { batch, next: i });
                            paused = true;
                            return Ok(());
                        }
                        write_native_statement(out, quad, *sent, *named_graphs)?;
                        staged.set(staged.get() + 1);
                        *sent += 1;
                        self.sent += 1;
                        if limit_bytes.is_some_and(|l| {
                            self.emitted_bytes
                                .saturating_add(out.written_and_buffered())
                                > l
                        }) {
                            let next_idx = i + 1;
                            if next_idx < batch.len() && self.send.is_none_or(|max| self.sent < max)
                            {
                                self.pending = Some(PendingGraphBatch {
                                    batch,
                                    next: next_idx,
                                });
                            }
                            paused = true;
                            return Ok(());
                        }
                    }
                }
                self.rows_done = true;
            }
            if self.send.is_some_and(|max| self.sent >= max) {
                self.cursor.enough();
            }
            let current = self
                .emitted_bytes
                .saturating_add(out.written_and_buffered());
            if limit_bytes.is_some_and(|l| current.saturating_add(10) > l) {
                paused = true;
                return Ok(());
            }
            out.write_all(b"]")?;
            write_graph_cursor_native_trailer(
                &self.cursor,
                out,
                *sent,
                self.metadata.as_ref().map(OwnedNativeJsonMetadata::as_ref),
            )?;
            self.finished = true;
            Ok(())
        });
        self.rows_written += count.get();
        match result {
            Ok(taken) => {
                self.emitted_bytes = self.emitted_bytes.saturating_add(taken);
                if paused || limit_bytes.is_some_and(|l| self.emitted_bytes > l) {
                    Ok(WriteStep::Paused)
                } else {
                    Ok(WriteStep::Done(self.cursor.stats()))
                }
            }
            Err(error) => {
                self.cursor.fail_output(&error);
                Err(error)
            }
        }
    }

    fn drive_sink(&mut self, limit_bytes: Option<u64>) -> Result<WriteStep> {
        let mut paused = false;
        let step_result = (|| -> Result<()> {
            if !self.rows_done {
                if let Some(PendingGraphBatch { batch, next }) = self.pending.take() {
                    for (offset, quad) in batch.quads()[next..].iter().enumerate() {
                        if self.send.is_some_and(|max| self.sent == max) {
                            break;
                        }
                        if self.sent.is_multiple_of(1024) {
                            self.cursor.check()?;
                        }
                        if limit_bytes.is_some_and(|l| !sink_quad_fits(&self.state, quad, l)) {
                            let next_idx = next + offset;
                            self.pending = Some(PendingGraphBatch {
                                batch,
                                next: next_idx,
                            });
                            paused = true;
                            return Ok(());
                        }
                        write_sink_quad(&mut self.state, quad, limit_bytes.is_some())?;
                        self.sent += 1;
                        if limit_bytes.is_some_and(|l| sink_progress(&self.state) > l) {
                            let next_idx = next + offset + 1;
                            if next_idx < batch.len() && self.send.is_none_or(|max| self.sent < max)
                            {
                                self.pending = Some(PendingGraphBatch {
                                    batch,
                                    next: next_idx,
                                });
                            }
                            paused = true;
                            return Ok(());
                        }
                    }
                }
                while self.send.is_none_or(|max| self.sent < max) {
                    let Some(batch) = self.cursor.next_at_most(
                        self.send
                            .map_or(usize::MAX, |max| max.saturating_sub(self.sent)),
                    )?
                    else {
                        break;
                    };
                    for (i, quad) in batch.quads().iter().enumerate() {
                        if self.send.is_some_and(|max| self.sent == max) {
                            break;
                        }
                        if self.sent.is_multiple_of(1024) {
                            self.cursor.check()?;
                        }
                        if limit_bytes.is_some_and(|l| !sink_quad_fits(&self.state, quad, l)) {
                            self.pending = Some(PendingGraphBatch { batch, next: i });
                            paused = true;
                            return Ok(());
                        }
                        write_sink_quad(&mut self.state, quad, limit_bytes.is_some())?;
                        self.sent += 1;
                        if limit_bytes.is_some_and(|l| sink_progress(&self.state) > l) {
                            let next_idx = i + 1;
                            if next_idx < batch.len() && self.send.is_none_or(|max| self.sent < max)
                            {
                                self.pending = Some(PendingGraphBatch {
                                    batch,
                                    next: next_idx,
                                });
                            }
                            paused = true;
                            return Ok(());
                        }
                    }
                }
                self.rows_done = true;
            }
            if self.send.is_some_and(|max| self.sent >= max) {
                self.cursor.enough();
            }
            if limit_bytes.is_some_and(|l| {
                sink_progress(&self.state).saturating_add(sink_footer_min_bytes(&self.state)) > l
            }) {
                paused = true;
                return Ok(());
            }
            match &mut self.state {
                GraphState::Rdf { serializer, .. } => {
                    let sink = (*serializer.take().expect("active RDF serializer"))
                        .finish()
                        .map_err(io)?;
                    sink.finish_drain()?;
                }
                GraphState::Jena { writer, staged, .. } => {
                    let sink = writer
                        .take()
                        .expect("active Jena writer")
                        .finish_counted(|n| {
                            staged.fetch_add(n, Ordering::Relaxed);
                        })
                        .map_err(io)?;
                    sink.finish_drain()?;
                }
                GraphState::Pending { .. } | GraphState::Native { .. } => unreachable!(),
            }
            self.finished = true;
            Ok(())
        })();
        let refused = match &self.state {
            GraphState::Rdf { refused, .. } | GraphState::Jena { refused, .. } => {
                refused.lock().take()
            }
            GraphState::Pending { .. } | GraphState::Native { .. } => None,
        };
        let step_result = match (step_result, refused) {
            (Err(Error::Io(_)), Some(refused)) => Err(refused),
            (res, _) => res,
        };
        match step_result {
            Ok(()) => {
                let final_bytes = self.total_emitted_bytes();
                if paused || limit_bytes.is_some_and(|l| final_bytes > l) {
                    Ok(WriteStep::Paused)
                } else {
                    Ok(WriteStep::Done(self.cursor.stats()))
                }
            }
            Err(error) => {
                // Explicitly drain any buffered bytes before dropping the serializer/sink;
                // `GraphSinkInner::drop` only settles the ledger and never writes externally.
                match &mut self.state {
                    GraphState::Rdf {
                        serializer, sink, ..
                    } => {
                        sink.drain_on_error();
                        drop(serializer.take());
                    }
                    GraphState::Jena { writer, sink, .. } => {
                        sink.drain_on_error();
                        drop(writer.take());
                    }
                    GraphState::Pending { .. } | GraphState::Native { .. } => {}
                }
                self.cursor.fail_output(&error);
                Err(error)
            }
        }
    }
}

#[derive(Clone, Copy)]
enum EscapeKind {
    Rdf,
    Xml,
    Json,
}

fn quad_size_bounds(
    quad: &Quad,
    meta: LiteralMetaMode,
    escape_factor: u64,
    include_graph: bool,
    quad_frame: u64,
) -> (u64, u64) {
    let q = quad.as_ref();
    let (s_min, s_max) = term_ref_size_bounds(q.subject.into(), meta, escape_factor, 0);
    let (p_min, p_max) = term_ref_size_bounds(q.predicate.into(), meta, escape_factor, 0);
    let (o_min, o_max) = term_ref_size_bounds(q.object, meta, escape_factor, 0);
    let (g_min, g_max) = if include_graph {
        match q.graph_name {
            oxrdf::GraphNameRef::NamedNode(n) => {
                let len = n.as_str().len() as u64;
                (len, len.saturating_mul(escape_factor).saturating_add(32))
            }
            oxrdf::GraphNameRef::BlankNode(b) => {
                let len = b.as_str().len() as u64;
                (len, len.saturating_mul(escape_factor).saturating_add(32))
            }
            oxrdf::GraphNameRef::DefaultGraph => (0, 8),
        }
    } else {
        (0, 0)
    };
    let min = s_min
        .saturating_add(p_min)
        .saturating_add(o_min)
        .saturating_add(g_min);
    let max = s_max
        .saturating_add(p_max)
        .saturating_add(o_max)
        .saturating_add(g_max)
        .saturating_add(quad_frame);
    (min, max)
}

fn escaped_str_fits(s: &str, kind: EscapeKind, remaining: &mut u64) -> bool {
    match kind {
        EscapeKind::Rdf => {
            // Match `oxrdf::literal::print_quoted_str`, including `\uFFFE` and `\uFFFF`
            // (3 UTF-8 bytes expanding to 6 ASCII escape bytes).
            for c in s.chars() {
                let n: u64 = match c {
                    '\u{8}' | '\t' | '\n' | '\u{C}' | '\r' | '"' | '\\' => 2,
                    '\0'..='\u{1F}' | '\u{7F}' | '\u{FFFE}' | '\u{FFFF}' => 6,
                    _ => c.len_utf8() as u64,
                };
                let Some(next) = remaining.checked_sub(n) else {
                    return false;
                };
                *remaining = next;
            }
            true
        }
        EscapeKind::Xml => {
            for b in s.bytes() {
                let n: u64 = match b {
                    b'&' => 5,
                    b'<' | b'>' => 4,
                    b'"' | b'\'' => 6,
                    b'\r' | b'\n' | b'\t' => 5,
                    _ => 1,
                };
                let Some(next) = remaining.checked_sub(n) else {
                    return false;
                };
                *remaining = next;
            }
            true
        }
        EscapeKind::Json => {
            for b in s.bytes() {
                let Some(next) = remaining.checked_sub(json_escape_len(b) as u64) else {
                    return false;
                };
                *remaining = next;
            }
            true
        }
    }
}

#[inline]
fn is_turtle_escaped_local_byte(b: u8) -> bool {
    matches!(
        b,
        b'_' | b'~'
            | b'.'
            | b'-'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b'/'
            | b'?'
            | b'#'
            | b'@'
            | b'%'
    )
}

/// Bound an IRI written by `oxttl` (N-Triples, N-Quads, Turtle, TriG). When prefixes are
/// configured, a matching prefix may emit `{prefix}:{escaped_local}` where PN_LOCAL_ESC
/// characters double in length.
fn rdf_iri_fits(iri: &str, prefixes: &[(String, String)], remaining: &mut u64) -> bool {
    let raw = (iri.len() as u64).saturating_add(2);
    if prefixes.is_empty() {
        let Some(next) = remaining.checked_sub(raw) else {
            return false;
        };
        *remaining = next;
        return true;
    }
    let mut worst = raw;
    for (prefix_name, prefix_iri) in prefixes {
        if let Some(local) = iri.strip_prefix(prefix_iri.as_str()) {
            let mut prefixed = (prefix_name.len() as u64).saturating_add(1);
            for b in local.bytes() {
                prefixed = prefixed.saturating_add(if is_turtle_escaped_local_byte(b) {
                    2
                } else {
                    1
                });
                if prefixed > *remaining {
                    return false;
                }
            }
            worst = worst.max(prefixed);
        }
    }
    let Some(next) = remaining.checked_sub(worst) else {
        return false;
    };
    *remaining = next;
    true
}

fn rdfxml_next_close_tag_bytes(quad: &Quad, max_prefix_name_bytes: u64) -> u64 {
    if quad.predicate.as_ref() == oxrdf::vocab::rdf::TYPE
        && let oxrdf::Term::NamedNode(class) = &quad.object
    {
        // `\n\t</{prefix}:{local}>` (6 bytes of framing plus prefix and local name; headroom
        // also exceeds `\n\t</rdf:Description>` if `class` is a reserved syntax term).
        (class.as_str().len() as u64)
            .saturating_add(max_prefix_name_bytes)
            .saturating_add(16)
    } else {
        // `\n\t</rdf:Description>` = 20 bytes.
        20
    }
}

fn term_escaped_fits(
    term: oxrdf::TermRef<'_>,
    kind: EscapeKind,
    prefixes: &[(String, String)],
    rdfxml_prefix_bytes: Option<u64>,
    depth: usize,
    remaining: &mut u64,
) -> bool {
    let take = |n: u64, rem: &mut u64| -> bool {
        let Some(next) = rem.checked_sub(n) else {
            return false;
        };
        *rem = next;
        true
    };
    match term {
        oxrdf::TermRef::NamedNode(n) => match kind {
            EscapeKind::Rdf => rdf_iri_fits(n.as_str(), prefixes, remaining),
            EscapeKind::Xml | EscapeKind::Json => {
                take(32, remaining) && escaped_str_fits(n.as_str(), kind, remaining)
            }
        },
        oxrdf::TermRef::BlankNode(b) => match kind {
            EscapeKind::Rdf => take((b.as_str().len() as u64).saturating_add(2), remaining),
            EscapeKind::Xml | EscapeKind::Json => {
                take(32, remaining) && escaped_str_fits(b.as_str(), kind, remaining)
            }
        },
        oxrdf::TermRef::Literal(l) => {
            if !escaped_str_fits(l.value(), kind, remaining) {
                return false;
            }
            if let Some(lang) = l.language() {
                let frame = match kind {
                    EscapeKind::Rdf => 12,
                    EscapeKind::Xml => 160,
                    EscapeKind::Json => 64,
                };
                take(frame, remaining) && escaped_str_fits(lang, kind, remaining)
            } else if l.datatype() != oxrdf::vocab::xsd::STRING {
                match kind {
                    EscapeKind::Rdf => {
                        take(4, remaining)
                            && rdf_iri_fits(l.datatype().as_str(), prefixes, remaining)
                    }
                    EscapeKind::Xml | EscapeKind::Json => {
                        take(64, remaining)
                            && escaped_str_fits(l.datatype().as_str(), kind, remaining)
                    }
                }
            } else {
                let frame = match kind {
                    EscapeKind::Rdf => 4,
                    EscapeKind::Xml => 40,
                    EscapeKind::Json => 84,
                };
                take(frame, remaining)
            }
        }
        oxrdf::TermRef::Triple(t) => {
            let frame = match kind {
                EscapeKind::Rdf => 12,
                EscapeKind::Xml => 160u64.saturating_add((depth as u64).saturating_mul(16)),
                EscapeKind::Json => 64,
            };
            if !take(frame, remaining)
                || !term_escaped_fits(
                    t.subject.as_ref().into(),
                    kind,
                    prefixes,
                    rdfxml_prefix_bytes,
                    depth + 1,
                    remaining,
                )
                || !term_escaped_fits(
                    t.predicate.as_ref().into(),
                    kind,
                    prefixes,
                    rdfxml_prefix_bytes,
                    depth + 1,
                    remaining,
                )
            {
                return false;
            }
            // In RDF/XML, a nested triple's predicate QName can be emitted in both opening
            // and closing tags when its object is a literal or nested triple.
            if let Some(prefix_bytes) = rdfxml_prefix_bytes
                && (!take(prefix_bytes.saturating_mul(2).saturating_add(32), remaining)
                    || !escaped_str_fits(t.predicate.as_str(), kind, remaining))
            {
                return false;
            }
            term_escaped_fits(
                t.object.as_ref(),
                kind,
                prefixes,
                rdfxml_prefix_bytes,
                depth + 1,
                remaining,
            )
        }
    }
}

fn quad_escaped_fits(
    quad: &Quad,
    kind: EscapeKind,
    prefixes: &[(String, String)],
    include_graph: bool,
    extra_frame: u64,
    available: u64,
) -> bool {
    let q = quad.as_ref();
    let frame: u64 = match kind {
        EscapeKind::Rdf => 16,
        EscapeKind::Xml => 256,
        EscapeKind::Json => 64,
    };
    let frame = frame.saturating_add(extra_frame);
    let Some(mut remaining) = available.checked_sub(frame) else {
        return false;
    };
    if !term_escaped_fits(q.subject.into(), kind, prefixes, None, 0, &mut remaining)
        || !term_escaped_fits(q.predicate.into(), kind, prefixes, None, 0, &mut remaining)
        || !term_escaped_fits(q.object, kind, prefixes, None, 0, &mut remaining)
    {
        return false;
    }
    if include_graph {
        match q.graph_name {
            oxrdf::GraphNameRef::NamedNode(n) => {
                return term_escaped_fits(n.into(), kind, prefixes, None, 0, &mut remaining);
            }
            oxrdf::GraphNameRef::BlankNode(b) => {
                return term_escaped_fits(b.into(), kind, prefixes, None, 0, &mut remaining);
            }
            oxrdf::GraphNameRef::DefaultGraph => {}
        }
    }
    true
}

fn rdfxml_quad_escaped_fits(
    quad: &Quad,
    available: u64,
    extra_frame: u64,
    max_prefix_name_bytes: u64,
) -> bool {
    let q = quad.as_ref();
    let frame = 256u64
        .saturating_add(extra_frame)
        .saturating_add(max_prefix_name_bytes.saturating_mul(2));
    let Some(mut remaining) = available.checked_sub(frame) else {
        return false;
    };
    // RDF/XML splits the predicate into namespace + local name and emits the QName in both
    // the opening and closing tags for literal and triple objects.
    term_escaped_fits(
        q.subject.into(),
        EscapeKind::Xml,
        &[],
        Some(max_prefix_name_bytes),
        0,
        &mut remaining,
    ) && term_escaped_fits(
        q.predicate.into(),
        EscapeKind::Xml,
        &[],
        Some(max_prefix_name_bytes),
        0,
        &mut remaining,
    ) && escaped_str_fits(q.predicate.as_str(), EscapeKind::Xml, &mut remaining)
        && term_escaped_fits(
            q.object,
            EscapeKind::Xml,
            &[],
            Some(max_prefix_name_bytes),
            0,
            &mut remaining,
        )
}

fn json_str_escaped_bytes(s: &str) -> u64 {
    s.bytes().map(|b| json_escape_len(b) as u64).sum()
}

fn term_json_escaped_bytes(term: oxrdf::TermRef<'_>) -> u64 {
    match term {
        oxrdf::TermRef::NamedNode(n) => json_str_escaped_bytes(n.as_str()).saturating_add(32),
        oxrdf::TermRef::BlankNode(b) => json_str_escaped_bytes(b.as_str()).saturating_add(32),
        oxrdf::TermRef::Literal(l) => {
            let mut bytes = json_str_escaped_bytes(l.value());
            if let Some(lang) = l.language() {
                bytes = bytes
                    .saturating_add(json_str_escaped_bytes(lang))
                    .saturating_add(64);
            } else if l.datatype() != oxrdf::vocab::xsd::STRING {
                bytes = bytes
                    .saturating_add(json_str_escaped_bytes(l.datatype().as_str()))
                    .saturating_add(64);
            } else {
                bytes = bytes.saturating_add(84);
            }
            bytes
        }
        oxrdf::TermRef::Triple(t) => 64u64
            .saturating_add(term_json_escaped_bytes(t.subject.as_ref().into()))
            .saturating_add(term_json_escaped_bytes(t.predicate.as_ref().into()))
            .saturating_add(term_json_escaped_bytes(t.object.as_ref())),
    }
}

fn quad_json_escaped_bytes(quad: &Quad) -> u64 {
    let q = quad.as_ref();
    64u64
        .saturating_add(term_json_escaped_bytes(q.subject.into()))
        .saturating_add(term_json_escaped_bytes(q.predicate.into()))
        .saturating_add(term_json_escaped_bytes(q.object))
}

fn native_quad_fits(quad: &Quad, sent: u64, named_graphs: bool, available: u64) -> bool {
    let (min_bytes, max_bytes) = quad_size_bounds(quad, LiteralMetaMode::All, 6, true, 64);
    if named_graphs && min_bytes > available {
        return false;
    }
    if max_bytes <= available {
        return true;
    }
    write_native_statement(&mut SizeLimit::new(available), quad, sent, named_graphs).is_ok()
}

fn sink_quad_fits<W: Write + Send + 'static>(
    state: &GraphState<W>,
    quad: &Quad,
    limit_bytes: u64,
) -> bool {
    match state {
        GraphState::Rdf {
            format,
            datasets,
            prefixes,
            max_prefix_name_bytes,
            header_bytes,
            rdfxml_subject,
            rdfxml_close_tag_bytes,
            progress_bytes,
            ..
        } => {
            if !*datasets && !quad.graph_name.is_default_graph() {
                return true;
            }
            let progress = progress_bytes.load(Ordering::Relaxed);
            let available = limit_bytes.saturating_sub(progress);
            // In `oxrdf::Quad`, RDF 1.2 triple terms can appear only inside `quad.object`.
            // Skip coarse fast-accept for triple-term quads in prefix-aware formats so the
            // recursive tighter probe accounts for nested prefixes and doubled RDF/XML QNames
            // at arbitrary nesting depth.
            let has_triple = matches!(quad.object, oxrdf::Term::Triple(_));
            if *format == oxrdfio::RdfFormat::RdfXml {
                let header_extra = if rdfxml_subject.is_none() {
                    *header_bytes
                } else {
                    0
                };
                let new_subject = rdfxml_subject.as_ref() != Some(&quad.subject);
                let prev_close_extra = if new_subject {
                    *rdfxml_close_tag_bytes
                } else {
                    0
                };
                let next_close_extra = if new_subject {
                    rdfxml_next_close_tag_bytes(quad, *max_prefix_name_bytes)
                } else {
                    0
                };
                let extra = header_extra
                    .saturating_add(prev_close_extra)
                    .saturating_add(next_close_extra);
                let pred_extra = (quad.predicate.as_str().len() as u64)
                    .saturating_mul(6)
                    .saturating_add(max_prefix_name_bytes.saturating_mul(2))
                    .saturating_add(32);
                let (min_bytes, max_bytes) = quad_size_bounds(
                    quad,
                    LiteralMetaMode::All,
                    6,
                    false,
                    256u64.saturating_add(extra).saturating_add(pred_extra),
                );
                if min_bytes
                    .saturating_add(header_extra)
                    .saturating_add(prev_close_extra)
                    > available
                {
                    return false;
                }
                if !has_triple && max_bytes <= available {
                    return true;
                }
                return rdfxml_quad_escaped_fits(quad, available, extra, *max_prefix_name_bytes);
            }
            let (kind, meta, quad_frame, extra_frame, skip_fast_accept) = match format {
                oxrdfio::RdfFormat::Turtle | oxrdfio::RdfFormat::TriG | oxrdfio::RdfFormat::N3 => {
                    let first_header = if progress == 0 { *header_bytes } else { 0 };
                    let prefix_frame = max_prefix_name_bytes.saturating_mul(4);
                    (
                        EscapeKind::Rdf,
                        LiteralMetaMode::NonTurtleShorthand,
                        16u64
                            .saturating_add(first_header)
                            .saturating_add(prefix_frame),
                        first_header,
                        has_triple,
                    )
                }
                oxrdfio::RdfFormat::NTriples | oxrdfio::RdfFormat::NQuads => {
                    (EscapeKind::Rdf, LiteralMetaMode::All, 16, 0, false)
                }
                oxrdfio::RdfFormat::JsonLd { .. } => {
                    (EscapeKind::Json, LiteralMetaMode::All, 64, 0, false)
                }
                _ => (EscapeKind::Rdf, LiteralMetaMode::All, 64, 0, false),
            };
            let (min_bytes, max_bytes) = quad_size_bounds(quad, meta, 6, *datasets, quad_frame);
            if min_bytes > available {
                return false;
            }
            if !skip_fast_accept && max_bytes <= available {
                return true;
            }
            quad_escaped_fits(quad, kind, prefixes, *datasets, extra_frame, available)
        }
        GraphState::Jena {
            format,
            deferred,
            charge,
            deferred_output_bytes,
            progress_bytes,
            ..
        } => {
            if !format.quads() && !quad.graph_name.is_default_graph() {
                return true;
            }
            if *deferred {
                let charge_step = crate::sparql::graph_quad_bytes(quad)
                    .saturating_mul(4)
                    .saturating_add(1024);
                if charge.bytes.saturating_add(charge_step) > limit_bytes {
                    return false;
                }
                let avail_out = limit_bytes.saturating_sub(*deferred_output_bytes);
                let (min_bytes, max_bytes) =
                    quad_size_bounds(quad, LiteralMetaMode::All, 6, false, 64);
                if min_bytes > avail_out {
                    return false;
                }
                if max_bytes <= avail_out {
                    return true;
                }
                return quad_escaped_fits(quad, EscapeKind::Json, &[], false, 0, avail_out);
            }
            let available = limit_bytes.saturating_sub(progress_bytes.load(Ordering::Relaxed));
            match format {
                JenaFormat::TriX => {
                    let (min_bytes, max_bytes) =
                        quad_size_bounds(quad, LiteralMetaMode::All, 6, true, 256);
                    if min_bytes > available {
                        return false;
                    }
                    if max_bytes <= available {
                        return true;
                    }
                    quad_escaped_fits(quad, EscapeKind::Xml, &[], true, 0, available)
                }
                JenaFormat::Thrift | JenaFormat::Protobuf => {
                    let (_, max_bytes) = quad_size_bounds(quad, LiteralMetaMode::All, 1, true, 64);
                    max_bytes <= available
                }
                JenaFormat::RdfJson => unreachable!("RdfJson sets deferred = true"),
            }
        }
        GraphState::Pending { .. } | GraphState::Native { .. } => true,
    }
}

fn sink_footer_min_bytes<W: Write + Send + 'static>(state: &GraphState<W>) -> u64 {
    match state {
        GraphState::Rdf {
            format,
            header_bytes,
            rdfxml_subject,
            rdfxml_close_tag_bytes,
            ..
        } => match format {
            oxrdfio::RdfFormat::RdfXml => {
                let extra = if rdfxml_subject.is_some() {
                    *rdfxml_close_tag_bytes
                } else {
                    *header_bytes
                };
                // `\n</rdf:RDF>` = 11 bytes.
                11u64.saturating_add(extra)
            }
            _ => 0,
        },
        GraphState::Jena { format, .. } => match format {
            JenaFormat::TriX => 7,
            JenaFormat::RdfJson => 2,
            _ => 0,
        },
        GraphState::Pending { .. } | GraphState::Native { .. } => 0,
    }
}

fn write_native_statement(
    out: &mut impl Write,
    quad: &Quad,
    sent: u64,
    named_graphs: bool,
) -> Result<()> {
    if sent > 0 {
        out.write_all(b",")?;
    }
    json(
        out,
        &super::NativeStatement(super::source::Statement::Quad(quad), named_graphs),
    )
}

fn write_sink_quad<W: Write + Send + 'static>(
    state: &mut GraphState<W>,
    quad: &Quad,
    track_limited: bool,
) -> Result<()> {
    match state {
        GraphState::Rdf {
            serializer,
            format,
            datasets,
            max_prefix_name_bytes,
            rdfxml_subject,
            rdfxml_close_tag_bytes,
            staged,
            ..
        } => {
            if *datasets || quad.graph_name.is_default_graph() {
                serializer
                    .as_mut()
                    .expect("active RDF serializer")
                    .serialize_quad(quad)
                    .map_err(io)?;
                if *format == oxrdfio::RdfFormat::RdfXml {
                    if track_limited {
                        if rdfxml_subject.as_ref() != Some(&quad.subject) {
                            *rdfxml_close_tag_bytes =
                                rdfxml_next_close_tag_bytes(quad, *max_prefix_name_bytes);
                            *rdfxml_subject = Some(quad.subject.clone());
                        }
                    } else {
                        *rdfxml_subject = None;
                    }
                }
                staged.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
        GraphState::Jena {
            writer,
            charge,
            format,
            deferred,
            deferred_output_bytes,
            staged,
            ..
        } => {
            if *format == JenaFormat::RdfJson {
                let kept = crate::sparql::graph_quad_bytes(quad);
                charge.bytes += kept.saturating_mul(4) + 1024;
                charge.charge.resize(charge.bytes)?;
                if track_limited {
                    *deferred_output_bytes =
                        deferred_output_bytes.saturating_add(quad_json_escaped_bytes(quad));
                }
            }
            let w = writer.as_mut().expect("active Jena writer");
            // a default-graph statement is a triple, in the message of its own kind, as the
            // eager writer sends it
            if format.quads() && !quad.graph_name.is_default_graph() {
                w.quad(quad).map_err(io)?;
            } else if quad.graph_name.is_default_graph() {
                w.triple(&oxrdf::Triple::new(
                    quad.subject.clone(),
                    quad.predicate.clone(),
                    quad.object.clone(),
                ))
                .map_err(io)?;
            } else {
                return Ok(());
            }
            if !*deferred {
                staged.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
        GraphState::Pending { .. } | GraphState::Native { .. } => unreachable!(),
    }
}

fn sink_progress<W: Write + Send + 'static>(state: &GraphState<W>) -> u64 {
    match state {
        GraphState::Rdf { progress_bytes, .. } => progress_bytes.load(Ordering::Relaxed),
        GraphState::Jena {
            deferred,
            charge,
            deferred_output_bytes,
            progress_bytes,
            ..
        } => {
            if *deferred {
                charge.bytes.max(*deferred_output_bytes)
            } else {
                progress_bytes.load(Ordering::Relaxed)
            }
        }
        GraphState::Pending { .. } | GraphState::Native { .. } => 0,
    }
}

#[allow(dead_code)]
fn _assert_cursor_writer_is_send<W: Write + Send + 'static>() {
    fn is_send<T: Send>() {}
    is_send::<SelectWriter>();
    is_send::<GraphWriter<W>>();
    is_send::<CursorWriter<W>>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::Source as LoadSource;
    use crate::sparql::results::{Source, WriteOptions, write};
    use crate::sparql::{
        CursorOptions, ExecutionMode, QueryExecution, QueryOptions, query_execution,
    };
    use crate::store::Store;
    use oxrdfio::RdfFormat;

    fn sample_store() -> Store {
        let store = Store::in_memory(Default::default());
        let mut ttl = String::from("@prefix ex: <urn:ex:> .\n");
        for i in 0..80 {
            ttl.push_str(&format!(
                "ex:s{i} ex:p \"val-{i}-\\\"<&>\" ; ex:num {i} .\n"
            ));
        }
        ttl.push_str("ex:g { ex:s0 ex:p \"in-graph\" . }\n");
        store
            .load(&[LoadSource::from_bytes(
                ttl.into_bytes(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        store
    }

    fn scrub_native(bytes: Vec<u8>) -> Vec<u8> {
        let text = String::from_utf8(bytes).unwrap();
        let at = text.rfind(",\"meta\":").unwrap();
        let (head, _) = text.split_at(at);
        head.as_bytes().to_vec()
    }

    struct LedgerVec {
        buf: Vec<u8>,
        ledger: RowLedger,
    }

    impl LedgerVec {
        fn new(ledger: RowLedger) -> Self {
            Self {
                buf: Vec::new(),
                ledger,
            }
        }
    }

    impl Write for LedgerVec {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.buf.extend_from_slice(b);
            self.ledger.copied(self.buf.len() as u64);
            Ok(b.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn select_writer_matches_direct_write_with_and_without_handoff() {
        let store = sample_store();
        let query = "SELECT ?s ?p ?o WHERE { ?s ?p ?o } ORDER BY ?s ?p ?o";
        let formats = [
            Format::Solutions(SolutionsFormat::Json),
            Format::Solutions(SolutionsFormat::Xml),
            Format::Solutions(SolutionsFormat::Csv),
            Format::Solutions(SolutionsFormat::Tsv),
            Format::Solutions(SolutionsFormat::Sparkles),
            Format::ResultsThrift,
        ];
        for fmt in formats {
            for send in [None, Some(0), Some(15)] {
                let mut baseline = Vec::new();
                let mut base_cursor = match query_execution(
                    store.snapshot(),
                    query,
                    &QueryOptions::default(),
                    &CursorOptions {
                        batch_rows: 17,
                        ..Default::default()
                    },
                    ExecutionMode::Streaming,
                )
                .unwrap()
                {
                    QueryExecution::Select(c) => *c,
                    _ => unreachable!(),
                };
                let base_rows = RowCount::new();
                write(
                    Source::Select(&mut base_cursor),
                    WriteOptions {
                        send,
                        ..WriteOptions::new(fmt, &base_rows)
                    },
                    &mut baseline,
                )
                .unwrap();

                // Test whole in-place (large limit) and mid-stream pause + cross-thread hand-off (tiny limits).
                for limit in [u64::MAX, 1, 64, 512, 4096] {
                    let cursor = match query_execution(
                        store.snapshot(),
                        query,
                        &QueryOptions::default(),
                        &CursorOptions {
                            batch_rows: 17,
                            ..Default::default()
                        },
                        ExecutionMode::Streaming,
                    )
                    .unwrap()
                    {
                        QueryExecution::Select(c) => *c,
                        _ => unreachable!(),
                    };
                    let ledger = RowLedger::new();
                    let mut writer = CursorWriter::select(
                        cursor,
                        CursorWriteOptions {
                            format: fmt,
                            send,
                            prefixes: Vec::new(),
                            metadata: None,
                            ledger: Some(ledger.clone()),
                        },
                    );
                    let mut out_slot = Some(LedgerVec::new(ledger.clone()));
                    let step = writer.write_until(&mut out_slot, limit);
                    let mut out = out_slot.expect("writer returned");
                    let stats = match step.unwrap() {
                        WriteStep::Done(stats) => {
                            assert!(
                                out.buf.len() as u64 <= limit,
                                "Done exceeded limit: {} > {limit}",
                                out.buf.len()
                            );
                            ledger.handed_over(out.buf.len() as u64);
                            stats
                        }
                        WriteStep::Paused => {
                            ledger.handed_over(out.buf.len() as u64);
                            let ledger_bg = ledger.clone();
                            let (finished_out, stats) = std::thread::spawn(move || {
                                let mut slot = Some(out);
                                let stats = writer.finish(&mut slot).unwrap();
                                let out = slot.expect("writer returned");
                                ledger_bg.handed_over(out.buf.len() as u64);
                                (out, stats)
                            })
                            .join()
                            .unwrap();
                            out = finished_out;
                            stats
                        }
                    };
                    if fmt == Format::Solutions(SolutionsFormat::Sparkles) {
                        assert_eq!(scrub_native(out.buf), scrub_native(baseline.clone()));
                    } else {
                        assert_eq!(
                            out.buf, baseline,
                            "format={fmt:?} send={send:?} limit={limit}"
                        );
                    }
                    assert_eq!(
                        ledger.delivered(),
                        Some(base_rows.get()),
                        "ledger rows format={fmt:?} send={send:?} limit={limit}"
                    );
                    assert_eq!(stats.emitted_rows, base_cursor.stats().emitted_rows);
                }
            }
        }
    }

    #[test]
    fn graph_writer_matches_direct_write_with_and_without_handoff() {
        let store = sample_store();
        let query = "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o } ORDER BY ?s ?p ?o";
        let formats = [
            Format::Solutions(SolutionsFormat::Sparkles),
            Format::Rdf(RdfFormat::Turtle),
            Format::Rdf(RdfFormat::NTriples),
            Format::Rdf(RdfFormat::NQuads),
            Format::Rdf(RdfFormat::TriG),
            Format::Rdf(RdfFormat::RdfXml),
            Format::Jena(JenaFormat::Thrift),
            Format::Jena(JenaFormat::Protobuf),
            Format::Jena(JenaFormat::RdfJson),
            Format::Jena(JenaFormat::TriX),
        ];
        let prefixes = vec![("ex".into(), "urn:ex:".into())];
        for fmt in formats {
            for send in [None, Some(10)] {
                let mut baseline = Vec::new();
                let mut base_cursor = match query_execution(
                    store.snapshot(),
                    query,
                    &QueryOptions::default(),
                    &CursorOptions {
                        batch_rows: 13,
                        ..Default::default()
                    },
                    ExecutionMode::Streaming,
                )
                .unwrap()
                {
                    QueryExecution::Graph(c) => *c,
                    _ => unreachable!(),
                };
                let base_rows = RowCount::new();
                write(
                    Source::Graph(&mut base_cursor),
                    WriteOptions {
                        send,
                        prefixes: &prefixes,
                        ..WriteOptions::new(fmt, &base_rows)
                    },
                    &mut baseline,
                )
                .unwrap();

                for limit in [u64::MAX, 1, 256, 2048] {
                    let cursor = match query_execution(
                        store.snapshot(),
                        query,
                        &QueryOptions::default(),
                        &CursorOptions {
                            batch_rows: 13,
                            ..Default::default()
                        },
                        ExecutionMode::Streaming,
                    )
                    .unwrap()
                    {
                        QueryExecution::Graph(c) => *c,
                        _ => unreachable!(),
                    };
                    let ledger = RowLedger::new();
                    let mut writer = CursorWriter::graph(
                        cursor,
                        CursorWriteOptions {
                            format: fmt,
                            send,
                            prefixes: prefixes.clone(),
                            metadata: None,
                            ledger: Some(ledger.clone()),
                        },
                    );
                    let mut out_slot = Some(LedgerVec::new(ledger.clone()));
                    let step = writer.write_until(&mut out_slot, limit);
                    let mut out = out_slot.expect("writer returned");
                    match step.unwrap() {
                        WriteStep::Done(_) => {
                            assert!(
                                out.buf.len() as u64 <= limit,
                                "graph Done exceeded limit: {} > {limit}",
                                out.buf.len()
                            );
                            ledger.handed_over(out.buf.len() as u64);
                        }
                        WriteStep::Paused => {
                            ledger.handed_over(out.buf.len() as u64);
                            let ledger_bg = ledger.clone();
                            out = std::thread::spawn(move || {
                                let mut slot = Some(out);
                                writer.finish(&mut slot).unwrap();
                                let out = slot.expect("writer returned");
                                ledger_bg.handed_over(out.buf.len() as u64);
                                out
                            })
                            .join()
                            .unwrap();
                        }
                    }
                    if fmt == Format::Solutions(SolutionsFormat::Sparkles) {
                        assert_eq!(scrub_native(out.buf), scrub_native(baseline.clone()));
                    } else {
                        assert_eq!(
                            out.buf, baseline,
                            "format={fmt:?} send={send:?} limit={limit}"
                        );
                    }
                    assert_eq!(
                        ledger.delivered(),
                        Some(base_rows.get()),
                        "ledger rows format={fmt:?} send={send:?} limit={limit}"
                    );
                }
            }
        }
    }

    #[test]
    fn graph_sink_panicking_writer_unwinds_without_double_panic() {
        struct PanicWriter {
            calls: Arc<AtomicU64>,
        }
        impl Write for PanicWriter {
            fn write(&mut self, _b: &[u8]) -> std::io::Result<usize> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                panic!("always-panicking writer");
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let store = Store::in_memory(Default::default());
        store
            .load(&[LoadSource::from_bytes(
                b"<urn:s:1> <urn:p:1> \"small\" .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let cursor = match query_execution(
            store.snapshot(),
            "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }",
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Graph(c) => *c,
            _ => unreachable!(),
        };
        let calls = Arc::new(AtomicU64::new(0));
        let mut writer = CursorWriter::graph(
            cursor,
            CursorWriteOptions {
                format: Format::Rdf(RdfFormat::NTriples),
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: Some(RowLedger::new()),
            },
        );
        let mut slot = Some(PanicWriter {
            calls: calls.clone(),
        });
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = writer.finish(&mut slot);
        }));
        assert!(caught.is_err(), "panic should unwind cleanly");
        assert!(
            slot.is_some(),
            "SlotGuard must restore writer into Option<W> on unwind"
        );
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "GraphSink::drop must not invoke external writes again during unwind"
        );
    }

    #[test]
    fn single_oversized_row_and_quad_pause_before_copying_in_place() {
        let store = Store::in_memory(Default::default());
        let big = "x".repeat(32_768);
        store
            .load(&[LoadSource::from_bytes(
                format!("<urn:s:big> <urn:p:big> \"{big}\" .\n").into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        // SELECT single oversized row pauses before copying the 32 KiB value in place.
        let select_q = "SELECT ?s ?o WHERE { ?s <urn:p:big> ?o }";
        let select_cursor = match query_execution(
            store.snapshot(),
            select_q,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Select(c) => *c,
            _ => unreachable!(),
        };
        let mut sw = CursorWriter::select(
            select_cursor,
            CursorWriteOptions {
                format: Format::Solutions(SolutionsFormat::Json),
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut slot = Some(Vec::<u8>::new());
        let step = sw.write_until(&mut slot, 1024).unwrap();
        assert!(matches!(step, WriteStep::Paused));
        assert!(
            slot.as_ref().unwrap().len() <= 1024,
            "oversized row must not be copied in place: {} bytes",
            slot.as_ref().unwrap().len()
        );
        sw.finish(&mut slot).unwrap();
        let out = slot.unwrap();
        assert!(out.len() > 32_768);
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["results"]["bindings"][0]["o"]["value"], big);

        // Graph single oversized quad pauses before copying the 32 KiB value in place.
        for fmt in [
            Format::Rdf(RdfFormat::NTriples),
            Format::Solutions(SolutionsFormat::Sparkles),
            Format::Jena(JenaFormat::RdfJson),
        ] {
            let graph_cursor = match query_execution(
                store.snapshot(),
                "CONSTRUCT { ?s <urn:p:big> ?o } WHERE { ?s <urn:p:big> ?o }",
                &QueryOptions::default(),
                &CursorOptions::default(),
                ExecutionMode::Streaming,
            )
            .unwrap()
            {
                QueryExecution::Graph(c) => *c,
                _ => unreachable!(),
            };
            let mut gw = CursorWriter::graph(
                graph_cursor,
                CursorWriteOptions {
                    format: fmt,
                    send: None,
                    prefixes: Vec::new(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::<u8>::new());
            let step = gw.write_until(&mut slot, 1024).unwrap();
            assert!(matches!(step, WriteStep::Paused), "graph {fmt:?}");
            assert!(
                slot.as_ref().unwrap().len() <= 1024,
                "graph {fmt:?} oversized quad copied {} bytes in place",
                slot.as_ref().unwrap().len()
            );
            gw.finish(&mut slot).unwrap();
            assert!(slot.unwrap().len() > 32_768, "graph {fmt:?}");
        }
    }

    #[test]
    fn xml_escape_expansion_pauses_before_buffering_the_row() {
        let store = sample_store();
        let threshold = 1 << 20;
        let literal = "&".repeat(800 << 10);
        let query = format!("SELECT ?x WHERE {{ VALUES ?x {{ \"{literal}\" }} }}");
        let open_cursor = || match query_execution(
            store.snapshot(),
            &query,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Select(cursor) => *cursor,
            _ => unreachable!(),
        };
        let format = Format::Solutions(SolutionsFormat::Xml);
        let mut expected = Vec::new();
        write(
            Source::Select(&mut open_cursor()),
            WriteOptions::new(format, &RowCount::new()),
            &mut expected,
        )
        .unwrap();
        assert!(expected.len() > 3 << 20);

        let mut writer = CursorWriter::select(
            open_cursor(),
            CursorWriteOptions {
                format,
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut slot = Some(Vec::new());
        assert!(matches!(
            writer.write_until(&mut slot, threshold).unwrap(),
            WriteStep::Paused
        ));
        let prefix = slot.as_ref().unwrap();
        assert!(
            prefix.ends_with(b"</head><results>"),
            "buffered {} bytes before hand-off",
            prefix.len()
        );

        let output = std::thread::spawn(move || {
            writer.finish(&mut slot).unwrap();
            slot.unwrap()
        })
        .join()
        .unwrap();
        assert_eq!(output, expected);
    }

    #[test]
    fn select_escape_expansion_pauses_before_buffering_the_row() {
        let store = Store::in_memory(Default::default());
        let ctrl_escaped = "\\u0001".repeat(20 << 10);
        let quote_escaped = "\\\"".repeat(40 << 10);
        let nt = format!(
            "<urn:esc:s1> <urn:esc:ctrl> \"{ctrl_escaped}\" .\n\
             <urn:esc:s2> <urn:esc:quote> \"{quote_escaped}\" .\n"
        );
        store
            .load(&[LoadSource::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let threshold = 64u64 << 10;
        let cases = [
            (
                Format::Solutions(SolutionsFormat::Json),
                "SELECT ?o WHERE { <urn:esc:s1> <urn:esc:ctrl> ?o }",
            ),
            (
                Format::Solutions(SolutionsFormat::Sparkles),
                "SELECT ?o WHERE { <urn:esc:s1> <urn:esc:ctrl> ?o }",
            ),
            (
                Format::Solutions(SolutionsFormat::Tsv),
                "SELECT ?o WHERE { <urn:esc:s2> <urn:esc:quote> ?o }",
            ),
            (
                Format::Solutions(SolutionsFormat::Csv),
                "SELECT ?o WHERE { <urn:esc:s2> <urn:esc:quote> ?o }",
            ),
        ];

        for (format, query) in cases {
            let open_cursor = || match query_execution(
                store.snapshot(),
                query,
                &QueryOptions::default(),
                &CursorOptions::default(),
                ExecutionMode::Streaming,
            )
            .unwrap()
            {
                QueryExecution::Select(cursor) => *cursor,
                _ => unreachable!(),
            };
            let mut expected = Vec::new();
            write(
                Source::Select(&mut open_cursor()),
                WriteOptions::new(format, &RowCount::new()),
                &mut expected,
            )
            .unwrap();
            assert!(
                expected.len() as u64 > threshold,
                "{format:?} expected {} <= {threshold}",
                expected.len()
            );

            let mut writer = CursorWriter::select(
                open_cursor(),
                CursorWriteOptions {
                    format,
                    send: None,
                    prefixes: Vec::new(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::new());
            assert!(
                matches!(
                    writer.write_until(&mut slot, threshold).unwrap(),
                    WriteStep::Paused
                ),
                "{format:?} must pause"
            );
            let prefix_len = slot.as_ref().unwrap().len();
            assert!(
                prefix_len <= threshold as usize,
                "{format:?} buffered {prefix_len} bytes (> {threshold}) before hand-off"
            );

            let output = std::thread::spawn(move || {
                writer.finish(&mut slot).unwrap();
                slot.unwrap()
            })
            .join()
            .unwrap();
            if format == Format::Solutions(SolutionsFormat::Sparkles) {
                assert_eq!(scrub_native(output), scrub_native(expected));
            } else {
                assert_eq!(output, expected, "{format:?} parity");
            }
        }
    }

    #[test]
    fn oversized_literal_datatype_iri_pauses_before_buffering_select_and_graph() {
        let store = Store::in_memory(Default::default());
        let dt_suffix = "d".repeat(100 << 10);
        let nt = format!("<urn:dt:s> <urn:dt:p> \"a\"^^<http://example.org/dt/{dt_suffix}> .\n");
        store
            .load(&[LoadSource::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let threshold = 64u64 << 10;
        let select_query = "SELECT ?o WHERE { <urn:dt:s> <urn:dt:p> ?o }";
        let open_select = || match query_execution(
            store.snapshot(),
            select_query,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Select(cursor) => *cursor,
            _ => unreachable!(),
        };

        for format in [
            Format::Solutions(SolutionsFormat::Json),
            Format::Solutions(SolutionsFormat::Xml),
            Format::Solutions(SolutionsFormat::Tsv),
            Format::ResultsThrift,
            Format::Solutions(SolutionsFormat::Sparkles),
        ] {
            let mut expected = Vec::new();
            write(
                Source::Select(&mut open_select()),
                WriteOptions::new(format, &RowCount::new()),
                &mut expected,
            )
            .unwrap();
            assert!(expected.len() as u64 > threshold, "{format:?}");

            let mut writer = CursorWriter::select(
                open_select(),
                CursorWriteOptions {
                    format,
                    send: None,
                    prefixes: Vec::new(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::new());
            assert!(
                matches!(
                    writer.write_until(&mut slot, threshold).unwrap(),
                    WriteStep::Paused
                ),
                "select {format:?} must pause"
            );
            let prefix_len = slot.as_ref().unwrap().len();
            assert!(
                prefix_len <= threshold as usize,
                "select {format:?} buffered {prefix_len} bytes (> {threshold}) before hand-off"
            );
            let output = std::thread::spawn(move || {
                writer.finish(&mut slot).unwrap();
                slot.unwrap()
            })
            .join()
            .unwrap();
            if format == Format::Solutions(SolutionsFormat::Sparkles) {
                assert_eq!(scrub_native(output), scrub_native(expected));
            } else {
                assert_eq!(output, expected, "select {format:?} parity");
            }
        }

        // CSV omits literal datatypes, so the 1-byte lexical value fits in place.
        let mut csv_writer = CursorWriter::select(
            open_select(),
            CursorWriteOptions {
                format: Format::Solutions(SolutionsFormat::Csv),
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut csv_slot = Some(Vec::new());
        assert!(matches!(
            csv_writer.write_until(&mut csv_slot, threshold).unwrap(),
            WriteStep::Done(_)
        ));
        assert_eq!(csv_slot.unwrap(), b"o\r\na\r\n");

        let graph_query =
            "CONSTRUCT { <urn:dt:s> <urn:dt:p> ?o } WHERE { <urn:dt:s> <urn:dt:p> ?o }";
        let open_graph = || match query_execution(
            store.snapshot(),
            graph_query,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Graph(cursor) => *cursor,
            _ => unreachable!(),
        };

        for format in [
            Format::Rdf(RdfFormat::NTriples),
            Format::Rdf(RdfFormat::Turtle),
            Format::Rdf(RdfFormat::RdfXml),
            Format::Jena(JenaFormat::TriX),
            Format::Jena(JenaFormat::Thrift),
            Format::Jena(JenaFormat::Protobuf),
            Format::Jena(JenaFormat::RdfJson),
            Format::Solutions(SolutionsFormat::Sparkles),
        ] {
            let mut expected = Vec::new();
            write(
                Source::Graph(&mut open_graph()),
                WriteOptions::new(format, &RowCount::new()),
                &mut expected,
            )
            .unwrap();
            assert!(expected.len() as u64 > threshold, "graph {format:?}");

            let mut writer = CursorWriter::graph(
                open_graph(),
                CursorWriteOptions {
                    format,
                    send: None,
                    prefixes: Vec::new(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::new());
            assert!(
                matches!(
                    writer.write_until(&mut slot, threshold).unwrap(),
                    WriteStep::Paused
                ),
                "graph {format:?} must pause"
            );
            let prefix_len = slot.as_ref().unwrap().len();
            assert!(
                prefix_len <= threshold as usize,
                "graph {format:?} buffered {prefix_len} bytes (> {threshold}) before hand-off"
            );
            let output = std::thread::spawn(move || {
                writer.finish(&mut slot).unwrap();
                slot.unwrap()
            })
            .join()
            .unwrap();
            if format == Format::Solutions(SolutionsFormat::Sparkles) {
                assert_eq!(scrub_native(output), scrub_native(expected));
            } else {
                assert_eq!(output, expected, "graph {format:?} parity");
            }
        }
    }

    #[test]
    fn graph_escape_expansion_pauses_before_buffering_the_quad() {
        let store = Store::in_memory(Default::default());
        let ctrl_20k = "\\u0001".repeat(20 << 10);
        let fffe_15k = "\\uFFFE".repeat(15_000);
        let amp_20k = "&".repeat(20 << 10);
        let nt = format!(
            "<urn:ge:s1> <urn:ge:ctrl20> \"{ctrl_20k}\" .\n\
             <urn:ge:s2> <urn:ge:fffe15k> \"{fffe_15k}\" .\n\
             <urn:ge:s3> <urn:ge:amp20> \"{amp_20k}\" .\n"
        );
        store
            .load(&[LoadSource::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let threshold = 64u64 << 10;
        let cases = [
            (
                Format::Rdf(RdfFormat::NTriples),
                "CONSTRUCT { <urn:ge:s1> <urn:ge:ctrl20> ?o } WHERE { <urn:ge:s1> <urn:ge:ctrl20> ?o }",
            ),
            (
                Format::Rdf(RdfFormat::Turtle),
                "CONSTRUCT { <urn:ge:s1> <urn:ge:ctrl20> ?o } WHERE { <urn:ge:s1> <urn:ge:ctrl20> ?o }",
            ),
            (
                Format::Rdf(RdfFormat::NTriples),
                "CONSTRUCT { <urn:ge:s2> <urn:ge:fffe15k> ?o } WHERE { <urn:ge:s2> <urn:ge:fffe15k> ?o }",
            ),
            (
                Format::Rdf(RdfFormat::NQuads),
                "CONSTRUCT { <urn:ge:s2> <urn:ge:fffe15k> ?o } WHERE { <urn:ge:s2> <urn:ge:fffe15k> ?o }",
            ),
            (
                Format::Rdf(RdfFormat::Turtle),
                "CONSTRUCT { <urn:ge:s2> <urn:ge:fffe15k> ?o } WHERE { <urn:ge:s2> <urn:ge:fffe15k> ?o }",
            ),
            (
                Format::Rdf(RdfFormat::TriG),
                "CONSTRUCT { <urn:ge:s2> <urn:ge:fffe15k> ?o } WHERE { <urn:ge:s2> <urn:ge:fffe15k> ?o }",
            ),
            (
                Format::Solutions(SolutionsFormat::Sparkles),
                "CONSTRUCT { <urn:ge:s1> <urn:ge:ctrl20> ?o } WHERE { <urn:ge:s1> <urn:ge:ctrl20> ?o }",
            ),
            (
                Format::Rdf(RdfFormat::RdfXml),
                "CONSTRUCT { <urn:ge:s3> <urn:ge:amp20> ?o } WHERE { <urn:ge:s3> <urn:ge:amp20> ?o }",
            ),
            (
                Format::Jena(JenaFormat::TriX),
                "CONSTRUCT { <urn:ge:s3> <urn:ge:amp20> ?o } WHERE { <urn:ge:s3> <urn:ge:amp20> ?o }",
            ),
        ];

        for (format, query) in cases {
            let open_graph = || match query_execution(
                store.snapshot(),
                query,
                &QueryOptions::default(),
                &CursorOptions::default(),
                ExecutionMode::Streaming,
            )
            .unwrap()
            {
                QueryExecution::Graph(cursor) => *cursor,
                _ => unreachable!(),
            };
            let mut expected = Vec::new();
            write(
                Source::Graph(&mut open_graph()),
                WriteOptions::new(format, &RowCount::new()),
                &mut expected,
            )
            .unwrap();
            assert!(
                expected.len() as u64 > threshold,
                "graph {format:?} expected {} <= {threshold}",
                expected.len()
            );

            let mut writer = CursorWriter::graph(
                open_graph(),
                CursorWriteOptions {
                    format,
                    send: None,
                    prefixes: Vec::new(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::new());
            assert!(
                matches!(
                    writer.write_until(&mut slot, threshold).unwrap(),
                    WriteStep::Paused
                ),
                "graph {format:?} must pause"
            );
            let prefix_len = slot.as_ref().unwrap().len();
            assert!(
                prefix_len <= threshold as usize,
                "graph {format:?} buffered {prefix_len} bytes (> {threshold}) before hand-off"
            );
            let output = std::thread::spawn(move || {
                writer.finish(&mut slot).unwrap();
                slot.unwrap()
            })
            .join()
            .unwrap();
            if format == Format::Solutions(SolutionsFormat::Sparkles) {
                assert_eq!(scrub_native(output), scrub_native(expected));
            } else {
                assert_eq!(output, expected, "graph {format:?} parity");
            }
        }
    }

    #[test]
    fn rdf_xml_long_qname_and_retained_type_tag_pause_before_overflow() {
        let store = Store::in_memory(Default::default());
        let pred_50k = format!("http://example.test/{}", "p".repeat(50 << 10));
        let class_30k = format!("http://example.test/{}", "c".repeat(30 << 10));
        let val_20k = "v".repeat(20 << 10);
        let nt = format!(
            "<urn:rx:s1> <{pred_50k}> \"x\" .\n\
             <urn:rx:s2> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{class_30k}> .\n\
             <urn:rx:s2> <urn:rx:body> \"{val_20k}\" .\n"
        );
        store
            .load(&[LoadSource::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let threshold = 64u64 << 10;
        let format = Format::Rdf(RdfFormat::RdfXml);
        // 1. Long literal-property QName (~50 KiB raw -> written twice as opening & closing tags ~100 KiB).
        // 2. Long rdf:type class QName (~30 KiB opening + ~20 KiB property <= 64 KiB, then ~30 KiB closing
        //    tag emitted at finish() crosses 64 KiB).
        let queries = [
            (
                "CONSTRUCT { <urn:rx:s1> ?p ?o } WHERE { <urn:rx:s1> ?p ?o }",
                0usize,
            ),
            (
                "CONSTRUCT { <urn:rx:s2> ?p ?o } WHERE { <urn:rx:s2> ?p ?o } ORDER BY ?p",
                2usize,
            ),
        ];
        for (query, expected_sent_before_pause) in queries {
            let open_graph = || match query_execution(
                store.snapshot(),
                query,
                &QueryOptions::default(),
                &CursorOptions::default(),
                ExecutionMode::Streaming,
            )
            .unwrap()
            {
                QueryExecution::Graph(cursor) => *cursor,
                _ => unreachable!(),
            };
            let mut expected = Vec::new();
            write(
                Source::Graph(&mut open_graph()),
                WriteOptions::new(format, &RowCount::new()),
                &mut expected,
            )
            .unwrap();
            assert!(
                expected.len() as u64 > threshold,
                "rdfxml expected {} <= {threshold} for {query}",
                expected.len()
            );

            let mut writer = CursorWriter::graph(
                open_graph(),
                CursorWriteOptions {
                    format,
                    send: None,
                    prefixes: Vec::new(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::new());
            assert!(
                matches!(
                    writer.write_until(&mut slot, threshold).unwrap(),
                    WriteStep::Paused
                ),
                "rdfxml must pause for {query}"
            );
            if let CursorWriter::Graph(g) = &writer {
                assert_eq!(
                    g.sent, expected_sent_before_pause,
                    "unexpected in-place quad count before pause for {query}"
                );
            }
            let prefix_len = slot.as_ref().unwrap().len();
            assert!(
                prefix_len <= threshold as usize,
                "rdfxml buffered {prefix_len} bytes (> {threshold}) before hand-off for {query}"
            );
            let output = std::thread::spawn(move || {
                writer.finish(&mut slot).unwrap();
                slot.unwrap()
            })
            .join()
            .unwrap();
            assert_eq!(output, expected, "rdfxml parity for {query}");
        }
    }

    #[test]
    fn turtle_and_trig_prefixed_iri_escaping_pauses_before_buffering() {
        let store = Store::in_memory(Default::default());
        let tilde_45k = "~".repeat(45 << 10);
        let nt = format!("<urn:ttl:s> <urn:ttl:p> <http://example.test/{tilde_45k}> .\n");
        store
            .load(&[LoadSource::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let threshold = 64u64 << 10;
        let prefixes = vec![("ex".to_string(), "http://example.test/".to_string())];
        let query = "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }";
        for format in [Format::Rdf(RdfFormat::Turtle), Format::Rdf(RdfFormat::TriG)] {
            let open_graph = || match query_execution(
                store.snapshot(),
                query,
                &QueryOptions::default(),
                &CursorOptions::default(),
                ExecutionMode::Streaming,
            )
            .unwrap()
            {
                QueryExecution::Graph(cursor) => *cursor,
                _ => unreachable!(),
            };
            let mut expected = Vec::new();
            write(
                Source::Graph(&mut open_graph()),
                WriteOptions {
                    prefixes: &prefixes,
                    ..WriteOptions::new(format, &RowCount::new())
                },
                &mut expected,
            )
            .unwrap();
            assert!(
                expected.len() as u64 > threshold,
                "{format:?} expected {} <= {threshold}",
                expected.len()
            );

            let mut writer = CursorWriter::graph(
                open_graph(),
                CursorWriteOptions {
                    format,
                    send: None,
                    prefixes: prefixes.clone(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::new());
            assert!(
                matches!(
                    writer.write_until(&mut slot, threshold).unwrap(),
                    WriteStep::Paused
                ),
                "{format:?} must pause"
            );
            let prefix_len = slot.as_ref().unwrap().len();
            assert!(
                prefix_len <= threshold as usize,
                "{format:?} buffered {prefix_len} bytes (> {threshold}) before hand-off"
            );
            let output = std::thread::spawn(move || {
                writer.finish(&mut slot).unwrap();
                slot.unwrap()
            })
            .join()
            .unwrap();
            assert_eq!(output, expected, "{format:?} parity");
        }
    }

    #[test]
    fn rdf_json_deferred_output_accumulation_pauses_below_memory_charge() {
        let store = Store::in_memory(Default::default());
        let ctrl_100k = "\\u0001".repeat(100 << 10);
        // Two distinct quads of 100 KiB U+0001 each:
        // - Combined retained memory charge (~128 KiB + 2 * 412 KiB = ~952 KiB) stays below 1 MiB.
        // - Each quad's escaped JSON (~614 KiB) fits 1 MiB on its own, so quad 1 is accepted.
        // - Their combined escaped JSON (~1.23 MiB) exceeds 1 MiB, so deferred_output_bytes pauses
        //   before buffering quad 2 or calling finish_counted in place.
        let nt = format!(
            "<urn:rj:s1> <urn:rj:p> \"{ctrl_100k}\" .\n\
             <urn:rj:s2> <urn:rj:p> \"{ctrl_100k}\" .\n"
        );
        store
            .load(&[LoadSource::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let threshold = 1u64 << 20;
        let format = Format::Jena(JenaFormat::RdfJson);
        let query = "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o } ORDER BY ?s";
        let open_graph = || match query_execution(
            store.snapshot(),
            query,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Graph(cursor) => *cursor,
            _ => unreachable!(),
        };
        let mut expected = Vec::new();
        write(
            Source::Graph(&mut open_graph()),
            WriteOptions::new(format, &RowCount::new()),
            &mut expected,
        )
        .unwrap();
        assert!(expected.len() as u64 > threshold);

        let mut writer = CursorWriter::graph(
            open_graph(),
            CursorWriteOptions {
                format,
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut slot = Some(Vec::new());
        assert!(matches!(
            writer.write_until(&mut slot, threshold).unwrap(),
            WriteStep::Paused
        ));
        if let CursorWriter::Graph(g) = &writer {
            assert_eq!(
                g.sent, 1,
                "quad 1 must be accepted in place so quad 2 exercises deferred_output_bytes"
            );
        }
        assert!(
            slot.as_ref().unwrap().is_empty(),
            "RDF/JSON must pause before finish_counted writes >1 MiB in place, buffered {} bytes",
            slot.as_ref().unwrap().len()
        );
        let output = std::thread::spawn(move || {
            writer.finish(&mut slot).unwrap();
            slot.unwrap()
        })
        .join()
        .unwrap();
        assert_eq!(output, expected);
    }

    #[test]
    fn final_footer_crossing_threshold_pauses_select_and_graph() {
        let store = sample_store();

        // SELECT JSON: set limit to (full_len - 2) so header + rows fit, and only the
        // 3-byte `]}` footer crosses the limit.
        let select_q = "SELECT ?s ?o WHERE { ?s <urn:ex:num> ?o } LIMIT 3";
        let mut full_json = Vec::new();
        let mut base = match query_execution(
            store.snapshot(),
            select_q,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Select(c) => *c,
            _ => unreachable!(),
        };
        write(
            Source::Select(&mut base),
            WriteOptions::new(Format::Solutions(SolutionsFormat::Json), &RowCount::new()),
            &mut full_json,
        )
        .unwrap();
        let limit = (full_json.len() - 2) as u64;
        let cursor = match query_execution(
            store.snapshot(),
            select_q,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Select(c) => *c,
            _ => unreachable!(),
        };
        let mut writer = CursorWriter::select(
            cursor,
            CursorWriteOptions {
                format: Format::Solutions(SolutionsFormat::Json),
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut slot = Some(Vec::<u8>::new());
        let step = writer.write_until(&mut slot, limit).unwrap();
        assert!(
            matches!(step, WriteStep::Paused),
            "JSON footer crossing limit must return Paused, not Done"
        );
        writer.finish(&mut slot).unwrap();
        assert_eq!(slot.unwrap(), full_json);

        // Graph RdfXml: set limit to (full_len - 5) so closing `</rdf:RDF>` crosses limit.
        let graph_q = "CONSTRUCT { ?s <urn:ex:num> ?o } WHERE { ?s <urn:ex:num> ?o } LIMIT 3";
        let mut full_xml = Vec::new();
        let mut base_g = match query_execution(
            store.snapshot(),
            graph_q,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Graph(c) => *c,
            _ => unreachable!(),
        };
        write(
            Source::Graph(&mut base_g),
            WriteOptions::new(Format::Rdf(RdfFormat::RdfXml), &RowCount::new()),
            &mut full_xml,
        )
        .unwrap();
        let g_limit = (full_xml.len() - 5) as u64;
        let g_cursor = match query_execution(
            store.snapshot(),
            graph_q,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Graph(c) => *c,
            _ => unreachable!(),
        };
        let mut gw = CursorWriter::graph(
            g_cursor,
            CursorWriteOptions {
                format: Format::Rdf(RdfFormat::RdfXml),
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut slot = Some(Vec::<u8>::new());
        let step = gw.write_until(&mut slot, g_limit).unwrap();
        assert!(
            matches!(step, WriteStep::Paused),
            "RdfXml closing tag crossing limit must return Paused"
        );
        gw.finish(&mut slot).unwrap();
        assert_eq!(slot.unwrap(), full_xml);
    }

    #[test]
    fn lazy_init_failure_preserves_cursor_stats_and_plan() {
        let store = sample_store();
        let cursor = match query_execution(
            store.snapshot(),
            "SELECT ?s WHERE { ?s <urn:ex:num> ?o } LIMIT 1",
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Select(c) => *c,
            _ => unreachable!(),
        };
        let mut sw = CursorWriter::select(
            cursor,
            CursorWriteOptions {
                format: Format::Rdf(RdfFormat::NTriples),
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut slot = Some(Vec::<u8>::new());
        let err = sw.write_until(&mut slot, 4096).err().unwrap();
        assert!(matches!(err, Error::Invalid(_)));
        assert_eq!(sw.stats().status, crate::sparql::CursorStatus::Failed);
        assert!(sw.plan_value().is_some());
    }

    #[test]
    fn nested_triple_term_long_prefix_pauses_before_overflow() {
        let store = Store::in_memory(Default::default());
        let pad = "a".repeat((1 << 20) - (8 << 10));
        let mut nested = "\"x\"".to_string();
        for _ in 0..15 {
            nested = format!("<<( <urn:s> <urn:z> {nested} )>>");
        }
        let nt = format!("<urn:s> <urn:w> \"{pad}\" .\n<urn:s> <urn:z> {nested} .\n");
        store
            .load(&[LoadSource::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();

        let threshold = 1u64 << 20;
        let prefixes = vec![("p".repeat(256), "urn:".to_string())];
        let query = "CONSTRUCT { <urn:s> ?p ?o } WHERE { <urn:s> ?p ?o } ORDER BY ?p";
        for format in [
            Format::Rdf(RdfFormat::RdfXml),
            Format::Rdf(RdfFormat::Turtle),
            Format::Rdf(RdfFormat::TriG),
            Format::Rdf(RdfFormat::N3),
        ] {
            let open_graph = || match query_execution(
                store.snapshot(),
                query,
                &QueryOptions::default(),
                &CursorOptions::default(),
                ExecutionMode::Streaming,
            )
            .unwrap()
            {
                QueryExecution::Graph(cursor) => *cursor,
                _ => unreachable!(),
            };
            let mut expected = Vec::new();
            write(
                Source::Graph(&mut open_graph()),
                WriteOptions {
                    prefixes: &prefixes,
                    ..WriteOptions::new(format, &RowCount::new())
                },
                &mut expected,
            )
            .unwrap();
            assert!(
                expected.len() as u64 > threshold,
                "{format:?} expected {} <= {threshold}",
                expected.len()
            );

            let mut writer = CursorWriter::graph(
                open_graph(),
                CursorWriteOptions {
                    format,
                    send: None,
                    prefixes: prefixes.clone(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::new());
            assert!(
                matches!(
                    writer.write_until(&mut slot, threshold).unwrap(),
                    WriteStep::Paused
                ),
                "{format:?} must pause before overflowing on nested triple term"
            );
            if let CursorWriter::Graph(g) = &writer {
                assert_eq!(
                    g.sent, 1,
                    "{format:?} must accept the first triple and pause before the nested triple"
                );
            }
            let prefix_len = slot.as_ref().unwrap().len();
            assert!(
                prefix_len <= threshold as usize,
                "{format:?} buffered {prefix_len} bytes (> {threshold}) before hand-off"
            );
            let output = std::thread::spawn(move || {
                writer.finish(&mut slot).unwrap();
                slot.unwrap()
            })
            .join()
            .unwrap();
            assert_eq!(output, expected, "{format:?} parity");
        }
    }

    #[test]
    fn empty_rdf_xml_pauses_before_exceeding_small_limit() {
        let store = Store::in_memory(Default::default());
        let format = Format::Rdf(RdfFormat::RdfXml);
        let query = "CONSTRUCT { ?s ?p ?o } WHERE { <urn:empty:missing> ?p ?o }";
        let open_graph = || match query_execution(
            store.snapshot(),
            query,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Graph(cursor) => *cursor,
            _ => unreachable!(),
        };
        let mut expected = Vec::new();
        write(
            Source::Graph(&mut open_graph()),
            WriteOptions::new(format, &RowCount::new()),
            &mut expected,
        )
        .unwrap();
        assert_eq!(expected.len(), 157, "locked empty RDF/XML byte count");

        for limit in [140u64, 156] {
            let mut writer = CursorWriter::graph(
                open_graph(),
                CursorWriteOptions {
                    format,
                    send: None,
                    prefixes: Vec::new(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::new());
            assert!(
                matches!(
                    writer.write_until(&mut slot, limit).unwrap(),
                    WriteStep::Paused
                ),
                "empty RDF/XML must pause at limit {limit}"
            );
            let prefix_len = slot.as_ref().unwrap().len();
            assert_eq!(
                prefix_len,
                0,
                "empty RDF/XML at limit {limit} must pause before emitting {expected_len} bytes, buffered {prefix_len}",
                expected_len = expected.len()
            );
            let output = std::thread::spawn(move || {
                writer.finish(&mut slot).unwrap();
                slot.unwrap()
            })
            .join()
            .unwrap();
            assert_eq!(output, expected, "empty RDF/XML parity at limit {limit}");
        }

        // Exact 157-byte limit completes in place.
        let mut writer = CursorWriter::graph(
            open_graph(),
            CursorWriteOptions {
                format,
                send: None,
                prefixes: Vec::new(),
                metadata: None,
                ledger: None,
            },
        );
        let mut slot = Some(Vec::new());
        assert!(
            matches!(
                writer.write_until(&mut slot, 157).unwrap(),
                WriteStep::Done(_)
            ),
            "empty RDF/XML must complete in place at exact 157-byte limit"
        );
        assert_eq!(slot.unwrap(), expected);

        // Untyped non-empty RDF/XML closing `\n\t</rdf:Description>\n</rdf:RDF>` (31 bytes)
        // must pause before finish() when only 30 bytes remain and complete in place at 31.
        let non_empty = Store::in_memory(Default::default());
        let pad = "a".repeat(2048);
        let nt = format!("<urn:s> <urn:ex:a> \"1\" .\n<urn:s> <urn:ex:b> \"{pad}\" .\n");
        non_empty
            .load(&[LoadSource::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let one_q = "CONSTRUCT { <urn:s> ?p ?o } WHERE { <urn:s> ?p ?o } ORDER BY ?p LIMIT 1";
        let two_q = "CONSTRUCT { <urn:s> ?p ?o } WHERE { <urn:s> ?p ?o } ORDER BY ?p";
        let open_q = |q: &str| match query_execution(
            non_empty.snapshot(),
            q,
            &QueryOptions::default(),
            &CursorOptions::default(),
            ExecutionMode::Streaming,
        )
        .unwrap()
        {
            QueryExecution::Graph(cursor) => *cursor,
            _ => unreachable!(),
        };
        let mut full_one = Vec::new();
        write(
            Source::Graph(&mut open_q(one_q)),
            WriteOptions::new(format, &RowCount::new()),
            &mut full_one,
        )
        .unwrap();
        assert!(
            full_one.ends_with(b"\n\t</rdf:Description>\n</rdf:RDF>"),
            "locked untyped RDF/XML closing sequence"
        );
        let prepare_open_untyped = || {
            let mut writer = CursorWriter::graph(
                open_q(two_q),
                CursorWriteOptions {
                    format,
                    send: None,
                    prefixes: Vec::new(),
                    metadata: None,
                    ledger: None,
                },
            );
            let mut slot = Some(Vec::new());
            assert!(
                matches!(
                    writer.write_until(&mut slot, 1024).unwrap(),
                    WriteStep::Paused
                ),
                "fixture must write quad 1 in place and pause before quad 2"
            );
            let written = match &mut writer {
                CursorWriter::Graph(g) => {
                    assert_eq!(g.sent, 1, "first untyped quad must be written in place");
                    assert!(!g.rows_done && !g.finished);
                    let written = sink_progress(&g.state);
                    assert_eq!(
                        written,
                        (full_one.len() - 31) as u64,
                        "written prefix must leave exactly the 31-byte untyped footer"
                    );
                    g.send = Some(1);
                    written
                }
                _ => unreachable!(),
            };
            (writer, slot, written)
        };

        let (mut writer, mut slot, written) = prepare_open_untyped();
        let tight = written + 30;
        assert!(
            matches!(
                writer.write_until(&mut slot, tight).unwrap(),
                WriteStep::Paused
            ),
            "untyped RDF/XML footer must pause at 30 remaining bytes (limit {tight})"
        );
        if let CursorWriter::Graph(g) = &writer {
            assert_eq!(g.sent, 1);
            assert!(g.rows_done, "must reach footer guard after quad 1");
            assert!(
                !g.finished,
                "untyped RDF/XML must pause before finish() with 30 remaining bytes"
            );
            assert_eq!(
                sink_progress(&g.state),
                written,
                "untyped RDF/XML must not emit closing tags before pause"
            );
        }
        let prefix_len = slot.as_ref().unwrap().len();
        assert!(
            prefix_len <= tight as usize,
            "untyped RDF/XML buffered {prefix_len} bytes (> {tight}) before hand-off"
        );
        let output = std::thread::spawn(move || {
            writer.finish(&mut slot).unwrap();
            slot.unwrap()
        })
        .join()
        .unwrap();
        assert_eq!(output, full_one);

        let (mut writer, mut slot, written) = prepare_open_untyped();
        let exact = written + 31;
        assert!(
            matches!(
                writer.write_until(&mut slot, exact).unwrap(),
                WriteStep::Done(_)
            ),
            "untyped RDF/XML footer must complete in place at exact 31 remaining bytes (limit {exact})"
        );
        assert_eq!(slot.unwrap(), full_one);
    }

    #[test]
    fn jena_binary_row_accounting_first_batch_flush_and_paused_byte_limit() {
        let store = Store::in_memory(crate::store::StoreOptions::default());
        let mut nt = String::new();
        for i in 0..40u32 {
            nt.push_str(&format!("<urn:s:{i:02}> <urn:p> \"val{i}\" .\n"));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let q = "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }";

        for jena in [JenaFormat::Thrift, JenaFormat::Protobuf] {
            let fmt = Format::Jena(jena);

            // 1. BrokenPipe on first write must keep RowCount::get() == 0.
            struct BrokenPipe;
            impl Write for BrokenPipe {
                fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "broken pipe",
                    ))
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
            let eager =
                crate::sparql::query(store.snapshot(), q, &QueryOptions::default()).unwrap();
            let count = RowCount::new();
            let mut bp = BrokenPipe;
            let err = super::super::write(
                super::super::Source::Result(&eager),
                super::super::WriteOptions::new(fmt, &count),
                &mut bp,
            )
            .unwrap_err();
            assert!(
                matches!(err, Error::Io(ref e) if e.kind() == std::io::ErrorKind::BrokenPipe),
                "{jena:?}: expected BrokenPipe, got {err:?}"
            );
            assert_eq!(
                count.get(),
                0,
                "{jena:?}: RowCount must stay 0 when first write fails with BrokenPipe"
            );

            // 2. Resumable CursorWriter::graph pauses within a small byte limit on small rows.
            let cursor = match query_execution(
                store.snapshot(),
                q,
                &QueryOptions::default(),
                &CursorOptions {
                    batch_rows: 13,
                    ..Default::default()
                },
                ExecutionMode::Streaming,
            )
            .unwrap()
            {
                QueryExecution::Graph(c) => *c,
                _ => unreachable!(),
            };
            let mut gw = CursorWriter::graph(
                cursor,
                CursorWriteOptions {
                    format: fmt,
                    send: None,
                    prefixes: Vec::new(),
                    metadata: None,
                    ledger: None,
                },
            );
            let limit = 512u64;
            let mut slot = Some(Vec::<u8>::new());
            let step = gw.write_until(&mut slot, limit).unwrap();
            assert!(
                matches!(step, WriteStep::Paused),
                "{jena:?}: expected WriteStep::Paused at {limit} bytes"
            );
            let paused_len = slot.as_ref().unwrap().len();
            assert!(
                paused_len <= limit as usize,
                "{jena:?}: paused slot must be <= {limit}, got {paused_len}"
            );
            if let CursorWriter::Graph(g) = &gw {
                let progress = sink_progress(&g.state);
                assert!(
                    progress > 0 && progress <= limit,
                    "{jena:?}: sink_progress must be in 1..={limit}, got {progress}"
                );
                assert!(
                    g.sent > 0 && g.sent < 40,
                    "{jena:?}: expected partial row emission before pause, got {}",
                    g.sent
                );
            }
            gw.finish(&mut slot).unwrap();
            let full = slot.unwrap();
            let mut decoded = Vec::new();
            let decoded_count =
                crate::jena_formats::transcode(jena, &full[..], true, &mut decoded).unwrap();
            assert_eq!(decoded_count, 40, "{jena:?}: roundtrip count mismatch");

            // 3. 13-row first-batch flush must emit non-zero bytes immediately on first flush.
            struct FlushObserver {
                bytes: Vec<u8>,
                first_flush_bytes: Option<usize>,
            }
            impl Write for FlushObserver {
                fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                    self.bytes.extend_from_slice(buf);
                    Ok(buf.len())
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    if self.first_flush_bytes.is_none() {
                        self.first_flush_bytes = Some(self.bytes.len());
                    }
                    Ok(())
                }
            }
            let mut cursor = crate::sparql::graph_cursor(
                store.snapshot(),
                q,
                &QueryOptions::default(),
                &CursorOptions {
                    batch_rows: 13,
                    ..Default::default()
                },
            )
            .unwrap();
            let mut obs = FlushObserver {
                bytes: Vec::new(),
                first_flush_bytes: None,
            };
            let count = RowCount::new();
            super::super::write(
                super::super::Source::Graph(&mut cursor),
                super::super::WriteOptions::new(fmt, &count),
                &mut obs,
            )
            .unwrap();
            assert_eq!(count.get(), 40);
            let first = obs
                .first_flush_bytes
                .expect("first-batch flush must be called");
            assert!(
                first > 0 && first < obs.bytes.len(),
                "{jena:?}: first-batch flush emitted {first} of {} bytes (expected non-zero partial)",
                obs.bytes.len()
            );
        }
    }
}
