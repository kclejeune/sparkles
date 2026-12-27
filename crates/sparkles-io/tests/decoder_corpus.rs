//! Replays the seeds of the fuzz targets in `fuzz/` (see its README.md), and checks the
//! nesting limits that a small seed cannot reach.

#[path = "../fuzz/src/checks.rs"]
mod checks;
#[path = "support/corpus.rs"]
mod corpus;

use corpus::{on_small_stack, replay, write_seed};
use oxrdf::{BlankNode, GraphName, Literal, NamedNode, Quad, Term, Triple};
use sparkles_io::jena_formats::{JenaFormat, RdfWriter, ThriftResults};
use std::path::{Path, PathBuf};

#[global_allocator]
static ALLOCATOR: corpus::Measured = corpus::Measured;

const POSITIONS: usize = 256;

fn seeds(target: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fuzz/seeds")
        .join(target)
}

#[test]
fn thrift_corpus() {
    replay(&seeds("io_thrift"), checks::thrift, POSITIONS);
}

#[test]
fn protobuf_corpus() {
    replay(&seeds("io_protobuf"), checks::protobuf, POSITIONS);
}

#[test]
fn trix_corpus() {
    replay(&seeds("io_trix"), checks::trix, POSITIONS);
}

#[test]
fn rdf_json_corpus() {
    replay(&seeds("io_rdf_json"), checks::rdf_json, POSITIONS);
}

#[test]
fn nesting_corpus() {
    replay(&seeds("io_nesting"), checks::nesting, POSITIONS);
}

#[test]
fn sparql_results_corpus() {
    replay(&seeds("io_results"), checks::sparql_results, POSITIONS);
}

/// Documents that nest 100,000 levels are refused, by the guard and by the decoders that
/// count their own depth, without filling the stack.
#[test]
fn deep_nesting_is_refused() {
    const DEEP: usize = 100_000;
    on_small_stack(|| {
        for (syntax, open) in [(0u8, "<<( "), (1, "{\"a\":["), (2, "<a>")] {
            let mut data = vec![syntax, 7];
            data.extend(open.repeat(DEEP).bytes());
            checks::nesting(&data).unwrap_err();
        }

        let trix = format!(
            "<TriX xmlns=\"http://www.w3.org/2004/03/trix/trix-1/\"><graph>{}",
            "<triple><uri>urn:s</uri><uri>urn:p</uri>".repeat(DEEP)
        );
        checks::trix(trix.as_bytes()).unwrap_err();

        let json = format!(
            "\u{0}{{\"head\":{{\"vars\":[\"x\"]}},\"results\":{{\"bindings\":[{{\"x\":{}",
            "{\"type\":\"triple\",\"value\":{\"subject\":".repeat(DEEP)
        );
        checks::sparql_results(json.as_bytes()).unwrap_err();
        let tsv = format!("\u{1}?x\n{}", "<<( <urn:s> <urn:p> ".repeat(DEEP));
        checks::sparql_results(tsv.as_bytes()).unwrap_err();
        let xml = format!(
            "\u{2}<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head>\
             <variable name=\"x\"/></head><results><result><binding name=\"x\">{}",
            "<triple><subject>".repeat(DEEP)
        );
        checks::sparql_results(xml.as_bytes()).unwrap_err();
        checks::rdf_json("{\"a\":[".repeat(DEEP).as_bytes()).unwrap_err();
        checks::rdf_json("[".repeat(DEEP).as_bytes()).unwrap_err();

        // A struct in a struct in a struct, with field 1 each time in the compact protocol
        // and a nested message as long as the varint claims in Protobuf.
        checks::thrift(&[0x1c; DEEP]).unwrap_err();
        let mut results = vec![3u8];
        results.extend([0x1c; DEEP]);
        checks::sparql_results(&results).unwrap_err();
        let mut message = Vec::new();
        for _ in 0..2000 {
            let mut outer = vec![0x0a];
            let mut n = message.len();
            while n >= 0x80 {
                outer.push(n as u8 | 0x80);
                n >>= 7;
            }
            outer.push(n as u8);
            outer.append(&mut message);
            message = outer;
        }
        let _ = checks::protobuf(&message);
    });
}

fn nested(levels: usize) -> Term {
    let p = NamedNode::new_unchecked("http://example.org/p");
    let mut term = Term::from(NamedNode::new_unchecked("http://example.org/o"));
    for _ in 0..levels {
        term = Triple::new(p.clone(), p.clone(), term).into();
    }
    term
}

/// Statements with every kind of term.
fn statements() -> Vec<Quad> {
    let n = |s: &str| NamedNode::new_unchecked(format!("http://example.org/{s}"));
    let xsd = |s: &str| NamedNode::new_unchecked(format!("http://www.w3.org/2001/XMLSchema#{s}"));
    let b = BlankNode::new_unchecked("b0");
    let objects: Vec<Term> = vec![
        n("o").into(),
        b.clone().into(),
        Literal::new_simple_literal("a \"quoted\"\nline <&> \u{1f980}").into(),
        Literal::new_language_tagged_literal_unchecked("chat", "fr").into(),
        Literal::new_typed_literal("42", xsd("integer")).into(),
        Literal::new_typed_literal("-3.25", xsd("decimal")).into(),
        Literal::new_typed_literal("1.0E3", xsd("double")).into(),
        Literal::new_typed_literal("2026-01-02", xsd("date")).into(),
        nested(3),
    ];
    let mut quads: Vec<Quad> = objects
        .into_iter()
        .map(|o| Quad::new(n("s"), n("p"), o, GraphName::DefaultGraph))
        .collect();
    quads.push(Quad::new(b, n("p"), n("o"), n("g")));
    quads
}

/// Writes the binary seeds with this crate's own encoders. Run it by name after changing an
/// encoder: `mbx test -p sparkles-io --test decoder_corpus -- --ignored write_seeds`.
#[test]
#[ignore = "rewrites the tracked seeds"]
fn write_seeds() {
    for (target, format) in [
        ("io_thrift", JenaFormat::Thrift),
        ("io_protobuf", JenaFormat::Protobuf),
    ] {
        let write = |quads: &[Quad]| {
            let mut w = RdfWriter::new(format, Vec::new());
            for q in quads {
                w.quad(q).unwrap();
            }
            w.finish().unwrap()
        };
        let valid = write(&statements());
        let p = NamedNode::new_unchecked("http://example.org/p");
        let deep = write(&[Quad::new(p.clone(), p, nested(80), GraphName::DefaultGraph)]);
        write_seed(&seeds(target), "valid-terms", &valid);
        write_seed(
            &seeds(target),
            "refused-truncated",
            &valid[..valid.len() - 3],
        );
        write_seed(&seeds(target), "refused-nested-triple-terms", &deep);
    }
    // field 1 of the first row, an IRI term whose string claims about 2 GiB
    write_seed(
        &seeds("io_thrift"),
        "refused-long-string",
        &[0x2c, 0x1c, 0x1c, 0x18, 0xff, 0xff, 0xff, 0xff, 0x07],
    );
    write_seed(
        &seeds("io_protobuf"),
        "refused-long-message",
        &[0xff, 0xff, 0xff, 0xff, 0x07, 0x0a],
    );

    let vars = ["x".to_string(), "y".to_string()];
    let mut w = ThriftResults::new(vec![3u8], &vars).unwrap();
    for q in statements() {
        w.row(&[Some(q.object), None]).unwrap();
    }
    let valid = w.finish().unwrap();
    let dir = seeds("io_results");
    write_seed(&dir, "valid-thrift", &valid);
    write_seed(&dir, "refused-thrift-truncated", &valid[..valid.len() - 3]);
    // a list of variables that claims 4,294,967,295 structs
    write_seed(
        &dir,
        "refused-thrift-long-list",
        &[3, 0x19, 0xfc, 0xff, 0xff, 0xff, 0xff, 0x0f],
    );
}
