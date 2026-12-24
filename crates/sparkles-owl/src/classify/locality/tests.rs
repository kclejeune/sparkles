use super::*;
use std::collections::BTreeSet;
use std::sync::Arc;

const ISLAND: &str = "SubClassOf(:A ObjectUnionOf(:B :C))
    SubClassOf(:B :D) SubClassOf(:C :D) SubClassOf(:X :A)";

fn ontology(body: &str, padding: usize) -> Vec<Axiom> {
    use std::fmt::Write;
    let mut text = format!(
        "Prefix(:=<urn:island:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology({body}"
    );
    for i in 0..padding {
        write!(text, " SubClassOf(:E{i} :Group)").unwrap();
    }
    text.push(')');
    crate::ofn_read::parse(&text)
        .unwrap()
        .axioms
        .into_iter()
        .collect()
}

fn class(n: &str) -> Class {
    Class::new(format!("urn:island:{n}"))
}

fn roles(s: &Saturation) -> BTreeSet<(String, bool, Vec<String>)> {
    let mut out = BTreeSet::new();
    assert_eq!(
        s.visit_property_hierarchy(true, &mut |p, b, ps| {
            let mut up: Vec<_> = ps.map(str::to_owned).collect();
            up.sort();
            out.insert((p.to_owned(), b, up));
            true
        }),
        Some(true)
    );
    out
}

fn classify(rows: &[&K], limits: &Limits) -> (Classification, Saturation) {
    let mut s = Saturation::new();
    let out = s.classify(rows, None, limits).unwrap();
    (out, s)
}

#[test]
fn named_projection_retires_cancelled_locality_rows_before_admission() {
    use crate::classify::numeric::tests::{
        take_watched_deallocations, watch_deallocation, watched_deallocations,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    let island = ontology(ISLAND, 80);
    let old: Vec<_> = island.iter().map(|a| &a.kind).collect();
    let (_, mut sat) = classify(
        &old,
        &Limits {
            threads: 1,
            ..Default::default()
        },
    );
    assert!(!sat.locality_rows.as_ref().unwrap().axioms.is_empty());

    let next = ontology(&format!("{ISLAND} ClassAssertion(:A :alice)"), 260);
    let rows: Vec<_> = next.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        bounds: true,
        threads: 1,
        ..Default::default()
    };
    let (cold, fresh) = classify(&rows, &limits);
    assert!(fresh.projected);
    let cancelled = Limits {
        cancelled: Some(Arc::new(|| true)),
        ..limits.clone()
    };
    assert!(matches!(
        sat.classify(&rows, None, &cancelled),
        Err(Error::Cancelled)
    ));
    let previous = sat.locality_rows.as_ref().unwrap();
    let cap = cold.stats.peak_memory;
    assert!(previous.bytes() > 0 && previous.bytes() < cap);
    let called = Arc::new(AtomicBool::new(false));
    let observed = called.clone();
    let tight = Limits {
        max_memory: Some(cap),
        charge: Some(Arc::new(move |_| {
            if !observed.swap(true, Ordering::Relaxed) {
                assert_eq!(
                    watched_deallocations(),
                    Some(1),
                    "retained rows overlap projection"
                );
            }
            true
        })),
        ..limits
    };
    watch_deallocation(
        previous.axioms.as_ptr() as usize,
        std::alloc::Layout::array::<K>(previous.axioms.capacity()).unwrap(),
    );
    let result = sat.classify(&rows, None, &tight);
    assert!(take_watched_deallocations().unwrap() > 0);
    let actual = result.unwrap();
    assert!(called.load(Ordering::Relaxed) && sat.projected);
    assert!(actual.stats.peak_memory <= cap);
    assert_eq!(actual.taxonomy, cold.taxonomy);
    assert_eq!(sat.realization(), fresh.realization());
}

#[test]
fn source_rows_and_query_surfaces_match_whole_dl() {
    let axioms = ontology(
        &format!(
            "{ISLAND}
        EquivalentClasses(:Alias :X) SubClassOf(:Empty owl:Nothing)
        SubObjectPropertyOf(:p :q) SubClassOf(:Y ObjectSomeValuesFrom(:p :X))
        SubClassOf(ObjectSomeValuesFrom(:q :D) :Result)
        Declaration(Class(:Unused))"
        ),
        80,
    );
    let mut rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    rows.push(rows[3]);
    let (reference, ordinary) = classify(
        &rows,
        &Limits {
            locality: false,
            threads: 1,
            ..Limits::default()
        },
    );
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            rows.reverse();
            let (out, sat) = classify(
                &rows,
                &Limits {
                    threads,
                    expansion,
                    strict: true,
                    ..Limits::default()
                },
            );
            assert!(out.stats.locality_rows > 0);
            assert!(out.complete && out.incomplete.is_empty());
            assert_eq!(out.consistency, reference.consistency);
            assert_eq!(out.taxonomy, reference.taxonomy);
            assert!(out.taxonomy.is_subclass(&class("X"), &class("D")));
            assert!(out.taxonomy.is_subclass(&class("Y"), &class("Result")));
            assert!(!out.taxonomy.is_subclass(&class("X"), &class("B")));
            assert!(!out.taxonomy.is_subclass(&class("E0"), &class("D")));
            for c in [
                class("X"),
                class("Empty"),
                class("Y"),
                class("Unused"),
                Class::thing(),
                Class::nothing(),
            ] {
                assert_eq!(sat.describe(&c), ordinary.describe(&c));
            }
            assert_eq!(roles(&sat), roles(&ordinary));
            assert_eq!(sat.realization(), ordinary.realization());
            assert_eq!(
                sat.visit_realization(&mut |_, _| panic!("no individuals")),
                Some(Some(true))
            );
        }
    }
}

#[test]
fn module_countermodels_extend_to_all_original_axioms() {
    // These GCIs are propositional at each element. Enumerating all valuations
    // is an exact independent oracle even for domains with more than one element.
    let axioms = ontology(&format!("{ISLAND} SubClassOf(:F :G)"), 0);
    let names = ["A", "B", "C", "D", "X", "F", "G"].map(class);
    let eval = |ax: &Axiom, mask: usize| {
        let has = |c: &C| {
            let i = names.iter().position(|n| Some(n) == c.as_class()).unwrap();
            mask & (1 << i) != 0
        };
        match &ax.kind {
            K::SubClassOf(a, C::ObjectUnionOf(bs)) => !has(a) || bs.iter().any(has),
            K::SubClassOf(a, b) => !has(a) || has(b),
            _ => true,
        }
    };
    for (i, source) in names.iter().enumerate() {
        let module = crate::transform::bottom_module(&axioms, [source]);
        let mut signature = 1 << i;
        for ax in &module {
            visit_axiom_entities(&ax.kind, &mut |e| {
                if let EntityRef::Class(c) = e {
                    signature |= 1 << names.iter().position(|n| n == c).unwrap();
                }
                Ok::<(), ()>(())
            })
            .unwrap();
        }
        for mask in 0..1 << names.len() {
            if module.iter().all(|a| eval(a, mask)) {
                let extension = mask & signature;
                assert!(axioms.iter().all(|a| eval(a, extension)));
                assert_eq!(extension & (1 << i), mask & (1 << i));
            }
        }
    }
}

#[test]
fn edits_reextract_sources_and_remove_old_consequences() {
    let main = ontology(ISLAND, 72);
    let bridge = ontology("SubClassOf(:New :X)", 0);
    let assert_edge = ontology("SubClassOf(:A :D)", 0);
    let union = main.iter().find(|a| trigger(&a.kind)).unwrap();
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut kept = Classifier::new();
    kept.add(&main);
    let mut original: Vec<_> = main.iter().collect();
    for (add, batch) in [
        (true, &[][..]),
        (true, bridge.as_slice()),
        (true, assert_edge.as_slice()),
        (false, assert_edge.as_slice()),
        (false, bridge.as_slice()),
        (false, std::slice::from_ref(union)),
        (true, bridge.as_slice()),
        (false, bridge.as_slice()),
        (true, std::slice::from_ref(union)),
    ] {
        if add {
            kept.add(batch);
            original.extend(batch);
        } else {
            kept.remove(batch);
            original.retain(|a| !batch.contains(a));
        }
        let out = kept.classify(&limits).unwrap();
        let rows: Vec<_> = original.iter().map(|a| &a.kind).collect();
        let (reference, _) = classify(
            &rows,
            &Limits {
                locality: false,
                ..limits.clone()
            },
        );
        assert_eq!(out.taxonomy, reference.taxonomy);
        assert_eq!(out.stats.locality_rows > 0, rows.iter().any(|r| trigger(r)));
        assert_eq!(out.complete, reference.complete);
    }
}

#[test]
fn global_rows_fallbacks_and_retry() {
    for (extra, expected) in [
        ("SubClassOf(owl:Thing owl:Nothing)", false),
        ("SubClassOf(owl:Thing :D)", true),
        ("ClassAssertion(owl:Nothing :a)", false),
        ("Declaration(NamedIndividual(:X))", true),
    ] {
        let axioms = ontology(&format!("{ISLAND} {extra}"), 64);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let (out, _) = classify(&rows, &Limits::default());
        let (reference, _) = classify(
            &rows,
            &Limits {
                locality: false,
                ..Limits::default()
            },
        );
        assert_eq!(out.taxonomy, reference.taxonomy);
        assert_eq!(out.consistent, expected);
        if extra.contains("Individual") || extra.contains("Assertion") {
            assert_eq!(out.stats.locality_rows, 0);
        }
    }
    let axioms = ontology(ISLAND, 64);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, mut sat) = classify(&rows, &Limits::default());
    assert!(reference.stats.locality_rows > 0);
    for limits in [
        Limits {
            coverage_work: Some(1),
            ..Limits::default()
        },
        Limits {
            partial: true,
            ..Limits::default()
        },
    ] {
        let out = sat.classify(&rows, None, &limits).unwrap();
        assert_eq!(out.stats.locality_rows, 0);
        assert_eq!(out.taxonomy, reference.taxonomy);
    }
    let cancelled = Limits {
        cancelled: Some(Arc::new(|| true)),
        ..Limits::default()
    };
    assert!(matches!(
        sat.classify(&rows, None, &cancelled),
        Err(Error::Cancelled)
    ));
    assert!(sat.describe(&class("X")).is_none());
    assert_eq!(
        sat.classify(&rows, None, &Limits::default())
            .unwrap()
            .taxonomy,
        reference.taxonomy
    );
}

#[test]
fn admitted_extraction_refusals_release_scratch() {
    let axioms = ontology(ISLAND, 128);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let sources = [class("X"), class("A"), class("E0")];
    let sources = sources.each_ref();
    for cap in [0, 2048, 16384] {
        let accept = |n| n <= cap;
        let meter = Meter::new(Some(&accept));
        let result = source_modules(
            &rows,
            &sources,
            trigger,
            SourceModuleLimits {
                work: 10000,
                rows: 32,
            },
            &mut 0,
            &|| false,
            &meter,
        );
        assert!(matches!(result, Err(Stopped::Memory)));
        assert_eq!(meter.mark(), 0);
        assert!(meter.peak() <= cap);
    }
}

#[test]
fn global_disjunction_uses_only_the_island_for_dl() {
    let axioms = ontology(
        "SubClassOf(owl:Thing ObjectUnionOf(:B :C))
        SubClassOf(:B :D) SubClassOf(:C :D) SubClassOf(:Alias :Group)",
        1024,
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    for (threads, expansion) in [(1, Expansion::Cautious), (4, Expansion::Eager)] {
        let limits = Limits {
            threads,
            expansion,
            ..Limits::default()
        };
        let (reference, _) = classify(
            &rows,
            &Limits {
                locality: false,
                ..limits.clone()
            },
        );
        let (answer, _) = classify(&rows, &limits);
        assert_eq!(answer.taxonomy, reference.taxonomy);
        assert_eq!(answer.stats.outside_el, reference.stats.outside_el);
        assert!(answer.complete && reference.complete);
        assert_eq!(answer.stats.locality_rows, 3);
        assert!(answer.stats.dl_work < reference.stats.dl_work);
        assert!(answer.taxonomy.is_subclass(&class("E1"), &class("D")));
        assert!(!answer.taxonomy.is_subclass(&class("E1"), &class("Alias")));
    }
}

#[test]
fn branching_source_cannot_be_eliminated_as_an_alias() {
    let axioms = ontology(
        "EquivalentClasses(:A ObjectUnionOf(:B :C))
        SubClassOf(:X :A) SubClassOf(:X :S)
        DisjointClasses(:S :B) DisjointClasses(:S :C)",
        96,
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, _) = classify(
        &rows,
        &Limits {
            locality: false,
            ..Limits::default()
        },
    );
    let (out, _) = classify(&rows, &Limits::default());
    assert_eq!(out.taxonomy, reference.taxonomy);
    assert!(out.stats.locality_rows > 0);
    assert!(out.taxonomy.is_subclass(&class("X"), &Class::nothing()));
}

#[test]
fn failed_module_counts_work_and_keeps_original_coverage() {
    let axioms = ontology(ISLAND, 72);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        dl_work: Some(1),
        dl_attempt_work: Some(1),
        ..Limits::default()
    };
    let (ordinary, original) = classify(
        &rows,
        &Limits {
            locality: false,
            ..limits.clone()
        },
    );
    let (out, sat) = classify(&rows, &limits);
    assert_eq!(out.stats.locality_rows, 0);
    assert!(out.stats.locality_discarded_dl_work > 0);
    assert_eq!(out.taxonomy, ordinary.taxonomy);
    assert_eq!(out.consistency, ordinary.consistency);
    assert_eq!(out.incomplete, ordinary.incomplete);
    assert_eq!(sat.excluded(), original.excluded());
}

#[test]
fn parent_refusals_and_mid_extraction_cancellation_leave_a_retryable_state() {
    let axioms = ontology(ISLAND, 256);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let calls = Arc::new(AtomicUsize::new(0));
    let charge = calls.clone();
    let limits = Limits {
        threads: 1,
        charge: Some(Arc::new(move |_| {
            charge.fetch_add(1, Ordering::Relaxed);
            true
        })),
        ..Limits::default()
    };
    let (reference, _) = classify(&rows, &limits);
    let grants = calls.load(Ordering::Relaxed);
    assert!(grants > 3);
    for refuse in [0, grants / 2, grants - 1] {
        let attempts = AtomicUsize::new(0);
        let mut sat = Saturation::new();
        let limits = Limits {
            charge: Some(Arc::new(move |_| {
                attempts.fetch_add(1, Ordering::Relaxed) != refuse
            })),
            ..limits.clone()
        };
        match sat.classify(&rows, None, &limits) {
            Ok(out) => {
                assert_eq!(out.taxonomy, reference.taxonomy);
                assert_eq!(out.complete, reference.complete);
            }
            Err(Error::Memory { .. }) => assert!(sat.describe(&class("X")).is_none()),
            Err(e) => panic!("unexpected refusal {e:?}"),
        }
        let out = sat.classify(&rows, None, &Limits::default()).unwrap();
        assert_eq!(out.taxonomy, reference.taxonomy);
    }
    // Cross the extractor's 4,096-row poll in the index count, index build,
    // membership scan and finally the empty-signature extraction.
    let rows = rows.repeat(20);
    let polls = AtomicUsize::new(0);
    let stop = || polls.fetch_add(1, Ordering::Relaxed) >= 3;
    let meter = Meter::new(None);
    let source = class("X");
    assert!(matches!(
        source_modules(
            &rows,
            &[&source],
            trigger,
            SourceModuleLimits {
                work: 100_000,
                rows: 32
            },
            &mut 0,
            &stop,
            &meter
        ),
        Err(Stopped::Caller)
    ));
    assert_eq!(meter.mark(), 0);
}

#[test]
fn padded_reference_islands_match_both_reasoners() {
    use super::super::differential_tests::{oracle_store, reference_with_consistency};
    use std::fmt::Write;

    let padding = ontology("", 96);
    let mut extra_edges = String::new();
    for ax in &padding {
        let K::SubClassOf(C::Class(a), C::Class(b)) = &ax.kind else {
            unreachable!()
        };
        writeln!(extra_edges, "SubClassOf(<{}> <{}>)", a.as_str(), b.as_str()).unwrap();
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for rel in [
        "dl603/hand-union-cases.ofn",
        "dl603/hand-union-unsat.ofn",
        "dl712/hand-inverse-back.ofn",
        "dl712/hand-negative-exist.ofn",
    ] {
        let case = root.join(rel);
        let doc = crate::ofn_read::parse(&std::fs::read_to_string(&case).unwrap()).unwrap();
        let rows: Vec<_> = doc.axioms.iter().chain(&padding).map(|a| &a.kind).collect();
        let mut names = BTreeSet::from([Class::thing(), Class::nothing()]);
        for ax in &rows {
            visit_axiom_entities(ax, &mut |e| {
                if let EntityRef::Class(c) = e {
                    names.insert(c.clone());
                }
                Ok::<(), ()>(())
            })
            .unwrap();
        }
        let iris = names.iter().map(|c| c.as_str().to_owned()).collect();
        for (threads, expansion) in [(1, Expansion::Cautious), (4, Expansion::Eager)] {
            let (out, _) = classify(
                &rows,
                &Limits {
                    threads,
                    expansion,
                    ..Limits::default()
                },
            );
            assert!(out.complete && out.stats.locality_rows > 0, "{rel}");
            assert_eq!(
                out.taxonomy
                    .nodes()
                    .iter()
                    .flat_map(|n| n.classes.iter().cloned())
                    .collect::<BTreeSet<_>>(),
                names
            );
            let mut got = BTreeSet::new();
            for a in &names {
                for b in &names {
                    if out.taxonomy.is_subclass(a, b) {
                        got.insert((a.as_str().to_owned(), b.as_str().to_owned()));
                    }
                }
            }
            for engine in ["hermit", "konclude"] {
                // Disjoint fresh leaf names extend any model of the oracle input.
                let mut reference = oracle_store::require_oracle_string(&case, engine).unwrap();
                reference.push('\n');
                reference.push_str(&extra_edges);
                let (want, inconsistent) = reference_with_consistency(&reference, &iris);
                assert_eq!(out.consistent, !inconsistent, "{rel} {engine}");
                assert_eq!(got, want, "{rel} {engine}");
            }
        }
    }
}
