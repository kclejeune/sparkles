use super::*;
use std::collections::BTreeSet;

fn ontology(body: &str) -> Vec<Axiom> {
    let text = format!(
        "Prefix(:=<urn:bounds:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology({body})"
    );
    crate::ofn_read::parse(&text)
        .unwrap()
        .axioms
        .into_iter()
        .collect()
}

fn class(n: &str) -> Class {
    Class::new(format!("urn:bounds:{n}"))
}

fn classify(rows: &[&K], limits: &Limits) -> (Classification, Saturation) {
    let mut s = Saturation::new();
    let out = s.classify(rows, None, limits).unwrap();
    (out, s)
}

/// The taxonomy as the equivalent classes of each node and its direct superclasses.
fn lines(t: &Taxonomy) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for n in t.nodes() {
        let Some(first) = n.classes.first() else {
            continue;
        };
        let names: Vec<&str> = n.classes.iter().map(Class::as_str).collect();
        out.insert(format!("EQ {}", names.join(" ")));
        for &p in &n.parents {
            out.insert(format!(
                "SUB {} {}",
                first.as_str(),
                t.node(p).classes[0].as_str()
            ));
        }
    }
    out
}

/// A run whose rooted saturation passes its bound at once, so that Tier D falls back.
fn tight() -> Limits {
    Limits {
        dl_work: Some(1),
        dl_attempt_work: Some(1),
        bounds: true,
        ..Limits::default()
    }
}

const COVER: &str = "EquivalentClasses(:Nucleon ObjectUnionOf(:Neutron :Proton))
    SubClassOf(:Neutron :Particle) SubClassOf(:Proton :Particle)
    SubClassOf(:Neutron :Hadron) SubClassOf(:Proton :Hadron) SubClassOf(:Hadron :Matter)
    SubClassOf(:Atom ObjectSomeValuesFrom(:has :Nucleon))
    SubClassOf(ObjectSomeValuesFrom(:has :Hadron) :Composite)
    ClassAssertion(:Proton :p1) ClassAssertion(:Nucleon :n1) ClassAssertion(:Atom :a1)
    ObjectPropertyAssertion(:has :a1 :n1) ObjectPropertyAssertion(:near :p1 :n1)";

#[test]
fn a_cover_over_assertions_matches_whole_dl() {
    let axioms = ontology(COVER);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(reference.complete && reference.stats.dl_work > 0);
    assert_eq!(reference.stats.bounds_runs, 0);
    assert!(
        reference
            .taxonomy
            .is_subclass(&class("Nucleon"), &class("Hadron"))
    );
    let (fallback, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..tight()
        },
    );
    assert!(!fallback.complete && fallback.stats.dl_over_budget);
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let (out, sat) = classify(
                &rows,
                &Limits {
                    threads,
                    expansion,
                    strict: true,
                    ..tight()
                },
            );
            assert!(out.complete && out.incomplete.is_empty());
            assert_eq!(out.consistency, Consistency::Consistent);
            assert!(out.stats.bounds_certified && out.stats.dl_over_budget);
            assert!(out.stats.bounds_runs >= 4, "{}", out.stats.bounds_runs);
            assert_eq!(out.stats.bounds_settled, 0);
            assert_eq!(out.stats.tier, Tier::Disjunctive);
            assert_eq!(out.stats.outside_el, reference.stats.outside_el);
            assert!(sat.excluded().is_empty());
            assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
            assert_eq!(sat.realization(), whole.realization());
        }
    }
}

#[test]
fn the_next_run_reads_no_changes_against_a_bound() {
    let axioms = ontology(COVER);
    let more = ontology("SubClassOf(:Matter :Stuff)");
    let mut rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let first = sat.classify(&rows, None, &tight()).unwrap();
    assert!(first.stats.bounds_certified);
    rows.push(&more[0].kind);
    let added = [&more[0].kind];
    let edit = Changes {
        added: &added,
        removed: &[],
    };
    let second = sat.classify(&rows, Some(edit), &tight()).unwrap();
    assert!(second.complete && second.stats.bounds_certified);
    assert!(
        second
            .taxonomy
            .is_subclass(&class("Nucleon"), &class("Stuff"))
    );
    let (fresh, _) = classify(&rows, &tight());
    assert_eq!(lines(&second.taxonomy), lines(&fresh.taxonomy));
}

#[test]
fn an_inconsistent_lower_bound_settles_the_answer() {
    let axioms = ontology(&format!("{COVER} DisjointClasses(:Atom :Composite)"));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..Limits::default()
        },
    );
    assert!(!reference.consistent);
    let (out, sat) = classify(&rows, &tight());
    assert!(!out.consistent && out.stats.bounds_certified);
    assert_eq!(out.consistency, Consistency::Inconsistent);
    assert!(sat.excluded().is_empty());
    assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
}

/// Assertions that make the rooted run of the whole ontology pass a small bound, beside a
/// corner of the terminology that only case analysis decides.
fn corner(extra: &str) -> Vec<Axiom> {
    use std::fmt::Write;
    let mut body = format!(
        "SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(:P ObjectComplementOf(:Q))
         SubClassOf(:R :S) SubClassOf(:Sub :P)
         SubClassOf(:Item ObjectSomeValuesFrom(:next :Item)) {extra}"
    );
    for i in 0..24 {
        write!(
            body,
            " ClassAssertion(:Item :i{i}) ObjectPropertyAssertion(:next :i{i} :i{})",
            (i + 1) % 24
        )
        .unwrap();
    }
    ontology(&body)
}

#[test]
fn open_classes_take_their_rows_from_the_module() {
    let axioms = corner("");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(reference.complete);
    assert!(reference.taxonomy.is_subclass(&class("Sub"), &class("S")));
    let rooted = Limits {
        dl_work: Some(16),
        bounds: true,
        ..Limits::default()
    };
    let (fallback, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..rooted.clone()
        },
    );
    assert!(!fallback.complete);
    for threads in [1, 4] {
        let (out, sat) = classify(
            &rows,
            &Limits {
                threads,
                ..rooted.clone()
            },
        );
        assert!(out.complete && out.stats.bounds_certified);
        // P and Sub, which the first pick of the union leaves unsatisfiable
        assert_eq!(out.stats.bounds_settled, 2);
        assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
        assert_eq!(sat.realization(), whole.realization());
    }
}

#[test]
fn a_module_with_a_nominal_declines() {
    // the module of P reaches an individual, so a model of it need not extend
    let axioms = corner("SubClassOf(:S ObjectHasValue(:next :i0))");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(
        &rows,
        &Limits {
            dl_work: Some(16),
            bounds: true,
            ..Limits::default()
        },
    );
    assert!(!out.complete && !out.stats.bounds_certified);
    assert!(out.stats.bounds_runs > 0 && out.stats.bounds_settled == 0);
}

#[test]
fn types_that_the_bounds_leave_apart_decline() {
    // i is a Q or an R, and only case analysis gives it S
    let axioms = ontology(
        "SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(:P ObjectComplementOf(:Q))
         SubClassOf(:R :S) ClassAssertion(:P :i)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &tight());
    assert!(!out.complete && !out.stats.bounds_certified);
}

fn kinds(body: &str) -> BTreeSet<K> {
    ontology(body)
        .into_iter()
        .map(|a| a.kind)
        .filter(|k| !matches!(k, K::Declaration(_)))
        .collect()
}

fn rewritten(axiom: &str, up: bool, pick: usize) -> BTreeSet<K> {
    let mut out = Vec::new();
    for ax in kinds(axiom) {
        let mut rw = Rewrite {
            up,
            pick,
            common: None,
            left: EXPR_NODES,
            width: 0,
        };
        rw.axiom(&ax, &mut out).unwrap();
    }
    out.into_iter().collect()
}

#[test]
fn rewrites_follow_the_polarity() {
    // a union on the right is one disjunct above and owl:Thing below
    assert_eq!(
        rewritten("SubClassOf(:A ObjectUnionOf(:B :C))", true, 1),
        kinds("SubClassOf(:A :C)")
    );
    assert!(rewritten("SubClassOf(:A ObjectUnionOf(:B :C))", false, 0).is_empty());
    // an equivalence keeps its Horn half in both bounds
    assert_eq!(
        rewritten("EquivalentClasses(:A ObjectUnionOf(:B :C))", false, 0),
        kinds("SubClassOf(ObjectUnionOf(:B :C) :A)")
    );
    assert_eq!(
        rewritten("EquivalentClasses(:A ObjectUnionOf(:B :C))", true, 0),
        kinds("SubClassOf(:A :B) SubClassOf(ObjectUnionOf(:B :C) :A)")
    );
    // a universal restriction on the left is owl:Thing above and owl:Nothing below
    assert_eq!(
        rewritten(
            "SubClassOf(ObjectIntersectionOf(:A ObjectAllValuesFrom(:r :B)) :C)",
            true,
            0
        ),
        kinds("SubClassOf(ObjectIntersectionOf(:A owl:Thing) :C)")
    );
    assert_eq!(
        rewritten(
            "SubClassOf(ObjectIntersectionOf(:A ObjectAllValuesFrom(:r :B)) :C)",
            false,
            0
        ),
        kinds("SubClassOf(ObjectIntersectionOf(:A owl:Nothing) :C)")
    );
    // an at-most restriction of two is one of one above and nothing below
    assert_eq!(
        rewritten("SubClassOf(:A ObjectMaxCardinality(2 :r :B))", true, 0),
        kinds("SubClassOf(:A ObjectMaxCardinality(1 :r :B))")
    );
    assert!(rewritten("SubClassOf(:A ObjectMaxCardinality(2 :r :B))", false, 0).is_empty());
    // an enumeration on the right is one of its individuals above
    assert_eq!(
        rewritten("SubClassOf(:A ObjectOneOf(:a :b))", true, 0),
        kinds("SubClassOf(:A ObjectOneOf(:a))")
    );
}
