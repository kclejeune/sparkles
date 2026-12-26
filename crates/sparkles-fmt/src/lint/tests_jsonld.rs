//! The rules over JSON-LD: the term rules over value objects and coerced terms, the
//! `@context` rules, and the fixes.

use super::*;

fn diags(text: &str) -> Vec<Diagnostic> {
    lint(text, Language::JsonLd, &LintOptions::default())
        .unwrap()
        .diagnostics
}

/// `rule@covered-text` for each diagnostic, in order.
fn found(text: &str) -> Vec<String> {
    diags(text)
        .into_iter()
        .map(|d| format!("{}@{}", d.rule, &text[d.start..d.end]))
        .collect()
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn json_ld_is_linted() {
    assert!(lints(Language::JsonLd));
    assert_eq!(found("{}"), Vec::<String>::new());
    assert_eq!(found("[]"), Vec::<String>::new());
}

#[test]
fn syntax_errors_stand_alone() {
    let d = diags("{\"a\": }");
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!((d[0].rule, d[0].severity), ("syntax", Severity::Error));
    let d = diags("{\"a\": 1,}");
    assert_eq!(d[0].rule, "syntax");
}

const TERMS: &str = r#"{
  "@context": {
    "xsd": "http://www.w3.org/2001/XMLSchema#",
    "ex": "http://example.org/",
    "age": { "@id": "ex:age", "@type": "xsd:integer" },
    "label": "ex:label"
  },
  "@id": "ex:a",
  "label": [
    { "@value": "a", "@language": "en-us" },
    { "@value": "abc", "@type": "xsd:integer" },
    { "@value": "x", "@type": "xsd:string" },
    { "@value": "b", "@language": "iw" },
    { "@value": "2020-13-01", "@type": "http://www.w3.org/2001/XMLSchema#date" },
    { "@value": "12", "@type": "xsd:interger" },
    { "@value": 5, "@type": "xsd:integer" }
  ],
  "age": "abc"
}"#;

#[test]
fn term_rules_over_value_objects() {
    assert_eq!(
        found(TERMS),
        strs(&[
            "language-tag-case@\"en-us\"",
            "suspicious-datatype@\"abc\"",
            "redundant-datatype@\"@type\": \"xsd:string\"",
            "deprecated-language-tag@\"iw\"",
            "suspicious-datatype@\"2020-13-01\"",
            "suspicious-datatype@\"xsd:interger\"",
            "suspicious-datatype@\"abc\"",
        ])
    );
}

#[test]
fn iris_in_json_ld() {
    let doc = r#"{"@context": {"owl": "http://www.w3.org/2002/07/owl#",
        "arq": "http://jena.hpl.hp.com/ARQ/function#"},
      "@id": "http://x/a b", "@type": "owl:DataRange", "arq:f": 1}"#;
    assert_eq!(
        found(doc),
        strs(&[
            "deprecated-syntax@\"http://jena.hpl.hp.com/ARQ/function#\"",
            "iri-space@\"http://x/a b\"",
            "deprecated-syntax@\"owl:DataRange\"",
        ])
    );
    let doc = r#"{"@id": "http://x/a", "http://x/p": {"@value": "a b", "@type": "http://www.w3.org/2001/XMLSchema#anyURI"}}"#;
    assert_eq!(found(doc), strs(&["iri-space@\"a b\""]));
}

#[test]
fn unused_context_terms() {
    let doc = r#"{
  "@context": {
    "name": "http://schema.org/name",
    "unused": "http://schema.org/unused",
    "ex": "http://example.org/",
    "xsd": "http://www.w3.org/2001/XMLSchema#",
    "born": { "@id": "ex:born", "@type": "xsd:date" },
    "Person": "ex:Person",
    "alias": "name"
  },
  "@id": "ex:a",
  "@type": "Person",
  "name": "A",
  "ex:other": 1,
  "born": "2000-01-01"
}"#;
    let d = diags(doc);
    assert_eq!(
        d.iter()
            .map(|d| (d.rule, &doc[d.start..d.end], d.severity))
            .collect::<Vec<_>>(),
        vec![
            (
                "unused-context-term",
                "\"unused\": \"http://schema.org/unused\"",
                Severity::Hint
            ),
            ("unused-context-term", "\"alias\": \"name\"", Severity::Hint),
        ]
    );
    assert!(d.iter().all(|d| d.fix.is_some()));
    assert_eq!(d[0].line, 4);
}

#[test]
fn unused_context_term_uses() {
    // a prefix used only inside a compact IRI value, a term used as a coerced @vocab value,
    // a term used by another definition, and one used as a key of a scoped context
    let doc = r#"{
  "@context": {
    "ex": "http://example.org/",
    "kind": { "@id": "ex:kind", "@type": "@vocab" },
    "Thing": "ex:Thing",
    "p": { "@id": "ex:p", "@context": { "q": "ex:q" } }
  },
  "kind": "Thing",
  "p": { "q": 1 }
}"#;
    assert_eq!(found(doc), Vec::<String>::new());
    // terms of a nested context count too
    let doc = r#"{"@context": {"a": "http://x/a"}, "@graph": [{"@context": {"b": "http://x/b", "c": "http://x/c"}, "b": 1}]}"#;
    assert_eq!(
        found(doc),
        strs(&[
            "unused-context-term@\"a\": \"http://x/a\"",
            "unused-context-term@\"c\": \"http://x/c\""
        ])
    );
    // keywords and non-term entries are not terms
    let doc =
        r#"{"@context": {"@vocab": "http://x/", "@version": 1.1, "@base": "http://b/"}, "p": 1}"#;
    assert_eq!(found(doc), Vec::<String>::new());
}

#[test]
fn unmapped_keys() {
    let doc = r#"{
  "@context": { "name": "http://schema.org/name", "knows": "http://schema.org/knows" },
  "@id": "http://x/a",
  "name": "A",
  "nmae": "B",
  "ex:fine": 1,
  "http://x/p": 2,
  "knows": { "@id": "http://x/b", "nope": 1, "name": "B" }
}"#;
    assert_eq!(
        found(doc),
        strs(&["unmapped-key@\"nmae\"", "unmapped-key@\"nope\""])
    );
    let d = diags(doc);
    assert!(
        d.iter()
            .all(|d| d.severity == Severity::Warning && d.fix.is_none())
    );
    // @graph, and a nested @context that defines the term
    let doc = r#"{"@context": {"p": "http://x/p"}, "p": 0, "@graph": [{"zz": 1}, {"@context": {"zz": "http://x/zz"}, "zz": 2}]}"#;
    assert_eq!(found(doc), strs(&["unmapped-key@\"zz\""]));
}

#[test]
fn keys_that_are_not_dropped() {
    // @vocab maps everything
    let doc = r#"{"@context": {"@vocab": "http://x/"}, "anything": 1}"#;
    assert!(found(doc).is_empty());
    // a context the linter cannot read may define anything
    let doc = r#"{"@context": "https://example.org/context.jsonld", "anything": 1}"#;
    assert!(found(doc).is_empty());
    let doc =
        r#"{"@context": ["https://example.org/c", {"a": "http://x/a"}], "anything": 1, "a": 2}"#;
    assert!(found(doc).is_empty());
    // no context at all: it may come from an HTTP header
    assert!(found(r#"{"anything": 1}"#).is_empty());
    // a term set to null is dropped on purpose
    let doc = r#"{"@context": {"p": "http://x/p", "skipped": null}, "p": 1, "skipped": 2}"#;
    assert!(found(doc).is_empty());
    // map containers, JSON literals and value objects hold data, not properties
    let doc = r#"{
  "@context": {
    "labels": { "@id": "http://x/l", "@container": "@language" },
    "byId": { "@id": "http://x/b", "@container": "@index" },
    "raw": { "@id": "http://x/r", "@type": "@json" },
    "p": "http://x/p"
  },
  "labels": { "en": "a", "de": "b" },
  "byId": { "k1": { "p": 1 }, "k2": { "p": 2 } },
  "raw": { "any": { "thing": true } },
  "p": { "@value": { "also": "json" }, "@type": "@json" }
}"#;
    assert_eq!(found(doc), Vec::<String>::new());
    // but the values of an index map are node objects
    let doc = r#"{"@context": {"byId": { "@id": "http://x/b", "@container": "@index" }}, "byId": { "k1": { "nope": 1 } }}"#;
    assert_eq!(found(doc), strs(&["unmapped-key@\"nope\""]));
    // a scoped context of a term applies to its value
    let doc = r#"{"@context": {"p": {"@id": "http://x/p", "@context": {"q": "http://x/q"}}}, "p": {"q": 1, "z": 2}}"#;
    assert_eq!(found(doc), strs(&["unmapped-key@\"z\""]));
    // keys are compared decoded
    let doc = r#"{"@context": {"age": "http://x/age"}, "age": 1}"#;
    assert!(found(doc).is_empty());
}

#[test]
fn json_ld_fixes() {
    let f = fix(TERMS, Language::JsonLd, &LintOptions::default()).unwrap();
    assert_eq!(f.applied, 2, "{:?}", f.diagnostics);
    assert!(f.text.contains("\"@language\": \"en-US\""), "{}", f.text);
    assert!(f.text.contains("{ \"@value\": \"x\" },\n"), "{}", f.text);
    assert!(!f.text.contains("xsd:string"), "{}", f.text);
    // unused terms go, and so do their commas and lines
    let doc = r#"{
  "@context": {
    "a": "http://x/a",
    "b": "http://x/b",
    "c": "http://x/c"
  },
  "b": 1
}"#;
    let f = fix(doc, Language::JsonLd, &LintOptions::default()).unwrap();
    assert_eq!(
        f.text,
        "{\n  \"@context\": {\n    \"b\": \"http://x/b\"\n  },\n  \"b\": 1\n}"
    );
    assert_eq!(f.applied, 2);
    assert!(f.diagnostics.is_empty(), "{:?}", f.diagnostics);
    // a context with one term left over
    let f = fix(
        r#"{"@context": {"a": "http://x/a"}, "@id": "http://x/s"}"#,
        Language::JsonLd,
        &LintOptions::default(),
    )
    .unwrap();
    assert_eq!(f.text, r#"{"@context": {}, "@id": "http://x/s"}"#);
}

#[test]
fn no_fix_without_the_whole_context() {
    // a remote context may use the term, and expansion cannot be checked
    let doc =
        r#"{"@context": ["https://example.org/c", {"a": "http://x/a"}], "@id": "http://x/s"}"#;
    let d = diags(doc);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].rule, "unused-context-term");
    assert!(d[0].fix.is_none());
    let f = fix(doc, Language::JsonLd, &LintOptions::default()).unwrap();
    assert_eq!((f.text.as_str(), f.applied), (doc, 0));
    // language tags are still fixed there? Not without an expansion to compare.
    let doc = r#"{"@context": "https://example.org/c", "@id": "http://x/s", "http://x/p": {"@value": "a", "@language": "EN"}}"#;
    let f = fix(doc, Language::JsonLd, &LintOptions::default()).unwrap();
    assert_eq!((f.text.as_str(), f.applied), (doc, 0));
}

#[test]
fn fix_keeps_the_dataset() {
    let f = fix(TERMS, Language::JsonLd, &LintOptions::default()).unwrap();
    let quads = |t: &str| -> Vec<oxrdf::Quad> {
        oxjsonld::JsonLdParser::new()
            .with_base_iri("http://sparkles-fmt.invalid/base/")
            .unwrap()
            .for_slice(t)
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert!(crate::check::graph::isomorphic(
        &quads(TERMS),
        &quads(&f.text)
    ));
}

#[test]
fn odd_documents_are_linted_without_a_panic() {
    for doc in [
        "null",
        "7",
        "\"s\"",
        r#"{"@context": null, "a": 1}"#,
        r#"{"@context": [null, {"a": "http://x/a"}], "a": 1, "b": 2}"#,
        r#"{"@context": {"a": null, "b": {"@id": null}, "c": 5, "d": [], "e": {"@type": 3}}}"#,
        r#"{"@context": {"a": "a", "b": "c", "c": "b"}, "a": 1}"#,
        r#"{"@context": {"": "http://x/"}, "": 1}"#,
        r#"{"@context": {"a": {"@id": "http://x/a", "@container": ["@set", "@language"]}}, "a": 3}"#,
        r#"{"@id": {"@value": 1}, "@type": [1, "a b"]}"#,
        r#"{"@context": {"@vocab": null}, "k": {"@value": "x", "@language": 4}}"#,
        r#"{"@value": "x", "@type": 5, "@language": "😀"}"#,
        r#"{"@context": {"x": "http://x/"}, "x:y": {"@value": "z", "@type": "x:t"}}"#,
        "\u{feff}{\"@context\": {}}",
    ] {
        let _ = diags(doc);
        let _ = fix(doc, Language::JsonLd, &LintOptions::default());
    }
    // decoded keys and surrogate pairs
    assert_eq!(
        super::jsonld::json_string("\"\\ud83d\\ude00\\u00e9\""),
        "😀é"
    );
}

#[test]
fn json_ld_positions_are_in_the_input() {
    let doc = "{\n  \"@context\": {\"a\": \"http://x/a\"},\n  \"@id\": \"http://x/s\",\n  \"http://x/p\": {\"@value\": \"v\", \"@language\": \"EN\"}\n}";
    let d = diags(doc);
    let unused = &d[0];
    assert_eq!(
        (unused.rule, unused.line, unused.column),
        ("unused-context-term", 2, 16)
    );
    let lang = &d[1];
    assert_eq!(
        (lang.rule, lang.line, lang.column),
        ("language-tag-case", 4, 46)
    );
}

#[test]
fn json_literals_are_data() {
    // a JSON literal holds what looks like a context, and nothing in it is a term
    for doc in [
        r#"{"@context": {"data": {"@id": "http://www.w3.org/ns/shacl#select", "@type": "@json"}}, "@id": "urn:s", "data": {"@context": {"unused": "urn:unused"}}}"#,
        r#"{"@context": {"data": {"@id": "http://x/data", "@type": "@json"}}, "@id": "urn:s", "data": [{"@context": {"unused": "urn:unused"}}]}"#,
        r#"{"@id": "urn:s", "http://x/data": {"@value": {"@context": {"unused": "urn:unused"}}, "@type": "@json"}}"#,
        r#"{"@context": {"v": "@value", "t": "@type"}, "@id": "urn:s", "http://x/data": {"v": {"@context": {"unused": "urn:unused"}}, "t": "@json"}}"#,
    ] {
        assert!(
            !found(doc).iter().any(|f| f.contains("unused\"")),
            "{doc}: {:?}",
            found(doc)
        );
        let f = fix(doc, Language::JsonLd, &LintOptions::default()).unwrap();
        assert_eq!(f.text, doc);
    }
}

#[test]
fn json_ld_fixes_compare_the_whole_dataset() {
    // a query literal is part of the dataset: JSON-LD's query literals never get edits
    let a = r#"{"@id": "urn:s", "http://www.w3.org/ns/shacl#select": "SELECT * {}"}"#;
    let b = r#"{"@id": "urn:s", "http://www.w3.org/ns/shacl#select": "SELECT * { }"}"#;
    let same = |a, b| same_meaning(a, b, Language::JsonLd, &LintOptions::default()).unwrap();
    assert!(!same(a, b));
    assert!(same(a, a));
}

const BAD_QUERY: &str = "SELECT $this { FILTER(?bad) }";

fn queries(doc: &str) -> Vec<String> {
    found(doc)
        .into_iter()
        .filter(|f| f.starts_with("unbound-variable"))
        .collect()
}

#[test]
fn the_vocabulary_expands_names() {
    let doc = format!(
        r#"{{"@context": {{"@vocab": "http://www.w3.org/ns/shacl#"}}, "@id": "urn:s", "select": "{BAD_QUERY}"}}"#
    );
    assert_eq!(queries(&doc), strs(&["unbound-variable@?bad"]));
    // a vocabulary-relative datatype
    let doc = r#"{"@context": {"@vocab": "http://www.w3.org/2001/XMLSchema#"}, "@id": "urn:s", "http://x/p": {"@value": "abc", "@type": "integer"}}"#;
    assert!(
        found(doc)
            .iter()
            .any(|f| f.starts_with("suspicious-datatype")),
        "{:?}",
        found(doc)
    );
    // and a vocabulary-relative coercion
    let doc = r#"{"@context": {"@vocab": "http://www.w3.org/2001/XMLSchema#", "n": {"@id": "http://x/n", "@type": "integer"}}, "@id": "urn:s", "n": "abc"}"#;
    assert!(
        found(doc)
            .iter()
            .any(|f| f.starts_with("suspicious-datatype")),
        "{:?}",
        found(doc)
    );
}

#[test]
fn keyword_aliases_are_keywords() {
    let doc = r#"{"@context": {"v": "@value", "lang": "@language", "ex": "http://x/"}, "@id": "urn:s", "ex:p": {"v": "a", "lang": "EN"}}"#;
    assert_eq!(found(doc), strs(&["language-tag-case@\"EN\""]));
    let doc = r#"{"@context": {"id": "@id", "type": "@type", "ex": "http://x/"}, "id": "urn:s", "ex:p": {"@value": "abc", "type": "http://www.w3.org/2001/XMLSchema#integer"}}"#;
    assert!(
        found(doc)
            .iter()
            .any(|f| f.starts_with("suspicious-datatype")),
        "{:?}",
        found(doc)
    );
    // an alias of @value is not a key that needs a mapping
    let doc = r#"{"@context": {"v": {"@id": "@value"}, "ex": "http://x/"}, "@id": "urn:s", "ex:p": {"v": "a"}}"#;
    assert_eq!(found(doc), Vec::<String>::new());
}

#[test]
fn query_eligibility_follows_the_expanded_literal() {
    let sh = r#""sh": "http://www.w3.org/ns/shacl#""#;
    // an explicit xsd:string is a plain string
    let doc = format!(
        r#"{{"@context": {{{sh}}}, "@id": "urn:s", "sh:select": {{"@value": "{BAD_QUERY}", "@type": "http://www.w3.org/2001/XMLSchema#string"}}}}"#
    );
    assert_eq!(queries(&doc), strs(&["unbound-variable@?bad"]));
    let doc = format!(
        r#"{{"@context": {{{sh}, "xsd": "http://www.w3.org/2001/XMLSchema#", "q": {{"@id": "sh:select", "@type": "xsd:string"}}}}, "@id": "urn:s", "q": "{BAD_QUERY}"}}"#
    );
    assert_eq!(queries(&doc), strs(&["unbound-variable@?bad"]));
    // a default language makes a language-tagged string
    let doc = format!(
        r#"{{"@context": {{{sh}, "@language": "en"}}, "@id": "urn:s", "sh:select": "{BAD_QUERY}"}}"#
    );
    assert_eq!(queries(&doc), Vec::<String>::new());
    // unless the term turns it off
    let doc = format!(
        r#"{{"@context": {{{sh}, "@language": "en", "q": {{"@id": "sh:select", "@language": null}}}}, "@id": "urn:s", "q": "{BAD_QUERY}"}}"#
    );
    assert_eq!(queries(&doc), strs(&["unbound-variable@?bad"]));
    // @id and @vocab coercions make IRIs, and other datatypes typed literals
    for ty in ["@id", "@vocab", "http://x/dt"] {
        let doc = format!(
            r#"{{"@context": {{"q": {{"@id": "http://www.w3.org/ns/shacl#select", "@type": "{ty}"}}}}, "@id": "urn:s", "q": "{BAD_QUERY}"}}"#
        );
        assert_eq!(queries(&doc), Vec::<String>::new(), "{ty}");
    }
}

#[test]
fn json_ld_edits_are_checked_by_expansion() {
    // an @nest alias scopes a context that makes `data` a JSON literal: the value object
    // inside is data, and no edit may land in it
    let doc = r#"{"@context": {"n": {"@id": "@nest", "@context": {"data": {"@id": "http://x/data", "@type": "@json"}}}}, "@id": "urn:s", "n": {"data": {"@value": "abc", "@type": "http://www.w3.org/2001/XMLSchema#string"}}}"#;
    let payload = doc.find(r#"{"@value""#).unwrap();
    for d in diags(doc) {
        if let Some(f) = &d.fix {
            assert!(
                f.edits.iter().all(|e| e.end <= payload),
                "{d:?} edits the JSON literal"
            );
        }
    }
    let f = fix(doc, Language::JsonLd, &LintOptions::default()).unwrap();
    assert_eq!(f.text, doc);
    // an ordinary fix still gets through
    let doc = r#"{"@id": "urn:s", "http://x/p": {"@value": "a", "@type": "http://www.w3.org/2001/XMLSchema#string"}}"#;
    assert!(
        diags(doc)
            .iter()
            .any(|d| d.rule == "redundant-datatype" && d.fix.is_some())
    );
}

#[test]
fn queries_follow_scoped_value_contexts() {
    // a type-scoped context turns the default language off: the query is a plain string
    let doc = format!(
        r#"{{"@context": {{"sh": "http://www.w3.org/ns/shacl#", "@language": "en", "S": {{"@id": "http://x/S", "@context": {{"@language": null}}}}}}, "@id": "urn:s", "@type": "S", "sh:select": "{BAD_QUERY}"}}"#
    );
    assert_eq!(queries(&doc), strs(&["unbound-variable@?bad"]));
    // a property-scoped alias of @value
    let doc = format!(
        r#"{{"@context": {{"sh": "http://www.w3.org/ns/shacl#", "q": {{"@id": "sh:select", "@context": {{"v": "@value"}}}}}}, "@id": "urn:s", "q": {{"v": "{BAD_QUERY}"}}}}"#
    );
    assert_eq!(queries(&doc), strs(&["unbound-variable@?bad"]));
}

#[test]
fn a_redefined_term_does_not_keep_its_old_iri() {
    let doc = r#"{"@context": [{"select": "http://www.w3.org/ns/shacl#select"}, {"@vocab": "urn:other:", "select": {}}], "@id": "urn:s", "select": "not a query"}"#;
    assert!(
        diags(doc).iter().all(|d| d.rule != "syntax"),
        "{:?}",
        found(doc)
    );
}

#[test]
fn json_ld_without_an_expansion_has_no_query_findings() {
    // a context by URL cannot be expanded here: the query is skipped, not guessed at
    let doc = format!(
        r#"{{"@context": ["https://example.org/context.jsonld", {{"sh": "http://www.w3.org/ns/shacl#"}}], "@id": "urn:s", "sh:select": "{BAD_QUERY}"}}"#
    );
    assert_eq!(queries(&doc), Vec::<String>::new());
}

#[test]
fn a_query_made_from_a_key_is_not_placed_on_another_string() {
    // a property-valued @index map makes sh:select from the key; a comment repeats the
    // text, and must not get the query's findings
    let q = "SELECT $this { $this p:bad ?o FILTER(?o) }";
    let doc = format!(
        r#"{{"@context": {{"sh": "http://www.w3.org/ns/shacl#", "shapes": {{"@id": "http://x/shapes", "@container": "@index", "@index": "sh:select"}}}}, "@id": "urn:s", "shapes": {{"{q}": {{"@id": "urn:inner"}}}}, "http://www.w3.org/2000/01/rdf-schema#comment": "{q}"}}"#
    );
    let comment = doc.rfind(q).unwrap();
    let inside: Vec<_> = diags(&doc)
        .into_iter()
        .filter(|d| d.start >= comment && d.start < comment + q.len())
        .collect();
    assert!(inside.is_empty(), "{inside:?}");
    // the same comment beside a query that is a value string is still left alone, and the
    // query string itself is linted
    let doc = format!(
        r#"{{"@context": {{"sh": "http://www.w3.org/ns/shacl#"}}, "@id": "urn:s", "sh:select": "{q}"}}"#
    );
    assert!(
        diags(&doc).iter().any(|d| d.rule == "undefined-prefix"),
        "{:?}",
        found(&doc)
    );
}

/// A JSON-LD document of about `bytes` bytes: filler nodes, and `queries` nodes that each
/// hold a query of their own with an undefined prefix.
fn big_shapes(bytes: usize, queries: usize) -> String {
    let mut doc =
        String::from(r#"{"@context": {"sh": "http://www.w3.org/ns/shacl#"}, "@graph": ["#);
    for i in 0..queries {
        doc.push_str(&format!(
            r#"{{"@id": "urn:q{i}", "sh:select": "SELECT $this {{ $this p:p{i} ?o FILTER(?o) }}"}},"#
        ));
    }
    let mut i = 0;
    while doc.len() < bytes {
        doc.push_str(&format!(r#"{{"@id": "urn:f{i}", "http://x/p": "v{i}"}},"#));
        i += 1;
    }
    doc.push_str(r#"{"@id": "urn:end"}]}"#);
    doc
}

#[test]
fn an_expired_deadline_stops_before_json_ld_expansion() {
    let doc = big_shapes(7 << 20, 20);
    let opts = LintOptions {
        deadline: Some(std::time::Instant::now()),
        ..LintOptions::default()
    };
    super::EXPANDED.with(|e| e.set(0));
    assert!(matches!(
        lint(&doc, Language::JsonLd, &opts),
        Err(LintError::Timeout)
    ));
    assert_eq!(super::EXPANDED.with(std::cell::Cell::get), 0);
}

#[test]
fn a_deadline_interrupts_json_ld_expansion_between_quads() {
    let doc = big_shapes(128 << 10, 0);
    let mut callbacks = 0;
    let deadline = Instant::now() + std::time::Duration::from_millis(250);
    let stop = Stop {
        deadline: Some(deadline),
        cancel: None,
    };
    let result = jsonld_stream(&doc, stop, |_| {
        callbacks += 1;
        if callbacks == 1 {
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
    });
    assert!(matches!(result, Err(LintError::Timeout)), "{result:?}");
    // A check only at entry or after the last quad would miss this window.
    assert!((1..=1024).contains(&callbacks), "{callbacks} callbacks");
}

/// A cancel stops an expansion that is under way, without a deadline.
#[test]
fn a_cancel_interrupts_json_ld_expansion_between_quads() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let doc = big_shapes(128 << 10, 0);
    let flag = AtomicBool::new(false);
    let stop = Stop {
        deadline: None,
        cancel: Some(&flag),
    };
    let mut callbacks = 0;
    let result = jsonld_stream(&doc, stop, |_| {
        callbacks += 1;
        flag.store(true, Ordering::Relaxed);
    });
    assert_eq!(result, Err(LintError::Timeout));
    assert!((1..=1024).contains(&callbacks), "{callbacks} callbacks");
}

/// A cancel stops the checks of the fixes before the next edited document is made, also
/// when the budget has no room for its expansion.
#[test]
fn a_cancel_stops_the_fix_checks_that_the_budget_refuses() {
    use std::sync::atomic::AtomicBool;
    // larger than the least budget, so none of its fixes can be checked
    let doc = format!(
        r#"{{"@id": "urn:s", "http://x/p": {{"@value": "{}", "@language": "EN"}}}}"#,
        "a".repeat(2 << 20)
    );
    let quads = jsonld_quads_within(&doc, Stop::default()).unwrap().unwrap();
    let mut found = diags(&doc);
    found.retain(|d| d.fix.is_some());
    assert_eq!(found.len(), 1);
    let run = |found: &mut [Diagnostic], cancelled: bool| {
        let flag = AtomicBool::new(cancelled);
        let stop = Stop {
            deadline: None,
            cancel: Some(&flag),
        };
        jsonld::gate_fixes(&doc, Some(&quads), found, stop, &mut jsonld::Work::new(0))
    };
    let mut refused = found.clone();
    assert_eq!(run(&mut refused, false), Ok(()));
    assert!(refused[0].fix.is_none());
    // applying this edit would panic, so the cancelled run does not make the document
    let edit = &mut found[0].fix.as_mut().unwrap().edits[0];
    (edit.start, edit.end) = (doc.len() + 1, doc.len() + 1);
    assert_eq!(run(&mut found, true), Err(LintError::Timeout));
}

/// With no deadline, linting expands the document once and then only as much as the
/// probes' work budget lets it. Expansion is the costly step, so counting its bytes
/// bounds the lint's work on any host, where a wall-clock bound fails on a loaded one.
#[test]
fn probes_without_a_deadline_stay_within_their_work_budget() {
    // as in the browser: no deadline, many queries, a large document
    let doc = big_shapes(2 << 20, 100);
    jsonld::PROBED.with(|p| p.set(0));
    super::EXPANDED.with(|e| e.set(0));
    let d = diags(&doc);
    let probed = jsonld::PROBED.with(std::cell::Cell::get);
    let expanded = super::EXPANDED.with(std::cell::Cell::get);
    assert!(probed <= 4 * doc.len(), "{probed} of {}", doc.len());
    assert!(probed > 0);
    // the document is expanded once, and every other expansion is a probe or fix check
    // that the budget allowed
    assert_eq!(
        expanded,
        doc.len() + probed,
        "{expanded} expanded, {probed} probed, of {}",
        doc.len()
    );
    // the queries that were probed are linted, the rest are skipped
    let found = d.iter().filter(|d| d.rule == "undefined-prefix").count();
    assert!(found <= 100, "{found}");
    // a small document has room for all of its probes
    let doc = big_shapes(0, 5);
    let found = diags(&doc)
        .iter()
        .filter(|d| d.rule == "undefined-prefix")
        .count();
    assert_eq!(found, 5);
}

#[test]
fn a_probe_skips_expansion_when_the_remaining_time_is_too_short() {
    let doc = big_shapes(7 << 20, 1);
    let at = doc.find("SELECT").unwrap() - 1;
    let end = at + doc[at + 1..].find('"').unwrap() + 2;
    let s = jsonld::Str {
        value: doc[at + 1..end - 1].to_string(),
        start: at,
        end,
    };
    let quads = jsonld_quads_within(&doc, Stop::default()).unwrap().unwrap();
    let target = quads
        .iter()
        .find(|q| q.predicate.as_str() == "http://www.w3.org/ns/shacl#select")
        .unwrap()
        .clone();
    let mut base = jsonld::Baseline::new(&quads).unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_millis(25);
    let stop = Stop {
        deadline: Some(end),
        cancel: None,
    };
    let mut work = jsonld::Work::new(doc.len());
    // An expansion costing 50 ms cannot fit in at most 25 ms. The decision
    // must happen before the probe spends work or starts a parser.
    work.expansion_takes(std::time::Duration::from_millis(50), end);
    jsonld::PROBED.with(|p| p.set(0));
    super::EXPANDED.with(|e| e.set(0));
    let r = jsonld::probe(&doc, &s, &target, &mut base, 1, stop, &mut work);
    assert!(matches!(r, Ok(false)), "{r:?}");
    assert_eq!(jsonld::PROBED.with(std::cell::Cell::get), 0);
    assert_eq!(super::EXPANDED.with(std::cell::Cell::get), 0);
}

#[test]
fn json_ld_over_the_probe_limit_gets_no_queries_and_no_fixes() {
    let mut doc = big_shapes(jsonld::PROBE_LIMIT + 1, 1);
    // a fixable finding at the start
    doc.insert_str(
        1,
        r#""@id": "urn:t", "http://x/p": {"@value": "a", "@language": "EN"}, "#,
    );
    let d = diags(&doc);
    assert!(d.iter().all(|d| d.rule != "undefined-prefix"));
    let tag: Vec<_> = d.iter().filter(|d| d.rule == "language-tag-case").collect();
    assert_eq!(tag.len(), 1);
    assert!(tag[0].fix.is_none());
}

#[test]
fn a_probe_that_changes_another_quad_proves_nothing() {
    // the reviewer's case: the only value string with the indexed query's text is the
    // context's mapping of `q`, and probing it moves the indexed quad to another predicate,
    // while a literal that looks like a probe marker is already there
    let doc = r#"{"@context": {"q": "http://www.w3.org/ns/shacl#select", "m": {"@id": "http://x/m", "@container": "@index", "@index": "q"}}, "@id": "urn:s", "m": {"http://www.w3.org/ns/shacl#select": {"@id": "urn:inner"}}, "http://www.w3.org/ns/shacl#select": "urn:x-sparkles-lint-probe:\u0031"}"#;
    let at = doc
        .find(r#""http://www.w3.org/ns/shacl#select", "m""#)
        .unwrap();
    let mapping = at..at + r#""http://www.w3.org/ns/shacl#select""#.len();
    let inside: Vec<_> = diags(doc)
        .into_iter()
        .filter(|d| mapping.contains(&d.start))
        .collect();
    assert!(inside.is_empty(), "{inside:?}");
    // a marker written into the document is never the probe's
    let doc = r#"{"@id": "urn:s", "http://www.w3.org/ns/shacl#select": "SELECT $this { $this p:p ?o FILTER(?o) }", "http://x/c": "urn:x-sparkles-lint-probe-0-1"}"#;
    assert_eq!(
        diags(doc)
            .iter()
            .filter(|d| d.rule == "undefined-prefix")
            .count(),
        1
    );
}

#[test]
fn queries_of_anonymous_nodes_are_probed() {
    // the parser names anonymous nodes afresh in each expansion, and the probe still
    // proves the query's string
    let doc = r#"{"@id": "urn:s", "http://www.w3.org/ns/shacl#sparql": [{"http://www.w3.org/ns/shacl#select": "SELECT $this { $this p:p ?o }"}, {"http://www.w3.org/ns/shacl#select": "SELECT $this { $this q:q ?o }", "http://x/l": {"@list": [1, {"@id": "_:b"}]}}]}"#;
    assert_eq!(
        diags(doc)
            .iter()
            .filter(|d| d.rule == "undefined-prefix")
            .count(),
        2
    );
}
