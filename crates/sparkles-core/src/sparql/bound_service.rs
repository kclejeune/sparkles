//! Automatic federated bound joins (`SERVICE` runtime key pushdown / chunked `VALUES`).
//!
//! When an ordinary constant-endpoint `SERVICE <url> { R }` is joined (inner `Join` or
//! `OPTIONAL` / `LeftJoin`) with a selective local left input `L` that shares at least one
//! join variable certainly bound by `R`, evaluating `R` independently would pull every
//! remote matching solution before joining locally.
//!
//! This module analyzes `R` for safe `VALUES` pushdown, extracts deduplicated ground key
//! tuples from `L` under the query's memory budget, sends chunked
//! `SELECT * WHERE { VALUES (?k1 ...) { ... } { R } }` requests through the existing
//! outbound / `LocalEndpoints` dispatch path, and joins the returned remote solutions back
//! with `L` using Sparkles's exact bag-multiplicity join and left-join kernels.
//!
//! # Semantic invariants
//!
//! - **Exact bag multiplicity:** Left-side join keys are deduplicated before sending so
//!   each matching remote solution is returned with its exact remote multiplicity; the
//!   local join with `L` restores `L`'s multiplicity exactly once.
//! - **Unbound left keys:** Only join variables bound in every row of `L` are pushed in
//!   `VALUES`, ensuring pushed key tuples are pairwise disjoint (preventing duplicate
//!   matches across `VALUES` rows or chunks). When every shared join variable is unbound
//!   in at least one row of `L`, execution falls back to a single un-chunked `SERVICE`
//!   request so SPARQL join compatibility (`UNDEF` matches every remote row) is preserved.
//! - **Blank-node scoping & atomicity:** Local blank nodes can never equal remote terms
//!   and are omitted from `VALUES` tuples. Single-chunk runs issue one remote request and
//!   therefore share one blank-node scope and snapshot. Multi-chunk runs abort and fall
//!   back to the single un-chunked request if any chunk response contains a blank node
//!   (including inside a nested triple term), preserving remote blank-node identity.
//! - **`SERVICE SILENT`:** Suppressible remote errors in any chunk discard partial rows
//!   from earlier chunks and produce a single empty solution (`Table::unit()`), matching
//!   atomic SPARQL 1.1 `SERVICE SILENT` semantics. Refusals (`NotPermitted`), memory/row
//!   budgets (`BudgetExceeded`), timeouts, cancellation, and exhausted outbound budgets
//!   always propagate.
//! - **Endpoint policies & variable endpoints:** Variable-endpoint `SERVICE ?ep` and
//!   service-enhancer IRIs (`loop:`, `bulk:`, `cache:`, `urn:x-arq:self`) stay on their
//!   existing planner and execution paths. All requests go through [`super::exec::fetch_within`],
//!   preserving `LocalEndpoints`, SSRF/allowlist checks, timeouts, and `RequestBudget`.

use super::ctx::{Charge, Ctx, TermKind};
use super::expr::Expr;
use super::plan::{Kind, Node, PathEnd, join_est};
use super::table::{Table, VarId};
use crate::error::{Error, Result};
use crate::id::Id;
use oxrdf::{NamedNode, Term, Variable};
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::{Expression, Function, GraphPattern};
use spargebra::term::GroundTerm;
use std::mem::size_of;

/// Maximum planned left-side estimated row count for automatic bound-join admission.
pub(super) const MAX_PLAN_EST_KEYS: f64 = 50_000.0;

/// Maximum distinct ground key tuples sent via chunked `VALUES` at runtime.
/// Exceeding this cap falls back cleanly to a single un-chunked `SERVICE` request.
pub(super) const MAX_RUNTIME_DISTINCT_KEYS: usize = 4_096;

/// Target serialized-term byte ceiling per `VALUES` chunk (at least 1 tuple per chunk).
const MAX_CHUNK_BYTES: usize = 64 * 1024;

/// Internal sentinel message used to unwind `fetch_within` early when a multi-chunk
/// response produces a blank node and must fall back to a single un-chunked request.
const BNODE_FALLBACK_SENTINEL: &str = "\0sparkles-bound-service-bnode-fallback";

/// Eligibility metadata attached to a plain constant-endpoint `Kind::Service` leaf.
#[derive(Clone, Debug)]
pub struct BoundTemplate {
    /// Constant remote endpoint IRI.
    pub endpoint: NamedNode,
    /// Inner pattern with planner-time constant substitutions already applied.
    pub inner: GraphPattern,
    /// Variables projected by the `SERVICE` leaf (same order as `Node::vars`).
    pub service_vars: Vec<VarId>,
    /// Variables certainly bound by every solution of `inner` and not risky in filters.
    pub certain_vars: Vec<VarId>,
    /// Variables referenced by a filter in `inner` where they are not certainly bound.
    pub risky_vars: Vec<VarId>,
}

/// Physical operator specification for [`Kind::BoundService`].
#[derive(Clone)]
pub struct BoundServiceSpec {
    /// Constant endpoint IRI.
    pub endpoint: NamedNode,
    /// Whether `SERVICE SILENT` is active.
    pub silent: bool,
    /// Inner algebra pattern (already has planner-time constant substitutions applied).
    pub inner: GraphPattern,
    /// Un-chunked fallback query (`SELECT * WHERE { <inner> }`).
    pub fallback_query: String,
    /// Variables of the `SERVICE` leaf itself.
    pub service_vars: Vec<VarId>,
    /// Shared join variables eligible for `VALUES` pushdown (sorted, deduplicated).
    pub join_keys: Vec<VarId>,
    /// `true` for `OPTIONAL { SERVICE ... }` (`LeftJoin`), `false` for inner `Join`.
    pub optional: bool,
    /// Optional `LeftJoin` filter expression (`OPTIONAL { SERVICE ... FILTER(...) }`).
    pub optional_expr: Option<Expr>,
}

/// Reason a planned `BoundService` fell back to the single un-chunked `SERVICE` query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FallbackReason {
    UnboundJoinKey,
    TripleTermKey,
    KeyCapExceeded,
    BlankNodeAcrossChunks,
}

impl FallbackReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::UnboundJoinKey => "unbound join key",
            Self::TripleTermKey => "triple-term join key",
            Self::KeyCapExceeded => "distinct key cap exceeded",
            Self::BlankNodeAcrossChunks => "blank node across multiple chunks",
        }
    }
}

/// Execution telemetry reported in EXPLAIN notes and counters.
#[derive(Clone, Debug, Default)]
pub(super) struct BoundServiceStats {
    pub distinct_keys: usize,
    pub chunks: usize,
    pub requests: usize,
    pub remote_rows: usize,
    pub fallback: Option<FallbackReason>,
}

impl BoundServiceStats {
    pub(super) fn note(&self) -> String {
        match self.fallback {
            Some(reason) => format!(
                "[fallback ({}): {} requests, {} remote rows]",
                reason.as_str(),
                self.requests,
                self.remote_rows
            ),
            None => format!(
                "[bound join: {} distinct keys, {} chunks, {} requests, {} remote rows]",
                self.distinct_keys, self.chunks, self.requests, self.remote_rows
            ),
        }
    }

    pub(super) fn counters(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut c = serde_json::Map::new();
        c.insert("boundServiceKeys".into(), self.distinct_keys.into());
        c.insert("boundServiceChunks".into(), self.chunks.into());
        c.insert("boundServiceRequests".into(), self.requests.into());
        c.insert("boundServiceRemoteRows".into(), self.remote_rows.into());
        if let Some(reason) = self.fallback {
            c.insert("boundServiceFallback".into(), reason.as_str().into());
        }
        c
    }
}

// --------------------------------------------------------------- eligibility ------

/// Returns `true` if `expr` contains `NOW()` or an `EXISTS` subquery (which may observe
/// non-atomic time across chunks or correlate with outer bindings).
fn expr_disallowed(expr: &Expression) -> bool {
    use Expression as E;
    match expr {
        E::FunctionCall(Function::Now, _) | E::Exists(_) => true,
        E::FunctionCall(_, args) | E::Coalesce(args) => args.iter().any(expr_disallowed),
        E::Or(a, b)
        | E::And(a, b)
        | E::Equal(a, b)
        | E::SameTerm(a, b)
        | E::Greater(a, b)
        | E::GreaterOrEqual(a, b)
        | E::Less(a, b)
        | E::LessOrEqual(a, b)
        | E::Add(a, b)
        | E::Subtract(a, b)
        | E::Multiply(a, b)
        | E::Divide(a, b) => expr_disallowed(a) || expr_disallowed(b),
        E::UnaryPlus(a) | E::UnaryMinus(a) | E::Not(a) => expr_disallowed(a),
        E::In(a, bs) => expr_disallowed(a) || bs.iter().any(expr_disallowed),
        E::If(a, b, c) => expr_disallowed(a) || expr_disallowed(b) || expr_disallowed(c),
        E::NamedNode(_) | E::Literal(_) | E::Variable(_) | E::Bound(_) => false,
    }
}

/// Checks recursively whether `gp` contains any disallowed filter expression.
fn pattern_disallowed(gp: &GraphPattern) -> bool {
    use GraphPattern as GP;
    match gp {
        GP::Filter { expr, inner } => expr_disallowed(expr) || pattern_disallowed(inner),
        GP::Join { left, right } => pattern_disallowed(left) || pattern_disallowed(right),
        GP::Graph { inner, .. } => pattern_disallowed(inner),
        GP::Bgp { .. } | GP::Path { .. } => false,
        // All other algebra forms are rejected by `exists::certain`.
        _ => true,
    }
}

/// Analyze a plain constant-endpoint `SERVICE` leaf for bound-join eligibility.
///
/// Returns `Some(BoundTemplate)` only when `inner` belongs to the conjunctive fragment
/// admitted by [`super::exists::certain`] without `NOW()` or nested `EXISTS`, and binds
/// at least one non-risky variable certainly.
pub(super) fn template(
    ctx: &Ctx,
    endpoint: &NamedNode,
    inner: &GraphPattern,
    service_vars: &[VarId],
) -> Option<Box<BoundTemplate>> {
    if !ctx.opt.bound_service || service_vars.is_empty() || pattern_disallowed(inner) {
        return None;
    }
    let mut risky = FxHashSet::default();
    let certain_set = super::exists::certain(ctx, inner, &mut risky).ok()?;
    let mut certain_vars: Vec<VarId> = service_vars
        .iter()
        .copied()
        .filter(|v| certain_set.contains(v) && !risky.contains(v))
        .collect();
    certain_vars.sort_unstable();
    certain_vars.dedup();
    if certain_vars.is_empty() {
        return None;
    }
    let mut risky_vars: Vec<VarId> = risky.into_iter().collect();
    risky_vars.sort_unstable();
    Some(Box::new(BoundTemplate {
        endpoint: endpoint.clone(),
        inner: inner.clone(),
        service_vars: service_vars.to_vec(),
        certain_vars,
        risky_vars,
    }))
}

/// Shared join variables between `left` and a `BoundTemplate` that are safe to push in
/// `VALUES`.
fn eligible_keys(left: &Node, tpl: &BoundTemplate) -> Vec<VarId> {
    let mut keys: Vec<VarId> = tpl
        .certain_vars
        .iter()
        .copied()
        .filter(|v| left.vars.contains(v) && !tpl.risky_vars.contains(v))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

// ----------------------------------------------------------------- planning ------

/// Count connected components among a list of variable sets (leaves sharing at least one
/// `VarId` belong to the same component).
fn connected_components(leaf_vars: &[&[VarId]]) -> usize {
    let n = leaf_vars.len();
    if n <= 1 {
        return n;
    }
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let mut owner: FxHashMap<VarId, usize> = FxHashMap::default();
    for (i, vars) in leaf_vars.iter().enumerate() {
        for &v in *vars {
            if let Some(&prev) = owner.get(&v) {
                let ra = find(&mut parent, prev);
                let rb = find(&mut parent, i);
                if ra != rb {
                    parent[rb] = ra;
                }
            } else {
                owner.insert(v, i);
            }
        }
    }
    let mut roots = FxHashSet::default();
    for i in 0..n {
        roots.insert(find(&mut parent, i));
    }
    roots.len()
}

/// Extract eligible `Kind::Service` leaves from a join group's `leaves` so they can be
/// attached as [`Kind::BoundService`] after local joins and filters have narrowed the
/// left-side bindings.
///
/// A `SERVICE` leaf is extracted only when:
/// 1. At least one non-service item exists in the group;
/// 2. Removing the `SERVICE` does not increase the number of connected components among
///    the remaining `leaves` (preventing new Cartesian products);
/// 3. The `SERVICE` shares at least one certain non-risky variable with the remaining
///    group (including earlier extracted services in a federated chain).
pub(super) fn extract_bound_services(
    ctx: &Ctx,
    leaves: &mut Vec<Vec<Node>>,
    extra_vars: &FxHashSet<VarId>,
) -> Vec<Node> {
    if !ctx.opt.bound_service || leaves.is_empty() {
        return Vec::new();
    }
    let is_eligible_svc = |opt: &[Node]| -> bool {
        opt.len() == 1
            && matches!(
                &opt[0].kind,
                Kind::Service {
                    endpoint: PathEnd::Const(_),
                    bound: Some(_),
                    ..
                }
            )
    };
    if !leaves.iter().any(|l| is_eligible_svc(l)) {
        return Vec::new();
    }
    // Never extract every leaf when there are no other items in the group.
    let non_service_count = leaves.iter().filter(|l| !is_eligible_svc(l)).count();
    if non_service_count == 0 && extra_vars.is_empty() {
        return Vec::new();
    }

    let mut extracted = Vec::new();
    loop {
        let base_vars: Vec<&[VarId]> = leaves.iter().map(|l| l[0].vars.as_slice()).collect();
        let base_components = connected_components(&base_vars);
        let mut picked = None;
        for (idx, opt) in leaves.iter().enumerate() {
            if !is_eligible_svc(opt) {
                continue;
            }
            if leaves.len() <= 1 && extra_vars.is_empty() {
                continue;
            }
            let Kind::Service {
                bound: Some(tpl), ..
            } = &opt[0].kind
            else {
                continue;
            };
            // Check that removing `idx` does not disconnect the remaining leaves.
            let remaining_vars: Vec<&[VarId]> = leaves
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != idx)
                .map(|(_, l)| l[0].vars.as_slice())
                .collect();
            let remaining_components = connected_components(&remaining_vars);
            if remaining_components > base_components {
                continue;
            }
            // Check that at least one certain non-risky variable is bound by the
            // remaining leaves or extra group items (paths/unpacks/dependent).
            let shares_var = tpl.certain_vars.iter().any(|v| {
                !tpl.risky_vars.contains(v)
                    && (extra_vars.contains(v) || remaining_vars.iter().any(|rv| rv.contains(v)))
            });
            if shares_var {
                picked = Some(idx);
                break;
            }
        }
        match picked {
            Some(idx) => {
                let mut group = leaves.remove(idx);
                extracted.push(group.remove(0));
            }
            None => break,
        }
    }
    extracted
}

/// Build a [`Kind::BoundService`] plan node for either an inner join (`optional = false`)
/// or an `OPTIONAL` / `LeftJoin` (`optional = true`).
fn build_bound_node(
    ctx: &Ctx,
    left: Node,
    service: Node,
    optional: bool,
    optional_expr: Option<Expr>,
) -> std::result::Result<Node, Box<(Node, Node, Option<Expr>)>> {
    if !ctx.opt.bound_service
        || left.is_empty()
        || !left.est.is_finite()
        || left.est > MAX_PLAN_EST_KEYS
    {
        return Err(Box::new((left, service, optional_expr)));
    }
    let Kind::Service {
        endpoint: PathEnd::Const(_),
        bound: Some(ref tpl),
        ..
    } = service.kind
    else {
        return Err(Box::new((left, service, optional_expr)));
    };
    let join_keys = eligible_keys(&left, tpl);
    if join_keys.is_empty() {
        return Err(Box::new((left, service, optional_expr)));
    }
    let r_est = service.est.max(1.0);
    let est = if optional {
        join_est(&left, &service, &join_keys).max(left.est).max(1.0)
    } else {
        join_est(&left, &service, &join_keys).max(1.0)
    };
    let service_dist = service.dist;
    let Kind::Service {
        query: fallback_query,
        silent,
        bound: Some(tpl),
        ..
    } = service.kind
    else {
        unreachable!();
    };
    let mut vars = left.vars.clone();
    for &v in &tpl.service_vars {
        if !vars.contains(&v) {
            vars.push(v);
        }
    }
    let certain = left.certain.clone();
    let chunk_size = ctx
        .outbound
        .service_bulk_size
        .clamp(1, ctx.outbound.service_bulk_max.max(1)) as f64;
    let chunks = (left.est.max(1.0) / chunk_size).ceil().max(1.0);
    let cost = left.cost + chunks * 1_000.0 + est.min(r_est);
    let dist = vars
        .iter()
        .map(|v| {
            let d = left
                .dist
                .get(v)
                .or_else(|| service_dist.get(v))
                .copied()
                .unwrap_or(est);
            (*v, d.min(est))
        })
        .collect();
    let key_text = join_keys
        .iter()
        .map(|k| format!("?{}", ctx.var_name(*k)))
        .collect::<Vec<_>>()
        .join(" ");
    let desc = format!(
        "{}SERVICE{} <{}> bound on {key_text}",
        if optional { "OPTIONAL " } else { "" },
        if silent { " SILENT" } else { "" },
        tpl.endpoint.as_str(),
    );
    let spec = BoundServiceSpec {
        endpoint: tpl.endpoint,
        silent,
        inner: tpl.inner,
        fallback_query,
        service_vars: tpl.service_vars,
        join_keys,
        optional,
        optional_expr,
    };
    Ok(Node {
        kind: Kind::BoundService(Box::new(spec)),
        children: vec![left],
        vars,
        certain,
        sorted: Vec::new(),
        est,
        cost,
        dist,
        desc,
    })
}

/// Try to plan `OPTIONAL { SERVICE ... }` (`LeftJoin`) as a [`Kind::BoundService`].
/// Returns `Err((left, right, expr))` unchanged when ineligible.
pub(super) fn try_plan_left_join(
    ctx: &Ctx,
    left: Node,
    right: Node,
    expr: Option<Expr>,
) -> std::result::Result<Node, Box<(Node, Node, Option<Expr>)>> {
    build_bound_node(ctx, left, right, true, expr)
}

/// Pick the next extracted `SERVICE` from `pending` that can bind on `result`'s variables
/// (preferring services whose join keys are certain in `result`), or fall back to an
/// ordinary join when no eligible binding exists or `result.est` exceeds the cap.
pub(super) fn attach_next_join(ctx: &Ctx, result: Node, pending: &mut Vec<Node>) -> Node {
    // Prefer a service that shares at least one *certain* variable of `result`.
    let pick = pending
        .iter()
        .position(|svc| {
            let Kind::Service {
                bound: Some(tpl), ..
            } = &svc.kind
            else {
                return false;
            };
            eligible_keys(&result, tpl)
                .iter()
                .any(|k| result.certain.contains(k))
        })
        .or_else(|| {
            pending.iter().position(|svc| {
                let Kind::Service {
                    bound: Some(tpl), ..
                } = &svc.kind
                else {
                    return false;
                };
                !eligible_keys(&result, tpl).is_empty()
            })
        })
        .unwrap_or(0);
    let svc = pending.remove(pick);
    match build_bound_node(ctx, result, svc, false, None) {
        Ok(bound) => bound,
        Err(fallback) => {
            let (left, right, _) = *fallback;
            super::plan::join(left, right, ctx)
        }
    }
}

// ------------------------------------------------------------ query rewriting ----

/// Build a standard SPARQL 1.1 `VALUES` bound-join query for one chunk of ground key tuples:
///
/// ```sparql
/// SELECT * WHERE { VALUES ( ?k1 ?k2 ) { ( <urn:a> "1"^^xsd:integer ) ... } { <inner> } }
/// ```
pub(super) fn build_values_query(
    inner: &GraphPattern,
    key_names: &[String],
    tuples: &[Vec<Term>],
) -> Result<String> {
    let variables: Vec<Variable> = key_names.iter().map(Variable::new_unchecked).collect();
    let mut bindings = Vec::with_capacity(tuples.len());
    for tuple in tuples {
        let mut row = Vec::with_capacity(tuple.len());
        for term in tuple {
            let gt = match term {
                Term::NamedNode(n) => GroundTerm::NamedNode(n.clone()),
                Term::Literal(l) => GroundTerm::Literal(l.clone()),
                _ => {
                    return Err(Error::invalid(
                        "bound SERVICE VALUES tuple contains a non-ground term",
                    ));
                }
            };
            row.push(Some(gt));
        }
        bindings.push(row);
    }
    let values = GraphPattern::Values {
        variables,
        bindings,
    };
    Ok(format!("SELECT * WHERE {{ {values} {{ {inner} }} }}"))
}

// ----------------------------------------------------------------- execution -----

/// Returns `true` if `term` is a blank node or a triple term containing a blank node.
fn contains_bnode(term: &Term) -> bool {
    match term {
        Term::BlankNode(_) => true,
        Term::Triple(t) => {
            matches!(t.subject, oxrdf::NamedOrBlankNode::BlankNode(_)) || contains_bnode(&t.object)
        }
        Term::NamedNode(_) | Term::Literal(_) => false,
    }
}

/// Whether `err` may be suppressed into `Table::unit()` under `SERVICE SILENT`.
/// Refusals, memory/row budgets, timeouts, cancellation, and exhausted outbound budgets
/// always propagate.
fn is_suppressible(ctx: &Ctx, err: &Error) -> bool {
    if matches!(
        err,
        Error::NotPermitted(_) | Error::BudgetExceeded(_) | Error::Timeout | Error::Cancelled
    ) {
        return false;
    }
    if ctx.outbound_budget.remaining_time().is_zero() {
        return false;
    }
    if super::extensions::is_unconfigured(err) {
        return false;
    }
    if matches!(
        err,
        Error::Component(component)
            if component
                .source
                .as_ref()
                .and_then(|s| s.downcast_ref::<sparkles_budget::ParentRefused>())
                .is_some()
    ) {
        return false;
    }
    true
}

/// Estimated serialized length in SPARQL `VALUES` syntax for chunk byte capping.
fn estimated_serialized_bytes(term: &Term) -> usize {
    match term {
        Term::NamedNode(n) => n.as_str().len() + 3,
        Term::Literal(l) => {
            l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len) + 8
        }
        _ => 16,
    }
}

/// Retained memory bytes of a ground `Vec<Term>` for `QueryPool` charging.
fn tuple_retained_bytes(terms: &[Term]) -> u64 {
    let vec_slots = std::mem::size_of_val(terms) as u64;
    let payload: u64 = terms
        .iter()
        .map(|t| super::output::term_bytes(t).unwrap_or(u64::MAX / 4))
        .sum();
    vec_slots.saturating_add(payload)
}

/// Partition `tuples` into chunks bounded by both `chunk_size` and `MAX_CHUNK_BYTES`.
fn partition_chunks(
    tuples: &[(Vec<Term>, usize)],
    chunk_size: usize,
) -> Vec<std::ops::Range<usize>> {
    let max_tuples = chunk_size.max(1);
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < tuples.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < tuples.len() && (end - start) < max_tuples {
            let next_bytes = tuples[end].1;
            if end > start && bytes.saturating_add(next_bytes) > MAX_CHUNK_BYTES {
                break;
            }
            bytes = bytes.saturating_add(next_bytes);
            end += 1;
        }
        ranges.push(start..end);
        start = end;
    }
    ranges
}

/// Join `left` with fetched `remote` rows according to `spec.optional` and project to
/// `out_vars`, restoring exact left-side bag multiplicity.
fn finish_join(
    ctx: &Ctx,
    spec: &BoundServiceSpec,
    left: &Table,
    remote: &Table,
    out_vars: &[VarId],
) -> Result<Table> {
    if spec.optional {
        let mut note = None;
        let joined =
            super::exec::left_join(ctx, left, remote, spec.optional_expr.as_ref(), &mut note)?;
        Ok(joined.project(out_vars))
    } else if remote.is_empty() {
        Ok(Table::empty(out_vars.to_vec()))
    } else {
        let joined = super::exec::join_tables(ctx, left, remote, &[], false)?;
        Ok(joined.project(out_vars))
    }
}

/// Enforce endpoint security policies even when all left-side keys were blank nodes and
/// zero HTTP queries need to be sent.
fn check_endpoint_policy_without_fetch(ctx: &Ctx, spec: &BoundServiceSpec) -> Result<bool> {
    if let Some(local) = ctx
        .local_endpoints
        .as_ref()
        .and_then(|l| l.resolve(spec.endpoint.as_str()))
    {
        return match local {
            Ok(_) => Ok(false),
            Err(e) if spec.silent && is_suppressible(ctx, &e) => Ok(true),
            Err(e) => Err(e),
        };
    }
    match ctx.outbound.check_url(spec.endpoint.as_str()) {
        Ok(_) => Ok(false),
        Err(f) => {
            let err = f.into_error(&format!("SERVICE <{}>", spec.endpoint.as_str()), |m| {
                Error::Service(format!("<{}>: {m}", spec.endpoint.as_str()))
            });
            if spec.silent && is_suppressible(ctx, &err) {
                Ok(true)
            } else {
                Err(err)
            }
        }
    }
}

/// Execute the single un-chunked fallback `SERVICE` query and join with `left`.
fn execute_fallback(
    ctx: &Ctx,
    spec: &BoundServiceSpec,
    left: &Table,
    out_vars: &[VarId],
    reason: FallbackReason,
) -> Result<(Table, BoundServiceStats)> {
    let mut stats = BoundServiceStats {
        requests: 1,
        fallback: Some(reason),
        ..BoundServiceStats::default()
    };
    let service_var_names: Vec<String> =
        spec.service_vars.iter().map(|v| ctx.var_name(*v)).collect();
    let remote_charge = ctx.charge(0)?;
    let mut remote = Table::new(spec.service_vars.clone());
    let mut bnodes = FxHashMap::default();
    let mut row_buf = vec![Id::UNDEF; spec.service_vars.len()];

    let fetched = super::exec::fetch_within(
        ctx,
        &spec.endpoint,
        &spec.fallback_query,
        None,
        &mut |sol| {
            ctx.check()?;
            for (slot, name) in row_buf.iter_mut().zip(&service_var_names) {
                *slot = sol
                    .get(name.as_str())
                    .map_or(Id::UNDEF, |term| ctx.intern_remote_term(term, &mut bnodes));
            }
            ctx.check()?;
            let next_len = remote.len() + 1;
            ctx.check_output(next_len, remote.width())?;
            remote_charge.resize(super::ctx::table_bytes(next_len, remote.width()))?;
            remote.push_row(&row_buf);
            Ok(())
        },
    );

    match fetched {
        Ok(()) => {
            stats.remote_rows = remote.len();
        }
        Err(e) if spec.silent && is_suppressible(ctx, &e) => {
            remote = Table::unit();
            remote_charge.resize(0)?;
            stats.remote_rows = 0;
        }
        Err(e) => return Err(e),
    }

    let out = finish_join(ctx, spec, left, &remote, out_vars)?;
    drop(remote);
    drop(remote_charge);
    Ok((out, stats))
}

/// Execute a [`BoundServiceSpec`] over materialized left-side rows `left`.
pub(super) fn execute(
    ctx: &Ctx,
    spec: &BoundServiceSpec,
    left: &Table,
    out_vars: &[VarId],
) -> Result<(Table, BoundServiceStats)> {
    super::enhancer::check_allowed(ctx)?;
    ctx.check()?;

    if left.is_empty() {
        return Ok((
            Table::empty(out_vars.to_vec()),
            BoundServiceStats::default(),
        ));
    }

    // Select join variables that are bound in *every* row of `left`.
    // Pushing only always-bound keys guarantees pairwise-disjoint VALUES tuples,
    // while leaving any partially-unbound shared variable to the exact local join.
    let mut active_keys: Vec<(VarId, usize)> = Vec::new();
    for &v in &spec.join_keys {
        let Some(col) = left.col_of(v) else {
            continue;
        };
        if left.cols[col].iter().all(|id| !id.is_undef()) {
            active_keys.push((v, col));
        }
    }
    if active_keys.is_empty() {
        return execute_fallback(ctx, spec, left, out_vars, FallbackReason::UnboundJoinKey);
    }

    // Deduplicate ground key tuples under `QueryPool` memory charging.
    let key_charge: Charge<'_> = ctx.charge(0)?;
    let width = active_keys.len();
    let mut seen_ids: FxHashSet<Vec<Id>> = FxHashSet::default();
    let mut seen_terms: FxHashSet<Vec<Term>> = FxHashSet::default();
    let mut tuples: Vec<(Vec<Term>, usize)> = Vec::new();
    let mut id_buf: Vec<Id> = Vec::with_capacity(width);

    let id_entry_bytes = (width * size_of::<Id>() + size_of::<Vec<Id>>() + 16) as u64;
    let term_slot_bytes = (size_of::<Vec<Term>>() + size_of::<(Vec<Term>, usize)>() + 16) as u64;

    for row_idx in 0..left.len() {
        if row_idx.is_multiple_of(1024) {
            ctx.check()?;
        }
        id_buf.clear();
        let mut skip_bnode = false;
        for &(_, col) in &active_keys {
            let id = left.cols[col][row_idx];
            match ctx.kind(id) {
                TermKind::BNode => {
                    skip_bnode = true;
                    break;
                }
                TermKind::Triple => {
                    drop(key_charge);
                    return execute_fallback(
                        ctx,
                        spec,
                        left,
                        out_vars,
                        FallbackReason::TripleTermKey,
                    );
                }
                TermKind::Iri | TermKind::Literal => id_buf.push(id),
                TermKind::None => {
                    drop(key_charge);
                    return execute_fallback(
                        ctx,
                        spec,
                        left,
                        out_vars,
                        FallbackReason::UnboundJoinKey,
                    );
                }
            }
        }
        if skip_bnode || seen_ids.contains(&id_buf) {
            continue;
        }
        if tuples.len() >= MAX_RUNTIME_DISTINCT_KEYS {
            drop(key_charge);
            return execute_fallback(ctx, spec, left, out_vars, FallbackReason::KeyCapExceeded);
        }
        key_charge.add(id_entry_bytes)?;
        seen_ids.insert(id_buf.clone());

        let mut terms: Vec<Term> = Vec::with_capacity(width);
        let mut serialized = 4usize;
        let mut decoded_bnode = false;
        for &id in &id_buf {
            ctx.check()?;
            match ctx.term_checked_into(id, &key_charge)? {
                Some(t @ (Term::NamedNode(_) | Term::Literal(_))) => {
                    serialized = serialized.saturating_add(estimated_serialized_bytes(&t));
                    terms.push(t);
                }
                Some(Term::BlankNode(_)) => {
                    decoded_bnode = true;
                    break;
                }
                Some(Term::Triple(_)) => {
                    drop(key_charge);
                    return execute_fallback(
                        ctx,
                        spec,
                        left,
                        out_vars,
                        FallbackReason::TripleTermKey,
                    );
                }
                None => {
                    drop(key_charge);
                    return execute_fallback(
                        ctx,
                        spec,
                        left,
                        out_vars,
                        FallbackReason::UnboundJoinKey,
                    );
                }
            }
        }
        if decoded_bnode || seen_terms.contains(&terms) {
            continue;
        }
        let extra_bytes = tuple_retained_bytes(&terms).saturating_add(term_slot_bytes);
        key_charge.add(extra_bytes)?;
        seen_terms.insert(terms.clone());
        tuples.push((terms, serialized));
    }

    // Drop the hash sets now that deduplication is complete; keep `tuples` and `key_charge`
    // charged until chunks have been built and sent.
    drop(seen_ids);
    drop(seen_terms);

    // All left rows had blank-node join keys: zero remote solutions can match, but
    // endpoint security policies must still be enforced.
    if tuples.is_empty() {
        drop(tuples);
        drop(key_charge);
        let silent_unit = check_endpoint_policy_without_fetch(ctx, spec)?;
        let remote = if silent_unit {
            Table::unit()
        } else {
            Table::empty(spec.service_vars.clone())
        };
        let out = finish_join(ctx, spec, left, &remote, out_vars)?;
        return Ok((out, BoundServiceStats::default()));
    }

    let chunk_size = ctx
        .outbound
        .service_bulk_size
        .clamp(1, ctx.outbound.service_bulk_max.max(1));
    let chunk_ranges = partition_chunks(&tuples, chunk_size);
    let multi_chunk = chunk_ranges.len() > 1;

    let mut stats = BoundServiceStats {
        distinct_keys: tuples.len(),
        ..BoundServiceStats::default()
    };

    let key_names: Vec<String> = active_keys.iter().map(|(v, _)| ctx.var_name(*v)).collect();
    let service_var_names: Vec<String> =
        spec.service_vars.iter().map(|v| ctx.var_name(*v)).collect();

    let remote_charge = ctx.charge(0)?;
    let mut remote = Table::new(spec.service_vars.clone());
    let mut bnodes = FxHashMap::default();
    let mut row_buf = vec![Id::UNDEF; spec.service_vars.len()];

    for range in chunk_ranges {
        ctx.check()?;
        let chunk_tuples: Vec<Vec<Term>> = tuples[range].iter().map(|(t, _)| t.clone()).collect();
        let query = build_values_query(&spec.inner, &key_names, &chunk_tuples)?;
        let query_charge = ctx.charge(query.capacity() as u64)?;
        drop(chunk_tuples);

        stats.chunks += 1;
        stats.requests += 1;
        let mut saw_bnode_multi_chunk = false;

        let fetched = super::exec::fetch_within(ctx, &spec.endpoint, &query, None, &mut |sol| {
            ctx.check()?;
            for (slot, name) in row_buf.iter_mut().zip(&service_var_names) {
                match sol.get(name.as_str()) {
                    Some(term) => {
                        if multi_chunk && contains_bnode(term) {
                            saw_bnode_multi_chunk = true;
                            return Err(Error::Service(BNODE_FALLBACK_SENTINEL.into()));
                        }
                        *slot = ctx.intern_remote_term(term, &mut bnodes);
                    }
                    None => *slot = Id::UNDEF,
                }
            }
            ctx.check()?;
            let next_len = remote.len() + 1;
            ctx.check_output(next_len, remote.width())?;
            remote_charge.resize(super::ctx::table_bytes(next_len, remote.width()))?;
            remote.push_row(&row_buf);
            stats.remote_rows += 1;
            Ok(())
        });

        drop(query_charge);
        drop(query);

        match fetched {
            Ok(()) => {}
            Err(_) if saw_bnode_multi_chunk => {
                drop(remote);
                drop(remote_charge);
                drop(tuples);
                drop(key_charge);
                return execute_fallback(
                    ctx,
                    spec,
                    left,
                    out_vars,
                    FallbackReason::BlankNodeAcrossChunks,
                );
            }
            Err(e) if spec.silent && is_suppressible(ctx, &e) => {
                // Atomic SERVICE SILENT failure: discard any partial rows from earlier
                // chunks and yield a single empty solution.
                remote = Table::unit();
                remote_charge.resize(0)?;
                stats.remote_rows = 0;
                break;
            }
            Err(e) => return Err(e),
        }
    }

    // Release key-dedup allocations before materializing the final join output.
    drop(tuples);
    drop(key_charge);

    let out = finish_join(ctx, spec, left, &remote, out_vars)?;
    drop(remote);
    drop(remote_charge);
    Ok((out, stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::ctx::Ctx;
    use crate::store::{Store, StoreOptions};
    use oxrdf::Literal;

    fn parse_service_inner(body: &str) -> GraphPattern {
        let q = format!("SELECT * WHERE {{ SERVICE <http://example.org/sparql> {{ {body} }} }}");
        let parsed = spargebra::SparqlParser::new().parse_query(&q).unwrap();
        let spargebra::Query::Select { pattern, .. } = parsed else {
            unreachable!();
        };
        let mut found = None;
        let _ = super::super::walk::visit_graph_patterns(&pattern, |gp| {
            if let GraphPattern::Service { inner, .. } = gp {
                found.get_or_insert_with(|| (**inner).clone());
            }
            Ok::<(), ()>(())
        });
        found.expect("SERVICE pattern")
    }

    fn check_eligible(body: &str) -> Option<Box<BoundTemplate>> {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let inner = parse_service_inner(body);
        let mut names = Vec::new();
        super::super::plan::collect_pattern_vars(&inner, &mut names);
        let mut vars: Vec<VarId> = names.iter().map(|n| ctx.var(n)).collect();
        vars.sort_unstable();
        vars.dedup();
        let ep = NamedNode::new("http://example.org/sparql").unwrap();
        template(&ctx, &ep, &inner, &vars)
    }

    #[test]
    fn eligibility_admits_conjunctive_subset_and_rejects_unsafe_algebra() {
        // Eligible patterns
        let t = check_eligible("?s <urn:p> ?o").expect("plain BGP");
        assert_eq!(t.certain_vars.len(), 2);

        assert!(
            check_eligible("?s <urn:p> ?o . FILTER(?o > 5)").is_some(),
            "pure FILTER on bound var"
        );
        assert!(
            check_eligible("GRAPH <urn:g> { ?s <urn:p> ?o }").is_some(),
            "GRAPH over BGP"
        );
        assert!(
            check_eligible("?s <urn:p>+ ?o").is_some(),
            "non-zero-length path"
        );
        // Risky var in FILTER is excluded from certain_vars, while bound var remains eligible
        let t = check_eligible("?s <urn:p> ?o . FILTER(?x = 1)").expect("risky outer var");
        assert_eq!(t.certain_vars.len(), 2);
        assert_eq!(t.risky_vars.len(), 1);

        // Ineligible patterns
        assert!(
            check_eligible("?s <urn:p> ?o OPTIONAL { ?s <urn:q> ?z }").is_none(),
            "OPTIONAL inside SERVICE"
        );
        assert!(
            check_eligible("{ ?s <urn:p> ?o } UNION { ?s <urn:q> ?o }").is_none(),
            "UNION inside SERVICE"
        );
        assert!(
            check_eligible("?s <urn:p> ?o MINUS { ?s <urn:q> ?z }").is_none(),
            "MINUS inside SERVICE"
        );
        assert!(
            check_eligible("?s <urn:p> ?o BIND(?o + 1 AS ?n)").is_none(),
            "BIND inside SERVICE"
        );
        assert!(
            check_eligible("SELECT ?s (COUNT(?o) AS ?c) WHERE { ?s <urn:p> ?o } GROUP BY ?s")
                .is_none(),
            "sub-select aggregate"
        );
        assert!(
            check_eligible("SELECT ?s ?o WHERE { ?s <urn:p> ?o } LIMIT 5").is_none(),
            "sub-select LIMIT"
        );
        assert!(
            check_eligible("?s <urn:p>* ?o").is_none(),
            "zero-length path"
        );
        assert!(
            check_eligible("?s <urn:p> ?o FILTER(RAND() > 0.5)").is_none(),
            "RAND() in FILTER"
        );
        assert!(
            check_eligible("?s <urn:p> ?o FILTER(NOW() = ?o)").is_none(),
            "NOW() in FILTER"
        );
        assert!(
            check_eligible("?s <urn:p> ?o FILTER(EXISTS { ?s <urn:q> ?z })").is_none(),
            "EXISTS in FILTER"
        );
        assert!(
            check_eligible("?s <urn:p> ?o FILTER(isBlank(BNODE()))").is_none(),
            "BNODE() in FILTER"
        );
    }

    #[test]
    fn values_query_roundtrips_through_sparql_parser() {
        let inner = parse_service_inner("?s <urn:p> ?o . FILTER(?o != \"skip\")");
        let a: Term = NamedNode::new("urn:a").unwrap().into();
        let b: Term = NamedNode::new("urn:b").unwrap().into();
        let l1: Term = Literal::from(42i64).into();
        let l2: Term = Literal::new_language_tagged_literal("hello", "en")
            .unwrap()
            .into();

        let single =
            build_values_query(&inner, &["s".into()], &[vec![a.clone()], vec![b.clone()]]).unwrap();
        assert!(single.contains("VALUES"), "{single}");
        assert!(single.contains("<urn:a>"), "{single}");
        assert!(single.contains("<urn:b>"), "{single}");
        spargebra::SparqlParser::new().parse_query(&single).unwrap();

        let multi = build_values_query(
            &inner,
            &["s".into(), "o".into()],
            &[vec![a, l1], vec![b, l2]],
        )
        .unwrap();
        assert!(multi.contains("VALUES"), "{multi}");
        assert!(multi.contains("\"hello\"@en"), "{multi}");
        spargebra::SparqlParser::new().parse_query(&multi).unwrap();
    }

    #[test]
    fn connected_components_prevents_bridge_extraction() {
        // Two leaves sharing var 0 => 1 component
        assert_eq!(connected_components(&[&[0, 1], &[1, 2]]), 1);
        // Two disconnected leaves => 2 components
        assert_eq!(connected_components(&[&[0], &[1]]), 2);
        // Bridged by [0, 1] => 1 component; removing bridge yields 2 components
        assert_eq!(connected_components(&[&[0], &[0, 1], &[1]]), 1);
    }
}
