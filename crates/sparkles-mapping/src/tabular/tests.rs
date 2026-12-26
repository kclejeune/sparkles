//! The acceptance examples of spec C05 and the malformed inputs it names.

use super::*;
use sparkles_core::error::BudgetKind;
use std::io::Cursor;

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

fn run(csv: &str, opts: &Options) -> Result<Vec<String>> {
    let mut out = Vec::new();
    convert(Cursor::new(csv.as_bytes().to_vec()), opts, &mut |t| {
        out.push(t.to_string());
        Ok(())
    })?;
    out.sort();
    Ok(out)
}

fn default_opts(key: Option<&str>, base: &str) -> Options {
    let mut o = Options::new(
        Mapping::Default {
            key: key.map(str::to_string),
        },
        "people.csv",
    );
    o.base = Some(base.into());
    o
}

fn csvw(meta: &str, name: &str) -> Options {
    let m = csvw::parse(meta, Some("file:///data/meta.json")).unwrap();
    Options::new(Mapping::Csvw(Arc::new(m)), name)
}

fn template(q: &str, meta: Option<&str>) -> Options {
    let t = Template::parse(q, None).unwrap();
    let metadata = meta.map(|m| Arc::new(csvw::parse(m, Some("file:///data/meta.json")).unwrap()));
    Options::new(
        Mapping::Template {
            template: Arc::new(t),
            metadata,
        },
        "people.csv",
    )
}

/// T1: a key column and a namespace.
#[test]
fn default_mapping_with_key() {
    let got = run(
        "id,name\n7,Ann\n8,Bob\n",
        &default_opts(Some("id"), "http://example.org/p/"),
    )
    .unwrap();
    assert_eq!(
        got,
        [
            "<http://example.org/p/7> <http://example.org/p/id> \"7\"",
            "<http://example.org/p/7> <http://example.org/p/name> \"Ann\"",
            "<http://example.org/p/8> <http://example.org/p/id> \"8\"",
            "<http://example.org/p/8> <http://example.org/p/name> \"Bob\"",
        ]
    );
    // an empty key would merge rows; a missing key column is named
    let e = run("id,name\n,Ann\n", &default_opts(Some("id"), "http://e/")).unwrap_err();
    assert!(
        e.to_string()
            .contains("row 2, column 1 (id): the value is required"),
        "{e}"
    );
    let e = run("id,name\n1,Ann\n", &default_opts(Some("nope"), "http://e/")).unwrap_err();
    assert!(e.to_string().contains("no column \"nope\""), "{e}");
}

/// T2: without a key, rows are named by their RFC 7111 fragment in the file.
#[test]
fn default_mapping_rows_and_titles() {
    let mut o = Options::new(Mapping::Default { key: None }, "people.csv");
    o.file_url = Some("file:///data/people.csv".into());
    let got = run("Person ID,name\n7,Ann\n8,\n", &o).unwrap();
    assert_eq!(
        got,
        [
            "<file:///data/people.csv#row=2> <file:///data/people.csv#Person%20ID> \"7\"",
            "<file:///data/people.csv#row=2> <file:///data/people.csv#name> \"Ann\"",
            "<file:///data/people.csv#row=3> <file:///data/people.csv#Person%20ID> \"8\"",
        ]
    );
    // no base and no file: nothing to name the subjects with
    let o = Options::new(Mapping::Default { key: None }, "body");
    assert!(run("a\n1\n", &o).is_err());
}

/// `sparkles csv mapping` prints metadata that maps a table as the default mapping does.
#[test]
fn default_metadata_matches_the_default_mapping() {
    let csv = "id,full name\n7,Ann Lee\n8,Bob\n";
    let mut o = default_opts(Some("id"), "http://example.org/p/");
    o.file_url = Some("file:///data/people.csv".into());
    let m = default_metadata(Cursor::new(csv), &o, Some("id")).unwrap();
    let meta = csvw::parse(&m.to_string(), None).unwrap();
    let mut o2 = Options::new(Mapping::Csvw(Arc::new(meta)), "people.csv");
    o2.file_url = o.file_url.clone();
    assert_eq!(run(csv, &o).unwrap(), run(csv, &o2).unwrap());
    let o = default_opts(None, "http://example.org/p/");
    let m = default_metadata(Cursor::new(csv), &o, None).unwrap();
    let meta = csvw::parse(&m.to_string(), None).unwrap();
    let o2 = Options::new(Mapping::Csvw(Arc::new(meta)), "people.csv");
    assert_eq!(run(csv, &o).unwrap(), run(csv, &o2).unwrap());
}

const META: &str = r#"{
  "@context": "http://www.w3.org/ns/csvw",
  "url": "people.csv",
  "tableSchema": {
    "aboutUrl": "http://example.org/person/{id}",
    "columns": [
      { "name": "id", "titles": "ID", "datatype": "integer",
        "propertyUrl": "http://example.org/id" },
      { "name": "name", "titles": "Name", "propertyUrl": "schema:name", "lang": "en" },
      { "name": "born", "titles": "Born",
        "datatype": { "base": "date", "format": "dd/MM/yyyy" },
        "propertyUrl": "schema:birthDate" },
      { "name": "tags", "titles": "Tags", "separator": ";",
        "propertyUrl": "schema:keywords" },
      { "name": "employer", "titles": "Employer", "null": ["", "n/a"],
        "propertyUrl": "schema:worksFor",
        "valueUrl": "http://example.org/org/{employer}" },
      { "virtual": true, "propertyUrl": "rdf:type", "valueUrl": "schema:Person" }
    ]
  }
}"#;

/// T3: the metadata of spec §3.
#[test]
fn csvw_metadata() {
    let got = run(
        "ID,Name,Born,Tags,Employer\n7,Ann,03/04/1990,a;b,n/a\n8,Bob,01/01/2000,,Acme Corp\n",
        &csvw(META, "people.csv"),
    )
    .unwrap();
    let p7 = "<http://example.org/person/7>";
    let p8 = "<http://example.org/person/8>";
    let s = "http://schema.org/";
    let mut want = vec![
        format!("{p7} <http://example.org/id> \"7\"^^<{XSD}integer>"),
        format!("{p7} <{s}name> \"Ann\"@en"),
        format!("{p7} <{s}birthDate> \"1990-04-03\"^^<{XSD}date>"),
        format!("{p7} <{s}keywords> \"a\""),
        format!("{p7} <{s}keywords> \"b\""),
        format!("{p7} <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{s}Person>"),
        format!("{p8} <http://example.org/id> \"8\"^^<{XSD}integer>"),
        format!("{p8} <{s}name> \"Bob\"@en"),
        format!("{p8} <{s}birthDate> \"2000-01-01\"^^<{XSD}date>"),
        format!("{p8} <{s}worksFor> <http://example.org/org/Acme%20Corp>"),
        format!("{p8} <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{s}Person>"),
    ];
    want.sort();
    assert_eq!(got, want);
}

/// T4: a value that does not match its datatype names the file, row and column.
#[test]
fn invalid_values_name_their_cell() {
    let e = run(
        "ID,Name,Born,Tags,Employer\n7,Ann,31/02/1990,,\n",
        &csvw(META, "people.csv"),
    )
    .unwrap_err();
    let m = e.to_string();
    assert!(
        m.contains("people.csv: row 2, column 3 (born): \"31/02/1990\" is not a valid date"),
        "{m}"
    );
    let e = run(
        "ID,Name,Born,Tags,Employer\nseven,Ann,03/04/1990,,\n",
        &csvw(META, "people.csv"),
    )
    .unwrap_err();
    assert!(e.to_string().contains("column 1 (id)"), "{e}");
    // a quoted cell with a line break: the line is named too
    let e = run(
        "ID,Name,Born,Tags,Employer\n\"7\",\"A\nnn\",x,,\n",
        &csvw(META, "people.csv"),
    )
    .unwrap_err();
    assert!(e.to_string().contains("row 2, column 3 (born)"), "{e}");
}

/// T5: rows of the wrong length, unclosed quotes, bad UTF-8, too many columns.
#[test]
fn malformed_tables() {
    let o = default_opts(None, "http://e/");
    let e = run("a,b\n1,2\n1,2,3\n", &o).unwrap_err();
    assert!(
        e.to_string()
            .contains("row 3 has 3 cells and the table has 2 columns"),
        "{e}"
    );
    let e = run("a,b\n1,2\n1\n", &o).unwrap_err();
    assert!(e.to_string().contains("row 3 has 1 cells"), "{e}");
    // an unclosed quote reads on until the record limit
    let mut o2 = default_opts(None, "http://e/");
    o2.limits.max_record_bytes = 1000;
    let mut csv = String::from("a,b\n1,\"open\n");
    for i in 0..100_000 {
        csv.push_str(&format!("{i},x\n"));
    }
    let e = run(&csv, &o2).unwrap_err();
    assert!(
        e.to_string().contains("row 2: a record is longer than"),
        "{e}"
    );
    // under the limit, an unclosed quote ends at the end of the file, as in the csv crate
    let got = run("a,b\n1,\"open\n2,x\n", &o).unwrap();
    assert_eq!(got[1], "<http://e/row=2> <http://e/b> \"open\\n2,x\"");
    let mut bad = b"a,b\n1,".to_vec();
    bad.extend([0xff, 0xfe]);
    bad.extend(b"\n");
    let mut out = Vec::new();
    let e = convert(Cursor::new(bad), &o, &mut |t| {
        out.push(t.clone());
        Ok(())
    })
    .unwrap_err();
    assert!(
        e.to_string()
            .contains("row 2, field 2: the table is not UTF-8"),
        "{e}"
    );
    let mut o3 = default_opts(None, "http://e/");
    o3.limits.max_columns = 2;
    assert!(run("a,b,c\n1,2,3\n", &o3).is_err());
    // an empty file and a header alone give nothing
    assert!(run("", &o).unwrap().is_empty());
    assert!(run("a,b\n", &o).unwrap().is_empty());
    // a byte-order mark is not part of the first title
    let got = run("\u{feff}a\n1\n", &o).unwrap();
    assert_eq!(got, ["<http://e/row=2> <http://e/a> \"1\""]);
}

/// T6: the CONSTRUCT template of spec §5.1 gives the triples of the metadata.
#[test]
fn templates() {
    let q = r#"
        PREFIX schema: <http://schema.org/>
        PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
        CONSTRUCT {
          ?person a schema:Person ; schema:name ?name ; schema:birthDate ?born ; schema:position ?ROWNUM .
        }
        WHERE {
          BIND (IRI(CONCAT("http://example.org/person/", ?id)) AS ?person)
          BIND (xsd:date(?born_on) AS ?born)
        }"#;
    let got = run(
        "id,name,born on\n7,Ann,1990-04-03\n8,,2000-01-01\n",
        &template(q, None),
    )
    .unwrap();
    let s = "http://schema.org/";
    let mut want = vec![
        format!(
            "<http://example.org/person/7> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{s}Person>"
        ),
        format!("<http://example.org/person/7> <{s}name> \"Ann\""),
        format!("<http://example.org/person/7> <{s}birthDate> \"1990-04-03\"^^<{XSD}date>"),
        format!("<http://example.org/person/7> <{s}position> \"1\"^^<{XSD}integer>"),
        format!(
            "<http://example.org/person/8> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{s}Person>"
        ),
        format!("<http://example.org/person/8> <{s}birthDate> \"2000-01-01\"^^<{XSD}date>"),
        format!("<http://example.org/person/8> <{s}position> \"2\"^^<{XSD}integer>"),
    ];
    want.sort();
    assert_eq!(got, want);
}

/// Templates with a mapping see typed values; without a header the columns are `?a`,
/// `?b`; FILTER and OPTIONAL see the row.
#[test]
fn templates_with_mappings_and_without_headers() {
    let meta = r#"{"@context": "http://www.w3.org/ns/csvw",
        "dialect": {"header": false},
        "tableSchema": {"columns": [
            {"datatype": "integer"},
            {"name": "org", "valueUrl": "http://e/org/{org}"}]}}"#;
    let q = "CONSTRUCT { ?s <http://e/n> ?n ; <http://e/org> ?org } WHERE { \
             BIND(IRI(CONCAT('http://e/', STR(?a))) AS ?s) BIND(?a + 1 AS ?n) FILTER(?a != 2) }";
    let got = run("1,x\n2,y\n3,z\n", &template(q, Some(meta))).unwrap();
    assert_eq!(
        got,
        [
            format!("<http://e/1> <http://e/n> \"2\"^^<{XSD}integer>"),
            "<http://e/1> <http://e/org> <http://e/org/x>".to_string(),
            format!("<http://e/3> <http://e/n> \"4\"^^<{XSD}integer>"),
            "<http://e/3> <http://e/org> <http://e/org/z>".to_string(),
        ]
    );
    // without a mapping the cells are strings, and empty cells are unbound
    let q = "CONSTRUCT { <http://e/s> <http://e/p> ?v } WHERE { OPTIONAL { BIND(1 AS ?unused) } FILTER(BOUND(?v)) }";
    let got = run("v\nx\n\ny\n\"\"\n", &template(q, None)).unwrap();
    assert_eq!(
        got,
        [
            "<http://e/s> <http://e/p> \"x\"",
            "<http://e/s> <http://e/p> \"y\""
        ]
    );
}

/// Every element that a WHERE clause can start with sees the row, ARQ's included.
#[test]
fn template_elements_see_the_row() {
    let want = [
        "<http://e/1> <http://e/p> \"1\"",
        "<http://e/2> <http://e/p> \"2\"",
    ];
    let iri = "IRI(CONCAT('http://e/', ?id))";
    for w in [
        format!("BIND({iri} AS ?s)"),
        format!("LET(?s := {iri})"),
        "UNFOLD(STRDT(CONCAT('[<http://e/', ?id, '>]'), <http://w3id.org/awslabs/neptune/SPARQL-CDTs/List>) AS ?s)".to_string(),
        format!("LATERAL {{ BIND({iri} AS ?s) }}"),
        format!("SEMIJOIN {{ VALUES ?id {{ '1' '2' }} }} BIND({iri} AS ?s)"),
        format!("ANTIJOIN {{ VALUES ?id {{ '3' }} }} LET(?s := {iri})"),
        format!("MINUS {{ VALUES ?id {{ '3' }} }} LET(?t := {iri}) BIND(?t AS ?s)"),
    ] {
        let q = format!("CONSTRUCT {{ ?s <http://e/p> ?id }} WHERE {{ {w} }}");
        assert_eq!(run("id\n1\n2\n", &template(&q, None)).unwrap(), want, "{q}");
    }
    // a nested group is evaluated on its own, as after a VALUES block
    let q = format!("CONSTRUCT {{ ?s <http://e/p> ?id }} WHERE {{ {{ BIND({iri} AS ?s) }} }}");
    assert!(run("id\n1\n", &template(&q, None)).unwrap().is_empty());
}

/// The marker of the rows' place is no name that a template can use.
#[test]
fn a_template_may_use_any_variable_name() {
    let q = "CONSTRUCT { <http://e/s> <http://e/p> ?__sparkles_rows, ?id } WHERE { BIND(1 AS ?__sparkles_rows) }";
    assert_eq!(
        run("id\nx\n", &template(q, None)).unwrap(),
        [
            format!("<http://e/s> <http://e/p> \"1\"^^<{XSD}integer>"),
            "<http://e/s> <http://e/p> \"x\"".to_string(),
        ]
    );
    // nor does a column of that name meet it
    let q = "CONSTRUCT { <http://e/s> <http://e/p> ?__sparkles_rows } WHERE { BIND(1 AS ?x) }";
    assert_eq!(
        run("__sparkles_rows\nx\n", &template(q, None)).unwrap(),
        ["<http://e/s> <http://e/p> \"x\""]
    );
}

/// The columns are in scope from the start of the WHERE clause, so a template cannot bind
/// one again, whether or not the table has rows.
#[test]
fn a_template_cannot_assign_a_column() {
    for w in [
        "BIND(1 AS ?id)",
        "BIND(1 AS ?ROWNUM)",
        "UNFOLD(?x AS ?y, ?id)",
        "LATERAL { BIND(1 AS ?id) }",
    ] {
        let o = template(
            &format!("CONSTRUCT {{ <http://e/s> <http://e/p> ?id }} WHERE {{ {w} }}"),
            None,
        );
        for csv in ["id\n", "id\n1\n"] {
            let e = run(csv, &o).unwrap_err().to_string();
            assert!(
                e.contains("people.csv") && e.contains("column of the table"),
                "{w}: {e}"
            );
        }
        // another table may leave the name free
        if w.contains("?id)") {
            run("other\n1\n", &o).unwrap();
        }
    }
}

/// Blank nodes of a template are new per row, also across batches.
#[test]
fn template_blank_nodes_per_row() {
    let q = "CONSTRUCT { _:n <http://e/v> ?v } WHERE {}";
    let mut o = template(q, None);
    o.limits.batch_rows = 2;
    let mut subjects = std::collections::HashSet::new();
    let mut n = 0;
    convert(Cursor::new("v\n1\n2\n3\n4\n5\n"), &o, &mut |t| {
        subjects.insert(t.subject.to_string());
        n += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!((n, subjects.len()), (5, 5));
}

/// T10: TSV has no quoting.
#[test]
fn tsv() {
    let mut o = default_opts(None, "http://e/");
    o.tsv = true;
    let got = run("a\tb\n\"x\ty \"z\"\n", &o).unwrap();
    assert_eq!(
        got,
        [
            "<http://e/row=2> <http://e/a> \"\\\"x\"",
            "<http://e/row=2> <http://e/b> \"y \\\"z\\\"\""
        ]
    );
    assert_eq!(tabular_kind(Path::new("a.TSV.gz")), Some(TabularKind::Tsv));
    assert_eq!(tabular_kind(Path::new("a.csv.zst")), Some(TabularKind::Csv));
    assert_eq!(tabular_kind(Path::new("a.ttl")), None);
    assert_eq!(
        tabular_media_type("text/csv; charset=utf-8"),
        Some(TabularKind::Csv)
    );
}

/// Dialects: skipped rows, two header rows, comments, other delimiters, no trimming,
/// skipped columns and blank rows.
#[test]
fn dialects() {
    let meta = r##"{"@context": ["http://www.w3.org/ns/csvw", {"@base": "http://e/"}],
        "url": "t.csv",
        "dialect": {"delimiter": ";", "skipRows": 1, "headerRowCount": 2,
                    "commentPrefix": "#", "trim": false, "skipColumns": 1,
                    "skipBlankRows": true}}"##;
    let csv = "junk line\nx;a;b\nx;A;B\n# a comment\nx; 1 ;2\nx;;\n";
    let got = run(csv, &csvw(meta, "t.csv")).unwrap();
    assert_eq!(
        got,
        [
            "_:t0r4 <http://e/t.csv#a> \" 1 \"",
            "_:t0r4 <http://e/t.csv#b> \"2\"",
        ]
    );
}

/// Lists, ordered lists, `default`, `_row` and `_column` in templates, suppressed
/// columns, number formats.
#[test]
fn csvw_details() {
    let meta = r##"{"@context": "http://www.w3.org/ns/csvw", "url": "http://e/t.csv",
        "tableSchema": {"aboutUrl": "#r{_row}", "columns": [
            {"name": "n", "datatype": {"base": "decimal", "format": {"groupChar": ",", "decimalChar": "."}},
             "propertyUrl": "http://e/n"},
            {"name": "l", "separator": " ", "ordered": true, "datatype": "integer",
             "propertyUrl": "http://e/l"},
            {"name": "d", "default": "none", "propertyUrl": "http://e/c{_column}"},
            {"name": "s", "suppressOutput": true}
        ]}}"##;
    let got = run("n,l,d,s\n\"1,234.50\",1 2,,x\n", &csvw(meta, "t.csv")).unwrap();
    let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    let mut want = vec![
        format!("<http://e/t.csv#r1> <http://e/n> \"1234.5\"^^<{XSD}decimal>"),
        "<http://e/t.csv#r1> <http://e/l> _:t0r2c2l0".to_string(),
        format!("_:t0r2c2l0 <{rdf}first> \"1\"^^<{XSD}integer>"),
        "_:t0r2c2l0 <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> _:t0r2c2l1".to_string(),
        format!("_:t0r2c2l1 <{rdf}first> \"2\"^^<{XSD}integer>"),
        format!("_:t0r2c2l1 <{rdf}rest> <{rdf}nil>"),
        "<http://e/t.csv#r1> <http://e/c3> \"none\"".to_string(),
    ];
    want.sort();
    assert_eq!(got, want);
}

/// A table group's tables are matched by file name; metadata errors are clear.
#[test]
fn table_groups_and_bad_metadata() {
    let meta = r#"{"@context": "http://www.w3.org/ns/csvw", "tables": [
        {"url": "a.csv", "tableSchema": {"aboutUrl": "http://e/a/{x}", "columns": [{"name": "x", "propertyUrl": "http://e/x"}]}},
        {"url": "dir/b.csv", "tableSchema": {"aboutUrl": "http://e/b/{y}", "columns": [{"name": "y", "propertyUrl": "http://e/y"}]}}
    ]}"#;
    let got = run("y\n1\n", &csvw(meta, "/tmp/b.csv")).unwrap();
    assert_eq!(got, ["<http://e/b/1> <http://e/y> \"1\""]);
    assert!(run("y\n1\n", &csvw(meta, "c.csv")).is_err());
    for (bad, why) in [
        (r#"{"tableSchema": {}}"#, "@context"),
        (
            r#"{"@context": "http://www.w3.org/ns/csvw", "tableSchema": "s.json"}"#,
            "inline",
        ),
        (
            r#"{"@context": "http://www.w3.org/ns/csvw", "tableSchema": {"columns": [{"name": "_x"}]}}"#,
            "reserves",
        ),
        (
            r#"{"@context": "http://www.w3.org/ns/csvw", "tableSchema": {"columns": [{"virtual": true}]}}"#,
            "valueUrl",
        ),
        (
            r#"{"@context": "http://www.w3.org/ns/csvw", "dialect": {"encoding": "latin1"}}"#,
            "utf-8",
        ),
        (
            r#"{"@context": "http://www.w3.org/ns/csvw", "tableSchema": {"aboutUrl": "{x"}}"#,
            "unclosed",
        ),
    ] {
        let e = csvw::parse(bad, None).unwrap_err();
        assert!(e.contains(why), "{bad}: {e}");
    }
    let m = csvw::parse(
        r#"{"@context": "http://www.w3.org/ns/csvw", "dc:title": "x", "notes": [], "frob": 1}"#,
        None,
    )
    .unwrap();
    assert_eq!(m.warnings, ["table property \"frob\" is ignored"]);
    // the header must match the metadata's columns in number
    let e = run("ID,Name\n1,a\n", &csvw(META, "people.csv")).unwrap_err();
    assert!(e.to_string().contains("the header has 2 columns"), "{e}");
    // relative IRIs need a table URL
    let meta = r#"{"@context": "http://www.w3.org/ns/csvw",
        "tableSchema": {"aboutUrl": "{x}", "columns": [{"name": "x", "propertyUrl": "http://e/x"}]}}"#;
    let m = csvw::parse(meta, None).unwrap();
    let o = Options::new(Mapping::Csvw(Arc::new(m)), "upload");
    let e = run("x\n1\n", &o).unwrap_err();
    assert!(
        e.to_string().contains("relative and the table has no URL"),
        "{e}"
    );
}

/// The serialized forms and the output limit.
#[test]
fn writing() {
    let o = default_opts(Some("id"), "http://example.org/p/");
    let mut out = Vec::new();
    let g = NamedNode::new_unchecked("urn:g");
    let s = write(
        Cursor::new("id,name\n7,Ann\n"),
        &o,
        &mut out,
        RdfFormat::NQuads,
        Some(&g),
    )
    .unwrap();
    assert_eq!((s.rows, s.triples), (1, 2));
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("<http://example.org/p/7> <http://example.org/p/name> \"Ann\" <urn:g> ."),
        "{text}"
    );
    let mut o = csvw(META, "people.csv");
    let mut out = Vec::new();
    write(
        Cursor::new("ID,Name,Born,Tags,Employer\n7,Ann,03/04/1990,,\n"),
        &o,
        &mut out,
        RdfFormat::Turtle,
        None,
    )
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("@prefix schema: <http://schema.org/>"),
        "{text}"
    );
    assert!(text.contains("schema:name \"Ann\"@en"), "{text}");
    o.limits.max_output_bytes = Some(100);
    let e = write(
        Cursor::new("ID,Name,Born,Tags,Employer\n7,Ann,03/04/1990,,\n8,Bob,03/04/1990,,\n"),
        &o,
        std::io::sink(),
        RdfFormat::NTriples,
        None,
    )
    .unwrap_err();
    assert!(
        matches!(e, Error::BudgetExceeded(b) if b.kind == BudgetKind::DecompressedBytes),
        "{e}"
    );
}

/// A generated table that is never held in memory.
struct Generated {
    rows: u64,
    next: u64,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for Generated {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
            if self.next == 0 {
                self.buf.extend_from_slice(b"id,name,score\n");
            }
            while self.buf.len() < 64 << 10 && self.next < self.rows {
                self.next += 1;
                let n = self.next;
                self.buf.extend_from_slice(
                    format!("{n},\"name {n}, the {}\",{}.5\n", n % 7, n % 100).as_bytes(),
                );
            }
            if self.buf.is_empty() {
                return Ok(0);
            }
        }
        let k = out.len().min(self.buf.len() - self.pos);
        out[..k].copy_from_slice(&self.buf[self.pos..self.pos + k]);
        self.pos += k;
        Ok(k)
    }
}

/// T8, scaled down: the conversion streams.
#[test]
fn large_tables_stream() {
    let rows = 200_000;
    let o = default_opts(Some("id"), "http://example.org/p/");
    let mut n = 0u64;
    let s = convert(
        Generated {
            rows,
            next: 0,
            buf: Vec::new(),
            pos: 0,
        },
        &o,
        &mut |_| {
            n += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!((s.rows, s.triples, n), (rows, 3 * rows, 3 * rows));
}

/// The loader path: a temporary N-Triples file loaded in one commit; a failing table
/// leaves the store as it was.
#[test]
fn loads_into_a_store() {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let o = default_opts(Some("id"), "http://example.org/p/");
    let (path, stats) = to_ntriples_file(Cursor::new("id,name\n7,Ann\n8,Bob\n"), &o, None).unwrap();
    assert_eq!(stats.triples, 4);
    let g = NamedNode::new_unchecked("urn:g");
    let src = source(&path, Some(g), "people.csv");
    let n = store.load(&[src]).unwrap();
    assert_eq!(n, 4);
    let r = sparkles_core::sparql::query(
        store.snapshot(),
        "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:g> { ?s ?p ?o } }",
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        r.rows().unwrap().row(0).unwrap().values()[0]
            .as_ref()
            .unwrap()
            .to_string(),
        format!("\"4\"^^<{XSD}integer>")
    );
    // the same table again adds nothing
    let (path, _) = to_ntriples_file(Cursor::new("id,name\n7,Ann\n8,Bob\n"), &o, None).unwrap();
    assert_eq!(
        store
            .load(&[source(&path, Some(NamedNode::new_unchecked("urn:g")), "x")])
            .unwrap(),
        0
    );
    let e = to_ntriples_file(Cursor::new("id,name\n9,Cy\n9\n"), &o, None).unwrap_err();
    assert!(e.to_string().contains("row 3"), "{e}");
    assert_eq!(store.snapshot().len(), 4);
}

/// Compressed tables are decompressed as a stream, within the decompressed-size limit.
#[test]
fn compressed_tables() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.csv.gz");
    let mut w = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut csv = String::from("id,name\n");
    for i in 0..1000 {
        csv.push_str(&format!("{i},name {i}\n"));
    }
    std::io::Write::write_all(&mut w, csv.as_bytes()).unwrap();
    std::fs::write(&p, w.finish().unwrap()).unwrap();
    assert_eq!(tabular_kind(&p), Some(TabularKind::Csv));
    let o = default_opts(Some("id"), "http://e/");
    let s = convert(open(&p, None).unwrap(), &o, &mut |_| Ok(())).unwrap();
    assert_eq!(s.triples, 2000);
    let e = convert(open(&p, Some(1000)).unwrap(), &o, &mut |_| Ok(())).unwrap_err();
    assert!(
        matches!(e, Error::BudgetExceeded(b) if b.kind == BudgetKind::DecompressedBytes),
        "{e}"
    );
    // the limit is on decompression: a plain file is read whole
    let plain = dir.path().join("t.csv");
    std::fs::write(&plain, &csv).unwrap();
    assert!(convert(open(&plain, Some(1000)).unwrap(), &o, &mut |_| Ok(())).is_ok());
}

const LOOKUP_META: &str = r#"{
  "@context": "http://www.w3.org/ns/csvw",
  "tableSchema": {
    "aboutUrl": "http://e/p/{id}",
    "columns": [
      { "name": "id", "required": true, "suppressOutput": true },
      { "name": "team", "propertyUrl": "http://e/memberOf", "valueUrl": "http://e/t/{team}",
        "urn:x-sparkles:lookup": [
          { "rdf:value": ["Payments", "payments"], "@id": "http://e/existing/payments" },
          { "rdf:value": "Core", "@id": "http://e/existing/core" } ] }
    ]
  }
}"#;

/// C05 §3.6: a column's lookup gives the IRI of the values it lists, the `valueUrl`
/// expands for the others, and the converter tallies the values it sees.
#[test]
fn lookups_replace_minted_iris() {
    let mut o = csvw(LOOKUP_META, "t.csv");
    o.tally = vec!["team".into(), "nope".into()];
    let mut out = Vec::new();
    let csv = "id,team\n1,payments\n2, Core \n3,Growth\n4,payments\n5,\n";
    let s = convert(Cursor::new(csv.as_bytes().to_vec()), &o, &mut |t| {
        out.push(t.to_string());
        Ok(())
    })
    .unwrap();
    out.sort();
    assert_eq!(
        out,
        [
            "<http://e/p/1> <http://e/memberOf> <http://e/existing/payments>",
            "<http://e/p/2> <http://e/memberOf> <http://e/existing/core>",
            "<http://e/p/3> <http://e/memberOf> <http://e/t/Growth>",
            "<http://e/p/4> <http://e/memberOf> <http://e/existing/payments>",
        ]
    );
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    // the values are the cells after trimming, counted for the columns asked for
    assert_eq!(s.tallies[0].values.get("Core"), Some(&1));
    assert_eq!(s.tallies[0].values.get("payments"), Some(&2));
    assert_eq!(s.tallies[0].values.len(), 3);
    assert!(s.tallies[1].values.is_empty());
}

/// A lookup needs a `valueUrl` and a plain column, names one IRI for a value, and holds
/// absolute IRIs. A Sparkles key this version does not read warns.
#[test]
fn bad_lookups_and_unknown_extensions() {
    let col = |c: &str| {
        format!(r#"{{"@context":"http://www.w3.org/ns/csvw","tableSchema":{{"columns":[{c}]}}}}"#)
    };
    let bad = |c: &str| csvw::parse(&col(c), None).map(|_| ()).unwrap_err();
    let e = bad(
        r#"{"name":"a","virtual":true,"valueUrl":"http://e/x","propertyUrl":"http://e/p","urn:x-sparkles:lookup":[]}"#,
    );
    assert!(e.contains("cannot have a lookup"), "{e}");
    let e = bad(
        r#"{"name":"a","urn:x-sparkles:lookup":[{"rdf:value":"x","@id":"http://e/1"},{"rdf:value":"x","@id":"http://e/2"}]}"#,
    );
    assert!(e.contains("names two IRIs"), "{e}");
    let e = bad(r#"{"name":"a","urn:x-sparkles:lookup":[{"rdf:value":"x","@id":"not an iri"}]}"#);
    assert!(e.contains("not an absolute IRI"), "{e}");
    // no valueUrl, or a separator: refused when the table is built
    for c in [
        r#"{"name":"a","urn:x-sparkles:lookup":[{"rdf:value":"x","@id":"http://e/1"}]}"#,
        r#"{"name":"a","valueUrl":"http://e/{a}","separator":";","urn:x-sparkles:lookup":[{"rdf:value":"x","@id":"http://e/1"}]}"#,
    ] {
        let m = csvw::parse(&col(c), Some("file:///d/m.json")).unwrap();
        let o = Options::new(Mapping::Csvw(Arc::new(m)), "t.csv");
        let e = run("a\nx\n", &o).unwrap_err().to_string();
        assert!(e.contains("lookup"), "{e}");
    }
    let m = csvw::parse(
        &col(r#"{"name":"a","urn:x-sparkles:lokup":[]}"#),
        Some("file:///d/m.json"),
    )
    .unwrap();
    assert!(
        m.warnings
            .iter()
            .any(|w| w.contains("urn:x-sparkles:lokup")),
        "{:?}",
        m.warnings
    );
}

/// F19 A7: C05's T3 file in standard mode.
#[test]
fn standard_mode_describes_the_group_table_and_rows() {
    let mut o = csvw(
        &META.replace(
            "\"url\": \"people.csv\",",
            "\"url\": \"people.csv\", \"dc:title\": \"People\", \"notes\": [\"checked\"],",
        ),
        "people.csv",
    );
    o.standard = true;
    let got = run("ID,Name,Born,Tags,Employer\n7,Ann,03/04/1990,a;b,n/a\n", &o).unwrap();
    let cw = "http://www.w3.org/ns/csvw#";
    let rdf_type = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>";
    for want in [
        format!("_:tg {rdf_type} <{cw}TableGroup>"),
        format!("_:tg <{cw}table> _:t0"),
        format!("_:t0 {rdf_type} <{cw}Table>"),
        format!("_:t0 <{cw}url> <file:///data/people.csv>"),
        "_:t0 <http://purl.org/dc/terms/title> \"People\"".to_string(),
        format!("_:t0 <{cw}note> \"checked\""),
        format!("_:t0 <{cw}row> _:t0row2"),
        format!("_:t0row2 {rdf_type} <{cw}Row>"),
        format!("_:t0row2 <{cw}rownum> \"1\"^^<{XSD}integer>"),
        format!("_:t0row2 <{cw}url> <file:///data/people.csv#row=2>"),
        format!("_:t0row2 <{cw}describes> <http://example.org/person/7>"),
    ] {
        assert!(got.contains(&want), "missing {want}\n{got:#?}");
    }
    // the minimal-mode triples are still there, once each
    assert_eq!(
        got.iter()
            .filter(|t| t.contains("<http://schema.org/keywords>"))
            .count(),
        2
    );
    // a common property that is a node object converts to a blank node, and one that
    // names a type no one can resolve fails
    let mut o = csvw(
        &META.replace(
            "\"url\": \"people.csv\",",
            "\"url\": \"people.csv\", \"dc:creator\": {\"@type\": \"x\", \"name\": \"y\"},",
        ),
        "people.csv",
    );
    o.standard = true;
    let e = run("ID,Name,Born,Tags,Employer\n7,Ann,03/04/1990,a;b,n/a\n", &o).unwrap_err();
    assert!(e.to_string().contains("not a term"), "{e}");
    // templates have no standard mode
    let mut t = template("CONSTRUCT { ?s ?p ?o } WHERE {}", None);
    t.standard = true;
    assert!(run("a\n1\n", &t).is_err());
}

const GROUP: &str = r#"{
  "@context": "http://www.w3.org/ns/csvw",
  "tables": [
    { "url": "customer.csv",
      "tableSchema": { "aboutUrl": "http://ex.org/customer/{id}", "primaryKey": "id",
        "columns": [{ "name": "id", "datatype": "integer" }, { "name": "name" }] } },
    { "url": "orders.csv",
      "tableSchema": { "aboutUrl": "http://ex.org/order/{id}", "primaryKey": "id",
        "foreignKeys": [{ "columnReference": "customer",
                          "reference": { "resource": "customer.csv", "columnReference": "id" } }],
        "columns": [{ "name": "id" }, { "name": "customer", "datatype": "integer" }] } }
  ]
}"#;

/// F19 A8: primary and foreign keys.
#[test]
fn primary_and_foreign_keys_are_checked() {
    let meta = Arc::new(csvw::parse(GROUP, Some("file:///data/meta.json")).unwrap());
    assert_eq!(key_order(&meta, &[1, 0]).unwrap(), vec![0, 1]);
    assert!(
        key_order(&meta, &[1])
            .unwrap_err()
            .to_string()
            .contains("not part of this load")
    );
    let opts = |table: usize, reg: &Arc<KeyRegistry>| {
        let mut o = Options::new(
            Mapping::Csvw(meta.clone()),
            if table == 0 {
                "customer.csv"
            } else {
                "orders.csv"
            },
        );
        o.table = Some(table);
        o.keys = Some(reg.clone());
        o
    };
    // a duplicate primary key names both rows
    let reg = Arc::new(KeyRegistry::new(None));
    let e = run("id,name\n7,Ann\n7,Bob\n", &opts(0, &reg))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("rows 2 and 3 have the same primary key (id = \"7\")"),
        "{e}"
    );
    let e = run("id,name\n,Ann\n", &opts(0, &reg))
        .unwrap_err()
        .to_string();
    assert!(e.contains("a primary key cell is empty"), "{e}");
    // a foreign key with no referenced value names its row, column and value
    let reg = Arc::new(KeyRegistry::new(None));
    run("id,name\n1,Ann\n2,Bob\n", &opts(0, &reg)).unwrap();
    run("id,customer\n10,1\n11,\n12,2\n", &opts(1, &reg)).unwrap();
    let e = run("id,customer\n10,1\n13,3\n", &opts(1, &reg))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("orders.csv: row 3, column 2 (customer): the value \"3\" is not among the values of column id of table customer.csv"),
        "{e}"
    );
    // the referenced table must come first
    let reg = Arc::new(KeyRegistry::new(None));
    let e = run("id,customer\n10,1\n", &opts(1, &reg))
        .unwrap_err()
        .to_string();
    assert!(e.contains("must be converted first"), "{e}");
    // the key values are charged to the budget
    let reg = Arc::new(KeyRegistry::new(Some(100)));
    let e = run("id,name\n1,Ann\n2,Bob\n3,Cy\n", &opts(0, &reg))
        .unwrap_err()
        .to_string();
    assert!(e.contains("memory budget"), "{e}");
    // a cycle fails
    let cyc = GROUP.replacen(
        "\"primaryKey\": \"id\",\n        \"columns\"",
        "\"primaryKey\": \"id\", \"foreignKeys\": [{ \"columnReference\": \"id\", \"reference\": { \"resource\": \"orders.csv\", \"columnReference\": \"customer\" } }],\n        \"columns\"",
        1,
    );
    let m = csvw::parse(&cyc, None).unwrap();
    assert!(
        key_order(&m, &[0, 1])
            .unwrap_err()
            .to_string()
            .contains("cycle")
    );
}

/// F19 A9 and §7.1: Tarql's functions, `apf:strSplit`, and several CONSTRUCT queries.
#[test]
fn tarql_functions_and_str_split_work_in_templates() {
    let q = r#"PREFIX ex: <http://ex.org/>
PREFIX tarql: <http://tarql.github.io/tarql#>
PREFIX apf: <http://jena.apache.org/ARQ/property#>
CONSTRUCT { ?c ex:code ?code . ?c ex:named ?n }
WHERE { BIND(IRI(CONCAT(tarql:expandPrefix("ex"), ?code)) AS ?c)
        BIND(tarql:expandPrefixedName(?qname) AS ?n) }
CONSTRUCT { ?c ex:tag ?t }
WHERE { BIND(IRI(CONCAT(tarql:expandPrefix("ex"), ?code)) AS ?c) ?t apf:strSplit (?tags ";") }"#;
    let t = Template::parse(q, None).unwrap();
    assert_eq!(t.len(), 2);
    let got = run("code,qname,tags\nNO,ex:Norway,a;b\n", &template(q, None)).unwrap();
    assert_eq!(
        got,
        [
            "<http://ex.org/NO> <http://ex.org/code> \"NO\"",
            "<http://ex.org/NO> <http://ex.org/named> <http://ex.org/Norway>",
            "<http://ex.org/NO> <http://ex.org/tag> \"a\"",
            "<http://ex.org/NO> <http://ex.org/tag> \"b\"",
        ]
    );
}

/// F19 A9 and §7.2: a template that reads the target dataset.
#[test]
fn templates_read_the_target_dataset_with_a_lookup() {
    use sparkles_core::store::{Store, StoreOptions};
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[sparkles_core::io::Source::from_bytes(
            b"<http://ex.org/country/no> <http://ex.org/isoCode> \"NO\" .\n".to_vec(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let q = "PREFIX ex: <http://ex.org/>
        CONSTRUCT { ?p ex:country ?country } WHERE {
          BIND(IRI(CONCAT(\"http://ex.org/p/\", ?id)) AS ?p)
          ?country ex:isoCode ?code }";
    let mut o = template(q, None);
    // without a lookup the template sees an empty dataset
    assert!(run("id,code\n7,NO\n", &o).unwrap().is_empty());
    let head = store.head_commit().seq;
    o.lookup = Some(template::Lookup {
        snapshot: store.snapshot(),
        prefixes: vec![("x".into(), "http://ex.org/x/".into())],
        commit: head,
        graphs: None,
    });
    let got = run("id,code\n7,NO\n8,SE\n", &o).unwrap();
    assert_eq!(
        got,
        ["<http://ex.org/p/7> <http://ex.org/country> <http://ex.org/country/no>"]
    );
    let mut stats = Stats::default();
    convert(
        Cursor::new(b"id,code\n7,NO\n".to_vec()),
        &o,
        &mut |_| Ok(()),
    )
    .map(|s| stats = s)
    .unwrap();
    assert_eq!(stats.lookup_commit, Some(head));
    // the dataset's declared prefixes reach tarql:expandPrefix
    let q = "PREFIX tarql: <http://tarql.github.io/tarql#>
        CONSTRUCT { ?s <http://ex.org/p> 1 } WHERE { BIND(IRI(CONCAT(tarql:expandPrefix(\"x\"), ?id)) AS ?s) }";
    let mut o2 = template(q, None);
    o2.lookup = o.lookup.clone();
    assert_eq!(
        run("id\n7\n", &o2).unwrap(),
        ["<http://ex.org/x/7> <http://ex.org/p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer>"]
    );
}

/// Review round 1: a referenced value that repeats is charged once.
#[test]
fn repeated_referenced_values_are_charged_once() {
    // orders reference customer.name, which repeats and is not the primary key
    let g = GROUP
        .replace(
            "\"primaryKey\": \"id\",\n        \"columns\": [{ \"name\": \"id\", \"datatype\": \"integer\" }, { \"name\": \"name\" }]",
            "\"columns\": [{ \"name\": \"id\", \"datatype\": \"integer\" }, { \"name\": \"name\" }]",
        )
        .replace(
            "\"columnReference\": \"customer\",\n                          \"reference\": { \"resource\": \"customer.csv\", \"columnReference\": \"id\" }",
            "\"columnReference\": \"customer\",\n                          \"reference\": { \"resource\": \"customer.csv\", \"columnReference\": \"name\" }",
        )
        .replace("{ \"name\": \"customer\", \"datatype\": \"integer\" }", "{ \"name\": \"customer\" }");
    assert!(g.contains("\"columnReference\": \"name\""), "{g}");
    let meta = Arc::new(csvw::parse(&g, Some("file:///data/meta.json")).unwrap());
    let mut o = Options::new(Mapping::Csvw(meta), "customer.csv");
    o.table = Some(0);
    let reg = Arc::new(KeyRegistry::new(Some(200)));
    o.keys = Some(reg);
    run("id,name\n1,Ann\n2,Ann\n3,Ann\n4,Ann\n5,Ann\n", &o).unwrap();
}

/// Review round 1: every CONSTRUCT query after the first gets the shared prologue.
#[test]
fn three_constructs_share_the_prologue() {
    let q = "PREFIX ex: <http://ex.org/>
CONSTRUCT { ?s ex:a ?v } WHERE { BIND(IRI(CONCAT(\"http://ex.org/\", ?v)) AS ?s) }
CONSTRUCT { ?s ex:b ?v } WHERE { BIND(IRI(CONCAT(\"http://ex.org/\", ?v)) AS ?s) }
CONSTRUCT { ?s ex:c ?v } WHERE { BIND(IRI(CONCAT(\"http://ex.org/\", ?v)) AS ?s) }";
    let t = Template::parse(q, None).unwrap();
    assert_eq!(t.len(), 3);
    assert_eq!(run("v\nx\n", &template(q, None)).unwrap().len(), 3);
}

/// The triples and the warnings of a conversion.
fn run_stats(csv: &str, opts: &Options) -> Result<(Vec<String>, Vec<String>)> {
    let mut out = Vec::new();
    let stats = convert(Cursor::new(csv.as_bytes().to_vec()), opts, &mut |t| {
        out.push(t.to_string());
        Ok(())
    })?;
    out.sort();
    Ok((out, stats.warnings))
}

/// Options that read the metadata and the cells by CSVW's processing rules.
fn lenient(meta: &str, name: &str) -> Options {
    let m = csvw::parse_with(meta, Some("http://e.org/meta.json"), true).unwrap();
    let mut o = Options::new(Mapping::Csvw(Arc::new(m)), name);
    o.lenient = true;
    o
}

const LENIENT_META: &str = r#"{
  "@context": "http://www.w3.org/ns/csvw",
  "url": "t.csv",
  "tableSchema": { "columns": [
    { "name": "n", "titles": "n", "datatype": "integer", "separator": 3 },
    { "name": "m", "titles": "m", "datatype": {"base": "integer", "minimum": 5} },
    { "name": "r", "titles": "r", "required": true }
  ] }
}"#;

#[test]
fn lenient_reading_warns_where_strict_reading_fails() {
    // strict: the invalid separator fails the metadata
    assert!(csvw::parse(LENIENT_META, Some("http://e.org/meta.json")).is_err());
    let o = lenient(LENIENT_META, "t.csv");
    let (got, warnings) = run_stats("n,m,r\n1,2,\nx,9,z\n", &o).unwrap();
    let text = got.join("\n");
    assert!(text.contains("<http://e.org/t.csv#m> \"2\""), "{text}");
    assert!(!text.contains("<http://e.org/t.csv#m> \"2\"^^"), "{text}");
    assert!(text.contains("<http://e.org/t.csv#n> \"x\""), "{text}");
    assert!(
        text.contains("<http://e.org/t.csv#m> \"9\"^^<http://www.w3.org/2001/XMLSchema#integer>"),
        "{text}"
    );
    assert_eq!(text.matches("#r>").count(), 1, "{text}");
    for w in [
        "separator",
        "below the minimum",
        "is required",
        "not a valid integer",
    ] {
        assert!(warnings.iter().any(|x| x.contains(w)), "{w}: {warnings:?}");
    }
    // without the option the same cells fail the conversion
    let mut strict = csvw(
        &LENIENT_META.replace("\"separator\": 3", "\"separator\": \";\""),
        "t.csv",
    );
    strict.base = Some("http://e.org/".into());
    let e = run("n,m,r\n1,2,\n", &strict).unwrap_err();
    assert!(e.to_string().contains("below the minimum"), "{e}");
}

#[test]
fn lenient_warnings_per_column_are_capped() {
    let o = lenient(
        r#"{"@context": "http://www.w3.org/ns/csvw", "url": "t.csv",
            "tableSchema": {"columns": [{"name": "n", "titles": "n", "datatype": "integer"}]}}"#,
        "t.csv",
    );
    let mut csv = String::from("n\n");
    for _ in 0..50 {
        csv.push_str("x\n");
    }
    let (_, warnings) = run_stats(&csv, &o).unwrap();
    assert_eq!(warnings.len(), 11, "{warnings:?}");
    assert!(warnings[10].contains("further problems"), "{warnings:?}");
}

#[test]
fn descriptions_that_cannot_be_repaired_fail_in_both_modes() {
    let table = |extra: &str| {
        format!(r#"{{"@context": "http://www.w3.org/ns/csvw", "url": "t.csv", {extra}}}"#)
    };
    let col = |dt: &str| {
        table(&format!(
            r#""tableSchema": {{"columns": [{{"name": "c", "titles": "c", "datatype": {dt}}}]}}"#
        ))
    };
    for bad in [
        table(r#""@id": "_:b""#),
        table(r#""@type": "TableGroup""#),
        table(r#""tableSchema": {"@id": "_:b", "columns": []}"#),
        table(r#""tableSchema": {"@type": "Table", "columns": []}"#),
        table(r#""dialect": {"@type": "Template"}"#),
        table(r#""tableSchema": {"columns": [{"name": "c", "@id": "_:b"}]}"#),
        col(r#"{"base": "date", "length": 5}"#),
        col(r#"{"base": "string", "length": 3, "minLength": 4}"#),
        col(r#"{"base": "string", "minLength": 4, "maxLength": 3}"#),
        col(r#"{"base": "string", "minimum": 1}"#),
        col(r#"{"base": "integer", "minimum": 1, "minExclusive": 1}"#),
        col(r#"{"base": "integer", "minInclusive": 5, "maxInclusive": 4}"#),
        col(r#"{"base": "integer", "minInclusive": 5, "maxExclusive": 5}"#),
        col(r#"{"base": "string", "@id": "http://www.w3.org/2001/XMLSchema#string"}"#),
        table(
            r#""tableSchema": {"columns": [{"name": "c"}], "foreignKeys": [{"dc:note": "x", "columnReference": "c", "reference": {"resource": "u.csv", "columnReference": "c"}}]}"#,
        ),
    ] {
        for lenient in [false, true] {
            assert!(
                csvw::parse_with(&bad, Some("http://e.org/m.json"), lenient).is_err(),
                "lenient {lenient}: {bad}"
            );
        }
    }
}

#[test]
fn keys_name_columns_by_name_when_lenient_and_by_title_otherwise() {
    let meta = |key: &str| {
        format!(
            r#"{{"@context": "http://www.w3.org/ns/csvw", "url": "t.csv",
            "tableSchema": {{"columns": [{{"titles": "id"}}, {{"name": "up", "titles": "up"}}], {key}}}}}"#
        )
    };
    let pk = meta(r#""primaryKey": "id""#);
    // CSVW's rules take a key column from the name property: the key is dropped
    let m = csvw::parse_with(&pk, Some("http://e.org/m.json"), true).unwrap();
    assert!(m.tables[0].primary_key.is_empty());
    assert!(
        m.warnings
            .iter()
            .any(|w| w.contains("no column of the table"))
    );
    // the strict reading takes the name a column has from its title
    let m = csvw::parse(&pk, Some("http://e.org/m.json")).unwrap();
    assert_eq!(m.tables[0].primary_key, vec!["id".to_string()]);
    let o = Options::new(Mapping::Csvw(Arc::new(m)), "t.csv");
    let mut o = o;
    o.keys = Some(Arc::new(KeyRegistry::new(None)));
    let e = run("id,up\n1,\n1,\n", &o).unwrap_err();
    assert!(e.to_string().contains("same primary key"), "{e}");
    // a foreign key to a column that is not there fails when lenient, where the strict
    // reading fails when the table is converted
    let fk = meta(
        r#""foreignKeys": [{"columnReference": "other", "reference": {"resource": "u.csv", "columnReference": "c"}}]"#,
    );
    assert!(csvw::parse_with(&fk, Some("http://e.org/m.json"), true).is_err());
}

#[test]
fn invalid_directions_and_languages_are_reported() {
    let m = csvw::parse(
        r#"{"@context": "http://www.w3.org/ns/csvw", "tableDirection": "up", "textDirection": "sideways",
            "tables": [{"url": "t.csv", "dialect": {"lineTerminators": 3},
              "tableSchema": {"columns": [{"name": "a", "titles": {"a-bad-tag": "A", "en": "A"}}]}}]}"#,
        Some("http://e.org/m.json"),
    )
    .unwrap();
    for w in [
        "tableDirection",
        "textDirection",
        "lineTerminators",
        "a-bad-tag",
    ] {
        assert!(
            m.warnings.iter().any(|x| x.contains(w)),
            "{w}: {:?}",
            m.warnings
        );
    }
    // a header whose language differs from the title's is reported, and undetermined
    // languages match
    let meta = |lang: &str| {
        format!(
            r#"{{"@context": "http://www.w3.org/ns/csvw", "url": "http://e.org/t.csv", "lang": "{lang}",
                "tableSchema": {{"columns": [{{"name": "a", "titles": {{"en-GB": "A"}}}}]}}}}"#
        )
    };
    for (lang, warns) in [
        ("de", true),
        ("en", false),
        ("und", false),
        ("UND", false),
        ("en-gb", false),
        ("en-GB", false),
    ] {
        let (_, w) = run_stats("A\nx\n", &lenient(&meta(lang), "t.csv")).unwrap();
        assert_eq!(
            w.iter().any(|x| x.contains("matches none")),
            warns,
            "{lang}: {w:?}"
        );
    }
}

#[test]
fn lenient_metadata_takes_the_default_of_an_invalid_property() {
    let m = csvw::parse_with(
        r#"{"@context": "http://www.w3.org/ns/csvw", "url": "t.csv", "suppressOutput": 1,
            "dialect": 7, "aboutUrl": true,
            "tableSchema": {"columns": [{"name": "a b", "titles": ["x", 1]}], "primaryKey": "zz"}}"#,
        Some("http://e.org/m.json"),
        true,
    )
    .unwrap();
    let t = &m.tables[0];
    assert!(!t.suppress);
    // a name that is not a variable is dropped, a bad title is skipped, an unknown
    // primary key column drops the key
    assert_eq!(t.columns[0].name, None);
    assert_eq!(t.columns[0].titles, vec!["x".to_string()]);
    assert!(t.primary_key.is_empty());
    // an aboutUrl that is not a string is the empty template
    assert_eq!(t.props.about_url.as_ref().map(|u| u.as_str()), Some(""));
    assert!(m.warnings.len() >= 5, "{:?}", m.warnings);
}

#[test]
fn common_properties_are_converted_like_json_ld() {
    let meta = r#"{
      "@context": ["http://www.w3.org/ns/csvw", {"@language": "en"}],
      "url": "t.csv",
      "dc:title": "Tree",
      "dc:publisher": {"schema:name": "Town", "schema:url": {"@id": "http://e.org/"}},
      "dc:relation": {"@type": "Table"},
      "dc:modified": {"@value": "2010-12-31", "@type": "xsd:date"},
      "tableSchema": {"columns": [{"name": "a", "titles": "a"}], "rowTitles": "a"}
    }"#;
    let mut o = lenient(meta, "t.csv");
    o.standard = true;
    let (got, _) = run_stats("a\nx\n", &o).unwrap();
    let text = got.join("\n");
    assert!(
        text.contains("<http://purl.org/dc/terms/title> \"Tree\"@en"),
        "{text}"
    );
    assert!(
        text.contains("<http://schema.org/name> \"Town\"@en"),
        "{text}"
    );
    assert!(
        text.contains("<http://schema.org/url> <http://e.org/>"),
        "{text}"
    );
    assert!(
        text.contains(
            "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/ns/csvw#Table>"
        ),
        "{text}"
    );
    assert!(
        text.contains("\"2010-12-31\"^^<http://www.w3.org/2001/XMLSchema#date>"),
        "{text}"
    );
    // row titles
    assert!(
        text.contains("<http://www.w3.org/ns/csvw#title> \"x\""),
        "{text}"
    );
    for bad in [
        r#"{"@list": [1]}"#,
        r#"{"@context": "http://schema.org/"}"#,
        r#"{"@language": "en", "schema:name": "x"}"#,
        r#"{"@value": "x", "@language": "en", "@type": "xsd:string"}"#,
        r#"{"@id": "_:b"}"#,
        r#"{"@type": "not a link"}"#,
    ] {
        let mut o = lenient(
            &meta.replace(
                r#""dc:relation": {"@type": "Table"}"#,
                &format!("\"dc:relation\": {bad}"),
            ),
            "t.csv",
        );
        o.standard = true;
        assert!(run_stats("a\nx\n", &o).is_err(), "{bad}");
    }
}

#[test]
fn a_declared_schema_without_columns_names_columns_by_position_when_lenient() {
    let meta = r#"{"@context": "http://www.w3.org/ns/csvw", "url": "http://e.org/t.csv", "tableSchema": {}}"#;
    let (got, _) = run_stats("a,b\n1,2\n", &lenient(meta, "t.csv")).unwrap();
    assert!(got.iter().any(|t| t.contains("t.csv#_col.1>")), "{got:?}");
    // the strict reading names them by the header
    let (got, _) = run_stats("a,b\n1,2\n", &csvw(meta, "t.csv")).unwrap();
    assert!(got.iter().any(|t| t.contains("t.csv#a>")), "{got:?}");
    // columns the header has beyond the metadata are named by position, with a warning
    let meta = r#"{"@context": "http://www.w3.org/ns/csvw", "url": "http://e.org/t.csv",
        "tableSchema": {"columns": [{"name": "x", "titles": "a"}]}}"#;
    let (got, warnings) = run_stats("a,b\n1,2\n", &lenient(meta, "t.csv")).unwrap();
    assert!(got.iter().any(|t| t.contains("t.csv#_col.2>")), "{got:?}");
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("the header has 2 columns")),
        "{warnings:?}"
    );
    assert!(run("a,b\n1,2\n", &csvw(meta, "t.csv")).is_err());
}

#[test]
fn key_violations_are_warnings_when_lenient_and_a_table_can_reference_itself() {
    let meta = r#"{"@context": "http://www.w3.org/ns/csvw", "url": "http://e.org/t.csv",
        "tableSchema": {"columns": [{"name": "id", "titles": "id"}, {"name": "up", "titles": "up"}],
          "primaryKey": "id",
          "foreignKeys": [{"columnReference": "up", "reference": {"resource": "t.csv", "columnReference": "id"}}]}}"#;
    let with = |lenient: bool| {
        let m = csvw::parse_with(meta, Some("http://e.org/m.json"), lenient).unwrap();
        let mut o = Options::new(Mapping::Csvw(Arc::new(m)), "t.csv");
        o.lenient = lenient;
        o.keys = Some(Arc::new(KeyRegistry::new(None)));
        o
    };
    // a reference to a row that comes later is fine, and one to no row at all is not
    assert!(run("id,up\n1,2\n2,\n", &with(false)).is_ok());
    let e = run("id,up\n1,2\n2,9\n", &with(false)).unwrap_err();
    assert!(e.to_string().contains("\"9\" is not among"), "{e}");
    let (got, warnings) = run_stats("id,up\n1,2\n2,9\n1,\n", &with(true)).unwrap();
    assert_eq!(got.len(), 5, "{got:?}");
    assert!(
        warnings.iter().any(|w| w.contains("same primary key")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("\"9\" is not among")),
        "{warnings:?}"
    );
}

#[test]
fn lenient_key_checks_collect_every_row_and_keep_the_memory_budget() {
    let meta = r#"{"@context": "http://www.w3.org/ns/csvw", "url": "http://e.org/t.csv",
        "tableSchema": {"columns": [{"name": "id", "titles": "id"}, {"name": "code", "titles": "code"}, {"name": "up", "titles": "up"}],
          "primaryKey": "id",
          "foreignKeys": [{"columnReference": "up", "reference": {"resource": "t.csv", "columnReference": "code"}}]}}"#;
    let with = |budget: Option<u64>| {
        let m = csvw::parse_with(meta, Some("http://e.org/m.json"), true).unwrap();
        let mut o = Options::new(Mapping::Csvw(Arc::new(m)), "t.csv");
        o.lenient = true;
        o.keys = Some(Arc::new(KeyRegistry::new(budget)));
        o
    };
    // a duplicate row still gives its referenceable value, and only the duplicate is
    // reported
    let (got, warnings) = run_stats("id,code,up\n1,a,\n1,b,\n2,c,b\n", &with(None)).unwrap();
    assert_eq!(got.len(), 7, "{got:?}");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("same primary key"), "{warnings:?}");
    // a budget is a resource limit and stops the conversion in lenient mode too
    let e = run_stats("id,code,up\n1,a,\n2,b,a\n", &with(Some(8))).unwrap_err();
    assert!(e.to_string().contains("memory budget"), "{e}");
}

#[test]
fn self_references_list_a_bounded_number_of_violations() {
    let meta = r#"{"@context": "http://www.w3.org/ns/csvw", "url": "http://e.org/t.csv",
        "tableSchema": {"columns": [{"name": "id", "titles": "id"}, {"name": "up", "titles": "up"}],
          "foreignKeys": [{"columnReference": "up", "reference": {"resource": "t.csv", "columnReference": "id"}}]}}"#;
    let m = csvw::parse_with(meta, Some("http://e.org/m.json"), true).unwrap();
    let mut o = Options::new(Mapping::Csvw(Arc::new(m)), "t.csv");
    o.lenient = true;
    o.keys = Some(Arc::new(KeyRegistry::new(None)));
    let mut csv = String::from("id,up\n");
    for i in 0..100 {
        csv.push_str(&format!("{i},x{i}\n"));
    }
    let (_, warnings) = run_stats(&csv, &o).unwrap();
    assert_eq!(warnings.len(), 11, "{warnings:?}");
    assert!(
        warnings[10].contains("further key violations"),
        "{warnings:?}"
    );
}
