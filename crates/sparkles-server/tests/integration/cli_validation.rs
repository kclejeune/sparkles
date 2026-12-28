//! `sparkles validation` with ShEx run as the real binary: enabling `reject` (exit 1
//! while the data does not conform), a rejected `sparkles update` (exit 3, the
//! nonconformant associations on stderr), `--status` and `sparkles stats`, and the
//! flags of the other language.

use crate::common::{self, stderr as err, stdout as out};

use std::path::Path;
use std::process::Output;

const DATA: &str = r#"@prefix ex: <http://ex.org/> . @prefix foaf: <http://xmlns.com/foaf/0.1/> .
ex:alice a ex:Person ; foaf:name "Alice" ; foaf:age 30 ; foaf:knows ex:bob .
ex:bob a ex:Person ; foaf:name "Bob" ; foaf:knows ex:alice .
ex:carol a ex:Person ; foaf:age 200 .
"#;

const SCHEMA: &str = "PREFIX ex: <http://ex.org/> PREFIX foaf: <http://xmlns.com/foaf/0.1/>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
ex:Person EXTRA a { a [ex:Person] ; foaf:name xsd:string ;
  foaf:age xsd:integer MAXINCLUSIVE 150 ? ; foaf:knows @ex:Person * }
";

const MAP: &str = "{FOCUS a ex:Person}@ex:Person";

fn sparkles(dir: &Path, args: &[&str]) -> Output {
    common::cli_in(dir)
        .args(args)
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .output()
        .unwrap()
}

fn enable(dir: &Path, extra: &[&str]) -> Output {
    let mut args = vec![
        "config",
        "set",
        "validation",
        "--store",
        "db",
        "--schema",
        "s.shex",
        "--shape-map",
        MAP,
        "--mode",
        "reject",
    ];
    args.extend_from_slice(extra);
    sparkles(dir, &args)
}

#[test]
fn shex_validation_from_the_command_line() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("data.ttl"), DATA).unwrap();
    std::fs::write(dir.join("s.shex"), SCHEMA).unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "data.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    // carol does not conform: exit 1, the summary on stdout
    let o = enable(dir, &["--lang", "shex"]);
    assert_eq!(o.status.code(), Some(1), "{}{}", out(&o), err(&o));
    assert!(
        err(&o).contains("1 nonconformant associations"),
        "{}",
        err(&o)
    );
    assert!(out(&o).contains("\"language\": \"shex\""), "{}", out(&o));

    let fix = "PREFIX ex: <http://ex.org/> PREFIX foaf: <http://xmlns.com/foaf/0.1/> \
               DELETE DATA { ex:carol foaf:age 200 } ; INSERT DATA { ex:carol foaf:name \"Carol\" }";
    let o = sparkles(dir, &["update", "--store", "db", fix]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    // --schema implies --lang shex
    let o = enable(dir, &[]);
    assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
    assert!(
        out(&o).starts_with("validation on: 3 associations (0 nonconformant)"),
        "{}",
        out(&o)
    );

    // a person without a name is rejected: exit 3, the association on stderr
    let o = sparkles(
        dir,
        &[
            "update",
            "--store",
            "db",
            "INSERT DATA { <http://ex.org/dave> a <http://ex.org/Person> }",
        ],
    );
    assert_eq!(o.status.code(), Some(3), "{}{}", out(&o), err(&o));
    let e = err(&o);
    assert!(
        e.contains("ShEx validation failed: 1 nonconformant association"),
        "{e}"
    );
    assert!(
        e.contains("  http://ex.org/dave @ http://ex.org/Person: "),
        "{e}"
    );

    let o = sparkles(dir, &["config", "show", "validation", "--store", "db"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let s = out(&o);
    assert!(s.contains("validation reject\nlanguage   shex\n"), "{s}");
    assert!(s.contains("shapes     1 shapes"), "{s}");
    let o = sparkles(
        dir,
        &[
            "config",
            "show",
            "validation",
            "--store",
            "db",
            "--format",
            "json",
        ],
    );
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["language"], "shex");
    assert_eq!(j["config"]["schema"]["file"], "validation-schema.shex");

    let o = sparkles(dir, &["dataset", "stats", "--store", "db"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        out(&o).contains("validation      reject · ShEx · 1 shapes"),
        "{}",
        out(&o)
    );

    // off: writes are no longer validated
    let o = sparkles(
        dir,
        &["config", "reset", "--yes", "validation", "--store", "db"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(!dir.join("db/validation-schema.shex").exists());
    let o = sparkles(
        dir,
        &[
            "update",
            "--store",
            "db",
            "INSERT DATA { <http://ex.org/dave> a <http://ex.org/Person> }",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
}

#[test]
fn flags_of_the_other_language_are_usage_errors() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    drop(sparkles::Dataset::open(dir.join("db")).unwrap());
    std::fs::write(dir.join("s.shex"), SCHEMA).unwrap();
    for extra in [
        &["--threshold", "warning"][..],
        &["--lang", "shacl"][..],
        &["--shapes", "s.ttl"][..],
    ] {
        let o = enable(dir, extra);
        assert_ne!(o.status.code(), Some(0), "{extra:?}");
        assert!(err(&o).contains("SHACL"), "{extra:?}: {}", err(&o));
    }
}

#[test]
fn schema_in_a_graph_from_the_command_line() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("data.ttl"), DATA).unwrap();
    let shexr = sparkles_shex::parse_schema(SCHEMA, None, None)
        .unwrap()
        .to_shexr_turtle();
    std::fs::write(dir.join("s.ttl"), shexr).unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "data.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let o = sparkles(
        dir,
        &["load", "--store", "db", "--graph", "urn:x:schema", "s.ttl"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let o = sparkles(
        dir,
        &[
            "config",
            "set",
            "validation",
            "--store",
            "db",
            "--schema-graph",
            "urn:x:schema",
            "--schema-prefix",
            "ex=http://ex.org/",
            "--shape-map",
            MAP,
            "--mode",
            "warn",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
    assert!(
        out(&o).starts_with("validation on: 3 associations (1 nonconformant)"),
        "{}",
        out(&o)
    );
    let o = sparkles(
        dir,
        &[
            "config",
            "show",
            "validation",
            "--store",
            "db",
            "--format",
            "json",
        ],
    );
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["config"]["schema"]["graphs"][0], "urn:x:schema", "{j}");
    assert!(!dir.join("db/validation-schema.shex").exists());
    // a write that empties the schema graph is refused
    let o = sparkles(
        dir,
        &["update", "--store", "db", "DROP GRAPH <urn:x:schema>"],
    );
    assert_eq!(o.status.code(), Some(3), "{}{}", out(&o), err(&o));
    // --schema-graph is ShEx, and goes without --schema
    let o = sparkles(
        dir,
        &[
            "config",
            "set",
            "validation",
            "--store",
            "db",
            "--lang",
            "shacl",
            "--schema-graph",
            "urn:x:schema",
            "--mode",
            "warn",
        ],
    );
    assert_ne!(o.status.code(), Some(0));
}

#[cfg(feature = "shacl")]
#[test]
fn cli_combines_guards_and_schema_sources() {
    for prefix in [
        &["config", "set", "validation"][..],
        &["config", "set", "validation"][..],
    ] {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        std::fs::write(
            dir.join("data.ttl"),
            "<urn:alice> a <urn:C> ; <urn:p> <urn:bob> .",
        )
        .unwrap();
        std::fs::write(
            dir.join("graph.ttl"),
            sparkles_shex::Schema::parse_shexc("<urn:G> IRI", None)
                .unwrap()
                .to_shexr_turtle(),
        )
        .unwrap();
        std::fs::write(dir.join("file.shex"), "<urn:F> { <urn:p> @<urn:G> }").unwrap();
        std::fs::write(dir.join("shapes.ttl"), "@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> a sh:NodeShape ; sh:targetClass <urn:C> ; sh:property [ sh:path <urn:p> ; sh:minCount 1 ] .").unwrap();

        for args in [
            &["load", "--create", "--store", "db", "data.ttl"][..],
            &[
                "load",
                "--store",
                "db",
                "--graph",
                "urn:schema",
                "graph.ttl",
            ][..],
        ] {
            let o = sparkles(dir, args);
            assert!(o.status.success(), "{args:?}: {}", err(&o));
        }
        let args = [
            "--store",
            "db",
            "--mode",
            "reject",
            "--lang",
            "combined",
            "--shapes",
            "shapes.ttl",
            "--schema-graph",
            "urn:schema",
            "--schema",
            "file.shex",
            "--shape-map",
            "{FOCUS a <urn:C>}@<urn:F>",
        ];
        let o = sparkles(dir, &[prefix, &args[..]].concat());
        assert!(o.status.success(), "{prefix:?}: {}", err(&o));
        let status = sparkles(
            dir,
            &[
                "config",
                "show",
                "validation",
                "--store",
                "db",
                "--format",
                "json",
            ],
        );
        let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        assert_eq!(status["config"]["format"], 4);
        assert_eq!(
            status["config"]["guards"][1]["schema"]["graphs"][0],
            "urn:schema"
        );
        for extra in [
            &[][..],
            &["--shapes", "guard"][..],
            &["--shapes", "none"][..],
        ] {
            let mut args = vec!["graph", "schema", "--store", "db", "--format", "json"];
            args.extend_from_slice(extra);
            let o = sparkles(dir, &args);
            assert!(o.status.success(), "{args:?}: {}", err(&o));
            let schema: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
            if extra.last() == Some(&"none") {
                assert!(schema.get("constraints").is_none(), "{schema}");
            } else {
                let sources = schema["constraints"]["sources"].as_array().unwrap();
                assert_eq!(sources.len(), 2, "{sources:?}");
                assert_eq!(sources[0]["threshold"], "violation");
                assert_eq!(sources[1]["graphs"][0], "urn:schema");
            }
        }
        let o = sparkles(
            dir,
            &[
                "update",
                "--store",
                "db",
                "INSERT DATA { <urn:bob> a <urn:C> }",
            ],
        );
        assert_eq!(o.status.code(), Some(3), "{}{}", out(&o), err(&o));
        assert!(
            err(&o).contains("SHACL") && err(&o).contains("ShEx"),
            "{}",
            err(&o)
        );
    }
}
