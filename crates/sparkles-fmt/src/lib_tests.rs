use super::*;

#[test]
fn languages_by_name_and_media_type() {
    for l in Language::ALL {
        assert_eq!(Language::from_name(l.name()), Some(l));
    }
    assert_eq!(Language::from_name("SPARQL"), Some(Language::Sparql));
    assert_eq!(Language::from_name("rdfxml"), None);
    assert_eq!(
        Language::from_media_type("application/sparql-update; charset=utf-8"),
        Some(Language::Sparql)
    );
    assert_eq!(
        Language::from_media_type("Text/Turtle"),
        Some(Language::Turtle)
    );
    assert_eq!(Language::from_media_type("text/plain"), None);
    assert_eq!(Language::from_name("SHACLC"), Some(Language::Shaclc));
    assert_eq!(
        Language::from_media_type("text/shaclc; charset=utf-8"),
        Some(Language::Shaclc)
    );
    assert!(Language::Shaclc.is_implemented() && !Language::Shaclc.is_line_format());
    assert_eq!(Language::Shaclc.display_name(), "SHACLC");
    assert!(Language::Sparql.is_implemented());
    assert!(Language::Turtle.is_implemented() && Language::TriG.is_implemented());
}

#[test]
fn detects_by_extension() {
    let d = |p: &str| detect(Some(Path::new(p)), "");
    assert_eq!(d("q.rq"), Detection::Lang(Language::Sparql));
    assert_eq!(d("Q.RU"), Detection::Lang(Language::Sparql));
    assert_eq!(d("a/b.sparql"), Detection::Lang(Language::Sparql));
    assert_eq!(d("x.ttl"), Detection::Lang(Language::Turtle));
    assert_eq!(d("x.turtle"), Detection::Lang(Language::Turtle));
    assert_eq!(d("x.trig"), Detection::Lang(Language::TriG));
    assert_eq!(d("x.nt"), Detection::Lang(Language::NTriples));
    assert_eq!(d("x.nq"), Detection::Lang(Language::NQuads));
    assert_eq!(d("x.jsonld"), Detection::Lang(Language::JsonLd));
    assert_eq!(d("x.shaclc"), Detection::Lang(Language::Shaclc));
    assert_eq!(d("X.SHC"), Detection::Lang(Language::Shaclc));
    assert_eq!(d("x.owl"), Detection::RdfXml);
    assert_eq!(d("x.n3"), Detection::SkipInWalk);
    assert_eq!(d("x.ttl.gz"), Detection::Compressed);
    assert_eq!(d("x.txt"), Detection::Unknown);
    assert_eq!(detect_path(Path::new("x.txt")), None);
    assert_eq!(detect_path(Path::new("Makefile")), None);
}

#[test]
fn sniffs_content() {
    let s = |t: &str| detect(None, t);
    assert_eq!(s(""), Detection::Unknown);
    assert_eq!(s("# only a comment\n"), Detection::Unknown);
    assert_eq!(
        s("PREFIX ex: <http://example.org/>\nselect * { ?s ?p ?o }"),
        Detection::Lang(Language::Sparql)
    );
    assert_eq!(
        s("# c\nBASE <http://x/> VERSION \"1.2\" INSERT DATA {}"),
        Detection::Lang(Language::Sparql)
    );
    assert_eq!(s("CLEAR ALL"), Detection::Lang(Language::Sparql));
    assert_eq!(s("{ \"@id\": \"x\" }"), Detection::Lang(Language::JsonLd));
    assert_eq!(s("<?xml version=\"1.0\"?>"), Detection::RdfXml);
    assert_eq!(
        s("<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">"),
        Detection::RdfXml
    );
    assert_eq!(
        s("@prefix ex: <http://example.org/> .\nex:a ex:b ex:c ."),
        Detection::Lang(Language::Turtle)
    );
    assert_eq!(
        s("<http://a> <http://b> <http://c> ."),
        Detection::Lang(Language::Turtle)
    );
    assert_eq!(
        s("<http://a> <http://b> \"x\"@en <http://g> ."),
        Detection::Lang(Language::NQuads)
    );
    assert_eq!(
        s("_:a <http://b> \"1\"^^<http://int> _:g ."),
        Detection::Lang(Language::NQuads)
    );
    assert_eq!(
        s("PREFIX ex: <http://example.org/>\nGRAPH ex:g { ex:a ex:b ex:c }"),
        Detection::Lang(Language::TriG)
    );
    assert_eq!(
        s("ex:g { ex:a ex:b ex:c }"),
        Detection::Lang(Language::TriG)
    );
    // SHACLC starts with `shape` or `shapeClass` after its directives
    assert_eq!(
        s("# c\nBASE <http://e/>\nIMPORTS <http://e/o>\nPREFIX ex: <http://e/>\nshape ex:S {}"),
        Detection::Lang(Language::Shaclc)
    );
    assert_eq!(
        s("shapeClass <http://e/S> { }"),
        Detection::Lang(Language::Shaclc)
    );
    // a prefixed name that starts with `shape` is Turtle
    assert_eq!(
        s("@prefix shape: <http://e/> .\nshape:a shape:b shape:c ."),
        Detection::Lang(Language::Turtle)
    );
}

#[test]
fn error_codes() {
    let syntax = FormatError::Syntax {
        message: "expected one of …".into(),
        line: 1,
        column: 9,
        offset: 8,
    };
    assert_eq!(syntax.code(), "syntax");
    assert_eq!(syntax.to_string(), "syntax error at 1:9: expected one of …");
    let e = |check| FormatError::Unsafe { check };
    assert_eq!(e(Check::Algebra).code(), "unsafe-format");
    assert_eq!(e(Check::Comments).code(), "unsafe-format");
    assert_eq!(e(Check::Idempotence).code(), "unstable-format");
    assert_eq!(
        e(Check::Algebra).to_string(),
        "formatter refused its own output (algebra differs); input left unchanged; please report"
    );
    let t = FormatError::unsupported_language(Language::Turtle);
    assert_eq!(t.code(), "unsupported-language");
    assert_eq!(t.to_string(), "turtle formatting is not available yet");
    assert_eq!(FormatError::Timeout.code(), "timeout");
    assert_eq!(FormatError::TooLarge.code(), "too-large");
}

#[test]
fn positions() {
    let s = "ab\nçd\n\nx";
    assert_eq!(line_col(s, 0), (1, 1));
    assert_eq!(line_col(s, 3), (2, 1));
    assert_eq!(line_col(s, 5), (2, 2));
    assert_eq!(line_col(s, s.len()), (4, 2));
    for off in [0, 1, 3, 5, 6, 7, 8] {
        let (l, c) = line_col(s, off);
        assert_eq!(offset_of(s, l, c), off, "{off}");
    }
    assert_eq!(offset_of(s, 9, 1), s.len());
    assert_eq!(offset_of(s, 1, 99), 2);
    let b = "\u{feff}ab\nc";
    assert_eq!(line_col(b, 3), (1, 1));
    assert_eq!(line_col(b, 6), (2, 1));
    assert_eq!(offset_of(b, 1, 1), 3);
    assert_eq!(offset_of(b, 2, 2), b.len());
}

#[test]
fn identity_pipeline() {
    // already formatted
    let q = "PREFIX ex: <http://e/>\n\n# c\nSELECT *\nWHERE {\n  ?s ex:p [ ex:q 1 ] ;\n    dc:x ?o .\n}\n";
    let opts = Options {
        cursor: Some(5),
        ..Options::default()
    };
    let f = format(q, Language::Sparql, &opts).unwrap();
    assert_eq!(f.text, q);
    assert!(!f.changed);
    assert_eq!(f.cursor, Some(5));
    assert_eq!(f.language, Language::Sparql);
    assert_eq!(f.warnings.len(), 1);
    assert_eq!(f.warnings[0].code, "undeclared-prefix");
    assert_eq!((f.warnings[0].line, f.warnings[0].column), (7, 5));

    let u = "CLEAR ALL;\n\nDROP SILENT GRAPH <g>\n";
    assert_eq!(
        format(u, Language::Sparql, &Options::default())
            .unwrap()
            .text,
        u
    );

    let e = format("select * {", Language::Sparql, &Options::default()).unwrap_err();
    assert!(
        matches!(
            e,
            FormatError::Syntax {
                line: 1,
                column: 11,
                offset: 10,
                ..
            }
        ),
        "{e:?}"
    );
}

#[test]
fn ignore_file_and_option_warnings() {
    let t = "# sparkles-fmt: ignore-file\nnot SPARQL at all {";
    let f = format(t, Language::Sparql, &Options::default()).unwrap();
    assert_eq!(f.text, t);
    assert!(!f.changed && f.warnings.is_empty());

    let opts = Options {
        prune_prefixes: true,
        align_values: true,
        ..Options::default()
    };
    // both act on SPARQL now
    let f = format("ASK {}", Language::Sparql, &opts).unwrap();
    assert!(f.warnings.is_empty(), "{:?}", f.warnings);
    // a key that does not act yet warns where it would
    let codes: Vec<_> = option_warnings(
        &Options {
            sort: true,
            ..Options::default()
        },
        Language::Turtle,
    )
    .iter()
    .map(|w| w.code)
    .collect();
    let expected: &[&str] = match turtle::sort::IMPLEMENTED {
        true => &[],
        false => &["option-not-implemented"],
    };
    assert_eq!(codes, expected);
}

#[test]
fn utf16_offsets() {
    let t = "a😀b\u{e9}";
    assert_eq!(utf16_to_byte(t, 0), Some(0));
    assert_eq!(utf16_to_byte(t, 1), Some(1));
    // inside the surrogate pair: the next character
    assert_eq!(utf16_to_byte(t, 2), Some(5));
    assert_eq!(utf16_to_byte(t, 3), Some(5));
    assert_eq!(utf16_to_byte(t, 4), Some(6));
    assert_eq!(utf16_to_byte(t, 5), Some(t.len()));
    assert_eq!(utf16_to_byte(t, 6), None);
    for (bytes, units) in [(0, 0), (1, 1), (5, 3), (6, 4), (t.len(), 5)] {
        assert_eq!(byte_to_utf16(t, bytes), units);
    }
    assert_eq!(utf16_to_byte("", 0), Some(0));
}

#[test]
fn a_bom_is_dropped() {
    let f = format("\u{feff}ASK {}\n", Language::Sparql, &Options::default()).unwrap();
    assert_eq!(f.text, "ASK {}\n");
    assert!(f.changed);
}

#[test]
fn languages_not_implemented_are_refused() {
    for lang in Language::ALL {
        if lang.is_implemented() {
            continue;
        }
        let e = format("<a> <b> <c> .", lang, &Options::default()).unwrap_err();
        assert_eq!(e, FormatError::unsupported_language(lang), "{lang:?}");
        let e = format_lines(
            "<a> <b> <c> .\n".as_bytes(),
            std::io::sink(),
            lang,
            &Options::default(),
            &LinesConfig::default(),
        )
        .unwrap_err();
        assert_eq!(e, FormatError::unsupported_language(lang), "{lang:?}");
    }
    // only the line formats stream
    let e = format_lines(
        "ASK {}".as_bytes(),
        std::io::sink(),
        Language::Sparql,
        &Options::default(),
        &LinesConfig::default(),
    )
    .unwrap_err();
    assert_eq!(e, FormatError::unsupported_language(Language::Sparql));
}

#[test]
fn unimplemented_keys_warn_only_where_they_act() {
    let keys = |opts: &Options, lang| option_warnings(opts, lang).len();
    let sort = Options {
        sort: true,
        canonicalize: true,
        ..Options::default()
    };
    // inert for SPARQL
    assert_eq!(keys(&sort, Language::Sparql), 0);
    let layout = Options {
        turtle_layout: TurtleLayout::Conventional,
        ..Options::default()
    };
    assert_eq!(keys(&layout, Language::Sparql), 0);
    assert_eq!(keys(&layout, Language::JsonLd), 0);
    if !turtle::print::CONVENTIONAL_IMPLEMENTED {
        assert_eq!(keys(&layout, Language::TriG), 1);
    }
}
