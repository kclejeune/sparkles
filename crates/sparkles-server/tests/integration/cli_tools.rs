//! The file-level tools run as the real binary (spec G05): `convert`/`riot`, `qparse`,
//! `uparse`, `compare`, `iri`, `langtag`, `rset`, `load --check`, and `rsparql` and
//! `rupdate` against a running server. Exit statuses are part of each command's contract.

#[cfg(feature = "auth")]
use crate::common;
use crate::common::{run_local as run, run_stdin_in as run_stdin, stderr as err, stdout as out};

use std::io::Write as _;

#[cfg(feature = "text")]
#[test]
fn text_index_completes_a_pending_reconfiguration() {
    use sparkles::store::Store;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let store = Store::open(root, Default::default()).unwrap();
    let mut config = store.enable_text(Default::default()).unwrap().config;
    drop(store);
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("text/meta.json")).unwrap()).unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(meta["payload"].as_str().unwrap()).unwrap();
    config.max_hits = 17;
    let pending = root.join("text.pending.json");
    std::fs::write(
        &pending,
        sparkles::formats::settings_to_vec(
            "text.pending.json",
            &serde_json::json!({"base": payload["config"], "config": config}),
        )
        .unwrap(),
    )
    .unwrap();

    let output = run(root, &["index", "text", "build", "--store", "."]);
    assert!(output.status.success(), "{}", err(&output));
    assert!(!pending.exists());
    let active: sparkles::text::TextConfig = sparkles::formats::settings_from_slice(
        "text.json",
        &std::fs::read(root.join("text.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(active.max_hits, 17);
}

const TTL: &str = r#"@prefix ex: <http://example.org/> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
ex:alice foaf:name "Alice"@en ; foaf:knows [ foaf:name "Bob" ] .
"#;

const TRIG: &str =
    "@prefix ex: <http://example.org/> .\nex:g { ex:s ex:p ex:o . }\nex:s2 ex:p ex:o2 .\n";

fn setup() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a.ttl"), TTL).unwrap();
    std::fs::write(d.path().join("g.trig"), TRIG).unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(TTL.as_bytes()).unwrap();
    std::fs::write(d.path().join("a.ttl.gz"), gz.finish().unwrap()).unwrap();
    std::fs::write(
        d.path().join("bad.nt"),
        "<http://e/s> <http://e/p> \"a\" .\n<http://e/s> <http://e/p> .\n<http://e/s> <http://e/p> \"b\" .\n",
    )
    .unwrap();
    std::fs::write(
        d.path().join("odd.ttl"),
        "<HTTP://example.org/a> <http://example.org/p> \"x\"@zh-yue .\n",
    )
    .unwrap();
    d
}

#[test]
fn convert_streams_between_syntaxes() {
    let d = setup();
    let dir = d.path();
    // N-Quads by default; gzip detected
    let o = run(dir, &["tools", "convert", "a.ttl.gz"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(out(&o).lines().count(), 3, "{}", out(&o));
    assert!(
        out(&o)
            .contains("<http://example.org/alice> <http://xmlns.com/foaf/0.1/name> \"Alice\"@en .")
    );
    // Turtle keeps the input's prefixes; `riot` is an alias; standard input with --input-format
    let o = run_stdin(
        dir,
        &[
            "tools",
            "convert",
            "--input-format",
            "ttl",
            "--output-format",
            "turtle",
        ],
        TTL.as_bytes(),
    );
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        out(&o).contains("@prefix foaf:") && out(&o).contains("ex:alice"),
        "{}",
        out(&o)
    );
    // named graphs: dropped with a warning for a triple syntax, or merged
    let o = run(
        dir,
        &["tools", "convert", "g.trig", "--output-format", "nt"],
    );
    assert_eq!(out(&o).lines().count(), 1);
    assert!(err(&o).contains("dropped 1 quad"), "{}", err(&o));
    let o = run(
        dir,
        &[
            "tools",
            "convert",
            "g.trig",
            "--output-format",
            "nt",
            "--merge",
        ],
    );
    assert_eq!(out(&o).lines().count(), 2);
    let o = run(dir, &["tools", "convert", "g.trig"]);
    assert!(out(&o).contains("<http://example.org/g> ."), "{}", out(&o));
    // compressed output
    let o = run(dir, &["tools", "convert", "a.ttl", "--compress"]);
    assert_eq!(&o.stdout[..2], &[0x1f, 0x8b]);
    // unknown syntax
    let o = run(
        dir,
        &["tools", "convert", "a.ttl", "--output-format", "csv"],
    );
    assert!(!o.status.success());
}

#[test]
fn jsonld_forms_are_written_by_convert_dump_and_query() {
    use serde_json::{Value, json};
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    write(
        "lib.ttl",
        "@prefix ex: <http://example.org/> .\n\
         ex:library a ex:Library ; ex:holds ex:book .\n\
         ex:book a ex:Book ; ex:title \"Emma\" .\n",
    );
    write(
        "doc.jsonld",
        r#"{"@context": "http://ctx.test/c", "@id": "http://example.org/book", "title": "Emma"}"#,
    );
    write(
        "context.jsonld",
        r#"{"@context": {"title": "http://example.org/title", "holds": "http://example.org/holds"}}"#,
    );
    write(
        "frame.jsonld",
        r#"{"@context": {"@vocab": "http://example.org/"}, "@type": "Library", "holds": {}}"#,
    );
    let json = |args: &[&str]| -> Value {
        let o = run(dir, args);
        assert!(o.status.success(), "{args:?}: {}", err(&o));
        serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", out(&o)))
    };
    let framed = json!({
        "@context": {"@vocab": "http://example.org/"},
        "@id": "http://example.org/library",
        "@type": "Library",
        "holds": {"@id": "http://example.org/book", "@type": "Book", "title": "Emma"}
    });
    let frame = ["--jsonld-mode", "frame", "--frame", "frame.jsonld"];
    let with = |args: &[&'static str], more: &[&'static str]| [args, more].concat();

    assert_eq!(
        json(&with(&["tools", "convert", "lib.ttl"], &frame)),
        framed
    );
    // without a context, the prefixes of the input make one
    let compacted = json(&["tools", "convert", "lib.ttl", "--jsonld-mode", "compact"]);
    assert_eq!(compacted["@context"], json!({"ex": "http://example.org/"}));
    assert_eq!(compacted["@graph"][0]["@id"], "ex:book");

    // a document names a remote context: refused, unless the context is registered
    let expand = ["tools", "convert", "doc.jsonld", "--jsonld-mode", "expand"];
    let o = run(dir, &expand);
    assert_eq!(o.status.code(), Some(1));
    assert!(o.stdout.is_empty(), "{}", out(&o));
    assert!(err(&o).contains("http://ctx.test/c"), "{}", err(&o));
    let registered = ["--jsonld-context", "http://ctx.test/c=context.jsonld"];
    assert_eq!(
        json(&with(&expand, &registered)),
        json!([{
            "@id": "http://example.org/book",
            "http://example.org/title": [{"@value": "Emma"}]
        }])
    );

    // also where the document goes through RDF
    for more in [&["--merge"][..], &["--check"], &["--lenient"], &["lib.ttl"]] {
        let args = [&expand[..], &registered[..], more].concat();
        let text = json(&args).to_string();
        assert!(
            text.contains(r#""http://example.org/title":[{"@value":"Emma"}]"#),
            "{text}"
        );
    }

    // no file that the forms read is replaced
    let context = std::fs::read(dir.join("context.jsonld")).unwrap();
    std::fs::create_dir(dir.join("in")).unwrap();
    std::fs::copy(dir.join("doc.jsonld"), dir.join("in/context.jsonld")).unwrap();
    for output in [
        &["doc.jsonld", "-o", "context.jsonld"][..],
        &[
            "in/context.jsonld",
            "--out-dir",
            ".",
            "--overwrite",
            "--yes",
        ],
    ] {
        let args = [
            &["tools", "convert", "--jsonld-mode", "expand"][..],
            &registered[..],
            output,
        ]
        .concat();
        let o = run(dir, &args);
        assert!(!o.status.success(), "{args:?}");
        assert!(
            err(&o).contains("context.jsonld is the input"),
            "{}",
            err(&o)
        );
        assert_eq!(std::fs::read(dir.join("context.jsonld")).unwrap(), context);
    }

    // another output syntax does not fit
    let o = run(
        dir,
        &[
            "tools",
            "convert",
            "lib.ttl",
            "--jsonld-mode",
            "expand",
            "--output-format",
            "ttl",
        ],
    );
    assert!(!o.status.success());
    let o = run(
        dir,
        &[
            "tools",
            "convert",
            "lib.ttl",
            "--jsonld-mode",
            "expand",
            "--count",
        ],
    );
    assert_eq!(o.status.code(), Some(2));

    let o = run(dir, &["load", "--create", "--store", "db", "lib.ttl"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(json(&with(&["dump", "--store", "db"], &frame)), framed);
    let o = run(
        dir,
        &with(
            &["dump", "--store", "db", "--output", "frame.jsonld"],
            &frame,
        ),
    );
    assert!(!o.status.success());
    assert!(err(&o).contains("frame.jsonld is the input"), "{}", err(&o));
    let construct = "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }";
    assert_eq!(
        json(&with(&["query", "--store", "db", construct], &frame)),
        framed
    );
    let flat = json(&[
        "query",
        "--store",
        "db",
        construct,
        "--jsonld-mode",
        "flatten",
        "--context",
        "context.jsonld",
    ]);
    assert_eq!(flat["@graph"][0]["title"], "Emma");
    let o = run(
        dir,
        &[
            "query",
            "--store",
            "db",
            "ASK {}",
            "--jsonld-mode",
            "expand",
        ],
    );
    assert!(!o.status.success());
    assert!(err(&o).contains("CONSTRUCT"), "{}", err(&o));
}

#[test]
fn convert_counts_and_validates() {
    let d = setup();
    let dir = d.path();
    let o = run(dir, &["tools", "convert", "--count", "a.ttl", "g.trig"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(out(&o), "a.ttl: 3 triples\ng.trig: 2 quads\ntotal: 5\n");
    // a syntax error has its position and exit status 1
    let o = run(dir, &["tools", "convert", "--validate", "bad.nt"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("bad.nt:2:27: "), "{}", err(&o));
    let o = run(dir, &["tools", "convert", "--count", "bad.nt"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("bad.nt: 2 triples"), "{}", out(&o));
    // warnings: printed with --check, fatal with --strict and --validate
    let o = run(dir, &["tools", "convert", "--check", "odd.ttl"]);
    assert!(o.status.success());
    assert!(
        err(&o).contains("[scheme-case]") && err(&o).contains("[extlang]"),
        "{}",
        err(&o)
    );
    assert_eq!(out(&o).lines().count(), 1);
    let o = run(dir, &["tools", "convert", "--validate", "odd.ttl"]);
    assert_eq!(o.status.code(), Some(1));
    let o = run(dir, &["tools", "convert", "--validate", "a.ttl"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(out(&o), "");
}

/// An output file is written through a temporary file: an output that is one of the
/// inputs is refused, and a failed conversion leaves an existing output as it was.
#[test]
fn convert_never_destroys_its_input_or_an_existing_output() {
    let d = setup();
    let dir = d.path();
    let nt = "<http://e/s> <http://e/p> <http://e/o> .\n";
    std::fs::write(dir.join("one.nt"), nt).unwrap();
    let refused = |args: &[&str]| {
        let o = run(dir, args);
        assert_eq!(o.status.code(), Some(1), "{args:?}: {}", err(&o));
        assert!(err(&o).contains("is the input"), "{args:?}: {}", err(&o));
        assert_eq!(std::fs::read_to_string(dir.join("one.nt")).unwrap(), nt);
    };
    // the same path
    refused(&["tools", "convert", "one.nt", "-o", "one.nt"]);
    refused(&["tools", "convert", "a.ttl", "one.nt", "-o", "./one.nt"]);
    #[cfg(unix)]
    {
        // a symbolic link to the input, either way round
        std::os::unix::fs::symlink(dir.join("one.nt"), dir.join("link.nt")).unwrap();
        refused(&["tools", "convert", "one.nt", "-o", "link.nt"]);
        refused(&["tools", "convert", "link.nt", "-o", "one.nt"]);
        // a hard link
        std::fs::hard_link(dir.join("one.nt"), dir.join("hard.nt")).unwrap();
        refused(&["tools", "convert", "one.nt", "-o", "hard.nt"]);
        // out-dir conversion refuses it too
        std::fs::create_dir(dir.join("o")).unwrap();
        std::fs::write(dir.join("o/same.nt"), nt).unwrap();
        let o = run(
            dir,
            &[
                "tools",
                "convert",
                "o/same.nt",
                "--out-dir",
                "o",
                "--output-format",
                "nt",
                "--overwrite",
                "--yes",
            ],
        );
        assert_eq!(o.status.code(), Some(1), "{}", err(&o));
        assert!(err(&o).contains("is the input"), "{}", err(&o));
        assert_eq!(std::fs::read_to_string(dir.join("o/same.nt")).unwrap(), nt);
    }
    // a malformed source leaves an existing output untouched, and no temporary file
    std::fs::write(dir.join("kept.nt"), "kept\n").unwrap();
    let o = run(dir, &["tools", "convert", "bad.nt", "-o", "kept.nt"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("kept.nt left unchanged"), "{}", err(&o));
    assert_eq!(
        std::fs::read_to_string(dir.join("kept.nt")).unwrap(),
        "kept\n"
    );
    let leftovers: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".sparkles-out-")
        })
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    // a good source replaces it
    let o = run(dir, &["tools", "convert", "a.ttl", "-o", "kept.nt"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(
        std::fs::read_to_string(dir.join("kept.nt"))
            .unwrap()
            .lines()
            .count(),
        3
    );
}

/// Directories: merged into one output file, or mirrored into an output directory in
/// parallel; files without a known extension by their content, unknown ones skipped.
#[test]
fn convert_directories() {
    let d = setup();
    let dir = d.path();
    let tree = dir.join("tree");
    std::fs::create_dir_all(tree.join("sub/deeper")).unwrap();
    std::fs::write(tree.join("a.ttl"), TTL).unwrap();
    std::fs::write(tree.join("sub/g.trig"), TRIG).unwrap();
    // no extension: N-Triples by its lines
    std::fs::write(
        tree.join("sub/deeper/plain"),
        "<http://e/s> <http://e/p> \"x\" .\n",
    )
    .unwrap();
    std::fs::write(tree.join("people.csv"), "id,name\n7,Ann\n").unwrap();
    std::fs::write(tree.join("README.md"), "Some notes.\n").unwrap();

    // a directory needs --recursive
    let o = run(dir, &["tools", "convert", "tree"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("--recursive"), "{}", err(&o));

    // merged into one file, its syntax and compression from the extension
    let base = ["--base", "http://e/t/"];
    let o = run(
        dir,
        &[
            &["tools", "convert", "-r", "tree", "-o", "all.nq.gz"][..],
            &base,
        ]
        .concat(),
    );
    assert!(o.status.success(), "{}", err(&o));
    let e = err(&o);
    assert!(e.contains("warning: skipping tree/README.md"), "{e}");
    assert!(e.contains("tree/people.csv: 2 triples"), "{e}");
    assert!(e.contains("4 files, 8 statements"), "{e}");
    let o = run(dir, &["tools", "convert", "--count", "all.nq.gz"]);
    assert_eq!(out(&o), "all.nq.gz: 8 quads\n", "{}", err(&o));

    // --include and --exclude
    let o = run(
        dir,
        &[
            "tools",
            "convert",
            "-r",
            "tree",
            "--include",
            "*.ttl",
            "--include",
            "**/plain",
            "--count",
        ],
    );
    assert_eq!(
        out(&o),
        "tree/a.ttl: 3 triples\ntree/sub/deeper/plain: 1 triples\ntotal: 4\n",
        "{}",
        err(&o)
    );
    let o = run(
        dir,
        &[
            &[
                "tools",
                "convert",
                "-r",
                "tree",
                "--exclude",
                "sub/**",
                "--exclude",
                "*.md",
                "--count",
            ][..],
            &base,
        ]
        .concat(),
    );
    assert!(out(&o).ends_with("total: 5\n"), "{}{}", out(&o), err(&o));

    // mirrored into a directory
    let o = run(
        dir,
        &[
            &[
                "tools",
                "convert",
                "-r",
                "tree",
                "--out-dir",
                "out",
                "--format",
                "nt",
                "--merge",
                "-j",
                "2",
            ][..],
            &base,
        ]
        .concat(),
    );
    assert!(o.status.success(), "{}", err(&o));
    for f in [
        "out/a.nt",
        "out/sub/g.nt",
        "out/sub/deeper/plain.nt",
        "out/people.nt",
    ] {
        assert!(dir.join(f).is_file(), "{f}: {}", err(&o));
    }
    let g = std::fs::read_to_string(dir.join("out/sub/g.nt")).unwrap();
    assert_eq!(g.lines().count(), 2, "{g}");
    // existing files need --overwrite
    let only_ttl = [
        "tools",
        "convert",
        "-r",
        "tree",
        "--include",
        "*.ttl",
        "--out-dir",
        "out",
        "--format",
        "nt",
    ];
    let o = run(dir, &only_ttl);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("exists (use --overwrite)"), "{}", err(&o));
    let o = run(dir, &[&only_ttl[..], &["--overwrite", "--yes"]].concat());
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        err(&o).contains("tree/a.ttl -> out/a.nt: 3 triples"),
        "{}",
        err(&o)
    );

    // a file that fails: its position, exit status 1, the others still converted
    std::fs::write(tree.join("broken.nt"), "<http://e/s> <http://e/p> .\n").unwrap();
    let o = run(
        dir,
        &[
            "tools",
            "convert",
            "-r",
            "tree",
            "--include",
            "*.nt",
            "--include",
            "*.ttl",
            "--out-dir",
            "out2",
        ],
    );
    assert_eq!(o.status.code(), Some(1));
    let e = err(&o);
    assert!(e.contains("tree/broken.nt:1:"), "{e}");
    assert!(e.contains("2 files, 3 statements"), "{e}");
    assert!(e.contains("1 failed"), "{e}");
    assert!(dir.join("out2/a.nq").is_file());
    assert!(!dir.join("out2/broken.nq").exists());
}

/// Content sniffing: standard input and files without a known extension.
#[test]
fn convert_sniffs_the_syntax() {
    let d = setup();
    let dir = d.path();
    let cases: &[(&str, &[u8], &str)] = &[
        ("t1", TTL.as_bytes(), "3 triples"),
        ("t2", TRIG.as_bytes(), "2 quads"),
        (
            "t3",
            b"<http://e/s> <http://e/p> <http://e/o> <http://e/g> .\n",
            "1 quads",
        ),
        (
            "t4",
            b"<?xml version=\"1.0\"?>\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
              <rdf:Description rdf:about=\"http://e/s\"><rdf:value>1</rdf:value></rdf:Description></rdf:RDF>",
            "1 triples",
        ),
        ("t5", br#"{"@id": "http://e/s", "http://e/p": "x"}"#, "1 quads"),
        (
            "t6",
            br#"{"http://e/s": {"http://e/p": [{"type": "literal", "value": "x"}]}}"#,
            "1 triples",
        ),
        ("t7", b"id\tname\n7\tAnn\n", "2 triples"),
    ];
    for (name, body, want) in cases {
        std::fs::write(dir.join(name), body).unwrap();
        let o = run(
            dir,
            &["tools", "convert", "--count", "--base", "http://e/t/", name],
        );
        assert_eq!(out(&o), format!("{name}: {want}\n"), "{name}: {}", err(&o));
        let o = run_stdin(
            dir,
            &["tools", "convert", "--count", "--base", "http://e/t/"],
            body,
        );
        assert_eq!(out(&o), format!("stdin: {want}\n"), "{name}: {}", err(&o));
    }
    // N-Triples on standard input reads as N-Quads, as it did before sniffing
    let o = run_stdin(
        dir,
        &["tools", "convert", "--count"],
        b"<http://e/s> <http://e/p> \"x\" .\n",
    );
    assert_eq!(out(&o), "stdin: 1 quads\n", "{}", err(&o));
    // TriX, RDF Thrift and RDF Protobuf written by convert, read back without --input-format
    for fmt in ["trix", "rt", "rpb"] {
        let o = run(dir, &["tools", "convert", "g.trig", "--output-format", fmt]);
        assert!(o.status.success(), "{}", err(&o));
        let o = run_stdin(dir, &["tools", "convert", "--count"], &o.stdout);
        assert_eq!(out(&o), "stdin: 2 quads\n", "{fmt}: {}", err(&o));
    }
    // compressed standard input is decompressed before it is sniffed
    let o = run(
        dir,
        &["tools", "convert", "a.ttl.gz", "--output-format", "ttl"],
    );
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&o.stdout).unwrap();
    let o = run_stdin(dir, &["tools", "convert", "--count"], &gz.finish().unwrap());
    assert_eq!(out(&o), "stdin: 3 triples\n", "{}", err(&o));
    // an extension or --input-format wins over the content
    std::fs::write(dir.join("lies.nt"), TTL).unwrap();
    let o = run(dir, &["tools", "convert", "--count", "lies.nt"]);
    assert_eq!(o.status.code(), Some(1));
    let o = run_stdin(
        dir,
        &["tools", "convert", "--count", "--input-format", "nt"],
        TTL.as_bytes(),
    );
    assert_eq!(o.status.code(), Some(1));
    // ambiguous and unknown content
    std::fs::write(dir.join("empty"), "{}").unwrap();
    let o = run(dir, &["tools", "convert", "empty"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("JSON-LD or RDF/JSON"), "{}", err(&o));
    std::fs::write(dir.join("notes"), "hello world\n").unwrap();
    let o = run(dir, &["tools", "convert", "notes"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("unknown RDF syntax"), "{}", err(&o));
}

/// Jena's syntaxes in `convert` and `load`: TriG to TriX and back, TriX to RDF Thrift
/// and back, standard input, and a load of a compressed TriX file.
#[test]
fn convert_and_load_take_jena_syntaxes() {
    let d = setup();
    let dir = d.path();
    let o = run(
        dir,
        &["tools", "convert", "g.trig", "--output-format", "trix"],
    );
    assert!(o.status.success(), "{}", err(&o));
    let trix = out(&o);
    assert!(
        trix.starts_with("<trix xmlns=\"http://www.w3.org/2004/03/trix/trix-1/\">"),
        "{trix}"
    );
    std::fs::write(dir.join("g.trix"), &trix).unwrap();
    let o = run(dir, &["tools", "compare", "g.trig", "g.trix"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = run(
        dir,
        &["tools", "convert", "g.trix", "--output-format", "rt"],
    );
    assert!(o.status.success(), "{}", err(&o));
    std::fs::write(dir.join("g.rt"), &o.stdout).unwrap();
    let o = run(dir, &["tools", "compare", "g.rt", "g.trig"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = run_stdin(
        dir,
        &["tools", "convert", "--input-format", "trix", "--count"],
        trix.as_bytes(),
    );
    assert_eq!(out(&o), "stdin: 2 quads\n", "{}", err(&o));
    // a broken document is an error with the reader's message
    let o = run_stdin(
        dir,
        &["tools", "convert", "--input-format", "trix"],
        b"<trix><graph>",
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("TriX:"), "{}", err(&o));

    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(trix.as_bytes()).unwrap();
    std::fs::write(dir.join("g.trix.gz"), gz.finish().unwrap()).unwrap();
    let o = run(dir, &["load", "--create", "--store", "db", "g.trix.gz"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(err(&o).contains("loaded 2 quads"), "{}", err(&o));
    // CONSTRUCT results in TriX
    let o = run(
        dir,
        &[
            "query",
            "--store",
            "db",
            "--format",
            "trix",
            "CONSTRUCT WHERE { ?s ?p ?o }",
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        out(&o).contains("<uri>http://example.org/o2</uri>"),
        "{}",
        out(&o)
    );
}

/// A CONSTRUCT with triples and a `GRAPH` block writes both in TriX, RDF Thrift and RDF
/// Protobuf, as over HTTP, and the triples only in RDF/JSON, which holds one graph.
#[test]
fn query_writes_construct_quads_in_jena_syntaxes() {
    use sparkles::jena_formats::{JenaFormat, transcode};
    let d = setup();
    let dir = d.path();
    let o = run(dir, &["load", "--create", "--store", "db", "a.ttl"]);
    assert!(o.status.success(), "{}", err(&o));
    let q = "CONSTRUCT { <urn:s> <urn:p> <urn:o> . GRAPH <urn:g> { <urn:s> <urn:p> <urn:o2> } } WHERE {}";
    let triple = "<urn:s> <urn:p> <urn:o> .";
    let quad = "<urn:s> <urn:p> <urn:o2> <urn:g> .";
    for (name, fmt) in [
        ("trix", JenaFormat::TriX),
        ("rt", JenaFormat::Thrift),
        ("rpb", JenaFormat::Protobuf),
        ("rj", JenaFormat::RdfJson),
    ] {
        let o = run(dir, &["query", "--store", "db", "--format", name, q]);
        assert!(o.status.success(), "{name}: {}", err(&o));
        let mut nq = Vec::new();
        transcode(fmt, &o.stdout[..], true, &mut nq).unwrap();
        let nq = String::from_utf8(nq).unwrap();
        assert!(nq.contains(triple), "{name}: {nq}");
        if fmt.quads() {
            assert!(nq.contains(quad), "{name}: {nq}");
            assert_eq!(nq.lines().count(), 2, "{name}: {nq}");
        } else {
            assert_eq!(nq.lines().count(), 1, "{name}: {nq}");
        }
    }
}

#[test]
fn load_check_uses_the_selected_parser_and_reports_duplicate_input() {
    let d = setup();
    let dir = d.path();
    let late = r#"{"@id":"urn:s","p":"value","@context":{"p":"urn:p"}}"#;
    std::fs::write(dir.join("late.jsonld"), late).unwrap();
    let o = run(
        dir,
        &[
            "load",
            "--create",
            "--store",
            "db",
            "--check",
            "--jsonld-streaming",
            "late.jsonld",
        ],
    );
    assert!(!o.status.success());
    assert!(!dir.join("db").exists(), "precheck must fail before open");
    std::fs::write(
        dir.join("duplicate.nt"),
        "<urn:s> <urn:p> <urn:o> .\n".repeat(2),
    )
    .unwrap();
    for (mode, added) in [("buffered", 1), ("streaming", 0)] {
        let o = run(
            dir,
            &[
                "load",
                "--create",
                "--store",
                "db",
                "--check",
                "--parse-mode",
                mode,
                "duplicate.nt",
            ],
        );
        assert!(o.status.success(), "{}", err(&o));
        assert!(
            err(&o).contains(&format!("loaded {added} quads from 2 input quads")),
            "{}",
            err(&o)
        );
    }
}

#[test]
fn load_checks_mixed_compressed_rdf_and_converted_tables() {
    let d = setup();
    let dir = d.path();
    std::fs::write(dir.join("people.csv"), "id,name\n7,Ann\n").unwrap();
    std::fs::rename(dir.join("a.ttl.gz"), dir.join("compressed.ttl")).unwrap();
    for (db, check) in [("checked", true), ("unchecked", false)] {
        let mut args = vec![
            "load",
            "--create",
            "--store",
            db,
            "--compression",
            "gzip",
            "--base",
            "http://e/",
            "--key",
            "id",
        ];
        if check {
            args.push("--check");
        }
        args.extend(["compressed.ttl", "people.csv"]);
        let o = run(dir, &args);
        assert!(o.status.success(), "{}", err(&o));
        let q = run(
            dir,
            &[
                "query",
                "--store",
                db,
                "ASK { <http://e/7> <http://e/name> \"Ann\" . <http://example.org/alice> ?p ?o }",
            ],
        );
        assert_eq!(out(&q).trim(), "yes", "{}", err(&q));
    }
}

#[cfg(feature = "auth")]
#[test]
fn load_validates_remote_compression_before_dispatch_without_check() {
    let d = setup();
    for (codec, expected) in [("bogus", "unknown compression"), ("none", "is gzip data")] {
        let o = run(
            d.path(),
            &[
                "load",
                "--server",
                "http://127.0.0.1:1",
                "--dataset",
                "ds",
                "--compression",
                codec,
                "a.ttl.gz",
            ],
        );
        assert!(!o.status.success());
        assert!(err(&o).contains(expected), "{}", err(&o));
    }
}

#[cfg(feature = "auth")]
#[test]
fn load_sends_explicit_brotli_without_a_compression_extension() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("people.csv"), "id,name\n7,Ann\n").unwrap();
    let file = std::fs::File::create(dir.join("data.ttl")).unwrap();
    let mut writer = sparkles::codec::Codec::Brotli
        .writer(file, None, 1)
        .unwrap();
    writer.write_all(TTL.as_bytes()).unwrap();
    writer.finish().unwrap();
    let (_child, port) = common::ServerProcess::start(
        common::serve()
            .args(["--mem", "ds"])
            .arg("--data-dir")
            .arg(dir.join("data")),
        &dir.join("server.log"),
    );
    common::wait_ready(port);
    let base = format!("http://127.0.0.1:{port}");
    let o = run(
        dir,
        &[
            "load",
            "--server",
            &base,
            "--dataset",
            "ds",
            "--compression",
            "brotli",
            "--check",
            "--base",
            "http://e/",
            "--key",
            "id",
            "data.ttl",
            "people.csv",
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).is_empty());
    assert_eq!(err(&o).matches("input quads").count(), 1, "{}", err(&o));
    assert!(
        err(&o).contains("people.csv") && err(&o).contains("data.ttl"),
        "{}",
        err(&o)
    );
}

#[test]
fn load_check_reports_first_absolute_position_after_a_compressed_chunk() {
    let d = setup();
    let dir = d.path();
    let o = run(
        dir,
        &["load", "--create", "--store", "db", "--check", "bad.nt"],
    );
    assert!(!o.status.success());
    assert!(err(&o).contains("bad.nt:2:27: "), "{}", err(&o));

    // Force a codec without relying on the extension. Both errors follow
    // the first 2 MiB of decoded bytes, in separate parser chunks.
    let file = std::fs::File::create(dir.join("long.nt")).unwrap();
    let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let lines = 70_000;
    let valid = "<http://e/s> <http://e/p> \"a\" .\n".repeat(lines);
    assert!(valid.len() > 2 << 20);
    for _ in 0..2 {
        gz.write_all(valid.as_bytes()).unwrap();
        gz.write_all(b"<http://e/s> <http://e/p> .\n").unwrap();
    }
    gz.finish().unwrap();
    let o = run(
        dir,
        &[
            "load",
            "--create",
            "--store",
            "db",
            "--check",
            "--compression",
            "gzip",
            "long.nt",
        ],
    );
    assert!(!o.status.success());
    assert!(
        err(&o).contains(&format!("long.nt:{}:27: ", lines + 1)),
        "{}",
        err(&o)
    );
    assert!(!dir.join("db").exists());
}

#[test]
fn load_checks_terms_first() {
    let d = setup();
    let dir = d.path();
    let o = run(
        dir,
        &[
            "load", "--create", "--store", "db", "--check", "--strict", "odd.ttl",
        ],
    );
    assert!(!o.status.success());
    assert!(err(&o).contains("nothing was loaded"), "{}", err(&o));
    assert!(!dir.join("db").exists());
    let o = run(
        dir,
        &[
            "load", "--create", "--store", "db", "--check", "odd.ttl", "a.ttl",
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
    assert!(err(&o).contains("[scheme-case]"), "{}", err(&o));
    assert!(err(&o).contains("loaded 4 quads"), "{}", err(&o));
}

#[test]
fn qparse_and_uparse() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let q =
        "PREFIX ex: <http://example.org/> SELECT ?s (COUNT(*) AS ?n) { ?s ex:p ?o } GROUP BY ?s";
    let o = run(dir, &["tools", "parse-query", q]);
    assert!(o.status.success(), "{}", err(&o));
    // without the formatter the parser's own rendering replaces the original text
    #[cfg(feature = "fmt")]
    assert!(
        out(&o).contains("(COUNT(*) AS ?n)") && out(&o).contains("ex:p"),
        "{}",
        out(&o)
    );
    let o = run(dir, &["tools", "parse-query", "--print", "algebra", q]);
    assert!(out(&o).contains("(group (?s)"), "{}", out(&o));
    assert!(out(&o).contains("((count) ?.0)"), "{}", out(&o));
    let o = run(dir, &["tools", "parse-query", "--print", "op,plan", q]);
    assert!(out(&o).contains("(bgp"), "{}", out(&o));
    assert!(out(&o).contains("GroupBy"), "{}", out(&o));
    let o = run(dir, &["tools", "parse-query", "SELECT * { ?s ?p }"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("1:"), "{}", err(&o));
    let o = run_stdin(
        dir,
        &["tools", "parse-update", "--print", "algebra"],
        b"INSERT DATA { <http://e/a> <http://e/b> 1 }",
    );
    assert!(out(&o).contains("(insertData"), "{}", out(&o));
    let o = run(dir, &["tools", "parse-update", "INSERT { ?s }"]);
    assert_eq!(o.status.code(), Some(1));
    // Jena ARQ's syntax by default, strict SPARQL with --syntax sparql (spec G06)
    let arq = "SELECT * { ?s <http://e/p>{2} ?o LATERAL { ?o <http://e/q> ?x } }";
    let o = run(dir, &["tools", "parse-query", "--print", "algebra", arq]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        out(&o).contains("(pathN 2 ") && out(&o).contains("(lateral"),
        "{}",
        out(&o)
    );
    let o = run(dir, &["tools", "parse-query", "--syntax", "sparql", arq]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("1:"), "{}", err(&o));
    let o = run(
        dir,
        &[
            "tools",
            "parse-query",
            "--syntax",
            "SPARQL_11",
            "SELECT * { ?s ?p ?o }",
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
fn compare_exit_statuses() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(
        dir.join("a.nt"),
        "_:x <http://e/p> _:y .\n_:y <http://e/q> \"1\" .\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("b.ttl"),
        "@prefix e: <http://e/> .\n[] e:p [ e:q \"1\" ] .\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("c.nt"),
        "_:x <http://e/p> _:y .\n_:y <http://e/q> \"2\" .\n",
    )
    .unwrap();
    let o = run(dir, &["tools", "compare", "a.nt", "b.ttl"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("isomorphic"));
    let o = run(dir, &["tools", "compare", "a.nt", "c.nt"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        out(&o).contains("< _:c14n0 <http://e/q> \"1\" ."),
        "{}",
        out(&o)
    );
    assert!(
        out(&o).contains("> _:c14n2 <http://e/q> \"2\" ."),
        "{}",
        out(&o)
    );
    let o = run(dir, &["tools", "compare", "-q", "a.nt", "c.nt"]);
    assert_eq!((o.status.code(), out(&o).as_str()), (Some(1), ""));
    let o = run(dir, &["tools", "compare", "a.nt", "missing.nt"]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn iri_and_langtag() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let o = run(dir, &["tools", "iri", "<http://Example.org:80/a/../b>"]);
    assert!(o.status.success());
    assert!(
        out(&o).contains("normalized:   <http://example.org/b>"),
        "{}",
        out(&o)
    );
    assert!(out(&o).contains("[default-port]"), "{}", out(&o));
    let o = run(dir, &["tools", "iri", "--strict", "http://Example.org/"]);
    assert_eq!(o.status.code(), Some(1));
    let o = run(dir, &["tools", "iri", "http://example.org/a b"]);
    assert_eq!(o.status.code(), Some(1));
    let o = run(
        dir,
        &[
            "tools",
            "iri",
            "--format",
            "json",
            "../x",
            "--base",
            "http://example.org/a/b",
        ],
    );
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j[0]["resolved"], "http://example.org/x");
    let o = run(dir, &["tools", "langtag", "zh-yue-hk", "en--ltr"]);
    assert!(o.status.success(), "{}", out(&o));
    assert!(out(&o).contains("canonical:    zh-yue-HK"), "{}", out(&o));
    assert!(out(&o).contains("[extlang]"), "{}", out(&o));
    let o = run(dir, &["tools", "langtag", "en-"]);
    assert_eq!(o.status.code(), Some(1));
}

#[test]
fn rset_converts() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(
        dir.join("r.srj"),
        r#"{"head":{"vars":["s"]},"results":{"bindings":[{"s":{"type":"uri","value":"http://e/a"}}]}}"#,
    )
    .unwrap();
    let o = run(dir, &["tools", "result-set", "r.srj"]);
    assert!(out(&o).contains("| <http://e/a> |"), "{}", out(&o));
    let o = run(dir, &["tools", "result-set", "r.srj", "--format", "tsv"]);
    assert_eq!(out(&o), "?s\n<http://e/a>\n");
}

#[cfg(feature = "auth")]
#[test]
fn rsparql_and_rupdate_against_an_endpoint() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let (mut child, port) = common::ServerProcess::start(
        common::serve()
            .args(["--mem", "ds"])
            .arg("--data-dir")
            .arg(dir.join("data")),
        &dir.join("server.log"),
    );
    let base = format!("http://127.0.0.1:{port}");
    common::wait_ready(port);
    let up = format!("{base}/ds/update");
    let q = format!("{base}/ds/sparql");
    let o = run(
        dir,
        &[
            "update",
            "--endpoint",
            &up,
            "INSERT DATA { <http://e/a> <http://e/p> \"x\"@en }",
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
    let o = run(
        dir,
        &["query", "--endpoint", &q, "SELECT ?s ?o { ?s ?p ?o }"],
    );
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        out(&o).contains("| <http://e/a> | \"x\"@en |"),
        "{}",
        out(&o)
    );
    let o = run(
        dir,
        &[
            "query",
            "--endpoint",
            &q,
            "--format",
            "csv",
            "--post",
            "SELECT ?s { ?s ?p ?o }",
        ],
    );
    assert_eq!(out(&o), "s\r\nhttp://e/a\r\n");
    let o = run(
        dir,
        &["query", "--endpoint", &q, "CONSTRUCT WHERE { ?s ?p ?o }"],
    );
    assert!(out(&o).contains("<http://e/a>"), "{}", out(&o));
    let o = run(dir, &["query", "--endpoint", &q, "ASK { ?s ?p 1 }"]);
    assert_eq!(out(&o), "no\n");
    let o = run(dir, &["query", "--endpoint", &q, "SELECT * { ?s ?p }"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("400"), "{}", err(&o));
    // credentials are never sent over plain http to another host
    let o = run(
        dir,
        &[
            "query",
            "--endpoint",
            "http://example.org/sparql",
            "--user",
            "a:b",
            "ASK {}",
        ],
    );
    assert!(err(&o).contains("plain http"), "{}", err(&o));
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn format6_check_partial_generation_and_reused_member() {
    use sparkles::store::{CompactOptions, PartialMode, Store};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("db");
    let store = Store::open(&root, Default::default()).unwrap();
    let build = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    for (expected, update) in [
        ("full", "INSERT DATA { <urn:a> <urn:p> <urn:z> }"),
        ("partial", "INSERT DATA { <urn:m> <urn:p> <urn:z> }"),
        ("partial", "INSERT DATA { <urn:a> <urn:p> 123 }"),
    ] {
        sparkles::sparql::update::update(&store, update, &Default::default()).unwrap();
        let report = store.compact_with(&build).unwrap();
        assert_eq!(report.mode, expected);
    }
    let snap = store.snapshot();
    let dir = snap.generation.dir.clone().unwrap();
    let manifest = snap.generation.meta.directory.as_ref().unwrap();
    let partition = &manifest.partitions[0];
    assert_ne!(partition.owner.build, manifest.build);
    let labels = dir.join(partition.owner.stem("v")).with_extension("ids");
    drop(snap);
    drop(store);
    let check = || {
        run(
            temp.path(),
            &["dataset", "verify", "--store", "db", "--format", "json"],
        )
    };
    let ok = check();
    assert!(ok.status.success(), "{} {}", out(&ok), err(&ok));
    std::fs::remove_file(labels).unwrap();
    assert_eq!(check().status.code(), Some(1));
}
