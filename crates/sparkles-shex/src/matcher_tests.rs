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
}
