//! Falsification tests for the lemmas of item 1220's proof of the repaired ground-body
//! selection and of item 1250's ground-body cut (F24, "Item 804's departures from the
//! journal's rules" and the Outcome). Each test would fail on a counterexample to the
//! statement it checks. The census tests of L1 and L2 also check that their family of
//! ontologies reaches the clauses that the statements are about, in aggregate and not per
//! file. The fifth obligation's argument and the sixth's check of the return's filter are
//! code reads with no test here.
//!
//! - L1, the flags. A clause of a context other than the root that reached rule processing
//!   in a finished saturation has `gbody` exactly when the cut or the selection is active
//!   and its body holds a literal with neither x nor y, and `sel` exactly when the
//!   selection is active and it does. No root clause has either, and so no clause with an
//!   empty body is cut, which is the stage of facts of item 1250's argument. A saturation
//!   that stops after a clause is marked processed and before the rules run on it can leave
//!   that clause with its initial flags, so the census reads finished saturations only.
//! - L2, the bodies, which closes item 1250's fourth obligation. No body of a context other
//!   than the root holds a literal over a successor term `f_e(u)` of a constant, and every
//!   body literal of kind XL there is over constants, which Join takes as its pivot.
//! - The arguments that the proof leaves relative or open, item 1250's discharge in the
//!   query context, its first three obligations, the repaired selection and item 1220's
//!   Eq/Factor query case, are tested as regressions on ontologies built around each of
//!   them against HermiT 1.4.5, in every arm of the switches. The comparison covers the
//!   unsatisfiable named classes and the subsumptions between declared classes, and ignores
//!   the records of `owl:Thing`. Controls show that the discharge loses without the Join
//!   exemption and the selection loses without its repair. The query fixtures `hq1` and
//!   `hq2` are taxonomy regressions only, since no test shows that their runs reach a
//!   query-shaped Eq or Factor step.
//!
//! The arms are set per thread through [`super::dl_rules::set_test_arm`], since the
//! switches read the environment once per process otherwise. The census checks that the
//! flags follow the arm, so a saturation that ran on another thread fails L1 instead of
//! passing in the wrong arm.

use super::dl_rules::{LemmaCensus, TestArm, set_test_arm};
use super::*;
use std::cell::RefCell;
use std::collections::BTreeSet;

struct Observed {
    /// the arm that the test requested, which the census's expected flags read instead of
    /// the switches that the rules read
    arm: TestArm,
    runs: Vec<Vec<LemmaCensus>>,
    unfinished: usize,
}

thread_local! {
    static CENSUS: RefCell<Option<Observed>> = const { RefCell::new(None) };
}

/// Whether a test on this thread observes the census.
pub(super) fn observing() -> bool {
    CENSUS.with(|a| a.borrow().is_some())
}

/// The arm that the observing test on this thread requested, if any.
pub(super) fn requested_arm() -> Option<TestArm> {
    CENSUS.with(|a| a.borrow().as_ref().map(|o| o.arm))
}

/// The census of one context of the saturation that is ending.
pub(super) fn record(c: LemmaCensus) {
    CENSUS.with(|a| {
        if let Some(o) = a.borrow_mut().as_mut() {
            if o.runs.is_empty() {
                o.runs.push(Vec::new());
            }
            o.runs.last_mut().expect("a saturation").push(c);
        }
    });
}

/// The end of a saturation that the census read.
pub(super) fn saturated() {
    CENSUS.with(|a| {
        if let Some(o) = a.borrow_mut().as_mut() {
            o.runs.push(Vec::new());
        }
    });
}

/// The end of a saturation that stopped before it finished, which the census skips.
pub(super) fn unfinished() {
    CENSUS.with(|a| {
        if let Some(o) = a.borrow_mut().as_mut() {
            o.unfinished += 1;
        }
    });
}

/// Clears the observation and the arm however the test leaves the thread.
struct Observe;

impl Observe {
    fn start(arm: TestArm) -> Observe {
        set_test_arm(Some(arm));
        CENSUS.with(|a| {
            *a.borrow_mut() = Some(Observed {
                arm,
                runs: Vec::new(),
                unfinished: 0,
            })
        });
        Observe
    }
    fn take(self) -> Observed {
        CENSUS.with(|a| a.borrow_mut().take()).expect("observed")
    }
}

impl Drop for Observe {
    fn drop(&mut self) {
        CENSUS.with(|a| *a.borrow_mut() = None);
        set_test_arm(None);
    }
}

/// The default arm, the cut of item 1250 with the selection off, and the uncut control.
const ARMS: [(&str, TestArm); 3] = [
    (
        "default",
        TestArm {
            select_ground: true,
            ground_body_cut: true,
            sel_partners_x: true,
            join_exempt: 2,
        },
    ),
    (
        "cut",
        TestArm {
            select_ground: false,
            ground_body_cut: true,
            sel_partners_x: false,
            join_exempt: 2,
        },
    ),
    (
        "uncut",
        TestArm {
            select_ground: false,
            ground_body_cut: false,
            sel_partners_x: false,
            join_exempt: 2,
        },
    ),
];

#[test]
fn weighted_rooted_products_finish_the_two_ground_body_cut_reductions() {
    let _arm = Observe::start(ARMS[1].1);
    for (text, oracle, unweighted_over) in [
        (
            include_str!("../../tests/fixtures/dl1324/part022-p01.ofn"),
            include_str!("../../tests/fixtures/dl1324/part022-p01.hermit.ofn"),
            true,
        ),
        (
            include_str!("../../tests/fixtures/dl1324/q3b-C4.ofn"),
            include_str!("../../tests/fixtures/dl1324/q3b-C4.hermit.ofn"),
            false,
        ),
    ] {
        let doc = crate::ofn_read::parse(text).unwrap();
        let reference = crate::ofn_read::parse(oracle).unwrap();
        let expected = Classifier::of(&reference.axioms)
            .classify(&Limits {
                threads: 1,
                ..Limits::default()
            })
            .unwrap();
        let axioms: Vec<_> = doc
            .axioms
            .iter()
            .map(|axiom| &axiom.kind)
            .filter(|axiom| logical(axiom))
            .collect();
        let limits = Limits {
            rooted: true,
            threads: 1,
            ..Limits::default()
        };
        let unweighted = dl_rules::with_rooted_subsumed(false, || {
            dl_rules::with_weighted_clause_heads(false, || {
                Classifier::of(&doc.axioms).classify(&limits).unwrap()
            })
        });
        assert_eq!(unweighted.stats.dl_rooted_over, unweighted_over);
        assert_eq!(unweighted.complete, !unweighted_over);
        dl_rules::with_weighted_clause_heads(true, || {
            let _ = dl_rules::take_tautology_cuts();
            for repair in [false, true] {
                let limits = Limits {
                    rooted_marker_repair: repair,
                    ..limits.clone()
                };
                let borrowed = Saturation::new().classify(&axioms, None, &limits).unwrap();
                let owned = Classifier::of(&doc.axioms).classify(&limits).unwrap();
                for answer in [borrowed, owned] {
                    assert!(
                        answer.complete && !answer.stats.dl_rooted_over,
                        "{:?}",
                        answer.stats
                    );
                    assert!(answer.stats.dl_work + answer.stats.dl_rooted_spent <= 524_288);
                    assert_eq!(answer.consistency, Consistency::Consistent);
                    let classes: BTreeSet<_> = answer.taxonomy.classes().collect();
                    assert_eq!(classes, expected.taxonomy.classes().collect());
                    let builtins = [Class::thing(), Class::nothing()];
                    for sub in classes.iter().copied().chain(&builtins) {
                        for sup in classes.iter().copied().chain(&builtins) {
                            assert_eq!(
                                answer.taxonomy.is_subclass(sub, sup),
                                expected.taxonomy.is_subclass(sub, sup),
                                "{sub:?} ⊑ {sup:?}"
                            );
                        }
                    }
                }
            }
            assert!(
                dl_rules::take_tautology_cuts() > 0,
                "weighted rooted run must exercise the tautological union cut"
            );
        });
    }
}

/// The census totals of one classification.
#[derive(Default, Debug)]
struct Totals {
    saturations: usize,
    unfinished: usize,
    processed: usize,
    gbody: usize,
    /// ground-bodied clauses with a head over `f_e(u)` in contexts that are neither the
    /// root nor a query context, the holders of item 1250's second obligation
    fc_head_gbody_outside: usize,
    /// ground-bodied clauses in query contexts, a broad count that does not check whether
    /// the context is reused as a successor
    gbody_in_query: usize,
    /// selected clauses of query contexts with a maximal literal `x ≈ u`, a count of shapes
    /// that witnesses no Eq or Factor step
    sel_eq_x_in_query: usize,
    xy_body: usize,
    xy_bodies: Vec<String>,
    fc_body: Vec<String>,
    flags: Vec<String>,
}

struct Run {
    totals: Totals,
    complete: bool,
    out: Classification,
}

/// Classifies with the rooted rules in `arm` on one thread, so that the arm, which is set
/// per thread, reaches the saturation. `work` is the rooted bound, `None` for the default.
fn classify(
    ax: &[crate::model::Axiom],
    arm: TestArm,
    eager: bool,
    counting: bool,
    work: Option<usize>,
) -> Run {
    let mut k = Classifier::of(ax);
    let observe = Observe::start(arm);
    let out = k.classify(&Limits {
        threads: 1,
        counting,
        rooted: true,
        dl_work: work,
        expansion: if eager {
            Expansion::Eager
        } else {
            Expansion::Cautious
        },
        ..Limits::default()
    });
    let seen = observe.take();
    let out = out.expect("a classification");
    let mut t = Totals {
        unfinished: seen.unfinished,
        ..Totals::default()
    };
    for r in seen.runs.into_iter().filter(|r| !r.is_empty()) {
        if !r.iter().all(|c| c.rooted) {
            continue;
        }
        t.saturations += 1;
        for c in r {
            t.processed += c.processed;
            t.gbody += c.gbody;
            if !c.root && !c.query {
                t.fc_head_gbody_outside += c.fc_head_gbody;
            }
            if c.query {
                t.gbody_in_query += c.gbody;
                t.sel_eq_x_in_query += c.sel_eq_x;
            }
            t.xy_body += c.xy_body;
            t.xy_bodies.extend(c.xy_bodies);
            t.fc_body.extend(c.fc_body);
            t.flags.extend(c.flags);
        }
    }
    let st = &out.stats;
    let complete = out.complete
        && out.incomplete.is_empty()
        && k.excluded().is_empty()
        && !st.dl_over_budget
        && !st.dl_counting_over
        && !st.dl_rooted_over
        && !st.dl_rooted_declined;
    Run {
        totals: t,
        complete,
        out,
    }
}

fn fixture_dir(sub: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(sub)
}

/// The ontologies of the census: the `shoi` fixtures, the hand cases with nominals, keys
/// and the universal property, item 1061's fixtures and this item's own.
fn census_files() -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for (dir, keep) in [
        (
            "dl603",
            &(|n: &str| {
                (n.starts_with("shoi-")
                    || n.starts_with("hand-nominal")
                    || n.starts_with("hand-key")
                    || n.starts_with("hand-top"))
                    && !n.contains(".hermit")
                    && !n.contains(".konclude")
            }) as &dyn Fn(&str) -> bool,
        ),
        ("dl1061", &|_: &str| true),
        ("dl1220", &|_: &str| true),
    ] {
        let mut v: Vec<_> = std::fs::read_dir(fixture_dir(dir))
            .expect("fixture directory")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.extension().is_some_and(|x| x == "ofn")
                    && p.file_name().and_then(|n| n.to_str()).is_some_and(keep)
            })
            .collect();
        v.sort();
        out.extend(v);
    }
    out
}

/// The axioms of a fixture, which must read and parse.
fn axioms_of(path: &std::path::Path) -> Vec<crate::model::Axiom> {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    crate::ofn_read::parse(&text)
        .unwrap_or_else(|e| panic!("parsing {}: {e:?}", path.display()))
        .axioms
}

/// L1 and L2 over every census ontology in the selected arm and strategy.
fn check_census(
    arm: usize,
    eager: bool,
    counting: bool,
    min_saturations: usize,
    min_clauses: usize,
) {
    let (name, arm) = ARMS[arm];
    let files = census_files();
    assert!(files.len() >= 60, "census ontologies: {}", files.len());
    let mut sum = Totals::default();
    for path in &files {
        let ax = axioms_of(path);
        let r = classify(&ax, arm, eager, counting, Some(200_000));
        let t = r.totals;
        if let Some(f) = t.flags.first() {
            panic!("L1 in arm {name} on {}: {f}", path.display());
        }
        if let Some(f) = t.fc_body.first() {
            panic!("L2 in arm {name} on {}: {f}", path.display());
        }
        if let Some(f) = t.xy_bodies.first() {
            panic!("L2 (x or y) in arm {name} on {}: {f}", path.display());
        }
        sum.saturations += t.saturations;
        sum.unfinished += t.unfinished;
        sum.processed += t.processed;
        sum.gbody += t.gbody;
        sum.fc_head_gbody_outside += t.fc_head_gbody_outside;
        sum.gbody_in_query += t.gbody_in_query;
        sum.sel_eq_x_in_query += t.sel_eq_x_in_query;
        sum.xy_body += t.xy_body;
    }
    eprintln!("census arm {name}: {sum:?}");
    assert!(
        sum.saturations >= min_saturations,
        "arm {name} read too few saturations: {sum:?}"
    );
    assert!(
        sum.processed >= min_clauses,
        "arm {name} read too few clauses: {sum:?}"
    );
    if arm.select_ground || arm.ground_body_cut {
        assert!(
            sum.gbody > 0,
            "arm {name} met no ground-bodied clause: {sum:?}"
        );
        assert!(
            sum.fc_head_gbody_outside > 0,
            "arm {name} met no ground-bodied clause over f_e(u) outside a query context: {sum:?}"
        );
        assert!(
            sum.gbody_in_query > 0,
            "arm {name} met no ground-bodied query clause: {sum:?}"
        );
    } else {
        assert_eq!(sum.gbody, 0, "the uncut arm cut a clause: {sum:?}");
    }
}

macro_rules! census_shards {
    ($($mode:ident => $arm:literal),+ $(,)?) => {
        $(
            mod $mode {
                mod census_flags_follow_bodies_and_no_body_holds_a_successor_term_of_a_constant {
                    // The three modes together require at least 100 saturations and
                    // more than 10,000 clauses, as the original per-arm census did.
                    #[test]
                    fn cautious() {
                        super::super::check_census($arm, false, false, 34, 3_334);
                    }

                    #[test]
                    fn eager() {
                        super::super::check_census($arm, true, false, 33, 3_334);
                    }

                    #[test]
                    fn cautious_with_counting() {
                        super::super::check_census($arm, false, true, 33, 3_333);
                    }
                }
            }
        )+
    };
}

census_shards!(default => 0, cut => 1, uncut => 2);

/// The answer of HermiT 1.4.5 that a fixture's `.hermit` file records, in the format of
/// the lane's `BatchHermit`: `UNSAT iri`, `SUB a b` for every entailed pair of distinct
/// named classes, `TOP iri`, and `END`.
fn hermit(path: &std::path::Path) -> (BTreeSet<String>, BTreeSet<(String, String)>) {
    let text = std::fs::read_to_string(path.with_extension("hermit")).expect("hermit answer");
    assert!(
        text.trim_end().ends_with("END"),
        "unfinished answer {}",
        path.display()
    );
    let mut unsat = BTreeSet::new();
    let mut subs = BTreeSet::new();
    for l in text.lines() {
        let w: Vec<&str> = l.split_whitespace().collect();
        match w.as_slice() {
            ["UNSAT", c] if !c.ends_with("#Nothing") && !c.ends_with("#Thing") => {
                unsat.insert(c.to_string());
            }
            ["SUB", a, b] if !a.ends_with("#Thing") && !b.ends_with("#Thing") => {
                subs.insert((a.to_string(), b.to_string()));
            }
            _ => {}
        }
    }
    (unsat, subs)
}

/// The run's answer in the same form, over the named classes that the ontology declares.
fn ours(
    ax: &[crate::model::Axiom],
    out: &Classification,
) -> (BTreeSet<String>, BTreeSet<(String, String)>) {
    use crate::model::{AxiomKind, Entity};
    let classes: Vec<Class> = ax
        .iter()
        .filter_map(|a| match &a.kind {
            AxiomKind::Declaration(Entity::Class(c)) => Some(c.clone()),
            _ => None,
        })
        .collect();
    let mut unsat = BTreeSet::new();
    let mut subs = BTreeSet::new();
    for a in &classes {
        if out.taxonomy.is_unsatisfiable(a) {
            unsat.insert(a.as_str().to_string());
            continue;
        }
        for b in &classes {
            if a != b && out.taxonomy.is_subclass(a, b) {
                subs.insert((a.as_str().to_string(), b.as_str().to_string()));
            }
        }
    }
    (unsat, subs)
}

/// The ontologies built around the relative and open parts of the proof, each with the
/// part it attacks, whether the cut arms must meet a ground-bodied clause over `f_e(u)`
/// outside a query context on it, and whether it is a query fixture, for which the test
/// reports the selected `x ≈ u` maxima of query contexts without asserting them. Such a
/// count witnesses neither reuse of the context as a successor nor an Eq target or a
/// Factor pair, so the query fixtures are taxonomy regressions.
const TARGETED: &[(&str, &str, bool, bool)] = &[
    // K mentions only v and its successor D mentions u, with f(u) made in D under a residue;
    // the successor of f(u) applies w's told facts at x, so no holder of obligation 2 forms
    (
        "hc1",
        "a split holder with f(u) in D under a residue",
        false,
        false,
    ),
    // as hc1 with the fact at w derived in the root; the residue travels at y, so K reasons at u
    (
        "hc2",
        "a split holder with the fact at w derived in the root",
        false,
        false,
    ),
    (
        "hc3",
        "obligations 1 and 2, f(u) made in the root and f(u) = w under a marker",
        true,
        false,
    ),
    (
        "hd1",
        "the discharge of two ground body literals in K, the first producer delayed",
        false,
        false,
    ),
    (
        "hd3",
        "the discharge of two ground body literals in K with an empty head",
        false,
        false,
    ),
    (
        "hd2",
        "the discharge of two ground body literals in K, the second producer delayed",
        false,
        false,
    ),
    (
        "hq1",
        "item 1220's Eq query case, a named class reused as a successor with x = u under a marker",
        false,
        true,
    ),
    (
        "hq2",
        "item 1220's Factor query case, x = u or x = w under a marker",
        false,
        true,
    ),
    // the three files of the generated set g1 (gen1220.py) with the most holders of
    // obligation 2 that every arm answers in full
    ("g00080", "obligation 2's holders, generated", true, false),
    ("g00126", "obligation 2's holders, generated", true, false),
    (
        "g01430",
        "obligation 2's holders and query clauses, generated",
        true,
        false,
    ),
    // Wave C item 1220 final proof fixtures (L8-L13)
    (
        "hchain",
        "L8: chained and shared successors propagating markers and Pred clauses to Q",
        false,
        false,
    ),
    (
        "hfc_a",
        "L9 Origin A: stuck f_e(u) = w in outside holder H recovered via plain existential ancestor",
        true,
        false,
    ),
    (
        "hfc_b",
        "L9 Origin B + L13: root-owned f_e(u) with mixed root disjunctive Join and marker return",
        false,
        false,
    ),
    (
        "hrev",
        "L12: reused named context blocks reverse Eq in N yet P recovers via forward Eq and QTop via Join",
        false,
        true,
    ),
    (
        "hmax",
        "L11: loss of maximality after query Join recovers reverse query Eq once residue is falsified",
        false,
        true,
    ),
    (
        "htrans",
        "L9: transitive constant equality uses productive rewrite rules without a b = c producer",
        false,
        false,
    ),
    (
        "hrfac",
        "L13: rooted-edge Factor over f_e(u) recovered in Q via root marker return",
        false,
        false,
    ),
];

/// Lemma L10 (counting): `hcnt` exercises both a selected at-most holder at `x` in a
/// successor (`Q`) and a pure-ground at-most restriction cut in a successor and recovered
/// in the query context (`Q2`), matching HermiT 1.4.5 across all three arms and both
/// strategies with counting enabled.
#[test]
fn counting_targeted_ontology_agrees_with_hermit_in_every_arm() {
    let path = fixture_dir("dl1220").join("hcnt.ofn");
    let ax = axioms_of(&path);
    let want = hermit(&path);
    let q = "http://example.org/hcnt#Q".to_string();
    let q2 = "http://example.org/hcnt#Q2".to_string();
    assert!(want.0.contains(&q) && want.0.contains(&q2));
    for (arm_name, arm) in ARMS {
        for eager in [false, true] {
            let r = classify(&ax, arm, eager, true, None);
            let at = format!("hcnt in arm {arm_name}, eager {eager}");
            assert!(r.complete, "{at}: not complete, stats {:?}", r.out.stats);
            assert!(r.totals.saturations > 0, "{at}: no rooted saturation");
            assert!(r.totals.flags.is_empty(), "{at}: L1 {:?}", r.totals.flags);
            assert!(
                r.totals.fc_body.is_empty() && r.totals.xy_bodies.is_empty(),
                "{at}: L2 {:?} {:?}",
                r.totals.fc_body,
                r.totals.xy_bodies
            );
            assert_eq!(ours(&ax, &r.out), want, "{at}: differs from HermiT");
        }
    }
}

/// Every targeted ontology gives HermiT's unsatisfiable classes and subsumptions between
/// declared classes in full in the default and cut arms under both strategies, and the cut
/// arms meet the holders of the second obligation where the table says so. The uncut arm is
/// a control that may pass the rooted bound, and it must agree when it answers in full.
#[test]
fn targeted_ontologies_agree_with_hermit_in_every_arm() {
    for &(name, what, fc_outside, query_eq) in TARGETED {
        let path = fixture_dir("dl1220").join(format!("{name}.ofn"));
        let ax = axioms_of(&path);
        let want = hermit(&path);
        for (arm_name, arm) in ARMS {
            // With selection off, g01430's subsumption checks take the cut arm past
            // the default work bound. Give this proof case room to finish with
            // the production rules and work accounting enabled.
            let work = (name == "g01430" && arm_name == "cut").then_some(1 << 20);
            for eager in [false, true] {
                let r = classify(&ax, arm, eager, false, work);
                let at = format!("{name} ({what}) in arm {arm_name}, eager {eager}");
                let cuts = arm.select_ground || arm.ground_body_cut;
                if !cuts && !r.complete {
                    continue;
                }
                assert!(
                    r.complete,
                    "{at}: not a complete answer, stats {:?}",
                    r.out.stats
                );
                assert!(
                    r.totals.saturations > 0,
                    "{at}: no rooted saturation finished"
                );
                assert!(r.totals.flags.is_empty(), "{at}: L1 {:?}", r.totals.flags);
                assert!(
                    r.totals.fc_body.is_empty() && r.totals.xy_bodies.is_empty(),
                    "{at}: L2 {:?} {:?}",
                    r.totals.fc_body,
                    r.totals.xy_bodies
                );
                assert_eq!(ours(&ax, &r.out), want, "{at}: differs from HermiT");
                if arm.select_ground || arm.ground_body_cut {
                    if fc_outside {
                        assert!(
                            r.totals.fc_head_gbody_outside > 0,
                            "{at}: met no ground-bodied clause over f_e(u) outside a query context"
                        );
                    }
                    // a selected `x ≈ u` maximum in a query context witnesses no Eq or
                    // Factor step, so the count is reported and never asserted
                    if query_eq && arm.select_ground {
                        eprintln!(
                            "{at}: selected x = u maxima in query contexts: {}",
                            r.totals.sel_eq_x_in_query
                        );
                    }
                }
            }
        }
    }
}

/// The control for item 1220's repaired selection R1. With the selection on and without
/// R1, the run that the repair replaced, `hd1` and `hd2` answer in full and miss
/// `A ⊑ Goal`, which every arm of [`ARMS`] finds, since two selected clauses of D's context
/// never meet in Hyper over x. So the comparison with HermiT and the arm set for the thread
/// can see the loss that R1 repairs.
#[test]
fn without_the_repair_the_selection_loses_the_answer_of_hd1_and_hd2() {
    let orig = TestArm {
        select_ground: true,
        ground_body_cut: true,
        sel_partners_x: false,
        join_exempt: 2,
    };
    for name in ["hd1", "hd2"] {
        let path = fixture_dir("dl1220").join(format!("{name}.ofn"));
        let ax = axioms_of(&path);
        let want = hermit(&path);
        let goal = (
            "http://example.org/".to_string() + name + "#A",
            "http://example.org/".to_string() + name + "#Goal",
        );
        assert!(want.1.contains(&goal), "{name}: HermiT gives A ⊑ Goal");
        for eager in [false, true] {
            let r = classify(&ax, orig, eager, false, None);
            assert!(r.complete, "{name}, eager {eager}: a complete answer");
            let got = ours(&ax, &r.out);
            assert!(
                !got.1.contains(&goal),
                "{name}, eager {eager}: the run without R1 finds A ⊑ Goal, so the control no longer loses"
            );
        }
    }
}

/// The control for L3. In `hd3` the query context holds a clause with two ground body
/// literals and an empty head, from a successor whose class is unsatisfiable, and one of the
/// two producers is delayed. L3's induction needs the Join exemption, since the first Join
/// leaves a clause with a ground body and neither x nor y. Without the exemption the run
/// answers in full and finds `A` satisfiable, with the selection on and with the cut alone,
/// while every arm of [`ARMS`] finds it unsatisfiable.
#[test]
fn without_the_join_exemption_the_discharge_of_hd3_is_lost() {
    let path = fixture_dir("dl1220").join("hd3.ofn");
    let ax = axioms_of(&path);
    let a = "http://example.org/hd3#A".to_string();
    assert!(hermit(&path).0.contains(&a), "HermiT finds A unsatisfiable");
    for (name, arm) in &ARMS[..2] {
        let arm = TestArm {
            join_exempt: 0,
            ..*arm
        };
        for eager in [false, true] {
            let r = classify(&ax, arm, eager, false, None);
            assert!(
                r.complete,
                "arm {name} without the exemption, eager {eager}"
            );
            assert!(
                !ours(&ax, &r.out).0.contains(&a),
                "arm {name} without the exemption, eager {eager}: A is unsatisfiable, so the control no longer loses"
            );
        }
    }
}

/// L1 on the flags of the stored clauses directly: the same clause gets the flags of each
/// arm, a marker over x does not make a clause ground-bodied, and an empty body never does.
#[test]
fn flags_of_each_arm_follow_the_body() {
    let path = fixture_dir("dl1220").join("hd1.ofn");
    let ax = axioms_of(&path);
    for (name, arm) in ARMS {
        let r = classify(&ax, arm, false, false, Some(200_000));
        assert!(r.complete, "arm {name}");
        assert!(
            r.totals.flags.is_empty(),
            "arm {name}: {:?}",
            r.totals.flags
        );
        if arm.select_ground || arm.ground_body_cut {
            assert!(r.totals.gbody > 0, "arm {name} cut nothing");
        } else {
            assert_eq!(r.totals.gbody, 0, "arm {name}");
        }
    }
}

mod rule_cases {
    use super::*;
    use crate::classify::dl_clause::{Clause, Lit, Made, RTerm, XLit, with_ground_total};
    use crate::classify::dl_root::{
        self,
        tests::{Probe, Sig, c, probe_ix},
    };
    use crate::classify::dl_rules::{self, DlRun, dix, dl, ds};
    use crate::classify::index::{Ex, Index};
    use crate::classify::saturate::{Concl, State};

    struct Context<'a> {
        ix: &'a Index,
        me: Ex,
        state: State,
        out: Probe<'a>,
    }

    impl<'a> Context<'a> {
        fn new(ix: &'a Index, run: &'a DlRun, me: Ex) -> Self {
            Self {
                ix,
                me,
                state: State {
                    init: true,
                    ..State::default()
                },
                out: Probe {
                    run,
                    sent: Vec::new(),
                    mine: Vec::new(),
                },
            }
        }

        fn seed(&mut self, body: &[Lit], head: &[Lit]) {
            assert!(ds(&mut self.state).store.add(clause(body, head)).is_some());
        }

        fn flush(&mut self) {
            let processed = if dix(self.ix).is_root(self.me) {
                dl_root::flush(self.ix, &mut self.state, &mut self.out, 128)
            } else {
                dl_rules::flush(self.ix, self.me, &mut self.state, &mut self.out, 128)
            };
            assert!(processed < 128, "probe ran out of flush work");
            assert!(dl(&self.state).is_none_or(|d| d.is_idle() && !d.store.interrupted));
        }

        fn live(&self, body: &[Lit], head: &[Lit]) -> Option<u32> {
            let want = clause(body, head);
            let store = &dl(&self.state)?.store;
            let index = store.clauses.iter().enumerate().position(|(i, s)| {
                s.done
                    && !store.is_dead(i)
                    && s.c.body() == want.body()
                    && s.c.head() == want.head()
            })?;
            Some(index as u32)
        }

        fn link(&mut self, parent: &Self, e: Ex) {
            assert!(dl_rules::dedge(
                self.ix,
                self.me,
                &mut self.state,
                parent.me,
                e,
                &mut self.out
            ));
        }

        fn take_pred(&mut self, child: &Self) -> usize {
            let mut received = 0;
            for &(to, msg) in &child.out.sent {
                if let Concl::PredC(from, cid) = msg
                    && to == self.me
                {
                    assert_eq!(from, child.me);
                    if dl_rules::pred_c(self.ix, self.me, &mut self.state, from, cid, &mut self.out)
                    {
                        received += 1;
                    }
                }
            }
            received
        }
    }

    fn clause(body: &[Lit], head: &[Lit]) -> Clause {
        Clause::new(body.to_vec(), head.to_vec())
    }

    fn lit(ix: &Index, run: &DlRun, v: XLit) -> Lit {
        let Made::Lit(l) = run.lits.lit(v, |r| dix(ix).inv(ix, r)) else {
            panic!("expected a nontrivial literal: {v:?}");
        };
        l
    }

    /// A mixed head can force a local choice that another holder forbids at the
    /// same element. This is a test of a proposed gluing rule on local stores.
    #[test]
    fn separately_satisfiable_outside_fragments_can_disagree_on_a_shared_tuple() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [p, g, h1, h2] = ["P", "G", "H1", "H2"].map(|n| sig.class(n));
        let u = sig.ind("u");
        let r = sig.role("r");
        let first = sig.some_h(r, h1);
        let second = sig.some_h(r, h2);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let local = Lit::x(p);
        let ground = lit(&ix, &run, XLit::Atom(g, c(u, &ix)));
        let mut left = Context::new(&ix, &run, first);
        let mut right = Context::new(&ix, &run, second);
        left.seed(&[], &[local, ground]);
        right.seed(&[local], &[ground]);
        left.flush();
        right.flush();

        let left_id = left.live(&[], &[local, ground]).unwrap();
        let right_id = right.live(&[local], &[ground]).unwrap();
        let left = &dl(&left.state).unwrap().store.clauses[left_id as usize].c;
        let right = &dl(&right.state).unwrap().store.clauses[right_id as usize].c;
        assert!(!dl_rules::pred_ready(&ix, dix(&ix), &run.lits, left));
        // Fix G(u) to false. Ground x in both holders at one quotient element.
        let satisfies = |clause: &Clause, p_at_element: bool| {
            let truth = |l: &Lit| *l == local && p_at_element;
            !clause.body().iter().all(truth) || clause.head().iter().any(truth)
        };
        assert!(satisfies(left, true) && satisfies(right, false));
        assert!(
            [false, true]
                .into_iter()
                .all(|v| !(satisfies(left, v) && satisfies(right, v)))
        );
    }

    #[test]
    fn outside_complementary_query_equality_preserves_both_guards_and_residues() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, b, g, h] = ["A", "B", "G", "H"].map(|n| sig.class(n));
        let [u, v] = ["u", "v"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let [u, v] = [c(u, &ix), c(v, &ix)];
        let l = |xl| lit(&ix, &run, xl);
        let eq = l(XLit::Eq(RTerm::X, u));
        let ne = l(XLit::Ne(RTerm::X, u));
        let other = l(XLit::Ne(RTerm::X, v));
        let [g, h] = [g, h].map(|p| l(XLit::Atom(p, v)));
        let residues = [Lit::x(a), Lit::x(b)];
        for (eq_body, ne_body) in [(&[g][..], &[h][..]), (&[g], &[]), (&[], &[h])] {
            let conditions = [eq_body, ne_body].concat();
            for equality_first in [false, true] {
                let mut holder = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                holder.seed(&[h], &[other, residues[1]]);
                let sides = [(eq_body, eq, residues[0]), (ne_body, ne, residues[1])];
                for i in if equality_first { [0, 1] } else { [1, 0] } {
                    let (guards, pivot, residue) = sides[i];
                    holder.seed(guards, &[pivot, residue]);
                    holder.flush();
                    if i == 0 && equality_first {
                        assert!(holder.live(&conditions, &residues).is_none());
                    }
                }
                assert!(holder.live(&conditions, &residues).is_some());
            }
        }
    }

    /// In Origin D, the rebased x = w can return along an ordinary
    /// existential edge with a complex filler. Its predecessor has the
    /// image of the ordinary atom on that same edge.
    #[test]
    fn outside_rebase_returns_to_the_matching_predecessor_filler() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, b, g, p] = ["A", "B", "G", "P"].map(|n| sig.class(n));
        let [u, w] = ["u", "w"].map(|n| sig.ind(n));
        let [r, s] = ["r", "s"].map(|n| sig.role(n));
        let e = sig.some_h(s, b);
        let inner = sig.conjunction(a, b);
        let outer = sig.some_h(r, inner);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |v| lit(&ix, &run, v);
        let [RTerm::C(u), w] = [c(u, &ix), c(w, &ix)] else {
            panic!("constant")
        };
        let f = RTerm::Fc(e, u);
        let g = l(XLit::Atom(g, w));
        let source = l(XLit::Eq(RTerm::X, f));
        let rebase = l(XLit::Eq(f, w));
        let transported = l(XLit::Eq(RTerm::Fx(outer), w));
        let answer = l(XLit::Atom(a, w));
        for late in [false, true] {
            let mut parent = Context::new(&ix, &run, p);
            let mut holder = Context::new(&ix, &run, inner);
            parent.state.subs.insert(outer);
            assert!(dix(&ix).core(outer).contains(&a));
            if !late {
                holder.link(&parent, outer);
            }
            holder.seed(&[g], &[source]);
            holder.seed(&[], &[rebase]);
            holder.flush();
            assert!(holder.live(&[g], &[l(XLit::Eq(RTerm::X, w))]).is_some());
            if late {
                holder.link(&parent, outer);
            }
            assert!(parent.take_pred(&holder) > 0);
            parent.flush();
            assert!(parent.live(&[g], &[transported]).is_some());
            assert!(parent.live(&[g], &[answer]).is_some());
            assert!(parent.live(&[], &[answer]).is_none());
        }
    }

    #[test]
    fn raw_predecessor_diagonal_returns_to_the_ordinary_and_rooted_predecessors() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, p, g] = ["A", "P", "G"].map(|n| sig.class(n));
        let u = sig.ind("u");
        let (r, _) = sig.role_with_inv("r");
        let e = sig.some_h(r, a);
        let (ix, _) = probe_ix(sig);
        for links_first in [false, true] {
            let run = DlRun::new(false, Default::default());
            let u = c(u, &ix);
            let l = |xl| lit(&ix, &run, xl);
            let condition = l(XLit::Atom(g, u));
            let diagonal = |t| l(XLit::Role(r, t, t));
            for (successor, t) in [(a, RTerm::X), (dix(&ix).hyp[&e], u)] {
                let mut child = Context::new(&ix, &run, successor);
                let mut parent = Context::new(&ix, &run, p);
                if t == RTerm::X {
                    parent.state.subs.insert(e);
                } else {
                    parent.seed(&[], &[l(XLit::Atom(e, u))]);
                    parent.flush();
                }
                if links_first {
                    child.link(&parent, e);
                }
                child.seed(&[condition], &[diagonal(RTerm::Y)]);
                child.flush();
                if !links_first {
                    child.link(&parent, e);
                }
                assert!(parent.take_pred(&child) > 0);
                parent.flush();
                assert!(parent.live(&[condition], &[diagonal(t)]).is_some());
            }
        }
    }

    #[test]
    fn ground_body_replacement_keeps_the_equality_assumptions() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [h, p, d] = ["H", "P", "D"].map(|n| sig.class(n));
        let names = ["a", "b", "c"].map(|n| sig.ind(n));
        let (r, _) = sig.role_with_inv("r");
        let (ix, _) = probe_ix(sig);
        for guards_first in [false, true] {
            let run = DlRun::new(false, Default::default());
            let mut terms = names.map(|n| c(n, &ix));
            terms.sort();
            let [a, b, c] = terms;
            let l = |xl| lit(&ix, &run, xl);
            let eq = |s, t| l(XLit::Eq(s, t));
            let [ba, ca, cb] = [eq(b, a), eq(c, a), eq(c, b)];
            let atom = |t| l(XLit::Atom(p, t));
            let role = |s, t| l(XLit::Role(r, s, t));
            let head = [Lit::x(d)];
            let mut holder = Context::new(&ix, &run, h);
            for receive_guards in [guards_first, !guards_first] {
                if receive_guards {
                    for guard in [ba, ca] {
                        assert!(dl_root::hyp_l(
                            &mut holder.state,
                            guard.xid(),
                            &mut holder.out
                        ));
                    }
                } else {
                    holder.seed(&[cb, atom(b), role(b, c)], &head);
                }
                holder.flush();
            }
            assert!(holder.live(&[ba, ca, atom(a), role(a, a)], &head).is_some());
            assert!(holder.live(&[atom(a), role(a, a)], &head).is_none());
            assert!(!holder.out.mine.contains(&Concl::Sub(d)));
        }
    }

    #[test]
    fn a_guard_on_one_predicate_rebases_on_a_conditional_equality() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [p, goal, q] = ["P", "D", "Q"].map(|n| sig.class(n));
        let names = ["a", "b"].map(|n| sig.ind(n));
        let (ix, root) = probe_ix(sig);
        for root_notice in [false, true] {
            for equality_first in [false, true] {
                let run = DlRun::new(false, Default::default());
                let mut ts = names.map(|n| c(n, &ix));
                ts.sort();
                let [a, b] = ts;
                let eq = lit(&ix, &run, XLit::Eq(a, b));
                let small = lit(&ix, &run, XLit::Atom(p, a));
                let large = lit(&ix, &run, XLit::Atom(p, b));
                let answer = lit(&ix, &run, XLit::Atom(goal, a));
                let mut h = Context::new(&ix, &run, if root_notice { root } else { q });
                for receive in [equality_first, !equality_first] {
                    if receive {
                        if root_notice {
                            assert!(dl_root::rmark(&ix, &mut h.state, q, eq.xid(), &mut h.out));
                            assert!(h.out.mine.contains(&Concl::HypL(eq.xid())));
                        }
                        assert!(dl_root::hyp_l(&mut h.state, eq.xid(), &mut h.out));
                    } else {
                        h.seed(&[large], &[answer]);
                    }
                    h.flush();
                }
                assert!(h.live(&[eq, small], &[answer]).is_some());
                assert!(h.live(&[small], &[answer]).is_none());
            }
        }
    }

    #[test]
    fn guard_rewrites_visit_only_the_high_endpoint_and_materialize_each_product_once() {
        use crate::classify::dl_clause::Rooted;
        use crate::classify::dl_rules::{Found, meter_probe, side};
        use crate::classify::saturate::Guard;

        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let q = sig.class("Q");
        let predicates: Vec<_> = (0..32).map(|i| sig.class(&format!("P{i}"))).collect();
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let inv = |r| dix(&ix).inv(&ix, r);
        let order = Rooted {
            ix: &ix,
            lits: &run.lits,
            inv: &inv,
            ground_total: true,
            total_named: false,
        };
        let eq = |a, b| lit(&ix, &run, XLit::Eq(RTerm::C(a), RTerm::C(b)));
        let step = eq(0, 1);
        let marker = clause(&[step], &[step]);
        let mut body: Vec<_> = predicates
            .iter()
            .map(|&p| lit(&ix, &run, XLit::Atom(p, RTerm::C(1))))
            .collect();
        body.extend([eq(1, 2), eq(1, 3)]);
        let target = clause(&body, &[Lit::x(q)]);
        let mut rewritten: Vec<_> = predicates
            .iter()
            .map(|&p| lit(&ix, &run, XLit::Atom(p, RTerm::C(0))))
            .collect();
        rewritten.push(step);
        let expected = [
            [eq(1, 2), eq(1, 3)],
            [eq(0, 2), eq(1, 3)],
            [eq(1, 2), eq(0, 3)],
        ]
        .map(|pair| {
            let mut body = rewritten.clone();
            body.extend(pair);
            clause(&body, target.head())
        });

        for marker_first in [false, true] {
            let mut h = Context::new(&ix, &run, root);
            let mut max = Vec::new();
            let mut add = |st: &mut State, c: &Clause| {
                let store = &mut ds(st).store;
                assert!(store.add(c.clone()).is_some());
                assert!(store.next(&ix, Some(&order), &mut max).is_some());
            };
            for a in (4..516).step_by(2) {
                let e = eq(a, a + 1);
                let notice = clause(&[e], &[e]);
                add(&mut h.state, &notice);
                let mut out = Guard::new(&mut h.out);
                let mut found = Found::default();
                meter_probe::take();
                assert!(dl_root::join_head(
                    &ix,
                    &h.state,
                    &notice,
                    e,
                    &side(&notice, e),
                    &mut found,
                    &mut out,
                    false
                ));
                assert!(
                    meter_probe::take().0 <= 1,
                    "a disjoint marker scanned other guards"
                );
            }
            let order = if marker_first {
                [&marker, &target]
            } else {
                [&target, &marker]
            };
            for c in order {
                add(&mut h.state, c);
            }
            let store = &dl(&h.state).unwrap().store;
            assert_eq!(store.bytes(), store.scan_bytes());
            let copy = store.clone();
            assert_eq!(copy.bytes(), copy.scan_bytes());
            let mut out = Guard::new(&mut h.out);
            let mut found = Found::default();
            if marker_first {
                assert!(dl_root::join_body(
                    &ix, &h.state, &target, &mut found, &mut out
                ));
            } else {
                assert!(dl_root::join_head(
                    &ix,
                    &h.state,
                    &marker,
                    step,
                    &side(&marker, step),
                    &mut found,
                    &mut out,
                    false
                ));
            }
            let actual: Vec<_> = found
                .one_traced()
                .into_iter()
                .filter(|(_, rule)| *rule == "body-eq")
                .map(|((b, h), _)| clause(&b, &h))
                .collect();
            assert_eq!(actual.len(), expected.len());
            for want in &expected {
                assert!(
                    actual
                        .iter()
                        .any(|c| c.body() == want.body() && c.head() == want.head())
                );
            }
        }
    }

    #[test]
    fn conditional_guard_descent_preserves_every_equality_on_a_longer_path() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [p, goal, q] = ["P", "D", "Q"].map(|n| sig.class(n));
        let names = ["a", "b", "c"].map(|n| sig.ind(n));
        let (ix, _) = probe_ix(sig);
        for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
            let run = DlRun::new(false, Default::default());
            let mut constants = names.map(|n| c(n, &ix));
            constants.sort();
            let [a, b, c] = constants;
            let eq = |i, j| lit(&ix, &run, XLit::Eq(i, j));
            let atom = |i| lit(&ix, &run, XLit::Atom(p, i));
            let mut holder = Context::new(&ix, &run, q);
            for event in order {
                if event == 0 {
                    holder.seed(&[atom(c)], &[Lit::x(goal)]);
                } else {
                    let step = [eq(c, b), eq(b, a)][event - 1];
                    assert!(dl_root::hyp_l(
                        &mut holder.state,
                        step.xid(),
                        &mut holder.out
                    ));
                }
                holder.flush();
            }
            let head = [Lit::x(goal)];
            assert!(holder.live(&[eq(c, b), eq(b, a), atom(a)], &head).is_some());
            assert!(holder.live(&[eq(c, b), atom(a)], &head).is_none());
            assert!(holder.live(&[eq(b, a), atom(a)], &head).is_none());
        }
    }

    #[test]
    fn root_replays_a_query_equality_to_an_unrelated_guard_holder_in_either_order() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [p, goal, q] = ["P", "D", "Q"].map(|n| sig.class(n));
        let names = ["a", "b"].map(|n| sig.ind(n));
        let role = sig.role("r");
        let outside = sig.some_h(role, goal);
        let (ix, root) = probe_ix(sig);
        for registration_first in [false, true] {
            let run = DlRun::new(false, Default::default());
            let mut constants = names.map(|n| c(n, &ix));
            constants.sort();
            let [a, b] = constants;
            let eq = lit(&ix, &run, XLit::Eq(a, b));
            let smaller = lit(&ix, &run, XLit::Atom(p, a));
            let larger = lit(&ix, &run, XLit::Atom(p, b));
            let mut h = Context::new(&ix, &run, outside);
            let mut vr = Context::new(&ix, &run, root);
            h.seed(&[larger], &[Lit::x(goal)]);
            h.flush();
            for register in [registration_first, !registration_first] {
                if register {
                    let RTerm::C(id) = b else { unreachable!() };
                    assert!(h.out.sent.contains(&(root, Concl::REdge(outside, id))));
                    assert!(dl_root::redge(&mut vr.state, outside, id, &mut vr.out));
                } else {
                    assert!(dl_root::rmark(&ix, &mut vr.state, q, eq.xid(), &mut vr.out));
                    assert!(vr.out.mine.contains(&Concl::HypL(eq.xid())));
                    assert!(dl_root::hyp_l(&mut vr.state, eq.xid(), &mut vr.out));
                    vr.flush();
                }
            }
            assert!(vr.out.sent.contains(&(outside, Concl::HypL(eq.xid()))));
            assert!(dl_root::hyp_l(&mut h.state, eq.xid(), &mut h.out));
            h.flush();
            assert!(h.live(&[smaller, eq], &[Lit::x(goal)]).is_some());
            assert!(h.live(&[smaller], &[Lit::x(goal)]).is_none());
        }
    }

    /// The first hop substitutes x by f_e(u) and keeps the ground condition. Even a
    /// registered predecessor of the holder never receives that clause on the second hop.
    #[test]
    fn rooted_pred_carries_the_condition_but_the_function_head_stops_a_second_hop() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, g, p] = ["A", "G", "P"].map(|n| sig.class(n));
        let [u, v, w] = ["u", "v", "w"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let h = sig.some_h(r, p);
        let (ix, root) = probe_ix(sig);
        let dx = dix(&ix);
        let run = DlRun::new(false, Default::default());
        let l = |v| lit(&ix, &run, v);
        let [RTerm::C(u), v, w] = [c(u, &ix), c(v, &ix), c(w, &ix)] else {
            panic!("constants");
        };
        let f = RTerm::Fc(e, u);
        let trigger = l(XLit::Atom(a, f));
        let condition = l(XLit::Atom(g, v));
        let equality = l(XLit::Eq(RTerm::X, w));
        let role = l(XLit::Role(r, RTerm::X, w));
        let sent_equality = l(XLit::Eq(f, w));
        let sent_role = l(XLit::Role(r, f, w));
        for predecessor_first in [false, true] {
            let mut holder = Context::new(&ix, &run, dx.hyp[&h]);
            let mut ancestor = Context::new(&ix, &run, root);
            let mut child = Context::new(&ix, &run, dx.hyp[&e]);
            ancestor.seed(&[], &[l(XLit::Atom(h, RTerm::C(u)))]);
            ancestor.flush();
            assert!(ancestor.out.sent.iter().any(|&(to, msg)| {
                to == holder.me
                    && matches!(msg, Concl::DEdge(from, edge) if from == root && edge == h)
            }));
            holder.seed(&[], &[trigger]);
            holder.flush();
            assert!(holder.out.sent.iter().any(|&(to, msg)| {
                to == child.me
                    && matches!(msg, Concl::DEdge(from, edge) if from == holder.me && edge == e)
            }));
            if predecessor_first {
                holder.link(&ancestor, h);
            }
            child.link(&holder, e);
            child.seed(&[condition], &[equality]);
            child.seed(&[condition], &[role]);
            child.flush();
            assert_eq!(holder.take_pred(&child), 2);
            holder.flush();
            assert!(holder.live(&[condition], &[sent_equality]).is_some());
            assert!(holder.live(&[condition], &[sent_role]).is_some());
            if !predecessor_first {
                holder.link(&ancestor, h);
            }
            assert!(
                !holder
                    .out
                    .sent
                    .iter()
                    .any(|&(to, msg)| { to == ancestor.me && matches!(msg, Concl::PredC(..)) })
            );
        }

        let mut query = Context::new(&ix, &run, a);
        let mut ordinary = Context::new(&ix, &run, p);
        ordinary.state.subs.insert(e);
        query.link(&ordinary, e);
        query.seed(&[condition], &[equality, role]);
        query.seed(&[condition], &[equality, Lit::x(p)]);
        query.flush();
        assert_eq!(ordinary.take_pred(&query), 1);
        ordinary.flush();
        assert!(dl(&ordinary.state).is_none_or(|d| d.store.clauses.is_empty()));
    }

    #[test]
    fn a_root_producer_discharges_a_function_head_in_its_holder_in_both_orders() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, g] = ["A", "G"].map(|n| sig.class(n));
        let [u, v, w] = ["u", "v", "w"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |v| lit(&ix, &run, v);
        let [RTerm::C(u), RTerm::C(v), w] = [c(u, &ix), c(v, &ix), c(w, &ix)] else {
            panic!("constants");
        };
        let g = l(XLit::Atom(g, RTerm::C(v)));
        let eq = l(XLit::Eq(RTerm::Fc(e, u), w));

        for producer_first in [false, true] {
            let mut origin = Context::new(&ix, &run, root);
            let mut holder = Context::new(&ix, &run, dix(&ix).hyp[&e]);
            if producer_first {
                origin.seed(&[], &[g]);
                origin.flush();
                assert!(dl_root::hyp_l(&mut holder.state, g.xid(), &mut holder.out));
            } else {
                holder.seed(&[g], &[eq]);
            }
            holder.flush();
            assert!(holder.out.sent.iter().any(|&(to, msg)| {
                to == root && matches!(msg, Concl::REdge(from, u) if from == holder.me && u == v)
            }));
            if !producer_first {
                assert!(dl_root::hyp_l(&mut holder.state, g.xid(), &mut holder.out));
                holder.flush();
                assert!(holder.live(&[g], &[eq]).is_some());
            }
            assert!(
                !holder
                    .out
                    .sent
                    .iter()
                    .any(|&(_, msg)| matches!(msg, Concl::RFact(_)))
            );
            assert!(dl_root::redge(
                &mut origin.state,
                holder.me,
                v,
                &mut origin.out
            ));
            if !producer_first {
                origin.seed(&[], &[g]);
                origin.flush();
            }
            let cid = origin
                .out
                .sent
                .iter()
                .find_map(|&(to, msg)| match msg {
                    Concl::RPred(cid) if to == holder.me => Some(cid),
                    _ => None,
                })
                .expect("the root delivers the producer");
            assert!(dl_root::rpred_c(
                &ix,
                &mut holder.state,
                cid,
                &mut holder.out
            ));
            if producer_first {
                holder.flush();
                holder.seed(&[g], &[eq]);
            }
            holder.flush();
            assert!(
                holder.out.sent.iter().any(|&(to, msg)| {
                    to == root
                        && matches!(msg, Concl::RFact(cid)
                    if run.table.get(cid).body().is_empty() && run.table.get(cid).head() == [eq])
                }),
                "the empty-body conclusion is promoted, producer first {producer_first}"
            );
        }
    }

    #[test]
    fn disjunctive_join_keeps_reverse_query_eq_and_factor_executable() {
        let _observe = Observe::start(ARMS[0].1);
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [q, b] = ["Q", "B"].map(|n| sig.class(n));
            let [u, v] = ["u", "v"].map(|n| sig.ind(n));
            let r = sig.role("r");
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |v| lit(&ix, &run, v);
            let (u, v) = (c(u, &ix), c(v, &ix));
            let (hi, lo) = if u > v { (u, v) } else { (v, u) };
            let g = l(XLit::Role(r, hi, lo));
            let residue = l(XLit::Role(r, lo, lo));
            let eq = l(XLit::Eq(RTerm::X, hi));
            let eq_lo = l(XLit::Eq(RTerm::X, lo));
            let different = l(XLit::Ne(hi, lo));
            let b_hi = l(XLit::Atom(b, hi));

            let mut incoming = Context::new(&ix, &run, q);
            incoming.seed(&[], &[eq_lo, residue, eq]);
            incoming.flush();
            let id = incoming.live(&[], &[eq_lo, residue, eq]).unwrap();
            let maxima = dl(&incoming.state).unwrap().store.maxima(id);
            assert!(maxima.contains(&eq) && maxima.contains(&residue));
            assert!(!maxima.contains(&eq_lo));
            assert!(incoming.live(&[], &[residue, eq, different]).is_some());

            for producer_first in [false, true] {
                let mut query = Context::new(&ix, &run, q);
                let premises = [clause(&[], &[g, residue]), clause(&[g], &[eq])];
                for i in if producer_first { [0, 1] } else { [1, 0] } {
                    query.seed(premises[i].body(), premises[i].head());
                    query.flush();
                }
                let producer = query.live(&[], &[g, residue]).expect("live producer");
                let result = query
                    .live(&[], &[eq, residue])
                    .expect("Join discharged the body");
                let store = &dl(&query.state).unwrap().store;
                assert_eq!(store.maxima(producer), &[g]);
                assert!(store.maxima(result).contains(&residue));
                assert!(store.maxima(result).contains(&eq));
                query.seed(&[], &[b_hi]);
                query.flush();
                assert!(query.live(&[], &[residue, Lit::x(b)]).is_some());

                let mut factor = Context::new(&ix, &run, q);
                factor.seed(&[], &[g, residue]);
                factor.seed(&[g], &[eq, eq_lo]);
                factor.flush();
                assert!(factor.live(&[], &[residue, eq, different]).is_some());
            }
        });
    }

    #[test]
    fn mixed_query_residues_preserve_reverse_eq_and_factor_products() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [q, z, b, g] = ["Q", "Z", "B", "G"].map(|s| sig.class(s));
        let constants = ["a", "b"].map(|s| sig.ind(s));
        let r = sig.role("r");
        let e = sig.some_h(r, b);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let mut terms = constants.map(|v| c(v, &ix));
        terms.sort_unstable();
        let [lo, hi] = terms;
        let RTerm::C(base) = lo else {
            panic!("constant")
        };
        let high = l(XLit::Eq(RTerm::X, hi));
        let low = l(XLit::Eq(RTerm::X, lo));
        let ground = l(XLit::Atom(g, lo));

        let target = l(XLit::Atom(b, hi));
        let local = Lit::x(z);
        for equality_first in [false, true] {
            let mut query = Context::new(&ix, &run, q);
            let mixed = [ground, local, high];
            let unit = [target];
            for head in if equality_first {
                [&mixed[..], &unit[..]]
            } else {
                [&unit[..], &mixed[..]]
            } {
                query.seed(&[], head);
                query.flush();
            }
            assert!(query.live(&[], &[ground, local, Lit::x(b)]).is_some());
        }
        let foreign = l(XLit::Atom(g, RTerm::Fc(e, base)));
        let mut query = Context::new(&ix, &run, q);
        query.seed(&[], &[foreign, low, high]);
        query.flush();
        let different = l(XLit::Ne(lo, hi));
        assert!(query.live(&[], &[foreign, different, high]).is_some());
        assert!(query.live(&[], &[different, high]).is_none());
    }

    #[test]
    fn wide_hidden_factor_waits_for_a_constant_identification() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [q, g] = ["Q", "G"].map(|s| sig.class(s));
        let names: Vec<_> = (0..21).map(|i| sig.ind(&format!("n{i}"))).collect();
        let r = sig.role("r");
        let e = sig.some_h(r, g);
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let mut terms: Vec<_> = names.into_iter().map(|n| c(n, &ix)).collect();
        terms.sort_unstable();
        let hi = terms[20];
        let (RTerm::C(base), RTerm::C(other)) = (terms[0], terms[1]) else {
            unreachable!()
        };
        let foreign = l(XLit::Atom(g, RTerm::Fc(e, other)));
        for (me, pivot) in [
            (q, RTerm::X),
            (q, RTerm::Fc(e, base)),
            (root, RTerm::Fc(e, base)),
        ] {
            let eq = |t| l(XLit::Eq(pivot, t));
            let mut head: Vec<_> = terms.iter().copied().map(eq).collect();
            head.push(foreign);
            let mut holder = Context::new(&ix, &run, me);
            holder.seed(&[], &head);
            holder.flush(); // At most 128 processed clauses for 2^20 potential subsets.
            for (i, &lo) in terms[..20].iter().enumerate() {
                let mut product = head.clone();
                let residue = l(XLit::Ne(lo, hi));
                product[i] = residue;
                let id = holder.live(&[], &product).expect("one-step Factor");
                let maxima = dl(&holder.state).unwrap().store.maxima(id);
                assert!(maxima.contains(&eq(hi)), "Eq remains active on {pivot:?}");
                assert!(maxima.contains(&residue), "discharge {lo:?} ≉ {hi:?}");
            }

            // Discharging the first inequality lets Factor take the next alternative.
            let [a, b] = [terms[0], terms[1]];
            let mixed = [foreign, eq(a), eq(b), eq(hi)];
            let unit = [l(XLit::Eq(a, hi))];
            for equality_first in [false, true] {
                let mut small = Context::new(&ix, &run, me);
                for h in if equality_first {
                    [&unit[..], &mixed[..]]
                } else {
                    [&mixed[..], &unit[..]]
                } {
                    small.seed(&[], h);
                    small.flush();
                }
                assert!(
                    small
                        .live(&[], &[foreign, eq(hi), l(XLit::Ne(b, hi))])
                        .is_some(),
                    "Factor after discharge in holder {me} for {pivot:?}, equality first {equality_first}"
                );
            }
        }
    }

    /// Resolving G in G ∨ x != u and G → x = u yields a tautology.
    /// Neither premise justifies publishing an equality unit in the query.
    #[test]
    fn complementary_join_does_not_supply_an_empty_body_query_equality() {
        let _observe = Observe::start(ARMS[0].1);
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let q = sig.class("Q");
            let u = sig.ind("u");
            let r = sig.role("r");
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let u = c(u, &ix);
            let eq = lit(&ix, &run, XLit::Eq(RTerm::X, u));
            let ne = lit(&ix, &run, XLit::Ne(RTerm::X, u));
            let g = lit(&ix, &run, XLit::Role(r, u, u));
            for producer_first in [false, true] {
                let mut holder = Context::new(&ix, &run, q);
                let pair = [clause(&[], &[g, ne]), clause(&[g], &[eq])];
                for i in if producer_first { [0, 1] } else { [1, 0] } {
                    holder.seed(pair[i].body(), pair[i].head());
                    holder.flush();
                }
                let producer = holder.live(&[], &[g, ne]).unwrap();
                let store = &dl(&holder.state).unwrap().store;
                assert_eq!(store.maxima(producer), &[g]);
                assert!(holder.live(&[g], &[eq]).is_some());
                assert!(holder.live(&[], &[ne, eq]).is_none());
                assert!(
                    !store
                        .live_clauses()
                        .any(|s| s.c.body().is_empty() && s.c.head().contains(&eq))
                );
            }
        });
    }

    #[test]
    fn ordinary_pred_recovers_forward_query_eq_and_factor_but_not_reverse_eq() {
        let mut sig = Sig::new();
        let [q, b, g, p] = ["Q", "B", "G", "P"].map(|n| sig.class(n));
        let [u, v] = ["u", "v"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, q);
        let (ix, _) = probe_ix(sig);
        let (u, v) = (c(u, &ix), c(v, &ix));
        let (hi, lo) = if u > v { (u, v) } else { (v, u) };

        for select in [false, true] {
            let _observe = Observe::start(ARMS[usize::from(!select)].1);
            let run = DlRun::new(false, Default::default());
            let l = |v| lit(&ix, &run, v);
            let g = l(XLit::Atom(g, u));
            let b_hi = l(XLit::Atom(b, hi));
            let q_hi = l(XLit::Atom(q, hi));
            let ne = l(XLit::Ne(hi, lo));
            let x_hi = l(XLit::Eq(RTerm::X, hi));
            let x_lo = l(XLit::Eq(RTerm::X, lo));
            let fx_hi = l(XLit::Eq(RTerm::Fx(e), hi));
            for factor in [false, true] {
                let mut query = Context::new(&ix, &run, q);
                let mut parent = Context::new(&ix, &run, p);
                query.state.subs.insert(q);
                parent.state.subs.insert(e);
                query.link(&parent, e);
                if factor {
                    query.seed(&[g], &[x_hi, x_lo]);
                } else {
                    query.seed(&[g], &[x_hi]);
                    query.seed(&[], &[b_hi]);
                }
                query.flush();
                assert!(parent.take_pred(&query) > 0);
                parent.flush();
                if factor {
                    assert_eq!(query.live(&[g], &[x_hi, ne]).is_some(), !select);
                    assert!(parent.live(&[g], &[fx_hi, ne]).is_some());
                } else {
                    assert_eq!(query.live(&[g], &[q_hi]).is_some(), !select);
                    assert_eq!(query.live(&[g], &[Lit::x(b)]).is_some(), !select);
                    assert!(parent.live(&[g], &[fx_hi]).is_some());
                    assert!(parent.live(&[], &[b_hi]).is_some());
                    assert!(parent.live(&[g], &[q_hi]).is_some());
                    assert!(parent.live(&[g], &[Lit::f(e, b)]).is_none());
                }
            }
        }
    }

    /// A plain-ground producer can carry an incomparable, larger Fc equality.
    /// Join then hides the ordered Factor pivots. The product must keep that residue.
    #[test]
    fn fc_join_recovers_factor_under_a_foreign_equality() {
        let _observe = Observe::start(ARMS[0].1);
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [q, d, b] = ["Q", "D", "B"].map(|n| sig.class(n));
            let ids = ["a", "b", "c"].map(|n| sig.ind(n));
            let r = sig.role("r");
            let e = sig.some_h(r, b);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |v| lit(&ix, &run, v);
            let mut terms = ids.map(|id| c(id, &ix));
            terms.sort_unstable();
            let [RTerm::C(a), RTerm::C(v), k] = terms else {
                panic!("constants");
            };
            let low = RTerm::Fc(e, a);
            let high = RTerm::Fc(e, v);
            let g = l(XLit::Role(r, RTerm::C(v), k));
            let plain = l(XLit::Atom(d, k));
            let foreign = l(XLit::Eq(high, k));
            let first = l(XLit::Eq(low, RTerm::C(v)));
            let second = l(XLit::Eq(low, RTerm::C(a)));
            let ne = l(XLit::Ne(RTerm::C(a), RTerm::C(v)));
            let atom = l(XLit::Atom(b, low));
            let role = l(XLit::Role(r, k, low));

            for residue in [plain, foreign] {
                for head in [vec![first, second], vec![atom], vec![role]] {
                    for producer_first in [false, true] {
                        let mut holder = Context::new(&ix, &run, q);
                        let premises = [clause(&[], &[g, residue]), clause(&[g], &head)];
                        for i in if producer_first { [0, 1] } else { [1, 0] } {
                            holder.seed(premises[i].body(), premises[i].head());
                            holder.flush();
                        }
                        let producer = holder.live(&[], &[g, residue]).unwrap();
                        let mut joined = head.clone();
                        joined.push(residue);
                        let result = holder.live(&[], &joined).expect("Join discharged G");
                        let store = &dl(&holder.state).unwrap().store;
                        assert!(store.maxima(producer).contains(&g));
                        if head.len() == 1 {
                            assert!(store.maxima(result).contains(&head[0]));
                        } else {
                            assert!(store.maxima(result).contains(&first));
                            assert!(!store.maxima(result).contains(&second));
                            assert!(holder.live(&[], &[residue, first, ne]).is_some());
                        }
                    }
                }
            }
        });
    }

    /// An active Fc term registers its base. This alone delivers the other
    /// empty-body premise, whichever half of the Eq pair the root holds.
    #[test]
    fn fc_join_split_owner_eq_uses_only_the_shared_base() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [q, b] = ["Q", "B"].map(|n| sig.class(n));
        let [base, other] = ["base", "other"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, b);
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let RTerm::C(base) = c(base, &ix) else {
            panic!("constant");
        };
        let other = c(other, &ix);
        let fc = RTerm::Fc(e, base);
        let eq = lit(&ix, &run, XLit::Eq(fc, other));
        let atom = lit(&ix, &run, XLit::Atom(b, fc));
        let answer = lit(&ix, &run, XLit::Atom(b, other));
        for (in_root, in_query) in [(eq, atom), (atom, eq)] {
            for fact_first in [false, true] {
                let mut origin = Context::new(&ix, &run, root);
                let mut holder = Context::new(&ix, &run, q);
                holder.seed(&[], &[in_query]);
                holder.flush();
                assert!(holder.out.sent.iter().any(|&(to, msg)| {
                    to == root && matches!(msg, Concl::REdge(from, u) if from == q && u == base)
                }));
                if fact_first {
                    origin.seed(&[], &[in_root]);
                    origin.flush();
                }
                assert!(dl_root::redge_at(
                    &ix,
                    &mut origin.state,
                    q,
                    base,
                    &mut origin.out
                ));
                if !fact_first {
                    origin.seed(&[], &[in_root]);
                    origin.flush();
                }
                let cid = origin
                    .out
                    .sent
                    .iter()
                    .find_map(|&(to, msg)| match msg {
                        Concl::RPred(id) if to == q && run.table.get(id).head() == [in_root] => {
                            Some(id)
                        }
                        _ => None,
                    })
                    .expect("register or offer sends the root premise");
                assert!(dl_root::rpred_c(
                    &ix,
                    &mut holder.state,
                    cid,
                    &mut holder.out
                ));
                holder.flush();
                assert!(holder.live(&[], &[answer]).is_some());
            }
        }
    }

    #[test]
    fn constant_equality_rewrites_the_base_of_a_function_term_in_both_orders() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, p] = ["A", "P"].map(|n| sig.class(n));
        let [u, v] = ["u", "v"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |v| lit(&ix, &run, v);
        let [RTerm::C(u), RTerm::C(v)] = [c(u, &ix), c(v, &ix)] else {
            panic!("constants");
        };
        let hi = u.max(v);
        let lo = u.min(v);
        let eq = l(XLit::Eq(RTerm::C(hi), RTerm::C(lo)));
        let edge = |u| l(XLit::Role(r, RTerm::C(u), RTerm::Fc(e, u)));
        for premises in [[eq, edge(hi)], [edge(hi), eq]] {
            let mut holder = Context::new(&ix, &run, p);
            for pivot in premises {
                holder.seed(&[], &[pivot]);
                holder.flush();
            }
            assert!(holder.live(&[], &[edge(lo)]).is_some());
        }
    }

    #[test]
    fn rooted_eq_and_factor_wait_for_discharge_in_both_cut_arms() {
        let mut sig = Sig::new();
        let [a, b, g, p] = ["A", "B", "G", "P"].map(|n| sig.class(n));
        let [u, v] = ["u", "v"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let (ix, _) = probe_ix(sig);
        let [RTerm::C(u), v] = [c(u, &ix), c(v, &ix)] else {
            panic!("constants");
        };
        let fc = RTerm::Fc(e, u);
        let u = RTerm::C(u);
        let (hi, lo) = if u > v { (u, v) } else { (v, u) };

        for &(_, arm) in &ARMS[..2] {
            let _observe = Observe::start(arm);
            let run = DlRun::new(false, Default::default());
            let l = |v| lit(&ix, &run, v);
            let g = l(XLit::Atom(g, u));
            let b_fc = l(XLit::Atom(b, fc));
            let b_hi = l(XLit::Atom(b, hi));
            let eq_hi = l(XLit::Eq(fc, hi));
            let eq_lo = l(XLit::Eq(fc, lo));
            let ne = l(XLit::Ne(hi, lo));

            for factor in [false, true] {
                let mut holder = Context::new(&ix, &run, p);
                let (premise, answer) = if factor {
                    (vec![eq_hi, eq_lo], vec![eq_hi, ne])
                } else {
                    holder.seed(&[], &[b_fc]);
                    (vec![eq_hi], vec![b_hi])
                };
                holder.seed(&[g], &premise);
                holder.flush();
                assert!(holder.live(&[g], &premise).is_some());
                assert!(holder.live(&[g], &answer).is_none());
                assert!(holder.live(&[], &answer).is_none());
                holder.seed(&[], &[g]);
                holder.flush();
                assert!(holder.live(&[], &answer).is_some());
            }
        }
    }

    #[test]
    fn repaired_hyper_and_rooted_pred_resolve_two_selected_partners_in_both_orders() {
        let mut sig = Sig::new();
        let [a, b, g, h, k, p, z] = ["A", "B", "G", "H", "K", "P", "Z"].map(|n| sig.class(n));
        let u = sig.ind("u");
        let r = sig.role("r");
        let e = sig.some_h(r, k);
        sig.clause(vec![a, b], vec![z]);
        let (ix, _) = probe_ix(sig);
        let RTerm::C(u) = c(u, &ix) else {
            panic!("constant")
        };
        for repair in [false, true] {
            let _observe = Observe::start(TestArm {
                sel_partners_x: repair,
                ..ARMS[0].1
            });
            let run = DlRun::new(false, Default::default());
            let l = |v| lit(&ix, &run, v);
            let at = RTerm::C(u);
            let f = RTerm::Fc(e, u);
            let g = l(XLit::Atom(g, at));
            let h = l(XLit::Atom(h, at));
            let z_u = l(XLit::Atom(z, at));
            let inputs = [(g, a), (h, b)];
            for order in [[0, 1], [1, 0]] {
                let mut context = Context::new(&ix, &run, p);
                for i in order {
                    let (cond, atom) = inputs[i];
                    context.seed(&[cond], &[Lit::x(atom)]);
                    context.flush();
                }
                assert_eq!(context.live(&[g, h], &[Lit::x(z)]).is_some(), repair);

                for child_first in [false, true] {
                    let mut holder = Context::new(&ix, &run, p);
                    let mut child = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                    holder.seed(&[], &[l(XLit::Atom(k, f))]);
                    holder.flush();
                    child.link(&holder, e);
                    child.seed(&[Lit::x(a), Lit::x(b)], &[Lit::y(z)]);
                    child.flush();
                    if child_first {
                        assert_eq!(holder.take_pred(&child), 1);
                    }
                    for i in order {
                        let (cond, atom) = inputs[i];
                        holder.seed(&[cond], &[l(XLit::Atom(atom, f))]);
                        holder.flush();
                    }
                    if !child_first {
                        assert_eq!(holder.take_pred(&child), 1);
                        holder.flush();
                    }
                    assert_eq!(holder.live(&[g, h], &[z_u]).is_some(), repair);
                }
            }
        }
    }

    /// Lemma L7 (fail-first falsification): a literal over `x` or `y` that `pred_ready`
    /// refuses (`x ≈ f_e(u)` and `x ≉ hi`) cannot travel to a predecessor, so full
    /// selection must treat it as local in Eq and Factor.
    #[test]
    fn selected_non_pred_ready_eq_and_ne_over_x_stay_local_in_eq_and_factor() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, b, g, p] = ["A", "B", "G", "P"].map(|n| sig.class(n));
        let [u, v, w] = ["u", "v", "w"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let [RTerm::C(u_id), v_t, w_t] = [c(u, &ix), c(v, &ix), c(w, &ix)] else {
            panic!("constants");
        };
        let u_t = RTerm::C(u_id);
        let (hi, lo) = if v_t > w_t { (v_t, w_t) } else { (w_t, v_t) };
        let fc = RTerm::Fc(e, u_id);
        let cond = l(XLit::Atom(g, u_t));
        let eq_x_fc = l(XLit::Eq(RTerm::X, fc));
        let eq_x_w = l(XLit::Eq(RTerm::X, w_t));
        let b_fc = l(XLit::Atom(b, fc));
        let ne_fc_w = l(XLit::Ne(fc, w_t));
        let ne_x_hi = l(XLit::Ne(RTerm::X, hi));
        let ne_x_lo = l(XLit::Ne(RTerm::X, lo));
        let eq_hi_lo = l(XLit::Eq(hi, lo));

        // 1. Selected `cond -> x ≈ f_e(u)` rewrites `-> B(f_e(u))` to `cond -> B(x)` in
        //    both arrival orders, and is never sent by Pred to a registered predecessor.
        for eq_first in [false, true] {
            let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
            let parent = Context::new(&ix, &run, p);
            ctx.link(&parent, e);
            if eq_first {
                ctx.seed(&[cond], &[eq_x_fc]);
                ctx.flush();
                ctx.seed(&[], &[b_fc]);
                ctx.flush();
            } else {
                ctx.seed(&[], &[b_fc]);
                ctx.flush();
                ctx.seed(&[cond], &[eq_x_fc]);
                ctx.flush();
            }
            assert!(
                !ctx.out
                    .sent
                    .iter()
                    .any(|&(to, msg)| to == parent.me && matches!(msg, Concl::PredC(..))),
                "x ≈ f_e(u) fails pred_ready and never goes to a predecessor"
            );
            assert!(
                ctx.live(&[cond], &[Lit::x(b)]).is_some(),
                "selected x ≈ f_e(u) must rewrite B(f_e(u)) to B(x), eq_first={eq_first}"
            );
        }

        // 2. Selected `cond -> x ≈ f_e(u) ∨ x ≈ w` factors on `x ≈ f_e(u)` to keep
        //    `f_e(u) ≉ w` under full selection.
        {
            let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
            ctx.seed(&[cond], &[eq_x_fc, eq_x_w]);
            ctx.flush();
            assert!(
                ctx.live(&[cond], &[eq_x_fc, ne_fc_w]).is_some(),
                "selected Factor on x ≈ f_e(u) must fire under full selection"
            );
        }

        // 3. Selected `cond -> x ≉ hi` is rewritten by `-> hi ≈ lo` to `cond -> x ≉ lo`
        //    in both arrival orders, and is never sent by Pred to a predecessor.
        for ne_first in [false, true] {
            let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
            let parent = Context::new(&ix, &run, p);
            ctx.link(&parent, e);
            if ne_first {
                ctx.seed(&[cond], &[ne_x_hi]);
                ctx.flush();
                ctx.seed(&[], &[eq_hi_lo]);
                ctx.flush();
            } else {
                ctx.seed(&[], &[eq_hi_lo]);
                ctx.flush();
                ctx.seed(&[cond], &[ne_x_hi]);
                ctx.flush();
            }
            assert!(
                !ctx.out.sent.iter().any(|&(to, msg)| {
                    to == parent.me
                        && matches!(msg, Concl::PredC(_, cid)
                            if run.table.get(cid).head().contains(&ne_x_hi)
                                || run.table.get(cid).head().contains(&ne_x_lo))
                }),
                "x ≉ hi and x ≉ lo fail pred_ready and never go to a predecessor"
            );
            assert!(
                ctx.live(&[cond], &[ne_x_lo]).is_some(),
                "selected x ≉ hi must rewrite by hi ≈ lo, ne_first={ne_first}"
            );
        }
    }

    /// Lemma L7 (exhaustive partition): every `XLit` shape mentioning `x` or `y` is either
    /// an atom over `x` (handled unblocked by Hyper over `x` under `sel_partners_x`, with
    /// `SelfLoop` and `self_atoms` diagonals also `local_in` for `Eq(x ↦ u)`), accepted by
    /// `pred_ready` (with `r(x, u)` also `local_in` because ordinary `pred` refuses it), or
    /// `dl_rules::local_in`. Conversely, every `no_xy` literal has `local_in == false`.
    #[test]
    fn local_and_pred_ready_cover_every_xy_xlit_form() {
        let mut sig = Sig::new();
        let [a, b, h] = ["A", "B", "H"].map(|n| sig.class(n));
        let [u, v] = ["u", "v"].map(|n| sig.ind(n));
        // Real DL runs register an inverse for every named object property (`dl_norm.rs`).
        let (r, _r_inv) = sig.role_with_inv("r");
        let e = sig.some_h(r, a);
        let self_loop = sig.self_loop(r);
        let self_atom = sig.self_count(r, b);
        sig.at_most(h, 1, r, b);
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let run = DlRun::new(false, Default::default());
        let inv = |s| dx.inv(&ix, s);
        let [RTerm::C(u_id), RTerm::C(v_id)] = [c(u, &ix), c(v, &ix)] else {
            panic!("constants");
        };
        let terms = [
            RTerm::X,
            RTerm::Y,
            RTerm::C(u_id),
            RTerm::Fx(e),
            RTerm::Fc(e, u_id),
        ];
        let terms2 = [
            RTerm::X,
            RTerm::Y,
            RTerm::C(v_id),
            RTerm::Fx(e),
            RTerm::Fc(e, v_id),
        ];
        let mut forms: Vec<XLit> = Vec::new();
        for &t in &terms {
            forms.push(XLit::Atom(a, t));
            forms.push(XLit::Atom(self_loop, t));
            forms.push(XLit::Atom(self_atom, t));
        }
        for &t1 in &terms {
            for &t2 in &terms2 {
                forms.push(XLit::Role(r, t1, t2));
                if t1 != t2 {
                    forms.push(XLit::Eq(t1, t2));
                    forms.push(XLit::Ne(t1, t2));
                }
            }
        }
        let mut checked_xy = 0usize;
        let mut checked_no_xy = 0usize;
        for xl in forms {
            let no_xy = dl_rules::no_xy(xl);
            let is_local = dl_rules::local_in(&ix, dx, xl);
            if no_xy {
                checked_no_xy += 1;
                assert!(
                    !is_local,
                    "pure no_xy literal must never be marked local_in: {xl:?}"
                );
                continue;
            }
            checked_xy += 1;
            let Made::Lit(l) = run.lits.lit(xl, inv) else {
                continue;
            };
            let is_x_atom = matches!(xl, XLit::Atom(_, RTerm::X));
            let is_diag_x =
                matches!(xl, XLit::Atom(d, RTerm::X) if d == self_loop || d == self_atom);
            let c_only = clause(&[], &[l]);
            let ready = dl_rules::pred_ready(&ix, dx, &run.lits, &c_only);
            let role_xc = matches!(
                xl,
                XLit::Role(_, RTerm::X, RTerm::C(_)) | XLit::Role(_, RTerm::C(_), RTerm::X)
            );
            assert!(
                is_x_atom || is_local || (ready && !role_xc),
                "xy literal escapes Hyper-over-x, ordinary Pred, and local_in: {xl:?}"
            );
            if is_diag_x {
                assert!(
                    is_local && !ready,
                    "diagonal Atom(d, X) must be local_in and refused by pred_ready: {xl:?}"
                );
            }
            if xl == XLit::Atom(a, RTerm::X) {
                assert!(
                    !is_local,
                    "ordinary Atom(A, X) must stay non-local (handled by Hyper over x)"
                );
            }
            if role_xc {
                assert!(
                    is_local,
                    "r(x, u) must be local_in because ordinary pred refuses it"
                );
            }
        }
        assert!(checked_xy > 35 && checked_no_xy > 10);
    }

    /// Lemma L8 (chained Pred transport and transitive marker propagation): across a two-hop
    /// ordinary chain `Q -> H1 -> H2`, `Q` sends marker `G(v) -> G(v)` to `H1`, `H1` relays
    /// that marker to `H2` even though `H1` holds `G(v)` only as a marker, and `H2`'s
    /// `pred_ready` clauses transport back across `H2 -> H1 -> Q` where Join discharges `G(v)`.
    #[test]
    fn chained_successors_propagate_markers_and_transport_pred_clauses_to_query() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [q, h1, h2, g, b] = ["Q", "H1", "H2", "G", "B"].map(|n| sig.class(n));
        let [u, v] = ["u", "v"].map(|n| sig.ind(n));
        let [p1, p2] = ["p1", "p2"].map(|n| sig.role(n));
        let e1 = sig.some_h(p1, h1);
        let e2 = sig.some_h(p2, h2);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let [u_t, v_t] = [c(u, &ix), c(v, &ix)];
        let g_v = l(XLit::Atom(g, v_t));
        let b_u = l(XLit::Atom(b, u_t));

        let mut cq = Context::new(&ix, &run, q);
        let mut c1 = Context::new(&ix, &run, h1);
        let mut c2 = Context::new(&ix, &run, h2);
        cq.state.subs.insert(e1);
        c1.state.subs.insert(e2);
        c1.link(&cq, e1);
        c2.link(&c1, e2);

        // 1. Q holds empty-body `-> G(v)` and sends marker `G(v)` to H1.
        cq.seed(&[], &[g_v]);
        cq.flush();
        let xid = cq
            .out
            .sent
            .iter()
            .find_map(|&(to, msg)| match msg {
                Concl::HypL(id) if to == c1.me => Some(id),
                _ => None,
            })
            .expect("Q sends marker G(v) to H1");
        assert!(dl_root::hyp_l(&mut c1.state, xid, &mut c1.out));
        c1.flush();

        // 2. H1 relays marker `G(v)` to H2 via `ground_out` even though H1 holds it only as
        //    a marker.
        let xid2 = c1
            .out
            .sent
            .iter()
            .find_map(|&(to, msg)| match msg {
                Concl::HypL(id) if to == c2.me => Some(id),
                _ => None,
            })
            .expect("H1 relays marker G(v) to H2");
        assert!(dl_root::hyp_l(&mut c2.state, xid2, &mut c2.out));
        c2.flush();
        for (to, msg) in &c2.out.sent {
            if *to == c1.me
                && let Concl::PredC(_, id) = *msg
            {
                let clause = run.table.get(id);
                assert!(clause.body() != [g_v] || clause.head() != [g_v]);
            }
        }

        // 3. H2 derives `G(v) -> B(u)` and Pred transports it across H2 -> H1 -> Q, where
        //    Join with `-> G(v)` discharges `G(v)` to empty-body `-> B(u)`.
        c2.seed(&[g_v], &[b_u]);
        c2.flush();
        assert!(c1.take_pred(&c2) >= 1);
        c1.flush();
        assert!(c1.live(&[g_v], &[b_u]).is_some());
        assert!(cq.take_pred(&c1) >= 1);
        cq.flush();
        assert!(
            cq.live(&[], &[b_u]).is_some(),
            "two-hop Pred clause G(v) -> B(u) must discharge to empty-body B(u) in Q"
        );
    }

    /// Lemmas L9 (Origin B) and L13 (rooted-edge Eq & Factor): in the root, `restricted_parts`
    /// drops conditional `no_xy` Eq and Factor conclusions on `G(v) -> f_e(u) ≈ w`, but
    /// `m_offer` returns the conditional `f_e(u)` clause to `Q`, where mode `129` `rret`
    /// discharges its body to an empty-body clause so Eq and Factor fire unblocked in `Q`.
    /// A mixed root clause `G1(v1) ∧ G2(v2) -> f_e(u) ≈ w` first discharges a root disjunctive
    /// fact `-> G1(v1) ∨ R1(w)` by Join in the root before `m_offer` returns the remainder to `Q`.
    #[test]
    fn rooted_edge_eq_and_factor_recover_via_root_return_and_mixed_root_join() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, b, g1, g2, r1, q] = ["A", "B", "G1", "G2", "R1", "Q"].map(|n| sig.class(n));
        let [u, v1, v2, w1, w2] = ["u", "v1", "v2", "w1", "w2"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        let (ix, root) = probe_ix(sig);
        let mut run = DlRun::new(false, Default::default());
        run.mrepair = dl_rules::MREPAIR_ON | dl_rules::MREPAIR_CF;
        let l = |xl| lit(&ix, &run, xl);
        let [RTerm::C(u_id), v1_t, v2_t, w1_t, w2_t] =
            [c(u, &ix), c(v1, &ix), c(v2, &ix), c(w1, &ix), c(w2, &ix)]
        else {
            panic!("constants");
        };
        let (hi, lo) = if w1_t > w2_t {
            (w1_t, w2_t)
        } else {
            (w2_t, w1_t)
        };
        let fc = RTerm::Fc(e, u_id);
        // Role atom > class atom under `ground_total`, so `g1_lit` is maximal in `-> g1_lit ∨ r1_lit`.
        let g1_lit = l(XLit::Role(r, v1_t, v2_t));
        let g2_lit = l(XLit::Atom(g2, v2_t));
        let _ = g1;
        let r1_lit = l(XLit::Atom(r1, lo));
        let b_fc = l(XLit::Atom(b, fc));
        let b_hi = l(XLit::Atom(b, hi));
        let eq_hi = l(XLit::Eq(fc, hi));
        let eq_lo = l(XLit::Eq(fc, lo));
        let ne_hi_lo = l(XLit::Ne(hi, lo));

        // 1. Rooted-edge Eq and Factor blocked in root by `restricted_parts`, recovered in Q
        //    via `m_offer -> rret`.
        for factor in [false, true] {
            let mut cr = Context::new(&ix, &run, root);
            let mut cq = Context::new(&ix, &run, q);
            cq.seed(&[], &[g2_lit]);
            if !factor {
                cq.seed(&[], &[b_fc]);
                cr.seed(&[], &[b_fc]);
            }
            cq.flush();
            let note = cq
                .out
                .sent
                .iter()
                .find_map(|&(to, msg)| match msg {
                    Concl::RMark(from, xid) if to == root && from == cq.me => Some(xid),
                    _ => None,
                })
                .expect("Q notifies root of G2(v2)");
            assert!(dl_root::rmark(&ix, &mut cr.state, cq.me, note, &mut cr.out));
            if factor {
                cr.seed(&[g2_lit], &[eq_hi, eq_lo]);
            } else {
                cr.seed(&[g2_lit], &[eq_hi]);
            }
            cr.flush();
            if factor {
                assert!(
                    cr.live(&[g2_lit], &[eq_hi, ne_hi_lo]).is_none(),
                    "restricted_parts blocks conditional Factor in root"
                );
            } else {
                assert!(
                    cr.live(&[g2_lit], &[b_hi]).is_none(),
                    "restricted_parts blocks conditional Eq in root"
                );
            }
            let ret_cid = cr
                .out
                .sent
                .iter()
                .find_map(|&(to, msg)| match msg {
                    Concl::RRet(cid) if to == cq.me => Some(cid),
                    _ => None,
                })
                .expect("root m_offer returns conditional f_e(u) clause to Q");
            assert!(dl_root::rret(&ix, &mut cq.state, ret_cid, &mut cq.out));
            cq.flush();
            if factor {
                assert!(
                    cq.live(&[], &[eq_hi, ne_hi_lo]).is_some(),
                    "Q recovers unblocked Factor on f_e(u) after rret discharge"
                );
            } else {
                assert!(
                    cq.live(&[], &[b_hi]).is_some(),
                    "Q recovers unblocked Eq on f_e(u) after rret discharge"
                );
            }
        }

        // 2. Mixed root disjunctive Join + m_offer return to Q: root holds `-> G1(v1) ∨ R1(lo)`
        //    and `G1(v1) ∧ G2(v2) -> f_e(u) ≈ hi`, discharges `G1(v1)` in the root, and returns
        //    `G2(v2) -> R1(lo) ∨ f_e(u) ≈ hi` to Q (which holds only `-> G2(v2)`).
        with_ground_total(true, || {
            let mut cr = Context::new(&ix, &run, root);
            let mut cq = Context::new(&ix, &run, q);
            cq.seed(&[], &[g2_lit]);
            cq.flush();
            let note = cq
                .out
                .sent
                .iter()
                .find_map(|&(to, msg)| match msg {
                    Concl::RMark(from, xid) if to == root && from == cq.me => Some(xid),
                    _ => None,
                })
                .expect("Q notifies root of G2(v2)");
            assert!(dl_root::rmark(&ix, &mut cr.state, cq.me, note, &mut cr.out));
            cr.seed(&[], &[g1_lit, r1_lit]);
            cr.seed(&[g1_lit, g2_lit], &[eq_hi]);
            cr.flush();
            assert!(
                cr.live(&[g2_lit], &[r1_lit, eq_hi]).is_some(),
                "root Join with empty-body disjunctive producer discharges G1(v1)"
            );
            let ret_cid = cr
                .out
                .sent
                .iter()
                .find_map(|&(to, msg)| match msg {
                    Concl::RRet(cid) if to == cq.me => Some(cid),
                    _ => None,
                })
                .expect("root m_offer returns G2(v2) -> R1(lo) ∨ f_e(u) ≈ hi to Q");
            assert!(dl_root::rret(&ix, &mut cq.state, ret_cid, &mut cq.out));
            cq.flush();
            assert!(
                cq.live(&[], &[r1_lit, eq_hi]).is_some(),
                "Q discharges G2(v2) via mode 129 rret to empty-body R1(lo) ∨ f_e(u) ≈ hi"
            );
        });
    }

    /// Lemma L10 (counting lifting under `gbody`, `sel`, and `sel_partners_x`):
    /// (1) pure-ground `atmost-at` is cut while `gbody` is set and fires once Join discharges
    ///     the ground body;
    /// (2) mixed `atmost-at` (`r(u, x)` beside `r(u, f_e(u))`) is never cut and its `x ≈ f_e(u)`
    ///     conclusion immediately rewrites `B(f_e(u))` to `B(x)` via Lemma L7;
    /// (3) a selected holder `G(v) -> M(x)` at `x` resolves against two ground edges `r(x, w1)`,
    ///     `r(x, w2)` in both arrival orders under `sel_partners_x = true`.
    #[test]
    fn counting_lifts_mixed_premises_immediately_and_pure_ground_after_discharge() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, b, g, m, p] = ["A", "B", "G", "M", "P"].map(|n| sig.class(n));
        let [u, v, w1, w2] = ["u", "v", "w1", "w2"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let e = sig.some_h(r, a);
        sig.at_most(m, 1, r, crate::classify::index::TOP);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let [RTerm::C(u_id), v_t, w1_t, w2_t] = [c(u, &ix), c(v, &ix), c(w1, &ix), c(w2, &ix)]
        else {
            panic!("constants");
        };
        let u_t = RTerm::C(u_id);
        let fc = RTerm::Fc(e, u_id);
        let cond = l(XLit::Atom(g, v_t));
        let m_u = l(XLit::Atom(m, u_t));
        let r_u_w1 = l(XLit::Role(r, u_t, w1_t));
        let r_u_w2 = l(XLit::Role(r, u_t, w2_t));
        let eq_w1_w2 = l(XLit::Eq(w1_t, w2_t));
        let r_u_x = l(XLit::Role(r, u_t, RTerm::X));
        let r_u_fc = l(XLit::Role(r, u_t, fc));
        let eq_x_fc = l(XLit::Eq(RTerm::X, fc));
        let b_fc = l(XLit::Atom(b, fc));
        let r_x_w1 = l(XLit::Role(r, RTerm::X, w1_t));
        let r_x_w2 = l(XLit::Role(r, RTerm::X, w2_t));

        // 1. Pure-ground counting waits for Join discharge, then fires unblocked.
        {
            let mut ctx = Context::new(&ix, &run, p);
            ctx.seed(&[cond], &[m_u]);
            ctx.seed(&[], &[r_u_w1]);
            ctx.seed(&[], &[r_u_w2]);
            ctx.flush();
            assert!(
                ctx.live(&[cond], &[eq_w1_w2]).is_none() && ctx.live(&[], &[eq_w1_w2]).is_none(),
                "pure-ground at-most is cut while cond is in the body"
            );
            ctx.seed(&[], &[cond]);
            ctx.flush();
            assert!(
                ctx.live(&[], &[eq_w1_w2]).is_some(),
                "pure-ground at-most fires once Join discharges cond"
            );
        }

        // 2. Mixed ground/x counting is not cut and feeds local Eq on `x ≈ f_e(u)` (L7).
        {
            let mut ctx = Context::new(&ix, &run, p);
            ctx.seed(&[cond], &[m_u]);
            ctx.seed(&[], &[r_u_x]);
            ctx.seed(&[], &[r_u_fc]);
            ctx.seed(&[], &[b_fc]);
            ctx.flush();
            assert!(
                ctx.live(&[cond], &[eq_x_fc]).is_some(),
                "mixed at-most with x neighbour is not cut by gbody"
            );
            assert!(
                ctx.live(&[cond], &[Lit::x(b)]).is_some(),
                "local Eq on selected x ≈ f_e(u) derives cond -> B(x)"
            );
        }

        // 3. Selected holder at `x` meets two ground edges in both arrival orders.
        for holder_first in [false, true] {
            let mut ctx = Context::new(&ix, &run, p);
            if holder_first {
                ctx.seed(&[cond], &[Lit::x(m)]);
                ctx.flush();
                ctx.seed(&[], &[r_x_w1]);
                ctx.seed(&[], &[r_x_w2]);
                ctx.flush();
            } else {
                ctx.seed(&[], &[r_x_w1]);
                ctx.seed(&[], &[r_x_w2]);
                ctx.flush();
                ctx.seed(&[cond], &[Lit::x(m)]);
                ctx.flush();
            }
            assert!(
                ctx.live(&[cond], &[eq_w1_w2]).is_some(),
                "selected holder at x must derive cond -> w1 ≈ w2, holder_first={holder_first}"
            );
        }
    }

    /// Lemma L11 (loss of maximality in query context): after Join in query context `Q` yields
    /// empty-body `-> R(w) ∨ x ≈ u` where `R(w)` dominates `x ≈ u`, the empty-body clause sits
    /// uncut in the stage of facts; falsifying `R(w)` recovers empty-body `-> x ≈ u` with
    /// `x ≈ u` maximal (`sel = false`), on which reverse query Eq derives `B(x)`.
    #[test]
    fn query_join_loss_of_maximality_recovers_reverse_query_eq_when_residue_is_falsified() {
        let _observe = Observe::start(ARMS[0].1);
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [q, b, g, r_cls] = ["Q", "B", "G", "R"].map(|n| sig.class(n));
            let [u, v, w] = ["u", "v", "w"].map(|n| sig.ind(n));
            let rel = sig.role("rel");
            // Make R unsatisfiable so empty-body Hyper falsifies the dominating residue.
            sig.clause(vec![r_cls], vec![]);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t, w_t] = [c(u, &ix), c(v, &ix), c(w, &ix)];
            // Role atom > class atom > equality under `ground_total`.
            let g_lit = l(XLit::Role(rel, v_t, w_t));
            let r_lit = l(XLit::Atom(r_cls, w_t));
            let eq = l(XLit::Eq(RTerm::X, u_t));
            let b_u = l(XLit::Atom(b, u_t));

            let mut cq = Context::new(&ix, &run, q);
            cq.seed(&[], &[b_u]);
            cq.seed(&[], &[g_lit, r_lit]);
            cq.seed(&[g_lit], &[eq]);
            cq.flush();
            // Even though `r_lit` dominated `eq` in the Join product `-> r_lit ∨ eq`, uncut
            // empty-body Hyper falsifies `r_lit`, leaving `-> eq` (`sel = false`), which runs
            // reverse query Eq `u -> x` on `B(u)` to derive unit `B(x)`.
            assert!(
                cq.live(&[], &[eq]).is_some(),
                "falsifying dominating residue recovers empty-body x ≈ u"
            );
            assert!(
                cq.out.mine.contains(&Concl::Sub(b))
                    || cq.state.subs.contains(&b)
                    || cq.live(&[], &[Lit::x(b)]).is_some(),
                "reverse query Eq on recovered empty-body x ≈ u must derive B(x)"
            );
            let _ = g;
        });
    }

    /// Lemma L7 (fail-first for Neon P1 #2): `diagonal_literal` normalizes `r(x, x)` into
    /// `XLit::Atom(d, RTerm::X)` for `Node::SelfLoop(r)` and `dx.self_atoms`, which
    /// `Eqs::admits_parts` admits for `Eq(x ↦ u)` in any context. Under full selection,
    /// selected `G(v) → d(x)` with `→ x ≈ u` (and `→ d(x)` with `G(v) → x ≈ u`) must stay
    /// local and derive `G(v) → d(u)` in both arrival orders.
    #[test]
    fn selected_self_loop_and_self_atom_x_stay_local_in_eq() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, b, g, h, p] = ["A", "B", "G", "H", "P"].map(|n| sig.class(n));
        let [u, v] = ["u", "v"].map(|n| sig.ind(n));
        let r = sig.role("r");
        let s = sig.role("s");
        let e = sig.some_h(s, a);
        let self_loop = sig.self_loop(r);
        let qualified = sig.self_count(r, b);
        sig.at_most(h, 1, r, b);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let [u_t, v_t] = [c(u, &ix), c(v, &ix)];
        let cond = l(XLit::Atom(g, v_t));
        let eq_xu = l(XLit::Eq(RTerm::X, u_t));

        for (label, diag) in [("SelfLoop", self_loop), ("self_atoms", qualified)] {
            let diag_x = Lit::x(diag);
            let diag_u = l(XLit::Atom(diag, u_t));
            for (sel_diag, diag_first) in
                [(true, true), (true, false), (false, true), (false, false)]
            {
                let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                let parent = Context::new(&ix, &run, p);
                ctx.link(&parent, e);
                let (b1, b2) = if sel_diag {
                    (&[cond][..], &[][..])
                } else {
                    (&[][..], &[cond][..])
                };
                if diag_first {
                    ctx.seed(b1, &[diag_x]);
                    ctx.flush();
                    ctx.seed(b2, &[eq_xu]);
                    ctx.flush();
                } else {
                    ctx.seed(b2, &[eq_xu]);
                    ctx.flush();
                    ctx.seed(b1, &[diag_x]);
                    ctx.flush();
                }
                assert!(
                    ctx.live(&[cond], &[diag_u]).is_some(),
                    "{label}: Eq(x -> u) on diagonal Atom(d, X) must stay local under full selection \
                     (sel_diag={sel_diag}, diag_first={diag_first})"
                );
            }
        }
    }

    /// Lemma L7 / L9 (fail-first for Neon P1 #1a): `G(v) → A(u) ∨ (x ≉ hi)` has `A(u)` as
    /// its sole maximal literal under `Rooted::gt` while `pred_ready` refuses `x ≉ hi`.
    /// Because `A(u)` dominates a non-`pred_ready` local inequality, `gbody` must not
    /// deadlock `hyper_at` on `A(u)` when `A ⊑ ⊥`, exposing `x ≉ hi` for local `Eq`.
    #[test]
    fn dominated_ne_under_ground_atom_is_not_deadlocked_by_gbody() {
        let _observe = Observe::start(ARMS[0].1);
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [a, c_cls, g, p] = ["A", "C", "G", "P"].map(|n| sig.class(n));
            let [u, v, w1, w2] = ["u", "v", "w1", "w2"].map(|n| sig.ind(n));
            let r = sig.role("r");
            let e = sig.some_h(r, c_cls);
            sig.clause(vec![a], vec![]);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t, w1_t, w2_t] = [c(u, &ix), c(v, &ix), c(w1, &ix), c(w2, &ix)];
            let (hi, lo) = if w1_t > w2_t {
                (w1_t, w2_t)
            } else {
                (w2_t, w1_t)
            };
            let cond = l(XLit::Atom(g, v_t));
            let a_u = l(XLit::Atom(a, u_t));
            let ne_x_hi = l(XLit::Ne(RTerm::X, hi));
            let ne_x_lo = l(XLit::Ne(RTerm::X, lo));
            let eq_hi_lo = l(XLit::Eq(hi, lo));

            let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
            let parent = Context::new(&ix, &run, p);
            ctx.link(&parent, e);
            ctx.seed(&[cond], &[a_u, ne_x_hi]);
            ctx.seed(&[], &[eq_hi_lo]);
            ctx.flush();

            assert!(
                ctx.live(&[cond], &[ne_x_hi]).is_some(),
                "hyper_at on A(u) must falsify A(u) and expose dominated x != hi"
            );
            assert!(
                ctx.live(&[cond], &[ne_x_lo]).is_some(),
                "exposed x != hi must rewrite via hi = lo to cond -> x != lo"
            );
        });
    }

    /// Lemma L7 / L9 (fail-first for Neon P1 #1b): `G(v) → B(x) ∨ A(f_e(u))` has `A(f_e(u))`
    /// dominating `B(x)` under `Rooted::gt` while `pred_ready` refuses the clause. Under
    /// `gbody` and `sel`, `Eq(f_e(u) ↦ w)` must still fire on `A(f_e(u))` in both arrival
    /// orders to derive `G(v) → B(x) ∨ A(w)`, where `B(x)` becomes maximal and resolves via
    /// `B ⊑ ⊥` to the `pred_ready` clause `G(v) → A(w)`.
    #[test]
    fn dominated_x_atom_under_fc_atom_is_not_deadlocked_by_gbody_eq() {
        let _observe = Observe::start(ARMS[0].1);
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [a, b, c_cls, g, g2, p] = ["A", "B", "C", "G", "G2", "P"].map(|n| sig.class(n));
            let [u, v, v2, w] = ["u", "v", "v2", "w"].map(|n| sig.ind(n));
            let r = sig.role("r");
            let e = sig.some_h(r, c_cls);
            sig.clause(vec![b], vec![]);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [RTerm::C(u_id), v_t, v2_t, w_t] = [c(u, &ix), c(v, &ix), c(v2, &ix), c(w, &ix)]
            else {
                panic!("constants");
            };
            let fc = RTerm::Fc(e, u_id);
            let cond = l(XLit::Atom(g, v_t));
            let cond2 = l(XLit::Atom(g2, v2_t));
            let a_fc = l(XLit::Atom(a, fc));
            let a_w = l(XLit::Atom(a, w_t));
            let eq_fc_w = l(XLit::Eq(fc, w_t));

            for eq_cond in [false, true] {
                for clause_first in [true, false] {
                    let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                    let parent = Context::new(&ix, &run, p);
                    ctx.link(&parent, e);
                    let eb: &[Lit] = if eq_cond { &[cond2] } else { &[] };
                    let want_b: Vec<Lit> = if eq_cond {
                        vec![cond, cond2]
                    } else {
                        vec![cond]
                    };
                    if clause_first {
                        ctx.seed(&[cond], &[Lit::x(b), a_fc]);
                        ctx.flush();
                        ctx.seed(eb, &[eq_fc_w]);
                        ctx.flush();
                    } else {
                        ctx.seed(eb, &[eq_fc_w]);
                        ctx.flush();
                        ctx.seed(&[cond], &[Lit::x(b), a_fc]);
                        ctx.flush();
                    }
                    assert!(
                        ctx.live(&want_b, &[a_w]).is_some(),
                        "Eq(f_e(u) -> w) must unblock dominated B(x) and derive pred_ready A(w) \
                         (eq_cond={eq_cond}, clause_first={clause_first})"
                    );
                }
            }
        });
    }

    /// Lemma L7 / L9 (fail-first for Neon P1 #1c): `→ B(y) ∨ (x ≉ y)` fails `pred_ready`,
    /// so `over_y(B(y))` must not hide `x ≉ y` from `maximal_rooted` (which would leave
    /// `max = []` and deadlock the clause even uncut).
    #[test]
    fn over_y_atom_does_not_hide_ne_xy_from_maximal_rooted() {
        use crate::classify::dl_clause::Rooted;
        let mut sig = Sig::new();
        let b = sig.class("B");
        let _u = sig.ind("u");
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let run = DlRun::new(false, Default::default());
        let inv = |r| dx.inv(&ix, r);
        let l = |xl| lit(&ix, &run, xl);
        let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));
        let eq_xy = l(XLit::Eq(RTerm::X, RTerm::Y));
        for ground_total in [false, true] {
            let order = Rooted {
                ix: &ix,
                lits: &run.lits,
                inv: &inv,
                ground_total,
                total_named: false,
            };
            let mut max = Vec::new();
            clause(&[], &[Lit::y(b), ne_xy]).maximal_rooted(&order, &mut max);
            assert_eq!(
                max,
                vec![ne_xy],
                "over_y B(y) must not hide non-pred_ready x != y (ground_total={ground_total})"
            );
            // Contrast: B(y) still dominates pred_ready x = y so max stays empty.
            clause(&[], &[Lit::y(b), eq_xy]).maximal_rooted(&order, &mut max);
            assert!(
                max.is_empty(),
                "B(y) v (x = y) is pred_ready and must keep max empty"
            );
        }
    }

    /// Lemma L7 (direct `dl_eq` execution on `r(x, x)`, `y ≈ f_e(u)`, and `y ≉ hi`, plus
    /// `diagonal_literal`-normalized `r(y, y)`): under full selection, each non-`pred_ready`
    /// local form fires `dl_eq` in both arrival orders without being sent to a predecessor,
    /// while `r(y, y)` normalized by `diagonal_literal` to `Atom(Self_r, Y)` passes
    /// `pred_ready` and transports `y ↦ x` to `Atom(Self_r, X)` in the predecessor.
    #[test]
    fn selected_reflexive_roles_and_y_fc_eq_and_ne_stay_local_in_eq() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [a, g, p] = ["A", "G", "P"].map(|n| sig.class(n));
        let [u, v, w1, w2] = ["u", "v", "w1", "w2"].map(|n| sig.ind(n));
        let (r, _r_inv) = sig.role_with_inv("r");
        let (s, _s_inv) = sig.role_with_inv("s");
        let self_s = sig.self_loop(s);
        let e = sig.some_h(r, a);
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let [RTerm::C(u_id), v_t, w1_t, w2_t] = [c(u, &ix), c(v, &ix), c(w1, &ix), c(w2, &ix)]
        else {
            panic!("constants");
        };
        let (hi, lo) = if w1_t > w2_t {
            (w1_t, w2_t)
        } else {
            (w2_t, w1_t)
        };
        let fc = RTerm::Fc(e, u_id);
        let cond = l(XLit::Atom(g, v_t));
        let r_xx = l(XLit::Role(r, RTerm::X, RTerm::X));
        let eq_x_fc = l(XLit::Eq(RTerm::X, fc));
        let r_fc_x = l(XLit::Role(r, fc, RTerm::X));
        let eq_y_fc = l(XLit::Eq(RTerm::Y, fc));
        let eq_fc_lo = l(XLit::Eq(fc, lo));
        let eq_y_lo = l(XLit::Eq(RTerm::Y, lo));
        let ne_y_hi = l(XLit::Ne(RTerm::Y, hi));
        let ne_y_lo = l(XLit::Ne(RTerm::Y, lo));
        let eq_hi_lo = l(XLit::Eq(hi, lo));

        let cases: [(&str, Lit, Lit, Lit); 3] = [
            ("r(x,x) with x = f_e(u)", r_xx, eq_x_fc, r_fc_x),
            ("y = f_e(u) with f_e(u) = lo", eq_y_fc, eq_fc_lo, eq_y_lo),
            ("y != hi with hi = lo", ne_y_hi, eq_hi_lo, ne_y_lo),
        ];
        for (label, target, eq_lit, want) in cases {
            for target_first in [true, false] {
                let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                let parent = Context::new(&ix, &run, p);
                ctx.link(&parent, e);
                if target_first {
                    ctx.seed(&[cond], &[target]);
                    ctx.flush();
                    ctx.seed(&[], &[eq_lit]);
                    ctx.flush();
                } else {
                    ctx.seed(&[], &[eq_lit]);
                    ctx.flush();
                    ctx.seed(&[cond], &[target]);
                    ctx.flush();
                }
                assert!(
                    ctx.live(&[cond], &[want]).is_some(),
                    "{label}: must rewrite under full selection (target_first={target_first})"
                );
            }
        }

        // `r(y, y)` without a registered SelfLoop is `over_y` (`maximal_rooted` skips it)
        // while `local_in` still marks it local; with a SelfLoop on `s`, `diagonal_literal`
        // normalizes `s(y, y)` to `Atom(self_s, Y)`, which passes `pred_ready` and
        // transports to `Atom(self_s, X)` in the predecessor.
        assert!(dl_rules::local_in(
            &ix,
            dx,
            XLit::Role(r, RTerm::Y, RTerm::Y)
        ));
        assert_eq!(
            dl_rules::diagonal_literal(&ix, XLit::Role(s, RTerm::Y, RTerm::Y)),
            XLit::Atom(self_s, RTerm::Y)
        );
        let mut ctx = Context::new(&ix, &run, a);
        let mut parent = Context::new(&ix, &run, p);
        parent.state.subs.insert(e);
        ctx.link(&parent, e);
        ctx.seed(&[cond], &[Lit::y(self_s)]);
        ctx.flush();
        assert!(parent.take_pred(&ctx) >= 1);
        parent.flush();
        assert!(
            parent.live(&[cond], &[Lit::x(self_s)]).is_some(),
            "diagonalized s(y, y) = Atom(self_s, Y) must transport by Pred to Atom(self_s, X)"
        );
    }

    /// Lemma L8 (head-changing two-hop Pred + shared successor isolation):
    /// 1. On `Q -> H1 -> W`, `W`'s `G(v) -> x ≈ u` passes `pred_ready`, maps to
    ///    `G(v) -> f_{e2}(x) ≈ u` in `H1` (which fails `pred_ready` and cannot hop directly),
    ///    fires local forward Eq `f_{e2}(x) ↦ u` against `-> B(f_{e2}(x))` to produce
    ///    `G(v) -> B(u)`, and transports `G(v) -> B(u)` to `Q` where Join discharges `G(v)`.
    /// 2. On a shared successor `W` reached by `Q1` (marker `G1(v1)`) and `Q2` (marker
    ///    `G2(v2)`), `W` retains both markers in bodies and neither predecessor discharges the
    ///    other's conditional conclusion.
    #[test]
    fn chained_and_shared_successors_handle_head_changing_pred_and_isolated_markers() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [q, q2, h1, w_cls, b, b2, g1, g2] =
            ["Q", "Q2", "H1", "W", "B", "B2", "G1", "G2"].map(|n| sig.class(n));
        let [u, v1, v2] = ["u", "v1", "v2"].map(|n| sig.ind(n));
        let [p1, p2] = ["p1", "p2"].map(|n| sig.role(n));
        let e1 = sig.some_h(p1, h1);
        let e2 = sig.some_h(p2, w_cls);
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let [u_t, v1_t, v2_t] = [c(u, &ix), c(v1, &ix), c(v2, &ix)];
        let g1_v1 = l(XLit::Atom(g1, v1_t));
        let g2_v2 = l(XLit::Atom(g2, v2_t));
        let eq_x_u = l(XLit::Eq(RTerm::X, u_t));
        let eq_fx_u = l(XLit::Eq(RTerm::Fx(e2), u_t));
        let w_u = l(XLit::Atom(w_cls, u_t));
        let b_u = l(XLit::Atom(b, u_t));
        let b2_u = l(XLit::Atom(b2, u_t));

        // 1. Two-hop head-changing Pred `Q -> H1 -> W`: `G1(v1) -> x ≈ u` becomes
        //    non-`pred_ready` `G1(v1) -> f_{e2}(x) ≈ u` in `H1`, then local Eq rewrites
        //    e2's core atom `W(f_{e2}(x))` to constants-only `G1(v1) -> W(u)`.
        {
            let mut cq = Context::new(&ix, &run, q);
            let mut ch1 = Context::new(&ix, &run, h1);
            let mut cw = Context::new(&ix, &run, w_cls);
            cq.state.subs.insert(e1);
            ch1.state.subs.insert(e2);
            ch1.link(&cq, e1);
            cw.link(&ch1, e2);

            cq.seed(&[], &[g1_v1]);
            cq.flush();
            let xid1 = cq
                .out
                .sent
                .iter()
                .find_map(|&(to, msg)| match msg {
                    Concl::HypL(id) if to == ch1.me => Some(id),
                    _ => None,
                })
                .expect("Q sends G1(v1) to H1");
            assert!(dl_root::hyp_l(&mut ch1.state, xid1, &mut ch1.out));
            ch1.flush();

            let xid2 = ch1
                .out
                .sent
                .iter()
                .find_map(|&(to, msg)| match msg {
                    Concl::HypL(id) if to == cw.me => Some(id),
                    _ => None,
                })
                .expect("H1 relays G1(v1) to W");
            assert!(dl_root::hyp_l(&mut cw.state, xid2, &mut cw.out));
            cw.seed(&[g1_v1], &[eq_x_u]);
            cw.flush();

            assert!(ch1.take_pred(&cw) >= 1);
            ch1.flush();
            assert!(
                ch1.live(&[g1_v1], &[eq_fx_u]).is_some(),
                "Pred transforms x = u into f_e2(x) = u in H1"
            );
            assert!(
                !dl_rules::pred_ready(&ix, dx, &run.lits, &clause(&[g1_v1], &[eq_fx_u])),
                "f_e2(x) = u fails pred_ready so it cannot take a second Pred hop directly"
            );
            assert!(
                ch1.live(&[g1_v1], &[w_u]).is_some(),
                "local Eq on f_e2(x) = u rewrites W(f_e2(x)) to pred_ready W(u)"
            );
            assert!(cq.take_pred(&ch1) >= 1);
            cq.flush();
            assert!(
                cq.live(&[], &[w_u]).is_some(),
                "constants-only G1(v1) -> W(u) transports to Q and discharges to -> W(u)"
            );
        }

        // 2. Shared successor `W` reached from `Q1` and `Q2` with distinct markers.
        {
            let mut cq1 = Context::new(&ix, &run, q);
            let mut cq2 = Context::new(&ix, &run, q2);
            let mut cw = Context::new(&ix, &run, w_cls);
            cq1.state.subs.insert(e2);
            cq2.state.subs.insert(e2);
            cw.link(&cq1, e2);
            cw.link(&cq2, e2);

            cq1.seed(&[], &[g1_v1]);
            cq1.flush();
            cq2.seed(&[], &[g2_v2]);
            cq2.flush();
            let xid1 = cq1
                .out
                .sent
                .iter()
                .find_map(|&(to, msg)| match msg {
                    Concl::HypL(id) if to == cw.me => Some(id),
                    _ => None,
                })
                .expect("Q1 sends G1(v1) to shared W");
            let xid2 = cq2
                .out
                .sent
                .iter()
                .find_map(|&(to, msg)| match msg {
                    Concl::HypL(id) if to == cw.me => Some(id),
                    _ => None,
                })
                .expect("Q2 sends G2(v2) to shared W");
            assert!(dl_root::hyp_l(&mut cw.state, xid1, &mut cw.out));
            assert!(dl_root::hyp_l(&mut cw.state, xid2, &mut cw.out));
            cw.seed(&[g1_v1], &[b_u]);
            cw.seed(&[g2_v2], &[b2_u]);
            cw.flush();

            assert!(cq1.take_pred(&cw) >= 1);
            cq1.flush();
            assert!(cq2.take_pred(&cw) >= 1);
            cq2.flush();
            assert!(
                cq1.live(&[], &[b_u]).is_some(),
                "Q1 discharges its own G1(v1)"
            );
            assert!(
                cq1.live(&[], &[b2_u]).is_none(),
                "Q1 must not discharge Q2's assumption G2(v2)"
            );
            assert!(
                cq2.live(&[], &[b2_u]).is_some(),
                "Q2 discharges its own G2(v2)"
            );
            assert!(
                cq2.live(&[], &[b_u]).is_none(),
                "Q2 must not discharge Q1's assumption G1(v1)"
            );
        }
    }

    /// Lemma L9 (Origin A rule-level replacement recovery): an outside holder `H` unfolds
    /// empty-body `-> (∃r.A)(u)` and receives stuck `G(v) -> f_{e2}(u) ≈ w` from `W = hyp[e2]`,
    /// which fails `pred_ready` and cannot hop to `Q`. Meanwhile `H` transports the plain
    /// ancestor `-> (∃r.A)(u)` to `Q` by ordinary Pred; `Q` unfolds `f_{e2}(u)` directly with
    /// an empty body, opens `W`, receives `G(v) -> f_{e2}(u) ≈ w`, and discharges `G(v)` by
    /// Join to empty-body `-> f_{e2}(u) ≈ w`, where Eq derives `-> B(w)`.
    #[test]
    fn origin_a_outside_fc_clause_recovers_in_query_via_plain_existential_ancestor() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [q, h_cls, a, b, g] = ["Q", "H", "A", "B", "G"].map(|n| sig.class(n));
        let [u, v, w] = ["u", "v", "w"].map(|n| sig.ind(n));
        let [p1, r] = ["p1", "r"].map(|n| sig.role(n));
        let e1 = sig.some_h(p1, h_cls);
        let e2 = sig.some_h(r, a);
        let (ix, _) = probe_ix(sig);
        let dx = dix(&ix);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let [RTerm::C(u_id), v_t, w_t] = [c(u, &ix), c(v, &ix), c(w, &ix)] else {
            panic!("constants");
        };
        let u_t = RTerm::C(u_id);
        let fc = RTerm::Fc(e2, u_id);
        let g_v = l(XLit::Atom(g, v_t));
        let ex_u = l(XLit::Atom(e2, u_t));
        let eq_x_w = l(XLit::Eq(RTerm::X, w_t));
        let eq_fc_w = l(XLit::Eq(fc, w_t));
        let b_fc = l(XLit::Atom(b, fc));
        let b_w = l(XLit::Atom(b, w_t));

        let mut cq = Context::new(&ix, &run, q);
        let mut ch = Context::new(&ix, &run, h_cls);
        let mut cw = Context::new(&ix, &run, dx.hyp[&e2]);
        cq.state.subs.insert(e1);
        ch.link(&cq, e1);

        // H holds empty-body `-> (∃r.A)(u)` and unfolds `f_{e2}(u)` locally; Q holds `-> G(v)`
        // and `-> B(f_{e2}(u))`.
        cq.seed(&[], &[g_v]);
        cq.seed(&[], &[b_fc]);
        cq.flush();
        ch.seed(&[], &[ex_u]);
        ch.flush();

        // H's constant Hyper registered H on W = hyp[e2], and H sent plain `-> (∃r.A)(u)` to Q.
        for &(to, msg) in &ch.out.sent {
            if to == cw.me
                && let Concl::DEdge(from, e) = msg
            {
                assert!(dl_rules::dedge(
                    &ix,
                    cw.me,
                    &mut cw.state,
                    from,
                    e,
                    &mut cw.out
                ));
            }
        }
        assert!(
            cq.take_pred(&ch) >= 1,
            "H transports plain -> (∃r.A)(u) to Q"
        );
        cq.flush();
        assert!(
            cq.live(&[], &[ex_u]).is_some(),
            "Q receives empty-body -> (∃r.A)(u) and unfolds f_e2(u) itself"
        );
        for &(to, msg) in &cq.out.sent {
            if to == cw.me
                && let Concl::DEdge(from, e) = msg
            {
                assert!(dl_rules::dedge(
                    &ix,
                    cw.me,
                    &mut cw.state,
                    from,
                    e,
                    &mut cw.out
                ));
            }
        }

        // W derives `G(v) -> x ≈ w` and sends it to both H and Q.
        cw.seed(&[g_v], &[eq_x_w]);
        cw.flush();
        assert!(ch.take_pred(&cw) >= 1);
        ch.flush();
        assert!(
            ch.live(&[g_v], &[eq_fc_w]).is_some(),
            "H receives stuck G(v) -> f_e2(u) = w"
        );
        assert!(
            !dl_rules::pred_ready(&ix, dx, &run.lits, &clause(&[g_v], &[eq_fc_w])),
            "stuck G(v) -> f_e2(u) = w fails pred_ready in H"
        );

        assert!(cq.take_pred(&cw) >= 1);
        cq.flush();
        assert!(
            cq.live(&[], &[eq_fc_w]).is_some(),
            "Q discharges G(v) by Join to empty-body -> f_e2(u) = w"
        );
        assert!(
            cq.live(&[], &[b_w]).is_some(),
            "Q fires unblocked empty-body Eq on -> f_e2(u) = w to derive -> B(w)"
        );
    }

    /// Lemma L9 (productive `R_{I_0}` rewrite markers vs non-productive `b ≈ c`, plus
    /// `register_body` + `rpred_c` delivery of `v_r`-only empty-body producers):
    /// 1. With `b > c > a`, `-> b ≈ a` and `-> c ≈ a` send productive markers to `H`, which
    ///    rewrites local `r(x, b)` and `x ≉ c` down to normal form `a` without needing a
    ///    `b ≈ c` producer. Rebasing the body of `(b ≈ c) -> D(a)` lets Q discharge it
    ///    using the same two units.
    /// 2. When `-> G(v)` lives only in `v_r`, processing `G(v) -> B(u)` in `Q` calls
    ///    `register_body`, `v_r` delivers `-> G(v)` via `rpred_c`, and Join discharges `G(v)`.
    #[test]
    fn transitive_equality_uses_productive_rewrite_markers_and_root_delivery() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [q, h_cls, d, g, b_cls] = ["Q", "H", "D", "G", "B"].map(|n| sig.class(n));
        let [i0, i1, i2, v] = ["a", "b", "c", "v"].map(|n| sig.ind(n));
        let (r, _r_inv) = sig.role_with_inv("r");
        let e = sig.some_h(r, h_cls);
        let (ix, root) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let mut cs = [c(i0, &ix), c(i1, &ix), c(i2, &ix)];
        cs.sort();
        let [a_t, c_t, b_t] = cs; // b_t > c_t > a_t
        let v_t = c(v, &ix);
        let eq_ba = l(XLit::Eq(b_t, a_t));
        let eq_ca = l(XLit::Eq(c_t, a_t));
        let eq_bc = l(XLit::Eq(b_t, c_t));
        let r_xb = l(XLit::Role(r, RTerm::X, b_t));
        let r_xa = l(XLit::Role(r, RTerm::X, a_t));
        let ne_xc = l(XLit::Ne(RTerm::X, c_t));
        let ne_xa = l(XLit::Ne(RTerm::X, a_t));
        let d_a = l(XLit::Atom(d, a_t));
        let g_v = l(XLit::Atom(g, v_t));
        let b_a = l(XLit::Atom(b_cls, a_t));

        // 1. Productive `R_{I_0}` markers rewrite local literals in H down to `a_t`, while
        //    non-productive `(b ≈ c) -> D(a)` in Q is not discharged by Join alone.
        {
            let mut cq = Context::new(&ix, &run, q);
            let mut ch = Context::new(&ix, &run, h_cls);
            cq.state.subs.insert(e);
            ch.link(&cq, e);

            cq.seed(&[], &[eq_ba]);
            cq.seed(&[], &[eq_ca]);
            cq.flush();
            let mut delivered = 0usize;
            for &(to, msg) in &cq.out.sent {
                if to == ch.me
                    && let Concl::HypL(xid) = msg
                {
                    assert!(dl_root::hyp_l(&mut ch.state, xid, &mut ch.out));
                    delivered += 1;
                }
            }
            assert_eq!(delivered, 2, "Q sends both productive rewrite markers to H");
            ch.seed(&[], &[r_xb]);
            ch.seed(&[], &[ne_xc]);
            ch.flush();
            assert!(
                ch.live(&[eq_ba], &[r_xa]).is_some(),
                "productive marker b = a rewrites local r(x, b) to r(x, a)"
            );
            assert!(
                ch.live(&[eq_ca], &[ne_xa]).is_some(),
                "productive marker c = a rewrites local x != c to x != a"
            );

            // The exact spelling b ≈ c has no producer. Join uses the rebased guards.
            cq.seed(&[eq_bc], &[d_a]);
            cq.flush();
            assert!(!dl(&cq.state).unwrap().store.by_xl.contains_key(&eq_bc));
            assert!(cq.live(&[], &[d_a]).is_some());
        }

        // 2. `register_body` + `rpred_c` delivery of a `v_r`-only empty-body producer into Q.
        {
            let mut cr = Context::new(&ix, &run, root);
            let mut cq = Context::new(&ix, &run, q);
            cr.seed(&[], &[g_v]);
            cr.flush();

            cq.seed(&[g_v], &[b_a]);
            cq.flush();
            let mut reg_count = 0usize;
            for &(to, msg) in &cq.out.sent {
                if to == root
                    && let Concl::REdge(from, u_id) = msg
                {
                    assert_eq!(from, cq.me);
                    assert!(dl_root::redge(&mut cr.state, from, u_id, &mut cr.out));
                    reg_count += 1;
                }
            }
            assert!(
                reg_count >= 1,
                "register_body must register Q for v with root"
            );
            let mut rpred_count = 0usize;
            for &(to, msg) in &cr.out.sent {
                if to == cq.me
                    && let Concl::RPred(cid) = msg
                {
                    assert!(dl_root::rpred_c(&ix, &mut cq.state, cid, &mut cq.out));
                    rpred_count += 1;
                }
            }
            assert!(rpred_count >= 1, "root must deliver -> G(v) via rpred_c");
            cq.flush();
            assert!(
                cq.live(&[], &[b_a]).is_some(),
                "Q discharges G(v) -> B(a) via Join once rpred_c delivers -> G(v)"
            );
        }
    }

    /// Lemma L10 (Sol P1 #4): when disjunctive Join produces empty-body `-> M(u) ∨ S(a, b)`
    /// where `S(a, b) > M(u)` hides `M(u)` from `Maximum::apply`, `M(u)` is inactive on that
    /// clause alone, yet `I_0 ⊨ (-> M(u) ∨ S(a, b))` with `I_0 ⊭ S(a, b)` guarantees an active
    /// empty-body producer `-> M(u)` (or falsification of `S(a, b)`), restoring `Maximum::apply`.
    #[test]
    fn counting_disjunctive_join_domination_recovers_via_active_empty_body_producer() {
        let _observe = Observe::start(ARMS[0].1);
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [q, m] = ["Q", "M"].map(|n| sig.class(n));
            let [u, v, w, w1, w2] = ["u", "v", "w", "w1", "w2"].map(|n| sig.ind(n));
            let [r, s_lo, g_hi] = ["r", "s_lo", "g_hi"].map(|n| sig.role(n));
            sig.at_most(m, 1, r, crate::classify::index::TOP);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t, w_t, w1_t, w2_t] =
                [c(u, &ix), c(v, &ix), c(w, &ix), c(w1, &ix), c(w2, &ix)];
            // Role IDs satisfy `g_hi > s_lo`, and under `ground_total` every role atom > class atom.
            let g_lit = l(XLit::Role(g_hi, v_t, w_t));
            let s_lit = l(XLit::Role(s_lo, v_t, w_t));
            let m_u = l(XLit::Atom(m, u_t));
            let r_u_w1 = l(XLit::Role(r, u_t, w1_t));
            let r_u_w2 = l(XLit::Role(r, u_t, w2_t));
            let eq_w1_w2 = l(XLit::Eq(w1_t, w2_t));

            let mut cq = Context::new(&ix, &run, q);
            cq.seed(&[g_lit], &[m_u]);
            cq.seed(&[], &[g_lit, s_lit]);
            cq.seed(&[], &[r_u_w1]);
            cq.seed(&[], &[r_u_w2]);
            cq.flush();
            assert!(
                cq.live(&[], &[m_u, s_lit]).is_some(),
                "Join produces empty-body -> M(u) v S(v, w)"
            );
            assert!(
                cq.live(&[], &[eq_w1_w2]).is_none(),
                "dominating role residue S(v, w) hides M(u) from Maximum::apply"
            );
            // Supply the active maximal empty-body producer `-> M(u)` mandated by `I_0`.
            cq.seed(&[], &[m_u]);
            cq.flush();
            assert!(
                cq.live(&[], &[eq_w1_w2]).is_some(),
                "active empty-body producer -> M(u) fires Maximum::apply and derives -> w1 = w2"
            );
        });
    }

    /// Lemma L12 (Sol P1 #5b & P2): two-role split of a reused named-class context `N`.
    /// 1. As an ordinary successor of `P` (under `Q`), `N` transports `G(v) -> x ≈ u` to `P`
    ///    as local `G(v) -> f_e(x) ≈ u`; forward Eq against `-> N(f_e(x))` derives
    ///    `G(v) -> N(u)` (where `hyper_at` for `N ⊑ Goal` is cut in `P` by `gbody`), and
    ///    constants-only `G(v) -> N(u)` transports `P -> Q` where Join discharges `G(v)` so
    ///    constant Hyper derives `-> Goal(u)`.
    /// 2. As top-level query context `Q = N`, Join discharges `G(v)` on `G(v) -> x ≈ u` and
    ///    reverse query Eq `u ↦ x` rewrites `-> B(u)` to `B(x)`.
    #[test]
    fn reused_named_context_recovers_via_forward_eq_and_pred_transport_and_top_level_join() {
        let _observe = Observe::start(ARMS[0].1);
        let mut sig = Sig::new();
        let [q, p, n_cls, b, goal, g] = ["Q", "P", "N", "B", "Goal", "G"].map(|n| sig.class(n));
        let [u, v] = ["u", "v"].map(|n| sig.ind(n));
        let [r1, r2] = ["r1", "r2"].map(|n| sig.role(n));
        let e1 = sig.some_h(r1, p);
        let e2 = sig.some_h(r2, n_cls);
        sig.clause(vec![n_cls], vec![goal]);
        let (ix, _) = probe_ix(sig);
        let run = DlRun::new(false, Default::default());
        let l = |xl| lit(&ix, &run, xl);
        let [u_t, v_t] = [c(u, &ix), c(v, &ix)];
        let g_v = l(XLit::Atom(g, v_t));
        let eq_x_u = l(XLit::Eq(RTerm::X, u_t));
        let n_u = l(XLit::Atom(n_cls, u_t));
        let goal_u = l(XLit::Atom(goal, u_t));
        let b_u = l(XLit::Atom(b, u_t));

        // 1. N reused as ordinary successor of P under Q: `G(v) -> N(u)` is cut in P by gbody,
        //    transports to Q, discharges via Join, and constant Hyper derives `-> Goal(u)`.
        {
            let mut cq = Context::new(&ix, &run, q);
            let mut cp = Context::new(&ix, &run, p);
            let mut cn = Context::new(&ix, &run, n_cls);
            cq.state.subs.insert(e1);
            cp.state.subs.insert(e2);
            cp.link(&cq, e1);
            cn.link(&cp, e2);

            cq.seed(&[], &[g_v]);
            cq.flush();
            cn.seed(&[g_v], &[eq_x_u]);
            cn.flush();

            assert!(cp.take_pred(&cn) >= 1);
            cp.flush();
            assert!(
                cp.live(&[g_v], &[n_u]).is_some(),
                "forward Eq in P derives G(v) -> N(u)"
            );
            assert!(
                cp.live(&[g_v], &[goal_u]).is_none(),
                "gbody cuts constant Hyper for N ⊑ Goal on G(v) -> N(u) inside P"
            );
            assert!(cq.take_pred(&cp) >= 1);
            cq.flush();
            assert!(
                cq.live(&[], &[n_u]).is_some(),
                "G(v) -> N(u) transports to Q and Join discharges G(v)"
            );
            assert!(
                cq.live(&[], &[goal_u]).is_some(),
                "constant Hyper in Q derives -> Goal(u) from empty-body -> N(u)"
            );
        }

        // 2. N as top-level query context: Join clears sel and reverse query Eq derives B(x).
        {
            let mut cn = Context::new(&ix, &run, n_cls);
            cn.seed(&[], &[g_v]);
            cn.seed(&[], &[b_u]);
            cn.seed(&[g_v], &[eq_x_u]);
            cn.flush();
            assert!(
                cn.out.mine.contains(&Concl::Sub(b))
                    || cn.state.subs.contains(&b)
                    || cn.live(&[], &[Lit::x(b)]).is_some(),
                "top-level query N discharges G(v) and runs reverse query Eq to derive B(x)"
            );
        }
    }

    /// Lemma L7 (fail-first for Sol P1 #2 and Neon P1 #1): a constant-successor atom
    /// `A(f_{e2}(u))` dominates `f_{e1}(x)` atoms (`F`), `r(x, f_{e1}(x))` (`RL`), and
    /// `r(u', f_{e1}(x))` (`XL`) under `Rooted::succ_key` whenever `e2 > e1` or
    /// `e2 == e1 && u > 0`. `has_dominated_local_head` must bypass `gbody`/`sel` in `dl_eq`
    /// in both arrival orders (matching the uncut control) so `f_{e2}(u) ≈ w` rewrites
    /// `A(f_{e2}(u))` to `A(w)` and exposes the local successor literal.
    #[test]
    fn dominated_fx_atom_and_roles_under_fc_atom_are_not_deadlocked_by_gbody_eq() {
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [a, b, c1, c2, g, g2, p] =
                ["A", "B", "C1", "C2", "G", "G2", "P"].map(|n| sig.class(n));
            let [u0, u1, v, v2, w, u_other] =
                ["u0", "u1", "v", "v2", "w", "u_other"].map(|n| sig.ind(n));
            let (r, _r_inv) = sig.role_with_inv("r");
            let (s, _s_inv) = sig.role_with_inv("s");
            let e1 = sig.some_h(r, c1);
            let e2 = sig.some_h(s, c2);
            assert!(e2 > e1, "e2 must sort above e1 in succ_key");
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [RTerm::C(u0_id), RTerm::C(u1_id), v_t, v2_t, w_t, u_other_t] = [
                c(u0, &ix),
                c(u1, &ix),
                c(v, &ix),
                c(v2, &ix),
                c(w, &ix),
                c(u_other, &ix),
            ] else {
                panic!("constants");
            };
            let u_hi = u0_id.max(u1_id);
            assert!(
                u_hi > 0,
                "u_hi must be > 0 for equal-functor succ_key check"
            );

            let cond = l(XLit::Atom(g, v_t));
            let cond2 = l(XLit::Atom(g2, v2_t));
            let fc2 = RTerm::Fc(e2, u0_id);
            let fc1_hi = RTerm::Fc(e1, u_hi);
            let a_fc2 = l(XLit::Atom(a, fc2));
            let a_fc1_hi = l(XLit::Atom(a, fc1_hi));
            let a_w = l(XLit::Atom(a, w_t));
            let eq_fc2_w = l(XLit::Eq(fc2, w_t));
            let eq_fc1_hi_w = l(XLit::Eq(fc1_hi, w_t));

            let fx_atom = Lit::f(e1, b);
            let fx_rl = Lit::rl(e1, r);
            let fx_xl = l(XLit::Role(r, u_other_t, RTerm::Fx(e1)));

            let cases: [(&str, Lit, Lit, Lit); 4] = [
                ("F with e2 > e1", a_fc2, eq_fc2_w, fx_atom),
                ("F with e2 == e1 and u > 0", a_fc1_hi, eq_fc1_hi_w, fx_atom),
                ("RL with e2 > e1", a_fc2, eq_fc2_w, fx_rl),
                ("XL role over Fx with e2 > e1", a_fc2, eq_fc2_w, fx_xl),
            ];

            for arm_idx in [0usize, 2usize] {
                let _observe = Observe::start(ARMS[arm_idx].1);
                for (label, dom_lit, eq_lit, local_lit) in cases {
                    for eq_cond in [false, true] {
                        for clause_first in [true, false] {
                            let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e2]);
                            let parent = Context::new(&ix, &run, p);
                            ctx.link(&parent, e2);
                            let eb: &[Lit] = if eq_cond { &[cond2] } else { &[] };
                            let want_b: Vec<Lit> = if eq_cond {
                                vec![cond, cond2]
                            } else {
                                vec![cond]
                            };
                            if clause_first {
                                ctx.seed(&[cond], &[dom_lit, local_lit]);
                                ctx.flush();
                                ctx.seed(eb, &[eq_lit]);
                                ctx.flush();
                            } else {
                                ctx.seed(eb, &[eq_lit]);
                                ctx.flush();
                                ctx.seed(&[cond], &[dom_lit, local_lit]);
                                ctx.flush();
                            }
                            assert!(
                                ctx.live(&want_b, &[a_w, local_lit]).is_some(),
                                "{label}: Eq(f_e(u) -> w) must unblock dominated local successor \
                                 literal (arm={}, eq_cond={eq_cond}, clause_first={clause_first})",
                                ARMS[arm_idx].0
                            );
                        }
                    }
                }
            }
        });
    }

    /// Lemma L7 (fail-first for Neon P1 #2a): in `hyper_at` / `for_each_partner_at`,
    /// `G(v) → A(u) ∨ (x ≉ hi)` under `A ⊓ B ⊑ ⊥` (both `ix.disjoint_of` and `dx.by_body`)
    /// must fire with empty-body `→ B(u)` and with ground marker `B(u) → B(u)` in both
    /// arrival orders, matching the uncut control.
    #[test]
    fn dominated_local_head_in_multi_body_hyper_at_works_in_both_arrival_orders() {
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [a1, b1, a2, b2, c_cls, g, p] =
                ["A1", "B1", "A2", "B2", "C", "G", "P"].map(|n| sig.class(n));
            let [u, v, w1, w2] = ["u", "v", "w1", "w2"].map(|n| sig.ind(n));
            let r = sig.role("r");
            let e = sig.some_h(r, c_cls);
            // Path 1: `ix.disjoint_of` -> `push_partners_admitted` -> `for_each_partner_at`
            sig.disjoint_classes(vec![a1, b1]);
            // Path 2: `dx.by_body` -> `for_each_partner_at`
            sig.clause(vec![a2, b2], vec![]);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t, w1_t, w2_t] = [c(u, &ix), c(v, &ix), c(w1, &ix), c(w2, &ix)];
            let hi = if w1_t > w2_t { w1_t } else { w2_t };
            let cond = l(XLit::Atom(g, v_t));
            let ne_x_hi = l(XLit::Ne(RTerm::X, hi));
            let pairs = [
                (
                    "disjoint_of",
                    l(XLit::Atom(a1, u_t)),
                    l(XLit::Atom(b1, u_t)),
                ),
                ("by_body", l(XLit::Atom(a2, u_t)), l(XLit::Atom(b2, u_t))),
            ];

            for arm_idx in [0usize, 2usize] {
                let _observe = Observe::start(ARMS[arm_idx].1);
                for (path, a_u, b_u) in pairs {
                    for marker_partner in [false, true] {
                        for dom_first in [true, false] {
                            let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                            let parent = Context::new(&ix, &run, p);
                            ctx.link(&parent, e);
                            let pb: &[Lit] = if marker_partner { &[b_u] } else { &[] };
                            let want_b: Vec<Lit> = if marker_partner {
                                vec![cond, b_u]
                            } else {
                                vec![cond]
                            };
                            if dom_first {
                                ctx.seed(&[cond], &[a_u, ne_x_hi]);
                                ctx.flush();
                                ctx.seed(pb, &[b_u]);
                                ctx.flush();
                            } else {
                                ctx.seed(pb, &[b_u]);
                                ctx.flush();
                                ctx.seed(&[cond], &[a_u, ne_x_hi]);
                                ctx.flush();
                            }
                            assert!(
                                ctx.live(&want_b, &[ne_x_hi]).is_some(),
                                "{path}: multi-body hyper_at must resolve dominated A(u) v (x != hi) \
                                 (arm={}, marker_partner={marker_partner}, dom_first={dom_first})",
                                ARMS[arm_idx].0
                            );
                        }
                    }
                }
            }
        });
    }

    /// Lemma L7 (fail-first for Sol P1 #1 and Neon P1 #2b): `on_role` must not return early
    /// on `ground && gbody && !prem_dom` before checking stored partners with
    /// `has_dominated_local_head`, so both arrival orders match the uncut control for
    /// disjoint roles (`r`, `s`) and for universal holders (`∀s.⊥`) against `hyper_roles`.
    #[test]
    fn dominated_local_head_in_on_role_and_hyper_roles_works_in_both_arrival_orders() {
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [c_cls, g, h_cls, p] = ["C", "G", "H", "P"].map(|n| sig.class(n));
            let [u, v, w, z, w1, w2] = ["u", "v", "w", "z", "w1", "w2"].map(|n| sig.ind(n));
            let (r, _r_inv) = sig.role_with_inv("r");
            let (s, _s_inv) = sig.role_with_inv("s");
            let e = sig.some_h(r, c_cls);
            sig.disjoint_roles(r, s);
            let all_s_bot = sig.all(s, crate::classify::index::BOTTOM);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t, w_t, z_t, w1_t, w2_t] = [
                c(u, &ix),
                c(v, &ix),
                c(w, &ix),
                c(z, &ix),
                c(w1, &ix),
                c(w2, &ix),
            ];
            let hi = if w1_t > w2_t { w1_t } else { w2_t };
            let g_v = l(XLit::Atom(g, v_t));
            let h_z = l(XLit::Atom(h_cls, z_t));
            let r_uw = l(XLit::Role(r, u_t, w_t));
            let s_uw = l(XLit::Role(s, u_t, w_t));
            let all_u = l(XLit::Atom(all_s_bot, u_t));
            let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));
            let ne_x_hi = l(XLit::Ne(RTerm::X, hi));

            for arm_idx in [0usize, 2usize] {
                let _observe = Observe::start(ARMS[arm_idx].1);
                // 1. Disjoint roles `r` and `s`: `G(v) -> r(u, w) v (x != y)` and `H(z) -> s(u, w)`.
                for dom_first in [true, false] {
                    let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                    let parent = Context::new(&ix, &run, p);
                    ctx.link(&parent, e);
                    if dom_first {
                        ctx.seed(&[g_v], &[r_uw, ne_xy]);
                        ctx.flush();
                        ctx.seed(&[h_z], &[s_uw]);
                        ctx.flush();
                    } else {
                        ctx.seed(&[h_z], &[s_uw]);
                        ctx.flush();
                        ctx.seed(&[g_v], &[r_uw, ne_xy]);
                        ctx.flush();
                    }
                    assert!(
                        ctx.live(&[g_v, h_z], &[ne_xy]).is_some(),
                        "disjoint roles must expose dominated x != y in both arrival orders \
                         (arm={}, dom_first={dom_first})",
                        ARMS[arm_idx].0
                    );
                }

                // 2. Universal holder `∀s.⊥` + ground role marker `s(u, w) -> s(u, w)`.
                for dom_first in [true, false] {
                    let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                    let parent = Context::new(&ix, &run, p);
                    ctx.link(&parent, e);
                    if dom_first {
                        ctx.seed(&[g_v], &[all_u, ne_x_hi]);
                        ctx.flush();
                        ctx.seed(&[s_uw], &[s_uw]);
                        ctx.flush();
                    } else {
                        ctx.seed(&[s_uw], &[s_uw]);
                        ctx.flush();
                        ctx.seed(&[g_v], &[all_u, ne_x_hi]);
                        ctx.flush();
                    }
                    assert!(
                        ctx.live(&[g_v, s_uw], &[ne_x_hi]).is_some(),
                        "on_role / hyper_roles must expose dominated x != hi for ∀s.⊥ \
                         (arm={}, dom_first={dom_first})",
                        ARMS[arm_idx].0
                    );
                }
            }
        });
    }

    /// Lemma L7 / L10 (fail-first for Neon P1 #2c): pure-ground counting in `dl_root/count.rs`
    /// (`Maximum::apply`, `on_max`, `on_filler`) must not cut a premise when a participating
    /// premise has `has_dominated_local_head`, in any arrival order, matching the uncut control.
    #[test]
    fn dominated_local_head_in_pure_ground_counting_works_in_all_arrival_orders() {
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [b, c_cls, g, m, m2, p] = ["B", "C", "G", "M", "M2", "P"].map(|n| sig.class(n));
            let [u, v, w1, w2, z] = ["u", "v", "w1", "w2", "z"].map(|n| sig.ind(n));
            let (r, _r_inv) = sig.role_with_inv("r");
            let (s, _s_inv) = sig.role_with_inv("s");
            let e = sig.some_h(r, c_cls);
            sig.at_most(m, 1, r, crate::classify::index::TOP);
            sig.at_most(m2, 1, s, b);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t, w1_t, w2_t, z_t] =
                [c(u, &ix), c(v, &ix), c(w1, &ix), c(w2, &ix), c(z, &ix)];
            let hi = [w1_t, w2_t, z_t].into_iter().max().unwrap();
            let g_v = l(XLit::Atom(g, v_t));
            let m_u = l(XLit::Atom(m, u_t));
            let m2_u = l(XLit::Atom(m2, u_t));
            let b_w1 = l(XLit::Atom(b, w1_t));
            let b_w2 = l(XLit::Atom(b, w2_t));
            let r_u_w1 = l(XLit::Role(r, u_t, w1_t));
            let r_u_w2 = l(XLit::Role(r, u_t, w2_t));
            let s_u_w1 = l(XLit::Role(s, u_t, w1_t));
            let s_u_w2 = l(XLit::Role(s, u_t, w2_t));
            let eq_w1_w2 = l(XLit::Eq(w1_t, w2_t));
            let ne_x_hi = l(XLit::Ne(RTerm::X, hi));

            for arm_idx in [0usize, 2usize] {
                let _observe = Observe::start(ARMS[arm_idx].1);
                // 1. Unqualified `M = <=1 r.TOP` with `G(v) -> M(u) v (x != hi)` and both
                //    empty-body and marker edge variants, across all three arrival orders.
                for edge_marker in [false, true] {
                    let e1_b: &[Lit] = if edge_marker { &[r_u_w1] } else { &[] };
                    let want_b: Vec<Lit> = if edge_marker {
                        vec![g_v, r_u_w1]
                    } else {
                        vec![g_v]
                    };
                    let prems: [(&[Lit], &[Lit]); 3] = [
                        (&[g_v][..], &[m_u, ne_x_hi][..]),
                        (e1_b, &[r_u_w1][..]),
                        (&[][..], &[r_u_w2][..]),
                    ];
                    for order in [[0, 1, 2], [1, 2, 0], [0, 2, 1]] {
                        let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                        let parent = Context::new(&ix, &run, p);
                        ctx.link(&parent, e);
                        for idx in order {
                            ctx.seed(prems[idx].0, prems[idx].1);
                            ctx.flush();
                        }
                        assert!(
                            ctx.live(&want_b, &[eq_w1_w2, ne_x_hi]).is_some(),
                            "Maximum::apply must fire on dominated M(u) v (x != hi) \
                             (arm={}, edge_marker={edge_marker}, order={order:?})",
                            ARMS[arm_idx].0
                        );
                    }
                }

                // 2. Qualified `M2 = <=1 s.B` with `G(v) -> B(w1) v (x != hi)` and marker
                //    `s(u, w1) -> s(u, w1)` in both arrival orders (exercises on_max & on_filler).
                //    Use named outside successor `C` (which does not promote empty-body `q(u, w2)`
                //    to the root) so `-> q_{s,B}(u, w2)` stays local beside the conditional edge.
                for filler_first in [true, false] {
                    let mut ctx = Context::new(&ix, &run, c_cls);
                    let parent = Context::new(&ix, &run, p);
                    ctx.link(&parent, e);
                    ctx.seed(&[], &[m2_u]);
                    ctx.seed(&[], &[s_u_w2]);
                    ctx.seed(&[], &[b_w2]);
                    ctx.flush();
                    if filler_first {
                        ctx.seed(&[g_v], &[b_w1, ne_x_hi]);
                        ctx.flush();
                        ctx.seed(&[s_u_w1], &[s_u_w1]);
                        ctx.flush();
                    } else {
                        ctx.seed(&[s_u_w1], &[s_u_w1]);
                        ctx.flush();
                        ctx.seed(&[g_v], &[b_w1, ne_x_hi]);
                        ctx.flush();
                    }
                    assert!(
                        ctx.live(&[g_v, s_u_w1], &[eq_w1_w2, ne_x_hi]).is_some(),
                        "qualified counting must fire on dominated B(w1) v (x != hi) \
                         (arm={}, filler_first={filler_first})",
                        ARMS[arm_idx].0
                    );
                }
            }
        });
    }

    /// Lemma L7 / L10 (fail-first for Sol P1 and Sol P2-1 counting per-alternative):
    /// with competing subroles `r, s ⊑ q` at the same neighbor `w` under `M = ≤1 q.⊤`
    /// and the default ground restriction, non-dominated `B = G(v) → s(u, w)` must not
    /// prune dominated `A = G(v) → r(u, w) ∨ (x ≉ y)` in `[B, A, D, C]` or `[B, C, D, A]`,
    /// and `A` must not open `AnyLive` for an unrelated non-dominated conditional edge
    /// `B2 = H(v) → s(u, w) ∨ (x ≈ z)` under the cut arm.
    #[test]
    fn dominated_local_head_in_competing_subrole_counting_is_not_pruned() {
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [c_cls, g, h_cls, m, p] = ["C", "G", "H", "M", "P"].map(|n| sig.class(n));
            let [u, v, w, z] = ["u", "v", "w", "z"].map(|n| sig.ind(n));
            let (q, _q_inv) = sig.role_with_inv("q");
            let (r, _r_inv) = sig.role_with_inv("r");
            let (s, _s_inv) = sig.role_with_inv("s");
            sig.role_sub(r, q);
            sig.role_sub(s, q);
            let e = sig.some_h(q, c_cls);
            sig.at_most(m, 1, q, crate::classify::index::TOP);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t, w_t, z_t] = [c(u, &ix), c(v, &ix), c(w, &ix), c(z, &ix)];
            let g_v = l(XLit::Atom(g, v_t));
            let h_v = l(XLit::Atom(h_cls, v_t));
            let r_uw = l(XLit::Role(r, u_t, w_t));
            let s_uw = l(XLit::Role(s, u_t, w_t));
            let q_uz = l(XLit::Role(q, u_t, z_t));
            let m_u = l(XLit::Atom(m, u_t));
            let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));
            let eq_wz = l(XLit::Eq(w_t, z_t));
            let eq_xz = l(XLit::Eq(RTerm::X, z_t));

            // 1. Sol P1: B = G(v) -> s(u, w) must not prune A = G(v) -> r(u, w) v (x != y).
            //    Index map: 0 = A, 1 = B, 2 = C, 3 = D.
            let prems: [(&[Lit], &[Lit]); 4] = [
                (&[g_v][..], &[r_uw, ne_xy][..]),
                (&[g_v][..], &[s_uw][..]),
                (&[][..], &[q_uz][..]),
                (&[][..], &[m_u][..]),
            ];
            for arm_idx in [0usize, 2usize] {
                let _observe = Observe::start(ARMS[arm_idx].1);
                for order in [[1, 0, 3, 2], [1, 2, 3, 0]] {
                    let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                    let parent = Context::new(&ix, &run, p);
                    ctx.link(&parent, e);
                    for idx in order {
                        ctx.seed(prems[idx].0, prems[idx].1);
                        ctx.flush();
                    }
                    assert!(
                        ctx.live(&[g_v], &[eq_wz, ne_xy]).is_some(),
                        "competing subrole B must not prune dominated A under ground_restrict \
                         (arm={}, order={order:?})",
                        ARMS[arm_idx].0
                    );
                }
            }

            // 2. Per-alternative domination in Maximum::product under the default cut arm:
            //    A = G(v) -> r(u, w) v (x != y) must not unlock B2 = H(v) -> s(u, w) v (x = z).
            for arm_idx in [0usize, 1usize] {
                let _observe = Observe::start(ARMS[arm_idx].1);
                let prems2: [(&[Lit], &[Lit]); 4] = [
                    (&[g_v][..], &[r_uw, ne_xy][..]),
                    (&[h_v][..], &[s_uw, eq_xz][..]),
                    (&[][..], &[q_uz][..]),
                    (&[][..], &[m_u][..]),
                ];
                for order in [[1, 0, 3, 2], [0, 2, 3, 1]] {
                    let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                    let parent = Context::new(&ix, &run, p);
                    ctx.link(&parent, e);
                    for idx in order {
                        ctx.seed(prems2[idx].0, prems2[idx].1);
                        ctx.flush();
                    }
                    assert!(
                        ctx.live(&[g_v], &[eq_wz, ne_xy]).is_some(),
                        "dominated A must fire in competing subrole group (arm={}, order={order:?})",
                        ARMS[arm_idx].0
                    );
                    assert!(
                        ctx.live(&[h_v], &[eq_wz, eq_xz]).is_none(),
                        "non-dominated B2 must not leak via dominated A in same group \
                         (arm={}, order={order:?})",
                        ARMS[arm_idx].0
                    );
                }
            }
        });
    }

    /// Lemma L10 (fail-first for Sol P2-1 counting hard bound): under `≤4 q.⊤` with one
    /// dominated conditional edge at `w0` and 16 ground-marker neighbors `w1..=w16`,
    /// `Maximum::apply` must count only the 1,820 eligible subsets (not all C(17, 5) = 6,188)
    /// before checking the 65,536 payload cap, so holder-last and dominated-edge-last match.
    #[test]
    fn counting_hard_bound_counts_only_eligible_subsets_across_arrival_orders() {
        with_ground_total(true, || {
            let _observe = Observe::start(ARMS[0].1);
            let mut sig = Sig::new();
            let [c_cls, g, m, p] = ["C", "G", "M", "P"].map(|n| sig.class(n));
            let [u, v] = ["u", "v"].map(|n| sig.ind(n));
            let ws: Vec<Ex> = (0..17).map(|i| sig.ind(&format!("w{i}"))).collect();
            let (q, _q_inv) = sig.role_with_inv("q");
            let e = sig.some_h(q, c_cls);
            sig.at_most(m, 4, q, crate::classify::index::TOP);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t] = [c(u, &ix), c(v, &ix)];
            let w_ts: Vec<RTerm> = ws.iter().map(|&w| c(w, &ix)).collect();
            let g_v = l(XLit::Atom(g, v_t));
            let m_u = l(XLit::Atom(m, u_t));
            let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));
            let q_u_w0 = l(XLit::Role(q, u_t, w_ts[0]));
            let marker_edges: Vec<Lit> = w_ts[1..]
                .iter()
                .map(|&wt| l(XLit::Role(q, u_t, wt)))
                .collect();

            // Order 1: holder arrives last (all 17 edges already in store).
            let holder_last = {
                let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                let parent = Context::new(&ix, &run, p);
                ctx.link(&parent, e);
                ctx.seed(&[g_v], &[q_u_w0, ne_xy]);
                for &edge in &marker_edges {
                    ctx.seed(&[edge], &[edge]);
                }
                ctx.flush();
                let mut found = crate::classify::dl_rules::Found::default();
                let prem = (Vec::new(), Vec::new());
                let ok = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx.out);
                    super::dl_root::count::on_max(
                        &ix,
                        &ctx.state,
                        XLit::Atom(m, u_t),
                        &prem,
                        false,
                        &mut found,
                        &mut guard,
                    )
                };
                assert!(ok, "holder-last on_max must complete");
                (found.over, found.products_len())
            };

            // Order 2: dominated edge arrives last (holder + 16 marker edges already in store).
            let dom_edge_last = {
                let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                let parent = Context::new(&ix, &run, p);
                ctx.link(&parent, e);
                ctx.seed(&[], &[m_u]);
                for &edge in &marker_edges {
                    ctx.seed(&[edge], &[edge]);
                }
                ctx.flush();
                let mut found = crate::classify::dl_rules::Found::default();
                let prem = (vec![g_v], vec![ne_xy]);
                let ok = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx.out);
                    super::dl_root::count::on_max(
                        &ix,
                        &ctx.state,
                        XLit::Role(q, u_t, w_ts[0]),
                        &prem,
                        true,
                        &mut found,
                        &mut guard,
                    )
                };
                assert!(ok, "dominated-edge-last on_max must complete");
                (found.over, found.products_len())
            };

            assert_eq!(
                holder_last,
                (false, 1820),
                "holder-last must count only the 1,820 eligible subsets without exhausting"
            );
            assert_eq!(
                dom_edge_last,
                (false, 1820),
                "dominated-edge-last must produce the same 1,820 eligible subsets"
            );
        });
    }

    /// Lemma L7 (fail-first for Sol P2-1 3+-body Hyper): for `A(u) ∧ B(u) ∧ C(u) → ⊥`,
    /// a dominated alternative `G(v) → B(u) ∨ (x ≉ y)` must fire across all arrival orders
    /// without opening `AnyLive` for an unrelated non-dominated conditional alternative
    /// `H(v) → B(u) ∨ (x ≈ z)` in the same `B(u)` posting list.
    #[test]
    fn dominated_local_head_in_three_body_hyper_at_enforces_per_alternative_domination() {
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [a, b, c_cls, d_cls, g, h_cls, p] =
                ["A", "B", "C", "D", "G", "H", "P"].map(|n| sig.class(n));
            let [u, v, z] = ["u", "v", "z"].map(|n| sig.ind(n));
            let r = sig.role("r");
            let e = sig.some_h(r, d_cls);
            sig.clause(vec![a, b, c_cls], vec![]);
            let (ix, _) = probe_ix(sig);
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t, z_t] = [c(u, &ix), c(v, &ix), c(z, &ix)];
            let a_u = l(XLit::Atom(a, u_t));
            let b_u = l(XLit::Atom(b, u_t));
            let c_u = l(XLit::Atom(c_cls, u_t));
            let g_v = l(XLit::Atom(g, v_t));
            let h_v = l(XLit::Atom(h_cls, v_t));
            let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));
            let eq_xz = l(XLit::Eq(RTerm::X, z_t));

            // 0 = A marker, 1 = B dominated, 2 = B non-dominated conditional, 3 = C unit.
            let prems: [(&[Lit], &[Lit]); 4] = [
                (&[a_u][..], &[a_u][..]),
                (&[g_v][..], &[b_u, ne_xy][..]),
                (&[h_v][..], &[b_u, eq_xz][..]),
                (&[][..], &[c_u][..]),
            ];
            for arm_idx in [0usize, 1usize, 2usize] {
                let _observe = Observe::start(ARMS[arm_idx].1);
                let is_cut = arm_idx != 2;
                for order in [
                    [1, 2, 3, 0], // A marker last (Sol's exact trace)
                    [0, 2, 3, 1], // B dominated last
                    [0, 1, 3, 2], // B non-dominated last
                    [0, 1, 2, 3], // C unit last
                ] {
                    let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                    let parent = Context::new(&ix, &run, p);
                    ctx.link(&parent, e);
                    for idx in order {
                        ctx.seed(prems[idx].0, prems[idx].1);
                        ctx.flush();
                    }
                    assert!(
                        ctx.live(&[a_u, g_v], &[ne_xy]).is_some(),
                        "3-body hyper_at must resolve dominated B(u) v (x != y) \
                         (arm={}, order={order:?})",
                        ARMS[arm_idx].0
                    );
                    assert_eq!(
                        ctx.live(&[a_u, h_v], &[eq_xz]).is_some(),
                        !is_cut,
                        "3-body hyper_at non-dominated H(v) -> B(u) v (x = z) must fire iff uncut \
                         (arm={}, order={order:?})",
                        ARMS[arm_idx].0
                    );
                }
            }
        });
    }

    /// Lemma L7 / L10 (Sol P3 coverage): `on_self_filler` in `dl_root/count.rs` must bypass
    /// the pure-ground `gbody` cut symmetrically across arrival orders and both premise roles
    /// (`D_s(f_e(u))` and `B(f_e(u))`) when either carries a dominated local head, matching
    /// the uncut control.
    #[test]
    fn dominated_local_head_in_on_self_filler_works_in_both_arrival_orders() {
        with_ground_total(true, || {
            let mut sig = Sig::new();
            let [b, c_cls, c2_cls, g, h_cls, m, p] =
                ["B", "C", "C2", "G", "H", "M", "P"].map(|n| sig.class(n));
            let [u, v] = ["u", "v"].map(|n| sig.ind(n));
            let (s, _s_inv) = sig.role_with_inv("s");
            let e = sig.some_h(s, c_cls);
            let e2 = sig.some_h(s, c2_cls);
            let d_sb = sig.self_count(s, b);
            sig.at_most(m, 1, s, b);
            let (ix, _) = probe_ix(sig);
            let d_s = super::dl_rules::diagonal(&ix, s).expect("diagonal atom for s");
            let run = DlRun::new(false, Default::default());
            let l = |xl| lit(&ix, &run, xl);
            let [u_t, v_t] = [c(u, &ix), c(v, &ix)];
            let RTerm::C(cu) = u_t else { panic!() };
            let fc = RTerm::Fc(e2, cu);
            let g_v = l(XLit::Atom(g, v_t));
            let h_v = l(XLit::Atom(h_cls, v_t));
            let d_s_fc = l(XLit::Atom(d_s, fc));
            let b_fc = l(XLit::Atom(b, fc));
            let d_sb_fc = l(XLit::Atom(d_sb, fc));
            let b_x = Lit::x(b);

            for arm_idx in [0usize, 2usize] {
                let _observe = Observe::start(ARMS[arm_idx].1);
                for dom_on_diag in [true, false] {
                    for diag_first in [true, false] {
                        let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                        let parent = Context::new(&ix, &run, p);
                        ctx.link(&parent, e);
                        let (diag_b, diag_h, filler_b, filler_h): (&[Lit], &[Lit], &[Lit], &[Lit]) =
                            if dom_on_diag {
                                (&[g_v], &[d_s_fc, b_x], &[h_v], &[b_fc])
                            } else {
                                (&[h_v], &[d_s_fc], &[g_v], &[b_fc, b_x])
                            };
                        if diag_first {
                            ctx.seed(diag_b, diag_h);
                            ctx.flush();
                            ctx.seed(filler_b, filler_h);
                            ctx.flush();
                        } else {
                            ctx.seed(filler_b, filler_h);
                            ctx.flush();
                            ctx.seed(diag_b, diag_h);
                            ctx.flush();
                        }
                        assert!(
                            ctx.live(&[g_v, h_v], &[d_sb_fc, b_x]).is_some(),
                            "on_self_filler must derive dominated D_{{s,B}}(f_e(u)) \
                             (arm={}, dom_on_diag={dom_on_diag}, diag_first={diag_first})",
                            ARMS[arm_idx].0
                        );
                    }
                }
            }
        });
    }

    /// Lemma L7 / L10 (fail-first for Sol P2-1): an empty-body dominated alternative
    /// (`→ B(u) ∨ (x ≉ y)` in 3-body `hyper_at`, or `→ r(u, w) ∨ (x ≉ y)` in counting
    /// `Maximum::product`) is both uncut and dominated, and must be queued exactly once
    /// across strictly disjoint uncut-non-dominated and dominated products.
    #[test]
    fn empty_body_dominated_alternative_is_queued_once_in_three_body_hyper_and_counting() {
        with_ground_total(true, || {
            let _observe = Observe::start(ARMS[0].1);

            // 1. 3-body Hyper: A(u) ∧ B(u) ∧ C(u) → ⊥ with → A(u), → B(u) ∨ (x ≉ y), → C(u).
            {
                let mut sig = Sig::new();
                let [a, b, c_cls, d_cls, h_cls, p] =
                    ["A", "B", "C", "D", "H", "P"].map(|n| sig.class(n));
                let u = sig.ind("u");
                let r = sig.role("r");
                let e = sig.some_h(r, d_cls);
                sig.clause(vec![a, b, c_cls], vec![]);
                let (ix, _) = probe_ix(sig);
                let run = DlRun::new(false, Default::default());
                let l = |xl| lit(&ix, &run, xl);
                let u_t = c(u, &ix);
                let RTerm::C(cu) = u_t else { panic!() };
                let a_u = l(XLit::Atom(a, u_t));
                let b_u = l(XLit::Atom(b, u_t));
                let c_u = l(XLit::Atom(c_cls, u_t));
                let h_x = Lit::x(h_cls);
                let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));

                // A(u) given last: only one product and one tuple must be queued.
                let mut ctx_a = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                let parent = Context::new(&ix, &run, p);
                ctx_a.link(&parent, e);
                ctx_a.seed(&[], &[b_u, ne_xy]);
                ctx_a.seed(&[], &[c_u]);
                ctx_a.flush();
                let mut found_a = crate::classify::dl_rules::Found::default();
                let empty_prem = (Vec::new(), Vec::new());
                let ok_a = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx_a.out);
                    super::dl_root::hyper_at(
                        &ix,
                        &mut ctx_a.state,
                        &mut guard,
                        a,
                        cu,
                        &empty_prem,
                        &mut found_a,
                        false,
                    )
                };
                assert!(ok_a, "3-body hyper_at A-last must complete");
                assert_eq!(
                    found_a.products_len(),
                    1,
                    "empty-body dominated B(u) must be queued once when A(u) arrives last"
                );
                let tuples_a: usize = (0..found_a.products_len())
                    .map(|i| {
                        found_a
                            .product_lists(i)
                            .iter()
                            .map(Vec::len)
                            .product::<usize>()
                    })
                    .sum();
                assert_eq!(tuples_a, 1);

                // B(u) v (x != y) given last: matches A-last with 1 product / 1 tuple.
                let mut ctx_b = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                ctx_b.link(&parent, e);
                ctx_b.seed(&[], &[a_u]);
                ctx_b.seed(&[], &[c_u]);
                ctx_b.flush();
                let mut found_b = crate::classify::dl_rules::Found::default();
                let dom_prem = (Vec::new(), vec![ne_xy]);
                let ok_b = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx_b.out);
                    super::dl_root::hyper_at(
                        &ix,
                        &mut ctx_b.state,
                        &mut guard,
                        b,
                        cu,
                        &dom_prem,
                        &mut found_b,
                        false,
                    )
                };
                assert!(ok_b, "3-body hyper_at B-last must complete");
                assert_eq!(found_b.products_len(), 1);

                // Mixed B(u) posting containing both → B(u) ∨ (x ≉ y) and H(x) → B(u) with
                // A(u) last: uncut-non-dom and dominated products must partition the two
                // incomparable uncut tuples disjointly.
                let mut ctx_mix = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                ctx_mix.link(&parent, e);
                ctx_mix.seed(&[], &[b_u, ne_xy]);
                ctx_mix.seed(&[h_x], &[b_u]);
                ctx_mix.seed(&[], &[c_u]);
                ctx_mix.flush();
                let mut found_mix = crate::classify::dl_rules::Found::default();
                let ok_mix = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx_mix.out);
                    super::dl_root::hyper_at(
                        &ix,
                        &mut ctx_mix.state,
                        &mut guard,
                        a,
                        cu,
                        &empty_prem,
                        &mut found_mix,
                        false,
                    )
                };
                assert!(ok_mix, "3-body hyper_at mixed B posting must complete");
                let tuples_mix: usize = (0..found_mix.products_len())
                    .map(|i| {
                        found_mix
                            .product_lists(i)
                            .iter()
                            .map(Vec::len)
                            .product::<usize>()
                    })
                    .sum();
                assert_eq!(
                    (found_mix.products_len(), tuples_mix),
                    (2, 2),
                    "mixed B(u) posting must emit 2 disjoint singleton products (not overlap)"
                );

                // End-to-end saturation derives → (x ≉ y) in both arrival orders.
                let prems: [(&[Lit], &[Lit]); 3] = [
                    (&[][..], &[a_u][..]),
                    (&[][..], &[b_u, ne_xy][..]),
                    (&[][..], &[c_u][..]),
                ];
                for order in [[1, 2, 0], [0, 2, 1]] {
                    let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                    ctx.link(&parent, e);
                    for idx in order {
                        ctx.seed(prems[idx].0, prems[idx].1);
                        ctx.flush();
                    }
                    assert!(
                        ctx.live(&[], &[ne_xy]).is_some(),
                        "3-body hyper_at must derive x != y (order={order:?})"
                    );
                }
            }

            // 2. Counting: M = ≤1 q.⊤ with r, s ⊑ q, → M(u), → r(u, w) ∨ (x ≉ y), → q(u, z).
            {
                let mut sig = Sig::new();
                let [c_cls, m, p] = ["C", "M", "P"].map(|n| sig.class(n));
                let [u, w, z] = ["u", "w", "z"].map(|n| sig.ind(n));
                let (q, _q_inv) = sig.role_with_inv("q");
                let (r, _r_inv) = sig.role_with_inv("r");
                let (s, _s_inv) = sig.role_with_inv("s");
                sig.role_sub(r, q);
                sig.role_sub(s, q);
                let e = sig.some_h(q, c_cls);
                sig.at_most(m, 1, q, crate::classify::index::TOP);
                let (ix, _) = probe_ix(sig);
                let run = DlRun::new(false, Default::default());
                let l = |xl| lit(&ix, &run, xl);
                let [u_t, w_t, z_t] = [c(u, &ix), c(w, &ix), c(z, &ix)];
                let m_u = l(XLit::Atom(m, u_t));
                let r_uw = l(XLit::Role(r, u_t, w_t));
                let s_uw = l(XLit::Role(s, u_t, w_t));
                let q_uz = l(XLit::Role(q, u_t, z_t));
                let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));

                // Guard-last: empty-body dominated r(u, w) must be queued once.
                let mut ctx_g = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                let parent = Context::new(&ix, &run, p);
                ctx_g.link(&parent, e);
                ctx_g.seed(&[], &[r_uw, ne_xy]);
                ctx_g.seed(&[], &[q_uz]);
                ctx_g.flush();
                let mut found_g = crate::classify::dl_rules::Found::default();
                let empty_prem = (Vec::new(), Vec::new());
                let ok_g = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx_g.out);
                    super::dl_root::count::on_max(
                        &ix,
                        &ctx_g.state,
                        XLit::Atom(m, u_t),
                        &empty_prem,
                        false,
                        &mut found_g,
                        &mut guard,
                    )
                };
                assert!(ok_g, "guard-last on_max must complete");
                assert_eq!(
                    found_g.products_len(),
                    1,
                    "empty-body dominated r(u, w) must be queued once when guard arrives last"
                );
                let tuples_g: usize = (0..found_g.products_len())
                    .map(|i| {
                        found_g
                            .product_lists(i)
                            .iter()
                            .map(Vec::len)
                            .product::<usize>()
                    })
                    .sum();
                assert_eq!(tuples_g, 1);

                // Dominated-edge-last: matches guard-last with 1 product / 1 tuple.
                let mut ctx_d = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                ctx_d.link(&parent, e);
                ctx_d.seed(&[], &[m_u]);
                ctx_d.seed(&[], &[q_uz]);
                ctx_d.flush();
                let mut found_d = crate::classify::dl_rules::Found::default();
                let dom_prem = (Vec::new(), vec![ne_xy]);
                let ok_d = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx_d.out);
                    super::dl_root::count::on_max(
                        &ix,
                        &ctx_d.state,
                        XLit::Role(r, u_t, w_t),
                        &dom_prem,
                        false,
                        &mut found_d,
                        &mut guard,
                    )
                };
                assert!(ok_d, "dominated-edge-last on_max must complete");
                assert_eq!(found_d.products_len(), 1);

                // Mixed w group with both → r(u, w) ∨ (x ≉ y) and → s(u, w) under guard-last:
                // uncut-non-dom and dominated products must be strictly disjoint (2 tuples total).
                let mut ctx_m = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                ctx_m.link(&parent, e);
                ctx_m.seed(&[], &[r_uw, ne_xy]);
                ctx_m.seed(&[], &[s_uw]);
                ctx_m.seed(&[], &[q_uz]);
                ctx_m.flush();
                let mut found_m = crate::classify::dl_rules::Found::default();
                let ok_m = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx_m.out);
                    super::dl_root::count::on_max(
                        &ix,
                        &ctx_m.state,
                        XLit::Atom(m, u_t),
                        &empty_prem,
                        false,
                        &mut found_m,
                        &mut guard,
                    )
                };
                assert!(ok_m, "mixed subrole guard-last on_max must complete");
                let tuples_m: usize = (0..found_m.products_len())
                    .map(|i| {
                        found_m
                            .product_lists(i)
                            .iter()
                            .map(Vec::len)
                            .product::<usize>()
                    })
                    .sum();
                assert_eq!(
                    (found_m.products_len(), tuples_m),
                    (2, 2),
                    "mixed w group must emit 2 disjoint singleton products (not overlap)"
                );
            }
        });
    }

    /// Lemma L10 (fail-first for Sol P2-2): under `M = ≤4 q.⊤`, 14 neighbors each having
    /// both a dominated alternative `G(v) → r(u, w_i) ∨ (x ≉ y)` and a non-dominated
    /// alternative `→ s(u, w_i)` produce 5 per-position products per 5-subset
    /// (`C(14, 5) × 5 × 16 = 160,160 > AT_MOST_PAYLOAD = 65,536`) when cut holder
    /// `H(v) → M(u)` arrives last. `Maximum::apply` must account for the per-subset product
    /// multiplier (including mixed-holder + uncut products) before admitting the application.
    #[test]
    fn counting_payload_bound_accounts_for_multiple_products_per_subset() {
        with_ground_total(true, || {
            let _observe = Observe::start(ARMS[0].1);

            // 1. Exact Sol P2-2 case: 14 mixed (B) neighbors, M = ≤4 q.⊤, cut holder last.
            //    C(14, 5) = 2,002 subsets × 5 products/subset × 16 units = 160,160 > 65,536.
            {
                let mut sig = Sig::new();
                let [c_cls, g, h_cls, m, p] = ["C", "G", "H", "M", "P"].map(|n| sig.class(n));
                let [u, v] = ["u", "v"].map(|n| sig.ind(n));
                let ws: Vec<Ex> = (0..14).map(|i| sig.ind(&format!("w{i}"))).collect();
                let (q, _q_inv) = sig.role_with_inv("q");
                let (r, _r_inv) = sig.role_with_inv("r");
                let (s, _s_inv) = sig.role_with_inv("s");
                sig.role_sub(r, q);
                sig.role_sub(s, q);
                let e = sig.some_h(q, c_cls);
                sig.at_most(m, 4, q, crate::classify::index::TOP);
                let (ix, _) = probe_ix(sig);
                let run = DlRun::new(false, Default::default());
                let l = |xl| lit(&ix, &run, xl);
                let [u_t, v_t] = [c(u, &ix), c(v, &ix)];
                let g_v = l(XLit::Atom(g, v_t));
                let h_v = l(XLit::Atom(h_cls, v_t));
                let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));

                let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                let parent = Context::new(&ix, &run, p);
                ctx.link(&parent, e);
                for &w in &ws {
                    let w_t = c(w, &ix);
                    let r_uw = l(XLit::Role(r, u_t, w_t));
                    let s_uw = l(XLit::Role(s, u_t, w_t));
                    ctx.seed(&[g_v], &[r_uw, ne_xy]);
                    ctx.seed(&[], &[s_uw]);
                }
                ctx.flush();

                let mut found = crate::classify::dl_rules::Found::default();
                let cut_holder_prem = (vec![h_v], Vec::new());
                let ok = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx.out);
                    super::dl_root::count::on_max(
                        &ix,
                        &ctx.state,
                        XLit::Atom(m, u_t),
                        &cut_holder_prem,
                        true,
                        &mut found,
                        &mut guard,
                    )
                };
                assert!(ok, "on_max must complete cleanly via payload bound");
                assert!(
                    found.over,
                    "14 mixed neighbors × 5 products/subset (160,160 payload units) must trigger \
                     AT_MOST_PAYLOAD cap (products_len={})",
                    found.products_len()
                );
                assert_eq!(found.products_len(), 0);
            }

            // 2. Mixed holders (both uncut non-dom H(x) → M(u) and dominated
            //    G(v) → M(u) ∨ (x ≉ y)) on M = ≤5 q.⊤: 14 clean neighbors + fixed uncut edge ->
            //    C(14, 5) = 2,002 subsets × 2 products (uncut + holder-dominated) × 22 payload
            //    units = 88,088 > 65,536.
            {
                let mut sig = Sig::new();
                let [c_cls, g, h_cls, m, p] = ["C", "G", "H", "M", "P"].map(|n| sig.class(n));
                let [u, v, w_fixed] = ["u", "v", "w_fixed"].map(|n| sig.ind(n));
                let ws: Vec<Ex> = (0..14).map(|i| sig.ind(&format!("w{i}"))).collect();
                let (q, _q_inv) = sig.role_with_inv("q");
                let e = sig.some_h(q, c_cls);
                sig.at_most(m, 5, q, crate::classify::index::TOP);
                let (ix, _) = probe_ix(sig);
                let run = DlRun::new(false, Default::default());
                let l = |xl| lit(&ix, &run, xl);
                let [u_t, v_t, wf_t] = [c(u, &ix), c(v, &ix), c(w_fixed, &ix)];
                let g_v = l(XLit::Atom(g, v_t));
                let h_x = Lit::x(h_cls);
                let m_u = l(XLit::Atom(m, u_t));
                let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));

                let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                let parent = Context::new(&ix, &run, p);
                ctx.link(&parent, e);
                for &w in &ws {
                    let w_t = c(w, &ix);
                    let q_uw = l(XLit::Role(q, u_t, w_t));
                    ctx.seed(&[], &[q_uw]);
                }
                ctx.flush();
                // Install both holders directly after flush so `flush` does not trigger
                // holder-last C(14, 6) before we probe fixed-edge `on_max` with C(14, 5).
                let d = ds(&mut ctx.state);
                for (body, head, is_gbody) in [
                    (vec![h_x], vec![m_u], false),
                    (vec![g_v], vec![m_u, ne_xy], true),
                ] {
                    let id = d.store.clauses.len() as u32;
                    assert!(d.store.add(Clause::new(body, head)).is_some());
                    d.store.clauses[id as usize].gbody = is_gbody;
                    d.store.clauses[id as usize].max = Some(m_u);
                    d.store.by_xl.entry(m_u).or_default().push(id);
                }

                let mut found = crate::classify::dl_rules::Found::default();
                let empty_prem = (Vec::new(), Vec::new());
                let ok = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx.out);
                    super::dl_root::count::on_max(
                        &ix,
                        &ctx.state,
                        XLit::Role(q, u_t, wf_t),
                        &empty_prem,
                        false,
                        &mut found,
                        &mut guard,
                    )
                };
                assert!(
                    ok,
                    "mixed-holder on_max must complete cleanly via payload bound"
                );
                assert!(
                    found.over,
                    "mixed-holder 2× product multiplier (88,088 payload units) must trigger \
                     AT_MOST_PAYLOAD cap (products_len={})",
                    found.products_len()
                );
                assert_eq!(found.products_len(), 0);
            }

            // 3. Below cap exact product count: 10 mixed neighbors on M = ≤4 q.⊤, cut holder
            //    last -> C(10, 5) = 252 subsets × 5 products = 1,260 products (20,160 ≤ 65,536).
            {
                let mut sig = Sig::new();
                let [c_cls, g, h_cls, m, p] = ["C", "G", "H", "M", "P"].map(|n| sig.class(n));
                let [u, v] = ["u", "v"].map(|n| sig.ind(n));
                let ws: Vec<Ex> = (0..10).map(|i| sig.ind(&format!("w{i}"))).collect();
                let (q, _q_inv) = sig.role_with_inv("q");
                let (r, _r_inv) = sig.role_with_inv("r");
                let (s, _s_inv) = sig.role_with_inv("s");
                sig.role_sub(r, q);
                sig.role_sub(s, q);
                let e = sig.some_h(q, c_cls);
                sig.at_most(m, 4, q, crate::classify::index::TOP);
                let (ix, _) = probe_ix(sig);
                let run = DlRun::new(false, Default::default());
                let l = |xl| lit(&ix, &run, xl);
                let [u_t, v_t] = [c(u, &ix), c(v, &ix)];
                let g_v = l(XLit::Atom(g, v_t));
                let h_v = l(XLit::Atom(h_cls, v_t));
                let ne_xy = l(XLit::Ne(RTerm::X, RTerm::Y));

                let mut ctx = Context::new(&ix, &run, dix(&ix).hyp[&e]);
                let parent = Context::new(&ix, &run, p);
                ctx.link(&parent, e);
                for &w in &ws {
                    let w_t = c(w, &ix);
                    let r_uw = l(XLit::Role(r, u_t, w_t));
                    let s_uw = l(XLit::Role(s, u_t, w_t));
                    ctx.seed(&[g_v], &[r_uw, ne_xy]);
                    ctx.seed(&[], &[s_uw]);
                }
                ctx.flush();

                let mut found = crate::classify::dl_rules::Found::default();
                let cut_holder_prem = (vec![h_v], Vec::new());
                let ok = {
                    let mut guard = crate::classify::saturate::Guard::new(&mut ctx.out);
                    super::dl_root::count::on_max(
                        &ix,
                        &ctx.state,
                        XLit::Atom(m, u_t),
                        &cut_holder_prem,
                        true,
                        &mut found,
                        &mut guard,
                    )
                };
                assert!(ok);
                assert!(!found.over);
                assert_eq!(found.products_len(), 1260);
            }
        });
    }
}

/// The census over a directory of generated ontologies named by `WC1220_CENSUS_DIR`, for
/// ranking files by how often they meet the cases of the open obligations. It prints one
/// line per file and arm and fails on a violation of L1 or L2.
#[test]
#[ignore]
fn census_over_a_directory() {
    let Some(dir) = std::env::var_os("WC1220_CENSUS_DIR") else {
        return;
    };
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "ofn"))
        .collect();
    files.sort();
    let (mut l1, mut l2) = (0usize, 0usize);
    for path in &files {
        let ax = axioms_of(path);
        for (name, arm) in ARMS {
            let r = classify(&ax, arm, false, false, Some(200_000));
            let t = &r.totals;
            l1 += t.flags.len();
            l2 += t.fc_body.len() + t.xy_bodies.len();
            println!(
                "CENSUS\t{}\t{name}\t{}\t{}\t{}\t{}\t{}\t{}",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("?"),
                u8::from(r.complete),
                t.processed,
                t.gbody,
                t.fc_head_gbody_outside,
                t.gbody_in_query,
                t.flags.len() + t.fc_body.len() + t.xy_bodies.len()
            );
            for f in t.flags.iter().chain(&t.fc_body).chain(&t.xy_bodies) {
                println!("VIOLATION\t{}\t{name}\t{f}", path.display());
            }
        }
    }
    assert_eq!((l1, l2), (0, 0), "violations of L1 and L2");
}
