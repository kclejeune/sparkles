//! Tests of the mapping engine (spec F19 §12, §13).

use super::*;
use std::collections::BTreeSet;
use std::sync::Arc;

const CUSTOMERS: &str = "id,name,country\n1,Ann,NO\n2,Bob,\n";
const ORDERS: &str = "id,customer,total,placed\n10,1,99.50,2026-01-02\n11,1,5.00,2026-02-03\n12,2,12.00,2026-02-04\n";

fn files(dir: &Path, fs: &[(&str, &str)]) -> Inputs {
    for (n, body) in fs {
        std::fs::write(dir.join(n), body).unwrap();
    }
    Inputs {
        files: Vec::new(),
        dir: Some(dir.to_path_buf()),
        connections: Vec::new(),
    }
}

fn nquads(m: &Mapping, inputs: &Inputs, opts: &RunOptions) -> Result<BTreeSet<String>> {
    let mut out = Vec::new();
    write(m, inputs, opts, &mut out, RdfFormat::NQuads)?;
    Ok(String::from_utf8(out)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect())
}

fn run_text(kind: MappingKind, text: &str, fs: &[(&str, &str)]) -> Result<BTreeSet<String>> {
    let dir = tempfile::tempdir().unwrap();
    let inputs = files(dir.path(), fs);
    let m = parse(text, kind, None)?;
    nquads(&m, &inputs, &RunOptions::default())
}

const SHOP_RML_CORE: &str = r#"
@prefix rml: <http://w3id.org/rml/> . @prefix ex: <http://ex.org/> .
<http://ex.org/map/C> a rml:TriplesMap ;
  rml:logicalSource [ rml:source [ a rml:RelativePathSource ; rml:path "customer.csv" ] ; rml:referenceFormulation rml:CSV ] ;
  rml:subjectMap [ rml:template "http://ex.org/customer/{id}" ; rml:class ex:Customer ] ;
  rml:predicateObjectMap [ rml:predicate ex:name ; rml:objectMap [ rml:reference "name" ] ] ,
                         [ rml:predicate ex:country ; rml:objectMap [ rml:template "http://ex.org/country/{country}" ] ] .
<http://ex.org/map/O> a rml:TriplesMap ;
  rml:logicalSource [ rml:source "orders.csv" ; rml:referenceFormulation rml:CSV ] ;
  rml:subjectMap [ rml:template "http://ex.org/order/{id}" ] ;
  rml:predicateObjectMap [ rml:predicate ex:total ; rml:objectMap [ rml:reference "total" ] ] ,
    [ rml:predicate ex:customer ; rml:objectMap [ rml:parentTriplesMap <http://ex.org/map/C> ;
        rml:joinCondition [ rml:child "customer" ; rml:parent "id" ] ] ] .
"#;

const SHOP_YARRRML: &str = r#"
prefixes:
  ex: "http://ex.org/"
mappings:
  C:
    sources: [customer.csv~csv]
    s: ex:customer/$(id)
    po:
      - [a, ex:Customer]
      - [ex:name, $(name)]
      - [ex:country, ex:country/$(country)~iri]
  O:
    sources:
      - access: orders.csv
        referenceFormulation: csv
    s: http://ex.org/order/$(id)
    po:
      - [ex:total, $(total)]
      - p: ex:customer
        o:
          mapping: C
          condition:
            function: equal
            parameters:
              - [str1, $(customer)]
              - [str2, $(id)]
"#;

fn shop_expected(typed: bool) -> BTreeSet<String> {
    let total = |v: &str| {
        if typed {
            format!("\"{v}\"^^<http://www.w3.org/2001/XMLSchema#decimal>")
        } else {
            format!("\"{v}\"")
        }
    };
    let (a, b, c) = if typed {
        ("99.5", "5.0", "12.0")
    } else {
        ("99.50", "5.00", "12.00")
    };
    [
        "<http://ex.org/customer/1> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Customer> .".to_string(),
        "<http://ex.org/customer/2> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://ex.org/Customer> .".to_string(),
        "<http://ex.org/customer/1> <http://ex.org/name> \"Ann\" .".to_string(),
        "<http://ex.org/customer/2> <http://ex.org/name> \"Bob\" .".to_string(),
        "<http://ex.org/customer/1> <http://ex.org/country> <http://ex.org/country/NO> .".to_string(),
        format!("<http://ex.org/order/10> <http://ex.org/total> {} .", total(a)),
        format!("<http://ex.org/order/11> <http://ex.org/total> {} .", total(b)),
        format!("<http://ex.org/order/12> <http://ex.org/total> {} .", total(c)),
        "<http://ex.org/order/10> <http://ex.org/customer> <http://ex.org/customer/1> .".to_string(),
        "<http://ex.org/order/11> <http://ex.org/customer> <http://ex.org/customer/1> .".to_string(),
        "<http://ex.org/order/12> <http://ex.org/customer> <http://ex.org/customer/2> .".to_string(),
    ]
    .into_iter()
    .collect()
}

#[test]
fn a2_rml_core_and_yarrrml_give_the_same_triples() {
    let fs = [("customer.csv", CUSTOMERS), ("orders.csv", ORDERS)];
    let core = run_text(MappingKind::Rml, SHOP_RML_CORE, &fs).unwrap();
    assert_eq!(core, shop_expected(false));
    let yaml = run_text(MappingKind::Yarrrml, SHOP_YARRRML, &fs).unwrap();
    assert_eq!(yaml, shop_expected(false));
    // a CSVW description of the orders types the totals
    let meta = r#"{"@context": "http://www.w3.org/ns/csvw", "tableSchema": {"columns": [
        {"name": "id", "datatype": "integer"}, {"name": "customer", "datatype": "integer"},
        {"name": "total", "datatype": "decimal"}, {"name": "placed", "datatype": "date"}]}}"#;
    let typed = run_text(
        MappingKind::Rml,
        SHOP_RML_CORE,
        &[
            ("customer.csv", CUSTOMERS),
            ("orders.csv", ORDERS),
            ("orders.csv-metadata.json", meta),
        ],
    )
    .unwrap();
    assert_eq!(typed, shop_expected(true));
}

#[test]
fn convert_prints_rml_core_that_reads_back_the_same() {
    let fs = [("customer.csv", CUSTOMERS), ("orders.csv", ORDERS)];
    let m = parse(SHOP_YARRRML, MappingKind::Yarrrml, None).unwrap();
    let ttl = rdf::to_turtle(&m, false).unwrap();
    assert!(ttl.contains("rml:parentTriplesMap"), "{ttl}");
    let back = run_text(MappingKind::Rml, &ttl, &fs).unwrap();
    assert_eq!(back, shop_expected(false), "{ttl}");
    // R2RML needs SQL sources
    assert!(rdf::to_turtle(&m, true).is_err());
}

/// What a mapping says, without the vocabulary and prefixes that `convert` changes.
fn model_of(m: &Mapping) -> String {
    format!("{:#?}\n{:#?}\n{:?}", m.maps, m.sources, m.base)
}

/// Print `m` as RML-Core and read it back.
fn printed(m: &Mapping) -> Mapping {
    let ttl = rdf::to_turtle(m, false).unwrap();
    parse(&ttl, MappingKind::Rml, None).unwrap_or_else(|e| panic!("{e}\n{ttl}"))
}

fn source_mapping(source: &str) -> String {
    format!(
        r#"{RML}@prefix csvw: <http://www.w3.org/ns/csvw#> .
        <http://ex.org/m> a rml:TriplesMap ; rml:logicalSource [ {source} ] ;
          rml:subjectMap [ rml:template "http://ex.org/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:p ; rml:objectMap [ rml:reference "v" ] ] ."#
    )
}

#[test]
fn convert_keeps_every_csv_dialect_property() {
    let values = [
        ("delimiter", vec!["\";\"", "\"\\t\""]),
        ("quoteChar", vec!["\"'\"", "\"\"", "\"\\\"\""]),
        ("doubleQuote", vec!["false", "true"]),
        ("header", vec!["false", "true"]),
        ("headerRowCount", vec!["0", "2"]),
        ("skipRows", vec!["0", "3"]),
        ("commentPrefix", vec!["\"#\"", "\"\""]),
        ("trim", vec!["false", "true", "\"start\"", "\"end\""]),
    ];
    let check = |dialect: &str| {
        let text = source_mapping(&format!(
            "rml:source [ a csvw:Table ; csvw:url \"a.csv\" ; csvw:null \"-\", \"n/a\" ; csvw:dialect [ {dialect} ] ] ; rml:referenceFormulation rml:CSV"
        ));
        // `validate` has its own rules for a mapping without a header
        let m = rdf::parse(&text, None).unwrap();
        assert_ne!(
            format!("{:?}", m.sources[0]),
            format!(
                "{:?}",
                rdf::parse(&source_mapping("rml:source \"a.csv\""), None)
                    .unwrap()
                    .sources[0]
            )
        );
        let ttl = rdf::to_turtle(&m, false).unwrap();
        assert_eq!(
            model_of(&rdf::parse(&ttl, None).unwrap()),
            model_of(&m),
            "{ttl}"
        );
    };
    for (name, vs) in &values {
        for v in vs {
            check(&format!("csvw:{name} {v}"));
        }
    }
    for i in 0..4 {
        let all: Vec<String> = values
            .iter()
            .map(|(name, vs)| format!("csvw:{name} {}", vs[i % vs.len()]))
            .collect();
        check(&all.join(" ; "));
    }
    // the reproduction of the defect, run
    let text = source_mapping(
        "rml:source [ a csvw:Table ; csvw:url \"a.csv\" ; csvw:dialect [ csvw:quoteChar \"'\" ; csvw:commentPrefix \"#\" ] ] ; rml:referenceFormulation rml:CSV",
    );
    let ttl = rdf::to_turtle(&parse(&text, MappingKind::Rml, None).unwrap(), false).unwrap();
    let fs = [("a.csv", "id,v\n# no row\n1,'a,b'\n")];
    let out = run_text(MappingKind::Rml, &ttl, &fs).unwrap();
    assert_eq!(out, run_text(MappingKind::Rml, &text, &fs).unwrap());
    assert_eq!(
        out,
        BTreeSet::from(["<http://ex.org/1> <http://ex.org/p> \"a,b\" .".to_string()])
    );
}

/// A dialect field that the reader has no property for is refused.
#[test]
fn convert_refuses_a_dialect_it_cannot_say() {
    use crate::tabular::csvw::DialectDesc;
    for d in [
        DialectDesc {
            skip_columns: Some(1),
            ..Default::default()
        },
        DialectDesc {
            skip_blank_rows: Some(true),
            ..Default::default()
        },
        DialectDesc {
            skip_initial_space: Some(true),
            ..Default::default()
        },
    ] {
        let mut m = parse(
            &source_mapping("rml:source \"a.csv\""),
            MappingKind::Rml,
            None,
        )
        .unwrap();
        let model::SourceKind::Csv { dialect, .. } = &mut m.sources[0].kind else {
            panic!("a CSV source")
        };
        *dialect = d;
        let e = rdf::to_turtle(&m, false).unwrap_err().to_string();
        assert!(e.contains("csvw:skip"), "{e}");
    }
}

#[test]
fn convert_keeps_the_reference_formulation_of_every_file() {
    for file in [
        "events.log",
        "e.csv",
        "e.tsv",
        "e.json",
        "e.jsonl",
        "e.ndjson.gz",
        "e.parquet",
    ] {
        for f in ["CSV", "JSONPath", "JSONLines", "Parquet"] {
            let m = parse(
                &source_mapping(&format!(
                    "rml:source \"{file}\" ; rml:referenceFormulation rml:{f}"
                )),
                MappingKind::Rml,
                None,
            )
            .unwrap();
            assert_eq!(model_of(&printed(&m)), model_of(&m), "{file} {f}");
        }
        for f in ["csv", "tsv", "jsonpath", "jsonl", "parquet"] {
            let y = format!(
                "mappings:\n  m:\n    sources:\n      - ['{file}~{f}', '$']\n    s: http://ex.org/$(id)\n    po:\n      - [http://ex.org/p, $(v)]\n"
            );
            let m = parse(&y, MappingKind::Yarrrml, None).unwrap();
            let back = printed(&m);
            let (a, b) = (&m.sources[0], &back.sources[0]);
            match (&a.kind, &b.kind) {
                // RML has one CSV formulation, so a format that the name does not say is
                // written as its dialect
                (
                    model::SourceKind::Csv { tsv: true, .. },
                    model::SourceKind::Csv {
                        tsv: false,
                        dialect,
                        ..
                    },
                ) => {
                    assert_eq!(
                        (dialect.delimiter, dialect.quote),
                        (Some(b'\t'), Some(None)),
                        "{file} {f}"
                    );
                }
                _ => assert_eq!(a, b, "{file} {f}"),
            }
        }
    }
    // the reproduction of the defect, run
    let y = "mappings:\n  m:\n    sources:\n      - ['events.log~jsonl', '$']\n    s: http://ex.org/$(id)\n    po:\n      - [http://ex.org/p, $(v)]\n";
    let ttl = rdf::to_turtle(&parse(y, MappingKind::Yarrrml, None).unwrap(), false).unwrap();
    let fs = [(
        "events.log",
        "{\"id\":1,\"v\":\"a\"}\n{\"id\":2,\"v\":\"b\"}\n",
    )];
    let out = run_text(MappingKind::Rml, &ttl, &fs).unwrap();
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(out, run_text(MappingKind::Yarrrml, y, &fs).unwrap());
    let y = y.replace("jsonl", "tsv").replace("$(id)", "$(i d)");
    let ttl = rdf::to_turtle(&parse(&y, MappingKind::Yarrrml, None).unwrap(), false).unwrap();
    let fs = [("events.log", "i d\tv\n1\t\"a\n")];
    let out = run_text(MappingKind::Rml, &ttl, &fs).unwrap();
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out, run_text(MappingKind::Yarrrml, &y, &fs).unwrap());
    // a JSON document under a JSON Lines name has no form
    let mut m = parse(
        &source_mapping("rml:source \"e.jsonl\""),
        MappingKind::Rml,
        None,
    )
    .unwrap();
    m.sources[0].kind = model::SourceKind::Json {
        file: "e.jsonl".into(),
        lines: false,
    };
    assert!(rdf::to_turtle(&m, false).is_err());
}

#[test]
fn convert_keeps_the_base_of_each_triples_map() {
    let text = |base: &str| {
        source_mapping("rml:source \"a.csv\"")
            .replace(
                "rml:subjectMap",
                &format!("rml:baseIRI {base} ; rml:subjectMap"),
            )
            .replace("http://ex.org/{id}", "s/{id}")
    };
    let fs = [("a.csv", "id,v\n1,x\n")];
    for (base, iri) in [
        ("<http://old/>", "http://old/s/1"),
        ("\"http://old/\"", "http://old/s/1"),
        ("\"http://old/a/../\"", "http://old/a/../s/1"),
    ] {
        let m = parse(&text(base), MappingKind::Rml, None).unwrap();
        assert!(m.maps[0].base.is_some());
        let back = printed(&m);
        assert_eq!(model_of(&back), model_of(&m), "{base}");
        let ttl = rdf::to_turtle(&m, false).unwrap();
        let out = run_text(MappingKind::Rml, &ttl, &fs).unwrap();
        assert!(
            out.iter().all(|t| t.starts_with(&format!("<{iri}>"))),
            "{out:?}"
        );
        assert_eq!(out.len(), 1);
    }
    // under a document base of its own, too
    let doc = format!("@base <http://new/> .\n{}", text("<http://old/>"));
    let m = parse(&doc, MappingKind::Rml, None).unwrap();
    assert_eq!(m.base.as_deref(), Some("http://new/"));
    assert_eq!(model_of(&printed(&m)), model_of(&m));
    // R2RML has no such property
    let mut m = parse(
        "@prefix rr: <http://www.w3.org/ns/r2rml#> . <http://ex.org/m> rr:logicalTable [ rr:tableName \"t\" ] ; rr:subjectMap [ rr:template \"http://ex.org/{id}\" ] .",
        MappingKind::Rml,
        None,
    )
    .unwrap();
    assert!(rdf::to_turtle(&m, true).is_ok());
    m.maps[0].base = Some("http://old/".into());
    let e = rdf::to_turtle(&m, true).unwrap_err().to_string();
    assert!(e.contains("baseIRI"), "{e}");
    assert!(
        rdf::to_turtle(&m, false)
            .unwrap()
            .contains("rml:baseIRI <http://old/>")
    );
}

#[test]
fn detects_kinds() {
    assert_eq!(detect(SHOP_RML_CORE), Some(MappingKind::Rml));
    assert_eq!(detect(SHOP_YARRRML), Some(MappingKind::Yarrrml));
    assert_eq!(
        detect(r#"{"@context": "http://www.w3.org/ns/csvw", "url": "x.csv"}"#),
        Some(MappingKind::Csvw)
    );
    assert_eq!(
        detect("PREFIX ex: <http://ex.org/> CONSTRUCT { ?s ex:p ?o } WHERE {}"),
        Some(MappingKind::Template)
    );
    assert_eq!(detect("hello"), None);
}

#[test]
fn a3_nulls_and_relative_iris() {
    let m = r#"@prefix rr: <http://www.w3.org/ns/r2rml#> . @prefix rml: <http://semweb.mmlab.be/ns/rml#> .
        @prefix ql: <http://semweb.mmlab.be/ns/ql#> . @prefix ex: <http://ex.org/> .
        <http://ex.org/map/O> rml:logicalSource [ rml:source "orders.csv" ; rml:referenceFormulation ql:CSV ] ;
          rr:subjectMap [ rr:template "http://ex.org/order/{id}" ] ;
          rr:predicateObjectMap [ rr:predicate ex:link ; rr:objectMap [ rr:template "rel/{customer}" ] ] ."#;
    let orders = "id,customer\n12,\n13,7\n";
    let e = run_text(MappingKind::Rml, m, &[("orders.csv", orders)])
        .expect_err("a relative IRI fails")
        .to_string();
    assert!(e.contains("<http://ex.org/map/O>"), "{e}");
    assert!(e.contains("row 3"), "{e}");
    assert!(e.contains("template \"rel/{customer}\""), "{e}");
    // with a base the IRI resolves, and the NULL customer gives no triple
    let dir = tempfile::tempdir().unwrap();
    let inputs = files(dir.path(), &[("orders.csv", orders)]);
    let mapping = parse(m, MappingKind::Rml, None).unwrap();
    let out = nquads(
        &mapping,
        &inputs,
        &RunOptions {
            base: Some("http://ex.org/base/".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        out,
        [
            "<http://ex.org/order/13> <http://ex.org/link> <http://ex.org/base/rel/7> ."
                .to_string()
        ]
        .into_iter()
        .collect()
    );
}

#[test]
fn a4_json_with_multi_valued_references() {
    let m = r#"@prefix rml: <http://w3id.org/rml/> . @prefix ex: <http://ex.org/> .
        <http://ex.org/m> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "people.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$.people[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/p/{id}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:tag ; rml:objectMap [ rml:reference "tags[*]" ] ] ,
                                 [ rml:predicate ex:id ; rml:objectMap [ rml:reference "id" ] ] ."#;
    let out = run_text(
        MappingKind::Rml,
        m,
        &[("people.json", r#"{"people":[{"id":7,"tags":["a","b"]}]}"#)],
    )
    .unwrap();
    assert_eq!(
        out,
        [
            "<http://ex.org/p/7> <http://ex.org/tag> \"a\" .",
            "<http://ex.org/p/7> <http://ex.org/tag> \"b\" .",
            "<http://ex.org/p/7> <http://ex.org/id> \"7\"^^<http://www.w3.org/2001/XMLSchema#integer> .",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    );
    // JSON Lines, one line at a time
    let jl = m
        .replace("people.json", "people.jsonl")
        .replace("$.people[*]", "$");
    let out = run_text(
        MappingKind::Rml,
        &jl,
        &[(
            "people.jsonl",
            "{\"id\":1,\"tags\":[\"x\"]}\n\n{\"id\":2,\"tags\":[]}\n",
        )],
    )
    .unwrap();
    assert_eq!(out.len(), 3, "{out:?}");
}

#[test]
fn a6_in_memory_join_over_the_budget_fails_and_names_the_join() {
    let dir = tempfile::tempdir().unwrap();
    let mut customers = String::from("id,name,country\n");
    for i in 0..2000 {
        customers.push_str(&format!("{i},n{i},NO\n"));
    }
    let inputs = files(
        dir.path(),
        &[("customer.csv", &customers), ("orders.csv", ORDERS)],
    );
    let m = parse(SHOP_RML_CORE, MappingKind::Rml, None).unwrap();
    let e = nquads(
        &m,
        &inputs,
        &RunOptions {
            memory_budget: Some(16 << 10),
            ..Default::default()
        },
    )
    .expect_err("over the budget")
    .to_string();
    assert!(
        e.contains("the join of <http://ex.org/map/O> with <http://ex.org/map/C>"),
        "{e}"
    );
    assert!(e.contains("parent rows"), "{e}");
    assert!(nquads(&m, &inputs, &RunOptions::default()).is_ok());
}

#[test]
fn refusals() {
    // mixed vocabularies
    let mixed = r#"@prefix rml: <http://w3id.org/rml/> . @prefix rr: <http://www.w3.org/ns/r2rml#> .
        <http://ex.org/m> rml:logicalSource [ rml:source "a.csv" ] ; rr:subjectMap [ rr:template "http://e/{a}" ] ."#;
    assert!(
        parse(mixed, MappingKind::Rml, None)
            .unwrap_err()
            .to_string()
            .contains("mixes")
    );
    // XPath
    let xml = r#"@prefix rr: <http://www.w3.org/ns/r2rml#> . @prefix rml: <http://semweb.mmlab.be/ns/rml#> .
        @prefix ql: <http://semweb.mmlab.be/ns/ql#> .
        <http://ex.org/m> rml:logicalSource [ rml:source "a.xml" ; rml:referenceFormulation ql:XPath ; rml:iterator "/a" ] ;
          rr:subjectMap [ rr:template "http://e/{a}" ] ."#;
    assert!(
        parse(xml, MappingKind::Rml, None)
            .unwrap_err()
            .to_string()
            .contains("XPath")
    );
    // credentials in a mapping
    let d2rq = r#"@prefix rr: <http://www.w3.org/ns/r2rml#> . @prefix rml: <http://semweb.mmlab.be/ns/rml#> .
        @prefix d2rq: <http://www.wiwiss.fu-berlin.de/suhl/bizer/D2RQ/0.1#> .
        <#DB> a d2rq:Database ; d2rq:jdbcDSN "jdbc:x" ; d2rq:password "secret" .
        <http://ex.org/m> rml:logicalSource [ rml:source <#DB> ; rr:tableName "t" ] ;
          rr:subjectMap [ rr:template "http://e/{a}" ] ."#;
    let e = parse(d2rq, MappingKind::Rml, Some("http://ex.org/m.ttl"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("password"), "{e}");
    // an unknown function
    let f = r#"@prefix rml: <http://w3id.org/rml/> .
        <http://ex.org/m> rml:logicalSource [ rml:source "a.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://e/{a}" ] ;
          rml:predicateObjectMap [ rml:predicate <http://e/p> ; rml:objectMap [ rml:functionExecution [ rml:function <http://ex.org/nope> ] ] ] ."#;
    assert!(
        parse(f, MappingKind::Rml, None)
            .unwrap_err()
            .to_string()
            .contains("CONSTRUCT")
    );
    // an unknown YARRRML key, with its path
    let y = "mappings:\n  a:\n    sources: [a.csv~csv]\n    s: http://e/$(a)\n    bogus: 1\n";
    let e = parse(y, MappingKind::Yarrrml, None)
        .unwrap_err()
        .to_string();
    assert!(e.contains("$.mappings.a.bogus"), "{e}");
    // a missing file
    let e = run_text(
        MappingKind::Rml,
        SHOP_RML_CORE,
        &[("customer.csv", CUSTOMERS)],
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("mapping-source-missing"), "{e}");
}

#[test]
fn functions_languages_datatypes_and_graphs() {
    let m = r#"@prefix rr: <http://www.w3.org/ns/r2rml#> . @prefix rml: <http://semweb.mmlab.be/ns/rml#> .
        @prefix ql: <http://semweb.mmlab.be/ns/ql#> . @prefix fnml: <http://semweb.mmlab.be/ns/fnml#> .
        @prefix fno: <https://w3id.org/function/ontology#> . @prefix grel: <http://users.ugent.be/~bjdmeest/function/grel.ttl#> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        <http://ex.org/m> rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation ql:CSV ] ;
          rr:subjectMap [ rr:template "http://e/{id}" ; rr:graph <http://e/g> ] ;
          rr:predicateObjectMap [ rr:predicate <http://e/up> ; rr:objectMap [ fnml:functionValue [
              rr:predicateObjectMap [ rr:predicate fno:executes ; rr:objectMap [ rr:constant grel:toUpperCase ] ] ,
                                    [ rr:predicate grel:valueParameter ; rr:objectMap [ rml:reference "name" ] ] ] ] ] ,
            [ rr:predicate <http://e/name> ; rr:objectMap [ rml:reference "name" ; rr:language "en" ] ] ,
            [ rr:predicate <http://e/age> ; rr:objectMap [ rml:reference "age" ; rr:datatype xsd:integer ] ;
              rr:graphMap [ rr:constant rr:defaultGraph ] ] ."#;
    let out = run_text(MappingKind::Rml, m, &[("p.csv", "id,name,age\n1,ann,30\n")]).unwrap();
    let want: BTreeSet<String> = [
        "<http://e/1> <http://e/up> \"ANN\" <http://e/g> .",
        "<http://e/1> <http://e/name> \"ann\"@en <http://e/g> .",
        "<http://e/1> <http://e/age> \"30\"^^<http://www.w3.org/2001/XMLSchema#integer> <http://e/g> .",
        "<http://e/1> <http://e/age> \"30\"^^<http://www.w3.org/2001/XMLSchema#integer> .",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(out, want);
    // an invalid literal for its datatype is a data error
    let e = run_text(
        MappingKind::Rml,
        m,
        &[("p.csv", "id,name,age\n1,ann,old\n")],
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("not a valid literal"), "{e}");
    // a YARRRML function and a language map
    let y = r#"
prefixes:
  ex: "http://e/"
mappings:
  p:
    sources: [p.csv~csv]
    s: ex:$(id)
    po:
      - p: ex:up
        o:
          function: grel:toUpperCase
          parameters:
            - [grel:valueParameter, $(name)]
      - [ex:name, $(name), $(lang)~lang]
"#;
    let out = run_text(
        MappingKind::Yarrrml,
        y,
        &[("p.csv", "id,name,lang\n1,ann,nb\n")],
    )
    .unwrap();
    assert!(
        out.contains("<http://e/1> <http://e/up> \"ANN\" ."),
        "{out:?}"
    );
    assert!(
        out.contains("<http://e/1> <http://e/name> \"ann\"@nb ."),
        "{out:?}"
    );
}

#[test]
fn function_maps_only_evaluate_the_selected_branch_and_keep_its_type() {
    let mapping = r#"
prefixes:
  ex: "http://e/"
  spk: "urn:x-sparkles:fn:"
mappings:
  p:
    sources: [p.csv~csv]
    s: ex:$(id)
    po:
      - p: ex:year
        o:
          function: spk:IF
          parameters:
            - [spk:arg3, {function: spk:YEAR, parameters: [[spk:arg1, wrong]]}]
            - [spk:arg1, $(use)]
            - [spk:arg2, {function: spk:YEAR, parameters: [[spk:arg1, $(date)]]}]
      - p: ex:fallback
        o:
          function: spk:COALESCE
          parameters:
            - [spk:arg2, $(id)]
            - [spk:arg1, {function: spk:YEAR, parameters: [[spk:arg1, wrong]]}]
"#;
    let out = run_text(
        MappingKind::Yarrrml,
        mapping,
        &[("p.csv", "id,use,date\n1,true,2024-01-01\n")],
    )
    .unwrap();
    assert!(
        out.contains(
            r#"<http://e/1> <http://e/year> "2024"^^<http://www.w3.org/2001/XMLSchema#integer> ."#
        ),
        "{out:?}"
    );
    assert!(
        out.contains(r#"<http://e/1> <http://e/fallback> "1" ."#),
        "{out:?}"
    );
}

#[test]
fn only_graph_redirects_the_default_graph_and_refuses_others() {
    let dir = tempfile::tempdir().unwrap();
    let inputs = files(
        dir.path(),
        &[("customer.csv", CUSTOMERS), ("orders.csv", ORDERS)],
    );
    let m = parse(SHOP_RML_CORE, MappingKind::Rml, None).unwrap();
    let g = oxrdf::NamedNode::new("urn:g").unwrap();
    let out = nquads(
        &m,
        &inputs,
        &RunOptions {
            only_graph: Some(g),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(out.iter().all(|l| l.ends_with("<urn:g> .")), "{out:?}");
    let other = SHOP_RML_CORE.replace(
        "rml:class ex:Customer ]",
        "rml:class ex:Customer ; rml:graph <urn:other> ]",
    );
    let m = parse(&other, MappingKind::Rml, None).unwrap();
    let e = nquads(
        &m,
        &inputs,
        &RunOptions {
            only_graph: Some(oxrdf::NamedNode::new("urn:g").unwrap()),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("mapping-graph-conflict"), "{e}");
    assert_eq!(
        m.constant_graphs(),
        Some(vec![
            Some(oxrdf::NamedNode::new("urn:other").unwrap()),
            None
        ])
    );
}

#[test]
fn a_large_csv_streams() {
    // 200,000 rows go through without holding the table
    let dir = tempfile::tempdir().unwrap();
    let mut f = std::io::BufWriter::new(std::fs::File::create(dir.path().join("big.csv")).unwrap());
    writeln!(f, "id,name").unwrap();
    for i in 0..200_000 {
        writeln!(f, "{i},n{i}").unwrap();
    }
    drop(f);
    let inputs = Inputs {
        dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let y = "mappings:\n  a:\n    sources: [big.csv~csv]\n    s: http://e/$(id)\n    po:\n      - [http://e/name, $(name)]\n";
    let m = parse(y, MappingKind::Yarrrml, None).unwrap();
    let mut n = 0u64;
    let stats = run(&m, &inputs, &RunOptions::default(), &mut |_| {
        n += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(n, 200_000);
    assert_eq!(stats.quads, 200_000);
    assert_eq!(stats.rows, 200_000);
}

#[cfg(feature = "mapping-sqlite")]
mod sqlite {
    use super::*;

    const SHOP_R2RML: &str = r#"
@prefix rr: <http://www.w3.org/ns/r2rml#> . @prefix ex: <http://ex.org/> .
<http://ex.org/map/C> rr:logicalTable [ rr:tableName "customer" ] ;
  rr:subjectMap [ rr:template "http://ex.org/customer/{id}" ; rr:class ex:Customer ] ;
  rr:predicateObjectMap [ rr:predicate ex:name ; rr:objectMap [ rr:column "name" ] ] ,
                        [ rr:predicate ex:country ; rr:objectMap [ rr:template "http://ex.org/country/{country}" ] ] .
<http://ex.org/map/O> rr:logicalTable [ rr:tableName "orders" ] ;
  rr:subjectMap [ rr:template "http://ex.org/order/{id}" ] ;
  rr:predicateObjectMap [ rr:predicate ex:total ; rr:objectMap [ rr:column "total" ] ] ,
    [ rr:predicate ex:customer ; rr:objectMap [ rr:parentTriplesMap <http://ex.org/map/C> ;
        rr:joinCondition [ rr:child "customer" ; rr:parent "id" ] ] ] .
"#;

    fn shop_db(dir: &Path) -> PathBuf {
        let p = dir.join("shop.db");
        let c = rusqlite::Connection::open(&p).unwrap();
        c.execute_batch(
            "CREATE TABLE customer (id int PRIMARY KEY, name text NOT NULL, country char(2));
             CREATE TABLE orders (id int PRIMARY KEY, customer int REFERENCES customer, total numeric(10,2), placed date);
             INSERT INTO customer VALUES (1, 'Ann', 'NO'), (2, 'Bob', NULL);
             INSERT INTO orders VALUES (10, 1, 99.50, '2026-01-02'), (11, 1, 5.00, '2026-02-03'), (12, 2, 12.00, '2026-02-04');",
        )
        .unwrap();
        p
    }

    #[test]
    fn a1_r2rml_over_sqlite_with_the_join_in_sql() {
        let dir = tempfile::tempdir().unwrap();
        let db = shop_db(dir.path());
        let inputs = Inputs {
            connections: vec![NamedConnection {
                name: "shop".into(),
                connection: Connection::Sqlite { path: db },
                jdbc_dsn: None,
            }],
            ..Default::default()
        };
        let m = parse(SHOP_R2RML, MappingKind::Rml, None).unwrap();
        assert_eq!(m.vocabulary, model::Vocabulary::R2rml);
        let joins = exec::describe_joins(&m);
        assert!(joins[0].contains("one SQL statement"), "{joins:?}");
        let out = nquads(&m, &inputs, &RunOptions::default()).unwrap();
        assert_eq!(out, shop_expected(true));
        // the same mapping as R2RML Turtle again
        let ttl = rdf::to_turtle(&m, true).unwrap();
        let back = parse(&ttl, MappingKind::Rml, None).unwrap();
        assert_eq!(
            nquads(&back, &inputs, &RunOptions::default()).unwrap(),
            shop_expected(true)
        );
    }

    #[test]
    fn a_connection_iri_and_a_query() {
        let dir = tempfile::tempdir().unwrap();
        let db = shop_db(dir.path());
        let y = r#"
mappings:
  big:
    sources:
      - access: urn:x-sparkles:connection:shop
        query: SELECT id, total * 2 AS doubled FROM orders WHERE total > 6
    s: http://ex.org/order/$(id)
    po:
      - [http://ex.org/doubled, $(doubled)]
"#;
        let inputs = Inputs {
            connections: vec![NamedConnection {
                name: "shop".into(),
                connection: Connection::Sqlite { path: db },
                jdbc_dsn: None,
            }],
            ..Default::default()
        };
        let m = parse(y, MappingKind::Yarrrml, None).unwrap();
        let out = nquads(&m, &inputs, &RunOptions::default()).unwrap();
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(
            out.contains("<http://ex.org/order/10> <http://ex.org/doubled> \"1.99E2\"^^<http://www.w3.org/2001/XMLSchema#double> ."),
            "{out:?}"
        );
        // a missing connection
        let e = nquads(&m, &Inputs::default(), &RunOptions::default())
            .unwrap_err()
            .to_string();
        assert!(e.contains("mapping-connection-missing"), "{e}");
    }

    /// A blank node made per row is the same node in a hash join over SQLite, also when
    /// a covering index would give a narrower read of the parent another row order.
    #[test]
    fn a_blank_parent_subject_over_sqlite_is_the_same_node_in_a_hash_join() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("p.db");
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, name TEXT, extra TEXT);
             CREATE INDEX by_name ON parent (name);
             INSERT INTO parent VALUES (1, 'Z', 'x'), (2, 'A', 'y');",
        )
        .unwrap();
        drop(c);
        std::fs::write(dir.path().join("c.csv"), "id,k\n9,1\n").unwrap();
        let y = r#"
mappings:
  parent:
    sources:
      - access: urn:x-sparkles:connection:db
        query: SELECT * FROM parent
    po:
      - [http://ex.org/name, $(name)]
      - [http://ex.org/extra, $(extra)]
  child:
    sources: [c.csv~csv]
    s: http://ex.org/c/$(id)
    po:
      - p: http://ex.org/parent
        o:
          mapping: parent
          condition:
            function: equal
            parameters:
              - [str1, $(k)]
              - [str2, $(id)]
"#;
        let inputs = Inputs {
            dir: Some(dir.path().to_path_buf()),
            connections: vec![NamedConnection {
                name: "db".into(),
                connection: Connection::Sqlite { path: db },
                jdbc_dsn: None,
            }],
            ..Default::default()
        };
        let m = parse(y, MappingKind::Yarrrml, None).unwrap();
        let out = nquads(&m, &inputs, &RunOptions::default()).unwrap();
        let z = out
            .iter()
            .find(|l| l.contains("\"Z\""))
            .map(|l| l.split(' ').next().unwrap().to_string())
            .unwrap();
        assert!(
            out.contains(&format!("<http://ex.org/c/9> <http://ex.org/parent> {z} .")),
            "{out:?}"
        );
    }

    /// A joined SQL statement does not keep the parent's row, so a value of one row on
    /// either side keeps the join in memory.
    #[test]
    fn a_random_parent_subject_is_never_joined_in_sql() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("j.db");
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE child (id INTEGER PRIMARY KEY, k INTEGER);
             INSERT INTO parent VALUES (1, 'Z'), (2, 'A');
             INSERT INTO child VALUES (8, 2), (9, 1);",
        )
        .unwrap();
        drop(c);
        let mapping = |parent: &str| {
            let y = format!(
                r#"
prefixes:
  spk: "urn:x-sparkles:fn:"
mappings:
  parent:
    sources:
      - access: urn:x-sparkles:connection:db
        query: SELECT * FROM parent
    s: {parent}
    po:
      - [http://e/name, $(name)]
  child:
    sources:
      - access: urn:x-sparkles:connection:db
        query: SELECT * FROM child
    s: http://e/$(id)
    po:
      - p: http://e/parent
        o:
          mapping: parent
          condition:
            function: equal
            parameters:
              - [str1, $(k)]
              - [str2, $(id)]
"#
            );
            parse(&y, MappingKind::Yarrrml, None).unwrap()
        };
        let joined = |m: &Mapping| {
            exec::describe_joins(m)
                .concat()
                .contains("one SQL statement")
        };
        assert!(joined(&mapping("http://e/p/$(id)")));
        let m = mapping("{function: spk:UUID}");
        assert!(!joined(&m));
        let inputs = Inputs {
            connections: vec![NamedConnection {
                name: "db".into(),
                connection: Connection::Sqlite { path: db },
                jdbc_dsn: None,
            }],
            ..Default::default()
        };
        let out = nquads(&m, &inputs, &RunOptions::default()).unwrap();
        for (child, name) in [(8, "\"A\""), (9, "\"Z\"")] {
            let parent = object_of(&out, &format!("<http://e/{child}>"), "parent");
            assert_eq!(object_of(&out, parent, "name"), name, "{out:?}");
        }
    }
}

#[cfg(feature = "mapping-parquet")]
mod parquet_source {
    use super::*;
    use chrono::{DateTime, TimeDelta, Utc};
    use parquet::data_type::{ByteArray, ByteArrayType, Int32Type, Int64Type};
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;
    use proptest::prelude::*;
    use std::sync::Arc;

    /// A Parquet file of `groups` row groups of `per` rows: `id` and `name`.
    pub(crate) fn write_parquet(path: &Path, groups: usize, per: usize) {
        let schema = Arc::new(
            parse_message_type("message t { REQUIRED INT64 id; OPTIONAL BYTE_ARRAY name (UTF8); }")
                .unwrap(),
        );
        let file = std::fs::File::create(path).unwrap();
        let mut w =
            SerializedFileWriter::new(file, schema, Arc::new(WriterProperties::builder().build()))
                .unwrap();
        for g in 0..groups {
            let mut rg = w.next_row_group().unwrap();
            let ids: Vec<i64> = (0..per).map(|i| (g * per + i) as i64).collect();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<Int64Type>()
                .write_batch(&ids, None, None)
                .unwrap();
            col.close().unwrap();
            // every tenth name is NULL
            let names: Vec<ByteArray> = ids
                .iter()
                .filter(|i| *i % 10 != 0)
                .map(|i| ByteArray::from(format!("n{i}").as_str()))
                .collect();
            let defs: Vec<i16> = ids
                .iter()
                .map(|i| if i % 10 == 0 { 0 } else { 1 })
                .collect();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<ByteArrayType>()
                .write_batch(&names, Some(&defs), None)
                .unwrap();
            col.close().unwrap();
            rg.close().unwrap();
        }
        w.close().unwrap();
    }

    #[test]
    fn parquet_timestamp_lists_keep_element_zones_and_skip_nulls() {
        let dir = tempfile::tempdir().unwrap();
        let schema = parse_message_type(
            "message t {
                REQUIRED INT64 id;
                OPTIONAL GROUP instants (LIST) {
                    REPEATED GROUP list { OPTIONAL INT64 element (TIMESTAMP(MICROS,true)); }
                }
                OPTIONAL GROUP local (LIST) {
                    REPEATED GROUP list { OPTIONAL INT64 element (TIMESTAMP(MILLIS,false)); }
                }
                OPTIONAL GROUP event {
                    OPTIONAL GROUP instants (LIST) {
                        REPEATED GROUP entries { OPTIONAL INT64 item (TIMESTAMP(MILLIS,true)); }
                    }
                    OPTIONAL GROUP local (LIST) {
                        REPEATED GROUP entries { OPTIONAL INT64 item (TIMESTAMP(MICROS,false)); }
                    }
                }
            }",
        )
        .unwrap();
        let file = std::fs::File::create(dir.path().join("t.parquet")).unwrap();
        let mut writer =
            SerializedFileWriter::new(file, Arc::new(schema), Default::default()).unwrap();
        let mut group = writer.next_row_group().unwrap();
        let mut id = group.next_column().unwrap().unwrap();
        id.typed::<Int64Type>()
            .write_batch(&[1, 2, 3, 4], None, None)
            .unwrap();
        id.close().unwrap();
        // Two values around a null element, an empty list, a null list, and
        // a final row with no parent struct.
        for parent in [0, 0, 1, 1] {
            let levels = [3 + parent, 2 + parent, 3 + parent, 1 + parent, parent, 0];
            let mut col = group.next_column().unwrap().unwrap();
            col.typed::<Int64Type>()
                .write_batch(&[0, 1], Some(&levels), Some(&[0, 1, 1, 0, 0, 0]))
                .unwrap();
            col.close().unwrap();
        }
        group.close().unwrap();
        writer.close().unwrap();

        let mapping = parse(
            r#"mappings:
  t:
    sources: [t.parquet]
    s: http://e/$(id)
    po:
      - [http://e/utc, $(instants)]
      - [http://e/local, $(local)]
      - [http://e/nestedUtc, $(event.instants)]
      - [http://e/nestedLocal, $(event.local)]
"#,
            MappingKind::Yarrrml,
            None,
        )
        .unwrap();
        let out = nquads(&mapping, &files(dir.path(), &[]), &RunOptions::default()).unwrap();
        let mut expected = BTreeSet::new();
        for (predicate, fraction, zone) in [
            ("utc", ".000001", "Z"),
            ("local", ".001", ""),
            ("nestedUtc", ".001", "Z"),
            ("nestedLocal", ".000001", ""),
        ] {
            for suffix in ["", fraction] {
                expected.insert(format!(
                    "<http://e/1> <http://e/{predicate}> \"1970-01-01T00:00:00{suffix}{zone}\"^^<http://www.w3.org/2001/XMLSchema#dateTime> ."
                ));
            }
        }
        assert_eq!(out, expected);
    }

    fn projected_literals(millis: i64, micros: i64, cents: i64, days: i32) -> BTreeSet<String> {
        let dir = tempfile::tempdir().unwrap();
        let schema = parse_message_type(
            "message t {
                REQUIRED INT64 id;
                OPTIONAL INT64 instant (TIMESTAMP(MILLIS,true));
                OPTIONAL INT64 wall (TIMESTAMP(MICROS,false));
                REQUIRED GROUP event {
                    REQUIRED GROUP time {
                        OPTIONAL INT64 instant (TIMESTAMP(MICROS,true));
                        OPTIONAL INT64 wall (TIMESTAMP(MILLIS,false));
                    }
                    OPTIONAL INT64 amount (DECIMAL(12,2));
                    OPTIONAL INT32 day (DATE);
                }
            }",
        )
        .unwrap();
        let file = std::fs::File::create(dir.path().join("t.parquet")).unwrap();
        let mut writer =
            SerializedFileWriter::new(file, Arc::new(schema), Default::default()).unwrap();
        let mut group = writer.next_row_group().unwrap();
        let mut id = group.next_column().unwrap().unwrap();
        id.typed::<Int64Type>()
            .write_batch(&[1, 2], None, None)
            .unwrap();
        id.close().unwrap();
        // The second row has an id but all its projected values are null.
        for value in [millis, micros, micros, millis, cents] {
            let mut col = group.next_column().unwrap().unwrap();
            col.typed::<Int64Type>()
                .write_batch(&[value], Some(&[1, 0]), None)
                .unwrap();
            col.close().unwrap();
        }
        let mut day = group.next_column().unwrap().unwrap();
        day.typed::<Int32Type>()
            .write_batch(&[days], Some(&[1, 0]), None)
            .unwrap();
        day.close().unwrap();
        group.close().unwrap();
        writer.close().unwrap();

        let mapping = parse(
            r#"mappings:
  t:
    sources: [t.parquet]
    s: http://e/$(id)
    po:
      - [http://e/nested, $(event.time.instant)]
      - [http://e/wall, $(wall)]
      - [http://e/instant, $(instant)]
      - [http://e/local, $(event.time.wall)]
      - [http://e/day, $(event.day)]
      - [http://e/amount, $(event.amount)]
"#,
            MappingKind::Yarrrml,
            None,
        )
        .unwrap();
        nquads(&mapping, &files(dir.path(), &[]), &RunOptions::default()).unwrap()
    }

    fn lexical(dt: DateTime<Utc>) -> String {
        dt.format("%Y-%m-%dT%H:%M:%S.%6f")
            .to_string()
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn parquet_projections_match_rdf_literals(
            millis in prop_oneof![Just(0), -3_000_000_000_000i64..3_000_000_000_000],
            micros in prop_oneof![Just(-1), -3_000_000_000_000_000i64..3_000_000_000_000_000],
            cents in prop_oneof![-100i64..=100, -999_999_999_999i64..=999_999_999_999],
            days in -100_000i32..100_000,
        ) {
            let ms = lexical(DateTime::from_timestamp_millis(millis).unwrap());
            let us = lexical(DateTime::from_timestamp_micros(micros).unwrap());
            let day = DateTime::UNIX_EPOCH + TimeDelta::days(i64::from(days));
            let sign = if cents < 0 { "-" } else { "" };
            let value = cents.abs();
            let mut amount = format!("{sign}{}.{:02}", value / 100, value % 100);
            if amount.ends_with('0') {
                amount.pop();
            }
            let expected: BTreeSet<_> = [
                ("instant", format!("{ms}Z"), "dateTime"),
                ("wall", us.clone(), "dateTime"),
                ("nested", format!("{us}Z"), "dateTime"),
                ("local", ms, "dateTime"),
                ("day", day.date_naive().to_string(), "date"),
                ("amount", amount, "decimal"),
            ].into_iter().map(|(predicate, lex, dt)| {
                format!("<http://e/1> <http://e/{predicate}> \"{lex}\"^^<http://www.w3.org/2001/XMLSchema#{dt}> .")
            }).collect();
            prop_assert_eq!(projected_literals(millis, micros, cents, days), expected);
        }
    }

    /// The file of acceptance example A5, 10 million rows in 100 row groups, written to
    /// `$SPARKLES_A5_PARQUET` for a measurement of `sparkles map run` (spec F19 §12).
    #[test]
    #[ignore = "writes a large file for a measurement"]
    fn write_a5_parquet() {
        let path = std::env::var("SPARKLES_A5_PARQUET").expect("SPARKLES_A5_PARQUET");
        write_parquet(Path::new(&path), 100, 100_000);
    }

    #[test]
    fn parquet_rows_map_with_natural_types_and_nulls() {
        let dir = tempfile::tempdir().unwrap();
        write_parquet(&dir.path().join("t.parquet"), 2, 15);
        let y = "mappings:\n  t:\n    sources: [t.parquet]\n    s: http://e/$(id)\n    po:\n      - [http://e/id, $(id)]\n      - [http://e/name, $(name)]\n";
        let inputs = Inputs {
            dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let m = parse(y, MappingKind::Yarrrml, None).unwrap();
        let out = nquads(&m, &inputs, &RunOptions::default()).unwrap();
        // 30 ids, 27 names
        assert_eq!(out.len(), 57);
        assert!(out.contains(
            "<http://e/29> <http://e/id> \"29\"^^<http://www.w3.org/2001/XMLSchema#integer> ."
        ));
        assert!(out.contains("<http://e/29> <http://e/name> \"n29\" ."));
        assert!(
            !out.iter()
                .any(|l| l.starts_with("<http://e/20> <http://e/name>"))
        );
    }
}

use std::io::Write as _;

// ------------------------------------------------- review round 1 regressions ----

const RML: &str = "@prefix rml: <http://w3id.org/rml/> . @prefix ex: <http://ex.org/> .\n";

#[test]
fn a_term_map_that_refers_to_itself_fails() {
    let m = format!(
        r#"{RML}<http://ex.org/m> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "a.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:p ; rml:objectMap _:o ] .
        _:o rml:reference "id" ; rml:datatypeMap _:o ."#
    );
    let e = parse(&m, MappingKind::Rml, None).unwrap_err().to_string();
    assert!(e.contains("refer to themselves"), "{e}");
}

#[test]
fn a_template_product_past_the_cap_fails() {
    let m = format!(
        r#"{RML}<http://ex.org/m> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "a.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$" ] ;
          rml:subjectMap [ rml:template "http://ex.org/{{a[*]}}/{{b[*]}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:p ; rml:objectMap [ rml:constant "x" ] ] ."#
    );
    let arr = |n: usize| (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    let big = format!("{{\"a\":[{}],\"b\":[{}]}}", arr(400), arr(400));
    let e = run_text(MappingKind::Rml, &m, &[("a.json", &big)])
        .unwrap_err()
        .to_string();
    assert!(e.contains("more than 100000 values"), "{e}");
    // a NULL reference after the product generates nothing instead of failing
    let m3 = m.replace("{b[*]}\" ]", "{b[*]}/{c}\" ]");
    let null_c = format!("{{\"a\":[{}],\"b\":[{}],\"c\":null}}", arr(400), arr(400));
    assert!(
        run_text(MappingKind::Rml, &m3, &[("a.json", &null_c)])
            .unwrap()
            .is_empty()
    );
    // many references past the bound keep no values while the rest are checked
    let wide = format!(
        r#"{RML}<http://ex.org/m> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "a.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$" ] ;
          rml:subjectMap [ rml:template "http://ex.org/{}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:p ; rml:objectMap [ rml:constant "x" ] ] ."#,
        "{a[*]}".repeat(1000)
    );
    let many = format!("{{\"a\":[{}]}}", arr(10_000));
    let e = run_text(MappingKind::Rml, &wide, &[("a.json", &many)])
        .unwrap_err()
        .to_string();
    assert!(e.contains("more than 100000 values"), "{e}");
    let ok = format!("{{\"a\":[{}],\"b\":[{}]}}", arr(300), arr(300));
    assert_eq!(
        run_text(MappingKind::Rml, &m, &[("a.json", &ok)])
            .unwrap()
            .len(),
        90_000
    );
}

#[test]
fn a_blank_parent_subject_is_the_same_node_in_joins() {
    // the same row, and a hash join over another source
    let m = format!(
        r#"{RML}<http://ex.org/P> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:termType rml:BlankNode ] ;
          rml:predicateObjectMap [ rml:predicate ex:name ; rml:objectMap [ rml:reference "name" ] ] .
        <http://ex.org/C> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/c/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:same ; rml:objectMap [ rml:parentTriplesMap <http://ex.org/P> ] ] .
        <http://ex.org/D> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "d.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/d/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:joined ; rml:objectMap [ rml:parentTriplesMap <http://ex.org/P> ;
            rml:joinCondition [ rml:child "pid" ; rml:parent "id" ] ] ] ."#
    );
    let out = run_text(
        MappingKind::Rml,
        &m,
        &[
            ("p.csv", "id,name\n1,Ann\n2,Bob\n"),
            ("d.csv", "id,pid\n9,2\n"),
        ],
    )
    .unwrap();
    let node_of = |name: &str| {
        out.iter()
            .find(|l| l.contains(&format!("\"{name}\"")))
            .map(|l| l.split(' ').next().unwrap().to_string())
            .unwrap()
    };
    let (ann, bob) = (node_of("Ann"), node_of("Bob"));
    assert_ne!(ann, bob);
    assert!(
        out.contains(&format!("<http://ex.org/c/1> <http://ex.org/same> {ann} .")),
        "{out:?}"
    );
    assert!(
        out.contains(&format!(
            "<http://ex.org/d/9> <http://ex.org/joined> {bob} ."
        )),
        "{out:?}"
    );
}

#[test]
fn every_value_of_a_multi_valued_parent_key_joins() {
    let m = format!(
        r#"{RML}<http://ex.org/P> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/p/{{id}}" ] .
        <http://ex.org/C> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/c/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:p ; rml:objectMap [ rml:parentTriplesMap <http://ex.org/P> ;
            rml:joinCondition [ rml:child "k" ; rml:parent "k[*]" ] ] ] ."#
    );
    let out = run_text(
        MappingKind::Rml,
        &m,
        &[
            ("p.json", r#"[{"id":1,"k":["a","b"]}]"#),
            ("c.csv", "id,k\n7,b\n"),
        ],
    )
    .unwrap();
    assert!(
        out.contains("<http://ex.org/c/7> <http://ex.org/p> <http://ex.org/p/1> ."),
        "{out:?}"
    );
}

#[test]
fn a_null_graph_value_gives_no_triple() {
    let m = format!(
        r#"{RML}<http://ex.org/m> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "a.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/{{id}}" ; rml:class ex:T ;
                           rml:graphMap [ rml:template "http://ex.org/g/{{g}}" ] ] ;
          rml:predicateObjectMap [ rml:predicate ex:p ; rml:objectMap [ rml:reference "v" ] ] ."#
    );
    let out = run_text(MappingKind::Rml, &m, &[("a.csv", "id,g,v\n1,x,a\n2,,b\n")]).unwrap();
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(
        out.iter().all(|l| l.contains("<http://ex.org/g/x>")),
        "{out:?}"
    );
}

#[test]
fn yarrrml_constants_keep_their_language_and_datatype() {
    let y = r#"
prefixes:
  ex: "http://ex.org/"
  xsd: "http://www.w3.org/2001/XMLSchema#"
mappings:
  m:
    sources: [a.csv~csv]
    s: ex:$(id)
    po:
      - [ex:label, hello, en~lang]
      - [ex:n, '42', xsd:integer]
"#;
    let out = run_text(MappingKind::Yarrrml, y, &[("a.csv", "id\n1\n")]).unwrap();
    assert!(
        out.contains("<http://ex.org/1> <http://ex.org/label> \"hello\"@en ."),
        "{out:?}"
    );
    assert!(
        out.contains(
            "<http://ex.org/1> <http://ex.org/n> \"42\"^^<http://www.w3.org/2001/XMLSchema#integer> ."
        ),
        "{out:?}"
    );
}

#[test]
fn json_numbers_keep_their_lexical_form_and_datatype() {
    let m = format!(
        r#"{RML}<http://ex.org/m> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "a.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:v ; rml:objectMap [ rml:reference "v" ] ] ."#
    );
    let selected = run_text(
        MappingKind::Rml,
        &m.replace("$[*]", "$[?(@.left == @.right && @.v > 1.79e308)]"),
        &[("a.json", r#"[{"id":1,"left":[1],"right":[1.0],"v":1e400},{"id":2,"left":[1],"right":[2],"v":1e400}]"#)],
    ).unwrap();
    assert_eq!(selected.len(), 1);
    assert!(selected.first().unwrap().starts_with("<http://ex.org/1>"));
    for file in ["a.json", "a.jsonl"] {
        let out = run_text(
            MappingKind::Rml,
            &m.replace("a.json", file).replace("$[*]", "$[?(@.id > 0)]"),
            &[(file, r#"[{"id":1,"v":1E+00},{"id":2,"v":1.500},{"id":3,"v":-0},{"id":4,"v":123456789012345678901234567890},{"id":5,"v":1e400},{"id":0,"v":1}]"#)],
        ).unwrap();
        assert_eq!(out.len(), 5);
        for (id, lex, dt) in [
            (1, "1E+00", "double"),
            (2, "1.500", "decimal"),
            (3, "-0", "integer"),
            (4, "123456789012345678901234567890", "integer"),
            (5, "1e400", "double"),
        ] {
            assert!(
                out.iter()
                    .any(|l| l.starts_with(&format!("<http://ex.org/{id}>"))
                        && l.contains(&format!(
                            r#""{lex}"^^<http://www.w3.org/2001/XMLSchema#{dt}>"#
                        ))),
                "{out:?}"
            );
        }
    }
}

#[test]
fn a_map_base_wins_over_the_run_base_which_wins_over_the_document_base() {
    let m = format!(
        r#"@base <http://doc/> . {RML}<http://ex.org/m> a rml:TriplesMap ; rml:baseIRI <http://old/> ;
          rml:logicalSource [ rml:source "a.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "s/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:p ; rml:objectMap [ rml:reference "id" ] ] ."#
    );
    let dir = tempfile::tempdir().unwrap();
    let inputs = files(dir.path(), &[("a.csv", "id\n1\n")]);
    let parsed = parse(&m, MappingKind::Rml, None).unwrap();
    let old = nquads(&parsed, &inputs, &RunOptions::default()).unwrap();
    assert!(
        old.iter().all(|l| l.starts_with("<http://old/s/1>")),
        "{old:?}"
    );
    let opts = RunOptions {
        base: Some("http://new/".into()),
        ..Default::default()
    };
    let new = nquads(&parsed, &inputs, &opts).unwrap();
    assert!(
        new.iter().all(|l| l.starts_with("<http://old/s/1>")),
        "{new:?}"
    );
    // without the map's base, the run's base wins over the document's @base
    let parsed = parse(
        &m.replace("rml:baseIRI <http://old/> ;", ""),
        MappingKind::Rml,
        None,
    )
    .unwrap();
    let doc = nquads(&parsed, &inputs, &RunOptions::default()).unwrap();
    assert!(
        doc.iter().all(|l| l.starts_with("<http://doc/s/1>")),
        "{doc:?}"
    );
    let new = nquads(&parsed, &inputs, &opts).unwrap();
    assert!(
        new.iter().all(|l| l.starts_with("<http://new/s/1>")),
        "{new:?}"
    );
}

const JOINS: &str = r#"@prefix rml: <http://w3id.org/rml/> . @prefix ex: <http://ex.org/> .
    @prefix grel: <http://users.ugent.be/~bjdmeest/function/grel.ttl#> .
    <http://ex.org/P> a rml:TriplesMap ;
      rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation rml:CSV ] ;
      rml:subjectMap [ rml:template "http://ex.org/p/{id}" ] .
    <http://ex.org/C> a rml:TriplesMap ;
      rml:logicalSource [ rml:source "c.csv" ; rml:referenceFormulation rml:CSV ] ;
      rml:subjectMap [ rml:template "http://ex.org/c/{id}" ] ;
      rml:predicateObjectMap [ rml:predicate ex:p ; rml:objectMap [ rml:parentTriplesMap <http://ex.org/P> ;
        rml:joinCondition [ CONDITION ] ] ] ."#;

fn join_out(condition: &str) -> BTreeSet<String> {
    run_text(
        MappingKind::Rml,
        &JOINS.replace("CONDITION", condition),
        &[
            ("p.csv", "id,code\n1,a-1\n2,b-2\n3,a-1\n"),
            ("c.csv", "id,k,n\n7,A,1\n8,b,2\n9,,3\n"),
        ],
    )
    .unwrap()
}

#[test]
fn join_conditions_compare_expression_maps() {
    let one = |c: &str, p: &str| {
        format!("<http://ex.org/c/{c}> <http://ex.org/p> <http://ex.org/p/{p}> .")
    };
    // templates on both sides compare the strings they make, without encoding
    let out = join_out(
        r#"rml:childMap [ rml:template "{k}-{n}" ] ; rml:parentMap [ rml:reference "code" ]"#,
    );
    assert_eq!(out, BTreeSet::from([one("8", "2")]), "{out:?}");
    // a constant parent key matches every parent row of that value
    let out =
        join_out(r#"rml:childMap [ rml:reference "n" ] ; rml:parentMap [ rml:constant "2" ]"#);
    assert_eq!(
        out,
        BTreeSet::from([one("8", "1"), one("8", "2"), one("8", "3")]),
        "{out:?}"
    );
    // a constant child key matches every child row
    let out =
        join_out(r#"rml:childMap [ rml:constant "a-1" ] ; rml:parentMap [ rml:reference "code" ]"#);
    assert_eq!(out.len(), 6, "{out:?}");
    // a function key
    let out = join_out(
        r#"rml:childMap [ rml:functionExecution [ rml:function grel:toLowerCase ;
             rml:input [ rml:parameter grel:valueParameter ; rml:inputValueMap [ rml:template "{k}-{n}" ] ] ] ] ;
           rml:parentMap [ rml:reference "code" ]"#,
    );
    assert_eq!(
        out,
        BTreeSet::from([one("7", "1"), one("7", "3"), one("8", "2")]),
        "{out:?}"
    );
    // a NULL key never joins, and plain references still join
    let out = join_out(r#"rml:child "k" ; rml:parent "code""#);
    assert!(out.is_empty(), "{out:?}");
    // the expression map's term type is not an IRI's: nothing is percent-encoded
    let out = run_text(
        MappingKind::Rml,
        &JOINS.replace(
            "CONDITION",
            r#"rml:childMap [ rml:template "{k}" ] ; rml:parentMap [ rml:template "{code}" ]"#,
        ),
        &[
            ("p.csv", "id,code\n1,a b\n"),
            ("c.csv", "id,k,n\n7,a b,1\n"),
        ],
    )
    .unwrap();
    assert_eq!(out, BTreeSet::from([one("7", "1")]), "{out:?}");
}

#[test]
fn independent_run_functions_in_join_keys_never_match() {
    let call =
        |f: &str| format!("[ rml:functionExecution [ rml:function <urn:x-sparkles:fn:{f}> ] ]");
    let people = "id,code,k,n\n1,a,a,1\n2,b,b,2\n3,c,c,3\n";
    for f in ["UUID", "STRUUID", "RAND", "BNODE"] {
        let keys = format!("rml:childMap {} ; rml:parentMap {}", call(f), call(f));
        let joins = JOINS.replace("CONDITION", &keys);
        // the same rows on both sides, and the same row numbers of two sources
        for mapping in [joins.replace("c.csv", "p.csv"), joins] {
            let fs = [("p.csv", people), ("c.csv", people)];
            let m = parse(&mapping, MappingKind::Rml, None).unwrap();
            let used = if mapping.contains("c.csv") {
                &fs[..]
            } else {
                &fs[..1]
            };
            let dir = tempfile::tempdir().unwrap();
            let inputs = files(dir.path(), used);
            let out = nquads(&m, &inputs, &RunOptions::default()).unwrap();
            assert!(out.is_empty(), "{f}: {out:?}");
        }
    }
    // the string form of BNODE names one node in a row, so a row joins itself alone
    let named = "[ rml:functionExecution [ rml:function <urn:x-sparkles:fn:BNODE> ;
        rml:input [ rml:parameter <urn:x-sparkles:fn:arg1> ;
          rml:inputValueMap [ rml:constant \"x\" ] ] ] ]";
    let keys = format!("rml:childMap {named} ; rml:parentMap {named}");
    let mapping = JOINS.replace("CONDITION", &keys).replace("c.csv", "p.csv");
    let out = run_text(MappingKind::Rml, &mapping, &[("p.csv", people)]).unwrap();
    let own = |i: u32| format!("<http://ex.org/c/{i}> <http://ex.org/p> <http://ex.org/p/{i}> .");
    assert_eq!(out, BTreeSet::from([own(1), own(2), own(3)]), "{out:?}");
}

#[test]
fn expression_map_joins_print_and_read_back() {
    let m = parse(
        &JOINS.replace(
            "CONDITION",
            r#"rml:childMap [ rml:template "{k}-{n}" ] ; rml:parentMap [ rml:reference "code" ]"#,
        ),
        MappingKind::Rml,
        None,
    )
    .unwrap();
    let ttl = rdf::to_turtle(&m, false).unwrap();
    assert!(ttl.contains("rml:childMap"), "{ttl}");
    let fs = [
        ("p.csv", "id,code\n1,a-1\n2,b-2\n"),
        ("c.csv", "id,k,n\n7,b,2\n"),
    ];
    let back = run_text(MappingKind::Rml, &ttl, &fs).unwrap();
    assert_eq!(
        back,
        BTreeSet::from(["<http://ex.org/c/7> <http://ex.org/p> <http://ex.org/p/2> .".to_string()])
    );
    // a join on a database compares columns, so an expression map joins in memory
    assert!(
        exec::describe_joins(&m)[0].contains("in-memory"),
        "{:?}",
        exec::describe_joins(&m)
    );
    // R2RML has columns only
    assert!(rdf::to_turtle(&m, true).is_err());
}

#[test]
fn unsafe_iris_keep_their_characters_and_must_be_valid() {
    let m = |tt: &str| {
        format!(
            r#"{RML}<http://ex.org/m> a rml:TriplesMap ;
              rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation rml:CSV ] ;
              rml:subjectMap [ rml:template "http://ex.org/{{who}}" ; rml:termType rml:{tt} ] ;
              rml:predicateObjectMap [ rml:predicate ex:p ; rml:object ex:o ] ."#
        )
    };
    let fs = [("p.csv", "who\nBob/Zoë?x=1\n")];
    // the safe form encodes everything but the unreserved characters
    let safe = run_text(MappingKind::Rml, &m("IRI"), &fs).unwrap();
    assert!(
        safe.contains("<http://ex.org/Bob%2FZoë%3Fx%3D1> <http://ex.org/p> <http://ex.org/o> ."),
        "{safe:?}"
    );
    // the unsafe form inserts the value as it is
    let out = run_text(MappingKind::Rml, &m("UnsafeIRI"), &fs).unwrap();
    assert!(
        out.contains("<http://ex.org/Bob/Zoë?x=1> <http://ex.org/p> <http://ex.org/o> ."),
        "{out:?}"
    );
    // printing the mapping keeps the term type, so a converted mapping makes the same IRIs
    for tt in ["UnsafeIRI", "URI"] {
        let parsed = parse(&m(tt), MappingKind::Rml, None).unwrap();
        let ttl = rdf::to_turtle(&parsed, false).unwrap();
        assert!(ttl.contains(&format!("rml:termType rml:{tt}")), "{ttl}");
        assert_eq!(
            run_text(MappingKind::Rml, &ttl, &fs).unwrap(),
            run_text(MappingKind::Rml, &m(tt), &fs).unwrap()
        );
        // R2RML has neither
        assert!(rdf::to_turtle(&parsed, true).is_err());
    }
    // a value that makes an invalid IRI fails the run and names the value
    let e = run_text(
        MappingKind::Rml,
        &m("UnsafeIRI"),
        &[("p.csv", "who\nEmily Smith\n")],
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("Emily Smith"), "{e}");
}

// ------------------------------------ parent-table tuple interning tests ----

#[test]
fn composite_multi_column_join_and_boundary_ambiguity() {
    let m = format!(
        r#"{RML}<http://ex.org/P> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/p/{{id}}" ] .
        <http://ex.org/C> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/c/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:parent ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/P> ;
            rml:joinCondition [ rml:child "k1" ; rml:parent "p1" ] ;
            rml:joinCondition [ rml:child "k2" ; rml:parent "p2" ]
          ] ] ."#
    );
    let parents = r#"[
        {"id": 1, "p1": "a", "p2": "bc"},
        {"id": 2, "p1": "ab", "p2": "c"},
        {"id": 3, "p1": "", "p2": "a"},
        {"id": 4, "p1": "a", "p2": ""},
        {"id": 5, "p1": "a\u0000b", "p2": "c"},
        {"id": 6, "p1": "a", "p2": "b\u0000c"}
    ]"#;
    let children = r#"[
        {"id": 10, "k1": "a", "k2": "bc"},
        {"id": 20, "k1": "ab", "k2": "c"},
        {"id": 30, "k1": "", "k2": "a"},
        {"id": 40, "k1": "a", "k2": ""},
        {"id": 50, "k1": "a\u0000b", "k2": "c"},
        {"id": 60, "k1": "a", "k2": "b\u0000c"},
        {"id": 70, "k1": "a", "k2": "c"},
        {"id": 80, "k1": "abc", "k2": ""}
    ]"#;
    let out = run_text(
        MappingKind::Rml,
        &m,
        &[("p.json", parents), ("c.json", children)],
    )
    .unwrap();
    let want: BTreeSet<String> = [
        "<http://ex.org/c/10> <http://ex.org/parent> <http://ex.org/p/1> .",
        "<http://ex.org/c/20> <http://ex.org/parent> <http://ex.org/p/2> .",
        "<http://ex.org/c/30> <http://ex.org/parent> <http://ex.org/p/3> .",
        "<http://ex.org/c/40> <http://ex.org/parent> <http://ex.org/p/4> .",
        "<http://ex.org/c/50> <http://ex.org/parent> <http://ex.org/p/5> .",
        "<http://ex.org/c/60> <http://ex.org/parent> <http://ex.org/p/6> .",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(out, want);
}

#[test]
fn join_distinguishes_null_from_empty_string() {
    let m = format!(
        r#"{RML}<http://ex.org/P> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/p/{{id}}" ] .
        <http://ex.org/C1> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/c1/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:single ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/P> ;
            rml:joinCondition [ rml:child "k1" ; rml:parent "p1" ]
          ] ] .
        <http://ex.org/C2> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/c2/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:pair ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/P> ;
            rml:joinCondition [ rml:child "k1" ; rml:parent "p1" ] ;
            rml:joinCondition [ rml:child "k2" ; rml:parent "p2" ]
          ] ] ."#
    );
    let parents = r#"[
        {"id": 1, "p1": "", "p2": "x"},
        {"id": 2, "p1": null, "p2": "x"},
        {"id": 3, "p2": "x"},
        {"id": 4, "p1": "", "p2": null},
        {"id": 5, "p1": "", "p2": ""}
    ]"#;
    let children = r#"[
        {"id": 10, "k1": "", "k2": "x"},
        {"id": 11, "k1": null, "k2": "x"},
        {"id": 12, "k2": "x"},
        {"id": 13, "k1": "", "k2": null},
        {"id": 14, "k1": "", "k2": ""}
    ]"#;
    let out = run_text(
        MappingKind::Rml,
        &m,
        &[("p.json", parents), ("c.json", children)],
    )
    .unwrap();
    let want: BTreeSet<String> = [
        // C1 joins on p1 == "" (parents 1, 4, 5 match children 10, 13, 14; null/missing never join)
        "<http://ex.org/c1/10> <http://ex.org/single> <http://ex.org/p/1> .",
        "<http://ex.org/c1/10> <http://ex.org/single> <http://ex.org/p/4> .",
        "<http://ex.org/c1/10> <http://ex.org/single> <http://ex.org/p/5> .",
        "<http://ex.org/c1/13> <http://ex.org/single> <http://ex.org/p/1> .",
        "<http://ex.org/c1/13> <http://ex.org/single> <http://ex.org/p/4> .",
        "<http://ex.org/c1/13> <http://ex.org/single> <http://ex.org/p/5> .",
        "<http://ex.org/c1/14> <http://ex.org/single> <http://ex.org/p/1> .",
        "<http://ex.org/c1/14> <http://ex.org/single> <http://ex.org/p/4> .",
        "<http://ex.org/c1/14> <http://ex.org/single> <http://ex.org/p/5> .",
        // C2 joins on (p1, p2): ("", "x") -> p/1 and ("", "") -> p/5; any NULL column never joins
        "<http://ex.org/c2/10> <http://ex.org/pair> <http://ex.org/p/1> .",
        "<http://ex.org/c2/14> <http://ex.org/pair> <http://ex.org/p/5> .",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(out, want);
}

#[test]
fn join_preserves_duplicate_parent_rows_and_multiplicity() {
    let m = format!(
        r#"{RML}<http://ex.org/P> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/p/{{id}}" ] .
        <http://ex.org/C> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/c/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:parent ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/P> ;
            rml:joinCondition [ rml:child "k1" ; rml:parent "p1" ] ;
            rml:joinCondition [ rml:child "k2" ; rml:parent "p2" ]
          ] ] ."#
    );
    let dir = tempfile::tempdir().unwrap();
    let inputs = files(
        dir.path(),
        &[
            ("p.csv", "id,p1,p2\n1,x,1\n2,x,1\n1,x,1\n3,y,1\n"),
            ("c.csv", "id,k1,k2\n10,x,1\n"),
        ],
    );
    let parsed = parse(&m, MappingKind::Rml, None).unwrap();
    let mut emitted = Vec::new();
    let stats = run(&parsed, &inputs, &RunOptions::default(), &mut |q| {
        emitted.push(q.object.to_string());
        Ok(())
    })
    .unwrap();
    assert_eq!(stats.quads, 3);
    assert_eq!(
        emitted,
        vec![
            "<http://ex.org/p/1>",
            "<http://ex.org/p/2>",
            "<http://ex.org/p/1>",
        ]
    );
}

#[test]
fn join_multi_valued_composite_cross_products_and_row_cap() {
    let m = format!(
        r#"{RML}<http://ex.org/P> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/p/{{id}}" ] .
        <http://ex.org/C> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[*]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/c/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:hit ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/P> ;
            rml:joinCondition [ rml:child "k1[*]" ; rml:parent "p1[*]" ] ;
            rml:joinCondition [ rml:child "k2[*]" ; rml:parent "p2[*]" ]
          ] ] ."#
    );
    let parents = r#"[
        {"id": 1, "p1": ["a", "b"], "p2": ["1", "2"]},
        {"id": 2, "p1": ["b"], "p2": ["2", "3"]}
    ]"#;
    let children = r#"[
        {"id": 7, "k1": ["a", "b"], "k2": ["2", "3"]}
    ]"#;
    let dir = tempfile::tempdir().unwrap();
    let inputs = files(dir.path(), &[("p.json", parents), ("c.json", children)]);
    let parsed = parse(&m, MappingKind::Rml, None).unwrap();
    let mut emitted = Vec::new();
    let stats = run(&parsed, &inputs, &RunOptions::default(), &mut |q| {
        emitted.push(q.object.to_string());
        Ok(())
    })
    .unwrap();
    // Probes in lexicographical order:
    // ("a","2") -> p/1; ("a","3") -> none; ("b","2") -> p/1, p/2; ("b","3") -> p/2
    assert_eq!(stats.quads, 4);
    assert_eq!(
        emitted,
        vec![
            "<http://ex.org/p/1>",
            "<http://ex.org/p/1>",
            "<http://ex.org/p/2>",
            "<http://ex.org/p/2>",
        ]
    );

    // Row-numbered diagnostics when parent multi-valued cross product exceeds MAX_ROW_VALUES
    let arr = |n: usize| (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    let big_parent = format!(
        r#"[{{"id":1,"p1":["a"],"p2":["1"]}},{{"id":2,"p1":[{}],"p2":[{}]}}]"#,
        arr(400),
        arr(400)
    );
    let err = run_text(
        MappingKind::Rml,
        &m,
        &[("p.json", &big_parent), ("c.json", children)],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("<http://ex.org/P>"), "{err}");
    assert!(err.contains("iteration 2"), "{err}");
    assert!(err.contains("more than 100000 values"), "{err}");

    // Row-numbered diagnostics when child multi-valued cross product exceeds MAX_ROW_VALUES
    let big_child = format!(
        r#"[{{"id":1,"k1":["a"],"k2":["1"]}},{{"id":2,"k1":[{}],"k2":[{}]}}]"#,
        arr(400),
        arr(400)
    );
    let err = run_text(
        MappingKind::Rml,
        &m,
        &[("p.json", parents), ("c.json", &big_child)],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("<http://ex.org/C>"), "{err}");
    assert!(err.contains("iteration 2"), "{err}");
    assert!(err.contains("more than 100000 values"), "{err}");
}

#[test]
fn join_preserves_blank_node_scoping_for_duplicate_and_composite_parent_keys() {
    let m = format!(
        r#"{RML}<http://ex.org/P1> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:termType rml:BlankNode ] ;
          rml:predicateObjectMap [ rml:predicate ex:name ; rml:objectMap [ rml:reference "name" ] ] .
        <http://ex.org/P2> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:termType rml:BlankNode ] ;
          rml:predicateObjectMap [ rml:predicate ex:otherName ; rml:objectMap [ rml:reference "name" ] ] .
        <http://ex.org/C> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/c/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:p1 ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/P1> ;
            rml:joinCondition [ rml:child "dept" ; rml:parent "dept" ] ;
            rml:joinCondition [ rml:child "grp" ; rml:parent "grp" ]
          ] ] , [ rml:predicate ex:p2 ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/P2> ;
            rml:joinCondition [ rml:child "dept" ; rml:parent "dept" ] ;
            rml:joinCondition [ rml:child "grp" ; rml:parent "grp" ]
          ] ] ."#
    );
    let out = run_text(
        MappingKind::Rml,
        &m,
        &[
            ("p.csv", "dept,grp,name\neng,1,Ann\neng,1,Bob\neng,2,Cal\n"),
            ("c.csv", "id,dept,grp\n9,eng,1\n"),
        ],
    )
    .unwrap();
    let subj_for = |pred: &str, name: &str| {
        out.iter()
            .find(|l| l.contains(pred) && l.contains(&format!("\"{name}\"")))
            .map(|l| l.split(' ').next().unwrap().to_string())
            .unwrap()
    };
    let p1_ann = subj_for("<http://ex.org/name>", "Ann");
    let p1_bob = subj_for("<http://ex.org/name>", "Bob");
    let p1_cal = subj_for("<http://ex.org/name>", "Cal");
    let p2_ann = subj_for("<http://ex.org/otherName>", "Ann");
    let p2_bob = subj_for("<http://ex.org/otherName>", "Bob");

    // Distinct rows in P1 get distinct blank nodes; P2 has its own separate blank-node scope.
    assert_ne!(p1_ann, p1_bob);
    assert_ne!(p1_ann, p1_cal);
    assert_ne!(p1_ann, p2_ann);
    assert_ne!(p1_bob, p2_bob);

    assert!(
        out.contains(&format!(
            "<http://ex.org/c/9> <http://ex.org/p1> {p1_ann} ."
        )),
        "{out:?}"
    );
    assert!(
        out.contains(&format!(
            "<http://ex.org/c/9> <http://ex.org/p1> {p1_bob} ."
        )),
        "{out:?}"
    );
    assert!(
        !out.contains(&format!(
            "<http://ex.org/c/9> <http://ex.org/p1> {p1_cal} ."
        )),
        "{out:?}"
    );
    assert!(
        out.contains(&format!(
            "<http://ex.org/c/9> <http://ex.org/p2> {p2_ann} ."
        )),
        "{out:?}"
    );
    assert!(
        out.contains(&format!(
            "<http://ex.org/c/9> <http://ex.org/p2> {p2_bob} ."
        )),
        "{out:?}"
    );
}

#[test]
fn tight_memory_budget_refuses_zero_and_combined_parent_tables() {
    // 1. Zero-byte budget refuses on the first parent row.
    let dir = tempfile::tempdir().unwrap();
    let inputs = files(
        dir.path(),
        &[("customer.csv", CUSTOMERS), ("orders.csv", ORDERS)],
    );
    let shop = parse(SHOP_RML_CORE, MappingKind::Rml, None).unwrap();
    let e = nquads(
        &shop,
        &inputs,
        &RunOptions {
            memory_budget: Some(0),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("after 1 parent rows"), "{e}");

    // 2. Combined budget across two parent tables: each alone fits, both together exceed.
    let two_joins = format!(
        r#"{RML}<http://ex.org/PA> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "pa.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/pa/{{id}}" ] .
        <http://ex.org/PB> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "pb.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/pb/{{id}}" ] .
        <http://ex.org/C> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/c/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:a ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/PA> ;
            rml:joinCondition [ rml:child "ka" ; rml:parent "id" ]
          ] ] , [ rml:predicate ex:b ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/PB> ;
            rml:joinCondition [ rml:child "kb" ; rml:parent "id" ]
          ] ] ."#
    );
    let mut pa = String::from("id\n");
    let mut pb = String::from("id\n");
    for i in 0..150 {
        pa.push_str(&format!("key-a-{i:04}-padding\n"));
        pb.push_str(&format!("key-b-{i:04}-padding\n"));
    }
    let dir2 = tempfile::tempdir().unwrap();
    let inputs2 = files(
        dir2.path(),
        &[
            ("pa.csv", &pa),
            ("pb.csv", &pb),
            (
                "c.csv",
                "id,ka,kb\n1,key-a-0001-padding,key-b-0002-padding\n",
            ),
        ],
    );
    let parsed = parse(&two_joins, MappingKind::Rml, None).unwrap();
    // Prove PA alone fits in 40 KiB, while PA + PB together exceed 40 KiB and refuse on PB.
    let pa_only = format!(
        r#"{RML}<http://ex.org/PA> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "pa.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/pa/{{id}}" ] .
        <http://ex.org/C> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/c/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:a ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/PA> ;
            rml:joinCondition [ rml:child "ka" ; rml:parent "id" ]
          ] ] ."#
    );
    let parsed_pa = parse(&pa_only, MappingKind::Rml, None).unwrap();
    assert_eq!(
        nquads(
            &parsed_pa,
            &inputs2,
            &RunOptions {
                memory_budget: Some(40 << 10),
                ..Default::default()
            },
        )
        .unwrap()
        .len(),
        1
    );
    let e = nquads(
        &parsed,
        &inputs2,
        &RunOptions {
            memory_budget: Some(40 << 10),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(
        e.contains("the join of <http://ex.org/C> with <http://ex.org/PB>"),
        "expected combined budget refusal on second parent table PB, got: {e}"
    );
    // Raising the budget succeeds and joins both tables.
    let ok = nquads(
        &parsed,
        &inputs2,
        &RunOptions {
            memory_budget: Some(256 << 10),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ok.len(), 2, "{ok:?}");
}

#[test]
fn join_honors_sink_backpressure_and_cancellation() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // 1. Sink fails specifically on a joined quad (during high fan-out join emission) and
    // must receive zero further calls after failure.
    let fanout_map = format!(
        r#"{RML}<http://ex.org/P> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/p/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:label ; rml:objectMap [ rml:reference "k" ] ] .
        <http://ex.org/C> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "c.csv" ; rml:referenceFormulation rml:CSV ] ;
          rml:subjectMap [ rml:template "http://ex.org/c/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:joined ; rml:objectMap [
            rml:parentTriplesMap <http://ex.org/P> ;
            rml:joinCondition [ rml:child "k" ; rml:parent "k" ]
          ] ] ."#
    );
    let mut parents_csv = String::from("id,k\n");
    for i in 0..5000 {
        parents_csv.push_str(&format!("{i},hot\n"));
    }
    let dir = tempfile::tempdir().unwrap();
    let inputs = files(
        dir.path(),
        &[("p.csv", &parents_csv), ("c.csv", "id,k\n1,hot\n2,hot\n")],
    );
    let m = parse(&fanout_map, MappingKind::Rml, None).unwrap();
    let mut joined_seen = 0u64;
    let mut failed = false;
    let mut calls_after_err = 0u64;
    let err = run(&m, &inputs, &RunOptions::default(), &mut |q| {
        if failed {
            calls_after_err += 1;
            return Ok(());
        }
        if q.predicate.as_str() == "http://ex.org/joined" {
            joined_seen += 1;
            if joined_seen == 2 {
                failed = true;
                return Err(Error::invalid("sink full"));
            }
        }
        Ok(())
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("sink full"), "{err}");
    assert_eq!(joined_seen, 2);
    assert_eq!(
        calls_after_err, 0,
        "sink must receive no further calls after returning an error"
    );

    // 2. Cancellation during high fan-out joined probe emission stops promptly once triggered.
    let cancel_after_parent = Arc::new(AtomicBool::new(false));
    let cancel_flag = Arc::clone(&cancel_after_parent);
    let mut probe_quads = 0u64;
    let cancel_probe_opts = RunOptions {
        check: Some(Arc::new(move || {
            if cancel_flag.load(Ordering::Relaxed) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        })),
        ..Default::default()
    };
    let res = run(&m, &inputs, &cancel_probe_opts, &mut |q| {
        if q.predicate.as_str() == "http://ex.org/joined" {
            probe_quads += 1;
            cancel_after_parent.store(true, Ordering::Relaxed);
        }
        Ok(())
    });
    assert!(matches!(res, Err(Error::Cancelled)), "{res:?}");
    assert!(
        probe_quads < 5000,
        "cancellation should interrupt 5000-row join fan-out early, emitted {probe_quads}"
    );
}

#[test]
fn json_filters_compare_exact_decimals_and_large_exponents() {
    let m = format!(
        r#"{RML}<http://ex.org/m> a rml:TriplesMap ;
          rml:logicalSource [ rml:source "a.json" ; rml:referenceFormulation rml:JSONPath ; rml:iterator "$[?(EXPR)]" ] ;
          rml:subjectMap [ rml:template "http://ex.org/{{id}}" ] ;
          rml:predicateObjectMap [ rml:predicate ex:v ; rml:objectMap [ rml:reference "id" ] ] ."#
    );
    let data = r#"[{"id":1,"a":9007199254740992,"b":9007199254740993},
        {"id":2,"a":1e400,"b":2e400},{"id":3,"a":-1.00e-500,"b":-0},
        {"id":4,"a":0.0010,"b":10e-4},{"id":5,"a":-2.5,"b":-2.49999999999999999999999}]"#;
    for (expr, ids) in [
        ("@.a < @.b", &[1, 2, 3, 5][..]),
        ("@.a == @.b", &[4]),
        ("@.b == 9007199254740993", &[1]),
        ("@.a == 9007199254740993", &[]),
        ("@.a != @.b && @.b > 1e400", &[2]),
        ("@.a == 10e399", &[2]),
        ("@.b == 0.00e-456", &[3]),
    ] {
        let out = run_text(
            MappingKind::Rml,
            &m.replace("EXPR", expr),
            &[("a.json", data)],
        )
        .unwrap();
        assert_eq!(out.len(), ids.len(), "{expr}: {out:?}");
        for id in ids {
            assert!(
                out.iter()
                    .any(|line| line.starts_with(&format!("<http://ex.org/{id}>"))),
                "{expr}: {out:?}"
            );
        }
    }
}

#[test]
fn function_maps_keep_rdf_results_and_argument_maps() {
    let mapping = r#"
        @prefix rr: <http://www.w3.org/ns/r2rml#> .
        @prefix rml: <http://semweb.mmlab.be/ns/rml#> .
        @prefix ql: <http://semweb.mmlab.be/ns/ql#> .
        @prefix fnml: <http://semweb.mmlab.be/ns/fnml#> .
        @prefix fno: <https://w3id.org/function/ontology#> .
        @prefix spk: <urn:x-sparkles:fn:> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        <urn:m> rml:logicalSource [ rml:source "p.csv" ; rml:referenceFormulation ql:CSV ] ;
          rr:subjectMap [ rr:constant <urn:s> ] ;
          rr:predicateObjectMap [ rr:predicate <urn:p> ; rr:objectMap RESULT ] ."#;
    let call = |name: &str, args: &[&str]| {
        let mut result = format!(
            "[ fnml:functionValue [ rr:predicateObjectMap [ rr:predicate fno:executes ; rr:object spk:{name} ]"
        );
        for (i, arg) in args.iter().enumerate() {
            result.push_str(&format!(
                ", [ rr:predicate spk:arg{} ; rr:objectMap {arg} ]",
                i + 1
            ));
        }
        result + " ] ]"
    };
    let typed = r#"[ rr:constant "42"^^xsd:integer ]"#;
    let tagged = r#"[ rr:constant "mer"@fr ]"#;
    let explicit = r#"[ rml:reference "n" ; rr:datatype xsd:integer ]"#;
    let mapped = r#"[ rml:reference "n" ; rml:datatypeMap [ rr:constant xsd:integer ] ]"#;
    let lang = r#"[ rml:reference "word" ; rml:languageMap [ rml:reference "lang" ] ]"#;
    let directional = call(
        "STRLANGDIR",
        &[
            r#"[ rml:reference "word" ]"#,
            r#"[ rml:reference "lang" ]"#,
            r#"[ rr:constant "ltr" ]"#,
        ],
    );
    let datatype = call("DATATYPE", &[typed]);
    let condition = r#"[ rr:constant true ]"#;
    for (expr, expected) in [
        (
            call("IF", &[condition, typed, tagged]),
            r#""42"^^<http://www.w3.org/2001/XMLSchema#integer>"#,
        ),
        (call("COALESCE", &[tagged, typed]), r#""mer"@fr"#),
        (
            call("COALESCE", &[explicit, tagged]),
            r#""23"^^<http://www.w3.org/2001/XMLSchema#integer>"#,
        ),
        (
            call("IF", &[condition, mapped, tagged]),
            r#""23"^^<http://www.w3.org/2001/XMLSchema#integer>"#,
        ),
        (call("IF", &[condition, lang, typed]), r#""sea"@en"#),
        (
            call("ISIRI", &[&datatype]),
            r#""true"^^<http://www.w3.org/2001/XMLSchema#boolean>"#,
        ),
        (datatype, "<http://www.w3.org/2001/XMLSchema#integer>"),
        (call("LANGDIR", &[&directional]), r#""ltr""#),
        (call("LANG", &[&directional]), r#""en""#),
        (
            call("hasLANG", &[&directional]),
            r#""true"^^<http://www.w3.org/2001/XMLSchema#boolean>"#,
        ),
        (
            call("hasLANGDIR", &[&directional]),
            r#""true"^^<http://www.w3.org/2001/XMLSchema#boolean>"#,
        ),
        (directional, r#""sea"@en--ltr"#),
    ] {
        let out = run_text(
            MappingKind::Rml,
            &mapping.replace("RESULT", &expr),
            &[("p.csv", "n,word,lang\n23,sea,en\n")],
        )
        .unwrap();
        assert!(
            out.contains(&format!("<urn:s> <urn:p> {expected} .")),
            "{expr}: {out:?}"
        );
    }
}

/// The object of the one triple of `out` with this subject and predicate.
fn object_of<'a>(out: &'a BTreeSet<String>, s: &str, p: &str) -> &'a str {
    let start = format!("{s} <http://e/{p}> ");
    let mut found = out.iter().filter_map(|l| l.strip_prefix(&start));
    let o = found
        .next()
        .unwrap_or_else(|| panic!("no {start}: {out:?}"));
    assert!(found.next().is_none(), "several {start}: {out:?}");
    o.strip_suffix(" .").unwrap()
}

#[test]
fn run_functions_keep_blank_nodes_random_values_and_the_time_in_their_scope() {
    let mapping = r#"
base: "http://base.org/dir/"
prefixes:
  ex: "http://e/"
  spk: "urn:x-sparkles:fn:"
mappings:
  p:
    sources: [p.csv~csv]
    s: ex:$(id)
    po:
      - {p: ex:named, o: {function: spk:BNODE, parameters: [[spk:arg1, $(name)]]}}
      - {p: ex:again, o: {function: spk:BNODE, parameters: [[spk:arg1, $(name)]]}}
      - {p: ex:bare, o: {function: spk:BNODE}}
      - {p: ex:bare2, o: {function: spk:BNODE}}
      - {p: ex:rand, o: {function: spk:RAND}}
      - {p: ex:rand2, o: {function: spk:RAND}}
      - {p: ex:now, o: {function: spk:NOW}}
      - {p: ex:year, o: {function: spk:YEAR, parameters: [[spk:arg1, {function: spk:NOW}]]}}
      - {p: ex:uuid, o: {function: spk:UUID}}
      - {p: ex:struuid, o: {function: spk:STRUUID}}
      - {p: ex:iri, o: {function: spk:IRI, parameters: [[spk:arg1, $(rel)]]}}
      - {p: ex:blank, o: {function: spk:ISBLANK, parameters: [[spk:arg1, {function: spk:BNODE}]]}}
  q:
    sources: [q.csv~csv]
    s: ex:$(id)
    po:
      - {p: ex:named, o: {function: spk:BNODE, parameters: [[spk:arg1, $(name)]]}}
"#;
    let fs = [
        ("p.csv", "id,name,rel\n1,Ann,../x\n2,Ann,http://y/z\n3,,\n"),
        ("q.csv", "id,name\n4,Ann\n"),
    ];
    let out = run_text(MappingKind::Yarrrml, mapping, &fs).unwrap();
    let get = |s: u32, p: &str| object_of(&out, &format!("<http://e/{s}>"), p);
    // a string names one node within its row, and another in every other row and source
    assert_eq!(get(1, "named"), get(1, "again"));
    let nodes = [
        get(1, "named"),
        get(2, "named"),
        get(4, "named"),
        get(1, "bare"),
        get(1, "bare2"),
        get(2, "bare"),
        get(3, "bare"),
    ];
    assert!(nodes.iter().all(|n| n.starts_with("_:")), "{nodes:?}");
    assert_eq!(nodes.iter().collect::<BTreeSet<_>>().len(), nodes.len());
    // an argument without a value gives nothing
    for p in ["named", "iri"] {
        let start = format!("<http://e/3> <http://e/{p}> ");
        assert!(!out.iter().any(|l| l.starts_with(&start)), "{out:?}");
    }
    for p in ["rand", "uuid", "struuid"] {
        assert_ne!(get(1, p), get(2, p), "{p}");
    }
    assert_ne!(get(1, "rand"), get(1, "rand2"));
    assert!(get(1, "rand").ends_with("^^<http://www.w3.org/2001/XMLSchema#double>"));
    assert!(get(1, "uuid").starts_with("<urn:uuid:"));
    assert!(get(1, "struuid").starts_with('"'));
    // one time for the run
    assert_eq!(get(1, "now"), get(2, "now"));
    assert!(get(1, "now").ends_with("^^<http://www.w3.org/2001/XMLSchema#dateTime>"));
    assert_eq!(get(1, "year")[1..5], get(1, "now")[1..5]);
    assert_eq!(get(1, "iri"), "<http://base.org/x>");
    assert_eq!(get(2, "iri"), "<http://y/z>");
    assert!(get(1, "blank").starts_with("\"true\""));
    // another run draws new values
    let other = run_text(MappingKind::Yarrrml, mapping, &fs).unwrap();
    for p in ["rand", "uuid"] {
        assert_ne!(object_of(&other, "<http://e/1>", p), get(1, p), "{p}");
    }
}

#[test]
fn a_join_finds_the_parents_blank_node_and_random_iri() {
    for (call, blank) in [("BNODE", true), ("UUID", false)] {
        let subject = if blank {
            "{function: spk:BNODE, type: blank}"
        } else {
            "{function: spk:UUID}"
        };
        let mapping = format!(
            r#"
prefixes:
  ex: "http://e/"
  spk: "urn:x-sparkles:fn:"
mappings:
  c:
    sources: [customer.csv~csv]
    s: {subject}
    po:
      - [ex:name, $(name)]
  o:
    sources: [orders.csv~csv]
    s: ex:$(id)
    po:
      - p: ex:customer
        o:
          mapping: c
          condition:
            function: equal
            parameters:
              - [str1, $(customer)]
              - [str2, $(id)]
"#
        );
        let fs = [("customer.csv", CUSTOMERS), ("orders.csv", ORDERS)];
        let out = run_text(MappingKind::Yarrrml, &mapping, &fs).unwrap();
        let ann = object_of(&out, "<http://e/10>", "customer");
        assert_eq!(ann.starts_with("_:"), blank, "{call}: {ann}");
        assert_eq!(object_of(&out, "<http://e/11>", "customer"), ann, "{call}");
        assert_eq!(object_of(&out, ann, "name"), "\"Ann\"", "{call}");
        let bob = object_of(&out, "<http://e/12>", "customer");
        assert_eq!(object_of(&out, bob, "name"), "\"Bob\"", "{call}");
    }
}

#[test]
fn run_functions_refuse_the_wrong_term_kind() {
    let run = |subject: &str, object: &str| {
        let mapping = format!(
            r#"
prefixes:
  ex: "http://e/"
  spk: "urn:x-sparkles:fn:"
mappings:
  p:
    sources: [p.csv~csv]
    s: {subject}
    po:
      - {{p: ex:p, o: {object}}}
"#
        );
        run_text(MappingKind::Yarrrml, &mapping, &[("p.csv", "id\na b\n")])
    };
    let e = run("{function: spk:BNODE}", "x").unwrap_err().to_string();
    assert!(e.contains("blank node term type"), "{e}");
    let iri = "{function: spk:IRI, parameters: [[spk:arg1, $(id)]]}";
    let e = run("ex:s", iri).unwrap_err().to_string();
    assert!(e.contains("not an absolute IRI"), "{e}");
    // COALESCE passes over the error, as SPARQL does
    let fallback =
        format!("{{function: spk:COALESCE, parameters: [[spk:arg1, {iri}], [spk:arg2, none]]}}");
    let out = run("ex:s", &fallback).unwrap();
    assert_eq!(object_of(&out, "<http://e/s>", "p"), "\"none\"");
    let e = run("ex:s", "{function: spk:RAND, parameters: [[spk:arg1, x]]}")
        .unwrap_err()
        .to_string();
    assert!(e.contains("has no parameter"), "{e}");
}
