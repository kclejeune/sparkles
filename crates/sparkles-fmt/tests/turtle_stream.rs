//! Streaming Turtle and TriG ([`format_stream`]): it prints what [`format`] prints, byte
//! for byte, and fails where it fails, for every input of the W3C Turtle and TriG suites,
//! the SHACL files and the golden inputs, under the default options, every key flipped,
//! `prune-prefixes` and the conventional layout, with windows of one statement and reads
//! of a few bytes as well as the defaults; with a comment after every token of the golden
//! inputs; and for generated documents (directives anywhere, comments, blank lines,
//! pragmas, graph blocks, blank nodes). Errors of the reader and the writer, the deadline
//! and the statement size limit stop it; memory stays bounded on a large input (measured
//! by a counting allocator in a process of its own).

mod common;
mod corpus;

use common::{Counting, FailingReader, FailingWriter};
use corpus::rdf;
use proptest::prelude::*;
use sparkles_fmt::turtle::stream::{
    StreamConfig, TurtleStreamOptions, can_stream, format_stream, format_stream_with_options,
    reads_twice,
};
use sparkles_fmt::{
    DirectiveStyle, FormatError, Language, OperatorPosition, Options, OutputStyle, QuoteStyle,
    TurtleLayout, format, format_with_style,
};
use std::io::{self, BufReader, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

// ------------------------------------------------------------------ helpers ------

fn lang(trig: bool) -> Language {
    match trig {
        true => Language::TriG,
        false => Language::Turtle,
    }
}

fn cfg(window: usize, read: usize) -> StreamConfig {
    StreamConfig {
        window_bytes: window,
        read_bytes: read,
        ..StreamConfig::default()
    }
}

/// The window and read sizes every input streams with.
const SIZES: [(usize, usize); 4] = [(1, 1), (1, 5), (64, 3), (256 << 10, 64 << 10)];

/// Stream `text`: the output, or the error.
fn stream(text: &str, trig: bool, opts: &Options, c: &StreamConfig) -> Result<String, FormatError> {
    stream_styled(text, trig, opts, OutputStyle::Pretty, c)
}

fn stream_styled(
    text: &str,
    trig: bool,
    opts: &Options,
    style: OutputStyle,
    c: &StreamConfig,
) -> Result<String, FormatError> {
    let mut out = Vec::new();
    let so = TurtleStreamOptions::new(c.clone()).with_style(style);
    format_stream_with_options(|| Ok(text.as_bytes()), &mut out, lang(trig), opts, &so)?;
    Ok(String::from_utf8(out).expect("UTF-8 output"))
}

/// Whether streaming `text` gives what `format` gives (the text, or the same error), in
/// every size; the first difference otherwise.
fn agrees(text: &str, trig: bool, opts: &Options) -> Result<(), String> {
    agrees_styled(text, trig, opts, OutputStyle::Pretty)
}

fn agrees_styled(text: &str, trig: bool, opts: &Options, style: OutputStyle) -> Result<(), String> {
    let expected = format_with_style(text, lang(trig), opts, style).map(|f| f.text);
    for (window, read) in SIZES {
        let got = catch_unwind(AssertUnwindSafe(|| {
            stream_styled(text, trig, opts, style, &cfg(window, read))
        }))
        .map_err(|_| format!("window {window}, read {read}: panicked"))?;
        let same = match (&expected, &got) {
            (Ok(a), Ok(b)) => a == b,
            (Err(a), Err(b)) => a == b,
            _ => false,
        };
        if !same {
            return Err(match (&expected, &got) {
                (Ok(a), Ok(b)) => format!(
                    "window {window}, read {read}: the output differs\n--- format\n{a}\n--- stream\n{b}"
                ),
                _ => format!("window {window}, read {read}: format {expected:?}, stream {got:?}"),
            });
        }
    }
    Ok(())
}

/// Every style key that acts on Turtle and TriG away from its default, sort aside.
fn flipped() -> Options {
    Options {
        line_width: 40,
        indent_width: 4,
        directive_style: DirectiveStyle::Turtle,
        prefix_groups: vec![
            vec!["rdf".into(), "rdfs".into(), "xsd".into(), "owl".into()],
            vec!["sh".into(), "".into()],
        ],
        type_shorthand: false,
        compact_iris: false,
        quote_style: QuoteStyle::Preserve,
        prune_prefixes: true,
        turtle_layout: TurtleLayout::Conventional,
        ..Options::default()
    }
}

/// The option sets every input streams under.
fn option_sets() -> Vec<(&'static str, Options, OutputStyle)> {
    vec![
        ("defaults", Options::default(), OutputStyle::Pretty),
        ("flipped", flipped(), OutputStyle::Pretty),
        (
            "pruned",
            Options {
                prune_prefixes: true,
                ..Options::default()
            },
            OutputStyle::Pretty,
        ),
        (
            "conventional",
            Options {
                turtle_layout: TurtleLayout::Conventional,
                line_width: 60,
                ..Options::default()
            },
            OutputStyle::Pretty,
        ),
        ("minified", Options::default(), OutputStyle::Minified),
    ]
}

fn read(path: &std::path::Path) -> Option<String> {
    String::from_utf8(std::fs::read(path).ok()?).ok()
}

/// The golden Turtle and TriG inputs: `(name, text, trig)`.
fn golden() -> Vec<(String, String, bool)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let mut v = Vec::new();
    for (sub, trig) in [("turtle", false), ("trig", true)] {
        for e in std::fs::read_dir(dir.join(sub)).unwrap().flatten() {
            let p = e.path();
            if p.to_string_lossy().contains(".in.") {
                v.push((p.display().to_string(), read(&p).unwrap(), trig));
            }
        }
    }
    v.sort();
    v
}

/// Run `agrees` over `inputs` under every option set; the failures.
fn check_all(inputs: &[(String, String, bool)]) -> Vec<String> {
    let sets = option_sets();
    corpus::par_map(inputs, |(name, text, trig)| {
        sets.iter()
            .filter_map(|(set, opts, style)| {
                agrees_styled(text, *trig, opts, *style)
                    .err()
                    .map(|e| format!("{name} ({set}): {e}"))
            })
            .collect::<Vec<_>>()
    })
    .into_iter()
    .flatten()
    .collect()
}

// -------------------------------------------------------------- the corpora ------

#[test]
fn golden_inputs_stream_like_they_format() {
    let inputs = golden();
    assert!(inputs.len() > 10);
    let failures = check_all(&inputs);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn w3c_suites_stream_like_they_format() {
    let Some(dir) = rdf::suite_dir() else {
        eprintln!(
            "W3C RDF suite not found (set SPARKLES_RDF_TESTS_DIR or SPARKLES_W3C_DIR): skipped"
        );
        return;
    };
    let mut inputs = Vec::new();
    let (mut positive, mut negative) = (0, 0);
    for lang in [Language::Turtle, Language::TriG] {
        for c in rdf::cases(&dir, lang) {
            if let Some(text) = read(&c.path) {
                match c.kind.is_positive() {
                    true => positive += 1,
                    false => negative += 1,
                }
                inputs.push((c.rel, text, lang == Language::TriG));
            }
        }
    }
    let failures = check_all(&inputs);
    eprintln!(
        "W3C Turtle and TriG streamed: {} inputs ({positive} positive, {negative} negative), \
         {} option sets, {} sizes, {} failures",
        inputs.len(),
        option_sets().len(),
        SIZES.len(),
        failures.len()
    );
    assert!(positive > 300 && negative > 100);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn shacl_files_stream_like_they_format() {
    let Some(dir) = rdf::shacl_dir() else {
        eprintln!("SHACL tests not found (set SPARKLES_SHACL_TESTS): skipped");
        return;
    };
    let inputs: Vec<(String, String, bool)> = rdf::shacl_files(&dir)
        .into_iter()
        .filter_map(|(rel, path)| Some((format!("shacl:{rel}"), read(&path)?, false)))
        .collect();
    let failures = check_all(&inputs);
    eprintln!(
        "SHACL files streamed: {} inputs, {} failures",
        inputs.len(),
        failures.len()
    );
    assert!(inputs.len() > 100);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// A trailing comment, and a comment on a line of its own, after every significant token
/// of the golden inputs: streaming in windows of one statement still agrees.
#[test]
fn comment_sweeps_stream_like_they_format() {
    use sparkles_fmt::lex::{LexMode, TokenKind, lex};
    let mut docs = Vec::new();
    for (name, text, trig) in golden() {
        let ends: Vec<usize> = lex(&text, LexMode::Turtle)
            .iter()
            .filter(|t| !t.kind.is_trivia() && t.kind != TokenKind::Eof)
            .map(|t| t.end())
            .collect();
        for end in ends {
            for comment in [" # c\n", "\n# c\n", " # sparkles-fmt: ignore\n"] {
                let mut s = text.clone();
                s.insert_str(end, comment);
                docs.push((format!("{name} with {comment:?} at {end}"), s, trig));
            }
        }
    }
    let opts = Options {
        prune_prefixes: true,
        ..Options::default()
    };
    let c = cfg(1, 7);
    let failures: Vec<String> = corpus::par_map(&docs, |(name, text, trig)| {
        let expected = format(text, lang(*trig), &opts).map(|f| f.text);
        let got = catch_unwind(AssertUnwindSafe(|| stream(text, *trig, &opts, &c)));
        match got {
            Ok(got) if got == expected => None,
            Ok(got) => Some(format!("{name}: format {expected:?}\nstream {got:?}")),
            Err(_) => Some(format!("{name}: panicked")),
        }
    })
    .into_iter()
    .flatten()
    .collect();
    eprintln!(
        "comment sweeps streamed: {} documents, {} failures",
        docs.len(),
        failures.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// ------------------------------------------------------- generated documents ------

fn term() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("ex:a".to_string()),
        Just("<http://example.org/b>".to_string()),
        Just("<http://other.org/c>".to_string()),
        Just("o:d".to_string()),
        Just("_:x".to_string()),
        Just("[]".to_string()),
        Just("[ ex:p 1 ]".to_string()),
        Just("( 1 ex:a )".to_string()),
        Just("\"x\"".to_string()),
        Just("'''two\nlines'''".to_string()),
        Just("\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>".to_string()),
    ]
}

fn subject() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("ex:s".to_string()),
        Just("<http://example.org/s>".to_string()),
        Just("_:x".to_string()),
        Just("[ ex:q ex:a ]".to_string()),
        Just("o:t".to_string()),
    ]
}

fn statement() -> impl Strategy<Value = String> {
    (
        subject(),
        prop::collection::vec(
            (
                prop_oneof![
                    Just("ex:p"),
                    Just("a"),
                    Just("<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>")
                ],
                prop::collection::vec(term(), 1..3),
            ),
            1..3,
        ),
    )
        .prop_map(|(s, entries)| {
            let entries: Vec<String> = entries
                .into_iter()
                .map(|(p, os)| format!("{p} {}", os.join(", ")))
                .collect();
            format!("{s} {} .", entries.join(" ; "))
        })
}

fn trivia() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just(" "),
        Just("\n"),
        Just("\n\n"),
        Just(" # c\n"),
        Just("\n# c\n"),
        Just("\n\n# section\n\n"),
        Just("\n# sparkles-fmt: ignore\n"),
    ]
}

fn item(trig: bool) -> impl Strategy<Value = String> {
    let directive = prop_oneof![
        Just("PREFIX ex: <http://example.org/>".to_string()),
        Just("@prefix o: <http://other.org/> .".to_string()),
        Just("PREFIX o: <http://example.org/o/>".to_string()),
        Just("PREFIX unused: <http://unused.org/>".to_string()),
        Just("BASE <http://example.org/base/>".to_string()),
    ];
    let block = prop::collection::vec((trivia(), statement()), 0..4).prop_map(|ss| {
        let body: String = ss.into_iter().map(|(t, s)| format!("{t}{s}")).collect();
        format!("GRAPH ex:g {{{body}\n}}")
    });
    match trig {
        true => prop_oneof![4 => statement(), 2 => directive, 2 => block].boxed(),
        false => prop_oneof![4 => statement(), 2 => directive].boxed(),
    }
}

fn document(trig: bool) -> impl Strategy<Value = String> {
    prop::collection::vec((trivia(), item(trig)), 0..12).prop_map(|items| {
        let mut s = String::from("PREFIX ex: <http://example.org/>\n");
        for (t, i) in items {
            s.push_str(t);
            s.push_str(&i);
        }
        s.push('\n');
        s
    })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(64),
        ..ProptestConfig::default()
    })]

    #[test]
    fn generated_documents_stream_like_they_format(
        trig in any::<bool>(),
        doc in any::<bool>().prop_flat_map(document),
        window in prop_oneof![Just(1usize), 1usize..400],
        read in 1usize..64,
        prune in any::<bool>(),
        conventional in any::<bool>(),
    ) {
        let opts = Options {
            prune_prefixes: prune,
            turtle_layout: match conventional {
                true => TurtleLayout::Conventional,
                false => TurtleLayout::Diff,
            },
            ..Options::default()
        };
        let expected = format(&doc, lang(trig), &opts).map(|f| f.text);
        let got = stream(&doc, trig, &opts, &cfg(window, read));
        prop_assert_eq!(got, expected, "{}", doc);
    }
}

/// Found by the property test: long strings over two lines, and a label redefined with
/// neither binding used. Both declarations of `o:` go, streamed or not.
#[test]
fn unused_redefinitions_stream_like_they_format() {
    let opts = Options {
        prune_prefixes: true,
        ..Options::default()
    };
    let cases = [
        (
            "PREFIX ex: <http://example.org/>\n PREFIX o: <http://example.org/o/> ex:s ex:p _:x . ex:s ex:p '''two\nlines''', '''two\nlines''' . @prefix o: <http://other.org/> . ex:s ex:p '''two\nlines''' .\n",
            "PREFIX ex: <http://example.org/>\n\nex:s ex:p _:x .\n\nex:s\n  ex:p \"\"\"two\nlines\"\"\", \"\"\"two\nlines\"\"\" ;\n.\n\nex:s ex:p \"\"\"two\nlines\"\"\" .\n",
        ),
        (
            "PREFIX ex: <http://example.org/>\n @prefix o: <http://other.org/> .\n# c\nex:s ex:p _:x . ex:s ex:p '''two\nlines''' . PREFIX o: <http://example.org/o/> ex:s ex:p '''two\nlines''' .\n",
            "PREFIX ex: <http://example.org/>\n\n# c\nex:s ex:p _:x .\n\nex:s ex:p \"\"\"two\nlines\"\"\" .\n\nex:s ex:p \"\"\"two\nlines\"\"\" .\n",
        ),
    ];
    for (doc, expected) in cases {
        let formatted = format(doc, Language::Turtle, &opts).unwrap().text;
        assert_eq!(formatted, expected);
        assert_eq!(
            format(&formatted, Language::Turtle, &opts).unwrap().text,
            formatted,
            "not a fixpoint"
        );
        agrees(doc, false, &opts).unwrap();
        assert_eq!(stream(doc, false, &opts, &cfg(1, 1)).unwrap(), expected);
    }
}

/// Found by the property test: a directive block whose declarations all go, leaving only
/// a section header, before a multi-line statement. The output was not a fixpoint
/// (`Unsafe(Idempotence)`), and a stream with an invalid statement further on (an
/// undeclared prefix, or a `GRAPH` block in Turtle) failed with that instead of the
/// syntax error.
#[test]
fn a_pruned_block_leaving_a_comment_streams_like_it_formats() {
    let opts = Options {
        prune_prefixes: true,
        ..Options::default()
    };
    let head = "PREFIX ex: <http://example.org/>\n ex:s ex:p _:x . PREFIX unused: <http://unused.org/>\n\n# section\n\nPREFIX unused: <http://unused.org/> ex:s ex:p _:x, _:x .";
    let valid = format!("{head} ex:s ex:p ex:d .\n");
    let expected = "PREFIX ex: <http://example.org/>\n\nex:s ex:p _:x .\n\n# section\n\nex:s\n  ex:p _:x, _:x ;\n.\n\nex:s ex:p ex:d .\n";
    let formatted = format(&valid, Language::Turtle, &opts).unwrap().text;
    assert_eq!(formatted, expected);
    assert_eq!(
        format(&formatted, Language::Turtle, &opts).unwrap().text,
        formatted
    );
    agrees(&valid, false, &opts).unwrap();
    for tail in ["ex:s ex:p o:d .", "GRAPH ex:g { ex:s ex:p ex:o . }"] {
        let invalid = format!("{head} {tail}\n");
        let e = format(&invalid, Language::Turtle, &opts).unwrap_err();
        assert_eq!(e.code(), "syntax", "{e:?}");
        agrees(&invalid, false, &opts).unwrap();
    }
}

// --------------------------------------------------------------- the edges ------

#[test]
fn what_streams() {
    let sorted = Options {
        sort: true,
        ..Options::default()
    };
    assert!(can_stream(&Options::default()));
    assert!(!can_stream(&sorted) || !sparkles_fmt::turtle::sort::IMPLEMENTED);
    assert!(reads_twice(&Options {
        prune_prefixes: true,
        ..Options::default()
    }));
    assert!(!reads_twice(&Options::default()));
    let e = format_stream(
        || Ok(&b"<a> <b> <c> .\n"[..]),
        io::sink(),
        Language::NTriples,
        &Options::default(),
        &StreamConfig::default(),
    )
    .unwrap_err();
    assert_eq!(e, FormatError::unsupported_language(Language::NTriples));
    if sparkles_fmt::turtle::sort::IMPLEMENTED {
        let e = format_stream(
            || Ok(&b"<a> <b> <c> .\n"[..]),
            io::sink(),
            Language::Turtle,
            &sorted,
            &StreamConfig::default(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "unsupported-language");
    }
}

#[test]
fn stats_and_ignore_file() {
    let text =
        "PREFIX ex: <http://e/>\nex:a ex:b ex:c .\nGRAPH ex:g { ex:a ex:b 1 . ex:a ex:b 2 }\n";
    let mut out = Vec::new();
    let stats = format_stream(
        || Ok(text.as_bytes()),
        &mut out,
        Language::TriG,
        &Options::default(),
        &cfg(1, 3),
    )
    .unwrap();
    assert_eq!(stats.statements, 3);
    assert!(stats.changed);
    let formatted = String::from_utf8(out).unwrap();
    let stats = format_stream(
        || Ok(formatted.as_bytes()),
        io::sink(),
        Language::TriG,
        &Options::default(),
        &cfg(1, 3),
    )
    .unwrap();
    assert!(!stats.changed);
    // kept byte for byte
    let text = "\u{feff}# sparkles-fmt: ignore-file\n<a>   <b>   <c> .\nnot turtle at all";
    let mut out = Vec::new();
    let stats = format_stream(
        || Ok(text.as_bytes()),
        &mut out,
        Language::Turtle,
        &Options::default(),
        &cfg(1, 2),
    )
    .unwrap();
    assert_eq!(out, text.as_bytes());
    assert!(!stats.changed);
    // a BOM is dropped
    let mut out = Vec::new();
    let stats = format_stream(
        || Ok("\u{feff}<http://a> <http://b> <http://c> .\n".as_bytes()),
        &mut out,
        Language::Turtle,
        &Options::default(),
        &cfg(1, 2),
    )
    .unwrap();
    assert_eq!(out, b"<http://a> <http://b> <http://c> .\n");
    assert!(stats.changed);
}

#[test]
fn warnings_point_into_the_input() {
    // a comment where no element starts or ends is moved, and says where it was
    let text = "PREFIX ex: <http://e/>\nex:a ex:b ex:c .\nex:a ex:b \"x\" # moved\n ^^ex:t .\nex:a ex:b ex:c .\n";
    let f = format(text, Language::Turtle, &Options::default()).unwrap();
    assert!(!f.warnings.is_empty(), "{:?}", f.warnings);
    for (window, read) in SIZES {
        let stats = format_stream(
            || Ok(text.as_bytes()),
            io::sink(),
            Language::Turtle,
            &Options::default(),
            &cfg(window, read),
        )
        .unwrap();
        assert_eq!(stats.warnings, f.warnings, "window {window}, read {read}");
    }
}

#[test]
fn failures_stop_the_stream() {
    let text: String = (0..2000)
        .map(|i| format!("<http://e/s{i}> <http://e/p> {i} .\n"))
        .collect();
    // the reader
    let e = format_stream(
        || {
            Ok(BufReader::new(FailingReader::new(
                text.as_bytes(),
                5000,
                "disk on fire",
            )))
        },
        io::sink(),
        Language::Turtle,
        &Options::default(),
        &cfg(512, 512),
    )
    .unwrap_err();
    assert!(e.to_string().contains("disk on fire"), "{e}");
    // the writer
    let e = format_stream(
        || Ok(text.as_bytes()),
        FailingWriter::other("no space left"),
        Language::Turtle,
        &Options::default(),
        &cfg(512, 512),
    )
    .unwrap_err();
    assert!(e.to_string().contains("no space left"), "{e}");
    // the deadline
    let past = Options {
        deadline: Some(Instant::now() - Duration::from_secs(1)),
        ..Options::default()
    };
    let e = format_stream(
        || Ok(text.as_bytes()),
        io::sink(),
        Language::Turtle,
        &past,
        &cfg(512, 512),
    )
    .unwrap_err();
    assert_eq!(e, FormatError::Timeout);
    // a statement larger than the limit
    let big = format!(
        "<http://e/s> <http://e/p> {} .\n",
        (0..5000)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let small = StreamConfig {
        max_statement_bytes: 4096,
        ..cfg(512, 512)
    };
    let e = format_stream(
        || Ok(big.as_bytes()),
        io::sink(),
        Language::Turtle,
        &Options::default(),
        &small,
    )
    .unwrap_err();
    assert_eq!(e, FormatError::TooLarge);
    // an unterminated bracket is the syntax error it is, not a size problem
    let bad = format!("<http://e/s> <http://e/p> [ <http://e/q> 1 .\n{text}");
    let e = format_stream(
        || Ok(bad.as_bytes()),
        io::sink(),
        Language::Turtle,
        &Options::default(),
        &small,
    )
    .unwrap_err();
    assert!(matches!(e, FormatError::Syntax { .. }), "{e:?}");
    // the second read of `prune-prefixes` fails to open
    let mut opened = 0;
    let e = format_stream(
        || {
            opened += 1;
            match opened {
                1 => Ok(text.as_bytes()),
                _ => Err(io::Error::other("gone")),
            }
        },
        io::sink(),
        Language::Turtle,
        &Options {
            prune_prefixes: true,
            ..Options::default()
        },
        &cfg(512, 512),
    )
    .unwrap_err();
    assert!(e.to_string().contains("gone"), "{e}");
}

// ------------------------------------------------------------------- memory ------

/// A generated document, produced as it is read: `n` statements under a few prefixes,
/// with comments and blank nodes; in TriG, all in one graph block.
struct Generated {
    next: u64,
    n: u64,
    trig: bool,
    buf: Vec<u8>,
    at: usize,
}

impl Generated {
    fn new(n: u64, trig: bool) -> Generated {
        let mut head = b"# generated\nPREFIX ex: <http://example.org/>\nPREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\n\n".to_vec();
        if trig {
            head.extend_from_slice(b"GRAPH ex:g {\n");
        }
        Generated {
            next: 0,
            n,
            trig,
            buf: head,
            at: 0,
        }
    }
}

impl Read for Generated {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.at == self.buf.len() {
            if self.next == self.n {
                if self.trig && self.next < u64::MAX {
                    self.buf = b"}\n".to_vec();
                    self.at = 0;
                    self.next = u64::MAX;
                    continue;
                }
                return Ok(0);
            }
            if self.next > self.n {
                return Ok(0);
            }
            let i = self.next;
            self.next += 1;
            self.buf.clear();
            self.at = 0;
            let line = match i % 4 {
                0 => format!(
                    "<http://example.org/s{i}> <http://example.org/p> \"{i}\"^^xsd:integer, _:b{i} .\n"
                ),
                1 => format!("# about {i}\nex:s{i} a ex:C ; ex:q [ ex:r {i} ] .\n"),
                2 => format!("ex:s{i}   ex:p   \"x{i}\" .   # trailing\n\n"),
                _ => format!("_:b{} ex:p ( 1 2 {i} ) .\n", i - 3),
            };
            self.buf.extend_from_slice(line.as_bytes());
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

const MEMORY_CHILD: &str = "SPARKLES_FMT_TURTLE_MEMORY_CHILD";

/// Run in a process of its own by [`memory_stays_bounded`], so that no other test's
/// allocations count.
#[test]
#[ignore = "run by memory_stays_bounded in a process of its own"]
fn memory_child() {
    if std::env::var_os(MEMORY_CHILD).is_none() {
        return;
    }
    // the formatter takes about 2 s per MB unoptimized: a few MB in windows of 16 KiB
    const N: u64 = 40_000;
    let input = common::read_len(Generated::new(N, false));
    let measure = |trig: bool, opts: &Options| {
        let (stats, peak) = common::measure_peak(|| {
            format_stream(
                || Ok(BufReader::new(Generated::new(N, trig))),
                io::sink(),
                lang(trig),
                opts,
                &cfg(16 << 10, 64 << 10),
            )
            .unwrap()
        });
        assert_eq!(stats.statements, N);
        assert!(stats.changed);
        peak
    };
    let pruned = measure(
        false,
        &Options {
            prune_prefixes: true,
            ..Options::default()
        },
    );
    let trig = measure(true, &Options::default());
    eprintln!(
        "input {} KiB; peak heap: {} KiB Turtle with prune-prefixes (two passes), {} KiB TriG \
         (one graph block), in windows of 16 KiB",
        input >> 10,
        pruned >> 10,
        trig >> 10
    );
    assert!(input > 2 << 20);
    for (what, peak) in [("Turtle", pruned), ("TriG", trig)] {
        assert!(peak < 4 << 20, "{what}: streaming held {peak} bytes");
    }
}

#[test]
fn memory_stays_bounded() {
    common::run_memory_child(MEMORY_CHILD);
}

/// Large (> 256 KiB) Turtle and TriG inputs formatted via transparent chunking in
/// `format()` and via parallel `format_turtle_stream()` match single-shot whole-document
/// formatting (`check::run`) byte-for-byte, including comments, blank-line groups,
/// multiline strings, `[...]`/`(...)` lists, `GRAPH { ... }` blocks, mid-file directive
/// redefinitions, and both `pretty` and `minified` styles.
#[test]
fn large_chunked_and_parallel_match_single_shot() {
    let mut ttl = String::from(
        "# Large Turtle equivalence fixture\n\n@prefix ex: <http://example.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\n",
    );
    let mut i = 0u64;
    while ttl.len() < 320 << 10 {
        match i % 6 {
            0 => ttl.push_str(&format!(
                "<http://example.org/s{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> ex:C ; ex:n \"{i}\"^^xsd:integer ; ex:list ( 1 2 {i} ) .\n\n"
            )),
            1 => ttl.push_str(&format!(
                "# group {i}\nex:s{i} ex:p [ ex:a 1 ; ex:b 'single' ] ; ex:q ex:x, ex:y . # trail {i}\n"
            )),
            2 => ttl.push_str(&format!(
                "_:b{i} ex:note '''line 1 of {i}\nline 2 of {i}''' .\n\n\n"
            )),
            3 if i % 600 == 3 => ttl.push_str(&format!(
                "BASE <http://example.org/base{i}/>\nPREFIX rel: <rel/>\n<local> rel:p <http://example.org/s{i}> .\n"
            )),
            4 => ttl.push_str(&format!(
                "# sparkles-fmt: ignore\nex:raw{i}   ex:p   'kept' .\n"
            )),
            _ => ttl.push_str(&format!("ex:t{i} ex:p ex:o{i} .\n")),
        }
        i += 1;
    }

    let mut trig =
        String::from("# Large TriG equivalence fixture\n\nPREFIX ex: <http://example.org/>\n\n");
    let mut g = 0u64;
    while trig.len() < 320 << 10 {
        trig.push_str(&format!("GRAPH ex:g{g} {{\n"));
        for j in 0..40u64 {
            let id = g * 40 + j;
            match j % 3 {
                0 => trig.push_str(&format!(
                    "  ex:s{id} a ex:Item ; ex:val [ ex:k {id} ] ; ex:seq ( 1 {id} ) .\n"
                )),
                1 => trig.push_str(&format!("  # note {id}\n  ex:s{id} ex:p \"v{id}\" . # t\n")),
                _ => trig.push_str(&format!("  _:n{id} ex:p '''a\nb{id}''' .\n")),
            }
        }
        trig.push_str("}\n\n");
        g += 1;
    }

    for (name, text, trig_flag) in [("turtle", &ttl, false), ("trig", &trig, true)] {
        let language = lang(trig_flag);
        for (label, opts, style) in [
            ("pretty", Options::default(), OutputStyle::Pretty),
            ("minified", Options::default(), OutputStyle::Minified),
            (
                "pruned",
                Options {
                    prune_prefixes: true,
                    ..Options::default()
                },
                OutputStyle::Pretty,
            ),
        ] {
            let single_shot = sparkles_fmt::check::run(
                &sparkles_fmt::turtle::StyledTurtle::new(trig_flag, style),
                text,
                &opts,
            )
            .unwrap();
            let chunked = format_with_style(text, language, &opts, style).unwrap();
            assert_eq!(
                chunked.text, single_shot.text,
                "{name}/{label}: transparent chunked format_with_style() differed from single-shot"
            );
            assert_eq!(chunked.changed, single_shot.changed);

            let base_cfg = StreamConfig {
                window_bytes: 32 << 10,
                read_bytes: 32 << 10,
                ..StreamConfig::default()
            };
            let mut par_out = Vec::new();
            let par_opts = TurtleStreamOptions::new(base_cfg.clone())
                .with_style(style)
                .with_threads(4);
            sparkles_fmt::format_turtle_stream_with_options(
                || Ok(text.as_bytes()),
                &mut par_out,
                language,
                &opts,
                &par_opts,
            )
            .unwrap();
            assert_eq!(
                String::from_utf8(par_out).unwrap(),
                single_shot.text,
                "{name}/{label}: parallel stream differed from single-shot"
            );

            let mut seq_out = Vec::new();
            let seq_opts = TurtleStreamOptions::new(base_cfg)
                .with_style(style)
                .with_threads(1);
            sparkles_fmt::format_turtle_stream_with_options(
                || Ok(text.as_bytes()),
                &mut seq_out,
                language,
                &opts,
                &seq_opts,
            )
            .unwrap();
            assert_eq!(
                String::from_utf8(seq_out).unwrap(),
                single_shot.text,
                "{name}/{label}: single-threaded stream differed from single-shot"
            );

            // Idempotence on the formatted output through transparent chunking.
            let again = format_with_style(&chunked.text, language, &opts, style).unwrap();
            assert_eq!(again.text, chunked.text, "{name}/{label}: not idempotent");
            assert!(
                !again.changed,
                "{name}/{label}: second format reported changed"
            );
        }
    }
}

/// Finding 1 regression: window cuts must include same-line trailing `# ...` comments so
/// predicate ordering and idempotence match single-shot across pretty, minified, and
/// conventional layouts regardless of thread count or window size.
#[test]
fn trailing_comment_at_window_cut_matches_single_shot() {
    let text = format!(
        "#{}\n<s> <p> 1 ; # inner\n a <c> . # outer\n#{}\n",
        "z".repeat(131_043),
        "x".repeat(131_072)
    );
    let cases = [
        ("pretty", Options::default(), OutputStyle::Pretty),
        ("minified", Options::default(), OutputStyle::Minified),
        (
            "conventional",
            Options {
                turtle_layout: TurtleLayout::Conventional,
                ..Options::default()
            },
            OutputStyle::Pretty,
        ),
    ];
    for (label, opts, style) in cases {
        let single_shot = sparkles_fmt::check::run(
            &sparkles_fmt::turtle::StyledTurtle::new(false, style),
            &text,
            &opts,
        )
        .unwrap();
        let via_format = format_with_style(&text, Language::Turtle, &opts, style).unwrap();
        assert_eq!(
            via_format.text, single_shot.text,
            "{label}: format_with_style differed from single-shot"
        );
        let again = format_with_style(&via_format.text, Language::Turtle, &opts, style).unwrap();
        assert_eq!(again.text, via_format.text, "{label}: not idempotent");
        assert!(!again.changed);

        for threads in [1, 2, 4] {
            for window_bytes in [1, 64, 128 << 10] {
                let mut out = Vec::new();
                let stream_opts = TurtleStreamOptions::new(StreamConfig {
                    window_bytes,
                    read_bytes: 64 << 10,
                    ..StreamConfig::default()
                })
                .with_style(style)
                .with_threads(threads);
                sparkles_fmt::format_turtle_stream_with_options(
                    || Ok(text.as_bytes()),
                    &mut out,
                    Language::Turtle,
                    &opts,
                    &stream_opts,
                )
                .unwrap();
                assert_eq!(
                    String::from_utf8(out).unwrap(),
                    single_shot.text,
                    "{label}: threads={threads} window={window_bytes} differed from single-shot"
                );
            }
        }
    }
}

/// Finding 2 regression: streaming Turtle and TriG enforce the 256-level bracket nesting
/// limit before recursive parsing in both passes and report exact source coordinates.
#[test]
fn streaming_enforces_nesting_limit() {
    let pad = format!("#{}\n", "a".repeat(260 << 10));
    let depth = sparkles_fmt::sparql::MAX_DEPTH + 4;
    let deep_stmt = format!("{}<p> 1{} .\n", "[ <q> ".repeat(depth), "]".repeat(depth));
    let ttl = format!("{pad}{deep_stmt}");
    let trig = format!("{pad}GRAPH <g> {{\n{deep_stmt}}}\n");

    for (name, text, trig_flag) in [("turtle", &ttl, false), ("trig", &trig, true)] {
        let language = lang(trig_flag);
        let expected = sparkles_fmt::check::run(
            &sparkles_fmt::turtle::Turtle { trig: trig_flag },
            text,
            &Options::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                &expected,
                FormatError::Unsupported { message, .. } if message.contains("nesting deeper")
            ),
            "{name}: expected nesting error, got {expected:?}"
        );
        // Large input through transparent chunking in `format()`
        let got_format = format(text, language, &Options::default()).unwrap_err();
        assert_eq!(got_format, expected, "{name}: format() mismatch");

        // Direct streaming with and without `prune_prefixes` (tests both passes)
        for prune in [false, true] {
            let opts = Options {
                prune_prefixes: prune,
                ..Options::default()
            };
            let got_stream = format_stream(
                || Ok(text.as_bytes()),
                io::sink(),
                language,
                &opts,
                &StreamConfig::default(),
            )
            .unwrap_err();
            assert_eq!(
                got_stream, expected,
                "{name} (prune={prune}): format_stream mismatch"
            );
        }
    }
}

/// Finding 3 regression: `Options` and `StreamConfig` remain exhaustively constructible
/// and destructurable with their exact stable public fields.
#[test]
fn stable_options_and_stream_config_exhaustive_compat() {
    let opts = Options {
        line_width: 100,
        indent_width: 2,
        sort: false,
        prune_prefixes: false,
        canonicalize: false,
        directive_style: DirectiveStyle::Sparql,
        prefix_groups: Vec::new(),
        type_shorthand: true,
        compact_iris: true,
        quote_style: QuoteStyle::Double,
        operator_position: OperatorPosition::Leading,
        turtle_layout: TurtleLayout::Diff,
        align_values: false,
        cursor: None,
        deadline: None,
    };
    let Options {
        line_width,
        indent_width,
        sort,
        prune_prefixes,
        canonicalize,
        directive_style,
        prefix_groups,
        type_shorthand,
        compact_iris,
        quote_style,
        operator_position,
        turtle_layout,
        align_values,
        cursor,
        deadline,
    } = opts;
    assert_eq!(line_width, 100);
    assert_eq!(indent_width, 2);
    assert!(!sort && !prune_prefixes && !canonicalize && !align_values);
    assert!(type_shorthand && compact_iris && prefix_groups.is_empty());
    assert_eq!(directive_style, DirectiveStyle::Sparql);
    assert_eq!(quote_style, QuoteStyle::Double);
    assert_eq!(operator_position, OperatorPosition::Leading);
    assert_eq!(turtle_layout, TurtleLayout::Diff);
    assert!(cursor.is_none() && deadline.is_none());

    let cfg = StreamConfig {
        window_bytes: 64 << 10,
        max_statement_bytes: 256 << 20,
        read_bytes: 64 << 10,
    };
    let StreamConfig {
        window_bytes,
        max_statement_bytes,
        read_bytes,
    } = cfg;
    assert_eq!(window_bytes, 64 << 10);
    assert_eq!(max_statement_bytes, 256 << 20);
    assert_eq!(read_bytes, 64 << 10);
}

/// Finding 4 regression: first-error reporting is independent of thread count even when a
/// later chunk contains invalid UTF-8 while earlier windows are still queued in a batch.
#[test]
fn first_error_is_independent_of_thread_count() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"<s> 2 .\n");
    for _ in 0..13_000 {
        bytes.extend_from_slice(b"<s> <p> 1 .\n");
    }
    bytes.extend_from_slice(b"\xff\n");

    let mut errors = Vec::new();
    for threads in [1, 2, 4] {
        let so = TurtleStreamOptions::new(StreamConfig::default()).with_threads(threads);
        let err = format_stream_with_options(
            || Ok(bytes.as_slice()),
            io::sink(),
            Language::Turtle,
            &Options::default(),
            &so,
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                FormatError::Syntax {
                    line: 1,
                    column: 5,
                    ..
                }
            ),
            "threads={threads}: expected line 1 col 5, got {err:?}"
        );
        errors.push(err);
    }
    assert_eq!(errors[0], errors[1]);
    assert_eq!(errors[1], errors[2]);
}

/// Finding 5 regression: short statements packed onto one long physical line respect
/// `max_statement_bytes` instead of failing because no newline was seen yet.
#[test]
fn short_statements_on_one_long_line_respect_max_bytes() {
    let text = "<s> <p> 1 . ".repeat(100);
    let text = text.trim_end();
    let expected = format(text, Language::Turtle, &Options::default()).unwrap();

    for read_bytes in [16, 64, 128 << 10] {
        let mut out = Vec::new();
        let cfg = StreamConfig {
            window_bytes: 128 << 10,
            max_statement_bytes: 24,
            read_bytes,
        };
        let stats = format_stream(
            || Ok(text.as_bytes()),
            &mut out,
            Language::Turtle,
            &Options::default(),
            &cfg,
        )
        .unwrap_or_else(|e| panic!("read_bytes={read_bytes}: unexpected error {e}"));
        assert_eq!(String::from_utf8(out).unwrap(), expected.text);
        assert_eq!(stats.statements, 100);
        assert!(stats.changed);
    }

    // A genuinely huge single statement on one physical line is still refused.
    let huge = format!("<s> <p> \"{}\" .", "a".repeat(200));
    let err = format_stream(
        || Ok(huge.as_bytes()),
        io::sink(),
        Language::Turtle,
        &Options::default(),
        &StreamConfig {
            window_bytes: 128 << 10,
            max_statement_bytes: 24,
            read_bytes: 128 << 10,
        },
    )
    .unwrap_err();
    assert_eq!(err, FormatError::TooLarge);
}

/// Astra r2 Finding 1 regression: partial reads ending inside `1.e+2`, `_:a...b`, or
/// `ex:a...b` must never prematurely commit `.` as a statement terminator.
#[test]
fn partial_reads_do_not_split_dotted_or_exponent_tokens() {
    let cases = [
        ("<s> <p> 1.e+2 . <s> <p> 1.e-3 . <s> <p> 2.5e+10 .", 32),
        ("<s> <p> _:a...b . _:c..d <p> _:e...f .", 32),
        (
            "PREFIX ex: <http://example.org/> <s> <p> ex:a...b . ex:c..d <p> ex:e...f .",
            56,
        ),
        // An apparent keyword can grow into a prefix and dots can precede
        // either form of local name escape.
        (
            "PREFIX a...b: <http://e/> a...b:s a...b:p a...b:x...%2F, a...b:y...\\~ .",
            96,
        ),
        // Exact read-boundary cuts right after `1.e+`, `_:a...`, and `ex:a...`.
        ("<s> <p> 1 . <s> <p> 1.e+2 .", 23),
        ("<s> <p> 1 . <s> <p> _:a...b .", 25),
        (
            "PREFIX ex: <http://e/>\n<s> <p> 1 . <s> <p> 1 . <s> <p> 1 . <s> <p> ex:a...b .",
            39,
        ),
    ];
    for (text, max_statement_bytes) in cases {
        let expected = format(text, Language::Turtle, &Options::default()).unwrap();
        // Force read boundaries at every possible small stride and exact mid-token cuts
        // so partial-line scanning triggers right inside `1.e+`, `_:a...`, and `ex:a...`.
        for read_bytes in (1..=12).chain([24, 26, 48]) {
            let mut out = Vec::new();
            let cfg = StreamConfig {
                window_bytes: 1,
                max_statement_bytes,
                read_bytes,
            };
            format_stream(
                || Ok(text.as_bytes()),
                &mut out,
                Language::Turtle,
                &Options::default(),
                &cfg,
            )
            .unwrap_or_else(|e| panic!("read_bytes={read_bytes} on {text:?}: {e}"));
            assert_eq!(
                String::from_utf8(out).unwrap(),
                expected.text,
                "read_bytes={read_bytes} on {text:?}"
            );
        }
    }
}

/// Astra r2 Finding 2 regression: short statements on a trailing partial line (after an
/// earlier `\n` and with no final `\n`) must still be scanned and accepted under `--max-bytes`.
#[test]
fn short_statements_on_trailing_partial_line_respect_max_bytes() {
    let text = format!("# h\n{}", "<s> <p> 1 . ".repeat(3));
    let expected = format(&text, Language::Turtle, &Options::default()).unwrap();

    for read_bytes in [8, 24, 64, 128 << 10] {
        let mut out = Vec::new();
        let cfg = StreamConfig {
            window_bytes: 128 << 10,
            max_statement_bytes: 24,
            read_bytes,
        };
        let stats = format_stream(
            || Ok(text.as_bytes()),
            &mut out,
            Language::Turtle,
            &Options::default(),
            &cfg,
        )
        .unwrap_or_else(|e| panic!("read_bytes={read_bytes}: unexpected error {e}"));
        assert_eq!(String::from_utf8(out).unwrap(), expected.text);
        assert_eq!(stats.statements, 3);
    }
}

/// Astra r2 Finding 3 regression: when an earlier statement has a syntax error and a later
/// statement in the same window exceeds the 256-level nesting limit, every thread count
/// reports the same earliest error (`2:5`).
#[test]
fn syntax_before_deep_nesting_reports_earliest_error_for_all_threads() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"<s> <p> 1 . # c\n");
    bytes.extend_from_slice(b"<s> 2 .\n");
    bytes.extend_from_slice(b"<x> <p> ");
    bytes.extend(std::iter::repeat_n(b'(', 257));
    bytes.extend_from_slice(b"1");
    bytes.extend(std::iter::repeat_n(b')', 257));
    bytes.extend_from_slice(b" .\n\xff\n");

    let mut errors = Vec::new();
    for threads in [1, 2, 4] {
        let so = TurtleStreamOptions::new(StreamConfig {
            window_bytes: 1024,
            read_bytes: 1024,
            ..StreamConfig::default()
        })
        .with_threads(threads);
        let err = format_stream_with_options(
            || Ok(bytes.as_slice()),
            io::sink(),
            Language::Turtle,
            &Options::default(),
            &so,
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                FormatError::Syntax {
                    line: 2,
                    column: 5,
                    ..
                }
            ),
            "threads={threads}: expected syntax error at 2:5, got {err:?}"
        );
        errors.push(err);
    }
    assert_eq!(errors[0], errors[1]);
    assert_eq!(errors[1], errors[2]);
}

/// Astra r2 Finding 4 regression: brackets inside a huge unclosed triple-quoted literal
/// must NOT trigger the nesting-depth error in `too_large`; they must report `TooLarge`.
#[test]
fn too_large_ignores_brackets_inside_unclosed_triple_quoted_literal() {
    let text = format!(
        "<s> <p> \"\"\"{}{}\"\"\" .\n",
        "(".repeat(300),
        "a".repeat(8300)
    );
    for read_bytes in [1024, 4096, 8192] {
        let err = format_stream(
            || Ok(text.as_bytes()),
            io::sink(),
            Language::Turtle,
            &Options::default(),
            &StreamConfig {
                window_bytes: 1024,
                max_statement_bytes: 1024,
                read_bytes,
            },
        )
        .unwrap_err();
        assert_eq!(err, FormatError::TooLarge, "read_bytes={read_bytes}");
    }
}

#[test]
fn trig_nesting_after_inner_cut_is_independent_of_threads() {
    let text = format!(
        "GRAPH <g> {{ <s> <p> 1 . # c\n{}<x> <p> 2 .\n<s> <p> {}1{} .\n}}",
        " ".repeat(131_072),
        "(".repeat(257),
        ")".repeat(257),
    );
    let expected = format(&text, Language::TriG, &Options::default()).unwrap_err();
    assert!(
        matches!(&expected, FormatError::Unsupported { line: 3, column: 264, message } if message.contains("nesting deeper"))
    );
    for threads in [1, 2, 4] {
        let err = format_stream_with_options(
            || Ok(text.as_bytes()),
            io::sink(),
            Language::TriG,
            &Options::default(),
            &TurtleStreamOptions::new(StreamConfig::default()).with_threads(threads),
        )
        .unwrap_err();
        assert_eq!(err, expected, "threads={threads}");
    }
}

#[test]
fn compact_statements_without_newlines_respect_max_bytes() {
    let opts = Options::default();
    for statement in ["[]a[].", "[]a().", "[]a'x'.", "[]a[<p>1]."] {
        let text = statement.repeat(5);
        let expected = format(&text, Language::Turtle, &opts).unwrap();
        for read_bytes in [1, 6, 24, 128 << 10] {
            let config = StreamConfig {
                max_statement_bytes: 24,
                read_bytes,
                ..StreamConfig::default()
            };
            assert_eq!(
                stream(&text, false, &opts, &config).unwrap(),
                expected.text,
                "{statement} read_bytes={read_bytes}"
            );
        }
    }
}

#[test]
fn truncated_dotted_labels_report_too_large() {
    for start in ["<s> <p> _:a", "PREFIX ex: <http://e/> <s> <p> ex:a"] {
        let text = format!("{start}{}b .\n", ".".repeat(8500));
        let opts = Options::default();
        format(&text, Language::Turtle, &opts).unwrap();
        for read_bytes in [1024, 4096, 8192] {
            let config = StreamConfig {
                max_statement_bytes: 1024,
                read_bytes,
                ..StreamConfig::default()
            };
            assert_eq!(
                stream(&text, false, &opts, &config).unwrap_err(),
                FormatError::TooLarge,
                "{start} read_bytes={read_bytes}"
            );
        }
    }
}

#[test]
fn a_single_line_emits_a_window_before_the_next_read() {
    assert_writes_before_eof(&"<s> <p> 1 . ".repeat(12_000), 128 << 10);
}

#[test]
fn adjacent_labels_and_signed_numbers_respect_max_bytes() {
    let text = format!("PREFIX : <e>\n[]a[].\n{}", "_:a:p+1.".repeat(5));
    let opts = Options::default();
    let expected = format(&text, Language::Turtle, &opts).unwrap();
    for read_bytes in (1..=24).chain([128 << 10]) {
        let config = StreamConfig {
            max_statement_bytes: 24,
            read_bytes,
            ..StreamConfig::default()
        };
        assert_eq!(
            stream(&text, false, &opts, &config).unwrap(),
            expected.text,
            "read_bytes={read_bytes}"
        );
    }
}

#[test]
fn adjacent_labels_and_signed_numbers_emit_before_eof() {
    let text = format!("PREFIX : <e>\n[]a[].\n{}", "_:a:p+1.".repeat(5));
    // The first statement alone is below the window size.
    assert_writes_before_eof(&text, 32);
}

fn assert_writes_before_eof(text: &str, window_bytes: usize) {
    // The writer must be reached while the reader still has no newline or EOF.
    let err = format_stream_with_options(
        || {
            Ok(BufReader::new(FailingReader::new(
                text.as_bytes(),
                text.len(),
                "read past window",
            )))
        },
        FailingWriter::other("wrote window"),
        Language::Turtle,
        &Options::default(),
        &TurtleStreamOptions::new(StreamConfig {
            window_bytes,
            max_statement_bytes: u64::MAX,
            ..StreamConfig::default()
        })
        .with_threads(1),
    )
    .unwrap_err();
    assert!(err.to_string().contains("wrote window"), "{err}");
}
