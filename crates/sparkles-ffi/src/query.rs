//! Prepared queries and their results (`FfiQuery`).

use crate::Delivery;
use crate::encode::{self, GraphKey, GraphWriter, Item, MAX_BATCH_BYTES, Reader, TermTable};
use crate::error::{ErrorKind, FfiError, FfiResult};
use crate::labels::Labels;
use crate::read::Batch;
use oxrdf::GraphNameRef;
use parking_lot::Mutex;
use sparkles::prepared::{inspect_sse, promote_graph_bindings};
use sparkles::sparql::{QueryKind, QueryOptions, QueryResult};
use sparkles::store::Snapshot;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

pub(crate) struct NanosGuard<'a> {
    target: &'a AtomicU64,
    started: Instant,
}

impl<'a> NanosGuard<'a> {
    pub(crate) fn new(target: &'a AtomicU64) -> Self {
        Self {
            target,
            started: Instant::now(),
        }
    }
}

impl Drop for NanosGuard<'_> {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed().as_nanos().min(i64::MAX as u128) as u64;
        self.target.fetch_add(elapsed, Ordering::Relaxed);
    }
}

type ParsedExecutor =
    Arc<dyn Fn(Arc<Snapshot>, &QueryOptions) -> sparkles::Result<QueryResult> + Send + Sync>;

pub use sparkles::reasoning::INFERRED_GRAPH;

/// Maximum rows per batch.
const MAX_ROWS: u32 = 1 << 16;
/// The rows of a cursor batch that automatic execution reads, as the server's cursors.
const CURSOR_ROWS: usize = 4096;

/// The options of one query or update.
#[derive(uniffi::Record)]
pub struct QueryOpts {
    pub base_iri: Option<String>,
    /// overrides the store's union default graph for this request
    pub union_default_graph: Option<bool>,
    /// merge the reasoner's `urn:x-sparkles:inferred` graph into the default graph
    pub include_inferred: Option<bool>,
    pub inference: Option<Vec<u8>>,
    pub timeout_ms: Option<u64>,
    pub max_rows: Option<u64>,
    pub max_memory_bytes: Option<u64>,
    pub max_rows_produced: Option<u64>,
    /// run SERVICE clauses
    pub allow_service: bool,
    /// SERVICE and remote `LOAD` may reach loopback and private addresses (Jena's
    /// behaviour); false applies the server's rules
    pub allow_private_network: bool,
    /// pre-bound variables: the names, and their values as one batch of terms in the same
    /// order (tag 0 leaves a variable unbound)
    pub binding_names: Vec<String>,
    pub binding_values: Vec<u8>,
    /// neither read nor write the result cache
    pub no_cache: bool,
    /// how aggregates treat errors: `jena`, `sparkles` or `spec` (`None`: the
    /// dataset's setting)
    pub aggregate_errors: Option<String>,
}

pub(crate) fn overrides(bytes: Option<&[u8]>) -> FfiResult<crate::inference::Overrides> {
    Ok(bytes
        .map(crate::documents::decode)
        .transpose()?
        .unwrap_or_default())
}

impl QueryOpts {
    /// The engine's options, with `cancel` as the cancellation flag.
    pub fn to_options(&self, labels: &Labels, cancel: Arc<AtomicBool>) -> FfiResult<QueryOptions> {
        let mut o = QueryOptions {
            base_iri: self.base_iri.clone(),
            union_default_graph: self.union_default_graph,
            allow_service: self.allow_service,
            cancel: Some(cancel),
            no_cache: self.no_cache,
            ..Default::default()
        };
        sparkles::Budgets {
            timeout: self.timeout_ms.map(Duration::from_millis),
            max_rows: self.max_rows.map(|m| m as usize),
            max_memory_bytes: self.max_memory_bytes,
            max_rows_produced: self.max_rows_produced,
            max_spill_bytes: None,
        }
        .apply(&mut o);
        o.outbound.allow_private = self.allow_private_network;
        o.aggregate_errors = self
            .aggregate_errors
            .as_deref()
            .map(str::parse)
            .transpose()?;
        if self.include_inferred == Some(true) {
            o.default_graph_extra = vec![INFERRED_GRAPH.to_string()];
        }
        if !self.binding_names.is_empty() {
            labels.with(|resolve, _| -> FfiResult<()> {
                let mut r = Reader::new(&self.binding_values, resolve);
                for name in &self.binding_names {
                    if let Item::Term(t) = r.item()? {
                        o.initial_bindings
                            .push((name.trim_start_matches(['?', '$']).to_string(), t));
                    }
                }
                Ok(())
            })?;
        }
        Ok(o)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FfiQueryKind {
    Select,
    Ask,
    Construct,
    Describe,
}

impl From<QueryKind> for FfiQueryKind {
    fn from(kind: QueryKind) -> Self {
        match kind {
            QueryKind::Select => Self::Select,
            QueryKind::Ask => Self::Ask,
            QueryKind::Construct => Self::Construct,
            QueryKind::Describe => Self::Describe,
        }
    }
}

#[derive(Clone, Debug, Default, uniffi::Record)]
pub struct Timing {
    pub parse_ms: f64,
    pub plan_ms: f64,
    pub exec_ms: f64,
    pub total_ms: f64,
}

/// What `execute` returns: the query's form, its variables (SELECT) or the answer (ASK),
/// the first batch of rows, and whether more follow. CONSTRUCT and DESCRIBE give quads
/// in four columns, the graph first.
#[derive(Debug, uniffi::Record)]
pub struct Execution {
    pub kind: FfiQueryKind,
    pub variables: Vec<String>,
    pub boolean: bool,
    pub batch: Vec<u8>,
    pub done: bool,
    pub timing: Timing,
}

/// Query execution result paired with native Rust execution and batch-encoding time in
/// nanoseconds, excluding FFI/JVM lifting.
#[derive(Debug, uniffi::Record)]
pub struct TimedExecution {
    pub execution: Execution,
    pub native_nanos: u64,
}

enum Rows {
    Select(Box<QueryResult>, TermTable<u64>),
    /// the solutions of a SELECT that automatic execution streams
    Cursor(Box<crate::FfiSelectCursor>, TermTable<u64>),
    /// CONSTRUCT and DESCRIBE quads: the result's triples, then its quads, read in place
    Quads(Box<QueryResult>, TermTable<GraphKey>),
    /// the quads of a CONSTRUCT or DESCRIBE that automatic execution streams
    Graph(Box<GraphRows>, TermTable<GraphKey>),
}

/// A streamed graph cursor and the rows of its current batch that remain to be sent.
struct GraphRows {
    cursor: sparkles::sparql::GraphCursor,
    batch: Option<sparkles::sparql::GraphBatch>,
    row: usize,
}

impl GraphRows {
    /// Whether the cursor has ended and its last batch has been sent.
    fn done(&self) -> bool {
        self.cursor.status() != sparkles::sparql::CursorStatus::Open
            && self.batch.as_ref().is_none_or(|b| self.row == b.len())
    }
}

/// Write one quad as a row of four cells, the graph first.
fn push_quad(
    w: &mut GraphWriter<'_>,
    g: GraphNameRef<'_>,
    s: oxrdf::TermRef<'_>,
    p: oxrdf::TermRef<'_>,
    o: oxrdf::TermRef<'_>,
    label: &dyn Fn(&str) -> Option<Arc<str>>,
) -> sparkles::Result<()> {
    let graph = match g {
        GraphNameRef::DefaultGraph => None,
        GraphNameRef::NamedNode(n) => Some(n.into()),
        GraphNameRef::BlankNode(b) => Some(b.into()),
    };
    w.row([graph, Some(s), Some(p), Some(o)], label)
}

impl From<&sparkles::sparql::Timing> for Timing {
    fn from(t: &sparkles::sparql::Timing) -> Self {
        Timing {
            parse_ms: t.parse_ms,
            plan_ms: t.plan_ms,
            exec_ms: t.exec_ms,
            total_ms: t.total_ms,
        }
    }
}

struct State {
    rows: Rows,
    pos: usize,
}

/// A prepared query and, once executed, its result table. `cancel` works from any
/// thread while `execute` runs on another.
#[derive(uniffi::Object)]
pub struct FfiQuery {
    snap: Arc<Snapshot>,
    text: String,
    opts: QueryOptions,
    cancel: Arc<AtomicBool>,
    labels: Labels,
    term_cache: Arc<encode::TermBudget>,
    state: Mutex<Option<State>>,
    executed: AtomicBool,
    cursor_allowed: bool,
    executor: Option<ParsedExecutor>,
    parsed_kind: Option<FfiQueryKind>,
    native_nanos: AtomicU64,
}

impl FfiQuery {
    pub(crate) fn prepare(
        snap: Arc<Snapshot>,
        text: String,
        opts: &QueryOpts,
        dataset: &sparkles::Dataset,
        labels: Labels,
        term_cache: Arc<encode::TermBudget>,
        in_write: bool,
    ) -> FfiResult<FfiQuery> {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut applied = opts.to_options(&labels, cancel.clone())?;
        let inference = overrides(opts.inference.as_deref())?;
        if in_write {
            inference.apply_write(dataset, opts.include_inferred, &mut applied)?;
        } else {
            inference.apply(dataset, opts.include_inferred, &mut applied)?;
        }
        let opts = applied;
        Ok(FfiQuery {
            snap,
            text,
            opts,
            cancel,
            labels,
            term_cache,
            state: Mutex::new(None),
            executed: AtomicBool::new(false),
            cursor_allowed: !in_write,
            executor: None,
            parsed_kind: None,
            native_nanos: AtomicU64::new(0),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn from_plan(
        snap: Arc<Snapshot>,
        text: String,
        opts: QueryOptions,
        cancel: Arc<AtomicBool>,
        labels: Labels,
        term_cache: Arc<encode::TermBudget>,
        cursor_allowed: bool,
        executor: ParsedExecutor,
        parsed_kind: FfiQueryKind,
    ) -> FfiQuery {
        FfiQuery {
            snap,
            text,
            opts,
            cancel,
            labels,
            term_cache,
            state: Mutex::new(None),
            executed: AtomicBool::new(false),
            cursor_allowed,
            executor: Some(executor),
            parsed_kind: Some(parsed_kind),
            native_nanos: AtomicU64::new(0),
        }
    }

    /// Whether the rows still to come are read from a cursor.
    #[cfg(test)]
    pub(crate) fn streams(&self) -> bool {
        self.state
            .lock()
            .as_ref()
            .is_some_and(|st| matches!(st.rows, Rows::Cursor(..) | Rows::Graph(..)))
    }

    /// The execution of a materialized result, with its first `first_rows` rows.
    fn finish(&self, r: QueryResult, first_rows: u32) -> FfiResult<Delivery<Execution>> {
        let timing = Timing::from(&r.timing);
        let kind = FfiQueryKind::from(r.kind);
        let variables = r.variables().to_vec();
        let boolean = r.boolean;
        let rows = match r.kind {
            QueryKind::Ask => {
                return Ok(Delivery::plain(Execution {
                    kind,
                    variables,
                    boolean,
                    batch: encode::empty_batch(0),
                    done: true,
                    timing,
                }));
            }
            QueryKind::Select => Rows::Select(Box::new(r), TermTable::shared(&self.term_cache)),
            // the batches read the result's graph in place, and copy a term only the
            // first time the term table meets it
            QueryKind::Construct | QueryKind::Describe => {
                Rows::Quads(Box::new(r), TermTable::shared(&self.term_cache))
            }
        };
        let mut st = State { rows, pos: 0 };
        let batch = self.batch(&mut st, first_rows)?;
        let done = !Self::remaining(&st);
        if !done {
            *self.state.lock() = Some(st);
        }
        Ok(batch.map(|batch| Execution {
            kind,
            variables,
            boolean,
            batch,
            done,
            timing,
        }))
    }

    fn batch(&self, st: &mut State, max: u32) -> FfiResult<Delivery<Vec<u8>>> {
        let max = max.clamp(1, MAX_ROWS) as usize;
        self.labels.with(|_, label| match &mut st.rows {
            Rows::Select(r, table) => {
                let view = r.table();
                let cols = view.width();
                let n = view.len();
                let width = u16::try_from(cols).map_err(|_| {
                    FfiError::new(
                        ErrorKind::Invalid,
                        "too many columns for the JVM row encoding",
                    )
                })?;
                let mut w = encode::SelectWriter::new(table, width);
                w.admit(r.output_budget())?;
                while st.pos < n && !w.full(max as u32) {
                    if self.cancel.load(Ordering::Relaxed) {
                        return Err(sparkles::Error::Cancelled.into());
                    }
                    w.row(
                        |column| {
                            let id = view.get(st.pos, column)?;
                            Ok((!id.is_undef()).then_some(id.0))
                        },
                        |_, key| r.term(sparkles::id::Id(key)),
                        label,
                    )?;
                    st.pos += 1;
                }
                Ok(w.finish()?)
            }
            Rows::Quads(r, table) => {
                let (triples, quads) = (r.triples(), r.quads());
                let n = triples.len() + quads.len();
                let mut w = GraphWriter::new(table, 4);
                w.admit(r.output_budget())?;
                while st.pos < n && !w.full(max as u32) {
                    if self.cancel.load(Ordering::Relaxed) {
                        return Err(sparkles::Error::Cancelled.into());
                    }
                    match triples.get(st.pos) {
                        Some(t) => push_quad(
                            &mut w,
                            GraphNameRef::DefaultGraph,
                            t.subject.as_ref().into(),
                            t.predicate.as_ref().into(),
                            t.object.as_ref(),
                            label,
                        ),
                        None => {
                            let q = &quads[st.pos - triples.len()];
                            push_quad(
                                &mut w,
                                q.graph_name.as_ref(),
                                q.subject.as_ref().into(),
                                q.predicate.as_ref().into(),
                                q.object.as_ref(),
                                label,
                            )
                        }
                    }?;
                    st.pos += 1;
                }
                Ok(w.finish()?)
            }
            Rows::Graph(rows, table) => {
                let mut w = GraphWriter::new(table, 4);
                w.admit(rows.cursor.output_budget())?;
                while !w.full(max as u32) {
                    if self.cancel.load(Ordering::Relaxed) {
                        return Err(FfiError::from(sparkles::Error::Cancelled));
                    }
                    if rows.batch.as_ref().is_none_or(|b| rows.row == b.len()) {
                        rows.batch = None;
                        rows.row = 0;
                        // an empty batch is passed over by the next turn of the loop
                        match rows.cursor.next_batch()? {
                            Some(batch) => {
                                rows.batch = Some(batch);
                                continue;
                            }
                            None => break,
                        }
                    }
                    let Some(batch) = &rows.batch else { break };
                    let q = &batch.quads()[rows.row];
                    push_quad(
                        &mut w,
                        q.graph_name.as_ref(),
                        q.subject.as_ref().into(),
                        q.predicate.as_ref().into(),
                        q.object.as_ref(),
                        label,
                    )?;
                    rows.row += 1;
                }
                if rows.done() {
                    rows.batch = None;
                }
                Ok(w.finish()?)
            }
            // next_batch reads a cursor itself
            Rows::Cursor(..) => Ok(Delivery::plain(encode::empty_batch(0))),
        })
    }

    fn remaining(st: &State) -> bool {
        match &st.rows {
            Rows::Select(r, _) => st.pos < r.table().len(),
            Rows::Quads(r, _) => st.pos < r.triples().len() + r.quads().len(),
            Rows::Graph(rows, _) => !rows.done(),
            Rows::Cursor(..) => true,
        }
    }
}

#[uniffi::export]
impl FfiQuery {
    /// Open an opt-in SELECT cursor without executing the whole result. The
    /// prepared query's snapshot, defaults, bindings and cancellation are reused.
    pub fn open_cursor(
        &self,
        batch_rows: u32,
        batch_bytes: u64,
        allow_materialization: bool,
    ) -> FfiResult<Arc<crate::FfiSelectCursor>> {
        let _timer = NanosGuard::new(&self.native_nanos);
        if !self.cursor_allowed {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "finish the transaction before opening a streaming cursor",
            ));
        }
        if self.executed.swap(true, Ordering::SeqCst) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "the query has been executed already",
            ));
        }
        let options = sparkles::sparql::CursorOptions {
            batch_rows: batch_rows as usize,
            batch_bytes: batch_bytes
                .try_into()
                .map_err(|_| FfiError::new(ErrorKind::Invalid, "batch_bytes is too large"))?,
            fallback: if allow_materialization {
                sparkles::sparql::FallbackPolicy::AllowMaterialization
            } else {
                sparkles::sparql::FallbackPolicy::RejectMaterialization
            },
        };
        let cursor =
            sparkles::sparql::select_cursor(self.snap.clone(), &self.text, &self.opts, &options)?;
        Ok(Arc::new(crate::FfiSelectCursor::new(
            cursor,
            self.labels.clone(),
            self.cancel.clone(),
        )))
    }
}

impl FfiQuery {
    /// Run the query and return the first `first_rows` rows. The result table is freed
    /// in the same call when no rows remain.
    pub fn execute(&self, first_rows: u32) -> FfiResult<Delivery<Execution>> {
        let _timer = NanosGuard::new(&self.native_nanos);
        if self.executed.swap(true, Ordering::SeqCst) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "the query has been executed already",
            ));
        }
        if self.cancel.load(Ordering::Relaxed) {
            return Err(sparkles::Error::Cancelled.into());
        }
        let r = if let Some(executor) = &self.executor {
            if matches!(
                self.parsed_kind,
                Some(FfiQueryKind::Construct | FfiQueryKind::Describe)
            ) && !self.opts.initial_bindings.is_empty()
            {
                let mut promoted = self.opts.clone();
                promote_graph_bindings(&mut promoted);
                sparkles::sparql::query(self.snap.clone(), &self.text, &promoted)?
            } else {
                let mut res = executor(self.snap.clone(), &self.opts)?;
                if res.kind == QueryKind::Select {
                    sparkles::sparql::select_star_order(&self.text, &mut res)?;
                }
                res
            }
        } else {
            sparkles::sparql::query(self.snap.clone(), &self.text, &self.opts)?
        };
        self.finish(r, first_rows)
    }

    /// Run the query as `execute` does, returning the execution together with its native
    /// Rust elapsed nanoseconds (excluding FFI/JVM lifting).
    pub fn execute_timed(&self, first_rows: u32) -> FfiResult<Delivery<TimedExecution>> {
        let execution = self.execute(first_rows)?;
        let native_nanos = self.native_nanos.swap(0, Ordering::Relaxed);
        Ok(execution.map(|execution| TimedExecution {
            execution,
            native_nanos,
        }))
    }

    /// Run the query as `execute` does, or in [`ExecutionMode::Auto`] when `auto` is set
    /// and the query is outside a write transaction. Automatic execution streams every
    /// query (including queries with initial bindings) and `next_batch` then reads the
    /// cursor, so a failure can come from a later batch as well as from this call. The
    /// timing of a streamed query covers the work done for its first batch, which is the
    /// whole query's when that batch ends the rows.
    ///
    /// [`ExecutionMode::Auto`]: sparkles::sparql::ExecutionMode::Auto
    pub fn execute_with(&self, first_rows: u32, auto: bool) -> FfiResult<Delivery<Execution>> {
        // `auto` is the binding's default rather than a request, so a write transaction
        // runs the query eagerly instead of refusing it
        use sparkles::sparql::{Consumer, ExecutionMode};
        let mode = sparkles::sparql::choose_execution(&Consumer {
            default: if auto {
                ExecutionMode::Auto
            } else {
                ExecutionMode::Eager
            },
            in_transaction: !self.cursor_allowed,
            initial_bindings: !self.opts.initial_bindings.is_empty(),
            ..Consumer::default()
        })
        .map_err(|e| FfiError::new(ErrorKind::Invalid, e.message()))?;
        if mode == ExecutionMode::Eager {
            return self.execute(first_rows);
        }
        let _timer = NanosGuard::new(&self.native_nanos);
        if self.executed.swap(true, Ordering::SeqCst) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "the query has been executed already",
            ));
        }
        if self.cancel.load(Ordering::Relaxed) {
            return Err(sparkles::Error::Cancelled.into());
        }
        let options = sparkles::sparql::CursorOptions {
            batch_rows: CURSOR_ROWS,
            batch_bytes: MAX_BATCH_BYTES,
            fallback: sparkles::sparql::FallbackPolicy::AllowMaterialization,
        };
        let promoted;
        let query_opts = if matches!(
            self.parsed_kind,
            Some(FfiQueryKind::Construct | FfiQueryKind::Describe)
        ) && !self.opts.initial_bindings.is_empty()
        {
            let mut o = self.opts.clone();
            promote_graph_bindings(&mut o);
            promoted = o;
            &promoted
        } else {
            &self.opts
        };
        let execution = sparkles::sparql::query_execution(
            self.snap.clone(),
            &self.text,
            query_opts,
            &options,
            mode,
        )?;
        match execution {
            sparkles::sparql::QueryExecution::Select(cursor) => {
                let cursor =
                    crate::FfiSelectCursor::new(*cursor, self.labels.clone(), self.cancel.clone());
                let variables = cursor.variables();
                let mut table = TermTable::streaming(&self.term_cache, self.opts.max_memory_bytes);
                let first = cursor.fill(first_rows, Some(&mut table))?;
                // the timing of the work the first batch did, which is the whole query's
                // when the batch ends the rows
                let timing = Timing::from(&cursor.timing());
                if !first.done {
                    *self.state.lock() = Some(State {
                        rows: Rows::Cursor(Box::new(cursor), table),
                        pos: 0,
                    });
                }
                Ok(first.map(|first| Execution {
                    kind: FfiQueryKind::Select,
                    variables,
                    boolean: false,
                    batch: first.batch,
                    done: first.done,
                    timing,
                }))
            }
            sparkles::sparql::QueryExecution::Graph(cursor) => {
                let kind = FfiQueryKind::from(cursor.kind());
                let mut st = State {
                    rows: Rows::Graph(
                        Box::new(GraphRows {
                            cursor: *cursor,
                            batch: None,
                            row: 0,
                        }),
                        TermTable::streaming(&self.term_cache, self.opts.max_memory_bytes),
                    ),
                    pos: 0,
                };
                let batch = self.batch(&mut st, first_rows)?;
                let Rows::Graph(rows, _) = &st.rows else {
                    unreachable!("the state holds the graph cursor")
                };
                let timing = Timing::from(&rows.cursor.stats().timing);
                let done = !Self::remaining(&st);
                if !done {
                    *self.state.lock() = Some(st);
                }
                Ok(batch.map(|batch| Execution {
                    kind,
                    variables: Vec::new(),
                    boolean: false,
                    batch,
                    done,
                    timing,
                }))
            }
            sparkles::sparql::QueryExecution::Eager(result) => {
                self.finish(result.into_result(), first_rows)
            }
            sparkles::sparql::QueryExecution::Ask(result) => {
                self.finish(result.into_result(), first_rows)
            }
        }
    }

    /// Run the query as `execute_with` does, returning the execution together with its
    /// native Rust elapsed nanoseconds (excluding FFI/JVM lifting).
    pub fn execute_with_timed(
        &self,
        first_rows: u32,
        auto: bool,
    ) -> FfiResult<Delivery<TimedExecution>> {
        let execution = self.execute_with(first_rows, auto)?;
        let native_nanos = self.native_nanos.swap(0, Ordering::Relaxed);
        Ok(execution.map(|execution| TimedExecution {
            execution,
            native_nanos,
        }))
    }

    /// The next batch of up to `max_rows` rows, possibly fewer under a memory budget. Only
    /// a completed batch is delivered. Cancellation or decoding errors end the result.
    pub fn next_batch(&self, max_rows: u32) -> FfiResult<Delivery<Batch>> {
        let _timer = NanosGuard::new(&self.native_nanos);
        let mut guard = self.state.lock();
        let Some(st) = guard.as_mut() else {
            return Ok(Delivery::plain(Batch {
                batch: encode::empty_batch(0),
                done: true,
            }));
        };
        if let Rows::Cursor(cursor, table) = &mut st.rows {
            let batch = cursor.fill(max_rows, Some(table));
            if !matches!(&batch, Ok(b) if !b.done) {
                *guard = None;
            }
            return batch;
        }
        let batch = match self.batch(st, max_rows) {
            Ok(batch) => batch,
            Err(error) => {
                *guard = None;
                return Err(error);
            }
        };
        let done = !Self::remaining(st);
        if done {
            *guard = None;
        }
        Ok(batch.map(|batch| Batch { batch, done }))
    }
}

#[uniffi::export]
impl FfiQuery {
    /// Return and reset the native execution time accumulated by this query, in nanoseconds.
    pub fn take_native_nanos(&self) -> u64 {
        self.native_nanos.swap(0, Ordering::Relaxed)
    }

    /// Ask a running `execute` to stop; it fails with `Cancelled`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Free the result table.
    pub fn release(&self) {
        *self.state.lock() = None;
    }
}

/// A reusable pre-parsed SPARQL query handle (P04 item 32).
///
/// Parses and validates the query once and retains the parsed AST. Eager `SELECT`, `ASK`,
/// and unbound `CONSTRUCT`/`DESCRIBE` executions via [`FfiQuery::execute`] skip re-parsing
/// and plan against the target snapshot; scalar-bound `CONSTRUCT`/`DESCRIBE` executions,
/// streaming cursors (`open_cursor`), and automatic execution (`execute_with`) re-parse
/// from the stored text.
#[derive(uniffi::Object)]
pub struct FfiPlan {
    ds: Weak<crate::Inner>,
    text: String,
    base_opts: QueryOptions,
    include_inferred: Option<bool>,
    inference: crate::inference::Overrides,
    kind: FfiQueryKind,
    variables: Vec<String>,
    parameters: Vec<String>,
    parameter_set: HashSet<String>,
    executor: ParsedExecutor,
}

impl FfiPlan {
    pub(crate) fn new(ds: Arc<crate::Inner>, text: String, options: &QueryOpts) -> FfiResult<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let labels = ds.labels();
        let include_inferred = options.include_inferred;
        let inference = overrides(options.inference.as_deref())?;
        let mut base_opts = options.to_options(&labels, cancel)?;
        base_opts.initial_bindings.clear();
        base_opts.list_bindings.clear();

        let parsed = sparkles::sparql::parse_query(
            &text,
            base_opts.base_iri.as_deref(),
            &base_opts.prefixes,
        )?;
        let sse = parsed.to_sse();
        let meta = inspect_sse(&sse, &text);
        let parameter_set: HashSet<String> = meta.parameters.iter().cloned().collect();
        let executor: ParsedExecutor =
            Arc::new(move |snap, opts| sparkles::sparql::execute_query(snap, &parsed, opts, 0.0));
        Ok(Self {
            ds: Arc::downgrade(&ds),
            text,
            base_opts,
            include_inferred,
            inference,
            kind: meta.kind.into(),
            variables: meta.variables,
            parameters: meta.parameters,
            parameter_set,
            executor,
        })
    }

    fn dataset(&self) -> FfiResult<Arc<crate::Inner>> {
        self.ds
            .upgrade()
            .ok_or_else(|| FfiError::new(ErrorKind::Invalid, "the dataset is closed"))
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_on(
        &self,
        ds: &crate::Inner,
        snap: Arc<Snapshot>,
        labels: Labels,
        cursor_allowed: bool,
        binding_names: &[String],
        binding_values: &[u8],
        timeout_ms: Option<u64>,
        max_rows: Option<u64>,
    ) -> FfiResult<Arc<FfiQuery>> {
        let cancel = Arc::new(AtomicBool::new(false));
        // A prepared plan retains the request, not a stale provider or dataset default.
        let mut opts = self.base_opts.clone();
        if cursor_allowed {
            self.inference
                .apply(&ds.ds, self.include_inferred, &mut opts)?;
        } else {
            self.inference
                .apply_write(&ds.ds, self.include_inferred, &mut opts)?;
        }
        opts.cancel = Some(cancel.clone());
        if let Some(ms) = timeout_ms {
            opts.timeout = Some(Duration::from_millis(ms));
        }
        if let Some(rows) = max_rows {
            opts.max_rows = Some(rows as usize);
        }
        if !binding_names.is_empty() || !binding_values.is_empty() {
            labels.with(|resolve, _| -> FfiResult<()> {
                let mut r = Reader::new(binding_values, resolve);
                let mut seen = HashSet::new();
                for raw in binding_names {
                    let name = raw.strip_prefix(['?', '$']).unwrap_or(raw);
                    if !seen.insert(name) {
                        return Err(FfiError::new(
                            ErrorKind::Invalid,
                            format!("duplicate binding for '?{name}'"),
                        ));
                    }
                    if !self.parameter_set.contains(name) {
                        return Err(FfiError::new(
                            ErrorKind::Invalid,
                            format!(
                                "binding variable '?{name}' is not mentioned in the prepared query"
                            ),
                        ));
                    }
                    match r.item()? {
                        Item::Term(t) => opts.initial_bindings.push((name.to_owned(), t)),
                        Item::None => (),
                        _ => {
                            return Err(FfiError::new(
                                ErrorKind::Invalid,
                                "expected a parameter term",
                            ));
                        }
                    }
                }
                if !r.at_end() {
                    return Err(FfiError::new(ErrorKind::Malformed, "extra parameter data"));
                }
                Ok(())
            })?;
        }
        Ok(Arc::new(FfiQuery::from_plan(
            snap,
            self.text.clone(),
            opts,
            cancel,
            labels,
            ds.term_cache(),
            cursor_allowed,
            self.executor.clone(),
            self.kind,
        )))
    }
}

#[uniffi::export]
impl FfiPlan {
    pub fn kind(&self) -> FfiQueryKind {
        self.kind
    }

    pub fn text(&self) -> String {
        self.text.clone()
    }

    pub fn variables(&self) -> Vec<String> {
        self.variables.clone()
    }

    pub fn parameters(&self) -> Vec<String> {
        self.parameters.clone()
    }

    /// Bind parameters and prepare execution against the dataset's current head snapshot.
    pub fn bind(
        &self,
        binding_names: Vec<String>,
        binding_values: Vec<u8>,
        timeout_ms: Option<u64>,
        max_rows: Option<u64>,
    ) -> FfiResult<Arc<FfiQuery>> {
        let ds = self.dataset()?;
        self.bind_on(
            &ds,
            ds.ds.snapshot(),
            ds.labels(),
            true,
            &binding_names,
            &binding_values,
            timeout_ms,
            max_rows,
        )
    }

    /// Bind parameters and prepare execution against a pinned read transaction's snapshot.
    pub fn bind_read(
        &self,
        txn: Arc<crate::FfiReadTxn>,
        binding_names: Vec<String>,
        binding_values: Vec<u8>,
        timeout_ms: Option<u64>,
        max_rows: Option<u64>,
    ) -> FfiResult<Arc<FfiQuery>> {
        let ds = self.dataset()?;
        if !Arc::ptr_eq(&ds, &txn.ds) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "read transaction belongs to a different dataset",
            ));
        }
        self.bind_on(
            &ds,
            txn.snap.clone(),
            txn.ds.labels(),
            true,
            &binding_names,
            &binding_values,
            timeout_ms,
            max_rows,
        )
    }

    /// Bind parameters and prepare execution against an active write transaction's view.
    pub fn bind_write(
        &self,
        txn: Arc<crate::FfiWriteTxn>,
        binding_names: Vec<String>,
        binding_values: Vec<u8>,
        timeout_ms: Option<u64>,
        max_rows: Option<u64>,
    ) -> FfiResult<Arc<FfiQuery>> {
        let ds = self.dataset()?;
        if !Arc::ptr_eq(&ds, &txn.ds) {
            return Err(FfiError::new(
                ErrorKind::Invalid,
                "write transaction belongs to a different dataset",
            ));
        }
        let snap = txn.view()?;
        self.bind_on(
            &ds,
            snap,
            txn.labels(),
            false,
            &binding_names,
            &binding_values,
            timeout_ms,
            max_rows,
        )
    }
}
