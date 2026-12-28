//! `sparkles graphql` run as the real binary: a draft from the data, installing it,
//! running documents, versions and exit statuses.

use crate::common::{self, run_in as sparkles, stderr as err, stdout as out};

use std::path::Path;
use std::process::Output;

const DATA: &str = r#"@prefix ex: <http://example.org/> .
ex:a a ex:Person ; ex:name "Ann" ; ex:age 31 ; ex:knows ex:b, ex:c .
ex:b a ex:Person ; ex:name "Bob" ; ex:age 25 .
ex:c a ex:Person ; ex:name "Cy" ; ex:age 40 .
"#;

fn with_stdin(dir: &Path, args: &[&str], input: &str) -> Output {
    common::run_stdin_in(dir, args, input.as_bytes())
}

#[test]
fn draft_install_and_run() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("data.ttl"), DATA).unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "data.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    // no schema yet
    let o = with_stdin(
        dir,
        &["graph", "graphql", "run", "--store", "db"],
        "{ __typename }",
    );
    assert_ne!(o.status.code(), Some(0));
    assert!(err(&o).contains("schema draft"), "{}", err(&o));

    let o = sparkles(
        dir,
        &[
            "graph", "graphql", "schema", "draft", "--store", "db", "--source", "observed",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let draft = out(&o);
    assert!(draft.contains("type Person"), "{draft}");
    assert!(draft.contains("knows: [Person!]!"), "{draft}");
    std::fs::write(dir.join("schema.graphql"), &draft).unwrap();
    let o = sparkles(
        dir,
        &[
            "graph",
            "graphql",
            "schema",
            "put",
            "--store",
            "db",
            "schema.graphql",
            "--message",
            "first",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o).trim(), "version 1");
    // `--force` skips the check of the stored GraphQL queries, and the same schema makes no
    // new version
    let o = sparkles(
        dir,
        &[
            "graph",
            "graphql",
            "schema",
            "put",
            "--store",
            "db",
            "schema.graphql",
            "--force",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o).trim(), "unchanged at version 1");

    let o = with_stdin(
        dir,
        &["graph", "graphql", "run", "--store", "db"],
        r#"{ allPerson { nodes { name knows { name } } } }"#,
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        j["data"]["allPerson"]["nodes"],
        serde_json::json!([
            { "name": "Ann", "knows": [{ "name": "Bob" }, { "name": "Cy" }] },
            { "name": "Bob", "knows": [] },
            { "name": "Cy", "knows": [] }
        ])
    );
    // variables and an operation name
    std::fs::write(
        dir.join("q.graphql"),
        "query A($id: ID!) { person(id: $id) { age } } query B { __typename }",
    )
    .unwrap();
    let o = sparkles(
        dir,
        &[
            "graph",
            "graphql",
            "run",
            "--store",
            "db",
            "--query",
            "q.graphql",
            "--operation",
            "A",
            "--variables",
            r#"{"id": "ex:a"}"#,
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(out(&o).contains("\"age\": 31"), "{}", out(&o));
    // an error in the response exits with status 1
    let o = with_stdin(
        dir,
        &["graph", "graphql", "run", "--store", "db"],
        "{ nope }",
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("GRAPHQL_VALIDATION_FAILED"));

    let o = sparkles(
        dir,
        &[
            "graph", "graphql", "schema", "get", "--store", "db", "--api",
        ],
    );
    assert!(out(&o).contains("allPerson("), "{}", out(&o));
    let o = sparkles(
        dir,
        &["graph", "graphql", "schema", "versions", "--store", "db"],
    );
    assert!(out(&o).starts_with("v1"), "{}", out(&o));
    let o = sparkles(
        dir,
        &[
            "graph", "graphql", "schema", "delete", "--yes", "--store", "db",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(!dir.join("db").join("graphql.json").exists());
}
