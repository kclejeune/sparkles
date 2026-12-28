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
use proptest::test_runner::TestRunner;
use quick_xml::events::{BytesStart, Event};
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
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

// ---------------------------------------------------------------------------
// Configuration and shared strategies
// ---------------------------------------------------------------------------

/// Run `check` on values of `strategy`: `base` of them, scaled by `PROPTEST_CASES` over
/// proptest's default of 256. The answer is their number. The macro of proptest would take
/// the variable for the number itself.
fn run<S: Strategy>(
    base: u32,
    strategy: S,
    check: impl Fn(S::Value) -> Result<(), TestCaseError>,
) -> u32 {
    let scale = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(256);
    let cases = u32::try_from((u64::from(base) * scale / 256).max(1)).unwrap_or(u32::MAX);
    let mut runner = TestRunner::new(ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    });
    if let Err(e) = runner.run(&strategy, check) {
        panic!("{e}");
    }
    cases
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

/// `token` without the bad ones unless the document is to be `spoiled`. A document has dozens
/// of tokens, so nearly every one with a chance of a bad token in each place has one.
fn pick(
    spoiled: bool,
    good: &'static [&'static str],
    bad: &'static [&'static str],
) -> BoxedStrategy<String> {
    token(good, if spoiled { bad } else { &[] })
}

fn spoiled() -> impl Strategy<Value = bool> {
    prop::bool::weighted(0.4)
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
                // `oxttl` does not count the line breaks that a string may hold here. At the
                // end of a block, it names the first line of a statement without an end.
                let unfinished = path == "blocks" && got.contains("Unexpected end of file");
                prop_assert!(
                    line >= line_of(first) || unfinished,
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

fn nt_iri(spoiled: bool) -> BoxedStrategy<String> {
    pick(
        spoiled,
        &[
            "<http://e/s>",
            "<http://e/p>",
            "<http://e/o#f>",
            "<urn:x:1>",
            "<http://e/caf\u{e9}>",
            "<http://e/\\u0061>",
            "<http://e/\\U0001F600>",
            "<http://e/~a'b(c)*!$&%20;=@,>",
            "<mailto:a@b>",
            "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>",
        ],
        &[
            "<>",
            "<a>",
            "<http://e/?q=[1]>",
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

fn nt_bnode(spoiled: bool) -> BoxedStrategy<String> {
    pick(
        spoiled,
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

fn string_piece(spoiled: bool) -> BoxedStrategy<String> {
    pick(
        spoiled,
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

fn lang_suffix(spoiled: bool) -> BoxedStrategy<String> {
    pick(
        spoiled,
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

fn nt_literal(spoiled: bool) -> BoxedStrategy<String> {
    let suffix = prop_oneof![
            4 => Just(String::new()),
            3 => lang_suffix(spoiled),
            2 => nt_iri(spoiled).prop_map(|i| format!("^^{i}")),
            2 => pick(
    spoiled,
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
    let raw = pick(spoiled, &["", "", "", "'"], &["\n", "\r", "\""]);
    (
        prop::collection::vec(string_piece(spoiled), 0..4),
        raw,
        suffix,
    )
        .prop_map(|(body, raw, suffix)| format!("\"{}{raw}\"{suffix}", body.concat()))
        .boxed()
}

fn nt_term(spoiled: bool) -> BoxedStrategy<String> {
    prop_oneof![4 => nt_iri(spoiled), 2 => nt_bnode(spoiled), 5 => nt_literal(spoiled)].boxed()
}

fn gap(spoiled: bool) -> BoxedStrategy<String> {
    pick(
        spoiled,
        &[" ", " ", " ", "\t", "  \t ", ""],
        &["\u{a0}", "\u{c}"],
    )
}

/// A line of N-Quads, or of N-Triples unless `quads`, where only a spoiled one has a graph.
fn nt_line(spoiled: bool, quads: bool) -> BoxedStrategy<String> {
    // a term where another kind belongs
    let misplaced = |right: BoxedStrategy<String>, wrong: BoxedStrategy<String>| {
        if spoiled {
            prop_oneof![40 => right, 1 => wrong].boxed()
        } else {
            right
        }
    };
    let node = || {
        let right = prop_oneof![2 => nt_iri(spoiled), 1 => nt_bnode(spoiled)];
        misplaced(right.boxed(), nt_literal(spoiled))
    };
    let predicate = || {
        let wrong = prop_oneof![nt_bnode(spoiled), nt_literal(spoiled)];
        misplaced(nt_iri(spoiled), wrong.boxed())
    };
    let quoted = (node(), predicate(), nt_term(spoiled), gap(spoiled))
        .prop_map(|(s, p, o, g)| format!("<<({g}{s}{g}{p}{g}{o}{g})>>"));
    let object = prop_oneof![20 => nt_term(spoiled), 1 => quoted];
    let graph = match (quads, spoiled) {
        (true, _) => prop_oneof![
            5 => Just(String::new()),
            2 => nt_iri(spoiled),
            1 => nt_bnode(spoiled),
        ]
        .boxed(),
        (false, true) => prop_oneof![40 => Just(String::new()), 1 => nt_iri(spoiled)].boxed(),
        (false, false) => Just(String::new()).boxed(),
    };
    let end = pick(
        spoiled,
        &[".", ".", ".", " .", ". ", ".\t# comment", ".#~<<{|\""],
        &["", "..", ". .", ";", ". x", "?"],
    );
    let gaps = (gap(spoiled), gap(spoiled), gap(spoiled), gap(spoiled));
    let statement = (node(), predicate(), object, graph, gaps, end).prop_map(
        |(s, p, o, graph, (a, b, c, d), end)| format!("{a}{s}{b}{p}{c}{o}{d}{graph}{end}"),
    );
    prop_oneof![
        12 => statement,
        1 => pick(spoiled, &["", " \t", "# a comment", "  #", "#\u{e9} \"<<"], &["x", ".", "\u{feff}"]),
        1 => pick(
            spoiled,
            &["#"],
            // `oxttl` has no version in the line formats
            &["VERSION \"1.2\"", "version '1.2'", "@version \"1.2\" .", "VERSION 1.2"],
        ),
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
    (any::<bool>(), spoiled()).prop_flat_map(|(quads, spoiled)| {
        let format = if quads {
            RdfFormat::NQuads
        } else {
            RdfFormat::NTriples
        };
        (
            joined_lines(nt_line(spoiled, quads), 10),
            edits(),
            prop::bool::weighted(0.3),
            graph_name(),
            1usize..120,
        )
            .prop_map(move |(text, edits, lenient, graph, min_chunk)| Input {
                text: edited(text, &edits),
                format,
                lenient,
                base: None,
                graph,
                min_chunk,
            })
    })
}

/// `message` with the line counted from the start of the document. The block reader names the
/// offset of a block in the document and counts lines within the block.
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

/// `agree` for a borrowed reader, which has no form for the triple terms of RDF 1.2 and may
/// refuse a document for one. All the syntax of RDF 1.2 that it refuses gives a triple term,
/// so a document that `oxttl` reads must have one among its quads.
fn agree_borrowed(
    path: &str,
    input: &Input,
    got: Result<(Vec<Vec<Quad>>, Prefixes), Error>,
    want: &Oracle,
    cut: bool,
) -> Result<(), TestCaseError> {
    if let Err(e @ Error::Unsupported(_)) = &got {
        let holds = match &want.quads {
            Ok((quads, _)) => quads.iter().any(|q| q.object.is_triple()),
            Err(_) => ["<<", "{|", "~"].iter().any(|t| input.text.contains(t)),
        };
        prop_assert!(holds, "{path}: {e} of a document without a triple term");
        return Ok(());
    }
    agree(path, input, got.map_err(|e| e.to_string()), want, cut)
}

/// How many of `pieces` hold a quad.
fn filled(pieces: &[Vec<Quad>]) -> usize {
    pieces.iter().filter(|p| !p.is_empty()).count()
}

/// Compare every reader of `input` with `oxttl`. The answer is whether strict mode read the
/// document in more than one piece.
fn check_lines(input: &Input) -> Result<bool, TestCaseError> {
    let want = oracle(input);
    let mut cut = false;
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
    let got = got.map(|()| (vec![quads], Prefixes::new()));
    agree_borrowed("borrowed", input, got, &want, false)?;
    if !input.lenient {
        let got = parse_lines_parallel_borrowed_in_chunks::<Error, Vec<Quad>, _, _>(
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
        );
        // the pieces come back in the order of the document
        cut = got.as_ref().is_ok_and(|w| filled(w) > 1);
        let got = got.map(|w| (vec![w.concat()], Prefixes::new()));
        agree_borrowed("borrowed, 4 threads", input, got, &want, true)?;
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
                return Ok(cut);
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
    Ok(cut)
}

/// Run `check` on inputs, and fail also when fewer than one in `least` of them were read by
/// strict mode in more than one piece. A document that strict mode refuses, or that is not
/// cut, says little about the parallel readers.
fn check_inputs(
    base: u32,
    strategy: impl Strategy<Value = Input>,
    least: u32,
    check: impl Fn(&Input) -> Result<bool, TestCaseError>,
) {
    let cut = Cell::new(0);
    let cases = run(base, strategy, |input| {
        cut.set(cut.get() + u32::from(check(&input)?));
        Ok(())
    });
    let cut = cut.get();
    println!("strict mode read {cut} of {cases} documents in pieces");
    // a few cases say nothing about the share
    assert!(cases < 500 || cut >= cases / least, "only {cut} of {cases}");
}

#[test]
fn line_formats_agree_with_oxttl() {
    check_inputs(3000, nt_input(), 10, check_lines);
}

// ---------------------------------------------------------------------------
// Turtle and TriG
// ---------------------------------------------------------------------------

fn ttl_iri(spoiled: bool) -> BoxedStrategy<String> {
    prop_oneof![
            3 => nt_iri(spoiled),
            1 => pick(
    spoiled,
                &["<a>", "<>", "<#f>", "<../b?q>", "<//h/p>", "<a:b>", "<~x>", "<a\\u0062>"],
                &["<:a>", "<a b>", "<\\u003c>"],
            ),
            5 => pick(
    spoiled,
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
                    "ex:\\-\\-",
                    "e.x:a",
                    "e-x:a",
                    "\u{e9}:a",
                    "prefix:a",
                    "base:a",
                    "graph:a",
                    "a:a",
                    "true:a",
                ],
                &[
                    "nope:a",
                    "odd:a",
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
                "ex:-\\-",
                    "ex:\\.a",
                    "ex",
                ],
            ),
        ]
    .boxed()
}

fn ttl_literal(spoiled: bool) -> BoxedStrategy<String> {
    let quote = select(&["\"", "'", "\"\"\"", "'''"][..]);
    let piece = prop_oneof![
        8 => string_piece(spoiled),
        1 => pick(spoiled, &["'", "\\\"", "\\'"], &["\"", "\n", "\r"]),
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
    let space = pick(
        spoiled,
        &["", "", "", " ", "\n", "#c\n", " # @en ^^\r"],
        &["\u{a0}"],
    );
    let suffix = prop_oneof![
        3 => Just(String::new()),
        3 => (space.clone(), lang_suffix(spoiled)).prop_map(|(s, l)| format!("{s}{l}")),
        3 => (space.clone(), space, ttl_iri(spoiled)).prop_map(|(a, b, i)| format!("{a}^^{b}{i}")),
        1 => pick(
            spoiled,
            &["^^ex:d"],
            &["^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString>"],
        ),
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
        2 => pick(
spoiled,
            &[
                "1", "-5", "+1.5", ".5", "1e3", "1.E3", "1.0e-7", "-.5E+1", "true", "false", "007",
            ],
            &["1.", "1e", "+", "-", "1.5.6", "TRUE", "1x", ".", "1e+", "--1", "truex", ".e1"],
        ),
    ]
    .boxed()
}

fn space(spoiled: bool) -> BoxedStrategy<String> {
    pick(
        spoiled,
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
fn maybe_space(spoiled: bool) -> BoxedStrategy<String> {
    prop_oneof![2 => Just(String::new()), 3 => space(spoiled)].boxed()
}

fn ttl_term(spoiled: bool) -> BoxedStrategy<String> {
    let leaf = prop_oneof![
        5 => ttl_iri(spoiled),
        2 => nt_bnode(spoiled),
        5 => ttl_literal(spoiled),
        1 => pick(spoiled, &["[]", "()", "[ ]", "[#c\n]", "( \n)"], &["[", "(", "]", ")"]),
    ];
    leaf.prop_recursive(3, 12, 3, move |inner| {
        prop_oneof![
            (
                prop::collection::vec((inner.clone(), maybe_space(spoiled)), 1..4),
                maybe_space(spoiled)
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
            (
                po_list(spoiled, inner.clone()),
                maybe_space(spoiled),
                maybe_space(spoiled)
            )
                .prop_map(|(po, a, b)| format!("[{a}{po}{b}]")),
        ]
    })
    .boxed()
}

fn verb(spoiled: bool) -> BoxedStrategy<String> {
    prop_oneof![
        8 => ttl_iri(spoiled),
        4 => Just("a".to_owned()),
        1 => pick(spoiled, &["a"], &["A", "_:b", "\"p\"", "[]", "1", "true"]),
    ]
    .boxed()
}

fn po_list(
    spoiled: bool,
    object: impl Strategy<Value = String> + Clone + 'static,
) -> BoxedStrategy<String> {
    let objects = (
        object.clone(),
        prop::collection::vec((maybe_space(spoiled), object), 0..2),
    );
    let one = (verb(spoiled), maybe_space(spoiled), objects).prop_map(|(v, gap, (first, more))| {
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
    let separator = pick(
        spoiled,
        &[" ;", ";", ";\n", "; ;", " ; # c\n"],
        &[",;", "; ,"],
    );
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

fn triples(spoiled: bool) -> BoxedStrategy<String> {
    let subject = prop_oneof![
        8 => ttl_iri(spoiled),
        2 => nt_bnode(spoiled),
        1 => if spoiled {
            ttl_term(spoiled)
        } else {
            pick(spoiled, &["[]", "(1 \"b\")", "[ ex:p [] ]", "()"], &[])
        },
    ];
    prop_oneof![
        20 => (subject, space(spoiled), po_list(spoiled, ttl_term(spoiled))).prop_map(|(s, gap, po)| format!("{s}{gap}{po}")),
        1 => (po_list(spoiled, ttl_term(spoiled)), maybe_space(spoiled)).prop_map(|(po, gap)| format!("[{gap}{po}]")),
        1 => pick(
spoiled,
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

fn directive(spoiled: bool) -> BoxedStrategy<String> {
    let label = || {
        pick(
            spoiled,
            &[
                "ex:", "ex:", ":", "e.x:", "e-x:", "\u{e9}:", "prefix:", "base:", "graph:", "a:",
                "true:", "odd:", "new:",
            ],
            &["ex", "e.:", "_:", "ex:a", "1:", "ex :"],
        )
    };
    let namespace = || {
        pick(
            spoiled,
            &[
                "<http://e/ns#>",
                "<http://f/>",
                "<http://e/\\u0061/>",
                "<rel/>",
                "<#>",
                "<>",
                "<http://e/caf\u{e9}/>",
                "<http://e/ns>",
                "<x:>",
            ],
            &[
                "<http://e/a b>",
                "<http://e/~<x/>",
                "ex:a",
                "<http://e",
                "\"x\"",
                "<http://e/%>",
            ],
        )
    };
    let gap = || pick(spoiled, &[" ", " ", "\t", "#c\n", " # x\r"], &[""]);
    let base = pick(
        spoiled,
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
        6 => (label(), namespace(), gap(), maybe_space(spoiled)).prop_map(|(l, n, g, m)| {
            format!("@prefix{g}{l}{m}{n}{m}.")
        }),
        4 => (
            select(&["PREFIX", "prefix", "Prefix"][..]),
            gap(),
            label(),
            maybe_space(spoiled),
            namespace(),
        )
            .prop_map(|(k, g, l, m, n)| format!("{k}{g}{l}{m}{n}")),
        2 => (gap(), base.clone(), maybe_space(spoiled)).prop_map(|(g, b, m)| format!("@base{g}{b}{m}.")),
        2 => (select(&["BASE", "base"][..]), maybe_space(spoiled), base)
            .prop_map(|(k, g, b)| format!("{k}{g}{b}")),
        1 => pick(
spoiled,
            &["VERSION \"1.2\"", "@version '1.2' .", "version \"1.2\""],
            &["VERSION 1.2", "@version \"1.2\"", "@PREFIX ex: <x:> .", "@Base <x:> .", "VERSION \"\"\"1.2\"\"\""],
        ),
    ]
    .boxed()
}

/// The prefixes that most documents need, so that they are not all refused.
const PREAMBLE: &str = "@prefix ex: <http://ex/> .\n@prefix : <http://d/#> .\nPREFIX e.x: <http://ex.x/>\n\
    PREFIX e-x: <http://ex-x/>\n@prefix \u{e9}: <http://e9/> . @prefix prefix: <http://prefix/> .\n\
    prefix base: <http://b/> prefix graph: <http://g/> prefix a: <http://a/> PREFIX true: <http://t/>\n";

/// A prefix that only lenient mode accepts, with a use of it. Few documents have it, since
/// strict mode refuses all of one that does.
const ODD: &str = "@prefix odd: <http://odd/b[> .\nodd:a odd:b odd: .\n";

fn ttl_text(spoiled: bool, trig: bool, max: usize) -> impl Strategy<Value = String> {
    // the space after a full stop, which the grammar does not need
    let after = || {
        pick(
            spoiled,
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
    let end = || pick(spoiled, &[".", " .", "\n."], &["", ",", ";."]);
    let statement = (triples(spoiled), end(), after()).prop_map(|(t, e, a)| format!("{t}{e}{a}"));
    let directive = (directive(spoiled), after()).prop_map(|(d, a)| format!("{d}{a}"));
    let block = (
        pick(
            spoiled,
            &["", "", "GRAPH", "graph", "Graph"],
            &["GRAPH GRAPH", "GRAPHX"],
        ),
        prop_oneof![
            5 => ttl_iri(spoiled),
            2 => nt_bnode(spoiled),
            1 => pick(spoiled, &["[]", ""], &["()", "\"g\"", "[ex:p 1]"]),
        ],
        maybe_space(spoiled),
        prop::collection::vec(
            (
                triples(spoiled),
                pick(spoiled, &[".", " .\n", ".#c\n"], &[""]),
            ),
            0..3,
        ),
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
    let item = if trig {
        prop_oneof![14 => statement, 2 => directive, 8 => block].boxed()
    } else if spoiled {
        // a TriG block in Turtle is an error
        prop_oneof![40 => statement, 5 => directive, 1 => block].boxed()
    } else {
        prop_oneof![40 => statement, 5 => directive].boxed()
    };
    let preamble = if spoiled {
        prop_oneof![30 => Just([PREAMBLE, ""]), 4 => Just([PREAMBLE, ODD]), 1 => Just(["", ""])]
            .boxed()
    } else {
        Just([PREAMBLE, ""]).boxed()
    };
    (
        preamble,
        prop::collection::vec(item, if spoiled { 0 } else { 2 }..max),
        prop::bool::weighted(if spoiled { 0.05 } else { 0.0 }),
    )
        .prop_map(|(preamble, items, bom)| {
            format!(
                "{}{}{}",
                if bom { "\u{feff}" } else { "" },
                preamble.concat(),
                items.concat()
            )
        })
}

/// `text` with a line end after a last name that has an escape. At the end of its input,
/// `oxttl` takes a dot of such a name for the one that ends the statement.
fn ended(mut text: String) -> String {
    let last = text.rsplit(char::is_whitespace).next().unwrap_or("");
    if last.ends_with('.') && last.contains('\\') {
        text.push('\n');
    }
    text
}

fn ttl_input() -> impl Strategy<Value = Input> {
    (any::<bool>(), spoiled()).prop_flat_map(|(trig, spoiled)| {
        (
            ttl_text(spoiled, trig, 8),
            edits(),
            prop::bool::weighted(0.25),
            prop::option::weighted(0.85, select(&["http://base/", "http://base/a/b?q#f"][..])),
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

/// As `check_lines`.
fn check_turtle(input: &Input) -> Result<bool, TestCaseError> {
    let want = oracle(input);
    let mut cut = false;
    agree("owned", input, owned(input, 1), &want, false)?;
    agree("owned, 4 threads", input, owned(input, 4), &want, true)?;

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
    let got = got.map(|p| (vec![quads], p));
    agree_borrowed("borrowed", input, got, &want, false)?;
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
        cut = got.as_ref().is_ok_and(|(w, _)| filled(w) > 1);
        let got = got.map(|(w, p)| (vec![w.concat()], p));
        agree_borrowed("borrowed, 4 threads", input, got, &want, true)?;
    }
    Ok(cut)
}

#[test]
fn turtle_and_trig_agree_with_oxttl() {
    check_inputs(1500, ttl_input(), 20, check_turtle);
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

/// A document of about 100 kB, with generated statements and directives among plain ones, so
/// that each piece holds many statements.
#[test]
fn padded_turtle_and_trig_agree_with_oxttl() {
    let middle = spoiled().prop_flat_map(|spoiled| ttl_text(spoiled, false, 3));
    let min_chunk = select(&[1usize << 10, 8 << 10, 16 << 10, 24 << 10][..]);
    let input = (ttl_input(), middle, 0usize..1000, min_chunk).prop_map(
        |(mut input, middle, at, min_chunk)| {
            let middle = middle.strip_prefix(PREAMBLE).unwrap_or(&middle);
            input.text = format!(
                "{PREAMBLE}{}{middle}\n{}{}",
                padding(0, at),
                padding(at, 1000 - at),
                input.text.strip_prefix(PREAMBLE).unwrap_or(&input.text),
            );
            input.min_chunk = min_chunk;
            input.graph = None;
            input
        },
    );
    check_inputs(60, input, 20, |input| {
        let want = oracle(input);
        agree("owned", input, owned(input, 1), &want, false)?;
        let got = owned(input, 4);
        let cut = !input.lenient && got.as_ref().is_ok_and(|(p, _)| filled(p) > 1);
        agree("owned, 4 threads", input, got, &want, true)?;
        Ok(cut)
    });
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

/// Both readers give the same table or both refuse the document. The borrowed reader may
/// have no form for a term only when the owned one read a triple term or refuses too.
fn readers_agree(text: &str, (borrowed, owned): &Read) -> Result<(), TestCaseError> {
    let Some(borrowed) = borrowed else {
        let holds = owned.as_ref().map_or(true, |table| {
            table.rows.iter().flatten().flatten().any(Term::is_triple)
        });
        prop_assert!(
            holds,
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

fn check_results(format: QueryResultsFormat, text: &str) -> Result<(), TestCaseError> {
    let read = read_results(format, text.as_bytes());
    readers_agree(text, &read)?;
    let want = results_oracle(format, text.as_bytes());
    compare_results(format, text, &read.1, &want)
}

/// Fail unless `got`, which a fast reader made of `text`, is `want` of `sparesults`, or one
/// of the known defects of `sparesults` is the reason. Each of those is shown by the document
/// itself: by an independent check, or by a repaired document on which both sides agree.
fn compare_results(
    format: QueryResultsFormat,
    text: &str,
    got: &Result<Table, String>,
    want: &Result<Table, String>,
) -> Result<(), TestCaseError> {
    let known = match (got, want) {
        (Ok(got), Ok(want)) => match format {
            // `sparesults` drops the white space around a literal, even when it is escaped
            QueryResultsFormat::Xml => {
                trimmed(got) == trimmed(want) || has_foreign_datatype(text, got)
            }
            QueryResultsFormat::Json => got == want || has_odd_members(text, got),
            _ => got == want,
        },
        (Err(_), Err(_)) => true,
        (Err(_), Ok(want)) => match format {
            QueryResultsFormat::Json => !is_json(text),
            QueryResultsFormat::Tsv => {
                has_bare_exponent(text, want) || has_spare_returns(text, want)
            }
            _ => !is_xml_results(text),
        },
        (Ok(got), Err(_)) => match format {
            QueryResultsFormat::Json => has_odd_members(text, got),
            QueryResultsFormat::Tsv => has_turtle_terms(text, got),
            _ => has_odd_declaration(text, got),
        },
    };
    prop_assert!(known, "got {got:#?}\nwant {want:#?}\nof {text:?}");
    Ok(())
}

/// `sparesults` stops at the end of the results or of the value of a boolean, so what comes
/// after that need not be JSON.
fn is_json(text: &str) -> bool {
    serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

/// `sparesults` reads a double without a digit before its exponent, such as `e1` and `.e1`.
fn has_bare_exponent(text: &str, want: &Table) -> bool {
    let bare = |term: &Term| match term {
        Term::Literal(l) if l.datatype() == xsd::DOUBLE => {
            let digits = |s: &str| s.contains(|c: char| c.is_ascii_digit());
            let mantissa = l.value().split_once(['e', 'E']).map(|(m, _)| m);
            mantissa.is_some_and(|m| !digits(m))
                && text.split(['\t', '\n']).any(|c| c.trim() == l.value())
        }
        _ => false,
    };
    want.rows.iter().flatten().flatten().any(bare)
}

/// `sparesults` skips a carriage return before the suffix of a literal. Without the ones that
/// end no line, the document means the same.
fn has_spare_returns(text: &str, want: &Table) -> bool {
    let repaired = text
        .split("\r\n")
        .map(|line| line.replace('\r', ""))
        .collect::<Vec<_>>()
        .join("\r\n");
    let read = read_results(QueryResultsFormat::Tsv, repaired.as_bytes()).1;
    repaired != text && read.as_ref() == Ok(want)
}

/// The fast reader ignores a member of a term that it does not know, and takes the last of
/// two members with one name. Without those, `sparesults` reads the same.
fn has_odd_members(text: &str, got: &Table) -> bool {
    use serde_json::Value;
    fn repair(term: &mut Value) {
        let Value::Object(term) = term else {
            return;
        };
        term.retain(|k, _| {
            ["type", "value", "xml:lang", "its:dir", "datatype"].contains(&k.as_str())
        });
        // the terms of a triple term
        if let Some(Value::Object(triple)) = term.get_mut("value") {
            triple.values_mut().for_each(repair);
        }
    }
    let Ok(mut repaired) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let rows = repaired.pointer_mut("/results/bindings");
    for row in rows.and_then(Value::as_array_mut).into_iter().flatten() {
        if let Value::Object(row) = row {
            row.values_mut().for_each(repair);
        }
    }
    let want = results_oracle(QueryResultsFormat::Json, repaired.to_string().as_bytes());
    want.as_ref() == Ok(got)
}

/// `sparesults` has no string in single quotes and not all the blank node labels of Turtle.
/// With other quotes and other labels, both sides read the same.
fn has_turtle_terms(text: &str, got: &Table) -> bool {
    let mut repaired = text.to_owned();
    let mut labels: Vec<&str> = got
        .rows
        .iter()
        .flatten()
        .filter_map(|cell| match cell {
            Some(Term::BlankNode(b)) if b.as_str().contains(':') || b.as_str().contains("..") => {
                Some(b.as_str())
            }
            _ => None,
        })
        .collect();
    // a label can be the start of another
    labels.sort_unstable_by_key(|l| std::cmp::Reverse(l.len()));
    for label in &labels {
        repaired = repaired.replace(&format!("_:{label}"), &format!("_:{}", plain(label)));
    }
    let cells: Vec<String> = repaired
        .split_inclusive(['\t', '\n'])
        .map(|cell| {
            let quoted = cell
                .trim_start_matches(' ')
                .strip_prefix('\'')
                .and_then(|c| c.rsplit_once('\''));
            match quoted {
                Some((body, suffix)) => format!("\"{}\"{suffix}", body.replace('"', "\\\"")),
                None => cell.to_owned(),
            }
        })
        .collect();
    let want = results_oracle(QueryResultsFormat::Tsv, cells.concat().as_bytes());
    let renamed = |term: &Term| match term {
        Term::BlankNode(b) if labels.contains(&b.as_str()) => {
            BlankNode::new_unchecked(plain(b.as_str())).into()
        }
        term => term.clone(),
    };
    want.is_ok_and(|want| {
        want.header == got.header
            && want.rows
                == got
                    .rows
                    .iter()
                    .map(|r| r.iter().map(|c| c.as_ref().map(renamed)).collect())
                    .collect::<Vec<Vec<_>>>()
    })
}

/// A label that every reader knows for one that `sparesults` does not.
fn plain(label: &str) -> String {
    label.replace(':', "_c_").replace("..", "_d_")
}

/// The names of the attributes of a tag of `text`, with their places in `text`.
fn attribute_names(text: &str, tag: &BytesStart<'_>) -> Vec<(usize, String)> {
    tag.attributes()
        .flatten()
        .map(|a| {
            let name: &str = a.key.as_ref();
            // the reader of a slice borrows from it
            let at = name.as_ptr() as usize - text.as_ptr() as usize;
            assert_eq!(&text[at..at + name.len()], name);
            (at, name.to_owned())
        })
        .collect()
}

/// `sparesults` takes a datatype from an attribute of any namespace. Under another name, it
/// ignores the attribute as the fast reader does.
fn has_foreign_datatype(text: &str, got: &Table) -> bool {
    let mut repaired = text.to_owned();
    let mut reader = quick_xml::Reader::from_str(text);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) => {
                for (at, name) in attribute_names(text, &e) {
                    if name.ends_with(":datatype") {
                        // a name of the same length, so that the later places stay right
                        let local = at + name.len() - "datatype".len()..at + name.len();
                        repaired.replace_range(local, "elsewise");
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    results_oracle(QueryResultsFormat::Xml, repaired.as_bytes())
        .is_ok_and(|want| trimmed(got) == trimmed(&want))
}

/// The fast reader skips the XML declaration without a look at it. Without the declaration,
/// `sparesults` reads the same.
fn has_odd_declaration(text: &str, got: &Table) -> bool {
    text.trim_ascii_start()
        .strip_prefix("<?")
        .and_then(|t| t.split_once("?>"))
        .and_then(|(_, rest)| results_oracle(QueryResultsFormat::Xml, rest.as_bytes()).ok())
        .is_some_and(|want| trimmed(got) == trimmed(&want))
}

/// Whether `text` is one well-formed element with character data in terms only. `sparesults`
/// stops at the end of the results, takes the end of the input for that, and allows a
/// document type, text between the elements, a binding without a term, a blank node without
/// a label and a language beside another datatype.
fn is_xml_results(text: &str) -> bool {
    let mut reader = quick_xml::Reader::from_str(text);
    reader.config_mut().expand_empty_elements = true;
    let mut open: Vec<String> = Vec::new();
    let mut roots = 0;
    // whether the last tag opened an element, which then has neither a child nor a text
    let mut opened = false;
    loop {
        let in_term = open
            .last()
            .is_some_and(|name| ["uri", "bnode", "literal", "boolean"].contains(&name.as_str()));
        match reader.read_event() {
            Err(_) | Ok(Event::DocType(_)) => return false,
            Ok(Event::Eof) => return open.is_empty() && roots == 1,
            Ok(Event::Start(e)) => {
                roots += u32::from(open.is_empty());
                let mut attributes = HashMap::new();
                for a in e.attributes() {
                    let Ok(a) = a else {
                        return false;
                    };
                    attributes.insert(a.key.as_ref().to_owned(), a.value.into_owned());
                }
                // `quick_xml` does not ask for white space between two attributes
                let spaced = attribute_names(text, &e)
                    .iter()
                    .all(|&(at, _)| text.as_bytes()[at - 1].is_ascii_whitespace());
                let name = e.local_name().as_ref().to_owned();
                // `sparesults` takes the name of a variable from an attribute with any prefix
                let nameless = matches!(name.as_str(), "variable" | "binding")
                    && !attributes.contains_key("name");
                if in_term || !spaced || nameless || name == "literal" && contradictory(&attributes)
                {
                    return false;
                }
                open.push(name);
                opened = true;
            }
            Ok(Event::End(_)) => {
                if opened
                    && open
                        .last()
                        .is_some_and(|name| name == "binding" || name == "bnode")
                {
                    return false;
                }
                open.pop();
                opened = false;
            }
            Ok(Event::Text(t)) if t.trim_ascii().is_empty() => {}
            Ok(Event::Text(_) | Event::GeneralRef(_)) if in_term => opened = false,
            Ok(Event::Text(_) | Event::GeneralRef(_)) => return false,
            Ok(_) => {}
        }
    }
}

/// Whether the attributes of a literal name two kinds of literal.
fn contradictory(attributes: &HashMap<String, String>) -> bool {
    let has = |name: &str| attributes.contains_key(name);
    let datatype = attributes.get("datatype");
    let rdf = |name: &str| {
        let iri = format!("http://www.w3.org/1999/02/22-rdf-syntax-ns#{name}");
        datatype == Some(&iri)
    };
    let (lang, dir) = (has("xml:lang"), has("its:dir"));
    dir && !lang
        || rdf("langString") && (dir || !lang)
        || rdf("dirLangString") && !(dir && lang)
        || lang && datatype.is_some() && !rdf("langString") && !rdf("dirLangString")
}

fn results_doc(text: impl Strategy<Value = String>) -> impl Strategy<Value = String> {
    (text, edits()).prop_map(|(text, edits)| edited(text, &edits))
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

fn json_doc() -> impl Strategy<Value = String> {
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
                format!("{gap}{{{gap}{}}}{gap}", members.join(&format!("{gap},")))
            },
        );
    let boolean = token(
        &[
            "{\"head\":{},\"boolean\":true}",
            "{ \"boolean\" : false , \"head\" : { \"link\" : [] } }",
            "{\"boolean\":true}",
        ],
        &["{\"head\":{}}", "{\"boolean\":1}", "{}", "[]", "", "true"],
    );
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

fn tsv_doc() -> impl Strategy<Value = String> {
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
            text
        });
    let odd = token(
        &[
            "true", "false\n", "TRUE\r\n", "\n\n", "\n", "", "\n\n\n", " true \n",
        ],
        &["\n\t\n", "true\nfalse\n", "?", "?s\n\t\n", "?s\t?s\n"],
    );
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
fn xml_term() -> BoxedStrategy<String> {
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
    .prop_map(str::to_owned);
    let leaf = prop_oneof![
        40 => uri,
        20 => bnode,
        60 => literal,
        5 => empty,
        1 => contradictory,
    ];
    leaf.prop_recursive(2, 4, 1, |inner| {
        let node = token(
            &["<NSuri>http://e/s</NSuri>", "<NSbnode>b</NSbnode>"],
            &["<NSliteral>x</NSliteral>", ""],
        );
        (node, inner).prop_map(|(s, o)| {
            let p = "<NSpredicate><NSuri>http://e/p</NSuri></NSpredicate>";
            format!("<NStriple><NSsubject>{s}</NSsubject>\n{p}<NSobject>{o}</NSobject></NStriple>")
        })
    })
    .boxed()
}

fn xml_doc() -> impl Strategy<Value = String> {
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
                    let Some(cell) = cell else { continue };
                    s.push_str(&format!(
                        "{gap}<NSbinding name='{v}'>{gap}{cell}{gap}</NSbinding>"
                    ));
                }
                s.push_str(&format!("</NSresult>{gap}"));
            }
            s.push_str(&format!("</NSresults>{gap}</NSsparql>{gap}"));
            named(&s, qualified)
        });
    let boolean = (
        prologue,
        token(&["true", " false\n", "true"], &["", "1", "TRUE", "<a/>"]),
        any::<bool>(),
    )
        .prop_map(|(prologue, b, qualified)| {
            let s =
                format!("{prologue}<NSsparql XMLNS><NShead/><NSboolean>{b}</NSboolean></NSsparql>");
            named(&s, qualified)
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

#[test]
fn json_results_agree_with_sparesults() {
    run(3000, results_doc(json_doc()), |text| {
        check_results(QueryResultsFormat::Json, &text)
    });
}

#[test]
fn tsv_results_agree_with_sparesults() {
    run(3000, results_doc(tsv_doc()), |text| {
        check_results(QueryResultsFormat::Tsv, &text)
    });
}

#[test]
fn xml_results_agree_with_sparesults() {
    run(3000, results_doc(xml_doc()), |text| {
        check_results(QueryResultsFormat::Xml, &text)
    });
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

/// `value` times ten to the power of `-scale`, digit by digit. A zero stays one digit under
/// a negative scale.
fn decimal(value: i64, scale: i64) -> String {
    if value == 0 && scale < 0 {
        return "0".to_owned();
    }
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

#[test]
fn thrift_results_round_trip() {
    let table = (0usize..=VARS.len()).prop_flat_map(|n| {
        let row = prop::collection::vec(prop::option::weighted(0.8, term()), n..=n);
        let vars: Vec<String> = VARS[..n].iter().map(|v| (*v).to_owned()).collect();
        (Just(vars), prop::collection::vec(row, 0..4))
    });
    let damage = any::<(usize, usize, u8)>();
    run(1500, (table, damage), |((vars, rows), (cut, at, byte))| {
        let mut writer = ThriftResults::new(Vec::new(), &vars).unwrap();
        for row in &rows {
            writer.row(row).unwrap();
        }
        let bytes = writer.finish().unwrap();
        let read = read_thrift(&bytes);
        readers_agree("the rows", &read)?;
        prop_assert_eq!(
            read.1,
            Ok(Table {
                header: ResultsHeader::Solutions(vars),
                rows
            })
        );

        // damaged, the readers still agree, and neither panics
        let read = read_thrift(&bytes[..cut % (bytes.len() + 1)]);
        readers_agree("the cut rows", &read)?;
        let mut changed = bytes;
        let at = at % changed.len();
        changed[at] = byte;
        let read = read_thrift(&changed);
        // a damaged row can have a triple term that a later field replaces, which only the
        // owned reader gets past
        if read.0.is_some() {
            readers_agree("the changed rows", &read)?;
        }
        Ok(())
    });
}

#[test]
fn thrift_values_have_their_lexical_forms() {
    let values = prop::collection::vec(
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
    );
    run(1500, values, |values| {
        let read = read_thrift(&thrift_values(&values));
        readers_agree("the values", &read)?;
        if values
            .iter()
            .any(|v| matches!(v, Value::Decimal(_, s) if s.unsigned_abs() > 1000))
        {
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
        Ok(())
    });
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
        // an escaped `#` is a second one, which lenient mode allows only after a path
        ("@prefix e: <http://e#> . e:a\\#b e:p 1 .", false, false),
        ("@prefix e: <http://e/#> . e:a\\#b e:p 1 .", false, true),
        ("@prefix e: <http://e#> . e:a\\/b e:p 1 .", true, true),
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
    assert_eq!(
        read_results(format, text.as_bytes()).1.is_ok(),
        valid,
        "{text:?}"
    );
    check_results(format, text).unwrap();
}

#[test]
fn json_solutions_need_declared_variables_and_valid_numbers() {
    for (text, valid) in [
        (r#"{"head":{},"results":{"bindings":[]}}"#, false),
        (r#"{"results":{"bindings":[]},"head":{"link":[]}}"#, false),
        (r#"{"head":{"vars":[]},"results":{"bindings":[{}]}}"#, true),
        (r#"{"head":{},"boolean":true}"#, true),
        // a number in a member without a meaning could start with a zero
        (r#"{"n":[0,-0.5,10],"boolean":true}"#, true),
        (r#"{"n":[01],"boolean":true}"#, false),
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
fn tsv_variables_are_declared_once_beside_triple_terms() {
    // the reader of documents with triple terms did not look for a second declaration
    let row = "<http://e/a>\t<<( <http://e/a> <http://e/p> 1 )>>\n";
    check_minimized(QueryResultsFormat::Tsv, &format!("?s\t?o\n{row}"), true);
    check_minimized(QueryResultsFormat::Tsv, &format!("?s\t?s\n{row}"), false);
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
        // an attribute could have no name, be there twice, or be malformed after another one
        (s, "<literal xml:lang=\"en\"=\"en\">x</literal>", false),
        ("<variable name=\"s\" name=\"s\"/>", uri, false),
        ("<variable name=\"s\" x/>", uri, false),
        ("<variable name=\"s\" x=\"1\" x=\"2\"/>", uri, false),
        ("<variable name=\"s\"x=\"1\"/>", uri, false),
        ("<variable name=\"s\" x=\"1\" y=\"2\"/>", uri, true),
        // also in a tag whose attributes have no meaning
        (s, "<uri x=\"1\" x=\"2\">http://e/a</uri>", false),
        (s, "<uri x=\"1\"y=\"2\">http://e/a</uri>", false),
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

// ---------------------------------------------------------------------------
// Disagreements that the comparisons must not let pass
// ---------------------------------------------------------------------------

#[test]
fn a_borrowed_reader_may_refuse_only_triple_terms() {
    let unsupported = || Err(Error::Unsupported("no form for this".to_owned()));
    let refused = || Err(Error::invalid("line 1: refused"));
    for format in [RdfFormat::NTriples, RdfFormat::Turtle] {
        // the marks of RDF 1.2 in a comment, a string and an IRI
        for (text, holds) in [
            ("<http://e/s> <http://e/p> \"<< {| ~\" . # ~ << {|", false),
            ("<http://e/~s> <http://e/p> <http://e/~> .", false),
            (
                "<http://e/s> <http://e/p> <<( <http://e/s> <http://e/p> \"o\" )>> .",
                true,
            ),
        ] {
            let input = Input {
                text: text.to_owned(),
                format,
                lenient: false,
                base: None,
                graph: None,
                min_chunk: 1,
            };
            let want = oracle(&input);
            assert!(want.quads.is_ok(), "{text}");
            let agrees = |got| agree_borrowed("borrowed", &input, got, &want, true).is_ok();
            assert_eq!(agrees(unsupported()), holds, "{text}");
            assert!(!agrees(refused()), "{text}");
            assert!(!agrees(Ok((Vec::new(), Prefixes::new()))), "{text}");
        }
    }
    // a reader must not accept what `oxttl` refuses
    let input = Input {
        text: "<http://e/s> <http://e/p> \"<<\" , .".to_owned(),
        format: RdfFormat::NTriples,
        lenient: false,
        base: None,
        graph: None,
        min_chunk: 1,
    };
    let got = Ok((Vec::new(), Prefixes::new()));
    assert!(agree_borrowed("borrowed", &input, got, &oracle(&input), true).is_err());
}

#[test]
fn unrelated_disagreements_about_results_fail() {
    let refused = || Err("refused".to_owned());
    let xml = |prologue: &str, body: &str| {
        format!(
            "{prologue}<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\">{body}</sparql>"
        )
    };
    let solution = "<head><variable name=\"s\"/></head><results><result><binding name=\"s\">\
                    <literal xml:lang=\"en\">'_:a:b' e1</literal></binding></result></results>";
    let json =
        r#"{"head":{"vars":["s"]},"results":{"bindings":[{"s":{"type":"literal","value":"_:"}}]}}"#;
    // valid documents, with text in them that looks like that of a known difference
    for (format, text) in [
        (QueryResultsFormat::Json, json.to_owned()),
        (
            QueryResultsFormat::Json,
            r#"{"boolean":true,"head":{}}"#.to_owned(),
        ),
        (
            QueryResultsFormat::Tsv,
            "?s\n\"'e1' _:a:b\"\r\n_:a\n1e1\n".to_owned(),
        ),
        (
            QueryResultsFormat::Xml,
            xml("<?xml version=\"1.0\"?>", solution),
        ),
        (
            QueryResultsFormat::Xml,
            xml("<!-- <!DOCTYPE x> -->", "<head/><boolean>true</boolean>"),
        ),
    ] {
        let want = results_oracle(format, text.as_bytes());
        let mut other = results_oracle(format, text.as_bytes()).expect("a valid document");
        compare_results(format, &text, &want, &want).unwrap();
        // a fast reader refuses the document, reads more than `sparesults`, or reads it wrong
        assert!(
            compare_results(format, &text, &refused(), &want).is_err(),
            "{text}"
        );
        other.rows.push(Vec::new());
        let other = Ok(other);
        assert!(
            compare_results(format, &text, &other, &want).is_err(),
            "{text}"
        );
        assert!(
            compare_results(format, &text, &other, &refused()).is_err(),
            "{text}"
        );
    }
    // documents with a known difference, which a fast reader reads wrong
    for (format, text) in [
        (
            QueryResultsFormat::Json,
            json.replace("\"value\"", "\"x\":1,\"value\""),
        ),
        (QueryResultsFormat::Tsv, "?s\n_:a:b\n'x'\n".to_owned()),
        (
            QueryResultsFormat::Xml,
            xml("<?xml versio=\"1.0\"?>", solution),
        ),
    ] {
        check_results(format, &text).unwrap();
        let mut got = read_results(format, text.as_bytes())
            .1
            .expect("a fast reader reads it");
        let want = results_oracle(format, text.as_bytes());
        assert!(want.is_err(), "{text}");
        got.rows.pop();
        assert!(
            compare_results(format, &text, &Ok(got), &want).is_err(),
            "{text}"
        );
    }
}

#[test]
fn repairs_reach_only_the_defect() {
    let table = |rows: Vec<Vec<Option<Term>>>, vars: &[&str]| Table {
        header: ResultsHeader::Solutions(vars.iter().map(|v| (*v).to_owned()).collect()),
        rows,
    };
    let term = |v: &str| Some(Term::from(Literal::new_simple_literal(v)));

    // a row with a variable `type` is not a term, and keeps its other variables
    let json = r#"{"head":{"vars":["type","s"]},"results":{"bindings":[{
        "type":{"type":"literal","value":"t"},
        "s":{"type":"literal","value":"x","odd":1}}]}}"#;
    let format = QueryResultsFormat::Json;
    check_results(format, json).unwrap();
    let want = results_oracle(format, json.as_bytes());
    assert!(want.is_err(), "sparesults knows the member");
    let whole = Ok(table(vec![vec![term("t"), term("x")]], &["type", "s"]));
    compare_results(format, json, &whole, &want).unwrap();
    let lost = Ok(table(vec![vec![term("t"), None]], &["type", "s"]));
    assert!(compare_results(format, json, &lost, &want).is_err());

    // `:datatype` in a text is not an attribute
    let xml = |attribute: &str| {
        format!(
            "<sparql xmlns=\"http://www.w3.org/2005/sparql-results#\" xmlns:x=\"http://e/\">\
             <head><variable name=\"s\"/></head><results><result><binding name=\"s\">\
             <literal{attribute}>a:datatype=</literal></binding></result></results></sparql>"
        )
    };
    let format = QueryResultsFormat::Xml;
    let changed = Ok(table(vec![vec![term("a:elsewise=")]], &["s"]));
    let kept = Ok(table(vec![vec![term("a:datatype=")]], &["s"]));
    for attribute in ["", " x:datatype=\"http://e/d\""] {
        let text = xml(attribute);
        check_results(format, &text).unwrap();
        let want = results_oracle(format, text.as_bytes());
        assert_eq!(want != kept, !attribute.is_empty(), "{text}");
        compare_results(format, &text, &kept, &want).unwrap();
        assert!(compare_results(format, &text, &changed, &want).is_err());
    }

    // words of a triple term in a text do not excuse the borrowed reader
    let rows = || vec![vec![term("<<( triple )>>")]];
    assert!(readers_agree("", &(None, Ok(table(rows(), &["s"])))).is_err());
    let triple = Triple::new(
        NamedNode::new_unchecked("http://e/s"),
        NamedNode::new_unchecked("http://e/p"),
        Literal::new_simple_literal("o"),
    );
    let rows = vec![vec![Some(triple.into())]];
    readers_agree("", &(None, Ok(table(rows, &["s"])))).unwrap();
}
