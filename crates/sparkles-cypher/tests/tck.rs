//! The openCypher TCK (spec F01 §12): the read scenarios of a checkout that
//! `SPARKLES_TCK_DIR` names, which `mise run test:tck` fetches. Without the variable the
//! run is skipped.
//!
//! A scenario passes, or `tck-exclusions.txt` lists it with a reason. An excluded scenario
//! that passes, an entry without a scenario and an unknown reason fail the run. With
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
use sparkles_cypher::{CypherError, FactsCache, Format, Options, prepare};
use std::collections::BTreeMap;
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

/// Every reason an exclusion can have.
const REASONS: [(&str, &str); 11] = [
    ("division-by-zero", "integer division by zero is null"),
    ("integer-identifiers", "id() is a string"),
    ("integer-overflow", "integers have no 64-bit limit"),
    ("later-phase", "a feature of a later phase"),
    ("list-property", "RDF has no order of a property's values"),
    (
        "numeric-distinct",
        "DISTINCT and grouping keep the datatype",
    ),
    (
        "path-multiplicity",
        "an unbounded pattern gives each end once",
    ),
    (
        "reifier-node",
        "an unconstrained node pattern matches reifiers",
    ),
    ("runtime-type-error", "a type error at run time is null"),
    ("setup", "the test's graph loader does not run this setup"),
    ("writes", "Cypher is read-only"),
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
            REASONS.iter().any(|(r, _)| *r == reason),
            "{key}: '{reason}' is not a reason"
        );
        let old = out.insert(key.to_string(), reason.to_string());
        assert!(old.is_none(), "{key} is listed twice");
    }
    out
}

struct Failure {
    message: String,
    /// whether Sparkles refused the query as one it does not support
    unsupported: bool,
}

fn failure(message: impl Into<String>) -> Failure {
    Failure {
        message: message.into(),
        unsupported: false,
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
                .map_err(|e| failure(format!("setup: {e}")))?,
            "parameters are:" => {
                for row in &step.table {
                    let [name, v] = row.as_slice() else {
                        return Err(failure("a parameter is not a name and a value"));
                    };
                    let v = value::parse(v).map_err(failure)?;
                    parameters.insert(name.clone(), v.to_json().map_err(failure)?);
                }
            }
            "executing query:" => answer = Some(ask(&graph, &step.doc, &parameters)),
            // a refused write and an answered read both leave the graph as it was
            "no side effects" => {}
            "the side effects should be:" => return Err(failure("the scenario writes")),
            _ if text.starts_with("the result should be") => match answer.take() {
                Some(Ok(a)) => check(&a, text, &step.table).map_err(failure)?,
                Some(Err((e, _))) => {
                    let unsupported = matches!(&e, CypherError::Query(d)
                        if matches!(d.code.as_str(),
                            "cypher-unsupported" | "cypher-unbounded-path" | "cypher-path-too-long"));
                    return Err(Failure {
                        message: format!("refused: {e}"),
                        unsupported,
                    });
                }
                None => return Err(failure("no query ran")),
            },
            _ if text.contains(" should be raised at ") => {
                refused(answer.take(), text)?;
            }
            _ => return Err(failure(format!("the harness has no step '{text}'"))),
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
        .ok_or_else(|| failure("an unknown error step"))?;
    let kind = kind.rsplit(' ').next().unwrap_or(kind);
    let (phase, detail) = rest.split_once(": ").unwrap_or((rest, "*"));
    match answer {
        None => Err(failure("no query ran")),
        Some(Ok(a)) => Err(failure(format!("answered {a} in place of {detail}"))),
        Some(Err((CypherError::Engine(e), _))) => Err(failure(format!("the engine failed: {e}"))),
        Some(Err((CypherError::Query(d), compiling))) => {
            if (d.kind, d.detail) != (kind, detail) && detail != "*" {
                return Err(Failure {
                    unsupported: d.code.as_str() == "cypher-unsupported",
                    message: format!(
                        "{}: {} for {kind}: {detail}: {}",
                        d.kind, d.detail, d.message
                    ),
                });
            }
            if phase == "compile time" && !compiling {
                return Err(failure(format!("{detail} was raised at run time")));
            }
            Ok(())
        }
    }
}

fn check(answer: &J, step: &str, table: &[Vec<String>]) -> Result<(), String> {
    let fields: Vec<&str> = answer["data"]["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(J::as_str)
        .collect();
    let rows = answer["data"]["values"].as_array().ok_or("no values")?;
    if step == "the result should be empty" {
        return match rows.len() {
            0 => Ok(()),
            n => Err(format!("{n} rows in place of none")),
        };
    }
    let [header, expected @ ..] = table else {
        return Err("the scenario has no result table".into());
    };
    let columns = header
        .iter()
        .map(|h| {
            fields
                .iter()
                .position(|f| f == h)
                .ok_or(format!("no column '{h}' in {fields:?}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if columns.len() != fields.len() {
        return Err(format!("the columns are {fields:?}"));
    }
    let expected = expected
        .iter()
        .map(|row| row.iter().map(|c| value::parse(c)).collect())
        .collect::<Result<Vec<Vec<V>>, String>>()?;
    if expected.len() != rows.len() {
        return Err(format!(
            "{} rows in place of {}: {rows:?}",
            rows.len(),
            expected.len()
        ));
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
                return Err(format!("{got} in place of {want:?}"));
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
            None => return Err(format!("no row {want:?} in {left:?}")),
        }
    }
    Ok(())
}

#[test]
fn read_scenarios_pass_or_have_a_reason() {
    let excluded = exclusions(EXCLUSIONS);
    let Some(dir) = std::env::var_os("SPARKLES_TCK_DIR") else {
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
        // a panic is a failure of its scenario
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(s)))
            .unwrap_or_else(|_| Err(failure("the query panicked")));
        match (done, entry) {
            (Ok(()), None) => passed += 1,
            (Ok(()), Some((k, _))) => problems.push(format!("{k}: {} passes", s.key)),
            (Err(_), Some((_, reason))) => *reasons.entry(reason.as_str()).or_default() += 1,
            (Err(f), None) => {
                if suggest {
                    let reason = if f.unsupported { "later-phase" } else { "?" };
                    println!("{} {reason} {}", s.key, f.message);
                }
                problems.push(format!("{} {}: {}", s.key, s.title, f.message));
            }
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
        let text = REASONS.iter().find(|(r, _)| r == reason).unwrap().1;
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
