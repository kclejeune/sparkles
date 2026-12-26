use super::build::Builder;
use super::*;
use crate::ir::Dir;
use proptest::prelude::*;
use std::collections::HashMap;
use std::time::Instant;

/// Semantic actions for the tests: `reject N` fails on a triple whose object is
/// `Id(N)`, `size N` fails unless a group matched N triples; every run is logged.
#[derive(Default)]
struct Recorder {
    log: Vec<String>,
}

impl Acts for Recorder {
    fn can_fail(&self, acts: &[SemAct]) -> bool {
        !acts.is_empty()
    }
    fn on_tc(&mut self, acts: &[SemAct], t: [Id; 3]) -> anyhow::Result<bool> {
        self.log.push(format!("tc {}", t[2].0));
        let o = t[2].0.to_string();
        Ok(acts
            .iter()
            .all(|a| a.code.as_deref().and_then(|c| c.strip_prefix("reject ")) != Some(o.as_str())))
    }
    fn on_group(&mut self, acts: &[SemAct], ts: &[[Id; 3]]) -> anyhow::Result<bool> {
        self.log.push(format!("group {}", ts.len()));
        let n = ts.len().to_string();
        Ok(acts.iter().all(|a| {
            a.code
                .as_deref()
                .and_then(|c| c.strip_prefix("size "))
                .is_none_or(|m| m == n)
        }))
    }
    fn on_shape(&mut self, _: &[SemAct], focus: Id) -> anyhow::Result<bool> {
        self.log.push(format!("shape {}", focus.0));
        Ok(true)
    }
    fn mark(&self) -> ActMark {
        ActMark {
            prints: self.log.len(),
            unknown: FxHashMap::default(),
        }
    }
    fn rollback(&mut self, mark: ActMark) {
        self.log.truncate(mark.prints);
    }
}

fn act(code: &str) -> Vec<SemAct> {
    vec![SemAct {
        name: "test".into(),
        code: Some(code.into()),
    }]
}

/// A neighbourhood of node `Id(7)` with the given values per `preds` entry.
fn neigh(values: Vec<Vec<u64>>) -> Neigh {
    Neigh {
        node: Id(7),
        preds: (0..values.len() as u64).map(|i| Id(100 + i)).collect(),
        values: values
            .into_iter()
            .map(|v| v.into_iter().map(Id).collect())
            .collect(),
        closed_violation: None,
    }
}

fn run(shape: &ShapeIr, n: &Neigh, read: &dyn Fn(Id, TcId) -> Tri) -> Tri {
    let mut b = Budget::new(Some(100_000));
    matches_with(shape, n, read, &mut b, &mut Recorder::default()).unwrap()
}

fn all_ok(_: Id, _: TcId) -> Tri {
    Tri::True
}

#[test]
fn budget_is_validation_work() {
    let mut b = Budget::new(Some(3));
    b.charge(3).unwrap();
    match b.charge(1) {
        Err(sparkles_core::Error::BudgetExceeded(e)) => {
            assert_eq!(
                (e.kind, e.limit, e.requested),
                (BudgetKind::ValidationWork, 3, 4)
            )
        }
        other => panic!("{other:?}"),
    }
    Budget::new(None).charge(u64::MAX).unwrap();
}

#[test]
fn intervals() {
    assert_eq!(split(0, 1, 1), Some((0, 0)));
    assert_eq!(split(0, 0, 3), Some((0, INF)));
    assert_eq!(split(5, 2, 3), Some((2, 2)));
    assert_eq!(split(7, 2, 3), Some((3, 3)));
    assert_eq!(split(1, 2, 3), None);
    assert_eq!(split(4, 0, INF), Some((1, INF)));
    assert_eq!(split(3, 1, 0), None);
}

#[test]
fn one_of_iterations_take_different_branches() {
    // (a | b){2} matches {a, b}
    let mut b = Builder::default();
    let (a, bb) = (b.p("a", 1, Some(1)), b.p("b", 1, Some(1)));
    let root = b.one(vec![a, bb], 2, Some(2));
    let s = b.shape(Some(root), &[], false);
    assert_eq!(s.class, ShapeClass::Deterministic);
    assert!(member(&s, root, &[1, 1]));
    assert!(member(&s, root, &[2, 0]));
    assert!(!member(&s, root, &[1, 0]));
    assert!(!member(&s, root, &[2, 1]));
    assert_eq!(run(&s, &neigh(vec![vec![1], vec![2]]), &all_ok), Tri::True);
    assert_eq!(run(&s, &neigh(vec![vec![1], vec![]]), &all_ok), Tri::False);
}

#[test]
fn group_cardinality_spreads_counts() {
    // (a{1,2} ; b){1,3}
    let mut b = Builder::default();
    let (a, bb) = (b.p("a", 1, Some(2)), b.p("b", 1, Some(1)));
    let root = b.each(vec![a, bb], 1, Some(3));
    let s = b.shape(Some(root), &[], false);
    for (counts, ok) in [
        ([3, 2], true),
        ([3, 3], true),
        ([3, 1], false),
        ([6, 3], true),
        ([7, 3], false),
        ([0, 0], false),
    ] {
        assert_eq!(member(&s, root, &counts), ok, "{counts:?}");
    }
}

#[test]
fn flat_counting() {
    // { a . ; b . ? ; c . * }
    let mut b = Builder::default();
    let kids = vec![
        b.p("a", 1, Some(1)),
        b.p("b", 0, Some(1)),
        b.p("c", 0, None),
    ];
    let root = b.each(kids, 1, Some(1));
    let s = b.shape(Some(root), &[], false);
    assert_eq!(s.class, ShapeClass::Flat);
    let ok = |v: Id, _| Tri::from(v.0 < 50);
    let n = |a: Vec<u64>, c: Vec<u64>| neigh(vec![a, vec![], c]);
    assert_eq!(run(&s, &n(vec![1], vec![2, 3]), &ok), Tri::True);
    assert_eq!(run(&s, &n(vec![], vec![]), &ok), Tri::False);
    assert_eq!(run(&s, &n(vec![1, 2], vec![]), &ok), Tri::False);
    // a failing value without EXTRA
    assert_eq!(run(&s, &n(vec![1], vec![60]), &ok), Tri::False);
    let unknown = |v: Id, _| if v.0 == 2 { Tri::Unknown } else { Tri::True };
    assert_eq!(run(&s, &n(vec![1], vec![2]), &unknown), Tri::Unknown);
    assert_eq!(run(&s, &n(vec![1, 2], vec![]), &unknown), Tri::False);
}

/// `EXTRA knows { knows @Person }` and the same without EXTRA, on a node that knows
/// people of whom the even ones conform.
#[test]
fn extra() {
    let shape = |extra: &[&str]| {
        let mut b = Builder::default();
        let root = b.p("knows", 1, Some(1));
        b.shape(Some(root), extra, false)
    };
    let person = |v: Id, _| Tri::from(v.0.is_multiple_of(2));
    let (with, without) = (shape(&["knows"]), shape(&[]));
    // one conforming and one nonconforming person: the latter is an EXTRA arc
    let n = neigh(vec![vec![2, 3]]);
    assert_eq!(run(&with, &n, &person), Tri::True);
    assert_eq!(run(&without, &n, &person), Tri::False);
    // two conforming people: a matching arc can't stay in the remainder
    let n = neigh(vec![vec![2, 4]]);
    assert_eq!(run(&with, &n, &person), Tri::False);
    assert_eq!(run(&without, &n, &person), Tri::False);
    // undecided values: an EXTRA arc may or may not match
    let maybe = |v: Id, _| {
        if v.0 == 3 {
            Tri::Unknown
        } else {
            Tri::from(v.0.is_multiple_of(2))
        }
    };
    assert_eq!(run(&with, &neigh(vec![vec![2, 3]]), &maybe), Tri::Unknown);
    assert_eq!(run(&with, &neigh(vec![vec![2, 4, 3]]), &maybe), Tri::False);
}

#[test]
fn inverse_cardinality() {
    // { ^parentOf @Person {1,2} } with three parents
    let mut b = Builder::default();
    let root = b.tc("parentOf", Dir::In, Some(crate::ir::SeId(0)), 1, Some(2));
    let s = b.shape(Some(root), &[], false);
    assert_eq!(run(&s, &neigh(vec![vec![1, 2, 3]]), &all_ok), Tri::False);
    assert_eq!(run(&s, &neigh(vec![vec![1, 2]]), &all_ok), Tri::True);
}

#[test]
fn closed_violation_fails() {
    let mut b = Builder::default();
    let root = b.p("a", 0, None);
    let s = b.shape(Some(root), &[], true);
    let mut n = neigh(vec![vec![1]]);
    assert_eq!(run(&s, &n, &all_ok), Tri::True);
    n.closed_violation = Some((Id(9), Id(1)));
    assert_eq!(run(&s, &n, &all_ok), Tri::False);
    // `{}`: nothing to match
    let empty = Builder::default().shape(None, &[], false);
    assert_eq!(run(&empty, &neigh(vec![]), &all_ok), Tri::True);
}

#[test]
fn ambiguous_distributions() {
    // { p [1] ; p @<A> ; p . } where values 1 and 2 conform to A
    let mut b = Builder::default();
    let kids = vec![
        b.p("p", 1, Some(1)),
        b.p("p", 1, Some(1)),
        b.p("p", 1, Some(1)),
    ];
    let root = b.each(kids, 1, Some(1));
    let s = b.shape(Some(root), &[], false);
    assert_eq!(s.class, ShapeClass::Ambiguous);
    let read = |v: Id, tc: TcId| {
        Tri::from(match tc.0 {
            0 => v.0 == 1,
            1 => v.0 <= 2,
            _ => true,
        })
    };
    assert_eq!(run(&s, &neigh(vec![vec![1, 2, 3]]), &read), Tri::True);
    assert_eq!(run(&s, &neigh(vec![vec![1, 3, 4]]), &read), Tri::False);
    assert_eq!(run(&s, &neigh(vec![vec![1, 2]]), &read), Tri::False);
}

/// `{ (p .{1,250} | p .{1,250} | p .{1,250}){2} }` on 1000 `p` arcs: two
/// iterations hold at most 500 arcs, so no distribution matches, and the caps of 500
/// arcs per constraint leave about 125k of them.
#[test]
fn pathological_shape_exceeds_the_budget_quickly() {
    let mut b = Builder::default();
    let kids = vec![
        b.tc("p", Dir::Out, None, 1, Some(250)),
        b.tc("p", Dir::Out, None, 1, Some(250)),
        b.tc("p", Dir::Out, None, 1, Some(250)),
    ];
    let root = b.one(kids, 2, Some(2));
    let s = b.shape(Some(root), &[], false);
    let n = neigh(vec![(1..=1000).collect()]);
    let t = Instant::now();
    let mut budget = Budget::new(Some(1000));
    let r = matches_with(&s, &n, &all_ok, &mut budget, &mut Recorder::default());
    assert!(t.elapsed().as_secs_f64() < 1.0, "{:?}", t.elapsed());
    match r.unwrap_err().downcast::<sparkles_core::Error>() {
        Ok(sparkles_core::Error::BudgetExceeded(e)) => {
            assert_eq!((e.kind, e.limit), (BudgetKind::ValidationWork, 1000))
        }
        other => panic!("{other:?}"),
    }
    // the ambiguity example `{ p [1 2] ; p [2 3] ; p . * }`: few arcs are
    // ambiguous, so it completes
    let mut b = Builder::default();
    let kids = vec![
        b.p("p", 1, Some(1)),
        b.p("p", 1, Some(1)),
        b.p("p", 0, None),
    ];
    let root = b.each(kids, 1, Some(1));
    let s = b.shape(Some(root), &[], false);
    let read = |v: Id, tc: TcId| {
        Tri::from(match tc.0 {
            0 => v.0 == 1 || v.0 == 2,
            1 => v.0 == 2 || v.0 == 3,
            _ => true,
        })
    };
    let n = neigh(vec![(1..=1000).collect()]);
    let mut budget = Budget::new(Some(1000));
    let r = matches_with(&s, &n, &read, &mut budget, &mut Recorder::default());
    assert_eq!(r.unwrap(), Tri::True);
}

#[test]
fn semantic_actions_pick_an_assignment() {
    // { p . %reject 1% ; p . } on {1, 2}: only 2 may go to the first constraint
    let shape = |both: bool| {
        let mut b = Builder::default();
        let (x, y) = (b.p("p", 1, Some(1)), b.p("p", 1, Some(1)));
        b.acts(x, act("reject 1"));
        if both {
            b.acts(y, act("reject 1"));
        }
        let root = b.each(vec![x, y], 1, Some(1));
        b.shape(Some(root), &[], false)
    };
    let n = neigh(vec![vec![1, 2]]);
    let mut budget = Budget::new(None);
    let mut rec = Recorder::default();
    let r = matches_with(&shape(false), &n, &all_ok, &mut budget, &mut rec);
    assert_eq!(r.unwrap(), Tri::True);
    // the failed assignment's runs are forgotten
    assert_eq!(rec.log, vec!["tc 2"]);
    // value 1 rejected by both: no assignment
    let mut rec = Recorder::default();
    let r = matches_with(&shape(true), &n, &all_ok, &mut budget, &mut rec);
    assert_eq!(r.unwrap(), Tri::False);
    assert!(rec.log.is_empty());
}

#[test]
fn group_actions_see_the_group_arcs() {
    // { (a . ; b .){2} %size 4% } runs once, on the four arcs
    let mut b = Builder::default();
    let kids = vec![b.p("a", 1, Some(1)), b.p("b", 1, Some(1))];
    let g = b.each(kids, 2, Some(2));
    b.acts(g, act("size 4"));
    let mut s = b.shape(Some(g), &[], false);
    s.sem_acts = act("shape");
    let n = neigh(vec![vec![1, 2], vec![3, 4]]);
    let mut budget = Budget::new(None);
    let mut rec = Recorder::default();
    let r = matches_with(&s, &n, &all_ok, &mut budget, &mut rec);
    assert_eq!(r.unwrap(), Tri::True);
    assert_eq!(rec.log, vec!["group 4", "shape 7"]);
    // undecided reads run nothing
    let mut rec = Recorder::default();
    let maybe = |_: Id, _: TcId| Tri::Unknown;
    let r = matches_with(&s, &n, &maybe, &mut budget, &mut rec);
    assert_eq!(r.unwrap(), Tri::Unknown);
    assert!(rec.log.is_empty());
}

// ------------------------------------------------ against brute force ------

/// A generated triple expression: constraints on predicate 0 or 1.
#[derive(Clone, Debug)]
enum Gen {
    Tc(u32, Option<u32>, usize),
    Each(Vec<Gen>, u32, Option<u32>),
    One(Vec<Gen>, u32, Option<u32>),
}

fn card() -> impl Strategy<Value = (u32, Option<u32>)> {
    (0..3u32, prop_oneof![Just(None), (0..4u32).prop_map(Some)])
        .prop_map(|(min, max)| (min, max.map(|m| m.max(min))))
}

fn gen_te() -> impl Strategy<Value = Gen> {
    let leaf = (card(), 0..2usize).prop_map(|((min, max), p)| Gen::Tc(min, max, p));
    leaf.prop_recursive(3, 6, 3, |inner| {
        prop_oneof![
            (prop::collection::vec(inner.clone(), 1..4), card())
                .prop_map(|(k, (min, max))| Gen::Each(k, min, max)),
            (prop::collection::vec(inner, 1..4), card())
                .prop_map(|(k, (min, max))| Gen::One(k, min, max)),
        ]
    })
}

fn lower(b: &mut Builder, g: &Gen) -> TeId {
    match g {
        Gen::Tc(min, max, p) => b.p(["p", "q"][*p], *min, *max),
        Gen::Each(kids, min, max) => {
            let kids = kids.iter().map(|k| lower(b, k)).collect();
            b.each(kids, *min, *max)
        }
        Gen::One(kids, min, max) => {
            let kids = kids.iter().map(|k| lower(b, k)).collect();
            b.one(kids, *min, *max)
        }
    }
}

/// The constraints under a triple expression.
fn syms(s: &ShapeIr, te: TeId) -> Vec<usize> {
    let mut out = Vec::new();
    tcs_under(s, te, &mut out);
    out.into_iter().map(|t| t.index()).collect()
}

type Memo = HashMap<(u32, Vec<u64>, u32, Option<u32>), bool>;

/// The definition: does `bag` (zero outside `te`) match `te` with its cardinality?
fn bf_once(s: &ShapeIr, te: TeId, bag: &[u64], memo: &mut Memo) -> bool {
    match &s.te[te.index()] {
        Te::Tc(tc) => {
            let t = &s.tcs[tc.index()];
            let k = bag[tc.index()];
            u64::from(t.min) <= k && t.max.is_none_or(|m| k <= u64::from(m))
        }
        Te::EachOf { min, max, .. } | Te::OneOf { min, max, .. } => {
            bf_rep(s, te, bag, *min, *max, memo)
        }
    }
}

/// Can `bag` be split into j ∈ [min, max] parts that each match `te`'s body once?
fn bf_rep(s: &ShapeIr, te: TeId, bag: &[u64], min: u32, max: Option<u32>, memo: &mut Memo) -> bool {
    if bag.iter().all(|&c| c == 0) && min == 0 {
        return true;
    }
    if max == Some(0) {
        return false;
    }
    let key = (te.0, bag.to_vec(), min, max);
    if let Some(&r) = memo.get(&key) {
        return r;
    }
    // the first part: any sub-bag (the empty one only to reach min)
    let mut part = vec![0u64; bag.len()];
    let mut r = false;
    'parts: loop {
        let nonempty = part.iter().any(|&c| c > 0);
        if (nonempty || min > 0) && bf_body(s, te, &part, memo) {
            let rest: Vec<u64> = bag.iter().zip(&part).map(|(b, p)| b - p).collect();
            let max = max.map(|m| m - 1);
            if bf_rep(s, te, &rest, min.saturating_sub(1), max, memo) {
                r = true;
                break;
            }
        }
        for i in 0..part.len() {
            if part[i] < bag[i] {
                part[i] += 1;
                continue 'parts;
            }
            part[i] = 0;
        }
        break;
    }
    memo.insert(key, r);
    r
}

fn restrict(bag: &[u64], syms: &[usize]) -> Vec<u64> {
    (0..bag.len())
        .map(|i| if syms.contains(&i) { bag[i] } else { 0 })
        .collect()
}

fn bf_body(s: &ShapeIr, te: TeId, part: &[u64], memo: &mut Memo) -> bool {
    match &s.te[te.index()] {
        Te::Tc(_) => unreachable!(),
        Te::EachOf { kids, .. } => kids
            .iter()
            .all(|&k| bf_once(s, k, &restrict(part, &syms(s, k)), memo)),
        Te::OneOf { kids, .. } => kids.iter().any(|&k| {
            let sy = syms(s, k);
            part.iter()
                .enumerate()
                .all(|(i, &c)| c == 0 || sy.contains(&i))
                && bf_once(s, k, part, memo)
        }),
    }
}

/// The definition on arcs: some assignment of each arc to a constraint its value
/// satisfies (an EXTRA arc that satisfies none stays unmatched) matches.
fn bf_matches(s: &ShapeIr, arcs: &[(usize, Id)], ok: &dyn Fn(Id, TcId) -> bool) -> bool {
    let root = s.root.unwrap();
    let mut choices: Vec<Vec<usize>> = Vec::new();
    for &(e, v) in arcs {
        let (pred, _, tcs) = &s.preds[e];
        let c: Vec<usize> = tcs
            .iter()
            .filter(|&&t| ok(v, t))
            .map(|t| t.index())
            .collect();
        if c.is_empty() {
            if s.extra.contains(pred) {
                continue;
            }
            return false;
        }
        choices.push(c);
    }
    let mut memo = Memo::new();
    let mut pick = vec![0usize; choices.len()];
    loop {
        let mut bag = vec![0u64; s.tcs.len()];
        for (c, &i) in choices.iter().zip(&pick) {
            bag[c[i]] += 1;
        }
        if bf_once(s, root, &bag, &mut memo) {
            return true;
        }
        let mut i = 0;
        loop {
            if i == pick.len() {
                return false;
            }
            pick[i] += 1;
            if pick[i] < choices[i].len() {
                break;
            }
            pick[i] = 0;
            i += 1;
        }
    }
}

type Case = (Gen, Vec<usize>, Vec<Vec<u8>>, [bool; 2]);

/// A generated case: the expression, the predicate of each arc, a read per (arc,
/// constraint) (0 false, 1 true, 2 unknown) and which predicates are EXTRA.
fn case() -> impl Strategy<Value = Case> {
    (
        gen_te(),
        prop::collection::vec(0..2usize, 0..=8),
        prop::collection::vec(prop::collection::vec(0..3u8, 16), 8),
        any::<[bool; 2]>(),
    )
}

/// The shape, the neighbourhood, and the arcs as (entry, value); arc i has value
/// i + 1.
fn setup(g: &Gen, arc_preds: &[usize], extra: [bool; 2]) -> (ShapeIr, Neigh, Vec<(usize, Id)>) {
    let mut b = Builder::default();
    let root = lower(&mut b, g);
    let names: Vec<&str> = ["p", "q"]
        .iter()
        .zip(extra)
        .filter_map(|(p, e)| e.then_some(*p))
        .collect();
    let s = b.shape(Some(root), &names, false);
    let mut values = vec![Vec::new(); s.preds.len()];
    let mut arcs = Vec::new();
    for (i, &p) in arc_preds.iter().enumerate() {
        let name = ["p", "q"][p];
        if let Some(e) = s.preds.iter().position(|(n, _, _)| n == name) {
            values[e].push(i as u64 + 1);
            arcs.push((e, Id(i as u64 + 1)));
        }
    }
    (s, neigh(values), arcs)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// Known reads: the matcher agrees with the definition.
    #[test]
    fn matches_the_definition((g, arc_preds, reads, extra) in case()) {
        let (s, n, arcs) = setup(&g, &arc_preds, extra);
        prop_assume!(s.tcs.len() <= 16);
        let ok = |v: Id, tc: TcId| reads[v.0 as usize - 1][tc.index()] != 0;
        let read = |v: Id, tc: TcId| Tri::from(ok(v, tc));
        let want = bf_matches(&s, &arcs, &ok);
        let mut budget = Budget::new(None);
        let got = matches_with(&s, &n, &read, &mut budget, &mut Recorder::default()).unwrap();
        prop_assert_eq!(got, Tri::from(want), "{:?}", g);
    }

    /// Unknown reads: `True` and `False` hold whatever the unknown values are.
    #[test]
    fn three_valued_reads_are_sound((g, arc_preds, reads, extra) in case()) {
        let (s, n, arcs) = setup(&g, &arc_preds, extra);
        prop_assume!(s.tcs.len() <= 16);
        let tri = |v: Id, tc: TcId| match reads[v.0 as usize - 1][tc.index()] {
            0 => Tri::False,
            1 => Tri::True,
            _ => Tri::Unknown,
        };
        let unknowns: Vec<(Id, TcId)> = arcs
            .iter()
            .flat_map(|&(e, v)| s.preds[e].2.iter().map(move |&t| (v, t)))
            .filter(|&(v, t)| tri(v, t) == Tri::Unknown)
            .collect();
        prop_assume!(unknowns.len() <= 8);
        let mut budget = Budget::new(None);
        let got = matches_with(&s, &n, &tri, &mut budget, &mut Recorder::default()).unwrap();
        // the outcomes over every completion of the unknown reads
        let mut seen = [false; 2];
        for bits in 0u32..(1 << unknowns.len()) {
            let ok = |v: Id, t: TcId| match tri(v, t) {
                Tri::Unknown => {
                    let i = unknowns.iter().position(|&u| u == (v, t)).unwrap();
                    bits & (1 << i) != 0
                }
                x => x == Tri::True,
            };
            seen[usize::from(bf_matches(&s, &arcs, &ok))] = true;
        }
        match got {
            Tri::True => prop_assert!(!seen[0] && unknowns.is_empty()),
            Tri::False => prop_assert!(!seen[1]),
            Tri::Unknown => prop_assert!(!unknowns.is_empty()),
        }
    }

    /// Differential parity: the flow-accelerated matcher matches the backtracking matcher
    /// on arbitrary general expressions (including nested and repeating `OneOf`).
    #[test]
    fn flow_agrees_with_backtrack_on_general_expressions((g, arc_preds, reads, extra) in case()) {
        let (s, n, _arcs) = setup(&g, &arc_preds, extra);
        prop_assume!(s.tcs.len() <= 16);
        let tri = |v: Id, tc: TcId| match reads[v.0 as usize - 1][tc.index()] {
            0 => Tri::False,
            1 => Tri::True,
            _ => Tri::Unknown,
        };
        let mut b_flow = Budget::new(None);
        let mut b_back = Budget::new(None);
        let got_flow = matches_with(&s, &n, &tri, &mut b_flow, &mut Recorder::default()).unwrap();
        let got_back =
            matches_backtrack(&s, &n, &tri, &mut b_back, &mut Recorder::default()).unwrap();
        prop_assert_eq!(got_flow, got_back, "{:?}", g);
    }

    /// Differential parity: flat `EachOf` with overlapping predicates, both directions,
    /// `EXTRA`, `CLOSED`, invalid/zero cardinalities, and three-valued reads.
    #[test]
    fn flow_agrees_with_backtrack_on_flat_each_of(
        tcs in prop::collection::vec(
            (0..2usize, any::<bool>(), 0..=3u32, prop_oneof![Just(None), (0..=4u32).prop_map(Some)]),
            1..=7,
        ),
        arc_specs in prop::collection::vec((0..2usize, any::<bool>()), 0..=9),
        reads in prop::collection::vec(prop::collection::vec(0..3u8, 8), 9),
        extra in any::<[bool; 2]>(),
        closed in any::<bool>(),
        closed_viol in any::<bool>(),
    ) {
        let mut b = Builder::default();
        let kids: Vec<TeId> = tcs
            .iter()
            .map(|&(p, inv, min, max)| {
                let dir = if inv { Dir::In } else { Dir::Out };
                b.tc(["p", "q"][p], dir, Some(crate::ir::SeId(0)), min, max)
            })
            .collect();
        let root = if kids.len() == 1 {
            kids[0]
        } else {
            b.each(kids, 1, Some(1))
        };
        let extra_names: Vec<&str> = ["p", "q"]
            .iter()
            .zip(extra)
            .filter_map(|(name, on)| on.then_some(*name))
            .collect();
        let s = b.shape(Some(root), &extra_names, closed);
        prop_assert!(crate::ir::is_flat_each_of_te(&s.te, s.root, s.tcs.len()));

        let mut values = vec![Vec::new(); s.preds.len()];
        for (i, &(p, inv)) in arc_specs.iter().enumerate() {
            let name = ["p", "q"][p];
            let dir = if inv { Dir::In } else { Dir::Out };
            if let Some(e) = s.preds.iter().position(|(n, d, _)| n == name && *d == dir) {
                values[e].push(i as u64 + 1);
            }
        }
        let mut n = neigh(values);
        if closed && closed_viol {
            n.closed_violation = Some((Id(999), Id(999)));
        }
        let tri = |v: Id, tc: TcId| match reads[v.0 as usize - 1][tc.index()] {
            0 => Tri::False,
            1 => Tri::True,
            _ => Tri::Unknown,
        };
        let mut b_flow = Budget::new(None);
        let mut b_back = Budget::new(None);
        let got_flow = matches_with(&s, &n, &tri, &mut b_flow, &mut Recorder::default()).unwrap();
        let got_back =
            matches_backtrack(&s, &n, &tri, &mut b_back, &mut Recorder::default()).unwrap();
        prop_assert_eq!(got_flow, got_back);
    }
}

#[test]
fn flow_vs_backtrack_overlapping_directed_arcs_and_extra() {
    // Same predicate `p` in both outgoing and incoming directions, with overlapping
    // value constraints and `EXTRA p`.
    let mut b = Builder::default();
    let kids = vec![
        b.tc("p", Dir::Out, Some(crate::ir::SeId(0)), 1, Some(2)),
        b.tc("p", Dir::Out, Some(crate::ir::SeId(0)), 1, Some(1)),
        b.tc("p", Dir::In, Some(crate::ir::SeId(0)), 1, Some(1)),
        b.tc("p", Dir::In, Some(crate::ir::SeId(0)), 1, Some(1)),
    ];
    let root = b.each(kids, 1, Some(1));
    let s = b.shape(Some(root), &["p"], false);
    assert!(crate::ir::is_flat_each_of_te(&s.te, s.root, s.tcs.len()));

    let read = |v: Id, tc: TcId| match (v.0, tc.0) {
        // Outgoing values
        (1, 0) => Tri::True,
        (1, 1) => Tri::True,
        (2, 0) => Tri::Unknown,
        (2, 1) => Tri::False,
        (3, 0) => Tri::False,
        (3, 1) => Tri::False, // dropped by EXTRA
        (4, 0) => Tri::True,
        (4, 1) => Tri::True,
        // Incoming values
        (10, 2) => Tri::True,
        (10, 3) => Tri::True,
        (11, 2) => Tri::True,
        (11, 3) => Tri::False,
        (12, 2) => Tri::Unknown,
        (12, 3) => Tri::Unknown,
        _ => Tri::False,
    };

    for (out_vals, in_vals, expected) in [
        (vec![1, 2, 3], vec![10, 11], Tri::Unknown),
        (vec![1, 4], vec![10, 11], Tri::True),
        (vec![1, 4, 4, 4], vec![10, 11], Tri::False), // 4 sure arcs > cap 3
        (vec![1, 4], vec![10, 10, 10], Tri::False),   // 3 incoming sure arcs > cap 2
        (vec![1, 4], vec![10, 11, 12], Tri::Unknown), // 12 can drop under EXTRA
    ] {
        let n = neigh(vec![out_vals, in_vals]);
        let mut b_flow = Budget::new(None);
        let mut b_back = Budget::new(None);
        let got_flow = matches_with(&s, &n, &read, &mut b_flow, &mut Recorder::default()).unwrap();
        let got_back =
            matches_backtrack(&s, &n, &read, &mut b_back, &mut Recorder::default()).unwrap();
        assert_eq!(got_flow, expected);
        assert_eq!(got_flow, got_back);
    }
}

#[test]
fn flow_vs_backtrack_closed_and_repeating_one_of() {
    // CLOSED ambiguous flat EachOf
    let mut b = Builder::default();
    let kids = vec![b.p("p", 1, Some(1)), b.p("p", 1, Some(1))];
    let root = b.each(kids, 1, Some(1));
    let closed_shape = b.shape(Some(root), &[], true);
    assert!(crate::ir::is_flat_each_of_te(
        &closed_shape.te,
        closed_shape.root,
        closed_shape.tcs.len()
    ));
    let mut n = neigh(vec![vec![1, 2]]);
    assert_eq!(run(&closed_shape, &n, &all_ok), Tri::True);
    n.closed_violation = Some((Id(50), Id(99)));
    let mut b_flow = Budget::new(None);
    let mut b_back = Budget::new(None);
    assert_eq!(
        matches_with(
            &closed_shape,
            &n,
            &all_ok,
            &mut b_flow,
            &mut Recorder::default()
        )
        .unwrap(),
        Tri::False
    );
    assert_eq!(
        matches_backtrack(
            &closed_shape,
            &n,
            &all_ok,
            &mut b_back,
            &mut Recorder::default()
        )
        .unwrap(),
        Tri::False
    );

    // Repeating OneOf must stay on the backtracking path because two repetitions can
    // satisfy different alternatives: `(p [1 2] | p [2 3]){2}` on `{1, 3}`.
    let mut b = Builder::default();
    let kids = vec![b.p("p", 1, Some(1)), b.p("p", 1, Some(1))];
    let root = b.one(kids, 2, Some(2));
    let one_of = b.shape(Some(root), &[], false);
    assert!(!crate::ir::is_flat_each_of_te(
        &one_of.te,
        one_of.root,
        one_of.tcs.len()
    ));
    let read = |v: Id, tc: TcId| match tc.0 {
        0 => Tri::from(v.0 == 1 || v.0 == 2),
        _ => Tri::from(v.0 == 2 || v.0 == 3),
    };
    for vals in [vec![1, 3], vec![1, 1], vec![1, 2, 3], vec![1]] {
        let n = neigh(vec![vals]);
        let mut b_flow = Budget::new(None);
        let mut b_back = Budget::new(None);
        let got_flow =
            matches_with(&one_of, &n, &read, &mut b_flow, &mut Recorder::default()).unwrap();
        let got_back =
            matches_backtrack(&one_of, &n, &read, &mut b_back, &mut Recorder::default()).unwrap();
        assert_eq!(got_flow, got_back);
    }
}

#[test]
fn flow_vs_backtrack_semantic_actions_and_rollback() {
    // Ambiguous flat EachOf with TC, group, and shape semantic actions.
    let mut b = Builder::default();
    let x = b.p("p", 1, Some(1));
    let y = b.p("p", 1, Some(1));
    b.acts(x, act("reject 1"));
    let root = b.each(vec![x, y], 1, Some(1));
    b.acts(root, act("size 2"));
    let mut s = b.shape(Some(root), &[], false);
    s.sem_acts = act("shape");
    assert!(crate::ir::is_flat_each_of_te(&s.te, s.root, s.tcs.len()));

    // Feasible: first assignment (1->x, 2->y) fails & rolls back, second (2->x, 1->y) passes.
    let n_ok = neigh(vec![vec![1, 2]]);
    let (mut rec_flow, mut rec_back) = (Recorder::default(), Recorder::default());
    let (mut b_flow, mut b_back) = (Budget::new(None), Budget::new(None));
    let r_flow = matches_with(&s, &n_ok, &all_ok, &mut b_flow, &mut rec_flow).unwrap();
    let r_back = matches_backtrack(&s, &n_ok, &all_ok, &mut b_back, &mut rec_back).unwrap();
    assert_eq!(r_flow, Tri::True);
    assert_eq!(r_flow, r_back);
    assert_eq!(rec_flow.log, rec_back.log);
    assert_eq!(rec_flow.log, vec!["tc 2", "group 2", "shape 7"]);

    // Structurally infeasible (only 1 arc for 2 mandatory constraints): zero actions run.
    let n_bad = neigh(vec![vec![2]]);
    let (mut rec_flow, mut rec_back) = (Recorder::default(), Recorder::default());
    let r_flow = matches_with(&s, &n_bad, &all_ok, &mut b_flow, &mut rec_flow).unwrap();
    let r_back = matches_backtrack(&s, &n_bad, &all_ok, &mut b_back, &mut rec_back).unwrap();
    assert_eq!(r_flow, Tri::False);
    assert_eq!(r_flow, r_back);
    assert!(rec_flow.log.is_empty());
    assert!(rec_back.log.is_empty());

    // Undecided reads: zero actions run.
    let (mut rec_flow, mut rec_back) = (Recorder::default(), Recorder::default());
    let maybe = |_: Id, _: TcId| Tri::Unknown;
    let r_flow = matches_with(&s, &n_ok, &maybe, &mut b_flow, &mut rec_flow).unwrap();
    let r_back = matches_backtrack(&s, &n_ok, &maybe, &mut b_back, &mut rec_back).unwrap();
    assert_eq!(r_flow, Tri::Unknown);
    assert_eq!(r_flow, r_back);
    assert!(rec_flow.log.is_empty());
    assert!(rec_back.log.is_empty());
}

/// The most bytes that `memory` admits now. The root's own setup counts against the limit
/// without being in its live bytes, and its size depends on the features of the build, so
/// this asks for reservations instead.
fn admissible(memory: &OutputBudget, limit: u64) -> u64 {
    let (mut fits, mut refused) = (0, limit + 1);
    while refused - fits > 1 {
        let bytes = fits + (refused - fits) / 2;
        if memory.reserve(bytes).is_ok() {
            fits = bytes;
        } else {
            refused = bytes;
        }
    }
    fits
}

#[test]
fn flow_network_pre_admits_memory_budget() {
    use sparkles_core::sparql::QueryOptions;
    use sparkles_core::store::{Store, StoreOptions};

    // 20 overlapping constraints on `p` with a Hall/pigeonhole failure (requires FlowNet).
    let mut b = Builder::default();
    let kids: Vec<TeId> = (0..20).map(|_| b.p("p", 1, Some(1))).collect();
    let root = b.each(kids, 1, Some(1));
    let s = b.shape(Some(root), &[], false);
    let n = neigh(vec![(1..=20).collect()]);
    let read = |v: Id, tc: TcId| {
        if tc.0 < 10 {
            Tri::from(v.0 <= 9)
        } else {
            Tri::True
        }
    };

    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();

    // Tight remaining memory budget: leave 2 KiB of the 64 KiB budget, which holds the
    // ~1 KiB of candidate classes and is smaller than FlowNet's ~2.4 KiB buffers.
    let limit = 64 * 1024;
    let tight_opts = crate::ValidateOptions {
        selector_query: Some(QueryOptions {
            max_memory_bytes: Some(limit),
            ..Default::default()
        }),
        ..Default::default()
    };
    let tight_root = crate::shapemap::output_root(&snap, &tight_opts, None).unwrap();
    let free = admissible(tight_root.budget(), limit);
    let _held = tight_root.budget().reserve(free - 2048).unwrap();
    let mut budget = Budget::new(Some(100));
    let err = matches_with_memory(
        &s,
        &n,
        &read,
        &mut budget,
        &mut Recorder::default(),
        tight_root.budget(),
    )
    .unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded, got {err:?}"
    );
    drop(_held);

    // Ample memory budget: succeeds and releases FlowNet reservation on return.
    let ample_opts = crate::ValidateOptions {
        selector_query: Some(QueryOptions {
            max_memory_bytes: Some(limit),
            ..Default::default()
        }),
        ..Default::default()
    };
    let ample_root = crate::shapemap::output_root(&snap, &ample_opts, None).unwrap();
    let before = admissible(ample_root.budget(), limit);
    let mut budget = Budget::new(Some(100));
    let got = matches_with_memory(
        &s,
        &n,
        &read,
        &mut budget,
        &mut Recorder::default(),
        ample_root.budget(),
    )
    .unwrap();
    assert_eq!(got, Tri::False);
    // Reservation must have been released once the flow solver returned.
    assert_eq!(
        admissible(ample_root.budget(), limit),
        before,
        "flow network leaked memory reservation"
    );
}

#[test]
fn hard_negative_flat_each_of_rejects_in_polynomial_time() {
    // Construct a Hall-violating ambiguous flat EachOf with `k` constraints on `p`:
    // the first `k/2` constraints can only match `k/2 - 1` values, while the remaining
    // `k/2` constraints can match all `k` values. Every local count/avail bound passes,
    // yet no valid partition exists.
    let make_case = |k: usize| {
        let mut b = Builder::default();
        let kids: Vec<TeId> = (0..k).map(|_| b.p("p", 1, Some(1))).collect();
        let root = b.each(kids, 1, Some(1));
        let s = b.shape(Some(root), &[], false);
        let n = neigh(vec![(1..=k as u64).collect()]);
        let half = k as u32 / 2;
        let read = move |v: Id, tc: TcId| {
            if tc.0 < half {
                Tri::from(v.0 < u64::from(half))
            } else {
                Tri::True
            }
        };
        (s, n, read)
    };

    // At k = 14, verify exact parity with backtracking on a Hall-violating negative instance.
    let (s14, n14, read14) = make_case(14);
    let mut back_budget = Budget::new(None);
    assert_eq!(
        matches_backtrack(
            &s14,
            &n14,
            &read14,
            &mut back_budget,
            &mut Recorder::default(),
        )
        .unwrap(),
        Tri::False
    );
    let mut flow_budget = Budget::new(Some(100));
    assert_eq!(
        matches_with(
            &s14,
            &n14,
            &read14,
            &mut flow_budget,
            &mut Recorder::default(),
        )
        .unwrap(),
        Tri::False
    );
    assert_eq!(flow_budget.used, 1);

    // At k = 80 and k = 120 (completely intractable for backtracking: C(80, 39) > 10^22),
    // the lower-bound flow solver rejects in polynomial time (< 50 ms) with 1 unit of work.
    for k in [80usize, 120usize] {
        let (sk, nk, readk) = make_case(k);
        let t = Instant::now();
        let mut flow_budget = Budget::new(Some(100));
        let got =
            matches_with(&sk, &nk, &readk, &mut flow_budget, &mut Recorder::default()).unwrap();
        assert_eq!(got, Tri::False);
        assert_eq!(flow_budget.used, 1);
        assert!(
            t.elapsed().as_secs_f64() < 0.25,
            "k={k} took {:?}",
            t.elapsed()
        );
    }

    // Feasible counterpart at k = 80 (first 40 constraints match 40 values instead of 39):
    // must accept in polynomial time as well.
    let mut b = Builder::default();
    let kids: Vec<TeId> = (0..80).map(|_| b.p("p", 1, Some(1))).collect();
    let root = b.each(kids, 1, Some(1));
    let s_ok = b.shape(Some(root), &[], false);
    let n_ok = neigh(vec![(1..=80).collect()]);
    let read_ok = |v: Id, tc: TcId| {
        if tc.0 < 40 {
            Tri::from(v.0 <= 40)
        } else {
            Tri::True
        }
    };
    let t = Instant::now();
    let mut flow_budget = Budget::new(Some(100));
    let got_ok = matches_with(
        &s_ok,
        &n_ok,
        &read_ok,
        &mut flow_budget,
        &mut Recorder::default(),
    )
    .unwrap();
    assert_eq!(got_ok, Tri::True);
    assert_eq!(flow_budget.used, 1);
    assert!(t.elapsed().as_secs_f64() < 0.25, "{:?}", t.elapsed());
}

#[test]
fn advisory_flow_precheck_preserves_finite_partition_budget_and_trace() {
    use sparkles_core::io::{RdfFormat, Source};
    use sparkles_core::store::{Store, StoreOptions};

    // P2 #1: flat ambiguous EachOf with resolved TC semantic action under max_partitions = Some(2).
    // Backtracking uses 2 partitions (1 count vector leaf + 1 assignment); flow is advisory
    // here and must not charge an extra partition.
    let mut b = Builder::default();
    let x = b.tc("p", Dir::Out, None, 1, Some(1));
    let y = b.tc("p", Dir::Out, None, 1, Some(1));
    b.acts(x, act("print"));
    let root = b.each(vec![x, y], 1, Some(1));
    let s = b.shape(Some(root), &[], false);
    assert!(crate::ir::is_flat_each_of_te(&s.te, s.root, s.tcs.len()));
    let n = neigh(vec![vec![1, 2]]);

    let mut b_flow = Budget::new(Some(2));
    let mut b_back = Budget::new(Some(2));
    let (mut rec_flow, mut rec_back) = (Recorder::default(), Recorder::default());
    let r_flow = matches_with(&s, &n, &all_ok, &mut b_flow, &mut rec_flow).unwrap();
    let r_back = matches_backtrack(&s, &n, &all_ok, &mut b_back, &mut rec_back).unwrap();
    assert_eq!(r_flow, Tri::True);
    assert_eq!(r_flow, r_back);
    assert_eq!(b_flow.used, b_back.used);
    assert_eq!(b_flow.used, 2);
    assert_eq!(rec_flow.log, rec_back.log);

    // End-to-end ShExC Test extension print trace with `max_partitions: Some(2)`.
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .\nex:n ex:p 1 , 2 .\n".to_vec(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let schema = crate::Schema::parse_shexc(
        "PREFIX ex: <http://ex.org/>
         ex:S { ex:p . %<http://shex.io/extensions/Test/>{ print(o) %} ; ex:p . }",
        None,
    )
    .unwrap();
    let compiled = crate::compile(&schema, &crate::NoImports).unwrap();
    let map = crate::ShapeMap::parse("ex:n@ex:S", compiled.prefixes(), None).unwrap();
    let opts = crate::ValidateOptions {
        max_partitions: Some(2),
        semact_trace: true,
        parallel: false,
        ..Default::default()
    };
    let res = crate::validate(&store.snapshot(), &compiled, &map, &opts).unwrap();
    assert!(res.conforms);
    assert_eq!(res.results.len(), 1);
    assert_eq!(res.results[0].prints.len(), 1);
}

#[test]
fn mid_flow_cancellation_and_deadline_propagate_promptly() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    // 1. Mid-classification cancellation: flip cancel flag after 1,500 reads.
    let mut b = Builder::default();
    let kids: Vec<TeId> = (0..64).map(|_| b.p("p", 1, Some(1))).collect();
    let root = b.each(kids, 1, Some(1));
    let s = b.shape(Some(root), &[], false);
    let n = neigh(vec![(1..=64).collect()]);
    let cancel = Arc::new(AtomicBool::new(false));
    let reads = AtomicUsize::new(0);
    let cancel_in_read = Arc::clone(&cancel);
    let read = |v: Id, tc: TcId| {
        if reads.fetch_add(1, Ordering::Relaxed) >= 1500 {
            cancel_in_read.store(true, Ordering::Relaxed);
        }
        Tri::from(tc.0 < 32 && v.0 <= 31 || tc.0 >= 32)
    };
    let limits = Limits {
        cancellation: Some(sparkles_core::task::Cancellation::from_flags([cancel])),
        ..Default::default()
    };
    let mut budget = Budget::new(Some(100));
    let err = matches_with_limits(
        &s,
        &n,
        &read,
        &mut budget,
        &mut Recorder::default(),
        &limits,
    )
    .unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::Cancelled)
        ),
        "expected Cancelled, got {err:?}"
    );
    assert!(reads.load(Ordering::Relaxed) < 64 * 64);

    // 2. Mid-Dinic BFS/DFS cancellation: cancel deterministically inside FlowNet::max_flow.
    let k = 80usize;
    let n_nodes = 3 + k + k;
    let mut n_fwd = k + k + 1;
    for ci in 0..k {
        n_fwd += k - ci;
    }
    let mut net = FlowNet::new(n_nodes, n_fwd * 2, None, &mut || Ok(())).unwrap();
    let class_base = 3u32;
    let tc_base = 3u32 + k as u32;
    for ci in 0..k {
        let cn = class_base + ci as u32;
        net.add_edge(FLOW_SRC, cn, 1);
        for t in ci..k {
            net.add_edge(cn, tc_base + t as u32, 1);
        }
        net.add_edge(tc_base + ci as u32, FLOW_SNK, 1);
    }
    net.add_edge(FLOW_OVERFLOW, FLOW_SNK, 1);
    let mut polls = 0usize;
    let err = net
        .max_flow(&mut || {
            polls += 1;
            if polls >= 3 {
                return Err(sparkles_core::Error::Cancelled.into());
            }
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(
        err.downcast_ref::<sparkles_core::Error>(),
        Some(sparkles_core::Error::Cancelled)
    ));
    assert_eq!(polls, 3);

    // 3. Expired deadline fails immediately with Timeout.
    let expired = Limits {
        deadline: Some(Instant::now() - Duration::from_secs(1)),
        ..Default::default()
    };
    let err = matches_with_limits(
        &s,
        &n,
        &all_ok,
        &mut budget,
        &mut Recorder::default(),
        &expired,
    )
    .unwrap_err();
    assert!(matches!(
        err.downcast_ref::<sparkles_core::Error>(),
        Some(sparkles_core::Error::Timeout)
    ));
}

#[test]
fn class_index_and_option_lists_pre_admit_memory_before_growth() {
    use sparkles_core::sparql::QueryOptions;
    use sparkles_core::store::{Store, StoreOptions};

    // 100 constraints and 60 distinct classes each holding ~40-100 option IDs so
    // `class_index` and option-list storage grow past 32 KiB.
    let mut b = Builder::default();
    let kids: Vec<TeId> = (0..100).map(|_| b.p("p", 0, Some(2))).collect();
    let root = b.each(kids, 1, Some(1));
    let s = b.shape(Some(root), &[], false);
    let n = neigh(vec![(1..=60).collect()]);
    let read = |v: Id, tc: TcId| Tri::from(u64::from(tc.0) >= v.0 - 1);

    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let limit = 64 * 1024;
    let opts = crate::ValidateOptions {
        selector_query: Some(QueryOptions {
            max_memory_bytes: Some(limit),
            ..Default::default()
        }),
        ..Default::default()
    };
    let root = crate::shapemap::output_root(&snap, &opts, None).unwrap();
    // Leave only ~4 KiB free so class_index / option-list growth must fail pre-admission.
    let _held = root.budget().reserve(51 * 1024).unwrap();
    let mut budget = Budget::new(Some(100));
    let err = matches_with_memory(
        &s,
        &n,
        &read,
        &mut budget,
        &mut Recorder::default(),
        root.budget(),
    )
    .unwrap_err();
    assert!(
        matches!(
            err.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded on class_index/option-list growth, got {err:?}"
    );
}
