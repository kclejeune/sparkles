//! A SERVICE leaf (`silent: false` and `silent: true`), read from its endpoint under the
//! query's memory budget (item 829).
//!
//! For a non-`SILENT` SERVICE, a remote endpoint's response is parsed as it arrives, so
//! the operator holds one output batch and the parser's buffer between pulls, never the
//! whole answer. A query endpoint of this process is opened as a cursor of its own under
//! the same policy as the caller, and the operator pulls one of its batches per batch. A
//! cached answer is read from the cache entry, which the operator holds under a charge
//! while it reads it, since the cache may evict the entry meanwhile.
//!
//! For a `SILENT` SERVICE, SPARQL 1.1 Federation requires replacing any remote or local
//! endpoint error — including a mid-stream truncation or parse failure after rows have
//! arrived — with a single empty solution. The operator therefore drains remote and local
//! sources into a memory-charged buffer before emitting its first row (reporting
//! `fullInputBeforeOutput`), drops any partial buffer and cache copy on endpoint failure,
//! and emits one empty binding row. When the query may spill, a cursor writes the
//! buffered rows to a spill file before they take half of the room the query has left,
//! and reads them back a frame at a time once the answer has ended. The terms of the rows
//! stay in memory, as they do for every operator that spills. An error of the spill file
//! is the query's own and SILENT does not hide it. Local control errors (`Cancelled`,
//! `Timeout`, `NotPermitted`, `BudgetExceeded`, and strict cursor refusals from an
//! in-process callee) are never suppressed. A cache hit is already complete and streams
//! directly.
//!
//! Nothing happens before the first pull, because operators are also built only to see
//! whether an EXISTS pattern streams. The request, the policy checks and the endpoint's
//! errors all come at the first pull, as they come when an eager run reaches the node.
//!
//! The endpoint's blank nodes are its own. One map for the whole answer gives each label
//! one new blank node of this query, across batches, as one eager call does.
//!
//! Three things differ from an eager run for non-`SILENT` SERVICE. A failure after rows
//! were emitted fails the cursor, as any streamed failure does. A response is cached only
//! when it has been read to its end, so a consumer that stops early leaves nothing in the
//! cache, and a copy that grows past the largest entry the cache keeps, or past what the
//! query's budget holds beside the answer, is dropped as it grows. And the outbound
//! timeout counts from the start of the request, while the query's deadline leaves out
//! the time a consumer keeps the cursor waiting, so a slow consumer can expire a remote
//! transfer that an eager run would finish.
//!
//! A JSON response whose results come before its head streams too, under both cursor
//! policies. Its solutions hold the variables of the operator, and the head and the end of
//! the response are checked when they arrive, so a head that does not declare a bound
//! variable, or a response cut short, fails the cursor after the rows it emitted.
use super::{Buffer, CursorOptions, FallbackPolicy, PendingBuffer, QueryCursor, merge};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::sparql::ctx::{Charge, Ctx, OwnedCharge};
use crate::sparql::enhancer::CacheMode;
use crate::sparql::exec::{
    LocalCall, RemoteAnswer, ServiceSolution, fill_cached_service_row, fill_service_solution_row,
    map_service_columns, service_cache_spec, service_endpoint,
};
use crate::sparql::plan::{Kind, Node, PathEnd};
use crate::sparql::query_memory::QueryMemoryLease;
use crate::sparql::svccache::{Parts, Rows, ServiceKey, Slice};
use crate::sparql::table::{Materialized, Table, VarId};
use crate::spill::{FRAME_ROWS, QuerySpill, SpillKind, SpillReader, SpillWriter};
use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Whether a plan node runs as a native SERVICE cursor (both `silent: false` and
/// `silent: true`, reading no plan input).
pub(super) fn eligible(node: &Node) -> bool {
    matches!(node.kind, Kind::Service { .. }) && node.children.is_empty()
}

/// Plan explanation for a `SILENT` SERVICE cursor, which buffers its answer under the
/// memory budget before emitting rows so mid-stream endpoint errors become one empty
/// solution.
pub(super) const SILENT_REASON: &str = "Service (SILENT) buffers its answer under the memory budget before output so an endpoint error becomes one empty solution";

/// Largest chunk pulled per step while draining a `SILENT` SERVICE into its buffer.
const SILENT_CHUNK_MAX: usize = 4096;

/// The fewest rows in a frame of a spilled `SILENT` answer.
const SPOOL_FRAME_MIN: usize = 64;

/// Errors that `SILENT` SERVICE must propagate rather than suppress into an empty row,
/// matching [`crate::sparql::ctx::Ctx`] sticky refusal classification plus `NotPermitted`.
pub(crate) fn is_non_suppressible(err: &Error) -> bool {
    matches!(
        err,
        Error::Cancelled | Error::Timeout | Error::NotPermitted(_) | Error::BudgetExceeded(_)
    ) || matches!(err, Error::Unsupported(m) if m.starts_with(super::REFUSAL))
        || crate::sparql::extensions::is_unconfigured(err)
        || matches!(
            err,
            Error::Component(component)
                if component
                    .source
                    .as_ref()
                    .and_then(|source| source.downcast_ref::<sparkles_budget::ParentRefused>())
                    .is_some()
        )
}

/// Output of eagerly collecting a `SERVICE` leaf through the unified streaming reader:
/// either a fast-charged table (non-`SILENT`, cached, or empty) or a directly transferred
/// `QueryMemoryLease` from `drain_silent` (avoiding double materialization).
pub(in crate::sparql) enum EagerServiceOutput<'ctx> {
    Fast(Table, Charge<'ctx>),
    Lease(Table, QueryMemoryLease),
}

pub(super) struct Service<'a> {
    endpoint: PathEnd,
    query: Cow<'a, str>,
    silent: bool,
    cache: CacheMode,
    /// what the cached request keys its entry by (see [`ServiceKey`])
    key: Option<Cow<'a, ServiceKey>>,
    vars: Cow<'a, [VarId]>,
    /// the names of `vars`, as the endpoint's solutions name their variables
    names: Vec<String>,
    /// query-memory charge covering `names` when copied for eager collection
    _plan_charge: Option<OwnedCharge>,
    /// the policy an in-process call runs under
    fallback: FallbackPolicy,
    /// whether the caller always drains to EOF (eager collection), so a cached copy is
    /// kept through LIMIT rather than dropped early to avoid waiting on the response tail
    drain_to_eof: bool,
    opened: bool,
    source: Option<Source>,
    /// Charged answer buffered for `SILENT` SERVICE (either the complete drained rows or
    /// the single empty solution produced when a suppressible endpoint error occurred).
    buffered: PendingBuffer,
    /// The complete answer of a `SILENT` SERVICE that outgrew its memory.
    replay: Option<Replay>,
    /// The bytes written to that answer's spill file.
    pub(super) spilled: u64,
    /// the blank node of this query for each label of the endpoint's answer
    bnodes: FxHashMap<String, Id>,
}

enum Source {
    Remote {
        answer: Box<RemoteAnswer>,
        /// the copy of the answer read so far, for the cache once it has all of it
        tee: Option<Tee>,
        /// what the answer gave after the solutions a LIMIT asks for, read ahead to
        /// learn whether the response ended cleanly there: `Some(None)` for its end
        peeked: Option<Option<Result<sparesults::QuerySolution>>>,
    },
    Local {
        /// Declared before `hold`, so that the call ends before its hold is released.
        cursor: Box<QueryCursor>,
        /// the callee's batch being read, and the next row of it
        batch: Option<(super::QueryBatch, usize)>,
        /// the caller's pauses when the call opened, which its deadline counts
        paused: u64,
        _hold: Option<Box<dyn std::any::Any + Send + Sync>>,
    },
    Cached {
        rows: Arc<Rows>,
        /// the column of `rows` of each of the operator's variables
        cols: Vec<Option<usize>>,
        at: usize,
        /// The entry's bytes, which the query holds for as long as it reads the entry.
        _charge: OwnedCharge,
    },
}

/// The rows of a `SILENT` answer on their way to a spill file.
struct Spool {
    writer: SpillWriter,
    _scratch: OwnedCharge,
}

impl Spool {
    fn new(ctx: &Arc<Ctx>, query: &Arc<QuerySpill>, width: usize) -> Result<Self> {
        let room = ctx.memory_room() / 4;
        let mut rows = FRAME_ROWS;
        while rows > SPOOL_FRAME_MIN && query.frame_writer_bytes(width, rows) > room {
            rows /= 2;
        }
        let scratch = OwnedCharge::new(ctx, query.frame_writer_bytes(width, rows))?;
        // The kind only has to match between the writer and the reader of one file. A
        // kind of its own would change the format.
        let mut writer = query.create_charged(ctx, SpillKind::JoinPartition, width)?;
        writer.set_frame_rows(rows);
        Ok(Self {
            writer,
            _scratch: scratch,
        })
    }

    fn write(&mut self, ctx: &Ctx, table: &Table) -> Result<()> {
        for at in (0..table.len).step_by(FRAME_ROWS) {
            ctx.check()?;
            let end = table.len.min(at + FRAME_ROWS);
            let columns: Vec<&[Id]> = table.cols.iter().map(|c| &c[at..end]).collect();
            self.writer.write(&columns, end - at)?;
        }
        Ok(())
    }

    fn finish(self, ctx: &Arc<Ctx>) -> Result<Replay> {
        let run = Arc::new(self.writer.finish()?);
        Ok(Replay {
            reader: run.reader()?,
            charge: OwnedCharge::new(ctx, 0)?,
        })
    }
}

/// A spilled answer being read back.
struct Replay {
    reader: SpillReader,
    /// The reader's buffer, and a frame while it is decoded.
    charge: OwnedCharge,
}

impl Replay {
    fn next(&mut self, ctx: &Arc<Ctx>, vars: &[VarId]) -> Result<Option<Buffer>> {
        ctx.check()?;
        let Self { reader, charge } = self;
        let Some((cols, len)) = reader.next_frame_with(|bytes| charge.resize(bytes))? else {
            return Ok(None);
        };
        let table = Table {
            vars: vars.to_vec(),
            cols,
            len,
            sorted: Vec::new(),
        };
        // The rows keep the part of the frame's credit that admitted them, so they are
        // never charged a second time.
        let held = super::capacity_bytes(&table);
        charge.resize(reader.buffer_capacity().saturating_add(held))?;
        let charge = charge.split(held)?;
        Ok(Some(Buffer { table, charge }))
    }
}

/// A charged copy of a remote answer, kept while it is small enough to be cached.
struct Tee {
    key: String,
    /// the parts of `key`, and the slice of the request it copies
    parts: Parts,
    slice: Slice,
    rows: Rows,
    /// `rows.bytes()`, the cache's weight of the copy, kept as rows arrive
    bytes: u64,
    /// the largest entry the cache keeps, with its key
    limit: u64,
    /// what the copy's rows and names keep allocated, by `Rows::retained_row_bytes`
    retained: u64,
    charge: OwnedCharge,
}

impl Tee {
    fn new(ctx: &Arc<Ctx>, key: String, limit: u64) -> Result<Self> {
        let rows = Rows {
            vars: Vec::new(),
            rows: Vec::new(),
        };
        let retained = rows.retained_bytes();
        let charge = OwnedCharge::new(ctx, retained.saturating_add(key.capacity() as u64))?;
        Ok(Self {
            key,
            parts: Parts::default(),
            slice: Slice::ALL,
            rows,
            bytes: 64,
            limit,
            retained,
            charge,
        })
    }

    /// The copy of the request whose key has `parts`, sent with `slice`.
    fn of(mut self, parts: Parts, slice: Slice) -> Self {
        self.parts = parts;
        self.slice = slice;
        self
    }

    /// Copy one solution, or give up the copy once it is larger than the cache keeps or
    /// the budget can hold. What the copy will hold, names and row included, is sized
    /// from the borrowed solution and charged before anything is copied.
    fn push(mut self, solution: &sparesults::QuerySolution) -> Result<Option<Self>> {
        // the variables of the first solution that binds any, as `fetch_rows` takes them
        if self.rows.vars.is_empty() && !solution.variables().is_empty() {
            let names = solution.variables();
            self.bytes += names
                .iter()
                .map(|v| v.as_str().len() as u64 + 24)
                .sum::<u64>();
            if self.over_limit() {
                return Ok(None);
            }
            let kept = names.len() * std::mem::size_of::<String>()
                + names.iter().map(|v| v.as_str().len()).sum::<usize>();
            self.retained += kept as u64;
            if !self.charge_for(self.rows.rows.capacity()) {
                return Ok(None);
            }
            #[cfg(test)]
            COPIES.with(|c| c.set(c.get() + 1));
            let mut vars = Vec::with_capacity(names.len());
            vars.extend(names.iter().map(|v| v.as_str().to_owned()));
            self.rows.vars = vars;
        }
        // sparesults supplies every solution in the order of the same head.
        // Weigh its borrowed slots together, then clone only an admitted row.
        let terms = solution.values();
        debug_assert_eq!(self.rows.vars.len(), terms.len());
        let (weight, row_bytes) = Rows::measure_solution(terms);
        self.bytes += weight;
        if self.over_limit() {
            return Ok(None);
        }
        self.retained += row_bytes;
        let (len, capacity) = (self.rows.rows.len(), self.rows.rows.capacity());
        let grown = if len == capacity {
            (capacity * 2).max(4)
        } else {
            capacity
        };
        // The cache is an optimisation: a copy the budget cannot hold is dropped, and
        // the answer streams on uncached, as it does without the cache.
        if !self.charge_for(grown) {
            return Ok(None);
        }
        #[cfg(test)]
        COPIES.with(|c| c.set(c.get() + 1));
        let row = terms.to_vec();
        debug_assert_eq!(Rows::retained_row_bytes(&row), row_bytes);
        self.rows.rows.reserve_exact(grown - len);
        self.rows.rows.push(row);
        Ok(Some(self))
    }

    /// Whether the copy outgrew the largest entry the cache keeps.
    fn over_limit(&self) -> bool {
        self.bytes.saturating_add(self.key.len() as u64) > self.limit
    }

    /// Charge what the copy keeps with its rows vector at `slots` capacity, or say that
    /// the budget cannot hold it.
    fn charge_for(&mut self, slots: usize) -> bool {
        let slot = std::mem::size_of::<Vec<Option<oxrdf::Term>>>();
        self.charge
            .resize(
                self.retained
                    .saturating_add((slots * slot) as u64)
                    .saturating_add(self.key.capacity() as u64),
            )
            .is_ok()
    }
}

#[cfg(test)]
thread_local! {
    /// names and rows the tee copied on this thread (for tests of admission before copying)
    static COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Service<'static> {
    pub(super) fn new(ctx: &Ctx, node: &Node, fallback: FallbackPolicy) -> Self {
        let Kind::Service {
            endpoint,
            query,
            silent,
            cache,
            key,
            ..
        } = &node.kind
        else {
            unreachable!("a SERVICE node")
        };
        Self {
            endpoint: endpoint.clone(),
            query: Cow::Owned(query.clone()),
            silent: *silent,
            cache: *cache,
            key: key.as_deref().cloned().map(Cow::Owned),
            vars: Cow::Owned(node.vars.clone()),
            names: node.vars.iter().map(|v| ctx.var_name(*v)).collect(),
            _plan_charge: None,
            fallback,
            drain_to_eof: false,
            opened: false,
            source: None,
            buffered: PendingBuffer::default(),
            replay: None,
            spilled: 0,
            bnodes: FxHashMap::default(),
        }
    }
}

impl<'a> Service<'a> {
    /// Construct a borrowing `Service` over `node` for eager collection, avoiding copies
    /// of the query text, cache key, and variable list while pre-admitting copied
    /// variable names on `shared` before allocating them.
    fn new_borrowed(
        ctx: &Ctx,
        shared: &Arc<Ctx>,
        node: &'a Node,
        fallback: FallbackPolicy,
    ) -> Result<Self> {
        let Kind::Service {
            endpoint,
            query,
            silent,
            cache,
            key,
            ..
        } = &node.kind
        else {
            unreachable!("a SERVICE node")
        };
        let names_bytes = ctx.var_names_bytes(&node.vars);
        let (names, plan_charge) = if names_bytes == 0 {
            (Vec::new(), None)
        } else {
            let mut charge = OwnedCharge::new(shared, names_bytes)?;
            let names = ctx.copy_var_names(&node.vars);
            let actual = (names.capacity() as u64)
                .saturating_mul(std::mem::size_of::<String>() as u64)
                .saturating_add(names.iter().map(|s| s.capacity() as u64).sum::<u64>());
            if actual != names_bytes {
                charge.resize(actual)?;
            }
            (names, Some(charge))
        };
        Ok(Self {
            endpoint: endpoint.clone(),
            query: Cow::Borrowed(query.as_str()),
            silent: *silent,
            cache: *cache,
            key: key.as_deref().map(Cow::Borrowed),
            vars: Cow::Borrowed(node.vars.as_slice()),
            names,
            _plan_charge: plan_charge,
            fallback,
            drain_to_eof: true,
            opened: false,
            source: None,
            buffered: PendingBuffer::default(),
            replay: None,
            spilled: 0,
            bnodes: FxHashMap::default(),
        })
    }

    /// Drain a `SERVICE` leaf into an eagerly materialized, memory-charged table using
    /// the unified streaming reader (preserving identical caching, late-head JSON replay,
    /// local-endpoint cursor execution, and `SILENT` error classification).
    pub(crate) fn collect_eager<'ctx>(
        ctx: &'ctx Ctx,
        shared: &Arc<Ctx>,
        node: &Node,
    ) -> Result<EagerServiceOutput<'ctx>> {
        let svc = Service::new_borrowed(ctx, shared, node, FallbackPolicy::AllowMaterialization)?;
        let options = CursorOptions::default();
        svc.drain_eager(ctx, shared, &options)
    }

    /// Drain an already-constructed `Service` eagerly, transferring `SILENT`'s complete
    /// charged buffer directly without double materialization and capping non-`SILENT`
    /// pulls with [`super::row_budget_cap`].
    fn drain_eager<'ctx>(
        mut self,
        ctx: &'ctx Ctx,
        shared: &Arc<Ctx>,
        options: &CursorOptions,
    ) -> Result<EagerServiceOutput<'ctx>> {
        if self.silent {
            if !self.opened {
                self.open_silent(shared, options)?;
            }
            if let Some(buf) = self.buffered.take_whole() {
                ctx.check_rows(buf.table.len)?;
                let (_owner, lease) = buf.charge.into_parts();
                drop(self);
                return Ok(EagerServiceOutput::Lease(buf.table, lease));
            }
            if self.source.is_none() {
                let vars = self.vars.as_ref();
                let (table, credit) =
                    Materialized::empty_fast(ctx, vars, &[])?.into_fast_parts()?;
                drop(self);
                return Ok(EagerServiceOutput::Fast(table, credit));
            }
        }
        let mut out: Option<Materialized<'ctx>> = None;
        let mut chunk = 64usize;
        loop {
            let have = out.as_ref().map_or(0, |m| m.table.len);
            let cap = super::row_budget_cap(
                ctx,
                have,
                chunk
                    .min(4096)
                    .min(ctx.rows_within_budget(self.vars.len()).max(1)),
            );
            let Some(batch) = self.next(shared, options, cap)? else {
                break;
            };
            ctx.check()?;
            let dst = match &mut out {
                Some(table) => table,
                None => out.insert(Materialized::empty_fast(ctx, self.vars.as_ref(), &[])?),
            };
            let new_len = dst
                .table
                .len
                .checked_add(batch.table.len)
                .ok_or_else(|| Error::invalid("SERVICE row count overflow"))?;
            ctx.check_rows(new_len)?;
            dst.reserve_rows(ctx, new_len)?;
            for (dst_col, src_col) in dst.table.cols.iter_mut().zip(&batch.table.cols) {
                dst_col.extend_from_slice(src_col);
            }
            dst.table.len = new_len;
            chunk = chunk.saturating_mul(2).min(4096);
        }
        ctx.check()?;
        let vars_len_empty = out.is_none();
        let (table, credit) = if vars_len_empty {
            Materialized::empty_fast(ctx, self.vars.as_ref(), &[])?.into_fast_parts()?
        } else {
            out.expect("non-empty eager SERVICE table")
                .into_fast_parts()?
        };
        drop(self);
        Ok(EagerServiceOutput::Fast(table, credit))
    }

    /// Whether this reader buffers its full answer before emitting its first row, as
    /// `SILENT` SERVICE does.
    pub(super) fn full_input_before_output(&self) -> bool {
        self.silent
    }

    /// Close the answer, its response, buffered rows, copy, entry or in-process call,
    /// once nothing reads it any more.
    pub(super) fn release(&mut self) {
        self.opened = true;
        self.source = None;
        self.buffered.clear();
        self.replay = None;
        self.bnodes.clear();
    }

    /// Whether the answer has been read to its end.
    pub(super) fn done(&self) -> bool {
        self.opened && self.source.is_none() && self.buffered.is_empty() && self.replay.is_none()
    }

    /// Send the request, or open the in-process call or the cache entry.
    fn open(&mut self, ctx: &Arc<Ctx>, options: &CursorOptions) -> Result<()> {
        let url = service_endpoint(ctx, &self.endpoint, None)?;
        if let Some(target) = ctx
            .local_endpoints
            .as_ref()
            .and_then(|l| l.resolve(url.as_str()))
        {
            // The callee's deadline is the caller's as it stands now, and each pull gives
            // it the pauses its caller's consumer has taken since, so the call ends when
            // its caller does.
            let paused = ctx.deadline_pause.load(Ordering::Relaxed);
            let call = LocalCall::new(ctx, target, ctx.current_deadline())?;
            ctx.check()?;
            let cursor = CursorOptions {
                fallback: self.fallback.at_pull(ctx),
                ..options.clone()
            };
            // the callee's memory counts against this query's too
            let parent = ctx.memory_parent()?;
            let cursor = super::call_cursor(call.snap, &self.query, &call.options, &cursor, parent)
                .map(Box::new)
                .map_err(|e| match e {
                    Error::Unsupported(m) if m.starts_with("a Select cursor requires") => {
                        Error::Service(format!(
                            "SERVICE <{}> did not answer with solutions",
                            url.as_str()
                        ))
                    }
                    e => e,
                })?;
            self.source = Some(Source::Local {
                cursor,
                batch: None,
                paused,
                _hold: call.hold,
            });
            return Ok(());
        }
        let store = &ctx.snap.results.service;
        let mut tee = None;
        // an in-process call reads the current data, so its answer is never cached
        if matches!(self.cache, CacheMode::Default | CacheMode::Clear)
            && ctx.use_cache
            && store.enabled()
        {
            // the whole result under one key: a SERVICE without `loop` has one input, and
            // the key leaves out the request's outermost slice, which bounds the entry
            let (text, slice) = service_cache_spec(&self.query, self.key.as_deref());
            let lookup = ctx.charge(0)?;
            let mut key_reserved = 0usize;
            let key = crate::sparql::svccache::try_key(
                &ctx.service_scope,
                url.as_str(),
                text,
                &[],
                |need| {
                    if need > key_reserved {
                        lookup.add((need - key_reserved) as u64)?;
                        key_reserved = need;
                    }
                    Ok::<_, Error>(())
                },
            )?;
            let parts = Parts::of(&ctx.service_scope, url.as_str(), text);
            let hit = if self.cache == CacheMode::Default {
                store.get_admitted(&key, slice, &|n| lookup.add(n))?
            } else {
                store.remove(&key);
                None
            };
            if let Some(rows) = hit {
                let mut lease = Some(lookup.output_lease(rows.retained_bytes())?);
                let charge = OwnedCharge::adopt(ctx, &mut lease)?;
                let cols = map_service_columns(&self.names, &rows.vars);
                self.source = Some(Source::Cached {
                    rows,
                    cols,
                    at: 0,
                    _charge: charge,
                });
                return Ok(());
            }
            // a copy the budget cannot hold is not made
            tee = Tee::new(ctx, key, store.max_entry_bytes())
                .ok()
                .map(|t| t.of(parts, slice));
        }
        let answer = if self.drain_to_eof {
            RemoteAnswer::open_within(ctx, &url, &self.query, None, None)?
        } else {
            RemoteAnswer::open(ctx, &url, &self.query, &self.names)?
        };
        self.source = Some(Source::Remote {
            answer: Box::new(answer),
            tee,
            peeked: None,
        });
        Ok(())
    }

    /// Drain a remote or local source for `SILENT` SERVICE into a charged buffer, or into
    /// a spill file that `replay` then reads, before emitting any row, so a mid-stream
    /// endpoint error can be replaced cleanly with one empty binding row. The inner error
    /// is the endpoint's or a limit's, and the outer one is the query's own.
    fn drain_silent(&mut self, ctx: &Arc<Ctx>) -> Result<Result<Buffer>> {
        // an eager caller takes the whole table, so its rows stay in memory
        let spill = ctx.spill.clone().filter(|_| !self.drain_to_eof);
        let width = self.vars.len();
        let mut spool: Option<Spool> = None;
        let mut rows = 0usize;
        let mut all = Buffer::new(ctx, &self.vars, 0)?;
        let mut chunk = 64usize;
        while self.source.is_some() {
            ctx.check()?;
            let mut room = ctx.rows_within_budget(width);
            if spill.is_some() {
                // leave room for the rows already held to move
                room /= 4;
            }
            let cap = chunk.min(SILENT_CHUNK_MAX).min(room.max(1));
            let batch = match self.fill(ctx, cap, Some(rows)) {
                Ok(batch) => batch,
                Err(e) => return Ok(Err(e)),
            };
            if let Some(batch) = batch {
                rows += batch.table.len;
                ctx.check_output_rows(rows)?;
                let grown = (all.table.len + batch.table.len).next_power_of_two();
                let grown = crate::sparql::ctx::table_bytes(grown, width);
                let room = ctx.memory_room() / 2;
                // Without room for the writer, the rows may still fit in memory.
                let writes = |query: &QuerySpill| {
                    spool.is_some() || query.frame_writer_bytes(width, SPOOL_FRAME_MIN) <= room
                };
                match &spill {
                    Some(query) if grown > room && writes(query) => {
                        let spool = match &mut spool {
                            Some(spool) => spool,
                            None => spool.insert(Spool::new(ctx, query, width)?),
                        };
                        spool.write(ctx, &all.table)?;
                        all = Buffer::new(ctx, &self.vars, 0)?;
                        spool.write(ctx, &batch.table)?;
                    }
                    _ => merge::append(ctx, &mut all, &batch.table, 0..batch.table.len)?,
                }
            }
            chunk = chunk.saturating_mul(2).min(SILENT_CHUNK_MAX);
        }
        if let Some(mut spool) = spool {
            spool.write(ctx, &all.table)?;
            all = Buffer::new(ctx, &self.vars, 0)?;
            self.spilled = spool.writer.bytes();
            self.replay = Some(spool.finish(ctx)?);
        }
        Ok(Ok(all))
    }

    /// Handle an error during `SILENT` SERVICE open or draining: release partial state,
    /// propagate local control/policy/budget/strict-refusal errors, and suppress endpoint
    /// failures into a single empty solution row.
    fn handle_silent_error(&mut self, ctx: &Arc<Ctx>, err: Error) -> Result<()> {
        self.source = None;
        self.buffered.clear();
        self.bnodes.clear();
        ctx.check()?;
        if is_non_suppressible(&err) {
            return Err(err);
        }
        ctx.note_partial();
        ctx.check_output_rows(1)?;
        let mut unit = Buffer::new(ctx, &self.vars, 1)?;
        let row = vec![Id::UNDEF; self.vars.len()];
        unit.table.push_row(&row);
        unit.reconcile()?;
        self.buffered.set(unit);
        Ok(())
    }

    fn open_silent(&mut self, ctx: &Arc<Ctx>, options: &CursorOptions) -> Result<()> {
        self.opened = true;
        match self.open(ctx, options) {
            Ok(()) => {
                if !matches!(self.source, Some(Source::Cached { .. })) {
                    let drained = self.drain_silent(ctx).inspect_err(|_| self.release())?;
                    match drained {
                        Ok(buf) => {
                            self.source = None;
                            self.bnodes.clear();
                            if !buf.table.is_empty() {
                                self.buffered.set(buf);
                            }
                        }
                        Err(err) => self.handle_silent_error(ctx, err)?,
                    }
                }
            }
            Err(err) => self.handle_silent_error(ctx, err)?,
        }
        Ok(())
    }

    /// The next batch of at most `cap` rows, or `None` once the answer has ended.
    pub(super) fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        options: &CursorOptions,
        cap: usize,
    ) -> Result<Option<Buffer>> {
        if !self.opened {
            if self.silent {
                self.open_silent(ctx, options)?;
            } else {
                self.opened = true;
                self.open(ctx, options)?;
            }
        }
        if self.buffered.is_empty()
            && let Some(replay) = &mut self.replay
        {
            match replay.next(ctx, &self.vars) {
                Ok(Some(rows)) => self.buffered.set(rows),
                Ok(None) => self.replay = None,
                Err(err) => {
                    self.release();
                    return Err(err);
                }
            }
        }
        if !self.buffered.is_empty() {
            if let Err(err) = ctx.check() {
                self.release();
                return Err(err);
            }
            return self
                .buffered
                .take_batch(ctx, cap)
                .inspect_err(|_| self.release());
        }
        if self.source.is_none() {
            return Ok(None);
        }
        let result = self.fill(ctx, cap, None);
        if result.is_err() {
            // a failed answer is closed, and its body and its copy released, now
            self.source = None;
        }
        result
    }

    fn fill(
        &mut self,
        ctx: &Arc<Ctx>,
        cap: usize,
        silent_prior: Option<usize>,
    ) -> Result<Option<Buffer>> {
        let mut b = Buffer::new(ctx, &self.vars, cap)?;
        let mut row = vec![Id::UNDEF; self.vars.len()];
        let (names, bnodes) = (&self.names, &mut self.bnodes);
        let mut push =
            |b: &mut Buffer, bnodes: &mut FxHashMap<String, Id>, solution: &ServiceSolution<'_>| {
                fill_service_solution_row(ctx, names, solution, bnodes, &mut row);
                b.table.push_row(&row);
            };
        let ended = match self.source.as_mut().expect("an open answer") {
            Source::Remote {
                answer,
                tee,
                peeked,
            } => {
                let _entered = answer.span.clone().entered();
                loop {
                    if b.table.len >= cap {
                        break false;
                    }
                    ctx.check()?;
                    let next = match peeked.take() {
                        Some(next) => next,
                        None => answer.next_solution(),
                    };
                    let Some(solution) = next else {
                        ctx.check()?;
                        // a response with more solutions than its LIMIT is not the
                        // answer the request asked for, and one that bound a variable
                        // this operator does not read was not copied whole
                        if let Some(tee) = tee.take()
                            && !answer.left_out_names()
                            && tee.slice.limit.is_none_or(|l| tee.rows.rows.len() <= l)
                        {
                            ctx.snap.results.service.put(
                                tee.key,
                                tee.parts,
                                tee.slice,
                                Arc::new(tee.rows),
                            );
                        }
                        break true;
                    };
                    let solution = solution?;
                    ctx.check()?;
                    if let Some(prior) = silent_prior {
                        ctx.check_output_rows(
                            prior
                                .checked_add(b.table.len)
                                .and_then(|n| n.checked_add(1))
                                .unwrap_or(usize::MAX),
                        )?;
                    }
                    if let Some(copy) = tee.take() {
                        *tee = copy.push(&solution)?;
                    }
                    // A SILENT call reads its whole answer before returning any row and
                    // caches it at the end. A non-SILENT call that reached the LIMIT
                    // drops the copy without blocking on the response tail, so the
                    // query returns promptly even when the endpoint stalls after the
                    // last demanded row. The response is cached only when EOF has
                    // already been observed (the loop breaks naturally).
                    if !self.drain_to_eof
                        && silent_prior.is_none()
                        && tee
                            .as_ref()
                            .is_some_and(|t| t.slice.limit == Some(t.rows.rows.len()))
                    {
                        *tee = None;
                    }
                    push(&mut b, bnodes, &ServiceSolution::Remote(&solution));
                    ctx.check()?;
                }
            }
            Source::Local {
                cursor,
                batch,
                paused,
                ..
            } => loop {
                if b.table.len >= cap {
                    break false;
                }
                ctx.check()?;
                if batch.as_ref().is_none_or(|(rows, at)| *at >= rows.len()) {
                    *batch = None;
                    ctx.check()?;
                    cursor.deadline_pause().store(
                        ctx.deadline_pause
                            .load(Ordering::Relaxed)
                            .saturating_sub(*paused),
                        Ordering::Relaxed,
                    );
                    match cursor.next_batch_at_most(cap - b.table.len)? {
                        Some(next) => *batch = Some((next, 0)),
                        None => break true,
                    }
                    ctx.check()?;
                }
                let (rows, at) = batch.as_mut().expect("a callee batch");
                let names = rows.variables();
                while *at < rows.len() && b.table.len < cap {
                    ctx.check()?;
                    if let Some(prior) = silent_prior {
                        ctx.check_output_rows(
                            prior
                                .checked_add(b.table.len)
                                .and_then(|n| n.checked_add(1))
                                .unwrap_or(usize::MAX),
                        )?;
                    }
                    let row = rows.row(*at)?;
                    push(&mut b, bnodes, &ServiceSolution::Local { names, row: &row });
                    ctx.check()?;
                    *at += 1;
                }
            },
            Source::Cached { rows, cols, at, .. } => {
                ctx.check()?;
                let end = rows.rows.len().min(*at + cap);
                while *at < end {
                    ctx.check()?;
                    fill_cached_service_row(ctx, cols, &rows.rows[*at], bnodes, &mut row);
                    ctx.check()?;
                    b.table.push_row(&row);
                    *at += 1;
                }
                *at == rows.rows.len()
            }
        };
        if ended {
            self.source = None;
        }
        b.reconcile()?;
        Ok((b.table.len > 0).then_some(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, StoreOptions};
    use oxrdf::{Literal, Term, Variable};

    fn ctx(limit: u64) -> Arc<Ctx> {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = limit;
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        ctx
    }

    /// A wide solution of mostly unbound slots that the budget cannot hold.
    fn wide(width: usize) -> sparesults::QuerySolution {
        let vars: Arc<[Variable]> = (0..width)
            .map(|i| Variable::new(format!("v{i}")).unwrap())
            .collect();
        let mut values = vec![None; width];
        values[0] = Some(Term::Literal(Literal::from(1)));
        (vars, values).into()
    }

    #[test]
    fn one_measurement_counts_every_nested_box_and_unbound_slot() {
        let mut value = Term::Literal(Literal::new_simple_literal("x".repeat(2048)));
        for _ in 0..16 {
            let iri = oxrdf::NamedNode::new("urn:test").unwrap();
            value = Term::Triple(Box::new(oxrdf::Triple::new(iri.clone(), iri, value)));
        }
        let row = vec![None, Some(value), None, Some(Literal::from(1).into())];
        assert_eq!(
            Rows::measure_solution(&row),
            (Rows::row_bytes(&row), Rows::retained_row_bytes(&row))
        );
    }

    /// The tee charges a copy before it makes it: names and row the budget cannot hold
    /// are not copied at all, not copied and then dropped.
    #[test]
    fn a_copy_is_charged_before_it_is_made() {
        let width = 8_192;
        // the names fit and the row of slots does not
        let names = (width * (std::mem::size_of::<String>() + 6)) as u64;
        let slots = (width * std::mem::size_of::<Option<Term>>()) as u64;
        for (limit, copies) in [(names / 2, 0), (names + slots / 2, 1)] {
            let ctx = ctx(limit);
            let tee = Tee::new(&ctx, "key".into(), u64::MAX).unwrap();
            COPIES.with(|c| c.set(0));
            assert!(tee.push(&wide(width)).unwrap().is_none(), "{limit}");
            assert_eq!(COPIES.with(std::cell::Cell::get), copies, "{limit}");
        }
        // with room for both, both are copied
        let ctx = ctx(16 << 20);
        let tee = Tee::new(&ctx, "key".into(), u64::MAX).unwrap();
        COPIES.with(|c| c.set(0));
        let tee = tee.push(&wide(width)).unwrap().unwrap();
        assert_eq!(COPIES.with(std::cell::Cell::get), 2);
        assert_eq!(tee.rows.rows.len(), 1);
        assert_eq!(tee.rows.vars.len(), width);
    }

    struct ChunkedReader {
        chunks: std::collections::VecDeque<Vec<u8>>,
        armed: Arc<std::sync::atomic::AtomicBool>,
        cancel_on_first_armed_read: Option<Arc<std::sync::atomic::AtomicBool>>,
        triggered: bool,
        reads_after_first_armed: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl std::io::Read for ChunkedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.triggered {
                self.reads_after_first_armed.fetch_add(1, Ordering::SeqCst);
            }
            let Some(mut chunk) = self.chunks.pop_front() else {
                return Ok(0);
            };
            let n = chunk.len().min(buf.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            if n < chunk.len() {
                self.chunks.push_front(chunk.split_off(n));
            } else if self.armed.load(Ordering::SeqCst) && !self.triggered {
                self.triggered = true;
                if let Some(cancel) = &self.cancel_on_first_armed_read {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
            Ok(n)
        }
    }

    fn test_service(ctx: &Ctx, var: VarId, source: Source) -> Service<'static> {
        Service {
            endpoint: PathEnd::Const(Id::UNDEF),
            query: Cow::Owned("SELECT ?s { ?s ?p ?o }".into()),
            silent: false,
            cache: CacheMode::Default,
            key: None,
            vars: Cow::Owned(vec![var]),
            names: vec![ctx.var_name(var)],
            _plan_charge: None,
            fallback: FallbackPolicy::RejectMaterialization,
            drain_to_eof: false,
            opened: true,
            source: Some(source),
            buffered: PendingBuffer::default(),
            replay: None,
            spilled: 0,
            bnodes: FxHashMap::default(),
        }
    }

    /// Cancellation raised while completing a remote solution stops `Service::fill`
    /// before reading any later solution in the batch.
    #[test]
    fn remote_fill_checks_cancellation_between_solutions() {
        let ctx = ctx(16 << 20);
        let var = ctx.var("s");
        let mut chunks = std::collections::VecDeque::new();
        chunks.push_back(br#"{"head":{"vars":["s"]},"results":{"bindings":["#.to_vec());
        for i in 0..12usize {
            let prefix = if i == 0 { "" } else { "," };
            chunks.push_back(
                format!(r#"{prefix}{{"s":{{"type":"uri","value":"urn:s:{i}"}}}}"#).into_bytes(),
            );
        }
        chunks.push_back(b"]}}".to_vec());
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reads_after = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reader = ChunkedReader {
            chunks,
            armed: armed.clone(),
            cancel_on_first_armed_read: Some(ctx.cancel.clone()),
            triggered: false,
            reads_after_first_armed: reads_after.clone(),
        };
        let answer = RemoteAnswer::from_reader(
            Box::new(reader),
            sparesults::QueryResultsFormat::Json,
            "http://test.invalid/sparql",
        )
        .unwrap();
        armed.store(true, Ordering::SeqCst);
        let mut svc = test_service(
            &ctx,
            var,
            Source::Remote {
                answer: Box::new(answer),
                tee: None,
                peeked: None,
            },
        );
        let err = svc.fill(&ctx, 10, None).err();
        assert!(
            matches!(err, Some(Error::Cancelled)),
            "expected Cancelled, got {err:?}"
        );
        assert!(ctx.cancel.load(Ordering::SeqCst));
        assert_eq!(
            reads_after.load(Ordering::SeqCst),
            0,
            "fill read past the cancelled solution boundary"
        );
    }

    /// A sticky memory refusal during query-local term interning stops `Service::fill`
    /// before reading any later solution and never publishes the cache tee.
    #[test]
    fn remote_fill_does_not_cache_after_an_interning_refusal() {
        // Enough credit for Buffer + Tee(sol_0) + Tee(sol_1), but not also interning sol_0's 8 KiB literal.
        let ctx = ctx(12_000);
        let var = ctx.var("s");
        let big = "a".repeat(8_000);
        let mut chunks = std::collections::VecDeque::new();
        chunks.push_back(br#"{"head":{"vars":["s"]},"results":{"bindings":["#.to_vec());
        chunks.push_back(format!(r#"{{"s":{{"type":"literal","value":"{big}"}}}}"#).into_bytes());
        chunks.push_back(br#",{"s":{"type":"literal","value":"b"}}"#.to_vec());
        chunks.push_back(b"]}}".to_vec());
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reads_after = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reader = ChunkedReader {
            chunks,
            armed: armed.clone(),
            cancel_on_first_armed_read: None,
            triggered: false,
            reads_after_first_armed: reads_after.clone(),
        };
        let answer = RemoteAnswer::from_reader(
            Box::new(reader),
            sparesults::QueryResultsFormat::Json,
            "http://test.invalid/sparql",
        )
        .unwrap();
        let tee = Tee::new(
            &ctx,
            "test-interning-refusal".into(),
            ctx.snap.results.service.max_entry_bytes(),
        )
        .unwrap();
        armed.store(true, Ordering::SeqCst);
        let mut svc = test_service(
            &ctx,
            var,
            Source::Remote {
                answer: Box::new(answer),
                tee: Some(tee),
                peeked: None,
            },
        );
        let err = svc.fill(&ctx, 4, None).err();
        assert!(
            matches!(
                err,
                Some(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory
            ),
            "expected Memory BudgetExceeded, got {err:?}"
        );
        assert_eq!(
            reads_after.load(Ordering::SeqCst),
            0,
            "fill read another solution after interning failed"
        );
        assert_eq!(
            ctx.snap.results.service.entries(),
            0,
            "a failed fill must not publish its cache tee"
        );
    }

    /// `Source::Cached` checks pending cancellation, expired deadline, and sticky memory
    /// refusal before advancing `at`.
    #[test]
    fn cached_fill_checks_pending_stop() {
        let make_rows = || {
            Arc::new(Rows {
                vars: vec!["s".into()],
                rows: (0..4)
                    .map(|i| {
                        vec![Some(Term::NamedNode(
                            oxrdf::NamedNode::new(format!("urn:s:{i}")).unwrap(),
                        ))]
                    })
                    .collect(),
            })
        };
        // 1. Pre-set cancellation
        {
            let ctx = ctx(16 << 20);
            let var = ctx.var("s");
            let rows = make_rows();
            let charge = OwnedCharge::new(&ctx, rows.retained_bytes()).unwrap();
            let mut svc = test_service(
                &ctx,
                var,
                Source::Cached {
                    rows,
                    cols: vec![Some(0)],
                    at: 0,
                    _charge: charge,
                },
            );
            ctx.cancel.store(true, Ordering::Relaxed);
            let err = svc.fill(&ctx, 4, None).err();
            assert!(matches!(err, Some(Error::Cancelled)), "{err:?}");
            assert!(matches!(svc.source, Some(Source::Cached { at: 0, .. })));
        }
        // 2. Expired deadline
        {
            let store = Store::in_memory(StoreOptions::default());
            let mut raw = Ctx::new(store.snapshot());
            raw.mem_limit = 16 << 20;
            raw.deadline = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
            raw.enable_cursor_accounting().unwrap();
            let ctx = Arc::new(raw);
            ctx.attach_owner();
            let var = ctx.var("s");
            let rows = make_rows();
            let charge = OwnedCharge::new(&ctx, rows.retained_bytes()).unwrap();
            let mut svc = test_service(
                &ctx,
                var,
                Source::Cached {
                    rows,
                    cols: vec![Some(0)],
                    at: 0,
                    _charge: charge,
                },
            );
            let err = svc.fill(&ctx, 4, None).err();
            assert!(matches!(err, Some(Error::Timeout)), "{err:?}");
            assert!(matches!(svc.source, Some(Source::Cached { at: 0, .. })));
        }
        // 3. Sticky memory refusal from a failed `intern_term` while Buffer headroom remains
        {
            let ctx = ctx(16 << 10);
            let var = ctx.var("s");
            let rows = make_rows();
            let charge = OwnedCharge::new(&ctx, rows.retained_bytes()).unwrap();
            let mut svc = test_service(
                &ctx,
                var,
                Source::Cached {
                    rows,
                    cols: vec![Some(0)],
                    at: 0,
                    _charge: charge,
                },
            );
            let oversized = Term::Literal(Literal::new_simple_literal("x".repeat(32 << 10)));
            assert_eq!(ctx.intern_term(&oversized), Id::UNDEF);
            let err = svc.fill(&ctx, 4, None).err();
            assert!(
                matches!(
                    err,
                    Some(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory
                ),
                "{err:?}"
            );
            assert!(matches!(svc.source, Some(Source::Cached { at: 0, .. })));
        }
    }

    #[test]
    fn is_non_suppressible_matches_strict_and_resource_refusals() {
        let refusal = Error::Unsupported(format!("{}TestOp", super::super::REFUSAL));
        assert!(is_non_suppressible(&refusal));

        let ordinary = Error::Service("<http://ep/sparql>: 500".into());
        assert!(!is_non_suppressible(&ordinary));

        let unconfigured = crate::sparql::extensions::unconfigured();
        assert!(is_non_suppressible(&unconfigured));

        let parent_refused = Error::Component(Box::new(
            crate::error::ComponentError::new("query-memory", "ownership", "overflow")
                .with_source(sparkles_budget::ParentRefused::Overflow),
        ));
        assert!(is_non_suppressible(&parent_refused));

        let other_component = Error::Component(Box::new(crate::error::ComponentError::new(
            "service",
            "other",
            "transient",
        )));
        assert!(!is_non_suppressible(&other_component));
    }

    #[test]
    fn eager_silent_service_propagates_unconfigured_and_suppresses_endpoint_errors() {
        #[derive(Debug)]
        struct FailingEndpoint {
            kind: &'static str,
        }
        impl crate::sparql::LocalEndpoints for FailingEndpoint {
            fn resolve(&self, iri: &str) -> Option<Result<crate::sparql::LocalTarget>> {
                if iri != "http://local.example/sparql" {
                    return None;
                }
                let err = match self.kind {
                    "unconfigured" => crate::sparql::extensions::unconfigured(),
                    "parent_refused" => Error::Component(Box::new(
                        crate::error::ComponentError::new("query-memory", "ownership", "overflow")
                            .with_source(sparkles_budget::ParentRefused::Overflow),
                    )),
                    _ => Error::Service("remote endpoint unavailable".into()),
                };
                Some(Err(err))
            }
        }

        let store = Store::in_memory(StoreOptions::default());
        let query = "SELECT ?s WHERE { SERVICE SILENT <http://local.example/sparql> { ?s ?p ?o } }";

        // Non-suppressible errors propagate in eager mode just as in streaming cursor mode.
        for kind in ["unconfigured", "parent_refused"] {
            let mut opts = crate::sparql::QueryOptions::default().with_allow_service(true);
            opts.local_endpoints = Some(Arc::new(FailingEndpoint { kind }));
            let err = match crate::sparql::query(store.snapshot(), query, &opts) {
                Err(err) => err,
                Ok(_) => panic!("eager SERVICE SILENT must propagate {kind}"),
            };
            assert!(
                is_non_suppressible(&err),
                "eager SERVICE SILENT must propagate {kind}, got {err:?}"
            );
        }

        // Ordinary endpoint errors still suppress into a single empty solution.
        let mut opts = crate::sparql::QueryOptions::default().with_allow_service(true);
        opts.local_endpoints = Some(Arc::new(FailingEndpoint { kind: "service" }));
        let res = crate::sparql::query(store.snapshot(), query, &opts).unwrap();
        assert_eq!(res.table().len(), 1);
        assert!(res.row(0).unwrap().values().iter().all(Option::is_none));
    }

    /// If copying out of `Service::buffered` fails (e.g. tight memory budget), `Service::next`
    /// releases `self.buffered` so its charge is not leaked.
    #[test]
    fn buffered_copy_rows_error_releases_buffered_charge() {
        let ctx = ctx(16 << 10);
        let var = ctx.var("s");
        let mut buf = Buffer::new(&ctx, &[var], 128).unwrap();
        for i in 0..128u64 {
            buf.table.push_row(&[Id(i + 1)]);
        }
        buf.reconcile().unwrap();
        let mut buffered = PendingBuffer::default();
        buffered.set(buf);
        let mut svc = Service {
            endpoint: PathEnd::Const(Id::UNDEF),
            query: Cow::Owned("SELECT ?s { ?s ?p ?o }".into()),
            silent: true,
            cache: CacheMode::Default,
            key: None,
            vars: Cow::Owned(vec![var]),
            names: vec![ctx.var_name(var)],
            _plan_charge: None,
            fallback: FallbackPolicy::RejectMaterialization,
            drain_to_eof: false,
            opened: true,
            source: None,
            buffered,
            replay: None,
            spilled: 0,
            bnodes: FxHashMap::default(),
        };
        assert!(ctx.memory().live.load(Ordering::Relaxed) > 0);
        // Leave less than `copy_rows`'s 64-row buffer needs so `copy_rows` itself fails.
        let hold = OwnedCharge::new(&ctx, ctx.memory_remaining().saturating_sub(64)).unwrap();
        let opts = CursorOptions::default();
        let err = svc.next(&ctx, &opts, 64).err();
        assert!(
            matches!(
                err,
                Some(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory
            ),
            "expected Memory BudgetExceeded, got {err:?}"
        );
        assert!(svc.buffered.is_empty(), "buffered rows must be released");
        assert!(svc.done());
        drop(hold);
        assert_eq!(ctx.memory().live.load(Ordering::Relaxed), 0);
    }

    /// The streamed answer to a request with a LIMIT is cached only once the response
    /// is known to end at the limit: a response that fails after the rows it was asked
    /// for, or sends more of them, leaves the cache as it was, with SILENT or without.
    #[test]
    fn a_limited_answer_is_cached_only_when_it_ends_at_the_limit() {
        use crate::sparql::svccache::{Parts, Slice};
        let head = br#"{"head":{"vars":["s"]},"results":{"bindings":["#.to_vec();
        let row = |v: &str| format!(r#"{{"s":{{"type":"literal","value":"{v}"}}}}"#);
        for (tail, cached) in [
            (format!("{},{}]}}}}", row("a"), row("b")), true),
            (
                format!("{},{},{}]}}}}", row("a"), row("b"), row("c")),
                false,
            ),
            (format!("{},{},{{\"s\":", row("a"), row("b")), false),
        ] {
            for silent in [None, Some(0)] {
                let ctx = ctx(1 << 20);
                let var = ctx.var("s");
                let mut chunks = std::collections::VecDeque::new();
                chunks.push_back(head.clone());
                chunks.push_back(tail.clone().into_bytes());
                let reader = ChunkedReader {
                    chunks,
                    armed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    cancel_on_first_armed_read: None,
                    triggered: false,
                    reads_after_first_armed: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                };
                let answer = RemoteAnswer::from_reader(
                    Box::new(reader),
                    sparesults::QueryResultsFormat::Json,
                    "http://test.invalid/sparql",
                )
                .unwrap();
                let key = "limited".to_string();
                let slice = Slice::ALL.limited(2);
                let tee = Tee::new(
                    &ctx,
                    key.clone(),
                    ctx.snap.results.service.max_entry_bytes(),
                )
                .unwrap()
                .of(Parts::default(), slice);
                let mut svc = test_service(
                    &ctx,
                    var,
                    Source::Remote {
                        answer: Box::new(answer),
                        tee: Some(tee),
                        peeked: None,
                    },
                );
                // the query reads the two rows it asked for, and no further
                let first = svc.fill(&ctx, 2, silent);
                if silent.is_some() {
                    // a SILENT drain reads on to the end
                    let mut r = first.map(|_| ());
                    while r.is_ok() && svc.source.is_some() {
                        r = svc.fill(&ctx, 2, silent).map(|_| ());
                    }
                }
                let expect = if silent.is_some() { cached } else { false };
                assert_eq!(
                    ctx.snap.results.service.get(&key, slice).is_some(),
                    expect,
                    "{tail} silent {silent:?}"
                );
            }
        }
    }

    /// A non-SILENT fill returns the demanded rows from the ready head without reading
    /// the stalled tail, so a slow endpoint does not block the query past its rows.
    #[test]
    fn non_silent_fill_does_not_read_the_stalled_tail() {
        use crate::sparql::svccache::{Parts, Slice};
        let head = br#"{"head":{"vars":["s"]},"results":{"bindings":["#.to_vec();
        let row = |v: &str| format!(r#"{{"s":{{"type":"literal","value":"{v}"}}}}"#);
        let ctx = ctx(1 << 20);
        let var = ctx.var("s");
        let tail_reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut chunks = std::collections::VecDeque::new();
        chunks.push_back(head);
        // include a comma after row b so the parser can emit it without reading ahead
        chunks.push_back(format!("{},{},", row("a"), row("b")).into_bytes());
        let reader = StalledTailReader {
            chunks,
            tail_reads: tail_reads.clone(),
        };
        let answer = RemoteAnswer::from_reader(
            Box::new(reader),
            sparesults::QueryResultsFormat::Json,
            "http://test.invalid/sparql",
        )
        .unwrap();
        let slice = Slice::ALL.limited(2);
        let tee = Tee::new(
            &ctx,
            "stalled".to_string(),
            ctx.snap.results.service.max_entry_bytes(),
        )
        .unwrap()
        .of(Parts::default(), slice);
        let mut svc = test_service(
            &ctx,
            var,
            Source::Remote {
                answer: Box::new(answer),
                tee: Some(tee),
                peeked: None,
            },
        );
        let buf = svc.fill(&ctx, 2, None).unwrap();
        let rows = buf.map(|b| b.table.len).unwrap_or(0);
        assert_eq!(rows, 2, "both demanded rows returned");
        assert_eq!(
            tail_reads.load(Ordering::SeqCst),
            0,
            "no tail reads attempted"
        );
        assert!(
            ctx.snap.results.service.get("stalled", slice).is_none(),
            "stalled response is not cached"
        );
    }

    struct StalledTailReader {
        chunks: std::collections::VecDeque<Vec<u8>>,
        tail_reads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl std::io::Read for StalledTailReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if let Some(mut chunk) = self.chunks.pop_front() {
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                if n < chunk.len() {
                    self.chunks.push_front(chunk.split_off(n));
                }
                Ok(n)
            } else {
                self.tail_reads.fetch_add(1, Ordering::SeqCst);
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "stalled tail",
                ))
            }
        }
    }

    #[test]
    fn service_endpoint_decode_budget_and_ownership_parity() {
        use crate::sparql::{LocalEndpoints, LocalTarget};
        use std::sync::atomic::{AtomicU64, AtomicUsize};
        use std::sync::{OnceLock, Weak};

        #[derive(Debug)]
        struct ProbeEndpoint {
            expected: String,
            ctx: OnceLock<Weak<Ctx>>,
            calls: AtomicUsize,
            min_live: AtomicU64,
            max_live: AtomicU64,
        }

        impl ProbeEndpoint {
            fn new(expected: String) -> Arc<Self> {
                Arc::new(Self {
                    expected,
                    ctx: OnceLock::new(),
                    calls: AtomicUsize::new(0),
                    min_live: AtomicU64::new(u64::MAX),
                    max_live: AtomicU64::new(0),
                })
            }
        }

        impl LocalEndpoints for ProbeEndpoint {
            fn resolve(&self, iri: &str) -> Option<Result<LocalTarget>> {
                if iri != self.expected {
                    return None;
                }
                self.calls.fetch_add(1, Ordering::SeqCst);
                let live = self
                    .ctx
                    .get()
                    .and_then(Weak::upgrade)
                    .expect("probe context attached")
                    .memory()
                    .live
                    .load(Ordering::Relaxed);
                self.min_live.fetch_min(live, Ordering::SeqCst);
                self.max_live.fetch_max(live, Ordering::SeqCst);
                Some(Err(Error::Service("sentinel: reached resolve".into())))
            }
        }

        let store = Store::in_memory(StoreOptions::default());
        let long_iri = format!("http://example.invalid/{}", "a".repeat(8_192));
        let ttl = format!("<http://example.invalid/s> <http://example.invalid/p> <{long_iri}> .\n");
        store
            .load(&[crate::io::Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let endpoint_id = snap.lookup_iri(&long_iri).unwrap();
        assert!(
            matches!(
                endpoint_id.tag(),
                crate::id::Tag::Vocab | crate::id::Tag::Delta
            ),
            "expected Vocab or Delta id, got {:?}",
            endpoint_id.tag()
        );

        let node = Node::leaf(
            Kind::Service {
                endpoint: PathEnd::Const(endpoint_id),
                query: "SELECT ?s { ?s ?p ?o }".into(),
                silent: false,
                cache: CacheMode::Default,
                key: None,
                bound: None,
            },
            Vec::new(),
            1.0,
            "service".into(),
        );

        let make_ctx = |limit: u64, probe: Arc<ProbeEndpoint>| -> Arc<Ctx> {
            let mut raw = Ctx::new(snap.clone());
            raw.allow_service = true;
            raw.mem_limit = limit;
            raw.local_endpoints = Some(probe.clone());
            raw.enable_cursor_accounting().unwrap();
            let ctx = Arc::new(raw);
            ctx.attach_owner();
            probe.ctx.set(Arc::downgrade(&ctx)).unwrap();
            ctx
        };

        // Both eager (`collect_table`) and cursor (`Service::next`) now share `Service::open`,
        // which reuses the already-charged `Ctx::term` decode envelope without double-charging
        // or retaining extra endpoint credit across `local_endpoints.resolve`.
        for eager in [true, false] {
            let probe = ProbeEndpoint::new(long_iri.clone());
            let ctx = make_ctx(1 << 20, probe.clone());
            assert!(ctx.term(endpoint_id).is_some(), "warm decode envelope");
            let hold =
                OwnedCharge::new(&ctx, ctx.memory_remaining().saturating_sub(1_024)).unwrap();
            let live_before = ctx.memory().live.load(Ordering::Relaxed);
            let err = if eager {
                crate::sparql::cursor::collect_table(&ctx, &node).err()
            } else {
                let mut svc = Service::new(&ctx, &node, FallbackPolicy::RejectMaterialization);
                svc.next(&ctx, &CursorOptions::default(), 16).err()
            };
            assert!(
                matches!(&err, Some(Error::Service(m)) if m.contains("sentinel: reached resolve")),
                "unified Service::open (eager={eager}) must reuse decode envelope and reach resolve, got {err:?}"
            );
            assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
            assert_eq!(probe.min_live.load(Ordering::SeqCst), live_before);
            assert_eq!(
                probe.max_live.load(Ordering::SeqCst),
                live_before,
                "unified Service::open (eager={eager}) must not retain extra endpoint credit across resolve"
            );
            drop(hold);
        }
    }

    #[test]
    fn eager_service_borrows_plan_and_charges_var_names_under_tight_budget() {
        let store = Store::in_memory(StoreOptions::default());
        let mut raw = Ctx::new(store.snapshot());
        raw.allow_service = true;
        raw.mem_limit = 8 << 10;
        let long_vars: Vec<VarId> = (0..16)
            .map(|i| raw.var(&format!("v_{i}_{}", "x".repeat(1024))))
            .collect();
        let ctx = raw.into_shared();
        let node = Node::leaf(
            Kind::Service {
                endpoint: PathEnd::Const(Id::UNDEF),
                query: format!("SELECT * {{ # {}\n ?s ?p ?o }}", "q".repeat(64 << 10)),
                silent: false,
                cache: CacheMode::Default,
                key: None,
                bound: None,
            },
            long_vars,
            1.0,
            "service".into(),
        );
        let mut err = None;
        let largest = crate::test_alloc::record_largest(|| {
            err = Service::collect_eager(&ctx, &ctx, &node).err();
        });
        assert!(
            matches!(
                err,
                Some(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory
            ),
            "tight budget must refuse oversized eager SERVICE variable names before allocation, got {err:?}"
        );
        assert!(
            largest < (16 << 10),
            "eager SERVICE must borrow query text and avoid uncharged large allocations, saw {largest} B"
        );
    }

    #[test]
    fn eager_non_silent_service_enforces_row_budget_before_malformed_tail() {
        let store = Store::in_memory(StoreOptions::default());
        let mut raw = Ctx::new(store.snapshot());
        raw.max_rows = 1;
        raw.mem_limit = 16 << 20;
        let var = raw.var("s");
        let ctx = raw.into_shared();

        let body = br#"{"head":{"vars":["s"]},"results":{"bindings":[{"s":{"type":"uri","value":"urn:1"}},{"s":{"type":"uri","value":"urn:2"}},BROKEN"#.to_vec();
        let answer = RemoteAnswer::from_reader(
            Box::new(std::io::Cursor::new(body)),
            sparesults::QueryResultsFormat::Json,
            "http://example.invalid/sparql",
        )
        .unwrap();
        let mut svc = test_service(
            &ctx,
            var,
            Source::Remote {
                answer: Box::new(answer),
                tee: None,
                peeked: None,
            },
        );
        svc.drain_to_eof = true;
        let err = svc.drain_eager(&ctx, &ctx, &CursorOptions::default()).err();
        assert!(
            matches!(
                err,
                Some(Error::BudgetExceeded(b))
                    if b.kind == crate::BudgetKind::Rows && b.limit == 1 && b.requested == 2
            ),
            "non-SILENT eager SERVICE must fail with row budget at row 2 before reading malformed tail, got {err:?}"
        );
    }

    #[test]
    fn eager_silent_service_transfers_drained_buffer_without_double_copy() {
        let ctx = ctx(256 << 10);
        let var = ctx.var("s");
        let rows = 4096usize;
        let mut buf = Buffer::new(&ctx, &[var], rows).unwrap();
        for i in 0..rows as u64 {
            buf.table.push_row(&[Id(i + 1)]);
        }
        buf.reconcile().unwrap();
        let buf_bytes = buf.charge.bytes();
        assert!(buf_bytes >= (rows * 8) as u64);

        let mut buffered = PendingBuffer::default();
        buffered.set(buf);
        let svc = Service {
            endpoint: PathEnd::Const(Id::UNDEF),
            query: Cow::Owned("SELECT ?s { ?s ?p ?o }".into()),
            silent: true,
            cache: CacheMode::Default,
            key: None,
            vars: Cow::Owned(vec![var]),
            names: vec![ctx.var_name(var)],
            _plan_charge: None,
            fallback: FallbackPolicy::AllowMaterialization,
            drain_to_eof: true,
            opened: true,
            source: None,
            buffered,
            replay: None,
            spilled: 0,
            bnodes: FxHashMap::default(),
        };
        // Leave only 4 KiB of headroom — enough for control checks, far less than a second
        // 32 KiB table copy would require.
        let _hold = OwnedCharge::new(&ctx, ctx.memory_remaining().saturating_sub(4096)).unwrap();
        let output = svc
            .drain_eager(&ctx, &ctx, &CursorOptions::default())
            .expect("eager SILENT must transfer its drained buffer without a second allocation");
        match output {
            EagerServiceOutput::Lease(table, lease) => {
                assert_eq!(table.len(), rows);
                assert_eq!(lease.bytes, buf_bytes);
            }
            EagerServiceOutput::Fast(..) => {
                panic!("expected direct lease transfer for drained SILENT buffer")
            }
        }
    }

    /// A frame of a spilled answer moves its admitted credit to the rows it gives, so the
    /// room for one decoded frame is enough to read the answer back.
    #[test]
    fn a_replayed_frame_is_charged_once() {
        let dir = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 1 << 30,
            query_bytes: 1 << 30,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let ctx = ctx(64 << 20);
        let vars = [ctx.var("s"), ctx.var("o")];
        let frames = 3;
        let len = frames * FRAME_ROWS;
        let rows = Table {
            vars: vars.to_vec(),
            cols: vec![vec![Id(7); len], vec![Id(9); len]],
            len,
            sorted: Vec::new(),
        };
        let query = Arc::new(spill.query(None));
        let mut spool = Spool::new(&ctx, &query, vars.len()).unwrap();
        spool.write(&ctx, &rows).unwrap();
        let file = spool.writer.bytes();
        let mut replay = spool.finish(&ctx).unwrap();

        let frame = (vars.len() * FRAME_ROWS * size_of::<Id>()) as u64;
        let slack = file + 4096;
        assert!(slack < frame, "a second frame must not fit in {slack} B");
        let headroom = frame + SpillReader::decode_scratch_bytes(FRAME_ROWS) + slack;
        let _hold = OwnedCharge::new(&ctx, ctx.memory_remaining() - headroom).unwrap();
        let before = ctx.memory().live.load(Ordering::Relaxed);
        for _ in 0..frames {
            let batch = replay
                .next(&ctx, &vars)
                .expect("room for one decoded frame")
                .expect("a frame");
            assert_eq!(batch.table.len, FRAME_ROWS);
            assert!(batch.table.cols[0].iter().all(|id| *id == Id(7)));
            assert!(batch.table.cols[1].iter().all(|id| *id == Id(9)));
            let (rows, buffer) = (batch.charge.bytes(), replay.charge.bytes());
            assert_eq!(rows, super::super::capacity_bytes(&batch.table));
            assert_eq!(buffer, replay.reader.buffer_capacity());
            assert_eq!(
                ctx.memory().live.load(Ordering::Relaxed),
                before + rows + buffer
            );
        }
        assert!(replay.next(&ctx, &vars).unwrap().is_none());
        drop(replay);
        assert!(ctx.memory().live.load(Ordering::Relaxed) <= before);
    }

    #[test]
    fn shared_eager_service_preserves_decode_memory_refusal() {
        let store = Store::in_memory(StoreOptions::default());
        let long_iri = format!("http://example.invalid/{}", "a".repeat(8_192));
        let ttl = format!("<http://example.invalid/s> <http://example.invalid/p> <{long_iri}> .\n");
        store
            .load(&[crate::io::Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let endpoint_id = snap.lookup_iri(&long_iri).unwrap();
        assert!(
            matches!(
                endpoint_id.tag(),
                crate::id::Tag::Vocab | crate::id::Tag::Delta
            ),
            "expected Vocab or Delta id, got {:?}",
            endpoint_id.tag()
        );

        for (silent, eager) in [(false, true), (false, false), (true, true)] {
            let node = Node::leaf(
                Kind::Service {
                    endpoint: PathEnd::Const(endpoint_id),
                    query: "SELECT ?s { ?s ?p ?o }".into(),
                    silent,
                    cache: CacheMode::Default,
                    key: None,
                    bound: None,
                },
                Vec::new(),
                1.0,
                "service".into(),
            );
            let mut raw = Ctx::new(snap.clone());
            raw.allow_service = true;
            raw.mem_limit = 1 << 20;
            raw.enable_cursor_accounting().unwrap();
            let ctx = Arc::new(raw);
            ctx.attach_owner();
            // Do NOT warm `ctx.term(endpoint_id)`: leave only 1 KiB of headroom so
            // cold endpoint decoding trips the query memory budget.
            let _hold =
                OwnedCharge::new(&ctx, ctx.memory_remaining().saturating_sub(1_024)).unwrap();
            let err = if eager {
                Service::collect_eager(&ctx, &ctx, &node).err()
            } else {
                let mut svc = Service::new(&ctx, &node, FallbackPolicy::RejectMaterialization);
                svc.next(&ctx, &CursorOptions::default(), 16).err()
            };
            assert!(
                matches!(
                    err,
                    Some(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory
                ),
                "cold endpoint decode refusal (silent={silent}, eager={eager}) must surface BudgetExceeded(Memory), got {err:?}"
            );
        }
    }
}
