//! SPARQL 1.1 Update (ARQ `modify` equivalent). All operations of a request run in a
//! single write transaction and see the effects of the previous operations.

use super::ctx::{Ctx, TermKind};
use super::plan::{ActiveGraph, Planner};
use super::table::{Table, VarId};
use super::{QueryOptions, Timing};
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::index::Perm;
use crate::io::RdfSyntax;
use crate::jena_formats::JenaFormat;
use crate::outbound::RequestBudget;
use crate::store::{Store, WriteTxn};
use oxrdf::{NamedNode, Term};
use oxrdfio::{RdfParseError, RdfParser};
use rustc_hash::FxHashMap;
use serde::Serialize;
use spargebra::algebra::{GraphPattern, GraphTarget, QueryDataset};
use spargebra::term::{
    GraphName, GraphNamePattern, GroundQuadPattern, GroundTerm, GroundTermPattern,
    NamedNodePattern, QuadPattern, TermPattern,
};
use spargebra::{GraphUpdateOperation, SparqlParser};
use std::borrow::Cow;
use std::io::Read;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStats {
    /// quads inserted, summed over the operations
    pub inserted: u64,
    /// quads deleted, summed over the operations
    pub deleted: u64,
    pub operations: usize,
    pub timing: Timing,
    /// the commit the request produced (or the unchanged head); not part of the default
    /// JSON body
    #[serde(skip)]
    pub commit: Option<crate::commit::Receipt>,
    /// Peak estimated memory of the WHERE evaluations (the largest of any operation).
    pub mem_peak_bytes: u64,
    /// Rows produced by the operators of every WHERE evaluation, summed.
    pub rows_produced: u64,
}

pub fn update(store: &Store, u: &str, opts: &QueryOptions) -> Result<UpdateStats> {
    update_as(store, u, opts, crate::commit::CommitKind::Update)
}

/// [`update`], recording the commit as `kind`.
pub fn update_as(
    store: &Store,
    u: &str,
    opts: &QueryOptions,
    kind: crate::commit::CommitKind,
) -> Result<UpdateStats> {
    update_as_with_hook(store, u, opts, kind, None)
}

/// Execute an update with a commit hook for a recoverable sidecar.
#[doc(hidden)]
pub fn update_with_commit_hook(
    store: &Store,
    u: &str,
    opts: &QueryOptions,
    hook: crate::guard::CommitHook<'_>,
) -> Result<UpdateStats> {
    update_as_with_hook(
        store,
        u,
        opts,
        crate::commit::CommitKind::Update,
        Some(hook),
    )
}

fn update_as_with_hook(
    store: &Store,
    u: &str,
    opts: &QueryOptions,
    kind: crate::commit::CommitKind,
    hook: Option<crate::guard::CommitHook<'_>>,
) -> Result<UpdateStats> {
    let t0 = Instant::now();
    let (parsed, depth) = super::depth::checked_update(parse_update(u, opts)?)?;
    super::depth::with_stack(depth, || run_update(store, &parsed, opts, kind, t0, hook))
}

/// An update request parsed under the options it runs with and checked for nesting depth,
/// so that a caller can classify it ([`ParsedUpdate::data_only`]) and run it, even twice
/// when a first attempt finds the writer busy, from one parse of its text. The options it
/// runs with must give the same base IRI, prefixes, list bindings and protocol dataset as
/// the options it was parsed with.
pub struct ParsedUpdate {
    parsed: spargebra::Update,
    depth: usize,
    /// how long the parse and the depth check took, counted into each run's parse time
    parse: std::time::Duration,
}

impl ParsedUpdate {
    /// Parse `u` as [`update_as`] does, with the base IRI, prefixes, list bindings and
    /// protocol dataset of `opts`, and refuse an update nested too deeply to run.
    pub fn parse(u: &str, opts: &QueryOptions) -> Result<Self> {
        let t0 = Instant::now();
        let (parsed, depth) = super::depth::checked_update(parse_update(u, opts)?)?;
        Ok(Self {
            parsed,
            depth,
            parse: t0.elapsed(),
        })
    }

    /// Whether the update only inserts or deletes data, as [`data_only`] tells from its
    /// text.
    pub fn data_only(&self) -> bool {
        is_data_only(&self.parsed)
    }
}

/// [`update_as`] for an update parsed already. Each run counts the parse into its parse
/// time and starts its timeout from the parse, as a run that parses the text itself does.
pub fn update_parsed_as(
    store: &Store,
    u: &ParsedUpdate,
    opts: &QueryOptions,
    kind: crate::commit::CommitKind,
) -> Result<UpdateStats> {
    let t0 = Instant::now()
        .checked_sub(u.parse)
        .unwrap_or_else(Instant::now);
    super::depth::with_stack(u.depth, || {
        run_update(store, &u.parsed, opts, kind, t0, None)
    })
}

/// Run a SPARQL Update request inside an open write transaction without committing it.
/// The operations see the transaction's earlier changes, and the transaction commits or
/// discards them with the rest of its work. The request's timeout and cancellation apply
/// to its own operations. `opts.write` does not apply, because the transaction was
/// opened with write options of its own. A `text:query` call fails once the
/// transaction has changed data, because the full-text index covers committed data only.
pub fn update_in(txn: &mut WriteTxn<'_>, u: &str, opts: &QueryOptions) -> Result<UpdateStats> {
    let t0 = Instant::now();
    let (parsed, depth) = super::depth::checked_update(parse_update(u, opts)?)?;
    super::depth::with_stack(depth, || {
        validate_geometry(&parsed)?;
        if let Some(access) = opts.graphs.as_ref() {
            for op in &parsed.operations {
                check_constant_graphs(access, op)?;
            }
        }
        let parse_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let mut stats = UpdateStats {
            operations: parsed.operations.len(),
            ..Default::default()
        };
        let t1 = Instant::now();
        let req = Request {
            opts,
            deadline: opts.effective_deadline(t0)?,
            base: parsed.base_iri.clone(),
            budget: RequestBudget::new(&opts.outbound),
            produced: Default::default(),
            grant: opts.query_grant(),
            aggregate_errors: opts
                .aggregate_errors
                .unwrap_or_else(|| txn.aggregate_errors()),
        };
        let mark = txn.mutation_mark();
        let run = (|| -> Result<()> {
            for op in &parsed.operations {
                req.check()?;
                // the transaction stays open for its caller's reads: never a tail
                run_op(txn, op, &req, &mut stats, false)?;
            }
            req.check()?;
            Ok(())
        })();
        if let Err(err) = run {
            if txn.mutated_since(mark) {
                txn.abort(&err);
            }
            return Err(err);
        }
        stats.rows_produced = req.produced.load(std::sync::atomic::Ordering::Relaxed);
        let exec_ms = t1.elapsed().as_secs_f64() * 1000.0;
        stats.timing = Timing {
            parse_ms,
            plan_ms: 0.0,
            exec_ms,
            serialize_ms: 0.0,
            total_ms: parse_ms + exec_ms,
        };
        Ok(stats)
    })
}

/// Parse an update request with the base IRI, prefixes and list bindings of `opts`, and
/// the protocol's `using-graph-uri` and `using-named-graph-uri` from `opts`. Each list
/// binding is a `VALUES` block written first in the WHERE group of every operation.
pub fn parse_update(u: &str, opts: &QueryOptions) -> Result<spargebra::Update> {
    let mut p = super::aggext::register(SparqlParser::new());
    if let Some(b) = &opts.base_iri {
        p = p
            .with_base_iri(b)
            .map_err(|e| Error::invalid(e.to_string()))?;
    }
    for (k, v) in &opts.prefixes {
        p = p
            .with_prefix(k, v)
            .map_err(|e| Error::invalid(e.to_string()))?;
    }
    // each list binding is a VALUES block written first in every operation's WHERE group
    if !opts.list_bindings.is_empty() {
        p = p.with_leading_values(super::list_values(&opts.list_bindings)?);
    }
    count_parse(u);
    let mut parsed = p.parse_update(u)?;
    protocol_dataset(&mut parsed, opts)?;
    Ok(parsed)
}

/// Runs of the SPARQL Update parser on each text (for other crates' tests), so that a test
/// counts the parses of its own text while other tests run in parallel.
#[cfg(feature = "failpoints")]
static UPDATE_PARSES: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::LazyLock::new(Default::default);

/// Count a run of the SPARQL Update parser on `u` when built for other crates' tests.
#[inline]
fn count_parse(u: &str) {
    #[cfg(feature = "failpoints")]
    {
        *UPDATE_PARSES.lock().entry(u.to_string()).or_default() += 1;
    }
    let _ = u;
}

/// How many times the SPARQL Update parser has run on `u` in this process, whether to
/// classify it ([`data_only`]) or to run it.
#[doc(hidden)]
#[cfg(feature = "failpoints")]
pub fn update_parses_for_test(u: &str) -> u64 {
    UPDATE_PARSES.lock().get(u).copied().unwrap_or(0)
}

/// Malformed geometry constants fail before anything is written.
fn validate_geometry(parsed: &spargebra::Update) -> Result<()> {
    for op in &parsed.operations {
        if let GraphUpdateOperation::DeleteInsert { pattern, .. } = op {
            crate::geo::validate_query(pattern, &mut |_| {})?;
        }
    }
    Ok(())
}

/// SPARQL 1.1 Protocol §2.2.3: for an update, [`QueryOptions::default_graph_uris`] and
/// [`QueryOptions::named_graph_uris`] are the `using-graph-uri` and
/// `using-named-graph-uri` parameters. They are the `USING` and `USING NAMED` of every
/// DELETE/INSERT operation, and an operation with `USING`, `USING NAMED` or `WITH` of
/// its own makes the request an error.
fn protocol_dataset(u: &mut spargebra::Update, opts: &QueryOptions) -> Result<()> {
    if opts.default_graph_uris.is_empty() && opts.named_graph_uris.is_empty() {
        return Ok(());
    }
    let iris = |v: &[String]| -> Result<Vec<NamedNode>> {
        v.iter()
            .map(|s| {
                NamedNode::new(s.clone())
                    .map_err(|e| Error::invalid(format!("invalid graph IRI <{s}>: {e}")))
            })
            .collect()
    };
    let default = iris(&opts.default_graph_uris)?;
    let named = iris(&opts.named_graph_uris)?;
    for op in &mut u.operations {
        if let GraphUpdateOperation::DeleteInsert { using, .. } = op {
            if using.is_some() {
                return Err(Error::invalid(
                    "using-graph-uri and using-named-graph-uri cannot be combined with USING, \
                     USING NAMED or WITH",
                ));
            }
            *using = Some(QueryDataset {
                default: default.clone(),
                named: Some(named.clone()),
            });
        }
    }
    Ok(())
}

/// Whether `u` parses as an update that only inserts or deletes data (`INSERT DATA`,
/// `DELETE DATA`): no pattern to evaluate, no LOAD, no graph management. Such an update
/// does a bounded amount of work for its size.
pub fn data_only(u: &str, opts: &QueryOptions) -> bool {
    let mut p = super::aggext::register(SparqlParser::new());
    if let Some(b) = &opts.base_iri {
        match p.with_base_iri(b) {
            Ok(q) => p = q,
            Err(_) => return false,
        }
    }
    for (k, v) in &opts.prefixes {
        match p.with_prefix(k, v) {
            Ok(q) => p = q,
            Err(_) => return false,
        }
    }
    count_parse(u);
    p.parse_update(u).is_ok_and(|parsed| is_data_only(&parsed))
}

fn is_data_only(parsed: &spargebra::Update) -> bool {
    !parsed.operations.is_empty()
        && parsed.operations.iter().all(|op| {
            matches!(
                op,
                GraphUpdateOperation::InsertData { .. } | GraphUpdateOperation::DeleteData { .. }
            )
        })
}

fn run_update(
    store: &Store,
    parsed: &spargebra::Update,
    opts: &QueryOptions,
    kind: crate::commit::CommitKind,
    t0: Instant,
    hook: Option<crate::guard::CommitHook<'_>>,
) -> Result<UpdateStats> {
    // malformed geometry constants fail before the writer lock is taken
    validate_geometry(parsed)?;
    let parse_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let mut stats = UpdateStats {
        operations: parsed.operations.len(),
        ..Default::default()
    };
    let t1 = Instant::now();
    let req = Request {
        opts,
        deadline: opts.effective_deadline(t0)?,
        base: parsed.base_iri.clone(),
        budget: opts
            .outbound_budget
            .clone()
            .unwrap_or_else(|| RequestBudget::new(&opts.outbound)),
        produced: Default::default(),
        grant: opts.query_grant(),
        aggregate_errors: opts
            .aggregate_errors
            .unwrap_or_else(|| store.aggregate_errors()),
    };
    // the request's cancellation and deadline also end the wait for the writer lock
    // and the write guard
    // graphs named by constants are checked before the writer lock is taken
    if let Some(access) = opts.graphs.as_ref() {
        for op in &parsed.operations {
            check_constant_graphs(access, op)?;
        }
    }
    let mut wopts = opts.write.clone();
    if wopts.graphs.is_none() {
        wopts.graphs = opts.graphs.clone();
    } else if let Some(access) = wopts.graphs.as_ref() {
        for op in &parsed.operations {
            check_constant_graphs(access, op)?;
        }
    }
    if wopts.cancel.is_none() {
        wopts.cancel = opts.cancel.clone();
    }
    wopts.deadline = super::earlier_deadline(wopts.deadline, req.deadline);
    if opts.cancel.is_some() || opts.cancellation.is_some() {
        let query_flags = crate::task::Cancellation::from_flags(opts.cancel.iter().cloned());
        let query_flags = opts
            .cancellation
            .as_ref()
            .map_or_else(|| query_flags.clone(), |c| c.combine(&query_flags));
        wopts.cancellation = Some(
            wopts
                .cancellation
                .as_ref()
                .map_or_else(|| query_flags.clone(), |c| c.combine(&query_flags)),
        );
    }
    // A LOAD that is the only operation of its request uses the unified load plan
    // (spec X16, item 846): large unrestricted loads take the bulk rebuild path and
    // smaller or graph-restricted loads stay transactional. Multi-operation requests
    // stay in one write transaction below so all operations remain atomic together.
    if let [
        GraphUpdateOperation::Load {
            silent,
            source,
            destination,
        },
    ] = parsed.operations.as_slice()
    {
        return run_single_load(
            store,
            *silent,
            source,
            destination,
            &req,
            wopts,
            kind,
            parse_ms,
            t1,
            hook,
        );
    }
    // The terms of INSERT DATA operations are prepared before the writer lock is taken,
    // within the request's quad and byte limits.
    let staged = stage_insert_data(store, parsed, &req)?;
    // only a store that groups commits drains on a refusal, so only it needs a copy
    let after = store.groups_commits().then(|| wopts.clone());
    let mut txn = if is_data_only(parsed) {
        store.try_write_with(kind, wopts)?
    } else {
        store.pattern_writer(kind, wopts)?
    };
    let run = (|| -> Result<()> {
        let last = parsed.operations.len().saturating_sub(1);
        for (i, op) in parsed.operations.iter().enumerate() {
            req.check()?;
            run_op_staged(
                &mut txn,
                op,
                staged[i].as_ref(),
                &req,
                &mut stats,
                i == last,
            )?;
        }
        // a request cancelled or timed out before this point publishes nothing
        req.check()?;
        Ok(())
    })();
    if let Err(err) = run {
        // Every WHERE snapshot and dependent handle has already dropped on return from
        // `run_op`; roll back delta vocabulary entries and blank-node allocations while
        // the writer lock is still held, before dropping `txn` and draining commits.
        let discard = txn.discard_terms();
        drop(txn);
        discard?;
        // An error that rests on data waits for the state it saw to be durable.
        // Triple protections may already have drained; a second drain is then a no-op.
        return Err(store.after_refusal(err, after.as_ref()));
    }
    stats.rows_produced = req.produced.load(std::sync::atomic::Ordering::Relaxed);
    stats.commit = Some(txn.commit_with_hook(hook)?);
    let exec_ms = t1.elapsed().as_secs_f64() * 1000.0;
    stats.timing = Timing {
        parse_ms,
        plan_ms: 0.0,
        exec_ms,
        serialize_ms: 0.0,
        total_ms: parse_ms + exec_ms,
    };
    Ok(stats)
}

/// Limits and context shared by every operation of one update request: one deadline for
/// the whole request, its cancellation flag, row, memory and outbound budgets, and the
/// parsed BASE.
struct Request<'a> {
    opts: &'a QueryOptions,
    deadline: Option<Instant>,
    base: Option<oxiri::Iri<String>>,
    /// what the LOADs and SERVICE calls of every operation spend
    budget: Arc<RequestBudget>,
    /// rows produced by the WHERE evaluations of every operation
    produced: Arc<std::sync::atomic::AtomicU64>,
    /// the pool reservation the operations share, one at a time
    grant: Option<Arc<super::pool::PoolGrant>>,
    /// the reading of errors in aggregates of every WHERE clause: the request's, else
    /// the dataset's (roadmap item 1064)
    aggregate_errors: super::AggregateErrors,
}

impl Request<'_> {
    fn check(&self) -> Result<()> {
        if self
            .opts
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(Error::Cancelled);
        }
        if let Some(cancellation) = &self.opts.cancellation {
            cancellation.check()?;
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    /// Query context for a WHERE clause, under the request's limits.
    fn ctx(&self, snap: Arc<crate::store::Snapshot>) -> Ctx {
        let snap = super::with_union_default(snap, self.opts);
        #[cfg(feature = "geo")]
        let op_vertices = snap.geo_op_vertices;
        let mut ctx = Ctx::new(snap);
        ctx.algo_projections = self.opts.algo_projections.clone();
        ctx.views = self.opts.views.clone();
        #[cfg(feature = "geo")]
        ctx.geo.set_op_vertices(op_vertices);
        ctx.deadline = self.deadline;
        ctx.cancellation = self.opts.cancellation.clone();
        if let Some(c) = &self.opts.cancel {
            ctx.cancel = c.clone();
        }
        if let Some(m) = self.opts.max_rows {
            ctx.max_rows = m;
        }
        if let Some(m) = self.opts.max_memory_bytes {
            ctx.mem_limit = m;
        }
        ctx.set_grant(self.grant.clone());
        if let Some(m) = self.opts.max_rows_produced {
            ctx.max_rows_produced = m;
        }
        ctx.rows_produced = self.produced.clone();
        ctx.allow_service = self.opts.allow_service;
        ctx.forbid_service = self.opts.forbid_service;
        ctx.outbound = self.opts.outbound.clone();
        ctx.outbound_budget = self.budget.clone();
        if let Some(s) = &self.opts.service_scope {
            ctx.service_scope = s.clone();
        }
        ctx.use_cache = false;
        ctx.service_cache_mgmt = self.opts.service_cache_mgmt;
        ctx.local_endpoints = self.opts.local_endpoints.clone();
        ctx.service_depth = self.opts.service_depth;
        if let Some(o) = self.opts.optimizations {
            ctx.opt = o;
        }
        ctx.base_iri = self.base.clone();
        ctx.extensions = self.opts.extensions.clone();
        ctx.aggregate_errors = self.aggregate_errors;
        ctx
    }
}

/// The parsed form of an `INSERT DATA` quad, as the store encodes it.
fn data_quad(q: &spargebra::term::Quad) -> oxrdf::Quad {
    oxrdf::Quad::new(
        q.subject.clone(),
        q.predicate.clone(),
        q.object.clone(),
        match &q.graph_name {
            GraphName::DefaultGraph => oxrdf::GraphName::DefaultGraph,
            GraphName::NamedNode(n) => oxrdf::GraphName::NamedNode(n.clone()),
        },
    )
}

/// The prepared terms of each `INSERT DATA` operation of `parsed`, by operation, for as
/// many operations as fit [`MAX_STAGED_QUADS`](crate::store::staged::MAX_STAGED_QUADS)
/// quads and [`MAX_STAGED_BYTES`](crate::store::staged::MAX_STAGED_BYTES) bytes between
/// them. Operations that exceed either limit run under the writer lock.
fn stage_insert_data(
    store: &Store,
    parsed: &spargebra::Update,
    req: &Request<'_>,
) -> Result<Vec<Option<crate::store::staged::StagedQuads>>> {
    use crate::store::staged::{MAX_STAGED_BYTES, MAX_STAGED_QUADS, StagedQuads, StagedTerm};
    let slot = size_of::<[StagedTerm; 4]>();
    let mut room = MAX_STAGED_QUADS;
    let mut bytes = MAX_STAGED_BYTES;
    let mut staged = Vec::with_capacity(parsed.operations.len());
    'operations: for op in &parsed.operations {
        match op {
            GraphUpdateOperation::InsertData { data }
                if data.len() <= room && data.len() <= bytes / slot =>
            {
                let mut batch = StagedQuads::new(store);
                batch.quads.reserve_exact(data.len());
                for (i, q) in data.iter().enumerate() {
                    if i % 4096 == 4095 {
                        req.check()?;
                    }
                    let unfilled_slots = (data.len() - i - 1) * slot;
                    if !batch.push_insert_data(q, bytes - unfilled_slots) {
                        staged.push(None);
                        continue 'operations;
                    }
                }
                bytes -= batch.bytes;
                room -= batch.len();
                staged.push(Some(batch));
            }
            _ => staged.push(None),
        }
    }
    Ok(staged)
}

/// Run one operation of an update request in `txn`. `tail` is set for the last
/// operation of a request whose transaction commits right after it, so nothing reads the
/// transaction's view after the operation: a large `CLEAR` or `DROP` may then drop its
/// graphs from the commit's rebuild instead of deleting their quads one at a time.
fn run_op(
    txn: &mut WriteTxn<'_>,
    op: &GraphUpdateOperation,
    req: &Request<'_>,
    stats: &mut UpdateStats,
    tail: bool,
) -> Result<()> {
    run_op_staged(txn, op, None, req, stats, tail)
}

/// [`run_op`] with the terms of an `INSERT DATA` operation prepared already.
fn run_op_staged(
    txn: &mut WriteTxn<'_>,
    op: &GraphUpdateOperation,
    staged: Option<&crate::store::staged::StagedQuads>,
    req: &Request<'_>,
    stats: &mut UpdateStats,
    tail: bool,
) -> Result<()> {
    match op {
        GraphUpdateOperation::InsertData { .. } if let Some(staged) = staged => {
            let mut labels = std::collections::HashMap::new();
            stats.inserted += txn.insert_staged(staged, &mut labels, |i| {
                if i % 4096 == 4095 {
                    req.check()
                } else {
                    Ok(())
                }
            })?;
        }
        GraphUpdateOperation::InsertData { data } => {
            let mut labels = std::collections::HashMap::new();
            for (i, q) in data.iter().enumerate() {
                if i % 4096 == 4095 {
                    req.check()?;
                }
                let ids = txn.encode_quad(&data_quad(q), &mut labels)?;
                if txn.insert(ids)? {
                    stats.inserted += 1;
                }
            }
        }
        GraphUpdateOperation::DeleteData { data } => {
            // This operation resolves terms only. Retaining a full transaction view
            // would share every delta tree while the deletions mutate those trees.
            for (i, q) in data.iter().enumerate() {
                if i % 4096 == 4095 {
                    req.check()?;
                }
                let s = txn.lookup_term(&Term::NamedNode(q.subject.clone()));
                let p = txn.lookup_term(&Term::NamedNode(q.predicate.clone()));
                let o = match &q.object {
                    GroundTerm::NamedNode(n) => txn.lookup_term(&Term::NamedNode(n.clone())),
                    GroundTerm::Literal(l) => txn.lookup_term(&Term::Literal(l.clone())),
                    t @ GroundTerm::Triple(_) => txn.lookup_term(&super::plan::ground_term(t)),
                };
                let g = match &q.graph_name {
                    GraphName::DefaultGraph => Some(Id::DEFAULT_GRAPH),
                    GraphName::NamedNode(n) => txn.lookup_term(&Term::NamedNode(n.clone())),
                };
                if let (Some(s), Some(p), Some(o), Some(g)) = (s, p, o, g) {
                    if txn.delete([s, p, o, g])? {
                        stats.deleted += 1;
                    }
                } else {
                    // a quad of terms the store lacks deletes nothing, but protections are
                    // checked all the same, so that a refusal does not tell which exist
                    let graph = match &q.graph_name {
                        GraphName::DefaultGraph => None,
                        GraphName::NamedNode(n) => Some(Term::NamedNode(n.clone())),
                    };
                    let u = |x: Option<Id>| x.unwrap_or(Id::UNDEF);
                    txn.check_requested(
                        [u(s), u(p), u(o), u(g)],
                        q.predicate.as_str(),
                        graph.as_ref(),
                    )?;
                }
            }
        }
        GraphUpdateOperation::DeleteInsert {
            delete,
            insert,
            using,
            pattern,
        } => {
            run_delete_insert(txn, delete, insert, using.as_ref(), pattern, req, stats)?;
        }
        GraphUpdateOperation::Load {
            silent,
            source,
            destination,
        } => {
            let r = load(txn, source, destination, *silent, stats, req);
            // SILENT hides failures of the source, not a refusal, a spent budget or the
            // end of the request
            if matches!(
                r,
                Err(Error::NotPermitted(_)
                    | Error::BudgetExceeded(_)
                    | Error::Timeout
                    | Error::Cancelled)
            ) || (r.is_err() && !silent)
            {
                return r;
            }
        }
        GraphUpdateOperation::Clear { graph, .. } | GraphUpdateOperation::Drop { graph, .. } => {
            let graphs: Vec<Id> = match graph {
                GraphTarget::DefaultGraph => vec![Id::DEFAULT_GRAPH],
                GraphTarget::NamedNode(n) => txn
                    .lookup_term(&Term::NamedNode(n.clone()))
                    .into_iter()
                    .collect(),
                // with a graph view: the graphs it sees, each of which must be writable
                GraphTarget::NamedGraphs | GraphTarget::AllGraphs => {
                    let view = txn.view();
                    // Broad clears cover user graphs. Only the gate owns run history,
                    // including records inherited when a branch was forked.
                    let runs = view.lookup_iri(crate::guard::RUNS_GRAPH);
                    if let Some(a) = req.opts.graphs.as_ref().filter(|a| !a.read.is_all()) {
                        let mut v = a.visible_named(&view)?.to_vec();
                        v.retain(|g| Some(*g) != runs);
                        if matches!(graph, GraphTarget::AllGraphs) && a.read.default_graph() {
                            v.push(Id::DEFAULT_GRAPH);
                        }
                        for g in &v {
                            a.check_write(&view, *g)?;
                        }
                        v
                    } else {
                        let mut v = view.graph_ids()?;
                        v.retain(|g| Some(*g) != runs);
                        if matches!(graph, GraphTarget::AllGraphs) {
                            v.push(Id::DEFAULT_GRAPH);
                        }
                        v
                    }
                }
            };
            if graphs.is_empty() {
                return Ok(());
            }
            // A large clear of an unrestricted transaction drops its graphs from the
            // commit's rebuild. The rebuild keeps the write guards, the dry run, the
            // change log and history, and the commit counts the quads it drops. A
            // dropped graph still shows its old quads through the transaction's view, so
            // this is only for the request's last operation.
            if tail
                && req.opts.graphs.is_none()
                && let Some(n) = txn.clear_graphs_bulk(&graphs)?
            {
                stats.deleted += n;
                return Ok(());
            }
            // Stream deletions from a frozen read snapshot: protected quads stay hidden
            // and the graph's keys are not materialized in memory before deleting.
            let read = txn.read_view()?;
            let mut seen = 0usize;
            for g in graphs {
                req.check()?;
                read.scan_checked(
                    Perm::Gspo,
                    &[g.0],
                    || req.check(),
                    |chunk| {
                        match chunk {
                            crate::store::Chunk::Block(b, s, e) => {
                                for i in s..e {
                                    if seen % 4096 == 4095 {
                                        req.check()?;
                                    }
                                    seen += 1;
                                    if txn.delete(Perm::Gspo.to_quad(&b.key(i)))? {
                                        stats.deleted += 1;
                                    }
                                }
                            }
                            crate::store::Chunk::Row(k) => {
                                if seen % 4096 == 4095 {
                                    req.check()?;
                                }
                                seen += 1;
                                if txn.delete(Perm::Gspo.to_quad(&k))? {
                                    stats.deleted += 1;
                                }
                            }
                        }
                        Ok(true)
                    },
                )?;
            }
        }
        GraphUpdateOperation::Create { .. } => {}
    }
    Ok(())
}

/// [`Error::NotPermitted`] unless graph `g` (an id of the WHERE clause's context) may
/// be written.
pub(super) fn check_graph_id(access: &crate::access::GraphAccess, ctx: &Ctx, g: Id) -> Result<()> {
    ctx.check()?;
    if g == Id::DEFAULT_GRAPH {
        return if access.writable(None) {
            Ok(())
        } else {
            Err(crate::access::GraphAccess::refused(None))
        };
    }
    let decode = ctx.charge(0)?;
    let Some(t) = ctx.term_checked_into(g, &decode)? else {
        return Err(Error::invalid("graph variable holds no RDF term"));
    };
    if access.writable(Some(&t)) {
        Ok(())
    } else {
        Err(crate::access::GraphAccess::refused(Some(&t)))
    }
}

/// The graphs an operation names by constants, checked against the request's graph view
/// before anything is read or written: data quads, template graphs, and the targets of
/// `LOAD … INTO`, `CLEAR`, `DROP` and `CREATE`.
fn check_constant_graphs(
    access: &crate::access::GraphAccess,
    op: &GraphUpdateOperation,
) -> Result<()> {
    let check = |g: Option<&NamedNode>| -> Result<()> {
        let t = g.map(|n| Term::NamedNode(n.clone()));
        if access.writable(t.as_ref()) {
            Ok(())
        } else {
            Err(crate::access::GraphAccess::refused(t.as_ref()))
        }
    };
    fn name(g: &GraphName) -> Option<&NamedNode> {
        match g {
            GraphName::NamedNode(n) => Some(n),
            GraphName::DefaultGraph => None,
        }
    }
    match op {
        GraphUpdateOperation::InsertData { data } => {
            for q in data {
                check(name(&q.graph_name))?;
            }
        }
        GraphUpdateOperation::DeleteData { data } => {
            for q in data {
                check(name(&q.graph_name))?;
            }
        }
        GraphUpdateOperation::DeleteInsert { delete, insert, .. } => {
            let pat = |g: &GraphNamePattern| -> Result<()> {
                match g {
                    GraphNamePattern::NamedNode(n) => check(Some(n)),
                    GraphNamePattern::DefaultGraph => check(None),
                    GraphNamePattern::Variable(_) => Ok(()),
                }
            };
            for q in delete {
                pat(&q.graph_name)?;
            }
            for q in insert {
                pat(&q.graph_name)?;
            }
        }
        GraphUpdateOperation::Load { destination, .. } => {
            if let GraphName::NamedNode(n) = destination {
                check(Some(n))?;
            }
        }
        GraphUpdateOperation::Clear { graph, .. } | GraphUpdateOperation::Drop { graph, .. } => {
            match graph {
                GraphTarget::NamedNode(n) => check(Some(n))?,
                GraphTarget::DefaultGraph => check(None)?,
                // the graphs of the view, checked when the operation runs
                GraphTarget::NamedGraphs | GraphTarget::AllGraphs => {}
            }
        }
        GraphUpdateOperation::Create { graph, .. } => check(Some(graph))?,
    }
    Ok(())
}

fn ground_pattern_to_term_pattern(tp: &spargebra::term::GroundTriplePattern) -> TermPattern {
    let conv = |t: &GroundTermPattern| match t {
        GroundTermPattern::NamedNode(n) => TermPattern::NamedNode(n.clone()),
        GroundTermPattern::Literal(l) => TermPattern::Literal(l.clone()),
        GroundTermPattern::Variable(v) => TermPattern::Variable(v.clone()),
        GroundTermPattern::Triple(t) => ground_pattern_to_term_pattern(t),
    };
    TermPattern::Triple(Box::new(spargebra::term::TriplePattern {
        subject: conv(&tp.subject),
        predicate: tp.predicate.clone(),
        object: conv(&tp.object),
    }))
}

#[cfg(test)]
thread_local! {
    /// Deterministic test hook: after N `Poll::tick` calls, sets the given cancel flag so
    /// tests can trigger cancellation strictly inside compilation, overlap analysis, or a
    /// wide single-row quad application loop without timing races.
    static CANCEL_AFTER_TICKS: std::cell::RefCell<Option<(usize, Arc<std::sync::atomic::AtomicBool>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Bounded cancellation/deadline polling counter shared across template compilation,
/// overlap analysis, term walks, and per-quad template application.
struct Poll<'a> {
    req: Option<&'a Request<'a>>,
    ctx: &'a Ctx,
    steps: std::cell::Cell<usize>,
}

impl<'a> Poll<'a> {
    fn new(req: &'a Request<'a>, ctx: &'a Ctx) -> Self {
        Self {
            req: Some(req),
            ctx,
            steps: std::cell::Cell::new(0),
        }
    }

    #[cfg(test)]
    fn ctx_only(ctx: &'a Ctx) -> Self {
        Self {
            req: None,
            ctx,
            steps: std::cell::Cell::new(0),
        }
    }

    #[inline]
    fn tick(&self) -> Result<()> {
        let next = self.steps.get().wrapping_add(1);
        self.steps.set(next);
        #[cfg(test)]
        CANCEL_AFTER_TICKS.with(|slot| {
            let mut guard = slot.borrow_mut();
            if let Some((rem, flag)) = guard.as_mut() {
                if *rem <= 1 {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    *guard = None;
                } else {
                    *rem -= 1;
                }
            }
        });
        if next & 1023 == 0 {
            self.check()?;
        }
        Ok(())
    }

    #[inline]
    fn check(&self) -> Result<()> {
        if let Some(req) = self.req {
            req.check()?;
        }
        self.ctx.check()
    }
}

fn hash_str_checked(s: &str, poll: &Poll<'_>) -> Result<u64> {
    use std::hash::Hasher;
    const CHUNK: usize = 256;
    let mut h = rustc_hash::FxHasher::default();
    for chunk in s.as_bytes().chunks(CHUNK) {
        poll.tick()?;
        h.write(chunk);
    }
    h.write_usize(s.len());
    Ok(h.finish())
}

fn eq_str_checked(a: &str, b: &str, poll: &Poll<'_>) -> Result<bool> {
    if a.len() != b.len() {
        return Ok(false);
    }
    const CHUNK: usize = 256;
    for (ca, cb) in a.as_bytes().chunks(CHUNK).zip(b.as_bytes().chunks(CHUNK)) {
        poll.tick()?;
        if ca != cb {
            return Ok(false);
        }
    }
    Ok(true)
}

fn copy_str_checked_poll(s: &str, poll: &Poll<'_>) -> Result<String> {
    const CHUNK: usize = 256;
    let mut out = String::new();
    out.reserve_exact(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        poll.tick()?;
        let mut cut = CHUNK.min(rest.len());
        while cut > 0 && !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (head, tail) = rest.split_at(cut);
        out.push_str(head);
        rest = tail;
    }
    Ok(out)
}

struct BnodeLabelEntry<'a> {
    hash: u64,
    label: Cow<'a, str>,
    slot: usize,
}

/// Blank-node label map that hashes, compares, and copies arbitrarily long labels in
/// bounded polled chunks and rehashes in O(1) using stored hashes.
#[derive(Default)]
struct BnodeLabelMap<'a> {
    table: hashbrown::HashTable<BnodeLabelEntry<'a>>,
}

impl<'a> BnodeLabelMap<'a> {
    fn table_bytes_for(cap: usize) -> u64 {
        if cap == 0 {
            return 0;
        }
        let buckets = (cap as u64)
            .saturating_mul(8)
            .div_ceil(7)
            .next_power_of_two();
        buckets.saturating_mul((std::mem::size_of::<BnodeLabelEntry<'a>>() + 1) as u64)
    }

    fn table_bytes(&self) -> u64 {
        Self::table_bytes_for(self.table.capacity())
    }

    fn get_with_hash_checked(
        &self,
        hash: u64,
        label: &str,
        poll: &Poll<'_>,
    ) -> Result<Option<usize>> {
        let mut poll_err = None;
        let found = self.table.find(hash, |e| {
            if e.hash != hash {
                return false;
            }
            match eq_str_checked(e.label.as_ref(), label, poll) {
                Ok(eq) => eq,
                Err(err) => {
                    poll_err = Some(err);
                    true
                }
            }
        });
        if let Some(err) = poll_err {
            return Err(err);
        }
        Ok(found.map(|e| e.slot))
    }

    fn get_checked(&self, label: &str, poll: &Poll<'_>) -> Result<Option<usize>> {
        let hash = hash_str_checked(label, poll)?;
        self.get_with_hash_checked(hash, label, poll)
    }

    fn reserve_one(
        &mut self,
        charge: &super::ctx::Charge<'_>,
        base_other_bytes: u64,
    ) -> Result<()> {
        if self.table.len() < self.table.capacity() {
            return Ok(());
        }
        let cur_bytes = Self::table_bytes_for(self.table.capacity());
        let new_cap = self.table.capacity().saturating_mul(2).max(16);
        let new_bytes = Self::table_bytes_for(new_cap);
        charge.resize(
            base_other_bytes
                .saturating_add(cur_bytes)
                .saturating_add(new_bytes),
        )?;
        self.table
            .reserve(new_cap.saturating_sub(self.table.len()), |e| e.hash);
        charge.resize(base_other_bytes.saturating_add(self.table_bytes()))
    }

    fn insert_unique_prehashed(&mut self, hash: u64, label: Cow<'a, str>, slot: usize) {
        self.table
            .insert_unique(hash, BnodeLabelEntry { hash, label, slot }, |e| e.hash);
    }
}

/// Conservative byte estimate of a `FxHashMap<K, V>` backing table for `cap` entries
/// (power-of-two bucket count at 7/8 load factor plus 1 control byte per bucket).
fn hash_map_table_bytes<K, V>(cap: usize) -> u64 {
    if cap == 0 {
        return 0;
    }
    let buckets = (cap as u64)
        .saturating_mul(8)
        .div_ceil(7)
        .next_power_of_two();
    buckets.saturating_mul((std::mem::size_of::<(K, V)>() + 1) as u64)
}

/// Pre-admit a single insertion into `map` before resizing its backing table, covering
/// simultaneous old and new tables during rehash, then reconcile to the retained capacity.
fn reserve_map_one<K: Eq + std::hash::Hash, V>(
    map: &mut FxHashMap<K, V>,
    charge: &super::ctx::Charge<'_>,
    base_other_bytes: u64,
) -> Result<()> {
    if map.len() < map.capacity() {
        return Ok(());
    }
    let cur_bytes = hash_map_table_bytes::<K, V>(map.capacity());
    let new_cap = map.capacity().saturating_mul(2).max(16);
    let new_bytes = hash_map_table_bytes::<K, V>(new_cap);
    charge.resize(
        base_other_bytes
            .saturating_add(cur_bytes)
            .saturating_add(new_bytes),
    )?;
    map.reserve(new_cap.saturating_sub(map.len()));
    charge.resize(base_other_bytes.saturating_add(hash_map_table_bytes::<K, V>(map.capacity())))
}

/// Conservative heap byte estimate of a converted `TermPattern` (for `DeleteTerm::Triple`).
fn ground_triple_pattern_bytes(tp: &spargebra::term::GroundTriplePattern) -> u64 {
    fn term_bytes(t: &GroundTermPattern) -> u64 {
        match t {
            GroundTermPattern::NamedNode(n) => n.as_str().len() as u64 + 32,
            GroundTermPattern::Literal(l) => {
                l.value().len() as u64
                    + l.datatype().as_str().len() as u64
                    + l.language().map_or(0, |s| s.len() as u64)
                    + 64
            }
            GroundTermPattern::Variable(v) => v.as_str().len() as u64 + 32,
            GroundTermPattern::Triple(inner) => ground_triple_pattern_bytes(inner),
        }
    }
    let pred = match &tp.predicate {
        NamedNodePattern::NamedNode(n) => n.as_str().len() as u64 + 32,
        NamedNodePattern::Variable(v) => v.as_str().len() as u64 + 32,
    };
    (std::mem::size_of::<spargebra::term::TriplePattern>() as u64)
        .saturating_add(term_bytes(&tp.subject))
        .saturating_add(pred)
        .saturating_add(term_bytes(&tp.object))
}

/// Conservative heap byte estimate of an instantiated `oxrdf::Term` (for ground triple terms).
fn owned_term_bytes(t: &Term) -> u64 {
    match t {
        Term::NamedNode(n) => n.as_str().len() as u64 + 32,
        Term::BlankNode(b) => b.as_str().len() as u64 + 32,
        Term::Literal(l) => {
            l.value().len() as u64
                + l.datatype().as_str().len() as u64
                + l.language().map_or(0, |s| s.len() as u64)
                + 64
        }
        Term::Triple(tr) => {
            let s = match &tr.subject {
                oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len() as u64 + 32,
                oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len() as u64 + 32,
            };
            (std::mem::size_of::<oxrdf::Triple>() as u64)
                .saturating_add(s)
                .saturating_add(tr.predicate.as_str().len() as u64 + 32)
                .saturating_add(owned_term_bytes(&tr.object))
        }
    }
}

/// Conservative heap byte estimate of instantiating a constant `TermPattern::Triple`.
fn term_pattern_bytes(tp: &TermPattern) -> u64 {
    match tp {
        TermPattern::NamedNode(n) => n.as_str().len() as u64 + 32,
        TermPattern::BlankNode(b) => b.as_str().len() as u64 + 32,
        TermPattern::Variable(v) => v.as_str().len() as u64 + 32,
        TermPattern::Literal(l) => {
            l.value().len() as u64
                + l.datatype().as_str().len() as u64
                + l.language().map_or(0, |s| s.len() as u64)
                + 64
        }
        TermPattern::Triple(t) => {
            let pred = match &t.predicate {
                NamedNodePattern::NamedNode(n) => n.as_str().len() as u64 + 32,
                NamedNodePattern::Variable(v) => v.as_str().len() as u64 + 32,
            };
            (std::mem::size_of::<oxrdf::Triple>() as u64)
                .saturating_add(term_pattern_bytes(&t.subject))
                .saturating_add(pred)
                .saturating_add(term_pattern_bytes(&t.object))
        }
    }
}

/// Encode `term` into `key_buf` (pre-admitting any buffer growth against `charge`) and
/// look it up read-only against `ctx.snap` without cloning IRI or literal strings.
fn lookup_term_ref_admitted(
    ctx: &Ctx,
    term: oxrdf::TermRef<'_>,
    key_buf: &mut Vec<u8>,
    key_charge: &super::ctx::Charge<'_>,
    base_other_bytes: u64,
) -> Result<Option<Id>> {
    match term {
        oxrdf::TermRef::BlankNode(b) => Ok(crate::store::parse_bnode_label(b.as_str())),
        oxrdf::TermRef::Literal(l) => {
            if let Some(id) = crate::id::inline_literal(l.value(), l.datatype().as_str()) {
                return Ok(Some(id));
            }
            let len = crate::id::term_key_len(term)
                .ok_or_else(|| Error::invalid("term key length overflow"))?;
            if key_buf.capacity() < len {
                let next_cap = len.next_power_of_two().max(len);
                key_charge.resize(base_other_bytes.saturating_add(next_cap as u64))?;
                key_buf.clear();
                key_buf.reserve_exact(next_cap);
            }
            key_buf.clear();
            crate::id::write_term_ref_key(term, key_buf);
            Ok(ctx.snap.lookup_key(key_buf))
        }
        _ => {
            let len = crate::id::term_key_len(term)
                .ok_or_else(|| Error::invalid("term key length overflow"))?;
            if key_buf.capacity() < len {
                let next_cap = len.next_power_of_two().max(len);
                key_charge.resize(base_other_bytes.saturating_add(next_cap as u64))?;
                key_buf.clear();
                key_buf.reserve_exact(next_cap);
            }
            key_buf.clear();
            crate::id::write_term_ref_key(term, key_buf);
            Ok(ctx.snap.lookup_key(key_buf))
        }
    }
}

/// A template variable resolved once to its `VarId` and optional `initial_bindings` index.
#[derive(Clone, Copy)]
struct VarRef {
    var: VarId,
    initial: Option<usize>,
}

/// Borrowed-first representation of a hoisted constant term in an `INSERT` template.
///
/// IRIs and literals borrow directly from the parsed `spargebra::Update`; only ground
/// constant RDF 1.2 triple terms require an owned `oxrdf::Term`.
#[derive(Clone, PartialEq, Eq, Hash)]
enum ConstTerm<'a> {
    NamedNode(&'a NamedNode),
    Literal(&'a oxrdf::Literal),
    Owned(Term),
}

impl ConstTerm<'_> {
    fn as_term_ref(&self) -> oxrdf::TermRef<'_> {
        match self {
            Self::NamedNode(n) => oxrdf::TermRef::NamedNode(n.as_ref()),
            Self::Literal(l) => oxrdf::TermRef::Literal(l.as_ref()),
            Self::Owned(t) => t.as_ref(),
        }
    }

    fn owned_heap_bytes(&self) -> u64 {
        match self {
            Self::NamedNode(_) | Self::Literal(_) => 0,
            Self::Owned(t) => owned_term_bytes(t),
        }
    }
}

/// A constant term hoisted out of an `INSERT` template.
///
/// `snap_id` is a read-only lookup against the frozen snapshot taken once at template
/// compilation time (for static disjointness analysis without mutating `dvocab`).
/// `txn_id` is populated lazily via `txn.intern` / `txn.intern_key` on the first solution
/// row that uses the constant, so zero-row updates do not pollute `dvocab` and N-row
/// updates intern each distinct constant at most once.
struct HoistedConst<'a> {
    term: ConstTerm<'a>,
    snap_id: Option<Id>,
    txn_id: Option<Id>,
}

/// Validate that every blank node inside `term` (recursively for triple terms) is a
/// stored blank node label accepted by `parse_bnode_label`, matching `WriteTxn::intern`.
fn check_stored_bnodes(term: oxrdf::TermRef<'_>) -> Result<()> {
    match term {
        oxrdf::TermRef::BlankNode(b) => {
            if crate::store::parse_bnode_label(b.as_str()).is_none() {
                return Err(Error::invalid(format!(
                    "the blank node _:{} is not a stored blank node and cannot be written as one",
                    b.as_str()
                )));
            }
            Ok(())
        }
        oxrdf::TermRef::Triple(t) => {
            if let oxrdf::NamedOrBlankNodeRef::BlankNode(b) = t.subject.as_ref() {
                check_stored_bnodes(oxrdf::TermRef::BlankNode(b))?;
            }
            check_stored_bnodes(t.object.as_ref())
        }
        oxrdf::TermRef::NamedNode(_) | oxrdf::TermRef::Literal(_) => Ok(()),
    }
}

/// Intern a borrowed term into `txn` using the pre-admitted `key_buf` + `key_charge`
/// without allocating an unadmitted temporary key `Vec`.
fn intern_term_ref_admitted(
    txn: &mut WriteTxn<'_>,
    term: oxrdf::TermRef<'_>,
    key_buf: &mut Vec<u8>,
    key_charge: &super::ctx::Charge<'_>,
) -> Result<Id> {
    match term {
        oxrdf::TermRef::BlankNode(b) => {
            crate::store::parse_bnode_label(b.as_str()).ok_or_else(|| {
                Error::invalid(format!(
                    "the blank node _:{} is not a stored blank node and cannot be written as one",
                    b.as_str()
                ))
            })
        }
        oxrdf::TermRef::Literal(l) => {
            if let Some(id) = crate::id::inline_literal(l.value(), l.datatype().as_str()) {
                return Ok(id);
            }
            let len = crate::id::term_key_len(term)
                .ok_or_else(|| Error::invalid("term key length overflow"))?;
            if key_buf.capacity() < len {
                let next_cap = len.next_power_of_two().max(len);
                key_charge.resize(next_cap as u64)?;
                key_buf.clear();
                key_buf.reserve_exact(next_cap);
            }
            key_buf.clear();
            crate::id::write_term_ref_key(term, key_buf);
            txn.intern_key(key_buf)
        }
        oxrdf::TermRef::NamedNode(_) => {
            let len = crate::id::term_key_len(term)
                .ok_or_else(|| Error::invalid("term key length overflow"))?;
            if key_buf.capacity() < len {
                let next_cap = len.next_power_of_two().max(len);
                key_charge.resize(next_cap as u64)?;
                key_buf.clear();
                key_buf.reserve_exact(next_cap);
            }
            key_buf.clear();
            crate::id::write_term_ref_key(term, key_buf);
            txn.intern_key(key_buf)
        }
        oxrdf::TermRef::Triple(_) => {
            let mut depth = 0usize;
            let mut cur = term;
            while let oxrdf::TermRef::Triple(triple) = cur {
                depth += 1;
                if depth > crate::nesting::MAX_TRIPLE_TERMS {
                    return Err(Error::invalid(format!(
                        "triple term nested deeper than {} levels",
                        crate::nesting::MAX_TRIPLE_TERMS
                    )));
                }
                cur = triple.object.as_ref();
            }
            check_stored_bnodes(term)?;
            let len = crate::id::term_key_len(term)
                .ok_or_else(|| Error::invalid("term key length overflow"))?;
            if key_buf.capacity() < len {
                let next_cap = len.next_power_of_two().max(len);
                key_charge.resize(next_cap as u64)?;
                key_buf.clear();
                key_buf.reserve_exact(next_cap);
            }
            key_buf.clear();
            crate::id::write_term_ref_key(term, key_buf);
            txn.intern_key(key_buf)
        }
    }
}

impl HoistedConst<'_> {
    #[inline]
    fn intern(
        &mut self,
        txn: &mut WriteTxn<'_>,
        key_buf: &mut Vec<u8>,
        key_charge: &super::ctx::Charge<'_>,
    ) -> Result<Id> {
        if let Some(id) = self.txn_id {
            return Ok(id);
        }
        let id = intern_term_ref_admitted(txn, self.term.as_term_ref(), key_buf, key_charge)?;
        self.txn_id = Some(id);
        Ok(id)
    }
}

enum DeleteTerm {
    Const(Option<Id>),
    Var(VarRef),
    Triple(TermPattern),
}

enum DeleteNamed {
    Const(Option<Id>),
    Var(VarRef),
}

enum DeleteGraph {
    Const(Option<Id>),
    Var(VarRef),
}

struct CompiledDeleteQuad {
    subject: DeleteTerm,
    predicate: DeleteNamed,
    object: DeleteTerm,
    graph: DeleteGraph,
    /// True when at least one constant slot is absent from the frozen snapshot, so this
    /// pattern can never emit a stored quad to delete.
    cannot_emit: bool,
    /// True when any slot holds a variable-bearing triple term whose checked decode must
    /// still run on each solution row.
    has_dynamic_triple: bool,
}

enum InsertTerm<'a> {
    /// Constant term hoisted into `CompiledInsertTemplate::consts`.
    Const {
        idx: usize,
        kind: TermKind,
    },
    /// Constant ground triple term whose instantiation produced no valid RDF triple.
    InvalidConst,
    Var(VarRef),
    /// Per-solution template blank node slot index.
    BlankNode(usize),
    /// Composite literal (`cdt:List`/`cdt:Map`) naming template blank nodes (borrowed).
    CdtLiteral(&'a oxrdf::Literal),
    /// Dynamic triple term containing variables, blank nodes, or CDT blank-node literals.
    Triple(&'a TermPattern),
}

enum InsertNamed {
    Const(usize),
    Var(VarRef),
}

enum InsertGraph {
    DefaultGraph,
    Const(usize),
    Var(VarRef),
}

struct CompiledInsertQuad<'a> {
    subject: InsertTerm<'a>,
    predicate: InsertNamed,
    object: InsertTerm<'a>,
    graph: InsertGraph,
    check_subject_kind: bool,
    check_predicate_kind: bool,
    check_graph_kind: bool,
    /// True when this pattern can never instantiate a valid RDF quad.
    cannot_emit: bool,
    /// True when skipping evaluation after the variable-graph ACL check cannot suppress
    /// any variable/triple decode refusal.
    skip_eval: bool,
}

struct CompiledInsertTemplate<'a> {
    quads: Vec<CompiledInsertQuad<'a>>,
    consts: Vec<HoistedConst<'a>>,
    bnode_labels: BnodeLabelMap<'a>,
    num_bnode_slots: usize,
}

struct CompiledOp<'a> {
    delete: Vec<CompiledDeleteQuad>,
    insert: CompiledInsertTemplate<'a>,
    stream_inserts: bool,
    row_bnodes: Vec<Option<Id>>,
}

fn term_contains_bnode(t: &Term) -> bool {
    match t {
        Term::BlankNode(_) => true,
        Term::Triple(tr) => {
            matches!(tr.subject, oxrdf::NamedOrBlankNode::BlankNode(_))
                || term_contains_bnode(&tr.object)
        }
        Term::Literal(l) => super::cdt::may_name_bnodes(l),
        Term::NamedNode(_) => false,
    }
}

fn ground_triple_has_var(
    tp: &spargebra::term::GroundTriplePattern,
    poll: &mut Poll<'_>,
) -> Result<bool> {
    fn term_has_var(t: &GroundTermPattern, poll: &mut Poll<'_>) -> Result<bool> {
        poll.tick()?;
        match t {
            GroundTermPattern::Variable(_) => Ok(true),
            GroundTermPattern::NamedNode(_) | GroundTermPattern::Literal(_) => Ok(false),
            GroundTermPattern::Triple(inner) => ground_triple_has_var(inner, poll),
        }
    }
    if matches!(tp.predicate, NamedNodePattern::Variable(_)) {
        return Ok(true);
    }
    Ok(term_has_var(&tp.subject, poll)? || term_has_var(&tp.object, poll)?)
}

fn register_term_pattern_vars<'q>(
    ctx: &'q Ctx,
    tp: &TermPattern,
    var_charge: &mut super::ctx::VarCharge<'q>,
    poll: &mut Poll<'_>,
) -> Result<()> {
    poll.tick()?;
    match tp {
        TermPattern::Variable(v) => {
            let _ = ctx.var_admitted(v.as_str(), var_charge)?;
        }
        TermPattern::Triple(t) => {
            register_term_pattern_vars(ctx, &t.subject, var_charge, poll)?;
            if let NamedNodePattern::Variable(v) = &t.predicate {
                let _ = ctx.var_admitted(v.as_str(), var_charge)?;
            }
            register_term_pattern_vars(ctx, &t.object, var_charge, poll)?;
        }
        TermPattern::NamedNode(_) | TermPattern::BlankNode(_) | TermPattern::Literal(_) => {}
    }
    Ok(())
}

fn insert_bnode_label<'a>(
    label: Cow<'a, str>,
    bnode_labels: &mut BnodeLabelMap<'a>,
    num_slots: &mut usize,
    charge: &super::ctx::Charge<'_>,
    retained_other: &mut u64,
    poll: &Poll<'_>,
) -> Result<usize> {
    let hash = hash_str_checked(label.as_ref(), poll)?;
    if let Some(slot) = bnode_labels.get_with_hash_checked(hash, label.as_ref(), poll)? {
        return Ok(slot);
    }
    let owned_add = match &label {
        Cow::Borrowed(_) => 0u64,
        Cow::Owned(s) => s.capacity() as u64,
    };
    let next_other = retained_other.saturating_add(owned_add);
    if bnode_labels.table.len() < bnode_labels.table.capacity() {
        if owned_add > 0 {
            charge.resize(next_other.saturating_add(bnode_labels.table_bytes()))?;
        }
    } else {
        bnode_labels.reserve_one(charge, next_other)?;
    }
    *retained_other = next_other;
    let slot = *num_slots;
    *num_slots += 1;
    bnode_labels.insert_unique_prehashed(hash, label, slot);
    Ok(slot)
}

/// Insert a blank-node label that must be copied into an owned `String` (such as a label
/// parsed from a CDT literal), hashing, comparing, and copying in bounded polled chunks
/// while pre-admitting both the string bytes and any hash-table growth BEFORE allocating.
fn insert_bnode_label_borrowed<'a>(
    label: &str,
    bnode_labels: &mut BnodeLabelMap<'a>,
    num_slots: &mut usize,
    charge: &super::ctx::Charge<'_>,
    retained_other: &mut u64,
    poll: &Poll<'_>,
) -> Result<usize> {
    let hash = hash_str_checked(label, poll)?;
    if let Some(slot) = bnode_labels.get_with_hash_checked(hash, label, poll)? {
        return Ok(slot);
    }
    let owned_add = label.len() as u64;
    let next_other = retained_other.saturating_add(owned_add);
    if bnode_labels.table.len() < bnode_labels.table.capacity() {
        if owned_add > 0 {
            charge.resize(next_other.saturating_add(bnode_labels.table_bytes()))?;
        }
    } else {
        bnode_labels.reserve_one(charge, next_other)?;
    }
    let owned = copy_str_checked_poll(label, poll)?;
    *retained_other = next_other;
    let slot = *num_slots;
    *num_slots += 1;
    bnode_labels.insert_unique_prehashed(hash, Cow::Owned(owned), slot);
    Ok(slot)
}

fn register_term_pattern_bnodes<'a>(
    tp: &'a TermPattern,
    bnode_labels: &mut BnodeLabelMap<'a>,
    num_slots: &mut usize,
    charge: &super::ctx::Charge<'_>,
    retained_other: &mut u64,
    poll: &Poll<'_>,
) -> Result<()> {
    poll.tick()?;
    match tp {
        TermPattern::BlankNode(b) => {
            insert_bnode_label(
                Cow::Borrowed(b.as_str()),
                bnode_labels,
                num_slots,
                charge,
                retained_other,
                poll,
            )?;
        }
        TermPattern::Triple(t) => {
            register_term_pattern_bnodes(
                &t.subject,
                bnode_labels,
                num_slots,
                charge,
                retained_other,
                poll,
            )?;
            register_term_pattern_bnodes(
                &t.object,
                bnode_labels,
                num_slots,
                charge,
                retained_other,
                poll,
            )?;
        }
        TermPattern::NamedNode(_) | TermPattern::Variable(_) | TermPattern::Literal(_) => {}
    }
    Ok(())
}

fn term_pattern_is_constant(t: &TermPattern, poll: &mut Poll<'_>) -> Result<bool> {
    poll.tick()?;
    match t {
        TermPattern::NamedNode(_) => Ok(true),
        TermPattern::Literal(l) => Ok(!super::cdt::may_name_bnodes_checked(l, &mut || {
            poll.tick()
        })?),
        TermPattern::Variable(_) | TermPattern::BlankNode(_) => Ok(false),
        TermPattern::Triple(tp) => {
            if !matches!(tp.predicate, NamedNodePattern::NamedNode(_)) {
                return Ok(false);
            }
            Ok(term_pattern_is_constant(&tp.subject, poll)?
                && term_pattern_is_constant(&tp.object, poll)?)
        }
    }
}

fn make_var_ref<'q>(
    ctx: &'q Ctx,
    name: &str,
    bound_ids: &[(&str, Id)],
    var_charge: &mut super::ctx::VarCharge<'q>,
) -> Result<VarRef> {
    Ok(VarRef {
        var: ctx.var_admitted(name, var_charge)?,
        initial: bound_ids.iter().position(|(n, _)| *n == name),
    })
}

/// Admit `delta` additional retained bytes onto `charge` and update `total`.
#[inline]
fn admit_retained(charge: &super::ctx::Charge<'_>, total: &mut u64, delta: u64) -> Result<()> {
    if delta == 0 {
        return Ok(());
    }
    let next = total.saturating_add(delta);
    charge.resize(next)?;
    *total = next;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn compile_delete_template<'q>(
    ctx: &'q Ctx,
    delete: &[GroundQuadPattern],
    bound_ids: &[(&str, Id)],
    template_charge: &super::ctx::Charge<'_>,
    retained_bytes: &mut u64,
    var_charge: &mut super::ctx::VarCharge<'q>,
    poll: &mut Poll<'_>,
) -> Result<Vec<CompiledDeleteQuad>> {
    let scratch_charge = ctx.charge(0)?;
    let mut key_buf = Vec::new();
    let vec_bytes =
        (delete.len() as u64).saturating_mul(std::mem::size_of::<CompiledDeleteQuad>() as u64);
    admit_retained(template_charge, retained_bytes, vec_bytes)?;
    let mut out = Vec::with_capacity(delete.len());
    for q in delete {
        poll.tick()?;
        let mut compile_term = |t: &GroundTermPattern| -> Result<DeleteTerm> {
            match t {
                GroundTermPattern::Variable(v) => Ok(DeleteTerm::Var(make_var_ref(
                    ctx,
                    v.as_str(),
                    bound_ids,
                    var_charge,
                )?)),
                GroundTermPattern::NamedNode(n) => Ok(DeleteTerm::Const(lookup_term_ref_admitted(
                    ctx,
                    oxrdf::TermRef::NamedNode(n.as_ref()),
                    &mut key_buf,
                    &scratch_charge,
                    0,
                )?)),
                GroundTermPattern::Literal(l) => Ok(DeleteTerm::Const(lookup_term_ref_admitted(
                    ctx,
                    oxrdf::TermRef::Literal(l.as_ref()),
                    &mut key_buf,
                    &scratch_charge,
                    0,
                )?)),
                GroundTermPattern::Triple(tp) => {
                    if !ground_triple_has_var(tp, poll)? {
                        let tmp_bytes = ground_triple_pattern_bytes(tp).saturating_mul(2);
                        scratch_charge
                            .resize((key_buf.capacity() as u64).saturating_add(tmp_bytes))?;
                        let pat = ground_pattern_to_term_pattern(tp);
                        let term = super::instantiate(&pat, &mut |_| None, &mut |_| {
                            Term::BlankNode(oxrdf::BlankNode::default())
                        });
                        let looked = match &term {
                            Some(t) => lookup_term_ref_admitted(
                                ctx,
                                t.as_ref(),
                                &mut key_buf,
                                &scratch_charge,
                                tmp_bytes,
                            )?,
                            None => None,
                        };
                        drop(term);
                        drop(pat);
                        scratch_charge.resize(key_buf.capacity() as u64)?;
                        Ok(DeleteTerm::Const(looked))
                    } else {
                        let pat_bytes = ground_triple_pattern_bytes(tp);
                        admit_retained(template_charge, retained_bytes, pat_bytes)?;
                        let pat = ground_pattern_to_term_pattern(tp);
                        register_term_pattern_vars(ctx, &pat, var_charge, poll)?;
                        Ok(DeleteTerm::Triple(pat))
                    }
                }
            }
        };
        let subject = compile_term(&q.subject)?;
        let object = compile_term(&q.object)?;
        let predicate = match &q.predicate {
            NamedNodePattern::NamedNode(n) => DeleteNamed::Const(lookup_term_ref_admitted(
                ctx,
                oxrdf::TermRef::NamedNode(n.as_ref()),
                &mut key_buf,
                &scratch_charge,
                0,
            )?),
            NamedNodePattern::Variable(v) => {
                DeleteNamed::Var(make_var_ref(ctx, v.as_str(), bound_ids, var_charge)?)
            }
        };
        let graph = match &q.graph_name {
            GraphNamePattern::DefaultGraph => DeleteGraph::Const(Some(Id::DEFAULT_GRAPH)),
            GraphNamePattern::NamedNode(n) => DeleteGraph::Const(lookup_term_ref_admitted(
                ctx,
                oxrdf::TermRef::NamedNode(n.as_ref()),
                &mut key_buf,
                &scratch_charge,
                0,
            )?),
            GraphNamePattern::Variable(v) => {
                DeleteGraph::Var(make_var_ref(ctx, v.as_str(), bound_ids, var_charge)?)
            }
        };
        let cannot_emit = matches!(subject, DeleteTerm::Const(None))
            || matches!(predicate, DeleteNamed::Const(None))
            || matches!(object, DeleteTerm::Const(None))
            || matches!(graph, DeleteGraph::Const(None));
        let has_dynamic_triple =
            matches!(subject, DeleteTerm::Triple(_)) || matches!(object, DeleteTerm::Triple(_));
        out.push(CompiledDeleteQuad {
            subject,
            predicate,
            object,
            graph,
            cannot_emit,
            has_dynamic_triple,
        });
    }
    Ok(out)
}

struct InsertCompiler<'a, 'q, 'c> {
    ctx: &'q Ctx,
    bound_ids: &'c [(&'c str, Id)],
    template_charge: &'c super::ctx::Charge<'q>,
    retained_bytes: &'c mut u64,
    var_charge: &'c mut super::ctx::VarCharge<'q>,
    compile_scratch: super::ctx::Charge<'q>,
    key_buf: Vec<u8>,
    const_index: FxHashMap<ConstTerm<'a>, usize>,
    scratch_owned_bytes: u64,
    consts: Vec<HoistedConst<'a>>,
    consts_cap_bytes: u64,
    bnode_labels: BnodeLabelMap<'a>,
    num_bnode_slots: usize,
}

impl<'a, 'q, 'c> InsertCompiler<'a, 'q, 'c> {
    fn intern_const(&mut self, term: ConstTerm<'a>) -> Result<usize> {
        if let Some(&idx) = self.const_index.get(&term) {
            return Ok(idx);
        }
        let bnode_table_bytes = self.bnode_labels.table_bytes();
        let idx_table_bytes =
            hash_map_table_bytes::<ConstTerm<'a>, usize>(self.const_index.capacity());
        let scratch_base = self.scratch_owned_bytes.saturating_add(idx_table_bytes);
        let snap_id = lookup_term_ref_admitted(
            self.ctx,
            term.as_term_ref(),
            &mut self.key_buf,
            &self.compile_scratch,
            scratch_base,
        )?;
        let owned_bytes = term.owned_heap_bytes();
        // Pre-admit `consts` backing growth and owned term bytes before pushing.
        if self.consts.len() == self.consts.capacity() {
            let next_cap = self.consts.capacity().saturating_mul(2).max(16);
            let next_cap_bytes =
                (next_cap as u64).saturating_mul(std::mem::size_of::<HoistedConst<'a>>() as u64);
            let new_retained = self
                .retained_bytes
                .saturating_sub(self.consts_cap_bytes)
                .saturating_add(next_cap_bytes)
                .saturating_add(owned_bytes);
            self.template_charge
                .resize(new_retained.saturating_add(bnode_table_bytes))?;
            self.consts.reserve_exact(next_cap - self.consts.len());
            self.consts_cap_bytes = next_cap_bytes;
            *self.retained_bytes = new_retained;
        } else if owned_bytes > 0 {
            let new_retained = self.retained_bytes.saturating_add(owned_bytes);
            self.template_charge
                .resize(new_retained.saturating_add(bnode_table_bytes))?;
            *self.retained_bytes = new_retained;
        }
        // Pre-admit compile-only `const_index` growth (and owned key clone if any).
        let scratch_other = self
            .scratch_owned_bytes
            .saturating_add(owned_bytes)
            .saturating_add(self.key_buf.capacity() as u64);
        if self.const_index.len() < self.const_index.capacity() {
            if owned_bytes > 0 {
                self.compile_scratch.resize(scratch_other.saturating_add(
                    hash_map_table_bytes::<ConstTerm<'a>, usize>(self.const_index.capacity()),
                ))?;
            }
        } else {
            reserve_map_one(&mut self.const_index, &self.compile_scratch, scratch_other)?;
        }
        self.scratch_owned_bytes = self.scratch_owned_bytes.saturating_add(owned_bytes);

        let idx = self.consts.len();
        self.consts.push(HoistedConst {
            term: term.clone(),
            snap_id,
            txn_id: None,
        });
        self.const_index.insert(term, idx);
        Ok(idx)
    }

    fn compile_term(&mut self, t: &'a TermPattern, poll: &mut Poll<'_>) -> Result<InsertTerm<'a>> {
        match t {
            TermPattern::Variable(v) => Ok(InsertTerm::Var(make_var_ref(
                self.ctx,
                v.as_str(),
                self.bound_ids,
                self.var_charge,
            )?)),
            TermPattern::BlankNode(b) => {
                let slot = insert_bnode_label(
                    Cow::Borrowed(b.as_str()),
                    &mut self.bnode_labels,
                    &mut self.num_bnode_slots,
                    self.template_charge,
                    self.retained_bytes,
                    poll,
                )?;
                Ok(InsertTerm::BlankNode(slot))
            }
            TermPattern::NamedNode(n) => {
                let idx = self.intern_const(ConstTerm::NamedNode(n))?;
                Ok(InsertTerm::Const {
                    idx,
                    kind: TermKind::Iri,
                })
            }
            TermPattern::Literal(l) => {
                if super::cdt::may_name_bnodes_checked(l, &mut || poll.tick())? {
                    let bnode_labels = &mut self.bnode_labels;
                    let num_bnode_slots = &mut self.num_bnode_slots;
                    let template_charge = self.template_charge;
                    let retained_bytes = &mut *self.retained_bytes;
                    let poll_ref: &Poll<'_> = poll;
                    let saw_bnode = super::cdt::visit_bnodes_admitted(
                        self.ctx,
                        l,
                        &mut || poll_ref.tick(),
                        &mut |b| {
                            insert_bnode_label_borrowed(
                                b,
                                bnode_labels,
                                num_bnode_slots,
                                template_charge,
                                retained_bytes,
                                poll_ref,
                            )?;
                            Ok(())
                        },
                    )?;
                    if saw_bnode {
                        return Ok(InsertTerm::CdtLiteral(l));
                    }
                }
                let idx = self.intern_const(ConstTerm::Literal(l))?;
                Ok(InsertTerm::Const {
                    idx,
                    kind: TermKind::Literal,
                })
            }
            t @ TermPattern::Triple(_) => {
                if term_pattern_is_constant(t, poll)? {
                    // Keep credit for the instantiated ground triple alive across
                    // `intern_const` (including key-buffer and `const_index` growth)
                    // until ownership is transferred to `consts`/`const_index` or dropped.
                    let _inst_charge = self.ctx.charge(term_pattern_bytes(t))?;
                    let inst = super::instantiate(t, &mut |_| None, &mut |_| {
                        unreachable!("constant triple pattern has no blank nodes")
                    });
                    match inst {
                        Some(term) => {
                            let idx = self.intern_const(ConstTerm::Owned(term))?;
                            Ok(InsertTerm::Const {
                                idx,
                                kind: TermKind::Triple,
                            })
                        }
                        None => Ok(InsertTerm::InvalidConst),
                    }
                } else {
                    register_term_pattern_vars(self.ctx, t, self.var_charge, poll)?;
                    register_term_pattern_bnodes(
                        t,
                        &mut self.bnode_labels,
                        &mut self.num_bnode_slots,
                        self.template_charge,
                        self.retained_bytes,
                        poll,
                    )?;
                    Ok(InsertTerm::Triple(t))
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_insert_template<'a, 'q>(
    ctx: &'q Ctx,
    insert: &'a [QuadPattern],
    bound_ids: &[(&str, Id)],
    template_charge: &super::ctx::Charge<'q>,
    retained_bytes: &mut u64,
    var_charge: &mut super::ctx::VarCharge<'q>,
    poll: &mut Poll<'_>,
) -> Result<CompiledInsertTemplate<'a>> {
    let quads_bytes =
        (insert.len() as u64).saturating_mul(std::mem::size_of::<CompiledInsertQuad<'a>>() as u64);
    admit_retained(template_charge, retained_bytes, quads_bytes)?;
    let mut quads = Vec::with_capacity(insert.len());

    // Compile-only scratch (`const_index` and lookup `key_buf`) lives under its own charge
    // inside `InsertCompiler` and is released immediately when this function returns.
    let mut compiler = InsertCompiler {
        ctx,
        bound_ids,
        template_charge,
        retained_bytes,
        var_charge,
        compile_scratch: ctx.charge(0)?,
        key_buf: Vec::new(),
        const_index: FxHashMap::default(),
        scratch_owned_bytes: 0,
        consts: Vec::new(),
        consts_cap_bytes: 0,
        bnode_labels: BnodeLabelMap::default(),
        num_bnode_slots: 0,
    };

    for q in insert {
        poll.tick()?;
        let subject = compiler.compile_term(&q.subject, poll)?;
        let object = compiler.compile_term(&q.object, poll)?;
        let predicate = match &q.predicate {
            NamedNodePattern::NamedNode(n) => {
                InsertNamed::Const(compiler.intern_const(ConstTerm::NamedNode(n))?)
            }
            NamedNodePattern::Variable(v) => InsertNamed::Var(make_var_ref(
                ctx,
                v.as_str(),
                bound_ids,
                compiler.var_charge,
            )?),
        };
        let graph = match &q.graph_name {
            GraphNamePattern::DefaultGraph => InsertGraph::DefaultGraph,
            GraphNamePattern::NamedNode(n) => {
                InsertGraph::Const(compiler.intern_const(ConstTerm::NamedNode(n))?)
            }
            GraphNamePattern::Variable(v) => InsertGraph::Var(make_var_ref(
                ctx,
                v.as_str(),
                bound_ids,
                compiler.var_charge,
            )?),
        };

        let check_subject_kind = matches!(subject, InsertTerm::Var(_));
        let check_predicate_kind = matches!(predicate, InsertNamed::Var(_));
        let check_graph_kind = matches!(graph, InsertGraph::Var(_));
        let bad_subject = matches!(
            subject,
            InsertTerm::Const {
                kind: TermKind::Literal | TermKind::Triple | TermKind::None,
                ..
            } | InsertTerm::InvalidConst
                | InsertTerm::CdtLiteral(_)
                | InsertTerm::Triple(_)
        );
        let cannot_emit = bad_subject || matches!(object, InsertTerm::InvalidConst);
        let has_dynamic = matches!(subject, InsertTerm::Var(_) | InsertTerm::Triple(_))
            || matches!(object, InsertTerm::Var(_) | InsertTerm::Triple(_))
            || matches!(predicate, InsertNamed::Var(_))
            || matches!(graph, InsertGraph::Var(_));
        let skip_eval = cannot_emit && !has_dynamic;

        quads.push(CompiledInsertQuad {
            subject,
            predicate,
            object,
            graph,
            check_subject_kind,
            check_predicate_kind,
            check_graph_kind,
            cannot_emit,
            skip_eval,
        });
    }

    let InsertCompiler {
        retained_bytes,
        compile_scratch,
        key_buf,
        const_index,
        consts,
        bnode_labels,
        num_bnode_slots,
        ..
    } = compiler;
    // Fold the final `bnode_labels` table into `retained_bytes` so subsequent callers of
    // `admit_retained` account for it accurately, and drop compile-only scratch now.
    *retained_bytes = retained_bytes.saturating_add(bnode_labels.table_bytes());
    drop(const_index);
    drop(key_buf);
    drop(compile_scratch);

    Ok(CompiledInsertTemplate {
        quads,
        consts,
        bnode_labels,
        num_bnode_slots,
    })
}

/// Whether no quad produced by `delete` can ever equal any quad produced by `insert`.
///
/// When true, `DELETE` and `INSERT` commute (`D ∩ I = ∅`), so both can stream directly
/// into `txn` from the frozen read snapshot without buffering insert quads.
fn templates_are_disjoint(
    ctx: &Ctx,
    delete: &[CompiledDeleteQuad],
    insert: &CompiledInsertTemplate<'_>,
    bnodes_disjoint: bool,
    poll: &mut Poll<'_>,
) -> Result<bool> {
    let graphs_disjoint = |dg: &DeleteGraph, ig: &InsertGraph| -> bool {
        match (dg, ig) {
            (DeleteGraph::Const(None), _) => true,
            (DeleteGraph::Const(Some(d_id)), InsertGraph::DefaultGraph) => {
                *d_id != Id::DEFAULT_GRAPH
            }
            (DeleteGraph::Const(Some(d_id)), InsertGraph::Const(idx)) => {
                insert.consts[*idx].snap_id != Some(*d_id)
            }
            _ => false,
        }
    };
    let nameds_disjoint = |dp: &DeleteNamed, ip: &InsertNamed| -> bool {
        match (dp, ip) {
            (DeleteNamed::Const(None), _) => true,
            (DeleteNamed::Const(Some(d_id)), InsertNamed::Const(idx)) => {
                insert.consts[*idx].snap_id != Some(*d_id)
            }
            _ => false,
        }
    };
    let terms_disjoint = |dt: &DeleteTerm, it: &InsertTerm<'_>| -> bool {
        match (dt, it) {
            (DeleteTerm::Const(None), _) | (_, InsertTerm::InvalidConst) => true,
            (DeleteTerm::Const(Some(d_id)), InsertTerm::Const { idx, .. }) => {
                insert.consts[*idx].snap_id != Some(*d_id)
            }
            (DeleteTerm::Const(_), InsertTerm::BlankNode(_)) => true,
            (_, InsertTerm::BlankNode(_)) => bnodes_disjoint,
            (DeleteTerm::Const(Some(d_id)), InsertTerm::CdtLiteral(_)) => {
                ctx.kind(*d_id) != TermKind::Literal
            }
            (DeleteTerm::Const(Some(d_id)), InsertTerm::Triple(_)) => {
                ctx.kind(*d_id) != TermKind::Triple
            }
            (DeleteTerm::Triple(_), InsertTerm::Const { kind, .. }) => *kind != TermKind::Triple,
            (DeleteTerm::Triple(_), InsertTerm::CdtLiteral(_)) => true,
            _ => false,
        }
    };

    for dq in delete {
        poll.tick()?;
        if dq.cannot_emit {
            continue;
        }
        for iq in &insert.quads {
            poll.tick()?;
            if iq.cannot_emit {
                continue;
            }
            let disjoint = graphs_disjoint(&dq.graph, &iq.graph)
                || nameds_disjoint(&dq.predicate, &iq.predicate)
                || terms_disjoint(&dq.subject, &iq.subject)
                || terms_disjoint(&dq.object, &iq.object);
            if !disjoint {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn compile_delete_insert<'a, 'q>(
    ctx: &'q Ctx,
    delete: &[GroundQuadPattern],
    insert: &'a [QuadPattern],
    bound_ids: &[(&str, Id)],
    bnodes_disjoint: bool,
    template_charge: &super::ctx::Charge<'q>,
    var_charge: &mut super::ctx::VarCharge<'q>,
    poll: &mut Poll<'_>,
) -> Result<CompiledOp<'a>> {
    poll.check()?;
    let mut retained_bytes = 0u64;
    let compiled_delete = compile_delete_template(
        ctx,
        delete,
        bound_ids,
        template_charge,
        &mut retained_bytes,
        var_charge,
        poll,
    )?;
    let compiled_insert = compile_insert_template(
        ctx,
        insert,
        bound_ids,
        template_charge,
        &mut retained_bytes,
        var_charge,
        poll,
    )?;
    let row_bnode_bytes = (compiled_insert.num_bnode_slots as u64)
        .saturating_mul(std::mem::size_of::<Option<Id>>() as u64);
    admit_retained(template_charge, &mut retained_bytes, row_bnode_bytes)?;
    let row_bnodes = vec![None; compiled_insert.num_bnode_slots];
    let stream_inserts = compiled_delete.is_empty()
        || compiled_insert.quads.is_empty()
        || templates_are_disjoint(
            ctx,
            &compiled_delete,
            &compiled_insert,
            bnodes_disjoint,
            poll,
        )?;
    Ok(CompiledOp {
        delete: compiled_delete,
        insert: compiled_insert,
        stream_inserts,
        row_bnodes,
    })
}

#[inline]
fn resolve_var(
    vr: VarRef,
    table: &Table,
    col_map: &[Option<usize>],
    row: usize,
    bound_ids: &[(&str, Id)],
) -> Option<Id> {
    if let Some(c) = col_map.get(vr.var as usize).copied().flatten() {
        let id = table.cols[c][row];
        if !id.is_undef() {
            return Some(id);
        }
    }
    vr.initial.map(|idx| bound_ids[idx].1)
}

#[inline]
fn resolve_var_name(
    ctx: &Ctx,
    name: &str,
    table: &Table,
    col_map: &[Option<usize>],
    row: usize,
    bound_ids: &[(&str, Id)],
) -> Option<Id> {
    if let Some(var) = ctx.find_var(name)
        && let Some(c) = col_map.get(var as usize).copied().flatten()
    {
        let id = table.cols[c][row];
        if !id.is_undef() {
            return Some(id);
        }
    }
    bound_ids
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, id)| *id)
}

#[inline]
fn get_bnode_slot(txn: &mut WriteTxn<'_>, slots: &mut [Option<Id>], slot: usize) -> Id {
    if let Some(id) = slots[slot] {
        id
    } else {
        let id = txn.new_bnode();
        slots[slot] = Some(id);
        id
    }
}

#[allow(clippy::too_many_arguments)]
fn to_store_id(
    txn: &mut WriteTxn<'_>,
    minted: &mut Minted,
    minted_charge: &super::ctx::Charge<'_>,
    intern_key_buf: &mut Vec<u8>,
    intern_key_charge: &super::ctx::Charge<'_>,
    ctx: &Ctx,
    poll: &mut Poll<'_>,
    id: Id,
) -> Result<Option<Id>> {
    Ok(match id.tag() {
        Tag::Local => {
            let decode = ctx.charge(0)?;
            match ctx.term_checked_into(id, &decode)? {
                Some(t) => {
                    let stored = minted.stored(txn, ctx, minted_charge, poll, &t)?;
                    Some(intern_term_ref_admitted(
                        txn,
                        stored.term.as_ref().into(),
                        intern_key_buf,
                        intern_key_charge,
                    )?)
                }
                None => None,
            }
        }
        Tag::BNode => Some(minted.id(txn, minted_charge, id)?),
        _ => Some(id),
    })
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn resolve_insert_var(
    txn: &mut WriteTxn<'_>,
    minted: &mut Minted,
    minted_charge: &super::ctx::Charge<'_>,
    intern_key_buf: &mut Vec<u8>,
    intern_key_charge: &super::ctx::Charge<'_>,
    ctx: &Ctx,
    poll: &mut Poll<'_>,
    vr: VarRef,
    table: &Table,
    col_map: &[Option<usize>],
    row: usize,
    bound_ids: &[(&str, Id)],
    initial_store: &mut [Option<Option<Id>>],
) -> Result<Option<Id>> {
    if let Some(c) = col_map.get(vr.var as usize).copied().flatten() {
        let id = table.cols[c][row];
        if !id.is_undef() {
            return to_store_id(
                txn,
                minted,
                minted_charge,
                intern_key_buf,
                intern_key_charge,
                ctx,
                poll,
                id,
            );
        }
    }
    let Some(idx) = vr.initial else {
        return Ok(None);
    };
    if let Some(cached) = initial_store[idx] {
        return Ok(cached);
    }
    let stored = to_store_id(
        txn,
        minted,
        minted_charge,
        intern_key_buf,
        intern_key_charge,
        ctx,
        poll,
        bound_ids[idx].1,
    )?;
    initial_store[idx] = Some(stored);
    Ok(stored)
}

fn push_pending_insert(
    pending: &mut Vec<[Id; 4]>,
    charge: &super::ctx::Charge<'_>,
    quad: [Id; 4],
) -> Result<()> {
    if pending.len() == pending.capacity() {
        let next_cap = pending.capacity().saturating_mul(2).max(64);
        let bytes = (next_cap as u64).saturating_mul(std::mem::size_of::<[Id; 4]>() as u64);
        charge.resize(bytes)?;
        pending.reserve_exact(next_cap - pending.len());
    }
    pending.push(quad);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn eval_delete_term(
    ctx: &Ctx,
    poll: &mut Poll<'_>,
    term: &DeleteTerm,
    intern_key_buf: &mut Vec<u8>,
    intern_key_charge: &super::ctx::Charge<'_>,
    table: &Table,
    col_map: &[Option<usize>],
    row: usize,
    bound_ids: &[(&str, Id)],
) -> Result<Option<Id>> {
    Ok(match term {
        DeleteTerm::Const(id) => *id,
        DeleteTerm::Var(vr) => resolve_var(*vr, table, col_map, row, bound_ids),
        DeleteTerm::Triple(pat) => {
            poll.tick()?;
            // Admit copied pattern constants/structure before `instantiate`, decode
            // variable terms into `decode`, and look up using the admitted `intern_key_buf`.
            let _pat_charge = ctx.charge(term_pattern_bytes(pat))?;
            let decode = ctx.charge(0)?;
            let mut decode_err = None;
            let term = super::instantiate(
                pat,
                &mut |v| {
                    let id = resolve_var_name(ctx, v, table, col_map, row, bound_ids)?;
                    match ctx.term_checked_into(id, &decode) {
                        Ok(t) => t,
                        Err(err) => {
                            decode_err.get_or_insert(err);
                            None
                        }
                    }
                },
                &mut |_| Term::BlankNode(oxrdf::BlankNode::default()),
            );
            if let Some(err) = decode_err {
                return Err(err);
            }
            match term {
                Some(t) => {
                    lookup_term_ref_admitted(ctx, t.as_ref(), intern_key_buf, intern_key_charge, 0)?
                }
                None => None,
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn eval_insert_term<'a>(
    txn: &mut WriteTxn<'_>,
    minted: &mut Minted,
    minted_charge: &super::ctx::Charge<'_>,
    ctx: &Ctx,
    poll: &mut Poll<'_>,
    term: &InsertTerm<'a>,
    consts: &mut [HoistedConst<'a>],
    bnode_labels: &BnodeLabelMap<'a>,
    row_bnodes: &mut [Option<Id>],
    intern_key_buf: &mut Vec<u8>,
    intern_key_charge: &super::ctx::Charge<'_>,
    table: &Table,
    col_map: &[Option<usize>],
    row: usize,
    bound_ids: &[(&str, Id)],
    initial_store: &mut [Option<Option<Id>>],
) -> Result<Option<Id>> {
    Ok(match term {
        InsertTerm::Const { idx, .. } => {
            Some(consts[*idx].intern(txn, intern_key_buf, intern_key_charge)?)
        }
        InsertTerm::InvalidConst => None,
        InsertTerm::Var(vr) => resolve_insert_var(
            txn,
            minted,
            minted_charge,
            intern_key_buf,
            intern_key_charge,
            ctx,
            poll,
            *vr,
            table,
            col_map,
            row,
            bound_ids,
            initial_store,
        )?,
        InsertTerm::BlankNode(slot) => Some(get_bnode_slot(txn, row_bnodes, *slot)),
        InsertTerm::CdtLiteral(l) => {
            // The labels inside a composite literal of the template name the
            // template's blank nodes, fresh per solution and shared across the row.
            let poll_ref: &Poll<'_> = poll;
            let relabeled =
                super::cdt::relabel_literal_admitted(ctx, l, &mut || poll_ref.tick(), &mut |b| {
                    let id = match bnode_labels.get_checked(b, poll_ref)? {
                        Some(slot) => get_bnode_slot(txn, row_bnodes, slot),
                        None => txn.new_bnode(),
                    };
                    Ok(crate::id::bnode_label(id.payload()))
                })?;
            let id = match relabeled {
                Some(admitted) => intern_term_ref_admitted(
                    txn,
                    oxrdf::TermRef::Literal(admitted.literal.as_ref()),
                    intern_key_buf,
                    intern_key_charge,
                )?,
                None => intern_term_ref_admitted(
                    txn,
                    oxrdf::TermRef::Literal(l.as_ref()),
                    intern_key_buf,
                    intern_key_charge,
                )?,
            };
            Some(id)
        }
        InsertTerm::Triple(pat) => {
            poll.tick()?;
            let _pat_charge = ctx.charge(term_pattern_bytes(pat))?;
            let decode = ctx.charge(0)?;
            let poll_ref: &Poll<'_> = poll;
            let mut bn = |b: &str| -> Result<Term> {
                let id = match bnode_labels.get_checked(b, poll_ref)? {
                    Some(slot) => get_bnode_slot(txn, row_bnodes, slot),
                    None => txn.new_bnode(),
                };
                Ok(Term::BlankNode(crate::store::bnode_for(id)))
            };
            let mut var_fn = |v: &str| -> Result<Option<Term>> {
                let Some(id) = resolve_var_name(ctx, v, table, col_map, row, bound_ids) else {
                    return Ok(None);
                };
                ctx.term_checked_into(id, &decode)
            };
            let term = super::try_instantiate(pat, &mut var_fn, &mut bn)?;
            match term {
                Some(term) => {
                    let stored = minted.stored(txn, ctx, minted_charge, poll, &term)?;
                    Some(intern_term_ref_admitted(
                        txn,
                        stored.term.as_ref().into(),
                        intern_key_buf,
                        intern_key_charge,
                    )?)
                }
                None => None,
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn run_delete_insert(
    txn: &mut WriteTxn<'_>,
    delete: &[GroundQuadPattern],
    insert: &[QuadPattern],
    using: Option<&QueryDataset>,
    pattern: &GraphPattern,
    req: &Request<'_>,
    stats: &mut UpdateStats,
) -> Result<()> {
    // The WHERE clause reads a frozen snapshot of what the graph view's protections leave
    // visible, so mutations applied to `txn` during streaming never perturb the read.
    let snap = txn.read_view()?;
    let mut ctx = req.ctx(snap);
    ctx.configure_extensions(pattern);
    if let Some(QueryDataset { default, named }) = using {
        ctx.dataset.default = Some(
            default
                .iter()
                .map(|n| ctx.intern_term(&Term::NamedNode(n.clone())))
                .collect(),
        );
        // WITH is encoded as USING without USING NAMED: named graphs stay visible
        ctx.dataset.named = named.as_ref().map(|n| {
            n.iter()
                .map(|n| ctx.intern_term(&Term::NamedNode(n.clone())))
                .collect()
        });
    }
    // the WHERE clause reads the request's graph view only
    super::restrict_ctx(&mut ctx, req.opts.graphs.as_ref())?;
    if let Some(r) = &req.opts.rdfs {
        ctx.rdfs = Some(r.schema_in_ctx(&ctx)?);
    }
    let initial = crate::sparql::rdfs::initial_bindings(&ctx, pattern, &req.opts.initial_bindings);
    let pattern = super::rdfs::apply(&ctx, pattern, &req.opts.initial_bindings);
    // list bindings were joined by the parser (see `parse_update`)
    let mut planner = Planner::new(&ctx);
    // initial bindings: substitute variables in the WHERE clause
    for (name, term) in initial {
        planner.bind_initial(name, term);
    }
    let node = planner.plan(&pattern, &ActiveGraph::Default, Vec::new())?;
    // Shared so streaming cursor operators, LIMIT, ASK and EXISTS share one context.
    let ctx = ctx.into_shared();
    let plan_depth = super::depth::check_plan(node.depth())?;

    // Initial bindings are pre-interned for template use: the planner substituted them
    // out of the WHERE clause, so they won't appear in result batches, but templates may
    // still reference these variables.
    let init_charge = ctx.charge(0)?;
    let init_len = req.opts.initial_bindings.len();
    if init_len > 0 {
        let bytes = (init_len as u64).saturating_mul(
            (std::mem::size_of::<(&str, Id)>() + std::mem::size_of::<Option<Option<Id>>>()) as u64,
        );
        init_charge.resize(bytes)?;
    }
    let mut bound_ids: Vec<(&str, Id)> = Vec::with_capacity(init_len);
    for (name, term) in &req.opts.initial_bindings {
        bound_ids.push((name.as_str(), ctx.intern_outside_term(term)));
    }
    let mut initial_store: Vec<Option<Option<Id>>> = vec![None; init_len];
    ctx.check()?;

    let has_initial_bnode = req
        .opts
        .initial_bindings
        .iter()
        .any(|(_, t)| term_contains_bnode(t));
    let bnodes_disjoint = !has_initial_bnode && !ctx.calls_extensions;

    let access = req.opts.graphs.as_deref();
    let check_graph = |g: Option<Id>| -> Result<()> {
        match (access, g) {
            (Some(a), Some(g)) => check_graph_id(a, &ctx, g),
            _ => Ok(()),
        }
    };

    // Template compilation and all template/column-map allocations are deferred until the
    // first nonempty batch and pre-admitted against `ctx` (and its `QueryPool` grant).
    let template_charge = ctx.charge(0)?;
    let mut var_charge = ctx.var_charge()?;
    let mut compiled: Option<CompiledOp<'_>> = None;
    let mut col_map_charge = ctx.charge(0)?;
    let mut cached_vars: Option<Vec<VarId>> = None;
    let mut col_map: Vec<Option<usize>> = Vec::new();

    // A blank node the WHERE clause minted (BNODE(), a SERVICE result) is not in the
    // store: inserting it makes a new stored node, the same one wherever the operation
    // inserts it, and never one that exists already.
    let mut minted = Minted::default();
    let minted_charge = ctx.charge(0)?;
    let mut pending_ins: Vec<[Id; 4]> = Vec::new();
    let pending_ins_charge = ctx.charge(0)?;
    let mut intern_key_buf: Vec<u8> = Vec::new();
    let intern_key_charge = ctx.charge(0)?;
    let mut poll = Poll::new(req, &ctx);

    let mut apply_batch = |table: &Table| -> Result<()> {
        if table.is_empty() {
            return Ok(());
        }
        poll.check()?;
        if compiled.is_none() {
            let c = compile_delete_insert(
                &ctx,
                delete,
                insert,
                &bound_ids,
                bnodes_disjoint,
                &template_charge,
                &mut var_charge,
                &mut poll,
            )?;
            compiled = Some(c);
        }
        let op = compiled.as_mut().expect("compiled above");
        if cached_vars.as_deref() != Some(table.vars.as_slice()) {
            // Allocate the replacement map and var vector under a fresh charge so
            // the old backing remains covered by `col_map_charge` until dropped.
            let bytes = (ctx.nvars() as u64)
                .saturating_mul(std::mem::size_of::<Option<usize>>() as u64)
                .saturating_add(
                    (table.vars.len() as u64).saturating_mul(std::mem::size_of::<VarId>() as u64),
                );
            let new_charge = ctx.charge(bytes)?;
            let new_col_map = table.var_map(ctx.nvars());
            let new_cached_vars = Some(table.vars.clone());
            col_map = new_col_map;
            cached_vars = new_cached_vars;
            col_map_charge = new_charge;
        }
        for row in 0..table.len() {
            poll.tick()?;

            for dq in &op.delete {
                poll.tick()?;
                // A graph taken from a variable is checked for every solution,
                // before anything else of the quad is looked up or skipped.
                if let DeleteGraph::Var(vr) = dq.graph {
                    check_graph(resolve_var(vr, table, &col_map, row, &bound_ids))?;
                }
                if dq.cannot_emit && !dq.has_dynamic_triple {
                    continue;
                }
                let s = eval_delete_term(
                    &ctx,
                    &mut poll,
                    &dq.subject,
                    &mut intern_key_buf,
                    &intern_key_charge,
                    table,
                    &col_map,
                    row,
                    &bound_ids,
                )?;
                let p = match dq.predicate {
                    DeleteNamed::Const(id) => id,
                    DeleteNamed::Var(vr) => resolve_var(vr, table, &col_map, row, &bound_ids),
                };
                let o = eval_delete_term(
                    &ctx,
                    &mut poll,
                    &dq.object,
                    &mut intern_key_buf,
                    &intern_key_charge,
                    table,
                    &col_map,
                    row,
                    &bound_ids,
                )?;
                let g = match dq.graph {
                    DeleteGraph::Const(id) => id,
                    DeleteGraph::Var(vr) => resolve_var(vr, table, &col_map, row, &bound_ids),
                };
                if let (Some(s), Some(p), Some(o), Some(g)) = (s, p, o, g)
                    && txn.delete([s, p, o, g])?
                {
                    stats.deleted += 1;
                }
            }

            if !op.row_bnodes.is_empty() {
                op.row_bnodes.fill(None);
            }
            for iq in &op.insert.quads {
                poll.tick()?;
                if let InsertGraph::Var(vr) = iq.graph {
                    check_graph(resolve_var(vr, table, &col_map, row, &bound_ids))?;
                }
                if iq.skip_eval {
                    continue;
                }
                let s = eval_insert_term(
                    txn,
                    &mut minted,
                    &minted_charge,
                    &ctx,
                    &mut poll,
                    &iq.subject,
                    &mut op.insert.consts,
                    &op.insert.bnode_labels,
                    &mut op.row_bnodes,
                    &mut intern_key_buf,
                    &intern_key_charge,
                    table,
                    &col_map,
                    row,
                    &bound_ids,
                    &mut initial_store,
                )?;
                let o = eval_insert_term(
                    txn,
                    &mut minted,
                    &minted_charge,
                    &ctx,
                    &mut poll,
                    &iq.object,
                    &mut op.insert.consts,
                    &op.insert.bnode_labels,
                    &mut op.row_bnodes,
                    &mut intern_key_buf,
                    &intern_key_charge,
                    table,
                    &col_map,
                    row,
                    &bound_ids,
                    &mut initial_store,
                )?;
                let p = match iq.predicate {
                    InsertNamed::Const(idx) => Some(op.insert.consts[idx].intern(
                        txn,
                        &mut intern_key_buf,
                        &intern_key_charge,
                    )?),
                    InsertNamed::Var(vr) => resolve_insert_var(
                        txn,
                        &mut minted,
                        &minted_charge,
                        &mut intern_key_buf,
                        &intern_key_charge,
                        &ctx,
                        &mut poll,
                        vr,
                        table,
                        &col_map,
                        row,
                        &bound_ids,
                        &mut initial_store,
                    )?,
                };
                let g = match iq.graph {
                    InsertGraph::DefaultGraph => Some(Id::DEFAULT_GRAPH),
                    InsertGraph::Const(idx) => Some(op.insert.consts[idx].intern(
                        txn,
                        &mut intern_key_buf,
                        &intern_key_charge,
                    )?),
                    InsertGraph::Var(vr) => resolve_insert_var(
                        txn,
                        &mut minted,
                        &minted_charge,
                        &mut intern_key_buf,
                        &intern_key_charge,
                        &ctx,
                        &mut poll,
                        vr,
                        table,
                        &col_map,
                        row,
                        &bound_ids,
                        &mut initial_store,
                    )?,
                };
                if iq.cannot_emit {
                    continue;
                }
                let (Some(s), Some(p), Some(o), Some(g)) = (s, p, o, g) else {
                    continue;
                };
                // An instantiation that is not a valid RDF quad is skipped (SPARQL
                // 1.1 Update §3.1.3): subject an IRI or blank node, predicate an
                // IRI, graph an IRI. Kinds come from the stored keys, including
                // terms this transaction just added to the delta vocabulary.
                if (iq.check_subject_kind
                    && !matches!(ctx.kind(s), TermKind::Iri | TermKind::BNode))
                    || (iq.check_predicate_kind && ctx.kind(p) != TermKind::Iri)
                    || (iq.check_graph_kind
                        && g != Id::DEFAULT_GRAPH
                        && ctx.kind(g) != TermKind::Iri)
                {
                    continue;
                }
                if op.stream_inserts {
                    if txn.insert([s, p, o, g])? {
                        stats.inserted += 1;
                    }
                } else {
                    push_pending_insert(&mut pending_ins, &pending_ins_charge, [s, p, o, g])?;
                }
            }
        }
        Ok(())
    };

    let executed = super::depth::with_stack(plan_depth, || {
        // Inline value/empty leaves are already materialized in the plan node: execute
        // directly to keep borrowed backing without cloning the node or promoting ledger
        // state, while all other plans stream in bounded batches through `cursor::drain`.
        if matches!(
            node.kind,
            super::plan::Kind::Values(_)
                | super::plan::Kind::SharedValues(_)
                | super::plan::Kind::Empty
        ) {
            let (input, _) = super::cursor::collect_plan(&ctx, &node)?;
            apply_batch(&input.table)
        } else {
            super::cursor::drain(&ctx, &node, &mut apply_batch)
        }
    });
    drop(apply_batch);
    drop(compiled);
    drop(template_charge);
    drop(col_map);
    drop(cached_vars);
    drop(col_map_charge);
    drop(intern_key_buf);
    drop(intern_key_charge);
    drop(minted);
    drop(minted_charge);
    drop(bound_ids);
    drop(initial_store);
    drop(init_charge);
    // Actual extension callback failures already latched `ctx.fail_extension` at the
    // callback failure site. Ordinary WHERE/template refusals propagate directly here and
    // are latched locally onto the passed `WriteTxn` by `update_in` when mutations were
    // staged, without fanning out to sibling writers sharing the dataset UUID.
    executed?;
    // Template decoders propagate decode refusals directly; re-check the context before
    // applying any deferred inserts in case another path latched a refusal or the
    // request was cancelled or timed out.
    ctx.check()?;
    req.check()?;
    stats.mem_peak_bytes = stats.mem_peak_bytes.max(ctx.mem_peak());
    for (i, q) in pending_ins.into_iter().enumerate() {
        if i % 1024 == 1023 {
            req.check()?;
        }
        if txn.insert(q)? {
            stats.inserted += 1;
        }
    }
    drop(pending_ins_charge);
    drop(var_charge);
    Ok(())
}

/// A term returned by [`Minted::stored`] paired with its retained memory charge
/// and exact charged byte size (including serialized CDT `String::capacity()`).
struct AdmittedTerm<'a, 'q> {
    term: Cow<'a, Term>,
    bytes: u64,
    _charge: super::ctx::Charge<'q>,
}

/// The stored blank nodes that the minted blank nodes of one operation's solutions
/// become when inserted.
#[derive(Default)]
struct Minted(FxHashMap<u64, Id>);

impl Minted {
    /// The stored id of a blank node id: itself for a stored node, else (a node the
    /// WHERE clause minted) a new stored node, the same one for the same minted node.
    /// Pre-admits map growth against `charge` before resizing or allocating a stored node.
    fn id(
        &mut self,
        txn: &mut WriteTxn<'_>,
        charge: &super::ctx::Charge<'_>,
        id: Id,
    ) -> Result<Id> {
        if id.payload() & Id::LOCAL_BNODE_BIT == 0 {
            return Ok(id);
        }
        if let Some(&stored) = self.0.get(&id.payload()) {
            return Ok(stored);
        }
        reserve_map_one(&mut self.0, charge, 0)?;
        let stored = txn.new_bnode();
        self.0.insert(id.payload(), stored);
        Ok(stored)
    }

    /// `t` with the minted blank nodes inside its triple terms and composite literals
    /// replaced by stored ones, pre-admitting map growth and CDT/triple scratch and
    /// propagating refusals and cancellation immediately.
    fn stored<'a, 'q>(
        &mut self,
        txn: &mut WriteTxn<'_>,
        ctx: &'q Ctx,
        charge: &super::ctx::Charge<'_>,
        poll: &mut Poll<'_>,
        t: &'a Term,
    ) -> Result<AdmittedTerm<'a, 'q>> {
        poll.tick()?;
        match t {
            Term::BlankNode(b) => match crate::id::parse_bnode_payload(b.as_str()) {
                Some(p) => Ok(AdmittedTerm {
                    term: Cow::Owned(Term::BlankNode(crate::store::bnode_for(self.id(
                        txn,
                        charge,
                        Id::bnode(p),
                    )?))),
                    bytes: 48,
                    _charge: ctx.charge(0)?,
                }),
                None => Ok(AdmittedTerm {
                    term: Cow::Borrowed(t),
                    bytes: 0,
                    _charge: ctx.charge(0)?,
                }),
            },
            Term::Triple(tr) => {
                let out_charge = ctx.charge(owned_term_bytes(t))?;
                let s = match &tr.subject {
                    oxrdf::NamedOrBlankNode::BlankNode(b) => {
                        match crate::id::parse_bnode_payload(b.as_str()) {
                            Some(p) => oxrdf::NamedOrBlankNode::BlankNode(crate::store::bnode_for(
                                self.id(txn, charge, Id::bnode(p))?,
                            )),
                            None => tr.subject.clone(),
                        }
                    }
                    oxrdf::NamedOrBlankNode::NamedNode(n) => {
                        oxrdf::NamedOrBlankNode::NamedNode(n.clone())
                    }
                };
                let o_adm = self.stored(txn, ctx, charge, poll, &tr.object)?;
                let child_bytes = match &o_adm.term {
                    Cow::Owned(_) => o_adm.bytes.max(owned_term_bytes(&tr.object)),
                    Cow::Borrowed(_) => owned_term_bytes(&tr.object),
                };
                let s_bytes = match &s {
                    oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len() as u64 + 32,
                    oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len() as u64 + 32,
                };
                let total_bytes = (std::mem::size_of::<oxrdf::Triple>() as u64)
                    .saturating_add(s_bytes)
                    .saturating_add(tr.predicate.as_str().len() as u64 + 32)
                    .saturating_add(child_bytes);
                let rebuilt = Term::Triple(Box::new(oxrdf::Triple::new(
                    s,
                    tr.predicate.clone(),
                    o_adm.term.into_owned(),
                )));
                let final_bytes = total_bytes.max(owned_term_bytes(&rebuilt));
                out_charge.resize(final_bytes)?;
                drop(o_adm._charge);
                Ok(AdmittedTerm {
                    term: Cow::Owned(rebuilt),
                    bytes: final_bytes,
                    _charge: out_charge,
                })
            }
            // the labels inside a composite literal name blank nodes as the labels
            // outside it do. A label of no stored or minted node stays as it is.
            Term::Literal(l) => {
                let poll_ref: &Poll<'_> = poll;
                let relabeled = super::cdt::relabel_literal_admitted(
                    ctx,
                    l,
                    &mut || poll_ref.tick(),
                    &mut |b| match crate::id::parse_bnode_payload(b) {
                        Some(p) => {
                            let stored = self.id(txn, charge, Id::bnode(p))?;
                            Ok(crate::id::bnode_label(stored.payload()))
                        }
                        None => copy_str_checked_poll(b, poll_ref),
                    },
                )?;
                match relabeled {
                    Some(admitted) => Ok(AdmittedTerm {
                        term: Cow::Owned(Term::Literal(admitted.literal)),
                        bytes: admitted.bytes,
                        _charge: admitted.charge,
                    }),
                    None => Ok(AdmittedTerm {
                        term: Cow::Borrowed(t),
                        bytes: 0,
                        _charge: ctx.charge(0)?,
                    }),
                }
            }
            _ => Ok(AdmittedTerm {
                term: Cow::Borrowed(t),
                bytes: 0,
                _charge: ctx.charge(0)?,
            }),
        }
    }
}

const LOAD_ACCEPT: &str = "text/turtle, application/n-triples, application/n-quads, \
    application/trig, application/rdf+xml, application/ld+json;q=0.9, \
    application/trix+xml;q=0.8, application/rdf+thrift;q=0.8, \
    application/rdf+protobuf;q=0.8, application/rdf+json;q=0.8, text/owl-functional;q=0.7";

fn resolve_http_format(url: &str, ct: &str) -> Result<RdfSyntax> {
    let url_path = std::path::Path::new(url);
    JenaFormat::from_media_type(ct)
        .map(RdfSyntax::Jena)
        .or_else(|| crate::io::format_for_media_type(ct).map(RdfSyntax::Rdf))
        .or_else(|| RdfSyntax::from_name(ct).filter(|s| *s == RdfSyntax::OwlFunctional))
        .or_else(|| RdfSyntax::from_path(url_path))
        .ok_or_else(|| Error::invalid(format!("LOAD {url}: unknown content type {ct}")))
}

/// Wraps an HTTP `LOAD` [`outbound::Body`](crate::outbound::Body) beneath codec sniffing
/// and decompression so write cancellation and deadlines stop raw socket reads inside
/// decoders, and outbound timeouts, raw response-size ceilings and budgets are recorded
/// directly even if a decompressor wraps or replaces the underlying `io::Error`.
struct LoadHttpBody {
    inner: crate::outbound::Body,
    url: String,
    opts: crate::guard::WriteOptions,
    fatal: Arc<parking_lot::Mutex<Option<Error>>>,
}

impl LoadHttpBody {
    fn uncounted(self) -> (Self, Arc<RequestBudget>) {
        let (inner, budget) = self.inner.uncounted();
        (
            Self {
                inner,
                url: self.url,
                opts: self.opts,
                fatal: self.fatal,
            },
            budget,
        )
    }
}

impl Read for LoadHttpBody {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Err(e) = self.opts.check() {
            let saved = match &e {
                Error::Cancelled => Error::Cancelled,
                Error::Timeout => Error::Timeout,
                other => Error::invalid(other.to_string()),
            };
            self.fatal.lock().get_or_insert(saved);
            return Err(std::io::Error::other(e));
        }
        self.inner.read(buf).inspect_err(|e| {
            if let Some(limit) = e
                .get_ref()
                .and_then(|i| i.downcast_ref::<crate::outbound::LimitError>())
            {
                let saved = if matches!(limit, crate::outbound::LimitError::Timeout(_)) {
                    match self.opts.check() {
                        Err(control) => control,
                        Ok(()) => Error::invalid(format!("LOAD {}: {limit}", self.url)),
                    }
                } else {
                    Error::invalid(format!("LOAD {}: {limit}", self.url))
                };
                self.fatal.lock().get_or_insert(saved);
                return;
            }
            if let Some(Error::BudgetExceeded(b)) =
                e.get_ref().and_then(|i| i.downcast_ref::<Error>())
            {
                self.fatal.lock().get_or_insert(Error::BudgetExceeded(*b));
            }
        })
    }
}

/// Wraps an HTTP `LOAD` body reader so plain I/O failures (connection drops, corrupt
/// compressed payloads) become `Error::Invalid("LOAD <url>: …")` while typed engine
/// errors (budgets, cancellation, timeout) keep their own variants, including when a
/// decompressor masked a control or budget error recorded by [`LoadHttpBody`].
struct LoadHttpReader<R> {
    inner: R,
    url: String,
    fatal: Arc<parking_lot::Mutex<Option<Error>>>,
}

impl<R: Read> Read for LoadHttpReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf).map_err(|e| {
            let err = match crate::codec::io_error(e) {
                Error::Io(raw) => {
                    if let Some(f) = self.fatal.lock().as_ref().and_then(|err| match err {
                        Error::Cancelled => Some(Error::Cancelled),
                        Error::Timeout => Some(Error::Timeout),
                        Error::BudgetExceeded(b) => Some(Error::BudgetExceeded(*b)),
                        _ => None,
                    }) {
                        f
                    } else {
                        Error::invalid(format!("LOAD {}: {raw}", self.url))
                    }
                }
                other => other,
            };
            std::io::Error::other(err)
        })
    }
}

type PreparedLoad = (
    crate::io::Source,
    Option<Arc<parking_lot::Mutex<Option<Error>>>>,
);

/// Build a [`crate::io::Source`] for a single-operation SPARQL `LOAD`, checking file or
/// outbound permissions and write controls before the writer lock is acquired.
fn prepare_load_source(
    source: &NamedNode,
    dest: &GraphName,
    req: &Request<'_>,
    wopts: &crate::guard::WriteOptions,
) -> std::result::Result<PreparedLoad, crate::store::SparqlLoadError> {
    use crate::outbound::{LimitError, SendFailure};
    use crate::store::SparqlLoadError;

    wopts.check().map_err(SparqlLoadError::Store)?;
    let opts = req.opts;
    let url = source.as_str();
    let graph = match dest {
        GraphName::NamedNode(n) => Some(n.clone()),
        GraphName::DefaultGraph => None,
    };
    if url.starts_with("file:") {
        if opts.forbid_file_load {
            return Err(SparqlLoadError::Store(Error::NotPermitted(
                "LOAD <file:…> requires server-admin".into(),
            )));
        }
        let path = opts.file_loads.check(url).map_err(|e| match e {
            Error::NotPermitted(_) => SparqlLoadError::Store(e),
            other => SparqlLoadError::Source(other),
        })?;
        let mut src =
            crate::io::Source::from_path(&path, graph).map_err(SparqlLoadError::Source)?;
        src.base = Some(url.to_string());
        src.name = path.display().to_string();
        // Open and inspect the file's magic bytes before taking the writer lock, so a
        // missing file or unsupported codec fails here as a source error.
        let _ = src.codec().map_err(SparqlLoadError::Source)?;
        return Ok((src, None));
    }
    if opts.forbid_remote_load {
        return Err(SparqlLoadError::Store(Error::NotPermitted(
            "LOAD <http…> requires the federate permission".into(),
        )));
    }
    let policy = &opts.outbound;
    let timeout = wopts.deadline.map_or(policy.timeout, |d| {
        d.saturating_duration_since(Instant::now())
    });
    let resp = policy
        .send_classified(&req.budget, url, timeout, |client, u| {
            client.get(u).header("Accept", LOAD_ACCEPT)
        })
        .map_err(|f| match f {
            SendFailure::Refused(m) => {
                SparqlLoadError::Store(Error::NotPermitted(format!("LOAD <{url}>: {m}")))
            }
            SendFailure::Budget(b) => SparqlLoadError::Store(Error::BudgetExceeded(b)),
            SendFailure::Limit(LimitError::Timeout(m)) => {
                if let Err(control) = wopts.check() {
                    SparqlLoadError::Store(control)
                } else {
                    SparqlLoadError::Store(Error::invalid(format!("LOAD {url}: {m}")))
                }
            }
            SendFailure::Limit(LimitError::ResponseTooLarge(m)) => {
                SparqlLoadError::Store(Error::invalid(format!("LOAD {url}: {m}")))
            }
            SendFailure::Failed(m) => {
                if let Err(control) = wopts.check() {
                    SparqlLoadError::Store(control)
                } else {
                    SparqlLoadError::Source(Error::invalid(format!("LOAD {url}: {m}")))
                }
            }
        })?;
    if !resp.status.is_success() {
        return Err(SparqlLoadError::Source(Error::invalid(format!(
            "LOAD {url}: {}",
            resp.status
        ))));
    }
    let format = resolve_http_format(url, &resp.content_type).map_err(SparqlLoadError::Source)?;
    let url_path = std::path::Path::new(url);
    let fatal = Arc::new(parking_lot::Mutex::new(None));
    let mut body = LoadHttpBody {
        inner: resp.body,
        url: url.to_string(),
        opts: wopts.clone(),
        fatal: Arc::clone(&fatal),
    };
    let (codec, head) = crate::io::sniff_codec(&mut body, Some(url_path), url).map_err(|e| {
        if let Some(f) = fatal.lock().take() {
            return SparqlLoadError::Store(f);
        }
        match e {
            Error::BudgetExceeded(_) | Error::Cancelled | Error::Timeout => {
                SparqlLoadError::Store(e)
            }
            other => SparqlLoadError::Source(read_error(url, other)),
        }
    })?;
    // Compressed data counts in the request's budget once decompressed, and is held to
    // the response ceiling then too.
    let (body, count) = if codec == crate::codec::Codec::None {
        (body, None)
    } else {
        let (body, budget) = body.uncounted();
        (body, Some(budget))
    };
    let r = codec
        .reader_send(
            std::io::Cursor::new(head).chain(body),
            Some(policy.max_response_bytes),
        )
        .map_err(|e| {
            if let Some(f) = fatal.lock().take() {
                return SparqlLoadError::Store(f);
            }
            SparqlLoadError::Source(e)
        })?;
    let r: Box<dyn Read + Send> = match count {
        Some(budget) => Box::new(crate::outbound::Counted { inner: r, budget }),
        None => r,
    };
    let mut src = crate::io::Source::from_decoded_reader(
        LoadHttpReader {
            inner: r,
            url: url.to_string(),
            fatal: Arc::clone(&fatal),
        },
        format,
        graph,
    );
    src.base = Some(url.to_string());
    src.name = url.to_string();
    src.max_decompressed = Some(policy.max_response_bytes);
    Ok((src, Some(fatal)))
}

#[allow(clippy::too_many_arguments)]
fn run_single_load(
    store: &Store,
    silent: bool,
    source: &NamedNode,
    destination: &GraphName,
    req: &Request<'_>,
    wopts: crate::guard::WriteOptions,
    kind: crate::commit::CommitKind,
    parse_ms: f64,
    t1: Instant,
    hook: Option<crate::guard::CommitHook<'_>>,
) -> Result<UpdateStats> {
    use crate::store::SparqlLoadError;

    wopts.check()?;
    if let Some(m) = &wopts.message {
        crate::annotations::validate_message(m)?;
    }
    let noop = |wopts: crate::guard::WriteOptions| -> Result<crate::commit::Receipt> {
        wopts.check()?;
        store.try_write_with(kind, wopts)?.commit()
    };
    let receipt = match prepare_load_source(source, destination, req, &wopts) {
        Ok((src, fatal)) => match store.load_sparql(&src, kind, &wopts, hook) {
            Ok(r) => r,
            Err(SparqlLoadError::Store(e)) => return Err(e),
            Err(SparqlLoadError::Source(e)) => {
                if let Some(f) = fatal.as_ref().and_then(|slot| slot.lock().take()) {
                    return Err(f);
                }
                if silent {
                    noop(wopts)?
                } else {
                    return Err(e);
                }
            }
        },
        Err(SparqlLoadError::Source(_)) if silent => noop(wopts)?,
        Err(other) => return Err(other.into_inner()),
    };
    let inserted = if receipt.committed {
        receipt.commit.inserted
    } else {
        0
    };
    let exec_ms = t1.elapsed().as_secs_f64() * 1000.0;
    Ok(UpdateStats {
        inserted,
        deleted: 0,
        operations: 1,
        timing: Timing {
            parse_ms,
            plan_ms: 0.0,
            exec_ms,
            serialize_ms: 0.0,
            total_ms: parse_ms + exec_ms,
        },
        commit: Some(receipt),
        mem_peak_bytes: 0,
        rows_produced: 0,
    })
}

fn load(
    txn: &mut WriteTxn<'_>,
    source: &NamedNode,
    dest: &GraphName,
    silent: bool,
    stats: &mut UpdateStats,
    req: &Request<'_>,
) -> Result<()> {
    let opts = req.opts;
    let url = source.as_str();
    let into = Into {
        graph: match dest {
            GraphName::NamedNode(n) => Some(n.clone()),
            GraphName::DefaultGraph => None,
        },
        base: url,
        silent,
    };
    if url.starts_with("file:") {
        if opts.forbid_file_load {
            return Err(Error::NotPermitted(
                "LOAD <file:…> requires server-admin".into(),
            ));
        }
        let path = opts.file_loads.check(url)?;
        let format = RdfSyntax::from_path(&path).ok_or_else(|| {
            Error::invalid(format!("cannot determine RDF format of {}", path.display()))
        })?;
        let mut f = std::fs::File::open(&path)?;
        let name = path.display().to_string();
        let (codec, head) = crate::io::sniff_codec(&mut f, Some(&path), &name)?;
        let r = codec.reader(std::io::Cursor::new(head).chain(f), None)?;
        return insert_parsed(txn, r, format, &name, &into, None, stats, req);
    }
    if opts.forbid_remote_load {
        return Err(Error::NotPermitted(
            "LOAD <http…> requires the federate permission".into(),
        ));
    }
    let policy = &opts.outbound;
    // within the update's deadline too
    let timeout = req.deadline.map_or(policy.timeout, |d| {
        d.saturating_duration_since(Instant::now())
    });
    let resp = policy
        .send(&req.budget, url, timeout, |client, u| {
            client.get(u).header("Accept", LOAD_ACCEPT)
        })
        .map_err(|f| {
            f.into_error(&format!("LOAD <{url}>"), |m| {
                Error::invalid(format!("LOAD {url}: {m}"))
            })
        })?;
    if !resp.status.is_success() {
        return Err(Error::invalid(format!("LOAD {url}: {}", resp.status)));
    }
    let format = resolve_http_format(url, &resp.content_type)?;
    let url_path = std::path::Path::new(url);
    let mut body = resp.body;
    let (codec, head) =
        crate::io::sniff_codec(&mut body, Some(url_path), url).map_err(|e| read_error(url, e))?;
    // compressed data counts in the request's budget once decompressed, and is held to
    // the response ceiling then too
    let (body, count) = if codec == crate::codec::Codec::None {
        (body, None)
    } else {
        let (body, budget) = body.uncounted();
        (body, Some(budget))
    };
    let r = codec.reader(
        std::io::Cursor::new(head).chain(body),
        Some(policy.max_response_bytes),
    )?;
    let r: Box<dyn Read> = match count {
        Some(budget) => Box::new(crate::outbound::Counted { inner: r, budget }),
        None => r,
    };
    insert_parsed(
        txn,
        r,
        format,
        url,
        &into,
        Some(policy.max_response_bytes),
        stats,
        req,
    )
    .map_err(|e| read_error(url, e))
}

/// Where the quads of a `LOAD` go.
struct Into<'a> {
    graph: Option<NamedNode>,
    base: &'a str,
    /// insert the quads once all of them parsed: a failed `LOAD SILENT` leaves nothing
    /// behind (a failed `LOAD` fails the whole request)
    silent: bool,
}

/// Parse `r` as it streams in and insert its quads. A body in one of Jena's syntaxes can
/// expand far past its own size, so its quads, counted as N-Quads, are held to
/// `expansion_limit` as well.
#[allow(clippy::too_many_arguments)]
fn insert_parsed(
    txn: &mut WriteTxn<'_>,
    r: impl Read,
    syntax: RdfSyntax,
    name: &str,
    into: &Into<'_>,
    expansion_limit: Option<u64>,
    stats: &mut UpdateStats,
    req: &Request<'_>,
) -> Result<()> {
    let mut labels = std::collections::HashMap::new();
    let mut held = Vec::new();
    let mut i = 0usize;
    let mut insert = |q: oxrdf::Quad| -> Result<()> {
        if i % 4096 == 4095 {
            req.check()?;
        }
        i += 1;
        let ids = txn.encode_quad(&q, &mut labels)?;
        if into.silent {
            held.push(ids);
        } else if txn.insert(ids)? {
            stats.inserted += 1;
        }
        Ok(())
    };
    match syntax {
        RdfSyntax::Rdf(format) => {
            let mut parser = RdfParser::from_format(format)
                .with_base_iri(into.base)
                .map_err(|e| Error::invalid(e.to_string()))?;
            if let Some(g) = &into.graph {
                parser = parser.with_default_graph(oxrdf::GraphName::NamedNode(g.clone()));
            }
            let r = crate::nesting::Guarded::rdf(r, format, name);
            for q in parser.for_reader(r) {
                insert(q.map_err(|e| match e {
                    RdfParseError::Io(e) => crate::codec::io_error(e),
                    RdfParseError::Syntax(e) => Error::RdfParse(format!("{name}: {e}")),
                })?)?;
            }
        }
        RdfSyntax::Jena(format) => {
            let mut expansion = crate::jena_formats::Expansion::new(expansion_limit);
            crate::jena_formats::read_into(format, r, Some(into.base), name, |mut q| {
                if let (Some(g), oxrdf::GraphName::DefaultGraph) = (&into.graph, &q.graph_name) {
                    q.graph_name = oxrdf::GraphName::NamedNode(g.clone());
                }
                if expansion.is_limited() {
                    expansion.add(crate::jena_formats::nquads_len(&q))?;
                }
                insert(q)
            })?;
        }
        RdfSyntax::OwlFunctional => {
            // a functional-style document is read whole, as the loader reads it
            let mut bytes = Vec::new();
            let mut r = r;
            r.read_to_end(&mut bytes).map_err(crate::codec::io_error)?;
            let mut src = crate::io::Source::from_bytes(bytes, syntax, into.graph.clone());
            src.name = name.to_string();
            src.max_decompressed = expansion_limit;
            crate::io::parse_source_into(&src, &mut insert)?;
        }
    }
    for ids in held {
        if txn.insert(ids)? {
            stats.inserted += 1;
        }
    }
    Ok(())
}

/// A failed read of a `LOAD <http…>` body: the body's own words (a timeout, the size
/// ceiling, a broken connection) with the URL.
fn read_error(url: &str, e: Error) -> Error {
    match e {
        Error::Io(e) => Error::invalid(format!("LOAD {url}: {e}")),
        e => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_only_updates() {
        let o = QueryOptions::default();
        assert!(data_only("INSERT DATA { <urn:a> <urn:p> 1 }", &o));
        assert!(data_only(
            "PREFIX ex: <urn:> DELETE DATA { ex:a ex:p 1 } ; INSERT DATA { GRAPH ex:g { ex:a ex:p 2 } }",
            &o
        ));
        assert!(!data_only("DELETE WHERE { ?s ?p ?o }", &o));
        assert!(!data_only(
            "INSERT { <urn:a> <urn:p> ?o } WHERE { ?s <urn:q> ?o }",
            &o
        ));
        assert!(!data_only("LOAD <http://example.org/data.ttl>", &o));
        assert!(!data_only("CLEAR ALL", &o));
        assert!(!data_only("INSERT DATA { <urn:a> <urn:p> ", &o));
        assert!(!data_only("", &o));
    }

    #[test]
    fn staged_insert_data_shares_the_byte_cap_and_sizes_datatypes_before_copying() {
        use crate::store::staged::{MAX_STAGED_BYTES, PREPARED_FOR_TEST};
        let opts = QueryOptions::default();
        let store = Store::in_memory(Default::default());
        let mut parsed = parse_update(
            "INSERT DATA { <urn:a> <urn:p> 1 }; INSERT DATA { <urn:b> <urn:p> 2 };
             INSERT DATA { <urn:c> <urn:p> 3 }; INSERT DATA { <urn:d> <urn:p> 4 }",
            &opts,
        )
        .unwrap();
        // Keep the lexical value short. Only the datatype takes these operations
        // past the request's remaining cap, and the third exceeds the whole cap.
        for (op, len) in parsed.operations.iter_mut().zip([
            MAX_STAGED_BYTES / 2,
            MAX_STAGED_BYTES / 2,
            MAX_STAGED_BYTES + 1,
        ]) {
            let GraphUpdateOperation::InsertData { data } = op else {
                unreachable!()
            };
            let datatype = oxrdf::NamedNode::new_unchecked(format!("urn:{}", "x".repeat(len)));
            data[0].object = oxrdf::Literal::new_typed_literal("x", datatype).into();
        }
        let req = Request {
            opts: &opts,
            deadline: None,
            base: None,
            budget: RequestBudget::new(&opts.outbound),
            produced: Default::default(),
            grant: opts.query_grant(),
            aggregate_errors: store.aggregate_errors(),
        };
        PREPARED_FOR_TEST.with(|n| n.set(0));
        let batches = stage_insert_data(&store, &parsed, &req).unwrap();
        assert_eq!(
            batches.iter().map(Option::is_some).collect::<Vec<_>>(),
            [true, false, false, true]
        );
        assert_eq!(PREPARED_FOR_TEST.with(|n| n.get()), 2);
    }

    #[test]
    fn parsed_updates_classify_as_their_text_does() {
        let o = QueryOptions::default();
        for u in [
            "INSERT DATA { <urn:a> <urn:p> 1 }",
            "PREFIX ex: <urn:> DELETE DATA { ex:a ex:p 1 } ; INSERT DATA { ex:a ex:p 2 }",
            "DELETE WHERE { ?s ?p ?o }",
            "INSERT { <urn:a> <urn:p> ?o } WHERE { ?s <urn:q> ?o }",
            "LOAD <http://example.org/data.ttl>",
            "CLEAR ALL",
        ] {
            let parsed = ParsedUpdate::parse(u, &o).unwrap();
            assert_eq!(parsed.data_only(), data_only(u, &o), "{u}");
        }
        assert!(ParsedUpdate::parse("INSERT DATA { <urn:a> <urn:p> ", &o).is_err());
        // the request's prefixes and protocol dataset apply to the one parse
        let prefixed = QueryOptions {
            prefixes: vec![("ex".into(), "urn:".into())],
            ..Default::default()
        };
        assert!(ParsedUpdate::parse("INSERT DATA { ex:a ex:p 1 }", &o).is_err());
        assert!(
            ParsedUpdate::parse("INSERT DATA { ex:a ex:p 1 }", &prefixed)
                .unwrap()
                .data_only()
        );
        let using = QueryOptions {
            default_graph_uris: vec!["urn:g".into()],
            ..Default::default()
        };
        let e = ParsedUpdate::parse(
            "WITH <urn:g> DELETE { ?s ?p ?o } WHERE { ?s ?p ?o }",
            &using,
        );
        assert!(matches!(e, Err(Error::Invalid(_))), "{:?}", e.err());
    }

    /// One parse serves an attempt that finds the writer busy and the run after it, as the
    /// HTTP layer runs a small data update in place first and on the blocking pool after.
    #[test]
    fn a_parsed_update_runs_again_after_a_busy_writer() {
        let store = Store::in_memory(crate::store::StoreOptions::default());
        let opts = QueryOptions::default();
        let parsed = ParsedUpdate::parse(
            "INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }",
            &opts,
        )
        .unwrap();
        let mut now = opts.clone();
        now.write.no_wait = true;
        let held = store.write();
        let busy = update_parsed_as(&store, &parsed, &now, crate::commit::CommitKind::Update);
        assert!(matches!(busy, Err(Error::WriterBusy)), "{busy:?}");
        drop(held);
        let stats =
            update_parsed_as(&store, &parsed, &opts, crate::commit::CommitKind::Update).unwrap();
        assert_eq!(stats.inserted, 2);
        assert_eq!(stats.operations, 1);
        assert!(stats.timing.parse_ms >= 0.0);
        let n = crate::sparql::query(
            store.snapshot(),
            "SELECT * WHERE { ?s <urn:p> ?o }",
            &QueryOptions::default(),
        )
        .unwrap()
        .len();
        assert_eq!(n, 2);
    }
}

#[cfg(test)]
mod protocol_dataset_tests {
    use crate::sparql::{QueryOptions, query, update::update};
    use crate::store::{Store, StoreOptions};

    fn ask(s: &Store, q: &str) -> bool {
        query(s.snapshot(), q, &QueryOptions::default())
            .unwrap()
            .boolean
    }

    #[test]
    fn using_graph_uri_is_the_using_of_each_modify() {
        let s = Store::in_memory(StoreOptions::default());
        let data = "INSERT DATA { <urn:a> <urn:p> 1 . GRAPH <urn:g1> { <urn:b> <urn:p> 2 } \
                    GRAPH <urn:g2> { <urn:c> <urn:p> 3 } }";
        update(&s, data, &QueryOptions::default()).unwrap();
        let copy = "INSERT { GRAPH <urn:out> { ?s <urn:p> ?o } } WHERE { ?s <urn:p> ?o }";
        let opts = QueryOptions {
            default_graph_uris: vec!["urn:g1".into()],
            ..Default::default()
        };
        update(&s, copy, &opts).unwrap();
        assert!(ask(&s, "ASK { GRAPH <urn:out> { <urn:b> <urn:p> 2 } }"));
        assert!(!ask(&s, "ASK { GRAPH <urn:out> { <urn:a> <urn:p> 1 } }"));
        // only named graphs: the default graph is empty
        let named = QueryOptions {
            named_graph_uris: vec!["urn:g2".into()],
            ..Default::default()
        };
        let both = "INSERT { GRAPH <urn:out2> { ?s <urn:p> ?o } } \
                    WHERE { { ?s <urn:p> ?o } UNION { GRAPH ?g { ?s <urn:p> ?o } } }";
        let r = update(&s, both, &named).unwrap();
        assert_eq!(r.inserted, 1);
        assert!(ask(&s, "ASK { GRAPH <urn:out2> { <urn:c> <urn:p> 3 } }"));
        // USING or WITH of the request's own is an error
        let with = "WITH <urn:g1> DELETE { ?s ?p ?o } WHERE { ?s ?p ?o }";
        let e = update(&s, with, &opts);
        assert!(matches!(e, Err(crate::error::Error::Invalid(_))), "{e:?}");
        let using = "INSERT { <urn:x> <urn:y> <urn:z> } USING <urn:g2> WHERE {}";
        let e = update(&s, using, &opts);
        assert!(matches!(e, Err(crate::error::Error::Invalid(_))), "{e:?}");
    }
}

#[cfg(test)]
mod hoist_stream_differential_tests {
    use super::*;
    use crate::access::{
        Caller, GraphAccess, GraphRule, Graphs, Limits, Protection, Rule, TripleRules,
    };
    use crate::error::BudgetKind;
    use crate::sparql::extensions::{ExtensionRegistry, ScalarContext, ScalarDescriptor};
    use crate::sparql::pool::QueryPool;
    use crate::sparql::query;
    use crate::store::{Snapshot, StoreOptions};
    use oxrdf::{BlankNode, Literal};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    /// Reference eager UPDATE evaluator mirroring the pre-hoisting, pre-streaming
    /// implementation: materializes every WHERE clause into a `Table`, resolves/interns
    /// template constants per row, buffers all `dels` and `ins` vectors before applying
    /// `dels` then `ins`, and collects `Clear`/`Drop` keys via `scan_keys`.
    fn reference_update(store: &Store, u: &str, opts: &QueryOptions) -> Result<UpdateStats> {
        let t0 = Instant::now();
        let (parsed, depth) = crate::sparql::depth::checked_update(parse_update(u, opts)?)?;
        crate::sparql::depth::with_stack(depth, || {
            validate_geometry(&parsed)?;
            let mut stats = UpdateStats {
                operations: parsed.operations.len(),
                ..Default::default()
            };
            let req = Request {
                opts,
                deadline: opts.effective_deadline(t0)?,
                base: parsed.base_iri.clone(),
                budget: opts
                    .outbound_budget
                    .clone()
                    .unwrap_or_else(|| RequestBudget::new(&opts.outbound)),
                produced: Default::default(),
                grant: opts.query_grant(),
                aggregate_errors: opts
                    .aggregate_errors
                    .unwrap_or_else(|| store.aggregate_errors()),
            };
            if let Some(access) = opts.graphs.as_ref() {
                for op in &parsed.operations {
                    check_constant_graphs(access, op)?;
                }
            }
            let mut wopts = opts.write.clone();
            if wopts.graphs.is_none() {
                wopts.graphs = opts.graphs.clone();
            } else if let Some(access) = wopts.graphs.as_ref() {
                for op in &parsed.operations {
                    check_constant_graphs(access, op)?;
                }
            }
            if wopts.cancel.is_none() {
                wopts.cancel = opts.cancel.clone();
            }
            wopts.deadline = crate::sparql::earlier_deadline(wopts.deadline, req.deadline);
            let mut txn = store.try_write_with(crate::commit::CommitKind::Update, wopts)?;
            for op in &parsed.operations {
                req.check()?;
                reference_run_op(&mut txn, op, &req, &mut stats)?;
            }
            req.check()?;
            stats.rows_produced = req.produced.load(Ordering::Relaxed);
            stats.commit = Some(txn.commit()?);
            Ok(stats)
        })
    }

    fn reference_update_in(
        txn: &mut WriteTxn<'_>,
        u: &str,
        opts: &QueryOptions,
    ) -> Result<UpdateStats> {
        let t0 = Instant::now();
        let (parsed, depth) = crate::sparql::depth::checked_update(parse_update(u, opts)?)?;
        crate::sparql::depth::with_stack(depth, || {
            validate_geometry(&parsed)?;
            if let Some(access) = opts.graphs.as_ref() {
                for op in &parsed.operations {
                    check_constant_graphs(access, op)?;
                }
            }
            let mut stats = UpdateStats {
                operations: parsed.operations.len(),
                ..Default::default()
            };
            let req = Request {
                opts,
                deadline: opts.effective_deadline(t0)?,
                base: parsed.base_iri.clone(),
                budget: RequestBudget::new(&opts.outbound),
                produced: Default::default(),
                grant: opts.query_grant(),
                aggregate_errors: opts
                    .aggregate_errors
                    .unwrap_or_else(|| txn.aggregate_errors()),
            };
            for op in &parsed.operations {
                req.check()?;
                reference_run_op(txn, op, &req, &mut stats)?;
            }
            req.check()?;
            stats.rows_produced = req.produced.load(Ordering::Relaxed);
            Ok(stats)
        })
    }

    fn reference_run_op(
        txn: &mut WriteTxn<'_>,
        op: &GraphUpdateOperation,
        req: &Request<'_>,
        stats: &mut UpdateStats,
    ) -> Result<()> {
        match op {
            GraphUpdateOperation::InsertData { .. }
            | GraphUpdateOperation::DeleteData { .. }
            | GraphUpdateOperation::Load { .. }
            | GraphUpdateOperation::Create { .. } => run_op(txn, op, req, stats, false),
            GraphUpdateOperation::Clear { graph, .. }
            | GraphUpdateOperation::Drop { graph, .. } => {
                let view = txn.view();
                let graphs: Vec<Id> = match graph {
                    GraphTarget::DefaultGraph => vec![Id::DEFAULT_GRAPH],
                    GraphTarget::NamedNode(n) => view
                        .lookup_term(&Term::NamedNode(n.clone()))
                        .into_iter()
                        .collect(),
                    GraphTarget::NamedGraphs | GraphTarget::AllGraphs
                        if let Some(a) = req.opts.graphs.as_ref().filter(|a| !a.read.is_all()) =>
                    {
                        let mut v = a.visible_named(&view)?.to_vec();
                        if matches!(graph, GraphTarget::AllGraphs) && a.read.default_graph() {
                            v.push(Id::DEFAULT_GRAPH);
                        }
                        for g in &v {
                            a.check_write(&view, *g)?;
                        }
                        v
                    }
                    GraphTarget::NamedGraphs => view.graph_ids()?,
                    GraphTarget::AllGraphs => {
                        let mut v = view.graph_ids()?;
                        v.push(Id::DEFAULT_GRAPH);
                        v
                    }
                };
                let read = txn.read_view()?;
                for g in graphs {
                    req.check()?;
                    for k in read.scan_keys(Perm::Gspo, &[g.0])? {
                        if txn.delete(Perm::Gspo.to_quad(&k))? {
                            stats.deleted += 1;
                        }
                    }
                }
                Ok(())
            }
            GraphUpdateOperation::DeleteInsert {
                delete,
                insert,
                using,
                pattern,
            } => {
                let snap = txn.read_view()?;
                let mut ctx = req.ctx(snap);
                ctx.configure_extensions(pattern);
                if let Some(QueryDataset { default, named }) = using {
                    ctx.dataset.default = Some(
                        default
                            .iter()
                            .map(|n| ctx.intern_term(&Term::NamedNode(n.clone())))
                            .collect(),
                    );
                    ctx.dataset.named = named.as_ref().map(|n| {
                        n.iter()
                            .map(|n| ctx.intern_term(&Term::NamedNode(n.clone())))
                            .collect()
                    });
                }
                crate::sparql::restrict_ctx(&mut ctx, req.opts.graphs.as_ref())?;
                if let Some(r) = &req.opts.rdfs {
                    ctx.rdfs = Some(r.schema_in_ctx(&ctx)?);
                }
                let initial = crate::sparql::rdfs::initial_bindings(
                    &ctx,
                    pattern,
                    &req.opts.initial_bindings,
                );
                let pattern = crate::sparql::rdfs::apply(&ctx, pattern, &req.opts.initial_bindings);
                let mut planner = Planner::new(&ctx);
                for (name, term) in initial {
                    planner.bind_initial(name, term);
                }
                let node = planner.plan(&pattern, &ActiveGraph::Default, Vec::new())?;
                let ctx = ctx.into_shared();
                let plan_depth = crate::sparql::depth::check_plan(node.depth())?;
                let (input, _) = crate::sparql::depth::with_stack(plan_depth, || {
                    crate::sparql::cursor::collect_plan(&ctx, &node)
                })?;
                let table = &input.table;
                ctx.check()?;
                let access = req.opts.graphs.clone();
                let check = |g: Option<Id>| -> Result<()> {
                    match (&access, g) {
                        (Some(a), Some(g)) => check_graph_id(a, &ctx, g),
                        _ => Ok(()),
                    }
                };
                let bound_ids: Vec<(&str, Id)> = req
                    .opts
                    .initial_bindings
                    .iter()
                    .map(|(name, term)| (name.as_str(), ctx.intern_outside_term(term)))
                    .collect();
                let map = table.var_map(ctx.nvars());
                let get = |ctx: &Ctx, name: &str, i: usize| -> Option<Id> {
                    if let Some(c) = map.get(ctx.var(name) as usize).copied().flatten() {
                        let id = table.cols[c][i];
                        if !id.is_undef() {
                            return Some(id);
                        }
                    }
                    bound_ids
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map(|(_, id)| *id)
                };
                let mut minted = Minted::default();
                let minted_charge = ctx.charge(0)?;
                let mut ref_key_buf = Vec::new();
                let ref_key_charge = ctx.charge(0)?;
                let mut poll = Poll::new(req, &ctx);
                let mut dels = Vec::new();
                let mut ins = Vec::new();
                for i in 0..table.len() {
                    for q in delete {
                        if let GraphNamePattern::Variable(v) = &q.graph_name {
                            check(get(&ctx, v.as_str(), i))?;
                        }
                        let gt = |t: &GroundTermPattern| -> Result<Option<Id>> {
                            Ok(match t {
                                GroundTermPattern::Variable(v) => get(&ctx, v.as_str(), i),
                                GroundTermPattern::NamedNode(n) => {
                                    ctx.snap.lookup_term(&Term::NamedNode(n.clone()))
                                }
                                GroundTermPattern::Literal(l) => {
                                    ctx.snap.lookup_term(&Term::Literal(l.clone()))
                                }
                                GroundTermPattern::Triple(tp) => {
                                    let pat = ground_pattern_to_term_pattern(tp);
                                    let decode = ctx.charge(0)?;
                                    let mut decode_err = None;
                                    let term = crate::sparql::instantiate(
                                        &pat,
                                        &mut |v| {
                                            let id = get(&ctx, v, i)?;
                                            match ctx.term_checked_into(id, &decode) {
                                                Ok(t) => t,
                                                Err(err) => {
                                                    decode_err.get_or_insert(err);
                                                    None
                                                }
                                            }
                                        },
                                        &mut |_| Term::BlankNode(BlankNode::default()),
                                    );
                                    if let Some(err) = decode_err {
                                        return Err(err);
                                    }
                                    term.and_then(|t| ctx.snap.lookup_term(&t))
                                }
                            })
                        };
                        let s = gt(&q.subject)?;
                        let p = match &q.predicate {
                            NamedNodePattern::NamedNode(n) => {
                                ctx.snap.lookup_term(&Term::NamedNode(n.clone()))
                            }
                            NamedNodePattern::Variable(v) => get(&ctx, v.as_str(), i),
                        };
                        let o = gt(&q.object)?;
                        let g = match &q.graph_name {
                            GraphNamePattern::DefaultGraph => Some(Id::DEFAULT_GRAPH),
                            GraphNamePattern::NamedNode(n) => {
                                ctx.snap.lookup_term(&Term::NamedNode(n.clone()))
                            }
                            GraphNamePattern::Variable(v) => get(&ctx, v.as_str(), i),
                        };
                        if let (Some(s), Some(p), Some(o), Some(g)) = (s, p, o, g) {
                            dels.push([s, p, o, g]);
                        }
                    }
                    let mut bnodes: FxHashMap<String, Id> = FxHashMap::default();
                    let ref_bnode =
                        |txn: &mut WriteTxn<'_>, map: &mut FxHashMap<String, Id>, label: &str| {
                            if let Some(&id) = map.get(label) {
                                return id;
                            }
                            let id = txn.new_bnode();
                            map.insert(label.to_string(), id);
                            id
                        };
                    for q in insert {
                        if let GraphNamePattern::Variable(v) = &q.graph_name {
                            check(get(&ctx, v.as_str(), i))?;
                        }
                        let mut tp =
                            |txn: &mut WriteTxn<'_>, t: &TermPattern| -> Result<Option<Id>> {
                                Ok(match t {
                                    TermPattern::Variable(v) => match get(&ctx, v.as_str(), i) {
                                        Some(id) => to_store_id(
                                            txn,
                                            &mut minted,
                                            &minted_charge,
                                            &mut ref_key_buf,
                                            &ref_key_charge,
                                            &ctx,
                                            &mut poll,
                                            id,
                                        )?,
                                        None => None,
                                    },
                                    TermPattern::BlankNode(b) => {
                                        Some(ref_bnode(txn, &mut bnodes, b.as_str()))
                                    }
                                    TermPattern::NamedNode(n) => {
                                        Some(txn.intern(&Term::NamedNode(n.clone()))?)
                                    }
                                    TermPattern::Literal(l) => {
                                        let l = crate::sparql::cdt::relabel_literal(l, &mut |b| {
                                            crate::id::bnode_label(
                                                ref_bnode(txn, &mut bnodes, b).payload(),
                                            )
                                        })
                                        .unwrap_or_else(|| l.clone());
                                        Some(txn.intern(&Term::Literal(l))?)
                                    }
                                    t @ TermPattern::Triple(_) => {
                                        let mut bn = |b: &str| {
                                            let id = ref_bnode(txn, &mut bnodes, b);
                                            Term::BlankNode(crate::store::bnode_for(id))
                                        };
                                        let decode = ctx.charge(0)?;
                                        let mut decode_err = None;
                                        let term = crate::sparql::instantiate(
                                            t,
                                            &mut |v| {
                                                let id = get(&ctx, v, i)?;
                                                match ctx.term_checked_into(id, &decode) {
                                                    Ok(t) => t,
                                                    Err(err) => {
                                                        decode_err.get_or_insert(err);
                                                        None
                                                    }
                                                }
                                            },
                                            &mut bn,
                                        );
                                        if let Some(err) = decode_err {
                                            return Err(err);
                                        }
                                        match term {
                                            Some(term) => {
                                                let stored = minted.stored(
                                                    txn,
                                                    &ctx,
                                                    &minted_charge,
                                                    &mut poll,
                                                    &term,
                                                )?;
                                                Some(txn.intern(&stored.term)?)
                                            }
                                            None => None,
                                        }
                                    }
                                })
                            };
                        let s = tp(txn, &q.subject)?;
                        let o = tp(txn, &q.object)?;
                        let p = match &q.predicate {
                            NamedNodePattern::NamedNode(n) => {
                                Some(txn.intern(&Term::NamedNode(n.clone()))?)
                            }
                            NamedNodePattern::Variable(v) => match get(&ctx, v.as_str(), i) {
                                Some(id) => to_store_id(
                                    txn,
                                    &mut minted,
                                    &minted_charge,
                                    &mut ref_key_buf,
                                    &ref_key_charge,
                                    &ctx,
                                    &mut poll,
                                    id,
                                )?,
                                None => None,
                            },
                        };
                        let g = match &q.graph_name {
                            GraphNamePattern::DefaultGraph => Some(Id::DEFAULT_GRAPH),
                            GraphNamePattern::NamedNode(n) => {
                                Some(txn.intern(&Term::NamedNode(n.clone()))?)
                            }
                            GraphNamePattern::Variable(v) => match get(&ctx, v.as_str(), i) {
                                Some(id) => to_store_id(
                                    txn,
                                    &mut minted,
                                    &minted_charge,
                                    &mut ref_key_buf,
                                    &ref_key_charge,
                                    &ctx,
                                    &mut poll,
                                    id,
                                )?,
                                None => None,
                            },
                        };
                        let (Some(s), Some(p), Some(o), Some(g)) = (s, p, o, g) else {
                            continue;
                        };
                        if !matches!(ctx.kind(s), TermKind::Iri | TermKind::BNode)
                            || ctx.kind(p) != TermKind::Iri
                            || g != Id::DEFAULT_GRAPH && ctx.kind(g) != TermKind::Iri
                        {
                            continue;
                        }
                        ins.push([s, p, o, g]);
                    }
                }
                ctx.check()?;
                req.check()?;
                for q in dels {
                    if txn.delete(q)? {
                        stats.deleted += 1;
                    }
                }
                for q in ins {
                    if txn.insert(q)? {
                        stats.inserted += 1;
                    }
                }
                Ok(())
            }
        }
    }

    fn all_quads(snap: &Snapshot) -> BTreeSet<String> {
        let base: BTreeSet<String> = snap
            .scan_keys(Perm::Spo, &[])
            .unwrap()
            .into_iter()
            .map(|k| {
                snap.quad_to_terms(&Perm::Spo.to_quad(&k))
                    .unwrap()
                    .to_string()
            })
            .collect();
        // Verify all 7 index permutations stay mutually consistent.
        for perm in Perm::ALL {
            let perm_set: BTreeSet<String> = snap
                .scan_keys(perm, &[])
                .unwrap()
                .into_iter()
                .map(|k| snap.quad_to_terms(&perm.to_quad(&k)).unwrap().to_string())
                .collect();
            assert_eq!(perm_set, base, "permutation {perm:?} drifted from SPO");
        }
        base
    }

    fn seed_pair(seed: &str, store_opts: StoreOptions) -> (Store, Store) {
        let ref_store = Store::in_memory(store_opts.clone());
        let opt_store = Store::in_memory(store_opts);
        if !seed.is_empty() {
            update(&ref_store, seed, &QueryOptions::default()).unwrap();
            update(&opt_store, seed, &QueryOptions::default()).unwrap();
        }
        (ref_store, opt_store)
    }

    fn assert_differential(
        ref_store: &Store,
        opt_store: &Store,
        req: &str,
        opts: &QueryOptions,
        label: &str,
    ) {
        let r = reference_update(ref_store, req, opts);
        let o = update(opt_store, req, opts);
        match (r, o) {
            (Ok(rs), Ok(os)) => {
                assert_eq!(os.inserted, rs.inserted, "{label}: inserted count mismatch");
                assert_eq!(os.deleted, rs.deleted, "{label}: deleted count mismatch");
                assert_eq!(os.operations, rs.operations, "{label}: operations mismatch");
                let rc = rs.commit.as_ref().unwrap();
                let oc = os.commit.as_ref().unwrap();
                assert_eq!(oc.committed, rc.committed, "{label}: committed mismatch");
                assert_eq!(
                    oc.commit.inserted, rc.commit.inserted,
                    "{label}: net inserted mismatch"
                );
                assert_eq!(
                    oc.commit.deleted, rc.commit.deleted,
                    "{label}: net deleted mismatch"
                );
                assert_eq!(
                    all_quads(&opt_store.snapshot()),
                    all_quads(&ref_store.snapshot()),
                    "{label}: final dataset mismatch"
                );
            }
            (Err(re), Err(oe)) => {
                assert_eq!(
                    std::mem::discriminant(&oe),
                    std::mem::discriminant(&re),
                    "{label}: error variant mismatch (opt={oe:?}, ref={re:?})"
                );
                assert_eq!(
                    all_quads(&opt_store.snapshot()),
                    all_quads(&ref_store.snapshot()),
                    "{label}: store drifted after error"
                );
            }
            (r, o) => panic!("{label}: outcome mismatch (ref={r:?}, opt={o:?})"),
        }
    }

    fn check_disjoint_flag(store: &Store, req: &str, opts: &QueryOptions) -> bool {
        let parsed = parse_update(req, opts).unwrap();
        let GraphUpdateOperation::DeleteInsert { delete, insert, .. } = &parsed.operations[0]
        else {
            panic!("expected DeleteInsert");
        };
        let mut ctx = Ctx::new(store.snapshot());
        ctx.configure_extensions(&GraphPattern::Bgp { patterns: vec![] });
        let bound_ids: Vec<(&str, Id)> = opts
            .initial_bindings
            .iter()
            .map(|(n, t)| (n.as_str(), ctx.intern_outside_term(t)))
            .collect();
        let charge = ctx.charge(0).unwrap();
        let mut var_charge = ctx.var_charge().unwrap();
        let mut poll = Poll::ctx_only(&ctx);
        let has_init_bnode = opts
            .initial_bindings
            .iter()
            .any(|(_, t)| term_contains_bnode(t));
        compile_delete_insert(
            &ctx,
            delete,
            insert,
            &bound_ids,
            !has_init_bnode,
            &charge,
            &mut var_charge,
            &mut poll,
        )
        .unwrap()
        .stream_inserts
    }

    #[test]
    fn diff_multi_operation_and_bulk_threshold_precommit_visibility() {
        let mut seed = String::from("INSERT DATA { ");
        for i in 0..40 {
            seed.push_str(&format!("<urn:item:{i}> <urn:val> {i} . "));
        }
        seed.push('}');
        // Use a tiny bulk_threshold so operations insert far more quads than bulk_threshold.
        let store_opts = StoreOptions {
            bulk_threshold: 8,
            ..Default::default()
        };
        let (ref_store, opt_store) = seed_pair(&seed, store_opts.clone());

        // Single multi-operation UPDATE request where each op must see the previous op's
        // uncommitted inserts/deletes even well above `bulk_threshold`.
        let multi = "\
            INSERT { ?s <urn:copied> ?o . GRAPH <urn:g1> { ?s <urn:tag> \"v1\" } } \
            WHERE { ?s <urn:val> ?o } ; \
            DELETE { ?s <urn:copied> ?o } \
            INSERT { ?s <urn:promoted> ?o } \
            WHERE { ?s <urn:copied> ?o . FILTER(?o >= 15) } ; \
            DELETE { GRAPH <urn:g1> { ?s <urn:tag> \"v1\" } } \
            INSERT { GRAPH <urn:g2> { ?s <urn:tag> \"v2\" } } \
            WHERE { GRAPH <urn:g1> { ?s <urn:tag> \"v1\" } } ; \
            CLEAR GRAPH <urn:g1> ; \
            INSERT { <urn:summary> <urn:g2Count> ?c } \
            WHERE { SELECT (COUNT(*) AS ?c) WHERE { GRAPH <urn:g2> { ?s <urn:tag> \"v2\" } } }";
        assert_differential(
            &ref_store,
            &opt_store,
            multi,
            &QueryOptions::default(),
            "multi_op_above_bulk_threshold",
        );

        // Also verify pre-commit visibility across multiple `update_in` calls in one WriteTxn
        // above `bulk_threshold`, plus net-zero cancellation before commit.
        let (ref_s2, opt_s2) = seed_pair(&seed, store_opts);
        let mut ref_txn = ref_s2.write();
        let mut opt_txn = opt_s2.write();
        let op1 = "INSERT { ?s <urn:tmp> ?o } WHERE { ?s <urn:val> ?o }";
        let op2 = "DELETE { ?s <urn:tmp> ?o } WHERE { ?s <urn:tmp> ?o }";
        let r1 = reference_update_in(&mut ref_txn, op1, &QueryOptions::default()).unwrap();
        let o1 = update_in(&mut opt_txn, op1, &QueryOptions::default()).unwrap();
        assert_eq!((o1.inserted, o1.deleted), (r1.inserted, r1.deleted));
        assert_eq!(o1.inserted, 40);
        // Uncommitted view sees all 40 quads before op2 runs.
        assert_eq!(all_quads(&opt_txn.view()), all_quads(&ref_txn.view()));
        let r2 = reference_update_in(&mut ref_txn, op2, &QueryOptions::default()).unwrap();
        let o2 = update_in(&mut opt_txn, op2, &QueryOptions::default()).unwrap();
        assert_eq!((o2.inserted, o2.deleted), (r2.inserted, r2.deleted));
        assert_eq!(o2.deleted, 40);
        let rc = ref_txn.commit().unwrap();
        let oc = opt_txn.commit().unwrap();
        assert_eq!(oc.committed, rc.committed);
        assert!(!oc.committed, "insert + delete of same quads is net zero");
        assert_eq!(all_quads(&opt_s2.snapshot()), all_quads(&ref_s2.snapshot()));
    }

    #[test]
    fn diff_overlapping_delete_insert_preserves_delete_before_insert() {
        let mut seed = String::from("INSERT DATA { ");
        for i in 0..20 {
            seed.push_str(&format!("<urn:chain> <urn:val> {i} . "));
        }
        seed.push_str(
            "<urn:a> <urn:pair> 1 . <urn:b> <urn:pair> 2 . \
             <urn:n> <urn:num> 1 . \
             GRAPH <urn:ga> { <urn:x> <urn:p> 10 } \
             GRAPH <urn:gb> { <urn:x> <urn:p> 20 } \
             <urn:r1> <urn:reifies> <<( <urn:a> <urn:k> 1 )>> . \
             <urn:r2> <urn:reifies> <<( <urn:a> <urn:k> 2 )>> . }",
        );
        let (ref_store, opt_store) = seed_pair(&seed, StoreOptions::default());

        let cases = [
            (
                "chain_shift",
                "DELETE { ?s <urn:val> ?v } INSERT { ?s <urn:val> ?next } \
                 WHERE { ?s <urn:val> ?v . BIND(?v + 1 AS ?next) }",
            ),
            (
                "swap_values",
                "DELETE { ?a <urn:pair> ?va . ?b <urn:pair> ?vb } \
                 INSERT { ?a <urn:pair> ?vb . ?b <urn:pair> ?va } \
                 WHERE { <urn:a> <urn:pair> ?va . <urn:b> <urn:pair> ?vb . \
                         BIND(<urn:a> AS ?a) BIND(<urn:b> AS ?b) }",
            ),
            (
                "self_reinsert_net_zero",
                "DELETE { ?s <urn:val> ?v } INSERT { ?s <urn:val> ?v } \
                 WHERE { ?s <urn:val> ?v }",
            ),
            (
                "inline_literal_canonical_overlap",
                "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> \
                 DELETE { ?s <urn:num> 1 } \
                 INSERT { ?s <urn:num> \"1\"^^xsd:integer } \
                 WHERE { ?s <urn:num> ?v }",
            ),
            (
                "variable_graph_swap",
                "DELETE { GRAPH ?g1 { <urn:x> <urn:p> ?v } } \
                 INSERT { GRAPH ?g2 { <urn:x> <urn:p> ?v } } \
                 WHERE { \
                   VALUES (?g1 ?g2) { (<urn:ga> <urn:gb>) (<urn:gb> <urn:ga>) } \
                   GRAPH ?g1 { <urn:x> <urn:p> ?v } \
                 }",
            ),
            (
                "triple_term_overlap",
                "DELETE { ?r <urn:reifies> <<( <urn:a> <urn:k> ?v )>> } \
                 INSERT { ?r <urn:reifies> <<( <urn:a> <urn:k> ?next )>> } \
                 WHERE { ?r <urn:reifies> <<( <urn:a> <urn:k> ?v )>> . BIND(?v + 1 AS ?next) }",
            ),
        ];

        for (label, req) in cases {
            assert!(
                !check_disjoint_flag(&opt_store, req, &QueryOptions::default()),
                "{label} must be classified as potentially overlapping"
            );
            assert_differential(&ref_store, &opt_store, req, &QueryOptions::default(), label);
        }
    }

    #[test]
    fn diff_disjoint_delete_insert_streaming_matches_reference() {
        let seed = "INSERT DATA { \
            <urn:s1> <urn:old> \"draft\" . \
            <urn:s2> <urn:old> \"draft\" . \
            <urn:s3> <urn:old> \"final\" . \
            <urn:s1> <urn:status> \"draft\" . \
            <urn:s2> <urn:status> \"draft\" . \
            <urn:t1> <urn:ref> <<( <urn:s1> <urn:old> \"draft\" )>> . \
            GRAPH <urn:src> { <urn:g1> <urn:p> 1 . <urn:g2> <urn:p> 2 . } \
        }";
        let (ref_store, opt_store) = seed_pair(seed, StoreOptions::default());

        let cases = [
            (
                "distinct_constant_predicates_with_brand_new_pred",
                "DELETE { ?s <urn:old> ?o } INSERT { ?s <urn:brand_new_pred> ?o } \
                 WHERE { ?s <urn:old> ?o }",
            ),
            (
                "distinct_constant_literals",
                "DELETE { ?s <urn:status> \"draft\" } INSERT { ?s <urn:status> \"published\" } \
                 WHERE { ?s <urn:status> \"draft\" }",
            ),
            (
                "distinct_constant_graphs",
                "DELETE { GRAPH <urn:src> { ?s <urn:p> ?o } } \
                 INSERT { GRAPH <urn:dst> { ?s <urn:p> ?o } } \
                 WHERE { GRAPH <urn:src> { ?s <urn:p> ?o } }",
            ),
            (
                "default_vs_named_graph",
                "DELETE { ?s <urn:brand_new_pred> ?o } \
                 INSERT { GRAPH <urn:archive> { ?s <urn:brand_new_pred> ?o } } \
                 WHERE { ?s <urn:brand_new_pred> ?o }",
            ),
            (
                "distinct_ground_triple_terms",
                "DELETE { ?t <urn:ref> <<( <urn:s1> <urn:old> \"draft\" )>> } \
                 INSERT { ?t <urn:ref> <<( <urn:s1> <urn:new> \"published\" )>> } \
                 WHERE { ?t <urn:ref> ?x }",
            ),
            (
                "dead_delete_constant_with_live_insert",
                "DELETE { <urn:never_existed> <urn:p> ?o } \
                 INSERT { <urn:s1> <urn:still_inserted> ?o } \
                 WHERE { VALUES ?o { 1 2 3 } }",
            ),
        ];

        for (label, req) in cases {
            assert!(
                check_disjoint_flag(&opt_store, req, &QueryOptions::default()),
                "{label} must be classified as provably disjoint"
            );
            assert_differential(&ref_store, &opt_store, req, &QueryOptions::default(), label);
        }
    }

    #[test]
    fn diff_fresh_template_bnodes_and_duplicate_solutions() {
        let seed = "INSERT DATA { <urn:s1> <urn:v> 1 . <urn:s2> <urn:v> 2 . }";
        let (ref_store, opt_store) = seed_pair(seed, StoreOptions::default());

        // Duplicate solutions from UNION: each of the 4 solutions must mint its own fresh
        // pair of blank nodes (_:a != _:b), with _:a shared across regular quad, RDF 1.2
        // triple term, and cdt:List literal within each solution, and distinct across rows.
        let bnode_update = "\
            PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/> \
            INSERT { \
                _:a <urn:owner> ?s ; \
                    <urn:link> _:b ; \
                    <urn:quoted> <<( _:a <urn:val> ?v )>> ; \
                    <urn:list> \"[_:a, _:b]\"^^cdt:List . \
                _:b <urn:tag> ?v . \
            } \
            WHERE { \
                { ?s <urn:v> ?v } UNION { ?s <urn:v> ?v } \
            }";
        let rs = reference_update(&ref_store, bnode_update, &QueryOptions::default()).unwrap();
        let os = update(&opt_store, bnode_update, &QueryOptions::default()).unwrap();
        assert_eq!(os.inserted, rs.inserted);
        assert_eq!(os.inserted, 4 * 5); // 4 solutions * 5 quads each, all distinct bnodes!

        // Check structural invariants on both stores: 4 distinct _:a, 4 distinct _:b,
        // and within each solution _:a matches the subject inside the triple term and the
        // first element of cdt:List, while _:b matches the second element of cdt:List.
        let check_structure = |store: &Store| {
            let verify = "\
                PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/> \
                SELECT ?a ?b ?s ?v WHERE { \
                    ?a <urn:owner> ?s ; \
                       <urn:link> ?b ; \
                       <urn:quoted> <<( ?a <urn:val> ?v )>> ; \
                       <urn:list> ?l . \
                    ?b <urn:tag> ?v . \
                    FILTER(?a != ?b) \
                    FILTER(cdt:get(?l, 1) = ?a && cdt:get(?l, 2) = ?b) \
                }";
            let res = query(store.snapshot(), verify, &QueryOptions::default()).unwrap();
            assert_eq!(res.len(), 4);
            let mut distinct_a = BTreeSet::new();
            let mut distinct_b = BTreeSet::new();
            for row in res.rows().unwrap() {
                distinct_a.insert(row.values()[0].as_ref().unwrap().to_string());
                distinct_b.insert(row.values()[1].as_ref().unwrap().to_string());
            }
            assert_eq!(
                distinct_a.len(),
                4,
                "each duplicate solution needs fresh _:a"
            );
            assert_eq!(
                distinct_b.len(),
                4,
                "each duplicate solution needs fresh _:b"
            );
        };
        check_structure(&ref_store);
        check_structure(&opt_store);

        // WHERE-minted blank node (BNODE()) reused across quads and rows in one op.
        let minted_update = "\
            INSERT { ?m <urn:seen> ?s . ?m <urn:kind> \"minted\" } \
            WHERE { \
                { SELECT (BNODE() AS ?m) WHERE {} } \
                ?s <urn:v> ?v \
            }";
        let rs = reference_update(&ref_store, minted_update, &QueryOptions::default()).unwrap();
        let os = update(&opt_store, minted_update, &QueryOptions::default()).unwrap();
        assert_eq!(os.inserted, rs.inserted);
        assert_eq!(os.inserted, 3); // 1 kind + 2 seen on the single shared minted bnode!

        // Duplicate ground solutions + invalid RDF instantiations skipped.
        let (ref_g, opt_g) = seed_pair(seed, StoreOptions::default());
        let dup_and_invalid = "\
            INSERT { \
                <urn:dup> <urn:p> ?v . \
                ?bad_subj <urn:p> ?v . \
                <urn:dup> ?bad_pred ?v . \
                GRAPH ?bad_graph { <urn:dup> <urn:p> ?v } \
            } \
            WHERE { \
                { ?s <urn:v> ?v } UNION { ?s <urn:v> ?v } \
                BIND(\"lit\" AS ?bad_subj) \
                BIND(42 AS ?bad_pred) \
                BIND(\"not-a-graph\" AS ?bad_graph) \
            }";
        assert_differential(
            &ref_g,
            &opt_g,
            dup_and_invalid,
            &QueryOptions::default(),
            "dup_ground_and_invalid_rdf",
        );

        // Initial bindings (including local terms, OPTIONAL fallback, and blank-node
        // initial binding forcing conservative disjointness).
        let (ref_ib, opt_ib) = seed_pair(seed, StoreOptions::default());
        let mut opts = QueryOptions::default();
        opts.initial_bindings.push((
            "tag".into(),
            Term::Literal(Literal::new_simple_literal("fresh-initial-tag")),
        ));
        opts.initial_bindings.push((
            "opt".into(),
            Term::NamedNode(NamedNode::new_unchecked("urn:fallback-iri")),
        ));
        let init_req = "\
            INSERT { ?s <urn:initTag> ?tag . ?s <urn:optVal> ?opt } \
            WHERE { ?s <urn:v> ?v OPTIONAL { ?s <urn:missing> ?opt } }";
        assert_differential(&ref_ib, &opt_ib, init_req, &opts, "initial_bindings");

        let mut bnode_init_opts = QueryOptions::default();
        bnode_init_opts
            .initial_bindings
            .push(("b".into(), Term::BlankNode(BlankNode::new_unchecked("b0"))));
        assert!(
            !check_disjoint_flag(
                &opt_ib,
                "DELETE { ?b <urn:v> ?v } INSERT { _:fresh <urn:v> ?v } WHERE { ?s <urn:v> ?v }",
                &bnode_init_opts,
            ),
            "blank-node initial binding must disable bnode disjointness shortcut"
        );
    }

    #[test]
    fn hoisting_avoids_dvocab_pollution_on_zero_rows_and_deduplicates_consts() {
        let store = Store::in_memory(StoreOptions::default());
        let stats = update(
            &store,
            "INSERT { GRAPH <urn:never_g> { <urn:never_s> <urn:never_p> \"never_lit\" } } \
             WHERE { <urn:absent> <urn:q> ?x }",
            &QueryOptions::default(),
        )
        .unwrap();
        assert_eq!(stats.inserted, 0);
        let snap = store.snapshot();
        for term in [
            Term::NamedNode(NamedNode::new_unchecked("urn:never_g")),
            Term::NamedNode(NamedNode::new_unchecked("urn:never_s")),
            Term::NamedNode(NamedNode::new_unchecked("urn:never_p")),
            Term::Literal(Literal::new_simple_literal("never_lit")),
        ] {
            assert!(
                snap.lookup_term(&term).is_none(),
                "zero-row UPDATE must not intern {term} into dvocab"
            );
        }

        // Verify repeated constants across multiple template quads deduplicate into `consts`.
        let parsed = parse_update(
            "INSERT { \
                GRAPH <urn:g> { ?s <urn:p> \"same\" . ?s <urn:p> \"same\" . <urn:s0> <urn:p> \"other\" } \
             } WHERE { ?s <urn:q> ?o }",
            &QueryOptions::default(),
        )
        .unwrap();
        let GraphUpdateOperation::DeleteInsert { insert, .. } = &parsed.operations[0] else {
            panic!("expected DeleteInsert");
        };
        let ctx = Ctx::new(store.snapshot());
        let charge = ctx.charge(0).unwrap();
        let mut var_charge = ctx.var_charge().unwrap();
        let mut retained = 0u64;
        let mut poll = Poll::ctx_only(&ctx);
        let compiled = compile_insert_template(
            &ctx,
            insert,
            &[],
            &charge,
            &mut retained,
            &mut var_charge,
            &mut poll,
        )
        .unwrap();
        // Distinct constants: <urn:g>, <urn:p>, "same", <urn:s0>, "other" = 5.
        assert_eq!(compiled.consts.len(), 5);
        assert!(compiled.consts.iter().all(|c| c.txn_id.is_none()));
    }

    #[test]
    fn diff_acl_restricted_views_and_streaming_clear() {
        let mut seed = String::from(
            "INSERT DATA { \
            <urn:alice> <urn:name> \"Alice\" . \
            <urn:alice> <urn:secret> 999 . \
            GRAPH <urn:ro> { <urn:r1> <urn:p> 1 . <urn:r2> <urn:p> 2 . } \
            GRAPH <urn:rw> { <urn:w1> <urn:p> 10 . <urn:w2> <urn:secret> 55 . } \
            GRAPH <urn:hidden> { <urn:h1> <urn:p> 100 . } ",
        );
        for i in 0..4500 {
            seed.push_str(&format!(
                "GRAPH <urn:bulk_clear> {{ <urn:c:{i}> <urn:p> {i} . }} "
            ));
        }
        seed.push('}');
        let (ref_store, opt_store) = seed_pair(&seed, StoreOptions::default());

        let graph_acl = Arc::new(GraphAccess {
            read: Graphs::Only(GraphRule {
                default_graph: true,
                iris: vec!["urn:ro".into(), "urn:rw".into(), "urn:bulk_clear".into()],
                ..Default::default()
            }),
            write: Graphs::Only(GraphRule {
                default_graph: false,
                iris: vec!["urn:rw".into(), "urn:bulk_clear".into()],
                ..Default::default()
            }),
            triples: Some(Arc::new(TripleRules {
                rules: vec![Rule {
                    protection: Arc::new(Protection {
                        name: "secret".into(),
                        predicates: Some(vec!["urn:secret".into()]),
                        classes: None,
                        subclasses: false,
                        graphs: None,
                        pattern: None,
                        prefixes: BTreeMap::new(),
                        hide_inferences: false,
                    }),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: Caller {
                    user: Some("guest".into()),
                    ..Default::default()
                },
                limits: Limits::default(),
            })),
            views: Default::default(),
        });
        let acl_opts = QueryOptions {
            graphs: Some(graph_acl),
            ..Default::default()
        };

        // 1. Copy from read-only graph into writable graph: allowed and matches reference.
        assert_differential(
            &ref_store,
            &opt_store,
            "INSERT { GRAPH <urn:rw> { ?s <urn:copied> ?o } } \
             WHERE { GRAPH <urn:ro> { ?s <urn:p> ?o } }",
            &acl_opts,
            "acl_ro_to_rw_insert",
        );

        // 2. Variable graph refusal in DELETE even when constants are missing from snapshot.
        assert_differential(
            &ref_store,
            &opt_store,
            "DELETE { GRAPH ?g { <urn:absent_s> <urn:absent_p> <urn:absent_o> } } \
             WHERE { BIND(<urn:ro> AS ?g) }",
            &acl_opts,
            "acl_var_graph_dead_delete_refused",
        );

        // 3. Variable graph refusal in INSERT when targeting non-writable graph.
        assert_differential(
            &ref_store,
            &opt_store,
            "INSERT { GRAPH ?g { <urn:x> <urn:p> 1 } } WHERE { BIND(<urn:hidden> AS ?g) }",
            &acl_opts,
            "acl_var_graph_insert_refused",
        );

        // 4. Streaming CLEAR GRAPH on writable graph with protected triple: protected triple stays!
        assert_differential(
            &ref_store,
            &opt_store,
            "CLEAR GRAPH <urn:rw>",
            &acl_opts,
            "acl_streaming_clear_keeps_protected_triple",
        );
        assert!(
            query(
                opt_store.snapshot(),
                "ASK { GRAPH <urn:rw> { <urn:w2> <urn:secret> 55 } }",
                &QueryOptions::default(),
            )
            .unwrap()
            .boolean,
            "protected triple must survive streaming CLEAR"
        );

        // 5. Large streaming CLEAR GRAPH (> 4096 quads across blocks/delta).
        assert_differential(
            &ref_store,
            &opt_store,
            "CLEAR GRAPH <urn:bulk_clear>",
            &acl_opts,
            "acl_large_streaming_clear",
        );
    }

    #[test]
    fn tight_memory_budgets_stream_disjoint_and_bound_overlapping() {
        let store = Store::in_memory(StoreOptions::default());
        let mut seed = String::from("INSERT DATA { ");
        for i in 0..6_000 {
            seed.push_str(&format!("<urn:m:{i}> <urn:src> {i} . "));
        }
        seed.push('}');
        update(&store, &seed, &QueryOptions::default()).unwrap();

        // 128 KiB is smaller than buffering 6,000 [Id; 4] quads (192 KiB) or materializing
        // 6,000 wide rows eagerly, yet plenty for streaming batches.
        let tight = QueryOptions {
            max_memory_bytes: Some(128 * 1024),
            ..Default::default()
        };

        // 1. Streaming INSERT-only succeeds under 128 KiB.
        let s1 = update(
            &store,
            "INSERT { ?s <urn:copy> ?o } WHERE { ?s <urn:src> ?o }",
            &tight,
        )
        .unwrap();
        assert_eq!(s1.inserted, 6_000);
        assert!(
            s1.mem_peak_bytes <= 128 * 1024,
            "peak={}",
            s1.mem_peak_bytes
        );

        // 2. Streaming disjoint DELETE + INSERT succeeds under 128 KiB.
        let s2 = update(
            &store,
            "DELETE { ?s <urn:copy> ?o } INSERT { ?s <urn:moved> ?o } WHERE { ?s <urn:copy> ?o }",
            &tight,
        )
        .unwrap();
        assert_eq!((s2.deleted, s2.inserted), (6_000, 6_000));
        assert!(
            s2.mem_peak_bytes <= 128 * 1024,
            "peak={}",
            s2.mem_peak_bytes
        );

        // 3. Streaming DELETE-only succeeds under 128 KiB.
        let s3 = update(
            &store,
            "DELETE { ?s <urn:moved> ?o } WHERE { ?s <urn:moved> ?o }",
            &tight,
        )
        .unwrap();
        assert_eq!(s3.deleted, 6_000);
        assert!(
            s3.mem_peak_bytes <= 128 * 1024,
            "peak={}",
            s3.mem_peak_bytes
        );

        // 4. Overlapping DELETE + INSERT must buffer pending inserts under `ctx` memory
        //    admission, so 6,000 quads (> 192 KiB) fails cleanly under 128 KiB and commits
        //    nothing.
        let head_before = store.head_commit();
        let err = update(
            &store,
            "DELETE { ?s <urn:src> ?o } INSERT { ?s <urn:src> ?next } \
             WHERE { ?s <urn:src> ?o . BIND(?o + 1 AS ?next) }",
            &tight,
        );
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "expected Memory budget refusal for overlapping pending inserts, got {err:?}"
        );
        assert_eq!(store.head_commit(), head_before);

        // 5. Same overlapping update succeeds with sufficient budget and matches reference.
        let roomy = QueryOptions {
            max_memory_bytes: Some(2 * 1024 * 1024),
            ..Default::default()
        };
        let (ref_store, opt_store) = seed_pair(&seed, StoreOptions::default());
        assert_differential(
            &ref_store,
            &opt_store,
            "DELETE { ?s <urn:src> ?o } INSERT { ?s <urn:src> ?next } \
             WHERE { ?s <urn:src> ?o . BIND(?o + 1 AS ?next) }",
            &roomy,
            "overlapping_roomy_budget",
        );
    }

    #[test]
    fn cancellation_and_deadline_polling_leave_store_unchanged() {
        let store = Store::in_memory(StoreOptions::default());
        let mut seed = String::from("INSERT DATA { ");
        for i in 0..5_000 {
            seed.push_str(&format!("<urn:k:{i}> <urn:p> {i} . "));
        }
        seed.push('}');
        update(&store, &seed, &QueryOptions::default()).unwrap();
        let head = store.head_commit();

        // 1. Pre-cancelled flag on streaming DELETE/INSERT and streaming CLEAR ALL.
        let cancelled = Arc::new(AtomicBool::new(true));
        let cancel_opts = QueryOptions {
            cancel: Some(cancelled),
            ..Default::default()
        };
        for req in [
            "INSERT { ?s <urn:q> ?o } WHERE { ?s <urn:p> ?o }",
            "DELETE { ?s <urn:p> ?o } INSERT { ?s <urn:q> ?o } WHERE { ?s <urn:p> ?o }",
            "CLEAR ALL",
        ] {
            assert!(
                matches!(update(&store, req, &cancel_opts), Err(Error::Cancelled)),
                "{req}: expected Cancelled"
            );
            assert_eq!(store.head_commit(), head);
        }

        // 2. Expired deadline leaves store unchanged.
        let expired = QueryOptions {
            deadline: Some(Instant::now() - Duration::from_secs(1)),
            ..Default::default()
        };
        assert!(matches!(
            update(
                &store,
                "DELETE { ?s <urn:p> ?o } WHERE { ?s <urn:p> ?o }",
                &expired,
            ),
            Err(Error::Timeout)
        ));
        assert_eq!(store.head_commit(), head);

        // 3. Mid-stream cancellation triggered by a scalar extension after 25 rows on
        //    streaming INSERT, disjoint DELETE/INSERT, and overlapping DELETE/INSERT.
        for req in [
            "INSERT { ?s <urn:out> ?v } WHERE { ?s <urn:p> ?o . BIND(<urn:test:cancelAfter>(?o) AS ?v) }",
            "DELETE { ?s <urn:p> ?o } INSERT { ?s <urn:out> ?v } WHERE { ?s <urn:p> ?o . BIND(<urn:test:cancelAfter>(?o) AS ?v) }",
            "DELETE { ?s <urn:p> ?o } INSERT { ?s <urn:p> ?v } WHERE { ?s <urn:p> ?o . BIND(<urn:test:cancelAfter>(?o) AS ?v) }",
        ] {
            let flag = Arc::new(AtomicBool::new(false));
            let calls = Arc::new(AtomicUsize::new(0));
            let flag_cb = flag.clone();
            let calls_cb = calls.clone();
            let mut reg = ExtensionRegistry::builder();
            reg.register_scalar(
                ScalarDescriptor::new(
                    "urn:test:cancelAfter",
                    1..=1,
                    move |_ctx: &ScalarContext<'_>, args: &[Term]| {
                        if calls_cb.fetch_add(1, Ordering::SeqCst) >= 25 {
                            flag_cb.store(true, Ordering::SeqCst);
                        }
                        Ok(args[0].clone())
                    },
                )
                .unwrap(),
            )
            .unwrap();
            let mid_opts = QueryOptions {
                cancel: Some(flag),
                extensions: Some(reg.build()),
                ..Default::default()
            };
            assert!(
                matches!(update(&store, req, &mid_opts), Err(Error::Cancelled)),
                "{req}: expected mid-stream Cancelled"
            );
            assert_eq!(store.head_commit(), head, "{req}: partial commit leaked");
        }
    }

    /// Finding 1 (P1): A caller-owned `WriteTxn` (`update_in`) that has already staged
    /// mutations from an earlier batch must be aborted on a late `Rows` or `ServerMemory`
    /// refusal so `commit()` cannot publish a partial prefix, while subsequent writers
    /// remain healthy.
    #[test]
    fn update_in_aborts_caller_txn_after_late_rows_and_server_memory_refusals() {
        let store = Store::in_memory(StoreOptions::default());
        let mut seed = String::from("INSERT DATA { ");
        for i in 0..6_000 {
            seed.push_str(&format!("<urn:r:{i}> <urn:p> {i} . "));
        }
        seed.push('}');
        update(&store, &seed, &QueryOptions::default()).unwrap();
        let before = all_quads(&store.snapshot());
        let head = store.head_commit();

        // 1. Late `BudgetKind::Rows` refusal after batch 0 (4096 rows) already applied:
        //    both immediate streaming INSERT and overlapping DELETE+INSERT whose deletes
        //    already ran in batch 0.
        let rows_opts = QueryOptions {
            max_rows: Some(5_000),
            ..Default::default()
        };
        for (label, req) in [
            (
                "immediate_insert_rows",
                "INSERT { ?s <urn:copied> ?o } WHERE { ?s <urn:p> ?o }",
            ),
            (
                "overlapping_delete_insert_rows",
                "DELETE { ?s <urn:p> ?o } INSERT { ?s <urn:p> ?next } \
                 WHERE { ?s <urn:p> ?o . BIND(?o + 1 AS ?next) }",
            ),
        ] {
            let mut txn = store.write();
            let err = update_in(&mut txn, req, &rows_opts);
            assert!(
                matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
                "{label}: expected Rows refusal, got {err:?}"
            );
            // Attempting to commit the partially mutated transaction must fail and
            // publish nothing.
            let commit_err = txn.commit();
            assert!(
                matches!(commit_err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
                "{label}: commit after partial failure must refuse with Rows, got {commit_err:?}"
            );
            assert_eq!(store.head_commit(), head, "{label}: head changed");
            assert_eq!(
                all_quads(&store.snapshot()),
                before,
                "{label}: store changed"
            );
        }

        // 2. Late `BudgetKind::ServerMemory` refusal after batch 0 already applied:
        //    (a) immediate streaming INSERT: first UNION branch streams 6,000 inserts into
        //        `txn`, second branch runs a blocking ORDER BY cross-product past pool cap;
        //    (b) overlapping DELETE+INSERT: batch 0 deletes 4,096 quads into `txn`, batch 1
        //        `pending_ins` growth exceeds the tight pool cap.
        let pool_immediate = QueryPool::new(512 * 1024);
        let immediate_pool_opts = QueryOptions {
            pool: Some(pool_immediate.clone()),
            ..Default::default()
        };
        {
            let mut txn = store.write();
            let req = "\
                INSERT { ?s <urn:streamed> ?o } \
                WHERE { \
                    { ?s <urn:p> ?o } \
                    UNION \
                    { SELECT ?s ?o WHERE { ?s <urn:p> ?o . ?s2 <urn:p> ?o2 } ORDER BY ?o ?o2 } \
                }";
            let err = update_in(&mut txn, req, &immediate_pool_opts);
            assert!(
                matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                "immediate_insert_pool: expected ServerMemory refusal, got {err:?}"
            );
            let commit_err = txn.commit();
            assert!(
                matches!(commit_err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                "immediate_insert_pool: commit must refuse with ServerMemory, got {commit_err:?}"
            );
            assert_eq!(store.head_commit(), head);
            assert_eq!(all_quads(&store.snapshot()), before);
        }
        drop(immediate_pool_opts);
        assert_eq!(pool_immediate.granted(), 0);

        let pool_overlap = QueryPool::new(192 * 1024);
        let overlap_pool_opts = QueryOptions {
            pool: Some(pool_overlap.clone()),
            ..Default::default()
        };
        {
            let mut txn = store.write();
            let req = "\
                DELETE { ?s <urn:p> ?o } INSERT { ?s <urn:p> ?next } \
                WHERE { ?s <urn:p> ?o . BIND(?o + 1 AS ?next) }";
            let err = update_in(&mut txn, req, &overlap_pool_opts);
            assert!(
                matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                "overlap_pool: expected ServerMemory refusal, got {err:?}"
            );
            let commit_err = txn.commit();
            assert!(
                matches!(commit_err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                "overlap_pool: commit must refuse with ServerMemory, got {commit_err:?}"
            );
            assert_eq!(store.head_commit(), head);
            assert_eq!(all_quads(&store.snapshot()), before);
        }
        drop(overlap_pool_opts);
        assert_eq!(pool_overlap.granted(), 0);

        // 3. Abort stays local to the failed WriteTxn: a fresh writer commits cleanly.
        update(
            &store,
            "INSERT DATA { <urn:after> <urn:ok> true }",
            &QueryOptions::default(),
        )
        .unwrap();
        assert!(
            query(
                store.snapshot(),
                "ASK { <urn:after> <urn:ok> true }",
                &QueryOptions::default(),
            )
            .unwrap()
            .boolean
        );
    }

    /// Finding 2 (P2): Standalone UPDATE refusals and pre-commit cancellation roll back
    /// delta vocabulary entries and blank-node allocations while holding the writer lock.
    #[test]
    fn standalone_update_refusal_rolls_back_dvocab_and_bnodes() {
        let store = Store::in_memory(StoreOptions::default());
        let mut seed = String::from("INSERT DATA { ");
        for i in 0..6_000 {
            seed.push_str(&format!("<urn:v:{i}> <urn:p> {i} . "));
        }
        seed.push('}');
        update(&store, &seed, &QueryOptions::default()).unwrap();

        let dvocab_before = store.snapshot().generation.dvocab.len();
        let expected_bnode = {
            let mut probe = store.write();
            let id = probe.new_bnode();
            probe.discard_terms().unwrap();
            id
        };

        // 1. Standalone refusal on batch 1 (max_rows = 5,000) after batch 0 already
        //    interned brand-new constants and allocated 4,096 fresh template blank nodes.
        let req = "INSERT { _:fresh <urn:leaked_pred> \"leaked_literal\" ; <urn:ref> ?s } \
                   WHERE { ?s <urn:p> ?o }";
        let err = update(
            &store,
            req,
            &QueryOptions {
                max_rows: Some(5_000),
                ..Default::default()
            },
        );
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
            "expected Rows refusal, got {err:?}"
        );
        assert_eq!(
            store.snapshot().generation.dvocab.len(),
            dvocab_before,
            "dvocab length must roll back after failed standalone update"
        );
        {
            let mut fresh = store.write();
            assert!(
                fresh
                    .lookup_term(&Term::NamedNode(NamedNode::new_unchecked(
                        "urn:leaked_pred"
                    )))
                    .is_none(),
                "fresh writer must not see rolled-back predicate"
            );
            assert!(
                fresh
                    .lookup_term(&Term::Literal(Literal::new_simple_literal(
                        "leaked_literal"
                    )))
                    .is_none(),
                "fresh writer must not see rolled-back literal"
            );
            assert_eq!(
                fresh.new_bnode(),
                expected_bnode,
                "blank-node counter must roll back after failed standalone update"
            );
            fresh.discard_terms().unwrap();
        }

        // 2. Standalone mid-stream cancellation after batch 0 (row 5,000) also rolls back
        //    both dvocab and next_bnode cleanly.
        let flag = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let flag_cb = flag.clone();
        let calls_cb = calls.clone();
        let mut reg = ExtensionRegistry::builder();
        reg.register_scalar(
            ScalarDescriptor::new(
                "urn:test:cancelLate",
                1..=1,
                move |_ctx: &ScalarContext<'_>, args: &[Term]| {
                    if calls_cb.fetch_add(1, Ordering::SeqCst) >= 5_000 {
                        flag_cb.store(true, Ordering::SeqCst);
                    }
                    Ok(args[0].clone())
                },
            )
            .unwrap(),
        )
        .unwrap();
        let err = update(
            &store,
            "INSERT { _:b <urn:cancel_pred> \"cancel_lit\" ; <urn:val> ?v } \
             WHERE { ?s <urn:p> ?o . BIND(<urn:test:cancelLate>(?o) AS ?v) }",
            &QueryOptions {
                cancel: Some(flag),
                extensions: Some(reg.build()),
                ..Default::default()
            },
        );
        assert!(matches!(err, Err(Error::Cancelled)), "got {err:?}");
        assert_eq!(
            store.snapshot().generation.dvocab.len(),
            dvocab_before,
            "dvocab length must roll back after mid-stream cancellation"
        );
        {
            let mut fresh = store.write();
            assert!(
                fresh
                    .lookup_term(&Term::NamedNode(NamedNode::new_unchecked(
                        "urn:cancel_pred"
                    )))
                    .is_none()
            );
            assert_eq!(fresh.new_bnode(), expected_bnode);
            fresh.discard_terms().unwrap();
        }
    }

    /// Finding 3 (P2): Large template + trivial WHERE is pre-admitted under both request
    /// `max_memory_bytes` and `QueryPool` caps (releasing all pool credit on refusal),
    /// while a zero-row WHERE defers compilation and allocates nothing.
    #[test]
    fn large_template_trivial_where_admitted_under_request_and_pool_caps() {
        let store = Store::in_memory(StoreOptions::default());
        let mut tmpl = String::from("INSERT { ");
        for i in 0..4_000 {
            tmpl.push_str(&format!(
                "<urn:large:s:{i}> <urn:large:p:{i}> \"large-literal-{i}\" . "
            ));
        }
        tmpl.push('}');

        let trivial_where = format!("{tmpl} WHERE {{}}");
        let empty_where = format!("{tmpl} WHERE {{ <urn:absent> <urn:q> ?x }}");

        // 1. Tight per-request memory cap refuses compiled template cleanly.
        let req_cap = QueryOptions {
            max_memory_bytes: Some(64 * 1024),
            ..Default::default()
        };
        let err = update(&store, &trivial_where, &req_cap);
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "expected Memory refusal for large template, got {err:?}"
        );
        assert!(store.snapshot().is_empty());

        // 2. Tight QueryPool cap refuses with ServerMemory and releases all pool credit.
        let pool = QueryPool::new(64 * 1024);
        let pool_cap = QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let err = update(&store, &trivial_where, &pool_cap);
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
            "expected ServerMemory refusal for large template, got {err:?}"
        );
        assert!(store.snapshot().is_empty());
        drop(pool_cap);
        assert_eq!(
            pool.granted(),
            0,
            "pool credit must be fully released after template admission refusal"
        );

        // 3. Zero-row WHERE defers template compilation and succeeds under both caps.
        let stats = update(&store, &empty_where, &req_cap).unwrap();
        assert_eq!(stats.inserted, 0);
        let pool2 = QueryPool::new(64 * 1024);
        let pool_cap2 = QueryOptions {
            pool: Some(pool2.clone()),
            ..Default::default()
        };
        let stats = update(&store, &empty_where, &pool_cap2).unwrap();
        assert_eq!(stats.inserted, 0);
        drop(pool_cap2);
        assert_eq!(pool2.granted(), 0);
    }

    /// Finding 4 (P2): `Minted` blank-node map growth is pre-admitted BEFORE resizing or
    /// allocating stored blank nodes inside a single term (e.g., a composite literal with
    /// many distinct minted blank nodes) and releases pool credit cleanly on refusal.
    #[test]
    fn minted_bnode_map_growth_pre_admitted_in_single_term_and_releases_pool() {
        let store = Store::in_memory(StoreOptions::default());

        // Construct one `cdt:List` term containing 500 distinct query-local minted blank
        // nodes (`LOCAL_BNODE_BIT` set).
        let mut lex = String::from("[");
        for i in 0..500u64 {
            if i > 0 {
                lex.push_str(", ");
            }
            lex.push_str("_:");
            lex.push_str(&crate::id::bnode_label(Id::LOCAL_BNODE_BIT | i));
        }
        lex.push(']');
        let big_list = Term::Literal(Literal::new_typed_literal(
            lex,
            NamedNode::new_unchecked(crate::sparql::cdt::LIST),
        ));

        // 1. Direct unit test under tight `mem_limit`: must fail BEFORE resizing `Minted`
        //    for all 500 entries and BEFORE allocating 500 stored blank nodes.
        {
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = 2048;
            let charge = ctx.charge(0).unwrap();
            let mut poll = Poll::ctx_only(&ctx);
            let mut minted = Minted::default();
            let mut txn = store.write();
            let start_bnode = txn.new_bnode().payload();
            txn.discard_terms().unwrap();
            let res = minted.stored(&mut txn, &ctx, &charge, &mut poll, &big_list);
            assert!(
                matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                "expected Memory refusal inside Minted::stored, got {:?}",
                res.err()
            );
            assert!(
                minted.0.len() < 100,
                "Minted must refuse before growing to all 500 nodes, got {}",
                minted.0.len()
            );
            let allocated = txn.new_bnode().payload() - start_bnode;
            assert!(
                allocated <= minted.0.len() as u64 + 1,
                "must not allocate stored bnodes past refused resize (allocated={allocated}, map={})",
                minted.0.len()
            );
            txn.discard_terms().unwrap();
        }

        // 1b. Give `ctx` enough room for CDT parse scratch + initial `Minted` table, but not
        //     enough for `Minted` to rehash to all 500 entries — specifically verifies
        //     `Minted::id` pre-admits map growth mid-CDT and stops allocating stored bnodes.
        {
            let cdt_scratch_only = {
                let probe_ctx = Ctx::new(store.snapshot());
                let probe_poll = Poll::ctx_only(&probe_ctx);
                let _ = crate::sparql::cdt::visit_bnodes_admitted(
                    &probe_ctx,
                    match &big_list {
                        Term::Literal(l) => l,
                        _ => unreachable!(),
                    },
                    &mut || probe_poll.tick(),
                    &mut |_| Ok(()),
                )
                .unwrap();
                probe_ctx.mem_peak()
            };
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = cdt_scratch_only.saturating_add(2048);
            let charge = ctx.charge(0).unwrap();
            let mut poll = Poll::ctx_only(&ctx);
            let mut minted = Minted::default();
            let mut txn = store.write();
            let start_bnode = txn.new_bnode().payload();
            txn.discard_terms().unwrap();
            let res = minted.stored(&mut txn, &ctx, &charge, &mut poll, &big_list);
            assert!(
                matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                "expected Memory refusal on Minted rehash inside CDT, got {:?}",
                res.err()
            );
            assert!(
                !minted.0.is_empty() && minted.0.len() < 100,
                "expected Minted to insert initial entries then refuse rehash, got {}",
                minted.0.len()
            );
            let allocated = txn.new_bnode().payload() - start_bnode;
            assert!(
                allocated <= minted.0.len() as u64 + 1,
                "must not allocate stored bnodes past refused resize (allocated={allocated}, map={})",
                minted.0.len()
            );
            txn.discard_terms().unwrap();
        }

        // 2. Direct unit test under tight `QueryPool`: fails with ServerMemory and
        //    releases all pool credit on exit.
        let pool = QueryPool::new(2048);
        {
            let mut ctx = Ctx::new(store.snapshot());
            ctx.set_grant(Some(Arc::new(pool.empty_grant())));
            let charge = ctx.charge(0).unwrap();
            let mut poll = Poll::ctx_only(&ctx);
            let mut minted = Minted::default();
            let mut txn = store.write();
            let res = minted.stored(&mut txn, &ctx, &charge, &mut poll, &big_list);
            assert!(
                matches!(res, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                "expected ServerMemory refusal inside Minted::stored, got {:?}",
                res.err()
            );
            txn.discard_terms().unwrap();
        }
        assert_eq!(pool.granted(), 0, "pool credit must be released on exit");

        // 3. End-to-end UPDATE with a single cdt:List literal naming 1,000 distinct
        //    blank nodes under a tight pool cap refuses cleanly and releases pool credit.
        let mut raw_list = String::from("[");
        for i in 0..1_000 {
            if i > 0 {
                raw_list.push_str(", ");
            }
            raw_list.push_str(&format!("_:m{i}"));
        }
        raw_list.push(']');
        let req = format!(
            "PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/> \
             INSERT {{ <urn:s> <urn:list> ?l }} \
             WHERE {{ BIND(\"{raw_list}\"^^cdt:List AS ?l) }}"
        );
        let e2e_pool = QueryPool::new(64 * 1024);
        let e2e_opts = QueryOptions {
            pool: Some(e2e_pool.clone()),
            ..Default::default()
        };
        let err = update(&store, &req, &e2e_opts);
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
            "expected ServerMemory refusal on wide minted cdt:List, got {err:?}"
        );
        assert!(store.snapshot().is_empty());
        drop(e2e_opts);
        assert_eq!(e2e_pool.granted(), 0);
    }

    /// Finding 5 (P2): Cancellation is polled during template compilation, `delete × insert`
    /// overlap pair analysis, wide single-row quad application, and after a full batch has
    /// reached the mutation sink.
    #[test]
    fn cancellation_polls_wide_single_row_template_overlap_and_post_batch() {
        let store = Store::in_memory(StoreOptions::default());
        // Seed `<urn:dp>` so delete quads are live (`cannot_emit == false`) and the
        // `delete × insert` overlap loop actually visits inner `(dq, iq)` pairs.
        update(
            &store,
            "INSERT DATA { <urn:seed> <urn:dp> 1 }",
            &QueryOptions::default(),
        )
        .unwrap();
        let dvocab_seed = store.snapshot().generation.dvocab.len();

        // 1. Cancellation polled inside `compile_delete_insert` and `templates_are_disjoint`
        //    on a wide 1,500 × 1,500 template (2.25M live pairs).
        let mut wide_del = String::from("DELETE { ");
        let mut wide_ins = String::from("INSERT { ");
        for i in 0..1_500 {
            wide_del.push_str(&format!("?s <urn:dp> {i} . "));
            wide_ins.push_str(&format!("<urn:i:{i}> <urn:ip> ?x . "));
        }
        wide_del.push('}');
        wide_ins.push('}');
        let wide_req =
            format!("{wide_del} {wide_ins} WHERE {{ VALUES (?s ?x) {{ (<urn:seed> 1) }} }}");
        let parsed = parse_update(&wide_req, &QueryOptions::default()).unwrap();
        let GraphUpdateOperation::DeleteInsert { delete, insert, .. } = &parsed.operations[0]
        else {
            panic!("expected DeleteInsert");
        };
        {
            let ctx = Ctx::new(store.snapshot());
            let charge = ctx.charge(0).unwrap();
            let mut var_charge = ctx.var_charge().unwrap();
            let mut poll = Poll::ctx_only(&ctx);
            let mut retained = 0u64;
            let compiled_del = compile_delete_template(
                &ctx,
                delete,
                &[],
                &charge,
                &mut retained,
                &mut var_charge,
                &mut poll,
            )
            .unwrap();
            let compiled_ins = compile_insert_template(
                &ctx,
                insert,
                &[],
                &charge,
                &mut retained,
                &mut var_charge,
                &mut poll,
            )
            .unwrap();
            // Arm cancellation inside the live `delete × insert` pair loop (at tick 500)
            // and verify it trips on the next 1024-step boundary instead of scanning 2.25M pairs.
            let steps_before = poll.steps.get();
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = Some((500, ctx.cancel.clone())));
            let res = templates_are_disjoint(&ctx, &compiled_del, &compiled_ins, true, &mut poll);
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "expected Cancelled during delete x insert overlap scan, got {res:?}"
            );
            assert!(
                poll.steps.get() - steps_before <= 2048,
                "overlap check must stop within bounded poll steps, ran {}",
                poll.steps.get() - steps_before
            );
        }

        // 2. Wide single-row INSERT template (3,000 quads over `WHERE {}` = 1 row):
        //    trigger cancellation mid-compilation (~500 ticks) AND mid-single-row quad
        //    application (~3,500 ticks, after compilation finishes and quads have already
        //    started writing into `txn`).
        let mut wide_single_row = String::from("INSERT { ");
        for i in 0..3_000 {
            wide_single_row.push_str(&format!("<urn:w:{i}> <urn:wp> {i} . "));
        }
        wide_single_row.push_str("} WHERE {}");
        for (label, cancel_at_tick) in [
            ("mid_compilation", 500usize),
            ("mid_single_row_quad_application", 3_500usize),
        ] {
            let flag = Arc::new(AtomicBool::new(false));
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = Some((cancel_at_tick, flag.clone())));
            let res = update(
                &store,
                &wide_single_row,
                &QueryOptions {
                    cancel: Some(flag),
                    ..Default::default()
                },
            );
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "{label}: expected Cancelled, got {res:?}"
            );
            assert_eq!(
                store.snapshot().len(),
                1,
                "{label}: standalone update must publish nothing"
            );
            assert_eq!(
                store.snapshot().generation.dvocab.len(),
                dvocab_seed,
                "{label}: dvocab must roll back"
            );
        }
        // Also verify mid-single-row quad cancellation inside `update_in` aborts `txn`.
        {
            let flag = Arc::new(AtomicBool::new(false));
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = Some((3_500, flag.clone())));
            let mut txn = store.write();
            let res = update_in(
                &mut txn,
                &wide_single_row,
                &QueryOptions {
                    cancel: Some(flag),
                    ..Default::default()
                },
            );
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
            assert!(matches!(res, Err(Error::Cancelled)), "got {res:?}");
            assert!(
                matches!(txn.commit(), Err(Error::Cancelled)),
                "commit after mid-single-row cancellation must fail with Cancelled"
            );
            assert_eq!(store.snapshot().len(), 1);
        }

        // 3. Cancellation AFTER a full 4,096-row batch has already reached the mutation
        //    sink (`update_in` aborts the transaction so `commit()` rejects it too).
        let mut seed = String::from("INSERT DATA { ");
        for i in 0..6_000 {
            seed.push_str(&format!("<urn:cb:{i}> <urn:p> {i} . "));
        }
        seed.push('}');
        update(&store, &seed, &QueryOptions::default()).unwrap();
        let head = store.head_commit();

        let flag2 = Arc::new(AtomicBool::new(false));
        let calls2 = Arc::new(AtomicUsize::new(0));
        let flag2_cb = flag2.clone();
        let calls2_cb = calls2.clone();
        let mut reg2 = ExtensionRegistry::builder();
        reg2.register_scalar(
            ScalarDescriptor::new(
                "urn:test:cancelPostBatch",
                1..=1,
                move |_ctx: &ScalarContext<'_>, args: &[Term]| {
                    if calls2_cb.fetch_add(1, Ordering::SeqCst) >= 5_000 {
                        flag2_cb.store(true, Ordering::SeqCst);
                    }
                    Ok(args[0].clone())
                },
            )
            .unwrap(),
        )
        .unwrap();
        let mut txn = store.write();
        let res = update_in(
            &mut txn,
            "INSERT { ?s <urn:out> ?v } WHERE { ?s <urn:p> ?o . BIND(<urn:test:cancelPostBatch>(?o) AS ?v) }",
            &QueryOptions {
                cancel: Some(flag2),
                extensions: Some(reg2.build()),
                ..Default::default()
            },
        );
        assert!(matches!(res, Err(Error::Cancelled)), "got {res:?}");
        assert!(
            matches!(txn.commit(), Err(Error::Cancelled)),
            "commit after post-batch cancellation must fail with Cancelled"
        );
        assert_eq!(store.head_commit(), head);
    }

    /// Round 2 Finding 1 (P1): Aborting a failed `update_in` latches ONLY the passed
    /// `WriteTxn`'s own owner and never aborts a concurrent writer on `main` or a sibling
    /// branch sharing the same dataset UUID on the same thread.
    #[test]
    fn sibling_branch_late_rows_refusal_does_not_abort_main_writer() {
        let dir = tempfile::tempdir().unwrap();
        let main = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let mut seed = String::from("INSERT DATA { ");
        for i in 0..6_000 {
            seed.push_str(&format!("<urn:s:{i}> <urn:p> {i} . "));
        }
        seed.push('}');
        update(&main, &seed, &QueryOptions::default()).unwrap();

        main.create_branch("sibling", &Default::default()).unwrap();
        let sibling = main.branch("sibling").unwrap();
        assert_eq!(
            main.snapshot().dataset_id,
            sibling.snapshot().dataset_id,
            "main and sibling branch must share the same dataset UUID"
        );
        let sib_head = sibling.head_commit();

        // Hold both `main_txn` and `sib_txn` open simultaneously on this thread.
        let mut main_txn = main.write();
        update_in(
            &mut main_txn,
            "INSERT DATA { <urn:main_only> <urn:status> \"kept\" }",
            &QueryOptions::default(),
        )
        .unwrap();

        let mut sib_txn = sibling.write();
        let err = update_in(
            &mut sib_txn,
            "INSERT { ?s <urn:sib_out> ?o } WHERE { ?s <urn:p> ?o }",
            &QueryOptions {
                max_rows: Some(5_000),
                ..Default::default()
            },
        );
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
            "expected Rows refusal on sibling branch, got {err:?}"
        );
        let sib_commit = sib_txn.commit();
        assert!(
            matches!(sib_commit, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
            "sibling commit after partial failure must refuse with Rows, got {sib_commit:?}"
        );
        assert_eq!(sibling.head_commit(), sib_head);

        // `main_txn` must remain completely unharmed and commit cleanly.
        main_txn.commit().unwrap();
        assert!(
            query(
                main.snapshot(),
                "ASK { <urn:main_only> <urn:status> \"kept\" }",
                &QueryOptions::default(),
            )
            .unwrap()
            .boolean
        );

        // Round 3 Finding 1 (P1): Even when the sibling WHERE pattern references a
        // registered extension (e.g., in an untaken `IF` arm, setting `ctx.calls_extensions`),
        // an ordinary WHERE `Rows` refusal must NOT fan out via `ctx.fail_extension` to
        // `main_txn`!
        let mut reg = ExtensionRegistry::builder();
        reg.register_scalar(
            ScalarDescriptor::new(
                "urn:test:untakenExt",
                1..=1,
                move |_ctx: &ScalarContext<'_>, args: &[Term]| Ok(args[0].clone()),
            )
            .unwrap(),
        )
        .unwrap();
        let ext_opts = QueryOptions {
            max_rows: Some(5_000),
            extensions: Some(reg.build()),
            ..Default::default()
        };

        let mut main_txn2 = main.write();
        update_in(
            &mut main_txn2,
            "INSERT DATA { <urn:main_only> <urn:status> \"kept_with_ext\" }",
            &QueryOptions::default(),
        )
        .unwrap();

        let mut sib_txn2 = sibling.write();
        let err = update_in(
            &mut sib_txn2,
            "INSERT { ?s <urn:sib_ext_out> ?v } \
             WHERE { ?s <urn:p> ?o . BIND(IF(false, <urn:test:untakenExt>(?o), ?o) AS ?v) }",
            &ext_opts,
        );
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
            "expected Rows refusal on sibling branch with untaken extension, got {err:?}"
        );
        let sib_commit2 = sib_txn2.commit();
        assert!(
            matches!(sib_commit2, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
            "sibling commit must refuse with Rows, got {sib_commit2:?}"
        );
        assert_eq!(sibling.head_commit(), sib_head);

        main_txn2.commit().unwrap();
        assert!(
            query(
                main.snapshot(),
                "ASK { <urn:main_only> <urn:status> \"kept_with_ext\" }",
                &QueryOptions::default(),
            )
            .unwrap()
            .boolean
        );

        // Round 4 Finding 1 (P1): An ordinary resource refusal (`max_rows = 1`) inside
        // `WHERE` `EXISTS` with an untaken extension arm must NOT fan out via
        // `Expr::Exists`'s error path to abort a concurrent `main` writer!
        let exists_ext_opts = QueryOptions {
            max_rows: Some(1),
            extensions: ext_opts.extensions.clone(),
            ..Default::default()
        };
        let mut main_txn3 = main.write();
        update_in(
            &mut main_txn3,
            "INSERT DATA { <urn:main_only> <urn:status> \"kept_with_exists_ext\" }",
            &QueryOptions::default(),
        )
        .unwrap();

        let mut sib_txn3 = sibling.write();
        let err = update_in(
            &mut sib_txn3,
            "INSERT DATA { <urn:sib_prior> <urn:p> 1 } ; \
             INSERT { ?s <urn:sib_exists_out> 1 } \
             WHERE { \
                 VALUES ?s { <urn:s:0> } \
                 FILTER(IF(false, <urn:test:untakenExt>(?s), EXISTS { VALUES ?inner { 1 2 } })) \
             }",
            &exists_ext_opts,
        );
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
            "expected Rows refusal inside WHERE EXISTS, got {err:?}"
        );
        let sib_commit3 = sib_txn3.commit();
        assert!(
            matches!(sib_commit3, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
            "sibling commit after prior INSERT DATA + EXISTS refusal must fail with Rows, got {sib_commit3:?}"
        );
        assert_eq!(sibling.head_commit(), sib_head);

        main_txn3.commit().unwrap();
        assert!(
            query(
                main.snapshot(),
                "ASK { <urn:main_only> <urn:status> \"kept_with_exists_ext\" }",
                &QueryOptions::default(),
            )
            .unwrap()
            .boolean
        );
    }

    /// Round 5 Finding 1 (P1): `COALESCE(EXISTS { SERVICE ... }, true)` with
    /// `allow_service = true` and `forbid_service = true` must preserve `Error::NotPermitted`
    /// in the query context (without broadcasting to sibling writers) so `COALESCE` cannot
    /// swallow the refusal and allow the UPDATE to commit.
    #[test]
    fn coalesce_exists_service_not_permitted_fails_update_without_committing_or_aborting_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let main = Store::open(dir.path(), StoreOptions::default()).unwrap();
        main.create_branch("sibling", &Default::default()).unwrap();
        let sibling = main.branch("sibling").unwrap();
        let sib_head = sibling.head_commit();

        let mut reg = ExtensionRegistry::builder();
        reg.register_scalar(
            ScalarDescriptor::new(
                "urn:test:untakenExt",
                1..=1,
                move |_ctx: &ScalarContext<'_>, args: &[Term]| Ok(args[0].clone()),
            )
            .unwrap(),
        )
        .unwrap();
        let ext_forbid_opts = QueryOptions {
            allow_service: true,
            forbid_service: true,
            extensions: Some(reg.build()),
            ..Default::default()
        };

        // Hold both `main_txn` and `sib_txn` open simultaneously on this thread.
        let mut main_txn = main.write();
        update_in(
            &mut main_txn,
            "INSERT DATA { <urn:main_only> <urn:status> \"kept_after_not_permitted\" }",
            &QueryOptions::default(),
        )
        .unwrap();

        let mut sib_txn = sibling.write();
        let err = update_in(
            &mut sib_txn,
            "INSERT DATA { <urn:sib_prior> <urn:p> 1 } ; \
             INSERT { <urn:should_not_commit> <urn:p> 1 } \
             WHERE { \
                 VALUES ?s { <urn:x> } \
                 FILTER(IF(false, <urn:test:untakenExt>(?s), COALESCE(EXISTS { SERVICE <https://example.org/sparql> { ?a ?p ?b } }, true))) \
             }",
            &ext_forbid_opts,
        );
        assert!(
            matches!(err, Err(Error::NotPermitted(_))),
            "expected NotPermitted from COALESCE(EXISTS {{ SERVICE ... }}, true), got {err:?}"
        );
        let sib_commit = sib_txn.commit();
        assert!(
            sib_commit.is_err(),
            "sibling commit after NotPermitted must fail, got {sib_commit:?}"
        );
        assert_eq!(sibling.head_commit(), sib_head);
        assert!(sibling.snapshot().is_empty());

        // `main_txn` must remain unharmed and commit cleanly.
        main_txn.commit().unwrap();
        assert!(
            query(
                main.snapshot(),
                "ASK { <urn:main_only> <urn:status> \"kept_after_not_permitted\" }",
                &QueryOptions::default(),
            )
            .unwrap()
            .boolean
        );

        // Also verify standalone UPDATE without any registered extension.
        let plain_forbid = QueryOptions {
            allow_service: true,
            forbid_service: true,
            ..Default::default()
        };
        let err = update(
            &sibling,
            "INSERT { <urn:should_not_commit2> <urn:p> 1 } \
             WHERE { VALUES ?s { <urn:x> } FILTER(COALESCE(EXISTS { SERVICE <https://example.org/sparql> { ?a ?p ?b } }, true)) }",
            &plain_forbid,
        );
        assert!(
            matches!(err, Err(Error::NotPermitted(_))),
            "expected NotPermitted without extensions too, got {err:?}"
        );
        assert!(sibling.snapshot().is_empty());
    }

    /// Round 5 Finding 2 (P1): An operator-side Memory refusal in `propertyext::run`
    /// BEFORE dispatching the callback must stay local to this query/transaction and must
    /// never abort a concurrent sibling writer sharing the same dataset UUID.
    #[test]
    fn propertyext_run_memory_refusal_before_dispatch_does_not_abort_sibling() {
        use crate::sparql::extensions::{
            ArgumentShape, PropertyContext, PropertyDescriptor, PropertyFunction, PropertyInput,
            PropertyPosition, PropertyRow, PropertyStream, ScalarError,
        };

        struct SingleRowStream {
            emitted: bool,
        }
        impl PropertyStream for SingleRowStream {
            fn next(
                &mut self,
                _ctx: &PropertyContext<'_>,
            ) -> std::result::Result<Option<PropertyRow>, ScalarError> {
                if self.emitted {
                    return Ok(None);
                }
                self.emitted = true;
                Ok(Some(PropertyRow {
                    subject: vec![None],
                    object: vec![Some(Term::Literal(Literal::from(1i64)))],
                }))
            }
        }

        struct FillMemProp {
            retain_bytes: u64,
            opens: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl PropertyFunction for FillMemProp {
            fn open<'q>(
                &self,
                ctx: PropertyContext<'q>,
                _input: PropertyInput,
            ) -> std::result::Result<Box<dyn PropertyStream + 'q>, ScalarError> {
                self.opens.fetch_add(1, Ordering::SeqCst);
                ctx.retain(self.retain_bytes)?;
                Ok(Box::new(SingleRowStream { emitted: false }))
            }
        }

        struct CountingProp {
            opens: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl PropertyFunction for CountingProp {
            fn open<'q>(
                &self,
                _ctx: PropertyContext<'q>,
                _input: PropertyInput,
            ) -> std::result::Result<Box<dyn PropertyStream + 'q>, ScalarError> {
                self.opens.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(SingleRowStream { emitted: false }))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let main = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let big_input = "a".repeat(16_000);
        update(
            &main,
            &format!("INSERT DATA {{ <urn:seed> <urn:big> \"{big_input}\" }}"),
            &QueryOptions::default(),
        )
        .unwrap();
        main.create_branch("sibling", &Default::default()).unwrap();
        let sibling = main.branch("sibling").unwrap();
        let sib_head = sibling.head_commit();

        let fill_opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mem_opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut reg = ExtensionRegistry::builder();
        reg.register_property(
            PropertyDescriptor::new(
                "urn:test:fillMem",
                ArgumentShape::Term,
                ArgumentShape::Term,
                vec![],
                vec![PropertyPosition::Object(0)],
                FillMemProp {
                    retain_bytes: 4_000,
                    opens: fill_opens.clone(),
                },
            )
            .unwrap(),
        )
        .unwrap();
        reg.register_property(
            PropertyDescriptor::new(
                "urn:test:memProp",
                ArgumentShape::Term,
                ArgumentShape::Term,
                vec![PropertyPosition::Subject(0)],
                vec![PropertyPosition::Object(0)],
                CountingProp {
                    opens: mem_opens.clone(),
                },
            )
            .unwrap(),
        )
        .unwrap();
        let opts = QueryOptions {
            max_memory_bytes: Some(16_384),
            extensions: Some(reg.build()),
            ..Default::default()
        };

        // Hold both `main_txn` and `sib_txn` open simultaneously on this thread.
        let mut main_txn = main.write();
        update_in(
            &mut main_txn,
            "INSERT DATA { <urn:main_only> <urn:status> \"kept_after_prop_mem\" }",
            &QueryOptions::default(),
        )
        .unwrap();

        let mut sib_txn = sibling.write();
        // `fillMem` retains 4,000 B inside a 16 KiB budget; `<urn:seed> <urn:big> ?big`
        // binds only the 8-byte term ID; entering `EXISTS` plans `memProp` and enters
        // `propertyext::run`, which hits a Memory refusal admitting the 16 KiB input
        // BEFORE invoking `memProp::open`.
        let req = "INSERT DATA { <urn:sib_prior> <urn:p> 1 } ; \
             INSERT { <urn:sib_out> <urn:p> ?x } \
             WHERE { \
                 <urn:s> <urn:test:fillMem> ?x . \
                 <urn:seed> <urn:big> ?big . \
                 FILTER EXISTS { ?big <urn:test:memProp> ?y } \
             }";
        let err = update_in(&mut sib_txn, req, &opts);
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "expected Memory refusal in propertyext::run, got {err:?}"
        );
        assert_eq!(
            fill_opens.load(Ordering::SeqCst),
            1,
            "outer fillMem property must have run"
        );
        assert_eq!(
            mem_opens.load(Ordering::SeqCst),
            0,
            "memProp callback must never be invoked before table admission succeeds"
        );
        let sib_commit = sib_txn.commit();
        assert!(
            matches!(sib_commit, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "sibling commit must refuse with Memory, got {sib_commit:?}"
        );
        assert_eq!(sibling.head_commit(), sib_head);

        main_txn.commit().unwrap();
        assert!(
            query(
                main.snapshot(),
                "ASK { <urn:main_only> <urn:status> \"kept_after_prop_mem\" }",
                &QueryOptions::default(),
            )
            .unwrap()
            .boolean
        );
    }

    /// Round 6 Finding 1 (P1): A >1 MiB literal bound to a required property argument
    /// inside `COALESCE(EXISTS { ... }, true)` must fail the UPDATE (cannot be swallowed
    /// by `COALESCE`) while keeping the latch query-local so concurrent sibling writers
    /// sharing the dataset UUID still commit cleanly.
    #[test]
    fn coalesce_exists_oversized_property_input_fails_without_aborting_sibling() {
        use crate::sparql::extensions::{
            ArgumentShape, PropertyContext, PropertyDescriptor, PropertyFunction, PropertyInput,
            PropertyPosition, PropertyRow, PropertyStream, ScalarError,
        };

        struct CountingProp {
            opens: Arc<std::sync::atomic::AtomicUsize>,
        }
        impl PropertyFunction for CountingProp {
            fn open<'q>(
                &self,
                _ctx: PropertyContext<'q>,
                _input: PropertyInput,
            ) -> std::result::Result<Box<dyn PropertyStream + 'q>, ScalarError> {
                self.opens.fetch_add(1, Ordering::SeqCst);
                struct Empty;
                impl PropertyStream for Empty {
                    fn next(
                        &mut self,
                        _ctx: &PropertyContext<'_>,
                    ) -> std::result::Result<Option<PropertyRow>, ScalarError> {
                        Ok(None)
                    }
                }
                Ok(Box::new(Empty))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let main = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let huge = "x".repeat(1_200_000);
        update(
            &main,
            &format!("INSERT DATA {{ <urn:seed> <urn:huge> \"{huge}\" }}"),
            &QueryOptions::default(),
        )
        .unwrap();
        main.create_branch("sibling", &Default::default()).unwrap();
        let sibling = main.branch("sibling").unwrap();
        let sib_head = sibling.head_commit();

        let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut reg = ExtensionRegistry::builder();
        reg.register_property(
            PropertyDescriptor::new(
                "urn:test:reqProp",
                ArgumentShape::Term,
                ArgumentShape::Term,
                vec![PropertyPosition::Subject(0)],
                vec![PropertyPosition::Object(0)],
                CountingProp {
                    opens: opens.clone(),
                },
            )
            .unwrap(),
        )
        .unwrap();
        let opts = QueryOptions {
            extensions: Some(reg.build()),
            ..Default::default()
        };

        let mut main_txn = main.write();
        update_in(
            &mut main_txn,
            "INSERT DATA { <urn:main_only> <urn:status> \"kept_after_oversized_input\" }",
            &QueryOptions::default(),
        )
        .unwrap();

        let mut sib_txn = sibling.write();
        let err = update_in(
            &mut sib_txn,
            "INSERT DATA { <urn:sib_prior> <urn:p> 1 } ; \
             INSERT { <urn:should_not_commit> <urn:p> 1 } \
             WHERE { \
                 <urn:seed> <urn:huge> ?big . \
                 FILTER(COALESCE(EXISTS { ?big <urn:test:reqProp> ?y }, true)) \
             }",
            &opts,
        );
        assert!(
            err.is_err(),
            "oversized property input inside COALESCE(EXISTS {{ ... }}, true) must fail, got {err:?}"
        );
        assert!(
            err.as_ref().unwrap_err().to_string().contains("ceiling"),
            "expected batch byte ceiling refusal, got {err:?}"
        );
        assert_eq!(
            opens.load(Ordering::SeqCst),
            0,
            "property callback must not be invoked for oversized input"
        );
        assert!(
            sib_txn.commit().is_err(),
            "sibling commit after prior INSERT DATA + oversized input refusal must fail"
        );
        assert_eq!(sibling.head_commit(), sib_head);

        // Concurrent `main_txn` sharing the dataset UUID must still commit cleanly.
        main_txn.commit().unwrap();
        assert!(
            query(
                main.snapshot(),
                "ASK { <urn:main_only> <urn:status> \"kept_after_oversized_input\" }",
                &QueryOptions::default(),
            )
            .unwrap()
            .boolean
        );
    }

    /// Round 5 Finding 3 (P2): Scoping the substituted-EXISTS property-planning hook to
    /// `Planner` (not a thread-local) ensures a synchronous callback running inside per-row
    /// `EXISTS` can execute and handle a malformed registered-property query on another
    /// dataset without poisoning the outer callback/query via `extension_ancestors`.
    #[test]
    fn nested_query_property_planning_error_inside_exists_callback_does_not_poison_outer() {
        use crate::sparql::extensions::{
            ArgumentShape, PropertyContext, PropertyDescriptor, PropertyFunction, PropertyInput,
            PropertyPosition, PropertyRow, PropertyStream, ScalarError,
        };

        struct EmptyProp;
        impl PropertyFunction for EmptyProp {
            fn open<'q>(
                &self,
                _ctx: PropertyContext<'q>,
                _input: PropertyInput,
            ) -> std::result::Result<Box<dyn PropertyStream + 'q>, ScalarError> {
                struct Done;
                impl PropertyStream for Done {
                    fn next(
                        &mut self,
                        _ctx: &PropertyContext<'_>,
                    ) -> std::result::Result<Option<PropertyRow>, ScalarError> {
                        Ok(None)
                    }
                }
                Ok(Box::new(Done))
            }
        }

        let store_a = Store::in_memory(StoreOptions::default());
        let store_b = Arc::new(Store::in_memory(StoreOptions::default()));

        let mut reg_b = ExtensionRegistry::builder();
        reg_b
            .register_property(
                PropertyDescriptor::new(
                    "urn:test:reqProp",
                    ArgumentShape::Term,
                    ArgumentShape::Term,
                    vec![PropertyPosition::Subject(0)],
                    vec![PropertyPosition::Object(0)],
                    EmptyProp,
                )
                .unwrap(),
            )
            .unwrap();
        reg_b
            .register_property(
                PropertyDescriptor::new(
                    "urn:test:listProp",
                    ArgumentShape::List(2..=2),
                    ArgumentShape::Term,
                    vec![],
                    vec![PropertyPosition::Object(0)],
                    EmptyProp,
                )
                .unwrap(),
            )
            .unwrap();
        let opts_b = QueryOptions {
            extensions: Some(reg_b.build()),
            ..Default::default()
        };

        let store_b_cb = store_b.clone();
        let opts_b_cb = opts_b.clone();
        let handled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let handled_cb = handled.clone();
        let mut reg_a = ExtensionRegistry::builder();
        reg_a
            .register_scalar(
                ScalarDescriptor::new(
                    "urn:test:outerScalar",
                    1..=1,
                    move |_ctx: &ScalarContext<'_>, _args: &[Term]| {
                        // Top-level nested queries on independent dataset B with malformed
                        // registered-property arguments; both errors are caught and handled.
                        let missing_err = query(
                            store_b_cb.snapshot(),
                            "SELECT ?out { ?missing <urn:test:reqProp> ?out }",
                            &opts_b_cb,
                        );
                        assert!(missing_err.is_err());
                        let list_err = query(
                            store_b_cb.snapshot(),
                            "SELECT ?out { (1) <urn:test:listProp> ?out }",
                            &opts_b_cb,
                        );
                        assert!(list_err.is_err());
                        // Also a nested EXISTS missing-input property error on dataset B:
                        // query-local latching must not poison dataset A's outer callback.
                        let nested_exists_err = query(
                            store_b_cb.snapshot(),
                            "SELECT ?x { VALUES ?x { 1 } FILTER EXISTS { ?missing <urn:test:reqProp> ?out } }",
                            &opts_b_cb,
                        );
                        assert!(nested_exists_err.is_err());
                        handled_cb.fetch_add(1, Ordering::SeqCst);
                        Ok(Term::Literal(Literal::from(true)))
                    },
                )
                .unwrap(),
            )
            .unwrap();
        let opts_a = QueryOptions {
            extensions: Some(reg_a.build()),
            ..Default::default()
        };

        let stats = update(
            &store_a,
            "INSERT { ?s <urn:ok> 1 } \
             WHERE { VALUES ?s { <urn:a> } FILTER EXISTS { FILTER(<urn:test:outerScalar>(?s)) } }",
            &opts_a,
        )
        .unwrap();
        assert_eq!(stats.inserted, 1);
        assert_eq!(handled.load(Ordering::SeqCst), 1);
        assert!(
            query(
                store_a.snapshot(),
                "ASK { <urn:a> <urn:ok> 1 }",
                &QueryOptions::default(),
            )
            .unwrap()
            .boolean
        );
    }

    /// Round 2 Finding 2 (P2): A no-op operation followed by a WHERE refusal leaves an
    /// open caller `WriteTxn` committable (preserving prior caller mutations), while any
    /// request that actually mutates quads, vocabulary, blank nodes, or deferred checks
    /// aborts the caller transaction on failure.
    #[test]
    fn update_in_noop_before_refusal_preserves_caller_txn_while_real_mutation_aborts() {
        let store = Store::in_memory(StoreOptions::default());
        let mut seed = String::from("INSERT DATA { <urn:prior> <urn:p> 1 . ");
        for i in 0..6_000 {
            seed.push_str(&format!("<urn:n:{i}> <urn:p> {i} . "));
        }
        seed.push('}');
        update(&store, &seed, &QueryOptions::default()).unwrap();

        let rows_opts = QueryOptions {
            max_rows: Some(5_000),
            ..Default::default()
        };

        // 1. No-op DELETE DATA + streaming INSERT of only already-present quads using
        //    already-interned terms, then batch 1 hits Rows refusal -> zero state changed
        //    by the failed request, so caller's earlier staged insert commits cleanly.
        {
            let mut txn = store.write();
            update_in(
                &mut txn,
                "INSERT DATA { <urn:caller1> <urn:keep> 1 }",
                &QueryOptions::default(),
            )
            .unwrap();
            let err = update_in(
                &mut txn,
                "DELETE DATA { <urn:absent> <urn:missing> 999 } ; \
                 INSERT { ?s <urn:p> ?o } WHERE { ?s <urn:p> ?o }",
                &rows_opts,
            );
            assert!(
                matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
                "expected Rows refusal, got {err:?}"
            );
            txn.commit().unwrap();
            assert!(
                query(
                    store.snapshot(),
                    "ASK { <urn:caller1> <urn:keep> 1 }",
                    &QueryOptions::default(),
                )
                .unwrap()
                .boolean
            );
        }

        // 2. No-op INSERT DATA of an already-present quad (terms already in store) +
        //    blocking WHERE Rows refusal -> caller's earlier staged insert commits cleanly.
        {
            let mut txn = store.write();
            update_in(
                &mut txn,
                "INSERT DATA { <urn:caller2> <urn:keep> 2 }",
                &QueryOptions::default(),
            )
            .unwrap();
            let err = update_in(
                &mut txn,
                "INSERT DATA { <urn:prior> <urn:p> 1 } ; \
                 INSERT { ?s <urn:p> ?o } WHERE { SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?o }",
                &rows_opts,
            );
            assert!(
                matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
                "expected Rows refusal, got {err:?}"
            );
            txn.commit().unwrap();
            assert!(
                query(
                    store.snapshot(),
                    "ASK { <urn:caller2> <urn:keep> 2 }",
                    &QueryOptions::default(),
                )
                .unwrap()
                .boolean
            );
        }

        // 3. Real mutation (DELETE DATA removing a present quad OR INSERT DATA adding a
        //    new quad/term) followed by WHERE Rows refusal MUST abort `txn`.
        let head = store.head_commit();
        for (label, req) in [
            (
                "real_delete_then_refusal",
                "DELETE DATA { <urn:prior> <urn:p> 1 } ; \
                 INSERT { ?s <urn:p> ?o } WHERE { SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?o }",
            ),
            (
                "real_insert_then_refusal",
                "INSERT DATA { <urn:brand_new> <urn:p> 42 } ; \
                 INSERT { ?s <urn:p> ?o } WHERE { SELECT ?s ?o WHERE { ?s <urn:p> ?o } ORDER BY ?o }",
            ),
        ] {
            let mut txn = store.write();
            update_in(
                &mut txn,
                "INSERT DATA { <urn:caller_abort> <urn:keep> 3 }",
                &QueryOptions::default(),
            )
            .unwrap();
            let err = update_in(&mut txn, req, &rows_opts);
            assert!(
                matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
                "{label}: expected Rows refusal, got {err:?}"
            );
            let commit_err = txn.commit();
            assert!(
                matches!(commit_err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Rows),
                "{label}: commit must refuse with Rows, got {commit_err:?}"
            );
            assert_eq!(store.head_commit(), head, "{label}: head must not advance");
        }
    }

    /// Round 2 Finding 3 (P2): Large CDT list containing a blank node is pre-admitted
    /// before parsing/rewriting during both template compilation and template application,
    /// under tight request `max_memory_bytes` and `QueryPool` caps (releasing all pool
    /// credit on refusal).
    #[test]
    fn large_cdt_list_template_admitted_under_tight_caps() {
        let store = Store::in_memory(StoreOptions::default());
        let mut list = String::from("[");
        for i in 0..1_000 {
            list.push_str(&format!("{i}, "));
        }
        list.push_str("_:tail]");

        let req = format!(
            "PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/> \
             INSERT {{ <urn:s> <urn:list> \"{list}\"^^cdt:List }} WHERE {{}}"
        );

        let err = update(
            &store,
            &req,
            &QueryOptions {
                max_memory_bytes: Some(64 * 1024),
                ..Default::default()
            },
        );
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "expected Memory refusal on large CDT template literal, got {err:?}"
        );
        assert!(store.snapshot().is_empty());

        let pool = QueryPool::new(64 * 1024);
        let pool_opts = QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let err = update(&store, &req, &pool_opts);
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
            "expected ServerMemory refusal on large CDT template literal, got {err:?}"
        );
        assert!(store.snapshot().is_empty());
        drop(pool_opts);
        assert_eq!(
            pool.granted(),
            0,
            "pool credit must be released after CDT template admission refusal"
        );
    }

    /// Round 2 Finding 4 (P2): Template-only variables (`ctx.var_admitted`), dynamic
    /// triple-term constant/key scratch, and multi-schema `col_map` replacement are
    /// admitted cleanly and release all pool credit on exit or refusal.
    #[test]
    fn template_only_vars_dynamic_triples_and_col_map_replacement_admitted() {
        let store = Store::in_memory(StoreOptions::default());
        update(
            &store,
            "INSERT DATA { <urn:s> <urn:a> 1 ; <urn:b> 2 }",
            &QueryOptions::default(),
        )
        .unwrap();

        // 1. Many long template-only variable names under a tight memory/pool cap refuse
        //    cleanly during `var_admitted` and release all pool credit.
        let pad = "v".repeat(256);
        let mut var_tmpl = String::from("INSERT { ");
        for i in 0..300 {
            var_tmpl.push_str(&format!("<urn:x> <urn:p> ?{pad}_{i} . "));
        }
        var_tmpl.push_str("} WHERE {}");

        let err = update(
            &store,
            &var_tmpl,
            &QueryOptions {
                max_memory_bytes: Some(48 * 1024),
                ..Default::default()
            },
        );
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "expected Memory refusal for template-only variables, got {err:?}"
        );

        let pool = QueryPool::new(48 * 1024);
        let pool_opts = QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        };
        let err = update(&store, &var_tmpl, &pool_opts);
        assert!(
            matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
            "expected ServerMemory refusal for template-only variables, got {err:?}"
        );
        drop(pool_opts);
        assert_eq!(pool.granted(), 0);

        // 2. Dynamic DELETE/INSERT triple terms with a large constant literal are admitted
        //    under a tight cap and release pool credit on refusal.
        let big_lit = "z".repeat(40 * 1024);
        for (label, req) in [
            (
                "dynamic_delete_triple",
                format!(
                    "DELETE {{ <<( ?s <urn:p> \"{big_lit}\" )>> <urn:m> 1 }} \
                     WHERE {{ ?s <urn:a> 1 }}"
                ),
            ),
            (
                "dynamic_insert_triple",
                format!(
                    "INSERT {{ <<( ?s <urn:p> \"{big_lit}\" )>> <urn:m> 1 }} \
                     WHERE {{ ?s <urn:a> 1 }}"
                ),
            ),
        ] {
            let tpool = QueryPool::new(16 * 1024);
            let topts = QueryOptions {
                pool: Some(tpool.clone()),
                ..Default::default()
            };
            let err = update(&store, &req, &topts);
            assert!(
                matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::ServerMemory),
                "{label}: expected ServerMemory refusal, got {err:?}"
            );
            drop(topts);
            assert_eq!(tpool.granted(), 0, "{label}: pool credit leaked");
        }

        // 3. Multi-schema UNION triggering `col_map`/`cached_vars` replacement releases
        //    all pool credit cleanly.
        let upool = QueryPool::new(4 * 1024 * 1024);
        let uopts = QueryOptions {
            pool: Some(upool.clone()),
            ..Default::default()
        };
        let stats = update(
            &store,
            "INSERT { ?s <urn:seen> ?v1 ; <urn:seen2> ?v2 } \
             WHERE { { ?s <urn:a> ?v1 } UNION { ?s <urn:b> ?v2 } }",
            &uopts,
        )
        .unwrap();
        assert_eq!(stats.inserted, 2);
        drop(uopts);
        assert_eq!(upool.granted(), 0);
    }

    /// Round 2 & 3 Finding 4/5 (P2): Phase-specific cancellation polling inside CDT
    /// parsing (`CdtPhase::Parse`, before first blank-node callback), serialization
    /// (`CdtPhase::Emit`), and chunked numeric/IRI/map-key comparisons.
    #[test]
    fn cancellation_polls_inside_large_cdt_parse_and_emit_before_first_bnode() {
        let store = Store::in_memory(StoreOptions::default());

        // Single large CDT list whose ONLY blank node is at the tail (after 3,000 items).
        let mut tail_lex = String::from("[");
        for i in 0..3_000 {
            tail_lex.push_str(&format!("{i}, "));
        }
        tail_lex.push_str("_:tail]");
        let tail_lit = Literal::new_typed_literal(
            tail_lex.clone(),
            NamedNode::new_unchecked(crate::sparql::cdt::LIST),
        );

        // 1. Direct `visit_bnodes_admitted`: arm cancellation PAST preflight (~1 char/tick)
        //    so it fires specifically inside `CdtPhase::Parse` BEFORE the tail blank node.
        let parse_tick_target = tail_lex.len() + 1_500;
        {
            let ctx = Ctx::new(store.snapshot());
            let poll = Poll::ctx_only(&ctx);
            let mut bnode_callbacks = 0usize;
            CANCEL_AFTER_TICKS
                .with(|s| *s.borrow_mut() = Some((parse_tick_target, ctx.cancel.clone())));
            let res = crate::sparql::cdt::visit_bnodes_admitted(
                &ctx,
                &tail_lit,
                &mut || poll.tick(),
                &mut |_| {
                    bnode_callbacks += 1;
                    Ok(())
                },
            );
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "expected Cancelled during CDT parse, got {res:?}"
            );
            assert_eq!(
                crate::sparql::cdt::last_phase_for_test(),
                crate::sparql::cdt::CdtPhase::Parse,
                "cancellation must occur inside the CDT parser, not preflight"
            );
            assert_eq!(
                bnode_callbacks, 0,
                "must cancel during CDT parse before reaching tail blank node"
            );
            assert!(
                poll.steps.get() <= parse_tick_target + 2048,
                "CDT parse must stop within bounded poll steps, ran {}",
                poll.steps.get()
            );
        }

        // 2. Direct `relabel_literal_admitted`:
        //    (a) cancel specifically inside `CdtPhase::Parse` before first bnode callback;
        //    (b) cancel specifically inside `CdtPhase::Emit` (`list_lexical_checked`)
        //        after visiting a leading blank node.
        {
            let ctx = Ctx::new(store.snapshot());
            let poll = Poll::ctx_only(&ctx);
            let mut callbacks = 0usize;
            CANCEL_AFTER_TICKS
                .with(|s| *s.borrow_mut() = Some((parse_tick_target, ctx.cancel.clone())));
            let res = crate::sparql::cdt::relabel_literal_admitted(
                &ctx,
                &tail_lit,
                &mut || poll.tick(),
                &mut |b| {
                    callbacks += 1;
                    Ok(b.to_string())
                },
            );
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
            assert!(matches!(res, Err(Error::Cancelled)));
            assert_eq!(
                crate::sparql::cdt::last_phase_for_test(),
                crate::sparql::cdt::CdtPhase::Parse,
                "cancellation must occur inside the CDT parser"
            );
            assert_eq!(callbacks, 0);
        }
        {
            let mut head_lex = String::from("[_:head");
            for i in 0..3_000 {
                head_lex.push_str(&format!(", {i}"));
            }
            head_lex.push(']');
            let head_lit = Literal::new_typed_literal(
                head_lex,
                NamedNode::new_unchecked(crate::sparql::cdt::LIST),
            );
            let ctx = Ctx::new(store.snapshot());
            let poll = Poll::ctx_only(&ctx);
            let cancel_flag = ctx.cancel.clone();
            let mut callbacks = 0usize;
            let res = crate::sparql::cdt::relabel_literal_admitted(
                &ctx,
                &head_lit,
                &mut || poll.tick(),
                &mut |b| {
                    callbacks += 1;
                    // Remaining walk is 3,000 ticks; arming at 4,000 lands squarely inside
                    // `list_lexical_checked` (`CdtPhase::Emit`), not the walk loop.
                    CANCEL_AFTER_TICKS
                        .with(|s| *s.borrow_mut() = Some((4_000, cancel_flag.clone())));
                    Ok(format!("relabeled_{b}"))
                },
            );
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "expected Cancelled during CDT emit after head bnode"
            );
            assert_eq!(
                crate::sparql::cdt::last_phase_for_test(),
                crate::sparql::cdt::CdtPhase::Emit,
                "cancellation must occur inside the CDT emitter, not walk"
            );
            assert_eq!(callbacks, 1);
        }

        // 3. Chunked polling inside large numeric serialization (`turtle_integer_checked`
        //    + `push_str_checked`) and long shared-prefix `key_cmp_checked` map insertion.
        {
            let huge_digits = "9".repeat(300_000);
            let num_lit = Literal::new_typed_literal(
                format!("[_:h, {huge_digits}]"),
                NamedNode::new_unchecked(crate::sparql::cdt::LIST),
            );
            let ctx = Ctx::new(store.snapshot());
            let poll = Poll::ctx_only(&ctx);
            let cancel_flag = ctx.cancel.clone();
            let res = crate::sparql::cdt::relabel_literal_admitted(
                &ctx,
                &num_lit,
                &mut || poll.tick(),
                &mut |b| {
                    // Arm right after `_:h` so `list_lexical_checked` hits chunked
                    // polling while validating/emitting the 300 KB integer literal.
                    CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = Some((50, cancel_flag.clone())));
                    Ok(format!("r_{b}"))
                },
            );
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
            assert!(matches!(res, Err(Error::Cancelled)));
            assert_eq!(
                crate::sparql::cdt::last_phase_for_test(),
                crate::sparql::cdt::CdtPhase::Emit
            );
        }
        {
            // Two 300 KiB shared-prefix IRI keys: arm cancellation right as `key_cmp_checked`
            // begins (`CdtPhase::KeyCmp`) so the 256-byte chunked comparison (~1,171 polls)
            // cancels strictly inside `key_cmp_checked`, not during IRI parsing.
            let shared = "a".repeat(300_000);
            let map_lit = Literal::new_typed_literal(
                format!("{{<urn:{shared}1> : 1, <urn:{shared}2> : _:tail}}"),
                NamedNode::new_unchecked(crate::sparql::cdt::MAP),
            );
            let ctx = Ctx::new(store.snapshot());
            let poll = Poll::ctx_only(&ctx);
            let mut callbacks = 0usize;
            let res = crate::sparql::cdt::visit_bnodes_admitted(
                &ctx,
                &map_lit,
                &mut || {
                    if crate::sparql::cdt::last_phase_for_test()
                        == crate::sparql::cdt::CdtPhase::KeyCmp
                    {
                        ctx.cancel.store(true, Ordering::SeqCst);
                    }
                    poll.tick()
                },
                &mut |_| {
                    callbacks += 1;
                    Ok(())
                },
            );
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "expected Cancelled inside key_cmp_checked, got {res:?}"
            );
            assert_eq!(
                crate::sparql::cdt::last_phase_for_test(),
                crate::sparql::cdt::CdtPhase::KeyCmp,
                "cancellation must occur specifically inside shared-prefix key_cmp"
            );
            assert_eq!(callbacks, 0);
        }
        {
            // Round 4 Finding 3 (P2): Chunked marker scan (`may_name_bnodes_checked`)
            // polls cancellation on huge CDT literals with no `_:` marker.
            let no_bnode_lit = Literal::new_typed_literal(
                format!("[{}]", "1, ".repeat(500_000)),
                NamedNode::new_unchecked(crate::sparql::cdt::LIST),
            );
            let ctx = Ctx::new(store.snapshot());
            let poll = Poll::ctx_only(&ctx);
            let res = crate::sparql::cdt::visit_bnodes_admitted(
                &ctx,
                &no_bnode_lit,
                &mut || {
                    if crate::sparql::cdt::last_phase_for_test()
                        == crate::sparql::cdt::CdtPhase::MarkerScan
                    {
                        ctx.cancel.store(true, Ordering::SeqCst);
                    }
                    poll.tick()
                },
                &mut |_| Ok(()),
            );
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "expected Cancelled during chunked marker scan, got {res:?}"
            );
            assert_eq!(
                crate::sparql::cdt::last_phase_for_test(),
                crate::sparql::cdt::CdtPhase::MarkerScan,
                "cancellation must occur specifically inside chunked marker scan"
            );
        }

        // 4. End-to-end UPDATE with the single large CDT literal cancels cleanly and
        //    leaves store & dvocab untouched.
        let req = format!(
            "PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/> \
             INSERT {{ <urn:s> <urn:l> \"{tail_lex}\"^^cdt:List }} WHERE {{}}"
        );
        let flag = Arc::new(AtomicBool::new(false));
        CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = Some((parse_tick_target, flag.clone())));
        let res = update(
            &store,
            &req,
            &QueryOptions {
                cancel: Some(flag),
                ..Default::default()
            },
        );
        CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "expected Cancelled in end-to-end CDT update, got {res:?}"
        );
        assert!(store.snapshot().is_empty());

        // 5. Round 5 Finding 4 (P2): Long CDT blank-node labels validate, hash, compare,
        //    and copy in bounded polled chunks.
        {
            let long_label = "b".repeat(300_000);
            let long_list = Literal::new_typed_literal(
                format!("[_:{long_label}, _:{long_label}]"),
                NamedNode::new_unchecked(crate::sparql::cdt::LIST),
            );
            // (a) Cancel strictly inside `validate_blank_node_id_checked` (`CdtPhase::BnodeValidate`)
            //     before copying the label or invoking any visitor callback.
            {
                let ctx = Ctx::new(store.snapshot());
                let poll = Poll::ctx_only(&ctx);
                let mut callbacks = 0usize;
                let res = crate::sparql::cdt::visit_bnodes_admitted(
                    &ctx,
                    &long_list,
                    &mut || {
                        if crate::sparql::cdt::last_phase_for_test()
                            == crate::sparql::cdt::CdtPhase::BnodeValidate
                        {
                            ctx.cancel.store(true, Ordering::SeqCst);
                        }
                        poll.tick()
                    },
                    &mut |_| {
                        callbacks += 1;
                        Ok(())
                    },
                );
                assert!(
                    matches!(res, Err(Error::Cancelled)),
                    "expected Cancelled during chunked blank-node validation, got {res:?}"
                );
                assert_eq!(
                    crate::sparql::cdt::last_phase_for_test(),
                    crate::sparql::cdt::CdtPhase::BnodeValidate,
                    "cancellation must occur specifically inside blank-node label validation"
                );
                assert_eq!(callbacks, 0);
            }

            // (b) Cancel inside `insert_bnode_label_borrowed` (chunked hash/copy) after
            //     CDT parsing invokes the visitor callback on the 300 KiB label.
            let ctx = Ctx::new(store.snapshot());
            let poll = Poll::ctx_only(&ctx);
            let charge = ctx.charge(0).unwrap();
            let mut bnode_labels = BnodeLabelMap::default();
            let mut num_slots = 0usize;
            let mut retained_other = 0u64;
            let mut visited = 0usize;
            let cancel_flag = ctx.cancel.clone();
            let res = crate::sparql::cdt::visit_bnodes_admitted(
                &ctx,
                &long_list,
                &mut || poll.tick(),
                &mut |b| {
                    visited += 1;
                    // Arm cancellation after 100 ticks so it fires inside chunked
                    // `hash_str_checked` / `copy_str_checked_poll` on the 300 KiB label
                    // (~1,172 chunks of 256 B).
                    CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = Some((100, cancel_flag.clone())));
                    insert_bnode_label_borrowed(
                        b,
                        &mut bnode_labels,
                        &mut num_slots,
                        &charge,
                        &mut retained_other,
                        &poll,
                    )?;
                    Ok(())
                },
            );
            CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "expected Cancelled during chunked hash/copy of 300 KiB bnode label, got {res:?}"
            );
            assert_eq!(visited, 1);
            assert_eq!(
                num_slots, 0,
                "cancelled label insertion must not allocate a blank-node slot"
            );

            // (b) End-to-end INSERT with a large duplicate CDT blank-node label rewrites
            //     both occurrences to the same stored blank node, while an invalid
            //     trailing-dot label is left unchanged (matching `oxrdf::BlankNode::new`).
            let medium_label = "m".repeat(4_096);
            let req = format!(
                "PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/> \
                 INSERT {{ \
                     <urn:s> <urn:valid_long> \"[_:{medium_label}, _:{medium_label}]\"^^cdt:List ; \
                             <urn:invalid_dot> \"[_:{medium_label}.]\"^^cdt:List \
                 }} WHERE {{}}"
            );
            let stats = update(&store, &req, &QueryOptions::default()).unwrap();
            assert_eq!(stats.inserted, 2);
            let res = query(
                store.snapshot(),
                "SELECT ?v ?inv WHERE { <urn:s> <urn:valid_long> ?v ; <urn:invalid_dot> ?inv }",
                &QueryOptions::default(),
            )
            .unwrap();
            let rows = res.rows().unwrap();
            assert_eq!(rows.len(), 1);
            let Some(Term::Literal(v_lit)) = &rows.row(0).unwrap().values()[0] else {
                panic!("expected valid_long literal");
            };
            let elems = crate::sparql::cdt::parse_list(v_lit.value()).unwrap();
            assert_eq!(elems.len(), 2);
            assert_eq!(
                elems[0], elems[1],
                "duplicate long CDT bnode label must map to the same stored blank node"
            );
            assert_ne!(
                v_lit.value(),
                format!("[_:{medium_label}, _:{medium_label}]"),
                "long CDT bnode label must be rewritten to a fresh stored blank node"
            );
            let Some(Term::Literal(inv_lit)) = &rows.row(0).unwrap().values()[1] else {
                panic!("expected invalid_dot literal");
            };
            assert_eq!(
                inv_lit.value(),
                format!("[_:{medium_label}.]"),
                "trailing-dot bnode label is ill-formed CDT and must be stored unchanged"
            );

            // (c) Round 6 Finding 2 (P2): Cancelling during a long subject blank-node
            //     lookup inside an RDF 1.2 triple term `<<( _:long <urn:p> _:short )>>`
            //     must short-circuit immediately without allocating `_:short` on `txn`.
            {
                let long_subj = "s".repeat(300_000);
                let pat = TermPattern::Triple(Box::new(spargebra::term::TriplePattern {
                    subject: TermPattern::BlankNode(oxrdf::BlankNode::new_unchecked(
                        long_subj.clone(),
                    )),
                    predicate: NamedNodePattern::NamedNode(NamedNode::new_unchecked("urn:p")),
                    object: TermPattern::BlankNode(oxrdf::BlankNode::new_unchecked("short_obj")),
                }));
                let ctx = Ctx::new(store.snapshot());
                let mut poll = Poll::ctx_only(&ctx);
                let mut bnode_labels = BnodeLabelMap::default();
                let mut num_slots = 0usize;
                let mut retained_other = 0u64;
                let charge = ctx.charge(0).unwrap();
                let s_slot = insert_bnode_label(
                    Cow::Borrowed(&long_subj),
                    &mut bnode_labels,
                    &mut num_slots,
                    &charge,
                    &mut retained_other,
                    &poll,
                )
                .unwrap();
                let o_slot = insert_bnode_label(
                    Cow::Borrowed("short_obj"),
                    &mut bnode_labels,
                    &mut num_slots,
                    &charge,
                    &mut retained_other,
                    &poll,
                )
                .unwrap();
                let mut row_bnodes = vec![None; num_slots];
                let mut txn = store.write();
                let mark = txn.mutation_mark();
                let mut minted = Minted::default();
                let minted_charge = ctx.charge(0).unwrap();
                let mut intern_key_buf = Vec::new();
                let intern_key_charge = ctx.charge(0).unwrap();
                let empty_table = Table::unit();
                let mut consts = Vec::new();
                let mut initial_store = Vec::new();

                // Arm cancellation mid-hash of `long_subj` (~1,172 chunks of 256 B).
                CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = Some((100, ctx.cancel.clone())));
                let res = eval_insert_term(
                    &mut txn,
                    &mut minted,
                    &minted_charge,
                    &ctx,
                    &mut poll,
                    &InsertTerm::Triple(&pat),
                    &mut consts,
                    &bnode_labels,
                    &mut row_bnodes,
                    &mut intern_key_buf,
                    &intern_key_charge,
                    &empty_table,
                    &[],
                    0,
                    &[],
                    &mut initial_store,
                );
                CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
                assert!(
                    matches!(res, Err(Error::Cancelled)),
                    "expected Cancelled during triple-term subject bnode lookup, got {res:?}"
                );
                assert_eq!(row_bnodes[s_slot], None);
                assert_eq!(
                    row_bnodes[o_slot], None,
                    "short object blank node must not be allocated after subject lookup cancelled"
                );
                assert!(
                    !txn.mutated_since(mark),
                    "cancelled triple-term lookup must not mutate txn blank-node counter"
                );
            }

            // (d) Round 6 Finding 3 (P2): `Minted::stored` copies unmapped long CDT
            //     blank-node labels inside dynamic triple terms using chunked polling.
            {
                let long_unmapped = "u".repeat(300_000);
                let cdt_term = Term::Literal(Literal::new_typed_literal(
                    format!("[_:{long_unmapped}]"),
                    NamedNode::new_unchecked(crate::sparql::cdt::LIST),
                ));
                let triple = Term::Triple(Box::new(oxrdf::Triple::new(
                    NamedNode::new_unchecked("urn:s"),
                    NamedNode::new_unchecked("urn:p"),
                    cdt_term,
                )));
                let ctx = Ctx::new(store.snapshot());
                let mut poll = Poll::ctx_only(&ctx);
                let mut minted = Minted::default();
                let minted_charge = ctx.charge(0).unwrap();
                let mut txn = store.write();
                // Arm cancellation after `CdtPhase::Walk` starts copying `long_unmapped`.
                let res = {
                    let cancel_flag = ctx.cancel.clone();
                    let mut armed = false;
                    // Run `Minted::stored` directly with a pre-armed tick target right
                    // inside `copy_str_checked_poll` after preflight + parse (~2*300k/256 + 300k).
                    // First probe how many ticks preflight + parse take on `[_:{long_unmapped}]`:
                    let probe_ctx = Ctx::new(store.snapshot());
                    let probe_poll = Poll::ctx_only(&probe_ctx);
                    let _ = crate::sparql::cdt::visit_bnodes_admitted(
                        &probe_ctx,
                        match &triple {
                            Term::Triple(tr) => match &tr.object {
                                Term::Literal(l) => l,
                                _ => unreachable!(),
                            },
                            _ => unreachable!(),
                        },
                        &mut || probe_poll.tick(),
                        &mut |_| {
                            armed = true;
                            Ok(())
                        },
                    )
                    .unwrap();
                    assert!(armed);
                    // `probe_poll.steps.get()` is right when the relabel callback enters
                    // `copy_str_checked_poll` (which takes ~1,172 ticks on 300 KiB).
                    let target = probe_poll.steps.get() + 100;
                    CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = Some((target, cancel_flag)));
                    let r = minted.stored(&mut txn, &ctx, &minted_charge, &mut poll, &triple);
                    CANCEL_AFTER_TICKS.with(|s| *s.borrow_mut() = None);
                    r
                };
                assert!(
                    matches!(res, Err(Error::Cancelled)),
                    "expected Cancelled inside Minted::stored chunked copy of unmapped CDT bnode label, got {:?}",
                    res.err()
                );
                assert!(
                    matches!(
                        crate::sparql::cdt::last_phase_for_test(),
                        crate::sparql::cdt::CdtPhase::Walk
                    ),
                    "cancellation must occur during Walk relabel copy, not Emit"
                );
            }
        }
    }

    /// Round 3/4 Findings 2, 3, 4 (P2/P3): Serialized CDT `String::capacity()` (including
    /// independently known spare capacity beyond `lex.len()`) stays charged in `ctx.live_bytes()`
    /// after parser scratch drops and after triple-term transfer; and `Ctx::var_admitted`
    /// admits the full old + new vector backing peak even when the initial slots were filled
    /// by the ordinary WHERE planner (`Ctx::var`).
    #[test]
    fn cdt_capacity_credit_and_var_vector_peak_growth_admitted() {
        let store = Store::in_memory(StoreOptions::default());

        // 1. Inject 8,192 bytes of known spare `String` capacity into the serialized CDT
        //    output so length-only accounting cannot pass, and assert against `ctx.live_bytes()`
        //    (NOT peak or pool grant) after parser scratch has been released AND after
        //    `Minted::stored` transfers the rewritten child into its parent `Term::Triple`.
        const SPARE: usize = 8192;
        let pool = QueryPool::new(4 * 1024 * 1024);
        {
            let mut ctx = Ctx::new(store.snapshot());
            ctx.set_grant(Some(Arc::new(pool.empty_grant())));
            let minted_charge = ctx.charge(0).unwrap();
            let mut poll = Poll::ctx_only(&ctx);
            let mut minted = Minted::default();
            let mut txn = store.write();
            let mut lex = String::from("[");
            for i in 0..32u64 {
                if i > 0 {
                    lex.push_str(", ");
                }
                lex.push_str("_:");
                lex.push_str(&crate::id::bnode_label(Id::LOCAL_BNODE_BIT | i));
            }
            lex.push(']');
            let cdt_lit = Term::Literal(Literal::new_typed_literal(
                lex,
                NamedNode::new_unchecked(crate::sparql::cdt::LIST),
            ));
            let triple = Term::Triple(Box::new(oxrdf::Triple::new(
                NamedNode::new_unchecked("urn:s"),
                NamedNode::new_unchecked("urn:p"),
                cdt_lit,
            )));
            crate::sparql::cdt::set_test_extra_spare_cap(SPARE);
            let admitted = minted
                .stored(&mut txn, &ctx, &minted_charge, &mut poll, &triple)
                .unwrap();
            crate::sparql::cdt::set_test_extra_spare_cap(0);

            let length_only = owned_term_bytes(&admitted.term);
            assert!(
                admitted.bytes >= length_only + SPARE as u64,
                "transferred triple credit ({}) must include {SPARE} B spare capacity above length-only ({length_only})",
                admitted.bytes
            );
            let live_with_triple = ctx.live_bytes();
            assert!(
                live_with_triple >= length_only + SPARE as u64,
                "live ctx charge ({live_with_triple}) after scratch release must cover spare capacity ({} + {SPARE})",
                length_only
            );
            // Parser scratch (~516 B/byte, >300 KiB) must already have been released.
            assert!(
                live_with_triple < 64 * 1024,
                "parser scratch must have been released, live={live_with_triple}"
            );
            let admitted_bytes = admitted.bytes;
            drop(admitted);
            assert_eq!(
                live_with_triple - ctx.live_bytes(),
                admitted_bytes,
                "dropping admitted triple must release exactly its retained credit"
            );
            txn.discard_terms().unwrap();
        }
        assert_eq!(pool.granted(), 0, "pool credit must be released on exit");

        // 2. Round 4 Finding 2 (P2): Ordinary WHERE planner registers 4 variables via
        //    `Ctx::var` (filling the initial 4-slot `var_names` vector with no vector
        //    charge owner yet). The FIRST template-triggered growth (4 -> 8) must admit
        //    the live old 4-slot backing (4*24 = 96 B) + new 8-slot backing (8*24 = 192 B)
        //    = 288 B peak, so `mem_limit = 220` (enough for 192 B alone) MUST refuse.
        {
            let parsed = parse_update(
                "INSERT { <urn:s> <urn:p> ?tpl_only } \
                 WHERE { VALUES (?a ?b ?c ?d) { (1 2 3 4) } }",
                &QueryOptions::default(),
            )
            .unwrap();
            let GraphUpdateOperation::DeleteInsert { pattern, .. } = &parsed.operations[0] else {
                panic!("expected DeleteInsert");
            };
            let mut ctx = Ctx::new(store.snapshot());
            let _node = Planner::new(&ctx)
                .plan(pattern, &ActiveGraph::Default, Vec::new())
                .unwrap();
            assert_eq!(ctx.nvars(), 4, "WHERE VALUES must register 4 variables");
            ctx.mem_limit = 220;
            let mut vc = ctx.var_charge().unwrap();
            let err = ctx.var_admitted("tpl_only", &mut vc);
            assert!(
                matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                "first template-triggered growth after WHERE planning must admit old+new peak (288 B > 220 B), got {err:?}"
            );
        }

        // 3. Subsequent doubling (4 -> 8) when all names came from `var_admitted` also
        //    enforces the full old + new backing peak.
        {
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = 220;
            let mut vc = ctx.var_charge().unwrap();
            for i in 0..4 {
                ctx.var_admitted(&format!("v{i}"), &mut vc).unwrap();
            }
            let err = ctx.var_admitted("v4", &mut vc);
            assert!(
                matches!(err, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
                "expected Memory refusal for old+new var_names peak growth, got {err:?}"
            );
        }
    }

    /// Round 3 Finding 5 (P2): CDT template discovery and rewriting have no 128-level
    /// bracket ceiling — both deeply nested valid `cdt:List` literals (129 levels) and
    /// ill-typed literals containing `_:` plus many `[` brackets preserve semantics.
    #[test]
    fn deeply_nested_and_ill_typed_cdt_templates_preserve_semantics() {
        let store = Store::in_memory(StoreOptions::default());

        // 1. Valid 129-level nested `cdt:List` containing a template blank node `_:deep`
        //    succeeds and rewrites `_:deep` to the same stored blank node as the outer triple.
        let depth = 129;
        let deep_list = format!("{}_:deep{}", "[".repeat(depth), "]".repeat(depth));
        let req_valid = format!(
            "PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/> \
             INSERT {{ _:deep <urn:role> \"node\" . <urn:s> <urn:deep> \"{deep_list}\"^^cdt:List }} \
             WHERE {{}}"
        );
        let stats = update(&store, &req_valid, &QueryOptions::default()).unwrap();
        assert_eq!(stats.inserted, 2);

        let snap = store.snapshot();
        let res = query(
            snap,
            "SELECT ?b ?l WHERE { ?b <urn:role> \"node\" . <urn:s> <urn:deep> ?l }",
            &QueryOptions::default(),
        )
        .unwrap();
        let rows = res.rows().unwrap();
        assert_eq!(rows.len(), 1);
        let row0 = rows.row(0).unwrap().values();
        let Some(Term::BlankNode(stored_bnode)) = &row0[0] else {
            panic!("expected stored blank node, got {:?}", row0[0]);
        };
        let Some(Term::Literal(stored_list)) = &row0[1] else {
            panic!("expected cdt:List literal, got {:?}", row0[1]);
        };
        let expected_lex = format!(
            "{}_:{}{}",
            "[".repeat(depth),
            stored_bnode.as_str(),
            "]".repeat(depth)
        );
        assert_eq!(
            stored_list.value(),
            expected_lex,
            "129-level nested cdt:List must rewrite _:deep to the stored blank node"
        );

        // 2. Ill-typed `cdt:List` containing `_:` and 200 `[` brackets must NOT fail with
        //    a nesting-ceiling error; it must store the original literal unchanged.
        let ill_typed = format!("{}_:not_a_valid_list", "[".repeat(200));
        let req_ill = format!(
            "PREFIX cdt: <http://w3id.org/awslabs/neptune/SPARQL-CDTs/> \
             INSERT {{ <urn:s> <urn:ill> \"{ill_typed}\"^^cdt:List }} WHERE {{}}"
        );
        let stats = update(&store, &req_ill, &QueryOptions::default()).unwrap();
        assert_eq!(stats.inserted, 1);

        let res_ill = query(
            store.snapshot(),
            "SELECT ?l WHERE { <urn:s> <urn:ill> ?l }",
            &QueryOptions::default(),
        )
        .unwrap();
        let rows_ill = res_ill.rows().unwrap();
        assert_eq!(rows_ill.len(), 1);
        let Some(Term::Literal(stored_ill)) = &rows_ill.row(0).unwrap().values()[0] else {
            panic!("expected stored ill-typed literal");
        };
        assert_eq!(stored_ill.value(), ill_typed);
        assert_eq!(stored_ill.datatype().as_str(), crate::sparql::cdt::LIST);
    }
}
