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
//!   request (bounded by `service_bulk_size` / `service_bulk_max` and a 64 KiB serialized
//!   `VALUES (...) { ... }` block cap covering variable headers, wrapper syntax, and every
//!   escaped tuple including the first). Whenever deduplicated keys exceed a single chunk,
//!   execution falls back cleanly to the single un-chunked `SERVICE` query. This guarantees
//!   single-snapshot atomicity, a single blank-node scope, and no partial-failure `SILENT`
//!   window.
//! - **Exact bag multiplicity:** Left-side join keys are deduplicated before sending so
//!   each matching remote solution is returned with its exact remote multiplicity; the
//!   local join with `L` restores `L`'s multiplicity exactly once.
//! - **Unbound left keys:** Only join variables bound in every row of `L` are pushed in
//!   `VALUES`, ensuring pushed key tuples are pairwise disjoint. When every shared join
//!   variable is unbound in at least one row of `L`, execution falls back to the single
//!   un-chunked `SERVICE` query so SPARQL join compatibility (`UNDEF` matches every remote
//!   row) is preserved.
//! - **Strict SPARQL 1.1 key validation:** Every IRI, literal datatype IRI, and language
//!   tag is validated against SPARQL 1.1 syntax and RFC 3987 (`oxiri::Iri::parse`) before
//!   formatting into `VALUES`; invalid/relative lenient IRIs, triple-term keys, and
//!   SPARQL 1.2 directional literals (`@en--rtl`) fall back cleanly to the un-chunked
//!   `SERVICE` query without injecting or emitting unsupported syntax.
//! - **Blank nodes & endpoint policy parity:** Local blank nodes are omitted from `VALUES`
//!   tuples; if all left keys are blank nodes, execution falls back to the un-chunked
//!   `SERVICE` request so full `OutboundPolicy` (DNS/IP) checks and `SERVICE SILENT`
//!   unit-solution semantics match ordinary `SERVICE` execution.
//! - **Cursor & work accounting parity:** Streaming cursor execution preserves
//!   `cursor/service.rs` strict late-head JSON refusal, `svcread` byte metering, and
//!   `LocalEndpoints` `call_cursor` memory-parent accounting. Staged remote rows are
//!   charged by actual column capacity and counted once in `ctx.rows_produced`.

use super::ctx::{Charge, Ctx, TermKind};
use super::cursor::{CursorOptions, FallbackPolicy};
use super::exec::{LocalCall, Meter, RemoteAnswer, ServiceSolution};
use super::expr::Expr;
use super::plan::{Kind, Node, PathEnd, join_est};
use super::table::{Table, VarId};
use crate::error::{Error, Result};
use crate::id::Id;
use oxrdf::{NamedNode, Term};
use rustc_hash::{FxHashMap, FxHashSet};
use spargebra::algebra::{Expression, Function, GraphPattern};
use std::fmt::Write as _;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Maximum planned left-side estimated row count for automatic bound-join admission.
pub(super) const MAX_PLAN_EST_KEYS: f64 = 50_000.0;

/// Exact serialized byte ceiling for the single `VALUES (...) { ... }` block
/// (variable header, wrapper syntax, and escaped tuples).
const MAX_CHUNK_BYTES: usize = 64 * 1024;

/// `xsd:string` IRI omitted on plain string literals in SPARQL `VALUES` syntax.
const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";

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

/// Validate `iri` against both RFC 3987 absolute IRI syntax (`oxiri::Iri::parse`,
/// rejecting relative IRIs and malformed percent-escapes) and the SPARQL 1.1 `IRIREF`
/// production (`[^<>"{}|^`\]-[#x00-#x20]`, plus DEL and whitespace).
pub(super) fn is_valid_sparql_iriref(iri: &str) -> bool {
    !iri.is_empty()
        && iri.chars().all(|c| {
            c > '\u{20}'
                && c != '\u{7F}'
                && !c.is_whitespace()
                && !matches!(c, '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`' | '\\')
        })
        && oxiri::Iri::parse(iri).is_ok()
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

/// Exact byte length of `s` escaped inside a double-quoted SPARQL 1.1 string literal
/// (excluding the surrounding quotes).
fn escaped_literal_bytes(s: &str) -> usize {
    let mut len = 0usize;
    for c in s.chars() {
        len += match c {
            '\\' | '"' | '\n' | '\r' | '\t' | '\x08' | '\x0C' => 2,
            c if (c as u32) < 0x20 => 6, // \uXXXX
            c => c.len_utf8(),
        };
    }
    len
}

/// Write `s` escaped inside a double-quoted SPARQL 1.1 string literal.
fn write_escaped_literal(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
}

/// Exact serialized SPARQL 1.1 byte length of a validated ground term.
fn exact_serialized_term_bytes(term: &Term) -> usize {
    match term {
        Term::NamedNode(n) => n.as_str().len() + 2, // <iri>
        Term::Literal(l) => {
            let quoted = 2 + escaped_literal_bytes(l.value());
            if let Some(lang) = l.language() {
                quoted + 1 + lang.len() // "..."@lang
            } else {
                let dt = l.datatype().as_str();
                if dt == XSD_STRING {
                    quoted
                } else {
                    quoted + 4 + dt.len() // "..."^^<dt>
                }
            }
        }
        _ => 0,
    }
}

/// Write a validated ground term directly into `out` in exact SPARQL 1.1 syntax,
/// matching [`exact_serialized_term_bytes`] byte-for-byte.
fn write_ground_term(out: &mut String, term: &Term) -> Result<()> {
    if !validate_ground_term(term) {
        return Err(Error::invalid(
            "bound SERVICE VALUES tuple contains an invalid or unsupported term",
        ));
    }
    match term {
        Term::NamedNode(n) => {
            out.push('<');
            out.push_str(n.as_str());
            out.push('>');
        }
        Term::Literal(l) => {
            out.push('"');
            write_escaped_literal(out, l.value());
            out.push('"');
            if let Some(lang) = l.language() {
                out.push('@');
                out.push_str(lang);
            } else {
                let dt = l.datatype().as_str();
                if dt != XSD_STRING {
                    out.push_str("^^<");
                    out.push_str(dt);
                    out.push('>');
                }
            }
        }
        _ => {
            return Err(Error::invalid(
                "bound SERVICE VALUES tuple contains a non-ground term",
            ));
        }
    }
    Ok(())
}

/// Exact serialized byte length of one `VALUES` tuple row `( t1 t2 ... )` (with leading space).
fn exact_serialized_tuple_bytes(terms: &[Term]) -> usize {
    // " ( " + terms separated by " " + " )"
    // = 3 + sum(term) + (terms.len().saturating_sub(1)) + 2
    // = 5 + sum(term) + terms.len().saturating_sub(1)
    let inner: usize = terms.iter().map(exact_serialized_term_bytes).sum();
    5usize
        .saturating_add(inner)
        .saturating_add(terms.len().saturating_sub(1))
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

/// Exact serialized byte length of the `VALUES ( ?k1 ... ) { ... }` header and wrapper
/// excluding the serialized tuples themselves.
fn exact_values_wrapper_bytes<'a>(key_names: impl IntoIterator<Item = &'a str>) -> usize {
    let vars_bytes: usize = key_names.into_iter().map(|n| n.len() + 2).sum();
    "VALUES (".len() + vars_bytes + " ) {".len() + " }".len()
}

/// Compute the exact serialized SPARQL 1.1 query byte length for
/// [`write_values_query_into`].
fn exact_values_query_bytes(
    inner_body: &str,
    values_wrapper_bytes: usize,
    total_tuple_bytes: usize,
) -> usize {
    // "SELECT * WHERE { " + VALUES (...) { tuples } + " { " + inner + " } }"
    "SELECT * WHERE { ".len()
        + values_wrapper_bytes
        + total_tuple_bytes
        + " { ".len()
        + inner_body.len()
        + " } }".len()
}

/// Serialize a standard SPARQL 1.1 `VALUES` bound-join query directly into a pre-sized
/// `String` without allocating an intermediate `spargebra::GraphPattern::Values` tree.
fn write_values_query_into<'a>(
    out: &mut String,
    inner_body: &str,
    key_names: impl IntoIterator<Item = &'a str>,
    tuples: &[Vec<Term>],
) -> Result<()> {
    out.push_str("SELECT * WHERE { VALUES (");
    for name in key_names {
        out.push_str(" ?");
        out.push_str(name);
    }
    out.push_str(" ) {");
    for tuple in tuples {
        out.push_str(" ( ");
        for (i, term) in tuple.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            write_ground_term(out, term)?;
        }
        out.push_str(" )");
    }
    out.push_str(" } { ");
    out.push_str(inner_body);
    out.push_str(" } }");
    Ok(())
}

/// Build a standard SPARQL 1.1 `VALUES` bound-join query directly into a pre-sized
/// `String` (used by tests and helpers).
#[cfg(test)]
pub(super) fn build_values_query(
    inner: &GraphPattern,
    key_names: &[String],
    tuples: &[Vec<Term>],
) -> Result<String> {
    let inner_body = inner.to_string();
    let wrapper_bytes = exact_values_wrapper_bytes(key_names.iter().map(String::as_str));
    let total_tuple_bytes: usize = tuples.iter().map(|t| exact_serialized_tuple_bytes(t)).sum();
    let exact = exact_values_query_bytes(&inner_body, wrapper_bytes, total_tuple_bytes);
    let mut out = String::with_capacity(exact);
    write_values_query_into(
        &mut out,
        &inner_body,
        key_names.iter().map(String::as_str),
        tuples,
    )?;
    debug_assert_eq!(out.len(), exact);
    Ok(out)
}

// ----------------------------------------------------------------- execution -----

/// Whether `err` may be suppressed into `Table::unit()` under `SERVICE SILENT` on the
/// eager path, matching `exec.rs`'s ordinary `Kind::Service` classification: refusals,
/// memory/row budgets, and caller-side cancellation/timeout always propagate, whereas
/// callee-local errors when the caller is still live are suppressed.
fn is_eager_suppressible(ctx: &Ctx, err: &Error) -> bool {
    if matches!(err, Error::NotPermitted(_) | Error::BudgetExceeded(_)) {
        return false;
    }
    if matches!(err, Error::Timeout | Error::Cancelled) && ctx.check().is_err() {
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

/// Whether `err` may be suppressed under `SERVICE SILENT` on the streaming cursor path,
/// matching [`super::cursor::service`]: propagates `Error::Cancelled`, `Error::Timeout`,
/// strict cursor materialization refusals (`REFUSAL`), and strict late-head refusals
/// (`LATE_HEAD`, including from strict local calls) whenever the caller's pull policy is
/// `RejectMaterialization`.
fn is_cursor_suppressible(ctx: &Ctx, err: &Error, fallback: FallbackPolicy) -> bool {
    let strict_policy = fallback.at_pull(ctx) == FallbackPolicy::RejectMaterialization;
    !matches!(err, Error::Cancelled | Error::Timeout)
        && is_eager_suppressible(ctx, err)
        && !matches!(err, Error::Unsupported(m) if m.starts_with(super::cursor::REFUSAL))
        && !matches!(err, Error::Service(m) if strict_policy && m.starts_with(super::cursor::LATE_HEAD))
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

/// Charge capacity growth of `remote` before pushing a row, enforce `max_rows` without
/// double-counting `rows_produced` or bytes, reconcile the charge to actual table capacity,
/// and account the staged row once in `ctx.rows_produced`.
fn push_remote_row(
    ctx: &Ctx,
    remote: &mut Table,
    remote_charge: &Charge<'_>,
    row_buf: &[Id],
) -> Result<()> {
    let next_len = remote.len() + 1;
    ctx.check_rows(next_len)?;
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

/// Pre-admit the full coexisting peak memory required by `table.project(out_vars)` before
/// allocating: `table`'s live columns and metadata, newly materialized `UNDEF` columns,
/// `out_vars` column/var vectors, and copied `sorted` metadata.
fn project_admitted(ctx: &Ctx, table: Table, out_vars: &[VarId]) -> Result<Table> {
    let live_bytes = super::algosvc::table_capacity(&table)?;
    let missing_cols = out_vars
        .iter()
        .filter(|v| table.col_of(**v).is_none())
        .count();
    let new_col_bytes = (missing_cols as u64)
        .saturating_mul(table.len() as u64)
        .saturating_mul(size_of::<Id>() as u64);
    let out_meta_bytes =
        (out_vars.len() as u64).saturating_mul((size_of::<Vec<Id>>() + size_of::<VarId>()) as u64);
    let sorted_bytes = (table.sorted.len() as u64).saturating_mul(size_of::<VarId>() as u64);
    let peak_bytes = live_bytes
        .saturating_add(new_col_bytes)
        .saturating_add(out_meta_bytes)
        .saturating_add(sorted_bytes);
    let _proj_charge = ctx.charge(peak_bytes)?;
    Ok(table.project(out_vars))
}

/// Join `left` with fetched `remote` rows according to `spec.optional` and project to
/// `out_vars`, restoring exact left-side bag multiplicity with pre-admitted projection.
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
        project_admitted(ctx, joined, out_vars)
    } else if remote.is_empty() {
        Ok(Table::empty(out_vars.to_vec()))
    } else {
        let joined = super::exec::join_tables(ctx, left, remote, &[], false)?;
        project_admitted(ctx, joined, out_vars)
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

    let values_wrapper_bytes = {
        let var_names = ctx.var_names.read();
        exact_values_wrapper_bytes(
            active_keys
                .iter()
                .map(|(v, _)| var_names[*v as usize].as_str()),
        )
    };
    if values_wrapper_bytes > MAX_CHUNK_BYTES {
        return Ok(PreparedRequest::Fallback {
            reason: FallbackReason::ExceedsSingleChunk,
        });
    }

    let max_keys = ctx
        .outbound
        .service_bulk_size
        .clamp(1, ctx.outbound.service_bulk_max.max(1));

    let key_charge = ctx.charge(0)?;
    let width = active_keys.len();
    let id_entry_bytes = (width * size_of::<Id>() + size_of::<Vec<Id>>() + 16) as u64;
    let term_slot_bytes = (size_of::<Vec<Term>>() + 16) as u64;

    let mut seen_ids: FxHashSet<Vec<Id>> = FxHashSet::default();
    let mut seen_terms: FxHashSet<Vec<Term>> = FxHashSet::default();
    let mut tuples: Vec<Vec<Term>> = Vec::new();
    let mut id_buf: Vec<Id> = Vec::with_capacity(width);
    let mut total_tuple_bytes: usize = 0;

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
        let mut decoded_bnode = false;
        for &id in &id_buf {
            ctx.check()?;
            match ctx.term_checked_into(id, &key_charge)? {
                Some(t @ (Term::NamedNode(_) | Term::Literal(_))) => {
                    if !validate_ground_term(&t) {
                        fallback_reason = Some(FallbackReason::UnsupportedKeyTerm);
                        break;
                    }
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
        // Apply the exact 64 KiB `VALUES (...) { ... }` block cap (variable header,
        // wrapper syntax, and escaped tuples) to every tuple, including the first.
        let tuple_bytes = exact_serialized_tuple_bytes(&terms);
        if values_wrapper_bytes
            .saturating_add(total_tuple_bytes)
            .saturating_add(tuple_bytes)
            > MAX_CHUNK_BYTES
        {
            fallback_reason = Some(FallbackReason::ExceedsSingleChunk);
            break;
        }
        let extra_bytes = tuple_retained_bytes(&terms).saturating_add(term_slot_bytes);
        key_charge.add(extra_bytes)?;
        seen_terms.insert(terms.clone());
        tuples.push(terms);
        total_tuple_bytes = total_tuple_bytes.saturating_add(tuple_bytes);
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
    // Reuse the already-formatted inner query body from `spec.fallback_query`
    // (`SELECT * WHERE { <inner> }`) to avoid allocating a second formatted copy.
    let inner_owned;
    let inner_body = match spec
        .fallback_query
        .strip_prefix("SELECT * WHERE { ")
        .and_then(|s| s.strip_suffix(" }"))
    {
        Some(body) => body,
        None => {
            inner_owned = spec.inner.to_string();
            inner_owned.as_str()
        }
    };

    let exact_bytes = exact_values_query_bytes(inner_body, values_wrapper_bytes, total_tuple_bytes);
    let query_charge = ctx.charge(exact_bytes as u64)?;
    let mut query = String::new();
    query
        .try_reserve_exact(exact_bytes)
        .map_err(|_| ctx.memory_exceeded(exact_bytes as u64))?;
    {
        let var_names = ctx.var_names.read();
        write_values_query_into(
            &mut query,
            inner_body,
            active_keys
                .iter()
                .map(|(v, _)| var_names[*v as usize].as_str()),
            &tuples,
        )?;
    }
    debug_assert_eq!(query.len(), exact_bytes);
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

    let fetched = super::exec::fetch_within(ctx, &spec.endpoint, query, None, &mut |sol| {
        ctx.check()?;
        for (slot, name) in row_buf.iter_mut().zip(&service_var_names) {
            *slot = sol
                .get(name.as_str())
                .map_or(Id::UNDEF, |term| ctx.intern_remote_term(term, &mut bnodes));
        }
        ctx.check()?;
        push_remote_row(ctx, &mut remote, remote_charge, &row_buf)
    });

    match fetched {
        Ok(()) => {
            let n = remote.len();
            Ok((remote, n))
        }
        Err(e) if spec.silent && is_eager_suppressible(ctx, &e) => {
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

    // Check SERVICE permission / enabled flag BEFORE decoding or charging join keys.
    if let Err(e) = super::enhancer::check_allowed(ctx) {
        if spec.silent && is_eager_suppressible(ctx, &e) {
            ctx.produced(1)?;
            let out = finish_join(ctx, spec, left, &Table::unit(), out_vars)?;
            return Ok((out, BoundServiceStats::default()));
        }
        return Err(e);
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
    let http_strict =
        !spec.silent && fallback.at_pull(ctx) == FallbackPolicy::RejectMaterialization;
    let service_var_names: Vec<String> =
        spec.service_vars.iter().map(|v| ctx.var_name(*v)).collect();
    let mut remote = Table::new(spec.service_vars.clone());
    let mut bnodes = FxHashMap::default();
    let mut row_buf = vec![Id::UNDEF; spec.service_vars.len()];

    let fetched: Result<()> = (|| {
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
            // Declare `_hold` before `cursor` so `cursor` always drops first.
            let _hold = call.hold;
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

        let meter = Meter {
            ctx,
            strict: http_strict,
        };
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
    })();

    match fetched {
        Ok(()) => {
            let n = remote.len();
            Ok((remote, n))
        }
        Err(e) if spec.silent && is_cursor_suppressible(ctx, &e, fallback) => {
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

    // Check SERVICE permission / enabled flag BEFORE decoding or charging join keys.
    if let Err(e) = super::enhancer::check_allowed(ctx) {
        if spec.silent && is_cursor_suppressible(ctx, &e, fallback) {
            ctx.produced(1)?;
            let out = finish_join(ctx, spec, left, &Table::unit(), out_vars)?;
            return Ok((out, BoundServiceStats::default()));
        }
        return Err(e);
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
    fn key_validation_rejects_injection_relative_iris_and_directional_literals() {
        assert!(validate_ground_term(&Term::NamedNode(
            NamedNode::new("http://example.org/item/1").unwrap()
        )));
        assert!(validate_ground_term(&Term::Literal(Literal::from(42i64))));
        assert!(validate_ground_term(&Term::Literal(
            Literal::new_language_tagged_literal("hello", "en-US").unwrap()
        )));

        // Injection, invalid IRIREF characters, relative IRIs, and malformed percent-escapes
        for bad in [
            "",
            "relative/path",
            "http://example.org/%ZZ",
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
                "must reject invalid/relative IRI: {bad:?}"
            );
            assert!(
                !validate_ground_term(&Term::Literal(Literal::new_typed_literal(
                    "v",
                    NamedNode::new_unchecked(bad),
                ))),
                "must reject invalid/relative datatype IRI: {bad:?}"
            );
        }

        let dir_lit =
            Literal::new_directional_language_tagged_literal("مرحبا", "ar", BaseDirection::Rtl)
                .unwrap();
        assert!(!validate_ground_term(&Term::Literal(dir_lit)));

        assert!(!is_valid_sparql_langtag(""));
        assert!(!is_valid_sparql_langtag("en--rtl"));
        assert!(!is_valid_sparql_langtag("en } UNION {"));
        assert!(!is_valid_sparql_langtag("123"));
    }

    #[test]
    fn values_query_roundtrips_and_exact_escaped_bytes_match() {
        let inner = parse_service_inner("?s <urn:p> ?o . FILTER(?o != \"skip\")");
        let a: Term = NamedNode::new("urn:a").unwrap().into();
        let b: Term = NamedNode::new("urn:b").unwrap().into();
        let l1: Term = Literal::from(42i64).into();
        let l2: Term = Literal::new_language_tagged_literal("hello \"world\"\n\t\\", "en")
            .unwrap()
            .into();
        let l3: Term = Literal::new_simple_literal("ctrl\x07end").into();

        for term in [&a, &b, &l1, &l2, &l3] {
            let mut s = String::new();
            write_ground_term(&mut s, term).unwrap();
            assert_eq!(s.len(), exact_serialized_term_bytes(term), "{s}");
        }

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
        assert!(multi.contains("@en"), "{multi}");
        spargebra::SparqlParser::new().parse_query(&multi).unwrap();
    }

    #[test]
    fn connected_components_prevents_bridge_extraction() {
        assert_eq!(connected_components(&[&[0, 1], &[1, 2]]), 1);
        assert_eq!(connected_components(&[&[0], &[1]]), 2);
        assert_eq!(connected_components(&[&[0], &[0, 1], &[1]]), 1);
    }

    #[test]
    fn cursor_silent_propagates_cancelled_and_timeout_unconditionally() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        assert!(ctx.check().is_ok());

        for err in [Error::Cancelled, Error::Timeout] {
            assert!(
                !is_cursor_suppressible(&ctx, &err, FallbackPolicy::AllowMaterialization),
                "cursor SILENT must propagate {err:?} under AllowMaterialization"
            );
            assert!(
                !is_cursor_suppressible(&ctx, &err, FallbackPolicy::RejectMaterialization),
                "cursor SILENT must propagate {err:?} under RejectMaterialization"
            );
            // Eager path preserves callee-local suppression while caller is live.
            assert!(
                is_eager_suppressible(&ctx, &err),
                "eager SILENT keeps ctx.check() distinction for {err:?}"
            );
        }
    }

    #[test]
    fn project_admitted_charges_full_coexisting_peak() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        let v_a = ctx.var("a");
        let v_b = ctx.var("b");
        let v_c = ctx.var("c");

        let build_table = || {
            let mut t = Table::new(vec![v_a, v_b]);
            for _ in 0..256 {
                t.push_row(&[Id::UNDEF, Id::UNDEF]);
            }
            t.sorted = vec![v_a];
            t
        };

        let sample = build_table();
        let live = super::super::algosvc::table_capacity(&sample).unwrap();
        let new_col = 256u64 * size_of::<Id>() as u64;
        let out_meta = 3u64 * (size_of::<Vec<Id>>() + size_of::<VarId>()) as u64;
        let sorted = size_of::<VarId>() as u64;
        let peak = live + new_col + out_meta + sorted;
        assert!(live > new_col + out_meta);

        // Budget larger than the incremental delta alone, but below the full coexisting peak.
        let tight_pool = super::super::pool::QueryPool::new(peak - 1);
        ctx.set_grant(Some(Arc::new(tight_pool.empty_grant())));
        let err = project_admitted(&ctx, build_table(), &[v_a, v_b, v_c]).unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded below full coexisting peak, got {err:?}"
        );

        // Budget covering the full coexisting peak succeeds.
        let ok_pool = super::super::pool::QueryPool::new(peak);
        ctx.set_grant(Some(Arc::new(ok_pool.empty_grant())));
        let projected = project_admitted(&ctx, build_table(), &[v_a, v_b, v_c]).unwrap();
        assert_eq!(projected.len(), 256);
        assert_eq!(projected.vars, vec![v_a, v_b, v_c]);
    }

    #[test]
    fn chunk_byte_cap_covers_values_header_and_wrapper() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let v_k = ctx.var("join_key_var");
        let inner = parse_service_inner("?join_key_var <urn:p> ?o");
        let fallback_query = format!("SELECT * WHERE {{ {inner} }}");
        let spec = BoundServiceSpec {
            endpoint: NamedNode::new("http://example.org/sparql").unwrap(),
            silent: false,
            inner,
            fallback_query,
            service_vars: vec![v_k],
            join_keys: vec![v_k],
            optional: false,
            optional_expr: None,
        };

        let wrapper_bytes = exact_values_wrapper_bytes(["join_key_var"]);
        // One tuple `" ( \"" + payload + "\" )"` has 7 framing bytes around the plain literal.
        let exact_payload_len = MAX_CHUNK_BYTES - wrapper_bytes - 7;

        let make_left = |payload_len: usize| {
            let lit = Term::Literal(Literal::new_simple_literal("a".repeat(payload_len)));
            let id = ctx.intern_term(&lit);
            let mut left = Table::new(vec![v_k]);
            left.push_row(&[id]);
            left
        };

        // Exactly at `MAX_CHUNK_BYTES` (header + wrapper + tuple) is admitted.
        let left_fit = make_left(exact_payload_len);
        match prepare_request(&ctx, &spec, &left_fit).unwrap() {
            PreparedRequest::Bound {
                query,
                distinct_keys,
                ..
            } => {
                assert_eq!(distinct_keys, 1);
                let values_start = query.find("VALUES (").unwrap();
                let values_end = query.find(" } { ").unwrap() + " }".len();
                assert_eq!(values_end - values_start, MAX_CHUNK_BYTES);
            }
            PreparedRequest::Fallback { reason } => {
                panic!("expected Bound at exact MAX_CHUNK_BYTES, got {reason:?}");
            }
        }

        // One byte past `MAX_CHUNK_BYTES` (even though tuple_bytes alone < MAX_CHUNK_BYTES)
        // must fall back.
        let left_over = make_left(exact_payload_len + 1);
        match prepare_request(&ctx, &spec, &left_over).unwrap() {
            PreparedRequest::Fallback {
                reason: FallbackReason::ExceedsSingleChunk,
            } => {}
            PreparedRequest::Fallback { reason } => {
                panic!("expected ExceedsSingleChunk, got {reason:?}");
            }
            PreparedRequest::Bound { .. } => {
                panic!("expected Fallback when VALUES header + tuple exceeds MAX_CHUNK_BYTES");
            }
        }
    }
}
