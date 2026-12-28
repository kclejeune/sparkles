//! `sparkles queries` run as the real binary: storing, listing, running and deleting a
//! stored query, a run that follows the database's DESCRIBE setting and RDFS on read as
//! the server does, and a `queries.json` that cannot be read.

use crate::common::{self, run_in as sparkles, stdout as out};

use std::path::Path;
use std::process::Output;

const DATA: &str = r#"@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:Student rdfs:subClassOf ex:Person .
ex:al a ex:Student ; ex:age 41 .
ex:bo ex:knows ex:al .
"#;

/// Run and check the exit code; the output.
#[track_caller]
fn expect(dir: &Path, args: &[&str], code: i32) -> Output {
    let o = sparkles(dir, args);
    common::assert_exit_code(&o, code, args);
    o
}

fn setup() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data.ttl"), DATA).unwrap();
    expect(
        dir.path(),
        &["load", "--create", "--store", "db", "data.ttl"],
        0,
    );
    dir
}

#[test]
fn stored_queries_from_the_command_line() {
    let dir = setup();
    let d = dir.path();
    std::fs::write(
        d.join("q.rq"),
        "PREFIX ex: <http://ex.org/> SELECT ?who WHERE { ?who ex:age ?age FILTER(?age >= ?min) }",
    )
    .unwrap();
    let o = expect(
        d,
        &[
            "graph",
            "stored",
            "put",
            "--store",
            "db",
            "adults",
            "--query",
            "q.rq",
            "--param",
            "min:integer=18",
        ],
        0,
    );
    assert_eq!(out(&o).trim(), "adults: version 1");
    let o = expect(
        d,
        &[
            "graph",
            "stored",
            "put",
            "--store",
            "db",
            "adults",
            "--query",
            "q.rq",
            "--param",
            "min:integer=18",
        ],
        0,
    );
    assert_eq!(out(&o).trim(), "adults: unchanged at version 1");
    let o = expect(d, &["graph", "stored", "list", "--store", "db"], 0);
    assert!(out(&o).starts_with("adults  v1  SELECT"), "{}", out(&o));
    let o = expect(
        d,
        &[
            "graph", "stored", "list", "--store", "db", "--format", "json",
        ],
        0,
    );
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j[0]["name"], "adults");
    let o = expect(d, &["graph", "stored", "get", "--store", "db", "adults"], 0);
    assert!(out(&o).contains("?min: integer = 18"), "{}", out(&o));
    expect(
        d,
        &["graph", "stored", "versions", "--store", "db", "adults"],
        0,
    );

    let o = expect(
        d,
        &[
            "graph", "stored", "run", "--store", "db", "adults", "--format", "csv",
        ],
        0,
    );
    assert!(out(&o).contains("http://ex.org/al"), "{}", out(&o));
    let o = expect(
        d,
        &[
            "graph", "stored", "run", "--store", "db", "adults", "--set", "min=50", "--format",
            "csv",
        ],
        0,
    );
    assert!(!out(&o).contains("http://ex.org/al"), "{}", out(&o));
    expect(
        d,
        &[
            "graph",
            "stored",
            "run",
            "--store",
            "db",
            "adults",
            "--version",
            "7",
        ],
        1,
    );
    expect(
        d,
        &["graph", "stored", "run", "--store", "db", "missing"],
        1,
    );
    expect(
        d,
        &["graph", "stored", "run", "--store", "nowhere", "adults"],
        1,
    );
    assert!(!d.join("nowhere").exists());

    expect(
        d,
        &[
            "graph", "stored", "delete", "--yes", "--store", "db", "adults",
        ],
        0,
    );
    expect(
        d,
        &[
            "graph", "stored", "delete", "--yes", "--store", "db", "adults",
        ],
        1,
    );
}

/// A repeated `--set` binds a list parameter's values, and two runs of one definition
/// with different lists give different answers.
#[test]
fn list_parameters_from_the_command_line() {
    let dir = setup();
    let d = dir.path();
    std::fs::write(
        d.join("ages.json"),
        r#"{"query": "PREFIX ex: <http://ex.org/> SELECT ?who WHERE { ?who ?p ?o FILTER(?who != ex:Student) }", "parameters": {"who": {"type": "iri", "list": true}}}"#,
    )
    .unwrap();
    expect(
        d,
        &[
            "graph",
            "stored",
            "put",
            "--store",
            "db",
            "who",
            "--definition",
            "ages.json",
        ],
        0,
    );
    let run = |values: &[&str]| {
        let mut args = vec![
            "graph", "stored", "run", "--store", "db", "who", "--format", "csv",
        ];
        for v in values {
            args.extend(["--set", v]);
        }
        out(&expect(d, &args, 0))
    };
    let al = run(&["who=<http://ex.org/al>"]);
    assert!(
        al.contains("http://ex.org/al") && !al.contains("http://ex.org/bo"),
        "{al}"
    );
    let bo = run(&["who=<http://ex.org/bo>"]);
    assert!(
        bo.contains("http://ex.org/bo") && !bo.contains("http://ex.org/al"),
        "{bo}"
    );
    let both = run(&["who=<http://ex.org/al>", "who=<http://ex.org/bo>"]);
    assert!(
        both.contains("http://ex.org/al") && both.contains("http://ex.org/bo"),
        "{both}"
    );
}

/// A stored query runs with the dataset's DESCRIBE setting and RDFS on read, as
/// `/api/v1/datasets/{ds}/stored-queries/{name}/run` does.
#[test]
fn runs_follow_the_dataset_settings() {
    let dir = setup();
    let d = dir.path();
    std::fs::write(d.join("describe.rq"), "DESCRIBE <http://ex.org/al>").unwrap();
    std::fs::write(
        d.join("people.rq"),
        "SELECT ?p WHERE { ?p a <http://ex.org/Person> }",
    )
    .unwrap();
    for (name, file) in [("al", "describe.rq"), ("people", "people.rq")] {
        expect(
            d,
            &[
                "graph", "stored", "put", "--store", "db", name, "--query", file,
            ],
            0,
        );
    }

    // the symmetric description adds the triples that point at the resource
    let o = expect(
        d,
        &[
            "graph", "stored", "run", "--store", "db", "al", "--format", "nt",
        ],
        0,
    );
    assert!(!out(&o).contains("http://ex.org/bo"), "{}", out(&o));
    expect(
        d,
        &[
            "config",
            "set",
            "describe",
            "--store",
            "db",
            "--set",
            "mode=scbd",
        ],
        0,
    );
    let o = expect(
        d,
        &[
            "graph", "stored", "run", "--store", "db", "al", "--format", "nt",
        ],
        0,
    );
    assert!(out(&o).contains("http://ex.org/bo"), "{}", out(&o));

    // RDFS on read with the schema in the default graph
    let o = expect(
        d,
        &[
            "graph", "stored", "run", "--store", "db", "people", "--format", "csv",
        ],
        0,
    );
    assert!(!out(&o).contains("http://ex.org/al"), "{}", out(&o));
    std::fs::write(
        d.join("db/rdfs.json"),
        r#"{"rdfsFormat": 1, "graph": "default"}"#,
    )
    .unwrap();
    let o = expect(
        d,
        &[
            "graph", "stored", "run", "--store", "db", "people", "--format", "csv",
        ],
        0,
    );
    assert!(out(&o).contains("http://ex.org/al"), "{}", out(&o));
}

#[test]
fn a_catalog_that_cannot_be_read_is_an_error() {
    let dir = setup();
    let d = dir.path();
    std::fs::write(d.join("db/queries.json"), "{ not json").unwrap();
    std::fs::write(d.join("q.rq"), "SELECT * WHERE { ?s ?p ?o }").unwrap();
    for args in [
        &["graph", "stored", "list", "--store", "db"][..],
        &[
            "graph", "stored", "put", "--store", "db", "all", "--query", "q.rq",
        ],
        &["graph", "stored", "delete", "--yes", "--store", "db", "all"],
        &["graph", "stored", "run", "--store", "db", "all"],
    ] {
        let o = expect(d, args, 1);
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("queries.json"),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
    // the file is left as it was
    assert_eq!(
        std::fs::read_to_string(d.join("db/queries.json")).unwrap(),
        "{ not json"
    );
}

#[test]
fn stored_update_receipt_names_the_database_and_branch() {
    let dir = setup();
    let d = dir.path();
    std::fs::write(
        d.join("write.json"),
        r#"{"kind":"update","query":"INSERT DATA { <urn:s> <urn:p> 1 }"}"#,
    )
    .unwrap();
    expect(
        d,
        &[
            "graph",
            "stored",
            "put",
            "--store",
            "db",
            "write",
            "--definition",
            "write.json",
        ],
        0,
    );
    let run = expect(d, &["graph", "stored", "run", "--store", "db", "write"], 0);
    assert!(
        out(&run).starts_with("db @ main · inserted 1, deleted 0"),
        "{run:?}"
    );
}

#[cfg(feature = "auth")]
#[test]
fn stored_queries_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let (_server, port) = common::ServerProcess::start(
        common::serve()
            .args(["--mem", "ds", "--data-dir"])
            .arg(d.join("data"))
            .env_remove("SPARKLES_SERVER"),
        &d.join("server.log"),
    );
    common::wait_ready(port);
    let url = format!("http://127.0.0.1:{port}");
    let remote = |args: &[&str]| {
        let mut a = vec!["graph", "stored"];
        a.extend_from_slice(args);
        a.extend(["--server", &url, "--dataset", "ds"]);
        out(&expect(d, &a, 0))
    };
    std::fs::write(d.join("q.rq"), "SELECT (?value AS ?n) WHERE {}").unwrap();
    remote(&[
        "put",
        "number",
        "--query",
        "q.rq",
        "--param",
        "value:integer",
    ]);
    assert!(remote(&["list"]).contains("number"));
    assert!(remote(&["get", "number", "--version", "1"]).contains("?value"));
    assert!(remote(&["versions", "number"]).contains("versions"));
    let result = remote(&[
        "run",
        "number",
        "--set",
        "value=42",
        "--version",
        "1",
        "--format",
        "json",
    ]);
    let body: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(body["results"]["bindings"][0]["n"]["value"], "42");
    remote(&["delete", "--yes", "number"]);
    assert!(!remote(&["list"]).contains("number"));
}

#[test]
fn metrics_from_the_command_line() {
    let dir = setup();
    let d = dir.path();
    let def = |status: &str| {
        serde_json::json!({
            "query": "PREFIX ex: <http://ex.org/> SELECT ?who ?age WHERE { ?who ex:age ?age }",
            "metric": {
                "aggregate": "sum", "measure": "age", "unit": "years", "grain": ["who"],
                "dimensions": ["who"], "status": status
            }
        })
        .to_string()
    };
    let put = |status: &str| {
        std::fs::write(d.join("age.json"), def(status)).unwrap();
        expect(
            d,
            &[
                "graph",
                "stored",
                "put",
                "--store",
                "db",
                "age",
                "--definition",
                "age.json",
            ],
            0,
        );
    };
    let run = |args: &[&str], code: i32| {
        let mut a = vec!["graph", "stored", "run", "--store", "db", "age"];
        a.extend_from_slice(args);
        expect(d, &a, code)
    };
    put("draft");
    run(&[], 1);
    put("approved");
    let j: serde_json::Value = serde_json::from_str(&out(&run(&["--by", "who"], 0))).unwrap();
    assert_eq!(j["version"], 2);
    assert_eq!(j["rows"][0]["value"], "41");
    assert_eq!(
        j["rows"][0]["dimensions"]["who"]["value"],
        "http://ex.org/al"
    );
    run(&["--by", "age"], 1);
    run(&["--format", "csv"], 1);
}
