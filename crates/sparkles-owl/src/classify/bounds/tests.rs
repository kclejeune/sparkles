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
fn reading_gaps_leaves_only_the_open_rows_charged() {
    let tax = |body| {
        let axioms = ontology(body);
        let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        classify(&refs, &Limits::default()).0.taxonomy
    };
    let low = tax("Declaration(Class(:A)) Declaration(Class(:B))");
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let low_rows = closure(&low, false, &s).unwrap().unwrap();
    let uppers: Vec<_> = (0..2)
        .map(|_| {
            let tax = tax("SubClassOf(:A :B)");
            let types = vec![tax.node_of(&class("A")).unwrap() as u64];
            let rows = closure(&tax, false, &s).unwrap().unwrap();
            Upper {
                tax,
                rows,
                types,
                probed: false,
                own: false,
                direct: Box::default(),
                bytes: 0,
            }
        })
        .collect();
    let before = meter.live();
    let (open, apart) = gaps(&low, &low_rows, &[], &uppers, &s).unwrap().unwrap();
    assert_eq!(open, [low.node_of(&class("A")).unwrap() as u32]);
    assert!(apart);
    assert_eq!(meter.live(), before + vec_bytes(&open));
    let before = meter.live();
    assert!(
        gaps(&low, &low_rows, &[u64::MAX], &uppers, &s)
            .unwrap()
            .is_none()
    );
    assert_eq!(meter.live(), before);
}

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

#[test]
fn an_inconsistent_fallback_takes_one_lower_bound() {
    // the Horn rules find x in two disjoint classes with the cover left out
    let axioms = ontology(&format!(
        "{COVER} ClassAssertion(:Neutron :x) DisjointClasses(:Neutron :Particle)"
    ));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (fallback, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..tight()
        },
    );
    assert!(!fallback.consistent && !fallback.complete && fallback.stats.dl_over_budget);
    let (out, sat) = classify(&rows, &tight());
    assert!(!out.consistent && out.complete && out.stats.bounds_certified);
    assert_eq!(out.consistency, Consistency::Inconsistent);
    // no upper bound of an inconsistent ontology has a model, so the call runs none
    assert_eq!(out.stats.bounds_runs, 1);
    assert!(sat.excluded().is_empty());
}

/// A class that only counting empties, beside unions that make the run that counts pass
/// a bound of one conclusion. The run then starts again without counting and leaves the
/// axioms that need counting out.
fn counted(extra: &str) -> Vec<Axiom> {
    use std::fmt::Write;
    let mut body = format!(
        "SubClassOf(:A ObjectMaxCardinality(2 :r :B)) SubClassOf(:A ObjectMinCardinality(3 :r :B))
         SubClassOf(:Y :U) SubClassOf(:Z :U) {extra}"
    );
    for i in 0..24 {
        write!(body, " SubClassOf(:X{i} ObjectUnionOf(:Y :Z))").unwrap();
    }
    ontology(&body)
}

/// Everything is a Q or an R and neither has an element, which only case analysis finds:
/// the lower bound that reads the union as owl:Thing has a model.
const NO_CASE: &str = "SubClassOf(owl:Thing ObjectUnionOf(:Q :R))
    SubClassOf(:Q owl:Nothing) SubClassOf(:R owl:Nothing)";

/// A bound of one conclusion on the run that counts, whose fallback is the run of Tier D
/// without counting.
fn uncounted() -> Limits {
    Limits {
        dl_work: Some(1),
        bounds: true,
        ..Limits::default()
    }
}

/// Classifies an ontology that needs counting on `sat` and checks that the run counts:
/// it leaves no axiom out and gives the answer of a saturation of its own.
fn counts_again(sat: &mut Saturation) {
    let axioms = ontology(
        "SubClassOf(:A ObjectMaxCardinality(2 :r :B)) SubClassOf(:A ObjectMinCardinality(3 :r :B))
         SubClassOf(:C :A) SubClassOf(:C :D)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        bounds: false,
        ..Limits::default()
    };
    let (reference, _) = classify(&rows, &limits);
    assert!(reference.complete && reference.consistent);
    assert!(reference.taxonomy.unsatisfiable().any(|c| *c == class("A")));
    let again = sat.classify(&rows, None, &limits).unwrap();
    assert!(again.complete && again.consistent && again.incomplete.is_empty());
    assert!(sat.excluded().is_empty(), "{:?}", sat.excluded());
    assert!(sat.dl_counted);
    assert_eq!(lines(&again.taxonomy), lines(&reference.taxonomy));
}

#[test]
fn an_inconsistent_fallback_beside_a_consistent_lower_bound_takes_a_run_of_tier_d() {
    let axioms = counted(NO_CASE);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..Limits::default()
        },
    );
    assert!(!reference.consistent && reference.complete);
    let (fallback, left) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..uncounted()
        },
    );
    assert!(!fallback.consistent && !fallback.complete && fallback.stats.dl_counting_over);
    assert!(!left.excluded().is_empty());
    for threads in [1, 4] {
        let (out, mut sat) = classify(
            &rows,
            &Limits {
                threads,
                ..uncounted()
            },
        );
        assert!(!out.consistent && out.complete && out.stats.bounds_certified);
        assert_eq!(out.consistency, Consistency::Inconsistent);
        // the lower bound, which has a model, and the run of Tier D on the axioms that
        // the fallback took
        assert_eq!(out.stats.bounds_runs, 2);
        assert!(sat.excluded().is_empty());
        assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
        // the run of Tier D went without counting, and the saturation that it leaves to
        // the caller counts in its next run
        assert!(!sat.no_counting);
        counts_again(&mut sat);
    }
}

/// A call of the bounds on the answer of a fallback, as the classifier makes it, with
/// the verdict that the caller names for the fallback. The second value is the runs that
/// the call started.
fn bounds_after(
    sat: &mut Saturation,
    rows: &[&K],
    limits: &Limits,
    fallback_consistent: bool,
) -> (Option<(bool, Taxonomy, Stats)>, usize) {
    let admitted = std::sync::Arc::new(AtomicUsize::new(0));
    let session = Session {
        limits,
        admitted: &admitted,
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let mut effort = Effort::default();
    let answer = super::classify(sat, rows, &session, 0, fallback_consistent, &mut effort).unwrap();
    (answer, effort.runs)
}

#[test]
fn a_run_of_tier_d_that_does_not_refute_a_fallback_declines() {
    // a run of Tier D that passes its bound gives no certificate
    let axioms = counted(NO_CASE);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (fallback, mut sat) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..uncounted()
        },
    );
    assert!(!fallback.consistent && !sat.excluded().is_empty());
    let left = sat.excluded().len();
    let (answer, runs) = bounds_after(
        &mut sat,
        &rows,
        &Limits {
            dl_attempt_work: Some(1),
            ..uncounted()
        },
        false,
    );
    assert!(answer.is_none());
    assert_eq!(runs, 2);
    // the fallback's answer stays, and the saturation counts in its next run
    assert_eq!(sat.excluded().len(), left);
    assert!(!sat.no_counting);
    counts_again(&mut sat);

    // a run of Tier D that finds a model of the axioms that the fallback took gives none
    // either, whatever verdict the caller names for the fallback
    let axioms = counted("");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (fallback, mut sat) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..uncounted()
        },
    );
    assert!(fallback.consistent && fallback.stats.dl_counting_over);
    assert!(!sat.excluded().is_empty());
    let left = sat.excluded().len();
    let (answer, runs) = bounds_after(&mut sat, &rows, &uncounted(), false);
    assert!(answer.is_none());
    assert_eq!(runs, 2);
    assert_eq!(sat.excluded().len(), left);
    assert!(!sat.no_counting);
    counts_again(&mut sat);
}

/// Assertions that make the rooted run of the whole ontology pass a small bound, beside a
/// corner of the terminology that only case analysis decides: a P is a Q or an R, and
/// either way an S, which no disjunct states by itself.
fn corner(extra: &str) -> Vec<Axiom> {
    use std::fmt::Write;
    let mut body = format!(
        "SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(ObjectIntersectionOf(:P :Q) :S)
         SubClassOf(ObjectIntersectionOf(:P :R) :S) SubClassOf(:Sub :P)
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
        // P and Sub, which every upper bound gives S and the lower bound does not
        assert_eq!(out.stats.bounds_settled, 2);
        assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
        assert_eq!(sat.realization(), whole.realization());
    }
}

/// The bounds that the runs of Tier D took since the last call, as
/// [`DL_WORK_LIMITS`] records them.
fn work_limits() -> Vec<(bool, bool, usize)> {
    DL_WORK_LIMITS.with(|t| std::mem::take(&mut *t.borrow_mut()))
}

#[test]
fn the_run_on_the_module_takes_the_settling_bound() {
    let axioms = corner("");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let rooted = Limits {
        dl_work: Some(16),
        bounds: true,
        threads: 1,
        ..Limits::default()
    };
    work_limits();
    let (out, _) = classify(&rows, &rooted);
    assert!(out.complete && out.stats.bounds_settled == 2);
    // the module's run neither counts nor is rooted, and it is the only such run
    assert_eq!(
        work_limits(),
        [(true, false, SETTLING_WORK_FACTOR * DL_ATTEMPT_FLOOR)]
    );
    // a bound that the caller set stays as it is
    let (out, _) = classify(
        &rows,
        &Limits {
            dl_attempt_work: Some(1 << 12),
            ..rooted.clone()
        },
    );
    assert!(out.complete);
    assert_eq!(work_limits(), [(true, false, 1 << 12)]);
    // and one that the module's run passes leaves the rows to the tableau
    let (out, _) = classify(
        &rows,
        &Limits {
            dl_attempt_work: Some(1),
            ..rooted
        },
    );
    assert!(out.complete && out.stats.bounds_certified && out.stats.bounds_tableau > 0);
    assert_eq!(work_limits(), [(true, false, 1)]);
}

#[test]
fn a_settling_run_that_counts_takes_the_settling_bound() {
    let axioms = ontology(
        "SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(:P ObjectComplementOf(:Q))
         SubClassOf(:R ObjectMinCardinality(3 :t :T)) SubClassOf(:S ObjectMaxCardinality(2 :t :T))
         SubClassOf(:Sub :P) SubClassOf(:Sub :S)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        bounds: false,
        threads: 1,
        ..Limits::default()
    };
    let run = |settling: bool, limits: &Limits| {
        work_limits();
        let mut s = Saturation::new();
        s.settling = settling;
        let out = s.classify(&rows, None, limits).unwrap();
        assert!(out.complete);
        assert!(out.taxonomy.is_unsatisfiable(&class("Sub")));
        assert!(!out.taxonomy.is_unsatisfiable(&class("P")));
        work_limits()
    };
    assert_eq!(run(false, &limits), [(false, true, DL_WORK_BOUND)]);
    assert_eq!(
        run(true, &limits),
        [(true, true, SETTLING_WORK_FACTOR * DL_WORK_BOUND)]
    );
    let set = Limits {
        dl_work: Some(1 << 14),
        ..limits
    };
    assert_eq!(run(true, &set), [(true, true, 1 << 14)]);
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

/// The answer under a bound that makes Tier D fall back is complete and equals the
/// answer of the run without a bound, at one and four threads under both expansions.
fn settled_as_whole_dl(body: &str) -> Classification {
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(reference.complete, "{body}");
    let mut last = None;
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
            assert!(out.complete && out.incomplete.is_empty(), "{body}");
            assert!(out.stats.bounds_certified, "{body}");
            assert_eq!(out.consistency, reference.consistency, "{body}");
            assert!(sat.excluded().is_empty());
            assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy), "{body}");
            assert_eq!(sat.realization(), whole.realization(), "{body}");
            for node in out.taxonomy.nodes() {
                assert!(node.classes.iter().all(|c| !guarded::ours(c.as_str())));
            }
            last = Some(out);
        }
    }
    last.unwrap()
}

#[test]
fn a_disjunct_that_a_disjointness_rules_out_leaves_the_other() {
    // i is a Q or an R and no Q, so it is an R and an S, which a lemma of the lower
    // bound states: P ⊓ P ⊑ R
    let out = settled_as_whole_dl(
        "SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(:P ObjectComplementOf(:Q))
         SubClassOf(:R :S) ClassAssertion(:P :i)",
    );
    assert!(out.taxonomy.is_subclass(&class("P"), &class("S")));
}

#[test]
fn the_disjuncts_that_are_left_give_their_common_class() {
    // e has something, so it is a Figure, a Kind, a Sort or a Lump. It is an Event,
    // which is disjoint from Figure and Lump, so it is a Kind or a Sort and a Type.
    let out = settled_as_whole_dl(
        "ObjectPropertyDomain(:has ObjectUnionOf(:Figure :Kind :Sort :Lump))
         SubClassOf(:Kind :Type) SubClassOf(:Sort :Type)
         DisjointClasses(:Event :Figure) DisjointClasses(:Event :Lump)
         ClassAssertion(:Event :e) ObjectPropertyAssertion(:has :e :o)
         SubClassOf(:Flood :Event) SubClassOf(:Flood ObjectSomeValuesFrom(:has :Water))",
    );
    assert!(out.taxonomy.is_subclass(&class("Flood"), &class("Type")));
    assert!(!out.taxonomy.is_subclass(&class("Flood"), &class("Kind")));
}

#[test]
fn picks_that_follow_one_another_settle_a_cascade() {
    // w is a Rank or a Value, and either has a function, whose holders are Additive,
    // Rank or Value. A pick of Value for the first union and of Rank for the second
    // makes w a Rank in every bound that picks by position.
    let out = settled_as_whole_dl(
        "ObjectPropertyDomain(:for ObjectUnionOf(:Rank :Value))
         ObjectPropertyDomain(:fun ObjectUnionOf(:Additive :Rank :Value))
         SubClassOf(:Rank ObjectSomeValuesFrom(:fun owl:Thing))
         SubClassOf(:Value ObjectSomeValuesFrom(:fun owl:Thing))
         ClassAssertion(:Weight :w) ObjectPropertyAssertion(:for :w :q)
         ClassAssertion(:Rank :r) ClassAssertion(:Value :v)",
    );
    assert!(out.stats.bounds_guarded > 0);
}

#[test]
fn a_universal_restriction_in_a_definition_has_another_pick() {
    // x is a Whole when its part y has only Sound pieces, which nothing states. The
    // upper bounds that read the restriction as owl:Thing make x a Whole, and the bound
    // that gives y a piece outside Sound does not.
    let out = settled_as_whole_dl(
        "EquivalentClasses(:Whole ObjectSomeValuesFrom(:part
             ObjectIntersectionOf(:Part ObjectAllValuesFrom(:piece :Sound))))
         SubClassOf(:Whole :Good)
         ClassAssertion(:Part :y) ObjectPropertyAssertion(:part :x :y)
         ClassAssertion(:Thing :x)",
    );
    assert!(out.stats.bounds_guarded > 0);
}

#[test]
fn a_successor_takes_the_exemptions_of_its_range() {
    // each wine is made from a grape, a grape is a sweet fruit, and a fruit is sweet
    // or not. The successor that the restriction makes is a grape by the range, so it
    // takes no pick of the union, and no pick of NonSweet is consistent for it.
    settled_as_whole_dl(
        "EquivalentClasses(:Fruit ObjectUnionOf(:Sweet :NonSweet)) DisjointClasses(:Sweet :NonSweet)
         SubClassOf(:Grape :Sweet) ObjectPropertyRange(:madeFrom :Grape)
         ObjectPropertyRange(:madeFromFruit :Fruit) SubObjectPropertyOf(:madeFrom :madeFromFruit)
         SubClassOf(:Wine ObjectMinCardinality(1 :madeFrom))
         SubClassOf(:Lemon :NonSweet) ClassAssertion(:Lemon :l) ClassAssertion(:Grape :g)
         ClassAssertion(:Wine :w)",
    );
}

#[test]
fn an_individual_without_a_name_takes_the_exemptions_of_its_classes() {
    // the individual without a name is a Male, so it takes no pick of the union
    settled_as_whole_dl(&format!("{SEXES} ClassAssertion(:Male _:someone)"));
}

#[test]
fn the_top_object_property_passes_where_a_union_keeps_it() {
    let keeps = |axiom: &str| {
        let axioms = ontology(axiom);
        union_keeps(&axioms[0].kind)
    };
    let top = "owl:topObjectProperty";
    assert!(keeps(&format!(
        "SubClassOf(:A ObjectSomeValuesFrom({top} :B))"
    )));
    assert!(keeps(&format!(
        "SubClassOf(:A ObjectMinCardinality(2 {top} :B))"
    )));
    assert!(keeps(&format!(
        "SubClassOf(ObjectAllValuesFrom({top} :B) :A)"
    )));
    assert!(keeps(&format!(
        "SubClassOf(ObjectMaxCardinality(1 {top} :B) :A)"
    )));
    assert!(keeps(&format!("SubObjectPropertyOf(:r {top})")));
    // a declaration of the property states nothing of an interpretation
    assert!(keeps(&format!("Declaration(ObjectProperty({top}))")));
    assert!(keeps(&format!(
        "ClassAssertion(ObjectSomeValuesFrom({top} :B) :a)"
    )));
    assert!(keeps(&format!(
        "DisjointClasses(:A ObjectAllValuesFrom({top} :B))"
    )));
    assert!(!keeps(&format!(
        "SubClassOf(ObjectSomeValuesFrom({top} :B) :A)"
    )));
    assert!(!keeps(&format!(
        "SubClassOf(:A ObjectAllValuesFrom({top} :B))"
    )));
    assert!(!keeps(&format!(
        "SubClassOf(:A ObjectMaxCardinality(1 {top} :B))"
    )));
    assert!(!keeps(&format!(
        "SubClassOf(:A ObjectComplementOf(ObjectSomeValuesFrom({top} :B)))"
    )));
    assert!(!keeps(&format!(
        "EquivalentClasses(:A ObjectSomeValuesFrom({top} :B))"
    )));
    assert!(!keeps(&format!("SubObjectPropertyOf({top} :r)")));
    assert!(!keeps(&format!("ObjectPropertyDomain({top} :A)")));
    assert!(!keeps(&format!(
        "SubClassOf(:A ObjectExactCardinality(1 {top} :B))"
    )));
}

#[test]
fn a_module_beside_the_top_object_property_is_read_where_a_union_keeps_it() {
    let rooted = Limits {
        dl_work: Some(16),
        bounds: true,
        ..Limits::default()
    };
    // an inclusion of a property in the top object property holds in every
    // interpretation, so a disjoint union of two models of the ontology is one
    let axioms = corner("SubObjectPropertyOf(:next owl:topObjectProperty)");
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
    let (out, sat) = classify(&rows, &rooted);
    assert!(out.complete && out.stats.bounds_certified && out.stats.bounds_settled > 0);
    assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
    assert_eq!(sat.realization(), whole.realization());
    // on the left an existential restriction over the top object property reaches from
    // one part of the union into the other, and the module then settles no class
    let axioms = corner("SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :Item) :T)");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &rooted);
    assert!(out.stats.bounds_settled == 0);
}

#[test]
fn types_that_the_bounds_leave_apart_settle_via_sroiq_tableau() {
    // i is a Q or an R, and only case analysis gives it S: every upper bound has i in
    // S, no lower bound does; the SROIQ(D) full-ontology tableau settles S(i) and
    // matches whole-ontology DL saturation.
    let axioms = ontology(
        "SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(ObjectIntersectionOf(:P :Q) :S)
         SubClassOf(ObjectIntersectionOf(:P :R) :S) ClassAssertion(:P :i)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..Limits::default()
        },
    );
    assert!(reference.complete);
    let types = whole.realization().unwrap().types;
    let (_, of_i) = types
        .iter()
        .find(|(i, _)| i.as_str() == "urn:bounds:i")
        .unwrap();
    assert!(of_i.contains(&class("S")));
    for threads in [1, 4] {
        let (out, sat) = classify(&rows, &Limits { threads, ..tight() });
        assert!(out.complete && out.stats.bounds_certified && out.stats.bounds_tableau > 0);
        assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
        assert_eq!(sat.realization(), whole.realization());
    }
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
            unions: 0,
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

/// SplitMix64, so that a seed names the same ontology on every host.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// Small ontologies of ALCHOIQ in functional-style syntax: a told hierarchy, unions,
/// complements and universal restrictions, a role hierarchy with inverses, nominals and
/// qualified number restrictions up to two, over a few assertions.
struct Alchoiq {
    rng: Rng,
    classes: usize,
    roles: usize,
    individuals: usize,
}

impl Alchoiq {
    fn new(seed: u64) -> Self {
        let mut rng = Rng(seed ^ 0xB0D5_0F0A_11C4_01E5);
        Alchoiq {
            classes: 4 + rng.below(5),
            roles: 1 + rng.below(3),
            individuals: rng.below(4),
            rng,
        }
    }

    fn class(&mut self) -> String {
        format!(":C{}", self.rng.below(self.classes))
    }

    fn role(&mut self) -> String {
        let r = format!(":r{}", self.rng.below(self.roles));
        if self.rng.chance(25) {
            format!("ObjectInverseOf({r})")
        } else {
            r
        }
    }

    fn individual(&mut self) -> String {
        format!(":i{}", self.rng.below(self.individuals.max(1)))
    }

    /// An expression for the right of an inclusion.
    fn expr(&mut self, depth: usize) -> String {
        if depth == 0 {
            return self.class();
        }
        match self.rng.below(14) {
            0..=2 => format!(
                "ObjectUnionOf({} {})",
                self.expr(depth - 1),
                self.expr(depth - 1)
            ),
            3 | 4 => format!(
                "ObjectSomeValuesFrom({} {})",
                self.role(),
                self.expr(depth - 1)
            ),
            5 => format!(
                "ObjectAllValuesFrom({} {})",
                self.role(),
                self.expr(depth - 1)
            ),
            6 => format!(
                "ObjectIntersectionOf({} {})",
                self.expr(depth - 1),
                self.expr(depth - 1)
            ),
            7 => format!("ObjectComplementOf({})", self.class()),
            8 => format!(
                "ObjectMaxCardinality({} {} {})",
                1 + self.rng.below(2),
                self.role(),
                self.class()
            ),
            9 => format!(
                "ObjectMinCardinality({} {} {})",
                1 + self.rng.below(2),
                self.role(),
                self.class()
            ),
            10 if self.individuals > 0 => {
                if self.rng.chance(50) {
                    format!("ObjectOneOf({} {})", self.individual(), self.individual())
                } else {
                    format!("ObjectHasValue({} {})", self.role(), self.individual())
                }
            }
            _ => self.class(),
        }
    }

    /// An expression for the left of an inclusion.
    fn left(&mut self) -> String {
        match self.rng.below(10) {
            0 | 1 => format!("ObjectSomeValuesFrom({} {})", self.role(), self.class()),
            2 | 3 => format!("ObjectIntersectionOf({} {})", self.class(), self.class()),
            4 => format!("ObjectUnionOf({} {})", self.class(), self.class()),
            5 => format!("ObjectAllValuesFrom({} {})", self.role(), self.class()),
            6 => format!("ObjectMinCardinality(2 {} {})", self.role(), self.class()),
            _ => self.class(),
        }
    }

    fn axiom(&mut self) -> String {
        match self.rng.below(20) {
            0..=4 => format!("SubClassOf({} {})", self.class(), self.class()),
            5..=8 => format!("SubClassOf({} {})", self.class(), self.expr(2)),
            9 | 10 => format!("SubClassOf({} {})", self.left(), self.class()),
            11 | 12 => format!(
                "EquivalentClasses({} ObjectUnionOf({} {}))",
                self.class(),
                self.class(),
                self.class()
            ),
            13 => format!("DisjointClasses({} {})", self.class(), self.class()),
            14 => format!(
                "SubObjectPropertyOf(:r{} :r{})",
                self.rng.below(self.roles),
                self.rng.below(self.roles)
            ),
            15 => {
                let kind = if self.rng.chance(50) {
                    "Domain"
                } else {
                    "Range"
                };
                format!(
                    "ObjectProperty{kind}(:r{} {})",
                    self.rng.below(self.roles),
                    self.class()
                )
            }
            16 | 17 if self.individuals > 0 => {
                format!("ClassAssertion({} {})", self.expr(1), self.individual())
            }
            18 if self.individuals > 0 => format!(
                "ObjectPropertyAssertion(:r{} {} {})",
                self.rng.below(self.roles),
                self.individual(),
                self.individual()
            ),
            _ => format!("SubClassOf({} {})", self.class(), self.expr(1)),
        }
    }

    fn body(&mut self) -> String {
        let n = 6 + self.rng.below(12);
        let mut body = String::new();
        for c in 0..self.classes {
            body.push_str(&format!("Declaration(Class(:C{c})) "));
        }
        for _ in 0..n {
            body.push_str(&self.axiom());
            body.push(' ');
        }
        body
    }
}

/// A ring of assertions that takes the rooted run of the whole ontology past a small
/// bound and that no module of the terminology reaches.
fn ring(body: &mut String) {
    use std::fmt::Write;
    body.push_str("SubClassOf(:Item ObjectSomeValuesFrom(:next :Item))");
    for i in 0..24 {
        write!(
            body,
            " ClassAssertion(:Item :ring{i}) ObjectPropertyAssertion(:next :ring{i} :ring{})",
            (i + 1) % 24
        )
        .unwrap();
    }
}

/// What the seeded comparison met, for the floors that keep it from passing on nothing.
#[derive(Debug, Default)]
struct Met {
    /// ontologies whose reference run is complete
    compared: usize,
    /// answers that the bounds certified, each equal to the reference
    certified: usize,
    /// certified answers with classes settled by a run of Tier D on their module
    module: usize,
    /// certified answers of an inconsistent ontology
    inconsistent: usize,
    /// fallbacks whose bounds declined
    declined: usize,
    /// complete answers that needed no bounds
    plain: usize,
    /// certified answers that used a guarded upper bound
    guarded: usize,
    /// certified answers with a split upper bound
    split: usize,
    /// certified answers whose open classes the tableau settled
    tableau: usize,
}

/// Every complete answer under `limits` equals the complete answer of the run without a
/// bound on Tier D and without the Horn bounds: consistency, taxonomy and realization.
fn differential(seed: u64, body: &str, limits: &Limits, met: &mut Met) {
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    if !reference.complete {
        return;
    }
    met.compared += 1;
    let (out, sat) = classify(&rows, limits);
    if !out.complete {
        assert!(!out.stats.bounds_certified, "seed {seed}: {body}");
        met.declined += usize::from(out.stats.bounds_runs > 0);
        return;
    }
    assert_eq!(out.consistent, reference.consistent, "seed {seed}: {body}");
    assert_eq!(
        out.consistency, reference.consistency,
        "seed {seed}: {body}"
    );
    assert_eq!(
        lines(&out.taxonomy),
        lines(&reference.taxonomy),
        "seed {seed}: {body}"
    );
    assert_eq!(
        sat.realization(),
        whole.realization(),
        "seed {seed}: {body}"
    );
    if out.stats.bounds_certified {
        assert!(out.incomplete.is_empty() && sat.excluded().is_empty());
        met.certified += 1;
        met.module += usize::from(out.stats.bounds_settled > 0);
        met.inconsistent += usize::from(!out.consistent);
        met.guarded += usize::from(out.stats.bounds_guarded > 0);
        met.split += usize::from(out.stats.bounds_split > 0);
        met.tableau += usize::from(out.stats.bounds_tableau > 0);
    } else {
        met.plain += 1;
    }
}

/// Individuals that take different disjuncts of a cover and that are the members of an
/// enumeration, beside a functional property with a named value, so that no pick of a
/// disjunct is consistent for every element and the guarded bounds answer.
fn split(rng: &mut Rng, classes: usize, body: &mut String) {
    use std::fmt::Write;
    let class = |rng: &mut Rng| format!(":C{}", rng.below(classes));
    let (cover, kind) = (class(rng), class(rng));
    write!(
        body,
        " SubClassOf({cover} ObjectUnionOf(:Left :Right)) DisjointClasses(:Left :Right)
         ClassAssertion({cover} :s0) ClassAssertion(:Left :s0)
         ClassAssertion({cover} :s1) ClassAssertion(:Right :s1)
         EquivalentClasses(:Mode ObjectOneOf(:s0 :s1 :s2)) DifferentIndividuals(:s0 :s1 :s2)
         ClassAssertion({kind} :s2)"
    )
    .unwrap();
    if rng.chance(60) {
        write!(
            body,
            " SubClassOf({} ObjectSomeValuesFrom(:mode :Mode)) FunctionalObjectProperty(:mode)
             ObjectPropertyAssertion(:mode :s0 :s1) ObjectPropertyAssertion(:mode :s2 :s0)",
            class(rng)
        )
        .unwrap();
    }
    if rng.chance(50) {
        write!(
            body,
            " EquivalentClasses(:Rest ObjectIntersectionOf({} ObjectComplementOf(:Left)))",
            class(rng)
        )
        .unwrap();
    }
    if rng.chance(40) {
        write!(
            body,
            " SubClassOf({} ObjectAllValuesFrom(:mode ObjectUnionOf(:Left :Right)))",
            class(rng)
        )
        .unwrap();
    }
}

/// The shapes that the bounds of item 1745 read, over classes and properties of their
/// own that a few axioms tie to the generated ones: unions in the domain of a property
/// whose disjuncts make another union apply, a told disjointness that rules a disjunct
/// out, a range that types the successors of a restriction, a definition with a
/// universal restriction, a union under an existential restriction under a universal
/// one, a restriction to an individual, an individual without a name and the top and
/// bottom object properties.
fn shaped(rng: &mut Rng, classes: usize, body: &mut String) {
    use std::fmt::Write;
    let class = |rng: &mut Rng| format!(":C{}", rng.below(classes));
    write!(
        body,
        " ObjectPropertyDomain(:sp ObjectUnionOf(:Sa :Sb))
         ObjectPropertyAssertion(:sp :t0 :t1) ClassAssertion({} :t0)
         SubClassOf(:Sa {}) SubClassOf(:Sb {})",
        class(rng),
        class(rng),
        class(rng)
    )
    .unwrap();
    if rng.chance(60) {
        write!(
            body,
            " ObjectPropertyDomain(:sq ObjectUnionOf(:Sb :Sc :Sd))
             SubClassOf(:Sa ObjectSomeValuesFrom(:sq owl:Thing))
             SubClassOf(:Sb ObjectSomeValuesFrom(:sq owl:Thing))"
        )
        .unwrap();
    }
    if rng.chance(50) {
        write!(
            body,
            " DisjointClasses(:Sa :Event) ClassAssertion(:Event :t3)
             ObjectPropertyAssertion(:sp :t3 :t1)"
        )
        .unwrap();
    }
    if rng.chance(40) {
        write!(body, " DisjointClasses(:Sc {})", class(rng)).unwrap();
    }
    if rng.chance(50) {
        write!(
            body,
            " ObjectPropertyRange(:sr :Sweet) SubClassOf(:Sweet :Fruit)
             EquivalentClasses(:Fruit ObjectUnionOf(:Sweet :Sour)) DisjointClasses(:Sweet :Sour)
             SubClassOf({} ObjectMinCardinality(1 :sr)) ClassAssertion(:Sour :t4)",
            class(rng)
        )
        .unwrap();
    }
    if rng.chance(50) {
        write!(
            body,
            " EquivalentClasses(:Whole ObjectSomeValuesFrom(:sp
                 ObjectIntersectionOf(:Part ObjectAllValuesFrom(:piece :Sound))))
             ClassAssertion(:Part :t1) SubClassOf(:Whole {})",
            class(rng)
        )
        .unwrap();
    }
    if rng.chance(40) {
        write!(
            body,
            " EquivalentClasses(:Each ObjectIntersectionOf({} ObjectAllValuesFrom(:piece :Sound)))
             SubClassOf(:Each {})",
            class(rng),
            class(rng)
        )
        .unwrap();
    }
    if rng.chance(40) {
        write!(
            body,
            " SubClassOf({} ObjectAllValuesFrom(:sp
                 ObjectSomeValuesFrom(:st ObjectUnionOf(:Sa :Event))))
             FunctionalObjectProperty(:st) ObjectPropertyAssertion(:st :t1 :t2)
             ClassAssertion(:Sa :t2)",
            class(rng)
        )
        .unwrap();
    }
    if rng.chance(40) {
        write!(
            body,
            " SubClassOf({} ObjectHasValue(:sv :t5)) ObjectPropertyRange(:sv :Sb)
             ClassAssertion(:Named :t5)",
            class(rng)
        )
        .unwrap();
    }
    if rng.chance(30) {
        write!(body, " ClassAssertion({} _:unnamed)", class(rng)).unwrap();
    }
    if rng.chance(30) {
        write!(
            body,
            " SubClassOf({} ObjectSomeValuesFrom(owl:topObjectProperty :Sd))",
            class(rng)
        )
        .unwrap();
    }
    if rng.chance(15) {
        write!(
            body,
            " SubClassOf({} ObjectAllValuesFrom(owl:bottomObjectProperty :Sd))",
            class(rng)
        )
        .unwrap();
    }
    if rng.chance(10) {
        write!(
            body,
            " SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :Sd) {})",
            class(rng)
        )
        .unwrap();
    }
}

#[test]
fn seeded_alchoiq_answers_match_the_unbounded_run() {
    let seeds: u64 = std::env::var("SPARKLES_BOUNDS_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    // the rooted run falls back at once, and the bounds read the whole ontology
    let mut at_once = Met::default();
    // the rooted run of the whole ontology passes a small bound that a module's run fits
    let mut rooted = Met::default();
    // individuals split a cover and an enumeration, so that the guarded bounds answer
    let mut parted = Met::default();
    // the shapes of `shaped`, where the rooted run falls back at once and where a
    // module's run settles the open classes
    let mut formed = Met::default();
    let mut formed_rooted = Met::default();
    for seed in 0..seeds {
        let mut generator = Alchoiq::new(seed);
        let mut body = generator.body();
        let mut with = body.clone();
        split(&mut generator.rng, generator.classes, &mut with);
        let mut form = body.clone();
        shaped(&mut generator.rng, generator.classes, &mut form);
        let threads = if seed % 8 == 0 { 4 } else { 1 };
        let expansion = if seed % 3 == 0 {
            Expansion::Eager
        } else {
            Expansion::Cautious
        };
        differential(
            seed,
            &body,
            &Limits {
                threads,
                expansion,
                ..tight()
            },
            &mut at_once,
        );
        differential(
            seed,
            &with,
            &Limits {
                threads,
                expansion,
                ..tight()
            },
            &mut parted,
        );
        differential(
            seed,
            &form,
            &Limits {
                threads,
                expansion,
                ..tight()
            },
            &mut formed,
        );
        ring(&mut form);
        differential(
            seed,
            &form,
            &Limits {
                threads,
                expansion,
                dl_work: Some(48),
                bounds: true,
                ..Limits::default()
            },
            &mut formed_rooted,
        );
        ring(&mut body);
        differential(
            seed,
            &body,
            &Limits {
                threads,
                expansion,
                dl_work: Some(48),
                bounds: true,
                ..Limits::default()
            },
            &mut rooted,
        );
    }
    if std::env::var_os("SPARKLES_BOUNDS_STATS").is_some() {
        eprintln!(
            "seeds={seeds} at_once={at_once:?} rooted={rooted:?} parted={parted:?} \
             formed={formed:?} formed_rooted={formed_rooted:?}"
        );
    }
    // the floors keep the comparison from passing on nothing
    if seeds >= 300 {
        assert!(at_once.certified >= 240, "{at_once:?}");
        assert!(at_once.inconsistent >= 15, "{at_once:?}");
        assert!(at_once.declined <= 10, "{at_once:?}");
        assert!(at_once.guarded >= 15, "{at_once:?}");
        assert!(at_once.split >= 30, "{at_once:?}");
        assert!(at_once.tableau >= 10, "{at_once:?}");
        assert!(rooted.certified >= 200, "{rooted:?}");
        assert!(rooted.module >= 5, "{rooted:?}");
        assert!(rooted.guarded >= 20, "{rooted:?}");
        assert!(parted.certified >= 200, "{parted:?}");
        assert!(parted.guarded >= 100, "{parted:?}");
        assert!(parted.inconsistent >= 40, "{parted:?}");
        assert!(formed.certified >= 100, "{formed:?}");
        assert!(formed.guarded >= 20, "{formed:?}");
        assert!(formed_rooted.certified >= 100, "{formed_rooted:?}");
    }
}

#[test]
fn the_common_superclasses_are_metered_and_stop() {
    let axioms = ontology(
        "SubClassOf(:A :P) SubClassOf(:B :P) SubClassOf(:P :Q)
         SubClassOf(:X ObjectUnionOf(:A :B))",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &Limits::default());
    let tax = &out.taxonomy;
    let union: BTreeSet<C> = [C::Class(class("A")), C::Class(class("B"))].into();
    let free = Limits::default();
    let open = Meter::new(None);
    let whole = Scratch {
        meter: &open,
        limits: &free,
        work: Cell::new(0),
    };
    let above = closure(tax, false, &whole).unwrap().unwrap();
    // the read of one union under `limits`, an admission and the work spent before it
    let read = |limits: &Limits, admit: bool, work: usize| {
        let accept = move |_| admit;
        let meter = Meter::new(Some(&accept));
        let s = Scratch {
            meter: &meter,
            limits,
            work: Cell::new(work),
        };
        let common = Common {
            tax,
            rows: &above,
            names: &[],
            types: &[],
            s: &s,
            stopped: RefCell::new(None),
        };
        let found = common.of(&union);
        // the row in hand is given back on every way out
        assert_eq!(meter.live(), 0);
        let stopped = common.stopped.borrow_mut().take();
        // the rewrite of the trigger spends one unit before it reads the union
        s.work.set(work.saturating_sub(1));
        let trigger = [rows[3]];
        let bound = variant(&trigger, false, 0, Some(&common), &s);
        (found, stopped, bound)
    };

    // P is the least class above both disjuncts, and Q above it adds nothing
    let (found, stopped, bound) = read(&free, true, 0);
    assert_eq!(found, Some(C::Class(class("P"))));
    assert!(stopped.is_none());
    let (made, _) = bound.unwrap().unwrap();
    assert_eq!(
        made.into_iter().collect::<BTreeSet<_>>(),
        kinds("SubClassOf(:X :P)")
    );

    // a cancellation reaches the rewrite's caller from the first poll of the read
    let cancelled = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    let (found, stopped, bound) = read(&cancelled, true, RANGE_POLL_STEP - 1);
    assert!(found.is_none() && matches!(stopped, Some(Error::Cancelled)));
    assert!(matches!(bound, Err(Error::Cancelled)));
    let late = Limits {
        deadline: Some(Instant::now()),
        ..Limits::default()
    };
    let (found, stopped, bound) = read(&late, true, RANGE_POLL_STEP - 1);
    assert!(found.is_none() && matches!(stopped, Some(Error::Timeout)));
    assert!(matches!(bound, Err(Error::Timeout)));

    // the row in hand is admitted before it is copied
    let (found, stopped, bound) = read(&free, false, 0);
    assert!(found.is_none() && matches!(stopped, Some(Error::Memory { .. })));
    assert!(matches!(bound, Err(Error::Memory { .. })));

    // past the bound on rows the union stays open and the bound declines
    let (found, stopped, bound) = read(&free, true, ROW_WORK);
    assert!(found.is_none() && stopped.is_none());
    assert!(matches!(bound, Ok(None)));
}

/// The answer under a bound that makes Tier D fall back equals the answer of the run
/// without a bound, at one and four threads under both expansions, and uses a guarded
/// upper bound.
fn guarded_matches_whole_dl(body: &str) -> Classification {
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(reference.complete, "{body}");
    let (fallback, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..tight()
        },
    );
    assert!(!fallback.complete && fallback.stats.dl_over_budget);
    let mut last = None;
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
            assert!(out.complete && out.incomplete.is_empty(), "{body}");
            assert!(out.stats.bounds_certified && out.stats.bounds_guarded > 0);
            assert_eq!(out.consistency, reference.consistency);
            assert!(sat.excluded().is_empty());
            assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
            assert_eq!(sat.realization(), whole.realization());
            // the classes that the bound makes up stay out of the answer
            for node in out.taxonomy.nodes() {
                assert!(node.classes.iter().all(|c| !guarded::ours(c.as_str())));
            }
            last = Some(out);
        }
    }
    last.unwrap()
}

const SEXES: &str = "SubClassOf(:Person ObjectUnionOf(:Male :Female))
    DisjointClasses(:Male :Female) SubClassOf(:Male :Animal) SubClassOf(:Female :Animal)
    SubClassOf(:Father :Male) SubClassOf(:Mother :Female) SubClassOf(:Parent :Person)
    ClassAssertion(:Person :adam) ClassAssertion(:Male :adam)
    ClassAssertion(:Person :eve) ClassAssertion(:Female :eve)
    ClassAssertion(:Parent :kim)";

#[test]
fn individuals_that_split_a_union_take_a_guarded_bound() {
    // no pick of Male or Female is consistent for adam and eve at once
    let out = guarded_matches_whole_dl(SEXES);
    assert!(out.taxonomy.is_subclass(&class("Person"), &class("Animal")));
    assert_eq!(out.stats.bounds_settled, 0);
}

#[test]
fn the_members_of_an_enumeration_keep_themselves() {
    // an upper bound that makes every colour red contradicts their difference, and the
    // class takes the type that the lower bound proved of every member
    let out = guarded_matches_whole_dl(
        "EquivalentClasses(:Colour ObjectOneOf(:red :green :blue))
         DifferentIndividuals(:red :green :blue)
         ClassAssertion(:Hue :red) ClassAssertion(:Hue :green) ClassAssertion(:Hue :blue)
         SubClassOf(:Paint ObjectSomeValuesFrom(:has :Colour))
         SubClassOf(ObjectSomeValuesFrom(:has :Hue) :Tinted)
         ClassAssertion(:Paint :tin)",
    );
    assert!(out.taxonomy.is_subclass(&class("Colour"), &class("Hue")));
    assert!(out.taxonomy.is_subclass(&class("Paint"), &class("Tinted")));
}

#[test]
fn a_complement_on_the_left_exempts_what_it_excludes() {
    // Idle is a Machine that is not Busy, and lathe is Busy, so the clause
    // Machine ⊑ Busy ⊔ Idle holds of lathe without a pick
    let out = guarded_matches_whole_dl(
        "EquivalentClasses(:Idle ObjectIntersectionOf(:Machine ObjectComplementOf(:Busy)))
         SubClassOf(:Busy :Active) SubClassOf(:Idle :Passive)
         DisjointClasses(:Active :Passive) SubClassOf(:Press :Machine)
         ClassAssertion(:Machine :lathe) ClassAssertion(:Busy :lathe)
         ClassAssertion(:Idle :saw) ClassAssertion(:Press :press)",
    );
    assert!(out.taxonomy.is_subclass(&class("Idle"), &class("Passive")));
}

#[test]
fn a_named_successor_exempts_a_restriction() {
    // each wine has one colour, a wine is asserted of each colour, and the colours
    // differ, so a successor that a restriction makes cannot be either colour for both
    guarded_matches_whole_dl(
        "EquivalentClasses(:Colour ObjectOneOf(:red :white)) DifferentIndividuals(:red :white)
         SubClassOf(:Wine ObjectSomeValuesFrom(:colour :Colour))
         FunctionalObjectProperty(:colour)
         SubClassOf(:Merlot :Wine) SubClassOf(:Merlot ObjectHasValue(:colour :red))
         ClassAssertion(:Wine :w1) ObjectPropertyAssertion(:colour :w1 :white)
         ClassAssertion(:Merlot :w2) ClassAssertion(:Wine :w3)",
    );
}

#[test]
fn a_universal_restriction_states_its_union_of_the_successor() {
    // the union is about the parts, which are an Arm and a Leg
    guarded_matches_whole_dl(
        "SubClassOf(:Body ObjectAllValuesFrom(:part ObjectUnionOf(:Arm :Leg)))
         DisjointClasses(:Arm :Leg) SubClassOf(:Arm :Limb) SubClassOf(:Leg :Limb)
         ClassAssertion(:Body :b) ObjectPropertyAssertion(:part :b :a) ClassAssertion(:Arm :a)
         ObjectPropertyAssertion(:part :b :l) ClassAssertion(:Leg :l)",
    );
}

#[test]
fn a_part_of_unknown_kind_takes_the_common_type() {
    // x is an Arm or a Leg, so it is a Limb, which the refined lower bound proves and
    // the guarded bounds do not exceed
    let axioms = ontology(
        "SubClassOf(:Body ObjectAllValuesFrom(:part ObjectUnionOf(:Arm :Leg)))
         DisjointClasses(:Arm :Leg) SubClassOf(:Arm :Limb) SubClassOf(:Leg :Limb)
         ClassAssertion(:Body :b) ObjectPropertyAssertion(:part :b :a) ClassAssertion(:Arm :a)
         ObjectPropertyAssertion(:part :b :l) ClassAssertion(:Leg :l)
         ObjectPropertyAssertion(:part :b :x)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, sat) = classify(&rows, &tight());
    assert!(out.complete && out.stats.bounds_certified && out.stats.bounds_guarded > 0);
    let types = sat.realization().unwrap().types;
    let of = |name: &str| -> Vec<&str> {
        types
            .iter()
            .find(|(i, _)| i.as_str() == format!("urn:bounds:{name}"))
            .map(|(_, cs)| cs.iter().map(Class::as_str).collect())
            .unwrap()
    };
    assert_eq!(
        of("x"),
        ["http://www.w3.org/2002/07/owl#Thing", "urn:bounds:Limb"]
    );
    assert_eq!(
        of("a"),
        [
            "http://www.w3.org/2002/07/owl#Thing",
            "urn:bounds:Arm",
            "urn:bounds:Limb"
        ]
    );
}

#[test]
fn an_individual_without_a_name_takes_every_pick() {
    guarded_matches_whole_dl(&format!(
        "{SEXES} ClassAssertion(:Parent _:someone) ObjectPropertyAssertion(:knows :adam _:someone)"
    ));
}

#[test]
fn values_of_an_enumerated_data_range_take_their_own_pick() {
    // one pick of a value for every element contradicts the other value
    let axioms = ontology(
        "DataPropertyRange(:state DataOneOf(\"off\" \"on\"))
         SubClassOf(DataHasValue(:state \"on\") :Live)
         SubClassOf(:Switch DataSomeValuesFrom(:state rdfs:Literal))
         SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(:Q :S) SubClassOf(:R :S)
         ClassAssertion(:Switch :s1) DataPropertyAssertion(:state :s1 \"on\")
         ClassAssertion(:Switch :s2) DataPropertyAssertion(:state :s2 \"off\")
         ClassAssertion(:P :p)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    for threads in [1, 4] {
        let (out, sat) = classify(&rows, &Limits { threads, ..tight() });
        if !out.complete {
            // a run of the Horn rules that leaves the data range out gives no bound
            assert!(!out.stats.bounds_certified);
            continue;
        }
        assert!(out.stats.bounds_certified && out.stats.bounds_guarded > 0);
        assert_eq!(out.consistency, Consistency::Consistent);
        assert!(out.taxonomy.is_subclass(&class("P"), &class("S")));
        let types = sat.realization().unwrap().types;
        let of = |name: &str| -> Vec<&str> {
            types
                .iter()
                .find(|(i, _)| i.as_str() == format!("urn:bounds:{name}"))
                .map(|(_, cs)| cs.iter().map(Class::as_str).collect())
                .unwrap()
        };
        assert!(of("s1").contains(&"urn:bounds:Live"));
        assert!(!of("s2").contains(&"urn:bounds:Live"));
        assert!(of("p").contains(&"urn:bounds:S"));
    }
}

#[test]
fn a_value_of_an_enumerated_data_range_keeps_its_pick_in_every_bound() {
    // s1 is on and s2 is off, so each takes the pick of its value in the bound of every
    // pick, and a bound that moved a value's pick on with its own would have no model
    let axioms = ontology(
        "DataPropertyRange(:state DataOneOf(\"off\" \"on\"))
         SubClassOf(DataHasValue(:state \"on\") :Live)
         ClassAssertion(:Switch :s1) DataPropertyAssertion(:state :s1 \"on\")
         ClassAssertion(:Switch :s2) DataPropertyAssertion(:state :s2 \"off\")
         ClassAssertion(:Switch :s3)",
    );
    let free = Limits::default();
    let open = Meter::new(None);
    let s = Scratch {
        meter: &open,
        limits: &free,
        work: Cell::new(0),
    };
    let admitted = std::sync::Arc::new(AtomicUsize::new(0));
    let session = Session {
        limits: &free,
        admitted: &admitted,
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let mut base: Vec<&K> = Vec::new();
    let mut triggers: Vec<&K> = Vec::new();
    let mut named = BTreeSet::new();
    for ax in axioms.iter().map(|a| &a.kind) {
        if !logical(ax) {
            continue;
        }
        visit_axiom_entities(ax, &mut |e| {
            if let EntityRef::NamedIndividual(n) = e {
                named.insert(n);
            }
            Ok::<(), Error>(())
        })
        .unwrap();
        if dl::is_horn_polled(ax, &mut || Ok::<(), Error>(())).unwrap() {
            base.push(ax);
        } else {
            triggers.push(ax);
        }
    }
    let individuals: Vec<&NamedIndividual> = named.into_iter().collect();
    // the enumeration is the one axiom that is not Horn, and its values are in the
    // order of their picks
    let [K::DataPropertyRange(_, DataRange::OneOf(values))] = triggers.as_slice() else {
        panic!("{triggers:?}");
    };
    let values: Vec<_> = values.iter().collect();
    let (lower, _) = variant(&triggers, false, 0, None, &s).unwrap().unwrap();
    let mut clauses = guarded::clauses(&triggers, guarded::Deep::Nested, &s)
        .unwrap()
        .unwrap();
    let witness = guarded::witnesses(&mut clauses, &s).unwrap().unwrap();
    let plain: Vec<&K> = base.iter().copied().chain(lower.iter()).collect();
    let with: Vec<&K> = plain
        .iter()
        .copied()
        .chain(clauses.horn.iter())
        .chain(witness.iter())
        .collect();
    let mut runs = 0;
    let (sat, consistent, tax, _) = component(&session, &with, 0, true, true, &mut runs)
        .unwrap()
        .unwrap();
    assert!(consistent);
    let found = types(&sat, &tax, &individuals, false, &s).unwrap().unwrap();
    let rows = closure(&tax, false, &s).unwrap().unwrap();
    let profiles = guarded::profiles(
        &plain,
        &triggers,
        &tax,
        &rows,
        &found,
        individuals.len(),
        true,
        &clauses,
        &[],
        &[],
        &[],
        &[],
        &s,
    )
    .unwrap()
    .unwrap();
    let fixed = guarded::fixed(
        &plain,
        &witness,
        &clauses,
        &profiles,
        &tax,
        rows.bottom as usize,
        &individuals,
        &[],
        None,
        &[],
        true,
        &s,
    )
    .unwrap()
    .unwrap();
    for pick in 0..GUARDED + AVOIDING {
        let (owned, width) = guarded::assigned(
            &plain,
            &triggers,
            &clauses,
            &profiles,
            &tax,
            &rows,
            &individuals,
            &found,
            None,
            pick,
            None,
            None,
            &s,
        )
        .unwrap()
        .unwrap();
        assert_eq!(width, 2);
        // the guard of a pick states the value of that pick, in the bound of any pick
        let mut guards = 0;
        for k in &owned {
            let K::SubClassOf(C::Class(guard), C::DataAllValuesFrom(_, DataRange::OneOf(vs))) = k
            else {
                continue;
            };
            let (_, at) = guard.as_str().rsplit_once('.').unwrap();
            let value = values[at.parse::<usize>().unwrap() % values.len()];
            assert_eq!(vs.iter().collect::<Vec<_>>(), [value], "pick {pick}: {k:?}");
            guards += 1;
        }
        // the picks of the two values, which s1 and s2 take, and the bound's own for s3
        // when it names neither
        assert!((2..=3).contains(&guards), "pick {pick}: {owned:?}");
        let bound: Vec<&K> = fixed
            .kept
            .iter()
            .copied()
            .chain(fixed.owned.iter())
            .chain(owned.iter())
            .collect();
        let (up, consistent, up_tax, _) = component(&session, &bound, 0, true, true, &mut runs)
            .unwrap()
            .unwrap();
        assert!(consistent, "pick {pick}");
        let live = up_tax.node_of(&class("Live")).unwrap() as u64;
        let up_types = types(&up, &up_tax, &individuals, true, &s)
            .unwrap()
            .unwrap();
        let has = |name: &str| {
            let i = individuals
                .iter()
                .position(|n| n.as_str() == format!("urn:bounds:{name}"))
                .unwrap() as u64;
            up_types.contains(&(i << 32 | live))
        };
        assert!(has("s1") && !has("s2"), "pick {pick}");
    }
}

#[test]
fn an_enumeration_beside_a_module_is_read_with_the_assertions() {
    // the equivalence of Kind and its members is in every module of the terminology,
    // and its inclusion of the members in Kind states their type as assertions do
    let axioms =
        corner("EquivalentClasses(:Kind ObjectOneOf(:k1 :k2)) SubClassOf(ObjectOneOf(:k3) :Other)");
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
    let (out, sat) = classify(
        &rows,
        &Limits {
            dl_work: Some(16),
            bounds: true,
            ..Limits::default()
        },
    );
    assert!(out.complete && out.stats.bounds_certified);
    assert!(out.stats.bounds_settled > 0);
    assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
    assert_eq!(sat.realization(), whole.realization());
}

#[test]
fn a_class_of_the_bounds_prefix_declines_the_guarded_bound() {
    // the ontology names a class that a guarded bound would make up
    let axioms = ontology(&format!(
        "{SEXES} SubClassOf(<urn:sparkles:bounds:p0> :Person)"
    ));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &tight());
    assert!(!out.stats.bounds_certified || out.stats.bounds_guarded == 0);
}

/// The clauses of one axiom as `left ⊑ right` strings of sorted operands.
fn read(axiom: &str) -> (BTreeSet<K>, usize) {
    let axioms: Vec<K> = kinds(axiom).into_iter().collect();
    let refs: Vec<&K> = axioms.iter().collect();
    let free = Limits::default();
    let open = Meter::new(None);
    let s = Scratch {
        meter: &open,
        limits: &free,
        work: Cell::new(0),
    };
    let clauses = guarded::clauses(&refs, guarded::Deep::Unions, &s)
        .unwrap()
        .unwrap();
    (clauses.horn.iter().cloned().collect(), clauses.rights.len())
}

#[test]
fn axioms_are_read_as_clauses() {
    // a conjunction on the right gives a clause for each conjunct, and the Horn ones
    // keep their form
    let (horn, open) = read("SubClassOf(:A ObjectIntersectionOf(:B ObjectUnionOf(:C :D)))");
    assert_eq!(horn, kinds("SubClassOf(:A :B)"));
    assert_eq!(open, 1);
    // a complement on the left moves to the right, where it is a disjunct
    let (horn, open) = read("SubClassOf(ObjectIntersectionOf(:A ObjectComplementOf(:B)) :C)");
    assert!(horn.is_empty());
    assert_eq!(open, 1);
    // a universal restriction on the left moves to the right as an existential one
    let (horn, open) = read(
        "SubClassOf(ObjectAllValuesFrom(:r :B) owl:Nothing) SubClassOf(:X ObjectUnionOf(:Y :Z))",
    );
    assert_eq!(
        horn,
        kinds("SubClassOf(owl:Thing ObjectSomeValuesFrom(:r ObjectComplementOf(:B)))")
    );
    assert_eq!(open, 1);
    // two axioms with one union on the right share its witness and its guard
    let (_, open) = read(
        "ObjectPropertyDomain(:r ObjectUnionOf(:B :C)) ObjectPropertyRange(:s ObjectUnionOf(:B :C))",
    );
    assert_eq!(open, 1);
    // a union under a universal restriction is stated of the successor
    let (horn, open) = read("SubClassOf(:A ObjectAllValuesFrom(:r ObjectUnionOf(:B :C)))");
    assert!(horn.is_empty());
    assert_eq!(open, 1);
}

#[test]
fn a_guarded_bound_answers_to_memory_and_cancellation() {
    let axioms = ontology(SEXES);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (whole, _) = classify(&rows, &tight());
    assert!(whole.complete && whole.stats.bounds_guarded > 0);
    // every admission past the fallback's peak is refused, and the fallback's answer
    // stays
    let peak = {
        let (fallback, _) = classify(
            &rows,
            &Limits {
                bounds: false,
                ..tight()
            },
        );
        fallback.stats.peak_memory
    };
    let mut s = Saturation::new();
    let out = s
        .classify(
            &rows,
            None,
            &Limits {
                max_memory: Some(peak),
                ..tight()
            },
        )
        .unwrap();
    assert!(!out.stats.bounds_certified);
    // a cancellation that arrives during the bounds ends the run
    let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fallback_polls = {
        let counted = polls.clone();
        let limits = Limits {
            bounds: false,
            threads: 1,
            cancelled: Some(std::sync::Arc::new(move || {
                counted.fetch_add(1, Ordering::Relaxed);
                false
            })),
            ..tight()
        };
        Saturation::new().classify(&rows, None, &limits).unwrap();
        polls.load(Ordering::Relaxed)
    };
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let limits = {
        let seen = seen.clone();
        Limits {
            cancelled: Some(std::sync::Arc::new(move || {
                seen.fetch_add(1, Ordering::Relaxed) > fallback_polls + 8
            })),
            threads: 1,
            ..tight()
        }
    };
    let stopped = Saturation::new().classify(&rows, None, &limits);
    assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
}

#[test]
fn a_split_bound_keeps_a_slot_filler_under_a_guarded_union_satisfiable() {
    // A counted class with =2 r.Filler where Filler is below a guarded union U ≡ D1 ⊔ D2.
    // A later witness of the slot can enter D1 or D2, so neither disjunct may state `made`
    // by an axiom and force the witness into part 1.
    let out = settled_as_whole_dl(
        "EquivalentClasses(:Pair ObjectIntersectionOf(:Holder ObjectMaxCardinality(2 :r :Filler) ObjectMinCardinality(2 :r :Filler)))
         SubClassOf(:Filler :U)
         EquivalentClasses(:U ObjectUnionOf(:D1 :D2))
         SubClassOf(:D1 :Tag1) SubClassOf(:D2 :Tag2)",
    );
    assert!(out.stats.bounds_split > 0);
    assert!(!out.taxonomy.is_subclass(&class("Pair"), &Class::nothing()));
}

#[test]
fn a_split_bound_avoids_extra_superclasses_across_unlinked_unions() {
    // Two disjoint union groups rotate out of phase unless the avoiding pass shuns the
    // extra superclass :Bad across both unions at once.
    let out = settled_as_whole_dl(
        "EquivalentClasses(:Pair ObjectIntersectionOf(:Holder ObjectMaxCardinality(2 :r :Filler) ObjectMinCardinality(2 :r :Filler)))
         SubClassOf(:U1 :U2)
         EquivalentClasses(:U1 ObjectUnionOf(:A1 :A2 :A3))
         EquivalentClasses(:U2 ObjectUnionOf(:B1 :B2 :B3))
         SubClassOf(:A1 :B3) SubClassOf(:A1 :Bad)
         SubClassOf(:A2 :B1)
         SubClassOf(:A3 :B2) SubClassOf(:A3 :Bad)
         SubClassOf(:B2 :Bad) SubClassOf(:B3 :Bad)",
    );
    assert!(out.stats.bounds_split > 0);
    assert!(!out.taxonomy.is_subclass(&class("U1"), &class("Bad")));
}

#[test]
fn phase_shifted_picks_settle_opposite_complex_unions() {
    // Two complex unions have opposite alphabetical orderings for the branches that entail
    // :Wanted, so uniform `pick % 2` always triggers :Wanted in every pick while shifted
    // later picks explore the opposite phase.
    let out = settled_as_whole_dl(
        "EquivalentClasses(:Pair ObjectIntersectionOf(:Holder ObjectMaxCardinality(2 :r :Filler) ObjectMinCardinality(2 :r :Filler)))
         EquivalentClasses(:Base ObjectIntersectionOf(:Kind ObjectUnionOf(ObjectSomeValuesFrom(:p :AA) ObjectSomeValuesFrom(:p :ZZ))))
         EquivalentClasses(:SubA ObjectIntersectionOf(:Base ObjectSomeValuesFrom(:p :AA)))
         SubClassOf(:SubZ :Base) SubClassOf(:SubZ ObjectSomeValuesFrom(:p :ZZ))
         EquivalentClasses(:WrapA ObjectSomeValuesFrom(:q :SubA))
         EquivalentClasses(:WrapZ ObjectSomeValuesFrom(:q :SubZ))
         EquivalentClasses(:WrapBoth ObjectSomeValuesFrom(:q ObjectUnionOf(:SubA :SubZ)))
         SubClassOf(:WrapA :WrapBoth) SubClassOf(:WrapZ :WrapBoth)",
    );
    assert!(out.stats.bounds_split > 0);
    assert!(!out.taxonomy.is_subclass(&class("WrapZ"), &class("WrapA")));
}

/// Checks that bounds-certified classification matches unbounded whole DL across
/// 1T/4T and cautious/eager expansion strategies.
fn assert_bounds_matches_whole_dl(body: &str, bounds_limits: Limits) -> Classification {
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(
        reference.complete,
        "reference incomplete: {:?}",
        reference.incomplete
    );
    let mut first = None;
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let (out, sat) = classify(
                &rows,
                &Limits {
                    threads,
                    expansion,
                    strict: true,
                    ..bounds_limits.clone()
                },
            );
            assert!(
                out.complete && out.incomplete.is_empty(),
                "threads={threads} exp={expansion:?} incomplete={:?}",
                out.incomplete
            );
            assert!(
                out.stats.bounds_certified,
                "threads={threads} exp={expansion:?} not bounds_certified"
            );
            assert_eq!(out.consistency, reference.consistency);
            assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
            assert_eq!(sat.realization(), whole.realization());
            if first.is_none() {
                first = Some(out);
            }
        }
    }
    first.unwrap()
}

#[test]
fn probe_free_direct_classes_reduce_probes_and_match_whole_dl() {
    // :D1, :D2, :D3 form an individual-free branch with identical profile (probe-free S_direct),
    // while :Person has individuals split across :Male and :Female.
    let body = "SubClassOf(:Person ObjectUnionOf(:Male :Female))
         DisjointClasses(:Male :Female)
         SubClassOf(:Male :Human) SubClassOf(:Female :Human)
         ClassAssertion(:Person :p1) ClassAssertion(:Male :p1)
         ClassAssertion(:Person :p2) ClassAssertion(:Female :p2)
         SubClassOf(:D1 :D2) SubClassOf(:D2 :D3) SubClassOf(:D3 :Person)
         SubClassOf(:D1 :Marker)";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.stats.bounds_guarded > 0);
}

#[test]
fn object_one_of_splits_and_double_negation_simplifies() {
    // ObjectOneOf(:i1 :i2) splits into singleton nominal disjuncts in Split::clause,
    // and double negation ObjectComplementOf(ObjectComplementOf(:Target)) simplifies to :Target.
    let body = "SubClassOf(:A ObjectOneOf(:i1 :i2))
         SubClassOf(:B ObjectComplementOf(ObjectComplementOf(:Target)))
         DifferentIndividuals(:i1 :i2)
         ClassAssertion(:A :i1) ClassAssertion(:A :i2)
         ClassAssertion(:M1 :i1) ClassAssertion(:M2 :i2)
         DisjointClasses(:M1 :M2)
         SubClassOf(:M1 :Common) SubClassOf(:M2 :Common)";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.taxonomy.is_subclass(&class("B"), &class("Target")));
    assert!(out.taxonomy.is_subclass(&class("A"), &class("Common")));
}

#[test]
fn universal_local_functionality_and_cardinality_refutations_and_lemmas() {
    // Local functionality (<=1 p.Thing + exists p.{a} => forall p.{a}) plus SameIndividual-closed
    // DifferentIndividuals rules out disjuncts in both refutations() and lemmas().
    // Also exercises FunctionalObjectProperty vs >=2 p global refutation and <=1 p.F vs >=2 p.G.
    let body = "FunctionalObjectProperty(:f)
         DifferentIndividuals(:a :b)
         SameIndividual(:a :a_alias)
         SubClassOf(:X ObjectMaxCardinality(1 :p owl:Thing))
         SubClassOf(:X ObjectSomeValuesFrom(:p ObjectOneOf(:a_alias)))
         SubClassOf(:X ObjectUnionOf(
             ObjectSomeValuesFrom(:p ObjectOneOf(:b))
             ObjectMinCardinality(2 :f owl:Thing)
             :Good
         ))
         SubClassOf(:Y ObjectMaxCardinality(1 :q :Base))
         SubClassOf(:Sub :Base)
         SubClassOf(:Y ObjectUnionOf(
             ObjectMinCardinality(2 :q :Sub)
             :Keep
         ))
         ClassAssertion(:X :ix)
         ClassAssertion(:Y :iy)";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.taxonomy.is_subclass(&class("X"), &class("Good")));
    assert!(out.taxonomy.is_subclass(&class("Y"), &class("Keep")));
}

#[test]
fn specialize_existentials_and_min_card_specs_settle_wine_core() {
    // Wine StEmilion + Meritage core: >=2 madeFromGrape.WineGrape alongside
    // forall madeFromGrape.{CabernetSauvignonGrape, MerlotGrape} and DifferentIndividuals,
    // plus Horn universal specialization (forall hasRegion.Bordeaux).
    let body = "FunctionalObjectProperty(:hasColor)
         DifferentIndividuals(:CabernetSauvignonGrape :MerlotGrape :Red :White)
         ClassAssertion(:WineGrape :CabernetSauvignonGrape)
         ClassAssertion(:WineGrape :MerlotGrape)
         SubClassOf(:Meritage ObjectMinCardinality(2 :madeFromGrape :WineGrape))
         SubClassOf(:Meritage ObjectAllValuesFrom(:madeFromGrape ObjectOneOf(:CabernetSauvignonGrape :MerlotGrape)))
         SubClassOf(:Meritage ObjectSomeValuesFrom(:madeFromGrape :WineGrape))
         SubClassOf(:Meritage ObjectAllValuesFrom(:hasRegion :Bordeaux))
         SubClassOf(:Meritage ObjectSomeValuesFrom(:hasRegion :Region))
         SubClassOf(ObjectSomeValuesFrom(:hasRegion ObjectIntersectionOf(:Region :Bordeaux)) :FrenchWine)
         SubClassOf(:StEmilion :Meritage)
         SubClassOf(:StEmilion ObjectHasValue(:madeFromGrape :CabernetSauvignonGrape))
         SubClassOf(:StEmilion ObjectHasValue(:hasColor :Red))
         SubClassOf(:StEmilion ObjectUnionOf(ObjectHasValue(:hasColor :White) :BordeauxRed))
         ClassAssertion(:StEmilion :chateau)";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(
        out.taxonomy
            .is_subclass(&class("Meritage"), &class("FrenchWine"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("StEmilion"), &class("BordeauxRed"))
    );
}

#[test]
fn sites_complement_disjointness_and_profile_scoped_shunning_settle_individuals() {
    // Existential fillers with ObjectComplementOf(ObjectOneOf(...)) and
    // ObjectComplementOf(Class(...)) emit site disjointness axioms in Sites::add so the
    // successor profiles refute incompatible disjuncts, while profile-scoped shunning
    // closes individual types without disturbing other profiles.
    let body = "DifferentIndividuals(:a :b :c)
         SubClassOf(:Owner ObjectSomeValuesFrom(:has ObjectComplementOf(ObjectOneOf(:a :b))))
         ObjectPropertyRange(:has :Target)
         SubClassOf(:Target ObjectUnionOf(ObjectOneOf(:a) :Opt2))
         SubClassOf(:Owner2 ObjectSomeValuesFrom(:has2 ObjectComplementOf(:Blocked)))
         ObjectPropertyRange(:has2 :Target2)
         SubClassOf(:Target2 ObjectUnionOf(:Blocked :Opt3))
         SubClassOf(:Box ObjectUnionOf(:OptA :OptB))
         SubClassOf(:OptA :Ok) SubClassOf(:OptB :Ok)
         ClassAssertion(:Owner :o1)
         ClassAssertion(:Owner2 :o2)
         ClassAssertion(:Target :a)
         ClassAssertion(:Target2 :c)
         ClassAssertion(:Blocked :c)
         ClassAssertion(:Box :c)";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.taxonomy.is_subclass(&class("Box"), &class("Ok")));
}

#[test]
fn star_module_fallback_settles_open_classes_naming_an_individual() {
    // Open class :Open refers to nominal :n1 in its module, so the terminology-only
    // bottom module step declines; the star-module fallback settles :Open completely.
    let body = "SubClassOf(:Open ObjectUnionOf(:BranchA :BranchB))
         SubClassOf(:BranchA ObjectHasValue(:rel :n1))
         SubClassOf(:BranchB ObjectHasValue(:rel :n1))
         SubClassOf(ObjectHasValue(:rel :n1) :Target)
         SubClassOf(:Open ObjectUnionOf(:C1 :C2))
         SubClassOf(:C1 :Target) SubClassOf(:C2 :Target)
         ClassAssertion(:Extra :n1)
         ClassAssertion(:Other :n2)";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.taxonomy.is_subclass(&class("Open"), &class("Target")));
}

#[test]
fn bounds_decline_preserves_fallback_answer() {
    // When bounds decline (e.g. via a conflicting bounds-prefix class name), the
    // classifier preserves the fallback's answer and realization unchanged.
    let body = "SubClassOf(:A ObjectUnionOf(:B :C))
         DisjointClasses(:B :C)
         ClassAssertion(:A :x) ClassAssertion(:B :x)
         ClassAssertion(:A :y) ClassAssertion(:C :y)
         HasKey(:A () (:k))
         SubClassOf(<urn:sparkles:bounds:p0> :A)";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (without_bounds, sat_without) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..tight()
        },
    );
    let (with_bounds, sat_with) = classify(&rows, &tight());
    assert!(!with_bounds.stats.bounds_certified);
    assert_eq!(with_bounds.consistency, without_bounds.consistency);
    assert_eq!(
        lines(&with_bounds.taxonomy),
        lines(&without_bounds.taxonomy)
    );
    assert_eq!(sat_with.realization(), sat_without.realization());
}

#[test]
fn coalesced_complements_inverse_back_witness_and_range_refutation_match_whole_dl() {
    // Exercises ObjectPropertyRange global refutation (⊤ ⊑ Enzyme ≡ Reaction),
    // coalesced unconditional complement existentials on inverse properties under
    // exact-1 cardinality, functional ObjectHasValue, and multi-target ∀p.F_i
    // intersection, matching whole-ontology DL saturation with bounds certified.
    let body = "InverseObjectProperties(:cat :hasCat)
        ObjectPropertyRange(:cat :Rxn)
        ObjectPropertyRange(:hasCat :Enz)
        EquivalentClasses(:Enz ObjectAllValuesFrom(:cat :Rxn))
        EquivalentClasses(:Rxn ObjectAllValuesFrom(:hasCat :Enz))
        SubClassOf(:EnzByEc ObjectExactCardinality(1 :cat))
        SubClassOf(:RxnByEc ObjectMinCardinality(1 :hasCat))
        SubClassOf(:EnzByCazy ObjectAllValuesFrom(:hasCat :EnzByEc))
        SubClassOf(:EnzByCazy ObjectExactCardinality(1 :cat))
        SubClassOf(:E1 :EnzByEc) SubClassOf(:E1 :EnzByCazy)
        SubClassOf(:E2 :EnzByEc)
        SubClassOf(:E1a :E1) SubClassOf(:E1b :E1) SubClassOf(:E2a :E2)
        SubClassOf(:R1 :RxnByEc) SubClassOf(:R2 :RxnByEc)
        SubClassOf(:R1a :R1) SubClassOf(:R1b :R1) SubClassOf(:R2a :R2)
        EquivalentClasses(:E1 ObjectAllValuesFrom(:cat :R1))
        EquivalentClasses(:E2 ObjectAllValuesFrom(:cat :R2))
        EquivalentClasses(:E1a ObjectAllValuesFrom(:cat :R1a))
        EquivalentClasses(:R1 ObjectAllValuesFrom(:hasCat :E1))
        EquivalentClasses(:R2 ObjectAllValuesFrom(:hasCat :E2))
        EquivalentClasses(:R1a ObjectAllValuesFrom(:hasCat :E1a))
        EquivalentClasses(:R1b ObjectAllValuesFrom(:hasCat :E1b))
        EquivalentClasses(:R2a ObjectAllValuesFrom(:hasCat :E2a))
        EquivalentClasses(:R1b :R2a)
        SubClassOf(:E1a ObjectHasValue(:cat :r1a_ind))
        ClassAssertion(:E1a :e1a_ind)
        ClassAssertion(:R1a :r1a_ind)";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, sat) = classify(&rows, &tight());
    assert!(out.complete && out.stats.bounds_certified);
    assert!(out.stats.bounds_guarded > 0);
    assert_eq!(out.consistency, crate::classify::Consistency::Consistent);
    assert!(
        out.taxonomy
            .is_subclass(&Class::new(crate::vocab::OWL_THING), &class("Enz"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&Class::new(crate::vocab::OWL_THING), &class("Rxn"))
    );
    assert!(out.taxonomy.is_subclass(&class("R1b"), &class("R2a")));
    assert!(out.taxonomy.is_subclass(&class("R2a"), &class("R1b")));
    assert!(!out.taxonomy.is_subclass(&class("E1a"), &class("E2a")));
    assert!(!out.taxonomy.is_subclass(&class("R1a"), &class("R2a")));
    assert_eq!(out.taxonomy.unsatisfiable().count(), 0);
    let real = sat.realization().unwrap();
    assert!(real.consistent);
    let e1a_types = &real
        .types
        .iter()
        .find(|(i, _)| i.as_str() == "urn:bounds:e1a_ind")
        .unwrap()
        .1;
    assert!(
        e1a_types
            .iter()
            .any(|c| out.taxonomy.is_subclass(c, &class("E1a")))
    );
    let r1a_types = &real
        .types
        .iter()
        .find(|(i, _)| i.as_str() == "urn:bounds:r1a_ind")
        .unwrap()
        .1;
    assert!(
        r1a_types
            .iter()
            .any(|c| out.taxonomy.is_subclass(c, &class("R1a")))
    );
    // Cross-check the exact taxonomy and realization against the independent SROIQ(D) tableau.
    let limits = Limits::default();
    let admit = |n: usize| n <= 1 << 28;
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let low_rows = closure(&out.taxonomy, false, &s).unwrap().unwrap();
    let ind_e = NamedIndividual::new("urn:bounds:e1a_ind");
    let ind_r = NamedIndividual::new("urn:bounds:r1a_ind");
    let inds = [&ind_e, &ind_r];
    let low_types = types(&sat, &out.taxonomy, &inds, false, &s)
        .unwrap()
        .unwrap();
    let ans = tableau::settle_full(
        &rows,
        &out.taxonomy,
        &low_rows,
        &inds,
        &low_types,
        None,
        None,
        &s,
    )
    .unwrap()
    .expect("SROIQ(D) tableau should settle the ontology");
    match ans {
        tableau::FullAnswer::Consistent(extra, _) => {
            assert!(
                extra.is_empty(),
                "guarded bounds missed entailments found by tableau: {extra:?}"
            );
        }
        tableau::FullAnswer::Inconsistent(_) => panic!("ontology is consistent"),
    }
}

#[test]
fn multi_target_inverse_shortcut_does_not_drop_unexempt_clause() {
    // P1-5: Unconditional `⊤ ⊑ D ⊔ ∃q.¬B` with functional `q = inv(p)` where `F1` picks
    // `∃q.¬B` and `F2` picks `D` (neither exempt), while both coalesce `∃q.¬E` and `∃q.¬F`.
    // Because `A ⊑ B ⊓ ∀p.F1 ⊓ ∀p.F2 ⊓ ∃p.⊤`, any `p`-successor of `A` must satisfy `D`;
    // with `DisjointClasses(:F1 :D)`, `A` is unsatisfiable. Individuals force unguarded
    // global picks to conflict so `guarded::assigned` runs the multi-target inverse shortcut.
    let body = "
        InverseObjectProperties(:p :q)
        FunctionalObjectProperty(:q)
        SubClassOf(owl:Thing ObjectUnionOf(:D ObjectSomeValuesFrom(:q ObjectComplementOf(:B))))
        SubClassOf(owl:Thing ObjectUnionOf(:G1 ObjectSomeValuesFrom(:q ObjectComplementOf(:E))))
        SubClassOf(owl:Thing ObjectUnionOf(:G2 ObjectSomeValuesFrom(:q ObjectComplementOf(:F))))
        SubClassOf(owl:Thing ObjectUnionOf(:H1 ObjectSomeValuesFrom(:p ObjectComplementOf(:X))))
        SubClassOf(owl:Thing ObjectUnionOf(:H2 ObjectSomeValuesFrom(:p ObjectComplementOf(:Y))))
        SubClassOf(owl:Thing ObjectUnionOf(:M1 :M2))
        DisjointClasses(:M1 :M2)
        ClassAssertion(:M1 :m1_ind)
        ClassAssertion(:M2 :m2_ind)
        DisjointClasses(:F1 :D)
        DisjointClasses(:F1 :G1)
        DisjointClasses(:F1 :G2)
        DisjointClasses(:F2 :G1)
        DisjointClasses(:F2 :G2)
        DisjointClasses(:A :H1)
        DisjointClasses(:A :H2)
        DisjointClasses(:A :E)
        DisjointClasses(:A :F)
        SubClassOf(:A :B)
        SubClassOf(:A ObjectAllValuesFrom(:p :F1))
        SubClassOf(:A ObjectAllValuesFrom(:p :F2))
        SubClassOf(:A ObjectSomeValuesFrom(:p owl:Thing))
        ClassAssertion(:F1 :f1_ind)
        ClassAssertion(:F2 :f2_ind)
        ClassAssertion(ObjectIntersectionOf(:B ObjectAllValuesFrom(:q :B)) :b_ind)
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &tight());
    assert!(out.complete && out.stats.bounds_certified);
    assert!(out.stats.bounds_guarded > 0);
    assert!(
        out.taxonomy
            .is_subclass(&class("A"), &Class::new(crate::vocab::OWL_NOTHING)),
        "A must be unsatisfiable under functional q and Disjoint(F1, D)"
    );
    // Cross-check against full DL without bounds.
    let (ref_out, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(ref_out.complete);
    assert!(
        ref_out
            .taxonomy
            .is_subclass(&class("A"), &Class::new(crate::vocab::OWL_NOTHING))
    );
}
