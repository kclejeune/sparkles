//! Automatic federated bound joins (`SERVICE` runtime key pushdown / single-chunk `VALUES`).
//!
//! When an ordinary constant-endpoint `SERVICE <url> { R }` is joined (inner `Join` or
//! `OPTIONAL` / `LeftJoin`) with a selective local left input `L` that shares at least one
//! join variable certainly bound by `R`, evaluating `R` independently would pull every
//! remote matching solution before joining locally.
//!
//! This module analyzes `R` for safe `VALUES` pushdown, extracts deduplicated, strictly
//! validated ground key tuples from `L` under the query's memory budget, sends a single
//! `SELECT * WHERE { VALUES (?k1 ...) { ... } { R } }` request through the existing
//! outbound / `LocalEndpoints` dispatch path, and joins the returned remote solutions back
//! with `L` using Sparkles's exact bag-multiplicity join and left-join kernels.
//!
//! # Semantic invariants
//!
//! - **Single atomic remote observation:** Automatic pushdown emits at most one `VALUES`
//!   request (bounded by `service_bulk_size` / `service_bulk_max` and a 64 KiB query-size
//!   cap). Whenever deduplicated keys exceed a single chunk, execution falls back cleanly
//!   to the single un-chunked `SERVICE` query. This guarantees single-snapshot atomicity,
//!   a single blank-node scope, and no partial-failure `SILENT` window.
//! - **Exact bag multiplicity:** Left-side join keys are deduplicated before sending so
//!   each matching remote solution is returned with its exact remote multiplicity; the
//!   local join with `L` restores `L`'s multiplicity exactly once.
//! - **Unbound left keys:** Only join variables bound in every row of `L` are pushed in
//!   `VALUES`, ensuring pushed key tuples are pairwise disjoint. When every shared join
//!   variable is unbound in at least one row of `L`, execution falls back to the single
//!   un-chunked `SERVICE` query so SPARQL join compatibility (`UNDEF` matches every remote
//!   row) is preserved.
//! - **Strict SPARQL 1.1 key validation:** Every IRI, literal datatype IRI, and language
//!   tag is validated against SPARQL 1.1 syntax before formatting into `VALUES`; invalid
//!   lenient IRIs, triple-term keys, and SPARQL 1.2 directional literals (`@en--rtl`) fall
//!   back cleanly to the un-chunked `SERVICE` query without injecting or emitting
//!   unsupported syntax.
//! - **Blank nodes & endpoint policy parity:** Local blank nodes are omitted from `VALUES`
//!   tuples; if all left keys are blank nodes, execution falls back to the un-chunked
//!   `SERVICE` request so full `OutboundPolicy` (DNS/IP) checks and `SERVICE SILENT`
//!   unit-solution semantics match ordinary `SERVICE` execution.
//! - **Cursor & work accounting parity:** Streaming cursor execution preserves
//!   `cursor/service.rs` strict late-head JSON refusal, `svcread` byte metering, and
//!   `LocalEndpoints` `call_cursor` memory-parent accounting. Staged remote rows are
//!   charged by actual column capacity and counted in `ctx.rows_produced`.

use super::ctx::{Charge, Ctx, TermKind};
use super::cursor::{CursorOptions, FallbackPolicy};
use super::exec::{LocalCall, Meter, RemoteAnswer, ServiceSolution};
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
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Maximum planned left-side estimated row count for automatic bound-join admission.
pub(super) const MAX_PLAN_EST_KEYS: f64 = 50_000.0;

/// Target serialized-term byte ceiling for the single `VALUES` request.
const MAX_CHUNK_BYTES: usize = 64 * 1024;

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
    UnsupportedKeyTerm,
    BlankNodeKeys,
    ExceedsSingleChunk,
}

impl FallbackReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::UnboundJoinKey => "unbound join key",
            Self::TripleTermKey => "triple-term join key",
            Self::UnsupportedKeyTerm => "unsupported key term",
            Self::BlankNodeKeys => "all left keys are blank nodes",
            Self::ExceedsSingleChunk => "distinct keys exceed single VALUES chunk",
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

// --------------------------------------------------------------- validation ------

/// Validate `iri` against the SPARQL 1.1 `IRIREF` production:
/// `IRIREF ::= '<' ([^<>"{}|^`\]-[#x00-#x20])* '>'`, plus rejecting DEL and whitespace.
pub(super) fn is_valid_sparql_iriref(iri: &str) -> bool {
    !iri.is_empty()
        && iri.chars().all(|c| {
            c > '\u{20}'
                && c != '\u{7F}'
                && !c.is_whitespace()
                && !matches!(c, '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`' | '\\')
        })
}

/// Validate `lang` against the SPARQL 1.1 `LANGTAG` production:
/// `LANGTAG ::= '@' [a-zA-Z]+ ('-' [a-zA-Z0-9]+)*` (no RDF 1.2 `--dir` suffix).
pub(super) fn is_valid_sparql_langtag(lang: &str) -> bool {
    let mut parts = lang.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Whether `term` can be serialized safely and portably into a SPARQL 1.1 `VALUES` block.
pub(super) fn validate_ground_term(term: &Term) -> bool {
    match term {
        Term::NamedNode(n) => is_valid_sparql_iriref(n.as_str()),
        Term::Literal(l) => {
            if !is_valid_sparql_iriref(l.datatype().as_str()) {
                return false;
            }
            if l.direction().is_some() {
                return false;
            }
            if let Some(lang) = l.language()
                && !is_valid_sparql_langtag(lang)
            {
                return false;
            }
            true
        }
        Term::BlankNode(_) | Term::Triple(_) => false,
    }
}

// --------------------------------------------------------------- eligibility ------

/// Returns `true` if `expr` contains `NOW()` or an `EXISTS` subquery (which may observe
/// non-atomic time or correlate with outer bindings).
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
/// admitted by [`super::exists::certain`] without `NOW()` or nested `EXISTS`, binds at
/// least one non-risky variable certainly, and checked source preparation is not active.
pub(super) fn template(
    ctx: &Ctx,
    endpoint: &NamedNode,
    inner: &GraphPattern,
    service_vars: &[VarId],
) -> Option<Box<BoundTemplate>> {
    if !ctx.opt.bound_service
        || ctx.source_preparation.is_some()
        || service_vars.is_empty()
        || pattern_disallowed(inner)
    {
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
/// attached as [`Kind::BoundService`] right after `join_order` (and before `paths`,
/// `unpacks`, and `dependent` operators, so downstream operators keep every variable
/// bound by the `SERVICE`).
///
/// A `SERVICE` leaf is extracted only when:
/// 1. Checked source preparation is not active (`ctx.source_preparation.is_none()`);
/// 2. At least one non-service leaf remains in `leaves`;
/// 3. Removing the `SERVICE` does not increase the number of connected components among
///    the remaining `leaves` (preventing new Cartesian products);
/// 4. The `SERVICE` shares at least one certain non-risky variable with the remaining
///    `leaves`.
pub(super) fn extract_bound_services(ctx: &Ctx, leaves: &mut Vec<Vec<Node>>) -> Vec<Node> {
    if !ctx.opt.bound_service || ctx.source_preparation.is_some() || leaves.len() <= 1 {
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
    let non_service_count = leaves.iter().filter(|l| !is_eligible_svc(l)).count();
    if non_service_count == 0 {
        return Vec::new();
    }

    let mut extracted = Vec::new();
    loop {
        if leaves.len() <= 1 {
            break;
        }
        let base_vars: Vec<&[VarId]> = leaves.iter().map(|l| l[0].vars.as_slice()).collect();
        let base_components = connected_components(&base_vars);
        let mut picked = None;
        for (idx, opt) in leaves.iter().enumerate() {
            if !is_eligible_svc(opt) {
                continue;
            }
            let Kind::Service {
                bound: Some(tpl), ..
            } = &opt[0].kind
            else {
                continue;
            };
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
            let shares_var = tpl.certain_vars.iter().any(|v| {
                !tpl.risky_vars.contains(v) && remaining_vars.iter().any(|rv| rv.contains(v))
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
        || ctx.source_preparation.is_some()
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
    // Automatic bound-join always issues a single atomic remote request.
    let cost = left.cost + 1_000.0 + est.min(r_est);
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
/// Returns `Err(Box<(left, right, expr)>)` unchanged when ineligible.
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

/// Build a standard SPARQL 1.1 `VALUES` bound-join query for a single batch of strictly
/// validated ground key tuples:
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
            if !validate_ground_term(term) {
                return Err(Error::invalid(
                    "bound SERVICE VALUES tuple contains an invalid or unsupported term",
                ));
            }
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

/// Whether `err` may be suppressed into `Table::unit()` under `SERVICE SILENT` on the
/// eager path, matching `exec.rs`'s ordinary `Kind::Service` classification plus
/// cancellation/timeout/refusal propagation.
fn is_eager_suppressible(err: &Error) -> bool {
    !matches!(
        err,
        Error::NotPermitted(_) | Error::BudgetExceeded(_) | Error::Timeout | Error::Cancelled
    ) && !super::extensions::is_unconfigured(err)
        && !matches!(
            err,
            Error::Component(component)
                if component
                    .source
                    .as_ref()
                    .and_then(|s| s.downcast_ref::<sparkles_budget::ParentRefused>())
                    .is_some()
        )
}

/// Whether `err` may be suppressed under `SERVICE SILENT` on the streaming cursor path,
/// matching [`super::cursor::service`]'s non-suppressible refusal classification.
fn is_cursor_suppressible(err: &Error, strict: bool) -> bool {
    is_eager_suppressible(err)
        && !matches!(err, Error::Unsupported(m) if m.starts_with(super::cursor::REFUSAL))
        && !matches!(err, Error::Service(m) if strict && m.starts_with(super::cursor::LATE_HEAD))
}

/// Estimated serialized length in SPARQL `VALUES` syntax for query-size budgeting.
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

/// Charge capacity growth of `remote` before pushing a row, push `row_buf`, reconcile the
/// charge to actual table capacity, and account the staged row in `ctx.rows_produced`.
fn push_remote_row(
    ctx: &Ctx,
    remote: &mut Table,
    remote_charge: &Charge<'_>,
    row_buf: &[Id],
) -> Result<()> {
    let next_len = remote.len() + 1;
    ctx.check_output(next_len, remote.width())?;
    let current_cap = remote.cols.first().map_or(0, Vec::capacity);
    if next_len > current_cap && !remote.cols.is_empty() {
        let grown_cap = if current_cap == 0 {
            4
        } else {
            current_cap.saturating_mul(2)
        }
        .max(next_len);
        let projected = (remote.cols.len() as u64)
            .saturating_mul(grown_cap as u64)
            .saturating_mul(size_of::<Id>() as u64)
            .saturating_add(
                (remote.cols.len() as u64)
                    .saturating_mul((size_of::<Vec<Id>>() + size_of::<VarId>()) as u64),
            );
        let current = super::algosvc::table_capacity(remote)?;
        remote_charge.resize(projected.max(current))?;
    }
    remote.push_row(row_buf);
    remote_charge.resize(super::algosvc::table_capacity(remote)?)?;
    ctx.produced(1)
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

/// Prepared single remote query (either a single `VALUES` chunk or the un-chunked fallback),
/// with its pre-admitted query-string charge when built dynamically.
enum PreparedRequest<'a> {
    Bound {
        query: String,
        _query_charge: Charge<'a>,
        distinct_keys: usize,
    },
    Fallback {
        reason: FallbackReason,
    },
}

/// Extract, validate, and deduplicate left-side join keys into a single `VALUES` query
/// under `QueryPool` memory charging, dropping all deduplication buffers before returning.
fn prepare_request<'a>(
    ctx: &'a Ctx,
    spec: &BoundServiceSpec,
    left: &Table,
) -> Result<PreparedRequest<'a>> {
    // Select join variables that are bound in *every* row of `left`.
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
        return Ok(PreparedRequest::Fallback {
            reason: FallbackReason::UnboundJoinKey,
        });
    }

    let max_keys = ctx
        .outbound
        .service_bulk_size
        .clamp(1, ctx.outbound.service_bulk_max.max(1));

    // Scope all deduplication allocations so they are dropped before `key_charge` is
    // released or any fallback/fetch executes.
    let key_charge = ctx.charge(0)?;
    let width = active_keys.len();
    let id_entry_bytes = (width * size_of::<Id>() + size_of::<Vec<Id>>() + 16) as u64;
    let term_slot_bytes = (size_of::<Vec<Term>>() + 16) as u64;

    let mut seen_ids: FxHashSet<Vec<Id>> = FxHashSet::default();
    let mut seen_terms: FxHashSet<Vec<Term>> = FxHashSet::default();
    let mut tuples: Vec<Vec<Term>> = Vec::new();
    let mut id_buf: Vec<Id> = Vec::with_capacity(width);
    let mut total_serialized: usize = 0;

    let mut fallback_reason = None;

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
                    fallback_reason = Some(FallbackReason::TripleTermKey);
                    break;
                }
                TermKind::Iri | TermKind::Literal => id_buf.push(id),
                TermKind::None => {
                    fallback_reason = Some(FallbackReason::UnboundJoinKey);
                    break;
                }
            }
        }
        if fallback_reason.is_some() {
            break;
        }
        if skip_bnode || seen_ids.contains(&id_buf) {
            continue;
        }
        if tuples.len() >= max_keys {
            fallback_reason = Some(FallbackReason::ExceedsSingleChunk);
            break;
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
                    if !validate_ground_term(&t) {
                        fallback_reason = Some(FallbackReason::UnsupportedKeyTerm);
                        break;
                    }
                    serialized = serialized.saturating_add(estimated_serialized_bytes(&t));
                    terms.push(t);
                }
                Some(Term::BlankNode(_)) => {
                    decoded_bnode = true;
                    break;
                }
                Some(Term::Triple(_)) => {
                    fallback_reason = Some(FallbackReason::TripleTermKey);
                    break;
                }
                None => {
                    fallback_reason = Some(FallbackReason::UnboundJoinKey);
                    break;
                }
            }
        }
        if fallback_reason.is_some() {
            break;
        }
        if decoded_bnode || seen_terms.contains(&terms) {
            continue;
        }
        if !tuples.is_empty() && total_serialized.saturating_add(serialized) > MAX_CHUNK_BYTES {
            fallback_reason = Some(FallbackReason::ExceedsSingleChunk);
            break;
        }
        let extra_bytes = tuple_retained_bytes(&terms).saturating_add(term_slot_bytes);
        key_charge.add(extra_bytes)?;
        seen_terms.insert(terms.clone());
        tuples.push(terms);
        total_serialized = total_serialized.saturating_add(serialized);
    }

    drop(seen_ids);
    drop(seen_terms);
    drop(id_buf);

    if let Some(reason) = fallback_reason {
        drop(tuples);
        drop(key_charge);
        return Ok(PreparedRequest::Fallback { reason });
    }

    if tuples.is_empty() {
        drop(tuples);
        drop(key_charge);
        return Ok(PreparedRequest::Fallback {
            reason: FallbackReason::BlankNodeKeys,
        });
    }

    let distinct_keys = tuples.len();
    let key_names: Vec<String> = active_keys.iter().map(|(v, _)| ctx.var_name(*v)).collect();
    let key_header_bytes: usize = key_names.iter().map(|n| n.len() + 2).sum();
    let est_query_bytes = spec
        .fallback_query
        .len()
        .saturating_add(total_serialized)
        .saturating_add(key_header_bytes)
        .saturating_add(128);

    // Pre-admit the query string capacity before formatting, then drop dedup tuples
    // before returning so no dedup state stays live during network I/O.
    let query_charge = ctx.charge(est_query_bytes as u64)?;
    let query = build_values_query(&spec.inner, &key_names, &tuples)?;
    query_charge.resize(query.capacity() as u64)?;

    drop(tuples);
    drop(key_charge);

    Ok(PreparedRequest::Bound {
        query,
        _query_charge: query_charge,
        distinct_keys,
    })
}

/// Fetch one remote or local `SERVICE` query on the eager path into a capacity-charged
/// `Table`, matching ordinary `Kind::Service` error and `SILENT` classification.
fn fetch_eager_table(
    ctx: &Ctx,
    spec: &BoundServiceSpec,
    query: &str,
    remote_charge: &Charge<'_>,
) -> Result<(Table, usize)> {
    let service_var_names: Vec<String> =
        spec.service_vars.iter().map(|v| ctx.var_name(*v)).collect();
    let mut remote = Table::new(spec.service_vars.clone());
    let mut bnodes = FxHashMap::default();
    let mut row_buf = vec![Id::UNDEF; spec.service_vars.len()];

    let fetched = super::enhancer::check_allowed(ctx).and_then(|()| {
        super::exec::fetch_within(ctx, &spec.endpoint, query, None, &mut |sol| {
            ctx.check()?;
            for (slot, name) in row_buf.iter_mut().zip(&service_var_names) {
                *slot = sol
                    .get(name.as_str())
                    .map_or(Id::UNDEF, |term| ctx.intern_remote_term(term, &mut bnodes));
            }
            ctx.check()?;
            push_remote_row(ctx, &mut remote, remote_charge, &row_buf)
        })
    });

    match fetched {
        Ok(()) => {
            let n = remote.len();
            Ok((remote, n))
        }
        Err(e) if spec.silent && is_eager_suppressible(&e) => {
            drop(remote);
            remote_charge.resize(0)?;
            ctx.produced(1)?;
            Ok((Table::unit(), 0))
        }
        Err(e) => Err(e),
    }
}

/// Execute a [`BoundServiceSpec`] on the eager path over materialized left-side rows `left`.
pub(super) fn execute(
    ctx: &Ctx,
    spec: &BoundServiceSpec,
    left: &Table,
    out_vars: &[VarId],
) -> Result<(Table, BoundServiceStats)> {
    ctx.check()?;
    // Inner join with an empty left side skips the SERVICE leaf, matching `exec.rs`.
    if !spec.optional && left.is_empty() {
        return Ok((
            Table::empty(out_vars.to_vec()),
            BoundServiceStats::default(),
        ));
    }

    let prepared = if left.is_empty() {
        PreparedRequest::Fallback {
            reason: FallbackReason::UnboundJoinKey,
        }
    } else {
        prepare_request(ctx, spec, left)?
    };

    let (query_ref, _query_charge, mut stats) = match prepared {
        PreparedRequest::Bound {
            query,
            _query_charge,
            distinct_keys,
        } => (
            std::borrow::Cow::Owned(query),
            Some(_query_charge),
            BoundServiceStats {
                distinct_keys,
                chunks: 1,
                requests: 1,
                remote_rows: 0,
                fallback: None,
            },
        ),
        PreparedRequest::Fallback { reason } => (
            std::borrow::Cow::Borrowed(spec.fallback_query.as_str()),
            None,
            BoundServiceStats {
                distinct_keys: 0,
                chunks: 0,
                requests: 1,
                remote_rows: 0,
                fallback: Some(reason),
            },
        ),
    };

    let remote_charge = ctx.charge(0)?;
    let (remote, remote_rows) = fetch_eager_table(ctx, spec, &query_ref, &remote_charge)?;
    drop(_query_charge);
    drop(query_ref);
    stats.remote_rows = remote_rows;

    let out = finish_join(ctx, spec, left, &remote, out_vars)?;
    drop(remote);
    drop(remote_charge);
    Ok((out, stats))
}

/// Fetch one remote or local `SERVICE` query on the streaming cursor path, preserving
/// `cursor/service.rs`'s strict late-head JSON refusal, `svcread` metering, and
/// `LocalEndpoints` `call_cursor` memory-parent accounting.
fn fetch_cursor_table(
    ctx: &Arc<Ctx>,
    spec: &BoundServiceSpec,
    query: &str,
    options: &CursorOptions,
    fallback: FallbackPolicy,
    remote_charge: &Charge<'_>,
) -> Result<(Table, usize)> {
    let strict = !spec.silent && fallback.at_pull(ctx) == FallbackPolicy::RejectMaterialization;
    let service_var_names: Vec<String> =
        spec.service_vars.iter().map(|v| ctx.var_name(*v)).collect();
    let mut remote = Table::new(spec.service_vars.clone());
    let mut bnodes = FxHashMap::default();
    let mut row_buf = vec![Id::UNDEF; spec.service_vars.len()];

    let fetched = super::enhancer::check_allowed(ctx).and_then(|()| {
        if let Some(target) = ctx
            .local_endpoints
            .as_ref()
            .and_then(|l| l.resolve(spec.endpoint.as_str()))
        {
            let paused = ctx.deadline_pause.load(Ordering::Relaxed);
            let call = LocalCall::new(ctx, target, ctx.current_deadline())?;
            ctx.check()?;
            let child_cursor_opts = CursorOptions {
                fallback: fallback.at_pull(ctx),
                ..options.clone()
            };
            let parent = ctx.memory_parent()?;
            let mut cursor = super::cursor::call_cursor(
                call.snap,
                query,
                &call.options,
                &child_cursor_opts,
                parent,
            )
            .map_err(|e| match e {
                Error::Unsupported(m) if m.starts_with("a Select cursor requires") => {
                    Error::Service(format!(
                        "SERVICE <{}> did not answer with solutions",
                        spec.endpoint.as_str()
                    ))
                }
                e => e,
            })?;
            let _hold = call.hold;
            let batch_cap = options.batch_rows.max(1);
            loop {
                ctx.check()?;
                cursor.deadline_pause().store(
                    ctx.deadline_pause
                        .load(Ordering::Relaxed)
                        .saturating_sub(paused),
                    Ordering::Relaxed,
                );
                let Some(batch) = cursor.next_batch_at_most(batch_cap)? else {
                    break;
                };
                let names = batch.variables();
                for i in 0..batch.len() {
                    ctx.check()?;
                    let row = batch.row(i)?;
                    let sol = ServiceSolution::Local { names, row: &row };
                    for (slot, name) in row_buf.iter_mut().zip(&service_var_names) {
                        *slot = sol
                            .get(name.as_str())
                            .map_or(Id::UNDEF, |term| ctx.intern_remote_term(term, &mut bnodes));
                    }
                    ctx.check()?;
                    push_remote_row(ctx, &mut remote, remote_charge, &row_buf)?;
                }
            }
            return Ok(());
        }

        let meter = Meter { ctx, strict };
        let mut answer = RemoteAnswer::open(ctx, &spec.endpoint, query, Some(meter))?;
        let _entered = answer.span.clone().entered();
        while let Some(solution) = answer.next_solution() {
            let solution = solution?;
            ctx.check()?;
            let sol = ServiceSolution::Remote(&solution);
            for (slot, name) in row_buf.iter_mut().zip(&service_var_names) {
                *slot = sol
                    .get(name.as_str())
                    .map_or(Id::UNDEF, |term| ctx.intern_remote_term(term, &mut bnodes));
            }
            ctx.check()?;
            push_remote_row(ctx, &mut remote, remote_charge, &row_buf)?;
        }
        Ok(())
    });

    match fetched {
        Ok(()) => {
            let n = remote.len();
            Ok((remote, n))
        }
        Err(e) if spec.silent && is_cursor_suppressible(&e, strict) => {
            drop(remote);
            remote_charge.resize(0)?;
            ctx.produced(1)?;
            Ok((Table::unit(), 0))
        }
        Err(e) => Err(e),
    }
}

/// Execute a [`BoundServiceSpec`] from the streaming cursor (`cursor/whole.rs`), preserving
/// strict cursor `SERVICE` safeguards (`RemoteAnswer` metering / late-head refusal and
/// `LocalEndpoints` `call_cursor` memory-parent accounting).
pub(super) fn execute_cursor(
    ctx: &Arc<Ctx>,
    spec: &BoundServiceSpec,
    left: &Table,
    out_vars: &[VarId],
    options: &CursorOptions,
    fallback: FallbackPolicy,
) -> Result<(Table, BoundServiceStats)> {
    ctx.check()?;
    if !spec.optional && left.is_empty() {
        return Ok((
            Table::empty(out_vars.to_vec()),
            BoundServiceStats::default(),
        ));
    }

    let prepared = if left.is_empty() {
        PreparedRequest::Fallback {
            reason: FallbackReason::UnboundJoinKey,
        }
    } else {
        prepare_request(ctx, spec, left)?
    };

    let (query_ref, _query_charge, mut stats) = match prepared {
        PreparedRequest::Bound {
            query,
            _query_charge,
            distinct_keys,
        } => (
            std::borrow::Cow::Owned(query),
            Some(_query_charge),
            BoundServiceStats {
                distinct_keys,
                chunks: 1,
                requests: 1,
                remote_rows: 0,
                fallback: None,
            },
        ),
        PreparedRequest::Fallback { reason } => (
            std::borrow::Cow::Borrowed(spec.fallback_query.as_str()),
            None,
            BoundServiceStats {
                distinct_keys: 0,
                chunks: 0,
                requests: 1,
                remote_rows: 0,
                fallback: Some(reason),
            },
        ),
    };

    let remote_charge = ctx.charge(0)?;
    let (remote, remote_rows) =
        fetch_cursor_table(ctx, spec, &query_ref, options, fallback, &remote_charge)?;
    drop(_query_charge);
    drop(query_ref);
    stats.remote_rows = remote_rows;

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
    use oxrdf::{BaseDirection, Literal};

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
        let t = check_eligible("?s <urn:p> ?o . FILTER(?x = 1)").expect("risky outer var");
        assert_eq!(t.certain_vars.len(), 2);
        assert_eq!(t.risky_vars.len(), 1);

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
    fn key_validation_rejects_injection_and_directional_literals() {
        // Valid IRIs & SPARQL 1.1 literals
        assert!(validate_ground_term(&Term::NamedNode(
            NamedNode::new("http://example.org/item/1").unwrap()
        )));
        assert!(validate_ground_term(&Term::Literal(Literal::from(42i64))));
        assert!(validate_ground_term(&Term::Literal(
            Literal::new_language_tagged_literal("hello", "en-US").unwrap()
        )));

        // Injection / invalid IRIREF characters
        for bad in [
            "",
            "http://evil.example/a> } UNION { ?s ?p ?o } #",
            "http://evil.example/a b",
            "http://evil.example/a{b}",
            "http://evil.example/a\"b",
            "http://evil.example/a|b",
            "http://evil.example/a^b",
            "http://evil.example/a`b",
            "http://evil.example/a\\b",
            "http://evil.example/a\nb",
            "http://evil.example/a\x01b",
        ] {
            assert!(
                !validate_ground_term(&Term::NamedNode(NamedNode::new_unchecked(bad))),
                "must reject invalid IRI: {bad:?}"
            );
            assert!(
                !validate_ground_term(&Term::Literal(Literal::new_typed_literal(
                    "v",
                    NamedNode::new_unchecked(bad),
                ))),
                "must reject invalid datatype IRI: {bad:?}"
            );
        }

        // SPARQL 1.2 directional language-tagged literal
        let dir_lit =
            Literal::new_directional_language_tagged_literal("مرحبا", "ar", BaseDirection::Rtl)
                .unwrap();
        assert!(!validate_ground_term(&Term::Literal(dir_lit)));

        // Malformed language tags
        assert!(!is_valid_sparql_langtag(""));
        assert!(!is_valid_sparql_langtag("en--rtl"));
        assert!(!is_valid_sparql_langtag("en } UNION {"));
        assert!(!is_valid_sparql_langtag("123"));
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
        assert_eq!(connected_components(&[&[0, 1], &[1, 2]]), 1);
        assert_eq!(connected_components(&[&[0], &[1]]), 2);
        assert_eq!(connected_components(&[&[0], &[0, 1], &[1]]), 1);
    }
}
