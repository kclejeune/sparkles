//! A measurement of settling, after a run of Tier D without counting, the classes that the
//! run left open (roadmap item 895). Nothing here changes how the classifier routes.
//!
//! The uncounted run proves what it can and reports the classes that an axiom it left out
//! can reach. The tableau then settles those classes against the original axioms. A run of
//! Tier D with the rooted rules has no proof that its other rows are complete, so a module
//! with a name gets a settlement of its whole signature instead, under its own label.
use super::tableau::controls::{Measured, Question, Settled, settle_measured};
use super::*;
use std::fmt::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How the settlement got its answer, or why it has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// the uncounted run is complete, so nothing is left to settle
    Unneeded,
    /// the open classes were settled over the rows of the uncounted run
    Open,
    /// the whole signature was settled, with the uncounted run only as a lower bound
    Whole,
    Inconsistent,
    CoverageOver,
    CoverageStopped,
    /// the run stopped, or the reader left something out
    Partial,
    /// an open class is in no axiom, so the tableau has no answer for it
    NoSeed,
    Outside,
    /// the settlement's steps ran out
    StepBound,
    /// the entries that the call may read ran out
    ScanBound,
    /// no other bound ran out, and a graph reached the bound on its nodes, a new nominal the
    /// deepest level, or a refused completion its narrowest blocking condition
    NodeBound,
    DepthBound,
    Refused,
    /// a test ended without a verdict for another reason, such as its own share of the steps
    Undecided,
    /// the rows of the uncounted run or of the answer passed a bound of their own
    RowBound,
    Memory,
    CallerStop,
}

impl Status {
    fn answers(self) -> bool {
        matches!(
            self,
            Status::Unneeded | Status::Open | Status::Whole | Status::Inconsistent
        )
    }
}

struct Settlement {
    status: Status,
    taxonomy: Option<Taxonomy>,
    lower: Classification,
    excluded: usize,
    open: usize,
    measured: Measured,
    total: Duration,
    lower_time: Duration,
    closure: Duration,
    rebuild: Duration,
    tableau_work: usize,
    scan_work: usize,
    workers: usize,
    peak: usize,
}

/// Tier D without counting and without another solver's help.
fn uncounted(limits: &Limits) -> Limits {
    Limits {
        counting: false,
        bounds: false,
        hybrid: false,
        locality: false,
        cover_later: false,
        coverage: true,
        ..limits.clone()
    }
}

/// Classifies without counting and settles what is open. `work` bounds the steps of the
/// tableau and `dropped` says that the reader left something out.
fn settle(
    rows: &[&K],
    limits: &Limits,
    blocking: usize,
    work: usize,
    dropped: bool,
) -> Result<Settlement, Error> {
    let start = Instant::now();
    let mut sat = Saturation::new();
    let lower = sat
        .classify_admitted(rows, None, &uncounted(limits))?
        .into_classification();
    let excluded = sat.excluded().len();
    let held = lower.stats.memory;
    let mut out = Settlement {
        status: Status::Unneeded,
        taxonomy: None,
        excluded,
        open: 0,
        measured: Measured::default(),
        total: Duration::ZERO,
        lower_time: start.elapsed(),
        closure: Duration::ZERO,
        rebuild: Duration::ZERO,
        tableau_work: 0,
        scan_work: 0,
        workers: 0,
        peak: lower.stats.peak_memory,
        lower,
    };
    out.status = settle_lower(rows, limits, blocking, work, dropped, held, &mut out)?;
    out.total = start.elapsed();
    Ok(out)
}

fn settle_lower(
    rows: &[&K],
    limits: &Limits,
    blocking: usize,
    allowance: usize,
    dropped: bool,
    held: usize,
    out: &mut Settlement,
) -> Result<Status, Error> {
    let low = &out.lower;
    if low.consistency == Consistency::Inconsistent {
        return Ok(Status::Inconsistent);
    }
    if dropped || !low.complete_for_taken {
        return Ok(Status::Partial);
    }
    if low.stats.coverage_over {
        return Ok(Status::CoverageOver);
    }
    if low.stats.coverage_stopped {
        return Ok(Status::CoverageStopped);
    }
    let mut classes = std::collections::HashSet::new();
    let mut individuals = BTreeSet::new();
    let mut rooted = false;
    for ax in rows {
        rooted |= diagonals(ax);
        visit_axiom_entities(ax, &mut |e| {
            match e {
                EntityRef::Class(c) => {
                    classes.insert(c.as_str());
                }
                EntityRef::NamedIndividual(i) => {
                    individuals.insert(i);
                }
                // It takes the rooted rules as a named one does, and it has no row.
                EntityRef::AnonymousIndividual => rooted = true,
                _ => {}
            }
            Ok::<(), Error>(())
        })?;
    }
    rooted |= !individuals.is_empty();
    let whole = rooted || low.consistency == Consistency::Unknown;
    if low.complete && !rooted {
        out.taxonomy = Some(low.taxonomy.clone());
        return Ok(Status::Unneeded);
    }
    let private = certified::private_limits(limits);
    let admitted = Arc::new(AtomicUsize::new(held));
    let session = Session {
        limits: &private,
        admitted: &admitted,
        peak: Cell::new(out.peak),
        held,
        defer: Cell::new(false),
    };
    let accept = |used: usize| session.accept(held.saturating_add(used));
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits: &private,
        work: Cell::new(0),
    };
    let mut left = allowance;
    let answer = settle_open(
        rows,
        &classes,
        &individuals.into_iter().collect::<Vec<_>>(),
        whole,
        blocking,
        &mut left,
        held,
        &session,
        &s,
        out,
    );
    out.tableau_work = allowance - left;
    out.scan_work = s.work.get();
    out.peak = session.peak.get();
    match answer {
        Ok(Status::Undecided) => Ok(why_undecided(out, left)),
        Ok(status) => Ok(status),
        Err(Error::Memory { .. }) => Ok(Status::Memory),
        Err(Error::Cancelled | Error::Timeout) => Ok(Status::CallerStop),
        Err(e) => Err(e),
    }
}

/// The bound that a settlement without a verdict reached, with `left` steps to go. A graph
/// that reached a bound of its own need not be the last one, since a test can have a second
/// attempt, so those reasons come after the ones that end the whole call.
fn why_undecided(out: &Settlement, left: usize) -> Status {
    let [nodes, depth, refused] = out.measured.ends;
    match () {
        () if left == 0 => Status::StepBound,
        () if out.scan_work >= ROW_WORK => Status::ScanBound,
        () if refused > 0 => Status::Refused,
        () if depth > 0 => Status::DepthBound,
        () if nodes > 0 => Status::NodeBound,
        () => Status::Undecided,
    }
}

#[allow(clippy::too_many_arguments)]
fn settle_open(
    rows: &[&K],
    known: &std::collections::HashSet<&str>,
    individuals: &[&NamedIndividual],
    whole: bool,
    blocking: usize,
    work: &mut usize,
    held: usize,
    session: &Session<'_>,
    s: &Scratch<'_>,
    out: &mut Settlement,
) -> Result<Status, Error> {
    let start = Instant::now();
    let tax = &out.lower.taxonomy;
    let Some(lower) = closure(tax, false, s)? else {
        return Ok(Status::RowBound);
    };
    // One class for each open node. The row of `owl:Thing` is asked for as well, since a
    // left out axiom that reaches any class can also reach every element.
    let mut nodes = std::collections::HashSet::new();
    let mut seed: Vec<&Class> = Vec::new();
    for c in &out.lower.incomplete {
        if matches!(
            c.as_str(),
            crate::vocab::OWL_THING | crate::vocab::OWL_NOTHING
        ) {
            continue;
        }
        let Some(node) = tax.node_of(c) else {
            return Ok(Status::NoSeed);
        };
        if node as u32 == lower.bottom || node as u32 == lower.top || !nodes.insert(node) {
            continue;
        }
        if !known.contains(c.as_str()) {
            return Ok(Status::NoSeed);
        }
        seed.push(c);
    }
    out.open = out.lower.incomplete.len();
    out.closure = start.elapsed();
    let question = Question {
        module: rows,
        low: tax,
        rows: &lower,
        seed: &seed,
        top: true,
        whole: whole.then_some(individuals),
        blocking,
    };
    let pool = ParallelAdmit::new(session, held);
    out.workers = pool.threads;
    let par = (pool.threads > 1).then_some(&pool);
    let settled = settle_measured(&question, work, par, &mut out.measured, s);
    pool.sync_peak(session);
    let proved = match settled? {
        Settled::Outside => return Ok(Status::Outside),
        Settled::Declined => return Ok(Status::Undecided),
        Settled::Inconsistent => return Ok(Status::Inconsistent),
        Settled::Proved(proved) => proved,
    };
    let start = Instant::now();
    // A caller that stops between the search and the answer gets no answer.
    poll(s.limits)?;
    let rebuilt = publish::rebuild(tax, &proved, session, held, s)?;
    out.rebuild = start.elapsed();
    let Some(rebuilt) = rebuilt else {
        return Ok(Status::RowBound);
    };
    out.taxonomy = Some(rebuilt);
    Ok(if whole { Status::Whole } else { Status::Open })
}

/// The lines that `examples/el_classify.rs` writes for a taxonomy, which the comparisons
/// in `scripts/elk-compare` read.
fn lines(t: &Taxonomy) -> Vec<String> {
    let mut lines = Vec::new();
    for n in t.nodes() {
        let Some(first) = n.classes.first() else {
            continue;
        };
        let names: Vec<&str> = n.classes.iter().map(|c| c.as_str()).collect();
        lines.push(format!("EQ {}", names.join(" ")));
        for &p in &n.parents {
            lines.push(format!(
                "SUB {} {}",
                first.as_str(),
                t.node(p).classes[0].as_str()
            ));
        }
    }
    lines.sort();
    lines
}

fn quiet() -> Limits {
    Limits {
        threads: 1,
        ..Limits::default()
    }
}

fn settle_body(body: &str, limits: &Limits, work: usize) -> Settlement {
    let axioms = fixture(body);
    let rows: Vec<&K> = axioms
        .iter()
        .map(|a| &a.kind)
        .filter(|k| logical(k))
        .collect();
    settle(&rows, limits, 2, work, false).unwrap()
}

fn fixture(body: &str) -> Vec<Axiom> {
    let text = format!(
        "Prefix(:=<urn:t:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology({body})"
    );
    let doc = crate::ofn_read::parse(&text).unwrap();
    doc.axioms.into_iter().collect()
}

fn below(t: &Taxonomy, a: &str, b: &str) -> bool {
    let node = |n: &str| {
        let iri = match n {
            "Nothing" => crate::vocab::OWL_NOTHING.to_string(),
            n => format!("urn:t:{n}"),
        };
        t.node_of_iri(&iri).unwrap()
    };
    let (a, b) = (node(a), node(b));
    a == b || t.ancestors(a).contains(&b)
}

/// A maximum merges two successors, which the uncounted run does not see.
const BY_A_MAXIMUM: &str = "SubClassOf(:A ObjectIntersectionOf(ObjectSomeValuesFrom(:r :B)
        ObjectSomeValuesFrom(:r :C) ObjectMaxCardinality(1 :r)))
    SubClassOf(:A ObjectUnionOf(:P :Q))
    SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :C)) :Both)";

#[test]
fn a_subsumption_by_a_maximum_is_settled() {
    let found = settle_body(BY_A_MAXIMUM, &quiet(), tableau::WORK);
    assert_eq!(found.status, Status::Open);
    assert!(found.excluded > 0);
    assert!(!below(&found.lower.taxonomy, "A", "Both"));
    let tax = found.taxonomy.unwrap();
    assert!(below(&tax, "A", "Both"));
    assert!(!below(&tax, "A", "P"));
    assert!(!below(&tax, "Both", "A"));
    assert!(found.measured.tests > 0);
}

#[test]
fn equal_open_classes_are_one_seed_and_one_answer() {
    let body = format!("{BY_A_MAXIMUM} EquivalentClasses(:A :A2) EquivalentClasses(:A2 :A3)");
    let one = settle_body(BY_A_MAXIMUM, &quiet(), tableau::WORK);
    let found = settle_body(&body, &quiet(), tableau::WORK);
    assert_eq!(found.status, Status::Open);
    assert!(found.open >= 3);
    assert!(found.measured.tests <= one.measured.tests + 2);
    let tax = found.taxonomy.unwrap();
    for name in ["A", "A2", "A3"] {
        assert!(below(&tax, name, "Both"));
        assert!(below(&tax, name, "A2"));
    }
}

#[test]
fn a_class_that_a_maximum_empties_goes_to_the_bottom() {
    let body = format!(
        "{BY_A_MAXIMUM} DisjointClasses(:B :C) SubClassOf(:D ObjectSomeValuesFrom(:s :A))
         SubClassOf(:E :D) SubClassOf(:F ObjectSomeValuesFrom(:s :B))"
    );
    let found = settle_body(&body, &quiet(), tableau::WORK);
    assert_eq!(found.status, Status::Open);
    let tax = found.taxonomy.unwrap();
    for name in ["A", "D", "E"] {
        assert!(below(&tax, name, "Nothing"), "{name}");
    }
    assert!(!below(&tax, "F", "Nothing"));
}

#[test]
fn a_whole_domain_that_a_maximum_narrows_is_settled() {
    let body = "SubClassOf(owl:Thing ObjectIntersectionOf(ObjectSomeValuesFrom(:r :B)
            ObjectSomeValuesFrom(:r :C) ObjectMaxCardinality(1 :r) ObjectUnionOf(:P :Q)))
        SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :C)) :Every)";
    let found = settle_body(body, &quiet(), tableau::WORK);
    assert!(found.status.answers(), "{:?}", found.status);
    let tax = found.taxonomy.unwrap();
    for name in ["B", "C", "P", "Q"] {
        assert!(below(&tax, name, "Every"));
    }
}

#[test]
fn an_unknown_consistency_is_settled_as_a_whole() {
    let body = "SubClassOf(owl:Thing ObjectIntersectionOf(ObjectSomeValuesFrom(:r :B)
            ObjectSomeValuesFrom(:r :C) ObjectMaxCardinality(1 :r) ObjectUnionOf(:P :Q)))
        DisjointClasses(:B :C)";
    let found = settle_body(body, &quiet(), tableau::WORK);
    assert_eq!(found.lower.consistency, Consistency::Unknown);
    assert_eq!(found.status, Status::Inconsistent);
    let named = format!(
        "ClassAssertion(:A :a) {BY_A_MAXIMUM} DisjointClasses(:B :C) SubClassOf(:X ObjectUnionOf(:P :A))"
    );
    assert_eq!(
        settle_body(&named, &quiet(), tableau::WORK).status,
        Status::Inconsistent
    );
}

#[test]
fn an_input_that_was_not_read_in_full_is_declined() {
    let axioms = fixture(BY_A_MAXIMUM);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let found = settle(&rows, &quiet(), 2, tableau::WORK, true).unwrap();
    assert_eq!(found.status, Status::Partial);
    assert!(found.taxonomy.is_none());
    assert_eq!(found.measured.tests, 0);
}

#[test]
fn an_unrelated_gap_leaves_other_classes_alone() {
    let body = format!(
        "{BY_A_MAXIMUM} SubClassOf(:U ObjectUnionOf(:V :W)) SubClassOf(:V :T) SubClassOf(:W :T)"
    );
    let found = settle_body(&body, &quiet(), tableau::WORK);
    assert_eq!(found.status, Status::Open);
    let open: Vec<&str> = found.lower.incomplete.iter().map(|c| c.as_str()).collect();
    assert!(open.contains(&"urn:t:A"));
    assert!(!open.contains(&"urn:t:U"));
    assert!(below(&found.taxonomy.unwrap(), "U", "T"));
}

#[test]
fn a_rooted_answer_without_open_classes_is_settled_as_a_whole() {
    let body = "ClassAssertion(:A :a) SubClassOf(:A ObjectUnionOf(:P :Q)) SubClassOf(:P :Z)
        SubClassOf(:Q :Z) SubClassOf(:X ObjectHasValue(:r :a))
        SubClassOf(ObjectSomeValuesFrom(:r :Z) :W)";
    let found = settle_body(body, &quiet(), tableau::WORK);
    assert!(found.lower.incomplete.is_empty());
    assert_eq!(found.status, Status::Whole);
    assert!(found.measured.tests > 0);
    let tax = found.taxonomy.unwrap();
    assert!(below(&tax, "X", "W"));
    assert!(!below(&tax, "W", "X"));
}

#[test]
fn an_anonymous_individual_roots_the_module() {
    let body = |i: &str| {
        format!(
            "ClassAssertion(:A {i}) SubClassOf(:A ObjectUnionOf(:P :Q)) SubClassOf(:P :Z)
             SubClassOf(:Q :Z) SubClassOf(:X ObjectSomeValuesFrom(:r :A))
             SubClassOf(ObjectSomeValuesFrom(:r :Z) :W)"
        )
    };
    let named = settle_body(&body(":a"), &quiet(), tableau::WORK);
    let found = settle_body(&body("_:a"), &quiet(), tableau::WORK);
    for found in [named, found] {
        assert_eq!(found.status, Status::Whole);
        assert!(found.measured.tests > 0);
        let tax = found.taxonomy.unwrap();
        assert!(below(&tax, "X", "W"));
        assert!(!below(&tax, "W", "X"));
    }
}

#[test]
fn a_decline_names_the_bound_that_ran_out() {
    let mut out = settle_body(BY_A_MAXIMUM, &quiet(), 64);
    assert_eq!(out.status, Status::StepBound);
    out.scan_work = 0;
    out.measured.ends = [0; 3];
    assert_eq!(why_undecided(&out, 0), Status::StepBound);
    assert_eq!(why_undecided(&out, 1), Status::Undecided);
    out.measured.ends = [1, 0, 0];
    assert_eq!(why_undecided(&out, 1), Status::NodeBound);
    out.measured.ends = [1, 1, 0];
    assert_eq!(why_undecided(&out, 1), Status::DepthBound);
    out.measured.ends = [1, 1, 1];
    assert_eq!(why_undecided(&out, 1), Status::Refused);
    out.scan_work = ROW_WORK;
    assert_eq!(why_undecided(&out, 1), Status::ScanBound);
}

#[test]
fn a_module_outside_the_tableau_is_declined() {
    // A maximum over a property with a chain is outside OWL 2 DL.
    let body = format!("{BY_A_MAXIMUM} SubObjectPropertyOf(ObjectPropertyChain(:s :t) :r)");
    let found = settle_body(&body, &quiet(), tableau::WORK);
    assert_eq!(found.status, Status::Outside);
    assert!(found.taxonomy.is_none());
}

#[test]
fn a_bound_that_ends_after_a_row_gives_no_answer() {
    let mut body = String::new();
    for i in 0..6 {
        let one = BY_A_MAXIMUM
            .replace(":A", &format!(":A{i}"))
            .replace(":Both", &format!(":Both{i}"));
        write!(body, " {one}").unwrap();
    }
    let whole = settle_body(&body, &quiet(), tableau::WORK);
    assert_eq!(whole.status, Status::Open);
    let first = settle_body(BY_A_MAXIMUM, &quiet(), tableau::WORK);
    let bound = first.tableau_work + (whole.tableau_work - first.tableau_work) / 2;
    let short = settle_body(&body, &quiet(), bound);
    assert_eq!(short.status, Status::StepBound);
    assert!(short.taxonomy.is_none(), "a part of the rows is no answer");
    assert!(short.tableau_work <= bound);
}

#[test]
fn a_stopped_caller_gets_no_answer() {
    let polls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&polls);
    let watched = Limits {
        cancelled: Some(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..quiet()
    };
    let axioms = fixture(BY_A_MAXIMUM);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let run = |limits: &Limits| settle(&rows, limits, 2, tableau::WORK, false);
    assert_eq!(run(&watched).unwrap().status, Status::Open);
    let all = polls.load(Ordering::Relaxed);
    let mut late = 0;
    for stop_at in 1..=all {
        let seen = AtomicUsize::new(0);
        let limits = Limits {
            cancelled: Some(Arc::new(move || {
                seen.fetch_add(1, Ordering::Relaxed) + 1 >= stop_at
            })),
            ..quiet()
        };
        match run(&limits) {
            Err(Error::Cancelled) => {}
            Ok(found) => {
                assert!(
                    matches!(found.status, Status::CallerStop | Status::CoverageStopped),
                    "{:?} at poll {stop_at} of {all}",
                    found.status
                );
                assert!(found.taxonomy.is_none());
                late += usize::from(found.status == Status::CallerStop);
            }
            Err(e) => panic!("{e}"),
        }
    }
    assert!(late > 0, "some stops fall into the settlement");
}

#[test]
fn an_input_without_counting_takes_no_test() {
    for body in [
        "SubClassOf(:A :B) SubClassOf(:B ObjectSomeValuesFrom(:r :C))",
        "SubClassOf(:A ObjectSomeValuesFrom(:r :B)) SubClassOf(:B ObjectAllValuesFrom(ObjectInverseOf(:r) :C))",
        "SubClassOf(:A ObjectUnionOf(:P :Q)) SubClassOf(:P :Z) SubClassOf(:Q :Z)",
    ] {
        let axioms = fixture(body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        let found = settle(&rows, &quiet(), 2, tableau::WORK, false).unwrap();
        assert_eq!(found.status, Status::Unneeded, "{body}");
        assert_eq!(found.measured.tests, 0);
        assert_eq!(found.tableau_work, 0);
        let alone = Saturation::new()
            .classify(&rows, None, &uncounted(&quiet()))
            .unwrap();
        assert_eq!(alone.stats.conclusions, found.lower.stats.conclusions);
        assert_eq!(alone.stats.dl_work, found.lower.stats.dl_work);
    }
}

fn var(name: &str, or: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| or.to_string())
}

/// The probe over the files of a manifest, whose lines give a name, a size in bytes and a
/// path, with tabs between them. It writes one JSON line for each run and the taxonomy of
/// each arm's first round. `mise run bench:f24-settlement` runs it.
#[test]
#[ignore = "a release measurement over files that the repository does not hold"]
fn f24_settlement_probe() {
    let manifest = std::fs::read_to_string(var("F24_PROBE_MANIFEST", "")).expect("a manifest");
    let dir = std::path::PathBuf::from(var("F24_PROBE_OUT", ""));
    std::fs::create_dir_all(dir.join("taxonomies")).expect("an output directory");
    let rounds: usize = var("F24_PROBE_ROUNDS", "3").parse().unwrap();
    let seconds: u64 = var("F24_PROBE_SECONDS", "120").parse().unwrap();
    let threads = var("F24_PROBE_THREADS", "1,4");
    let strategies = var("F24_PROBE_STRATEGIES", "cautious,eager");
    // U and B run without counting, alone and with the other solvers. S2 settles after U
    // with the blocking of a release, S1 and S0 with less of it. D is the default.
    let arms = var("F24_PROBE_ARMS", "U,S2,D,B,S1,S0");
    let arms: Vec<&str> = arms.split(',').collect();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("runs.jsonl"))
        .unwrap();
    let mut names = BTreeSet::new();
    for line in manifest.lines().filter(|l| !l.is_empty()) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, size, path] = fields[..] else {
            panic!("a line of the manifest is {line:?}");
        };
        assert!(names.insert(name), "{name} is in the manifest twice");
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert_eq!(text.len().to_string(), size, "{path} is another file");
        let doc = crate::ofn_read::parse_parallel_with_options(
            &text,
            4,
            crate::ofn_read::ParseOptions {
                skip_annotations: true,
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("{path}: {e}"));
        drop(text);
        let axioms: Vec<Axiom> = doc.axioms.into_iter().collect();
        for threads in threads.split(',') {
            for strategy in strategies.split(',') {
                for round in 0..rounds {
                    for turn in 0..arms.len() {
                        let arm = arms[(turn + round) % arms.len()];
                        let mut limits = Limits {
                            threads: threads.parse().unwrap(),
                            bounds: true,
                            expansion: match strategy {
                                "eager" => Expansion::Eager,
                                _ => Expansion::Cautious,
                            },
                            ..Limits::default()
                        };
                        limits.deadline = Some(Instant::now() + Duration::from_secs(seconds));
                        let mut row = run_arm(arm, &axioms, &limits, doc.rules > 0, |tax| {
                            if round == 0 {
                                let file = format!("{name}.{arm}.{threads}.{strategy}.txt");
                                let body = lines(tax).join("\n") + "\n";
                                std::fs::write(dir.join("taxonomies").join(file), body).unwrap();
                            }
                        });
                        row["file"] = name.into();
                        row["threads"] = threads.into();
                        row["strategy"] = strategy.into();
                        row["round"] = round.into();
                        std::io::Write::write_all(&mut log, format!("{row}\n").as_bytes()).unwrap();
                    }
                }
            }
        }
        println!("{name}");
    }
}

fn run_arm(
    arm: &str,
    axioms: &[Axiom],
    limits: &Limits,
    dropped: bool,
    write: impl Fn(&Taxonomy),
) -> serde_json::Value {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let start = Instant::now();
    let rows: Vec<&K> = axioms
        .iter()
        .map(|a| &a.kind)
        .filter(|k| logical(k))
        .collect();
    let describe = |c: &Classification| {
        let s = &c.stats;
        serde_json::json!({
            "consistency": format!("{:?}", c.consistency),
            "complete": c.complete,
            "incomplete": c.incomplete.len(),
            "tier": s.tier.as_str(),
            "clauses": s.clauses,
            "dlWork": s.dl_work,
            "dlOverBudget": s.dl_over_budget,
            "dlAttemptOver": s.dl_attempt_over,
            "dlCountingOver": s.dl_counting_over,
            "dlRootedOver": s.dl_rooted_over,
            "hornOverBudget": s.horn_over_budget,
            "boundsRuns": s.bounds_runs,
            "boundsTableau": s.bounds_tableau,
            "boundsCertified": s.bounds_certified,
            "hybridCertified": s.hybrid_certified,
            "coverageOver": s.coverage_over,
            "coverageStopped": s.coverage_stopped,
            "coverageMs": ms(s.coverage),
            "peakBytes": s.peak_memory,
        })
    };
    if let Some(blocking) = arm.strip_prefix('S') {
        let blocking = blocking.parse().unwrap();
        let found = match settle(&rows, limits, blocking, tableau::WORK, dropped) {
            Ok(found) => found,
            Err(e) => {
                return serde_json::json!({
                    "arm": arm, "ms": ms(start.elapsed()), "status": format!("{e}"),
                });
            }
        };
        let total = start.elapsed();
        if let Some(tax) = &found.taxonomy {
            write(tax);
        }
        let m = &found.measured;
        return serde_json::json!({
            "arm": arm,
            "ms": ms(total),
            "status": format!("{:?}", found.status),
            "answers": found.status.answers(),
            "lower": describe(&found.lower),
            "lowerMs": ms(found.lower_time),
            "closureMs": ms(found.closure),
            "readMs": ms(m.read),
            "searchMs": ms(m.search),
            "rebuildMs": ms(found.rebuild),
            "excluded": found.excluded,
            "open": found.open,
            "tests": m.tests,
            "tableauWork": found.tableau_work,
            "scanWork": found.scan_work,
            "workers": found.workers,
            "peakBytes": found.peak,
            "mergesTried": m.merges_tried,
            "mergesMade": m.merges_made,
            "harvestHits": m.harvest_hits,
            "backjumps": m.backjumps,
            "accepted": m.accepted,
            "rejected": m.rejected,
            "blocks": m.blocks,
            "ends": m.ends,
        });
    }
    let limits = match arm {
        "U" => uncounted(limits),
        "B" => Limits {
            counting: false,
            ..limits.clone()
        },
        "D" => limits.clone(),
        other => panic!("no arm {other}"),
    };
    let mut sat = Saturation::new();
    match sat.classify(&rows, None, &limits) {
        Ok(found) => {
            let total = start.elapsed();
            write(&found.taxonomy);
            serde_json::json!({
                "arm": arm,
                "ms": ms(total),
                "status": "answered",
                "answers": found.complete && !dropped,
                "excluded": sat.excluded().len(),
                "lower": describe(&found),
            })
        }
        Err(e) => serde_json::json!({
            "arm": arm, "ms": ms(start.elapsed()), "status": format!("{e}"),
        }),
    }
}
