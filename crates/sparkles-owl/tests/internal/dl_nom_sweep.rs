//! The fixtures that the Nom rule opens to the rooted run (roadmap item 1283). With
//! counting, the rooted run of an ontology whose nominals, inverse properties and
//! at-most restrictions meet once declined it. Each fixture below now runs rooted,
//! and every run must be sound against HermiT and exact when the run takes the fixture
//! whole within its bounds. The ignored sweep writes the state of every fixture that has a
//! HermiT reference, for the lane's comparison with the base.

use sparkles_owl::classify::{Classifier, Consistency, Expansion, Limits};
use sparkles_owl::model::*;
use sparkles_owl::ofn_read;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const THING: &str = "http://www.w3.org/2002/07/owl#Thing";
const NOTHING: &str = "http://www.w3.org/2002/07/owl#Nothing";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn iris(line: &str) -> Vec<String> {
    line.split('<')
        .skip(1)
        .filter_map(|p| p.split_once('>').map(|(iri, _)| iri.to_string()))
        .collect()
}

/// The subsumptions between `classes` that a reference taxonomy entails, and whether the
/// reference is inconsistent.
fn reference(text: &str, classes: &BTreeSet<String>) -> (BTreeSet<(String, String)>, bool) {
    let mut up: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for line in text.lines() {
        let ns = iris(line);
        if line.starts_with("SubClassOf(") && ns.len() == 2 {
            up.entry(ns[0].clone()).or_default().insert(ns[1].clone());
        } else if line.starts_with("EquivalentClasses(") {
            for a in &ns {
                for b in &ns {
                    up.entry(a.clone()).or_default().insert(b.clone());
                }
            }
        }
    }
    let above = |c: &str| -> BTreeSet<String> {
        let mut seen = BTreeSet::from([c.to_string(), THING.to_string()]);
        let mut stack = vec![c.to_string()];
        while let Some(x) = stack.pop() {
            for y in up.get(&x).into_iter().flatten() {
                if seen.insert(y.clone()) {
                    stack.push(y.clone());
                }
            }
        }
        seen
    };
    let inconsistent = above(THING).contains(NOTHING);
    let mut out = BTreeSet::new();
    for a in classes {
        let s = above(a);
        let unsat = inconsistent || s.contains(NOTHING);
        for b in classes {
            if unsat || s.contains(b) || b == THING || a == NOTHING {
                out.insert((a.clone(), b.clone()));
            }
        }
    }
    (out, inconsistent)
}

/// One run's state on a fixture: declined, passed a bound, taken whole, complete, the
/// subsumptions HermiT does not entail and those it misses.
struct Run {
    declined: bool,
    over: bool,
    whole: bool,
    complete: bool,
    extra: usize,
    missing: usize,
    consistency: Consistency,
}

fn run(case: &Path, limits: &Limits) -> Run {
    let want = std::fs::read_to_string(case.with_extension("hermit.ofn")).unwrap();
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
    let (want, inconsistent) = reference(&want, &classes);
    let mut k = Classifier::of(&doc.axioms);
    let out = k.classify(limits).unwrap();
    let mut got = BTreeSet::new();
    for a in &classes {
        for b in &classes {
            if out
                .taxonomy
                .is_subclass(&Class::new(a.as_str()), &Class::new(b.as_str()))
            {
                got.insert((a.clone(), b.clone()));
            }
        }
    }
    let wrong_consistency = match out.consistency {
        Consistency::Consistent => inconsistent,
        Consistency::Inconsistent => !inconsistent,
        _ => false,
    };
    let s = &out.stats;
    Run {
        declined: s.dl_rooted_declined,
        over: s.dl_rooted_over || s.dl_counting_over || s.dl_over_budget,
        whole: k.excluded().is_empty(),
        complete: out.complete,
        extra: got.difference(&want).count() + usize::from(wrong_consistency),
        missing: want.difference(&got).count(),
        consistency: out.consistency,
    }
}

fn limits(threads: usize, expansion: Expansion, counting: bool, dl_steps: bool) -> Limits {
    Limits {
        threads,
        expansion,
        counting,
        rooted: true,
        dl_steps,
        ..Limits::default()
    }
}

/// The 17 opened fixtures that the rooted run with counting takes whole within its bounds,
/// pinned with their expected consistency so a regression to partial or bounded cannot pass.
const WHOLE_OPENED: &[(&str, Consistency)] = &[
    ("dl603/hand-nominal-bounded-count", Consistency::Consistent),
    (
        "dl603/hand-nominal-predecessor-cases",
        Consistency::Consistent,
    ),
    ("dl603/sroiq-000", Consistency::Consistent),
    ("dl603/sroiq-002", Consistency::Consistent),
    ("dl603/sroiq-003", Consistency::Consistent),
    ("dl603/sroiq-008", Consistency::Consistent),
    ("dl603/sroiq-010", Consistency::Consistent),
    ("dl603/sroiq-012", Consistency::Consistent),
    ("dl603/sroiq-014", Consistency::Inconsistent),
    ("dl603/sroiq-018", Consistency::Consistent),
    ("dl603/sroiq-020", Consistency::Consistent),
    ("dl603/sroiq-022", Consistency::Consistent),
    ("dl603/sroiq-027", Consistency::Consistent),
    ("dl603/sroiq-036", Consistency::Consistent),
    ("dl603/sroiq-038", Consistency::Consistent),
    ("dl603/sroiq-042", Consistency::Consistent),
    ("dl603/sroiq-047", Consistency::Consistent),
];

/// The remaining 15 opened fixtures that currently leave out other axioms or pass a bound:
/// verify they stay non-declined, sound against HermiT, and schedule-consistent when in bounds.
const OTHER_OPENED: &[&str] = &[
    "dl603/sroiq-001",
    "dl603/sroiq-007",
    "dl603/sroiq-011",
    "dl603/sroiq-015",
    "dl603/sroiq-017",
    "dl603/sroiq-019",
    "dl603/sroiq-021",
    "dl603/sroiq-026",
    "dl603/sroiq-029",
    "dl603/sroiq-034",
    "dl603/sroiq-037",
    "dl603/sroiq-039",
    "dl603/sroiq-040",
    "dl603/sroiq-046",
    "dl603/sroiq-049",
];

/// Small whole fixtures also exercised under concurrent Nom saturation (`dl_steps: false`).
const CONCURRENT_OPENED: &[(&str, Consistency)] = &[
    ("dl603/hand-nominal-bounded-count", Consistency::Consistent),
    (
        "dl603/hand-nominal-predecessor-cases",
        Consistency::Consistent,
    ),
    ("dl603/sroiq-014", Consistency::Inconsistent),
];

#[test]
fn the_fixtures_the_nom_rule_opens_run_rooted_and_agree_with_hermit() {
    let mut failures = Vec::new();
    for &(name, want_consistency) in WHOLE_OPENED {
        let case = root().join(format!("{name}.ofn"));
        for (threads, expansion) in [
            (1, Expansion::Cautious),
            (4, Expansion::Cautious),
            (1, Expansion::Eager),
            (4, Expansion::Eager),
        ] {
            let r = run(&case, &limits(threads, expansion, true, true));
            if r.declined {
                failures.push(format!("{name}: the rooted run declined"));
            }
            if r.over {
                failures.push(format!("{name}: passed a bound (expected in-bound whole)"));
            }
            if !r.whole {
                failures.push(format!("{name}: excluded axioms (expected whole)"));
            }
            if !r.complete {
                failures.push(format!("{name}: incomplete (expected complete)"));
            }
            if r.extra != 0 {
                failures.push(format!("{name}: {} answers HermiT does not give", r.extra));
            }
            if r.missing != 0 {
                failures.push(format!("{name}: {} subsumptions missing", r.missing));
            }
            if r.consistency != want_consistency {
                failures.push(format!(
                    "{name}: expected {:?}, got {:?}",
                    want_consistency, r.consistency
                ));
            }
        }
    }
    for name in OTHER_OPENED {
        let case = root().join(format!("{name}.ofn"));
        let mut answers = Vec::new();
        for (threads, expansion) in [
            (1, Expansion::Cautious),
            (4, Expansion::Cautious),
            (1, Expansion::Eager),
            (4, Expansion::Eager),
        ] {
            let r = run(&case, &limits(threads, expansion, true, true));
            if r.declined {
                failures.push(format!("{name}: the rooted run declined"));
            }
            if r.extra != 0 {
                failures.push(format!("{name}: {} answers HermiT does not give", r.extra));
            }
            if r.whole && !r.over && r.missing != 0 {
                failures.push(format!("{name}: {} subsumptions missing", r.missing));
            }
            if !r.over {
                answers.push((r.consistency, r.missing));
            }
        }
        if answers.windows(2).any(|w| w[0] != w[1]) {
            failures.push(format!("{name}: the answer depends on the schedule"));
        }
    }
    for &(name, want_consistency) in CONCURRENT_OPENED {
        let case = root().join(format!("{name}.ofn"));
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let r = run(&case, &limits(4, expansion, true, false));
            if r.declined
                || r.over
                || !r.whole
                || !r.complete
                || r.extra != 0
                || r.missing != 0
                || r.consistency != want_consistency
            {
                failures.push(format!(
                    "{name} (concurrent 4t {expansion:?} dl_steps=false): declined={} over={} whole={} complete={} extra={} missing={} consistency={:?}",
                    r.declined, r.over, r.whole, r.complete, r.extra, r.missing, r.consistency
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Writes one line per fixture with a HermiT reference to the file that
/// `NOM_SWEEP_OUT` names, with counting on unless `NOM_SWEEP_COUNTING` is `off`.
#[test]
#[ignore = "a sweep for the lane's comparison with the base"]
fn sweep() {
    let out = std::env::var("NOM_SWEEP_OUT").expect("NOM_SWEEP_OUT");
    let counting = std::env::var("NOM_SWEEP_COUNTING").map_or(true, |v| v != "off");
    let dirs = [
        "dl603",
        "dl712",
        "dl897",
        "dl1324",
        "dl_repair_bounds",
        "horn_ranges",
    ];
    let mut lines =
        vec!["case\tdeclined\tover\twhole\tcomplete\textra\tmissing\tconsistency".to_string()];
    for d in dirs {
        let mut cases: Vec<PathBuf> = std::fs::read_dir(root().join(d))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".ofn") && n.matches('.').count() == 1)
            })
            .filter(|p| p.with_extension("hermit.ofn").exists())
            .collect();
        cases.sort();
        for case in cases {
            let stem = case.file_stem().unwrap().to_str().unwrap().to_string();
            let r = run(&case, &limits(1, Expansion::Cautious, counting, true));
            lines.push(format!(
                "{d}/{stem}\t{}\t{}\t{}\t{}\t{}\t{}\t{:?}",
                r.declined, r.over, r.whole, r.complete, r.extra, r.missing, r.consistency
            ));
        }
    }
    std::fs::write(out, lines.join("\n") + "\n").unwrap();
}
