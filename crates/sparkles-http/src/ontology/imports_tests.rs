use super::*;

#[test]
fn catalogs() {
    let c = parse_catalog(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="no"?>
<catalog prefer="public" xmlns="urn:oasis:names:tc:entity:xmlns:xml:catalog">
  <uri id="User Entered Import Resolution" name="http://ex.org/a" uri="a.owl"/>
  <group id="Folder Repository, directory=, recursive=true" prefer="public" xml:base="">
    <uri name="http://ex.org/b" uri="./sub/b.ttl"/>
  </group>
  <group prefer="public">
    <uri name="http://ex.org/c" uri="http://mirror.org/c"/>
    <rewriteURI uriStartString="http://ex.org/r/" rewritePrefix="r/"/>
  </group>
  <nextCatalog catalog="other.xml"/>
  <uri name="http://ex.org/d"/>
</catalog>"#,
    )
    .unwrap();
    assert_eq!(
        c.entries,
        [
            CatalogEntry {
                name: "http://ex.org/a".into(),
                uri: "a.owl".into()
            },
            CatalogEntry {
                name: "http://ex.org/c".into(),
                uri: "http://mirror.org/c".into()
            },
        ]
    );
    let reasons: Vec<&str> = c.skipped.iter().map(|(e, _)| e.as_str()).collect();
    assert_eq!(
        reasons,
        [
            "uri http://ex.org/b",
            "rewriteURI http://ex.org/r/",
            "nextCatalog other.xml",
            "uri http://ex.org/d"
        ]
    );
}

#[test]
fn references_in_catalog_attributes_are_read() {
    let c = parse_catalog(
        br#"<catalog><uri name="http://ex.org/a?b=1&amp;c=2" uri="a&#x20;b.owl"/>&amp;</catalog>"#,
    )
    .unwrap();
    assert_eq!(
        c.entries,
        [CatalogEntry {
            name: "http://ex.org/a?b=1&c=2".into(),
            uri: "a b.owl".into()
        }]
    );
}

#[test]
fn unsafe_catalogs_are_refused() {
    let entity = br#"<?xml version="1.0"?>
<!DOCTYPE catalog [ <!ENTITY x SYSTEM "file:///etc/passwd"> ]>
<catalog xmlns="urn:oasis:names:tc:entity:xmlns:xml:catalog"><uri name="&x;" uri="a"/></catalog>"#;
    assert!(parse_catalog(entity).unwrap_err().contains("document type"));
    let undeclared = br#"<catalog><uri name="&x;" uri="a"/></catalog>"#;
    assert!(parse_catalog(undeclared).is_err());
    let deep = format!(
        "<catalog>{}{}</catalog>",
        "<group>".repeat(40),
        "</group>".repeat(40)
    );
    assert!(
        parse_catalog(deep.as_bytes())
            .unwrap_err()
            .contains("deeper")
    );
    assert!(
        parse_catalog(b"<other/>")
            .unwrap_err()
            .contains("not <catalog>")
    );
    assert!(parse_catalog(b"not xml <").is_err());
}

#[test]
fn malformed_and_oversized_catalogs_are_refused() {
    let truncated = br#"<catalog><uri name="urn:i" uri="i.ttl"/>"#;
    assert!(
        parse_catalog(truncated)
            .unwrap_err()
            .contains("ends inside an element")
    );
    let unclosed = br#"<catalog><group><uri name="urn:i" uri="i.ttl"/></catalog>"#;
    assert!(parse_catalog(unclosed).is_err());
    // skipped entries count toward the bound as well as accepted ones
    let many = format!(
        r#"<catalog><uri name="urn:i" uri="i.ttl"/>{}</catalog>"#,
        r#"<rewriteURI uriStartString="urn:r/" rewritePrefix="r/"/>"#.repeat(MAX_CATALOG_ENTRIES)
    );
    assert!(
        parse_catalog(many.as_bytes())
            .unwrap_err()
            .contains("more than")
    );
    let incomplete = format!(
        r#"<catalog><uri name="urn:i" uri="i.ttl"/>{}</catalog>"#,
        r#"<uri name="urn:x"/>"#.repeat(MAX_CATALOG_ENTRIES)
    );
    assert!(parse_catalog(incomplete.as_bytes()).is_err());
    let at_bound = format!(
        "<catalog>{}</catalog>",
        r#"<group><uri name="urn:i" uri="i.ttl"/></group>"#.repeat(MAX_CATALOG_ENTRIES)
    );
    assert!(parse_catalog(at_bound.as_bytes()).is_ok());
}

#[test]
fn blank_nodes_keep_identity_in_triple_terms() {
    let doc = b"_:x <urn:p> <urn:o> .\n<urn:s> <urn:q> <<( _:x <urn:p> <urn:o> )>> .\n";
    let nt = sparkles::io::RdfSyntax::Rdf(sparkles::io::RdfFormat::NTriples);
    let a = parse_document(doc, nt, None, "urn:g:a", "a").unwrap();
    let b = parse_document(doc, nt, None, "urn:g:b", "b").unwrap();
    let outer = |q: &[Quad]| match &q[0].subject {
        NamedOrBlankNode::BlankNode(b) => b.as_str().to_string(),
        s => panic!("{s}"),
    };
    let nested = |q: &[Quad]| match &q[1].object {
        oxrdf::Term::Triple(t) => match &t.subject {
            NamedOrBlankNode::BlankNode(b) => b.as_str().to_string(),
            s => panic!("{s}"),
        },
        o => panic!("{o}"),
    };
    assert_eq!(outer(&a), nested(&a));
    assert_eq!(outer(&b), nested(&b));
    assert_ne!(nested(&a), nested(&b));
    assert!(has_blank(&a[1]));
    let cdt = oxrdf::Term::Literal(oxrdf::Literal::new_typed_literal(
        "[_:x]",
        NamedNode::new_unchecked("http://w3id.org/awslabs/neptune/SPARQL-CDTs/List"),
    ));
    assert!(term_has_blank(&cdt));
    match rename_term(cdt, "t") {
        oxrdf::Term::Literal(l) => assert!(l.value().contains("_:tx"), "{}", l.value()),
        o => panic!("{o}"),
    }
}

#[test]
fn plans_and_paths() {
    assert_eq!(part_key("./sub//b.ttl").as_deref(), Some("sub/b.ttl"));
    assert_eq!(part_key("../etc/passwd"), None);
    assert!(absolute("http://ex.org/x") && absolute("urn:x:y"));
    assert!(!absolute("a.owl") && !absolute("C:/x.owl") && !absolute("sub/b.ttl"));
    let c = Catalog {
        entries: vec![
            CatalogEntry {
                name: "http://ex.org/a".into(),
                uri: "a.owl".into(),
            },
            CatalogEntry {
                name: "http://ex.org/a".into(),
                uri: "b.owl".into(),
            },
            CatalogEntry {
                name: "http://ex.org/m".into(),
                uri: "missing.owl".into(),
            },
            CatalogEntry {
                name: "http://ex.org/c".into(),
                uri: "http://mirror.org/c".into(),
            },
            CatalogEntry {
                name: "not an iri".into(),
                uri: "a.owl".into(),
            },
        ],
        skipped: Vec::new(),
    };
    let files = BTreeMap::from([("a.owl".to_string(), (Vec::new(), None))]);
    let (planned, skipped) = plan_catalog(&c, &files);
    let p: Vec<(&str, &str, Option<&str>)> = planned
        .iter()
        .map(|p| (p.iri.as_str(), p.graph.as_str(), p.file.as_deref()))
        .collect();
    assert_eq!(
        p,
        [
            ("http://ex.org/a", "http://ex.org/a", Some("a.owl")),
            ("http://ex.org/c", "http://mirror.org/c", None)
        ]
    );
    assert_eq!(skipped.len(), 3);
}

#[test]
fn map_bounds_and_revisions() {
    let mut m = MapFile::default();
    let tag = m.etag();
    m.map
        .insert("http://ex.org/a".into(), Entry::manual("urn:g".into()));
    assert!(m.check().is_ok());
    assert_ne!(m.etag(), tag);
    m.map
        .insert("http://ex.org/b".into(), Entry::manual("not an iri".into()));
    assert!(m.check().is_err());
    m.map.remove("http://ex.org/b");
    for i in 0..MAX_ENTRIES {
        m.map
            .insert(format!("urn:i:{i}"), Entry::manual("urn:g".into()));
    }
    assert!(m.check().unwrap_err().contains("more than"));
    assert!(serde_json::from_value::<MapFile>(json!({"map": {}, "other": 1})).is_err());
    assert_eq!(
        syntax_of(Some("text/turtle; charset=utf-8"), "x"),
        sparkles::io::RdfSyntax::Rdf(sparkles::io::RdfFormat::Turtle)
    );
    assert_eq!(
        syntax_of(Some("application/octet-stream"), "http://x/o.owl"),
        sparkles::io::RdfSyntax::Rdf(sparkles::io::RdfFormat::RdfXml)
    );
}
