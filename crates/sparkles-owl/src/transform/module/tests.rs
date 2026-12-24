use super::*;

/// The axioms of a functional-style body over the prefix `:`, and those of them that the
/// lines marked `#out` hold, which stand for the axioms a run left out.
fn read(body: &str) -> (Vec<AxiomKind>, Vec<AxiomKind>) {
    let mut kept = String::new();
    let mut out = String::new();
    for line in body.lines() {
        match line.trim().strip_suffix("#out") {
            Some(l) => {
                kept.push_str(l);
                kept.push('\n');
                out.push_str(l);
                out.push('\n');
            }
            None => {
                kept.push_str(line);
                kept.push('\n');
            }
        }
    }
    let doc = |b: &str| {
        crate::ofn_read::parse(&format!(
            "Prefix(:=<http://e/#>)\nOntology(<http://e/o>\n{b}\n)"
        ))
        .unwrap()
        .axioms
        .into_iter()
        .map(|a| a.kind)
        .collect::<Vec<_>>()
    };
    (doc(&kept), doc(&out))
}

fn cov(body: &str, classes: &[&str]) -> Coverage {
    let (all, out) = read(body);
    let all: Vec<&AxiomKind> = all.iter().collect();
    let out: Vec<&AxiomKind> = out.iter().collect();
    let classes: Vec<Class> = classes
        .iter()
        .map(|c| Class::new(format!("http://e/#{c}")))
        .collect();
    coverage(&all, &out, true, classes.iter(), usize::MAX, &|| false).unwrap()
}

fn names(c: &Coverage) -> Vec<String> {
    c.incomplete
        .iter()
        .map(|c| c.as_str().trim_start_matches("http://e/#").to_string())
        .collect()
}

const IRL1: &str = "
SubObjectPropertyOf(:r :s)
SubClassOf(:K ObjectSomeValuesFrom(:r :S))
SubClassOf(:S ObjectUnionOf(:D1 :D2)) #out
SubClassOf(:D1 ObjectAllValuesFrom(ObjectInverseOf(:s) :Ans))
SubClassOf(:D2 ObjectAllValuesFrom(ObjectInverseOf(:s) :Ans))
ClassAssertion(:K :a)
";

#[test]
fn an_assertion_that_reaches_a_left_out_axiom_leaves_the_other_classes_complete() {
    // the bottom module of the empty signature holds every axiom through K(a), the top
    // module holds none, and the terminology's modules decide the classes
    let c = cov(IRL1, &["K", "S", "D1", "D2", "Ans"]);
    assert!(c.consistency_known);
    assert_eq!(names(&c), ["K", "S"]);
}

#[test]
fn a_nominal_turns_the_terminology_layer_off() {
    let c = cov(
        "
SubClassOf(:A ObjectSomeValuesFrom(:r :C))
SubClassOf(:A ObjectAllValuesFrom(:r :D))
SubClassOf(ObjectIntersectionOf(:C :D) ObjectUnionOf(:E :F)) #out
SubClassOf(:E :G)
SubClassOf(:F :G)
SubClassOf(ObjectSomeValuesFrom(:r :G) :H)
SubClassOf(:A ObjectSomeValuesFrom(:s ObjectOneOf(:u)))
",
        &["A", "C", "D", "E", "F", "G", "H"],
    );
    assert!(c.consistency_known);
    assert_eq!(names(&c), ["A"]);
    // with a nominal reached from an assertion, the assertion's module decides
    let c = cov(
        "
SubClassOf(:C ObjectOneOf(:a))
ClassAssertion(:E :a)
SubClassOf(:E ObjectUnionOf(:D1 :D2)) #out
SubClassOf(:D1 :D)
SubClassOf(:D2 :D)
",
        &["C", "D", "D1", "D2", "E"],
    );
    assert_eq!(names(&c), ["C", "D", "D1", "D2", "E"]);
}

#[test]
fn the_universal_property_turns_the_terminology_layer_off() {
    let c = cov(
        "
ClassAssertion(:E :a)
SubClassOf(:E ObjectUnionOf(:D1 :D2)) #out
SubClassOf(:D1 :D)
SubClassOf(:D2 :D)
SubClassOf(ObjectSomeValuesFrom(owl:topObjectProperty :D) :G)
SubClassOf(:C :X)
",
        &["C", "D", "E", "G", "X"],
    );
    assert_eq!(names(&c), ["C", "D", "E", "G", "X"]);
}

#[test]
fn a_left_out_axiom_that_can_make_the_ontology_inconsistent_leaves_it_unknown() {
    let c = cov(
        "
ClassAssertion(:A :a)
SubClassOf(:A ObjectUnionOf(:B :C)) #out
SubClassOf(:B owl:Nothing)
SubClassOf(:C owl:Nothing)
SubClassOf(:X :Y)
",
        &["A", "B", "C", "X", "Y"],
    );
    assert!(!c.consistency_known);
    assert_eq!(names(&c), ["A", "B", "C", "X", "Y"]);
}

#[test]
fn an_inconsistent_run_is_complete() {
    let (all, out) = read("SubClassOf(:A ObjectUnionOf(:B :C)) #out");
    let all: Vec<&AxiomKind> = all.iter().collect();
    let out: Vec<&AxiomKind> = out.iter().collect();
    let a = Class::new("http://e/#A");
    let c = coverage(&all, &out, false, [&a], usize::MAX, &|| false).unwrap();
    assert!(c.consistency_known && c.incomplete.is_empty());
}

#[test]
fn a_left_out_axiom_that_is_not_given_leaves_everything_unknown() {
    let (all, _) = read("SubClassOf(:A :B)");
    let (_, out) = read("SubClassOf(:A ObjectUnionOf(:B :C)) #out");
    let all: Vec<&AxiomKind> = all.iter().collect();
    let out: Vec<&AxiomKind> = out.iter().collect();
    let a = Class::new("http://e/#A");
    let c = coverage(&all, &out, true, [&a], usize::MAX, &|| false).unwrap();
    assert!(!c.consistency_known);
    assert_eq!(c.incomplete, [a]);
}

#[test]
fn a_global_left_out_axiom_reaches_every_class() {
    let c = cov(
        "
SubClassOf(owl:Thing ObjectUnionOf(:B :C)) #out
SubClassOf(:X :Y)
",
        &["B", "C", "X", "Y"],
    );
    // owl:Thing ⊑ B ⊔ C is in the bottom module of the empty signature, and is
    // top-local, so the consistency is known but every class is incomplete
    assert!(c.consistency_known);
    assert_eq!(names(&c), ["B", "C", "X", "Y"]);
}

#[test]
fn a_clean_module_marks_its_classes_complete_and_a_dirty_one_its_users() {
    let c = cov(
        "
SubClassOf(:A :B)
SubClassOf(:B :C)
SubClassOf(:C ObjectUnionOf(:D :E)) #out
SubClassOf(:X :B)
SubClassOf(:P :Q)
",
        &["A", "B", "C", "D", "E", "P", "Q", "X"],
    );
    assert_eq!(names(&c), ["A", "B", "C", "X"]);
}

/// The bottom-locality rules for keys and disjoint unions, which an earlier version
/// called local whatever their signature.
#[test]
fn keys_and_disjoint_unions_of_everything_are_not_local() {
    // a key over a class in the signature can make named individuals equal
    let c = cov(
        "
HasKey(:A (:p) ()) #out
SubClassOf(:A :B)
",
        &["A", "B"],
    );
    // the key is local for the empty signature, so the consistency is known, and it
    // is on the assertion side of the terminology layer, which leaves A complete
    assert!(c.consistency_known);
    assert!(names(&c).is_empty(), "{c:?}");
    let s = |names: &[&str]| -> FxHashSet<String> {
        names.iter().map(|n| format!("http://e/#{n}")).collect()
    };
    let (key, _) = read("HasKey(:A (:p) ())");
    let sig = s(&["A", "p"]);
    let has = |iri: &str| sig.contains(iri);
    assert!(!bottom_local(&key[0], &Sig(&has)));
    let a = s(&["A"]);
    let only_a = |iri: &str| a.contains(iri);
    assert!(bottom_local(&key[0], &Sig(&only_a)));
    let (union, _) = read("DisjointUnion(owl:Thing :B :C)");
    let none = |_: &str| false;
    assert!(!bottom_local(&union[0], &Sig(&none)));
    let (union, _) = read("DisjointUnion(:A :B :C)");
    assert!(bottom_local(&union[0], &Sig(&none)));
}

#[test]
fn top_locality_keeps_what_every_pair_and_everything_break() {
    let none = |_: &str| false;
    let s = Sig(&none);
    let local = |body: &str| {
        let (k, _) = read(body);
        top_local(&k[0], &s)
    };
    assert!(local("SubClassOf(:A ObjectSomeValuesFrom(:r :B))"));
    assert!(local("ClassAssertion(:A :a)"));
    assert!(local("ObjectPropertyAssertion(:r :a :b)"));
    assert!(!local("SubClassOf(:A owl:Nothing)"));
    assert!(!local("SubClassOf(:A ObjectComplementOf(:B))"));
    assert!(!local("DisjointClasses(:A :B)"));
    assert!(!local("FunctionalObjectProperty(:r)"));
    assert!(!local("IrreflexiveObjectProperty(:r)"));
    assert!(!local("SubClassOf(:A ObjectMinCardinality(2 :r))"));
    assert!(!local(
        "SubClassOf(:A ObjectSomeValuesFrom(owl:bottomObjectProperty :B))"
    ));
    // the universal data property gives every element every value, which an ill-typed
    // literal does not have
    assert!(local("DataPropertyAssertion(:d :a \"x\")"));
    assert!(local("DataPropertyAssertion(:d :a \"x\"@en)"));
    assert!(!local(
        "DataPropertyAssertion(:d :a \"x\"^^<http://www.w3.org/2001/XMLSchema#integer>)"
    ));
    assert!(!local("NegativeObjectPropertyAssertion(:r :a :b)"));
    assert!(!local("DifferentIndividuals(:a :b)"));
}

#[test]
fn past_its_bound_the_pass_leaves_the_undecided_classes_incomplete() {
    let (all, out) = read(IRL1);
    let all: Vec<&AxiomKind> = all.iter().collect();
    let out: Vec<&AxiomKind> = out.iter().collect();
    let classes: Vec<Class> = ["Ans", "D1", "D2", "K", "S"]
        .iter()
        .map(|c| Class::new(format!("http://e/#{c}")))
        .collect();
    for budget in 0..64 {
        let c = coverage(&all, &out, true, classes.iter(), budget, &|| false).unwrap();
        // whatever the bound, the classes called complete are a subset of the exact ones
        let exact = ["Ans", "D1", "D2"];
        for k in &classes {
            if !c.incomplete.contains(k) {
                assert!(
                    exact.iter().any(|e| k.as_str().ends_with(e)),
                    "{budget}: {k:?} called complete"
                );
            }
        }
        if c.over_budget {
            assert!(c.incomplete.len() >= 2, "{budget}: {c:?}");
        }
    }
    let c = coverage(&all, &out, true, classes.iter(), 0, &|| false).unwrap();
    assert!(c.over_budget && !c.consistency_known && c.incomplete.len() == 5);
    // a caller's stop ends the pass with an error
    let many: Vec<AxiomKind> = (0..10_000)
        .map(|i| {
            AxiomKind::SubClassOf(
                Class::new(format!("http://e/#A{i}")).into(),
                Class::new(format!("http://e/#A{}", i + 1)).into(),
            )
        })
        .collect();
    let mut with: Vec<&AxiomKind> = many.iter().collect();
    with.extend(all.iter().copied());
    assert_eq!(
        coverage(&with, &out, true, classes.iter(), usize::MAX, &|| true),
        Err(Stopped::Caller)
    );
}

/// The extraction with its triggers, its necessary conditions and its frozen base gives
/// the bottom module that a plain fixpoint over every axiom gives, for every class of the
/// 640 cases of roadmap item 603, over the whole ontology and over the terminology alone.
#[test]
fn the_fast_extraction_is_the_plain_fixpoint() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dl603");
    let mut cases: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".ofn") && n.matches('.').count() == 1)
        })
        .collect();
    cases.sort();
    assert_eq!(cases.len(), 640);
    let mut compared = 0usize;
    for case in &cases {
        let doc = crate::ofn_read::parse(&std::fs::read_to_string(case).unwrap()).unwrap();
        let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        let ix = Index::new(&kinds);
        let mask = ix.terminology_gate(&|| false).unwrap();
        let mut classes: Vec<&str> = ix
            .names
            .iter()
            .map(|n| n.as_str())
            .filter(|n| doc.axioms.iter().any(|a| matches!(&a.kind, AxiomKind::Declaration(Entity::Class(c)) if c.as_str() == *n)))
            .collect();
        classes.sort();
        for include in [None, mask.as_ref()] {
            let mut base = Extraction::new(&ix, Mode::Bottom, include, None);
            base.extend(&[], &mut |_| Step::Go, &mut |_| Step::Go);
            base.freeze();
            for c in &classes {
                let id = ix.id(c).unwrap();
                base.begin();
                base.extend(&[id], &mut |_| Step::Go, &mut |_| Step::Go);
                let fast: Vec<usize> = (0..ix.axioms.len())
                    .filter(|&j| base.in_module(j))
                    .collect();
                // the plain fixpoint: every axiom checked again until none enters
                let mut sig: FxHashSet<String> = FxHashSet::from_iter([c.to_string()]);
                let mut taken = vec![false; ix.axioms.len()];
                loop {
                    let mut grew = false;
                    for j in 0..ix.axioms.len() {
                        if taken[j] || include.is_some_and(|m| !m[j]) {
                            continue;
                        }
                        let has = |iri: &str| sig.contains(iri);
                        if !bottom_local(ix.axioms[j], &Sig(&has)) {
                            taken[j] = true;
                            grew = true;
                            for &e in &ix.sigs[j] {
                                sig.insert(ix.names[e as usize].clone());
                            }
                        }
                    }
                    if !grew {
                        break;
                    }
                }
                let plain: Vec<usize> = (0..ix.axioms.len()).filter(|&j| taken[j]).collect();
                assert_eq!(
                    fast,
                    plain,
                    "{}: {c}, terminology {}",
                    case.display(),
                    include.is_some()
                );
                compared += 1;
            }
        }
    }
    assert!(compared > 5000, "{compared}");
}

/// The extractions' locality rules read the verdict on each axiom's literals that the
/// index found once, and never check a literal again: a verdict written over the index's
/// decides the rules both ways.
#[test]
fn the_locality_rules_read_the_literal_verdict_of_the_index() {
    let (k, _) = read(
        "NegativeDataPropertyAssertion(:d :x \"seven\"^^<http://www.w3.org/2001/XMLSchema#integer>)
         NegativeDataPropertyAssertion(:d :x \"7\"^^<http://www.w3.org/2001/XMLSchema#integer>)
         DataPropertyAssertion(:d :x \"7\"^^<http://www.w3.org/2001/XMLSchema#integer>)
         DataPropertyAssertion(:d :x \"seven\"^^<http://www.w3.org/2001/XMLSchema#integer>)",
    );
    let kinds: Vec<&AxiomKind> = k.iter().collect();
    let mut ix = Index::new(&kinds);
    let ill = Lits {
        ill: true,
        typed: false,
    };
    assert_eq!(
        ix.lits,
        [
            ill,
            Lits::default(),
            Lits {
                ill: false,
                typed: true
            },
            ill
        ]
    );
    // with the property outside the signature, a negative assertion is bottom-local
    // unless its literal is ill-typed, and an assertion is top-local only when its
    // literal is typed
    let local = |ix: &Index<'_>| {
        let bottom = Extraction::new(ix, Mode::Bottom, None, None);
        let top = Extraction::new(ix, Mode::Top, None, None);
        [bottom.local(0), bottom.local(1), top.local(2), top.local(3)]
    };
    assert_eq!(local(&ix), [false, true, true, false]);
    // verdicts written over the index's decide the rules, so the rules check no literal
    ix.lits.swap(0, 1);
    ix.lits.swap(2, 3);
    assert_eq!(local(&ix), [true, false, false, true]);
}

#[test]
fn an_ill_typed_literal_is_never_local() {
    let none = |_: &str| false;
    let s = Sig(&none);
    let (k, _) = read(
        "NegativeDataPropertyAssertion(:d :x \"seven\"^^<http://www.w3.org/2001/XMLSchema#integer>)
         SubClassOf(:A DataHasValue(:d \"seven\"^^<http://www.w3.org/2001/XMLSchema#integer>))
         NegativeDataPropertyAssertion(:d :x \"7\"^^<http://www.w3.org/2001/XMLSchema#integer>)",
    );
    assert!(!bottom_local(&k[0], &s) && !top_local(&k[0], &s));
    assert!(!bottom_local(&k[1], &s) && !top_local(&k[1], &s));
    assert!(bottom_local(&k[2], &s));
    // a language-tagged literal outside the XML characters has no value either
    let bad = AxiomKind::DataPropertyAssertion(
        DataProperty::new("http://e/#d"),
        Individual::Named(NamedIndividual::new("http://e/#x")),
        Literal::lang("a\u{0}b", "en").unwrap(),
    );
    assert!(!top_local(&bad, &s));
}

#[test]
fn repeated_disjointness_locality_counts_occurrences() {
    let (k, _) = read(
        "DisjointClasses(:A :A)
         DisjointObjectProperties(:p :p)
         DisjointDataProperties(:d :d)",
    );
    let only_b = |name: &str| name == "http://e/#B";
    let only_a = |name: &str| name == "http://e/#A";
    let only_p = |name: &str| name == "http://e/#p";
    let only_d = |name: &str| name == "http://e/#d";

    // DisjointClasses(:A :A): bottom-local for {:B} (:A = ⊥), non-bottom-local for {:A},
    // non-top-local for {:B} (:A = ⊤ gives ⊤ ⊓ ⊤ ⊑ ⊥, false).
    assert!(bottom_local(&k[0], &Sig(&only_b)));
    assert!(!bottom_local(&k[0], &Sig(&only_a)));
    assert!(!top_local(&k[0], &Sig(&only_b)));

    // DisjointObjectProperties(:p :p): bottom-local for {:B}, non-bottom-local for {:p},
    // non-top-local for {:B}.
    assert!(bottom_local(&k[1], &Sig(&only_b)));
    assert!(!bottom_local(&k[1], &Sig(&only_p)));
    assert!(!top_local(&k[1], &Sig(&only_b)));

    // DisjointDataProperties(:d :d): bottom-local for {:B}, non-bottom-local for {:d},
    // non-top-local for {:B}.
    assert!(bottom_local(&k[2], &Sig(&only_b)));
    assert!(!bottom_local(&k[2], &Sig(&only_d)));
    assert!(!top_local(&k[2], &Sig(&only_b)));
}

#[test]
fn star_module_refs_narrows_below_bottom_and_respects_stop_and_memory() {
    // :Unrelated is a top-local tautology once outside the seed, whereas :A -> :B -> :C
    // and the nominal assertion :a in :C stay in the star module for {:A, :C}.
    let (k, _) = read(
        "SubClassOf(:A :B)
         SubClassOf(:B :C)
         SubClassOf(:C ObjectOneOf(:a :b))
         ClassAssertion(:C :a)
         SubClassOf(:TopSub owl:Thing)
         SubClassOf(owl:Thing :UnrelatedTop)
         SubClassOf(:UnrelatedLeaf :UnrelatedTop)",
    );
    let kinds: Vec<&AxiomKind> = k.iter().collect();
    let c_a = Class::new("http://e/#A");
    let c_c = Class::new("http://e/#C");
    let seed = [&c_a, &c_c];
    let never = || false;
    let open = Meter::new(None);

    let bottom = bottom_module_refs(&kinds, &seed, &never, &open)
        .unwrap()
        .unwrap();
    let star = star_module_refs(&kinds, &seed, &never, &open)
        .unwrap()
        .unwrap();

    // Every axiom in the star module is in the bottom module, and the star module drops
    // top-local axioms like SubClassOf(owl:Thing :UnrelatedTop) that bottom locality keeps.
    assert!(
        star.len() < bottom.len(),
        "star ({}) should narrow bottom ({})",
        star.len(),
        bottom.len()
    );
    for ax in &star {
        assert!(bottom.contains(ax));
    }
    // The axioms connecting :A, :B, :C and :a remain in the star module.
    assert!(star.contains(&&k[0]));
    assert!(star.contains(&&k[1]));
    assert!(star.contains(&&k[2]));
    assert!(star.contains(&&k[3]));
    assert!(!star.contains(&&k[5]));

    // Cancellation and memory refusal stop extraction.
    let always = || true;
    let refuse = |_: usize| false;
    let tight = Meter::new(Some(&refuse));
    assert_eq!(
        star_module_refs(&kinds, &seed, &never, &tight),
        Err(Stopped::Memory)
    );
    let many: Vec<&AxiomKind> = std::iter::repeat_n(&k[0], 10_000).collect();
    assert_eq!(
        star_module_refs(&many, &seed, &always, &open),
        Err(Stopped::Caller)
    );
}

#[test]
fn star_module_local_adj_memory_refusal_leaks_zero_bytes() {
    use std::fmt::Write;
    let mut body = String::from("SubClassOf(:Seed :C0) ");
    for i in 0..200 {
        write!(body, "SubClassOf(:C{i} :C{}) ", i + 1).unwrap();
    }
    let (k, _) = read(&body);
    let kinds: Vec<&AxiomKind> = k.iter().collect();
    let never = || false;
    let open = Meter::new(None);
    let mut loc = LocalityIndex::build(&kinds, &never, &open).unwrap();
    let index_live = open.live();

    let seed = ["http://e/#Seed"];
    let mut full = loc
        .star_module_iris(&seed, None, &never, &open)
        .unwrap()
        .unwrap();
    let extract_peak = open.peak();
    full.free(&open);
    assert_eq!(open.live(), index_live);
    assert!(extract_peak > index_live + 1024);

    // Sweep caps between index_live and extract_peak so `local_adj` hash-table growth
    // refuses mid-pass and must free all scratch bytes cleanly.
    let mut refused = 0usize;
    let delta = extract_peak - index_live;
    for frac in [1, 2, 4, 8, 16] {
        let cap = index_live + (delta * frac) / 20;
        let admit = move |bytes: usize| bytes <= cap;
        let meter = Meter::new_with_live(Some(&admit), index_live);
        match loc.star_module_iris(&seed, None, &never, &meter) {
            Err(Stopped::Memory) => {
                refused += 1;
                assert_eq!(
                    meter.live(),
                    index_live,
                    "star_module_iris leaked local_adj bytes at cap {cap}"
                );
            }
            Ok(Some(mut m)) => {
                m.free(&meter);
                assert_eq!(meter.live(), index_live);
            }
            Ok(None) => assert_eq!(meter.live(), index_live),
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert!(
        refused >= 2,
        "expected local_adj caps to trigger memory refusal"
    );
    loc.free(&open);
    assert_eq!(open.live(), 0);
}

#[test]
fn locality_extraction_polls_every_32_steps_including_rejected_postings() {
    use std::cell::Cell;
    use std::fmt::Write;
    let mut body = String::from("SubClassOf(:Seed :Hub) ");
    for i in 0..96 {
        write!(body, "SubClassOf(:Hub :Leaf{i}) ").unwrap();
    }
    let (k, _) = read(&body);
    let kinds: Vec<&AxiomKind> = k.iter().collect();
    let never = || false;
    let meter = Meter::new(None);
    let mut loc = LocalityIndex::build(&kinds, &never, &meter).unwrap();
    let index_live = meter.live();

    // Even with only 97 axioms (well below the old 4,096 cadence), polling every 32 steps
    // triggers cancellation promptly and leaks zero bytes.
    let polls = Cell::new(0usize);
    let cancel_after_one = || {
        let n = polls.get() + 1;
        polls.set(n);
        n >= 2
    };
    let res = loc.star_module_iris(&["http://e/#Seed"], None, &cancel_after_one, &meter);
    assert!(
        matches!(res, Err(Stopped::Caller)),
        "expected cancellation at 32-step cadence"
    );
    assert!(polls.get() >= 2);
    assert_eq!(meter.live(), index_live);

    // Rejected postings (inactive axioms in a global posting list) also count toward the
    // 32-step poll cadence: mark only axiom 0 active in a >16_384-entry slice so
    // `use_local_adj` is false and `:Hub`'s 96 inactive postings are all rejected.
    let big_active: Vec<u32> = vec![0; 16_385];
    let hub_id = loc.ix.id("http://e/#Hub").unwrap();
    let mut out_axioms = Vec::new();
    let mut out_sig = Vec::new();

    let mut count_polls = |seed_ids: &[u32]| {
        let count = Cell::new(0usize);
        let cb = || {
            count.set(count.get() + 1);
            false
        };
        let work = Work::new(100_000, &cb, &meter);
        let ok = loc
            .extract_pass(
                Mode::Top,
                seed_ids,
                Some(&big_active),
                &mut out_axioms,
                &mut out_sig,
                &work,
            )
            .unwrap();
        assert!(ok);
        count.get()
    };
    let baseline_polls = count_polls(&[]);
    let with_rejected_polls = count_polls(&[hub_id]);
    assert!(
        with_rejected_polls >= baseline_polls + 3,
        "96 rejected postings must add >= 3 polls at 32-step cadence (baseline={baseline_polls}, with_rejected={with_rejected_polls})"
    );

    // Cancelling right after `baseline_polls` must halt during the rejected-posting scan.
    let rej_polls = Cell::new(0usize);
    let cancel_in_rejected = || {
        let n = rej_polls.get() + 1;
        rej_polls.set(n);
        n > baseline_polls
    };
    let work = Work::new(100_000, &cancel_in_rejected, &meter);
    let pass_res = loc.extract_pass(
        Mode::Top,
        &[hub_id],
        Some(&big_active),
        &mut out_axioms,
        &mut out_sig,
        &work,
    );
    assert_eq!(pass_res, Err(Stopped::Caller));
    assert_eq!(rej_polls.get(), baseline_polls + 1);
    meter.free(
        out_axioms
            .capacity()
            .saturating_mul(std::mem::size_of::<u32>())
            .saturating_add(
                out_sig
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            ),
    );
    loc.free(&meter);
    assert_eq!(meter.live(), 0);
}

#[test]
fn seed_scans_stop_and_restore_admission() {
    let meter = Meter::new(None);
    assert!(meter.grow(17));
    let seeds = ["http://e/#Seed"; 96];
    let mut index = LocalityIndex::build(&[], &|| false, &meter).unwrap();
    for cancel_at in [1, 4] {
        let polls = Cell::new(0);
        let stop = || {
            polls.set(polls.get() + 1);
            polls.get() == cancel_at
        };
        let mark = meter.live();
        let result = bottom_module_iris_refs(&[], &seeds, &stop, &meter);
        assert!(matches!(result, Err(Stopped::Caller)));
        assert_eq!(meter.live(), mark);
        polls.set(0);
        let result = index.bottom_module_iris(&seeds, None, &stop, &meter);
        assert!(matches!(result, Err(Stopped::Caller)));
        assert_eq!(meter.live(), mark);
    }
    index.free(&meter);
    assert_eq!(meter.live(), 17);
}

#[test]
fn seed_sort_and_dedup_stop_and_restore_admission() {
    let (k, _) = read("SubClassOf(:Seed :Hub)");
    let rows: Vec<_> = k.iter().collect();
    let meter = Meter::new(None);
    let mut index = LocalityIndex::build(&rows, &|| false, &meter).unwrap();
    let mark = meter.live();
    for cancel_at in [4, 7] {
        let polls = Cell::new(0);
        let stop = || {
            polls.set(polls.get() + 1);
            polls.get() == cancel_at
        };
        let result = index.bottom_module_iris(&["http://e/#Seed"; 96], None, &stop, &meter);
        assert!(matches!(result, Err(Stopped::Caller)));
        assert_eq!(meter.live(), mark);
    }
    index.free(&meter);
    assert_eq!(meter.live(), 0);
}

#[test]
fn failed_reservation_restores_live_charge_and_buffer() {
    let meter = Meter::new_with_live(None, 17);
    let mut rows = Vec::new();
    assert!(meter.push(&mut rows, 42u32));
    let before = meter.live();
    let capacity = rows.capacity();
    // Exceed the allocator's layout limit without overflowing the element count.
    assert!(!meter.reserve(&mut rows, isize::MAX as usize / size_of::<u32>()));
    assert_eq!(meter.live(), before);
    assert_eq!(rows.capacity(), capacity);
    assert_eq!(rows, [42]);
}

#[test]
fn failed_table_reservation_restores_the_previous_charge() {
    let meter = Meter::new_with_live(None, 17);
    let mut ids = FxHashMap::default();
    *meter.hash_map_entry(&mut ids, "a").unwrap() = 1u32;
    let before = meter.live();
    let old = before - 17;
    let capacity = ids.capacity();
    assert!(!meter.try_regrow(old, usize::MAX, || ids.try_reserve(usize::MAX)));
    assert_eq!(meter.live(), before);
    assert_eq!(ids.capacity(), capacity);
    assert_eq!(ids["a"], 1);
}
