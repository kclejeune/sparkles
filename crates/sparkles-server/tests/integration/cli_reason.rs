//! Exercise the unified CLI across process boundaries and compare with the original handlers.

use crate::common::{cli_in, expect_exit, stderr};
use serde_json::Value;
use std::{path::Path, process::Output};

const DATA: &str = r#"@prefix : <http://ex.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
:o a owl:Ontology . :Animal a owl:Class . :Cat a owl:Class .
:Cat rdfs:subClassOf :Animal . :tom a owl:NamedIndividual, :Cat .
"#;
const ASK: &str = "ASK { <http://ex.org/tom> a <http://ex.org/Animal> }";

#[track_caller]
fn run(dir: &Path, args: &[&str], code: i32) -> Output {
    expect_exit(
        cli_in(dir).env_remove("SPARKLES_SERVER").args(args),
        code,
        args,
    )
}

fn json(output: Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn materialize_inspect_explain_and_clear() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(dir.join("data.ttl"), DATA).unwrap();
    run(dir, &["load", "--create", "--loc", "db", "data.ttl"], 0);
    let status = ["reason", "status", "--loc", "db", "--format", "json"];
    let before = json(run(dir, &status, 0));
    run(
        dir,
        &["reason", "diagnostics", "--loc", "db", "--limit", "1"],
        0,
    );
    run(
        dir,
        &["reason", "diagnostics", "--loc", "db", "--profile", "rl"],
        2,
    );
    run(dir, &["reason", "explain", "--loc", "db"], 2);
    assert_eq!(before, json(run(dir, &status, 0)));
    let auto = run(dir, &["reason", "run", "--loc", "db"], 0);
    assert!(stderr(&auto).contains("[auto ->"), "{}", stderr(&auto));
    let legacy = ["infer", "--loc", "db", "--status", "--format", "json"];
    assert_eq!(run(dir, &status, 0).stdout, run(dir, &legacy, 0).stdout);
    run(
        dir,
        &["reason", "run", "--profile", "rdfs", "--loc", "db"],
        0,
    );
    let why = [
        "reason",
        "explain",
        "--loc",
        "db",
        "--why",
        "<http://ex.org/tom> a <http://ex.org/Animal>",
        "--format",
        "json",
    ];
    assert_eq!(json(run(dir, &why, 0))["trees"][0]["rule"]["name"], "rdfs9");
    let diff = [
        "reason",
        "diff",
        "--loc",
        "db",
        "head..head",
        "--profile",
        "rdfs",
        "--format",
        "json",
    ];
    assert_eq!(json(run(dir, &diff, 0))["added"], 0);
    run(dir, &["reason", "clear", "--loc", "db"], 0);
    assert!(!dir.join("db/reasoning.json").exists());
    std::fs::write(
        dir.join("custom.rules"),
        "[pet: (?x rdf:type <http://ex.org/Cat>) -> (?x rdf:type <http://ex.org/Pet>)]",
    )
    .unwrap();
    run(
        dir,
        &["reason", "run", "--loc", "db", "--rules", "custom.rules"],
        0,
    );
    assert_eq!(json(run(dir, &status, 0))["profile"], "rules");
}

#[test]
fn query_rewrites_or_derives_over_assertions() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(dir.join("data.ttl"), DATA).unwrap();
    let args = ["--data", "data.ttl", "--results", "json", ASK];
    let plain = run(dir, &[&["query"][..], &args].concat(), 0);
    assert_eq!(json(plain)["boolean"], false);
    for flags in [
        &["--profile", "owl-ql"][..],
        &["--profile", "rl"],
        &["--reasoning", "rdfs"],
        &["--profile", "auto", "--reasoning", "auto"],
    ] {
        let query = [&["reason", "query"][..], flags, &args].concat();
        assert_eq!(json(run(dir, &query, 0))["boolean"], true, "{query:?}");
    }
    #[cfg(feature = "auth")]
    {
        let invalid = run(
            dir,
            &[
                "reason",
                "query",
                "--server",
                "http://localhost:1",
                "--dataset",
                "ds",
                "--time",
                ASK,
            ],
            2,
        );
        assert!(stderr(&invalid).contains("--time"), "{}", stderr(&invalid));
    }
}

#[cfg(feature = "ontology")]
#[test]
fn ontology_file_profiles_and_dl_query() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(dir.join("data.ttl"), DATA).unwrap();
    let ql = run(
        dir,
        &[
            "reason",
            "run",
            "--profile",
            "ql",
            "--file",
            "data.ttl",
            "--format",
            "json",
        ],
        0,
    );
    assert!(stderr(&ql).contains("reason query --profile owl-ql"));
    assert_eq!(json(ql)["conforms"], true);
    for (command, profile) in [("run", "el"), ("classify", "dl")] {
        let args = [
            "reason",
            command,
            "data.ttl",
            "--profile",
            profile,
            "--strict",
            "--threads",
            "1",
            "--format",
            "json",
        ];
        let result = json(run(dir, &args, 0));
        let mut legacy = vec![
            "ontology",
            "classify",
            "data.ttl",
            "--strict",
            "--threads",
            "1",
            "--format",
            "json",
        ];
        if profile == "el" {
            legacy.push("--el-only");
        }
        let expected = json(run(dir, &legacy, 0));
        assert!(result["consistent"].is_boolean(), "{result}");
        assert_eq!(result["consistent"], expected["consistent"]);
        assert_eq!(result["tier"], expected["tier"]);
        assert_eq!(result["classes"], expected["classes"]);
    }
    let dl = [
        "reason",
        "dl-query",
        ":Animal",
        "--file",
        "data.ttl",
        "--answers",
        "subclasses",
        "--format",
        "json",
    ];
    assert_eq!(json(run(dir, &dl, 0))["counts"]["subclasses"], 1);
    std::fs::write(dir.join("outside.ofn"), "Ontology(<urn:o> Declaration(Class(<urn:A>)) Declaration(Class(<urn:B>)) SubClassOf(<urn:A> ObjectUnionOf(<urn:A> <urn:B>)))").unwrap();
    let outside = run(
        dir,
        &[
            "reason",
            "run",
            "--profile",
            "owl-ql",
            "outside.ofn",
            "--format",
            "json",
        ],
        1,
    );
    assert_eq!(json(outside)["conforms"], false);
}

#[test]
fn datalog_and_shacl_af_write_inferences() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("data.ttl"),
        format!(
            "{DATA}
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        :S a sh:NodeShape ; sh:targetClass :Cat ;
           sh:rule [ a sh:TripleRule ; sh:subject sh:this ;
                     sh:predicate :says ; sh:object :meow ] ."
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("pet.rules"),
        "@prefix ex: <http://ex.org/> .
        .decl cat(x)
        cat(?x) :- (?x rdf:type ex:Cat).
        (?x rdf:type ex:Pet) :- cat(?x).",
    )
    .unwrap();
    run(dir, &["load", "--create", "--loc", "db", "data.ttl"], 0);
    for (option, value, fact) in [
        ("--rules", "pet.rules", "a ex:Pet"),
        ("--profile", "shacl-af?max-rounds=5", "ex:says ex:meow"),
    ] {
        run(dir, &["reason", "run", "--loc", "db", option, value], 0);
        let ask = format!("PREFIX ex: <http://ex.org/> ASK {{ ex:tom {fact} }}");
        let args = [
            "reason",
            "query",
            "--loc",
            "db",
            "--reasoning",
            "materialized",
            "--results",
            "json",
            &ask,
        ];
        assert_eq!(json(run(dir, &args, 0))["boolean"], true, "{value}");
    }
}

#[test]
fn unchanged_inference_returns_an_empty_preview() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data.ttl"), DATA).unwrap();
    run(
        dir.path(),
        &["load", "--create", "--loc", "db", "data.ttl"],
        0,
    );
    let mut args = vec![
        "infer",
        "--loc",
        "db",
        "--profile",
        "rdfs",
        "--storage",
        "graph",
    ];
    run(dir.path(), &args, 0);
    args.push("--dry-run");
    let report = json(run(dir.path(), &args, 0));
    assert_eq!(report["outcome"], "no-change", "{report}");
    assert_eq!(report["wouldCommit"], false);
}
