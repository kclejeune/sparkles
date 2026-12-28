//! `sparkles lint` as the real binary (spec X03): text and JSON reports, exit statuses,
//! `--fix` on files and stdin, `--rule` and the config file's `[lint]` table, directory
//! walks and `--list-rules`.

use crate::common::{self, run_in as run, stderr as err, stdout as out};

use std::path::Path;
use std::process::Output;

fn run_stdin(dir: &Path, args: &[&str], input: &str) -> Output {
    common::run_stdin_in(dir, args, input.as_bytes())
}

const QUERY: &str = "PREFIX ex: <http://example.org/>\nPREFIX unused: <http://u/>\nSELECT ?s ?name { ?s ex:name ?n FILTER(?n = \"x\"@en-us) }\n";

const TURTLE: &str = "@prefix ex: <http://example.org/> .\nex:a ex:b \"1.5\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n";

fn setup() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join("q")).unwrap();
    std::fs::write(d.path().join("q/a.rq"), QUERY).unwrap();
    std::fs::write(d.path().join("q/b.ttl"), TURTLE).unwrap();
    std::fs::write(
        d.path().join("q/c.nt"),
        "<http://x/a> <http://x/b> \"c\"@EN .\n",
    )
    .unwrap();
    std::fs::write(d.path().join("q/d.rdf"), "<rdf:RDF/>").unwrap();
    std::fs::write(
        d.path().join("q/e.jsonld"),
        "{\"@context\": {\"a\": \"http://x/a\"}, \"@id\": \"http://x/s\"}\n",
    )
    .unwrap();
    std::fs::write(
        d.path().join("q/f.shaclc"),
        "PREFIX u: <http://u/>\nshape <http://x/S> { <http://x/p> IRI . }\n",
    )
    .unwrap();
    d
}

#[test]
fn reports_and_exit_statuses() {
    let d = setup();
    let dir = d.path();
    // warnings only: exit 0; the walk skips the RDF/XML file
    let o = run(dir, &["tools", "lint", "q"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let text = out(&o);
    assert!(
        text.contains(
            "q/a.rq:2:1: warning [unused-prefix] the prefix unused: is declared but never used"
        ),
        "{text}"
    );
    assert!(
        text.contains("q/a.rq:3:11: warning [unbound-variable]"),
        "{text}"
    );
    assert!(text.contains("[language-tag-case]"), "{text}");
    assert!(
        text.contains("q/b.ttl:2:11: warning [suspicious-datatype]"),
        "{text}"
    );
    assert!(
        text.contains("q/c.nt:1:30: warning [language-tag-case]"),
        "{text}"
    );
    assert!(!text.contains("d.rdf"), "{text}");
    assert!(
        text.contains("q/e.jsonld:1:15: hint [unused-context-term]"),
        "{text}"
    );
    assert!(
        text.contains("q/f.shaclc:1:1: warning [unused-prefix]"),
        "{text}"
    );
    assert!(err(&o).contains("problems ("), "{}", err(&o));
    // --strict fails on warnings, and --rule raises one to an error
    assert_eq!(
        run(dir, &["tools", "lint", "--strict", "q"]).status.code(),
        Some(1)
    );
    let o = run(
        dir,
        &["tools", "lint", "--rule", "unused-prefix=error", "q/a.rq"],
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("error [unused-prefix]"));
    // a syntax error is an error
    let o = run_stdin(
        dir,
        &["tools", "lint", "--language", "sparql"],
        "SELECT * {",
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(
        out(&o).starts_with("<stdin>:1:11: error [syntax]"),
        "{}",
        out(&o)
    );
    // files lint does not take, and bad flags
    let o = run(dir, &["tools", "lint", "q/d.rdf"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("RDF/XML is not linted"), "{}", err(&o));
    assert_eq!(
        run(dir, &["tools", "lint", "--rule", "nope=off", "q"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run(dir, &["tools", "lint", "--format", "xml", "q"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn json_report() {
    let d = setup();
    let o = run(d.path(), &["tools", "lint", "--format", "json", "q/a.rq"]);
    assert_eq!(o.status.code(), Some(0));
    let doc: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let file = &doc["files"][0];
    assert_eq!(file["path"], "q/a.rq");
    assert_eq!(file["language"], "sparql");
    let first = &file["diagnostics"][0];
    assert_eq!(first["rule"], "unused-prefix");
    assert_eq!(first["severity"], "warning");
    assert_eq!(
        (first["line"].as_u64(), first["column"].as_u64()),
        (Some(2), Some(1))
    );
    assert_eq!(first["fixable"], true);
    assert_eq!(doc["summary"]["warnings"], 3, "{doc}");
}

#[test]
fn fixes_in_place_and_on_stdin() {
    let d = setup();
    let dir = d.path();
    let o = run(dir, &["tools", "lint", "--fix", "q/a.rq"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        err(&o).contains("fixed 2 problems in 1 file"),
        "{}",
        err(&o)
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("q/a.rq")).unwrap(),
        "PREFIX ex: <http://example.org/>\nSELECT ?s ?name { ?s ex:name ?n FILTER(?n = \"x\"@en-US) }\n"
    );
    // what is left is reported
    assert!(out(&o).contains("[unbound-variable]"), "{}", out(&o));
    // stdin: the fixed text on stdout, the findings on stderr
    let o = run_stdin(
        dir,
        &["tools", "lint", "--fix", "--stdin-filepath", "x.ttl"],
        "@prefix ex: <http://e/> .\n@prefix u: <http://u/> .\nex:a ex:b \"c\"^^<http://www.w3.org/2001/XMLSchema#string> .\n",
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o), "@prefix ex: <http://e/> .\nex:a ex:b \"c\" .\n");
}

#[test]
fn the_config_file_sets_levels_and_fmt_ignores_them() {
    let d = setup();
    let dir = d.path();
    std::fs::write(
        dir.join("q/.sparklesfmt.toml"),
        "indent-width = 2\n\n[lint]\nunused-prefix = \"off\"\nsuspicious-datatype = \"error\"\n",
    )
    .unwrap();
    let o = run(dir, &["tools", "lint", "q"]);
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    assert!(!out(&o).contains("unused-prefix"), "{}", out(&o));
    assert!(
        out(&o).contains("error [suspicious-datatype]"),
        "{}",
        out(&o)
    );
    // the formatter reads the same file
    let o = run(dir, &["tools", "fmt", "q/b.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    // a bad level names the file and the key
    std::fs::write(
        dir.join("q/.sparklesfmt.toml"),
        "[lint]\nunused-prefix = \"loud\"\n",
    )
    .unwrap();
    let o = run(dir, &["tools", "lint", "q"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("lint.unused-prefix"), "{}", err(&o));
}

#[test]
fn list_rules() {
    let d = tempfile::tempdir().unwrap();
    let o = run(d.path(), &["tools", "lint", "--list-rules"]);
    assert_eq!(o.status.code(), Some(0));
    let text = out(&o);
    assert!(text.contains("cartesian-product"), "{text}");
    assert!(
        text.lines()
            .any(|l| l.starts_with("unused-prefix") && l.contains("yes")),
        "{text}"
    );
}

#[test]
fn an_ontology_flags_patterns_without_a_match() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(
        dir.join("o.ttl"),
        "@prefix ex: <http://x/> .\nex:Person <http://www.w3.org/2002/07/owl#disjointWith> ex:Course .\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("more.nt"),
        "<http://x/teaches> <http://www.w3.org/2000/01/rdf-schema#domain> <http://x/Person> .\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("q.rq"),
        "PREFIX ex: <http://x/>\nSELECT ?x ?y { ?x a ex:Course ; ex:teaches ?y }\n",
    )
    .unwrap();
    // without an ontology, and with one that says too little
    for args in [
        &["tools", "lint", "q.rq"][..],
        &["tools", "lint", "--ontology", "o.ttl", "q.rq"],
    ] {
        let o = run(dir, args);
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        assert_eq!(out(&o), "");
    }
    let both = [
        "tools",
        "lint",
        "--ontology",
        "o.ttl",
        "--ontology",
        "more.nt",
    ];
    let o = run(dir, &[&both[..], &["q.rq"]].concat());
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let text = out(&o);
    assert!(
        text.starts_with("q.rq:2:33: warning [unsatisfiable-pattern] ?x has to be a ex:Course"),
        "{text}"
    );
    let o = run(
        dir,
        &[
            &both[..],
            &["--rule", "unsatisfiable-pattern=error", "q.rq"],
        ]
        .concat(),
    );
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    // an ontology that cannot be read stops the run
    std::fs::write(dir.join("bad.ttl"), "ex:a ex:b").unwrap();
    std::fs::write(dir.join("o.rdf"), "<rdf:RDF/>").unwrap();
    for file in ["bad.ttl", "o.rdf", "missing.ttl"] {
        let o = run(dir, &["tools", "lint", "--ontology", file, "q.rq"]);
        assert_eq!(o.status.code(), Some(2), "{file}: {}", err(&o));
        assert!(err(&o).contains(file), "{}", err(&o));
    }
}
