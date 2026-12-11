//! The range universals that the Horn normalization leaves out when the ranges of the
//! links that end a role's paths already give them (roadmap item 693). The fixtures of
//! `tests/fixtures/horn_ranges` carry HermiT's taxonomy beside them, and each is
//! classified with the universals left out as the rule says, with every one kept, and,
//! for the cases that need one, with none, which must lose an answer.

use super::differential_tests::oracle_store;

use super::horn::{RangeUniversals, with_range_universals};
use super::{Classifier, Limits};
use crate::model::*;
use crate::ofn_read;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const THING: &str = "http://www.w3.org/2002/07/owl#Thing";
const NOTHING: &str = "http://www.w3.org/2002/07/owl#Nothing";

fn dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn iris(line: &str) -> Vec<String> {
    line.split('<')
        .skip(1)
        .filter_map(|p| p.split_once('>').map(|(iri, _)| iri.to_string()))
        .collect()
}

/// The classes a reference taxonomy names and the subsumptions between them it entails,
/// closed under transitivity.
fn hermit(text: &str) -> (BTreeSet<String>, BTreeSet<(String, String)>) {
    let mut classes = BTreeSet::new();
    let mut up: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let ns = iris(line);
        // the output declares only some of the classes it names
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
    let mut out = BTreeSet::new();
    for a in &classes {
        let mut seen = BTreeSet::from([a.clone(), THING.to_string()]);
        let mut stack = vec![a.clone()];
        while let Some(x) = stack.pop() {
            for (s, t) in &up {
                if *s == x && seen.insert(t.clone()) {
                    stack.push(t.clone());
                }
            }
        }
        let unsat = seen.contains(NOTHING);
        for b in &classes {
            if unsat || seen.contains(b) {
                out.insert((a.clone(), b.clone()));
            }
        }
    }
    (classes, out)
}

/// The subsumptions between `classes` of a classification, and the range universals its
/// normalization left out.
fn answer(
    k: &mut Classifier,
    limits: &Limits,
    classes: &BTreeSet<String>,
    mode: RangeUniversals,
) -> (BTreeSet<(String, String)>, usize) {
    let out = with_range_universals(mode, || k.classify(limits)).unwrap();
    let t = &out.taxonomy;
    let mut pairs = BTreeSet::new();
    for a in classes {
        for b in classes {
            if t.is_subclass(&Class::new(a.clone()), &Class::new(b.clone())) {
                pairs.insert((a.clone(), b.clone()));
            }
        }
    }
    (pairs, out.stats.horn_ranges_left_out)
}

fn fixture(name: &str) -> (Vec<Axiom>, BTreeSet<String>, BTreeSet<(String, String)>) {
    let d = dir("horn_ranges");
    let doc =
        ofn_read::parse(&std::fs::read_to_string(d.join(format!("{name}.ofn"))).unwrap()).unwrap();
    // HermiT 1.4.5.519 misses the range of a superproperty of a chain's result, so the
    // reference of such a fixture is Konclude 0.7.0's, which entails it
    let case = d.join(format!("{name}.ofn"));
    let text = match oracle_store::read_oracle_string(&case, "konclude").unwrap() {
        Some(text) => text,
        None => oracle_store::require_oracle_string(&case, "hermit").unwrap(),
    };
    let (classes, want) = hermit(&text);
    (doc.axioms, classes, want)
}

/// Each fixture, how many range universals the rule leaves out, and whether leaving out
/// every one loses an answer.
const CASES: &[(&str, usize, bool)] = &[
    // a chain whose last link has no range keeps its result's range universal, the
    // shape of ore_ont_9663's role 207
    ("last-unranged", 0, true),
    // a superrole of the last link holds one range and not the other
    ("superrole", 1, true),
    // a transitive role and its inverse, with links both ways and a loop
    ("transitive-inverse", 1, false),
    // a chain whose last operand is an inverse, whose range is a domain
    ("chain-inverse-last", 1, true),
    // an inverse functional identification gives the predecessor the successor's range
    ("identify", 1, false),
    // property assertions both ways
    ("assertions", 1, false),
    // a successor that is an individual
    ("nominal-successor", 1, false),
    // a run whose only universal was the range's
    ("only-ranges", 1, false),
    // a chain of property assertions whose last link has no range
    ("chain-individuals", 0, true),
    // a chain of inverse links, walked forwards and backwards, whose last link has no range
    ("inverse-path", 0, true),
    // the last link is a chain's result whose own chain ends in a link without the range
    ("nested-last", 0, true),
    // a left-linear chain whose right operand has no range
    ("left-linear", 0, true),
    // a chain into a subproperty of the ranged property
    ("subrole-chain", 0, true),
    // a generated case in which unfolded negative existentials give links by roles that
    // no positive existential has, which take the ranges of their inverses late
    ("late-links", 1, false),
];

#[test]
fn the_range_universals_left_out_change_no_answer() {
    for &(name, covered, needed) in CASES {
        let (axioms, classes, want) = fixture(name);
        for threads in [1, 4] {
            let limits = Limits {
                threads,
                ..Limits::default()
            };
            let mut k = Classifier::of(&axioms);
            let (got, n) = answer(&mut k, &limits, &classes, RangeUniversals::Covered);
            assert_eq!(got, want, "{name}: the rule's answer is HermiT's");
            assert_eq!(n, covered, "{name}: the universals the rule leaves out");
            assert!(k.excluded().is_empty(), "{name}: {:#?}", k.excluded());
            let mut k = Classifier::of(&axioms);
            let (got, n) = answer(&mut k, &limits, &classes, RangeUniversals::Keep);
            assert_eq!(
                got, want,
                "{name}: every universal kept gives HermiT's answer"
            );
            assert_eq!(n, 0);
            let mut k = Classifier::of(&axioms);
            let (got, _) = answer(&mut k, &limits, &classes, RangeUniversals::Drop);
            assert!(
                got.is_subset(&want),
                "{name}: dropping universals stays sound"
            );
            assert_eq!(
                got != want,
                needed,
                "{name}: whether the answer needs a range universal, lost {:?}",
                want.difference(&got).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn a_removed_covering_range_brings_the_universal_back() {
    let (axioms, classes, want) = fixture("superrole");
    let limits = Limits::default();
    let mut k = Classifier::of(&axioms);
    let (got, n) = answer(&mut k, &limits, &classes, RangeUniversals::Covered);
    assert_eq!((got, n), (want.clone(), 1));
    // without the range of the last link's superrole, r's range of D holds at the end of
    // a chain only through its universal
    let gone: Vec<Axiom> = axioms
        .iter()
        .filter(|a| {
            matches!(&a.kind, AxiomKind::ObjectPropertyRange(ObjectPropertyExpression::Property(p), _)
                if p.as_str() == "http://ex.org/t")
        })
        .cloned()
        .collect();
    assert_eq!(gone.len(), 1);
    k.remove(&gone);
    let (got, n) = answer(&mut k, &limits, &classes, RangeUniversals::Covered);
    assert_eq!(n, 0);
    assert_eq!(got, want, "A ⊑ X holds by r's range alone");
}

/// A test of the axioms an edit takes.
type Pick = Box<dyn Fn(&AxiomKind) -> bool>;

/// The axioms of a fixture that `pick` selects.
fn select(axioms: &[Axiom], pick: impl Fn(&AxiomKind) -> bool) -> Vec<Axiom> {
    axioms.iter().filter(|a| pick(&a.kind)).cloned().collect()
}

/// An edit of the axioms that cover a universal, after a run that left it out and after
/// one that kept it, answers as a fresh classifier of the edited axioms does: a domain,
/// which covers the range universal of a chain whose last operand is the inverse, and the
/// subproperty whose superproperty's range covers one.
#[test]
fn edits_of_the_covering_axioms_answer_as_a_fresh_run() {
    let ex = |n: &str| format!("http://ex.org/{n}");
    let cases: Vec<(&str, Pick)> = vec![
        (
            "chain-inverse-last",
            Box::new(move |k: &AxiomKind| {
                matches!(k, AxiomKind::ObjectPropertyDomain(ObjectPropertyExpression::Property(p), _)
                    if p.as_str() == ex("q"))
            }),
        ),
        (
            "superrole",
            Box::new(move |k: &AxiomKind| {
                matches!(k, AxiomKind::SubObjectPropertyOf(_, ObjectPropertyExpression::Property(p))
                    if p.as_str() == ex("t"))
            }),
        ),
    ];
    let limits = Limits::default();
    for (name, pick) in &cases {
        let (axioms, classes, want) = fixture(name);
        let edit = select(&axioms, |k| pick(k));
        assert_eq!(edit.len(), 1, "{name}");
        let rest = select(&axioms, |k| !pick(k));
        let fresh = |ax: &[Axiom]| {
            let mut k = Classifier::of(ax);
            answer(&mut k, &limits, &classes, RangeUniversals::Covered)
        };
        let mut k = Classifier::of(&axioms);
        let (got, n) = answer(&mut k, &limits, &classes, RangeUniversals::Covered);
        assert_eq!((&got, n), (&want, 1), "{name}");
        k.remove(&edit);
        let (got, n) = answer(&mut k, &limits, &classes, RangeUniversals::Covered);
        assert_eq!((got, n), fresh(&rest), "{name}: after the removal");
        assert_eq!(n, 0, "{name}: the universal comes back");
        k.add(&edit);
        let (got, n) = answer(&mut k, &limits, &classes, RangeUniversals::Covered);
        assert_eq!((&got, n), (&want, 1), "{name}: after adding it again");
    }
}

const DL603_SHARDS: usize = 8;

/// The cases of the differential fixtures, with the disjunctive attempt bounded so that
/// the Horn rules answer whatever they take.
fn compare_dl603_range_rules(shard: usize, require_range_witness: bool) {
    let d = dir("dl603");
    let mut cases: Vec<PathBuf> = std::fs::read_dir(&d)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".ofn") && n.matches('.').count() == 1)
        })
        .collect();
    cases.sort();
    let limits = Limits {
        threads: 1,
        dl_attempt_work: Some(1),
        ..Limits::default()
    };
    let (mut skipped, mut files, mut zero_diff_checked) = (0, 0, 0);
    for case in cases.iter().skip(shard).step_by(DL603_SHARDS) {
        let doc = ofn_read::parse(&std::fs::read_to_string(case).unwrap()).unwrap();
        let mut classes: BTreeSet<String> = doc
            .axioms
            .iter()
            .filter_map(|a| match &a.kind {
                AxiomKind::Declaration(Entity::Class(c)) => Some(c.as_str().to_string()),
                _ => None,
            })
            .collect();
        classes.insert(THING.to_string());
        classes.insert(NOTHING.to_string());
        let mut k = Classifier::of(&doc.axioms);
        let (a, n) = answer(&mut k, &limits, &classes, RangeUniversals::Covered);
        if n > 0 || zero_diff_checked < 1 {
            if n == 0 {
                zero_diff_checked += 1;
            }
            let mut k = Classifier::of(&doc.axioms);
            let (b, _) = answer(&mut k, &limits, &classes, RangeUniversals::Keep);
            assert_eq!(a, b, "{}", case.display());
        }
        skipped += n;
        files += (n > 0) as usize;
    }
    // Only some shards contain fixtures that exercise the rule. Keep a witness
    // requirement on one of those shards in addition to parity on every fixture.
    if require_range_witness {
        assert!(files > 0, "no fixture exercises the rule");
    }
    eprintln!("{files} fixtures left out {skipped} range universals");
}

macro_rules! dl603_range_shards {
    ($($part:ident => ($shard:literal, $require_range_witness:literal)),+ $(,)?) => {
        $(
            mod $part {
                #[test]
                fn the_dl603_fixtures_answer_the_same_with_and_without_the_rule() {
                    super::compare_dl603_range_rules($shard, $require_range_witness);
                }
            }
        )+
    };
}

dl603_range_shards!(
    part_1 => (0, false),
    part_2 => (1, true),
    part_3 => (2, false),
    part_4 => (3, false),
    part_5 => (4, false),
    part_6 => (5, false),
    part_7 => (6, false),
    part_8 => (7, false),
);

/// A domain written as a class axiom, `∃q.⊤ ⊑ D`, is a range of `q⁻` that covers the
/// range universal, and a run can keep its contexts across class axioms. Removing the
/// domain and adding it again answers as fresh classifiers of the same axioms do.
#[test]
fn a_domain_as_a_class_axiom_answers_as_a_fresh_run() {
    let body =
        "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(
SubObjectPropertyOf(ObjectPropertyChain(:a :qi) :s)
InverseObjectProperties(:q :qi)
InverseObjectProperties(:s :si)
ObjectPropertyRange(:s :D)
ObjectPropertyRange(:s :E)
SubClassOf(:A ObjectSomeValuesFrom(:a ObjectSomeValuesFrom(:qi :B)))
EquivalentClasses(:X ObjectSomeValuesFrom(:a ObjectSomeValuesFrom(:qi ObjectIntersectionOf(:B :D))))
EquivalentClasses(:Y ObjectSomeValuesFrom(:a ObjectSomeValuesFrom(:qi ObjectIntersectionOf(:B :E))))
SubClassOf(ObjectSomeValuesFrom(:q owl:Thing) :D)
SubClassOf(:Z :A)
)";
    let axioms = ofn_read::parse(body).unwrap().axioms;
    let classes: BTreeSet<String> = ["A", "B", "D", "E", "X", "Y", "Z"]
        .iter()
        .map(|c| format!("http://ex.org/{c}"))
        .chain([THING.to_string(), NOTHING.to_string()])
        .collect();
    let limits = Limits::default();
    let n = axioms.len();
    let (domain, unrelated) = (&axioms[n - 2..n - 1], &axioms[n - 1..]);
    let without = |gone: &[&[Axiom]]| -> Vec<Axiom> {
        axioms
            .iter()
            .filter(|a| !gone.iter().any(|g| g.contains(a)))
            .cloned()
            .collect()
    };
    let fresh = |ax: &[Axiom]| {
        let mut k = Classifier::of(ax);
        answer(&mut k, &limits, &classes, RangeUniversals::Covered)
    };
    let mut k = Classifier::of(&axioms);
    let (all, n0) = answer(&mut k, &limits, &classes, RangeUniversals::Covered);
    assert_eq!(n0, 1);
    assert!(all.contains(&("http://ex.org/A".into(), "http://ex.org/X".into())));
    // an unrelated edit keeps the contexts and the rule
    k.remove(unrelated);
    let out = with_range_universals(RangeUniversals::Covered, || k.classify(&limits)).unwrap();
    assert!(out.stats.incremental);
    assert_eq!(out.stats.horn_ranges_left_out, 1);
    k.remove(domain);
    assert_eq!(
        answer(&mut k, &limits, &classes, RangeUniversals::Covered),
        fresh(&without(&[domain, unrelated]))
    );
    k.add(domain);
    assert_eq!(
        answer(&mut k, &limits, &classes, RangeUniversals::Covered),
        fresh(&without(&[unrelated]))
    );
}

#[test]
fn horn_range_covered_accepting_transition_preserves_uncovered_continuation() {
    // `a ∘ b ⊑ r` and `r ∘ c ⊑ r`, with `Range(r, D)` and `Range(b, D)`:
    // transition `mid —b→ end` enters accepting state `end` with a COVERED label `b`,
    // yet `end —c→ end` has an UNCOVERED label `c`, so `mid —b→ end` must keep its
    // continuation state `end`. Meanwhile `p1 ∘ p2 ⊑ s ⊑ r_top` with `Range(r_top, D)` and
    // `Range(p2, D)` has no uncovered continuation and its prefix state is pruned.
    let body =
        "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(
SubObjectPropertyOf(ObjectPropertyChain(:a :b) :r)
SubObjectPropertyOf(ObjectPropertyChain(:r :c) :r)
SubObjectPropertyOf(:r :r_top)
SubObjectPropertyOf(ObjectPropertyChain(:p1 :p2) :r_top)
ObjectPropertyRange(:r :D)
ObjectPropertyRange(:r_top :D)
ObjectPropertyRange(:b :D)
ObjectPropertyRange(:p2 :D)
SubClassOf(:KeepHorn ObjectAllValuesFrom(:a :KeepTag))
SubClassOf(:X ObjectSomeValuesFrom(:a ObjectSomeValuesFrom(:b ObjectSomeValuesFrom(:c :Y))))
EquivalentClasses(:HasYD ObjectSomeValuesFrom(:a ObjectSomeValuesFrom(:b ObjectSomeValuesFrom(:c ObjectIntersectionOf(:Y :D)))))
SubClassOf(:P ObjectSomeValuesFrom(:p1 ObjectSomeValuesFrom(:p2 :Q)))
EquivalentClasses(:HasQD ObjectSomeValuesFrom(:p1 ObjectSomeValuesFrom(:p2 ObjectIntersectionOf(:Q :D))))
)";
    let axioms = ofn_read::parse(body).unwrap().axioms;
    let classes: BTreeSet<String> = ["X", "Y", "D", "HasYD", "P", "Q", "HasQD"]
        .iter()
        .map(|c| format!("http://ex.org/{c}"))
        .chain([THING.to_string(), NOTHING.to_string()])
        .collect();
    for threads in [1, 4] {
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let mut kc = Classifier::of(&axioms);
        let (cov, n_cov) = answer(&mut kc, &limits, &classes, RangeUniversals::Covered);
        let mut kk = Classifier::of(&axioms);
        let (keep, _) = answer(&mut kk, &limits, &classes, RangeUniversals::Keep);
        let mut kd = Classifier::of(&axioms);
        let (drop_res, _) = answer(&mut kd, &limits, &classes, RangeUniversals::Drop);
        assert_eq!(
            cov, keep,
            "covered automaton must match eager keep on {threads} threads"
        );
        assert_eq!(
            n_cov, 0,
            "neither r nor r_top is fully covered because c is uncovered"
        );
        assert!(
            cov.contains(&("http://ex.org/X".into(), "http://ex.org/HasYD".into())),
            "continuation past covered accepting transition `b` must derive D on `c`-target"
        );
        assert!(
            cov.contains(&("http://ex.org/P".into(), "http://ex.org/HasQD".into())),
            "covered branch `p1 ∘ p2` still derives D via p2's own range"
        );
        assert!(
            !drop_res.contains(&("http://ex.org/X".into(), "http://ex.org/HasYD".into())),
            "dropping range universals must lose X ⊑ HasYD"
        );
    }

    // Verify incremental addition and removal of covering `Range(:c :D)` matches fresh runs.
    let cover_c =
        ofn_read::parse("Prefix(:=<http://ex.org/>)\nOntology(ObjectPropertyRange(:c :D))")
            .unwrap()
            .axioms;
    let mut with_c = axioms.clone();
    with_c.extend(cover_c.iter().cloned());
    let limits = Limits {
        threads: 4,
        ..Limits::default()
    };
    let mut inc = Classifier::of(&axioms);
    let _ = answer(&mut inc, &limits, &classes, RangeUniversals::Covered);
    inc.add(&cover_c);
    let (got_add, n_add) = answer(&mut inc, &limits, &classes, RangeUniversals::Covered);
    let mut fresh_add = Classifier::of(&with_c);
    let (want_add, want_n_add) =
        answer(&mut fresh_add, &limits, &classes, RangeUniversals::Covered);
    assert_eq!(got_add, want_add);
    assert_eq!(n_add, want_n_add);
    assert!(n_add >= 2, "covering c covers both r and r_top");

    inc.remove(&cover_c);
    let (got_rm, n_rm) = answer(&mut inc, &limits, &classes, RangeUniversals::Covered);
    let mut fresh_rm = Classifier::of(&axioms);
    let (want_rm, want_n_rm) = answer(&mut fresh_rm, &limits, &classes, RangeUniversals::Covered);
    assert_eq!(got_rm, want_rm);
    assert_eq!(n_rm, want_n_rm);
    assert_eq!(n_rm, 0);
}

#[test]
fn horn_range_uncovered_auto_admits_budget_polls_cancel_and_releases_scratch() {
    use super::horn;
    use super::index::{self, Axioms, Halt, Interner};
    use super::numeric::Budget;
    use std::cell::Cell;

    // Many chains `p_i ∘ q_i ⊑ r` × many `Range(r, C_j)` axioms (with `q_i` uncovered)
    // create a large `outputs` product `(u, q_i, C_j)` and `label_uncovered` cache inside
    // range normalization.
    let n_chains = 64usize;
    let n_ranges = 96usize;
    let mut ofn = String::from(
        "Prefix(:=<http://ex.org/rng_budget#>)\n\
Ontology(\n\
  InverseObjectProperties(:r :ri)\n",
    );
    for i in 0..n_chains {
        ofn.push_str(&format!(
            "  SubObjectPropertyOf(ObjectPropertyChain(:p{i} :q{i}) :r)\n"
        ));
    }
    for j in 0..n_ranges {
        ofn.push_str(&format!("  ObjectPropertyRange(:r :C{j})\n"));
    }
    ofn.push_str(")\n");
    let doc = ofn_read::parse(&ofn).unwrap();
    let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();

    let prepare = |budget: Option<std::sync::Arc<Budget>>| -> (Interner, Axioms, Vec<&AxiomKind>) {
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        let mut outside = Vec::new();
        for &k in &kinds {
            if matches!(
                k,
                AxiomKind::InverseObjectProperties(..)
                    | AxiomKind::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(_), _)
            ) {
                outside.push(k);
                index::intern_signature(k, &mut it);
            } else {
                let _ = index::normalize(k, &mut it, &mut ax);
            }
        }
        if let Some(b) = budget {
            let base = it.bytes() + ax.bytes();
            let _ = b.baseline(base);
            b.begin_pairs(base);
            it.ranges.begin(b);
        }
        (it, ax, outside)
    };

    // 1. Bounded generous run succeeds, charges the uncovered range-automaton peak, and
    // leaves zero residual pair scratch held when finished.
    let generous_limits = Limits {
        max_memory: Some(64 * 1024 * 1024),
        ..Limits::default()
    };
    let uncap = Budget::new(&generous_limits, 0, None);
    let (mut it, mut ax, outside) = prepare(Some(uncap.clone()));
    let base_before = it.bytes() + ax.bytes();
    let taken = horn::normalize(
        &outside,
        &mut it,
        &mut ax,
        generous_limits.max_memory,
        &|| false,
    )
    .expect("generous-budget range normalization must succeed");
    assert!(taken.iter().all(|&t| t));
    uncap.end_pairs();
    it.ranges.end();
    assert_eq!(
        uncap.retained_storage().1,
        0,
        "all temporary range-automaton scratch must be released after success"
    );
    let expected_outputs =
        n_chains * n_ranges * std::mem::size_of::<(u32, index::Role, index::Ex)>();
    assert!(
        uncap.peak() >= base_before + expected_outputs,
        "peak {} must cover base {base_before} + outputs ({expected_outputs})",
        uncap.peak()
    );

    // 2. Tight cap above base + NFA setup but below `base + outputs` must refuse BEFORE
    // allocating the full `outputs` product and release all temporary scratch on error.
    let tight_cap = base_before + expected_outputs / 2;
    let tight_limits = Limits {
        max_memory: Some(tight_cap),
        ..Limits::default()
    };
    let tight = Budget::new(&tight_limits, 0, None);
    let (mut it_t, mut ax_t, outside_t) = prepare(Some(tight.clone()));
    let err = horn::normalize(&outside_t, &mut it_t, &mut ax_t, Some(tight_cap), &|| false);
    assert!(
        matches!(err, Err(Halt::Memory(_))),
        "expected Halt::Memory under tight budget {tight_cap}, got {err:?}"
    );
    tight.end_pairs();
    it_t.ranges.end();
    assert_eq!(
        tight.retained_storage().1,
        0,
        "all temporary range-automaton scratch must be released after memory refusal"
    );

    // 3. Mid-run cancellation during output assembly / sorting must stop promptly with
    // Halt::Stopped and release all temporary scratch.
    let cancel_budget = Budget::new(&Limits::default(), 0, None);
    let (mut it_c, mut ax_c, outside_c) = prepare(Some(cancel_budget.clone()));
    let polls = Cell::new(0usize);
    let stop_after = || {
        let n = polls.get() + 1;
        polls.set(n);
        n >= 3
    };
    let err_c = horn::normalize(&outside_c, &mut it_c, &mut ax_c, None, &stop_after);
    assert_eq!(
        err_c,
        Err(Halt::Stopped),
        "cancellation during uncovered range normalization must return Halt::Stopped"
    );
    assert!(
        polls.get() >= 3,
        "stop callback must be polled during range normalization"
    );
    cancel_budget.end_pairs();
    it_c.ranges.end();
    assert_eq!(
        cancel_budget.retained_storage().1,
        0,
        "all temporary range-automaton scratch must be released after cancellation"
    );
}
