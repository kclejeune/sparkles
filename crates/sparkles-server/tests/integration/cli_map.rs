//! `sparkles map` and `sparkles load --mapping` run as the real binary (spec F19): a
//! YARRRML mapping over CSV files run to standard output and loaded, a check that names
//! a missing column, conversion to RML-Core, stored mappings run into a database in add
//! and replace mode, and CSVW standard mode with a failing foreign key. The file and
//! stored mapping commands accept options in either order. Refusals leave
//! the store and an ambient `SPARKLES_SERVER` untouched.

#[cfg(feature = "auth")]
use crate::common;
use crate::common::{BIN, run_in as sparkles, stderr as err, stdout as out};

use std::path::Path;
use std::process::{Command, Output};

#[track_caller]
fn expect(dir: &Path, args: &[&str], code: i32) -> Output {
    let o = sparkles(dir, args);
    crate::common::assert_exit_code(&o, code, args);
    o
}

const YARRRML: &str = r#"prefixes:
  ex: http://ex.org/
mappings:
  person:
    sources:
      - [people.csv~csv]
    s: ex:person/$(id)
    po:
      - [a, ex:Person]
      - [ex:name, $(name)]
      - p: ex:city
        o:
          mapping: city
          condition:
            function: equal
            parameters:
              - [str1, $(city)]
              - [str2, $(id)]
  city:
    sources:
      - [cities.csv~csv]
    s: ex:city/$(id)
    po:
      - [ex:label, $(label)]
"#;

fn setup() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("people.csv"), "id,name,city\n1,Ann,b\n2,Bo,p\n").unwrap();
    std::fs::write(d.join("cities.csv"), "id,label\nb,Berlin\np,Paris\n").unwrap();
    std::fs::write(d.join("map.yml"), YARRRML).unwrap();
    dir
}

#[test]
fn runs_checks_and_converts_a_mapping() {
    let dir = setup();
    let d = dir.path();
    let o = expect(d, &["tools", "map", "render", "map.yml"], 0);
    let nq = out(&o);
    assert!(
        nq.contains("<http://ex.org/person/1> <http://ex.org/city> <http://ex.org/city/b> ."),
        "{nq}"
    );
    assert!(
        nq.contains("<http://ex.org/city/p> <http://ex.org/label> \"Paris\" ."),
        "{nq}"
    );
    assert!(
        err(&o).contains("6 quads") || err(&o).contains("quads"),
        "{}",
        err(&o)
    );

    // a source given by name
    std::fs::rename(d.join("cities.csv"), d.join("towns.csv")).unwrap();
    let o = expect(d, &["tools", "map", "render", "map.yml"], 1);
    assert!(err(&o).contains("cities.csv"), "{}", err(&o));
    expect(
        d,
        &[
            "tools",
            "map",
            "render",
            "map.yml",
            "--source",
            "cities.csv=towns.csv",
            "-o",
            "out.nq",
        ],
        0,
    );
    let nq = std::fs::read_to_string(d.join("out.nq")).unwrap();
    assert!(nq.contains("Berlin"), "{nq}");
    std::fs::rename(d.join("towns.csv"), d.join("cities.csv")).unwrap();

    // check lists the sources and the join, and names a missing column
    let o = expect(d, &["tools", "map", "check", "map.yml"], 0);
    let s = out(&o);
    assert!(s.contains("CSV file people.csv"), "{s}");
    assert!(
        s.contains("every referenced column is in the header"),
        "{s}"
    );
    assert!(s.contains("joins:"), "{s}");
    std::fs::write(d.join("people.csv"), "id,fullname,city\n1,Ann,b\n").unwrap();
    let o = expect(d, &["tools", "map", "check", "map.yml"], 0);
    assert!(out(&o).contains("missing columns: \"name\""), "{}", out(&o));
    std::fs::write(d.join("people.csv"), "id,name,city\n1,Ann,b\n2,Bo,p\n").unwrap();

    // functions are listed
    let o = expect(d, &["tools", "map", "check", "--functions"], 0);
    assert!(out(&o).contains("toUpperCase"), "{}", out(&o));

    // convert prints RML-Core that runs to the same quads
    let o = expect(d, &["tools", "map", "convert", "map.yml"], 0);
    let ttl = out(&o);
    assert!(ttl.contains("rml:"), "{ttl}");
    std::fs::write(d.join("map.rml.ttl"), &ttl).unwrap();
    let a = out(&expect(d, &["tools", "map", "render", "map.yml"], 0));
    let b = out(&expect(d, &["tools", "map", "render", "map.rml.ttl"], 0));
    let sort = |s: &str| {
        let mut v: Vec<&str> = s.lines().collect();
        v.sort();
        v.join("\n")
    };
    assert_eq!(sort(&a), sort(&b));

    // CSVW metadata is not a mapping for `map run`
    std::fs::write(
        d.join("m.json"),
        r#"{"@context": "http://www.w3.org/ns/csvw", "url": "people.csv"}"#,
    )
    .unwrap();
    let o = expect(d, &["tools", "map", "render", "m.json"], 1);
    assert!(err(&o).contains("sparkles load"), "{}", err(&o));
}

#[test]
fn loads_through_a_mapping() {
    let dir = setup();
    let d = dir.path();
    expect(
        d,
        &["load", "--create", "--store", "db", "--mapping", "map.yml"],
        0,
    );
    let o = expect(
        d,
        &[
            "query",
            "--store",
            "db",
            "SELECT ?n WHERE { ?p <http://ex.org/city> ?c . ?c <http://ex.org/label> ?n } ORDER BY ?n",
        ],
        0,
    );
    let s = out(&o);
    assert!(s.contains("\"Berlin\"") && s.contains("\"Paris\""), "{s}");
    // --graph puts every quad into one graph, and a mapping's own graph maps conflict
    expect(
        d,
        &[
            "load",
            "--create",
            "--store",
            "db2",
            "--mapping",
            "map.yml",
            "--graph",
            "urn:g",
        ],
        0,
    );
    let o = expect(
        d,
        &[
            "query",
            "--store",
            "db2",
            "ASK { GRAPH <urn:g> { ?p <http://ex.org/city> ?c } }",
        ],
        0,
    );
    assert_eq!(out(&o).trim(), "yes");
    let graphed = YARRRML.replace(
        "    s: ex:city/$(id)\n",
        "    s: ex:city/$(id)\n    graphs: ex:other\n",
    );
    std::fs::write(d.join("graphed.yml"), graphed).unwrap();
    let o = expect(
        d,
        &[
            "load",
            "--store",
            "db2",
            "--mapping",
            "graphed.yml",
            "--graph",
            "urn:g",
        ],
        1,
    );
    assert!(err(&o).contains("mapping-graph-conflict"), "{}", err(&o));
}

#[test]
fn load_with_lookup_keeps_stored_blank_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("seed.ttl"), "[] <urn:code> \"A\" .\n").unwrap();
    std::fs::write(d.join("a.csv"), "id,code\n1,A\n").unwrap();
    std::fs::write(d.join("b.csv"), "id,code\n2,A\n").unwrap();
    // the engine writes a stored node of the first table as t0b0q0x and its label
    std::fs::write(
        d.join("client.nt"),
        "_:t0b0q0xb0 <urn:forged> <urn:x> .\n_:t0b0q0xb1 <urn:forged> <urn:x> .\n",
    )
    .unwrap();
    std::fs::write(
        d.join("link.rq"),
        "CONSTRUCT { ?c <urn:related> [ <urn:value> ?id ] } WHERE { ?c <urn:code> ?code }",
    )
    .unwrap();
    expect(d, &["load", "--create", "--store", "db", "seed.ttl"], 0);
    let load = [
        "load",
        "--store",
        "db",
        "--lookup",
        "--template",
        "link.rq",
        "a.csv",
        "b.csv",
        "client.nt",
    ];
    expect(d, &load, 0);
    let ask = |q: &str| {
        let o = expect(d, &["query", "--store", "db", q], 0);
        out(&o).trim().to_owned()
    };
    // both tables link to the stored node, each with a fresh node of its own
    assert_eq!(
        ask(
            "ASK { ?c <urn:code> \"A\" ; <urn:related> ?x , ?y . ?x <urn:value> \"1\" . ?y <urn:value> \"2\" FILTER(?x != ?y) }"
        ),
        "yes"
    );
    assert_eq!(
        ask("ASK { ?c <urn:code> \"A\" ; <urn:forged> ?x }"),
        "no",
        "an RDF file cannot name a stored node"
    );
    assert_eq!(ask("ASK { ?c <urn:forged> ?x }"), "yes");
}

#[test]
fn stored_mappings_run_into_a_database() {
    let dir = setup();
    let d = dir.path();
    std::fs::write(
        d.join("seed.ttl"),
        "<http://ex.org/x> <http://ex.org/y> 1 .\n",
    )
    .unwrap();
    expect(d, &["load", "--create", "--store", "db", "seed.ttl"], 0);
    // a mapping into a named graph, so replace mode knows what it clears
    let graphed = YARRRML
        .replace(
            "    s: ex:person/$(id)\n",
            "    s: ex:person/$(id)\n    graphs: ex:g\n",
        )
        .replace(
            "    s: ex:city/$(id)\n",
            "    s: ex:city/$(id)\n    graphs: ex:g\n",
        );
    std::fs::write(d.join("g.yml"), &graphed).unwrap();
    let o = expect(
        d,
        &[
            "graph",
            "mapping",
            "put",
            "people",
            "g.yml",
            "--store",
            "db",
            "--description",
            "people and cities",
        ],
        0,
    );
    assert!(out(&o).contains("version 1"), "{}", out(&o));
    let o = expect(d, &["graph", "mapping", "list", "--store", "db"], 0);
    assert!(out(&o).contains("people  v1  yarrrml"), "{}", out(&o));
    let o = expect(
        d,
        &["graph", "mapping", "get", "people", "--store", "db"],
        0,
    );
    assert_eq!(out(&o), graphed);

    let o = expect(
        d,
        &[
            "graph",
            "mapping",
            "apply",
            "people",
            "--store",
            "db",
            "--dry-run",
        ],
        0,
    );
    assert!(out(&o).contains("dry run"), "{}", out(&o));
    let o = expect(
        d,
        &["graph", "mapping", "apply", "people", "--store", "db"],
        0,
    );
    assert!(out(&o).contains("commit"), "{}", out(&o));
    let count = |d: &Path| {
        let o = expect(
            d,
            &[
                "query",
                "--store",
                "db",
                "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <http://ex.org/g> { ?s ?p ?o } }",
            ],
            0,
        );
        out(&o)
    };
    assert!(count(d).contains("8"), "{}", count(d));
    // one person fewer: replace mode removes Bo's triples, add mode would keep them
    std::fs::write(d.join("people.csv"), "id,name,city\n1,Ann,b\n").unwrap();
    expect(
        d,
        &[
            "graph", "mapping", "apply", "people", "--store", "db", "--mode", "replace",
        ],
        0,
    );
    assert!(count(d).contains("5"), "{}", count(d));
    // the default graph was not touched
    let o = expect(
        d,
        &[
            "query",
            "--store",
            "db",
            "ASK { <http://ex.org/x> <http://ex.org/y> 1 }",
        ],
        0,
    );
    assert!(out(&o).trim() == "yes", "{}", out(&o));
    let o = expect(d, &["graph", "mapping", "list", "--store", "db"], 0);
    assert!(out(&o).contains("last run"), "{}", out(&o));

    // replace mode refuses a template graph map
    let templated = YARRRML.replace(
        "    s: ex:person/$(id)\n",
        "    s: ex:person/$(id)\n    graphs: ex:g/$(id)\n",
    );
    std::fs::write(d.join("t.yml"), templated).unwrap();
    expect(
        d,
        &["graph", "mapping", "put", "tg", "t.yml", "--store", "db"],
        0,
    );
    let o = expect(
        d,
        &[
            "graph", "mapping", "apply", "tg", "--store", "db", "--mode", "replace",
        ],
        1,
    );
    assert!(err(&o).contains("constant graph maps"), "{}", err(&o));

    expect(
        d,
        &[
            "graph", "mapping", "delete", "--yes", "people", "--store", "db",
        ],
        0,
    );
    expect(
        d,
        &["graph", "mapping", "get", "people", "--store", "db"],
        1,
    );
}

#[test]
fn csvw_standard_mode_checks_foreign_keys() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("customer.csv"), "id,name\n1,Ann\n").unwrap();
    std::fs::write(d.join("orders.csv"), "id,customer\n10,1\n11,2\n").unwrap();
    std::fs::write(
        d.join("meta.json"),
        r#"{"@context": "http://www.w3.org/ns/csvw", "tables": [
            {"url": "customer.csv", "tableSchema": {"primaryKey": "id",
              "aboutUrl": "http://ex.org/c/{id}",
              "columns": [{"name": "id"}, {"name": "name"}]}},
            {"url": "orders.csv", "tableSchema": {
              "aboutUrl": "http://ex.org/o/{id}",
              "columns": [{"name": "id"}, {"name": "customer"}],
              "foreignKeys": [{"columnReference": "customer",
                "reference": {"resource": "customer.csv", "columnReference": "id"}}]}}]}"#,
    )
    .unwrap();
    let o = expect(
        d,
        &[
            "load",
            "--create",
            "--store",
            "db",
            "--mapping",
            "meta.json",
            "--csvw-mode",
            "standard",
        ],
        1,
    );
    assert!(
        err(&o).contains("is not among the values of column id"),
        "{}",
        err(&o)
    );
    std::fs::write(d.join("orders.csv"), "id,customer\n10,1\n").unwrap();
    expect(
        d,
        &[
            "load",
            "--create",
            "--store",
            "db",
            "--mapping",
            "meta.json",
            "--csvw-mode",
            "standard",
        ],
        0,
    );
    let o = expect(
        d,
        &[
            "query",
            "--store",
            "db",
            "ASK { ?g a <http://www.w3.org/ns/csvw#TableGroup> ; <http://www.w3.org/ns/csvw#table> ?t . ?t <http://www.w3.org/ns/csvw#row> ?r }",
        ],
        0,
    );
    assert!(out(&o).trim() == "yes", "{}", out(&o));
    // the two tables belong to one table group
    let o = expect(
        d,
        &[
            "query",
            "--store",
            "db",
            "ASK { ?g a <http://www.w3.org/ns/csvw#TableGroup> ; <http://www.w3.org/ns/csvw#table> ?a , ?b . FILTER (?a != ?b) }",
        ],
        0,
    );
    assert!(out(&o).trim() == "yes", "{}", out(&o));
}

#[test]
fn templates_read_the_target_database_with_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(
        d.join("countries.ttl"),
        "<http://ex.org/country/de> <http://ex.org/isoCode> \"DE\" .\n",
    )
    .unwrap();
    expect(
        d,
        &["load", "--create", "--store", "db", "countries.ttl"],
        0,
    );
    std::fs::write(d.join("people.csv"), "id,code\n1,DE\n").unwrap();
    std::fs::write(
        d.join("t.rq"),
        "PREFIX ex: <http://ex.org/>\nCONSTRUCT { ?p ex:country ?c } WHERE {\n  BIND(IRI(CONCAT(\"http://ex.org/p/\", ?id)) AS ?p)\n  ?c ex:isoCode ?code\n}\n",
    )
    .unwrap();
    // without --lookup the template reads an empty dataset and makes nothing
    expect(
        d,
        &["load", "--store", "db", "--template", "t.rq", "people.csv"],
        0,
    );
    let ask = "ASK { <http://ex.org/p/1> <http://ex.org/country> <http://ex.org/country/de> }";
    let o = expect(d, &["query", "--store", "db", ask], 0);
    assert_eq!(out(&o).trim(), "no");
    let o = expect(
        d,
        &[
            "load",
            "--store",
            "db",
            "--template",
            "t.rq",
            "--lookup",
            "people.csv",
        ],
        0,
    );
    assert!(err(&o).contains("read commit"), "{}", err(&o));
    let o = expect(d, &["query", "--store", "db", ask], 0);
    assert_eq!(out(&o).trim(), "yes");
    // --lookup needs the database
    let o = expect(
        d,
        &[
            "tools",
            "convert",
            "--input-format",
            "csv",
            "--template",
            "t.rq",
            "--lookup",
            "people.csv",
        ],
        1,
    );
    assert!(err(&o).contains("--store"), "{}", err(&o));
}

/// `sparkles ARGS` in `dir` with `SPARKLES_SERVER` set to `server`, or removed when it is
/// `None`, expecting exit status `code`.
fn expect_ambient(dir: &Path, args: &[&str], server: Option<&str>, code: i32) -> Output {
    let mut c = Command::new(BIN);
    c.args(args)
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env_remove("SPARKLES_TOKEN");
    match server {
        Some(s) => c.env("SPARKLES_SERVER", s),
        None => c.env_remove("SPARKLES_SERVER"),
    };
    let o = c.output().unwrap();
    assert_eq!(
        o.status.code(),
        Some(code),
        "sparkles {args:?} (SPARKLES_SERVER={server:?})\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    o
}

/// The same status, standard output and standard error.
fn assert_same(a: &Output, b: &Output, what: &str) {
    assert_eq!(a.status.code(), b.status.code(), "{what}: status");
    assert_eq!(out(a), out(b), "{what}: stdout");
    assert_eq!(err(a), err(b), "{what}: stderr");
}

/// Every directory and file under `root` with the file's bytes, to show that a refused
/// command created, changed and removed nothing, including store lock and WAL files.
fn tree(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    fn walk(
        root: &Path,
        dir: &Path,
        out: &mut std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>,
    ) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(root).unwrap().to_path_buf();
            if p.is_dir() {
                out.insert(rel, None);
                walk(root, &p, out);
            } else {
                out.insert(rel, Some(std::fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Reject connections immediately so a regression cannot leave the CLI waiting on HTTP.
struct QuietServer {
    url: String,
    done: std::sync::mpsc::Sender<()>,
    worker: std::thread::JoinHandle<usize>,
}

impl QuietServer {
    fn new() -> Self {
        use std::io::ErrorKind;
        use std::sync::mpsc::{self, RecvTimeoutError};
        use std::time::Duration;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (done, stop) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut connections = 0;
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        drop(stream);
                        connections += 1;
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        if stop.recv_timeout(Duration::from_millis(5))
                            != Err(RecvTimeoutError::Timeout)
                        {
                            return connections + usize::from(listener.accept().is_ok());
                        }
                    }
                    Err(e) => panic!("listen: {e}"),
                }
            }
        });
        Self { url, done, worker }
    }

    fn assert_no_request(self) {
        drop(self.done);
        assert_eq!(self.worker.join().unwrap(), 0, "unexpected HTTP connection");
    }
}

#[test]
fn render_ignores_the_ambient_server() {
    let dir = setup();
    let d = dir.path();
    let server = QuietServer::new();
    let ambient = Some(server.url.as_str());

    // standard output: compare runs with and without SPARKLES_SERVER
    let plain = expect_ambient(d, &["tools", "map", "render", "map.yml"], None, 0);
    assert!(
        out(&plain).contains("<http://ex.org/city/p>"),
        "{}",
        out(&plain)
    );
    assert!(err(&plain).ends_with(" 8 quads\n"), "{}", err(&plain));
    let render = expect_ambient(d, &["tools", "map", "render", "map.yml"], ambient, 0);
    assert_same(&plain, &render, "map render");

    // a file, another syntax and inputs, with the options in either place
    std::fs::rename(d.join("cities.csv"), d.join("towns.csv")).unwrap();
    let first = expect_ambient(
        d,
        &[
            "tools",
            "map",
            "render",
            "map.yml",
            "--source",
            "cities.csv=towns.csv",
            "--format",
            "ttl",
            "-o",
            "first.ttl",
        ],
        ambient,
        0,
    );
    let render = expect_ambient(
        d,
        &[
            "tools",
            "map",
            "render",
            "--format",
            "ttl",
            "-o",
            "render.ttl",
            "--source",
            "cities.csv=towns.csv",
            "map.yml",
        ],
        ambient,
        0,
    );
    assert_same(&first, &render, "map render -o");
    assert!(out(&render).is_empty(), "{}", out(&render));
    let ttl = std::fs::read_to_string(d.join("render.ttl")).unwrap();
    assert!(ttl.contains("Berlin"), "{ttl}");
    assert_ne!(ttl, out(&plain));
    assert_eq!(ttl, std::fs::read_to_string(d.join("first.ttl")).unwrap());

    let first = expect_ambient(d, &["tools", "map", "render", "missing.yml"], None, 1);
    let render = expect_ambient(d, &["tools", "map", "render", "missing.yml"], ambient, 1);
    assert_same(&first, &render, "missing mapping file");

    // file rendering has no preview
    let o = expect_ambient(
        d,
        &["tools", "map", "render", "map.yml", "--dry-run"],
        ambient,
        1,
    );
    assert!(out(&o).is_empty(), "{}", out(&o));
    assert!(
        err(&o).contains("unsupported-preview: tools map render"),
        "{}",
        err(&o)
    );

    server.assert_no_request();
}

/// Two databases with the same history and the stored mapping `people` into `ex:g`.
fn twin_stores(d: &Path) {
    std::fs::write(
        d.join("seed.ttl"),
        "<http://ex.org/x> <http://ex.org/y> 1 .\n",
    )
    .unwrap();
    let graphed = YARRRML
        .replace(
            "    s: ex:person/$(id)\n",
            "    s: ex:person/$(id)\n    graphs: ex:g\n",
        )
        .replace(
            "    s: ex:city/$(id)\n",
            "    s: ex:city/$(id)\n    graphs: ex:g\n",
        );
    std::fs::write(d.join("g.yml"), graphed).unwrap();
    let templated = YARRRML.replace(
        "    s: ex:person/$(id)\n",
        "    s: ex:person/$(id)\n    graphs: ex:g/$(id)\n",
    );
    std::fs::write(d.join("t.yml"), templated).unwrap();
    for db in ["a", "b"] {
        expect_ambient(d, &["load", "--create", "--store", db, "seed.ttl"], None, 0);
        expect_ambient(
            d,
            &["graph", "mapping", "put", "people", "g.yml", "--store", db],
            None,
            0,
        );
        expect_ambient(
            d,
            &["graph", "mapping", "put", "tg", "t.yml", "--store", db],
            None,
            0,
        );
    }
}

/// Every quad of database `db`, in order.
fn quads(d: &Path, db: &str) -> String {
    out(&expect_ambient(
        d,
        &[
            "query",
            "--store",
            db,
            "SELECT ?g ?s ?p ?o WHERE { { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } } } ORDER BY ?g ?s ?p ?o",
        ],
        None,
        0,
    ))
}

#[test]
fn apply_is_reproducible_across_stores() {
    let dir = setup();
    let d = dir.path();
    twin_stores(d);
    let server = QuietServer::new();
    let ambient = Some(server.url.as_str());
    let both = |first: &[&str], apply: &[&str], code: i32, what: &str| {
        let l = expect_ambient(d, first, ambient, code);
        let a = expect_ambient(d, apply, ambient, code);
        assert_same(&l, &a, what);
        l
    };

    let o = both(
        &[
            "graph",
            "mapping",
            "apply",
            "people",
            "--store",
            "a",
            "--dry-run",
        ],
        &[
            "graph",
            "mapping",
            "apply",
            "people",
            "--store",
            "b",
            "--dry-run",
        ],
        0,
        "dry run",
    );
    assert!(
        out(&o).contains("nothing committed (dry run)"),
        "{}",
        out(&o)
    );
    let after_preview = quads(d, "a");
    assert_eq!(after_preview, quads(d, "b"));
    assert!(
        !after_preview.contains("\"Berlin\""),
        "the dry run committed"
    );

    let o = both(
        &[
            "graph",
            "mapping",
            "apply",
            "people",
            "--store",
            "a",
            "--message",
            "first run",
        ],
        &[
            "graph",
            "mapping",
            "apply",
            "--message",
            "first run",
            "--store",
            "b",
            "people",
        ],
        0,
        "add",
    );
    assert!(out(&o).contains("8 quads; commit"), "{}", out(&o));
    let after_add = quads(d, "a");
    assert_eq!(after_add, quads(d, "b"));
    assert!(after_add.contains("\"Berlin\""));

    // one person fewer: replace mode removes Bo's triples on both
    std::fs::write(d.join("people.csv"), "id,name,city\n1,Ann,b\n").unwrap();
    both(
        &[
            "graph", "mapping", "apply", "people", "--store", "a", "--mode", "replace",
        ],
        &[
            "graph", "mapping", "apply", "people", "--mode", "replace", "--store", "b",
        ],
        0,
        "replace",
    );
    let after_replace = quads(d, "a");
    assert_eq!(after_replace, quads(d, "b"));
    assert!(!after_replace.contains("\"Bo\""), "{after_replace}");

    // the same refusals: a template graph map in replace mode and an unknown name
    let o = both(
        &[
            "graph", "mapping", "apply", "tg", "--store", "a", "--mode", "replace",
        ],
        &[
            "graph", "mapping", "apply", "tg", "--store", "b", "--mode", "replace",
        ],
        1,
        "replace with a template graph map",
    );
    assert!(err(&o).contains("constant graph maps"), "{}", err(&o));
    both(
        &["graph", "mapping", "apply", "nobody", "--store", "a"],
        &["graph", "mapping", "apply", "nobody", "--store", "b"],
        1,
        "unknown mapping",
    );
    assert_eq!(quads(d, "a"), quads(d, "b"));
    server.assert_no_request();
}

#[test]
fn explicit_mapping_refusals_leave_the_store_and_server_untouched() {
    let dir = setup();
    let d = dir.path();
    let server = QuietServer::new();
    let config = d.join("config/sparkles");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("credentials.toml"),
        format!("default_server = \"{}\"\n", server.url),
    )
    .unwrap();
    expect_ambient(
        d,
        &[
            "graph", "mapping", "put", "people", "map.yml", "--store", "db",
        ],
        None,
        0,
    );
    let before = tree(d);
    let url = server.url.as_str();
    let saved_only = expect_ambient(d, &["graph", "mapping", "apply", "people"], None, 2);
    assert!(saved_only.stdout.is_empty(), "{}", out(&saved_only));
    assert!(
        err(&saved_only).contains("required arguments were not provided"),
        "{}",
        err(&saved_only)
    );
    for (args, message) in [
        (
            &["graph", "mapping", "apply", "people"][..],
            "required arguments were not provided",
        ),
        (
            &[
                "graph",
                "mapping",
                "apply",
                "people",
                "--store",
                "db",
                "--dataset",
                "ds",
            ][..],
            "cannot be used with",
        ),
        (
            &[
                "graph",
                "mapping",
                "apply",
                "people",
                "--server",
                url,
                "--dataset",
                "ds",
                "--dry-run",
            ][..],
            "cannot be used with",
        ),
        (
            &["tools", "map", "render", "map.yml", "--store", "db"][..],
            "unexpected argument '--store'",
        ),
    ] {
        let o = expect_ambient(d, args, Some(url), 2);
        assert!(o.stdout.is_empty(), "{args:?}: {}", out(&o));
        assert!(err(&o).contains(message), "{args:?}: {}", err(&o));
    }
    assert_eq!(tree(d), before);
    server.assert_no_request();
}

#[cfg(not(feature = "auth"))]
#[test]
fn remote_apply_requires_a_remote_client() {
    let dir = setup();
    let server = QuietServer::new();
    let o = expect_ambient(
        dir.path(),
        &[
            "graph",
            "mapping",
            "apply",
            "people",
            "--server",
            &server.url,
            "--dataset",
            "ds",
        ],
        None,
        1,
    );
    assert!(o.stdout.is_empty(), "{}", out(&o));
    assert!(
        err(&o).contains("this build has no remote client"),
        "{}",
        err(&o)
    );
    server.assert_no_request();
}

#[test]
fn render_and_apply_help() {
    let dir = setup();
    let d = dir.path();
    let o = expect_ambient(d, &["graph", "mapping", "--help"], None, 0);
    let help = out(&o);
    for route in ["apply", "get", "put"] {
        assert!(
            help.lines()
                .any(|l| l.split_whitespace().next() == Some(route)),
            "{route}: {help}"
        );
    }
    let options = |args: &[&str]| -> Vec<String> {
        out(&expect_ambient(d, args, Some("http://127.0.0.1:9"), 0))
            .lines()
            .filter_map(|l| {
                let t = l.trim_start();
                t.starts_with('-').then(|| {
                    t.split([' ', ','])
                        .find(|w| w.starts_with("--"))
                        .unwrap_or_default()
                        .to_string()
                })
            })
            .collect()
    };
    let render = options(&["tools", "map", "render", "--help"]);
    for flag in ["--format", "--output", "--source", "--mapping-kind"] {
        assert!(
            render.iter().any(|f| f == flag),
            "render {flag}: {render:?}"
        );
    }
    for flag in [
        "--store",
        "--server",
        "--dataset",
        "--mode",
        "--dry-run",
        "--message",
    ] {
        assert!(
            !render.iter().any(|f| f == flag),
            "render {flag}: {render:?}"
        );
    }
    let apply = options(&["graph", "mapping", "apply", "--help"]);
    for flag in [
        "--store",
        "--server",
        "--dataset",
        "--mode",
        "--dry-run",
        "--message",
    ] {
        assert!(apply.iter().any(|f| f == flag), "apply {flag}: {apply:?}");
    }
    for flag in ["--format", "--output", "--mapping-kind"] {
        assert!(!apply.iter().any(|f| f == flag), "apply {flag}: {apply:?}");
    }
    let o = expect_ambient(d, &["graph", "mapping", "apply", "--help"], None, 0);
    assert!(!out(&o).contains("[env: SPARKLES_SERVER"), "{}", out(&o));
}

#[cfg(feature = "auth")]
#[test]
fn stored_mappings_on_a_server() {
    let dir = setup();
    let d = dir.path();
    let (_server, port) = common::ServerProcess::start(
        common::serve()
            .current_dir(d)
            .args(["--data-dir", "data"])
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG"),
        &d.join("server.log"),
    );
    common::wait_ready(port);
    let url = format!("http://127.0.0.1:{port}");
    expect(d, &["dataset", "create", "ds", "--server", &url], 0);
    let at = ["--server", url.as_str(), "--dataset", "ds"];
    let with = |args: &[&'static str]| -> Vec<String> {
        args.iter()
            .map(|s| s.to_string())
            .chain(at.iter().map(|s| s.to_string()))
            .collect()
    };
    let run = |args: Vec<String>, code: i32| {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        expect(d, &a, code)
    };
    let o = run(
        with(&[
            "graph",
            "mapping",
            "put",
            "people",
            "map.yml",
            "--message",
            "first café",
        ]),
        0,
    );
    assert!(out(&o).contains("version 1"), "{}", out(&o));
    let o = run(with(&["graph", "mapping", "list"]), 0);
    assert!(out(&o).contains("people  v1  yarrrml"), "{}", out(&o));
    let o = run(with(&["graph", "mapping", "get", "people"]), 0);
    assert_eq!(out(&o), YARRRML);
    let o = run(
        with(&[
            "graph",
            "mapping",
            "apply",
            "people",
            "--source",
            "people.csv=people.csv",
            "--source",
            "cities.csv=cities.csv",
        ]),
        0,
    );
    assert!(out(&o).contains("\"quads\": 8"), "{}", out(&o));

    // map apply runs the same stored mapping into a second dataset with the same request
    expect(d, &["dataset", "create", "ds2", "--server", &url], 0);
    expect(
        d,
        &[
            "graph",
            "mapping",
            "put",
            "people",
            "map.yml",
            "--server",
            &url,
            "--dataset",
            "ds2",
        ],
        0,
    );
    let applied = expect(
        d,
        &[
            "graph",
            "mapping",
            "apply",
            "people",
            "--source",
            "people.csv=people.csv",
            "--source",
            "cities.csv=cities.csv",
            "--server",
            &url,
            "--dataset",
            "ds2",
        ],
        0,
    );
    assert_eq!(err(&applied), err(&o));
    let report = |o: &Output| -> serde_json::Value { serde_json::from_slice(&o.stdout).unwrap() };
    let (first, applied) = (report(&o), report(&applied));
    for key in [
        "mapping", "version", "mode", "rows", "quads", "count", "warnings",
    ] {
        assert_eq!(first[key], applied[key], "{key}: {first} {applied}");
    }
    // a server without --dataset is refused before any request
    let o = expect(
        d,
        &["graph", "mapping", "apply", "people", "--server", &url],
        2,
    );
    assert!(out(&o).is_empty(), "{}", out(&o));
    run(with(&["graph", "mapping", "delete", "--yes", "people"]), 0);
    run(with(&["graph", "mapping", "get", "people"]), 1);
}
