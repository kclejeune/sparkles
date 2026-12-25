//! Result serialization (ARQ `ResultSetFormatter` / RIOT writers).

use super::{QueryKind, QueryResult};
use crate::error::{Budget, BudgetKind, Error, Result};
use crate::id::{Id, Tag};
use oxrdf::Term;
use oxrdfio::RdfFormat;
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::{Value as J, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SolutionsFormat {
    Json,
    Xml,
    Csv,
    Tsv,
    /// `application/x-sparkles+json` (rich format for the UI)
    Sparkles,
}

impl SolutionsFormat {
    pub fn media_type(self) -> &'static str {
        match self {
            SolutionsFormat::Json => "application/sparql-results+json",
            SolutionsFormat::Xml => "application/sparql-results+xml",
            SolutionsFormat::Csv => "text/csv; charset=utf-8",
            SolutionsFormat::Tsv => "text/tab-separated-values; charset=utf-8",
            SolutionsFormat::Sparkles => "application/x-sparkles+json",
        }
    }
    /// A lower bound of the serialized size of `rows` solutions of `vars` variables (any
    /// of which may be unbound), for refusing a response over its size budget before
    /// serializing it.
    pub fn min_bytes(self, rows: usize, vars: usize) -> u64 {
        let per_row = match self {
            // separators and the line end
            SolutionsFormat::Tsv => vars.max(1),
            SolutionsFormat::Csv => vars + 1,
            // `{}`
            SolutionsFormat::Json => 2,
            // `<result/>`
            SolutionsFormat::Xml => 9,
            // `[null,…]`
            SolutionsFormat::Sparkles => 5 * vars + 1,
        };
        (rows as u64).saturating_mul(per_row as u64)
    }

    /// Parse a media type or Fuseki `format=` short name.
    pub fn from_name(s: &str) -> Option<SolutionsFormat> {
        let base = s.split(';').next()?.trim().to_ascii_lowercase();
        Some(match base.as_str() {
            "application/sparql-results+json" | "application/json" | "json" => {
                SolutionsFormat::Json
            }
            "application/sparql-results+xml" | "application/xml" | "text/xml" | "xml" => {
                SolutionsFormat::Xml
            }
            "text/csv" | "csv" => SolutionsFormat::Csv,
            "text/tab-separated-values" | "tsv" => SolutionsFormat::Tsv,
            "application/x-sparkles+json" | "sparkles" => SolutionsFormat::Sparkles,
            _ => return None,
        })
    }
}

/// The RDF syntax a result is written in, by a name or a media type of the syntax
/// registry ([`crate::syntaxes`]). The generic JSON and XML media types, which also name
/// result formats, and N3, which no writer writes, are not among them. JSON-LD's media
/// type keeps its profile.
pub fn rdf_format_from_name(s: &str) -> Option<RdfFormat> {
    sparkles_io::io::rdf_format_from_name(s)
}

pub fn rdf_media_type(f: RdfFormat) -> &'static str {
    match f {
        RdfFormat::Turtle => "text/turtle; charset=utf-8",
        RdfFormat::NTriples => "application/n-triples",
        RdfFormat::NQuads => "application/n-quads",
        RdfFormat::TriG => "application/trig",
        RdfFormat::RdfXml => "application/rdf+xml",
        RdfFormat::JsonLd { .. } => "application/ld+json",
        _ => "text/plain",
    }
}

fn io(e: std::io::Error) -> Error {
    Error::Io(e)
}

/// `io::Write` adapter for the result-size budget: the first write that would take the
/// output past `limit` bytes fails, and the cancellation flag is checked every 64 KiB.
/// After a write of at least 64 KiB, the next write or flush also checks the flag.
/// [`LimitedWriter::classify`] turns the resulting I/O error back into the reason.
/// Supply the adapter directly to enforce the budget on each piece the serializer
/// emits. An outer buffering writer can change the pieces this adapter receives.
pub struct LimitedWriter<W> {
    inner: W,
    limit: Option<u64>,
    written: u64,
    cancel: Option<Arc<AtomicBool>>,
    next_check: u64,
    /// size the refused write would have reached
    exceeded: Option<u64>,
    cancelled: bool,
}

const CANCEL_CHECK_BYTES: u64 = 64 << 10;

impl<W: Write> LimitedWriter<W> {
    pub fn new(inner: W, limit: Option<u64>, cancel: Option<Arc<AtomicBool>>) -> Self {
        LimitedWriter {
            inner,
            limit,
            written: 0,
            cancel,
            next_check: CANCEL_CHECK_BYTES,
            exceeded: None,
            cancelled: false,
        }
    }

    /// Bytes written so far.
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Inspect the underlying writer without consuming it.
    pub fn get_ref(&self) -> &W {
        &self.inner
    }

    /// Mutably borrow the underlying writer without consuming it.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    /// Check for cancellation if this writer has reached its next byte checkpoint.
    ///
    /// This uses the writer's cumulative byte count and records observed cancellation
    /// as [`Error::Cancelled`]. It performs no I/O and leaves the byte count and
    /// checkpoint unchanged. Use it with [`write_with_completion`] to observe a
    /// check left due by the last write of a result.
    pub fn check_completion(&mut self) -> Result<()> {
        if self.written >= self.next_check {
            self.check_cancel().map_err(|_| Error::Cancelled)?;
        }
        Ok(())
    }

    /// An error of a serializer writing through this adapter: caused by the limit ->
    /// [`Error::BudgetExceeded`] (result bytes); by cancellation -> [`Error::Cancelled`];
    /// otherwise unchanged.
    pub fn classify(&self, e: Error) -> Error {
        if !matches!(&e, Error::Io(_)) {
            return e;
        }
        if let Some(requested) = self.exceeded {
            Error::BudgetExceeded(Budget {
                kind: BudgetKind::ResultBytes,
                limit: self.limit.unwrap_or(u64::MAX),
                requested,
            })
        } else if self.cancelled {
            Error::Cancelled
        } else {
            e
        }
    }

    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> LimitedWriter<W> {
    /// Admit `len` more bytes: the size limit, and the cancellation flag every 64 KiB.
    #[inline]
    fn admit(&mut self, len: usize) -> std::io::Result<()> {
        let end = self.written.saturating_add(len as u64);
        if let Some(l) = self.limit
            && end > l
        {
            self.exceeded = Some(end);
            return Err(std::io::Error::other("result size budget exceeded"));
        }
        if end >= self.next_check {
            // The sink can accept less than requested, so schedule from bytes it has
            // already taken. After a long piece, leave the check due on the next call
            // so the caller can count a whole row before the check refuses output.
            self.next_check = match &self.cancel {
                Some(_) if len as u64 >= CANCEL_CHECK_BYTES => self.written,
                Some(_) => self.written.saturating_add(CANCEL_CHECK_BYTES),
                None => end.saturating_add(CANCEL_CHECK_BYTES),
            };
            self.check_cancel()?;
        }
        Ok(())
    }

    #[inline]
    fn check_cancel(&mut self) -> std::io::Result<()> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            self.cancelled = true;
            return Err(std::io::Error::other("query cancelled"));
        }
        Ok(())
    }
}

impl<W: Write> Write for LimitedWriter<W> {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.admit(buf.len())?;
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    // Admit the whole piece before writing, but count successful partial writes
    // even if a later channel wait fails. A Vec still consumes it in one write.
    #[inline]
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.admit(buf.len())?;
        let mut remaining = buf;
        while !remaining.is_empty() {
            match self.inner.write(remaining) {
                Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.written += n as u64;
                    remaining = &remaining[n..];
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()?;
        if self.written >= self.next_check {
            self.check_cancel()?;
        }
        Ok(())
    }
}

mod cache;
mod negotiation;
pub use negotiation::{Accept, ResultFormats};
pub(in crate::sparql) mod encode;
pub(in crate::sparql) mod rendered;
mod rowout;
mod session;
mod source;
mod writers;
#[cfg(test)]
use rowout::{MARK_BYTES, OUTPUT_BUFFER};
pub use rowout::{RowCount, RowLedger};
pub(in crate::sparql) use rowout::{RowOut, write_buffered};
pub use session::{CursorWriteOptions, CursorWriter, OwnedNativeJsonMetadata, WriteStep};
pub use writers::write_cursor_solutions_with_prefix;
pub use writers::{Format, Source, WriteOptions, write, write_with_completion};

/// The reservation for the cells of a streamed row that the batch's term cache does not
/// hold, which are decoded or built for the row and dropped after it. It grows to the
/// largest such row and is held until the output ends, so a row costs no reservation of
/// its own. One reservation per row went through the query's memory ledger for every row
/// with a computed value, which took about a quarter of the time of writing 500,000 rows
/// with a BIND.
#[derive(Default)]
struct RowCharge {
    charge: Option<super::ctx::OwnedCharge>,
    held: u64,
    /// what the current row has asked for so far
    used: u64,
}

impl RowCharge {
    fn start_row(&mut self) {
        self.used = 0;
    }

    /// Cover `bytes` more of the current row before they are allocated.
    fn cover(&mut self, cursor: &super::QueryCursor, bytes: u64) -> Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        self.used = self.used.saturating_add(bytes);
        if self.used <= self.held {
            return Ok(());
        }
        match &mut self.charge {
            Some(charge) => charge.resize(self.used)?,
            None => self.charge = Some(cursor.charge(self.used)?),
        }
        self.held = self.used;
        Ok(())
    }

    /// The term of a cell, from the batch's term cache or decoded under this
    /// reservation.
    fn term<'b>(
        &mut self,
        cursor: &super::QueryCursor,
        batch: &super::QueryBatch,
        decoded: Option<&'b super::cursor::DecodedBatch<'b>>,
        row: usize,
        col: usize,
    ) -> Result<Option<Cow<'b, Term>>> {
        match decoded {
            Some(d) => d.term(row, col),
            None => Ok(batch
                .covered_term(row, col, |bytes| self.cover(cursor, bytes))?
                .map(Cow::Owned)),
        }
    }
}

/// A writer that a serializer writes to while the code around it keeps a way to flush
/// it, which the cursor graph writers use after their first batch. The SPARQL result
/// formats are written by the engine's encoders, which flush the explicit writer itself.
pub(in crate::sparql) struct Shared<'a, W>(pub(in crate::sparql) &'a std::cell::RefCell<W>);

impl<W: Write> Write for Shared<'_, W> {
    #[inline]
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().write(b)
    }

    #[inline]
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().write_all(b)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.borrow_mut().flush()
    }
}

/// Write a cursor's solutions in `fmt`. The writer is flushed once, after the rows of
/// the first batch, so that a writer which commits a response on a flush sends them
/// while the cursor computes the next batch. Later batches are not flushed.
pub fn write_cursor_solutions(
    cursor: &mut super::QueryCursor,
    fmt: SolutionsFormat,
    mut writer: impl Write,
    send: Option<usize>,
) -> Result<super::CursorStats> {
    let rows = RowCount::new();
    let options = WriteOptions {
        send,
        ..WriteOptions::new(Format::Solutions(fmt), &rows)
    };
    write(Source::Select(cursor), options, &mut writer).map(|s| s.expect("cursor statistics"))
}

/// Serialize SELECT / ASK results.
pub fn write_solutions(
    r: &QueryResult,
    fmt: SolutionsFormat,
    mut w: impl Write,
    send: Option<usize>,
) -> Result<()> {
    let rows = RowCount::new();
    let options = WriteOptions {
        send,
        ..WriteOptions::new(Format::Solutions(fmt), &rows)
    };
    write(Source::Result(r), options, &mut w).map(drop)
}

/// [`write_solutions`] counting its rows in `rows`.
#[cfg(test)]
fn write_solutions_rows(
    r: &QueryResult,
    fmt: SolutionsFormat,
    mut w: impl Write,
    send: Option<usize>,
    rows: &RowCount,
) -> Result<()> {
    let options = WriteOptions {
        send,
        ..WriteOptions::new(Format::Solutions(fmt), rows)
    };
    write(Source::Result(r), options, &mut w).map(drop)
}

/// [`write_jena_graph`] counting its statements in `rows`.
#[cfg(test)]
fn write_jena_rows(
    r: &QueryResult,
    fmt: crate::jena_formats::JenaFormat,
    mut w: impl Write,
    rows: &RowCount,
) -> Result<()> {
    write(
        Source::Result(r),
        WriteOptions::new(Format::Jena(fmt), rows),
        &mut w,
    )
    .map(drop)
}

/// Write `v` as JSON.
fn json(w: &mut impl Write, v: &impl Serialize) -> Result<()> {
    serde_json::to_writer(w, v).map_err(|e| Error::Io(e.into()))
}

// Keep prefetch preparation out of the generic serializer's row loop and stack frame.
#[inline(never)]
fn prefetch_answer(r: &QueryResult, n: usize) -> Result<()> {
    let ids = || {
        r.inner.table.cols.iter().flat_map(|col| {
            col[..n.min(col.len())]
                .iter()
                .filter(|id| id.tag() == Tag::Vocab)
                .map(|id| r.inner.ctx.snap.generation.vocab.rank_or_end(*id).0)
        })
    };
    let ctx = &r.inner.ctx;
    // The answer's writers check only memory failures, so this is where a cancelled or
    // timed-out query is refused before it serializes.
    ctx.check()?;
    let vocab = &ctx.snap.generation.vocab;
    if n < PREFETCH_BLOCKS_BELOW && vocab.prefetch_would_skip(ids()) {
        return Ok(());
    }
    let count = ids().count();
    if count == 0 {
        return Ok(());
    }
    let scratch = ctx.charge(0)?;
    if n < PREFETCH_BLOCKS_BELOW {
        let held = ctx
            .charge(chunk_bytes::<u64>(ctx, count)?)?
            .into_output(ctx);
        let mut sorted = chunk_storage(ctx, count, &held, "answer-prefetch-ids")?;
        sorted.extend(ids());
        sorted.sort_unstable();
        sorted.dedup();
        vocab.prefetch_sorted_checked(&sorted, |need| {
            ctx.check()?;
            scratch.resize(
                scratch
                    .bytes()
                    .max(u64::try_from(need).map_err(|_| ctx.memory_exceeded(u64::MAX))?),
            )
        })?;
    } else {
        vocab.prefetch_terms_checked(ids(), count, |need| {
            ctx.check()?;
            scratch.resize(
                scratch
                    .bytes()
                    .max(u64::try_from(need).map_err(|_| ctx.memory_exceeded(u64::MAX))?),
            )
        })?;
    }
    ctx.check()
}

/// Answers of fewer rows prefetch the exact vocabulary blocks of their terms rather
/// than the sparse-index groups that hold them.
const PREFETCH_BLOCKS_BELOW: usize = 256;

/// Result rows decoded at a time for serialization.
const DECODE_ROWS: usize = 1 << 16;

/// Rows from which a result in a SPARQL format is decoded a chunk at a time, its distinct
/// base-vocabulary terms in id order and its rows rendered whole, rather than row by row.
/// Below it, the row-by-row decode's smaller working set wins. From here on the chunk's
/// sorted decode and parallel rendering took a third off the HTTP wall time of a
/// 30,000-row star join in local measurements, for the chunk's wire bytes and rendered
/// rows held in memory while it is written.
const WIRE_CHUNK_MIN_ROWS: usize = 4096;
/// Sorted base-vocabulary ids decoded by one parallel task.
const DECODE_TASK: usize = 2048;
/// Sorted base-vocabulary ids below which a chunk is decoded in the calling thread.
const PAR_DECODE_MIN: usize = 4 * DECODE_TASK;

/// The terms of the distinct base-vocabulary ids in a chunk of the rows of a result of
/// several chunks (an export), decoded in id order: the vocabulary's front-coded blocks
/// are visited once each and in file order, by parallel tasks for many ids, instead of
/// once per row and column in row order. Their pages are asked of the kernel ahead of the
/// decoding, the next chunk's while a chunk is written. A cold vocabulary is then read by
/// many requests at once, mostly in ascending runs of pages, rather than one random page
/// fault at a time.
#[cfg(test)]
struct Decoded {
    start: usize,
    rows: usize,
    terms: ChunkTerms,
    slot: Vec<u32>,
    _credit: super::ctx::OutputCredit,
}

// Every partial/complete term vector destroys nested payload before its guard.
#[derive(Default)]
struct ChunkTerms {
    values: Vec<Term>,
    depth: usize,
}
impl std::ops::Deref for ChunkTerms {
    type Target = [Term];
    fn deref(&self) -> &[Term] {
        &self.values
    }
}
impl Drop for ChunkTerms {
    fn drop(&mut self) {
        super::depth::with_stack(self.depth, || self.values.clear());
    }
}
#[cfg(test)]
struct ChunkPart<'a> {
    terms: ChunkTerms,
    credit: Option<super::ctx::Charge<'a>>,
}
#[cfg(test)]
struct ChunkWorkerTrace<'a> {
    ctx: &'a super::Ctx,
    stage: &'static str,
    count: usize,
}
#[cfg(test)]
impl Drop for ChunkWorkerTrace<'_> {
    fn drop(&mut self) {
        self.ctx.chunk_event(self.stage, self.count);
    }
}

#[cfg(test)]
struct ChunkCallerUnwindTrace<'a>(&'a super::Ctx);
#[cfg(test)]
impl Drop for ChunkCallerUnwindTrace<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.chunk_event("caller-scope-unwind", 0);
        }
    }
}

struct Cells {
    start: usize,
    rows: usize,
    pairs: Vec<(u64, u32)>,
    prefetched: bool,
    _credit: super::ctx::OutputCredit,
}

fn chunk_bytes<T>(ctx: &super::Ctx, count: usize) -> Result<u64> {
    count
        .checked_mul(std::mem::size_of::<T>())
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))
}
fn chunk_storage<T>(
    ctx: &super::Ctx,
    count: usize,
    held: &super::ctx::OutputCredit,
    site: &'static str,
) -> Result<Vec<T>> {
    let bytes = chunk_bytes::<T>(ctx, count)?;
    if !held.belongs_to(ctx) || held.bytes() < bytes {
        return Err(Error::invalid("missing concrete chunk storage admission"));
    }
    ctx.check()?;
    #[cfg(test)]
    {
        use crate::algo::memory::probe;
        probe::at(probe::Point::Allocation(site, count));
        if probe::fails(site) {
            return Err(Error::invalid("injected chunk storage allocation failure"));
        }
    }
    let _ = site;
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| Error::invalid("chunk storage allocation failed"))?;
    if out.capacity() != count {
        return Err(Error::invalid("chunk capacity exceeds admission"));
    }
    ctx.check()?;
    Ok(out)
}

// One scoped operation's selected failure; neither global nor an error classifier.
// Secondary errors and their payloads are always destroyed after leaving the lock.
#[derive(Default)]
struct ChunkFailure(parking_lot::Mutex<Option<Error>>);
impl ChunkFailure {
    fn record(&self, error: Error) {
        let secondary = {
            let mut first = self.0.lock();
            if first.is_none() {
                *first = Some(error);
                None
            } else {
                Some(error)
            }
        };
        drop(secondary);
    }
    fn failed(&self) -> bool {
        self.0.lock().is_some()
    }
    fn take(&self) -> Option<Error> {
        self.0.lock().take()
    }
}

#[cfg(test)]
impl Decoded {
    fn cells(r: &QueryResult, rows: std::ops::Range<usize>, ahead: bool) -> Cells {
        Self::try_cells(r, rows, ahead).expect("positive bulk cell fixture admission")
    }
    fn new(r: &QueryResult, cells: Cells) -> Decoded {
        Self::try_new(r, cells).expect("positive bulk decode fixture admission")
    }
    fn try_cells(r: &QueryResult, rows: std::ops::Range<usize>, ahead: bool) -> Result<Cells> {
        Cells::try_new(r, rows, ahead)
    }
}

impl Cells {
    fn try_new(r: &QueryResult, rows: std::ops::Range<usize>, ahead: bool) -> Result<Cells> {
        use rayon::prelude::*;
        let ctx = &r.inner.ctx;
        ctx.check()?;
        let n = rows.len();
        let slots = r
            .inner
            .table
            .width()
            .checked_mul(n)
            .filter(|&n| n <= u32::MAX as usize)
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        // Count over borrowed columns without allocating a temporary index.
        let mut count = 0usize;
        for col in &r.inner.table.cols {
            let col = col
                .get(rows.clone())
                .ok_or_else(|| Error::invalid("chunk row range exceeds its result"))?;
            count = count
                .checked_add(col.iter().filter(|id| id.tag() == Tag::Vocab).count())
                .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        }
        let held = ctx
            .charge(chunk_bytes::<(u64, u32)>(ctx, count)?)?
            .into_output(ctx);
        let mut pairs = chunk_storage(ctx, count, &held, "chunk-pairs")?;
        for (c, col) in r.inner.table.cols.iter().enumerate() {
            for (j, id) in col[rows.clone()].iter().enumerate() {
                if id.tag() == Tag::Vocab {
                    let cell = c
                        .checked_mul(n)
                        .and_then(|x| x.checked_add(j))
                        .filter(|&x| x < slots)
                        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
                    pairs.push((ctx.snap.generation.vocab.rank_or_end(*id).0, cell as u32));
                }
            }
        }
        if pairs.len() < PAR_DECODE_MIN {
            pairs.sort_unstable();
        } else {
            let tasks = pairs.len().div_ceil(DECODE_TASK);
            let bytes = u64::try_from(tasks)
                .ok()
                .and_then(|n| n.checked_mul(4096))
                .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
            let task_headers = ctx.charge(bytes)?;
            let sorted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                pairs.par_sort_unstable()
            }));
            drop(task_headers);
            if let Err(panic) = sorted {
                tracing::warn!(target: "sparkles::sparql::results", "query output sort worker panicked");
                drop(panic);
                return Err(Error::invalid("query output sort worker panicked"));
            }
        }
        if ahead {
            let ids_held = ctx
                .charge(chunk_bytes::<u64>(ctx, pairs.len())?)?
                .into_output(ctx);
            let mut ids = chunk_storage(ctx, pairs.len(), &ids_held, "chunk-prefetch-ids")?;
            ids.extend(pairs.iter().map(|p| p.0));
            ids.dedup();
            let scratch = ctx.charge(0)?;
            r.inner
                .ctx
                .snap
                .generation
                .vocab
                .prefetch_sorted_checked(&ids, |need| {
                    ctx.check()?;
                    scratch.resize(
                        scratch
                            .bytes()
                            .max(u64::try_from(need).map_err(|_| ctx.memory_exceeded(u64::MAX))?),
                    )
                })?;
        }
        ctx.check()?;
        Ok(Cells {
            start: rows.start,
            rows: n,
            pairs,
            prefetched: ahead,
            _credit: held,
        })
    }
}

#[cfg(test)]
impl Decoded {
    fn decode_part<'a>(
        r: &'a QueryResult,
        part: &[u64],
        container: &super::ctx::OutputCredit,
        ahead: bool,
    ) -> Result<ChunkPart<'a>> {
        let ctx = &r.inner.ctx;
        #[cfg(test)]
        let _trace = ChunkWorkerTrace {
            ctx,
            stage: "decode-end",
            count: part.len(),
        };
        #[cfg(test)]
        ctx.chunk_event("decode-start", part.len());
        let vocab = &ctx.snap.generation.vocab;
        let payload = ctx.charge(0)?;
        let mut terms = ChunkTerms {
            values: chunk_storage(ctx, part.len(), container, "chunk-term-container")?,
            depth: 0,
        };
        let reconstruction = ctx.charge(0)?;
        vocab.get_sorted_owned_with_ahead(
            part,
            |need| {
                ctx.check()?;
                let bytes = u64::try_from(need)
                    .ok()
                    .and_then(|n| n.checked_mul(2))
                    .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
                reconstruction.resize(reconstruction.bytes().max(bytes))
            },
            |_, key| {
                if terms.values.len() == terms.values.capacity() {
                    return Err(Error::invalid("chunk decoded count exceeds admission"));
                }
                let term = ctx.output_key(key, &payload)?;
                terms.depth = terms.depth.max(crate::sparql::output::term_depth(&term));
                terms.values.push(term);
                ctx.check()
            },
            ahead,
        )?;
        if terms.values.len() != part.len() {
            return Err(Error::Corrupt(
                "missing vocabulary id in output chunk".into(),
            ));
        }
        ctx.check()?;
        Ok(ChunkPart {
            terms,
            credit: Some(payload),
        })
    }

    #[cfg(test)]
    fn try_new(r: &QueryResult, cells: Cells) -> Result<Decoded> {
        use rayon::prelude::*;
        let ctx = &r.inner.ctx;
        if !cells._credit.belongs_to(ctx) {
            return Err(Error::invalid("bulk cells belong to another query account"));
        }
        ctx.check()?;
        let slots = r
            .inner
            .table
            .width()
            .checked_mul(cells.rows)
            .filter(|&n| n <= u32::MAX as usize)
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        let distinct = cells
            .pairs
            .iter()
            .map(|p| p.0)
            .try_fold((0usize, None), |(n, old), id| {
                n.checked_add(usize::from(old != Some(id)))
                    .map(|n| (n, Some(id)))
            })
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?
            .0;
        let ids_held = ctx
            .charge(chunk_bytes::<u64>(ctx, distinct)?)?
            .into_output(ctx);
        let mut ids = chunk_storage(ctx, distinct, &ids_held, "chunk-distinct-ids")?;
        let tasks = if distinct < PAR_DECODE_MIN {
            1
        } else {
            distinct.div_ceil(DECODE_TASK)
        };
        // Final and worker term-container capacity overlap while payloads move.
        // Runtime task headers are bounded separately from process-owned stacks.
        let containers = chunk_bytes::<u32>(ctx, slots)?
            .checked_add(
                chunk_bytes::<Term>(ctx, distinct)?
                    .checked_mul(2)
                    .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?,
            )
            .and_then(|n| {
                n.checked_add(if distinct < PAR_DECODE_MIN {
                    0
                } else {
                    (tasks as u64).checked_mul(4096)?
                })
            })
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        let mut final_credit = ctx.charge(containers)?.into_output(ctx);
        let mut slot = chunk_storage(ctx, slots, &final_credit, "chunk-slots")?;
        slot.resize(slots, u32::MAX);
        for &(id, cell) in &cells.pairs {
            if ids.last() != Some(&id) {
                ids.push(id);
            }
            *slot
                .get_mut(cell as usize)
                .ok_or_else(|| Error::invalid("chunk slot exceeds admission"))? =
                (ids.len() - 1) as u32;
        }
        let ahead = !cells.prefetched;
        let mut terms = ChunkTerms {
            values: chunk_storage(ctx, distinct, &final_credit, "chunk-final-terms")?,
            depth: 0,
        };
        if distinct < PAR_DECODE_MIN {
            let mut part = Self::decode_part(r, &ids, &final_credit, ahead)?;
            final_credit.absorb_charge(&mut part.credit)?;
            terms.depth = part.terms.depth;
            terms.values.append(&mut part.terms.values);
        } else {
            let failure = ChunkFailure::default();
            let task_held = ctx
                .charge(chunk_bytes::<Option<ChunkPart<'_>>>(ctx, tasks)?)?
                .into_output(ctx);
            let mut parts = chunk_storage(ctx, tasks, &task_held, "chunk-task-index")?;
            parts.resize_with(tasks, || None);
            let joined = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ids.par_chunks(DECODE_TASK)
                    .zip(parts.par_iter_mut())
                    .for_each(|(ids, out)| {
                        if failure.failed() {
                            return;
                        }
                        match Self::decode_part(r, ids, &final_credit, ahead) {
                            Ok(part) => *out = Some(part),
                            Err(error) => failure.record(error),
                        }
                    });
            }));
            if let Err(panic) = joined {
                tracing::warn!(target: "sparkles::sparql::results", "query output decode worker panicked");
                failure.record(Error::invalid("query output decode worker panicked"));
                drop(panic);
            }
            if let Some(error) = failure.take() {
                return Err(error);
            }
            for part in &mut parts {
                let part = part
                    .as_mut()
                    .ok_or_else(|| Error::invalid("missing completed chunk task"))?;
                final_credit.absorb_charge(&mut part.credit)?;
                terms.depth = terms.depth.max(part.terms.depth);
                terms.values.append(&mut part.terms.values);
            }
        }
        // Workspace/container capacity returns only after those allocations retire.
        let start = cells.start;
        let rows = cells.rows;
        drop(cells);
        drop(ids);
        drop(ids_held);
        let retained = chunk_bytes::<Term>(ctx, terms.values.capacity())?
            .checked_add(chunk_bytes::<u32>(ctx, slot.capacity())?)
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        // Existing credit consists of the initial workspace quote plus adopted
        // payload contributions; discard only the now-freed workspace portion.
        let workspace = containers
            .checked_sub(retained)
            .ok_or_else(|| Error::invalid("chunk workspace accounting mismatch"))?;
        final_credit.resize(
            final_credit
                .bytes()
                .checked_sub(workspace)
                .ok_or_else(|| Error::invalid("chunk retained accounting mismatch"))?,
        )?;
        ctx.check()?;
        Ok(Decoded {
            start,
            rows,
            terms,
            slot,
            _credit: final_credit,
        })
    }

    #[cfg(test)]
    fn term<'a>(
        &'a self,
        r: &QueryResult,
        c: usize,
        i: usize,
        id: Id,
        row: &super::ctx::Charge<'_>,
    ) -> Result<Option<Cow<'a, Term>>> {
        if !self._credit.belongs_to(&r.inner.ctx) || !row.belongs_to(&r.inner.ctx) {
            return Err(Error::invalid(
                "bulk decoded row belongs to another query account",
            ));
        }
        let at = c
            .checked_mul(self.rows)
            .and_then(|n| n.checked_add(i.checked_sub(self.start)?))
            .ok_or_else(|| Error::invalid("chunk row index overflow"))?;
        match *self
            .slot
            .get(at)
            .ok_or_else(|| Error::invalid("chunk row exceeds admission"))?
        {
            s if (s as usize) < self.terms.len() => {
                Ok(Some(Cow::Borrowed(&self.terms[s as usize])))
            }
            _ => r.inner.ctx.output_term(id, row).map(|t| t.map(Cow::Owned)),
        }
    }
}

#[cfg(test)]
struct ChunkRow<'a> {
    terms: Vec<(usize, Cow<'a, Term>)>,
    depth: usize,
    _credit: super::ctx::Charge<'a>,
}
#[cfg(test)]
impl<'a> ChunkRow<'a> {
    fn decode(r: &'a QueryResult, decoded: &'a Decoded, index: usize) -> Result<Self> {
        let ctx = &r.inner.ctx;
        if !decoded._credit.belongs_to(ctx) {
            return Err(Error::invalid("bulk row belongs to another query account"));
        }
        ctx.check()?;
        let width = r.inner.table.width();
        let credit = ctx.charge(chunk_bytes::<(usize, Cow<'a, Term>)>(ctx, width)?)?;
        {
            use crate::algo::memory::probe;
            probe::at(probe::Point::Allocation("chunk-row", width));
            if probe::fails("chunk-row") {
                return Err(Error::invalid("injected chunk row allocation failure"));
            }
        }
        let mut terms = Vec::new();
        terms
            .try_reserve_exact(width)
            .map_err(|_| Error::invalid("chunk row allocation failed"))?;
        if terms.capacity() != width {
            return Err(Error::invalid("chunk row capacity exceeds admission"));
        }
        let mut row = Self {
            terms,
            depth: 0,
            _credit: credit,
        };
        for (c, column) in r.inner.table.cols.iter().enumerate() {
            if let Some(term) = decoded.term(r, c, index, column[index], &row._credit)? {
                row.depth = row
                    .depth
                    .max(crate::sparql::output::term_depth(term.as_ref()));
                row.terms.push((c, term));
            }
        }
        ctx.check()?;
        Ok(row)
    }
}
#[cfg(test)]
impl Drop for ChunkRow<'_> {
    fn drop(&mut self) {
        super::depth::with_stack(self.depth, || self.terms.clear());
    }
}

/// One distinct base-vocabulary ID in a [`WireDecoded`] chunk: either a pre-formatted
/// wire slice in `arenas[arena][start..start + len]`, or an index into `fallback` when
/// `arena == Self::FALLBACK_ARENA` (blank nodes, triple terms, invalid UTF-8 keys, or
/// oversized arenas).
#[derive(Clone, Copy)]
struct WireEntry {
    arena: u16,
    start: u32,
    len: u32,
}

impl WireEntry {
    const FALLBACK_ARENA: u16 = u16::MAX;

    #[inline]
    fn wire(arena: u16, start: u32, len: u32) -> Self {
        Self { arena, start, len }
    }

    #[inline]
    fn fallback(index: u32) -> Self {
        Self {
            arena: Self::FALLBACK_ARENA,
            start: index,
            len: 0,
        }
    }
}

// Every buffer and nested fallback payload drops before its query credit.
struct WirePart<'a> {
    arena: Vec<u8>,
    entries: Vec<WireEntry>,
    fallback: ChunkTerms,
    credit: Option<super::ctx::Charge<'a>>,
}

/// Flat wire-formatted representation of the distinct base-vocabulary IDs in a chunk of
/// a large eager `SELECT` result (`n > DECODE_ROWS`) for TSV, CSV, JSON, or XML.
/// Eligible IRIs and literals are formatted directly from front-coded vocabulary byte
/// slices into flat per-task wire arenas with zero `oxrdf::Term` or `String` heap
/// allocations; blank nodes, triple terms, and invalid UTF-8 keys fall back cleanly to
/// owned `Term` decoding.
struct WireDecoded {
    start: usize,
    rows: usize,
    arenas: Vec<Vec<u8>>,
    entries: Vec<WireEntry>,
    fallback: ChunkTerms,
    slot: Vec<u32>,
    /// the chunk's rows rendered whole for its writer
    rendered: Option<rendered::RenderedRows>,
    _credit: super::ctx::OutputCredit,
}

struct WireArenaWriter<'a, 'c> {
    arena: &'a mut Vec<u8>,
    payload: &'a super::ctx::Charge<'c>,
    ctx: &'c super::Ctx,
    error: Option<Error>,
    overflow: bool,
}

impl WireArenaWriter<'_, '_> {
    fn grow(&mut self, add: usize) -> std::io::Result<()> {
        let old_cap = self.arena.capacity();
        let Some(needed) = self.arena.len().checked_add(add) else {
            self.error = Some(self.ctx.memory_exceeded(u64::MAX));
            return Err(std::io::Error::other("wire arena length overflow"));
        };
        if needed > u32::MAX as usize {
            self.overflow = true;
            return Err(std::io::Error::other("wire arena u32 overflow"));
        }
        let new_cap = needed
            .max(old_cap.saturating_mul(2))
            .max(4096)
            .min(u32::MAX as usize);
        if let Err(err) = self.payload.add(new_cap as u64) {
            self.error = Some(err);
            return Err(std::io::Error::other("wire arena budget exceeded"));
        }
        let mut next = Vec::new();
        if next.try_reserve_exact(new_cap).is_err() {
            let _ = self
                .payload
                .resize(self.payload.bytes().saturating_sub(new_cap as u64));
            self.error = Some(Error::invalid("chunk wire arena allocation failed"));
            return Err(std::io::Error::other("wire arena allocation failed"));
        }
        next.extend_from_slice(self.arena);
        *self.arena = next;
        if let Err(err) = self
            .payload
            .resize(self.payload.bytes().saturating_sub(old_cap as u64))
        {
            self.error = Some(err);
            return Err(std::io::Error::other("wire arena credit settle failed"));
        }
        Ok(())
    }
}

impl Write for WireArenaWriter<'_, '_> {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.write_all(buf)?;
        Ok(buf.len())
    }

    #[inline]
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        if self.arena.capacity() - self.arena.len() < buf.len() {
            self.grow(buf.len())?;
        }
        self.arena.extend_from_slice(buf);
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl WireDecoded {
    fn decode_part<'a>(
        r: &'a QueryResult,
        part: &[u64],
        fmt: encode::WireFormat,
        container: &super::ctx::OutputCredit,
        ahead: bool,
    ) -> Result<WirePart<'a>> {
        let ctx = &r.inner.ctx;
        #[cfg(test)]
        let _trace = ChunkWorkerTrace {
            ctx,
            stage: "decode-end",
            count: part.len(),
        };
        #[cfg(test)]
        ctx.chunk_event("decode-start", part.len());
        let vocab = &ctx.snap.generation.vocab;
        let payload = ctx.charge(0)?;
        let mut entries = chunk_storage(ctx, part.len(), container, "chunk-term-container")?;
        let mut arena = Vec::new();
        let mut fallback = ChunkTerms::default();
        let reconstruction = ctx.charge(0)?;
        vocab.get_sorted_owned_with_ahead(
            part,
            |need| {
                ctx.check()?;
                let bytes = u64::try_from(need)
                    .ok()
                    .and_then(|n| n.checked_mul(2))
                    .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
                reconstruction.resize(reconstruction.bytes().max(bytes))
            },
            |_, key| {
                ctx.check()?;
                if entries.len() == entries.capacity() {
                    return Err(Error::invalid("chunk decoded count exceeds admission"));
                }
                if let Some(term_ref) = encode::text_key_as_term_ref(key) {
                    let start = arena.len();
                    let mut writer = WireArenaWriter {
                        arena: &mut arena,
                        payload: &payload,
                        ctx,
                        error: None,
                        overflow: false,
                    };
                    let res = fmt.write_term(&mut writer, term_ref);
                    if let Some(err) = writer.error {
                        return Err(err);
                    }
                    if res.is_ok()
                        && let Ok(start_u32) = u32::try_from(start)
                        && let Ok(len_u32) = u32::try_from(arena.len() - start)
                    {
                        entries.push(WireEntry::wire(0, start_u32, len_u32));
                        return ctx.check();
                    }
                    // Exceeded u32 arena range: rewind and fall back to owned Term.
                    arena.truncate(start);
                }
                if fallback.values.len() == fallback.values.capacity() {
                    let old_cap = fallback.values.capacity();
                    let new_cap = old_cap.saturating_mul(2).max(16);
                    let new_bytes = chunk_bytes::<Term>(ctx, new_cap)?;
                    let old_bytes = chunk_bytes::<Term>(ctx, old_cap)?;
                    payload.add(new_bytes)?;
                    let mut next = Vec::new();
                    if next.try_reserve_exact(new_cap).is_err() {
                        let _ = payload.resize(payload.bytes().saturating_sub(new_bytes));
                        return Err(Error::invalid("chunk fallback storage allocation failed"));
                    }
                    next.append(&mut fallback.values);
                    fallback.values = next;
                    payload.resize(payload.bytes().saturating_sub(old_bytes))?;
                }
                let term = ctx.output_key(key, &payload)?;
                fallback.depth = fallback.depth.max(crate::sparql::output::term_depth(&term));
                let fb_idx = u32::try_from(fallback.values.len())
                    .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
                fallback.values.push(term);
                entries.push(WireEntry::fallback(fb_idx));
                ctx.check()
            },
            ahead,
        )?;
        if entries.len() != part.len() {
            return Err(Error::Corrupt(
                "missing vocabulary id in output chunk".into(),
            ));
        }
        ctx.check()?;
        Ok(WirePart {
            arena,
            entries,
            fallback,
            credit: Some(payload),
        })
    }

    fn try_new(r: &QueryResult, cells: Cells, fmt: encode::WireFormat) -> Result<Self> {
        use rayon::prelude::*;
        let ctx = &r.inner.ctx;
        if !cells._credit.belongs_to(ctx) {
            return Err(Error::invalid("bulk cells belong to another query account"));
        }
        ctx.check()?;
        let slots = r
            .inner
            .table
            .width()
            .checked_mul(cells.rows)
            .filter(|&n| n <= u32::MAX as usize)
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        let distinct = cells
            .pairs
            .iter()
            .map(|p| p.0)
            .try_fold((0usize, None), |(n, old), id| {
                n.checked_add(usize::from(old != Some(id)))
                    .map(|n| (n, Some(id)))
            })
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?
            .0;
        let ids_held = ctx
            .charge(chunk_bytes::<u64>(ctx, distinct)?)?
            .into_output(ctx);
        let mut ids = chunk_storage(ctx, distinct, &ids_held, "chunk-distinct-ids")?;
        let tasks = if distinct < PAR_DECODE_MIN {
            1
        } else {
            distinct.div_ceil(DECODE_TASK)
        };
        if tasks >= WireEntry::FALLBACK_ARENA as usize {
            return Err(ctx.memory_exceeded(u64::MAX));
        }
        let containers = chunk_bytes::<u32>(ctx, slots)?
            .checked_add(
                chunk_bytes::<WireEntry>(ctx, distinct)?
                    .checked_mul(2)
                    .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?,
            )
            .and_then(|n| n.checked_add(chunk_bytes::<Vec<u8>>(ctx, tasks).ok()?))
            .and_then(|n| {
                n.checked_add(if distinct < PAR_DECODE_MIN {
                    0
                } else {
                    (tasks as u64).checked_mul(4096)?
                })
            })
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        let mut final_credit = ctx.charge(containers)?.into_output(ctx);
        let mut slot = chunk_storage(ctx, slots, &final_credit, "chunk-slots")?;
        slot.resize(slots, u32::MAX);
        for &(id, cell) in &cells.pairs {
            if ids.last() != Some(&id) {
                ids.push(id);
            }
            *slot
                .get_mut(cell as usize)
                .ok_or_else(|| Error::invalid("chunk slot exceeds admission"))? =
                (ids.len() - 1) as u32;
        }
        let ahead = !cells.prefetched;
        let mut entries = chunk_storage(ctx, distinct, &final_credit, "chunk-final-terms")?;
        let mut arenas = chunk_storage(ctx, tasks, &final_credit, "chunk-wire-arenas")?;
        let mut fallback = ChunkTerms::default();
        let mut freed_worker_fallback = 0u64;
        if distinct < PAR_DECODE_MIN {
            let mut part = Self::decode_part(r, &ids, fmt, &final_credit, ahead)?;
            final_credit.absorb_charge(&mut part.credit)?;
            arenas.push(std::mem::take(&mut part.arena));
            fallback = std::mem::take(&mut part.fallback);
            entries.append(&mut part.entries);
        } else {
            let failure = ChunkFailure::default();
            let task_held = ctx
                .charge(chunk_bytes::<Option<WirePart<'_>>>(ctx, tasks)?)?
                .into_output(ctx);
            let mut parts = chunk_storage(ctx, tasks, &task_held, "chunk-task-index")?;
            parts.resize_with(tasks, || None);
            let joined = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ids.par_chunks(DECODE_TASK)
                    .zip(parts.par_iter_mut())
                    .for_each(|(ids, out)| {
                        if failure.failed() {
                            return;
                        }
                        match Self::decode_part(r, ids, fmt, &final_credit, ahead) {
                            Ok(part) => *out = Some(part),
                            Err(error) => failure.record(error),
                        }
                    });
            }));
            if let Err(panic) = joined {
                tracing::warn!(target: "sparkles::sparql::results", "query output decode worker panicked");
                failure.record(Error::invalid("query output decode worker panicked"));
                drop(panic);
            }
            if let Some(error) = failure.take() {
                return Err(error);
            }
            let total_fallback: usize = parts
                .iter()
                .map(|p| p.as_ref().map_or(0, |p| p.fallback.values.len()))
                .sum();
            if total_fallback > 0 {
                let fb_bytes = chunk_bytes::<Term>(ctx, total_fallback)?;
                final_credit.resize(
                    final_credit
                        .bytes()
                        .checked_add(fb_bytes)
                        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?,
                )?;
                fallback
                    .values
                    .try_reserve_exact(total_fallback)
                    .map_err(|_| Error::invalid("chunk fallback merge allocation failed"))?;
            }
            for part in &mut parts {
                let part = part
                    .as_mut()
                    .ok_or_else(|| Error::invalid("missing completed chunk task"))?;
                final_credit.absorb_charge(&mut part.credit)?;
                let arena_idx = arenas.len() as u16;
                arenas.push(std::mem::take(&mut part.arena));
                let fb_base = fallback.values.len() as u32;
                let worker_fb_cap = part.fallback.values.capacity();
                if !part.fallback.values.is_empty() {
                    fallback.depth = fallback.depth.max(part.fallback.depth);
                    fallback.values.append(&mut part.fallback.values);
                }
                if worker_fb_cap > 0 {
                    freed_worker_fallback = freed_worker_fallback
                        .checked_add(chunk_bytes::<Term>(ctx, worker_fb_cap)?)
                        .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
                }
                for entry in &mut part.entries {
                    if entry.arena == WireEntry::FALLBACK_ARENA {
                        entry.start += fb_base;
                    } else {
                        entry.arena = arena_idx;
                    }
                }
                entries.append(&mut part.entries);
            }
        }
        let start = cells.start;
        let rows = cells.rows;
        drop(cells);
        drop(ids);
        drop(ids_held);
        let retained = chunk_bytes::<WireEntry>(ctx, entries.capacity())?
            .checked_add(chunk_bytes::<u32>(ctx, slot.capacity())?)
            .and_then(|n| n.checked_add(chunk_bytes::<Vec<u8>>(ctx, arenas.capacity()).ok()?))
            .ok_or_else(|| ctx.memory_exceeded(u64::MAX))?;
        let workspace = containers
            .checked_sub(retained)
            .and_then(|w| w.checked_add(freed_worker_fallback))
            .ok_or_else(|| Error::invalid("chunk workspace accounting mismatch"))?;
        final_credit.resize(
            final_credit
                .bytes()
                .checked_sub(workspace)
                .ok_or_else(|| Error::invalid("chunk retained accounting mismatch"))?,
        )?;
        ctx.check()?;
        let mut decoded = Self {
            start,
            rows,
            arenas,
            entries,
            fallback,
            slot,
            rendered: None,
            _credit: final_credit,
        };
        decoded.rendered = decoded.render(r, fmt)?;
        Ok(decoded)
    }

    /// The chunk's rows rendered whole, from its wire bytes.
    fn render(
        &self,
        r: &QueryResult,
        fmt: encode::WireFormat,
    ) -> Result<Option<rendered::RenderedRows>> {
        use rendered::Cell;
        let cols = &r.inner.table.cols;
        if cols.len() != r.variables().len() {
            return Ok(None);
        }
        rendered::RenderedRows::try_new(&r.inner.ctx, fmt, r.variables(), self.rows, 0, |i, c| {
            let id = cols[c][self.start + i];
            if id.is_undef() {
                return Cell::Unbound;
            }
            if encode::is_inline_direct_id(id) {
                return Cell::Inline(id);
            }
            match self.slot.get(c * self.rows + i) {
                Some(&s) if (s as usize) < self.entries.len() => {
                    let entry = self.entries[s as usize];
                    if entry.arena == WireEntry::FALLBACK_ARENA {
                        Cell::Other
                    } else {
                        let at = entry.start as usize;
                        Cell::Wire(&self.arenas[entry.arena as usize][at..at + entry.len as usize])
                    }
                }
                _ => Cell::Other,
            }
        })
    }

    /// The chunk's rows rendered whole, taken for the writer, which can drop them to
    /// give their memory back while the chunk's wire bytes stay.
    fn take_rendered(&mut self) -> Option<rendered::RenderedRows> {
        self.rendered.take()
    }

    fn cell<'a>(
        &'a self,
        r: &QueryResult,
        c: usize,
        i: usize,
        id: Id,
        row: &super::ctx::Charge<'_>,
    ) -> Result<Option<source::CellView<'a>>> {
        if !self._credit.belongs_to(&r.inner.ctx) || !row.belongs_to(&r.inner.ctx) {
            return Err(Error::invalid(
                "bulk decoded row belongs to another query account",
            ));
        }
        if encode::is_inline_direct_id(id) {
            return Ok(Some(source::CellView::Inline(id)));
        }
        let at = c
            .checked_mul(self.rows)
            .and_then(|n| n.checked_add(i.checked_sub(self.start)?))
            .ok_or_else(|| Error::invalid("chunk row index overflow"))?;
        match *self
            .slot
            .get(at)
            .ok_or_else(|| Error::invalid("chunk row exceeds admission"))?
        {
            s if (s as usize) < self.entries.len() => {
                let entry = self.entries[s as usize];
                if entry.arena == WireEntry::FALLBACK_ARENA {
                    Ok(Some(source::CellView::Term {
                        id,
                        term: Cow::Borrowed(&self.fallback[entry.start as usize]),
                    }))
                } else {
                    let arena = &self.arenas[entry.arena as usize];
                    let start = entry.start as usize;
                    let end = start + entry.len as usize;
                    Ok(Some(source::CellView::Wire {
                        id,
                        bytes: &arena[start..end],
                    }))
                }
            }
            _ => r.inner.ctx.output_term(id, row).map(|t| {
                t.map(|term| source::CellView::Term {
                    id,
                    term: Cow::Owned(term),
                })
            }),
        }
    }
}

/// Rows between two checks of the query's cancellation and deadline while a chunk is
/// written. A recorded memory refusal is read on every row. A check reads the clock,
/// which cost more than the rest of a short row.
const CHUNK_ROW_CHECK: usize = 64;

/// The cells of one row of a [`WireDecoded`] chunk at a time. The cell slots and their
/// reservation are taken once for the chunk and reused from row to row, and only the
/// owned terms of a row (keys of the local or delta vocabulary) add to the reservation
/// until the next row releases them.
struct ChunkWireRow<'a> {
    cells: Vec<(usize, source::CellView<'a>)>,
    depth: usize,
    credit: super::ctx::Charge<'a>,
    /// what `credit` holds for the cell slots alone
    slots: u64,
}

impl<'a> ChunkWireRow<'a> {
    fn new(r: &'a QueryResult) -> Result<Self> {
        let ctx = &r.inner.ctx;
        let width = r.inner.table.width();
        let slots = chunk_bytes::<(usize, source::CellView<'a>)>(ctx, width)?;
        let credit = ctx.charge(slots)?;
        #[cfg(test)]
        {
            use crate::algo::memory::probe;
            probe::at(probe::Point::Allocation("chunk-row", width));
            if probe::fails("chunk-row") {
                return Err(Error::invalid("injected chunk row allocation failure"));
            }
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(width)
            .map_err(|_| Error::invalid("chunk row allocation failed"))?;
        if cells.capacity() != width {
            return Err(Error::invalid("chunk row capacity exceeds admission"));
        }
        Ok(Self {
            cells,
            depth: 0,
            credit,
            slots,
        })
    }

    /// Whether the last row's cells, or what its owned terms reserved, are still held.
    #[inline]
    fn holds(&self) -> bool {
        !self.cells.is_empty() || self.credit.bytes() > self.slots
    }

    /// Drop the last row's cells and release what its owned terms reserved.
    fn clear(&mut self) -> Result<()> {
        if self.depth > 0 {
            let cells = &mut self.cells;
            super::depth::with_stack(self.depth, || cells.clear());
            self.depth = 0;
        } else {
            self.cells.clear();
        }
        if self.credit.bytes() > self.slots {
            self.credit.resize(self.slots)?;
        }
        Ok(())
    }

    /// Load row `index` (its `at`th row of the chunk) in place of the last one.
    fn decode(
        &mut self,
        r: &'a QueryResult,
        decoded: &'a WireDecoded,
        index: usize,
        at: usize,
        cache: &cache::FormatCache<'_>,
    ) -> Result<()> {
        let ctx = &r.inner.ctx;
        if !decoded._credit.belongs_to(ctx) {
            return Err(Error::invalid("bulk row belongs to another query account"));
        }
        self.clear()?;
        if at.is_multiple_of(CHUNK_ROW_CHECK) {
            ctx.check()?;
        } else {
            ctx.check_memory_failure()?;
        }
        for (c, column) in r.inner.table.cols.iter().enumerate() {
            let id = column[index];
            if id.is_undef() {
                continue;
            }
            if let Some(span) = cache.get_span(id) {
                self.cells.push((c, source::CellView::Cached(span)));
            } else if let Some(cell) = decoded.cell(r, c, index, id, &self.credit)? {
                if let source::CellView::Term { ref term, .. } = cell {
                    self.depth = self
                        .depth
                        .max(crate::sparql::output::term_depth(term.as_ref()));
                }
                self.cells.push((c, cell));
            }
        }
        Ok(())
    }
}

impl Drop for ChunkWireRow<'_> {
    fn drop(&mut self) {
        let cells = &mut self.cells;
        super::depth::with_stack(self.depth, || cells.clear());
    }
}

/// Serialize CONSTRUCT / DESCRIBE results. A dataset format (TriG, N-Quads, JSON-LD)
/// also gets the quads of a CONSTRUCT with `GRAPH` blocks; a graph format, the default
/// graph only, as Fuseki writes it.
pub fn write_graph(
    r: &QueryResult,
    fmt: RdfFormat,
    prefixes: &BTreeMap<String, String>,
    mut w: impl Write,
) -> Result<()> {
    let prefixes: Vec<(String, String)> = prefixes
        .iter()
        .map(|(p, ns)| (p.clone(), ns.clone()))
        .collect();
    let rows = RowCount::new();
    let options = WriteOptions {
        prefixes: &prefixes,
        ..WriteOptions::new(Format::Rdf(fmt), &rows)
    };
    write(Source::Result(r), options, &mut w).map(drop)
}

/// Serialize CONSTRUCT / DESCRIBE results in one of Jena's syntaxes, by the policy of
/// [`write_graph`]: TriX, RDF Thrift and RDF Protobuf also get the quads of a CONSTRUCT
/// with `GRAPH` blocks, and RDF/JSON, which holds one graph, the default graph only.
pub fn write_jena_graph(
    r: &QueryResult,
    fmt: crate::jena_formats::JenaFormat,
    mut w: impl Write,
) -> Result<()> {
    let rows = RowCount::new();
    write(
        Source::Result(r),
        WriteOptions::new(Format::Jena(fmt), &rows),
        &mut w,
    )
    .map(drop)
}

/// Extra metadata for an HTTP native response. Its timing includes serialization
/// through the result rows; metadata is written last so that no document must be
/// retained just to patch the timing.
#[derive(Clone, Copy)]
pub struct NativeJsonMetadata<'a> {
    pub commit: u64,
    pub dataset_id: &'a str,
    /// the request asked for the I/O profile (`profile=io`): its report goes into the
    /// metadata, written after the rows
    pub io: Option<&'a crate::ioacct::Profile>,
    /// the read receipt the request asked for, which the metadata carries with the status
    /// that the answer's end decided
    pub read_receipt: Option<&'a crate::read_receipt::ReadReceiptV1>,
}

impl NativeJsonMetadata<'_> {
    /// The receipt of an answer that ended `truncated`, `partial` or neither.
    fn settled_receipt(
        &self,
        truncated: bool,
        partial: bool,
    ) -> Option<crate::read_receipt::ReadReceiptV1> {
        self.read_receipt
            .map(|receipt| receipt.clone().settled(truncated, partial))
    }
}

/// Write the rich native result without building an intermediate JSON document.
/// SELECT admits and decodes one complete row before writing its cells.
/// Graph results and plan metadata are borrowed.
/// The query's underlying result tables/graphs are already materialized.
pub fn write_native_json(
    r: &QueryResult,
    mut w: impl Write,
    send: Option<usize>,
    metadata: Option<NativeJsonMetadata<'_>>,
) -> Result<()> {
    let rows = RowCount::new();
    let options = WriteOptions {
        send,
        metadata,
        ..WriteOptions::new(Format::Solutions(SolutionsFormat::Sparkles), &rows)
    };
    write(Source::Result(r), options, &mut w).map(drop)
}

/// Consume native SELECT rows without collecting them. Metadata is written only
/// after successful production; a consumer cap leaves `totalRows` unknown.
pub fn write_cursor_native_json(
    cursor: &mut super::QueryCursor,
    mut writer: impl Write,
    send: Option<usize>,
    metadata: Option<NativeJsonMetadata<'_>>,
) -> Result<super::CursorStats> {
    let rows = RowCount::new();
    let options = WriteOptions {
        send,
        metadata,
        ..WriteOptions::new(Format::Solutions(SolutionsFormat::Sparkles), &rows)
    };
    write(Source::Select(cursor), options, &mut writer).map(|s| s.expect("cursor statistics"))
}

/// Stream graph rows in the native document. Default graph rows are represented
/// as quads with a null graph, so mixed graph output needs no partition buffer.
pub fn write_cursor_graph_native_json(
    cursor: &mut super::GraphCursor,
    mut writer: impl Write,
    send: Option<usize>,
    metadata: Option<NativeJsonMetadata<'_>>,
) -> Result<super::CursorStats> {
    let rows = RowCount::new();
    let options = WriteOptions {
        send,
        metadata,
        ..WriteOptions::new(Format::Solutions(SolutionsFormat::Sparkles), &rows)
    };
    write(Source::Graph(cursor), options, &mut writer).map(|s| s.expect("cursor statistics"))
}

/// Jena's wire formats stream one statement at a time. RDF/JSON groups objects
/// by subject and predicate; reserve its retained representation before insertion.
pub fn write_cursor_jena_graph(
    cursor: &mut super::GraphCursor,
    format: crate::jena_formats::JenaFormat,
    mut output: impl Write,
    send: Option<usize>,
) -> Result<super::CursorStats> {
    let rows = RowCount::new();
    let options = WriteOptions {
        send,
        ..WriteOptions::new(Format::Jena(format), &rows)
    };
    write(Source::Graph(cursor), options, &mut output).map(|s| s.expect("cursor statistics"))
}

struct NativeJson<'a> {
    r: &'a QueryResult,
    n: usize,
    commit: Option<u64>,
    metadata: Option<NativeJsonMetadata<'a>>,
    started: Instant,
    sent: &'a Cell<u64>,
    failure: &'a RefCell<Option<Error>>,
}

impl Serialize for NativeJson<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let r = self.r;
        let mut map = s.serialize_map(None)?;
        map.serialize_entry("queryType", &r.kind)?;
        match r.kind {
            QueryKind::Select => {
                map.serialize_entry("vars", &r.variables())?;
                map.serialize_entry(
                    "rows",
                    &NativeRows {
                        r,
                        n: self.n,
                        sent: self.sent,
                        failure: self.failure,
                    },
                )?;
            }
            QueryKind::Ask => map.serialize_entry("boolean", &r.boolean)?,
            _ => {
                let rows = NativeGraphRows {
                    r,
                    n: self.n,
                    sent: self.sent,
                };
                map.serialize_entry(
                    if r.inner.named_graphs {
                        "quads"
                    } else {
                        "triples"
                    },
                    &rows,
                )?;
            }
        }
        if let Err(error) = r.inner.ctx.check_memory_failure() {
            return Err(native_refusal::<S::Error>(self.failure, error));
        }
        let mut timing = r.timing.clone();
        if self.metadata.is_some() {
            timing.serialize_ms = self.started.elapsed().as_secs_f64() * 1000.0;
            timing.total_ms += timing.serialize_ms;
        }
        map.serialize_entry(
            "meta",
            &NativeMeta {
                total_rows: r.len(),
                sent_rows: self.n,
                timing: &timing,
                plan: &r.inner.plan,
                memory: NativeMemory {
                    peak_bytes: r.mem_peak_bytes,
                    granted_bytes: r.inner.ctx.grant().map(|g| g.peak()),
                },
                rows_produced: r.rows_produced,
                commit: self.metadata.as_ref().map(|m| m.commit).or(self.commit),
                dataset_id: self.metadata.as_ref().map(|m| m.dataset_id),
                io: self
                    .metadata
                    .as_ref()
                    .and_then(|m| m.io)
                    .map(|p| p.report()),
                read_receipt: self
                    .metadata
                    .as_ref()
                    .and_then(|m| m.settled_receipt(r.cut_at(self.n), r.is_partial())),
            },
        )?;
        map.end()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeMeta<'a> {
    total_rows: usize,
    sent_rows: usize,
    timing: &'a super::Timing,
    plan: &'a super::PlanInfo,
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeMemory {
    peak_bytes: u64,
    /// the most the query held of the server's memory pool
    #[serde(skip_serializing_if = "Option::is_none")]
    granted_bytes: Option<u64>,
}

struct NativeRows<'a> {
    r: &'a QueryResult,
    n: usize,
    sent: &'a Cell<u64>,
    failure: &'a RefCell<Option<Error>>,
}

impl Serialize for NativeRows<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.n))?;
        // the terms of a small answer lie on scattered vocabulary pages: overlap their
        // cold reads as the other result writers do
        let ahead = self.n.min(DECODE_ROWS).min(self.r.inner.table.len());
        if ahead >= 2 && crate::index::io_hints() {
            prefetch_answer(self.r, ahead)
                .map_err(|error| native_refusal::<S::Error>(self.failure, error))?;
        }
        let mut row = output::ScratchRow::new(self.r)
            .map_err(|error| native_refusal::<S::Error>(self.failure, error))?;
        for i in 0..self.n {
            let terms = row
                .load(i)
                .map_err(|error| native_refusal::<S::Error>(self.failure, error))?;
            seq.serialize_element(&NativeRow { terms })?;
            self.sent.set(self.sent.get() + 1);
        }
        seq.end()
    }
}

struct NativeRow<'a> {
    terms: &'a [Option<Term>],
}

impl Serialize for NativeRow<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.terms.len()))?;
        for term in self.terms {
            seq.serialize_element(&term.as_ref().map(|t| NativeTerm(t.as_ref())))?;
        }
        seq.end()
    }
}

fn native_refusal<E: serde::ser::Error>(failure: &RefCell<Option<Error>>, error: Error) -> E {
    // No payload or account is dropped while this short local borrow is held.
    let mut first = failure.borrow_mut();
    if first.is_none() {
        *first = Some(error);
    }
    E::custom("query output refused")
}

mod output;

struct NativeGraphRows<'a> {
    r: &'a QueryResult,
    n: usize,
    sent: &'a Cell<u64>,
}

impl Serialize for NativeGraphRows<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.n.min(self.r.len())))?;
        let rows = self
            .r
            .inner
            .triples
            .iter()
            .map(source::Statement::Triple)
            .chain(self.r.inner.quads.iter().map(source::Statement::Quad));
        for row in rows.take(self.n) {
            seq.serialize_element(&NativeStatement(row, self.r.inner.named_graphs))?;
            self.sent.set(self.sent.get() + 1);
        }
        seq.end()
    }
}

/// One statement in the array selected before the first result is read.
struct NativeStatement<'a>(source::Statement<'a>, bool);

impl Serialize for NativeStatement<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let q = match self.0 {
            source::Statement::Triple(t) => t.as_ref().in_graph(oxrdf::GraphNameRef::DefaultGraph),
            source::Statement::Quad(q) => q.as_ref(),
        };
        let subject = NativeTerm(q.subject.into());
        let predicate = NativeTerm(q.predicate.into());
        let object = NativeTerm(q.object);
        if !self.1 {
            debug_assert!(q.graph_name.is_default_graph());
            return [subject, predicate, object].serialize(s);
        }
        let graph = match q.graph_name {
            oxrdf::GraphNameRef::NamedNode(n) => Some(NativeTerm(n.into())),
            oxrdf::GraphNameRef::BlankNode(b) => Some(NativeTerm(b.into())),
            oxrdf::GraphNameRef::DefaultGraph => None,
        };
        (subject, predicate, object, graph).serialize(s)
    }
}

fn native_graph_header(named_graphs: bool) -> &'static [u8] {
    if named_graphs {
        b",\"quads\":["
    } else {
        b",\"triples\":["
    }
}

struct NativeTerm<'a>(oxrdf::TermRef<'a>);

impl Serialize for NativeTerm<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use oxrdf::TermRef;
        let mut map = s.serialize_map(None)?;
        match self.0 {
            TermRef::NamedNode(n) => {
                map.serialize_entry("type", "uri")?;
                map.serialize_entry("value", n.as_str())?;
            }
            TermRef::BlankNode(b) => {
                map.serialize_entry("type", "bnode")?;
                map.serialize_entry("value", b.as_str())?;
            }
            TermRef::Literal(l) => {
                map.serialize_entry("type", "literal")?;
                map.serialize_entry("value", l.value())?;
                if let Some(lang) = l.language() {
                    map.serialize_entry("xml:lang", lang)?;
                    if let Some(d) = l.direction() {
                        map.serialize_entry(
                            "its:dir",
                            match d {
                                oxrdf::BaseDirection::Ltr => "ltr",
                                oxrdf::BaseDirection::Rtl => "rtl",
                            },
                        )?;
                    }
                } else if l.datatype() != oxrdf::vocab::xsd::STRING {
                    map.serialize_entry("datatype", l.datatype().as_str())?;
                }
            }
            TermRef::Triple(t) => {
                #[derive(Serialize)]
                struct TripleValue<'a> {
                    subject: NativeTerm<'a>,
                    predicate: NativeTerm<'a>,
                    object: NativeTerm<'a>,
                }
                let t = t.as_ref();
                map.serialize_entry("type", "triple")?;
                map.serialize_entry(
                    "value",
                    &TripleValue {
                        subject: NativeTerm(t.subject.into()),
                        predicate: NativeTerm(t.predicate.into()),
                        object: NativeTerm(t.object),
                    },
                )?;
            }
        }
        map.end()
    }
}

pub fn term_json(t: &Term) -> J {
    match t {
        Term::NamedNode(n) => json!({"type": "uri", "value": n.as_str()}),
        Term::BlankNode(b) => json!({"type": "bnode", "value": b.as_str()}),
        Term::Literal(l) => {
            let mut o = serde_json::Map::new();
            o.insert("type".into(), "literal".into());
            o.insert("value".into(), l.value().into());
            if let Some(lang) = l.language() {
                o.insert("xml:lang".into(), lang.into());
                if let Some(d) = l.direction() {
                    o.insert(
                        "its:dir".into(),
                        match d {
                            oxrdf::BaseDirection::Ltr => "ltr",
                            oxrdf::BaseDirection::Rtl => "rtl",
                        }
                        .into(),
                    );
                }
            } else if l.datatype() != oxrdf::vocab::xsd::STRING {
                o.insert("datatype".into(), l.datatype().as_str().into());
            }
            J::Object(o)
        }
        Term::Triple(t) => json!({
            "type": "triple",
            "value": {
                "subject": term_json(&t.subject.clone().into()),
                "predicate": term_json(&Term::NamedNode(t.predicate.clone())),
                "object": term_json(&t.object),
            }
        }),
    }
}

/// The retained `application/x-sparkles+json` document (see docs/API.md).
/// Its final encoded bytes retain their original actual query account.
pub fn sparkles_json(r: &QueryResult, send: Option<usize>) -> Result<super::output::OwnedJson> {
    sparkles_document(r, send, None)
}

/// The same document with an explicit commit in its existing metadata object.
/// This avoids an unowned parse-and-mutate copy at the asking-pipeline boundary.
pub fn sparkles_json_with_commit(
    r: &QueryResult,
    send: Option<usize>,
    commit: u64,
) -> Result<super::output::OwnedJson> {
    sparkles_document(r, send, Some(commit))
}

/// The same document with an explicit commit as an independent application value.
/// It holds no query credit, as `sparkles_json` did before results became retained
/// owners. Use it only where a consumer still needs a `serde_json::Value`. It is
/// built directly from the document's serializer on a grown stack, so nesting
/// that the engine accepts is not cut off by a parser recursion limit.
pub fn sparkles_json_application_value(
    r: &QueryResult,
    send: Option<usize>,
    commit: u64,
) -> Result<J> {
    let failure = RefCell::new(None);
    let value = super::depth::with_stack(crate::nesting::MAX_TRIPLE_TERMS, || {
        serde_json::to_value(NativeJson {
            r,
            n: send.map_or(r.len(), |n| n.min(r.len())),
            commit: Some(commit),
            metadata: None,
            started: Instant::now(),
            sent: &Cell::new(0),
            failure: &failure,
        })
    });
    if let Some(error) = failure.into_inner() {
        return Err(error);
    }
    value.map_err(|e| Error::invalid(e.to_string()))
}

fn sparkles_document(
    r: &QueryResult,
    send: Option<usize>,
    commit: Option<u64>,
) -> Result<super::output::OwnedJson> {
    let failure = RefCell::new(None);
    let document = super::depth::with_stack(crate::nesting::MAX_TRIPLE_TERMS, || {
        r.output_budget().json(&NativeJson {
            r,
            n: send.map_or(r.len(), |n| n.min(r.len())),
            commit,
            metadata: None,
            started: Instant::now(),
            sent: &Cell::new(0),
            failure: &failure,
        })
    });
    if let Some(error) = failure.into_inner() {
        return Err(error);
    }
    document
}

#[cfg(test)]
mod application_value_tests {
    use super::*;

    fn nested(depth: usize) -> QueryResult {
        let store = crate::store::Store::in_memory(Default::default());
        let mut term = "<urn:a>".to_string();
        for _ in 0..depth {
            term = format!("<<( <urn:s> <urn:p> {term} )>>");
        }
        let data = format!("<urn:x> <urn:q> {term} .");
        store
            .load(&[crate::io::Source::from_bytes(
                data.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        crate::sparql::query(
            store.snapshot(),
            "SELECT ?t WHERE { ?x <urn:q> ?t }",
            &Default::default(),
        )
        .unwrap()
    }

    #[test]
    fn application_value_matches_the_retained_document() {
        let r = nested(2);
        let value = sparkles_json_application_value(&r, None, 7).unwrap();
        let document = sparkles_json_with_commit(&r, None, 7).unwrap();
        let parsed: J = serde_json::from_str(document.as_str()).unwrap();
        // Timings differ, and the document prints a float that the value keeps
        // at full precision, so every timing member is left out.
        fn untimed(v: &mut J) {
            match v {
                J::Object(map) => {
                    map.retain(|key, _| key != "timing" && key != "elapsedMs" && key != "timeMs");
                    map.values_mut().for_each(untimed);
                }
                J::Array(items) => items.iter_mut().for_each(untimed),
                _ => {}
            }
        }
        let strip = |mut v: J| {
            untimed(&mut v);
            v
        };
        assert_eq!(strip(value), strip(parsed));
    }

    #[test]
    fn deep_triple_terms_build_an_application_value_past_the_parser_limit() {
        let r = nested(64);
        let document = sparkles_json_with_commit(&r, None, 7).unwrap();
        // A parser stops at its recursion limit for this accepted nesting.
        assert!(serde_json::from_str::<J>(document.as_str()).is_err());
        let value = sparkles_json_application_value(&r, None, 7).unwrap();
        assert_eq!(value["meta"]["commit"], 7);
    }
}

#[cfg(test)]
mod buffered_tests {
    use super::*;

    /// The writers of a small answer check only memory failures, so the prefetch entry
    /// is where a query cancelled after it ran is refused before it serializes. The test
    /// calls it directly, because the I/O hints that enable it are process-wide.
    #[test]
    fn small_answer_cancelled_after_execution_refuses_to_serialize() {
        let store = crate::store::Store::in_memory(Default::default());
        let r = crate::sparql::query(
            store.snapshot(),
            "SELECT ?s WHERE { VALUES ?s { <urn:a> <urn:b> } }",
            &Default::default(),
        )
        .unwrap();
        assert_eq!(r.len(), 2);
        assert!(prefetch_answer(&r, 2).is_ok());
        r.inner
            .ctx
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(prefetch_answer(&r, 2), Err(Error::Cancelled)));
    }

    /// Writing an eager answer charges the writer's buffer on the query's fast memory
    /// account, so a plain query still never creates the query ledger, whose charges
    /// cost a lock each.
    #[test]
    fn an_eager_writer_keeps_the_fast_memory_account() {
        let store = crate::store::Store::in_memory(Default::default());
        let r = crate::sparql::query(
            store.snapshot(),
            "SELECT ?s WHERE { VALUES ?s { <urn:a> <urn:b> } }",
            &Default::default(),
        )
        .unwrap();
        assert!(!r.inner.ctx.has_ledger());
        for fmt in [
            SolutionsFormat::Json,
            SolutionsFormat::Tsv,
            SolutionsFormat::Sparkles,
        ] {
            let mut out = Vec::new();
            write_solutions(&r, fmt, &mut out, None).unwrap();
            assert!(!out.is_empty());
            assert!(!r.inner.ctx.has_ledger(), "{fmt:?}");
        }
    }

    /// A writer that takes `room` bytes and refuses the write that would pass them, as
    /// the response writer does at the result-size budget.
    struct Capped {
        out: Vec<u8>,
        room: usize,
    }

    impl Write for Capped {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.out.len() + b.len() > self.room {
                return Err(std::io::Error::other("over the budget"));
            }
            self.out.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Rows of `row` bytes written a few bytes at a time and counted after each, as the
    /// serializers do.
    fn rows(n: u64, row: usize) -> impl FnMut(&mut RowOut<'_>, &Cell<u64>) -> Result<()> {
        move |w, staged| {
            for i in 0..n {
                let line = format!("{i:0>width$}\n", width = row - 1);
                for piece in line.as_bytes().chunks(7) {
                    w.write_all(piece).map_err(io)?;
                }
                staged.set(staged.get() + 1);
            }
            Ok(())
        }
    }

    #[test]
    fn the_output_is_whole_and_every_row_counted() {
        let mut out = Vec::new();
        let sent = RowCount::new();
        write_buffered(&mut out, &sent, None, &mut rows(5000, 40)).unwrap();
        assert_eq!(out.len(), 5000 * 40);
        assert_eq!(sent.get(), 5000);
        // a piece longer than the buffer goes through as it is
        let mut out = Vec::new();
        let sent = RowCount::new();
        write_buffered(&mut out, &sent, None, &mut rows(3, OUTPUT_BUFFER * 2 + 5)).unwrap();
        assert_eq!(out.len(), 3 * (OUTPUT_BUFFER * 2 + 5));
        assert_eq!(sent.get(), 3);
    }

    #[test]
    fn a_writer_that_stops_partway_has_exactly_the_rows_counted() {
        for room in [100, OUTPUT_BUFFER - 1, OUTPUT_BUFFER * 3 + 17, 150_000] {
            let mut w = Capped {
                out: Vec::new(),
                room,
            };
            let sent = RowCount::new();
            assert!(write_buffered(&mut w, &sent, None, &mut rows(5000, 40)).is_err());
            assert!(w.out.len() <= room);
            let whole = w.out.iter().filter(|&&b| b == b'\n').count() as u64;
            assert_eq!(sent.get(), whole, "{room}");
        }
    }

    /// A writer that takes at most `step` bytes a call, `room` bytes in all, and then
    /// fails, as a response writer filling its chunk and then losing its client does.
    struct Short {
        out: Vec<u8>,
        step: usize,
        room: usize,
    }

    impl Write for Short {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let n = b.len().min(self.step).min(self.room - self.out.len());
            if n == 0 {
                return Err(std::io::Error::other("the client went away"));
            }
            self.out.extend_from_slice(&b[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_writer_that_takes_part_and_then_fails_has_its_whole_rows_counted() {
        for (step, room) in [(100, 100), (37, 1000), (4096, 10_000), (1, 333)] {
            let mut w = Short {
                out: Vec::new(),
                step,
                room,
            };
            let sent = RowCount::new();
            assert!(write_buffered(&mut w, &sent, None, &mut rows(5000, 40)).is_err());
            assert_eq!(w.out.len(), room);
            let whole = w.out.iter().filter(|&&b| b == b'\n').count() as u64;
            assert_eq!(sent.get(), whole, "{step} {room}");
        }
    }

    #[test]
    fn rdf_json_counts_its_triples_only_once_they_are_written() {
        use crate::io::{RdfFormat as In, Source};
        use crate::jena_formats::JenaFormat;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<http://ex.org/s> <http://ex.org/p> \"o\" .\n".to_vec(),
                In::NTriples,
                None,
            )])
            .unwrap();
        let r = super::super::query(
            store.snapshot(),
            "CONSTRUCT WHERE { ?s ?p ?o }",
            &Default::default(),
        )
        .unwrap();
        let mut short = Short {
            out: Vec::new(),
            step: 1,
            room: 1,
        };
        let sent = RowCount::new();
        assert!(write_jena_rows(&r, JenaFormat::RdfJson, &mut short, &sent).is_err());
        assert_eq!(short.out, b"{");
        assert_eq!(sent.get(), 0);
        let sent = RowCount::new();
        write_jena_rows(&r, JenaFormat::RdfJson, Vec::new(), &sent).unwrap();
        assert_eq!(sent.get(), 1);
    }

    /// A writer that takes everything and fails on its flush.
    struct FailFlush(Vec<u8>);

    impl Write for FailFlush {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("flush failed"))
        }
    }

    #[test]
    fn rdf_json_counts_each_subject_the_writer_took() {
        use crate::io::{RdfFormat as In, Source};
        use crate::jena_formats::{JenaFormat, RdfWriter};
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<http://ex.org/a> <http://ex.org/p> \"1\" .\n\
                  <http://ex.org/a> <http://ex.org/p> \"2\"@en .\n\
                  <http://ex.org/a> <http://ex.org/q> _:b .\n\
                  _:b <http://ex.org/p> <http://ex.org/a> .\n"
                    .to_vec(),
                In::NTriples,
                None,
            )])
            .unwrap();
        let r = super::super::query(
            store.snapshot(),
            "CONSTRUCT WHERE { ?s ?p ?o }",
            &Default::default(),
        )
        .unwrap();
        // the document is the one `finish` writes from the whole map
        let mut whole = Vec::new();
        let sent = RowCount::new();
        write_jena_rows(&r, JenaFormat::RdfJson, &mut whole, &sent).unwrap();
        assert_eq!(sent.get(), 4);
        let mut plain = RdfWriter::new(JenaFormat::RdfJson, Vec::new());
        for t in &r.inner.triples {
            plain.triple(t).unwrap();
        }
        assert_eq!(plain.finish().unwrap(), whole);
        let doc: serde_json::Value = serde_json::from_slice(&whole).unwrap();
        assert_eq!(doc.as_object().unwrap().len(), 2);
        // a flush that fails after the whole document leaves every triple counted
        let mut late = FailFlush(Vec::new());
        let sent = RowCount::new();
        assert!(write_jena_rows(&r, JenaFormat::RdfJson, &mut late, &sent).is_err());
        assert_eq!(late.0, whole);
        assert_eq!(sent.get(), 4);
        // a writer that stops partway counts the subjects whose bytes it took: the blank
        // subject sorts first and has one triple
        let (key, preds) = doc.as_object().unwrap().iter().next().unwrap();
        assert!(key.starts_with("_:"));
        let first_end = 1 + serde_json::to_string(key).unwrap().len() + 1 + preds.to_string().len();
        for (room, counted) in [(first_end - 1, 0), (first_end, 1), (whole.len() - 1, 4)] {
            let mut w = Short {
                out: Vec::new(),
                step: 5,
                room,
            };
            let sent = RowCount::new();
            assert!(write_jena_rows(&r, JenaFormat::RdfJson, &mut w, &sent).is_err());
            assert_eq!(w.out, whole[..room]);
            assert_eq!(sent.get(), counted, "{room}");
        }
    }

    #[test]
    fn a_serializer_that_fails_leaves_what_it_wrote() {
        let mut out = Vec::new();
        let sent = RowCount::new();
        let mut f = |w: &mut RowOut<'_>, staged: &Cell<u64>| -> Result<()> {
            w.write_all(b"row\n").map_err(io)?;
            staged.set(staged.get() + 1);
            w.write_all(b"half").map_err(io)?;
            Err(Error::invalid("stopped"))
        };
        assert!(write_buffered(&mut out, &sent, None, &mut f).is_err());
        assert_eq!(out, b"row\nhalf");
        assert_eq!(sent.get(), 1);
    }
}

#[cfg(test)]
mod output_boundary_tests;

#[cfg(test)]
mod chunk_ownership_tests;

#[cfg(test)]
mod cache_tests;

#[cfg(test)]
mod direct_wire_tests;

#[cfg(test)]
mod prefix_tests {
    use super::*;
    use crate::sparql::{CursorOptions, QueryCursor, QueryOptions, select_cursor};
    use crate::store::Store;

    fn open(text: &str, options: &QueryOptions) -> QueryCursor {
        let store = Store::in_memory(Default::default());
        select_cursor(
            store.snapshot(),
            text,
            options,
            &CursorOptions {
                batch_rows: 4,
                ..Default::default()
            },
        )
        .unwrap()
    }

    #[derive(Default)]
    struct ShortWriter {
        bytes: Vec<u8>,
        flushes: usize,
        fail_after: Option<usize>,
    }

    impl Write for ShortWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let left = self.fail_after.unwrap_or(usize::MAX) - self.bytes.len();
            if left == 0 {
                return Err(std::io::Error::other("suffix sink failed"));
            }
            let n = left.min(bytes.len()).min(3);
            self.bytes.extend_from_slice(&bytes[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    const QUERY: &str = r#"SELECT ?x ?unbound { VALUES ?x { 1 2 "é<&"@fr 4 <urn:q> 6 7 8 9 } }"#;

    #[test]
    fn one_document_across_decoded_batch_and_wire_rows() {
        for fmt in [
            SolutionsFormat::Json,
            SolutionsFormat::Xml,
            SolutionsFormat::Tsv,
            SolutionsFormat::Csv,
        ] {
            let mut cursor = open(QUERY, &Default::default());
            let batch = cursor.next_batch().unwrap().unwrap();
            assert_eq!(batch.len(), 4);
            let second = batch.row(1).unwrap();
            let third = batch.row(2).unwrap();
            let mut out = ShortWriter::default();
            let stats = write_cursor_solutions_with_prefix(
                &mut cursor,
                fmt,
                &mut out,
                1,
                |_| Ok(second.values()),
                std::iter::once(third),
                Some((batch, 3)),
            )
            .unwrap();
            assert_eq!(stats.emitted_rows, 9);
            assert_eq!(out.flushes, 1);
            let mut expected = Vec::new();
            let mut reference = open(&format!("{QUERY} OFFSET 1"), &Default::default());
            write_cursor_solutions(&mut reference, fmt, &mut expected, None).unwrap();
            assert_eq!(out.bytes, expected, "{fmt:?}");
        }
    }

    #[test]
    fn suffix_failure_stops_before_the_next_pull() {
        for limit in [0, 13] {
            let mut cursor = open(QUERY, &Default::default());
            let batch = cursor.next_batch().unwrap().unwrap();
            let mut out = ShortWriter {
                fail_after: Some(limit),
                ..Default::default()
            };
            let err = write_cursor_solutions_with_prefix(
                &mut cursor,
                SolutionsFormat::Json,
                &mut out,
                0,
                |_| unreachable!(),
                std::iter::empty(),
                Some((batch, 1)),
            )
            .unwrap_err();
            assert!(err.to_string().contains("suffix sink failed"));
            assert_eq!(out.bytes.len(), limit);
            assert_eq!(cursor.stats().emitted_rows, 4);
            assert_eq!(cursor.status(), crate::sparql::CursorStatus::Failed);
        }
    }

    #[test]
    fn prefix_writer_respects_exhausted_query_credit() {
        let mut cursor = open(
            QUERY,
            &QueryOptions {
                max_memory_bytes: Some(4 << 20),
                ..Default::default()
            },
        );
        let batch = cursor.next_batch().unwrap().unwrap();
        let context = cursor.output_ctx();
        let held = cursor.charge(context.memory_room()).unwrap();
        assert_eq!(context.memory_room(), 0);
        let mut out = Vec::new();
        assert!(matches!(
            write_cursor_solutions_with_prefix(
                &mut cursor,
                SolutionsFormat::Json,
                &mut out,
                0,
                |_| unreachable!(),
                std::iter::empty(),
                Some((batch, 1)),
            ),
            Err(Error::BudgetExceeded(_))
        ));
        assert!(out.is_empty());
        drop(held);
        assert!(context.memory_room() > 0);
    }

    #[test]
    fn cancelled_prefix_is_refused_before_output() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut cursor = open(
            QUERY,
            &QueryOptions {
                cancel: Some(flag.clone()),
                ..Default::default()
            },
        );
        let batch = cursor.next_batch().unwrap().unwrap();
        flag.store(true, Ordering::Relaxed);
        let mut out = Vec::new();
        assert!(matches!(
            write_cursor_solutions_with_prefix(
                &mut cursor,
                SolutionsFormat::Tsv,
                &mut out,
                0,
                |_| unreachable!(),
                std::iter::empty(),
                Some((batch, 1)),
            ),
            Err(Error::Cancelled)
        ));
        assert!(out.is_empty());
    }
}
