//! The loader's parse of an RDF/XML document in pieces (`rdfxml_split`) gives what the
//! parse of the whole document gives: its quads, its prefixes, its first error and its
//! entity expansion budget.

use super::*;
use crate::nesting::{MAX_ELEMENTS, MAX_ENTITY_BYTES, MAX_ENTITY_EXPANSION};
use oxrdf::dataset::CanonicalizationAlgorithm;

/// A document of `n` groups of children that depends on everything a piece takes from
/// the document around it: the entities, namespaces, base and language of the root, and
/// blank node labels that children in other pieces share.
fn document(n: usize) -> String {
    let mut d = String::from(
        r#"<?xml version="1.0"?>
<!DOCTYPE rdf:RDF [
  <!ENTITY obo "http://purl.obolibrary.org/obo/">
  <!ENTITY go "&obo;GO_">
]>
<rdf:RDF xmlns="http://ex.org/#" xmlns:obo="&obo;" xml:base="http://ex.org/base/doc" xml:lang="en"
     xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
     xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#">
"#,
    );
    for i in 0..n {
        let next = (i + n / 2) % n;
        d.push_str(&format!(
            r##"  <rdfs:Class rdf:about="&go;{i}" rdfs:comment="attribute {i}">
    <rdfs:label>inherited {i}</rdfs:label>
    <rdfs:label xml:lang="fr">propre {i}</rdfs:label>
    <obo:part rdf:nodeID="n{next}"/>
    <member rdf:parseType="Resource"><obo:of rdf:resource="#r{i}"/></member>
    <list rdf:parseType="Collection"><rdf:Description rdf:about="a{i}"/><rdf:Description rdf:nodeID="n{i}"/></list>
    <text rdf:parseType="Literal"><b>&go;{i}</b> &amp; <obo:i/></text>
  </rdfs:Class>
  <!-- <rdfs:Class> {i} -->
  <rdf:Seq rdf:nodeID="n{i}" xml:base="http://other.org/{i}/">
    <rdf:li rdf:resource="x"/><rdf:li>y</rdf:li>
    <q:p xmlns:q="http://q.org/{i}#" xmlns:obo="http://shadow.org/"><obo:Thing rdf:about="z"/></q:p>
  </rdf:Seq>
"##
        ));
    }
    d.push_str("</rdf:RDF>\n");
    d
}

struct Collect<'a>(&'a Mutex<Vec<Quad>>, Vec<Quad>, &'a AtomicUsize);

impl QuadSink for Collect<'_> {
    fn quad(&mut self, q: Quad) -> Result<()> {
        self.1.push(q);
        Ok(())
    }

    fn finish(self) -> Result<()> {
        self.2.fetch_add(1, Ordering::Relaxed);
        self.0.lock().extend(self.1);
        Ok(())
    }
}

/// The sorted quads with canonical blank node labels, the prefixes and the number of
/// sinks that finished.
type Parsed = (Vec<String>, BTreeMap<String, String>, usize);

fn parse(src: &Source, threads: usize) -> Result<Parsed> {
    let (out, finished) = (Mutex::new(Vec::new()), AtomicUsize::new(0));
    let prefixes = parse_source(src, threads, || Collect(&out, Vec::new(), &finished))?;
    let quads = out.into_inner();
    let count = quads.len();
    let mut dataset: oxrdf::Dataset = quads.into_iter().collect();
    assert_eq!(dataset.len(), count, "the document repeats no quad");
    dataset.canonicalize(CanonicalizationAlgorithm::Unstable);
    let mut quads: Vec<String> = dataset.iter().map(|q| q.to_string()).collect();
    quads.sort();
    Ok((quads, prefixes, finished.into_inner()))
}

fn source(doc: &str) -> Source {
    let mut src = Source::from_bytes(doc.as_bytes().to_vec(), RdfFormat::RdfXml, None);
    src.name = "doc".into();
    src
}

fn whole(doc: &str) -> Source {
    let mut src = source(doc);
    src.parse_mode = ParseMode::Streaming;
    src
}

#[test]
fn a_document_in_pieces_gives_the_quads_of_the_whole() {
    let graph = Some(NamedNode::new("http://ex.org/g").unwrap());
    let doc = document(120);
    let mut src = whole(&doc);
    src.graph = graph.clone();
    let (quads, prefixes, sinks) = parse(&src, 8).unwrap();
    assert_eq!(sinks, 1);
    // each group gives 13 from the class, with its list and resource, and 5 from the
    // sequence
    assert_eq!(quads.len(), 120 * 18);
    assert!(quads.iter().all(|q| q.ends_with("<http://ex.org/g>")));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.rdf");
    std::fs::write(&path, &doc).unwrap();
    for threads in [1, 2, 3, 8] {
        let mut sources = Vec::new();
        for mode in [ParseMode::Auto, ParseMode::Buffered] {
            let mut bytes = source(&doc);
            bytes.parse_mode = mode;
            sources.push(bytes);
            let mut reader = Source::from_reader(Cursor::new(doc.clone()), RdfFormat::RdfXml, None);
            reader.parse_mode = mode;
            sources.push(reader);
            // below the buffering cutoff and, with none, past it
            for cutoff in [None, Some(0)] {
                let mut file = Source::from_path(&path, None).unwrap();
                file.parse_mode = mode;
                file.auto_buffer_bytes = cutoff;
                sources.push(file);
            }
        }
        for (i, mut src) in sources.into_iter().enumerate() {
            src.graph = graph.clone();
            let got = parse(&src, threads).unwrap();
            assert!(got.0 == quads, "source {i} on {threads} threads");
            assert_eq!(got.1, prefixes, "source {i} on {threads} threads");
            assert_eq!(got.2, threads, "source {i}");
        }
    }
}

#[test]
fn relative_iris_of_every_piece_resolve_against_the_sources_base() {
    let doc = document(40).replace(" xml:base=\"http://ex.org/base/doc\"", "");
    let mut one = whole(&doc);
    one.base = Some("http://given.org/dir/doc".into());
    let mut cut = source(&doc);
    cut.base = one.base.clone();
    let want = parse(&one, 1).unwrap();
    assert!(
        want.0
            .iter()
            .any(|q| q.contains("<http://given.org/dir/a7>"))
    );
    let got = parse(&cut, 4).unwrap();
    assert_eq!((got.0, got.2), (want.0, 4));
}

#[test]
fn a_lenient_document_is_parsed_whole() {
    let mut src = source(&document(40));
    src.lenient = true;
    assert_eq!(parse(&src, 4).unwrap().2, 1);
}

#[test]
fn the_error_is_the_first_of_the_document() {
    let doc = document(120);
    let depth = MAX_ELEMENTS / 2 + 1;
    let deep = format!(
        "{}{}",
        "<rdf:Seq><member>".repeat(depth),
        "</member></rdf:Seq>".repeat(depth)
    );
    let undeclared = "rdf:about=\"&go;100\" undeclared:x=\"1\"";
    let broken = [
        doc.replacen("inherited 60</rdfs:label>", "inherited 60</rdfs:labell>", 1),
        doc.replacen("&go;60\"", "&nope;60\"", 1),
        doc.replacen(
            "rdf:about=\"&go;60\"",
            "rdf:about=\"&go;60\" rdf:nodeID=\"n\"",
            1,
        ),
        doc.replacen("<!-- <rdfs:Class> 60 -->", &deep, 1),
        // two errors, in pieces of their own
        doc.replacen("&go;20\"", "&first;20\"", 1)
            .replacen("rdf:about=\"&go;100\"", undeclared, 1),
    ];
    for (i, doc) in broken.iter().enumerate() {
        let want = parse(&whole(doc), 1).unwrap_err().to_string();
        for _ in 0..5 {
            let got = parse(&source(doc), 8).unwrap_err().to_string();
            assert_eq!(got, want, "document {i}");
        }
    }
}

/// A document of `n` children that each expand an entity of [`MAX_ENTITY_BYTES`].
fn expanding(n: usize) -> String {
    let mut d = format!(
        "<!DOCTYPE rdf:RDF [<!ENTITY e \"{}\">]>\n\
         <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:x=\"urn:x:\">",
        "e".repeat(MAX_ENTITY_BYTES)
    );
    for i in 0..n {
        d.push_str(&format!(
            "<rdf:Description rdf:about=\"urn:s{i}\"><x:p>&e;</x:p><!--{}--></rdf:Description>",
            "c".repeat(500)
        ));
    }
    d + "</rdf:RDF>"
}

#[test]
fn the_pieces_share_one_entity_budget() {
    for threads in [1, 2, 8] {
        let (quads, _, sinks) = parse(&source(&expanding(MOST)), threads).unwrap();
        assert_eq!((quads.len(), sinks), (MOST, threads));
        // one more is over, although each of the pieces is far below
        for _ in 0..5 {
            let e = parse(&source(&expanding(MOST + 1)), threads).unwrap_err();
            assert!(
                e.to_string().contains("entities of the document expand"),
                "{e}"
            );
        }
    }
}

/// The most children of [`expanding`] that are within the budget: each counts what passes
/// 256 bytes.
const MOST: usize = (MAX_ENTITY_EXPANSION - MAX_ENTITY_BYTES) / (MAX_ENTITY_BYTES - 256);

#[test]
fn a_piece_is_refused_before_it_expands_past_the_shared_budget() {
    // either half is within the budget, and the two are over it
    let n = 2 * MOST - 4;
    let doc = expanding(n);
    let src = source(&doc);
    let pieces = cut_rdfxml(&src.as_source_ref(), doc.as_bytes(), 2).unwrap();
    assert_eq!(pieces.len(), 2);
    // the values a piece expands, and whether it is refused
    let expand = |i: usize| {
        let mut values = 0;
        for t in pieces.parser(i, pieces.reader(i)) {
            match t {
                Ok(_) => values += 1,
                Err(e) => {
                    assert!(e.to_string().contains("entities of the document expand"));
                    return (values, true);
                }
            }
        }
        (values, false)
    };
    let (second, refused) = expand(1);
    assert!(!refused && !pieces.is_over_budget());
    // the first piece gets only what the second one left
    assert_eq!(expand(0), (MOST - second, true));
    assert!(pieces.is_over_budget());
    // in document order the second piece is refused instead
    pieces.restart(0);
    assert!(!pieces.is_over_budget());
    let first = n - second;
    assert_eq!(expand(0), (first, false));
    assert_eq!(expand(1), (MOST - first, true));
    // which can be told again from the second piece alone
    pieces.restart(1);
    assert_eq!(expand(1), (MOST - first, true));
}

/// The first piece waits at its first quad until the second one is done, and so has used
/// up most of the budget. The error is still the first of the document, a syntax error or
/// the budget, and the sinks get no more expanded values than the budget allows.
#[test]
fn the_budget_of_later_pieces_does_not_hide_an_earlier_error() {
    use std::sync::mpsc;

    struct Ordered<'a> {
        handed: &'a AtomicUsize,
        /// gets the number of quads of the second piece once its sink is dropped
        done: mpsc::Sender<usize>,
        wait: &'a Mutex<mpsc::Receiver<usize>>,
        /// what the first piece received
        before: &'a AtomicUsize,
        first: bool,
        quads: usize,
    }
    impl QuadSink for Ordered<'_> {
        fn quad(&mut self, q: Quad) -> Result<()> {
            if q.subject.to_string() == "<urn:s0>" {
                self.first = true;
                let quads = self
                    .wait
                    .lock()
                    .recv_timeout(std::time::Duration::from_secs(60))
                    .expect("the second piece runs beside the first");
                self.before.store(quads, Ordering::Relaxed);
            }
            self.quads += 1;
            if let oxrdf::Term::Literal(l) = &q.object {
                self.handed.fetch_add(l.value().len(), Ordering::Relaxed);
            }
            Ok(())
        }

        fn finish(self) -> Result<()> {
            Ok(())
        }
    }
    impl Drop for Ordered<'_> {
        fn drop(&mut self) {
            if !self.first && self.quads > 0 {
                let _ = self.done.send(self.quads);
            }
        }
    }

    let doc = expanding(2 * MOST - 4);
    let broken = |i: usize| {
        let child = format!("<rdf:Description rdf:about=\"urn:s{i}\">");
        assert!(doc.contains(&child));
        doc.replacen(&child, &format!("{child}<x:q>&nope;</x:q>"), 1)
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    for (doc, message, second) in [
        // in the first piece, before the document is over the budget
        (broken(MOST / 2), "nope", MOST - 4),
        // in the second piece, just before and after
        (broken(MOST), "nope", 1),
        (broken(MOST + 4), "entities of the document expand", 4),
        (doc.clone(), "entities of the document expand", MOST - 4),
    ] {
        let want = parse(&whole(&doc), 1).unwrap_err().to_string();
        assert!(want.contains(message), "{want}");
        let (handed, before) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let sinks = AtomicUsize::new(0);
        let (done, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let src = source(&doc);
        let got = pool
            .install(|| {
                parse_source(&src, 2, || {
                    sinks.fetch_add(1, Ordering::Relaxed);
                    Ordered {
                        handed: &handed,
                        done: done.clone(),
                        wait: &wait,
                        before: &before,
                        first: false,
                        quads: 0,
                    }
                })
            })
            .unwrap_err();
        assert_eq!(got.to_string(), want);
        // one for each piece, and none for the search for the first error
        assert_eq!(sinks.into_inner(), 2);
        // the second piece had handed on what it could before the first one went on
        let before = before.into_inner();
        assert!(before >= second, "{before} quads, not {second}");
        assert!(handed.into_inner() <= MAX_ENTITY_EXPANSION);
        let got = pool.install(|| parse_triples(&src, 2)).unwrap_err();
        assert_eq!(got.to_string(), want);
    }
}

/// The search asks the sink of the refused piece, which has got quads, and makes no other.
#[test]
fn a_sink_can_stop_the_search_for_the_first_error() {
    struct Stop(usize);
    impl QuadSink for Stop {
        fn quad(&mut self, _: Quad) -> Result<()> {
            self.0 += 1;
            Ok(())
        }

        fn finish(self) -> Result<()> {
            Ok(())
        }

        fn poll(&mut self) -> Result<()> {
            assert!(self.0 > 0, "a sink of the first parse");
            Err(Error::RdfParse("the sink stopped".into()))
        }
    }
    // one thread takes the pieces in order, so all of them start and the last is refused
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let src = source(&expanding(MOST + 1));
    let sinks = AtomicUsize::new(0);
    let e = pool
        .install(|| {
            parse_source(&src, 4, || {
                sinks.fetch_add(1, Ordering::Relaxed);
                Stop(0)
            })
        })
        .unwrap_err();
    assert!(e.to_string().contains("the sink stopped"), "{e}");
    assert_eq!(sinks.into_inner(), 4);
}

#[test]
fn an_id_in_a_divided_namespace_is_used_once_in_the_document() {
    let id = |doc: &str, i: usize| {
        let about = format!("rdf:about=\"&go;{i}\"");
        assert!(doc.contains(&about));
        doc.replacen(&about, "i:D=\"same\"", 1)
    };
    let doc = document(120).replacen(
        "xml:lang=\"en\"",
        "xml:lang=\"en\" xmlns:i=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#I\"",
        1,
    );
    let doc = id(&id(&doc, 10), 110);
    let want = parse(&whole(&doc), 1).unwrap_err().to_string();
    assert!(want.contains("already been used"), "{want}");
    assert_eq!(parse(&source(&doc), 8).unwrap_err().to_string(), want);
}

/// The sink of the last piece fails. The others are stopped, mostly as they read, and the
/// error reported is the one of the sink although their pieces come first.
#[test]
fn a_sink_that_fails_stops_the_other_pieces() {
    struct Slow<'a>(&'a AtomicUsize);
    impl QuadSink for Slow<'_> {
        fn quad(&mut self, q: Quad) -> Result<()> {
            if q.subject.to_string() == "<urn:s310>" {
                return Err(Error::RdfParse("the sink failed".into()));
            }
            self.0.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_millis(5));
            Ok(())
        }

        fn finish(self) -> Result<()> {
            panic!("a stopped piece finishes no sink")
        }
    }
    let n = 400;
    // more than the parser buffers, so that it reads for every child
    let padding = "c".repeat(10_000);
    let mut doc = String::from(
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:x=\"urn:x:\">",
    );
    for i in 0..n {
        doc.push_str(&format!(
            "<rdf:Description rdf:about=\"urn:s{i}\"><x:p>v</x:p><!--{padding}--></rdf:Description>"
        ));
    }
    doc.push_str("</rdf:RDF>");
    let taken = AtomicUsize::new(0);
    let src = source(&doc);
    let e = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap()
        .install(|| parse_source(&src, 4, || Slow(&taken)))
        .unwrap_err();
    assert!(e.to_string().contains("the sink failed"), "{e}");
    let taken = taken.into_inner();
    assert!(taken < n / 2, "the other pieces went on to {taken} quads");
}

/// Every path counts the stored bytes once, in several reports, whether the document is
/// cut, parsed whole from memory or streamed.
#[test]
fn on_read_counts_the_stored_bytes_of_a_document() {
    use std::sync::atomic::AtomicU64;
    struct Discard;
    impl QuadSink for Discard {
        fn quad(&mut self, _: Quad) -> Result<()> {
            Ok(())
        }

        fn finish(self) -> Result<()> {
            Ok(())
        }
    }
    // enough quads for a report in the middle of each of two pieces
    let mut doc = String::from(
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:x=\"urn:x:\">\n",
    );
    for i in 0..150_000 {
        doc.push_str(&format!(
            "<rdf:Description rdf:about=\"urn:s{i}\"><x:p>v</x:p></rdf:Description>\n"
        ));
    }
    doc.push_str("</rdf:RDF>\n<!-- the end -->\n");
    // a document with an `rdf:ID` is not cut
    let uncut = doc.replacen("rdf:about=\"urn:s7\"", "rdf:ID=\"s7\"", 1);
    assert_ne!(uncut, doc);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.rdf");
    let large = Some(1 << 30);
    for (doc, cut) in [(&doc, true), (&uncut, false)] {
        std::fs::write(&path, doc).unwrap();
        let file = || Source::from_path(&path, None).unwrap();
        // a stream is read once, so each parse has a source of its own
        let stream = || Source::from_reader(Cursor::new(doc.clone()), RdfFormat::RdfXml, None);
        for threads in [1, 2] {
            for (what, mut src, cutoff, streamed) in [
                ("bytes", source(doc), None, false),
                ("a file below the cutoff", file(), large, false),
                ("a file past the cutoff", file(), Some(0), false),
                ("a stream below the cutoff", stream(), large, false),
                ("a stream past the cutoff", stream(), Some(0), true),
            ] {
                let what = format!("{what}, cut={cut} threads={threads}");
                src.base = Some("http://ex.org/".into());
                src.auto_buffer_bytes = cutoff;
                let (read, calls) = (AtomicU64::new(0), AtomicUsize::new(0));
                let on_read = |n: u64| {
                    read.fetch_add(n, Ordering::Relaxed);
                    calls.fetch_add(1, Ordering::Relaxed);
                };
                let sinks = AtomicUsize::new(0);
                let mut input = src.as_source_ref();
                input.on_read = Some(&on_read);
                parse_source_ref::<Error, _, _>(&input, threads, || {
                    sinks.fetch_add(1, Ordering::Relaxed);
                    Discard
                })
                .unwrap();
                let pieces = if cut && !streamed { threads } else { 1 };
                assert_eq!(sinks.load(Ordering::Relaxed), pieces, "{what}");
                assert_eq!(read.load(Ordering::Relaxed), doc.len() as u64, "{what}");
                // more than the last report of each piece
                assert!(calls.load(Ordering::Relaxed) > pieces, "{what}");
            }
        }
    }
}
