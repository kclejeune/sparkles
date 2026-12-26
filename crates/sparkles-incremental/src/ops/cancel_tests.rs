//! Cancellation inside the loops of the operators. A check that fails at its nth call
//! stops the operator there, and the operator's half-built state shows which loop it
//! stopped in.

use super::{Node, Op};
use crate::compile::compile;
use crate::pass::{BuildChecks, Pass, Vis};
use crate::prov::Provenance;
use crate::terms::Terms;
use sparkles_core::error::{Error, Result};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql;
use sparkles_core::store::{Snapshot, Store, StoreOptions};
use sparkles_core::task::Control;
use std::cell::Cell;
use std::sync::Arc;

/// The rows of each input, enough for a loop over them to check more than once.
pub(crate) const ROWS: usize = 3000;

/// How one operator runs in [`stops`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum Run {
    Init,
    Delta,
}

/// The snapshots before and after a load, and the quads it added.
pub(crate) struct Change {
    old: Arc<Snapshot>,
    new: Arc<Snapshot>,
    added: Vec<[sparkles_core::id::Id; 4]>,
}

/// A store that holds [`ROWS`] triples of each predicate in `before` and one of each in
/// `after`, and then gains [`ROWS`] triples of each in `after`.
pub(crate) fn change(before: &[&str], after: &[&str]) -> Change {
    let triples = |lists: &[(&[&str], std::ops::Range<usize>)]| {
        let mut nt = String::new();
        for (predicates, rows) in lists {
            for p in *predicates {
                for i in rows.clone() {
                    nt.push_str(&format!("<urn:s{i}> <urn:{p}> <urn:o{i}> .\n"));
                }
            }
        }
        nt
    };
    loaded(
        triples(&[(before, 0..ROWS), (after, 0..1)]),
        triples(&[(after, 1..ROWS)]),
    )
}

/// A store that holds, for each `(predicate, n)` of `before`, `n` triples of one subject,
/// and then gains those of `after`. Rows that join on the subject share one key.
fn skewed(before: &[(&str, usize)], after: &[(&str, usize)]) -> Change {
    let triples = |lists: &[(&str, usize)]| {
        let mut nt = String::new();
        for (p, n) in lists {
            for i in 0..*n {
                nt.push_str(&format!("<urn:s> <urn:{p}> <urn:o{i}> .\n"));
            }
        }
        nt
    };
    loaded(triples(before), triples(after))
}

/// The change that loading `after` makes to a store of `before`, both N-Triples.
fn loaded(before: String, after: String) -> Change {
    let store = Store::in_memory(StoreOptions::default());
    let load = |nt: String| {
        store
            .load(&[Source::from_bytes(
                nt.into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        store.snapshot()
    };
    let old = load(before);
    let new = load(after);
    let delta = crate::circuit::DeltaSet::read(&store, old.commit, &Control::none());
    assert!(delta.complete);
    Change {
        old,
        new,
        added: delta.added,
    }
}

/// What `seen` reads from the operator of `query` after each run that a failing check
/// stopped: the first run stops at the first check, the next at the second, until one
/// run ends by itself. The runs of [`Run::Delta`] start from the state before the change.
pub(crate) fn stops(
    c: &Change,
    query: &str,
    mode: Provenance,
    run: Run,
    seen: impl Fn(&Node) -> Option<Vec<usize>>,
) -> Vec<Vec<usize>> {
    let parsed = sparql::parse_query(query, None, &[]).unwrap();
    let mut plan = compile(&parsed, None).unwrap();
    plan.root.enable_prov(mode, &mut 0);
    let pass = |root: &mut Node, run: Run, stop_at: usize| -> Result<()> {
        let (snap, old, added) = match run {
            Run::Init => (&c.old, None, &[][..]),
            Run::Delta => (&c.new, Some(c.old.clone()), &c.added[..]),
        };
        let calls = Cell::new(0);
        let check = || {
            calls.set(calls.get() + 1);
            if calls.get() == stop_at {
                return Err(Error::Cancelled);
            }
            Ok(())
        };
        let cancellation = sparkles_core::task::Cancellation::from_flags([]);
        let vis = Vis::new(None, snap);
        let mut terms = Terms::default();
        let control = Control::none();
        let mut p = Pass::new(
            snap.clone(),
            old,
            added,
            &[],
            &mut terms,
            &vis,
            None,
            &control,
            &plan.vars,
        );
        p.prov = mode;
        p.build_checks = Some(BuildChecks {
            check: &check,
            cancellation: &cancellation,
        });
        match (run, mode.is_none()) {
            (Run::Init, true) => root.init(&mut p).map(drop),
            (Run::Init, false) => root.init_a(&mut p).map(drop),
            (Run::Delta, true) => root.delta(&mut p).map(drop),
            (Run::Delta, false) => root.delta_a(&mut p).map(drop),
        }
    };
    let mut start = plan.root;
    if let Run::Delta = run {
        pass(&mut start, Run::Init, usize::MAX).unwrap();
    }
    let mut out = Vec::new();
    for stop_at in 1.. {
        let mut root = start.clone();
        match pass(&mut root, run, stop_at) {
            Ok(()) => break,
            Err(Error::Cancelled) => out.push(find(&root, &seen).expect("the operator")),
            Err(e) => panic!("{e}"),
        }
    }
    out
}

fn find(n: &Node, seen: &impl Fn(&Node) -> Option<Vec<usize>>) -> Option<Vec<usize>> {
    seen(n).or_else(|| n.children().into_iter().find_map(|c| find(c, seen)))
}

/// Assert that the loop that grows state `at` from `from` rows to [`ROWS`] checked at
/// least every 1,024 rows: some runs stopped with it part way, as many as that takes.
pub(crate) fn assert_stops_within(stops: &[Vec<usize>], at: usize, from: usize, label: &str) {
    let part = |s: &&Vec<usize>| (from + 1..ROWS).contains(&s[at]);
    let n = stops.iter().filter(part).count();
    assert!(
        n >= (ROWS - from) / 1024,
        "{label}: {n} stops inside the loop over state {at}: {stops:?}"
    );
}

const MODES: [Provenance; 2] = [Provenance::None, Provenance::Count];

#[test]
fn distinct_stops_between_its_rows() {
    let q = "SELECT DISTINCT ?a WHERE { ?a <urn:p> ?x }";
    let seen = |n: &Node| match &n.op {
        Op::Distinct(d) => Some(vec![d.weights.len()]),
        _ => None,
    };
    for mode in MODES {
        let s = stops(&change(&["p"], &[]), q, mode, Run::Init, seen);
        assert_stops_within(&s, 0, 0, &format!("init {mode:?}"));
        let s = stops(&change(&[], &["p"]), q, mode, Run::Delta, seen);
        assert_stops_within(&s, 0, 1, &format!("delta {mode:?}"));
    }
}

#[test]
fn join_stops_while_it_arranges_a_side() {
    let q = "SELECT * WHERE { { SELECT DISTINCT ?a ?x WHERE { ?a <urn:p> ?x } }
             { SELECT DISTINCT ?a ?y WHERE { ?a <urn:q> ?y } } }";
    let seen = |n: &Node| match &n.op {
        Op::Join(j) => Some(
            [&j.larr, &j.rarr]
                .map(|a| a.as_ref().expect("an arranged side").iter().count())
                .to_vec(),
        ),
        _ => None,
    };
    for mode in MODES {
        let init = stops(&change(&["p", "q"], &[]), q, mode, Run::Init, seen);
        let delta = stops(&change(&[], &["p", "q"]), q, mode, Run::Delta, seen);
        for side in 0..2 {
            assert_stops_within(&init, side, 0, &format!("init {mode:?}"));
            assert_stops_within(&delta, side, 1, &format!("delta {mode:?}"));
        }
    }
}

/// One row can match every row of the other side. The loops over one key's rows check as
/// they go, and so does the index that an initial join builds of its right side.
#[test]
fn joins_stop_inside_one_key() {
    let side = |v, p| format!("{{ SELECT DISTINCT ?a ?{v} WHERE {{ ?a <urn:{p}> ?{v} }} }}");
    let (x, y) = (side("x", "p"), side("y", "q"));
    let join = format!("SELECT * WHERE {{ {x} {y} }}");
    let optional = format!("SELECT * WHERE {{ {x} OPTIONAL {y} }}");
    let filtered = format!("SELECT * WHERE {{ {x} OPTIONAL {{ {y} FILTER(?x != ?y) }} }}");
    // the rows of the right side's arrangement
    let seen = |n: &Node| {
        let right = match &n.op {
            Op::Join(j) => &j.rarr,
            Op::Match(m) => &m.rarr,
            _ => return None,
        };
        Some(vec![
            right.as_ref().expect("an arranged side").iter().count(),
        ])
    };
    for mode in MODES {
        for q in [&join, &optional, &filtered] {
            // the initial state: count the checks once the right side is arranged
            let c = skewed(&[("p", 1), ("q", ROWS)], &[("r", 1)]);
            let s = stops(&c, q, mode, Run::Init, seen);
            let n = s.iter().filter(|s| s[0] == ROWS).count();
            // the plain OPTIONAL probes the arrangement and builds no index
            let indexed = *q == join || !mode.is_none();
            let least = ROWS * (1 + usize::from(indexed)) / 1024;
            assert!(n >= least, "init {mode:?} {q}: {n} checks of {s:?}");
            // one new row on either side meets the rows of the other: against one row
            // there, only the loops over the key differ
            for (many, one) in [("q", "p"), ("p", "q")] {
                let checks = |rows| {
                    let c = skewed(&[(many, rows)], &[(one, 1)]);
                    stops(&c, q, mode, Run::Delta, seen).len()
                };
                let (small, large) = (checks(1), checks(ROWS));
                assert!(
                    large >= small + ROWS / 1024,
                    "delta of {one} {mode:?} {q}: {large} checks, {small} for one row"
                );
            }
        }
    }
}
