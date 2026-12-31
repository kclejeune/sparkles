use super::*;

#[test]
fn syntax_names() {
    for (n, f) in [
        ("TTL", RdfFormat::Turtle),
        ("N-Triples", RdfFormat::NTriples),
        ("nq", RdfFormat::NQuads),
        ("RDF/XML", RdfFormat::RdfXml),
        ("text/turtle", RdfFormat::Turtle),
        ("application/n-quads", RdfFormat::NQuads),
        ("TriG", RdfFormat::TriG),
    ] {
        assert_eq!(rdf_syntax(n), Some(f), "{n}");
    }
    assert!(matches!(
        rdf_syntax("JSON-LD"),
        Some(RdfFormat::JsonLd { .. })
    ));
    assert_eq!(rdf_syntax("csv"), None);
    assert_eq!(named_kind("csv"), Some(Kind::Table(TabularKind::Csv)));
}

#[test]
fn jena_syntax_names() {
    for (n, j) in [
        ("TriX", JenaFormat::TriX),
        ("application/trix", JenaFormat::TriX),
        ("application/trix+xml", JenaFormat::TriX),
        ("rt", JenaFormat::Thrift),
        ("rdf-protobuf", JenaFormat::Protobuf),
        ("RDF/JSON", JenaFormat::RdfJson),
    ] {
        assert_eq!(Syntax::named(n), Some(Syntax::Jena(j)), "{n}");
    }
    assert_eq!(
        Syntax::named("json"),
        Some(Syntax::Rdf(rdf_syntax("json").unwrap()))
    );
    for (p, j) in [
        ("a.trix", JenaFormat::TriX),
        ("a.TRIX.gz", JenaFormat::TriX),
        ("a.rj", JenaFormat::RdfJson),
    ] {
        assert_eq!(
            Syntax::of_path(std::path::Path::new(p)),
            Some(Syntax::Jena(j)),
            "{p}"
        );
    }
}

#[test]
fn globs() {
    assert!(glob("*.ttl", "a.ttl"));
    assert!(!glob("*.ttl", "a.ttl.gz"));
    assert!(glob("*.ttl*", "a.ttl.gz"));
    assert!(glob("a?c", "abc"));
    assert!(!glob("*/x.nt", "a/b/x.nt"));
    assert!(glob("**/x.nt", "a/b/x.nt"));
    assert!(glob("**/x.nt", "x.nt"));
    assert!(glob("a/**", "a/b/c"));
    assert!(!glob("a/*", "a/b/c"));
}

#[test]
fn output_paths() {
    let input = |name: &str, rel: &str| {
        let mut i = Input::new(
            name.into(),
            Some(PathBuf::from(name)),
            Kind::Rdf(Syntax::Rdf(RdfFormat::Turtle)),
            None,
        );
        i.rel = Some(PathBuf::from(rel));
        i
    };
    let nt = Syntax::Rdf(RdfFormat::NTriples);
    assert_eq!(
        out_path(
            Path::new("o"),
            &input("in/a/b.ttl.gz", "a/b.ttl.gz"),
            nt,
            Codec::None
        ),
        PathBuf::from("o/a/b.nt")
    );
    assert_eq!(
        out_path(
            Path::new("o"),
            &input("in/x.v1.rdf", "x.v1.rdf"),
            nt,
            Codec::Gzip
        ),
        PathBuf::from("o/x.v1.nt.gz")
    );
    // a file whose syntax came from its content keeps its whole name
    assert_eq!(
        out_path(
            Path::new("o"),
            &input("in/data.v2", "data.v2"),
            nt,
            Codec::None
        ),
        PathBuf::from("o/data.v2.nt")
    );
}
