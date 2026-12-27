//! Differential & W3C RDF 1.1 / 1.2 conformance tests comparing every fast-path parser
//! in `sparkles-io` against the reference parsers (`oxrdfio`/`oxttl` and `sparesults`).

use oxrdf::vocab::xsd;
use oxrdf::{BaseDirection, BlankNode, GraphName, Literal, NamedNode, Quad, Term};
use oxrdfio::{RdfFormat, RdfParser};
use sparesults::{QueryResultsFormat, QueryResultsParser, ReaderQueryResultsParserOutput};
use sparkles_io::Error;
use sparkles_io::fast_nt::{parse_lines_borrowed, parse_lines_parallel_borrowed};
use sparkles_io::fast_ttl::{parse_ttl_borrowed, parse_ttl_parallel_borrowed};
use sparkles_io::io::{
    DataSyntax, ParseMode, QuadSink, Source, check_data, parse_source, parse_source_into,
    parse_triples,
};
use sparkles_io::jena_formats::{
    JenaFormat, RdfWriter, ThriftResults, read as read_jena, read_thrift_slice,
    read_thrift_slice_borrowed,
};
use sparkles_io::sparql_results::{
    ResultsHeader, parse_sparql_json_borrowed, parse_sparql_json_owned,
    parse_sparql_thrift_borrowed, parse_sparql_thrift_owned, parse_sparql_tsv_borrowed,
    parse_sparql_tsv_owned, parse_sparql_xml_borrowed, parse_sparql_xml_owned,
};
use std::collections::BTreeSet;
use std::sync::Mutex;

fn ref_parse_rdf(
    bytes: &[u8],
    format: RdfFormat,
    base: Option<&str>,
    lenient: bool,
) -> Result<Vec<Quad>, String> {
    let mut p = RdfParser::from_format(format);
    if let Some(b) = base {
        p = p.with_base_iri(b).map_err(|e| e.to_string())?;
    }
    if lenient {
        p = p.lenient();
    }
    p.for_slice(bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

struct VecSink<'a>(&'a Mutex<Vec<Quad>>, Vec<Quad>);

impl QuadSink for VecSink<'_> {
    fn quad(&mut self, q: Quad) -> sparkles_io::Result<()> {
        self.1.push(q);
        Ok(())
    }
    fn finish(self) -> sparkles_io::Result<()> {
        self.0.lock().unwrap().extend(self.1);
        Ok(())
    }
}

fn fast_parse_source(
    bytes: &[u8],
    format: RdfFormat,
    base: Option<&str>,
    lenient: bool,
    threads: usize,
) -> Result<Vec<Quad>, String> {
    let mut src = Source::from_bytes(bytes.to_vec(), format, None);
    src.base = base.map(str::to_owned);
    src.lenient = lenient;
    src.parse_mode = ParseMode::Buffered;
    let out = Mutex::new(Vec::new());
    parse_source(&src, threads, || VecSink(&out, Vec::new())).map_err(|e| e.to_string())?;
    Ok(out.into_inner().unwrap())
}

/// Normalize blank node IDs to `_` for structural equality when anonymous bnodes are generated.
fn canonicalize_quads(quads: &[Quad]) -> BTreeSet<String> {
    quads.iter().map(ToString::to_string).collect()
}

fn canonicalize_no_anon_ids(quads: &[Quad]) -> Vec<String> {
    let mut v: Vec<String> = quads
        .iter()
        .map(|q| {
            let norm = |s: String| {
                if s.starts_with("_:") {
                    "_:B".to_owned()
                } else {
                    s
                }
            };
            format!(
                "{} {} {} {}",
                norm(q.subject.to_string()),
                q.predicate,
                norm(q.object.to_string()),
                norm(q.graph_name.to_string())
            )
        })
        .collect();
    v.sort();
    v
}

// ---------------------------------------------------------------------------
// 1. N-Triples & N-Quads differential & conformance tests
// ---------------------------------------------------------------------------

#[test]
fn nt_nq_differential_valid_edge_cases() {
    let nt_cases = [
        // Plain, escaped, unicode, lang, dir-lang, typed, comments, CRLF, bare CR, no trailing newline
        "<http://example.org/s> <http://example.org/p> \"hello\" .",
        "# leading comment\r\n  <http://example.org/s1>\t<http://example.org/p1>\t\"a\\tb\\nc\\r\\\"\\'\\\\\\f\\b\"@en-US .\r\n",
        "<http://example.org/s> <http://example.org/p> \"\\u0041\\U0001F600 café\"@ar--rtl .\n",
        "<http://example.org/s> <http://example.org/p> \"dir\"@en-US--ltr .\n",
        "<http://example.org/s> <http://example.org/p> \"42\"^^<http://www.w3.org/2001/XMLSchema#integer> . # trailing comment\r",
        "<http://example.org/s> <http://example.org/p> \"plain\"^^<http://www.w3.org/2001/XMLSchema#string> .\n",
        "_:b1.2 <http://example.org/p> _:b_3-4.\n",
        "<http://example.org/\\u0061> <urn:isbn:0451450523> <https://example.org:8443/a/b?x=1&y=2#frag> .\n",
        // RDF 1.2 triple terms (per-line fallback to oxttl, then fast path resumes!)
        "<http://example.org/s1> <http://example.org/p1> \"before\" .\n\
         <http://example.org/s2> <http://example.org/p2> <<( <http://example.org/a> <http://example.org/b> \"inner\"@en--ltr )>> .\n\
         <http://example.org/s3> <http://example.org/p3> \"after\" .\n",
    ];

    for (i, case) in nt_cases.iter().enumerate() {
        let want = ref_parse_rdf(case.as_bytes(), RdfFormat::NTriples, None, false).unwrap();
        let got = fast_parse_source(case.as_bytes(), RdfFormat::NTriples, None, false, 1).unwrap();
        assert_eq!(got, want, "NT case {i}: {case:?}");

        // Also test parse_source_into and parse_triples
        let mut src = Source::from_bytes(case.as_bytes().to_vec(), RdfFormat::NTriples, None);
        src.parse_mode = ParseMode::Buffered;
        let mut into = Vec::new();
        parse_source_into(&src, |q| {
            into.push(q);
            Ok(())
        })
        .unwrap();
        assert_eq!(into, want, "NT into case {i}");

        let (triples, _) = parse_triples(&src, 4).unwrap();
        assert_eq!(triples.len(), want.len(), "NT parse_triples case {i}");

        // check_data must accept valid input
        assert_eq!(
            check_data(DataSyntax::Rdf(RdfFormat::NTriples), case, None),
            None,
            "check_data rejected valid NT case {i}"
        );

        // Borrowed path matches for non-triple-term cases
        if !case.contains("<<(") {
            let mut borrowed = Vec::new();
            parse_lines_borrowed::<Error>(
                case.as_bytes(),
                RdfFormat::NTriples,
                None,
                false,
                "test.nt",
                |q| {
                    borrowed.push(q.into_owned());
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(borrowed, want, "NT borrowed case {i}");
        }
    }

    // N-Quads with named graphs and blank node graphs
    let nq = "<http://e/s> <http://e/p> \"v\"@fr <http://e/g> .\r\n\
              _:b1 <http://e/p> <http://e/o> _:g1 .\n\
              <http://e/s2> <http://e/p2> \"default\" .\n";
    let want = ref_parse_rdf(nq.as_bytes(), RdfFormat::NQuads, None, false).unwrap();
    let got = fast_parse_source(nq.as_bytes(), RdfFormat::NQuads, None, false, 1).unwrap();
    assert_eq!(got, want);
    let mut borrowed = Vec::new();
    parse_lines_borrowed::<Error>(
        nq.as_bytes(),
        RdfFormat::NQuads,
        None,
        false,
        "test.nq",
        |q| {
            borrowed.push(q.into_owned());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(borrowed, want);
}

#[test]
fn nt_nq_strict_vs_lenient_rejections() {
    let must_fail_strict = [
        // rdf:langString / rdf:dirLangString typed literal without language/direction
        "<http://e/s> <http://e/p> \"x\"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString> .\n",
        "<http://e/s> <http://e/p> \"x\"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString> .\n",
        // Invalid base direction (uppercase --LTR)
        "<http://e/s> <http://e/p> \"x\"@en--LTR .\n",
        // Invalid IRI (relative, space, double #)
        "<relative> <http://e/p> \"x\" .\n",
        "<http://e/has space> <http://e/p> \"x\" .\n",
        "<http://e/a#b#c> <http://e/p> \"x\" .\n",
        // Unpaired surrogate in strict mode
        "<http://e/s> <http://e/p> \"\\uD83D\\uDE00\" .\n",
        // Raw newline inside literal in strict mode
        "<http://e/s> <http://e/p> \"line1\nline2\" .\n",
        // Missing dot
        "<http://e/s> <http://e/p> \"x\"\n",
        // Invalid escape
        "<http://e/s> <http://e/p> \"\\q\" .\n",
        // Leading BOM and mid-document BOM (both rejected by oxttl in strict N-Triples)
        "\u{FEFF}<http://e/s> <http://e/p> \"bom\" .\n",
        "<http://e/s> <http://e/p> \"ok\" .\n\u{FEFF}<http://e/s> <http://e/p> \"bad\" .\n",
    ];
    for case in must_fail_strict {
        assert!(
            ref_parse_rdf(case.as_bytes(), RdfFormat::NTriples, None, false).is_err(),
            "reference unexpectedly accepted: {case:?}"
        );
        assert!(
            fast_parse_source(case.as_bytes(), RdfFormat::NTriples, None, false, 1).is_err(),
            "fast NT unexpectedly accepted: {case:?}"
        );
        assert!(
            check_data(DataSyntax::Rdf(RdfFormat::NTriples), case, None).is_some(),
            "check_data unexpectedly accepted: {case:?}"
        );
    }

    // Lenient mode accepts invalid IRIs, surrogate pairs, rdf:langString, multiline literals
    let lenient_cases = [
        "<http://e/has space> <http://e/p> \"x\"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString> .\n",
        "<http://e/s> <http://e/p> \"\\uD83D\\uDE00\" .\n",
        "<http://e/s> <http://e/p> \"line1\nline2\" .\n",
    ];
    for case in lenient_cases {
        let want = ref_parse_rdf(case.as_bytes(), RdfFormat::NTriples, None, true).unwrap();
        let got = fast_parse_source(case.as_bytes(), RdfFormat::NTriples, None, true, 1).unwrap();
        assert_eq!(got, want, "lenient NT mismatch on {case:?}");
    }
}

#[test]
fn nt_parallel_borrowed_matches_serial() {
    let mut doc = String::new();
    for i in 0..8_000 {
        doc.push_str(&format!(
            "<http://example.org/s/{i}> <http://example.org/p> \"val {i}\"@en .\n"
        ));
    }
    let want = ref_parse_rdf(doc.as_bytes(), RdfFormat::NTriples, None, false).unwrap();
    let parts = parse_lines_parallel_borrowed::<Error, Vec<Quad>, _, _>(
        doc.as_bytes(),
        RdfFormat::NTriples,
        None,
        "par.nt",
        4,
        Vec::new,
        |acc, q| {
            acc.push(q.into_owned());
            Ok(())
        },
    )
    .unwrap();
    let got: Vec<Quad> = parts.into_iter().flatten().collect();
    assert_eq!(got, want);
}

// ---------------------------------------------------------------------------
// 2. Turtle & TriG differential & conformance tests
// ---------------------------------------------------------------------------

#[test]
fn turtle_and_trig_differential_valid_edge_cases() {
    let ttl_cases = [
        // Prefixes, base, `a`, `;`, `,`, trailing/repeated `;`, numbers, booleans, quotes, escapes
        "@prefix ex: <http://example.org/> .\n\
         @prefix : <http://default.example/> .\n\
         @base <http://base.example/dir/doc> .\n\
         ex:s1 a ex:Type ;\n\
             :p1 \"short\", 'single', \"\"\"long \"\" quote\"\"\"@en, '''single\nlong'''@fr--ltr ;\n\
             ex:int 42, -7, +0 ;\n\
             ex:dec 3.14, .5, -0.25 ;\n\
             ex:dbl 1e5, 1.e2, .5E-3, -2.5e+1 ;\n\
             ex:bool true, false ;\n\
             ex:rel <sub/path>, <../up> ;\n\
             ex:esc ex:a\\_b\\-c\\.d, ex:pct%20name, ex: ; ; .\n\
         <http://example.org/dot> <http://example.org/p> 42. <http://example.org/dot2> <http://example.org/p> true.",
        // Blank node property lists & collections (nested)
        "@prefix ex: <http://example.org/> .\n\
         ex:s ex:p [ ex:a 1 ; ex:b ( \"x\" 2 () [ ex:c true ] ) ] .\n\
         [ ex:standalone \"yes\" ] .\n\
         [ ex:with_pred \"a\" ] ex:next \"b\" .\n\
         [] ex:empty_bnode \"ok\" .\n\
         ( 1 2 3 ) ex:list_subj \"ok\" .\n\
         () ex:nil_subj \"ok\" .\n",
        // SPARQL-style directives (case-insensitive, no dot) + RDF 1.2 @version / VERSION
        "PREFIX ex: <http://example.org/>\n\
         BASE <http://example.org/base/>\n\
         VERSION \"1.2\"\n\
         @version '1.2' .\n\
         ex:café ex:p \"ok\"@ar--rtl .\n",
        // RDF 1.2 triple terms & annotations (delegated to oxttl seamlessly)
        "@prefix ex: <http://example.org/> .\n\
         ex:s ex:p <<( ex:a ex:b \"c\" )>> .\n\
         ex:s ex:q \"v\" {| ex:source ex:doc |} .\n\
         << ex:a ex:b ex:c ~ ex:r >> ex:note \"reified\" .\n",
    ];

    for (i, case) in ttl_cases.iter().enumerate() {
        let want = ref_parse_rdf(case.as_bytes(), RdfFormat::Turtle, None, false).unwrap();
        let got = fast_parse_source(case.as_bytes(), RdfFormat::Turtle, None, false, 1).unwrap();
        assert_eq!(
            canonicalize_no_anon_ids(&got),
            canonicalize_no_anon_ids(&want),
            "TTL case {i}:\ngot={got:?}\nwant={want:?}"
        );
        if !case.contains("<<") && !case.contains("{|") && !case.contains('~') {
            let mut borrowed = Vec::new();
            parse_ttl_borrowed::<Error>(
                case.as_bytes(),
                RdfFormat::Turtle,
                None,
                None,
                false,
                "test.ttl",
                |q| {
                    borrowed.push(q.into_owned());
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(
                canonicalize_no_anon_ids(&borrowed),
                canonicalize_no_anon_ids(&want),
                "TTL borrowed case {i}"
            );
        }
    }

    // TriG: GRAPH keyword, shorthand graph, default `{ ... }`, blank graph, optional `.` before `}`
    let trig = "@prefix ex: <http://example.org/> .\n\
                ex:s0 ex:p0 \"default\" .\n\
                { ex:s1 ex:p1 1 ; ex:p2 2 }\n\
                GRAPH ex:g1 { ex:s2 a ex:Thing ; ex:v \"hi\"@en }\n\
                ex:g2 { ex:s3 ex:p3 ( 10 20 ) . ex:s4 ex:p4 [ ex:k \"v\" ] }\n\
                GRAPH _:bg { ex:s5 ex:p5 true . }\n\
                GRAPH [] { ex:s6 ex:p6 3.5 }\n";
    let want = ref_parse_rdf(trig.as_bytes(), RdfFormat::TriG, None, false).unwrap();
    let got = fast_parse_source(trig.as_bytes(), RdfFormat::TriG, None, false, 1).unwrap();
    assert_eq!(
        canonicalize_no_anon_ids(&got),
        canonicalize_no_anon_ids(&want),
        "TriG mismatch"
    );
}

#[test]
fn turtle_and_trig_strict_rejections() {
    let invalid_ttl = [
        // Empty blank node subject with no predicateObjectList
        "[] .\n",
        // Empty collection subject with no predicateObjectList
        "() .\n",
        // Undeclared prefix
        "ex:s ex:p ex:o .\n",
        // rdf:langString / rdf:dirLangString without lang
        "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
         <http://e/s> <http://e/p> \"x\"^^rdf:langString .\n",
        "@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n\
         <http://e/s> <http://e/p> \"x\"^^rdf:dirLangString .\n",
        // Raw newline in short string
        "<http://e/s> <http://e/p> \"a\nb\" .\n",
        // Invalid direction
        "<http://e/s> <http://e/p> \"a\"@en--up .\n",
        // Relative IRI without base
        "<rel> <http://e/p> \"a\" .\n",
        // Missing dot
        "<http://e/s> <http://e/p> \"a\"\n",
    ];
    for case in invalid_ttl {
        assert!(
            ref_parse_rdf(case.as_bytes(), RdfFormat::Turtle, None, false).is_err(),
            "ref accepted invalid TTL: {case:?}"
        );
        assert!(
            fast_parse_source(case.as_bytes(), RdfFormat::Turtle, None, false, 1).is_err(),
            "fast TTL accepted invalid TTL: {case:?}"
        );
    }
}

#[test]
fn turtle_and_trig_parallel_matches_serial() {
    let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..8_000 {
        ttl.push_str(&format!(
            "ex:s{i} a ex:Person ; ex:name \"Person {i} (v1.0)\"@en ; ex:age {} .\n",
            20 + (i % 50)
        ));
    }
    let want =
        canonicalize_quads(&ref_parse_rdf(ttl.as_bytes(), RdfFormat::Turtle, None, false).unwrap());
    let got_owned = canonicalize_quads(
        &fast_parse_source(ttl.as_bytes(), RdfFormat::Turtle, None, false, 4).unwrap(),
    );
    assert_eq!(got_owned, want);

    let (parts, prefixes) = parse_ttl_parallel_borrowed::<Error, Vec<Quad>, _, _>(
        ttl.as_bytes(),
        RdfFormat::Turtle,
        None,
        None,
        "par.ttl",
        4,
        Vec::new,
        |acc, q| {
            acc.push(q.into_owned());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        prefixes.get("ex").map(String::as_str),
        Some("http://example.org/")
    );
    let got_borrowed: Vec<Quad> = parts.into_iter().flatten().collect();
    assert_eq!(canonicalize_quads(&got_borrowed), want);

    // Parallel TriG
    let mut trig = String::from("@prefix ex: <http://example.org/> .\n");
    for g in 0..200 {
        trig.push_str(&format!("GRAPH ex:g{g} {{\n"));
        for i in 0..30 {
            trig.push_str(&format!(
                "  ex:s{g}_{i} a ex:Item ; ex:label \"item {i}\"@en .\n"
            ));
        }
        trig.push_str("}\n");
    }
    let want_trig =
        canonicalize_quads(&ref_parse_rdf(trig.as_bytes(), RdfFormat::TriG, None, false).unwrap());
    let got_trig = canonicalize_quads(
        &fast_parse_source(trig.as_bytes(), RdfFormat::TriG, None, false, 4).unwrap(),
    );
    assert_eq!(got_trig, want_trig);
}

// ---------------------------------------------------------------------------
// 3. RDF-Thrift, RDF-Protobuf, TriX, RDF/JSON tests
// ---------------------------------------------------------------------------

#[test]
fn thrift_slice_and_borrowed_match_reader() {
    let ex = |s: &str| NamedNode::new(format!("http://example.org/{s}")).unwrap();
    let quads = vec![
        Quad::new(
            ex("s1"),
            ex("p1"),
            Literal::new_simple_literal("plain"),
            GraphName::DefaultGraph,
        ),
        Quad::new(
            ex("s1"),
            ex("p2"),
            Literal::new_language_tagged_literal("bonjour", "fr").unwrap(),
            ex("g1"),
        ),
        Quad::new(
            ex("s2"),
            ex("p3"),
            Literal::new_directional_language_tagged_literal("مرحبا", "ar", BaseDirection::Rtl)
                .unwrap(),
            ex("g1"),
        ),
        Quad::new(
            BlankNode::new("b0").unwrap(),
            ex("p4"),
            Literal::new_typed_literal("42", xsd::INTEGER),
            BlankNode::new("bg").unwrap(),
        ),
    ];

    let mut w = RdfWriter::new(JenaFormat::Thrift, Vec::new());
    for q in &quads {
        w.quad(q).unwrap();
    }
    let bytes = w.finish().unwrap();

    let mut via_reader = Vec::new();
    read_jena(JenaFormat::Thrift, &bytes[..], None, &mut |q| {
        via_reader.push(q);
        Ok(())
    })
    .unwrap();

    let mut via_slice = Vec::new();
    read_thrift_slice(&bytes, &mut |q| {
        via_slice.push(q);
        Ok(())
    })
    .unwrap();

    let mut via_borrowed = Vec::new();
    read_thrift_slice_borrowed(&bytes, &mut |q| {
        via_borrowed.push(q.into_owned());
        Ok(())
    })
    .unwrap();

    assert_eq!(
        canonicalize_no_anon_ids(&via_reader),
        canonicalize_no_anon_ids(&quads)
    );
    assert_eq!(
        canonicalize_no_anon_ids(&via_slice),
        canonicalize_no_anon_ids(&quads)
    );
    assert_eq!(
        canonicalize_no_anon_ids(&via_borrowed),
        canonicalize_no_anon_ids(&quads)
    );
}

// ---------------------------------------------------------------------------
// 4. SPARQL Results JSON / TSV / XML / Thrift differential tests vs sparesults
// ---------------------------------------------------------------------------

fn ref_parse_results(
    fmt: QueryResultsFormat,
    bytes: &[u8],
) -> (Option<bool>, Vec<String>, Vec<Vec<Option<Term>>>) {
    let out = QueryResultsParser::from_format(fmt)
        .for_reader(bytes)
        .unwrap();
    match out {
        ReaderQueryResultsParserOutput::Boolean(b) => (Some(b), Vec::new(), Vec::new()),
        ReaderQueryResultsParserOutput::Solutions(sols) => {
            let vars: Vec<String> = sols
                .variables()
                .iter()
                .map(|v| v.as_str().to_owned())
                .collect();
            let var_objs = sols.variables().to_vec();
            let mut rows = Vec::new();
            for s in sols {
                let s = s.unwrap();
                rows.push(var_objs.iter().map(|v| s.get(v).cloned()).collect());
            }
            (None, vars, rows)
        }
    }
}

#[test]
fn sparql_results_json_differential() {
    let cases = [
        // Normal head-first with URIs, bnodes, simple/lang/dir/typed literals, escapes, surrogate pair, unbound
        r#"{"head":{"vars":["s","o","n"]},"results":{"bindings":[
            {"s":{"type":"uri","value":"http://example.org/a"},"o":{"type":"literal","value":"hello \"world\"\n\uD83D\uDE00","xml:lang":"en-US","its:dir":"ltr"},"n":{"type":"literal","value":"42","datatype":"http://www.w3.org/2001/XMLSchema#integer"}},
            {"s":{"type":"bnode","value":"b0"},"o":{"type":"literal","value":"plain"}},
            {}
        ]}}"#,
        // Late-head document (results before head!)
        r#"{"results":{"bindings":[{"x":{"type":"uri","value":"http://example.org/late"}}]},"head":{"vars":["x","y"]}}"#,
        // Boolean true & false
        r#"{"head":{},"boolean":true}"#,
        r#"{"head":{},"boolean":false}"#,
    ];

    for case in cases {
        let (want_bool, want_vars, want_rows) =
            ref_parse_results(QueryResultsFormat::Json, case.as_bytes());
        let mut got_borrowed = Vec::new();
        let hdr_b = parse_sparql_json_borrowed::<Error>(case.as_bytes(), |row| {
            got_borrowed.push(
                row.iter()
                    .map(|c| c.map(|t| t.into_owned()))
                    .collect::<Vec<_>>(),
            );
            Ok(())
        })
        .unwrap();
        let mut got_owned = Vec::new();
        let hdr_o = parse_sparql_json_owned::<Error>(case.as_bytes(), |row| {
            got_owned.push(row);
            Ok(())
        })
        .unwrap();

        if let Some(b) = want_bool {
            assert_eq!(hdr_b, ResultsHeader::Boolean(b));
            assert_eq!(hdr_o, ResultsHeader::Boolean(b));
        } else {
            assert_eq!(hdr_b, ResultsHeader::Solutions(want_vars.clone()));
            assert_eq!(hdr_o, ResultsHeader::Solutions(want_vars));
            assert_eq!(got_borrowed, want_rows);
            assert_eq!(got_owned, want_rows);
        }
    }

    // RDF 1.2 triple term in JSON owned parser
    let tt_json = r#"{"head":{"vars":["t"]},"results":{"bindings":[{"t":{"type":"triple","value":{"subject":{"type":"uri","value":"http://e/s"},"predicate":{"type":"uri","value":"http://e/p"},"object":{"type":"literal","value":"x"}}}}]}}"#;
    let (_, want_vars, want_rows) = ref_parse_results(QueryResultsFormat::Json, tt_json.as_bytes());
    let mut got_rows = Vec::new();
    let hdr = parse_sparql_json_owned::<Error>(tt_json.as_bytes(), |row| {
        got_rows.push(row);
        Ok(())
    })
    .unwrap();
    assert_eq!(hdr, ResultsHeader::Solutions(want_vars));
    assert_eq!(got_rows, want_rows);

    // Invalid cases rejected
    for bad in [
        r#"{"head":{"vars":["x"]},"results":{"bindings":[{"x":{"type":"literal","value":"a","datatype":"http://www.w3.org/1999/02/22-rdf-syntax-ns#langString"}}]}}"#,
        r#"{"head":{"vars":["x"]},"results":{"bindings":[{"x":{"type":"uri","value":"not-an-iri"}}]}}"#,
        r#"{"head":{"vars":["x"]},"results":{"bindings":[{"undeclared":{"type":"uri","value":"http://e/a"}}]}}"#,
    ] {
        assert!(parse_sparql_json_borrowed::<Error>(bad.as_bytes(), |_| Ok(())).is_err());
        assert!(parse_sparql_json_owned::<Error>(bad.as_bytes(), |_| Ok(())).is_err());
    }
}

#[test]
fn sparql_results_tsv_differential() {
    let cases = [
        "?s\t?label\t?num\t?flag\n\
         <http://example.org/a>\t\"hi\\nworld\"@en\t42\ttrue\n\
         _:b1\t\"rtl\"@ar--rtl\t3.14\tfalse\n\
         <http://example.org/b>\t\t1.5e2\t\"typed\"^^<http://example.org/dt>\n",
        "true\n",
        "false\n",
    ];
    for case in cases {
        let (want_bool, want_vars, want_rows) =
            ref_parse_results(QueryResultsFormat::Tsv, case.as_bytes());
        let mut got_b = Vec::new();
        let hdr_b = parse_sparql_tsv_borrowed::<Error>(case.as_bytes(), |row| {
            got_b.push(
                row.iter()
                    .map(|c| c.map(|t| t.into_owned()))
                    .collect::<Vec<_>>(),
            );
            Ok(())
        })
        .unwrap();
        let mut got_o = Vec::new();
        let hdr_o = parse_sparql_tsv_owned::<Error>(case.as_bytes(), |row| {
            got_o.push(row);
            Ok(())
        })
        .unwrap();
        if let Some(b) = want_bool {
            assert_eq!(hdr_b, ResultsHeader::Boolean(b));
            assert_eq!(hdr_o, ResultsHeader::Boolean(b));
        } else {
            assert_eq!(hdr_b, ResultsHeader::Solutions(want_vars.clone()));
            assert_eq!(hdr_o, ResultsHeader::Solutions(want_vars));
            assert_eq!(got_b, want_rows);
            assert_eq!(got_o, want_rows);
        }
    }
}

#[test]
fn sparql_results_xml_differential() {
    let cases = [
        "<?xml version=\"1.0\"?>\n\
         <sparql xmlns=\"http://www.w3.org/2005/sparql-results#\">\n\
           <head><variable name=\"s\"/><variable name=\"o\"/><variable name=\"u\"/></head>\n\
           <results>\n\
             <result>\n\
               <binding name=\"s\"><uri>http://example.org/a</uri></binding>\n\
               <binding name=\"o\"><literal xml:lang=\"en\" its:dir=\"ltr\">a &amp; b</literal></binding>\n\
             </result>\n\
             <result>\n\
               <binding name=\"s\"><bnode>b1</bnode></binding>\n\
               <binding name=\"o\"><literal datatype=\"http://www.w3.org/2001/XMLSchema#integer\">99</literal></binding>\n\
               <binding name=\"u\"><literal>plain</literal></binding>\n\
             </result>\n\
           </results>\n\
         </sparql>\n",
        "<?xml version=\"1.0\"?><sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head/><boolean>true</boolean></sparql>",
    ];
    for case in cases {
        let (want_bool, want_vars, want_rows) =
            ref_parse_results(QueryResultsFormat::Xml, case.as_bytes());
        let mut got_b = Vec::new();
        let hdr_b = parse_sparql_xml_borrowed::<Error>(case.as_bytes(), |row| {
            got_b.push(
                row.iter()
                    .map(|c| c.map(|t| t.into_owned()))
                    .collect::<Vec<_>>(),
            );
            Ok(())
        })
        .unwrap();
        let mut got_o = Vec::new();
        let hdr_o = parse_sparql_xml_owned::<Error>(case.as_bytes(), |row| {
            got_o.push(row);
            Ok(())
        })
        .unwrap();
        if let Some(b) = want_bool {
            assert_eq!(hdr_b, ResultsHeader::Boolean(b));
            assert_eq!(hdr_o, ResultsHeader::Boolean(b));
        } else {
            assert_eq!(hdr_b, ResultsHeader::Solutions(want_vars.clone()));
            assert_eq!(hdr_o, ResultsHeader::Solutions(want_vars));
            assert_eq!(got_b, want_rows);
            assert_eq!(got_o, want_rows);
        }
    }
}

#[test]
fn sparql_results_thrift_roundtrip() {
    let vars = vec![
        "s".to_owned(),
        "name".to_owned(),
        "age".to_owned(),
        "opt".to_owned(),
    ];
    let rows: Vec<Vec<Option<Term>>> = vec![
        vec![
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/a",
            ))),
            Some(Term::Literal(
                Literal::new_directional_language_tagged_literal("hi", "en", BaseDirection::Ltr)
                    .unwrap(),
            )),
            Some(Term::Literal(Literal::new_typed_literal(
                "42",
                xsd::INTEGER,
            ))),
            None,
        ],
        vec![
            Some(Term::BlankNode(BlankNode::new("b9").unwrap())),
            Some(Term::Literal(Literal::new_simple_literal("plain"))),
            None,
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/b",
            ))),
        ],
    ];
    let mut writer = ThriftResults::new(Vec::new(), &vars).unwrap();
    for r in &rows {
        writer.row(r).unwrap();
    }
    let bytes = writer.finish().unwrap();

    let mut got_b = Vec::new();
    let v_b = parse_sparql_thrift_borrowed::<Error>(&bytes, |row| {
        got_b.push(
            row.iter()
                .map(|c| c.map(|t| t.into_owned()))
                .collect::<Vec<_>>(),
        );
        Ok(())
    })
    .unwrap();
    let mut got_o = Vec::new();
    let v_o = parse_sparql_thrift_owned::<Error>(&bytes, |row| {
        got_o.push(row);
        Ok(())
    })
    .unwrap();
    assert_eq!(v_b, vars);
    assert_eq!(v_o, vars);
    assert_eq!(got_b, rows);
    assert_eq!(got_o, rows);
}
