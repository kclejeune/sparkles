//! Tier D with the data restrictions of a run as checker atoms (F24, "The disjunctive
//! rules", roadmap items 768 and 1386): the probe that starts a data attempt, the clauses
//! of [`super::dl_data::wire`], and the declines, whose answers equal those of a run
//! without the attempt. The tests before item 1386's run without counting, which they
//! state, and those after it run with counting and without it.

use super::*;
use std::collections::BTreeSet;

fn axioms(body: &str) -> Vec<AxiomKind> {
    crate::ofn_read::parse(&format!(
        "Prefix(:=<urn:dt:>)\nPrefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\n\
         Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\nPrefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)\nOntology(\n{body}\n)"
    ))
    .expect("test ontology")
    .axioms
    .into_iter()
    .map(|a| a.kind)
    .collect()
}

/// How a test run is set up.
#[derive(Clone, Copy, Default)]
struct Opts {
    /// a run before data attempts
    no_probe: bool,
    /// every atom a body atom
    all_body: bool,
    cap: Option<usize>,
    threads: usize,
    /// `Limits::counting`, which every test states, so that the default of counting
    /// cannot change what the tests before item 1386 check
    counting: bool,
    /// `Limits::rooted`
    rooted: bool,
}

fn fresh(o: Opts) -> Saturation {
    let mut sat = Saturation::new();
    sat.dl_data_no_probe = o.no_probe;
    sat.dl_data_all_body = o.all_body;
    sat.dl_data_cap = o.cap;
    sat
}

fn limits(o: Opts) -> Limits {
    Limits {
        threads: o.threads.max(1),
        counting: o.counting,
        rooted: o.rooted,
        ..Limits::default()
    }
}

/// What a run answers: its consistency, the named classes that are unsatisfiable, the
/// subsumptions among the named classes, and the axioms it leaves out with their gaps.
#[derive(Debug, PartialEq, Eq)]
struct Answer {
    consistent: bool,
    unsat: BTreeSet<String>,
    subs: BTreeSet<(String, String)>,
    excluded: BTreeSet<String>,
}

/// The named classes of a test body, those written `:Upper…`.
fn classes(body: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    let b = body.as_bytes();
    for (i, _) in body.match_indices(':') {
        if b.get(i + 1).is_some_and(|c| c.is_ascii_uppercase()) {
            let end = body[i + 1..]
                .find(|c: char| !c.is_ascii_alphanumeric())
                .map_or(body.len(), |e| i + 1 + e);
            out.insert(body[i + 1..end].to_string());
        }
    }
    out.into_iter().collect()
}

fn answer(sat: &Saturation, consistent: bool, names: &[String]) -> Answer {
    let mut unsat = BTreeSet::new();
    let mut subs = BTreeSet::new();
    if consistent {
        for a in names {
            // a class that an edit removed from the signature has no description
            let Some(d) = sat.describe(&Class::new(format!("urn:dt:{a}"))) else {
                continue;
            };
            if !d.satisfiable {
                unsat.insert(a.clone());
                continue;
            }
            for b in names {
                if a != b
                    && d.superclasses
                        .iter()
                        .any(|c| c.as_str() == format!("urn:dt:{b}"))
                {
                    subs.insert((a.clone(), b.clone()));
                }
            }
        }
    }
    let excluded = sat
        .excluded()
        .iter()
        .map(|e| format!("{:?} {:?}", e.axiom, e.gap))
        .collect();
    Answer {
        consistent,
        unsat,
        subs,
        excluded,
    }
}

/// One run of `body` from nothing.
fn run(body: &str, o: Opts) -> (Saturation, Answer, Stats) {
    let ax = axioms(body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let mut sat = fresh(o);
    let out = sat.saturate(&all, None, &limits(o)).unwrap();
    let a = answer(&sat, out.consistent, &classes(body));
    (sat, a, out.stats)
}

/// The answer of a run before data attempts.
fn baseline(body: &str) -> Answer {
    run(
        body,
        Opts {
            no_probe: true,
            ..Opts::default()
        },
    )
    .1
}

fn holds(a: &Answer, sub: &str, sup: &str) -> bool {
    a.unsat.contains(sub) || a.subs.contains(&(sub.to_string(), sup.to_string()))
}

const UNION: &str = "SubClassOf(:X ObjectUnionOf(:Y :Z))";

#[test]
fn functional_data_properties_no_longer_keep_tier_d_from_object_unions() {
    let body = "FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectUnionOf(:B :C))\n\
         SubClassOf(:B :D)\n\
         SubClassOf(:C :D)";
    let (sat, a, stats) = run(body, Opts::default());
    assert!(sat.dl_data_last, "the answer comes from the data attempt");
    assert!(sat.dl_data_why.is_none());
    assert_eq!(stats.tier, Tier::Disjunctive);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "D"));
    // before data attempts the Horn rules took the run and left the union out
    let b = baseline(body);
    assert!(!holds(&b, "A", "D"));
    assert!(!b.excluded.is_empty());
}

#[test]
fn two_values_of_a_functional_property_in_disjunctions_give_the_other_disjuncts() {
    // A ⊑ B ⊔ d=1, A ⊑ C ⊔ d=2 and d functional give A ⊑ B ⊔ C, so A ⊑ E
    let premises = "SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)";
    let body = format!("FunctionalDataProperty(:d)\n{premises}");
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "E"));
    // without the functionality there is a model of A with both values and neither B nor C
    let (sat, a, _) = run(premises, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(!holds(&a, "A", "E"));
    assert!(!a.unsat.contains("A"));
}

#[test]
fn a_universal_meets_the_value_of_a_successor() {
    // the spec's first example: the successor of A holds d=1 and d=2 with d functional
    let body = format!(
        "FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(:A ObjectAllValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:B DataHasValue(:d \"2\"^^xsd:integer))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(a.unsat.contains("A"));
    assert!(!a.unsat.contains("B"));
}

#[test]
fn a_boolean_value_is_true_or_false() {
    let body = format!(
        "SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n\
         SubClassOf(DataHasValue(:d \"true\"^^xsd:boolean) :B)\n\
         SubClassOf(DataHasValue(:d \"false\"^^xsd:boolean) :B)\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "B"));
    // one value alone covers nothing
    let body = format!(
        "SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n\
         SubClassOf(DataHasValue(:d \"true\"^^xsd:boolean) :B)\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(!holds(&a, "A", "B"));
}

#[test]
fn a_cover_inside_a_negative_existential_reaches_its_filler() {
    // the atoms occur only in the fillers of existential restrictions on the left, which
    // the registered body atoms must reach as the run with every atom a body atom does
    let body = format!(
        "SubClassOf(:A ObjectSomeValuesFrom(:r DataSomeValuesFrom(:d xsd:boolean)))\n\
         SubClassOf(ObjectSomeValuesFrom(:r DataHasValue(:d \"true\"^^xsd:boolean)) :B)\n\
         SubClassOf(ObjectSomeValuesFrom(:r DataHasValue(:d \"false\"^^xsd:boolean)) :B)\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(holds(&a, "A", "B"));
    let (sat, all, _) = run(
        &body,
        Opts {
            all_body: true,
            ..Opts::default()
        },
    );
    assert!(sat.dl_data_last);
    assert_eq!(a, all);
}

#[test]
fn the_registered_body_atoms_answer_as_every_atom_does() {
    let bodies = [
        format!(
            "SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n\
             SubClassOf(DataHasValue(:d \"true\"^^xsd:boolean) :B)\n\
             SubClassOf(DataHasValue(:d \"false\"^^xsd:boolean) :B)\n{UNION}"
        ),
        "FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)"
            .to_string(),
        format!(
            "DataPropertyRange(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"0\"^^xsd:integer xsd:maxInclusive \"1\"^^xsd:integer))\n\
             SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n\
             SubClassOf(DataHasValue(:d \"0\"^^xsd:integer) :B)\n\
             SubClassOf(DataHasValue(:d \"1\"^^xsd:integer) :C)\n\
             SubClassOf(:B :E)\n\
             SubClassOf(:C :E)\n{UNION}"
        ),
        format!(
            "SubClassOf(:A DataAllValuesFrom(:d xsd:boolean))\n\
             SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n\
             SubClassOf(DataSomeValuesFrom(:d rdfs:Literal) :B)\n{UNION}"
        ),
    ];
    for body in &bodies {
        let (sat, reg, _) = run(body, Opts::default());
        assert!(sat.dl_data_last, "{body}");
        let (_, all, _) = run(
            body,
            Opts {
                all_body: true,
                ..Opts::default()
            },
        );
        assert_eq!(reg, all, "{body}");
        let (_, four, _) = run(
            body,
            Opts {
                threads: 4,
                ..Opts::default()
            },
        );
        assert_eq!(reg, four, "{body}");
    }
}

#[test]
fn a_range_and_a_cover_of_its_values() {
    let body = format!(
        "DataPropertyRange(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"0\"^^xsd:integer xsd:maxInclusive \"1\"^^xsd:integer))\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n\
         SubClassOf(DataHasValue(:d \"0\"^^xsd:integer) :B)\n\
         SubClassOf(DataHasValue(:d \"1\"^^xsd:integer) :C)\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "E"));
    assert!(!holds(&a, "A", "B"));
}

#[test]
fn a_minimum_past_the_values_of_its_range_is_empty() {
    let body = format!(
        "SubClassOf(:A DataMinCardinality(3 :d DatatypeRestriction(xsd:integer xsd:minInclusive \"1\"^^xsd:integer xsd:maxInclusive \"2\"^^xsd:integer)))\n\
         SubClassOf(:B DataMinCardinality(2 :d DatatypeRestriction(xsd:integer xsd:minInclusive \"1\"^^xsd:integer xsd:maxInclusive \"2\"^^xsd:integer)))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(a.unsat.contains("A"));
    assert!(!a.unsat.contains("B"));
}

#[test]
fn a_value_counts_for_the_properties_above_it() {
    let body = format!(
        "SubDataPropertyOf(:d :e)\n\
         FunctionalDataProperty(:e)\n\
         SubClassOf(:A DataHasValue(:d \"1\"^^xsd:integer))\n\
         SubClassOf(:A DataHasValue(:e \"2\"^^xsd:integer))\n\
         SubClassOf(:B DataHasValue(:d \"1\"^^xsd:integer))\n\
         SubClassOf(:B DataHasValue(:e \"1\"^^xsd:integer))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(sat.dl_data_last);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(a.unsat.contains("A"));
    assert!(!a.unsat.contains("B"));
}

#[test]
fn a_data_property_domain_with_a_union_is_taken() {
    let body = "DataPropertyDomain(:d ObjectUnionOf(:B :C))\n\
         DataPropertyRange(:d xsd:boolean)\n\
         SubClassOf(:A DataHasValue(:d \"true\"^^xsd:boolean))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)";
    let (sat, a, stats) = run(body, Opts::default());
    assert!(sat.dl_data_last);
    assert_eq!(stats.tier, Tier::Disjunctive);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    assert!(holds(&a, "A", "E"));
}

#[test]
fn a_universal_on_the_left_declines_to_the_run_without_the_attempt() {
    let body = format!(
        "SubClassOf(DataAllValuesFrom(:d DatatypeRestriction(xsd:integer xsd:minInclusive \"5\"^^xsd:integer)) :C)\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(!sat.dl_data_last);
    assert!(sat.dl_data_why.is_some(), "the attempt ran and declined");
    assert_eq!(a, baseline(&body));
}

#[test]
fn an_exact_cardinality_on_the_left_keeps_the_horn_rules() {
    let body = format!("SubClassOf(DataExactCardinality(1 :d) :C)\n{UNION}");
    let (sat, a, _) = run(&body, Opts::default());
    assert!(!sat.dl_data_last);
    assert_eq!(a, baseline(&body));
}

#[test]
fn counting_object_axioms_keep_the_horn_rules() {
    // a functional object property, which Tier D without counting leaves out
    let body = format!(
        "FunctionalObjectProperty(:r)\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(!sat.dl_data_last);
    assert!(sat.dl_data_why.is_none(), "the probe asks for no attempt");
    assert_eq!(a, baseline(&body));
    // a nested data restriction beside a maximum in a positive position: the Horn rules
    // take the axiom, so the accepted axioms are those of the run without the attempt
    let body = format!(
        "SubClassOf(DataHasValue(:d \"1\"^^xsd:integer) ObjectMaxCardinality(1 :r))\n{UNION}"
    );
    let (sat, a, _) = run(&body, Opts::default());
    assert!(!sat.dl_data_last);
    assert!(sat.dl_data_why.is_none());
    assert_eq!(a, baseline(&body));
}

/// Runs `body`, then each edit in turn on the same saturation, and compares every answer
/// with a fresh run of the same axioms, with the attempt and without it.
fn edits(body: &str, o: Opts, steps: &[(&[&str], &[&str])]) -> Vec<(bool, Option<String>)> {
    let mut held = axioms(body);
    let mut sat = fresh(o);
    let all: Vec<&AxiomKind> = held.iter().collect();
    let out = sat.saturate(&all, None, &limits(o)).unwrap();
    let mut text = body.to_string();
    let names = classes(body);
    let first = answer(&sat, out.consistent, &names);
    if !sat.dl_data_last {
        assert_eq!(first, baseline(&text), "first run, as the baseline");
    }
    let mut seen = vec![(sat.dl_data_last, sat.dl_data_why.clone())];
    for (added, removed) in steps {
        let add: Vec<AxiomKind> = added.iter().flat_map(|a| axioms(a)).collect();
        let rem: Vec<AxiomKind> = removed.iter().flat_map(|a| axioms(a)).collect();
        for r in &rem {
            let i = held.iter().position(|k| k == r).expect("a held axiom");
            held.remove(i);
        }
        held.extend(add.iter().cloned());
        for r in *removed {
            text = text.replacen(r, "", 1);
        }
        for a in *added {
            text.push('\n');
            text.push_str(a);
        }
        let all: Vec<&AxiomKind> = held.iter().collect();
        let add_refs: Vec<&AxiomKind> = add.iter().collect();
        let rem_refs: Vec<&AxiomKind> = rem.iter().collect();
        sat.dl_data_why = None;
        let out = sat
            .saturate(
                &all,
                Some(Changes {
                    added: &add_refs,
                    removed: &rem_refs,
                }),
                &limits(o),
            )
            .unwrap();
        let got = answer(&sat, out.consistent, &names);
        let (_, again, _) = run(&text, o);
        assert_eq!(got, again, "after an edit, as a fresh run: {text}");
        // a run whose attempt declines answers as a run without it
        if !sat.dl_data_last {
            assert_eq!(
                got,
                baseline(&text),
                "after an edit, as the baseline: {text}"
            );
        }
        seen.push((sat.dl_data_last, sat.dl_data_why.clone()));
    }
    seen
}

#[test]
fn a_decline_at_the_cap_after_a_valid_clause_answers_as_the_run_without_the_attempt() {
    // the component of :d has one atom, whose conflict is a clause, and the one of :e has
    // four, whose sets pass the cap before its clauses are in
    let empty = "SubClassOf(:A DataMinCardinality(3 :d DatatypeRestriction(xsd:integer xsd:minInclusive \"1\"^^xsd:integer xsd:maxInclusive \"2\"^^xsd:integer)))";
    let body = format!(
        "{empty}\n\
         SubClassOf(:B1 DataHasValue(:e \"1\"^^xsd:integer))\n\
         SubClassOf(:B2 DataHasValue(:e \"2\"^^xsd:integer))\n\
         SubClassOf(:B3 DataHasValue(:e \"3\"^^xsd:integer))\n\
         SubClassOf(:B4 DataHasValue(:e \"4\"^^xsd:integer))\n{UNION}"
    );
    let o = Opts {
        cap: Some(8),
        ..Opts::default()
    };
    let seen = edits(
        &body,
        o,
        &[
            // two atoms of :e stay under the cap, so the attempt takes the run
            (
                &[],
                &[
                    "SubClassOf(:B3 DataHasValue(:e \"3\"^^xsd:integer))",
                    "SubClassOf(:B4 DataHasValue(:e \"4\"^^xsd:integer))",
                ],
            ),
            // the datatype axiom goes, and the attempt takes the rest
            (&[], &[empty]),
            // a fourth atom of :e again passes the cap
            (
                &[
                    "SubClassOf(:B3 DataHasValue(:e \"3\"^^xsd:integer))",
                    "SubClassOf(:B4 DataHasValue(:e \"4\"^^xsd:integer))",
                ],
                &[],
            ),
        ],
    );
    assert!(!seen[0].0);
    assert!(
        seen[0].1.as_deref().is_some_and(|w| w.contains("Cap")),
        "{seen:?}"
    );
    assert!(seen[1].0, "{seen:?}");
    assert!(seen[2].0, "{seen:?}");
    assert!(!seen[3].0, "{seen:?}");
}

#[test]
fn a_range_the_checker_refuses_declines_and_its_removal_lets_the_attempt_take_the_run() {
    let refused =
        "SubClassOf(:P DataSomeValuesFrom(:d DatatypeRestriction(xsd:string xsd:pattern \"a*\")))";
    let body = format!(
        "{refused}\n\
         FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)"
    );
    let seen = edits(&body, Opts::default(), &[(&[], &[refused])]);
    assert!(!seen[0].0, "{seen:?}");
    assert!(
        seen[0].1.is_some(),
        "the attempt ran and declined: {seen:?}"
    );
    assert!(seen[1].0, "{seen:?}");
}

#[test]
fn a_universal_on_the_left_added_and_removed() {
    let universal = "SubClassOf(DataAllValuesFrom(:d xsd:boolean) :C)";
    let body = format!(
        "SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n\
         SubClassOf(DataHasValue(:d \"true\"^^xsd:boolean) :B)\n\
         SubClassOf(DataHasValue(:d \"false\"^^xsd:boolean) :B)\n{UNION}"
    );
    let seen = edits(
        &body,
        Opts::default(),
        &[(&[universal], &[]), (&[], &[universal])],
    );
    assert!(seen[0].0, "{seen:?}");
    assert!(!seen[1].0 && seen[1].1.is_some(), "{seen:?}");
    assert!(seen[2].0, "{seen:?}");
}

#[test]
fn a_data_attempt_takes_the_data_and_the_next_edit_runs_from_nothing() {
    // the run that `dt_wiring_tests` keeps incremental without the attempt; with it the
    // data axiom is taken, and the attempt keeps no contexts for the next run
    let base = axioms(
        "SubClassOf(:X ObjectUnionOf(:Y :Z))\n\
         SubClassOf(:Y :U)\n\
         SubClassOf(:Z :U)\n\
         SubClassOf(:A DataHasValue(:d \"1\"^^xsd:int))",
    );
    let add = axioms("SubClassOf(:W :V)");
    let mut all = base.clone();
    all.extend(add.clone());
    let base_refs: Vec<&AxiomKind> = base.iter().collect();
    let all_refs: Vec<&AxiomKind> = all.iter().collect();
    let add_refs: Vec<&AxiomKind> = add.iter().collect();
    let limits = limits(Opts::default());
    let mut sat = Saturation::new();
    sat.saturate(&base_refs, None, &limits).unwrap();
    assert!(sat.dl_data_last);
    assert!(sat.excluded().is_empty(), "{:?}", sat.excluded());
    let out = sat
        .saturate(
            &all_refs,
            Some(Changes {
                added: &add_refs,
                removed: &[],
            }),
            &limits,
        )
        .unwrap();
    assert!(sat.dl_data_last);
    assert!(!out.stats.incremental);
    assert!(sat.excluded().is_empty(), "{:?}", sat.excluded());
}

#[test]
fn a_component_past_the_cap_declines_before_any_check() {
    // 80 atoms of one property: 2^80 sets of heads, which decline at once
    let mut body = String::new();
    for i in 0..80 {
        body.push_str(&format!(
            "SubClassOf(:A{i} DataSomeValuesFrom(:d DataOneOf(\"{i:0>120}\"^^xsd:string \"x{i:0>120}\"^^xsd:string)))\n"
        ));
    }
    let (sat, a, stats) = run(&body, Opts::default());
    assert!(!sat.dl_data_last);
    assert!(
        sat.dl_data_why
            .as_deref()
            .is_some_and(|w| w.contains("Cap")),
        "{:?}",
        sat.dl_data_why
    );
    let (_, b, base) = run(
        &body,
        Opts {
            no_probe: true,
            ..Opts::default()
        },
    );
    assert_eq!(a, b);
    // the discarded passes cost about what the run without them costs
    assert!(
        stats.peak_memory <= base.peak_memory.saturating_mul(2).saturating_add(1 << 20),
        "{} against {}",
        stats.peak_memory,
        base.peak_memory
    );
}

#[test]
fn an_edit_that_cannot_change_the_tier_after_a_decline_stays_incremental() {
    let body = format!(
        "SubClassOf(DataAllValuesFrom(:d xsd:boolean) :C)\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n{UNION}"
    );
    let add = axioms("SubClassOf(:W :V)");
    let add_refs: Vec<&AxiomKind> = add.iter().collect();
    let mut incremental = Vec::new();
    for no_probe in [false, true] {
        let o = Opts {
            no_probe,
            ..Opts::default()
        };
        let mut held = axioms(&body);
        let mut sat = fresh(o);
        let all: Vec<&AxiomKind> = held.iter().collect();
        sat.saturate(&all, None, &limits(o)).unwrap();
        assert!(!sat.dl_data_last);
        held.extend(add.iter().cloned());
        let all: Vec<&AxiomKind> = held.iter().collect();
        let out = sat
            .saturate(
                &all,
                Some(Changes {
                    added: &add_refs,
                    removed: &[],
                }),
                &limits(o),
            )
            .unwrap();
        incremental.push(out.stats.incremental);
    }
    assert_eq!(incremental[0], incremental[1], "{incremental:?}");
}

#[test]
fn property_disjointness_and_datatype_definitions_answer_as_the_run_without_the_attempt() {
    for extra in [
        "DisjointDataProperties(:d :e)\nSubClassOf(:B DataHasValue(:e \"1\"^^xsd:integer))",
        "DatatypeDefinition(:small DatatypeRestriction(xsd:integer xsd:maxInclusive \"3\"^^xsd:integer))\nSubClassOf(:B DataSomeValuesFrom(:d :small))",
    ] {
        let body = format!(
            "{extra}\n\
             SubClassOf(:A DataHasValue(:d \"1\"^^xsd:integer))\n{UNION}"
        );
        let (sat, a, _) = run(&body, Opts::default());
        assert!(!sat.dl_data_last, "{body}");
        assert_eq!(a, baseline(&body), "{body}");
    }
}

#[test]
fn a_cancellation_during_the_attempt_stops_the_run() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let body = format!(
        "FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:B :E)\n\
         SubClassOf(:C :E)\n{UNION}"
    );
    let (_, full, _) = run(&body, Opts::default());
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let mut stopped = 0;
    for k in 0..400 {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let l = Limits {
            threads: 1,
            // once it answers true it stays true, as a caller's flag does
            cancelled: Some(Arc::new(move || c.fetch_add(1, Ordering::Relaxed) >= k)),
            counting: false,
            ..Limits::default()
        };
        let mut sat = fresh(Opts::default());
        match sat.saturate(&all, None, &l) {
            Err(Error::Cancelled) => stopped += 1,
            Ok(out) => {
                // a run that the cancellation missed answers in full, never as the
                // run without the attempt
                assert!(sat.dl_data_last, "k = {k}");
                assert_eq!(
                    answer(&sat, out.consistent, &classes(&body)),
                    full,
                    "k = {k}"
                );
            }
            Err(e) => panic!("k = {k}: {e:?}"),
        }
    }
    assert!(stopped > 0);
}

#[test]
fn a_restriction_over_the_bottom_data_property_is_empty_in_the_attempt() {
    // the bottom data property is no checker property, so the normalization of the
    // attempt keeps the restriction over it as a lattice restriction, and the index's
    // roles under the bottom property relate nothing, so the disjunct is empty
    for disjunct in [
        "DataHasValue(owl:bottomDataProperty \"1\"^^xsd:integer)",
        "DataSomeValuesFrom(owl:bottomDataProperty xsd:integer)",
    ] {
        let body = format!(
            "SubClassOf(:X DataHasValue(:d \"1\"^^xsd:integer))\n\
             SubClassOf(:A ObjectUnionOf(:B {disjunct}))\n{UNION}"
        );
        let (sat, a, _) = run(&body, Opts::default());
        assert!(sat.dl_data_last, "{body}");
        assert!(holds(&a, "A", "B"), "{a:?}");
        assert!(a.excluded.is_empty(), "{a:?}");
    }
}

#[test]
fn removing_an_object_maximum_after_a_decline_lets_the_attempt_take_the_run() {
    for (body, max) in [
        (
            "FunctionalDataProperty(:d)\n\
             SubClassOf(:X ObjectUnionOf(:Y :Z))\n\
             SubClassOf(:Y :W)\n\
             SubClassOf(:Z :W)",
            "SubClassOf(:U ObjectMaxCardinality(2 :r))",
        ),
        (
            "SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n\
             SubClassOf(:X ObjectUnionOf(:Y :Z))\n\
             SubClassOf(:Y :W)\n\
             SubClassOf(:Z :W)",
            "SubClassOf(:P ObjectMaxCardinality(2 :r :Q))",
        ),
    ] {
        let body = format!("{body}\n{max}");
        let seen = edits(&body, Opts::default(), &[(&[], &[max])]);
        assert!(!seen[0].0 && seen[0].1.is_some(), "{seen:?}");
        assert!(seen[1].0, "{seen:?}");
    }
}

#[test]
fn a_union_added_after_a_decline_answers_as_a_fresh_run() {
    let universal = "SubClassOf(DataAllValuesFrom(:d xsd:boolean) :C)";
    let body = format!(
        "{universal}\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n{UNION}"
    );
    let seen = edits(
        &body,
        Opts::default(),
        &[
            (&["SubClassOf(:P ObjectUnionOf(:Q :R))"], &[]),
            (&[], &[universal]),
        ],
    );
    assert!(!seen[0].0 && seen[0].1.is_some(), "{seen:?}");
    assert!(!seen[1].0, "{seen:?}");
    assert!(seen[2].0, "{seen:?}");
}

#[test]
fn a_declined_attempt_ends_its_pass_before_the_clauses() {
    // a key over a checker property is used in part by the EL normalization, and a
    // universal on the left is left out by Tier D; either ends the attempt's pass at once
    let mut why = Vec::new();
    for body in [
        format!(
            "HasKey(:K () (:d))\n\
             SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
             SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n{UNION}"
        ),
        format!(
            "SubClassOf(DataAllValuesFrom(:d xsd:boolean) :C)\n\
             SubClassOf(:A DataSomeValuesFrom(:d xsd:boolean))\n{UNION}"
        ),
    ] {
        let (sat, a, _) = run(&body, Opts::default());
        assert!(!sat.dl_data_last, "{body}");
        assert_eq!(sat.dl_data_wired, 0, "{body}: {:?}", sat.dl_data_why);
        assert_eq!(a, baseline(&body), "{body}");
        why.push(sat.dl_data_why.clone().unwrap_or_default());
    }
    assert!(why[0].contains("used in part"), "{why:?}");
    assert!(why[1].contains("leaves out axiom"), "{why:?}");
}

#[test]
fn a_cancellation_seen_once_during_the_attempt_stops_the_run() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // many independent properties, so the preparation and the publication of the clauses
    // poll as well as the enumeration
    let mut body = String::from(UNION);
    for i in 0..40 {
        body.push_str(&format!(
            "\nFunctionalDataProperty(:d{i})\n\
             SubClassOf(:A{i} ObjectUnionOf(:B{i} DataHasValue(:d{i} \"1\"^^xsd:integer)))\n\
             SubClassOf(:A{i} ObjectUnionOf(:C{i} DataHasValue(:d{i} \"2\"^^xsd:integer)))"
        ));
    }
    let (_, full, _) = run(&body, Opts::default());
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let names = classes(&body);
    let mut stopped = 0;
    for k in (0..4000).step_by(7) {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let l = Limits {
            threads: 1,
            // it answers true once, as a caller's one-shot signal does
            cancelled: Some(Arc::new(move || c.fetch_add(1, Ordering::Relaxed) == k)),
            ..Limits::default()
        };
        let mut sat = fresh(Opts::default());
        match sat.saturate(&all, None, &l) {
            Err(Error::Cancelled) => stopped += 1,
            Ok(out) => {
                assert!(sat.dl_data_last, "k = {k}");
                assert_eq!(answer(&sat, out.consistent, &names), full, "k = {k}");
            }
            Err(e) => panic!("k = {k}: {e:?}"),
        }
    }
    assert!(stopped > 0);
}

#[test]
fn a_memory_cap_stops_or_admits_the_attempt_within_it() {
    let mut body = String::from(UNION);
    for i in 0..40 {
        body.push_str(&format!(
            "\nFunctionalDataProperty(:d{i})\n\
             SubClassOf(:A{i} ObjectUnionOf(:B{i} DataHasValue(:d{i} \"1\"^^xsd:integer)))\n\
             SubClassOf(:A{i} ObjectUnionOf(:C{i} DataHasValue(:d{i} \"2\"^^xsd:integer)))"
        ));
    }
    let (_, _, stats) = run(&body, Opts::default());
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let (mut refused, mut taken) = (0, 0);
    for i in 1..=24 {
        let cap = stats.peak_memory.saturating_mul(i) / 20;
        let l = Limits {
            threads: 1,
            max_memory: Some(cap),
            counting: false,
            ..Limits::default()
        };
        let mut sat = fresh(Opts::default());
        match sat.saturate(&all, None, &l) {
            // a run whose Tier D passed the cap answers with the Horn rules and reports the
            // refused request as its peak, as every such run does
            Ok(out) => {
                assert!(
                    out.stats.dl_over_budget || out.stats.peak_memory <= cap,
                    "{} past the cap of {cap}",
                    out.stats.peak_memory
                );
                taken += usize::from(sat.dl_data_last);
            }
            Err(Error::Memory { .. }) => refused += 1,
            Err(e) => panic!("cap {cap}: {e:?}"),
        }
    }
    assert!(refused > 0 && taken > 0, "{refused} refused, {taken} taken");
}

#[test]
fn removing_a_deep_el_axiom_after_a_decline_lets_the_attempt_take_the_run() {
    // an existential nested past the depth that the EL normalization takes is inside
    // OWL 2 EL and neutral to the tier, yet the normalization uses it in part, which
    // declines the attempt; its removal must let the attempt take the run again
    let base = "FunctionalDataProperty(:d)\n\
                SubClassOf(:X ObjectUnionOf(:Y :Z))\n\
                SubClassOf(:Y :W)\n\
                SubClassOf(:Z :W)";
    let mut nested = ClassExpression::Class(Class::new("urn:dt:Leaf"));
    for _ in 0..257 {
        nested = ClassExpression::some(ObjectProperty::new("urn:dt:r"), nested);
    }
    let deep = AxiomKind::SubClassOf(ClassExpression::Class(Class::new("urn:dt:Deep")), nested);
    assert!(tier_neutral(&deep) && el_break(&deep).is_none());
    let o = Opts::default();
    let mut held = axioms(base);
    held.push(deep.clone());
    let mut sat = fresh(o);
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.saturate(&all, None, &limits(o)).unwrap();
    assert!(!sat.dl_data_last);
    assert!(
        sat.dl_data_why
            .as_deref()
            .is_some_and(|w| w.contains("used in part")),
        "the attempt ran and declined on the deep axiom: {:?}",
        sat.dl_data_why
    );
    held.pop();
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.dl_data_why = None;
    let out = sat
        .saturate(
            &all,
            Some(Changes {
                added: &[],
                removed: &[&deep],
            }),
            &limits(o),
        )
        .unwrap();
    let got = answer(&sat, out.consistent, &classes(base));
    let (_, again, _) = run(base, o);
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert_eq!(got, again);
    assert!(holds(&got, "X", "W"), "{got:?}");
}

/// Resets the probe of the clauses' preparation and publication when a test ends.
struct Probe;

impl Probe {
    fn on(full: bool) -> Probe {
        use super::dl_data::probe;
        probe::reset();
        probe::ON.with(|c| c.set(true));
        probe::FULL.with(|c| c.set(full));
        Probe
    }

    fn report(&self) -> super::dl_data::probe::Report {
        super::dl_data::probe::REPORT.with(std::cell::Cell::get)
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        use super::dl_data::probe;
        probe::reset();
        probe::ON.with(|c| c.set(false));
        probe::FULL.with(|c| c.set(false));
    }
}

/// Independent checker components, each a functional property with two values, and
/// `subs` named subclass axioms beside them.
fn components(n: usize, subs: usize) -> String {
    let mut body = String::from(UNION);
    for i in 0..n {
        body.push_str(&format!(
            "\nFunctionalDataProperty(:d{i})\n\
             SubClassOf(:A{i} ObjectUnionOf(:B{i} DataHasValue(:d{i} \"1\"^^xsd:integer)))\n\
             SubClassOf(:A{i} ObjectUnionOf(:C{i} DataHasValue(:d{i} \"2\"^^xsd:integer)))"
        ));
    }
    for i in 0..subs {
        body.push_str(&format!("\nSubClassOf(:P{i} :Q{i})"));
    }
    body
}

#[test]
fn the_preparation_and_the_publication_admit_every_allocation_first() {
    // the counting allocator compares the live bytes at every allocation with the bytes
    // the meter admitted, and the publication starts with full destinations
    let body = components(40, 2000);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    for full in [false, true] {
        let p = Probe::on(full);
        let o = Opts::default();
        let mut sat = fresh(o);
        sat.saturate(&all, None, &limits(o)).unwrap();
        let r = p.report();
        assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
        assert!(r.prepare.events > 0 && r.prepare.admitted > 0, "{r:?}");
        assert!(r.publish.events > 0 && r.publish.admitted > 0, "{r:?}");
        assert_eq!(
            (r.prepare.over, r.publish.over, r.excess),
            (0, 0, 0),
            "full {full}: {r:?}"
        );
    }
}

#[test]
fn a_refused_admission_in_the_preparation_or_the_publication_allocates_nothing_after_it() {
    let body = components(40, 0);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let grows = {
        let p = Probe::on(true);
        let mut sat = fresh(o);
        sat.saturate(&all, None, &limits(o)).unwrap();
        assert!(sat.dl_data_last);
        p.report().grows
    };
    assert!(grows > 0);
    let mut hit = [0usize; 4];
    for n in 1..=grows {
        let p = Probe::on(true);
        super::dl_data::probe::REFUSE.with(|c| c.set(Some(n)));
        let mut sat = fresh(o);
        let res = sat.saturate(&all, None, &limits(o));
        let r = p.report();
        // the refusal latches, so the meter counts no admission after it; a refusal
        // between the phases counts as phase 0, and one at the enumeration or at the
        // shared ranges' first table as phase 2
        assert_eq!(r.grows, n, "n = {n}: {r:?}");
        hit[usize::from(r.refused_in)] += 1;
        match &res {
            Ok(_) => assert!(!sat.dl_data_last, "n = {n}: a refused attempt took the run"),
            Err(Error::Memory { .. }) => {}
            Err(e) => panic!("n = {n}: {e:?}"),
        }
        assert_eq!(
            (r.prepare.after_refusal, r.publish.after_refusal),
            (0, 0),
            "n = {n}: {r:?}"
        );
        assert_eq!((r.prepare.over, r.publish.over), (0, 0), "n = {n}: {r:?}");
    }
    assert!(hit[1] > 0 && hit[3] > 0, "refusals by phase {hit:?}");
}

#[test]
fn a_stop_in_the_preparation_or_the_publication_ends_its_loops_at_once() {
    // enough components that the publication polls, and enough roots that the
    // preparation's walk of the axioms polls many times
    let body = components(100, 300);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let polls = {
        let p = Probe::on(false);
        let mut sat = fresh(o);
        sat.saturate(&all, None, &limits(o)).unwrap();
        assert!(sat.dl_data_last);
        p.report().polls
    };
    assert!(polls > 0);
    let mut hit = [0usize; 4];
    for n in 1..=polls {
        let p = Probe::on(false);
        super::dl_data::probe::STOP.with(|c| c.set(Some(n)));
        let mut sat = fresh(o);
        let res = sat.saturate(&all, None, &limits(o));
        let r = p.report();
        assert!(matches!(res, Err(Error::Cancelled)), "n = {n}: {res:?}");
        hit[usize::from(r.stopped_in)] += 1;
        assert!(r.after_latch <= 4, "n = {n}: {r:?}");
    }
    assert!(hit[1] > 0 && hit[3] > 0, "stops by phase {hit:?}");
}

#[test]
fn the_refreshed_baseline_counts_the_spare_slots_of_the_tier_d_clauses() {
    // spare slots that the normalization leaves in the Tier D clauses live beside the
    // attempt's scratch, so the refreshed baseline counts them, and a cap that only an
    // omission of them meets refuses the attempt before its preparation
    let body = components(8, 0);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let (base0, cap0, peak0) = {
        let p = Probe::on(false);
        let mut sat = fresh(o);
        let out = sat.saturate(&all, None, &limits(o)).unwrap();
        assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
        let r = p.report();
        assert!(r.dl_clauses > 0, "{r:?}");
        (r.base, r.dl_capacity, out.stats.peak_memory)
    };
    let slot = std::mem::size_of::<(Vec<super::index::Ex>, Vec<super::index::Ex>)>();
    // several times the whole run's peak
    let spare = peak0.saturating_mul(4) / slot + 1;
    {
        let p = Probe::on(false);
        super::dl_data::probe::SPARE.with(|c| c.set(spare));
        let mut sat = fresh(o);
        sat.saturate(&all, None, &limits(o)).unwrap();
        let r = p.report();
        // the reserve keeps the spare slots the normalization left, so the table holds
        // `r.dl_capacity - cap0` more slots than without it
        let more = r.dl_capacity.saturating_sub(cap0).saturating_mul(slot);
        assert!(
            more >= spare.saturating_sub(cap0).saturating_mul(slot),
            "{r:?}"
        );
        assert!(
            r.base.saturating_sub(base0) >= more,
            "the baseline grew {} for {more} spare bytes",
            r.base.saturating_sub(base0)
        );
    }
    let cap = peak0.saturating_mul(2);
    let capped = Limits {
        threads: 1,
        max_memory: Some(cap),
        ..Limits::default()
    };
    // the control under the same cap takes the attempt
    {
        let _p = Probe::on(false);
        let mut sat = fresh(o);
        sat.saturate(&all, None, &capped).unwrap();
        assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    }
    let p = Probe::on(false);
    super::dl_data::probe::SPARE.with(|c| c.set(spare));
    let mut sat = fresh(o);
    let res = sat.saturate(&all, None, &capped);
    let r = p.report();
    match &res {
        Err(Error::Memory { .. }) => {}
        Ok(out) => assert!(
            out.stats.dl_over_budget || !sat.dl_data_last,
            "the attempt took the run under the cap of {cap}: {r:?}"
        ),
        Err(e) => panic!("{e:?}"),
    }
    assert_eq!(
        r.prepare.events, 0,
        "the refusal precedes the preparation: {r:?}"
    );
}

/// A Tier D data attempt whose only atom is an unqualified minimum, which converts no
/// data range, so the shared ranges have no table when the attempt starts.
const UNQUALIFIED: &str = "SubClassOf(:A DataMinCardinality(2 :d))\n\
     SubClassOf(:X ObjectUnionOf(:Y :Z))";

#[test]
fn the_shared_ranges_table_is_admitted_before_it_is_made_and_only_for_jobs() {
    let ax = axioms(UNQUALIFIED);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let p = Probe::on(false);
    let mut sat = fresh(o);
    sat.saturate(&all, None, &limits(o)).unwrap();
    let r = p.report();
    assert!(sat.dl_data_wired > 0, "{:?}", sat.dl_data_why);
    assert_eq!(r.tables, 1, "{r:?}");
    assert!(r.table.events > 0 && r.table.admitted > 0, "{r:?}");
    assert_eq!(
        r.table.over, 0,
        "the table's constructor passed its grant: {r:?}"
    );
    drop(p);
    // an attempt without atoms has no job and makes no table
    let body = "FunctionalDataProperty(:d)\n{UNION}".replace("{UNION}", UNION);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let p = Probe::on(false);
    let mut sat = fresh(o);
    sat.saturate(&all, None, &limits(o)).unwrap();
    let r = p.report();
    assert!(sat.dl_data_wired > 0, "{:?}", sat.dl_data_why);
    assert_eq!(r.tables, 0, "an attempt without jobs made a table: {r:?}");
}

/// The meter's steps of the walks of one data attempt on `body`.
fn walk_ticks(body: &str) -> super::dl_data::probe::Report {
    let ax = axioms(body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let o = Opts::default();
    let p = Probe::on(false);
    let mut sat = fresh(o);
    sat.saturate(&all, None, &limits(o)).unwrap();
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    p.report()
}

/// `n` clauses without premises, which the walk of the roots reads as rows with no
/// entry, beside one component.
fn empty_premises(n: usize) -> String {
    let mut body = components(1, 0);
    for i in 0..n {
        body.push_str(&format!(
            "\nSubClassOf(owl:Thing ObjectUnionOf(:Top :Top{i}))"
        ));
    }
    body
}

/// `n` components whose enumeration finds no clause, which the publication reads as
/// empty outputs, each with its own data property that the held bytes count, beside one
/// component.
fn quiet_components(n: usize) -> String {
    let mut body = components(1, 0);
    for i in 0..n {
        body.push_str(&format!(
            "\nSubClassOf(:Q{i} DataSomeValuesFrom(:q{i} xsd:integer))"
        ));
    }
    body
}

#[test]
fn clauses_without_premises_step_the_walk_of_the_roots() {
    let n = 4 * super::dl_data::POLL;
    let d = walk_ticks(&empty_premises(n))
        .root_ticks
        .saturating_sub(walk_ticks(&empty_premises(0)).root_ticks);
    assert!(d >= n, "{d} root steps for {n} clauses without premises");
}

#[test]
fn empty_outputs_step_the_publication() {
    let n = 4 * super::dl_data::POLL;
    let d = walk_ticks(&quiet_components(n))
        .publish_ticks
        .saturating_sub(walk_ticks(&quiet_components(0)).publish_ticks);
    // the sizing pass and the insertion each step once per output
    assert!(d >= 2 * n, "{d} publication steps for {n} empty outputs");
}

#[test]
fn the_held_bytes_step_across_the_data_properties() {
    let n = 4 * super::dl_data::POLL;
    let d = walk_ticks(&quiet_components(n))
        .held_ticks
        .saturating_sub(walk_ticks(&quiet_components(0)).held_ticks);
    assert!(
        d >= n,
        "{d} steps of the held bytes for {n} more data properties"
    );
}

// --- Data attempts in runs that count (roadmap item 1386) ---

fn counting() -> Opts {
    Opts {
        counting: true,
        ..Opts::default()
    }
}

/// `o` as a run before data attempts.
fn before(o: Opts) -> Opts {
    Opts {
        no_probe: true,
        ..o
    }
}

/// Runs `body` with `o` at one and four threads and asserts that the answers agree, that
/// both come from a data attempt that takes every axiom, and returns the answer.
fn attempt(body: &str, o: Opts) -> Answer {
    let (sat, a, stats) = run(body, Opts { threads: 1, ..o });
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    // a run counts exactly when it may and the body has a construct that needs counting
    let needs = [
        "ObjectMinCardinality(",
        "ObjectMaxCardinality(",
        "ObjectExactCardinality(",
        "FunctionalObjectProperty(",
        "InverseFunctionalObjectProperty(",
        "DisjointObjectProperties(",
        "AsymmetricObjectProperty(",
    ]
    .iter()
    .any(|c| body.contains(c));
    assert_eq!(sat.dl_counted, o.counting && needs);
    assert!(sat.dl_data_why.is_none());
    assert_eq!(stats.tier, Tier::Disjunctive);
    assert!(a.excluded.is_empty(), "{:?}", a.excluded);
    let (sat4, a4, _) = run(body, Opts { threads: 4, ..o });
    assert!(sat4.dl_data_last, "{:?}", sat4.dl_data_why);
    assert_eq!(a, a4, "one and four threads");
    a
}

#[test]
fn a_counting_run_takes_functional_object_properties_beside_data() {
    // the twin of counting_object_axioms_keep_the_horn_rules
    let body = format!(
        "FunctionalObjectProperty(:r)\n\
         SubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n{UNION}"
    );
    let a = attempt(&body, counting());
    assert!(a.consistent && a.unsat.is_empty());
    // the counting run before data attempts left the union out
    assert!(!run(&body, before(counting())).1.excluded.is_empty());
    let body = format!(
        "SubClassOf(DataHasValue(:d \"1\"^^xsd:integer) ObjectMaxCardinality(1 :r))\n{UNION}"
    );
    let b = attempt(&body, counting());
    assert!(b.consistent && b.unsat.is_empty());
    assert!(!run(&body, before(counting())).1.excluded.is_empty());
    // without counting both keep the Horn rules, as before
    let (sat, _, _) = run(&body, Opts::default());
    assert!(!sat.dl_data_last && sat.dl_data_why.is_none());
}

#[test]
fn successors_merged_by_a_functional_object_property_meet_their_values() {
    // A's two r-successors are one, which holds d=1 and d=2 of a functional d
    let premises = "FunctionalObjectProperty(:r)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :C))\n\
         SubClassOf(:B DataHasValue(:d \"1\"^^xsd:integer))\n\
         SubClassOf(:C DataHasValue(:d VALUE))\n\
         EquivalentClasses(:BC ObjectIntersectionOf(:B :C))\n\
         SubClassOf(ObjectSomeValuesFrom(:r :BC) :E)";
    let functional = format!("FunctionalDataProperty(:d)\n{UNION}\n{premises}");
    let conflict = functional.replace("VALUE", "\"2\"^^xsd:integer");
    let a = attempt(&conflict, counting());
    assert!(a.unsat.contains("A"), "{a:?}");
    assert!(!a.unsat.contains("B") && !a.unsat.contains("C"));
    // the same value, or two values of a property that is not functional, keep A
    let same = functional.replace("VALUE", "\"1\"^^xsd:integer");
    let a = attempt(&same, counting());
    assert!(!a.unsat.contains("A") && holds(&a, "A", "E"), "{a:?}");
    let plain = format!("{UNION}\n{premises}").replace("VALUE", "\"2\"^^xsd:integer");
    let a = attempt(&plain, counting());
    assert!(!a.unsat.contains("A") && holds(&a, "A", "E"), "{a:?}");
    assert!(!a.unsat.contains("BC"));
}

#[test]
fn a_data_restriction_qualifies_a_maximum_and_an_exact_cardinality() {
    // both successors have an integer value, so at most one of them makes them one
    for bound in [
        "ObjectMaxCardinality(1 :r DataSomeValuesFrom(:d xsd:integer))",
        "ObjectExactCardinality(1 :r DataSomeValuesFrom(:d xsd:integer))",
    ] {
        let body = format!(
            "{UNION}\n\
             SubClassOf(:A {bound})\n\
             SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B DataHasValue(:d \"1\"^^xsd:integer))))\n\
             SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:C DataHasValue(:d \"2\"^^xsd:integer))))\n\
             EquivalentClasses(:BC ObjectIntersectionOf(:B :C))\n\
             SubClassOf(ObjectSomeValuesFrom(:r :BC) :E)"
        );
        let a = attempt(&body, counting());
        assert!(holds(&a, "A", "E"), "{bound}: {a:?}");
        assert!(!a.unsat.contains("A"));
        let a = attempt(&format!("FunctionalDataProperty(:d)\n{body}"), counting());
        assert!(a.unsat.contains("A"), "{bound}: {a:?}");
        // a value outside the qualifier keeps the successors apart
        let body = body.replace(
            "DataHasValue(:d \"2\"^^xsd:integer)",
            "DataHasValue(:d \"x\"^^xsd:string)",
        );
        let a = attempt(&format!("FunctionalDataProperty(:d)\n{body}"), counting());
        assert!(
            !a.unsat.contains("A") && !holds(&a, "A", "E"),
            "{bound}: {a:?}"
        );
    }
}

#[test]
fn a_data_restriction_qualifies_a_minimum_in_a_negative_position() {
    // A's two successors have different values of a functional d, so they are two
    let body = format!(
        "{UNION}\n\
         FunctionalDataProperty(:d)\n\
         SubClassOf(ObjectMinCardinality(2 :r DataSomeValuesFrom(:d xsd:integer)) :E)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:F ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:F ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:int)))"
    );
    let a = attempt(&body, counting());
    assert!(holds(&a, "A", "E"), "{a:?}");
    // the same value twice may be one successor
    assert!(!holds(&a, "F", "E"), "{a:?}");
}

#[test]
fn a_rooted_counting_run_merges_a_named_and_an_anonymous_successor() {
    let body = |value: &str| {
        format!(
            "{UNION}\n\
             FunctionalObjectProperty(:r)\n\
             FunctionalDataProperty(:d)\n\
             SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
             ClassAssertion(:A :a)\n\
             ObjectPropertyAssertion(:r :a :b)\n\
             DataPropertyAssertion(:d :b \"{value}\"^^xsd:integer)"
        )
    };
    let o = Opts {
        counting: true,
        rooted: true,
        ..Opts::default()
    };
    let a = attempt(&body("2"), o);
    assert!(!a.consistent, "{a:?}");
    let a = attempt(&body("1"), o);
    assert!(a.consistent, "{a:?}");
    // without the functionality of r the successors stay apart
    let a = attempt(&body("2").replace("FunctionalObjectProperty(:r)\n", ""), o);
    assert!(a.consistent, "{a:?}");
}

#[test]
fn counting_and_its_absence_agree_where_both_take_the_run() {
    for body in [
        format!(
            "FunctionalDataProperty(:d)\n\
             SubClassOf(:A ObjectUnionOf(:B DataHasValue(:d \"1\"^^xsd:integer)))\n\
             SubClassOf(:A ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
             SubClassOf(:B :E)\n\
             SubClassOf(:C :E)\n{UNION}"
        ),
        format!(
            "FunctionalDataProperty(:d)\n\
             SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
             SubClassOf(:A ObjectAllValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
             SubClassOf(:B DataHasValue(:d \"2\"^^xsd:integer))\n{UNION}"
        ),
    ] {
        let plain = attempt(&body, Opts::default());
        let counted = attempt(&body, counting());
        assert_eq!(plain, counted);
    }
}

#[test]
fn a_decline_without_counting_does_not_keep_a_counting_run_from_its_attempt() {
    // Tier D without counting leaves the maximum of two out, which the Horn rules do not
    // take, so the attempt declines; with counting it takes the run
    let body = format!(
        "FunctionalDataProperty(:d)\n\
         SubClassOf(:U ObjectMaxCardinality(2 :r))\n{UNION}"
    );
    let mut held = axioms(&body);
    let mut sat = fresh(Opts::default());
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.saturate(&all, None, &limits(Opts::default())).unwrap();
    assert!(!sat.dl_data_last && sat.dl_data_why.is_some());
    let add = axioms("SubClassOf(:W :V)");
    let add_refs: Vec<&AxiomKind> = add.iter().collect();
    held.extend(add.iter().cloned());
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.dl_data_why = None;
    let out = sat
        .saturate(
            &all,
            Some(Changes {
                added: &add_refs,
                removed: &[],
            }),
            &limits(counting()),
        )
        .unwrap();
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    let text = format!("{body}\nSubClassOf(:W :V)");
    let a = answer(&sat, out.consistent, &classes(&text));
    assert_eq!(a, attempt(&text, counting()));
}

#[test]
fn a_counting_restriction_in_a_data_property_domain_activates_counting() {
    // the only counting construct is inside DataPropertyDomain, in positive position
    let body = format!(
        "DataPropertyDomain(:d ObjectMaxCardinality(2 :r))\n\
         SubClassOf(:A DataHasValue(:d \"1\"^^xsd:integer))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :C))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :D))\n\
         DisjointClasses(:B :C :D)\n{UNION}"
    );
    let a = attempt(&body, counting());
    assert!(a.unsat.contains("A"), "{a:?}");
    assert!(!a.unsat.contains("B") && !a.unsat.contains("C") && !a.unsat.contains("D"));
    let relaxed = body.replace("ObjectMaxCardinality(2 :r)", "ObjectMaxCardinality(3 :r)");
    let a = attempt(&relaxed, counting());
    assert!(!a.unsat.contains("A"), "{a:?}");

    // rooted variant: a positive minimum >= 2 only requires counting in a rooted run
    let rooted_body = format!(
        "DataPropertyDomain(:d ObjectMinCardinality(2 :r :B))\n\
         DataPropertyAssertion(:d :a \"1\"^^xsd:integer)\n\
         EquivalentClasses(:B ObjectOneOf(:b))\n{UNION}"
    );
    let rooted_counting = Opts {
        counting: true,
        rooted: true,
        ..Opts::default()
    };
    let a = attempt(&rooted_body, rooted_counting);
    assert!(!a.consistent, "{a:?}");
    let two_ok = rooted_body.replace("ObjectOneOf(:b)", "ObjectOneOf(:b :c)");
    let a = attempt(&two_ok, rooted_counting);
    assert!(a.consistent, "{a:?}");
}

#[test]
fn a_decline_without_rooted_does_not_keep_a_rooted_run_from_its_attempt() {
    // ObjectOneOf outside EL makes the unrooted counting attempt decline; enabling
    // rooted alongside a neutral EL addition must probe again and take the attempt
    let body = format!(
        "FunctionalObjectProperty(:r)\n\
         SubClassOf(:B DataSomeValuesFrom(:d xsd:integer))\n\
         SubClassOf(:P ObjectOneOf(:a :b))\n{UNION}"
    );
    let mut held = axioms(&body);
    let mut sat = fresh(counting());
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.saturate(&all, None, &limits(counting())).unwrap();
    assert!(!sat.dl_data_last && sat.dl_data_why.is_some());
    let add = axioms("SubClassOf(:W :V)");
    let add_refs: Vec<&AxiomKind> = add.iter().collect();
    held.extend(add.iter().cloned());
    let all: Vec<&AxiomKind> = held.iter().collect();
    sat.dl_data_why = None;
    let rooted_counting = Opts {
        counting: true,
        rooted: true,
        ..Opts::default()
    };
    let out = sat
        .saturate(
            &all,
            Some(Changes {
                added: &add_refs,
                removed: &[],
            }),
            &limits(rooted_counting),
        )
        .unwrap();
    assert!(sat.dl_data_last, "{:?}", sat.dl_data_why);
    assert!(sat.dl_counted);
    let text = format!("{body}\nSubClassOf(:W :V)");
    let a = answer(&sat, out.consistent, &classes(&text));
    assert_eq!(a, attempt(&text, rooted_counting));
}

#[test]
fn a_counting_attempt_past_its_bound_answers_as_the_run_without_counting() {
    use std::fmt::Write as _;
    let mut body = String::from(
        "FunctionalObjectProperty(:r)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:int)))\n\
         SubClassOf(:Y :U)\n\
         SubClassOf(:Z :U)\n",
    );
    for i in 0..24 {
        writeln!(body, "SubClassOf(:X{i} ObjectUnionOf(:Y :Z))").unwrap();
    }
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let bounded = Limits {
        dl_work: Some(1),
        ..limits(counting())
    };
    let mut sat = fresh(counting());
    let out = sat.saturate(&all, None, &bounded).unwrap();
    assert!(out.stats.dl_counting_over, "{:?}", out.stats);
    assert!(!sat.dl_counted);
    let names = classes(&body);
    let a = answer(&sat, out.consistent, &names);
    // the run that starts again without counting takes the policy of a run without it
    let mut plain = fresh(Opts::default());
    let bounded_plain = plain
        .saturate(
            &all,
            None,
            &Limits {
                dl_work: Some(1),
                ..limits(Opts::default())
            },
        )
        .unwrap();
    assert_eq!(a, answer(&plain, bounded_plain.consistent, &names));
    assert_eq!(sat.dl_data_last, plain.dl_data_last);
    assert!(holds(&a, "X0", "U"));
}

#[test]
fn a_rooted_counting_attempt_past_its_bound_answers_as_the_run_without_counting() {
    use std::fmt::Write as _;
    let mut body = String::from(
        "FunctionalObjectProperty(:r)\n\
         FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:int)))\n\
         ClassAssertion(:A :a)\n\
         ObjectPropertyAssertion(:r :a :b)\n\
         DataPropertyAssertion(:d :b \"1\"^^xsd:int)\n\
         SubClassOf(:Y :U)\n\
         SubClassOf(:Z :U)\n",
    );
    for i in 0..24 {
        writeln!(body, "SubClassOf(:X{i} ObjectUnionOf(:Y :Z))").unwrap();
    }
    let rooted_counting = Opts {
        counting: true,
        rooted: true,
        ..Opts::default()
    };
    let rooted_plain = Opts {
        counting: false,
        rooted: true,
        ..Opts::default()
    };
    // without the tight bound, the rooted counting run takes the data attempt completely
    let full = attempt(&body, rooted_counting);
    assert!(full.consistent && full.excluded.is_empty(), "{full:?}");

    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let bounded = Limits {
        dl_work: Some(1),
        ..limits(rooted_counting)
    };
    let mut sat = fresh(rooted_counting);
    let out = sat.saturate(&all, None, &bounded).unwrap();
    assert!(out.stats.dl_counting_over, "{:?}", out.stats);
    assert!(!sat.dl_counted);
    assert!(!sat.dl_data_last);
    let names = classes(&body);
    let a = answer(&sat, out.consistent, &names);
    // the rooted rerun without counting declines Tier D normalization when the counting
    // axiom is left out, producing the same answer and coverage as an uncounted rooted run
    let mut plain = fresh(rooted_plain);
    let bounded_plain = plain
        .saturate(
            &all,
            None,
            &Limits {
                dl_work: Some(1),
                ..limits(rooted_plain)
            },
        )
        .unwrap();
    let plain_answer = answer(&plain, bounded_plain.consistent, &names);
    assert_eq!(a, plain_answer);
    assert_eq!(sat.dl_data_last, plain.dl_data_last);
    assert!(!a.excluded.is_empty(), "the fallback leaves unions out");
}

#[test]
fn a_cancellation_during_a_counting_attempt_stops_the_run() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // the functional object property keeps a run without counting on the Horn rules
    let body = format!(
        "FunctionalObjectProperty(:r)\n\
         FunctionalDataProperty(:d)\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r DataHasValue(:d \"1\"^^xsd:integer)))\n\
         SubClassOf(:A ObjectSomeValuesFrom(:r :B))\n\
         SubClassOf(:B ObjectUnionOf(:C DataHasValue(:d \"2\"^^xsd:integer)))\n\
         SubClassOf(:C :E)\n{UNION}"
    );
    let full = attempt(&body, counting());
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let (mut stopped, mut finished) = (0, 0);
    for k in 0..600 {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let l = Limits {
            cancelled: Some(Arc::new(move || c.fetch_add(1, Ordering::Relaxed) >= k)),
            ..limits(counting())
        };
        let mut sat = fresh(counting());
        match sat.saturate(&all, None, &l) {
            Err(Error::Cancelled) => stopped += 1,
            Ok(out) => {
                finished += 1;
                assert!(sat.dl_data_last && sat.dl_counted, "k = {k}");
                assert_eq!(
                    answer(&sat, out.consistent, &classes(&body)),
                    full,
                    "k = {k}"
                );
            }
            Err(e) => panic!("k = {k}: {e:?}"),
        }
    }
    assert!(
        stopped > 0 && finished > 0,
        "{stopped} stopped, {finished} finished"
    );

    // pin stops inside the counting data attempt's preparation and publication phases
    let probed_body = format!("FunctionalObjectProperty(:r)\n{}", components(100, 300));
    let (plain_sat, _, _) = run(&probed_body, Opts::default());
    assert!(
        !plain_sat.dl_data_last,
        "without counting the functional object property keeps the run off the data attempt"
    );
    let pax = axioms(&probed_body);
    let pall: Vec<&AxiomKind> = pax.iter().collect();
    let polls = {
        let p = Probe::on(false);
        let mut sat = fresh(counting());
        sat.saturate(&pall, None, &limits(counting())).unwrap();
        assert!(sat.dl_data_last && sat.dl_counted, "{:?}", sat.dl_data_why);
        p.report().polls
    };
    assert!(polls > 0);
    let mut hit = [0usize; 4];
    for n in 1..=polls {
        let p = Probe::on(false);
        super::dl_data::probe::STOP.with(|c| c.set(Some(n)));
        let mut sat = fresh(counting());
        let res = sat.saturate(&pall, None, &limits(counting()));
        let r = p.report();
        assert!(matches!(res, Err(Error::Cancelled)), "n = {n}: {res:?}");
        hit[usize::from(r.stopped_in)] += 1;
        assert!(r.after_latch <= 4, "n = {n}: {r:?}");
    }
    assert!(hit[1] > 0 && hit[3] > 0, "stops by phase {hit:?}");
}

#[test]
fn a_memory_cap_stops_or_admits_a_counting_attempt_within_it() {
    let mut body = String::from(UNION);
    for i in 0..40 {
        body.push_str(&format!(
            "\nFunctionalObjectProperty(:r{i})\n\
             FunctionalDataProperty(:d{i})\n\
             SubClassOf(:A{i} ObjectSomeValuesFrom(:r{i} DataHasValue(:d{i} \"1\"^^xsd:integer)))\n\
             SubClassOf(:A{i} ObjectSomeValuesFrom(:r{i} ObjectUnionOf(:B{i} DataHasValue(:d{i} \"2\"^^xsd:integer))))"
        ));
    }
    let (plain_sat, _, _) = run(&body, Opts::default());
    assert!(
        !plain_sat.dl_data_last,
        "without counting the functional object properties keep the run off the data attempt"
    );
    let (sat, full, stats) = run(&body, counting());
    assert!(sat.dl_data_last && sat.dl_counted, "{:?}", sat.dl_data_why);
    assert!(full.excluded.is_empty(), "{:?}", full.excluded);
    let names = classes(&body);
    let ax = axioms(&body);
    let all: Vec<&AxiomKind> = ax.iter().collect();
    let (mut refused, mut taken) = (0, 0);
    for i in 1..=24 {
        let cap = stats.peak_memory.saturating_mul(i) / 20;
        let l = Limits {
            max_memory: Some(cap),
            ..limits(counting())
        };
        let mut sat = fresh(counting());
        match sat.saturate(&all, None, &l) {
            Ok(out) => {
                assert!(
                    !out.stats.dl_counting_over,
                    "cap {cap}: memory cap must not report dl_counting_over"
                );
                assert!(
                    out.stats.dl_over_budget || out.stats.peak_memory <= cap,
                    "{} past the cap of {cap}",
                    out.stats.peak_memory
                );
                if sat.dl_data_last {
                    assert!(sat.dl_counted, "cap {cap}");
                    assert_eq!(answer(&sat, out.consistent, &names), full, "cap {cap}");
                    taken += 1;
                }
            }
            Err(Error::Memory { .. }) => refused += 1,
            Err(e) => panic!("cap {cap}: {e:?}"),
        }
    }
    assert!(refused > 0 && taken > 0, "{refused} refused, {taken} taken");

    // pin refused admissions inside the counting data attempt's preparation and publication
    let grows = {
        let p = Probe::on(true);
        let mut sat = fresh(counting());
        sat.saturate(&all, None, &limits(counting())).unwrap();
        assert!(sat.dl_data_last && sat.dl_counted, "{:?}", sat.dl_data_why);
        p.report().grows
    };
    assert!(grows > 0);
    let mut hit = [0usize; 4];
    for n in 1..=grows {
        let p = Probe::on(true);
        super::dl_data::probe::REFUSE.with(|c| c.set(Some(n)));
        let mut sat = fresh(counting());
        let res = sat.saturate(&all, None, &limits(counting()));
        let r = p.report();
        assert_eq!(r.grows, n, "n = {n}: {r:?}");
        hit[usize::from(r.refused_in)] += 1;
        match &res {
            Ok(out) => {
                assert!(!sat.dl_data_last, "n = {n}: a refused attempt took the run");
                assert!(
                    !out.stats.dl_counting_over,
                    "n = {n}: memory refusal must not report dl_counting_over"
                );
            }
            Err(Error::Memory { .. }) => {}
            Err(e) => panic!("n = {n}: {e:?}"),
        }
        assert_eq!(
            (r.prepare.after_refusal, r.publish.after_refusal),
            (0, 0),
            "n = {n}: {r:?}"
        );
        assert_eq!((r.prepare.over, r.publish.over), (0, 0), "n = {n}: {r:?}");
    }
    assert!(hit[1] > 0 && hit[3] > 0, "refusals by phase {hit:?}");
}
