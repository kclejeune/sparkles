//! Bounded, SCC-stratified cross-focus memoization for `Engine::conforms(si, v)`.
//!
//! Shapes whose transitive dependency graph is pure (no node expressions or volatile SPARQL
//! functions) can safely cache `(ShapeId, Id) -> bool` across focus nodes whenever no shape
//! on the active recursion stack is reachable from `si`.

use crate::shapes::{Constraint, ShapeId, Shapes};
use rustc_hash::FxHashMap;
use spargebra::Query;
use spargebra::algebra::{
    AggregateExpression, Expression, Function, GraphPattern, OrderExpression,
};
use sparkles_core::id::Id;
use std::sync::RwLock;

/// Number of lock shards for concurrent parallel validation.
const CONFORMS_SHARDS: usize = 64;

/// Approximate memory cost per cached `(ShapeId, Id) -> CachedConform` entry including
/// hash-table load-factor and metadata overhead.
const BYTES_PER_ENTRY: usize = 32;

/// Default upper bound on memory retained by the `conforms` memo table (16 MiB).
const DEFAULT_MAX_BYTES: usize = 16 << 20;

/// Below this explicit memory budget, disable memoization so tight memory caps are never
/// disturbed by auxiliary cache overhead.
const MIN_BUDGET_BYTES: u64 = 256 * 1024;

/// Packed `(conforms, subdepth)` cache entry.
/// Bit 15 stores `conforms`; bits 0..=14 store the maximum stack-depth increase needed
/// while evaluating `(si, v)`, capped at `0x7FFF`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CachedConform(u16);

impl CachedConform {
    const CONFORMS_BIT: u16 = 0x8000;
    const SUBDEPTH_MASK: u16 = 0x7FFF;

    #[inline]
    pub(crate) fn new(conforms: bool, subdepth: usize) -> Self {
        let depth = (subdepth.min(Self::SUBDEPTH_MASK as usize)) as u16;
        let bits = if conforms {
            Self::CONFORMS_BIT | depth
        } else {
            depth
        };
        Self(bits)
    }

    #[inline]
    pub(crate) fn conforms(self) -> bool {
        (self.0 & Self::CONFORMS_BIT) != 0
    }

    #[inline]
    pub(crate) fn subdepth(self) -> usize {
        (self.0 & Self::SUBDEPTH_MASK) as usize
    }
}

/// Static SCC stratification of a [`Shapes`] graph for sound `conforms` memoization.
pub(crate) struct ShapeStratification {
    /// Tarjan SCC id per shape in reverse topological order: if `u` can reach `w`, then
    /// `scc_id[w] <= scc_id[u]`.
    scc_id: Vec<u32>,
    /// Whether `u` is in a cycle or can transitively reach any cycle.
    reaches_cycle: Vec<bool>,
    /// Whether `u` and every shape reachable from `u` are pure (deterministic and free of
    /// node-expression budget coupling).
    can_memo: Vec<bool>,
    /// For shapes with `!reaches_cycle[u]`, the static upper bound on stack depth added
    /// when evaluating `conforms(u, _)`.
    max_depth: Vec<u16>,
}

impl ShapeStratification {
    pub(crate) fn build(
        shapes: &Shapes,
        check: &impl Fn() -> sparkles_core::Result<()>,
    ) -> sparkles_core::Result<Self> {
        let n = shapes.shapes.len();
        let mut adj: Vec<Vec<ShapeId>> = Vec::with_capacity(n);
        let mut impure: Vec<bool> = Vec::with_capacity(n);

        for (i, shape) in shapes.shapes.iter().enumerate() {
            if i.is_multiple_of(256) {
                check()?;
            }
            let mut edges = Vec::new();
            let mut is_impure = shape.deactivated_expr.is_some()
                || shape.values.is_some()
                || shape.default_value.is_some();
            for c in &shape.constraints {
                match c {
                    Constraint::Not(s)
                    | Constraint::Node(s)
                    | Constraint::Property(s)
                    | Constraint::MemberShape(s) => edges.push(*s),
                    Constraint::And(ss) | Constraint::Or(ss) | Constraint::Xone(ss) => {
                        edges.extend_from_slice(ss);
                    }
                    Constraint::QualifiedMin(q) | Constraint::QualifiedMax(q) => {
                        edges.push(q.shape);
                        if q.disjoint {
                            edges.extend_from_slice(&q.siblings);
                        }
                    }
                    Constraint::Expression(_) | Constraint::NodeByExpression(_) => {
                        is_impure = true;
                    }
                    Constraint::Sparql(sc) if query_is_volatile(&sc.parsed) => {
                        is_impure = true;
                    }
                    Constraint::Component(cc) if query_is_volatile(&cc.parsed) => {
                        is_impure = true;
                    }
                    _ => {}
                }
            }
            adj.push(edges);
            impure.push(is_impure);
        }

        // Iterative Tarjan's SCC algorithm (produces SCCs in reverse topological order).
        let mut index_of = vec![u32::MAX; n];
        let mut lowlink = vec![0u32; n];
        let mut on_stack = vec![false; n];
        let mut tarjan_stack: Vec<ShapeId> = Vec::new();
        let mut next_index = 0u32;
        let mut scc_id = vec![0u32; n];
        let mut sccs: Vec<Vec<ShapeId>> = Vec::new();

        // Explicit DFS call stack: (node, next_edge_index).
        let mut dfs: Vec<(ShapeId, usize)> = Vec::new();
        for start in 0..n {
            if start.is_multiple_of(256) {
                check()?;
            }
            if index_of[start] != u32::MAX {
                continue;
            }
            index_of[start] = next_index;
            lowlink[start] = next_index;
            next_index += 1;
            tarjan_stack.push(start);
            on_stack[start] = true;
            dfs.push((start, 0));

            while let Some((u, edge_idx)) = dfs.last_mut() {
                let u = *u;
                if *edge_idx < adj[u].len() {
                    let w = adj[u][*edge_idx];
                    *edge_idx += 1;
                    if index_of[w] == u32::MAX {
                        index_of[w] = next_index;
                        lowlink[w] = next_index;
                        next_index += 1;
                        tarjan_stack.push(w);
                        on_stack[w] = true;
                        dfs.push((w, 0));
                    } else if on_stack[w] {
                        lowlink[u] = lowlink[u].min(index_of[w]);
                    }
                } else {
                    dfs.pop();
                    if let Some(&(parent, _)) = dfs.last() {
                        lowlink[parent] = lowlink[parent].min(lowlink[u]);
                    }
                    if lowlink[u] == index_of[u] {
                        let id = sccs.len() as u32;
                        let mut members = Vec::new();
                        while let Some(v) = tarjan_stack.pop() {
                            on_stack[v] = false;
                            scc_id[v] = id;
                            members.push(v);
                            if v == u {
                                break;
                            }
                        }
                        sccs.push(members);
                    }
                }
            }
        }

        let mut scc_impure = vec![false; sccs.len()];
        let mut scc_reaches_cycle = vec![false; sccs.len()];
        let mut can_memo = vec![false; n];
        let mut reaches_cycle = vec![false; n];
        let mut max_depth = vec![u16::MAX; n];

        // Tarjan emits SCCs in reverse topological order: all outgoing edges go to
        // strictly smaller SCC ids (or stay within the same SCC).
        for (sid, members) in sccs.iter().enumerate() {
            if sid.is_multiple_of(256) {
                check()?;
            }
            let sid_u32 = sid as u32;
            let mut imp = members.iter().any(|&u| impure[u]);
            let mut cyc = members.len() > 1 || members.iter().any(|&u| adj[u].contains(&u));
            for &u in members {
                for &w in &adj[u] {
                    let w_sid = scc_id[w];
                    if w_sid != sid_u32 {
                        imp |= scc_impure[w_sid as usize];
                        cyc |= scc_reaches_cycle[w_sid as usize];
                    }
                }
            }
            scc_impure[sid] = imp;
            scc_reaches_cycle[sid] = cyc;
            for &u in members {
                can_memo[u] = !imp;
                reaches_cycle[u] = cyc;
                if !cyc {
                    let child_max = adj[u].iter().map(|&w| max_depth[w]).max().unwrap_or(0);
                    max_depth[u] = child_max.saturating_add(1);
                }
            }
        }

        Ok(Self {
            scc_id,
            reaches_cycle,
            can_memo,
            max_depth,
        })
    }

    /// Whether `conforms(si, v, cx)` can safely read/write the cross-focus memo table given
    /// the current recursion stack `stack`.
    ///
    /// * Acyclic pure shapes are always stack-independent (no shape on `stack` can be
    ///   reached from `si`, otherwise they would form a cycle).
    /// * Cyclic pure shapes (or shapes reaching a cycle) are stack-independent whenever
    ///   every active shape on `stack` lies strictly upstream of `si`'s SCC (`scc_id[anc] >
    ///   scc_id[si]`), so `si` cannot reach any frame on `stack`.
    #[inline]
    pub(crate) fn is_memo_eligible(&self, si: ShapeId, stack: &[(ShapeId, Id)]) -> bool {
        if !self.can_memo[si] {
            return false;
        }
        if !self.reaches_cycle[si] {
            return true;
        }
        let target_scc = self.scc_id[si];
        stack.iter().all(|&(anc, _)| self.scc_id[anc] > target_scc)
    }

    #[inline]
    pub(crate) fn reaches_cycle(&self, si: ShapeId) -> bool {
        self.reaches_cycle[si]
    }

    #[inline]
    pub(crate) fn max_depth(&self, si: ShapeId) -> usize {
        self.max_depth[si] as usize
    }
}

type ShardMap = RwLock<FxHashMap<(ShapeId, Id), CachedConform>>;

/// Bounded sharded cache mapping `(ShapeId, Id)` to [`CachedConform`].
pub(crate) struct ConformsMemo {
    max_per_shard: usize,
    shards: Box<[ShardMap]>,
    #[cfg(test)]
    hits: std::sync::atomic::AtomicUsize,
}

impl ConformsMemo {
    pub(crate) fn new(mem_budget: Option<u64>) -> Self {
        let max_per_shard = Self::per_shard_cap(mem_budget);
        let shards = (0..CONFORMS_SHARDS)
            .map(|_| RwLock::new(FxHashMap::default()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            max_per_shard,
            shards,
            #[cfg(test)]
            hits: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    #[cfg(test)]
    pub(crate) fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Tighten the cache capacity if an enclosing caller provides a smaller memory budget.
    pub(crate) fn tighten_budget(&mut self, mem_budget: Option<u64>) {
        self.max_per_shard = self.max_per_shard.min(Self::per_shard_cap(mem_budget));
    }

    fn per_shard_cap(mem_budget: Option<u64>) -> usize {
        let cap_bytes = match mem_budget {
            Some(m) if m < MIN_BUDGET_BYTES => 0,
            Some(m) => ((m / 8) as usize).min(DEFAULT_MAX_BYTES),
            None => DEFAULT_MAX_BYTES,
        };
        (cap_bytes / BYTES_PER_ENTRY) / CONFORMS_SHARDS
    }

    #[inline]
    fn shard_idx(si: ShapeId, v: Id) -> usize {
        let h = (si as u64).wrapping_mul(0x517cc1b727220a95) ^ v.0.wrapping_mul(0x9e3779b97f4a7c15);
        ((h ^ (h >> 32)) as usize) & (CONFORMS_SHARDS - 1)
    }

    #[inline]
    pub(crate) fn get(&self, si: ShapeId, v: Id) -> Option<CachedConform> {
        if self.max_per_shard == 0 {
            return None;
        }
        let hit = self.shards[Self::shard_idx(si, v)]
            .read()
            .unwrap()
            .get(&(si, v))
            .copied();
        #[cfg(test)]
        if hit.is_some() {
            self.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        hit
    }

    #[inline]
    pub(crate) fn insert(&self, si: ShapeId, v: Id, val: CachedConform) {
        if self.max_per_shard == 0 {
            return;
        }
        let mut map = self.shards[Self::shard_idx(si, v)].write().unwrap();
        if map.len() < self.max_per_shard {
            map.insert((si, v), val);
        }
    }
}

/// Whether a SPARQL query calls a volatile function whose result may vary across calls.
pub(crate) fn query_is_volatile(q: &Query) -> bool {
    let root = match q {
        Query::Select { pattern, .. }
        | Query::Ask { pattern, .. }
        | Query::Construct { pattern, .. }
        | Query::Describe { pattern, .. } => pattern,
    };
    pattern_is_volatile(root)
}

fn pattern_is_volatile(root: &GraphPattern) -> bool {
    enum Item<'a> {
        Pat(&'a GraphPattern),
        Expr(&'a Expression),
        Agg(&'a AggregateExpression),
    }

    let mut stack = vec![Item::Pat(root)];
    while let Some(item) = stack.pop() {
        match item {
            Item::Pat(gp) => match gp {
                GraphPattern::Bgp { .. }
                | GraphPattern::Path { .. }
                | GraphPattern::Values { .. } => {}
                GraphPattern::Join { left, right }
                | GraphPattern::Lateral { left, right }
                | GraphPattern::Union { left, right }
                | GraphPattern::Minus { left, right }
                | GraphPattern::SemiJoin { left, right }
                | GraphPattern::AntiJoin { left, right } => {
                    stack.push(Item::Pat(left));
                    stack.push(Item::Pat(right));
                }
                GraphPattern::LeftJoin {
                    left,
                    right,
                    expression,
                } => {
                    stack.push(Item::Pat(left));
                    stack.push(Item::Pat(right));
                    if let Some(e) = expression {
                        stack.push(Item::Expr(e));
                    }
                }
                GraphPattern::Filter { expr, inner } => {
                    stack.push(Item::Pat(inner));
                    stack.push(Item::Expr(expr));
                }
                GraphPattern::Graph { inner, .. }
                | GraphPattern::Distinct { inner }
                | GraphPattern::Reduced { inner }
                | GraphPattern::Slice { inner, .. }
                | GraphPattern::Project { inner, .. }
                | GraphPattern::Service { inner, .. } => {
                    stack.push(Item::Pat(inner));
                }
                GraphPattern::Extend {
                    inner, expression, ..
                }
                | GraphPattern::Assign {
                    inner, expression, ..
                }
                | GraphPattern::Unfold {
                    inner, expression, ..
                } => {
                    stack.push(Item::Pat(inner));
                    stack.push(Item::Expr(expression));
                }
                GraphPattern::OrderBy { inner, expression } => {
                    stack.push(Item::Pat(inner));
                    for o in expression {
                        let e = match o {
                            OrderExpression::Asc(e) | OrderExpression::Desc(e) => e,
                        };
                        stack.push(Item::Expr(e));
                    }
                }
                GraphPattern::Group {
                    inner, aggregates, ..
                } => {
                    stack.push(Item::Pat(inner));
                    for (_, a) in aggregates {
                        stack.push(Item::Agg(a));
                    }
                }
            },
            Item::Agg(agg) => match agg {
                AggregateExpression::CountSolutions { .. } => {}
                AggregateExpression::FunctionCall { expr, .. } => stack.push(Item::Expr(expr)),
                AggregateExpression::Fold {
                    expr, value, order, ..
                } => {
                    stack.push(Item::Expr(expr));
                    if let Some(v) = value {
                        stack.push(Item::Expr(v));
                    }
                    for o in order {
                        let e = match o {
                            OrderExpression::Asc(e) | OrderExpression::Desc(e) => e,
                        };
                        stack.push(Item::Expr(e));
                    }
                }
            },
            Item::Expr(expr) => match expr {
                Expression::FunctionCall(
                    Function::Rand
                    | Function::Now
                    | Function::Uuid
                    | Function::StrUuid
                    | Function::BNode,
                    _,
                ) => return true,
                Expression::FunctionCall(_, args) | Expression::Coalesce(args) => {
                    for a in args {
                        stack.push(Item::Expr(a));
                    }
                }
                Expression::Or(a, b)
                | Expression::And(a, b)
                | Expression::Equal(a, b)
                | Expression::SameTerm(a, b)
                | Expression::Greater(a, b)
                | Expression::GreaterOrEqual(a, b)
                | Expression::Less(a, b)
                | Expression::LessOrEqual(a, b)
                | Expression::Add(a, b)
                | Expression::Subtract(a, b)
                | Expression::Multiply(a, b)
                | Expression::Divide(a, b) => {
                    stack.push(Item::Expr(a));
                    stack.push(Item::Expr(b));
                }
                Expression::In(a, bs) => {
                    stack.push(Item::Expr(a));
                    for b in bs {
                        stack.push(Item::Expr(b));
                    }
                }
                Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => {
                    stack.push(Item::Expr(a))
                }
                Expression::If(a, b, c) => {
                    stack.push(Item::Expr(a));
                    stack.push(Item::Expr(b));
                    stack.push(Item::Expr(c));
                }
                Expression::Exists(p) => stack.push(Item::Pat(p)),
                Expression::NamedNode(_)
                | Expression::Literal(_)
                | Expression::Variable(_)
                | Expression::Bound(_) => {}
            },
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::DataGraph;
    use crate::validate::{Engine, ValidateOptions};
    use crate::vocab::SH_NS;
    use oxrdf::{NamedNode, Term};
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};
    use std::fmt::Write;

    #[test]
    fn shared_node_shape_memoizes_cross_focus_and_matches_uncached() {
        let store = Store::in_memory(StoreOptions::default());
        let mut data = String::from("@prefix ex: <http://ex.org/> .\n");
        for d in 0..10 {
            writeln!(data, "ex:dept{d} a ex:Dept .").unwrap();
            if d % 2 == 0 {
                writeln!(data, "ex:dept{d} ex:label \"Dept {d}\" .").unwrap();
            }
        }
        for i in 0..400 {
            writeln!(data, "ex:emp{i} a ex:Emp ; ex:dept ex:dept{} .", i % 10).unwrap();
        }
        store
            .load(&[Source::from_bytes(
                data.into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> . @prefix ex: <http://ex.org/> .
                 ex:DeptShape a sh:NodeShape ;
                     sh:property [ sh:path ex:label ; sh:minCount 1 ] .
                 ex:EmpShape a sh:NodeShape ;
                     sh:targetClass ex:Emp ;
                     sh:property [ sh:path ex:dept ; sh:node ex:DeptShape ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        let (dg, ids) = DataGraph::new(snap.clone(), None, &[], &[], &shapes).unwrap();
        let cached_opts = ValidateOptions {
            parallel: false,
            ..Default::default()
        };
        let engine = Engine::new(&shapes, &dg, ids.clone(), &cached_opts).unwrap();
        let cached = engine.run_all_for_test().unwrap();
        assert_eq!(cached.results.len(), 200);
        // 400 employees reference 10 departments => 390 memo hits.
        assert_eq!(engine.memo_hits(), 390);

        // Tight budget disables memoization and must produce the identical report.
        let uncached_opts = ValidateOptions {
            parallel: false,
            query_memory: Some(64 * 1024),
            ..Default::default()
        };
        let uncached_engine = Engine::new(&shapes, &dg, ids, &uncached_opts).unwrap();
        let uncached = uncached_engine.run_all_for_test().unwrap();
        assert_eq!(uncached_engine.memo_hits(), 0);
        assert_eq!(cached, uncached);
    }

    #[test]
    fn recursive_and_negated_cycles_preserve_exact_semantics() {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"@prefix ex: <http://ex.org/> .
                  ex:a a ex:Node ; ex:next ex:b .
                  ex:b a ex:Node ; ex:next ex:a .
                  ex:c a ex:Node ; ex:next ex:c .
                  ex:d a ex:Node ; ex:next ex:e .
                  ex:e a ex:Node .
                  ex:holder1 a ex:Holder ; ex:ref ex:a .
                  ex:holder2 a ex:Holder ; ex:ref ex:a .
                  ex:holder3 a ex:Holder ; ex:ref ex:c .
                  ex:holder4 a ex:Holder ; ex:ref ex:c ."
                    .to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        // Mutual recursion through sh:not + entry from an outside HolderShape.
        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> . @prefix ex: <http://ex.org/> .
                 ex:RecShape a sh:NodeShape ;
                     sh:targetClass ex:Node ;
                     sh:property [ sh:path ex:next ; sh:not ex:RecShape ] .
                 ex:HolderShape a sh:NodeShape ;
                     sh:targetClass ex:Holder ;
                     sh:property [ sh:path ex:ref ; sh:node ex:RecShape ] ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();

        let rec_id =
            shapes.by_node[&Term::NamedNode(NamedNode::new_unchecked("http://ex.org/RecShape"))];
        let strat = ShapeStratification::build(&shapes, &|| Ok(())).unwrap();
        assert!(strat.reaches_cycle(rec_id));
        // Inside its own SCC, memo is ineligible.
        assert!(!strat.is_memo_eligible(rec_id, &[(rec_id, Id::from_bool(true))]));
        // From outside (empty stack), memo IS eligible.
        assert!(strat.is_memo_eligible(rec_id, &[]));

        let cached = crate::validate(
            &snap,
            &shapes,
            &ValidateOptions {
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        let uncached = crate::validate(
            &snap,
            &shapes,
            &ValidateOptions {
                parallel: false,
                query_memory: Some(64 * 1024),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cached, uncached);
    }

    #[test]
    fn volatile_sparql_shape_is_not_memoized() {
        let shapes = Shapes::parse(
            &format!(
                "@prefix sh: <{SH_NS}> . @prefix ex: <http://ex.org/> .
                 ex:Volatile a sh:NodeShape ;
                     sh:sparql [ sh:select 'SELECT $this WHERE {{ FILTER(RAND() > 0.5) }}' ] .
                 ex:Outer a sh:NodeShape ;
                     sh:node ex:Volatile ."
            ),
            RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let strat = ShapeStratification::build(&shapes, &|| Ok(())).unwrap();
        let vol =
            shapes.by_node[&Term::NamedNode(NamedNode::new_unchecked("http://ex.org/Volatile"))];
        let outer =
            shapes.by_node[&Term::NamedNode(NamedNode::new_unchecked("http://ex.org/Outer"))];
        assert!(!strat.is_memo_eligible(vol, &[]));
        assert!(!strat.is_memo_eligible(outer, &[]));
    }
}
