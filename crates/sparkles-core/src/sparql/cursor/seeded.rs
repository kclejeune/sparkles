//! Resume simple seeded paths at a neighbour, even within a single hot subject.
//! Each predicate range is ordered by destination then graph. Once a destination
//! passes the graph filter, the next pull can skip all its remaining graph copies.
//! Counted paths retain their per-way semantics in the general path kernel.

use super::Buffer;
use crate::error::Result;
use crate::id::Id;
use crate::index::Perm;
use crate::sparql::charged::Charged;
use crate::sparql::ctx::{Ctx, OwnedCharge};
use crate::sparql::exec::is_node_in_graph;
use crate::sparql::plan::{PathEnd, PathSpec};
use crate::sparql::table::VarId;
use crate::store::Chunk;
use std::sync::Arc;

#[cfg(test)]
thread_local! {
    pub(crate) static EDGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct Seed {
    seen: Charged<hashbrown::HashSet<u64, crate::sparql::charged::IdBuildHasher>, OwnedCharge>,
    start: u64,
    frontier: Charged<Vec<u64>, OwnedCharge>,
    next: Charged<Vec<u64>, OwnedCharge>,
    head: usize,
    from: u64,
    zero: bool,
}

impl Seed {
    fn new(ctx: &Arc<Ctx>, start: u64, zero: bool) -> Result<Self> {
        let mut state = Self {
            seen: Charged::empty(OwnedCharge::new(ctx, 0)?)?,
            start,
            frontier: Charged::empty(OwnedCharge::new(ctx, 0)?)?,
            next: Charged::empty(OwnedCharge::new(ctx, 0)?)?,
            head: 0,
            from: 0,
            zero,
        };
        state.frontier.push(start)?;
        if zero {
            state.seen.reserve(1)?;
            state.seen.insert_reserved(start);
        }
        Ok(state)
    }

    /// Return true on exhaustion. A false result retains the exact resume point.
    fn pull(
        &mut self,
        ctx: &Ctx,
        spec: &PathSpec,
        forward: bool,
        mut emit: impl FnMut(Id) -> Result<bool>,
    ) -> Result<bool> {
        let (p, inverse) = spec.simple.expect("simple predicate");
        let perm = if forward != inverse {
            Perm::Pso
        } else {
            Perm::Pos
        };
        if std::mem::take(&mut self.zero) && !emit(Id(self.start))? {
            return Ok(false);
        }
        let mut scanned = 0usize;
        loop {
            ctx.check()?;
            if self.head == self.frontier.len() {
                if self.next.is_empty() {
                    return Ok(true);
                }
                // Retain two levels, not the entire consumed prefix of a chain.
                self.frontier.clear();
                std::mem::swap(&mut self.frontier, &mut self.next);
                self.head = 0;
            }
            let x = self.frontier[self.head];
            let lo = [p, x, self.from, 0];
            let mut stop = false;
            let mut visit = |y: u64, graph: u64| -> Result<bool> {
                #[cfg(test)]
                EDGES.with(|n| n.set(n.get() + 1));
                scanned += 1;
                if scanned.is_multiple_of(1024) {
                    ctx.check()?;
                }
                if !spec.graph.accepts(graph) || self.seen.contains(&y) {
                    return Ok(true);
                }
                self.seen.reserve(1)?;
                self.seen.insert_reserved(y);
                if !spec.max_one && y != self.start {
                    self.next.push(y)?;
                }
                if !emit(Id(y))? {
                    stop = true;
                    if let Some(next) = y.checked_add(1) {
                        self.from = next;
                    } else {
                        self.head += 1;
                        self.from = 0;
                    }
                }
                Ok(!stop)
            };
            ctx.snap.scan_between_cols_checked(
                perm,
                lo,
                [p, x, u64::MAX, u64::MAX],
                0b1100,
                || ctx.check(),
                |chunk| match chunk {
                    Chunk::Row(key) => visit(key[2], key[3]),
                    Chunk::Block(block, begin, end) => {
                        for i in begin..end {
                            if !visit(block.cols[2][i], block.cols[3][i])? {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    }
                },
            )?;
            if stop {
                return Ok(false);
            }
            self.from = 0;
            self.head += 1;
        }
    }
}

pub(super) struct Seeds {
    input: Option<Buffer>,
    row: usize,
    active: Option<Seed>,
    endpoint: VarId,
    forward: bool,
    source: Source,
}

enum Source {
    Constant(Id),
    Column(usize),
}

impl Seeds {
    pub(super) fn constant(spec: &PathSpec) -> Option<Self> {
        if spec.simple.is_none() || spec.count.is_some() || spec.graph_var.is_some() {
            return None;
        }
        let (id, endpoint, forward) = match (&spec.subj, &spec.obj) {
            (PathEnd::Const(id), PathEnd::Var(v)) => (*id, *v, true),
            (PathEnd::Var(v), PathEnd::Const(id)) => (*id, *v, false),
            _ => return None,
        };
        Some(Self {
            input: None,
            row: 0,
            active: None,
            endpoint,
            forward,
            source: Source::Constant(id),
        })
    }

    pub(super) fn bound(spec: &PathSpec, input: &mut Option<Buffer>) -> Option<Self> {
        let table = &input.as_ref()?.table;
        // Larger batches may share SCC reachability. A second bound endpoint
        // needs a compatibility join, including any UNDEFs, in the general kernel.
        if table.len >= crate::sparql::path_tc::BOUND_TC_MIN_STARTS
            || spec.simple.is_none()
            || spec.count.is_some()
            || spec.graph_var.is_some()
        {
            return None;
        }
        let (PathEnd::Var(s), PathEnd::Var(o)) = (&spec.subj, &spec.obj) else {
            return None;
        };
        let (column, endpoint, forward) = match (table.col_of(*s), table.col_of(*o)) {
            (Some(c), None) => (c, *o, true),
            (None, Some(c)) => (c, *s, false),
            _ => return None,
        };
        if table.cols[column].iter().any(|id| id.is_undef()) {
            return None;
        }
        Some(Self {
            input: input.take(),
            row: 0,
            active: None,
            endpoint,
            forward,
            source: Source::Column(column),
        })
    }

    pub(super) fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        spec: &PathSpec,
        vars: &[VarId],
        cap: usize,
    ) -> Result<Option<Buffer>> {
        let input = self.input.as_ref().map(|b| &b.table);
        let mut output = None;
        while self.row < input.map_or(1, |t| t.len) {
            ctx.check()?;
            if self.active.is_none() {
                let id = match self.source {
                    Source::Constant(id) => id,
                    Source::Column(c) => input.unwrap().cols[c][self.row],
                };
                // Only variable-variable zero-length paths require graph membership.
                if spec.min == 0 && input.is_some() && !is_node_in_graph(ctx, &spec.graph, id.0)? {
                    self.row += 1;
                    continue;
                }
                self.active = Some(Seed::new(ctx, id.0, spec.min == 0)?);
            }
            let seed = self.active.as_mut().unwrap();
            let exhausted = seed.pull(ctx, spec, self.forward, |id| {
                let batch = match &mut output {
                    Some(b) => b,
                    None => output.insert(Buffer::new(ctx, vars, cap)?),
                };
                for (col, &v) in batch.table.cols.iter_mut().zip(vars) {
                    let value = if v == self.endpoint {
                        id
                    } else {
                        input
                            .and_then(|t| t.col_of(v).map(|c| t.cols[c][self.row]))
                            .unwrap_or(Id::UNDEF)
                    };
                    col.push(value);
                }
                batch.table.len += 1;
                Ok(batch.table.len < cap)
            })?;
            if !exhausted {
                break;
            }
            self.active = None;
            self.row += 1;
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{RdfFormat, Source};
    use crate::sparql::{
        CursorOptions, QueryExecution, QueryOptions, path_tc::SCANNED, query_cursor,
    };
    use crate::store::{Store, StoreOptions};
    use std::time::Instant;

    fn store() -> Store {
        let mut triples = String::from("<urn:g> { <urn:hot> <urn:p> <urn:other> . }\n");
        for i in 0..2048 {
            triples.push_str(&format!("<urn:hot> <urn:p> <urn:v{i}> .\n"));
        }
        for i in 0..64 {
            triples.push_str(&format!("<urn:s{i}> <urn:p> <urn:hot> .\n"));
        }
        triples.push_str("<urn:v0> <urn:p> <urn:hot> .");
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                triples.into_bytes(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
        store
    }

    fn pull(store: &Store, text: &str, cap: usize, stop: bool) -> Vec<Vec<String>> {
        EDGES.set(0);
        SCANNED.set(0);
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        let cursor = CursorOptions {
            batch_rows: cap,
            ..Default::default()
        };
        let QueryExecution::Select(mut cur) =
            query_cursor(store.snapshot(), text, &opts, &cursor).unwrap()
        else {
            panic!()
        };
        let mut rows = Vec::new();
        let start = Instant::now();
        while let Some(batch) = cur.next_batch().unwrap() {
            if rows.is_empty() {
                eprintln!(
                    "cap={cap} first batch={} pull={:?} walk edges={} SCC edges={}",
                    batch.len(),
                    start.elapsed(),
                    EDGES.get(),
                    SCANNED.get()
                );
            }
            assert!(batch.len() <= cap);
            for i in 0..batch.len() {
                rows.push(
                    (0..batch.width())
                        .map(|c| batch.term(i, c).unwrap().unwrap().as_term().to_string())
                        .collect(),
                );
            }
            if stop {
                break;
            }
        }
        rows.sort();
        rows
    }

    #[test]
    fn hot_seed_stops_inside_a_range_and_resumes_through_cycles() {
        let store = store();
        let q = "SELECT ?o { <urn:hot> <urn:p>+ ?o }";
        assert_eq!(pull(&store, q, 1, true).len(), 1);
        assert!(
            (1..=2).contains(&EDGES.get()),
            "at most one excluded graph row before the first hit"
        );
        let all = pull(&store, q, 31, false);
        assert_eq!(all.len(), 2049);
        assert!(all.windows(2).all(|p| p[0] != p[1]));
        assert!(!all.iter().flatten().any(|s| s == "<urn:other>"));
        let reverse = pull(&store, "SELECT ?s { ?s <urn:p>+ <urn:v0> }", 3, false);
        assert_eq!(reverse.len(), 66);
        let named = pull(
            &store,
            "SELECT ?o { GRAPH <urn:g> { <urn:hot> <urn:p>+ ?o } }",
            1,
            false,
        );
        assert_eq!(named, vec![vec!["<urn:other>".to_string()]]);
    }

    #[test]
    fn count_walks_the_frontier_without_pulling_endpoint_batches() {
        let store = store();
        store.compact().unwrap();
        for (path, count) in [
            ("<urn:hot> <urn:p>* ?x", 2049),
            ("?x <urn:p>+ <urn:v0>", 66),
            ("<urn:hot> ^<urn:p>+ ?x", 66),
            ("GRAPH <urn:g> { <urn:hot> <urn:p>* ?x }", 2),
            ("<urn:missing> <urn:p>* ?x", 1),
        ] {
            let q = format!("SELECT (COUNT(*) AS ?c) {{ {path} }}");
            let rows = pull(&store, &q, 1, false);
            assert_eq!(
                rows,
                vec![vec![oxrdf::Literal::from(count).to_string()]],
                "{path}"
            );
            assert_eq!(EDGES.get(), 0, "count alone needs no endpoint rows");
        }
    }

    #[test]
    fn counted_walk_stops_at_the_intermediate_row_limit() {
        let store = store();
        let opts = QueryOptions {
            no_cache: true,
            max_rows: Some(7),
            ..Default::default()
        };
        let QueryExecution::Select(mut cur) = query_cursor(
            store.snapshot(),
            "SELECT (COUNT(*) AS ?c) { <urn:hot> <urn:p>+ ?x }",
            &opts,
            &CursorOptions::default(),
        )
        .unwrap() else {
            panic!()
        };
        EDGES.set(0);
        assert!(
            matches!(cur.next_batch(), Err(crate::Error::BudgetExceeded(b))
            if b.kind == crate::BudgetKind::Rows && b.requested == 8)
        );
        assert!((8..=9).contains(&EDGES.get()));
    }

    #[test]
    fn duplicate_bound_seeds_match_shared_components() {
        let keys = (0..32).map(|i| format!("<urn:s{i}> ")).collect::<String>();
        let q =
            format!("SELECT ?s ?o {{ VALUES ?s {{ <urn:hot> <urn:hot> {keys} }} ?s <urn:p>+ ?o }}");
        let store = store();
        assert_eq!(pull(&store, &q, 1, true).len(), 1);
        assert!(
            (1..=2).contains(&EDGES.get()),
            "at most one excluded graph row before the first hit"
        );
        let walks = pull(&store, &q, 17, false);
        assert_eq!(walks.len(), 34 * 2049);
        assert!(EDGES.get() >= walks.len());
        eprintln!("skewed seeds full walk edges={}", EDGES.get());
        let shared = pull(&store, &q, 128, false);
        assert!(SCANNED.get() >= 2049);
        assert_eq!(walks, shared);
        let star = pull(
            &store,
            "SELECT ?s ?o { VALUES ?s { <urn:missing> <urn:v1> } ?s <urn:p>* ?o }",
            1,
            false,
        );
        assert_eq!(star, vec![vec!["<urn:v1>".to_string(); 2]]);
    }

    #[test]
    fn cancellation_during_one_large_neighbour_range() {
        use crate::sparql::plan::GraphFilter;
        use oxrdf::{NamedNode, Term};
        let store = store();
        let ctx = Ctx::new(store.snapshot()).into_shared();
        let id = |name| ctx.intern_term(&Term::NamedNode(NamedNode::new(name).unwrap()));
        let hot = id("urn:hot");
        let spec = PathSpec {
            subj: PathEnd::Const(hot),
            obj: PathEnd::Var(ctx.var("o")),
            min: 1,
            max_one: false,
            simple: Some((id("urn:p").0, false)),
            preds: None,
            compound: None,
            graph: GraphFilter::Default,
            graph_var: None,
            edge_vars: None,
            count: None,
            src: None,
        };
        let mut seed = Seed::new(&ctx, hot.0, false).unwrap();
        let mut count = 0;
        let result = seed.pull(&ctx, &spec, true, |_| {
            count += 1;
            if count == 7 {
                ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(true)
        });
        assert!(matches!(result, Err(crate::Error::Cancelled)));
        assert!(
            (7..=1024).contains(&count),
            "emitted {count} before cancellation"
        );
    }

    #[test]
    fn seed_growth_refuses_before_allocation_and_releases_on_cancel() {
        let store = store();
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 7;
        let ctx = ctx.into_shared();
        let before = ctx.memory_room();
        assert!(matches!(
            Seed::new(&ctx, 1, false),
            Err(crate::Error::BudgetExceeded(_))
        ));
        assert_eq!(ctx.memory_room(), before);
        let opts = QueryOptions {
            no_cache: true,
            ..Default::default()
        };
        let cursor = CursorOptions {
            batch_rows: 1,
            ..Default::default()
        };
        let QueryExecution::Select(mut cur) = query_cursor(
            store.snapshot(),
            "SELECT ?o { <urn:hot> <urn:p>+ ?o }",
            &opts,
            &cursor,
        )
        .unwrap() else {
            panic!()
        };
        assert!(cur.next_batch().unwrap().is_some());
        cur.ctx
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(cur.next_batch(), Err(crate::Error::Cancelled)));
    }
}
