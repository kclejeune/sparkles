use super::*;
use clap::Parser;

#[derive(Parser, Debug)]
struct Cli {
    #[command(subcommand)]
    cmd: ShexCmd,
}

fn parse(args: &[&str]) -> Result<ShexCmd, clap::Error> {
    Cli::try_parse_from(std::iter::once("shex").chain(args.iter().copied())).map(|c| c.cmd)
}

#[cfg(feature = "shex")]
#[test]
fn import_flags_give_the_limits() {
    let ShexCmd::Validate(v) = parse(&["v", "-s", "s.shex", "--loc", "db", "-n", "<x>"]).unwrap()
    else {
        panic!("not validate");
    };
    let defaults = sparkles_shex::resolve::ImportLimits::default();
    assert_eq!(v.imports.limits().unwrap(), defaults);
    let ShexCmd::Validate(v) = parse(&[
        "v",
        "-s",
        "s.shex",
        "--loc",
        "db",
        "-n",
        "<x>",
        "--shex-max-imports",
        "3",
        "--shex-max-import-mb",
        "2",
        "--shex-import-timeout",
        "1.5",
    ])
    .unwrap() else {
        panic!("not validate");
    };
    let l = v.imports.limits().unwrap();
    assert_eq!(l.max_schemas, 3);
    assert_eq!(l.max_bytes, 2 << 20);
    assert_eq!(l.timeout, std::time::Duration::from_millis(1500));
    let mut bad = v.imports.clone();
    bad.shex_import_timeout = 0.0;
    assert!(bad.limits().is_err());
}

#[test]
fn jena_names_are_aliases() {
    let ShexCmd::Validate(v) = parse(&[
        "v",
        "--shapes",
        "s.shex",
        "--datafile",
        "a.ttl",
        "b.ttl",
        "--target",
        "ex:a",
    ])
    .unwrap() else {
        panic!("not validate");
    };
    assert_eq!(v.schema, PathBuf::from("s.shex"));
    assert_eq!(v.data.len(), 2);
    assert_eq!(v.node.as_deref(), Some("ex:a"));
    assert_eq!(v.format, "text");
    let ShexCmd::Validate(v) = parse(&[
        "val",
        "-s",
        "s.shex",
        "--loc",
        "db",
        "--shapesMap",
        "m.json",
    ])
    .unwrap() else {
        panic!("not validate");
    };
    assert_eq!(v.map, Some(PathBuf::from("m.json")));
    let ShexCmd::Validate(v) = parse(&[
        "validate",
        "-s",
        "s.shex",
        "-d",
        "a.ttl",
        "-n",
        "<x>",
        "--shape",
        "ex:S",
        "--format",
        "smap",
        "--only-nonconformant",
        "--semact-trace",
    ])
    .unwrap() else {
        panic!("not validate");
    };
    assert_eq!(v.shape.as_deref(), Some("ex:S"));
    assert!(v.only_nonconformant && v.semact_trace);
    for alias in ["parse", "p", "print"] {
        let ShexCmd::Parse(p) = parse(&[alias, "a.shex", "-", "--out", "shexj"]).unwrap() else {
            panic!("not parse");
        };
        assert_eq!(p.files.len(), 2);
        assert_eq!(p.out, "shexj");
    }
    let ShexCmd::Parse(p) = parse(&["parse", "-", "--in", "shexr", "--out", "shexr"]).unwrap()
    else {
        panic!("not parse");
    };
    assert_eq!(
        (p.input.as_deref(), p.out.as_str()),
        (Some("shexr"), "shexr")
    );
}

#[test]
fn usage_errors() {
    // a data source and a selection are required, and exclusive
    assert!(parse(&["validate", "-s", "s.shex", "-n", "ex:a"]).is_err());
    assert!(parse(&["validate", "-s", "s.shex", "-d", "a.ttl"]).is_err());
    assert!(
        parse(&[
            "validate", "-s", "s.shex", "-d", "a", "--loc", "db", "-n", "x"
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "validate",
            "-s",
            "s.shex",
            "-d",
            "a",
            "-n",
            "x",
            "--shape-map",
            "m"
        ])
        .is_err()
    );
    assert!(parse(&["validate", "-s", "s", "-d", "a", "-m", "m", "--shape", "S"]).is_err());
    assert!(
        parse(&[
            "validate", "-s", "s", "-d", "a", "-n", "x", "--format", "ttl"
        ])
        .is_err()
    );
    assert!(parse(&["parse"]).is_err());
    assert!(parse(&["parse", "a.shex", "--out", "json"]).is_err());
    assert!(parse(&["parse", "a.shex", "--in", "turtle"]).is_err());
    assert!(
        parse(&[
            "validate",
            "-s",
            "s",
            "-d",
            "a",
            "-n",
            "x",
            "--schema-format",
            "ttl"
        ])
        .is_err()
    );
}

#[cfg(feature = "shex")]
#[test]
fn shex_text_report_renders_plain_and_styled_banners() {
    use crate::cli::style::{Style, strip_ansi};
    use sparkles::store::Store;

    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[sparkles::io::Source::from_bytes(
            r#"
                @prefix ex: <http://ex.org/> .
                ex:alice ex:name "Alice" .
                ex:bob a ex:Person .
                "#
            .as_bytes()
            .to_vec(),
            sparkles::io::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let schema_src = "PREFIX ex: <http://ex.org/>\nPREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\nstart = @ex:Person\nex:Person { ex:name xsd:string }";
    let parsed = sparkles_shex::parse_schema(schema_src, None, None).unwrap();
    let compiled =
        sparkles_shex::compile(&parsed, &sparkles_shex::FileResolver::default()).unwrap();
    let snap = store.snapshot();

    let ok_map =
        sparkles_shex::ShapeMap::parse("ex:alice@START", compiled.prefixes(), None).unwrap();
    let ok_res = sparkles_shex::validate(&snap, &compiled, &ok_map, &Default::default()).unwrap();
    let mut buf = Vec::new();
    enabled::write_text_report(
        &mut buf,
        &ok_res,
        compiled.prefixes(),
        false,
        Style::plain(),
    )
    .unwrap();
    assert_eq!(String::from_utf8(buf).unwrap(), "OK\n");

    let mut buf = Vec::new();
    enabled::write_text_report(
        &mut buf,
        &ok_res,
        compiled.prefixes(),
        false,
        Style::styled(),
    )
    .unwrap();
    let styled_ok = String::from_utf8(buf).unwrap();
    assert!(styled_ok.contains("\x1b[1;32m✓ Conforms\x1b[0m"));

    let bad_map =
        sparkles_shex::ShapeMap::parse("ex:bob@START", compiled.prefixes(), None).unwrap();
    let bad_res = sparkles_shex::validate(&snap, &compiled, &bad_map, &Default::default()).unwrap();
    let mut buf = Vec::new();
    enabled::write_text_report(
        &mut buf,
        &bad_res,
        compiled.prefixes(),
        false,
        Style::plain(),
    )
    .unwrap();
    let plain_bad = String::from_utf8(buf).unwrap();
    assert!(!plain_bad.contains('\x1b'));
    assert!(plain_bad.starts_with("nonconformant[ShEx]\n  --> ex:bob\n"));

    let mut buf = Vec::new();
    enabled::write_text_report(
        &mut buf,
        &bad_res,
        compiled.prefixes(),
        false,
        Style::styled(),
    )
    .unwrap();
    let styled_bad = String::from_utf8(buf).unwrap();
    assert!(styled_bad.contains("\x1b[1;31m✗ 1 violation\x1b[0m"));
    assert!(styled_bad.contains("\x1b[1;31mnonconformant[ShEx]\x1b[0m"));
    assert!(strip_ansi(&styled_bad).contains("ex:bob"));
    assert!(
        plain_bad.contains("trace  ex:bob ──ex:name──▶"),
        "{plain_bad}"
    );
    assert!(
        strip_ansi(&styled_bad).contains("└─ trace  ex:bob ──ex:name──▶"),
        "{styled_bad}"
    );
}

#[cfg(feature = "shex")]
#[test]
fn shex_text_report_sanitizes_untrusted_control_sequences() {
    use crate::cli::style::{Style, strip_ansi};
    use sparkles::store::Store;

    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[sparkles::io::Source::from_bytes(
            "@prefix ex: <http://ex.org/> .\nex:bob ex:name \"bad\\u001B[31m\\u0007\\u009B1m\" .\n"
                .as_bytes()
                .to_vec(),
            sparkles::io::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let schema_src = "PREFIX ex: <http://ex.org/>\nPREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\nstart = @ex:Person\nex:Person { ex:name xsd:integer }";
    let parsed = sparkles_shex::parse_schema(schema_src, None, None).unwrap();
    let compiled =
        sparkles_shex::compile(&parsed, &sparkles_shex::FileResolver::default()).unwrap();
    let snap = store.snapshot();
    let bad_map =
        sparkles_shex::ShapeMap::parse("ex:bob@START", compiled.prefixes(), None).unwrap();
    let mut bad_res =
        sparkles_shex::validate(&snap, &compiled, &bad_map, &Default::default()).unwrap();
    if let Some(first) = bad_res.results.first_mut() {
        first.reason = Some("reason \x1b[31m\x1b]0;pwn\x07\r\u{9b}1m".into());
    }

    let mut plain_buf = Vec::new();
    enabled::write_text_report(
        &mut plain_buf,
        &bad_res,
        compiled.prefixes(),
        false,
        Style::plain(),
    )
    .unwrap();
    let plain = String::from_utf8(plain_buf).unwrap();
    assert!(!plain.contains('\x1b'));
    assert!(!plain.contains('\x07'));
    assert!(!plain.contains('\r'));
    assert!(!plain.contains('\u{9b}'));

    let mut styled_buf = Vec::new();
    enabled::write_text_report(
        &mut styled_buf,
        &bad_res,
        compiled.prefixes(),
        false,
        Style::styled(),
    )
    .unwrap();
    let styled = String::from_utf8(styled_buf).unwrap();
    assert!(!styled.contains('\x07'));
    assert!(!styled.contains('\r'));
    assert!(!styled.contains('\u{9b}'));
    assert!(!strip_ansi(&styled).contains('\x1b'));
}

#[cfg(feature = "shex")]
#[test]
fn shex_cardinality_trace_marks_excessive_values_as_too_many_not_missing() {
    use crate::cli::style::Style;
    use sparkles::store::Store;

    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[sparkles::io::Source::from_bytes(
            b"@prefix ex: <http://ex.org/> .\n\
                  ex:tooMany ex:tag \"a\", \"b\", \"c\" .\n\
                  ex:missing a ex:Thing .\n"
                .to_vec(),
            sparkles::io::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let schema_src = "\
            PREFIX ex: <http://ex.org/>\n\
            PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\n\
            ex:MaxOne { ex:tag xsd:string ? }\n\
            ex:NeedOne { ex:tag xsd:string }\n";
    let parsed = sparkles_shex::parse_schema(schema_src, None, None).unwrap();
    let compiled =
        sparkles_shex::compile(&parsed, &sparkles_shex::FileResolver::default()).unwrap();
    let snap = store.snapshot();

    let max_map =
        sparkles_shex::ShapeMap::parse("ex:tooMany@ex:MaxOne", compiled.prefixes(), None).unwrap();
    let max_res = sparkles_shex::validate(&snap, &compiled, &max_map, &Default::default()).unwrap();
    let mut max_buf = Vec::new();
    enabled::write_text_report(
        &mut max_buf,
        &max_res,
        compiled.prefixes(),
        false,
        Style::plain(),
    )
    .unwrap();
    let max_text = String::from_utf8(max_buf).unwrap();
    assert!(
        max_text.contains("(too many: 3 found)"),
        "expected too-many label, got:\n{max_text}"
    );
    assert!(
        !max_text.contains("(missing)"),
        "must not label max cardinality violation as missing:\n{max_text}"
    );

    let min_map =
        sparkles_shex::ShapeMap::parse("ex:missing@ex:NeedOne", compiled.prefixes(), None).unwrap();
    let min_res = sparkles_shex::validate(&snap, &compiled, &min_map, &Default::default()).unwrap();
    let mut min_buf = Vec::new();
    enabled::write_text_report(
        &mut min_buf,
        &min_res,
        compiled.prefixes(),
        false,
        Style::plain(),
    )
    .unwrap();
    let min_text = String::from_utf8(min_buf).unwrap();
    assert!(
        min_text.contains("(missing)"),
        "expected missing label for 0 found / min 1, got:\n{min_text}"
    );
}
