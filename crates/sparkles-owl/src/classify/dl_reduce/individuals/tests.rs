use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::sync::Arc;

fn ontology(n: usize, extra: &str, edges: bool) -> Vec<Axiom> {
    let mut s = format!("Prefix(:=<urn:abox:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Ontology(
        SubClassOf(:A ObjectUnionOf(:B :C)) SubClassOf(:B :D) SubClassOf(:C :D)
        {extra}");
    for i in 0..n {
        write!(
            s,
            " Declaration(NamedIndividual(:n{i})) ClassAssertion(:A :n{i})"
        )
        .unwrap();
    }
    if edges {
        for i in 0..n {
            write!(
                s,
                " ObjectPropertyAssertion(:r :n{i} :red) ObjectPropertyAssertion(:s :owner :n{i})"
            )
            .unwrap();
        }
    }
    s.push(')');
    crate::ofn_read::parse(&s)
        .unwrap()
        .axioms
        .into_iter()
        .collect()
}

fn run(rows: &[&K], limits: &Limits) -> (Classification, Saturation) {
    let mut s = Saturation::new();
    let a = s.classify(rows, None, limits).unwrap();
    (a, s)
}

fn streamed(s: &Saturation) -> BTreeMap<String, BTreeSet<String>> {
    let mut out = BTreeMap::new();
    assert_eq!(
        s.visit_realization(&mut |name, types| {
            assert!(
                out.insert(name.to_owned(), types.map(str::to_owned).collect())
                    .is_none()
            );
            true
        }),
        Some(Some(s.consistent))
    );
    out
}

fn compare(rows: &[&K], limits: &Limits, expected: usize) -> (Classification, Classification) {
    let (reference, ordinary) = run(
        rows,
        &Limits {
            individual_abstraction: false,
            ..limits.clone()
        },
    );
    let (answer, candidate) = run(rows, limits);
    assert_eq!(answer.consistency, reference.consistency);
    assert_eq!(answer.taxonomy, reference.taxonomy);
    assert_eq!(answer.complete, reference.complete);
    assert_eq!(answer.incomplete, reference.incomplete);
    assert_eq!(candidate.excluded(), ordinary.excluded());
    assert_eq!(answer.stats.outside_el, reference.stats.outside_el);
    assert_eq!(answer.stats.abox_individuals, expected);
    assert_eq!(candidate.realization(), ordinary.realization());
    assert_eq!(streamed(&candidate), streamed(&ordinary));
    for node in answer.taxonomy.nodes() {
        for c in &node.classes {
            // Exercise both the direct traversal and the resident reverse index.
            assert_eq!(candidate.describe(c), ordinary.describe(c));
            assert_eq!(candidate.describe(c), ordinary.describe(c));
        }
    }
    let roles = |s: &Saturation| {
        let mut roles = BTreeSet::new();
        s.visit_property_hierarchy(true, &mut |p, empty, sup| {
            roles.insert((
                p.to_owned(),
                empty,
                sup.map(str::to_owned).collect::<BTreeSet<_>>(),
            ));
            true
        })
        .unwrap();
        roles
    };
    assert_eq!(roles(&candidate), roles(&ordinary));
    (answer, reference)
}

#[test]
fn fixed_anchor_twins_keep_every_original_answer() {
    let axs = ontology(
        12,
        "SubObjectPropertyOf(:r :color) InverseObjectProperties(:s :ownedBy)
        FunctionalObjectProperty(:r) ObjectPropertyRange(:r ObjectOneOf(:red :blue))
        DifferentIndividuals(:red :blue) SubClassOf(ObjectHasValue(:s :n0) :Anchored)
        ClassAssertion(:Special :n1)",
        true,
    );
    let mut rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    rows.push(rows[3]);
    let mut canonical = None;
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            rows.reverse();
            let limits = Limits {
                threads,
                expansion,
                ..Limits::default()
            };
            let (answer, _) = compare(&rows, &limits, 9);
            assert!(answer.complete && answer.consistent);
            let (_, sat) = run(&rows, &limits);
            let types = streamed(&sat);
            assert!(types["urn:abox:n11"].contains("urn:abox:D"));
            assert!(!types["urn:abox:n11"].contains("urn:abox:Special"));
            let outputs = (answer.taxonomy, types);
            assert_eq!(canonical.get_or_insert(outputs.clone()), &outputs);
        }
    }
}

#[test]
fn identity_constraints_and_cardinality_fix_their_participants() {
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    for (extra, moved, consistent) in [
        ("DifferentIndividuals(:n0 :n1)", 7, true),
        ("SameIndividual(:n0 :n1)", 7, true),
        (
            "DifferentIndividuals(:n0 :n1) SameIndividual(:n0 :n1)",
            7,
            false,
        ),
        ("ClassAssertion(ObjectOneOf(:n0 :n1) :n2)", 6, true),
        (
            "ObjectPropertyAssertion(:p :n0 :n1) IrreflexiveObjectProperty(:p)",
            7,
            true,
        ),
        ("NegativeObjectPropertyAssertion(:r :n0 :red)", 8, false),
        (
            "InverseFunctionalObjectProperty(:r) DifferentIndividuals(:n0 :n1)",
            7,
            false,
        ),
        ("SubClassOf(ObjectMinCardinality(2 :s :A) :Many)", 9, true),
        (
            "SubClassOf(ObjectMinCardinality(2 :s :A) :Many) DifferentIndividuals(:n0 :n1)",
            7,
            true,
        ),
    ] {
        let axs = ontology(10, extra, true);
        let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
        let (out, _) = compare(&rows, &limits, moved);
        assert_eq!(out.consistent, consistent, "{extra}");
        if extra.contains("ObjectMinCardinality") {
            let (_, s) = run(&rows, &limits);
            assert_eq!(
                streamed(&s)["urn:abox:owner"].contains("urn:abox:Many"),
                extra.contains("DifferentIndividuals")
            );
        }
    }
}

#[test]
fn data_keys_anonymous_and_partial_calls_use_original_rows() {
    for extra in [
        "DataPropertyAssertion(:d :n0 \"7\"^^xsd:integer)",
        "ClassAssertion(DataHasValue(:d \"7\"^^xsd:integer) :n0)",
        "HasKey(:A (:r) ())",
        "ObjectPropertyAssertion(:p :n0 _:blank)",
    ] {
        let axs = ontology(10, extra, false);
        let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
        compare(
            &rows,
            &Limits {
                threads: 1,
                ..Limits::default()
            },
            0,
        );
    }
    let axs = ontology(10, "", false);
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    compare(
        &rows,
        &Limits {
            threads: 1,
            partial: true,
            ..Limits::default()
        },
        0,
    );
}

#[test]
fn edited_and_refused_runs_rebuild_from_original_names() {
    let axs = ontology(12, "", false);
    let mut kept = Classifier::of(&axs);
    let edit = Axiom::new(K::ClassAssertion(
        Class::new("urn:abox:Special").into(),
        Named(NamedIndividual::new("urn:abox:n5")),
    ));
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let initial = kept.classify(&limits).unwrap();
    assert_eq!(initial.stats.abox_individuals, 11);
    let initial_types = kept.realization().unwrap();
    kept.add([&edit]);
    assert!(kept.realization().is_none());
    let changed = kept.classify(&limits).unwrap();
    assert_eq!(changed.stats.abox_individuals, 10);
    let observed = kept.realization();
    let mut cold = Classifier::of(axs.iter().chain([&edit]));
    let original = cold
        .classify(&Limits {
            individual_abstraction: false,
            ..limits.clone()
        })
        .unwrap();
    assert_eq!(changed.taxonomy, original.taxonomy);
    assert_eq!(observed, cold.realization());
    kept.remove([&edit]);
    assert_eq!(kept.classify(&limits).unwrap().stats.abox_individuals, 11);
    assert_eq!(kept.realization().unwrap(), initial_types);
    for refusal in [
        Limits {
            max_memory: Some(1),
            ..limits.clone()
        },
        Limits {
            charge: Some(Arc::new(|_| false)),
            ..limits.clone()
        },
        Limits {
            cancelled: Some(Arc::new(|| true)),
            ..limits.clone()
        },
    ] {
        assert!(kept.classify(&refusal).is_err());
        assert!(kept.realization().is_none());
        assert_eq!(kept.classify(&limits).unwrap().taxonomy, initial.taxonomy);
        assert_eq!(kept.realization().unwrap(), initial_types);
    }
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    let (limited, _) = compare(
        &rows,
        &Limits {
            dl_work: Some(1),
            ..limits
        },
        0,
    );
    assert_eq!(limited.stats.abox_work, 1);
}

#[test]
fn planning_refuses_before_growth_and_polls_inside_long_axioms() {
    let axs = ontology(96, "", true);
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    for cap in [0, 1024, 8192] {
        let accept = |n| n <= cap;
        let mem = Meter::new(Some(&accept));
        let limits = Limits::default();
        let mut work = Work {
            limits: &limits,
            reads: 0,
            cap: usize::MAX,
        };
        assert!(matches!(plan(&rows, &mem, &mut work), Err(Stop::Decline)));
        assert!(mem.peak() <= cap);
    }
    let many = K::DifferentIndividuals(
        (0..4096)
            .map(|i| Named(NamedIndividual::new(format!("urn:n{i}"))))
            .collect(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let limits = Limits {
        cancelled: Some(Arc::new(move || seen.fetch_add(1, Ordering::Relaxed) >= 2)),
        ..Limits::default()
    };
    let mut work = Work {
        limits: &limits,
        reads: 0,
        cap: usize::MAX,
    };
    assert!(matches!(
        plan(&[&many], &Meter::new(None), &mut work),
        Err(Stop::Caller(Error::Cancelled))
    ));
    assert!(work.reads < 2048);
}

#[test]
fn repeated_individuals_reduce_rooted_dl_work() {
    let axs = ontology(64, "", true);
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    let (answer, baseline) = compare(
        &rows,
        &Limits {
            threads: 1,
            ..Limits::default()
        },
        63,
    );
    eprintln!(
        "64 individuals, DL work {} -> {}, planning {}",
        baseline.stats.dl_work, answer.stats.dl_work, answer.stats.abox_work
    );
    assert_eq!(answer.stats.abox_candidates, 64);
    assert_eq!(answer.stats.abox_groups, 1);
    assert!((answer.stats.dl_work + answer.stats.abox_work) * 3 < baseline.stats.dl_work);
}

#[test]
fn projected_work_at_the_completion_cutoff_is_independent_of_axiom_order() {
    let axs = ontology(64, "", true);
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    let reversed: Vec<_> = rows.iter().rev().copied().collect();
    let (full, _) = run(
        &rows,
        &Limits {
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(full.complete);
    assert_eq!(full.stats.abox_individuals, 63);
    let planning = full.stats.abox_work;
    let dl = full.stats.dl_work;
    let cutoff = planning + dl;
    assert!(cutoff <= 1526, "64-subject star needs {cutoff} work units");
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            for input in [&rows, &reversed] {
                let limits = Limits {
                    threads,
                    expansion,
                    dl_work: Some(cutoff),
                    dl_attempt_work: Some(cutoff),
                    ..Limits::default()
                };
                let (answer, _) = run(input, &limits);
                assert!(answer.complete, "threads={threads}, cutoff={cutoff}");
                assert_eq!(answer.stats.abox_individuals, 63);
                assert_eq!(answer.stats.abox_work, planning);
                assert_eq!(answer.stats.dl_work, dl);
                assert_eq!(answer.stats.abox_discarded_dl_work, 0);
                assert_eq!(answer.taxonomy, full.taxonomy);

                let (below, _) = run(
                    input,
                    &Limits {
                        dl_work: Some(cutoff - 1),
                        dl_attempt_work: Some(cutoff - 1),
                        ..limits
                    },
                );
                assert_eq!(below.stats.abox_individuals, 0);
                assert_eq!(below.stats.abox_work, planning);
                assert!(below.stats.abox_discarded_dl_work < dl);
            }
        }
    }
}

#[test]
fn profiles_use_only_individual_positions_and_the_complete_incidence_set() {
    // The class :n5 shares its spelling with an individual. The inverse
    // assertion fixes both endpoints. Changing only the direction of a
    // plain assertion distinguishes :n2 from the other typed subjects.
    let axs = ontology(
        10,
        "SubClassOf(:n5 :Punned) ObjectPropertyAssertion(ObjectInverseOf(:p) :n0 :n1)
        ObjectPropertyAssertion(:r :red :n2)",
        true,
    );
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let (out, _) = compare(&rows, &limits, 6);
    assert!(
        out.taxonomy
            .is_subclass(&Class::new("urn:abox:n5"), &Class::new("urn:abox:Punned"))
    );
}

#[test]
fn projected_work_refusal_preserves_the_original_attempt() {
    let axs = ontology(64, "", true);
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let (full, _) = run(&rows, &limits);
    assert_eq!(full.stats.abox_individuals, 63);
    let tight = Limits {
        dl_work: Some(full.stats.abox_work + 1),
        dl_attempt_work: Some(full.stats.abox_work + 1),
        ..limits.clone()
    };
    let (answer, _) = compare(&rows, &tight, 0);
    assert_eq!(answer.stats.abox_work, full.stats.abox_work);
    assert!(answer.stats.abox_discarded_dl_work <= 1);
    let (cold, _) = run(&rows, &limits);
    assert_eq!(cold.taxonomy, full.taxonomy);
}

#[test]
fn admission_and_order_cover_large_profiles_and_no_hit_inputs() {
    let limits = Limits::default();
    let mut axs = ontology(8192, "", false);
    let mut rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    for _ in 0..2 {
        let mut work = Work {
            limits: &limits,
            reads: 0,
            cap: 4_000_000,
        };
        let mem = Meter::new(None);
        let p = plan(&rows, &mem, &mut work).unwrap();
        assert_eq!(p.members.len(), 8191);
        assert!(
            p.members
                .iter()
                .all(|&(n, r)| n > r && r.as_str() == "urn:abox:n0")
        );
        rows.reverse();
    }
    drop(rows);
    // Give every subject a distinct assertion. Shuffling does not create a hit.
    for i in 0..8192 {
        axs.push(Axiom::new(K::ClassAssertion(
            Class::new(format!("urn:abox:C{i}")).into(),
            Named(NamedIndividual::new(format!("urn:abox:n{i}"))),
        )));
    }
    let rows: Vec<_> = axs.iter().map(|a| &a.kind).collect();
    let mut work = Work {
        limits: &limits,
        reads: 0,
        cap: 4_000_000,
    };
    assert!(matches!(
        plan(&rows, &Meter::new(None), &mut work),
        Err(Stop::Decline)
    ));
}
