use super::*;
use std::collections::BTreeSet;

pub(super) fn ontology(body: &str) -> Vec<Axiom> {
    let text = format!(
        "Prefix(:=<urn:bounds:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology({body})"
    );
    crate::ofn_read::parse(&text)
        .unwrap()
        .axioms
        .into_iter()
        .collect()
}

pub(super) fn class(n: &str) -> Class {
    Class::new(format!("urn:bounds:{n}"))
}

pub(super) fn classify(rows: &[&K], limits: &Limits) -> (Classification, Saturation) {
    let mut s = Saturation::new();
    let out = s.classify(rows, None, limits).unwrap();
    (out, s)
}

/// The taxonomy as the equivalent classes of each node and its direct superclasses.
pub(super) fn lines(t: &Taxonomy) -> BTreeSet<String> {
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
fn split_name_index_matches_search_and_releases_its_budget() {
    let mut axioms = ontology("EquivalentClasses(:A :Alias) SubClassOf(:Empty owl:Nothing)");
    for i in 0..NAMES {
        axioms.push(Axiom::sub_class_of(
            class(&format!("LongPrefix{i}")),
            class("A"),
        ));
    }
    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let tax = classify(&refs, &Limits::default()).0.taxonomy;
    let bytes = super::super::taxonomy::NameIndex::bytes(&tax).unwrap();
    for budget in [bytes - 1, bytes] {
        let accept = |n| n <= budget;
        let meter = Meter::new(Some(&accept));
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(0),
        };
        let names = NodeNames::new(&tax, &s).unwrap();
        assert_eq!(names.table.is_some(), budget == bytes);
        assert_eq!(meter.live(), if budget == bytes { bytes } else { 0 });
        for c in tax.nodes().iter().flat_map(|node| &node.classes) {
            assert_eq!(names.node_of(c), tax.node_of(c));
        }
        for c in [Class::thing(), Class::nothing(), class("Missing")] {
            assert_eq!(names.node_of(&c), tax.node_of(&c));
        }
        drop(names);
        assert_eq!(meter.live(), 0);
    }
}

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
fn the_first_closing_upper_bound_ends_the_picks_and_the_kept_lower_bound_answers() {
    // X is below Y, so the pick of Y adds no class to a row: the bounds are closed
    // after it, the pick of Z does not run, and the lower bound's saturation, which a
    // caller without a bound on time or work keeps, is the answer without a final run.
    let closing = "SubClassOf(:X ObjectUnionOf(:Y :Z)) SubClassOf(:X :Y)
         SubClassOf(:Y :V) SubClassOf(:Z :W)";
    // Each pick adds its disjunct to the row of X, so both run, and the common
    // superclass refines the lower bound.
    let open = "SubClassOf(:X ObjectUnionOf(:Y :Z)) SubClassOf(:Y :V) SubClassOf(:Z :V)";
    let runs = |body: &str| {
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
        let mut runs = None;
        for threads in [1, 4] {
            let (out, sat) = classify(
                &rows,
                &Limits {
                    bounds: true,
                    threads,
                    ..Limits::default()
                },
            );
            assert!(out.complete && out.stats.bounds_certified, "{body}");
            assert!(sat.excluded().is_empty());
            assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy), "{body}");
            assert_eq!(sat.realization(), whole.realization());
            assert_eq!(
                *runs.get_or_insert(out.stats.bounds_runs),
                out.stats.bounds_runs
            );
        }
        runs.unwrap()
    };
    // the lower bound and the pick of Y
    assert_eq!(runs(closing), 2);
    // the lower bound, both picks and the refined lower bound, which is kept as well
    assert_eq!(runs(open), 4);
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
fn refused_wide_scan_preserves_the_final_guard_budget() {
    let input = ontology("SubClassOf(:P ObjectUnionOf(:Q :R))");
    let triggers: Vec<_> = input.iter().map(|a| &a.kind).collect();
    let start = ROW_WORK - 4096;
    let scans = 2 * 3501;
    let limits = Limits::default();
    let run_guard = |try_scan: bool| {
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(start),
        };
        if try_scan {
            assert!(!s.spend_and_poll(scans).unwrap());
            assert_eq!(s.work.get(), start);
        }
        assert!(
            guarded::clauses(&triggers, guarded::Deep::Nested, &s)
                .unwrap()
                .is_some()
        );
        s.work.get()
    };
    let control = run_guard(false);
    assert!(control > start);
    assert_eq!(run_guard(true), control);

    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(ROW_WORK - scans),
    };
    assert!(s.spend_and_poll(scans).unwrap());
    assert_eq!(s.work.get(), ROW_WORK);
    assert!(!s.spend_and_poll(usize::MAX).unwrap());
    assert_eq!(s.work.get(), ROW_WORK);
    let stopped = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    let s = Scratch {
        limits: &stopped,
        ..s
    };
    assert!(matches!(s.spend_and_poll(scans), Err(Error::Cancelled)));
    assert_eq!(s.work.get(), ROW_WORK);
}

#[test]
fn wide_open_rows_still_take_their_terminology_module_after_batches_decline() {
    use std::fmt::Write;

    // P, Sub and 63 distinct subclasses of P all imply S by case analysis.
    // A disconnected bipartite graph takes the ontology past the large-input
    // threshold without changing any of these implications.
    let mut extra = String::new();
    for i in 0..63 {
        write!(extra, " SubClassOf(:Leaf{i} :P)").unwrap();
    }
    for i in 0..60 {
        for j in 0..60 {
            write!(extra, " SubClassOf(:Left{i} :Right{j})").unwrap();
        }
    }
    let axioms = corner(&extra);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(reference.complete && reference.consistent);
    assert!(
        reference
            .taxonomy
            .is_subclass(&class("Leaf62"), &class("S"))
    );
    assert!(!reference.taxonomy.is_subclass(&class("P"), &class("Q")));
    // The rooted run passes its bound. The explicit attempt limit disables
    // batch tableau and leaves the singleton Tier D run too little work.
    for threads in [1, 4] {
        work_limits();
        let (out, sat) = classify(
            &rows,
            &Limits {
                threads,
                dl_work: Some(16),
                dl_attempt_work: Some(1),
                bounds: true,
                ..Limits::default()
            },
        );
        assert!(out.complete && out.consistent && out.stats.bounds_certified);
        assert_eq!(out.stats.bounds_settled, 65);
        eprintln!(
            "threads={threads} complete={} settled={} tableau tests={} tests/settled={:.3} peak={} whole DL work={} reference peak={}",
            out.complete,
            out.stats.bounds_settled,
            out.stats.bounds_tableau,
            out.stats.bounds_tableau as f64 / out.stats.bounds_settled as f64,
            out.stats.peak_memory,
            reference.stats.dl_work,
            reference.stats.peak_memory
        );
        assert!(out.stats.bounds_tableau > 0);
        assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
        assert_eq!(sat.realization(), whole.realization());
        if threads == 1 {
            let attempts = work_limits();
            assert!(attempts.contains(&(true, false, 1)));
            assert!(attempts.iter().all(|&(_, counts, n)| counts || n == 1));
        }
    }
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
        if threads == 1 {
            let cap = out.stats.peak_memory;
            let (tight, retained) = classify(
                &rows,
                &Limits {
                    max_memory: Some(cap),
                    threads,
                    ..rooted.clone()
                },
            );
            assert!(tight.complete && tight.stats.bounds_certified);
            assert!(tight.stats.peak_memory <= cap);
            assert_eq!(tight.stats.memory, out.stats.memory);
            assert_eq!(lines(&tight.taxonomy), lines(&reference.taxonomy));
            assert_eq!(retained.realization(), whole.realization());
        }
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

// Check the original names independently of both solvers. A missing row in both
// answers would pass a differential test.
fn declared_rows(sat: &Saturation, consistent: bool, rows: &[(&str, &[Class])]) {
    let expected: Vec<_> = rows
        .iter()
        .map(|(name, types)| {
            (
                NamedIndividual::new(format!("urn:bounds:{name}")),
                types.iter().cloned().collect::<BTreeSet<_>>(),
            )
        })
        .collect();
    let answer = sat.realization().unwrap();
    assert_eq!(answer.consistent, consistent);
    let actual: Vec<_> = answer
        .types
        .into_iter()
        .map(|(name, types)| (name, types.into_iter().collect::<BTreeSet<_>>()))
        .collect();
    assert_eq!(actual, expected);
    let mut visited = Vec::new();
    assert_eq!(
        sat.visit_realization(&mut |name, types| {
            visited.push((
                NamedIndividual::new(name),
                types.map(Class::new).collect::<BTreeSet<_>>(),
            ));
            true
        }),
        Some(Some(consistent))
    );
    visited.sort();
    assert_eq!(visited, expected);
    assert_eq!(sat.visit_realization(&mut |_, _| false), Some(None));
    let mut classes = BTreeSet::from([Class::thing(), Class::nothing(), class("Unmet")]);
    if consistent {
        for (_, types) in &expected {
            classes.extend(types.iter().cloned());
        }
    } else {
        classes.extend([class("L"), class("Every")]);
    }
    for c in classes {
        let names: Vec<_> = expected
            .iter()
            .filter(|(_, cs)| !consistent || cs.contains(&c))
            .map(|(name, _)| name.clone())
            .collect();
        for _ in 0..2 {
            let mut instances = sat.describe(&c).unwrap().instances;
            instances.sort();
            assert_eq!(instances, names, "{c:?}");
        }
    }
}

#[test]
fn declared_individual_in_an_excluded_assertion_does_not_block_unrooted_dl() {
    let input = ontology(
        "Declaration(NamedIndividual(:bare)) Declaration(NamedIndividual(:ghost)) Declaration(Class(:Unmet))
         SubClassOf(owl:Thing :Every) SubClassOf(:A ObjectUnionOf(:L :R))
         SubClassOf(:L :U) SubClassOf(:R :U)
         ClassAssertion(ObjectUnionOf(:L :R) :ghost)",
    );
    let rows: Vec<_> = input.iter().map(|a| &a.kind).collect();
    for rooted in [false, true] {
        let (out, sat) = classify(
            &rows,
            &Limits {
                rooted,
                counting: false,
                bounds: false,
                ..Limits::default()
            },
        );
        assert!(out.stats.dl_work > 0 && out.complete_for_taken);
        assert!(out.taxonomy.is_subclass(&class("A"), &class("U")));
        assert_eq!(out.complete, rooted);
        assert_eq!(sat.excluded().len(), usize::from(!rooted));
        let mut types = vec![Class::thing(), class("Every")];
        if rooted {
            types.push(class("U"));
        }
        let universal = [Class::thing(), class("Every")];
        declared_rows(&sat, true, &[("bare", &universal), ("ghost", &types)]);
        assert_eq!(sat.interner.nominals().count(), usize::from(rooted));
    }
}

#[test]
fn declared_individual_preserves_unrooted_counting_and_universal_types() {
    let input = ontology(
        "Declaration(NamedIndividual(:ghost)) Declaration(Class(:Unmet))
         SubClassOf(owl:Thing :Every) DisjointUnion(:U :L :R)
         SubClassOf(:X ObjectExactCardinality(2 :r :F))",
    );
    let rows: Vec<_> = input.iter().map(|a| &a.kind).collect();
    let bare: Vec<_> = rows
        .iter()
        .copied()
        .filter(|k| !matches!(k, K::Declaration(Entity::NamedIndividual(_))))
        .collect();
    for rooted in [false, true] {
        let limits = Limits {
            rooted,
            counting: true,
            bounds: false,
            threads: 1,
            ..Limits::default()
        };
        let (reference, _) = classify(&bare, &limits);
        let (out, sat) = classify(&rows, &limits);
        assert!(reference.complete && reference.stats.dl_work > 0);
        assert!(out.complete && sat.excluded().is_empty());
        assert_eq!(out.consistency, Consistency::Consistent);
        assert_eq!(out.taxonomy, reference.taxonomy);
        assert!(!sat.dl_rooted);
        assert_eq!(out.stats.dl_work, reference.stats.dl_work);
        assert_eq!(out.stats.dl_stored, reference.stats.dl_stored);
        declared_rows(&sat, true, &[("ghost", &[Class::thing(), class("Every")])]);
    }
}

#[test]
fn declared_individual_has_universal_types_with_and_without_bounds() {
    for extra in [
        "",
        "SubClassOf(owl:Thing :Every)",
        "ClassAssertion(:L :real)",
    ] {
        let body = format!(
            "Declaration(NamedIndividual(:ghost)) Declaration(Class(:Unmet))
             DisjointUnion(:U :L :R) SubClassOf(:X ObjectExactCardinality(2 :r :F)) {extra}"
        );
        let input = ontology(&body);
        let rows: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let mut ghost = vec![Class::thing()];
        if extra.contains(":Every") {
            ghost.push(class("Every"));
        }
        let real = [Class::thing(), class("L"), class("U")];
        let mut expected = vec![("ghost", ghost.as_slice())];
        if extra.contains(":real") {
            expected.push(("real", &real));
        }
        for limits in [
            Limits {
                bounds: false,
                ..Limits::default()
            },
            tight(),
        ] {
            let (out, sat) = classify(&rows, &limits);
            assert!(out.complete && out.consistent, "{body}");
            assert_eq!(out.stats.bounds_certified, limits.bounds);
            declared_rows(&sat, true, &expected);
        }
        settled_as_whole_dl(&body);
    }
}

#[test]
fn declared_individual_in_el_with_aliases_and_in_an_inconsistent_run() {
    for extra in [
        "",
        "SameIndividual(:a :alias) ClassAssertion(:Unmet _:anon)",
        "ClassAssertion(owl:Nothing :a)",
    ] {
        let input = ontology(&format!(
            "Declaration(NamedIndividual(:ghost)) Declaration(Class(:Unmet))
             ClassAssertion(:L :a) SubClassOf(owl:Thing :Every) {extra}"
        ));
        let rows: Vec<_> = input.iter().map(|a| &a.kind).collect();
        for threads in [1, 4] {
            let (out, sat) = classify(
                &rows,
                &Limits {
                    threads,
                    ..Limits::default()
                },
            );
            assert!(out.complete);
            if extra.contains("Nothing") {
                declared_rows(&sat, false, &[("a", &[]), ("ghost", &[])]);
            } else {
                let a = [Class::thing(), class("Every"), class("L")];
                let mut expected = vec![("a", a.as_slice())];
                if extra.contains("alias") {
                    expected.push(("alias", &a));
                }
                let ghost = [Class::thing(), class("Every")];
                expected.push(("ghost", &ghost));
                declared_rows(&sat, true, &expected);
            }
        }
    }
}

#[test]
fn declared_individual_memory_refusal_and_retry() {
    let mut input = Vec::new();
    for i in 0..128 {
        input.push(K::Declaration(Entity::NamedIndividual(
            NamedIndividual::new(format!("urn:bounds:{i}{}", "x".repeat(1024))),
        )));
    }
    let rows: Vec<_> = input.iter().chain(&input).collect();
    let mut sat = Saturation::new();
    assert!(matches!(
        sat.classify(
            &rows,
            None,
            &Limits {
                max_memory: Some(1),
                ..Limits::default()
            }
        ),
        Err(Error::Memory { .. })
    ));
    assert!(sat.realization().is_none());
    assert!(sat.visit_realization(&mut |_, _| true).is_none());
    assert!(sat.describe(&Class::thing()).is_none());
    let out = sat
        .classify(
            &rows,
            None,
            &Limits {
                threads: 4,
                ..Limits::default()
            },
        )
        .unwrap();
    assert!(out.complete && out.consistent);
    let types = sat.realization().unwrap().types;
    assert_eq!(types.len(), input.len());
    assert!(types.windows(2).all(|w| w[0].0 < w[1].0));
    assert!(types.iter().all(|(_, cs)| cs == &[Class::thing()]));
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
        let mut scan = TerminologyScan {
            limits: &Limits::default(),
            steps: 0,
        };
        union_keeps(&axioms[0].kind, &mut scan).unwrap()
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
            shun: None,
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

const UNION_SUCCESSOR: &str =
    "SubClassOf(:Body ObjectAllValuesFrom(:part ObjectUnionOf(:Arm :Leg)))
    SubClassOf(:Arm :Limb) SubClassOf(:Leg :Limb)
    ClassAssertion(:Body :b) ObjectPropertyAssertion(:part :b :x)";

#[test]
fn union_universal_realizes_common_successor_type() {
    let axioms = ontology(UNION_SUCCESSOR);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    for limits in [
        Limits {
            bounds: false,
            threads: 1,
            ..Default::default()
        },
        tight(),
    ] {
        let (out, sat) = classify(&rows, &limits);
        assert!(out.complete);
        let real = sat.realization().unwrap();
        let (_, types) = real
            .types
            .iter()
            .find(|(i, _)| i.as_str() == "urn:bounds:x")
            .unwrap();
        assert!(types.contains(&class("Limb")), "{real:?} {:?}", out.stats);
        assert!(!types.contains(&class("Arm")) && !types.contains(&class("Leg")));
    }
}

#[test]
fn seeded_alchoiq_answers_match_the_unbounded_run_part_1_of_3() {
    seeded_alchoiq_answers_match_the_unbounded_run(0);
}

#[test]
fn seeded_alchoiq_answers_match_the_unbounded_run_part_2_of_3() {
    seeded_alchoiq_answers_match_the_unbounded_run(1);
}

#[test]
fn seeded_alchoiq_answers_match_the_unbounded_run_part_3_of_3() {
    seeded_alchoiq_answers_match_the_unbounded_run(2);
}

/// One third of the seeds, so that three tests share the work. `SPARKLES_BOUNDS_SEEDS`
/// sets the seeds of the three together.
fn seeded_alchoiq_answers_match_the_unbounded_run(part: u64) {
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
    let start = |part: u64| seeds / 3 * part + seeds % 3 * part / 3;
    for seed in start(part)..start(part + 1) {
        let mut generator = Alchoiq::new(seed);
        let mut body = generator.body();
        if seed % 16 == 0 {
            differential(
                seed,
                &format!("{body} {UNION_SUCCESSOR}"),
                &tight(),
                &mut Met::default(),
            );
            let range = format!(
                "{body} DisjointUnion(:SlotUnion :SlotL :SlotR)
                 ObjectPropertyRange(:slotRole :SlotTag)
                 InverseFunctionalObjectProperty(:otherRole)
                 SubClassOf(:SlotX ObjectExactCardinality(2 :slotRole :SlotF))
                 SubClassOf(:SlotTag :C{})",
                seed % generator.classes as u64
            );
            differential(seed, &range, &tight(), &mut Met::default());
        }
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
            "seeds={seeds} part={part} at_once={at_once:?} rooted={rooted:?} parted={parted:?} \
             formed={formed:?} formed_rooted={formed_rooted:?}"
        );
    }
    // the floors keep each third of the comparison from passing on nothing
    if seeds >= 300 {
        assert!(at_once.certified >= 80, "{at_once:?}");
        assert!(at_once.inconsistent >= 5, "{at_once:?}");
        assert!(at_once.declined <= 4, "{at_once:?}");
        assert!(at_once.guarded >= 3, "{at_once:?}");
        assert!(at_once.split >= 10, "{at_once:?}");
        assert!(at_once.tableau >= 4, "{at_once:?}");
        assert!(rooted.certified >= 67, "{rooted:?}");
        assert!(rooted.module >= 2, "{rooted:?}");
        assert!(rooted.guarded >= 4, "{rooted:?}");
        assert!(parted.certified >= 67, "{parted:?}");
        assert!(parted.guarded >= 34, "{parted:?}");
        assert!(parted.inconsistent >= 14, "{parted:?}");
        assert!(formed.certified >= 34, "{formed:?}");
        assert!(formed.guarded >= 7, "{formed:?}");
        assert!(formed_rooted.certified >= 34, "{formed_rooted:?}");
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
        let bound = variant(&trigger, false, 0, Some(&common), None, &s);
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
    let (lower, _) = variant(&triggers, false, 0, None, None, &s)
        .unwrap()
        .unwrap();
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
        // The axioms that place the profiles below their guards come first. They are
        // distinct, each is an inclusion of two classes that the bound makes up, and
        // no axiom after them has that form.
        let guarded::Pick {
            axioms: owned,
            placed,
        } = owned;
        let places = |k: &K| {
            matches!(k, K::SubClassOf(C::Class(l), C::Class(r))
                if guarded::ours(l.as_str()) && r.as_str().starts_with("urn:sparkles:bounds:g"))
        };
        assert!(
            placed > 0 && owned[..placed].iter().all(places),
            "pick {pick}"
        );
        assert!(!owned[placed..].iter().any(places), "pick {pick}");
        let distinct: BTreeSet<&K> = owned[..placed].iter().collect();
        assert_eq!(distinct.len(), placed, "pick {pick}");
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
fn early_split_detects_repeated_counts_but_not_unrelated_bounds() {
    use std::fmt::Write;
    let mut body = String::new();
    for i in 0..7 {
        writeln!(body, "SubClassOf(:A{i} ObjectExactCardinality(2 :r :F))").unwrap();
    }
    let eligible = |body: &str| {
        let axioms = ontology(body);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        prefers_split(&rows, &tight()).unwrap()
    };
    body.push_str("EquivalentClasses(:X ObjectIntersectionOf(ObjectMinCardinality(2 :r :F) ObjectMaxCardinality(2 :s :F)))");
    assert!(!eligible(&body));
    body.push_str("EquivalentClasses(:Y ObjectIntersectionOf(:Holder ObjectIntersectionOf(ObjectMinCardinality(2 :r :F) ObjectMaxCardinality(2 :r :F))))");
    assert!(eligible(&body));
}

#[test]
fn later_split_bounds_preserve_open_probes_and_settled_individuals() {
    use std::fmt::Write;
    let mut body = String::from(
        "EquivalentClasses(:Pair ObjectIntersectionOf(:Holder ObjectMaxCardinality(2 :r :Filler) ObjectMinCardinality(2 :r :Filler)))
         SubClassOf(:Filler :U)
         EquivalentClasses(:U ObjectUnionOf(:Left :Right))
         SubClassOf(:Left :Tag1) SubClassOf(:Right :Tag2)
         ClassAssertion(:Outside :i) SubClassOf(:Outside :Type)
         EquivalentClasses(:Enum ObjectOneOf(:i)) SubClassOf(:Enum :Outside)",
    );
    for i in 0..1024 {
        writeln!(body, "SubClassOf(:Other{i} :Outside)").unwrap();
    }
    let out = settled_as_whole_dl(&body);
    assert!(out.stats.bounds_split >= 2);
    assert!(!out.taxonomy.is_subclass(&class("Filler"), &class("Tag1")));
    assert!(!out.taxonomy.is_subclass(&class("Filler"), &class("Tag2")));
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

#[test]
fn pure_complement_definitions_match_whole_dl_including_functional_clashes() {
    // Pure complement definitions D_i ≡ ¬∃has_part.X_i beside a Horn core with
    // direct DisjointClasses, transitive/inverse properties, functional-property clashes,
    // an unsatisfiable filler (D_unsat ≡ ⊤), and a universal filler (D_top ≡ ⊥).
    let body = "TransitiveObjectProperty(:has_part)
         InverseObjectProperties(:part_of :has_part)
         FunctionalObjectProperty(:has_color)
         DisjointClasses(:Red :Blue)
         DisjointClasses(:Plant :Animal)
         SubClassOf(:Rose :Plant)
         SubClassOf(:Dog :Animal)
         SubClassOf(:RedDog :Dog)
         SubClassOf(:RedDog ObjectSomeValuesFrom(:has_color :Red))
         SubClassOf(:BlueCarrier ObjectSomeValuesFrom(:has_color :Blue))
         SubClassOf(ObjectSomeValuesFrom(:has_part :BlueBit) :BlueCarrier)
         SubClassOf(:RootCarrier :Animal)
         SubClassOf(:SubRoot :RootCarrier)
         SubClassOf(ObjectSomeValuesFrom(:has_part :PlantBit) :Plant)
         SubClassOf(:Leaf :Part)
         SubClassOf(:Impossible :Red)
         SubClassOf(:Impossible :Blue)
         SubClassOf(owl:Thing ObjectSomeValuesFrom(:has_part :Ubiquitous))
         EquivalentClasses(:NotHasLeaf ObjectComplementOf(ObjectSomeValuesFrom(:has_part :Leaf)))
         EquivalentClasses(:NotHasPart2 ObjectComplementOf(ObjectSomeValuesFrom(:has_part :Part)))
         EquivalentClasses(:NotHasPlantBit ObjectComplementOf(ObjectSomeValuesFrom(:has_part :PlantBit)))
         EquivalentClasses(:NotHasBlueBit ObjectComplementOf(ObjectSomeValuesFrom(:has_part :BlueBit)))
         EquivalentClasses(:NotHasImpossible ObjectComplementOf(ObjectSomeValuesFrom(:has_part :Impossible)))
         EquivalentClasses(:NotHasUbiquitous ObjectComplementOf(ObjectSomeValuesFrom(:has_part :Ubiquitous)))";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.stats.bounds_certified);
    assert!(
        out.taxonomy
            .is_subclass(&class("NotHasPart2"), &class("NotHasLeaf"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("Animal"), &class("NotHasPlantBit"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("RedDog"), &class("NotHasBlueBit"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&Class::thing(), &class("NotHasImpossible"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("NotHasUbiquitous"), &Class::nothing())
    );
}

#[test]
fn pure_complement_transitive_existential_sweep_matches_whole_dl() {
    // Exercises the positive-only existential preorder fast path and the global `O_pb`
    // witness sweep beside a transitive role, direct disjointness, conjunctive definitions
    // that would clash if core leaves were merged, and an indirect functional clash.
    let body = "TransitiveObjectProperty(:hasPart)
         InverseObjectProperties(:partOf :hasPart)
         TransitiveObjectProperty(:partOf)
         FunctionalObjectProperty(:inheresIn)
         DisjointClasses(:CatA :CatB)
         DisjointClasses(:Mode1 :Mode2)
         SubClassOf(:SubA :CatA)
         SubClassOf(:SubB :CatB)
         EquivalentClasses(:Mode1 ObjectIntersectionOf(:X1 :Y1))
         EquivalentClasses(:Mode2 ObjectIntersectionOf(:X2 :Y2))
         SubClassOf(:Leaf1 :X1)
         SubClassOf(:Leaf2 :Y1)
         SubClassOf(:Leaf3 :X2)
         SubClassOf(:Leaf4 :Y2)
         SubClassOf(:BearingA ObjectSomeValuesFrom(:inheresIn :CatA))
         SubClassOf(:BearingB ObjectSomeValuesFrom(:inheresIn :CatB))
         SubClassOf(ObjectSomeValuesFrom(:hasPart :PartB) :BearingB)
         SubClassOf(:PartSub :PartMid)
         SubClassOf(:PartMid ObjectSomeValuesFrom(:hasPart :PartTop))
         EquivalentClasses(:NotHasPartSub ObjectComplementOf(ObjectSomeValuesFrom(:hasPart :PartSub)))
         EquivalentClasses(:NotHasPartMid ObjectComplementOf(ObjectSomeValuesFrom(:hasPart :PartMid)))
         EquivalentClasses(:NotHasPartTop ObjectComplementOf(ObjectSomeValuesFrom(:hasPart :PartTop)))
         EquivalentClasses(:NotHasPartB ObjectComplementOf(ObjectSomeValuesFrom(:hasPart :PartB)))
         EquivalentClasses(:NotHasAnyPart ObjectComplementOf(ObjectSomeValuesFrom(:hasPart owl:Thing)))
         EquivalentClasses(:Mode1PartB ObjectIntersectionOf(:PartB ObjectSomeValuesFrom(:partOf :CatA)))
         SubClassOf(:Mode1PartB owl:Nothing)";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.stats.bounds_certified);
    assert!(
        out.taxonomy
            .is_subclass(&class("NotHasPartTop"), &class("NotHasPartMid"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("NotHasPartMid"), &class("NotHasPartSub"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("NotHasAnyPart"), &class("NotHasPartTop"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("BearingA"), &class("NotHasPartB"))
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("CatA"), &class("NotHasPartB"))
    );
}

#[test]
fn seeded_root_cannot_witness_its_own_universal_filler() {
    use std::fmt::Write;
    // A can have one r-successor in A and B with no outgoing edges.
    // Returning to the root instead gives that successor C and the root E.
    let mut body = String::from(
        "SubClassOf(:A ObjectAllValuesFrom(:r :A))
         SubClassOf(ObjectSomeValuesFrom(:r :B) :C)
         SubClassOf(ObjectSomeValuesFrom(:r :C) :E)
         DisjointClasses(:A :E)
         EquivalentClasses(:D ObjectComplementOf(ObjectSomeValuesFrom(:r :B)))
         EquivalentClasses(:Other ObjectComplementOf(ObjectSomeValuesFrom(:t :B)))",
    );
    for i in 0..32 {
        writeln!(body, "SubClassOf(:X{i} ObjectSomeValuesFrom(:s :X{i}))").unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &tight());
    assert!(out.complete && out.consistent && out.stats.bounds_certified);
    assert!(!out.taxonomy.is_subclass(&class("A"), &class("D")));
}

#[test]
fn complement_batches_seed_inverse_roles_and_both_sides_of_a_clash() {
    use std::fmt::Write;
    let mut body = String::from(
        "InverseObjectProperties(:r :back)
         DisjointClasses(:Clash :F0)
         SubClassOf(ObjectSomeValuesFrom(:back :A) :Clash)
         SubClassOf(:Child :A) SubClassOf(:Sub :F0)
         Declaration(Class(:Unrelated))",
    );
    for i in 0..1024 {
        writeln!(
            body,
            "EquivalentClasses(:D{i} ObjectComplementOf(ObjectSomeValuesFrom(:r :F{i})))"
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &tight());
    assert!(out.complete && out.consistent && out.stats.bounds_certified);
    assert!(out.taxonomy.is_subclass(&class("Child"), &class("D0")));
    assert!(!out.taxonomy.is_subclass(&class("A"), &class("D1")));
    assert!(!out.taxonomy.is_subclass(&class("Unrelated"), &class("D0")));
}

#[test]
fn pure_complement_handles_bottom_property_clash_and_rejects_swrl() {
    let body = "SubClassOf(ObjectIntersectionOf(:A :B) ObjectSomeValuesFrom(owl:bottomObjectProperty owl:Thing))
         EquivalentClasses(:NotB ObjectComplementOf(:B))";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.stats.bounds_certified);
    assert!(out.taxonomy.is_subclass(&class("A"), &class("NotB")));
    assert!(!out.taxonomy.is_subclass(&class("B"), &class("NotB")));

    let swrl_body = "EquivalentClasses(:NotB ObjectComplementOf(:B))
         DLSafeRule(Body(ClassAtom(:A Variable(:x))) Head(ClassAtom(:B Variable(:x))))";
    let swrl_axioms = ontology(swrl_body);
    let swrl_rows: Vec<_> = swrl_axioms.iter().map(|a| &a.kind).collect();
    assert!(!complement::applies(&swrl_rows, 1, &tight()).unwrap());
}

#[test]
fn split_multi_existentials_under_exact2_keep_disjoint_fillers_satisfiable() {
    // Regression for ore_ont_11553 (UBERON_0010867): a class under `<=2 p.Base` with two
    // separate `exists p.F1` and `exists p.F2` conjuncts where F1, F2 <= Base are disjoint.
    let body = "DisjointClasses(:F1 :F2)
         SubClassOf(:F1 :Base)
         SubClassOf(:F2 :Base)
         SubClassOf(:Holder ObjectIntersectionOf(
             ObjectMinCardinality(2 :p :Base)
             ObjectMaxCardinality(2 :p :Base)
         ))
         EquivalentClasses(:PairHolder ObjectIntersectionOf(
             :Holder
             ObjectSomeValuesFrom(:p :F1)
             ObjectSomeValuesFrom(:p :F2)
         ))";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.stats.bounds_certified);
    assert!(out.stats.bounds_split > 0);
    assert!(
        !out.taxonomy
            .is_subclass(&class("PairHolder"), &Class::nothing())
    );
}

#[test]
fn split_guarded_enumeration_with_exact2_matches_whole_dl() {
    // Regression for ore_ont_7646: an ontology carrying both `=2 R.F` slots and
    // `C ≡ ObjectOneOf(i1, i2, i3)` with `DifferentIndividuals(i1, i2, i3)` must keep
    // split bounds consistent by guarding the enumeration.
    let body = "SubClassOf(:Holder ObjectExactCardinality(2 :p :Base))
         SubClassOf(:SubBase :Base)
         SubClassOf(:Holder ObjectSomeValuesFrom(:p :SubBase))
         EquivalentClasses(:Status ObjectOneOf(:s1 :s2 :s3))
         DifferentIndividuals(:s1 :s2 :s3)
         ClassAssertion(:Tag :s1)
         ClassAssertion(:Tag :s2)
         ClassAssertion(:Tag :s3)
         SubClassOf(:Item ObjectSomeValuesFrom(:hasStatus :Status))
         SubClassOf(ObjectSomeValuesFrom(:hasStatus :Tag) :Tagged)
         ClassAssertion(:Item :i1)";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.stats.bounds_certified);
    assert!(out.stats.bounds_split > 0);
    assert!(out.taxonomy.is_subclass(&class("Status"), &class("Tag")));
    assert!(out.taxonomy.is_subclass(&class("Item"), &class("Tagged")));
}

#[test]
fn split_forward_only_made_roles_and_domain_range_mixed_union_match_whole_dl() {
    // Exercises role-scoped `made_roles` (including safe rejection when an ABox
    // ObjectPropertyAssertion uses the slot property) and guarded domain/range mixed unions.
    let body = "SubClassOf(:Holder ObjectIntersectionOf(
             ObjectMinCardinality(2 :p :Base)
             ObjectMaxCardinality(2 :p :Base)
         ))
         SubClassOf(:SubBase :Base)
         SubClassOf(:OtherHolder ObjectSomeValuesFrom(:p :SubBase))
         ObjectPropertyRange(:rel ObjectUnionOf(:OptA ObjectSomeValuesFrom(:sub :OptB)))
         SubClassOf(:OptA :Common)
         SubClassOf(ObjectSomeValuesFrom(:sub :OptB) :Common)
         SubClassOf(:Source ObjectSomeValuesFrom(:rel owl:Thing))
         ClassAssertion(:Holder :h1)
         ClassAssertion(:Base :b1)
         ClassAssertion(:Base :b2)
         ClassAssertion(:Base :b3)
         DifferentIndividuals(:b1 :b2 :b3)
         ObjectPropertyAssertion(:p :h1 :b1)
         ObjectPropertyAssertion(:p :h1 :b2)
         ObjectPropertyAssertion(:p :h1 :b3)";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (with, _) = classify(&rows, &tight());
    let (whole, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(with.complete && whole.complete);
    assert_eq!(with.consistent, whole.consistent);
    assert!(
        !with.consistent,
        "h1 with 3 distinct p-Base targets must be inconsistent"
    );
}

#[test]
fn roots_only_individuals_absorb_soundly_and_guard_non_root_individuals() {
    // Roots-only individuals (ClassAssertions only, no nominal targets/functional roles)
    // must match full classification with individuals, while an ObjectPropertyAssertion
    // targeting an individual must disable `individuals_are_roots_only`.
    let roots_only = "TransitiveObjectProperty(:po)
         InverseObjectProperties(:po :hp)
         SubClassOf(:Part ObjectSomeValuesFrom(:po :Whole))
         SubClassOf(ObjectSomeValuesFrom(:hp :Part) :HasPart)
         SubClassOf(:Whole ObjectSomeValuesFrom(:hp :Part))
         SubClassOf(:Special :Whole)
         ClassAssertion(:Special :ind1)
         ClassAssertion(:Part :ind2)";
    let ax1 = ontology(roots_only);
    let r1: Vec<_> = ax1.iter().map(|a| &a.kind).collect();
    let mut s1 = Saturation::new();
    let out1 = s1.classify(&r1, None, &Limits::default()).unwrap();
    assert!(out1.complete && out1.consistent);
    assert!(
        s1.index
            .as_ref()
            .unwrap()
            .individuals_are_roots_only(&|| false)
    );
    assert!(
        out1.taxonomy
            .is_subclass(&class("Special"), &class("HasPart"))
    );

    let linked = "InverseObjectProperties(:po :hp)
         SubClassOf(:A ObjectAllValuesFrom(:po :Target))
         ClassAssertion(:A :ind1)
         ObjectPropertyAssertion(:po :ind1 :ind2)";
    let ax2 = ontology(linked);
    let r2: Vec<_> = ax2.iter().map(|a| &a.kind).collect();
    let mut s2 = Saturation::new();
    let out2 = s2.classify(&r2, None, &Limits::default()).unwrap();
    assert!(out2.complete && out2.consistent);
    assert!(
        !s2.index
            .as_ref()
            .unwrap()
            .individuals_are_roots_only(&|| false)
    );
    use crate::classify::{horn::HornIx, index::TOP};
    let tracked = |sat: &Saturation| {
        sat.index
            .as_ref()
            .unwrap()
            .horn
            .as_ref()
            .is_some_and(|h| h.is(TOP, HornIx::ROOTS_ONLY))
    };
    assert!(tracked(&s1));
    assert!(!tracked(&s2));
    let ind2 = NamedIndividual::new("urn:bounds:ind2");
    assert!(
        s2.realization()
            .unwrap()
            .types
            .iter()
            .find(|(ind, _)| ind == &ind2)
            .is_some_and(|(_, cs)| cs.iter().any(|c| c == &class("Target")))
    );
}

#[test]
fn split_domain_union_unfolds_through_inverse_role_chain() {
    // Regression for ore_ont_7646 (FBbt_00004225 <= UBERON_0000470): a guarded domain
    // mixed union `Domain(r, (exists po.N) or N)` must stay a top-level domain/range
    // axiom via `dom_proxy` so Horn unfolds it through `r^- o po <= r^-` onto `po`-successors.
    let body = "TransitiveObjectProperty(:po)
         InverseObjectProperties(:r :rinv)
         SubObjectPropertyOf(ObjectPropertyChain(:rinv :po) :rinv)
         ObjectPropertyDomain(:r ObjectUnionOf(ObjectSomeValuesFrom(:po :Neuron) :Neuron))
         SubClassOf(:Neuron :Cell)
         SubClassOf(:Src ObjectSomeValuesFrom(:r :Target))
         SubClassOf(:Src ObjectSomeValuesFrom(:po :Mid))
         SubClassOf(:Src :Struct)
         EquivalentClasses(:CellPart ObjectIntersectionOf(
             ObjectSomeValuesFrom(:po :Cell)
             :Struct
         ))
         SubClassOf(:Dummy ObjectExactCardinality(2 :p :Base))";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.stats.bounds_certified);
    assert!(out.stats.bounds_split > 0);
    assert!(out.taxonomy.is_subclass(&class("Src"), &class("CellPart")));
}

#[test]
fn split_mirrored_inverse_role_inclusion_detects_inconsistency() {
    // P1-1: `s ⊑ r⁻` implies `s⁻ ⊑ r`, so `s(b1..b3, a)` feeds three distinct `r`-successors
    // in `F` to `a: H`, contradicting `H ⊑ ≤2 r.F`.
    let body = "SubObjectPropertyOf(:s ObjectInverseOf(:r))
         SubClassOf(:H ObjectMaxCardinality(2 :r :F))
         SubClassOf(:OtherHolder ObjectExactCardinality(2 :r :F))
         ClassAssertion(:H :a)
         ClassAssertion(:F :b1)
         ClassAssertion(:F :b2)
         ClassAssertion(:F :b3)
         DifferentIndividuals(:b1 :b2 :b3)
         ObjectPropertyAssertion(:s :b1 :a)
         ObjectPropertyAssertion(:s :b2 :a)
         ObjectPropertyAssertion(:s :b3 :a)";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (with, _) = classify(&rows, &tight());
    let (whole, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(with.complete && whole.complete);
    assert_eq!(with.consistent, whole.consistent);
    assert!(
        !with.consistent,
        "mirrored s <= inv(r) with 3 distinct s(bi, a) must be inconsistent"
    );

    // Also cover EquivalentObjectProperties with ObjectInverseOf, inverse Self, and inverse
    // role-chain heads feeding a slot property.
    let equiv_body = "EquivalentObjectProperties(:s ObjectInverseOf(:r))
         SubClassOf(:H ObjectMaxCardinality(2 :r :F))
         SubClassOf(:OtherHolder ObjectExactCardinality(2 :r :F))
         ClassAssertion(:H :a)
         ClassAssertion(:F :b1)
         ClassAssertion(:F :b2)
         ClassAssertion(:F :b3)
         DifferentIndividuals(:b1 :b2 :b3)
         ObjectPropertyAssertion(:s :b1 :a)
         ObjectPropertyAssertion(:s :b2 :a)
         ObjectPropertyAssertion(:s :b3 :a)";
    let equiv_axioms = ontology(equiv_body);
    let equiv_rows: Vec<_> = equiv_axioms.iter().map(|a| &a.kind).collect();
    let (equiv_with, _) = classify(&equiv_rows, &tight());
    assert!(equiv_with.complete && !equiv_with.consistent);

    let self_body = "SubClassOf(:H ObjectMaxCardinality(2 :r :F))
         SubClassOf(:H ObjectIntersectionOf(ObjectHasSelf(ObjectInverseOf(:r)) :F))
         ClassAssertion(:H :a)
         ClassAssertion(:F :b1)
         ClassAssertion(:F :b2)
         DifferentIndividuals(:a :b1 :b2)
         ObjectPropertyAssertion(:r :a :b1)
         ObjectPropertyAssertion(:r :a :b2)";
    let self_axioms = ontology(self_body);
    let self_rows: Vec<_> = self_axioms.iter().map(|a| &a.kind).collect();
    let (self_with, _) = classify(&self_rows, &tight());
    assert!(self_with.complete && !self_with.consistent);

    let chain_head_body = "SubObjectPropertyOf(ObjectPropertyChain(:p :q) ObjectInverseOf(:r))
         SubClassOf(:H ObjectMaxCardinality(2 :r :F))
         SubClassOf(:OtherHolder ObjectExactCardinality(2 :r :F))
         ClassAssertion(:H :a)
         ClassAssertion(:F :b1)
         ClassAssertion(:F :b2)
         ClassAssertion(:F :b3)
         DifferentIndividuals(:b1 :b2 :b3)
         ObjectPropertyAssertion(:p :b1 :m1)
         ObjectPropertyAssertion(:q :m1 :a)
         ObjectPropertyAssertion(:p :b2 :m2)
         ObjectPropertyAssertion(:q :m2 :a)
         ObjectPropertyAssertion(:p :b3 :m3)
         ObjectPropertyAssertion(:q :m3 :a)";
    let chain_axioms = ontology(chain_head_body);
    let chain_rows: Vec<_> = chain_axioms.iter().map(|a| &a.kind).collect();
    let (chain_with, _) = classify(&chain_rows, &tight());
    let (chain_whole, _) = classify(
        &chain_rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert_eq!(chain_with.consistent, chain_whole.consistent);
}

#[test]
fn pure_complement_fast_existential_preorder_preserves_absorbed_filler_label() {
    // P1-2: `∃r.B ⊑ ∀r.A`, `D_B ≡ ¬∃r.B`, `D_A ≡ ¬∃r.A` must keep `A` unabsorbed in the
    // positive-only fast path so R3 adds `A` to `B`'s witness, entailing `D_A ⊑ D_B`.
    let body = "SubClassOf(ObjectSomeValuesFrom(:r :B) ObjectAllValuesFrom(:r :A))
         EquivalentClasses(:DB ObjectComplementOf(ObjectSomeValuesFrom(:r :B)))
         EquivalentClasses(:DA ObjectComplementOf(ObjectSomeValuesFrom(:r :A)))";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.stats.bounds_certified);
    assert!(
        out.taxonomy.is_subclass(&class("DA"), &class("DB")),
        "DA <= DB must be entailed when exists r.B <= forall r.A"
    );
}

#[test]
fn pure_complement_exact_cardinality_zero_triggers_clash_testing() {
    // P1-3: both unqualified and qualified `ObjectExactCardinality(0, ...)` act as negative
    // constraints and must trigger Phase 3 clash testing.
    let unqual = "SubClassOf(:A ObjectExactCardinality(0 :r))
         EquivalentClasses(:D ObjectComplementOf(ObjectSomeValuesFrom(:r owl:Thing)))";
    let out_unqual = assert_bounds_matches_whole_dl(unqual, tight());
    assert!(out_unqual.stats.bounds_certified);
    assert!(
        out_unqual.taxonomy.is_subclass(&class("A"), &class("D")),
        "unqualified ObjectExactCardinality(0 :r) must entail A <= D"
    );

    let qual = "SubClassOf(:A ObjectExactCardinality(0 :r :C))
         EquivalentClasses(:D ObjectComplementOf(ObjectSomeValuesFrom(:r :C)))";
    let out_qual = assert_bounds_matches_whole_dl(qual, tight());
    assert!(out_qual.stats.bounds_certified);
    assert!(
        out_qual.taxonomy.is_subclass(&class("A"), &class("D")),
        "qualified ObjectExactCardinality(0 :r :C) must entail A <= D"
    );
}

#[test]
fn pure_complement_global_sweep_preserves_uncovered_ancestor_clash() {
    // P1-4: `(B, D)` is covered early by Step 3a-extended because `B` is in `disj_nodes`,
    // while `A` is not. The global sweep must not drop uncovered ancestor `A` in favor of `B`.
    let body = "SubClassOf(:B :A)
         SubClassOf(:A ObjectAllValuesFrom(:r :W))
         DisjointClasses(:V :W)
         DisjointClasses(:B :Z)
         EquivalentClasses(:D ObjectComplementOf(ObjectSomeValuesFrom(:r :V)))";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(out.stats.bounds_certified);
    assert!(out.taxonomy.is_subclass(&class("B"), &class("D")));
    assert!(
        out.taxonomy.is_subclass(&class("A"), &class("D")),
        "uncovered ancestor A must still be tested and entail A <= D"
    );

    // Multi-parent DAG: `B` has parents `A` and `C`; discovering `(C, D)` first via `C2 <= C`
    // must not strand uncovered parent `A`.
    let dag_body = "SubClassOf(:B :A)
         SubClassOf(:B :C)
         SubClassOf(:C2 :C)
         SubClassOf(:A ObjectAllValuesFrom(:r :W))
         SubClassOf(:C ObjectAllValuesFrom(:r :W))
         DisjointClasses(:V :W)
         EquivalentClasses(:D ObjectComplementOf(ObjectSomeValuesFrom(:r :V)))";
    let dag_out = assert_bounds_matches_whole_dl(dag_body, tight());
    assert!(dag_out.stats.bounds_certified);
    assert!(dag_out.taxonomy.is_subclass(&class("A"), &class("D")));
    assert!(dag_out.taxonomy.is_subclass(&class("C"), &class("D")));
    assert!(dag_out.taxonomy.is_subclass(&class("B"), &class("D")));
    assert!(dag_out.taxonomy.is_subclass(&class("C2"), &class("D")));
}

#[test]
fn pure_complement_declines_boolean_datatype_has_value() {
    // P1-5: fixed OWL datatypes (such as xsd:boolean) break the Horn direct-product argument
    // for `D <= A`, so `complement` must decline and standard DL classification must entail
    // `D <= A`.
    let body = "SubClassOf(owl:Thing DataSomeValuesFrom(:p xsd:boolean))
         EquivalentClasses(:A DataHasValue(:p \"false\"^^xsd:boolean))
         EquivalentClasses(:D ObjectComplementOf(DataHasValue(:p \"true\"^^xsd:boolean)))";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    assert!(
        !complement::applies(&rows, 1, &tight()).unwrap(),
        "datatype-bearing pure complement ontology must decline complement reduction"
    );
    let (whole, _) = classify(
        &rows,
        &Limits {
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(whole.complete && whole.consistent);
    assert!(
        whole.taxonomy.is_subclass(&class("D"), &class("A")),
        "boolean DataHasValue ontology must entail D <= A"
    );
}

#[test]
fn pure_complement_large_disjoint_set_stays_bounded_and_leaks_zero_meter_bytes() {
    // P1-6: large DisjointClasses set must not materialize O(N^2) ordered pairs, and
    // complement::classify must leak zero meter bytes on decline/memory refusal (checked by
    // the debug_assert_eq!(meter.mark(), 0) inside complement::classify).
    use std::fmt::Write;
    let n = 1500usize;
    let mut body = String::from("DisjointClasses(");
    for i in 0..n {
        let _ = write!(body, ":C{i} ");
    }
    body.push_str(")\nSubClassOf(:C0 :P)\n");
    body.push_str("EquivalentClasses(:D ObjectComplementOf(ObjectSomeValuesFrom(:r :X)))\n");
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();

    // 1. Tight refusal budget: must return cleanly without panicking on meter leak.
    let tiny_limits = Limits {
        max_memory: Some(8 * 1024),
        threads: 1,
        ..Limits::default()
    };
    let mut sat = Saturation::new();
    let res = sat.classify(&rows, None, &tiny_limits);
    assert!(matches!(res, Err(Error::Memory { .. })));

    // 2. Reasonable budget (well below O(N^2) = 36+ MiB): must succeed cleanly.
    let bounded_limits = Limits {
        max_memory: Some(32 * 1024 * 1024),
        threads: 1,
        ..Limits::default()
    };
    let mut sat2 = Saturation::new();
    let out = sat2.classify(&rows, None, &bounded_limits).unwrap();
    assert!(out.complete && out.consistent);
    // Also test a pure-complement ontology under tight refusal budgets where `complement`
    // is entered via `bounds::classify` (min_defs = 1) and must leave meter.mark() == 0.
    let mut sat3 = Saturation::new();
    let mid_limits = Limits {
        max_memory: Some(256 * 1024),
        threads: 1,
        ..tight()
    };
    let _ = sat3.classify(&rows, None, &mid_limits);
}

#[test]
fn roots_only_individuals_covers_data_same_diff_nominals_haskey_and_swrl() {
    // P3 + P2-1: cover DataPropertyAssertion (plain vs datatype-checker/negative),
    // SameIndividual, DifferentIndividuals, nominals, HasKey, SWRL-generated assertions,
    // and cancellation polling of `individuals_are_roots_only`.
    let plain_data = "TransitiveObjectProperty(:po)
         InverseObjectProperties(:po :hp)
         SubClassOf(:Part ObjectSomeValuesFrom(:po :Whole))
         SubClassOf(ObjectSomeValuesFrom(:hp :Part) :HasPart)
         SubClassOf(:Whole ObjectSomeValuesFrom(:hp :Part))
         ClassAssertion(:Whole :ind1)
         DataPropertyAssertion(:label :ind1 \"alpha\"^^xsd:string)";
    let ax_pd = ontology(plain_data);
    let r_pd: Vec<_> = ax_pd.iter().map(|a| &a.kind).collect();
    let mut s_pd = Saturation::new();
    let out_pd = s_pd.classify(&r_pd, None, &Limits::default()).unwrap();
    assert!(out_pd.complete && out_pd.consistent);
    assert!(
        s_pd.index
            .as_ref()
            .unwrap()
            .individuals_are_roots_only(&|| false),
        "plain DataPropertyAssertion normalizes to a unary told subsumer and stays roots-only"
    );
    assert!(
        !s_pd
            .index
            .as_ref()
            .unwrap()
            .individuals_are_roots_only(&|| true),
        "cancellation callback must conservatively decline roots-only absorption"
    );

    // NegativeDataPropertyAssertion introduces `Conj(Nominal, DataSome)` -> not roots-only.
    let neg_data = "ClassAssertion(:A :ind1)
         NegativeDataPropertyAssertion(:label :ind1 \"alpha\"^^xsd:string)";
    let ax_nd = ontology(neg_data);
    let r_nd: Vec<_> = ax_nd.iter().map(|a| &a.kind).collect();
    let mut s_nd = Saturation::new();
    let out_nd = s_nd.classify(&r_nd, None, &Limits::default()).unwrap();
    assert!(out_nd.complete && out_nd.consistent);
    assert!(
        !s_nd
            .index
            .as_ref()
            .unwrap()
            .individuals_are_roots_only(&|| false)
    );

    // SameIndividual -> Nominal(ind1) has told subsumer Nominal(ind2) -> not roots-only.
    let same_ind = "ClassAssertion(:A :ind1)
         SameIndividual(:ind1 :ind2)";
    let ax_si = ontology(same_ind);
    let r_si: Vec<_> = ax_si.iter().map(|a| &a.kind).collect();
    let mut s_si = Saturation::new();
    let out_si = s_si.classify(&r_si, None, &Limits::default()).unwrap();
    assert!(out_si.complete && out_si.consistent);
    assert!(
        !s_si
            .index
            .as_ref()
            .unwrap()
            .individuals_are_roots_only(&|| false)
    );

    // DifferentIndividuals -> disjoint_of(Nominal) is non-empty -> not roots-only.
    let diff_ind = "ClassAssertion(:A :ind1)
         ClassAssertion(:A :ind2)
         DifferentIndividuals(:ind1 :ind2)";
    let ax_di = ontology(diff_ind);
    let r_di: Vec<_> = ax_di.iter().map(|a| &a.kind).collect();
    let mut s_di = Saturation::new();
    let out_di = s_di.classify(&r_di, None, &Limits::default()).unwrap();
    assert!(out_di.complete && out_di.consistent);
    assert!(
        !s_di
            .index
            .as_ref()
            .unwrap()
            .individuals_are_roots_only(&|| false)
    );

    // Nominal in class expression (`ObjectHasValue`) -> Exist(_, Nominal) -> not roots-only.
    let nominal = "SubClassOf(:A ObjectHasValue(:r :ind1))
         ClassAssertion(:B :ind1)";
    let ax_nom = ontology(nominal);
    let r_nom: Vec<_> = ax_nom.iter().map(|a| &a.kind).collect();
    let mut s_nom = Saturation::new();
    let out_nom = s_nom.classify(&r_nom, None, &Limits::default()).unwrap();
    assert!(out_nom.complete && out_nom.consistent);
    assert!(
        !s_nom
            .index
            .as_ref()
            .unwrap()
            .individuals_are_roots_only(&|| false)
    );

    // HasKey -> keys non-empty -> not roots-only.
    let has_key = "HasKey(:A (:r) ())
         ClassAssertion(:A :ind1)";
    let ax_hk = ontology(has_key);
    let r_hk: Vec<_> = ax_hk.iter().map(|a| &a.kind).collect();
    let mut s_hk = Saturation::new();
    let out_hk = s_hk.classify(&r_hk, None, &Limits::default()).unwrap();
    assert!(out_hk.complete && out_hk.consistent);
    assert!(
        !s_hk
            .index
            .as_ref()
            .unwrap()
            .individuals_are_roots_only(&|| false)
    );

    // SWRL rule generating an ObjectPropertyAssertion must derive the universal target on
    // the linked individual and disable `individuals_are_roots_only`.
    let swrl = "SubClassOf(:A ObjectAllValuesFrom(:po :Target))
         ClassAssertion(:A :ind1)
         ClassAssertion(:B :ind2)
         DLSafeRule(
             Body(ClassAtom(:A Variable(:x)) ClassAtom(:B Variable(:y)))
             Head(ObjectPropertyAtom(:po Variable(:x) Variable(:y)))
         )";
    let ax_swrl = ontology(swrl);
    let r_swrl: Vec<_> = ax_swrl.iter().map(|a| &a.kind).collect();
    let mut s_swrl = Saturation::new();
    let out_swrl = s_swrl.classify(&r_swrl, None, &Limits::default()).unwrap();
    assert!(out_swrl.complete && out_swrl.consistent);
    let ind2 = NamedIndividual::new("urn:bounds:ind2");
    assert!(
        s_swrl
            .realization()
            .unwrap()
            .types
            .iter()
            .find(|(ind, _)| ind == &ind2)
            .is_some_and(|(_, cs)| cs.iter().any(|c| c == &class("Target"))),
        "SWRL-generated ObjectPropertyAssertion must propagate universal filler to ind2"
    );
}

#[test]
fn pure_complement_prune_by_clash_work_exhaustion_declines_cleanly() {
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            complement::TEST_EXHAUST_PRUNE_WORK.with(|c| c.set(false));
        }
    }

    let body = "SubClassOf(:B :A)
         SubClassOf(:A ObjectAllValuesFrom(:r :W))
         DisjointClasses(:V :W)
         EquivalentClasses(:D ObjectComplementOf(ObjectSomeValuesFrom(:r :V)))";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = tight();

    // Baseline: without work exhaustion, complement::classify certifies the full taxonomy.
    let admitted = std::sync::Arc::new(AtomicUsize::new(0));
    let session = Session {
        limits: &limits,
        admitted: &admitted,
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let mut sat = Saturation::new();
    let mut effort = Effort::default();
    let baseline = complement::classify(&mut sat, &rows, &session, 0, 1, &mut effort)
        .unwrap()
        .expect("baseline pure-complement ontology should certify");
    assert!(baseline.0);
    assert!(baseline.1.is_subclass(&class("A"), &class("D")));
    assert!(baseline.1.is_subclass(&class("B"), &class("D")));

    // Work exhaustion inside prune_by_clash must decline (`Ok(None)`) rather than
    // silently discarding remaining queued items and certifying an incomplete taxonomy.
    let _guard = ResetGuard;
    complement::TEST_EXHAUST_PRUNE_WORK.with(|c| c.set(true));
    let admitted2 = std::sync::Arc::new(AtomicUsize::new(0));
    let session2 = Session {
        limits: &limits,
        admitted: &admitted2,
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let mut sat2 = Saturation::new();
    let mut effort2 = Effort::default();
    let exhausted = complement::classify(&mut sat2, &rows, &session2, 0, 1, &mut effort2).unwrap();
    assert!(
        exhausted.is_none(),
        "work exhaustion during prune_by_clash must decline complement classification"
    );
}

#[test]
fn inverse_union_domain_realizes_named_individual() {
    let body = "
        SubClassOf(:ScientificTheory :ConceptualWork)
        DisjointClasses(:ConceptualWork :TextualMaterial)
        InverseObjectProperties(:wasAuthoredBy :isTheAuthorOf)
        ObjectPropertyDomain(:wasAuthoredBy ObjectUnionOf(:TextualMaterial :AbstractText))
        ObjectPropertyRange(:isTheAuthorOf ObjectUnionOf(:AbstractText :ConceptualWork :Proposition :TextualMaterial))
        ObjectPropertyAssertion(:isTheAuthorOf :Einstein :SpecialRelativity)
        ClassAssertion(:ScientificTheory :SpecialRelativity)
        ObjectPropertyAssertion(:isTheAuthorOf :Author2 :Book2)
        ClassAssertion(:TextualMaterial :Book2)
        DisjointClasses(:AbstractText :TextualMaterial)
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let sr = NamedIndividual::new("urn:bounds:SpecialRelativity");
    for lim in [
        tight(),
        Limits {
            dl_work: Some(1),
            bounds: true,
            ..Limits::default()
        },
    ] {
        let mut sat = Saturation::new();
        let out = sat.classify(&rows, None, &lim).unwrap();
        assert!(out.complete && out.consistent);
        assert!(out.stats.bounds_certified);
        let types = sat
            .realization()
            .unwrap()
            .types
            .into_iter()
            .find(|(ind, _)| ind == &sr)
            .map(|(_, cs)| cs)
            .unwrap_or_default();
        assert!(
            types.contains(&class("AbstractText")),
            "SpecialRelativity must realize AbstractText via inverse + union domain; got {types:?}"
        );
    }
}

#[test]
fn inverse_union_domain_does_not_overderive_disjunct() {
    let body = "
        SubClassOf(:EventType :InheritableType)
        SubClassOf(:TopicType :InheritableType)
        SubClassOf(:NonEarthSolarPlanet :PhysicalObject)
        DisjointClasses(:PhysicalObject :Event)
        DisjointClasses(:PhysicalObject :FunctionalProcess)
        DisjointClasses(:PhysicalObject :WavePropagationEvent)
        InverseObjectProperties(:wasEmittedByObject :emittedTheWave)
        SubObjectPropertyOf(:emittedTheWave :hasParticipant)
        ObjectPropertyDomain(:wasEmittedByObject ObjectUnionOf(:WavePropagationEvent :EventType))
        ObjectPropertyRange(:emittedTheWave ObjectUnionOf(:WavePropagationEvent :EventType))
        ObjectPropertyDomain(:hasParticipant ObjectUnionOf(:Event :EventType :FunctionalProcess :TopicType))
        ObjectPropertyAssertion(:wasEmittedByObject :Light :Jupiter)
        ClassAssertion(:NonEarthSolarPlanet :Jupiter)
        ClassAssertion(:WavePropagationEvent :Light)
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let jup = NamedIndividual::new("urn:bounds:Jupiter");
    let mut sat = Saturation::new();
    let out = sat.classify(&rows, None, &tight()).unwrap();
    assert!(out.complete && out.consistent);
    let types = sat
        .realization()
        .unwrap()
        .types
        .into_iter()
        .find(|(ind, _)| ind == &jup)
        .map(|(_, cs)| cs)
        .unwrap_or_default();
    assert!(
        types.contains(&class("InheritableType")),
        "Jupiter must realize InheritableType; got {types:?}"
    );
    assert!(
        !types.contains(&class("EventType")),
        "Jupiter must NOT spuriously realize EventType; got {types:?}"
    );
}

#[test]
fn inverse_union_range_forces_jupiter_event_type() {
    // In ORE 9577 the inverse of hasParticipant puts Jupiter at the range end
    // of isaParticipantIn. Its range omits TopicType, which the domain allows.
    // Omit the independent hadMissingThing route so only this range varies.
    let body = "
        ObjectPropertyAssertion(:wasEmittedByObject :LightFromJupiterObservedByPat :Jupiter)
        InverseObjectProperties(:wasEmittedByObject :emittedTheWave)
        SubObjectPropertyOf(:emittedTheWave :hasParticipant)
        InverseObjectProperties(:isaParticipantIn :hasParticipant)
        ObjectPropertyDomain(:hasParticipant ObjectUnionOf(
            :Event :EventType :FunctionalProcess :TopicType))
        SubClassOf(:EventType :InheritableType)
        SubClassOf(:TopicType :InheritableType)
        ClassAssertion(:NonEarthSolarPlanet :Jupiter)
        SubClassOf(:NonEarthSolarPlanet :NonEarthPlanet)
        SubClassOf(:NonEarthPlanet :Planet)
        SubClassOf(:Planet :AstronomicalBody)
        SubClassOf(:AstronomicalBody :WholeObject)
        SubClassOf(:WholeObject :PhysicalObject)
        DisjointClasses(:PhysicalObject :SituationProcessEventOrState)
        SubClassOf(:Event :Situation-Localized)
        SubClassOf(:Situation-Localized :SituationProcessEventOrState)
        SubClassOf(:FunctionalProcess :SituationProcessEventOrState)
    ";
    let range = "ObjectPropertyRange(:isaParticipantIn ObjectUnionOf(
        :Event :EventType :FunctionalProcess))";
    for (extra, expect_event_type) in [("", false), (range, true)] {
        let axioms = ontology(&format!("{body}\n{extra}"));
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let (out, sat) = classify(&rows, &tight());
        assert!(out.complete && out.consistent, "extra axiom {extra:?}");
        let types = sat.realization().unwrap().types;
        let (_, jupiter) = types
            .iter()
            .find(|(i, _)| i.as_str() == "urn:bounds:Jupiter")
            .expect("missing Jupiter realization");
        assert!(jupiter.contains(&class("InheritableType")), "{jupiter:?}");
        assert!(!jupiter.contains(&class("TopicType")), "{jupiter:?}");
        assert_eq!(
            jupiter.contains(&class("EventType")),
            expect_event_type,
            "extra axiom {extra:?}, Jupiter types {jupiter:?}"
        );
    }
}

#[test]
fn unused_singly_defined_datatype_eliminated_but_used_controls_preserved() {
    // Unused singly-defined enumerated datatype should be eliminated so bounds certify.
    let unused_body = r#"
        DatatypeDefinition(:UnusedEnum DataOneOf("a" "b" "c"))
        SubClassOf(:A ObjectUnionOf(:B :C))
        SubClassOf(:B :D)
        SubClassOf(:C :D)
    "#;
    let axioms = ontology(unused_body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let elim = unused_datatype_definitions(&rows, &s).unwrap();
    assert!(
        elim.contains(&0),
        "unused singly-defined datatype at index 0 must be eliminable"
    );
    let mut sat = Saturation::new();
    let out = sat.classify(&rows, None, &tight()).unwrap();
    assert!(out.complete && out.consistent);
    assert!(out.stats.bounds_certified);
    assert!(out.taxonomy.is_subclass(&class("A"), &class("D")));
    assert!(!out.taxonomy.is_subclass(&class("A"), &class("B")));

    // Control 1: datatype used as a literal datatype MUST NOT be eliminated.
    let lit_used = r#"
        DatatypeDefinition(:LitDt DataOneOf("a" "b"))
        DataPropertyAssertion(:dp :i "a"^^:LitDt)
        SubClassOf(:A :B)
    "#;
    let lit_axioms = ontology(lit_used);
    let lit_rows: Vec<_> = lit_axioms.iter().map(|a| &a.kind).collect();
    let elim_lit = unused_datatype_definitions(&lit_rows, &s).unwrap();
    assert!(
        elim_lit.is_empty(),
        "datatype referenced by a literal MUST NOT be eliminated"
    );

    // Control 2: datatype used in a restriction MUST NOT be eliminated.
    let restr_used = r#"
        DatatypeDefinition(:RestrDt DataOneOf("a" "b"))
        SubClassOf(:A DataSomeValuesFrom(:dp :RestrDt))
    "#;
    let restr_axioms = ontology(restr_used);
    let restr_rows: Vec<_> = restr_axioms.iter().map(|a| &a.kind).collect();
    let elim_restr = unused_datatype_definitions(&restr_rows, &s).unwrap();
    assert!(
        elim_restr.is_empty(),
        "datatype referenced by a DataSomeValuesFrom restriction MUST NOT be eliminated"
    );

    // Control 3: doubly-defined datatype MUST NOT be eliminated.
    let double_def = r#"
        DatatypeDefinition(:DoubleDt DataOneOf("a" "b"))
        DatatypeDefinition(:DoubleDt DataOneOf("b" "c"))
        SubClassOf(:A :B)
    "#;
    let dbl_axioms = ontology(double_def);
    let dbl_rows: Vec<_> = dbl_axioms.iter().map(|a| &a.kind).collect();
    let elim_dbl = unused_datatype_definitions(&dbl_rows, &s).unwrap();
    assert!(
        elim_dbl.is_empty(),
        "doubly-defined datatype MUST NOT be eliminated"
    );
}

#[test]
fn upper_inconsistent_but_satisfiable_class_settled_by_bottom_backup() {
    // `:S` has `>=2 r.B` and `<=2 r.B` alongside a non-Horn union; plain Horn upper bounds
    // tighten `<=2` to `<=1` making `:S` unsatisfiable in plain bounds while `:S` is
    // satisfiable in the ontology and entails `:S <= :Sup` but not `:S <= :Other`.
    let body = "
        SubClassOf(:S ObjectMinCardinality(2 :r :B))
        SubClassOf(:S ObjectMaxCardinality(2 :r :B))
        SubClassOf(:S ObjectUnionOf(:U1 :U2))
        SubClassOf(:U1 :Sup)
        SubClassOf(:U2 :Sup)
        SubClassOf(:Other :ThingTag)
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat_dl = Saturation::new();
    let dl = sat_dl
        .classify(
            &rows,
            None,
            &Limits {
                bounds: false,
                ..Limits::default()
            },
        )
        .unwrap();
    let mut sat_b = Saturation::new();
    let b = sat_b.classify(&rows, None, &tight()).unwrap();
    assert!(b.complete && b.consistent);
    assert!(!b.taxonomy.is_unsatisfiable(&class("S")));
    assert!(b.taxonomy.is_subclass(&class("S"), &class("Sup")));
    assert!(!b.taxonomy.is_subclass(&class("S"), &class("Other")));
    assert_eq!(lines(&b.taxonomy), lines(&dl.taxonomy));
}

#[test]
fn star_seed_pair_preserves_target_lost_by_subject_only_seed() {
    // `ObjectAllValuesFrom(:r :B) <= :D` is top-local when `:D` is outside the seed, so
    // a subject-only `{:C}` star module drops it; seeding `{:C, :D}` preserves it.
    let body = "
        SubClassOf(:C ObjectUnionOf(:C1 :C2))
        SubClassOf(:C1 ObjectAllValuesFrom(:r :B))
        SubClassOf(:C2 ObjectAllValuesFrom(:r :B))
        SubClassOf(ObjectAllValuesFrom(:r :B) :D)
        SubClassOf(:B :Tag)
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let meter = Meter::new(None);
    let stop = || false;
    let mut loc = crate::transform::LocalityIndex::build(&rows, &stop, &meter).unwrap();
    let mut sub_only = loc
        .star_module_iris(&["urn:bounds:C"], None, &stop, &meter)
        .unwrap()
        .unwrap();
    let sub_has_d = sub_only.preserves(&loc, "urn:bounds:D");
    sub_only.free(&meter);
    assert!(
        !sub_has_d,
        "subject-only star module of {{C}} should not preserve target D"
    );
    let mut pair_mod = loc
        .star_module_iris(&["urn:bounds:C", "urn:bounds:D"], None, &stop, &meter)
        .unwrap()
        .unwrap();
    assert!(pair_mod.preserves(&loc, "urn:bounds:C"));
    assert!(pair_mod.preserves(&loc, "urn:bounds:D"));
    pair_mod.free(&meter);
    loc.free(&meter);
    assert_eq!(meter.live(), 0);

    let mut sat_dl = Saturation::new();
    let dl = sat_dl
        .classify(
            &rows,
            None,
            &Limits {
                bounds: false,
                ..Limits::default()
            },
        )
        .unwrap();
    let mut sat_b = Saturation::new();
    let b = sat_b.classify(&rows, None, &tight()).unwrap();
    assert!(b.complete && b.consistent);
    assert!(b.taxonomy.is_subclass(&class("C"), &class("D")));
    assert_eq!(lines(&b.taxonomy), lines(&dl.taxonomy));
}

#[test]
fn abox_nominal_changes_tbox_subsumption() {
    let body = "
        SubClassOf(:A ObjectOneOf(:i))
        SubClassOf(:A ObjectUnionOf(:U1 :U2))
        ClassAssertion(:B :i)
        SubClassOf(:U1 :Tag)
        SubClassOf(:U2 :Tag)
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat_dl = Saturation::new();
    let dl = sat_dl
        .classify(
            &rows,
            None,
            &Limits {
                bounds: false,
                ..Limits::default()
            },
        )
        .unwrap();
    let mut sat_b = Saturation::new();
    let b = sat_b.classify(&rows, None, &tight()).unwrap();
    assert!(b.complete && b.consistent);
    assert!(
        b.taxonomy.is_subclass(&class("A"), &class("B")),
        "ABox assertion B(i) with A <= {{i}} must entail A <= B"
    );
    assert_eq!(lines(&b.taxonomy), lines(&dl.taxonomy));
}

#[test]
fn inconsistency_elsewhere_in_ontology_detected_with_bounds() {
    let body = "
        SubClassOf(:A ObjectUnionOf(:B :C))
        SubClassOf(:B :D)
        SubClassOf(:C :D)
        DisjointClasses(:Good :Bad)
        ClassAssertion(:Good :x)
        ClassAssertion(:Bad :x)
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let out = sat.classify(&rows, None, &tight()).unwrap();
    assert!(out.complete);
    assert!(
        !out.consistent,
        "global inconsistency unrelated to union classes must still be detected"
    );
}

#[test]
fn hp_mp_nested_existential_union_equivalence() {
    // Pattern of `HP_0000235 ≡ HP_0011329` / `MP_0000822 ≡ MP_0002200`: nested existential
    // over a union with transitive `part_of` and equivalent defined classes.
    let body = "
        TransitiveObjectProperty(:part_of)
        InverseObjectProperties(:part_of :has_part)
        EquivalentClasses(:P1 ObjectSomeValuesFrom(:has_part ObjectIntersectionOf(:Qual ObjectSomeValuesFrom(:inheres_in ObjectUnionOf(:OrgA :OrgB)))))
        EquivalentClasses(:OrgUnion ObjectUnionOf(:OrgA :OrgB))
        EquivalentClasses(:P2 ObjectSomeValuesFrom(:has_part ObjectIntersectionOf(:Qual ObjectSomeValuesFrom(:inheres_in :OrgUnion))))
        SubClassOf(:SubOrgA :OrgA)
        SubClassOf(:SubOrgB :OrgB)
        DisjointClasses(:OrgA :OrgB)
        SubClassOf(:P3 ObjectSomeValuesFrom(:has_part ObjectIntersectionOf(:Qual ObjectSomeValuesFrom(:inheres_in :SubOrgA))))
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat_dl = Saturation::new();
    let dl = sat_dl
        .classify(
            &rows,
            None,
            &Limits {
                bounds: false,
                ..Limits::default()
            },
        )
        .unwrap();
    let mut sat_b = Saturation::new();
    let b = sat_b.classify(&rows, None, &tight()).unwrap();
    assert!(b.complete && b.consistent);
    assert!(b.taxonomy.is_subclass(&class("P1"), &class("P2")));
    assert!(b.taxonomy.is_subclass(&class("P2"), &class("P1")));
    assert!(b.taxonomy.is_subclass(&class("P3"), &class("P1")));
    assert_eq!(lines(&b.taxonomy), lines(&dl.taxonomy));
}

#[test]
fn fma_union_domain_bottom_propagation() {
    // Pattern of `fma`: union-valued ObjectPropertyDomain forces an unsat class `:Mid`
    // because both disjuncts clash with `:E`, propagating bottom to all descendants `:Leaf`.
    let body = "
        ObjectPropertyDomain(:has_part ObjectUnionOf(:D1 :D2))
        DisjointClasses(:E :D1)
        DisjointClasses(:E :D2)
        SubClassOf(:Mid :E)
        SubClassOf(:Mid ObjectSomeValuesFrom(:has_part :X))
        SubClassOf(:Leaf :Mid)
        SubClassOf(:Ok ObjectSomeValuesFrom(:has_part :X))
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat_dl = Saturation::new();
    let dl = sat_dl
        .classify(
            &rows,
            None,
            &Limits {
                bounds: false,
                ..Limits::default()
            },
        )
        .unwrap();
    let mut sat_b = Saturation::new();
    let b = sat_b.classify(&rows, None, &tight()).unwrap();
    assert!(b.complete && b.consistent);
    assert!(b.taxonomy.is_unsatisfiable(&class("Mid")));
    assert!(b.taxonomy.is_unsatisfiable(&class("Leaf")));
    assert!(!b.taxonomy.is_unsatisfiable(&class("Ok")));
    assert_eq!(lines(&b.taxonomy), lines(&dl.taxonomy));
}

#[test]
fn root_alt_cyclic_rotation_closes_overlapping_unions_without_poison() {
    // Combines a globally poisonous union (`Entity ≡ Mat ⊔ Immat` with `range(rel) = Mat`
    // and `A ⊑ Entity ⊓ ∃rel.Entity`) with overlapping 2/3-way unions (`U12`, `U234`),
    // exercising `RootAlt` coherent cyclic rotation.
    let body = "
        EquivalentClasses(:Entity ObjectUnionOf(:Mat :Immat))
        DisjointClasses(:Mat :Immat)
        ObjectPropertyRange(:rel :Mat)
        SubClassOf(:Holder :Entity)
        SubClassOf(:Holder ObjectSomeValuesFrom(:rel :Entity))
        EquivalentClasses(:U12 ObjectUnionOf(:L1 :L2))
        EquivalentClasses(:U234 ObjectUnionOf(:L2 :L3 :L4))
        DisjointClasses(:L1 :L2 :L3 :L4)
        SubClassOf(:L1 :Mat)
        SubClassOf(:L2 :Mat)
        SubClassOf(:L3 :Mat)
        SubClassOf(:L4 :Mat)
    ";
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat_dl = Saturation::new();
    let dl = sat_dl
        .classify(
            &rows,
            None,
            &Limits {
                bounds: false,
                ..Limits::default()
            },
        )
        .unwrap();
    let mut sat_b = Saturation::new();
    let b = sat_b.classify(&rows, None, &tight()).unwrap();
    assert!(b.complete && b.consistent);
    assert!(!b.taxonomy.is_subclass(&class("Holder"), &class("Mat")));
    assert!(!b.taxonomy.is_subclass(&class("U12"), &class("U234")));
    assert!(!b.taxonomy.is_subclass(&class("U234"), &class("U12")));
    assert_eq!(lines(&b.taxonomy), lines(&dl.taxonomy));
}

#[test]
fn single_module_settle_decline_falls_back_to_batched_without_panic() {
    use std::fmt::Write;
    // Build a large ontology (> FULL_MODULE_CAP = 3500) with two open disjunctive classes
    // whose combined module exceeds FULL_MODULE_CAP so single-module `settle` declines and
    // falls back to `cap.open_work` + `settle_batched`.
    let mut body = String::from(
        "SubClassOf(:A ObjectUnionOf(:U1 :U2))
         SubClassOf(:U1 :T1)
         SubClassOf(:U2 :T1)
         SubClassOf(:B ObjectUnionOf(:V1 :V2))
         SubClassOf(:V1 :T2)
         SubClassOf(:V2 :T2)
         SubClassOf(:B :K0) ",
    );
    for i in 0..3510 {
        write!(body, "SubClassOf(:K{i} :K{}) ", i + 1).unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let out = sat
        .classify(
            &rows,
            None,
            &Limits {
                dl_work: Some(1),
                bounds: true,
                ..Limits::default()
            },
        )
        .unwrap();
    assert!(out.complete && out.consistent);
    assert!(out.taxonomy.is_subclass(&class("A"), &class("T1")));
    assert!(out.taxonomy.is_subclass(&class("B"), &class("T2")));

    // Directly verify `Cap::free` leaves `open_work` safe to call without panicking.
    let small = ontology("SubClassOf(:A :B)");
    let small_rows: Vec<_> = small.iter().map(|a| &a.kind).collect();
    let mut sat_s = Saturation::new();
    let tax = sat_s
        .classify(&small_rows, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let before_live = meter.live();
    let mut cap = Cap::new(tax.nodes().len(), &s).unwrap();
    cap.count = 1;
    cap.free(&meter);
    assert_eq!(cap.count, 0);
    assert_eq!(
        cap.open_work(),
        (usize::MAX, usize::MAX, usize::MAX, usize::MAX)
    );
    assert_eq!(meter.live(), before_live);
}

#[test]
fn rotation_units_and_changed_units_memory_refusal_leaks_zero_bytes() {
    use std::fmt::Write;
    let mut body = String::new();
    for i in 0..40 {
        write!(
            body,
            "SubClassOf(:P{i} ObjectUnionOf(:D{i}a :D{i}b :D{i}c))
             SubClassOf(:C{i} :P{i})
             SubClassOf(:C{i} ObjectUnionOf(:E{i}a :E{i}b))
             SubClassOf(:E{i}a :D{i}a)
             SubClassOf(:E{i}b :D{i}b) "
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let tax = sat
        .classify(&rows, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let setup_meter = Meter::new(None);
    let setup_s = Scratch {
        meter: &setup_meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let closed = closure(&tax, false, &setup_s).unwrap().unwrap();
    let heads = split::heads(&rows, true, true, &setup_s).unwrap().unwrap();
    assert!(!heads.is_empty());

    let open = Meter::new(None);
    let s_open = Scratch {
        meter: &open,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let (units, units_held) = split::rotation_units(&heads, &tax, &closed, &s_open).unwrap();
    assert!(!units.is_empty());
    let rot_peak = open.peak();
    let (changed, changed_held) =
        split::changed_rotation_units(&heads, &units, 0, 1, &tax, &closed, &s_open).unwrap();
    let _ = changed;
    let changed_peak = open.peak();
    drop(changed_held);
    drop(units_held);
    assert_eq!(open.live(), 0);
    assert!(rot_peak > 1024);

    let mut refused_units = 0usize;
    for cap in [64, 256, rot_peak / 2, rot_peak.saturating_sub(1)] {
        let admit = move |bytes: usize| bytes <= cap;
        let meter = Meter::new(Some(&admit));
        let limits = Limits {
            max_memory: Some(cap),
            ..Limits::default()
        };
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        match split::rotation_units(&heads, &tax, &closed, &s) {
            Err(Error::Memory { .. }) => {
                refused_units += 1;
                assert_eq!(meter.live(), 0, "rotation_units leaked at cap {cap}");
            }
            Ok((_, held)) => {
                drop(held);
                assert_eq!(meter.live(), 0);
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert!(refused_units >= 2);

    let mut refused_changed = 0usize;
    for cap in [64, 256, changed_peak / 2, changed_peak.saturating_sub(1)] {
        let admit = move |bytes: usize| bytes <= cap;
        let meter = Meter::new(Some(&admit));
        let limits = Limits {
            max_memory: Some(cap),
            ..Limits::default()
        };
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        match split::changed_rotation_units(&heads, &units, 0, 1, &tax, &closed, &s) {
            Err(Error::Memory { .. }) => {
                refused_changed += 1;
                assert_eq!(
                    meter.live(),
                    0,
                    "changed_rotation_units leaked at cap {cap}"
                );
            }
            Ok((_, held)) => {
                drop(held);
                assert_eq!(meter.live(), 0);
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert!(refused_changed >= 2);
}

#[test]
fn functional_existential_props_memory_refusal_leaks_zero_bytes() {
    use std::fmt::Write;
    let mut body = String::from("FunctionalObjectProperty(:p0) ");
    for i in 0..80 {
        write!(
            body,
            "SubObjectPropertyOf(:p{} :p{i})
             EquivalentObjectProperties(:p{i} :q{i}) ",
            i + 1
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();

    let open = Meter::new(None);
    let s_open = Scratch {
        meter: &open,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let (props, held) = guarded::functional_existential_props(rows.iter().copied(), &s_open)
        .unwrap()
        .unwrap();
    assert!(props.len() >= 80);
    let peak = open.peak();
    drop(held);
    assert_eq!(open.live(), 0);
    assert!(peak > 1024);

    let mut refused = 0usize;
    for cap in [64, 256, peak / 4, peak / 2, peak.saturating_sub(1)] {
        let admit = move |bytes: usize| bytes <= cap;
        let meter = Meter::new(Some(&admit));
        let limits = Limits {
            max_memory: Some(cap),
            ..Limits::default()
        };
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        match guarded::functional_existential_props(rows.iter().copied(), &s) {
            Err(Error::Memory { .. }) => {
                refused += 1;
                assert_eq!(
                    meter.live(),
                    0,
                    "functional_existential_props leaked at cap {cap}"
                );
            }
            Ok(Some((_, h))) => {
                drop(h);
                assert_eq!(meter.live(), 0);
            }
            Ok(None) => assert_eq!(meter.live(), 0),
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert!(refused >= 3);
}

#[test]
fn seen_uppers_and_unused_datatypes_poll_every_32_steps() {
    use std::fmt::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // SeenUppers::insert_if_new must poll every 32 axioms while hashing/comparing.
    let mut body = String::new();
    for i in 0..100 {
        write!(body, "SubClassOf(:C{i} :D{i}) ").unwrap();
    }
    let axioms = ontology(&body);
    let kinds: Vec<K> = axioms.into_iter().map(|a| a.kind).collect();
    let polls = Arc::new(AtomicUsize::new(0));
    let p_cl = Arc::clone(&polls);
    let limits = Limits {
        cancelled: Some(Arc::new(move || p_cl.fetch_add(1, Ordering::Relaxed) >= 2)),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut seen = SeenUppers::new(&meter);
    let res = seen.insert_if_new(&kinds, &s);
    assert!(
        matches!(res, Err(Error::Cancelled)),
        "expected 32-step cancellation inside SeenUppers::insert_if_new, got {res:?}"
    );
    drop(seen);
    assert_eq!(meter.live(), 0);

    // unused_datatype_definitions must poll every 32 definitions/RHS expressions.
    let mut dt_body = String::new();
    for i in 0..80 {
        write!(
            dt_body,
            "DatatypeDefinition(:dt{i} <http://www.w3.org/2001/XMLSchema#integer>) "
        )
        .unwrap();
    }
    let dt_axioms = ontology(&dt_body);
    let dt_rows: Vec<&K> = dt_axioms.iter().map(|a| &a.kind).collect();
    let dt_polls = Arc::new(AtomicUsize::new(0));
    let dp = Arc::clone(&dt_polls);
    let dt_limits = Limits {
        cancelled: Some(Arc::new(move || dp.fetch_add(1, Ordering::Relaxed) >= 3)),
        ..Limits::default()
    };
    let dt_meter = Meter::new(None);
    let dt_s = Scratch {
        meter: &dt_meter,
        limits: &dt_limits,
        work: Cell::new(0),
    };
    let dt_res = unused_datatype_definitions(&dt_rows, &dt_s);
    assert!(
        matches!(dt_res, Err(Error::Cancelled)),
        "expected 32-step cancellation inside unused_datatype_definitions, got {dt_res:?}"
    );
    assert_eq!(dt_meter.live(), 0);
}

#[test]
fn seen_uppers_and_unused_datatypes_poll_inside_single_large_axiom() {
    use std::fmt::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Build ONE single large axiom with 200 disjuncts.
    let mut big_body = String::from("SubClassOf(:BigHead ObjectUnionOf(");
    for i in 0..200 {
        write!(big_body, ":U{i} ").unwrap();
    }
    big_body.push_str("))");
    let big_axioms = ontology(&big_body);
    assert_eq!(big_axioms.len(), 1);
    let big_kinds: Vec<K> = big_axioms.iter().map(|a| a.kind.clone()).collect();

    // 1. SeenUppers::insert_if_new must poll multiple times while hashing a single large axiom.
    let hash_polls = Arc::new(AtomicUsize::new(0));
    let hp_cl = Arc::clone(&hash_polls);
    let count_limits = Limits {
        cancelled: Some(Arc::new(move || {
            hp_cl.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    let count_s = Scratch {
        meter: &meter,
        limits: &count_limits,
        work: Cell::new(0),
    };
    let mut seen = SeenUppers::new(&meter);
    assert!(seen.insert_if_new(&big_kinds, &count_s).unwrap());
    let first_insert_polls = hash_polls.load(Ordering::Relaxed);
    assert!(
        first_insert_polls >= 10,
        "expected intra-axiom polling while hashing & sizing 1 large axiom, got {first_insert_polls}"
    );

    // Cancel mid-hashing of the single large axiom (trigger = 2).
    let hash_cancel_polls = Arc::new(AtomicUsize::new(0));
    let hcp_cl = Arc::clone(&hash_cancel_polls);
    let hash_cancel_limits = Limits {
        cancelled: Some(Arc::new(move || {
            hcp_cl.fetch_add(1, Ordering::Relaxed) >= 2
        })),
        ..Limits::default()
    };
    let m_hash = Meter::new(None);
    let s_hash = Scratch {
        meter: &m_hash,
        limits: &hash_cancel_limits,
        work: Cell::new(0),
    };
    let mut seen_fresh = SeenUppers::new(&m_hash);
    let hash_res = seen_fresh.insert_if_new(&big_kinds, &s_hash);
    assert!(
        matches!(hash_res, Err(Error::Cancelled)),
        "expected cancellation inside single-axiom hashing, got {hash_res:?}"
    );
    drop(seen_fresh);
    assert_eq!(m_hash.live(), 0);

    // 2. Duplicate insert of the single large axiom must also poll multiple times inside
    // structural equality comparison (not just during hashing).
    let dup_polls = Arc::new(AtomicUsize::new(0));
    let dp_cl = Arc::clone(&dup_polls);
    let dup_count_limits = Limits {
        cancelled: Some(Arc::new(move || {
            dp_cl.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..Limits::default()
    };
    let dup_count_s = Scratch {
        meter: &meter,
        limits: &dup_count_limits,
        work: Cell::new(0),
    };
    assert!(!seen.insert_if_new(&big_kinds, &dup_count_s).unwrap());
    let dup_total = dup_polls.load(Ordering::Relaxed);
    // Measure hashing-only polls by running on a slightly different single axiom of the same size.
    let mut diff_body = String::from("SubClassOf(:BigHeadOther ObjectUnionOf(");
    for i in 0..200 {
        write!(diff_body, ":U{i} ").unwrap();
    }
    diff_body.push_str("))");
    let diff_kinds: Vec<K> = ontology(&diff_body).into_iter().map(|a| a.kind).collect();
    // On duplicate hit, `insert_if_new` runs hash + eq (no heap-bytes pass), so `dup_total`
    // is strictly greater than hashing alone (at least +5 polls inside `eq_polled`).
    let hash_only_polls = Arc::new(AtomicUsize::new(0));
    let ho_cl = Arc::clone(&hash_only_polls);
    let ho_limits = Limits {
        cancelled: Some(Arc::new(move || {
            ho_cl.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..Limits::default()
    };
    let mut probe_seen = SeenUppers::new(&meter);
    let ho_s = Scratch {
        meter: &meter,
        limits: &ho_limits,
        work: Cell::new(0),
    };
    let _ = probe_seen.insert_if_new(&diff_kinds, &ho_s).unwrap();
    // For a 200-disjunct union, hashing + equality takes roughly 2x hashing polls (~25+);
    // canceling right after hashing completes (~halfway through dup_total) cancels inside eq.
    assert!(
        dup_total >= 15,
        "expected >= 15 polls across hash+eq of 1 large axiom, got {dup_total}"
    );
    let eq_trigger = dup_total.saturating_sub(3);
    let eq_cancel_polls = Arc::new(AtomicUsize::new(0));
    let ecp_cl = Arc::clone(&eq_cancel_polls);
    let eq_cancel_limits = Limits {
        cancelled: Some(Arc::new(move || {
            ecp_cl.fetch_add(1, Ordering::Relaxed) >= eq_trigger
        })),
        ..Limits::default()
    };
    let eq_cancel_s = Scratch {
        meter: &meter,
        limits: &eq_cancel_limits,
        work: Cell::new(0),
    };
    let eq_res = seen.insert_if_new(&big_kinds, &eq_cancel_s);
    assert!(
        matches!(eq_res, Err(Error::Cancelled)),
        "expected cancellation inside single-axiom equality comparison, got {eq_res:?}"
    );
    drop(probe_seen);
    drop(seen);
    assert_eq!(meter.live(), 0);

    // 3. unused_datatype_definitions must poll every 32 entities inside a single large axiom.
    let mut dt_single_body =
        String::from("DatatypeDefinition(:dt0 <http://www.w3.org/2001/XMLSchema#integer>) ");
    dt_single_body.push_str(&big_body);
    let dt_single_axioms = ontology(&dt_single_body);
    assert_eq!(dt_single_axioms.len(), 2);
    let dt_single_rows: Vec<&K> = dt_single_axioms.iter().map(|a| &a.kind).collect();

    let dt_count = Arc::new(AtomicUsize::new(0));
    let dtc_cl = Arc::clone(&dt_count);
    let dt_count_limits = Limits {
        cancelled: Some(Arc::new(move || {
            dtc_cl.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..Limits::default()
    };
    let dt_m = Meter::new(None);
    let dt_cs = Scratch {
        meter: &dt_m,
        limits: &dt_count_limits,
        work: Cell::new(0),
    };
    let elim = unused_datatype_definitions(&dt_single_rows, &dt_cs).unwrap();
    assert_eq!(elim.len(), 1);
    dt_m.free(crate::classify::hash_table_size(
        elim.len(),
        size_of::<usize>(),
    ));
    assert_eq!(dt_m.live(), 0);
    let dt_polls = dt_count.load(Ordering::Relaxed);
    assert!(
        dt_polls >= 8,
        "expected intra-axiom entity polling inside unused_datatype_definitions, got {dt_polls}"
    );

    let dt_cancel = Arc::new(AtomicUsize::new(0));
    let dtcan_cl = Arc::clone(&dt_cancel);
    let dt_cancel_limits = Limits {
        cancelled: Some(Arc::new(move || {
            dtcan_cl.fetch_add(1, Ordering::Relaxed) >= 4
        })),
        ..Limits::default()
    };
    let dt_can_s = Scratch {
        meter: &dt_m,
        limits: &dt_cancel_limits,
        work: Cell::new(0),
    };
    let dt_can_res = unused_datatype_definitions(&dt_single_rows, &dt_can_s);
    assert!(
        matches!(dt_can_res, Err(Error::Cancelled)),
        "expected cancellation inside single large axiom traversal in unused_datatype_definitions, got {dt_can_res:?}"
    );
    assert_eq!(dt_m.live(), 0);

    // 4. Single DatatypeDefinition with a large DataOneOf must also poll inside range_well_formed.
    let mut oneof_dt_body = String::from("DatatypeDefinition(:dt0 DataOneOf(");
    for i in 0..200 {
        write!(
            oneof_dt_body,
            "\"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> "
        )
        .unwrap();
    }
    oneof_dt_body.push_str("))");
    let oneof_dt_axioms = ontology(&oneof_dt_body);
    assert_eq!(oneof_dt_axioms.len(), 1);
    let oneof_dt_rows: Vec<&K> = oneof_dt_axioms.iter().map(|a| &a.kind).collect();
    let oneof_cancel = Arc::new(AtomicUsize::new(0));
    let oc_cl = Arc::clone(&oneof_cancel);
    let oneof_limits = Limits {
        cancelled: Some(Arc::new(move || oc_cl.fetch_add(1, Ordering::Relaxed) >= 4)),
        ..Limits::default()
    };
    let oneof_s = Scratch {
        meter: &dt_m,
        limits: &oneof_limits,
        work: Cell::new(0),
    };
    let oneof_res = unused_datatype_definitions(&oneof_dt_rows, &oneof_s);
    assert!(
        matches!(oneof_res, Err(Error::Cancelled)),
        "expected cancellation inside range_well_formed for large DataOneOf, got {oneof_res:?}"
    );
    assert_eq!(dt_m.live(), 0);
}

#[test]
fn split_range_labels_do_not_force_a_second_disjoint_alternative() {
    // The incoming edge types each of the two different witnesses with an
    // unrelated class and its ancestor. Neither may impose a union choice.
    for union in [
        "DisjointUnion(:U :A :B)",
        "EquivalentClasses(:U ObjectUnionOf(:A :B)) DisjointClasses(:A :B)",
    ] {
        let body = format!(
            "{union}
             ObjectPropertyRange(:r :R) SubClassOf(:R :Super)
             SubClassOf(:X ObjectSomeValuesFrom(:r :A))
             SubClassOf(:X ObjectSomeValuesFrom(:r :B))
             SubClassOf(:X ObjectExactCardinality(2 :s :F))
             SubClassOf(:Bad :A) SubClassOf(:Bad :B)
             SubClassOf(:Y :U) SubClassOf(:Y :R)"
        );
        let out = settled_as_whole_dl(&body);
        assert!(out.stats.bounds_split > 0);
        assert_eq!(out.stats.bounds_guarded, 0);
        assert_eq!(out.stats.bounds_settled, 0);
        assert_eq!(out.stats.bounds_tableau, 0);
        assert!(out.taxonomy.is_subclass(&class("Bad"), &Class::nothing()));
        assert!(!out.taxonomy.is_subclass(&class("X"), &Class::nothing()));
        for d in ["A", "B"] {
            assert!(!out.taxonomy.is_subclass(&class("Y"), &class(d)));
        }
    }
}

#[test]
fn leaf_split_compares_top_for_every_individual() {
    let input = ontology("Declaration(Class(:A))");
    let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let low = classify(&refs, &limits).0.taxonomy;
    let rows = closure(&low, false, &s).unwrap().unwrap();
    let tax = classify(&refs, &limits).0.taxonomy;
    let high = closure(&tax, false, &s).unwrap().unwrap();
    let top = (1u64 << 32) | u64::from(high.top);

    let mut up = Upper {
        tax,
        rows: high,
        types: vec![top],
        probed: true,
        own: true,
        direct: Box::default(),
        bytes: 0,
    };
    let mut cap = Cap::new(low.nodes().len(), &s).unwrap();
    assert!(cap.fold(&up, &low, &rows, &[], &s).unwrap());
    assert!(cap.apart());
    assert_eq!(cap.extra_types.as_deref().unwrap(), &[top]);
    let mut cap = Cap::new(low.nodes().len(), &s).unwrap();
    assert!(cap.fold(&up, &low, &rows, &[top], &s).unwrap());
    assert!(!cap.apart());
    up.types.clear();
    assert!(!cap.fold(&up, &low, &rows, &[top], &s).unwrap());
    assert!(cap.broken);
}

#[test]
fn domain_disjunction_uses_a_disjoint_existential_predecessor() {
    let d = "ObjectPropertyDomain(:p ObjectUnionOf(:A :B))";
    let conflict = "DisjointClasses(ObjectSomeValuesFrom(:q :A) ObjectSomeValuesFrom(:g :E))";
    let base = "SubClassOf(:X ObjectSomeValuesFrom(:p :Y))
                SubClassOf(:X ObjectSomeValuesFrom(ObjectInverseOf(:q) :Z))
                SubClassOf(:Z ObjectSomeValuesFrom(:g :E))
                SubClassOf(:W ObjectSomeValuesFrom(:p :Y))
                SubClassOf(:V ObjectSomeValuesFrom(ObjectInverseOf(:q) :Z))
                SubClassOf(:T ObjectSomeValuesFrom(:p :Y))
                SubClassOf(:T ObjectSomeValuesFrom(:q :Z))
                SubClassOf(:Pair ObjectExactCardinality(2 :r :F))";
    let out = settled_as_whole_dl(&format!("{d} {conflict} {base}"));
    assert!(out.taxonomy.is_subclass(&class("X"), &class("B")));
    for k in ["V", "W", "T"] {
        assert!(!out.taxonomy.is_subclass(&class(k), &class("B")));
    }
    assert_eq!(out.stats.bounds_tableau, 0);
    assert_eq!(out.stats.bounds_settled, 0);
    let no_conflict = settled_as_whole_dl(&format!("{d} {base}"));
    assert!(!no_conflict.taxonomy.is_subclass(&class("X"), &class("B")));
}

#[test]
fn domain_lemma_is_horn_and_preserves_the_predecessor_direction() {
    let conflict = ontology(
        "DisjointClasses(ObjectSomeValuesFrom(:q :A) ObjectSomeValuesFrom(:g :E))
                             Declaration(Class(:B))",
    );
    let base: Vec<_> = conflict.iter().map(|a| &a.kind).collect();
    let domains = kinds("ObjectPropertyDomain(:p ObjectUnionOf(:A :B))");
    let triggers: Vec<_> = domains.iter().collect();
    let expected = kinds(
        "SubClassOf(ObjectIntersectionOf(ObjectSomeValuesFrom(:p owl:Thing)
         ObjectSomeValuesFrom(ObjectInverseOf(:q) ObjectSomeValuesFrom(:g :E))) :B)",
    );
    let limits = Limits::default();
    let tax = classify(&base, &limits).0.taxonomy;
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let rows = closure(&tax, false, &s).unwrap().unwrap();
    let clauses = guarded::clauses(&triggers, guarded::Deep::Nested, &s)
        .unwrap()
        .unwrap();
    let common = Common {
        tax: &tax,
        rows: &rows,
        names: &[],
        types: &[],
        s: &s,
        stopped: RefCell::new(None),
    };
    let got = guarded::lemmas(&clauses, &base, &triggers, &common, 0, &s)
        .unwrap()
        .unwrap();
    assert!(expected.iter().all(|k| got.as_slice().contains(k)));
}

#[test]
fn split_disjoint_cover_and_conflict_domain_close_without_settlement() {
    let body = "DisjointUnion(:U :L :R)
                ObjectPropertyRange(:s :Tag) SubClassOf(:Tag :TagParent)
                ObjectPropertyDomain(:p ObjectUnionOf(:A :B))
                DisjointClasses(ObjectSomeValuesFrom(:q :A) ObjectSomeValuesFrom(:g :E))
                SubClassOf(:X ObjectSomeValuesFrom(:s :L))
                SubClassOf(:X ObjectSomeValuesFrom(:s :R))
                SubClassOf(:X ObjectSomeValuesFrom(:p :Y))
                SubClassOf(:X ObjectSomeValuesFrom(ObjectInverseOf(:q) :Z))
                SubClassOf(:Z ObjectSomeValuesFrom(:g :E))
                SubClassOf(:X ObjectExactCardinality(2 :t :F))
                SubClassOf(:W ObjectSomeValuesFrom(:p :Y))
                SubClassOf(:Bad :L) SubClassOf(:Bad :R)";
    let out = settled_as_whole_dl(body);
    assert!(out.taxonomy.is_subclass(&class("X"), &class("B")));
    assert!(!out.taxonomy.is_subclass(&class("X"), &Class::nothing()));
    assert!(!out.taxonomy.is_subclass(&class("W"), &class("B")));
    assert!(out.taxonomy.is_subclass(&class("Bad"), &Class::nothing()));
    assert!((1..=4).contains(&out.stats.bounds_split));
    assert_eq!(out.stats.bounds_guarded, 0);
    assert_eq!(out.stats.bounds_tableau, 0);
    assert_eq!(out.stats.bounds_settled, 0);
}

const PAIRED_INDIVIDUAL: &str = "DisjointUnion(:U :L :R)
                ObjectPropertyDomain(:p ObjectUnionOf(:A :B))
                DisjointClasses(ObjectSomeValuesFrom(:q :A) ObjectSomeValuesFrom(:g :E))
                ObjectPropertyAssertion(:p :i :j)
                SubClassOf(:Pair ObjectExactCardinality(2 :s :F))
                ClassAssertion(:Pair :holder)";

// The fifth order is the bare global default used by later rotations. Keep
// these observations per test thread so parallel comparisons stay independent.
#[derive(Clone, Copy, Debug)]
pub(super) struct BareOrder {
    pub(super) pick: usize,
    pub(super) variant: usize,
    pub(super) folded: bool,
    pub(super) folds: usize,
    pub(super) unsat: usize,
    pub(super) baseline: usize,
}

thread_local! {
    pub(super) static BARE_ORDER: Cell<Option<BareOrder>> = const { Cell::new(None) };
}

#[test]
fn leaf_split_recovers_an_individual_choice_masked_in_both_orders() {
    // Neither domain alternative follows for either individual. The fourth
    // order can stall when both masks have a property to rotate at roots.
    for extra in [
        "",
        "ObjectPropertyDomain(:p2 ObjectUnionOf(:C :D)) ObjectPropertyAssertion(:p2 :m :n)",
    ] {
        let body = format!("{PAIRED_INDIVIDUAL} {extra}");
        let out = settled_as_whole_dl(&body);
        assert!(out.stats.bounds_split > 0);
        assert_eq!(out.stats.bounds_guarded, 0);
        assert_eq!(out.stats.bounds_settled, 0);
        assert_eq!(out.stats.bounds_tableau, 0);
        let input = ontology(&body);
        let rows: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let (_, sat) = classify(&rows, &tight());
        let types = sat.realization().unwrap().types;
        for (name, alternatives) in [("i", ["A", "B"]), ("m", ["C", "D"])] {
            if name == "m" && extra.is_empty() {
                continue;
            }
            let iri = format!("urn:bounds:{name}");
            let (_, cs) = types.iter().find(|(n, _)| n.as_str() == iri).unwrap();
            assert!(alternatives.iter().all(|d| !cs.contains(&class(d))));
        }
    }
}

#[test]
fn leaf_split_uses_the_unmasked_fold_as_its_baseline() {
    for (extra, first) in [
        (
            "SubClassOf(:B ObjectSomeValuesFrom(:t :K)) DisjointClasses(:K :NK)
          ClassAssertion(ObjectAllValuesFrom(:t :NK) :i)",
            true,
        ),
        (
            "SubClassOf(:A ObjectSomeValuesFrom(:t :K)) DisjointClasses(:K :NK)
          SubClassOf(:X ObjectAllValuesFrom(:t :NK))
          SubClassOf(:X ObjectSomeValuesFrom(:p :Y))",
            false,
        ),
    ] {
        BARE_ORDER.set(None);
        let out = settled_as_whole_dl(&format!("{PAIRED_INDIVIDUAL} {extra}"));
        let bare = BARE_ORDER
            .take()
            .expect("the masked passes left an open row");
        assert!(bare.folded, "{bare:?}");
        assert_eq!(bare.pick, bare.variant);
        assert_eq!(bare.folds == 1, first, "{bare:?}");
        assert_eq!(bare.baseline, bare.unsat, "{bare:?}");
        assert!(out.stats.bounds_split >= bare.folds);
    }
}

#[test]
fn leaf_split_protects_named_slot_ranges_before_union_reachability() {
    for range in [
        "ObjectPropertyRange(:r :Tag)",
        "SubObjectPropertyOf(:r :sup) ObjectPropertyRange(:sup :Tag)",
        "SubObjectPropertyOf(:r :sup) EquivalentObjectProperties(:sup :peer)
         ObjectPropertyRange(:peer :Tag)",
    ] {
        for inverse in ["", "InverseFunctionalObjectProperty(:other)"] {
            let out = settled_as_whole_dl(&format!(
                "DisjointUnion(:U :A :B) {range} {inverse}
                 SubClassOf(:Tag ObjectUnionOf(:P :Q))
                 SubClassOf(:X ObjectExactCardinality(2 :r :F))"
            ));
            assert!(!out.taxonomy.is_subclass(&class("X"), &Class::nothing()));
            assert!(out.stats.bounds_split > 0);
            assert_eq!(out.stats.bounds_settled, 0);
            assert_eq!(out.stats.bounds_tableau, 0);
        }
    }
}

#[test]
fn leaf_split_marks_created_witnesses_with_a_withheld_range() {
    let out = settled_as_whole_dl(
        "DisjointUnion(:U :A :B) InverseFunctionalObjectProperty(:other)
         ObjectPropertyRange(:r :Tag) SubClassOf(:Tag :F)
         SubClassOf(:X ObjectExactCardinality(2 :r :F))
         SubClassOf(:Z ObjectMaxCardinality(2 :r :F))
         SubClassOf(:Z ObjectSomeValuesFrom(:r ObjectIntersectionOf(:Tag ObjectSomeValuesFrom(:u :G1))))
         SubClassOf(:Z ObjectSomeValuesFrom(:r ObjectIntersectionOf(:Tag ObjectSomeValuesFrom(:u :G2))))
         SubClassOf(:Z ObjectSomeValuesFrom(:r ObjectIntersectionOf(:Tag ObjectSomeValuesFrom(:u :G3))))
         DisjointClasses(ObjectSomeValuesFrom(:u :G1) ObjectSomeValuesFrom(:u :G2) ObjectSomeValuesFrom(:u :G3))"
    );
    assert!(out.taxonomy.is_subclass(&class("Z"), &Class::nothing()));
    assert!(!out.taxonomy.is_subclass(&class("X"), &Class::nothing()));
}

#[test]
fn leaf_split_needs_the_unmasked_order_for_a_witness() {
    let out = settled_as_whole_dl(
        "DisjointUnion(:U :L :R)
         ObjectPropertyDomain(:p ObjectUnionOf(:A :B))
         ObjectPropertyDomain(:unused ObjectUnionOf(:C :D))
         DisjointClasses(ObjectSomeValuesFrom(:q :A) ObjectSomeValuesFrom(:g :E))
         SubClassOf(:T ObjectSomeValuesFrom(:p :H))
         SubClassOf(:X ObjectSomeValuesFrom(:r :T))
         SubClassOf(ObjectSomeValuesFrom(:r :B) :Z)
         SubClassOf(:Pair ObjectExactCardinality(2 :s :F))",
    );
    assert!(!out.taxonomy.is_subclass(&class("X"), &class("Z")));
    assert!(out.stats.bounds_split > 0);
    assert_eq!(out.stats.bounds_guarded, 0);
    assert_eq!(out.stats.bounds_settled, 0);
    assert_eq!(out.stats.bounds_tableau, 0);
}

#[test]
fn leaf_split_unrelated_cover_keeps_a_shared_functional_successor() {
    for cover in ["", "DisjointUnion(:U :L :R)"] {
        let out = settled_as_whole_dl(&format!(
            "{cover} FunctionalObjectProperty(:r)
             SubClassOf(:A :F) SubClassOf(:B :F)
             SubClassOf(:X ObjectMaxCardinality(2 :r :F))
             SubClassOf(:X ObjectSomeValuesFrom(:r :A))
             SubClassOf(:X ObjectSomeValuesFrom(:r :B))
             SubClassOf(:Pair ObjectExactCardinality(2 :s :G))"
        ));
        assert!(!out.taxonomy.is_subclass(&class("X"), &Class::nothing()));
        assert!(out.stats.bounds_split > 0);
        assert_eq!(out.stats.bounds_settled, 0, "{cover}");
        assert_eq!(out.stats.bounds_tableau, 0, "{cover}");
    }
}

#[test]
fn leaf_split_keeps_distinct_fillers_of_the_counted_role() {
    for cover in [
        "DisjointUnion(:U :L :R)",
        "EquivalentClasses(:U ObjectUnionOf(:L :R)) DisjointClasses(:L :R)",
    ] {
        for range in ["", "ObjectPropertyRange(:r :Tag)"] {
            let out = settled_as_whole_dl(&format!(
                "{cover} {range}
                 SubClassOf(:X ObjectMaxCardinality(2 :r :U))
                 SubClassOf(:X ObjectSomeValuesFrom(:r :L))
                 SubClassOf(:X ObjectSomeValuesFrom(:r :R))"
            ));
            assert!(!out.taxonomy.is_subclass(&class("X"), &Class::nothing()));
            assert!(out.stats.bounds_split > 0);
            assert_eq!(out.stats.bounds_settled, 0);
            assert_eq!(out.stats.bounds_tableau, 0);
        }
    }
}

#[test]
fn leaf_split_later_witness_does_not_inherit_made_from_a_range() {
    let out = settled_as_whole_dl(
        "DisjointUnion(:U :A :B) ObjectPropertyRange(:r :Tag)
         SubClassOf(:Tag :Parent) SubClassOf(:X ObjectExactCardinality(2 :r :F))
         InverseFunctionalObjectProperty(:other)",
    );
    assert!(!out.taxonomy.is_subclass(&class("X"), &Class::nothing()));
    assert!(out.stats.bounds_split > 0);
    assert_eq!(out.stats.bounds_settled, 0);
    assert_eq!(out.stats.bounds_tableau, 0);
}

#[test]
fn leaf_inverse_slot_range_keeps_the_second_witness_satisfiable() {
    for inclusion in [
        "SubObjectPropertyOf(ObjectInverseOf(:r) ObjectInverseOf(:s))",
        "SubObjectPropertyOf(:r :s)",
    ] {
        let out = settled_as_whole_dl(&format!(
            "DisjointUnion(:U :L :R) {inclusion}
             ObjectPropertyRange(ObjectInverseOf(:s) :Tag)
             SubClassOf(:X ObjectExactCardinality(2 ObjectInverseOf(:r) :F))"
        ));
        assert!(!out.taxonomy.is_subclass(&class("X"), &Class::nothing()));
        assert!(out.stats.bounds_split > 0);
        assert_eq!(out.stats.bounds_settled, 0, "{inclusion}");
        assert_eq!(out.stats.bounds_tableau, 0, "{inclusion}");
    }
}

#[test]
fn ordered_ancestor_chains_share_prefixes_without_extending_the_parent() {
    let input = ontology(
        "SubClassOf(:B :A) SubClassOf(:C :B) SubClassOf(:D :C)
         SubClassOf(:E :D) SubClassOf(:F :D)",
    );
    let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
    let tax = classify(&refs, &Limits::default()).0.taxonomy;
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let rows = closure(&tax, false, &s).unwrap().unwrap();
    let [a, b, c, d, e, f] =
        ["A", "B", "C", "D", "E", "F"].map(|name| tax.node_of(&class(name)).unwrap() as u32);
    let chain = [rows.top, a, b, c, d];
    assert_eq!(rows.above.ids, chain);
    for (i, node) in [a, b, c, d, e, f].into_iter().enumerate() {
        assert_eq!(&rows.above[node as usize], &chain[..(i + 1).min(5)]);
    }
    assert_eq!(meter.mark(), closure_bytes(&rows));
}

#[test]
fn leaf_range_ancestors_poll_inside_a_wide_row() {
    use std::fmt::Write;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let mut body =
        String::from("Declaration(Class(:U)) Declaration(Class(:A)) Declaration(Class(:B)) ");
    for i in 0..8 * RANGE_POLL_STEP {
        write!(body, "SubClassOf(:Tag :P{i}) ").unwrap();
    }
    let input = ontology(&body);
    let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
    let tax = classify(&refs, &Limits::default()).0.taxonomy;
    let meter = Meter::new(None);
    let setup = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let rows = closure(&tax, false, &setup).unwrap().unwrap();
    let triggers =
        kinds("SubClassOf(:U ObjectUnionOf(:A :B)) SubClassOf(:X ObjectExactCardinality(2 :q :F))");
    let triggers: Vec<_> = triggers.iter().collect();
    let heads = split::heads(&triggers, true, true, &setup)
        .unwrap()
        .unwrap();
    let slots = split::slots(&triggers, &setup).unwrap().unwrap();
    let range = kinds("ObjectPropertyRange(:p :Tag)");
    let range: Vec<_> = range.iter().collect();
    let run = |held: &[&K], stop: usize| {
        let n = Arc::new(AtomicUsize::new(0));
        let calls = n.clone();
        let limits = Limits {
            cancelled: Some(Arc::new(move || {
                calls.fetch_add(1, Ordering::Relaxed) >= stop
            })),
            ..Limits::default()
        };
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let result = split::plain(
            &slots,
            &heads,
            held,
            held.len(),
            &triggers,
            &tax,
            &rows,
            &[],
            &[],
            &s,
        );
        (
            result.map(|x| x.is_some()),
            s.work.get(),
            n.load(Ordering::Relaxed),
        )
    };
    // The control includes the children scan and its polls. Stop two polls
    // later, before the range can finish, even when the next step sorts it.
    let (control, before, polls) = run(&[], usize::MAX);
    assert!(control.unwrap());
    let (cancelled, work, _) = run(&range, polls + 1);
    assert!(matches!(cancelled, Err(Error::Cancelled)));
    assert!(work < before + 4 * RANGE_POLL_STEP, "{before} {work}");
}

#[test]
fn dl15687c_large_expression_over_4096_nodes_completes_bounds() {
    use std::fmt::Write as _;

    // Build a valid class expression exceeding the old 4,096-node EXPR_NODES cap (~5,000 AST
    // nodes via nested intersections + existentials) alongside an exact-cardinality class so
    // bounds rewriting, split bounds, and tableau settlement must all accept it cleanly.
    let mut body = String::from(
        "Declaration(ObjectProperty(:hasPart))
         Declaration(ObjectProperty(:rel))
         Declaration(Class(:Big))
         Declaration(Class(:Atom))
         Declaration(Class(:CardClass))
         Declaration(Class(:Tag))
         SubClassOf(:CardClass ObjectExactCardinality(100 :hasPart :Atom))
         SubClassOf(:Big ObjectIntersectionOf(:Tag ",
    );
    for i in 0..2500 {
        write!(body, "ObjectSomeValuesFrom(:rel :P{i}) ").unwrap();
    }
    body.push_str("))");

    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        dl_work: Some(1),
        bounds: true,
        ..Limits::default()
    };
    let (out, _) = classify(&rows, &limits);
    assert!(
        out.complete,
        "large-expression ontology must reach complete=true"
    );
    assert!(out.consistent);
    assert!(out.taxonomy.is_subclass(&class("Big"), &class("Tag")));
    assert!(
        !out.taxonomy
            .is_subclass(&class("CardClass"), &Class::nothing())
    );
}

#[test]
fn dl15687c_mixed_forward_has_value_and_unconstrained_counted_fast_path() {
    use std::fmt::Write as _;

    // Mixed-component ontology matching `ore_ont_15687.ofn` structure:
    // - pure-forward high-cardinality role `:hasPart` (up to n = 1000)
    // - pure-forward `ObjectHasValue` role `:unit` targeting constant `:unity`
    // - disjoint transitive role `:t` and inverse pair `:invA` / `:invB`
    // - node `:ManySome` with 14 independent `ObjectSomeValuesFrom(:hasPart, :Q_i)` and ZERO
    //   `Most` constraints (exercises the deterministic unconstrained fast path + observers)
    // - node `:ObsClash` where a global `SourceObserver` (`∃:hasPart.:BadFill ⊑ :Forbidden`)
    //   is contradicted by `¬:Forbidden`
    // - node `:FuncClash` where `:subFunc ⊑ :funcP` (functional) and `≥2 :subFunc.:A` clashes
    // - node `:LateMost` where a disjunction introduces `≤1 :hasPart.:A` alongside `≥2 :hasPart.:A`
    let mut body = String::from(
        "Declaration(ObjectProperty(:hasPart))
         Declaration(ObjectProperty(:unit))
         Declaration(ObjectProperty(:t))
         Declaration(ObjectProperty(:invA))
         Declaration(ObjectProperty(:invB))
         Declaration(ObjectProperty(:funcP))
         Declaration(ObjectProperty(:subFunc))
         TransitiveObjectProperty(:t)
         InverseObjectProperties(:invA :invB)
         FunctionalObjectProperty(:funcP)
         SubObjectPropertyOf(:subFunc :funcP)
         Declaration(NamedIndividual(:unity))
         ClassAssertion(:UnitConst :unity)
         SubClassOf(:BigCard ObjectIntersectionOf(
             ObjectExactCardinality(1000 :hasPart :Atom)
             ObjectHasValue(:unit :unity)
             ObjectSomeValuesFrom(:t :TNode)
             ObjectSomeValuesFrom(:invA :INode)
         ))
         SubClassOf(:CardClash ObjectIntersectionOf(
             ObjectMinCardinality(1000 :hasPart :Atom)
             ObjectMaxCardinality(500 :hasPart :Atom)
             ObjectHasValue(:unit :unity)
         ))
         SubClassOf(ObjectSomeValuesFrom(:hasPart :BadFill) :Forbidden)
         DisjointClasses(:Forbidden :Allowed)
         SubClassOf(:ObsClash ObjectIntersectionOf(
             :Allowed
             ObjectMinCardinality(1000 :hasPart :BadFill)
         ))
         SubClassOf(:FuncClash ObjectIntersectionOf(
             ObjectMinCardinality(2 :subFunc :Atom)
             ObjectMinCardinality(1000 :hasPart :Atom)
         ))
         SubClassOf(:LateMost ObjectIntersectionOf(
             ObjectMinCardinality(2 :hasPart :Atom)
             ObjectUnionOf(
                 ObjectMaxCardinality(1 :hasPart :Atom)
                 :Fallback
             )
         ))
         SubClassOf(:ManySome ObjectIntersectionOf(
             ObjectMinCardinality(1000 :hasPart :Atom)
             ObjectHasValue(:unit :unity) ",
    );
    for i in 0..14 {
        write!(body, "ObjectSomeValuesFrom(:hasPart :Q{i}) ").unwrap();
    }
    body.push_str("))");

    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        dl_work: Some(1),
        bounds: true,
        ..Limits::default()
    };
    let (out, _) = classify(&rows, &limits);
    assert!(
        out.complete,
        "mixed forward hasValue ontology must complete"
    );
    assert!(out.consistent);
    assert!(
        !out.taxonomy
            .is_subclass(&class("BigCard"), &Class::nothing()),
        "BigCard must be satisfiable"
    );
    assert!(
        !out.taxonomy
            .is_subclass(&class("ManySome"), &Class::nothing()),
        "ManySome with 14 unconstrained existentials must be satisfiable"
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("CardClash"), &Class::nothing()),
        "CardClash (min 1000 > max 500) must be unsatisfiable"
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("ObsClash"), &Class::nothing()),
        "ObsClash contradicted observer must be unsatisfiable"
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("FuncClash"), &Class::nothing()),
        "FuncClash (subproperty of functional with min 2) must be unsatisfiable"
    );
    assert!(
        out.taxonomy
            .is_subclass(&class("LateMost"), &class("Fallback")),
        "LateMost must refute the ≤1 branch and entail :Fallback"
    );
}

#[test]
fn dl15687c_prune_disconnected_abox_soundness_and_cancellation() {
    use std::fmt::Write as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    // 1. Positive pruning: 40 disconnected constant assertions with nominal-free TBox closure
    //    are pruned, while the TBox-referenced `:unity` assertion is retained.
    let mut pos_body = String::from(
        "Declaration(ObjectProperty(:unit))
         SubClassOf(:A ObjectHasValue(:unit :unity))
         SubClassOf(:Const :BaseConst)
         ClassAssertion(:UnitClass :unity)",
    );
    for i in 0..40 {
        write!(pos_body, " ClassAssertion(:Const :c{i})").unwrap();
    }
    let pos_axioms = ontology(&pos_body);
    let pos_rows: Vec<&K> = pos_axioms.iter().map(|a| &a.kind).collect();
    let pruned = prune_disconnected_abox(&pos_rows, &s)
        .unwrap()
        .expect("should prune 40 disconnected constant assertions");
    assert_eq!(pruned.len(), pos_rows.len() - 40);
    assert!(
        pruned
            .iter()
            .any(|ax| matches!(ax, K::ClassAssertion(_, _))),
        "must retain ClassAssertion for TBox-mentioned individual :unity"
    );

    // 2. Negative: disconnected individual whose class entails `ObjectHasValue` on `:unity`
    //    must NOT be pruned (it can force new types onto `:unity` via `ObjectAllValuesFrom`).
    let reach_body = "Declaration(ObjectProperty(:unit))
        SubClassOf(:A ObjectHasValue(:unit :unity))
        SubClassOf(:Trigger ObjectIntersectionOf(
            ObjectHasValue(:unit :unity)
            ObjectAllValuesFrom(:unit :Forced)
        ))
        ClassAssertion(:Trigger :other)";
    let reach_axioms = ontology(reach_body);
    let reach_rows: Vec<&K> = reach_axioms.iter().map(|a| &a.kind).collect();
    assert!(
        prune_disconnected_abox(&reach_rows, &s).unwrap().is_none(),
        "must not prune disconnected ABox whose class closure reaches ObjectHasValue"
    );

    // 3. Negative: `ObjectOneOf` anywhere in the module disables pruning.
    let oneof_body = "SubClassOf(:A ObjectOneOf(:unity))
        ClassAssertion(:Const :c0)";
    let oneof_axioms = ontology(oneof_body);
    let oneof_rows: Vec<&K> = oneof_axioms.iter().map(|a| &a.kind).collect();
    assert!(
        prune_disconnected_abox(&oneof_rows, &s).unwrap().is_none(),
        "must not prune when ObjectOneOf is present"
    );

    // 4. Connected component: `SameIndividual` linking `:c0` to `:unity` retains `:c0`.
    let conn_body = "Declaration(ObjectProperty(:unit))
        SubClassOf(:A ObjectHasValue(:unit :unity))
        SameIndividual(:unity :c0)
        ClassAssertion(:Const :c0)
        ClassAssertion(:Const :c1)";
    let conn_axioms = ontology(conn_body);
    let conn_rows: Vec<&K> = conn_axioms.iter().map(|a| &a.kind).collect();
    let conn_pruned = prune_disconnected_abox(&conn_rows, &s)
        .unwrap()
        .expect("should prune only unconnected :c1");
    assert_eq!(conn_pruned.len(), conn_rows.len() - 1);

    // 5. Cancellation polling inside `prune_disconnected_abox`.
    let polls = Arc::new(AtomicUsize::new(0));
    let polls_cl = Arc::clone(&polls);
    let cancel_limits = Limits {
        cancelled: Some(Arc::new(move || {
            polls_cl.fetch_add(1, Ordering::Relaxed) >= 2
        })),
        ..Limits::default()
    };
    let cancel_s = Scratch {
        limits: &cancel_limits,
        ..s
    };
    let cancel_res = prune_disconnected_abox(&pos_rows, &cancel_s);
    assert!(
        matches!(cancel_res, Err(Error::Cancelled)),
        "expected Err(Error::Cancelled) from prune_disconnected_abox"
    );
}

#[test]
fn dl15687c_batched_settlement_respects_memory_budget_and_cancellation() {
    use std::fmt::Write as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut body = String::from(
        "Declaration(ObjectProperty(:hasPart))
         Declaration(ObjectProperty(:unit))
         Declaration(NamedIndividual(:unity))
         ClassAssertion(:UnitConst :unity)
         SubClassOf(:Base ObjectIntersectionOf(
             ObjectExactCardinality(500 :hasPart :Atom)
             ObjectHasValue(:unit :unity)
         ))",
    );
    for i in 0..24 {
        write!(
            body,
            " SubClassOf(:C{i} ObjectIntersectionOf(:Base ObjectSomeValuesFrom(:hasPart :F{i})))"
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();

    // Tight memory budget must refuse cleanly without panicking.
    let mem_limits = Limits {
        dl_work: Some(1),
        bounds: true,
        max_memory: Some(16 * 1024),
        ..Limits::default()
    };
    let mut s_mem = Saturation::new();
    let mem_res = s_mem.classify(&rows, None, &mem_limits);
    assert!(
        matches!(mem_res, Err(Error::Memory { .. }))
            || mem_res
                .as_ref()
                .is_ok_and(|out| out.stats.peak_memory <= mem_limits.max_memory.unwrap()),
        "tight memory cap must return Err(Memory) or bounded Ok, got {mem_res:?}"
    );

    // Pre-cancelled limits must return Err(Error::Cancelled).
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cl = Arc::clone(&hits);
    let cancel_limits = Limits {
        dl_work: Some(1),
        bounds: true,
        cancelled: Some(Arc::new(move || {
            hits_cl.fetch_add(1, Ordering::Relaxed) >= 8
        })),
        ..Limits::default()
    };
    let mut s_can = Saturation::new();
    let can_res = s_can.classify(&rows, None, &cancel_limits);
    assert!(
        matches!(can_res, Err(Error::Cancelled)),
        "expected Err(Error::Cancelled), got {can_res:?}"
    );
}

#[test]
fn dl15687c_nested_has_value_keeps_the_target_type() {
    let axioms = ontology(
        "SubClassOf(:A ObjectHasValue(:p :a))
         SubClassOf(:A ObjectAllValuesFrom(:p ObjectAllValuesFrom(:r ObjectComplementOf(:B))))
         ClassAssertion(ObjectHasValue(:r :b) :a)
         ClassAssertion(:B :b)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    let pruned = prune_disconnected_abox(&rows, &s).unwrap();
    let (out, _) = classify(pruned.as_deref().unwrap_or(&rows), &limits);
    assert!(out.complete && out.consistent);
    assert!(out.taxonomy.is_subclass(&class("A"), &Class::nothing()));
}

#[test]
fn dl15687c_wide_different_individuals_polls_during_connectivity() {
    let names = (0..256).map(|i| format!(" :i{i}")).collect::<String>();
    let axioms = ontology(&format!("DifferentIndividuals({names})"));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    assert!(matches!(
        prune_disconnected_abox(&rows, &s),
        Err(Error::Cancelled)
    ));
    assert_eq!(s.work.get(), 32);
    assert_eq!(meter.live(), 0);
}

#[test]
fn dl15687c_pruning_charges_scratch_and_retains_only_the_output() {
    let axioms = ontology(
        "SubClassOf(:A ObjectHasValue(:p :a))
         ClassAssertion(ObjectIntersectionOf(:D ObjectHasValue(:r :b)) :a)
         ClassAssertion(:B :b)
         DifferentIndividuals(:b :c :d :e)
         ClassAssertion(:E :other)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    let pruned = prune_disconnected_abox(&rows, &s).unwrap().unwrap();
    assert_eq!(pruned.len(), rows.len() - 1);
    assert_eq!(meter.live(), vec_bytes(&pruned.vec));
    assert!(meter.peak() > meter.live());
    drop(pruned);
    assert_eq!(meter.live(), 0);

    let cap = meter.peak() - 1;
    let accept = |n| n <= cap;
    let tight = Meter::new(Some(&accept));
    let s = Scratch { meter: &tight, ..s };
    assert!(matches!(
        prune_disconnected_abox(&rows, &s),
        Err(Error::Memory { .. })
    ));
    assert_eq!(tight.live(), 0);
    assert!(tight.peak() <= cap);
}

#[test]
fn dl15687c_routing_uses_the_explicit_tableau_boundary() {
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    for (kind, n, expected) in [
        ("Min", 9, false),
        ("Min", 32, false),
        ("Min", 33, true),
        ("Max", 31, false),
        ("Max", 32, true),
        ("Exact", 31, false),
        ("Exact", 32, true),
    ] {
        let axioms = ontology(&format!(
            "SubClassOf(:A ObjectSomeValuesFrom(:p Object{kind}Cardinality({n} :r :B)))"
        ));
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        assert_eq!(
            has_large_object_cardinality(&rows, &s).unwrap(),
            expected,
            "{kind} {n}"
        );
    }
    let names = (0..128).map(|i| format!(" :C{i}")).collect::<String>();
    let axioms = ontology(&format!("SubClassOf(:A ObjectIntersectionOf({names}))"));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    let s = Scratch {
        limits: &limits,
        meter: &meter,
        work: Cell::new(0),
    };
    assert!(matches!(
        has_large_object_cardinality(&rows, &s),
        Err(ScanStop::Caller(Error::Cancelled))
    ));
    assert_eq!(s.work.get(), 32);
    assert_eq!(meter.live(), 0);
}

#[test]
fn pruning_declines_when_the_fixed_point_exhausts_row_work() {
    let axioms = ontology("SubClassOf(:B :C) SubClassOf(:A :B) ClassAssertion(:A :p)");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let pruned = prune_disconnected_abox(&rows, &s).unwrap().unwrap();
    assert_eq!(pruned.len(), 2);
    drop(pruned);
    // Leave enough work for the initial scan, but not the final fixed-point pass.
    s.work.set(ROW_WORK - (s.work.get() - rows.len() - 1));
    assert!(prune_disconnected_abox(&rows, &s).unwrap().is_none());
    assert_eq!(s.work.get(), ROW_WORK + 1);
    assert_eq!(meter.live(), 0);
}

#[test]
fn transitive_union_requires_both_directions_for_each_disjunct() {
    let body = [
        "TransitiveObjectProperty(:r)",
        "SubObjectPropertyOf(:s :r)",
        "SubClassOf(:A ObjectSomeValuesFrom(:s :A))",
        "SubClassOf(:B ObjectSomeValuesFrom(:r :B))",
        "EquivalentClasses(:A ObjectSomeValuesFrom(:r :P))",
        "EquivalentClasses(:B ObjectSomeValuesFrom(:r :Q))",
        "EquivalentClasses(:X ObjectSomeValuesFrom(:r ObjectUnionOf(:A :B)))",
    ];
    for omit in 0..body.len() {
        let mut parts = body;
        let rewrite = omit == body.len() - 1;
        if !rewrite {
            parts[omit] = "";
        }
        let axioms = ontology(&parts.join(" "));
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let mut triggers: Vec<_> = rows
            .iter()
            .copied()
            .filter(|k| matches!(k,K::EquivalentClasses(cs) if cs.contains(&C::Class(class("X")))))
            .collect();
        let mut base = Vec::new();
        let meter = Meter::new(None);
        let limits = Limits::default();
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut made = MeteredAxioms::new(&meter);
        assert!(closed_unions(&rows, &mut triggers, &mut base, &mut made, &s).unwrap());
        assert_eq!(base.len(), usize::from(rewrite));
        if rewrite {
            let expected = ontology(
                "EquivalentClasses(:X ObjectUnionOf(:A :B)) SubClassOf(ObjectSomeValuesFrom(:r :X) :X)",
            );
            for ax in &expected {
                assert!(base.contains(&&ax.kind) || triggers.contains(&&ax.kind));
            }
        }
        meter.free(vec_bytes(&base));
        drop(made);
        assert_eq!(meter.mark(), 0);
    }
}

#[test]
fn cyclic_transitive_unions_preserve_the_predecessor_inclusion() {
    let axioms = ontology(
        "
        TransitiveObjectProperty(:has)
        SubObjectPropertyOf(:part :has)
        SubClassOf(:X ObjectSomeValuesFrom(:part :X))
        SubClassOf(:Y ObjectSomeValuesFrom(:part :Y))
        SubClassOf(:B ObjectSomeValuesFrom(:part :B))
        EquivalentClasses(:X ObjectSomeValuesFrom(:has ObjectUnionOf(:Y :B)))
        EquivalentClasses(:Y ObjectSomeValuesFrom(:has ObjectUnionOf(:X :B)))
        EquivalentClasses(:B ObjectSomeValuesFrom(:has :W))
        SubClassOf(:A ObjectSomeValuesFrom(:has :X))",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let answer = classify(&rows, &tight()).0;
    assert!(answer.complete && answer.consistent);
    assert!(answer.taxonomy.is_subclass(&class("A"), &class("Y")));
    assert!(!answer.taxonomy.is_subclass(&class("A"), &class("B")));
    assert_eq!(
        lines(&answer.taxonomy),
        lines(&classify(&rows, &Limits::default()).0.taxonomy)
    );
}

#[test]
fn recursive_union_does_not_infer_identity_or_reflexivity() {
    let axioms = ontology(
        "
        TransitiveObjectProperty(:r)
        SubObjectPropertyOf(:s :r)
        IrreflexiveObjectProperty(:s)
        SubClassOf(:A ObjectSomeValuesFrom(:s :A))
        SubClassOf(:B ObjectSomeValuesFrom(:s :B))
        EquivalentClasses(:A ObjectSomeValuesFrom(:r :P))
        EquivalentClasses(:B ObjectSomeValuesFrom(:r :Q))
        EquivalentClasses(:X ObjectSomeValuesFrom(:r ObjectUnionOf(:A :B)))
        ClassAssertion(:A :a)
        SubClassOf(ObjectHasSelf(:s) :Loop)",
    );
    let rows: Vec<_> = axioms.iter().map(|ax| &ax.kind).collect();
    let reference = classify(&rows, &Limits::default()).0;
    assert!(reference.complete && reference.consistent);
    let answer = classify(&rows, &tight()).0;
    assert!(answer.consistent);
    assert!(!answer.taxonomy.is_subclass(&class("A"), &class("Loop")));
    if answer.complete {
        assert_eq!(lines(&reference.taxonomy), lines(&answer.taxonomy));
    }
}

#[test]
fn union_replays_only_shared_existentials_into_transitive_chains() {
    // A probe for a named superclass does not carry its witness back
    // through the two incoming roles. The restriction itself must survive.
    for (last, shared) in [
        ("SubClassOf(:B ObjectSomeValuesFrom(:r :A))", true),
        ("SubClassOf(:B ObjectSomeValuesFrom(:other :A))", false),
        ("SubClassOf(:B ObjectSomeValuesFrom(:r :B))", false),
        ("", false),
    ] {
        let axioms = ontology(&format!(
            "TransitiveObjectProperty(:r)
             EquivalentClasses(:X ObjectUnionOf(:A :B))
             SubClassOf(:A ObjectSomeValuesFrom(:r :A))
             {last}
             SubClassOf(:S ObjectSomeValuesFrom(:r :X))
             SubClassOf(:Outer ObjectSomeValuesFrom(:q :S))
             SubClassOf(ObjectSomeValuesFrom(:r :A) :T)
             SubClassOf(ObjectSomeValuesFrom(:q :T) :Goal)
             EquivalentClasses(:Z ObjectSomeValuesFrom(:r ObjectUnionOf(:B :A)))"
        ));
        let rows: Vec<_> = axioms.iter().map(|ax| &ax.kind).collect();
        let mut triggers: Vec<_> = rows
            .iter()
            .copied()
            .filter(|k| matches!(k, K::EquivalentClasses(_)))
            .collect();
        let mut base = Vec::new();
        let meter = Meter::new(None);
        let limits = Limits::default();
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut made = MeteredAxioms::new(&meter);
        assert!(closed_unions(&rows, &mut triggers, &mut base, &mut made, &s).unwrap());
        let restriction = ontology("SubClassOf(:X ObjectSomeValuesFrom(:r :A))");
        assert_eq!(base.contains(&&restriction[0].kind), shared);
        meter.free(vec_bytes(&base));
        drop(made);
        assert_eq!(meter.mark(), 0);
        let reference = classify(&rows, &limits).0;
        assert!(reference.complete && reference.consistent);
        assert_eq!(
            reference
                .taxonomy
                .is_subclass(&class("Outer"), &class("Goal")),
            shared
        );
        let bounded = classify(&rows, &tight()).0;
        assert!(bounded.complete && bounded.consistent);
        assert_eq!(lines(&bounded.taxonomy), lines(&reference.taxonomy));
    }
}

#[test]
fn open_rows_charge_and_poll_even_when_every_probe_is_bottom() {
    let axioms = ontology(
        &(0..96)
            .map(|i| format!("Declaration(Class(:X{i})) "))
            .collect::<String>(),
    );
    let refs: Vec<_> = axioms.iter().map(|ax| &ax.kind).collect();
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let limits = Limits {
        cancelled: Some(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let tax = classify(&refs, &limits).0.taxonomy;
    let rows = closure(&tax, false, &s).unwrap().unwrap();
    // A guarded upper without probes leaves every row open. No row has
    // a superclass list to charge, so the row visits themselves must count.
    let mut up = Upper {
        tax: tax.clone(),
        rows: closure(&tax, true, &s).unwrap().unwrap(),
        types: Vec::new(),
        probed: true,
        own: false,
        direct: Box::default(),
        bytes: 0,
    };
    s.work.set(0);
    calls.store(0, Ordering::Relaxed);
    against(&up, &tax, &s).unwrap().unwrap();
    let setup_polls = calls.load(Ordering::Relaxed);
    assert!(setup_polls >= tax.nodes().len() / 32);
    let setup_work = s.work.get();
    assert!(setup_work + 32 < RANGE_POLL_STEP);
    let mut cap = Cap::new(tax.nodes().len(), &s).unwrap();
    s.work.set(ROW_WORK - setup_work);
    assert!(!cap.fold(&up, &tax, &rows, &[], &s).unwrap());
    assert!(cap.broken);
    assert_eq!(s.work.get(), ROW_WORK + 1);

    // Let the probe scan finish, then cancel at the first row poll.
    let polls = AtomicUsize::new(0);
    let cancel = Limits {
        cancelled: Some(Arc::new(move || {
            polls.fetch_add(1, Ordering::Relaxed) >= setup_polls
        })),
        ..Limits::default()
    };
    let stopped = Scratch {
        meter: &meter,
        limits: &cancel,
        work: Cell::new(0),
    };
    let mut cap = Cap::new(tax.nodes().len(), &s).unwrap();
    assert!(matches!(
        cap.fold(&up, &tax, &rows, &[], &stopped),
        Err(Error::Cancelled)
    ));
    assert!(stopped.work.get() > setup_work && stopped.work.get() <= setup_work + 32);

    s.work.set(0);
    let mut cap = Cap::new(tax.nodes().len(), &s).unwrap();
    assert!(cap.fold(&up, &tax, &rows, &[], &s).unwrap());
    assert!(cap.has_open());
    assert_eq!(cap.open_work(), (97, 0, 0, 0));
    up.own = true;
    assert!(cap.fold(&up, &tax, &rows, &[], &s).unwrap());
    assert!(!cap.has_open());
    assert_eq!(cap.open_work(), (0, 0, 0, 0));
}

#[test]
fn batched_class_queries_keep_individual_types_and_nominal_dependencies() {
    use std::fmt::Write;

    for link in ["", "SubClassOf(:Named ObjectOneOf(:i0))"] {
        let mut extra = format!(
            "{link} ClassAssertion(:Tag :i0) SubClassOf(:Named :Item) \
             SubClassOf(:P ObjectSomeValuesFrom(:next :Item))"
        );
        for i in 0..3501 {
            write!(extra, " Declaration(Class(:Padding{i}))").unwrap();
        }
        let axioms = corner(&extra);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let (reference, whole) = classify(
            &rows,
            &Limits {
                bounds: false,
                ..Limits::default()
            },
        );
        let (answer, sat) = classify(
            &rows,
            &Limits {
                bounds: true,
                dl_work: Some(1),
                ..Limits::default()
            },
        );
        assert!(reference.complete && reference.consistent);
        assert!(answer.complete && answer.consistent && answer.stats.bounds_certified);
        assert!(answer.stats.bounds_tableau > 0);
        assert_eq!(lines(&reference.taxonomy), lines(&answer.taxonomy));
        assert_eq!(whole.realization(), sat.realization());
        assert_eq!(
            answer.taxonomy.is_subclass(&class("Named"), &class("Tag")),
            !link.is_empty()
        );
    }
}

#[test]
fn assigned_guards_preserve_independent_universal_definitions() {
    use std::fmt::Write;

    let mut body = String::new();
    for i in 0..64 {
        write!(
            body,
            " EquivalentClasses(:D{i} ObjectAllValuesFrom(:r :F{i}))"
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    assert!(prefers_assigned(&rows, &tight()).unwrap());
    assert!(!prefers_assigned(&rows[1..], &tight()).unwrap());
    let (out, _) = classify(&rows, &tight());
    assert!(out.complete && out.consistent && out.stats.bounds_certified);
    assert!(out.stats.bounds_guarded > 0);
    // Each definition and each filler can hold independently of every other
    // name. A single r-successor can witness every falsified definition.
    assert_eq!(out.taxonomy.nodes().len(), 130);
    for name in (0..64).flat_map(|i| [format!("D{i}"), format!("F{i}")]) {
        let node = out.taxonomy.node_of(&class(&name)).unwrap();
        assert_eq!(out.taxonomy.node(node).parents.len(), 1);
        assert_eq!(
            out.taxonomy.node(node).parents[0],
            out.taxonomy.node_of(&Class::thing()).unwrap()
        );
    }
}

#[test]
fn unavailable_guard_retries_the_ordinary_upper_bounds() {
    use std::fmt::Write;

    // The reserved name precludes fresh guards. The ordinary upper bound is
    // exact here because every defined class is already universal.
    let mut body = String::from("SubClassOf(<urn:sparkles:bounds:p0> :Ordinary)");
    for i in 0..64 {
        write!(
            body,
            " EquivalentClasses(:D{i} ObjectAllValuesFrom(:r :F{i})) SubClassOf(owl:Thing :D{i})"
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    assert!(prefers_assigned(&rows, &tight()).unwrap());
    let (out, _) = classify(&rows, &tight());
    assert!(out.complete && out.consistent && out.stats.bounds_certified);
    assert_eq!(out.stats.bounds_guarded, 0);
    for i in 0..64 {
        assert!(
            out.taxonomy
                .is_subclass(&Class::thing(), &class(&format!("D{i}")))
        );
    }
}

thread_local! {
    pub(super) static EXHAUST_ASSIGNED: Cell<bool> = const { Cell::new(false) };
    pub(super) static TERMINOLOGY_VISITS: Cell<usize> = const { Cell::new(0) };
    pub(super) static SECONDARY_VISITS: Cell<usize> = const { Cell::new(0) };
}

#[test]
fn guard_retry_shares_exhausted_row_work() {
    use std::fmt::Write;

    let mut body = String::new();
    for i in 0..64 {
        write!(
            body,
            " EquivalentClasses(:D{i} ObjectAllValuesFrom(:r :F{i})) SubClassOf(owl:Thing :D{i})"
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    EXHAUST_ASSIGNED.set(true);
    let (answer, _) = bounds_after(&mut sat, &rows, &tight(), true);
    assert!(!EXHAUST_ASSIGNED.get());
    assert!(answer.is_none(), "plain retry received a second row budget");
    assert!(bounds_after(&mut sat, &rows, &tight(), true).0.is_some());
}

fn cancel_terminology_scan(body: &str, visits: &'static std::thread::LocalKey<Cell<usize>>) {
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    visits.set(0);
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(move || visits.get() > 0)),
        ..tight()
    };
    let admitted = std::sync::Arc::new(AtomicUsize::new(0));
    let session = Session {
        limits: &limits,
        admitted: &admitted,
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let result = super::classify(
        &mut Saturation::new(),
        &rows,
        &session,
        0,
        true,
        &mut Effort::default(),
    );
    let visits = visits.replace(0);
    assert!(
        (1..=32).contains(&visits),
        "completed {visits} visits before cancellation"
    );
    assert!(matches!(result, Err(Error::Cancelled)));
}

#[test]
fn terminology_polls_within_one_wide_axiom() {
    let names = (0..96).map(|i| format!(" :i{i}")).collect::<String>();
    cancel_terminology_scan(
        &format!("DifferentIndividuals({names})"),
        &TERMINOLOGY_VISITS,
    );
}

#[test]
fn terminology_polls_across_declarations() {
    let body = (0..96)
        .map(|i| format!(" Declaration(Class(:D{i}))"))
        .collect::<String>();
    cancel_terminology_scan(&body, &TERMINOLOGY_VISITS);
}

#[test]
fn terminology_secondary_polls_inside_top_property_fillers() {
    let classes = (0..96).map(|i| format!(" :C{i}")).collect::<String>();
    cancel_terminology_scan(
        &format!(
            "SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty ObjectIntersectionOf({classes})))"
        ),
        &SECONDARY_VISITS,
    );
}

#[test]
fn terminology_secondary_polls_even_for_named_members_of_mixed_lists() {
    let names = (0..96).map(|i| format!(" :i{i}")).collect::<String>();
    for kind in ["SameIndividual", "DifferentIndividuals"] {
        cancel_terminology_scan(&format!("{kind}(_:anon {names})"), &SECONDARY_VISITS);
    }
}

#[test]
fn terminology_secondary_keeps_the_interval_across_short_lists_and_expressions() {
    let axioms = ontology("SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))");
    let pairs = ontology("SameIndividual(_:anon :i)");
    let polls = std::sync::Arc::new(AtomicUsize::new(0));
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(move || {
            polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0
        })),
        ..tight()
    };
    let mut scan = TerminologyScan {
        limits: &limits,
        steps: 0,
    };
    let result = (0..8).try_for_each(|_| {
        assert!(union_keeps(&axioms[0].kind, &mut scan)?);
        guarded::nameless(&pairs[0].kind, &mut scan, &mut |_| Ok(()))
    });
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(scan.steps, 32);
}

#[test]
fn parallel_waves_recheck_live_memory_and_share_declined_work() {
    let limits = Limits {
        threads: 4,
        max_memory: Some(8192),
        ..Limits::default()
    };
    let admitted = std::sync::Arc::new(AtomicUsize::new(0));
    let session = Session {
        limits: &limits,
        admitted: &admitted,
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let pool = ParallelAdmit::new(&session, 512);
    s.grow(4096).unwrap();
    let spent = Cell::new(0);
    with_work(&spent, 3, |budget| {
        let (results, held) = pool
            .dispatch(4, budget, &s, |i, ws, left| {
                assert!(*left <= 1);
                *left = 0;
                if i == 0 {
                    ws.grow(4096)?;
                }
                if i == 1 {
                    return Ok(None);
                }
                ws.grow(512)?;
                Ok(Some(vec![0u8; 512]))
            })
            .unwrap();
        assert!(matches!(results[0], Err(Error::Memory { .. })));
        assert!(matches!(results[1], Ok(None)));
        assert!(results[2..].iter().all(|r| matches!(r, Ok(Some(_)))));
        assert!(meter.live() >= 4096 + 1024);
        drop((results, held));
        assert_eq!(meter.live(), 4096);
        assert_eq!(*budget, 0);
    });
    with_work(&spent, 3, |retry| assert_eq!(*retry, 0));
    with_work(&spent, 5, |retry| assert_eq!(*retry, 2));
    meter.free(4096);
    assert_eq!(meter.live(), 0);
}

#[test]
fn nested_exact_fillers_are_linear_and_poll_across_both_polarities() {
    let mut expr = "ObjectAllValuesFrom(:r :B)".to_owned();
    for _ in 0..40 {
        expr = format!("ObjectExactCardinality(1 :r {expr})");
    }
    let axioms = ontology(&format!("SubClassOf(:A {expr})"));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let meter = Meter::new(None);
    let limits = Limits::default();
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    assert!(has_many_neg_universals(&rows, 1, &s).unwrap());
    assert!((41..=44).contains(&s.work.get()));
    assert!(!has_many_neg_universals(&rows, 2, &s).unwrap());
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..limits
    };
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    assert!(matches!(
        has_many_neg_universals(&rows, 1, &s),
        Err(ScanStop::Caller(Error::Cancelled))
    ));
    assert_eq!(s.work.get(), 32);
    assert_eq!(meter.live(), 0);
}

#[test]
fn inverse_sweep_keeps_taxonomies_charged_through_consumption() {
    let axioms = ontology("SubClassOf(:A :B)");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    for consistent in [true, false] {
        let (out, sat) = classify(&rows, &Limits::default());
        let bytes = out.taxonomy.estimated_bytes();
        assert!(bytes > 0);
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(0),
        };
        let mut state = Held::new(&meter);
        state.grow(1024, &s).unwrap();
        let mut held = Held::new(&meter);
        held.grow(bytes, &s).unwrap();
        let run = (
            Live { sat, held: state },
            consistent,
            out.taxonomy,
            held,
            out.stats,
            0,
        );
        let result = complement::sweep_taxonomy(run);
        if consistent {
            assert_eq!(meter.live(), bytes);
            assert!(
                result
                    .as_ref()
                    .unwrap()
                    .0
                    .is_subclass(&class("A"), &class("B"))
            );
        } else {
            assert!(result.is_none());
        }
        drop(result);
        assert_eq!(meter.live(), 0);
    }
}

#[test]
fn successful_buckets_poll_and_release_on_cancel() {
    let axioms = ontology("SubClassOf(:A :B)");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &Limits::default());
    let polls = std::sync::Arc::new(AtomicUsize::new(0));
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(move || {
            polls.fetch_add(1, Ordering::Relaxed) == 1
        })),
        ..Limits::default()
    };
    let meter = Meter::new(None);
    assert!(meter.grow(17));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    {
        let mut accepted = Vec::new();
        let buckets = vec![vec![1usize, 2]; 2048];
        let mut source = Held::new(&meter);
        source
            .grow(
                vec_bytes(&buckets) + buckets.iter().map(vec_bytes).sum::<usize>(),
                &s,
            )
            .unwrap();
        let result = complement::absorb_tested_buckets(
            (buckets, source),
            &vec![class("A"); 2048],
            &out.taxonomy,
            (&mut accepted, &mut Held::new(&meter)),
            (&mut Vec::new(), &mut Held::new(&meter)),
            &s,
        );
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(accepted.len(), 32);
    }
    assert_eq!(meter.live(), 17);
}

#[test]
fn early_counts_respect_explicit_work_limits() {
    use std::fmt::Write;
    let mut body = String::new();
    for i in 0..8 {
        writeln!(body, "SubClassOf(:A{i} ObjectExactCardinality(2 :r :F))").unwrap();
    }
    let axioms = ontology(&body);
    let mut rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let padding = K::Declaration(Entity::Class(class("Pad")));
    rows.resize(16_384, &padding);
    let limits = Limits {
        bounds: true,
        threads: 1,
        ..Limits::default()
    };
    work_limits();
    let (direct, _) = classify(&rows, &limits);
    assert!(direct.complete && direct.stats.bounds_certified);
    assert!(work_limits().is_empty());
    let (bounded, _) = classify(
        &rows,
        &Limits {
            threads: 1,
            ..tight()
        },
    );
    assert!(work_limits().contains(&(false, true, 1)));
    assert!(bounded.complete);
    assert_eq!(lines(&direct.taxonomy), lines(&bounded.taxonomy));
}

#[test]
fn streamed_types_intersect_per_individual_and_refuse_missing_lower_pairs() {
    let meter = Meter::new(None);
    let limits = Limits::default();
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let next = 1u64 << 32;
    let map: Vec<Box<[u32]>> = vec![Box::new([1, 3]), Box::new([1, 2]), Box::new([4])];
    let upper = [0, 1, next + 2];
    let lower = [1, next + 4];
    let first = fold_types_stream(&upper, &map, &lower, None, &s)
        .unwrap()
        .unwrap();
    assert_eq!(first, [2, 3]);
    assert_eq!(meter.mark(), vec_bytes(&first));
    let second = fold_types_stream(&[0, next + 2], &map, &lower, Some(&first), &s)
        .unwrap()
        .unwrap();
    assert_eq!(second, [3]);
    let before = meter.mark();
    assert!(
        fold_types_stream(&[0], &map, &lower, Some(&first), &s)
            .unwrap()
            .is_none()
    );
    assert_eq!(meter.mark(), before);
}

#[test]
fn streamed_types_poll_within_a_single_large_row() {
    let meter = Meter::new(None);
    let polls = std::sync::Arc::new(AtomicUsize::new(0));
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(move || {
            polls.fetch_add(1, Ordering::Relaxed) == 1
        })),
        ..Limits::default()
    };
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let map = vec![(0..96).collect::<Vec<u32>>().into_boxed_slice()];
    assert!(matches!(
        fold_types_stream(&[0], &map, &[], None, &s),
        Err(Error::Cancelled)
    ));
    assert_eq!(meter.mark(), 0);
}

#[test]
fn parallel_decline_never_hides_a_caller_stop() {
    let limits = Limits {
        threads: 2,
        ..Limits::default()
    };
    let admitted = std::sync::Arc::new(AtomicUsize::new(0));
    let session = Session {
        limits: &limits,
        admitted: &admitted,
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let pool = ParallelAdmit::new(&session, 0);
    for stopped in 0..2 {
        for stop in [Error::Cancelled, Error::Timeout] {
            let result = pool.dispatch::<()>(2, &mut 100, &s, |i, _, _| {
                if i == stopped {
                    Err(stop.clone())
                } else {
                    Ok(None)
                }
            });
            assert!(matches!(result, Err(e) if e == stop), "worker {stopped}");
            assert_eq!(meter.live(), 0);
        }
    }
}

#[test]
fn fold_sat_rows_admits_probe_storage_before_lookup() {
    let axioms = ontology(&format!("Declaration(Class(:{}))", "A".repeat(16384)));
    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let (out, up) = classify(&refs, &limits);
    let low = &out.taxonomy;
    let meter = Meter::new(Some(&|used| used <= 8192));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let rows = closure(low, false, &s).unwrap().unwrap();
    let mut cap = Cap::new(low.nodes().len(), &s).unwrap();
    let before = meter.live();
    let result = cap.fold_sat(&up, low, &rows, &[], &[], true, true, false, None, &s);
    assert!(matches!(result, Err(Error::Memory { .. })), "{result:?}");
    assert_eq!(meter.live(), before);
}

#[test]
fn fold_sat_rows_stops_at_first_refused_entry() {
    let body: String = (0..512).map(|i| format!("SubClassOf(:A :B{i}) ")).collect();
    let axioms = ontology(&body);
    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let (out, up) = classify(&refs, &limits);
    let low = &out.taxonomy;
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let rows = closure(low, false, &s).unwrap().unwrap();
    let mut cap = Cap::new(low.nodes().len(), &s).unwrap();
    let before = meter.live();
    s.work.set(
        ROW_WORK
            - up.interner.met.len()
            - low.nodes().len()
            - low.node_of(&class("A")).unwrap()
            - 16,
    );
    assert_eq!(
        cap.fold_sat(&up, low, &rows, &[], &[], false, false, false, None, &s)
            .unwrap(),
        None
    );
    assert!(cap.broken);
    assert_eq!(s.work.get(), ROW_WORK + 1);
    assert_eq!(meter.live(), before);
}

#[test]
fn fold_sat_rows_lifts_bottom_and_skips_unrequested_realization() {
    let axioms = ontology("Declaration(Class(:A)) Declaration(Class(:B)) ClassAssertion(:T :i)");
    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let (out, mut up) = classify(&refs, &limits);
    let low = &out.taxonomy;
    let a = up.met_class_ex(class("A").as_str()).unwrap();
    let b = up.met_class_ex(class("B").as_str()).unwrap();
    up.worlds.insert(a, (true, vec![b]));
    up.worlds.insert(b, (false, vec![a]));
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let rows = closure(low, false, &s).unwrap().unwrap();
    for with_types in [false, true] {
        let mut cap = Cap::new(low.nodes().len(), &s).unwrap();
        let ind = NamedIndividual::new("urn:bounds:i");
        let individuals = [&ind];
        let types = [low.node_of(&class("T")).unwrap() as u64];
        let count = cap
            .fold_sat(
                &up,
                low,
                &rows,
                if with_types { &individuals } else { &[] },
                if with_types { &types } else { &[] },
                false,
                false,
                !with_types,
                None,
                &s,
            )
            .unwrap();
        assert_eq!(count, Some(3));
        assert!(cap.extras[low.node_of(&class("B")).unwrap()].is_none());
    }
}

#[test]
fn accepted_bucket_moves_without_a_second_payload_grant() {
    let axioms = ontology("Declaration(Class(:A))");
    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let (out, _) = classify(&refs, &limits);
    let accept = |n| n <= 8192 + 256;
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut source = Held::new(&meter);
    let mut buckets = Vec::new();
    let mut bucket = Vec::new();
    source.reserve_vec(&mut bucket, 1024, &s).unwrap();
    bucket.extend(0..1024);
    source.push_vec(&mut buckets, bucket, &s).unwrap();
    let mut dest = Held::new(&meter);
    let mut accepted = Vec::new();
    assert!(
        complement::absorb_tested_buckets(
            (buckets, source),
            &[class("A")],
            &out.taxonomy,
            (&mut accepted, &mut dest),
            (&mut Vec::new(), &mut Held::new(&meter)),
            &s
        )
        .unwrap()
    );
    assert_eq!(meter.live(), vec_bytes(&accepted) + vec_bytes(&accepted[0]));
    drop((accepted, dest));
    assert_eq!(meter.live(), 0);
}

#[test]
fn uncovered_bucket_needs_no_partition_grant() {
    let limits = Limits::default();
    let budget = Cell::new(0);
    let accept = |n| n <= budget.get();
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut scan = TerminologyScan {
        limits: &limits,
        steps: 0,
    };
    let mut held = Held::new(&meter);
    let bucket = [1, 2, 3, 4, 5, 6];
    assert!(
        complement::split_if_covered(&bucket, |_| false, &mut held, &mut scan, &s)
            .unwrap()
            .is_none()
    );
    assert_eq!(scan.steps, bucket.len());
    assert_eq!(meter.live(), 0);
    budget.set(1024);
    let (inside, outside) =
        complement::split_if_covered(&bucket, |i| i % 3 == 0, &mut held, &mut scan, &s)
            .unwrap()
            .unwrap();
    assert_eq!(inside, [3, 6]);
    assert_eq!(outside, [1, 2, 4, 5]);
    assert_eq!(meter.live(), vec_bytes(&inside) + vec_bytes(&outside));
}

#[test]
fn covered_unions_lift_only_common_superclasses() {
    let body = "
        EquivalentClasses(:X ObjectIntersectionOf(:G ObjectUnionOf(:B ObjectSomeValuesFrom(:r :D))))
        SubClassOf(:B ObjectIntersectionOf(:X :First :Common))
        EquivalentClasses(:P ObjectIntersectionOf(:X ObjectSomeValuesFrom(:r :D)))
        SubClassOf(:P ObjectIntersectionOf(:Second :Common))
        SubClassOf(:Common :Ancestor)";
    // An additional use of P is harmless. Its interpretation stays fixed
    // when the lower model loses the unsupported elements of X.
    for suffix in [
        "",
        "SubClassOf(:P owl:Nothing)",
        "SubClassOf(:B owl:Nothing)",
        "SubClassOf(:B owl:Nothing) SubClassOf(:P owl:Nothing)",
    ] {
        let result = assert_bounds_matches_whole_dl(&format!("{body} {suffix}"), tight());
        assert_eq!(result.stats.bounds_runs, 2);
        assert!(result.taxonomy.is_subclass(&class("X"), &class("Common")));
    }
}

#[test]
fn covered_unions_require_independent_alternatives_and_check_all_occurrences() {
    let body = "
        EquivalentClasses(:X ObjectIntersectionOf(:G ObjectUnionOf(:B ObjectSomeValuesFrom(:r :D))))
        SubClassOf(:B :X)
        EquivalentClasses(:P ObjectIntersectionOf(:X ObjectSomeValuesFrom(:r :D)))";
    for (suffix, eligible) in [
        ("", true),
        ("SubClassOf(:Other :X)", false),
        ("SubClassOf(:B ObjectSomeValuesFrom(:r :X))", false),
        ("SubClassOf(:X :Other)", false),
        (
            "EquivalentClasses(:D ObjectIntersectionOf(:G ObjectUnionOf(:B ObjectSomeValuesFrom(:r :A))))",
            false,
        ),
    ] {
        let axioms = ontology(&format!("{body} {suffix}"));
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let (triggers, base): (Vec<_>, Vec<_>) =
            rows.iter().copied().partition(|k| !dl::shape(k).horn);
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = classify(&rows, &limits).0.taxonomy;
        let closure = closure(&tax, false, &s).unwrap().unwrap();
        let before = meter.mark();
        assert_eq!(
            covered::prove(&triggers, &base, &tax, &closure, &s)
                .unwrap()
                .is_some(),
            eligible,
            "{suffix}"
        );
        assert_eq!(meter.mark(), before);
    }
}

#[test]
fn wide_data_choices_prefer_a_horn_inconsistency_proof() {
    let mut body = String::from(
        r#"
        DataPropertyRange(:p DataOneOf("a" "b" "c" "d" "e" "f" "g" "h"))
        ClassAssertion(:A :x) ClassAssertion(:B :x) DisjointClasses(:A :B)"#,
    );
    for i in 0..=FULL_TABLEAU_CAP {
        body.push_str(&format!(" Declaration(Class(:C{i}))"));
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut shapes = RouteShapes::default();
    let limits = Limits {
        bounds: true,
        ..Limits::default()
    };
    interchangeable_scan(&rows, 0, &limits, &mut shapes).unwrap();
    assert!(shapes.non_horn_weight >= PRE_DL_BOUNDS_NON_HORN);
    let (out, _) = classify(&rows, &limits);
    assert!(out.complete && !out.consistent && out.stats.bounds_certified);
}

#[test]
fn union_definitions_weight_pre_bounds() {
    let mut body = String::from(
        r#"
        EquivalentClasses(:U0 ObjectUnionOf(:A0 :B0))
        EquivalentClasses(:U1 ObjectUnionOf(:A1 :B1))
        EquivalentClasses(:U2 ObjectUnionOf(:A2 :B2))
        EquivalentClasses(:U3 ObjectUnionOf(:A3 :B3))"#,
    );
    for i in 0..=FULL_TABLEAU_CAP {
        body.push_str(&format!(" Declaration(Class(:C{i}))"));
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut shapes = RouteShapes::default();
    let limits = Limits {
        bounds: true,
        ..Limits::default()
    };
    interchangeable_scan(&rows, 0, &limits, &mut shapes).unwrap();
    assert!(shapes.non_horn_weight >= PRE_DL_BOUNDS_NON_HORN);
}

#[test]
fn early_terminology_settle_handles_unrelated_nominals() {
    use std::fmt::Write;
    assert!(!prefer_early_terminology(199_999, 63, false));
    assert!(prefer_early_terminology(199_999, 64, false));
    assert!(!prefer_early_terminology(199_999, 64, true));
    assert!(prefer_early_terminology(200_000, 0, true));

    // P and Sub need case analysis. An unrelated nominal in the terminology
    // and at least 64 individuals select the early single-module settlement.
    let mut body = String::from("SubClassOf(:NominalHolder ObjectHasValue(:rel :n0))");
    for i in 0..64 {
        write!(body, " ClassAssertion(:Seed :n{i})").unwrap();
    }
    for i in 0..=FULL_TABLEAU_CAP {
        write!(body, " SubClassOf(:Pad{i} :TopPad)").unwrap();
    }
    let axioms = corner(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(
        &rows,
        &Limits {
            bounds: true,
            dl_work: Some(1),
            ..Limits::default()
        },
    );
    assert!(out.complete && out.consistent && out.stats.bounds_certified);
    assert_eq!(out.stats.bounds_settled, 2);
    assert!(out.taxonomy.is_subclass(&class("Sub"), &class("S")));
    assert!(!out.taxonomy.is_subclass(&class("P"), &class("Q")));
}

#[test]
fn cached_split_module_reaches_the_same_fixed_point_as_a_fresh_module() {
    // Exercise the cache directly with a small base. Each pick introduces a
    // seed for the base, which in turn makes another picked inclusion nonlocal.
    let mut base = ontology("SubClassOf(:B :C) SubClassOf(:D :E) Declaration(Class(:A))");
    for i in 0..1024 {
        base.push(Axiom::sub_class_of(class(&format!("Pad{i}")), class("Pad")));
    }
    let rows: Vec<_> = base.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let low = classify(&rows, &limits).0.taxonomy;
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut cap = Cap::new(low.nodes().len(), &s).unwrap();
    cap.count = 1;
    cap.extra_types = Some(Vec::new());
    cap.extras.fill_with(|| Some(Vec::new()));
    cap.extras[low.node_of(&class("A")).unwrap()] = None;
    let loc = bottom::Index::build(&rows, &s).unwrap();
    let held = meter.mark();
    for target in ["B", "D"] {
        let pick = ontology(&format!(
            "SubClassOf(:C :X) SubClassOf(:E :Y) SubClassOf(:A :{target})"
        ));
        let picked: Vec<_> = pick.iter().map(|a| &a.kind).collect();
        let marked = split::Marked {
            kept: rows.iter().chain(&picked).copied().collect(),
            owned: Vec::new(),
        };
        let (fresh, names) = open_split_module(&marked, &[], &cap, &low, &s)
            .unwrap()
            .unwrap();
        let mut generated = MeteredAxioms::new(&meter);
        let (cached, decls) = open_split_module_cached(
            &loc,
            None,
            &mut generated,
            &picked,
            &[],
            &[],
            &cap,
            &low,
            &s,
        )
        .unwrap()
        .unwrap();
        assert_eq!(decls.as_slice(), names.as_slice());
        assert_eq!(cached.len(), fresh.len());
        assert!(fresh.iter().all(|ax| cached.contains(ax)));
        assert!(cached.contains(&picked[usize::from(target == "D")]));
        assert!(!cached.contains(&picked[usize::from(target == "B")]));
    }
    assert_eq!(meter.mark(), held);
    drop(loc);
}

#[test]
fn cached_split_star_keeps_probes_and_only_the_requested_targets() {
    let limits = Limits::default();
    let mut base = ontology("Declaration(Class(:A)) Declaration(Class(:B))");
    for i in 0..1024 {
        base.push(Axiom::sub_class_of(class(&format!("Pad{i}")), class("Pad")));
    }
    let low_rows: Vec<_> = base.iter().map(|a| &a.kind).collect();
    let low = classify(&low_rows, &limits).0.taxonomy;
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut cap = Cap::new(low.nodes().len(), &s).unwrap();
    cap.count = 1;
    cap.extra_types = Some(Vec::new());
    cap.extras.fill_with(|| Some(Vec::new()));
    let a = low.node_of(&class("A")).unwrap();
    cap.extras[a] = Some(vec![low.node_of(&class("B")).unwrap() as u32]);
    cap.open_rows.satisfiable = 1;
    cap.open_rows.pairs = 1;
    let probe = Class::new(guarded::probe(class("A").as_str()));
    let mut picks = vec![
        Axiom::sub_class_of(probe, class("Mid")),
        Axiom::sub_class_of(class("Mid"), class("B")),
    ];
    for i in 0..10_000 {
        picks.push(Axiom::sub_class_of(class("A"), class(&format!("Extra{i}"))));
    }
    let rows: Vec<_> = picks.iter().map(|a| &a.kind).collect();
    let loc = bottom::Index::build(&rows, &s).unwrap();
    let held = meter.mark();
    {
        let mut generated = MeteredAxioms::new(&meter);
        let (module, _) =
            open_split_module_cached(&loc, None, &mut generated, &[], &[], &[], &cap, &low, &s)
                .unwrap()
                .unwrap();
        assert_eq!(module.len(), 2);
        assert!(module.contains(&rows[0]) && module.contains(&rows[1]));
    }
    assert_eq!(meter.mark(), held);
    // A row with no witness yet needs every possible target.
    cap.open_rows.unsat = 1;
    cap.extras[a] = None;
    {
        let mut generated = MeteredAxioms::new(&meter);
        let (module, _) =
            open_split_module_cached(&loc, None, &mut generated, &[], &[], &[], &cap, &low, &s)
                .unwrap()
                .unwrap();
        assert_eq!(module.len(), rows.len());
    }
    assert_eq!(meter.mark(), held);
    drop(loc);
}

#[test]
fn split_module_matches_exact_classification() {
    use std::fmt::Write;
    let mut extra = String::from(
        "SubClassOf(:U0 ObjectUnionOf(:A0 :B0))
         SubClassOf(:U1 ObjectUnionOf(:A1 :B1))
         SubClassOf(:A0 :Sup)
         SubClassOf(:B0 :Sup)
         SubClassOf(:A1 :Sup2)
         SubClassOf(:B1 :Sup2)
         SubClassOf(:SubU0 :U0)
         SubClassOf(:SubU1 :U1)",
    );
    for i in 0..1100 {
        write!(extra, " SubClassOf(:Pad{i} :TopPad)").unwrap();
    }
    let axioms = corner(&extra);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(
        &rows,
        &Limits {
            bounds: true,
            dl_work: Some(1),
            ..Limits::default()
        },
    );
    assert!(out.complete && out.consistent && out.stats.bounds_certified);
    assert!(out.taxonomy.is_subclass(&class("SubU0"), &class("Sup")));
    assert!(out.taxonomy.is_subclass(&class("SubU1"), &class("Sup2")));
    assert!(!out.taxonomy.is_subclass(&class("SubU0"), &class("A0")));
    assert!(!out.taxonomy.is_subclass(&class("SubU0"), &class("B0")));
}

/// A large ontology in which a person is male or female, one individual is known to be
/// each, and the rest are only known to be persons. No pick holds for every element, and
/// a guarded bound leaves each person the type of its pick.
fn sexes(people: usize) -> String {
    use std::fmt::Write;
    let mut body = String::from(
        "SubClassOf(:Person ObjectUnionOf(:Male :Female)) DisjointClasses(:Male :Female)
         SubClassOf(:Male :Person) SubClassOf(:Female :Person)
         ClassAssertion(:Male :m) ClassAssertion(:Female :f)",
    );
    for i in 0..people {
        write!(body, " ClassAssertion(:Person :p{i})").unwrap();
    }
    for i in 0..FULL_TABLEAU_CAP {
        write!(body, " SubClassOf(:C{i} :D{})", i % 7).unwrap();
    }
    body
}

#[test]
fn a_large_guarded_round_hands_its_open_types_to_the_batched_settlement() {
    // The first consistent guarded bound leaves three hundred types open, which the
    // batched settlement decides, so the round makes no second bound.
    let body = sexes(300);
    let axioms = ontology(&body);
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
    for threads in [1, 4] {
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let admitted = std::sync::Arc::new(AtomicUsize::new(0));
        let session = Session {
            limits: &limits,
            admitted: &admitted,
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let mut sat = Saturation::new();
        let mut effort = Effort::default();
        let (consistent, tax, _) = super::classify(&mut sat, &rows, &session, 0, true, &mut effort)
            .unwrap()
            .expect("a certificate");
        assert!(consistent);
        assert_eq!(effort.guarded, 1, "one bound before the settlement");
        assert!(effort.settled > 0 || effort.tableau > 0);
        assert_eq!(lines(&tax), lines(&reference.taxonomy));
        assert_eq!(sat.realization(), whole.realization());
    }
}

#[test]
fn counted_bounds_close_types_before_extracting_large_assertion_modules() {
    use std::fmt::Write;
    // As on ORE 9899 and 6132, the first consistent pick adds a type to
    // each individual in a graph larger than a counted tableau batch.
    // A second pick removes those types, leaving only class queries.
    let mut body = String::from(
        "SubClassOf(:Person ObjectUnionOf(:Male :Female)) DisjointClasses(:Male :Female)
         SubClassOf(:Male :Person) SubClassOf(:Female :Person)
         ClassAssertion(:Male :m) ClassAssertion(:Female :f)
         SubClassOf(:Pair ObjectExactCardinality(2 :member)) ClassAssertion(:Person :p0)
         SubClassOf(:Male ObjectUnionOf(:X :Y)) DisjointClasses(:X :Y)
         ClassAssertion(:X :m) ClassAssertion(:Male :y) ClassAssertion(:Y :y)
         ObjectPropertyDomain(:link :Person)",
    );
    for i in 0..65 {
        for j in 0..65 {
            write!(body, " ObjectPropertyAssertion(:link :p{i} :p{j})").unwrap();
        }
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    for threads in [1, 4] {
        let limits = Limits {
            bounds: true,
            strict: true,
            threads,
            ..Limits::default()
        };
        let (out, sat) = classify(&rows, &limits);
        assert!(out.complete && out.consistent && out.stats.bounds_certified);
        assert_eq!(out.stats.bounds_guarded, 2);
        assert!(out.stats.bounds_settled < 65);
        assert!(!out.taxonomy.is_subclass(&class("Person"), &class("Male")));
        let types = sat.realization().unwrap().types;
        let people = types
            .iter()
            .filter(|(i, _)| i.as_str().starts_with("urn:bounds:p"));
        assert_eq!(people.clone().count(), 65);
        for (_, classes) in people {
            assert_eq!(classes, &[Class::thing(), class("Person")]);
        }
    }
}

#[test]
fn a_guarded_round_goes_on_from_its_picks_when_the_settlement_gives_no_answer() {
    // The bounds of Tier D that this run sets leave the settlement's modules without an
    // answer, so the round that stopped for it makes its other picks and closes the
    // types itself.
    let out = settled_as_whole_dl(&sexes(300));
    assert!(
        out.stats.bounds_guarded >= 2,
        "{}",
        out.stats.bounds_guarded
    );
    assert_eq!(out.stats.bounds_settled, 0);
}

#[test]
fn an_enumeration_of_different_members_refutes_every_plain_upper_bound() {
    let refuted = |body: &str, limits: &Limits| {
        let axioms = ontology(body);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let triggers: Vec<&K> = rows
            .iter()
            .copied()
            .filter(|k| !dl::is_horn_polled(k, &mut || Ok::<(), Error>(())).unwrap())
            .collect();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits,
            work: Cell::new(0),
        };
        let answer = enumeration_refutes_plain(&rows, &triggers, &s);
        if answer.is_ok() {
            let work = s.work.get();
            assert!(work > 0);
            s.work.set(ROW_WORK - work + 1);
            assert!(matches!(
                enumeration_refutes_plain(&rows, &triggers, &s),
                Err(ScanStop::Over)
            ));
        }
        assert_eq!(meter.mark(), 0, "the scan keeps nothing");
        answer
    };
    let limits = Limits::default();
    let lights = "EquivalentClasses(:Light ObjectOneOf(:red :amber :green))";
    // two members that an axiom tells apart cannot both equal the member of a pick
    assert!(
        refuted(
            &format!("{lights} DifferentIndividuals(:amber :green)"),
            &limits
        )
        .unwrap()
    );
    // members that nothing tells apart can be one element, and so can a member and a
    // stranger, or the members of two enumerations
    assert!(!refuted(lights, &limits).unwrap());
    assert!(
        !refuted(
            &format!("{lights} DifferentIndividuals(:red :blue)"),
            &limits
        )
        .unwrap()
    );
    assert!(
        !refuted(
            &format!(
                "{lights} EquivalentClasses(:Sign ObjectOneOf(:stop :go))
                 DifferentIndividuals(:red :stop)"
            ),
            &limits
        )
        .unwrap()
    );
    // A member of the same enumeration in another row is no conflict.
    let separate = format!(
        "{lights} EquivalentClasses(:Sign ObjectOneOf(:stop :go))
         DifferentIndividuals(:red :stop) DifferentIndividuals(:green :go)"
    );
    assert!(!refuted(&separate, &limits).unwrap());
    assert!(
        refuted(
            &format!("{separate} DifferentIndividuals(:go :red :stop)"),
            &limits
        )
        .unwrap()
    );
    // an inclusion alone puts no member in the class
    assert!(
        !refuted(
            "SubClassOf(:Light ObjectOneOf(:red :amber)) DifferentIndividuals(:red :amber)",
            &limits
        )
        .unwrap()
    );
    let cancelled = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    assert!(matches!(
        refuted(
            &format!("{lights} DifferentIndividuals(:amber :green)"),
            &cancelled
        ),
        Err(ScanStop::Caller(Error::Cancelled))
    ));
}

#[test]
fn an_ontology_whose_enumeration_refutes_the_plain_bounds_settles_by_profile() {
    // every member of the enumeration is a Light, the members differ, and one of two
    // other classes holds each thing that shines
    let out = settled_as_whole_dl(
        "EquivalentClasses(:Light ObjectOneOf(:red :amber :green))
         DifferentIndividuals(:red :amber :green)
         ObjectPropertyDomain(:shines ObjectUnionOf(:Lamp :Star))
         DisjointClasses(:Lamp :Star) SubClassOf(:Lamp :Source) SubClassOf(:Star :Source)
         ClassAssertion(:Lamp :l) ClassAssertion(:Star :s)
         ObjectPropertyAssertion(:shines :l :red) ObjectPropertyAssertion(:shines :s :green)
         ObjectPropertyAssertion(:shines :x :amber)",
    );
    assert!(out.stats.bounds_certified);
}

#[test]
fn medium_tableau_handles_a_universal_under_a_negated_existential() {
    let mut body=String::from("SubClassOf(:A ObjectComplementOf(ObjectSomeValuesFrom(:r
        ObjectIntersectionOf(:B ObjectAllValuesFrom(:s :C)))))
        SubClassOf(:X :A)
        SubClassOf(:X ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B ObjectAllValuesFrom(:s :C))))");
    for i in 0..6 {
        body.push_str(&format!(" SubClassOf(:P{i} ObjectUnionOf(:A :B))"));
    }
    for i in 0..128 {
        body.push_str(&format!(" SubClassOf(:D{i} :B)"));
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let (answer, runs) = bounds_after(&mut sat, &rows, &Limits::default(), true);
    let (true, tax, _) = answer.unwrap() else {
        panic!()
    };
    assert_eq!(runs, 1);
    assert!(sat.split_answer.is_some());
    assert!(tax.is_subclass(&class("X"), &Class::new(crate::vocab::OWL_NOTHING)));
}

#[test]
fn projection_filters_only_the_already_certified_direction() {
    use super::super::definition_projection::Probes;
    let axioms = ontology(
        "Declaration(Class(:A)) Declaration(Class(:B))
        Declaration(Class(<urn:sparkles:defproj:R:7>))
        Declaration(Class(<urn:sparkles:defproj:L:3>))",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let (result, _) = classify(&rows, &limits);
    let tax = &result.taxonomy;
    let a = tax.node_of(&class("A")).unwrap();
    let b = tax.node_of(&class("B")).unwrap();
    let l = tax
        .node_of(&Class::new("urn:sparkles:defproj:L:3"))
        .unwrap();
    let r = tax
        .node_of(&Class::new("urn:sparkles:defproj:R:7"))
        .unwrap();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    for kind in [Probes::Source, Probes::Target, Probes::Joint] {
        let mut cap = Cap::new(tax.nodes().len(), &s).unwrap();
        cap.count = 1;
        cap.extras[l] = Some(vec![a as u32, b as u32]);
        cap.extras[a] = Some(vec![b as u32, r as u32]);
        assert!(cap.restrict_probes(Some(kind), tax, &s).unwrap());
        match kind {
            Probes::Joint => {
                assert_eq!(cap.extras[a], Some(vec![b as u32, r as u32]));
                assert_eq!(cap.extras[l], Some(vec![a as u32, b as u32]));
                assert_eq!(cap.extras[r], Some(vec![]));
                assert!(cap.extras[b].is_none());
            }
            Probes::Target => {
                assert_eq!(cap.extras[a], Some(vec![r as u32]));
                assert_eq!(cap.extras[l], Some(vec![]));
                assert!(cap.extras[b].is_none());
            }
            Probes::Source => {
                assert_eq!(cap.extras[a], Some(vec![]));
                assert_eq!(cap.extras[l], Some(vec![a as u32, b as u32]));
            }
        }
        cap.free(&meter);
    }
}

#[test]
fn projection_filters_only_unrequested_answers_in_a_disjunctive_batch() {
    use super::super::definition_projection::Probes;
    let axioms = ontology(
        "SubClassOf(:X ObjectUnionOf(:A :B))
         SubClassOf(:A :Common) SubClassOf(:B :Common)
         SubClassOf(:A <urn:sparkles:defproj:R:1>)
         SubClassOf(:B <urn:sparkles:defproj:R:1>)
         SubClassOf(:A <urn:sparkles:defproj:R:2>)
         SubClassOf(<urn:sparkles:defproj:L:1> :X)
         SubClassOf(<urn:sparkles:defproj:L:2> :A)",
    );
    let rows: Vec<_> = axioms.iter().map(|ax| &ax.kind).collect();
    let limits = Limits::default();
    let expected = classify(&rows, &limits).0.taxonomy;
    let original = ontology(
        "SubClassOf(:X ObjectUnionOf(:A :B)) SubClassOf(:A :Common) SubClassOf(:B :Common)",
    );
    let core: Vec<_> = original.iter().map(|a| &a.kind).collect();
    let core = classify(&core, &limits).0.taxonomy;
    for kind in [Probes::Target, Probes::Source, Probes::Joint] {
        let mut sat = Saturation::new();
        let admitted = std::sync::Arc::new(AtomicUsize::new(0));
        let session = Session {
            limits: &limits,
            admitted: &admitted,
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let (true, actual, _) = probe_batch(
            &mut sat,
            &rows,
            &session,
            kind,
            (!matches!(kind, Probes::Joint)).then_some(&core),
        )
        .unwrap()
        .unwrap() else {
            panic!("consistent probe declined")
        };
        for src in expected.nodes() {
            for dst in expected.nodes() {
                if kind.required(match kind {
                    Probes::Target | Probes::Joint => &dst.classes,
                    Probes::Source => &src.classes,
                }) {
                    for a in &src.classes {
                        for b in &dst.classes {
                            assert_eq!(
                                actual.is_subclass(a, b),
                                expected.is_subclass(a, b),
                                "{} below {}",
                                a.as_str(),
                                b.as_str()
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn complementary_existentials_can_choose_either_side_of_the_cover() {
    let body = "
        EquivalentClasses(ObjectSomeValuesFrom(:r :A) ObjectComplementOf(ObjectSomeValuesFrom(:s :B)))
        SubClassOf(ObjectSomeValuesFrom(:r :A) :Left)
        SubClassOf(ObjectSomeValuesFrom(:s :B) :Right)
        SubClassOf(:X :Y)";
    let axioms = ontology(body);
    let ax = axioms
        .iter()
        .find(|a| existential_cover(&a.kind).is_some())
        .unwrap();
    let (e, f) = existential_cover(&ax.kind).unwrap();
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let (v, width) = variant(&[&ax.kind], true, 1, None, None, &s)
        .unwrap()
        .unwrap();
    assert_eq!(width, 2);
    assert!(v.contains(&K::SubClassOf(thing(), f.clone())));
    assert!(v.contains(&K::SubClassOf(e.clone(), nothing())));
    assert_eq!(meter.mark(), heap(&v) + vec_bytes(&v));
    let out = assert_bounds_matches_whole_dl(body, tight());
    for target in ["Left", "Right"] {
        assert!(!out.taxonomy.is_subclass(&class("X"), &class(target)));
    }
}

#[test]
fn sep_triplets_without_named_alternatives_match_whole_dl() {
    let body = "
            TransitiveObjectProperty(:partOf)
            SubClassOf(:Finger :Hand)
            SubClassOf(:Hand :Arm)
            EquivalentClasses(:S_Finger ObjectIntersectionOf(ObjectUnionOf(:Finger ObjectSomeValuesFrom(:partOf :Finger)) :Body))
            EquivalentClasses(:S_Hand ObjectIntersectionOf(ObjectUnionOf(:Hand ObjectSomeValuesFrom(:partOf :Hand)) :Body))
            EquivalentClasses(:S_Arm ObjectIntersectionOf(ObjectUnionOf(:Arm ObjectSomeValuesFrom(:partOf :Arm)) :Body))
            SubClassOf(:Finger :Body)
            SubClassOf(:Hand :Body)
            SubClassOf(:Arm :Body)
    ";
    let out = assert_bounds_matches_whole_dl(body, tight());
    assert!(
        out.taxonomy
            .is_subclass(&class("S_Finger"), &class("S_Hand"))
    );
    assert!(out.taxonomy.is_subclass(&class("S_Hand"), &class("S_Arm")));
    assert!(
        out.taxonomy
            .is_subclass(&class("S_Finger"), &class("S_Arm"))
    );
    assert!(
        !out.taxonomy
            .is_subclass(&class("S_Hand"), &class("S_Finger"))
    );
}

fn compatible_fixture(s: &Scratch<'_>) -> (Taxonomy, Closure, Vec<split::Head>, Cap) {
    let input = ontology(
        "SubClassOf(:A :U) SubClassOf(:B :V) SubClassOf(:C :W)
         SubClassOf(:U :All) SubClassOf(:V :All) SubClassOf(:W :All)
         Declaration(Class(:Source))",
    );
    let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
    let tax = classify(&refs, &Limits::default()).0.taxonomy;
    let rows = closure(&tax, false, s).unwrap().unwrap();
    let covers = ontology("SubClassOf(:Source ObjectUnionOf(:A :B :C))");
    let triggers: Vec<_> = covers.iter().map(|a| &a.kind).collect();
    let heads = split::heads(&triggers, true, true, s).unwrap().unwrap();
    let mut cap = Cap::new(tax.nodes().len(), s).unwrap();
    cap.count = 2;
    cap.split = 2;
    cap.extra_types = Some(Vec::new());
    let source = tax.node_of(&class("Source")).unwrap();
    let mut targets = ["U", "V", "W", "All"].map(|k| tax.node_of(&class(k)).unwrap() as u32);
    targets.sort_unstable();
    cap.extras[source] = Some(targets.to_vec());
    cap.open_rows.satisfiable = 1;
    cap.open_rows.pairs = 4;
    (tax, rows, heads, cap)
}

#[test]
fn compatible_masks_keep_a_joint_choice_and_retry_untried_survivors() {
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let (tax, rows, heads, mut cap) = compatible_fixture(&s);
    let source = tax.node_of(&class("Source")).unwrap();
    let all = tax.node_of(&class("All")).unwrap();
    let mut ids = ["U", "V", "W"].map(|k| tax.node_of(&class(k)).unwrap());
    ids.sort_unstable();
    let [u, v, w] = ids.map(|id| 1u64 << id);
    let before = meter.live();
    let outcome = avoid_targets(&mut cap, Some(&heads), &tax, &rows, 1, &s, |cap, mask| {
        assert!(!cap.tableau_remainder());
        if cap.split == 2 {
            // Every pair is feasible, but all three would cover the head.
            // The common ancestor is a constant cost even after two admissions.
            assert_eq!(mask, &[u | v | (1 << all)]);
            cap.extras[source]
                .as_mut()
                .unwrap()
                .retain(|&id| id as usize != all);
            cap.open_rows.pairs = 3;
        } else {
            assert_eq!(cap.split, 3);
            assert_eq!(mask, &[w | u]);
        }
        cap.split += 1;
        Ok(SplitRun::Ran {
            width: 1,
            folded: true,
            shrunk: cap.split == 3,
            this_unsat: 1,
        })
    })
    .unwrap();
    assert!(matches!(outcome, Avoidance::Stop));
    assert_eq!(cap.split, 4);
    assert!(cap.small_class_remainder(true, true));
    assert!(cap.tableau_remainder());
    assert_eq!(cap.open_rows.pairs, 3);
    assert_eq!(meter.live(), before);
}

#[test]
fn compatible_clash_keeps_both_singleton_retries() {
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let input = ontology(
        "SubClassOf(:A :U) SubClassOf(:C :U) SubClassOf(:D :V) SubClassOf(:F :V)
         DisjointClasses(:B :E) Declaration(Class(:Source))",
    );
    let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
    let tax = classify(&refs, s.limits).0.taxonomy;
    let rows = closure(&tax, false, &s).unwrap().unwrap();
    let covers = ontology(
        "SubClassOf(:Source ObjectUnionOf(:A :B :C))
         SubClassOf(:Source ObjectUnionOf(:D :E :F))",
    );
    let triggers: Vec<_> = covers.iter().map(|a| &a.kind).collect();
    let heads = split::heads(&triggers, true, true, &s).unwrap().unwrap();
    let slots = split::slots(&triggers, &s).unwrap().unwrap();
    let plain = split::plain(
        &slots,
        &heads,
        &refs,
        refs.len(),
        &triggers,
        &tax,
        &rows,
        &[],
        &[],
        &s,
    )
    .unwrap()
    .unwrap();
    let rewrite = |mask: Option<&[u64]>, active: Option<&[bool]>| {
        let shun = mask.map(|bits| (&tax, &rows, bits));
        let rot = active.map(|bits| split::RotSpec {
            rot: 1,
            tax: &tax,
            rows: &rows,
            active: Some(bits),
        });
        split::parted(
            &triggers, &slots, &heads, &plain, 0, shun, rot, None, true, &s,
        )
        .unwrap()
        .unwrap()
    };
    let source = tax.node_of(&class("Source")).unwrap();
    let [u, v] = ["U", "V"].map(|k| tax.node_of(&class(k)).unwrap() as u32);
    let mut cap = Cap::new(tax.nodes().len(), &s).unwrap();
    cap.count = 2;
    cap.split = 2;
    cap.extra_types = Some(Vec::new());
    cap.extras[source] = Some(vec![u, v]);
    cap.open_rows.satisfiable = 1;
    cap.open_rows.pairs = 2;

    // Require a witness for both covers and check the selected disjuncts together.
    let consistent = |pick: &[K]| {
        let choices: Vec<_> = pick
            .iter()
            .map(|ax| {
                let K::SubClassOf(_, rhs) = ax else {
                    panic!("expected a guarded inclusion")
                };
                K::SubClassOf(thing(), rhs.clone())
            })
            .collect();
        let upper: Vec<_> = refs.iter().copied().chain(&choices).collect();
        classify(&upper, s.limits).0.consistent
    };
    // Both shuns together force B and E, exactly the clashing first rotation.
    let mut seen = SeenUppers::<Option<usize>>::new(&meter);
    let result = avoid_targets(&mut cap, Some(&heads), &tax, &rows, 0, &s, |_, mask| {
        let pick = rewrite(Some(mask), None);
        assert!(matches!(seen.entry(&pick, &s)?, UpperEntry::New(Some(_))));
        assert!(!consistent(&pick));
        Ok(SplitRun::Ran {
            width: 1,
            folded: false,
            shrunk: false,
            this_unsat: usize::MAX,
        })
    })
    .unwrap();
    assert!(matches!(result, Avoidance::Fallback));
    assert!(!cap.exhausted_targets);
    let grouped = rewrite(None, Some(&[true, true]));
    let UpperEntry::Duplicate(folded_unsat) = seen.entry(&grouped, &s).unwrap() else {
        panic!("rotation must hit the grouped rewrite")
    };
    let rotation = SplitRun::Duplicate {
        width: 1,
        folded_unsat,
    };
    assert!(matches!(
        rotation.for_rotation(collapse_threshold(0)),
        SplitRun::Ran {
            folded: false,
            shrunk: false,
            ..
        }
    ));

    // The two singleton shuns give the two halves of the rotation, B,D and A,E.
    let mut retries = Vec::new();
    avoid_targets(&mut cap, None, &tax, &rows, 0, &s, |_, mask| {
        let pick = rewrite(Some(mask), None);
        assert!(consistent(&pick));
        retries.push(pick);
        Ok(SplitRun::Ran {
            width: 1,
            folded: true,
            shrunk: false,
            this_unsat: 0,
        })
    })
    .unwrap();
    assert_eq!(retries.len(), 2);
    for active in [[true, false], [false, true]] {
        assert!(retries.contains(&rewrite(None, Some(&active))));
    }
}

#[test]
fn duplicate_rotation_uses_the_current_collapse_threshold_without_repeating_progress() {
    let duplicate = || SplitRun::Duplicate {
        width: 1,
        folded_unsat: Some(513),
    };
    assert!(matches!(
        duplicate().for_rotation(513),
        SplitRun::Duplicate { .. }
    ));
    assert!(matches!(
        duplicate().for_rotation(512),
        SplitRun::Ran {
            folded: true,
            shrunk: false,
            this_unsat: 513,
            ..
        }
    ));
}

#[test]
fn compatible_refusal_preserves_the_ledger_and_releases_scratch() {
    let setup = Meter::new(None);
    let (tax, rows, heads, mut cap) = compatible_fixture(&Scratch {
        meter: &setup,
        limits: &Limits::default(),
        work: Cell::new(0),
    });
    let extras = cap.extras.clone();
    let attempt = |cap: &mut Cap, budget, work| {
        let admit = |n| n <= budget;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(work),
        };
        let mut ran = false;
        let result = avoid_targets(cap, Some(&heads), &tax, &rows, 1, &s, |_, _| {
            ran = true;
            Ok(SplitRun::Duplicate {
                width: 1,
                folded_unsat: Some(1),
            })
        })
        .unwrap();
        assert_eq!(meter.live(), 0);
        assert_eq!(cap.extras, extras);
        assert!(!cap.exhausted_targets);
        (ran, meter.peak(), result)
    };
    let (ran, peak, result) = attempt(&mut cap, usize::MAX, 0);
    assert!(ran);
    assert!(matches!(result, Avoidance::Fallback));
    for budget in [0, 32, peak / 2, peak - 1] {
        let (ran, _, result) = attempt(&mut cap, budget, 0);
        assert!(!ran);
        assert!(matches!(result, Avoidance::Fallback));
    }
    // Exhausting the row budget during target selection stops all retries.
    let (ran, _, result) = attempt(&mut cap, usize::MAX, ROW_WORK - 6);
    assert!(!ran);
    assert!(matches!(result, Avoidance::Stop));
}

#[test]
fn compatible_pass_only_counts_a_clean_fold_for_exhaustion() {
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let (tax, rows, heads, mut cap) = compatible_fixture(&s);
    let source = tax.node_of(&class("Source")).unwrap();
    let ids = ["U", "V"].map(|k| tax.node_of(&class(k)).unwrap() as u32);
    cap.extras[source] = Some(ids.to_vec());
    cap.open_rows.pairs = 2;
    let before = meter.live();
    for pass in [
        SplitRun::Duplicate {
            width: 1,
            folded_unsat: Some(1),
        },
        SplitRun::Ran {
            width: 1,
            folded: false,
            shrunk: false,
            this_unsat: 1,
        },
        SplitRun::Ran {
            width: 1,
            folded: true,
            shrunk: true,
            this_unsat: usize::MAX,
        },
    ] {
        let mut once = Some(pass);
        let result = avoid_targets(&mut cap, Some(&heads), &tax, &rows, 1, &s, |_, _| {
            Ok(once.take().unwrap())
        })
        .unwrap();
        assert!(matches!(result, Avoidance::Fallback));
        assert!(!cap.tableau_remainder());
        assert_eq!(meter.live(), before);
    }
    let cancelled = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    let stopped = Scratch {
        limits: &cancelled,
        work: Cell::new(31),
        meter: &meter,
    };
    assert!(matches!(
        avoid_targets(
            &mut cap,
            Some(&heads),
            &tax,
            &rows,
            1,
            &stopped,
            |_, _| unreachable!()
        ),
        Err(Error::Cancelled)
    ));
    assert_eq!(meter.live(), before);
}

#[test]
fn compatible_admission_handles_the_largest_cover_and_singleton_fallback() {
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let names: Vec<_> = (0..64).map(|i| format!("D{i}")).collect();
    let all = names
        .iter()
        .map(|k| format!(":{k}"))
        .collect::<Vec<_>>()
        .join(" ");
    let input = ontology(&format!("SubClassOf(:Source ObjectUnionOf({all}))"));
    let refs: Vec<_> = input.iter().map(|a| &a.kind).collect();
    let tax = classify(&refs, &Limits::default()).0.taxonomy;
    let rows = closure(&tax, false, &s).unwrap().unwrap();
    let heads = split::heads(&refs, true, true, &s).unwrap().unwrap();
    let mut cap = Cap::new(tax.nodes().len(), &s).unwrap();
    let source = tax.node_of(&class("Source")).unwrap();
    let mut ids: Vec<_> = names
        .iter()
        .map(|k| tax.node_of(&class(k)).unwrap() as u32)
        .collect();
    ids.sort_unstable();
    cap.extras[source] = Some(ids.clone());
    let mut mask = [0u64; 2];
    assert!(
        split::select_targets(Some(&heads), &tax, &rows, &cap, &[0; 2], &mut mask, &s).unwrap()
    );
    assert!(ids[..63].iter().all(|&id| split::shunned(&mask, id)));
    assert!(!split::shunned(&mask, ids[63]));
    cap.extras[source] = Some(vec![ids[63]]);
    mask.fill(0);
    assert!(
        !split::select_targets(Some(&heads), &tax, &rows, &cap, &[0; 2], &mut mask, &s).unwrap()
    );
    assert!(split::select_targets(None, &tax, &rows, &cap, &[0; 2], &mut mask, &s).unwrap());
    assert!(split::shunned(&mask, ids[63]));
}

#[test]
fn counted_union_exhaustion_checks_every_row_and_word() {
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let mut cap = Cap::new(130, &s).unwrap();
    cap.extras[2] = Some(vec![1, 63, 64]);
    cap.extras[3] = Some(vec![1, 64, 129]);
    cap.extras[4] = Some(Vec::new());
    let mask = [2 | (1 << 63), 1, 2];
    assert!(!cap.targets_exhausted(&[mask[0], mask[1], 0], &s).unwrap());
    assert!(cap.targets_exhausted(&mask, &s).unwrap());
    s.work.set(ROW_WORK);
    assert!(matches!(
        cap.targets_exhausted(&mask, &s),
        Err(ScanStop::Over)
    ));
}

#[test]
fn split_module_starts_only_open_sources_and_retains_every_target() {
    let a = class("A");
    let b = class("B");
    let p = guarded::probe(a.as_str());
    let top = guarded::probe(crate::vocab::OWL_THING);
    let axioms = ontology(&format!(
        "SubClassOf(<{p}> :A)
         SubClassOf(<{p}> :ProbeOnly)
         SubClassOf(<{top}> :ThingProbeOnly)
         SubClassOf(:A ObjectSomeValuesFrom(:r :F))
         SubClassOf(:F :G)
         SubClassOf(ObjectSomeValuesFrom(:r :G) :ViaFiller)
         SubClassOf(:B ObjectSomeValuesFrom(:s :H))
         ObjectPropertyRange(:s :I)
         DisjointClasses(:H :I)
         InverseObjectProperties(:r :inv)
         SubClassOf(:Inactive :Unused)"
    ));
    let declarations = [
        K::Declaration(Entity::Class(a)),
        K::Declaration(Entity::Class(b)),
    ];
    let rows: Vec<_> = axioms
        .iter()
        .map(|a| &a.kind)
        .chain(&declarations)
        .collect();
    for threads in [1, 4] {
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let session = Session {
            limits: &limits,
            admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let run = |n| {
            let ComponentSatOutcome::Done(sat, true, _) =
                component_sat_outcome(&session, &rows, 0, n, true, None, &mut 0).unwrap()
            else {
                panic!("declined Horn component")
            };
            sat
        };
        let full = run(0);
        let subset = run(declarations.len());
        let dormant = subset.met_class_ex(class("Inactive").as_str()).unwrap();
        assert!(subset.ctx[dormant as usize].get().is_none());
        for (source, target) in [
            (p.as_str(), "ProbeOnly"),
            (p.as_str(), "ViaFiller"),
            (top.as_str(), "ThingProbeOnly"),
            ("urn:bounds:A", "ViaFiller"),
        ] {
            for sat in [&full, &subset] {
                let ex = |name: &str| sat.met_class_ex(name).unwrap();
                assert!(sat.raw_has_subsumer(ex(source), ex(class(target).as_str())));
                assert!(sat.is_bottom(ex("urn:bounds:B")));
            }
        }
    }
}

#[test]
fn split_needs_the_rows_of_new_top_classes_before_folding() {
    let axioms = ontology("SubClassOf(owl:Thing :T) SubClassOf(:T :U) SubClassOf(:A :B)");
    let names = ["A", "T", "U"].map(|name| K::Declaration(Entity::Class(class(name))));
    let limits = Limits::default();
    let session = Session {
        limits: &limits,
        admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    for n in [0, 1, 3] {
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).chain(&names[..n]).collect();
        let ComponentSatOutcome::Done(sat, true, _) =
            component_sat_outcome(&session, &rows, 0, n, true, None, &mut 0).unwrap()
        else {
            panic!("declined Horn component")
        };
        assert_eq!(split_top_ready(&sat, &limits).unwrap(), n != 1);
    }
}

#[test]
fn universal_union_choices_try_the_assigned_guard_before_global_picks() {
    use std::fmt::Write;

    assert!(!prefer_universal_profiles(1023, 1023));
    assert!(!prefer_universal_profiles(1024, 2049));
    assert!(prefer_universal_profiles(1024, 2048));
    let mut body = String::from(
        "SubClassOf(:A :Common) SubClassOf(:B :Common)
         SubClassOf(ObjectSomeValuesFrom(:r :Common) :HasCommon)
         SubClassOf(ObjectSomeValuesFrom(:r :A) :HasA)
         SubClassOf(ObjectSomeValuesFrom(:r :B) :HasB)",
    );
    for i in 0..1024 {
        write!(
            body,
            " SubClassOf(:S{i} ObjectAllValuesFrom(:r ObjectUnionOf(:A :B)))
              SubClassOf(:S{i} ObjectSomeValuesFrom(:r owl:Thing))
              SubClassOf(:T{i} :S{i}) SubClassOf(:U{i} :T{i})"
        )
        .unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let session = Session {
        limits: &limits,
        admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let mut effort = Effort::default();
    let (ok, tax, _) = classify_inner(
        &mut Saturation::new(),
        &rows,
        &session,
        0,
        true,
        &mut effort,
        false,
        None,
        None,
    )
    .unwrap()
    .expect("complete bounds");
    assert!(ok);
    assert!(effort.guarded > 0);
    for i in [0, 1023] {
        let u = class(&format!("U{i}"));
        assert!(tax.is_subclass(&u, &class("HasCommon")));
        assert!(!tax.is_subclass(&u, &class("HasA")));
        assert!(!tax.is_subclass(&u, &class("HasB")));
    }
}

#[test]
fn lower_seed_uses_only_proved_common_supers_and_can_decline() {
    let mut axioms = ontology(
        "SubClassOf(:Left :Parent) SubClassOf(:Right :Parent)
         SubClassOf(:Left :Other) ClassAssertion(:Other :i)",
    );
    for i in 0..32 {
        axioms.push(Axiom::sub_class_of(
            class(&format!("N{i}")),
            class("Outside"),
        ));
    }
    let base: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let choices = ontology("SubClassOf(:X ObjectUnionOf(:Left :Right))");
    let triggers: Vec<_> = choices.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let nothing = seed_lower(&base, &triggers, &base, &s, |_| Ok(None)).unwrap();
    assert!(nothing.is_none());
    assert_eq!(meter.live(), 0);
    let more = seed_lower(&base, &triggers, &base, &s, |module| {
        assert!(module.len() < base.len() / 4);
        assert!(module.iter().all(|k| !assertion(k)));
        let (out, _) = classify(module, &limits);
        assert!(out.complete && out.consistent);
        Ok(Some(out.taxonomy))
    })
    .unwrap()
    .unwrap();
    let parent = |c| K::SubClassOf(C::Class(class("X")), C::Class(class(c)));
    assert!(more.contains(&parent("Parent")));
    assert!(!more.contains(&parent("Other")));
    let deny = |_| false;
    let denied = Meter::new(Some(&deny));
    let limited = Scratch {
        meter: &denied,
        limits: &limits,
        work: Cell::new(0),
    };
    assert!(matches!(
        seed_lower(&base, &triggers, &base, &limited, |_| unreachable!()),
        Err(Error::Memory { .. })
    ));
    assert_eq!(denied.live(), 0);
}

#[test]
fn full_lower_refines_a_seed_missing_bottom_local_disjointness() {
    // The module for Choice, Left, Right, Pair and F has no reason
    // to include Outside or its disjointness with Left. The full
    // bound must still derive the remaining disjunct for Root.
    let mut input: Vec<_> = kinds(
        "SubClassOf(:Choice ObjectUnionOf(:Left :Right))
         SubClassOf(:Pair ObjectExactCardinality(2 :r :F))
         SubClassOf(:Root :Choice) SubClassOf(:Root :Outside)
         SubClassOf(ObjectIntersectionOf(:Outside :Left) owl:Nothing)",
    )
    .into_iter()
    .collect();
    for i in 0..10_000 {
        input.push(K::ClassAssertion(
            C::Class(class("Root")),
            Individual::Named(NamedIndividual::new(format!("urn:bounds:i{i}"))),
        ));
    }
    let mut rows: Vec<_> = input.iter().collect();
    rows.resize(100_000, input.last().unwrap());
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let session = Session {
        limits: &limits,
        admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
        held: 0,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let mut effort = Effort::default();
    let mut sat = Saturation::new();
    let (ok, tax, _) = classify_inner(
        &mut sat,
        &rows,
        &session,
        0,
        true,
        &mut effort,
        false,
        None,
        None,
    )
    .unwrap()
    .unwrap();
    assert!(ok && tax.is_subclass(&class("Root"), &class("Right")));
    assert!(!tax.is_subclass(&class("Choice"), &class("Right")));
    assert_eq!(effort.tableau, 0);
    assert_eq!(effort.settled, 0);
}

#[test]
fn counted_refinement_keeps_the_second_pass_for_moved_unions() {
    const LARGE: usize = 256 << 20;
    assert!(single_counted_refinement(true, false, LARGE));
    assert!(!single_counted_refinement(true, false, LARGE - 1));
    assert!(!single_counted_refinement(false, false, LARGE));
    assert!(!single_counted_refinement(true, true, LARGE));
}

#[test]
fn medium_lower_requires_headroom_and_an_unbounded_schedule() {
    let mut limits = Limits {
        max_memory: Some(2 << 30),
        ..Limits::default()
    };
    let bytes = 256 << 20;
    assert!(keep_lower(&limits, bytes, bytes));
    assert!(!keep_lower(&limits, bytes, bytes + 1));
    assert!(!keep_lower(&limits, bytes, usize::MAX));
    limits.max_memory = None;
    assert!(!keep_lower(&limits, bytes + 1, bytes + 1));
    limits.cancelled = Some(std::sync::Arc::new(|| false));
    assert!(!keep_lower(&limits, bytes, bytes));
    assert!(keep_lower(&limits, 32 << 20, 32 << 20));
}

#[test]
fn private_handoff_skips_root_alternates_at_sixteen_pairs() {
    use std::fmt::Write;

    // Both choices for K imply X <= V through the existential. The second
    // split removes the choice itself, leaving one pair for X and each leaf.
    let mut body = String::from(
        "SubClassOf(:X ObjectSomeValuesFrom(:s :K))
         SubClassOf(:K ObjectUnionOf(:Y :Z))
         SubClassOf(ObjectSomeValuesFrom(:s :Y) :V)
         SubClassOf(ObjectSomeValuesFrom(:s :Z) :V)",
    );
    for i in 0..256 {
        write!(
            body,
            " ClassAssertion(ObjectSomeValuesFrom(:p ObjectIntersectionOf(
                :A ObjectSomeValuesFrom(:r :G))) :a{i})"
        )
        .unwrap();
    }
    for (pairs, splits) in [(16, 2), (17, 3)] {
        let mut input = body.clone();
        for i in 1..pairs {
            write!(input, " SubClassOf(:Leaf{i} :X)").unwrap();
        }
        let axioms = ontology(&input);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let (out, sat) = classify(
            &rows,
            &Limits {
                bounds: true,
                ..Limits::default()
            },
        );
        assert!(out.complete && out.consistent && out.stats.bounds_certified && sat.projected);
        assert!(out.taxonomy.is_subclass(&class("X"), &class("V")));
        assert!(!out.taxonomy.is_subclass(&class("K"), &class("Y")));
        assert!(!out.taxonomy.is_subclass(&class("K"), &class("Z")));
        assert_eq!(out.stats.bounds_settled, pairs);
        assert_eq!(out.stats.bounds_split, splits);
    }
}

#[test]
fn private_handoff_requires_a_complete_small_class_ledger() {
    let s = Scratch {
        meter: &Meter::new(None),
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let mut cap = Cap::new(1, &s).unwrap();
    cap.open_rows.satisfiable = 1;
    cap.open_rows.pairs = 16;
    assert!(!cap.small_private_remainder());
    cap.count = 1;
    assert!(!cap.small_private_remainder());
    cap.extra_types = Some(vec![1]);
    assert!(!cap.small_private_remainder());
    cap.extra_types = Some(Vec::new());
    assert!(cap.small_private_remainder());
    cap.open_rows.unsat = 1;
    assert!(!cap.small_private_remainder());
    cap.open_rows.unsat = 0;
    cap.open_rows.pairs = 17;
    assert!(!cap.small_private_remainder());
    cap.open_rows.pairs = 0;
    assert!(!cap.small_private_remainder());
    cap.open_rows.pairs = 1;
    assert!(cap.small_private_remainder());
    cap.broken = true;
    assert!(!cap.small_private_remainder());
}

#[test]
fn counted_class_handoff_waits_for_targeted_choices_and_settled_types() {
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let mut cap = Cap::new(4, &s).unwrap();
    cap.count = 1;
    cap.open_rows.pairs = 3;
    cap.extra_types = Some(Vec::new());
    cap.split = 3;
    assert!(!cap.small_class_remainder(false, false));
    cap.split = 4;
    assert!(cap.small_class_remainder(false, false));
    assert!(!cap.tableau_remainder());
    cap.split = 7;
    assert!(!cap.small_class_remainder(true, true));
    cap.split = 8;
    assert!(!cap.small_class_remainder(true, false));
    assert!(cap.small_class_remainder(true, true));
    assert!(cap.tableau_remainder());
    cap.split = 4;
    cap.exhausted_targets = true;
    for (unsat, pairs, types) in [
        (1, 3, Some(vec![])),
        (0, 4, Some(vec![])),
        (0, 0, Some(vec![])),
        (0, 3, Some(vec![1])),
        (0, 3, None),
    ] {
        cap.open_rows.unsat = unsat;
        cap.open_rows.pairs = pairs;
        cap.extra_types = types;
        assert!(!cap.small_class_remainder(true, true));
        assert!(!cap.tableau_remainder());
    }
}

#[test]
fn mixed_split_handoff_requires_a_finite_small_ledger() {
    assert!(small_mixed_remainder(2, (0, 6, 12, 16)));
    assert!(small_mixed_remainder(3, (0, 1, 1, 31)));
    assert!(!small_mixed_remainder(1, (0, 6, 12, 16)));
    assert!(!small_mixed_remainder(2, (1, 6, 12, 16)));
    assert!(!small_mixed_remainder(2, (0, 6, 12, 0)));
    assert!(!small_mixed_remainder(2, (0, 6, 17, 16)));
    assert!(!small_mixed_remainder(2, (0, 6, usize::MAX, 16)));
}

#[test]
fn earlier_guard_handoff_counts_both_types_and_subsumptions() {
    let small = (256, 10, 400, 112);
    assert!(small_guard_remainder(false, small));
    assert!(!small_guard_remainder(false, (256, 10, 400, 113)));
    assert!(!small_guard_remainder(false, (257, 0, 0, 0)));
    assert!(small_guard_remainder(true, (512, 10, 1024, 1024)));
    assert!(!small_guard_remainder(true, (513, 0, 0, 0)));
    assert!(!small_guard_remainder(true, (0, 1, 2048, 1)));
    assert!(!small_guard_remainder(true, (0, 1, usize::MAX, 1)));
}
#[test]
fn split_cursor_reseeds_punned_names_and_recomputes_star() {
    let base = ontology(
        "Declaration(Class(:Alias)) Declaration(ObjectProperty(:Alias))
         Declaration(Class(:Only)) SubClassOf(:A ObjectSomeValuesFrom(:Alias :B))
         SubClassOf(:Alias :C) SubClassOf(:C owl:Thing)
         SubClassOf(owl:Nothing :Never) SubClassOf(owl:Thing :Top)
         SubClassOf(:G ObjectSomeValuesFrom(ObjectInverseOf(:role) :A))
         SubClassOf(ObjectIntersectionOf(:A :B) :F)
         SubClassOf(ObjectIntersectionOf(:A ObjectSomeValuesFrom(:Alias :B))
                    ObjectSomeValuesFrom(:Alias ObjectIntersectionOf(:B :G)))
         SubClassOf(:Never ObjectSomeValuesFrom(owl:bottomObjectProperty :B))
         EquivalentClasses(:E ObjectSomeValuesFrom(:role :Top))",
    );
    let picked = ontology(
        r#"SubClassOf(:B :G) SubClassOf(:F :Target)
           SubClassOf(:Missing DataHasValue(:p "bad"^^<http://www.w3.org/2001/XMLSchema#integer>))
           Declaration(Class(:Target)) Declaration(Class(:Top))"#,
    );
    let fixed: Vec<_> = base.iter().map(|a| &a.kind).collect();
    let delta: Vec<_> = picked.iter().map(|a| &a.kind).collect();
    let all: Vec<_> = fixed.iter().chain(&delta).copied().collect();
    let meter = Meter::new(None);
    let s = Scratch {
        meter: &meter,
        limits: &Limits::default(),
        work: Cell::new(0),
    };
    let ix = bottom::Index::build(&fixed, &s).unwrap();
    let live = meter.mark();
    for seed in ["A", "Only", "G", "Alias", "Missing", "Target", "A"] {
        let name = class(seed);
        let seeds = [name.as_str()];
        let mut generated = MeteredAxioms::new(&meter);
        let actual = bottom::extract(&ix, &delta, &seeds, None, &mut generated, &s).unwrap();
        let expected = crate::transform::bottom_module_iris_refs(&all, &seeds, &|| false, &meter)
            .unwrap()
            .unwrap();
        assert_eq!(&*actual, &*HeldVec::new(&meter, expected), "{seed}");
        for rows in [&*actual, all.as_slice()] {
            let expected = crate::transform::star_module_iris_refs(rows, &seeds, &|| false, &meter)
                .unwrap()
                .unwrap();
            let dense = bottom::star(rows, &seeds, &s).unwrap();
            assert_eq!(&*dense, &*HeldVec::new(&meter, expected), "{seed}");
        }
    }
    assert_eq!(meter.mark(), live);
}

#[test]
fn joint_bottom_follows_cross_index_names_and_refuses_without_leaking() {
    let base = ontology(
        "SubClassOf(:B :C) SubClassOf(:E :F) Declaration(Class(:G))
        SubClassOf(:C ObjectSomeValuesFrom(:r :D)) Declaration(Class(:A))",
    );
    let pick = ontology(
        "SubClassOf(:A :B) SubClassOf(:D :E) SubClassOf(:F :G)
        SubClassOf(:Missing :B) SubClassOf(ObjectIntersectionOf(:Missing :A) :Z)
        Declaration(Class(:F)) Declaration(Class(:Unused))",
    );
    let fixed: Vec<_> = base.iter().map(|a| &a.kind).collect();
    let picked: Vec<_> = pick.iter().map(|a| &a.kind).collect();
    let all: Vec<_> = fixed.iter().chain(&picked).copied().collect();
    let refuse = Cell::new(false);
    let accept = |_: usize| !refuse.replace(false);
    let meter = Meter::new(Some(&accept));
    let limits = Limits::default();
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    refuse.set(true);
    assert!(matches!(
        bottom::Index::build(&fixed, &s),
        Err(ScanStop::Caller(Error::Memory { .. }))
    ));
    assert_eq!(meter.mark(), 0);
    let ix = bottom::Index::build(&fixed, &s).unwrap();
    let held = meter.mark();
    for c in ["A", "B", "Missing", "Unused", "G"] {
        let seed = class(c);
        let seeds = [seed.as_str()];
        let eager = crate::transform::bottom_module_iris_refs(&all, &seeds, &|| false, &meter)
            .unwrap()
            .unwrap();
        let expected = HeldVec::new(&meter, eager);
        for decline in [false, true] {
            let pad = meter.peak() - meter.mark();
            assert!(meter.grow(pad));
            refuse.set(decline);
            let mut generated = MeteredAxioms::new(&meter);
            let module = bottom::extract(&ix, &picked, &seeds, None, &mut generated, &s).unwrap();
            if decline {
                assert!(!refuse.get());
                assert!(expected.iter().all(|ax| module.contains(ax)));
            } else {
                assert_eq!(&*expected, &*module, "{c}");
            }
            meter.free(pad);
        }
        drop(expected);
        assert_eq!(meter.mark(), held);
    }
    s.work.set(ROW_WORK);
    assert!(matches!(
        bottom::Index::build(&picked, &s),
        Err(ScanStop::Over)
    ));
    let cancelled = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    let stop = Scratch {
        meter: &meter,
        limits: &cancelled,
        work: Cell::new(31),
    };
    assert!(matches!(
        bottom::Index::build(&picked, &stop),
        Err(ScanStop::Caller(Error::Cancelled))
    ));
    assert_eq!(meter.mark(), held);
    drop(ix);
    assert_eq!(meter.mark(), 0);
}

#[test]
fn picked_index_refusal_keeps_ill_typed_literal_nonlocals() {
    let base = ontology("SubClassOf(:A :B)");
    let fixed = [&base[0].kind];
    let refuse = Cell::new(false);
    let accept = |_: usize| !refuse.replace(false);
    let meter = Meter::new(Some(&accept));
    let limits = Limits::default();
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let ix = bottom::Index::build(&fixed, &s).unwrap();
    let held = meter.mark();
    for lhs in [":A", "ObjectIntersectionOf(:A :C)"] {
        let pick = ontology(&format!(
            r#"SubClassOf({lhs} DataHasValue(:p "bad"^^<http://www.w3.org/2001/XMLSchema#integer>))"#
        ));
        let picked = [&pick[0].kind];
        for decline in [false, true] {
            // Force the first allocation of the picked index to reach the admission hook.
            let pad = meter.peak() - held;
            assert!(meter.grow(pad));
            refuse.set(decline);
            let mut generated = MeteredAxioms::new(&meter);
            let module = bottom::extract(
                &ix,
                &picked,
                &["urn:bounds:Other"],
                None,
                &mut generated,
                &s,
            )
            .unwrap();
            assert!(!refuse.get());
            assert!(module.contains(&picked[0]), "{lhs}, decline={decline}");
            assert!(module.contains(&fixed[0]));
            drop(module);
            meter.free(pad);
            assert_eq!(meter.mark(), held);
        }
    }
}

#[test]
fn review_types_stop_sizing_repeated_contexts_at_work_limit() {
    let limits = Limits {
        threads: 4,
        ..Limits::default()
    };
    let axioms = ontology("SubClassOf(:A :B) SubClassOf(:B :C) ClassAssertion(:A :i)");
    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (_, sat) = classify(&refs, &limits);
    let mut repeated = Vec::new();
    sat.try_visit_met_individuals(
        || Ok::<_, Error>(()),
        |ex, _| {
            repeated.resize(MIN_AXIOMS, ex);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(repeated.len(), MIN_AXIOMS);
    let map = vec![0; sat.interner.nodes.len()];
    for left in [1, MIN_AXIOMS] {
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(ROW_WORK - left),
        };
        SIZED_ROWS.set(0);
        let result = type_ranges(&sat, &repeated, &[0], 1, &map, &s).unwrap();
        assert!(
            result.is_none(),
            "{} rows, peak {}",
            SIZED_ROWS.get(),
            meter.peak()
        );
        assert!(SIZED_ROWS.get() <= left.div_ceil(2));
        assert!(meter.peak() <= 256);
        assert_eq!(meter.live(), 0);
        assert_eq!(s.work.get(), ROW_WORK - left);
    }
}

#[test]
fn review_leaves_stop_sizing_overlapping_rows_at_work_limit() {
    let limits = Limits {
        threads: 8,
        ..Limits::default()
    };
    let n = MIN_CLASSES + 4;
    let mut above = Ancestors::new(n);
    above.ids.extend(4..n as u32);
    above.ranges[2] = 0..MIN_CLASSES;
    above.ranges[3] = 0..MIN_CLASSES;
    let nodes = vec![
        taxonomy::Node {
            classes: Vec::new(),
            parents: vec![2, 3],
            children: Vec::new()
        };
        n
    ];
    let mut state = vec![3; n];
    state[..4].fill(2);
    for left in [1, MIN_CLASSES] {
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(ROW_WORK - left),
        };
        SIZED_ROWS.set(0);
        assert!(!close_leaves(&mut above, &state, &nodes, &[], MIN_CLASSES, &s).unwrap());
        assert!(
            SIZED_ROWS.get() <= 1,
            "{} rows, peak {}",
            SIZED_ROWS.get(),
            meter.peak()
        );
        assert!(
            meter.peak()
                <= if left == 1 {
                    0
                } else {
                    MIN_CLASSES * size_of::<(usize, Vec<u32>)>()
                }
        );
        assert_eq!(meter.live(), 0);
        assert_eq!(s.work.get(), ROW_WORK - left);
        assert_eq!(above.ids.len(), MIN_CLASSES);
    }
}

fn review_retry(upper: bool) {
    use std::sync::Arc;
    let mut axioms = ontology(
        "SubClassOf(:A ObjectSomeValuesFrom(:p :B)) SubClassOf(:A ObjectAllValuesFrom(:p :C))",
    );
    for n in 0..256 {
        axioms.push(Axiom::sub_class_of(class(&format!("X{n}")), class("A")));
    }
    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let run = |retain: bool, pool: bool, limit: usize| {
        let paid = Arc::new(AtomicUsize::new(0));
        let charges = paid.clone();
        let limits = Limits {
            threads: 1,
            horn_memory: Some(if pool { 128 << 20 } else { limit }),
            max_memory: (!pool).then_some(limit),
            charge: Some(Arc::new(move |n| {
                charges
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                        v.checked_add(n).filter(|&p| p <= limit)
                    })
                    .is_ok()
            })),
            ..Limits::default()
        };
        let session = Session {
            limits: &limits,
            admitted: &Arc::new(AtomicUsize::new(0)),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let accept = |n| session.accept(n);
        let meter = Meter::new(Some(&accept));
        let s = Scratch {
            limits: &limits,
            meter: &meter,
            work: Cell::new(0),
        };
        let mut sat = Saturation::new();
        sat.horn_lower = true;
        let (ok, tax, stats) = horn_delta::bounded(&session, |inner| {
            inner.exact(&mut sat, &refs, None, 0, true)
        })
        .unwrap()
        .unwrap();
        assert!(ok);
        let mut held = Held::new(&meter);
        let state = stats.memory - stats.taxonomy_memory + size_of::<Saturation>();
        held.grow(state, &s).unwrap();
        let low = Live { sat, held };
        let mut saved = retain.then_some((low, stats, 0));
        let released = Cell::new(0);
        // Leave room for the lower but no room for its additional closure.
        let beside = if upper {
            tax.estimated_bytes()
        } else {
            session.peak.get()
                - state
                - tax.nodes().len()
                    * (size_of::<std::ops::Range<usize>>() + 1 + size_of::<(u32, u32)>())
        };
        s.grow(beside).unwrap();
        let mut runs = 0;
        let answer = retry_without_lower(&mut saved, &released, &s, Option::is_none, || {
            runs += 1;
            if upper {
                match component_outcome(
                    false,
                    &session,
                    &refs,
                    meter.mark(),
                    true,
                    true,
                    None,
                    &mut 0,
                )? {
                    ComponentOutcome::Memory => Ok(None),
                    ComponentOutcome::Done(_, true, answer, _) => Ok(Some(answer)),
                    _ => panic!("expected a complete consistent upper"),
                }
            } else {
                let closed = closure(&tax, false, &s)?.unwrap();
                assert_eq!(closed.above.ranges.len(), tax.nodes().len());
                assert_eq!(meter.live(), beside + closure_bytes(&closed));
                Ok(Some(tax.clone()))
            }
        })
        .unwrap()
        .unwrap();
        assert_eq!(runs, if retain { 2 } else { 1 });
        assert_eq!(released.get(), if retain { state } else { 0 });
        assert!(saved.is_none());
        assert_eq!(
            paid.load(Ordering::Relaxed),
            session.admitted.load(Ordering::Relaxed)
        );
        assert!(session.peak.get() <= limit);
        (answer.nodes().to_vec(), paid.load(Ordering::Relaxed))
    };
    let (_, cap) = run(false, false, 128 << 20);
    for pool in [false, true] {
        let cold = run(false, pool, cap);
        assert_eq!(run(true, pool, cap), cold);
    }
}

#[test]
fn review_retry_lower_closure() {
    review_retry(false);
}

#[test]
fn review_retry_plain_upper() {
    review_retry(true);
}

#[test]
fn review_mixed_fold_proposals_never_starve_unknown_rows() {
    let mut lower = ontology("Declaration(Class(:Z)) Declaration(Class(:T))");
    for i in 0..MIN_CLASSES {
        lower.push(Axiom::sub_class_of(class(&format!("X{i}")), class("P")));
    }
    let refs: Vec<_> = lower.iter().map(|a| &a.kind).collect();
    let low = classify(&refs, &Limits::default()).0.taxonomy;
    let mut added = ontology("SubClassOf(:Z :T) SubClassOf(:Z :P)");
    for i in 0..MIN_CLASSES / 2 {
        added.push(Axiom::sub_class_of(class(&format!("X{i}")), class("T")));
    }
    let upper: Vec<_> = refs
        .iter()
        .copied()
        .chain(added.iter().map(|a| &a.kind))
        .collect();
    let (_, up) = classify(&upper, &Limits::default());
    let n = low.nodes().len();
    let z = low.node_of(&class("Z")).unwrap();
    let t = low.node_of(&class("T")).unwrap() as u32;
    let proposal = n * size_of::<usize>() + MIN_CLASSES * size_of::<(Ex, u32)>();
    let run = |threads, limit, refuse| {
        let ceiling = Cell::new(limit);
        let accept = |n| n <= ceiling.get();
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let meter = Meter::new(Some(&accept));
        let s = Scratch {
            limits: &limits,
            meter: &meter,
            work: Cell::new(0),
        };
        let rows = closure(&low, false, &s).unwrap().unwrap();
        let mut cap = Cap::new(n, &s).unwrap();
        cap.extras.fill(Some(Vec::new()));
        cap.extras[z] = None;
        for i in 0..MIN_CLASSES {
            let x = low.node_of(&class(&format!("X{i}"))).unwrap();
            assert!(x < z);
            cap.extras[x] = Some(vec![t]);
        }
        let payload = MIN_CLASSES * size_of::<u32>();
        s.grow(payload).unwrap();
        cap.bytes += payload;
        cap.count = 1;
        cap.open_rows = OpenRows {
            unsat: 1,
            satisfiable: MIN_CLASSES,
            pairs: MIN_CLASSES,
        };
        let fold =
            |cap: &mut Cap| cap.fold_sat(&up, &low, &rows, &[], &[], false, false, false, None, &s);
        let check = |cap: &Cap| {
            let pairs: usize = cap.extras.iter().flatten().map(Vec::len).sum();
            let nonempty = cap
                .extras
                .iter()
                .flatten()
                .filter(|v| !v.is_empty())
                .count();
            assert_eq!(
                cap.open_work(),
                (usize::from(cap.extras[z].is_none()), nonempty, pairs, 0)
            );
            assert_eq!(
                cap.bytes,
                vec_bytes(&cap.extras) + cap.extras.iter().flatten().map(vec_bytes).sum::<usize>()
            );
            assert_eq!(meter.live(), closure_bytes(&rows) + cap.bytes);
            assert!(!cap.broken);
        };
        if refuse {
            assert!(matches!(fold(&mut cap), Err(Error::Memory { .. })));
            check(&cap);
            ceiling.set(usize::MAX);
        }
        fold(&mut cap).unwrap().unwrap();
        let base = FOLD_BASE.get();
        check(&cap);
        assert_eq!(
            cap.open_work(),
            (0, MIN_CLASSES / 2 + 1, MIN_CLASSES / 2 + 2, 0)
        );
        let expected = cap.extras.clone();
        fold(&mut cap).unwrap().unwrap();
        check(&cap);
        assert_eq!(cap.extras, expected);
        (base, expected)
    };
    let (base, expected) = run(1, usize::MAX, false);
    for threads in [4, 8, 1] {
        for limit in [base + proposal, base + proposal - 1] {
            assert_eq!(run(threads, limit, false).1, expected);
        }
        assert_eq!(run(threads, base, true).1, expected);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    NegUniversals,
    Variant,
    Gaps,
    Refinement,
    Split,
    BetweenPicks,
}

thread_local! {
    static PRESSURE_BYTES: Cell<usize> = const {Cell::new(0)};
    static PRESSURE: Cell<Option<(Stage,usize)>> = const {Cell::new(None)};
    pub(super) static PROPOSAL_WORK: Cell<usize> = const {Cell::new(0)};
    pub(super) static PROPOSED: Cell<bool> = const {Cell::new(false)};
    pub(super) static BETWEEN_PICKS_STATE: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

// Ask the real meter for one byte more than fits on first entry. The
// identical request on retry succeeds only if the operation released space.
pub(super) fn pressure(stage: Stage, s: &Scratch<'_>) -> Result<(), Error> {
    let Some((target, mut bytes)) = PRESSURE.get() else {
        return Ok(());
    };
    if target != stage {
        return Ok(());
    }
    if bytes == 0 {
        bytes = s.limits.max_memory.unwrap() - s.meter.live() + 1;
        PRESSURE_BYTES.set(bytes);
        PRESSURE.set(Some((target, bytes)));
        let result = s.grow(bytes);
        assert!(matches!(result, Err(Error::Memory { .. })));
        return result;
    }
    s.grow(bytes)?;
    s.meter.free(bytes);
    PRESSURE.set(None);
    Ok(())
}

fn check_retained_preparation(stage: Stage) {
    use std::sync::Arc;
    let axioms = ontology(
        "InverseObjectProperties(:p :q)
        SubClassOf(:X ObjectUnionOf(:Y :Z)) SubClassOf(:Y :V) SubClassOf(:Z :V)
        Declaration(Class(:Padding))",
    );
    let mut rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let declaration = *rows
        .iter()
        .find(|a| matches!(a, K::Declaration(_)))
        .unwrap();
    rows.resize(10_000, declaration);
    let run = |warm: bool, pressure: usize| {
        let cap = 64 << 20;
        let paid = Arc::new(AtomicUsize::new(0));
        let charges = paid.clone();
        let limits = Limits {
            threads: 1,
            max_memory: Some(cap),
            horn_memory: warm.then_some(cap),
            charge: Some(Arc::new(move |n| {
                charges
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |p| {
                        p.checked_add(n).filter(|&total| total <= cap)
                    })
                    .is_ok()
            })),
            ..Limits::default()
        };
        let session = Session {
            limits: &limits,
            admitted: &Arc::new(AtomicUsize::new(0)),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let mut sat = Saturation::new();
        PRESSURE.set(Some((stage, pressure)));
        let (ok, tax, _) = classify_inner(
            &mut sat,
            &rows,
            &session,
            0,
            true,
            &mut Effort::default(),
            false,
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert!(ok && sat.excluded().is_empty());
        assert!(tax.is_subclass(&class("X"), &class("V")));
        assert_eq!(PRESSURE.get(), None, "missed {stage:?}");
        let credit = paid.load(Ordering::Relaxed);
        assert_eq!(credit, session.admitted.load(Ordering::Relaxed));
        assert_eq!(credit, session.peak.get());
        (tax.nodes().to_vec(), credit)
    };
    let result = run(true, 0);
    assert_eq!(result, run(false, PRESSURE_BYTES.get()));
}

#[test]
fn retry_preparation_neg_universals() {
    check_retained_preparation(Stage::NegUniversals);
}
#[test]
fn retry_preparation_upper_variant() {
    check_retained_preparation(Stage::Variant);
}
#[test]
fn retry_preparation_gap_comparison() {
    check_retained_preparation(Stage::Gaps);
}
#[test]
fn retry_preparation_refinement() {
    check_retained_preparation(Stage::Refinement);
}

#[test]
fn retry_preparation_split_without_recipes() {
    let mut axioms=ontology("EquivalentClasses(:Pair ObjectIntersectionOf(:Holder ObjectMaxCardinality(2 :r :Filler) ObjectMinCardinality(2 :r :Filler)))
         SubClassOf(:Filler :U) EquivalentClasses(:U ObjectUnionOf(:D1 :D2))
         SubClassOf(:D1 :Tag1) SubClassOf(:D2 :Tag2)");
    for i in 0..MIN_CLASSES {
        axioms.push(Axiom::sub_class_of(
            class(&format!("Side{i}")),
            class("Side"),
        ));
    }
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        max_memory: Some(128 << 20),
        ..tight()
    };
    let run = || {
        let mut sat = Saturation::new();
        let mut effort = Effort::default();
        let session = Session {
            limits: &limits,
            admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let (ok, tax, _) = classify_inner(
            &mut sat,
            &rows,
            &session,
            0,
            true,
            &mut effort,
            false,
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert!(
            ok && effort.split > 0,
            "{ok} {} {:?}",
            effort.split,
            PRESSURE.get()
        );
        assert!(session.peak.get() <= limits.max_memory.unwrap());
        tax.nodes().to_vec()
    };
    let expected = run();
    PRESSURE.set(Some((Stage::Split, 0)));
    assert_eq!(run(), expected);
    assert_eq!(PRESSURE.get(), None);
}

#[test]
fn retry_preparation_between_picks_without_recipes() {
    let mut axioms = ontology(
        "EquivalentClasses(:Pair ObjectIntersectionOf(:Holder ObjectMaxCardinality(2 :r :Filler) ObjectMinCardinality(2 :r :Filler)))
         SubClassOf(:Filler :U) EquivalentClasses(:U ObjectUnionOf(:D1 :D2 :D3))
         SubClassOf(:D1 :S12) SubClassOf(:D2 :S12)
         SubClassOf(:D1 :S13) SubClassOf(:D3 :S13)
         SubClassOf(:D2 :S23) SubClassOf(:D3 :S23)",
    );
    for i in 0..MIN_CLASSES {
        axioms.push(Axiom::sub_class_of(
            class(&format!("Side{i}")),
            class("Side"),
        ));
    }
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        max_memory: Some(128 << 20),
        ..tight()
    };
    let run = || {
        let mut sat = Saturation::new();
        let mut effort = Effort::default();
        let session = Session {
            limits: &limits,
            admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let (ok, tax, _) = classify_inner(
            &mut sat,
            &rows,
            &session,
            0,
            true,
            &mut effort,
            false,
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert!(
            ok && effort.split > 0,
            "{ok} {} {:?}",
            effort.split,
            PRESSURE.get()
        );
        assert!(session.peak.get() <= limits.max_memory.unwrap());
        tax.nodes().to_vec()
    };
    let expected = run();
    PRESSURE.set(Some((Stage::BetweenPicks, 0)));
    assert_eq!(run(), expected);
    assert_eq!(PRESSURE.get(), None);

    // Mixed initial-pick outcome: pick 0 clashes globally (owl:Thing ⊑ :U and
    // :D1 ⊑ owl:Nothing), while pick 1 folds (2 initial attempts, 1 fold).
    let mut mixed_axioms = ontology(
        "EquivalentClasses(:Pair ObjectIntersectionOf(:Holder ObjectMaxCardinality(2 :r :Filler) ObjectMinCardinality(2 :r :Filler)))
         SubClassOf(:Filler :U) SubClassOf(owl:Thing :U) EquivalentClasses(:U ObjectUnionOf(:D1 :D2 :D3))
         SubClassOf(:D1 owl:Nothing)
         SubClassOf(:D2 :S23) SubClassOf(:D3 :S23)
         SubClassOf(:D2 :Only2) SubClassOf(:D3 :Only3)",
    );
    for i in 0..MIN_CLASSES {
        mixed_axioms.push(Axiom::sub_class_of(
            class(&format!("Side{i}")),
            class("Side"),
        ));
    }
    let mixed_rows: Vec<_> = mixed_axioms.iter().map(|a| &a.kind).collect();
    let run_mixed = || {
        let mut sat = Saturation::new();
        let mut effort = Effort::default();
        let session = Session {
            limits: &limits,
            admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let (ok, tax, _) = classify_inner(
            &mut sat,
            &mixed_rows,
            &session,
            0,
            true,
            &mut effort,
            false,
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert!(
            ok && effort.split > 0,
            "{ok} {} {:?}",
            effort.split,
            PRESSURE.get()
        );
        assert!(session.peak.get() <= limits.max_memory.unwrap());
        tax.nodes().to_vec()
    };
    let expected_mixed = run_mixed();
    BETWEEN_PICKS_STATE.set((0, 0));
    PRESSURE.set(Some((Stage::BetweenPicks, 0)));
    assert_eq!(run_mixed(), expected_mixed);
    let (attempts, folds) = BETWEEN_PICKS_STATE.get();
    assert!(
        attempts > folds && folds > 0,
        "expected mixed clashes and folds, got attempts={attempts} folds={folds}"
    );
    assert_eq!(PRESSURE.get(), None);
}

#[test]
fn retry_preparation_proposals_obey_row_work_and_worlds() {
    let mut axioms = ontology("Declaration(Class(:A))");
    for i in 0..MIN_CLASSES {
        axioms.push(Axiom::sub_class_of(class(&format!("X{i}")), class("P")));
    }
    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 4,
        ..Limits::default()
    };
    let (out, mut up) = classify(&refs, &limits);
    let low = &out.taxonomy;
    let a = low.node_of(&class("A")).unwrap();
    let targets: Vec<_> = (0..MIN_CLASSES)
        .map(|i| low.node_of(&class(&format!("X{i}"))).unwrap() as u32)
        .collect();
    let run = |up: &Saturation, spent: usize, expected: bool| {
        let meter = Meter::new(None);
        let s = Scratch {
            limits: &limits,
            meter: &meter,
            work: Cell::new(0),
        };
        let rows = closure(low, false, &s).unwrap().unwrap();
        let mut cap = Cap::new(low.nodes().len(), &s).unwrap();
        cap.extras.fill(Some(Vec::new()));
        cap.extras[a] = Some(targets.clone());
        s.grow(vec_bytes(&targets)).unwrap();
        cap.bytes += vec_bytes(&targets);
        cap.count = 1;
        cap.open_rows = OpenRows {
            unsat: 0,
            satisfiable: 1,
            pairs: MIN_CLASSES,
        };
        s.work.set(spent);
        PROPOSAL_WORK.set(usize::MAX);
        let result = cap
            .fold_sat(up, low, &rows, &[], &[], false, false, false, None, &s)
            .unwrap();
        assert_eq!(PROPOSED.get(), expected);
        if spent != 0 {
            assert_eq!(result, None);
            assert_eq!(s.work.get(), ROW_WORK + 1);
        } else {
            assert!(result.is_some());
        }
        assert_eq!(meter.live(), closure_bytes(&rows) + cap.bytes);
        PROPOSAL_WORK.get()
    };
    let work = run(&up, 0, true);
    assert_eq!(run(&up, ROW_WORK - work - 1, false), ROW_WORK - 1);
    let ex = up.met_class_ex(class("A").as_str()).unwrap();
    up.worlds.insert(ex, (false, vec![ex; 4096]));
    let work = run(&up, 0, false);
    // Enough for the ordinary fold, but not even the first world search.
    // An unmetered linear lookup would incorrectly finish this fold.
    let left = low.nodes().len() + MIN_CLASSES + 64;
    assert_eq!(run(&up, ROW_WORK - work - left, false), ROW_WORK - left);
}
