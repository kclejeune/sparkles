//! `sparkles infer` updates the previous materialization incrementally, run as the real
//! binary: each run is a new process, so the closure comes from the database.

use crate::common::{self, stderr};
use std::process::Output;

#[track_caller]
fn expect(args: &[&str], code: i32) -> Output {
    common::expect_exit(
        common::cli()
            .args(args)
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE"),
        code,
        args,
    )
}

#[test]
fn infer_runs_incrementally() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(
        &data,
        "@prefix ex: <http://ex.org/> .
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
         ex:C rdfs:subClassOf ex:B . ex:B rdfs:subClassOf ex:A . ex:x a ex:C .",
    )
    .unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    expect(
        &["load", "--create", "--store", &db, data.to_str().unwrap()],
        0,
    );
    let o = expect(
        &[
            "graph",
            "reason",
            "run",
            "--store",
            &db,
            "--profile",
            "rdfs-simple",
        ],
        0,
    );
    assert!(stderr(&o).contains("full, "), "{}", stderr(&o));
    expect(
        &[
            "update",
            "--store",
            &db,
            "PREFIX ex: <http://ex.org/> DELETE DATA { ex:x a ex:C } ; INSERT DATA { ex:y a ex:B }",
        ],
        0,
    );
    let o = expect(
        &[
            "graph",
            "reason",
            "run",
            "--store",
            &db,
            "--profile",
            "rdfs-simple",
        ],
        0,
    );
    let e = stderr(&o);
    assert!(
        e.contains("incremental: 1 explicit triples added, 1 removed") && e.contains("-2"),
        "{e}"
    );
    let o = expect(
        &[
            "graph", "reason", "status", "--store", &db, "--format", "json",
        ],
        0,
    );
    let s: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(s["run"]["method"], "incremental", "{s}");
    assert_eq!(s["run"]["changes"]["source"], "store", "{s}");
    // the result is what a full run gives
    let q = "SELECT ?s ?o { GRAPH <urn:x-sparkles:inferred> { ?s a ?o } } ORDER BY ?s ?o";
    let before = expect(&["query", "--store", &db, "--format", "csv", q], 0).stdout;
    let o = expect(
        &[
            "graph",
            "reason",
            "run",
            "--store",
            &db,
            "--profile",
            "rdfs-simple",
            "--full",
            "--threads",
            "2",
        ],
        0,
    );
    let e = stderr(&o);
    assert!(e.contains("full, ") && e.contains("+0 -0"), "{e}");
    let after = expect(&["query", "--store", &db, "--format", "csv", q], 0).stdout;
    assert_eq!(before, after);
    let o = expect(
        &[
            "graph", "reason", "status", "--store", &db, "--format", "json",
        ],
        0,
    );
    let s: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(s["run"]["threads"], 2, "{s}");
    assert!(s["run"]["peakBytes"].as_u64().unwrap_or(0) > 0, "{s}");
    // other rules: in full, with the reason
    let o = expect(
        &[
            "graph",
            "reason",
            "run",
            "--store",
            &db,
            "--profile",
            "rdfs",
        ],
        0,
    );
    assert!(
        stderr(&o).contains("because the rules changed"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn infer_run_materializes_before_checking_with_the_default_profile() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(
        &data,
        "@prefix ex: <http://ex.org/> .
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
         @prefix owl: <http://www.w3.org/2002/07/owl#> .
         ex:Cat owl:disjointWith ex:Dog . ex:Kitten rdfs:subClassOf ex:Cat .
         ex:tom a ex:Kitten, ex:Dog .",
    )
    .unwrap();
    let db = dir.path().join("db");
    let args = [
        "--store",
        db.to_str().unwrap(),
        "--check",
        "--checks",
        "disjoint-classes",
        "--closure",
        "none",
        "--format",
        "json",
    ];
    expect(
        &[
            "load",
            "--create",
            "--store",
            args[1],
            data.to_str().unwrap(),
        ],
        0,
    );

    let legacy = expect(
        &[
            &["graph", "reason", "diagnostics"][..],
            &args[..2],
            &args[3..],
        ]
        .concat(),
        0,
    );
    let report: serde_json::Value = serde_json::from_slice(&legacy.stdout).unwrap();
    assert_eq!(report["status"], "none-found", "{report}");
    assert!(!db.join("reasoning.json").exists());

    let log = ["log", "--store", args[1], "--format", "json"];
    let before = expect(&log, 0).stdout;
    let invalid = expect(
        &[
            &["graph", "reason", "run"][..],
            &args,
            &["--timeout", "NaN"],
        ]
        .concat(),
        2,
    );
    assert!(invalid.stdout.is_empty());
    assert!(
        stderr(&invalid).contains("--timeout"),
        "{}",
        stderr(&invalid)
    );
    assert_eq!(expect(&log, 0).stdout, before);
    assert!(!db.join("reasoning.json").exists());

    let run = expect(&[&["graph", "reason", "run"][..], &args].concat(), 1);
    let report: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(report["status"], "violations-found", "{report}");
    assert_eq!(
        report["findings"][0]["basis"], "uses-inferences",
        "{report}"
    );
    assert!(stderr(&run).is_empty(), "{}", stderr(&run));
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(db.join("reasoning.json")).unwrap()).unwrap();
    assert_eq!(record["requestedProfile"], "auto", "{record}");
    assert_eq!(record["profile"], "owl-rl", "{record}");
}

/// `--max-inferred` sets the limit of a run, a run past it fails with the limit and how to
/// raise it, and 0 sets no limit.
#[test]
fn infer_stops_at_the_limit_of_inferred_triples() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(
        &data,
        "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
         ex:p a owl:TransitiveProperty .
         ex:a0 ex:p ex:a1 . ex:a1 ex:p ex:a2 . ex:a2 ex:p ex:a3 . ex:a3 ex:p ex:a4 .",
    )
    .unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    expect(
        &["load", "--create", "--store", &db, data.to_str().unwrap()],
        0,
    );
    let o = expect(
        &[
            "graph",
            "reason",
            "run",
            "--store",
            &db,
            "--profile",
            "owl-rl",
            "--max-inferred",
            "3",
        ],
        1,
    );
    let e = stderr(&o);
    assert!(
        e.contains("exceeded the limit of 3 inferred triples") && e.contains("--max-inferred"),
        "{e}"
    );
    // nothing was recorded
    let o = expect(
        &[
            "graph", "reason", "status", "--store", &db, "--format", "json",
        ],
        0,
    );
    let s: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(s.get("run").is_none_or(|r| r.is_null()), "{s}");
    let o = expect(
        &[
            "graph",
            "reason",
            "run",
            "--store",
            &db,
            "--profile",
            "owl-rl",
            "--max-inferred",
            "0",
        ],
        0,
    );
    assert!(stderr(&o).contains("inferred triples"), "{}", stderr(&o));
}

#[test]
fn infer_why_prints_the_derivation() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(
        &data,
        "@prefix ex: <http://ex.org/> .
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
         ex:Cat rdfs:subClassOf ex:Animal . ex:tom a ex:Cat .",
    )
    .unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    expect(
        &["load", "--create", "--store", &db, data.to_str().unwrap()],
        0,
    );
    expect(
        &[
            "graph",
            "reason",
            "run",
            "--store",
            &db,
            "--profile",
            "rdfs",
        ],
        0,
    );
    let why = "<http://ex.org/tom> a <http://ex.org/Animal>";
    let o = expect(
        &["graph", "reason", "explain", "--store", &db, "--why", why],
        0,
    );
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        text.contains("\n└─ via rdfs9 (subclass membership) [rdfs]\n"),
        "{text}"
    );
    assert!(text.contains("└─ asserted: "), "{text}");
    assert!(text.contains(" [graph: default]\n"), "{text}");
    // the listing of earlier releases
    let o = expect(
        &[
            "graph", "reason", "explain", "--store", &db, "--why", why, "--raw",
        ],
        0,
    );
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(text.contains("derived by rdfs9 (rdfs)"), "{text}");
    assert!(text.contains("asserted in graph default"), "{text}");
    let o = expect(
        &[
            "graph", "reason", "explain", "--store", &db, "--why", why, "--format", "json",
        ],
        0,
    );
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["trees"][0]["rule"]["name"], "rdfs9", "{j}");
    // not entailed: exit 1; a malformed triple: an error
    expect(
        &[
            "graph",
            "reason",
            "explain",
            "--store",
            &db,
            "--why",
            "<http://ex.org/tom> a <http://ex.org/Plant>",
        ],
        1,
    );
    expect(
        &[
            "graph",
            "reason",
            "explain",
            "--store",
            &db,
            "--why",
            "<http://ex.org/tom> a",
        ],
        1,
    );
    expect(
        &[
            "graph",
            "reason",
            "explain",
            "--store",
            &db,
            "--why",
            why,
            "--max-trees",
            "11",
        ],
        2,
    );
}

#[test]
fn infer_why_not_returns_verified_missing_facts_without_materializing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    let data = dir.path().join("data.ttl");
    std::fs::write(&data, "@prefix ex: <http://ex.org/> . ex:tom a ex:Cat .").unwrap();
    expect(
        &["load", "--create", "--store", &db, data.to_str().unwrap()],
        0,
    );
    let output = expect(
        &[
            "graph",
            "reason",
            "explain",
            "--store",
            &db,
            "--why-not",
            "<http://ex.org/tom> a <http://ex.org/Animal>",
            "--profile",
            "rdfs",
            "--max-depth",
            "2",
            "--max-hypotheses",
            "3",
            "--format",
            "json",
        ],
        0,
    );
    let j: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(j["mode"], "whyNot");
    assert_eq!(j["entailed"], false);
    assert!(!j["hypotheses"].as_array().unwrap().is_empty(), "{j}");
    let output = expect(
        &[
            "graph", "reason", "status", "--store", &db, "--format", "json",
        ],
        0,
    );
    assert!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["reasoning"].is_null()
    );
}

#[test]
fn infer_diff_compares_retained_states_without_materializing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let dataset = sparkles::Dataset::open(&path).unwrap();
    dataset.update("INSERT DATA { <urn:Manager> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Employee> }").unwrap();
    let from = dataset.head_commit().seq;
    dataset
        .update("INSERT DATA { <urn:alice> a <urn:Manager> }")
        .unwrap();
    let head = dataset.head_commit().seq;
    drop(dataset);
    let range = format!("{from}..head");
    let result = expect(
        &[
            "graph",
            "reason",
            "diff",
            "--store",
            path.to_str().unwrap(),
            "--diff",
            &range,
            "--profile",
            "rdfs-simple",
            "--format",
            "json",
        ],
        0,
    );
    let value: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(value["added"], 1);
    assert_eq!(value["removed"], 0);
    let dataset = sparkles::Dataset::open(&path).unwrap();
    assert_eq!(dataset.head_commit().seq, head);
    assert!(dataset.reasoning().record().is_none());
}

#[test]
fn infer_check_justify_returns_first_minimal_support_under_one_bound() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let dataset = sparkles::Dataset::open(&path).unwrap();
    dataset.update("INSERT DATA { <urn:Cat> <http://www.w3.org/2002/07/owl#disjointWith> <urn:Dog> . <urn:tom> a <urn:Cat>, <urn:Dog> }").unwrap();
    let head = dataset.head_commit().seq;
    drop(dataset);
    let result = expect(
        &[
            "graph",
            "reason",
            "diagnostics",
            "--store",
            path.to_str().unwrap(),
            "--justify",
            "--format",
            "json",
        ],
        1,
    );
    let value: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        value["findings"][0]["justification"]["facts"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let result = expect(
        &[
            "graph",
            "reason",
            "diagnostics",
            "--store",
            path.to_str().unwrap(),
            "--justify",
            "--max-checks",
            "1",
            "--format",
            "json",
        ],
        2,
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()["justificationsComplete"],
        false
    );
    assert_eq!(
        sparkles::Dataset::open(&path).unwrap().head_commit().seq,
        head
    );
}

/// spec F21 A10: `sparkles infer --profile owl-rl` on a graph with a `DisjointUnion`
/// axiom completes and warns that one axiom is outside OWL 2 RL.
#[cfg(feature = "ontology")]
#[test]
fn infer_warns_about_axioms_outside_owl_rl() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(
        &data,
        "@prefix ex: <http://ex.org/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
         ex:o a owl:Ontology . ex:A a owl:Class . ex:B a owl:Class . ex:C a owl:Class .
         ex:A owl:disjointUnionOf ( ex:B ex:C ) . ex:x a ex:B .",
    )
    .unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    expect(
        &["load", "--create", "--store", &db, data.to_str().unwrap()],
        0,
    );
    let o = expect(
        &[
            "graph",
            "reason",
            "run",
            "--store",
            &db,
            "--profile",
            "owl-rl",
        ],
        0,
    );
    let e = stderr(&o);
    assert!(
        e.contains("warning: 1 axiom is outside OWL 2 RL") && e.contains("DisjointUnion("),
        "{e}"
    );
    // the record keeps the warning, and an RDFS run has none
    let o = expect(
        &[
            "graph", "reason", "status", "--store", &db, "--format", "json",
        ],
        0,
    );
    let s: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(
        s["warnings"].to_string().contains("outside OWL 2 RL"),
        "{s}"
    );
    let o = expect(
        &[
            "graph",
            "reason",
            "run",
            "--store",
            &db,
            "--profile",
            "rdfs",
        ],
        0,
    );
    assert!(!stderr(&o).contains("OWL 2 RL"), "{}", stderr(&o));
}

/// `infer --query-default MODE --query-only` records the rules and input graphs as the
/// dataset's query-time reasoning and materializes nothing, so a query derives with them
/// on demand (spec F17 §5.3, the backward mode of G08 §5.5).
#[test]
fn query_only_records_the_rules_without_a_run() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(
        &data,
        "<http://ex.org/a> <http://ex.org/p> <http://ex.org/b> .",
    )
    .unwrap();
    let rules = dir.path().join("r.rules");
    std::fs::write(
        &rules,
        "[sym: (?b <http://ex.org/p> ?a) <- (?a <http://ex.org/p> ?b)]",
    )
    .unwrap();
    let db = dir.path().join("db");
    let dbs = db.to_str().unwrap();
    expect(
        &["load", "--create", "--store", dbs, data.to_str().unwrap()],
        0,
    );
    expect(
        &[
            "config",
            "set",
            "reason-query",
            "--store",
            dbs,
            "--rules",
            rules.to_str().unwrap(),
            "--data-graph",
            "default",
            "--imports",
            "none",
            "--query-default",
            "demand",
        ],
        0,
    );
    let setting: serde_json::Value =
        serde_json::from_slice(&std::fs::read(db.join("query-reasoning.json")).unwrap()).unwrap();
    assert_eq!(setting["default"], "demand", "{setting}");
    assert_eq!(setting["profile"], "rules", "{setting}");
    assert!(
        setting["rules"].as_str().unwrap().contains("sym"),
        "{setting}"
    );
    assert_eq!(setting["inputs"]["dataGraphs"][0], "default", "{setting}");
    assert_eq!(setting["inputs"]["imports"], "none", "{setting}");
    assert!(!db.join("reasoning.json").exists());
    // the default mode derives the backward rule's fact
    let o = expect(
        &[
            "query",
            "--store",
            dbs,
            "ASK { <http://ex.org/b> <http://ex.org/p> <http://ex.org/a> }",
        ],
        0,
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "yes", "{o:?}");
    // --query-only needs --query-default
    expect(
        &["graph", "reason", "run", "--store", dbs, "--query-only"],
        2,
    );
    // and fetches no imports, which only a materialization records
    let fetch = [
        "config",
        "set",
        "reason-query",
        "--store",
        dbs,
        "--profile",
        "rdfs",
        "--imports",
        "fetch",
        "--query-default",
        "demand",
    ];
    expect(&fetch, 2);
    // and takes no shacl-af profile, whose rules run only in a materialization
    let o = expect(
        &[
            "config",
            "set",
            "reason-query",
            "--store",
            dbs,
            "--profile",
            "shacl-af",
            "--query-default",
            "demand",
        ],
        2,
    );
    assert!(stderr(&o).contains("shacl-af"), "{}", stderr(&o));
    let setting: serde_json::Value =
        serde_json::from_slice(&std::fs::read(db.join("query-reasoning.json")).unwrap()).unwrap();
    assert_eq!(setting["profile"], "rules", "{setting}");
}

/// `infer --query-default` changes one member of the stored setting, so a setting it
/// cannot read is an error and stays as it is.
#[test]
fn query_default_keeps_a_setting_it_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.ttl");
    std::fs::write(&data, "<urn:a> <urn:p> <urn:b> .").unwrap();
    let db = dir.path().join("db");
    let dbs = db.to_str().unwrap();
    expect(
        &["load", "--create", "--store", dbs, data.to_str().unwrap()],
        0,
    );
    let file = db.join("query-reasoning.json");
    for text in [
        r#"{"queryReasoningFormat": 2, "profile": "rules", "rules": "[r: (?a <urn:p> ?b) -> (?b <urn:p> ?a)]",}"#,
        r#"{"queryReasoningFormat": 2, "profile": "no-such-profile"}"#,
    ] {
        std::fs::write(&file, text).unwrap();
        let o = expect(
            &[
                "config",
                "set",
                "reason-query",
                "--store",
                dbs,
                "--query-default",
                "auto",
            ],
            1,
        );
        assert!(
            stderr(&o).contains("query-reasoning.json") || stderr(&o).contains("no-such-profile"),
            "{}",
            stderr(&o)
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }
    std::fs::remove_file(&file).unwrap();
    expect(
        &[
            "config",
            "set",
            "reason-query",
            "--store",
            dbs,
            "--query-default",
            "auto",
        ],
        0,
    );
    assert!(file.exists());
}
