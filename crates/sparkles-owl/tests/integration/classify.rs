//! Tests of the OWL 2 EL classifier (spec F24): worked examples, a comparison with a
//! naive completion procedure on random ontologies, incremental runs against full ones,
//! and the limits of a run.

use proptest::prelude::*;
use sparkles_owl::classify::{
    Changes, Classification, Classifier, Consistency, Error, Gap, Limits, Saturation,
};
use sparkles_owl::model::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether a concept is unsatisfiable, and its subsumers, in the naive completion.
type Subsumers = (bool, BTreeSet<usize>);

fn c(s: &str) -> Class {
    Class::new(format!("http://ex.org/{s}"))
}
fn ce(s: &str) -> ClassExpression {
    c(s).into()
}
fn p(s: &str) -> ObjectProperty {
    ObjectProperty::new(format!("http://ex.org/{s}"))
}
fn sub(a: impl Into<ClassExpression>, b: impl Into<ClassExpression>) -> Axiom {
    Axiom::sub_class_of(a, b)
}
fn some(r: &str, f: impl Into<ClassExpression>) -> ClassExpression {
    ClassExpression::some(p(r), f)
}
fn and(cs: impl IntoIterator<Item = ClassExpression>) -> ClassExpression {
    ClassExpression::and(cs)
}
fn ax(k: AxiomKind) -> Axiom {
    Axiom::new(k)
}
fn ope(s: &str) -> ObjectPropertyExpression {
    p(s).into()
}

fn run(axioms: &[Axiom]) -> sparkles_owl::classify::Classification {
    Classifier::of(axioms).classify(&Limits::default()).unwrap()
}

#[test]
fn told_hierarchy_and_equivalence() {
    let out = run(&[
        sub(c("A"), c("B")),
        sub(c("B"), c("C")),
        Axiom::equivalent_classes([ce("C"), ce("D")]),
    ]);
    let t = &out.taxonomy;
    assert!(out.consistent);
    assert!(t.is_subclass(&c("A"), &c("C")));
    assert!(t.is_subclass(&c("A"), &c("D")));
    assert_eq!(t.equivalents(&c("C")), &[c("C"), c("D")]);
    let parents: Vec<&Class> = t
        .parents(&c("A"))
        .iter()
        .map(|&n| &t.node(n).classes[0])
        .collect();
    assert_eq!(parents, vec![&c("B")]);
    assert_eq!(t.parents(&c("C")), &[0]);
    assert_eq!(t.unsatisfiable().count(), 0);
}

#[test]
fn definitions_by_existentials_and_intersections() {
    // Nucleus ⊑ ∃partOf.Cell, CellPart ≡ ∃partOf.Cell, Organelle ≡ CellPart ⊓ Structure
    let out = run(&[
        sub(c("Nucleus"), some("partOf", c("Cell"))),
        sub(c("Nucleus"), c("Structure")),
        Axiom::equivalent_classes([ce("CellPart"), some("partOf", c("Cell"))]),
        Axiom::equivalent_classes([ce("Organelle"), and([ce("CellPart"), ce("Structure")])]),
    ]);
    let t = &out.taxonomy;
    assert!(t.is_subclass(&c("Nucleus"), &c("CellPart")));
    assert!(t.is_subclass(&c("Nucleus"), &c("Organelle")));
    let parents: Vec<&Class> = t
        .parents(&c("Nucleus"))
        .iter()
        .map(|&n| &t.node(n).classes[0])
        .collect();
    assert_eq!(parents, vec![&c("Organelle")]);
}

#[test]
fn role_hierarchy_chains_and_transitivity() {
    let out = run(&[
        ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Expression(ope("hasPart")),
            ope("hasComponent"),
        )),
        ax(AxiomKind::TransitiveObjectProperty(ope("partOf"))),
        ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![ope("locatedIn"), ope("partOf")]),
            ope("locatedIn"),
        )),
        sub(c("A"), some("hasPart", c("B"))),
        Axiom::equivalent_classes([ce("HasComp"), some("hasComponent", c("B"))]),
        sub(c("X"), some("partOf", c("Y"))),
        sub(c("Y"), some("partOf", c("Z"))),
        Axiom::equivalent_classes([ce("PartOfZ"), some("partOf", c("Z"))]),
        sub(c("L"), some("locatedIn", c("X"))),
        Axiom::equivalent_classes([ce("InZ"), some("locatedIn", c("Z"))]),
    ]);
    let t = &out.taxonomy;
    assert!(t.is_subclass(&c("A"), &c("HasComp")));
    assert!(t.is_subclass(&c("X"), &c("PartOfZ")));
    assert!(t.is_subclass(&c("L"), &c("InZ")));
    assert!(!t.is_subclass(&c("Y"), &c("InZ")));
}

#[test]
fn domains_ranges_and_reflexivity() {
    let out = run(&[
        ax(AxiomKind::ObjectPropertyDomain(
            ope("teaches"),
            ce("Teacher"),
        )),
        ax(AxiomKind::ObjectPropertyRange(ope("teaches"), ce("Course"))),
        sub(
            c("Prof"),
            some("teaches", ClassExpression::Class(Class::thing())),
        ),
        Axiom::equivalent_classes([ce("TeachesCourse"), some("teaches", c("Course"))]),
        ax(AxiomKind::ReflexiveObjectProperty(ope("knows"))),
        Axiom::equivalent_classes([ce("KnowsPerson"), some("knows", c("Person"))]),
        sub(c("Student"), c("Person")),
    ]);
    let t = &out.taxonomy;
    assert!(t.is_subclass(&c("Prof"), &c("Teacher")));
    assert!(t.is_subclass(&c("Prof"), &c("TeachesCourse")));
    assert!(t.is_subclass(&c("Student"), &c("KnowsPerson")));
    assert!(t.is_subclass(&c("Person"), &c("KnowsPerson")));
}

#[test]
fn disjointness_and_unsatisfiable_classes() {
    let out = run(&[
        Axiom::disjoint_classes([ce("A"), ce("B"), ce("C")]),
        sub(c("AB"), c("A")),
        sub(c("AB"), c("B")),
        sub(c("D"), some("r", c("AB"))),
        sub(c("E"), c("A")),
    ]);
    let t = &out.taxonomy;
    let unsat: Vec<&Class> = t.unsatisfiable().collect();
    assert_eq!(unsat, vec![&c("AB"), &c("D")]);
    assert!(t.is_subclass(&c("D"), &c("E")));
    assert!(!t.is_unsatisfiable(&c("E")));
    assert!(out.consistent);
    let axioms = t.axioms();
    assert!(axioms.contains(&Axiom::equivalent_classes([
        ClassExpression::Class(Class::nothing()),
        ce("AB"),
        ce("D")
    ])));
}

#[test]
fn inconsistency_from_assertions() {
    let a = NamedIndividual::new("http://ex.org/a");
    let out = run(&[
        Axiom::disjoint_classes([ce("A"), ce("B")]),
        Axiom::class_assertion(ce("A"), Individual::Named(a.clone())),
        Axiom::class_assertion(ce("B"), Individual::Named(a)),
        sub(c("C"), c("A")),
    ]);
    assert!(!out.consistent);
    assert!(out.taxonomy.is_unsatisfiable(&c("C")));
}

#[test]
fn equivalent_to_thing() {
    let thing = ClassExpression::Class(Class::thing());
    let out = run(&[sub(thing, c("Any")), sub(c("A"), c("B"))]);
    let t = &out.taxonomy;
    assert_eq!(t.top().classes, vec![Class::thing(), c("Any")]);
    assert!(t.is_subclass(&c("B"), &c("Any")));
}

#[test]
fn has_self_loops() {
    let self_r = ClassExpression::ObjectHasSelf(ope("r"));
    let out = run(&[
        sub(c("A"), self_r.clone()),
        sub(c("A"), c("B")),
        Axiom::equivalent_classes([ce("RB"), some("r", c("B"))]),
        ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Expression(ope("r")),
            ope("s"),
        )),
        Axiom::equivalent_classes([ce("SelfS"), ClassExpression::ObjectHasSelf(ope("s"))]),
    ]);
    let t = &out.taxonomy;
    assert!(t.is_subclass(&c("A"), &c("RB")));
    assert!(t.is_subclass(&c("A"), &c("SelfS")));
}

#[test]
fn axioms_outside_el_are_reported() {
    let mut k = Classifier::of(&[
        sub(c("A"), ClassExpression::or([ce("B"), ce("C")])),
        sub(c("A"), c("D")),
        sub(
            c("E"),
            ClassExpression::ObjectHasValue(ope("r"), Individual::named("http://ex.org/i")),
        ),
        ax(AxiomKind::InverseObjectProperties(ope("r"), ope("s"))),
    ]);
    let out = k
        .classify(&Limits {
            dl_work: Some(1),
            bounds: false,
            ..Limits::default()
        })
        .unwrap();
    assert!(out.stats.dl_rooted_over);
    assert!(out.taxonomy.is_subclass(&c("A"), &c("D")));
    // classes of axioms left out are still in the taxonomy
    assert!(out.taxonomy.node_of(&c("B")).is_some());
    // the Horn rules take the inverse properties beside the individual (item 692), and
    // the union needs case analysis
    let ex = k.excluded();
    assert_eq!(ex.len(), 1, "{ex:#?}");
    let outside: Vec<&Excl> = ex
        .iter()
        .filter(|e| matches!(e.gap, Gap::Outside { .. }))
        .collect();
    assert_eq!(outside.len(), 1);
    assert!(out.taxonomy.is_subclass(&c("E"), &c("E")));
}

type Excl = sparkles_owl::classify::Excluded;

/// When the rooted attempt finishes, it takes the union and the axioms about individuals.
#[test]
fn a_rooted_run_takes_the_axioms_outside_el_beside_an_individual() {
    let mut k = Classifier::of(&[
        sub(c("A"), ClassExpression::or([ce("B"), ce("C")])),
        sub(c("A"), c("D")),
        sub(
            c("E"),
            ClassExpression::ObjectHasValue(ope("r"), Individual::named("http://ex.org/i")),
        ),
        ax(AxiomKind::InverseObjectProperties(ope("r"), ope("s"))),
    ]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.complete);
    assert!(out.taxonomy.is_subclass(&c("A"), &c("D")));
    assert!(out.taxonomy.node_of(&c("B")).is_some());
    assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
    assert_eq!(out.stats.tier, sparkles_owl::classify::Tier::Disjunctive);
    assert!(!out.stats.dl_rooted_over);
}

#[test]
fn chains_against_the_range_restriction_are_left_out() {
    let axioms = [
        ax(AxiomKind::ObjectPropertyRange(ope("s"), ce("R"))),
        ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![ope("a"), ope("b")]),
            ope("s"),
        )),
        sub(c("A"), some("a", some("b", ce("X")))),
        ax(AxiomKind::EquivalentClasses(
            [ce("D"), some("s", and([ce("X"), ce("R")]))].into(),
        )),
    ];
    // with an individual the Horn rules take the chain too (item 692), and under the
    // ELK mode the chain against the range stays out
    let mut k = Classifier::of(axioms.iter().chain(&[is_a("E", "i")]));
    let out = k.classify(&Limits::default()).unwrap();
    assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
    assert!(out.taxonomy.is_subclass(&c("A"), &c("D")));
    let mut k = Classifier::of(axioms.iter().chain(&[is_a("E", "i")]));
    let out = k
        .classify(&Limits {
            el_only: true,
            ..Limits::default()
        })
        .unwrap();
    let ex = k.excluded();
    assert_eq!(ex.len(), 1);
    assert!(matches!(&ex[0].gap, Gap::Outside { rule, .. } if rule.contains("2.2.6")));
    assert!(!out.taxonomy.is_subclass(&c("A"), &c("D")));
    // without one, the Horn rules take the chain, and the range holds along it
    let mut k = Classifier::of(&axioms);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
    assert!(out.taxonomy.is_subclass(&c("A"), &c("D")));
}

#[test]
fn limits_stop_a_run_and_the_next_run_starts_again() {
    let mut axioms = Vec::new();
    for i in 0..300 {
        axioms.push(sub(
            c(&format!("A{i}")),
            some("r", c(&format!("A{}", i + 1))),
        ));
        axioms.push(sub(c(&format!("A{i}")), c(&format!("B{}", i % 7))));
    }
    axioms.push(ax(AxiomKind::TransitiveObjectProperty(ope("r"))));
    for i in 0..50 {
        axioms.push(Axiom::equivalent_classes([
            ce(&format!("E{i}")),
            some("r", c(&format!("A{}", i * 5))),
        ]));
    }
    let mut k = Classifier::of(&axioms);
    let past = Limits {
        deadline: Some(std::time::Instant::now()),
        ..Limits::default()
    };
    assert_eq!(k.classify(&past).unwrap_err(), Error::Timeout);
    let tiny = Limits {
        max_memory: Some(10_000),
        ..Limits::default()
    };
    assert!(matches!(
        k.classify(&tiny).unwrap_err(),
        Error::Memory { .. }
    ));
    let flag = Arc::new(AtomicBool::new(true));
    let f = flag.clone();
    let cancel = Limits {
        cancelled: Some(Arc::new(move || f.load(Ordering::Relaxed))),
        ..Limits::default()
    };
    assert_eq!(k.classify(&cancel).unwrap_err(), Error::Cancelled);
    flag.store(false, Ordering::Relaxed);
    let out = k.classify(&cancel).unwrap();
    assert!(!out.stats.incremental);
    let full = Classifier::of(&axioms)
        .classify(&Limits::default())
        .unwrap();
    assert_eq!(out.taxonomy, full.taxonomy);
    assert!(out.taxonomy.is_subclass(&c("A0"), &c("E30")));
}

#[test]
fn incremental_runs_reuse_contexts() {
    let mut axioms = Vec::new();
    for i in 0..200 {
        axioms.push(sub(c(&format!("A{i}")), c(&format!("A{}", i + 1))));
        axioms.push(sub(c(&format!("X{i}")), c(&format!("Y{i}"))));
    }
    let mut k = Classifier::of(&axioms);
    k.classify(&Limits::default()).unwrap();
    let extra = sub(c("X5"), c("A199"));
    k.add([&extra]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.stats.incremental);
    assert!(out.stats.cleared < 10, "{:?}", out.stats);
    assert!(out.taxonomy.is_subclass(&c("X5"), &c("A200")));
    k.remove([&extra]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(!out.taxonomy.is_subclass(&c("X5"), &c("A200")));
    assert_eq!(
        out.taxonomy,
        Classifier::of(&axioms)
            .classify(&Limits::default())
            .unwrap()
            .taxonomy
    );
}

/// Edits `k`, holding `held`, and checks that the run kept contexts and answers as a
/// fresh classifier does.
fn edit_agrees(
    k: &mut Classifier,
    held: &mut Vec<Axiom>,
    add: &[Axiom],
    remove: &[Axiom],
) -> sparkles_owl::classify::Classification {
    held.retain(|a| !remove.contains(a));
    held.extend(add.iter().cloned());
    k.remove(remove);
    k.add(add);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.stats.incremental, "{:?}", out.stats);
    let full = Classifier::of(held.iter())
        .classify(&Limits::default())
        .unwrap();
    assert_eq!(out.consistent, full.consistent);
    assert_eq!(out.taxonomy, full.taxonomy);
    out
}

/// The invalidation's lists of parts, of the walk and of the cleared contexts grow with
/// the edit and count against the budget before they grow: removing `owl:Thing ⊑ C2000 ⊓
/// … ⊓ C2031` beside 1,024 classes clears every context, and a limit or a pool one byte
/// below the run's reported peak refuses the kept run (roadmap item 1256). The kept run
/// then starts again in full under the same limits (roadmap item 1263), so the call either
/// fails with a memory error, after which a run with the ordinary limits gives the fresh
/// taxonomy, or returns a run that is not incremental and equals the fresh one. In a debug
/// build the invalidation also checks that its lists hold no more than it admitted.
#[test]
fn the_invalidation_admits_its_scratch_before_it_grows() {
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut held: Vec<AxiomKind> = (0..1024)
        .map(|n| Axiom::declaration(Entity::Class(c(&format!("C{n}")))).kind)
        .collect();
    let gone = sub(
        Class::thing(),
        and((2000..2032).map(|n| ce(&format!("C{n}")))),
    )
    .kind;
    held.push(gone.clone());
    let all: Vec<&AxiomKind> = held.iter().collect();
    let rest: Vec<&AxiomKind> = held[..held.len() - 1].iter().collect();
    let removed = [&gone];
    let change = || Changes {
        added: &[],
        removed: &removed,
    };
    let mut sat = Saturation::new();
    sat.saturate(&all, None, &limits).unwrap();
    let out = sat.saturate(&rest, Some(change()), &limits).unwrap();
    assert!(
        out.stats.incremental && out.stats.cleared > 1024,
        "{:?}",
        out.stats
    );
    let peak = out.stats.peak_memory;
    let fresh = Saturation::new().classify(&rest, None, &limits).unwrap();
    for pool in [false, true] {
        for cap in [peak - 1, peak] {
            let mut sat = Saturation::new();
            sat.saturate(&all, None, &limits).unwrap();
            let total = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let t = total.clone();
            let bounded = Limits {
                max_memory: (!pool).then_some(cap),
                charge: pool.then(|| {
                    Arc::new(move |n: usize| {
                        let was = t.load(Ordering::SeqCst);
                        was + n <= cap && {
                            t.fetch_add(n, Ordering::SeqCst);
                            true
                        }
                    }) as Arc<dyn Fn(usize) -> bool + Send + Sync>
                }),
                ..limits.clone()
            };
            let result = sat.saturate(&rest, Some(change()), &bounded);
            if cap < peak {
                match result {
                    Err(Error::Memory { .. }) => {
                        let retry = sat.classify(&rest, Some(change()), &limits).unwrap();
                        assert_eq!(retry.taxonomy, fresh.taxonomy);
                        assert_eq!(retry.consistent, fresh.consistent);
                    }
                    Ok(out) => {
                        assert!(!out.stats.incremental, "pool {pool}: {:?}", out.stats);
                        assert_eq!(out.consistent, fresh.consistent);
                        // The run built no taxonomy, so read the saturated state's
                        // taxonomy through a kept run with nothing changed.
                        let none = Changes {
                            added: &[],
                            removed: &[],
                        };
                        let kept = sat.classify(&rest, Some(none), &limits).unwrap();
                        assert_eq!(kept.taxonomy, fresh.taxonomy);
                        assert_eq!(kept.consistent, fresh.consistent);
                    }
                    Err(e) => panic!("pool {pool}: {e:?}"),
                }
            } else {
                assert!(result.is_ok(), "pool {pool} at the peak: {result:?}");
            }
        }
    }
}

/// The disjointness sets are numbered by their place among the run's sets, so removing
/// one moves the numbers of those after it. A kept context that holds a member of a moved
/// set must know it by its new number: here `a` keeps `B1` from set 1, which becomes set
/// 0, and then takes `C1` from `b`, whose set takes number 1. By the old number the two
/// would clash and make the ontology inconsistent (roadmap item 1256).
#[test]
fn a_kept_context_follows_the_new_numbers_of_the_disjointness_sets() {
    let limits = Limits::default();
    let disjoint = |a: &str, b: &str| Axiom::disjoint_classes([ce(a), ce(b)]).kind;
    let gone = disjoint("A1", "A2");
    let mut held: Vec<AxiomKind> = vec![
        gone.clone(),
        disjoint("B1", "B2"),
        disjoint("C1", "C2"),
        is_a("B1", "a").kind,
        is_a("E", "b").kind,
        sub(c("E"), c("C1")).kind,
        sub(and([ce("E"), ce("H")]), one("a")).kind,
    ];
    // the run numbers the sets in the order of the axioms it is given
    let mut sat = Saturation::new();
    let all: Vec<&AxiomKind> = held.iter().collect();
    assert!(sat.classify(&all, None, &limits).unwrap().consistent);
    let fresh = |held: &[AxiomKind]| {
        let all: Vec<&AxiomKind> = held.iter().collect();
        Saturation::new().classify(&all, None, &limits).unwrap()
    };
    held.remove(0);
    let all: Vec<&AxiomKind> = held.iter().collect();
    let changes = Changes {
        added: &[],
        removed: &[&gone],
    };
    let out = sat.classify(&all, Some(changes), &limits).unwrap();
    assert!(out.stats.incremental, "{:?}", out.stats);
    assert!(out.consistent);
    let added = sub(c("E"), c("H")).kind;
    held.push(added.clone());
    let all: Vec<&AxiomKind> = held.iter().collect();
    let changes = Changes {
        added: &[&added],
        removed: &[],
    };
    let out = sat.classify(&all, Some(changes), &limits).unwrap();
    assert!(out.stats.incremental, "{:?}", out.stats);
    let full = fresh(&held);
    assert!(full.consistent);
    assert_eq!(out.consistent, full.consistent);
    assert_eq!(out.taxonomy, full.taxonomy);
    assert!(out.taxonomy.is_subclass(&c("E"), &c("B1")));
}

/// A kept context keeps the negative existential restrictions whose filler it holds,
/// which reach a context that an edit links to it: `B` holds `B2`, so a new link from
/// `C` to `B` gives `C` the restriction `∃r.B2` and with it `G`.
#[test]
fn a_kept_filler_gives_its_restrictions_to_a_new_predecessor() {
    let mut held = vec![
        sub(some("r", c("B2")), c("G")),
        sub(c("B"), c("B2")),
        sub(c("C"), c("D")),
    ];
    let mut k = Classifier::of(&held);
    k.classify(&Limits::default()).unwrap();
    let out = edit_agrees(&mut k, &mut held, &[sub(c("C"), some("r", c("B")))], &[]);
    assert!(out.taxonomy.is_subclass(&c("C"), &c("G")));
    assert_eq!(out.stats.cleared, 0, "{:?}", out.stats);
}

/// An edit that adds or removes a negative existential restriction clears the
/// predecessors of the contexts that hold its filler.
#[test]
fn a_new_restriction_on_the_left_reaches_the_predecessors_of_its_filler() {
    let mut held = vec![sub(c("A"), some("r", c("B"))), sub(c("X"), c("Y"))];
    let mut k = Classifier::of(&held);
    k.classify(&Limits::default()).unwrap();
    let left = sub(some("r", c("B")), c("G"));
    let out = edit_agrees(&mut k, &mut held, std::slice::from_ref(&left), &[]);
    assert!(out.taxonomy.is_subclass(&c("A"), &c("G")));
    let out = edit_agrees(&mut k, &mut held, &[], &[left]);
    assert!(!out.taxonomy.is_subclass(&c("A"), &c("G")));
}

fn nested(depth: usize, filler: &str) -> ClassExpression {
    let mut e = ce(filler);
    for _ in 0..depth {
        e = some("r", e);
    }
    e
}

#[test]
fn an_expression_nested_too_deeply_leaves_its_axiom_out() {
    // a stand-in for the deep fillers would make the two left sides one expression
    let mut k = Classifier::of(&[sub(c("A"), nested(300, "C")), sub(nested(300, "D"), c("B"))]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(!out.taxonomy.is_subclass(&c("A"), &c("B")));
    let partial = k
        .excluded()
        .iter()
        .filter(|e| matches!(e.gap, Gap::Partial("class expressions nested too deeply")))
        .count();
    assert_eq!(partial, 2);
}

fn dp(s: &str) -> DataProperty {
    DataProperty::new(format!("http://ex.org/{s}"))
}

#[test]
fn a_change_to_a_data_domain_updates_incrementally() {
    let has = ClassExpression::DataHasValue(dp("p"), Literal::simple("x"));
    let mut k = Classifier::of(&[sub(c("A"), has), sub(c("K"), ce("L"))]);
    k.classify(&Limits::default()).unwrap();
    let domain = ax(AxiomKind::DataPropertyDomain(dp("p"), ce("D")));
    k.add([&domain]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.stats.incremental);
    assert!(out.taxonomy.is_subclass(&c("A"), &c("D")));
    assert!(out.taxonomy.is_subclass(&c("K"), &c("L")));
}

#[test]
fn a_change_to_a_data_range_runs_everything_again() {
    let has = ClassExpression::DataHasValue(dp("p"), Literal::simple("x"));
    let mut k = Classifier::of(&[sub(c("A"), has)]);
    k.classify(&Limits::default()).unwrap();
    let range = ax(AxiomKind::DataPropertyRange(
        dp("p"),
        DataRange::Datatype(Datatype::new("http://www.w3.org/2001/XMLSchema#integer")),
    ));
    k.add([&range]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(!out.stats.incremental);
    assert!(out.taxonomy.is_unsatisfiable(&c("A")));
}

#[test]
fn assertions_on_properties_with_ranges_are_complete() {
    let i = |s: &str| Individual::named(format!("http://ex.org/{s}"));
    let mut k = Classifier::of(&[
        ax(AxiomKind::ObjectPropertyRange(ope("r"), ce("C"))),
        ax(AxiomKind::ObjectPropertyRange(ope("s"), ce("D"))),
        ax(AxiomKind::DisjointClasses(
            [ce("C"), ce("D")].into_iter().collect(),
        )),
        ax(AxiomKind::ObjectPropertyAssertion(ope("r"), i("a"), i("b"))),
        ax(AxiomKind::ObjectPropertyAssertion(ope("s"), i("d"), i("b"))),
    ]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(!out.consistent);
    assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
}

// The four tests below are the ontologies of the agreement record of roadmap item 604
// where a property's range meets an individual. HermiT, Konclude and Whelk agree on
// them, and ELK 0.6.0 misses the first three, as the classifier did before item 587
// added the rules for individuals.

fn ind(s: &str) -> Individual {
    Individual::named(format!("http://ex.org/{s}"))
}

/// The axioms the classifier reports as used in part, by the reason it gives.
fn partial_reasons(k: &Classifier) -> BTreeMap<&'static str, usize> {
    let mut out = BTreeMap::new();
    for e in k.excluded() {
        if let Gap::Partial(why) = e.gap {
            *out.entry(why).or_insert(0) += 1;
        }
    }
    out
}

#[test]
fn a_range_on_an_asserted_property_reaches_the_individual() {
    // range(r) = C and r(a, b) put b in C, so Y ⊑ ∃s.{b} ⊑ ∃s.C ≡ X
    let mut k = Classifier::of(&[
        ax(AxiomKind::ObjectPropertyRange(ope("r"), ce("C"))),
        ax(AxiomKind::ObjectPropertyAssertion(
            ope("r"),
            ind("a"),
            ind("b"),
        )),
        Axiom::equivalent_classes([ce("X"), some("s", c("C"))]),
        sub(c("Y"), ClassExpression::ObjectHasValue(ope("s"), ind("b"))),
    ]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.consistent);
    assert!(out.taxonomy.is_subclass(&c("Y"), &c("X")));
    assert!(partial_reasons(&k).is_empty());
}

#[test]
fn an_asserted_successor_under_a_range_is_the_individual_itself() {
    // r(a, b) under range(r) = C links a to b's own context, which holds C, and makes
    // no context for {b} ⊓ C, so the run has the contexts of the one that asserts C(b)
    let rest = [
        ax(AxiomKind::ObjectPropertyAssertion(
            ope("r"),
            ind("a"),
            ind("b"),
        )),
        Axiom::equivalent_classes([ce("X"), some("s", c("C"))]),
        sub(c("Y"), ClassExpression::ObjectHasValue(ope("s"), ind("b"))),
    ];
    let mut ranged = vec![ax(AxiomKind::ObjectPropertyRange(ope("r"), ce("C")))];
    ranged.extend(rest.iter().cloned());
    let mut asserted = vec![ax(AxiomKind::ClassAssertion(ce("C"), ind("b")))];
    asserted.extend(rest.iter().cloned());
    let (a, b) = (run(&ranged), run(&asserted));
    assert!(a.taxonomy.is_subclass(&c("Y"), &c("X")));
    assert!(b.taxonomy.is_subclass(&c("Y"), &c("X")));
    assert_eq!(a.stats.contexts, b.stats.contexts);
}

#[test]
fn a_restriction_to_an_individual_under_a_class_puts_it_in_the_range_only_with_an_instance() {
    // A ⊑ ∃r.{b} with range(r) = C says nothing of b while A may be empty, so Y ⊑ ∃s.{b}
    // is not under X ≡ ∃s.C, and A itself is under ∃r.C ≡ W
    let class = [
        ax(AxiomKind::ObjectPropertyRange(ope("r"), ce("C"))),
        sub(c("A"), ClassExpression::ObjectHasValue(ope("r"), ind("b"))),
        Axiom::equivalent_classes([ce("X"), some("s", c("C"))]),
        Axiom::equivalent_classes([ce("W"), some("r", c("C"))]),
        sub(c("Y"), ClassExpression::ObjectHasValue(ope("s"), ind("b"))),
    ];
    let out = run(&class);
    assert!(out.consistent);
    assert!(!out.taxonomy.is_subclass(&c("Y"), &c("X")));
    assert!(out.taxonomy.is_subclass(&c("A"), &c("W")));
    // the assertion r(a, b) beside it puts b in C, and the class keeps its link
    let mut both = class.to_vec();
    both.push(ax(AxiomKind::ObjectPropertyAssertion(
        ope("r"),
        ind("a"),
        ind("b"),
    )));
    let out = run(&both);
    assert!(out.consistent);
    assert!(out.taxonomy.is_subclass(&c("Y"), &c("X")));
    assert!(out.taxonomy.is_subclass(&c("A"), &c("W")));
    // an empty range makes the assertion inconsistent, and the class alone only empty
    let empty = |with: bool| {
        let mut v = vec![
            ax(AxiomKind::ObjectPropertyRange(ope("r"), ce("C"))),
            sub(c("C"), Class::nothing()),
            sub(c("A"), ClassExpression::ObjectHasValue(ope("r"), ind("b"))),
        ];
        if with {
            v.push(ax(AxiomKind::ObjectPropertyAssertion(
                ope("r"),
                ind("a"),
                ind("b"),
            )));
        }
        run(&v)
    };
    let out = empty(false);
    assert!(out.consistent);
    assert!(out.taxonomy.is_unsatisfiable(&c("A")));
    assert!(!empty(true).consistent);
}

#[test]
fn a_range_reached_through_has_value_reaches_the_individual() {
    // Z(a) and Z ⊑ ∃r.{b} give r(a, b), so b is in range(r) = C and Y ⊑ ∃s.{b} ⊑ X
    let mut k = Classifier::of(&[
        ax(AxiomKind::ObjectPropertyRange(ope("r"), ce("C"))),
        sub(c("Z"), ClassExpression::ObjectHasValue(ope("r"), ind("b"))),
        ax(AxiomKind::ClassAssertion(ce("Z"), ind("a"))),
        Axiom::equivalent_classes([ce("X"), some("s", c("C"))]),
        sub(
            c("Y"),
            some(
                "s",
                ClassExpression::ObjectOneOf([ind("b")].into_iter().collect()),
            ),
        ),
    ]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.consistent);
    assert!(out.taxonomy.is_subclass(&c("Y"), &c("X")));
    assert!(!out.taxonomy.is_subclass(&c("Z"), &c("X")));
    assert!(partial_reasons(&k).is_empty());
}

#[test]
fn two_disjoint_ranges_on_one_individual_are_inconsistent() {
    // r(a, b) and q(d, b) put b in C and in D, which are disjoint
    let mut k = Classifier::of(&[
        ax(AxiomKind::ObjectPropertyRange(ope("r"), ce("C"))),
        ax(AxiomKind::ObjectPropertyRange(ope("q"), ce("D"))),
        ax(AxiomKind::DisjointClasses(
            [ce("C"), ce("D")].into_iter().collect(),
        )),
        ax(AxiomKind::ObjectPropertyAssertion(
            ope("r"),
            ind("a"),
            ind("b"),
        )),
        ax(AxiomKind::ObjectPropertyAssertion(
            ope("q"),
            ind("d"),
            ind("b"),
        )),
    ]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(!out.consistent);
    assert!(partial_reasons(&k).is_empty());
}

#[test]
fn one_range_that_clashes_with_an_assertion_is_inconsistent() {
    // r(a, b) puts b in C, and D(b) with C and D disjoint makes the ontology inconsistent
    let mut k = Classifier::of(&[
        ax(AxiomKind::ObjectPropertyRange(ope("r"), ce("C"))),
        ax(AxiomKind::DisjointClasses(
            [ce("C"), ce("D")].into_iter().collect(),
        )),
        ax(AxiomKind::ClassAssertion(ce("D"), ind("b"))),
        ax(AxiomKind::ObjectPropertyAssertion(
            ope("r"),
            ind("a"),
            ind("b"),
        )),
    ]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(!out.consistent);
    assert!(partial_reasons(&k).is_empty());
}

#[test]
fn the_top_and_bottom_properties() {
    let top = ObjectPropertyExpression::from(ObjectProperty::top());
    let bottom = ObjectPropertyExpression::from(ObjectProperty::bottom());
    // every element is a top-successor of every element, so a domain of the top
    // property holds everywhere
    let mut k = Classifier::of(&[
        ax(AxiomKind::ObjectPropertyDomain(top.clone(), ce("C"))),
        sub(c("A"), c("B")),
    ]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.taxonomy.is_subclass(&c("A"), &c("C")));
    assert!(!out.taxonomy.is_subclass(&c("C"), &c("A")));
    assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
    // a reflexive bottom property relates every element to itself, which it cannot
    let out = run(&[ax(AxiomKind::ReflexiveObjectProperty(bottom.clone()))]);
    assert!(!out.consistent);
    // a subproperty of the bottom property relates nothing
    let out = run(&[
        ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Expression(ope("r")),
            bottom,
        )),
        sub(c("A"), some("r", c("B"))),
    ]);
    assert!(out.taxonomy.is_unsatisfiable(&c("A")));
    // once B has an instance, every element has a top-successor in B
    let out = run(&[
        ax(AxiomKind::ClassAssertion(ce("B"), ind("b"))),
        Axiom::equivalent_classes([
            ce("X"),
            ClassExpression::some(ObjectProperty::top(), c("B")),
        ]),
        sub(c("A"), c("D")),
    ]);
    assert!(out.taxonomy.is_subclass(&c("A"), &c("X")));
    // every property is under the top property, so saying so is used in full
    let mut k = Classifier::of(&[
        ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Expression(ope("r")),
            top.clone(),
        )),
        sub(c("A"), some("r", c("B"))),
    ]);
    k.classify(&Limits::default()).unwrap();
    assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
    // a chain through the top property is used in part
    let mut k = Classifier::of(&[ax(AxiomKind::SubObjectPropertyOf(
        SubObjectPropertyExpression::Chain(vec![top, ope("r")]),
        ope("s"),
    ))]);
    k.classify(&Limits::default()).unwrap();
    assert_eq!(
        partial_reasons(&k).get("property chains through the top object property"),
        Some(&1)
    );
}

// Individuals: what a context that stands for an individual takes from it and gives it.

fn one(s: &str) -> ClassExpression {
    ClassExpression::ObjectOneOf([ind(s)].into_iter().collect())
}
fn value(r: &str, s: &str) -> ClassExpression {
    ClassExpression::ObjectHasValue(ope(r), ind(s))
}
fn assert_(r: &str, a: &str, b: &str) -> Axiom {
    ax(AxiomKind::ObjectPropertyAssertion(ope(r), ind(a), ind(b)))
}
fn is_a(c: &str, i: &str) -> Axiom {
    ax(AxiomKind::ClassAssertion(ce(c), ind(i)))
}
fn range(r: &str, c: &str) -> Axiom {
    ax(AxiomKind::ObjectPropertyRange(ope(r), ce(c)))
}

#[test]
fn a_class_of_one_individual_takes_what_the_individual_has() {
    let out = run(&[sub(c("C"), one("a")), is_a("B", "a")]);
    assert!(out.taxonomy.is_subclass(&c("C"), &c("B")));
    assert!(!out.taxonomy.is_subclass(&c("B"), &c("C")));
}

#[test]
fn what_holds_where_a_class_has_an_instance_stays_in_its_world() {
    // Y ⊑ ∃r.{b} with range(r) = C puts b in C only where Y has an instance: Z, below Y,
    // reaches X, and W, which only links to b, does not
    let out = run(&[
        sub(c("Y"), value("r", "b")),
        range("r", "C"),
        Axiom::equivalent_classes([ce("X"), some("s", c("C"))]),
        sub(c("W"), value("s", "b")),
        sub(c("Z"), and([ce("Y"), value("s", "b")])),
    ]);
    let t = &out.taxonomy;
    assert!(t.is_subclass(&c("Z"), &c("X")));
    assert!(!t.is_subclass(&c("W"), &c("X")));
    assert!(!t.is_subclass(&c("Y"), &c("X")));
}

#[test]
fn a_world_follows_an_individual_back_to_the_class() {
    // where C has an instance it is a, which is then in B, so c is in ∃r.B ⊑ E and C in
    // ∃s.E ⊑ F; G, which reaches c alone, is not in F
    let out = run(&[
        sub(c("C"), one("a")),
        sub(c("C"), c("B")),
        assert_("r", "c", "a"),
        sub(some("r", c("B")), c("E")),
        sub(c("C"), value("s", "c")),
        sub(some("s", c("E")), c("F")),
        sub(c("G"), value("s", "c")),
    ]);
    let t = &out.taxonomy;
    assert!(t.is_subclass(&c("C"), &c("F")));
    assert!(!t.is_subclass(&c("G"), &c("F")));
}

#[test]
fn same_and_different_individuals() {
    let out = run(&[
        ax(AxiomKind::SameIndividual(
            [ind("a"), ind("b")].into_iter().collect(),
        )),
        is_a("B", "a"),
        sub(c("Y"), value("r", "b")),
        Axiom::equivalent_classes([ce("X"), some("r", c("B"))]),
        ax(AxiomKind::DifferentIndividuals(
            [ind("c"), ind("d")].into_iter().collect(),
        )),
        sub(c("U"), and([one("c"), one("d")])),
    ]);
    let t = &out.taxonomy;
    assert!(out.consistent);
    assert!(t.is_subclass(&c("Y"), &c("X")));
    assert!(t.is_unsatisfiable(&c("U")));
}

#[test]
fn a_link_from_an_individual_to_itself_is_a_loop() {
    let selfish = ClassExpression::ObjectHasSelf(ope("r"));
    let out = run(&[
        assert_("r", "a", "a"),
        Axiom::equivalent_classes([ce("X"), selfish.clone()]),
        sub(c("C"), one("a")),
        sub(c("Y"), value("s", "a")),
        Axiom::equivalent_classes([ce("Z"), some("s", c("X"))]),
        // a loop meets the range of its role
        sub(c("L"), ClassExpression::ObjectHasSelf(ope("q"))),
        range("q", "D"),
    ]);
    let t = &out.taxonomy;
    assert!(t.is_subclass(&c("C"), &c("X")));
    assert!(t.is_subclass(&c("Y"), &c("Z")));
    assert!(t.is_subclass(&c("L"), &c("D")));
}

#[test]
fn negative_property_assertions() {
    let not = |r: &str, a: &str, b: &str| {
        ax(AxiomKind::NegativeObjectPropertyAssertion(
            ope(r),
            ind(a),
            ind(b),
        ))
    };
    assert!(!run(&[assert_("r", "a", "b"), not("r", "a", "b")]).consistent);
    // through a chain
    let out = run(&[
        ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![ope("r"), ope("s")]),
            ope("t"),
        )),
        assert_("r", "a", "b"),
        assert_("s", "b", "c"),
        not("t", "a", "c"),
    ]);
    assert!(!out.consistent);
    // a class whose instance would break one is unsatisfiable, and the ontology is not
    let out = run(&[
        sub(c("C"), and([one("a"), value("r", "b")])),
        not("r", "a", "b"),
    ]);
    assert!(out.consistent);
    assert!(out.taxonomy.is_unsatisfiable(&c("C")));
}

// Data: the values of literals, the datatypes of OWL 2 EL, ranges and functional data
// properties.

fn xsd(l: &str) -> String {
    format!("http://www.w3.org/2001/XMLSchema#{l}")
}
fn lit(v: &str, dt: &str) -> Literal {
    Literal::typed(v, &xsd(dt))
}
fn dt(l: &str) -> DataRange {
    DataRange::Datatype(Datatype::new(xsd(l)))
}
fn dsome(d: &str, r: DataRange) -> ClassExpression {
    ClassExpression::DataSomeValuesFrom(vec![dp(d)], r)
}
fn dvalue(d: &str, l: Literal) -> ClassExpression {
    ClassExpression::DataHasValue(dp(d), l)
}

#[test]
fn literals_are_values() {
    let out = run(&[
        sub(c("C"), dvalue("d", lit("1", "integer"))),
        Axiom::equivalent_classes([ce("X"), dvalue("d", lit("1.0", "decimal"))]),
        Axiom::equivalent_classes([ce("Y"), dsome("d", dt("integer"))]),
        sub(c("H"), dvalue("d", lit("1.5", "decimal"))),
        Axiom::equivalent_classes([ce("S"), dsome("d", dt("string"))]),
        sub(c("L"), dvalue("d", Literal::lang("x", "en").unwrap())),
        Axiom::equivalent_classes([
            ce("P"),
            dsome(
                "d",
                DataRange::Datatype(Datatype::new(
                    "http://www.w3.org/1999/02/22-rdf-syntax-ns#PlainLiteral",
                )),
            ),
        ]),
    ]);
    let t = &out.taxonomy;
    assert!(t.is_subclass(&c("C"), &c("X")));
    assert!(t.is_subclass(&c("C"), &c("Y")));
    assert!(!t.is_subclass(&c("H"), &c("Y")));
    assert!(!t.is_subclass(&c("L"), &c("S")));
    assert!(t.is_subclass(&c("L"), &c("P")));
    assert!(t.is_subclass(&c("S"), &c("P")));
}

#[test]
fn data_ranges_and_definitions() {
    let count = Datatype::new("http://ex.org/count");
    let mut k = Classifier::of(&[
        ax(AxiomKind::DataPropertyRange(dp("d"), dt("integer"))),
        sub(c("C"), dsome("d", dt("decimal"))),
        Axiom::equivalent_classes([ce("Y"), dsome("d", dt("integer"))]),
        ax(AxiomKind::DataPropertyRange(dp("e"), dt("string"))),
        sub(c("U"), dvalue("e", lit("1", "integer"))),
        ax(AxiomKind::DatatypeDefinition(
            count.clone(),
            dt("nonNegativeInteger"),
        )),
        sub(c("N"), dsome("f", DataRange::Datatype(count))),
        Axiom::equivalent_classes([ce("I"), dsome("f", dt("integer"))]),
        sub(
            c("E"),
            dsome(
                "f",
                DataRange::IntersectionOf([dt("integer"), dt("string")].into_iter().collect()),
            ),
        ),
    ]);
    let out = k.classify(&Limits::default()).unwrap();
    let t = &out.taxonomy;
    assert!(t.is_subclass(&c("C"), &c("Y")));
    assert!(t.is_unsatisfiable(&c("U")));
    assert!(t.is_subclass(&c("N"), &c("I")));
    assert!(t.is_unsatisfiable(&c("E")));
    assert!(k.excluded().is_empty(), "{:#?}", k.excluded());
}

#[test]
fn functional_data_properties_make_one_value() {
    let fun = |d: &str| ax(AxiomKind::FunctionalDataProperty(dp(d)));
    let subd = |a: &str, b: &str| ax(AxiomKind::SubDataPropertyOf(dp(a), dp(b)));
    let two = and([
        dvalue("d", lit("1", "integer")),
        dvalue("d", lit("2", "integer")),
    ]);
    assert!(
        run(&[fun("d"), sub(c("C"), two.clone())])
            .taxonomy
            .is_unsatisfiable(&c("C"))
    );
    assert!(!run(&[sub(c("C"), two)]).taxonomy.is_unsatisfiable(&c("C")));
    // the successors by two roles under one functional role are one value
    let out = run(&[
        fun("f"),
        subd("d1", "f"),
        subd("d2", "f"),
        sub(
            c("C"),
            and([
                dsome("d1", dt("integer")),
                dvalue("d2", lit("3", "decimal")),
            ]),
        ),
        Axiom::equivalent_classes([ce("X"), dvalue("d1", lit("3", "integer"))]),
        sub(
            c("U"),
            and([
                dsome("d1", dt("nonNegativeInteger")),
                dvalue("d2", lit("-3", "integer")),
            ]),
        ),
    ]);
    assert!(out.taxonomy.is_subclass(&c("C"), &c("X")));
    assert!(out.taxonomy.is_unsatisfiable(&c("U")));
}

#[test]
fn data_on_individuals_and_the_top_data_property() {
    let out = run(&[
        ax(AxiomKind::DataPropertyAssertion(
            dp("d"),
            ind("a"),
            Literal::simple("x"),
        )),
        sub(c("Y"), value("r", "a")),
        Axiom::equivalent_classes([ce("X"), some("r", dvalue("d", Literal::simple("x")))]),
        Axiom::equivalent_classes([
            ce("T"),
            ClassExpression::DataSomeValuesFrom(vec![DataProperty::top()], dt("integer")),
        ]),
        sub(c("A"), c("B")),
        ax(AxiomKind::NegativeDataPropertyAssertion(
            dp("e"),
            ind("a"),
            lit("1", "integer"),
        )),
        sub(c("Q"), and([one("a"), dvalue("e", lit("01", "integer"))])),
    ]);
    let t = &out.taxonomy;
    assert!(out.consistent);
    assert!(t.is_subclass(&c("Y"), &c("X")));
    assert!(t.is_subclass(&c("A"), &c("T")));
    assert!(t.is_unsatisfiable(&c("Q")));
}

#[test]
fn keys_make_individuals_one() {
    let key = |c: &str, ops: &[&str], dps: &[&str]| {
        ax(AxiomKind::HasKey(
            ce(c),
            ops.iter().map(|p| ope(p)).collect(),
            dps.iter().map(|p| dp(p)).collect(),
        ))
    };
    let base = [
        is_a("K", "a"),
        is_a("K", "b"),
        is_a("B", "a"),
        sub(c("Y"), value("s", "b")),
        Axiom::equivalent_classes([ce("X"), some("s", c("B"))]),
    ];
    let mut by_object = base.to_vec();
    by_object.extend([
        key("K", &["r"], &[]),
        assert_("r", "a", "c"),
        assert_("r", "b", "c"),
    ]);
    assert!(run(&by_object).taxonomy.is_subclass(&c("Y"), &c("X")));
    let mut by_data = base.to_vec();
    by_data.extend([
        key("K", &[], &["d"]),
        ax(AxiomKind::DataPropertyAssertion(
            dp("d"),
            ind("a"),
            lit("1", "integer"),
        )),
        ax(AxiomKind::DataPropertyAssertion(
            dp("d"),
            ind("b"),
            lit("01", "integer"),
        )),
    ]);
    assert!(run(&by_data).taxonomy.is_subclass(&c("Y"), &c("X")));
    // different values, or a value that is not named, keep them apart
    let mut apart = base.to_vec();
    apart.extend([key("K", &["r"], &[]), sub(c("K"), some("r", c("V")))]);
    assert!(!run(&apart).taxonomy.is_subclass(&c("Y"), &c("X")));
}

#[test]
fn opaque_literals_are_used_in_part() {
    let mut k = Classifier::of(&[sub(
        c("C"),
        dvalue("d", Literal::typed("x", "http://ex.org/dt")),
    )]);
    // the run of the ontology itself, without the bounds that read such a literal
    k.classify(&Limits {
        bounds: false,
        ..Limits::default()
    })
    .unwrap();
    assert_eq!(partial_reasons(&k).len(), 1, "{:#?}", k.excluded());
    // the bounds read the literal as some value and as one string, and the two agree
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.complete && out.stats.shape_certified);
    assert!(k.excluded().is_empty());
}

#[test]
fn a_change_with_an_individual_updates_incrementally() {
    let mut axioms = vec![
        sub(c("Y"), value("r", "b")),
        range("r", "C"),
        sub(c("U1"), c("U2")),
        sub(c("U2"), c("U3")),
    ];
    let mut k = Classifier::of(&axioms);
    k.classify(&Limits::default()).unwrap();
    let added1 = is_a("D", "b");
    k.add([&added1]);
    axioms.push(added1);
    let out = k.classify(&Limits::default()).unwrap();
    let fresh = Classifier::of(&axioms)
        .classify(&Limits::default())
        .unwrap();
    assert!(out.stats.incremental);
    assert_eq!(out.taxonomy, fresh.taxonomy);
    assert_eq!(out.consistent, fresh.consistent);
    let added2 = sub(c("Z"), c("Y"));
    k.add([&added2]);
    axioms.push(added2);
    let out = k.classify(&Limits::default()).unwrap();
    let fresh = Classifier::of(&axioms)
        .classify(&Limits::default())
        .unwrap();
    assert!(out.stats.incremental);
    assert_eq!(out.taxonomy, fresh.taxonomy);
    assert_eq!(out.consistent, fresh.consistent);
    assert!(out.taxonomy.is_subclass(&c("Z"), &c("Y")));
}

#[test]
fn the_property_closure_is_bounded_by_the_memory_limit() {
    let mut axioms = Vec::new();
    for i in 0..1000 {
        axioms.push(ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Expression(ope(&format!("r{i}"))),
            ope(&format!("r{}", i + 1)),
        )));
    }
    let limit = Limits {
        max_memory: Some(128_000),
        ..Limits::default()
    };
    assert!(matches!(
        Classifier::of(&axioms).classify(&limit).unwrap_err(),
        Error::Memory { .. }
    ));
}

#[test]
fn the_estimate_bounds_the_run_with_its_taxonomy() {
    // the peak a one-shot run reports is the most it counted, the taxonomy included, so a
    // budget of that much lets the same run end and one byte less stops it
    let axioms = large_ontology(3000);
    let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let stats = Saturation::new()
        .classify(&kinds, None, &limits)
        .unwrap()
        .stats;
    assert!(stats.peak_memory >= stats.memory);
    let used = stats.peak_memory;
    let at = |max_memory| Limits {
        max_memory: Some(max_memory),
        ..limits.clone()
    };
    Saturation::new().classify(&kinds, None, &at(used)).unwrap();
    match Saturation::new()
        .classify(&kinds, None, &at(used - 1))
        .unwrap_err()
    {
        Error::Memory { limit, used: u } => assert!(u > limit, "{u} <= {limit}"),
        e => panic!("{e:?}"),
    }
    // An incremental-intent Classifier sheds optional cold RetainedNorm + patch::Counts
    // under a tight cap below its unconstrained peak and still stops below the mandatory
    // peak.
    let c_warm = Classifier::of(&axioms).classify(&limits).unwrap().stats;
    let c_shed = Classifier::of(&axioms)
        .classify(&at(c_warm.peak_memory - 1))
        .unwrap()
        .stats;
    assert!(c_shed.peak_memory < c_warm.peak_memory);
    match Classifier::of(&axioms).classify(&at(used - 1)) {
        Err(Error::Memory { limit, used: u }) => assert!(u > limit, "{u} <= {limit}"),
        other => panic!("expected memory error below mandatory peak, got {other:?}"),
    }
}

#[test]
fn waiting_messages_count_against_the_memory_limit() {
    // every link from A to B through a subrole of s meets every rule at B, so A's
    // to-do list takes the square of n messages and stores only n of them
    let n = 300;
    let mut axioms = Vec::new();
    for i in 0..n {
        let r = format!("r{i}");
        axioms.push(ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Expression(ope(&r)),
            ope("s"),
        )));
        axioms.push(sub(c("A"), some(&r, c("B"))));
        axioms.push(sub(c("B"), c(&format!("F{i}"))));
        axioms.push(sub(some("s", c(&format!("F{i}"))), c(&format!("G{i}"))));
    }
    let full = Classifier::of(&axioms)
        .classify(&Limits::default())
        .unwrap();
    assert!(full.taxonomy.is_subclass(&c("A"), &c("G7")));
    let limit = Limits {
        threads: 1,
        max_memory: Some(full.stats.memory + 200_000),
        ..Limits::default()
    };
    // the error reports what passed the limit, the waiting messages included
    match Classifier::of(&axioms).classify(&limit).unwrap_err() {
        Error::Memory { limit, used } => assert!(used > limit, "{used} <= {limit}"),
        e => panic!("{e:?}"),
    }
}

#[test]
fn chains_that_share_operands_are_charged_once_per_entry() {
    let mut axioms = Vec::new();
    for i in 0..100 {
        for (base, sub) in [("r", "rs"), ("s", "ss")] {
            axioms.push(ax(AxiomKind::SubObjectPropertyOf(
                SubObjectPropertyExpression::Expression(ope(&format!("{sub}{i}"))),
                ope(base),
            )));
        }
        axioms.push(ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![ope("r"), ope("s")]),
            ope(&format!("t{i}")),
        )));
    }
    let full = Classifier::of(&axioms)
        .classify(&Limits::default())
        .unwrap();
    let limit = Limits {
        max_memory: Some(full.stats.memory * 2),
        ..Limits::default()
    };
    Classifier::of(&axioms).classify(&limit).unwrap();
}

#[test]
fn the_property_closure_polls_the_cancellation() {
    // 300 properties, each a subproperty of every later one, which is a closure of
    // millions of steps over fewer rows than one poll interval of rows would be
    let mut axioms = vec![sub(c("A"), c("B"))];
    for i in 0..300 {
        for j in i + 1..300 {
            axioms.push(ax(AxiomKind::SubObjectPropertyOf(
                SubObjectPropertyExpression::Expression(ope(&format!("r{i}"))),
                ope(&format!("r{j}")),
            )));
        }
    }
    let counting = |stop_at: usize| {
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let m = n.clone();
        let limits = Limits {
            threads: 1,
            cancelled: Some(Arc::new(move || {
                m.fetch_add(1, Ordering::Relaxed) + 1 >= stop_at
            })),
            ..Limits::default()
        };
        (n, limits)
    };
    // a whole run polls the closure many times, more than its stages and
    // normalization poll together
    let (n, limits) = counting(usize::MAX);
    Classifier::of(&axioms).classify(&limits).unwrap();
    let polls = n.load(Ordering::Relaxed);
    assert!(polls > 50, "{polls} polls");
    // a cancellation in the middle of the closure stops the run there
    let (n, limits) = counting(polls / 2);
    assert_eq!(
        Classifier::of(&axioms).classify(&limits).unwrap_err(),
        Error::Cancelled
    );
    // one more poll tells the deadline from the cancellation
    assert_eq!(n.load(Ordering::Relaxed), polls / 2 + 1);
}

#[test]
fn a_stop_after_the_saturation_keeps_the_saturated_state() {
    let mut axioms = Vec::new();
    for i in 0..1000 {
        axioms.push(sub(c(&format!("A{i}")), c(&format!("A{}", i + 1))));
    }
    let counting = |stop_at: usize| {
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let m = n.clone();
        let limits = Limits {
            threads: 1,
            cancelled: Some(Arc::new(move || {
                m.fetch_add(1, Ordering::Relaxed) + 1 == stop_at
            })),
            ..Limits::default()
        };
        (n, limits)
    };
    // the number of polls of a whole run, the last of them after the taxonomy
    let (n, limits) = counting(0);
    Classifier::of(&axioms).classify(&limits).unwrap();
    let last = n.load(Ordering::Relaxed);
    let (_, limits) = counting(last);
    let mut k = Classifier::of(&axioms);
    assert_eq!(k.classify(&limits).unwrap_err(), Error::Cancelled);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.stats.incremental);
    assert_eq!(out.stats.cleared, 0);
    assert!(out.taxonomy.is_subclass(&c("A0"), &c("A1000")));
}

#[test]
fn removing_an_axiom_not_held_does_not_cancel_a_later_addition() {
    let a = sub(c("A"), c("B"));
    let mut k = Classifier::new();
    k.remove([&a]);
    k.add([&a]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.taxonomy.is_subclass(&c("A"), &c("B")));
}

/// Classifies `held`, applies each edit of `edits` as removals then additions, and
/// checks every incremental run against a run of a new classifier (roadmap item 1258).
fn edits_agree(mut held: Vec<Axiom>, edits: &[(Vec<Axiom>, Vec<Axiom>)]) {
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut k = Classifier::of(&held);
    k.classify(&limits).unwrap();
    for (adds, removes) in edits {
        held.retain(|a| !removes.contains(a));
        k.remove(removes);
        k.add(adds);
        held.extend(adds.iter().cloned());
        let inc = k.classify(&limits).unwrap();
        let full = Classifier::of(&held).classify(&limits).unwrap();
        assert_eq!(
            inc.taxonomy, full.taxonomy,
            "after adding {adds:?} and removing {removes:?}"
        );
        assert_eq!(inc.consistent, full.consistent);
    }
}

fn self_of(r: &str) -> ClassExpression {
    ClassExpression::ObjectHasSelf(ope(r))
}

fn subrole(a: &str, b: &str) -> Axiom {
    ax(AxiomKind::SubObjectPropertyOf(
        SubObjectPropertyExpression::Expression(ope(a)),
        ope(b),
    ))
}

#[test]
fn an_added_self_restriction_on_a_superrole_reaches_kept_loops() {
    let held = vec![
        subrole("r", "s"),
        sub(Class::thing(), self_of("r")),
        Axiom::declaration(Entity::Class(c("C"))),
    ];
    let edit = sub(self_of("s"), c("C"));
    edits_agree(
        held,
        &[
            (vec![edit.clone()], vec![]),
            (vec![], vec![edit.clone()]),
            (vec![edit], vec![]),
        ],
    );
}

#[test]
fn a_change_with_a_self_restriction_runs_everything_again() {
    let held = vec![sub(c("A"), self_of("r")), sub(self_of("s"), c("C"))];
    let mut k = Classifier::of(&held);
    k.classify(&Limits::default()).unwrap();
    let edit = sub(self_of("s"), c("D"));
    k.add([&edit]);
    assert!(!k.classify(&Limits::default()).unwrap().stats.incremental);
    k.remove([&edit]);
    assert!(!k.classify(&Limits::default()).unwrap().stats.incremental);
    let plain = sub(c("A"), c("B"));
    k.add([&plain]);
    assert!(k.classify(&Limits::default()).unwrap().stats.incremental);
    // an additive role edge updates kept loops incrementally without clearing contexts,
    // while removing it restarts cleanly
    let edge = subrole("r", "s");
    k.add([&edge]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(out.stats.incremental);
    assert_eq!(out.stats.cleared, 0);
    assert!(out.taxonomy.is_subclass(&c("A"), &c("C")));
    k.remove([&edge]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(!out.stats.incremental);
    assert!(!out.taxonomy.is_subclass(&c("A"), &c("C")));
}

#[test]
fn an_added_self_filler_reaches_a_kept_existential_filler() {
    let held = vec![
        subrole("r", "s"),
        sub(c("D"), self_of("r")),
        sub(c("A"), some("t", c("D"))),
        Axiom::declaration(Entity::Class(c("C"))),
    ];
    let edit = sub(some("t", self_of("s")), c("C"));
    edits_agree(held, &[(vec![edit.clone()], vec![]), (vec![], vec![edit])]);
}

#[test]
fn an_added_self_restriction_reaches_the_loops_of_a_reflexive_role() {
    let held = vec![
        ax(AxiomKind::ReflexiveObjectProperty(ope("r"))),
        Axiom::declaration(Entity::Class(c("A"))),
        Axiom::declaration(Entity::Class(c("C"))),
    ];
    let edit = sub(self_of("r"), c("C"));
    edits_agree(held, &[(vec![edit.clone()], vec![]), (vec![], vec![edit])]);
}

#[test]
fn an_added_self_restriction_reaches_the_loops_of_a_chain() {
    let held = vec![
        ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Chain(vec![ope("r"), ope("r")]),
            ope("t"),
        )),
        sub(c("A"), self_of("r")),
        Axiom::declaration(Entity::Class(c("C"))),
    ];
    let edit = sub(self_of("t"), c("C"));
    edits_agree(held, &[(vec![edit.clone()], vec![]), (vec![], vec![edit])]);
}

// ---------------------------------------------------------------------------------
// A naive completion procedure for EL++ without concrete domains (Baader, Brandt and
// Lutz, "Pushing the EL Envelope", IJCAI 2005, with the range rule of their 2008
// follow-up), written independently of the classifier as an oracle. Nominals follow
// rule CR6 with its reachability condition: each class is completed in its own world,
// in which the basic concepts reachable from it, from owl:Thing and from the
// individuals have instances, and those that share an individual share their
// subsumers.

#[derive(Default)]
struct Naive {
    n: usize,
    names: BTreeMap<String, usize>,
    /// A1 ⊓ … ⊓ An ⊑ B
    nf1: Vec<(Vec<usize>, usize)>,
    /// A ⊑ ∃r.B
    nf2: Vec<(usize, usize, usize)>,
    /// ∃r.A ⊑ B
    nf3: Vec<(usize, usize, usize)>,
    roles: BTreeMap<String, usize>,
    role_sub: Vec<(usize, usize)>,
    chains: Vec<(usize, usize, usize)>,
    reflexive: BTreeSet<usize>,
    ranges: Vec<(usize, usize)>,
    /// the basic concepts of the individuals
    nominals: BTreeSet<usize>,
}

const NTOP: usize = 0;
const NBOT: usize = 1;

impl Naive {
    fn new() -> Naive {
        Naive {
            n: 2,
            ..Naive::default()
        }
    }
    fn fresh(&mut self) -> usize {
        self.n += 1;
        self.n - 1
    }
    fn role(&mut self, p: &ObjectPropertyExpression) -> usize {
        let k = p.named().as_str().to_string();
        let next = self.roles.len();
        *self.roles.entry(k).or_insert(next)
    }
    fn name(&mut self, e: &ClassExpression) -> usize {
        match e {
            ClassExpression::Class(c) if c == &Class::thing() => NTOP,
            ClassExpression::Class(c) if c == &Class::nothing() => NBOT,
            ClassExpression::Class(c) => {
                if let Some(&i) = self.names.get(c.as_str()) {
                    return i;
                }
                let i = self.fresh();
                self.names.insert(c.as_str().to_string(), i);
                i
            }
            ClassExpression::ObjectIntersectionOf(cs) => {
                let parts: Vec<usize> = cs.iter().map(|c| self.name(c)).collect();
                let x = self.fresh();
                for &a in &parts {
                    self.nf1.push((vec![x], a));
                }
                self.nf1.push((parts, x));
                x
            }
            ClassExpression::ObjectSomeValuesFrom(r, f) => {
                let f = self.name(f);
                let r = self.role(r);
                let x = self.fresh();
                self.nf2.push((x, r, f));
                self.nf3.push((r, f, x));
                x
            }
            ClassExpression::ObjectOneOf(is) => match is.iter().next() {
                Some(Individual::Named(i)) => self.individual(i.as_str()),
                other => panic!("not in the generator: {other:?}"),
            },
            ClassExpression::ObjectHasValue(r, Individual::Named(i)) => {
                let f = self.individual(i.as_str());
                let r = self.role(r);
                let x = self.fresh();
                self.nf2.push((x, r, f));
                self.nf3.push((r, f, x));
                x
            }
            other => panic!("not in the generator: {other:?}"),
        }
    }
    fn individual(&mut self, i: &str) -> usize {
        let k = format!("{{{i}}}");
        if let Some(&x) = self.names.get(&k) {
            return x;
        }
        let x = self.fresh();
        self.names.insert(k, x);
        self.nominals.insert(x);
        x
    }
    fn named(&mut self, i: &Individual) -> usize {
        match i {
            Individual::Named(n) => self.individual(n.as_str()),
            other => panic!("not in the generator: {other:?}"),
        }
    }
    fn axiom(&mut self, a: &Axiom) {
        match &a.kind {
            AxiomKind::SubClassOf(x, y) => {
                let (x, y) = (self.name(x), self.name(y));
                self.nf1.push((vec![x], y));
            }
            AxiomKind::EquivalentClasses(cs) => {
                let ns: Vec<usize> = cs.iter().map(|c| self.name(c)).collect();
                for &a in &ns {
                    for &b in &ns {
                        self.nf1.push((vec![a], b));
                    }
                }
            }
            AxiomKind::DisjointClasses(cs) => {
                let ns: Vec<usize> = cs.iter().map(|c| self.name(c)).collect();
                for i in 0..ns.len() {
                    for j in i + 1..ns.len() {
                        self.nf1.push((vec![ns[i], ns[j]], NBOT));
                    }
                }
            }
            AxiomKind::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(r), s) => {
                let (r, s) = (self.role(r), self.role(s));
                self.role_sub.push((r, s));
            }
            AxiomKind::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(rs), s) => {
                assert_eq!(rs.len(), 2);
                let (a, b, s) = (self.role(&rs[0]), self.role(&rs[1]), self.role(s));
                self.chains.push((a, b, s));
            }
            AxiomKind::TransitiveObjectProperty(r) => {
                let r = self.role(r);
                self.chains.push((r, r, r));
            }
            AxiomKind::ReflexiveObjectProperty(r) => {
                let r = self.role(r);
                self.reflexive.insert(r);
            }
            AxiomKind::ObjectPropertyDomain(r, c) => {
                let (r, c) = (self.role(r), self.name(c));
                self.nf3.push((r, NTOP, c));
            }
            AxiomKind::ObjectPropertyRange(r, c) => {
                let (r, c) = (self.role(r), self.name(c));
                self.ranges.push((r, c));
            }
            AxiomKind::Declaration(Entity::Class(c)) => {
                self.name(&c.clone().into());
            }
            AxiomKind::ClassAssertion(c, i) => {
                let (i, c) = (self.named(i), self.name(c));
                self.nf1.push((vec![i], c));
            }
            AxiomKind::ObjectPropertyAssertion(r, a, b) => {
                let (r, a, b) = (self.role(r), self.named(a), self.named(b));
                self.nf2.push((a, r, b));
            }
            AxiomKind::NegativeObjectPropertyAssertion(r, a, b) => {
                let (r, a, b) = (self.role(r), self.named(a), self.named(b));
                let x = self.fresh();
                self.nf3.push((r, b, x));
                self.nf1.push((vec![a, x], NBOT));
            }
            other => panic!("not in the generator: {other:?}"),
        }
    }

    /// The subsumers of every basic concept in the world of each named class, and of
    /// owl:Thing in the world where only it and the individuals have instances. A world
    /// is inconsistent when a concept with an instance there has ⊥.
    fn complete(mut self) -> (BTreeMap<String, usize>, Vec<Subsumers>) {
        let (sup, reflexive) = self.prepare();
        let names = self.names.clone();
        let mut out = vec![(false, BTreeSet::new()); self.n];
        let classes: Vec<usize> = names
            .iter()
            .filter(|(k, _)| !k.starts_with('{'))
            .map(|(_, &x)| x)
            .chain([NTOP])
            .collect();
        for x in classes {
            let (clash, s) = self.world(&sup, &reflexive, x);
            out[x] = (clash || s[x].contains(&NBOT), s[x].clone());
        }
        (names, out)
    }

    /// The role closure and the reflexive roles, with the ranges pushed into the
    /// fillers of existentials on the right.
    fn prepare(&mut self) -> (Vec<BTreeSet<usize>>, BTreeSet<usize>) {
        let nr = self.roles.len();
        // the reflexive-transitive closure of the role hierarchy
        let mut sup = vec![BTreeSet::new(); nr];
        for (r, s) in sup.iter_mut().enumerate() {
            s.insert(r);
        }
        loop {
            let mut changed = false;
            for &(r, s) in &self.role_sub {
                let add: Vec<usize> = sup[s].iter().copied().collect();
                for t in add {
                    changed |= sup[r].insert(t);
                }
            }
            if !changed {
                break;
            }
        }
        // ranges push into the fillers of existentials on the right
        let mut rng = vec![BTreeSet::new(); nr];
        for &(r, c) in &self.ranges {
            for (q, s) in sup.iter().enumerate() {
                if s.contains(&r) {
                    rng[q].insert(c);
                }
            }
        }
        let old = std::mem::take(&mut self.nf2);
        for (x, r, f) in old {
            if rng[r].is_empty() {
                self.nf2.push((x, r, f));
            } else {
                let y = self.fresh();
                self.nf1.push((vec![y], f));
                for &c in &rng[r] {
                    self.nf1.push((vec![y], c));
                }
                self.nf2.push((x, r, y));
            }
        }
        for &r in &self.reflexive.clone() {
            for &c in &rng[r] {
                self.nf1.push((vec![NTOP], c));
            }
        }
        let reflexive: BTreeSet<usize> = self
            .reflexive
            .iter()
            .flat_map(|&r| sup[r].iter().copied().collect::<Vec<_>>())
            .collect();
        (sup, reflexive)
    }

    /// The completion in the world of `root`: whether it is inconsistent, and the
    /// subsumers of each basic concept.
    #[allow(clippy::needless_range_loop)]
    fn world(
        &self,
        sup: &[BTreeSet<usize>],
        reflexive: &BTreeSet<usize>,
        root: usize,
    ) -> (bool, Vec<BTreeSet<usize>>) {
        let nr = self.roles.len();
        let n = self.n;
        let mut s: Vec<BTreeSet<usize>> = (0..n).map(|x| BTreeSet::from([x, NTOP])).collect();
        let mut rel: Vec<BTreeSet<(usize, usize)>> = vec![BTreeSet::new(); nr];
        for &r in reflexive {
            for x in 0..n {
                rel[r].insert((x, x));
            }
        }
        loop {
            let mut changed = false;
            for x in 0..n {
                for (lhs, b) in &self.nf1 {
                    if lhs.iter().all(|a| s[x].contains(a)) && !s[x].contains(b) {
                        s[x].insert(*b);
                        changed = true;
                    }
                }
                for &(a, r, b) in &self.nf2 {
                    if s[x].contains(&a) {
                        for &t in &sup[r] {
                            changed |= rel[t].insert((x, b));
                        }
                    }
                }
            }
            for r in 0..nr {
                let pairs: Vec<(usize, usize)> = rel[r].iter().copied().collect();
                for (x, y) in pairs {
                    for &(r2, a, b) in &self.nf3 {
                        if r2 == r && s[y].contains(&a) && !s[x].contains(&b) {
                            s[x].insert(b);
                            changed = true;
                        }
                    }
                    if s[y].contains(&NBOT) && !s[x].contains(&NBOT) {
                        s[x].insert(NBOT);
                        changed = true;
                    }
                    for &t in &sup[r] {
                        changed |= rel[t].insert((x, y));
                    }
                }
            }
            for &(r1, r2, t) in &self.chains {
                let left: Vec<(usize, usize)> = rel[r1].iter().copied().collect();
                let right: Vec<(usize, usize)> = rel[r2].iter().copied().collect();
                for &(x, y) in &left {
                    for &(y2, z) in &right {
                        if y == y2 {
                            for &u in &sup[t] {
                                changed |= rel[u].insert((x, z));
                            }
                        }
                    }
                }
            }
            // CR6: the concepts with instances in this world that share an individual
            // are one element
            let mut live: BTreeSet<usize> = [root, NTOP].into_iter().collect();
            live.extend(self.nominals.iter().copied());
            let mut stack: Vec<usize> = live.iter().copied().collect();
            while let Some(x) = stack.pop() {
                for edges in &rel {
                    for &(a, b) in edges {
                        if a == x && live.insert(b) {
                            stack.push(b);
                        }
                    }
                }
            }
            for &o in &self.nominals {
                let group: Vec<usize> = live
                    .iter()
                    .copied()
                    .filter(|&x| s[x].contains(&o))
                    .collect();
                let all: BTreeSet<usize> = group.iter().flat_map(|&x| s[x].clone()).collect();
                for x in group {
                    if s[x].len() < all.len() {
                        s[x] = all.clone();
                        changed = true;
                    }
                }
            }
            if !changed {
                let clash = live.iter().any(|&x| s[x].contains(&NBOT));
                return (clash, s);
            }
        }
    }
}

fn naive_subsumptions(axioms: &[Axiom]) -> BTreeSet<(String, String)> {
    let mut nv = Naive::new();
    for a in axioms {
        nv.axiom(a);
    }
    let (names, s) = nv.complete();
    let mut all: Vec<(String, usize)> = names
        .into_iter()
        .filter(|(k, _)| !k.starts_with('{'))
        .collect();
    all.push((Class::thing().as_str().to_string(), NTOP));
    all.push((Class::nothing().as_str().to_string(), NBOT));
    let inconsistent = s[NTOP].0;
    let mut out = BTreeSet::new();
    for (a, x) in &all {
        for (b, y) in &all {
            if inconsistent || s[*x].1.contains(y) || s[*x].0 || *y == NTOP || *x == NBOT {
                out.insert((a.clone(), b.clone()));
            }
        }
    }
    out
}

fn classifier_subsumptions(t: &sparkles_owl::classify::Taxonomy) -> BTreeSet<(String, String)> {
    let mut all: Vec<Class> = t.classes().cloned().collect();
    all.push(Class::thing());
    all.push(Class::nothing());
    let mut out = BTreeSet::new();
    for a in &all {
        for b in &all {
            if t.is_subclass(a, b) {
                out.insert((a.as_str().to_string(), b.as_str().to_string()));
            }
        }
    }
    out
}

const CLASSES: usize = 6;
const ROLES: usize = 4;

const INDIVIDUALS: usize = 3;

fn gen_ind() -> impl Strategy<Value = Individual> {
    (0..INDIVIDUALS).prop_map(|i| ind(&format!("i{i}")))
}

fn gen_class() -> impl Strategy<Value = ClassExpression> {
    prop_oneof![
        8 => (0..CLASSES).prop_map(|i| ce(&format!("C{i}"))),
        1 => Just(ClassExpression::Class(Class::thing())),
        1 => gen_ind().prop_map(|i| ClassExpression::ObjectOneOf([i].into_iter().collect())),
    ]
}

fn gen_expr() -> impl Strategy<Value = ClassExpression> {
    gen_class().prop_recursive(2, 8, 2, |inner| {
        prop_oneof![
            3 => (0..ROLES, inner.clone()).prop_map(|(r, f)| some(&format!("r{r}"), f)),
            3 => (inner.clone(), inner).prop_map(|(a, b)| and([a, b])),
            1 => (0..ROLES, gen_ind()).prop_map(|(r, i)| ClassExpression::ObjectHasValue(ope(&format!("r{r}")), i)),
        ]
    })
}

fn r(i: usize) -> ObjectPropertyExpression {
    ope(&format!("r{i}"))
}

/// Ranges go on r0 and r1 only, and chains and transitivity on r2 and r3, which are
/// never subproperties of r0 or r1, so that every ontology meets the range restriction
/// of OWL 2 EL.
fn gen_axiom() -> impl Strategy<Value = Axiom> {
    let role_edges = [
        (0, 1),
        (1, 0),
        (0, 2),
        (0, 3),
        (1, 2),
        (1, 3),
        (2, 3),
        (3, 2),
    ];
    prop_oneof![
        10 => (gen_expr(), gen_expr()).prop_map(|(a, b)| sub(a, b)),
        6 => ((0..CLASSES), gen_expr()).prop_map(|(a, b)| sub(ce(&format!("C{a}")), b)),
        3 => ((0..CLASSES), gen_expr())
            .prop_map(|(a, b)| Axiom::equivalent_classes([ce(&format!("C{a}")), b])),
        1 => ((0..CLASSES), (0..CLASSES)).prop_filter("distinct", |(a, b)| a != b).prop_map(|(a, b)| {
            Axiom::disjoint_classes([ce(&format!("C{a}")), ce(&format!("C{b}"))])
        }),
        2 => (0..role_edges.len()).prop_map(move |i| {
            let (a, b) = role_edges[i];
            ax(AxiomKind::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(r(a)), r(b)))
        }),
        1 => ((0..ROLES), (0..ROLES), (2..ROLES)).prop_map(|(a, b, s)| {
            ax(AxiomKind::SubObjectPropertyOf(
                SubObjectPropertyExpression::Chain(vec![r(a), r(b)]),
                r(s),
            ))
        }),
        1 => (2..ROLES).prop_map(|s| ax(AxiomKind::TransitiveObjectProperty(r(s)))),
        1 => (0..ROLES).prop_map(|s| ax(AxiomKind::ReflexiveObjectProperty(r(s)))),
        1 => ((0..ROLES), gen_class()).prop_map(|(s, c)| ax(AxiomKind::ObjectPropertyDomain(r(s), c))),
        2 => ((0..2usize), gen_class()).prop_map(|(s, c)| ax(AxiomKind::ObjectPropertyRange(r(s), c))),
        2 => (gen_expr(), gen_ind()).prop_map(|(c, i)| ax(AxiomKind::ClassAssertion(c, i))),
        2 => ((0..ROLES), gen_ind(), gen_ind()).prop_map(|(s, a, b)| ax(AxiomKind::ObjectPropertyAssertion(r(s), a, b))),
        1 => ((0..ROLES), gen_ind(), gen_ind()).prop_map(|(s, a, b)| ax(AxiomKind::NegativeObjectPropertyAssertion(r(s), a, b))),
    ]
}

fn with_declarations(mut axioms: Vec<Axiom>) -> Vec<Axiom> {
    for i in 0..CLASSES {
        axioms.push(Axiom::declaration(Entity::Class(c(&format!("C{i}")))));
    }
    axioms
}

/// An ontology large enough that the stages split their work between threads: a
/// hierarchy of `n` classes with up to three parents each, existential restrictions on
/// a transitive property, definitions, equivalences, individuals and unsatisfiable
/// classes, chosen by a fixed pseudo-random sequence.
fn large_ontology(n: usize) -> Vec<Axiom> {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move |m: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % m as u64) as usize
    };
    let name = |i: usize| format!("K{i}");
    let mut axioms = vec![ax(AxiomKind::TransitiveObjectProperty(ope("part")))];
    for i in 1..n {
        for _ in 0..1 + next(3) {
            axioms.push(sub(c(&name(i)), c(&name(next(i)))));
        }
        if next(8) == 0 {
            axioms.push(sub(c(&name(i)), some("part", c(&name(next(i))))));
        }
        if next(16) == 0 {
            let (a, b) = (next(n), next(n));
            axioms.push(sub(
                and([ce(&name(a)), some("part", ce(&name(b)))]),
                c(&name(i)),
            ));
        }
        if next(64) == 0 {
            axioms.push(Axiom::equivalent_classes([
                ce(&name(i)),
                ce(&name(next(n))),
            ]));
        }
        if next(256) == 0 {
            axioms.push(sub(c(&format!("U{i}")), c(&name(next(n)))));
            axioms.push(sub(c(&format!("U{i}")), c("Empty")));
        }
        if next(32) == 0 {
            axioms.push(ax(AxiomKind::ClassAssertion(
                ce(&name(i)),
                Individual::Named(NamedIndividual::new(format!("http://ex.org/i{i}"))),
            )));
        }
    }
    axioms.push(sub(c("Empty"), Class::nothing()));
    axioms
}

/// A run that keeps the contexts of a transitive role's chain, whose composed links keep
/// no forward links (roadmap item 956), gives a new predecessor the closure through the
/// kept contexts one link at a time, and a removed link takes it away again.
#[test]
fn an_edit_reaches_the_closure_of_a_transitive_role_through_kept_contexts() {
    let base = vec![
        ax(AxiomKind::TransitiveObjectProperty(ope("r"))),
        sub(c("A"), some("r", c("B"))),
        sub(c("B"), some("r", c("C"))),
        sub(c("C"), some("r", c("D"))),
        sub(some("r", c("D")), c("G")),
    ];
    let is_sub =
        |t: &sparkles_owl::classify::Taxonomy, a: &str, b: &str| t.is_subclass(&c(a), &c(b));
    for threads in [1, 4] {
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let mut held = base.clone();
        let mut k = Classifier::of(&held);
        let first = k.classify(&limits).unwrap();
        assert!(
            ["A", "B", "C"]
                .iter()
                .all(|x| is_sub(&first.taxonomy, x, "G"))
        );
        let add = vec![sub(c("Z"), some("r", c("A")))];
        k.add(&add);
        held.extend(add);
        let inc = k.classify(&limits).unwrap();
        assert!(is_sub(&inc.taxonomy, "Z", "G"), "{threads} threads");
        let full = Classifier::of(&held).classify(&limits).unwrap();
        assert_eq!(inc.taxonomy, full.taxonomy, "{threads} threads");
        let gone = held.remove(3);
        k.remove(&[gone]);
        let inc = k.classify(&limits).unwrap();
        assert!(!is_sub(&inc.taxonomy, "Z", "G"), "{threads} threads");
        let full = Classifier::of(&held).classify(&limits).unwrap();
        assert_eq!(inc.taxonomy, full.taxonomy, "{threads} threads, removed");
    }
}

#[test]
fn the_taxonomy_is_the_same_for_every_number_of_threads() {
    let axioms = large_ontology(3000);
    let one = Classifier::of(&axioms)
        .classify(&Limits {
            threads: 1,
            ..Limits::default()
        })
        .unwrap();
    assert!(one.consistent);
    assert!(
        one.taxonomy.nodes().len() > 1000,
        "{}",
        one.taxonomy.nodes().len()
    );
    assert!(one.taxonomy.unsatisfiable().count() > 0);
    for threads in [2, 8] {
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let many = Classifier::of(&axioms).classify(&limits).unwrap();
        assert_eq!(one.taxonomy, many.taxonomy, "{threads} threads");
        let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
        let shared = Saturation::new().classify(&kinds, None, &limits).unwrap();
        assert_eq!(one.taxonomy, shared.taxonomy, "{threads} threads, in place");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, ..ProptestConfig::default() })]

    #[test]
    fn agrees_with_naive_completion(axioms in prop::collection::vec(gen_axiom(), 0..20), threads in 1..4usize) {
        let axioms = with_declarations(axioms);
        let want = naive_subsumptions(&axioms);
        let out = Classifier::of(&axioms)
            .classify(&Limits { threads, ..Limits::default() })
            .unwrap();
        let got = classifier_subsumptions(&out.taxonomy);
        prop_assert_eq!(got, want);
    }

    #[test]
    fn incremental_equals_full(
        base in prop::collection::vec(gen_axiom(), 0..12),
        steps in prop::collection::vec((prop::collection::vec(gen_axiom(), 0..4), prop::collection::vec(any::<prop::sample::Index>(), 0..4)), 1..5),
        threads in 1..4usize,
    ) {
        let limits = Limits { threads, ..Limits::default() };
        let mut held = with_declarations(base);
        let mut k = Classifier::of(&held);
        k.classify(&limits).unwrap();
        for (adds, removes) in steps {
            let mut removed = Vec::new();
            for i in removes {
                if !held.is_empty() {
                    removed.push(held.remove(i.index(held.len())));
                }
            }
            k.remove(&removed);
            k.add(&adds);
            held.extend(adds);
            let inc = k.classify(&limits).unwrap();
            let full = Classifier::of(&held).classify(&limits).unwrap();
            prop_assert_eq!(&inc.taxonomy, &full.taxonomy);
            prop_assert_eq!(inc.consistent, full.consistent);
        }
    }

    #[test]
    fn a_saturation_follows_the_changes_it_is_given(
        base in prop::collection::vec(gen_axiom(), 0..12),
        steps in prop::collection::vec((prop::collection::vec(gen_axiom(), 0..4), prop::collection::vec(any::<prop::sample::Index>(), 0..4)), 1..5),
        threads in 1..4usize,
    ) {
        let limits = Limits { threads, ..Limits::default() };
        let mut held = with_declarations(base);
        let kinds = |xs: &[Axiom]| -> BTreeSet<AxiomKind> { xs.iter().map(|a| a.kind.clone()).collect() };
        let mut sat = Saturation::new();
        let mut before = kinds(&held);
        let all: Vec<&AxiomKind> = before.iter().collect();
        sat.classify(&all, None, &limits).unwrap();
        for (adds, removes) in steps {
            for i in removes {
                if !held.is_empty() {
                    held.remove(i.index(held.len()));
                }
            }
            held.extend(adds);
            let now = kinds(&held);
            let added: Vec<&AxiomKind> = now.difference(&before).collect();
            let removed: Vec<&AxiomKind> = before.difference(&now).collect();
            let all: Vec<&AxiomKind> = now.iter().collect();
            let inc = sat
                .classify(&all, Some(Changes { added: &added, removed: &removed }), &limits)
                .unwrap();
            let mut k = Classifier::of(&held);
            let full = k.classify(&limits).unwrap();
            prop_assert_eq!(&inc.taxonomy, &full.taxonomy);
            prop_assert_eq!(inc.consistent, full.consistent);
            prop_assert_eq!(sat.excluded().to_vec(), k.excluded());
            before = now;
        }
    }
}

#[test]
fn a_number_past_128_bits_is_not_zero() {
    let huge = Literal::typed("170141183460469231731687303715884105728.0", &xsd("decimal"));
    let mut k = Classifier::of(&[
        sub(c("A"), dvalue("d", huge)),
        sub(dvalue("d", lit("0", "decimal")), c("B")),
    ]);
    let out = k.classify(&Limits::default()).unwrap();
    assert!(!out.taxonomy.is_subclass(&c("A"), &c("B")));
    assert!(k.excluded().is_empty());
    let mut equal = Classifier::of(&[
        sub(
            c("A"),
            dvalue(
                "d",
                lit("170141183460469231731687303715884105728", "integer"),
            ),
        ),
        sub(
            dvalue(
                "d",
                lit("170141183460469231731687303715884105728.0", "decimal"),
            ),
            c("B"),
        ),
    ]);
    let out = equal.classify(&Limits::default()).unwrap();
    assert!(out.taxonomy.is_subclass(&c("A"), &c("B")));
    assert!(equal.excluded().is_empty());
    // zero is a number like any other
    let out = run(&[
        sub(c("A"), dvalue("d", lit("0.00", "decimal"))),
        sub(dvalue("d", lit("0", "integer")), c("B")),
    ]);
    assert!(out.taxonomy.is_subclass(&c("A"), &c("B")));
}

#[test]
fn empty_universal_properties_are_inconsistent() {
    let out = run(&[ax(AxiomKind::SubObjectPropertyOf(
        SubObjectPropertyExpression::Expression(ObjectPropertyExpression::from(
            ObjectProperty::top(),
        )),
        ObjectPropertyExpression::from(ObjectProperty::bottom()),
    ))]);
    assert!(!out.consistent);
    let out = run(&[ax(AxiomKind::SubDataPropertyOf(
        DataProperty::top(),
        DataProperty::bottom(),
    ))]);
    assert!(!out.consistent);
}

#[test]
fn keys_on_universal_properties_hold_for_every_pair() {
    let different = ax(AxiomKind::DifferentIndividuals(
        [ind("a"), ind("b")].into_iter().collect(),
    ));
    let by_object = run(&[
        ax(AxiomKind::HasKey(
            ce("C"),
            [ObjectPropertyExpression::from(ObjectProperty::top())].into(),
            Default::default(),
        )),
        is_a("C", "a"),
        is_a("C", "b"),
        different.clone(),
    ]);
    assert!(!by_object.consistent);
    let by_data = run(&[
        ax(AxiomKind::HasKey(
            ce("C"),
            Default::default(),
            [DataProperty::top()].into(),
        )),
        is_a("C", "a"),
        is_a("C", "b"),
        different,
    ]);
    assert!(!by_data.consistent);
}

#[test]
fn worlds_count_against_the_memory_limit() {
    // A's world makes every C_i real, so the individual a, which each C_i is, takes every
    // D_i and gives it back to every C_i: the world holds the square of n conclusions,
    // where the global saturation holds a few per class
    let n = 400;
    let mut axioms = Vec::new();
    for i in 0..n {
        let ci = format!("C{i}");
        axioms.push(sub(c("A"), some("r", c(&ci))));
        axioms.push(sub(c(&ci), one("a")));
        axioms.push(sub(c(&ci), c(&format!("D{i}"))));
    }
    let full = Classifier::of(&axioms)
        .classify(&Limits::default())
        .unwrap();
    assert!(full.consistent);
    assert!(!full.taxonomy.is_subclass(&c("C0"), &c("D7")));
    // the peak counts the world's copies, which are gone once it ends
    assert!(full.stats.peak_memory > full.stats.memory + 1_000_000);
    let limit = Limits {
        threads: 1,
        max_memory: Some(full.stats.memory + 1_000_000),
        ..Limits::default()
    };
    match Classifier::of(&axioms).classify(&limit).unwrap_err() {
        Error::Memory { limit, used } => assert!(used > limit, "{used} <= {limit}"),
        e => panic!("{e:?}"),
    }
}

#[test]
fn messages_a_world_sends_count_against_the_memory_limit() {
    // in A's world B is real, so the individual a, which B is, takes every G_j, and F,
    // which is a too, takes them from a. Each G_j at F sends H_j back over the n links
    // from A, so F sends the square of n messages to A, which stores only n of them.
    let n = 400;
    let mut axioms = vec![
        sub(c("A"), some("t", c("B"))),
        sub(c("B"), one("a")),
        sub(c("F"), one("a")),
    ];
    for i in 0..n {
        let r = format!("r{i}");
        axioms.push(ax(AxiomKind::SubObjectPropertyOf(
            SubObjectPropertyExpression::Expression(ope(&r)),
            ope("s"),
        )));
        axioms.push(sub(c("A"), some(&r, c("F"))));
        axioms.push(sub(c("B"), c(&format!("G{i}"))));
        axioms.push(sub(some("s", c(&format!("G{i}"))), c(&format!("H{i}"))));
    }
    let full = Classifier::of(&axioms)
        .classify(&Limits::default())
        .unwrap();
    assert!(full.taxonomy.is_subclass(&c("A"), &c("H7")));
    assert!(!full.taxonomy.is_subclass(&c("F"), &c("G7")));
    let limit = Limits {
        threads: 1,
        max_memory: Some(full.stats.memory + 1_000_000),
        ..Limits::default()
    };
    match Classifier::of(&axioms).classify(&limit).unwrap_err() {
        Error::Memory { limit, used } => assert!(used > limit, "{used} <= {limit}"),
        e => panic!("{e:?}"),
    }
}

// DL queries: what the saturated contexts say about one class, where some classes and
// the query's fresh class are classified in worlds of their own.

/// Checks that `describe` answers as the taxonomy does for every satisfiable named class.
fn describe_matches_taxonomy(axioms: &[Axiom]) {
    let t = run(axioms).taxonomy;
    let mut k = Classifier::of(axioms);
    k.saturate(&Limits::default()).unwrap();
    let firsts = |ns: Vec<usize>| -> Vec<Class> {
        let mut v: Vec<Class> = ns
            .into_iter()
            .flat_map(|n| t.node(n).classes.clone())
            .collect();
        v.sort();
        v
    };
    for class in t.classes().cloned().collect::<Vec<_>>() {
        if t.is_unsatisfiable(&class) || class == Class::thing() {
            continue;
        }
        let d = k.describe(&class).unwrap();
        let n = t.node_of(&class).unwrap();
        let mut eq: Vec<Class> = t.equivalents(&class).to_vec();
        eq.retain(|e| *e != class);
        eq.sort();
        assert_eq!(d.equivalents, eq, "{class:?}");
        assert_eq!(
            d.direct_superclasses,
            firsts(t.node(n).parents.clone()),
            "{class:?}"
        );
        assert_eq!(d.superclasses, firsts(t.ancestors(n)), "{class:?}");
        assert_eq!(
            d.direct_subclasses,
            firsts(t.node(n).children.clone()),
            "{class:?}"
        );
        assert_eq!(d.subclasses, firsts(t.descendants(n)), "{class:?}");
    }
}

fn describe_with(axioms: &[Axiom], q: ClassExpression) -> sparkles_owl::classify::Description {
    let mut all = axioms.to_vec();
    all.push(Axiom::equivalent_classes([ce("Q"), q]));
    let mut k = Classifier::of(&all);
    k.saturate(&Limits::default()).unwrap();
    k.describe(&c("Q")).unwrap()
}

fn named(cs: &[&str]) -> Vec<Class> {
    let mut v: Vec<Class> = cs
        .iter()
        .map(|s| if *s == "Thing" { Class::thing() } else { c(s) })
        .collect();
    v.sort();
    v
}

#[test]
fn describe_reads_the_subsumers_a_world_finds() {
    // T ≡ ∃r.{b} ⊓ ∃s.{b}, where T has an instance, puts b in C by range(r) = C, so
    // T ⊑ ∃s.C ≡ X in T's world only, and Q ≡ Y ⊓ ∃s.{b} is below T and X
    let axioms = [
        sub(c("Y"), value("r", "b")),
        range("r", "C"),
        Axiom::equivalent_classes([ce("X"), some("s", c("C"))]),
        Axiom::equivalent_classes([ce("T"), and([value("r", "b"), value("s", "b")])]),
        sub(c("W"), value("s", "b")),
        sub(c("Z"), and([ce("Y"), value("s", "b")])),
    ];
    describe_matches_taxonomy(&axioms);
    let d = describe_with(&axioms, and([ce("Y"), value("s", "b")]));
    assert!(d.satisfiable);
    assert_eq!(d.superclasses, named(&["T", "Thing", "X", "Y"]));
    // X is above T, which only T's world shows
    assert_eq!(d.direct_superclasses, named(&["T", "Y"]));
    assert_eq!(d.subclasses, named(&["Z"]));
    let x = describe_with(&axioms, some("s", c("C")));
    assert_eq!(x.equivalents, named(&["X"]));
    assert_eq!(x.subclasses, named(&["T", "Z"]));
    assert_eq!(x.direct_subclasses, named(&["T"]));
}

#[test]
fn describe_answers_for_individuals_and_nominals() {
    // a is in Y, so b is in C everywhere, and d, which reaches b by s, is in X
    let axioms = [
        sub(c("Y"), value("r", "b")),
        range("r", "C"),
        Axiom::equivalent_classes([ce("X"), some("s", c("C"))]),
        sub(c("W"), value("s", "b")),
        is_a("Y", "a"),
        assert_("s", "d", "b"),
    ];
    describe_matches_taxonomy(&axioms);
    let x = describe_with(&axioms, some("s", c("C")));
    assert_eq!(x.equivalents, named(&["X"]));
    assert_eq!(x.subclasses, named(&["W"]));
    assert_eq!(x.instances, vec![NamedIndividual::new("http://ex.org/d")]);
    // a class of one individual takes what the individual has
    let a = describe_with(&axioms, one("a"));
    assert_eq!(a.superclasses, named(&["Thing", "Y"]));
    assert_eq!(a.instances, vec![NamedIndividual::new("http://ex.org/a")]);
    let b = describe_with(&axioms, value("s", "b"));
    assert_eq!(b.superclasses, named(&["Thing", "X"]));
    assert_eq!(b.subclasses, named(&["W"]));
    assert_eq!(b.instances, vec![NamedIndividual::new("http://ex.org/d")]);
}

// ---------------------------------------------------------------------------------
// Ranges that a loop reaches (roadmap item 1262). A loop by a role is a link from a
// context to itself, so the context takes the role's range. The index has to register
// that range as a positive occurrence, with the successors of its existentials, even
// when no existential restriction on the role occurs positively.

fn ofn(body: &str) -> Vec<Axiom> {
    sparkles_owl::ofn_read::parse(&format!(
        "Prefix(:=<http://ex.org/>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) \
         Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Ontology({body})"
    ))
    .unwrap()
    .axioms
}

/// The answer a range case asks for: A below G, or A unsatisfiable.
fn range_answer(o: &sparkles_owl::classify::Classification, empty: bool) -> bool {
    if empty {
        o.taxonomy.is_unsatisfiable(&c("A"))
    } else {
        o.taxonomy.is_subclass(&c("A"), &c("G"))
    }
}

/// The cases of ranges reached through loops: a name, the ontology, whether the answer
/// is that A is unsatisfiable (else that A is below G), and the edits, each added to a
/// kept run and then removed again.
const LOOP_RANGES: &[(&str, &str, bool, &[&str])] = &[
    (
        "nested",
        "ObjectPropertyRange(:r ObjectSomeValuesFrom(:s :X)) ObjectPropertyRange(:s :Y) \
         SubClassOf(:A ObjectHasSelf(:r)) SubClassOf(ObjectIntersectionOf(:X :Y) :Z) \
         SubClassOf(ObjectSomeValuesFrom(:s :Z) :G)",
        false,
        &[
            "SubClassOf(:P ObjectSomeValuesFrom(:r :Q))",
            "SubClassOf(:P ObjectSomeValuesFrom(:s :Q))",
            "ObjectPropertyRange(:r :W)",
            "SubObjectPropertyOf(:r :s)",
        ],
    ),
    (
        "empty",
        "SubObjectPropertyOf(:s owl:bottomObjectProperty) \
         ObjectPropertyRange(:r ObjectSomeValuesFrom(:s :X)) SubClassOf(:A ObjectHasSelf(:r))",
        true,
        &["SubClassOf(:P ObjectSomeValuesFrom(:r :Q))"],
    ),
    (
        "data value",
        "ObjectPropertyRange(:r DataHasValue(:d \"1\"^^xsd:integer)) \
         SubClassOf(DataHasValue(:d \"1.0\"^^xsd:decimal) :G) SubClassOf(:A ObjectHasSelf(:r))",
        false,
        &["SubClassOf(:P ObjectSomeValuesFrom(:r :Q))"],
    ),
    (
        "data range",
        "ObjectPropertyRange(:r DataHasValue(:d \"5\"^^xsd:integer)) \
         SubClassOf(DataSomeValuesFrom(:d xsd:integer) :G) SubClassOf(:A ObjectHasSelf(:r))",
        false,
        &["SubClassOf(:P ObjectSomeValuesFrom(:r :Q))"],
    ),
    (
        "superrole",
        "SubObjectPropertyOf(:r :t) ObjectPropertyRange(:t ObjectSomeValuesFrom(:s :X)) \
         ObjectPropertyRange(:s :Y) SubClassOf(:A ObjectHasSelf(:r)) \
         SubClassOf(ObjectIntersectionOf(:X :Y) :Z) SubClassOf(ObjectSomeValuesFrom(:s :Z) :G)",
        false,
        &[
            "SubClassOf(:P ObjectSomeValuesFrom(:t :Q))",
            "SubClassOf(:P ObjectSomeValuesFrom(:r :Q))",
            "ObjectPropertyRange(:t :W)",
            "SubObjectPropertyOf(:q :r)",
        ],
    ),
    (
        "chain",
        "SubClassOf(:A ObjectHasSelf(:r)) SubClassOf(:A ObjectHasSelf(:q)) \
         SubObjectPropertyOf(ObjectPropertyChain(:r :q) :t) \
         ObjectPropertyRange(:t ObjectSomeValuesFrom(:s :X)) ObjectPropertyRange(:s :Y) \
         SubClassOf(ObjectIntersectionOf(:X :Y) :Z) SubClassOf(ObjectSomeValuesFrom(:s :Z) :G)",
        false,
        &["SubClassOf(:P ObjectSomeValuesFrom(:t :Q))"],
    ),
    (
        "inverse",
        "InverseObjectProperties(:r :ri) SubClassOf(:A ObjectHasSelf(:r)) \
         ObjectPropertyRange(:ri ObjectSomeValuesFrom(:s :X)) ObjectPropertyRange(:s :Y) \
         SubClassOf(ObjectIntersectionOf(:X :Y) :Z) SubClassOf(ObjectSomeValuesFrom(:s :Z) :G)",
        false,
        &["SubClassOf(:P ObjectSomeValuesFrom(:ri :Q))"],
    ),
    (
        "nominal loop",
        "SubClassOf(:A ObjectOneOf(:a)) SubClassOf(:B ObjectSomeValuesFrom(:t :A)) \
         SubClassOf(ObjectOneOf(:a) :B) \
         ObjectPropertyRange(:u ObjectSomeValuesFrom(:s :X)) SubObjectPropertyOf(:t :u) \
         ObjectPropertyRange(:s :Y) SubClassOf(ObjectIntersectionOf(:X :Y) :Z) \
         SubClassOf(ObjectSomeValuesFrom(:s :Z) :G)",
        false,
        &["SubClassOf(:P ObjectSomeValuesFrom(:u :Q))"],
    ),
];

/// Whether a run took every axiom, so that its answer is the ontology's: a run leaves
/// out the axioms outside OWL 2 EL that its rules do not take, and reports them.
fn took_all(o: &sparkles_owl::classify::Classification) -> bool {
    let out = &o.stats.outside_el;
    o.complete && out.horn + out.disjunctive <= out.taken
}

#[test]
fn a_range_that_a_loop_reaches_is_indexed() {
    let mut bad = Vec::new();
    for (name, body, empty, edits) in LOOP_RANGES {
        for threads in [1, 4] {
            for el_only in [false, true] {
                let limits = Limits {
                    threads,
                    el_only,
                    ..Limits::default()
                };
                let name = format!("{name} threads={threads} el_only={el_only}");
                let check = |bad: &mut Vec<String>,
                             o: &sparkles_owl::classify::Classification,
                             what: &str| {
                    if took_all(o) && !range_answer(o, *empty) {
                        bad.push(format!("{name}: {what} answer"));
                    }
                };
                let mut axioms = ofn(body);
                let mut kept = Classifier::of(&axioms);
                let first = kept.classify(&limits).unwrap();
                check(&mut bad, &first, "cold");
                for text in *edits {
                    let edit = ofn(text).remove(0);
                    // added to a kept run
                    kept.add([&edit]);
                    axioms.push(edit.clone());
                    let inc = kept.classify(&limits).unwrap();
                    let fresh = Classifier::of(&axioms).classify(&limits).unwrap();
                    check(&mut bad, &fresh, &format!("fresh with {text}"));
                    if inc.taxonomy != fresh.taxonomy || inc.complete != fresh.complete {
                        bad.push(format!("{name}: kept run after adding {text}"));
                    }
                    // removed from a kept run that started cold with it
                    let mut reverse = Classifier::of(&axioms);
                    reverse.classify(&limits).unwrap();
                    reverse.remove([&edit]);
                    axioms.pop();
                    let back = reverse.classify(&limits).unwrap();
                    let fresh = Classifier::of(&axioms).classify(&limits).unwrap();
                    if back.taxonomy != fresh.taxonomy {
                        bad.push(format!("{name}: kept run after removing {text}"));
                    }
                    // and removed from the first kept run
                    kept.remove([&edit]);
                    let again = kept.classify(&limits).unwrap();
                    if again.taxonomy != fresh.taxonomy {
                        bad.push(format!("{name}: first kept run after removing {text}"));
                    }
                }
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Ranges on links that are not loops: a link to an inverse role's successor, a link a
/// chain composes and a link to an individual, each of which takes the range by another
/// rule, and data restrictions that the run leaves out and reports.
#[test]
fn a_range_on_links_that_are_not_loops() {
    // the name, the ontology, and the subsumption the run derives when it takes every axiom
    let cases = [
        (
            "inverse succ",
            "ObjectPropertyRange(:r :G) SubClassOf(:A ObjectSomeValuesFrom(ObjectInverseOf(:r) :B))",
            "A",
            "G",
        ),
        (
            "compose",
            "SubObjectPropertyOf(ObjectPropertyChain(:r :s) :t) ObjectPropertyRange(:t :G) SubClassOf(:A ObjectSomeValuesFrom(:r ObjectSomeValuesFrom(:s :B))) SubClassOf(ObjectSomeValuesFrom(:r ObjectSomeValuesFrom(:s :G)) :H)",
            "A",
            "H",
        ),
        (
            "compose range on last",
            "SubObjectPropertyOf(ObjectPropertyChain(:r :s) :t) ObjectPropertyRange(:t :G) ObjectPropertyRange(:s :G) SubClassOf(:A ObjectSomeValuesFrom(:r ObjectSomeValuesFrom(:s :B))) SubClassOf(ObjectSomeValuesFrom(:t :G) :H)",
            "A",
            "H",
        ),
        (
            "transitive",
            "TransitiveObjectProperty(:t) ObjectPropertyRange(:t :G) SubClassOf(:A ObjectSomeValuesFrom(:t ObjectSomeValuesFrom(:t :B))) SubClassOf(ObjectSomeValuesFrom(:t :B) :H)",
            "A",
            "H",
        ),
        (
            "link to nominal",
            "ObjectPropertyRange(:r :G) SubClassOf(:A ObjectSomeValuesFrom(:r :B)) SubClassOf(:B ObjectOneOf(:b)) ClassAssertion(:A :a)",
            "B",
            "G",
        ),
        (
            "link to nominal 2",
            "ObjectPropertyRange(:r :G) SubClassOf(ObjectOneOf(:a) ObjectSomeValuesFrom(:r :B)) SubClassOf(:B ObjectOneOf(:b)) SubClassOf(:C ObjectOneOf(:b))",
            "C",
            "G",
        ),
        (
            "data told",
            "SubClassOf(:A DataHasValue(:d \"5\"^^xsd:integer)) SubClassOf(DataSomeValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"0\"^^xsd:integer)) :G)",
            "A",
            "G",
        ),
        (
            "data told int",
            "SubClassOf(:A DataHasValue(:d \"5\"^^xsd:integer)) SubClassOf(DataSomeValuesFrom(:d xsd:integer) :G)",
            "A",
            "G",
        ),
        (
            "data range exist",
            "ObjectPropertyRange(:r DataHasValue(:d \"5\"^^xsd:integer)) SubClassOf(DataSomeValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"0\"^^xsd:integer)) :G) SubClassOf(:B ObjectSomeValuesFrom(:r :A)) SubClassOf(ObjectSomeValuesFrom(:r :G) :H)",
            "B",
            "H",
        ),
        (
            "assert self",
            "ObjectPropertyRange(:r ObjectSomeValuesFrom(:s :X)) ObjectPropertyRange(:s :Y) SubClassOf(ObjectIntersectionOf(:X :Y) :Z) SubClassOf(ObjectSomeValuesFrom(:s :Z) :G) ObjectPropertyAssertion(:r :a :a) SubClassOf(:A ObjectOneOf(:a))",
            "A",
            "G",
        ),
    ];
    let mut bad = Vec::new();
    for (name, body, a, g) in cases {
        for el_only in [false, true] {
            for threads in [1, 4] {
                let limits = Limits {
                    threads,
                    el_only,
                    ..Limits::default()
                };
                let o = Classifier::of(&ofn(body)).classify(&limits).unwrap();
                // The Horn tier takes these facets through the datatype checker.
                // The EL-only run is complete for the axioms it takes.
                let ok = o.taxonomy.is_subclass(&c(a), &c(g));
                if name == "data told" || name == "data range exist" {
                    let out = &o.stats.outside_el;
                    let fine = if el_only {
                        !o.complete && out.horn == 1 && out.taken == 0 && !ok
                    } else {
                        o.complete && out.horn == 1 && out.taken == 1 && ok
                    };
                    if !(o.complete_for_taken && fine) {
                        bad.push(format!(
                            "{name} el_only={el_only} threads={threads}: {out:?}"
                        ));
                    }
                }
                if took_all(&o) && !ok {
                    bad.push(format!("{name} el_only={el_only} threads={threads}"));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

// ---------------------------------------------------------------------------------
// A kept OWL 2 EL run that passes its memory budget starts again in full under the same
// limits, as the runs that keep contexts of the Horn rules or Tier D do (roadmap item
// 1263), so that its answer is that of a fresh run.

/// 5,000 independent subsumptions, and an unrelated one to add.
fn kept_el_memory_fixture() -> (Vec<Axiom>, Axiom) {
    let axioms = (0..5000)
        .map(|i| sub(c(&format!("C{i}")), c(&format!("D{i}"))))
        .collect();
    (axioms, sub(c("X"), c("Y")))
}

#[test]
fn a_kept_el_run_over_its_memory_limit_starts_again() {
    let (axioms, edit) = kept_el_memory_fixture();
    let mut changed = axioms.clone();
    changed.push(edit.clone());
    for el_only in [false, true] {
        let limits = Limits {
            threads: 1,
            el_only,
            ..Limits::default()
        };
        let mut kept = Classifier::of(&axioms);
        let cold = kept.classify(&limits).unwrap();
        // the kept state and the old index count against the budget, which a fresh run
        // of the edited axioms does not hold
        let bounded = Limits {
            max_memory: Some(cold.stats.peak_memory + 10_000),
            ..limits.clone()
        };
        let fresh = Classifier::of(&changed).classify(&bounded).unwrap();
        assert!(fresh.taxonomy.is_subclass(&c("X"), &c("Y")));
        kept.add([&edit]);
        let out = kept
            .classify(&bounded)
            .unwrap_or_else(|e| panic!("el_only={el_only}: {e:?}"));
        assert!(
            out.taxonomy.is_subclass(&c("X"), &c("Y")),
            "el_only={el_only}"
        );
        assert_eq!(out.taxonomy, fresh.taxonomy, "el_only={el_only}");
        assert!(!out.stats.incremental, "el_only={el_only}: a run in full");
        // a repeated call answers the same, from the contexts of the run in full
        let again = kept.classify(&bounded).unwrap();
        assert_eq!(again.taxonomy, fresh.taxonomy, "el_only={el_only}");
        // and a later edit keeps the contexts again
        let more = sub(c("X"), c("Z"));
        kept.add([&more]);
        let unbounded = kept.classify(&limits).unwrap();
        assert!(unbounded.stats.incremental, "el_only={el_only}");
        assert!(unbounded.taxonomy.is_subclass(&c("X"), &c("Z")));
    }
}

#[test]
fn a_kept_el_run_refused_by_its_pool_starts_again_on_the_admitted_credit() {
    use std::sync::atomic::AtomicUsize;
    let (axioms, edit) = kept_el_memory_fixture();
    let mut changed = axioms.clone();
    changed.push(edit.clone());
    for el_only in [false, true] {
        let limits = Limits {
            threads: 1,
            el_only,
            ..Limits::default()
        };
        // what a fresh run of the edited axioms asks of a pool
        let asked = Arc::new(AtomicUsize::new(0));
        let a = asked.clone();
        let counting = Limits {
            charge: Some(Arc::new(move |b| {
                a.fetch_add(b, Ordering::Relaxed);
                true
            })),
            ..limits.clone()
        };
        Classifier::of(&changed).classify(&counting).unwrap();
        let cap = asked.load(Ordering::Relaxed) + 10_000;
        let pool = |cap: usize| {
            let used = Arc::new(AtomicUsize::new(0));
            Limits {
                // a refused grant takes nothing from the pool
                charge: Some(Arc::new(move |b| {
                    used.try_update(Ordering::Relaxed, Ordering::Relaxed, |u| {
                        (u + b <= cap).then_some(u + b)
                    })
                    .is_ok()
                })),
                ..limits.clone()
            }
        };
        let mut kept = Classifier::of(&axioms);
        kept.classify(&limits).unwrap();
        kept.add([&edit]);
        let out = kept
            .classify(&pool(cap))
            .unwrap_or_else(|e| panic!("el_only={el_only}: {e:?}"));
        assert!(
            out.taxonomy.is_subclass(&c("X"), &c("Y")),
            "el_only={el_only}"
        );
    }
}

#[test]
fn a_kept_el_run_over_a_limit_that_a_fresh_run_passes_too_fails() {
    let (axioms, edit) = kept_el_memory_fixture();
    let mut changed = axioms.clone();
    changed.push(edit.clone());
    for el_only in [false, true] {
        let limits = Limits {
            threads: 1,
            el_only,
            ..Limits::default()
        };
        let mut kept = Classifier::of(&axioms);
        let cold = kept.classify(&limits).unwrap();
        let tight = Limits {
            max_memory: Some(cold.stats.peak_memory / 2),
            ..limits.clone()
        };
        assert!(matches!(
            Classifier::of(&changed).classify(&tight),
            Err(Error::Memory { .. })
        ));
        kept.add([&edit]);
        for _ in 0..2 {
            assert!(
                matches!(kept.classify(&tight), Err(Error::Memory { .. })),
                "el_only={el_only}"
            );
        }
        // the failed runs leave nothing that a run within the budget would read
        let out = kept.classify(&limits).unwrap();
        assert!(out.taxonomy.is_subclass(&c("X"), &c("Y")));
        assert_eq!(
            out.taxonomy,
            Classifier::of(&changed).classify(&limits).unwrap().taxonomy
        );
    }
}

const UNSUPPORTED_STRING_PATTERN: &str = r#"SubClassOf(:Pattern DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern "a*")))"#;

fn assert_same_projection_answer(got: &Classification, want: &Classification) {
    assert_eq!(got.taxonomy, want.taxonomy);
    assert_eq!(got.consistent, want.consistent);
    assert_eq!(got.consistency, want.consistency);
    assert_eq!(got.complete, want.complete);
    assert_eq!(got.complete_for_taken, want.complete_for_taken);
    assert_eq!(got.incomplete, want.incomplete);
}

#[test]
fn standalone_pattern_projection_matches_fresh_classification_after_edits() {
    let base = ofn(r#"
        SubClassOf(:Source ObjectUnionOf(
            DataSomeValuesFrom(:d DatatypeRestriction(xsd:float xsd:minInclusive "0.0"^^xsd:float))
            DataSomeValuesFrom(:d DatatypeRestriction(xsd:double xsd:minInclusive "0.0"^^xsd:double))))
        SubClassOf(DataSomeValuesFrom(:d DataUnionOf(xsd:float xsd:double)) :Target)
        SubClassOf(:ObjectSource ObjectUnionOf(:Left :Right))
        SubClassOf(:Left :ObjectTarget)
        SubClassOf(:Right :ObjectTarget)
        "#);
    let pattern = &ofn(UNSUPPORTED_STRING_PATTERN)[0];
    let neutral = &ofn("SubClassOf(:Before ObjectUnionOf(:Left :Right))")[0];
    let supported = &ofn(r#"SubClassOf(:Pattern DataSomeValuesFrom(:d
            DatatypeRestriction(xsd:integer xsd:minInclusive "1"^^xsd:integer)))"#)[0];
    let nested = &ofn(r#"SubClassOf(:Pattern ObjectUnionOf(:UnusedDisjunct
            DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern "a*"))))"#)[0];
    let witnesses: Vec<_> = base
        .iter()
        .filter(|ax| {
            matches!(
                &ax.kind,
                AxiomKind::SubClassOf(_, ClassExpression::ObjectUnionOf(_))
            )
        })
        .collect();
    assert_eq!(witnesses.len(), 2);
    assert!(neutral.kind < pattern.kind);
    let mut owned = Classifier::of(&base);
    let mut borrowed = Saturation::new();
    // The projection is the answer of the ontology's own run, which the bounds for a
    // pattern replace where they settle the ontology, so the runs are taken without them.
    let limits = Limits {
        bounds: false,
        ..Limits::default()
    };
    let base_refs: Vec<_> = base.iter().map(|a| &a.kind).collect();
    borrowed.classify(&base_refs, None, &limits).unwrap();
    owned.classify(&limits).unwrap();

    let edits: &[(&[&Axiom], &[&Axiom])] = &[
        (&[pattern], &[]),
        (&[neutral], &[]),
        (&[], &[neutral]),
        (&[supported], &[pattern]),
        (&[nested], &[supported]),
        (&[pattern], &[nested]),
        (&[], &witnesses),
        (&witnesses, &[pattern]),
    ];
    let mut full: Vec<_> = base.iter().collect();
    for &(added, removed) in edits {
        full.retain(|a| !removed.contains(a));
        full.splice(..0, added.iter().copied());
        owned.remove(removed.iter().copied());
        owned.add(added.iter().copied());
        let added_keys: Vec<_> = added.iter().map(|a| &a.kind).collect();
        let removed_keys: Vec<_> = removed.iter().map(|a| &a.kind).collect();
        let held: Vec<_> = full.iter().map(|a| &a.kind).collect();
        let mut fresh = Classifier::of(full.iter().copied());
        let want = fresh.classify(&limits).unwrap();
        let got = borrowed
            .classify(
                &held,
                Some(Changes {
                    added: &added_keys,
                    removed: &removed_keys,
                }),
                &limits,
            )
            .unwrap();
        assert_same_projection_answer(&got, &want);
        assert_same_projection_answer(&owned.classify(&limits).unwrap(), &want);
        assert_eq!(borrowed.excluded(), fresh.excluded());
        assert_eq!(owned.excluded(), fresh.excluded());
        assert!(got.complete_for_taken);
        let has_witness = witnesses.iter().all(|axiom| full.contains(axiom));
        if has_witness && !full.contains(&nested) {
            assert!(got.taxonomy.is_subclass(&c("Source"), &c("Target")));
            assert!(
                got.taxonomy
                    .is_subclass(&c("ObjectSource"), &c("ObjectTarget"))
            );
            assert!(!got.taxonomy.is_unsatisfiable(&c("Source")));

            let has_pattern = full.contains(&pattern);
            assert_eq!(got.complete, !has_pattern);
            if has_pattern {
                assert!(got.taxonomy.classes().any(|class| class == &c("Pattern")));
                let [excluded] = borrowed.excluded() else {
                    panic!(
                        "expected only the standalone pattern: {:?}",
                        borrowed.excluded()
                    );
                };
                assert_eq!(excluded.axiom, pattern.kind);
                assert!(matches!(excluded.gap, Gap::Outside { .. }));
            }
        }
        if full.contains(&nested) {
            assert!(
                !got.taxonomy
                    .is_subclass(&c("Pattern"), &c("UnusedDisjunct"))
            );
        }
        if added.contains(&pattern) {
            owned.add([pattern]);
            assert_same_projection_answer(&owned.classify(&limits).unwrap(), &want);
            owned.remove([pattern]);
            assert_same_projection_answer(&owned.classify(&limits).unwrap(), &want);
            assert_eq!(owned.excluded(), fresh.excluded());
        }
    }
}

#[test]
fn standalone_pattern_projection_keeps_the_full_ontology_consistency_contract() {
    let base = format!(
        r#"{UNSUPPORTED_STRING_PATTERN}
        SubClassOf(:X ObjectUnionOf(:Y :Z))
        SubClassOf(:Y :U)
        SubClassOf(:Z :U)
        SubClassOf(:A DataSomeValuesFrom(:e xsd:boolean))"#
    );
    let cases = [
        ("", Consistency::Consistent),
        (
            "SubClassOf(owl:Thing :Pattern) DataPropertyRange(:d xsd:integer)",
            Consistency::Unknown,
        ),
        (
            r#"FunctionalDataProperty(:v)
            SubClassOf(owl:Thing DataHasValue(:v "1"^^xsd:integer))
            SubClassOf(owl:Thing DataHasValue(:v "2"^^xsd:integer))"#,
            Consistency::Inconsistent,
        ),
        (
            r#"FunctionalDataProperty(:v)
            SubClassOf(owl:Thing DataHasValue(:v "1"^^xsd:integer))"#,
            Consistency::Consistent,
        ),
    ];
    // The projection is the answer of the ontology's own run, which the bounds for a
    // pattern replace where they settle the ontology, so the run is taken without them.
    let limits = Limits {
        bounds: false,
        ..Limits::default()
    };
    let pattern = &ofn(UNSUPPORTED_STRING_PATTERN)[0].kind;
    for (tail, consistency) in cases {
        let full = ofn(&format!("{base}\n{tail}"));
        let held: Vec<_> = full.iter().map(|a| &a.kind).collect();
        let mut cold = Classifier::of(&full);
        let want = cold.classify(&limits).unwrap();
        assert_eq!(want.consistency, consistency, "{tail}");
        assert_eq!(want.consistent, consistency != Consistency::Inconsistent);
        assert!(!want.complete);
        assert!(want.complete_for_taken);
        let excluded = cold.excluded();
        assert_eq!(excluded.len(), 1, "{excluded:?}");
        assert_eq!(&excluded[0].axiom, pattern);
        assert!(matches!(excluded[0].gap, Gap::Outside { .. }));
        if consistency == Consistency::Unknown {
            assert!(want.taxonomy.classes().any(|class| class == &c("Pattern")));
            assert_eq!(
                want.incomplete.iter().collect::<BTreeSet<_>>(),
                want.taxonomy.classes().collect::<BTreeSet<_>>()
            );
        }
        if consistency == Consistency::Inconsistent {
            assert!(want.incomplete.is_empty());
        }

        let mut borrowed = Saturation::new();
        let mut admitted = borrowed
            .classify_admitted(
                &held,
                None,
                &Limits {
                    cover_later: true,
                    ..limits.clone()
                },
            )
            .unwrap();
        admitted.cover(&held, borrowed.excluded(), None).unwrap();
        assert_same_projection_answer(admitted.classification(), &want);
        assert_eq!(borrowed.excluded(), excluded);

        // Classify the selected theory explicitly with the original visible signature,
        // then apply exactly the original source's exclusions and coverage.
        let declaration = &ofn("Declaration(Class(:Pattern))")[0].kind;
        let selected: Vec<_> = held
            .iter()
            .copied()
            .filter(|&k| k != pattern)
            .chain([declaration])
            .collect();
        let mut control = Saturation::new()
            .classify_admitted(
                &selected,
                None,
                &Limits {
                    cover_later: true,
                    ..limits.clone()
                },
            )
            .unwrap();
        assert!(control.classification().complete);
        control.cover(&held, &excluded, None).unwrap();
        assert_same_projection_answer(control.classification(), &want);

        let strict = Limits {
            strict: true,
            ..limits.clone()
        };
        assert!(matches!(cold.classify(&strict), Err(Error::Incomplete(gaps)) if gaps == excluded));
    }
}

/// With the bounds for constructs outside the datatype checker, on by default, the
/// ontologies of the projection's contract are settled in full: the pattern `a*` matches
/// the empty string, and a string under a range of integers has no model.
#[test]
fn standalone_pattern_is_settled_by_its_bounds() {
    let base = format!(
        r#"{UNSUPPORTED_STRING_PATTERN}
        SubClassOf(:X ObjectUnionOf(:Y :Z))
        SubClassOf(:Y :U)
        SubClassOf(:Z :U)
        SubClassOf(:A DataSomeValuesFrom(:e xsd:boolean))"#
    );
    let cases = [
        ("", Consistency::Consistent, 2),
        (
            "SubClassOf(owl:Thing :Pattern) DataPropertyRange(:d xsd:integer)",
            Consistency::Inconsistent,
            1,
        ),
        (
            r#"FunctionalDataProperty(:v)
            SubClassOf(owl:Thing DataHasValue(:v "1"^^xsd:integer))
            SubClassOf(owl:Thing DataHasValue(:v "2"^^xsd:integer))"#,
            Consistency::Inconsistent,
            1,
        ),
        (
            r#"FunctionalDataProperty(:v)
            SubClassOf(owl:Thing DataHasValue(:v "1"^^xsd:integer))"#,
            Consistency::Consistent,
            2,
        ),
    ];
    for (tail, consistency, runs) in cases {
        let full = ofn(&format!("{base}\n{tail}"));
        let held: Vec<_> = full.iter().map(|a| &a.kind).collect();
        let strict = Limits {
            strict: true,
            ..Limits::default()
        };
        // the owned classifier, which reads its axioms as changes, and a run from nothing
        let mut owned = Classifier::of(&full);
        let want = owned.classify(&strict).unwrap();
        let mut borrowed = Saturation::new();
        let got = borrowed.classify(&held, None, &strict).unwrap();
        for out in [&want, &got] {
            assert_eq!(out.consistency, consistency, "{tail}");
            assert!(out.complete && out.incomplete.is_empty(), "{tail}");
            assert!(out.stats.shape_certified, "{tail}");
            assert_eq!(out.stats.shape_runs, runs, "{tail}");
        }
        assert!(owned.excluded().is_empty() && borrowed.excluded().is_empty());
        assert_eq!(got.taxonomy, want.taxonomy);
        if consistency == Consistency::Consistent {
            assert!(want.taxonomy.is_subclass(&c("X"), &c("U")));
            assert!(!want.taxonomy.is_unsatisfiable(&c("Pattern")));
        }
    }
}
