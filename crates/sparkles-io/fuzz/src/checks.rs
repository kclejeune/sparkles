//! What the decoders of `sparkles-io` promise on any input, shared by the fuzz targets and by
//! `tests/decoder_corpus.rs`, which includes this file.
//!
//! Each check returns the reason of a refusal and panics when a promise is broken.

use oxrdf::{Quad, Term};
use sparkles_io::jena_formats::{
    self, DecodeError, JenaFormat, RdfWriter, read_thrift_slice, read_thrift_slice_borrowed,
};
use sparkles_io::nesting::{MAX_ELEMENTS, MAX_JSON_LD, MAX_TRIPLE_TERMS, Scanner, Syntax};
use sparkles_io::sparql_results as results;
use sparkles_io::{Error, trix};

pub type Checked = Result<(), String>;

/// RDF Thrift. The reader of a stream and the reader of a slice agree.
pub fn thrift(data: &[u8]) -> Checked {
    let streamed = jena(JenaFormat::Thrift, data);
    let mut quads = Vec::new();
    let sliced = read_thrift_slice(data, &mut |q| {
        quads.push(q);
        Ok(())
    });
    match (&streamed, sliced) {
        (Ok(streamed), Ok(())) => assert_eq!(unlabelled(streamed), unlabelled(&quads)),
        (Err(_), Err(_)) => {}
        (streamed, sliced) => panic!("streamed: {streamed:?}, from a slice: {sliced:?}"),
    }
    let mut borrowed = 0;
    let answer = read_thrift_slice_borrowed(data, &mut |_| {
        borrowed += 1;
        Ok(())
    });
    if answer.is_ok() && streamed.is_ok() {
        assert_eq!(borrowed, quads.len());
    }
    again(JenaFormat::Thrift, &streamed?)
}

/// Statements as text without the labels of their blank nodes, which each reader makes up.
fn unlabelled(quads: &[Quad]) -> Vec<String> {
    let quad = |q: &Quad| {
        let text = q.to_string();
        let mut parts = text.split("_:");
        let mut out = parts.next().unwrap_or_default().to_string();
        for part in parts {
            out.push_str("_:");
            out.push_str(part.trim_start_matches(|c: char| c.is_ascii_alphanumeric()));
        }
        out
    };
    quads.iter().map(quad).collect()
}

/// RDF Protobuf.
pub fn protobuf(data: &[u8]) -> Checked {
    again(JenaFormat::Protobuf, &jena(JenaFormat::Protobuf, data)?)
}

/// RDF/JSON.
pub fn rdf_json(data: &[u8]) -> Checked {
    again(JenaFormat::RdfJson, &jena(JenaFormat::RdfJson, data)?)
}

/// TriX. What the writer accepts reads back.
pub fn trix(data: &[u8]) -> Checked {
    let read = |data: &[u8]| -> Result<Vec<Quad>, String> {
        let mut quads = Vec::new();
        trix::parse::<Error>(data, Some("http://example.org/"), |q| {
            quads.push(q);
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        Ok(quads)
    };
    let quads = read(data)?;
    let mut w = trix::TrixWriter::new(Vec::new());
    if quads.iter().all(|q| w.quad(q).is_ok())
        && let Ok(bytes) = w.finish()
    {
        let again = read(&bytes).expect("the output of the TriX writer parses");
        assert_eq!(again.len(), quads.len());
    }
    Ok(())
}

fn jena(format: JenaFormat, data: &[u8]) -> Result<Vec<Quad>, String> {
    let mut quads = Vec::new();
    jena_formats::read(format, data, Some("http://example.org/"), &mut |q| {
        quads.push(q);
        Ok(())
    })
    .map_err(|DecodeError(e)| e)?;
    Ok(quads)
}

/// What a writer makes of decoded statements decodes again.
fn again(format: JenaFormat, quads: &[Quad]) -> Checked {
    let mut w = RdfWriter::new(format, Vec::new());
    if quads.iter().all(|q| w.quad(q).is_ok())
        && let Ok(bytes) = w.finish()
    {
        let read = jena(format, &bytes).expect("the output of the writer decodes");
        // RDF/JSON groups statements by subject and predicate and drops repeats
        if format != JenaFormat::RdfJson {
            assert_eq!(read.len(), quads.len());
        }
    }
    Ok(())
}

/// The nesting guard. The first byte picks the syntax, the second the size of a read, which
/// must not change the answer.
pub fn nesting(data: &[u8]) -> Checked {
    let [syntax, step, data @ ..] = data else {
        return Err("no header".into());
    };
    let (syntax, max) = match syntax % 3 {
        0 => (Syntax::Turtle, MAX_TRIPLE_TERMS),
        1 => (Syntax::Json, MAX_JSON_LD),
        _ => (Syntax::Xml, MAX_ELEMENTS),
    };
    let whole = Scanner::new(syntax, max).feed(data);
    let mut scanner = Scanner::new(syntax, max);
    let parts = data
        .chunks(usize::from(*step).max(1))
        .try_for_each(|part| scanner.feed(part));
    assert_eq!(whole, parts, "reads of {step} bytes change the answer");
    whole.map_err(|max| format!("nested deeper than {max} levels"))
}

/// SPARQL results. The first byte picks JSON, TSV, XML or Thrift. The borrowing readers
/// refuse some documents that the owning ones accept, but never the reverse.
pub fn sparql_results(data: &[u8]) -> Checked {
    let Some((format, data)) = data.split_first() else {
        return Err("no header".into());
    };
    /// The rows of both readers, and their two answers.
    macro_rules! both {
        ($borrowed:ident, $owned:ident) => {{
            let mut left: Vec<Vec<Option<Term>>> = Vec::new();
            let borrowed = results::$borrowed::<Error>(data, |row| {
                left.push(row.iter().map(|c| c.map(|c| c.into_owned())).collect());
                Ok(())
            });
            let mut right: Vec<Vec<Option<Term>>> = Vec::new();
            let owned = results::$owned::<Error>(data, |row| {
                right.push(row);
                Ok(())
            });
            if let Ok(header) = borrowed {
                let owned = owned.as_ref().expect("the owning reader accepts it too");
                assert_eq!(header, *owned);
                assert_eq!(left, right);
            }
            owned.map(drop).map_err(|e| e.to_string())
        }};
    }
    match format % 4 {
        0 => both!(parse_sparql_json_borrowed, parse_sparql_json_owned),
        1 => both!(parse_sparql_tsv_borrowed, parse_sparql_tsv_owned),
        2 => both!(parse_sparql_xml_borrowed, parse_sparql_xml_owned),
        _ => both!(parse_sparql_thrift_borrowed, parse_sparql_thrift_owned),
    }
}
