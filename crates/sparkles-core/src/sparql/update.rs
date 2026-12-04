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
        for op in &parsed.operations {
            req.check()?;
            run_op(txn, op, &req, &mut stats)?;
        }
        req.check()?;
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
    let mut parsed = p.parse_update(u)?;
    protocol_dataset(&mut parsed, opts)?;
    Ok(parsed)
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
    p.parse_update(u).is_ok_and(|parsed| {
        !parsed.operations.is_empty()
            && parsed.operations.iter().all(|op| {
                matches!(
                    op,
                    GraphUpdateOperation::InsertData { .. }
                        | GraphUpdateOperation::DeleteData { .. }
                )
            })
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
    // only a store that groups commits drains on a refusal, so only it needs a copy
    let after = store.groups_commits().then(|| wopts.clone());
    let mut txn = store.try_write_with(kind, wopts)?;
    for op in &parsed.operations {
        req.check()?;
        // An error that rests on data waits for the state it saw to be durable.
        // Triple protections may already have drained; a second drain is then a no-op.
        run_op(&mut txn, op, &req, &mut stats)
            .map_err(|e| store.after_refusal(e, after.as_ref()))?;
    }
    // a request cancelled or timed out before this point publishes nothing
    req.check()?;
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

fn run_op(
    txn: &mut WriteTxn<'_>,
    op: &GraphUpdateOperation,
    req: &Request<'_>,
    stats: &mut UpdateStats,
) -> Result<()> {
    match op {
        GraphUpdateOperation::InsertData { data } => {
            let mut labels = std::collections::HashMap::new();
            for (i, q) in data.iter().enumerate() {
                if i % 4096 == 4095 {
                    req.check()?;
                }
                let quad = oxrdf::Quad::new(
                    q.subject.clone(),
                    q.predicate.clone(),
                    q.object.clone(),
                    match &q.graph_name {
                        GraphName::DefaultGraph => oxrdf::GraphName::DefaultGraph,
                        GraphName::NamedNode(n) => oxrdf::GraphName::NamedNode(n.clone()),
                    },
                );
                let ids = txn.encode_quad(&quad, &mut labels)?;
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
                    if let Some(a) = req.opts.graphs.as_ref().filter(|a| !a.read.is_all()) {
                        let mut v = a.visible_named(&view)?.to_vec();
                        if matches!(graph, GraphTarget::AllGraphs) && a.read.default_graph() {
                            v.push(Id::DEFAULT_GRAPH);
                        }
                        for g in &v {
                            a.check_write(&view, *g)?;
                        }
                        v
                    } else {
                        let mut v = view.graph_ids()?;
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

/// A template variable resolved once to its `VarId` and optional `initial_bindings` index.
#[derive(Clone, Copy)]
struct VarRef {
    var: VarId,
    initial: Option<usize>,
}

/// A constant term hoisted out of an `INSERT` template.
///
/// `snap_id` is a read-only lookup against the frozen snapshot taken once at template
/// compilation time (for static disjointness analysis without mutating `dvocab`).
/// `txn_id` is populated lazily via `txn.intern` on the first solution row that uses
/// the constant, so zero-row updates do not pollute `dvocab` and N-row updates intern
/// each distinct constant at most once.
struct HoistedConst {
    term: Term,
    snap_id: Option<Id>,
    txn_id: Option<Id>,
}

impl HoistedConst {
    #[inline]
    fn intern(&mut self, txn: &mut WriteTxn<'_>) -> Result<Id> {
        if let Some(id) = self.txn_id {
            return Ok(id);
        }
        let id = txn.intern(&self.term)?;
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

enum InsertTerm {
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
    /// Composite literal (`cdt:List`/`cdt:Map`) naming template blank nodes.
    CdtLiteral(oxrdf::Literal),
    /// Dynamic triple term containing variables, blank nodes, or CDT blank-node literals.
    Triple(TermPattern),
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

struct CompiledInsertQuad {
    subject: InsertTerm,
    predicate: InsertNamed,
    object: InsertTerm,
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

struct CompiledInsertTemplate {
    quads: Vec<CompiledInsertQuad>,
    consts: Vec<HoistedConst>,
    bnode_labels: FxHashMap<String, usize>,
    num_bnode_slots: usize,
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

fn ground_triple_has_var(tp: &spargebra::term::GroundTriplePattern) -> bool {
    fn term_has_var(t: &GroundTermPattern) -> bool {
        match t {
            GroundTermPattern::Variable(_) => true,
            GroundTermPattern::NamedNode(_) | GroundTermPattern::Literal(_) => false,
            GroundTermPattern::Triple(inner) => ground_triple_has_var(inner),
        }
    }
    term_has_var(&tp.subject)
        || matches!(tp.predicate, NamedNodePattern::Variable(_))
        || term_has_var(&tp.object)
}

fn register_term_pattern_vars(ctx: &Ctx, tp: &TermPattern) {
    match tp {
        TermPattern::Variable(v) => {
            let _ = ctx.var(v.as_str());
        }
        TermPattern::Triple(t) => {
            register_term_pattern_vars(ctx, &t.subject);
            if let NamedNodePattern::Variable(v) = &t.predicate {
                let _ = ctx.var(v.as_str());
            }
            register_term_pattern_vars(ctx, &t.object);
        }
        TermPattern::NamedNode(_) | TermPattern::BlankNode(_) | TermPattern::Literal(_) => {}
    }
}

fn register_term_pattern_bnodes(
    tp: &TermPattern,
    bnode_labels: &mut FxHashMap<String, usize>,
    num_slots: &mut usize,
) {
    match tp {
        TermPattern::BlankNode(b) => {
            if !bnode_labels.contains_key(b.as_str()) {
                let slot = *num_slots;
                *num_slots += 1;
                bnode_labels.insert(b.as_str().to_string(), slot);
            }
        }
        TermPattern::Triple(t) => {
            register_term_pattern_bnodes(&t.subject, bnode_labels, num_slots);
            register_term_pattern_bnodes(&t.object, bnode_labels, num_slots);
        }
        TermPattern::NamedNode(_) | TermPattern::Variable(_) | TermPattern::Literal(_) => {}
    }
}

fn term_pattern_is_constant(t: &TermPattern) -> bool {
    match t {
        TermPattern::NamedNode(_) => true,
        TermPattern::Literal(l) => !super::cdt::may_name_bnodes(l),
        TermPattern::Variable(_) | TermPattern::BlankNode(_) => false,
        TermPattern::Triple(tp) => {
            term_pattern_is_constant(&tp.subject)
                && matches!(tp.predicate, NamedNodePattern::NamedNode(_))
                && term_pattern_is_constant(&tp.object)
        }
    }
}

fn make_var_ref(ctx: &Ctx, name: &str, bound_ids: &[(&str, Id)]) -> VarRef {
    VarRef {
        var: ctx.var(name),
        initial: bound_ids.iter().position(|(n, _)| *n == name),
    }
}

fn compile_delete_template(
    ctx: &Ctx,
    delete: &[GroundQuadPattern],
    bound_ids: &[(&str, Id)],
) -> Vec<CompiledDeleteQuad> {
    let mut out = Vec::with_capacity(delete.len());
    for q in delete {
        let compile_term = |t: &GroundTermPattern| -> DeleteTerm {
            match t {
                GroundTermPattern::Variable(v) => {
                    DeleteTerm::Var(make_var_ref(ctx, v.as_str(), bound_ids))
                }
                GroundTermPattern::NamedNode(n) => {
                    DeleteTerm::Const(ctx.snap.lookup_term(&Term::NamedNode(n.clone())))
                }
                GroundTermPattern::Literal(l) => {
                    DeleteTerm::Const(ctx.snap.lookup_term(&Term::Literal(l.clone())))
                }
                GroundTermPattern::Triple(tp) => {
                    let pat = ground_pattern_to_term_pattern(tp);
                    if !ground_triple_has_var(tp) {
                        let term = super::instantiate(&pat, &mut |_| None, &mut |_| {
                            Term::BlankNode(oxrdf::BlankNode::default())
                        });
                        DeleteTerm::Const(term.and_then(|t| ctx.snap.lookup_term(&t)))
                    } else {
                        register_term_pattern_vars(ctx, &pat);
                        DeleteTerm::Triple(pat)
                    }
                }
            }
        };
        let subject = compile_term(&q.subject);
        let predicate = match &q.predicate {
            NamedNodePattern::NamedNode(n) => {
                DeleteNamed::Const(ctx.snap.lookup_term(&Term::NamedNode(n.clone())))
            }
            NamedNodePattern::Variable(v) => {
                DeleteNamed::Var(make_var_ref(ctx, v.as_str(), bound_ids))
            }
        };
        let object = compile_term(&q.object);
        let graph = match &q.graph_name {
            GraphNamePattern::DefaultGraph => DeleteGraph::Const(Some(Id::DEFAULT_GRAPH)),
            GraphNamePattern::NamedNode(n) => {
                DeleteGraph::Const(ctx.snap.lookup_term(&Term::NamedNode(n.clone())))
            }
            GraphNamePattern::Variable(v) => {
                DeleteGraph::Var(make_var_ref(ctx, v.as_str(), bound_ids))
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
    out
}

fn compile_insert_template(
    ctx: &Ctx,
    insert: &[QuadPattern],
    bound_ids: &[(&str, Id)],
) -> CompiledInsertTemplate {
    let mut consts: Vec<HoistedConst> = Vec::new();
    let mut const_index: FxHashMap<Term, usize> = FxHashMap::default();
    let mut bnode_labels: FxHashMap<String, usize> = FxHashMap::default();
    let mut num_bnode_slots = 0usize;

    let mut intern_const = |term: Term| -> usize {
        if let Some(&idx) = const_index.get(&term) {
            return idx;
        }
        let snap_id = ctx.snap.lookup_term(&term);
        let idx = consts.len();
        consts.push(HoistedConst {
            term: term.clone(),
            snap_id,
            txn_id: None,
        });
        const_index.insert(term, idx);
        idx
    };

    let mut quads = Vec::with_capacity(insert.len());
    for q in insert {
        let mut compile_term = |t: &TermPattern| -> InsertTerm {
            match t {
                TermPattern::Variable(v) => {
                    InsertTerm::Var(make_var_ref(ctx, v.as_str(), bound_ids))
                }
                TermPattern::BlankNode(b) => {
                    let slot = match bnode_labels.get(b.as_str()) {
                        Some(&s) => s,
                        None => {
                            let s = num_bnode_slots;
                            num_bnode_slots += 1;
                            bnode_labels.insert(b.as_str().to_string(), s);
                            s
                        }
                    };
                    InsertTerm::BlankNode(slot)
                }
                TermPattern::NamedNode(n) => {
                    let idx = intern_const(Term::NamedNode(n.clone()));
                    InsertTerm::Const {
                        idx,
                        kind: TermKind::Iri,
                    }
                }
                TermPattern::Literal(l) => {
                    if super::cdt::may_name_bnodes(l) {
                        let mut saw_bnode = false;
                        let relabeled = super::cdt::relabel_literal(l, &mut |b| {
                            saw_bnode = true;
                            if !bnode_labels.contains_key(b) {
                                let s = num_bnode_slots;
                                num_bnode_slots += 1;
                                bnode_labels.insert(b.to_string(), s);
                            }
                            String::new()
                        });
                        if relabeled.is_some() && saw_bnode {
                            return InsertTerm::CdtLiteral(l.clone());
                        }
                    }
                    let idx = intern_const(Term::Literal(l.clone()));
                    InsertTerm::Const {
                        idx,
                        kind: TermKind::Literal,
                    }
                }
                t @ TermPattern::Triple(_) => {
                    if term_pattern_is_constant(t) {
                        match super::instantiate(t, &mut |_| None, &mut |_| {
                            unreachable!("constant triple pattern has no blank nodes")
                        }) {
                            Some(term) => {
                                let idx = intern_const(term);
                                InsertTerm::Const {
                                    idx,
                                    kind: TermKind::Triple,
                                }
                            }
                            None => InsertTerm::InvalidConst,
                        }
                    } else {
                        register_term_pattern_vars(ctx, t);
                        register_term_pattern_bnodes(t, &mut bnode_labels, &mut num_bnode_slots);
                        InsertTerm::Triple(t.clone())
                    }
                }
            }
        };

        let subject = compile_term(&q.subject);
        let object = compile_term(&q.object);
        let predicate = match &q.predicate {
            NamedNodePattern::NamedNode(n) => {
                InsertNamed::Const(intern_const(Term::NamedNode(n.clone())))
            }
            NamedNodePattern::Variable(v) => {
                InsertNamed::Var(make_var_ref(ctx, v.as_str(), bound_ids))
            }
        };
        let graph = match &q.graph_name {
            GraphNamePattern::DefaultGraph => InsertGraph::DefaultGraph,
            GraphNamePattern::NamedNode(n) => {
                InsertGraph::Const(intern_const(Term::NamedNode(n.clone())))
            }
            GraphNamePattern::Variable(v) => {
                InsertGraph::Var(make_var_ref(ctx, v.as_str(), bound_ids))
            }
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

    CompiledInsertTemplate {
        quads,
        consts,
        bnode_labels,
        num_bnode_slots,
    }
}

/// Whether no quad produced by `delete` can ever equal any quad produced by `insert`.
///
/// When true, `DELETE` and `INSERT` commute (`D ∩ I = ∅`), so both can stream directly
/// into `txn` from the frozen read snapshot without buffering insert quads.
fn templates_are_disjoint(
    ctx: &Ctx,
    delete: &[CompiledDeleteQuad],
    insert: &CompiledInsertTemplate,
    bnodes_disjoint: bool,
) -> bool {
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
    let terms_disjoint = |dt: &DeleteTerm, it: &InsertTerm| -> bool {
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
        if dq.cannot_emit {
            continue;
        }
        for iq in &insert.quads {
            if iq.cannot_emit {
                continue;
            }
            let disjoint = graphs_disjoint(&dq.graph, &iq.graph)
                || nameds_disjoint(&dq.predicate, &iq.predicate)
                || terms_disjoint(&dq.subject, &iq.subject)
                || terms_disjoint(&dq.object, &iq.object);
            if !disjoint {
                return false;
            }
        }
    }
    true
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
    if let Some(c) = col_map.get(ctx.var(name) as usize).copied().flatten() {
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

fn to_store_id(
    txn: &mut WriteTxn<'_>,
    minted: &mut Minted,
    ctx: &Ctx,
    id: Id,
) -> Result<Option<Id>> {
    Ok(match id.tag() {
        Tag::Local => {
            let decode = ctx.charge(0)?;
            match ctx.term_checked_into(id, &decode)? {
                Some(t) => {
                    let t = minted.stored(txn, &t);
                    Some(txn.intern(&t)?)
                }
                None => None,
            }
        }
        Tag::BNode => Some(minted.id(txn, id)),
        _ => Some(id),
    })
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn resolve_insert_var(
    txn: &mut WriteTxn<'_>,
    minted: &mut Minted,
    ctx: &Ctx,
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
            return to_store_id(txn, minted, ctx, id);
        }
    }
    let Some(idx) = vr.initial else {
        return Ok(None);
    };
    if let Some(cached) = initial_store[idx] {
        return Ok(cached);
    }
    let stored = to_store_id(txn, minted, ctx, bound_ids[idx].1)?;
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
    term: &DeleteTerm,
    table: &Table,
    col_map: &[Option<usize>],
    row: usize,
    bound_ids: &[(&str, Id)],
) -> Result<Option<Id>> {
    Ok(match term {
        DeleteTerm::Const(id) => *id,
        DeleteTerm::Var(vr) => resolve_var(*vr, table, col_map, row, bound_ids),
        DeleteTerm::Triple(pat) => {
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
            term.and_then(|t| ctx.snap.lookup_term(&t))
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn eval_insert_term(
    txn: &mut WriteTxn<'_>,
    minted: &mut Minted,
    ctx: &Ctx,
    term: &InsertTerm,
    consts: &mut [HoistedConst],
    bnode_labels: &FxHashMap<String, usize>,
    row_bnodes: &mut [Option<Id>],
    table: &Table,
    col_map: &[Option<usize>],
    row: usize,
    bound_ids: &[(&str, Id)],
    initial_store: &mut [Option<Option<Id>>],
) -> Result<Option<Id>> {
    Ok(match term {
        InsertTerm::Const { idx, .. } => Some(consts[*idx].intern(txn)?),
        InsertTerm::InvalidConst => None,
        InsertTerm::Var(vr) => resolve_insert_var(
            txn,
            minted,
            ctx,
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
            let relabeled = super::cdt::relabel_literal(l, &mut |b| {
                let id = match bnode_labels.get(b) {
                    Some(&slot) => get_bnode_slot(txn, row_bnodes, slot),
                    None => txn.new_bnode(),
                };
                crate::id::bnode_label(id.payload())
            })
            .unwrap_or_else(|| l.clone());
            Some(txn.intern(&Term::Literal(relabeled))?)
        }
        InsertTerm::Triple(pat) => {
            let mut bn = |b: &str| {
                let id = match bnode_labels.get(b) {
                    Some(&slot) => get_bnode_slot(txn, row_bnodes, slot),
                    None => txn.new_bnode(),
                };
                Term::BlankNode(crate::store::bnode_for(id))
            };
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
                &mut bn,
            );
            if let Some(err) = decode_err {
                return Err(err);
            }
            match term {
                Some(term) => {
                    let term = minted.stored(txn, &term);
                    Some(txn.intern(&term)?)
                }
                None => None,
            }
        }
    })
}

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
    let pattern = super::rdfs::apply(&ctx, pattern);
    // list bindings were joined by the parser (see `parse_update`)
    let mut planner = Planner::new(&ctx);
    // initial bindings: substitute variables in the WHERE clause
    for (name, term) in &req.opts.initial_bindings {
        planner.bind_initial(name, term);
    }
    let node = planner.plan(&pattern, &ActiveGraph::Default, Vec::new())?;
    // Shared so streaming cursor operators, LIMIT, ASK and EXISTS share one context.
    let ctx = ctx.into_shared();
    let plan_depth = super::depth::check_plan(node.depth())?;

    // Initial bindings are pre-interned for template use: the planner substituted them
    // out of the WHERE clause, so they won't appear in result batches, but templates may
    // still reference these variables.
    let bound_ids: Vec<(&str, Id)> = req
        .opts
        .initial_bindings
        .iter()
        .map(|(name, term)| (name.as_str(), ctx.intern_outside_term(term)))
        .collect();
    let mut initial_store: Vec<Option<Option<Id>>> = vec![None; bound_ids.len()];
    ctx.check()?;

    let compiled_delete = compile_delete_template(&ctx, delete, &bound_ids);
    let mut compiled_insert = compile_insert_template(&ctx, insert, &bound_ids);

    let has_initial_bnode = req
        .opts
        .initial_bindings
        .iter()
        .any(|(_, t)| term_contains_bnode(t));
    // Stream inserts directly when DELETE and INSERT cannot overlap; otherwise stream all
    // deletes immediately and buffer only the insert quads under `ctx` memory admission so
    // delete-before-insert semantics (SPARQL 1.1 Update §3.1.3) hold across all solutions.
    let stream_inserts = compiled_delete.is_empty()
        || compiled_insert.quads.is_empty()
        || templates_are_disjoint(
            &ctx,
            &compiled_delete,
            &compiled_insert,
            !has_initial_bnode && !ctx.calls_extensions,
        );

    let access = req.opts.graphs.as_deref();
    let check_graph = |g: Option<Id>| -> Result<()> {
        match (access, g) {
            (Some(a), Some(g)) => check_graph_id(a, &ctx, g),
            _ => Ok(()),
        }
    };

    // A blank node the WHERE clause minted (BNODE(), a SERVICE result) is not in the
    // store: inserting it makes a new stored node, the same one wherever the operation
    // inserts it, and never one that exists already.
    let mut minted = Minted::default();
    let minted_charge = ctx.charge(0)?;
    let mut last_minted_cap = 0usize;
    let mut pending_ins: Vec<[Id; 4]> = Vec::new();
    let pending_ins_charge = ctx.charge(0)?;
    let mut row_bnodes: Vec<Option<Id>> = vec![None; compiled_insert.num_bnode_slots];
    let mut cached_vars: Option<Vec<VarId>> = None;
    let mut col_map: Vec<Option<usize>> = Vec::new();
    let mut seen_rows = 0usize;
    let mut template_failed = false;

    let mut apply_batch = |table: &Table| -> Result<()> {
        let step = (|| -> Result<()> {
            if table.is_empty() {
                return Ok(());
            }
            req.check()?;
            ctx.check()?;
            if cached_vars.as_deref() != Some(table.vars.as_slice()) {
                col_map = table.var_map(ctx.nvars());
                cached_vars = Some(table.vars.clone());
            }
            for row in 0..table.len() {
                if seen_rows % 4096 == 4095 {
                    req.check()?;
                    ctx.check()?;
                }
                seen_rows += 1;

                for dq in &compiled_delete {
                    // A graph taken from a variable is checked for every solution,
                    // before anything else of the quad is looked up or skipped.
                    if let DeleteGraph::Var(vr) = dq.graph {
                        check_graph(resolve_var(vr, table, &col_map, row, &bound_ids))?;
                    }
                    if dq.cannot_emit && !dq.has_dynamic_triple {
                        continue;
                    }
                    let s = eval_delete_term(&ctx, &dq.subject, table, &col_map, row, &bound_ids)?;
                    let p = match dq.predicate {
                        DeleteNamed::Const(id) => id,
                        DeleteNamed::Var(vr) => resolve_var(vr, table, &col_map, row, &bound_ids),
                    };
                    let o = eval_delete_term(&ctx, &dq.object, table, &col_map, row, &bound_ids)?;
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

                if !row_bnodes.is_empty() {
                    row_bnodes.fill(None);
                }
                for iq in &compiled_insert.quads {
                    if let InsertGraph::Var(vr) = iq.graph {
                        check_graph(resolve_var(vr, table, &col_map, row, &bound_ids))?;
                    }
                    if iq.skip_eval {
                        continue;
                    }
                    let s = eval_insert_term(
                        txn,
                        &mut minted,
                        &ctx,
                        &iq.subject,
                        &mut compiled_insert.consts,
                        &compiled_insert.bnode_labels,
                        &mut row_bnodes,
                        table,
                        &col_map,
                        row,
                        &bound_ids,
                        &mut initial_store,
                    )?;
                    let o = eval_insert_term(
                        txn,
                        &mut minted,
                        &ctx,
                        &iq.object,
                        &mut compiled_insert.consts,
                        &compiled_insert.bnode_labels,
                        &mut row_bnodes,
                        table,
                        &col_map,
                        row,
                        &bound_ids,
                        &mut initial_store,
                    )?;
                    let p = match iq.predicate {
                        InsertNamed::Const(idx) => Some(compiled_insert.consts[idx].intern(txn)?),
                        InsertNamed::Var(vr) => resolve_insert_var(
                            txn,
                            &mut minted,
                            &ctx,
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
                        InsertGraph::Const(idx) => Some(compiled_insert.consts[idx].intern(txn)?),
                        InsertGraph::Var(vr) => resolve_insert_var(
                            txn,
                            &mut minted,
                            &ctx,
                            vr,
                            table,
                            &col_map,
                            row,
                            &bound_ids,
                            &mut initial_store,
                        )?,
                    };
                    if minted.0.capacity() != last_minted_cap {
                        minted_charge.resize(minted.bytes())?;
                        last_minted_cap = minted.0.capacity();
                    }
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
                    if stream_inserts {
                        if txn.insert([s, p, o, g])? {
                            stats.inserted += 1;
                        }
                    } else {
                        push_pending_insert(&mut pending_ins, &pending_ins_charge, [s, p, o, g])?;
                    }
                }
            }
            Ok(())
        })();
        if step.is_err() {
            template_failed = true;
        }
        step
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
            let (input, _) = super::exec::execute_materialized(&ctx, &node)?;
            apply_batch(&input.table)
        } else {
            super::cursor::drain(&ctx, &node, &mut apply_batch)
        }
    });
    if let Err(error) = &executed
        && !template_failed
        && ctx.calls_extensions
    {
        ctx.fail_extension(super::extensions::ScalarError::from_engine(error));
    }
    executed?;
    // Template decoders propagate decode refusals directly; re-check the context before
    // applying any deferred inserts in case another path latched a refusal or the
    // request was cancelled or timed out.
    ctx.check()?;
    req.check()?;
    stats.mem_peak_bytes = stats.mem_peak_bytes.max(ctx.mem_peak());
    for (i, q) in pending_ins.into_iter().enumerate() {
        if i % 4096 == 4095 {
            req.check()?;
        }
        if txn.insert(q)? {
            stats.inserted += 1;
        }
    }
    Ok(())
}

/// The stored blank nodes that the minted blank nodes of one operation's solutions
/// become when inserted.
#[derive(Default)]
struct Minted(FxHashMap<u64, Id>);

impl Minted {
    fn bytes(&self) -> u64 {
        (self.0.capacity() as u64).saturating_mul(std::mem::size_of::<(u64, Id)>() as u64 + 8)
    }

    /// The stored id of a blank node id: itself for a stored node, else (a node the
    /// WHERE clause minted) a new stored node, the same one for the same minted node.
    fn id(&mut self, txn: &mut WriteTxn<'_>, id: Id) -> Id {
        if id.payload() & Id::LOCAL_BNODE_BIT == 0 {
            return id;
        }
        *self
            .0
            .entry(id.payload())
            .or_insert_with(|| txn.new_bnode())
    }

    /// `t` with the minted blank nodes inside its triple terms replaced by stored ones.
    fn stored(&mut self, txn: &mut WriteTxn<'_>, t: &Term) -> Term {
        match t {
            Term::BlankNode(b) => match crate::id::parse_bnode_payload(b.as_str()) {
                Some(p) => Term::BlankNode(crate::store::bnode_for(self.id(txn, Id::bnode(p)))),
                None => t.clone(),
            },
            Term::Triple(tr) => {
                let s = match self.stored(txn, &tr.subject.clone().into()) {
                    Term::NamedNode(n) => oxrdf::NamedOrBlankNode::NamedNode(n),
                    Term::BlankNode(b) => oxrdf::NamedOrBlankNode::BlankNode(b),
                    _ => unreachable!("a subject stays a subject"),
                };
                let o = self.stored(txn, &tr.object);
                Term::Triple(Box::new(oxrdf::Triple::new(s, tr.predicate.clone(), o)))
            }
            // the labels inside a composite literal name blank nodes as the labels
            // outside it do. A label of no stored or minted node stays as it is.
            Term::Literal(l) => {
                super::cdt::relabel_literal(l, &mut |b| match crate::id::parse_bnode_payload(b) {
                    Some(p) => crate::id::bnode_label(self.id(txn, Id::bnode(p)).payload()),
                    None => b.to_string(),
                })
                .map_or_else(|| t.clone(), Term::Literal)
            }
            t => t.clone(),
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
            | GraphUpdateOperation::Create { .. } => run_op(txn, op, req, stats),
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
                let pattern = crate::sparql::rdfs::apply(&ctx, pattern);
                let mut planner = Planner::new(&ctx);
                for (name, term) in &req.opts.initial_bindings {
                    planner.bind_initial(name, term);
                }
                let node = planner.plan(&pattern, &ActiveGraph::Default, Vec::new())?;
                let ctx = ctx.into_shared();
                let plan_depth = crate::sparql::depth::check_plan(node.depth())?;
                let (input, _) = crate::sparql::depth::with_stack(plan_depth, || {
                    crate::sparql::exec::execute_materialized(&ctx, &node)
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
                                        Some(id) => to_store_id(txn, &mut minted, &ctx, id)?,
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
                                                let term = minted.stored(txn, &term);
                                                Some(txn.intern(&term)?)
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
                                Some(id) => to_store_id(txn, &mut minted, &ctx, id)?,
                                None => None,
                            },
                        };
                        let g = match &q.graph_name {
                            GraphNamePattern::DefaultGraph => Some(Id::DEFAULT_GRAPH),
                            GraphNamePattern::NamedNode(n) => {
                                Some(txn.intern(&Term::NamedNode(n.clone()))?)
                            }
                            GraphNamePattern::Variable(v) => match get(&ctx, v.as_str(), i) {
                                Some(id) => to_store_id(txn, &mut minted, &ctx, id)?,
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
        let d = compile_delete_template(&ctx, delete, &bound_ids);
        let i = compile_insert_template(&ctx, insert, &bound_ids);
        let has_init_bnode = opts
            .initial_bindings
            .iter()
            .any(|(_, t)| term_contains_bnode(t));
        templates_are_disjoint(&ctx, &d, &i, !has_init_bnode)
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
        let compiled = compile_insert_template(&ctx, insert, &[]);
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
}
