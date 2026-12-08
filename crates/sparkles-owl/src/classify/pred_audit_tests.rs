//! The closure check of item 1229's lemma (F24, "Item 804's departures from the journal's
//! rules"). Pred takes each clause that a successor sends once, with the restrictions that
//! reach the successor when it comes, and a run that counts or has the root replays the
//! clauses for a restriction that reaches the successor later. The lemma says that after a
//! saturation that finished, Pred with every clause a successor sent and every restriction
//! that reaches it gives nothing that the context does not already hold, whatever the order
//! in which the clauses, the restrictions and the premises came. These tests saturate the
//! ontologies built around each order of arrival and run that check on every context, and
//! with the replay turned off the same check finds the inferences that the late
//! restrictions left out.

use super::*;
use std::cell::RefCell;

/// What the check saw on the current thread: its findings, one list per saturation that
/// finished, and the saturations that stopped before they finished, which it skips.
#[derive(Default)]
struct Observed {
    runs: Vec<Vec<dl_rules::PredAudit>>,
    unfinished: usize,
}

thread_local! {
    static AUDIT: RefCell<Option<Observed>> = const { RefCell::new(None) };
}

/// Whether a test on this thread observes the check.
pub(super) fn observing() -> bool {
    AUDIT.with(|a| a.borrow().is_some())
}

/// The check's finding for one context of the saturation that is ending.
pub(super) fn record(f: dl_rules::PredAudit) {
    AUDIT.with(|a| {
        if let Some(o) = a.borrow_mut().as_mut() {
            if o.runs.is_empty() {
                o.runs.push(Vec::new());
            }
            o.runs.last_mut().expect("a saturation").push(f);
        }
    });
}

/// The end of a saturation that the check read.
pub(super) fn saturated() {
    AUDIT.with(|a| {
        if let Some(o) = a.borrow_mut().as_mut() {
            o.runs.push(Vec::new());
        }
    });
}

/// The end of a saturation that stopped before it finished, which the check does not read.
pub(super) fn unfinished() {
    AUDIT.with(|a| {
        if let Some(o) = a.borrow_mut().as_mut() {
            o.unfinished += 1;
        }
    });
}

/// What the check found in one saturation that finished.
struct Run {
    /// the clauses, units and promoted facts that Pred gave again
    found: usize,
    /// the replays of received clauses that the check made
    replayed: usize,
    /// whether a replay stopped, which leaves the counts without meaning
    interrupted: bool,
    /// whether every context checked was in a run with the root, and in one that counts
    rooted: bool,
    counting: bool,
    first: Option<String>,
}

/// What the check found in each saturation of one run.
struct Seen {
    runs: Vec<Run>,
    /// the saturations that stopped before they finished
    unfinished: usize,
    /// whether the run answered in full, with nothing excluded or open, within its budget
    /// and without classifying again on another route
    complete: bool,
    out: Classification,
}

/// Clears the observation however the classification leaves the thread, panics included.
struct Observe;

impl Observe {
    fn start() -> Observe {
        AUDIT.with(|a| *a.borrow_mut() = Some(Observed::default()));
        Observe
    }
    fn take(self) -> Observed {
        AUDIT.with(|a| a.borrow_mut().take()).expect("observed")
    }
}

impl Drop for Observe {
    fn drop(&mut self) {
        AUDIT.with(|a| *a.borrow_mut() = None);
    }
}

/// Classifies `body` with the check observing. `threads` is the requested thread count,
/// and the scheduler may run a saturation on fewer workers.
fn audited(body: &str, counting: bool, rooted: bool, threads: usize, eager: bool) -> Seen {
    let ax = crate::ofn_read::parse(&format!(
        "Prefix(:=<http://example.org/s#>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
    ))
    .expect("test ontology")
    .axioms;
    let mut k = Classifier::of(&ax);
    let observe = Observe::start();
    let out = k.classify(&Limits {
        threads,
        counting,
        rooted,
        expansion: if eager {
            Expansion::Eager
        } else {
            Expansion::Cautious
        },
        ..Limits::default()
    });
    let found = observe.take();
    let out = out.expect("a classification");
    let runs = found
        .runs
        .into_iter()
        .filter(|r| !r.is_empty())
        .map(|r| Run {
            found: r.iter().map(|f| f.found()).sum(),
            replayed: r.iter().map(|f| f.replayed).sum(),
            interrupted: r.iter().any(|f| f.interrupted),
            rooted: r.iter().all(|f| f.rooted),
            counting: r.iter().all(|f| f.counting),
            first: r.into_iter().find_map(|f| f.first),
        })
        .collect();
    let st = &out.stats;
    let complete = out.complete
        && out.incomplete.is_empty()
        && k.excluded().is_empty()
        && !st.dl_over_budget
        && !st.dl_counting_over
        && !st.dl_rooted_over
        && !st.dl_rooted_declined;
    Seen {
        runs,
        unfinished: found.unfinished,
        complete,
        out,
    }
}

/// Whether the run says `a ⊑ b` for two named classes.
fn sub(out: &Classification, a: &str, b: &str) -> bool {
    out.taxonomy.is_subclass(
        &Class::new(format!("http://example.org/s#{a}")),
        &Class::new(format!("http://example.org/s#{b}")),
    )
}

/// One ontology built around an order of arrival: the routes it runs on, the subsumption
/// that the late restriction gives, and the configurations whose run without the replay
/// leaves an inference out.
struct Case {
    name: &'static str,
    body: &'static str,
    counting: bool,
    rooted: bool,
    /// the subsumption that a complete answer holds
    want: (&'static str, &'static str),
    /// the configurations (eager or cautious, on one thread) whose run without the replay
    /// leaves out a Pred inference that the check sees in this harness
    lost_without: &'static [bool],
}

const CASES: &[Case] = &[
    // K's restriction t14 into {v} ⊓ B9 comes after D2's s7-successor {v} sent `x ≈ v`, so
    // the unit's own successor term takes the constant only from that clause (e558)
    Case {
        name: "a late unit into a successor that already answered",
        body: "Declaration(Class(:Ans))
             Declaration(Class(:B3))
             Declaration(Class(:B9))
             Declaration(Class(:D2))
             Declaration(Class(:F15))
             Declaration(Class(:F8))
             Declaration(Class(:G16))
             Declaration(Class(:K))
             Declaration(Class(:M10))
             Declaration(Class(:M11))
             Declaration(Class(:M12))
             Declaration(Class(:M13))
             Declaration(Class(:M5))
             Declaration(Class(:Q))
             Declaration(Class(:Q1))
             Declaration(Class(:Q2))
             Declaration(ObjectProperty(:r1))
             Declaration(ObjectProperty(:s7))
             Declaration(ObjectProperty(:t14))
             Declaration(ObjectProperty(:t4))
             Declaration(ObjectProperty(:t6))
             Declaration(NamedIndividual(:v))
             Declaration(NamedIndividual(:w))
             SubClassOf(:K ObjectSomeValuesFrom(:r1 :D2))
             SubClassOf(:K ObjectHasValue(:t4 :v))
             SubClassOf(:K ObjectAllValuesFrom(:t4 ObjectOneOf(:w)))
             SubClassOf(:K :M5)
             SubClassOf(:M5 ObjectSomeValuesFrom(:t6 ObjectIntersectionOf(ObjectOneOf(:w) :B3)))
             SubClassOf(:D2 ObjectSomeValuesFrom(:s7 ObjectOneOf(:v)))
             SubClassOf(ObjectSomeValuesFrom(:s7 :B3) :F8)
             SubClassOf(:K :M10)
             SubClassOf(:M10 :M11)
             SubClassOf(:M11 :M12)
             SubClassOf(:M12 :M13)
             SubClassOf(:M13 ObjectSomeValuesFrom(:t14 ObjectIntersectionOf(ObjectOneOf(:v) :B9)))
             SubClassOf(ObjectSomeValuesFrom(:s7 ObjectIntersectionOf(:B9 owl:Thing)) :F15)
             SubClassOf(ObjectIntersectionOf(:F8 :F15) :G16)
             SubClassOf(ObjectSomeValuesFrom(:r1 :G16) :Ans)
             SubClassOf(ObjectIntersectionOf(:Ans :M13) :D2)
             SubClassOf(:Q ObjectUnionOf(:Q1 :Q2))
             Declaration(ObjectProperty(<urn:cnt:zz>))
             FunctionalObjectProperty(<urn:cnt:zz>)",
        counting: true,
        rooted: true,
        want: ("K", "F15"),
        lost_without: &[false, true],
    },
    // K's s-restriction comes after a case analysis, while its r-restriction holds at once,
    // and the at-most restriction over p makes their successors one (x2)
    Case {
        name: "a late unit that counting merges with an earlier successor",
        body: "SubObjectPropertyOf(:r :p)
             SubObjectPropertyOf(:s :p)
             SubClassOf(:C :B)
             SubClassOf(:K ObjectMaxCardinality(1 :p :B))
             SubClassOf(:K ObjectSomeValuesFrom(:r :C))
             SubClassOf(:K ObjectAllValuesFrom(:r :D))
             SubClassOf(:K ObjectSomeValuesFrom(:r1 :D2))
             SubClassOf(:D2 ObjectAllValuesFrom(ObjectInverseOf(:r1) :A))
             SubClassOf(:A ObjectSomeValuesFrom(:s :C))
             SubClassOf(ObjectSomeValuesFrom(:s :D) :Ans)
             SubClassOf(:Q ObjectUnionOf(:Q1 :Q2))",
        counting: true,
        rooted: false,
        want: ("K", "Ans"),
        lost_without: &[false],
    },
    // under the eager strategy the r- and s-restrictions of K share the successor whose
    // core is C and D, and the s-edge comes after the successor sent its clauses
    Case {
        name: "a late edge into a shared eager successor",
        body: "SubClassOf(:A :L0)
             SubClassOf(:E ObjectSomeValuesFrom(:s :C))
             SubClassOf(:Y2 :Y)
             SubClassOf(:K ObjectSomeValuesFrom(:r1 ObjectUnionOf(:Y1 :Y2)))
             SubObjectPropertyOf(:r :p)
             SubObjectPropertyOf(:s :p)
             SubClassOf(:L0 :L1)
             FunctionalObjectProperty(:p)
             SubClassOf(:C ObjectIntersectionOf(:B :B2))
             SubClassOf(ObjectSomeValuesFrom(:r1 :Y) :A)
             SubClassOf(:K ObjectAllValuesFrom(:r :D))
             SubClassOf(:Y1 :Y)
             SubClassOf(:K ObjectSomeValuesFrom(:r :C))
             SubClassOf(ObjectSomeValuesFrom(:s :D) :Ans)
             SubClassOf(:L1 ObjectSomeValuesFrom(:s :C))",
        counting: true,
        rooted: false,
        want: ("K", "Ans"),
        lost_without: &[],
    },
    // the same late edge in a rooted run that counts, with K an individual's class
    Case {
        name: "a late edge into a shared eager successor of a rooted run",
        body: "SubClassOf(:A :L0)
             SubClassOf(:E ObjectSomeValuesFrom(:s :C))
             SubClassOf(:Y2 :Y)
             SubClassOf(:K ObjectSomeValuesFrom(:r1 ObjectUnionOf(:Y1 :Y2)))
             SubObjectPropertyOf(:r :p)
             SubObjectPropertyOf(:s :p)
             SubClassOf(:L0 :L1)
             FunctionalObjectProperty(:p)
             SubClassOf(:C ObjectIntersectionOf(:B :B2))
             SubClassOf(ObjectSomeValuesFrom(:r1 :Y) :A)
             SubClassOf(:K ObjectAllValuesFrom(:r :D))
             SubClassOf(:Y1 :Y)
             SubClassOf(:K ObjectSomeValuesFrom(:r :C))
             SubClassOf(ObjectSomeValuesFrom(:s :D) :Ans)
             SubClassOf(:L1 ObjectSomeValuesFrom(:s :C))
             ClassAssertion(:K :a)",
        counting: true,
        rooted: true,
        want: ("K", "Ans"),
        lost_without: &[],
    },
    // the same late edge in a rooted run without counting, with K ⊑ ∀s.D in place of the
    // functional property
    Case {
        name: "a late edge into a shared eager successor of a rooted run without counting",
        body: "SubClassOf(:A :L0)
             SubClassOf(:E ObjectSomeValuesFrom(:s :C))
             SubClassOf(:Y2 :Y)
             SubClassOf(:K ObjectSomeValuesFrom(:r1 ObjectUnionOf(:Y1 :Y2)))
             SubObjectPropertyOf(:r :p)
             SubObjectPropertyOf(:s :p)
             SubClassOf(:L0 :L1)
             SubClassOf(:C ObjectIntersectionOf(:B :B2))
             SubClassOf(ObjectSomeValuesFrom(:r1 :Y) :A)
             SubClassOf(:K ObjectAllValuesFrom(:r :D))
             SubClassOf(:Y1 :Y)
             SubClassOf(:K ObjectSomeValuesFrom(:r :C))
             SubClassOf(ObjectSomeValuesFrom(:s :D) :Ans)
             SubClassOf(:L1 ObjectSomeValuesFrom(:s :C))
             SubClassOf(:K ObjectAllValuesFrom(:s :D))
             ClassAssertion(:K :a)",
        counting: false,
        rooted: true,
        want: ("K", "Ans"),
        lost_without: &[true],
    },
];

/// The configurations of the matrix, as requested thread counts and strategies. One and
/// four are the threads the run asks for, and the scheduler may still saturate a rooted or
/// eager bounded Tier D run on one worker.
const MATRIX: [(usize, bool); 4] = [(1, false), (1, true), (4, false), (4, true)];

/// Every context of every run of the cases is closed under Pred with the replay of item
/// 1229 pinned on, for each requested thread count and strategy of [`MATRIX`]. Each run
/// finishes a saturation on the case's route whose check replays received clauses and
/// stops nowhere, and it answers in full and consistently with the case's subsumption and
/// a satisfiable antecedent.
#[test]
fn every_order_of_arrival_leaves_the_contexts_closed_under_pred() {
    for case in CASES {
        for (threads, eager) in MATRIX {
            let at = format!(
                "{} on {threads} requested threads, eager {eager}",
                case.name
            );
            let seen = dl_rules::with_late_unit_mode_override(2, || {
                audited(case.body, case.counting, case.rooted, threads, eager)
            });
            assert_eq!(seen.unfinished, 0, "{at}: a saturation stopped");
            assert!(!seen.runs.is_empty(), "{at}: no saturation checked");
            assert!(
                seen.runs
                    .iter()
                    .all(|r| r.rooted == case.rooted && r.counting == case.counting),
                "{at}: a saturation ran off the case's route"
            );
            assert!(
                seen.runs.iter().any(|r| r.replayed > 0),
                "{at}: no saturation replayed a received clause"
            );
            for r in &seen.runs {
                assert!(!r.interrupted, "{at}: the check's replay stopped");
                assert_eq!(r.found, 0, "{at}: Pred gives again {:?}", r.first);
            }
            assert!(seen.complete, "{at}: the run did not answer in full");
            assert_eq!(
                seen.out.consistency,
                Consistency::Consistent,
                "{at}: the run is not consistent"
            );
            let (a, b) = case.want;
            assert!(
                !seen
                    .out
                    .taxonomy
                    .is_unsatisfiable(&Class::new(format!("http://example.org/s#{a}"))),
                "{at}: {a} is unsatisfiable"
            );
            assert!(sub(&seen.out, a, b), "{at}: {a} ⊑ {b} is missing");
        }
    }
}

/// The check sees the losses: with the replay off, which `SPARKLES_COUNTING_LATE_UNIT=0`
/// gives, the contexts of the cases that name configurations in [`Case::lost_without`]
/// are not closed under Pred on one requested thread. The cases with no such
/// configuration serve only the positive check.
#[test]
fn without_the_replay_the_check_finds_the_inferences_left_out() {
    let mut missed = Vec::new();
    for case in CASES {
        for &eager in case.lost_without {
            let seen = dl_rules::with_late_unit_mode_override(0, || {
                audited(case.body, case.counting, case.rooted, 1, eager)
            });
            let at = format!("{}, eager {eager}", case.name);
            assert_eq!(seen.unfinished, 0, "{at}: a saturation stopped");
            assert!(
                seen.runs.iter().all(|r| !r.interrupted),
                "{at}: the check's replay stopped"
            );
            if !seen.runs.iter().any(|r| r.found > 0) {
                missed.push(at);
            }
        }
    }
    assert!(
        missed.is_empty(),
        "the check finds nothing without the replay: {missed:?}"
    );
}

/// A generated ontology of item 1220's attacks whose restrictions into the successors of
/// `D` and `E` have edges to hypothetical successors before they become units, so that
/// the replay of item 1232 leaves out clauses on every route that has the root.
/// The fresh role gives each successor a non-marker unit probe(x, u). Its empty
/// body has no premise that a later unit edge can supply.
const EDGED: &str = "Declaration(Class(:A))
Declaration(Class(:A2))
Declaration(Class(:Ans))
Declaration(Class(:B))
Declaration(Class(:B2))
Declaration(Class(:C))
Declaration(Class(:D))
Declaration(Class(:E))
Declaration(Class(:F))
Declaration(Class(:F2))
Declaration(Class(:K))
Declaration(Class(:W))
Declaration(ObjectProperty(:e))
Declaration(ObjectProperty(:p))
Declaration(ObjectProperty(:r))
Declaration(ObjectProperty(:s))
Declaration(ObjectProperty(:t))
Declaration(ObjectProperty(:z))
Declaration(NamedIndividual(:u))
Declaration(NamedIndividual(:v))
SubClassOf(:K ObjectSomeValuesFrom(:p :D))
SubClassOf(:E ObjectSomeValuesFrom(:e :A))
SubClassOf(ObjectSomeValuesFrom(:p :W) :Ans)
SubClassOf(:E ObjectUnionOf(ObjectOneOf(:u) ObjectSomeValuesFrom(:t ObjectIntersectionOf(ObjectOneOf(:u) ObjectSomeValuesFrom(:e ObjectUnionOf(:A :A2))))))
SubClassOf(:K ObjectSomeValuesFrom(:t ObjectIntersectionOf(ObjectOneOf(:v) :B :B2)))
SubClassOf(:D ObjectSomeValuesFrom(:r :E))
SubClassOf(:C ObjectAllValuesFrom(ObjectInverseOf(:r) :W))
SubClassOf(:F ObjectAllValuesFrom(:r :C))
SubClassOf(ObjectSomeValuesFrom(:s :B) :F)
SubClassOf(:D ObjectSomeValuesFrom(:z ObjectOneOf(:u)))
SubClassOf(ObjectSomeValuesFrom(:z ObjectSomeValuesFrom(:e ObjectUnionOf(:A :A2))) :W)
SubClassOf(ObjectSomeValuesFrom(:s :B2) :F2)
SubClassOf(:D ObjectSomeValuesFrom(:s ObjectOneOf(:v)))
SubClassOf(owl:Thing ObjectHasValue(:probe :u))";

/// Item 1232's replay of a new unit over the successor of its earlier edge leaves out the
/// clauses none of whose needs holds of the unit's successor term. On [`EDGED`], on one
/// requested thread with both strategies and with counting on and off in a rooted run, the
/// rule leaves clauses out, every context stays closed under Pred, and the run answers in
/// full with the taxonomy of the run that replays every clause,
/// `SPARKLES_COUNTING_LATE_EDGED=0`. The edges come from successors of existential
/// restrictions that occur only negatively, which item 1705 leaves without a successor,
/// so the check unfolds them as before.
#[test]
fn the_edged_replay_leaves_out_only_what_the_edge_gave() {
    const NAMES: [&str; 12] = [
        "A", "A2", "Ans", "B", "B2", "C", "D", "E", "F", "F2", "K", "W",
    ];
    for counting in [false, true] {
        for eager in [false, true] {
            let at = format!("counting {counting}, eager {eager}");
            let _ = dl_rules::take_edged_skips();
            let seen = dl_rules::with_negative_exist_inert(false, || {
                dl_rules::with_late_unit_mode_override(2, || {
                    audited(EDGED, counting, true, 1, eager)
                })
            });
            assert!(
                dl_rules::take_edged_skips() > 0,
                "{at}: the rule left nothing out"
            );
            assert_eq!(seen.unfinished, 0, "{at}: a saturation stopped");
            assert!(!seen.runs.is_empty(), "{at}: no saturation checked");
            for r in &seen.runs {
                assert!(!r.interrupted, "{at}: the check's replay stopped");
                assert_eq!(r.found, 0, "{at}: Pred gives again {:?}", r.first);
            }
            assert!(seen.complete, "{at}: the run did not answer in full");
            let all = dl_rules::with_negative_exist_inert(false, || {
                dl_rules::with_late_unit_mode_override(2, || {
                    dl_rules::with_late_edged_mode_override(0, || {
                        audited(EDGED, counting, true, 1, eager)
                    })
                })
            });
            assert_eq!(
                dl_rules::take_edged_skips(),
                0,
                "{at}: the replay of all left out"
            );
            assert!(
                all.complete,
                "{at}: the run of every clause did not answer in full"
            );
            for a in NAMES {
                for b in NAMES {
                    assert_eq!(
                        sub(&seen.out, a, b),
                        sub(&all.out, a, b),
                        "{at}: {a} ⊑ {b} differs from the replay of every clause"
                    );
                }
            }
        }
    }
}
