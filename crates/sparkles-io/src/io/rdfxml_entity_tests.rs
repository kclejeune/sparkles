//! The entity expansion budget of the RDF/XML reader (`vendor/oxrdfxml/src/entities.rs`)
//! on every path of the loader.

use super::*;
use crate::nesting::{MAX_ENTITIES, MAX_ENTITY_BYTES, MAX_ENTITY_DEPTH, MAX_ENTITY_EXPANSION};

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

/// A document with these declarations in its document type and `body` under its root.
fn document(declarations: &str, body: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE rdf:RDF [{declarations}]>\n\
         <rdf:RDF xmlns:rdf=\"{RDF}\" xmlns:e=\"urn:e:\">{body}</rdf:RDF>\n"
    )
}

fn node(content: &str) -> String {
    format!("<rdf:Description rdf:about=\"urn:s\">{content}</rdf:Description>")
}

fn entity(name: &str, value: &str) -> String {
    format!("<!ENTITY {name} \"{value}\">")
}

/// The sorted quads of `doc`, or the error, which every path has to agree on.
fn parse(doc: &str) -> std::result::Result<Vec<String>, String> {
    let bytes = || doc.as_bytes().to_vec();
    let mut results = Vec::new();
    for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
        for reader in [false, true] {
            let mut src = if reader {
                Source::from_reader(Cursor::new(bytes()), RdfFormat::RdfXml, None)
            } else {
                Source::from_bytes(bytes(), RdfFormat::RdfXml, None)
            };
            src.name = "doc".into();
            src.parse_mode = mode;
            results.push(parse_to_vec(&src).map(|(quads, _)| quads));
        }
    }
    let mut src = Source::from_bytes(bytes(), RdfFormat::RdfXml, None);
    src.name = "doc".into();
    let mut quads = Vec::new();
    let parsed = parse_source_into(&src, |q| {
        quads.push(q);
        Ok(())
    });
    results.push(parsed.map(|_| quads));
    let mut quads = Vec::new();
    let parsed = parse_rdf_reader(doc.as_bytes(), RdfFormat::RdfXml, None, "doc", |q| {
        quads.push(q);
        Ok(())
    });
    results.push(parsed.map(|_| quads));
    results.push(parse_triples(&src, 4).map(|(triples, _)| {
        triples
            .into_iter()
            .map(|t| t.in_graph(GraphName::DefaultGraph))
            .collect()
    }));
    let mut results = results.into_iter().map(|r| match r {
        Ok(quads) => {
            let mut quads: Vec<String> = quads.iter().map(ToString::to_string).collect();
            quads.sort();
            Ok(quads)
        }
        Err(Error::RdfParse(e)) => Err(e),
        Err(e) => panic!("not a parse error: {e}"),
    });
    let first = results.next().unwrap();
    for other in results {
        assert!(other == first, "the paths disagree");
    }
    first
}

fn refused(doc: &str, message: &str) {
    match parse(doc) {
        Ok(quads) => panic!("{} quads, not {message:?}", quads.len()),
        Err(e) => assert!(e.contains(message), "{e}"),
    }
}

#[test]
fn namespace_entities_may_be_used_any_number_of_times() {
    // more references than the budget could hold if each of them counted
    let obo = "http://purl.obolibrary.org/obo/";
    let n = MAX_ENTITY_EXPANSION / obo.len() + 1000;
    let mut body = String::new();
    for i in 0..n {
        body.push_str(&format!(
            "<rdf:Description rdf:about=\"&obo;GO_{i}\"><o:p rdf:resource=\"&obo;&go;1\"/></rdf:Description>"
        ));
    }
    let declarations = entity("obo", obo) + &entity("go", "GO_") + &entity("base", "&obo;go/");
    let doc = document(&declarations, &body).replace(
        "xmlns:e=\"urn:e:\"",
        "xmlns:o=\"&obo;\" xml:base=\"&base;\"",
    );
    let quads = parse(&doc).unwrap();
    assert_eq!(quads.len(), n);
    assert!(quads.contains(&format!("<{obo}GO_0> <{obo}p> <{obo}GO_1>")));
}

#[test]
fn a_billion_laughs_document_is_refused() {
    let mut declarations = entity("l0", "lol");
    for i in 1..10 {
        declarations += &entity(&format!("l{i}"), &format!("&l{};", i - 1).repeat(10));
    }
    refused(
        &document(&declarations, &node("<e:p>&l9;</e:p>")),
        "An entity expands to more than",
    );
    // the declarations alone are enough, whether or not the document uses them
    refused(
        &document(&declarations, ""),
        "An entity expands to more than",
    );
}

#[test]
fn each_limit_of_the_declarations_is_exact() {
    let count = |n: usize| -> String { (0..n).map(|i| entity(&format!("e{i}"), "x")).collect() };
    let last = node(&format!("<e:p>&e{};</e:p>", MAX_ENTITIES - 1));
    assert_eq!(
        parse(&document(&count(MAX_ENTITIES), &last)).unwrap().len(),
        1
    );
    refused(
        &document(&count(MAX_ENTITIES + 1), &last),
        "declares more than",
    );
    // one name declared again counts again
    refused(
        &document(&entity("e", "x").repeat(MAX_ENTITIES + 1), ""),
        "declares more than",
    );

    let chain = |n: usize| -> String {
        let first = entity("e1", "x");
        (2..=n).fold(first, |d, i| {
            d + &entity(&format!("e{i}"), &format!("&e{};", i - 1))
        })
    };
    let used = node("<e:p>&e8;</e:p>");
    assert_eq!(
        parse(&document(&chain(MAX_ENTITY_DEPTH), &used)).unwrap(),
        ["<urn:s> <urn:e:p> \"x\""]
    );
    refused(
        &document(&chain(MAX_ENTITY_DEPTH + 1), &used),
        "levels deep",
    );

    let long = |n: usize| entity("e", &"x".repeat(n));
    let used = node("<e:p>&e;</e:p>");
    let quads = parse(&document(&long(MAX_ENTITY_BYTES), &used)).unwrap();
    assert!(quads[0].len() > MAX_ENTITY_BYTES);
    refused(
        &document(&long(MAX_ENTITY_BYTES + 1), &used),
        "An entity expands to more than",
    );

    let full = |n: usize| -> String {
        (0..n)
            .map(|i| entity(&format!("e{i}"), &"x".repeat(MAX_ENTITY_BYTES)))
            .collect()
    };
    let n = MAX_ENTITY_EXPANSION / MAX_ENTITY_BYTES;
    assert_eq!(parse(&document(&full(n), "")).unwrap().len(), 0);
    refused(
        &document(&full(n + 1), ""),
        "entities of the document expand",
    );
}

#[test]
fn references_to_characters_count_as_the_characters() {
    let used = node("<e:p>&e;</e:p>");
    for (reference, character) in [
        ("&amp;", "&"),
        ("&lt;", "<"),
        ("&#65;", "A"),
        ("&#xE9;", "\u{e9}"),
        ("&#x20AC;", "\u{20ac}"),
        ("&#128512;", "\u{1f600}"),
    ] {
        // as many characters as fit, and `x` for the bytes left over
        let n = MAX_ENTITY_BYTES / character.len();
        let rest = "x".repeat(MAX_ENTITY_BYTES % character.len());
        let value = reference.repeat(n) + &rest;
        let quads = parse(&document(&entity("e", &value), &used)).unwrap();
        let want = character.repeat(n) + &rest;
        assert_eq!(want.len(), MAX_ENTITY_BYTES);
        assert!(quads[0].contains(&want), "{reference}");
        refused(
            &document(&entity("e", &(value + "x")), &used),
            "An entity expands to more than",
        );
    }
    // they count the same towards the budget of the document
    let full = |n: usize| -> String {
        (0..n)
            .map(|i| entity(&format!("e{i}"), &"&amp;".repeat(MAX_ENTITY_BYTES)))
            .collect()
    };
    let n = MAX_ENTITY_EXPANSION / MAX_ENTITY_BYTES;
    assert_eq!(parse(&document(&full(n), "")).unwrap().len(), 0);
    refused(
        &document(&full(n + 1), ""),
        "entities of the document expand",
    );
    // a reference to no character is refused as before
    for reference in ["&#0;", "&#+65;", "&#xD800;", "&#;"] {
        assert!(parse(&document(&entity("e", reference), &used)).is_err());
    }
}

#[test]
fn quadratic_expansion_is_refused_wherever_the_references_are() {
    let declarations = entity("e", &"x".repeat(MAX_ENTITY_BYTES));
    let n = 2 * MAX_ENTITY_EXPANSION / MAX_ENTITY_BYTES;
    let refs = "&e;".repeat(n);
    let message = "entities of the document expand";
    for body in [
        // in one value
        node(&format!("<e:p>{refs}</e:p>")),
        node(&format!("<e:p rdf:resource=\"urn:{refs}\"/>")),
        node(&format!("<e:p rdf:parseType=\"Literal\">{refs}</e:p>")),
        node(&format!(
            "<e:p rdf:parseType=\"Literal\"><a b=\"{refs}\"/></e:p>"
        )),
        node(&format!("<e:p rdf:parseType=\"Other\">{refs}</e:p>")),
        // over many values
        node(&"<e:p>&e;</e:p>".repeat(n)),
        node(&"<e:p e:q=\"&e;\"/>".repeat(n)),
        node(&"<x:p xmlns:x=\"urn:&e;\">v</x:p>".repeat(n)),
    ] {
        refused(&document(&declarations, &body), message);
    }
    // a few uses of a long entity stay within the budget
    let few = node(&"<e:p>&e;</e:p>".repeat(3));
    assert_eq!(parse(&document(&declarations, &few)).unwrap().len(), 3);
}

#[test]
fn a_refused_document_hands_on_no_more_than_the_budget() {
    // the values that reach the sink before the refusal are the memory it cost
    let declarations = entity("e", &"x".repeat(MAX_ENTITY_BYTES));
    let doc = document(&declarations, &node(&"<e:p>&e;</e:p>".repeat(100_000)));
    let mut handed = 0;
    parse_rdf_reader(doc.as_bytes(), RdfFormat::RdfXml, None, "doc", |q| {
        if let oxrdf::Term::Literal(l) = &q.object {
            handed += l.value().len();
        }
        Ok(())
    })
    .unwrap_err();
    assert!(handed > 0);
    assert!(handed <= 2 * MAX_ENTITY_EXPANSION, "{handed}");
}

#[test]
fn documents_do_not_share_a_budget() {
    let declarations = entity("e", &"x".repeat(MAX_ENTITY_BYTES));
    let n = MAX_ENTITY_EXPANSION / MAX_ENTITY_BYTES / 2;
    let doc = document(&declarations, &node(&"<e:p>&e;</e:p>".repeat(n)));
    for _ in 0..4 {
        assert_eq!(parse(&doc).unwrap().len(), n);
    }
}

#[test]
fn references_inside_an_entity_value_are_not_expanded_again() {
    // `&#38;e;` in a declaration is the text `&e;`, which would pass the budget if it were
    // expanded where the document refers to it
    let declarations = entity("e", &"x".repeat(MAX_ENTITY_BYTES))
        + &entity("again", &"&#38;e;".repeat(100))
        + &entity("amp2", "x&#38;y");
    let n = 2 * MAX_ENTITY_EXPANSION / MAX_ENTITY_BYTES / 100 + 1;
    // the object has an IRI, because each path would label a blank node on its own
    let body = node(&format!(
        "<e:p rdf:resource=\"urn:o\" e:q=\"{}\"/>",
        "&again;".repeat(n)
    ));
    assert_eq!(
        parse(&document(&declarations, &body)).unwrap(),
        [
            format!("<urn:o> <urn:e:q> \"{}\"", "&e;".repeat(100 * n)),
            "<urn:s> <urn:e:p> <urn:o>".to_owned(),
        ]
    );
    let body = node("<e:p>&amp2;</e:p>");
    assert_eq!(
        parse(&document(&declarations, &body)).unwrap(),
        ["<urn:s> <urn:e:p> \"x&y\""]
    );
}

#[test]
fn text_is_one_run_around_references_and_comments() {
    let body = node("<e:p> a &amp;&#x41; <!-- c -->&t;<![CDATA[ & ]]>b&lt; </e:p>");
    assert_eq!(
        parse(&document(&entity("t", "é ü"), &body)).unwrap(),
        ["<urn:s> <urn:e:p> \" a &A é ü & b< \""]
    );
    let body = node("<e:p rdf:parseType=\"Literal\">a &amp; &t;<b>&#x3C;</b></e:p>");
    assert_eq!(
        parse(&document(&entity("t", "é"), &body)).unwrap(),
        [format!(
            "<urn:s> <urn:e:p> \"a &amp; é<b>&lt;</b>\"^^<{RDF}XMLLiteral>"
        )]
    );
}

#[test]
fn text_outside_literals_is_white_space() {
    // around nodes, around properties and after a property's node
    let doc = |a: &str, b: &str, c: &str| {
        document(
            "",
            &format!(
                "{a}<rdf:Description rdf:about=\"urn:s\">{b}<e:p> <!-- c --> \
                 <rdf:Description rdf:about=\"urn:o\"/>{c}</e:p>{b}</rdf:Description>{a}"
            ),
        )
    };
    let blank = "\n <!-- c --> &#32;<?p?>\t<![CDATA[ ]]> ";
    assert_eq!(
        parse(&doc(blank, blank, blank)).unwrap(),
        ["<urn:s> <urn:e:p> <urn:o>"]
    );
    for text in ["x", " <!-- c -->x", "<![CDATA[x]]>", "&#120;<!-- c --> "] {
        assert!(parse(&doc(text, "", "")).is_err(), "{text:?} by a node");
        assert!(parse(&doc("", text, "")).is_err(), "{text:?} by a property");
        assert!(parse(&doc("", "", text)).is_err(), "{text:?} by an object");
    }
}

#[test]
fn namespace_entities_work_around_xml_literals() {
    let doc = document(
        &entity("o", "urn:o:"),
        &node("<e:p rdf:parseType=\"Literal\"><o:x/></e:p>"),
    )
    .replace("xmlns:e=\"urn:e:\"", "xmlns:e=\"urn:e:\" xmlns:o=\"&o;\"");
    assert_eq!(
        parse(&doc).unwrap(),
        [format!(
            "<urn:s> <urn:e:p> \"<o:x xmlns:o=\\\"urn:o:\\\"></o:x>\"^^<{RDF}XMLLiteral>"
        )]
    );
}

#[test]
fn many_namespaces_are_read_and_too_many_are_refused() {
    let with = |n: usize| {
        let ns: String = (0..n)
            .map(|i| format!(" xmlns:n{i}=\"urn:n{i}:\""))
            .collect();
        document("", &node("<n0:p>v</n0:p>"))
            .replace("xmlns:e=\"urn:e:\"", &format!("xmlns:e=\"urn:e:\"{ns}"))
    };
    assert_eq!(parse(&with(500)).unwrap(), ["<urn:s> <urn:n0:p> \"v\""]);
    assert!(parse(&with(oxrdfxml::MAX_NAMESPACE_BINDINGS + 1)).is_err());
}
