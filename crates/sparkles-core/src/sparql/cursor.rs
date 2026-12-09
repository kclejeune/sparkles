//! Fallible pull execution over a captured snapshot. Unsupported subtrees are
//! explicit, lazy materialization barriers; the eager query API is unchanged.

use super::ctx::OwnedCharge;
use super::expr::Expr;
use super::exprcache::Report as ExprReport;
use super::plan::{Kind, Node, RangeSpec, ScanSpec};
use super::table::VarId;
use super::{Ctx, PlanInfo, QueryKind, QueryOptions, QueryResult, Table, Timing, depth, exec};
use crate::error::{Error, Result};
use crate::id::Id;
use crate::index::{Key, pad};
use crate::store::{Chunk, Snapshot};
use oxrdf::Term;
use rustc_hash::FxHashSet;
use serde::Serialize;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

pub(super) mod binary;
mod bind;
mod cached;
mod countjoin;
mod distinct;
mod expand;
mod extsort;
mod filter;
pub mod graph;
mod group;
mod history;
mod joinspill;
mod leaf;
pub use graph::{GraphBatch, GraphCursor, graph_cursor};
pub(super) use joinspill::row_hash;
mod merge;
mod pathsearch;
mod propertyfn;
mod ripple;
mod service;
mod spatial;
mod text;
mod topk;
mod view;
mod walk;
mod whole;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FallbackPolicy {
    /// Unsupported operators execute eagerly on first demand, under the same limits.
    #[default]
    AllowMaterialization,
    /// Reject any unsupported operator before it executes.
    RejectMaterialization,
}

/// How the strict policy's refusal of an eager fallback begins, so that code that turns
/// other errors into values, as an EXISTS in an expression does, can tell it apart.
pub(crate) const REFUSAL: &str = "cursor requires materialization at ";

/// How the strict policy's refusal of a SERVICE response that gives its results before
/// the variables of its head begins. Every other SERVICE error begins with words of its
/// own or with the endpoint's URL, which the query names, and puts what an endpoint sent
/// after them, so an endpoint cannot make its failure read as this refusal.
pub(crate) const LATE_HEAD: &str = "a strict cursor cannot stream a SERVICE response whose results come before the variables of its head: ";

impl FallbackPolicy {
    /// The policy for work an operator decides on at its first pull: the strict one when
    /// either the operator's or its query's cursor is strict. An EXISTS pattern's
    /// operators are built under the permissive policy, so their own may not be the
    /// query's.
    pub(crate) fn at_pull(self, ctx: &Ctx) -> Self {
        if ctx.strict_cursor.load(std::sync::atomic::Ordering::Relaxed) {
            Self::RejectMaterialization
        } else {
            self
        }
    }
}

#[derive(Clone, Debug)]
pub struct CursorOptions {
    pub batch_rows: usize,
    /// Target bytes of IDs per batch; a single wide row may exceed the target.
    pub batch_bytes: usize,
    pub fallback: FallbackPolicy,
}

impl Default for CursorOptions {
    fn default() -> Self {
        Self {
            batch_rows: 4096,
            batch_bytes: 1 << 20,
            fallback: Default::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CursorStatus {
    Open,
    Complete,
    Stopped,
    Failed,
}

impl CursorStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Complete => "complete",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }
}

/// Capability and partial runtime information. Incremental production can still
/// retain growing state (for example query-created strings).
///
/// A written node and its operator carry the same `id`, the path of child indexes from
/// the root, as the nodes of an eager plan do (see [`PlanInfo`]). A plan deeper than
/// [`MAX_ID_DEPTH`](super::exec::MAX_ID_DEPTH) levels is written without ids, in plan
/// format 2.
#[derive(Clone, Debug, Default)]
pub struct CursorPlan {
    pub operator: PlanInfo,
    pub materializes: bool,
    pub full_input_before_output: bool,
    pub growing_state: bool,
    /// Whether this operator's runtime counts cover its complete execution.
    pub complete: bool,
    pub reason: Option<String>,
    pub children: Vec<CursorPlan>,
}

impl Serialize for CursorPlan {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        if self.depth() <= super::exec::MAX_ID_DEPTH {
            self.write(Some("0"), false, s)
        } else {
            self.write(None, true, s)
        }
    }
}

impl CursorPlan {
    /// The levels of the plan: 1 for a plan of one node.
    pub fn depth(&self) -> usize {
        let mut deepest = 0;
        let mut todo = vec![(self, 1)];
        while let Some((n, d)) = todo.pop() {
            deepest = deepest.max(d);
            todo.extend(n.children.iter().map(|c| (c, d + 1)));
        }
        deepest
    }

    /// Write the node `id` and its children, or the plan without ids from its `root`.
    fn write<S: serde::Serializer>(
        &self,
        id: Option<&str>,
        root: bool,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        struct Operator<'a>(&'a PlanInfo, Option<&'a str>);
        impl Serialize for Operator<'_> {
            fn serialize<S: serde::Serializer>(
                &self,
                s: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(None)?;
                self.0.serialize_members(self.1, &mut m)?;
                m.serialize_entry("children", &[] as &[PlanInfo])?;
                m.end()
            }
        }
        struct Child<'a>(&'a CursorPlan, Option<String>);
        impl Serialize for Child<'_> {
            fn serialize<S: serde::Serializer>(
                &self,
                s: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                self.0.write(self.1.as_deref(), false, s)
            }
        }
        // a plan nests up to `MAX_PLAN_DEPTH` levels, as in `PlanWithId`
        stacker::maybe_grow(
            super::exec::PLAN_RED_ZONE,
            super::exec::PLAN_STACK_SEGMENT,
            || {
                let mut m = s.serialize_map(None)?;
                if root {
                    m.serialize_entry("planFormat", &super::exec::PLAN_FORMAT)?;
                }
                if let Some(id) = id {
                    m.serialize_entry("id", id)?;
                }
                m.serialize_entry("operator", &Operator(&self.operator, id))?;
                m.serialize_entry("materializes", &self.materializes)?;
                m.serialize_entry("fullInputBeforeOutput", &self.full_input_before_output)?;
                m.serialize_entry("growingState", &self.growing_state)?;
                m.serialize_entry("complete", &self.complete)?;
                m.serialize_entry("reason", &self.reason)?;
                let children: Vec<Child<'_>> = self
                    .children
                    .iter()
                    .enumerate()
                    .map(|(i, c)| Child(c, id.map(|id| format!("{id}.{i}"))))
                    .collect();
                m.serialize_entry("children", &children)?;
                m.end()
            },
        )
    }

    pub fn has_materialization(&self) -> bool {
        self.materializes || self.children.iter().any(Self::has_materialization)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorStats {
    pub status: CursorStatus,
    pub emitted_rows: u64,
    pub rows_produced: u64,
    pub mem_peak_bytes: u64,
    /// the most the query held of the server's memory pool (`None` without a pool)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granted_bytes: Option<u64>,
    pub timing: Timing,
    pub error: Option<String>,
    /// Whether a DESCRIBE stopped at its limit of triples, which the eager answer reports
    /// as [`super::QueryResult::describe_truncated`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub describe_truncated: bool,
}

/// See [`QueryCursor::memory_meter`]. A meter keeps the query's context, and with it
/// the snapshot and the grant, alive until it is dropped, so a test drops it with the
/// cursor.
#[doc(hidden)]
pub struct MemoryMeter(Arc<Ctx>);

impl MemoryMeter {
    /// The admitted bytes now: exact, where a pool grant's `used` is a reservation
    /// that grows in steps and is given back late. It takes no lock and allocates
    /// nothing, so an allocator may call it.
    pub fn live_bytes(&self) -> u64 {
        self.0.live_bytes()
    }
}

/// An immutable batch. Keeping it alive keeps its capacity on the query's budget
/// and pins the snapshot/local vocabulary needed to resolve its private IDs.
#[derive(Clone)]
pub struct QueryBatch {
    inner: Arc<BatchBacking>,
}

struct BatchBacking {
    buffer: BatchBuffer,
    variables: Arc<Variables>,
    ctx: Arc<Ctx>,
    _header: OwnedCharge,
}

// Projected names and IDs have one physical owner shared by cursor and batches.
// The vectors retire before the actual original charge, including error paths.
pub(super) struct Variables {
    pub(super) names: Vec<String>,
    pub(super) ids: Vec<VarId>,
    _charge: super::ctx::OutputCredit,
}

pub(super) fn arc_backing_bytes<T>(ctx: &Ctx) -> Result<u64> {
    let (layout, _) = std::alloc::Layout::new::<[std::sync::atomic::AtomicUsize; 2]>()
        .extend(std::alloc::Layout::new::<T>())
        .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
    u64::try_from(layout.pad_to_align().size()).map_err(|_| ctx.memory_exceeded(u64::MAX))
}

/// How many steps of the bounded per-variable loops in [`Variables::new`] run between
/// cancellation checks. A check can read the clock, which costs far more than a step on
/// some virtual machines, so a query with few variables makes one check, after admission.
const CHECK_EVERY: usize = 1024;

impl Variables {
    fn projection(pattern: &spargebra::algebra::GraphPattern) -> Option<&[oxrdf::Variable]> {
        use spargebra::algebra::GraphPattern;
        match pattern {
            GraphPattern::Project { variables, .. } => Some(variables),
            GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. } => Self::projection(inner),
            _ => None,
        }
    }

    /// Estimate the retained credit and transient `SELECT *` workspace credit that
    /// [`Variables::new`] will charge for `(pattern, node_vars, query)`.
    pub(super) fn estimate_bytes(
        ctx: &Ctx,
        pattern: Option<&spargebra::algebra::GraphPattern>,
        node_vars: &[VarId],
        query: &str,
    ) -> Result<(u64, u64)> {
        Self::estimate(
            ctx,
            pattern.and_then(Self::projection),
            node_vars,
            query,
            arc_backing_bytes::<Self>(ctx)?,
        )
    }

    fn estimate(
        ctx: &Ctx,
        projected: Option<&[oxrdf::Variable]>,
        node_vars: &[VarId],
        query: &str,
        header: u64,
    ) -> Result<(u64, u64)> {
        let count = projected.map_or(node_vars.len(), <[_]>::len);
        let overflow = || ctx.memory_exceeded(u64::MAX);
        let (text_bytes, longest) = {
            let names = projected.is_none().then(|| ctx.var_names.read());
            let mut bytes = 0usize;
            let mut longest = 0usize;
            for index in 0..count {
                if index > 0 && index.is_multiple_of(CHECK_EVERY) {
                    ctx.check()?;
                }
                let name = match projected {
                    Some(variables) => variables[index].as_str(),
                    None => names
                        .as_ref()
                        .expect("unprojected query variables")
                        .get(node_vars[index] as usize)
                        .ok_or_else(|| Error::invalid("invalid cursor output variable"))?
                        .as_str(),
                };
                bytes = bytes.checked_add(name.len()).ok_or_else(overflow)?;
                longest = longest.max(name.len());
            }
            (bytes, longest)
        };
        // The eager path passes no query text, so it skips the pattern match.
        let star = !query.is_empty() && super::is_select_star(query);
        // Existing star ordering may retain its order and cached keys together,
        // plus two pattern strings. No transient names/IDs are cloned here.
        let workspace = if star {
            let bytes = count
                .checked_mul(3 * std::mem::size_of::<usize>())
                .and_then(|n| longest.checked_add(64)?.checked_mul(4)?.checked_add(n))
                .and_then(|n| n.checked_add(256))
                .ok_or_else(overflow)?;
            u64::try_from(bytes).map_err(|_| overflow())?
        } else {
            0
        };
        let payload = count
            .checked_mul(std::mem::size_of::<String>() + std::mem::size_of::<VarId>())
            .and_then(|n| n.checked_add(text_bytes))
            .ok_or_else(overflow)?;
        let retained = header
            .checked_add(u64::try_from(payload).map_err(|_| overflow())?)
            .ok_or_else(overflow)?;
        Ok((retained, workspace))
    }

    pub(super) fn new(
        ctx: &Arc<Ctx>,
        pattern: &spargebra::algebra::GraphPattern,
        node_vars: &[VarId],
        query: &str,
    ) -> Result<Arc<Self>> {
        Ok(Arc::new(Self::build(
            ctx,
            pattern,
            node_vars,
            query,
            arc_backing_bytes::<Self>(ctx)?,
        )?))
    }

    /// An eager result owns the variables inline and pays for that storage when
    /// it admits its result backing. The variable vectors and names are paid here.
    pub(super) fn eager(
        ctx: &Arc<Ctx>,
        pattern: &spargebra::algebra::GraphPattern,
        node_vars: &[VarId],
    ) -> Result<Self> {
        Self::build(ctx, pattern, node_vars, "", 0)
    }

    fn build(
        ctx: &Arc<Ctx>,
        pattern: &spargebra::algebra::GraphPattern,
        node_vars: &[VarId],
        query: &str,
        header: u64,
    ) -> Result<Self> {
        let projected = Self::projection(pattern);
        let count = projected.map_or(node_vars.len(), <[_]>::len);
        let overflow = || ctx.memory_exceeded(u64::MAX);
        let (bytes, workspace_bytes) = Self::estimate(ctx, projected, node_vars, query, header)?;
        let star = workspace_bytes > 0;
        let workspace = if star {
            Some(ctx.charge(workspace_bytes)?)
        } else {
            None
        };
        let charge = ctx.charge(bytes)?;
        #[cfg(test)]
        {
            use crate::algo::memory::probe;
            probe::at(probe::Point::Allocation("query-variable-backing", count));
            if probe::fails("query-variable-backing") {
                return Err(Error::invalid(
                    "injected cursor variable allocation failure",
                ));
            }
        }
        ctx.check()?;
        let mut names = Vec::new();
        let mut ids = Vec::new();
        names
            .try_reserve_exact(count)
            .map_err(|_| Error::invalid("cursor name allocation failed"))?;
        ids.try_reserve_exact(count)
            .map_err(|_| Error::invalid("cursor variable allocation failed"))?;
        if names.capacity() != count || ids.capacity() != count {
            return Err(Error::invalid("cursor variable capacity exceeds admission"));
        }
        {
            // Drop this read guard before any charge can retire or notify a parent.
            let original = ctx.var_names.read();
            for index in 0..count {
                if index > 0 && index.is_multiple_of(CHECK_EVERY) {
                    ctx.check()?;
                }
                let (id, text) = match projected {
                    Some(variables) => {
                        let text = variables[index].as_str();
                        let id = original
                            .iter()
                            .position(|name| name == text)
                            .ok_or_else(|| Error::invalid("unregistered cursor output variable"))?;
                        (VarId::try_from(id).map_err(|_| overflow())?, text)
                    }
                    None => (
                        node_vars[index],
                        original
                            .get(node_vars[index] as usize)
                            .ok_or_else(|| Error::invalid("invalid cursor output variable"))?
                            .as_str(),
                    ),
                };
                let mut copied = String::new();
                copied
                    .try_reserve_exact(text.len())
                    .map_err(|_| Error::invalid("cursor name allocation failed"))?;
                if copied.capacity() != text.len() {
                    return Err(Error::invalid("cursor name capacity exceeds admission"));
                }
                // Copy whole runs of up to CHECK_EVERY bytes, checking between runs, so
                // a short name is one copy and a long one still polls.
                let mut rest = text;
                loop {
                    let mut end = rest.len().min(CHECK_EVERY);
                    while !rest.is_char_boundary(end) {
                        end -= 1;
                    }
                    copied.push_str(&rest[..end]);
                    rest = &rest[end..];
                    if rest.is_empty() {
                        break;
                    }
                    ctx.check()?;
                }
                names.push(copied);
                ids.push(id);
            }
        }
        if star
            && let Some(mut order) =
                super::select_star_columns_checked(query, &names, || ctx.check())?
        {
            let mut steps = 0usize;
            let mut step = || {
                steps += 1;
                if steps.is_multiple_of(CHECK_EVERY) {
                    ctx.check()
                } else {
                    Ok(())
                }
            };
            for first in 0..order.len() {
                step()?;
                let mut at = first;
                while order[at] != at {
                    step()?;
                    let next = order[at];
                    order[at] = at;
                    if next == first {
                        break;
                    }
                    names.swap(at, next);
                    ids.swap(at, next);
                    at = next;
                }
            }
        }
        let variables = Self {
            names,
            ids,
            _charge: charge.into_output(ctx),
        };
        drop(workspace);
        Ok(variables)
    }
}

enum BatchBuffer {
    Owned(Buffer),
    Shared(SharedBatch),
}

struct SharedBatch {
    shared: Arc<SharedBlock>,
    columns: [usize; 4],
    start: usize,
    end: usize,
    _charge: OwnedCharge,
}

/// A decoded block that shared batches hand out, with the charge of its decoded columns,
/// which lasts while the scan reads the block or any of the batches is held.
struct SharedBlock {
    block: crate::index::Block,
    _charge: OwnedCharge,
}

enum SharedAttempt {
    Unsupported,
    Ready(Option<SharedBatch>),
}

impl QueryBatch {
    fn new(buffer: BatchBuffer, variables: Arc<Variables>, ctx: &Arc<Ctx>) -> Result<Self> {
        ctx.check()?;
        let header = OwnedCharge::new(ctx, arc_backing_bytes::<BatchBacking>(ctx)?)?;
        #[cfg(test)]
        {
            use crate::algo::memory::probe;
            probe::at(probe::Point::Allocation("query-batch-backing", 1));
            if probe::fails("query-batch-backing") {
                return Err(Error::invalid("injected query batch allocation failure"));
            }
        }
        ctx.check()?;
        Ok(Self {
            inner: Arc::new(BatchBacking {
                buffer,
                variables,
                ctx: ctx.clone(),
                _header: header,
            }),
        })
    }

    #[cfg(test)]
    fn test_live_bytes(&self) -> u64 {
        self.inner.ctx.live_bytes()
    }

    pub fn variables(&self) -> &[String] {
        &self.inner.variables.names
    }
    pub fn len(&self) -> usize {
        match &self.inner.buffer {
            BatchBuffer::Owned(buffer) => buffer.table.len(),
            BatchBuffer::Shared(batch) => batch.end - batch.start,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn width(&self) -> usize {
        self.inner.variables.names.len()
    }

    /// Decode a cell into an immutable owner of its physical payload and original
    /// query credit. UNDEF is None; invalid coordinates are an error. Cloning a
    /// returned handle shares that same backing without copying the term.
    /// Decoding is new work: current controls or insufficient remaining credit
    /// can refuse it after production stops. Already decoded handles still borrow
    /// their immutable payload without allocating or restarting production.
    pub fn term(&self, row: usize, column: usize) -> Result<Option<super::output::OwnedTerm>> {
        self.inner.ctx.check()?;
        if row >= self.len() || column >= self.width() {
            return Err(Error::invalid("query batch cell is out of bounds"));
        }
        let id = self.id(row, column);
        self.output_budget().decode(id)
    }

    /// Receiving admission for explicit independent copies into this query.
    pub fn output_budget(&self) -> super::output::OutputBudget {
        super::output::OutputBudget::new(self.inner.ctx.clone())
    }

    /// Legacy uncredited encoder decode. This does not return a retained query
    /// output owner and cannot be used as a bounded output helper. Its native
    /// caller must retain separately admitted encoding storage through the actual
    /// foreign copy/free point; use [`QueryBatch::term`] for retained cells.
    pub fn transient_term(&self, key: u64) -> Option<Term> {
        self.inner.ctx.transient_batch_term(Id(key))
    }

    /// A key of the cell's term that is the same for every cell of the query that holds
    /// the same internal id, so that a writer can encode each term once without decoding
    /// it first. UNDEF is None. Two keys can still name equal terms.
    pub fn key(&self, row: usize, column: usize) -> Result<Option<u64>> {
        if row >= self.len() || column >= self.width() {
            return Err(Error::invalid("query batch cell is out of bounds"));
        }
        let id = self.id(row, column);
        Ok((!id.is_undef()).then_some(id.0))
    }

    /// Decode one complete row before publishing its immutable credited handle.
    /// A cell handle obtained from it retains the whole row backing.
    pub fn row(&self, row: usize) -> Result<super::output::OwnedRow> {
        self.inner.ctx.check()?;
        if row >= self.len() {
            return Err(Error::invalid("query batch row is out of bounds"));
        }
        self.output_budget()
            .decode_rows(1, self.width(), |_, column| self.id(row, column))?
            .row_handle(0)
    }

    /// [`QueryBatch::term`] for a writer that has reserved [`QueryBatch::cell_bytes`] for
    /// the cell, for example through [`DecodedBatch::row_bytes`].
    pub(super) fn reserved_term(&self, row: usize, column: usize) -> Result<Option<Term>> {
        if row >= self.len() || column >= self.width() {
            return Err(Error::invalid("query batch cell is out of bounds"));
        }
        self.inner.ctx.reserved_batch_term(self.id(row, column))
    }

    /// [`QueryBatch::term`] for a writer that holds one reservation for its row: `cover`
    /// is asked for the cell's [`QueryBatch::cell_bytes`] before the term is built, and
    /// the key is decoded once.
    pub(super) fn covered_term(
        &self,
        row: usize,
        column: usize,
        cover: impl FnMut(u64) -> Result<()>,
    ) -> Result<Option<Term>> {
        if row >= self.len() || column >= self.width() {
            return Err(Error::invalid("query batch cell is out of bounds"));
        }
        self.inner
            .ctx
            .covered_batch_term(self.id(row, column), cover)
    }

    pub(super) fn cell_bytes(&self, row: usize, column: usize) -> Result<u64> {
        self.inner.ctx.decoded_bytes(self.id(row, column))
    }

    pub(super) fn id(&self, row: usize, column: usize) -> Id {
        match &self.inner.buffer {
            BatchBuffer::Owned(buffer) => buffer.table.get(row, column),
            BatchBuffer::Shared(batch) => {
                Id(batch.shared.block.cols[batch.columns[column]][batch.start + row])
            }
        }
    }

    fn owned_table(&self) -> &Table {
        let BatchBuffer::Owned(buffer) = &self.inner.buffer else {
            unreachable!("graph inputs use owned ID batches")
        };
        &buffer.table
    }

    /// Optional writer cache: decode each selected base-vocabulary key once in
    /// sorted order. Its terms and construction scratch stay on this query's
    /// budget. A refused cache is discarded before returning the row-wise path.
    pub(super) fn decoded(&self) -> Result<Option<DecodedBatch<'_>>> {
        Ok(self
            .term_cache()?
            .map(|cache| DecodedBatch { batch: self, cache }))
    }

    /// The terms of [`QueryBatch::decoded`] without the borrow of the batch, so that
    /// another thread can build them while the writer serializes the batch before it.
    pub(in crate::sparql) fn term_cache(&self) -> Result<Option<TermCache>> {
        match TermCache::new(self) {
            Ok(cache) => Ok(Some(cache)),
            Err(Error::BudgetExceeded(b)) if b.kind == crate::error::BudgetKind::Memory => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Optional pre-formatted wire cache for TSV/CSV/JSON/XML cursor serialization:
    /// decodes distinct base-vocabulary keys in sorted front-coded block order (in
    /// parallel across Rayon threads on large batches) straight into flat wire-byte
    /// arenas with zero `Term` heap allocations. Returns `Ok(None)` for small batches,
    /// batches with no `Tag::Vocab` cells, or when the memory budget declines the cache.
    pub(in crate::sparql) fn wire_cache(
        &self,
        fmt: super::results::encode::WireFormat,
    ) -> Result<Option<WireBatchCache>> {
        WireBatchCache::try_new(self, fmt, None)
    }

    /// [`QueryBatch::wire_cache`] with every row of the batch also rendered whole (see
    /// [`super::results::rendered`]), for a writer that writes the batch's rows in order
    /// without checking each row's size first. `bytes_per_row` is the expected size of a
    /// row.
    pub(in crate::sparql) fn wire_cache_rendered(
        &self,
        fmt: super::results::encode::WireFormat,
        bytes_per_row: usize,
    ) -> Result<Option<WireBatchCache>> {
        #[cfg(test)]
        if !self.is_empty() && self.width() > 0 {
            let key = (Arc::as_ptr(&self.inner.ctx) as usize, self.id(0, 0));
            if WIRE_DECODE_FAILS.lock().contains(&key) {
                return Err(Error::invalid("injected wire decode failure"));
            }
        }
        WireBatchCache::try_new(self, fmt, Some(bytes_per_row))
    }
}

/// The batches, by their query's context and their first cell, whose rendered wire
/// decoding fails (for tests). The decoding runs on the pool, so the failure is chosen
/// here rather than by a thread's probe.
#[cfg(test)]
static WIRE_DECODE_FAILS: parking_lot::Mutex<Vec<(usize, Id)>> =
    parking_lot::Mutex::new(Vec::new());

/// The most batches whose wire bytes [`QueryCursor::for_each_wire_decoded`] decodes at
/// once while its writer writes the batches before them. Once rows are rendered ahead,
/// writing a batch takes a fraction of decoding it, and the serial part of each batch's
/// decoding (collecting and sorting its ids) bounds the writer unless several batches
/// decode at once. Locally, a 500,000-row TSV export took 58 ms decoding one batch
/// ahead, 26 ms with three, 20 ms with five and 18 ms with eight, holding up to sixteen
/// 4,096-row batches with their wire bytes and rendered rows, about 11 MiB.
const WIRE_AHEAD: usize = 8;

/// The wire cache of a batch decoding ahead of the writer, once its task has built it.
#[derive(Default)]
struct WireSlot(parking_lot::Mutex<Option<Result<Option<WireBatchCache>>>>);

/// How many batches to decode at once ahead of the writer: as many as [`WIRE_AHEAD`] and
/// the pool allow while the memory budget has room for twice that many batches of what
/// the first batch took, the group being written and the group being decoded.
fn wire_ahead_depth(memory_remaining: u64, took: u64) -> usize {
    let most = WIRE_AHEAD
        .min(rayon::current_num_threads().saturating_sub(1))
        .max(1);
    (1..=most)
        .rev()
        .find(|&d| memory_remaining >= took.saturating_mul(2 * d as u64))
        .unwrap_or(1)
}

/// Minimum rows in a cursor batch to build a sorted-ID [`WireBatchCache`]. Smaller
/// batches stay on zero-allocation per-row direct raw-key/inline formatting.
const CURSOR_WIRE_MIN_ROWS: usize = 64;
/// Minimum distinct `Tag::Vocab` IDs in a cursor batch to fan out wire decoding across
/// Rayon threads.
const CURSOR_PAR_WIRE_MIN: usize = 1024;
/// Minimum distinct `Tag::Vocab` IDs per Rayon worker task in [`WireBatchCache`].
const CURSOR_PAR_WIRE_TASK: usize = 512;

#[derive(Clone, Copy)]
struct CursorWireEntry {
    arena: u16,
    start: u32,
    len: u32,
}

impl CursorWireEntry {
    const FALLBACK: u16 = u16::MAX;
}

/// One pre-decoded cell from a [`WireDecodedBatch`]: either ready-to-write wire bytes in
/// the active format or a borrowed `Term` fallback (blank nodes, triple terms, or lossy
/// UTF-8 keys).
pub(in crate::sparql) enum WireCell<'a> {
    Wire(&'a [u8]),
    Term(&'a Term),
}

struct CursorWirePart {
    // Drop payload buffers before releasing the part's owned memory charge.
    arena: Vec<u8>,
    entries: Vec<CursorWireEntry>,
    fallback: Vec<Term>,
    charge: OwnedCharge,
}

struct CursorWireArenaWriter<'a> {
    arena: &'a mut Vec<u8>,
    charge: &'a mut OwnedCharge,
    held: &'a mut u64,
    ahead: &'a mut u64,
    budget_refused: bool,
}

impl CursorWireArenaWriter<'_> {
    fn grow(&mut self, add: usize) -> std::io::Result<()> {
        let Some(needed) = self.arena.len().checked_add(add) else {
            return Err(std::io::Error::other("cursor wire arena overflow"));
        };
        if needed > u32::MAX as usize {
            return Err(std::io::Error::other("cursor wire arena u32 overflow"));
        }
        let old_cap = self.arena.capacity();
        let new_cap = needed
            .max(old_cap.saturating_mul(2))
            .max(4096)
            .min(u32::MAX as usize);
        let need_bytes = new_cap as u64;
        if need_bytes > *self.ahead {
            let more = (need_bytes - *self.ahead).max(TERM_RESERVE);
            if self
                .charge
                .try_resize_optional(self.held.saturating_add(more))
            {
                *self.held = self.held.saturating_add(more);
                *self.ahead = self.ahead.saturating_add(more);
            } else if more > need_bytes - *self.ahead
                && self
                    .charge
                    .try_resize_optional(self.held.saturating_add(need_bytes - *self.ahead))
            {
                *self.held = self.held.saturating_add(need_bytes - *self.ahead);
                *self.ahead = need_bytes;
            } else {
                self.budget_refused = true;
                return Err(std::io::Error::other("cursor wire arena budget refused"));
            }
        }
        let mut next = Vec::new();
        if next.try_reserve_exact(new_cap).is_err() {
            self.budget_refused = true;
            return Err(std::io::Error::other("cursor wire arena allocation failed"));
        }
        next.extend_from_slice(self.arena);
        *self.arena = next;
        *self.ahead -= (new_cap - old_cap) as u64;
        Ok(())
    }
}

impl std::io::Write for CursorWireArenaWriter<'_> {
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

enum WirePartBuild {
    Ready(CursorWirePart),
    Declined,
}

/// Pre-formatted wire bytes for all base-vocabulary cells of one [`QueryBatch`], decoded
/// once per distinct ID in sorted front-coded block order (in parallel across Rayon
/// workers on large batches). Holds its memory charges until dropped.
pub(in crate::sparql) struct WireBatchCache {
    // Rust drops fields in declaration order: drop arenas, entries, fallback, and slots
    // before releasing their query memory charges.
    arenas: Vec<Vec<u8>>,
    entries: Vec<CursorWireEntry>,
    fallback: Vec<Term>,
    slots: Vec<u32>,
    /// the batch's rows rendered whole for its writer
    rendered: Option<super::results::rendered::RenderedRows>,
    _charges: Vec<OwnedCharge>,
}

impl WireBatchCache {
    fn decode_part(
        ctx: &Arc<Ctx>,
        part: &[u64],
        fmt: super::results::encode::WireFormat,
    ) -> Result<WirePartBuild> {
        ctx.check()?;
        let entries_bytes = (part.len() as u64)
            .saturating_mul(std::mem::size_of::<CursorWireEntry>() as u64)
            .saturating_add(256);
        let Some(mut charge) = OwnedCharge::try_new_optional(ctx, entries_bytes) else {
            return Ok(WirePartBuild::Declined);
        };
        let mut held = entries_bytes;
        let mut ahead = 0u64;
        let mut entries = Vec::with_capacity(part.len());
        let mut arena = Vec::new();
        let mut fallback: Vec<Term> = Vec::new();
        let mut scratch: Option<super::ctx::Charge<'_>> = None;
        let mut scratch_reserved = 0u64;
        let declined = std::cell::Cell::new(false);

        let res = ctx.snap.generation.vocab.get_sorted_checked(
            part,
            |need| -> Result<()> {
                ctx.check()?;
                let bytes = (need as u64).saturating_mul(2);
                if bytes > scratch_reserved {
                    let delta = bytes - scratch_reserved;
                    let ok = match &scratch {
                        Some(c) => c.try_resize_optional(bytes),
                        None => match ctx.try_charge_optional(delta) {
                            Some(c) => {
                                scratch = Some(c);
                                true
                            }
                            None => false,
                        },
                    };
                    if !ok {
                        declined.set(true);
                        return Err(Error::invalid("cursor wire scratch declined"));
                    }
                    scratch_reserved = bytes;
                }
                Ok(())
            },
            |_, key| -> Result<()> {
                if entries.len().is_multiple_of(1024) {
                    ctx.check()?;
                }
                if let Some(term_ref) = super::results::encode::text_key_as_term_ref(key) {
                    let start = arena.len();
                    let mut writer = CursorWireArenaWriter {
                        arena: &mut arena,
                        charge: &mut charge,
                        held: &mut held,
                        ahead: &mut ahead,
                        budget_refused: false,
                    };
                    let write_res = fmt.write_term(&mut writer, term_ref);
                    if writer.budget_refused {
                        declined.set(true);
                        return Err(Error::invalid("cursor wire arena declined"));
                    }
                    if write_res.is_ok()
                        && let Ok(start_u32) = u32::try_from(start)
                        && let Ok(len_u32) = u32::try_from(arena.len() - start)
                    {
                        entries.push(CursorWireEntry {
                            arena: 0,
                            start: start_u32,
                            len: len_u32,
                        });
                        return Ok(());
                    }
                    arena.truncate(start);
                }
                let fb_bytes = (key.len() as u64).saturating_mul(8).saturating_add(128);
                if fb_bytes > ahead {
                    let more = (fb_bytes - ahead).max(TERM_RESERVE);
                    if charge.try_resize_optional(held.saturating_add(more)) {
                        held = held.saturating_add(more);
                        ahead = ahead.saturating_add(more);
                    } else if more > fb_bytes - ahead
                        && charge.try_resize_optional(held.saturating_add(fb_bytes - ahead))
                    {
                        held = held.saturating_add(fb_bytes - ahead);
                        ahead = fb_bytes;
                    } else {
                        declined.set(true);
                        return Err(Error::invalid("cursor wire fallback declined"));
                    }
                }
                ahead -= fb_bytes;
                let fb_idx = match u32::try_from(fallback.len()) {
                    Ok(idx) => idx,
                    Err(_) => {
                        declined.set(true);
                        return Err(Error::invalid("cursor wire fallback overflow"));
                    }
                };
                fallback.push(crate::id::key_to_term(key));
                entries.push(CursorWireEntry {
                    arena: CursorWireEntry::FALLBACK,
                    start: fb_idx,
                    len: 0,
                });
                Ok(())
            },
        );
        drop(scratch);
        if declined.get() {
            return Ok(WirePartBuild::Declined);
        }
        res?;
        if entries.len() != part.len() {
            // Missing vocabulary ID: fall back to row-wise path so error/skip semantics
            // match `TermCache` and direct row decoding identically.
            return Ok(WirePartBuild::Declined);
        }
        Ok(WirePartBuild::Ready(CursorWirePart {
            arena,
            entries,
            fallback,
            charge,
        }))
    }

    fn try_new(
        batch: &QueryBatch,
        fmt: super::results::encode::WireFormat,
        render: Option<usize>,
    ) -> Result<Option<Self>> {
        use rayon::prelude::*;
        if batch.len() < CURSOR_WIRE_MIN_ROWS || batch.width() == 0 {
            return Ok(None);
        }
        let ctx = &batch.inner.ctx;
        ctx.check()?;
        let Some(cells) = batch
            .len()
            .checked_mul(batch.width())
            .filter(|&n| n < u32::MAX as usize)
        else {
            return Ok(None);
        };
        let pairs_bytes = (cells as u64)
            .saturating_mul(std::mem::size_of::<(u64, u32)>() as u64)
            .saturating_add(1024);
        let Some(pairs_charge) = ctx.try_charge_optional(pairs_bytes) else {
            return Ok(None);
        };
        let mut pairs: Vec<(u64, u32)> = Vec::with_capacity(cells);
        for column in 0..batch.width() {
            for row in 0..batch.len() {
                if row.is_multiple_of(1024) {
                    ctx.check()?;
                }
                let id = batch.id(row, column);
                if id.tag() == crate::id::Tag::Vocab {
                    pairs.push((id.payload(), (column * batch.len() + row) as u32));
                }
            }
        }
        if pairs.is_empty() {
            drop(pairs);
            drop(pairs_charge);
            return Ok(None);
        }
        sort_pairs(ctx, &mut pairs);
        ctx.check()?;
        let mut distinct = 0usize;
        let mut prev = None;
        for &(id, _) in &pairs {
            if prev != Some(id) {
                distinct += 1;
                prev = Some(id);
            }
        }
        let slots_bytes = (cells as u64)
            .saturating_mul(std::mem::size_of::<u32>() as u64)
            .saturating_add(
                (distinct as u64).saturating_mul(std::mem::size_of::<CursorWireEntry>() as u64),
            )
            .saturating_add(1024);
        let Some(mut base_charge) = OwnedCharge::try_new_optional(ctx, slots_bytes) else {
            drop(pairs);
            drop(pairs_charge);
            return Ok(None);
        };
        let ids_bytes = (distinct as u64)
            .saturating_mul(std::mem::size_of::<u64>() as u64)
            .saturating_add(256);
        let Some(ids_charge) = ctx.try_charge_optional(ids_bytes) else {
            drop(base_charge);
            drop(pairs);
            drop(pairs_charge);
            return Ok(None);
        };
        let mut slots = vec![u32::MAX; cells];
        let mut ids = Vec::with_capacity(distinct);
        for (i, &(id, cell)) in pairs.iter().enumerate() {
            if i.is_multiple_of(1024) {
                ctx.check()?;
            }
            if ids.last() != Some(&id) {
                ids.push(id);
            }
            slots[cell as usize] = (ids.len() - 1) as u32;
        }
        drop(pairs);
        drop(pairs_charge);

        let threads = rayon::current_num_threads();
        let parallel = threads > 1 && ids.len() >= CURSOR_PAR_WIRE_MIN;
        let mut arenas: Vec<Vec<u8>>;
        let mut entries: Vec<CursorWireEntry>;
        let mut fallback: Vec<Term>;
        let mut charges: Vec<OwnedCharge>;

        if !parallel {
            match Self::decode_part(ctx, &ids, fmt)? {
                WirePartBuild::Declined => {
                    drop(ids);
                    drop(ids_charge);
                    drop(slots);
                    drop(base_charge);
                    return Ok(None);
                }
                WirePartBuild::Ready(part) => {
                    arenas = vec![part.arena];
                    entries = part.entries;
                    fallback = part.fallback;
                    charges = vec![base_charge, part.charge];
                }
            }
        } else {
            let chunk_size = ids
                .len()
                .div_ceil(threads)
                .clamp(CURSOR_PAR_WIRE_TASK, 2048);
            let tasks = ids.len().div_ceil(chunk_size);
            if tasks >= CursorWireEntry::FALLBACK as usize {
                drop(ids);
                drop(ids_charge);
                drop(slots);
                drop(base_charge);
                return Ok(None);
            }
            let part_results: Vec<Result<WirePartBuild>> = ids
                .par_chunks(chunk_size)
                .map(|part| Self::decode_part(ctx, part, fmt))
                .collect();
            let mut parts = Vec::with_capacity(tasks);
            let mut declined = false;
            for res in part_results {
                match res? {
                    WirePartBuild::Ready(p) => parts.push(p),
                    WirePartBuild::Declined => declined = true,
                }
            }
            if declined {
                drop(parts);
                drop(ids);
                drop(ids_charge);
                drop(slots);
                drop(base_charge);
                return Ok(None);
            }
            let total_fb: usize = parts.iter().map(|p| p.fallback.len()).sum();
            if total_fb > 0 {
                let fb_vec_bytes =
                    (total_fb as u64).saturating_mul(std::mem::size_of::<Term>() as u64);
                if !base_charge
                    .try_resize_optional(base_charge.bytes().saturating_add(fb_vec_bytes))
                {
                    drop(parts);
                    drop(ids);
                    drop(ids_charge);
                    drop(slots);
                    drop(base_charge);
                    return Ok(None);
                }
            }
            arenas = Vec::with_capacity(parts.len());
            entries = Vec::with_capacity(distinct);
            fallback = Vec::with_capacity(total_fb);
            charges = Vec::with_capacity(parts.len() + 1);
            charges.push(base_charge);
            for mut part in parts {
                let arena_idx = arenas.len() as u16;
                arenas.push(std::mem::take(&mut part.arena));
                let fb_base = fallback.len() as u32;
                if !part.fallback.is_empty() {
                    fallback.append(&mut part.fallback);
                }
                for entry in &mut part.entries {
                    if entry.arena == CursorWireEntry::FALLBACK {
                        entry.start += fb_base;
                    } else {
                        entry.arena = arena_idx;
                    }
                }
                entries.append(&mut part.entries);
                charges.push(part.charge);
            }
        }
        drop(ids);
        drop(ids_charge);
        let mut cache = Self {
            arenas,
            entries,
            fallback,
            slots,
            rendered: None,
            _charges: charges,
        };
        if let Some(bytes_per_row) = render {
            cache.rendered = cache.render(batch, fmt, bytes_per_row)?;
        }
        Ok(Some(cache))
    }

    /// The rows of `batch` rendered whole, from this cache's wire bytes.
    fn render(
        &self,
        batch: &QueryBatch,
        fmt: super::results::encode::WireFormat,
        bytes_per_row: usize,
    ) -> Result<Option<super::results::rendered::RenderedRows>> {
        use super::results::rendered::{Cell, RenderedRows};
        let len = batch.len();
        RenderedRows::try_new(
            &batch.inner.ctx,
            fmt,
            batch.variables(),
            len,
            bytes_per_row,
            |row, column| {
                let id = batch.id(row, column);
                if id.is_undef() {
                    Cell::Unbound
                } else if id.tag() == crate::id::Tag::Vocab {
                    match self.entries.get(self.slots[column * len + row] as usize) {
                        Some(entry) if entry.arena != CursorWireEntry::FALLBACK => {
                            let at = entry.start as usize;
                            Cell::Wire(
                                &self.arenas[entry.arena as usize][at..at + entry.len as usize],
                            )
                        }
                        _ => Cell::Other,
                    }
                } else if super::results::encode::is_inline_direct_id(id) {
                    Cell::Inline(id)
                } else {
                    Cell::Other
                }
            },
        )
    }
}

/// Pairs below which [`sort_pairs`] uses a comparison sort.
const RADIX_PAIRS_MIN: usize = 512;
/// Bits of the id that one pass of [`sort_pairs`] orders by.
const RADIX_BITS: u32 = 11;

/// Sort the `(id, cell)` pairs of a batch by id, the cells of one id in ascending order.
/// The pairs are pushed in ascending cell order, so a stable sort by id alone gives the
/// order of a sort of the pairs. That is an LSD radix sort over the significant bits of
/// the ids, [`RADIX_BITS`] at a time, which costs a few linear passes where the
/// comparison sort it replaces took about a fifth of a 4096-row batch's decoding. Its
/// scratch copy of the pairs is an optional reservation, and without it the pairs take
/// the comparison sort.
fn sort_pairs(ctx: &Ctx, pairs: &mut Vec<(u64, u32)>) {
    debug_assert!(pairs.windows(2).all(|w| w[0].1 < w[1].1));
    if pairs.len() < RADIX_PAIRS_MIN {
        pairs.sort_unstable();
        return;
    }
    let bytes = (pairs.len() as u64)
        .saturating_mul(std::mem::size_of::<(u64, u32)>() as u64)
        .saturating_add((1u64 << RADIX_BITS) * std::mem::size_of::<usize>() as u64);
    let Some(_scratch_charge) = ctx.try_charge_optional(bytes) else {
        pairs.sort_unstable();
        return;
    };
    let mut scratch: Vec<(u64, u32)> = Vec::new();
    if scratch.try_reserve_exact(pairs.len()).is_err() {
        pairs.sort_unstable();
        return;
    }
    scratch.resize(pairs.len(), (0, 0));
    let mut counts = vec![0usize; 1 << RADIX_BITS];
    let max = pairs.iter().map(|p| p.0).max().unwrap_or(0);
    let passes = (u64::BITS - max.leading_zeros()).div_ceil(RADIX_BITS);
    let mask = (1u64 << RADIX_BITS) - 1;
    for pass in 0..passes {
        let shift = pass * RADIX_BITS;
        counts.fill(0);
        for p in pairs.iter() {
            counts[((p.0 >> shift) & mask) as usize] += 1;
        }
        // a digit that every id shares orders nothing
        if counts.contains(&pairs.len()) {
            continue;
        }
        let mut sum = 0;
        for c in counts.iter_mut() {
            let n = *c;
            *c = sum;
            sum += n;
        }
        for &p in pairs.iter() {
            let digit = ((p.0 >> shift) & mask) as usize;
            scratch[counts[digit]] = p;
            counts[digit] += 1;
        }
        std::mem::swap(pairs, &mut scratch);
    }
}

pub(in crate::sparql) struct WireDecodedBatch<'a> {
    batch: &'a QueryBatch,
    cache: WireBatchCache,
}

impl<'a> WireDecodedBatch<'a> {
    pub(in crate::sparql) fn new(batch: &'a QueryBatch, cache: WireBatchCache) -> Self {
        Self { batch, cache }
    }

    pub(in crate::sparql) fn into_cache(self) -> WireBatchCache {
        self.cache
    }

    /// Row `row` rendered whole in the batch's wire format, when it was.
    #[cfg(test)]
    pub(in crate::sparql) fn rendered(&self, row: usize) -> Option<&[u8]> {
        self.cache.rendered.as_ref()?.row(row)
    }

    /// The batch's rows rendered whole, taken for the writer, which can drop them to give
    /// their memory back while the batch's wire bytes stay.
    pub(in crate::sparql) fn take_rendered(
        &mut self,
    ) -> Option<super::results::rendered::RenderedRows> {
        self.cache.rendered.take()
    }

    /// The bytes of a rendered row on average, when the batch's rows were rendered.
    fn bytes_per_row(&self) -> Option<usize> {
        let rendered = self.cache.rendered.as_ref()?;
        Some(rendered.bytes() / self.batch.len().max(1))
    }

    #[inline]
    pub(super) fn cell(&self, row: usize, column: usize) -> Option<WireCell<'_>> {
        let slot = self.cache.slots[column * self.batch.len() + row];
        let entry = *self.cache.entries.get(slot as usize)?;
        if entry.arena == CursorWireEntry::FALLBACK {
            self.cache
                .fallback
                .get(entry.start as usize)
                .map(WireCell::Term)
        } else {
            let arena = &self.cache.arenas[entry.arena as usize];
            let start = entry.start as usize;
            let end = start + entry.len as usize;
            Some(WireCell::Wire(&arena[start..end]))
        }
    }
}

/// The smallest step in which a decoded batch reserves memory for its terms.
const TERM_RESERVE: u64 = 64 << 10;
pub(in crate::sparql) struct DecodedBatch<'a> {
    batch: &'a QueryBatch,
    cache: TermCache,
}

/// The decoded base-vocabulary terms of one batch, each decoded once in key order, and
/// the term of each cell. It holds its reservation until it is dropped.
pub(in crate::sparql) struct TermCache {
    terms: Vec<Term>,
    slots: Vec<u32>,
    _charge: OwnedCharge,
}

impl TermCache {
    fn new(batch: &QueryBatch) -> Result<Self> {
        let ctx = &batch.inner.ctx;
        ctx.check()?;
        let cells = batch
            .len()
            .checked_mul(batch.width())
            .filter(|&n| n < u32::MAX as usize)
            .ok_or_else(|| Error::invalid("query batch has too many cells"))?;
        // Pairs, slots, unique IDs, term capacity and row adapters coexist during
        // construction. Reserve before allocating, including reconstruction.
        let mut held = (cells as u64).saturating_mul(128).saturating_add(1024);
        let mut charge = OwnedCharge::new(ctx, held)?;
        let mut pairs = Vec::with_capacity(cells);
        for column in 0..batch.width() {
            for row in 0..batch.len() {
                if row % 1024 == 0 {
                    ctx.check()?;
                }
                let id = batch.id(row, column);
                if id.tag() == crate::id::Tag::Vocab {
                    pairs.push((id.payload(), (column * batch.len() + row) as u32));
                }
            }
        }
        // A column read in index order is often already ascending, so the pairs are a
        // few sorted runs, which the run-detecting stable sort merges in near-linear
        // time. The pairs are distinct, so its order is that of an unstable sort.
        pairs.sort();
        ctx.check()?;
        let mut slots = vec![u32::MAX; cells];
        let mut ids = Vec::with_capacity(pairs.len());
        for (i, &(id, cell)) in pairs.iter().enumerate() {
            if i % 1024 == 0 {
                ctx.check()?;
            }
            if ids.last() != Some(&id) {
                ids.push(id);
            }
            slots[cell as usize] = (ids.len() - 1) as u32;
        }
        let mut terms = Vec::with_capacity(ids.len());
        let scratch = ctx.charge(0)?;
        let mut reserved = 0;
        // Terms are reserved ahead in chunks of at least TERM_RESERVE bytes. A cursor's
        // charge goes through the memory ledger, and one reservation per term cost a
        // large native JSON answer about 15% of its time. The reservation still comes
        // before each term's allocation and overstates the batch by under one chunk.
        // With under one chunk of budget left, a term reserves its exact size instead,
        // so the cache is declined only when its terms do not fit.
        let mut ahead = 0u64;
        ctx.snap.generation.vocab.get_sorted_checked(
            &ids,
            |need| {
                ctx.check()?;
                let bytes = (need as u64).saturating_mul(2);
                scratch.add(bytes.saturating_sub(reserved))?;
                reserved = bytes;
                Ok::<(), Error>(())
            },
            |_, key| {
                if terms.len() % 1024 == 0 {
                    ctx.check()?;
                }
                let bytes = (key.len() as u64).saturating_mul(8).saturating_add(128);
                if bytes > ahead {
                    let more = bytes.max(TERM_RESERVE);
                    match charge.resize(held.saturating_add(more)) {
                        Ok(()) => {
                            held = held.saturating_add(more);
                            ahead = ahead.saturating_add(more);
                        }
                        // A refused charge leaves the ledger unchanged, so this term can
                        // still reserve what the leftover of the last chunk lacks.
                        Err(Error::BudgetExceeded(b))
                            if b.kind == crate::error::BudgetKind::Memory && more > bytes =>
                        {
                            charge.resize(held.saturating_add(bytes - ahead))?;
                            held = held.saturating_add(bytes - ahead);
                            ahead = bytes;
                        }
                        Err(e) => return Err(e),
                    }
                }
                ahead -= bytes;
                terms.push(crate::id::key_to_term(key));
                Ok::<(), Error>(())
            },
        )?;
        Ok(Self {
            terms,
            slots,
            _charge: charge,
        })
    }
}

impl<'a> DecodedBatch<'a> {
    /// A batch with the terms that [`QueryBatch::term_cache`] built for it.
    pub(in crate::sparql) fn new(batch: &'a QueryBatch, cache: TermCache) -> Self {
        Self { batch, cache }
    }

    /// Recover the owned term cache so a paused batch can move to another thread.
    pub(in crate::sparql) fn into_cache(self) -> TermCache {
        self.cache
    }

    pub(super) fn cached(&self, row: usize, column: usize) -> Option<&Term> {
        self.cache
            .terms
            .get(self.cache.slots[column * self.batch.len() + row] as usize)
    }

    pub(super) fn term(&self, row: usize, column: usize) -> Result<Option<Cow<'_, Term>>> {
        match self.cached(row, column) {
            Some(term) => Ok(Some(Cow::Borrowed(term))),
            None => Ok(self.batch.reserved_term(row, column)?.map(Cow::Owned)),
        }
    }

    pub(super) fn cell_bytes(&self, row: usize, column: usize) -> Result<u64> {
        if self.cached(row, column).is_some() {
            Ok(0)
        } else {
            self.batch.cell_bytes(row, column)
        }
    }

    pub(super) fn row_bytes(&self, row: usize) -> Result<u64> {
        (0..self.batch.width()).try_fold(0u64, |total, col| {
            Ok(total.saturating_add(self.cell_bytes(row, col)?))
        })
    }
}

struct Buffer {
    table: Table,
    charge: OwnedCharge,
}

/// The rows of one batch an operator of `width` variables makes for a request of `want`:
/// within the cursor's row and byte caps, and leaving the query's memory headroom for
/// layouts and unary scratch. Allocation itself still checks.
fn batch_cap(ctx: &Ctx, options: &CursorOptions, want: usize, width: usize) -> usize {
    let row_bytes = width.max(1).saturating_mul(8);
    want.min(options.batch_rows)
        .min((options.batch_bytes / row_bytes).max(1))
        .min(ctx.rows_within_budget(width).max(1))
}

/// `cap`, or fewer rows for an operator that has produced `rows`: no more than the row
/// past the row budget, so that a refusal names the row that passed the budget, as an
/// eager operator's does, and not the end of a batch.
fn row_budget_cap(ctx: &Ctx, rows: usize, cap: usize) -> usize {
    cap.min(ctx.max_rows.saturating_sub(rows).saturating_add(1))
}

fn capacity_bytes(table: &Table) -> u64 {
    let columns = table
        .cols
        .iter()
        .map(|c| c.capacity() as u64 * 8)
        .sum::<u64>();
    columns
        .max(table.len as u64 * 8 * u64::from(table.width() == 0))
        .saturating_add(table.vars.capacity() as u64 * 4)
        .saturating_add(table.sorted.capacity() as u64 * 4)
        .saturating_add(table.cols.capacity() as u64 * 24)
        .saturating_add(128)
}

fn capacity_bytes_checked(ctx: &Ctx, table: &Table) -> Result<u64> {
    let mut columns = 0u64;
    for (chunk_idx, chunk) in table.cols.chunks(4096).enumerate() {
        if chunk_idx > 0 {
            ctx.check()?;
        }
        for c in chunk {
            columns = columns.saturating_add(c.capacity() as u64 * 8);
        }
    }
    Ok(columns
        .max(table.len as u64 * 8 * u64::from(table.width() == 0))
        .saturating_add(table.vars.capacity() as u64 * 4)
        .saturating_add(table.sorted.capacity() as u64 * 4)
        .saturating_add(table.cols.capacity() as u64 * 24)
        .saturating_add(128))
}

/// Materialize the native view reader for eager execution. Rebuilds therefore
/// spend the same request work budget in both execution modes.
pub(super) fn eager_view(
    ctx: &Arc<Ctx>,
    node: &Node,
    held: &super::ctx::Charge<'_>,
) -> Result<Table> {
    let options = CursorOptions {
        batch_rows: 256,
        ..Default::default()
    };
    let mut view = view::View::new(node.clone());
    let mut table = Table::new(node.vars.clone());
    held.resize(capacity_bytes(&table))?;
    while let Some(batch) = view.next(ctx, &options, options.batch_rows)? {
        let rows = table.len.saturating_add(batch.table.len);
        ctx.check_rows(rows)?;
        let old = capacity_bytes(&table);
        let growth = table
            .cols
            .iter()
            .map(|col| {
                let next = sparkles_budget::sizes::vec_grown(
                    col.capacity(),
                    col.len(),
                    batch.table.len,
                    8,
                );
                if next > col.capacity() {
                    next as u64 * 8
                } else {
                    0
                }
            })
            .sum::<u64>();
        let empty_width = if table.width() == 0 {
            rows as u64 * 8
        } else {
            0
        };
        held.resize(old.saturating_add(growth).saturating_add(empty_width))?;
        table.append(batch.table);
        held.resize(capacity_bytes(&table))?;
    }
    Ok(table)
}

impl Buffer {
    fn new(ctx: &Arc<Ctx>, vars: &[VarId], rows: usize) -> Result<Self> {
        let bytes = super::ctx::table_bytes(rows, vars.len())
            .saturating_add(vars.len() as u64 * 40)
            .saturating_add(128);
        let mut charge = OwnedCharge::new(ctx, bytes)?;
        let mut cols = Vec::with_capacity(vars.len());
        let mut col_bytes = 0u64;
        for (chunk_idx, chunk) in vars.chunks(4096).enumerate() {
            if chunk_idx > 0 {
                ctx.check()?;
            }
            for _ in chunk {
                let mut col = Vec::new();
                if rows > 0 {
                    col.reserve_exact(rows);
                    col_bytes = col_bytes.saturating_add(col.capacity() as u64 * 8);
                }
                cols.push(col);
            }
        }
        let table = Table {
            vars: vars.to_vec(),
            cols,
            len: 0,
            sorted: Vec::new(),
        };
        let exact = col_bytes
            .saturating_add(table.vars.capacity() as u64 * 4)
            .saturating_add(table.sorted.capacity() as u64 * 4)
            .saturating_add(table.cols.capacity() as u64 * 24)
            .saturating_add(128);
        charge.resize(exact)?;
        Ok(Self { table, charge })
    }

    fn reconcile(&mut self) -> Result<()> {
        self.charge.resize(capacity_bytes(&self.table))
    }

    fn reconcile_checked(&mut self, ctx: &Ctx) -> Result<()> {
        self.charge
            .resize(capacity_bytes_checked(ctx, &self.table)?)
    }

    fn set_order(&mut self, order: &[VarId]) -> Result<()> {
        if order.len() > self.table.sorted.capacity() {
            // The old backing remains live while the replacement is cloned.
            self.charge
                .resize(capacity_bytes(&self.table).saturating_add(order.len() as u64 * 4))?;
            self.table.sorted = order.to_vec();
            self.reconcile()?;
        } else {
            self.table.sorted.clear();
            self.table.sorted.extend_from_slice(order);
        }
        Ok(())
    }

    fn project(&mut self, vars: &[VarId]) -> Result<()> {
        if self.table.vars == vars {
            let sorted = self
                .table
                .sorted
                .iter()
                .take_while(|v| vars.contains(v))
                .count();
            self.table.sorted.truncate(sorted);
            return Ok(());
        }
        // Missing columns allocate UNDEF; preserve the input capacity while doing so.
        let extra = vars
            .iter()
            .filter(|v| self.table.col_of(**v).is_none())
            .count();
        self.charge.resize(
            capacity_bytes(&self.table)
                .saturating_add(self.table.len as u64 * extra as u64 * 8)
                .saturating_add(vars.len() as u64 * 40),
        )?;
        self.table = std::mem::take(&mut self.table).project(vars);
        self.reconcile()
    }

    fn slice_in_place(&mut self, offset: usize, rows: usize) -> Result<()> {
        let start = offset.min(self.table.len);
        let len = rows.min(self.table.len - start);
        for col in &mut self.table.cols {
            col.copy_within(start..start + len, 0);
            col.truncate(len);
        }
        self.table.len = len;
        self.reconcile()
    }
}

/// Sequential, snapshot-owning SELECT execution. Dropping/closing it releases
/// production state without setting a caller's shared cancellation flag.
pub struct QueryCursor {
    ctx: Arc<Ctx>,
    root: Option<Operator>,
    plan: CursorPlan,
    variables: Arc<Variables>,
    bound: Vec<(VarId, Id)>,
    options: CursorOptions,
    status: CursorStatus,
    failure: Option<String>,
    emitted: u64,
    started: Instant,
    ended: Option<Instant>,
    timing: Timing,
    depth: usize,
    shared: bool,
    /// The copy of the root's batches for the result cache, until the cursor completes.
    fill: Option<Box<cached::Fill>>,
    /// The result a cache hit serves, charged until the cursor ends.
    _cached: Option<OwnedCharge>,
    _plan_charge: OwnedCharge,
}

/// Open an opt-in SELECT cursor. Parse/plan errors and strict fallback rejection
/// occur before any operator produces results.
pub fn select_cursor(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
) -> Result<QueryCursor> {
    open_pattern_cursor(snapshot, query, options, cursor, Some(QueryKind::Select))
        .map(|(c, _, _)| c)
}

/// Open a checked SELECT over a genuine Store-minted physical source. Origin,
/// original current policy, original grant and controls are checked before
/// parsing. The selected source remains retained through cursor/batch ownership.
/// Legacy Snapshot-only preparations cannot satisfy this strict entry point.
/// This does not close legacy parser/result/native ownership outside this route.
pub fn select_source_cursor(
    source: crate::store::BoundReadSource,
    store: &crate::store::Store,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
) -> Result<QueryCursor> {
    source.validate_strict_use(store, options)?;
    let snapshot = source.query_input().0.clone();
    open_pattern_cursor_input(
        snapshot,
        query,
        options,
        cursor,
        Some(QueryKind::Select),
        Some(source),
        None,
    )
    .map(|(cursor, _, _)| cursor)
}

fn open_pattern_cursor(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    expected: Option<QueryKind>,
) -> Result<(QueryCursor, Option<graph::Spec>, QueryKind)> {
    open_pattern_cursor_input(snapshot, query, options, cursor, expected, None, None)
}

/// A SELECT cursor for an in-process SERVICE call, whose memory counts against its
/// caller's query from its first charge as well as against its own limit.
pub(super) fn call_cursor(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    parent: sparkles_budget::ParentHandle,
) -> Result<QueryCursor> {
    open_pattern_cursor_input(
        snapshot,
        query,
        options,
        cursor,
        Some(QueryKind::Select),
        None,
        Some(parent),
    )
    .map(|(cursor, _, _)| cursor)
}

/// Open a view's saved parsed query with caller-owned accounting and controls.
fn call_parsed_cursor(
    snapshot: Arc<Snapshot>,
    parsed: &spargebra::Query,
    options: &QueryOptions,
    cursor: &CursorOptions,
    parent: sparkles_budget::ParentHandle,
    inherited: &super::ViewExecution,
) -> Result<(QueryCursor, Option<graph::Spec>)> {
    let (snapshot, source, parent) = if let Some(access) = &options.graphs {
        let preparation = crate::access::Preparation::for_view_rebuild(
            options,
            parent,
            inherited.preparation.as_ref(),
        )?;
        let snapshot = super::with_union_default(snapshot, options);
        let view = access.prepare_view_rebuild(&snapshot, &preparation)?;
        let source = view.read_source();
        (source.query_input().0.clone(), Some(source), None)
    } else {
        (snapshot, None, Some(parent))
    };
    open_parsed_cursor_input(
        snapshot,
        parsed,
        "",
        options,
        cursor,
        None,
        source,
        parent,
        Instant::now(),
        0.0,
        None,
        Some(inherited),
    )
    .map(|(cursor, graph, _)| (cursor, graph))
}

fn open_pattern_cursor_input(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    expected: Option<QueryKind>,
    source: Option<crate::store::BoundReadSource>,
    parent: Option<sparkles_budget::ParentHandle>,
) -> Result<(QueryCursor, Option<graph::Spec>, QueryKind)> {
    if cursor.batch_rows == 0 || cursor.batch_bytes == 0 {
        return Err(Error::invalid(
            "cursor batch rows and bytes must be positive",
        ));
    }
    let started = Instant::now();
    // A cursor can be opened on a smaller application thread than the eager
    // executor's usual worker. Protect parsing and destruction of its algebra,
    // not just planning/pulling. The parser still applies its own nesting limits.
    let parser_depth = spargebra::nesting::measure(query)
        .depth
        .min(depth::MAX_ALGEBRA_DEPTH);
    depth::with_stack(parser_depth, || {
        let (parsed, unlisted) = super::parse_query_for(query, options)?;
        let options: &QueryOptions = &unlisted;
        let parse_ms = started.elapsed().as_secs_f64() * 1000.0;
        open_parsed_cursor_input(
            snapshot, &parsed, query, options, cursor, expected, source, parent, started, parse_ms,
            None, None,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn open_parsed_cursor_input(
    snapshot: Arc<Snapshot>,
    parsed: &spargebra::Query,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    expected: Option<QueryKind>,
    source: Option<crate::store::BoundReadSource>,
    parent: Option<sparkles_budget::ParentHandle>,
    started: Instant,
    parse_ms: f64,
    known_depth: Option<usize>,
    inherited: Option<&super::ViewExecution>,
) -> Result<(QueryCursor, Option<graph::Spec>, QueryKind)> {
    let kind = match parsed {
        spargebra::Query::Select { .. } => QueryKind::Select,
        spargebra::Query::Ask { .. } => QueryKind::Ask,
        spargebra::Query::Construct { .. } => QueryKind::Construct,
        spargebra::Query::Describe { .. } => QueryKind::Describe,
    };
    if expected.is_some_and(|expected| {
        kind != expected && !(expected == QueryKind::Construct && kind == QueryKind::Describe)
    }) {
        return Err(Error::Unsupported(format!(
            "a {expected:?} cursor requires a {expected:?} query"
        )));
    }
    let levels = match known_depth {
        Some(levels) => levels,
        None => depth::check_query(parsed)?,
    };
    depth::with_stack(levels, || {
        let planning = Instant::now();
        // The public strict boundary validated the original invocation Arc.
        // Pass only its retained already-bound policy internally; guards
        // must not be rebound against the masked physical snapshot.
        // This owner is declared before the policy alias, so on a setup
        // refusal the alias drops before the last source returns its credit.
        let _retained = source.clone();
        let bound_policy = source
            .as_ref()
            .and_then(|source| source.query_input().1)
            .cloned();
        let prepared = super::prepare_query_input_policy(
            snapshot,
            parsed,
            options,
            Some(started),
            None,
            source,
            bound_policy.as_ref(),
            parent,
            None,
            inherited,
        )?;
        let plan_ms = planning.elapsed().as_secs_f64() * 1000.0;
        let levels = levels.max(prepared.plan_depth);
        from_prepared(
            prepared, parsed, query, options, cursor, started, parse_ms, plan_ms, levels, kind,
        )
    })
}

/// Build execution state from the same prepared semantic query.
#[allow(clippy::too_many_arguments)]
fn from_prepared(
    prepared: super::PreparedQuery,
    parsed: &spargebra::Query,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    started: Instant,
    parse_ms: f64,
    plan_ms: f64,
    levels: usize,
    kind: QueryKind,
) -> Result<(QueryCursor, Option<graph::Spec>, QueryKind)> {
    let ctx = prepared.ctx;
    // The plan holds the terms and tables the text names, which `plan_bytes` counts. What
    // an open cursor keeps of the text itself, such as a graph template or the names of
    // its variables, is at most the text, so a long literal is not charged many times
    // over and a LIMIT over it answers within the budget it does eagerly.
    let bytes = plan_bytes(&prepared.node).saturating_add(query.len() as u64);
    let charge = OwnedCharge::new(&ctx, bytes)?;
    let variables = Variables::new(&ctx, &prepared.pattern, &prepared.node.vars, query)?;
    let spec = graph::Spec::from_parsed(parsed, options)?;
    if cursor.fallback == FallbackPolicy::RejectMaterialization {
        ctx.strict_cursor
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let (root, plan, fill, cached) =
        match cached::open(&ctx, &prepared.node, !prepared.bound.is_empty())? {
            cached::Lookup::Hit(table, charge) => {
                // the cached rows, under the plan they were computed from
                let plan = cached_plan(&ctx, &prepared.node);
                let rows = table.len;
                let node = Node::leaf(
                    Kind::Values(table),
                    prepared.node.vars.clone(),
                    rows as f64,
                    "the result cache".into(),
                );
                drop(prepared.node);
                let mut root = Operator::build_for(&ctx, node, cursor.fallback, false)?;
                // The lookup checked the rows against the output limit, and they count as
                // produced once, as an eager hit's do, not as an operator's rows.
                ctx.produced(rows)?;
                root.count_pairs = Some(false);
                (root, plan, None, Some(charge))
            }
            lookup => {
                let root = Operator::build_for(&ctx, prepared.node, cursor.fallback, false)?;
                let plan = root.describe_with_graph_branches(&ctx)?;
                let fill = match lookup {
                    cached::Lookup::Fill(fill) => Some(fill),
                    _ => None,
                };
                (root, plan, fill, None)
            }
        };
    ctx.check()?;
    let shared = kind == QueryKind::Select && prepared.bound.is_empty();
    Ok((
        QueryCursor {
            ctx,
            root: Some(root),
            plan,
            variables,
            bound: prepared.bound,
            options: cursor.clone(),
            status: CursorStatus::Open,
            failure: None,
            emitted: 0,
            started,
            ended: None,
            timing: Timing {
                parse_ms,
                plan_ms,
                ..Default::default()
            },
            depth: levels,
            shared,
            fill,
            _cached: cached,
            _plan_charge: charge,
        },
        spec,
        kind,
    ))
}

/// The plan of a cursor that the result cache answers: the plan the result was computed
/// from, marked cached at its root, with the operators below it never run, as an eager
/// plan shows a cache hit.
fn cached_plan(ctx: &Ctx, node: &Node) -> CursorPlan {
    const WHY: &str = "the result of a parent was read from the result cache";
    fn skipped(mut operator: PlanInfo) -> CursorPlan {
        let children = std::mem::take(&mut operator.children);
        CursorPlan {
            operator,
            materializes: false,
            full_input_before_output: false,
            growing_state: false,
            complete: true,
            reason: None,
            children: children.into_iter().map(skipped).collect(),
        }
    }
    let mut operator = exec::describe(ctx, node);
    if ctx.should_redact_plan() {
        operator.redact();
    }
    operator.cached = true;
    let children = std::mem::take(&mut operator.children);
    CursorPlan {
        operator,
        materializes: false,
        full_input_before_output: false,
        growing_state: false,
        complete: false,
        reason: None,
        children: children.into_iter().map(|c| skipped(c.skip(WHY))).collect(),
    }
}

pub fn ask_streaming(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
) -> Result<QueryResult> {
    let (cursor, _, _) =
        open_pattern_cursor(snapshot, query, options, cursor, Some(QueryKind::Ask))?;
    finish_ask(cursor)
}

fn finish_ask(mut cursor: QueryCursor) -> Result<QueryResult> {
    let boolean = cursor.next_batch()?.is_some_and(|batch| !batch.is_empty());
    finish_ask_result(cursor, boolean)
}

fn finish_ask_with_plan(
    mut cursor: QueryCursor,
) -> std::result::Result<QueryResult, Box<super::Failed>> {
    let boolean = match cursor.next_batch() {
        Ok(batch) => batch.is_some_and(|batch| !batch.is_empty()),
        Err(error) => {
            fn incomplete(plan: &mut CursorPlan) {
                if !plan.complete && plan.operator.fidelity().skipped.is_none() {
                    plan.operator.fidelity_mut().incomplete = true;
                }
                plan.children.iter_mut().for_each(incomplete);
            }
            let plan = depth::with_stack(cursor.depth, || {
                incomplete(&mut cursor.plan);
                cursor.take_plan_info().ok()
            });
            return Err(Box::new(super::Failed { error, plan }));
        }
    };
    finish_ask_result(cursor, boolean).map_err(Into::into)
}

fn finish_ask_result(mut cursor: QueryCursor, boolean: bool) -> Result<QueryResult> {
    cursor.close();
    let stats = cursor.stats();
    let plan = depth::with_stack(cursor.depth, || cursor.take_plan_info())?;
    super::ResultParts {
        kind: QueryKind::Ask,
        variables: None,
        table: Table::default(),
        boolean,
        triples: Vec::new(),
        quads: Vec::new(),
        plan,
        timing: stats.timing,
        mem_peak_bytes: stats.mem_peak_bytes,
        rows_produced: stats.rows_produced,
        describe_truncated: false,
        ctx: cursor.ctx.clone(),
        _table_credit: None,
        _graph_credit: None,
    }
    .freeze()
}

/// A collected result with depth-protected metadata and destruction.
pub struct MaterializedResult {
    result: Option<QueryResult>,
    depth: usize,
}
impl MaterializedResult {
    pub fn value(&self) -> bool {
        self.result().boolean
    }
    pub fn result(&self) -> &QueryResult {
        self.result.as_ref().expect("live materialized result")
    }
    pub fn plan_json(&self) -> Result<String> {
        depth::with_stack(self.depth, || {
            serde_json::to_string(&self.result().inner.plan)
                .map_err(|e| Error::invalid(e.to_string()))
        })
    }
    /// The result itself, as the eager query APIs return it. Its plan is then dropped
    /// by its new owner, as theirs is.
    pub fn into_result(mut self) -> QueryResult {
        self.result.take().expect("live materialized result")
    }
}
impl Drop for MaterializedResult {
    fn drop(&mut self) {
        depth::with_stack(self.depth, || drop(self.result.take()));
    }
}

/// The completed boolean query result.
pub type AskResult = MaterializedResult;

/// How a query runs. [`ExecutionMode::Auto`] is the default: it streams the plans that
/// measured faster as cursors and runs every other plan eagerly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionMode {
    Eager,
    Streaming,
    /// Use pull execution for immutable scans of an estimated thousand rows or more,
    /// groupings of large inputs, and plans that would outgrow memory when they may
    /// spill. Run other plans eagerly.
    #[default]
    Auto,
}

/// The estimated rows from which automatic execution streams a plain scan. A cursor
/// writes a scan's results faster than eager execution from about a hundred rows on, at
/// one Rayon thread and at twelve, and costs a query of fewer rows a microsecond or two.
pub(super) const AUTO_SCAN_ROWS: f64 = 1_000.0;

/// Production-allocator admission of plans over an immutable snapshot. Automatic
/// execution streams plain scans from [`AUTO_SCAN_ROWS`] estimated rows, groupings from
/// [`AUTO_GROUP_ROWS`] estimated input rows, and any plan of cursor operators that it
/// expects to outgrow half its memory budget when the query may spill. Other plans run
/// eagerly.
///
/// An OPTIONAL count ran eagerly from 2026-10-17 because the cursor's branching merge
/// count took up to 1.23 times as long as eager execution on AMD hosts. The cursor's
/// count is now branch-free and measured 0.79 to 0.88 times eager execution's time at
/// 1.05M and 10.5M, so it streams as a grouping again. It holds 2.2 MB where eager
/// execution holds 19.8 MB at 10.5M.
#[cfg(test)]
pub(super) fn auto_streaming(
    ctx: &Ctx,
    node: &Node,
    kind: QueryKind,
    options: &CursorOptions,
) -> Result<bool> {
    Ok(auto_streaming_lease(ctx, node, None, "", kind, options)?.0)
}

pub(super) fn auto_streaming_lease(
    ctx: &Ctx,
    node: &Node,
    pattern: Option<&spargebra::algebra::GraphPattern>,
    query: &str,
    kind: QueryKind,
    options: &CursorOptions,
) -> Result<(bool, Option<super::query_memory::QueryMemoryLease>)> {
    fn scan(ctx: &Ctx, node: &Node) -> bool {
        match &node.kind {
            Kind::Scan(spec) => {
                !spec.dedup
                    && spec.eqs.is_empty()
                    && (matches!(spec.graph, super::plan::GraphFilter::All)
                        || spec
                            .prefix
                            .get(spec.graph_col)
                            .is_some_and(|g| spec.graph.accepts(*g))
                        || (ctx.snap.generation.stats.graphs.len() == 1
                            && spec.graph.accepts(ctx.snap.generation.stats.graphs[0].0)))
            }
            Kind::Project(_) | Kind::Slice { offset: 0, .. } if node.children.len() == 1 => {
                scan(ctx, &node.children[0])
            }
            _ => false,
        }
    }
    ctx.check()?;
    // ASK pulls one row unless the planner runs its input whole (item 827).
    if kind == QueryKind::Ask {
        // Cursor construction plans and validates EXISTS in operator order, under
        // the opening charges. Auto can still fall back before pulling its first row.
        let fits =
            !super::demand::whole_slice(node) && cursor_open_fits(ctx, node, pattern, query)?;
        return Ok((fits, None));
    }
    // A SELECT expected to exceed the row budgets stays eager so the error precedes output.
    if node.est > ctx.max_rows as f64 || node.est > ctx.max_rows_produced as f64 {
        return Ok((false, None));
    }
    let admission = ctx.charge(0)?;
    struct ClearOnDrop<'a> {
        node: &'a Node,
        keep: bool,
    }
    impl Drop for ClearOnDrop<'_> {
        fn drop(&mut self) {
            if !self.keep {
                super::exists::clear_cached_plans(self.node);
            }
        }
    }
    // Declared after `admission` so on eager fallback, error, or unwind, cached plans
    // and structural metadata drop before `admission` releases its reservation.
    let mut clear_guard = ClearOnDrop { node, keep: false };
    let admitted = if spill_admitted(ctx, node, kind, Some(&admission))?
        || memory_admitted(ctx, node, pattern, query, kind, options, Some(&admission))?
    {
        cursor_open_fits(ctx, node, pattern, query)?
    } else {
        let scanned = node.est.is_finite() && node.est >= AUTO_SCAN_ROWS && scan(ctx, node);
        if !(scanned || grouped(ctx, node, Some(&admission))?) {
            false
        } else if kind == QueryKind::Select
            && ctx.snap.delta.is_empty()
            && batches_admitted(options)
        {
            match cursor_open_bytes(ctx, node, pattern, query) {
                Ok((open_retained, open_peak)) => {
                    let pull_peak =
                        open_retained.saturating_add(cursor_headroom(ctx, node, options, true));
                    let peak = open_peak.max(pull_peak);
                    peak < u64::MAX && admission_room_bytes(ctx) >= peak
                }
                Err(Error::BudgetExceeded(_)) => false,
                Err(error) => return Err(error),
            }
        } else {
            false
        }
    };
    if !admitted {
        return Ok((false, None));
    }
    let lease = if admission.bytes() > 0 {
        Some(admission.output_lease(admission.bytes())?)
    } else {
        None
    };
    clear_guard.keep = true;
    Ok((true, lease))
}

fn cursor_open_fits(
    ctx: &Ctx,
    node: &Node,
    pattern: Option<&spargebra::algebra::GraphPattern>,
    query: &str,
) -> Result<bool> {
    match cursor_open_bytes(ctx, node, pattern, query) {
        Ok((_, open_peak)) => Ok(open_peak <= admission_room_bytes(ctx)),
        Err(Error::BudgetExceeded(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether the cursor's batches are large enough for automatic admission to pay off.
fn batches_admitted(options: &CursorOptions) -> bool {
    options.batch_rows >= 4096 && options.batch_bytes >= 4096 * 32
}

/// The memory a cursor over `node` needs besides the state its operators keep: one
/// batch of output and the query's variables, and with `shared_block` the charge of the
/// decoded index block whose rows the root hands out without copying them. A scan
/// inside the plan charges no block, which the block cache keeps between its reads
/// (roadmap item 1039), and the root copies rows when the block's charge does not fit.
/// Automatic admission counts the block, and the eager memory retry does not (see
/// [`cursor_fits`]).
fn cursor_headroom(ctx: &Ctx, node: &Node, options: &CursorOptions, shared_block: bool) -> u64 {
    let cap = options
        .batch_rows
        .min(options.batch_bytes / node.vars.len().max(1).saturating_mul(8));
    fn width(node: &Node) -> usize {
        node.children
            .iter()
            .map(width)
            .fold(node.vars.len(), usize::max)
    }
    // A projection can be narrower than its scan. Admission must leave room for the
    // scan's input batches as well as the result.
    let row_bytes = (width(node) as u64).saturating_mul(8).saturating_add(16);
    let block = if shared_block {
        crate::index::BLOCK_ROWS as u64 * 32 + 512
    } else {
        0
    };
    block
        .saturating_add((cap as u64).saturating_mul(row_bytes))
        .saturating_add((ctx.nvars() as u64).saturating_mul(16))
        .saturating_add(4096)
}

/// The estimated input rows from which automatic execution streams a grouping. The
/// cursor's column-wise aggregation measured 0.50 to 0.91 times eager execution's time
/// on every grouped query of the screen, from 30,000 input rows at 1.05M quads to 10M
/// at 10.5M, at one Rayon thread and at eight, on the AMD EPYC hosts of the Namespace
/// screens. Below the threshold the cursor's fixed cost of a few microseconds is not
/// repaid.
pub(super) const AUTO_GROUP_ROWS: f64 = 20_000.0;

/// Whether `node`, under the operators that finish a grouped query, is a grouping that
/// the cursor aggregates column-wise over an estimated [`AUTO_GROUP_ROWS`] input rows
/// or more, with a cursor implementation for every operator. This covers counts over
/// OPTIONAL and MINUS, which the cursor now joins and counts with branch-free kernels.
fn grouped(ctx: &Ctx, node: &Node, admission: Option<&super::ctx::Charge<'_>>) -> Result<bool> {
    let mut group = node;
    while matches!(
        group.kind,
        Kind::Project(_)
            | Kind::Slice { .. }
            | Kind::Extend(..)
            | Kind::Filter(_)
            | Kind::OrderBy { .. }
    ) && group.children.len() == 1
    {
        group = &group.children[0];
    }
    let rows = match &group.kind {
        Kind::Group { .. } if group::eligible(ctx, group) => group.children[0].est,
        Kind::GroupCountScan { .. } => group.est,
        _ => return Ok(false),
    };
    Ok(rows.is_finite()
        && rows >= AUTO_GROUP_ROWS
        && streams_natively_with_admission(ctx, node, admission)?)
}

/// Whether automatic execution runs `node` as a cursor because eager execution is
/// expected to outgrow the memory budget (X08 §6.8). The query must have somewhere to
/// spill, read an immutable snapshot, and have a cursor implementation for every
/// operator, and the largest operator output the plan estimates must exceed half of
/// the memory left.
fn spill_admitted(
    ctx: &Ctx,
    node: &Node,
    kind: QueryKind,
    admission: Option<&super::ctx::Charge<'_>>,
) -> Result<bool> {
    if kind != QueryKind::Select || ctx.spill.is_none() || !ctx.snap.delta.is_empty() {
        return Ok(false);
    }
    let bytes = largest_output_bytes(node);
    if !bytes.is_finite() || bytes * 2.0 <= admission_room(ctx) {
        return Ok(false);
    }
    streams_natively_with_admission(ctx, node, admission)
}

/// Whether automatic execution runs `node` as a cursor because eager execution is
/// expected to outgrow the memory it may use, while the state the cursor keeps is
/// expected to fit with room to spare, so that the cursor needs no spill (roadmap item
/// 96). A `FILTER NOT EXISTS` over a Cartesian product under a grouping is the measured
/// case: eager execution holds the whole product, and the cursor holds the product's
/// smaller input, the key set of the NOT EXISTS and one row per group.
fn memory_admitted(
    ctx: &Ctx,
    node: &Node,
    pattern: Option<&spargebra::algebra::GraphPattern>,
    query: &str,
    kind: QueryKind,
    options: &CursorOptions,
    admission: Option<&super::ctx::Charge<'_>>,
) -> Result<bool> {
    let eager = largest_output_bytes(node);
    if !eager.is_finite() || eager * 2.0 <= admission_room(ctx) {
        return Ok(false);
    }
    cursor_fits(ctx, node, pattern, query, kind, options, true, admission)
}

/// Whether a cursor over `node` can run without spill: the query is a SELECT over an
/// immutable snapshot, every operator streams natively, and both its opening phase
/// (plan/query/variable credit plus transient validation clones) and its pull phase
/// (retained open charges plus operator state and batch headroom) fit the query's budget.
/// Automatic admission asks this when eager execution is expected not to fit, and the
/// eager memory retry asks it when eager execution has failed, so both send the plans
/// that fit to a cursor without spill (roadmap items 91 and 96). Admission counts the
/// decoded block of uncopied batches in the headroom (`shared_block`), as it did when
/// every scan charged one, so that it keeps eager the plans it kept eager. The retry
/// does not, since a scan charges no block (roadmap item 1039) and the cursor copies
/// rows when a block's charge does not fit, and its alternative is the eager failure.
#[allow(clippy::too_many_arguments)]
fn cursor_fits(
    ctx: &Ctx,
    node: &Node,
    pattern: Option<&spargebra::algebra::GraphPattern>,
    query: &str,
    kind: QueryKind,
    options: &CursorOptions,
    shared_block: bool,
    admission: Option<&super::ctx::Charge<'_>>,
) -> Result<bool> {
    if kind != QueryKind::Select
        || !ctx.snap.delta.is_empty()
        || !batches_admitted(options)
        || !streams_natively_with_admission(ctx, node, admission)?
    {
        return Ok(false);
    }
    let state = cursor_state_bytes(ctx, node, admission)?;
    let headroom = cursor_headroom(ctx, node, options, shared_block) as f64;
    let (open_retained, open_peak) = match cursor_open_bytes(ctx, node, pattern, query) {
        Ok(bytes) => bytes,
        Err(Error::BudgetExceeded(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let room_bytes = admission_room_bytes(ctx);
    Ok(open_peak <= room_bytes
        && state.is_finite()
        && (open_retained as f64) + state * 2.0 + headroom <= room_bytes as f64)
}

/// Fixed and peak opening memory charges that [`from_prepared`] acquires before any
/// cursor batch is pulled:
/// - `retained`: `plan_bytes(node) + query.len() + Variables` credit, held for both the
///   opening and pull phases.
/// - `open_peak`: `retained + max(star_workspace, validation_clone_peak(node))`, the
///   peak during `Variables::new` and `Operator::build_for` (transient validation clones
///   drop before pulling begins).
fn cursor_open_bytes(
    ctx: &Ctx,
    node: &Node,
    pattern: Option<&spargebra::algebra::GraphPattern>,
    query: &str,
) -> Result<(u64, u64)> {
    let plan = plan_bytes(node).saturating_add(query.len() as u64);
    let (var_retained, var_workspace) = Variables::estimate_bytes(ctx, pattern, &node.vars, query)?;
    let retained = plan.saturating_add(var_retained);
    let transient = var_workspace.max(validation_clone_peak(node));
    Ok((retained, retained.saturating_add(transient)))
}

/// The memory automatic admission compares a plan's estimates with: what the query's
/// own budget leaves, and never more than the query memory pool capacity minus this
/// query's own live bytes. It does not depend on how much of the pool other queries hold
/// at the moment, so the same query gets the same plan under load.
fn admission_room_bytes(ctx: &Ctx) -> u64 {
    let own = ctx.memory_remaining();
    match ctx.grant() {
        Some(grant) => own.min(grant.pool().capacity().saturating_sub(ctx.live_bytes())),
        None => own,
    }
}

fn admission_room(ctx: &Ctx) -> f64 {
    admission_room_bytes(ctx) as f64
}

/// The bytes the query-local vocabulary is assumed to keep for each term an expression
/// generates: the term's key, its entry in the vocabulary's map and its slot.
const GENERATED_TERM_BYTES: f64 = 128.0;

/// The estimated bytes of the state a cursor over `node` keeps at once: the build
/// side of each join with its hash index, the groups of each grouping with their
/// aggregates, the rows of each DISTINCT and full sort, the rows each top-k keeps, the
/// key set of each EXISTS it answers from one, and the terms each BIND generates, which
/// the query-local vocabulary keeps until the query ends. The cursor streams the rest.
/// Operators the estimate does not know count their whole output, and state whose size
/// does not follow from the row estimates, such as the text of a GROUP_CONCAT, makes the
/// estimate infinite so that the plan is not admitted on it.
fn cursor_state_bytes(
    ctx: &Ctx,
    node: &Node,
    admission: Option<&super::ctx::Charge<'_>>,
) -> Result<f64> {
    ctx.check()?;
    let width = |n: &Node| (n.vars.len().max(1) * 8) as f64;
    // rows kept in a growing vector, which may hold twice their bytes while it grows
    let rows = |n: &Node, est: f64| est.max(0.0) * width(n) * 2.0;
    // rows found through a hash table, which coexists with its old buckets while it
    // grows, as the cursor's own charges count it
    let hashed = |n: &Node, est: f64| {
        let est = est.max(0.0);
        let entries = est.min(usize::MAX as f64) as usize;
        rows(n, est) + binary::map_bytes(entries, 16) as f64 * 1.5 + est * 12.0 + 1024.0
    };
    let own = match &node.kind {
        _ if binary::eligible(node) => {
            let probe = &node.children[binary::probe_side(node)];
            let build = &node.children[1 - binary::probe_side(node)];
            // a join with no shared variable has no key, so it builds no hash index,
            // except a keyed OPTIONAL, which indexes its equality column
            if build.vars.iter().any(|v| probe.vars.contains(v))
                || matches!(
                    node.kind,
                    Kind::KeyedLeftJoin { .. }
                        | Kind::KeyedJoin { .. }
                        | Kind::RangeLeftJoin { .. }
                        | Kind::RangeJoin { .. }
                )
            {
                hashed(build, build.est)
            } else {
                rows(build, build.est)
            }
        }
        Kind::Group { aggs, .. } => {
            let input = node.children.first().map_or(0.0, |c| c.est.max(0.0));
            let mut bytes = hashed(node, node.est) + node.est.max(0.0) * aggs.len() as f64 * 64.0;
            for (_, agg) in aggs {
                if matches!(
                    agg.func,
                    spargebra::algebra::AggregateFunction::GroupConcat { .. }
                ) {
                    return Ok(f64::INFINITY);
                }
                // a DISTINCT aggregate keeps every distinct input row of its group
                if agg.distinct {
                    bytes += node.children.first().map_or(0.0, |c| hashed(c, input));
                }
            }
            bytes
        }
        Kind::Distinct => hashed(node, node.est),
        Kind::Sort(_) => rows(node, node.est),
        Kind::OrderBy { limit: Some(k), .. } => rows(node, (*k as f64).min(node.est)),
        Kind::OrderBy { limit: None, .. } => rows(node, node.est),
        Kind::Filter(_) if node.children.len() == 1 => keyed_exists_bytes(ctx, node, admission)?,
        // a variable or a constant generates no term
        Kind::Extend(_, Expr::Var(_) | Expr::Const(_) | Expr::Lit(..)) => 0.0,
        Kind::Extend(..) => node.est.max(0.0) * GENERATED_TERM_BYTES,
        _ if supported(&node.kind) => 0.0,
        _ => rows(node, node.est),
    };
    // the key sets of the EXISTS of a BIND, an ORDER BY key, an aggregate argument or
    // an OPTIONAL condition, beside the operator's own state
    let keyed = match &node.kind {
        Kind::Filter(_) => 0.0,
        kind if own_exprs(kind).iter().any(|e| e.has_exists()) => {
            keyed_exists_bytes(ctx, node, admission)?
        }
        _ => 0.0,
    };
    let mut total = own + keyed;
    for child in &node.children {
        total += cursor_state_bytes(ctx, child, admission)?;
    }
    Ok(total)
}

/// The estimated bytes of the key sets that answer the EXISTS patterns of `node`, with
/// the cursor state of their plans. A pattern without a key set is evaluated once per
/// distinct outer key, and its memo holds one entry per key up to its entry cap and an
/// eighth of the memory budget. A pattern that shares no variable with the rows it tests
/// keeps one answer.
fn keyed_exists_bytes(
    ctx: &Ctx,
    node: &Node,
    admission: Option<&super::ctx::Charge<'_>>,
) -> Result<f64> {
    let hashed = |n: &Node| {
        let est = n.est.max(0.0);
        let entries = est.min(usize::MAX as f64) as usize;
        est * (n.vars.len().max(1) * 8) as f64 * 2.0
            + binary::map_bytes(entries, 16) as f64 * 1.5
            + est * 12.0
            + 1024.0
    };
    let mut specs = Vec::new();
    for e in own_exprs(&node.kind) {
        e.exists_specs(&mut specs);
    }
    let mut total = 0.0;
    for spec in specs {
        if let Some(planned) = keyed_exists(ctx, node, spec, admission)? {
            total += hashed(&planned)
                + super::depth::guard_exists(|| cursor_state_bytes(ctx, &planned, admission))?;
        } else {
            total += per_key_exists_bytes(ctx, node, spec);
        }
    }
    Ok(total)
}

/// The estimated bytes of the memo of an EXISTS that `node` evaluates once per distinct
/// outer key, which [`super::expr::ExistsSpec`] caps at an eighth of the memory budget
/// and a fixed number of entries. The rows it tests bound the number of keys, and a
/// pattern that none of their variables or constants reaches keeps one answer.
fn per_key_exists_bytes(ctx: &Ctx, node: &Node, spec: &super::expr::ExistsSpec) -> f64 {
    let (vars, rows): (Vec<VarId>, f64) = match (&node.kind, node.children.as_slice()) {
        (Kind::LeftJoin { .. }, [left, right]) => (
            left.vars.iter().chain(&right.vars).copied().collect(),
            node.est.max(0.0),
        ),
        (_, [input]) => (input.vars.clone(), input.est.max(0.0)),
        _ => return (ctx.mem_limit / 8) as f64,
    };
    if spec.bound.is_empty() && !spec.vars.iter().any(|v| vars.contains(v)) {
        return 1024.0;
    }
    let entry = (spec.vars.len() * 8 + 64) as f64;
    (rows.min(super::expr::EXISTS_MEMO_ENTRIES as f64) * entry + 1024.0)
        .min((ctx.mem_limit / 8) as f64)
}

/// The plan of the key set that answers the EXISTS of `spec` in an expression of `node`:
/// a FILTER, a BIND, an ORDER BY key, an aggregate argument or an OPTIONAL condition. The
/// rows the first four test are their input's, and those an OPTIONAL condition tests are
/// the pairs of its two sides, which bind every variable that either side always binds.
fn keyed_exists(
    ctx: &Ctx,
    node: &Node,
    spec: &super::expr::ExistsSpec,
    admission: Option<&super::ctx::Charge<'_>>,
) -> Result<Option<Arc<Node>>> {
    match (&node.kind, node.children.as_slice()) {
        (
            Kind::Filter(_)
            | Kind::Extend(..)
            | Kind::OrderBy { .. }
            | Kind::Sort(_)
            | Kind::Group { .. },
            [input],
        ) => super::exists::keyed_plan(ctx, spec, &input.vars, &input.certain, admission),
        (Kind::LeftJoin { .. }, [left, right]) => {
            let mut vars = left.vars.clone();
            vars.extend(right.vars.iter().filter(|v| !left.vars.contains(v)));
            let mut certain = left.certain.clone();
            certain.extend(right.certain.iter().filter(|v| !left.certain.contains(v)));
            super::exists::keyed_plan(ctx, spec, &vars, &certain, admission)
        }
        _ => Ok(None),
    }
}

/// The estimated bytes of the largest operator output in `node`, as eager execution
/// would hold it.
fn largest_output_bytes(node: &Node) -> f64 {
    let own = node.est.max(0.0) * (node.vars.len().max(1) * 8) as f64;
    node.children
        .iter()
        .map(largest_output_bytes)
        .fold(own, f64::max)
}

/// Whether every operator of `node` has a cursor implementation, so that a cursor over
/// it runs no eager subtree. An EXISTS that a FILTER, a BIND, an ORDER BY key or an
/// aggregate argument evaluates also counts, alone or inside a larger expression such as
/// IF or OR, when the plan of its pattern counts in turn, to any nesting depth. Its
/// pattern is answered from a key set filled by a child cursor under the query's charges
/// where the key set can answer it, and otherwise evaluated once per distinct outer key
/// with a charged memo, as eager execution evaluates it. An OPTIONAL condition holding
/// an EXISTS also counts only when `merge_left_join` is enabled, the cursor merges the
/// OPTIONAL on its guaranteed single shared key, and pair-condition testing is eligible
/// (`merge_pair_conditions` on and no observable effects or volatility). A pattern that
/// calls a SERVICE, or any other conditional OPTIONAL holding an EXISTS (including when
/// `merge_left_join` is disabled so the cursor hashes), keeps the plan eager. Each EXISTS
/// pattern is planned at most once and cached on its [`super::expr::ExistsSpec`] for
/// reuse by strict operator construction and key-set building.
#[allow(dead_code)]
pub(super) fn streams_natively(ctx: &Ctx, node: &Node) -> Result<bool> {
    streams_natively_with_admission(ctx, node, None)
}

fn streams_natively_with_admission(
    ctx: &Ctx,
    node: &Node,
    admission: Option<&super::ctx::Charge<'_>>,
) -> Result<bool> {
    /// `Ok(Some(b))` is a deterministic verdict; `Ok(None)` means planning hit a memory
    /// budget limit and must stay uncached while keeping the query eager.
    fn pattern(
        ctx: &Ctx,
        e: &Expr,
        admission: Option<&super::ctx::Charge<'_>>,
    ) -> Result<Option<bool>> {
        let mut specs = Vec::new();
        e.exists_specs(&mut specs);
        for spec in specs {
            ctx.check()?;
            if !ctx.opt.decorrelate_exists || spec.calls_service() {
                return Ok(Some(false));
            }
            if let Some(cached) = spec.plan_cache.native() {
                if !cached {
                    return Ok(Some(false));
                }
                continue;
            }
            let planned = match super::exists::speculative_plan(ctx, spec, admission) {
                Ok(planned) => planned,
                Err(e @ (Error::Cancelled | Error::Timeout | Error::Io(_) | Error::Corrupt(_))) => {
                    return Err(e);
                }
                Err(Error::BudgetExceeded(_)) => return Ok(None),
                Err(_) => {
                    spec.plan_cache.set_native(false);
                    return Ok(Some(false));
                }
            };
            match super::depth::guard_exists(|| at(ctx, &planned, admission))? {
                Some(ok) => {
                    spec.plan_cache.set_native(ok);
                    if !ok {
                        return Ok(Some(false));
                    }
                }
                None => return Ok(None),
            }
        }
        Ok(Some(true))
    }
    fn at(
        ctx: &Ctx,
        node: &Node,
        admission: Option<&super::ctx::Charge<'_>>,
    ) -> Result<Option<bool>> {
        ctx.check()?;
        let exists = match &node.kind {
            Kind::Filter(_)
            | Kind::Extend(..)
            | Kind::OrderBy { .. }
            | Kind::Sort(_)
            | Kind::Group { .. } => {
                let mut verdict = Some(true);
                for e in own_exprs(&node.kind) {
                    if e.has_exists() {
                        match pattern(ctx, e, admission)? {
                            Some(true) => {}
                            other => {
                                verdict = other;
                                break;
                            }
                        }
                    }
                }
                verdict
            }
            // The cursor's conditional merge tests eligible single-key pairs before
            // copying output when `merge_left_join` and `merge_pair_conditions` are on,
            // which qualified within 1.10x of eager execution at higher fan-out. Any
            // other conditional OPTIONAL holding an EXISTS, including when
            // `merge_left_join` is disabled so the cursor hashes, stays eager.
            Kind::LeftJoin { expr: Some(e) } if e.has_exists() => {
                if ctx.opt.merge_left_join
                    && native_merge_key(ctx, node).is_some()
                    && merge::pair_condition_eligible(ctx, node, e)
                {
                    pattern(ctx, e, admission)?
                } else {
                    Some(false)
                }
            }
            kind => Some(!own_exprs(kind).iter().any(|e| e.has_exists())),
        };
        let Some(true) = exists else {
            return Ok(exists);
        };
        if !(supported(&node.kind)
            || binary::eligible(node)
            || group::eligible(ctx, node)
            || expand::auto_eligible(node)
            || walk::eligible(node)
            || (matches!(node.kind, Kind::Sort(_) | Kind::OrderBy { .. })
                && node.children.len() == 1))
        {
            return Ok(Some(false));
        }
        for child in &node.children {
            match at(ctx, child, admission)? {
                Some(true) => {}
                other => return Ok(other),
            }
        }
        Ok(Some(true))
    }
    Ok(at(ctx, node, admission)? == Some(true))
}

/// Whether nothing in `node` has effects that running it twice would repeat or
/// expose, so that a query that failed eagerly can run again as a cursor.
fn retryable(node: &Node) -> bool {
    !matches!(
        node.kind,
        Kind::Service { .. } | Kind::BoundService(_) | Kind::AlgoCall(_)
    ) && node.children.iter().all(retryable)
}

/// Whether `pattern` holds a SERVICE anywhere, in an EXISTS, an OPTIONAL condition, a
/// LATERAL, an aggregate or an ORDER BY key as well as in the pattern itself. The plan
/// keeps an EXISTS that it evaluates per row as a pattern, so [`retryable`] does not
/// see a SERVICE there.
pub(super) fn calls_service(pattern: &spargebra::algebra::GraphPattern) -> bool {
    pattern_has(pattern, &|_| false)
}

/// Whether evaluating `pattern` can be observed from outside the query or differs from
/// one evaluation to the next: it holds a SERVICE or, in any expression, a call of
/// RAND, UUID, STRUUID or BNODE or of a function named by an IRI other than a supported
/// XSD cast ([`super::expr::is_cast`]). The pattern is not planned, so every such name
/// counts, whether it is a built-in extension function or a registration. A registered
/// aggregate or property function is not a call in an expression, and
/// [`super::exprcache::observable`] asks the registry for those.
pub(super) fn pattern_observable(pattern: &spargebra::algebra::GraphPattern) -> bool {
    use spargebra::algebra::Function as F;
    pattern_has(pattern, &|function| match function {
        F::Rand | F::Uuid | F::StrUuid | F::BNode => true,
        F::Custom(name) => !super::expr::is_cast(name.as_str()),
        _ => false,
    })
}

/// Whether `pattern` holds a SERVICE or a call of a function that `call` accepts,
/// anywhere.
fn pattern_has(
    pattern: &spargebra::algebra::GraphPattern,
    call: &dyn Fn(&spargebra::algebra::Function) -> bool,
) -> bool {
    use super::walk::{Algebra, visit_algebra_inline};
    use spargebra::algebra::{Expression as E, GraphPattern as P};
    visit_algebra_inline(Algebra::Pattern(pattern), |item| match item {
        Algebra::Pattern(P::Service { .. }) => Err(()),
        Algebra::Expr(E::FunctionCall(function, _)) if call(function) => Err(()),
        _ => Ok(()),
    })
    .is_err()
}

/// Select execution without parsing or planning twice in automatic mode.
pub fn query_execution(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    mode: ExecutionMode,
) -> Result<QueryExecution> {
    query_execution_with_plan(snapshot, query, options, cursor, mode).map_err(|f| f.error)
}

/// [`query_execution`] for a query already parsed with [`super::ParsedQuery::parse`].
#[allow(clippy::too_many_arguments)]
pub fn query_execution_parsed(
    snapshot: Arc<Snapshot>,
    parsed: &super::ParsedQuery,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    mode: ExecutionMode,
    started: Instant,
    parse_ms: f64,
) -> Result<QueryExecution> {
    query_execution_parsed_with_plan(
        snapshot, parsed, query, options, cursor, mode, started, parse_ms,
    )
    .map_err(|f| f.error)
}

/// The stack left on a thread that parses without measuring the text first. It covers the
/// parser at the deepest nesting spargebra accepts, about 1.5 MiB.
const PARSE_STACK: usize = 2 << 20;

/// [`query_execution`], with the plan of an eager query that failed while it ran, as
/// [`super::query_with_plan`] gives it.
pub fn query_execution_with_plan(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    mode: ExecutionMode,
) -> std::result::Result<QueryExecution, Box<super::Failed>> {
    if mode == ExecutionMode::Streaming
        || (mode == ExecutionMode::Auto && cursor.fallback == FallbackPolicy::RejectMaterialization)
    {
        return query_cursor_with_plan(snapshot, query, options, cursor);
    }
    let started = Instant::now();
    // The parser recurses once per bracket, and spargebra refuses a text with more than
    // MAX_NESTING of them, which takes about 1.5 MiB. A thread with more stack left than
    // that, such as a server worker, parses as the eager query APIs do. Measuring the text
    // first would scan it a second time, which costs a small query about 0.5% of its
    // instructions. A smaller thread measures the text and grows its stack to fit.
    let parser_depth = if stacker::remaining_stack().is_some_and(|left| left >= PARSE_STACK) {
        0
    } else {
        spargebra::nesting::measure(query)
            .depth
            .min(depth::MAX_ALGEBRA_DEPTH)
    };
    depth::with_stack(parser_depth, move || {
        let (parsed, unlisted) = super::parse_query_for(query, options)?;
        let options: &QueryOptions = &unlisted;
        let parse_ms = started.elapsed().as_secs_f64() * 1000.0;
        let levels = depth::check_query(&parsed)?;
        // the algebra is dropped on the stack sized for its depth
        depth::with_stack(levels, move || {
            query_execution_parsed_inner(
                snapshot, &parsed, levels, query, options, cursor, mode, started, parse_ms,
            )
        })
    })
}

/// [`query_execution_with_plan`] for a query already parsed with
/// [`super::ParsedQuery::parse`].
///
/// The caller supplies the original query text `query` for `SELECT *` column ordering and
/// cursor sizing, `started` for relative timeout deadlines, `parse_ms` for the recorded
/// parse timing, and per-request `options` (which must not carry `list_bindings`).
#[allow(clippy::too_many_arguments)]
pub fn query_execution_parsed_with_plan(
    snapshot: Arc<Snapshot>,
    parsed: &super::ParsedQuery,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    mode: ExecutionMode,
    started: Instant,
    parse_ms: f64,
) -> std::result::Result<QueryExecution, Box<super::Failed>> {
    super::refuse_list_bindings(options)?;
    let levels = parsed.depth();
    if mode == ExecutionMode::Streaming
        || (mode == ExecutionMode::Auto && cursor.fallback == FallbackPolicy::RejectMaterialization)
    {
        return query_cursor_from_parsed(
            snapshot,
            parsed.query(),
            levels,
            query,
            options,
            cursor,
            started,
            parse_ms,
        );
    }
    depth::with_stack(levels, || {
        query_execution_parsed_inner(
            snapshot,
            parsed.query(),
            levels,
            query,
            options,
            cursor,
            mode,
            started,
            parse_ms,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn query_execution_parsed_inner(
    snapshot: Arc<Snapshot>,
    parsed: &spargebra::Query,
    levels: usize,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    mode: ExecutionMode,
    started: Instant,
    parse_ms: f64,
) -> std::result::Result<QueryExecution, Box<super::Failed>> {
    let retry_snapshot = snapshot.clone();
    if mode == ExecutionMode::Eager {
        let mut result = super::execute_query_with_plan(snapshot, parsed, options, parse_ms)?;
        if result.kind == QueryKind::Select {
            super::select_star_order(query, &mut result)?;
        }
        let depth = levels.max(result.plan().depth());
        return Ok(QueryExecution::Eager(Box::new(MaterializedResult {
            result: Some(result),
            depth,
        })));
    }
    if cursor.batch_rows == 0 || cursor.batch_bytes == 0 {
        return Err(Error::invalid("cursor batch rows and bytes must be positive").into());
    }
    let planning = Instant::now();
    let prepared = super::prepare_query(
        snapshot,
        parsed,
        options,
        Some(started),
        Some((cursor, query)),
    )?;
    let plan_ms = planning.elapsed().as_secs_f64() * 1000.0;
    let kind = prepared.kind;
    let levels = levels.max(prepared.plan_depth);
    // An eager SELECT that runs out of memory runs again once as a cursor that
    // may spill (X08 §6.8). Eager execution writes nothing before it finishes,
    // so the failure always comes before any output. Without spill it runs
    // again when automatic admission would have streamed it had its estimates
    // foreseen the failure: its operators all stream and their state fits.
    // That test plans EXISTS patterns, so it waits for the failure.
    let retry = kind == QueryKind::Select
        && options.extensions.is_none()
        && options.initial_bindings.is_empty()
        && retryable(&prepared.node)
        && !matches!(parsed, spargebra::Query::Select { pattern, .. } if calls_service(pattern));
    if prepared.ctx.streams() {
        match from_prepared(
            prepared, parsed, query, options, cursor, started, parse_ms, plan_ms, levels, kind,
        ) {
            Ok((cursor, _, _)) => {
                if kind == QueryKind::Ask {
                    let depth = cursor.depth;
                    let result = finish_ask_with_plan(cursor)?;
                    Ok(QueryExecution::Ask(Box::new(AskResult {
                        result: Some(result),
                        depth,
                    })))
                } else {
                    Ok(QueryExecution::Select(Box::new(cursor)))
                }
            }
            Err(Error::BudgetExceeded(ref b))
                if matches!(
                    b.kind,
                    crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
                ) =>
            {
                let fallback_opts = within_first_deadline(options, started);
                let mut result = super::execute_query_with_plan(
                    retry_snapshot,
                    parsed,
                    &fallback_opts,
                    parse_ms,
                )?;
                if result.kind == QueryKind::Select {
                    super::select_star_order(query, &mut result)?;
                }
                let depth = levels.max(result.plan().depth());
                Ok(QueryExecution::Eager(Box::new(MaterializedResult {
                    result: Some(result),
                    depth,
                })))
            }
            Err(error) => Err(error.into()),
        }
    } else {
        let ran = depth::with_stack(levels, || {
            super::execute_prepared(parsed, options, parse_ms, plan_ms, prepared)
        });
        let mut result = match ran {
            Err(failed)
                if retry
                    && matches!(
                        &failed.error,
                        Error::BudgetExceeded(b) if matches!(
                            b.kind,
                            crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory
                        )
                    )
                    && (options.spill.is_some()
                        || fits_without_spill(
                            &retry_snapshot,
                            parsed,
                            query,
                            options,
                            cursor,
                            started,
                        )?) =>
            {
                return retry_as_cursor_parsed(
                    retry_snapshot,
                    parsed,
                    levels,
                    query,
                    options,
                    cursor,
                    started,
                    parse_ms,
                );
            }
            ran => ran?,
        };
        if result.kind == QueryKind::Select {
            super::select_star_order(query, &mut result)?;
        }
        let depth = levels.max(result.plan().depth());
        Ok(QueryExecution::Eager(Box::new(MaterializedResult {
            result: Some(result),
            depth,
        })))
    }
}

/// Whether a cursor over `parsed` could run without spill, as automatic admission asks
/// of it through [`cursor_fits`]. The eager run that failed has released its memory, so
/// the query is planned again against its whole budget.
fn fits_without_spill(
    snapshot: &Arc<Snapshot>,
    parsed: &spargebra::Query,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    started: Instant,
) -> Result<bool> {
    let options = within_first_deadline(options, started);
    let p = match super::prepare_query(snapshot.clone(), parsed, &options, None, None) {
        Ok(p) => p,
        Err(e @ (Error::Cancelled | Error::Timeout | Error::Io(_) | Error::Corrupt(_))) => {
            return Err(e);
        }
        Err(_) => return Ok(false),
    };
    cursor_fits(
        &p.ctx,
        &p.node,
        Some(&p.pattern),
        query,
        p.kind,
        cursor,
        false,
        None,
    )
}

/// `options` with a relative timeout turned into the deadline of the run that started
/// at `started`, so that what runs after an eager failure keeps the first run's time.
fn within_first_deadline(options: &QueryOptions, started: Instant) -> QueryOptions {
    let mut options = options.clone();
    if let Some(timeout) = options.timeout {
        let deadline = started + timeout;
        options.deadline = Some(options.deadline.map_or(deadline, |d| d.min(deadline)));
        options.timeout = None;
    }
    options
}

/// Run `parsed` again as a cursor after its eager run exceeded the memory budget, within
/// the deadline the first run started under. The root of the cursor plan counts the
/// retry as `eagerMemoryRetry`.
#[allow(clippy::too_many_arguments)]
fn retry_as_cursor_parsed(
    snapshot: Arc<Snapshot>,
    parsed: &spargebra::Query,
    levels: usize,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    started: Instant,
    parse_ms: f64,
) -> std::result::Result<QueryExecution, Box<super::Failed>> {
    if let Some(spill) = &options.spill {
        spill.count_eager_retry();
    }
    let options = within_first_deadline(options, started);
    let mut execution = query_cursor_from_parsed(
        snapshot, parsed, levels, query, &options, cursor, started, parse_ms,
    )?;
    if let QueryExecution::Select(cursor) = &mut execution {
        let counters = cursor
            .plan
            .operator
            .counters
            .get_or_insert_with(Default::default);
        counters.insert("eagerMemoryRetry".into(), 1.into());
    }
    Ok(execution)
}

#[allow(clippy::too_many_arguments)]
fn query_cursor_from_parsed(
    snapshot: Arc<Snapshot>,
    parsed: &spargebra::Query,
    levels: usize,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
    started: Instant,
    parse_ms: f64,
) -> std::result::Result<QueryExecution, Box<super::Failed>> {
    if cursor.batch_rows == 0 || cursor.batch_bytes == 0 {
        return Err(Error::invalid("cursor batch rows and bytes must be positive").into());
    }
    let (where_cursor, spec, kind) = open_parsed_cursor_input(
        snapshot,
        parsed,
        query,
        options,
        cursor,
        None,
        None,
        None,
        started,
        parse_ms,
        Some(levels),
        None,
    )?;
    execution_of(where_cursor, spec, kind, query.len())
}

/// Explicit execution of any query form. SELECT and graph output are pull
/// cursors; ASK runs the minimum necessary input to return its boolean.
pub enum QueryExecution {
    Eager(Box<MaterializedResult>),
    Select(Box<QueryCursor>),
    Graph(Box<GraphCursor>),
    Ask(Box<AskResult>),
}
impl QueryExecution {
    pub fn kind(&self) -> QueryKind {
        match self {
            Self::Eager(r) => r.result().kind,
            Self::Select(_) => QueryKind::Select,
            Self::Graph(c) => c.kind(),
            Self::Ask(_) => QueryKind::Ask,
        }
    }
    pub fn stats(&self) -> CursorStats {
        match self {
            Self::Select(c) => c.stats(),
            Self::Graph(c) => c.stats(),
            Self::Eager(r) | Self::Ask(r) => CursorStats {
                status: CursorStatus::Complete,
                emitted_rows: r.result().len() as u64,
                rows_produced: r.result().rows_produced,
                mem_peak_bytes: r.result().mem_peak_bytes,
                granted_bytes: r.result().inner.ctx.grant().map(|g| g.peak()),
                timing: r.result().timing.clone(),
                error: None,
                describe_truncated: r.result().describe_truncated,
            },
        }
    }
    /// What query-time reasoning derived for the query (spec F17).
    pub fn reasoning(&self) -> Option<Arc<super::reasoning::Applied>> {
        match self {
            Self::Select(c) => c.reasoning(),
            Self::Graph(c) => c.reasoning(),
            Self::Eager(r) | Self::Ask(r) => r.result().inner.ctx.reasoning.clone(),
        }
    }
    /// Whether this execution's query calls a graph algorithm.
    pub fn uses_algorithms(&self) -> bool {
        match self {
            Self::Select(c) => c.uses_algorithms(),
            Self::Graph(c) => c.uses_algorithms(),
            Self::Eager(r) | Self::Ask(r) => r.result().uses_algorithms(),
        }
    }
    pub fn cancellation_token(&self) -> Arc<std::sync::atomic::AtomicBool> {
        match self {
            Self::Select(c) => c.cancellation_token(),
            Self::Graph(c) => c.cancellation_token(),
            Self::Eager(r) | Self::Ask(r) => r.result().inner.ctx.cancel.clone(),
        }
    }
    /// The deadline without the time the query spent waiting for its consumer. The
    /// effective deadline is `deadline() + deadline_pause()`.
    pub fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Select(c) => c.deadline(),
            Self::Graph(c) => c.deadline(),
            Self::Eager(r) | Self::Ask(r) => r.result().inner.ctx.deadline,
        }
    }
    /// The nanoseconds the query spent waiting for its consumer. Adding to the counter
    /// moves the effective deadline back by as much.
    pub fn deadline_pause(&self) -> Arc<AtomicU64> {
        match self {
            Self::Select(c) => c.deadline_pause(),
            Self::Graph(c) => c.deadline_pause(),
            Self::Eager(r) | Self::Ask(r) => r.result().inner.ctx.deadline_pause.clone(),
        }
    }
    pub fn plan_json(&self) -> Result<String> {
        match self {
            Self::Select(c) => c.plan_json(),
            Self::Graph(c) => c.plan_json(),
            Self::Eager(r) | Self::Ask(r) => r.plan_json(),
        }
    }
    pub fn close(&mut self) {
        match self {
            Self::Select(c) => c.close(),
            Self::Graph(c) => c.close(),
            Self::Eager(_) | Self::Ask(_) => {}
        }
    }
}

pub fn query_cursor(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
) -> Result<QueryExecution> {
    query_cursor_with_plan(snapshot, query, options, cursor).map_err(|f| f.error)
}

/// [`query_cursor`], with the plan as far as it ran of an ASK that failed while it
/// pulled its answer, as an eager query that fails keeps its plan.
fn query_cursor_with_plan(
    snapshot: Arc<Snapshot>,
    query: &str,
    options: &QueryOptions,
    cursor: &CursorOptions,
) -> std::result::Result<QueryExecution, Box<super::Failed>> {
    let (where_cursor, spec, kind) = open_pattern_cursor(snapshot, query, options, cursor, None)?;
    execution_of(where_cursor, spec, kind, query.len())
}

/// The execution of an opened pattern cursor of `kind`: the cursor of a SELECT or a
/// graph query, or the answer of an ASK, which keeps its partial plan when it fails.
fn execution_of(
    where_cursor: QueryCursor,
    spec: Option<graph::Spec>,
    kind: QueryKind,
    text_len: usize,
) -> std::result::Result<QueryExecution, Box<super::Failed>> {
    match kind {
        QueryKind::Select => Ok(QueryExecution::Select(Box::new(where_cursor))),
        QueryKind::Ask => {
            let levels = where_cursor.depth;
            finish_ask_with_plan(where_cursor).map(|result| {
                QueryExecution::Ask(Box::new(AskResult {
                    result: Some(result),
                    depth: levels,
                }))
            })
        }
        _ => graph::from_pattern(where_cursor, spec.expect("graph specification"), text_len)
            .map(|cursor| QueryExecution::Graph(Box::new(cursor)))
            .map_err(Into::into),
    }
}

impl QueryCursor {
    pub fn variables(&self) -> &[String] {
        &self.variables.names
    }
    pub fn plan(&self) -> &CursorPlan {
        &self.plan
    }
    /// Serialize capability/runtime metadata on a depth-protected stack. This
    /// never drains execution; foreign bindings need not recurse on their stack.
    pub fn plan_json(&self) -> Result<String> {
        depth::with_stack(self.depth, || {
            serde_json::to_string(&self.plan).map_err(|e| Error::invalid(e.to_string()))
        })
    }
    pub fn status(&self) -> CursorStatus {
        self.status
    }

    /// Cancellation/deadline controls remain valid through response serialization.
    pub fn cancellation_token(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.ctx.cancel.clone()
    }
    /// What query-time reasoning derived for the query (spec F17).
    pub fn reasoning(&self) -> Option<Arc<super::reasoning::Applied>> {
        self.ctx.reasoning.clone()
    }
    /// Whether this cursor's query calls a graph algorithm.
    pub fn uses_algorithms(&self) -> bool {
        self.ctx.calls_algorithm()
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.ctx.deadline
    }
    /// The nanoseconds this cursor's consumer kept it waiting, which its deadline does
    /// not count.
    pub fn deadline_pause(&self) -> Arc<AtomicU64> {
        self.ctx.deadline_pause.clone()
    }

    pub(super) fn check(&self) -> Result<()> {
        self.ctx.check()
    }
    pub(super) fn charge(&self, bytes: u64) -> Result<OwnedCharge> {
        OwnedCharge::new(&self.ctx, bytes)
    }
    /// The query context that the output writer charges its buffer to.
    pub(super) fn output_ctx(&self) -> Arc<Ctx> {
        self.ctx.clone()
    }

    pub(super) fn stack_depth(&self) -> usize {
        self.depth
    }

    /// A reader of the bytes the query has admitted to its memory budget, for tests
    /// that compare them with an allocator's count. It is no part of the API.
    #[doc(hidden)]
    pub fn memory_meter(&self) -> MemoryMeter {
        MemoryMeter(self.ctx.clone())
    }

    pub(super) fn fail_output(&mut self, error: &Error) {
        self.failure = Some(error.to_string());
        if self.status == CursorStatus::Open {
            self.terminate(CursorStatus::Failed);
        }
    }

    pub fn stats(&self) -> CursorStats {
        let mut timing = self.timing.clone();
        timing.total_ms = self
            .ended
            .unwrap_or_else(Instant::now)
            .duration_since(self.started)
            .as_secs_f64()
            * 1000.0;
        CursorStats {
            status: self.status,
            emitted_rows: self.emitted,
            rows_produced: self.ctx.rows_produced(),
            mem_peak_bytes: self.ctx.mem_peak(),
            granted_bytes: self.ctx.grant().map(|g| g.peak()),
            timing,
            error: self.failure.clone(),
            describe_truncated: false,
        }
    }

    pub fn next_batch(&mut self) -> Result<Option<QueryBatch>> {
        self.next_batch_at_most(self.options.batch_rows)
    }

    /// Hand each batch, with the terms of its base-vocabulary cells decoded once in key
    /// order, to `each`, until `send` rows have been pulled or the cursor ends. Returns the
    /// rows of `send` left over, which without `send` count down from `usize::MAX`, so that
    /// 0 means the writer stopped at `send`.
    ///
    /// With more than one Rayon worker, every batch after the first can be
    /// pulled before `each` handles the one before it, and its terms are decoded on the pool
    /// while `each` runs. Two batches and their terms are then live at once, both charged.
    /// The first batch goes to `each` before the second is pulled, so the first rows of an
    /// answer wait for one batch only, however slowly the plan produces the next. Decoding
    /// ahead then starts only when the memory budget has room for twice what the first
    /// batch took, and the writer otherwise goes on in turn. The first batch is only an
    /// estimate of the others. When later batches hold larger terms, a budget within a
    /// few KiB of what the writer in turn needs can still fail with decoding ahead, with a
    /// memory budget error and never with other output.
    ///
    /// An error while pulling a batch ahead is returned after `each` has been called with the
    /// batch before it. A memory budget failure inside the plan also fails every later
    /// check of the query, so `each` then stops at its first check, and the rows of that
    /// batch are not written. Without decoding ahead those rows would be written before the
    /// pull that fails. The answer is an error either way.
    pub(super) fn for_each_decoded(
        &mut self,
        send: Option<usize>,
        mut each: impl FnMut(&Self, &QueryBatch, Option<&DecodedBatch<'_>>) -> Result<()>,
    ) -> Result<usize> {
        let mut remaining = send.unwrap_or(usize::MAX);
        let mut ahead = self.ctx.opt.decode_ahead && rayon::current_num_threads() >= 2;
        // In turn: every batch without decoding ahead, and the first batch with it.
        let mut first = true;
        while remaining > 0 && (first || !ahead) {
            let before = self.ctx.live_bytes();
            let Some(batch) = self.next_batch_at_most(remaining)? else {
                return Ok(remaining);
            };
            let decoded = batch.decoded()?;
            each(self, &batch, decoded.as_ref())?;
            remaining -= batch.len().min(remaining);
            if first {
                first = false;
                // Decoding ahead holds a second batch and its terms. It starts only when
                // the memory budget has room for twice what the first batch took at its
                // peak, which keeps most budgets that the writer fits in turn from failing
                // it. Batches larger than the first can still use up the room.
                let took = self.ctx.mem_peak().saturating_sub(before);
                ahead = ahead && self.ctx.memory_remaining() >= took.saturating_mul(2);
            }
        }
        if remaining == 0 {
            return Ok(remaining);
        }
        let mut current = match self.next_batch_at_most(remaining)? {
            Some(batch) => {
                let cache = batch.term_cache()?;
                Some((batch, cache))
            }
            None => None,
        };
        while let Some((batch, cache)) = current.take() {
            remaining -= batch.len().min(remaining);
            let next = if remaining > 0 {
                self.next_batch_at_most(remaining)
            } else {
                Ok(None)
            };
            let decoded = cache.map(|cache| DecodedBatch::new(&batch, cache));
            match next {
                Ok(Some(next)) => {
                    let mut built = None;
                    let (slot, upcoming, this) = (&mut built, &next, &*self);
                    let written = rayon::in_place_scope(|scope| {
                        scope.spawn(move |_| *slot = Some(upcoming.term_cache()));
                        each(this, &batch, decoded.as_ref())
                    });
                    drop(decoded);
                    drop(batch);
                    written?;
                    let cache = built.expect("the decoding task ran")?;
                    current = Some((next, cache));
                }
                Ok(None) => each(self, &batch, decoded.as_ref())?,
                Err(error) => {
                    each(self, &batch, decoded.as_ref())?;
                    return Err(error);
                }
            }
        }
        Ok(remaining)
    }

    /// Like [`QueryCursor::for_each_decoded`], but pre-formats base-vocabulary terms
    /// directly into flat wire-byte arenas for `fmt`, in parallel across Rayon workers on
    /// large batches, and renders the batch's rows whole (see
    /// [`super::results::rendered`]). Small batches or tight memory budgets receive `None`
    /// and fall back to per-row direct raw-key/inline formatting.
    ///
    /// Decoding ahead works as in [`QueryCursor::for_each_decoded`], except that up to
    /// [`WIRE_AHEAD`] batches are pulled and decoded at once while `each` writes the group
    /// pulled before them, when the memory room of the query and the server pool holds
    /// twice that many batches of what the first batch took. A batch is pulled ahead only
    /// while the room still holds two such batches, and otherwise the group ends there and
    /// waits for the writer. Decoding is then the longer part of a batch, and several
    /// batches decoding at once keep the writer fed. Once the writer has written the group
    /// before, it goes on with the batches of the next group that have decoded, in order,
    /// while the rest decode. Every batch before a failed pull or a failed decode is
    /// written, and then the error is returned.
    pub(super) fn for_each_wire_decoded(
        &mut self,
        send: Option<usize>,
        fmt: super::results::encode::WireFormat,
        mut each: impl FnMut(&Self, &QueryBatch, Option<&mut WireDecodedBatch<'_>>) -> Result<()>,
    ) -> Result<usize> {
        let mut remaining = send.unwrap_or(usize::MAX);
        let mut ahead = self.ctx.opt.decode_ahead && rayon::current_num_threads() >= 2;
        let mut first = true;
        let mut took = 0;
        // the size of a rendered row, which the next batch reserves for at once
        let mut row_bytes = 0;
        while remaining > 0 && (first || !ahead) {
            let before = self.ctx.live_bytes();
            let Some(batch) = self.next_batch_at_most(remaining)? else {
                return Ok(remaining);
            };
            let mut decoded = batch
                .wire_cache_rendered(fmt, row_bytes)?
                .map(|cache| WireDecodedBatch::new(&batch, cache));
            row_bytes = decoded
                .as_ref()
                .and_then(WireDecodedBatch::bytes_per_row)
                .unwrap_or(row_bytes);
            each(self, &batch, decoded.as_mut())?;
            remaining -= batch.len().min(remaining);
            if first {
                first = false;
                took = self.ctx.mem_peak().saturating_sub(before);
                ahead = ahead && self.ctx.memory_room() >= took.saturating_mul(2);
            }
        }
        if remaining == 0 {
            return Ok(remaining);
        }
        let depth = wire_ahead_depth(self.ctx.memory_room(), took);
        // a batch pulled ahead of the writer holds itself and its decoding
        let allowance = took.saturating_mul(2);
        // the decoded batches the writer writes next, in order
        let mut current: Vec<(QueryBatch, Option<WireBatchCache>)> = Vec::new();
        // the first failure, after the batches before it are written
        let mut failed = None;
        loop {
            let next = if failed.is_none() && remaining > 0 {
                let (group, pull_failed) =
                    self.pull_group(depth, &mut remaining, allowance, !current.is_empty());
                failed = pull_failed;
                group
            } else {
                Vec::new()
            };
            if current.is_empty() && next.is_empty() {
                break;
            }
            let slots: Vec<WireSlot> = std::iter::repeat_with(WireSlot::default)
                .take(next.len())
                .collect();
            // the batches of `next` written while the rest decoded, and a failed decode
            // met among them
            let mut written_ahead = 0;
            let mut decode_failed = None;
            let this = &*self;
            let each_ref = &mut each;
            let current_ref = &mut current;
            let decode_bytes = row_bytes;
            let written = rayon::in_place_scope(|scope| -> Result<()> {
                for (slot, upcoming) in slots.iter().zip(&next) {
                    scope.spawn(move |_| {
                        *slot.0.lock() = Some(upcoming.wire_cache_rendered(fmt, decode_bytes));
                    });
                }
                let mut write = |batch: &QueryBatch, cache: Option<WireBatchCache>| {
                    let mut decoded = cache.map(|cache| WireDecodedBatch::new(batch, cache));
                    if let Some(bytes) = decoded.as_ref().and_then(WireDecodedBatch::bytes_per_row)
                    {
                        row_bytes = bytes;
                    }
                    each_ref(this, batch, decoded.as_mut())
                };
                for (batch, cache) in current_ref.drain(..) {
                    write(&batch, cache)?;
                }
                // then the batches of the next group that have decoded, in order
                for (slot, batch) in slots.iter().zip(&next) {
                    let Some(built) = slot.0.lock().take() else {
                        break;
                    };
                    match built {
                        Ok(cache) => {
                            write(batch, cache)?;
                            written_ahead += 1;
                        }
                        Err(error) => {
                            decode_failed = Some(error);
                            break;
                        }
                    }
                }
                Ok(())
            });
            // a write's error wins, and the scope has joined every decoding task
            written?;
            if let Some(error) = decode_failed {
                // the batches before it are written. It comes before a failed pull that
                // ended the group
                failed = Some(error);
                break;
            }
            for (batch, slot) in next.into_iter().zip(slots).skip(written_ahead) {
                match slot.0.into_inner().expect("the wire decoding task ran") {
                    Ok(cache) => current.push((batch, cache)),
                    Err(error) => {
                        // the batches before it are written next, and then it fails
                        failed = Some(error);
                        break;
                    }
                }
            }
        }
        // the batches pulled before a failed pull or decoded before a failed decode are
        // written, and then it fails
        if let Some(error) = failed {
            return Err(error);
        }
        Ok(remaining)
    }

    /// Pull up to `depth` batches of the `remaining` rows, counting them off. A batch
    /// pulled while the writer has batches to write (`holding`), or after the first of the
    /// group, is pulled ahead of the writer, and only while the memory room of the query
    /// and the server pool holds `allowance`. A failed pull ends the group and is returned
    /// beside the batches pulled before it.
    fn pull_group(
        &mut self,
        depth: usize,
        remaining: &mut usize,
        allowance: u64,
        holding: bool,
    ) -> (Vec<QueryBatch>, Option<Error>) {
        let mut group = Vec::with_capacity(depth);
        while group.len() < depth && *remaining > 0 {
            if (holding || !group.is_empty()) && self.ctx.memory_room() < allowance {
                break;
            }
            match self.next_batch_at_most(*remaining) {
                Ok(Some(batch)) => {
                    *remaining -= batch.len().min(*remaining);
                    group.push(batch);
                }
                Ok(None) => break,
                Err(error) => return (group, Some(error)),
            }
        }
        (group, None)
    }

    pub(in crate::sparql) fn next_batch_at_most(
        &mut self,
        rows: usize,
    ) -> Result<Option<QueryBatch>> {
        let previous_emitted = self.emitted;
        if self.shared && self.status == CursorStatus::Open {
            let began = Instant::now();
            let attempt = depth::with_stack(self.depth, || {
                self.ctx.check()?;
                self.root.as_mut().expect("open cursor").next_shared(
                    &self.ctx,
                    &self.options,
                    &self.variables.ids,
                    rows,
                )
            });
            self.timing.exec_ms += began.elapsed().as_secs_f64() * 1000.0;
            match attempt {
                Ok(SharedAttempt::Unsupported) => self.shared = false,
                Ok(SharedAttempt::Ready(batch)) => {
                    // The shared path reads a projection or a slice of one scan, which the
                    // result cache leaves out when the cursor opens.
                    debug_assert!(self.fill.is_none(), "a shared scan fills no cache");
                    let root = self.root.as_mut().expect("open cursor");
                    root.update_plan(&mut self.plan);
                    let complete = root.done || batch.is_none();
                    self.plan.operator.warnings = self.ctx.warnings();
                    if let Some(batch) = &batch {
                        self.emitted = self
                            .emitted
                            .saturating_add((batch.end - batch.start) as u64);
                    }
                    if complete {
                        self.terminate(CursorStatus::Complete);
                    }
                    return batch
                        .map(|batch| {
                            self.publish_batch(BatchBuffer::Shared(batch), previous_emitted)
                        })
                        .transpose();
                }
                Err(error) => {
                    // the counts so far, as the pull path keeps them
                    if let Some(root) = &mut self.root {
                        root.update_plan(&mut self.plan);
                    }
                    self.plan.operator.warnings = self.ctx.warnings();
                    self.failure = Some(error.to_string());
                    self.terminate(CursorStatus::Failed);
                    return Err(error);
                }
            }
        }
        self.pull(rows)?
            .map(|buffer| self.publish_batch(BatchBuffer::Owned(buffer), previous_emitted))
            .transpose()
    }

    fn publish_batch(&mut self, buffer: BatchBuffer, previous_emitted: u64) -> Result<QueryBatch> {
        match QueryBatch::new(buffer, self.variables.clone(), &self.ctx) {
            Ok(batch) => Ok(batch),
            Err(error) => {
                // Produced private rows are not emitted when required publication
                // storage refuses, even if the producer had just completed.
                self.emitted = previous_emitted;
                self.failure = Some(error.to_string());
                self.terminate(CursorStatus::Failed);
                Err(error)
            }
        }
    }

    fn pull(&mut self, rows: usize) -> Result<Option<Buffer>> {
        if self.status != CursorStatus::Open {
            return Ok(None);
        }
        let started = Instant::now();
        let result: Result<Option<Buffer>> = depth::with_stack(self.depth, || {
            self.ctx.check()?;
            let root = self.root.as_mut().expect("an open cursor has an operator");
            let mut batch = root.next(&self.ctx, &self.options, rows)?;
            if let (Some(b), Some(fill)) = (&batch, &mut self.fill)
                && !fill.push(&b.table)
            {
                self.fill = None;
            }
            if let Some(b) = &mut batch {
                b.project(&self.variables.ids)?;
                for (var, id) in &self.bound {
                    if let Some(c) = b.table.col_of(*var) {
                        b.table.cols[c].fill(*id);
                    }
                }
            }
            self.ctx.check()?;
            Ok(batch)
        });
        self.timing.exec_ms += started.elapsed().as_secs_f64() * 1000.0;
        if let Some(root) = &mut self.root {
            root.update_plan(&mut self.plan);
        }
        self.plan.operator.warnings = self.ctx.warnings();
        match result {
            Ok(batch) => {
                if let Some(b) = &batch {
                    self.emitted = self.emitted.saturating_add(b.table.len as u64);
                }
                if batch.is_none() || self.root.as_ref().is_some_and(|r| r.done) {
                    if let Some(fill) = self.fill.take() {
                        fill.finish(&self.ctx, self.timing.exec_ms);
                    }
                    self.terminate(CursorStatus::Complete);
                }
                Ok(batch)
            }
            Err(error) => {
                self.failure = Some(error.to_string());
                self.terminate(CursorStatus::Failed);
                Err(error)
            }
        }
    }

    fn terminate(&mut self, status: CursorStatus) {
        if status == CursorStatus::Complete {
            // the query finished: an operator that did not finish had enough rows
            fn stopped(p: &mut CursorPlan) {
                if !p.complete
                    && p.operator.actual_rows >= 0
                    && p.operator.fidelity().skipped.is_none()
                {
                    p.operator.fidelity_mut().stopped_early = true;
                }
                p.children.iter_mut().for_each(stopped);
            }
            stopped(&mut self.plan);
        }
        self.status = status;
        self.ended = Some(Instant::now());
        // a cursor that did not complete keeps nothing in the result cache
        self.fill = None;
        // Destruction stays on the depth-protected calling thread.
        depth::with_stack(self.depth, || {
            self.root = None;
        });
        self.ctx.release_cursor_work();
    }

    pub fn close(&mut self) {
        if self.status == CursorStatus::Open {
            self.terminate(CursorStatus::Stopped);
        }
    }

    /// Collect a fresh cursor explicitly, under its memory budget. Previously
    /// yielded batches cannot be recovered, so collection after a pull is refused.
    pub fn collect(mut self) -> Result<QueryResult> {
        if self.emitted != 0 || matches!(self.status, CursorStatus::Failed | CursorStatus::Stopped)
        {
            return Err(Error::invalid(self.failure.clone().unwrap_or_else(|| {
                "cannot collect a partially consumed or stopped cursor".into()
            })));
        }
        let mut output = Buffer::new(&self.ctx, &self.variables.ids, 0)?;
        while let Some(buffer) = self.pull(self.options.batch_rows)? {
            let len = output
                .table
                .len
                .checked_add(buffer.table.len)
                .ok_or_else(|| Error::invalid("collected query row count overflow"))?;
            let bytes = super::ctx::table_bytes(len, self.variables.ids.len())
                .saturating_add(self.variables.ids.len() as u64 * 40 + 128);
            output.charge.resize(bytes)?;
            for (column, incoming) in output.table.cols.iter_mut().zip(&buffer.table.cols) {
                column.reserve_exact(incoming.len());
                column.extend_from_slice(incoming);
            }
            output.table.len = len;
            output.reconcile()?;
        }
        let stats = self.stats();
        let plan = self.take_plan_info()?;
        let output = super::table::Materialized::with_owned(output.table, output.charge)?
            .into_retained(&self.ctx)?;
        super::ResultParts {
            kind: QueryKind::Select,
            variables: Some(super::ResultVariables::Shared(self.variables.clone())),
            table: output.table,
            boolean: false,
            triples: Vec::new(),
            quads: Vec::new(),
            plan,
            timing: stats.timing,
            mem_peak_bytes: stats.mem_peak_bytes,
            rows_produced: stats.rows_produced,
            describe_truncated: false,
            ctx: self.ctx.clone(),
            _table_credit: output.credit,
            _graph_credit: None,
        }
        .freeze()
    }

    fn take_plan_info(&mut self) -> Result<PlanInfo> {
        let plan = std::mem::take(&mut self.plan);
        depth::with_stack(self.depth, || {
            consuming_plan_info(&self.ctx, plan, false, false)
        })
    }
}

/// Convert a cursor diagnostic tree to the eager shape, keeping its original
/// allocations and separately admitting the new vector of child plan records.
fn consuming_plan_info(
    ctx: &Ctx,
    plan: CursorPlan,
    stopped: bool,
    failed: bool,
) -> Result<PlanInfo> {
    let CursorPlan {
        operator: mut info,
        children,
        complete,
        ..
    } = plan;
    let mut held = if info.prepared_diagnostics.is_some() {
        let preparation = ctx
            .source_preparation
            .as_ref()
            .expect("checked GRAPH diagnostics");
        let mut held = exec::graph_diagnostics::owner(preparation)?;
        let bytes = children
            .len()
            .checked_mul(size_of::<PlanInfo>())
            .ok_or_else(|| preparation.exhausted())?;
        held.grow_by(bytes as u64)?;
        Some(held)
    } else {
        None
    };
    let mut plans = Vec::new();
    plans
        .try_reserve_exact(children.len())
        .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
    for child in children {
        plans.push(consuming_plan_info(ctx, child, stopped, failed)?);
    }
    if !complete && info.fidelity().skipped.is_none() {
        if failed {
            if let Some(held) = &mut held {
                held.grow_by(size_of::<super::PlanFidelity>() as u64)?;
            }
            info.fidelity_mut().incomplete = true;
        } else if stopped
            && (info.actual_rows < 0 || (info.actual_rows == 0 && info.time_ms == 0.0))
        {
            const SKIPPED: &str = "the limit was met before it ran";
            if let Some(held) = &mut held {
                let reason = exec::graph_diagnostics::text(held, |out| out.write_str(SKIPPED))?;
                held.grow_by(size_of::<super::PlanFidelity>() as u64)?;
                info.fidelity_mut().skipped = Some(reason);
                info.actual_rows = -1;
            } else {
                info.children = std::mem::take(&mut plans);
                return Ok(info.skip(SKIPPED));
            }
        } else if stopped && info.actual_rows >= 0 {
            if let Some(held) = &mut held {
                let text = exec::graph_diagnostics::text(held, |out| {
                    out.write_str(&info.description)?;
                    out.write_str(" [stopped early]")
                })?;
                held.grow_by(size_of::<super::PlanFidelity>() as u64)?;
                info.description = text;
            } else {
                info.description = format!("{} [stopped early]", info.description);
            }
            info.fidelity_mut().stopped_early = true;
        }
    }
    if let Some(held) = held {
        exec::PreparedDiagnostics::attach(&mut info, held);
    }
    info.children = plans;
    Ok(info)
}

impl Drop for QueryCursor {
    fn drop(&mut self) {
        depth::with_stack(self.depth, || {
            self.close();
            self.plan.children.clear();
            self.plan.operator.children.clear();
        });
    }
}

/// Run the binary join `node`, whose two children are the tables it joins, as the
/// cursor's join operator, which partitions its build input to disk when it does not
/// fit, and append its rows to `out`. An eager join calls this when its build does not
/// fit the memory budget of a query that may spill. The output is checked against the
/// query's memory limit as it grows, as an eager join's output is, and the eager
/// operator counts the produced rows of its inputs and its output, so the tree here
/// counts none.
pub(super) fn spilled_join(ctx: &Arc<Ctx>, node: Node, out: &mut Table) -> Result<()> {
    let options = CursorOptions::default();
    let mut operator = Operator::build(ctx, node, FallbackPolicy::RejectMaterialization)?;
    fn uncount(operator: &mut Operator) {
        operator.uncounted = true;
        operator.children.iter_mut().for_each(uncount);
    }
    uncount(&mut operator);
    while let Some(batch) = operator.next(ctx, &options, options.batch_rows)? {
        ctx.check_output_bytes(out.len() + batch.table.len, out.width() + 1)?;
        ctx.check_rows(out.len() + batch.table.len)?;
        out.append(batch.table);
    }
    Ok(())
}

/// Run `node` as cursor operators until they have produced `want` rows or ended, for an
/// eager LIMIT without ORDER BY or an ASK, which any `want` of its solutions answer
/// (item 827). The operators read their inputs a batch at a time and stop when their
/// consumer stops asking, so a scan reads the blocks the rows come from and a UNION
/// reads its branches in order until it has the rows. Returns the rows, the plan of
/// what ran, with the nodes that stopped before their end marked, and whether the
/// input ended. The rows keep the order the plan claims for `node`, which an eager
/// operator above may rely on. A context that was never shared, as some unit tests
/// build, runs `node` whole, so every caller that executes a plan shares its context
/// first, through query preparation, [`Ctx::into_shared`] or the [`exec::execute`]
/// facade (item 980).
pub(super) fn pull<'ctx>(
    ctx: &'ctx Ctx,
    node: &Node,
    want: usize,
) -> Result<(super::table::Materialized<'ctx>, PlanInfo, bool)> {
    pull_planned(ctx, node, want, true)
}

/// Whether `node` has a solution, pulled through cursor operators as [`pull`] pulls
/// it, without its plan, for the per-row evaluation of an EXISTS pattern.
pub(super) fn has_solution(ctx: &Ctx, node: &Node) -> Result<bool> {
    let (rows, _, _) = pull_planned(ctx, node, 1, false)?;
    Ok(!rows.table.is_empty())
}

fn pull_planned<'ctx>(
    ctx: &'ctx Ctx,
    node: &Node,
    want: usize,
    planned: bool,
) -> Result<(super::table::Materialized<'ctx>, PlanInfo, bool)> {
    let Some(shared) = ctx.shared() else {
        // Only the crate's unit tests build a context that is never shared, so a debug
        // build outside them flags a caller that would read its whole input here.
        #[cfg(not(test))]
        debug_assert!(
            false,
            "a LIMIT, ASK or EXISTS ran in a context that was never shared"
        );
        let (rows, info) = exec::execute_materialized(ctx, node)?;
        return Ok((rows, info, true));
    };
    let options = CursorOptions::default();
    // The operators keep a copy of the plan, such as its tables of values, until they
    // drop, which they do before this charge.
    let _plan = OwnedCharge::new(&shared, plan_bytes(node))?;
    let mut root = Operator::build_for_internal(
        &shared,
        node.clone(),
        FallbackPolicy::AllowMaterialization,
        true,
        planned,
    )?;
    let mut out = Buffer::new(&shared, &root.vars, 0)?;
    let ran = (|| {
        while out.table.len < want {
            match root.next(&shared, &options, want - out.table.len)? {
                Some(batch) => {
                    let rows = out.table.len + batch.table.len;
                    ctx.check_output(rows, out.table.width())?;
                    merge::append(&shared, &mut out, &batch.table, 0..batch.table.len)?;
                }
                None => break,
            }
        }
        Ok(())
    })();
    let ended = root.done;
    if !planned {
        ran?;
        return Ok((
            super::table::Materialized::with_owned(out.table, out.charge)?,
            PlanInfo::default(),
            ended,
        ));
    }
    let mut plan = match root.describe_with_graph_branches(ctx) {
        Ok(plan) => plan,
        Err(diagnostic) => {
            ran?;
            return Err(diagnostic);
        }
    };
    root.update_plan(&mut plan);
    if let Err(error) = ran {
        // The rows produced were not delivered. If diagnostics also refuse,
        // the original execution error still determines the result.
        if let Ok(mut plan) = consuming_plan_info(ctx, plan, false, true) {
            plan.fidelity_mut().incomplete = true;
            ctx.set_failed(node, plan);
        }
        return Err(error);
    }
    let mut info = consuming_plan_info(ctx, plan, !ended, false)?;
    // a filter's EXISTS notes and counters, as the eager filter reports them
    fn annotate(ctx: &Ctx, node: &Node, info: &mut PlanInfo) {
        if let Kind::Filter(exprs) = &node.kind
            && info.operator == "Filter"
            && exprs.iter().any(|e| e.has_exists())
        {
            let (note, counters) = super::exists::explain(ctx, exprs);
            if let Some(note) = note {
                info.description = format!("{} {note}", info.description);
            }
            if counters.is_some() {
                info.counters = counters;
            }
        }
        if node.children.len() == info.children.len() {
            for (child, info) in node.children.iter().zip(&mut info.children) {
                annotate(ctx, child, info);
            }
        }
    }
    annotate(ctx, node, &mut info);
    let kept = std::mem::take(&mut root.order);
    drop(root);
    let finished = (|| {
        if !kept.starts_with(&node.sorted) && !out.table.sorted.starts_with(&node.sorted) {
            // Row indices and the reordered copy coexist with the pulled rows.
            out.charge.resize(
                capacity_bytes(&out.table)
                    .saturating_mul(2)
                    .saturating_add(out.table.len as u64 * 8),
            )?;
            out.table.sort_by_vars(&node.sorted);
            ctx.check()?;
            out.reconcile()?;
        }
        out.set_order(&node.sorted)?;
        out.reconcile()
    })();
    if let Err(error) = finished {
        // the subtree ran, and the rows it gave were not delivered
        info.fidelity_mut().incomplete = true;
        ctx.set_failed(node, info);
        return Err(error);
    }
    let rows = super::table::Materialized::with_owned(out.table, out.charge)?;
    Ok((rows, info, ended))
}

pub(super) fn plan_bytes(node: &Node) -> u64 {
    fn expr_extra_bytes(
        expr: &Expr,
        charge_node: bool,
        seen_specs: &mut FxHashSet<usize>,
        seen_patterns: &mut FxHashSet<usize>,
        seen_view_patterns: &mut FxHashSet<usize>,
    ) -> u64 {
        match expr {
            Expr::Exists(spec) => {
                if seen_specs.insert(Arc::as_ptr(spec) as usize) {
                    spec.uncharged_retained_bytes(seen_patterns, seen_view_patterns)
                } else {
                    0
                }
            }
            Expr::Lit(_, value) if charge_node => super::checked_layout::value_heap_bytes(value),
            Expr::Or(a, b)
            | Expr::And(a, b)
            | Expr::Eq(a, b)
            | Expr::SameTerm(a, b)
            | Expr::Cmp(a, b, _)
            | Expr::Arith(a, b, _) => expr_extra_bytes(
                a,
                charge_node,
                seen_specs,
                seen_patterns,
                seen_view_patterns,
            )
            .saturating_add(expr_extra_bytes(
                b,
                charge_node,
                seen_specs,
                seen_patterns,
                seen_view_patterns,
            )),
            Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => expr_extra_bytes(
                a,
                charge_node,
                seen_specs,
                seen_patterns,
                seen_view_patterns,
            ),
            Expr::If(a, b, c) => expr_extra_bytes(
                a,
                charge_node,
                seen_specs,
                seen_patterns,
                seen_view_patterns,
            )
            .saturating_add(expr_extra_bytes(
                b,
                charge_node,
                seen_specs,
                seen_patterns,
                seen_view_patterns,
            ))
            .saturating_add(expr_extra_bytes(
                c,
                charge_node,
                seen_specs,
                seen_patterns,
                seen_view_patterns,
            )),
            Expr::In(a, list, _) => list.iter().fold(
                expr_extra_bytes(
                    a,
                    charge_node,
                    seen_specs,
                    seen_patterns,
                    seen_view_patterns,
                ),
                |acc, e| {
                    acc.saturating_add(expr_extra_bytes(
                        e,
                        charge_node,
                        seen_specs,
                        seen_patterns,
                        seen_view_patterns,
                    ))
                },
            ),
            Expr::Coalesce(list) | Expr::Call(_, list) => list.iter().fold(0u64, |acc, e| {
                acc.saturating_add(expr_extra_bytes(
                    e,
                    charge_node,
                    seen_specs,
                    seen_patterns,
                    seen_view_patterns,
                ))
            }),
            Expr::Const(_) | Expr::Lit(..) | Expr::Var(_) | Expr::Bound(_) => 0,
        }
    }

    fn walk_node(
        node: &Node,
        charge_node: bool,
        include_root: bool,
        seen_specs: &mut FxHashSet<usize>,
        seen_patterns: &mut FxHashSet<usize>,
        seen_view_patterns: &mut FxHashSet<usize>,
    ) -> u64 {
        let mut extra = match &node.kind {
            Kind::Filter(exprs) | Kind::CountFilterScan { filter: exprs, .. } => {
                exprs.iter().fold(0u64, |acc, e| {
                    acc.saturating_add(expr_extra_bytes(
                        e,
                        charge_node,
                        seen_specs,
                        seen_patterns,
                        seen_view_patterns,
                    ))
                })
            }
            Kind::Extend(_, e)
            | Kind::Assign(_, e)
            | Kind::Unfold { expr: e, .. }
            | Kind::KeyedLeftJoin { expr: e, .. }
            | Kind::KeyedJoin { expr: e, .. }
            | Kind::RangeLeftJoin { expr: e, .. }
            | Kind::RangeJoin { expr: e, .. } => expr_extra_bytes(
                e,
                charge_node,
                seen_specs,
                seen_patterns,
                seen_view_patterns,
            ),
            Kind::LeftJoin { expr: Some(e) } => expr_extra_bytes(
                e,
                charge_node,
                seen_specs,
                seen_patterns,
                seen_view_patterns,
            ),
            Kind::RangeScan(_, range) => range.filter.iter().fold(0u64, |acc, e| {
                acc.saturating_add(expr_extra_bytes(
                    e,
                    charge_node,
                    seen_specs,
                    seen_patterns,
                    seen_view_patterns,
                ))
            }),
            Kind::OrderedTopK(top) => top
                .filter
                .iter()
                .chain(&top.range_filter)
                .fold(0u64, |acc, e| {
                    acc.saturating_add(expr_extra_bytes(
                        e,
                        charge_node,
                        seen_specs,
                        seen_patterns,
                        seen_view_patterns,
                    ))
                })
                .saturating_add(walk_node(
                    &top.fallback,
                    charge_node,
                    true,
                    seen_specs,
                    seen_patterns,
                    seen_view_patterns,
                )),
            Kind::OrderBy { keys, .. } => keys.iter().fold(0u64, |acc, (e, _)| {
                acc.saturating_add(expr_extra_bytes(
                    e,
                    charge_node,
                    seen_specs,
                    seen_patterns,
                    seen_view_patterns,
                ))
            }),
            Kind::Group { aggs, .. } => aggs.iter().fold(0u64, |acc, (_, agg)| {
                let mut total = acc;
                if let Some(e) = &agg.expr {
                    total = total.saturating_add(expr_extra_bytes(
                        e,
                        charge_node,
                        seen_specs,
                        seen_patterns,
                        seen_view_patterns,
                    ));
                }
                if let Some(fold) = &agg.fold {
                    if let Some(v) = &fold.value {
                        total = total.saturating_add(expr_extra_bytes(
                            v,
                            charge_node,
                            seen_specs,
                            seen_patterns,
                            seen_view_patterns,
                        ));
                    }
                    for (e, _) in &fold.order {
                        total = total.saturating_add(expr_extra_bytes(
                            e,
                            charge_node,
                            seen_specs,
                            seen_patterns,
                            seen_view_patterns,
                        ));
                    }
                }
                total
            }),
            // PreparedGraphBranches already reserves retained branch nodes and VALUES tables
            // inside `_held`; walk branch plans only to cover any uncharged EXISTS backing.
            Kind::GraphBranches(branches) => branches.inputs.iter().fold(0u64, |acc, branch| {
                acc.saturating_add(walk_node(
                    branch,
                    false,
                    true,
                    seen_specs,
                    seen_patterns,
                    seen_view_patterns,
                ))
            }),
            _ => 0,
        };
        for child in &node.children {
            extra = extra.saturating_add(walk_node(
                child,
                charge_node,
                false,
                seen_specs,
                seen_patterns,
                seen_view_patterns,
            ));
        }
        if charge_node {
            let actual = super::checked_layout::node_shallow_retained_bytes(node, include_root);
            let floor = (node.desc.len() as u64)
                .saturating_add(node.vars.len() as u64 * 32)
                .saturating_add(1024);
            actual.max(floor).saturating_add(extra)
        } else {
            extra
        }
    }

    let mut seen_specs = FxHashSet::default();
    let mut seen_patterns = FxHashSet::default();
    let mut seen_view_patterns = FxHashSet::default();
    walk_node(
        node,
        true,
        true,
        &mut seen_specs,
        &mut seen_patterns,
        &mut seen_view_patterns,
    )
}

/// Bytes copied when cloning a cached [`Node`] into a cursor (`exists_streams`, `drain`).
/// Counts all owned node, table, expression, and `Kind` storage via [`super::checked_layout`],
/// while excluding `Arc`-shared `ExistsSpec`, `PreparedGraphNames`, `PreparedGraphBranches`,
/// and `Value` backing that `Node::clone` shares.
fn cloned_plan_bytes(node: &Node) -> u64 {
    fn node_count(node: &Node) -> u64 {
        let extra = match &node.kind {
            Kind::OrderedTopK(top) => node_count(&top.fallback),
            _ => 0,
        };
        1u64.saturating_add(extra).saturating_add(
            node.children
                .iter()
                .fold(0u64, |acc, child| acc.saturating_add(node_count(child))),
        )
    }
    super::checked_layout::node_copy_bytes(node)
        .saturating_add(node_count(node).saturating_mul(1024))
}

/// Peak temporary bytes `exists_streams` can reserve for plans cached during
/// admission, accounting for nested clones live together on the stack.
fn validation_clone_peak(node: &Node) -> u64 {
    fn at(node: &Node, seen: &mut FxHashSet<usize>) -> u64 {
        let mut peak = 0u64;
        let mut specs = Vec::new();
        for expr in own_exprs(&node.kind) {
            expr.exists_specs(&mut specs);
        }
        for spec in specs {
            if spec.plan_cache.strict().is_some() || !seen.insert(Arc::as_ptr(spec) as usize) {
                continue;
            }
            if let Some(inner) = spec.plan_cache.cached_plan() {
                let nested = super::depth::guard_exists(|| at(&inner, seen));
                peak = peak.max(cloned_plan_bytes(&inner).saturating_add(nested));
            }
        }
        match &node.kind {
            Kind::OrderedTopK(top) => peak = peak.max(at(&top.fallback, seen)),
            Kind::GraphBranches(branches) if let [branch] = branches.inputs.as_slice() => {
                peak = peak.max(at(branch, seen));
            }
            _ => {}
        }
        for child in &node.children {
            peak = peak.max(at(child, seen));
        }
        peak
    }
    at(node, &mut FxHashSet::default())
}

enum State {
    Scalar(Node),
    /// Counts per key, read from the index or its statistics into charged group state
    /// before the first output.
    Counts {
        node: Node,
        loaded: Option<Buffer>,
        at: usize,
    },
    Merge(Box<merge::Merge>),
    Distinct(distinct::Distinct),
    Binary(Box<binary::Binary>),
    Ripple(Box<ripple::Ripple>),
    Group(Box<group::Group>),
    /// A grouping over its input's key runs, for aggregates that need a group's rows.
    RunGroup(Box<group::RunGroup>),
    Filter(Box<filter::Filter>),
    Expand(Box<expand::Expand>),
    Whole(Box<whole::Whole>),
    Walk(Box<walk::Walk>),
    Scan(Scan),
    /// `spk:hasPredicate` read from the predicate patterns, a block of subjects at a time.
    PatternScan {
        spec: Box<super::patternplan::PatternScanSpec>,
        reader: crate::patterns::PairCursor,
        /// The reader's decoded storage, which it keeps between pulls.
        charge: OwnedCharge,
    },
    /// Selective `rdf:reifies` triple-term scan streaming over `reifiers.bin` and
    /// `Delta::reifiers_ins` without materializing the candidate range.
    ReifierScan {
        spec: Box<super::plan::ReifierScanSpec>,
        reader: exec::ReifierScanReader,
        base_desc: String,
    },
    /// Worst-case optimal Leapfrog Triejoin over sorted permutation tries, streaming
    /// batches directly with zero intermediate tuple materialization.
    MultiwayJoin {
        /// `Option` so finished or early-released operators drop all cursor storage
        /// BEFORE returning `charge` to the memory pool.
        reader: Option<Box<super::join::leapfrog::LeapfrogJoin>>,
        charge: OwnedCharge,
    },
    Values {
        table: Table,
        at: usize,
    },
    SharedValues {
        table: Arc<Table>,
        at: usize,
    },
    GraphNames {
        names: Arc<super::plan::PreparedGraphNames>,
        at: usize,
    },
    GraphBranches(Box<GraphBranches>),
    Empty,
    Unary(Node),
    Slice {
        offset: usize,
        remaining: Option<usize>,
    },
    Union {
        at: usize,
    },
    /// An operator without a cursor implementation whose children are cursors, whose
    /// output it collects before its eager kernel runs.
    Fallback {
        eager: Eager,
        /// Scans among the inputs, which an eager scan reads straight into a table of
        /// the right size. The fallback holds its whole input either way.
        scans: Vec<Option<Node>>,
    },
    /// A kernel that reads no children, run once into a charged answer that it serves
    /// batch by batch. A bounded one is native under decision 2 of the X14 plan, and an
    /// unbounded one runs only under `AllowMaterialization`.
    Leaf(Eager),
    /// An operator that is not a leaf and does not read its children as input tables,
    /// so its whole subtree runs eagerly. The strict policy refuses it.
    EagerSubtree(Eager),
    Blocking {
        node: Node,
        loaded: Option<Buffer>,
        at: usize,
        /// The external sort, once the input has spilled.
        external: Option<Box<extsort::External>>,
    },
    TopK(Box<topk::TopK>),
    IndexTopK(Box<topk::IndexTopK>),
    /// A vector search below ORDER BY DESC(...) LIMIT k, with a generic scan fallback.
    VectorOrder(Box<topk::VectorOrder>),
    /// A SERVICE leaf (both streaming non-SILENT and budget-buffered SILENT).
    Service(Box<service::Service>),
    /// A leaf ARQ property function (`Kind::PropertyFn` without plan inputs), streamed
    /// under the memory budget.
    PropertyFn(Box<propertyfn::PropertyFn>),
    /// A text search without a limit, which holds its hits and decodes rows from them.
    Text(Box<text::Text>),
    /// A history query without a limit or input, read a page of whole commits at a time.
    History(Box<history::History>),
    /// A path search without a limit or input: shortest/kShortest between constants, or
    /// `path:all` with at least one constant endpoint.
    PathSearch(Box<pathsearch::PathSearch>),
    /// A streaming GeoSPARQL leaf (`SpatialScan`, unlimited `SpatialPf`, or `SpatialRelate`).
    SpatialLeaf(Box<spatial::SpatialLeaf>),
    /// A streaming GeoSPARQL join over 0, 1, or 2 plan children.
    SpatialJoin(Box<spatial::SpatialJoin>),
    /// A streaming k-nearest-neighbour search with cursor-executed template batches.
    SpatialKnn(Box<spatial::SpatialKnn>),
    /// A `SERVICE view:read` leaf, streamed from an immutable shared view version.
    View(Box<view::View>),
}

/// An eager kernel's node, its answer once it has run, and how far its consumer has
/// read that answer.
struct Eager {
    node: Node,
    loaded: Option<Buffer>,
    at: usize,
}

impl Eager {
    fn new(node: Node) -> Self {
        Self {
            node,
            loaded: None,
            at: 0,
        }
    }

    /// The next batch of at most `cap` rows of the loaded answer.
    fn serve(&mut self, ctx: &Arc<Ctx>, cap: usize) -> Result<Option<Buffer>> {
        let table = &self.loaded.as_ref().expect("a loaded eager answer").table;
        let batch = copy_rows(ctx, table, self.at, cap)?;
        if let Some(batch) = &batch {
            self.at += batch.table.len;
        }
        Ok(batch)
    }

    /// Whether the consumer has read the whole loaded answer.
    fn served(&self) -> bool {
        self.loaded
            .as_ref()
            .is_some_and(|loaded| self.at == loaded.table.len)
    }
}

/// The charged answer of an eager kernel that has just run, in the order its parents
/// rely on. The kernel's plan, with its counters and `materializedRows`, becomes the
/// operator's `info`, keeping the operator's time and the rows it has emitted.
fn load_eager(
    ctx: &Arc<Ctx>,
    mut output: super::table::Materialized<'_>,
    mut info: PlanInfo,
    current: &mut PlanInfo,
    rows: usize,
    vars: &[VarId],
    order: &[VarId],
) -> Result<Buffer> {
    if ctx.should_redact_plan() {
        info.redact();
    }
    info.time_ms = current.time_ms;
    let mut counters = info.counters.take().unwrap_or_default();
    counters.insert("materializedRows".into(), output.table.len.into());
    info.counters = Some(counters);
    info.actual_rows = rows.min(i64::MAX as usize) as i64;
    *current = info;
    #[cfg(feature = "failpoints")]
    if output.lease.is_some() {
        crate::algo::observe_projection(crate::algo::ProjectionEvent::Materialized(
            "algorithm-fallback-transfer",
            capacity_bytes(&output.table) as usize,
        ));
    }
    let charge = if output.lease.is_some() {
        OwnedCharge::adopt(ctx, &mut output.lease)?
    } else {
        OwnedCharge::new(ctx, capacity_bytes(&output.table))?
    };
    let mut buffer = Buffer {
        table: output.table,
        charge,
    };
    // A kernel may answer without some of the node's variables, as a failed SILENT
    // SERVICE answers one solution of none, and the parents read the node's columns.
    if buffer.table.vars != vars {
        buffer.project(vars)?;
    }
    let Buffer {
        mut table,
        mut charge,
    } = buffer;
    // Parents rely on the planner's order, which the eager result reports only when its
    // rows hold it.
    if !table.sorted.starts_with(order) {
        // Row indices and the reordered copy coexist with the input.
        charge.resize(
            capacity_bytes(&table)
                .saturating_mul(2)
                .saturating_add(table.len as u64 * 8),
        )?;
        table.sort_by_vars(order);
        ctx.check()?;
        charge.resize(capacity_bytes(&table))?;
    }
    Ok(Buffer { table, charge })
}

struct Operator {
    state: State,
    children: Vec<Operator>,
    info: PlanInfo,
    vars: Vec<VarId>,
    rows: usize,
    done: bool,
    materializes: bool,
    growing: bool,
    reason: Option<String>,
    bind_reuse: Option<Box<bind::Reuse>>,
    /// Whether the operator and those below it released what they hold for reading.
    released: bool,
    /// Whether the operator's rows stay out of the produced-row count, because an eager
    /// operator that runs this tree counts them as its own.
    uncounted: bool,
    /// For the join below a count over a join, whether the eager count admits the pairs
    /// as an intermediate result (`countjoin::eager_checks_pairs`). Such a join counts
    /// none of its rows as produced. With `true` it holds the pairs so far to the row
    /// limit and, with the rows produced so far, to the work limit, as the eager
    /// admission does once for all of them, and with `false` it checks neither.
    count_pairs: Option<bool>,
    /// The variables every output batch, and the concatenation of all of them, is
    /// sorted on in raw ID order. It is fixed when the operator is built, and each
    /// output batch carries it.
    order: Vec<VarId>,
    /// The order key of the last row produced, to check the order across batches.
    #[cfg(debug_assertions)]
    last: Option<Vec<Id>>,
    /// A FILTER that may read ahead of its consumer's demand (see [`Ahead`]).
    ahead: Option<Box<Ahead>>,
    // The delegated operator's state drops before its clone admission and source plan.
    singleton_graph: Option<Box<SingletonGraph>>,
}

struct SingletonGraph {
    _inner: Option<Box<SingletonGraph>>,
    _plans: Arc<super::plan::PreparedGraphBranches>,
    _charge: OwnedCharge,
}

/// The read-ahead of a FILTER without effects: while its batches come back empty, it
/// asks its input for four times as many rows each time, up to [`AHEAD_BATCHES`]
/// cursor batches, and it holds the rows past its consumer's demand for the next pulls.
#[derive(Default)]
struct Ahead {
    /// The rows of the next read, or 0 for the consumer's demand.
    demand: usize,
    pending: PendingBuffer,
}

fn reserve_graph_branch_copy(ctx: &Arc<Ctx>, plan: &Node, header: usize) -> Result<OwnedCharge> {
    let preparation = ctx
        .source_preparation
        .as_ref()
        .expect("checked GRAPH cursor");
    let mut layout = super::checked_layout::Layout::new(preparation);
    layout.add(header)?;
    layout.node(plan)?;
    OwnedCharge::new(ctx, layout.bytes())
}

struct GraphBranches {
    current: Option<GraphBranchOperator>,
    completed: crate::access::PreparationBuffer<(usize, CursorPlan)>,
    at: usize,
    fallback: FallbackPolicy,
    plans: Arc<super::plan::PreparedGraphBranches>,
}

struct GraphBranchOperator {
    operator: Operator,
    plan: Option<CursorPlan>,
    _copy: OwnedCharge,
}

impl GraphBranches {
    fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        options: &CursorOptions,
        vars: &[VarId],
        cap: usize,
    ) -> Result<Option<Buffer>> {
        while let Some(plan) = self.plans.inputs.get(self.at) {
            ctx.check()?;
            if self.current.is_none() {
                let copy = reserve_graph_branch_copy(ctx, plan, 0)?;
                let operator = Operator::build(ctx, plan.clone(), self.fallback)?;
                let diagnostic = planned_graph_cursor(ctx, plan)?;
                self.current = Some(GraphBranchOperator {
                    operator,
                    plan: Some(diagnostic),
                    _copy: copy,
                });
            }
            let current = self.current.as_mut().expect("current graph branch");
            let batch = current.operator.next(ctx, options, cap)?;
            if current.operator.done || batch.is_none() {
                let mut diagnostic = match current.plan.take() {
                    Some(plan) => plan,
                    None => planned_graph_cursor(ctx, plan)?,
                };
                current.operator.update_plan(&mut diagnostic);
                self.completed.push((self.at, diagnostic))?;
                self.current = None;
                self.at += 1;
            }
            if let Some(mut batch) = batch {
                batch.project(vars)?;
                return Ok(Some(batch));
            }
        }
        Ok(None)
    }

    fn update_plan(&mut self, plan: &mut CursorPlan) {
        while let Some((index, completed)) = self.completed.pop() {
            if let Some(slot) = plan.children.get_mut(index) {
                *slot = completed;
            }
        }
        if let (Some(current), Some(slot)) = (&mut self.current, plan.children.get_mut(self.at)) {
            if let Some(built) = current.plan.take() {
                *slot = built;
            }
            current.operator.update_plan(slot);
        }
    }
}

fn planned_graph_cursor(ctx: &Ctx, mut node: &Node) -> Result<CursorPlan> {
    let preparation = ctx
        .source_preparation
        .as_ref()
        .expect("checked GRAPH cursor");
    while let Some(branch) = node.graph_singleton() {
        preparation.check()?;
        node = branch;
    }
    let mut held = exec::graph_diagnostics::owner(preparation)?;
    // Termination can add a fidelity marker without another allocation decision.
    held.grow_by(size_of::<super::PlanFidelity>() as u64)?;
    let mut operator = exec::graph_diagnostics::leaf(ctx, node, &mut held, None)?;
    if ctx.should_redact_plan() {
        operator.redact();
    }
    let mut children = crate::access::PreparationBuffer::new(preparation)?;
    for child in node.graph_diagnostic_children() {
        children.push(planned_graph_cursor(ctx, child)?)?;
    }
    let (children, credit) = children.into_parts();
    held.merge(credit);
    exec::PreparedDiagnostics::attach(&mut operator, held);
    Ok(CursorPlan {
        operator,
        materializes: false,
        full_input_before_output: false,
        growing_state: false,
        complete: false,
        reason: None,
        children,
    })
}

/// The most cursor batches a FILTER that reads ahead asks its input for at once.
const AHEAD_BATCHES: usize = 8;

/// Whether a FILTER may ask its input `child` for `rows` rows ahead of its demand: the
/// read-ahead is on, the query has no budget of produced rows, and the rows fit the row
/// limit and the memory headroom.
fn ahead_fits(ctx: &Ctx, child: &Operator, rows: usize) -> bool {
    let row_bytes = (child.vars.len() as u64 * 16).saturating_add(192);
    ctx.opt.grow_input
        && ctx.max_rows_produced == u64::MAX
        && ctx.max_rows.saturating_sub(child.rows) >= rows
        && ctx.memory_remaining() >= (rows as u64).saturating_mul(row_bytes).saturating_add(8192)
}

fn supported(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::Scan(_)
            | Kind::Values(_)
            | Kind::SharedValues(_)
            | Kind::GraphNames(_)
            | Kind::GraphBranches(_)
            | Kind::Empty
            | Kind::Project(_)
            | Kind::Distinct
            | Kind::CountScan { .. }
            | Kind::CountDistinctScan { .. }
            | Kind::GroupCountScan { .. }
            | Kind::CountJoinRuns { .. }
            | Kind::Slice { .. }
            | Kind::Union
            | Kind::RangeScan(..)
            | Kind::Filter(_)
            | Kind::Extend(..)
            | Kind::CountFilterScan { .. }
            | Kind::PatternScan(_)
            | Kind::ReifierScan(_)
            | Kind::MultiwayJoin(_)
    )
}

/// The expressions an operator evaluates itself, not those of its inputs.
pub(super) fn own_exprs(kind: &Kind) -> Vec<&Expr> {
    match kind {
        Kind::Filter(exprs)
        | Kind::RangeScan(_, RangeSpec { filter: exprs, .. })
        | Kind::CountFilterScan { filter: exprs, .. } => exprs.iter().collect(),
        Kind::Extend(_, expr) | Kind::Assign(_, expr) | Kind::Unfold { expr, .. } => vec![expr],
        Kind::LeftJoin { expr } => expr.iter().collect(),
        Kind::BoundService(spec) => spec.optional_expr.iter().collect(),
        Kind::KeyedLeftJoin { expr, .. }
        | Kind::KeyedJoin { expr, .. }
        | Kind::RangeLeftJoin { expr, .. }
        | Kind::RangeJoin { expr, .. } => vec![expr],
        Kind::OrderBy { keys, .. } => keys.iter().map(|(key, _)| key).collect(),
        Kind::Group { aggs, .. } => aggs
            .iter()
            .flat_map(|(_, agg)| {
                agg.expr.iter().chain(agg.fold.iter().flat_map(|fold| {
                    fold.value
                        .iter()
                        .chain(fold.order.iter().map(|(key, _)| key))
                }))
            })
            .collect(),
        Kind::IndexJoin(spec) => spec
            .probes
            .iter()
            .flat_map(|probe| probe.filter.iter())
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether every EXISTS that an operator evaluates itself runs without an eager
/// fallback. Each pattern is planned once (reusing its cached unsubstituted plan) and
/// built once as cursor operators under the strict policy, memoizing the verdict on its
/// [`super::expr::ExistsSpec`] so nested key-set drains do not repeat strict checks.
fn exists_streams(ctx: &Arc<Ctx>, kind: &Kind) -> Result<bool> {
    let mut specs = Vec::new();
    for expr in own_exprs(kind) {
        expr.exists_specs(&mut specs);
    }
    for spec in specs {
        ctx.check()?;
        if let Some(cached) = spec.plan_cache.strict() {
            if !cached {
                return Ok(false);
            }
            continue;
        }
        let planned = super::exists::unsubstituted_plan(ctx, spec);
        if let Err(error) = &planned
            && super::extensions::is_unconfigured(error)
        {
            // This pattern needs no materialization. Its refusal matters only if it is evaluated.
            spec.plan_cache.set_strict(true);
            continue;
        }
        let built = planned.and_then(|node| {
            // Reserve the cloned plan's owned storage (including `Kind::Values` tables)
            // before cloning while `CachedPlan` keeps the original `Arc<Node>` live.
            let _plan = OwnedCharge::new(ctx, cloned_plan_bytes(&node))?;
            super::depth::guard_exists(|| {
                let _op =
                    Operator::build(ctx, (*node).clone(), FallbackPolicy::RejectMaterialization)?;
                Ok(())
            })
        });
        match built {
            Ok(()) => spec.plan_cache.set_strict(true),
            Err(
                error @ (Error::Cancelled
                | Error::Timeout
                | Error::BudgetExceeded(_)
                | Error::Io(_)
                | Error::Corrupt(_)),
            ) => {
                return Err(error);
            }
            Err(_) => {
                spec.plan_cache.set_strict(false);
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Run `node` as a cursor and hand each of its batches to `each`. EXISTS key sets use
/// it to read their pattern without materializing its solutions.
pub(super) fn drain(
    ctx: &Arc<Ctx>,
    node: &Node,
    each: &mut dyn FnMut(&Table) -> Result<()>,
) -> Result<()> {
    let options = CursorOptions::default();
    // Reserve the cloned plan's owned storage before cloning while the cached `Arc<Node>`
    // remains live; `root` drops before `_plan`, matching `pull_planned`.
    let _plan = OwnedCharge::new(ctx, cloned_plan_bytes(node))?;
    let mut root = Operator::build(ctx, node.clone(), FallbackPolicy::AllowMaterialization)?;
    while let Some(batch) = root.next(ctx, &options, options.batch_rows)? {
        each(&batch.table)?;
    }
    Ok(())
}

/// Plan kinds whose eager output order a caller may observe without ORDER BY, such as
/// a ranking. A fallback keeps their order rather than re-sorting them.
fn ranked(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::OrderBy { .. }
            | Kind::OrderedTopK(_)
            | Kind::TextSearch(_)
            | Kind::VectorSearch(_)
            | Kind::HybridSearch(_)
            | Kind::SpatialKnn(_)
            | Kind::SpatialKnnJoin(_)
            | Kind::Service { .. }
            | Kind::ViewRead(_)
            | Kind::PathSearch(_)
            | Kind::AlgoCall(_)
    )
}

/// Whether the rows of `node` come in an order a caller observes that operator orders
/// do not record, such as an ORDER BY's or a ranking's, through the operators that pass
/// an input's order on, as [`output_order`] lists them. A DISTINCT over such rows must
/// not pass rows to a later pass, which would emit them after rows that come after them.
/// A join is followed into every input whose order its output may keep, whichever way
/// the cursor runs it, so the answer errs on the side of keeping rows in memory.
pub(super) fn value_ordered(node: &Node) -> bool {
    if ranked(&node.kind) {
        return true;
    }
    let first = || node.children.first().is_some_and(value_ordered);
    match &node.kind {
        Kind::Project(_)
        | Kind::Distinct
        | Kind::Filter(_)
        | Kind::Extend(..)
        | Kind::Assign(..)
        | Kind::Slice { .. }
        | Kind::IndexJoin(_)
        | Kind::Unfold { .. }
        | Kind::Unpack { .. }
        | Kind::HalfJoin { .. }
        | Kind::Minus { .. }
        | Kind::LeftJoin { .. }
        | Kind::KeyedLeftJoin { .. }
        | Kind::KeyedJoin { .. }
        | Kind::RangeLeftJoin { .. }
        | Kind::RangeJoin { .. }
        | Kind::Lateral(_)
        | Kind::BoundService(_) => first(),
        Kind::Union => node.children.len() == 1 && first(),
        // A merge join keeps its left input's order, and a hash join its probe side's,
        // which may be either input.
        Kind::Join { .. } => node.children.iter().any(value_ordered),
        // A path over its input expands each input row in place.
        Kind::Path {
            bound_from_left: true,
            ..
        } => node.children.last().is_some_and(value_ordered),
        _ => false,
    }
}

/// The order an operator's output keeps when its parent needs it.
fn output_order(
    node: &Node,
    fallback: bool,
    child: impl FnOnce(usize) -> Vec<VarId>,
) -> Vec<VarId> {
    let mut order = match &node.kind {
        // The eager output is re-sorted on load, except for rankings.
        _ if fallback && ranked(&node.kind) => Vec::new(),
        _ if fallback => node.sorted.clone(),
        // Ripple reads both inputs alternately and emits matches as they arrive.
        _ if ripple::eligible(node) => Vec::new(),
        // Merge joins are left-major and binary joins are probe-major. Merge
        // candidates always probe on the left.
        _ if binary::eligible(node) => {
            let probe = binary::probe_side(node);
            let mut order = child(probe);
            if !matches!(node.kind, Kind::HalfJoin { .. } | Kind::Minus { .. }) {
                // Filling an unbound input value can move the row out of order.
                let side = &node.children[probe];
                let other = &node.children[1 - probe];
                let len = order
                    .iter()
                    .take_while(|v| side.certain.contains(v) || !other.vars.contains(v))
                    .count();
                order.truncate(len);
            }
            order
        }
        Kind::Sort(vars) if node.children.len() == 1 => vars.clone(),
        Kind::Scan(spec) | Kind::RangeScan(spec, _) => spec.cols.iter().map(|&(_, v)| v).collect(),
        Kind::Values(table) => table.sorted.clone(),
        Kind::SharedValues(table) => table.sorted.clone(),
        // Pairs come in subject order and each subject's predicates in order.
        Kind::PatternScan(_) | Kind::ReifierScan(_) | Kind::MultiwayJoin(_) => node.sorted.clone(),
        Kind::Path { .. } if walk::eligible(node) => walk::order(node),
        // Keys come in index order, one row each.
        Kind::GroupCountScan { key, .. } => vec![*key],
        Kind::Project(_)
        | Kind::Distinct
        | Kind::Filter(_)
        | Kind::Extend(..)
        | Kind::Slice { .. } => child(0),
        Kind::Union if node.children.len() == 1 => child(0),
        // Each input row expands in place, but an unbound value may be filled.
        Kind::IndexJoin(_) | Kind::Assign(..) | Kind::Unfold { .. } | Kind::Unpack { .. } => {
            let fills = expand::fills(node);
            let mut order = child(0);
            let len = order
                .iter()
                .take_while(|v| node.children[0].certain.contains(v) || !fills.contains(v))
                .count();
            order.truncate(len);
            order
        }
        // Concatenated UNION arms are unordered, and counts are a single row.
        _ => Vec::new(),
    };
    let len = order.iter().take_while(|v| node.vars.contains(v)).count();
    order.truncate(len);
    order
}

/// The order of a native input whose parent requests it. Admission checks native
/// execution separately. This follows only the child whose order the operator keeps.
fn native_order(ctx: &Ctx, node: &Node) -> Vec<VarId> {
    if let Kind::GraphBranches(plans) = &node.kind
        && let [branch] = plans.inputs.as_slice()
    {
        return native_order(ctx, branch);
    }
    output_order(node, false, |i| {
        let Some(input) = node.children.get(i) else {
            return Vec::new();
        };
        let order = native_order(ctx, input);
        // With an order to preserve, only a numbered DISTINCT can reorder its
        // input on spill. Its last variable belongs to the output alone.
        if ctx.spill.is_some()
            && !order.is_empty()
            && super::demand::numbered_distinct(node)
            && distinct::order_mode(&node.vars[..node.vars.len() - 1], &order, false, true).1
        {
            Vec::new()
        } else {
            order
        }
    })
}

/// Merge eligibility for native inputs, shared by admission and the builder's
/// order request. The build uses the same selector with the orders it constructed,
/// including those restored by an eager fallback.
fn native_merge_key(ctx: &Ctx, node: &Node) -> Option<VarId> {
    merge::eligible_key(ctx, node, |i| {
        native_order(ctx, &node.children[i]).first().copied()
    })
}

impl Operator {
    fn build(ctx: &Arc<Ctx>, node: Node, fallback: FallbackPolicy) -> Result<Self> {
        Self::build_for(ctx, node, fallback, true)
    }

    /// Build the operator of `node`. `needed` tells whether anything above relies on
    /// the order of its output. A hash join whose order nothing relies on, with spill
    /// on, claims no order, so that it may emit a spilled join partition by partition
    /// (item 85).
    fn build_for(
        ctx: &Arc<Ctx>,
        node: Node,
        fallback: FallbackPolicy,
        needed: bool,
    ) -> Result<Self> {
        Self::build_for_internal(ctx, node, fallback, needed, true)
    }

    fn build_for_internal(
        ctx: &Arc<Ctx>,
        node: Node,
        fallback: FallbackPolicy,
        needed: bool,
        check_exists: bool,
    ) -> Result<Self> {
        debug_assert!(check_exists || fallback == FallbackPolicy::AllowMaterialization);
        ctx.check()?;
        if let Kind::GraphBranches(plans) = &node.kind
            && let [branch] = plans.inputs.as_slice()
        {
            let charge = reserve_graph_branch_copy(ctx, branch, size_of::<SingletonGraph>())?;
            let mut operator =
                Self::build_for_internal(ctx, branch.clone(), fallback, needed, check_exists)?;
            let inner = operator.singleton_graph.take();
            operator.singleton_graph = Some(Box::new(SingletonGraph {
                _inner: inner,
                _plans: plans.clone(),
                _charge: charge,
            }));
            return Ok(operator);
        }
        // A count over a join runs the join and counts its rows.
        let count_join_op: Option<&'static str> = match &node.kind {
            Kind::CountJoin { .. } => Some(countjoin::OPERATOR),
            Kind::CountHalfJoin { anti: false, .. } => Some("CountSemiJoin"),
            Kind::CountHalfJoin { anti: true, .. } => Some("CountAntiJoin"),
            _ => None,
        };
        // A count whose eager kernel runs holds no join below it (see `whole`).
        let count_pairs =
            countjoin::eager_checks_pairs(&node).filter(|_| !countjoin::eager_kernel(&node));
        let mut node = countjoin::rewrite(ctx, node);
        // Every merge-eligible join is also binary-eligible, so whether the node
        // materializes does not depend on the order its children turn out to have.
        // An operator that evaluates EXISTS streams when every EXISTS pattern does.
        let exists = own_exprs(&node.kind).iter().any(|e| e.has_exists());
        let exists_streams = !exists || !check_exists || exists_streams(ctx, &node.kind)?;
        let joins = exists_streams && binary::eligible(&node);
        let incremental_group = exists_streams && group::eligible(ctx, &node);
        // FOLD and registered aggregates read each group's rows from key runs.
        let run_group = exists_streams && group::runs_eligible(ctx, &node);
        let expanding = exists_streams && expand::eligible(&node);
        let walking = walk::eligible(&node);
        // A bounded kernel that needs all of its input reads it under a charge first.
        let whole_input = exists_streams && whole::eligible(&node);
        // A pattern count over an input reads all of it, as a sort does, and then has one
        // row per predicate.
        let native_blocking = matches!(
            node.kind,
            Kind::Sort(_) | Kind::OrderBy { .. } | Kind::PatternCount(_)
        ) && node.children.len() == 1;
        // A pattern count over every subject reads the pattern table, one row per
        // predicate, as a grouped count scan does.
        let pattern_counts = matches!(node.kind, Kind::PatternCount(_)) && node.children.is_empty();
        // An ordered top-k keeps a heap of its best rows, as a streaming top-k does.
        let index_topk = matches!(node.kind, Kind::OrderedTopK(_));
        // A vector ORDER BY search serves top-k from the vector index or falls back to its scan child.
        let vector_order = topk::vector_order_eligible(&node);
        // A SERVICE leaf (streaming when non-SILENT, budget-buffered when SILENT).
        let service_reader = service::eligible(&node);
        // A leaf ARQ property function streams its rows under the memory budget.
        let propertyfn_reader = propertyfn::eligible(&node);
        // A text search without a limit holds its hits and decodes rows as they are read.
        let text_reader = text::eligible(&node);
        // A history query without a limit holds a page of its changes at a time.
        let history_reader = history::eligible(&node);
        // A path search without `path:limit` streams matching paths under the memory budget.
        let path_reader = pathsearch::eligible(&node);
        // Streaming GeoSPARQL operators (scan, unlimited property function, relate, join, kNN).
        let spatial_leaf = spatial::leaf_eligible(&node);
        let spatial_join = spatial::join_eligible(&node);
        let spatial_knn = spatial::knn_eligible(&node);
        // A view read streams from an immutable shared view version without copying.
        let view_reader = view::eligible(ctx, &node);
        // A native sort consumes cursor batches into charged state. It blocks before
        // its first output but is not an eager fallback, so strict policy admits it.
        let materializes = !(exists_streams && supported(&node.kind))
            && !joins
            && !incremental_group
            && !run_group
            && !expanding
            && !walking
            && !whole_input
            && !index_topk
            && !vector_order
            && !service_reader
            && !propertyfn_reader
            && !text_reader
            && !history_reader
            && !path_reader
            && !spatial_leaf
            && !spatial_join
            && !spatial_knn
            && !view_reader
            && !pattern_counts
            && (!native_blocking || !exists_streams);
        // A kernel that answers whole tables runs as a native operator when its form is
        // a whole-input one or a bounded leaf (see `leaf`).
        let native = materializes
            && exists_streams
            && leaf::form(&node).is_some_and(|form| {
                form.native()
                    && (form != leaf::Form::WholeInput
                        || (!native_blocking && exec::reads_inputs(&node)))
            });
        if materializes && !native && fallback == FallbackPolicy::RejectMaterialization {
            return Err(Error::Unsupported(format!(
                "{REFUSAL}{}; use AllowMaterialization or eager execution",
                node.operator()
            )));
        }
        if fallback == FallbackPolicy::RejectMaterialization
            && let Kind::GraphBranches(plans) = &node.kind
        {
            // The runtime opens branches on demand. Strict cursors still reject a
            // known eager branch before emitting any output.
            for plan in &plans.inputs {
                ctx.check()?;
                let _charge = reserve_graph_branch_copy(ctx, plan, 0)?;
                Operator::build(ctx, plan.clone(), fallback)?;
            }
        }
        if fallback == FallbackPolicy::RejectMaterialization && spatial_knn {
            // Validate the kNN template strictly before emitting any output.
            Operator::build(ctx, node.children[0].clone(), fallback)?;
        }
        let mut info = exec::describe_node(ctx, &node);
        if let Some(op) = count_join_op
            && matches!(node.kind, Kind::Group { .. })
        {
            info.operator = op.into();
            info.description = format!("{} [counts the rows of the join below]", info.description);
        }
        if let Kind::PatternScan(spec) = &node.kind {
            // the table the scan reads, as the eager plan names it
            info.description = format!("{} {}", info.description, spec.uses.note());
        }
        if ctx.should_redact_plan() {
            info.redact();
        }
        info.actual_rows = 0;
        let vars = node.vars.clone();
        // BIND's optional domain hint needs the intact input plan, not the
        // empty shape shells left after child operator construction.
        let bind_reuse_admission = match &node.kind {
            Kind::Extend(_, expr) => bind::Reuse::prepare(ctx, expr, node.children.first()),
            _ => None,
        };
        // Read before the children below become shells that keep only their order.
        let value_ordered_input =
            matches!(node.kind, Kind::Distinct) && node.children.first().is_some_and(value_ordered);
        // A DISTINCT that numbers its input rows has one variable more than its input.
        let numbered_distinct = super::demand::numbered_distinct(&node);
        // A hash join that spills keeps its probe input's order when that input comes in
        // an order a caller observes.
        let probe_value_ordered = needed
            && joins
            && node
                .children
                .get(binary::probe_side(&node))
                .is_some_and(value_ordered);
        // Which children's order this operator relies on. A projection or BIND passes
        // on what its parent needs. A join that cannot merge on what the plan claims
        // reads its build input into a hash table and keeps only the probe input's
        // order. A filter keeps its input's order without using it. A grouping in a hash
        // table claims no order, and when no aggregate depends on the order of its rows
        // it relies on none (item 93). A LIMIT or OFFSET chooses its rows by their
        // order, so it relies on it whatever its parent needs. Other operators may use
        // their inputs' order.
        // A permissive build may restore a fallback's advertised order. Preserve
        // demand for that case, then select the key from the built inputs below.
        let hashes = joins
            && ctx.spill.is_some()
            && native_merge_key(ctx, &node).is_none()
            && (fallback == FallbackPolicy::RejectMaterialization
                || merge::eligible_key(ctx, &node, |i| node.children[i].sorted.first().copied())
                    .is_none());
        let order_free_group = incremental_group
            && match &node.kind {
                Kind::Group { aggs, .. } => aggs.iter().all(|(_, agg)| group::order_free(ctx, agg)),
                _ => false,
            };
        let needs: Vec<bool> = (0..node.children.len())
            .map(|i| match node.kind {
                Kind::Slice { offset, limit, .. } if offset > 0 || limit.is_some() => true,
                Kind::Project(_) | Kind::Extend(..) | Kind::Slice { .. } | Kind::Filter(_) => {
                    needed
                }
                Kind::Group { .. } if order_free_group => false,
                _ if hashes => needed && i == binary::probe_side(&node),
                _ => true,
            })
            .collect();
        // Read before the children below become shells.
        let reads_ahead = super::demand::reads_ahead(ctx, &node);
        // A fallback materializes only its own operator when it reads its children as
        // input tables. Those children then stream as cursors of their own.
        let inputs = materializes
            && !native_blocking
            && !node.children.is_empty()
            && exec::reads_inputs(&node);
        let scans: Vec<Option<Node>> = if inputs {
            node.children
                .iter()
                .map(|child| {
                    (matches!(child.kind, Kind::Scan(_) | Kind::RangeScan(..))
                        && supported(&child.kind))
                    .then(|| child.clone())
                })
                .collect()
        } else {
            Vec::new()
        };
        // A count over the key runs of two scans reads those scans itself.
        let reads_scans = matches!(node.kind, Kind::CountJoinRuns { .. });
        // An ordered top-k builds its generic plan only when it needs it, and SpatialKnn
        // instantiates its template per candidate batch.
        let children = if (materializes && !native_blocking && !inputs)
            || reads_scans
            || index_topk
            || spatial_knn
        {
            Vec::new()
        } else {
            let built = std::mem::take(&mut node.children)
                .into_iter()
                .zip(needs)
                .map(|(child, needed)| {
                    let shell = (
                        child.vars.clone(),
                        child.certain.clone(),
                        child.est,
                        child.cost,
                    );
                    Self::build_for_internal(ctx, child, fallback, needed, check_exists)
                        .map(|op| (shell, op))
                })
                .collect::<Result<Vec<_>>>()?;
            // Join operators read their children's shape from the node. Leave each
            // child's variables, certainty and estimates there, with the order that
            // its operator guarantees in place of the planner's claim.
            let mut children = Vec::with_capacity(built.len());
            for ((vars, certain, est, cost), op) in built {
                let mut shell = Node::leaf(Kind::Empty, vars, est, String::new());
                shell.certain = certain;
                shell.cost = cost;
                shell.sorted = op.order.clone();
                node.children.push(shell);
                children.push(op);
            }
            children
        };
        // A grouping over key runs needs its input ordered on the keys. When the input
        // does not keep that order, a stable sort on the keys, which may spill, gives it.
        let mut children = children;
        if run_group {
            let keys = group::sort_keys(&node, &node.children[0].vars);
            if !group::grouped_by(&children[0].order, &keys) {
                let child = children.pop().expect("a grouping's input");
                let input = node.children.pop().expect("a grouping's input shape");
                let mut shell =
                    Node::leaf(Kind::Empty, input.vars.clone(), input.est, String::new());
                shell.certain.clone_from(&input.certain);
                shell.cost = input.cost;
                let sorted = Self::sorted_on(ctx, child, input, keys)?;
                shell.sorted.clone_from(&sorted.order);
                node.children.push(shell);
                children.push(sorted);
            }
        }
        // A merge join needs both inputs ordered on its key. When an input cannot
        // promise that order, the hash join takes its place.
        let merge_key = if joins {
            merge::eligible_key(ctx, &node, |i| children[i].order.first().copied())
        } else {
            None
        };
        let incremental_merge = merge_key.is_some();
        let incremental_binary = !incremental_merge && joins;
        let growing = matches!(
            node.kind,
            Kind::Extend(..)
                | Kind::Filter(_)
                | Kind::RangeScan(..)
                | Kind::Distinct
                | Kind::GroupCountScan { .. }
                | Kind::CountJoinRuns { .. }
        ) || materializes
            || native_blocking
            || index_topk
            || vector_order
            || incremental_merge
            || incremental_binary
            || incremental_group
            || run_group
            || expanding
            || walking
            || whole_input
            || exists
            || service_reader
            || propertyfn_reader
            || text_reader
            || history_reader
            || path_reader
            || spatial_leaf
            || spatial_join
            || spatial_knn
            || view_reader;
        let mut order = output_order(&node, materializes && !native_blocking, |i| {
            children.get(i).map_or_else(Vec::new, |c| c.order.clone())
        });
        let merge = merge_key
            .map(|key| merge::Merge::new(ctx, &mut node, key))
            .transpose()?;
        let group = incremental_group
            .then(|| group::Group::new(ctx, &node))
            .transpose()?;
        if incremental_binary && !needed && ctx.spill.is_some() {
            order.clear();
        }
        let ripple = (incremental_binary && ripple::eligible(&node))
            .then(|| ripple::Ripple::new(ctx, &node))
            .transpose()?;
        let binary = (incremental_binary && ripple.is_none())
            .then(|| binary::Binary::new(ctx, &node, !order.is_empty() || probe_value_ordered))
            .transpose()?;
        if binary.is_some()
            && let Kind::Join {
                algo: super::plan::JoinAlgo::Merge,
                ..
            } = node.kind
        {
            // the plan names what runs
            info.operator = "HashJoin".into();
            info.description = format!(
                "{} [planned as a merge join: an input is not ordered on the key, so a hash join runs]",
                info.description
            );
        }
        if let Kind::LeftJoin { .. } = node.kind {
            // the plan names the algorithm the merge_left_join switch selected, as the
            // eager plan does
            if let Some(merge) = &merge {
                info.description = format!(
                    "{} [merge on ?{}]",
                    info.description,
                    ctx.var_name(merge.key())
                );
            } else if binary.is_some() {
                info.description = format!("{} [hash join]", info.description);
            }
        }
        let heap = native_blocking && !materializes && topk::eligible(ctx, &node);
        let silent_service =
            service_reader && matches!(node.kind, Kind::Service { silent: true, .. });
        let reason = (materializes
            || native_blocking
            || exists
            || index_topk
            || vector_order
            || run_group
            || whole_input
            || silent_service
            || propertyfn_reader
            || text_reader
            || history_reader
            || path_reader
            || spatial_leaf
            || spatial_join
            || spatial_knn
            || view_reader)
            .then(|| {
                if view_reader {
                    format!(
                        "{} reads the view's immutable shared version a batch at a time under the memory budget",
                        node.operator()
                    )
                } else if silent_service {
                    service::SILENT_REASON.to_string()
                } else if propertyfn_reader {
                    format!(
                        "{} streams solutions from its arguments or the index under the memory budget",
                        node.operator()
                    )
                } else if history_reader {
                    format!(
                        "{} reads the change log a page of whole commits at a time under the memory budget, pinning the commits it has still to read",
                        node.operator()
                    )
                } else if text_reader {
                    format!(
                        "{} counts its hits, at most maxHits, holds them under the memory budget and decodes their rows a page at a time",
                        node.operator()
                    )
                } else if path_reader {
                    if node.children.is_empty() {
                        format!(
                            "{} streams matching paths under the memory budget and emits rows a batch at a time",
                            node.operator()
                        )
                    } else {
                        let reads = whole::reads(&node);
                        format!(
                            "{} reads {reads} under the memory budget and streams matching paths a batch at a time",
                            node.operator()
                        )
                    }
                } else if spatial_leaf {
                    format!(
                        "{} streams matching spatial rows from the index or predicate scan under the memory budget",
                        node.operator()
                    )
                } else if spatial_join {
                    if spatial::join_full_input(&node) {
                        format!(
                            "{} builds a spatial index over its smaller input under the memory budget and streams its probe input",
                            node.operator()
                        )
                    } else {
                        format!(
                            "{} streams spatial join pairs under the memory budget",
                            node.operator()
                        )
                    }
                } else if spatial_knn {
                    format!(
                        "{} streams nearest-neighbour candidate batches through its template cursor under the memory budget",
                        node.operator()
                    )
                } else if vector_order {
                    let k = match &node.kind {
                        Kind::VectorSearch(spec) => spec.k,
                        _ => 0,
                    };
                    format!(
                        "{} answers at most {k} rows from the vector index under the memory budget, or streams its generic scan child",
                        node.operator()
                    )
                } else if let Kind::OrderedTopK(spec) = &node.kind {
                    format!(
                        "{} reads the index in value order where ids follow values, and the rest of its range a morsel at a time, keeping only its best {} rows under the memory budget before output",
                        node.operator(),
                        spec.k
                    )
                } else if let (true, Kind::OrderBy { limit: Some(k), .. }) = (heap, &node.kind) {
                    format!(
                        "{} reads all input but keeps only its best {k} rows under the memory budget before output",
                        node.operator()
                    )
                } else if native_blocking {
                    format!(
                        "{} consumes all input under the memory budget before output",
                        node.operator()
                    )
                } else if run_group && !exists {
                    format!(
                        "{} reads its input in key order and holds the rows of the groups it has not finished, so each aggregate sees its group's rows in input order",
                        node.operator()
                    )
                } else if whole_input {
                    let reads = whole::reads(&node);
                    match whole::bound(&node) {
                        Some(bound) => format!(
                            "{} reads {reads} under the memory budget, runs once and serves its answer of {bound}",
                            node.operator()
                        ),
                        None => format!(
                            "{} reads {reads} under the memory budget, runs once and serves its charged answer",
                            node.operator()
                        ),
                    }
                } else if native {
                    leaf::reason(&node, leaf::form(&node).expect("a native form"))
                } else if !materializes {
                    format!(
                        "{} answers EXISTS from a key set of its pattern, built under the memory budget on first demand, or evaluates it once per distinct outer key",
                        node.operator()
                    )
                } else if !inputs && !node.children.is_empty() {
                    format!(
                        "{} has no resumable cursor implementation and runs its whole subtree eagerly",
                        node.operator()
                    )
                } else {
                    format!("{} has no resumable cursor implementation", node.operator())
                }
            });
        let bind_reuse = bind_reuse_admission
            .and_then(|admission| bind::Reuse::new(ctx, admission))
            .map(Box::new);
        let state = if let Some(merge) = merge {
            State::Merge(Box::new(merge))
        } else if let Some(binary) = binary {
            State::Binary(Box::new(binary))
        } else if let Some(ripple) = ripple {
            State::Ripple(Box::new(ripple))
        } else if let Some(group) = group {
            State::Group(Box::new(group))
        } else if run_group {
            State::RunGroup(Box::new(group::RunGroup::new(&node, &children[0].vars)))
        } else if filter::eligible(&node, &children) {
            State::Filter(Box::new(filter::Filter::new(node)))
        } else if service_reader {
            State::Service(Box::new(service::Service::new(ctx, &node, fallback)))
        } else if propertyfn_reader {
            State::PropertyFn(Box::new(propertyfn::PropertyFn::new(node)))
        } else if text_reader {
            State::Text(Box::new(text::Text::new(node)))
        } else if history_reader {
            State::History(Box::new(history::History::new(node)))
        } else if path_reader {
            State::PathSearch(Box::new(pathsearch::PathSearch::new(node)))
        } else if spatial_leaf {
            State::SpatialLeaf(Box::new(spatial::SpatialLeaf::new(node)))
        } else if spatial_join {
            State::SpatialJoin(Box::new(spatial::SpatialJoin::new(node)))
        } else if spatial_knn {
            let template = node.children.pop().expect("SpatialKnn template child");
            State::SpatialKnn(Box::new(spatial::SpatialKnn::new(node, template, fallback)))
        } else if vector_order {
            State::VectorOrder(Box::new(topk::VectorOrder::new(node)))
        } else if view_reader {
            State::View(Box::new(view::View::new(node)))
        } else if index_topk {
            State::IndexTopK(Box::new(topk::IndexTopK::new(node, fallback)))
        } else if heap {
            State::TopK(Box::new(topk::TopK::new(ctx, &node, &children[0].vars)?))
        } else if expanding {
            State::Expand(Box::new(expand::Expand::new(node)))
        } else if whole_input {
            State::Whole(Box::new(whole::Whole::new(node, fallback)))
        } else if walking {
            State::Walk(Box::new(walk::Walk::new(ctx, &node)?))
        } else if native_blocking {
            State::Blocking {
                node,
                loaded: None,
                at: 0,
                external: None,
            }
        } else if materializes && inputs {
            State::Fallback {
                eager: Eager::new(node),
                scans,
            }
        } else if materializes && node.children.is_empty() {
            State::Leaf(Eager::new(node))
        } else if materializes {
            debug_assert!(
                !native,
                "{} is native but runs its subtree",
                node.operator()
            );
            State::EagerSubtree(Eager::new(node))
        } else {
            match &node.kind {
                Kind::Scan(spec) => State::Scan(Scan::new(spec.clone(), None)),
                Kind::RangeScan(spec, range) => State::Scan(Scan::new(spec.clone(), Some(range))),
                Kind::PatternScan(spec) => State::PatternScan {
                    reader: super::patternplan::scan_reader(spec),
                    spec: spec.clone(),
                    charge: OwnedCharge::new(ctx, 0)?,
                },
                Kind::ReifierScan(spec) => State::ReifierScan {
                    reader: exec::ReifierScanReader::new(spec),
                    spec: spec.clone(),
                    base_desc: info.description.clone(),
                },
                Kind::MultiwayJoin(spec) => {
                    let base_bytes = super::join::leapfrog::LeapfrogJoin::estimated_state_bytes(
                        &ctx.snap, spec, true,
                    );
                    let charge = OwnedCharge::new(ctx, base_bytes)?;
                    let reader = Some(Box::new(super::join::leapfrog::LeapfrogJoin::new(
                        &ctx.snap, spec, base_bytes,
                    )));
                    State::MultiwayJoin { reader, charge }
                }
                Kind::Values(_) => {
                    let Kind::Values(table) = node.kind else {
                        unreachable!()
                    };
                    State::Values { table, at: 0 }
                }
                Kind::SharedValues(table) => State::SharedValues {
                    table: Arc::clone(table),
                    at: 0,
                },
                Kind::GraphNames(names) => State::GraphNames {
                    names: names.clone(),
                    at: 0,
                },
                Kind::GraphBranches(plans) => {
                    let preparation = ctx
                        .source_preparation
                        .as_ref()
                        .expect("checked GRAPH cursor");
                    State::GraphBranches(Box::new(GraphBranches {
                        current: None,
                        completed: crate::access::PreparationBuffer::new(preparation)?,
                        at: 0,
                        fallback,
                        plans: plans.clone(),
                    }))
                }
                Kind::Empty => State::Empty,
                Kind::CountScan { .. }
                | Kind::CountDistinctScan { .. }
                | Kind::CountFilterScan { .. }
                | Kind::CountJoinRuns { .. } => State::Scalar(node),
                Kind::GroupCountScan { .. } | Kind::PatternCount(_) => State::Counts {
                    node,
                    loaded: None,
                    at: 0,
                },
                Kind::Distinct => State::Distinct(distinct::Distinct::new(
                    ctx,
                    &node.vars,
                    &children[0].order,
                    value_ordered_input,
                    numbered_distinct,
                )?),
                Kind::Slice { offset, limit, .. } => State::Slice {
                    offset: *offset,
                    remaining: *limit,
                },
                Kind::Union => State::Union { at: 0 },
                _ => State::Unary(node),
            }
        };
        if let State::Distinct(distinct) = &state
            && distinct.may_reorder()
        {
            order.clear();
        }
        // The pairs of the join below a count over a join are no rows the eager count
        // produces, and it admits them only when it forms them.
        if let Some(checks) = count_pairs
            && let Some(join) = children.first_mut()
        {
            join.count_pairs = Some(checks);
        }
        let ahead = (reads_ahead && matches!(state, State::Unary(_))).then(Box::default);
        Ok(Self {
            state,
            children,
            info,
            vars,
            rows: 0,
            done: false,
            materializes: materializes && !native,
            growing,
            reason,
            bind_reuse,
            released: false,
            uncounted: false,
            count_pairs: None,
            order,
            #[cfg(debug_assertions)]
            last: None,
            ahead,
            singleton_graph: None,
        })
    }

    /// A stable sort of `child`'s output on `keys`, for a parent that needs the rows of
    /// each key together and in input order. `shape` is the child's plan shell. The
    /// sort spills as other sorts do.
    fn sorted_on(ctx: &Arc<Ctx>, child: Operator, shape: Node, keys: Vec<VarId>) -> Result<Self> {
        let mut node = Node::leaf(
            Kind::Sort(keys.clone()),
            shape.vars.clone(),
            shape.est,
            "on the group keys, keeping input order within each group".into(),
        );
        node.certain.clone_from(&shape.certain);
        node.cost = shape.cost + shape.est * shape.est.max(2.0).log2() * 0.5;
        node.sorted.clone_from(&keys);
        let mut shape = shape;
        shape.sorted.clone_from(&child.order);
        node.children = vec![shape];
        let mut info = exec::describe_node(ctx, &node);
        if ctx.should_redact_plan() {
            info.redact();
        }
        info.actual_rows = 0;
        let order = output_order(&node, false, |_| Vec::new());
        Ok(Self {
            vars: node.vars.clone(),
            reason: Some(format!(
                "{} consumes all input under the memory budget before output",
                node.operator()
            )),
            state: State::Blocking {
                node,
                loaded: None,
                at: 0,
                external: None,
            },
            children: vec![child],
            info,
            rows: 0,
            done: false,
            materializes: false,
            growing: true,
            bind_reuse: None,
            released: false,
            uncounted: false,
            count_pairs: None,
            order,
            #[cfg(debug_assertions)]
            last: None,
            ahead: None,
            singleton_graph: None,
        })
    }

    /// Release what an operator that produces no more rows holds for reading, and the
    /// same for every operator below it, including one that did not reach its own end,
    /// such as the other input of a merge join whose first input ended. Nothing pulls
    /// them again.
    /// Each scan otherwise keeps the charge of a decoded block, about a megabyte, for
    /// the rest of the query, which left a grouping above a finished join with a
    /// fraction of a small budget for all of its later passes (item 93). Plan
    /// metadata stays.
    fn release_finished(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        match &mut self.state {
            State::Scan(scan) => scan.base = None,
            State::MultiwayJoin { reader, charge } => {
                *reader = None;
                let _ = charge.resize(0);
            }
            State::GraphBranches(branches) => {
                if let Some(current) = &mut branches.current {
                    current.operator.release_finished();
                }
            }
            State::Binary(binary) => binary.release_working_sets(),
            State::Ripple(ripple) => ripple.release_working_sets(),
            State::Service(service) => service.release(),
            State::PropertyFn(pf) => pf.release(),
            State::Text(text) => text.release(),
            State::History(history) => history.release(),
            State::IndexTopK(topk) => topk.release(),
            State::VectorOrder(vo) => vo.release(),
            State::PathSearch(ps) => ps.release(),
            State::SpatialLeaf(sl) => sl.release(),
            State::SpatialJoin(sj) => sj.release(),
            State::SpatialKnn(sk) => sk.release(),
            State::View(view) => view.release(),
            _ => {}
        }
        if let Some(reuse) = &mut self.bind_reuse {
            reuse.release();
        }
        if let Some(ahead) = &mut self.ahead {
            ahead.pending.clear();
        }
        for child in &mut self.children {
            child.release_finished();
        }
    }

    /// Check, in debug builds, that a batch keeps the operator's order, within the
    /// batch and from the last row of the previous one.
    #[cfg(debug_assertions)]
    fn check_order(&mut self, ctx: &Ctx, table: &Table) {
        if self.order.is_empty() || table.is_empty() {
            return;
        }
        let columns: Vec<&[Id]> = self
            .order
            .iter()
            .map(|v| {
                let c = table
                    .col_of(*v)
                    .expect("an operator's order names its output variables");
                table.cols[c].as_slice()
            })
            .collect();
        let describe = |op: &Self| {
            let names: Vec<String> = op.order.iter().map(|v| ctx.var_name(*v)).collect();
            format!("{} claims order on {names:?}", op.info.operator)
        };
        if let Some(last) = &self.last {
            let first: Vec<Id> = columns.iter().map(|c| c[0]).collect();
            assert!(
                *last <= first,
                "{}, but a batch starts before the end of the previous one",
                describe(self)
            );
        }
        for row in 1..table.len {
            let ordering = columns
                .iter()
                .map(|c| c[row - 1].cmp(&c[row]))
                .find(|o| o.is_ne())
                .unwrap_or(std::cmp::Ordering::Equal);
            assert!(
                ordering.is_le(),
                "{}, but row {row} of a batch is out of order",
                describe(self)
            );
        }
        self.last = Some(columns.iter().map(|c| c[table.len - 1]).collect());
    }

    fn describe(&self, ctx: &Ctx) -> CursorPlan {
        // The subtree an eager kernel runs itself, in the shape of its eager plan. A
        // fallback materializes it, while a scalar kernel reads its scans as runs.
        fn eager(mut operator: PlanInfo, reason: &str, materializes: bool) -> CursorPlan {
            let children = std::mem::take(&mut operator.children);
            CursorPlan {
                operator,
                materializes,
                full_input_before_output: materializes,
                growing_state: materializes,
                complete: false,
                reason: Some(reason.into()),
                children: children
                    .into_iter()
                    .map(|c| eager(c, reason, materializes))
                    .collect(),
            }
        }
        let described = |node: &Node| {
            let mut d = exec::describe(ctx, node);
            if ctx.should_redact_plan() {
                d.redact();
            }
            d.children
        };
        let children = match &self.state {
            State::EagerSubtree(Eager { node, .. }) => described(node)
                .into_iter()
                .map(|c| eager(c, "inside an eager fallback subtree", true))
                .collect(),
            State::Scalar(node) if !node.children.is_empty() => described(node)
                .into_iter()
                .map(|c| eager(c, "read by its parent", false))
                .collect(),
            State::SpatialKnn(knn) => {
                let mut d = exec::describe(ctx, knn.template());
                if ctx.should_redact_plan() {
                    d.redact();
                }
                vec![eager(d, "template run per candidate batch", false)]
            }
            _ => self.children.iter().map(|c| c.describe(ctx)).collect(),
        };
        CursorPlan {
            operator: self.info.clone(),
            materializes: self.materializes,
            full_input_before_output: self.full_input_before_output(),
            growing_state: self.growing,
            complete: false,
            reason: self.reason.clone(),
            children,
        }
    }

    /// Mark this operator and those below it as never run, for `why`, as the eager plan
    /// marks an input that its parent did not need.
    fn mark_skipped(&mut self, why: &str) {
        self.info.actual_rows = -1;
        self.info.time_ms = 0.0;
        self.info.fidelity_mut().skipped = Some(why.to_string());
        self.done = true;
        for child in &mut self.children {
            child.mark_skipped(why);
        }
    }

    fn describe_with_graph_branches(&self, ctx: &Ctx) -> Result<CursorPlan> {
        let mut plan = self.describe(ctx);
        self.add_graph_descriptions(ctx, &mut plan)?;
        Ok(plan)
    }

    fn add_graph_descriptions(&self, ctx: &Ctx, plan: &mut CursorPlan) -> Result<()> {
        if let State::GraphBranches(branches) = &self.state {
            let preparation = ctx
                .source_preparation
                .as_ref()
                .expect("checked GRAPH cursor");
            let mut held = exec::graph_diagnostics::owner(preparation)?;
            let mut children = crate::access::PreparationBuffer::new(preparation)?;
            for branch in &branches.plans.inputs {
                children.push(planned_graph_cursor(ctx, branch)?)?;
            }
            let (children, credit) = children.into_parts();
            held.merge(credit);
            plan.children = children;
            exec::PreparedDiagnostics::attach(&mut plan.operator, held);
        }
        for (operator, child) in self.children.iter().zip(&mut plan.children) {
            operator.add_graph_descriptions(ctx, child)?;
        }
        Ok(())
    }

    /// Whether this operator reads its whole input before its first output, as its plan
    /// reports both when it is described and after each pull.
    fn full_input_before_output(&self) -> bool {
        self.materializes
            || matches!(
                self.state,
                State::Fallback { .. }
                    | State::Leaf(_)
                    | State::EagerSubtree(_)
                    | State::Binary(_)
                    | State::Group(_)
                    | State::Scalar(_)
                    | State::Counts { .. }
                    | State::Blocking { .. }
                    | State::Whole(_)
                    | State::TopK(_)
                    | State::IndexTopK(_)
                    | State::VectorOrder(_)
                    | State::Text(_)
            )
            || matches!(&self.state, State::SpatialJoin(_) if self.children.len() == 2)
            || matches!(&self.state, State::PathSearch(_) if !self.children.is_empty())
            || matches!(&self.state, State::Service(service) if service.full_input_before_output())
    }

    fn update_plan(&mut self, plan: &mut CursorPlan) {
        plan.materializes = self.materializes;
        plan.full_input_before_output = self.full_input_before_output();
        if let State::Service(service) = &self.state
            && service.full_input_before_output()
            && plan.reason.is_none()
        {
            plan.reason = Some(service::BUFFERED_REASON.to_string());
        }
        plan.growing_state = self.growing;
        plan.operator.actual_rows = self.info.actual_rows;
        plan.operator.time_ms = self.info.time_ms;
        plan.complete = self.done;
        // A skipped operator never ran, and nor did anything its plan shows below it,
        // including the children that an eager kernel describes without operators.
        if let Some(why) = self.info.fidelity.as_ref().and_then(|f| f.skipped.clone()) {
            fn mark(plan: &mut CursorPlan, why: &str) {
                plan.operator.actual_rows = -1;
                plan.operator.time_ms = 0.0;
                plan.operator.fidelity_mut().skipped = Some(why.to_string());
                plan.complete = true;
                for child in &mut plan.children {
                    mark(child, why);
                }
            }
            mark(plan, &why);
            return;
        }
        if self.info.counters.is_some() {
            plan.operator.counters.clone_from(&self.info.counters);
        }
        // An expanding, whole-input, reifier-scan, or fallback-switching kernel notes its runs in its description.
        if matches!(
            self.state,
            State::Expand(_)
                | State::Whole(_)
                | State::VectorOrder(_)
                | State::IndexTopK(_)
                | State::ReifierScan { .. }
        ) && plan.operator.description != self.info.description
        {
            plan.operator.description.clone_from(&self.info.description);
        }
        fn update(info: &PlanInfo, plan: &mut CursorPlan) {
            plan.operator.actual_rows = info.actual_rows;
            plan.operator.time_ms = info.time_ms;
            plan.complete = info.actual_rows >= 0;
            if plan.operator.description != info.description {
                plan.operator.description.clone_from(&info.description);
            }
            plan.operator.counters.clone_from(&info.counters);
            plan.operator.fidelity.clone_from(&info.fidelity);
            plan.operator.cached = info.cached;
            for (info, plan) in info.children.iter().zip(&mut plan.children) {
                update(info, plan);
            }
        }
        match &self.state {
            State::Fallback {
                eager: Eager {
                    loaded: Some(_), ..
                },
                ..
            }
            | State::Leaf(Eager {
                loaded: Some(_), ..
            })
            | State::EagerSubtree(Eager {
                loaded: Some(_), ..
            }) => update(&self.info, plan),
            State::Scalar(_) if self.done => {
                for (info, plan) in self.info.children.iter().zip(&mut plan.children) {
                    update(info, plan);
                }
            }
            _ => {}
        }
        // The generic plan of an ordered top-k joins the cursor plan once it is built.
        if let State::IndexTopK(topk) = &self.state
            && plan.children.is_empty()
            && let Some(generic) = topk.generic_plan()
        {
            plan.children.push(generic.clone());
        }
        if let State::SpatialKnn(knn) = &self.state
            && let Some(tp) = &knn.template_plan
        {
            plan.children = vec![(**tp).clone()];
        }
        if let State::GraphBranches(branches) = &mut self.state {
            branches.update_plan(plan);
        }
        if let State::View(view) = &self.state
            && let Some(child) = view.rebuild_plan()
        {
            plan.children.clear();
            plan.children.push(child.clone());
        }
        for (child, plan) in self.children.iter_mut().zip(&mut plan.children) {
            child.update_plan(plan);
        }
    }

    fn restrict_count_scan(&mut self, ctx: &Ctx, key: VarId) {
        if let State::Scan(scan) = &mut self.state
            && !scan.spec.dedup
            && scan.filter.is_empty()
        {
            scan.spec.cols.retain(|(_, v)| *v == key);
            self.vars.retain(|v| *v == key);
            let kept = self.order.iter().take_while(|v| **v == key).count();
            self.order.truncate(kept);
            self.info.columns = vec![ctx.var_name(key)];
            self.info.sorted_on = vec![ctx.var_name(key)];
        }
    }

    fn count_input(&mut self, ctx: &Arc<Ctx>, options: &CursorOptions) -> Result<Option<u64>> {
        let began = Instant::now();
        let count = match &mut self.state {
            State::Merge(merge) if merge.supports_count() => merge.count(
                ctx,
                &mut self.children,
                options,
                self.count_pairs != Some(false),
            )?,
            State::Binary(binary) if binary.counts_rows(ctx) => {
                // the batches of a spilled join are bounded as the join's own are
                let cap = batch_cap(ctx, options, options.batch_rows, self.vars.len());
                let keyed = binary.counts_by_key_set(ctx, &self.children);
                let count = if keyed {
                    binary.count_by_key_set(ctx, &mut self.children, options, &self.vars, cap)?
                } else {
                    binary.count(ctx, &mut self.children, options, &self.vars, cap)?
                };
                // the plan's counters reach the cursor's plan; its description does not
                let mut counters = self.info.counters.take().unwrap_or_default();
                if keyed {
                    counters.insert("countedByKey".into(), true.into());
                }
                if let Some(spill) = &binary.spill {
                    counters.insert("spilledBytes".into(), spill.stats.written.into());
                    counters.insert("spillPartitions".into(), spill.stats.partitions.into());
                }
                self.info.counters = Some(counters);
                count
            }
            _ => return Ok(None),
        };
        self.info.time_ms += began.elapsed().as_secs_f64() * 1000.0;
        self.rows =
            usize::try_from(count).map_err(|_| Error::invalid("cursor row count overflow"))?;
        match self.count_pairs {
            None => {
                ctx.check_rows(self.rows)?;
                if !self.uncounted {
                    ctx.produced(self.rows)?;
                }
            }
            Some(true) => ctx.check_output_rows(self.rows)?,
            Some(false) => {}
        }
        self.info.actual_rows = self.rows.min(i64::MAX as usize) as i64;
        self.done = true;
        self.release_finished();
        ctx.check()?;
        Ok(Some(count))
    }

    fn next_shared(
        &mut self,
        ctx: &Arc<Ctx>,
        options: &CursorOptions,
        vars: &[VarId],
        want: usize,
    ) -> Result<SharedAttempt> {
        if self.done {
            return Ok(SharedAttempt::Ready(None));
        }
        ctx.check()?;
        let began = Instant::now();
        let mut cap = want
            .min(options.batch_rows)
            .min(crate::index::BLOCK_ROWS)
            .min((options.batch_bytes / self.vars.len().max(1).saturating_mul(8)).max(1));
        if self.count_pairs.is_none() {
            cap = row_budget_cap(ctx, self.rows, cap);
        }
        let result = match &mut self.state {
            State::Scan(scan) => {
                let result = scan.next_shared(ctx, vars, cap);
                self.done = scan.done();
                result
            }
            State::Unary(node) if matches!(node.kind, Kind::Project(_)) => {
                let result = self.children[0].next_shared(ctx, options, vars, cap);
                self.done = self.children[0].done;
                result
            }
            State::Slice {
                offset: 0,
                remaining,
            } => {
                if *remaining == Some(0) {
                    self.done = true;
                    Ok(SharedAttempt::Ready(None))
                } else {
                    let result = self.children[0].next_shared(
                        ctx,
                        options,
                        vars,
                        cap.min(remaining.unwrap_or(usize::MAX)),
                    );
                    if let Ok(SharedAttempt::Ready(Some(batch))) = &result
                        && let Some(remaining) = remaining
                    {
                        *remaining -= batch.end - batch.start;
                    }
                    self.done = *remaining == Some(0) || self.children[0].done;
                    // A slice that has all of its rows reads no more, so its input lets go
                    // of what it holds now, not when the query ends.
                    if *remaining == Some(0) {
                        self.children[0].release_finished();
                    }
                    result
                }
            }
            _ => Ok(SharedAttempt::Unsupported),
        };
        self.info.time_ms += began.elapsed().as_secs_f64() * 1000.0;
        let attempt = result?;
        if let SharedAttempt::Ready(batch) = &attempt {
            if let Some(batch) = batch {
                let rows = batch.end - batch.start;
                self.rows = self
                    .rows
                    .checked_add(rows)
                    .ok_or_else(|| Error::invalid("cursor operator row count overflow"))?;
                match self.count_pairs {
                    None => {
                        ctx.check_rows(self.rows)?;
                        if !self.uncounted {
                            ctx.produced(rows)?;
                        }
                    }
                    Some(true) => ctx.check_output_rows(self.rows)?,
                    Some(false) => {}
                }
                self.info.actual_rows = self.rows.min(i64::MAX as usize) as i64;
            } else {
                // The inputs' last rows count once the pairs are all out, as they
                // counted before the eager count admitted the pairs.
                if self.count_pairs == Some(true) {
                    ctx.check_output_rows(self.rows)?;
                }
                self.done = true;
                self.release_finished();
            }
        }
        ctx.check()?;
        Ok(attempt)
    }

    fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        options: &CursorOptions,
        want: usize,
    ) -> Result<Option<Buffer>> {
        if self.done {
            return Ok(None);
        }
        ctx.check()?;
        let began = Instant::now();
        let mut cap = batch_cap(ctx, options, want, self.vars.len());
        if self.count_pairs.is_none() {
            cap = row_budget_cap(ctx, self.rows, cap);
        }
        let result = (|| {
            let result = self.next_inner(ctx, options, cap);
            self.info.time_ms += began.elapsed().as_secs_f64() * 1000.0;
            let mut batch = result?;
            if let Some(b) = &mut batch {
                b.set_order(&self.order)?;
                #[cfg(debug_assertions)]
                self.check_order(ctx, &b.table);
                self.rows = self
                    .rows
                    .checked_add(b.table.len)
                    .ok_or_else(|| Error::invalid("cursor operator row count overflow"))?;
                match self.count_pairs {
                    None => ctx.check_rows(self.rows)?,
                    Some(true) => ctx.check_output_rows(self.rows)?,
                    Some(false) => {}
                }
                // Eager kernels already counted all their operator work during execution.
                if !self.uncounted
                    && self.count_pairs.is_none()
                    && !matches!(
                        self.state,
                        State::Fallback { .. }
                            | State::Leaf(_)
                            | State::EagerSubtree(_)
                            | State::Scalar(_)
                            | State::Counts { .. }
                            | State::Expand(_)
                    )
                {
                    ctx.produced(b.table.len)?;
                }
                // a fallback counts the rows it emitted; `materializedRows` holds its table
                self.info.actual_rows = self.rows.min(i64::MAX as usize) as i64;
            } else {
                // The inputs' last rows count once the pairs are all out, as they
                // counted before the eager count admitted the pairs.
                if self.count_pairs == Some(true) {
                    ctx.check_output_rows(self.rows)?;
                }
                self.done = true;
                self.release_finished();
            }
            ctx.check()?;
            Ok(batch)
        })();
        // Input exhaustion alone is not successful completion. A failed output
        // charge or final request check leaves this operator incomplete.
        if result.is_err() {
            self.done = false;
        }
        result
    }

    fn next_inner(
        &mut self,
        ctx: &Arc<Ctx>,
        options: &CursorOptions,
        cap: usize,
    ) -> Result<Option<Buffer>> {
        loop {
            ctx.check()?;
            let batch = match &mut self.state {
                State::Scalar(node) => {
                    let (mut output, mut info) = exec::execute_owned(ctx, node)?;
                    if ctx.should_redact_plan() {
                        info.redact();
                    }
                    // the scans a count over key runs read itself
                    self.info.children = info.children;
                    let charge = if output.lease.is_some() {
                        OwnedCharge::adopt(ctx, &mut output.lease)?
                    } else {
                        OwnedCharge::new(ctx, capacity_bytes(&output.table))?
                    };
                    debug_assert!(output.table.len <= 1);
                    self.done = true;
                    Some(Buffer {
                        table: output.table,
                        charge,
                    })
                }
                State::Counts { node, loaded, at } => {
                    if loaded.is_none() {
                        let (mut output, _) = exec::execute_owned(ctx, node)?;
                        let charge = if output.lease.is_some() {
                            OwnedCharge::adopt(ctx, &mut output.lease)?
                        } else {
                            OwnedCharge::new(ctx, capacity_bytes(&output.table))?
                        };
                        *loaded = Some(Buffer {
                            table: output.table,
                            charge,
                        });
                    }
                    let table = &loaded.as_ref().expect("loaded counts").table;
                    let batch = copy_rows(ctx, table, *at, cap)?;
                    if let Some(batch) = &batch {
                        *at += batch.table.len;
                    }
                    self.done = *at == table.len;
                    batch
                }
                State::Merge(merge) => {
                    let batch = merge.next(ctx, &mut self.children, options, &self.vars, cap)?;
                    if merge.spooled_runs > 0 {
                        let mut counters = self.info.counters.take().unwrap_or_default();
                        counters.insert("spilledBytes".into(), merge.spilled.into());
                        counters.insert("spooledRuns".into(), merge.spooled_runs.into());
                        self.info.counters = Some(counters);
                    }
                    batch
                }
                State::Binary(binary) => {
                    let batch = binary.next(ctx, &mut self.children, options, &self.vars, cap)?;
                    if let Some(spill) = &binary.spill {
                        let mut counters = self.info.counters.take().unwrap_or_default();
                        let stats = &spill.stats;
                        counters.insert("spilledBytes".into(), stats.written.into());
                        counters.insert("spillPartitions".into(), stats.partitions.into());
                        counters.insert("spillLevels".into(), stats.levels.into());
                        if stats.chunks > 0 {
                            counters.insert("spillChunks".into(), stats.chunks.into());
                        }
                        if binary.ordered {
                            counters.insert("spillMergePasses".into(), stats.merge_passes.into());
                        }
                        self.info.counters = Some(counters);
                    }
                    if batch.is_none() {
                        binary.release_working_sets();
                    }
                    batch
                }
                State::Ripple(ripple) => {
                    let batch = ripple.next(ctx, &mut self.children, options, &self.vars, cap)?;
                    if batch.is_none() {
                        ripple.release_working_sets();
                    }
                    batch
                }
                State::Group(group) => {
                    let batch = group.next(ctx, &mut self.children[0], options, &self.vars, cap)?;
                    if group.spilled > 0 {
                        let mut counters = self.info.counters.take().unwrap_or_default();
                        counters.insert("spilledBytes".into(), group.spilled.into());
                        counters.insert("spillPasses".into(), (group.passes + 1).into());
                        self.info.counters = Some(counters);
                    }
                    batch
                }
                State::RunGroup(group) => {
                    let batch = group.next(ctx, &mut self.children[0], options, &self.vars, cap)?;
                    self.done = group.done();
                    batch
                }
                State::Filter(filter) => {
                    let batch = filter.next(ctx, &mut self.children[0], options, cap)?;
                    self.done = filter.done(self.children[0].done);
                    batch
                }
                State::Walk(walk) => {
                    let batch = walk.next(ctx, &mut self.children, options, &self.vars, cap)?;
                    self.done = walk.done();
                    batch
                }
                State::Whole(whole) => {
                    let batch = whole.next(
                        ctx,
                        &mut self.children,
                        options,
                        &self.order,
                        &self.vars,
                        cap,
                    )?;
                    if let Some(counters) = &whole.counters {
                        self.info.counters = Some(counters.clone());
                    }
                    if let Some(description) = whole.description() {
                        self.info.description = description;
                    }
                    // A graph view's plan tells nothing a kernel saw of other graphs.
                    if ctx.should_redact_plan() {
                        self.info.redact();
                    }
                    self.done = whole.done();
                    batch
                }
                State::Expand(expand) => {
                    let batch = expand.next(ctx, &mut self.children, options, &self.vars, cap)?;
                    if let Some(counters) = expand.counters() {
                        self.info.counters = Some(counters.clone());
                    }
                    if let Some(description) = expand.description() {
                        self.info.description = description;
                    }
                    if ctx.should_redact_plan() {
                        self.info.redact();
                    }
                    let input = self.children.last().is_none_or(|c| c.done);
                    self.done = expand.done(input);
                    batch
                }
                State::Distinct(distinct) => {
                    let batch = match self.children[0].next(ctx, options, cap)? {
                        Some(mut buffer) => {
                            if let Some(&number) = self.vars.last() {
                                distinct.number(&mut buffer, number)?;
                            }
                            distinct.apply(ctx, &mut buffer)?;
                            Some(buffer)
                        }
                        // Rows that did not fit in memory are deduplicated last.
                        None => distinct.drain(ctx, &self.vars)?,
                    };
                    if distinct.spilled > 0 {
                        let mut counters = self.info.counters.take().unwrap_or_default();
                        counters.insert("spilledBytes".into(), distinct.spilled.into());
                        counters.insert("spillPasses".into(), (distinct.passes + 1).into());
                        self.info.counters = Some(counters);
                    }
                    self.done = self.children[0].done && !distinct.has_more();
                    match batch {
                        Some(batch) => Some(batch),
                        None if self.done => None,
                        // A batch the set emptied is still a batch.
                        None => Some(Buffer::new(ctx, &self.vars, 0)?),
                    }
                }
                State::Empty => None,
                State::Values { table, at } => {
                    let b = copy_rows(ctx, table, *at, cap)?;
                    if let Some(b) = &b {
                        *at += b.table.len;
                    }
                    self.done = *at == table.len;
                    b
                }
                State::SharedValues { table, at } => {
                    let b = copy_rows(ctx, table, *at, cap)?;
                    if let Some(b) = &b {
                        *at += b.table.len;
                    }
                    self.done = *at == table.len;
                    b
                }
                State::GraphNames { names, at } => {
                    let b = copy_rows(ctx, &names.table, *at, cap)?;
                    if let Some(b) = &b {
                        *at += b.table.len;
                    }
                    self.done = *at == names.table.len;
                    b
                }
                State::GraphBranches(branches) => {
                    let batch = branches.next(ctx, options, &self.vars, cap)?;
                    self.done = branches.at == branches.plans.inputs.len();
                    batch
                }
                State::Scan(scan) => {
                    let b = scan.next(ctx, &self.vars, cap)?;
                    self.done = scan.done();
                    b
                }
                State::PatternScan {
                    spec,
                    reader,
                    charge,
                } => {
                    let mut b = Buffer::new(ctx, &self.vars, cap)?;
                    self.done = super::patternplan::fill_scan(
                        ctx,
                        spec,
                        reader,
                        &mut b.table,
                        cap,
                        &mut |bytes| charge.resize(bytes),
                    )?;
                    b.reconcile()?;
                    Some(b)
                }
                State::ReifierScan {
                    spec,
                    reader,
                    base_desc,
                } => {
                    let mut b = Buffer::new(ctx, &self.vars, cap)?;
                    self.done = reader.fill_batch(ctx, spec, &self.vars, &mut b.table, cap)?;
                    if !ctx.should_redact_plan() {
                        self.info.description =
                            format!("{base_desc} [probed {} reifier candidates]", reader.probed);
                    }
                    b.reconcile()?;
                    Some(b)
                }
                State::MultiwayJoin { reader, charge } => {
                    let mut b = Buffer::new(ctx, &self.vars, cap)?;
                    self.done = match reader.as_mut() {
                        Some(r) => {
                            r.fill_batch(ctx, &mut b.table, cap, &mut |bytes| charge.resize(bytes))?
                        }
                        None => true,
                    };
                    if self.done {
                        *reader = None;
                        charge.resize(0)?;
                    }
                    b.reconcile()?;
                    Some(b)
                }
                State::Service(service) => {
                    let b = service.next(ctx, options, cap)?;
                    self.done = service.done();
                    b
                }
                State::PropertyFn(pf) => {
                    let b = pf.next(ctx, cap)?;
                    self.done = pf.done();
                    b
                }
                State::Text(text) => {
                    let b = text.next(ctx, cap)?;
                    self.done = text.done();
                    b
                }
                State::History(history) => {
                    let b = history.next(ctx, cap)?;
                    self.done = history.done();
                    b
                }
                State::View(view) => {
                    let b = view.next(ctx, options, cap)?;
                    self.done = view.done();
                    b
                }
                State::TopK(topk) => {
                    let b = topk.next(ctx, &mut self.children[0], options, cap)?;
                    self.done = topk.done();
                    b
                }
                State::IndexTopK(topk) => {
                    let b = topk.next(ctx, &mut self.children, options, &mut self.info, cap)?;
                    self.done = topk.done(&self.children);
                    b
                }
                State::VectorOrder(vo) => {
                    let b = vo.next(ctx, &mut self.children, options, &self.vars, cap)?;
                    if let Some(counters) = &vo.counters {
                        self.info.counters = Some(counters.clone());
                    }
                    if let Some(desc) = vo.description() {
                        self.info.description = desc;
                    }
                    self.done = vo.done(&self.children);
                    b
                }
                State::PathSearch(ps) => {
                    let b = ps.next(ctx, &mut self.children, options, cap);
                    if let Some(counters) = &ps.counters {
                        self.info.counters = Some(counters.clone());
                    }
                    let b = b?;
                    self.done = ps.done();
                    b
                }
                State::SpatialLeaf(sl) => {
                    let b = sl.next(ctx, cap)?;
                    if let Some(counters) = &sl.counters {
                        self.info.counters = Some(counters.clone());
                    }
                    self.done = sl.done();
                    b
                }
                State::SpatialJoin(sj) => {
                    let b = sj.next(ctx, &mut self.children, options, &self.vars, cap)?;
                    if let Some(counters) = &sj.counters {
                        self.info.counters = Some(counters.clone());
                    }
                    self.done = sj.done();
                    b
                }
                State::SpatialKnn(sk) => {
                    let b = sk.next(ctx, options, &self.vars, cap)?;
                    if let Some(counters) = &sk.counters {
                        self.info.counters = Some(counters.clone());
                    }
                    self.done = sk.done();
                    b
                }
                State::Blocking {
                    node,
                    loaded,
                    at,
                    external,
                } => 'blocking: {
                    if let Some(sort) = external {
                        break 'blocking sort.next(ctx, cap)?;
                    }
                    if loaded.is_none() {
                        // A sort with somewhere to spill writes sorted runs when its
                        // input outgrows memory and then merges them.
                        let mut spill = if extsort::eligible(node) {
                            extsort::External::new(ctx, node, &self.children[0].vars)
                        } else {
                            None
                        };
                        let input = match &mut spill {
                            Some(sort) => {
                                let input =
                                    extsort::load(ctx, sort, &mut self.children[0], options)?;
                                if input.is_none() {
                                    let mut counters =
                                        self.info.counters.take().unwrap_or_default();
                                    counters.insert("spilledBytes".into(), sort.written.into());
                                    counters.insert("spillRuns".into(), sort.run_count.into());
                                    counters.insert("mergePasses".into(), sort.passes.into());
                                    self.info.counters = Some(counters);
                                }
                                input
                            }
                            None => {
                                let mut input = Buffer::new(ctx, &self.children[0].vars, 0)?;
                                // The concatenated input keeps the child's order, which
                                // lets a sort on a prefix of it skip reordering.
                                input.set_order(&self.children[0].order)?;
                                // Blocking input demand is independent of the requested
                                // output prefix.
                                collect_operator_into(
                                    ctx,
                                    &mut self.children[0],
                                    options,
                                    &mut input,
                                )?;
                                Some(input)
                            }
                        };
                        let Some(mut input) = input else {
                            let mut sort = Box::new(spill.expect("a spilled sort"));
                            let batch = sort.next(ctx, cap)?;
                            *external = Some(sort);
                            break 'blocking batch;
                        };
                        // Row reordering, output copies and their index arrays can
                        // coexist with the input columns. ORDER BY charges them itself,
                        // and a Sort reserves them here before sorting.
                        if matches!(node.kind, Kind::Sort(_)) {
                            input.charge.resize(
                                capacity_bytes(&input.table)
                                    .saturating_mul(3)
                                    .saturating_add(input.table.len as u64 * 24 + 1024),
                            )?;
                        }
                        let mut report = ExprReport::default();
                        input.table = exec::apply_blocking(ctx, node, input.table, &mut report)?;
                        input.reconcile()?;
                        *loaded = Some(input);
                    }
                    let table = &loaded.as_ref().expect("loaded blocking state").table;
                    let batch = copy_rows(ctx, table, *at, cap)?;
                    if let Some(batch) = &batch {
                        *at += batch.table.len;
                    }
                    self.done = *at == table.len;
                    batch
                }
                State::Fallback { eager, scans } => {
                    if eager.loaded.is_none() {
                        let children = &mut self.children;
                        let mut collect = |i: usize| match &scans[i] {
                            Some(scan) => {
                                let (output, info) = exec::execute_owned(ctx, scan)?;
                                let table = &output.table;
                                let child = &mut children[i];
                                child.rows = table.len;
                                child.info.actual_rows = info.actual_rows;
                                child.info.time_ms = info.time_ms;
                                child.done = true;
                                Ok((output, info))
                            }
                            None => collect_input(ctx, &mut children[i], options),
                        };
                        let (output, mut info) =
                            exec::execute_with_inputs(ctx, &eager.node, &mut collect)?;
                        // The child operators describe themselves.
                        info.children.clear();
                        let buffer = load_eager(
                            ctx,
                            output,
                            info,
                            &mut self.info,
                            self.rows,
                            &self.vars,
                            &self.order,
                        )?;
                        eager.loaded = Some(buffer);
                    }
                    let batch = eager.serve(ctx, cap)?;
                    self.done = eager.served();
                    batch
                }
                State::Leaf(eager) | State::EagerSubtree(eager) => {
                    if eager.loaded.is_none() {
                        let (output, info) = exec::execute_owned(ctx, &eager.node)?;
                        let buffer = load_eager(
                            ctx,
                            output,
                            info,
                            &mut self.info,
                            self.rows,
                            &self.vars,
                            &self.order,
                        )?;
                        eager.loaded = Some(buffer);
                    }
                    let batch = eager.serve(ctx, cap)?;
                    self.done = eager.served();
                    batch
                }
                State::Unary(_)
                    if self
                        .ahead
                        .as_ref()
                        .is_some_and(|ahead| !ahead.pending.is_empty()) =>
                {
                    let ahead = self.ahead.as_mut().expect("a read-ahead");
                    let batch = ahead.pending.take_batch(ctx, cap)?;
                    self.done = ahead.pending.is_empty() && self.children[0].done;
                    batch
                }
                State::Unary(node) => {
                    // A grown demand is checked against the limits before every read, as
                    // the child's rows and the free memory change between reads.
                    let child = &self.children[0];
                    let demand = match &mut self.ahead {
                        Some(ahead) if ahead.demand > cap => {
                            if ahead_fits(ctx, child, ahead.demand) {
                                ahead.demand
                            } else {
                                ahead.demand = 0;
                                cap
                            }
                        }
                        _ => cap,
                    };
                    let grown;
                    let input_options = if demand > cap {
                        let mut wider = options.clone();
                        wider.batch_rows = demand.max(options.batch_rows);
                        grown = wider;
                        &grown
                    } else {
                        options
                    };
                    let Some(mut b) = self.children[0].next(ctx, input_options, demand)? else {
                        return Ok(None);
                    };
                    if let Kind::Project(vars) = &node.kind {
                        b.project(vars)?;
                        self.done = self.children[0].done;
                        if b.table.is_empty() && !self.done {
                            continue;
                        }
                        return Ok(Some(b));
                    }
                    if matches!(node.kind, Kind::Extend(..)) {
                        b.charge.resize(
                            capacity_bytes(&b.table)
                                .saturating_add(b.table.len as u64 * 8)
                                .saturating_add(b.table.width() as u64 * 40 + 128),
                        )?;
                    }
                    // Scratch vectors and a possible new BIND column coexist with input.
                    let scratch = OwnedCharge::new(
                        ctx,
                        b.table.len as u64 * 16 + ctx.nvars() as u64 * 16 + 128,
                    )?;
                    let mut report = ExprReport::default();
                    let reused = match (&mut self.bind_reuse, &node.kind) {
                        (Some(reuse), Kind::Extend(target, expr)) => {
                            let reused = reuse.apply(ctx, &mut b.table, *target, expr)?;
                            if reused && let Some((hits, misses)) = reuse.counters() {
                                let counters = self.info.counters.get_or_insert_default();
                                counters.insert("exprCacheHits".into(), hits.into());
                                counters.insert("exprCacheMisses".into(), misses.into());
                            }
                            reused
                        }
                        _ => false,
                    };
                    if !reused {
                        if let (Some(reuse), Kind::Extend(target, expr)) =
                            (&mut self.bind_reuse, &node.kind)
                        {
                            let reuse_ref = &*reuse;
                            let (col, eval) = exec::compute_column_controlled(
                                ctx,
                                &b.table,
                                expr,
                                &mut report,
                                |n| reuse_ref.allow_fallback_split(n, expr),
                                |n| reuse_ref.want_cost_timing(n, expr),
                            )?;
                            ctx.check()?;
                            b.table.vars.push(*target);
                            b.table.cols.push(col);
                            reuse.observe_fallback(b.table.len, eval, report.counted(), expr);
                        } else {
                            b.table = exec::apply_unary(ctx, node, b.table, &mut report)?;
                        }
                    }
                    b.reconcile()?;
                    drop(scratch);
                    self.done = self.children[0].done;
                    if self.done
                        && let Some(reuse) = &mut self.bind_reuse
                    {
                        // The pull that ends the input returns before the next one
                        // would release the operator's working sets.
                        reuse.release();
                    }
                    let mut out = Some(b);
                    if let Some(ahead) = &mut self.ahead {
                        let b = out.as_ref().expect("a filtered batch");
                        if b.table.is_empty() {
                            // Ask for four times as many rows next, when the query has
                            // no budget of produced rows and the rows fit its limits.
                            let next = demand
                                .saturating_mul(4)
                                .min(options.batch_rows.saturating_mul(AHEAD_BATCHES));
                            if ahead_fits(ctx, &self.children[0], next) {
                                ahead.demand = next;
                            }
                        } else {
                            ahead.demand = 0;
                            if b.table.len > cap {
                                // The rows past the demand wait for the next pulls.
                                let first = copy_rows(ctx, &b.table, 0, cap)?;
                                ahead
                                    .pending
                                    .set_at(out.take().expect("a filtered batch"), cap);
                                self.done = false;
                                out = first;
                            }
                        }
                    }
                    out
                }
                State::Slice { offset, remaining } => {
                    if *remaining == Some(0) {
                        self.done = true;
                        return Ok(None);
                    }
                    let needed = remaining.map_or(cap, |n| n.saturating_add(*offset).min(cap));
                    let Some(mut b) = self.children[0].next(ctx, options, needed)? else {
                        return Ok(None);
                    };
                    let skip = (*offset).min(b.table.len);
                    *offset -= skip;
                    let n = remaining.map_or(b.table.len - skip, |r| r.min(b.table.len - skip));
                    b.slice_in_place(skip, n)?;
                    if let Some(r) = remaining {
                        *r -= n;
                    }
                    self.done = *remaining == Some(0) || self.children[0].done;
                    // A slice that has all of its rows reads no more, so its input lets go
                    // of what it holds now, not when the query ends.
                    if *remaining == Some(0) {
                        self.children[0].release_finished();
                    }
                    Some(b)
                }
                State::Union { at } => {
                    if *at == self.children.len() {
                        self.done = true;
                        return Ok(None);
                    }
                    match self.children[*at].next(ctx, options, cap)? {
                        Some(mut b) => {
                            b.project(&self.vars)?;
                            if self.children[*at].done {
                                *at += 1;
                            }
                            self.done = *at == self.children.len();
                            Some(b)
                        }
                        None => {
                            *at += 1;
                            continue;
                        }
                    }
                }
            };
            match batch {
                Some(b) if b.table.is_empty() && !self.done => continue,
                Some(b) if b.table.is_empty() => return Ok(None),
                b => return Ok(b),
            }
        }
    }
}

/// A charged buffer awaiting batch-by-batch delivery, handing itself off zero-copy when
/// the entire buffer fits in one pull and otherwise slicing via [`copy_rows`].
#[derive(Default)]
struct PendingBuffer {
    buf: Option<Buffer>,
    at: usize,
}

impl PendingBuffer {
    #[inline]
    fn is_empty(&self) -> bool {
        self.buf.is_none()
    }

    #[inline]
    fn set(&mut self, buf: Buffer) {
        self.buf = Some(buf);
        self.at = 0;
    }

    #[inline]
    fn set_at(&mut self, buf: Buffer, at: usize) {
        if at >= buf.table.len {
            self.clear();
        } else {
            self.buf = Some(buf);
            self.at = at;
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.buf = None;
        self.at = 0;
    }

    #[inline]
    fn take_batch(&mut self, ctx: &Arc<Ctx>, cap: usize) -> Result<Option<Buffer>> {
        let Some(buffer) = &self.buf else {
            return Ok(None);
        };
        if self.at == 0 && buffer.table.len <= cap {
            return Ok(self.buf.take());
        }
        let batch = copy_rows(ctx, &buffer.table, self.at, cap)?;
        self.at += batch.as_ref().map_or(0, |b| b.table.len);
        if self.at >= buffer.table.len {
            self.clear();
        }
        Ok(batch)
    }
}

/// Append every batch of `child` into `input`.
fn collect_operator_into(
    ctx: &Arc<Ctx>,
    child: &mut Operator,
    options: &CursorOptions,
    input: &mut Buffer,
) -> Result<()> {
    while let Some(batch) = child.next(ctx, options, options.batch_rows)? {
        merge::append(ctx, input, &batch.table, 0..batch.table.len)?;
    }
    Ok(())
}

/// Read every batch of `child` into one charged buffer.
fn collect_operator(
    ctx: &Arc<Ctx>,
    child: &mut Operator,
    options: &CursorOptions,
) -> Result<Buffer> {
    let mut input = Buffer::new(ctx, &child.vars, 0)?;
    collect_operator_into(ctx, child, options, &mut input)?;
    Ok(input)
}

/// Pull up to `cap` rows from a resumable reader into a charged [`Buffer`], doubling
/// column capacity from `min(cap, 64)` as rows arrive so small results avoid over-reserving.
/// Returns `(buffer, ended)` before final buffer reconciliation so callers release an
/// exhausted reader before reconciling output credit.
fn pull_growing_batch(
    ctx: &Arc<Ctx>,
    vars: &[VarId],
    cap: usize,
    checked_reconcile: bool,
    mut step: impl FnMut(&mut Table, usize) -> Result<bool>,
) -> Result<(Buffer, bool)> {
    let want = cap.max(1);
    let width = vars.len();
    let mut b = Buffer::new(ctx, vars, want.min(64))?;
    let mut ended = false;
    while b.table.len < want {
        let target = if b.table.len == 0 {
            want.min(64)
        } else {
            b.table.len.saturating_mul(2).min(want)
        };
        if target > b.table.cols.first().map_or(target, Vec::capacity) {
            let new_bytes = (target as u64)
                .saturating_mul(width as u64 * 8)
                .max(target as u64 * 8 * u64::from(width == 0))
                .saturating_add(width as u64 * 4);
            b.charge
                .resize(b.charge.bytes().saturating_add(new_bytes))?;
            if checked_reconcile {
                for (chunk_idx, chunk) in b.table.cols.chunks_mut(4096).enumerate() {
                    if chunk_idx > 0 {
                        ctx.check()?;
                    }
                    for col in chunk {
                        if col.capacity() < target {
                            col.reserve_exact(target - col.len());
                        }
                    }
                }
                b.reconcile_checked(ctx)?;
            } else {
                for col in &mut b.table.cols {
                    if col.capacity() < target {
                        col.reserve_exact(target - col.len());
                    }
                }
                b.reconcile()?;
            }
        }
        ended = step(&mut b.table, target)?;
        if ended {
            break;
        }
    }
    Ok((b, ended))
}

/// Collect a child cursor's output as the input table of an eager operator. The table
/// keeps the order of its operator, and its charge passes to the eager operator, which
/// holds its input tables while it runs.
fn collect_input(
    ctx: &Arc<Ctx>,
    child: &mut Operator,
    options: &CursorOptions,
) -> Result<(super::table::Materialized<'static>, PlanInfo)> {
    let mut input = Buffer::new(ctx, &child.vars, 0)?;
    input.set_order(&child.order)?;
    collect_operator_into(ctx, child, options, &mut input)?;
    input.set_order(&child.order)?;
    let info = child.info.clone();
    Ok((
        super::table::Materialized::with_owned(input.table, input.charge)?,
        info,
    ))
}

fn copy_rows(ctx: &Arc<Ctx>, table: &Table, at: usize, cap: usize) -> Result<Option<Buffer>> {
    let n = cap.min(table.len.saturating_sub(at));
    if n == 0 {
        return Ok(None);
    }
    let mut b = Buffer::new(ctx, &table.vars, n)?;
    for (to, from) in b.table.cols.iter_mut().zip(&table.cols) {
        to.extend_from_slice(&from[at..at + n]);
    }
    b.table.len = n;
    b.reconcile()?;
    Ok(Some(b))
}

struct Scan {
    spec: ScanSpec,
    ranges: Vec<(Key, Key, bool)>,
    at: usize,
    position: Option<Key>,
    last: Option<Key>,
    filter: Vec<super::expr::Expr>,
    /// the variable of the range filter
    var: VarId,
    base_checked: bool,
    base: Option<BaseScan>,
}

/// A scan's position inside the blocks of an immutable snapshot, kept between reads so
/// that a read resumes at its row instead of seeking a whole key again.
///
/// The scan holds its decoded block only during a read. Between reads it keeps a
/// [`WeakBlock`](crate::index::WeakBlock), which leaves the columns to the block cache,
/// and the next read takes them back, or decodes the block again when the cache has
/// dropped it. Nothing it keeps between reads is query memory, so the scan charges no
/// block and runs the same way under every budget. A scan that kept its block charged
/// it at a whole block's columns, about 1 MiB, from its first read on, and a query that
/// had room for that charge could then be refused memory that a smaller budget, under
/// which the scan seeked each batch, left free (roadmap item 1039).
///
/// [`Scan::next_shared`] hands out batches that keep the block itself, charged by its
/// decoded columns. Only the root of a cursor asks for them, and only with room for a
/// whole block's columns. While it reads such a block, the scan keeps the block and its
/// charge between reads too, so a writer that drops each batch before it pulls the next
/// does not charge the block again for every batch. The charge ends when the scan
/// leaves the block, reads it as owned rows, or ends, and when the last batch handed out
/// from it drops. A cursor stopped inside such a block keeps it charged until the cursor
/// is closed.
struct BaseScan {
    /// read-ahead over the blocks of the current range
    ahead: crate::index::ReadAhead,
    next: usize,
    end: usize,
    /// the block being read, held only during a read
    block: Option<crate::index::Block>,
    /// between reads, a handle on the block that does not keep it, none while the block
    /// is shared
    parked: Option<crate::index::WeakBlock>,
    /// the columns the block was read with
    wanted: crate::index::ColMask,
    row: usize,
    row_end: usize,
    /// the block being read with its charge, while the scan hands out batches that keep it
    shared: Option<Arc<SharedBlock>>,
}

impl BaseScan {
    fn new() -> Self {
        Self {
            ahead: Default::default(),
            next: 0,
            end: 0,
            block: None,
            parked: None,
            wanted: 0,
            row: 0,
            row_end: 0,
            shared: None,
        }
    }

    /// Start reading `block`. A handle on it that does not keep it is made only when a
    /// read stops inside it, so a block read whole in one read makes none.
    fn set_block(&mut self, block: crate::index::Block) {
        self.parked = None;
        self.block = Some(block);
    }

    /// The block is read to its end, or has none of the rows asked for.
    fn clear_block(&mut self) {
        self.block = None;
        self.parked = None;
        self.shared = None;
    }

    /// Remember the block being read by a handle that does not keep it, once per block.
    fn remember_block(&mut self) {
        if self.parked.is_none()
            && let Some(block) = &self.block
        {
            self.parked = Some(block.downgrade());
        }
    }

    /// Let go of the block between reads, keeping the handle on it.
    fn park(&mut self) {
        self.remember_block();
        self.block = None;
        debug_assert!(
            self.row == self.row_end || self.shared.is_some() || self.parked.is_some(),
            "a scan stopped inside a block without a way back to it"
        );
    }

    /// Stop sharing the block being read, taking it back as the block of the read. While
    /// it shares a block the scan keeps no weak handle on it, since the shared block keeps
    /// it, so a scan that goes on inside the block takes it back here, and the next
    /// [`park`](Self::park) makes the handle.
    fn unshare(&mut self) {
        if let Some(shared) = self.shared.take()
            && self.block.is_none()
        {
            self.block = Some(shared.block.clone());
        }
    }

    /// Take back the block of the last read, from the cache or by decoding it again.
    fn unpark(&mut self, ctx: &Ctx, index: &crate::index::PermIndex) -> Result<()> {
        if self.block.is_some() {
            return Ok(());
        }
        let Some(parked) = &self.parked else {
            return Ok(());
        };
        self.block = Some(match parked.upgrade() {
            Some(block) => block,
            None => {
                let block = ctx.snap.cache.get_cols(index, self.next - 1, self.wanted)?;
                self.parked = Some(block.downgrade());
                block
            }
        });
        Ok(())
    }
    /// Ensure a block (or active shared block) is loaded for `[lo, hi]`. Returns `false`
    /// when `[lo, hi]` has no more blocks, resetting the range cursor for the next range.
    fn ensure_block(
        &mut self,
        ctx: &Ctx,
        index: &crate::index::PermIndex,
        lo: Key,
        hi: Key,
        mask: crate::index::ColMask,
    ) -> Result<bool> {
        if self.next == 0 && self.end == 0 && self.block.is_none() {
            (self.next, self.end) = index.key_block_range(&lo, &hi);
        }
        if self.block.is_none() && self.shared.is_none() {
            if self.next == self.end {
                self.next = 0;
                self.end = 0;
                self.ahead = Default::default();
                return Ok(false);
            }
            let metadata = &index.blocks[self.next];
            let whole = metadata.first >= lo && metadata.last <= hi;
            let columns = |b: usize| {
                let m = &index.blocks[b];
                if m.first >= lo && m.last <= hi {
                    mask
                } else {
                    mask | crate::index::bound_cols(&lo, &hi)
                }
            };
            let wanted = columns(self.next);
            let block = match ctx.snap.cache.get_cols_cached(index, self.next, wanted) {
                Some(block) => block,
                None => {
                    let hint =
                        self.ahead
                            .before(index, &ctx.snap.cache, self.next, self.end, &columns);
                    ctx.snap
                        .cache
                        .get_cols_hinted(index, self.next, wanted, hint)?
                }
            };
            (self.row, self.row_end) = if whole {
                (0, block.len())
            } else {
                block.key_range(&lo, &hi)
            };
            self.next += 1;
            self.wanted = wanted;
            self.set_block(block);
        }
        Ok(true)
    }
}

impl Scan {
    fn new(spec: ScanSpec, range: Option<&RangeSpec>) -> Self {
        let ranges = match range {
            None => vec![(pad(&spec.prefix, 0), pad(&spec.prefix, u64::MAX), true)],
            Some(range) => range
                .ranges
                .iter()
                .map(|r| {
                    (
                        exec::range_key_bound(&spec.prefix, r.lo, 0),
                        exec::range_key_bound(&spec.prefix, r.hi, u64::MAX),
                        r.exact,
                    )
                })
                .collect(),
        };
        Self {
            spec,
            ranges,
            at: 0,
            position: None,
            last: None,
            filter: range.map_or_else(Vec::new, |r| r.filter.clone()),
            var: range.map_or(0, |r| r.var),
            base_checked: false,
            base: None,
        }
    }

    fn done(&self) -> bool {
        self.at == self.ranges.len()
    }

    /// Whether the scan reads blocks of the base index directly, keeping its position
    /// inside a block. A captured empty delta never changes, so the choice is made at the
    /// first read and holds for the scan.
    fn reads_base(&mut self, ctx: &Ctx) -> bool {
        if !self.base_checked {
            self.base_checked = true;
            if ctx.snap.delta.is_empty() {
                self.base = Some(BaseScan::new());
            }
        }
        self.base.is_some()
    }

    fn next_shared(&mut self, ctx: &Arc<Ctx>, vars: &[VarId], cap: usize) -> Result<SharedAttempt> {
        if self.done() {
            return Ok(SharedAttempt::Ready(None));
        }
        if !ctx.snap.delta.is_empty()
            || self.spec.dedup
            || !self.spec.eqs.is_empty()
            || !self.filter.is_empty()
            || self.ranges.iter().any(|r| !r.2)
            || vars.len() > 4
        {
            return Ok(SharedAttempt::Unsupported);
        }
        let mut columns = [0; 4];
        for (column, var) in columns.iter_mut().zip(vars) {
            let Some((source, _)) = self.spec.cols.iter().find(|(_, v)| v == var) else {
                return Ok(SharedAttempt::Unsupported);
            };
            *column = *source;
        }
        if !self.reads_base(ctx) {
            return Ok(SharedAttempt::Unsupported);
        }
        // The base scan is borrowed in place rather than moved out and back for the read.
        let Scan {
            spec,
            ranges,
            at,
            base,
            ..
        } = self;
        let base = base.as_mut().expect("checked base scan");
        let result = if base.shared.is_some() {
            Ok(())
        } else {
            base.unpark(ctx, ctx.snap.perm(spec.perm))
        }
        .and_then(|()| Self::next_shared_base(ctx, spec, ranges, at, vars, columns, cap, base));
        base.park();
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn next_shared_base(
        ctx: &Arc<Ctx>,
        spec: &ScanSpec,
        ranges: &[(Key, Key, bool)],
        at: &mut usize,
        vars: &[VarId],
        columns: [usize; 4],
        cap: usize,
        base: &mut BaseScan,
    ) -> Result<SharedAttempt> {
        let index = ctx.snap.perm(spec.perm);
        let mask = exec::scan_mask(spec);
        while *at < ranges.len() {
            ctx.check()?;
            let (lo, hi, _) = ranges[*at];
            if !base.ensure_block(ctx, index, lo, hi, mask)? {
                *at += 1;
                continue;
            }
            if base.row == base.row_end {
                base.clear_block();
                continue;
            }
            let block = match &base.shared {
                Some(shared) => &shared.block,
                None => base.block.as_ref().expect("loaded immutable block"),
            };
            // Only the rows of this batch are checked, so a small demand does not read
            // the graph column of the whole block.
            let end = base.row_end.min(base.row.saturating_add(cap));
            if !exec::block_passes(spec, block, base.row, end) {
                // No row of the batch was consumed: the owned path resumes from it, with
                // the block taken back from the shared one.
                base.unshare();
                return Ok(SharedAttempt::Unsupported);
            }
            // The batches of one block share it and one charge of its decoded columns,
            // which last while any of them is held.
            let bytes = block.decoded_bytes() + 512;
            let batch = match &base.shared {
                Some(shared) => {
                    let shared = shared.clone();
                    SharedBatch {
                        shared,
                        columns,
                        start: base.row,
                        end,
                        _charge: OwnedCharge::new(ctx, 512)?,
                    }
                }
                None => {
                    // Leave room for consumers' decoding scratch and an owned fallback.
                    // The room asked for is a whole block's columns, whatever this block
                    // decoded, so that sharing starts at the budgets it always did and
                    // never holds more than it did there.
                    let output_bytes =
                        cap as u64 * (vars.len() as u64 * 8 + 16) + ctx.nvars() as u64 * 16 + 4096;
                    let room = crate::index::BLOCK_ROWS as u64 * 32 + 512;
                    if ctx.memory_remaining() < room.saturating_add(output_bytes) {
                        return Ok(SharedAttempt::Unsupported);
                    }
                    let Ok(charge) = OwnedCharge::new(ctx, bytes) else {
                        return Ok(SharedAttempt::Unsupported);
                    };
                    // The batch's own charge comes before the block moves, so a refusal
                    // leaves the scan holding its block.
                    let batch_charge = OwnedCharge::new(ctx, 512)?;
                    // The batches take the scan's handle on the block, which the scan
                    // would let go of at the end of this read anyway. While the block is
                    // shared the scan keeps it through the shared block and needs no weak
                    // handle, and a batch that ends the block leaves the scan none.
                    let shared = Arc::new(SharedBlock {
                        block: base.block.take().expect("loaded immutable block"),
                        _charge: charge,
                    });
                    if end < base.row_end {
                        base.shared = Some(shared.clone());
                    }
                    SharedBatch {
                        shared,
                        columns,
                        start: base.row,
                        end,
                        _charge: batch_charge,
                    }
                }
            };
            base.row = end;
            if base.row == base.row_end {
                base.clear_block();
                if base.next == base.end {
                    *at += 1;
                    base.next = 0;
                    base.end = 0;
                    base.ahead = Default::default();
                }
            }
            return Ok(SharedAttempt::Ready(Some(batch)));
        }
        Ok(SharedAttempt::Ready(None))
    }

    fn visit(
        &mut self,
        ctx: &Ctx,
        columns: &[usize],
        key: Key,
        out: &mut Buffer,
        cap: usize,
        step: &mut ScanStep,
    ) -> Result<bool> {
        step.visited += 1;
        if step.visited.is_multiple_of(1024) {
            ctx.check()?;
        }
        step.next = successor(key);
        if !exec::scan_row_accepts(&self.spec, &key) {
            return Ok(true);
        }
        let mut projection = [0u64; 4];
        for (i, &column) in columns.iter().enumerate() {
            projection[i] = key[column];
        }
        if self.spec.dedup && self.last == Some(projection) {
            return Ok(true);
        }
        if self.spec.dedup {
            self.last = Some(projection);
        }
        for (column, &source) in out.table.cols.iter_mut().zip(columns) {
            column.push(Id(key[source]));
        }
        out.table.len += 1;
        if out.table.len == cap {
            step.stopped = true;
            return Ok(false);
        }
        Ok(true)
    }

    fn next_base(
        &mut self,
        ctx: &Arc<Ctx>,
        vars: &[VarId],
        cap: usize,
        base: &mut BaseScan,
    ) -> Result<Option<Buffer>> {
        let (lo, hi, exact) = self.ranges[self.at];
        let index = ctx.snap.perm(self.spec.perm);
        let columns = vars
            .iter()
            .map(|v| self.spec.cols.iter().find(|(_, x)| x == v).unwrap().0)
            .collect::<Vec<_>>();
        let mut out = Buffer::new(ctx, vars, cap)?;
        let mask = exec::scan_mask(&self.spec);
        let mut step = ScanStep::default();
        while out.table.len < cap {
            ctx.check()?;
            if !base.ensure_block(ctx, index, lo, hi, mask)? {
                self.at += 1;
                break;
            }
            let block = base.block.as_ref().unwrap();
            let end = base.row_end.min(base.row + cap - out.table.len);
            if !self.spec.dedup && exec::block_passes(&self.spec, block, base.row, end) {
                exec::extend_from_block(
                    &mut out.table,
                    block,
                    columns.iter().copied(),
                    base.row,
                    end,
                );
                base.row = end;
            } else {
                while base.row < base.row_end && out.table.len < cap {
                    let mut key = block.key(base.row);
                    key[..self.spec.prefix.len()].copy_from_slice(&self.spec.prefix);
                    base.row += 1;
                    self.visit(ctx, &columns, key, &mut out, cap, &mut step)?;
                }
            }
            if base.row == base.row_end {
                base.clear_block();
            }
        }
        if !exact && !out.table.is_empty() {
            exec::apply_range_filter(ctx, &mut out.table, self.var, &self.filter)?;
        }
        out.reconcile()?;
        ctx.check()?;
        Ok(Some(out))
    }

    fn next(&mut self, ctx: &Arc<Ctx>, vars: &[VarId], cap: usize) -> Result<Option<Buffer>> {
        if self.done() {
            return Ok(None);
        }
        if self.reads_base(ctx) {
            let mut base = self.base.take().expect("checked base scan");
            // Owned rows do not keep the block, so its charge for shared batches ends.
            base.unshare();
            let result = base
                .unpark(ctx, ctx.snap.perm(self.spec.perm))
                .and_then(|()| self.next_base(ctx, vars, cap, &mut base));
            base.park();
            self.base = Some(base);
            return result;
        }
        let (lo, hi, exact) = self.ranges[self.at];
        let start = self.position.unwrap_or(lo);
        let mut b = Buffer::new(ctx, vars, cap)?;
        let columns: Vec<usize> = vars
            .iter()
            .map(|v| {
                self.spec
                    .cols
                    .iter()
                    .find(|(_, var)| var == v)
                    .expect("scan output variable")
                    .0
            })
            .collect();
        let mut step = ScanStep::default();
        // Resume requires the complete lexicographic key. Only the last copied
        // row needs its key reconstructed when a block passes every predicate.
        ctx.snap
            .scan_between(self.spec.perm, start, hi, |chunk| match chunk {
                Chunk::Row(key) => self.visit(ctx, &columns, key, &mut b, cap, &mut step),
                Chunk::Block(block, start, end) => {
                    if !self.spec.dedup && exec::block_passes(&self.spec, block, start, end) {
                        let end = end.min(start + cap - b.table.len);
                        if end > start {
                            exec::extend_from_block(
                                &mut b.table,
                                block,
                                columns.iter().copied(),
                                start,
                                end,
                            );
                            step.visited += end - start;
                            step.next = successor(block.key(end - 1)).filter(|key| *key <= hi);
                            ctx.check()?;
                        }
                        if b.table.len == cap {
                            step.stopped = true;
                            return Ok(false);
                        }
                        return Ok(true);
                    }
                    for row in start..end {
                        if !self.visit(ctx, &columns, block.key(row), &mut b, cap, &mut step)? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                }
            })?;
        let ScanStep { stopped, next, .. } = step;
        let next = next.filter(|key| *key <= hi);
        if stopped && next.is_some() {
            self.position = next;
        } else {
            self.at += 1;
            self.position = None;
        }
        if !exact && !b.table.is_empty() {
            exec::apply_range_filter(ctx, &mut b.table, self.var, &self.filter)?;
        }
        ctx.check()?;
        b.reconcile()?;
        Ok(Some(b))
    }
}

#[derive(Default)]
struct ScanStep {
    visited: usize,
    stopped: bool,
    next: Option<Key>,
}

fn successor(mut key: Key) -> Option<Key> {
    for column in (0..4).rev() {
        if key[column] != u64::MAX {
            key[column] += 1;
            key[column + 1..].fill(0);
            return Some(key);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn unconfigured_cursor(
        query: &str,
        max_rows_produced: Option<u64>,
    ) -> (Result<QueryCursor>, Arc<AtomicUsize>) {
        use super::super::callback_guard_tests::{prepare_unconfigured, unconfigured};
        let parsed = super::super::parse_query(query, None, &[]).unwrap();
        let (mut ctx, opens) = unconfigured();
        if let Some(limit) = max_rows_produced {
            ctx.max_rows_produced = limit;
        }
        let prepared = prepare_unconfigured(&parsed, ctx, true);
        let levels = prepared.plan_depth;
        let cursor = from_prepared(
            prepared,
            &parsed,
            query,
            &QueryOptions::default(),
            &CursorOptions {
                fallback: FallbackPolicy::RejectMaterialization,
                ..Default::default()
            },
            Instant::now(),
            0.0,
            0.0,
            levels,
            QueryKind::Select,
        )
        .map(|(cursor, _, _)| cursor);
        (cursor, opens)
    }

    #[test]
    fn callback_guard_exists_fails_before_a_cursor_emits_rows() {
        use super::super::callback_guard_tests::{EXISTS_QUERY, assert_unconfigured};
        let (cursor, opens) = unconfigured_cursor(EXISTS_QUERY, None);
        let mut cursor = cursor.unwrap();
        let result = cursor.next_batch();
        assert_eq!(opens.load(Ordering::Relaxed), 0);
        let error = match result {
            Err(error) => error,
            Ok(Some(batch)) => panic!(
                "unexpected batch of {} rows starting with {:?}",
                batch.len(),
                batch
                    .term(0, 0)
                    .unwrap()
                    .as_ref()
                    .map(|value| value.as_term())
            ),
            Ok(None) => panic!("the cursor finished without an error"),
        };
        assert_unconfigured(error);
        assert_eq!(cursor.status(), CursorStatus::Failed);
        assert_eq!(cursor.stats().emitted_rows, 0);
    }

    #[test]
    fn callback_guard_cursor_preserves_the_refusal_at_its_produced_row_limit() {
        use super::super::callback_guard_tests::{EXISTS_QUERY, assert_unconfigured};
        let (cursor, opens) = unconfigured_cursor(EXISTS_QUERY, Some(1));
        let mut cursor = cursor.unwrap();
        let error = cursor.next_batch().err().expect("a refusal on first pull");
        assert_eq!(opens.load(Ordering::Relaxed), 0);
        assert_eq!(cursor.status(), CursorStatus::Failed);
        assert_eq!(cursor.stats().emitted_rows, 0);
        assert_unconfigured(error);
    }

    #[test]
    fn callback_guard_cursor_allows_untaken_exists_and_expression_fallback() {
        use super::super::callback_guard_tests::FALLBACK_QUERY;
        let (cursor, opens) = unconfigured_cursor(FALLBACK_QUERY, None);
        let mut cursor = cursor.unwrap();
        let batch = cursor.next_batch().unwrap().unwrap();
        assert_eq!(batch.len(), 1);
        for (column, expected) in [true, false].into_iter().enumerate() {
            let term = batch.term(0, column).unwrap().unwrap();
            assert_eq!(
                term.as_term(),
                &Term::Literal(oxrdf::Literal::from(expected))
            );
        }
        assert!(cursor.next_batch().unwrap().is_none());
        assert_eq!(opens.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn callback_guard_cursor_still_checks_other_exists_patterns_for_materialization() {
        use super::super::callback_guard_tests::{prepare_unconfigured, unconfigured};
        #[derive(Debug)]
        struct LegacyViews;
        impl super::super::viewsvc::ViewSource for LegacyViews {
            fn read_view(
                &self,
                _: &super::super::viewsvc::ViewRead<'_>,
            ) -> Result<super::super::viewsvc::ViewRows> {
                unreachable!("the strict cursor refuses the legacy view before reading it")
            }
        }
        let query = "SELECT ?b WHERE {
            BIND(COALESCE(
                EXISTS { <urn:s> <urn:callback> ?x },
                EXISTS { SERVICE <urn:x-sparkles:view#read> { [] <urn:x-sparkles:view#name> \"v\" ; <urn:x-sparkles:view#bind> ?y } }
            ) AS ?b)
        }";
        let parsed = super::super::parse_query(query, None, &[]).unwrap();
        let (mut ctx, opens) = unconfigured();
        ctx.views = Some(Arc::new(LegacyViews));
        let prepared = prepare_unconfigured(&parsed, ctx, true);
        let levels = prepared.plan_depth;
        let cursor = from_prepared(
            prepared,
            &parsed,
            query,
            &QueryOptions::default(),
            &CursorOptions {
                fallback: FallbackPolicy::RejectMaterialization,
                ..Default::default()
            },
            Instant::now(),
            0.0,
            0.0,
            levels,
            QueryKind::Select,
        );
        assert!(
            matches!(cursor, Err(Error::Unsupported(message)) if message.starts_with("cursor requires materialization at Bind"))
        );
        assert_eq!(opens.load(Ordering::Relaxed), 0);
    }

    fn collected_values(
        width: usize,
        rows: usize,
    ) -> (
        Arc<Ctx>,
        super::super::table::Materialized<'static>,
        Arc<super::super::pool::QueryPool>,
        Id,
    ) {
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let pool = super::super::pool::QueryPool::new(2 << 20);
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 4 << 20;
        ctx.set_grant(Some(Arc::new(pool.empty_grant())));
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let value = if width == 0 {
            Id::UNDEF
        } else {
            ctx.intern_term(&Term::Literal(oxrdf::Literal::new_simple_literal(
                "retained local value ".repeat(4),
            )))
        };
        ctx.check_memory_failure().unwrap();
        let vars: Vec<_> = (0..width).map(|i| ctx.var(&format!("v{i}"))).collect();
        let mut table = Table::new(vars.clone());
        for _ in 0..rows {
            table.push_row(&vec![value; width]);
        }
        let node = Node::leaf(
            Kind::Values(table),
            vars,
            rows as f64,
            "owned values".into(),
        );
        let plan = OwnedCharge::new(&ctx, plan_bytes(&node)).unwrap();
        let mut child = Operator::build(&ctx, node, FallbackPolicy::RejectMaterialization).unwrap();
        let (output, info) = collect_input(&ctx, &mut child, &CursorOptions::default()).unwrap();
        drop(child);
        drop(plan);
        drop(info);
        (ctx, output, pool, value)
    }

    /// A pulled input whose operators do not keep the planner's order is sorted into it,
    /// and the sorted copy and its order list stay within the output's owned credit.
    #[test]
    fn pulled_rows_sorted_into_the_planned_order_keep_their_credit() {
        use crate::store::{Store, StoreOptions};
        for rows in [1usize, 3] {
            let store = Store::in_memory(StoreOptions::default());
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = 4 << 20;
            let ctx = Arc::new(ctx);
            ctx.attach_owner();
            let a = ctx.var("a");
            let b = ctx.var("b");
            let mut table = Table::new(vec![a, b]);
            for i in 0..rows {
                let v = Id::from_i64((rows - i) as i64).unwrap();
                table.push_row(&[v, v]);
            }
            // the rows hold no order, which the planner's node claims
            table.sorted.clear();
            let mut node = Node::leaf(
                Kind::Values(table),
                vec![a, b],
                rows as f64,
                "unordered values".into(),
            );
            node.sorted = vec![a, b];
            let (out, _, ended) = pull(&ctx, &node, 10).unwrap();
            assert!(ended);
            assert_eq!(out.table.len, rows);
            assert_eq!(out.table.sorted, vec![a, b]);
            let first = Id::from_i64(1).unwrap();
            assert_eq!(out.table.get(0, 0), first);
        }
    }

    /// A pull whose sort into the planned order is refused after its operators ran
    /// keeps the plan as far as it ran, as a failure while they run does.
    #[test]
    fn a_pull_refused_after_its_input_ran_keeps_its_plan() {
        use crate::store::{Store, StoreOptions};
        const ROWS: usize = 20_000;
        let store = Store::in_memory(StoreOptions::default());
        // a context of `limit` KiB and unordered values, which the node claims are
        // ordered when `ordered`
        let setup = |limit: u64, ordered: bool| {
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = limit << 10;
            let ctx = Arc::new(ctx);
            ctx.attach_owner();
            let a = ctx.var("a");
            let b = ctx.var("b");
            let mut table = Table::new(vec![a, b]);
            for i in 0..ROWS {
                let v = Id::from_i64((ROWS - i) as i64).unwrap();
                table.push_row(&[v, v]);
            }
            table.sorted.clear();
            let mut node = Node::leaf(
                Kind::Values(table),
                vec![a, b],
                ROWS as f64,
                "unordered values".into(),
            );
            if ordered {
                node.sorted = vec![a, b];
            }
            (ctx, node)
        };
        let mut sort_refused = 0;
        for limit in (64..4096).step_by(16) {
            let (ctx, node) = setup(limit, false);
            if pull(&ctx, &node, ROWS).is_err() {
                continue;
            }
            // the input runs within this budget, and only the sort can refuse
            let (ctx, node) = setup(limit, true);
            if pull(&ctx, &node, ROWS).is_ok() {
                break;
            }
            let failed = ctx
                .take_failed(&node)
                .expect("a pull refused after its input ran keeps its plan");
            assert_eq!(failed.actual_rows, ROWS as i64);
            assert!(failed.fidelity().incomplete);
            sort_refused += 1;
        }
        assert!(sort_refused > 0, "no budget refused the sort alone");
    }

    #[test]
    fn collected_plain_cursor_input_keeps_actual_credit_and_context() {
        let (ctx, output, pool, value) = collected_values(1, 1024);
        // On the old ordinary collection path this is the intended first failure,
        // after a successful real collection, rather than a refused input fixture.
        let bytes = output
            .lease
            .as_ref()
            .expect("collected input owns its credit")
            .bytes;
        assert!(bytes >= super::super::algosvc::table_capacity(&output.table).unwrap());
        assert!(ctx.live_bytes() >= bytes);
        assert_eq!(output.table.len, 1024);
        assert_eq!(output.table.get(0, 0), value);
        assert_eq!(output.table.get(1023, 0), value);
        let weak = Arc::downgrade(&ctx);
        drop(ctx);
        assert!(pool.granted() > 0);
        let retained = weak
            .upgrade()
            .expect("collected table retains its actual context");
        let decoder = super::super::output::OutputBudget::new(retained.clone());
        let term = decoder.decode(value).unwrap().unwrap();
        assert_eq!(
            term.as_term(),
            &Term::Literal(oxrdf::Literal::new_simple_literal(
                "retained local value ".repeat(4)
            ))
        );
        drop(term);
        drop(decoder);
        drop(retained);
        drop(output);
        assert!(weak.upgrade().is_none());
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn collected_zero_width_input_retains_nonempty_rows_and_credit() {
        let (ctx, output, pool, _) = collected_values(0, 3);
        assert_eq!(output.table.width(), 0);
        assert_eq!(output.table.len, 3);
        assert!(output.lease.as_ref().unwrap().bytes >= 3 * 8 + 128);
        let weak = Arc::downgrade(&ctx);
        drop(ctx);
        assert!(weak.upgrade().is_some());
        assert!(pool.granted() > 0);
        drop(output);
        assert!(weak.upgrade().is_none());
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn collected_input_refuses_foreign_credit_adoption_without_releasing_backing() {
        use crate::store::{Store, StoreOptions};
        let (ctx, mut output, pool, value) = collected_values(1, 16);
        let store = Store::in_memory(StoreOptions::default());
        let mut receiver = Ctx::new(store.snapshot());
        receiver.enable_cursor_accounting().unwrap();
        let held = receiver.charge(0).unwrap();
        let bytes = output.lease.as_ref().unwrap().bytes;
        let live = ctx.live_bytes();
        let granted = pool.granted();
        assert!(held.adopt(&mut output.lease).is_err());
        assert_eq!(output.lease.as_ref().unwrap().bytes, bytes);
        assert_eq!(ctx.live_bytes(), live);
        assert_eq!(pool.granted(), granted);
        assert_eq!(output.table.get(0, 0), value);
        drop(held);
        drop(output);
        drop(ctx);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn materialized_input_refuses_insufficient_owned_credit_without_leak() {
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let charge = OwnedCharge::new(&ctx, 0).unwrap();
        let mut table = Table::new(vec![ctx.var("v")]);
        table.push_row(&[Id::UNDEF]);
        let before = ctx.live_bytes();
        assert!(super::super::table::Materialized::with_owned(table, charge).is_err());
        assert_eq!(ctx.live_bytes(), before);
        assert_eq!(Arc::strong_count(&ctx), 1);
    }

    #[test]
    fn grouping_releases_an_exhausted_hash_join_working_set() {
        use crate::sparql::plan::{Agg, JoinAlgo};
        use crate::store::{Store, StoreOptions};
        use spargebra::algebra::AggregateFunction;

        const ROWS: usize = 65_536;
        const GROUPS: usize = 64;
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 16 << 20;
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let join = ctx.var("join");
        let key = ctx.var("key");
        let value = ctx.var("value");
        let count = ctx.var("count");
        let mut left = Table::new(vec![join, key]);
        let mut right = Table::new(vec![join, value]);
        for row in 0..ROWS {
            let id = Id::from_i64(row as i64).unwrap();
            left.push_row(&[id, Id::from_i64((row % GROUPS) as i64).unwrap()]);
            right.push_row(&[id, Id::from_i64((row + 7) as i64).unwrap()]);
        }
        let mut hash = Node::leaf(
            Kind::Join {
                algo: JoinAlgo::Hash,
                keys: vec![join],
            },
            vec![join, key, value],
            ROWS as f64,
            "linear unique-key fixture".into(),
        );
        hash.children = vec![
            Node::leaf(
                Kind::Values(left),
                vec![join, key],
                ROWS as f64,
                "left".into(),
            ),
            Node::leaf(
                Kind::Values(right),
                vec![join, value],
                ROWS as f64,
                "right".into(),
            ),
        ];
        let mut node = Node::leaf(
            Kind::Group {
                keys: vec![key],
                aggs: vec![(
                    count,
                    Agg {
                        func: AggregateFunction::Count,
                        expr: None,
                        distinct: false,
                        fold: None,
                        registered: None,
                    },
                )],
            },
            vec![key, count],
            GROUPS as f64,
            "64 exact groups".into(),
        );
        node.children = vec![hash];
        // Literal input storage is still owned by the plan, just as in QueryCursor.
        let _plan = OwnedCharge::new(&ctx, plan_bytes(&node)).unwrap();
        let retained_plan = ctx.live_bytes();
        let mut root = Operator::build(&ctx, node, FallbackPolicy::RejectMaterialization).unwrap();
        let mut plan = root.describe(&ctx);
        let options = CursorOptions::default();
        let batch = root
            .next(&ctx, &options, options.batch_rows)
            .unwrap()
            .unwrap();
        assert_eq!(batch.table.len, GROUPS);
        for group in 0..GROUPS {
            assert_eq!(
                batch.table.cols[0][group],
                Id::from_i64(group as i64).unwrap()
            );
            assert_eq!(
                batch.table.cols[1][group],
                Id::from_i64((ROWS / GROUPS) as i64).unwrap()
            );
        }
        assert!(
            ctx.live_bytes() <= retained_plan + (256 << 10),
            "the completed join still holds its large input/index: live={}, plan={retained_plan}",
            ctx.live_bytes(),
        );
        // Keep the output batch alive while terminal calls and metadata are checked.
        assert!(
            root.next(&ctx, &options, options.batch_rows)
                .unwrap()
                .is_none()
        );
        assert!(root.next(&ctx, &options, 1).unwrap().is_none());
        root.update_plan(&mut plan);
        let join_plan = &plan.children[0];
        assert_eq!(join_plan.operator.operator, "HashJoin");
        assert_eq!(join_plan.operator.actual_rows, ROWS as i64);
        assert!(join_plan.full_input_before_output);
        assert!(join_plan.complete);
        assert_eq!(batch.table.len, GROUPS);
    }

    #[cfg(unix)]
    fn evicted_skipped_read_ahead_column(mode: &str) {
        use crate::index::{
            BLOCK_ROWS, BlockCache, Perm, advice_page_size, read_ahead_fixture,
            read_ahead_reference,
        };
        use crate::store::{Store, StoreOptions};
        let (_dir, idx) = read_ahead_fixture(6);
        let store = Store::in_memory(StoreOptions::default());
        let mut snapshot = (*store.snapshot()).clone();
        drop(store);
        Arc::get_mut(&mut snapshot.generation)
            .expect("owned fixture generation")
            .perms[Perm::Spo.index()] = idx;
        snapshot.cache = Arc::new(BlockCache::new(64 << 20));
        let ctx = Arc::new(Ctx::new(Arc::new(snapshot)));
        let var = ctx.var("s");
        let spec = ScanSpec {
            perm: Perm::Spo,
            prefix: vec![],
            cols: vec![(1, var)],
            eqs: vec![],
            graph: super::super::plan::GraphFilter::All,
            graph_col: 3,
            dedup: false,
            src: None,
        };
        let index = ctx.snap.perm(Perm::Spo);
        ctx.snap.cache.get_cols(index, 1, 2).unwrap();
        let before = ctx.snap.cache.misses();
        let target = index.blocks[1].offset as usize + index.blocks[1].col_len[0] as usize;
        let target_end = target + index.blocks[1].col_len[1] as usize;
        assert!(target_end - target > 128 << 10);
        assert!(target_end - target > advice_page_size());
        assert!(index.blocks[0].col_len[2] > 64 << 10);
        assert!(index.blocks[1].col_len[2] > 64 << 10);
        let expected = read_ahead_reference(6 * BLOCK_ROWS);
        let trace = index.trace_hints();
        let mut scan = Scan::new(spec, None);
        let mut n = 0;
        loop {
            let rows = if mode == "shared" {
                match scan.next_shared(&ctx, &[var], BLOCK_ROWS).unwrap() {
                    SharedAttempt::Ready(Some(batch)) => {
                        for &id in &batch.shared.block.cols[1][batch.start..batch.end] {
                            assert_eq!(id, expected[n as usize]);
                            n += 1;
                        }
                        batch.end - batch.start
                    }
                    SharedAttempt::Ready(None) => break,
                    _ => panic!("shared fixture unexpectedly declined"),
                }
            } else {
                let vars = if mode == "count" { &[][..] } else { &[var][..] };
                let Some(buffer) = scan.next(&ctx, vars, BLOCK_ROWS).unwrap() else {
                    break;
                };
                if mode == "count" {
                    n += buffer.table.len as u64;
                } else {
                    for id in &buffer.table.cols[0] {
                        assert_eq!(id.0, expected[n as usize]);
                        n += 1;
                    }
                }
                buffer.table.len
            };
            if n == BLOCK_ROWS as u64 {
                assert!(
                    !trace
                        .spans()
                        .iter()
                        .any(|&(a, z)| a < target_end && z > target),
                    "fixture accidentally hinted skipped block"
                );
                ctx.snap.cache.evict_column(index, 1, 1);
            }
            if rows == 0 {
                break;
            }
        }
        assert_eq!(n, 6 * BLOCK_ROWS as u64);
        assert_eq!(ctx.snap.cache.misses() - before, 6);
        let spans = trace.spans();
        eprintln!(
            "{mode} target=({target},{target_end}), page={}, misses={}, rows={n}, target advice={:?}",
            advice_page_size(),
            ctx.snap.cache.misses() - before,
            spans
                .iter()
                .filter(|&&(a, z)| a < target_end && z > target)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            spans.iter().any(|&(a, z)| a < target_end && z > target),
            crate::index::io_hints(),
            "{mode}: an evicted column requires fallback advice when hints are enabled"
        );
        assert_eq!(
            crate::index::advice_covers_span(&spans, (target, target_end)),
            crate::index::io_hints(),
            "{mode}: complete evicted column needs advice"
        );
        if !crate::index::io_hints() {
            assert!(spans.is_empty());
        }
    }

    /// A scan of base blocks read in batches much smaller than a block: rows, decoded
    /// columns and the bytes it charges, with the block cache `fill` or read-through.
    #[cfg(unix)]
    fn small_batch_base_scan(fill: bool) -> (u64, u64, u64) {
        use crate::index::{
            BLOCK_ROWS, BlockCache, Perm, read_ahead_fixture, read_ahead_reference,
        };
        use crate::store::{Store, StoreOptions};
        let (_dir, idx) = read_ahead_fixture(3);
        let store = Store::in_memory(StoreOptions::default());
        let mut snapshot = (*store.snapshot()).clone();
        drop(store);
        Arc::get_mut(&mut snapshot.generation)
            .expect("owned fixture generation")
            .perms[Perm::Spo.index()] = idx;
        let cache = BlockCache::new(64 << 20);
        snapshot.cache = Arc::new(if fill { cache } else { cache.read_through() });
        let ctx = Arc::new(Ctx::new(Arc::new(snapshot)));
        let var = ctx.var("s");
        let spec = ScanSpec {
            perm: Perm::Spo,
            prefix: vec![],
            cols: vec![(1, var)],
            eqs: vec![],
            graph: super::super::plan::GraphFilter::All,
            graph_col: 3,
            dedup: false,
            src: None,
        };
        let expected = read_ahead_reference(3 * BLOCK_ROWS);
        let before = ctx.snap.cache.misses();
        let mut scan = Scan::new(spec, None);
        let mut n = 0;
        while let Some(buffer) = scan.next(&ctx, &[var], 1000).unwrap() {
            for id in &buffer.table.cols[0] {
                assert_eq!(id.0, expected[n]);
                n += 1;
            }
        }
        assert_eq!(n, 3 * BLOCK_ROWS);
        (n as u64, ctx.snap.cache.misses() - before, ctx.mem_peak())
    }

    /// A scan that switches between shared batches and owned rows inside a block, with
    /// the shared batches dropped or held and a view that keeps no blocks, returns every
    /// row once and in order. A scan keeps no weak handle on a block it shares, so every
    /// switch to owned rows takes the block back from the shared one (roadmap item 1063).
    /// Rows of another graph inside the first block make a shared read decline there.
    #[cfg(unix)]
    #[test]
    fn base_scan_switches_between_shared_and_owned_rows_inside_a_block() {
        use crate::index::{BLOCK_ROWS, BlockCache, Perm, PermIndex, PermWriter};
        use crate::store::{Store, StoreOptions};
        let rows = 2 * BLOCK_ROWS + 1_000;
        let other = |i: usize| i == 1_001 || (5_000..5_003).contains(&i) || i == BLOCK_ROWS + 7_777;
        let dir = tempfile::tempdir().unwrap();
        let mut writer = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        for i in 0..rows as u64 {
            let graph = if other(i as usize) { 9 } else { 0 };
            writer.push([i, i * 3 + 1, 0, graph]).unwrap();
        }
        writer.finish(dir.path(), Perm::Spo).unwrap();
        let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        let expected = (0..rows)
            .filter(|&i| !other(i))
            .map(|i| i as u64 * 3 + 1)
            .collect::<Vec<_>>();
        for (fill, keep) in [(false, false), (false, true), (true, false), (true, true)] {
            let store = Store::in_memory(StoreOptions::default());
            let mut snapshot = (*store.snapshot()).clone();
            drop(store);
            Arc::get_mut(&mut snapshot.generation)
                .expect("owned fixture generation")
                .perms[Perm::Spo.index()] = idx.clone();
            let cache = BlockCache::new(64 << 20);
            snapshot.cache = Arc::new(if fill { cache } else { cache.read_through() });
            let ctx = Arc::new(Ctx::new(Arc::new(snapshot)));
            let var = ctx.var("o");
            let spec = ScanSpec {
                perm: Perm::Spo,
                prefix: vec![],
                cols: vec![(1, var)],
                eqs: vec![],
                graph: super::super::plan::GraphFilter::One(0),
                graph_col: 3,
                dedup: false,
                src: None,
            };
            let mut scan = Scan::new(spec, None);
            let mut seen = Vec::new();
            let mut held = None;
            let (mut shared, mut owned) = (0, 0);
            for step in 0.. {
                if scan.done() {
                    break;
                }
                let cap = [1_000, 3, 4_096, 777][step % 4];
                // Every third read asks for owned rows, the others for shared batches.
                let attempt = if step % 3 == 2 {
                    SharedAttempt::Unsupported
                } else {
                    scan.next_shared(&ctx, &[var], cap).unwrap()
                };
                match attempt {
                    SharedAttempt::Ready(Some(batch)) => {
                        shared += 1;
                        let column = &batch.shared.block.cols[batch.columns[0]];
                        seen.extend_from_slice(&column[batch.start..batch.end]);
                        held = keep.then_some(batch);
                    }
                    SharedAttempt::Ready(None) => break,
                    SharedAttempt::Unsupported => {
                        let Some(buffer) = scan.next(&ctx, &[var], cap).unwrap() else {
                            break;
                        };
                        owned += 1;
                        seen.extend(buffer.table.cols[0].iter().map(|id| id.0));
                    }
                }
            }
            drop(held);
            assert!(shared > 10 && owned > 10, "{shared} shared, {owned} owned");
            assert_eq!(seen.len(), expected.len(), "fill {fill}, keep {keep}");
            assert!(
                seen == expected,
                "fill {fill}, keep {keep}: rows out of order"
            );
        }
    }

    /// A shared read that declines right after a partial shared batch, before any owned
    /// read made a weak handle, leaves its row unconsumed and the block in the scan, and
    /// the owned read that follows returns the remaining rows once and in order, also when
    /// the view keeps no blocks and the earlier batch was dropped (roadmap item 1063).
    #[cfg(unix)]
    #[test]
    fn base_scan_declining_while_it_shares_a_block_resumes_at_its_row() {
        use crate::index::{BLOCK_ROWS, BlockCache, Perm, PermIndex, PermWriter};
        use crate::store::{Store, StoreOptions};
        let rows = BLOCK_ROWS + 500;
        let other = |i: usize| i == 1_005;
        let dir = tempfile::tempdir().unwrap();
        let mut writer = PermWriter::create(dir.path(), Perm::Spo).unwrap();
        for i in 0..rows as u64 {
            let graph = if other(i as usize) { 9 } else { 0 };
            writer.push([i, i * 3 + 1, 0, graph]).unwrap();
        }
        writer.finish(dir.path(), Perm::Spo).unwrap();
        let idx = PermIndex::open(dir.path(), Perm::Spo).unwrap();
        let expected = (0..rows)
            .filter(|&i| !other(i))
            .map(|i| i as u64 * 3 + 1)
            .collect::<Vec<_>>();
        for (fill, keep) in [(false, false), (false, true), (true, false)] {
            let store = Store::in_memory(StoreOptions::default());
            let mut snapshot = (*store.snapshot()).clone();
            drop(store);
            Arc::get_mut(&mut snapshot.generation)
                .expect("owned fixture generation")
                .perms[Perm::Spo.index()] = idx.clone();
            let cache = BlockCache::new(64 << 20);
            snapshot.cache = Arc::new(if fill { cache } else { cache.read_through() });
            let ctx = Arc::new(Ctx::new(Arc::new(snapshot)));
            let var = ctx.var("o");
            let spec = ScanSpec {
                perm: Perm::Spo,
                prefix: vec![],
                cols: vec![(1, var)],
                eqs: vec![],
                graph: super::super::plan::GraphFilter::One(0),
                graph_col: 3,
                dedup: false,
                src: None,
            };
            let mut scan = Scan::new(spec, None);
            let ids = |batch: &SharedBatch| {
                batch.shared.block.cols[batch.columns[0]][batch.start..batch.end].to_vec()
            };
            let SharedAttempt::Ready(Some(first)) = scan.next_shared(&ctx, &[var], 1_000).unwrap()
            else {
                panic!("the first read shares its block");
            };
            let mut seen = ids(&first);
            let held = keep.then_some(first);
            let base = scan.base.as_ref().unwrap();
            assert!(base.shared.is_some() && base.parked.is_none() && base.block.is_none());
            assert_eq!(base.row, 1_000);
            assert!(matches!(
                scan.next_shared(&ctx, &[var], 10).unwrap(),
                SharedAttempt::Unsupported
            ));
            let base = scan.base.as_ref().unwrap();
            assert_eq!(base.row, 1_000, "the declined read consumed rows");
            assert!(base.shared.is_none() && base.parked.is_some());
            drop(held);
            let owned = scan.next(&ctx, &[var], 2_000).unwrap().unwrap();
            seen.extend(owned.table.cols[0].iter().map(|id| id.0));
            while !scan.done() {
                match scan.next_shared(&ctx, &[var], 4_096).unwrap() {
                    SharedAttempt::Ready(Some(batch)) => seen.extend(ids(&batch)),
                    SharedAttempt::Ready(None) => break,
                    SharedAttempt::Unsupported => panic!("no other row declines"),
                }
            }
            assert!(
                seen == expected,
                "fill {fill}, keep {keep}: rows lost or repeated"
            );
        }
    }

    /// Between batches a scan keeps its block through the cache, without a charge, and
    /// decodes each block once (roadmap item 1039).
    #[cfg(unix)]
    #[test]
    fn base_scan_charges_no_block_and_decodes_each_once() {
        let (_, misses, peak) = small_batch_base_scan(true);
        assert_eq!(misses, 3, "one column of each of three blocks");
        assert!(
            peak < crate::index::BLOCK_ROWS as u64 * 8,
            "the scan charged a block: peak {peak}"
        );
    }

    /// A view that keeps no blocks drops the block between batches, and the scan decodes
    /// it again at the row it reached.
    #[cfg(unix)]
    #[test]
    fn base_scan_decodes_a_dropped_block_again_at_its_row() {
        let (_, misses, peak) = small_batch_base_scan(false);
        assert!(
            misses > 3,
            "the read-through view kept a block: {misses} misses"
        );
        assert!(peak < crate::index::BLOCK_ROWS as u64 * 8, "peak {peak}");
    }

    /// Cost per batch of a scan over three blocks: shared batches of 4,096 rows with each
    /// held while the next is taken, as the response writer does with more than one Rayon
    /// worker, and with each dropped first, as it does with one, then owned batches of
    /// 4,096 rows and of whole blocks. Run with --ignored --nocapture in release.
    #[cfg(unix)]
    #[test]
    #[ignore]
    fn shared_batch_cost_bench() {
        use crate::index::{BLOCK_ROWS, BlockCache, Perm, read_ahead_fixture};
        use crate::store::{Store, StoreOptions};
        let (_dir, idx) = read_ahead_fixture(3);
        let store = Store::in_memory(StoreOptions::default());
        let mut snapshot = (*store.snapshot()).clone();
        drop(store);
        Arc::get_mut(&mut snapshot.generation)
            .expect("owned fixture generation")
            .perms[Perm::Spo.index()] = idx;
        snapshot.cache = Arc::new(BlockCache::new(64 << 20));
        let ctx = Arc::new(Ctx::new(Arc::new(snapshot)));
        let var = ctx.var("s");
        let spec = || ScanSpec {
            perm: Perm::Spo,
            prefix: vec![],
            cols: vec![(1, var)],
            eqs: vec![],
            graph: super::super::plan::GraphFilter::All,
            graph_col: 3,
            dedup: false,
            src: None,
        };
        let shared = |passes: usize, keep: bool| {
            let started = Instant::now();
            let mut batches = 0u64;
            for _ in 0..passes {
                let mut scan = Scan::new(spec(), None);
                let mut held = None;
                loop {
                    match scan.next_shared(&ctx, &[var], 4096).unwrap() {
                        SharedAttempt::Ready(Some(batch)) => {
                            batches += 1;
                            if keep {
                                held = Some(batch);
                            }
                        }
                        SharedAttempt::Ready(None) => break,
                        _ => panic!("declined"),
                    }
                }
                drop(held);
            }
            (
                started.elapsed().as_nanos() as f64 / batches as f64,
                batches,
            )
        };
        let owned = |passes: usize, cap: usize| {
            let started = Instant::now();
            let mut batches = 0u64;
            for _ in 0..passes {
                let mut scan = Scan::new(spec(), None);
                while let Some(buffer) = scan.next(&ctx, &[var], cap).unwrap() {
                    if buffer.table.is_empty() {
                        break;
                    }
                    batches += 1;
                }
            }
            (
                started.elapsed().as_nanos() as f64 / batches as f64,
                batches,
            )
        };
        let best = |name: &str, run: &dyn Fn(usize) -> (f64, u64), passes: usize| {
            run(passes / 10);
            let mut best = f64::MAX;
            for _ in 0..7 {
                let (ns, batches) = run(passes);
                best = best.min(ns);
                eprintln!("{name}: {ns:.1} ns over {batches} batches");
            }
            eprintln!("BEST {name} {best:.1} ns per batch, {BLOCK_ROWS} rows a block");
        };
        best("shared-4096", &|p| shared(p, true), 2000);
        best("shared-turn", &|p| shared(p, false), 2000);
        best("owned-4096", &|p| owned(p, 4096), 500);
        best("owned-block", &|p| owned(p, BLOCK_ROWS), 100);
    }

    #[cfg(unix)]
    #[test]
    fn shared_cursor_eviction_restores_read_ahead() {
        evicted_skipped_read_ahead_column("shared");
    }
    #[cfg(unix)]
    #[test]
    fn owned_cursor_eviction_restores_read_ahead() {
        evicted_skipped_read_ahead_column("owned");
    }
    #[cfg(unix)]
    #[test]
    fn count_cursor_eviction_restores_read_ahead() {
        evicted_skipped_read_ahead_column("count");
    }

    /// The decision table of automatic execution for groupings, counts over OPTIONAL
    /// and MINUS among them: a cursor from [`AUTO_GROUP_ROWS`] estimated input rows on,
    /// whether results are cached or not, and eager below it or with an operator the
    /// cursor runs eagerly.
    #[test]
    fn automatic_execution_streams_groupings_over_large_inputs() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s> <urn:p> 1; <urn:q> 2 . <urn:t> <urn:p> 3 . <urn:u> <urn:q> 4 .".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let cases = [
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a OPTIONAL {?s <urn:q> ?b}}",
                true,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a MINUS {?s <urn:q> ?b}}",
                true,
            ),
            (
                "SELECT ?a (AVG(?b) AS ?m) {?s <urn:p> ?a ; <urn:q> ?b} GROUP BY ?a ORDER BY DESC(?m) LIMIT 3",
                true,
            ),
            (
                "SELECT ?a (COUNT(*) AS ?n) {?s <urn:p> ?a FILTER EXISTS {?s <urn:q> ?b}} GROUP BY ?a",
                true,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a FILTER NOT EXISTS {?s <urn:q> ?b . FILTER NOT EXISTS {?b <urn:p> ?s}}}",
                true,
            ),
            // an EXISTS answered from a key set in BIND, and in the condition of an
            // OPTIONAL that the cursor merges on a single key with pair-condition testing,
            // but not of one that hashes, shares multiple keys, or has observable effects
            (
                "SELECT ?e (COUNT(*) AS ?n) {?s <urn:p> ?a BIND(EXISTS {?s <urn:q> ?b} AS ?e)} GROUP BY ?e",
                true,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a OPTIONAL {?s <urn:q> ?b FILTER EXISTS {?b <urn:p> ?c}}}",
                true,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?x <urn:p> ?s OPTIONAL {?s <urn:q> ?b FILTER EXISTS {?b <urn:p> ?c}}}",
                false,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a OPTIONAL {?s <urn:q> ?a FILTER EXISTS {?a <urn:p> ?c}}}",
                false,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a OPTIONAL {?s <urn:q> ?b FILTER(RAND() > 0.5 || EXISTS {?b <urn:p> ?c})}}",
                false,
            ),
            // and one inside a larger expression, an aggregate argument or an ORDER BY
            // key, answered from a key set or per distinct key
            (
                "SELECT ?e (COUNT(*) AS ?n) {?s <urn:p> ?a BIND(IF(EXISTS {?s <urn:q> ?b}, 1, 0) AS ?e)} GROUP BY ?e",
                true,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a FILTER(?a = 1 || NOT EXISTS {?s <urn:q> ?b})}",
                true,
            ),
            (
                "SELECT ?a (SUM(IF(EXISTS {?s <urn:q> ?b}, 1, 0)) AS ?n) {?s <urn:p> ?a} GROUP BY ?a",
                true,
            ),
            (
                "SELECT ?a (COUNT(?c) AS ?n) {?s <urn:p> ?a OPTIONAL {?s <urn:q> ?c}} GROUP BY ?a ORDER BY DESC(EXISTS {?a <urn:q> ?b}) ?a",
                true,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a FILTER(?a = 1 || EXISTS {SERVICE <http://example.org/sparql> {?s ?p ?o}})}",
                false,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a FILTER EXISTS {SERVICE <http://example.org/sparql> {?s ?p ?o}}}",
                false,
            ),
            (
                "SELECT (COUNT(*) AS ?n) {?s <urn:p> ?a FILTER EXISTS {?s <urn:q> ?b FILTER EXISTS {?b <urn:p> ?c FILTER EXISTS {?c <urn:p> ?d FILTER EXISTS {?d <urn:p> ?e FILTER EXISTS {?e <urn:p> ?f}}}}}}",
                true,
            ),
        ];
        for (q, streams) in cases {
            let q = super::super::parse_query(q, None, &[]).unwrap();
            for no_cache in [true, false] {
                for (est, large) in [
                    (1_000.0, false),
                    (AUTO_GROUP_ROWS - 1.0, false),
                    (AUTO_GROUP_ROWS, true),
                    (1_000_000.0, true),
                    (f64::INFINITY, false),
                ] {
                    let options = QueryOptions {
                        no_cache,
                        optimizations: Some(super::super::ctx::Optimizations {
                            half_join_lower: false,
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    let mut p =
                        super::super::prepare_query(store.snapshot(), &q, &options, None, None)
                            .unwrap();
                    let mut group = &mut p.node;
                    while !matches!(group.kind, Kind::Group { .. }) {
                        group = &mut group.children[0];
                    }
                    fn scale(node: &mut Node, est: f64) {
                        node.est = est;
                        for child in &mut node.children {
                            scale(child, est);
                        }
                    }
                    scale(&mut group.children[0], est);
                    group.est = 10.0;
                    assert_eq!(
                        auto_streaming(&p.ctx, &p.node, p.kind, &Default::default()).unwrap(),
                        streams && large,
                        "{q}: no_cache {no_cache}, {est} rows"
                    );
                }
            }
        }
    }

    #[test]
    fn automatic_admission_requires_the_measured_shared_scan_conditions() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s> <urn:p> 1 .".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let q = super::super::parse_query("SELECT ?s ?o {?s <urn:p> ?o}", None, &[]).unwrap();
        let prepare = |snapshot, options: &QueryOptions| {
            let mut prepared =
                super::super::prepare_query(snapshot, &q, options, None, None).unwrap();
            // Exercise policy thresholds without allocating a million-row fixture.
            prepared.node.est = 1_000_000.0;
            prepared
        };
        let p = prepare(store.snapshot(), &Default::default());
        let options = CursorOptions::default();
        assert!(auto_streaming(&p.ctx, &p.node, p.kind, &options).unwrap());
        // a scan streams from the measured size on
        let mut small = prepare(store.snapshot(), &Default::default());
        small.node.est = AUTO_SCAN_ROWS;
        assert!(auto_streaming(&small.ctx, &small.node, small.kind, &options).unwrap());
        small.node.est = AUTO_SCAN_ROWS - 1.0;
        assert!(!auto_streaming(&small.ctx, &small.node, small.kind, &options).unwrap());
        small.node.est = f64::INFINITY;
        assert!(!auto_streaming(&small.ctx, &small.node, small.kind, &options).unwrap());
        assert!(
            !auto_streaming(
                &p.ctx,
                &p.node,
                p.kind,
                &CursorOptions {
                    batch_rows: 1,
                    ..options.clone()
                }
            )
            .unwrap()
        );
        assert!(
            !auto_streaming(
                &p.ctx,
                &p.node,
                p.kind,
                &CursorOptions {
                    batch_bytes: 8,
                    ..options.clone()
                }
            )
            .unwrap()
        );
        assert!(
            !auto_streaming(
                &p.ctx,
                &p.node,
                p.kind,
                &CursorOptions {
                    batch_rows: usize::MAX,
                    batch_bytes: usize::MAX,
                    ..options
                }
            )
            .unwrap()
        );
        let low = prepare(
            store.snapshot(),
            &QueryOptions {
                max_memory_bytes: Some(1_000_000),
                ..Default::default()
            },
        );
        assert!(!auto_streaming(&low.ctx, &low.node, low.kind, &Default::default()).unwrap());
        // A scan expected to pass a row budget stays eager, so that the budget fails it
        // before any output.
        for budget in [
            QueryOptions {
                max_rows: Some(999_999),
                ..Default::default()
            },
            QueryOptions {
                max_rows_produced: Some(999_999),
                ..Default::default()
            },
        ] {
            let capped = prepare(store.snapshot(), &budget);
            assert!(
                !auto_streaming(&capped.ctx, &capped.node, capped.kind, &Default::default())
                    .unwrap()
            );
        }
        let roomy = prepare(
            store.snapshot(),
            &QueryOptions {
                max_rows: Some(1_000_000),
                max_rows_produced: Some(1_000_000),
                ..Default::default()
            },
        );
        assert!(auto_streaming(&roomy.ctx, &roomy.node, roomy.kind, &Default::default()).unwrap());
        super::super::update::update(
            &store,
            "INSERT DATA {<urn:new> <urn:p> 2}",
            &Default::default(),
        )
        .unwrap();
        let changed = prepare(store.snapshot(), &Default::default());
        assert!(
            !auto_streaming(
                &changed.ctx,
                &changed.node,
                changed.kind,
                &Default::default()
            )
            .unwrap()
        );
        // A retained immutable context stays admissible after a concurrent write.
        assert!(auto_streaming(&p.ctx, &p.node, p.kind, &Default::default()).unwrap());
    }

    /// The decision table of spill admission (X08 §6.8): a query streams when it may
    /// spill, reads an immutable snapshot, has only cursor operators and is expected
    /// to hold more than half its memory budget eagerly.
    #[test]
    fn automatic_admission_streams_a_product_whose_cursor_state_fits_without_spill() {
        use super::super::plan::JoinAlgo;
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s> <urn:p> 1 . <urn:s> <urn:q> <urn:f> .".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        // BSBM BI q4's shape: two groupings joined, one over a NOT EXISTS above a
        // Cartesian product of offers and features
        let q4 = "SELECT * {
            { SELECT ?f (COUNT(?o) AS ?n) {
                ?s <urn:p> ?o . { SELECT DISTINCT ?f { ?x <urn:q> ?f } }
                FILTER NOT EXISTS { ?s <urn:q> ?f } } GROUP BY ?f }
            { SELECT ?f (COUNT(?y) AS ?m) { ?y <urn:q> ?f } GROUP BY ?f } }";
        let sort = "SELECT ?s ?o { ?s <urn:p> ?o } ORDER BY ?o";
        // every scan and grouping holds 1,000 rows, and a product the rows of both
        // inputs, so only the product is large
        fn estimate(node: &mut Node) -> f64 {
            let kids: Vec<f64> = node.children.iter_mut().map(estimate).collect();
            node.est = match &node.kind {
                Kind::Join {
                    algo: JoinAlgo::Cross,
                    ..
                } => kids.iter().product(),
                Kind::Group { .. } => 1_000.0,
                _ if kids.is_empty() => 1_000.0,
                _ => kids.iter().copied().fold(0.0, f64::max),
            };
            node.est
        }
        let decide = |q: &str, memory: u64| {
            let q = super::super::parse_query(q, None, &[]).unwrap();
            let options = QueryOptions {
                max_memory_bytes: Some(memory),
                ..Default::default()
            };
            let mut p =
                super::super::prepare_query(store.snapshot(), &q, &options, None, None).unwrap();
            estimate(&mut p.node);
            auto_streaming(&p.ctx, &p.node, p.kind, &Default::default()).unwrap()
        };
        // a product of a million rows is about 24 MB eagerly, more than half of 32 MiB,
        // while the cursor keeps a thousand features, the key set and the groups
        assert!(decide(q4, 32 << 20));
        // when eager execution fits, it stays eager
        assert!(!decide(q4, 1 << 30));
        // a full sort keeps all of its rows in the cursor too, so without spill it stays
        // eager
        assert!(!decide(sort, 32 << 20));
        // the same product under aggregates that keep more than a row per group: a
        // DISTINCT aggregate keeps its distinct input rows and GROUP_CONCAT its text, so
        // neither is admitted on the memory estimate
        let memory = |q: &str| {
            let q = super::super::parse_query(q, None, &[]).unwrap();
            let options = QueryOptions {
                max_memory_bytes: Some(32 << 20),
                ..Default::default()
            };
            let mut p =
                super::super::prepare_query(store.snapshot(), &q, &options, None, None).unwrap();
            estimate(&mut p.node);
            memory_admitted(
                &p.ctx,
                &p.node,
                Some(&p.pattern),
                "",
                p.kind,
                &Default::default(),
                None,
            )
            .unwrap()
        };
        let counted = "SELECT ?f (COUNT(?o) AS ?n) { ?s <urn:p> ?o . ?x <urn:q> ?f } GROUP BY ?f";
        assert!(memory(counted));
        // EXISTS patterns without a key set that share no variable with the rows keep
        // one answer each, so four of them do not take the cursor's room
        assert!(memory(
            "SELECT ?f (COUNT(?o) AS ?n) { ?s <urn:p> ?o . ?x <urn:q> ?f \
             FILTER EXISTS { { ?a <urn:q> ?b } UNION { ?a <urn:p> ?b } } \
             FILTER EXISTS { { ?c <urn:q> ?d } UNION { ?c <urn:p> ?d } } \
             FILTER EXISTS { { ?e <urn:q> ?g } UNION { ?e <urn:p> ?g } } \
             FILTER EXISTS { { ?h <urn:q> ?i } UNION { ?h <urn:p> ?i } } } GROUP BY ?f"
        ));
        assert!(!memory(
            "SELECT ?f (COUNT(DISTINCT ?o) AS ?n) { ?s <urn:p> ?o . ?x <urn:q> ?f } GROUP BY ?f"
        ));
        assert!(!memory(
            "SELECT ?f (GROUP_CONCAT(?o) AS ?n) { ?s <urn:p> ?o . ?x <urn:q> ?f } GROUP BY ?f"
        ));
        // a BIND that generates a term per row of the product keeps a term per row
        assert!(!memory(
            "SELECT ?u { ?s <urn:p> ?o . ?x <urn:q> ?f BIND(STRUUID() AS ?u) }"
        ));
    }

    #[test]
    fn automatic_admission_streams_plans_expected_to_outgrow_memory_when_they_can_spill() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s> <urn:p> 1 . <urn:s> <urn:q> 2 .".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: tmp.path().to_path_buf(),
            max_bytes: 1 << 30,
            query_bytes: 1 << 30,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let decide = |q: &str, spill: Option<Arc<crate::spill::Spill>>, memory: u64, est: f64| {
            let q = super::super::parse_query(q, None, &[]).unwrap();
            let options = QueryOptions {
                spill,
                max_memory_bytes: Some(memory),
                ..Default::default()
            };
            let mut p =
                super::super::prepare_query(store.snapshot(), &q, &options, None, None).unwrap();
            fn scale(node: &mut Node, est: f64) {
                node.est = est;
                for child in &mut node.children {
                    scale(child, est);
                }
            }
            scale(&mut p.node, est);
            auto_streaming(&p.ctx, &p.node, p.kind, &Default::default()).unwrap()
        };
        let sort = "SELECT ?s ?o { ?s <urn:p> ?o } ORDER BY ?o";
        let group = "SELECT ?o (COUNT(?s) AS ?n) { ?s <urn:p> ?o } GROUP BY ?o";
        let join = "SELECT * { ?s <urn:p> ?o OPTIONAL { ?s <urn:q> ?x } } ORDER BY ?x";
        let exists = "SELECT ?s { ?s <urn:p> ?o FILTER EXISTS { ?s <urn:q> ?x } } ORDER BY ?s";
        let service = "SELECT * { SERVICE <http://example.org/sparql> { ?s ?p ?o } } ORDER BY ?s";
        let some = Some(spill.clone());
        // 1M rows of two columns is 16 MB, more than half of 16 MiB.
        // A large grouping streams by its own rule, with or without spill.
        assert!(decide(group, None, u64::MAX, 1e6));
        for q in [sort, join] {
            assert!(decide(q, some.clone(), 16 << 20, 1e6), "{q}");
            // without spill, or under half the budget, the plan stays eager
            assert!(!decide(q, None, 16 << 20, 1e6), "{q}");
            assert!(!decide(q, some.clone(), 64 << 20, 1e6), "{q}");
            // an unlimited budget never admits by memory
            assert!(!decide(q, some.clone(), u64::MAX, 1e6), "{q}");
        }
        // EXISTS whose patterns have cursor plans runs in the cursor
        assert!(decide(exists, some.clone(), 16 << 20, 1e6));
        assert!(!decide(exists, None, 16 << 20, 1e6));
        // plans with an operator the cursor runs eagerly stay eager
        let remote = "SELECT ?s { ?s <urn:p> ?o FILTER EXISTS { SERVICE <http://example.org/sparql> { ?s ?p ?x } } } ORDER BY ?s";
        assert!(!decide(remote, some.clone(), 16 << 20, 1e6));
        assert!(!decide(service, some.clone(), 16 << 20, 1e6));
        // an unknown estimate stays eager
        assert!(!decide(sort, some.clone(), 16 << 20, f64::INFINITY));
        // uncompacted changes keep the plan eager, and the eager run retries instead
        super::super::update::update(
            &store,
            "INSERT DATA {<urn:new> <urn:p> 2}",
            &Default::default(),
        )
        .unwrap();
        assert!(!decide(sort, some, 16 << 20, 1e6));
    }

    /// A cursor over a few dozen distinct IRIs and literals, and its first batch of
    /// eight rows, for the tests of the decoded batch's reservation.
    /// The scans under a merge join charge no decoded block, which the block cache keeps
    /// between their reads, so nothing of theirs stays charged once the join ends while
    /// the grouping above it still outputs its groups (items 93 and 1039).
    #[test]
    fn finished_joins_release_their_scans_block_charges() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let data = (0..4096)
            .map(|i| {
                format!(
                    "<urn:s:{i}> <urn:p> <urn:o:{}> .\n<urn:s:{i}> <urn:q> {i} .\n",
                    i % 7
                )
            })
            .collect::<String>();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let cursor = CursorOptions {
            batch_rows: 1,
            fallback: FallbackPolicy::RejectMaterialization,
            ..Default::default()
        };
        let mut cursor = select_cursor(
            store.snapshot(),
            "SELECT ?o (COUNT(*) AS ?n) { ?s <urn:p> ?o . ?s <urn:q> ?x } GROUP BY ?o",
            &QueryOptions::default(),
            &cursor,
        )
        .unwrap();
        let plan = cursor.plan_json().unwrap();
        assert!(plan.contains("MergeJoin"), "{plan}");
        let batch = cursor.next_batch().unwrap().unwrap();
        assert_eq!(batch.len(), 1);
        // A scan that kept its block charged it at BLOCK_ROWS * 32 bytes.
        let block = crate::index::BLOCK_ROWS as u64 * 32;
        assert!(
            cursor.ctx.mem_peak() < block,
            "the scans charged their blocks: peak {}",
            cursor.ctx.mem_peak()
        );
        assert!(
            cursor.ctx.live_bytes() < block,
            "the finished scans still hold their blocks: live {}",
            cursor.ctx.live_bytes()
        );
    }

    /// A root scan that hands out shared batches keeps the block it reads, charged, while
    /// a writer drops each batch before it pulls the next, charges it once per block, and
    /// gives the charge back when the cursor stops inside the block (item 1039).
    #[test]
    fn root_scan_keeps_its_shared_block_charged_until_the_cursor_stops() {
        use crate::index::BLOCK_ROWS;
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions {
            result_cache_bytes: 0,
            ..StoreOptions::default()
        });
        let data = (0..BLOCK_ROWS + 4_000)
            .map(|i| format!("<urn:s{i}> <urn:name> \"n{i}\" .\n"))
            .collect::<String>();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let options = CursorOptions {
            batch_rows: 1_000,
            ..Default::default()
        };
        let mut cursor = select_cursor(
            store.snapshot(),
            "SELECT ?s ?v WHERE { ?s <urn:name> ?v }",
            &QueryOptions::default(),
            &options,
        )
        .unwrap();
        let baseline = cursor.ctx.live_bytes();
        let block = BLOCK_ROWS as u64 * 32 + 512;
        let mut held = Vec::new();
        for _ in 0..3 {
            let batch = cursor.next_batch().unwrap().unwrap();
            assert!(matches!(batch.inner.buffer, BatchBuffer::Shared(_)));
            drop(batch);
            held.push(cursor.ctx.live_bytes() - baseline);
        }
        // The scan reads two columns of the block, 16 bytes a row.
        assert!(
            held[0] >= BLOCK_ROWS as u64 * 8 && held[0] <= block,
            "the block's charge between batches: {held:?}"
        );
        assert!(held.iter().all(|&h| h == held[0]), "{held:?}");
        cursor.close();
        assert!(
            cursor.ctx.live_bytes() <= baseline,
            "the stopped cursor kept {} bytes over {baseline}",
            cursor.ctx.live_bytes()
        );
    }

    fn first_batch(memory: u64) -> QueryBatch {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let data = (0..48)
            .map(|i| format!("<urn:s:{i}> <urn:p> \"object number {i}\" .\n"))
            .collect::<String>();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let options = QueryOptions {
            max_memory_bytes: Some(memory),
            ..Default::default()
        };
        let cursor = CursorOptions {
            batch_rows: 8,
            ..Default::default()
        };
        let mut cursor = select_cursor(
            store.snapshot(),
            "SELECT ?s ?o { ?s <urn:p> ?o }",
            &options,
            &cursor,
        )
        .unwrap();
        let batch = cursor.next_batch().unwrap().unwrap();
        assert_eq!(batch.len(), 8);
        batch
    }

    #[test]
    fn decoded_batch_reserves_exactly_when_under_one_chunk_remains() {
        let batch = first_batch(4 << 20);
        let ctx = batch.inner.ctx.clone();
        let filler = ctx.charge(ctx.memory_remaining() - (32 << 10)).unwrap();
        assert!(ctx.memory_remaining() < TERM_RESERVE);
        let decoded = batch.decoded().unwrap();
        assert!(
            decoded.is_some(),
            "a batch whose terms fit in the budget decodes, whatever the chunk size"
        );
        assert!(ctx.memory_remaining() < 32 << 10);
        drop(decoded);
        drop(filler);
    }

    #[test]
    fn decoded_batch_releases_its_reservation() {
        let batch = first_batch(4 << 20);
        let ctx = batch.inner.ctx.clone();
        let before = ctx.memory_remaining();
        let decoded = batch.decoded().unwrap().unwrap();
        assert!(ctx.memory_remaining() < before);
        drop(decoded);
        assert_eq!(ctx.memory_remaining(), before);
        // A budget that holds the pairs but not the terms declines the cache, and the
        // failed attempt gives back everything it reserved.
        let filler = ctx.charge(before - (4 << 10)).unwrap();
        let tight = ctx.memory_remaining();
        assert!(batch.decoded().unwrap().is_none());
        assert_eq!(ctx.memory_remaining(), tight);
        drop(filler);
        assert_eq!(ctx.memory_remaining(), before);
    }

    #[test]
    fn successor_carries_and_stops_at_maximum() {
        assert_eq!(successor([7, 9, u64::MAX, u64::MAX]), Some([7, 10, 0, 0]));
        assert_eq!(successor([u64::MAX; 4]), None);
    }

    /// The cases of the integration test
    /// `a_refused_decode_mid_answer_keeps_the_budget_error_in_every_writer`, on its data and
    /// budget: with batches of 1 and 64 rows the batches before the long literal are written
    /// from their term caches and the batch that holds it declines its cache, and the one
    /// batch of 4,096 rows declines its cache.
    #[test]
    fn the_refused_decode_cases_cover_cached_and_declined_batches() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let data = (0..1000)
            .map(|i| {
                if i == 600 {
                    format!(
                        "<urn:s:{i}> <urn:p> \"v{i:04}{}\" .\n",
                        "x".repeat(256 << 10)
                    )
                } else {
                    format!("<urn:s:{i}> <urn:p> \"v{i:04}\" .\n")
                }
            })
            .collect::<String>();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let options = QueryOptions {
            max_memory_bytes: Some(128 << 10),
            ..Default::default()
        };
        for batch_rows in [1, 64, 4096] {
            let mut cursor = select_cursor(
                store.snapshot(),
                "SELECT ?o ?s WHERE { ?s <urn:p> ?o }",
                &options,
                &CursorOptions {
                    batch_rows,
                    fallback: FallbackPolicy::RejectMaterialization,
                    ..Default::default()
                },
            )
            .unwrap();
            // the rows before each batch whose cache was declined, and the cached rows
            let mut declined = Vec::new();
            let (mut rows, mut cached) = (0, 0);
            cursor
                .for_each_decoded(None, |_, batch, decoded| {
                    if decoded.is_some() {
                        cached += batch.len();
                    } else {
                        declined.push(rows);
                    }
                    rows += batch.len();
                    Ok(())
                })
                .unwrap();
            assert_eq!(rows, 1000, "{batch_rows}");
            if batch_rows == 4096 {
                assert_eq!(declined, vec![0], "{batch_rows}");
            } else {
                // the long literal is row 558 in object order
                assert_eq!(
                    declined,
                    vec![558 / batch_rows * batch_rows],
                    "{batch_rows}"
                );
                assert_eq!(cached, 1000 - batch_rows, "{batch_rows}");
            }
        }
    }

    /// A writer that decodes ahead pulls each batch after the first before it writes the
    /// one before, and it writes the first batch before it pulls the second, so that the
    /// first rows wait for one batch only. Its batches and term caches go back to the
    /// ledger as they do without decoding ahead.
    #[test]
    fn decoding_ahead_writes_the_first_batch_before_pulling_the_second() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let data = (0..10_000)
            .map(|i| format!("<urn:s:{i}> <urn:p> \"v{i}\" .\n"))
            .collect::<String>();
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let run = |ahead: bool, send: Option<usize>| {
            let options = QueryOptions {
                optimizations: Some(crate::sparql::Optimizations {
                    decode_ahead: ahead,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let mut cursor = select_cursor(
                store.snapshot(),
                "SELECT ?s ?o {?s <urn:p> ?o}",
                &options,
                &CursorOptions {
                    batch_rows: 1000,
                    ..Default::default()
                },
            )
            .unwrap();
            let mut produced = Vec::new();
            let mut rows = 0;
            let left = pool
                .install(|| {
                    cursor.for_each_decoded(send, |cursor, batch, decoded| {
                        assert!(decoded.is_some(), "the terms of every batch are decoded");
                        produced.push(cursor.ctx.rows_produced());
                        rows += batch.len();
                        Ok(())
                    })
                })
                .unwrap();
            (produced, rows, left, cursor.ctx.live_bytes())
        };
        let (serial, rows, left, serial_live) = run(false, None);
        assert_eq!((rows, left), (10_000, usize::MAX - 10_000));
        // the operators' rows of one batch
        let unit = serial[0];
        assert!(unit >= 1000);
        assert_eq!(serial, (1..=10).map(|i| i * unit).collect::<Vec<u64>>());
        let (ahead, rows, left, ahead_live) = run(true, None);
        assert_eq!((rows, left), (10_000, usize::MAX - 10_000));
        // the first batch alone, then each batch with the next one pulled
        let mut want = vec![unit, 3 * unit];
        want.extend((4..=10).map(|i| i * unit));
        want.push(10 * unit);
        assert_eq!(ahead, want);
        assert_eq!(
            ahead_live, serial_live,
            "decoding ahead holds nothing afterwards"
        );
        // `send` stops the pulls at its rows
        for send in [0, 1, 999, 1000, 1001, 2500, 10_000] {
            let (serial, rows, left, _) = run(false, Some(send));
            let (ahead, ahead_rows, ahead_left, _) = run(true, Some(send));
            assert_eq!((rows, left), (send, 0), "send {send}");
            assert_eq!((ahead_rows, ahead_left), (send, 0), "send {send}");
            assert_eq!(ahead.first(), serial.first(), "send {send}");
            assert_eq!(ahead.last(), serial.last(), "send {send}");
        }
    }
}

#[cfg(test)]
mod retained_variable_tests {
    use super::*;
    #[test]
    fn retained_variable_backing_keeps_actual_live_credit_after_cursor_drop() {
        let store = crate::store::Store::in_memory(Default::default());
        let pool = super::super::pool::QueryPool::new(32 << 20);
        let name = "v".repeat(128 << 10);
        let query = format!("SELECT ?{name} WHERE {{ VALUES ?{name} {{ 1 }} }}");
        let options = QueryOptions {
            pool: Some(pool.clone()),
            max_memory_bytes: Some(16 << 20),
            no_cache: true,
            ..Default::default()
        };
        let mut cursor = select_cursor(
            store.snapshot(),
            &query,
            &options,
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let batch = cursor.next_batch().unwrap().unwrap();
        assert_eq!(batch.variables(), &[name]);
        cursor.close();
        drop(cursor);
        let actual_name_bytes = batch.variables()[0].capacity() as u64;
        assert_eq!(actual_name_bytes, 128 << 10);
        eprintln!(
            "known actual name bytes={actual_name_bytes}; actual live ledger={}; rounded pool={}",
            batch.test_live_bytes(),
            pool.granted()
        );
        assert!(
            batch.test_live_bytes() >= actual_name_bytes,
            "actual retained variable backing must keep its original live credit, independently of pool slack; live {} < known {}",
            batch.test_live_bytes(),
            actual_name_bytes
        );
        drop(batch);
        assert_eq!(pool.granted(), 0);
    }

    fn small_cursor(query: &str) -> (Arc<super::super::pool::QueryPool>, QueryCursor) {
        let store = crate::store::Store::in_memory(Default::default());
        let pool = super::super::pool::QueryPool::new(32 << 20);
        let options = QueryOptions {
            pool: Some(pool.clone()),
            max_memory_bytes: Some(4 << 20),
            no_cache: true,
            ..Default::default()
        };
        let cursor = select_cursor(
            store.snapshot(),
            query,
            &options,
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap();
        (pool, cursor)
    }

    #[test]
    fn eager_projection_avoids_the_shared_variable_allocation() {
        let store = crate::store::Store::in_memory(Default::default());
        let context = Ctx::new(store.snapshot());
        let id = context.var("x");
        let ctx = Arc::new(context);
        let pattern = spargebra::algebra::GraphPattern::Bgp {
            patterns: Vec::new(),
        };
        let (shared, shared_stats) = crate::test_alloc::record_alloc_stats(|| {
            Variables::new(&ctx, &pattern, &[id], "").unwrap()
        });
        let header = arc_backing_bytes::<Variables>(&ctx).unwrap();
        let shared_bytes = ctx.live_bytes();
        drop(shared);

        let (eager, eager_stats) = crate::test_alloc::record_alloc_stats(|| {
            Variables::eager(&ctx, &pattern, &[id]).unwrap()
        });
        assert_eq!(eager.names, ["x"]);
        assert_eq!(eager.ids, [id]);
        assert_eq!(ctx.live_bytes(), shared_bytes - header);
        assert_eq!(
            shared_stats.total_alloc - eager_stats.total_alloc,
            header as usize
        );
        drop(eager);
        assert_eq!(ctx.live_bytes(), 0);
    }

    #[test]
    fn cursor_variables_are_paid_before_allocation_and_refusal_does_not_allocate() {
        use crate::algo::memory::probe;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let store = crate::store::Store::in_memory(Default::default());
        let pattern = spargebra::algebra::GraphPattern::Bgp {
            patterns: Vec::new(),
        };
        for short in [false, true] {
            let mut context = Ctx::new(store.snapshot());
            let id = context.var("x");
            let needed = arc_backing_bytes::<Variables>(&context).unwrap()
                + std::mem::size_of::<String>() as u64
                + std::mem::size_of::<VarId>() as u64
                + 1;
            context.mem_limit = needed - u64::from(short);
            let ctx = Arc::new(context);
            // The real original accounting root exists before this component's probe.
            ctx.memory();
            let allocations = Arc::new(AtomicUsize::new(0));
            let observed = allocations.clone();
            let account = ctx.clone();
            let hook = probe::install(
                move |point| {
                    if let probe::Point::Allocation("query-variable-backing", 1) = point {
                        observed.fetch_add(1, Ordering::Relaxed);
                        assert_eq!(account.live_bytes(), needed);
                    }
                },
                None,
            );
            let result = Variables::new(&ctx, &pattern, &[id], "SELECT ?x WHERE {}");
            drop(hook);
            if short {
                assert!(
                    matches!(result, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory)
                );
                assert_eq!(allocations.load(Ordering::Relaxed), 0);
            } else {
                let variables = result.unwrap();
                assert_eq!(variables.names, ["x"]);
                assert_eq!(variables.ids, [id]);
                assert_eq!(ctx.live_bytes(), needed);
                assert_eq!(allocations.load(Ordering::Relaxed), 1);
                drop(variables);
            }
            assert_eq!(ctx.live_bytes(), 0);
        }
    }

    #[test]
    fn cursor_variable_allocation_failure_and_late_cancel_return_actual_credit() {
        use crate::algo::memory::probe;
        for cancel in [false, true] {
            let store = crate::store::Store::in_memory(Default::default());
            let mut context = Ctx::new(store.snapshot());
            context.mem_limit = 4096;
            let id = context.var("x");
            let ctx = Arc::new(context);
            ctx.memory();
            let flag = ctx.cancel.clone();
            let hook = probe::install(
                move |point| {
                    if cancel && let probe::Point::Allocation("query-variable-backing", 1) = point {
                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                },
                (!cancel).then_some("query-variable-backing"),
            );
            let result = Variables::new(
                &ctx,
                &spargebra::algebra::GraphPattern::Bgp {
                    patterns: Vec::new(),
                },
                &[id],
                "SELECT ?x WHERE {}",
            );
            drop(hook);
            if cancel {
                assert!(matches!(result, Err(Error::Cancelled)));
            } else {
                assert!(matches!(result, Err(Error::Invalid(_))));
            }
            assert_eq!(ctx.live_bytes(), 0);
        }
    }

    /// A check can read the clock, which a virtual machine may make costly, so the
    /// bounded variable copy of a small query makes one check, after its admission.
    #[test]
    fn small_projection_variables_make_one_check() {
        let store = crate::store::Store::in_memory(Default::default());
        let mut context = Ctx::new(store.snapshot());
        let ids: Vec<_> = ["p", "n", "a", "k"]
            .iter()
            .map(|v| context.var(v))
            .collect();
        context.deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(600));
        let ctx = Arc::new(context);
        for query in ["SELECT ?p ?n ?a ?k WHERE {}", "SELECT * WHERE {}"] {
            let pattern = spargebra::algebra::GraphPattern::Bgp {
                patterns: Vec::new(),
            };
            let before = super::super::ctx::CHECKS.with(|n| n.get());
            let variables = Variables::new(&ctx, &pattern, &ids, query).unwrap();
            let checks = super::super::ctx::CHECKS.with(|n| n.get()) - before;
            assert_eq!(variables.names, ["p", "n", "a", "k"]);
            if query.contains('*') {
                assert_eq!(checks, 2, "{query}");
            } else {
                assert_eq!(checks, 1, "{query}");
            }
        }
    }

    #[test]
    fn batch_header_refusal_precedes_allocation_and_keeps_original_names_owner() {
        use crate::algo::memory::probe;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (pool, mut cursor) = small_cursor("SELECT ?x WHERE { VALUES ?x { 1 } }");
        let ctx = cursor.ctx.clone();
        let variables = cursor.variables.clone();
        let mut buffer = Buffer::new(&ctx, &variables.ids, 1).unwrap();
        buffer.table.cols[0].push(Id::from_i64(1).unwrap());
        buffer.table.len = 1;
        let header = arc_backing_bytes::<BatchBacking>(&ctx).unwrap();
        let pressure = ctx.charge(ctx.memory_remaining() - header + 1).unwrap();
        let allocations = Arc::new(AtomicUsize::new(0));
        let observed = allocations.clone();
        let hook = probe::install(
            move |point| {
                if let probe::Point::Allocation("query-batch-backing", 1) = point {
                    observed.fetch_add(1, Ordering::Relaxed);
                }
            },
            None,
        );
        let result = QueryBatch::new(BatchBuffer::Owned(buffer), variables.clone(), &ctx);
        drop(hook);
        assert!(
            matches!(result, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory)
        );
        assert_eq!(allocations.load(Ordering::Relaxed), 0);
        assert_eq!(variables.names, ["x"]);
        drop(pressure);
        cursor.close();
        drop(cursor);
        drop(variables);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn batch_publication_failure_or_cancel_never_emits_private_rows() {
        use crate::algo::memory::probe;
        for cancel in [false, true] {
            let (pool, mut cursor) = small_cursor("SELECT ?x WHERE { VALUES ?x { 1 2 } }");
            let ctx = cursor.ctx.clone();
            let flag = ctx.cancel.clone();
            let hook = probe::install(
                move |point| {
                    if cancel && let probe::Point::Allocation("query-batch-backing", 1) = point {
                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                },
                (!cancel).then_some("query-batch-backing"),
            );
            let result = cursor.next_batch();
            drop(hook);
            if cancel {
                assert!(matches!(result, Err(Error::Cancelled)));
            } else {
                assert!(matches!(result, Err(Error::Invalid(_))));
            }
            assert_eq!(cursor.status(), CursorStatus::Failed);
            assert_eq!(cursor.stats().emitted_rows, 0);
            assert!(cursor.root.is_none());
            assert!(cursor.next_batch().unwrap().is_none());
            drop(cursor);
            assert_eq!(ctx.live_bytes(), 0);
            drop(ctx);
            assert_eq!(pool.granted(), 0);
        }
    }

    #[test]
    fn batch_clone_keeps_one_actual_id_name_header_owner_until_last_drop() {
        let (pool, mut cursor) =
            small_cursor("SELECT ?x ?y WHERE { VALUES (?x ?y) { (1 UNDEF) (2 UNDEF) } }");
        let ctx = cursor.ctx.clone();
        let first = cursor.next_batch().unwrap().unwrap();
        let retained = first.clone();
        assert!(Arc::ptr_eq(&first.inner, &retained.inner));
        assert!(Arc::ptr_eq(&first.inner.variables, &cursor.variables));
        let backing = Arc::downgrade(&first.inner);
        let names = Arc::downgrade(&first.inner.variables);
        let before = ctx.live_bytes();
        let another = retained.clone();
        assert_eq!(ctx.live_bytes(), before);
        drop(another);
        cursor.close();
        drop(cursor);
        drop(first);
        assert!(backing.upgrade().is_some() && names.upgrade().is_some());
        assert_eq!(retained.variables(), &["x", "y"]);
        assert!(retained.test_live_bytes() >= arc_backing_bytes::<BatchBacking>(&ctx).unwrap());
        assert!(retained.key(0, 0).unwrap().is_some());
        assert!(retained.key(0, 1).unwrap().is_none());
        drop(retained);
        assert!(backing.upgrade().is_none() && names.upgrade().is_none());
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn paid_cursor_variable_order_and_unbound_empty_projection_match_existing_semantics() {
        for (query, variables, row) in [
            (
                "SELECT * WHERE { VALUES (?b ?a) { (2 1) } }",
                vec!["b", "a"],
                vec![Some(2), Some(1)],
            ),
            (
                "SELECT ?missing ?b WHERE { VALUES ?b { 2 } }",
                vec!["missing", "b"],
                vec![None, Some(2)],
            ),
        ] {
            let (pool, mut cursor) = small_cursor(query);
            let batch = cursor.next_batch().unwrap().unwrap();
            assert_eq!(batch.variables(), variables.as_slice());
            let actual = batch.row(0).unwrap();
            let expected = row
                .into_iter()
                .map(|value| value.map(|value| oxrdf::Literal::from(value).into()))
                .collect::<Vec<Option<Term>>>();
            assert_eq!(actual.values(), &expected);
            drop(actual);
            drop(batch);
            drop(cursor);
            assert_eq!(pool.granted(), 0);
        }
        let (pool, mut empty) = small_cursor("SELECT ?x WHERE { FILTER(false) }");
        assert_eq!(empty.variables(), &["x"]);
        assert!(empty.next_batch().unwrap().is_none());
        drop(empty);
        assert_eq!(pool.granted(), 0);
        let (pool, mut zero) = small_cursor("SELECT * WHERE { VALUES () { () () } }");
        let batch = zero.next_batch().unwrap().unwrap();
        assert_eq!(batch.width(), 0);
        assert_eq!(batch.len(), 1);
        let retained = batch.clone();
        zero.close();
        drop(zero);
        drop(batch);
        assert!(retained.variables().is_empty());
        drop(retained);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn r4_wide_pathsearch_cursor_initial_reservation_and_reconcile_poll() {
        use super::super::pathsearch::{Algorithm, Direction, PathSearchSpec};
        use super::super::plan::{GraphFilter, PathEnd};
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        use oxrdfio::RdfFormat;
        use std::cell::Cell;
        use std::sync::atomic::Ordering;

        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:w:s> <urn:w:p> <urn:w:t1> .\n<urn:w:s> <urn:w:p> <urn:w:t2> .\n".to_vec(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let s = snap.lookup_iri("urn:w:s").unwrap();
        let p = snap.lookup_iri("urn:w:p").unwrap();
        let t1 = snap.lookup_iri("urn:w:t1").unwrap();
        let width = 9_000usize;
        let wide_vars: Vec<VarId> = (0..width as u32).collect();

        // 1. Direct `Buffer::new` and `reconcile_checked` poll every 4,096 columns,
        //    preserve exact byte accounting, refuse tight budgets before allocation,
        //    and abort cleanly on cancellation.
        let ctx = Arc::new(Ctx::new(snap.clone()));
        let before = super::super::ctx::CHECKS.with(Cell::get);
        let mut buf = Buffer::new(&ctx, &wide_vars, 16).unwrap();
        let new_checks = super::super::ctx::CHECKS.with(Cell::get) - before;
        assert!(
            new_checks >= 2,
            "Buffer::new must poll across width={width} columns, got {new_checks}"
        );
        assert_eq!(buf.charge.bytes(), capacity_bytes(&buf.table));

        let before = super::super::ctx::CHECKS.with(Cell::get);
        buf.reconcile_checked(&ctx).unwrap();
        let rec_checks = super::super::ctx::CHECKS.with(Cell::get) - before;
        assert!(
            rec_checks >= 2,
            "Buffer::reconcile_checked must poll across width={width} columns, got {rec_checks}"
        );

        ctx.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(buf.reconcile_checked(&ctx), Err(Error::Cancelled)));
        drop(buf);
        assert_eq!(ctx.live_bytes(), 0);
        assert!(matches!(
            Buffer::new(&ctx, &wide_vars, 16),
            Err(Error::Cancelled)
        ));
        assert_eq!(ctx.live_bytes(), 0);

        let mut tight = Ctx::new(snap.clone());
        tight.mem_limit = 64 * 1024;
        let tight = Arc::new(tight);
        assert!(matches!(
            Buffer::new(&tight, &wide_vars, 16),
            Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory
        ));
        assert_eq!(tight.live_bytes(), 0);

        // 2. Cursor-boundary `PathSearch` pull under default 1 MiB `batch_bytes`:
        //    for width = 9,000, `Operator::next` caps `cap = (1 MiB / (9,000 * 8)) = 14 <= 64`,
        //    so initial `Buffer::new` covers the whole batch and the growth loop never runs.
        //    An empty search isolates initial reservation + final reconciliation polling.
        let make_spec = |source: PathEnd, target: PathEnd, max_visited: u64| {
            Box::new(PathSearchSpec {
                algorithm: Algorithm::Shortest,
                source,
                target,
                predicates: Some(vec![p.0]),
                directions: vec![Direction::Forward],
                direction: Direction::Forward,
                exclude: Vec::new(),
                max_degree: None,
                edge_pattern: None,
                min_len: 1,
                max_len: None,
                k: 1,
                limit: None,
                max_visited,
                weight: None,
                default_weight: 1.0,
                reifies: None,
                path_index: None,
                edge_index: None,
                edge_s: None,
                edge_p: None,
                edge_o: None,
                edge: None,
                length: Some(1),
                cost: None,
                graph: GraphFilter::Default,
            })
        };
        let options = CursorOptions::default();

        let run_empty_cursor = |w: usize| -> usize {
            let gctx = Arc::new(Ctx::new(snap.clone()));
            let vars: Vec<VarId> = (0..w).map(|i| gctx.var(&format!("v{i}"))).collect();
            // Start at `t1` (no outgoing edges) so `reader.next` emits 0 rows and returns `true`.
            let node = Node::leaf(
                Kind::PathSearch(make_spec(PathEnd::Const(t1), PathEnd::Var(2), 100)),
                vars,
                1.0,
                "PathSearch".into(),
            );
            let mut op =
                Operator::build(&gctx, node, FallbackPolicy::RejectMaterialization).unwrap();
            let before = super::super::ctx::CHECKS.with(Cell::get);
            let batch = op.next(&gctx, &options, options.batch_rows).unwrap();
            let checks = super::super::ctx::CHECKS.with(Cell::get) - before;
            assert!(batch.is_none());
            assert!(op.done);
            assert_eq!(gctx.live_bytes(), 0);
            checks
        };
        let narrow_empty = run_empty_cursor(4);
        let wide_empty = run_empty_cursor(width);
        assert!(
            wide_empty >= narrow_empty + 4,
            "wide PathSearch cursor pull (cap <= 64) must poll during initial Buffer::new and final reconcile_checked: wide={wide_empty}, narrow={narrow_empty}"
        );

        // 3. Grouped 1-row wide emission through `Operator::next` under default 1 MiB `batch_bytes`.
        let run_grouped_cursor = |w: usize| -> usize {
            let gctx = Arc::new(Ctx::new(snap.clone()));
            let vars: Vec<VarId> = (0..w).map(|i| gctx.var(&format!("v{i}"))).collect();
            let mut in_table = Table::new(vars.clone());
            let mut row = vec![Id::from_i64(7).unwrap(); w];
            row[0] = s;
            row[1] = Id::from_i64(1).unwrap();
            row[2] = t1;
            in_table.push_row(&row);
            let values_node =
                Node::leaf(Kind::Values(in_table), vars.clone(), 1.0, "Values".into());
            let mut ps_node = Node::leaf(
                Kind::PathSearch(make_spec(PathEnd::Var(0), PathEnd::Var(2), 100)),
                vars,
                1.0,
                "PathSearch".into(),
            );
            ps_node.children.push(values_node);
            let mut op =
                Operator::build(&gctx, ps_node, FallbackPolicy::RejectMaterialization).unwrap();
            let before = super::super::ctx::CHECKS.with(Cell::get);
            let batch = op
                .next(&gctx, &options, options.batch_rows)
                .unwrap()
                .expect("one grouped row");
            let checks = super::super::ctx::CHECKS.with(Cell::get) - before;
            assert_eq!(batch.table.len(), 1);
            assert_eq!(batch.table.width(), w);
            assert_eq!(batch.charge.bytes(), capacity_bytes(&batch.table));
            drop(batch);
            assert!(
                op.next(&gctx, &options, options.batch_rows)
                    .unwrap()
                    .is_none()
            );
            assert!(op.done);
            assert_eq!(gctx.live_bytes(), 0);
            checks
        };
        let narrow_grouped = run_grouped_cursor(4);
        let wide_grouped = run_grouped_cursor(width);
        assert!(
            wide_grouped >= narrow_grouped + 4,
            "wide grouped PathSearch cursor pull must poll across initial reservation, emission and reconciliation: wide={wide_grouped}, narrow={narrow_grouped}"
        );

        // 4. Direct `Operator::next_inner` failure on `State::PathSearch` keeps `op.done == false`
        //    (without relying on `Operator::next`'s outer error guard) while preserving counters.
        let err_ctx = Arc::new(Ctx::new(snap.clone()));
        let err_vars: Vec<VarId> = (0..3).map(|i| err_ctx.var(&format!("v{i}"))).collect();
        let err_node = Node::leaf(
            Kind::PathSearch(make_spec(PathEnd::Const(s), PathEnd::Var(2), 1)),
            err_vars,
            1.0,
            "PathSearch".into(),
        );
        let mut err_op =
            Operator::build(&err_ctx, err_node, FallbackPolicy::RejectMaterialization).unwrap();
        let err_res = err_op.next_inner(&err_ctx, &options, 16);
        assert!(err_res.is_err(), "maxVisited=1 must fail on 2-edge graph");
        assert!(
            !err_op.done,
            "failed PathSearch must not mark Operator::done = true inside next_inner"
        );
        assert!(err_op.info.counters.is_some());
        drop(err_op);
        assert_eq!(err_ctx.live_bytes(), 0);

        // 5. Tight-budget pre-allocation refusal on wide `PathSearch::next` and pull-#2
        //    cancellation inside `Buffer::new` on a wide pull (`cap = 14 <= 64`).
        let mut mem_ctx = Ctx::new(snap.clone());
        mem_ctx.mem_limit = 350 * 1024;
        let mem_ctx = Arc::new(mem_ctx);
        let mem_vars: Vec<VarId> = (0..width).map(|i| mem_ctx.var(&format!("v{i}"))).collect();
        let wide_node = Node::leaf(
            Kind::PathSearch(make_spec(PathEnd::Const(s), PathEnd::Var(2), 100)),
            mem_vars,
            2.0,
            "PathSearch".into(),
        );
        let mut mem_op = Operator::build(
            &mem_ctx,
            wide_node.clone(),
            FallbackPolicy::RejectMaterialization,
        )
        .unwrap();
        let mem_res = mem_op
            .next(&mem_ctx, &options, options.batch_rows)
            .map(|b| b.is_some());
        assert!(
            matches!(mem_res, Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory),
            "expected pre-allocation budget refusal on wide PathSearch output buffer: {mem_res:?}"
        );
        assert!(!mem_op.done);
        drop(mem_op);
        assert_eq!(mem_ctx.live_bytes(), 0);

        // Pull #1 opens the reader and yields 1 of 2 paths (`cap = 1`); pull #2 cancels
        // directly inside `PathSearch::pull`'s `Buffer::new` on width = 9,000, cap = 14.
        let c_ctx = Arc::new(Ctx::new(snap));
        let mut ps = pathsearch::PathSearch::new(wide_node);
        let first = ps
            .next(&c_ctx, &mut [], &options, 1)
            .unwrap()
            .expect("first of two paths");
        assert_eq!(first.table.len(), 1);
        assert!(!ps.done());
        drop(first);
        c_ctx.cancel.store(true, Ordering::Relaxed);
        let second = ps.next(&c_ctx, &mut [], &options, 14).map(|b| b.is_some());
        assert!(
            matches!(second, Err(Error::Cancelled)),
            "second pull must cancel inside Buffer::new on width={width}: {second:?}"
        );
        drop(ps);
        assert_eq!(c_ctx.live_bytes(), 0);
    }

    fn nested_exists_body(depth: usize, alternating: bool, inner_tail: &str) -> String {
        let mut s = String::new();
        for level in 0..depth {
            let kw = if alternating && level % 2 == 1 {
                "FILTER NOT EXISTS"
            } else {
                "FILTER EXISTS"
            };
            s.push_str(&format!(
                " {kw} {{ ?v{level} <urn:e{}> ?v{}",
                level + 1,
                level + 1
            ));
        }
        if !inner_tail.is_empty() {
            s.push(' ');
            s.push_str(inner_tail);
        }
        for _ in 0..depth {
            s.push_str(" }");
        }
        s
    }

    #[test]
    fn deep_exists_admission_and_exclusions() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("<urn:s0> <urn:e0> <urn:n0> .\n");
        for level in 0..17 {
            ttl.push_str(&format!(
                "<urn:n{level}> <urn:e{}> <urn:n{}> .\n",
                level + 1,
                level + 1
            ));
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let decide = |q: &str, opts: &QueryOptions| -> bool {
            let parsed = super::super::parse_query(q, None, &[]).unwrap();
            let mut p =
                super::super::prepare_query(store.snapshot(), &parsed, opts, None, None).unwrap();
            let mut group = &mut p.node;
            while !matches!(group.kind, Kind::Group { .. } | Kind::GroupCountScan { .. }) {
                group = &mut group.children[0];
            }
            fn scale(node: &mut Node, est: f64) {
                node.est = est;
                for child in &mut node.children {
                    scale(child, est);
                }
            }
            if matches!(group.kind, Kind::GroupCountScan { .. }) {
                group.est = AUTO_GROUP_ROWS;
            } else {
                scale(&mut group.children[0], AUTO_GROUP_ROWS);
                group.est = 10.0;
            }
            auto_streaming(&p.ctx, &p.node, p.kind, &Default::default()).unwrap()
        };
        let default_opts = QueryOptions::default();
        for depth in [5, 8, 16] {
            let chain = nested_exists_body(depth, false, "");
            let alt = nested_exists_body(depth, true, "");
            assert!(
                decide(
                    &format!("SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0{chain} }}"),
                    &default_opts
                ),
                "depth {depth} FILTER EXISTS should admit streaming"
            );
            assert!(
                decide(
                    &format!("SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0{alt} }}"),
                    &default_opts
                ),
                "depth {depth} alternating NOT EXISTS should admit streaming"
            );
        }
        // Depth 8 inside IF, OR, BIND, SUM, ORDER BY.
        let inner8 = nested_exists_body(7, false, "");
        let exists8 = format!("EXISTS {{ ?v0 <urn:e1> ?v1{inner8} }}");
        for q in [
            format!(
                "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 FILTER(?s = <urn:s0> || {exists8}) }}"
            ),
            format!(
                "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 FILTER(IF({exists8}, true, false)) }}"
            ),
            format!(
                "SELECT ?b (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 BIND({exists8} AS ?b) }} GROUP BY ?b"
            ),
            format!("SELECT (SUM(IF({exists8}, 1, 0)) AS ?n) {{ ?s <urn:e0> ?v0 }}"),
            format!(
                "SELECT ?v0 (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 }} GROUP BY ?v0 ORDER BY DESC({exists8})"
            ),
        ] {
            assert!(
                decide(&q, &default_opts),
                "expected streaming admission: {q}"
            );
        }
        // Eligible single-key mergeable OPTIONAL with depth-8 EXISTS streams automatically;
        // preserved exclusions at depth 8: SERVICE, non-mergeable or switch-disabled OPTIONAL
        // conditions, and decorrelate_exists=false.
        let service8 = nested_exists_body(
            8,
            false,
            "FILTER EXISTS { SERVICE <http://example.org/sparql> { ?v8 ?p ?o } }",
        );
        assert!(
            !decide(
                &format!("SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0{service8} }}"),
                &default_opts
            ),
            "depth-8 SERVICE inside EXISTS must stay eager"
        );
        let opt8 = nested_exists_body(8, false, "");
        assert!(
            decide(
                &format!(
                    "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 OPTIONAL {{ ?s <urn:e1> ?v1{opt8} }} }}"
                ),
                &default_opts
            ),
            "single-key mergeable OPTIONAL condition holding depth-8 EXISTS should admit streaming"
        );
        assert!(
            !decide(
                &format!(
                    "SELECT (COUNT(*) AS ?n) {{ ?x <urn:e0> ?s OPTIONAL {{ ?s <urn:e1> ?v1{opt8} }} }}"
                ),
                &default_opts
            ),
            "non-mergeable OPTIONAL condition holding depth-8 EXISTS must stay eager"
        );
        let no_pair_cond = QueryOptions {
            optimizations: Some(super::super::Optimizations {
                merge_pair_conditions: false,
                ..super::super::Optimizations::ALL
            }),
            ..Default::default()
        };
        assert!(
            !decide(
                &format!(
                    "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 OPTIONAL {{ ?s <urn:e1> ?v1{opt8} }} }}"
                ),
                &no_pair_cond
            ),
            "merge_pair_conditions=false must keep conditional OPTIONAL holding depth-8 EXISTS eager"
        );
        let no_merge_left = QueryOptions {
            optimizations: Some(super::super::Optimizations {
                merge_left_join: false,
                ..super::super::Optimizations::ALL
            }),
            ..Default::default()
        };
        assert!(
            !decide(
                &format!(
                    "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 OPTIONAL {{ ?s <urn:e1> ?v1{opt8} }} }}"
                ),
                &no_merge_left
            ),
            "merge_left_join=false must keep conditional OPTIONAL holding depth-8 EXISTS eager"
        );
        let no_decor = QueryOptions {
            optimizations: Some(super::super::Optimizations {
                decorrelate_exists: false,
                ..super::super::Optimizations::ALL
            }),
            ..Default::default()
        };
        assert!(
            !decide(
                &format!(
                    "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0{} }}",
                    nested_exists_body(8, false, "")
                ),
                &no_decor
            ),
            "decorrelate_exists=false must keep depth-8 EXISTS eager"
        );
    }

    #[test]
    fn deep_exists_reuses_plans_linearly_and_releases_charges() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::new();
        for i in 0..75_000 {
            ttl.push_str(&format!("<urn:s:{i}> <urn:e0> <urn:n0:{}> .\n", i % 16));
        }
        for level in 0..16 {
            for j in 0..16 {
                if level < 15 || j % 2 == 0 {
                    ttl.push_str(&format!(
                        "<urn:n{level}:{j}> <urn:e{}> <urn:n{}:{j}> .\n",
                        level + 1,
                        level + 1
                    ));
                }
            }
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        for depth in [8usize, 12, 16] {
            let q = format!(
                "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0{} }}",
                nested_exists_body(depth, false, "")
            );
            let pool = super::super::pool::QueryPool::new(64 << 20);
            let opts = QueryOptions {
                pool: Some(pool.clone()),
                ..Default::default()
            };
            super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.set(0));
            let exec = query_execution(
                store.snapshot(),
                &q,
                &opts,
                &CursorOptions::default(),
                ExecutionMode::Auto,
            )
            .unwrap();
            let QueryExecution::Select(mut c) = exec else {
                panic!("depth {depth}: expected automatic streaming");
            };
            assert!(
                !c.plan().has_materialization(),
                "depth {depth}: streamed plan must not materialize"
            );
            let ctx = c.ctx.clone();
            let mut rows = Vec::new();
            while let Some(batch) = c.next_batch().unwrap() {
                for row in 0..batch.len() {
                    rows.push(batch.row(row).unwrap().values().to_vec());
                }
            }
            let plans_built = super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.get());
            assert_eq!(
                plans_built, depth as u64,
                "depth {depth}: each ExistsSpec must be planned at most once (got {plans_built})"
            );
            let expected_count = if depth == 16 { 75_000 / 2 } else { 75_000 };
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0][0],
                Some(Term::Literal(oxrdf::Literal::from(expected_count as i64)))
            );
            drop(rows);
            drop(c);
            assert_eq!(ctx.live_bytes(), 0, "depth {depth}: live bytes leaked");
            drop(ctx);
            assert_eq!(pool.granted(), 0, "depth {depth}: pool grant leaked");
        }
    }

    #[test]
    fn deep_exists_admission_propagates_cancellation() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        use std::sync::atomic::{AtomicBool, Ordering};
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("<urn:s0> <urn:e0> <urn:n0> .\n");
        for level in 0..16 {
            ttl.push_str(&format!(
                "<urn:n{level}> <urn:e{}> <urn:n{}> .\n",
                level + 1,
                level + 1
            ));
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let q = format!(
            "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0{} }}",
            nested_exists_body(16, false, "")
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = QueryOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let mut p =
            super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let mut group = &mut p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &mut group.children[0];
        }
        group.children[0].est = AUTO_GROUP_ROWS;
        cancel.store(true, Ordering::SeqCst);
        let err = auto_streaming(&p.ctx, &p.node, p.kind, &Default::default()).unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err}"
        );
        let err = query_execution(
            store.snapshot(),
            &q,
            &opts,
            &CursorOptions::default(),
            ExecutionMode::Auto,
        )
        .err()
        .expect("cancelled query_execution must fail");
        assert!(
            matches!(err, Error::Cancelled),
            "expected Cancelled, got {err}"
        );
    }

    #[test]
    fn deep_exists_preplanning_refuses_large_values_under_low_budget() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s0> <urn:e0> <urn:n0> .\n<urn:n0> <urn:e1> 0 .\n".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        // Use inline integer literals so VALUES exercises pure column-table reservation
        // without allocating query-local vocabulary entries.
        let mut values = String::from("VALUES ?v1 { ");
        for i in 0..20_000 {
            values.push_str(&format!("{i} "));
        }
        values.push('}');
        let q = format!(
            "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> ?v1 . {values} }} }}"
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();
        let limit = 32 << 10;
        let pool = super::super::pool::QueryPool::new(limit);
        let opts = QueryOptions {
            max_memory_bytes: Some(limit),
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let mut p =
            super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let mut group = &mut p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &mut group.children[0];
        }
        group.children[0].est = AUTO_GROUP_ROWS;
        // Find the top-level ExistsSpec and verify unsubstituted_plan refuses before
        // allocating the 20,000-row VALUES table (~160 KiB > 32 KiB limit).
        let mut specs = Vec::new();
        for e in own_exprs(&group.children[0].kind) {
            e.exists_specs(&mut specs);
        }
        assert_eq!(specs.len(), 1);
        let spec = specs[0].clone();
        let err = super::super::exists::unsubstituted_plan(&p.ctx, &spec)
            .err()
            .expect("large VALUES inside EXISTS must fail under 32 KiB budget");
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded, got {err}"
        );
        assert!(!spec.plan_cache.has_cached_plan());
        assert!(!spec.plan_cache.has_cached_admit());
        assert!(
            p.ctx.mem_peak() <= limit,
            "peak {} exceeded limit {limit}",
            p.ctx.mem_peak()
        );
        // Under auto_streaming, the budget refusal keeps the query eager with zero leaks.
        assert!(!auto_streaming(&p.ctx, &p.node, p.kind, &CursorOptions::default()).unwrap());
        assert!(!spec.plan_cache.has_cached_plan());
        assert!(!spec.plan_cache.has_cached_admit());
        let ctx = p.ctx.clone();
        drop(spec);
        drop(p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn deep_exists_admission_handoff_preserves_pool_reservation_across_cursor_mode() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s0> <urn:e0> <urn:n0> .\n<urn:n0> <urn:e1> 0 .\n".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let mut values = String::from("VALUES ?v1 { ");
        for i in 0..16_000 {
            values.push_str(&format!("{i} "));
        }
        values.push('}');
        let q = format!(
            "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> ?v1 . {values} }} }}"
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();
        let pool = super::super::pool::QueryPool::new(8 << 20);
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        };
        // Build an unattached Ctx + plan mirroring prepare_query_input_policy before
        // auto_streaming_lease runs.
        let mut ctx = super::super::Ctx::new(store.snapshot());
        ctx.set_grant(opts.query_grant());
        let mut ctx = Arc::new(ctx);
        let mut planner = super::super::plan::Planner::new(&ctx);
        let pattern = match &parsed {
            spargebra::Query::Select { pattern, .. } => pattern,
            _ => unreachable!(),
        };
        let mut node = planner
            .plan(
                pattern,
                &super::super::plan::ActiveGraph::Default,
                Vec::new(),
            )
            .unwrap();
        let mut group = &mut node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &mut group.children[0];
        }
        group.children[0].est = AUTO_GROUP_ROWS;

        let (streamed, mut lease) = auto_streaming_lease(
            &ctx,
            &node,
            Some(pattern),
            &q,
            QueryKind::Select,
            &CursorOptions::default(),
        )
        .unwrap();
        assert!(
            streamed,
            "expected grouped query with VALUES EXISTS to stream"
        );
        let lease_bytes = lease
            .as_ref()
            .expect("unattached admission must return a live lease")
            .bytes;
        assert!(
            lease_bytes >= 128_000,
            "expected >= 128 KiB cached VALUES plan lease, got {lease_bytes}"
        );
        // Occupy every remaining byte in the shared pool with a concurrent query so any
        // release during `enable_cursor_accounting` would be immediately stolen.
        let free = pool.capacity().saturating_sub(pool.granted());
        let competitor = pool.empty_grant();
        competitor.charge(free).unwrap();
        assert_eq!(pool.granted(), pool.capacity());

        let mutable = Arc::get_mut(&mut ctx).expect("ctx must remain uniquely owned");
        mutable.enable_cursor_accounting().unwrap();
        assert!(
            ctx.granted_bytes() >= lease_bytes,
            "cursor_mode must keep cached-plan reservation backed ({} < {lease_bytes})",
            ctx.granted_bytes()
        );
        ctx.attach_owner();
        super::super::exists::charge_cached_plans(&ctx, &node, lease.as_mut())
            .expect("handoff into RetainedCharge must succeed with zero free pool bytes");
        assert_eq!(
            lease.as_ref().unwrap().bytes,
            0,
            "entire admission lease must be transferred to cached plans"
        );
        drop(lease);
        assert!(ctx.live_bytes() >= lease_bytes);
        drop(node);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        drop(competitor);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn deep_exists_charges_cloned_plan_in_strict_validation_and_drain() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s0> <urn:e0> <urn:n0> .\n<urn:n0> <urn:e1> 0 .\n".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let mut values = String::from("VALUES ?v1 { ");
        for i in 0..20_000 {
            values.push_str(&format!("{i} "));
        }
        values.push('}');
        let q = format!(
            "SELECT ?s {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> ?v1 . {values} }} }}"
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();

        // Measure the exact bytes of one cached plan copy.
        let probe_p = super::super::prepare_query(
            store.snapshot(),
            &parsed,
            &QueryOptions::default(),
            None,
            None,
        )
        .unwrap();
        let mut probe_specs = Vec::new();
        for e in own_exprs(&probe_p.node.children[0].kind) {
            e.exists_specs(&mut probe_specs);
        }
        let probe_cached =
            super::super::exists::unsubstituted_plan(&probe_p.ctx, probe_specs[0]).unwrap();
        let one_copy = cloned_plan_bytes(&probe_cached);
        assert!(
            one_copy >= 160_000,
            "expected >= 160 KiB VALUES plan, got {one_copy}"
        );
        drop(probe_cached);
        drop(probe_p);

        // Budget strictly between 1x and 2x the VALUES plan size: first cached plan fits,
        // cloning a second copy in `exists_streams` or `drain` must fail with BudgetExceeded.
        let tight_limit = one_copy + one_copy / 2;
        let pool = super::super::pool::QueryPool::new(tight_limit);
        let tight_opts = QueryOptions {
            max_memory_bytes: Some(tight_limit),
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let tight_p =
            super::super::prepare_query(store.snapshot(), &parsed, &tight_opts, None, None)
                .unwrap();
        let filter_node = &tight_p.node.children[0];
        let mut specs = Vec::new();
        for e in own_exprs(&filter_node.kind) {
            e.exists_specs(&mut specs);
        }
        let spec = specs[0].clone();
        let cached = super::super::exists::unsubstituted_plan(&tight_p.ctx, &spec)
            .expect("single cached copy must fit in 1.5x budget");
        let err = exists_streams(&tight_p.ctx, &filter_node.kind)
            .expect_err("strict validation clone must fail between 1x and 2x budget");
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded from exists_streams, got {err}"
        );
        assert_eq!(
            spec.plan_cache.strict(),
            None,
            "BudgetExceeded must not cache strict=false"
        );
        let err = drain(&tight_p.ctx, &cached, &mut |_| Ok(()))
            .expect_err("drain clone must fail between 1x and 2x budget");
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded from drain, got {err}"
        );
        let ctx = tight_p.ctx.clone();
        drop(cached);
        drop(spec);
        drop(tight_p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(pool.granted(), 0);

        // With >= 3x budget, both strict validation and drain succeed and release the copy.
        let roomy_limit = one_copy * 4;
        let roomy_pool = super::super::pool::QueryPool::new(roomy_limit);
        let roomy_opts = QueryOptions {
            max_memory_bytes: Some(roomy_limit),
            pool: Some(roomy_pool.clone()),
            ..Default::default()
        };
        let roomy_p =
            super::super::prepare_query(store.snapshot(), &parsed, &roomy_opts, None, None)
                .unwrap();
        let filter_node = &roomy_p.node.children[0];
        let mut specs = Vec::new();
        for e in own_exprs(&filter_node.kind) {
            e.exists_specs(&mut specs);
        }
        let cached = super::super::exists::unsubstituted_plan(&roomy_p.ctx, specs[0]).unwrap();
        let live_after_cache = roomy_p.ctx.live_bytes();
        assert!(exists_streams(&roomy_p.ctx, &filter_node.kind).unwrap());
        assert_eq!(roomy_p.ctx.live_bytes(), live_after_cache);
        let mut rows = 0usize;
        drain(&roomy_p.ctx, &cached, &mut |t| {
            rows += t.len();
            Ok(())
        })
        .unwrap();
        assert_eq!(rows, 1);
        assert_eq!(roomy_p.ctx.live_bytes(), live_after_cache);
        let ctx = roomy_p.ctx.clone();
        drop(cached);
        drop(roomy_p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(roomy_pool.granted(), 0);
    }

    #[test]
    fn deep_exists_clears_speculative_admit_metadata_on_eager_fallback() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::new();
        for i in 0..2_000 {
            ttl.push_str(&format!("<urn:s{i}> <urn:p> <urn:o{i}> .\n"));
            ttl.push_str(&format!("<urn:o{i}> <urn:q> <urn:k{i}> .\n"));
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        // Query with ORDER BY + correlated EXISTS: `largest_output_bytes` exceeds half of a
        // small budget so `memory_admitted` -> `cursor_fits` runs `streams_natively` AND
        // `cursor_state_bytes` -> `keyed_exists_bytes` (populating `PlanCache::admit`),
        // then declines streaming because ORDER BY + key-set state does not fit in half room.
        let q = "SELECT ?s ?o { ?s <urn:p> ?o FILTER EXISTS { ?o <urn:q> ?k } } ORDER BY ?o";
        let parsed = super::super::parse_query(q, None, &[]).unwrap();
        let pool = super::super::pool::QueryPool::new(512 << 10);
        let opts = QueryOptions {
            max_memory_bytes: Some(512 << 10),
            pool: Some(pool.clone()),
            optimizations: Some(super::super::ctx::Optimizations {
                half_join_lower: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut p =
            super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        // Raise estimates so `memory_admitted` triggers `cursor_fits` -> `keyed_exists_bytes`,
        // then `cursor_fits` declines because state * 2 + headroom > admission_room.
        p.node.est = 25_000.0;
        p.node.children[0].est = 25_000.0;
        p.node.children[0].children[0].est = 25_000.0;
        let mut specs = Vec::new();
        fn collect_specs<'a>(n: &'a Node, out: &mut Vec<&'a Arc<super::super::expr::ExistsSpec>>) {
            for e in own_exprs(&n.kind) {
                e.exists_specs(out);
            }
            for c in &n.children {
                collect_specs(c, out);
            }
        }
        collect_specs(&p.node, &mut specs);
        assert_eq!(specs.len(), 1);
        let spec = specs[0].clone();

        // Confirm `cursor_state_bytes` populates `admit` when called directly.
        let _ = cursor_state_bytes(&p.ctx, &p.node, None).unwrap();
        assert!(
            spec.plan_cache.has_cached_admit(),
            "cursor_state_bytes should populate structural admit metadata"
        );
        super::super::exists::clear_cached_plans(&p.node);
        assert!(!spec.plan_cache.has_cached_admit());
        assert!(!spec.plan_cache.has_cached_plan());

        // Now run full `auto_streaming`, which declines streaming and must clear both
        // cached plans and structural admit metadata before returning.
        assert!(
            !auto_streaming(&p.ctx, &p.node, p.kind, &CursorOptions::default()).unwrap(),
            "expected cursor_fits to decline streaming"
        );
        assert!(
            !spec.plan_cache.has_cached_plan(),
            "eager fallback must clear cached plan"
        );
        assert!(
            !spec.plan_cache.has_cached_admit(),
            "eager fallback must clear cached admit metadata"
        );
        let ctx = p.ctx.clone();
        drop(spec);
        drop(p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn deep_exists_original_deadline_and_mid_admission_abort_cleanup() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        struct ResetHook;
        impl Drop for ResetHook {
            fn drop(&mut self) {
                super::super::exists::AFTER_CACHE_PLAN_HOOK.with(|h| *h.borrow_mut() = None);
            }
        }

        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("<urn:s0> <urn:e0> <urn:n0> .\n");
        for level in 0..16 {
            ttl.push_str(&format!(
                "<urn:n{level}> <urn:e{}> <urn:n{}> .\n",
                level + 1,
                level + 1
            ));
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let q = format!(
            "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0{} }}",
            nested_exists_body(16, false, "")
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();

        // 1. A relative timeout already expired relative to `started` (before parsing) must
        // fail in `prepare_query` before automatic admission builds any EXISTS plan.
        super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.set(0));
        let expired_start = Instant::now() - Duration::from_secs(2);
        let err = super::super::prepare_query(
            store.snapshot(),
            &parsed,
            &QueryOptions {
                timeout: Some(Duration::from_millis(50)),
                ..Default::default()
            },
            Some(expired_start),
            Some((&CursorOptions::default(), &q)),
        )
        .err()
        .expect("already-expired relative timeout from started must fail");
        assert!(matches!(err, Error::Timeout), "expected Timeout, got {err}");
        assert_eq!(
            super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.get()),
            0,
            "expired query must not plan EXISTS during admission"
        );

        // 2. Deterministic mid-admission cancellation after caching the 1st nested plan:
        // must stop immediately, return Cancelled, and clean up the partially populated cache.
        let pool = super::super::pool::QueryPool::new(16 << 20);
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = QueryOptions {
            cancel: Some(cancel.clone()),
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let mut p =
            super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let mut group = &mut p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &mut group.children[0];
        }
        group.children[0].est = AUTO_GROUP_ROWS;
        let mut specs = Vec::new();
        for e in own_exprs(&group.children[0].kind) {
            e.exists_specs(&mut specs);
        }
        let outer_spec = specs[0].clone();
        super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.set(0));
        {
            let _reset = ResetHook;
            let cancel_hook = cancel.clone();
            super::super::exists::AFTER_CACHE_PLAN_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |count| {
                    if count == 1 {
                        cancel_hook.store(true, Ordering::SeqCst);
                    }
                }));
            });
            let err =
                auto_streaming(&p.ctx, &p.node, p.kind, &CursorOptions::default()).unwrap_err();
            assert!(
                matches!(err, Error::Cancelled),
                "expected Cancelled, got {err}"
            );
        }
        assert_eq!(
            super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.get()),
            1,
            "cancellation after 1st cached plan must stop before planning deeper levels"
        );
        assert!(
            !outer_spec.plan_cache.has_cached_plan() && !outer_spec.plan_cache.has_cached_admit(),
            "partially populated cache must be cleaned up on cancellation"
        );
        let ctx = p.ctx.clone();
        drop(outer_spec);
        drop(p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(pool.granted(), 0);

        // 3. Deterministic mid-admission timeout after caching the 1st nested plan.
        struct ResetDeadline;
        impl Drop for ResetDeadline {
            fn drop(&mut self) {
                super::super::ctx::TEST_DEADLINE_EXPIRED.with(|f| f.set(false));
            }
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        let opts = QueryOptions {
            deadline: Some(deadline),
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let mut p =
            super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let mut group = &mut p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &mut group.children[0];
        }
        group.children[0].est = AUTO_GROUP_ROWS;
        let mut specs = Vec::new();
        for e in own_exprs(&group.children[0].kind) {
            e.exists_specs(&mut specs);
        }
        let outer_spec = specs[0].clone();
        super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.set(0));
        {
            let _reset = ResetHook;
            let _reset_deadline = ResetDeadline;
            super::super::exists::AFTER_CACHE_PLAN_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |count| {
                    if count == 1 {
                        super::super::ctx::TEST_DEADLINE_EXPIRED.with(|f| f.set(true));
                    }
                }));
            });
            let err =
                auto_streaming(&p.ctx, &p.node, p.kind, &CursorOptions::default()).unwrap_err();
            assert!(matches!(err, Error::Timeout), "expected Timeout, got {err}");
        }
        assert_eq!(
            super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.get()),
            1,
            "timeout after 1st cached plan must stop before planning deeper levels"
        );
        assert!(
            !outer_spec.plan_cache.has_cached_plan() && !outer_spec.plan_cache.has_cached_admit(),
            "partially populated cache must be cleaned up on timeout"
        );
        let ctx = p.ctx.clone();
        drop(outer_spec);
        drop(p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn deep_exists_small_spill_query_skips_speculative_planning() {
        use crate::io::Source;
        use crate::spill::{Spill, SpillOptions};
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::from("<urn:s0> <urn:e0> <urn:n0> .\n");
        for level in 0..8 {
            ttl.push_str(&format!(
                "<urn:n{level}> <urn:e{}> <urn:n{}> .\n",
                level + 1,
                level + 1
            ));
        }
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let q = format!(
            "SELECT ?s {{ ?s <urn:e0> ?v0{} }}",
            nested_exists_body(8, false, "")
        );
        let tmp = tempfile::tempdir().unwrap();
        let spill = Spill::open(&SpillOptions {
            dir: tmp.path().to_path_buf(),
            max_bytes: 1 << 30,
            query_bytes: 1 << 30,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();
        super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.set(0));
        let prepared = super::super::prepare_query(
            store.snapshot(),
            &parsed,
            &QueryOptions {
                spill: Some(spill),
                ..Default::default()
            },
            Some(Instant::now()),
            Some((&CursorOptions::default(), &q)),
        )
        .unwrap();
        assert!(
            !prepared.ctx.streams(),
            "small query with spill enabled should stay eager"
        );
        assert_eq!(
            super::super::exists::EXISTS_PLANS_BUILT.with(|n| n.get()),
            0,
            "small eager query with spill enabled must not speculatively plan EXISTS in spill_admitted"
        );
    }

    #[test]
    fn deep_exists_wide_expression_preplanning_and_clone_accounting() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s0> <urn:e0> <urn:n0> .\n<urn:n0> <urn:e1> <urn:n1> .\n<urn:n2> <urn:e1> <urn:n1> .\n".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let list_len = 20_000usize;
        let mut in_list = String::with_capacity(list_len * 4);
        for i in 0..list_len {
            if i > 0 {
                in_list.push_str(", ");
            }
            in_list.push_str("?v1");
        }
        let q = format!(
            "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> ?v1 FILTER(?v1 IN ({in_list})) }} }}"
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();

        // Measure one cached plan's retained and cloned bytes: must cover the full Vec<Expr>.
        let probe_opts = QueryOptions {
            optimizations: Some(super::super::ctx::Optimizations {
                half_join_lower: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let probe_p =
            super::super::prepare_query(store.snapshot(), &parsed, &probe_opts, None, None)
                .unwrap();
        let mut group = &probe_p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &group.children[0];
        }
        let mut probe_specs = Vec::new();
        for e in own_exprs(&group.children[0].kind) {
            e.exists_specs(&mut probe_specs);
        }
        assert_eq!(probe_specs.len(), 1);
        let probe_cached =
            super::super::exists::unsubstituted_plan(&probe_p.ctx, probe_specs[0]).unwrap();
        let min_vec_bytes = (list_len * std::mem::size_of::<Expr>()) as u64;
        let retained_bytes = plan_bytes(&probe_cached);
        let one_copy = cloned_plan_bytes(&probe_cached);
        assert!(
            retained_bytes >= min_vec_bytes,
            "plan_bytes ({retained_bytes}) must include wide Expr::In Vec<Expr> (>= {min_vec_bytes})"
        );
        assert!(
            one_copy >= min_vec_bytes,
            "cloned_plan_bytes ({one_copy}) must include wide Expr::In Vec<Expr> (>= {min_vec_bytes})"
        );
        drop(probe_cached);
        drop(probe_p);

        // 1. Pre-planning: budget above shallow node estimate (64 KiB) and well below
        //    the wide Expr::In Vec<Expr> allocation must refuse before allocating.
        let low_limit = 64 << 10;
        assert!(low_limit < min_vec_bytes);
        let low_pool = super::super::pool::QueryPool::new(low_limit);
        let low_opts = QueryOptions {
            max_memory_bytes: Some(low_limit),
            pool: Some(low_pool.clone()),
            optimizations: Some(super::super::ctx::Optimizations {
                half_join_lower: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut low_p =
            super::super::prepare_query(store.snapshot(), &parsed, &low_opts, None, None).unwrap();
        let mut group = &mut low_p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &mut group.children[0];
        }
        group.children[0].est = AUTO_GROUP_ROWS;
        let mut specs = Vec::new();
        for e in own_exprs(&group.children[0].kind) {
            e.exists_specs(&mut specs);
        }
        let spec = specs[0].clone();
        let err = super::super::exists::unsubstituted_plan(&low_p.ctx, &spec)
            .err()
            .expect("wide expression inside EXISTS must fail under low budget before allocating");
        assert!(matches!(err, Error::BudgetExceeded(_)), "got {err}");
        assert!(!spec.plan_cache.has_cached_plan());
        assert!(
            low_p.ctx.mem_peak() <= low_limit,
            "peak {} exceeded low limit {low_limit}",
            low_p.ctx.mem_peak()
        );
        assert!(
            !auto_streaming(
                &low_p.ctx,
                &low_p.node,
                low_p.kind,
                &CursorOptions::default()
            )
            .unwrap()
        );
        assert!(!spec.plan_cache.has_cached_plan());
        let ctx = low_p.ctx.clone();
        drop(spec);
        drop(low_p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(low_pool.granted(), 0);

        // 2. Planning-time overlap for multi-option scan (?v0 <urn:e1> ?v1 has Pso and Pos):
        //    under 1.5x one copy, scan option selection clones the wide filter while the
        //    original is live and must refuse before allocating the second copy.
        let tight_limit = retained_bytes + one_copy / 2;
        let tight_pool = super::super::pool::QueryPool::new(tight_limit);
        let tight_opts = QueryOptions {
            max_memory_bytes: Some(tight_limit),
            pool: Some(tight_pool.clone()),
            optimizations: Some(super::super::ctx::Optimizations {
                sampled_filters: false,
                half_join_lower: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let tight_p =
            super::super::prepare_query(store.snapshot(), &parsed, &tight_opts, None, None)
                .unwrap();
        let mut group = &tight_p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &group.children[0];
        }
        let filter_node = &group.children[0];
        let mut specs = Vec::new();
        for e in own_exprs(&filter_node.kind) {
            e.exists_specs(&mut specs);
        }
        let spec = specs[0].clone();
        let err = super::super::exists::unsubstituted_plan(&tight_p.ctx, &spec)
            .err()
            .expect("multi-option scan filter clone must fail under 1.5x budget");
        assert!(matches!(err, Error::BudgetExceeded(_)), "got {err}");
        assert!(!spec.plan_cache.has_cached_plan());
        assert!(
            tight_p.ctx.mem_peak() <= tight_limit,
            "peak {} exceeded tight limit {tight_limit}",
            tight_p.ctx.mem_peak()
        );
        let ctx = tight_p.ctx.clone();
        drop(spec);
        drop(tight_p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(tight_pool.granted(), 0);

        // 3. Single-option scan (?v0 <urn:e1> <urn:n1> has only Pos, so planning makes no
        //    filter copy): 1.5x budget fits the cached plan, while cloning in exists_streams
        //    and drain fails with BudgetExceeded.
        let mut v0_list = String::with_capacity(list_len * 4);
        for i in 0..list_len {
            if i > 0 {
                v0_list.push_str(", ");
            }
            v0_list.push_str("?v0");
        }
        let single_q = format!(
            "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> <urn:n1> FILTER(?v0 IN ({v0_list})) }} }}"
        );
        let single_parsed = super::super::parse_query(&single_q, None, &[]).unwrap();
        let single_pool = super::super::pool::QueryPool::new(tight_limit);
        let single_opts = QueryOptions {
            max_memory_bytes: Some(tight_limit),
            pool: Some(single_pool.clone()),
            optimizations: Some(super::super::ctx::Optimizations {
                sampled_filters: false,
                half_join_lower: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let single_p =
            super::super::prepare_query(store.snapshot(), &single_parsed, &single_opts, None, None)
                .unwrap();
        let mut group = &single_p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &group.children[0];
        }
        let filter_node = &group.children[0];
        let mut specs = Vec::new();
        for e in own_exprs(&filter_node.kind) {
            e.exists_specs(&mut specs);
        }
        let spec = specs[0].clone();
        let cached = super::super::exists::unsubstituted_plan(&single_p.ctx, &spec)
            .expect("single-option scan must plan without cloning wide filter in 1.5x budget");
        let err = exists_streams(&single_p.ctx, &filter_node.kind)
            .expect_err("strict validation clone of wide Expr must fail between 1x and 2x budget");
        assert!(matches!(err, Error::BudgetExceeded(_)), "got {err}");
        assert_eq!(spec.plan_cache.strict(), None);
        let err = drain(&single_p.ctx, &cached, &mut |_| Ok(()))
            .expect_err("drain clone of wide Expr must fail between 1x and 2x budget");
        assert!(matches!(err, Error::BudgetExceeded(_)), "got {err}");
        let ctx = single_p.ctx.clone();
        drop(cached);
        drop(spec);
        drop(single_p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(single_pool.granted(), 0);

        let roomy_limit = retained_bytes.saturating_add(one_copy).saturating_mul(2);
        let roomy_pool = super::super::pool::QueryPool::new(roomy_limit);
        let roomy_opts = QueryOptions {
            max_memory_bytes: Some(roomy_limit),
            pool: Some(roomy_pool.clone()),
            optimizations: Some(super::super::ctx::Optimizations {
                sampled_filters: false,
                half_join_lower: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let roomy_p =
            super::super::prepare_query(store.snapshot(), &parsed, &roomy_opts, None, None)
                .unwrap();
        let mut group = &roomy_p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &group.children[0];
        }
        let filter_node = &group.children[0];
        let mut specs = Vec::new();
        for e in own_exprs(&filter_node.kind) {
            e.exists_specs(&mut specs);
        }
        let cached = super::super::exists::unsubstituted_plan(&roomy_p.ctx, specs[0]).unwrap();
        let live_after_cache = roomy_p.ctx.live_bytes();
        assert!(exists_streams(&roomy_p.ctx, &filter_node.kind).unwrap());
        assert_eq!(roomy_p.ctx.live_bytes(), live_after_cache);
        let mut rows = 0usize;
        drain(&roomy_p.ctx, &cached, &mut |t| {
            rows += t.len();
            Ok(())
        })
        .unwrap();
        assert_eq!(rows, 2);
        assert_eq!(roomy_p.ctx.live_bytes(), live_after_cache);
        let ctx = roomy_p.ctx.clone();
        drop(cached);
        drop(roomy_p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(roomy_pool.granted(), 0);
    }

    #[test]
    fn deep_exists_values_dedup_rehash_respects_tight_budget() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s0> <urn:e0> <urn:n0> .\n<urn:n0> <urn:e1> 0 .\n".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        // 4,096 distinct inline integers: VALUES column table is ~32 KiB, while a full
        // dedup map rehash (old + new buckets) needs > 200 KiB. Under a 96 KiB budget,
        // VALUES must fall back to uncached interning instead of exceeding the budget.
        let mut values = String::from("VALUES ?v1 { ");
        for i in 0..4_096 {
            values.push_str(&format!("{i} "));
        }
        values.push('}');
        let q = format!(
            "SELECT ?s {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> ?v1 . {values} }} }}"
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();
        let limit = 96 << 10;
        let pool = super::super::pool::QueryPool::new(limit);
        let opts = QueryOptions {
            max_memory_bytes: Some(limit),
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let p = super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let mut specs = Vec::new();
        for e in own_exprs(&p.node.children[0].kind) {
            e.exists_specs(&mut specs);
        }
        let cached = super::super::exists::unsubstituted_plan(&p.ctx, specs[0])
            .expect("VALUES must fall back to uncached interning when dedup rehash does not fit");
        assert!(
            p.ctx.mem_peak() <= limit,
            "peak {} exceeded limit {limit}",
            p.ctx.mem_peak()
        );
        let ctx = p.ctx.clone();
        drop(cached);
        drop(p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn deep_exists_auto_entrypoint_handles_tight_validation_clone_budget() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        // Enough outer rows so after single-conjunct FILTER_SELECTIVITY (0.3) the group
        // input still exceeds AUTO_GROUP_ROWS (20,000) naturally.
        let mut ttl = String::with_capacity(70_000 * 32);
        for i in 0..70_000 {
            ttl.push_str(&format!("<urn:s0> <urn:e0> <urn:n{i}> .\n"));
        }
        ttl.push_str("<urn:n0> <urn:e1> 0 .\n");
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let mut values = String::from("VALUES ?v1 { ");
        for i in 0..20_000 {
            values.push_str(&format!("{i} "));
        }
        values.push('}');
        // A comment as long as sixteen times the VALUES text keeps the text's opening
        // charge, which counts each byte once, past the cursor's headroom.
        let q = format!(
            "SELECT (COUNT(*) AS ?n) {{ <urn:s0> <urn:e0> ?v0 FILTER (IF(false, EXISTS {{ ?v0 <urn:e1> ?v1 . {values} }}, false)) }}\n#{}",
            "padding".repeat(16 * values.len() / 7)
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();

        // Measure one cached VALUES plan copy, open costs, and cursor headroom.
        let probe_p = super::super::prepare_query(
            store.snapshot(),
            &parsed,
            &QueryOptions::default(),
            None,
            None,
        )
        .unwrap();
        let mut group = &probe_p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &group.children[0];
        }
        assert!(
            group.children[0].est >= AUTO_GROUP_ROWS,
            "expected grouped input est ({}) >= AUTO_GROUP_ROWS",
            group.children[0].est
        );
        assert!(
            auto_streaming_lease(
                &probe_p.ctx,
                &probe_p.node,
                Some(&probe_p.pattern),
                &q,
                probe_p.kind,
                &CursorOptions::default(),
            )
            .unwrap()
            .0,
            "roomy budget must admit grouped query to streaming"
        );
        let mut specs = Vec::new();
        for e in own_exprs(&group.children[0].kind) {
            e.exists_specs(&mut specs);
        }
        let cached = super::super::exists::unsubstituted_plan(&probe_p.ctx, specs[0]).unwrap();
        let one_copy = cloned_plan_bytes(&cached);
        let cached_bytes = plan_bytes(&cached);
        let base_headroom =
            cursor_headroom(&probe_p.ctx, &probe_p.node, &CursorOptions::default(), true);
        let outer_plan = plan_bytes(&probe_p.node);
        let (open_retained, open_peak) =
            cursor_open_bytes(&probe_p.ctx, &probe_p.node, Some(&probe_p.pattern), &q).unwrap();
        assert!(
            open_retained > outer_plan.saturating_add(q.len() as u64),
            "open_retained ({open_retained}) must include query text + Variables credit"
        );
        assert!(
            open_peak >= open_retained.saturating_add(one_copy),
            "open_peak ({open_peak}) must include validation_clone_peak"
        );
        drop(cached);
        drop(probe_p);

        // 1. Large query text + opening charges: budget that fits cached plan + outer
        //    plan_bytes + validation_clone_peak + headroom, but NOT query.len() +
        //    Variables credit, must refuse in auto_streaming_lease.
        let text_limit = cached_bytes
            .saturating_add(outer_plan)
            .saturating_add(one_copy)
            .saturating_add(base_headroom);
        assert!(
            text_limit < cached_bytes.saturating_add(open_peak),
            "expected query text to push open_peak past text_limit"
        );
        let pool = super::super::pool::QueryPool::new(text_limit);
        let opts = QueryOptions {
            max_memory_bytes: Some(text_limit),
            pool: Some(pool.clone()),
            ..Default::default()
        };

        let p = super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let (streamed, lease) = auto_streaming_lease(
            &p.ctx,
            &p.node,
            Some(&p.pattern),
            &q,
            p.kind,
            &CursorOptions::default(),
        )
        .unwrap();
        assert!(
            !streamed && lease.is_none(),
            "auto_streaming_lease must refuse when full open_peak (including query text) exceeds budget"
        );
        drop(p);
        assert_eq!(pool.granted(), 0);

        // Real Auto entry point: succeeds and returns COUNT = 0 instead of failing with
        // BudgetExceeded at cursor open.
        let exec = query_execution(
            store.snapshot(),
            &q,
            &opts,
            &CursorOptions::default(),
            ExecutionMode::Auto,
        )
        .expect("Auto execution must answer short-circuited grouped EXISTS under tight budget");
        let count_term = match exec {
            QueryExecution::Eager(r) => {
                let res = r.into_result();
                let rows = res.rows().unwrap();
                assert_eq!(rows.len(), 1);
                rows.row(0).unwrap().values()[0].clone()
            }
            QueryExecution::Select(mut c) => {
                let mut found = None;
                let mut n = 0;
                while let Some(b) = c.next_batch().unwrap() {
                    n += b.len();
                    if !b.is_empty() {
                        found = b.term(0, 0).unwrap().map(|t| t.as_term().clone());
                    }
                }
                assert_eq!(n, 1);
                found
            }
            _ => panic!("expected SELECT execution"),
        };
        assert_eq!(
            count_term,
            Some(oxrdf::Term::Literal(oxrdf::Literal::from(0i64))),
            "expected COUNT(*) = 0"
        );
        assert_eq!(pool.granted(), 0);

        // Use the same query text and plan shape both times. The charged cached
        // plan reduces the room available for the two phases.
        let cursor = CursorOptions::default();
        let prepare = |opts: &QueryOptions| {
            let mut p =
                super::super::prepare_query(store.snapshot(), &parsed, opts, None, None).unwrap();
            let mut g = &mut p.node;
            while !matches!(g.kind, Kind::Group { .. }) {
                g = &mut g.children[0];
            }
            g.est = 2_000.0;
            p
        };
        let phases = |p: &super::super::PreparedQuery,
                      admission: &super::super::ctx::Charge<'_>| {
            assert!(streams_natively_with_admission(&p.ctx, &p.node, Some(admission)).unwrap());
            let (retained, open) =
                cursor_open_bytes(&p.ctx, &p.node, Some(&p.pattern), "").unwrap();
            let state = cursor_state_bytes(&p.ctx, &p.node, Some(admission)).unwrap();
            let headroom = cursor_headroom(&p.ctx, &p.node, &cursor, false) as f64;
            assert!(state.is_finite());
            (open, state * 2.0 + headroom, retained)
        };
        let fixed_limit = 16 << 20;
        let roomy = prepare(&QueryOptions {
            max_memory_bytes: Some(fixed_limit),
            ..Default::default()
        });
        let admission = roomy.ctx.charge(0).unwrap();
        let (open, pull, retained) = phases(&roomy, &admission);
        let tight_phase =
            roomy.ctx.live_bytes() + open.max(retained + pull.ceil() as u64) + (16 << 10);
        drop(admission);
        drop(roomy);
        let pool = super::super::pool::QueryPool::new(tight_phase);
        let split = prepare(&QueryOptions {
            max_memory_bytes: Some(fixed_limit),
            pool: Some(pool.clone()),
            ..Default::default()
        });
        let admission = split.ctx.charge(0).unwrap();
        let (open, pull, retained) = phases(&split, &admission);
        let room = admission_room_bytes(&split.ctx);
        assert!(split.ctx.live_bytes() >= cached_bytes);
        assert!(open <= room, "opening needs {open}, room {room}");
        assert!(retained as f64 + pull <= room as f64, "pull does not fit");
        assert!(
            open as f64 + pull > room as f64,
            "summed phases still fit: open={open}, pull={pull}, room={room}"
        );
        assert!(
            cursor_fits(
                &split.ctx,
                &split.node,
                Some(&split.pattern),
                "",
                split.kind,
                &cursor,
                false,
                Some(&admission),
            )
            .unwrap()
        );
        drop(admission);
        drop(split);
        assert_eq!(pool.granted(), 0);

        // An ASK uses the same opening reservation. Its short-circuit means the
        // inner VALUES are never executed, but strict cursor validation clones them.
        let ask = format!(
            "ASK {{ <urn:s0> <urn:e0> ?v0 FILTER(IF(false, EXISTS {{ ?v0 <urn:e1> ?v1 . {values} }}, false)) }}"
        );
        let ask_parsed = super::super::parse_query(&ask, None, &[]).unwrap();
        let roomy = super::super::prepare_query(
            store.snapshot(),
            &ask_parsed,
            &QueryOptions::default(),
            None,
            None,
        )
        .unwrap();
        assert!(!super::super::demand::whole_slice(&roomy.node));
        let mut filter = &roomy.node;
        while !matches!(filter.kind, Kind::Filter(_)) {
            filter = &filter.children[0];
        }
        let mut specs = Vec::new();
        for expr in own_exprs(&filter.kind) {
            expr.exists_specs(&mut specs);
        }
        assert_eq!(specs.len(), 1);
        super::super::exists::unsubstituted_plan(&roomy.ctx, specs[0]).unwrap();
        let (retained, opening) =
            cursor_open_bytes(&roomy.ctx, &roomy.node, Some(&roomy.pattern), &ask).unwrap();
        assert!(opening > retained);
        let clone_limit = roomy.ctx.live_bytes() + retained + (opening - retained) / 2;
        let opts = QueryOptions {
            max_memory_bytes: Some(clone_limit),
            ..Default::default()
        };
        let prepare_ask = |query| {
            super::super::prepare_query(
                store.snapshot(),
                &ask_parsed,
                &opts,
                Some(Instant::now()),
                Some((&cursor, query)),
            )
            .unwrap()
        };
        let tight = prepare_ask(&ask);
        assert!(tight.ctx.streams(), "the fixed opening costs fit");
        let levels = tight.plan_depth;
        let error = from_prepared(
            tight,
            &ask_parsed,
            &ask,
            &opts,
            &cursor,
            Instant::now(),
            0.0,
            0.0,
            levels,
            QueryKind::Ask,
        )
        .err()
        .expect("the EXISTS validation plan and its clone cannot fit together");
        assert!(matches!(error, Error::BudgetExceeded(_)), "{error}");
        let result = query_execution(store.snapshot(), &ask, &opts, &cursor, ExecutionMode::Auto)
            .expect("Auto ASK must retry a memory refusal before pulling");
        let QueryExecution::Eager(result) = result else {
            panic!("expected eager ASK fallback");
        };
        assert!(!result.value());

        let padded = format!("{ask}\n#{}", "padding".repeat(1 << 20));
        let tight = prepare_ask(&padded);
        assert!(padded.len() as u64 > clone_limit);
        assert!(!tight.ctx.streams(), "the fixed opening costs do not fit");
    }

    #[test]
    fn deep_exists_retains_admit_metadata_charge_across_planned_batches() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::new();
        // Enough inner triples so `cost / ROW_EVAL_COST > 2` and the first two single-key
        // outer batches stay in `State::Planned` without building the key set yet.
        for i in 0..3_000 {
            ttl.push_str(&format!("<urn:n0> <urn:e1> <urn:y{i}> .\n"));
        }
        ttl.push_str("<urn:s0> <urn:e0> <urn:n0> .\n<urn:s1> <urn:e0> <urn:n1> .\n");
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        // 2,000 filter-only (`risky`) variables alongside 1 key variable `?v0` (flat IN list
        // keeps parser depth shallow while populating a large `risky` vector).
        let risky_count = 2_000usize;
        let mut cond = String::with_capacity(risky_count * 8);
        for i in 0..risky_count {
            if i > 0 {
                cond.push_str(", ");
            }
            cond.push_str(&format!("?r{i}"));
        }
        let q = format!(
            "SELECT ?s {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> ?y FILTER(?v0 IN ({cond})) }} }}"
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();
        let pool = super::super::pool::QueryPool::new(64 << 20);
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let p = super::super::prepare_query(
            store.snapshot(),
            &parsed,
            &opts,
            Some(Instant::now()),
            None,
        )
        .unwrap();
        let filter_node = &p.node.children[0];
        let mut specs = Vec::new();
        for e in own_exprs(&filter_node.kind) {
            e.exists_specs(&mut specs);
        }
        let spec = specs[0].clone();
        let input_vars = filter_node.children[0].vars.clone();
        let input_certain = filter_node.children[0].certain.clone();

        // 1. Populate PlanCache::admit via keyed_plan and confirm a second lookup does not
        //    allocate or change live bytes.
        let planned =
            super::super::exists::keyed_plan(&p.ctx, &spec, &input_vars, &input_certain, None)
                .unwrap()
                .expect("expected admitted keyed plan");
        assert!(spec.plan_cache.has_cached_admit());
        let live_after_cache = p.ctx.live_bytes();
        let min_risky_bytes = (risky_count * std::mem::size_of::<VarId>()) as u64;
        let _ = super::super::exists::keyed_plan(&p.ctx, &spec, &input_vars, &input_certain, None)
            .unwrap();
        assert_eq!(p.ctx.live_bytes(), live_after_cache);

        // 2. Drive two single-row batches through `filter_mask` so `admit` consumes the
        //    cached entry into `State::Planned` and remains in `State::Planned` across
        //    both pulls. The retained charge for `AdmitMeta` must remain live.
        let v0 = p.ctx.var("v0");
        let n0 = p
            .ctx
            .intern_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "urn:n0",
            )));
        let n1 = p
            .ctx
            .intern_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "urn:n1",
            )));
        let mut batch1 = Table::new(vec![v0]);
        batch1.push_row(&[n0]);
        let mut batch2 = Table::new(vec![v0]);
        batch2.push_row(&[n1]);
        let filter_expr = match &filter_node.kind {
            Kind::Filter(exprs) => &exprs[0],
            _ => panic!("expected Filter"),
        };

        let _ = super::super::exists::mask(&p.ctx, &batch1, filter_expr).unwrap();
        assert!(
            !spec.plan_cache.has_cached_admit(),
            "admit must consume cached metadata on first batch"
        );
        assert!(
            spec.decor.is_planned(),
            "first batch must leave Decor in State::Planned"
        );
        assert!(
            p.ctx.live_bytes() >= live_after_cache,
            "live bytes ({}) must retain AdmitMeta charge (>= {live_after_cache}, risky >= {min_risky_bytes}) in State::Planned",
            p.ctx.live_bytes()
        );

        let _ = super::super::exists::mask(&p.ctx, &batch2, filter_expr).unwrap();
        assert!(
            spec.decor.is_planned(),
            "second batch must remain in State::Planned"
        );
        assert!(
            p.ctx.live_bytes() >= live_after_cache,
            "live bytes ({}) must keep AdmitMeta charge across batches in State::Planned",
            p.ctx.live_bytes()
        );

        let ctx = p.ctx.clone();
        drop(planned);
        drop(spec);
        drop(p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn deep_exists_failed_transition_clears_caches_before_lease_release() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s0> <urn:e0> <urn:n0> .\n<urn:n0> <urn:e1> 0 .\n".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let mut values = String::from("VALUES ?v1 { ");
        for i in 0..16_000 {
            values.push_str(&format!("{i} "));
        }
        values.push('}');
        let q = format!(
            "SELECT (COUNT(*) AS ?n) {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> ?v1 . {values} }} }}"
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();
        let pool = super::super::pool::QueryPool::new(8 << 20);
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let mut ctx = super::super::Ctx::new(store.snapshot());
        ctx.set_grant(opts.query_grant());
        let mut ctx = Arc::new(ctx);
        let mut planner = super::super::plan::Planner::new(&ctx);
        let pattern = match &parsed {
            spargebra::Query::Select { pattern, .. } => pattern,
            _ => unreachable!(),
        };
        let mut node = planner
            .plan(
                pattern,
                &super::super::plan::ActiveGraph::Default,
                Vec::new(),
            )
            .unwrap();
        let mut group = &mut node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &mut group.children[0];
        }
        group.children[0].est = AUTO_GROUP_ROWS;
        let mut specs = Vec::new();
        for e in own_exprs(&group.children[0].kind) {
            e.exists_specs(&mut specs);
        }
        let spec = specs[0].clone();

        let (streamed, lease) = auto_streaming_lease(
            &ctx,
            &node,
            Some(pattern),
            &q,
            QueryKind::Select,
            &CursorOptions::default(),
        )
        .unwrap();
        assert!(streamed);
        assert!(spec.plan_cache.has_cached_plan());
        assert!(lease.as_ref().is_some_and(|l| l.bytes >= 128_000));

        // Hold an extra Arc clone so finalize_auto_streaming fails at Arc::get_mut before
        // enable_cursor_accounting; ClearOnDrop must clear speculative caches before the
        // lease drops and releases its pool bytes.
        let extra_ref = ctx.clone();
        let err = super::super::finalize_auto_streaming(&mut ctx, &node, lease)
            .expect_err("shared ctx must fail transition");
        assert!(matches!(err, Error::Invalid(_)), "got {err}");
        assert!(
            !spec.plan_cache.has_cached_plan() && !spec.plan_cache.has_cached_admit(),
            "failed transition must clear speculative caches before dropping lease"
        );
        assert_eq!(ctx.live_bytes(), 0);
        drop(spec);
        drop(node);
        drop(extra_ref);
        drop(ctx);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn deep_exists_wide_filter_over_union_and_nested_var_scratch() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s0> <urn:e0> <urn:n0> .\n<urn:n0> <urn:e1> <urn:n1> .\n<urn:n1> <urn:e2> <urn:n2> .\n".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        let width = 20_000;
        let repeated = vec!["?v0"; width].join(", ");
        let plan = |q: &str, limit| {
            let parsed = super::super::parse_query(q, None, &[]).unwrap();
            let opts = QueryOptions {
                max_memory_bytes: limit,
                optimizations: Some(super::super::ctx::Optimizations {
                    half_join_lower: false,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let prepared =
                super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
            let mut specs = Vec::new();
            for expr in own_exprs(&prepared.node.children[0].kind) {
                expr.exists_specs(&mut specs);
            }
            let spec = specs[0].clone();
            (prepared, spec)
        };
        // Precompile the original expression outside the allocation observer so a
        // refusal at final reconciliation cannot hide a clone in an arm or join.
        for (pattern, needle) in [
            (
                "{ { ?v0 <urn:absent> ?v1 } UNION { ?v0 <urn:e1> ?v1 } }",
                "?v0",
            ),
            ("?v0 <urn:e1> ?v1 . ?v1 <urn:e2> ?v2", "?v0"),
            ("?v0 <urn:e1> ?v1 . ?v1 <urn:e2> ?v2", "?v2"),
        ] {
            let q = format!(
                "SELECT ?s {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ {pattern} FILTER({needle} IN ({repeated})) }} }}"
            );
            let expr_copy = width * size_of::<Expr>();
            let limit = (expr_copy + expr_copy / 2) as u64;
            let (tight, spec) = plan(&q, Some(limit));
            let spargebra::algebra::GraphPattern::Filter { expr, inner } = spec.pattern() else {
                panic!("expected inner filter");
            };
            let compiled = super::super::plan::Planner::new(&tight.ctx)
                .compile(expr, &spec.graph)
                .unwrap();
            let filters = vec![compiled];
            let bytes = super::super::checked_layout::expressions_copy_bytes(&filters);
            let held = tight.ctx.charge(bytes).unwrap();
            let mut planner =
                super::super::plan::Planner::for_exists_with_charge(&tight.ctx, &spec, Some(&held));
            let largest = crate::test_alloc::record_largest(|| {
                let err = planner
                    .plan(inner, &spec.graph, filters)
                    .err()
                    .expect("planning must refuse the filter copy");
                assert!(matches!(err, Error::BudgetExceeded(_)), "{pattern}: {err}");
            });
            assert!(largest < expr_copy, "{pattern}: copied {largest} bytes");
            assert!(tight.ctx.mem_peak() <= limit);
        }

        // With long names the rendered strings dwarf the copied compact IDs. The
        // final plan fits but the diagnostic rendering workspace does not.
        let variable = format!("?v{}", "x".repeat(255));
        let values = vec![variable.as_str(); 2_000].join(", ");
        for pattern in [
            format!("{variable} <urn:e1> ?v1"),
            format!("{{ {{ {variable} <urn:e1> ?v1 }} UNION {{ {variable} <urn:e1> ?v1 }} }}"),
        ] {
            let q = format!(
                "SELECT ?s {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ {pattern} FILTER({variable} IN ({values})) }} }}"
            );
            let limit = 1536 << 10;
            let (roomy, spec) = plan(&q, None);
            let cached = super::super::exists::unsubstituted_plan(&roomy.ctx, &spec).unwrap();
            assert!(
                plan_bytes(&cached) <= limit,
                "{pattern}: retained plan needs {}, limit {limit}",
                plan_bytes(&cached)
            );
            let (tight, spec) = plan(&q, Some(limit));
            let largest = crate::test_alloc::record_largest(|| {
                let err = super::super::exists::unsubstituted_plan(&tight.ctx, &spec)
                    .err()
                    .expect("rendering must be refused");
                assert!(matches!(err, Error::BudgetExceeded(_)), "{err}");
            });
            assert!(
                largest < values.len(),
                "rendered filter allocated {largest} bytes"
            );
            assert!(!spec.plan_cache.has_cached_plan());
            assert_eq!(tight.ctx.live_bytes(), 0);
        }

        // Structural key-set admission (admit_meta / certain) with 4,000 distinct
        //    filter-only variables under a tight 32 KiB budget must refuse scratch growth
        //    within the budget and leak nothing.
        let mut risky_list = String::new();
        for i in 0..4_000 {
            if i > 0 {
                risky_list.push_str(", ");
            }
            risky_list.push_str(&format!("?r{i}"));
        }
        let risky_q = format!(
            "SELECT ?s {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> ?v1 FILTER(?v0 IN ({risky_list})) }} }}"
        );
        let risky_parsed = super::super::parse_query(&risky_q, None, &[]).unwrap();
        let admit_limit = 32 << 10;
        let admit_pool = super::super::pool::QueryPool::new(admit_limit);
        let admit_opts = QueryOptions {
            max_memory_bytes: Some(admit_limit),
            pool: Some(admit_pool.clone()),
            optimizations: Some(super::super::ctx::Optimizations {
                half_join_lower: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let admit_p =
            super::super::prepare_query(store.snapshot(), &risky_parsed, &admit_opts, None, None)
                .unwrap();
        let filter_node = &admit_p.node.children[0];
        let mut specs = Vec::new();
        for e in own_exprs(&filter_node.kind) {
            e.exists_specs(&mut specs);
        }
        let spec = specs[0].clone();
        let input_vars = filter_node.children[0].vars.clone();
        let input_certain = filter_node.children[0].certain.clone();
        let planned = super::super::exists::keyed_plan(
            &admit_p.ctx,
            &spec,
            &input_vars,
            &input_certain,
            None,
        )
        .unwrap();
        assert!(
            planned.is_none(),
            "structural admission with 4,000 risky vars must decline under 32 KiB budget"
        );
        assert!(!spec.plan_cache.has_cached_admit());
        assert!(
            admit_p.ctx.mem_peak() <= admit_limit,
            "peak {} exceeded admit limit {admit_limit}",
            admit_p.ctx.mem_peak()
        );
        let ctx = admit_p.ctx.clone();
        drop(spec);
        drop(admit_p);
        assert_eq!(ctx.live_bytes(), 0);
        drop(ctx);
        assert_eq!(admit_pool.granted(), 0);
    }

    #[test]
    fn deep_exists_filter_preflight_refuses_wide_stored_term_before_decoding() {
        use crate::id::Tag;
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let literal = "x".repeat(512 << 10);
        store
            .load(&[Source::from_bytes(
                format!("<urn:s> <urn:p> \"{literal}\" .").into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let limit = 64 << 10;
        let opts = QueryOptions {
            max_memory_bytes: Some(limit),
            ..Default::default()
        };
        let parsed = super::super::parse_query(
            "SELECT ?s { ?s <urn:p> ?o FILTER EXISTS { ?s <urn:p> ?o } }",
            None,
            &[],
        )
        .unwrap();
        let prepared =
            super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let filter_node = &prepared.node.children[0];
        let mut specs = Vec::new();
        for expr in own_exprs(&filter_node.kind) {
            expr.exists_specs(&mut specs);
        }
        let spec = specs[0];
        let id = prepared
            .ctx
            .intern_term(&oxrdf::Literal::new_simple_literal(literal.as_str()).into());
        assert!(matches!(id.tag(), Tag::Vocab | Tag::Delta));
        assert!(!prepared.ctx.streams());
        assert!(prepared.ctx.memory_remaining() < literal.len() as u64);
        let expr = Expr::SameTerm(
            Box::new(Expr::Var(prepared.ctx.var("o"))),
            Box::new(Expr::Const(id)),
        );
        let held = prepared.ctx.charge(0).unwrap();
        let planner =
            super::super::plan::Planner::for_exists_with_charge(&prepared.ctx, spec, Some(&held));
        let largest = crate::test_alloc::record_largest(|| {
            let error = planner
                .plan_filter_scratch(&filter_node.children[0], std::iter::once(&expr), false)
                .err()
                .expect("admission must refuse the wide stored term");
            assert!(matches!(error, Error::BudgetExceeded(_)), "{error}");
        });
        assert!(
            largest < literal.len(),
            "preflight allocated {largest} bytes while sizing the description"
        );
        assert!(prepared.ctx.mem_peak() <= limit);
    }

    #[test]
    fn deep_exists_filter_preflight_refuses_compact_triple_before_decoding() {
        use crate::id::{Tag, term_key};
        use crate::store::{Store, StoreOptions};
        use oxrdf::{NamedNode, Term, Triple};

        let store = Store::in_memory(StoreOptions::default());
        let levels = 32;
        let mut term = Term::NamedNode(NamedNode::new_unchecked("x:o"));
        for _ in 0..levels {
            term = Triple::new(
                NamedNode::new_unchecked("x:s"),
                NamedNode::new_unchecked("x:p"),
                term,
            )
            .into();
        }
        let mut txn = store.write();
        let id = txn.intern(&term).unwrap();
        let s = txn.intern(&NamedNode::new_unchecked("x:s").into()).unwrap();
        let p = txn.intern(&NamedNode::new_unchecked("x:p").into()).unwrap();
        assert!(txn.insert([s, p, id, Id::DEFAULT_GRAPH]).unwrap());
        txn.commit().unwrap();
        assert_eq!(id.tag(), Tag::Delta);

        let limit = 64 << 10;
        let opts = QueryOptions {
            max_memory_bytes: Some(limit),
            ..Default::default()
        };
        let parsed = super::super::parse_query("SELECT ?o { <x:s> <x:p> ?o }", None, &[]).unwrap();
        let prepared =
            super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let ctx = &prepared.ctx;
        let component_vec = (3 * std::mem::size_of::<Term>()) as u64;
        let old_decode = (term_key(&term).len() as u64) * 8 + 128;
        let live_vectors = levels * component_vec;
        assert!(old_decode < live_vectors);
        let room = (old_decode + live_vectors) / 2;
        let held = ctx.charge(ctx.memory_remaining() - room).unwrap();
        let expr = Expr::Const(id);
        let mut sized = Ok(0);
        let largest = crate::test_alloc::record_largest(|| {
            sized = expr.description_bytes(ctx);
        });
        assert!(
            (largest as u64) < component_vec,
            "description sizing allocated {largest} bytes with only {room} bytes left"
        );
        assert!(matches!(sized, Err(Error::BudgetExceeded(_))), "{sized:?}");
        assert!(ctx.mem_peak() <= limit);
        drop(held);
        assert_eq!(
            expr.description_bytes(ctx).unwrap(),
            expr.display(ctx).len()
        );
    }

    #[test]
    fn deep_exists_auto_ask_open_skips_specs_after_strict_refusal() {
        use super::super::exists::EXISTS_PLANS_BUILT;
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};

        #[derive(Debug)]
        struct LegacyViews;
        impl super::super::viewsvc::ViewSource for LegacyViews {
            fn read_view(
                &self,
                _: &super::super::viewsvc::ViewRead<'_>,
            ) -> Result<super::super::viewsvc::ViewRows> {
                unreachable!("the untaken legacy view EXISTS is never evaluated")
            }
        }

        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s> <urn:p> <urn:o> .".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let query = "ASK { ?s <urn:p> ?o
            FILTER(IF(true, true,
                EXISTS { SERVICE <urn:x-sparkles:view#read> { [] <urn:x-sparkles:view#name> \"v\" ; <urn:x-sparkles:view#bind> ?v } }
                || EXISTS { { ?s <urn:p> ?y FILTER(isIRI(?y)) } UNION { ?s <urn:q> ?y } }
            )) }";
        let opts = QueryOptions {
            views: Some(Arc::new(LegacyViews)),
            ..Default::default()
        };
        for mode in [ExecutionMode::Streaming, ExecutionMode::Auto] {
            EXISTS_PLANS_BUILT.with(|n| n.set(0));
            let execution = query_execution_with_plan(
                store.snapshot(),
                query,
                &opts,
                &CursorOptions::default(),
                mode,
            )
            .unwrap_or_else(|err| panic!("{mode:?}: {}", err.error));
            let QueryExecution::Ask(result) = execution else {
                panic!("{mode:?} should use the permissive ASK cursor");
            };
            assert!(result.value());
            assert_eq!(
                EXISTS_PLANS_BUILT.with(|n| n.get()),
                1,
                "{mode:?} planned another EXISTS after the first strict refusal"
            );
        }
    }

    #[test]
    fn deep_exists_auto_refusal_releases_sample_workspace() {
        use super::super::exists::EXISTS_PLANS_BUILT;
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};

        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s> <urn:p> <urn:o> .\n<urn:o> <urn:q> 7 .".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let var = format!("?v{}", "x".repeat(2_048));
        let query = format!(
            "SELECT (COUNT(*) AS ?n) {{ ?s <urn:p> ?o FILTER EXISTS {{
                ?o <urn:q> {var} FILTER(isLITERAL({var}))
            }} }}"
        );
        let parsed = super::super::parse_query(&query, None, &[]).unwrap();
        let limit = 2 << 20;
        let opts = QueryOptions {
            max_memory_bytes: Some(limit),
            optimizations: Some(super::super::ctx::Optimizations {
                half_join_lower: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let prepare =
            || super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let control = prepare();
        fn spec(node: &Node) -> &super::super::expr::ExistsSpec {
            let mut specs = Vec::new();
            for expr in own_exprs(&node.kind) {
                expr.exists_specs(&mut specs);
            }
            match specs.as_slice() {
                [spec] => spec,
                [] if node.children.len() == 1 => spec(&node.children[0]),
                _ => panic!("expected one EXISTS"),
            }
        }
        super::super::exists::unsubstituted_plan(&control.ctx, spec(&control.node)).unwrap();
        assert!(
            control.ctx.has_sampled(),
            "ordinary planning must sample the FILTER"
        );
        drop(control);

        let mut prepared = prepare();
        let mut group = &mut prepared.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &mut group.children[0];
        }
        group.children[0].est = AUTO_GROUP_ROWS;
        let padded = format!("{query}\n#{}", "padding".repeat(320_000));
        assert!(padded.len() as u64 > limit);
        assert!(!prepared.ctx.has_sampled());
        let baseline = prepared.ctx.live_bytes();
        EXISTS_PLANS_BUILT.with(|n| n.set(0));
        let (streamed, lease) = auto_streaming_lease(
            &prepared.ctx,
            &prepared.node,
            Some(&prepared.pattern),
            &padded,
            prepared.kind,
            &CursorOptions::default(),
        )
        .unwrap();
        assert!(!streamed && lease.is_none());
        assert_eq!(EXISTS_PLANS_BUILT.with(|n| n.get()), 1);
        assert!(!spec(&prepared.node).plan_cache.has_cached_plan());
        assert_eq!(prepared.ctx.live_bytes(), baseline);
        assert!(!prepared.ctx.has_sampled());
    }

    #[test]
    fn deep_exists_memory_retry_refusal_does_not_sample() {
        use super::super::exists::EXISTS_PLANS_BUILT;
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};

        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s> <urn:p> <urn:o> .\n<urn:o> <urn:q> 7 .".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snapshot = store.snapshot();
        assert!(snapshot.delta.is_empty());
        let query = "SELECT ?s { ?s <urn:p> ?o
            FILTER EXISTS { ?o <urn:q> ?y FILTER(isLITERAL(?y)) } }";
        let padded = format!("{query}\n#{}", "padding".repeat(320_000));
        let parsed = super::super::parse_query(&padded, None, &[]).unwrap();
        let limit = 2 << 20;
        assert!(padded.len() as u64 > limit);
        let opts = QueryOptions {
            max_memory_bytes: Some(limit),
            optimizations: Some(super::super::ctx::Optimizations {
                half_join_lower: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let cursor = CursorOptions::default();
        assert!(!snapshot.counts.has_samples());
        EXISTS_PLANS_BUILT.with(|n| n.set(0));
        assert!(
            !fits_without_spill(&snapshot, &parsed, &padded, &opts, &cursor, Instant::now())
                .unwrap()
        );
        assert_eq!(EXISTS_PLANS_BUILT.with(|n| n.get()), 1);
        assert!(
            !snapshot.counts.has_samples(),
            "the refused retry populated the snapshot's sample cache"
        );

        query_execution_with_plan(
            snapshot.clone(),
            query,
            &opts,
            &cursor,
            ExecutionMode::Streaming,
        )
        .unwrap_or_else(|err| panic!("{}", err.error));
        assert!(
            snapshot.counts.has_samples(),
            "the filter must be sampleable"
        );
    }

    #[test]
    fn deep_exists_auto_entrypoint_pool_contention_falls_back_to_eager() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let mut ttl = String::with_capacity(70_000 * 32);
        for i in 0..70_000 {
            ttl.push_str(&format!("<urn:s0> <urn:e0> <urn:n{i}> .\n"));
        }
        ttl.push_str("<urn:n0> <urn:e1> 0 .\n");
        store
            .load(&[Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let mut values = String::from("VALUES ?v1 { ");
        for i in 0..50_000 {
            values.push_str(&format!("{i} "));
        }
        values.push('}');
        let q = format!(
            "SELECT (COUNT(*) AS ?n) {{ <urn:s0> <urn:e0> ?v0 FILTER (IF(false, EXISTS {{ ?v0 <urn:e1> ?v1 . {values} }}, false)) }}"
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();

        // Measure opening peak and cached plan size.
        let probe_p = super::super::prepare_query(
            store.snapshot(),
            &parsed,
            &QueryOptions::default(),
            None,
            None,
        )
        .unwrap();
        let mut group = &probe_p.node;
        while !matches!(group.kind, Kind::Group { .. }) {
            group = &group.children[0];
        }
        assert!(group.children[0].est >= AUTO_GROUP_ROWS);
        let mut specs = Vec::new();
        for e in own_exprs(&group.children[0].kind) {
            e.exists_specs(&mut specs);
        }
        let cached = super::super::exists::unsubstituted_plan(&probe_p.ctx, specs[0]).unwrap();
        let cached_bytes = plan_bytes(&cached);
        let (open_retained, open_peak) =
            cursor_open_bytes(&probe_p.ctx, &probe_p.node, Some(&probe_p.pattern), &q).unwrap();
        let pull_peak = open_retained.saturating_add(cursor_headroom(
            &probe_p.ctx,
            &probe_p.node,
            &CursorOptions::default(),
            true,
        ));
        drop(cached);
        drop(probe_p);

        // Pool-only (no per-query max_memory_bytes) with capacity aligned to QueryPool's
        // 4 MiB GRANULE so a concurrent holder leaves exactly 1 granule (4 MiB) free:
        // enough for speculative admission (~480 KiB) and short-circuited eager execution
        // (~560 KiB), but NOT cursor open (from_prepared > 4.6 MiB).
        let granule = super::super::pool::GRANULE;
        assert!(
            cached_bytes.saturating_add(open_peak) > granule,
            "expected cached + open_peak ({}) > 1 granule ({granule})",
            cached_bytes.saturating_add(open_peak)
        );
        let capacity = cached_bytes
            .saturating_add(open_peak.max(pull_peak))
            .saturating_add(granule)
            .div_ceil(granule)
            .saturating_mul(granule);
        let pool = super::super::pool::QueryPool::new(capacity);
        let opts = QueryOptions {
            max_memory_bytes: None,
            pool: Some(pool.clone()),
            ..Default::default()
        };

        // Confirm auto_streaming_lease admits streaming under this pool capacity.
        let check_p =
            super::super::prepare_query(store.snapshot(), &parsed, &opts, None, None).unwrap();
        let (streamed, _) = auto_streaming_lease(
            &check_p.ctx,
            &check_p.node,
            Some(&check_p.pattern),
            &q,
            check_p.kind,
            &CursorOptions::default(),
        )
        .unwrap();
        assert!(streamed, "pool capacity must admit cursor streaming");
        drop(check_p);
        assert_eq!(pool.granted(), 0);

        // Occupy all but one 4 MiB granule so prepare_query + auto_streaming_lease
        // commits prepared.ctx.streams() = true, from_prepared fails with ServerMemory,
        // and query_execution falls back to eager execution.
        let competitor_bytes = capacity.saturating_sub(granule);
        let competitor = pool.empty_grant();
        competitor.charge(competitor_bytes).unwrap();
        assert_eq!(pool.granted(), competitor_bytes);

        let cursor = CursorOptions::default();
        let started = Instant::now();
        let prepared = super::super::prepare_query(
            store.snapshot(),
            &parsed,
            &opts,
            Some(started),
            Some((&cursor, &q)),
        )
        .unwrap();
        assert!(prepared.ctx.streams());
        let kind = prepared.kind;
        let depth = prepared.plan_depth;
        let error = from_prepared(
            prepared, &parsed, &q, &opts, &cursor, started, 0.0, 0.0, depth, kind,
        )
        .err()
        .expect("held grant must prevent cursor opening");
        assert!(
            matches!(error, Error::BudgetExceeded(b) if b.kind == crate::error::BudgetKind::ServerMemory),
            "{error:?}"
        );
        assert_eq!(pool.granted(), competitor_bytes);

        let exec = query_execution(
            store.snapshot(),
            &q,
            &opts,
            &CursorOptions::default(),
            ExecutionMode::Auto,
        )
        .expect("from_prepared ServerMemory failure must fall back to eager execution");
        match exec {
            QueryExecution::Eager(r) => {
                let res = r.into_result();
                let rows = res.rows().unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(
                    rows.row(0).unwrap().values()[0],
                    Some(oxrdf::Term::Literal(oxrdf::Literal::from(0i64)))
                );
            }
            QueryExecution::Select(_) => {
                panic!(
                    "expected pre-output eager fallback after from_prepared ServerMemory failure"
                )
            }
            _ => panic!("expected SELECT execution"),
        }
        assert_eq!(
            pool.granted(),
            competitor_bytes,
            "query must release all pool bytes after eager fallback"
        );
        drop(competitor);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn deep_exists_planned_to_built_transfers_metadata_charge_without_double_charge() {
        use crate::io::Source;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"<urn:s0> <urn:e0> <urn:n0> .\n<urn:n0> <urn:e1> <urn:y0> .\n<urn:n1> <urn:e1> <urn:y0> .\n".to_vec(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();

        // 16,000 filter-only (`risky`) variables => 64 KiB for `Vec<VarId>`.
        let risky_count = 16_000usize;
        let mut cond = String::with_capacity(risky_count * 8);
        for i in 0..risky_count {
            if i > 0 {
                cond.push_str(", ");
            }
            cond.push_str(&format!("?r{i}"));
        }
        let q = format!(
            "SELECT ?s {{ ?s <urn:e0> ?v0 FILTER EXISTS {{ ?v0 <urn:e1> <urn:y0> FILTER(?v0 IN ({cond})) }} }}"
        );
        let parsed = super::super::parse_query(&q, None, &[]).unwrap();

        // Measure the exact live bytes in State::Planned (AdmitMeta + cached plan) and the
        // metadata vector size.
        let probe_p = super::super::prepare_query(
            store.snapshot(),
            &parsed,
            &QueryOptions::default(),
            Some(Instant::now()),
            None,
        )
        .unwrap();
        let probe_filter = &probe_p.node.children[0];
        let mut probe_specs = Vec::new();
        for e in own_exprs(&probe_filter.kind) {
            e.exists_specs(&mut probe_specs);
        }
        let probe_spec = probe_specs[0].clone();
        let probe_in_vars = probe_filter.children[0].vars.clone();
        let probe_in_cert = probe_filter.children[0].certain.clone();
        let probe_plan = super::super::exists::keyed_plan(
            &probe_p.ctx,
            &probe_spec,
            &probe_in_vars,
            &probe_in_cert,
            None,
        )
        .unwrap()
        .expect("expected admitted keyed plan");
        let cached_plan_bytes = plan_bytes(&probe_plan);
        let clone_bytes = cloned_plan_bytes(&probe_plan);
        drop(probe_plan);
        drop(probe_spec);
        drop(probe_p);

        let risky_vec_bytes = (risky_count * std::mem::size_of::<VarId>()) as u64;
        assert!(risky_vec_bytes >= 64_000);

        // Test both cursor (`build_streaming`) and attached eager (`build`) transitions:
        // pre-populate `PlanCache` (plan + admit) as automatic admission does, then cap
        // `ctx.mem_limit` to fit `State::Planned` (cached plan + 1x AdmitMeta) + 1x
        // transferred `(keyed, risky)` + build/drain overhead, while strictly below 3x
        // `risky_vec_bytes` so a double-charge in `prepare` + `build`/`build_streaming`
        // would reject the key set.
        let pattern = match &parsed {
            spargebra::Query::Select { pattern, .. } => pattern,
            _ => unreachable!(),
        };
        for streaming in [true, false] {
            let pool = super::super::pool::QueryPool::new(16 << 20);
            let opts = QueryOptions {
                pool: Some(pool.clone()),
                ..Default::default()
            };
            let mut ctx = super::super::Ctx::new(store.snapshot());
            ctx.set_grant(opts.query_grant());
            let mut ctx = Arc::new(ctx);
            let mut planner = super::super::plan::Planner::new(&ctx);
            let node = planner
                .plan(
                    pattern,
                    &super::super::plan::ActiveGraph::Default,
                    Vec::new(),
                )
                .unwrap();
            let filter_node = &node.children[0];
            let mut specs = Vec::new();
            for e in own_exprs(&filter_node.kind) {
                e.exists_specs(&mut specs);
            }
            let spec = specs[0].clone();
            let in_vars = filter_node.children[0].vars.clone();
            let in_cert = filter_node.children[0].certain.clone();
            // Populate speculative caches (uncharged while unattached) using a temporary
            // admission guard so `unsubstituted_plan`'s shallow pre-estimate does not
            // inflate `mem_peak` before we test `State::Planned -> State::Built`.
            {
                let admission = ctx.charge(0).unwrap();
                let planned = super::super::exists::keyed_plan(
                    &ctx,
                    &spec,
                    &in_vars,
                    &in_cert,
                    Some(&admission),
                )
                .unwrap()
                .expect("expected admitted keyed plan");
                drop(planned);
                drop(admission);
            }
            // In streaming mode, `Filter::next` also reserves `ctx.nvars() * 16` scratch,
            // the scan block buffer (`BLOCK_ROWS * 32`), and the input batch buffer
            // (`4096 * 24`) alongside the drain clone while `State::Planned` and `Build`
            // coexist.
            let overhead = if streaming {
                cached_plan_bytes
                    .saturating_add(clone_bytes)
                    .saturating_add((ctx.nvars() as u64).saturating_mul(16))
                    .saturating_add(crate::index::BLOCK_ROWS as u64 * 32)
                    .saturating_add(4096u64.saturating_mul(24))
                    .saturating_add(64 << 10)
            } else {
                cached_plan_bytes
                    .saturating_add((ctx.nvars() as u64).saturating_mul(16))
                    .saturating_add(crate::index::BLOCK_ROWS as u64 * 32)
                    .saturating_add(64 << 10)
            };
            // `2 * risky_vec_bytes + overhead` fits `plan.meta` (1x) + transferred
            // `(keyed, risky)` (1x), plus `risky_vec_bytes / 2` slack (< 3x).
            let limit = overhead
                .saturating_add(risky_vec_bytes.saturating_mul(2))
                .saturating_add(risky_vec_bytes / 2);
            // Now install the tight byte-exact limit and attach the context with charged
            // cached plan + AdmitMeta (matching post-admission State::Planned).
            {
                let mutable = Arc::get_mut(&mut ctx).expect("unique ctx before attach");
                mutable.mem_limit = limit;
                if streaming {
                    mutable.enable_cursor_accounting().unwrap();
                }
            }
            ctx.attach_owner();
            super::super::exists::charge_cached_plans(&ctx, &node, None).unwrap();

            let filter_expr = match &filter_node.kind {
                Kind::Filter(exprs) => &exprs[0],
                _ => panic!("expected Filter"),
            };
            let v0 = ctx.var("v0");
            let n0 = ctx.intern_term(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
                "urn:n0",
            )));
            let mut batch = Table::new(vec![v0]);
            batch.push_row(&[n0]);

            // Force decorrelation so the single-row batch transitions State::Untried ->
            // State::Planned (consuming cached AdmitMeta) -> State::Built immediately.
            struct ResetForce(bool);
            impl Drop for ResetForce {
                fn drop(&mut self) {
                    super::super::exists::FORCE.with(|f| f.set(self.0));
                }
            }
            let _reset_force = ResetForce(super::super::exists::FORCE.with(|f| f.replace(true)));
            let before_peak = ctx.mem_peak();
            assert_eq!(
                super::super::exists::mask(&ctx, &batch, filter_expr).unwrap(),
                Some(vec![false]),
            );
            assert!(ctx.mem_peak() <= limit.max(before_peak));
            drop(_reset_force);
            assert!(
                spec.decor.is_built(),
                "streaming={streaming}: State::Planned -> State::Built must succeed without double-charging risky metadata"
            );
            assert!(
                ctx.live_bytes() >= risky_vec_bytes,
                "streaming={streaming}: Build must retain metadata charge (>= {risky_vec_bytes}), got {}",
                ctx.live_bytes()
            );
            assert!(
                ctx.live_bytes() < risky_vec_bytes.saturating_mul(2),
                "streaming={streaming}: Build must release State::Planned charge after transition, got {}",
                ctx.live_bytes()
            );

            drop(spec);
            drop(node);
            // Cursor-mode vocabulary prefetch retains idle optional headroom on the
            // decode envelope until cursor work teardown releases it.
            ctx.release_work();
            assert_eq!(ctx.live_bytes(), 0);
            drop(ctx);
            assert_eq!(pool.granted(), 0);
        }
    }

    #[test]
    fn cursor_union_limit_shares_shared_values_arc_without_per_branch_clones() {
        let store = crate::store::Store::in_memory(Default::default());
        let snap = store.snapshot();
        let ctx = Ctx::new(snap);
        let v_this = ctx.var("this");
        let n_rows = 4_096usize;
        let col: Vec<Id> = (0..n_rows as i64)
            .map(|i| Id::from_i64(i).unwrap())
            .collect();
        let input = Arc::new(Table {
            vars: vec![v_this],
            cols: vec![col],
            len: n_rows,
            sorted: vec![v_this],
        });

        let n_branches = 64usize;
        let branches: Vec<String> = (0..n_branches)
            .map(|b| format!("{{ BIND({b} AS ?tag) }}"))
            .collect();
        let sparql = format!(
            "SELECT ?this ?tag WHERE {{ {} }} LIMIT 1",
            branches.join(" UNION ")
        );
        let parsed = super::super::parse_query(&sparql, None, &[]).unwrap();
        let spargebra::Query::Select { pattern, .. } = parsed else {
            panic!("expected SELECT");
        };

        let node = {
            let mut planner = super::super::plan::Planner::new(&ctx);
            planner
                .plan_with_input_table(
                    &pattern,
                    &super::super::plan::ActiveGraph::Default,
                    Arc::clone(&input),
                )
                .unwrap()
        };

        let shared_ctx = ctx.into_shared();
        let mut root = Operator::build_for_internal(
            &shared_ctx,
            node.clone(),
            FallbackPolicy::AllowMaterialization,
            true,
            false,
        )
        .unwrap();

        fn count_shared_values(op: &Operator, expected: &Arc<Table>) -> (usize, usize) {
            let mut shared_hits = 0usize;
            let mut owned_hits = 0usize;
            match &op.state {
                State::SharedValues { table, .. } => {
                    assert!(
                        Arc::ptr_eq(table, expected),
                        "SharedValues cursor state must share the caller Arc<Table>"
                    );
                    shared_hits += 1;
                }
                State::Values { .. } => owned_hits += 1,
                _ => {}
            }
            for child in &op.children {
                let (s, o) = count_shared_values(child, expected);
                shared_hits += s;
                owned_hits += o;
            }
            (shared_hits, owned_hits)
        }

        let (shared_leaves, owned_leaves) = count_shared_values(&root, &input);
        assert_eq!(shared_leaves, n_branches);
        assert_eq!(owned_leaves, 0);

        let batch = root
            .next(&shared_ctx, &CursorOptions::default(), 1)
            .unwrap()
            .expect("LIMIT 1 UNION should yield 1 row");
        assert_eq!(batch.table.len, 1);
        assert!(
            root.next(&shared_ctx, &CursorOptions::default(), 1)
                .unwrap()
                .is_none(),
            "LIMIT 1 must stop after 1 row"
        );
        // Pulling 1 row must not copy the 64 * 32 KiB = 2 MiB input payload across branches.
        let one_copy_bytes = (n_rows * std::mem::size_of::<Id>()) as u64;
        assert!(
            shared_ctx.mem_peak() < one_copy_bytes.saturating_mul(2),
            "peak cursor memory {} unexpectedly scaled with UNION branch count",
            shared_ctx.mem_peak()
        );
        drop(batch);
        drop(root);
        drop(node);
        assert_eq!(Arc::strong_count(&input), 1);
    }
}

#[cfg(test)]
mod wire_render_tests {
    use super::*;
    use crate::io::{RdfFormat, Source as IoSource};
    use crate::sparql::results::encode::WireFormat;
    use crate::store::{Store, StoreOptions};

    /// The radix sort orders the pairs exactly as a sort of the pairs does, for ids of
    /// every width, many repeats and a digit that all ids share.
    #[test]
    fn radix_sorted_pairs_match_a_sort_of_the_pairs() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for (n, bits) in [
            (0usize, 8u32),
            (100, 8),
            (511, 20),
            (512, 20),
            (4096, 3),
            (12_288, 24),
            (12_288, 40),
            (5_000, 64),
        ] {
            let mut pairs: Vec<(u64, u32)> = (0..n)
                .map(|cell| {
                    let id = if bits == 64 {
                        next()
                    } else {
                        // a high digit that every id shares, which one pass skips
                        next() & ((1u64 << bits) - 1) | 1 << 50
                    };
                    (id, cell as u32)
                })
                .collect();
            let mut want = pairs.clone();
            want.sort();
            sort_pairs(&ctx, &mut pairs);
            assert_eq!(pairs, want, "{n} pairs of {bits} bits");
        }
    }

    /// A batch whose decoding ahead of the writer fails is reported after every batch
    /// before it is written, also the batches of its own group that decoded, and no batch
    /// after it is written.
    #[test]
    fn a_failed_decode_ahead_writes_the_batches_before_it() {
        let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
        for i in 0..2_000 {
            ttl.push_str(&format!("ex:s{i:05} ex:k \"v{i}\" .\n"));
        }
        let store = store(&ttl);
        let q = "PREFIX ex: <http://example.org/> SELECT ?s ?k WHERE { ?s ex:k ?k }";
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        let cursor_options = CursorOptions {
            batch_rows: 64,
            ..Default::default()
        };
        let firsts = |cursor: &mut QueryCursor| {
            let mut firsts = Vec::new();
            let r = cursor.for_each_wire_decoded(None, WireFormat::Tsv, |_, batch, _| {
                firsts.push(batch.id(0, 0));
                Ok(())
            });
            (firsts, r)
        };
        let mut plain = select_cursor(store.snapshot(), q, &opts, &cursor_options).unwrap();
        let (all, r) = firsts(&mut plain);
        r.unwrap();
        assert!(all.len() >= 20, "{} batches", all.len());
        // the failing batch is the third of a group only with three batches decoding at
        // once, which takes four threads
        if rayon::current_num_threads() < 4 {
            return;
        }
        let mut cursor = select_cursor(store.snapshot(), q, &opts, &cursor_options).unwrap();
        assert!(cursor.ctx.opt.decode_ahead);
        // the third batch of the first group that decodes ahead
        let failing = 3;
        let key = (Arc::as_ptr(&cursor.ctx) as usize, all[failing]);
        WIRE_DECODE_FAILS.lock().push(key);
        let (written, r) = firsts(&mut cursor);
        WIRE_DECODE_FAILS.lock().retain(|k| *k != key);
        let error = r.unwrap_err();
        assert!(
            error.to_string().contains("injected wire decode failure"),
            "{error}"
        );
        assert_eq!(written, all[..failing]);
    }

    fn store(ttl: &str) -> Store {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[IoSource::from_bytes(
                ttl.as_bytes().to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        store
    }

    /// Each rendered row of a batch is its cells' terms laid out as the format's encoder
    /// lays them out (a JSON row with its leading comma), only a row with a blank node of
    /// the vocabulary is left to the per-cell path, and a cache built without rendering
    /// renders nothing.
    #[test]
    fn rendered_rows_are_the_encoded_rows() {
        use crate::sparql::results::encode::{json_key, xml_binding_tag};
        let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
        for i in 0..300 {
            ttl.push_str(&format!("ex:s{i} ex:k \"v{i}\\tx<&>\" .\n"));
            if i % 7 == 0 {
                ttl.push_str(&format!("ex:s{i} ex:v _:b{i} .\n"));
            } else if i % 3 != 0 {
                ttl.push_str(&format!("ex:s{i} ex:v {i} .\n"));
            }
        }
        let store = store(&ttl);
        let q = "PREFIX ex: <http://example.org/> \
                 SELECT ?s ?k ?v WHERE { ?s ex:k ?k OPTIONAL { ?s ex:v ?v } }";
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        for wire in [
            WireFormat::Tsv,
            WireFormat::Csv,
            WireFormat::Json,
            WireFormat::Xml,
        ] {
            let mut cursor = select_cursor(
                store.snapshot(),
                q,
                &opts,
                &CursorOptions {
                    batch_rows: 4096,
                    ..Default::default()
                },
            )
            .unwrap();
            let batch = cursor.next_batch_at_most(usize::MAX).unwrap().unwrap();
            assert_eq!(batch.len(), 300);
            let cache = batch.wire_cache_rendered(wire, 0).unwrap().unwrap();
            let decoded = WireDecodedBatch::new(&batch, cache);
            let mut rendered = 0;
            for row in 0..batch.len() {
                // the row as its cells' terms format it
                let mut want = Vec::new();
                let mut bnode = false;
                let mut bound = 0;
                let open: &[u8] = match wire {
                    WireFormat::Json => b",{",
                    WireFormat::Xml => b"<result>",
                    _ => b"",
                };
                want.extend_from_slice(open);
                for column in 0..batch.width() {
                    let term = batch.term(row, column).unwrap();
                    let name = &batch.variables()[column];
                    match wire {
                        WireFormat::Tsv | WireFormat::Csv if column > 0 => {
                            want.push(if wire == WireFormat::Tsv { b'\t' } else { b',' });
                        }
                        _ => {}
                    }
                    let Some(term) = term else { continue };
                    bnode |= matches!(term.as_term(), oxrdf::Term::BlankNode(_));
                    match wire {
                        WireFormat::Json => {
                            if bound > 0 {
                                want.push(b',');
                            }
                            want.extend_from_slice(&json_key(name));
                        }
                        WireFormat::Xml => want.extend_from_slice(&xml_binding_tag(name)),
                        _ => {}
                    }
                    wire.write_term(&mut want, term.as_term().as_ref()).unwrap();
                    if wire == WireFormat::Xml {
                        want.extend_from_slice(b"</binding>");
                    }
                    bound += 1;
                }
                let close: &[u8] = match wire {
                    WireFormat::Tsv => b"\n",
                    WireFormat::Csv => b"\r\n",
                    WireFormat::Json => b"}",
                    WireFormat::Xml => b"</result>",
                };
                want.extend_from_slice(close);
                match decoded.rendered(row) {
                    Some(bytes) => {
                        assert_eq!(
                            String::from_utf8_lossy(bytes),
                            String::from_utf8_lossy(&want),
                            "{wire:?} row {row}"
                        );
                        rendered += 1;
                    }
                    // only a blank node of the vocabulary has no wire bytes here
                    None => assert!(bnode, "{wire:?} row {row} was not rendered"),
                }
            }
            assert!(rendered > 200, "{rendered}");
            drop(decoded);
            let plain = batch.wire_cache(wire).unwrap().unwrap();
            assert!(WireDecodedBatch::new(&batch, plain).rendered(0).is_none());
        }
    }
}
