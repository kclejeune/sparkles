//! `sparkles cypher` run as the real binary: result formats, parameters, translation to
//! SPARQL, the dataset's settings and exit statuses.

use crate::common::{run_in as sparkles, stderr as err, stdout as out};

const DATA: &str = r#"PREFIX ex: <http://example.org/>
ex:a a ex:Person ; ex:name "Ann" ; ex:age 31 .
ex:b a ex:Person ; ex:name "Bob" ; ex:age 25 .
ex:a ex:KNOWS ex:b {| ex:since 2019 |} .
"#;

#[test]
fn queries_translations_and_errors() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("data.ttl"), DATA).unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "data.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    let run = |args: &[&str]| {
        let mut all = vec!["graph", "cypher", "--store", "db"];
        all.extend(args);
        sparkles(dir, &all)
    };
    let q = "MATCH (p:Person) WHERE p.age > $min RETURN p.name AS name";
    let o = run(&["--param", "min=30", q]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o), "?name\n\"Ann\"\n");

    std::fs::write(dir.join("q.cypher"), "MATCH (a)-[k:KNOWS]->(b) RETURN k").unwrap();
    let o = run(&["--file", "q.cypher", "--format", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_str(&out(&o)).unwrap();
    let k = &j["data"]["values"][0][0];
    assert_eq!(k["type"], "KNOWS", "{j}");
    assert_eq!(k["properties"]["since"], 2019, "{j}");

    // the translation is a query that `sparkles query` answers
    let o = run(&["--sparql", "MATCH (p:Person) RETURN elementId(p) AS id"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let sparql = out(&o);
    assert!(sparql.contains("http://example.org/Person"), "{sparql}");
    let o = sparkles(dir, &["query", "--store", "db", "--format", "csv", &sparql]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    // `sparkles query` ends the answer with an empty line
    let answer = out(&o).replace('\r', "");
    let mut lines: Vec<&str> = answer.strip_suffix("\n\n").unwrap().lines().collect();
    lines[1..].sort_unstable();
    assert_eq!(
        lines,
        ["id", "http://example.org/a", "http://example.org/b"]
    );

    let o = run(&["EXPLAIN MATCH (p:Person) RETURN p"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let j: serde_json::Value = serde_json::from_str(&out(&o)).unwrap();
    assert!(j["plan"].is_object(), "{j}");

    // a name the data does not have is a warning
    let o = run(&["MATCH (p:Robot) RETURN p"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("unknown-name"), "{}", err(&o));

    let o = run(&["MATCH (n) DELETE n"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(err(&o).contains("cypher-unsupported"), "{}", err(&o));

    // the database's settings apply
    std::fs::write(
        dir.join("db").join("cypher.json"),
        r#"{"names": {"labels": {"Human": "http://example.org/Person"}}}"#,
    )
    .unwrap();
    let o = run(&["--format", "csv", "MATCH (p:Human) RETURN count(p) AS n"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o).replace('\r', ""), "n\n2\n");
}
