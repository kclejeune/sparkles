//! The negative existential restrictions that the automata of the Horn rules unfold leave
//! the index's table of existentials when the reduced automaton keeps the word of one
//! letter (roadmap item 693). Each fixture is classified with the entries left out, as by
//! default, and with every one kept, which must give the same answer, and the answers
//! that the fixture is written for are checked by name.

use super::horn::{UnfoldedExist, with_unfolded_exist};
use super::index::Index;
use super::{Classifier, Limits};
use crate::model::*;
use crate::ofn_read;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const THING: &str = "http://www.w3.org/2002/07/owl#Thing";
const NOTHING: &str = "http://www.w3.org/2002/07/owl#Nothing";

fn doc(body: &str) -> Vec<Axiom> {
    ofn_read::parse(&format!(
        "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
    ))
    .unwrap()
    .axioms
}

fn ex(n: &str) -> String {
    format!("http://ex.org/{n}")
}

/// The classes of the axioms' signatures, with `owl:Thing` and `owl:Nothing`.
fn classes(axioms: &[Axiom]) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = axioms
        .iter()
        .flat_map(|a| a.signature())
        .filter_map(|e| match e {
            Entity::Class(c) => Some(c.as_str().to_string()),
            _ => None,
        })
        .collect();
    out.insert(THING.to_string());
    out.insert(NOTHING.to_string());
    out
}

/// Whether the Horn rules gave the answer of the classifier's last run. The run's final
/// build sent its axioms to the Horn normalization and not to that of Tier D, which then
/// indexed no clause, the Horn rules took axioms outside OWL 2 EL, and they stayed within
/// their budget.
fn horn_answered(k: &Classifier, stats: &super::Stats) -> bool {
    k.sat.horn_tried
        && !k.sat.dl_tried
        && stats.clauses == 0
        && stats.outside_el.taken > 0
        && !stats.horn_over_budget
}

/// The subsumptions between `classes` in a taxonomy.
fn pairs(t: &super::Taxonomy, classes: &BTreeSet<String>) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for a in classes {
        for b in classes {
            if t.is_subclass(&Class::new(a.clone()), &Class::new(b.clone())) {
                out.insert((a.clone(), b.clone()));
            }
        }
    }
    out
}

/// The subsumptions between `classes` of a classification in `mode`.
fn answer(
    k: &mut Classifier,
    limits: &Limits,
    classes: &BTreeSet<String>,
    mode: UnfoldedExist,
) -> BTreeSet<(String, String)> {
    answer_run(k, limits, classes, mode).0
}

/// [`answer`], and whether the classification kept the contexts of the run before it.
fn answer_run(
    k: &mut Classifier,
    limits: &Limits,
    classes: &BTreeSet<String>,
    mode: UnfoldedExist,
) -> (BTreeSet<(String, String)>, bool) {
    let out = with_unfolded_exist(mode, || k.classify(limits)).unwrap();
    (pairs(&out.taxonomy, classes), out.stats.incremental)
}

/// The entries of the table of existentials in each mode, for the index of `axioms`.
fn entries_both(axioms: &[Axiom]) -> (usize, usize) {
    let ks: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
    let of = |mode| {
        with_unfolded_exist(mode, || {
            super::tests::horn_index_of_kinds(&ks).expect("a run with the Horn rules")
        })
    };
    (
        entries(&of(UnfoldedExist::Kept)),
        entries(&of(UnfoldedExist::Dropped)),
    )
}

/// The entries of the table of existentials, counted over every expression of the index
/// that the normalization made.
fn entries(ix: &Index) -> usize {
    let n = ix.horn.as_ref().expect("a run with the Horn rules").base;
    (0..n).map(|e| ix.exist_of(ix.head(e)).len()).sum()
}

/// The fixtures, the subsumptions each is written for, and whether the default leaves
/// out an entry of the table.
struct Case {
    name: &'static str,
    body: &'static str,
    want: &'static [(&'static str, &'static str)],
    drops: bool,
}

const CASES: &[Case] = &[
    // a transitive property and its inverse, with links both ways, as on Uberon
    Case {
        name: "transitive-inverse",
        body: "TransitiveObjectProperty(:p)
InverseObjectProperties(:p :hp)
SubClassOf(:A ObjectSomeValuesFrom(:p :B))
SubClassOf(:B ObjectSomeValuesFrom(:p :C))
SubClassOf(:C ObjectSomeValuesFrom(:hp :D))
EquivalentClasses(:X ObjectSomeValuesFrom(:p :C))
EquivalentClasses(:Y ObjectSomeValuesFrom(:hp :D))
EquivalentClasses(:Z ObjectSomeValuesFrom(:hp :A))
SubClassOf(:E ObjectAllValuesFrom(:p :F))",
        want: &[("A", "X"), ("B", "X"), ("C", "Y")],
        drops: true,
    },
    // a link by a subproperty of the restriction's property
    Case {
        name: "subrole",
        body: "TransitiveObjectProperty(:p)
InverseObjectProperties(:p :hp)
SubObjectPropertyOf(:r :p)
SubClassOf(:A ObjectSomeValuesFrom(:r :B))
SubClassOf(:B ObjectSomeValuesFrom(:r :C))
SubClassOf(:D ObjectSomeValuesFrom(:hp :A))
EquivalentClasses(:X ObjectSomeValuesFrom(:p :C))
SubClassOf(:E ObjectAllValuesFrom(:p :F))",
        want: &[("A", "X"), ("B", "X")],
        drops: true,
    },
    // a loop by the restriction's property, from a self restriction
    Case {
        name: "loop",
        body: "TransitiveObjectProperty(:p)
InverseObjectProperties(:p :hp)
SubClassOf(:A ObjectHasSelf(:p))
SubClassOf(:A :C)
SubClassOf(:B ObjectSomeValuesFrom(:hp :A))
EquivalentClasses(:X ObjectSomeValuesFrom(:p :C))
SubClassOf(:E ObjectAllValuesFrom(:p :F))",
        want: &[("A", "X")],
        drops: true,
    },
    // property assertions between individuals, read through a nominal
    Case {
        name: "individuals",
        body: "TransitiveObjectProperty(:p)
InverseObjectProperties(:p :hp)
ObjectPropertyAssertion(:p :a :b)
ObjectPropertyAssertion(:p :b :c)
ObjectPropertyAssertion(:hp :d :a)
ClassAssertion(:C :c)
EquivalentClasses(:N ObjectOneOf(:a))
EquivalentClasses(:X ObjectSomeValuesFrom(:p :C))
SubClassOf(:E ObjectAllValuesFrom(:p :F))",
        want: &[("N", "X")],
        drops: true,
    },
    // a restriction kept on the composed links of a left-linear chain beside an unfolded
    // one over a superproperty of the chain's result, which has an inverse link
    Case {
        name: "kept-beside-unfolded",
        body: "SubObjectPropertyOf(ObjectPropertyChain(:reg :po) :reg)
TransitiveObjectProperty(:po)
SubObjectPropertyOf(:reg :s)
InverseObjectProperties(:s :si)
SubClassOf(:A ObjectSomeValuesFrom(:reg :B))
SubClassOf(:B ObjectSomeValuesFrom(:po :C))
SubClassOf(:D ObjectSomeValuesFrom(:si :A))
EquivalentClasses(:X ObjectSomeValuesFrom(:reg :C))
EquivalentClasses(:Y ObjectSomeValuesFrom(:s :C))
EquivalentClasses(:W ObjectSomeValuesFrom(:si :Y))
SubClassOf(:E ObjectAllValuesFrom(:s :F))",
        want: &[("A", "X"), ("A", "Y"), ("D", "W")],
        drops: true,
    },
    // the same chain without the inverse link, whose restrictions all stay composed
    Case {
        name: "kept",
        body: "SubObjectPropertyOf(ObjectPropertyChain(:reg :po) :reg)
TransitiveObjectProperty(:po)
SubClassOf(:A ObjectSomeValuesFrom(:reg :B))
SubClassOf(:B ObjectSomeValuesFrom(:po :C))
EquivalentClasses(:X ObjectSomeValuesFrom(:reg :C))
SubClassOf(:E ObjectAllValuesFrom(:reg :F))",
        want: &[("A", "X")],
        drops: false,
    },
];

#[test]
fn the_unfolded_negative_existentials_leave_the_table() {
    for case in CASES {
        let body = case.body;
        let kept = with_unfolded_exist(UnfoldedExist::Kept, || super::tests::horn_index_of(body));
        let dropped =
            with_unfolded_exist(UnfoldedExist::Dropped, || super::tests::horn_index_of(body));
        let (k, d) = (entries(&kept), entries(&dropped));
        assert!(d <= k, "{}: {d} entries against {k}", case.name);
        assert_eq!(
            d < k,
            case.drops,
            "{}: {d} entries against {k} kept",
            case.name
        );
    }
}

#[test]
fn the_fixtures_answer_the_same_without_the_entries() {
    for case in CASES {
        let axioms = doc(case.body);
        let classes = classes(&axioms);
        for threads in [1, 4] {
            let limits = Limits {
                threads,
                ..Limits::default()
            };
            let mut k = Classifier::of(&axioms);
            let dropped = answer(&mut k, &limits, &classes, UnfoldedExist::Dropped);
            assert!(
                k.excluded().is_empty(),
                "{}: {:#?}",
                case.name,
                k.excluded()
            );
            let mut k = Classifier::of(&axioms);
            let kept = answer(&mut k, &limits, &classes, UnfoldedExist::Kept);
            assert_eq!(dropped, kept, "{} on {threads} threads", case.name);
            for (a, b) in case.want {
                assert!(
                    dropped.contains(&(ex(a), ex(b))),
                    "{}: {a} ⊑ {b} on {threads} threads",
                    case.name
                );
            }
        }
    }
}

/// A link by the inverse property, added as a class axiom to a run whose restriction
/// stays on composed links, makes the automaton of the restriction's inverse run against a
/// link, so that the edit unfolds the restriction and drops its entry, and removing the
/// link keeps it composed again. The base declares the inverse, so that the edit is one of
/// class axioms only. An unrelated edit of a run that dropped the entry keeps
/// the run's contexts. Each step answers as a fresh classifier of the same axioms does.
#[test]
fn edits_that_unfold_a_kept_restriction_answer_as_a_fresh_run() {
    let mut base = doc(CASES
        .iter()
        .find(|c| c.name == "kept")
        .expect("the fixture")
        .body);
    base.extend(doc("InverseObjectProperties(:reg :ri)"));
    let link = doc("SubClassOf(:D ObjectSomeValuesFrom(:ri :A))");
    let unrelated = doc("SubClassOf(:Z :A)");
    let mut all = base.clone();
    all.extend(link.iter().cloned());
    let mut more = all.clone();
    more.extend(unrelated.iter().cloned());
    // the edit is what unfolds the restriction and drops its entry
    let (k0, d0) = entries_both(&base);
    assert_eq!(k0, d0, "the chain keeps the restriction composed");
    let (k1, d1) = entries_both(&all);
    assert!(d1 < k1, "the inverse link unfolds it: {d1} against {k1}");
    let classes = classes(&more);
    let limits = Limits::default();
    let fresh = |ax: &[Axiom]| {
        let mut k = Classifier::of(ax);
        answer(&mut k, &limits, &classes, UnfoldedExist::Dropped)
    };
    let mut k = Classifier::of(&base);
    let before = answer(&mut k, &limits, &classes, UnfoldedExist::Dropped);
    assert_eq!(before, fresh(&base));
    k.add(&link);
    let after = answer(&mut k, &limits, &classes, UnfoldedExist::Dropped);
    assert_eq!(after, fresh(&all), "after adding the inverse link");
    assert!(after.contains(&(ex("A"), ex("X"))), "A ⊑ X");
    k.add(&unrelated);
    let (got, incremental) = answer_run(&mut k, &limits, &classes, UnfoldedExist::Dropped);
    assert!(incremental, "an unrelated class axiom keeps the contexts");
    assert_eq!(got, fresh(&more), "after the unrelated edit");
    k.remove(&unrelated);
    k.remove(&link);
    let again = answer(&mut k, &limits, &classes, UnfoldedExist::Dropped);
    assert_eq!(again, before, "after removing both again");
}

/// A restriction over a property above the universal property keeps its entry, since its
/// automaton's universals are facts of a universal property, which a later build over the
/// same interner marks so that R4 passes over them. Two classifications over one
/// classifier answer as fresh ones do in each mode.
#[test]
fn a_restriction_over_a_universal_property_keeps_its_entry() {
    let axioms = doc("SubObjectPropertyOf(owl:topObjectProperty :t)
TransitiveObjectProperty(:t)
InverseObjectProperties(:t :ti)
SubClassOf(:A ObjectSomeValuesFrom(:t :B))
SubClassOf(:B ObjectSomeValuesFrom(:ti :C))
EquivalentClasses(:X ObjectSomeValuesFrom(:t :C))
EquivalentClasses(:Y ObjectSomeValuesFrom(:ti :X))
SubClassOf(:E ObjectAllValuesFrom(:t :F))");
    let edit = doc("SubClassOf(:G :A)");
    let mut all = axioms.clone();
    all.extend(edit.iter().cloned());
    let ks: Vec<&AxiomKind> = all.iter().map(|a| &a.kind).collect();
    assert!(
        super::tests::horn_index_of_kinds(&ks).is_some(),
        "the Horn rules take the fixture"
    );
    let (k, d) = entries_both(&all);
    assert!(k > 0);
    assert_eq!(k, d, "no entry over a universal property leaves the table");
    let classes = classes(&all);
    let limits = Limits::default();
    for mode in [UnfoldedExist::Dropped, UnfoldedExist::Kept] {
        let fresh = |ax: &[Axiom]| {
            let mut k = Classifier::of(ax);
            answer(&mut k, &limits, &classes, mode)
        };
        let mut k = Classifier::of(&all);
        let first = answer(&mut k, &limits, &classes, mode);
        assert_eq!(first, fresh(&all), "{mode:?}");
        assert!(first.contains(&(ex("A"), ex("X"))), "{mode:?}: A ⊑ X");
        k.remove(&edit);
        let second = answer(&mut k, &limits, &classes, mode);
        assert_eq!(second, fresh(&axioms), "{mode:?}: after the edit");
        k.add(&edit);
        let third = answer(&mut k, &limits, &classes, mode);
        assert_eq!(third, first, "{mode:?}: after adding it again");
    }
}

/// A chain of three properties into `t` with no told link under `t`. The restriction over
/// `t` is unfolded, since its closure has a chain of three operands, and the run composes
/// no chain. The unfolding makes the restriction a positive existential at the sources of
/// its links, so `t` has links of its own, the pruning keeps the transition by `t⁻`, and
/// the entry leaves the table.
#[test]
fn an_unfolded_restriction_over_a_chain_of_three_drops_its_entry() {
    let body = "SubObjectPropertyOf(ObjectPropertyChain(:a :b :c) :t)
InverseObjectProperties(:a :ai)
InverseObjectProperties(:b :bi)
InverseObjectProperties(:c :ci)
InverseObjectProperties(:t :ti)
SubClassOf(:A ObjectSomeValuesFrom(:a ObjectSomeValuesFrom(:b ObjectSomeValuesFrom(:c :C))))
EquivalentClasses(:X ObjectSomeValuesFrom(:t :C))
SubClassOf(:E ObjectAllValuesFrom(:a :F))";
    let axioms = doc(body);
    let ix = with_unfolded_exist(UnfoldedExist::Dropped, || super::tests::horn_index_of(body));
    assert!(
        ix.roles.comp.is_empty(),
        "the run composes no chain: {:?}",
        ix.roles.comp
    );
    let (k, d) = entries_both(&axioms);
    assert!(d < k, "the entry leaves the table: {d} against {k}");
    let classes = classes(&axioms);
    for threads in [1, 4] {
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let mut c = Classifier::of(&axioms);
        let got = answer(&mut c, &limits, &classes, UnfoldedExist::Dropped);
        assert!(
            got.contains(&(ex("A"), ex("X"))),
            "A ⊑ X on {threads} threads"
        );
        let mut c = Classifier::of(&axioms);
        assert_eq!(got, answer(&mut c, &limits, &classes, UnfoldedExist::Kept));
    }
}

fn dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The cases of the differential fixtures, of the range universals and of the Horn rules
/// with individuals. Disable the rooted run and bound the unrooted disjunctive attempt
/// so that the Horn rules answer whatever they take, on one and four threads.
#[test]
fn the_fixture_suites_answer_the_same_without_the_entries() {
    let mut cases: Vec<PathBuf> = ["dl603", "horn_ranges", "horn_individuals"]
        .iter()
        .flat_map(|d| std::fs::read_dir(dir(d)).unwrap())
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".ofn") && n.matches('.').count() == 1)
        })
        .collect();
    cases.sort();
    let mut differ = 0usize;
    let mut zero_diff_checked = 0usize;
    for case in &cases {
        let axioms = ofn_read::parse(&std::fs::read_to_string(case).unwrap())
            .unwrap()
            .axioms;
        let classes = classes(&axioms);
        let kept = with_unfolded_exist(UnfoldedExist::Kept, || {
            let ks: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
            super::tests::horn_index_of_kinds(&ks)
        });
        let dropped = with_unfolded_exist(UnfoldedExist::Dropped, || {
            let ks: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
            super::tests::horn_index_of_kinds(&ks)
        });
        let drops = match (&kept, &dropped) {
            (Some(k), Some(d)) => entries(k) != entries(d),
            _ => false,
        };
        differ += drops as usize;
        assert!(
            classes.len() > 2,
            "{}: the fixture names classes",
            case.display()
        );
        if !drops {
            if zero_diff_checked >= 3 {
                continue;
            }
            zero_diff_checked += 1;
        }
        for threads in [1, 4] {
            let limits = Limits {
                threads,
                dl_attempt_work: Some(1),
                rooted: false,
                ..Limits::default()
            };
            let mut ka = Classifier::of(&axioms);
            let a = with_unfolded_exist(UnfoldedExist::Dropped, || ka.classify(&limits)).unwrap();
            let mut kb = Classifier::of(&axioms);
            let b = with_unfolded_exist(UnfoldedExist::Kept, || kb.classify(&limits)).unwrap();
            assert!(
                a.taxonomy == b.taxonomy,
                "{} on {threads} threads: the taxonomies",
                case.display()
            );
            if drops {
                assert!(
                    horn_answered(&ka, &a.stats) && horn_answered(&kb, &b.stats),
                    "{} on {threads} threads: the Horn rules answer",
                    case.display()
                );
            }
            assert_eq!(
                pairs(&a.taxonomy, &classes),
                pairs(&b.taxonomy, &classes),
                "{} on {threads} threads",
                case.display()
            );
        }
    }
    assert!(differ > 0, "no fixture leaves an entry out");
    eprintln!("{differ} of {} fixtures leave entries out", cases.len());
}
