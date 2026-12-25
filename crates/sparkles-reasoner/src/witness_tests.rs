//! Brute-force oracle tests: the minimal supports of every fact, found by running the
//! rules over every subset of the explicit facts, against the witnesses a build and a
//! history of updates keep.

use super::*;
use crate::facts::Base;
use crate::graph::Graph;
use crate::incremental::tests::{
    OWL, RDF, RDFS, Rng, Vocab, compiled, full, limits, set_default_graph, with_relations,
};
use crate::incremental::{Fallback, update};
use crate::terms::Terms;

/// The number of random cases, `SPARKLES_WITNESS_CASES` for longer runs.
fn cases(default: u64) -> u64 {
    std::env::var("SPARKLES_WITNESS_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

fn seed0() -> u64 {
    std::env::var("SPARKLES_WITNESS_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1)
}

/// A random fact over three names of each kind, so that few facts interact.
fn small(v: &Vocab, r: &mut Rng, owl: bool) -> Triple {
    let rdf = |l| v.id(RDF, l);
    let rdfs = |l| v.id(RDFS, l);
    let o = |l| v.id(OWL, l);
    let (c, p, i) = (&v.classes[..3], &v.props[..3], &v.inds[..3]);
    match r.below(if owl { 14 } else { 8 }) {
        0 => [r.pick(c), rdfs("subClassOf"), r.pick(c)],
        1 => [r.pick(p), rdfs("subPropertyOf"), r.pick(p)],
        2 => [r.pick(p), rdfs("domain"), r.pick(c)],
        3 => [r.pick(p), rdfs("range"), r.pick(c)],
        4 => [r.pick(i), rdf("type"), r.pick(c)],
        5..=7 => [r.pick(i), r.pick(p), r.pick(i)],
        8 => [r.pick(i), o("sameAs"), r.pick(i)],
        9 => [r.pick(p), o("inverseOf"), r.pick(p)],
        10 => [
            r.pick(p),
            rdf("type"),
            r.pick(&[o("TransitiveProperty"), o("SymmetricProperty")]),
        ],
        11 => [r.pick(c), o("equivalentClass"), r.pick(c)],
        12 => [r.pick(p), o("equivalentProperty"), r.pick(p)],
        _ => [r.pick(i), r.pick(&p[..1]), r.pick(i)],
    }
}

/// A closure of `base` built with the closure operators.
fn full_operators(v: &Vocab, text: &str, base: &FxHashSet<Triple>) -> Closure {
    let snap = set_default_graph(v, base);
    let terms = Terms::new(snap.clone());
    let rules = compiled(text, &terms);
    let mut lim = limits();
    lim.closures = true;
    let b = Arc::new(Base::new(snap, &[Id::DEFAULT_GRAPH]).unwrap());
    let mut g = Graph::with_base(b.clone());
    with_relations(&mut g, &rules);
    if let Err(e) = engine::run(&mut g, &rules, &terms, &lim, None) {
        assert!(e.is::<crate::closure::Restart>(), "{e:#}");
        g = Graph::with_base(b);
        with_relations(&mut g, &rules);
        engine::run(&mut g, &rules, &terms, &limits(), None).unwrap();
    }
    Closure::new(g, terms).unwrap()
}

/// The minimal supports of every fact of the closure of `base`, by brute force.
struct Oracle {
    /// the explicit facts, by bit
    keys: FxHashMap<FactKey, u32>,
    /// per subset of the explicit facts: its closure, as text
    closures: Vec<FxHashSet<String>>,
    /// per fact, as text: the subsets that minimally derive it
    minimal: FxHashMap<String, Vec<u32>>,
}

fn text(terms: &Terms, t: &Triple) -> String {
    let s = |x: u64| terms.term(x).map_or(format!("?{x:x}"), |t| t.to_string());
    format!("{} {} {}", s(t[0]), s(t[1]), s(t[2]))
}

fn oracle(v: &Vocab, rule_text: &str, base: &[Triple]) -> Oracle {
    let terms = Terms::new(v.store.snapshot());
    let rules = compiled(rule_text, &terms);
    let n = base.len();
    assert!(n <= 12);
    let key = |x: u64| terms.key_of(x).unwrap();
    let keys = base
        .iter()
        .enumerate()
        .map(|(i, t)| {
            (
                FactKey::of_keys(&key(t[0]), &key(t[1]), &key(t[2]), None),
                i as u32,
            )
        })
        .collect();
    let mut closures = Vec::with_capacity(1 << n);
    for mask in 0u32..(1 << n) {
        let mut g = Graph::with_capacity(16);
        with_relations(&mut g, &rules);
        g.add_batch((0..n).filter(|i| mask & (1 << i) != 0).map(|i| base[i]));
        engine::run(&mut g, &rules, &terms, &limits(), None).unwrap();
        // relation facts have no witnesses (item 839)
        let set: FxHashSet<String> = (0..g.len())
            .filter(|&r| g.alive(r) && !crate::ir::lower::is_key(g.triple(r)[1]))
            .map(|r| text(&terms, &g.triple(r)))
            .collect();
        closures.push(set);
    }
    let mut masks: Vec<u32> = (0..(1u32 << n)).collect();
    masks.sort_by_key(|m| m.count_ones());
    let mut minimal: FxHashMap<String, Vec<u32>> = FxHashMap::default();
    for m in masks {
        for f in &closures[m as usize] {
            let e = minimal.entry(f.clone()).or_default();
            if !e.iter().any(|&x| x & !m == 0) {
                e.push(m);
            }
        }
    }
    Oracle {
        keys,
        closures,
        minimal,
    }
}

/// The facts of both tiers, by their text.
fn facts(c: &Closure) -> FxHashMap<String, Triple> {
    // relation facts have no witnesses (item 839)
    let mut out: FxHashMap<String, Triple> = c
        .live()
        .filter(|(t, _)| !crate::ir::lower::is_key(t[1]))
        .map(|(t, _)| (text(&c.terms, &t), t))
        .collect();
    c.graph
        .base()
        .unwrap()
        .for_each(None, None, None, |t| {
            out.insert(text(&c.terms, &t), t);
            true
        })
        .unwrap();
    out
}

fn mask(o: &Oracle, w: &Witness, what: &str) -> u32 {
    w.atoms()
        .iter()
        .map(|a| match a {
            Atom::Fact(k) => {
                1 << o.keys.get(k).unwrap_or_else(|| {
                    panic!("{what}: a witness names {k:?}, not an explicit fact")
                })
            }
            Atom::Absent(_) => panic!("{what}: a negative condition"),
        })
        .fold(0, |a, b| a | b)
}

/// The kept supports and the truncation of `t`.
fn kept(c: &Closure, w: &Witnesses, t: &Triple) -> Option<(Vec<Witness>, bool)> {
    match w.node(t) {
        Some(i) => {
            let n = &w.nodes[i as usize];
            Some((n.w.clone(), n.trunc))
        }
        None => {
            let a = w.report_of(c, t)?;
            Some((a.witnesses, a.truncated))
        }
    }
}

/// Check the two rules for every fact; returns the facts that are exact and those
/// that are truncated.
fn check(o: &Oracle, c: &Closure, w: &Witnesses, what: &str) -> (usize, usize) {
    let all = o.closures.last().unwrap();
    let have = facts(c);
    let names: FxHashSet<&String> = have.keys().collect();
    assert_eq!(
        names,
        all.iter().collect::<FxHashSet<_>>(),
        "{what}: the closure differs from the oracle's"
    );
    let (mut exact, mut truncated) = (0, 0);
    for (f, t) in &have {
        let (ws, trunc) = kept(c, w, t).unwrap_or_else(|| panic!("{what}: no witnesses for {f}"));
        assert!(
            ws.len() <= w.max,
            "{what}: {f} keeps {} witnesses",
            ws.len()
        );
        let masks: Vec<u32> = ws.iter().map(|x| mask(o, x, what)).collect();
        // rule 1: every kept support derives the fact
        for (x, m) in ws.iter().zip(&masks) {
            assert!(
                o.closures[*m as usize].contains(f),
                "{what}: {f} keeps {x:?}, which does not derive it"
            );
        }
        // the kept supports form an antichain
        for (a, x) in masks.iter().enumerate() {
            for (b, y) in masks.iter().enumerate() {
                assert!(
                    a == b || x & y != *x,
                    "{what}: {f} keeps a support and a superset"
                );
            }
        }
        if trunc {
            truncated += 1;
            continue;
        }
        // rule 2: a fact that is not truncated keeps exactly its minimal supports
        let mut want = o.minimal[f].clone();
        want.sort_unstable();
        let mut got = masks.clone();
        got.sort_unstable();
        assert_eq!(got, want, "{what}: {f} is exact with other supports");
        exact += 1;
    }
    (exact, truncated)
}

/// Facts that a fresh build of `c` keeps exactly are kept exactly, with the same
/// supports, by `w`.
fn converged(c: &mut Closure, rules: &[CRule], w: &Witnesses, what: &str) {
    let fresh = Witnesses::build(c, rules, w.max, &limits()).unwrap();
    for (f, t) in facts(c) {
        let (a, ta) = kept(c, &fresh, &t).unwrap();
        if ta {
            continue;
        }
        let (b, tb) = kept(c, w, &t).unwrap();
        assert!(
            !tb,
            "{what}: {f} is exact in a fresh build and truncated after the update"
        );
        assert_eq!(a, b, "{what}: {f}");
    }
}

fn base_of(v: &Vocab, r: &mut Rng, owl: bool, n: usize) -> FxHashSet<Triple> {
    let mut base = FxHashSet::default();
    while base.len() < n {
        base.insert(small(v, r, owl));
    }
    base
}

fn sorted(b: &FxHashSet<Triple>) -> Vec<Triple> {
    let mut v: Vec<Triple> = b.iter().copied().collect();
    v.sort_unstable();
    v
}

/// A build over random small ontologies, checked against the oracle.
fn builds(text_rules: &str, owl: bool, max: usize, operators: bool, cases: u64) -> (usize, usize) {
    let v = Vocab::new();
    let (mut exact, mut truncated) = (0, 0);
    for seed in seed0()..seed0() + cases {
        let mut r = Rng(seed * 7919 + max as u64);
        let n = 3 + r.below(6);
        let base = base_of(&v, &mut r, owl, n);
        let mut c = if operators {
            full_operators(&v, text_rules, &base)
        } else {
            full(&v, text_rules, &base)
        };
        let rules = compiled(text_rules, &c.terms);
        let w = Witnesses::build(&mut c, &rules, max, &limits()).unwrap();
        let o = oracle(&v, text_rules, &sorted(&base));
        let (e, t) = check(&o, &c, &w, &format!("seed {seed} max {max}"));
        exact += e;
        truncated += t;
    }
    (exact, truncated)
}

#[test]
fn rdfs_builds_match_the_oracle() {
    let (exact, _) = builds(crate::RDFS_RULES, false, 256, false, cases(12));
    assert!(exact > 0);
}

#[test]
fn rdfs_builds_without_truncation_are_exact() {
    // with a bound above every fact's minimal supports nothing is truncated
    let (_, truncated) = builds(crate::RDFS_SIMPLE_RULES, false, 256, false, cases(12));
    assert_eq!(truncated, 0);
}

#[test]
fn owl_rl_builds_match_the_oracle_with_closure_operators() {
    let (exact, _) = builds(crate::OWL_RL_RULES, true, 8, true, cases(8));
    assert!(exact > 0);
}

#[test]
fn truncated_builds_keep_real_witnesses() {
    for max in [1, 2] {
        let (_, truncated) = builds(crate::RDFS_RULES, false, max, false, cases(8));
        assert!(truncated > 0, "max {max}: nothing was truncated");
        builds(crate::OWL_RL_RULES, true, max, true, cases(4));
    }
}

/// Bring `c` and `w` to the explicit facts `base`, reached by `inserted` and
/// `removed`, as an incremental run does.
#[allow(clippy::too_many_arguments)]
fn step(
    v: &Vocab,
    text_rules: &str,
    max: usize,
    c: &mut Closure,
    w: &mut Witnesses,
    base: &FxHashSet<Triple>,
    inserted: &[Triple],
    removed: &[Triple],
) {
    let snap = set_default_graph(v, base);
    let moved = c.terms.rebase(snap.clone()).unwrap();
    c.remap(&moved).unwrap();
    w.remap(&moved);
    if let Some(mut l) = c.set_inputs(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap() {
        l.update(inserted, removed, crate::facts::rank);
        c.put_lookups(l);
    }
    let rules = compiled(text_rules, &c.terms);
    let mut prep = None;
    let res = {
        let mut hook = |cl: &mut Closure, bound: &Bound| -> anyhow::Result<()> {
            prep = Some(w.prepare(cl, &rules, &limits(), removed, &[], bound)?);
            Ok(())
        };
        update(c, &rules, &limits(), inserted, removed, Some(&mut hook))
    };
    match res {
        Ok(up) => {
            let added: Vec<Triple> = up.added(c).collect();
            let ok = w
                .update(
                    c,
                    &rules,
                    &limits(),
                    prep.take().expect("the hook ran"),
                    inserted,
                    removed,
                    &up.deleted,
                    &added,
                    &[],
                )
                .unwrap();
            if !ok {
                *w = Witnesses::build(c, &rules, max, &limits()).unwrap();
            }
        }
        Err(e) => {
            assert!(e.downcast_ref::<Fallback>().is_some(), "{e:#}");
            *c = full(v, text_rules, base);
            let rules = compiled(text_rules, &c.terms);
            *w = Witnesses::build(c, &rules, max, &limits()).unwrap();
        }
    }
}

/// Random insertions and deletions, each followed by an update of the closure and
/// its witnesses, checked against the oracle and against a fresh build.
fn history(text_rules: &str, owl: bool, max: usize, seed: u64, steps: usize) {
    let v = Vocab::new();
    let mut r = Rng(seed * 104_729 + max as u64);
    let n = 3 + r.below(5);
    let mut base = base_of(&v, &mut r, owl, n);
    let mut c = full(&v, text_rules, &base);
    let rules = compiled(text_rules, &c.terms);
    let mut w = Witnesses::build(&mut c, &rules, max, &limits()).unwrap();
    for k in 0..steps {
        let what = format!("seed {seed} max {max} step {k}");
        let (mut inserted, mut removed) = (Vec::new(), Vec::new());
        let current = sorted(&base);
        for _ in 0..r.below(3) {
            if current.is_empty() {
                break;
            }
            let t = r.pick(&current);
            if base.remove(&t) {
                removed.push(t);
            }
        }
        for _ in 0..r.below(3) {
            if base.len() >= 9 {
                break;
            }
            let t = small(&v, &mut r, owl);
            if base.insert(t) {
                inserted.push(t);
            }
        }
        step(
            &v, text_rules, max, &mut c, &mut w, &base, &inserted, &removed,
        );
        let o = oracle(&v, text_rules, &sorted(&base));
        check(&o, &c, &w, &what);
        let rules = compiled(text_rules, &c.terms);
        converged(&mut c, &rules, &w, &what);
        c.compact_if_needed(false).unwrap();
    }
}

#[test]
fn rdfs_histories_match_the_oracle() {
    for seed in seed0()..seed0() + cases(6) {
        for max in [8, 2, 1] {
            history(crate::RDFS_SIMPLE_RULES, false, max, seed, 6);
        }
    }
}

#[test]
fn full_rdfs_histories_match_the_oracle() {
    for seed in seed0()..seed0() + cases(3) {
        history(crate::RDFS_RULES, false, 8, seed, 5);
        history(crate::RDFS_RULES, false, 1, seed, 5);
    }
}

#[test]
fn owl_rl_histories_match_the_oracle() {
    for seed in seed0()..seed0() + cases(3) {
        history(crate::OWL_RL_RULES, true, 8, seed, 5);
        history(crate::OWL_RL_RULES, true, 2, seed, 5);
    }
}

/// The facts of `v` named by local name, for the hand-made cases.
fn ex(v: &Vocab, l: &str) -> u64 {
    v.id(crate::incremental::tests::EX, l)
}

/// Two derivations of one fact under a bound of 1: the fact is truncated, keeps the
/// smaller support, and is exact again once either support is removed, also when the
/// removed fact is only in the support it did not keep.
#[test]
fn a_truncated_fact_converges_after_a_deletion() {
    let v = Vocab::new();
    let sub = v.id(RDFS, "subClassOf");
    let ty = v.id(RDF, "type");
    let (c0, c1, c2) = (ex(&v, "C0"), ex(&v, "C1"), ex(&v, "C2"));
    let i0 = ex(&v, "i0");
    let rules_text = crate::RDFS_SIMPLE_RULES;
    for drop_kept in [false, true] {
        // i0 a C2 follows from i0 a C0 with C0 ⊑ C2, and from i0 a C1 with C1 ⊑ C2
        let facts = [[i0, ty, c0], [c0, sub, c2], [i0, ty, c1], [c1, sub, c2]];
        let mut base: FxHashSet<Triple> = facts.iter().copied().collect();
        let mut c = full(&v, rules_text, &base);
        let rules = compiled(rules_text, &c.terms);
        let mut w = Witnesses::build(&mut c, &rules, 1, &limits()).unwrap();
        let target = [i0, ty, c2];
        let (ws, trunc) = kept(&c, &w, &target).unwrap();
        assert!(trunc && ws.len() == 1);
        // remove a fact of the kept support, or of the one that was dropped
        let kept_keys: FxHashSet<FactKey> = ws[0]
            .atoms()
            .iter()
            .filter_map(|a| match a {
                Atom::Fact(k) => Some(*k),
                _ => None,
            })
            .collect();
        let gone = *facts
            .iter()
            .find(|t| {
                kept_keys.contains(&fact_key(&c, t, &c.terms.budget()).unwrap()) == drop_kept
                    && t[1] == sub
            })
            .unwrap();
        base.remove(&gone);
        let snap = set_default_graph(&v, &base);
        let moved = c.terms.rebase(snap.clone()).unwrap();
        c.remap(&moved).unwrap();
        w.remap(&moved);
        let _ = c.set_inputs(snap, &[Id::DEFAULT_GRAPH]).unwrap();
        let rules = compiled(rules_text, &c.terms);
        let mut prep = None;
        let up = {
            let mut hook = |cl: &mut Closure, bound: &Bound| -> anyhow::Result<()> {
                prep = Some(w.prepare(cl, &rules, &limits(), &[gone], &[], bound)?);
                Ok(())
            };
            update(&mut c, &rules, &limits(), &[], &[gone], Some(&mut hook)).unwrap()
        };
        let added: Vec<Triple> = up.added(&c).collect();
        assert!(
            w.update(
                &mut c,
                &rules,
                &limits(),
                prep.unwrap(),
                &[],
                &[gone],
                &up.deleted,
                &added,
                &[]
            )
            .unwrap()
        );
        let (ws, trunc) = kept(&c, &w, &target).unwrap();
        assert!(!trunc, "drop_kept {drop_kept}: still truncated");
        assert_eq!(ws.len(), 1);
        assert!(ws[0].atoms().iter().all(
            |a| matches!(a, Atom::Fact(k) if *k != fact_key(&c, &gone, &c.terms.budget()).unwrap())
        ));
    }
}

/// A transitive chain closed by the closure operator: each fact's witness is its path
/// with the property's declaration.
#[test]
fn closure_operator_facts_have_path_witnesses() {
    let v = Vocab::new();
    let ty = v.id(RDF, "type");
    let trans = v.id(OWL, "TransitiveProperty");
    let p = v.props[0];
    let i = &v.inds;
    let mut base: FxHashSet<Triple> = FxHashSet::default();
    base.insert([p, ty, trans]);
    for k in 0..4 {
        base.insert([i[k], p, i[k + 1]]);
    }
    let mut c = full_operators(&v, crate::OWL_RL_RULES, &base);
    let rules = compiled(crate::OWL_RL_RULES, &c.terms);
    let w = Witnesses::build(&mut c, &rules, 8, &limits()).unwrap();
    let (ws, trunc) = kept(&c, &w, &[i[0], p, i[4]]).unwrap();
    assert!(!trunc);
    let mut want: Vec<Atom> = (0..4)
        .map(|k| Atom::Fact(fact_key(&c, &[i[k], p, i[k + 1]], &c.terms.budget()).unwrap()))
        .chain([Atom::Fact(
            fact_key(&c, &[p, ty, trans], &c.terms.budget()).unwrap(),
        )])
        .collect();
    want.sort_unstable();
    assert_eq!(ws, vec![Witness::new(want)]);
    let o = oracle(&v, crate::OWL_RL_RULES, &sorted(&base));
    check(&o, &c, &w, "chain");
}

/// Regression: with a bound of 1, `p1 rdf:type rdf:Property` follows from
/// `i0 p1 i0` and from the asserted `p1 rdfs:subPropertyOf p1`, which it derives in
/// turn, so the two facts and `p1 rdf:type rdfs:Resource` form a cycle of truncated
/// facts. Removing the asserted fact, which kept the other support and not its own,
/// leaves one support each. The removed fact must be evaluated again with its
/// truncation reset, and the reset must reach the whole cycle.
#[test]
fn removing_a_truncated_fact_resets_its_cycle() {
    let v = Vocab::new();
    let spo = v.id(RDFS, "subPropertyOf");
    let (p1, i0) = (ex(&v, "p1"), ex(&v, "i0"));
    let text_rules = crate::RDFS_RULES;
    let gone = [p1, spo, p1];
    let mut base: FxHashSet<Triple> = [[i0, p1, i0], gone].into_iter().collect();
    let mut c = full(&v, text_rules, &base);
    let rules = compiled(text_rules, &c.terms);
    let mut w = Witnesses::build(&mut c, &rules, 1, &limits()).unwrap();
    let ty = v.id(RDF, "type");
    let prop = v.id(RDF, "Property");
    assert!(kept(&c, &w, &[p1, ty, prop]).unwrap().1);
    base.remove(&gone);
    step(&v, text_rules, 1, &mut c, &mut w, &base, &[], &[gone]);
    let o = oracle(&v, text_rules, &sorted(&base));
    check(&o, &c, &w, "after the removal");
    assert!(!kept(&c, &w, &[p1, ty, prop]).unwrap().1);
    let rules = compiled(text_rules, &c.terms);
    converged(&mut c, &rules, &w, "after the removal");
}

impl Witnesses {
    fn set(
        &mut self,
        i: u32,
        w: Vec<Witness>,
        local: bool,
        trunc: bool,
    ) -> Result<(), BudgetFailure> {
        let payload = Held::try_new_exact(self.held.budget(), witnesses_bytes(&w))?;
        self.set_charged(i, w, payload, local, trunc)
    }
}

fn singleton(n: u64) -> Witness {
    let k = FactKey::of_terms(
        &oxrdf::NamedNode::new_unchecked(format!("http://ex.org/s{n}")).into(),
        &oxrdf::NamedNode::new_unchecked("http://ex.org/p").into(),
        &oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked("http://ex.org/o")),
        None,
    );
    Witness::new(vec![Atom::Fact(k)])
}

/// Regression (review of item 416): at the largest bound, two premises of 256
/// incomparable supports each formed all 65,536 unions in one antichain before the
/// product was cut, billions of subset checks without a check for cancellation. The
/// working antichain and the unions per premise are bounded, and the cut says so.
#[test]
fn products_of_large_premises_are_bounded() {
    let mut a: Vec<Witness> = (0..256).map(singleton).collect();
    let mut b: Vec<Witness> = (256..512).map(singleton).collect();
    a.sort();
    b.sort();
    let cap = pool_cap(MAX_WITNESSES_LIMIT);
    let t0 = Instant::now();
    let budget = Budget::new(None);
    let mut tmp = Held::new(&budget);
    let (r, over) = product(&[&a, &b], cap, &|| false, &mut tmp).unwrap();
    assert!(over);
    assert!(r.len() <= cap, "{}", r.len());
    assert!(r.iter().all(|x| x.len() == 2));
    assert!(t0.elapsed().as_secs() < 20, "{:?}", t0.elapsed());
    // the result's heap stays charged
    assert_eq!(tmp.bytes(), witnesses_bytes(&r));
    assert!(budget.peak() >= witnesses_bytes(&r));
    drop(tmp);
    // a cancelled run stops inside the product
    let mut tmp = Held::new(&budget);
    let e = product(&[&a, &b], cap, &|| true, &mut tmp).unwrap_err();
    assert!(e.to_string().contains("cancelled"), "{e:#}");
    // small products are exact and unchanged
    let (r, over) = product(&[&a[..4], &b[..4]], cap, &|| false, &mut tmp).unwrap();
    assert!(!over);
    assert_eq!(r.len(), 16);
}

/// Regression (third review of item 416): the working antichains of a product were
/// not charged, so long supports could pass the limit unseen. A product that does not
/// fit stops with the memory error.
#[test]
fn products_are_charged_while_they_are_built() {
    let long = |from: u64| {
        let atoms: Vec<Atom> = (from..from + 50).map(|n| singleton(n).atoms()[0]).collect();
        Witness::new(atoms)
    };
    let mut a: Vec<Witness> = (0..16).map(|k| long(k * 100)).collect();
    let mut b: Vec<Witness> = (0..16).map(|k| long(10_000 + k * 100)).collect();
    a.sort();
    b.sort();
    let budget = Budget::new(Some(64 * 1024));
    let mut tmp = Held::new(&budget);
    let e = product(&[&a, &b], 256, &|| false, &mut tmp).unwrap_err();
    assert!(BudgetFailure::from_anyhow(&e).is_some(), "{e:#}");
    let budget = Budget::new(None);
    let mut tmp = Held::new(&budget);
    let (r, over) = product(&[&a, &b], 256, &|| false, &mut tmp).unwrap();
    assert!(!over);
    assert_eq!(r.len(), 256);
    assert!(
        budget.peak() >= 256 * 100 * size_of::<Atom>(),
        "{}",
        budget.peak()
    );
}

/// Regression (review of item 416): the witnesses were charged to the budget only
/// after a build or an update had allocated them. Each node and each change of kept
/// supports is now charged as it happens.
#[test]
fn witness_state_is_charged_as_it_grows() {
    let budget = Budget::new(None);
    let mut w = Witnesses::empty(8, &budget);
    let before = budget.used();
    let mut held = 0;
    for n in 0..1000u64 {
        let one = singleton(n);
        let Atom::Fact(k) = &one.atoms()[0] else {
            unreachable!()
        };
        let k = *k;
        let i = w.add_node([n, 1, 2], Some(k)).unwrap();
        let ws: Vec<Witness> = (0..8).map(|k| singleton(n * 8 + k)).collect();
        w.set(i, ws, false, false).unwrap();
        held = w.held.bytes();
        // regression (third review): the charge is the heap the final settlement
        // computes, so that refunds match it
        assert_eq!(held, w.heap_bytes());
    }
    assert!(
        held >= 1000 * (size_of::<Node>() + 8 * size_of::<Witness>()),
        "{held}"
    );
    assert!(budget.used() >= before + held, "{} {held}", budget.used());
    for n in 0..1000u64 {
        let i = w.node(&[n, 1, 2]).unwrap();
        w.remove_node(i).unwrap();
        assert_eq!(w.held.bytes(), w.heap_bytes());
    }
    w.compact_rev().unwrap();
    assert_eq!(w.held.bytes(), w.heap_bytes());
    assert!(w.held.bytes() < held / 2, "{}", w.held.bytes());
    assert_eq!(w.rev_entries, 0);
}

/// Regression (third review of item 416): bodies that repeat under other bindings
/// were charged and then dropped by the deduplication without a refund.
#[test]
fn repeated_instances_give_their_charge_back() {
    let v = Vocab::new();
    let (p1, i0) = (ex(&v, "p1"), ex(&v, "i0"));
    let e = crate::incremental::tests::EX;
    let text = format!("[r: (?s <{e}p0> ?a) (?s <{e}p0> ?b) -> (<{e}i0> <{e}p1> <{e}i0>)]");
    let p0 = ex(&v, "p0");
    let base: FxHashSet<Triple> = (0..4)
        .map(|b| [ex(&v, "i1"), p0, ex(&v, &format!("i{b}"))])
        .collect();
    let mut c = full(&v, &text, &base);
    let rules = compiled(&text, &c.terms);
    let plans = Plans::new(&mut c.graph, &rules).unwrap();
    let abort = AtomicBool::new(false);
    let l = limits();
    let cx = Cx::new(&c, &rules, &plans, &abort, &l).unwrap();
    let mut held = Held::new(&l.budget);
    let f = cx
        .instances([i0, p1, i0], &mut Memo::default(), &mut held)
        .unwrap();
    // 16 bindings, of which the 4 with a = b have one premise, and the 12 others
    // repeat 6 bodies of two premises
    assert_eq!(f.bodies.len(), 10);
    assert_eq!(held.bytes(), f.bytes());
    assert_eq!(
        held.bytes(),
        16 * size_of::<Box<[Triple]>>() + 16 * size_of::<Triple>()
    );
}

/// Regression (second review of item 416): a fact's instances were charged only
/// after the search had kept every body, so a fact with many large instances could
/// pass the limit by far before the run refused it. Each body is now charged before it
/// is kept, and the search stops at the first refusal.
#[test]
fn instances_are_charged_as_they_are_found() {
    let v = Vocab::new();
    let (p0, p1, i0) = (ex(&v, "p0"), ex(&v, "p1"), ex(&v, "i0"));
    let text = format!(
        "[r: (?s <{e}p0> ?o) -> (<{e}i0> <{e}p1> <{e}i0>)]",
        e = crate::incremental::tests::EX
    );
    let base: FxHashSet<Triple> = (0..8)
        .flat_map(|a| (0..8).map(move |b| (a, b)))
        .map(|(a, b)| [ex(&v, &format!("i{a}")), p0, ex(&v, &format!("i{b}"))])
        .collect();
    let mut c = full(&v, &text, &base);
    let rules = compiled(&text, &c.terms);
    let plans = Plans::new(&mut c.graph, &rules).unwrap();
    let abort = AtomicBool::new(false);
    let l = limits();
    let cx = Cx::new(&c, &rules, &plans, &abort, &l).unwrap();
    let head = [i0, p1, i0];
    let mut all = Held::new(&l.budget);
    let f = cx.instances(head, &mut Memo::default(), &mut all).unwrap();
    assert_eq!(f.bodies.len(), 64);
    let one = size_of::<Triple>() + size_of::<Box<[Triple]>>();
    assert_eq!(all.bytes(), 64 * one);
    let budget = Budget::new(Some(10 * one + one / 2));
    let mut held = Held::new(&budget);
    let Err(e) = cx.instances(head, &mut Memo::default(), &mut held) else {
        panic!("the search passed the limit");
    };
    assert!(BudgetFailure::from_anyhow(&e).is_some(), "{e:#}");
    assert!(held.bytes() <= 10 * one);
}

/// Regression (fifth review of item 416): the search before a deletion kept its sets,
/// queue and region without a charge. The prepared state now holds the charge of
/// every fact it reached until the update consumes it.
#[test]
fn the_search_before_a_deletion_is_charged() {
    let v = Vocab::new();
    let sub = v.id(RDFS, "subClassOf");
    let ty = v.id(RDF, "type");
    let cs: Vec<u64> = (0..6).map(|k| ex(&v, &format!("C{k}"))).collect();
    let mut base: FxHashSet<Triple> = cs.windows(2).map(|w| [w[0], sub, w[1]]).collect();
    for k in 0..8 {
        base.insert([ex(&v, &format!("i{k}")), ty, cs[0]]);
    }
    let text = crate::RDFS_RULES;
    let mut c = full(&v, text, &base);
    let rules = compiled(text, &c.terms);
    let mut w = Witnesses::build(&mut c, &rules, 8, &limits()).unwrap();
    let budget = Budget::new(None);
    let l = Limits {
        budget: budget.clone(),
        ..limits()
    };
    let gone = [cs[0], sub, cs[1]];
    let prep = w
        .prepare(
            &mut c,
            &rules,
            &l,
            &[gone],
            &[],
            &Bound::new(&budget, u64::MAX, usize::MAX),
        )
        .unwrap();
    assert!(!prep.region.is_empty());
    let reached = prep.held.as_ref().map_or(0, Held::bytes);
    assert_eq!(
        reached,
        table_bytes_for::<FactKey>(prep.dead.capacity())
            + (prep.region.capacity() + prep.rekeyed.capacity()) * size_of::<u32>()
    );
    assert!(budget.peak() > reached);
    assert!(budget.used() >= reached);
    drop(prep);
    assert_eq!(budget.used(), 0);
}

/// Regression (fifth review of item 416): compacting the reverse index built the new
/// index before charging it, beside the old one. Both are charged during the
/// compaction.
#[test]
fn compaction_charges_both_indexes() {
    let budget = Budget::new(None);
    let mut w = Witnesses::empty(8, &budget);
    for n in 0..1000u64 {
        let i = w.add_node([n, 1, 2], None).unwrap();
        let ws: Vec<Witness> = (0..4).map(|k| singleton(n * 4 + k)).collect();
        w.set(i, ws, false, false).unwrap();
    }
    // the supports change, so that the index holds stale entries
    for n in 0..1000u64 {
        let i = w.node(&[n, 1, 2]).unwrap();
        w.set(i, vec![singleton(10_000 + n)], false, false).unwrap();
    }
    // a fresh budget, whose peak is the charge from here on
    let budget = Budget::new(None);
    w.set_budget(&budget).unwrap();
    let before = budget.used();
    assert_eq!(budget.peak(), before);
    w.compact_rev().unwrap();
    assert!(w.rev_entries == 1000, "{}", w.rev_entries);
    // the lists' capacity is charged, not only their entries (sixth review)
    assert!(w.rev_cap >= 4 * 1000, "{}", w.rev_cap);
    assert!(budget.used() < before);
    assert!(
        budget.peak() >= before + 1000 * 4,
        "{} {before}",
        budget.peak()
    );
    assert_eq!(w.held.bytes(), w.heap_bytes());
}

/// Regression (eighth review of item 416): the search before a deletion collected
/// every moved or removed fact before its first charge. Each is charged as it is
/// collected, so a large batch under a small budget is refused at once.
#[test]
fn a_large_deletion_is_refused_as_it_is_collected() {
    let v = Vocab::new();
    let sub = v.id(RDFS, "subClassOf");
    let ty = v.id(RDF, "type");
    let mut base: FxHashSet<Triple> = FxHashSet::default();
    for k in 0..8 {
        for c in 0..6 {
            base.insert([ex(&v, &format!("i{k}")), ty, ex(&v, &format!("C{c}"))]);
        }
    }
    base.insert([ex(&v, "C0"), sub, ex(&v, "C1")]);
    let text = crate::RDFS_RULES;
    let mut c = full(&v, text, &base);
    let rules = compiled(text, &c.terms);
    let mut w = Witnesses::build(&mut c, &rules, 8, &limits()).unwrap();
    let removed: Vec<Triple> = base.iter().copied().collect();
    let one = size_of::<Triple>() + size_of::<FactKey>();
    let budget = Budget::new(Some(4 * one));
    let l = Limits {
        budget: budget.clone(),
        ..limits()
    };
    let Err(e) = w.prepare(
        &mut c,
        &rules,
        &l,
        &removed,
        &[],
        &Bound::new(&budget, u64::MAX, usize::MAX),
    ) else {
        panic!("the batch passed the limit");
    };
    assert!(BudgetFailure::from_anyhow(&e).is_some(), "{e:#}");
    assert!(budget.peak() <= 4 * one, "{}", budget.peak());
    assert_eq!(budget.used(), 0);
    // the collection stopped after the facts that fit: the others keep their keys
    let taken = removed
        .iter()
        .filter(|t| w.node(t).is_some_and(|i| w.nodes[i as usize].key.is_none()))
        .count();
    assert!(taken <= 4, "{taken} of {}", removed.len());
    // and so does a batch of facts that move to another graph's quad: each changed
    // key is charged before it is taken
    let mut w = Witnesses::build(&mut c, &rules, 8, &limits()).unwrap();
    let fake = |t: &Triple| FactKey::of_keys(&t[0].to_le_bytes(), b"moved", b"", None);
    for t in &removed {
        let i = w.node(t).unwrap();
        w.nodes[i as usize].key = Some(fake(t));
    }
    let budget = Budget::new(Some(4 * one));
    let l = Limits {
        budget: budget.clone(),
        ..limits()
    };
    let Err(e) = w.prepare(
        &mut c,
        &rules,
        &l,
        &[],
        &removed,
        &Bound::new(&budget, u64::MAX, usize::MAX),
    ) else {
        panic!("the batch passed the limit");
    };
    assert!(BudgetFailure::from_anyhow(&e).is_some(), "{e:#}");
    let rekeyed = removed
        .iter()
        .filter(|t| w.nodes[w.node(t).unwrap() as usize].key != Some(fake(t)))
        .count();
    assert!(rekeyed <= 4, "{rekeyed} of {}", removed.len());
    assert_eq!(budget.used(), 0);
}

#[test]
fn repeated_record_premises_are_admitted_before_deduplication() {
    let terms = Terms::new(sparkles_core::store::Store::in_memory(Default::default()).snapshot());
    let mut g = Graph::default();
    let premise = [1, 2, 3];
    let head = [1, 4, 3];
    let width = 4096;
    let rule = CRule {
        name: "wide".into(),
        nvars: 0,
        atoms: vec![
            engine::Atom {
                s: Slot::Const(1),
                p: Slot::Const(2),
                o: Slot::Const(3)
            };
            width
        ],
        builtins: vec![],
        head: vec![CHead::Triple(
            Slot::Const(1),
            Slot::Const(4),
            Slot::Const(3),
        )],
    };
    g.enable_records(std::iter::once(&rule)).unwrap();
    g.add_batch([premise, head]);
    g.record_instance(g.position(&head).unwrap(), 0, &[])
        .unwrap();
    let mut c = Closure::new(g, terms).unwrap();
    // Isolate the record seed from rule enumeration.
    let plans = Plans::new(&mut c.graph, &[]).unwrap();
    let abort = AtomicBool::new(false);
    let mut lim = limits();
    let scratch = width * size_of::<Triple>();
    lim.budget = Budget::new(Some(scratch - 1));
    let resolve = |c: &Closure, lim: &Limits| {
        let cx = Cx::new(c, &[], &plans, &abort, lim).unwrap();
        let mut held = Held::new(&lim.budget);
        let f = cx.instances(head, &mut Memo::default(), &mut held)?;
        assert_eq!(held.bytes(), f.bytes());
        Ok::<_, anyhow::Error>(f)
    };
    let (result, _, largest) = crate::alloc_probe::peak_and_largest_of(|| resolve(&c, &lim));
    assert!(result.err().unwrap().is::<crate::budget::MemoryExceeded>());
    assert!(largest < scratch);
    lim.budget = Budget::unlimited();
    assert_eq!(resolve(&c, &lim).unwrap().bodies[0].as_ref(), &[premise]);
    assert_eq!(lim.budget.used(), 0);
    c.graph.kill(&premise).unwrap();
    assert!(resolve(&c, &lim).unwrap().bodies.is_empty());
}

#[test]
fn long_rule_plans_cannot_cross_the_budget_while_being_built() {
    let v = Vocab::new();
    let body = (0..32)
        .map(|i| format!("(?x{i} <urn:p> ?x{})", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!("[chain: {body} -> (?x0 <urn:q> ?x32)]");
    let mut c = full(&v, &text, &FxHashSet::default());
    let rules = compiled(&text, &c.terms);
    let budget = Budget::new(None);
    let (plans, held) = Plans::charged(&mut c.graph, &rules, &budget, |_| false).unwrap();
    let limit = held.bytes() / 2;
    drop((plans, held));
    assert_eq!(budget.used(), 0);
    let small = Budget::new(Some(limit));
    assert!(Plans::charged(&mut c.graph, &rules, &small, |_| false).is_err());
    assert!(small.peak() > 0 && small.peak() <= limit);
    assert_eq!(small.used(), 0);
}

#[test]
fn node_spare_slots_and_both_allocations_are_admitted_before_growth() {
    let tight = Budget::new(Some(
        table_bytes_for::<(Triple, u32)>(3) + 4 * size_of::<Node>() - 1,
    ));
    let mut empty = Witnesses::empty(8, &tight);
    assert!(empty.add_node([0, 1, 2], None).is_err());
    assert_eq!(empty.heap_bytes(), 0);
    assert_eq!(tight.used(), 0);
    let mut w = Witnesses::empty(8, &Budget::unlimited());
    for n in 0..4 {
        w.add_node([n, 1, 2], None).unwrap();
        assert_eq!(
            w.held.bytes(),
            4 * size_of::<Node>() + w.index.allocation_size()
        );
    }
    let old = w.heap_bytes();
    let peak = old + 8 * size_of::<Node>();
    let tight = Budget::new(Some(peak - 1));
    w.set_budget(&tight).unwrap();
    assert!(w.add_node([4, 1, 2], None).is_err());
    assert_eq!((w.nodes.capacity(), w.index.len()), (4, 4));
    assert_eq!(tight.used(), old);
    let exact = Budget::new(Some(peak));
    w.set_budget(&exact).unwrap();
    assert_eq!(tight.used(), 0);
    w.add_node([4, 1, 2], None).unwrap();
    assert_eq!(exact.peak(), peak);
    assert_eq!(exact.used(), w.heap_bytes());
    drop(w);
    assert_eq!(exact.used(), 0);
}

#[test]
fn table_growth_charges_physical_buckets_even_after_deletions() {
    // A single probe sequence leaves tombstones when a full group is deleted.
    #[derive(PartialEq, Eq)]
    struct Key(u32);
    impl std::hash::Hash for Key {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            state.write_u32(0);
        }
    }
    let mut map = Table::<Key, u32>::default();
    let mut held = Held::new(&Budget::unlimited());
    for n in 0..28 {
        grow_map(&mut map, &mut held).unwrap();
        map.insert(Key(n), n);
        assert_eq!(held.bytes(), map.allocation_size());
    }
    let old = map.allocation_size();
    for n in 0..6 {
        map.remove(&Key(n));
    }
    assert_eq!(map.len(), map.capacity());
    assert_eq!(map.allocation_size(), old);
    let new = table_bytes_for::<(Key, u32)>(56);
    let tight = Budget::new(Some(old + new - 1));
    held = Held::try_new_exact(&tight, old).unwrap();
    assert!(grow_map(&mut map, &mut held).is_err());
    assert_eq!(map.allocation_size(), old);
    assert_eq!(tight.used(), old);
    let exact = Budget::new(Some(old + new));
    held = Held::try_new_exact(&exact, old).unwrap();
    grow_map(&mut map, &mut held).unwrap();
    assert_eq!(exact.peak(), old + new);
    map.clear();
    assert_eq!(exact.used(), map.allocation_size());
    assert_eq!(exact.used(), new);
    drop(map);
    drop(held);
    assert_eq!(exact.used(), 0);
}

#[test]
fn support_spare_slots_survive_truncation_and_are_released_on_retraction() {
    let budget = Budget::new(Some(8192));
    let mut w = Witnesses::empty(1, &budget);
    let i = w.add_node([0, 1, 2], None).unwrap();
    let mut payload = Held::new(&budget);
    let mut supports = Vec::new();
    for n in 0..5 {
        payload.try_grow(size_of::<Atom>()).unwrap();
        insert_min(&mut supports, singleton(n), &mut payload).unwrap();
    }
    truncate(&mut supports, 1, &mut payload);
    let bytes = 8 * size_of::<Witness>() + size_of::<Atom>();
    assert_eq!(payload.bytes(), bytes);
    w.set_charged(i, supports, payload, true, true).unwrap();
    assert_eq!(w.nodes[i as usize].bytes(), size_of::<Node>() + bytes);
    let before = budget.used();
    assert_eq!(before, w.heap_bytes());
    w.remove_node(i).unwrap();
    assert_eq!(
        budget.used(),
        before - bytes + w.free.capacity() * size_of::<u32>()
    );
    assert_eq!(budget.used(), w.heap_bytes());
    assert_eq!(w.add_node([1, 1, 2], None).unwrap(), i);
    assert_eq!(budget.used(), w.heap_bytes());
    drop(w);
    assert_eq!(budget.used(), 0);
}

#[test]
fn refused_support_and_rollback_copy_release_their_charges() {
    let mut w = Witnesses::empty(8, &Budget::unlimited());
    let i = w.add_node([1, 2, 3], None).unwrap();
    let Atom::Fact(key) = singleton(1).atoms()[0] else {
        unreachable!()
    };
    let base = w.heap_bytes();
    let limit = base
        + size_of::<Witness>()
        + size_of::<Atom>()
        + size_of::<FactKey>()
        + table_bytes_for::<(FactKey, Vec<u32>)>(3)
        + 4 * size_of::<u32>()
        - 1;
    let tight = Budget::new(Some(limit));
    w.set_budget(&tight).unwrap();
    assert!(w.set_base_support(i, key, false, false).is_err());
    assert!(w.nodes[i as usize].w.is_empty() && w.rev.is_empty());
    assert_eq!(tight.used(), base);
    let budget = Budget::new(Some(8192));
    w.set_budget(&budget).unwrap();
    w.set_base_support(i, key, false, false).unwrap();
    let copy = w.try_clone_with_budget(&budget).unwrap();
    let bytes = copy.heap_bytes();
    assert!(bytes < w.heap_bytes());
    assert_eq!(budget.used(), w.heap_bytes() + bytes);
    drop(copy);
    let too_small = Budget::new(Some(bytes - 1));
    assert!(w.try_clone_with_budget(&too_small).is_err());
    assert_eq!(too_small.used(), 0);
    assert_eq!(budget.used(), w.heap_bytes());
    drop(w);
    assert_eq!(budget.used(), 0);
}

#[test]
fn refused_product_keeps_the_callers_credit_and_allocates_no_spare_slots() {
    let p = [singleton(1), singleton(2), singleton(3)];
    let budget = Budget::new(Some(1 + 4 * size_of::<Witness>() - 1));
    let mut tmp = Held::try_new_exact(&budget, 1).unwrap();
    let error = product(&[&p], 8, &|| false, &mut tmp).unwrap_err();
    assert!(BudgetFailure::from_anyhow(&error).is_some());
    assert_eq!(tmp.bytes(), 1);
    assert_eq!(budget.used(), 1);
    assert_eq!(budget.peak(), 1 + size_of::<Witness>());
}

#[test]
fn retained_witness_bytes_match_the_allocator_through_growth_and_removal() {
    use crate::alloc_probe::{live_bytes, peak_of};
    let budget = Budget::new(Some(2 << 20));
    let keys: Vec<_> = (0..256)
        .map(|n| match singleton(n).atoms()[0] {
            Atom::Fact(k) => k,
            _ => unreachable!(),
        })
        .collect();
    let mut w = Witnesses::empty(8, &budget);
    let _ = rayon::current_num_threads();
    let start = live_bytes();
    let ((), peak) = peak_of(|| {
        for (n, &key) in keys.iter().enumerate() {
            let i = w.add_node([n as u64, 1, 2], Some(key)).unwrap();
            w.set_base_support(i, key, false, false).unwrap();
            assert_eq!(live_bytes() - start, w.held.bytes() as isize);
        }
        for i in 0..keys.len() as u32 {
            w.remove_node(i).unwrap();
            assert_eq!(live_bytes() - start, w.held.bytes() as isize);
        }
        w.remap(&[(1, 2)].into_iter().collect());
        assert_eq!(live_bytes() - start, w.held.bytes() as isize);
    });
    assert!(peak <= budget.peak());
    drop(w);
    assert_eq!(live_bytes(), start);
    assert_eq!(budget.used(), 0);
}

#[test]
fn large_literal_fact_key_is_refused_before_copying_and_releases_scratch() {
    large_literal_fact_key(false);
}

#[test]
fn compressed_large_literal_fact_key_admits_reconstruction_before_allocating() {
    large_literal_fact_key(true);
}

fn large_literal_fact_key(compact: bool) {
    use crate::alloc_probe::peak_and_largest_of;
    use sparkles_core::id::term_key;
    let v = Vocab::new();
    let literal = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal("x".repeat(256 << 10)));
    let object = term_key(&literal);
    let mut txn = v.store.write();
    let o = txn.intern_key(&object).unwrap();
    let t = [v.inds[0], v.props[0], o.0];
    txn.insert([Id(t[0]), Id(t[1]), o, Id::DEFAULT_GRAPH])
        .unwrap();
    txn.commit().unwrap();
    let c = full(&v, crate::RDFS_RULES, &[t].into_iter().collect());
    let (c, t) = if compact {
        let keys = t.map(|i| c.terms.key_of(i).unwrap());
        drop(c);
        v.store.compact().unwrap();
        let snap = v.store.snapshot();
        let ids = keys.map(|k| snap.lookup_key(&k).unwrap().0);
        assert_eq!(Id(ids[2]).tag(), sparkles_core::id::Tag::Vocab);
        let base = Base::new(snap.clone(), &[Id::DEFAULT_GRAPH]).unwrap();
        (
            Closure::new(Graph::with_base(Arc::new(base)), Terms::new(snap)).unwrap(),
            ids,
        )
    } else {
        assert_eq!(Id(t[2]).tag(), sparkles_core::id::Tag::Delta);
        (c, t)
    };
    let tight = Budget::new(Some(8192));
    let other = Held::try_new_exact(&tight, 4096).unwrap();
    let (err, _, largest) = peak_and_largest_of(|| fact_key(&c, &t, &tight).unwrap_err());
    assert!(BudgetFailure::from_anyhow(&err).is_some(), "{err:#}");
    assert!(
        largest < object.len(),
        "allocated {largest} bytes before refusal"
    );
    assert_eq!(tight.used(), other.bytes());
    drop(other);
    assert_eq!(tight.used(), 0);

    let enough = Budget::new(Some(2 << 20));
    let key = fact_key(&c, &t, &enough).unwrap();
    assert_eq!(
        key,
        FactKey::of_keys(
            &c.terms.key_of(t[0]).unwrap(),
            &c.terms.key_of(t[1]).unwrap(),
            &object,
            None
        )
    );
    assert!(enough.peak() >= object.len());
    assert_eq!(enough.used(), 0);
}

#[test]
fn reentrant_parent_and_full_retained_budget_do_not_hide_an_unindexed_assertion() {
    use crate::{Cache, Extras, Incremental, Profile, ReasonOptions, materialize_incremental};
    use oxrdf::{Literal, NamedNode, Quad};
    use sparkles_budget::{MemoryDomain, ParentRefused, Scope};
    use sparkles_core::store::Store;
    use std::sync::atomic::AtomicUsize;

    let store = Store::in_memory(Default::default());
    let subject = NamedNode::new("urn:subject").unwrap();
    let t = oxrdf::Triple::new(
        subject.clone(),
        NamedNode::new("urn:unused").unwrap(),
        Literal::new_simple_literal("x".repeat(256 << 10)),
    );
    let mut txn = store.write();
    let q = txn
        .encode_quad(
            &Quad::new(
                subject,
                t.predicate.clone(),
                t.object.clone(),
                oxrdf::GraphName::DefaultGraph,
            ),
            &mut Default::default(),
        )
        .unwrap();
    txn.insert(q).unwrap();
    txn.commit().unwrap();
    assert_eq!(q[2].tag(), sparkles_core::id::Tag::Delta);

    let full = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let cache = Arc::new_cyclic(|weak: &std::sync::Weak<Cache>| {
        let weak = weak.clone();
        let full = full.clone();
        let calls = calls.clone();
        let parent = MemoryDomain::new().parent(
            move |requested| {
                if full.load(Ordering::SeqCst) {
                    let cache = weak.upgrade().unwrap();
                    // Fail immediately on a regression instead of hanging the suite.
                    assert!(!cache.is_locked(), "reservation under the cache mutex");
                    assert!(cache.kept().is_some());
                    calls.fetch_add(1, Ordering::SeqCst);
                    return Err(ParentRefused::Limit {
                        limit: 0,
                        requested,
                        scope: Scope::Retained,
                    });
                }
                Ok(())
            },
            |_| {},
        );
        Cache::default().with_retained_parent(Some(parent))
    });
    materialize_incremental(
        &store,
        &Profile::Rules("[r: (?s <urn:p> ?o) -> (?s <urn:q> ?o)]".into()),
        &Extras::default(),
        Incremental {
            since: None,
            cache: Some(&cache),
        },
        &ReasonOptions {
            witnesses: Some(8),
            ..Default::default()
        },
    )
    .unwrap();
    let (_, commit) = cache.kept().unwrap();
    full.store(true, Ordering::SeqCst);
    let got = cache
        .witnesses(&t)
        .unwrap()
        .expect("the asserted fact is present");
    assert_eq!(got.commit, commit);
    let key = FactKey::of_terms(
        &t.subject.clone().into(),
        &t.predicate.clone().into(),
        &t.object,
        None,
    );
    assert_eq!(
        got.annotation.witnesses,
        [Witness::new(vec![Atom::Fact(key)])]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // A metered copy of this same delta key still goes through admission.
    // Its parent re-enters the cache and refuses the copy.
    let terms = Terms::new(store.snapshot());
    let budget = Budget::with_parent(None, cache.retained_parent());
    let mut scratch = Held::new(&budget);
    let err = witness_key(&terms, q[2].0, &mut scratch).unwrap_err();
    assert!(BudgetFailure::from_anyhow(&err).is_some());
    assert!(calls.load(Ordering::SeqCst) > 0);
    assert_eq!(budget.used(), 0);
    assert_eq!(cache.witnesses(&t).unwrap().unwrap(), got);
}
