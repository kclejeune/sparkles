//! Demand programs over relations (item 839's plan, Phase 4, §20.1 and §20.2): the
//! answers of query-time sessions over rule programs with relations and negation equal
//! the full run's.

use super::maintain::chain_and_key_rules;
use super::*;
use crate::engine::frontend::ProgramInfo;
use crate::extras::Extras;
use crate::facts::Base;
use crate::incremental::tests::{Vocab as TV, set_default_graph};
use crate::query::{QueryReasoner, Session};
use crate::{Inputs, Profile};
use rustc_hash::FxHashSet;
use sparkles_core::sparql::reasoning::SessionRequest;
use sparkles_core::store::Snapshot;
use std::sync::Arc;

type Triple = [u64; 3];

/// Rules over relations, made again for every session's terms.
pub(super) type Source = Arc<dyn Fn(&Terms) -> (Relations, Vec<Rule>) + Send + Sync>;

fn build(source: &Source, t: &Terms) -> Program {
    let (rels, rules) = source(t);
    Program::new(rels, rules, &Vocab::of(t), &t.budget()).unwrap()
}

pub(super) fn reasoner(source: &Source) -> QueryReasoner {
    let s = source.clone();
    QueryReasoner::new(
        Profile::Rules(String::new()),
        &Extras::default(),
        Inputs::default(),
    )
    .unwrap()
    .with_program(Arc::new(
        move |t: &Terms, _: &mut WorkingWarnings, _: &mut dyn FnMut() -> anyhow::Result<()>| {
            Ok(ProgramInfo::bare(build(&s, t), &t.budget()))
        },
    ))
}

fn request(snap: &Arc<Snapshot>) -> SessionRequest {
    SessionRequest {
        snap: snap.clone(),
        readable: None,
        stop: Arc::new(|| Ok(())),
        max_memory: None,
        memory_parent: None,
        no_cache: true,
    }
}

/// Every fact of the full run of the program over `base`, decoded.
fn full(v: &TV, source: &Source, base: &FxHashSet<Triple>) -> BTreeSet<Fact> {
    let snap = set_default_graph(v, base);
    let terms = Terms::new(snap.clone());
    let p = build(source, &terms);
    let b = Base::new(snap, &[Id::DEFAULT_GRAPH]).unwrap();
    let mut g = Graph::with_base(Arc::new(b));
    g.set_relations();
    let mut w = WorkingWarnings::new(&terms.budget());
    engine::run_program(&mut g, &p, &terms, &limits(), &mut w).unwrap();
    every(&g, &terms, &p)
}

/// The facts of `g`, both tiers, without the magic facts of a demand program.
fn every(g: &Graph, t: &Terms, p: &Program) -> BTreeSet<Fact> {
    let mut out: BTreeSet<Fact> = g
        .facts()
        .filter(|f| t.valid(f) || is_key(f[1]))
        .map(|f| decode(t, p, f))
        .collect();
    g.base()
        .unwrap()
        .for_each(None, None, None, |f| {
            out.insert((None, f.to_vec()));
            true
        })
        .unwrap();
    out
}

/// A pattern: a relation or a triple predicate (`None` for a relation's `Some`), the
/// first column or subject, and the last column or object when it is not a tail.
#[derive(Clone, Copy, Debug)]
struct Pat {
    rel: Option<RelId>,
    pred: u64,
    s: Option<u64>,
    o: Option<u64>,
}

impl Pat {
    fn ids(&self) -> [Option<u64>; 3] {
        match self.rel {
            None => [self.s, Some(self.pred), self.o],
            Some(r) => [self.s, Some(key(r)), self.o],
        }
    }

    fn matches(&self, f: &Fact) -> bool {
        match (self.rel, f.0) {
            (None, None) => {
                f.1[1] == self.pred
                    && self.s.is_none_or(|s| f.1[0] == s)
                    && self.o.is_none_or(|o| f.1[2] == o)
            }
            (Some(r), Some(fr)) if r.0 == fr => {
                self.s.is_none_or(|s| f.1.first() == Some(&s))
                    && self.o.is_none_or(|o| f.1.get(1) == Some(&o))
            }
            _ => false,
        }
    }
}

/// The facts a session derives for `pats` at once, with linear recursion rewritten or
/// not.
fn session_facts(
    v: &TV,
    source: &Source,
    base: &FxHashSet<Triple>,
    pats: &[Pat],
    linear: bool,
) -> BTreeSet<Fact> {
    let snap = set_default_graph(v, base);
    let qr = reasoner(source);
    let mut s: Session = qr.test_session(request(&snap), linear).unwrap();
    let ids: Vec<[Option<u64>; 3]> = pats.iter().map(Pat::ids).collect();
    s.derive_ids(&ids).unwrap();
    let p = build(source, s.terms());
    every(s.graph().unwrap(), s.terms(), &p)
}

/// The session's facts are facts of the full run, and every fact of the full run that a
/// pattern matches is the session's.
fn check(v: &TV, source: &Source, base: &FxHashSet<Triple>, pats: &[Pat], what: &str) {
    let want = full(v, source, base);
    for linear in [true, false] {
        let got = session_facts(v, source, base, pats, linear);
        let extra: Vec<&Fact> = got.difference(&want).collect();
        assert!(
            extra.is_empty(),
            "{what} {pats:?}: not in the full run {extra:?}"
        );
        for p in pats {
            let missing: Vec<&Fact> = want
                .iter()
                .filter(|f| p.matches(f) && !got.contains(*f))
                .collect();
            assert!(
                missing.is_empty(),
                "{what} {p:?} linear {linear}: missing {missing:?}"
            );
        }
    }
}

fn tp(pred: u64, s: Option<u64>, o: Option<u64>) -> Pat {
    Pat {
        rel: None,
        pred,
        s,
        o,
    }
}

fn rp(r: u32, s: Option<u64>, o: Option<u64>) -> Pat {
    Pat {
        rel: Some(RelId(r)),
        pred: 0,
        s,
        o,
    }
}

/// Demand over Phase 3's chain of six properties and key of four values, for every
/// binding of the derived triples' subject and object, and of the relations' first
/// column, equals the full run.
#[test]
fn demand_over_chains_and_keys_equals_the_full_run() {
    let v = Arc::new(TV::new());
    let vv = v.clone();
    let source: Source = Arc::new(move |_: &Terms| chain_and_key_rules(&vv));
    let p = |i: usize| v.props[i % 2];
    let ind = |i: usize| v.inds[i];
    let mut base: FxHashSet<Triple> = (0..6).map(|i| [ind(i), p(i), ind(i + 1)]).collect();
    base.insert([ind(2), p(1), ind(2)]);
    base.insert([ind(5), p(1), ind(5)]);
    let mut values: Vec<Option<u64>> = (0..8).map(|i| Some(ind(i))).collect();
    values.push(None);
    for &pred in &v.props[..4] {
        for &s in &values {
            check(&v, &source, &base, &[tp(pred, s, None)], "subject");
            check(&v, &source, &base, &[tp(pred, None, s)], "object");
        }
        check(
            &v,
            &source,
            &base,
            &[tp(pred, Some(ind(0)), Some(ind(6)))],
            "both",
        );
    }
    // the relations by their first column: chain(x, list, i, y) and keyed(x, i, k)
    for r in 0..2 {
        for &s in &values {
            check(&v, &source, &base, &[rp(r, s, None)], "relation");
        }
    }
    // several patterns in one program
    check(
        &v,
        &source,
        &base,
        &[
            tp(v.props[2], Some(ind(0)), None),
            tp(v.props[3], None, Some(ind(5))),
            rp(1, Some(ind(2)), None),
        ],
        "together",
    );
}

/// A demand with every position free asks for every fact the rules give, and gives no
/// relation fact to a query, since none is valid RDF.
#[test]
fn free_demands_return_no_relation_fact() {
    use sparkles_core::sparql::reasoning::{Demand, DemandTerm, ReasoningSession};
    let v = Arc::new(TV::new());
    let vv = v.clone();
    let source: Source = Arc::new(move |_: &Terms| chain_and_key_rules(&vv));
    let p = |i: usize| v.props[i % 2];
    let ind = |i: usize| v.inds[i];
    let mut base: FxHashSet<Triple> = (0..6).map(|i| [ind(i), p(i), ind(i + 1)]).collect();
    base.insert([ind(2), p(1), ind(2)]);
    let want = full(&v, &source, &base);
    let snap = set_default_graph(&v, &base);
    let qr = reasoner(&source);
    let mut s: Session = qr.test_session(request(&snap), true).unwrap();
    let free = Demand {
        s: DemandTerm::Var,
        p: DemandTerm::Var,
        o: DemandTerm::Var,
    };
    s.prepare(&[free], false).unwrap();
    let out = s.derive(vec![(0, Vec::new())]).unwrap();
    assert!(!out.facts.is_empty());
    for f in &out.facts {
        assert!(!is_key(f[1]), "{f:?}");
        assert!(want.contains(&(None, f.to_vec())), "{f:?}");
    }
    let derived: BTreeSet<&Fact> = want
        .iter()
        .filter(|f| f.0.is_none() && !base.contains(&[f.1[0], f.1[1], f.1[2]]))
        .collect();
    let got: BTreeSet<Fact> = out.facts.iter().map(|f| (None, f.to_vec())).collect();
    for f in derived {
        assert!(got.contains(f), "{f:?} missing");
    }
}

/// `(x p0 y) → R(x)` and `(x p1 y), not R(x) → (x p2 y)`, and the same with the negated
/// atom a triple, `(x p1 y), not (x p3 _) → (x p2 y)`: the negation reads a complete
/// lower stage.
#[test]
fn a_negation_on_demand_reads_a_complete_lower_stage() {
    let v = Arc::new(TV::new());
    let ind = |i: usize| v.inds[i];
    let (p0, p1, p2, p3) = (v.props[0], v.props[1], v.props[2], v.props[3]);
    let relation: Source = Arc::new(move |_: &Terms| {
        let (rels, ids) = rels(&[1]);
        let rules = vec![
            rule(
                "r",
                vec![pos(tri(V(0), p0, V(1)))],
                vec![head(rel(ids[0], &[V(0)]))],
            ),
            rule(
                "q",
                vec![pos(tri(V(0), p1, V(1))), neg(rel(ids[0], &[V(0)]))],
                vec![head(tri(V(0), p2, V(1)))],
            ),
        ];
        (rels, rules)
    });
    let triple: Source = Arc::new(move |_: &Terms| {
        let rules = vec![
            rule(
                "r",
                vec![pos(tri(V(0), p0, V(1)))],
                vec![head(tri(V(0), p3, V(1)))],
            ),
            rule(
                "q",
                vec![pos(tri(V(0), p1, V(1))), neg(tri(V(0), p3, Any))],
                vec![head(tri(V(0), p2, V(1)))],
            ),
        ];
        (Relations::default(), rules)
    });
    let base: FxHashSet<Triple> = [
        [ind(0), p0, ind(1)],
        [ind(0), p1, ind(1)],
        [ind(2), p1, ind(3)],
        [ind(4), p0, ind(4)],
        [ind(4), p1, ind(5)],
    ]
    .into_iter()
    .collect();
    for (what, source) in [("relation", &relation), ("triple", &triple)] {
        let want = full(&v, source, &base);
        assert!(want.contains(&(None, vec![ind(2), p2, ind(3)])), "{what}");
        assert!(!want.contains(&(None, vec![ind(0), p2, ind(1)])), "{what}");
        for s in [None, Some(ind(0)), Some(ind(2)), Some(ind(4))] {
            check(&v, source, &base, &[tp(p2, s, None)], what);
            check(&v, source, &base, &[tp(p2, None, s)], what);
        }
    }
}

/// A binary relation beside `(x ?p y) → (y ?p x)`: the rule with a variable predicate
/// gives no relation fact, so a demand on the relation does not answer with the reversed
/// pairs that its copy specialized to the relation's key would derive.
#[test]
fn a_variable_predicate_head_gives_no_relation_fact() {
    let v = Arc::new(TV::new());
    let ind = |i: usize| v.inds[i];
    let (p0, ty, c0) = (v.props[0], v.iri[&format!("{RDF}type")], v.classes[0]);
    let source: Source = Arc::new(move |_: &Terms| {
        let (rels, ids) = rels(&[2]);
        let rules = vec![
            rule(
                "sym",
                vec![pos(IAtom::triple(V(0), V(1), V(2)))],
                vec![head(IAtom::triple(V(2), V(1), V(0)))],
            ),
            // r is not symmetric: only a typed subject starts a pair
            rule(
                "r",
                vec![pos(tri(V(0), p0, V(1))), pos(tri(V(0), ty, C(c0)))],
                vec![head(rel(ids[0], &[V(0), V(1)]))],
            ),
        ];
        (rels, rules)
    });
    let base: FxHashSet<Triple> = [[ind(0), p0, ind(1)], [ind(0), ty, c0]]
        .into_iter()
        .collect();
    let want = full(&v, &source, &base);
    assert!(want.contains(&(Some(0), vec![ind(0), ind(1)])));
    assert!(!want.contains(&(Some(0), vec![ind(1), ind(0)])));
    for s in [None, Some(ind(0)), Some(ind(1))] {
        check(&v, &source, &base, &[rp(0, s, None)], "subject");
        check(&v, &source, &base, &[rp(0, None, s)], "object");
    }
}

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

/// A negated relation of arity 3 with a constant in its first tail column: the lower
/// stage completes the whole relation, since its third lowered argument is a tail column
/// and not the object.
#[test]
fn a_negated_tail_constant_does_not_narrow_the_lower_stage() {
    let v = Arc::new(TV::new());
    let ind = |i: usize| v.inds[i];
    let (p0, p1, p2) = (v.props[0], v.props[1], v.props[2]);
    let five = ind(5);
    let source: Source = Arc::new(move |_: &Terms| {
        let (rels, ids) = rels(&[3]);
        let rules = vec![
            rule(
                "t",
                vec![pos(tri(V(0), p0, V(1)))],
                vec![head(rel(ids[0], &[V(0), C(five), V(1)]))],
            ),
            rule(
                "q",
                vec![
                    pos(tri(V(0), p1, V(1))),
                    neg(rel(ids[0], &[V(0), C(five), V(1)])),
                ],
                vec![head(tri(V(0), p2, V(1)))],
            ),
        ];
        (rels, rules)
    });
    let base: FxHashSet<Triple> = [
        [ind(0), p0, ind(1)],
        [ind(0), p1, ind(1)],
        [ind(2), p1, ind(3)],
    ]
    .into_iter()
    .collect();
    let want = full(&v, &source, &base);
    assert!(!want.contains(&(None, vec![ind(0), p2, ind(1)])));
    for s in [None, Some(ind(0)), Some(ind(2))] {
        check(&v, &source, &base, &[tp(p2, s, None)], "subject");
    }
}

/// The constants of a random program of Phase 2 as terms of `v`'s store: the values 1 and
/// 2 as individuals, the triple predicates as properties.
fn store_rules(v: &TV, rules: &[Rule]) -> Vec<Rule> {
    let map = |s: Slot| match s {
        C(c) if c == n(1) => C(v.inds[0]),
        C(c) if c == n(2) => C(v.inds[1]),
        C(c) if c == n(P0) => C(v.props[0]),
        C(c) if c == n(P0 + 1) => C(v.props[1]),
        s => s,
    };
    let atom = |a: &IAtom| IAtom {
        pred: a.pred,
        args: a.args.iter().map(|&s| map(s)).collect(),
    };
    rules
        .iter()
        .map(|r| Rule {
            name: r.name.clone(),
            nvars: r.nvars,
            body: r
                .body
                .iter()
                .map(|l| match l {
                    Literal::Pos(a) => Literal::Pos(atom(a)),
                    Literal::Neg(a) => Literal::Neg(atom(a)),
                    Literal::Builtin(b) => Literal::Builtin(b.clone()),
                })
                .collect(),
            head: r
                .head
                .iter()
                .map(|h| match h {
                    Head::Atom(a) => Head::Atom(atom(a)),
                    Head::Action(k, args) => Head::Action(*k, args.clone()),
                })
                .collect(),
            exists: r.exists.clone(),
            vars: r.vars.clone(),
        })
        .collect()
}

/// Random programs of Phase 2, relations of arities 0 to 5 with recursion and negated
/// atoms, over the store: the relations' input facts come from triples of their own
/// predicates. For random patterns, each in a session of its own, the session's facts
/// are the full run's and hold every fact of the full run that the pattern matches, and
/// no program that stratifies is refused by the demand transformation.
#[test]
fn random_programs_on_demand_equal_their_full_runs() {
    let v = Arc::new(TV::new());
    let (in1, in2) = (v.props[2], v.props[3]);
    let mut checked = 0;
    let mut negated = 0;
    for seed in 1..=4000u64 {
        let t = super::terms();
        let Some((p, facts)) = random_program(&t, seed) else {
            continue;
        };
        let vv = v.clone();
        let source: Source = Arc::new(move |_: &Terms| {
            let t = super::terms();
            let (p, _) = random_program(&t, seed).expect("a program");
            let mut rules = store_rules(&vv, &p.rules);
            // the input facts of relations 1 and 2, from triples
            rules.push(rule(
                "in1",
                vec![pos(tri(V(0), in1, V(0)))],
                vec![head(rel(RelId(1), &[V(0)]))],
            ));
            rules.push(rule(
                "in2",
                vec![pos(tri(V(0), in2, V(1)))],
                vec![head(rel(RelId(2), &[V(0), V(1)]))],
            ));
            (p.relations, rules)
        });
        let val = |x: u64| if x == n(1) { v.inds[0] } else { v.inds[1] };
        let base: FxHashSet<Triple> = facts
            .iter()
            .map(|f| match f.0 {
                None => [val(f.1[0]), v.props[0], val(f.1[2])],
                Some(1) => [val(f.1[0]), in1, val(f.1[0])],
                Some(_) => [val(f.1[0]), in2, val(f.1[1])],
            })
            .collect();
        negated += usize::from(p.strata.has_negation);
        let mut rng = super::Rng(seed | 1);
        let value = |rng: &mut super::Rng| match rng.below(3) {
            0 => None,
            1 => Some(v.inds[0]),
            _ => Some(v.inds[1]),
        };
        for _ in 0..3 {
            let pat = match rng.below(7) {
                i @ 0..5 => {
                    let s = value(&mut rng);
                    // the last column is a pattern position only up to arity 2
                    let o = if [0u16, 1, 2, 3, 5][i] == 2 {
                        value(&mut rng)
                    } else {
                        None
                    };
                    rp(i as u32, s, o)
                }
                i => tp(v.props[i - 5], value(&mut rng), value(&mut rng)),
            };
            check(&v, &source, &base, &[pat], &format!("seed {seed}"));
        }
        checked += 1;
    }
    eprintln!("checked {checked} negated {negated}");
    assert!(checked > 300, "{checked} programs checked");
    assert!(negated > 100, "{negated} programs had a negation");
}

/// The lowered rules of `rels` and `rules`, every stratum's, for a demand transformation.
fn lowered_rules(t: &Terms, rels: Relations, rules: Vec<Rule>) -> Vec<engine::CRule> {
    let p = Program::new(rels, rules, &Vocab::of(t), &t.budget()).unwrap();
    let lowered = p.lower(&t.budget()).unwrap();
    lowered
        .strata
        .iter()
        .flatten()
        .map(engine::CRule::clone_shallow)
        .collect()
}

/// The keys of every stage of the demand program of `root` over `rules`, with demands
/// that bind the later columns of relations (item 1102) or only their first column.
fn demand_keys(
    t: &Terms,
    rules: &[engine::CRule],
    root: crate::demand::Key,
    first_column_only: bool,
) -> (Vec<crate::demand::Key>, usize) {
    use crate::demand::{FIRST_COLUMN_ONLY, Pass, transform};
    let est = |_: &engine::Atom, _: &[bool]| (1.0, 1.0);
    FIRST_COLUMN_ONLY.with(|c| c.set(first_column_only));
    let prog = transform(rules, t, &[root], &est, Pass::Plain, false, true);
    FIRST_COLUMN_ONLY.with(|c| c.set(false));
    let prog = prog.unwrap();
    let keys = prog
        .stages
        .iter()
        .flat_map(|s| s.keys().map(|(k, _)| *k))
        .collect();
    let rules = prog.stages.iter().map(|s| s.rules.len()).sum();
    (keys, rules)
}

/// A demand on a chain's object binds the later columns of the chain relation (item
/// 1102): the bound variable goes in the magic fact and the list and position split the
/// key, where a demand on the first column alone binds no column of the relation.
#[test]
fn demands_bind_later_columns() {
    use crate::demand::{Key, KeyP};
    let v = TV::new();
    let t = Terms::new(v.store.snapshot());
    let (rels, rules) = chain_and_key_rules(&v);
    let rules = lowered_rules(&t, rels, rules);
    let root = Key::new(false, KeyP::Const(v.props[2]), true);
    let (now, rules_now) = demand_keys(&t, &rules, root, false);
    assert!(now.iter().any(|k| k.tail != 0 && !k.s), "{now:?}");
    assert!(now.iter().any(|k| k.tail_fixed[0].is_some()), "{now:?}");
    // a magic fact holds at most two values
    assert!(
        now.iter()
            .all(|k| k.tail.count_ones() + u32::from(k.s) <= 2),
        "{now:?}"
    );
    let (before, rules_before) = demand_keys(&t, &rules, root, true);
    eprintln!(
        "chain object demand: {} keys and {rules_now} rules, {} keys and {rules_before} rules with the first column only",
        now.len(),
        before.len()
    );
    assert!(
        before
            .iter()
            .all(|k| k.tail == 0 && k.tail_fixed[0].is_none()),
        "{before:?}"
    );
}

/// A relation atom of arity four whose columns are all bound when it is asked for: the
/// magic fact keeps the first column and one column of the tail, which asks for more
/// facts than needed, and sessions still give the full run's facts.
#[test]
fn three_bound_tail_columns_widen() {
    use crate::demand::{Key, KeyP};
    let v = Arc::new(TV::new());
    let vv = v.clone();
    let source: Source = Arc::new(move |_: &Terms| {
        let mut rels = Relations::default();
        let r4 = rels.declare("r4", 4, false).unwrap();
        let (p0, p1) = (vv.props[0], vv.props[1]);
        let rules = vec![
            rule(
                "make",
                vec![pos(tri(V(0), p0, V(1))), pos(tri(V(1), p1, V(2)))],
                vec![head(rel(r4, &[V(0), V(1), V(2), V(1)]))],
            ),
            // moves the second and third columns along p0
            rule(
                "step",
                vec![
                    pos(rel(r4, &[V(0), V(1), V(2), V(3)])),
                    pos(tri(V(2), p0, V(4))),
                ],
                vec![head(rel(r4, &[V(0), V(2), V(4), V(3)]))],
            ),
            rule(
                "out",
                vec![
                    pos(tri(V(0), p0, V(1))),
                    pos(tri(V(1), p1, V(2))),
                    pos(rel(r4, &[V(0), V(1), V(2), V(1)])),
                ],
                vec![head(tri(V(0), vv.props[4], V(2)))],
            ),
            rule(
                "out-last",
                vec![
                    pos(tri(V(3), p1, V(2))),
                    pos(rel(r4, &[V(0), V(1), V(2), V(3)])),
                ],
                vec![head(tri(V(0), vv.props[3], V(2)))],
            ),
        ];
        (rels, rules)
    });
    let ind = |i: usize| v.inds[i];
    let (p0, p1) = (v.props[0], v.props[1]);
    let base: FxHashSet<Triple> = [
        [ind(0), p0, ind(1)],
        [ind(1), p1, ind(2)],
        [ind(2), p0, ind(3)],
        [ind(3), p0, ind(4)],
        [ind(1), p1, ind(4)],
        [ind(5), p0, ind(1)],
        [ind(4), p1, ind(4)],
    ]
    .into_iter()
    .collect();
    let mut values: Vec<Option<u64>> = (0..6).map(|i| Some(ind(i))).collect();
    values.push(None);
    for pred in [v.props[3], v.props[4]] {
        for &s in &values {
            check(&v, &source, &base, &[tp(pred, s, None)], "subject");
            check(&v, &source, &base, &[tp(pred, None, s)], "object");
            check(&v, &source, &base, &[tp(pred, s, Some(ind(4)))], "both");
        }
    }
    let t = Terms::new(v.store.snapshot());
    let (rels, rules) = source(&t);
    let rules = lowered_rules(&t, rels, rules);
    let (keys, _) = demand_keys(
        &t,
        &rules,
        Key::new(true, KeyP::Const(v.props[4]), false),
        false,
    );
    assert!(
        keys.iter().any(|k| k.s && k.tail.count_ones() == 1),
        "{keys:?}"
    );
}

/// A constant in a later column of a relation atom asks only the heads that can give it:
/// a head with a variable in that column is specialized to the constant, and a head with
/// another constant there is left out.
#[test]
fn a_constant_tail_column_specializes_heads() {
    use crate::demand::{Key, KeyP};
    let v = Arc::new(TV::new());
    let vv = v.clone();
    let source: Source = Arc::new(move |_: &Terms| {
        let mut rels = Relations::default();
        let r3 = rels.declare("r3", 3, false).unwrap();
        let (p0, p1, p2) = (vv.props[0], vv.props[1], vv.props[2]);
        let rules = vec![
            rule(
                "variable",
                vec![pos(tri(V(0), p0, V(1))), pos(tri(V(1), p1, V(2)))],
                vec![head(rel(r3, &[V(0), V(2), V(1)]))],
            ),
            rule(
                "other",
                vec![pos(tri(V(0), p1, V(1)))],
                vec![head(rel(r3, &[V(0), C(vv.inds[5]), V(1)]))],
            ),
            rule(
                "same",
                vec![pos(tri(V(0), p2, V(1)))],
                vec![head(rel(r3, &[V(0), C(vv.inds[3]), V(1)]))],
            ),
            rule(
                "ask",
                vec![pos(rel(r3, &[V(0), C(vv.inds[3]), V(1)]))],
                vec![head(tri(V(0), vv.props[4], V(1)))],
            ),
        ];
        (rels, rules)
    });
    let ind = |i: usize| v.inds[i];
    let (p0, p1, p2) = (v.props[0], v.props[1], v.props[2]);
    let base: FxHashSet<Triple> = [
        [ind(0), p0, ind(1)],
        [ind(1), p1, ind(3)],
        [ind(1), p0, ind(2)],
        [ind(2), p1, ind(4)],
        [ind(6), p1, ind(7)],
        [ind(2), p2, ind(6)],
    ]
    .into_iter()
    .collect();
    let want = full(&v, &source, &base);
    assert!(want.contains(&(None, vec![ind(0), v.props[4], ind(1)])));
    assert!(want.contains(&(None, vec![ind(2), v.props[4], ind(6)])));
    let mut values: Vec<Option<u64>> = (0..8).map(|i| Some(ind(i))).collect();
    values.push(None);
    for &s in &values {
        check(&v, &source, &base, &[tp(v.props[4], s, None)], "subject");
        check(&v, &source, &base, &[tp(v.props[4], None, s)], "object");
    }
    let t = Terms::new(v.store.snapshot());
    let (rels, rules) = source(&t);
    let rules = lowered_rules(&t, rels, rules);
    use crate::demand::{Pass, transform};
    let est = |_: &engine::Atom, _: &[bool]| (1.0, 1.0);
    let root = Key::new(false, KeyP::Const(v.props[4]), true);
    let prog = transform(&rules, &t, &[root], &est, Pass::Plain, false, true).unwrap();
    let keys: Vec<Key> = prog.stages[0].keys().map(|(k, _)| *k).collect();
    assert!(
        keys.iter()
            .any(|k| k.tail_fixed == [Some((0, ind(3))), None]),
        "{keys:?}"
    );
    let names: Vec<&str> = prog.stages[0]
        .rules
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert!(names.contains(&"variable"), "{names:?}");
    assert!(names.contains(&"same"), "{names:?}");
    assert!(!names.contains(&"other"), "{names:?}");
}

/// The rules of the demand programs of the random programs of Phase 2, for a demand on
/// each relation and on the triple predicate with each end bound, with demands that bind
/// later columns and with demands that bind only the first. Run with `--ignored
/// --nocapture`.
#[test]
#[ignore]
fn demand_rule_counts_of_random_programs() {
    use crate::demand::{Key, KeyP};
    let mut most = [0usize; 2];
    let mut total = [0usize; 2];
    let mut grew = 0usize;
    let mut programs = 0usize;
    for seed in 1..=4000u64 {
        let t = super::terms();
        let Some((p, _)) = random_program(&t, seed) else {
            continue;
        };
        let Ok(lowered) = p.lower(&t.budget()) else {
            continue;
        };
        let rules: Vec<engine::CRule> = lowered
            .strata
            .iter()
            .flatten()
            .map(engine::CRule::clone_shallow)
            .collect();
        let preds = (0..p.relations.len() as u32)
            .map(|r| key(RelId(r)))
            .chain([n(P0)]);
        let mut counted = [0usize; 2];
        for pred in preds {
            for (s, o) in [(true, false), (false, true)] {
                let root = Key::new(s, KeyP::Const(pred), o);
                for (i, first) in [false, true].into_iter().enumerate() {
                    crate::demand::FIRST_COLUMN_ONLY.with(|c| c.set(first));
                    let prog = crate::demand::transform(
                        &rules,
                        &t,
                        &[root],
                        &|_: &engine::Atom, _: &[bool]| (1.0, 1.0),
                        crate::demand::Pass::Plain,
                        false,
                        true,
                    );
                    crate::demand::FIRST_COLUMN_ONLY.with(|c| c.set(false));
                    let n = prog.map_or(0, |p| p.stages.iter().map(|s| s.rules.len()).sum());
                    most[i] = most[i].max(n);
                    total[i] += n;
                    counted[i] += n;
                }
            }
        }
        grew += usize::from(counted[0] > counted[1]);
        programs += 1;
    }
    eprintln!(
        "{programs} programs: largest demand program {} rules with later columns, {} with the first column only; {} and {} in all; {grew} programs grew",
        most[0], most[1], total[0], total[1]
    );
}

/// No magic rule of a demand program over a relation of arity three or more interns a
/// tail.
#[test]
fn magic_rules_intern_no_tail() {
    use crate::demand::{Key, KeyP, Pass, transform};
    let v = TV::new();
    let (mut rels, mut rules) = chain_and_key_rules(&v);
    // a tuple head whose columns its first atom binds, before an atom that rules give
    let r3 = rels.declare("r3", 3, false).unwrap();
    rules.push(rule(
        "early",
        vec![
            pos(tri(V(0), v.props[0], V(1))),
            pos(tri(V(1), v.props[2], V(2))),
        ],
        vec![head(rel(r3, &[V(0), V(1), V(1)]))],
    ));
    rules.push(rule(
        "r3-out",
        vec![pos(rel(r3, &[V(0), V(1), V(2)]))],
        vec![head(tri(V(0), v.props[4], V(2)))],
    ));
    let t = Terms::new(v.store.snapshot());
    let p = Program::new(rels, rules, &Vocab::of(&t), &t.budget()).unwrap();
    let lowered = p.lower(&t.budget()).unwrap();
    let rules: Vec<engine::CRule> = lowered
        .strata
        .iter()
        .flatten()
        .map(engine::CRule::clone_shallow)
        .collect();
    let est = |_: &engine::Atom, _: &[bool]| (1.0, 1.0);
    for (pred, s, o) in [
        (v.props[2], true, false),
        (v.props[2], false, true),
        (v.props[3], true, false),
        (v.props[4], true, false),
    ] {
        let root = Key::new(s, KeyP::Const(pred), o);
        let prog = transform(&rules, &t, &[root], &est, Pass::Plain, true, true).unwrap();
        let mut tuples = 0;
        for st in &prog.stages {
            for r in &st.rules {
                let magic = matches!(r.head.first(), Some(engine::CHead::Triple(_, C(m), _)) if prog.magic_preds.contains(m));
                if magic {
                    assert!(
                        r.builtins.iter().all(|b| b.kind != B::RelTuple),
                        "{}",
                        r.name
                    );
                } else {
                    tuples += r.builtins.iter().filter(|b| b.kind == B::RelTuple).count();
                }
            }
        }
        assert!(tuples > 0, "the adorned copies keep their tuples");
        // the early tuple is placed before the derived atom of its copy
        if pred == v.props[4] {
            assert!(
                prog.stages[0]
                    .rules
                    .iter()
                    .any(|r| r.name == "early (demand)")
            );
        }
    }
}

/// A two-list pipeline: a rule copies the members of the stored list `l0` into a derived
/// list on `l1`, reading `l0` through `listMember`, and `listMember(l1, x)` gives `R(x)`,
/// which gives the queried triple. Completing the lists below would need the copy's own
/// list read below itself, so the program is made again with lists read in the stage,
/// which then asks for the derived cells and reads `l1` again when they arrive. Rules
/// whose atoms outnumber the graph's predicates make the engine select candidates by
/// index.
#[test]
fn a_derived_list_read_in_its_stage_gives_its_members() {
    let v = Arc::new(TV::new());
    let ind = |i: usize| v.inds[i];
    let rdf = |l: &str| v.iri[&format!("{RDF}{l}")];
    let (first, rest, nil) = (rdf("first"), rdf("rest"), rdf("nil"));
    let (l0, l1, l2) = (v.list_nodes[0], v.list_nodes[1], v.list_nodes[2]);
    let (p2, copy, uses, pad) = (v.props[2], v.props[3], v.props[4], v.props[0]);
    let source: Source = Arc::new(move |_: &Terms| {
        let (rels, ids) = rels(&[1]);
        let mut rules = vec![
            rule(
                "copy",
                vec![pos(tri(V(0), copy, V(1))), bi(B::ListMember, &[V(0), V(2)])],
                vec![head(tri(V(1), first, V(2))), head(tri(V(1), rest, C(nil)))],
            ),
            rule(
                "use",
                vec![pos(tri(V(0), uses, V(1))), bi(B::ListMember, &[V(1), V(2)])],
                vec![head(rel(ids[0], &[V(2)]))],
            ),
            rule(
                "out",
                vec![pos(rel(ids[0], &[V(0)]))],
                vec![head(tri(V(0), p2, V(0)))],
            ),
        ];
        for i in 0..4 {
            rules.push(rule(
                &format!("pad{i}"),
                vec![
                    pos(tri(V(0), pad, V(1))),
                    pos(tri(V(1), pad, V(2))),
                    pos(tri(V(2), pad, V(0))),
                ],
                vec![head(tri(V(0), pad, V(0)))],
            ));
        }
        (rels, rules)
    });
    let base: FxHashSet<Triple> = [
        [l0, first, ind(0)],
        [l0, rest, l2],
        [l2, first, ind(1)],
        [l2, rest, nil],
        [l0, copy, l1],
        [ind(5), uses, l1],
    ]
    .into_iter()
    .collect();
    let want = full(&v, &source, &base);
    // the copied cell holds both members, and a list reads its first
    assert!(want.contains(&(None, vec![ind(0), p2, ind(0)])), "{want:?}");
    for s in [None, Some(ind(0)), Some(ind(1))] {
        check(&v, &source, &base, &[tp(p2, s, None)], "subject");
        check(&v, &source, &base, &[rp(0, s, None)], "relation");
    }
}

/// The cost probe of §20.7: the facts a session derives for a chain's triple with its
/// subject or its object bound, over 40 disjoint paths, with the chain written through
/// the relation `chain(x, list, i, y)` (subject first, the order rule programs use), as
/// `chain(list, i, x, y)`, and as one rule of its length, as the profile's rules per
/// length write it. A demand binds the later columns of a relation (item 1102), so either
/// order derives the chain's six relation facts and its triple for either end, where a
/// demand on the first column alone derived 481 with the object bound.
#[test]
fn demand_cost_probe() {
    let v = Arc::new(TV::new());
    let vv = v.clone();
    let relation: Source = Arc::new(move |_: &Terms| {
        let (rels, mut rules) = chain_and_key_rules(&vv);
        rules.retain(|r| r.name.starts_with("chain"));
        (rels, rules)
    });
    let (p0, p1, p2) = (v.props[0], v.props[1], v.props[2]);
    let p = move |i: usize| if i.is_multiple_of(2) { p0 } else { p1 };
    // the same chain with the list first: chain(list, i, x, y)
    let list = v.inds[7];
    let list_first: Source = Arc::new(move |_: &Terms| {
        let mut rels = Relations::default();
        let chain = rels.declare("chain", 4, false).unwrap();
        let mut rules = vec![rule(
            "chain-0",
            vec![pos(tri(V(0), p(0), V(1)))],
            vec![head(rel(chain, &[C(list), C(n(1)), V(0), V(1)]))],
        )];
        for i in 1..6 {
            rules.push(rule(
                &format!("chain-{i}"),
                vec![
                    pos(rel(chain, &[C(list), C(n(i as i64)), V(0), V(1)])),
                    pos(tri(V(1), p(i), V(2))),
                ],
                vec![head(rel(chain, &[C(list), C(n(i as i64 + 1)), V(0), V(2)]))],
            ));
        }
        rules.push(rule(
            "chain-end",
            vec![pos(rel(chain, &[C(list), C(n(6)), V(0), V(1)]))],
            vec![head(tri(V(0), p2, V(1)))],
        ));
        (rels, rules)
    });
    let per_length: Source = Arc::new(move |_: &Terms| {
        let body = (0..6).map(|i| pos(tri(V(i), p(i), V(i + 1)))).collect();
        (
            Relations::default(),
            vec![rule("spo2-6", body, vec![head(tri(V(0), p2, V(6)))])],
        )
    });
    // the paths' nodes, as IRIs of the store
    let nodes: Vec<u64> = {
        let mut txn = v.store.write();
        let ids = (0..40 * 7)
            .map(|j| {
                txn.intern_key(&sparkles_core::id::iri_key(&format!("http://ex.org/n{j}")))
                    .unwrap()
                    .0
            })
            .collect();
        txn.commit().unwrap();
        ids
    };
    let node = |k: usize, i: usize| nodes[7 * k + i];
    let base: FxHashSet<Triple> = (0..40)
        .flat_map(|k| (0..6).map(move |i| [node(k, i), p(i), node(k, i + 1)]))
        .collect();
    for (what, source) in [
        ("subject first", &relation),
        ("list first", &list_first),
        ("per length", &per_length),
    ] {
        let want = full(&v, source, &base);
        assert!(want.contains(&(None, vec![node(0, 0), p2, node(0, 6)])));
        for (shape, pat) in [
            ("subject", tp(p2, Some(node(0, 0)), None)),
            ("object", tp(p2, None, Some(node(0, 6)))),
        ] {
            for linear in [true, false] {
                let got = session_facts(&v, source, &base, &[pat], linear);
                let derived = got.len() - base.len();
                eprintln!(
                    "probe {what} {shape}: {derived} derived facts (full run {})",
                    want.len() - base.len()
                );
                let most = if what == "per length" { 1 } else { 7 };
                assert!(
                    derived <= most,
                    "{what} {shape} linear {linear}: {derived} derived facts, more than {most}"
                );
            }
        }
    }
}

/// The list pipeline beneath a negation: the copy of a stored list and its reader give
/// `(x p3 x)` in the lower stage that completes `not (x p3 x)`, a stage that holds none of
/// the IR's features, and still reads the copied list when its cells arrive.
#[test]
fn a_lower_stage_replays_its_lists() {
    let v = Arc::new(TV::new());
    let ind = |i: usize| v.inds[i];
    let rdf = |l: &str| v.iri[&format!("{RDF}{l}")];
    let (first, rest, nil) = (rdf("first"), rdf("rest"), rdf("nil"));
    let (l0, l1, l2) = (v.list_nodes[0], v.list_nodes[1], v.list_nodes[2]);
    let (p1, p2, p3, copy, uses) = (v.props[1], v.props[2], v.props[3], v.props[0], v.props[4]);
    let source: Source = Arc::new(move |_: &Terms| {
        let rules = vec![
            rule(
                "copy",
                vec![pos(tri(V(0), copy, V(1))), bi(B::ListMember, &[V(0), V(2)])],
                vec![head(tri(V(1), first, V(2))), head(tri(V(1), rest, C(nil)))],
            ),
            rule(
                "use",
                vec![pos(tri(V(0), uses, V(1))), bi(B::ListMember, &[V(1), V(2)])],
                vec![head(tri(V(2), p3, V(2)))],
            ),
            rule(
                "q",
                vec![pos(tri(V(0), p1, V(1))), neg(tri(V(0), p3, V(0)))],
                vec![head(tri(V(0), p2, V(1)))],
            ),
        ];
        (Relations::default(), rules)
    });
    let base: FxHashSet<Triple> = [
        [l0, first, ind(0)],
        [l0, rest, l2],
        [l2, first, ind(1)],
        [l2, rest, nil],
        [l0, copy, l1],
        [ind(5), uses, l1],
        [ind(0), p1, ind(2)],
        [ind(3), p1, ind(2)],
    ]
    .into_iter()
    .collect();
    let want = full(&v, &source, &base);
    assert!(want.contains(&(None, vec![ind(0), p3, ind(0)])), "{want:?}");
    assert!(!want.contains(&(None, vec![ind(0), p2, ind(2)])));
    assert!(want.contains(&(None, vec![ind(3), p2, ind(2)])));
    for s in [None, Some(ind(0)), Some(ind(3))] {
        check(&v, &source, &base, &[tp(p2, s, None)], "subject");
    }
}

/// An equality table leaves relation facts out, since their tails are the session's own
/// terms.
#[test]
fn equality_tables_leave_relation_facts_out() {
    let v = Arc::new(TV::new());
    let vv = v.clone();
    let source: Source = Arc::new(move |_: &Terms| chain_and_key_rules(&vv));
    let p = |i: usize| v.props[i % 2];
    let ind = |i: usize| v.inds[i];
    let base: FxHashSet<Triple> = (0..6).map(|i| [ind(i), p(i), ind(i + 1)]).collect();
    let snap = set_default_graph(&v, &base);
    let qr = reasoner(&source);
    let mut s: Session = qr.test_session(request(&snap), true).unwrap();
    s.derive_ids(&[[Some(ind(0)), Some(v.props[2]), None]])
        .unwrap();
    assert!(s.graph().unwrap().facts().any(|f| is_key(f[1])));
    let facts = s.equality_facts_for_tests().unwrap();
    assert!(!facts.is_empty());
    assert!(facts.iter().all(|f| !is_key(f[1])), "{facts:?}");
}

/// A budget that admits the program but not its lowering refuses the session as a
/// memory failure, not as rules that cannot be evaluated.
#[test]
fn a_lowering_past_the_budget_is_a_memory_failure() {
    let v = Arc::new(TV::new());
    let vv = v.clone();
    let source: Source = Arc::new(move |_: &Terms| chain_and_key_rules(&vv));
    let s = source.clone();
    let ps: crate::query::ProgramSource = Arc::new(
        move |t: &Terms, _: &mut WorkingWarnings, _: &mut dyn FnMut() -> anyhow::Result<()>| {
            Ok(ProgramInfo::bare(build(&s, t), &t.budget()))
        },
    );
    let terms = Terms::new(v.store.snapshot());
    let small = crate::budget::Budget::new(Some(256));
    let e = Session::program_rules_for_tests(&ps, &terms, &small).unwrap_err();
    match &e {
        sparkles_core::Error::Component(c) => {
            assert_eq!(c.code, crate::query::BUDGET_CODE, "{e}")
        }
        e => panic!("{e}"),
    }
}

/// A session's rule program keeps its relation catalog charged while it lives: a long
/// relation name stays counted after the rules are lowered.
#[test]
fn the_relation_catalog_stays_charged() {
    let name = "r".repeat(1 << 20);
    let v = Arc::new(TV::new());
    let p0 = v.props[0];
    let source: crate::query::ProgramSource = Arc::new(
        move |t: &Terms, _: &mut WorkingWarnings, _: &mut dyn FnMut() -> anyhow::Result<()>| {
            let mut rels = Relations::default();
            let r = rels.declare(&name, 1, false).unwrap();
            let rules = vec![rule(
                "r",
                vec![pos(tri(V(0), p0, V(1)))],
                vec![head(rel(r, &[V(0)]))],
            )];
            let p = Program::new(rels, rules, &Vocab::of(t), &t.budget()).unwrap();
            Ok(ProgramInfo::bare(p, &t.budget()))
        },
    );
    let budget = crate::budget::Budget::new(None);
    let terms = Terms::new(v.store.snapshot());
    terms.set_budget(&budget).unwrap();
    let used = Session::program_rules_for_tests(&source, &terms, &budget).unwrap();
    assert!(used >= 1 << 20, "{used} bytes charged");
}

/// The list pipeline beside a negated rule that gives schema facts: the schema pass
/// completes that rule and specialization leaves it out, so the rules the query's program
/// is made from hold no IR feature, and the program still asks for the copied list's
/// cells and reads them when they arrive.
#[test]
fn replay_survives_specialization() {
    let v = Arc::new(TV::new());
    let ind = |i: usize| v.inds[i];
    let rdf = |l: &str| v.iri[&format!("{RDF}{l}")];
    let sub = v.iri["http://www.w3.org/2000/01/rdf-schema#subClassOf"];
    let (first, rest, nil) = (rdf("first"), rdf("rest"), rdf("nil"));
    let (l0, l1, l2) = (v.list_nodes[0], v.list_nodes[1], v.list_nodes[2]);
    let (seed, blocked, p2, copy, uses) =
        (v.props[1], v.props[3], v.props[2], v.props[0], v.props[4]);
    let (c0, c1) = (v.classes[0], v.classes[1]);
    let source: Source = Arc::new(move |_: &Terms| {
        let rules = vec![
            rule(
                "copy",
                vec![pos(tri(V(0), copy, V(1))), bi(B::ListMember, &[V(0), V(2)])],
                vec![head(tri(V(1), first, V(2))), head(tri(V(1), rest, C(nil)))],
            ),
            rule(
                "use",
                vec![pos(tri(V(0), uses, V(1))), bi(B::ListMember, &[V(1), V(2)])],
                vec![head(tri(V(2), p2, V(2)))],
            ),
            rule(
                "schema",
                vec![pos(tri(V(0), seed, V(1))), neg(tri(V(0), blocked, V(1)))],
                vec![head(tri(V(0), sub, V(1)))],
            ),
        ];
        (Relations::default(), rules)
    });
    let base: FxHashSet<Triple> = [
        [l0, first, ind(0)],
        [l0, rest, l2],
        [l2, first, ind(1)],
        [l2, rest, nil],
        [l0, copy, l1],
        [ind(5), uses, l1],
        [c0, seed, c1],
    ]
    .into_iter()
    .collect();
    let want = full(&v, &source, &base);
    assert!(want.contains(&(None, vec![ind(0), p2, ind(0)])), "{want:?}");
    assert!(want.contains(&(None, vec![c0, sub, c1])));
    // the query session, whose program is specialized to the schema
    use sparkles_core::sparql::reasoning::{Demand, DemandTerm, ReasoningSession};
    let snap = set_default_graph(&v, &base);
    let qr = reasoner(&source);
    let mut s: Session = qr.test_session(request(&snap), true).unwrap();
    let t = Terms::new(v.store.snapshot());
    let d = Demand {
        s: DemandTerm::Var,
        p: DemandTerm::Const(t.term(p2).unwrap()),
        o: DemandTerm::Var,
    };
    s.prepare(&[d], false).unwrap();
    let out = s.derive(vec![(0, Vec::new())]).unwrap();
    assert!(out.facts.contains(&[ind(0), p2, ind(0)]), "{:?}", out.facts);
    check(&v, &source, &base, &[tp(p2, None, None)], "pattern");
}

/// A negated triple's blocker over a large literal with escaped characters stays within
/// a memory budget that admits the rest of the answer.
#[test]
fn a_large_negated_triple_blocker_is_charged() {
    let v = Arc::new(TV::new());
    let ind = |i: usize| v.inds[i];
    let (p0, p1, p2) = (v.props[0], v.props[1], v.props[2]);
    let text = "\"\n\\".repeat(1 << 16);
    let lit = {
        let key = sparkles_core::id::term_key(&oxrdf::Term::Literal(
            oxrdf::Literal::new_simple_literal(text),
        ));
        let mut txn = v.store.write();
        let id = txn.intern_key(&key).unwrap().0;
        txn.commit().unwrap();
        id
    };
    let source: Source = Arc::new(move |_: &Terms| {
        let rules = vec![rule(
            "q",
            vec![pos(tri(V(0), p1, V(1))), neg(tri(V(0), p0, C(lit)))],
            vec![head(tri(V(0), p2, V(1)))],
        )];
        (Relations::default(), rules)
    });
    let base: FxHashSet<Triple> = [[ind(0), p0, lit], [ind(0), p1, ind(1)]]
        .into_iter()
        .collect();
    let snap = set_default_graph(&v, &base);
    let qr = reasoner(&source);
    let t = Terms::new(v.store.snapshot());
    let triple = [
        t.term(ind(0)).unwrap(),
        t.term(p2).unwrap(),
        t.term(ind(1)).unwrap(),
    ];
    let mut opts = crate::whynot::WhyNotOptions::default();
    // too little for the rendered call with its escapes, enough without it
    opts.explain.max_memory = Some(1 << 18);
    let input = crate::explain::DemandInput {
        reasoner: &qr,
        snap,
        readable: None,
    };
    match crate::whynot::why_not(&input, &triple, &opts) {
        Err(e) => assert!(format!("{e:#}").contains("memory"), "{e:#}"),
        Ok(crate::whynot::WhyNot::NotEntailed { rules, .. }) => {
            let call = &rules
                .iter()
                .find(|c| c.rule.name == "q")
                .unwrap()
                .blocked_by[0]
                .call;
            assert!(
                call.len() < 1 << 18,
                "{} bytes rendered under the budget",
                call.len()
            );
        }
        Ok(w) => panic!("{w:?}"),
    }
}

/// A negation of a relation beside a rule whose head has a variable predicate: the
/// relation reads no triple, so the program stratifies, and the demand transformation
/// agrees, since a relation takes no part in the edges of variable predicates.
#[test]
fn a_relation_beside_a_variable_predicate_stratifies_on_demand() {
    use crate::demand::{Key, KeyP, Pass, negation_on_a_cycle, transform};
    let v = TV::new();
    let (p1, p2) = (v.props[1], v.props[2]);
    let c = v.inds[0];
    let (rels, ids) = rels(&[1, 1]);
    let (r0, r) = (ids[0], ids[1]);
    let rules = vec![
        rule(
            "sym",
            vec![pos(IAtom::triple(V(0), V(1), V(2)))],
            vec![head(IAtom::triple(V(2), V(1), V(0)))],
        ),
        rule("seed", vec![], vec![head(rel(r0, &[C(c)]))]),
        rule(
            "r",
            vec![pos(rel(r0, &[V(0)]))],
            vec![head(rel(r, &[V(0)]))],
        ),
        rule(
            "s",
            vec![pos(tri(V(0), p1, V(1))), neg(rel(r, &[V(0)]))],
            vec![head(tri(V(0), p2, V(1)))],
        ),
    ];
    let t = Terms::new(v.store.snapshot());
    let p = Program::new(rels, rules, &Vocab::of(&t), &t.budget()).unwrap();
    assert!(p.strata.stratified.is_ok());
    let lowered = p.lower(&t.budget()).unwrap();
    let rules: Vec<engine::CRule> = lowered
        .strata
        .iter()
        .flatten()
        .map(engine::CRule::clone_shallow)
        .collect();
    assert!(!negation_on_a_cycle(&rules, &t));
    let est = |_: &engine::Atom, _: &[bool]| (1.0, 1.0);
    let root = Key::new(true, KeyP::Const(p2), false);
    transform(&rules, &t, &[root], &est, Pass::Plain, true, true).unwrap();
}

/// A relation beside a right-linear rule with a variable predicate,
/// `(y ?p z), (x q y) → (x ?p z)`: the rewriting of linear recursion for a demand on the
/// relation does not take that rule as one of the relation's, which would carry the
/// relation's facts back along `q`.
#[test]
fn linear_recursion_on_a_relation_skips_variable_predicate_heads() {
    let v = Arc::new(TV::new());
    let ind = |i: usize| v.inds[i];
    let q = v.props[1];
    let (a, b) = (ind(1), ind(2));
    let source: Source = Arc::new(move |_: &Terms| {
        let (rels, ids) = rels(&[2, 2]);
        let (s, r) = (ids[0], ids[1]);
        let rules = vec![
            rule("seed", vec![], vec![head(rel(s, &[C(a), C(b)]))]),
            rule(
                "r",
                vec![pos(rel(s, &[V(0), V(1)]))],
                vec![head(rel(r, &[V(0), V(1)]))],
            ),
            rule(
                "carry",
                vec![
                    pos(IAtom::triple(V(1), V(2), V(3))),
                    pos(tri(V(0), q, V(1))),
                ],
                vec![head(IAtom::triple(V(0), V(2), V(3)))],
            ),
        ];
        (rels, rules)
    });
    let base: FxHashSet<Triple> = [[ind(0), q, a]].into_iter().collect();
    let want = full(&v, &source, &base);
    assert!(want.contains(&(Some(1), vec![a, b])));
    assert!(!want.contains(&(Some(1), vec![ind(0), b])));
    for s in [Some(ind(0)), Some(a), None] {
        check(&v, &source, &base, &[rp(1, s, None)], "subject");
    }
}
