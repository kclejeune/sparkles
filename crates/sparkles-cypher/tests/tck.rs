//! The openCypher TCK (spec F01 §12): the read scenarios of a checkout that
//! `SPARKLES_TCK_DIR` names, which `mise run test:tck` fetches. Without the variable the
//! run is skipped, unless `SPARKLES_TCK_REQUIRED` is set, which the task does.
//!
//! A scenario passes, or `tck-exclusions.txt` lists it with a reason. A reason excuses only
//! the kind of failure that it explains. A panic, an engine error, a graph that does not
//! load and a gap in the harness fail the run whatever the list says. So do an excluded
//! scenario that passes, an entry without a scenario, an unknown reason and a checkout with
//! fewer scenarios than the pinned one. With
//! `SPARKLES_TCK_SUGGEST=1` the run prints an entry for each scenario that fails and is not
//! listed.
//!
//! The harness compares numbers by value, so it does not tell `1` from `1.0`, and it
//! compares a list in a node's properties without its order, since RDF keeps neither.

mod support;

use serde_json::{Map, Value as J};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::store::Store;
use sparkles_cypher::settings::Settings;
use sparkles_cypher::{Code, CypherError, FactsCache, Format, Options, prepare};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use support::gherkin::{self, Scenario};
use support::graph::Graph;
use support::value::{self, V, matches};

/// The feature directories of Phase 1.
const SCOPE: [&str; 22] = [
    "clauses/match",
    "clauses/match-where",
    "clauses/return",
    "clauses/return-orderby",
    "clauses/return-skip-limit",
    "clauses/union",
    "clauses/unwind",
    "clauses/with",
    "clauses/with-orderBy",
    "clauses/with-skip-limit",
    "clauses/with-where",
    "expressions/aggregation",
    "expressions/boolean",
    "expressions/comparison",
    "expressions/conditional",
    "expressions/graph",
    "expressions/literals",
    "expressions/mathematical",
    "expressions/null",
    "expressions/pattern",
    "expressions/string",
    "expressions/typeConversion",
];

/// The examples in those directories at the commit that `scripts/fetch-test-suites.sh`
/// pins. A run that finds fewer has not read the suite.
const SCENARIOS: usize = 1560;

/// Every reason an exclusion can have, with the one kind of failure that it explains.
const REASONS: [(&str, Kind, &str); 12] = [
    (
        "division-by-zero",
        Kind::Wrong,
        "integer division by zero is null",
    ),
    ("integer-identifiers", Kind::Wrong, "id() is a string"),
    (
        "integer-overflow",
        Kind::Wrong,
        "integers have no 64-bit limit",
    ),
    (
        "later-phase",
        Kind::Unsupported,
        "a feature of a later phase",
    ),
    (
        "list-property",
        Kind::Wrong,
        "RDF has no order of a property's values",
    ),
    (
        "numeric-distinct",
        Kind::Wrong,
        "DISTINCT and grouping keep the datatype",
    ),
    (
        "parameter-value",
        Kind::Early,
        "a parameter's value is checked while the query compiles",
    ),
    (
        "path-multiplicity",
        Kind::Wrong,
        "an unbounded pattern gives each end once",
    ),
    (
        "reifier-node",
        Kind::Wrong,
        "an unconstrained node pattern matches reifiers",
    ),
    (
        "runtime-type-error",
        Kind::Wrong,
        "a type error at run time is null",
    ),
    (
        "setup",
        Kind::Setup,
        "the test's graph loader does not run this setup",
    ),
    ("writes", Kind::Writes, "Cypher is read-only"),
];

const EXCLUSIONS: &str = include_str!("tck-exclusions.txt");

/// The reason of each excluded scenario. `Name[1]#*` stands for every example.
fn exclusions(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        let (key, reason) = (words.next().unwrap(), words.next().unwrap_or(""));
        assert!(
            REASONS.iter().any(|(r, ..)| *r == reason),
            "{key}: '{reason}' is not a reason"
        );
        let old = out.insert(key.to_string(), reason.to_string());
        assert!(old.is_none(), "{key} is listed twice");
    }
    out
}

/// How a scenario fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// the graph loader has no support for a statement that builds the graph
    Setup,
    /// the query is refused because it writes
    Writes,
    /// the query is refused as one that Sparkles does not support
    Unsupported,
    /// the query is refused for another cause than the scenario expects
    Refused,
    /// the expected error, raised at compile time in place of run time
    Early,
    /// the answer is not the expected one, or stands in place of an error
    Wrong,
    /// a panic, an engine error or a fault of the harness, which nothing excuses
    Broken,
}

#[derive(Debug)]
struct Failure {
    message: String,
    kind: Kind,
}

fn failure(kind: Kind, message: impl Into<String>) -> Failure {
    Failure {
        message: message.into(),
        kind,
    }
}

/// A fault that no exclusion covers.
fn broken(message: impl Into<String>) -> Failure {
    failure(Kind::Broken, message)
}

fn wrong(message: impl Into<String>) -> Failure {
    failure(Kind::Wrong, message)
}

/// The clauses that Sparkles refuses because Cypher is read-only.
const WRITES: [&str; 6] = [
    "CREATE",
    "MERGE",
    "SET",
    "REMOVE",
    "DELETE",
    "DETACH DELETE",
];

/// What a query's error says about the scenario it stopped.
fn kind_of(e: &CypherError) -> Kind {
    let CypherError::Query(d) = e else {
        return Kind::Broken;
    };
    match d.code {
        Code::Unsupported
            if d.members
                .get("feature")
                .and_then(J::as_str)
                .is_some_and(|f| WRITES.contains(&f)) =>
        {
            Kind::Writes
        }
        Code::Unsupported | Code::UnboundedPath | Code::PathTooLong => Kind::Unsupported,
        _ => Kind::Refused,
    }
}

/// The problem that a scenario's outcome is, if any, given the reason that excludes it.
fn problem(done: &Result<(), Failure>, reason: Option<&str>) -> Option<String> {
    match (done, reason) {
        (Ok(()), None) => None,
        (Ok(()), Some(reason)) => Some(format!("passes, and is excluded for {reason}")),
        (Err(f), None) => Some(f.message.clone()),
        (Err(f), Some(reason)) => {
            let covered = REASONS.iter().any(|(r, k, _)| *r == reason && *k == f.kind);
            (!covered).then(|| {
                format!(
                    "{reason} does not cover this failure ({:?}): {}",
                    f.kind, f.message
                )
            })
        }
    }
}

/// The checkout to run. Its absence is a fault when the run is required.
fn checkout(dir: Option<OsString>, required: bool) -> Result<Option<OsString>, String> {
    match dir.filter(|d| !d.is_empty()) {
        Some(d) => Ok(Some(d)),
        None if required => {
            Err("SPARKLES_TCK_REQUIRED is set and SPARKLES_TCK_DIR names no checkout".into())
        }
        None => Ok(None),
    }
}

fn run(s: &Scenario) -> Result<(), Failure> {
    let mut graph = Graph::default();
    let mut parameters = Map::new();
    let mut answer: Option<Result<J, (CypherError, bool)>> = None;
    for step in &s.steps {
        let text = step.text.as_str();
        match text {
            "an empty graph" | "any graph" => {}
            "having executed:" => graph
                .execute(&step.doc)
                .map_err(|e| failure(Kind::Setup, format!("setup: {e}")))?,
            "parameters are:" => {
                for row in &step.table {
                    let [name, v] = row.as_slice() else {
                        return Err(broken("a parameter is not a name and a value"));
                    };
                    let v = value::parse(v).map_err(broken)?;
                    parameters.insert(name.clone(), v.to_json().map_err(broken)?);
                }
            }
            "executing query:" => answer = Some(ask(&graph, &step.doc, &parameters)),
            // a refused write and an answered read both leave the graph as it was
            "no side effects" => {}
            "the side effects should be:" => {
                return Err(failure(Kind::Writes, "the scenario writes"));
            }
            _ if text.starts_with("the result should be") => match answer.take() {
                Some(Ok(a)) => check(&a, text, &step.table)?,
                Some(Err((e, _))) => {
                    return Err(failure(kind_of(&e), format!("refused: {e}")));
                }
                None => return Err(broken("no query ran")),
            },
            _ if text.contains(" should be raised at ") => {
                refused(answer.take(), text)?;
            }
            _ => return Err(broken(format!("the harness has no step '{text}'"))),
        }
    }
    Ok(())
}

/// The Cypher JSON of a query, or its error and whether the compiler raised it.
fn ask(graph: &Graph, query: &str, parameters: &Map<String, J>) -> Result<J, (CypherError, bool)> {
    let store = Store::in_memory(Default::default());
    store
        .load(&[Source::from_bytes(
            graph.turtle().into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .expect("the scenario's graph loads");
    let settings = Arc::new(Settings {
        namespace: Some(support::graph::NAMESPACE.to_string()),
        ..Default::default()
    });
    let options = Options {
        query: QueryOptions {
            timeout: Some(Duration::from_secs(60)),
            ..Default::default()
        },
        ..Default::default()
    };
    let facts = FactsCache::default();
    let prepared = prepare(
        store.snapshot(),
        &facts,
        settings,
        query,
        parameters,
        &options,
    )
    .map_err(|e| (e, true))?;
    let bytes = prepared
        .run(true)
        .and_then(|mut a| a.write(Vec::new(), Format::Json, J::Null, false))
        .map_err(|e| (e, false))?;
    Ok(serde_json::from_slice(&bytes).expect("the answer is JSON"))
}

/// `a SyntaxError should be raised at compile time: UndefinedVariable`
fn refused(answer: Option<Result<J, (CypherError, bool)>>, step: &str) -> Result<(), Failure> {
    let (kind, rest) = step
        .split_once(" should be raised at ")
        .ok_or_else(|| broken("an unknown error step"))?;
    let kind = kind.rsplit(' ').next().unwrap_or(kind);
    let (phase, detail) = rest.split_once(": ").unwrap_or((rest, "*"));
    match answer {
        None => Err(broken("no query ran")),
        Some(Ok(a)) => Err(wrong(format!("answered {a} in place of {detail}"))),
        Some(Err((CypherError::Engine(e), _))) => Err(broken(format!("the engine failed: {e}"))),
        Some(Err((e, compiling))) => {
            let CypherError::Query(d) = &e else {
                unreachable!("the engine's errors are above");
            };
            // a wildcard leaves the detail open and not the type
            if d.kind != kind || (detail != "*" && d.detail != detail) {
                return Err(failure(
                    kind_of(&e),
                    format!(
                        "{}: {} for {kind}: {detail}: {}",
                        d.kind, d.detail, d.message
                    ),
                ));
            }
            match (phase, compiling) {
                ("compile time", true) | ("runtime", false) | ("any time", _) => Ok(()),
                ("compile time", false) => Err(failure(
                    Kind::Refused,
                    format!("{detail} was raised at run time"),
                )),
                ("runtime", true) => Err(failure(
                    Kind::Early,
                    format!("{detail} was raised at compile time"),
                )),
                _ => Err(broken(format!("the harness has no phase '{phase}'"))),
            }
        }
    }
}

fn check(answer: &J, step: &str, table: &[Vec<String>]) -> Result<(), Failure> {
    let fields: Vec<&str> = answer["data"]["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(J::as_str)
        .collect();
    let rows = answer["data"]["values"]
        .as_array()
        .ok_or_else(|| broken("no values"))?;
    if step == "the result should be empty" {
        return match rows.len() {
            0 => Ok(()),
            n => Err(wrong(format!("{n} rows in place of none"))),
        };
    }
    let [header, expected @ ..] = table else {
        return Err(broken("the scenario has no result table"));
    };
    let columns = header
        .iter()
        .map(|h| {
            fields
                .iter()
                .position(|f| f == h)
                .ok_or_else(|| wrong(format!("no column '{h}' in {fields:?}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if columns.len() != fields.len() {
        return Err(wrong(format!("the columns are {fields:?}")));
    }
    let expected = expected
        .iter()
        .map(|row| row.iter().map(|c| value::parse(c)).collect())
        .collect::<Result<Vec<Vec<V>>, String>>()
        .map_err(broken)?;
    if expected.len() != rows.len() {
        return Err(wrong(format!(
            "{} rows in place of {}: {rows:?}",
            rows.len(),
            expected.len()
        )));
    }
    let any_list_order = step.contains("ignoring element order for lists");
    let same = |want: &[V], got: &J| {
        want.iter()
            .zip(&columns)
            .all(|(v, c)| matches(v, &got[*c], any_list_order))
    };
    if step.starts_with("the result should be, in order") {
        for (want, got) in expected.iter().zip(rows) {
            if !same(want, got) {
                return Err(wrong(format!("{got} in place of {want:?}")));
            }
        }
        return Ok(());
    }
    let mut left: Vec<&J> = rows.iter().collect();
    for want in &expected {
        match left.iter().position(|got| same(want, got)) {
            Some(i) => {
                left.swap_remove(i);
            }
            None => return Err(wrong(format!("no row {want:?} in {left:?}"))),
        }
    }
    Ok(())
}

#[test]
fn read_scenarios_pass_or_have_a_reason() {
    let excluded = exclusions(EXCLUSIONS);
    let dir = checkout(
        std::env::var_os("SPARKLES_TCK_DIR"),
        std::env::var_os("SPARKLES_TCK_REQUIRED").is_some(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let Some(dir) = dir else {
        eprintln!("SPARKLES_TCK_DIR is not set, so the openCypher TCK did not run");
        return;
    };
    let suggest = std::env::var_os("SPARKLES_TCK_SUGGEST").is_some();
    let features = Path::new(&dir).join("features");
    let mut scenarios = Vec::new();
    for scope in SCOPE {
        let mut files: Vec<_> = std::fs::read_dir(features.join(scope))
            .unwrap_or_else(|e| panic!("{scope}: {e}"))
            .map(|f| f.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "feature"))
            .collect();
        files.sort();
        assert!(!files.is_empty(), "{scope} has no features");
        for f in files {
            let name = f.file_stem().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&f).unwrap();
            scenarios.extend(gherkin::scenarios(&name, &text));
        }
    }
    assert!(
        scenarios.len() >= SCENARIOS,
        "{} holds {} of the {SCENARIOS} scenarios",
        features.display(),
        scenarios.len()
    );

    let mut problems = Vec::new();
    let mut reasons: BTreeMap<&str, usize> = BTreeMap::new();
    let mut used: BTreeMap<&str, usize> = BTreeMap::new();
    let mut passed = 0;
    for s in &scenarios {
        let every = s.key.split_once('#').map(|(k, _)| format!("{k}#*"));
        let entry = excluded
            .get_key_value(&s.key)
            .or_else(|| every.and_then(|k| excluded.get_key_value(&k)));
        if let Some((k, _)) = entry {
            *used.entry(k.as_str()).or_default() += 1;
        }
        // a panic breaks its own scenario, and the others still run
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(s)))
            .unwrap_or_else(|_| Err(broken("the query panicked")));
        let reason = entry.map(|(_, r)| r.as_str());
        if let Some(p) = problem(&done, reason) {
            problems.push(format!("{} {}: {p}", s.key, s.title));
        } else if let Some(r) = reason {
            *reasons.entry(r).or_default() += 1;
        } else {
            passed += 1;
        }
        if let (true, None, Err(f)) = (suggest, reason, &done)
            && f.kind != Kind::Broken
        {
            let reason = match f.kind {
                Kind::Unsupported => "later-phase",
                Kind::Writes => "writes",
                Kind::Setup => "setup",
                _ => "?",
            };
            println!("{} {reason} {}", s.key, f.message);
        }
    }
    for k in excluded.keys() {
        if !used.contains_key(k.as_str()) {
            problems.push(format!("{k}: no such scenario"));
        }
    }
    let skipped: usize = reasons.values().sum();
    println!(
        "openCypher TCK: {} scenarios, {passed} passed, {skipped} excluded",
        scenarios.len()
    );
    for (reason, n) in &reasons {
        let text = REASONS.iter().find(|(r, ..)| r == reason).unwrap().2;
        println!("  {n:4} {reason}: {text}");
    }
    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn the_exclusions_have_known_reasons() {
    assert!(!exclusions(EXCLUSIONS).is_empty());
    for bad in ["Match1[1] unknown", "Match1[1]", "A[1] writes\nA[1] setup"] {
        assert!(
            std::panic::catch_unwind(|| exclusions(bad)).is_err(),
            "{bad}"
        );
    }
}

/// A reason covers its own kind of failure and nothing that is broken.
#[test]
fn an_exclusion_excuses_one_kind_of_failure() {
    let kinds = [
        Kind::Setup,
        Kind::Writes,
        Kind::Unsupported,
        Kind::Refused,
        Kind::Early,
        Kind::Wrong,
        Kind::Broken,
    ];
    for (reason, covered, _) in REASONS {
        assert_ne!(covered, Kind::Broken, "{reason}");
        for kind in kinds {
            let done = Err(failure(kind, "it failed"));
            assert_eq!(
                problem(&done, Some(reason)).is_none(),
                kind == covered,
                "{reason}: {kind:?}"
            );
            assert!(problem(&done, None).is_some());
        }
        assert!(problem(&Ok(()), Some(reason)).is_some());
    }
    assert!(problem(&Ok(()), None).is_none());
}

#[test]
fn a_required_run_needs_a_checkout() {
    assert_eq!(checkout(None, false), Ok(None));
    assert_eq!(checkout(Some("x".into()), true), Ok(Some("x".into())));
    assert!(checkout(None, true).is_err());
    assert!(checkout(Some(OsString::new()), true).is_err());
}

#[test]
fn failures_have_their_kind() {
    let feature = r#"
Feature: Demo - Demo

  Scenario: [1] A setup that the loader does not run
    Given an empty graph
    And having executed:
      """
      MATCH (a) WHERE a.x = 1 CREATE (a)-[:T]->(:B)
      """

  Scenario: [2] A write
    When executing query:
      """
      CREATE (a) RETURN a
      """
    Then the result should be, in any order:
      | a  |
      | () |

  Scenario: [3] A later feature
    When executing query:
      """
      RETURN [1, 2][0] AS x
      """
    Then the result should be, in any order:
      | x |
      | 1 |

  Scenario: [4] A refused query
    When executing query:
      """
      RETURN y AS x
      """
    Then the result should be, in any order:
      | x |
      | 1 |

  Scenario: [5] A wrong answer
    When executing query:
      """
      RETURN 2 AS x
      """
    Then the result should be, in any order:
      | x |
      | 1 |

  Scenario: [6] An answer in place of an error
    When executing query:
      """
      RETURN 2 AS x
      """
    Then a SyntaxError should be raised at compile time: UndefinedVariable

  Scenario: [7] A step that the harness does not have
    Given a strange graph
"#;
    let kinds: Vec<Kind> = gherkin::scenarios("Demo2", feature)
        .iter()
        .map(|s| run(s).unwrap_err().kind)
        .collect();
    assert_eq!(
        kinds,
        [
            Kind::Setup,
            Kind::Writes,
            Kind::Unsupported,
            Kind::Refused,
            Kind::Wrong,
            Kind::Wrong,
            Kind::Broken,
        ]
    );
    assert_eq!(
        kind_of(&CypherError::Engine(sparkles_core::Error::Timeout)),
        Kind::Broken
    );
}

/// An error counts only with its type and in its phase.
#[test]
fn an_error_matches_its_type_and_phase() {
    let feature = |step: &str| {
        format!(
            "Feature: Demo\n\n  Scenario: [1] An error\n    When executing query:\n      \"\"\"\n      RETURN x\n      \"\"\"\n    Then a {step}\n"
        )
    };
    let kind = |step: &str| {
        let scenarios = gherkin::scenarios("Demo3", &feature(step));
        run(&scenarios[0]).err().map(|f| f.kind)
    };
    for (step, want) in [
        (
            "SyntaxError should be raised at compile time: UndefinedVariable",
            None,
        ),
        ("SyntaxError should be raised at compile time: *", None),
        ("SyntaxError should be raised at any time: *", None),
        (
            "TypeError should be raised at compile time: *",
            Some(Kind::Refused),
        ),
        (
            "TypeError should be raised at any time: *",
            Some(Kind::Refused),
        ),
        (
            "SyntaxError should be raised at compile time: InvalidArgumentType",
            Some(Kind::Refused),
        ),
        (
            "SyntaxError should be raised at runtime: UndefinedVariable",
            Some(Kind::Early),
        ),
        (
            "SyntaxError should be raised at runtime: *",
            Some(Kind::Early),
        ),
        (
            "SyntaxError should be raised at dinner: *",
            Some(Kind::Broken),
        ),
    ] {
        assert_eq!(kind(step), want, "{step}");
    }
}

#[test]
fn a_scenario_runs_end_to_end() {
    let feature = r#"
Feature: Demo - Demo

  Background:
    Given an empty graph
    And having executed:
      """
      CREATE (a:A {name: 'a', list: [1, 2]})-[:T {n: 1}]->(b:B)
      CREATE (a)-[:T {n: 2}]->(b)
      """

  Scenario: [1] A path
    When executing query:
      """
      MATCH p = (:A)-[:T {n: 1}]->(:B) RETURN p
      """
    Then the result should be, in any order:
      | p                                                    |
      | <(:A {name: 'a', list: [2, 1]})-[:T {n: 1}]->(:B)> |
    And no side effects

  Scenario Outline: [2] Counting
    And parameters are:
      | min | <min> |
    When executing query:
      """
      MATCH ()-[t:T]->() WHERE t.n >= $min RETURN count(t) AS <name>
      """
    Then the result should be, in order:
      | <name> |
      | <n>    |

    Examples:
      | min | name | n |
      | 1   | x    | 2 |
      | 2   | y    | 1 |

  Scenario: [3] An error
    When executing query:
      """
      RETURN x
      """
    Then a SyntaxError should be raised at compile time: UndefinedVariable
"#;
    let scenarios = gherkin::scenarios("Demo1", feature);
    let keys: Vec<&str> = scenarios.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["Demo1[1]", "Demo1[2]#1", "Demo1[2]#2", "Demo1[3]"]);
    for s in &scenarios {
        if let Err(f) = run(s) {
            panic!("{}: {}", s.key, f.message);
        }
    }
}
