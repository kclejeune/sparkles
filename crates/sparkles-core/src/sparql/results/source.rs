//! The sources that the result writers write from, an eager result or a cursor.
//!
//! A source drives and the writer is a visitor, since both of the eager answer's and the
//! cursor's decoding strategies own a scope around the writing: the cursor decodes its
//! next batch on the pool while the current one is written, and a large eager answer
//! decodes its next chunk on a scoped thread. A source hands the writer one batch of rows
//! at a time, and each row is decoded into the batch's buffer when the writer asks for it.
//! Every source keeps its own checks, its own memory accounting and its own trailer, so
//! that each writes the bytes it wrote before the writers were shared.

use super::cache::{CachedSpan, FormatCache};
use super::encode::{WireFormat, is_inline_direct_id};
use super::{
    Cells, ChunkFailure, ChunkWireRow, DECODE_ROWS, NativeJsonMetadata, NativeMemory, NativeMeta,
    RowCharge, RowOut, WireDecoded, json, output, prefetch_answer,
};
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::sparql::ctx::Ctx;
use crate::sparql::output::OwnedRow;
use crate::sparql::{CursorStats, QueryKind, QueryResult};
use oxrdf::Term;
use serde::Serialize;
use std::borrow::Cow;
use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

/// One bound cell of a row resolved against a per-format cache: a pre-escaped slice
/// already in the cache, pre-formatted wire bytes from a chunk wire arena, a checked raw
/// vocabulary key slice, an inline literal/blank-node ID, or a decoded `Term` fallback.
pub(super) enum CellView<'r> {
    Cached(CachedSpan),
    Wire { id: Id, bytes: &'r [u8] },
    WireDirect(&'r [u8]),
    RawKey { id: Id, key: &'r [u8] },
    Inline(Id),
    Term { id: Id, term: Cow<'r, Term> },
}

/// One bound cell stored inside a reusable row buffer (`ScratchRow` or `CursorRows`),
/// referencing raw vocabulary keys by offset into the row's flat `raw_keys` byte buffer.
pub(super) enum ScratchCell<'r> {
    Cached(CachedSpan),
    Wire(&'r [u8]),
    RawKey { id: Id, start: u32, len: u32 },
    Inline(Id),
    Term { id: Id, term: Cow<'r, Term> },
}

impl<'r> ScratchCell<'r> {
    #[inline]
    pub(super) fn as_cell_view<'a>(&'a self, raw_keys: &'a [u8]) -> CellView<'a> {
        match self {
            ScratchCell::Cached(span) => CellView::Cached(*span),
            ScratchCell::Wire(bytes) => CellView::WireDirect(bytes),
            ScratchCell::RawKey { id, start, len } => {
                let s = *start as usize;
                let e = s + *len as usize;
                CellView::RawKey {
                    id: *id,
                    key: &raw_keys[s..e],
                }
            }
            ScratchCell::Inline(id) => CellView::Inline(*id),
            ScratchCell::Term { id, term } => CellView::Term {
                id: *id,
                term: Cow::Borrowed(term.as_ref()),
            },
        }
    }
}

/// One decoded row: every cell of the row in column order, only its bound cells with
/// their columns, bound cells resolved against a per-format cache, or scratch cells
/// backed by a reusable raw-key byte buffer.
pub(super) enum RowView<'r> {
    Dense(&'r [Option<Term>]),
    #[cfg(test)]
    Sparse(&'r [(usize, Cow<'r, Term>)]),
    Cells(&'r [(usize, CellView<'r>)]),
    ScratchCells {
        cells: &'r [(usize, ScratchCell<'r>)],
        raw_keys: &'r [u8],
    },
}

/// A batch of rows, decoded one at a time into the batch's buffer. A row's view lives
/// until the next call.
pub(super) trait RowBatch {
    fn len(&self) -> usize;
    fn row(&mut self, i: usize) -> Result<RowView<'_>>;
    fn row_cached(&mut self, i: usize, cache: &FormatCache<'_>) -> Result<RowView<'_>>;
    /// Row `i` rendered whole in the writer's wire format, when the source rendered it
    /// ahead of the writer. The bytes are what the writer's encoder writes for the row.
    #[inline]
    fn rendered(&mut self, _i: usize) -> Result<Option<&[u8]>> {
        Ok(None)
    }
    /// Whether the batch still holds rows rendered ahead of the writer.
    #[inline]
    fn has_rendered(&self) -> bool {
        false
    }
    /// Drop the rows rendered ahead of the writer and give their memory back, so that a
    /// mandatory allocation of the writer that the budget refused can be retried. The
    /// rest of the batch's rows are written from their cells. Returns whether any were
    /// held.
    #[inline]
    fn release_rendered(&mut self) -> bool {
        false
    }
}

/// The writer's side of [`SolutionSource::drive`]: it writes each batch the source hands
/// it. A source calls it with its own batch type, so that the row loop is compiled for
/// each source with no dynamic call per row.
pub(super) trait BatchVisitor {
    fn batch<B: RowBatch>(&mut self, batch: &mut B) -> Result<()>;

    /// Release any optional format cache charge when the source hits a memory budget
    /// error between chunks or batches, returning `true` if any charged bytes were freed.
    fn release_optional_cache(&mut self) -> bool {
        false
    }

    /// The active wire format when this visitor formats rows directly for TSV, CSV, JSON,
    /// or XML, enabling sorted-ID parallel wire batch decoding on streaming cursors.
    fn wire_format(&self) -> Option<WireFormat> {
        None
    }
}

#[inline]
fn is_memory_budget(error: &Error) -> bool {
    crate::sparql::ctx::is_memory_refusal(error)
}

/// The solutions of a SELECT or the boolean of an ASK, with the checks, the accounting
/// and the native trailer of the source they come from.
pub(super) trait SolutionSource {
    /// The writer flushes its output after the first batch, so that a writer which
    /// commits a response on a flush sends the first rows while the source computes the
    /// next batch.
    const FLUSH_FIRST: bool;
    fn variables(&self) -> &[String];
    /// The context that the output buffer is charged to.
    fn ctx(&self) -> Arc<Ctx>;
    /// The check before the first byte.
    fn start(&mut self) -> Result<()>;
    /// The boolean of an ASK result.
    fn boolean(&self) -> Option<bool>;
    /// Known upper bound on rows to emit when available, so 0/1-row answers can skip
    /// initializing the per-format serialization cache.
    fn known_rows(&self, _send: Option<usize>) -> Option<usize> {
        None
    }
    /// Hand the rows, `send` at most, to `visitor` one batch at a time, with the checks
    /// after the last.
    fn drive<V: BatchVisitor>(&mut self, send: Option<usize>, visitor: &mut V) -> Result<()>;
    /// Execution time already spent when the writer starts.
    fn exec_ms(&self) -> f64;
    /// The native document's `meta` member and its closing brace, after `sent` rows of a
    /// SELECT, or after an ASK's boolean when `sent` is `None`.
    fn native_trailer(
        &mut self,
        out: &mut RowOut<'_>,
        sent: Option<u64>,
        send: Option<usize>,
        metadata: Option<NativeJsonMetadata<'_>>,
        started: Instant,
        initial_exec: f64,
    ) -> Result<()>;
    /// The cursor's statistics after a whole output.
    fn stats(&self) -> Option<CursorStats>;
    /// The output failed with `error`.
    fn fail_output(&mut self, error: &Error);
}

/// An eager result, written in the way its [`EagerMode`] names.
pub(super) struct EagerSolutions<'r> {
    pub(super) r: &'r QueryResult,
    pub(super) mode: EagerMode,
}

/// How an eager answer's rows are decoded for its writer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum EagerMode {
    /// The SPARQL formats. An answer of one chunk is decoded row by row into one
    /// scratch row after a vocabulary prefetch, and a larger answer a chunk of rows at
    /// a time, the next chunk on a scoped thread, formatting base-vocabulary keys
    /// directly into a flat wire arena for the active format.
    Chunks(WireFormat),
    /// Native JSON. Every row is decoded into one scratch row after the prefetch.
    Scratch,
    /// SPARQL Results Thrift. Every row is decoded into one scratch row with no
    /// prefetch, and each row checks the query's controls before and after its decode,
    /// as the server's own row loop did.
    Rows,
}

/// Every row of an eager answer decoded into one scratch row. `CONTROLS` checks the
/// query's cancellation and deadline before and after each row's decode.
struct ScratchRows<'r, const CONTROLS: bool> {
    row: output::ScratchRow<'r>,
    r: &'r QueryResult,
    n: usize,
}

impl<const CONTROLS: bool> RowBatch for ScratchRows<'_, CONTROLS> {
    fn len(&self) -> usize {
        self.n
    }

    #[inline]
    fn row(&mut self, i: usize) -> Result<RowView<'_>> {
        let ctx = &self.r.inner.ctx;
        if CONTROLS {
            // a recorded memory refusal is checked first, so the earlier error wins
            ctx.check()?;
        }
        let terms = self.row.load(i)?;
        if CONTROLS {
            // and again after the decode, so a stop during the last row's decode fails
            // the answer, as the owned row decoder does
            ctx.check()?;
        }
        Ok(RowView::Dense(terms))
    }

    #[inline]
    fn row_cached(&mut self, i: usize, cache: &FormatCache<'_>) -> Result<RowView<'_>> {
        let ctx = &self.r.inner.ctx;
        if CONTROLS || i.is_multiple_of(1024) {
            ctx.check()?;
        }
        let view = self.row.load_cached(i, cache)?;
        if CONTROLS {
            ctx.check()?;
        }
        Ok(view)
    }
}

/// One chunk of a large eager answer backed by a flat [`WireDecoded`] arena. A row's
/// error is kept as the chunk's failure, and the scoped prefetch thread's failure stops
/// the chunk at its next row.
struct ChunkWireRows<'a> {
    r: &'a QueryResult,
    d: &'a WireDecoded,
    failure: &'a ChunkFailure,
    start: usize,
    end: usize,
    /// the chunk's rows rendered whole, until the writer gives their memory back
    rendered: Option<super::rendered::RenderedRows>,
    /// the row last handed out, whose slots the next row reuses
    current: ChunkWireRow<'a>,
    /// the index of the row last asked for
    at: usize,
    /// the error came from decoding a row or from the prefetch thread, not the writer
    row_failed: bool,
}

impl RowBatch for ChunkWireRows<'_> {
    fn len(&self) -> usize {
        self.end - self.start
    }

    fn row(&mut self, i: usize) -> Result<RowView<'_>> {
        let disabled = FormatCache::disabled();
        self.row_cached(i, &disabled)
    }

    #[inline]
    fn rendered(&mut self, i: usize) -> Result<Option<&[u8]>> {
        let Some(rendered) = &self.rendered else {
            return Ok(None);
        };
        if rendered.row(i).is_none() {
            return Ok(None);
        }
        let index = self.start + i;
        self.at = index;
        if self.failure.failed() {
            self.row_failed = true;
            // the prefetch thread's error is the one recorded, and this one is dropped
            return Err(Error::invalid("query output prefetch failed"));
        }
        // a row decoded from its cells before may own a large term: it goes before this
        // row is written, keeping its slots
        if self.current.holds()
            && let Err(error) = self.current.clear()
        {
            self.row_failed = true;
            return Err(error);
        }
        let ctx = &self.r.inner.ctx;
        let checked = if i.is_multiple_of(super::CHUNK_ROW_CHECK) {
            ctx.check()
        } else {
            ctx.check_memory_failure()
        };
        if let Err(error) = checked {
            self.row_failed = true;
            return Err(error);
        }
        self.row_failed = false;
        Ok(self.rendered.as_ref().and_then(|r| r.row(i)))
    }

    #[inline]
    fn has_rendered(&self) -> bool {
        self.rendered.is_some()
    }

    fn release_rendered(&mut self) -> bool {
        self.rendered.take().is_some()
    }

    fn row_cached(&mut self, i: usize, cache: &FormatCache<'_>) -> Result<RowView<'_>> {
        let index = self.start + i;
        self.at = index;
        if self.failure.failed() {
            self.row_failed = true;
            // the prefetch thread's error is the one recorded, and this one is dropped
            return Err(Error::invalid("query output prefetch failed"));
        }
        match self.current.decode(self.r, self.d, index, i, cache) {
            Ok(()) => {
                self.row_failed = false;
                Ok(RowView::Cells(&self.current.cells))
            }
            Err(error) => {
                self.row_failed = true;
                Err(error)
            }
        }
    }
}

impl EagerSolutions<'_> {
    /// Write the first `n` rows decoded row by row into one scratch row, which keeps the
    /// working set of a small answer small (see `WIRE_CHUNK_MIN_ROWS`). Even a small
    /// answer's terms lie on scattered vocabulary pages, so the decode overlaps those
    /// cold reads.
    fn scratch_rows<V: BatchVisitor>(&self, n: usize, visitor: &mut V) -> Result<()> {
        let r = self.r;
        let ahead = n.min(DECODE_ROWS);
        if ahead >= 2 && crate::index::io_hints() {
            prefetch_answer(r, ahead)?;
        }
        let is_wire = matches!(self.mode, EagerMode::Chunks(_));
        if is_wire {
            r.inner.ctx.check()?;
        }
        let row = if is_wire {
            output::ScratchRow::new_cached(r)?
        } else {
            output::ScratchRow::new(r)?
        };
        let mut rows = ScratchRows::<false> { row, r, n };
        visitor.batch(&mut rows)?;
        drop(rows);
        if is_wire {
            r.inner.ctx.check()
        } else {
            r.inner.ctx.check_memory_failure()
        }
    }
}

impl SolutionSource for EagerSolutions<'_> {
    const FLUSH_FIRST: bool = false;

    fn variables(&self) -> &[String] {
        self.r.variables()
    }

    fn ctx(&self) -> Arc<Ctx> {
        self.r.inner.ctx.clone()
    }

    fn start(&mut self) -> Result<()> {
        self.r.inner.ctx.check_memory_failure()
    }

    fn boolean(&self) -> Option<bool> {
        (self.r.kind == QueryKind::Ask).then_some(self.r.boolean)
    }

    fn known_rows(&self, send: Option<usize>) -> Option<usize> {
        Some(send.map_or(self.r.inner.table.len(), |s| {
            s.min(self.r.inner.table.len())
        }))
    }

    fn drive<V: BatchVisitor>(&mut self, send: Option<usize>, visitor: &mut V) -> Result<()> {
        let r = self.r;
        let n = send.map_or(r.inner.table.len(), |s| s.min(r.inner.table.len()));
        if self.mode == EagerMode::Rows {
            let mut rows = ScratchRows::<true> {
                row: output::ScratchRow::new(r)?,
                r,
                n,
            };
            visitor.batch(&mut rows)?;
            drop(rows);
            return r.inner.ctx.check_memory_failure();
        }
        if self.mode == EagerMode::Scratch || n < super::WIRE_CHUNK_MIN_ROWS {
            return self.scratch_rows(n, visitor);
        }
        let EagerMode::Chunks(wire_fmt) = self.mode else {
            unreachable!("non-chunk eager modes returned above");
        };
        let chunk = |start: usize| start..n.min(start + DECODE_ROWS);
        // Scope and one live prefetch packet have fixed runtime headers. Stacks are
        // process runtime memory, as documented by depth::with_stack, not heap DTOs.
        let scope_header = r.inner.ctx.charge(4096)?;
        // This guard must outlive the scope closure: caller unwinding drops that
        // closure's locals before scope automatically joins its real workers.
        let mut packet = None;
        let failure = ChunkFailure::default();
        // An answer of one chunk took the row-by-row decode before chunks served answers
        // this small, and its chunk's tables are an optimization: when the budget refuses
        // them before a row is written, the answer is written row by row after all.
        let optional = n <= DECODE_ROWS;
        let chunked = std::thread::scope(|sc| -> Result<bool> {
            #[cfg(test)]
            let _unwind_observer = super::ChunkCallerUnwindTrace(&r.inner.ctx);
            let mut cells = match Cells::try_new(r, chunk(0), true) {
                Ok(cells) => Some(cells),
                Err(error) if optional && is_memory_budget(&error) => return Ok(false),
                Err(error) => return Err(error),
            };
            let mut start = 0;
            while start < n {
                let end = n.min(start + DECODE_ROWS);
                let next_cells = cells.take().expect("owned next chunk");
                let mut d = match WireDecoded::try_new(r, next_cells, wire_fmt) {
                    Ok(d) => d,
                    Err(error) if is_memory_budget(&error) && visitor.release_optional_cache() => {
                        let retried = Cells::try_new(r, chunk(start), true)
                            .and_then(|cells| WireDecoded::try_new(r, cells, wire_fmt));
                        match retried {
                            Ok(d) => d,
                            Err(error) if optional && is_memory_budget(&error) => {
                                return Ok(false);
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Err(error) if optional && is_memory_budget(&error) => return Ok(false),
                    Err(error) => return Err(error),
                };
                packet = if end < n {
                    Some(r.inner.ctx.charge(4096)?)
                } else {
                    None
                };
                // the slots of the chunk's rows, reserved before the next chunk is read
                let current = match ChunkWireRow::new(r) {
                    Ok(current) => current,
                    Err(error) if optional && is_memory_budget(&error) => {
                        drop(packet.take());
                        return Ok(false);
                    }
                    Err(error) => return Err(error),
                };
                let rendered = d.take_rendered();
                let failure_ref = &failure;
                let next = (end < n).then(|| {
                    sc.spawn(move || {
                        #[cfg(test)]
                        let _trace = super::ChunkWorkerTrace {
                            ctx: &r.inner.ctx,
                            stage: "prefetch-end",
                            count: end,
                        };
                        #[cfg(test)]
                        r.inner.ctx.chunk_event("prefetch-start", end);
                        #[cfg(test)]
                        {
                            use crate::algo::memory::probe;
                            probe::at(probe::Point::Allocation("chunk-prefetch-worker", end));
                            if probe::fails("chunk-prefetch-worker") {
                                panic!("injected chunk prefetch worker panic");
                            }
                        }
                        match Cells::try_new(r, chunk(end), true) {
                            Ok(cells) => Some(cells),
                            Err(error) => {
                                failure_ref.record(error);
                                None
                            }
                        }
                    })
                });
                let mut rows = ChunkWireRows {
                    r,
                    d: &d,
                    failure: &failure,
                    start,
                    end,
                    rendered,
                    current,
                    at: start,
                    row_failed: false,
                };
                let written = visitor.batch(&mut rows);
                let (_at, row_failed) = (rows.at, rows.row_failed);
                // the last row's terms and credit go before the join
                drop(rows);
                let written_ok = written.is_ok();
                if let Err(error) = written {
                    // the first failure wins, so a row's own error, or the prefetch
                    // thread's, is kept over the one the writer returned for it
                    failure.record(error);
                    #[cfg(test)]
                    if !row_failed {
                        r.inner.ctx.chunk_event("io-failure-recorded", _at);
                    }
                    let _ = row_failed;
                }
                let completed = next.and_then(|handle| match handle.join() {
                    Ok(cells) => cells,
                    Err(panic) => {
                        tracing::warn!(target: "sparkles::sparql::results", "query output prefetch worker panicked");
                        failure.record(Error::invalid("query output prefetch worker panicked"));
                        // Do not destroy an arbitrary panic payload under a failure lock.
                        drop(panic);
                        None
                    }
                });
                drop(packet.take());
                if let Some(error) = failure.take() {
                    if written_ok
                        && end < n
                        && is_memory_budget(&error)
                        && visitor.release_optional_cache()
                    {
                        drop(d);
                        cells = Some(Cells::try_new(r, chunk(end), true)?);
                        start = end;
                        continue;
                    }
                    return Err(error);
                }
                if end < n {
                    cells = Some(
                        completed
                            .ok_or_else(|| Error::invalid("missing completed prefetch chunk"))?,
                    );
                }
                start = end;
            }
            r.inner.ctx.check()?;
            Ok(true)
        })?;
        drop(scope_header);
        if !chunked {
            return self.scratch_rows(n, visitor);
        }
        Ok(())
    }

    fn exec_ms(&self) -> f64 {
        0.0
    }

    fn native_trailer(
        &mut self,
        out: &mut RowOut<'_>,
        _sent: Option<u64>,
        send: Option<usize>,
        metadata: Option<NativeJsonMetadata<'_>>,
        started: Instant,
        _initial_exec: f64,
    ) -> Result<()> {
        eager_native_trailer(self.r, out, send, metadata, started)
    }

    fn stats(&self) -> Option<CursorStats> {
        None
    }

    fn fail_output(&mut self, _error: &Error) {}
}

/// The `meta` member of an eager result's native document and its closing brace.
fn eager_native_trailer(
    r: &QueryResult,
    out: &mut RowOut<'_>,
    send: Option<usize>,
    metadata: Option<NativeJsonMetadata<'_>>,
    started: Instant,
) -> Result<()> {
    // what `send` selects, which is what a whole output holds
    let n = send.map_or(r.len(), |s| s.min(r.len()));
    r.inner.ctx.check_memory_failure()?;
    let mut timing = r.timing.clone();
    if metadata.is_some() {
        timing.serialize_ms = started.elapsed().as_secs_f64() * 1000.0;
        timing.total_ms += timing.serialize_ms;
    }
    out.write_all(b",\"meta\":")?;
    json(
        out,
        &NativeMeta {
            total_rows: r.len(),
            sent_rows: n,
            timing: &timing,
            plan: &r.inner.plan,
            memory: NativeMemory {
                peak_bytes: r.mem_peak_bytes,
                granted_bytes: r.inner.ctx.grant().map(|g| g.peak()),
            },
            rows_produced: r.rows_produced,
            commit: metadata.as_ref().map(|m| m.commit),
            dataset_id: metadata.as_ref().map(|m| m.dataset_id),
            io: metadata.as_ref().and_then(|m| m.io).map(|p| p.report()),
            read_receipt: metadata
                .as_ref()
                .and_then(|m| m.settled_receipt(r.cut_at(n), r.is_partial())),
        },
    )?;
    out.write_all(b"}")?;
    Ok(())
}

/// A SELECT cursor. Its batches come from [`crate::sparql::QueryCursor::for_each_decoded`],
/// with the batch's base-vocabulary terms decoded once and the other cells decoded for
/// the row under the writer's [`RowCharge`].
pub(super) struct CursorSolutions<'c, 'row> {
    pub(super) cursor: &'c mut crate::sparql::QueryCursor,
    pub(super) prefix: Option<Prefix<'c, 'row>>,
}

/// The consumer has already pulled these rows. They count toward the output
/// ledger, but the cursor has already counted their batch in its statistics.
pub(super) struct Prefix<'a, 'row> {
    pub(super) pending: usize,
    pub(super) ahead: &'a mut dyn ExactSizeIterator<Item = OwnedRow>,
    pub(super) get: &'a dyn Fn(usize) -> Result<&'row [Option<Term>]>,
    pub(super) batch: Option<(crate::sparql::QueryBatch, usize)>,
}

struct PrefixRows<'a, 'p, 'row> {
    prefix: Prefix<'p, 'row>,
    cursor: &'a crate::sparql::QueryCursor,
    len: usize,
    batch_from: usize,
    current: Option<(usize, OwnedRow)>,
}

impl RowBatch for PrefixRows<'_, '_, '_> {
    fn len(&self) -> usize {
        self.len
    }

    fn row(&mut self, i: usize) -> Result<RowView<'_>> {
        self.cursor.check()?;
        let values = if i < self.prefix.pending {
            (self.prefix.get)(i)?
        } else {
            // The encoder retries the same row on memory pressure. Release
            // its charge only when moving to the next row.
            if self.current.as_ref().is_none_or(|(index, _)| *index != i) {
                self.current = None;
                let row = if i < self.batch_from {
                    self.prefix
                        .ahead
                        .next()
                        .ok_or_else(|| Error::invalid("missing read-ahead row"))?
                } else {
                    let (batch, start) = self.prefix.batch.as_ref().expect("remaining batch");
                    batch.row(start + (i - self.batch_from))?
                };
                self.current = Some((i, row));
            }
            self.current.as_ref().unwrap().1.values()
        };
        if values.len() != self.cursor.variables().len() {
            return Err(Error::invalid("cursor row has the wrong width"));
        }
        Ok(RowView::Dense(values))
    }

    fn row_cached(&mut self, i: usize, _: &FormatCache<'_>) -> Result<RowView<'_>> {
        self.row(i)
    }
}

pub(super) struct CursorRows<'b> {
    // Rust drops fields in declaration order: the row's owned fallbacks and key buffers
    // go before the reservation of their slots.
    cells: Vec<(usize, ScratchCell<'b>)>,
    raw_keys: Vec<u8>,
    key: Vec<u8>,
    key_reserved: u64,
    vocab_ctx: Option<Arc<Ctx>>,
    _row_storage: crate::sparql::ctx::OwnedCharge,
    cursor: &'b crate::sparql::QueryCursor,
    batch: &'b crate::sparql::QueryBatch,
    decoded: Option<&'b crate::sparql::cursor::DecodedBatch<'b>>,
    wire: Option<&'b crate::sparql::cursor::WireDecodedBatch<'b>>,
    /// the batch's rows rendered whole, until the writer gives their memory back
    rendered: Option<super::rendered::RenderedRows>,
    charge: &'b mut RowCharge,
    len: usize,
}

impl<'b> CursorRows<'b> {
    pub(super) fn new(
        cursor: &'b crate::sparql::QueryCursor,
        batch: &'b crate::sparql::QueryBatch,
        decoded: Option<&'b crate::sparql::cursor::DecodedBatch<'b>>,
        charge: &'b mut RowCharge,
        len: usize,
    ) -> Result<Self> {
        Self::new_with_wire(cursor, batch, decoded, None, None, charge, len)
    }

    /// The rows of `batch` from its wire bytes, and from `rendered`, the rows that
    /// [`crate::sparql::cursor::WireDecodedBatch::take_rendered`] took from it, when the
    /// writer writes rendered rows.
    pub(super) fn new_wire(
        cursor: &'b crate::sparql::QueryCursor,
        batch: &'b crate::sparql::QueryBatch,
        wire: Option<&'b crate::sparql::cursor::WireDecodedBatch<'b>>,
        rendered: Option<super::rendered::RenderedRows>,
        charge: &'b mut RowCharge,
        len: usize,
    ) -> Result<Self> {
        Self::new_with_wire(cursor, batch, None, wire, rendered, charge, len)
    }

    fn new_with_wire(
        cursor: &'b crate::sparql::QueryCursor,
        batch: &'b crate::sparql::QueryBatch,
        decoded: Option<&'b crate::sparql::cursor::DecodedBatch<'b>>,
        wire: Option<&'b crate::sparql::cursor::WireDecodedBatch<'b>>,
        rendered: Option<super::rendered::RenderedRows>,
        charge: &'b mut RowCharge,
        len: usize,
    ) -> Result<Self> {
        let row_storage = cursor.charge(
            batch.width() as u64 * std::mem::size_of::<(usize, ScratchCell<'_>)>() as u64 + 128,
        )?;
        let vocab_ctx = (decoded.is_none() && wire.is_none()).then(|| cursor.output_ctx());
        Ok(Self {
            cells: Vec::with_capacity(batch.width()),
            raw_keys: Vec::new(),
            key: Vec::new(),
            key_reserved: 0,
            vocab_ctx,
            _row_storage: row_storage,
            cursor,
            batch,
            decoded,
            wire,
            rendered,
            charge,
            len,
        })
    }
}

impl RowBatch for CursorRows<'_> {
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn rendered(&mut self, i: usize) -> Result<Option<&[u8]>> {
        if self.rendered.as_ref().and_then(|r| r.row(i)).is_none() {
            return Ok(None);
        }
        if i.is_multiple_of(1024) {
            self.cursor.check()?;
        }
        // a row written from its cells before may own a large term: it goes before this
        // row is written, keeping the slots' capacity
        if !self.cells.is_empty() {
            self.cells.clear();
            self.raw_keys.clear();
        }
        Ok(self.rendered.as_ref().and_then(|r| r.row(i)))
    }

    #[inline]
    fn has_rendered(&self) -> bool {
        self.rendered.is_some()
    }

    fn release_rendered(&mut self) -> bool {
        self.rendered.take().is_some()
    }

    fn row(&mut self, i: usize) -> Result<RowView<'_>> {
        if i.is_multiple_of(1024) {
            self.cursor.check()?;
        }
        // release the last row's owned fallbacks, keeping the slots' capacity
        self.cells.clear();
        self.raw_keys.clear();
        self.charge.start_row();
        if let Some(d) = self.decoded {
            self.charge.cover(self.cursor, d.row_bytes(i)?)?;
        }
        for col in 0..self.batch.width() {
            let id = self.batch.id(i, col);
            if id.is_undef() {
                continue;
            }
            if let Some(term) = self
                .charge
                .term(self.cursor, self.batch, self.decoded, i, col)?
            {
                self.cells.push((col, ScratchCell::Term { id, term }));
            }
        }
        Ok(RowView::ScratchCells {
            cells: &self.cells,
            raw_keys: &self.raw_keys,
        })
    }

    fn row_cached(&mut self, i: usize, cache: &FormatCache<'_>) -> Result<RowView<'_>> {
        if i.is_multiple_of(1024) {
            self.cursor.check()?;
        }
        // release the last row's owned fallbacks, keeping the slots' capacity
        self.cells.clear();
        self.raw_keys.clear();
        self.charge.start_row();
        let retained_keys = self
            .key_reserved
            .saturating_add(self.raw_keys.capacity() as u64);
        if retained_keys > 0 {
            self.charge.cover(self.cursor, retained_keys)?;
        }
        for col in 0..self.batch.width() {
            let id = self.batch.id(i, col);
            if id.is_undef() {
                continue;
            }
            if let Some(w) = self.wire
                && let Some(cell) = w.cell(i, col)
            {
                match cell {
                    crate::sparql::cursor::WireCell::Wire(bytes) => {
                        self.cells.push((col, ScratchCell::Wire(bytes)));
                    }
                    crate::sparql::cursor::WireCell::Term(term) => {
                        if let Some(span) = cache.get_span(id) {
                            self.cells.push((col, ScratchCell::Cached(span)));
                        } else {
                            self.cells.push((
                                col,
                                ScratchCell::Term {
                                    id,
                                    term: Cow::Borrowed(term),
                                },
                            ));
                        }
                    }
                }
                continue;
            }
            if let Some(span) = cache.get_span(id) {
                self.cells.push((col, ScratchCell::Cached(span)));
                continue;
            }
            if is_inline_direct_id(id) {
                self.cells.push((col, ScratchCell::Inline(id)));
                continue;
            }
            if self.decoded.is_none()
                && self.wire.is_none()
                && id.tag() == Tag::Vocab
                && let Some(ctx) = self.vocab_ctx.as_ref()
            {
                let mut pushed_raw = false;
                let mut missing = false;
                loop {
                    let mut key_need = self.key_reserved;
                    let mut grow_needed: Option<usize> = None;
                    let found = ctx.snap.generation.vocab.get_with_checked_in(
                        ctx.snap.generation.vocab.rank_or_end(id).0,
                        &mut self.key,
                        |need| -> Result<()> {
                            let k = (need as u64).saturating_mul(2);
                            if k > key_need {
                                self.charge.cover(self.cursor, k - key_need)?;
                                key_need = k;
                            }
                            Ok(())
                        },
                        |key_bytes| {
                            if crate::id::TextKey::parse(key_bytes).is_some()
                                && let Ok(start) = u32::try_from(self.raw_keys.len())
                                && let Ok(len) = u32::try_from(key_bytes.len())
                            {
                                let needed = self.raw_keys.len().saturating_add(key_bytes.len());
                                if needed > self.raw_keys.capacity() {
                                    grow_needed = Some(needed);
                                } else {
                                    self.raw_keys.extend_from_slice(key_bytes);
                                    self.cells
                                        .push((col, ScratchCell::RawKey { id, start, len }));
                                    pushed_raw = true;
                                }
                            }
                        },
                    )?;
                    self.key_reserved = key_need;
                    if found.is_none() {
                        missing = true;
                        break;
                    }
                    if let Some(needed) = grow_needed {
                        let next_cap = needed
                            .max(self.raw_keys.capacity().saturating_mul(2))
                            .max(256);
                        self.charge.cover(self.cursor, next_cap as u64)?;
                        self.raw_keys
                            .try_reserve_exact(next_cap - self.raw_keys.len())
                            .map_err(|_| Error::invalid("cursor key buffer allocation failed"))?;
                        continue;
                    }
                    break;
                }
                if pushed_raw || missing {
                    continue;
                }
            }
            let term = match self.decoded {
                Some(d) => match d.cached(i, col) {
                    Some(term) => Some(Cow::Borrowed(term)),
                    None => {
                        self.charge
                            .cover(self.cursor, self.batch.cell_bytes(i, col)?)?;
                        self.batch.reserved_term(i, col)?.map(Cow::Owned)
                    }
                },
                None => self
                    .batch
                    .covered_term(i, col, |bytes| self.charge.cover(self.cursor, bytes))?
                    .map(Cow::Owned),
            };
            if let Some(term) = term {
                self.cells.push((col, ScratchCell::Term { id, term }));
            }
        }
        Ok(RowView::ScratchCells {
            cells: &self.cells,
            raw_keys: &self.raw_keys,
        })
    }
}

impl SolutionSource for CursorSolutions<'_, '_> {
    const FLUSH_FIRST: bool = true;

    fn variables(&self) -> &[String] {
        self.cursor.variables()
    }

    fn ctx(&self) -> Arc<Ctx> {
        self.cursor.output_ctx()
    }

    fn start(&mut self) -> Result<()> {
        self.cursor.check()
    }

    fn boolean(&self) -> Option<bool> {
        None
    }

    fn known_rows(&self, send: Option<usize>) -> Option<usize> {
        send.filter(|&s| s <= 1)
    }

    fn drive<V: BatchVisitor>(&mut self, send: Option<usize>, visitor: &mut V) -> Result<()> {
        if let Some(prefix) = self.prefix.take() {
            debug_assert!(send.is_none());
            let batch_from = prefix
                .pending
                .checked_add(prefix.ahead.len())
                .ok_or_else(|| Error::invalid("too many pending cursor rows"))?;
            let mut len = batch_from;
            if let Some((batch, start)) = &prefix.batch {
                len = batch
                    .len()
                    .checked_sub(*start)
                    .and_then(|remaining| len.checked_add(remaining))
                    .ok_or_else(|| Error::invalid("invalid cursor suffix range"))?;
            }
            if len != 0 {
                visitor.batch(&mut PrefixRows {
                    prefix,
                    cursor: self.cursor,
                    len,
                    batch_from,
                    current: None,
                })?;
            }
        }
        let mut left = send.unwrap_or(usize::MAX);
        let mut row_charge = RowCharge::default();
        let remaining = if let Some(fmt) = visitor.wire_format() {
            self.cursor
                .for_each_wire_decoded(send, fmt, |cursor, batch, mut wire| {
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
                        // the rendered rows went with the refused rows, which gave their
                        // memory back
                        Err(error)
                            if is_memory_budget(&error)
                                && (had_rendered || visitor.release_optional_cache()) =>
                        {
                            CursorRows::new_wire(cursor, batch, wire, None, &mut row_charge, len)?
                        }
                        Err(error) => return Err(error),
                    };
                    visitor.batch(&mut rows)?;
                    left -= len;
                    Ok(())
                })?
        } else {
            self.cursor
                .for_each_decoded(send, |cursor, batch, decoded| {
                    let len = batch.len().min(left);
                    let mut rows = CursorRows::new(cursor, batch, decoded, &mut row_charge, len)?;
                    visitor.batch(&mut rows)?;
                    left -= len;
                    Ok(())
                })?
        };
        if remaining == 0 {
            self.cursor.enough();
        }
        self.cursor.check()
    }

    fn exec_ms(&self) -> f64 {
        self.cursor.stats().timing.exec_ms
    }

    fn native_trailer(
        &mut self,
        out: &mut RowOut<'_>,
        sent: Option<u64>,
        _send: Option<usize>,
        metadata: Option<NativeJsonMetadata<'_>>,
        started: Instant,
        initial_exec: f64,
    ) -> Result<()> {
        write_select_cursor_native_trailer(
            self.cursor,
            out,
            sent.unwrap_or(0),
            metadata,
            started,
            initial_exec,
        )
    }

    fn stats(&self) -> Option<CursorStats> {
        Some(self.cursor.stats())
    }

    fn fail_output(&mut self, error: &Error) {
        self.cursor.fail_output(error);
    }
}

pub(super) fn write_select_cursor_native_trailer(
    cursor: &crate::sparql::QueryCursor,
    out: &mut RowOut<'_>,
    sent: u64,
    metadata: Option<NativeJsonMetadata<'_>>,
    started: Instant,
    initial_exec: f64,
) -> Result<()> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Meta<'a> {
        total_rows: Option<u64>,
        sent_rows: u64,
        status: crate::sparql::CursorStatus,
        timing: &'a crate::sparql::Timing,
        plan: &'a crate::sparql::CursorPlan,
        memory: NativeMemory,
        rows_produced: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        commit: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        dataset_id: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        io: Option<crate::ioacct::IoReport>,
        #[serde(skip_serializing_if = "Option::is_none")]
        read_receipt: Option<crate::read_receipt::ReadReceiptV1>,
    }
    let stats = cursor.stats();
    let mut timing = stats.timing.clone();
    timing.serialize_ms =
        (started.elapsed().as_secs_f64() * 1000.0 - (timing.exec_ms - initial_exec)).max(0.0);
    out.write_all(b",\"meta\":")?;
    crate::sparql::depth::with_stack(cursor.stack_depth(), || {
        json(
            &mut *out,
            &Meta {
                total_rows: (stats.status == crate::sparql::CursorStatus::Complete).then_some(sent),
                sent_rows: sent,
                status: stats.status,
                timing: &timing,
                plan: cursor.plan(),
                memory: NativeMemory {
                    peak_bytes: stats.mem_peak_bytes,
                    granted_bytes: stats.granted_bytes,
                },
                rows_produced: stats.rows_produced,
                commit: metadata.as_ref().map(|m| m.commit),
                dataset_id: metadata.as_ref().map(|m| m.dataset_id),
                io: metadata.as_ref().and_then(|m| m.io).map(|p| p.report()),
                read_receipt: metadata
                    .as_ref()
                    .and_then(|m| m.settled_receipt(stats.truncated(), stats.partial)),
            },
        )
    })?;
    out.write_all(b"}")?;
    Ok(())
}

/// One statement of a graph result, a triple or a quad as its source produced it. The
/// Jena binary formats write the message of the statement's own kind.
#[derive(Clone, Copy)]
pub(super) enum Statement<'s> {
    Triple(&'s oxrdf::Triple),
    Quad(&'s oxrdf::Quad),
}

/// The writer's side of [`GraphSource::drive`].
pub(super) trait StatementVisitor {
    fn statement(&mut self, statement: Statement<'_>) -> Result<()>;
    /// The source's first batch has been handed over, for a source whose
    /// [`GraphSource::FLUSH_FIRST`] is set.
    fn first_batch(&mut self) -> Result<()>;
}

/// The statements of a CONSTRUCT or DESCRIBE, with the checks, the accounting, the
/// prefix rule and the native layout and trailer of the source they come from.
pub(super) trait GraphSource {
    /// The writer flushes its output after the first batch.
    const FLUSH_FIRST: bool;
    /// The charge that a writer takes for its serializer's state.
    type Charge;
    fn kind(&self) -> QueryKind;
    /// The context that the output buffer is charged to.
    fn ctx(&self) -> Arc<Ctx>;
    /// The stack that the whole writer runs on, when the source sets one.
    fn stack_depth(&self) -> Option<usize>;
    /// The check before the native document's first byte.
    fn native_start(&mut self) -> Result<()>;
    /// Charge `bytes` for the writer's serializer.
    fn charge(&self, bytes: u64) -> Result<Self::Charge>;
    /// Grow the writer's charge by what an RDF/JSON writer keeps of `statement` until
    /// its end, where it groups the statements by subject.
    fn keep(charge: &mut Self::Charge, statement: Statement<'_>) -> Result<()>;
    /// An oxrdfio serializer for `format` with the source's prefix rule.
    fn serializer(
        &self,
        format: oxrdfio::RdfFormat,
        prefixes: &[(String, String)],
    ) -> Result<oxrdfio::RdfSerializer>;
    /// Hand the statements, `send` at most, to `visitor`. A statement that the format
    /// leaves out still counts towards `send`.
    fn drive<V: StatementVisitor>(&mut self, send: Option<usize>, visitor: &mut V) -> Result<()>;
    fn named_graphs(&self) -> bool;
    /// The native document's `meta` member and its closing brace, after `sent`
    /// statements.
    fn native_trailer(
        &mut self,
        out: &mut RowOut<'_>,
        sent: u64,
        send: Option<usize>,
        metadata: Option<NativeJsonMetadata<'_>>,
        started: Instant,
    ) -> Result<()>;
    /// The cursor's statistics after a whole output.
    fn stats(&self) -> Option<CursorStats>;
    /// The output failed with `error`.
    fn fail_output(&mut self, error: &Error);
}

/// A complete graph result: its default-graph triples, then its named-graph quads.
pub(super) struct EagerGraph<'r> {
    pub(super) r: &'r QueryResult,
}

impl GraphSource for EagerGraph<'_> {
    const FLUSH_FIRST: bool = false;
    type Charge = ();

    fn kind(&self) -> QueryKind {
        self.r.kind
    }

    fn ctx(&self) -> Arc<Ctx> {
        self.r.inner.ctx.clone()
    }

    fn stack_depth(&self) -> Option<usize> {
        None
    }

    fn native_start(&mut self) -> Result<()> {
        self.r.inner.ctx.check_memory_failure()
    }

    fn charge(&self, _bytes: u64) -> Result<()> {
        Ok(())
    }

    fn keep(_charge: &mut (), _statement: Statement<'_>) -> Result<()> {
        Ok(())
    }

    fn serializer(
        &self,
        format: oxrdfio::RdfFormat,
        prefixes: &[(String, String)],
    ) -> Result<oxrdfio::RdfSerializer> {
        use oxrdfio::RdfFormat;
        let mut ser = oxrdfio::RdfSerializer::from_format(format);
        // a prefix that the serializer refuses fails the output
        if matches!(
            format,
            RdfFormat::Turtle | RdfFormat::TriG | RdfFormat::RdfXml
        ) {
            for (p, ns) in prefixes {
                ser = ser
                    .with_prefix(p.clone(), ns.clone())
                    .map_err(|e| Error::invalid(e.to_string()))?;
            }
        }
        Ok(ser)
    }

    fn drive<V: StatementVisitor>(&mut self, send: Option<usize>, visitor: &mut V) -> Result<()> {
        let (triples, quads) = (&self.r.inner.triples, &self.r.inner.quads);
        let n = send.unwrap_or(usize::MAX);
        for t in &triples[..n.min(triples.len())] {
            visitor.statement(Statement::Triple(t))?;
        }
        for q in &quads[..n.saturating_sub(triples.len()).min(quads.len())] {
            visitor.statement(Statement::Quad(q))?;
        }
        Ok(())
    }

    fn named_graphs(&self) -> bool {
        self.r.inner.named_graphs
    }

    fn native_trailer(
        &mut self,
        out: &mut RowOut<'_>,
        _sent: u64,
        send: Option<usize>,
        metadata: Option<NativeJsonMetadata<'_>>,
        started: Instant,
    ) -> Result<()> {
        eager_native_trailer(self.r, out, send, metadata, started)
    }

    fn stats(&self) -> Option<CursorStats> {
        None
    }

    fn fail_output(&mut self, _error: &Error) {}
}

/// A cursor writer's charge and the bytes it covers.
pub(super) struct CursorCharge {
    pub(super) charge: crate::sparql::ctx::OwnedCharge,
    pub(super) bytes: u64,
}

/// A CONSTRUCT or DESCRIBE cursor. Its statements are quads in production order, the
/// default-graph ones written as triples until the first named-graph quad, with
/// the cancellation and deadline check every 1,024 statements and a cursor closed once
/// `send` statements have been handed over.
pub(super) struct CursorGraph<'c> {
    pub(super) cursor: &'c mut crate::sparql::GraphCursor,
}

impl GraphSource for CursorGraph<'_> {
    const FLUSH_FIRST: bool = true;
    type Charge = CursorCharge;

    fn kind(&self) -> QueryKind {
        self.cursor.kind()
    }

    fn ctx(&self) -> Arc<Ctx> {
        self.cursor.output_ctx()
    }

    fn stack_depth(&self) -> Option<usize> {
        Some(self.cursor.stack_depth())
    }

    fn native_start(&mut self) -> Result<()> {
        self.cursor.check()
    }

    fn charge(&self, bytes: u64) -> Result<Self::Charge> {
        Ok(CursorCharge {
            charge: self.cursor.charge(bytes)?,
            bytes,
        })
    }

    fn keep(charge: &mut Self::Charge, statement: Statement<'_>) -> Result<()> {
        let kept = match statement {
            Statement::Triple(t) => crate::sparql::graph_triple_bytes(t),
            Statement::Quad(q) => crate::sparql::graph_quad_bytes(q),
        };
        charge.bytes += kept.saturating_mul(4) + 1024;
        charge.charge.resize(charge.bytes)
    }

    fn serializer(
        &self,
        format: oxrdfio::RdfFormat,
        prefixes: &[(String, String)],
    ) -> Result<oxrdfio::RdfSerializer> {
        // a prefix that is not valid is left out, so a long-running output is not refused
        Ok(crate::io::with_prefixes(
            oxrdfio::RdfSerializer::from_format(format),
            prefixes.iter().cloned(),
        ))
    }

    fn drive<V: StatementVisitor>(&mut self, send: Option<usize>, visitor: &mut V) -> Result<()> {
        let cursor = &mut *self.cursor;
        let mut sent = 0usize;
        let mut first = true;
        while send.is_none_or(|max| sent < max) {
            let Some(batch) =
                cursor.next_at_most(send.map_or(usize::MAX, |max| max.saturating_sub(sent)))?
            else {
                break;
            };
            for quad in batch.quads() {
                if send.is_some_and(|max| sent == max) {
                    break;
                }
                if sent.is_multiple_of(1024) {
                    cursor.check()?;
                }
                visitor.statement(Statement::Quad(quad))?;
                sent += 1;
            }
            // what the first batch wrote reaches a writer that commits on a flush; a
            // serializer that groups triples by subject may still hold the last ones
            if std::mem::take(&mut first) {
                visitor.first_batch()?;
            }
        }
        if send.is_some_and(|max| sent >= max) {
            cursor.enough();
        }
        Ok(())
    }

    fn named_graphs(&self) -> bool {
        self.cursor.named_graphs()
    }

    fn native_trailer(
        &mut self,
        out: &mut RowOut<'_>,
        sent: u64,
        _send: Option<usize>,
        metadata: Option<NativeJsonMetadata<'_>>,
        _started: Instant,
    ) -> Result<()> {
        write_graph_cursor_native_trailer(self.cursor, out, sent, metadata)
    }

    fn stats(&self) -> Option<CursorStats> {
        Some(self.cursor.stats())
    }

    fn fail_output(&mut self, error: &Error) {
        self.cursor.fail_output(error);
    }
}

pub(super) fn write_graph_cursor_native_trailer(
    cursor: &crate::sparql::GraphCursor,
    out: &mut RowOut<'_>,
    sent: u64,
    metadata: Option<NativeJsonMetadata<'_>>,
) -> Result<()> {
    let stats = cursor.stats();
    out.write_all(b",\"meta\":{")?;
    write!(
        out,
        "\"totalRows\":{},\"sentRows\":{sent},\"status\":",
        if stats.status == crate::sparql::CursorStatus::Complete {
            sent.to_string()
        } else {
            "null".into()
        }
    )?;
    json(&mut *out, &stats.status)?;
    out.write_all(b",\"timing\":")?;
    json(&mut *out, &stats.timing)?;
    out.write_all(b",\"plan\":")?;
    json(&mut *out, cursor.plan())?;
    let granted = stats
        .granted_bytes
        .map_or(String::new(), |g| format!(",\"grantedBytes\":{g}"));
    write!(
        out,
        ",\"memory\":{{\"peakBytes\":{}{granted}}},\"rowsProduced\":{},\"describeTruncated\":{}",
        stats.mem_peak_bytes,
        stats.rows_produced,
        cursor.describe_truncated()
    )?;
    if let Some(meta) = metadata {
        write!(out, ",\"commit\":{},\"datasetId\":", meta.commit)?;
        json(&mut *out, &meta.dataset_id)?;
        if let Some(p) = meta.io {
            out.write_all(b",\"io\":")?;
            json(&mut *out, &p.report())?;
        }
        if let Some(receipt) = meta.settled_receipt(stats.truncated(), stats.partial) {
            out.write_all(b",\"readReceipt\":")?;
            json(&mut *out, &receipt)?;
        }
    }
    out.write_all(b"}}")?;
    Ok(())
}
