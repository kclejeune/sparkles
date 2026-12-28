//! `sparkles ontology` run as the real binary: the summary, the axioms, edits and
//! profile checks of a database, and the check of a file, whose exit status says
//! whether the ontology is in the profiles asked for.

use crate::common::{BIN, run_local as sparkles, stderr as err, stdout as out};

use std::path::Path;
use std::process::{Command, Output};

const DATA: &str = r#"@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:o a owl:Ontology .
:Professor a owl:Class . :Course a owl:Class .
:teaches a owl:ObjectProperty .
:Professor rdfs:subClassOf [ a owl:Restriction ; owl:onProperty :teaches ; owl:someValuesFrom :Course ] .
"#;

#[test]
fn summary_axioms_edit_and_check_a_database() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("onto.ttl"), DATA).unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "onto.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    let o = sparkles(dir, &["graph", "ontology", "summary", "--store", "db"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("ontology:  http://ex.org/o"), "{s}");
    assert!(s.contains("SubClassOf"), "{s}");

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--store",
            "db",
            "--type",
            "SubClassOf",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        out(&o).contains("SubClassOf(:Professor ObjectSomeValuesFrom(:teaches :Course))"),
        "{}",
        out(&o)
    );

    // RL forbids the existential superclass: exit status 1
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "check",
            "--store",
            "db",
            "--profile",
            "el,rl",
        ],
    );
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("OWL 2 EL: conforms"), "{s}");
    assert!(s.contains("OWL 2 RL: 1 violations"), "{s}");

    // remove the axiom and the RL check passes
    let axiom = r#"{"type": "SubClassOf", "subClass": "http://ex.org/Professor",
        "superClass": {"type": "ObjectSomeValuesFrom", "property": "http://ex.org/teaches", "class": "http://ex.org/Course"}}"#;
    std::fs::write(dir.join("remove.json"), axiom).unwrap();
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "edit",
            "--store",
            "db",
            "--remove",
            "remove.json",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["removed"], 1, "{j}");
    assert_eq!(j["deleted"], 4, "{j}");
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "check",
            "--store",
            "db",
            "--profile",
            "rl",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["conforms"], true, "{j}");
}

#[test]
fn check_a_file_offline() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("onto.ttl"), DATA).unwrap();
    let o = sparkles(
        dir,
        &["graph", "ontology", "check", "onto.ttl", "--profile", "all"],
    );
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("OWL 2 DL: conforms"), "{s}");
    assert!(s.contains("OWL 2 QL: conforms"), "{s}");
    // without a header the ontology is outside OWL 2 DL
    std::fs::write(
        dir.join("bare.ttl"),
        DATA.replace(":o a owl:Ontology .", ""),
    )
    .unwrap();
    let o = sparkles(dir, &["graph", "ontology", "check", "bare.ttl"]);
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    assert!(out(&o).contains("§3.1.2"), "{}", out(&o));
    // a strict read leaves the axioms of an undeclared property unmapped
    std::fs::write(
        dir.join("loose.ttl"),
        DATA.replace(":teaches a owl:ObjectProperty .", ""),
    )
    .unwrap();
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "check",
            "loose.ttl",
            "--mode",
            "strict",
        ],
    );
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    assert!(out(&o).contains("maps to no axiom"), "{}", out(&o));
    // a lenient read takes it, and the DL check reports the missing declaration
    let o = sparkles(dir, &["graph", "ontology", "check", "loose.ttl"]);
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    assert!(out(&o).contains("§5.8.1"), "{}", out(&o));
    // a missing target is an error, not a check
    let o = sparkles(dir, &["graph", "ontology", "summary"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(err(&o).contains("--store"), "{}", err(&o));
}

const OFN: &str = "Prefix(:=<http://ex.org/>)
Ontology(<http://ex.org/o>
  Declaration(Class(:Professor))
  Declaration(Class(:Course))
  Declaration(ObjectProperty(:teaches))
  SubClassOf(:Professor ObjectSomeValuesFrom(:teaches :Course))
)
";

#[test]
fn functional_syntax_files_check_and_load() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("onto.ofn"), OFN).unwrap();
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "check",
            "onto.ofn",
            "--profile",
            "el,dl",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("OWL 2 EL: conforms"), "{}", out(&o));
    // the file loads as the triples of its axioms, which read back as the same axioms
    let o = sparkles(dir, &["load", "--create", "--store", "db", "onto.ofn"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--store",
            "db",
            "--type",
            "SubClassOf",
        ],
    );
    assert!(
        out(&o).contains("SubClassOf(:Professor ObjectSomeValuesFrom(:teaches :Course))"),
        "{}",
        out(&o)
    );
    // a syntax error names the file and the position
    std::fs::write(dir.join("bad.ofn"), "Ontology(\n  SubClassOf(:A))").unwrap();
    let o = sparkles(dir, &["graph", "ontology", "check", "bad.ofn"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(
        err(&o).contains("bad.ofn") && err(&o).contains("line 2"),
        "{}",
        err(&o)
    );
}

const EL: &str = "Prefix(:=<http://ex.org/>)
Ontology(<http://ex.org/el>
  Declaration(Class(:Professor))
  Declaration(Class(:Course))
  Declaration(Class(:Teacher))
  Declaration(Class(:Rock))
  Declaration(ObjectProperty(:teaches))
  SubClassOf(:Professor ObjectSomeValuesFrom(:teaches :Course))
  EquivalentClasses(:Teacher ObjectSomeValuesFrom(:teaches :Course))
  SubClassOf(:Rock :Course)
  DisjointClasses(:Rock :Course)
)
";

#[test]
fn classify_a_file_and_a_database() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("el.ofn"), EL).unwrap();
    // an unsatisfiable class: exit status 1, unless allowed
    let o = sparkles(
        dir,
        &["graph", "reason", "classify", "el.ofn", "--format", "text"],
    );
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("error[unsatisfiable]\n  --> ns1:Rock"), "{s}");
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "el.ofn",
            "--allow-unsatisfiable",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("SubClassOf(:Professor :Teacher)"), "{s}");
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "el.ofn",
            "--allow-unsatisfiable",
            "--format",
            "json",
            "--about",
            "http://ex.org/Professor",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["unsatisfiableCount"], 1, "{j}");
    assert!(
        j["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("http://ex.org/Teacher")),
        "{j}"
    );
    // a file classifies without a database, so it takes no target
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "el.ofn",
            "--target",
            "http://ex.org/t",
        ],
    );
    assert_ne!(o.status.code(), Some(0));
    // a database: classify, then write the taxonomy to a named graph
    let o = sparkles(dir, &["load", "--create", "--store", "db", "el.ofn"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "--store",
            "db",
            "--allow-unsatisfiable",
            "--target",
            "http://ex.org/taxonomy",
            "--message",
            "classified",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["written"]["committed"], true, "{j}");
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--store",
            "db",
            "--graph",
            "http://ex.org/taxonomy",
            "--type",
            "SubClassOf",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        out(&o).contains("SubClassOf(:Professor :Teacher)"),
        "{}",
        out(&o)
    );
}

/// Item 603's cases in functional-style syntax, as the `sparkles` crate's tests write
/// them: a classification that the disjunctive rules take, long enough that a deadline
/// stops it part way.
fn cases(n: usize, inconsistent: bool) -> String {
    let mut s = String::from(
        "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n",
    );
    for i in 0..n {
        let (b, d) = ((7 * i + 3) % n, (13 * i + 5) % n);
        s.push_str(&format!(
            "SubClassOf(:C{i} ObjectUnionOf(:B{i} :E{i}))
             SubClassOf(:B{i} :K{i}) SubClassOf(:B{i} :C{b}) SubClassOf(:E{i} :K{i})
             SubClassOf(:K{i} ObjectSomeValuesFrom(:r :C{d}))
             SubClassOf(:E{i} ObjectAllValuesFrom(ObjectInverseOf(:r) :F{d}))
             SubClassOf(ObjectSomeValuesFrom(:r :F{i}) :G{b})\n"
        ));
    }
    if inconsistent {
        s.push_str(
            "SubClassOf(owl:Thing ObjectSomeValuesFrom(:s ObjectUnionOf(:N1 :N2)))
             SubClassOf(:N1 owl:Nothing) SubClassOf(:N2 :N3) DisjointClasses(:N3 :N2)\n",
        );
    }
    s.push_str(")\n");
    s
}

/// Classifies the cases with `--partial` under deadlines that find the saturation, checks
/// each answer and its exit status, and returns the partial answers' consistencies. The
/// deadlines rise by 8 percent from 2 ms until one of them gives an answer instead of a
/// timeout, which has run out in the saturation, since that is the first part of a run
/// that can stop with an answer. The step may be longer than the saturation, so the
/// milliseconds between the last timeout and that answer are halved until they are one
/// apart. The deadlines go on until twenty have answered. A ladder fixed from the time of
/// a full run misses a saturation of some milliseconds on a loaded machine. The command
/// has no memory budget to stop a run at a fixed place, so the deadline decides.
fn partial_on_the_command_line(inconsistent: bool) -> Vec<String> {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("dl.ofn"), cases(300, inconsistent)).unwrap();
    let args = [
        "graph",
        "reason",
        "classify",
        "dl.ofn",
        "--threads",
        "1",
        "--format",
        "json",
    ];
    let o = sparkles(dir, &args);
    let full: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        o.status.code(),
        Some(if inconsistent { 1 } else { 0 }),
        "{}",
        err(&o)
    );
    assert_eq!(full["partial"], false, "{full}");
    assert_eq!(full["tier"], "disjunctive", "{full}");
    let want = if inconsistent {
        "inconsistent"
    } else {
        "consistent"
    };
    assert_eq!(full["consistency"], want, "{full}");
    let s = &full["stats"];
    let took = (s["indexMs"].as_f64().unwrap()
        + s["saturationMs"].as_f64().unwrap()
        + s["taxonomyMs"].as_f64().unwrap())
        / 1000.0;
    let limit = ((took * 20000.0) as u64).max(2000);
    let seen = std::cell::RefCell::new(Vec::new());
    let answered = std::cell::Cell::new(0);
    // whether the command answered under a deadline of `ms` milliseconds
    let run = |ms: u64| -> bool {
        let t = format!("{}", ms as f64 / 1000.0);
        let o = sparkles(dir, &[&args[..], &["--partial", "--timeout", &t]].concat());
        let Ok(j) = serde_json::from_slice::<serde_json::Value>(&o.stdout) else {
            // a stop before the saturation fails as before
            assert_eq!(o.status.code(), Some(1), "{}", err(&o));
            return false;
        };
        answered.set(answered.get() + 1);
        assert_eq!(j["classes"], full["classes"], "{j}");
        let clean = j["consistent"] == true && j["unsatisfiableCount"] == 0;
        if j["partial"] == false {
            if j["stats"]["coverageStopped"] == true {
                assert_eq!(j["complete"], false, "{j}");
                assert_eq!(j["consistency"], "unknown", "{j}");
                assert_eq!(
                    o.status.code(),
                    Some(if clean { 0 } else { 1 }),
                    "{}",
                    err(&o)
                );
                assert!(err(&o).contains("incomplete answer"), "{}", err(&o));
                return true;
            }
            assert_eq!(j["complete"], true, "{j}");
            assert_eq!(
                o.status.code(),
                Some(if clean { 0 } else { 1 }),
                "{}",
                err(&o)
            );
            return true;
        }
        assert_eq!(
            j["complete"], false,
            "a partial answer is presented as complete: {j}"
        );
        assert_eq!(
            o.status.code(),
            Some(if clean { 2 } else { 1 }),
            "{}",
            err(&o)
        );
        assert!(err(&o).contains("partial answer"), "{}", err(&o));
        let c = j["consistency"].as_str().unwrap().to_string();
        assert!(c == want || c == "unknown", "{j}");
        assert_eq!(
            j["incompleteCount"].as_u64(),
            Some(j["incomplete"].as_array().unwrap().len() as u64),
            "{j}"
        );
        seen.borrow_mut().push(c);
        true
    };
    let after = |ms: u64| ms + (ms * 8 / 100).max(1);
    let (mut lo, mut ms) = (0, 2);
    while ms < limit && !run(ms) {
        lo = ms;
        ms = after(ms);
    }
    let mut hi = ms;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if run(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    while answered.get() < 20 && ms < limit {
        ms = after(ms);
        run(ms);
    }
    seen.into_inner()
}

#[test]
fn classify_answers_in_part_under_a_deadline() {
    assert!(
        !partial_on_the_command_line(false).is_empty(),
        "no deadline gave a partial answer"
    );
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("dl.ofn"), cases(3, false)).unwrap();
    // a functional-style answer, a write and a chain cannot say that they are partial
    for extra in [
        &["--format", "ofn"][..],
        &["--format", "json", "--target", "http://ex.org/t"][..],
        &["--format", "json", "relax"][..],
    ] {
        let o = sparkles(
            dir,
            &[
                &["graph", "reason", "classify", "dl.ofn", "--partial"][..],
                extra,
            ]
            .concat(),
        );
        assert_ne!(o.status.code(), Some(0), "{extra:?}");
    }
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "dl.ofn",
            "--expansion",
            "greedy",
        ],
    );
    assert_ne!(o.status.code(), Some(0));
    // a run that finishes is complete, with either strategy, and its text says so
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "dl.ofn",
            "--partial",
            "--expansion",
            "eager",
            "--format",
            "text",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(out(&o).starts_with("consistent:"), "{}", out(&o));
    assert!(out(&o).contains("full disjunctive run on "), "{}", out(&o));
    assert!(!out(&o).contains("partial"), "{}", out(&o));

    // A stopped partial run in `--format text` prints `partial:`, the tier, and `incomplete`.
    let big = dir.join("dl-big.ofn");
    std::fs::write(
        &big,
        cases(if cfg!(debug_assertions) { 120 } else { 400 }, false),
    )
    .unwrap();
    let full = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "dl-big.ofn",
            "--threads",
            "1",
            "--format",
            "json",
        ],
    );
    assert_eq!(full.status.code(), Some(0), "{}", err(&full));
    let fj: serde_json::Value = serde_json::from_slice(&full.stdout).unwrap();
    let s = &fj["stats"];
    let took = (s["indexMs"].as_f64().unwrap()
        + s["saturationMs"].as_f64().unwrap()
        + s["taxonomyMs"].as_f64().unwrap())
        / 1000.0;
    let limit = ((took * 20000.0) as u64).max(2000);
    let saw_partial_text = std::cell::Cell::new(false);
    let answered = std::cell::Cell::new(0usize);
    let run_text = |ms: u64| -> bool {
        let timeout = format!("{}", ms as f64 / 1000.0);
        let o = sparkles(
            dir,
            &[
                "graph",
                "reason",
                "classify",
                "dl-big.ofn",
                "--partial",
                "--threads",
                "1",
                "--timeout",
                &timeout,
                "--about",
                "http://ex.org/C0",
                "--format",
                "text",
            ],
        );
        if o.status.code() == Some(2) {
            let text = out(&o);
            assert!(text.contains("partial:"), "{text}");
            assert!(text.contains("incomplete "), "{text}");
            assert!(text.contains("disjunctive run on "), "{text}");
            if text.contains("incomplete http://ex.org/C0") {
                assert!(
                    text.contains("  incomplete   yes (superclasses may be missing)"),
                    "{text}"
                );
            }
            answered.set(answered.get() + 1);
            saw_partial_text.set(true);
            return true;
        }
        if o.status.code() == Some(0) {
            answered.set(answered.get() + 1);
            return true;
        }
        false
    };
    let after = |ms: u64| ms + (ms * 8 / 100).max(1);
    let (mut lo, mut ms) = (0u64, 2u64);
    while ms < limit && !run_text(ms) {
        lo = ms;
        ms = after(ms);
    }
    let mut hi = ms;
    while hi - lo > 1 && !saw_partial_text.get() {
        let mid = (lo + hi) / 2;
        if run_text(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    while !saw_partial_text.get() && answered.get() < 20 && ms < limit {
        ms = after(ms);
        run_text(ms);
    }
    assert!(
        saw_partial_text.get(),
        "no deadline gave a partial --format text answer"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeadlineProbe {
    TimedOut,
    Partial,
    Complete,
}

struct PartialDeadlineSearch<F> {
    limit: u64,
    trace: Vec<(u64, DeadlineProbe)>,
    run_probe: F,
}

impl<F: FnMut(u64) -> DeadlineProbe> PartialDeadlineSearch<F> {
    fn probe(&mut self, ms: u64) -> DeadlineProbe {
        let outcome = (self.run_probe)(ms);
        self.trace.push((ms, outcome));
        outcome
    }

    fn grow_from(&mut self, start_ms: u64) -> (bool, Option<u64>) {
        let mut ms = start_ms.max(1);
        while ms < self.limit {
            ms = ms.saturating_add((ms / 2).max(1)).min(self.limit);
            match self.probe(ms) {
                DeadlineProbe::Partial => return (true, None),
                DeadlineProbe::Complete => return (false, Some(ms)),
                DeadlineProbe::TimedOut => {}
            }
        }
        (false, None)
    }

    // Sweep `(lo_bound, hi_bound)` by halving down toward `lo_bound` without stopping
    // on timeouts (so a post-saturation taxonomy timeout cannot trap the search above
    // the saturation window), then probe in dyadic order, refine near `hi`, and retry
    // the boundary against transient jitter.
    fn sweep_bracket(&mut self, lo_bound: u64, hi_bound: u64, pass_start: usize) -> (bool, u64) {
        let mut hi = hi_bound;
        let mut offset = hi.saturating_sub(lo_bound);
        while offset > 1 {
            offset /= 2;
            let ms = lo_bound + offset;
            if ms >= hi
                || self.trace[pass_start..]
                    .iter()
                    .any(|&(tried, _)| tried == ms)
            {
                continue;
            }
            match self.probe(ms) {
                DeadlineProbe::Partial => return (true, hi),
                DeadlineProbe::Complete => hi = hi.min(ms),
                DeadlineProbe::TimedOut => {}
            }
        }
        let span = hi.saturating_sub(lo_bound);
        let mut denom = 2u64;
        while denom <= 32 && denom < span.saturating_mul(2) {
            let mut num = 1u64;
            while num < denom {
                let ms = lo_bound + ((span as u128 * num as u128) / denom as u128) as u64;
                num += 2;
                if ms <= lo_bound
                    || ms >= hi
                    || self.trace[pass_start..]
                        .iter()
                        .any(|&(tried, _)| tried == ms)
                {
                    continue;
                }
                match self.probe(ms) {
                    DeadlineProbe::Partial => return (true, hi),
                    DeadlineProbe::Complete => hi = hi.min(ms),
                    DeadlineProbe::TimedOut => {}
                }
            }
            denom *= 2;
        }
        let mut lo = self.trace[pass_start..]
            .iter()
            .filter(|&&(tried, outcome)| {
                outcome == DeadlineProbe::TimedOut && tried >= lo_bound && tried < hi
            })
            .map(|&(tried, _)| tried)
            .max()
            .unwrap_or(lo_bound);
        while hi > lo + 1 {
            let mid = lo + (hi - lo) / 2;
            match self.probe(mid) {
                DeadlineProbe::Partial => return (true, hi),
                DeadlineProbe::Complete => hi = mid,
                DeadlineProbe::TimedOut => lo = mid,
            }
        }
        for retry in [hi.saturating_sub(1).max(lo_bound.max(1)), hi.max(1)] {
            if self.probe(retry) == DeadlineProbe::Partial {
                return (true, hi);
            }
        }
        (false, hi)
    }

    // Sweep `(lo_bound, hi_bound)`, allowing one bounded revisit of
    // `(refined_hi, hi_bound)` if a fast outlier tightened the cap below `hi_bound`
    // and then timed out on its boundary retry.
    fn sweep_range(
        &mut self,
        lo_bound: u64,
        hi_bound: u64,
        first_pass_start: usize,
    ) -> (bool, u64) {
        let mut cur_lo = lo_bound;
        let mut pass_start = first_pass_start;
        let mut last_hi = hi_bound;
        for _ in 0..2 {
            let (found, refined_hi) = self.sweep_bracket(cur_lo, hi_bound, pass_start);
            if found {
                return (true, refined_hi);
            }
            last_hi = refined_hi;
            let boundary_timed_out = self
                .trace
                .last()
                .is_some_and(|&(_, outcome)| outcome == DeadlineProbe::TimedOut);
            if !boundary_timed_out || refined_hi <= cur_lo || refined_hi >= hi_bound {
                break;
            }
            cur_lo = refined_hi;
            pass_start = self.trace.len();
        }
        (false, last_hi)
    }

    // Advance the upward growth cursor monotonically past the completed bracket
    // endpoint; when growth timed out all the way to `limit`, advance to any
    // strictly higher sweep cap below `limit` so recovery can continue toward `limit`.
    fn next_growth_hi(&self, prev_hi: u64, complete_hi: Option<u64>, refined_hi: u64) -> u64 {
        if let Some(hi) = complete_hi {
            hi
        } else if refined_hi > prev_hi && refined_hi < self.limit {
            refined_hi
        } else {
            self.limit
        }
    }

    fn run(mut self, index_ms: f64, sat_ms: f64) -> (bool, Vec<(u64, DeadlineProbe)>) {
        let mut saw_partial = false;
        let mut hi_complete: Option<u64> = None;

        // Seed probes directly inside the measured saturation window. A deadline that
        // expires during post-saturation taxonomy also returns `DeadlineProbe::TimedOut`, so
        // timeouts never prune smaller deadlines. Keep trying remaining calibrated seeds
        // even after `DeadlineProbe::Complete`, since a single unusually fast process invocation
        // can complete below the ordinary partial window.
        for frac in [0.25, 0.50, 0.12, 0.70, 0.06] {
            let ms = (index_ms + sat_ms * frac).round().max(1.0) as u64;
            if self.trace.iter().any(|&(tried, _)| tried == ms) {
                continue;
            }
            match self.probe(ms) {
                DeadlineProbe::Partial => {
                    saw_partial = true;
                    break;
                }
                DeadlineProbe::Complete => {
                    hi_complete = Some(hi_complete.map_or(ms, |h| h.min(ms)));
                }
                DeadlineProbe::TimedOut => {}
            }
        }

        // Adaptive fallback if machine speed shifted sharply relative to calibration.
        // First bracket an upper bound if every seed timed out.
        if !saw_partial && hi_complete.is_none() {
            let start = self
                .trace
                .iter()
                .map(|&(tried, _)| tried)
                .max()
                .unwrap_or(1);
            let (found, complete_at) = self.grow_from(start);
            saw_partial = found;
            hi_complete = complete_at;
        }
        let mut phase3_hi = hi_complete.unwrap_or(self.limit);
        if !saw_partial {
            let (found, refined_hi) = self.sweep_range(0, phase3_hi, 0);
            saw_partial = found;
            phase3_hi = refined_hi;
        }
        if !saw_partial {
            let cal_retry = (index_ms + sat_ms * 0.35).round().max(1.0) as u64;
            if self.probe(cal_retry) == DeadlineProbe::Partial {
                saw_partial = true;
            }
        }
        // If a fast outlier completion capped the downward/dyadic search below a shifted
        // partial window, allow bounded upward recovery probes past that refined cap up
        // to `limit` and sweep each newly bracketed upper range.
        if !saw_partial {
            let mut growth_hi = phase3_hi;
            for _ in 0..3 {
                if growth_hi >= self.limit {
                    break;
                }
                let pass_start = self.trace.len();
                let (found, next_complete) = self.grow_from(growth_hi);
                if found {
                    saw_partial = true;
                    break;
                }
                let upper = next_complete.unwrap_or(self.limit);
                let (found, refined_hi) = self.sweep_range(growth_hi, upper, pass_start);
                if found {
                    saw_partial = true;
                    break;
                }
                growth_hi = self.next_growth_hi(growth_hi, next_complete, refined_hi);
            }
        }
        (saw_partial, self.trace)
    }
}

fn search_partial_deadline(
    index_ms: f64,
    sat_ms: f64,
    tax_ms: f64,
    run_probe: impl FnMut(u64) -> DeadlineProbe,
) -> (bool, Vec<(u64, DeadlineProbe)>) {
    let limit = (((index_ms + sat_ms + tax_ms) * 20.0) as u64).max(2000);
    PartialDeadlineSearch {
        limit,
        trace: Vec::new(),
        run_probe,
    }
    .run(index_ms, sat_ms)
}

#[test]
fn partial_deadline_search_recovers_from_fast_outlier_caps() {
    // Initial sweep tightens from 70 ms to 35 ms during a brief faster period (both
    // 35 ms probes complete, so sweep_range does not revisit (35, 70)). Upward recovery
    // must start at the refined cap (35 ms) rather than the original seed cap (70 ms).
    let mut fast_35_left = 2usize;
    let (found, trace) = search_partial_deadline(10.0, 120.0, 5.0, |ms| {
        if ms == 35 && fast_35_left > 0 {
            fast_35_left -= 1;
            return DeadlineProbe::Complete;
        }
        match ms {
            ..55 => DeadlineProbe::TimedOut,
            55..=65 => DeadlineProbe::Partial,
            _ => DeadlineProbe::Complete,
        }
    });
    assert!(found, "trace={trace:?}");
    assert_eq!(fast_35_left, 0, "trace={trace:?}");
    assert_eq!(trace.last(), Some(&(56, DeadlineProbe::Partial)));

    // Upward growth completes at 30 ms, a temporary cap at 21 ms times out on its
    // boundary retry, and the revisit also hits a temporary cap at 25 ms; the next
    // upward pass still advances monotonically from 30 ms to 45 ms and finds 67 ms.
    let mut fast_20 = true;
    let mut fast_30 = true;
    let mut fast_21 = true;
    let mut fast_25_calls = 0usize;
    let (found, trace) = search_partial_deadline(10.0, 20.0, 1.0, |ms| match ms {
        20 if fast_20 => {
            fast_20 = false;
            DeadlineProbe::Complete
        }
        30 if fast_30 => {
            fast_30 = false;
            DeadlineProbe::Complete
        }
        21 if fast_21 => {
            fast_21 = false;
            DeadlineProbe::Complete
        }
        25 => {
            fast_25_calls += 1;
            if fast_25_calls == 2 {
                DeadlineProbe::Complete
            } else {
                DeadlineProbe::TimedOut
            }
        }
        65..=70 => DeadlineProbe::Partial,
        _ => DeadlineProbe::TimedOut,
    });
    assert!(found, "trace={trace:?}");
    assert_eq!(trace.last(), Some(&(67, DeadlineProbe::Partial)));

    // Growth times out all the way to limit (2700 ms), then the sweep caps at 1385 ms
    // with a completing boundary retry; recovery advances to 1385 ms and reaches 2077 ms.
    let mut fast_70 = true;
    let mut fast_1385_left = 2usize;
    let (found, trace) = search_partial_deadline(10.0, 120.0, 5.0, |ms| {
        if ms == 70 && fast_70 {
            fast_70 = false;
            return DeadlineProbe::Complete;
        }
        if ms == 1385 && fast_1385_left > 0 {
            fast_1385_left -= 1;
            return DeadlineProbe::Complete;
        }
        match ms {
            2050..=2100 => DeadlineProbe::Partial,
            _ => DeadlineProbe::TimedOut,
        }
    });
    assert!(found, "trace={trace:?}");
    assert_eq!(fast_1385_left, 0, "trace={trace:?}");
    assert_eq!(trace.last(), Some(&(2077, DeadlineProbe::Partial)));
}

#[test]
fn classify_el_and_horn_partial_under_deadline() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();

    // Declare every entity explicitly so `OntologyFile::read` takes the direct OFN fast
    // path instead of falling back to an in-memory RDF store round-trip under `--timeout`,
    // and size both fixtures so saturation comfortably dominates indexing and process jitter.
    let mut el_ofn = String::from(
        "Prefix(:=<http://ex.org/>)\nOntology(\n\
         Declaration(ObjectProperty(:part))\n\
         Declaration(ObjectProperty(:r1))\n\
         Declaration(ObjectProperty(:r2))\n\
         Declaration(ObjectProperty(:s))\n\
         TransitiveObjectProperty(:part)\n\
         SubObjectPropertyOf(ObjectPropertyChain(:r1 :r2) :s)\n",
    );
    let en = if cfg!(debug_assertions) { 250 } else { 800 };
    for i in 0..en {
        el_ofn.push_str(&format!(
            "Declaration(Class(:A{i}))\n\
             Declaration(Class(:B{i}))\n\
             Declaration(Class(:C{i}))\n\
             Declaration(Class(:D{i}))\n\
             Declaration(Class(:P{i}))\n",
        ));
    }
    for i in 0..en {
        let next = (i + 1) % en;
        el_ofn.push_str(&format!(
            "SubClassOf(:A{i} :A{next})\n\
             SubClassOf(:A{i} ObjectSomeValuesFrom(:r1 :B{i}))\n\
             SubClassOf(:B{i} ObjectSomeValuesFrom(:r2 :C{next}))\n\
             SubClassOf(:C{i} ObjectSomeValuesFrom(:part :P{next}))\n\
             SubClassOf(:P{i} ObjectSomeValuesFrom(:part :P{next}))\n\
             SubClassOf(ObjectSomeValuesFrom(:s :C{i}) :D{i})\n",
        ));
    }
    el_ofn.push_str(")\n");

    let mut horn_ofn = String::from(
        "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n\
         Declaration(ObjectProperty(:r))\n\
         Declaration(ObjectProperty(:rinv))\n\
         Declaration(ObjectProperty(:part))\n\
         InverseObjectProperties(:r :rinv)\n\
         TransitiveObjectProperty(:part)\n",
    );
    // Coprime to 7 and 11 so the modular indices visit every class uniformly.
    let hn = if cfg!(debug_assertions) { 128 } else { 360 };
    for i in 0..hn {
        horn_ofn.push_str(&format!(
            "Declaration(Class(:H{i}))\n\
             Declaration(Class(:M{i}))\n\
             Declaration(Class(:F{i}))\n\
             Declaration(Class(:G{i}))\n\
             Declaration(Class(:Back{i}))\n\
             Declaration(Class(:P{i}))\n",
        ));
    }
    for i in 0..hn {
        let next = (i + 1) % hn;
        let b = (7 * i + 3) % hn;
        let d_idx = (11 * i + 5) % hn;
        horn_ofn.push_str(&format!(
            "SubClassOf(:H{i} :H{next})\n\
             SubClassOf(:H{i} ObjectSomeValuesFrom(:r :M{i}))\n\
             SubClassOf(:H{i} ObjectAllValuesFrom(:r :F{b}))\n\
             SubClassOf(:H{i} ObjectMaxCardinality(1 :r owl:Thing))\n\
             SubClassOf(:H{i} ObjectSomeValuesFrom(:r :G{d_idx}))\n\
             SubClassOf(:M{i} ObjectAllValuesFrom(:rinv :Back{i}))\n\
             SubClassOf(:F{i} ObjectSomeValuesFrom(:part :P{next}))\n\
             SubClassOf(:P{i} ObjectSomeValuesFrom(:part :P{next}))\n",
        ));
    }
    horn_ofn.push_str(")\n");

    for (tier, file, src) in [("el", "el.ofn", el_ofn), ("horn", "horn.ofn", horn_ofn)] {
        std::fs::write(dir.join(file), src).unwrap();
        let args = [
            "graph",
            "reason",
            "classify",
            file,
            "--threads",
            "1",
            "--format",
            "json",
        ];
        let o = sparkles(dir, &args);
        assert_eq!(o.status.code(), Some(0), "{tier}: {}", err(&o));
        let full: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(full["tier"], tier, "{tier}: {full}");
        assert_eq!(full["partial"], false, "{tier}: {full}");
        let s = &full["stats"];
        let index_ms = s["indexMs"].as_f64().unwrap();
        let sat_ms = s["saturationMs"].as_f64().unwrap();
        let tax_ms = s["taxonomyMs"].as_f64().unwrap();
        let (saw_partial, trace) = search_partial_deadline(index_ms, sat_ms, tax_ms, |ms| {
            let t = format!("{}", ms as f64 / 1000.0);
            let o = sparkles(dir, &[&args[..], &["--partial", "--timeout", &t]].concat());
            let Ok(j) = serde_json::from_slice::<serde_json::Value>(&o.stdout) else {
                let stderr = err(&o);
                let stdout = out(&o);
                let lower = stderr.to_ascii_lowercase();
                assert!(
                    o.status.code() == Some(1)
                        && (lower.contains("timed out") || lower.contains("deadline")),
                    "{tier}: unexpected non-JSON result at {ms}ms (status={:?}, stdout={stdout:?}, stderr={stderr:?})",
                    o.status.code(),
                );
                return DeadlineProbe::TimedOut;
            };
            assert_eq!(j["tier"], tier, "{tier}: {j}");
            assert_eq!(j["classes"], full["classes"], "{tier}: {j}");
            if j["partial"] == true {
                assert_eq!(j["complete"], false, "{tier}: {j}");
                assert_eq!(o.status.code(), Some(2), "{tier}: {}", err(&o));
                assert!(err(&o).contains("partial answer"), "{tier}: {}", err(&o));
                assert_eq!(
                    j["incompleteCount"].as_u64(),
                    Some(j["incomplete"].as_array().unwrap().len() as u64),
                    "{tier}: {j}"
                );
                DeadlineProbe::Partial
            } else {
                assert_eq!(j["complete"], true, "{tier}: {j}");
                assert_eq!(o.status.code(), Some(0), "{tier}: {}", err(&o));
                DeadlineProbe::Complete
            }
        });
        assert!(
            saw_partial,
            "{tier}: no deadline gave a partial CLI answer (indexMs={index_ms:.2}, saturationMs={sat_ms:.2}, taxonomyMs={tax_ms:.2}, trace={trace:?})"
        );
    }
}

#[test]
fn classify_leaves_the_consistency_unknown_when_stopped_early() {
    let seen = partial_on_the_command_line(true);
    assert!(seen.iter().any(|c| c == "unknown"), "{seen:?}");
}

/// An ontology where a run with its assertion and without the rooted rules leaves the union
/// out and misses K ⊑ Ans (roadmap item 1271). ROBOT's commands classify the assertions too.
const IRL1: &str = "Prefix(:=<http://example.org/irl#>)
Ontology(<http://example.org/irl#irl1>
Declaration(Class(:K)) Declaration(Class(:S)) Declaration(Class(:D1)) Declaration(Class(:D2)) Declaration(Class(:Ans))
Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s)) Declaration(NamedIndividual(:a))
SubObjectPropertyOf(:r :s)
SubClassOf(:K ObjectSomeValuesFrom(:r :S))
SubClassOf(:S ObjectUnionOf(:D1 :D2))
SubClassOf(:D1 ObjectAllValuesFrom(ObjectInverseOf(:s) :Ans))
SubClassOf(:D2 ObjectAllValuesFrom(ObjectInverseOf(:s) :Ans))
ClassAssertion(:K :a)
)
";

/// OWL 2 DL requires a simple property in a maximum cardinality restriction.
/// The excluded restriction on `:S` also affects `:K` through the existential.
const INCOMPLETE_TRANSITIVE: &str = "Prefix(:=<http://example.org/irl#>)
Ontology(<http://example.org/irl#inc>
Declaration(Class(:K)) Declaration(Class(:S)) Declaration(Class(:D1))
Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s)) Declaration(ObjectProperty(:t)) Declaration(NamedIndividual(:a))
SubObjectPropertyOf(:r :s)
TransitiveObjectProperty(:t)
SubClassOf(:K ObjectSomeValuesFrom(:r :S))
SubClassOf(:S ObjectSomeValuesFrom(:t :D1))
SubClassOf(:S ObjectMaxCardinality(1 :t :D1))
ClassAssertion(:D1 :a)
)
";

#[test]
fn a_classification_that_leaves_an_axiom_out_is_incomplete_or_refused() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("irl1.ofn"), INCOMPLETE_TRANSITIVE).unwrap();
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "irl1.ofn",
            "--assertions",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["complete"], false, "{j}");
    assert_eq!(j["completeForTaken"], true, "{j}");
    assert_eq!(j["partial"], false, "{j}");
    assert_eq!(j["excludedCount"], 1, "{j}");
    assert_eq!(j["consistency"], "consistent", "{j}");
    assert_eq!(
        j["incomplete"],
        serde_json::json!(["http://example.org/irl#K", "http://example.org/irl#S"]),
        "{j}"
    );
    let diagnostic: serde_json::Value = serde_json::from_slice(&o.stderr).unwrap();
    assert!(
        diagnostic["error"]
            .as_str()
            .unwrap()
            .contains("incomplete answer"),
        "{diagnostic}"
    );
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "irl1.ofn",
            "--assertions",
            "--about",
            "http://example.org/irl#K",
            "--format",
            "text",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        out(&o).contains("warning[incomplete]\n  --> ns1:K"),
        "{}",
        out(&o)
    );
    assert!(
        out(&o).contains("  incomplete   yes (superclasses may be missing)"),
        "{}",
        out(&o)
    );
    // strict: no answer, and the error names the axiom and the rule
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "irl1.ofn",
            "--assertions",
            "--strict",
        ],
    );
    assert_eq!(o.status.code(), Some(1), "{}", out(&o));
    assert!(out(&o).is_empty(), "{}", out(&o));
    let e = err(&o);
    assert!(e.contains("would not be complete"), "{e}");
    assert!(e.contains("ObjectMaxCardinality"), "{e}");
    assert!(e.contains("OWL 2 Profiles"), "{e}");
    // ROBOT's reason with --strict true fails as ROBOT does, and writes nothing
    let o = sparkles(
        dir,
        &[
            "graph", "ontology", "reason", "--input", "irl1.ofn", "--strict", "true", "--output",
            "out.ofn",
        ],
    );
    assert_ne!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        err(&o).contains("INCOMPLETE REASONING ERROR"),
        "{}",
        err(&o)
    );
    assert!(!dir.join("out.ofn").exists());
    let o = sparkles(
        dir,
        &[
            "graph", "ontology", "reason", "--input", "irl1.ofn", "--output", "out.ofn",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("--strict true refuses"), "{}", err(&o));
    std::fs::remove_file(dir.join("out.ofn")).unwrap();
    // HermiT and JFact are strict by default, and --strict false answers as before.
    // The same restriction must survive the subclass and property selection in reduce.
    for (cmd, r) in [
        ("reason", "hermit"),
        ("reduce", "JFact"),
        ("materialize", "hermit"),
    ] {
        let o = sparkles(
            dir,
            &[
                "graph",
                "ontology",
                cmd,
                "--input",
                "irl1.ofn",
                "--reasoner",
                r,
                "--output",
                "out.ofn",
            ],
        );
        assert_ne!(o.status.code(), Some(0), "{cmd} {r}: {}", err(&o));
        assert!(
            err(&o).contains("INCOMPLETE REASONING ERROR"),
            "{cmd} {r}: {}",
            err(&o)
        );
        assert!(!dir.join("out.ofn").exists(), "{cmd} {r}");
        let o = sparkles(
            dir,
            &[
                "graph",
                "ontology",
                cmd,
                "--input",
                "irl1.ofn",
                "--reasoner",
                r,
                "--strict",
                "false",
                "--output",
                "out.ofn",
            ],
        );
        assert_eq!(o.status.code(), Some(0), "{cmd} {r}: {}", err(&o));
        assert!(
            err(&o).contains("--strict true refuses"),
            "{cmd} {r}: {}",
            err(&o)
        );
        std::fs::remove_file(dir.join("out.ofn")).unwrap();
    }
    // ELK stays a warning
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "reason",
            "--input",
            "irl1.ofn",
            "--reasoner",
            "ELK",
            "--output",
            "out.ofn",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("--strict true refuses"), "{}", err(&o));
    // an ontology the classifier takes whole is complete, strict or not
    std::fs::write(
        dir.join("el.ofn"),
        "Prefix(:=<http://ex.org/>)\nOntology(SubClassOf(:A :B))\n",
    )
    .unwrap();
    let o = sparkles(
        dir,
        &[
            "graph", "reason", "classify", "el.ofn", "--strict", "--format", "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["complete"], true, "{j}");
}

const DL663_TRAILING_SUPERROLES: &str = include_str!(
    "../../../sparkles-owl/tests/fixtures/dl663_top_chain_default/03-trailing-superroles.ofn"
);

fn dl663_write_input(dir: &Path) {
    // A ⊑ E is direct in ELK and redundant through D in the default reasoner.
    let input = DL663_TRAILING_SUPERROLES.replacen(
        "Ontology(",
        "Ontology(
         Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:D))
         Declaration(Class(:E))
         Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s))
         Declaration(ObjectProperty(:t)) Declaration(ObjectProperty(:g))
         SubClassOf(:A :E) SubClassOf(:D :E)
         ",
        1,
    );
    std::fs::write(dir.join("chain.ofn"), input).unwrap();
}

fn dl663_transform(
    dir: &Path,
    command: &str,
    output: &str,
    extra: &[&str],
) -> Vec<sparkles::owl::Axiom> {
    let mut args = vec![
        "graph",
        "ontology",
        command,
        "--input",
        "chain.ofn",
        "--output",
        output,
    ];
    args.extend_from_slice(extra);
    let o = sparkles(dir, &args);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let doc = std::fs::read_to_string(dir.join(output)).unwrap();
    sparkles::owl::ofn_read::parse(&doc).unwrap().axioms
}

fn dl663_subclass(sub: &str, sup: &str) -> sparkles::owl::Axiom {
    sparkles::owl::Axiom::sub_class_of(
        sparkles::owl::Class::new(format!("urn:top-domain:{sub}")),
        sparkles::owl::Class::new(format!("urn:top-domain:{sup}")),
    )
}

#[test]
fn dl663_cli_file_classify_uses_the_default_reasoner() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    dl663_write_input(dir);
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "chain.ofn",
            "--about",
            "urn:top-domain:A",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["complete"], false, "{j}");
    assert_eq!(j["completeForTaken"], true, "{j}");
    assert_eq!(j["excludedCount"], 1, "{j}");
    assert_eq!(
        j["excluded"][0]["partial"], "property chains through the top object property",
        "{j}",
    );
    assert!(
        j["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("urn:top-domain:D")),
        "dl663 missing: CLI file classification domain",
    );
}

#[test]
fn dl663_cli_default_reason_writes_the_named_consequence() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    dl663_write_input(dir);
    let axioms = dl663_transform(dir, "reason", "reasoned.ofn", &[]);
    assert!(axioms.contains(&dl663_subclass("D", "E")));
    assert!(!axioms.contains(&dl663_subclass("C", "D")));
    assert!(
        axioms.contains(&dl663_subclass("A", "D")),
        "dl663 missing: CLI default reason domain",
    );
}

#[test]
fn dl663_cli_default_reduce_removes_the_now_redundant_axiom() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    dl663_write_input(dir);
    let axioms = dl663_transform(
        dir,
        "reduce",
        "reduced.ofn",
        &["--named-classes-only", "true"],
    );
    assert!(axioms.contains(&dl663_subclass("D", "E")));
    assert!(
        !axioms.contains(&dl663_subclass("A", "E")),
        "dl663 missing: CLI default reduce redundancy",
    );
}

#[test]
fn dl663_cli_explicit_elk_and_emr_keep_legacy_answers() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    dl663_write_input(dir);
    for reasoner in ["ELK", "emr"] {
        let axioms = dl663_transform(dir, "reason", "legacy.ofn", &["--reasoner", reasoner]);
        assert!(axioms.contains(&dl663_subclass("A", "E")), "{reasoner}");
        assert!(!axioms.contains(&dl663_subclass("A", "D")), "{reasoner}");
    }
    let axioms = dl663_transform(
        dir,
        "reduce",
        "reduced.ofn",
        &["--named-classes-only", "true", "--reasoner", "ELK"],
    );
    assert!(axioms.contains(&dl663_subclass("A", "E")));
    assert!(axioms.contains(&dl663_subclass("D", "E")));
}

#[test]
fn dl663_cli_materialize_defaults_to_elk() {
    use sparkles::owl::{Axiom, Class, ClassExpression, ObjectProperty};

    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    dl663_write_input(dir);
    let args = ["--term", "urn:top-domain:r"];
    let default = dl663_transform(dir, "materialize", "default.ofn", &args);
    let explicit = dl663_transform(
        dir,
        "materialize",
        "elk.ofn",
        &[&args[..], &["--reasoner", "ELK"]].concat(),
    );
    let ordinary = Axiom::sub_class_of(
        Class::new("urn:top-domain:A"),
        ClassExpression::some(
            ObjectProperty::new("urn:top-domain:r"),
            Class::new("urn:top-domain:B"),
        ),
    );
    assert!(default.contains(&ordinary));
    assert!(!default.contains(&dl663_subclass("A", "D")));
    assert_eq!(default, explicit);
}

#[test]
fn classify_el_only_reproduces_elk_for_files_databases_and_chains() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let horn = "Prefix(:=<http://ex.org/>)
Prefix(owl:=<http://www.w3.org/2002/07/owl#>)
Ontology(<http://ex.org/horn>
  Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))
  Declaration(Class(:D)) Declaration(Class(:BC))
  Declaration(ObjectProperty(:r))
  SubClassOf(:A ObjectSomeValuesFrom(:r :B))
  SubClassOf(:A ObjectAllValuesFrom(:r :C))
  EquivalentClasses(:BC ObjectIntersectionOf(:B :C))
  SubClassOf(ObjectSomeValuesFrom(:r :BC) :D)
)
";
    std::fs::write(dir.join("horn.ofn"), horn).unwrap();

    // File classification: default derives :A ⊑ :D (Horn); --el-only reproduces ELK and omits it.
    let full = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "horn.ofn",
            "--about",
            "http://ex.org/A",
            "--format",
            "json",
        ],
    );
    assert_eq!(full.status.code(), Some(0), "{}", err(&full));
    let fj: serde_json::Value = serde_json::from_slice(&full.stdout).unwrap();
    assert_eq!(fj["tier"], "horn");
    assert_eq!(fj["complete"], true);
    assert!(
        fj["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("http://ex.org/D")),
        "{fj}"
    );

    let elk = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "horn.ofn",
            "--el-only",
            "--about",
            "http://ex.org/A",
            "--format",
            "json",
        ],
    );
    assert_eq!(elk.status.code(), Some(0), "{}", err(&elk));
    let ej: serde_json::Value = serde_json::from_slice(&elk.stdout).unwrap();
    assert_eq!(ej["tier"], "horn");
    assert_eq!(ej["complete"], false);
    assert_eq!(ej["completeForTaken"], true);
    assert_eq!(ej["excludedCount"], 1);
    assert!(
        !ej["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("http://ex.org/D")),
        "{ej}"
    );

    // dl663 top-chain file: --el-only keeps ELK parity (omits :D).
    dl663_write_input(dir);
    let dl663_elk = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "chain.ofn",
            "--el-only",
            "--about",
            "urn:top-domain:A",
            "--format",
            "json",
        ],
    );
    assert_eq!(dl663_elk.status.code(), Some(0), "{}", err(&dl663_elk));
    let dj: serde_json::Value = serde_json::from_slice(&dl663_elk.stdout).unwrap();
    assert!(
        !dj["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("urn:top-domain:D")),
        "{dj}"
    );

    // Database classification with --loc and --el-only.
    let load = sparkles(dir, &["load", "--create", "--store", "db", "horn.ofn"]);
    assert_eq!(load.status.code(), Some(0), "{}", err(&load));
    let db_elk = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "classify",
            "--store",
            "db",
            "--el-only",
            "--about",
            "http://ex.org/A",
            "--format",
            "json",
        ],
    );
    assert_eq!(db_elk.status.code(), Some(0), "{}", err(&db_elk));
    let dbj: serde_json::Value = serde_json::from_slice(&db_elk.stdout).unwrap();
    assert_eq!(dbj["tier"], "horn");
    assert_eq!(dbj["excludedCount"], 1);
    assert_eq!(dbj["classificationSource"]["producer"]["elOnly"], true);
    assert!(
        !dbj["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("http://ex.org/D")),
        "{dbj}"
    );

    // Chained classify step with --el-only.
    let chained = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "relax",
            "--input",
            "horn.ofn",
            "classify",
            "--el-only",
            "--about",
            "http://ex.org/A",
            "--format",
            "json",
        ],
    );
    assert_eq!(chained.status.code(), Some(0), "{}", err(&chained));
    let cj: serde_json::Value = serde_json::from_slice(&chained.stdout).unwrap();
    assert_eq!(cj["tier"], "horn");
    assert_eq!(cj["excludedCount"], 1);
    assert!(
        !cj["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("http://ex.org/D")),
        "{cj}"
    );
}

const WRITER_ONTO: &str = r#"Prefix(:=<http://ex.org/>)
Prefix(obo:=<http://purl.obolibrary.org/obo/>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)
Ontology(<http://purl.obolibrary.org/obo/demo.owl>
Declaration(Class(obo:GO_0000001))
Declaration(Class(obo:GO_0000002))
Declaration(Class(obo:GO_0000003))
Declaration(Class(obo:GO_0000004))
Declaration(ObjectProperty(obo:BFO_0000050))
AnnotationAssertion(rdfs:label obo:GO_0000001 "cerebellar neuron")
AnnotationAssertion(rdfs:label obo:GO_0000002 "hindbrain neuron")
AnnotationAssertion(rdfs:label obo:GO_0000003 "neuron")
AnnotationAssertion(rdfs:label obo:GO_0000004 "cerebellum")
EquivalentClasses(obo:GO_0000001 ObjectIntersectionOf(obo:GO_0000003 ObjectSomeValuesFrom(obo:BFO_0000050 obo:GO_0000004)))
SubClassOf(obo:GO_0000004 obo:GO_0000002)
SubClassOf(obo:GO_0000001 obo:GO_0000003)
TransitiveObjectProperty(obo:BFO_0000050)
)
"#;

fn parse_and_assert_writer_onto_stdout(label: &str, fmt: &str, body: &str) {
    let doc =
        match fmt {
            "owx" => sparkles::owl::owx::parse(body)
                .unwrap_or_else(|e| panic!("{label} owx: {e}\n{body}")),
            "omn" => sparkles::owl::manchester::parse_document(body)
                .unwrap_or_else(|e| panic!("{label} omn: {e}\n{body}")),
            "obo" => sparkles::owl::obo::parse(body)
                .unwrap_or_else(|e| panic!("{label} obo: {e}\n{body}")),
            "obographs" => sparkles::owl::obographs::parse(body)
                .unwrap_or_else(|e| panic!("{label} obographs: {e}\n{body}")),
            _ => unreachable!(),
        };
    let go1 = sparkles::owl::Class::new("http://purl.obolibrary.org/obo/GO_0000001");
    let go2 = sparkles::owl::Class::new("http://purl.obolibrary.org/obo/GO_0000002");
    let go3 = sparkles::owl::Class::new("http://purl.obolibrary.org/obo/GO_0000003");
    let go4 = sparkles::owl::Class::new("http://purl.obolibrary.org/obo/GO_0000004");
    let expected_sub_1_3 = sparkles::owl::AxiomKind::SubClassOf(go1.into(), go3.into());
    let expected_sub_4_2 = sparkles::owl::AxiomKind::SubClassOf(go4.into(), go2.into());
    assert!(
        doc.axioms.iter().any(|a| a.kind == expected_sub_1_3),
        "{label} {fmt} missing expected SubClassOf(GO_0000001, GO_0000003):\n{body}"
    );
    assert!(
        doc.axioms.iter().any(|a| a.kind == expected_sub_4_2),
        "{label} {fmt} missing expected SubClassOf(GO_0000004, GO_0000002):\n{body}"
    );
}

#[test]
fn ontology_writers_owx_omn_obo_and_obographs_cli() {
    use sparkles::owl::{
        Annotation, AnnotationProperty, AnnotationValue, Axiom, Class, ClassExpression, Literal,
        ObjectProperty,
    };
    use std::collections::BTreeSet;
    use std::io::Read as _;

    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("demo.ofn"), WRITER_ONTO).unwrap();

    // Write all four new formats (plus .gz) in a single reason/relax/reduce chain
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "reason",
            "--input",
            "demo.ofn",
            "-a",
            "true",
            "-o",
            "reasoned.ofn",
            "-o",
            "reasoned.owx",
            "-o",
            "reasoned.omn",
            "-o",
            "reasoned.obo",
            "-o",
            "reasoned.json",
            "-o",
            "reasoned.owx.gz",
            "-o",
            "reasoned.obo.gz",
            "-o",
            "reasoned.json.gz",
            "relax",
            "-o",
            "relaxed.owx",
            "reduce",
            "-o",
            "reduced.omn",
            "-o",
            "reduced.obo",
            "-o",
            "reduced.json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    // Reference axioms from .ofn
    let ofn_doc =
        sparkles::owl::ofn_read::parse(&std::fs::read_to_string(dir.join("reasoned.ofn")).unwrap())
            .unwrap();
    let ofn_set: BTreeSet<Axiom> = ofn_doc.axioms.into_iter().collect();

    // OWL/XML round-trips identically to .ofn
    let owx_text = std::fs::read_to_string(dir.join("reasoned.owx")).unwrap();
    let owx_doc = sparkles::owl::owx::parse(&owx_text).unwrap();
    assert_eq!(owx_doc.header, ofn_doc.header);
    assert_eq!(owx_doc.axioms.into_iter().collect::<BTreeSet<_>>(), ofn_set);

    // Gzipped OWL/XML matches plain OWL/XML byte-for-byte
    let mut gz_buf = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(dir.join("reasoned.owx.gz")).unwrap())
        .read_to_string(&mut gz_buf)
        .unwrap();
    assert_eq!(gz_buf, owx_text);

    // Manchester round-trips identically to .ofn
    let omn_text = std::fs::read_to_string(dir.join("reasoned.omn")).unwrap();
    let omn_doc = sparkles::owl::manchester::parse_document(&omn_text).unwrap();
    assert_eq!(omn_doc.header, ofn_doc.header);
    assert_eq!(omn_doc.axioms.into_iter().collect::<BTreeSet<_>>(), ofn_set);

    // OBO 1.4 contains OBO PURL IDs, trailing is_inferred qualifier, and parses back with expected axioms
    let obo_text = std::fs::read_to_string(dir.join("reasoned.obo")).unwrap();
    assert!(obo_text.contains("format-version: 1.4\n"), "{obo_text}");
    assert!(obo_text.contains("id: GO:0000001\n"), "{obo_text}");
    assert!(obo_text.contains("id: BFO:0000050\n"), "{obo_text}");
    assert!(
        obo_text.contains("is_a: GO:0000003 {is_inferred=\"true\"}\n"),
        "{obo_text}"
    );
    let obo_doc = sparkles::owl::obo::parse(&obo_text).unwrap();
    let go1 = Class::new("http://purl.obolibrary.org/obo/GO_0000001");
    let go3 = Class::new("http://purl.obolibrary.org/obo/GO_0000003");
    let go4 = Class::new("http://purl.obolibrary.org/obo/GO_0000004");
    let bfo50 = ObjectProperty::new("http://purl.obolibrary.org/obo/BFO_0000050");
    let inferred_sub = Axiom::sub_class_of(go1.clone(), go3.clone()).annotated(Annotation::new(
        AnnotationProperty::new(sparkles::owl::obo::OIO_IS_INFERRED),
        AnnotationValue::Literal(Literal::simple("true")),
    ));
    assert!(obo_doc.axioms.contains(&inferred_sub));

    // Gzipped OBO matches plain OBO
    let mut obo_gz = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(dir.join("reasoned.obo.gz")).unwrap())
        .read_to_string(&mut obo_gz)
        .unwrap();
    assert_eq!(obo_gz, obo_text);

    // OBO Graphs JSON is valid JSON, reports skipped TransitiveObjectProperty warning, and
    // preserves classes, edges and logical definitions
    assert!(
        err(&o).contains("reasoned.json") && err(&o).contains("omitted"),
        "lossy OBO Graphs JSON write must warn on stderr: {}",
        err(&o)
    );
    let json_text = std::fs::read_to_string(dir.join("reasoned.json")).unwrap();
    let json_doc = sparkles::owl::obographs::parse(&json_text).unwrap();
    assert!(json_doc.axioms.contains(&inferred_sub));
    let mut json_gz = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(dir.join("reasoned.json.gz")).unwrap())
        .read_to_string(&mut json_gz)
        .unwrap();
    assert_eq!(json_gz, json_text);

    // Relax output in .owx and reduce output in .obo/.json carry the relaxed existential
    let relaxed_owx =
        sparkles::owl::owx::parse(&std::fs::read_to_string(dir.join("relaxed.owx")).unwrap())
            .unwrap();
    let ex_ax = Axiom::sub_class_of(
        go1.clone(),
        ClassExpression::some(bfo50.clone(), go4.clone()),
    );
    assert!(relaxed_owx.axioms.contains(&ex_ax));
    let reduced_obo =
        sparkles::owl::obo::parse(&std::fs::read_to_string(dir.join("reduced.obo")).unwrap())
            .unwrap();
    assert!(reduced_obo.axioms.contains(&ex_ax));
    let reduced_json = sparkles::owl::obographs::parse(
        &std::fs::read_to_string(dir.join("reduced.json")).unwrap(),
    )
    .unwrap();
    assert!(reduced_json.axioms.contains(&ex_ax));

    // Materialize also writes all four formats
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "materialize",
            "-i",
            "demo.ofn",
            "--term",
            "BFO:0000050",
            "-o",
            "mat.owx",
            "-o",
            "mat.omn",
            "-o",
            "mat.obo",
            "-o",
            "mat.json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    for f in ["mat.owx", "mat.omn", "mat.obo", "mat.json"] {
        assert!(dir.join(f).exists(), "{f}");
    }
    let mat_owx =
        sparkles::owl::owx::parse(&std::fs::read_to_string(dir.join("mat.owx")).unwrap()).unwrap();
    assert!(mat_owx.axioms.contains(&ex_ax));

    // Explicit --format flags on `classify` and `axioms`
    for fmt in ["owx", "omn", "obo", "obographs"] {
        let o = sparkles(
            dir,
            &["graph", "reason", "classify", "demo.ofn", "--format", fmt],
        );
        assert_eq!(o.status.code(), Some(0), "{fmt}: {}", err(&o));
        let body = out(&o);
        parse_and_assert_writer_onto_stdout("local classify", fmt, &body);
        // --partial refuses every document syntax format
        let p = sparkles(
            dir,
            &[
                "graph",
                "reason",
                "classify",
                "demo.ofn",
                "--partial",
                "--format",
                fmt,
            ],
        );
        assert_ne!(p.status.code(), Some(0), "{fmt}");
        assert!(err(&p).contains("partial"), "{fmt}: {}", err(&p));
    }

    // Load into a local database and test `sparkles ontology axioms --format owx|omn|obo|obographs`
    let o = sparkles(dir, &["load", "--create", "--store", "db", "demo.ofn"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    for fmt in ["owx", "omn", "obo", "obographs"] {
        let o = sparkles(
            dir,
            &[
                "graph", "ontology", "axioms", "--store", "db", "--format", fmt,
            ],
        );
        assert_eq!(o.status.code(), Some(0), "{fmt}: {}", err(&o));
        let body = out(&o);
        parse_and_assert_writer_onto_stdout("local axioms", fmt, &body);
    }
}

#[test]
fn ontology_writers_atomic_error_omn_gz_chained_classify_and_header_loss_cli() {
    use std::io::Read as _;

    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("demo.ofn"), WRITER_ONTO).unwrap();

    // 1. .omn.gz matches plain .omn byte-for-byte
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "reason",
            "-i",
            "demo.ofn",
            "-o",
            "out.omn",
            "-o",
            "out.omn.gz",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let plain_omn = std::fs::read_to_string(dir.join("out.omn")).unwrap();
    let mut gz_omn = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(dir.join("out.omn.gz")).unwrap())
        .read_to_string(&mut gz_omn)
        .unwrap();
    assert_eq!(gz_omn, plain_omn);

    // 2. Chained `reason ... classify --format owx|omn|obo|obographs`
    for fmt in ["owx", "omn", "obo", "obographs"] {
        let o = sparkles(
            dir,
            &[
                "graph", "ontology", "reason", "-i", "demo.ofn", "classify", "--format", fmt,
            ],
        );
        assert_eq!(o.status.code(), Some(0), "{fmt}: {}", err(&o));
        let body = out(&o);
        parse_and_assert_writer_onto_stdout("chained classify", fmt, &body);
    }

    // 3. Chained `classify --format bogus` fails fast before writing `-o`
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "reason",
            "-i",
            "demo.ofn",
            "classify",
            "--format",
            "bogus",
            "-o",
            "should_not_exist.owx",
        ],
    );
    assert_ne!(o.status.code(), Some(0));
    assert!(
        !dir.join("should_not_exist.owx").exists(),
        "invalid --format must fail before writing -o"
    );

    // 4. Atomic write: writer error (XML 1.0 illegal NUL in literal) must not truncate pre-existing file
    let bad_ofn = "Prefix(:=<http://ex.org/>)\nPrefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)\nOntology(<http://ex.org/bad>\nDeclaration(Class(:A))\nAnnotationAssertion(rdfs:label :A \"bad\0nul\")\n)\n";
    std::fs::write(dir.join("bad.ofn"), bad_ofn).unwrap();
    let existing = dir.join("existing.owx");
    std::fs::write(&existing, "SENTINEL_KEEP_ME").unwrap();
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "relax",
            "-i",
            "bad.ofn",
            "-o",
            "existing.owx",
        ],
    );
    assert_ne!(o.status.code(), Some(0), "NUL in OWL/XML must fail");
    let owx_err = err(&o);
    assert!(
        owx_err.contains("OWL/XML") && owx_err.contains("U+0000"),
        "expected OWL/XML U+0000 serialization diagnostic, got: {owx_err}"
    );
    assert_eq!(
        std::fs::read_to_string(&existing).unwrap(),
        "SENTINEL_KEEP_ME",
        "writer error must not truncate or corrupt existing destination file"
    );
    let leftover_stage_dirs: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".sparkles-owl-stage-")
        })
        .collect();
    assert!(
        leftover_stage_dirs.is_empty(),
        "serialization error must not leave staging dirs behind: {leftover_stage_dirs:?}"
    );

    // 4b. Atomic success preserves permissions on existing regular file and updates symlink target
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let shared = dir.join("shared.owx");
        std::fs::write(&shared, "OLD").unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o644)).unwrap();
        let target = dir.join("target.owx");
        std::fs::write(&target, "STALE").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.join("link.owx");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let o = sparkles(
            dir,
            &[
                "graph",
                "ontology",
                "relax",
                "-i",
                "demo.ofn",
                "-o",
                "shared.owx",
                "-o",
                "link.owx",
            ],
        );
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        assert_eq!(
            std::fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(sparkles::owl::owx::parse(&std::fs::read_to_string(&target).unwrap()).is_ok());
    }

    // 5. Header-only loss logs stderr warning on lossy format
    let hdr_loss_ofn = "Prefix(:=<http://ex.org/>)\nPrefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)\nOntology(<http://ex.org/hdr>\nAnnotation(rdfs:label \"bonjour\"@fr)\nDeclaration(Class(:A))\n)\n";
    std::fs::write(dir.join("hdr_loss.ofn"), hdr_loss_ofn).unwrap();
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "relax",
            "-i",
            "hdr_loss.ofn",
            "-o",
            "hdr_loss.json",
            "-o",
            "hdr_loss.obo",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let stderr = err(&o);
    assert!(
        stderr.contains("hdr_loss.json") && stderr.contains("header annotations"),
        "expected header-loss warning for .json: {stderr}"
    );
    assert!(
        stderr.contains("hdr_loss.obo") && stderr.contains("header annotations"),
        "expected header-loss warning for .obo: {stderr}"
    );
}

#[test]
fn ontology_writers_remote_server_stdout_formats() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("demo.ofn"), WRITER_ONTO).unwrap();

    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut server = Kill(
        Command::new(BIN)
            .current_dir(dir)
            .args([
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--data-dir",
                "data",
            ])
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(server.0.try_wait().unwrap().is_none(), "server exited");
        assert!(start.elapsed() < Duration::from_secs(30), "server timeout");
        std::thread::sleep(Duration::from_millis(20));
    }
    let url = format!("http://127.0.0.1:{port}");
    // Wait until /api/v1/server/live responds 200
    loop {
        if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            use std::io::{Read as _, Write as _};
            let _ = stream.write_all(
                b"GET /api/v1/server/live HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            );
            let mut resp = String::new();
            let _ = stream.read_to_string(&mut resp);
            if resp.starts_with("HTTP/1.1 200") {
                break;
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "server not ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let o = sparkles(dir, &["dataset", "create", "onto", "--server", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let o = sparkles(
        dir,
        &[
            "graph", "ontology", "relax", "-i", "demo.ofn", "-o", "demo.ttl",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let o = sparkles(
        dir,
        &["load", "--server", &url, "--dataset", "onto", "demo.ttl"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    for cmd in ["axioms", "classify"] {
        for fmt in ["owx", "omn", "obo", "obographs"] {
            let o = sparkles(
                dir,
                &[
                    "graph",
                    if cmd == "classify" {
                        "reason"
                    } else {
                        "ontology"
                    },
                    cmd,
                    "--server",
                    &url,
                    "--dataset",
                    "onto",
                    "--format",
                    fmt,
                ],
            );
            assert_eq!(o.status.code(), Some(0), "{cmd} {fmt}: {}", err(&o));
            let body = out(&o);
            parse_and_assert_writer_onto_stdout(&format!("remote {cmd}"), fmt, &body);
        }
    }

    // Remote `sparkles ontology parse` and `sparkles ontology dl-query`
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "parse",
            "GO_0000001",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "remote parse: {}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["as"], "classExpression", "{j}");
    assert_eq!(
        j["value"], "http://purl.obolibrary.org/obo/GO_0000001",
        "{j}"
    );

    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "dl-query",
            "GO_0000003",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--answers",
            "subclasses",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "remote dl-query: {}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let subs: Vec<&str> = j["subclasses"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        subs.contains(&"http://purl.obolibrary.org/obo/GO_0000001"),
        "{j}"
    );
}

#[test]
fn guards_print_shapes_that_validate_data() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(
        dir.join("o.ttl"),
        r#"@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:head a owl:ObjectProperty, owl:FunctionalProperty .
:Dean a owl:Class ; rdfs:subClassOf :Person .
:Person a owl:Class .
"#,
    )
    .unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "o.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let mut printed = Vec::new();
    for source in [["--store", "db"], ["--file", "o.ttl"]] {
        let o = sparkles(
            dir,
            &[&["graph", "ontology", "guards"][..], &source[..]].concat(),
        );
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        // the values of an object property that are individuals are counted
        assert!(
            out(&o).contains("sh:qualifiedMaxCount 1") && out(&o).contains("sh:BlankNodeOrIRI"),
            "{}",
            out(&o)
        );
        assert!(
            err(&o).contains("1 shapes enforce 1 axioms") && err(&o).contains("Dean"),
            "{}",
            err(&o)
        );
        printed.push(out(&o));
    }
    // a shape is named after its axiom, wherever the axiom is read
    assert_eq!(printed[0], printed[1]);
    let args = [
        "graph", "ontology", "guards", "--store", "db", "--format", "json",
    ];
    let o = sparkles(dir, &args);
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["shapeCount"], 1, "{j}");
    let o = sparkles(dir, &[&args[..5], &["--severity", "fatal"][..]].concat());
    assert_ne!(o.status.code(), Some(0));
    assert!(err(&o).contains("severity"), "{}", err(&o));
}

#[test]
fn a_module_is_extracted_and_slices_are_evaluated() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(
        dir.join("chain.ttl"),
        r#"@prefix : <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:Nucleus rdfs:subClassOf :Organelle .
:Organelle rdfs:subClassOf :Component .
:Component rdfs:subClassOf :Part .
:Leaf rdfs:subClassOf :PlantPart .
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("slice.ttl"),
        "<http://ex.org/Nucleus> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/Part> .",
    )
    .unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "chain.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let seed = ["--seed", "http://ex.org/Nucleus"];
    let run = |more: &[&str]| {
        let args = [&["graph", "ontology", "module"][..], &seed[..], more].concat();
        sparkles(dir, &args)
    };

    // the functional-style document of a database and of a file, with the counts beside it
    for source in [["--store", "db"], ["--file", "chain.ttl"]] {
        let o = run(&[&source[..], &["--kind", "bot"][..]].concat());
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        let s = out(&o);
        assert!(s.contains("SubClassOf(") && s.contains("Component"), "{s}");
        assert!(!s.contains("Leaf"), "{s}");
        assert!(err(&o).contains("3 of 4 logical axioms"), "{}", err(&o));
    }
    let o = run(&["--store", "db", "--kind", "bot", "--format", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["logicalAxioms"], 3, "{j}");

    // a module is refused and never cut, and an unknown kind is an error
    let o = run(&["--store", "db", "--kind", "bot", "--max-axioms", "1"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(out(&o).is_empty(), "{}", out(&o));
    let o = run(&["--store", "db", "--kind", "left"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(err(&o).contains("star, bot or top"), "{}", err(&o));

    // the modules keep the subsumption that the axioms next to the seed lose
    let o = run(&[
        "--seed",
        "http://ex.org/Part",
        "--file",
        "chain.ttl",
        "--evaluate",
        "--slice",
        "slice.ttl",
        "--format",
        "json",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["entailments"], 1, "{j}");
    let lost: Vec<(&str, u64)> = j["slices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["name"].as_str().unwrap(), s["lost"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        lost,
        [
            ("bot", 0),
            ("top", 0),
            ("star", 0),
            ("neighborhood", 1),
            ("given", 0)
        ]
    );
    let o = run(&["--file", "chain.ttl", "--slice", "slice.ttl"]);
    assert_ne!(o.status.code(), Some(0));
}

#[test]
fn dl_query_and_parse_local_and_file() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("onto.ttl"), DATA).unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "onto.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    // parse class expression against local database
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "parse",
            "teaches some Course",
            "--store",
            "db",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["as"], "classExpression", "{j}");
    assert_eq!(j["ofn"], "ObjectSomeValuesFrom(:teaches :Course)", "{j}");
    assert_eq!(j["manchester"], ":teaches some :Course", "{j}");

    // parse axiom in ofn and text formats against --file
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "parse",
            "Professor SubClassOf teaches some Course",
            "--file",
            "onto.ttl",
            "--as",
            "axiom",
            "--format",
            "ofn",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(
        out(&o).trim(),
        "SubClassOf(:Professor ObjectSomeValuesFrom(:teaches :Course))"
    );

    // invalid Manchester fails with non-zero status and prints reason and span
    let o = sparkles(
        dir,
        &["graph", "ontology", "parse", "NoSuchClass", "--store", "db"],
    );
    assert_ne!(o.status.code(), Some(0));
    let e = err(&o);
    assert!(e.contains("NoSuchClass"), "{e}");
    assert!(e.contains("reason: unknown"), "{e}");
    assert!(e.contains("span: 0..11"), "{e}");

    // invalid Manchester with --format json prints structured error JSON
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "parse",
            "NoSuchClass",
            "--store",
            "db",
            "--format",
            "json",
        ],
    );
    assert_ne!(o.status.code(), Some(0));
    let e = err(&o);
    let error: serde_json::Value = serde_json::from_str(&e).unwrap();
    assert_eq!(error["code"], "invalid-manchester");
    assert_eq!(error["reason"], "unknown");
    assert_eq!(error["start"], 0);
    assert_eq!(error["end"], 11);
    assert!(error["hint"].is_string());

    // --file works even when SPARKLES_SERVER is set in the environment
    let o = Command::new(BIN)
        .args([
            "graph",
            "ontology",
            "parse",
            "teaches some Course",
            "--file",
            "onto.ttl",
            "--format",
            "ofn",
        ])
        .current_dir(dir)
        .env("SPARKLES_SERVER", "http://127.0.0.1:9")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o).trim(), "ObjectSomeValuesFrom(:teaches :Course)");

    // out-of-range --timeout returns a clean argument error instead of panicking
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "dl-query",
            "teaches some Course",
            "--store",
            "db",
            "--timeout",
            "1e30",
        ],
    );
    assert_ne!(o.status.code(), Some(0));
    assert!(err(&o).contains("out of range"), "{}", err(&o));

    // --reasoning rl text output reports unknown satisfiability/consistency explicitly
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "dl-query",
            "Professor",
            "--store",
            "db",
            "--reasoning",
            "rl",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(
        s.contains("status:     satisfiability unknown, consistency unknown"),
        "{s}"
    );

    // unsatisfiable class expression reports unsatisfiable, consistent
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "dl-query",
            "owl:Nothing",
            "--store",
            "db",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("status:     unsatisfiable, consistent"), "{s}");

    // dl-query in Manchester syntax against local database (json and text)
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "dl-query",
            "teaches some Course",
            "--store",
            "db",
            "--answers",
            "subclasses",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["reasoning"]["engine"], "el", "{j}");
    assert_eq!(j["reasoning"]["complete"], true, "{j}");
    let subs: Vec<&str> = j["subclasses"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(subs.contains(&"http://ex.org/Professor"), "{j}");

    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "dl-query",
            "teaches some Course",
            "--store",
            "db",
            "--answers",
            "subclasses",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("expression: :teaches some :Course"), "{s}");
    assert!(s.contains("http://ex.org/Professor"), "{s}");

    // dl-query with --syntax functional and --el-only against --file
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "dl-query",
            "ObjectSomeValuesFrom(:teaches :Course)",
            "--file",
            "onto.ttl",
            "--syntax",
            "functional",
            "--el-only",
            "--answers",
            "subclasses",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["reasoning"]["elOnly"], true, "{j}");
    assert_eq!(j["counts"]["subclasses"], 1, "{j}");

    // dl-query with --syntax json
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "dl-query",
            r#"{"type":"ObjectSomeValuesFrom","property":"http://ex.org/teaches","class":"http://ex.org/Course"}"#,
            "--store",
            "db",
            "--syntax",
            "json",
            "--answers",
            "subclasses",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["counts"]["subclasses"], 1, "{j}");
}

const INFER_DATA: &str = r#"@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:o a owl:Ontology .
:Professor a owl:Class ; rdfs:label "Professor"@en .
:Person a owl:Class .
:Agent a owl:Class .
:Course a owl:Class .
:teaches a owl:ObjectProperty ; rdfs:domain :Professor ; rdfs:range :Course .
:Professor rdfs:subClassOf :Person .
:Person rdfs:subClassOf :Agent .
:alice a :Professor ; :teaches :cs101 .
:cs101 a :Course .
"#;

#[test]
fn entities_entity_and_inferences_over_cli() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("onto.ttl"), INFER_DATA).unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "onto.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    // Entities listing (text & json, kind filter, pagination)
    let o = sparkles(
        dir,
        &[
            "graph", "ontology", "entities", "--store", "db", "--kind", "Class",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(
        s.contains("Class") && s.contains("http://ex.org/Professor"),
        "{s}"
    );
    assert!(!s.contains("http://ex.org/teaches"), "{s}");

    let o = sparkles(
        dir,
        &[
            "graph", "ontology", "entities", "--store", "db", "--kind", "Class", "--limit", "2",
            "--offset", "0", "--format", "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["total"], 4, "{j}");
    assert_eq!(j["entities"].as_array().unwrap().len(), 2, "{j}");
    assert_eq!(j["next"], 2, "{j}");

    // Entity report (text & json, assertions)
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entity",
            "http://ex.org/Professor",
            "--store",
            "db",
            "--assertions",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("entity:     http://ex.org/Professor"), "{s}");
    assert!(s.contains("kinds:      Class"), "{s}");
    assert!(s.contains("superClasses:"), "{s}");
    assert!(s.contains(":Person"), "{s}");
    assert!(s.contains("instances:"), "{s}");
    assert!(s.contains(":alice"), "{s}");

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entity",
            "http://ex.org/Professor",
            "--store",
            "db",
            "--assertions",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["iri"], "http://ex.org/Professor", "{j}");
    assert_eq!(j["assertions"], true, "{j}");
    assert_eq!(j["class"]["instances"][0]["ofn"], ":alice", "{j}");

    // Missing entity fails
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entity",
            "http://ex.org/Missing",
            "--store",
            "db",
        ],
    );
    assert_ne!(o.status.code(), Some(0));

    // Offline file check refuses --inferences
    let o = sparkles(
        dir,
        &["graph", "ontology", "check", "onto.ttl", "--inferences"],
    );
    assert_ne!(o.status.code(), Some(0));
    assert!(err(&o).contains("--inferences"), "{}", err(&o));

    // Before materialization: --inferences reports included=false
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "summary",
            "--store",
            "db",
            "--inferences",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(out(&o).contains("inferences: none included"), "{}", out(&o));

    // Default OFN axioms with --inferences reports freshness on stderr and keeps stdout parseable OFN
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--store",
            "db",
            "--inferences",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("inferences: none included"), "{}", err(&o));
    sparkles::owl::ofn_read::parse(&out(&o)).expect("parseable OFN stdout");

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "summary",
            "--store",
            "db",
            "--inferences",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["inferences"]["included"], false, "{j}");

    // Materialize RDFS inferences via `sparkles infer`
    let o = sparkles(
        dir,
        &[
            "graph",
            "reason",
            "run",
            "--store",
            "db",
            "--profile",
            "rdfs",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    // Fresh inferences in summary, axioms (OFN & JSON), entities, entity, and check
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "summary",
            "--store",
            "db",
            "--inferences",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("inferences: rdfs (fresh,"), "{s}");

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--store",
            "db",
            "--inferences",
            "--type",
            "SubClassOf",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("inferences: rdfs (fresh,"), "{}", err(&o));
    let parsed = sparkles::owl::ofn_read::parse(&out(&o)).expect("parseable OFN stdout");
    assert!(
        out(&o).contains("SubClassOf(:Professor :Agent)"),
        "expected inferred subclass in OFN: {} (parsed {} axioms)",
        out(&o),
        parsed.axioms.len()
    );

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--store",
            "db",
            "--inferences",
            "--type",
            "SubClassOf",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["inferences"]["included"], true, "{j}");
    assert_eq!(j["inferences"]["stale"], false, "{j}");
    assert!(
        j["axioms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["ofn"] == "SubClassOf(:Professor :Agent)"),
        "{j}"
    );

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entity",
            "http://ex.org/Professor",
            "--store",
            "db",
            "--inferences",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["inferences"]["included"], true, "{j}");
    assert_eq!(j["inferences"]["stale"], false, "{j}");
    assert!(
        j["class"]["superClasses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["ofn"] == ":Agent"),
        "{j}"
    );

    // RDFS materialization derives rdfs:Resource / rdfs:Class / rdf:Property triples in
    // urn:x-sparkles:inferred, which are outside OWL 2 DL/EL, so `check --inferences --profile el`
    // exits with status 1 and reports violations originating in urn:x-sparkles:inferred.
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "check",
            "--store",
            "db",
            "--inferences",
            "--profile",
            "el",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(1), "{} {}", out(&o), err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["inferences"]["included"], true, "{j}");
    assert_eq!(j["inferences"]["stale"], false, "{j}");
    assert_eq!(j["conforms"], false, "{j}");
    assert_eq!(j["reports"][0]["conforms"], false, "{j}");
    assert!(
        j["reports"][0]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["graph"] == "urn:x-sparkles:inferred"),
        "expected violation from urn:x-sparkles:inferred: {j}"
    );

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "check",
            "--store",
            "db",
            "--inferences",
            "--profile",
            "el",
        ],
    );
    assert_eq!(o.status.code(), Some(1), "{} {}", out(&o), err(&o));
    assert!(out(&o).contains("inferences: rdfs (fresh,"), "{}", out(&o));

    // Write another triple so inferences become stale
    std::fs::write(
        dir.join("extra.ttl"),
        "@prefix : <http://ex.org/> .\n@prefix owl: <http://www.w3.org/2002/07/owl#> .\n:Extra a owl:Class .\n",
    )
    .unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "extra.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--store",
            "db",
            "--inferences",
            "--type",
            "SubClassOf",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("inferences: rdfs (stale,"), "{}", err(&o));
    sparkles::owl::ofn_read::parse(&out(&o)).expect("parseable stale OFN stdout");

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entity",
            "http://ex.org/Professor",
            "--store",
            "db",
            "--inferences",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("inferences: rdfs (stale,"), "{s}");
}

#[test]
fn entities_entity_and_inferences_over_remote_server() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(
        dir.join("onto.ttl"),
        format!(
            "@prefix ex: <http://ex.org/> .\n\
             @prefix urn: <https://example.org/ns/> .\n\
             {INFER_DATA}\n\
             <urn:item:Professor> a <http://www.w3.org/2002/07/owl#Class> .\n"
        ),
    )
    .unwrap();

    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut server = KillOnDrop(
        Command::new(BIN)
            .current_dir(dir)
            .args([
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--data-dir",
                "data",
            ])
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let start = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(server.0.try_wait().unwrap().is_none(), "server exited");
        assert!(start.elapsed() < Duration::from_secs(30), "server timeout");
        std::thread::sleep(Duration::from_millis(20));
    }
    let url = format!("http://127.0.0.1:{port}");
    loop {
        if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            use std::io::{Read as _, Write as _};
            let _ = stream.write_all(
                b"GET /api/v1/server/live HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            );
            let mut resp = String::new();
            let _ = stream.read_to_string(&mut resp);
            if resp.starts_with("HTTP/1.1 200") {
                break;
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "server not ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let o = sparkles(dir, &["dataset", "create", "onto", "--server", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let o = sparkles(
        dir,
        &["load", "--server", &url, "--dataset", "onto", "onto.ttl"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    // Remote entities listing
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entities",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--kind",
            "Class",
            "--limit",
            "2",
            "--offset",
            "0",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["total"], 5, "{j}");
    assert_eq!(j["next"], 2, "{j}");

    // Existing HTTP clients passing a bare absolute IRI whose scheme matches a configured prefix
    // (`@prefix urn: <https://example.org/ns/>`) still resolve the exact absolute IRI.
    {
        use std::io::{Read as _, Write as _};
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _ = s.write_all(
            b"GET /api/v1/datasets/onto/ontology/entity?iri=urn%3Aitem%3AProfessor HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let mut r = String::new();
        let _ = s.read_to_string(&mut r);
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        assert!(r.contains("\"iri\":\"urn:item:Professor\""), "{r}");
    }

    // Remote CLI preserves explicitly angle-bracketed absolute IRI even when `urn:` is a prefix
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entity",
            "<urn:item:Professor>",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["iri"], "urn:item:Professor", "{j}");

    // Remote entity lookup by full IRI, explicitly bracketed IRI, and configured prefixed name
    for target_iri in [
        "http://ex.org/Professor",
        "<http://ex.org/Professor>",
        "ex:Professor",
    ] {
        let o = sparkles(
            dir,
            &[
                "graph",
                "ontology",
                "entity",
                target_iri,
                "--server",
                &url,
                "--dataset",
                "onto",
                "--assertions",
                "--format",
                "json",
            ],
        );
        assert_eq!(o.status.code(), Some(0), "{target_iri}: {}", err(&o));
        let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(j["iri"], "http://ex.org/Professor", "{target_iri}: {j}");
        assert_eq!(j["assertions"], true, "{target_iri}: {j}");
    }

    // Remote --inferences before materialization (default OFN + JSON summary)
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--inferences",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("inferences: none included"), "{}", err(&o));
    sparkles::owl::ofn_read::parse(&out(&o)).expect("parseable remote OFN stdout");

    // Materialize over HTTP (`POST /api/v1/datasets/onto/reasoning`) and wait for the task to finish
    {
        use std::io::{Read as _, Write as _};
        let body = r#"{"profile":"rdfs"}"#;
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            stream,
            "POST /api/v1/datasets/onto/reasoning HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        assert!(
            resp.starts_with("HTTP/1.1 200") || resp.starts_with("HTTP/1.1 202"),
            "{resp}"
        );
        let wait_start = Instant::now();
        loop {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let _ = s.write_all(
                b"GET /api/v1/datasets/onto/ontology?view=head&inferences=true HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            );
            let mut r = String::new();
            let _ = s.read_to_string(&mut r);
            if r.contains("\"included\":true") {
                break;
            }
            assert!(
                wait_start.elapsed() < Duration::from_secs(30),
                "materialization did not finish: {r}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // Fresh remote inferences across axioms (OFN), entity, and check
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--inferences",
            "--type",
            "SubClassOf",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        err(&o).contains("inferences: fresh; profile=rdfs"),
        "{}",
        err(&o)
    );
    sparkles::owl::ofn_read::parse(&out(&o)).expect("parseable fresh remote OFN");
    assert!(out(&o).contains("SubClassOf("), "{}", out(&o));

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entity",
            "ex:Professor",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--inferences",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["inferences"]["included"], true, "{j}");
    assert_eq!(j["inferences"]["stale"], false, "{j}");
    assert!(
        j["class"]["superClasses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["expression"] == "http://ex.org/Agent"),
        "{j}"
    );

    // Remote summary --inferences, entities --inferences, and check --inferences
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "summary",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--inferences",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["inferences"]["included"], true, "{j}");
    assert_eq!(j["inferences"]["stale"], false, "{j}");

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entities",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--inferences",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["inferences"]["included"], true, "{j}");
    assert_eq!(j["inferences"]["stale"], false, "{j}");

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "check",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--inferences",
            "--profile",
            "el",
            "--format",
            "json",
        ],
    );
    assert_eq!(o.status.code(), Some(1), "{} {}", out(&o), err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["inferences"]["included"], true, "{j}");
    assert_eq!(j["inferences"]["stale"], false, "{j}");
    assert_eq!(j["conforms"], false, "{j}");
    assert!(
        j["reports"][0]["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["graph"] == "urn:x-sparkles:inferred"),
        "{j}"
    );

    // Load an extra triple to make inferences stale, then check remote OFN & entity
    std::fs::write(
        dir.join("extra.ttl"),
        "@prefix : <http://ex.org/> .\n@prefix owl: <http://www.w3.org/2002/07/owl#> .\n:Extra a owl:Class .\n",
    )
    .unwrap();
    let o = sparkles(
        dir,
        &["load", "--server", &url, "--dataset", "onto", "extra.ttl"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--inferences",
            "--type",
            "SubClassOf",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        err(&o).contains("inferences: stale; profile=rdfs"),
        "{}",
        err(&o)
    );
    sparkles::owl::ofn_read::parse(&out(&o)).expect("parseable stale remote OFN");

    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entity",
            "ex:Professor",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--inferences",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(out(&o).contains("inferences: rdfs (stale,"), "{}", out(&o));
}

#[test]
fn entities_entity_and_inferences_headerless_remote_ofn() {
    use std::io::{Read as _, Write as _};
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = "Prefix(:=<http://ex.org/>)\nOntology(<http://ex.org/o>\n  SubClassOf(:Professor :Agent)\n)\n";
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/owl-functional; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let url = format!("http://127.0.0.1:{port}");
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "axioms",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--inferences",
        ],
    );
    handle.join().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        err(&o).contains("freshness unavailable"),
        "expected freshness unavailable on stderr, got: {}",
        err(&o)
    );
    assert!(
        !err(&o).contains("none included"),
        "must not claim none included when header is absent: {}",
        err(&o)
    );
    sparkles::owl::ofn_read::parse(&out(&o)).expect("parseable OFN stdout");
}

#[test]
fn entities_entity_and_inferences_remote_prefix_failure_does_not_fall_through() {
    use std::io::{Read as _, Write as _};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let done = Arc::new(AtomicBool::new(false));
    let entity_called = Arc::new(AtomicBool::new(false));
    let done_bg = Arc::clone(&done);
    let entity_called_bg = Arc::clone(&entity_called);
    let handle = std::thread::spawn(move || {
        while !done_bg.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            if done_bg.load(Ordering::Relaxed) {
                break;
            }
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            if req.starts_with("GET /api/v1/datasets/onto/settings/prefixes ") {
                let body = r#"{"error":"prefix store unavailable"}"#;
                let resp = format!(
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if req.starts_with("GET /api/v1/datasets/onto/ontology/entity") {
                entity_called_bg.store(true, Ordering::Relaxed);
                let body = r#"{"dataset":"onto","iri":"ex:Professor","kinds":["Class"],"labels":[],"annotations":[],"assertions":false,"truncated":false}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        }
    });
    let url = format!("http://127.0.0.1:{port}");
    let o = sparkles(
        dir,
        &[
            "graph",
            "ontology",
            "entity",
            "ex:Professor",
            "--server",
            &url,
            "--dataset",
            "onto",
            "--format",
            "json",
        ],
    );
    done.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    handle.join().unwrap();
    assert_ne!(
        o.status.code(),
        Some(0),
        "failed /api/v1/datasets/onto/settings/prefixes lookup must fail CLI instead of returning a different entity: stdout={} stderr={}",
        out(&o),
        err(&o)
    );
    assert!(
        !entity_called.load(Ordering::Relaxed),
        "CLI must not fall through to /api/v1/datasets/onto/ontology/entity after /api/v1/datasets/onto/settings/prefixes failure"
    );
    assert!(
        err(&o).contains("503") || err(&o).contains("prefix store unavailable"),
        "expected prefix error on stderr, got: {}",
        err(&o)
    );
}

/// A minimum of three and a maximum of two `:r` to `:B` on `:A`, which only a run that
/// counts finds unsatisfiable.
const COUNTING_CLASH: &str = "Prefix(:=<http://ex.org/>)
Ontology(<http://ex.org/o>
Declaration(Class(:A)) Declaration(Class(:B)) Declaration(ObjectProperty(:r))
SubClassOf(:A ObjectMinCardinality(3 :r :B))
SubClassOf(:A ObjectMaxCardinality(2 :r :B))
)
";

fn classification_result(o: &Output) -> serde_json::Value {
    assert_eq!(o.status.code(), Some(0), "{}", err(o));
    let mut result: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let fields = result.as_object_mut().unwrap();
    // Runtime stats and the temporary store and result IDs vary between invocations.
    for key in ["stats", "classificationSource", "resultId"] {
        fields.remove(key);
    }
    result
}

/// The CLI counts by default and ignores the retired counting environment switch.
#[test]
fn classify_counts_by_default() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("count.ofn"), COUNTING_CLASH).unwrap();
    let classify = |set_retired_switch: bool| {
        let mut c = Command::new(BIN);
        c.args([
            "graph",
            "reason",
            "classify",
            "count.ofn",
            "--allow-unsatisfiable",
            "--format",
            "json",
        ])
        .current_dir(dir)
        .env_remove("SPARKLES_SERVER")
        .env_remove("SPARKLES_COUNTING");
        if set_retired_switch {
            c.env("SPARKLES_COUNTING", "0");
        }
        classification_result(&c.output().unwrap())
    };
    let j = classify(false);
    assert_eq!(j["complete"], true, "{j}");
    assert_eq!(j["unsatisfiableCount"], 1, "{j}");
    assert_eq!(classify(true), j);
}

/// The CLI classifies with rooted rules by default and ignores the retired environment switch.
#[test]
fn classify_is_rooted_by_default() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("irl1.ofn"), IRL1).unwrap();
    let classify = |set_retired_switch: bool| {
        let mut c = Command::new(BIN);
        c.args([
            "graph",
            "reason",
            "classify",
            "irl1.ofn",
            "--assertions",
            "--about",
            "http://example.org/irl#K",
            "--format",
            "json",
        ])
        .current_dir(dir)
        .env_remove("SPARKLES_SERVER")
        .env_remove("SPARKLES_ROOTED");
        if set_retired_switch {
            c.env("SPARKLES_ROOTED", "0");
        }
        classification_result(&c.output().unwrap())
    };
    let j = classify(false);
    assert_eq!(j["complete"], true, "{j}");
    assert!(
        j["class"]["superClasses"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("http://example.org/irl#Ans")),
        "{j}"
    );
    assert_eq!(classify(true), j);
}

#[test]
fn iri_mode_controls_owl_file_reads() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("x.ofn"),
        "Ontology(Declaration(Class(<urn:c[1]>)))",
    )
    .unwrap();
    std::fs::write(
        d.path().join("x.owx"),
        r#"<Ontology><Declaration><Class IRI="urn:c[1]"/></Declaration></Ontology>"#,
    )
    .unwrap();
    let run = |mode: Option<&str>, args: &[&str]| {
        let mut cmd = crate::common::cli_isolated_in(d.path());
        cmd.env_remove("SPARKLES_SERVER")
            .env_remove("SPARKLES_IRI_MODE");
        if let Some(mode) = mode {
            cmd.env("SPARKLES_IRI_MODE", mode);
        }
        cmd.args([
            "graph",
            if args[0] == "classify" {
                "reason"
            } else {
                "ontology"
            },
        ])
        .args(args)
        .output()
        .unwrap()
    };
    for path in ["x.ofn", "x.owx"] {
        for mode in [None, Some("strict"), Some("STRICT")] {
            let o = run(mode, &["check", path]);
            assert!(
                !o.status.success() && err(&o).contains("invalid IRI"),
                "{}",
                err(&o)
            );
        }
        let o = run(Some("LeNiEnT"), &["check", path, "--mode", "strict"]);
        assert!(o.status.success(), "{}", err(&o));
        let o = run(
            Some("strict"),
            &["classify", path, "--iri-mode=lenient", "--format", "text"],
        );
        assert!(o.status.success(), "{}", err(&o));
        let o = run(Some("lenient"), &["check", path, "--iri-mode", "strict"]);
        assert!(
            !o.status.success() && err(&o).contains("invalid IRI"),
            "{}",
            err(&o)
        );
        let o = run(
            None,
            &[
                "relax",
                "--input",
                path,
                "--iri-mode",
                "lenient",
                "--output",
                "out.ofn",
            ],
        );
        assert!(o.status.success(), "{}", err(&o));
        let body = std::fs::read_to_string(d.path().join("out.ofn")).unwrap();
        assert!(body.contains("urn:c%5B1%5D"), "{body}");
    }
    let o = run(Some("bogus"), &["check", "x.ofn"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(
        err(&o).contains("--iri-mode") && err(&o).contains("strict or lenient"),
        "{}",
        err(&o)
    );
}
