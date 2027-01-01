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
        for t in pieces.fragments().for_reader(i, pieces.reader(i)) {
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
    assert!(!refused && !pieces.fragments().is_over_budget());
    // the first piece gets only what the second one left
    assert_eq!(expand(0), (MOST - second, true));
    assert!(pieces.fragments().is_over_budget());
    // in document order the second piece is refused instead
    pieces.fragments().restart(0);
    assert!(!pieces.fragments().is_over_budget());
    let first = n - second;
    assert_eq!(expand(0), (first, false));
    assert_eq!(expand(1), (MOST - first, true));
    // which can be told again from the second piece alone
    pieces.fragments().restart(1);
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
    // a document with an `rdf:ID` on its root is not cut
    let uncut = doc.replacen("xmlns:x=", "rdf:ID=\"root\" xmlns:x=", 1);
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
                let pieces = if cut { threads } else { 1 };
                let sinks = sinks.into_inner();
                // the pieces of a stream share the sinks, and one task may take them all
                assert!(
                    sinks == pieces || streamed && (1..=pieces).contains(&sinks),
                    "{what}: {sinks}"
                );
                assert_eq!(read.load(Ordering::Relaxed), doc.len() as u64, "{what}");
                // more than the last report of each piece
                assert!(calls.load(Ordering::Relaxed) > pieces, "{what}");
            }
        }
    }
}

/// A reader of `doc` that fails at its end.
struct Broken(Cursor<Vec<u8>>);

impl Read for Broken {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.read(buf)? {
            0 => Err(std::io::Error::other("the connection broke")),
            n => Ok(n),
        }
    }
}

fn stream(doc: &str) -> Source {
    let mut src = Source::from_reader(Cursor::new(doc.to_owned()), RdfFormat::RdfXml, None);
    src.name = "doc".into();
    src.auto_buffer_bytes = Some(0);
    src
}

/// What a parse gives, apart from the number of sinks.
fn outcome(src: &Source, threads: usize) -> std::result::Result<(Vec<String>, usize), String> {
    match parse(src, threads) {
        Ok((quads, prefixes, _)) => Ok((quads, prefixes.len())),
        Err(e) => Err(e.to_string()),
    }
}

/// Every parallel path gives the outcome of the whole document.
fn assert_as_whole(doc: &str, what: &str) -> std::result::Result<(Vec<String>, usize), String> {
    let want = outcome(&whole(doc), 1);
    for threads in [2, 4, 8] {
        let got = outcome(&source(doc), threads);
        assert!(
            got == want,
            "{what}, in memory on {threads}: {got:?}, not {want:?}"
        );
        let got = outcome(&stream(doc), threads);
        assert!(
            got == want,
            "{what}, streamed on {threads}: {got:?}, not {want:?}"
        );
    }
    want
}

#[test]
fn a_stream_in_pieces_gives_the_quads_of_the_whole() {
    use std::io::Write;
    let graph = Some(NamedNode::new("http://ex.org/g").unwrap());
    let doc = document(120)
        .replacen("rdf:about=\"&go;3\"", "rdf:ID=\"three\"", 1)
        .replacen("rdf:about=\"&go;90\"", "rdf:ID=\"ninety\"", 1);
    let mut src = whole(&doc);
    src.graph = graph.clone();
    let want = parse(&src, 1).unwrap();
    assert!(
        want.0
            .iter()
            .any(|q| q.contains("<http://ex.org/base/doc#ninety>"))
    );
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(doc.as_bytes()).unwrap();
    let gzip = gzip.finish().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.rdf.gz");
    std::fs::write(&path, &gzip).unwrap();
    for threads in [1, 2, 3, 8] {
        for cutoff in [0, 700, doc.len() - 1] {
            for (i, mut src) in [
                stream(&doc),
                Source::from_reader(Cursor::new(gzip.clone()), RdfFormat::RdfXml, None),
                Source::from_bytes(gzip.clone(), RdfFormat::RdfXml, None),
                Source::from_path(&path, None).unwrap(),
            ]
            .into_iter()
            .enumerate()
            {
                src.graph = graph.clone();
                src.auto_buffer_bytes = Some(cutoff);
                let got = parse(&src, threads).unwrap();
                let what = format!("source {i}, cutoff {cutoff}, {threads} threads");
                assert!(got.0 == want.0, "{what}");
                assert_eq!(got.1, want.1, "{what}");
                assert!((1..=threads).contains(&got.2), "{what}");
            }
        }
    }
}

/// The first sink waits until there is another, which a parse on one thread never makes.
#[test]
fn the_pieces_of_a_stream_are_parsed_at_the_same_time() {
    struct Meet<'a>(&'a Mutex<usize>, &'a Condvar);
    impl QuadSink for Meet<'_> {
        fn quad(&mut self, _: Quad) -> Result<()> {
            let mut sinks = self.0.lock();
            while *sinks < 2 {
                let waited = self
                    .1
                    .wait_for(&mut sinks, std::time::Duration::from_secs(60));
                assert!(!waited.timed_out(), "no other piece is parsed");
            }
            Ok(())
        }

        fn finish(self) -> Result<()> {
            Ok(())
        }
    }
    if rayon::current_num_threads() < 2 {
        return;
    }
    let (sinks, made) = (Mutex::new(0), Condvar::new());
    parse_source(&stream(&document(120)), 2, || {
        *sinks.lock() += 1;
        made.notify_all();
        Meet(&sinks, &made)
    })
    .unwrap();
    assert_eq!(sinks.into_inner(), 2);
}

/// While the first piece waits, the reader stops at the limit although the pieces after it
/// are complete.
#[test]
fn a_stream_is_read_only_as_far_as_the_limit_allows() {
    struct Counted<'a>(Cursor<Vec<u8>>, &'a AtomicUsize);
    impl Read for Counted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.fetch_add(n, Ordering::Relaxed);
            Ok(n)
        }
    }
    struct Hold<'a> {
        read: &'a AtomicUsize,
        held: &'a AtomicUsize,
    }
    impl QuadSink for Hold<'_> {
        fn quad(&mut self, q: Quad) -> Result<()> {
            if q.subject.to_string() == "<http://purl.obolibrary.org/obo/GO_0>"
                && self.held.load(Ordering::Relaxed) == 0
            {
                // until the reader has not moved for a while
                let mut last = 0;
                let mut still = 0;
                while still < 20 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    let now = self.read.load(Ordering::Relaxed);
                    still = if now == last { still + 1 } else { 0 };
                    last = now;
                }
                self.held.store(last, Ordering::Relaxed);
            }
            Ok(())
        }

        fn finish(self) -> Result<()> {
            Ok(())
        }
    }
    if rayon::current_num_threads() < 2 {
        return;
    }
    let doc = document(3000);
    let limits = rdfxml_stream::Limits {
        workers: 2,
        chunk: 32 << 10,
        in_flight: 192 << 10,
    };
    let src = source(&doc);
    let (read, held) = (AtomicUsize::new(0), AtomicUsize::new(0));
    rdfxml_stream::parse::<Error, _, _>(
        &src.as_source_ref(),
        Counted(Cursor::new(doc.clone().into_bytes()), &read),
        limits,
        || Hold {
            read: &read,
            held: &held,
        },
    )
    .unwrap();
    assert_eq!(read.into_inner(), doc.len());
    let held = held.into_inner();
    let most = rdfxml_split::MAX_HEAD + limits.in_flight;
    assert!(doc.len() > 3 * most, "{} bytes", doc.len());
    assert!((1..=most).contains(&held), "{held} bytes, not {most}");
}

#[test]
fn a_document_that_cannot_be_cut_to_its_end_is_parsed_as_the_whole() {
    let doc = document(60);
    let after = |i: usize, what: &str| {
        let comment = format!("<!-- <rdfs:Class> {i} -->");
        assert!(doc.contains(&comment));
        doc.replacen(&comment, what, 1)
    };
    // larger than any piece
    let large = format!(
        "<rdf:Description rdf:about=\"large\"><member>{}</member></rdf:Description>",
        "text ".repeat(20_000)
    );
    for (what, doc) in [
        ("a large child", after(30, &large)),
        ("a large comment", after(30, &format!("<!--{large}-->"))),
        (
            "a long end",
            format!("{doc}<!--{}-->\n", "c".repeat(100_000)),
        ),
        ("white space", after(30, &" \n".repeat(50_000))),
    ] {
        let quads = assert_as_whole(&doc, what).expect(what).0;
        assert!(quads.len() >= 60 * 18, "{what}");
    }
    // the outcome of the whole document, whether the parser refuses it or not
    for (what, doc) in [
        ("text", after(30, "text")),
        ("a CDATA section", after(30, "<![CDATA[text]]>")),
        ("an end tag", after(30, "</rdfs:Class>")),
        ("the end of the root", after(30, "</rdf:RDF>")),
        ("a cut off document", doc[..doc.len() / 2].to_owned()),
        ("no end of the root", doc.replace("</rdf:RDF>", "")),
        ("an element after the root", format!("{doc}<x/>")),
        ("another root", doc.replace("rdf:RDF", "rdf:Bag")),
        ("no root", "<?xml version=\"1.0\"?>".to_owned()),
        ("no document", String::new()),
    ] {
        let _ = assert_as_whole(&doc, what);
    }
}

/// The parser reads a document type declaration wherever it is. After the root start tag its
/// errors are those of the document, and its entities hold from there on.
#[test]
fn a_misplaced_document_type_is_read_as_in_the_whole() {
    let doc = document(60);
    let invalid = "<!DOCTYPE x [<!ENTITY bad unquoted>]>";
    let entities = "<!DOCTYPE x [<!ENTITY go \"http://late.org/\"><!ENTITY late \"&go;x\">]>";
    let after = |i: usize, what: &str| doc.replacen(&format!("<!-- <rdfs:Class> {i} -->"), what, 1);
    let inside = |i: usize, what: &str| {
        let text = format!("inherited {i}<");
        doc.replacen(&text, &format!("inherited {i}{what}<"), 1)
    };
    let end = |what: &str| doc.replacen("</rdf:RDF>", &format!("{what}</rdf:RDF>"), 1);
    for (what, doc) in [
        ("first", after(0, invalid)),
        ("between children", after(30, invalid)),
        (
            "in lower case",
            after(30, &invalid.replace("DOCTYPE", "doctype")),
        ),
        ("before the last child", after(59, invalid)),
        ("in a child", inside(30, invalid)),
        ("in the last child", inside(59, invalid)),
        ("before the end of the root", end(invalid)),
        ("after the root", format!("{doc}{invalid}")),
        (
            "long after the root",
            format!("{doc}{}{invalid}", " ".repeat(20_000)),
        ),
    ] {
        let e = assert_as_whole(&doc, what).expect_err(what);
        assert!(e.contains("should be enclosed in quotes"), "{what}: {e}");
    }
    for (what, doc, late) in [
        ("first", after(0, entities), 59),
        ("between children", after(30, entities), 29),
        ("in the last child", inside(59, entities), 0),
        ("after the root", format!("{doc}{entities}"), 0),
    ] {
        let quads = assert_as_whole(&doc, what).expect(what).0;
        let labels = quads
            .iter()
            .filter(|q| q.starts_with("<http://late.org/") && q.contains("inherited"));
        assert_eq!(labels.count(), late, "{what}");
    }
    // an earlier error comes first
    let doc = after(50, invalid).replacen("&go;20\"", "&nope;20\"", 1);
    let e = assert_as_whole(&doc, "two errors").unwrap_err();
    assert!(e.contains("nope"), "{e}");
    // the values that a late declaration adds lower the budget of what is before it
    let long = format!(
        "<!DOCTYPE x [<!ENTITY long \"{}\">]>",
        "l".repeat(MAX_ENTITY_BYTES)
    );
    for n in [MOST - 3, MOST - 2] {
        let doc = expanding(n).replacen(
            "</rdf:RDF>",
            &format!("{long}<rdf:Description rdf:about=\"urn:end\" xmlns:x=\"urn:x:\"><x:p>&e;</x:p></rdf:Description></rdf:RDF>"),
            1,
        );
        let want = assert_as_whole(&doc, "a late budget");
        assert_eq!(want.is_ok(), n < MOST - 2, "{n}");
    }
}

/// The end of a stream declares an entity, which leaves less of the budget than the pieces
/// before it have used. It is parsed after them, so that it is refused as in the whole
/// document, where a parse beside them would count its own value first.
#[test]
fn a_late_declaration_at_the_end_of_a_stream_waits_for_the_pieces_before_it() {
    struct First<'a>(&'a Mutex<bool>, &'a Condvar);
    impl QuadSink for First<'_> {
        fn quad(&mut self, q: Quad) -> Result<()> {
            let subject = q.subject.to_string();
            let mut ended = self.0.lock();
            if subject == "<urn:end>" {
                *ended = true;
                self.1.notify_all();
            } else if subject == "<urn:s0>" && !*ended {
                // time for a piece beside this one, which there is not to be
                self.1
                    .wait_for(&mut ended, std::time::Duration::from_millis(500));
            }
            Ok(())
        }

        fn finish(self) -> Result<()> {
            Ok(())
        }
    }
    let end = format!(
        "<!DOCTYPE x [<!ENTITY long \"{}\">]>\
         <rdf:Description rdf:about=\"urn:end\"><x:p>&e;</x:p></rdf:Description></rdf:RDF>",
        "l".repeat(MAX_ENTITY_BYTES)
    );
    for n in [MOST - 3, MOST - 2] {
        let doc = expanding(n).replacen("</rdf:RDF>", &end, 1);
        let want = outcome(&whole(&doc), 1);
        assert_eq!(want.is_ok(), n < MOST - 2, "{n}");
        // the second buffer has the declaration and is not full at the end of the document
        let limits = rdfxml_stream::Limits {
            workers: 2,
            chunk: 32 << 10,
            in_flight: 1 << 20,
        };
        let (ended, wake) = (Mutex::new(false), Condvar::new());
        let got = rdfxml_stream::parse::<Error, _, _>(
            &source(&doc).as_source_ref(),
            Cursor::new(doc.as_bytes()),
            limits,
            || First(&ended, &wake),
        );
        assert_eq!(got.map_err(|e| e.to_string()).err(), want.err(), "{n}");
    }
}

/// A piece fails while the reader gives nothing or next to nothing. The reader is not asked
/// again until it has a whole buffer.
#[test]
fn a_piece_that_fails_stops_a_slow_reader() {
    use std::time::{Duration, Instant};
    struct Slow<'a> {
        doc: Cursor<Vec<u8>>,
        interrupted: bool,
        /// set once the document is used up
        slow: &'a AtomicUsize,
        since: Option<Instant>,
    }
    impl Read for Slow<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.doc.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            self.slow.store(1, Ordering::Relaxed);
            let since = self.since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_secs(20) {
                return Err(std::io::Error::other("the reader was not left"));
            }
            std::thread::sleep(Duration::from_millis(1));
            if self.interrupted {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            buf[0] = b' ';
            Ok(1)
        }
    }
    /// Waits for the reader to be slow.
    struct Wait<'a> {
        slow: &'a AtomicUsize,
        fail: bool,
    }
    impl QuadSink for Wait<'_> {
        fn quad(&mut self, _: Quad) -> Result<()> {
            let since = Instant::now();
            while self.slow.load(Ordering::Relaxed) == 0 {
                assert!(since.elapsed() < Duration::from_secs(60));
                std::thread::sleep(Duration::from_millis(1));
            }
            if self.fail {
                return Err(Error::Cancelled);
            }
            Ok(())
        }

        fn finish(self) -> Result<()> {
            panic!("no sink is finished")
        }
    }
    // longer than the head, which is read before there is a piece that can fail
    let doc = document(400);
    assert!(doc.len() > rdfxml_split::MAX_HEAD);
    let doc = doc
        .replacen("inherited 0</rdfs:label>", "&nope;</rdfs:label>", 1)
        .replace("</rdf:RDF>", "");
    let src = source(&doc);
    // the reader is slow before the second buffer is full
    let limits = rdfxml_stream::Limits {
        workers: 2,
        chunk: doc.len() * 2 / 3,
        in_flight: 4 << 20,
    };
    for interrupted in [true, false] {
        for fail in [true, false] {
            let slow = AtomicUsize::new(0);
            let reader = Slow {
                doc: Cursor::new(doc.clone().into_bytes()),
                interrupted,
                slow: &slow,
                since: None,
            };
            let started = Instant::now();
            let e =
                rdfxml_stream::parse::<Error, _, _>(&src.as_source_ref(), reader, limits, || {
                    Wait { slow: &slow, fail }
                })
                .unwrap_err();
            let what = format!("interrupted={interrupted} fail={fail}: {e}");
            if fail {
                assert!(matches!(e, Error::Cancelled), "{what}");
            } else {
                assert!(e.to_string().contains("nope"), "{what}");
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        }
    }
}

/// The reader's own error comes after the errors in what it has read.
#[test]
fn an_error_of_the_reader_is_the_last_one() {
    let doc = document(60);
    let doc = &doc[..doc.len() * 3 / 4];
    let broken = doc.replacen("&go;20\"", "&nope;20\"", 1);
    for (doc, message) in [(doc, "the connection broke"), (&broken, "nope")] {
        for threads in [1, 2, 8] {
            let reader = Broken(Cursor::new(doc.as_bytes().to_vec()));
            let mut src = Source::from_reader(reader, RdfFormat::RdfXml, None);
            src.auto_buffer_bytes = Some(0);
            let e = parse(&src, threads).unwrap_err().to_string();
            assert!(e.contains(message), "{threads} threads: {e}");
        }
    }
    // and a limit on the decompressed bytes keeps its type
    for threads in [1, 2, 8] {
        let mut src = stream(doc);
        src.max_decompressed = Some(doc.len() as u64 / 2);
        let e = parse(&src, threads).unwrap_err();
        assert!(
            matches!(e, Error::DecompressedBytesExceeded { .. }),
            "{threads} threads: {e}"
        );
    }
}

#[test]
fn the_pieces_of_a_stream_share_one_entity_budget() {
    for n in [MOST, MOST + 1, 2 * MOST - 4] {
        let want = assert_as_whole(&expanding(n), "expanding");
        assert_eq!(want.is_ok(), n == MOST);
    }
}

/// The sink of a piece of a stream stops the search for the first error.
#[test]
fn a_sink_that_fails_stops_a_stream() {
    struct Fail;
    impl QuadSink for Fail {
        fn quad(&mut self, q: Quad) -> Result<()> {
            if q.to_string().contains("inherited 40") {
                return Err(Error::Cancelled);
            }
            Ok(())
        }

        fn finish(self) -> Result<()> {
            panic!("no sink is finished")
        }
    }
    for _ in 0..10 {
        let e = parse_source(&stream(&document(400)), 4, || Fail).unwrap_err();
        assert!(matches!(e, Error::Cancelled), "{e}");
    }
}

/// Documents with random errors and identifiers, of which any may come first.
#[test]
fn random_documents_have_one_outcome() {
    // a fixed sequence of numbers (the multiplier of Knuth's MMIX)
    let mut state = 7u64;
    let mut random = |below: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(state >> 33).unwrap() % below
    };
    let (mut parsed, mut repeated, mut refused) = (0, 0, 0);
    for round in 0..250 {
        let n = 20 + random(60);
        let mut doc = document(n);
        for _ in 0..random(5) {
            let i = random(n);
            let about = format!("rdf:about=\"&go;{i}\"");
            doc = doc.replacen(&about, &format!("rdf:ID=\"id{}\"", random(8)), 1);
        }
        // an identifier that a base of its own keeps apart, or that is the same after all
        for _ in 0..random(3) {
            let i = random(n);
            let base = ["http://other.org/", "http://ex.org/base/doc"][random(2)];
            doc = doc.replacen(
                &format!("rdf:resource=\"#r{i}\""),
                &format!("xml:base=\"{base}\" rdf:ID=\"id{}\"", random(8)),
                1,
            );
        }
        for _ in 0..random(3) {
            let i = random(n);
            let (from, to) = [
                (
                    format!("inherited {i}</rdfs:label>"),
                    "x</rdfs:labell>".to_owned(),
                ),
                (format!("<b>&go;{i}</b>"), format!("<b>&none{i};</b>")),
                (
                    format!("<rdf:Seq rdf:nodeID=\"n{i}\""),
                    format!("<rdf:Seq rdf:nodeID=\"{i}\""),
                ),
                (format!("<!-- <rdfs:Class> {i} -->"), "text".to_owned()),
                // an identifier right after text with an error, which comes first
                (
                    format!("<rdf:Description rdf:about=\"a{i}\"/>"),
                    format!("&none{i};<rdf:Description rdf:ID=\"id{}\"/>", random(8)),
                ),
            ][random(5)]
            .clone();
            doc = doc.replacen(&from, &to, 1);
        }
        match assert_as_whole(&doc, &format!("round {round}")) {
            Ok(_) => parsed += 1,
            Err(e) if e.contains("already been used") => repeated += 1,
            Err(_) => refused += 1,
        }
    }
    assert!(
        parsed > 10 && repeated > 10 && refused > 10,
        "{parsed} parsed, {repeated} repeated, {refused} refused"
    );
}

/// The use that comes last in the document is read first, by a piece that is complete and
/// whose sink is finished before the other use is known.
#[test]
fn an_id_that_a_complete_piece_repeats_is_found() {
    use std::sync::mpsc;
    struct Late<'a> {
        done: mpsc::Sender<()>,
        wait: &'a Mutex<mpsc::Receiver<()>>,
        last: bool,
    }
    impl QuadSink for Late<'_> {
        fn quad(&mut self, q: Quad) -> Result<()> {
            let subject = q.subject.to_string();
            if subject == "<urn:first>" {
                self.wait
                    .lock()
                    .recv_timeout(std::time::Duration::from_secs(60))
                    .expect("the other piece runs beside this one");
            }
            self.last |= subject == "<urn:last>";
            Ok(())
        }

        fn finish(self) -> Result<()> {
            Ok(())
        }
    }
    impl Drop for Late<'_> {
        fn drop(&mut self) {
            if self.last {
                let _ = self.done.send(());
            }
        }
    }
    let padding = format!("<!--{}-->", "c".repeat(600));
    let doc = format!(
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:x=\"urn:x:\" \
         xml:base=\"http://ex.org/\">\
         <rdf:Description rdf:about=\"urn:first\" x:p=\"v\"/>\
         <rdf:Description rdf:ID=\"same\" x:p=\"v\"/>{padding}\
         <rdf:Description rdf:ID=\"same\" x:p=\"w\"/>\
         <rdf:Description rdf:about=\"urn:last\" x:p=\"v\"/>{padding}</rdf:RDF>"
    );
    let want = parse(&whole(&doc), 1).unwrap_err().to_string();
    assert!(
        want.contains("<http://ex.org/#same> has already been used")
            || want.contains("http://ex.org/#same has already been used"),
        "{want}"
    );
    let src = source(&doc);
    let pieces = cut_rdfxml(&src.as_source_ref(), doc.as_bytes(), 2).unwrap();
    assert_eq!(pieces.len(), 2);
    let (done, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let e = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap()
        .install(|| {
            parse_rdfxml_pieces::<Error, _, _>(&src.as_source_ref(), &pieces, None, || Late {
                done: done.clone(),
                wait: &wait,
                last: false,
            })
        })
        .unwrap_err();
    assert_eq!(e.to_string(), want);
    assert_eq!(parse_triples(&src, 2).unwrap_err().to_string(), want);
}
