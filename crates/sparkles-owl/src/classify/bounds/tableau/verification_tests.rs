//! Checks of the tableau against slower and simpler versions of itself.
//!
//! Every comparison starts from a taxonomy that holds nothing but the signature, so a wrong
//! subsumption of the classifier's lower bound cannot reach both sides. The reference is
//! pairwise blocking without shortcuts, with the choices tried in chronological order.
use super::controls::{Controls, Count, Fault, Site, Tally};
use super::*;
use std::collections::BTreeSet;
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

mod enumerator;

const PREFIXES: &str = "Prefix(:=<urn:t:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) \
     Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)";

fn ontology(body: &str) -> Vec<Axiom> {
    crate::ofn_read::parse(&format!("{PREFIXES} Ontology({body})"))
        .unwrap()
        .axioms
        .into_iter()
        .collect()
}

fn class(n: &str) -> Class {
    Class::new(format!("urn:t:{n}"))
}

fn scratch_with<T>(limits: &Limits, f: impl FnOnce(&Scratch<'_>) -> T) -> T {
    let admit = |n: usize| n <= 1 << 28;
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits,
        work: Cell::new(0),
    };
    let result = f(&s);
    assert_eq!(
        meter.live(),
        0,
        "the meter returns to its start on every exit"
    );
    result
}

fn scratch<T>(f: impl FnOnce(&Scratch<'_>) -> T) -> T {
    scratch_with(&Limits::default(), f)
}

type Pairs = BTreeSet<(String, String)>;

/// What a run says about the full signature.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    Declined,
    Inconsistent,
    /// every pair of a class and one above it, and of an individual and one of its classes
    Rows {
        above: Pairs,
        types: Pairs,
    },
}

impl Answer {
    fn holds(&self, sub: &str, sup: &str) -> bool {
        match self {
            Answer::Declined => panic!("the run declined"),
            Answer::Inconsistent => true,
            Answer::Rows { above, types } => {
                let pair = (sub.to_string(), sup.to_string());
                above.contains(&pair) || types.contains(&pair)
            }
        }
    }
}

fn short(iri: &str) -> String {
    iri.rsplit([':', '#']).next().unwrap().to_string()
}

/// The classes and the individuals that a module names, each in the order of its names.
fn signature(rows: &[&K]) -> (Vec<Class>, Vec<NamedIndividual>) {
    let mut classes = Vec::new();
    let mut individuals = Vec::new();
    for ax in rows {
        visit_axiom_entities(ax, &mut |e| {
            match e {
                EntityRef::Class(c)
                    if !c.as_str().starts_with("http://www.w3.org/2002/07/owl#") =>
                {
                    classes.push(c.clone())
                }
                EntityRef::NamedIndividual(i) => individuals.push(i.clone()),
                _ => {}
            }
            Ok::<(), Error>(())
        })
        .unwrap();
    }
    classes.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    classes.dedup();
    individuals.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    individuals.dedup();
    (classes, individuals)
}

/// Closes told pairs of names under what a hierarchy means.
fn close(classes: &[Class], proved: &[K]) -> (Pairs, Pairs) {
    let mut names: Vec<String> = classes.iter().map(|c| short(c.as_str())).collect();
    names.extend(["Thing".to_string(), "Nothing".to_string()]);
    let mut above = Pairs::new();
    let mut types = Pairs::new();
    for n in &names {
        above.insert((n.clone(), n.clone()));
        above.insert((n.clone(), "Thing".to_string()));
        above.insert(("Nothing".to_string(), n.clone()));
    }
    for ax in proved {
        match ax {
            K::SubClassOf(C::Class(a), C::Class(b)) => {
                above.insert((short(a.as_str()), short(b.as_str())));
            }
            K::ClassAssertion(C::Class(c), Individual::Named(i)) => {
                types.insert((short(i.as_str()), short(c.as_str())));
            }
            other => panic!("an answer holds {other:?}"),
        }
    }
    for via in &names {
        for a in &names {
            for b in &names {
                if above.contains(&(a.clone(), via.clone()))
                    && above.contains(&(via.clone(), b.clone()))
                {
                    above.insert((a.clone(), b.clone()));
                }
            }
        }
    }
    (above, types)
}

/// The taxonomy of a module that only declares its classes.
fn declared(classes: &[Class]) -> Taxonomy {
    let mut body = String::new();
    for c in classes {
        write!(body, "Declaration(Class(<{}>)) ", c.as_str()).unwrap();
    }
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let plain = Limits {
        bounds: false,
        threads: 1,
        ..Limits::default()
    };
    let low = Saturation::new().classify(&rows, None, &plain).unwrap();
    assert!(classes.iter().all(|c| low.taxonomy.node_of(c).is_some()));
    low.taxonomy
}

/// Settles a whole module under `controls`, with nothing known but its signature.
fn settle_rows(rows: &[&K], mode: CountedMode, controls: &Controls, threads: usize) -> Answer {
    let (classes, individuals) = signature(rows);
    let low = declared(&classes);
    let named: Vec<&NamedIndividual> = individuals.iter().collect();
    let limits = Limits::default();
    let admitted = AtomicUsize::new(0);
    scratch(|s| {
        let start = s.meter.mark();
        let lower = closure(&low, false, s).unwrap().unwrap();
        let mark = s.meter.mark();
        let pool = ParallelAdmit {
            limits: &limits,
            admitted: &admitted,
            retained: 0,
            shared_peak: AtomicUsize::new(0),
            threads,
        };
        let answer = match Kb::read_controlled(rows, mode, controls, s).unwrap() {
            None => Answer::Declined,
            Some(mut kb) => {
                let found = full_of(
                    &mut kb,
                    rows,
                    &low,
                    &lower,
                    &named,
                    &[],
                    None,
                    None,
                    &mut { WORK },
                    (threads > 1).then_some(&pool),
                    s,
                )
                .unwrap();
                kb.free(s);
                match found {
                    None => Answer::Declined,
                    Some(FullAnswer::Inconsistent(_)) => Answer::Inconsistent,
                    Some(FullAnswer::Consistent(proved, _)) => {
                        let (above, mut types) = close(&classes, &proved);
                        for i in &individuals {
                            types.insert((short(i.as_str()), "Thing".to_string()));
                        }
                        let told: Vec<_> = types.iter().cloned().collect();
                        for (i, c) in told {
                            for (sub, sup) in &above {
                                if *sub == c {
                                    types.insert((i.clone(), sup.clone()));
                                }
                            }
                        }
                        s.meter
                            .free(vec_bytes(&proved).saturating_add(heap(&proved)));
                        Answer::Rows { above, types }
                    }
                }
            }
        };
        assert_eq!(s.meter.mark(), mark, "an answer leaves nothing charged");
        drop(lower);
        s.meter.free(s.meter.mark() - start);
        answer
    })
}

fn settle_body(body: &str, mode: CountedMode, controls: &Controls) -> Answer {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    settle_rows(&rows, mode, controls, 1)
}

fn intern_class(kb: &mut Kb, name: &str, s: &Scratch<'_>) -> u32 {
    let atom = kb.atom_of[&class(name)];
    kb.intern(Con::Atom(atom), s).unwrap()
}

/// Whether the module with an element of the class `name` has a model, with nothing shared
/// between tests, and with the module alone for no name.
fn satisfiable(body: &str, name: Option<&str>, controls: &Controls) -> Option<bool> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read_controlled(&rows, CountedMode::ExplicitOnly, controls, s).unwrap()?;
        let root: Vec<u32> = name
            .map(|n| intern_class(&mut kb, n, s))
            .into_iter()
            .collect();
        let sat = run_test(
            &mut kb,
            &root,
            !root.is_empty(),
            None,
            &mut Vec::new(),
            None,
            None,
            &mut { WORK },
            &mut 0,
            s,
        );
        kb.free(s);
        sat.unwrap()
    })
}

/// A module with what follows from it, worked out by hand. `!A B` says that `A` is not
/// below `B`, and a module without facts is inconsistent.
struct Case {
    name: &'static str,
    body: &'static str,
    facts: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case {
        // Horrocks and Sattler's example, where a node is like its parent and may not be
        // blocked by it, because the parent's functional edge already has another end.
        name: "inverse functional",
        body: "SubObjectPropertyOf(:f :r) TransitiveObjectProperty(:r)
            EquivalentClasses(:D ObjectIntersectionOf(:C ObjectMaxCardinality(1 :f)
                ObjectSomeValuesFrom(:f ObjectComplementOf(:C))))
            SubClassOf(:Q ObjectIntersectionOf(ObjectComplementOf(:C)
                ObjectSomeValuesFrom(ObjectInverseOf(:f) :D)
                ObjectAllValuesFrom(ObjectInverseOf(:r)
                    ObjectSomeValuesFrom(ObjectInverseOf(:f) :D))))",
        facts: &["Q Nothing", "!D Nothing", "D C"],
    },
    Case {
        name: "backward universal over a cycle",
        body: "SubClassOf(:A ObjectSomeValuesFrom(:r :B))
            SubClassOf(:B ObjectIntersectionOf(ObjectSomeValuesFrom(:r :B)
                ObjectAllValuesFrom(ObjectInverseOf(:r) :P)))
            SubClassOf(ObjectIntersectionOf(:A :P) :AP)",
        facts: &["A P", "B P", "A AP", "!B AP", "!P A"],
    },
    Case {
        name: "backward universal over a transitive property",
        body: "TransitiveObjectProperty(:r) SubObjectPropertyOf(:s :r)
            SubClassOf(:A ObjectSomeValuesFrom(:s :M))
            SubClassOf(:M ObjectSomeValuesFrom(:s :B))
            SubClassOf(:B ObjectIntersectionOf(ObjectSomeValuesFrom(:s :B)
                ObjectAllValuesFrom(ObjectInverseOf(:r) :P)))",
        facts: &["A P", "M P", "B P", "!P A"],
    },
    Case {
        name: "guard on the parent",
        body: "SubClassOf(:A ObjectSomeValuesFrom(:r :B)) SubClassOf(:B ObjectSomeValuesFrom(:r :B))
            SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r) :A) :FromA)
            SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :FromA)) :Z)",
        facts: &["A Z", "!B Z", "!B FromA"],
    },
    Case {
        name: "qualified maximum in a cycle",
        body: "SubClassOf(:A ObjectSomeValuesFrom(:r :B))
            SubClassOf(:B ObjectIntersectionOf(ObjectSomeValuesFrom(:s ObjectIntersectionOf(:B :X))
                ObjectSomeValuesFrom(:s ObjectIntersectionOf(:B :Y)) ObjectMaxCardinality(1 :s :B)))
            SubClassOf(ObjectSomeValuesFrom(:s ObjectIntersectionOf(:X :Y)) :W)",
        facts: &["B W", "!A W", "!X Y"],
    },
    Case {
        name: "maximum that counts the parent",
        body: "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B
                ObjectSomeValuesFrom(ObjectInverseOf(:r) :P)
                ObjectMaxCardinality(1 ObjectInverseOf(:r)))))
            SubClassOf(:P ObjectSomeValuesFrom(:r :P))",
        facts: &["A P", "!P A"],
    },
    Case {
        name: "maximum over any class that counts the parent",
        body: "SubClassOf(:A ObjectIntersectionOf(:P ObjectSomeValuesFrom(:r :A)
                ObjectMaxCardinality(1 ObjectInverseOf(:r))))
            SubClassOf(:B ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A
                ObjectSomeValuesFrom(ObjectInverseOf(:r) :Q))))
            SubClassOf(ObjectIntersectionOf(:P :Q) :PQ)",
        facts: &["B Q", "!A Q", "!A Nothing", "!B PQ"],
    },
    Case {
        name: "two siblings with one blocker",
        body: "SubClassOf(:A ObjectIntersectionOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :X))
                ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :Y)) ObjectMaxCardinality(2 :r :A)))
            DisjointClasses(:X :Y)
            SubClassOf(:T ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :Z))
                ObjectAllValuesFrom(:r ObjectComplementOf(ObjectIntersectionOf(:X :Z)))))
            SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:Y :Z)) :YZ)",
        facts: &["T YZ", "!A YZ", "!T Nothing"],
    },
    Case {
        name: "functional both ways",
        body: "FunctionalObjectProperty(:f) InverseFunctionalObjectProperty(:f)
            SubClassOf(:A ObjectIntersectionOf(ObjectSomeValuesFrom(:f :B) ObjectSomeValuesFrom(:f :C)))
            SubClassOf(:B ObjectSomeValuesFrom(ObjectInverseOf(:f) :D))
            SubClassOf(ObjectSomeValuesFrom(:f ObjectIntersectionOf(:B :C)) :W)",
        facts: &["A D", "A W", "!B C", "!D W"],
    },
    Case {
        name: "infinite chain",
        body: "InverseFunctionalObjectProperty(:f)
            SubClassOf(:A ObjectSomeValuesFrom(:f :A))
            SubClassOf(:S ObjectIntersectionOf(:A ObjectAllValuesFrom(ObjectInverseOf(:f) owl:Nothing)))",
        facts: &["!S Nothing", "S A", "!A S"],
    },
    Case {
        name: "a choice that no clash depends on",
        body: "SubClassOf(:A ObjectIntersectionOf(ObjectUnionOf(:B1 :B2) ObjectUnionOf(:C1 :C2)
                ObjectUnionOf(:D1 :D2) ObjectSomeValuesFrom(:r :X)))
            SubClassOf(:B1 ObjectAllValuesFrom(:r :N)) SubClassOf(:B2 ObjectAllValuesFrom(:r :N))
            DisjointClasses(:N :X)",
        facts: &["A Nothing", "!B1 Nothing", "!C1 C2"],
    },
    Case {
        name: "a refutation away from the root",
        body: "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectSomeValuesFrom(:r :B)))
            SubClassOf(:B ObjectUnionOf(:P :Q)) SubClassOf(:B ObjectSomeValuesFrom(:s :N))
            SubClassOf(:P ObjectAllValuesFrom(:s :M)) SubClassOf(:Q ObjectAllValuesFrom(:s :M))
            DisjointClasses(:M :N)",
        facts: &["A Nothing", "B Nothing", "!P Nothing"],
    },
    Case {
        name: "merges that all clash",
        body: "SubClassOf(:A ObjectIntersectionOf(ObjectMaxCardinality(2 :r) ObjectSomeValuesFrom(:r :X)
                ObjectSomeValuesFrom(:r :Y) ObjectSomeValuesFrom(:r :Z) ObjectUnionOf(:P :Q)))
            DisjointClasses(:X :Y :Z)",
        facts: &["A Nothing", "!X Y"],
    },
    Case {
        name: "one merge that does not clash",
        body: "SubClassOf(:A ObjectIntersectionOf(ObjectMaxCardinality(2 :r) ObjectSomeValuesFrom(:r :X)
                ObjectSomeValuesFrom(:r :Y) ObjectSomeValuesFrom(:r :Z) ObjectUnionOf(:P :Q)))
            DisjointClasses(:X :Y) DisjointClasses(:Y :Z)
            SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:X :Z)) :W)",
        facts: &["A W", "!A P", "!A Nothing"],
    },
    Case {
        name: "a merge removes a child that a choice made",
        body: "SubClassOf(:A ObjectIntersectionOf(ObjectMaxCardinality(1 :r) ObjectSomeValuesFrom(:r :X)
                ObjectSomeValuesFrom(:r ObjectUnionOf(ObjectSomeValuesFrom(:s :P)
                    ObjectSomeValuesFrom(:s :Q)))))
            SubClassOf(:X ObjectAllValuesFrom(:s :N)) DisjointClasses(:N :P) DisjointClasses(:N :Q)",
        facts: &["A Nothing", "!X Nothing"],
    },
    Case {
        name: "nested labels",
        body: "SubClassOf(:A ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :X)))
            SubClassOf(:A ObjectSomeValuesFrom(:s ObjectIntersectionOf(:A :Y)))
            SubClassOf(:X ObjectAllValuesFrom(:s :Z))
            SubClassOf(ObjectSomeValuesFrom(:s ObjectIntersectionOf(:Y :Z)) :W)
            SubClassOf(ObjectSomeValuesFrom(:r :W) :V)",
        facts: &["A V", "!A W", "!X W"],
    },
    Case {
        name: "inverse functional edges into a nominal",
        body: "InverseFunctionalObjectProperty(:f)
            SubClassOf(:X ObjectHasValue(:f :n)) SubClassOf(:Y ObjectHasValue(:f :n))
            ClassAssertion(:X :x) DisjointClasses(:X :Y) SubClassOf(:Z :X) ClassAssertion(:V :x)",
        facts: &["Y Nothing", "X V", "!X Z", "x V", "!n X"],
    },
    Case {
        name: "a maximum at a nominal over an infinite chain",
        body: "InverseFunctionalObjectProperty(:s) InverseObjectProperties(:t :r)
            SubClassOf(:A ObjectSomeValuesFrom(:s :A)) SubClassOf(:A ObjectHasValue(:t :n))
            ClassAssertion(ObjectIntersectionOf(:A ObjectAllValuesFrom(ObjectInverseOf(:s) owl:Nothing)) :a)
            ClassAssertion(ObjectMaxCardinality(3 :r :A) :n)",
        facts: &[],
    },
    Case {
        // The maximum's class is in no label, so the chain's nodes stay undecided for it.
        name: "a maximum over a union at a nominal over an infinite chain",
        body: "InverseFunctionalObjectProperty(:s) InverseObjectProperties(:t :r)
            SubClassOf(:A ObjectSomeValuesFrom(:s :A)) SubClassOf(:A ObjectHasValue(:t :n))
            ClassAssertion(ObjectIntersectionOf(:A ObjectAllValuesFrom(ObjectInverseOf(:s) owl:Nothing)) :a)
            ClassAssertion(ObjectMaxCardinality(3 :r ObjectUnionOf(:A :B)) :n)",
        facts: &[],
    },
    Case {
        // The only witness of the nominal's minimum is a predecessor that becomes blocked.
        name: "a minimum at a nominal with a blocked witness",
        body: "SubClassOf(:Start ObjectSomeValuesFrom(:e ObjectIntersectionOf(:K :T :Z)))
            SubClassOf(:P ObjectSomeValuesFrom(:s :K)) SubClassOf(:P ObjectHasValue(:v :n))
            SubClassOf(:K :P) SubClassOf(:T ObjectAllValuesFrom(:s :Z))
            SubClassOf(:Z ObjectSomeValuesFrom(:t :A)) SubClassOf(:A ObjectHasValue(:j :n))
            SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:j) :A)
                ObjectAllValuesFrom(ObjectInverseOf(:v) :T))
            ClassAssertion(ObjectSomeValuesFrom(ObjectInverseOf(:j) :A) :n)
            ClassAssertion(ObjectAllValuesFrom(ObjectInverseOf(:j) :Bad) :n)
            DisjointClasses(:A :Bad)",
        facts: &[],
    },
    Case {
        // A label that a later choice extends unblocks a node, whose minimum is then due.
        name: "a blocked node that a choice unblocks",
        body: "SubClassOf(:A ObjectSomeValuesFrom(:r :A)) SubClassOf(:A ObjectUnionOf(:B1 :B2))
            SubClassOf(:B1 ObjectAllValuesFrom(:r :B2)) SubClassOf(:B2 ObjectAllValuesFrom(:r :B1))
            DisjointClasses(:B1 :B2) SubClassOf(:B2 ObjectSomeValuesFrom(:s :M))
            SubClassOf(:M ObjectAllValuesFrom(ObjectInverseOf(:s) :K))
            SubClassOf(ObjectSomeValuesFrom(:r :K) :W)
            SubClassOf(:Z ObjectIntersectionOf(:A :B1))",
        facts: &["B2 K", "Z W", "!B1 K", "!A W", "!Z K"],
    },
    Case {
        name: "assertions with a choice",
        body: "ClassAssertion(ObjectUnionOf(:P :Q) :a) SubClassOf(:P :Z) SubClassOf(:Q :Z)
            ObjectPropertyAssertion(:r :a :b) SubClassOf(:Z ObjectAllValuesFrom(:r :U))
            SubClassOf(ObjectSomeValuesFrom(:r :U) :V)",
        facts: &["a Z", "b U", "a V", "!a P", "!b Z", "!Z V"],
    },
    Case {
        name: "assertions without a model",
        body: "FunctionalObjectProperty(:r) ObjectPropertyAssertion(:r :a :b)
            ObjectPropertyAssertion(:r :a :c) ClassAssertion(ObjectUnionOf(:P :Q) :b)
            ClassAssertion(:N :c) DisjointClasses(:N :P) DisjointClasses(:N :Q) SubClassOf(:X :P)",
        facts: &[],
    },
    Case {
        name: "a class of two names",
        body: "EquivalentClasses(:T ObjectOneOf(:a :b)) ClassAssertion(:P :a) ClassAssertion(:Q :b)
            SubClassOf(:X :T) DisjointClasses(:X :P) DifferentIndividuals(:a :b)",
        facts: &["X Q", "X T", "!T P", "!Q T", "a T"],
    },
    Case {
        name: "self restrictions",
        body: "SubClassOf(:A ObjectHasSelf(:r)) SubClassOf(ObjectSomeValuesFrom(:r :A) :B)
            SubClassOf(:A ObjectSomeValuesFrom(:s :A)) SubClassOf(:C ObjectAllValuesFrom(:r :N))
            DisjointClasses(:N :A)",
        facts: &["A B", "!B A", "!C N", "!C Nothing"],
    },
];

const BLOCKING: [Blocking; 3] = [Blocking::Pairwise, Blocking::Core, Blocking::Subset];

/// Each blocking condition with and without each kind of sharing between tests.
fn arms() -> Vec<Controls> {
    let mut arms = Vec::new();
    for blocking in BLOCKING {
        for pseudo in [false, true] {
            for harvest in [false, true] {
                arms.push(Controls {
                    blocking,
                    pseudo,
                    harvest,
                    ..Controls::default()
                });
            }
        }
    }
    arms
}

fn check_facts(case: &Case, answer: &Answer) {
    if case.facts.is_empty() {
        assert_eq!(*answer, Answer::Inconsistent, "{}", case.name);
        return;
    }
    assert!(
        matches!(answer, Answer::Rows { .. }),
        "{}: {answer:?}",
        case.name
    );
    for fact in case.facts {
        let (expected, pair) = match fact.strip_prefix('!') {
            Some(pair) => (false, pair),
            None => (true, *fact),
        };
        let (a, b) = pair.split_once(' ').unwrap();
        assert_eq!(answer.holds(a, b), expected, "{}: {fact}", case.name);
    }
}

#[test]
fn every_blocking_condition_and_shortcut_gives_the_reference_answer() {
    let arms = arms();
    for case in CASES {
        let reference = settle_body(case.body, CountedMode::ExplicitOnly, &Controls::reference());
        check_facts(case, &reference);
        for arm in &arms {
            for mode in [CountedMode::ExplicitOnly, CountedMode::Auto] {
                assert_eq!(
                    settle_body(case.body, mode, arm),
                    reference,
                    "{} under {arm:?}",
                    case.name
                );
            }
        }
    }
    // An arm that never does what it is there for compares nothing.
    let total = |keep: fn(&Controls) -> bool, count: fn(&Tally) -> &Count| -> usize {
        let kept = arms.iter().filter(|a| keep(a));
        kept.map(|a| count(&a.tally).get()).sum()
    };
    assert!(total(|a| a.blocking == Blocking::Pairwise, |t| &t.pairwise_blocks) > 0);
    assert!(total(|a| a.blocking == Blocking::Core, |t| &t.core_blocks) > 0);
    assert!(total(|a| a.blocking == Blocking::Subset, |t| &t.subset_blocks) > 0);
    assert_eq!(
        total(|a| a.blocking == Blocking::Pairwise, |t| &t.core_blocks),
        0
    );
    assert_eq!(
        total(|a| a.blocking != Blocking::Subset, |t| &t.subset_blocks),
        0
    );
    assert!(total(|a| a.pseudo, |t| &t.positive_models) > 0);
    assert!(total(|a| a.pseudo, |t| &t.negative_models) > 0);
    assert_eq!(total(|a| !a.pseudo, |t| &t.positive_models), 0);
    assert_eq!(total(|a| !a.pseudo, |t| &t.merges_tried), 0);
    assert!(total(|a| a.harvest, |t| &t.harvested) > 0);
    assert!(total(|a| a.harvest, |t| &t.harvest_hits) > 0);
    assert_eq!(total(|a| !a.harvest, |t| &t.harvested), 0);
    assert_eq!(total(|a| !a.harvest, |t| &t.harvest_hits), 0);
    assert_eq!(total(|_| true, |t| &t.rejected), 0);
    assert!(total(|_| true, |t| &t.accepted) > 0);
    assert!(total(|_| true, |t| &t.backjumps) > 0);
}

/// Fillers that make a module large enough for the parallel paths.
fn widened(body: &str) -> String {
    let mut wide = body.to_string();
    for i in 0..40 {
        let next = (i * 7 + 3) % 40;
        write!(
            wide,
            " SubClassOf(:W{i} ObjectSomeValuesFrom(:w :W{next}))
             SubClassOf(:W{i} ObjectUnionOf(:Wide :W{}))
             SubClassOf(ObjectSomeValuesFrom(:w :W{i}) :Wide)",
            (i + 1) % 40
        )
        .unwrap();
    }
    wide
}

#[test]
fn parallel_workers_give_the_serial_answer() {
    for name in [
        "inverse functional",
        "nested labels",
        "two siblings with one blocker",
        "inverse functional edges into a nominal",
        "assertions with a choice",
        "assertions without a model",
    ] {
        let case = CASES.iter().find(|c| c.name == name).unwrap();
        let mut body = widened(case.body);
        if name == "assertions with a choice" {
            for i in 0..20 {
                write!(body, " ObjectPropertyAssertion(:r :a :i{i})").unwrap();
            }
        }
        let axioms = ontology(&body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        for controls in [Controls::default(), Controls::reference()] {
            let serial = settle_rows(&rows, CountedMode::Auto, &controls, 1);
            check_facts(case, &serial);
            let parallel = settle_rows(&rows, CountedMode::Auto, &controls, 4);
            assert_eq!(parallel, serial, "{name}");
        }
    }
}

/// The class rows of [`settle_kb`], which is what a module of open classes goes through.
fn class_rows(rows: &[&K], controls: &Controls, threads: usize) -> Pairs {
    let (classes, _) = signature(rows);
    let low = declared(&classes);
    let limits = Limits::default();
    let admitted = AtomicUsize::new(0);
    let seed: Vec<&Class> = classes.iter().collect();
    scratch(|s| {
        let lower = closure(&low, false, s).unwrap().unwrap();
        let mark = s.meter.mark();
        let kb = Kb::read_controlled(rows, CountedMode::Auto, controls, s)
            .unwrap()
            .unwrap();
        let pool = ParallelAdmit {
            limits: &limits,
            admitted: &admitted,
            retained: 0,
            shared_peak: AtomicUsize::new(0),
            threads,
        };
        let (proved, _) = settle_kb(
            kb,
            mark,
            &seed,
            true,
            &low,
            &lower,
            None,
            &mut { WORK },
            (threads > 1).then_some(&pool),
            s,
        )
        .unwrap()
        .unwrap();
        let above = close(&classes, &proved).0;
        drop(proved);
        drop(lower);
        s.meter.free(s.meter.mark());
        above
    })
}

#[test]
fn class_rows_do_not_depend_on_threads_or_shortcuts() {
    for name in [
        "inverse functional",
        "nested labels",
        "merges that all clash",
    ] {
        let case = CASES.iter().find(|c| c.name == name).unwrap();
        let body = widened(case.body);
        let axioms = ontology(&body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        let reference = class_rows(&rows, &Controls::reference(), 1);
        for controls in arms() {
            for threads in [1, 4] {
                let found = class_rows(&rows, &controls, threads);
                assert_eq!(found, reference, "{name} at {threads} under {controls:?}");
            }
        }
    }
}

#[test]
fn counted_and_explicit_numbers_agree() {
    // Each module has the property whose component must be counted.
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "r",
            "SubClassOf(:C ObjectIntersectionOf(ObjectExactCardinality(3 :r :A)
                ObjectMinCardinality(2 :r :B) ObjectMaxCardinality(3 :r)))
             SubClassOf(:E ObjectIntersectionOf(:C ObjectAllValuesFrom(:r ObjectComplementOf(:B))))
             SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :B)) :Both)",
            &["C Both", "E Nothing", "!C E"],
        ),
        (
            "r",
            "DisjointClasses(:A :B) SubClassOf(:C ObjectIntersectionOf(ObjectMinCardinality(2 :r :A)
                ObjectMinCardinality(2 :r :B)))
             SubClassOf(:D ObjectIntersectionOf(:C ObjectMaxCardinality(3 :r)))
             SubClassOf(:E ObjectIntersectionOf(:C ObjectMaxCardinality(4 :r)))",
            &["D Nothing", "!E Nothing", "!C E"],
        ),
        (
            // a second component with an inverse, which stays explicit
            "r",
            "SubClassOf(:C ObjectIntersectionOf(ObjectMinCardinality(3 :r :A) ObjectMaxCardinality(3 :r)
                ObjectSomeValuesFrom(:u :M)))
             SubClassOf(:M ObjectAllValuesFrom(ObjectInverseOf(:u) :Back))
             SubClassOf(ObjectSomeValuesFrom(:r ObjectComplementOf(:A)) :Other)",
            &["C Back", "!C Other", "!C Nothing"],
        ),
        (
            // the counted children see their parent only through forward edges
            "r",
            "SubObjectPropertyOf(:s :r) SubClassOf(:C ObjectIntersectionOf(ObjectMinCardinality(2 :s :A)
                ObjectMinCardinality(2 :r :B) ObjectMaxCardinality(2 :r)))
             SubClassOf(ObjectSomeValuesFrom(:s :B) :W) SubClassOf(:A :C)",
            &["C W", "A C", "!C Nothing"],
        ),
        (
            // one neighbour with two names takes a place that both numbers need
            "r",
            "ClassAssertion(:C :c) SameIndividual(:n :m)
             SubClassOf(:C ObjectIntersectionOf(ObjectHasValue(:r :n) ObjectHasValue(:r :m)
                ObjectMinCardinality(2 :r :A) ObjectMinCardinality(2 :r :B)
                ObjectMaxCardinality(3 :r)))
             ClassAssertion(ObjectComplementOf(:A) :m)
             SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :B)) :Both)",
            &["C Both", "c Both", "!n A", "!n B", "!C Nothing"],
        ),
        (
            // the first way to share the places clashes at the nominal
            "r",
            "ClassAssertion(:C :c) ClassAssertion(ObjectUnionOf(:N1 :N2) :n)
             SubClassOf(:C ObjectIntersectionOf(ObjectHasValue(:r :n)
                ObjectMinCardinality(2 :r :A) ObjectMaxCardinality(2 :r)
                ObjectAllValuesFrom(:r :S)))
             DisjointClasses(:N1 :A) SubClassOf(ObjectIntersectionOf(:N2 :S) :T)",
            &["n A", "n N2", "n T", "!n N1", "!A T", "!C Nothing"],
        ),
    ];
    for (role, body, facts) in cases {
        let axioms = ontology(body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        scratch(|s| {
            let kb = Kb::read_controlled(&rows, CountedMode::CountedOnly, &Controls::default(), s)
                .unwrap()
                .unwrap();
            let name = ObjectProperty::new(format!("urn:t:{role}"));
            let id = kb.role(&ObjectPropertyExpression::Property(name)).unwrap();
            assert!(
                kb.counted.is_counted_role(id),
                "{role} is counted in {body}"
            );
            kb.free(s);
        });
        let case = Case {
            name: "numbers",
            body: "",
            facts,
        };
        let reference = settle_rows(&rows, CountedMode::ExplicitOnly, &Controls::reference(), 1);
        check_facts(&case, &reference);
        for mode in [
            CountedMode::ExplicitOnly,
            CountedMode::Auto,
            CountedMode::CountedOnly,
        ] {
            for arm in arms() {
                assert_eq!(settle_rows(&rows, mode, &arm, 1), reference, "{body}");
            }
        }
    }
}

#[test]
fn the_explicit_encoding_ends_at_its_bounds() {
    let read = |body: &str, mode| {
        let axioms = ontology(body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        scratch(|s| {
            let kb = Kb::read_with_mode(&rows, mode, s).unwrap();
            let taken = kb.is_some();
            if let Some(kb) = kb {
                kb.free(s);
            }
            taken
        })
    };
    for (kind, n, taken) in [
        ("Min", 31, true),
        ("Min", 32, true),
        ("Min", 33, false),
        ("Max", 31, true),
        ("Max", 32, false),
        ("Max", 33, false),
        ("Exact", 31, true),
        ("Exact", 32, false),
    ] {
        let body = format!("SubClassOf(:C Object{kind}Cardinality({n} :r :A))");
        assert_eq!(read(&body, CountedMode::ExplicitOnly), taken, "{body}");
        assert!(read(&body, CountedMode::Auto), "{body}");
        // An inverse of the property leaves no component that can be counted.
        let inverse = format!("{body} SubClassOf(:A ObjectAllValuesFrom(ObjectInverseOf(:r) :B))");
        assert_eq!(read(&inverse, CountedMode::Auto), taken, "{inverse}");
    }
    for n in [31, 32, 33, 64, 65] {
        let body = format!(
            "SubClassOf(:Exact ObjectIntersectionOf(ObjectMinCardinality({n} :r :A)
                ObjectMaxCardinality({n} :r :A)))
             SubClassOf(:Clash ObjectIntersectionOf(ObjectMinCardinality({n} :r :A)
                ObjectMaxCardinality({} :r :A)))",
            n - 1
        );
        for arm in [Controls::default(), Controls::reference()] {
            for mode in [CountedMode::Auto, CountedMode::CountedOnly] {
                let answer = settle_body(&body, mode, &arm);
                assert!(answer.holds("Clash", "Nothing"), "{n}");
                assert!(!answer.holds("Exact", "Nothing"), "{n}");
            }
        }
    }
}

/// The classifier's compact encoding of a large minimum keeps one witness and the number.
#[test]
fn a_minimum_seen_through_the_inverse_is_kept_past_the_compact_bound() {
    for n in [2, 32, 33, 63, 64, 65, 66] {
        let body = format!(
            "SubClassOf(:C ObjectMinCardinality({n} :r :A)) SubClassOf(:X :C)
             SubClassOf(:A ObjectAllValuesFrom(ObjectInverseOf(:r) :B))
             SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r) :B) :Seen)
             SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :Seen)) :W)
             SubClassOf(:X ObjectMaxCardinality({} :r :A))",
            n - 1
        );
        let axioms = ontology(&body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        for bounds in [false, true] {
            let limits = Limits {
                bounds,
                threads: 1,
                ..Limits::default()
            };
            let found = Saturation::new().classify(&rows, None, &limits).unwrap();
            assert!(found.consistent, "{n}");
            let tax = &found.taxonomy;
            let node = |c: &str| tax.node_of(&class(c)).unwrap();
            let below = |a: &str, b: &str| {
                node(a) == node(b) || tax.ancestors(node(a)).into_iter().any(|n| n == node(b))
            };
            for (a, b) in [("B", "C"), ("W", "C"), ("A", "C"), ("C", "X"), ("C", "A")] {
                assert!(!below(a, b), "{a} is below {b} at {n}");
            }
            assert_ne!(node("C"), crate::classify::taxonomy::BOTTOM_NODE, "{n}");
            println!("a minimum of {n} is complete: {}", found.complete);
            if found.complete {
                assert!(below("C", "B") && below("C", "W"), "{n}");
                assert_eq!(node("X"), crate::classify::taxonomy::BOTTOM_NODE, "{n}");
            } else {
                assert!(n > 2, "a small minimum is complete");
            }
        }
    }
}

#[test]
fn two_exact_numbers_over_nested_classes_do_not_depend_on_their_order() {
    let a = "SubClassOf(:C ObjectExactCardinality(6 :r :A))";
    let b = "SubClassOf(:C ObjectExactCardinality(6 :r :B))";
    for (first, second) in [(a, b), (b, a)] {
        let body = format!(
            "SubClassOf(:A :B) {first} {second}
             SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B ObjectComplementOf(:A))) :Rest)"
        );
        for mode in [CountedMode::Auto, CountedMode::CountedOnly] {
            for arm in [Controls::default(), Controls::reference()] {
                let answer = settle_body(&body, mode, &arm);
                assert!(!answer.holds("C", "Nothing"));
                assert!(!answer.holds("C", "Rest"));
                assert!(!answer.holds("Rest", "C"));
            }
        }
    }
}

/// A chain of `length` steps that ends in a nominal, along a property whose inverse is
/// functional, so that each element of the chain is the only one in its place.
fn nominal_chain(length: usize) -> String {
    let mut body = String::from(
        "InverseFunctionalObjectProperty(:f) SubClassOf(:A0 ObjectHasValue(:f :n))
         SubClassOf(:Other ObjectHasValue(:f :n)) SubClassOf(:Other :Mark)",
    );
    for i in 1..=length {
        write!(
            body,
            " SubClassOf(:A{i} ObjectSomeValuesFrom(:f :A{}))",
            i - 1
        )
        .unwrap();
    }
    body
}

#[test]
fn new_nominals_are_made_level_by_level_up_to_the_bound() {
    // The deepest class of the chain, how many levels of new nominals the search makes.
    let deepest = |length: usize, controls: &Controls| {
        let axioms = ontology(&nominal_chain(length));
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        scratch(|s| {
            let mut kb = Kb::read_controlled(&rows, CountedMode::ExplicitOnly, controls, s)
                .unwrap()
                .unwrap();
            let root = intern_class(&mut kb, &format!("A{length}"), s);
            let mut work = WORK;
            let mut search = Search::new(&mut kb, s, &mut work);
            let sat = search.run_with(&[root], true, None, false, false).unwrap();
            let level = search.st.nodes.iter().map(|n| n.nom_level).max().unwrap();
            drop(search);
            kb.free(s);
            (sat, level)
        })
    };
    for controls in [Controls::default(), Controls::reference()] {
        for length in 0..4 {
            assert_eq!(
                deepest(length, &controls),
                (Some(true), length as u32 + 1),
                "a chain of {length}"
            );
        }
        let (sat, level) = deepest(40, &controls);
        assert_eq!(sat, None, "the search declines past the bound");
        assert_eq!(level, MAX_NN_LEVEL);
        assert!(controls.tally.deepest_nominals.get() > 0);
    }
}

#[test]
fn every_refutation_holds_in_chronological_order() {
    let mut agreed = 0;
    let mut open = 0;
    for case in CASES {
        for harvest in [false, true] {
            let controls = Controls {
                replay_work: WORK,
                harvest,
                ..Controls::default()
            };
            let answer = settle_body(case.body, CountedMode::Auto, &controls);
            check_facts(case, &answer);
            let tally = &controls.tally;
            assert_eq!(tally.replays_flipped.get(), 0, "{}", case.name);
            if case
                .facts
                .iter()
                .any(|f| f.ends_with(" Nothing") && !f.starts_with('!'))
                || case.facts.is_empty()
            {
                assert!(tally.replays_agreed.get() > 0, "{}", case.name);
            }
            agreed += tally.replays_agreed.get();
            open += tally.replays_exhausted.get();
        }
    }
    assert!(agreed > 50, "{agreed} refutations were repeated");
    assert_eq!(open, 0, "a small module leaves no replay open");
}

#[test]
fn a_replay_without_work_is_open_and_not_an_agreement() {
    let case = CASES
        .iter()
        .find(|c| c.name == "merges that all clash")
        .unwrap();
    let controls = Controls {
        replay_work: 1,
        ..Controls::default()
    };
    settle_body(case.body, CountedMode::Auto, &controls);
    assert!(controls.tally.replays_exhausted.get() > 0);
    assert_eq!(controls.tally.replays_flipped.get(), 0);
}

#[test]
fn a_lost_dependency_is_reported_by_the_replay() {
    // `A` has a model with `C2`, which only the return to the choice of `C1` finds.
    let body = "SubClassOf(:A ObjectUnionOf(:C1 :C2)) SubClassOf(:A ObjectUnionOf(:D1 :D2))
        SubClassOf(:A ObjectSomeValuesFrom(:r :X))
        SubClassOf(:C1 ObjectAllValuesFrom(:r :N)) SubClassOf(:D1 :M) SubClassOf(:D2 :M)
        DisjointClasses(:N :X)";
    let run = |fault| {
        let controls = Controls {
            replay_work: WORK,
            harvest: false,
            fault,
            ..Controls::default()
        };
        let sat = satisfiable(body, Some("A"), &controls);
        (sat, controls.tally.replays_flipped.get())
    };
    assert_eq!(run(Fault::None), (Some(true), 0));
    let (sat, flipped) = run(Fault::DropLatestDependency);
    assert_eq!(sat, Some(false), "the corrupted search skips the choice");
    assert_eq!(flipped, 1, "and the replay reports it");
}

/// `:A` starts a cycle whose blocked node has a label within an earlier one's, where only
/// the earlier one's parent has the functional edge.
const UNSAFE_SUBSET: &str = "SubObjectPropertyOf(:f :r) TransitiveObjectProperty(:r)
    EquivalentClasses(:D ObjectIntersectionOf(:C ObjectMaxCardinality(1 :f)
        ObjectSomeValuesFrom(:f ObjectComplementOf(:C))))
    SubClassOf(:Q ObjectIntersectionOf(ObjectComplementOf(:C)
        ObjectSomeValuesFrom(ObjectInverseOf(:f) :D)
        ObjectAllValuesFrom(ObjectInverseOf(:r)
            ObjectSomeValuesFrom(ObjectInverseOf(:f) :D))))
    SubClassOf(:A ObjectSomeValuesFrom(:s ObjectIntersectionOf(:B
        ObjectAllValuesFrom(ObjectInverseOf(:s) :P))))
    SubClassOf(:B ObjectSomeValuesFrom(:s :B))
    SubClassOf(:S ObjectIntersectionOf(:B ObjectMaxCardinality(1 :s) ObjectSomeValuesFrom(:s
        ObjectIntersectionOf(:B :G ObjectSomeValuesFrom(ObjectInverseOf(:s) :H)
            ObjectMaxCardinality(1 ObjectInverseOf(:s))))))
    SubClassOf(:G ObjectSomeValuesFrom(:s ObjectIntersectionOf(:G
        ObjectAllValuesFrom(ObjectInverseOf(:s) :K))))";

fn unsafe_subset(refusal_is_failure: bool) -> Controls {
    Controls {
        fault: Fault::AnySubsetBlocks,
        refusal_is_failure,
        ..Controls::default()
    }
}

#[test]
#[should_panic(expected = "completion")]
fn a_wrong_block_is_reported_with_its_node() {
    settle_body(UNSAFE_SUBSET, CountedMode::Auto, &unsafe_subset(true));
}

#[test]
fn a_release_narrows_its_blocking_after_a_wrong_block() {
    let reference = settle_body(
        UNSAFE_SUBSET,
        CountedMode::ExplicitOnly,
        &Controls::reference(),
    );
    assert!(reference.holds("Q", "Nothing"));
    assert!(reference.holds("G", "K"));
    let controls = unsafe_subset(false);
    assert_eq!(
        settle_body(UNSAFE_SUBSET, CountedMode::Auto, &controls),
        reference
    );
    assert!(controls.tally.rejected.get() > 0);
}

#[test]
fn a_maximum_at_a_nominal_decides_every_neighbour() {
    // The chain has no end and no two equal elements, and each of them is a neighbour of
    // `:n`. The graph blocks the chain before it holds that many, so the count of its
    // nodes alone never asks which of them have the class.
    let body = |n: u32, class: &str| {
        format!(
            "InverseFunctionalObjectProperty(:s) InverseObjectProperties(:t :r)
             SubClassOf(:A ObjectSomeValuesFrom(:s :A)) SubClassOf(:A ObjectHasValue(:t :n))
             ClassAssertion(ObjectIntersectionOf(:A
                 ObjectAllValuesFrom(ObjectInverseOf(:s) owl:Nothing)) :a)
             ClassAssertion(ObjectMaxCardinality({n} :r {class}) :n)"
        )
    };
    let universal = "ObjectUnionOf(:B ObjectComplementOf(:B))";
    let undecided = "ObjectUnionOf(ObjectIntersectionOf(:A :B)
        ObjectIntersectionOf(:A ObjectComplementOf(:B)))";
    for (n, class) in [
        (5, ":A"),
        (5, "ObjectUnionOf(:A :B)"),
        (5, universal),
        (3, undecided),
    ] {
        let answer = satisfiable(&body(n, class), None, &Controls::default());
        assert_eq!(answer, Some(false), "{n} {class}");
    }
    // The choices for five new nominals take more steps than a test has.
    let answer = satisfiable(&body(5, undecided), None, &Controls::default());
    assert_ne!(answer, Some(true));
    let controls = Controls {
        fault: Fault::LeaveUndecided,
        refusal_is_failure: false,
        ..Controls::default()
    };
    // Without the choice the graph is complete, and only the check refuses it.
    assert_eq!(satisfiable(&body(5, undecided), None, &controls), None);
    assert!(controls.tally.rejected.get() > 0);
}

/// The same chain through the classifier, whose Tier D leaves the module to the tableau.
#[test]
fn the_classifier_finds_an_endless_chain_into_a_bounded_nominal_inconsistent() {
    let body = "Declaration(Class(:C))
        InverseFunctionalObjectProperty(:s) InverseObjectProperties(:t :r)
        SubClassOf(:A ObjectSomeValuesFrom(:s :A)) SubClassOf(:A ObjectHasValue(:t :n))
        ClassAssertion(ObjectIntersectionOf(:A
            ObjectAllValuesFrom(ObjectInverseOf(:s) owl:Nothing)) :a)
        ClassAssertion(ObjectMaxCardinality(5 :r ObjectComplementOf(:B)) :n)
        SubClassOf(ObjectIntersectionOf(:A :B) :C) DisjointClasses(:A :C)";
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    for threads in [1, 4] {
        let limits = Limits {
            bounds: true,
            threads,
            ..Limits::default()
        };
        let found = Saturation::new().classify(&rows, None, &limits).unwrap();
        assert!(found.complete && !found.consistent, "at {threads} threads");
    }
}

/// A test build checks the elements that a release takes over from the graph of the
/// assertions, and panics when one of them does not hold.
#[test]
fn elements_that_no_rule_changed_are_taken_over_from_the_checked_graph() {
    let body = "ObjectPropertyAssertion(:r :a :b) ObjectPropertyAssertion(:r :b :c)
        ObjectPropertyAssertion(:r :d :e) ClassAssertion(:P :d) ClassAssertion(:Q :c)
        SubClassOf(:X ObjectHasValue(:s :b)) SubClassOf(:X ObjectAllValuesFrom(:s :Q))
        SubClassOf(ObjectSomeValuesFrom(:r :Q) :V) SubClassOf(:X ObjectUnionOf(:P :V))";
    let kept = |controls: &Controls| {
        let answer = settle_body(body, CountedMode::Auto, controls);
        assert!(answer.holds("b", "V") && !answer.holds("a", "V"));
        assert!(!answer.holds("X", "P") && !answer.holds("X", "V"));
        controls.tally.elements_kept.get()
    };
    assert!(kept(&Controls::default()) > 0);
    assert_eq!(kept(&Controls::reference()), 0);

    // The endless chains at :a and :b end in blocked nodes, and the test of :X changes :b.
    let body = "ClassAssertion(:A :a) ClassAssertion(:A :b)
        SubClassOf(:A ObjectSomeValuesFrom(:r :A)) SubClassOf(:X ObjectHasValue(:s :b))
        SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:s) :X) ObjectAllValuesFrom(:r :Q))
        SubClassOf(:X ObjectUnionOf(:P :V))";
    let controls = Controls::default();
    let answer = settle_body(body, CountedMode::Auto, &controls);
    assert!(answer.holds("b", "A") && !answer.holds("b", "Q"));
    assert!(!answer.holds("X", "P") && !answer.holds("X", "V"));
    assert!(controls.tally.elements_kept.get() > 0);
    let tally = &controls.tally;
    let blocks = [
        &tally.pairwise_blocks,
        &tally.core_blocks,
        &tally.subset_blocks,
    ];
    assert!(blocks.iter().any(|n| n.get() > 0));
}

#[test]
fn a_release_declines_when_no_blocking_condition_is_accepted() {
    let refuse = || Controls {
        fault: Fault::RefuseBlocks,
        refusal_is_failure: false,
        ..Controls::default()
    };
    let controls = refuse();
    let body = "SubClassOf(:A ObjectSomeValuesFrom(:r :A))
        SubClassOf(:B ObjectSomeValuesFrom(:r :C)) SubClassOf(:B ObjectUnionOf(:X :Y))";
    assert_eq!(satisfiable(body, Some("A"), &controls), None);
    // One refusal for each condition, with no retry of the narrowest one.
    assert_eq!(controls.tally.rejected.get(), BLOCKING.len());
    assert_eq!(controls.tally.accepted.get(), 0);
    let controls = refuse();
    assert_eq!(satisfiable(body, Some("B"), &controls), Some(true));
    assert_eq!(controls.tally.rejected.get(), 0);
    // A refused completion leaves no label and no summary behind.
    let controls = refuse();
    let answer = settle_body(
        "SubClassOf(:A ObjectSomeValuesFrom(:r :A)) SubClassOf(owl:Thing :A)",
        CountedMode::Auto,
        &controls,
    );
    assert_eq!(answer, Answer::Declined);
    assert_eq!(controls.tally.harvested.get(), 0);
    assert_eq!(controls.tally.positive_models.get(), 0);
}

#[test]
fn a_pseudo_model_of_a_complement_rules_out_its_own_class() {
    // The candidates of a class are the atoms of its first model, and a model outside a
    // candidate has its complement. The two summaries then always disagree on it.
    let mut body = String::new();
    for i in 0..12 {
        write!(
            body,
            "SubClassOf(:A{i} ObjectUnionOf(:P{i} :Q{i}))
             SubClassOf(:A{i} ObjectSomeValuesFrom(:r :A{}))",
            (i + 1) % 12
        )
        .unwrap();
    }
    let controls = Controls::default();
    let answer = settle_body(&body, CountedMode::Auto, &controls);
    assert!(!answer.holds("A0", "P0"));
    let tally = &controls.tally;
    assert!(tally.merges_tried.get() > 0);
    assert_eq!(tally.merges_made.get(), 0);
}

/// A module, a class to test in it, and a place that its search reaches.
fn interrupted_cases() -> Vec<(Site, String, Option<&'static str>)> {
    let mut hub = String::from("ClassAssertion(ObjectMaxCardinality(2 :r) :hub)");
    let mut linked = String::from(
        "FunctionalObjectProperty(:f) ObjectPropertyAssertion(:f :s :x)
         ObjectPropertyAssertion(:f :s :y)",
    );
    for i in 0..200 {
        write!(hub, " ObjectPropertyAssertion(:r :hub :n{i})").unwrap();
        write!(
            linked,
            " ObjectPropertyAssertion(:r :x :n{i}) ObjectPropertyAssertion(:q :m{i} :y)
              ClassAssertion(:C{i} :x) ClassAssertion(:D{i} :y)"
        )
        .unwrap();
    }
    // Six groups of three, where only members of two groups differ. No seven of them differ
    // from each other, which the search finds out by trying every choice from the groups.
    let mut clique = String::from("ClassAssertion(ObjectMinCardinality(7 :r) :hub)");
    for i in 0..18 {
        write!(clique, " ObjectPropertyAssertion(:r :hub :n{i})").unwrap();
        for j in (i / 3 + 1) * 3..18 {
            write!(clique, " DifferentIndividuals(:n{i} :n{j})").unwrap();
        }
    }
    // Every merge with a new nominal joins two long labels.
    let mut nominals = nominal_chain(6);
    for i in 0..4000 {
        write!(nominals, " SubClassOf(:A0 :M{i}) SubClassOf(:A1 :M{i})").unwrap();
    }
    let mut chain = String::from("ClassAssertion(:A0 :a)");
    for i in 0..200 {
        write!(chain, " ObjectPropertyAssertion(:r :i{i} :i{})", i + 1).unwrap();
    }
    vec![
        (Site::Merge, linked, None),
        (Site::NewNominals, nominals, Some("A6")),
        (Site::NominalClique, nominal_chain(6), Some("A6")),
        (Site::Pairs, hub, None),
        (Site::Clique, clique, None),
        (Site::Validation, chain, None),
    ]
}

/// Runs the test of an interrupted case under limits that see the flag of its place.
/// Gives the outcome, whether the place was reached and the steps taken.
fn interrupt(
    (site, body, name): &(Site, String, Option<&'static str>),
    limits: impl FnOnce(&Arc<AtomicBool>) -> Limits,
    refuse_memory: bool,
    mut work: usize,
) -> (Result<Option<bool>, Error>, bool, usize) {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let flag = Arc::new(AtomicBool::new(false));
    let limits = limits(&flag);
    let seen = Arc::clone(&flag);
    let peak = Cell::new(0);
    let admit = |n: usize| {
        let taken = !(refuse_memory && seen.load(Relaxed)) && n <= 1 << 28;
        if taken {
            peak.set(peak.get().max(n));
        }
        taken
    };
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let controls = Controls {
        alarm: Some((*site, Arc::clone(&flag))),
        ..Controls::default()
    };
    let mut kb = Kb::read_controlled(&rows, CountedMode::ExplicitOnly, &controls, &s)
        .unwrap()
        .unwrap();
    let root: Vec<u32> = name
        .map(|n| intern_class(&mut kb, n, &s))
        .into_iter()
        .collect();
    let base = meter.live() - kb.mem.used;
    let before = work;
    let result = run_test(
        &mut kb,
        &root,
        !root.is_empty(),
        None,
        &mut Vec::new(),
        None,
        None,
        &mut work,
        &mut 0,
        &s,
    );
    assert!(meter.live() >= base, "{site:?}");
    kb.free(&s);
    assert_eq!(meter.live(), 0, "{site:?} leaves nothing charged");
    assert!(meter.peak() <= peak.get(), "{site:?} stays admitted");
    (result, flag.load(Relaxed), before - work)
}

#[test]
fn a_cancelled_search_stops_inside_each_long_scan() {
    for case in interrupted_cases() {
        let plain = |_: &Arc<AtomicBool>| Limits::default();
        let (free, reached, steps) = interrupt(&case, plain, false, WORK);
        assert!(reached, "{:?} is reached", case.0);
        let free = free.unwrap();
        assert!(free.is_some(), "{:?} finishes", case.0);
        let (stopped, reached, taken) = interrupt(
            &case,
            |flag| {
                let flag = Arc::clone(flag);
                Limits {
                    cancelled: Some(Arc::new(move || flag.load(Relaxed))),
                    ..Limits::default()
                }
            },
            false,
            WORK,
        );
        assert!(reached);
        assert!(
            matches!(stopped, Err(Error::Cancelled)),
            "{:?}: {stopped:?}",
            case.0
        );
        assert!(taken <= steps, "{:?}", case.0);
        // The same test on a fresh module is not affected.
        assert_eq!(interrupt(&case, plain, false, WORK).0.unwrap(), free);
    }
}

#[test]
fn a_refused_allocation_after_a_merge_or_a_new_nominal_returns_everything() {
    for case in interrupted_cases() {
        if !matches!(case.0, Site::Merge | Site::NewNominals) {
            continue;
        }
        let (stopped, reached, _) = interrupt(&case, |_| Limits::default(), true, WORK);
        assert!(reached);
        assert!(
            matches!(stopped, Err(Error::Memory { .. })),
            "{:?}: {stopped:?}",
            case.0
        );
    }
}

#[test]
fn a_merge_is_refused_at_any_size_of_memory() {
    let (_, body, _) = interrupted_cases().swap_remove(0);
    let axioms = ontology(&body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits::default();
    let run = |cap: usize| {
        let admit = |n: usize| n <= cap;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let read = Kb::read(&rows, &s);
        let after_read = meter.peak();
        let result = match read {
            Err(e) => Err(e),
            Ok(kb) => {
                let mut kb = kb.unwrap();
                let result = run_test(
                    &mut kb,
                    &[],
                    false,
                    None,
                    &mut Vec::new(),
                    None,
                    None,
                    &mut { WORK },
                    &mut 0,
                    &s,
                );
                kb.free(&s);
                result
            }
        };
        assert_eq!(meter.live(), 0, "a cap of {cap}");
        assert!(meter.peak() <= cap);
        (result, after_read, meter.peak())
    };
    let (whole, after_read, peak) = run(1 << 28);
    assert_eq!(whole.unwrap(), Some(true));
    assert!(peak > after_read);
    let mut refused = 0;
    for i in 0..24 {
        let cap = after_read + (peak - after_read) * i / 24;
        match run(cap).0 {
            Err(Error::Memory { .. }) => refused += 1,
            Ok(Some(true)) => {}
            other => panic!("a cap of {cap} gives {other:?}"),
        }
    }
    assert!(refused > 0);
    assert_eq!(run(peak).0.unwrap(), Some(true));
}

#[test]
fn a_clique_search_ends_at_its_work_bound() {
    let case = interrupted_cases().swap_remove(4);
    assert_eq!(case.0, Site::Clique);
    let run = |work| interrupt(&case, |_| Limits::default(), false, work);
    let (free, _, steps) = run(WORK);
    assert!(free.unwrap().is_some());
    let (short, reached, taken) = run(steps - 1);
    assert!(reached);
    assert_eq!(short.unwrap(), None);
    assert!(taken < steps);
    // The bound is on steps alone, so it stops at the same step every time.
    assert_eq!(run(steps - 1).2, taken);
    assert!(run(steps).0.unwrap().is_some());
}

/// Completes the graph of a module and gives it to `f` before the search ends.
fn completed(body: &str, limits: &Limits, f: impl FnOnce(&mut Search<'_, '_, '_>)) {
    completed_with(body, CountedMode::ExplicitOnly, limits, f);
}

fn completed_with(
    body: &str,
    mode: CountedMode,
    limits: &Limits,
    f: impl FnOnce(&mut Search<'_, '_, '_>),
) {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch_with(limits, |s| {
        let mut kb = Kb::read_with_mode(&rows, mode, s).unwrap().unwrap();
        let mut work = WORK;
        let mut search = Search::new(&mut kb, s, &mut work);
        assert_eq!(search.run(&[], false, None).unwrap(), Some(true));
        f(&mut search);
        drop(search);
        kb.free(s);
    });
}

/// `n` neighbours of `:hub` over `:r`.
fn star(n: usize) -> String {
    (0..n)
        .map(|i| format!(" ObjectPropertyAssertion(:r :hub :n{i})"))
        .collect()
}

/// A restriction over a property that no edge has is still read against every neighbour.
#[test]
fn the_check_counts_neighbours_that_a_restriction_passes_over() {
    let entries = |body: &str| {
        let controls = Controls::default();
        assert_eq!(satisfiable(body, None, &controls), Some(true));
        controls.tally.entries_checked.get()
    };
    let (neighbours, properties) = (300, 40);
    let star = star(neighbours);
    let plain = entries(&star);
    type Kind = fn(usize) -> String;
    let kinds: [(&str, Kind); 4] = [
        ("universal", |i| {
            format!(" ClassAssertion(ObjectAllValuesFrom(:p{i} :F) :hub)")
        }),
        ("at most", |i| {
            format!(" ClassAssertion(ObjectMaxCardinality(1 :p{i} :F) :hub)")
        }),
        ("guard", |i| {
            format!(
                " ClassAssertion(:H :hub)
                  SubClassOf(ObjectIntersectionOf(:H ObjectSomeValuesFrom(:p{i} :F)) :G{i})"
            )
        }),
        // Its one witness is the last neighbour.
        ("at least", |i| {
            format!(
                " ClassAssertion(ObjectSomeValuesFrom(:p{i} :F) :hub) ClassAssertion(:F :z)
                  ObjectPropertyAssertion(:p{i} :hub :z)"
            )
        }),
    ];
    for (name, kind) in kinds {
        let mut body = star.clone();
        for i in 0..properties {
            body.push_str(&kind(i));
        }
        let read = entries(&body) - plain;
        assert!(read >= neighbours * properties, "{name}: {read}");
    }
}

#[test]
fn a_choice_is_charged_beside_the_spare_room_of_its_alternatives() {
    completed("ClassAssertion(:A :a)", &Limits::default(), |search| {
        let x = search.st.nom_node[0];
        let mut alts = Leased::new(&search.mem);
        for _ in 0..65 {
            alts.push(Alt::Add(x, TOP), &mut search.mem, search.s)
                .unwrap();
        }
        let capacity = alts.vec.capacity();
        // The spare room alone is more than a choice takes.
        assert!((capacity - alts.len()) * size_of::<Alt>() > 2 * size_of::<Choice>());
        search.choose_leased(alts, 0).unwrap();
        let choice = search.stack.last().unwrap();
        assert_eq!(choice.alts.capacity(), capacity);
        assert!(choice.bytes >= capacity * size_of::<Alt>() + size_of::<Choice>());
        let other = search.mem.other;
        search
            .choose([Alt::Add(x, TOP), Alt::Add(x, TOP)], 0)
            .unwrap();
        let added = 2 * size_of::<Alt>() + size_of::<Choice>();
        assert!(search.stack.last().unwrap().bytes >= added);
        assert!(search.mem.other >= other + added);
    });
}

#[test]
fn a_copied_buffer_is_admitted_before_it_is_made() {
    let limits = Limits::default();
    let open = Cell::new(true);
    let admit = |_: usize| open.get();
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut mem = Ledger::new(&meter);
    let entries = vec![7u32; 4 * CHUNK];
    let copy = Leased::of(&entries, &mut mem, &s).unwrap();
    assert_eq!(&*copy, &entries[..]);
    assert_eq!(mem.nodes.get(), size_of_val(&entries[..]));
    drop(copy);
    assert_eq!(mem.nodes.get(), 0);
    drop(mem);
    assert_eq!(meter.live(), 0);
    open.set(false);
    // A meter only asks above its earlier peak, so the refusal needs a new one.
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    let mut mem = Ledger::new(&meter);
    let refused = Leased::of(&entries, &mut mem, &s);
    assert!(matches!(refused, Err(Error::Memory { .. })));
    assert_eq!(mem.nodes.get(), 0);
}

#[test]
fn the_edge_rules_charge_their_temporary_buffers() {
    let mut body = String::from(
        "ObjectPropertyAssertion(:t :a :b) ClassAssertion(ObjectSomeValuesFrom(:u :B) :a)
         ObjectPropertyAssertion(:r0 :c :d)",
    );
    for i in 1..200 {
        write!(body, " SubObjectPropertyOf(:r0 :r{i})").unwrap();
    }
    for i in 0..300 {
        write!(body, " ClassAssertion(:C{i} :a)").unwrap();
    }
    completed(&body, &Limits::default(), |search| {
        // The assertion with the most superproperties is the one over `:r0`.
        let r = (search.kb.obj_assertions.iter())
            .map(|a| a.2)
            .max_by_key(|&r| search.kb.sup[r as usize].len())
            .unwrap();
        let above = search.kb.sup[r as usize].len();
        assert!(above >= 200);
        let (a, _, _) = search.kb.obj_assertions[0];
        let a = search.st.nom_node[a as usize];
        let child = search.st.nodes[a as usize].children[0];
        let b = search.st.nodes[a as usize].links[0].0;
        let label = search.st.nodes[a as usize].label.len();
        assert!(label >= 300);
        let mut charged =
            |name: &str, least: usize, run: &mut dyn FnMut(&mut Search<'_, '_, '_>)| {
                let before = search.mem.leased.get();
                run(search);
                let bytes = search.mem.leased.get() - before;
                assert!(bytes >= least, "{name}: {bytes} of {least}");
            };
        let new = above * size_of::<u32>();
        charged("a tree edge", new, &mut |s| s.link(child, r, 0).unwrap());
        charged("a nominal edge", new, &mut |s| {
            s.link_graph(a, b, r, 0).unwrap()
        });
        let copy = label * size_of::<(u32, u32)>();
        charged("a loop", new + copy, &mut |s| s.add_self(a, r, 0).unwrap());
    });
}

#[test]
fn the_scans_over_neighbours_ask_the_caller_every_32_entries() {
    let polls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&polls);
    let limits = Limits {
        cancelled: Some(Arc::new(move || {
            count.fetch_add(1, Relaxed);
            false
        })),
        ..Limits::default()
    };
    let neighbours = 640;
    let body = format!("{} ClassAssertion(:C :c)", star(neighbours));
    completed(&body, &limits, |search| {
        let (hub, _, r) = search.kb.obj_assertions[0];
        let hub = search.st.nom_node[hub as usize];
        let q = intern_class(search.kb, "C", search.s);
        let not = search.kb.not(q, search.s).unwrap();
        let mut asked = |name: &str, run: &mut dyn FnMut(&mut Search<'_, '_, '_>)| {
            let before = polls.load(Relaxed);
            run(search);
            let asked = polls.load(Relaxed) - before;
            assert!(asked >= neighbours / 32, "{name}: {asked}");
        };
        asked("witnesses", &mut |s| {
            assert!(s.collect_most_witnesses(hub, r, q, 1, 0).unwrap().is_none());
        });
        asked("choose", &mut |s| {
            let open = s.find_choose_neighbour(hub, r, q, not, neighbours as u64);
            assert_eq!(open.unwrap(), None);
        });
        asked("new nominals", &mut |s| {
            assert!(s.nn_applicable(hub, 1, r, q).unwrap().is_none());
        });
    });
}

/// The class `:A` and the individual `:i` are each in `groups` groups that `:hub` is not in,
/// and `:hub` is in as many of its own.
fn apart(groups: usize) -> String {
    let mut body = String::from("ClassAssertion(:D :hub) ClassAssertion(:E :e)");
    // An axiom over fewer classes is read as pairs and makes no group.
    let wide: String = (0..PAIRWISE_DISJOINT).map(|j| format!(" :B{j}")).collect();
    for k in 0..groups {
        write!(
            body,
            " DisjointClasses(:A{wide} :C{k}) DifferentIndividuals(:i :x{k})
              DifferentIndividuals(:hub :y{k})"
        )
        .unwrap();
    }
    body
}

/// Counts the entries of a scan and how often the caller is asked meanwhile.
fn scanned(body: &str, f: impl FnOnce(&mut Search<'_, '_, '_>)) -> (usize, usize) {
    let polls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&polls);
    let limits = Limits {
        cancelled: Some(Arc::new(move || {
            count.fetch_add(1, Relaxed);
            false
        })),
        ..Limits::default()
    };
    let mut seen = (0, 0);
    completed(body, &limits, |search| {
        let before = (search.s.work.get(), polls.load(Relaxed));
        f(search);
        seen = (
            search.s.work.get() - before.0,
            polls.load(Relaxed) - before.1,
        );
    });
    seen
}

fn node_of(search: &Search<'_, '_, '_>, name: &str) -> (u32, u32) {
    let i = search.kb.ind_of[&Individual::named(format!("urn:t:{name}"))];
    (i, search.st.nom_node[i as usize])
}

#[test]
fn the_scans_over_groups_count_every_group_and_ask_the_caller() {
    let groups = 640;
    let body = apart(groups);
    type Kind = fn(&mut Search<'_, '_, '_>) -> u32;
    let kinds: [(&str, Kind); 2] = [
        ("class", |search| intern_class(search.kb, "A", search.s)),
        ("individual", |search| {
            let i = node_of(search, "i").0;
            search.kb.intern(Con::Nom(i), search.s).unwrap()
        }),
    ];
    completed(&body, &Limits::default(), |search| {
        let a = search.kb.atom_of[&class("A")];
        let i = node_of(search, "i").0;
        assert_eq!(search.kb.atom_disj_groups[a as usize].len(), groups);
        assert_eq!(search.kb.ind_diff_groups[i as usize].len(), groups);
    });
    for (name, con) in kinds {
        let counted = |(entries, asked): (usize, usize), rule: &str| {
            assert!(entries >= groups, "{name}, {rule}: {entries}");
            assert!(asked >= groups / 32, "{name}, {rule}: {asked}");
        };
        let seen = scanned(&body, |search| {
            let hub = node_of(search, "hub").1;
            let c = con(search);
            let not = search.kb.not(c, search.s).unwrap();
            assert!(!search.has_or_disjoint(hub, not).unwrap());
        });
        counted(seen, "choose");
        // The disjunction waits on the queue, and nothing else is left to do.
        let seen = scanned(&body, |search| {
            let hub = node_of(search, "hub").1;
            let mut ds = [con(search), intern_class(search.kb, "E", search.s)];
            ds.sort_unstable();
            let or = search.kb.intern(Con::Or(ds.into()), search.s).unwrap();
            let node = Rc::make_mut(&mut search.st.nodes[hub as usize]);
            let at = node.label.binary_search_by_key(&or, |e| e.0).unwrap_err();
            node.label.insert(at, (or, 0));
            node.label_bits |= 1 << (or % 64);
            search.push_or(hub, or).unwrap();
            assert!(!search.step().unwrap());
            assert_eq!(search.stack.len(), 1);
        });
        counted(seen, "disjunction");
        let seen = scanned(&body, |search| {
            let hub = node_of(search, "hub").1;
            let c = con(search);
            search.add(hub, c, 0).unwrap();
        });
        counted(seen, "insertion");
    }
}

#[test]
fn the_dependency_sets_charge_their_temporary_buffers() {
    scratch(|s| {
        let mut mem = Ledger::new(s.meter);
        let mut deps = Deps::new();
        let n = 4 * CHUNK as u32;
        let even: Vec<u32> = (0..n).map(|l| 2 * l).collect();
        let odd: Vec<u32> = even.iter().map(|l| l + 1).collect();
        let a = deps.intern(&even, &mut mem, s).unwrap();
        let b = deps.intern(&odd, &mut mem, s).unwrap();
        let bytes = 2 * n as usize * size_of::<u32>();
        let before = mem.leased.get();
        let both = deps.union(a, b, &mut mem, s).unwrap();
        assert!(deps.sets[both as usize].iter().copied().eq(0..2 * n));
        assert_eq!(mem.leased.get() - before, bytes);
        let before = mem.leased.get();
        let rest = deps.without(both, 5, &mut mem, s).unwrap();
        assert_eq!(deps.sets[rest as usize].len(), 2 * n as usize - 1);
        assert_eq!(mem.leased.get() - before, bytes);
        // Only the sets that stay are still charged.
        assert_eq!(mem.nodes.get(), 0);
    });
    completed("ClassAssertion(:A :a)", &Limits::default(), |search| {
        let x = search.st.nom_node[0];
        for _ in 0..3 {
            search
                .choose([Alt::Add(x, TOP), Alt::Add(x, TOP)], 0)
                .unwrap();
        }
        let before = search.mem.leased.get();
        search.live_choice_dep().unwrap();
        assert_eq!(search.mem.leased.get() - before, 3 * size_of::<u32>());
    });
}

/// Compares two nodes with one long list each and says whether the scan counts every entry of
/// the list, asks the caller on the way and stops when it has no steps left or is cancelled.
fn metered(
    search: &mut Search<'_, '_, '_>,
    cancelled: &AtomicBool,
    asked: &AtomicUsize,
    entries: usize,
    compare: &dyn Fn(&mut Search<'_, '_, '_>) -> Result<bool, Stop>,
) -> Result<(), String> {
    let s = search.s;
    s.work.set(0);
    asked.store(0, Relaxed);
    let equal = compare(search);
    assert!(matches!(equal, Ok(true)), "the nodes agree: {equal:?}");
    let (read, polls) = (s.work.get(), asked.load(Relaxed));
    s.work.set(ROW_WORK - entries / 2);
    let over = compare(search);
    s.work.set(0);
    cancelled.store(true, Relaxed);
    let stopped = compare(search);
    cancelled.store(false, Relaxed);
    let until = s.work.get();
    s.work.set(0);
    if read >= entries
        && polls >= entries / 32
        && matches!(over, Err(Stop::Over))
        && matches!(stopped, Err(Stop::Fail(Error::Cancelled)))
        && until <= 32
    {
        return Ok(());
    }
    Err(format!(
        "{read} entries, {polls} polls, {over:?} without steps, {stopped:?} after {until}"
    ))
}

/// Limits that count how often the caller is asked and stop once the flag is set.
fn watched() -> (Limits, Arc<AtomicBool>, Arc<AtomicUsize>) {
    let cancelled = Arc::new(AtomicBool::new(false));
    let asked = Arc::new(AtomicUsize::new(0));
    let (flag, count) = (Arc::clone(&cancelled), Arc::clone(&asked));
    let limits = Limits {
        cancelled: Some(Arc::new(move || {
            count.fetch_add(1, Relaxed);
            flag.load(Relaxed)
        })),
        ..Limits::default()
    };
    (limits, cancelled, asked)
}

/// Two nodes without entries under two parents without entries, as `[p, q, t, x]`.
fn two_nodes(search: &mut Search<'_, '_, '_>) -> [u32; 4] {
    let p = search.node(u32::MAX).unwrap();
    let q = search.node(u32::MAX).unwrap();
    let nodes = [p, q, search.node(p).unwrap(), search.node(q).unwrap()];
    for y in nodes {
        let node = Rc::make_mut(&mut search.st.nodes[y as usize]);
        node.label.clear();
        node.up.clear();
        (node.sig, node.links_sig, node.label_bits) = (0, 0, 0);
    }
    nodes
}

#[test]
fn exact_blocking_counts_every_entry_and_asks_the_caller() {
    let n = 640;
    let mut body = String::from("ClassAssertion(:C0 :a)");
    for i in 0..n {
        write!(body, " Declaration(Class(:C{i}))").unwrap();
    }
    type Change = fn(&mut Node, &[(u32, u32)]);
    let label: Change = |node, label| node.label = label.to_vec();
    let loops: Change = |node, label| node.self_roles = label.to_vec();
    let links: Change = |node, label| node.links = label.iter().map(|e| (0, e.0, 0)).collect();
    let up: Change = |node, label| node.up = label.to_vec();
    // The list to fill, whether the parents have it, whether they differ, and the entries.
    let cases = [
        ("label", label, false, false, n),
        ("loops", loops, false, false, n),
        ("links", links, false, false, n),
        ("properties from the parent", up, false, false, n),
        ("label of the parent", label, true, false, n),
        ("loops of the parent", loops, true, false, n),
        ("links of the parent", links, true, false, n),
        ("label under other parents", label, false, true, 2 * n),
    ];
    let mut wrong = Vec::new();
    for (name, change, parents, differ, entries) in cases {
        let (limits, cancelled, asked) = watched();
        completed(&body, &limits, |search| {
            let mut long: Vec<(u32, u32)> = (0..n)
                .map(|i| (intern_class(search.kb, &format!("C{i}"), search.s), 0))
                .collect();
            long.sort_unstable();
            let [p, q, t, x] = two_nodes(search);
            for y in if parents { [p, q] } else { [t, x] } {
                change(Rc::make_mut(&mut search.st.nodes[y as usize]), &long);
            }
            Rc::make_mut(&mut search.st.nodes[p as usize]).sig = u64::from(differ);
            search.blocking = Blocking::Core;
            search.kb.counted.safe_forward_nominals = true;
            let compare = |search: &mut Search<'_, '_, '_>| Ok(search.can_block(t, x)?);
            if let Err(e) = metered(search, &cancelled, &asked, entries, &compare) {
                wrong.push(format!("{name}: {e}"));
            }
            // Subset blocking reads the loops and the links in the same way.
            if name == "loops" || name == "links" {
                let compare = |search: &mut Search<'_, '_, '_>| search.can_subset_block(t, x);
                if let Err(e) = metered(search, &cancelled, &asked, entries, &compare) {
                    wrong.push(format!("{name} for a subset: {e}"));
                }
            }
        });
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_comparison_of_two_proxies_counts_every_entry_and_asks_the_caller() {
    let n = 640;
    // A number this large is only read through a plan.
    let body = "ClassAssertion(:A :a) ClassAssertion(ObjectSomeValuesFrom(:s :A) :a)
         SubClassOf(:A ObjectExactCardinality(1000 :r :F))";
    let ids: Box<[u32]> = (0..n as u32).collect();
    let none = || SemanticRegionKey {
        roles: Box::new([]),
        pos: Box::new([]),
        neg: Box::new([]),
    };
    let slot = || AnchorSlot {
        rep: 0,
        required_roles: Box::new([]),
        chosen_roles: Box::new([]),
        interface_type: Box::new([]),
        dep: 0,
    };
    let region = |change: &dyn Fn(&mut SemanticRegionKey)| {
        let mut region = none();
        change(&mut region);
        (region, vec![slot()], 1)
    };
    let anchors = |change: &dyn Fn(&mut AnchorSlot)| {
        let mut slot = slot();
        change(&mut slot);
        (none(), vec![slot], 1)
    };
    let cases = [
        ("roles", region(&|r| r.roles = ids.clone())),
        ("concepts", region(&|r| r.pos = ids.clone())),
        ("excluded concepts", region(&|r| r.neg = ids.clone())),
        ("chosen roles", anchors(&|a| a.chosen_roles = ids.clone())),
        (
            "type of an anchor",
            anchors(&|a| a.interface_type = ids.iter().map(|&c| (c, true)).collect()),
        ),
        ("anchors", (none(), vec![slot(); n], 1)),
        ("plans", (none(), vec![slot()], n)),
    ];
    let mut wrong = Vec::new();
    for (name, (region, anchor_slots, plans)) in cases {
        let (limits, cancelled, asked) = watched();
        completed_with(body, CountedMode::CountedOnly, &limits, |search| {
            let shared = (search.st.nodes.iter())
                .find_map(|node| node.count_plans.first())
                .map(|plan| Rc::clone(&plan.shared))
                .unwrap();
            let plan = |comp| {
                Rc::new(CountPlanState {
                    comp,
                    shared: Rc::clone(&shared),
                    children: Vec::new(),
                    anchor_slots: anchor_slots.clone(),
                    enum_complete: true,
                    plan_dep: 0,
                    interface_sig: 0,
                    bytes: 0,
                    live: Rc::default(),
                })
            };
            let [p, q, t, x] = two_nodes(search);
            for (parent, y) in [(p, t), (q, x)] {
                let node = Rc::make_mut(&mut search.st.nodes[parent as usize]);
                node.count_plans = vec![plan(1); plans - 1];
                node.count_plans.push(plan(0));
                let node = Rc::make_mut(&mut search.st.nodes[y as usize]);
                node.proxy = Some(ProxyEdge {
                    owner: parent,
                    comp: 0,
                    region: region.clone(),
                    multiplicity: 1,
                    existence_dep: 0,
                });
            }
            assert!(search.kb.counted.active);
            let compare =
                |search: &mut Search<'_, '_, '_>| Ok(search.exact_blocker(&[t], x)? == Some(t));
            if let Err(e) = metered(search, &cancelled, &asked, n, &compare) {
                wrong.push(format!("{name}: {e}"));
            }
        });
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
