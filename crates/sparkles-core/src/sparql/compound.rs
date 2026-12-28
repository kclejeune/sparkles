//! Demand-driven compound property paths. A depth-first walk visits the
//! product of the active graph and the compiled path. The accepting state
//! is shared by all alternatives, so visiting (node, Accept) once gives
//! exactly one solution per endpoint, even through nullable cycles.

use super::charged::{Account, Charged, IdBuildHasher};
use super::ctx::Ctx;
use super::exec::{StartNodes, is_node_in_graph};
use super::plan::{CompoundPath, GraphFilter, Identity, PathEnd, PathSpec, PathStep};
use super::table::{Materialized, Table, VarId};
use crate::error::Result;
use crate::id::Id;
use crate::index::Perm;
use crate::store::Chunk;

#[cfg(test)]
thread_local! {
    pub(super) static MATERIALIZE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static EDGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct Frame {
    node: u64,
    pc: usize,
    from: u64,
}

struct Search<A: Account> {
    seen: Charged<hashbrown::HashSet<(u64, usize), IdBuildHasher>, A>,
    stack: Charged<Vec<Frame>, A>,
}

impl<A: Account> Search<A> {
    fn reset(&mut self) -> Result<()> {
        self.stack.clear();
        // Clearing writes the whole control array. After a large walk,
        // allow one smaller walk to reuse it, then release sparse tables
        // so a run of leaves cannot keep clearing a hub-sized allocation.
        if self.seen.capacity() > self.seen.len().saturating_mul(4).max(256) {
            self.seen.clear_free()?;
        } else {
            self.seen.clear();
        }
        Ok(())
    }

    fn visit(&mut self, ctx: &Ctx, node: u64, pc: usize) -> Result<()> {
        if !self.seen.contains(&(node, pc)) {
            self.seen.reserve_checked(1, || ctx.check())?;
            self.seen.insert_reserved((node, pc));
            self.stack.push(Frame { node, pc, from: 0 })?;
        }
        Ok(())
    }

    fn next(&mut self, ctx: &Ctx, path: &CompoundPath, graph: &GraphFilter) -> Result<Option<u64>> {
        while let Some(frame) = self.stack.pop() {
            ctx.check()?;
            let Frame { node, pc, from } = frame;
            let (perm, lo, hi, exclude, next) = match &path.code[pc] {
                PathStep::Accept => {
                    self.visit(ctx, node, path.first)?;
                    return Ok(Some(node));
                }
                PathStep::Split(a, b) => {
                    self.visit(ctx, node, *b)?;
                    self.visit(ctx, node, *a)?;
                    continue;
                }
                PathStep::Link(p, rev, next) => (
                    if *rev { Perm::Pos } else { Perm::Pso },
                    [*p, node, from, 0],
                    [*p, node, u64::MAX, u64::MAX],
                    None,
                    *next,
                ),
                // Order by neighbour before predicate. Once one predicate in
                // any visible graph matches, skip the entire neighbour run.
                PathStep::Except(range, rev, next) => (
                    if *rev { Perm::Osp } else { Perm::Sop },
                    [node, from, 0, 0],
                    [node, u64::MAX, u64::MAX, u64::MAX],
                    Some(&path.excluded[range.clone()]),
                    *next,
                ),
            };
            let dest = if exclude.is_some() { 1 } else { 2 };
            let mut hit = None;
            let mut scanned = 0usize;
            let mut take = |y: u64, predicate: u64, g: u64| -> Result<bool> {
                #[cfg(test)]
                EDGES.set(EDGES.get() + 1);
                scanned += 1;
                if scanned.is_multiple_of(1024) {
                    ctx.check()?;
                }
                if graph.accepts(g)
                    && !self.seen.contains(&(y, next))
                    && !exclude.is_some_and(|set| set.binary_search(&predicate).is_ok())
                {
                    hit = Some(y);
                    return Ok(false);
                }
                Ok(true)
            };
            ctx.snap.scan_between_cols_checked(
                perm,
                lo,
                hi,
                0b1100 | (1 << dest),
                || ctx.check(),
                |chunk| match chunk {
                    Chunk::Row(k) => take(k[dest], k[2], k[3]),
                    Chunk::Block(b, start, end) => {
                        for i in start..end {
                            if !take(b.cols[dest][i], b.cols[2][i], b.cols[3][i])? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }
                },
            )?;
            if let Some(y) = hit {
                if let Some(from) = y.checked_add(1) {
                    self.stack.push(Frame { from, ..frame })?;
                }
                self.visit(ctx, y, next)?;
            }
        }
        Ok(None)
    }
}

/// One solution, with the row whose bindings it extends.
pub(super) struct Pair {
    row: usize,
    s: Id,
    o: Id,
    gid: Option<Id>,
}

impl Pair {
    pub(super) fn append(&self, spec: &PathSpec, input: Option<&Table>, output: &mut Table) {
        for (col, &v) in output.cols.iter_mut().zip(&output.vars) {
            let value = if matches!(spec.subj, PathEnd::Var(s) if s==v) {
                self.s
            } else if matches!(spec.obj, PathEnd::Var(o) if o==v) {
                self.o
            } else if spec.graph_var == Some(v) {
                self.gid.expect("named graph")
            } else {
                input
                    .and_then(|t| t.col_of(v).map(|c| t.cols[c][self.row]))
                    .unwrap_or(Id::UNDEF)
            };
            col.push(value);
        }
        output.len += 1;
    }
}

pub(super) struct Walk<A: Account> {
    search: Search<A>,
    graphs: Charged<Vec<Id>, A>,
    graph: usize,
    row: usize,
    starts: Option<StartNodes>,
    chunk: std::vec::IntoIter<u64>,
    charge: A,
    active: Option<(u64, Option<u64>)>,
}

impl<A: Account> Walk<A> {
    pub(super) fn new(ctx: &Ctx, spec: &PathSpec, account: impl Fn() -> Result<A>) -> Result<Self> {
        let mut graphs = Charged::<Vec<Id>, _>::empty(account()?)?;
        if spec.graph_var.is_some() {
            ctx.snap.for_each_graph_id_checked(
                || ctx.check(),
                |id| {
                    if spec.graph.accepts(id.0) {
                        graphs.push(id)?;
                    }
                    Ok(())
                },
            )?;
        }
        Ok(Self {
            search: Search {
                seen: Charged::empty(account()?)?,
                stack: Charged::empty(account()?)?,
            },
            graphs,
            graph: 0,
            row: 0,
            starts: None,
            chunk: Vec::new().into_iter(),
            charge: account()?,
            active: None,
        })
    }

    pub(super) fn next(
        &mut self,
        ctx: &Ctx,
        spec: &PathSpec,
        input: Option<&Table>,
    ) -> Result<Option<Pair>> {
        let path = spec.compound.as_ref().expect("compiled closure");
        let (source, dest) = if path.reverse {
            (&spec.obj, &spec.subj)
        } else {
            (&spec.subj, &spec.obj)
        };
        let repeated = matches!((source,dest),(PathEnd::Var(s),PathEnd::Var(o)) if s==o);
        let graph_count = if spec.graph_var.is_some() {
            self.graphs.len()
        } else {
            1
        };
        while self.graph < graph_count {
            ctx.check()?;
            let gid = self.graphs.get(self.graph).copied();
            let named = gid.map(|g| GraphFilter::One(g.0));
            let graph = named.as_ref().unwrap_or(&spec.graph);
            if self.row == input.map_or(1, |t| t.len) {
                self.graph += 1;
                self.row = 0;
                continue;
            }
            if self.active.is_none() {
                let bound = |end: &PathEnd| match end {
                    PathEnd::Const(id) => Some(id.0),
                    PathEnd::Var(v) if Some(*v) == spec.graph_var => gid.map(|g| g.0),
                    PathEnd::Var(v) => input
                        .and_then(|t| t.col_of(*v).map(|c| t.cols[c][self.row]))
                        .filter(|id| !id.is_undef())
                        .map(|id| id.0),
                };
                let start = if let Some(x) = bound(source) {
                    // Constant zero-length paths need no triple. A binding
                    // joined to a variable-variable path must be a graph node.
                    let needs_node = match (source, dest) {
                        (PathEnd::Var(_), PathEnd::Var(_)) => {
                            spec.min == 0 || path.identity != Identity::Never
                        }
                        _ => spec.min > 0 && path.identity == Identity::GraphNode,
                    };
                    if needs_node && !is_node_in_graph(ctx, graph, x)? {
                        self.row += 1;
                        continue;
                    }
                    x
                } else {
                    if self.chunk.len() == 0 {
                        // Keep the first pull small for ASK and LIMIT. Subsequent
                        // refills can amortize seeks over a full chunk.
                        let limit = if self.starts.is_none() {
                            32
                        } else {
                            usize::MAX
                        };
                        let starts = self.starts.get_or_insert_with(|| StartNodes::new(spec));
                        self.chunk = Vec::new().into_iter();
                        let Some(chunk) =
                            starts.next_admitted_owned(ctx, graph, &mut self.charge, limit)?
                        else {
                            self.starts = None;
                            self.row += 1;
                            continue;
                        };
                        self.chunk = chunk.into_iter();
                    }
                    self.chunk.next().expect("nonempty start chunk")
                };
                self.active = Some((start, if repeated { Some(start) } else { bound(dest) }));
                self.search.reset()?;
                self.search
                    .visit(ctx, start, if spec.min == 0 { 0 } else { path.first })?;
            }
            let (start, target) = self.active.unwrap();
            while let Some(y) = self.search.next(ctx, path, graph)? {
                if target.is_some_and(|end| y != end) {
                    continue;
                }
                if target.is_some() {
                    // A fixed pair can match only once.
                    self.search.stack.clear();
                }
                let (s, o) = if path.reverse {
                    (Id(y), Id(start))
                } else {
                    (Id(start), Id(y))
                };
                return Ok(Some(Pair {
                    row: self.row,
                    s,
                    o,
                    gid,
                }));
            }
            self.active = None;
            if self.starts.is_none() {
                self.row += 1;
            }
        }
        Ok(None)
    }
}

pub(super) fn evaluate(
    ctx: &Ctx,
    spec: &PathSpec,
    input: Option<&Table>,
    vars: &[VarId],
) -> Result<Table> {
    let mut walk = Walk::new(ctx, spec, || ctx.charge(0))?;
    let mut output = Materialized::empty_fast(ctx, vars, &[])?;
    while let Some(pair) = walk.next(ctx, spec, input)? {
        let len = output.table.len + 1;
        ctx.check_output_rows(len)?;
        output.reserve_rows(ctx, len)?;
        pair.append(spec, input, &mut output.table);
    }
    Ok(output.into_fast_parts()?.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{GraphAccess, GraphRule, Graphs};
    use crate::io::{RdfFormat, Source};
    use crate::sparql::{CursorOptions, QueryExecution, QueryOptions, query, query_cursor};
    use crate::store::{Store, StoreOptions};
    use std::sync::Arc;

    fn store(data: &str) -> Store {
        let s = Store::in_memory(StoreOptions::default());
        s.load(&[Source::from_bytes(
            format!("@prefix : <urn:> .\n{data}").into_bytes(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
        s
    }

    const DATA: &str = "
        :a :p :m, :n . :m :q :b, :c . :n :q :b .
        :b :p :u . :c :p :v . :u :q :d . :v :q :d .
        :d :p :w . :w :q :a . :a :r :d . :k :p :k ; :q :k .
        :isolated :other 1 .
        :g { :a :p :b . :b :q :c . }
        :h { :b :q :d . :c :p :m . :m :q :z . }
    ";

    fn answer(store: &Store, text: &str, opts: &QueryOptions, cursor: bool) -> (bool, Vec<String>) {
        let q = format!("PREFIX : <urn:> {text}");
        let r = if cursor {
            query_cursor(
                store.snapshot(),
                &q,
                opts,
                &CursorOptions {
                    batch_rows: 1,
                    ..Default::default()
                },
            )
            .unwrap()
            .collect()
            .unwrap()
        } else {
            query(store.snapshot(), &q, opts).unwrap()
        };
        let mut rows = r
            .test_application_rows()
            .into_iter()
            .map(|row| format!("{row:?}"))
            .collect::<Vec<_>>();
        rows.sort();
        (r.boolean, rows)
    }

    fn compare(s: &Store, text: &str, opts: &QueryOptions) {
        MATERIALIZE.set(true);
        let expected = answer(s, text, opts, false);
        MATERIALIZE.set(false);
        for cursor in [false, true] {
            assert_eq!(
                answer(s, text, opts, cursor),
                expected,
                "{text}, cursor={cursor}"
            );
        }
    }

    #[test]
    fn closures_match_edge_plans_on_diamonds_cycles_and_empty_graphs() {
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        for s in [store(DATA), Store::in_memory(StoreOptions::default())] {
            for inner in [
                ":p/:q",
                ":p|^:q",
                ":p|:q/:r",
                "^(:q/:p)/:r?",
                "(:p/:q)+/:r*",
                ":p/!(:p|:r)",
                "!(^:q|:p)/:q",
                ":unknown/:p",
                ":p?/:q?",
            ] {
                for op in ["+", "*"] {
                    let p = format!("({inner}){op}");
                    for body in [
                        format!("SELECT ?x ?y {{ ?x {p} ?y }}"),
                        format!("SELECT ?x {{ ?x {p} ?x }}"),
                        format!("SELECT ?y {{ :a {p} ?y }}"),
                        format!("SELECT ?x {{ ?x {p} :d }}"),
                        format!("ASK {{ :a {p} :d }}"),
                        format!("ASK {{ :a {p} :absent }}"),
                        format!(
                            "SELECT ?x ?y {{ VALUES ?x {{ :a :a :isolated :absent }} ?x {p} ?y }}"
                        ),
                        format!("SELECT ?x ?y {{ VALUES ?y {{ :a :b :b }} ?x {p} ?y }}"),
                    ] {
                        compare(&s, &body, &opts);
                    }
                }
            }
        }
    }

    #[test]
    fn inverse_graph_scope_and_bound_pairs() {
        let s = store(DATA);
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        for q in [
            "SELECT ?y { :d ^(:p/:q)+ ?y }",
            "SELECT ?x ?y { ?x (:p?|:q*)+ ?y }",
            "SELECT ?x ?y { VALUES (?x ?y) { (:a :d) (:a :d) (:a :z) (:a UNDEF) } ?x (:p/:q)+ ?y }",
            "SELECT ?x ?y { ?x :r ?y . ?x (:p/:q)+ ?y }",
            "SELECT ?g ?s ?o { GRAPH ?g { ?s (:p/:q)* ?o } }",
            "SELECT ?o { GRAPH :g { :a (:p/:q)+ ?o } }",
            "SELECT ?s ?o FROM :g FROM :h { ?s (:p/:q)+ ?o }",
            "SELECT ?x { :a (:p/:q)+ ?x } ORDER BY ?x LIMIT 2",
            "ASK { :a (:p/:q)+ :a }",
        ] {
            compare(&s, q, &opts);
        }
        for cursor in [false, true] {
            // A nullable subject column must not hide the certain object seed.
            let pairs = answer(
                &s,
                "SELECT ?x ?y { VALUES (?x ?y) { (UNDEF :d) (:d :d) } ?x (:p/:q)+ ?y }",
                &opts,
                cursor,
            );
            assert_eq!(pairs.1.len(), 5);
        }
        let mut opts = opts.with_union_default_graph(true);
        let q = "SELECT ?o { :a (:p/:q)+ ?o }";
        assert_eq!(answer(&s, q, &opts, true).1.len(), 3);
        opts.graphs = Some(Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule {
                iris: vec!["urn:g".into()],
                ..Default::default()
            }),
            Graphs::none(),
        )));
        compare(&s, q, &opts);
        assert_eq!(answer(&s, q, &opts, true).1.len(), 1);
    }

    #[test]
    fn empty_default_and_union_keep_constant_paths_but_hidden_named_graphs_do_not_match() {
        let s = store(DATA);
        for union in [false, true] {
            let opts = QueryOptions {
                graphs: Some(Arc::new(GraphAccess::graphs(
                    Graphs::none(),
                    Graphs::none(),
                ))),
                union_default_graph: Some(union),
                no_cache: true,
                ..Default::default()
            };
            for cursor in [false, true] {
                let identity = answer(&s, "SELECT ?x { VALUES ?x { :a } }", &opts, cursor);
                for path in [":p*", ":p?", ":p{0,1}", "(:p/:q)*", "(:p?|:q*)+"] {
                    let q = format!("SELECT ?x {{ :a {path} ?x }}");
                    assert_eq!(answer(&s, &q, &opts, cursor), identity, "{q}");
                    let q =
                        format!("SELECT ?x {{ GRAPH <urn:x-arq:UnionGraph> {{ :a {path} ?x }} }}");
                    assert_eq!(answer(&s, &q, &opts, cursor), identity, "{q}");
                }
                for q in [
                    "ASK { :a :p+ ?x }",
                    "ASK { ?x :p* ?y }",
                    "ASK { GRAPH <urn:x-arq:UnionGraph> { :a :p+ ?x } }",
                    "ASK { GRAPH <urn:x-arq:UnionGraph> { ?x :p* ?y } }",
                    "ASK { GRAPH :g { :a :p* :a } }",
                    "ASK { GRAPH ?g { :a (:p/:q)* :a } }",
                ] {
                    assert!(!answer(&s, q, &opts, cursor).0, "{q}");
                }
            }
        }
    }

    #[test]
    fn star_includes_disconnected_graph_terms_and_constant_identity() {
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        let s = store(":a :p :b . :b :q :c . :d :other 7 .");
        assert_eq!(
            answer(&s, "SELECT ?s ?o { ?s (:p/:q)* ?o }", &opts, true)
                .1
                .len(),
            6
        );
        let empty = Store::in_memory(StoreOptions::default());
        assert!(answer(&empty, "ASK { :a (:p/:q)* :a }", &opts, true).0);
        // SPARQL 1.1 §18.4 evaluates the first + step with a term
        // endpoint. A materialized variable-variable step misses this.
        for cursor in [false, true] {
            for q in [
                "SELECT ?x { :a (:p?|:q*)+ ?x }",
                "SELECT ?x { ?x (:p?|:q*)+ :a }",
                "SELECT ?x FROM NAMED :g { :a (:p/:q)* ?x }",
            ] {
                assert_eq!(
                    answer(&empty, q, &opts, cursor),
                    answer(&empty, "SELECT ?x { VALUES ?x { :a } }", &opts, cursor)
                );
            }
            assert!(
                answer(
                    &empty,
                    "SELECT ?x ?y { VALUES ?x { :a } ?x (:p?|:q*)+ ?y }",
                    &opts,
                    cursor
                )
                .1
                .is_empty()
            );
        }
        assert_eq!(
            answer(&empty, "SELECT ?s { ?s (:p/:q)* :a }", &opts, true)
                .1
                .len(),
            1
        );
        assert!(
            answer(&empty, "SELECT ?s ?o { ?s (:p/:q)* ?o }", &opts, true)
                .1
                .is_empty()
        );
    }

    #[test]
    fn short_pulls_stop_inside_the_second_index_range() {
        use std::fmt::Write;
        let mut data = String::from(":s :p :mid . ");
        for i in 0..2048 {
            writeln!(data, ":mid :q :v{i} .").unwrap();
        }
        let s = store(&data);
        s.compact().unwrap();
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        for q in [
            "SELECT ?o { :s (:p/:q)+ ?o } LIMIT 1",
            "SELECT ?s ?o { VALUES ?s { :s } ?s (:p/:q)+ ?o } LIMIT 1",
            "SELECT ?s ?o { ?s (:p/:q)+ ?o } LIMIT 1",
            "ASK { :s (:p/:q)+ ?o }",
        ] {
            EDGES.set(0);
            let (yes, rows) = answer(&s, q, &opts, true);
            assert!(yes || rows.len() == 1);
            assert_eq!(EDGES.get(), 2, "{q}");
        }
        let QueryExecution::Select(mut cursor) = query_cursor(
            s.snapshot(),
            "PREFIX : <urn:> SELECT ?o { :s (:p/:q)+ ?o }",
            &opts,
            &CursorOptions {
                batch_rows: 1,
                ..Default::default()
            },
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(cursor.next_batch().unwrap().unwrap().len(), 1);
        cursor
            .cancellation_token()
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(cursor.next_batch(), Err(crate::Error::Cancelled)));
        let rows = answer(&s, "SELECT ?o { :s (:p/:q)+ ?o }", &opts, true).1;
        assert_eq!(rows.len(), 2048);
        assert!(rows.windows(2).all(|pair| pair[0] != pair[1]));
    }

    #[test]
    fn interrupted_growth_restores_the_visited_set_and_its_credit() {
        let s = store(DATA);
        let mut ctx = Ctx::new(s.snapshot());
        ctx.mem_limit = 1 << 20;
        let before = ctx.memory_room();
        let mut seen = Charged::<hashbrown::HashSet<(u64, usize), IdBuildHasher>, _>::empty(
            ctx.charge(0).unwrap(),
        )
        .unwrap();
        seen.reserve(3000).unwrap();
        let capacity = seen.capacity();
        for i in 0..capacity {
            seen.insert_reserved((i as u64, 1));
        }
        let filled = ctx.memory_room();
        let mut checks = 0;
        let err = seen
            .reserve_checked(1, || {
                assert!(ctx.memory_room() < filled);
                checks += 1;
                if checks == 2 {
                    ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                ctx.check()
            })
            .unwrap_err();
        assert!(matches!(err, crate::Error::Cancelled));
        assert_eq!(checks, 2);
        assert_eq!(ctx.memory_room(), filled);
        assert_eq!(seen.capacity(), capacity);
        assert!((0..capacity).all(|i| seen.contains(&(i as u64, 1))));
        drop(seen);
        assert_eq!(ctx.memory_room(), before);
    }

    #[test]
    fn state_refusal_releases_prior_growth() {
        let s = store(DATA);
        let mut ctx = Ctx::new(s.snapshot());
        ctx.mem_limit = 4096;
        let before = ctx.memory_room();
        let mut search = Search {
            stack: Charged::empty(ctx.charge(0).unwrap()).unwrap(),
            seen: Charged::empty(ctx.charge(0).unwrap()).unwrap(),
        };
        search.visit(&ctx, 0, 1).unwrap();
        let result = (1..1000).try_for_each(|node| search.visit(&ctx, node, 1));
        assert!(matches!(result, Err(crate::Error::BudgetExceeded(_))));
        drop(search);
        assert_eq!(ctx.memory_room(), before);
    }
}
