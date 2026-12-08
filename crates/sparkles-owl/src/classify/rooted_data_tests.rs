//! Item 1388's data constructs in rooted data attempts (roadmap item 1599). A rooted
//! attempt takes a universal, a maximum or an exact data restriction in a negative
//! position through its dual, and a `DisjointDataProperties` axiom as pairs of the local
//! problem, as an unrooted attempt does. The fixtures of `tests/fixtures/dl1599` carry
//! HermiT 1.4.5's taxonomy beside them, and each one is classified rooted, with counting
//! and without it, on one thread and on four.

use super::differential_tests::oracle_store;
use super::{Consistency, Limits, Saturation};
use crate::model::*;
use crate::ofn_read;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const THING: &str = "http://www.w3.org/2002/07/owl#Thing";
const NOTHING: &str = "http://www.w3.org/2002/07/owl#Nothing";

fn case(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dl1599")
        .join(format!("{name}.ofn"))
}

fn iris(line: &str) -> Vec<String> {
    line.split('<')
        .skip(1)
        .filter_map(|p| p.split_once('>').map(|(iri, _)| iri.to_string()))
        .collect()
}

/// The classes of a reference taxonomy, whether it is consistent, and the subsumptions
/// between its classes, closed under transitivity.
fn reference(text: &str) -> (BTreeSet<String>, bool, BTreeSet<(String, String)>) {
    let mut classes = BTreeSet::new();
    let mut up: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let ns = iris(line);
        classes.extend(ns.iter().cloned());
        if line.starts_with("SubClassOf(") && ns.len() == 2 {
            up.push((ns[0].clone(), ns[1].clone()));
        } else if line.starts_with("EquivalentClasses(") {
            for a in &ns {
                for b in &ns {
                    up.push((a.clone(), b.clone()));
                }
            }
        }
    }
    let above = |a: &str| {
        // every class is below owl:Thing, so it is below what owl:Thing is below too
        let mut seen = BTreeSet::from([a.to_string(), THING.to_string()]);
        let mut stack = vec![a.to_string(), THING.to_string()];
        while let Some(x) = stack.pop() {
            for (s, t) in &up {
                if *s == x && seen.insert(t.clone()) {
                    stack.push(t.clone());
                }
            }
        }
        seen
    };
    let consistent = !above(THING).contains(NOTHING);
    let mut out = BTreeSet::new();
    for a in &classes {
        let seen = above(a);
        let unsat = seen.contains(NOTHING);
        for b in &classes {
            if unsat || seen.contains(b) {
                out.insert((a.clone(), b.clone()));
            }
        }
    }
    (classes, consistent, out)
}

/// The fixtures, each with whether HermiT finds it consistent.
const CASES: &[(&str, bool)] = &[
    // `∀d.R ⊑ C` under a union at a constant and between classes
    ("negative-universal", true),
    ("negative-universal-clash", false),
    // `≤n d ⊑ C` with a functional property at a constant, and `≤0 d` against a universal
    // over the empty range
    ("negative-max", true),
    ("negative-max-clash", false),
    // `=n d.R ⊑ C`, with an exact zero
    ("negative-exact", true),
    ("negative-exact-clash", false),
    // disjoint properties through a subproperty, at a constant and between classes
    ("disjoint-properties", true),
    ("disjoint-properties-clash", false),
    // a universal that holds of a constant only once an equality merges two constants
    ("equality-universal", true),
    ("equality-universal-clash", false),
    // a functional property whose one asserted value lies within the universal's range,
    // which needs the clause of the point and the dual's existential together, so the
    // generator for singleton values must not take the component
    ("ground-functional", true),
    ("ground-functional-clash", false),
    // a key on a subproperty of a property with a universal and a maximum in negative
    // positions, whose rewrite deletes only edges of the key property
    ("key-superproperty", true),
    ("key-superproperty-clash", false),
    // a universal over the complement of one value, whose dual `∃d.{1}` is one value, so
    // the generator for singleton values takes the component
    ("complement-singleton", true),
    ("complement-singleton-clash", false),
];

/// An axiom that needs counting, which makes a run with counting count, over names that
/// no fixture uses.
const COUNTED: &str = "SubClassOf(:Counted ObjectMinCardinality(2 :counted :Filler))";

/// Classifies one fixture rooted and checks the answer against HermiT's: the run takes
/// the data attempt, leaves nothing out, is complete and gives HermiT's consistency and,
/// when consistent, its taxonomy over HermiT's classes. With `counting` the fixture gains
/// [`COUNTED`], so that its run counts.
fn check(name: &str, consistent: bool, counting: bool, threads: usize) {
    let path = case(name);
    let mut text = std::fs::read_to_string(&path).unwrap();
    if counting {
        let end = text.rfind(')').unwrap();
        text.insert_str(end, &format!("{COUNTED}\n"));
    }
    let doc = ofn_read::parse(&text).unwrap();
    let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
    let (classes, want_consistent, want) =
        reference(&oracle_store::require_oracle_string(&path, "hermit").unwrap());
    assert_eq!(want_consistent, consistent, "{name}: the reference");
    let limits = Limits {
        threads,
        counting,
        rooted: true,
        ..Limits::default()
    };
    let at = format!("{name} counting {counting} threads {threads}");
    let mut sat = Saturation::new();
    let out = sat.classify(&kinds, None, &limits).unwrap();
    assert!(sat.dl_data_last, "{at}: {:?}", sat.dl_data_why);
    assert!(sat.dl_data_why.is_none(), "{at}: {:?}", sat.dl_data_why);
    assert!(sat.excluded().is_empty(), "{at}: {:?}", sat.excluded());
    assert!(out.complete && out.complete_for_taken, "{at}");
    assert_eq!(sat.dl_counted, counting, "{at}");
    assert!(
        !out.stats.dl_over_budget && !out.stats.dl_rooted_over && !out.stats.dl_counting_over,
        "{at}: {:?}",
        out.stats
    );
    let want_consistency = if consistent {
        Consistency::Consistent
    } else {
        Consistency::Inconsistent
    };
    assert_eq!(out.consistency, want_consistency, "{at}");
    if !consistent {
        return;
    }
    let mut got = BTreeSet::new();
    for a in &classes {
        for b in &classes {
            if out
                .taxonomy
                .is_subclass(&Class::new(a.clone()), &Class::new(b.clone()))
            {
                got.insert((a.clone(), b.clone()));
            }
        }
    }
    let missing: Vec<_> = want.difference(&got).collect();
    let extra: Vec<_> = got.difference(&want).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "{at}: missing {missing:?}, extra {extra:?}"
    );
}

#[test]
fn rooted_attempts_answer_as_hermit_on_the_negative_data_restrictions() {
    for &(name, consistent) in CASES {
        for counting in [false, true] {
            for threads in [1, 4] {
                check(name, consistent, counting, threads);
            }
        }
    }
}

/// The run of each fixture without a data attempt, as before data attempts, is not
/// complete, so every fixture needs the attempt for its answer. A data key takes the
/// rooted attempt through its rewrite without the probe, so the key fixtures are left out.
#[test]
fn the_runs_without_the_attempt_leave_the_data_axioms_out() {
    for &(name, _) in CASES.iter().filter(|(n, _)| !n.starts_with("key-")) {
        let text = std::fs::read_to_string(case(name)).unwrap();
        let doc = ofn_read::parse(&text).unwrap();
        let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        sat.dl_data_no_probe = true;
        let limits = Limits {
            threads: 1,
            rooted: true,
            ..Limits::default()
        };
        let out = sat.classify(&kinds, None, &limits).unwrap();
        assert!(!sat.dl_data_last, "{name}");
        assert!(
            !out.complete || !sat.excluded().is_empty(),
            "{name}: the run without the attempt is complete"
        );
    }
}

/// The data fixtures of item 603, the generated `data-*` and the hand-written
/// `hand-data-*`, in the default rooted run at one thread and at four: a run that claims
/// a complete answer gives HermiT's consistency and taxonomy, and every subsumption any run
/// answers is one HermiT entails. Before item 1599, 22 of the 56 were complete, and with it
/// 55 are.
#[test]
fn the_data_fixtures_of_item_603_answer_as_hermit_in_rooted_runs() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dl603");
    let mut cases: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                (n.starts_with("data-") || n.starts_with("hand-data-"))
                    && n.ends_with(".ofn")
                    && n.matches('.').count() == 1
            })
        })
        .collect();
    cases.sort();
    assert_eq!(cases.len(), 56);
    let mut complete = [0usize; 2];
    let mut failures = Vec::new();
    for path in &cases {
        let name = path.file_stem().unwrap().to_string_lossy().to_string();
        let doc = ofn_read::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
        let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
        let (classes, consistent, want) =
            reference(&oracle_store::require_oracle_string(path, "hermit").unwrap());
        for (slot, threads) in [1, 4].into_iter().enumerate() {
            let limits = Limits {
                threads,
                rooted: true,
                ..Limits::default()
            };
            let at = format!("{name} threads {threads}");
            let mut sat = Saturation::new();
            let out = sat.classify(&kinds, None, &limits).unwrap();
            if out.consistency != Consistency::Unknown
                && (out.consistency == Consistency::Consistent) != consistent
            {
                failures.push(format!("{at}: consistency {:?}", out.consistency));
                continue;
            }
            if out.consistency != Consistency::Consistent || !consistent {
                if out.complete {
                    complete[slot] += 1;
                }
                continue;
            }
            let mut got = BTreeSet::new();
            for a in &classes {
                for b in &classes {
                    if out
                        .taxonomy
                        .is_subclass(&Class::new(a.clone()), &Class::new(b.clone()))
                    {
                        got.insert((a.clone(), b.clone()));
                    }
                }
            }
            let extra = got.difference(&want).count();
            let missing = want.difference(&got).count();
            if extra > 0 || (out.complete && missing > 0) {
                failures.push(format!(
                    "{at}: complete {}, missing {missing}, extra {extra}",
                    out.complete
                ));
            }
            if out.complete {
                complete[slot] += 1;
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
    assert_eq!(complete, [55, 55]);
}
