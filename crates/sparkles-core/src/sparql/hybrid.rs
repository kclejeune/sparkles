//! `spk:hybridSearch`: a full-text ranking and a vector ranking fused by reciprocal rank
//! fusion (Cormack, Clarke and Büttcher, SIGIR 2009).
//!
//! ```sparql
//! (?s ?score ?textRank ?vectorRank) spk:hybridSearch (
//!     (rdfs:label "brown fox" 100 "lang:en")       # the arguments of text:query
//!     (ex:emb "[0.1, 0.2]"^^spk:vector 100)        # the arguments of spk:vectorSearch
//!     10 "rrf:60" "weights:1,0.5")
//! ```
//!
//! Each list runs as its own property function would, within the active graph, to the
//! depth its limit or k gives (100 by default). Each ranking is then reduced to one entry
//! per subject (per subject and graph under `GRAPH ?g`), its best, and ranked: a
//! subject's rank is one more than the number of subjects with a better score, so tied
//! subjects share a rank. The fused score of a subject is the sum of `w / (k + rank)`
//! over the lists that hold it, and the result is the `limit` best subjects.
//!
//! The text query string and the vector query can be variables that the rest of the
//! group binds, and the vector list can take `candidates:join`. The call then runs over
//! its group: once per distinct pair of query values, and each row joins with the
//! fused rows of its own pair.

use super::ctx::{Charge, Ctx, table_bytes};
use super::plan::{ActiveGraph, Kind, Node, PathEnd, Planner, TextSpec, VectorQuery, VectorSpec};
use super::table::{Table, VarId};
use super::value::Value;
use crate::algo::memory::{bytes, sum};
use crate::error::{Error, Result};
use crate::id::Id;
use oxrdf::vocab::xsd;
use oxrdf::{BlankNode, Literal};
use rustc_hash::FxHashMap;
use spargebra::term::{TermPattern, TriplePattern};
use sparkles_budget::sizes::{table_bytes_for, table_capacity, vec_grown};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::collections::hash_map::Entry;

/// `spk:hybridSearch`
pub const HYBRID_SEARCH: &str = "urn:x-sparkles:hybridSearch";

/// The depth of a list that sets no limit or k.
pub const DEFAULT_DEPTH: usize = 100;
/// The rows a call returns without a limit.
pub const DEFAULT_LIMIT: usize = 10;
/// The constant of reciprocal rank fusion without an `rrf:` option (Cormack et al.).
pub const DEFAULT_RRF_K: f64 = crate::rank::RRF_K;

fn bad(m: impl std::fmt::Display) -> Error {
    Error::invalid(format!("spk:hybridSearch: {m}"))
}

/// A `spk:hybridSearch` call planned as a leaf.
#[derive(Clone, Debug)]
pub struct HybridSpec {
    /// the text search (`None`: nothing in scope), and its columns
    pub text: Option<Box<TextSpec>>,
    pub text_vars: Vec<VarId>,
    pub text_s: VarId,
    pub text_score: VarId,
    /// the vector search (`None`: nothing in scope), and its columns
    pub vector: Option<Box<VectorSpec>>,
    pub vector_vars: Vec<VarId>,
    pub vector_s: VarId,
    pub vector_score: VarId,
    /// whether a lower vector score is better (euclidean)
    pub vector_lower_better: bool,
    /// the subjects returned at most
    pub limit: usize,
    pub rrf_k: f64,
    /// the weights of the text and vector rankings
    pub weights: [f64; 2],
    pub subject: PathEnd,
    pub score: Option<VarId>,
    pub text_rank: Option<VarId>,
    pub vector_rank: Option<VarId>,
    /// `GRAPH ?g { … }` around the call: fusion is per subject and graph
    pub graph_var: Option<VarId>,
}

impl HybridSpec {
    /// Whether the call reads the rest of its group (child 0): a variable query string,
    /// a variable vector query or `candidates:join`.
    pub fn needs_input(&self) -> bool {
        self.text.as_ref().is_some_and(|t| t.query_var.is_some())
            || self.vector.as_ref().is_some_and(|v| v.needs_input())
    }

    /// The variables the call itself binds.
    pub fn output_vars(&self) -> Vec<VarId> {
        let mut vars = Vec::new();
        for x in [
            match self.subject {
                PathEnd::Var(v) => Some(v),
                PathEnd::Const(_) => None,
            },
            self.score,
            self.text_rank,
            self.vector_rank,
            self.graph_var,
        ]
        .into_iter()
        .flatten()
        {
            if !vars.contains(&x) {
                vars.push(x);
            }
        }
        vars
    }

    fn text_query_var(&self) -> Option<VarId> {
        self.text.as_ref().and_then(|t| t.query_var)
    }

    fn vector_query_var(&self) -> Option<VarId> {
        match self.vector.as_ref().map(|v| &v.query) {
            Some(VectorQuery::Var(v)) => Some(*v),
            _ => None,
        }
    }
}

/// The call attached to the rest of its group, which binds its query variables (and its
/// subject, for `candidates:join`).
pub(super) fn attach(p: &Planner<'_>, left: Node, search: Node) -> Result<Node> {
    let Kind::HybridSearch(spec) = &search.kind else {
        unreachable!("a hybrid search");
    };
    let unbound = |v: VarId, what: &str| {
        Err(bad(format!(
            "the {what} ?{} is not bound by the rest of the group",
            p.ctx.var_name(v)
        )))
    };
    if let Some(v) = spec.text_query_var()
        && !left.vars.contains(&v)
    {
        return unbound(v, "text query variable");
    }
    if let Some(v) = spec.vector_query_var()
        && !left.vars.contains(&v)
    {
        return unbound(v, "vector query variable");
    }
    if spec.vector.as_ref().is_some_and(|v| v.candidates) {
        match spec.subject {
            PathEnd::Var(s) if left.vars.contains(&s) => {}
            PathEnd::Var(s) => return unbound(s, "subject of candidates:join, which is"),
            PathEnd::Const(_) => return Err(bad("candidates:join needs a variable subject")),
        }
    }
    let mut vars = left.vars.clone();
    for v in &search.vars {
        if !vars.contains(v) {
            vars.push(*v);
        }
    }
    let mut certain = left.certain.clone();
    certain.extend(search.vars.iter().copied());
    let est = (left.est * spec.limit as f64).max(1.0);
    Ok(Node {
        dist: vars.iter().map(|&v| (v, est)).collect(),
        cost: left.cost + search.cost + est,
        vars,
        certain,
        sorted: Vec::new(),
        est,
        desc: search.desc,
        kind: search.kind,
        children: vec![left],
    })
}

/// Take a call's nested list arguments (the text and vector lists) out of the remaining
/// patterns.
pub fn take_lists(patterns: &mut Vec<TriplePattern>, args: Vec<TermPattern>) -> Result<Vec<Arg>> {
    args.into_iter()
        .map(|a| {
            Ok(
                match super::textpf::take_list(patterns, &a, "spk:hybridSearch")? {
                    Some(items) => Arg::List(items),
                    None => Arg::Term(a),
                },
            )
        })
        .collect()
}

/// An element of the object list: a term, or a nested list.
#[derive(Clone, Debug)]
pub enum Arg {
    Term(TermPattern),
    List(Vec<TermPattern>),
}

/// Plan a `spk:hybridSearch` call.
pub(super) fn hybrid_leaf(
    p: &Planner<'_>,
    subjects: Vec<TermPattern>,
    args: Vec<Arg>,
    g: &ActiveGraph,
) -> Result<Node> {
    let shape = || bad("expected ((text arguments) (vector arguments) [limit] [options])");
    if subjects.is_empty() || subjects.len() > 4 {
        return Err(bad(
            "the subject is ?s or (?s ?score ?textRank ?vectorRank), each slot after ?s optional",
        ));
    }
    let var = |t: &TermPattern, name: &str| -> Result<VarId> {
        match t {
            TermPattern::Variable(_) | TermPattern::BlankNode(_) => match p.term_pattern(t) {
                super::plan::PT::V(v) => Ok(v),
                super::plan::PT::C(_) => unreachable!("a variable"),
            },
            _ => Err(bad(format!("{name} must be a variable"))),
        }
    };
    let subject = match p.term_pattern(&subjects[0]) {
        super::plan::PT::V(v) => PathEnd::Var(v),
        super::plan::PT::C(id) => PathEnd::Const(id),
    };
    let score = subjects.get(1).map(|t| var(t, "the score")).transpose()?;
    let text_rank = subjects
        .get(2)
        .map(|t| var(t, "the text rank"))
        .transpose()?;
    let vector_rank = subjects
        .get(3)
        .map(|t| var(t, "the vector rank"))
        .transpose()?;

    let mut args = args.into_iter();
    let text_args = match args.next() {
        Some(Arg::List(items)) => items,
        Some(Arg::Term(t @ TermPattern::Literal(_))) => vec![t],
        _ => return Err(shape()),
    };
    let Some(Arg::List(mut vector_args)) = args.next() else {
        return Err(shape());
    };
    let mut limit = DEFAULT_LIMIT;
    let mut rrf_k = DEFAULT_RRF_K;
    let mut weights = [1.0, 1.0];
    let mut seen = [false; 3];
    for a in args {
        let Arg::Term(TermPattern::Literal(l)) = a else {
            return Err(shape());
        };
        let mut once = |i: usize| {
            if std::mem::replace(&mut seen[i], true) {
                Err(bad(format!("{l} is given twice")))
            } else {
                Ok(())
            }
        };
        if l.datatype() != xsd::STRING {
            once(0)?;
            limit = l
                .value()
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=crate::vector::MAX_K).contains(n))
                .ok_or_else(|| bad(format!("the limit must be 1..={}", crate::vector::MAX_K)))?;
        } else if let Some(k) = l.value().strip_prefix("rrf:") {
            once(1)?;
            rrf_k = k
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|k| k.is_finite() && *k >= 0.0)
                .ok_or_else(|| bad(format!("rrf: needs a number of at least 0, got {k:?}")))?;
        } else if let Some(w) = l.value().strip_prefix("weights:") {
            once(2)?;
            let ws: Vec<f64> = w
                .split(',')
                .map(|x| x.trim().parse::<f64>())
                .collect::<std::result::Result<_, _>>()
                .map_err(|_| {
                    bad(format!(
                        "weights: needs two numbers, as in weights:1,0.5, got {w:?}"
                    ))
                })?;
            match ws.as_slice() {
                [t, v] if [t, v].iter().all(|x| x.is_finite() && **x >= 0.0) && t + v > 0.0 => {
                    weights = [*t, *v]
                }
                _ => {
                    return Err(bad(format!(
                        "weights: needs two numbers of at least 0, not both 0, got {w:?}"
                    )));
                }
            }
        } else {
            return Err(bad(format!("unexpected argument {l}")));
        }
    }

    // the two searches, planned as their own calls with outputs of their own
    let n = p.ctx.fresh_var();
    let hidden = |name: &str| {
        TermPattern::BlankNode(BlankNode::new_unchecked(format!("spkhybrid{n}{name}")))
    };
    let (ts, tscore, vs, vscore) = (hidden("ts"), hidden("tsc"), hidden("vs"), hidden("vsc"));
    let mut call = super::textpf::decode(vec![ts.clone(), tscore.clone()], text_args)?;
    if call.highlight.is_some() {
        return Err(bad("the text list takes no highlight: option"));
    }
    call.limit = call.limit.or(Some(DEFAULT_DEPTH));
    let text_node = p.text_leaf(call, g)?;
    // the vector list's k, or the default depth
    if !vector_args
        .iter()
        .skip(2)
        .any(|a| matches!(a, TermPattern::Literal(l) if l.datatype() != xsd::STRING))
    {
        if vector_args.len() < 2 {
            return Err(bad("the vector list is (predicate query [k] [options])"));
        }
        vector_args.insert(
            2,
            TermPattern::Literal(Literal::new_typed_literal(
                DEFAULT_DEPTH.to_string(),
                xsd::INTEGER,
            )),
        );
    }
    let vector_node = p.vector_leaf(vec![vs.clone(), vscore.clone()], vector_args, g)?;
    let v = |t: &TermPattern| var(t, "").expect("a hidden variable");
    let text_vars = text_node.vars.clone();
    let text = match text_node.kind {
        Kind::TextSearch(spec) => Some(spec),
        _ => None,
    };
    let vector_vars = vector_node.vars.clone();
    let vector = match vector_node.kind {
        Kind::VectorSearch(spec) => Some(spec),
        _ => None,
    };
    let graph_var = p.graph_filter(g)?.and_then(|(_, gv)| gv);
    let mut vars = Vec::new();
    for x in [
        match subject {
            PathEnd::Var(v) => Some(v),
            PathEnd::Const(_) => None,
        },
        score,
        text_rank,
        vector_rank,
        graph_var,
    ]
    .into_iter()
    .flatten()
    {
        if !vars.contains(&x) {
            vars.push(x);
        }
    }
    let desc = format!(
        "{} ← text [{}] + vector [{}] limit {limit} rrf {rrf_k} weights {},{}",
        vars.iter()
            .map(|v| format!("?{}", p.ctx.var_name(*v)))
            .collect::<Vec<_>>()
            .join(" "),
        // the searches without their hidden outputs
        text_node.desc.split_once("← ").map_or("", |d| d.1),
        vector_node.desc.split_once("← ").map_or("", |d| d.1),
        weights[0],
        weights[1],
    );
    let spec = HybridSpec {
        vector_lower_better: vector
            .as_ref()
            .is_some_and(|v| !v.metric.higher_is_better()),
        text,
        text_vars,
        text_s: v(&ts),
        text_score: v(&tscore),
        vector,
        vector_vars,
        vector_s: v(&vs),
        vector_score: v(&vscore),
        limit,
        rrf_k,
        weights,
        subject,
        score,
        text_rank,
        vector_rank,
        graph_var,
    };
    let mut node = Node::leaf(Kind::HybridSearch(Box::new(spec)), vars, limit as f64, desc);
    node.cost = text_node.cost + vector_node.cost + limit as f64;
    Ok(node)
}

/// A ranked entry: the subject, and its graph under `GRAPH ?g` (else undefined).
type Key = (Id, Id);

#[derive(Default)]
pub(super) struct Ranks<'a> {
    entries: FxHashMap<Key, usize>,
    _credit: Option<Charge<'a>>,
}

/// Worse scores sort last, then larger subject and graph IDs.
#[derive(Clone, Copy, Debug)]
struct Ranked(Key, f64);

impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .1
            .total_cmp(&self.1)
            .then_with(|| self.0.cmp(&other.0))
    }
}
impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Ranked {}

fn map_bytes<T>(n: usize) -> u64 {
    table_bytes_for::<T>(table_capacity(n)) as u64
}

/// One entry per key, its best score, ranked: one more than the number of keys with a
/// better score.
pub(super) fn ranks<'a>(
    ctx: &'a Ctx,
    t: &Table,
    s: VarId,
    score: VarId,
    graph: Option<VarId>,
    lower_better: bool,
    subject: &PathEnd,
) -> Result<Ranks<'a>> {
    let (Some(cs), Some(cscore)) = (t.col_of(s), t.col_of(score)) else {
        return Ok(Ranks::default());
    };
    let cg = graph.and_then(|g| t.col_of(g));
    let _hits = ctx.charge(bytes::<(Key, f64)>(t.len())?)?;
    let mut hits: Vec<(Key, f64)> = Vec::with_capacity(t.len());
    for r in 0..t.len() {
        if r % 4096 == 4095 {
            ctx.check()?;
        }
        let v = match ctx.value_checked(t.get(r, cscore))? {
            Some(Value::Float(f)) => f64::from(f32::from(f)),
            Some(Value::Double(d)) => f64::from(d),
            _ => f64::NAN,
        };
        if !v.is_nan() {
            let key = (t.get(r, cs), cg.map_or(Id::UNDEF, |c| t.get(r, c)));
            hits.push((key, if lower_better { -v } else { v }));
        }
    }
    // A search lists its best hits first, which the sort finds in one pass. Tied scores
    // share a rank, so their order does not matter.
    sparkles_budget::sort_checked_by(&mut hits, || ctx.check(), |a, b| Ok(b.1.total_cmp(&a.1)))?;
    ordered_ranks(ctx, hits.len(), subject, graph, |visit| {
        for (i, (key, score)) in hits.into_iter().enumerate() {
            if i.is_multiple_of(1024) {
                ctx.check()?;
            }
            visit(key, score);
        }
        Ok(())
    })
}

/// Each search orders hits best first, with equal scores adjacent. Ignore
/// duplicate keys without letting them advance the next competition rank.
fn ordered_ranks<'a>(
    ctx: &'a Ctx,
    count: usize,
    subject: &PathEnd,
    graph: Option<VarId>,
    scan: impl FnOnce(&mut dyn FnMut(Key, f64)) -> Result<()>,
) -> Result<Ranks<'a>> {
    // The first hit of a key is its best, and the keys ranked before it are the better
    // ones and its ties. A constant subject with no graph binding needs only its own
    // rank, which its first hit decides. It is still ranked among every key.
    let only = match (subject, graph) {
        (PathEnd::Const(s), None) => Some((*s, Id::UNDEF)),
        _ => None,
    };
    let credit = ctx.charge(map_bytes::<(Key, usize)>(count))?;
    let mut entries: FxHashMap<Key, usize> = FxHashMap::default();
    entries.reserve(count);
    let mut previous = None;
    let mut rank = 0;
    scan(&mut |key, score| {
        if score.is_nan() {
            return;
        }
        let next = entries.len() + 1;
        if let Entry::Vacant(entry) = entries.entry(key) {
            if previous != Some(score) {
                rank = next;
                previous = Some(score);
            }
            entry.insert(rank);
        }
    })?;
    if let Some(key) = only {
        let Some(&rank) = entries.get(&key) else {
            return Ok(Ranks::default());
        };
        drop(entries);
        credit.resize(map_bytes::<(Key, usize)>(1))?;
        entries = FxHashMap::from_iter([(key, rank)]);
    }
    Ok(Ranks {
        entries,
        _credit: Some(credit),
    })
}

type Counters = serde_json::Map<String, serde_json::Value>;

/// The text ranking of `t`, a text search of the call (`lenient`: a query string bound
/// by the data, which matches nothing when it does not parse).
fn text_ranks<'a>(
    ctx: &'a Ctx,
    spec: &HybridSpec,
    t: &TextSpec,
    lenient: bool,
    counters: &mut Counters,
) -> Result<Ranks<'a>> {
    #[cfg(feature = "text")]
    if !t.entity
        && !spec
            .graph_var
            .is_some_and(|g| g == spec.text_s || g == spec.text_score)
    {
        use crate::text::Reader;
        let charge = ctx.charge(0)?;
        let Some(Reader::Literal(reader)) =
            Reader::open_in(ctx, t, &spec.text_vars, None, lenient, &mut |n| {
                charge.resize(n)
            })?
        else {
            add_count(counters, "textHits", 0);
            return Ok(Ranks::default());
        };
        let mut count = 0;
        let ranks = ordered_ranks(
            ctx,
            reader.remaining(),
            &spec.subject,
            spec.graph_var,
            |visit| {
                reader.visit_ranked(ctx, |s, g, score| {
                    count += 1;
                    visit(
                        (s, spec.graph_var.map_or(Id::UNDEF, |_| g)),
                        f64::from(score),
                    );
                })
            },
        )?;
        add_count(counters, "textHits", count);
        return Ok(ranks);
    }
    // Entity rankings keep their own aggregation and output semantics.
    let table = crate::text::search_in(ctx, t, &spec.text_vars, None, lenient)?;
    add_count(counters, "textHits", table.len());
    ranks(
        ctx,
        &table,
        spec.text_s,
        spec.text_score,
        spec.graph_var,
        false,
        &spec.subject,
    )
}

/// All input rows of this pair supply the same query. Candidate subjects
/// restrict the search before top-k, and only the final join needs their
/// multiplicity. The search already returns hits in metric order.
fn vector_ranks<'a>(
    ctx: &'a Ctx,
    spec: &HybridSpec,
    v: &VectorSpec,
    query: Option<Id>,
    candidates: Option<(&Table, usize, &[usize])>,
    counters: &mut Counters,
) -> Result<Ranks<'a>> {
    let Some(pred) = v.pred else {
        add_count(counters, "vectorHits", 0);
        return Ok(Ranks::default());
    };
    let candidate = |i: usize| {
        let (input, col, rows) = candidates.expect("a candidate column");
        input.get(rows[i], col)
    };
    let Some(mut result) = super::exec::vector_hits(
        ctx,
        v,
        pred,
        query,
        candidates.map_or(1, |(_, _, rows)| rows.len()),
        candidates.map(|_| &candidate as _),
    )?
    else {
        add_count(counters, "vectorHits", 0);
        return Ok(Ranks::default());
    };
    // A query variable can also bind GRAPH ?g. Just as in the property
    // function, apply the binding to the selected hits, after top-k.
    if let Some(id) = query
        && spec.vector_query_var() == spec.graph_var
    {
        result.hits.retain(|h| Id(h.g) == id);
    }
    ctx.check_output_rows(result.hits.len())?;
    add_count(counters, "vectorHits", result.hits.len());
    record_method(counters, &result.info.method.into());
    ordered_ranks(
        ctx,
        result.hits.len(),
        &spec.subject,
        spec.graph_var,
        |visit| {
            for (i, h) in result.hits.iter().enumerate() {
                if i.is_multiple_of(1024) {
                    ctx.check()?;
                }
                let graph = spec.graph_var.map_or(Id::UNDEF, |_| Id(h.g));
                visit((Id(h.s), graph), f64::from(h.score));
            }
            Ok(())
        },
    )
}

fn record_method(counters: &mut Counters, method: &serde_json::Value) {
    let current = counters
        .entry("vectorMethod")
        .or_insert_with(|| method.clone());
    if current != method {
        *current = "mixed".into();
    }
}

#[cfg(feature = "text")]
#[test]
fn hybrid_text_error_precedes_external_embedding_request() {
    use crate::sparql::{QueryOptions, query};
    use crate::store::{Store, StoreOptions};
    use crate::vector::VectorIndexConfig;
    use crate::vector::embed::{EmbeddingConfig, Environment, mock::MockProvider};
    let mock = MockProvider::start(2);
    let store = Store::in_memory(StoreOptions::default());
    let mut env = Environment::default();
    env.outbound.allow_private = true;
    store.set_embedding_environment(Some(env));
    let mut cfg = VectorIndexConfig::new("urn:emb", 2);
    cfg.embedding =
        Some(EmbeddingConfig::new(&mock.url(), "mock").from_predicates(&["urn:description"]));
    store.create_vector_index("docs", cfg).unwrap();
    crate::sparql::update::update(
        &store,
        r#"PREFIX spk: <urn:x-sparkles:>
        INSERT DATA { <urn:s> <urn:emb> "[1,0]"^^spk:vector ;
            <http://www.w3.org/2000/01/rdf-schema#label> "fox" }"#,
        &QueryOptions::default(),
    )
    .unwrap();
    store.enable_text(Default::default()).unwrap();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let run = |lucene: &str| {
        pool.install(|| {
            let q = format!(
                r#"PREFIX spk: <urn:x-sparkles:>
            SELECT ?s {{ (?s ?score) spk:hybridSearch
            ((<http://www.w3.org/2000/01/rdf-schema#label> "{lucene}") (<urn:emb> "query") 1) }}"#
            );
            query(store.snapshot(), &q, &QueryOptions::default()).map(|_| ())
        })
    };
    assert!(run("(fox").unwrap_err().to_string().contains("text:query"));
    assert_eq!(mock.state().requests, 0);
    run("fox").unwrap();
    assert_eq!(mock.state().requests, 1);
}

#[test]
fn mixed_vector_methods_do_not_report_only_the_last_search() {
    let mut counters = Counters::default();
    for method in ["exact", "exact", "hnsw", "exact"] {
        record_method(&mut counters, &method.into());
    }
    assert_eq!(counters["vectorMethod"], "mixed");
}

fn add_count(counters: &mut Counters, name: &str, n: usize) {
    let before = counters.get(name).and_then(|x| x.as_u64()).unwrap_or(0);
    counters.insert(name.into(), (before + n as u64).into());
}

/// Evaluate a `spk:hybridSearch` call.
pub(super) fn search(ctx: &Ctx, spec: &HybridSpec, vars: &[VarId]) -> Result<(Table, Counters)> {
    let mut counters = serde_json::Map::new();
    // A finite grant may fit either leg alone but not their concurrent
    // scratch. Keep serial admission and error order in that case.
    let mut vector_counts = Counters::new();
    let mut text_leg = || match &spec.text {
        Some(t) => text_ranks(ctx, spec, t, false, &mut counters),
        None => Ok(Ranks::default()),
    };
    let mut vector_leg = || match &spec.vector {
        Some(v) => vector_ranks(ctx, spec, v, None, None, &mut vector_counts),
        None => Ok(Ranks::default()),
    };
    // Embedding text is an external side effect. Only dispatch local
    // vector queries before the fixed text query has succeeded.
    let local = spec
        .vector
        .as_ref()
        .is_some_and(|v| matches!(v.query, VectorQuery::Vector(_) | VectorQuery::Entity(_)));
    let (text, vector) = if spec.text.is_some()
        && local
        && ctx.mem_limit == u64::MAX
        && ctx.grant().is_none()
        && rayon::current_num_threads() > 1
    {
        let (t, v) = rayon::join(text_leg, vector_leg);
        (t?, v?)
    } else {
        let t = text_leg()?;
        ctx.check()?;
        (t, vector_leg()?)
    };
    counters.extend(vector_counts);
    ctx.check()?;
    let t = fuse(
        ctx,
        spec,
        &text.entries,
        &vector.entries,
        vars,
        &mut counters,
    )?;
    Ok((t, counters))
}

/// The most distinct pairs of query values a call over its group runs.
pub(super) const MAX_QUERIES: usize = 1000;

/// The pair of text and vector query values of each row of `input`, as a call over its
/// group searches them, or `None` for a row that lacks a value the call needs.
pub(super) fn query_key<'a>(
    spec: &HybridSpec,
    input: &'a Table,
) -> impl Fn(usize) -> Option<(Id, Id)> + 'a {
    let (qt, qv) = (spec.text_query_var(), spec.vector_query_var());
    let col = |v: Option<VarId>| v.and_then(|v| input.col_of(v));
    let (ct, cv) = (col(qt), col(qv));
    move |r| {
        let t = ct.map_or(Id::UNDEF, |c| input.get(r, c));
        let v = cv.map_or(Id::UNDEF, |c| input.get(r, c));
        ((qt.is_none() || t != Id::UNDEF) && (qv.is_none() || v != Id::UNDEF)).then_some((t, v))
    }
}

/// Evaluate a call over the rows of its group: one fusion per distinct pair of text and
/// vector query values, with `candidates:join` among the subjects of its rows, each joined
/// with the input rows of that pair.
pub(super) fn search_bound(
    ctx: &Ctx,
    spec: &HybridSpec,
    mut input: Table,
    note: &mut Option<String>,
) -> Result<(Table, Counters)> {
    let mut counters = serde_json::Map::new();
    let (qt, qv) = (spec.text_query_var(), spec.vector_query_var());
    let candidates = spec.vector.as_ref().is_some_and(|v| v.candidates);
    let cs = match spec.subject {
        PathEnd::Var(s) if candidates => input.col_of(s),
        _ => None,
    };
    // the rows of each pair of query values (a row without a needed value has none)
    let mut groups: FxHashMap<(Id, Id), Vec<usize>> = FxHashMap::default();
    let max_groups = input.len().min(MAX_QUERIES + 1);
    // At most four initial slots per group, then doubling. Include the
    // previous allocation during a group vector's last growth.
    let _group_credit = ctx.charge(sum(&[
        map_bytes::<((Id, Id), Vec<usize>)>(max_groups),
        bytes::<(Id, Id)>(max_groups)?,
        bytes::<[usize; 4]>(input.len())?,
    ])?)?;
    groups.reserve(max_groups);
    let mut order = Vec::with_capacity(max_groups);
    let key = query_key(spec, &input);
    let mut skipped = false;
    for r in 0..input.len() {
        if r % 1024 == 0 {
            ctx.check()?;
        }
        let Some((t, v)) = key(r) else {
            skipped = true;
            continue;
        };
        groups
            .entry((t, v))
            .or_insert_with(|| {
                order.push((t, v));
                Vec::new()
            })
            .push(r);
        if order.len() > MAX_QUERIES {
            break;
        }
    }
    if order.len() > MAX_QUERIES {
        return Err(Error::BudgetExceeded(crate::Budget {
            kind: crate::BudgetKind::Rows,
            limit: MAX_QUERIES as u64,
            requested: order.len() as u64,
        }));
    }
    // a ranking that depends on no input row is computed once
    let fixed_text = match (&spec.text, qt) {
        (Some(t), None) => Some(text_ranks(ctx, spec, t, false, &mut counters)?),
        (None, _) => Some(Ranks::default()),
        _ => None,
    };
    let fixed_vector = match (&spec.vector, qv, candidates) {
        (Some(v), None, false) => Some(vector_ranks(ctx, spec, v, None, None, &mut counters)?),
        (None, ..) => Some(Ranks::default()),
        _ => None,
    };
    let own = spec.output_vars();
    let mut hvars = own.clone();
    for v in [qt, qv].into_iter().flatten() {
        if !hvars.contains(&v) {
            hvars.push(v);
        }
    }
    let hits_credit = ctx.charge(0)?;
    let mut hits = Table::new(hvars.clone());
    // Cache only repeated inputs, through their last fusion. Ranks own
    // their retained credit. A candidate list varies by pair, so never
    // reuse that vector ranking. Keep bounded-grant execution streaming.
    let reuse = qt.is_some()
        && qv.is_some()
        && order.len() > 1
        && ctx.mem_limit == u64::MAX
        && ctx.grant().is_none();
    let mut text_cache = FxHashMap::default();
    let mut vector_cache = FxHashMap::default();
    // How many pairs still to fuse read each query value.
    let mut text_uses: FxHashMap<Id, usize> = FxHashMap::default();
    let mut vector_uses: FxHashMap<Id, usize> = FxHashMap::default();
    let _cache_credit = if reuse {
        let held = ctx.charge(
            sum(&[
                map_bytes::<(Id, Ranks<'_>)>(order.len()),
                map_bytes::<(Id, usize)>(order.len()),
            ])?
            .saturating_mul(2),
        )?;
        text_cache.reserve(order.len());
        vector_cache.reserve(order.len());
        text_uses.reserve(order.len());
        vector_uses.reserve(order.len());
        for &(t, v) in &order {
            *text_uses.entry(t).or_default() += 1;
            *vector_uses.entry(v).or_default() += 1;
        }
        Some(held)
    } else {
        None
    };
    for &(t, v) in &order {
        ctx.check()?;
        let rows = &groups[&(t, v)];
        let mut bound_text_ranks = None;
        let text = match (
            fixed_text.as_ref().or_else(|| text_cache.get(&t)),
            &spec.text,
        ) {
            (Some(r), _) => r,
            (None, Some(ts)) => bound_text_ranks.insert(match bound_text(ctx, ts, t)? {
                Some(one) => text_ranks(ctx, spec, &one, true, &mut counters)?,
                None => Ranks::default(),
            }),
            (None, None) => unreachable!("a missing text list is fixed"),
        };
        let mut bound_vector_ranks = None;
        let vector = match (
            fixed_vector.as_ref().or_else(|| vector_cache.get(&v)),
            &spec.vector,
        ) {
            (Some(r), _) => r,
            (None, Some(vs)) => &*bound_vector_ranks.insert(vector_ranks(
                ctx,
                spec,
                vs,
                qv.map(|_| v),
                cs.map(|c| (&input, c, rows.as_slice())),
                &mut counters,
            )?),
            (None, None) => unreachable!("a missing vector list is fixed"),
        };
        let mut fused = fuse(
            ctx,
            spec,
            &text.entries,
            &vector.entries,
            &own,
            &mut counters,
        )?;
        if reuse {
            let last = |uses: &mut FxHashMap<Id, usize>, id: Id| {
                let left = uses.get_mut(&id).expect("a counted query value");
                *left -= 1;
                *left == 0
            };
            if last(&mut text_uses, t) {
                text_cache.remove(&t);
            } else if let Some(ranks) = bound_text_ranks {
                text_cache.insert(t, ranks);
            }
            if !candidates {
                if last(&mut vector_uses, v) {
                    vector_cache.remove(&v);
                } else if let Some(ranks) = bound_vector_ranks {
                    vector_cache.insert(v, ranks);
                }
            }
        }
        // Keep both the transient group and earlier groups admitted while
        // growing the join input. All columns start with equal capacity.
        let capacity = fused.cols.first().map_or(fused.len(), Vec::capacity);
        let _group = ctx.charge(table_bytes(capacity, hvars.len()))?;
        for (var, id) in [(qt, t), (qv, v)] {
            if let Some(var) = var
                && !own.contains(&var)
                && fused.col_of(var).is_none()
            {
                fused.vars.push(var);
                fused.cols.push(vec![id; fused.len()]);
            }
        }
        let rows = hits
            .len()
            .checked_add(fused.len())
            .ok_or_else(|| bad("too many fused rows"))?;
        ctx.check_rows(rows)?;
        let old = hits.cols.first().map_or(hits.len(), Vec::capacity);
        let next = vec_grown(old, hits.len(), fused.len(), size_of::<Id>());
        if next > old {
            let new = table_bytes(next, hvars.len());
            hits_credit.resize(sum(&[hits_credit.bytes(), new])?)?;
            for col in &mut hits.cols {
                col.reserve_exact(next - col.len());
            }
            hits_credit.resize(new)?;
        }
        hits.append(fused);
    }
    let searches = groups.len();
    // The join treats UNDEF as a wildcard. Only rows with a query key
    // participate, even when their candidate subject is unbound. Compact
    // after the last candidate lookup, which uses the original row indices.
    if skipped {
        let _mask = ctx.charge(bytes::<bool>(input.len())?)?;
        let keep: Vec<_> = (0..input.len())
            .map(key)
            .map(|pair| pair.is_some())
            .collect();
        input.filter_rows(&keep);
    }
    let t = super::exec::join_noted(ctx, &input, &hits, false, note)?;
    *note = Some(format!("[{searches} fusions]"));
    counters.insert("fusions".into(), searches.into());
    Ok((t, counters))
}

/// The text search of a bound query string: `None` when the value is not a string.
pub(super) fn bound_text(ctx: &Ctx, ts: &TextSpec, value: Id) -> Result<Option<TextSpec>> {
    let Some(oxrdf::Term::Literal(l)) = ctx.term_checked(value)? else {
        return Ok(None);
    };
    let lang = match l.language() {
        Some(t) => Some(t.to_ascii_lowercase()),
        None if l.datatype() == xsd::STRING => None,
        None => return Ok(None),
    };
    let mut one = ts.clone();
    one.query = l.value().to_string();
    one.query_var = None;
    one.lang = ts.lang.clone().or(lang);
    Ok(Some(one))
}

/// Visit the union once. Sum text before vector, including zero-weight
/// contributions, so ties and the pre-limit count match the full fusion.
fn winners(
    text: &FxHashMap<Key, usize>,
    vector: &FxHashMap<Key, usize>,
    [wt, wv]: [f64; 2],
    k: f64,
    cap: usize,
    subject: Option<Id>,
    check: &dyn Fn() -> Result<()>,
) -> Result<(Vec<Ranked>, usize)> {
    let mut heap = BinaryHeap::with_capacity(cap);
    let mut count = 0;
    for (i, (&key, &rank)) in text.iter().chain(vector).enumerate() {
        if i % 1024 == 0 {
            check()?;
        }
        if subject.is_some_and(|s| s != key.0) || (i >= text.len() && text.contains_key(&key)) {
            continue;
        }
        let mut score = 0.0;
        if i < text.len() {
            score += crate::rank::rrf_term(wt, k, rank);
        }
        if let Some(&r) = vector.get(&key) {
            score += crate::rank::rrf_term(wv, k, r);
        }
        count += 1;
        let hit = Ranked(key, score);
        if heap.len() < cap {
            heap.push(hit);
        } else if let Some(mut worst) = heap.peek_mut()
            && hit < *worst
        {
            *worst = hit;
        }
    }
    // Reuse the heap allocation and poll even for a large output limit.
    let mut out = heap.into_vec();
    sparkles_budget::sort_checked(&mut out, check)?;
    Ok((out, count))
}

/// The fused rows of two rankings, best first, at most the call's limit.
fn fuse(
    ctx: &Ctx,
    spec: &HybridSpec,
    text: &FxHashMap<Key, usize>,
    vector: &FxHashMap<Key, usize>,
    vars: &[VarId],
    counters: &mut Counters,
) -> Result<Table> {
    let cap = spec.limit.min(text.len().saturating_add(vector.len()));
    let _winners = ctx.charge(bytes::<Ranked>(cap)?)?;
    let (fused, count) = winners(
        text,
        vector,
        spec.weights,
        spec.rrf_k,
        cap,
        match spec.subject {
            PathEnd::Const(s) => Some(s),
            PathEnd::Var(_) => None,
        },
        &|| ctx.check(),
    )?;
    add_count(counters, "fused", count);
    ctx.check_output(fused.len(), vars.len())?;
    let col = |v: Option<VarId>| v.and_then(|v| vars.iter().position(|x| *x == v));
    let cs = match spec.subject {
        PathEnd::Var(v) => col(Some(v)),
        PathEnd::Const(_) => None,
    };
    let (cscore, ctr, cvr, cg) = (
        col(spec.score),
        col(spec.text_rank),
        col(spec.vector_rank),
        col(spec.graph_var),
    );
    let int = |r: Option<usize>| r.map_or(Id::UNDEF, |r| Id::from_i64(r as i64).expect("a rank"));
    let mut t = Table::new(vars.to_vec());
    for col in &mut t.cols {
        col.reserve_exact(fused.len());
    }
    let mut row = vec![Id::UNDEF; vars.len()];
    for (i, Ranked((s, g), score)) in fused.into_iter().enumerate() {
        if i % 1024 == 0 {
            ctx.check()?;
        }
        let rt = text.get(&(s, g)).copied();
        let rv = vector.get(&(s, g)).copied();
        row.fill(Id::UNDEF);
        // the same variable in two slots must bind one value
        let mut ok = true;
        let mut set = |c: Option<usize>, id: Id| {
            if let Some(c) = c {
                if row[c] != Id::UNDEF && row[c] != id {
                    ok = false;
                }
                row[c] = id;
            }
        };
        set(cs, s);
        set(
            cscore,
            Id::from_f64(score).unwrap_or_else(|| ctx.intern_value(&Value::Double(score.into()))),
        );
        if rt.is_some() {
            set(ctr, int(rt));
        }
        if rv.is_some() {
            set(cvr, int(rv));
        }
        if spec.graph_var.is_some() {
            set(cg, g);
        }
        if ok {
            t.push_row(&row);
        }
    }
    Ok(t)
}

#[test]
fn direct_and_materialized_ranks_agree_and_refuse_an_undersized_map() {
    use crate::store::{Store, StoreOptions};
    let store = Store::in_memory(StoreOptions::default());
    let mut ctx = Ctx::new(store.snapshot());
    ctx.mem_limit = 1 << 20;
    ctx.enable_cursor_accounting().unwrap();
    let ctx = ctx.into_shared();
    let subject = PathEnd::Var(0);
    let mut table = Table::new(vec![0, 1]);
    let hits = [(1, 4.), (2, 4.), (1, 3.), (3, 2.)];
    for (s, score) in hits {
        table.push_row(&[Id::from_i64(s).unwrap(), Id::from_f64(score).unwrap()]);
    }
    let direct = || {
        ordered_ranks(&ctx, hits.len(), &subject, None, |visit| {
            for (s, score) in hits {
                visit((Id::from_i64(s).unwrap(), Id::UNDEF), score);
            }
            Ok(())
        })
    };
    let materialized = || ranks(&ctx, &table, 0, 1, None, false, &subject);
    assert_eq!(direct().unwrap().entries, materialized().unwrap().entries);
    let live = ctx.live_bytes();
    let map = map_bytes::<(Key, usize)>(hits.len());
    let held = ctx.charge(ctx.mem_limit - live - map).unwrap();
    assert_eq!(direct().unwrap().entries.len(), 3);
    held.resize(held.bytes() + 1).unwrap();
    for result in [direct(), materialized()] {
        assert!(matches!(
            result,
            Err(ref error) if super::ctx::is_memory_refusal(error)
        ));
        assert_eq!(ctx.live_bytes(), live + held.bytes());
    }
}

#[test]
fn constant_subject_keeps_global_competition_rank() {
    use crate::store::{Store, StoreOptions};
    let store = Store::in_memory(StoreOptions::default());
    let ctx = Ctx::new(store.snapshot());
    let mut t = Table::new(vec![0, 1]);
    for (s, score) in [(1, 2.), (1, 4.), (2, 2.), (3, 1.), (4, 4.)] {
        t.push_row(&[Id::from_i64(s).unwrap(), Id::from_f64(score).unwrap()]);
    }
    for lower in [true, false] {
        let all = ranks(&ctx, &t, 0, 1, None, lower, &PathEnd::Var(0)).unwrap();
        assert_eq!(all.entries.len(), 4);
        for n in 1..=5 {
            let s = Id::from_i64(n).unwrap();
            let one = ranks(&ctx, &t, 0, 1, None, lower, &PathEnd::Const(s)).unwrap();
            assert_eq!(one.entries.len(), usize::from(n != 5));
            assert_eq!(
                one.entries.get(&(s, Id::UNDEF)),
                all.entries.get(&(s, Id::UNDEF))
            );
        }
    }
}

#[test]
fn ranks_match_the_definition_for_ordered_and_mixed_hits() {
    use crate::store::{Store, StoreOptions};
    let store = Store::in_memory(StoreOptions::default());
    let ctx = Ctx::new(store.snapshot());
    let id = |n: usize| Id::from_i64(n as i64).unwrap();
    // Repeated subjects, graphs and scores, both zeros, and scores that do not count.
    let mut hits: Vec<(usize, usize, f64)> = (0..600)
        .map(|i| (i * 37 % 97, i % 3, ((i * 53 % 41) as f64 - 20.) / 8.))
        .collect();
    hits.extend([(200, 0, -0.), (201, 0, 0.), (202, 1, f64::NAN)]);
    for lower in [false, true] {
        let better = |a: f64, b: f64| if lower { a < b } else { a > b };
        let mut ordered = hits.clone();
        ordered.sort_by(|a, b| {
            let o = b.2.total_cmp(&a.2);
            if lower { o.reverse() } else { o }
        });
        for rows in [&hits, &ordered] {
            for graph in [None, Some(2)] {
                let mut t = Table::new(vec![0, 1, 2]);
                let mut best: FxHashMap<Key, f64> = FxHashMap::default();
                for &(s, g, score) in rows {
                    t.push_row(&[id(s), Id::from_f64(score).unwrap(), id(g)]);
                    if score.is_nan() {
                        continue;
                    }
                    let b = best
                        .entry((id(s), graph.map_or(Id::UNDEF, |_| id(g))))
                        .or_insert(score);
                    if better(score, *b) {
                        *b = score;
                    }
                }
                let expected: FxHashMap<Key, usize> = best
                    .iter()
                    .map(|(&k, &v)| (k, 1 + best.values().filter(|&&o| better(o, v)).count()))
                    .collect();
                let got = ranks(&ctx, &t, 0, 1, graph, lower, &PathEnd::Var(0)).unwrap();
                assert_eq!(got.entries, expected, "lower {lower}, graph {graph:?}");
            }
        }
    }
    assert_eq!(ctx.live_bytes(), 0);
}

#[test]
fn bounded_fusion_matches_full_sort_for_graph_ties_and_missing_ranks() {
    let keys = |i: u64| (Id(i / 7 + 1), Id(i % 7 + 1));
    let text: FxHashMap<_, _> = (0..4096)
        .map(|i| (keys(i), (i % 11 + 1) as usize))
        .collect();
    let vector: FxHashMap<_, _> = (1000..6000)
        .map(|i| (keys(i), (i % 13 + 1) as usize))
        .collect();
    for weights in [[1., 1.], [0., 1.], [2., 0.25]] {
        for subject in [None, Some(Id(200))] {
            let list = |r: &FxHashMap<Key, usize>| {
                r.iter()
                    .filter(|(key, _)| subject.is_none_or(|s| s == key.0))
                    .map(|(&key, &rank)| (key, rank))
                    .collect::<Vec<_>>()
            };
            let oracle = crate::rank::fuse_rrf(
                [(weights[0], list(&text)), (weights[1], list(&vector))],
                60.,
            );
            for cap in [0, 1, 7, 100, 6000] {
                let (got, count) =
                    winners(&text, &vector, weights, 60., cap, subject, &|| Ok(())).unwrap();
                assert_eq!(count, oracle.len());
                assert!(got.capacity() <= cap);
                assert!(
                    got.iter()
                        .map(|h| (h.0, h.1.to_bits()))
                        .eq(oracle.iter().take(cap).map(|h| (h.0, h.1.to_bits())))
                );
            }
        }
    }
    let polls = std::cell::Cell::new(0);
    assert!(matches!(
        winners(&text, &vector, [1., 1.], 60., 10, None, &|| {
            polls.set(polls.get() + 1);
            if polls.get() == 3 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        }),
        Err(Error::Cancelled)
    ));
}
