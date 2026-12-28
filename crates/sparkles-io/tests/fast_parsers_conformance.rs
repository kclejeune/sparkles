//! Differential & W3C RDF 1.1 / 1.2 conformance tests comparing every fast-path parser
//! in `sparkles-io` against the reference parsers (`oxrdfio`/`oxttl` and `sparesults`).

use oxrdf::dataset::CanonicalizationAlgorithm;
use oxrdf::vocab::xsd;
use oxrdf::{
    BaseDirection, BlankNode, Dataset, GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term,
    Triple,
};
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
use std::collections::{BTreeMap, BTreeSet};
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

fn fast_parse_source_with_prefixes(
    bytes: &[u8],
    format: RdfFormat,
    base: Option<&str>,
    lenient: bool,
    threads: usize,
) -> Result<(Vec<Quad>, BTreeMap<String, String>), String> {
    let mut src = Source::from_bytes(bytes.to_vec(), format, None);
    src.base = base.map(str::to_owned);
    src.lenient = lenient;
    src.parse_mode = ParseMode::Buffered;
    let out = Mutex::new(Vec::new());
    let prefixes =
        parse_source(&src, threads, || VecSink(&out, Vec::new())).map_err(|e| e.to_string())?;
    Ok((out.into_inner().unwrap(), prefixes))
}

fn fast_parse_source(
    bytes: &[u8],
    format: RdfFormat,
    base: Option<&str>,
    lenient: bool,
    threads: usize,
) -> Result<Vec<Quad>, String> {
    fast_parse_source_with_prefixes(bytes, format, base, lenient, threads).map(|(q, _)| q)
}

/// Exact quad-set equality preserving explicit blank-node identifiers verbatim.
fn canonicalize_quads(quads: &[Quad]) -> BTreeSet<String> {
    quads.iter().map(ToString::to_string).collect()
}

/// Exact RDF dataset isomorphism check via `oxrdf::Dataset::canonicalize` (distinguishes
/// blank-node structure without collapsing distinct blank nodes together).
fn assert_datasets_isomorphic(got: &[Quad], want: &[Quad], context: &str) {
    assert_eq!(got.len(), want.len(), "{context}: quad count mismatch");
    let mut ds_got: Dataset = got.iter().map(Quad::as_ref).collect();
    let mut ds_want: Dataset = want.iter().map(Quad::as_ref).collect();
    ds_got.canonicalize(CanonicalizationAlgorithm::Unstable);
    ds_want.canonicalize(CanonicalizationAlgorithm::Unstable);
    assert_eq!(
        ds_got, ds_want,
        "{context}: datasets are not isomorphic\ngot={got:?}\nwant={want:?}"
    );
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
        assert_datasets_isomorphic(&got, &want, &format!("TTL case {i}"));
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
            assert_datasets_isomorphic(&borrowed, &want, &format!("TTL borrowed case {i}"));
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
    assert_datasets_isomorphic(&got, &want, "TriG");
    // Explicit blank-node graph label `_:bg` must be preserved verbatim.
    assert!(
        got.iter()
            .any(|q| q.graph_name == GraphName::BlankNode(BlankNode::new("bg").unwrap())),
        "explicit blank node graph label _:bg was not preserved"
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
    // Strictly > 2 MiB so `parse_source` exercises its multi-worker parallel Turtle path
    // (`PARALLEL_MIN_CHUNK = 1 MiB` -> >= 2 workers).
    let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..32_000 {
        ttl.push_str(&format!(
            "ex:s{i} a ex:Person ; ex:name \"Person {i} (v1.0)\"@en ; ex:age {} .\n",
            20 + (i % 50)
        ));
    }
    assert!(
        ttl.len() > 2 * 1024 * 1024,
        "parallel TTL fixture must exceed 2 MiB (got {} B)",
        ttl.len()
    );
    let want =
        canonicalize_quads(&ref_parse_rdf(ttl.as_bytes(), RdfFormat::Turtle, None, false).unwrap());
    let (got_owned_raw, owned_prefixes) =
        fast_parse_source_with_prefixes(ttl.as_bytes(), RdfFormat::Turtle, None, false, 4).unwrap();
    assert_eq!(canonicalize_quads(&got_owned_raw), want);
    assert_eq!(
        owned_prefixes.get("ex").map(String::as_str),
        Some("http://example.org/")
    );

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

    // Parallel TriG strictly > 2 MiB
    let mut trig = String::from("@prefix ex: <http://example.org/> .\n");
    for g in 0..600 {
        trig.push_str(&format!("GRAPH ex:g{g} {{\n"));
        for i in 0..70 {
            trig.push_str(&format!(
                "  ex:s{g}_{i} a ex:Item ; ex:label \"item {i} in graph {g}\"@en .\n"
            ));
        }
        trig.push_str("}\n");
    }
    assert!(
        trig.len() > 2 * 1024 * 1024,
        "parallel TriG fixture must exceed 2 MiB (got {} B)",
        trig.len()
    );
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

    assert_datasets_isomorphic(&via_reader, &quads, "thrift reader");
    assert_datasets_isomorphic(&via_slice, &quads, "thrift slice");
    assert_datasets_isomorphic(&via_borrowed, &quads, "thrift borrowed");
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

// ---------------------------------------------------------------------------
// 5. Astra r1 regression tests (Findings 1–10)
// ---------------------------------------------------------------------------

#[test]
fn finding1_parallel_turtle_mid_document_prefix_redefinitions() {
    // Build > 2 MiB fixtures so the multi-worker parallel path (>= 2 workers) would activate
    // if the splitter failed to detect mid-document directives.
    let mut prefix_block = String::new();
    for i in 0..20_000 {
        prefix_block.push_str(&format!(
            "e:s{i} e:p \"padding value for parallel threshold {i}\" .\n"
        ));
    }

    let cases: [(&str, &str, &str); 4] = [
        (
            "dot_immediately_before_at_prefix",
            "e:mid e:p e:o .@prefix e: <urn:new1:> .\n",
            "urn:new1:",
        ),
        (
            "sparql_prefix_followed_by_hash_comment",
            "e:mid e:p e:o .\nPREFIX#comment\n e: <urn:new2:>\n",
            "urn:new2:",
        ),
        (
            "iri_dot_immediately_before_sparql_prefix",
            "<urn:s> <urn:p> <urn:o>.PREFIX e: <urn:new3:>\n",
            "urn:new3:",
        ),
        (
            "sparql_version_comment_and_prefix_redef",
            "e:mid e:p e:o .VERSION#c\n \"1.2\"\nPREFIX #c\n e: <urn:new4:>\n",
            "urn:new4:",
        ),
    ];

    for (label, mid_directive, expected_ns) in cases {
        let mut doc = String::with_capacity(prefix_block.len() * 2 + 256);
        doc.push_str("@prefix e: <urn:old:> .\n");
        doc.push_str(&prefix_block);
        doc.push_str(mid_directive);
        doc.push_str(&prefix_block);
        assert!(
            doc.len() > 2 * 1024 * 1024,
            "{label}: fixture must exceed 2 MiB (got {} B)",
            doc.len()
        );

        let want = ref_parse_rdf(doc.as_bytes(), RdfFormat::Turtle, None, false).unwrap();
        let want_set = canonicalize_quads(&want);

        let (got_owned, prefixes_owned) =
            fast_parse_source_with_prefixes(doc.as_bytes(), RdfFormat::Turtle, None, false, 4)
                .unwrap();
        assert_eq!(
            canonicalize_quads(&got_owned),
            want_set,
            "{label}: owned quads mismatch"
        );
        assert_eq!(
            prefixes_owned.get("e").map(String::as_str),
            Some(expected_ns),
            "{label}: owned final prefix map stale"
        );

        let (parts, prefixes_borrowed) = parse_ttl_parallel_borrowed::<Error, Vec<Quad>, _, _>(
            doc.as_bytes(),
            RdfFormat::Turtle,
            None,
            None,
            "redef.ttl",
            4,
            Vec::new,
            |acc, q| {
                acc.push(q.into_owned());
                Ok(())
            },
        )
        .unwrap();
        let got_borrowed: Vec<Quad> = parts.into_iter().flatten().collect();
        assert_eq!(
            canonicalize_quads(&got_borrowed),
            want_set,
            "{label}: borrowed quads mismatch"
        );
        assert_eq!(
            prefixes_borrowed.get("e").map(String::as_str),
            Some(expected_ns),
            "{label}: borrowed final prefix map stale"
        );
    }
}

#[test]
fn finding2_turtle_prefix_expansion_invalid_strict_iri() {
    // Trailing ':' on authority (`http://example.org:`) + non-numeric local name `abc` produces
    // an invalid port (`http://example.org:abc`), which MUST be rejected in strict mode.
    let bad = "@prefix e: <http://example.org:> .\ne:abc <urn:p> <urn:o> .\n";
    assert!(ref_parse_rdf(bad.as_bytes(), RdfFormat::Turtle, None, false).is_err());
    assert!(fast_parse_source(bad.as_bytes(), RdfFormat::Turtle, None, false, 1).is_err());
    assert!(
        parse_ttl_borrowed::<Error>(
            bad.as_bytes(),
            RdfFormat::Turtle,
            None,
            None,
            false,
            "t",
            |_| { Ok(()) }
        )
        .is_err()
    );

    // Valid trailing-colon namespaces outside authority (`urn:` and path-after-`/`) still work.
    let good = "@prefix u: <urn:isbn:> .\n\
                @prefix p: <http://example.org/ns:> .\n\
                u:0451450523 p:rel p:val .\n";
    let want = ref_parse_rdf(good.as_bytes(), RdfFormat::Turtle, None, false).unwrap();
    let got = fast_parse_source(good.as_bytes(), RdfFormat::Turtle, None, false, 1).unwrap();
    assert_eq!(got, want);
}

#[test]
fn finding3_turtle_literal_whitespace_and_comments_before_lang_and_datatype() {
    let doc = "@prefix ex: <http://example.org/> .\n\
               <urn:s> <urn:p1> \"hello\" @en .\n\
               <urn:s> <urn:p2> \"world\" # comment before lang\n  @en-US--ltr .\n\
               <urn:s> <urn:p3> \"42\" ^^ <urn:datatype> .\n\
               <urn:s> <urn:p4> \"99\" # c1\n  ^^ # c2\n  ex:customDt .\n\
               <urn:s> <urn:p5> '''multi\nline'''\t^^\t<http://www.w3.org/2001/XMLSchema#string> .\n";
    let want = ref_parse_rdf(doc.as_bytes(), RdfFormat::Turtle, None, false).unwrap();
    let got = fast_parse_source(doc.as_bytes(), RdfFormat::Turtle, None, false, 1).unwrap();
    assert_eq!(got, want);

    let mut borrowed = Vec::new();
    parse_ttl_borrowed::<Error>(
        doc.as_bytes(),
        RdfFormat::Turtle,
        None,
        None,
        false,
        "ws.ttl",
        |q| {
            borrowed.push(q.into_owned());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(borrowed, want);
}

#[test]
fn finding4_turtle_borrowed_accepts_tilde_iris_and_quoted_rdf12_tokens() {
    // Ordinary RDF 1.1 document with '~' in IRIs and '<<' / '{|' / '~' in strings & comments.
    let doc = "# comment with << and {| and ~\n\
               @prefix ex: <https://example.org/~alice/> .\n\
               <https://example.org/~alice> ex:p \"ordinary << text {| with ~ chars\" .\n\
               ex:item ex:note '''long string with <<( a b c )>> and {| x y |}'''@en .\n";
    let want = ref_parse_rdf(doc.as_bytes(), RdfFormat::Turtle, None, false).unwrap();
    let got_owned = fast_parse_source(doc.as_bytes(), RdfFormat::Turtle, None, false, 1).unwrap();
    assert_eq!(got_owned, want);

    let mut got_borrowed = Vec::new();
    parse_ttl_borrowed::<Error>(
        doc.as_bytes(),
        RdfFormat::Turtle,
        None,
        None,
        false,
        "tilde.ttl",
        |q| {
            got_borrowed.push(q.into_owned());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(got_borrowed, want);

    // Actual RDF 1.2 tokens outside strings/IRIs/comments still return Unsupported on borrowed.
    let rdf12_cases = [
        "<urn:s> <urn:p> <<( <urn:a> <urn:b> <urn:c> )>> .\n",
        "<< <urn:a> <urn:b> <urn:c> >> <urn:p> <urn:o> .\n",
        "<urn:s> <urn:p> <urn:o> {| <urn:a> <urn:b> |} .\n",
        "<urn:s> <urn:p> <urn:o> ~ <urn:r> .\n",
    ];
    for case in rdf12_cases {
        let err = parse_ttl_borrowed::<Error>(
            case.as_bytes(),
            RdfFormat::Turtle,
            None,
            None,
            false,
            "rdf12.ttl",
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Unsupported(_)),
            "expected Unsupported for {case:?}, got {err:?}"
        );
    }
}

#[test]
fn finding5_turtle_lenient_without_base_matches_oxttl() {
    let cases = [
        "<http://example.org/has space> <urn:p> \"x\" .\n",
        "@prefix e: <http://example.org/has space/> .\ne:abc <urn:p> <http://example.org/a b> .\n",
        "<relative/iri with space> <urn:p> \"y\" .\n",
    ];
    for case in cases {
        let want = ref_parse_rdf(case.as_bytes(), RdfFormat::Turtle, None, true).unwrap();
        let got_owned =
            fast_parse_source(case.as_bytes(), RdfFormat::Turtle, None, true, 1).unwrap();
        assert_eq!(got_owned, want, "lenient owned mismatch on {case:?}");

        let mut got_borrowed = Vec::new();
        parse_ttl_borrowed::<Error>(
            case.as_bytes(),
            RdfFormat::Turtle,
            None,
            None,
            true,
            "lenient.ttl",
            |q| {
                got_borrowed.push(q.into_owned());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(got_borrowed, want, "lenient borrowed mismatch on {case:?}");
    }
}

#[test]
fn finding6_sparql_tsv_unbound_empty_lines_and_column_validation() {
    let valid_cases: &[&[u8]] = &[
        b"?x\n\n<urn:a>\n",
        b"?x\n\n",
        b"?x\n",
        b"\n\n",
        b"?x\t?y\n\t\n<urn:a>\t\n",
        b"?x\n   \n<urn:a>",
    ];
    for &case in valid_cases {
        let (_, want_vars, want_rows) = ref_parse_results(QueryResultsFormat::Tsv, case);
        let mut got_b = Vec::new();
        let hdr_b = parse_sparql_tsv_borrowed::<Error>(case, |row| {
            got_b.push(
                row.iter()
                    .map(|c| c.map(|t| t.into_owned()))
                    .collect::<Vec<_>>(),
            );
            Ok(())
        })
        .unwrap();
        let mut got_o = Vec::new();
        let hdr_o = parse_sparql_tsv_owned::<Error>(case, |row| {
            got_o.push(row);
            Ok(())
        })
        .unwrap();
        assert_eq!(hdr_b, ResultsHeader::Solutions(want_vars.clone()));
        assert_eq!(hdr_o, ResultsHeader::Solutions(want_vars));
        assert_eq!(
            got_b,
            want_rows,
            "TSV borrowed mismatch on {:?}",
            std::str::from_utf8(case)
        );
        assert_eq!(
            got_o,
            want_rows,
            "TSV owned mismatch on {:?}",
            std::str::from_utf8(case)
        );
    }

    // Owned TSV triple-term path with an unbound blank line before the triple-term row.
    let tt_tsv = b"?x\n\n<<( <urn:a> <urn:b> <urn:c> )>>\n";
    let (_, want_vars, want_rows) = ref_parse_results(QueryResultsFormat::Tsv, tt_tsv);
    let mut got_tt = Vec::new();
    let hdr_tt = parse_sparql_tsv_owned::<Error>(tt_tsv, |row| {
        got_tt.push(row);
        Ok(())
    })
    .unwrap();
    assert_eq!(hdr_tt, ResultsHeader::Solutions(want_vars));
    assert_eq!(got_tt, want_rows);

    // Multi-column empty line or extra column on 0-column table must fail (matching sparesults).
    for bad in [b"?x\t?y\n\n".as_slice(), b"\n<urn:a>\n".as_slice()] {
        assert!(parse_sparql_tsv_borrowed::<Error>(bad, |_| Ok(())).is_err());
        assert!(parse_sparql_tsv_owned::<Error>(bad, |_| Ok(())).is_err());
    }
}

#[test]
fn finding7_sparql_xml_rejects_truncated_and_trailing_documents() {
    let truncated = [
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head/><results><result>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head><variable name=\"x\"/></head><results><result/>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head/><results/>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head/><boolean>true</boolean>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head/><results/></sparql><extra/>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head><variable name=\"t\"/></head><results><result><binding name=\"t\"><triple><subject><uri>urn:a</uri></subject>",
    ];
    for doc in truncated {
        assert!(
            parse_sparql_xml_borrowed::<Error>(doc.as_bytes(), |_| Ok(())).is_err(),
            "borrowed XML accepted truncated doc: {doc}"
        );
        assert!(
            parse_sparql_xml_owned::<Error>(doc.as_bytes(), |_| Ok(())).is_err(),
            "owned XML accepted truncated doc: {doc}"
        );
    }
}

#[test]
fn finding8_sparql_json_and_xml_bnode_identity_and_contradictory_literals() {
    // Distinct blank node identities `"a"` vs `"_:a"` must NOT be merged.
    let bnode_json = r#"{"head":{"vars":["x","y"]},"results":{"bindings":[
        {"x":{"type":"bnode","value":"a"},"y":{"type":"bnode","value":"_:a"}}
    ]}}"#;
    let (_, _, want_json) = ref_parse_results(QueryResultsFormat::Json, bnode_json.as_bytes());
    assert_ne!(want_json[0][0], want_json[0][1]);
    let mut got_jb = Vec::new();
    parse_sparql_json_borrowed::<Error>(bnode_json.as_bytes(), |r| {
        got_jb.push(
            r.iter()
                .map(|c| c.map(|t| t.into_owned()))
                .collect::<Vec<_>>(),
        );
        Ok(())
    })
    .unwrap();
    let mut got_jo = Vec::new();
    parse_sparql_json_owned::<Error>(bnode_json.as_bytes(), |r| {
        got_jo.push(r);
        Ok(())
    })
    .unwrap();
    assert_eq!(got_jb, want_json);
    assert_eq!(got_jo, want_json);

    let bnode_xml = "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\">\
                     <head><variable name=\"x\"/><variable name=\"y\"/></head>\
                     <results><result>\
                       <binding name=\"x\"><bnode>a</bnode></binding>\
                       <binding name=\"y\"><bnode>_:a</bnode></binding>\
                     </result></results></sparql>";
    let (_, _, want_xml) = ref_parse_results(QueryResultsFormat::Xml, bnode_xml.as_bytes());
    assert_ne!(want_xml[0][0], want_xml[0][1]);
    let mut got_xb = Vec::new();
    parse_sparql_xml_borrowed::<Error>(bnode_xml.as_bytes(), |r| {
        got_xb.push(
            r.iter()
                .map(|c| c.map(|t| t.into_owned()))
                .collect::<Vec<_>>(),
        );
        Ok(())
    })
    .unwrap();
    let mut got_xo = Vec::new();
    parse_sparql_xml_owned::<Error>(bnode_xml.as_bytes(), |r| {
        got_xo.push(r);
        Ok(())
    })
    .unwrap();
    assert_eq!(got_xb, want_xml);
    assert_eq!(got_xo, want_xml);

    // Contradictory literal metadata MUST be rejected in JSON and XML.
    let bad_json_cases = [
        r#"{"head":{"vars":["x"]},"results":{"bindings":[{"x":{"type":"literal","value":"hello","xml:lang":"en","datatype":"urn:other"}}]}}"#,
        r#"{"head":{"vars":["x"]},"results":{"bindings":[{"x":{"type":"literal","value":"hello","xml:lang":"en","datatype":"http://www.w3.org/2001/XMLSchema#string"}}]}}"#,
        r#"{"head":{"vars":["x"]},"results":{"bindings":[{"x":{"type":"literal","value":"hello","xml:lang":"en","its:dir":"ltr","datatype":"http://www.w3.org/1999/02/22-rdf-syntax-ns#langString"}}]}}"#,
        r#"{"head":{"vars":["x"]},"results":{"bindings":[{"x":{"type":"literal","value":"hello","xml:lang":"en","datatype":"http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString"}}]}}"#,
    ];
    for bad in bad_json_cases {
        assert!(parse_sparql_json_borrowed::<Error>(bad.as_bytes(), |_| Ok(())).is_err());
        assert!(parse_sparql_json_owned::<Error>(bad.as_bytes(), |_| Ok(())).is_err());
    }

    let bad_xml_cases = [
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head><variable name=\"x\"/></head><results><result><binding name=\"x\"><literal xml:lang=\"en\" datatype=\"urn:other\">hello</literal></binding></result></results></sparql>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head><variable name=\"x\"/></head><results><result><binding name=\"x\"><literal xml:lang=\"en\" its:dir=\"ltr\" datatype=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#langString\">hello</literal></binding></result></results></sparql>",
    ];
    for bad in bad_xml_cases {
        assert!(parse_sparql_xml_borrowed::<Error>(bad.as_bytes(), |_| Ok(())).is_err());
        assert!(parse_sparql_xml_owned::<Error>(bad.as_bytes(), |_| Ok(())).is_err());
    }

    // Compatible lang + rdf:langString and lang + dir + rdf:dirLangString succeed.
    let ok_json = r#"{"head":{"vars":["a","b"]},"results":{"bindings":[{
        "a":{"type":"literal","value":"hi","xml:lang":"en","datatype":"http://www.w3.org/1999/02/22-rdf-syntax-ns#langString"},
        "b":{"type":"literal","value":"hi","xml:lang":"ar","its:dir":"rtl","datatype":"http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString"}
    }]}}"#;
    let (_, _, want_ok) = ref_parse_results(QueryResultsFormat::Json, ok_json.as_bytes());
    let mut got_ok = Vec::new();
    parse_sparql_json_owned::<Error>(ok_json.as_bytes(), |r| {
        got_ok.push(r);
        Ok(())
    })
    .unwrap();
    assert_eq!(got_ok, want_ok);
}

#[test]
fn finding9_sparql_xml_and_thrift_owned_triple_terms_roundtrip() {
    // 1. Owned SPARQL XML with nested <triple> term, differential vs sparesults.
    let xml = "<?xml version=\"1.0\"?>\n\
               <sparql xmlns=\"http://www.w3.org/2005/sparql-results#\">\n\
                 <head><variable name=\"t\"/><variable name=\"x\"/></head>\n\
                 <results>\n\
                   <result>\n\
                     <binding name=\"t\">\n\
                       <triple>\n\
                         <subject><uri>http://example.org/s</uri></subject>\n\
                         <predicate><uri>http://example.org/p</uri></predicate>\n\
                         <object>\n\
                           <triple>\n\
                             <subject><bnode>b1</bnode></subject>\n\
                             <predicate><uri>http://example.org/q</uri></predicate>\n\
                             <object><literal xml:lang=\"en\" its:dir=\"ltr\">nested</literal></object>\n\
                           </triple>\n\
                         </object>\n\
                       </triple>\n\
                     </binding>\n\
                     <binding name=\"x\"><literal>ok</literal></binding>\n\
                   </result>\n\
                 </results>\n\
               </sparql>\n";
    let (_, want_vars, want_rows) = ref_parse_results(QueryResultsFormat::Xml, xml.as_bytes());
    let mut got_xml = Vec::new();
    let hdr = parse_sparql_xml_owned::<Error>(xml.as_bytes(), |r| {
        got_xml.push(r);
        Ok(())
    })
    .unwrap();
    assert_eq!(hdr, ResultsHeader::Solutions(want_vars));
    assert_eq!(got_xml, want_rows);

    // Borrowed XML explicitly reports Unsupported on <triple>.
    let err = parse_sparql_xml_borrowed::<Error>(xml.as_bytes(), |_| Ok(())).unwrap_err();
    assert!(matches!(err, Error::Unsupported(_)));

    // 2. Owned SPARQL Thrift round-trip with ThriftResults::row writing nested Term::Triple.
    let inner = Triple::new(
        NamedOrBlankNode::BlankNode(BlankNode::new("b1").unwrap()),
        NamedNode::new_unchecked("http://example.org/q"),
        Term::Literal(
            Literal::new_directional_language_tagged_literal("nested", "en", BaseDirection::Ltr)
                .unwrap(),
        ),
    );
    let outer = Triple::new(
        NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("http://example.org/s")),
        NamedNode::new_unchecked("http://example.org/p"),
        Term::Triple(Box::new(inner)),
    );
    let vars = vec!["t".to_owned(), "opt".to_owned()];
    let rows = vec![
        vec![Some(Term::Triple(Box::new(outer))), None],
        vec![
            None,
            Some(Term::NamedNode(NamedNode::new_unchecked(
                "http://example.org/done",
            ))),
        ],
    ];
    let mut writer = ThriftResults::new(Vec::new(), &vars).unwrap();
    for r in &rows {
        writer.row(r).unwrap();
    }
    let bytes = writer.finish().unwrap();

    let mut got_thrift = Vec::new();
    let got_vars = parse_sparql_thrift_owned::<Error>(&bytes, |r| {
        got_thrift.push(r);
        Ok(())
    })
    .unwrap();
    assert_eq!(got_vars, vars);
    assert_eq!(got_thrift, rows);

    // Borrowed Thrift explicitly reports Unsupported on field 9 (RDF_Triple).
    let err = parse_sparql_thrift_borrowed::<Error>(&bytes, |_| Ok(())).unwrap_err();
    assert!(matches!(err, Error::Unsupported(_)));
}

#[test]
fn finding10_nt_fallback_diagnostics_preserve_document_line_numbers() {
    let cases = [
        (
            "lf",
            "<http://example.org/s1> <http://example.org/p1> \"ok\" .\n\
             # comment on line 2\n\
             <http://example.org/s3> <http://example.org/p3> \"missing dot\"\n",
        ),
        (
            "crlf",
            "<http://example.org/s1> <http://example.org/p1> \"ok\" .\r\n\
             <http://example.org/s2> <http://example.org/p2> \"ok2\" .\r\n\
             <http://example.org/s3> <http://example.org/p3> \"missing dot\"\r\n",
        ),
    ];

    for (label, doc) in cases {
        let issue = check_data(DataSyntax::Rdf(RdfFormat::NTriples), doc, None)
            .expect("expected syntax issue on line 3");
        assert_eq!(issue.line, Some(3), "{label}: check_data line mismatch");
        assert!(
            issue.message.contains("line 3"),
            "{label}: check_data message should report line 3, got: {}",
            issue.message
        );

        let err_owned =
            fast_parse_source(doc.as_bytes(), RdfFormat::NTriples, None, false, 1).unwrap_err();
        assert!(
            err_owned.contains("line 3"),
            "{label}: owned NT error should report line 3, got: {err_owned}"
        );

        let err_borrowed = parse_lines_borrowed::<Error>(
            doc.as_bytes(),
            RdfFormat::NTriples,
            None,
            false,
            "lines.nt",
            |_| Ok(()),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err_borrowed.contains("line 3"),
            "{label}: borrowed NT error should report line 3, got: {err_borrowed}"
        );
    }
}

// ---------------------------------------------------------------------------
// 6. Astra r2 regression tests (Findings 1–6)
// ---------------------------------------------------------------------------

#[test]
fn r2_finding1_parallel_turtle_directive_after_lang_tag() {
    let mut block = String::new();
    for i in 0..20_000 {
        block.push_str(&format!(
            "e:s{i} e:p \"padding literal for parallel split threshold {i}\"@en .\n"
        ));
    }
    let mut doc = String::with_capacity(block.len() * 2 + 256);
    doc.push_str("@prefix e: <urn:old:> .\n");
    doc.push_str(&block);
    // Statement-ending `.` immediately after `@en` followed immediately by `PREFIX`.
    doc.push_str("e:mid e:p \"hello\"@en.PREFIX e: <urn:new-after-lang:>\n");
    doc.push_str(&block);
    assert!(doc.len() > 2 * 1024 * 1024);

    let want =
        canonicalize_quads(&ref_parse_rdf(doc.as_bytes(), RdfFormat::Turtle, None, false).unwrap());

    let (got_owned, prefixes_owned) =
        fast_parse_source_with_prefixes(doc.as_bytes(), RdfFormat::Turtle, None, false, 4).unwrap();
    assert_eq!(canonicalize_quads(&got_owned), want);
    assert_eq!(
        prefixes_owned.get("e").map(String::as_str),
        Some("urn:new-after-lang:")
    );

    let (parts, prefixes_borrowed) = parse_ttl_parallel_borrowed::<Error, Vec<Quad>, _, _>(
        doc.as_bytes(),
        RdfFormat::Turtle,
        None,
        None,
        "after-lang.ttl",
        4,
        Vec::new,
        |acc, q| {
            acc.push(q.into_owned());
            Ok(())
        },
    )
    .unwrap();
    let got_borrowed: Vec<Quad> = parts.into_iter().flatten().collect();
    assert_eq!(canonicalize_quads(&got_borrowed), want);
    assert_eq!(
        prefixes_borrowed.get("e").map(String::as_str),
        Some("urn:new-after-lang:")
    );
}

#[test]
fn r2_finding2_parallel_turtle_escaped_prefixed_name_not_split() {
    // Every statement uses valid PN_LOCAL_ESC escaped delimiters `\)` and `\'` right before `.`
    // inside prefixed names so any chunk boundary target lands near an escaped delimiter + dot.
    let mut doc = String::from("@prefix ex: <http://example.org/> .\n");
    for i in 0..70_000 {
        doc.push_str(&format!("ex:a\\).b{i} ex:p\\'.q ex:m\\).n{i} .\n"));
    }
    assert!(
        doc.len() > 2 * 1024 * 1024,
        "fixture len={} must exceed 2 MiB parallel chunk threshold",
        doc.len()
    );

    let want =
        canonicalize_quads(&ref_parse_rdf(doc.as_bytes(), RdfFormat::Turtle, None, false).unwrap());
    let got_owned = fast_parse_source(doc.as_bytes(), RdfFormat::Turtle, None, false, 4).unwrap();
    assert_eq!(canonicalize_quads(&got_owned), want);

    let (parts, _) = parse_ttl_parallel_borrowed::<Error, Vec<Quad>, _, _>(
        doc.as_bytes(),
        RdfFormat::Turtle,
        None,
        None,
        "escaped-pn.ttl",
        4,
        Vec::new,
        |acc, q| {
            acc.push(q.into_owned());
            Ok(())
        },
    )
    .unwrap();
    let got_borrowed: Vec<Quad> = parts.into_iter().flatten().collect();
    assert_eq!(canonicalize_quads(&got_borrowed), want);
}

#[test]
fn r2_finding3_parallel_nt_and_bare_cr_diagnostics() {
    // 1. Parallel N-Triples (> 2 MiB, >= 2 workers) with syntax error on known line in chunk 2+.
    let mut doc = String::new();
    let valid_lines = 30_000u64;
    for i in 0..valid_lines {
        doc.push_str(&format!(
            "<http://example.org/subject/{i}> <http://example.org/predicate> \"padding payload value {i}\" .\n"
        ));
    }
    let err_line = valid_lines + 1;
    doc.push_str("<http://example.org/bad> <http://example.org/p> \"missing dot\"\n");
    for i in valid_lines..valid_lines + 5_000 {
        doc.push_str(&format!(
            "<http://example.org/subject/{i}> <http://example.org/predicate> \"trailing payload value {i}\" .\n"
        ));
    }
    assert!(doc.len() > 2 * 1024 * 1024);
    let expected = format!("line {err_line}");

    let err_owned =
        fast_parse_source(doc.as_bytes(), RdfFormat::NTriples, None, false, 4).unwrap_err();
    assert!(
        err_owned.contains(&expected),
        "parallel parse_source error should report {expected}, got: {err_owned}"
    );

    let mut src = Source::from_bytes(doc.as_bytes().to_vec(), RdfFormat::NTriples, None);
    src.parse_mode = ParseMode::Buffered;
    let err_triples = parse_triples(&src, 4).unwrap_err().to_string();
    assert!(
        err_triples.contains(&expected),
        "parallel parse_triples error should report {expected}, got: {err_triples}"
    );

    let err_borrowed = parse_lines_parallel_borrowed::<Error, (), _, _>(
        doc.as_bytes(),
        RdfFormat::NTriples,
        None,
        "par-err.nt",
        4,
        || (),
        |_, _| Ok(()),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err_borrowed.contains(&expected),
        "parallel borrowed NT error should report {expected}, got: {err_borrowed}"
    );

    // 2. Bare-CR line endings preserve exact line numbers in check_data, owned, and borrowed.
    let cr_doc = "<http://example.org/s1> <http://example.org/p1> \"ok\" .\r\
                  <http://example.org/s2> <http://example.org/p2> \"ok2\" .\r\
                  <http://example.org/s3> <http://example.org/p3> \"missing dot\"\r";
    let issue = check_data(DataSyntax::Rdf(RdfFormat::NTriples), cr_doc, None)
        .expect("expected syntax issue on bare-CR line 3");
    assert_eq!(issue.line, Some(3));
    assert!(
        issue.message.contains("line 3"),
        "bare-CR check_data should report line 3, got: {}",
        issue.message
    );
    let cr_owned =
        fast_parse_source(cr_doc.as_bytes(), RdfFormat::NTriples, None, false, 1).unwrap_err();
    assert!(
        cr_owned.contains("line 3"),
        "bare-CR owned NT should report line 3, got: {cr_owned}"
    );
    let cr_borrowed = parse_lines_borrowed::<Error>(
        cr_doc.as_bytes(),
        RdfFormat::NTriples,
        None,
        false,
        "cr.nt",
        |_| Ok(()),
    )
    .unwrap_err()
    .to_string();
    assert!(
        cr_borrowed.contains("line 3"),
        "bare-CR borrowed NT should report line 3, got: {cr_borrowed}"
    );
}

#[test]
fn r2_finding4_zero_column_tsv_rejects_tab_lines() {
    for bad in [
        b"\n\t\n".as_slice(),
        b"\n\t\t\n".as_slice(),
        b"\n \t \n".as_slice(),
        b"\r\n\t\r\n".as_slice(),
    ] {
        // Confirm sparesults rejects these too.
        let ref_err = match QueryResultsParser::from_format(QueryResultsFormat::Tsv).for_reader(bad)
        {
            Err(_) => true,
            Ok(ReaderQueryResultsParserOutput::Solutions(sols)) => {
                sols.collect::<Result<Vec<_>, _>>().is_err()
            }
            Ok(ReaderQueryResultsParserOutput::Boolean(_)) => false,
        };
        assert!(
            ref_err,
            "sparesults unexpectedly accepted {:?}",
            std::str::from_utf8(bad)
        );
        assert!(
            parse_sparql_tsv_borrowed::<Error>(bad, |_| Ok(())).is_err(),
            "borrowed TSV accepted {:?}",
            std::str::from_utf8(bad)
        );
        assert!(
            parse_sparql_tsv_owned::<Error>(bad, |_| Ok(())).is_err(),
            "owned TSV accepted {:?}",
            std::str::from_utf8(bad)
        );
    }
}

#[test]
fn r2_finding5_xml_closing_tag_qname_must_match_opening() {
    let mismatched = [
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head/><results/></bad:sparql>",
        "<srx:sparql xmlns:srx=\"http://www.w3.org/2005/sparql-results#\"><srx:head/><srx:results/></sparql>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head><variable name=\"x\"/></bad:head><results/></sparql>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head><variable name=\"x\"/></head><results><result><binding name=\"x\"><uri>urn:a</uri></bad:binding></result></results></sparql>",
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head><variable name=\"t\"/></head><results><result><binding name=\"t\"><triple><subject><uri>urn:a</uri></subject><predicate><uri>urn:b</uri></predicate><object><uri>urn:c</uri></object></bad:triple></binding></result></results></sparql>",
    ];
    for doc in mismatched {
        assert!(
            parse_sparql_xml_borrowed::<Error>(doc.as_bytes(), |_| Ok(())).is_err(),
            "borrowed XML accepted mismatched QName closing tag: {doc}"
        );
        assert!(
            parse_sparql_xml_owned::<Error>(doc.as_bytes(), |_| Ok(())).is_err(),
            "owned XML accepted mismatched QName closing tag: {doc}"
        );
    }

    // Consistently prefixed QNames still succeed.
    let prefixed_ok = "<srx:sparql xmlns:srx=\"http://www.w3.org/2005/sparql-results#\">\
                       <srx:head><srx:variable name=\"x\"/></srx:head>\
                       <srx:results><srx:result>\
                         <srx:binding name=\"x\"><srx:uri>http://example.org/a</srx:uri></srx:binding>\
                       </srx:result></srx:results></srx:sparql>";
    let mut rows_b = Vec::new();
    parse_sparql_xml_borrowed::<Error>(prefixed_ok.as_bytes(), |r| {
        rows_b.push(
            r.iter()
                .map(|c| c.map(|t| t.into_owned()))
                .collect::<Vec<_>>(),
        );
        Ok(())
    })
    .unwrap();
    let mut rows_o = Vec::new();
    parse_sparql_xml_owned::<Error>(prefixed_ok.as_bytes(), |r| {
        rows_o.push(r);
        Ok(())
    })
    .unwrap();
    let expected = vec![vec![Some(Term::NamedNode(NamedNode::new_unchecked(
        "http://example.org/a",
    )))]];
    assert_eq!(rows_b, expected);
    assert_eq!(rows_o, expected);
}

#[test]
fn r2_finding6_thrift_decimal_scale_and_triple_nesting_bounds() {
    // Helper to encode Thrift Compact varint & zigzag directly for a single-column SPARQL
    // Thrift result containing one RDF_Decimal term (field 12: field 1=i64 value, field 2=i32 scale).
    fn push_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }
    fn push_zigzag(out: &mut Vec<u8>, v: i64) {
        let z = ((v << 1) ^ (v >> 63)) as u64;
        push_varint(out, z);
    }
    fn make_thrift_decimal_row(value: i64, scale: i64) -> Vec<u8> {
        let mut b = Vec::new();
        // RDF_VarTuple: field 1 (LIST=9), 1 element of STRUCT=12: RDF_VAR { field 1 (BIN=8) "x" }
        b.push((1 << 4) | 9);
        b.push((1 << 4) | 12);
        b.push((1 << 4) | 8);
        push_varint(&mut b, 1);
        b.push(b'x');
        b.push(0); // end RDF_VAR
        b.push(0); // end RDF_VarTuple
        // RDF_DataTuple: field 1 (LIST=9), 1 element of STRUCT=12: RDF_Term { field 12 (STRUCT=12): RDF_Decimal }
        b.push((1 << 4) | 9);
        b.push((1 << 4) | 12);
        b.push((12 << 4) | 12); // field 12 (valDecimal), struct
        b.push((1 << 4) | 6); // field 1 (i64 value)
        push_zigzag(&mut b, value);
        b.push((1 << 4) | 5); // delta +1 -> field 2 (i32 scale)
        push_zigzag(&mut b, scale);
        b.push(0); // end RDF_Decimal
        b.push(0); // end RDF_Term
        b.push(0); // end RDF_DataTuple
        b
    }

    // Valid scales including exact boundaries ±1000 succeed.
    for (val, scale, expected_lex) in [
        (12345, 2, "123.45"),
        (-5, 3, "-0.005"),
        (42, -2, "4200"),
        (42, 0, "42"),
        (0, 0, "0"),
        (0, 2, "0.00"),
        (0, -1000, "0"),
        (i64::MIN, 0, "-9223372036854775808"),
    ] {
        let bytes = make_thrift_decimal_row(val, scale);
        let mut rows = Vec::new();
        parse_sparql_thrift_owned::<Error>(&bytes, |r| {
            rows.push(r);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            rows,
            vec![vec![Some(Term::Literal(Literal::new_typed_literal(
                expected_lex,
                xsd::DECIMAL
            )))]]
        );
        let mut borrowed: Vec<Vec<Option<Term>>> = Vec::new();
        parse_sparql_thrift_borrowed::<Error>(&bytes, |r| {
            borrowed.push(r.iter().map(|c| c.map(|c| c.into_owned())).collect());
            Ok(())
        })
        .unwrap();
        assert_eq!(borrowed, rows);
    }
    for boundary in [-1000, 1000] {
        let bytes = make_thrift_decimal_row(1, boundary);
        assert!(
            parse_sparql_thrift_owned::<Error>(&bytes, |_| Ok(())).is_ok(),
            "scale {boundary} within ±1000 should succeed"
        );
    }

    // Out-of-range scales including 4294967296 (which would wrap to 0 under `as i32`) MUST fail.
    for bad_scale in [
        1001i64,
        -1001i64,
        4_294_967_296i64,
        -4_294_967_296i64,
        i64::MAX,
    ] {
        let bytes = make_thrift_decimal_row(1, bad_scale);
        assert!(
            parse_sparql_thrift_owned::<Error>(&bytes, |_| Ok(())).is_err(),
            "scale {bad_scale} should have been rejected"
        );
        let e = parse_sparql_thrift_borrowed::<Error>(&bytes, |_| Ok(())).unwrap_err();
        assert!(e.to_string().contains("decimal scale"), "{e}");
    }

    // The tenth byte of a varint holds one bit, and its other bits are refused.
    let valid = make_thrift_decimal_row(i64::MIN, 0);
    let at = valid.windows(2).position(|w| w == [0xff, 1]).unwrap() + 1;
    for last in [2, 0x7f, 0x80, 0x81, 0xff] {
        let mut bytes = valid.clone();
        bytes[at] = last;
        let owned = parse_sparql_thrift_owned::<Error>(&bytes, |_| Ok(())).unwrap_err();
        let borrowed = parse_sparql_thrift_borrowed::<Error>(&bytes, |_| Ok(())).unwrap_err();
        for e in [owned, borrowed] {
            assert!(e.to_string().contains("malformed varint"), "{last:#x}: {e}");
        }
    }

    // Deeply nested triple terms beyond MAX_TRIPLE_DEPTH (64) rejected cleanly in XML & Thrift.
    let depth = 66usize;
    let mut xml = String::from(
        "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\">\
         <head><variable name=\"t\"/></head><results><result><binding name=\"t\">",
    );
    for _ in 0..depth {
        xml.push_str("<triple><subject><uri>urn:s</uri></subject><predicate><uri>urn:p</uri></predicate><object>");
    }
    xml.push_str("<uri>urn:leaf</uri>");
    for _ in 0..depth {
        xml.push_str("</object></triple>");
    }
    xml.push_str("</binding></result></results></sparql>");
    assert!(
        parse_sparql_xml_owned::<Error>(xml.as_bytes(), |_| Ok(())).is_err(),
        "over-nested XML <triple> must be rejected"
    );

    let mut nested_term = Term::NamedNode(NamedNode::new_unchecked("urn:leaf"));
    for _ in 0..depth {
        nested_term = Term::Triple(Box::new(Triple::new(
            NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("urn:s")),
            NamedNode::new_unchecked("urn:p"),
            nested_term,
        )));
    }
    let vars = vec!["t".to_owned()];
    let mut tw = ThriftResults::new(Vec::new(), &vars).unwrap();
    tw.row(&[Some(nested_term)]).unwrap();
    let thrift_nested = tw.finish().unwrap();
    assert!(
        parse_sparql_thrift_owned::<Error>(&thrift_nested, |_| Ok(())).is_err(),
        "over-nested Thrift RDF_Triple must be rejected"
    );
}
