//! Differential fuzzing of the fast parsers of `sparkles-io` against their reference
//! parsers. Documents are generated from the tokens and the layouts that have caused
//! defects before, valid and subtly malformed, and some have a few bytes changed after
//! that.
//!
//! - N-Triples and N-Quads (`fast_nt`) and Turtle and TriG (`fast_ttl`) against `oxttl`,
//!   strict and lenient, whole and cut into small pieces on one and four threads. Both
//!   sides give the same dataset and prefixes, or both refuse the document, with the same
//!   line number for the line formats.
//! - SPARQL results in JSON, TSV and XML (`sparql_results`) against `sparesults`, and
//!   Thrift results by round trip and by comparing the borrowed and the owned reader.
//!
//! Each property has its own number of cases, which `PROPTEST_CASES` scales. The default
//! of proptest, 256, gives those numbers, and 2560 gives ten times as many.

use oxrdf::dataset::CanonicalizationAlgorithm;
use oxrdf::vocab::xsd;
use oxrdf::{
    BaseDirection, BlankNode, Dataset, Literal, NamedNode, NamedOrBlankNode, Quad, Term, Triple,
    Variable,
};
use oxrdfio::{RdfFormat, RdfParser};
use proptest::prelude::*;
use proptest::sample::select;
use sparesults::{QueryResultsFormat, QueryResultsParser, SliceQueryResultsParserOutput};
use sparkles_io::Error;
use sparkles_io::fast_nt::{parse_lines_borrowed, parse_lines_parallel_borrowed_in_chunks};
use sparkles_io::fast_ttl::{parse_ttl_borrowed, parse_ttl_parallel_borrowed_in_chunks};
use sparkles_io::fast_validate::BorrowedTerm;
use sparkles_io::io::{
    DataSyntax, ParseMode, QuadSink, Source, check_data, parse_source, parse_source_in_chunks,
};
use sparkles_io::jena_formats::ThriftResults;
use sparkles_io::sparql_results::{
    ResultsHeader, parse_sparql_json_borrowed, parse_sparql_json_owned,
    parse_sparql_thrift_borrowed, parse_sparql_thrift_owned, parse_sparql_tsv_borrowed,
    parse_sparql_tsv_owned, parse_sparql_xml_borrowed, parse_sparql_xml_owned,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

// ---------------------------------------------------------------------------
// Configuration and shared strategies
// ---------------------------------------------------------------------------

/// `base` cases, scaled by `PROPTEST_CASES` over proptest's default of 256.
fn cases(base: u32) -> ProptestConfig {
    let scale = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(256);
    ProptestConfig {
        cases: u32::try_from((u64::from(base) * scale / 256).max(1)).unwrap_or(u32::MAX),
        ..ProptestConfig::default()
    }
}

/// One of `good`, or rarely one of `bad`.
fn token(good: &'static [&'static str], bad: &'static [&'static str]) -> BoxedStrategy<String> {
    let owned = |s: &'static str| s.to_owned();
    if bad.is_empty() {
        return select(good).prop_map(owned).boxed();
    }
    prop_oneof![
        60 => select(good).prop_map(owned),
        1 => select(bad).prop_map(owned),
    ]
    .boxed()
}

/// A change of one place in a document.
#[derive(Clone, Debug)]
enum Edit {
    Delete(usize, usize),
    Insert(usize, &'static str),
    Repeat(usize, usize),
    Truncate(usize),
}

/// Text that has a meaning somewhere in one of the grammars.
const SPLINTERS: &[&str] = &[
    ".", "\"", "'", "<", ">", "\\", "#", "\n", "\r", "\t", " ", "@", "^^", "_:", ":", ";", ",",
    "[", "]", "(", ")", "{", "}", "<<", "~", "{|", "\"\"\"", "\\u", "\u{e9}", "\0", "-", "&", "/",
    "?", "0", "e",
];

fn edits() -> BoxedStrategy<Vec<Edit>> {
    let edit = prop_oneof![
        3 => (any::<usize>(), 1usize..4).prop_map(|(at, n)| Edit::Delete(at, n)),
        3 => (any::<usize>(), select(SPLINTERS)).prop_map(|(at, s)| Edit::Insert(at, s)),
        1 => (any::<usize>(), 1usize..12).prop_map(|(at, n)| Edit::Repeat(at, n)),
        1 => any::<usize>().prop_map(Edit::Truncate),
    ];
    prop_oneof![
        3 => Just(Vec::new()),
        2 => prop::collection::vec(edit, 1..3),
    ]
    .boxed()
}

/// `text` after `edits`, each at a character boundary.
fn edited(mut text: String, edits: &[Edit]) -> String {
    fn floor(text: &str, at: usize) -> usize {
        let mut at = at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }
    for e in edits {
        let place = |at: usize| floor(&text, at % (text.len() + 1));
        match *e {
            Edit::Delete(at, n) => {
                let at = place(at);
                let end = floor(&text, at + n).max(at);
                text.replace_range(at..end, "");
            }
            Edit::Insert(at, s) => {
                let at = place(at);
                text.insert_str(at, s);
            }
            Edit::Repeat(at, n) => {
                let at = place(at);
                let piece = text[at..floor(&text, at + n).max(at)].to_owned();
                text.insert_str(at, &piece);
            }
            Edit::Truncate(at) => {
                let at = place(at);
                text.truncate(at);
            }
        }
    }
    text
}

// ---------------------------------------------------------------------------
// Running the RDF parsers
// ---------------------------------------------------------------------------

type Prefixes = BTreeMap<String, String>;
/// The quads of each piece of a document, in the order of the document in each piece, and
/// the prefixes at its end.
type Parsed = Result<(Vec<Vec<Quad>>, Prefixes), String>;

struct Oracle {
    quads: Result<(Vec<Quad>, Prefixes), String>,
    /// Every error that `oxttl` reports when it goes on after the first one.
    errors: Vec<String>,
}

#[derive(Clone, Debug)]
struct Input {
    text: String,
    format: RdfFormat,
    lenient: bool,
    base: Option<&'static str>,
    graph: Option<NamedNode>,
    min_chunk: usize,
}

fn oracle(input: &Input) -> Oracle {
    let mut parser = RdfParser::from_format(input.format);
    if let Some(b) = input.base {
        parser = parser.with_base_iri(b).unwrap();
    }
    if let Some(g) = &input.graph {
        parser = parser.with_default_graph(g.clone());
    }
    if input.lenient {
        parser = parser.lenient();
    }
    let mut quads = Vec::new();
    let mut errors = Vec::new();
    let mut parser = parser.for_slice(input.text.as_bytes());
    for q in parser.by_ref() {
        match q {
            Ok(q) => quads.push(q),
            Err(e) => errors.push(e.to_string()),
        }
    }
    let prefixes = parser
        .prefixes()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    Oracle {
        quads: match errors.first() {
            None => Ok((quads, prefixes)),
            Some(e) => Err(e.clone()),
        },
        errors,
    }
}

/// Keeps the quads of each sink apart, since the sinks finish in any order.
struct Pieces<'a>(&'a Mutex<Vec<Vec<Quad>>>, Vec<Quad>);

impl QuadSink for Pieces<'_> {
    fn quad(&mut self, q: Quad) -> sparkles_io::Result<()> {
        self.1.push(q);
        Ok(())
    }
    fn finish(self) -> sparkles_io::Result<()> {
        self.0.lock().unwrap().push(self.1);
        Ok(())
    }
}

fn source(input: &Input) -> Source {
    let mut src = Source::from_bytes(
        input.text.clone().into_bytes(),
        input.format,
        input.graph.clone(),
    );
    src.base = input.base.map(str::to_owned);
    src.lenient = input.lenient;
    src.parse_mode = ParseMode::Buffered;
    src
}

fn owned(input: &Input, threads: usize) -> Parsed {
    let out = Mutex::new(Vec::new());
    let prefixes = parse_source_in_chunks(&source(input), threads, input.min_chunk, || {
        Pieces(&out, Vec::new())
    })
    .map_err(|e| e.to_string())?;
    Ok((out.into_inner().unwrap(), prefixes))
}

/// The first line number in a message of either parser.
fn line_of(message: &str) -> Option<u64> {
    number_after(message, "line ")
}

fn number_after(message: &str, words: &str) -> Option<u64> {
    let at = message.find(words)? + words.len();
    let digits: String = message[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

// ---------------------------------------------------------------------------
// Comparing datasets
// ---------------------------------------------------------------------------

/// Whether `got` is `want` quad for quad, with a one-to-one renaming of the blank nodes
/// that the document does not label itself.
fn same_in_order<'a>(text: &str, got: impl Iterator<Item = &'a Quad>, want: &'a [Quad]) -> bool {
    use oxrdf::{GraphNameRef, NamedOrBlankNodeRef, TermRef};
    struct Renaming<'t, 'a> {
        text: &'t str,
        to: HashMap<&'a str, &'a str>,
        from: HashMap<&'a str, &'a str>,
    }
    impl<'a> Renaming<'_, 'a> {
        fn node(&mut self, g: &'a str, w: &'a str) -> bool {
            let labelled = |l: &str| self.text.contains(&format!("_:{l}"));
            if g != w && (labelled(g) || labelled(w)) {
                return false;
            }
            *self.to.entry(g).or_insert(w) == w && *self.from.entry(w).or_insert(g) == g
        }
        fn subject(&mut self, g: NamedOrBlankNodeRef<'a>, w: NamedOrBlankNodeRef<'a>) -> bool {
            self.term(g.into(), w.into())
        }
        fn term(&mut self, g: TermRef<'a>, w: TermRef<'a>) -> bool {
            match (g, w) {
                (TermRef::BlankNode(g), TermRef::BlankNode(w)) => self.node(g.as_str(), w.as_str()),
                (TermRef::Triple(g), TermRef::Triple(w)) => {
                    self.subject(g.subject.as_ref(), w.subject.as_ref())
                        && g.predicate == w.predicate
                        && self.term(g.object.as_ref(), w.object.as_ref())
                }
                _ => g == w,
            }
        }
        fn graph(&mut self, g: GraphNameRef<'a>, w: GraphNameRef<'a>) -> bool {
            match (g, w) {
                (GraphNameRef::BlankNode(g), GraphNameRef::BlankNode(w)) => {
                    self.node(g.as_str(), w.as_str())
                }
                _ => g == w,
            }
        }
    }
    let mut names = Renaming {
        text,
        to: HashMap::new(),
        from: HashMap::new(),
    };
    let mut want = want.iter();
    for g in got {
        let Some(w) = want.next() else {
            return false;
        };
        if !(names.subject(g.subject.as_ref(), w.subject.as_ref())
            && g.predicate == w.predicate
            && names.term(g.object.as_ref(), w.object.as_ref())
            && names.graph(g.graph_name.as_ref(), w.graph_name.as_ref()))
        {
            return false;
        }
    }
    want.next().is_none()
}

/// Whether the quads of `pieces` are those of `want`. The pieces come in any order, and
/// each order of the few that there are is tried before the datasets are canonicalized.
fn same_quads(text: &str, pieces: &[Vec<Quad>], want: &[Quad]) -> bool {
    fn orders(n: usize) -> Vec<Vec<usize>> {
        if n == 0 {
            return vec![Vec::new()];
        }
        let mut out = Vec::new();
        for order in orders(n - 1) {
            for at in 0..n {
                let mut order = order.clone();
                order.insert(at, n - 1);
                out.push(order);
            }
        }
        out
    }
    let pieces: Vec<&Vec<Quad>> = pieces.iter().filter(|p| !p.is_empty()).collect();
    if pieces.iter().map(|p| p.len()).sum::<usize>() != want.len() {
        return false;
    }
    if pieces.len() <= 4
        && orders(pieces.len())
            .iter()
            .any(|o| same_in_order(text, o.iter().flat_map(|&i| pieces[i]), want))
    {
        return true;
    }
    let mut got: Dataset = pieces.iter().copied().flatten().map(Quad::as_ref).collect();
    let mut want: Dataset = want.iter().map(Quad::as_ref).collect();
    got.canonicalize(CanonicalizationAlgorithm::Unstable);
    want.canonicalize(CanonicalizationAlgorithm::Unstable);
    got == want
}

/// Whether `line` is in error by itself. `oxttl` reads a statement with a line break in the wrong
/// place as a whole, so its error can be on a later line, and it skips the rest of the statement.
fn fails_alone(input: &Input, line: Option<u64>) -> bool {
    let Some(line) = line else {
        return false;
    };
    let mut rest = input.text.as_str();
    for _ in 1..line {
        let Some(at) = rest.find(['\r', '\n']) else {
            return false;
        };
        rest = &rest[at..];
        rest = rest.strip_prefix("\r\n").unwrap_or(&rest[1..]);
    }
    let alone = Input {
        text: rest.split(['\r', '\n']).next().unwrap_or("").to_owned(),
        ..input.clone()
    };
    oracle(&alone).quads.is_err()
}

/// Whether `line` is that of the first error, or an earlier one that fails alone.
fn first_line(input: &Input, line: Option<u64>, first: &str) -> bool {
    line == line_of(first) || line < line_of(first) && fails_alone(input, line)
}

/// Fail unless `got` agrees with `oxttl`. `cut` says that the document may have been cut,
/// so that the piece that fails first need not hold the first error.
fn agree(
    path: &str,
    input: &Input,
    got: Parsed,
    want: &Oracle,
    cut: bool,
) -> Result<(), TestCaseError> {
    let lines = matches!(input.format, RdfFormat::NTriples | RdfFormat::NQuads);
    match (&got, &want.quads) {
        (Ok((pieces, prefixes)), Ok((quads, want_prefixes))) => {
            prop_assert!(
                same_quads(&input.text, pieces, quads),
                "{path}: the quads differ\n got {pieces:#?}\nwant {quads:#?}"
            );
            prop_assert_eq!(prefixes, want_prefixes, "{}: the prefixes differ", path);
        }
        (Err(got), Err(first)) if lines => {
            let line = line_of(got);
            prop_assert!(line.is_some(), "{path}: no line number in {got:?}");
            if input.lenient {
                // `oxttl` does not count the line breaks that a string may hold here
                prop_assert!(
                    line >= line_of(first),
                    "{path}: the error {got:?} is before {first:?}"
                );
            } else if cut {
                prop_assert!(
                    want.errors.iter().any(|e| line_of(e) == line) || fails_alone(input, line),
                    "{path}: the line of {got:?} is that of no error in {:?}",
                    want.errors
                );
            } else {
                prop_assert!(
                    first_line(input, line, first),
                    "{path}: the lines of the errors differ: {got} against {first}"
                );
            }
        }
        (Err(_), Err(_)) => {}
        (got, want) => prop_assert!(false, "{path}: got {got:#?}\nwant {want:#?}"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// N-Triples and N-Quads
// ---------------------------------------------------------------------------

fn nt_iri() -> BoxedStrategy<String> {
    token(
        &[
            "<http://e/s>",
            "<http://e/p>",
            "<http://e/o#f>",
            "<urn:x:1>",
            "<http://e/caf\u{e9}>",
            "<http://e/\\u0061>",
            "<http://e/\\U0001F600>",
            "<http://e/~a'b(c)*!$&%20;=@,>",
            "<http://e/?q=[1]>",
            "<mailto:a@b>",
            "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>",
        ],
        &[
            "<>",
            "<a>",
            "<http://e/a b>",
            "<http://e/{|a|}>",
            "<http://e/<a>",
            "<http://e/a\"b>",
            "<http://e/a\\nb>",
            "<http://e/\\u0020>",
            "<http://e/\\u003E>",
            "<http://e/\\uD800>",
            "<http://e/\\u00g1>",
            "<http://e/%zz>",
            "<http://e/^`|>",
            "<http://e/\u{0}>",
            "<http://e/\u{e000}>",
            "<http://[::1/>",
            "<http://e/a",
            "<1:a>",
        ],
    )
}

fn nt_bnode() -> BoxedStrategy<String> {
    token(
        &[
            "_:a",
            "_:b",
            "_:b1.2",
            "_:b_3-4",
            "_:1",
            "_:\u{e9}t\u{e9}",
            "_:a\u{b7}",
            "_:_x",
        ],
        &[
            "_:", "_:a.", "_:-a", "_:.a", "_:a:b", "_:\u{b7}", "_:a..b", "_ :a", "_:a%",
        ],
    )
}

fn string_piece() -> BoxedStrategy<String> {
    token(
        &[
            "x",
            "hello world",
            " ",
            "\u{e9}\u{4e16}\u{1f600}",
            "\\t\\n\\r\\\"\\'\\\\\\f\\b",
            "\\u0041",
            "\\U0001F600",
            "\\u000A",
            "~",
            "<<",
            "{|",
            "#",
            " . ",
            ".@prefix",
            "\t",
            "@en",
            "\u{0}",
            "\u{2028}",
        ],
        &["\\x", "\\uD83D\\uDE00", "\\u12", "\\UFFFFFFFF", "\\", "\\ "],
    )
}

fn lang_suffix() -> BoxedStrategy<String> {
    token(
        &[
            "@en",
            "@en-US",
            "@EN-us",
            "@ar--rtl",
            "@en--ltr",
            "@de-CH-1996",
            "@zh-Hant-TW",
        ],
        &[
            "@",
            "@1",
            "@en-",
            "@en_US",
            "@en--up",
            "@en--LTR",
            "@en--",
            "@--ltr",
            "@abcdefghij",
            "@en-toolongsubtag",
            "@en--ltr-x",
            "@en ltr",
            "@e\u{e9}",
        ],
    )
}

fn nt_literal() -> BoxedStrategy<String> {
    let suffix = prop_oneof![
        4 => Just(String::new()),
        3 => lang_suffix(),
        2 => nt_iri().prop_map(|i| format!("^^{i}")),
        2 => token(
            &[
                "^^<http://www.w3.org/2001/XMLSchema#integer>",
                "^^<http://www.w3.org/2001/XMLSchema#string>",
                " @en",
                " ^^ <http://e/dt>",
                "^^ <http://e/dt>",
            ],
            &[
                "^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString>",
                "^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString>",
                "^<http://e/dt>",
                "^^",
                "^^\"x\"",
                "@en^^<http://e/dt>",
            ],
        ),
    ];
    let raw = token(&["", "", "", "'"], &["\n", "\r", "\""]);
    (prop::collection::vec(string_piece(), 0..4), raw, suffix)
        .prop_map(|(body, raw, suffix)| format!("\"{}{raw}\"{suffix}", body.concat()))
        .boxed()
}

fn nt_term() -> BoxedStrategy<String> {
    prop_oneof![4 => nt_iri(), 2 => nt_bnode(), 5 => nt_literal()].boxed()
}

fn gap() -> BoxedStrategy<String> {
    token(&[" ", " ", " ", "\t", "  \t ", ""], &["\u{a0}", "\u{c}"])
}

fn nt_line() -> BoxedStrategy<String> {
    let node = || prop_oneof![30 => nt_iri(), 15 => nt_bnode(), 1 => nt_literal()];
    let predicate = || prop_oneof![40 => nt_iri(), 1 => nt_bnode(), 1 => nt_literal()];
    let quoted = (node(), predicate(), nt_term(), gap())
        .prop_map(|(s, p, o, g)| format!("<<({g}{s}{g}{p}{g}{o}{g})>>"));
    let object = prop_oneof![20 => nt_term(), 1 => quoted];
    let graph = prop_oneof![
        5 => Just(String::new()),
        2 => nt_iri(),
        1 => nt_bnode(),
    ];
    let end = token(
        &[".", ".", ".", " .", ". ", ".\t# comment", ".#~<<{|\""],
        &["", "..", ". .", ";", ". x", "?"],
    );
    let gaps = (gap(), gap(), gap(), gap());
    let statement = (node(), predicate(), object, graph, gaps, end).prop_map(
        |(s, p, o, graph, (a, b, c, d), end)| format!("{a}{s}{b}{p}{c}{o}{d}{graph}{end}"),
    );
    prop_oneof![
        12 => statement,
        1 => token(&["", " \t", "# a comment", "  #", "#\u{e9} \"<<"], &["x", ".", "\u{feff}"]),
        1 => token(&["VERSION \"1.2\"", "version '1.2'", "@version \"1.2\" ."], &["VERSION 1.2"]),
    ]
    .boxed()
}

/// Lines with their ends, mostly of one kind in a document.
fn joined_lines(line: BoxedStrategy<String>, max: usize) -> impl Strategy<Value = String> {
    let ending = || select(&["\n", "\r\n", "\r"][..]);
    let other = prop::option::weighted(0.1, ending());
    (
        ending(),
        prop::collection::vec((line, other), 0..max),
        any::<bool>(),
        prop::bool::weighted(0.05),
    )
        .prop_map(|(eol, lines, last, bom)| {
            let mut text = String::from(if bom { "\u{feff}" } else { "" });
            let n = lines.len();
            for (i, (line, other)) in lines.into_iter().enumerate() {
                text.push_str(&line);
                if last || i + 1 < n {
                    text.push_str(other.unwrap_or(eol));
                }
            }
            text
        })
}

fn graph_name() -> impl Strategy<Value = Option<NamedNode>> {
    prop::option::weighted(0.2, Just(NamedNode::new_unchecked("http://e/default")))
}

fn nt_input() -> impl Strategy<Value = Input> {
    (
        joined_lines(nt_line(), 10),
        edits(),
        prop_oneof![Just(RdfFormat::NTriples), Just(RdfFormat::NQuads)],
        prop::bool::weighted(0.3),
        graph_name(),
        1usize..120,
    )
        .prop_map(|(text, edits, format, lenient, graph, min_chunk)| Input {
            text: edited(text, &edits),
            format,
            lenient,
            base: None,
            graph,
            min_chunk,
        })
}

/// `message` with the line counted from the start of the document. The block reader names the
/// offset of a block in the document and counts lines within the block.
#[cfg(feature = "failpoints")]
fn from_block(text: &str, message: &str) -> String {
    let Some(offset) = number_after(message, "from offset ") else {
        return message.to_owned();
    };
    let before = &text.as_bytes()[..usize::try_from(offset).unwrap()];
    let ends = |b: &[u8]| {
        let cr = b.iter().enumerate();
        cr.filter(|&(i, &c)| {
            c == b'\n' || (c == b'\r' && text.as_bytes().get(i + 1) != Some(&b'\n'))
        })
        .count() as u64
    };
    match line_of(message) {
        Some(line) => format!("line {} of the document: {message}", line + ends(before)),
        None => message.to_owned(),
    }
}

/// Whether the borrowed reader may refuse `text` because it holds a triple term.
fn may_hold_triple_term(text: &str) -> bool {
    text.contains("<<")
}

fn check_lines(input: &Input) -> Result<(), TestCaseError> {
    let want = oracle(input);
    agree("owned", input, owned(input, 1), &want, false)?;
    agree(
        "owned, 4 threads",
        input,
        owned(input, 4),
        &want,
        !input.lenient,
    )?;

    let bytes = input.text.as_bytes();
    let mut quads = Vec::new();
    let got = parse_lines_borrowed::<Error>(
        bytes,
        input.format,
        input.graph.as_ref(),
        input.lenient,
        "doc",
        |q| {
            quads.push(q.into_owned());
            Ok(())
        },
    );
    let unsupported =
        |e: &Error| matches!(e, Error::Unsupported(_)) && may_hold_triple_term(&input.text);
    match got {
        Err(e) if unsupported(&e) => {}
        got => agree(
            "borrowed",
            input,
            got.map(|()| (vec![quads], Prefixes::new()))
                .map_err(|e| e.to_string()),
            &want,
            false,
        )?,
    }
    if !input.lenient {
        match parse_lines_parallel_borrowed_in_chunks::<Error, Vec<Quad>, _, _>(
            bytes,
            input.format,
            input.graph.as_ref(),
            "doc",
            4,
            input.min_chunk,
            Vec::new,
            |out, q| {
                out.push(q.into_owned());
                Ok(())
            },
        ) {
            Err(e) if unsupported(&e) => {}
            // the pieces come back in the order of the document
            got => agree(
                "borrowed, 4 threads",
                input,
                got.map(|p| (vec![p.concat()], Prefixes::new()))
                    .map_err(|e| e.to_string()),
                &want,
                true,
            )?,
        }
        let issue = check_data(DataSyntax::Rdf(input.format), &input.text, None);
        let agrees = match (&issue, want.errors.first()) {
            (None, None) => true,
            (Some(issue), Some(first)) => {
                issue.line.is_some() && first_line(input, issue.line, first)
            }
            _ => false,
        };
        prop_assert!(agrees, "check_data: {issue:?} against {:?}", want.errors);
    }
    #[cfg(feature = "failpoints")]
    {
        let out = Mutex::new(Vec::new());
        let got =
            sparkles_io::io::parse_lines_in_blocks(&source(input), 4, input.min_chunk, || {
                Pieces(&out, Vec::new())
            });
        let mut pieces = out.into_inner().unwrap();
        // there is a piece for each block, which is more than have orders to try
        if pieces.len() > 4 {
            pieces = vec![pieces.concat()];
            if got.is_ok()
                && let Ok((quads, _)) = &want.quads
            {
                let sorted = |q: &[Quad]| {
                    let mut q: Vec<String> = q.iter().map(ToString::to_string).collect();
                    q.sort_unstable();
                    q
                };
                prop_assert_eq!(sorted(&pieces[0]), sorted(quads), "blocks");
                return Ok(());
            }
        }
        agree(
            "blocks",
            input,
            got.map(|()| (pieces, Prefixes::new()))
                .map_err(|e| from_block(&input.text, &e.to_string())),
            &want,
            true,
        )?;
    }
    Ok(())
}

proptest! {
    #![proptest_config(cases(3000))]

    #[test]
    fn line_formats_agree_with_oxttl(input in nt_input()) {
        check_lines(&input)?;
    }
}

// ---------------------------------------------------------------------------
// Turtle and TriG
// ---------------------------------------------------------------------------

fn ttl_iri() -> BoxedStrategy<String> {
    prop_oneof![
        3 => nt_iri(),
        1 => token(
            &["<a>", "<>", "<#f>", "<../b?q>", "<//h/p>", "<a:b>", "<~x>", "<a\\u0062>"],
            &["<:a>", "<a b>", "<\\u003c>"],
        ),
        5 => token(
            &[
                "ex:a",
                "ex:",
                ":a",
                ":",
                "ex:a\\).b",
                "ex:a\\.",
                "ex:\\~x",
                "ex:a\\(b\\)",
                "ex:a.b",
                "ex:a%20b",
                "ex:a:b",
                "ex:1",
                "ex:\u{e9}",
                "ex:a\\#b",
                "ex:-\\-",
                "e.x:a",
                "e-x:a",
                "\u{e9}:a",
                "prefix:a",
                "base:a",
                "graph:a",
                "a:a",
                "true:a",
                "odd:a",
            ],
            &[
                "nope:a",
                "ex:a\\b",
                "ex:a%2",
                "ex:a%zz",
                "ex:a\\",
                "ex:a\\\u{e9}",
                "e.:a",
                "ex:a~",
                "1x:a",
                "-x:a",
                "_x:a",
                "ex:-a",
                "ex:\\.a",
                "ex",
            ],
        ),
    ]
    .boxed()
}

fn ttl_literal() -> BoxedStrategy<String> {
    let quote = select(&["\"", "'", "\"\"\"", "'''"][..]);
    let piece = prop_oneof![
        8 => string_piece(),
        1 => token(&["'", "\\\"", "\\'"], &["\"", "\n", "\r"]),
    ];
    let long = select(
        &[
            "",
            "\n",
            "\r\n",
            "a\"\"b",
            "''",
            "\"",
            "\n.\n",
            "\n@prefix ex: <x> .\n",
        ][..],
    );
    let space = token(&["", "", "", " ", "\n", "#c\n", " # @en ^^\r"], &["\u{a0}"]);
    let suffix = prop_oneof![
        3 => Just(String::new()),
        3 => (space.clone(), lang_suffix()).prop_map(|(s, l)| format!("{s}{l}")),
        3 => (space.clone(), space, ttl_iri()).prop_map(|(a, b, i)| format!("{a}^^{b}{i}")),
        1 => Just("^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString>".to_owned()),
    ];
    let quoted = (quote, prop::collection::vec(piece, 0..3), long, suffix).prop_map(
        |(q, body, long, suffix)| {
            let long = if q.len() == 3 { long } else { "" };
            let tail = if long.ends_with(&q[..1]) { " " } else { "" };
            format!("{q}{long}{tail}{}{q}{suffix}", body.concat())
        },
    );
    prop_oneof![
        4 => quoted,
        2 => token(
            &[
                "1", "-5", "+1.5", ".5", "1e3", "1.E3", "1.0e-7", "-.5E+1", "true", "false", "007",
            ],
            &["1.", "1e", "+", "-", "1.5.6", "TRUE", "1x", ".", "1e+", "--1", "truex", ".e1"],
        ),
    ]
    .boxed()
}

fn space() -> BoxedStrategy<String> {
    token(
        &[
            " ",
            " ",
            " ",
            " ",
            "\n",
            "\t",
            "\r\n",
            "\r",
            "  ",
            " # c ~ << {| .\n",
            "#\r",
        ],
        &["\u{a0}", "/*"],
    )
}

/// Usually nothing, where the grammar needs no space.
fn maybe_space() -> BoxedStrategy<String> {
    prop_oneof![2 => Just(String::new()), 3 => space()].boxed()
}

fn ttl_term() -> BoxedStrategy<String> {
    let leaf = prop_oneof![
        5 => ttl_iri(),
        2 => nt_bnode(),
        5 => ttl_literal(),
        1 => token(&["[]", "()", "[ ]", "[#c\n]", "( \n)"], &["[", "(", "]", ")"]),
    ];
    leaf.prop_recursive(3, 12, 3, |inner| {
        prop_oneof![
            (
                prop::collection::vec((inner.clone(), maybe_space()), 1..4),
                maybe_space()
            )
                .prop_map(|(items, lead)| {
                    let mut s = format!("({lead}");
                    for (item, gap) in items {
                        s.push_str(&item);
                        s.push_str(if gap.is_empty() { " " } else { &gap });
                    }
                    s.push(')');
                    s
                }),
            (po_list(inner.clone()), maybe_space(), maybe_space())
                .prop_map(|(po, a, b)| format!("[{a}{po}{b}]")),
        ]
    })
    .boxed()
}

fn verb() -> BoxedStrategy<String> {
    prop_oneof![
        8 => ttl_iri(),
        4 => Just("a".to_owned()),
        1 => token(&["a"], &["A", "_:b", "\"p\"", "[]", "1", "true"]),
    ]
    .boxed()
}

fn po_list(object: impl Strategy<Value = String> + Clone + 'static) -> BoxedStrategy<String> {
    let objects = (
        object.clone(),
        prop::collection::vec((maybe_space(), object), 0..2),
    );
    let one = (verb(), maybe_space(), objects).prop_map(|(v, gap, (first, more))| {
        let gap = if gap.is_empty() && !v.ends_with('>') {
            " "
        } else {
            &gap
        };
        let mut s = format!("{v}{gap}{first}");
        for (gap, o) in more {
            s.push_str(&format!("{gap} ,{gap}{o}"));
        }
        s
    });
    let separator = token(&[" ;", ";", ";\n", "; ;", " ; # c\n"], &[",;", "; ,"]);
    (
        prop::collection::vec((one, separator), 1..3),
        prop::bool::weighted(0.1),
    )
        .prop_map(|(items, trailing)| {
            let n = items.len();
            let mut s = String::new();
            for (i, (item, separator)) in items.into_iter().enumerate() {
                s.push_str(&item);
                if trailing || i + 1 < n {
                    s.push_str(&separator);
                }
            }
            s
        })
        .boxed()
}

fn triples() -> BoxedStrategy<String> {
    let subject = prop_oneof![
        8 => ttl_iri(),
        2 => nt_bnode(),
        1 => ttl_term(),
    ];
    prop_oneof![
        20 => (subject, space(), po_list(ttl_term())).prop_map(|(s, gap, po)| format!("{s}{gap}{po}")),
        1 => (po_list(ttl_term()), maybe_space()).prop_map(|(po, gap)| format!("[{gap}{po}]")),
        1 => token(
            &[
                "<< ex:s ex:p ex:o >> ex:q 1",
                "<<ex:s ex:p ex:o~ex:r>> ex:q 1",
                "ex:s ex:p <<( ex:s ex:p \"o\"@en )>>",
                "ex:s ex:p ex:o ~ ex:r",
                "ex:s ex:p ex:o {| ex:q 1 |}",
                "ex:s ex:p ex:o ~ {| ex:q 1 |}, ex:o2 ~ _:r",
            ],
            &["<<", "ex:s ex:p ~", "ex:s ex:p ex:o {| |}", "ex:s ex:p <<( ex:s ex:p )>>"],
        ),
    ]
    .boxed()
}

fn directive() -> BoxedStrategy<String> {
    let label = || {
        token(
            &[
                "ex:", "ex:", ":", "e.x:", "e-x:", "\u{e9}:", "prefix:", "base:", "graph:", "a:",
                "true:", "odd:", "new:",
            ],
            &["ex", "e.:", "_:", "ex:a", "1:", "ex :"],
        )
    };
    let namespace = || {
        token(
            &[
                "<http://e/ns#>",
                "<http://f/>",
                "<http://e/\\u0061/>",
                "<rel/>",
                "<#>",
                "<>",
                "<http://e/caf\u{e9}/>",
                "<http://e/~<x/>",
                "<http://e/ns>",
                "<x:>",
            ],
            &[
                "<http://e/a b>",
                "ex:a",
                "<http://e",
                "\"x\"",
                "<http://e/%>",
            ],
        )
    };
    let gap = || token(&[" ", " ", "\t", "#c\n", " # x\r"], &[""]);
    let base = token(
        &[
            "<http://base/x/>",
            "<http://b2/>",
            "<deeper/>",
            "<../>",
            "<#a>",
        ],
        &["<http://b/ />", "\"b\""],
    );
    prop_oneof![
        6 => (label(), namespace(), gap(), maybe_space()).prop_map(|(l, n, g, m)| {
            format!("@prefix{g}{l}{m}{n}{m}.")
        }),
        4 => (
            select(&["PREFIX", "prefix", "Prefix"][..]),
            gap(),
            label(),
            maybe_space(),
            namespace(),
        )
            .prop_map(|(k, g, l, m, n)| format!("{k}{g}{l}{m}{n}")),
        2 => (gap(), base.clone(), maybe_space()).prop_map(|(g, b, m)| format!("@base{g}{b}{m}.")),
        2 => (select(&["BASE", "base"][..]), maybe_space(), base)
            .prop_map(|(k, g, b)| format!("{k}{g}{b}")),
        1 => token(
            &["VERSION \"1.2\"", "@version '1.2' .", "version \"1.2\""],
            &["VERSION 1.2", "@version \"1.2\"", "@PREFIX ex: <x:> .", "@Base <x:> .", "VERSION \"\"\"1.2\"\"\""],
        ),
    ]
    .boxed()
}

/// The prefixes that most documents need, so that they are not all refused.
const PREAMBLE: &str = "@prefix ex: <http://ex/> .\n@prefix : <http://d/#> .\nPREFIX e.x: <http://ex.x/>\n\
    PREFIX e-x: <http://ex-x/>\n@prefix \u{e9}: <http://e9/> . @prefix prefix: <http://prefix/> .\n\
    prefix base: <http://b/> prefix graph: <http://g/> prefix a: <http://a/> PREFIX true: <http://t/>\n\
    @prefix odd: <http://odd/b[> .\n";

fn ttl_text(trig: bool, max: usize) -> impl Strategy<Value = String> {
    // the space after a full stop, which the grammar does not need
    let after = || {
        token(
            &[
                "\n",
                "\n",
                " ",
                "\r\n",
                "\r",
                "",
                "",
                "#c\n",
                "\n\n # ~ {| <<\n",
            ],
            &[".", "\u{a0}"],
        )
    };
    let end = || token(&[".", " .", "\n."], &["", ",", ";."]);
    let statement = (triples(), end(), after()).prop_map(|(t, e, a)| format!("{t}{e}{a}"));
    let directive = (directive(), after()).prop_map(|(d, a)| format!("{d}{a}"));
    let block = (
        token(
            &["", "", "GRAPH", "graph", "Graph"],
            &["GRAPH GRAPH", "GRAPHX"],
        ),
        prop_oneof![
            5 => ttl_iri(),
            2 => nt_bnode(),
            1 => token(&["[]", ""], &["()", "\"g\"", "[ex:p 1]"]),
        ],
        maybe_space(),
        prop::collection::vec((triples(), token(&[".", " .\n", ".#c\n"], &[""])), 0..3),
        any::<bool>(),
        after(),
    )
        .prop_map(|(keyword, name, gap, body, last, after)| {
            let mut s = format!("{keyword} {name}{gap}{{");
            let n = body.len();
            for (i, (t, dot)) in body.into_iter().enumerate() {
                s.push_str(&t);
                if last || i + 1 < n {
                    s.push_str(&dot);
                }
            }
            format!("{s}}}{after}")
        });
    // a TriG block in Turtle is an error, which few documents should have
    let block_weight = if trig { 8 } else { 0 };
    let item = prop_oneof![
        if trig { 14 } else { 40 } => statement,
        if trig { 2 } else { 5 } => directive,
        block_weight.max(1) => block,
    ];
    (
        prop::bool::weighted(0.97),
        prop::collection::vec(item, 0..max),
        prop::bool::weighted(0.03),
    )
        .prop_map(|(preamble, items, bom)| {
            format!(
                "{}{}{}",
                if bom { "\u{feff}" } else { "" },
                if preamble { PREAMBLE } else { "" },
                items.concat()
            )
        })
}

/// `text` with a line end after a name that ends in an escaped dot. At the end of its input,
/// `oxttl` drops that dot with the one that ends the statement.
fn ended(mut text: String) -> String {
    if text.trim_end_matches('.').ends_with('\\') {
        text.push('\n');
    }
    text
}

fn ttl_input() -> impl Strategy<Value = Input> {
    any::<bool>().prop_flat_map(|trig| {
        (
            ttl_text(trig, 8),
            edits(),
            prop::bool::weighted(0.25),
            prop::option::weighted(0.7, select(&["http://base/", "http://base/a/b?q#f"][..])),
            graph_name(),
            1usize..160,
        )
            .prop_map(
                move |(text, edits, lenient, base, graph, min_chunk)| Input {
                    text: ended(edited(text, &edits)),
                    format: if trig {
                        RdfFormat::TriG
                    } else {
                        RdfFormat::Turtle
                    },
                    lenient,
                    base,
                    graph,
                    min_chunk,
                },
            )
    })
}

fn check_turtle(input: &Input) -> Result<(), TestCaseError> {
    let want = oracle(input);
    agree("owned", input, owned(input, 1), &want, false)?;
    agree("owned, 4 threads", input, owned(input, 4), &want, true)?;

    // the borrowed reader has no RDF 1.2 terms
    let rdf12 = ["<<", "{|", "~"].iter().any(|t| input.text.contains(t));
    let bytes = input.text.as_bytes();
    let mut quads = Vec::new();
    let got = parse_ttl_borrowed::<Error>(
        bytes,
        input.format,
        input.graph.as_ref(),
        input.base,
        input.lenient,
        "doc",
        |q| {
            quads.push(q.into_owned());
            Ok(())
        },
    );
    if got.is_ok() || !rdf12 {
        let got = got.map(|p| (vec![quads], p)).map_err(|e| e.to_string());
        agree("borrowed", input, got, &want, false)?;
    }
    if !input.lenient {
        let got = parse_ttl_parallel_borrowed_in_chunks::<Error, Vec<Quad>, _, _>(
            bytes,
            input.format,
            input.graph.as_ref(),
            input.base,
            "doc",
            4,
            input.min_chunk,
            Vec::new,
            |out, q| {
                out.push(q.into_owned());
                Ok(())
            },
        );
        if got.is_ok() || !rdf12 {
            let got = got
                .map(|(w, p)| (vec![w.concat()], p))
                .map_err(|e| e.to_string());
            agree("borrowed, 4 threads", input, got, &want, true)?;
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(cases(1500))]

    #[test]
    fn turtle_and_trig_agree_with_oxttl(input in ttl_input()) {
        check_turtle(&input)?;
    }
}

/// Plain statements, which bring a document over the size below which `oxttl` does not cut
/// a document itself.
fn padding(from: usize, statements: usize) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    for i in from..from + statements {
        writeln!(s, "ex:s{i} ex:p ex:o{i}, \"value . {i}\"@en ; a ex:C .").unwrap();
    }
    s
}

proptest! {
    #![proptest_config(cases(60))]

    /// A document of about 100 kB, with generated statements and directives among plain
    /// ones, so that each piece holds many statements.
    #[test]
    fn padded_turtle_and_trig_agree_with_oxttl(
        mut input in ttl_input(),
        middle in ttl_text(false, 3),
        at in 0usize..1000,
        min_chunk in prop::sample::select(&[1usize << 10, 8 << 10, 16 << 10, 24 << 10][..]),
    ) {
        let middle = middle.strip_prefix(PREAMBLE).unwrap_or(&middle);
        input.text = format!(
            "{PREAMBLE}{}{middle}\n{}{}",
            padding(0, at),
            padding(at, 1000 - at),
            input.text.strip_prefix(PREAMBLE).unwrap_or(&input.text),
        );
        input.min_chunk = min_chunk;
        input.graph = None;
        let want = oracle(&input);
        agree("owned", &input, owned(&input, 1), &want, false)?;
        agree("owned, 4 threads", &input, owned(&input, 4), &want, true)?;
    }
}

/// A prefix declared again within the first half of a document applies to the rest of it,
/// at the size at which the loader cuts documents.
#[test]
fn directives_in_a_large_document_reach_every_later_piece() {
    for (directive, base) in [
        ("@prefix ex: <http://other/> .\n", None),
        ("PREFIX ex: <http://other/>\n", None),
        (
            "@base <http://other/> .\n<r> <p> <o> .\n",
            Some("http://base/"),
        ),
    ] {
        let mut text = String::from("@prefix ex: <http://ex/> .\n");
        text.push_str(&padding(0, 10_000));
        text.push_str(directive);
        text.push_str(&padding(10_000, 40_000));
        text.push_str("<r2> <p> <o> .\n");
        if base.is_none() {
            text = text.replace("<r2> <p> <o> .\n", "");
        }
        assert!(text.len() > 2 << 20);
        let input = Input {
            text,
            format: RdfFormat::Turtle,
            lenient: false,
            base,
            graph: None,
            min_chunk: 1 << 20,
        };
        let want = oracle(&input);
        let out = Mutex::new(Vec::new());
        let prefixes = parse_source(&source(&input), 4, || Pieces(&out, Vec::new())).unwrap();
        let got = Ok((out.into_inner().unwrap(), prefixes));
        if let Err(e) = agree("parse_source", &input, got, &want, true) {
            let e = e.to_string();
            panic!("{directive:?}: {}", &e[..e.len().min(300)]);
        }
    }
}

// ---------------------------------------------------------------------------
// SPARQL results
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
struct Table {
    header: ResultsHeader,
    rows: Vec<Vec<Option<Term>>>,
}

fn results_oracle(format: QueryResultsFormat, bytes: &[u8]) -> Result<Table, String> {
    let parser = QueryResultsParser::from_format(format);
    match parser.for_slice(bytes).map_err(|e| e.to_string())? {
        SliceQueryResultsParserOutput::Boolean(b) => Ok(Table {
            header: ResultsHeader::Boolean(b),
            rows: Vec::new(),
        }),
        SliceQueryResultsParserOutput::Solutions(solutions) => {
            let vars = solutions.variables().to_vec();
            let rows = solutions
                .map(|s| {
                    let s = s.map_err(|e| e.to_string())?;
                    Ok(vars.iter().map(|v| s.get(v).cloned()).collect())
                })
                .collect::<Result<_, String>>()?;
            Ok(Table {
                header: ResultsHeader::Solutions(
                    vars.into_iter().map(Variable::into_string).collect(),
                ),
                rows,
            })
        }
    }
}

/// The table of the borrowed reader and that of the owned one. The former is `None` for a
/// document with a triple term, which it does not support.
type Read = (Option<Result<Table, String>>, Result<Table, String>);

fn read_results(format: QueryResultsFormat, bytes: &[u8]) -> Read {
    let mut borrowed = Vec::new();
    let mut owned = Vec::new();
    let on_borrowed = |row: &[Option<BorrowedTerm<'_>>]| {
        borrowed.push(
            row.iter()
                .map(|c| c.map(BorrowedTerm::into_owned))
                .collect(),
        );
        Ok(())
    };
    let on_owned = |row| {
        owned.push(row);
        Ok(())
    };
    let (b, o) = match format {
        QueryResultsFormat::Json => (
            parse_sparql_json_borrowed::<Error>(bytes, on_borrowed),
            parse_sparql_json_owned::<Error>(bytes, on_owned),
        ),
        QueryResultsFormat::Tsv => (
            parse_sparql_tsv_borrowed::<Error>(bytes, on_borrowed),
            parse_sparql_tsv_owned::<Error>(bytes, on_owned),
        ),
        QueryResultsFormat::Xml => (
            parse_sparql_xml_borrowed::<Error>(bytes, on_borrowed),
            parse_sparql_xml_owned::<Error>(bytes, on_owned),
        ),
        _ => unreachable!("no fast reader"),
    };
    (
        finish_borrowed(b, borrowed),
        o.map(|header| Table {
            header,
            rows: owned,
        })
        .map_err(|e| e.to_string()),
    )
}

fn finish_borrowed(
    read: Result<ResultsHeader, Error>,
    rows: Vec<Vec<Option<Term>>>,
) -> Option<Result<Table, String>> {
    match read {
        Err(Error::Unsupported(_)) => None,
        read => Some(
            read.map(|header| Table { header, rows })
                .map_err(|e| e.to_string()),
        ),
    }
}

/// Both readers give the same table or both refuse the document.
fn readers_agree(text: &str, (borrowed, owned): &Read, triples: bool) -> Result<(), TestCaseError> {
    let Some(borrowed) = borrowed else {
        prop_assert!(
            triples,
            "the borrowed reader has no form for a term of {text:?}"
        );
        return Ok(());
    };
    match (borrowed, owned) {
        (Ok(b), Ok(o)) => prop_assert_eq!(b, o, "the readers differ on {:?}", text),
        (Err(_), Err(_)) => {}
        _ => prop_assert!(
            false,
            "borrowed {borrowed:#?}\nowned {owned:#?}\nof {text:?}"
        ),
    }
    Ok(())
}

/// The cells without the white space around their literals.
fn trimmed(table: &Table) -> (&ResultsHeader, Vec<Vec<Option<Term>>>) {
    fn trim(term: &Term) -> Term {
        match term {
            Term::Literal(l) => {
                let value = l.value().trim_matches([' ', '\t', '\n', '\r']);
                match (l.language(), l.direction()) {
                    (Some(lang), Some(direction)) => {
                        Literal::new_directional_language_tagged_literal_unchecked(
                            value, lang, direction,
                        )
                    }
                    (Some(lang), None) => {
                        Literal::new_language_tagged_literal_unchecked(value, lang)
                    }
                    _ => Literal::new_typed_literal(value, l.datatype()),
                }
                .into()
            }
            Term::Triple(t) => {
                Triple::new(t.subject.clone(), t.predicate.clone(), trim(&t.object)).into()
            }
            term => term.clone(),
        }
    }
    let row = |r: &Vec<Option<Term>>| r.iter().map(|c| c.as_ref().map(trim)).collect();
    (&table.header, table.rows.iter().map(row).collect())
}

#[derive(Clone, Debug)]
struct ResultsDoc {
    text: String,
    /// The document has a defect that `sparesults` lets pass and the fast readers refuse.
    lax: bool,
    /// Bytes of the generated document were changed.
    edited: bool,
}

fn check_results(format: QueryResultsFormat, doc: &ResultsDoc) -> Result<(), TestCaseError> {
    let ResultsDoc { text, lax, edited } = doc;
    let want = results_oracle(format, text.as_bytes());
    let read = read_results(format, text.as_bytes());
    let triples = ["triple", "<<"].iter().any(|t| text.contains(t));
    readers_agree(text, &read, triples)?;
    match (&read.1, &want) {
        (Ok(got), Ok(want)) if matches!(format, QueryResultsFormat::Xml) => {
            // `sparesults` drops the white space around a literal, even when it is escaped
            prop_assert_eq!(trimmed(got), trimmed(want), "{:?}", text);
        }
        (Ok(got), Ok(want)) => prop_assert_eq!(got, want, "{:?}", text),
        (Err(_), Err(_)) => {}
        // The fast readers check the whole document, and `sparesults` stops at the end of
        // the results. A changed document can have any of the defects behind that.
        (Err(_), Ok(_)) if *lax || *edited => {}
        // the fast reader skips the declaration without a look at it
        (Ok(got), Err(_)) if *edited && text.starts_with("<?") => {
            let rest = text[2..].split_once("?>").map_or("", |(_, rest)| rest);
            let want = results_oracle(format, rest.as_bytes());
            let want = want.map_err(|e| TestCaseError::fail(format!("{e} of {text:?}")))?;
            prop_assert_eq!(trimmed(got), trimmed(&want), "{:?}", text);
        }
        // and of two members with one name, it takes the last
        (Ok(_), Err(e)) if *edited && e.starts_with("Unexpected term type") => {}
        // and a member of a term that it does not know
        (Ok(_), Err(e)) if *edited && e.starts_with("Unsupported term key") => {}
        // `sparesults` has no string in single quotes, which Turtle and so TSV have
        (Ok(_), Err(_)) if *edited && matches!(format, QueryResultsFormat::Tsv) => {
            // nor all the labels of Turtle and N-Triples
            let label = text
                .split(char::is_whitespace)
                .filter_map(|cell| cell.split_once("_:"))
                .any(|(_, l)| l.contains(':') || l.contains(".."));
            prop_assert!(
                label || text.contains('\''),
                "an invalid document was read: {text:?}"
            );
        }
        (got, want) => prop_assert!(false, "got {got:#?}\nwant {want:#?}\nof {text:?}"),
    }
    Ok(())
}

fn results_doc(text: impl Strategy<Value = (String, bool)>) -> impl Strategy<Value = ResultsDoc> {
    (text, edits()).prop_map(|((text, lax), edits)| ResultsDoc {
        edited: !edits.is_empty(),
        text: edited(text, &edits),
        lax,
    })
}

const VARS: [&str; 4] = ["s", "o", "n_1", "\u{e9}"];

/// The number of variables, and rows with the cells that are bound.
fn grid(cell: BoxedStrategy<String>) -> impl Strategy<Value = (usize, Vec<Vec<Option<String>>>)> {
    (0usize..=VARS.len()).prop_flat_map(move |n| {
        let row = prop::collection::vec(prop::option::weighted(0.7, cell.clone()), n..=n);
        (Just(n), prop::collection::vec(row, 0..5))
    })
}

// ------------------------------------------------------------------ JSON ------

fn json_string() -> BoxedStrategy<String> {
    let piece = token(
        &[
            "x",
            " ",
            "\u{e9}\u{1f600}",
            "\\n",
            "\\u00e9",
            "\\uD83D\\uDE00",
            "\\/",
            "\\\"",
            "\\\\",
            "{",
            "]",
            "\\b\\f\\r\\t",
            "\\u0000",
            ",",
        ],
        &["\\x", "\\uD83D", "\\uDE00", "\\u12", "\n", "\t"],
    );
    prop::collection::vec(piece, 0..4)
        .prop_map(|p| format!("\"{}\"", p.concat()))
        .boxed()
}

fn json_iri() -> BoxedStrategy<String> {
    token(
        &[
            "\"http://e/a\"",
            "\"urn:x\"",
            "\"http:\\/\\/e\\/\\u00e9\"",
            "\"http://e/#~\"",
        ],
        &[
            "\"\"",
            "\"a\"",
            "\"http://e/a b\"",
            "\"http://e/<\"",
            "1",
            "null",
        ],
    )
}

fn json_term() -> BoxedStrategy<String> {
    let shuffled = |members: Vec<String>| {
        Just(members)
            .prop_shuffle()
            .prop_flat_map(|m| (Just(m), json_gap()))
            .prop_map(|(m, gap)| format!("{{{gap}{}{gap}}}", m.join(&format!("{gap},{gap}"))))
    };
    let uri = json_iri().prop_map(|i| vec!["\"type\":\"uri\"".into(), format!("\"value\":{i}")]);
    let label = token(
        &["\"b0\"", "\"a.b\"", "\"\u{e9}\""],
        &["\"\"", "\"a b\"", "\"-a\""],
    );
    let bnode = label.prop_map(|l| vec!["\"type\": \"bnode\"".into(), format!("\"value\" : {l}")]);
    let suffix = prop_oneof![
        4 => Just(""),
        2 => Just("\"xml:lang\":\"en\""),
        1 => Just("\"xml:lang\":\"EN-us\""),
        1 => Just("\"xml:lang\":\"ar\",\"its:dir\":\"rtl\""),
        3 => Just("\"datatype\":\"http://www.w3.org/2001/XMLSchema#integer\""),
        1 => Just("\"datatype\":\"http://www.w3.org/2001/XMLSchema#string\""),
        1 => Just(
            "\"xml:lang\":\"en\",\"datatype\":\"http://www.w3.org/1999/02/22-rdf-syntax-ns#langString\""
        ),
    ];
    let kind = token(
        &["literal", "literal", "typed-literal"],
        &["Literal", "", "iri"],
    );
    let literal = (kind, json_string(), suffix).prop_map(|(k, v, s)| {
        let mut m = vec![format!("\"type\":\"{k}\""), format!("\"value\":{v}")];
        if !s.is_empty() {
            m.push(s.to_owned());
        }
        m
    });
    let leaf = prop_oneof![4 => uri, 2 => bnode, 6 => literal].prop_flat_map(shuffled);
    leaf.prop_recursive(2, 4, 1, |inner| {
        (json_term_node(), json_iri(), inner).prop_map(|(s, p, o)| {
            format!(
                "{{\"type\":\"triple\",\"value\":{{\"subject\":{s},\
                 \"predicate\":{{\"type\":\"uri\",\"value\":{p}}},\"object\":{o}}}}}"
            )
        })
    })
    .boxed()
}

fn json_term_node() -> BoxedStrategy<String> {
    token(
        &[
            "{\"type\":\"uri\",\"value\":\"http://e/s\"}",
            "{\"type\":\"bnode\",\"value\":\"b\"}",
        ],
        &["{\"type\":\"literal\",\"value\":\"x\"}"],
    )
}

fn json_gap() -> BoxedStrategy<String> {
    token(&["", "", " ", "\n  ", "\t", "\r\n"], &["\u{a0}"])
}

fn json_doc() -> impl Strategy<Value = (String, bool)> {
    let extra = || {
        select(
            &[
                "",
                "",
                "",
                "\"link\":[\"http://e/meta\"]",
                "\"more\":{\"a\":[1,{}]}",
            ][..],
        )
    };
    let table = (
        grid(json_term()),
        any::<bool>(),
        json_gap(),
        extra(),
        extra(),
        prop::bool::weighted(0.04),
    )
        .prop_map(
            |((n, rows), head_first, gap, head_extra, root_extra, repeated)| {
                let mut vars: Vec<String> = VARS[..n].iter().map(|v| format!("\"{v}\"")).collect();
                if repeated {
                    vars.extend(vars.first().cloned());
                }
                let comma = if head_extra.is_empty() { "" } else { "," };
                let head = format!(
                    "\"head\":{gap}{{{head_extra}{comma}\"vars\":{gap}[{}]}}",
                    vars.join(&format!(",{gap}"))
                );
                let rows: Vec<String> = rows
                    .iter()
                    .map(|r| {
                        let cells: Vec<String> = VARS
                            .iter()
                            .zip(r)
                            .filter_map(|(v, c)| Some(format!("\"{v}\":{gap}{}", c.as_ref()?)))
                            .collect();
                        format!("{{{gap}{}{gap}}}", cells.join(","))
                    })
                    .collect();
                let results = format!(
                    "\"results\":{gap}{{\"bindings\":[{}]{gap}}}",
                    rows.join(&format!("{gap},"))
                );
                let mut members = if head_first {
                    vec![head, results]
                } else {
                    vec![results, head]
                };
                if !root_extra.is_empty() {
                    members.insert(0, root_extra.to_owned());
                }
                (
                    format!("{gap}{{{gap}{}}}{gap}", members.join(&format!("{gap},"))),
                    false,
                )
            },
        );
    let boolean = token(
        &[
            "{\"head\":{},\"boolean\":true}",
            "{ \"boolean\" : false , \"head\" : { \"link\" : [] } }",
            "{\"boolean\":true}",
        ],
        &["{\"head\":{}}", "{\"boolean\":1}", "{}", "[]", "", "true"],
    )
    .prop_map(|d| (d, false));
    prop_oneof![9 => table, 1 => boolean]
}

// ------------------------------------------------------------------ TSV ------

fn tsv_cell() -> BoxedStrategy<String> {
    let node = || token(&["<http://e/a>", "_:b0", "<urn:x>"], &["\"x\"", "<a>"]);
    let piece = token(
        &[
            "x",
            " ",
            "\\t",
            "\\n",
            "\\\"",
            "\\\\",
            "\\u00e9",
            "\u{e9}",
            "'",
            "<<",
            "\\U0001F600",
        ],
        &["\\x", "\\u1", "\""],
    );
    let quoted = (
        prop::collection::vec(piece, 0..3),
        token(
            &[
                "",
                "",
                "@en",
                "@en-US",
                " @en",
                "@ar--rtl",
                " ^^ <http://e/d>",
                "^^<http://www.w3.org/2001/XMLSchema#integer>",
                "^^<http://www.w3.org/2001/XMLSchema#string>",
            ],
            &["@", "^^", "@en--up", "^^xsd:integer", "^^<a>", "x"],
        ),
    )
        .prop_map(|(body, suffix)| format!("\"{}\"{suffix}", body.concat()));
    let leaf = prop_oneof![
        4 => token(
            &["<http://e/a>", "<urn:x>", "<http://e/\u{e9}>", "<http://e/\\u00e9>", "_:b0", "_:a.b"],
            &["<>", "<a>", "<http://e/a b>", "http://e/a", "_:", "_:a.", "ex:a"],
        ),
        5 => quoted,
        3 => token(
            &["1", "-1", "+1", "1.5", ".5", "1e3", "1.0E-3", "true", "false", "-1.5e+3"],
            &["1.", "+", "TRUE", "1.5.5", "1e", "abc"],
        ),
    ];
    let padded = (leaf, token(&["", "", "", "", " "], &["\u{a0}"]))
        .prop_map(|(cell, pad)| format!("{pad}{cell}{pad}"));
    prop_oneof![
        12 => padded.clone(),
        1 => (node(), padded).prop_map(|(s, o)| format!("<<( {s} <http://e/p> {o} )>>")),
        1 => select(&["", " "][..]).prop_map(str::to_owned),
    ]
    .boxed()
}

fn tsv_doc() -> impl Strategy<Value = (String, bool)> {
    let eol = || {
        token(
            &["\n", "\n", "\n", "\r\n"],
            &["\r", "\n\n", "\t\n", "\n\t\t\n"],
        )
    };
    let sigil = || token(&["?", "?", "$"], &["", "? "]);
    let table = (
        grid(tsv_cell()),
        prop::collection::vec(sigil(), VARS.len()),
        prop::collection::vec(eol(), 6),
        any::<bool>(),
        prop::bool::weighted(0.04),
    )
        .prop_map(|((n, rows), sigils, ends, last, repeated)| {
            let mut vars: Vec<String> = (0..n)
                .map(|i| format!("{}{}", sigils[i], VARS[i]))
                .collect();
            if repeated {
                vars.extend(vars.first().cloned());
            }
            let mut lines = vec![vars.join("\t")];
            for r in rows {
                let cells: Vec<String> = r.into_iter().map(Option::unwrap_or_default).collect();
                lines.push(cells.join("\t"));
            }
            let count = lines.len();
            let mut text = String::new();
            for (i, line) in lines.iter().enumerate() {
                text.push_str(line);
                if last || i + 1 < count {
                    text.push_str(&ends[i]);
                }
            }
            (text, false)
        });
    let odd = token(
        &[
            "true", "false\n", "TRUE\r\n", "\n\n", "\n", "", "\n\n\n", " true \n",
        ],
        &["\n\t\n", "true\nfalse\n", "?", "?s\n\t\n", "?s\t?s\n"],
    )
    .prop_map(|d| (d, false));
    prop_oneof![9 => table, 1 => odd]
}

// ------------------------------------------------------------------ XML ------

fn xml_text() -> BoxedStrategy<String> {
    let piece = token(
        &[
            "x",
            " ",
            "a b",
            "\n",
            "\u{e9}\u{1f600}",
            "&lt;",
            "&amp;",
            "&gt;&quot;&apos;",
            "&#65;",
            "&#x1F600;",
            "'\"",
            "&#10;",
            "&#x20;",
            "&#13;",
            "\t",
            "\r\n",
            "\r",
            "<!-- <c> -->",
        ],
        &["&nope;", "&", "&#xD800;", "&#;", "<b/>", "]]>"],
    );
    prop::collection::vec(piece, 0..4)
        .prop_map(|p| p.concat())
        .boxed()
}

/// A term with `NS` before the name of each element.
fn xml_term() -> BoxedStrategy<(String, bool)> {
    let exact = |s: String| (s, false);
    let uri = token(
        &[
            "http://e/a",
            " urn:x ",
            "http://e/?a&amp;b",
            "http://e/\u{e9}",
            "\n http://e/ \n",
        ],
        &["", "a", "http://e/a b"],
    )
    .prop_map(|i| format!("<NSuri>{i}</NSuri>"));
    let bnode = token(&["b0", " b1 ", "a.b"], &["a b", "-"])
        .prop_map(|l| format!("<NSbnode>{l}</NSbnode>"));
    let attributes = prop_oneof![
        5 => Just(""),
        3 => Just(" xml:lang=\"en\""),
        1 => Just(" xml:lang='EN-us'"),
        1 => Just(" xml:lang=\"ar\" its:dir=\"rtl\""),
        3 => Just(" datatype=\"http://www.w3.org/2001/XMLSchema#integer\""),
        1 => Just(" datatype = 'http://e/?a&amp;b' "),
    ];
    let literal =
        (attributes, xml_text()).prop_map(|(a, t)| format!("<NSliteral{a}>{t}</NSliteral>"));
    let empty =
        select(&["<NSliteral/>", "<NSliteral xml:lang=\"en\" />"][..]).prop_map(str::to_owned);
    // a language with another datatype, which `sparesults` ignores
    let contradictory = select(
        &[
            "<NSliteral xml:lang=\"en\" datatype=\"http://www.w3.org/2001/XMLSchema#integer\">1</NSliteral>",
            "<NSliteral its:dir=\"ltr\">x</NSliteral>",
            "<NSliteral datatype=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#langString\">x</NSliteral>",
        ][..],
    )
    .prop_map(|s| (s.to_owned(), true));
    let leaf = prop_oneof![
        40 => uri.prop_map(exact),
        20 => bnode.prop_map(exact),
        60 => literal.prop_map(exact),
        5 => empty.prop_map(exact),
        1 => contradictory,
    ];
    leaf.prop_recursive(2, 4, 1, |inner| {
        let node = token(
            &["<NSuri>http://e/s</NSuri>", "<NSbnode>b</NSbnode>"],
            &["<NSliteral>x</NSliteral>", ""],
        );
        (node, inner).prop_map(|(s, (o, lax))| {
            let p = "<NSpredicate><NSuri>http://e/p</NSuri></NSpredicate>";
            (
                format!(
                    "<NStriple><NSsubject>{s}</NSsubject>\n{p}<NSobject>{o}</NSobject></NStriple>"
                ),
                lax,
            )
        })
    })
    .boxed()
}

/// `sparesults` ignores a document type, and text between the elements.
fn bare(prologue: &str) -> bool {
    matches!(prologue, "x" | "<!DOCTYPE sparql>")
}

fn xml_doc() -> impl Strategy<Value = (String, bool)> {
    let prologue = token(
        &[
            "",
            "<?xml version=\"1.0\"?>\n",
            "<?xml version='1.0' encoding='UTF-8'?><!-- c -->",
        ],
        &["x", "<!DOCTYPE sparql>"],
    );
    let grid = (0usize..=VARS.len()).prop_flat_map(|n| {
        let row = prop::collection::vec(prop::option::weighted(0.7, xml_term()), n..=n);
        (Just(n), prop::collection::vec(row, 0..4))
    });
    let gap = || token(&["", "", "\n", "  ", "<!-- c -->"], &["x"]);
    let table = (
        prologue.clone(),
        grid,
        gap(),
        any::<bool>(),
        select(
            &[
                "",
                "",
                "",
                "<NSlink href=\"http://e/meta\"/>",
                "<NSlink href='a>\"b'></NSlink>",
            ][..],
        ),
        prop::bool::weighted(0.04),
    )
        .prop_map(|(prologue, (n, rows), gap, qualified, link, repeated)| {
            let mut lax = gap == "x" || bare(&prologue);
            let mut vars: Vec<&str> = VARS[..n].to_vec();
            if repeated {
                vars.extend(vars.first().copied());
            }
            let mut s = format!("{prologue}<NSsparql XMLNS>{gap}<NShead>");
            for v in vars {
                s.push_str(&format!("<NSvariable name=\"{v}\"/>{gap}"));
            }
            s.push_str(&format!("{link}</NShead>{gap}<NSresults>{gap}"));
            for row in rows {
                s.push_str("<NSresult>");
                for (v, cell) in VARS.iter().zip(row) {
                    let Some((cell, is_lax)) = cell else { continue };
                    lax |= is_lax;
                    s.push_str(&format!(
                        "{gap}<NSbinding name='{v}'>{gap}{cell}{gap}</NSbinding>"
                    ));
                }
                s.push_str(&format!("</NSresult>{gap}"));
            }
            s.push_str(&format!("</NSresults>{gap}</NSsparql>{gap}"));
            (named(&s, qualified), lax)
        });
    let boolean = (
        prologue,
        token(&["true", " false\n", "true"], &["", "1", "TRUE", "<a/>"]),
        any::<bool>(),
    )
        .prop_map(|(prologue, b, qualified)| {
            let s =
                format!("{prologue}<NSsparql XMLNS><NShead/><NSboolean>{b}</NSboolean></NSsparql>");
            (named(&s, qualified), bare(&prologue))
        });
    prop_oneof![9 => table, 1 => boolean]
}

/// The elements in the default namespace, or `qualified` with a prefix for it.
fn named(text: &str, qualified: bool) -> String {
    let (prefix, declared) = if qualified {
        ("s:", "xmlns:s")
    } else {
        ("", "xmlns")
    };
    text.replace(
        "XMLNS",
        &format!(
            "{declared}=\"http://www.w3.org/2005/sparql-results#\" \
                 xmlns:its=\"http://www.w3.org/2005/11/its\""
        ),
    )
    .replace("NS", prefix)
}

proptest! {
    #![proptest_config(cases(3000))]

    #[test]
    fn json_results_agree_with_sparesults(doc in results_doc(json_doc())) {
        check_results(QueryResultsFormat::Json, &doc)?;
    }

    #[test]
    fn tsv_results_agree_with_sparesults(doc in results_doc(tsv_doc())) {
        check_results(QueryResultsFormat::Tsv, &doc)?;
    }

    #[test]
    fn xml_results_agree_with_sparesults(doc in results_doc(xml_doc())) {
        check_results(QueryResultsFormat::Xml, &doc)?;
    }
}

// ------------------------------------------------------------------ Thrift ------

fn term() -> BoxedStrategy<Term> {
    let iri = || {
        select(&["http://e/a", "urn:x", "http://e/\u{e9}", "http://e/~"][..])
            .prop_map(NamedNode::new_unchecked)
    };
    let bnode = || select(&["b0", "a.b", "\u{e9}"][..]).prop_map(BlankNode::new_unchecked);
    let value = || {
        prop::collection::vec(
            select(&["x", "\u{e9}\u{1f600}", "\n", "\0", "\""][..]),
            0..60,
        )
        .prop_map(|p| p.concat())
    };
    let literal = prop_oneof![
        value().prop_map(Literal::new_simple_literal),
        (value(), select(&["en", "en-us"][..]))
            .prop_map(|(v, l)| Literal::new_language_tagged_literal(v, l).unwrap()),
        (value(), any::<bool>()).prop_map(|(v, ltr)| {
            let direction = if ltr {
                BaseDirection::Ltr
            } else {
                BaseDirection::Rtl
            };
            Literal::new_directional_language_tagged_literal(v, "ar", direction).unwrap()
        }),
        (value(), iri()).prop_map(|(v, d)| Literal::new_typed_literal(v, d)),
    ];
    let leaf = prop_oneof![
        2 => iri().prop_map(Term::from),
        1 => bnode().prop_map(Term::from),
        4 => literal.prop_map(Term::from),
    ];
    leaf.prop_recursive(4, 8, 1, move |inner| {
        let subject = prop_oneof![
            iri().prop_map(NamedOrBlankNode::from),
            bnode().prop_map(NamedOrBlankNode::from),
        ];
        (subject, iri(), inner).prop_map(|(s, p, o)| Term::Triple(Box::new(Triple::new(s, p, o))))
    })
    .boxed()
}

fn read_thrift(bytes: &[u8]) -> Read {
    let mut borrowed = Vec::new();
    let b = parse_sparql_thrift_borrowed::<Error>(bytes, |row| {
        borrowed.push(
            row.iter()
                .map(|c| c.map(BorrowedTerm::into_owned))
                .collect(),
        );
        Ok(())
    });
    let mut owned = Vec::new();
    let o = parse_sparql_thrift_owned::<Error>(bytes, |row| {
        owned.push(row);
        Ok(())
    });
    (
        finish_borrowed(b.map(ResultsHeader::Solutions), borrowed),
        o.map(|vars| Table {
            header: ResultsHeader::Solutions(vars),
            rows: owned,
        })
        .map_err(|e| e.to_string()),
    )
}

/// A cell of a kind that Jena writes for a value: field 10 is an `i64`, 11 a `double` and
/// 12 a struct of an `i64` value and an `i32` scale.
#[derive(Clone, Debug)]
enum Value {
    Integer(i64),
    Double(f64),
    Decimal(i64, i64),
}

fn thrift_values(values: &[Value]) -> Vec<u8> {
    fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    let zigzag = |out: &mut Vec<u8>, v: i64| varint(out, ((v << 1) ^ (v >> 63)) as u64);
    // the header: a list of one `RDF_VAR` with the name `x`
    let mut out = vec![0x19, 0x1c, 0x18, 1, b'x', 0, 0];
    for v in values {
        // a row: a list of one `RDF_Term`
        out.extend([0x19, 0x1c]);
        match *v {
            Value::Integer(i) => {
                out.push(0xa6);
                zigzag(&mut out, i);
            }
            Value::Double(d) => {
                out.push(0xb7);
                out.extend(d.to_le_bytes());
            }
            Value::Decimal(value, scale) => {
                out.extend([0xcc, 0x16]);
                zigzag(&mut out, value);
                out.push(0x15);
                zigzag(&mut out, scale);
                out.push(0);
            }
        }
        out.extend([0, 0]);
    }
    out
}

/// `value` times ten to the power of `-scale`, digit by digit.
fn decimal(value: i64, scale: i64) -> String {
    let mut digits = value.unsigned_abs().to_string();
    for _ in scale..0 {
        digits.push('0');
    }
    while (digits.len() as i64) <= scale {
        digits.insert(0, '0');
    }
    if scale > 0 {
        digits.insert(digits.len() - scale as usize, '.');
    }
    format!("{}{digits}", if value < 0 { "-" } else { "" })
}

proptest! {
    #![proptest_config(cases(1500))]

    #[test]
    fn thrift_results_round_trip(
        (vars, rows) in (0usize..=VARS.len()).prop_flat_map(|n| {
            let row = prop::collection::vec(prop::option::weighted(0.8, term()), n..=n);
            (Just(VARS[..n].iter().map(|v| (*v).to_owned()).collect::<Vec<_>>()),
             prop::collection::vec(row, 0..4))
        }),
        cut in any::<usize>(),
        (at, byte) in (any::<usize>(), any::<u8>()),
    ) {
        let mut writer = ThriftResults::new(Vec::new(), &vars).unwrap();
        for row in &rows {
            writer.row(row).unwrap();
        }
        let bytes = writer.finish().unwrap();
        let triples = rows.iter().flatten().flatten().any(Term::is_triple);
        let read = read_thrift(&bytes);
        readers_agree("the rows", &read, triples)?;
        prop_assert_eq!(read.1, Ok(Table { header: ResultsHeader::Solutions(vars), rows }));

        // damaged, the readers still agree, and neither panics
        let read = read_thrift(&bytes[..cut % (bytes.len() + 1)]);
        readers_agree("the cut rows", &read, triples)?;
        let mut changed = bytes;
        let at = at % changed.len();
        changed[at] = byte;
        readers_agree("the changed rows", &read_thrift(&changed), true)?;
    }

    #[test]
    fn thrift_values_have_their_lexical_forms(
        values in prop::collection::vec(
            prop_oneof![
                1 => any::<i64>().prop_map(Value::Integer),
                1 => any::<f64>().prop_map(Value::Double),
                4 => (
                    prop_oneof![any::<i64>(), -200i64..200],
                    prop_oneof![
                        8 => -20i64..30,
                        2 => select(&[-1000i64, 1000, 999, -999][..]),
                        1 => select(&[-1001i64, 1001, 1 << 32, -(1 << 32), i64::MAX, i64::MIN][..]),
                    ],
                ).prop_map(|(v, s)| Value::Decimal(v, s)),
            ],
            0..5,
        ),
    ) {
        let read = read_thrift(&thrift_values(&values));
        readers_agree("the values", &read, false)?;
        if values.iter().any(|v| matches!(v, Value::Decimal(_, s) if s.unsigned_abs() > 1000)) {
            prop_assert!(read.1.is_err(), "a scale out of bounds was read");
            return Ok(());
        }
        let rows = values
            .iter()
            .map(|v| {
                let (lexical, datatype) = match *v {
                    Value::Integer(i) => (i.to_string(), xsd::INTEGER),
                    Value::Double(d) => (format!("{d:E}"), xsd::DOUBLE),
                    Value::Decimal(v, s) => (decimal(v, s), xsd::DECIMAL),
                };
                vec![Some(Literal::new_typed_literal(lexical, datatype).into())]
            })
            .collect();
        let header = ResultsHeader::Solutions(vec!["x".to_owned()]);
        prop_assert_eq!(read.1, Ok(Table { header, rows }));
    }
}

// ---------------------------------------------------------------------------
// Minimized documents that a fast reader once read differently
// ---------------------------------------------------------------------------

#[test]
fn turtle_byte_order_mark_and_unspaced_empty_prefix() {
    for (text, valid) in [
        // `oxttl` and the loader refuse a byte order mark, and the borrowed reader dropped it
        ("\u{feff}<http://e/s> <http://e/p> 1 .", false),
        // every fast reader wanted white space between `@prefix` and `:`
        ("@prefix:<http://e/ns#>. :s :p :o .", true),
        ("@prefix:<http://e/ns#>.@prefix:<http://f/>.:s :p 1 .", true),
        ("@prefix\u{e9}:<http://e/>. \u{e9}:s \u{e9}:p 1 .", true),
        ("@base:<http://e/> .", false),
        ("PREFIX:<http://e/> :s :p :o .", false),
    ] {
        check_both_modes(text, valid, valid);
    }
}

#[test]
fn turtle_names_that_extend_an_authority() {
    // the fast readers did not check these in lenient mode
    for (text, valid, lenient) in [
        ("@prefix e: <#> . e:s e:p 1 .", false, false),
        ("@prefix e: <http://> . e:a\\. e:p 1 .", true, true),
        ("@prefix e: <http://a> . e:b e:p 1 .", true, true),
        ("@prefix e: <http://e/b[> . e:b e:p 1 .", false, true),
        // and one panicked at an escaped character of more than one byte
        ("@prefix e: <http://e/> . e:a\\\u{a0} e:p 1 .", false, false),
        // nor did they check that an IRI does not start with a second `<`
        ("@prefix e: <<http://e/> .", false, false),
    ] {
        check_both_modes(text, valid, lenient);
    }
}

/// Fail unless every reader and `oxttl` accept or refuse `text` as `strict` and `lenient` say.
fn check_both_modes(text: &str, strict: bool, lenient: bool) {
    for (is_lenient, valid) in [(false, strict), (true, lenient)] {
        for format in [RdfFormat::Turtle, RdfFormat::TriG] {
            let input = Input {
                text: text.to_owned(),
                format,
                lenient: is_lenient,
                base: None,
                graph: None,
                min_chunk: 1,
            };
            assert_eq!(oracle(&input).quads.is_ok(), valid, "{text:?}");
            check_turtle(&input).unwrap();
        }
    }
}

/// Fail unless both readers and `sparesults` accept or refuse `text` as `valid` says.
fn check_minimized(format: QueryResultsFormat, text: &str, valid: bool) {
    let doc = ResultsDoc {
        text: text.to_owned(),
        lax: false,
        edited: false,
    };
    assert_eq!(
        read_results(format, text.as_bytes()).1.is_ok(),
        valid,
        "{text:?}"
    );
    check_results(format, &doc).unwrap();
}

#[test]
fn json_solutions_need_declared_variables() {
    for (text, valid) in [
        (r#"{"head":{},"results":{"bindings":[]}}"#, false),
        (r#"{"results":{"bindings":[]},"head":{"link":[]}}"#, false),
        (r#"{"head":{"vars":[]},"results":{"bindings":[{}]}}"#, true),
        (r#"{"head":{},"boolean":true}"#, true),
    ] {
        check_minimized(QueryResultsFormat::Json, text, valid);
    }
}

#[test]
fn tsv_literals_may_have_space_before_their_suffix() {
    for (text, valid) in [
        ("?s\n\"x\" @en\n", true),
        ("?s\n\"x\" ^^ <http://e/d>\n", true),
        ("?s\n\"\\n\"  ^^<http://e/d>\n", true),
        ("?s\n\"x\" y\n", false),
    ] {
        check_minimized(QueryResultsFormat::Tsv, text, valid);
    }
}

#[test]
fn xml_results_text_attributes_and_repeated_variables() {
    let doc = |head: &str, cell: &str| {
        format!(
            "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\"><head>{head}</head>\
             <results><result><binding name=\"s\">{cell}</binding></result></results></sparql>"
        )
    };
    let s = "<variable name=\"s\"/>";
    let uri = "<uri>http://e/a</uri>";
    for (head, cell, valid) in [
        // white space around an IRI and a label was refused
        (s, "<uri>\n  http://e/a\n</uri>", true),
        (s, "<uri> http://e/?a&amp;b </uri>", true),
        (s, "<bnode> b </bnode>", true),
        // so was a comment in the middle of the text
        (s, "<literal>a<!-- <b> -->b</literal>", true),
        // a `>` in an attribute ended the tag
        ("<variable name=\"s\"/><link href=\"a>b\"/>", uri, true),
        // a name could have more than one prefix
        ("<a:b:variable name=\"s\"/>", uri, false),
        // a variable could be declared twice
        ("<variable name=\"s\"/><variable name=\"s\"/>", uri, false),
    ] {
        check_minimized(QueryResultsFormat::Xml, &doc(head, cell), valid);
    }

    // Line endings were kept as they were, and the end of a text after a comment was lost.
    for (text, value) in [
        ("a\r\nb\rc", "a\nb\nc"),
        ("a&#13;\r\n", "a\r\n"),
        ("a<!-- c --> ", "a "),
        (" ", " "),
    ] {
        let text = doc(s, &format!("<literal>{text}</literal>"));
        let (borrowed, owned) = read_results(QueryResultsFormat::Xml, text.as_bytes());
        let want = Table {
            header: ResultsHeader::Solutions(vec!["s".to_owned()]),
            rows: vec![vec![Some(Literal::new_simple_literal(value).into())]],
        };
        assert_eq!(borrowed.unwrap().as_ref(), Ok(&want));
        assert_eq!(owned.as_ref(), Ok(&want));
    }
}

#[test]
fn borrowed_thrift_results_hold_decimals() {
    let (borrowed, owned) = read_thrift(&thrift_values(&[
        Value::Decimal(12345, 2),
        Value::Decimal(-5, 3),
        Value::Decimal(42, -2),
    ]));
    let borrowed = borrowed.unwrap();
    assert_eq!(borrowed, owned);
    let cells: Vec<String> = borrowed
        .unwrap()
        .rows
        .iter()
        .map(|r| r[0].as_ref().unwrap().to_string())
        .collect();
    let decimal = |lexical| format!("\"{lexical}\"^^<http://www.w3.org/2001/XMLSchema#decimal>");
    assert_eq!(cells, ["123.45", "-0.005", "4200"].map(decimal));
}
