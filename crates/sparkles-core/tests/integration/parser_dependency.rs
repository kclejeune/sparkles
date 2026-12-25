//! The local parser's safety and registration APIs survive dependency refreshes.

use oxrdf::NamedNode;
use spargebra::SparqlParser;
use std::collections::HashSet;
use std::sync::Arc;

#[test]
fn query_and_update_nesting_are_rejected_before_recursive_parsing() {
    let nested = format!("{}?s <urn:p> ?o{}", "{".repeat(300), "}".repeat(300));
    for result in [
        SparqlParser::new()
            .parse_query(&format!("SELECT * WHERE {nested}"))
            .map(|_| ()),
        SparqlParser::new()
            .parse_update(&format!("DELETE WHERE {nested}"))
            .map(|_| ()),
    ] {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("nested deeper than"), "{error}");
    }
}

#[test]
fn long_expression_chains_are_rejected_before_building_recursive_algebra() {
    let expression = std::iter::repeat_n("true", 2000)
        .collect::<Vec<_>>()
        .join(" || ");
    let error = SparqlParser::new()
        .parse_query(&format!("SELECT * {{ FILTER({expression}) }}"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("nested deeper than"), "{error}");
}

#[test]
fn shared_aggregate_registration_preserves_existing_names_when_extended() {
    let names = Arc::new(HashSet::from([NamedNode::new_unchecked("urn:shared")]));
    let parser = SparqlParser::new().with_custom_aggregate_functions(&names);
    let extended = parser
        .clone()
        .with_custom_aggregate_function(NamedNode::new_unchecked("urn:extra"));
    for name in ["urn:shared", "urn:extra"] {
        assert!(
            extended
                .clone()
                .parse_query(&format!(
                    "SELECT (<{name}>(DISTINCT ?x) AS ?v) {{ VALUES ?x {{1}} }}"
                ))
                .is_ok()
        );
    }
    assert!(
        parser
            .parse_query("SELECT (<urn:shared>(DISTINCT ?x) AS ?v) { VALUES ?x {1} }")
            .is_ok()
    );
    assert_eq!(names.len(), 1);
}

/// The text of `expression` as the parser reads it and `Display` writes it back.
fn reformatted(expression: &str) -> (spargebra::Query, String) {
    let query = SparqlParser::new()
        .parse_query(&format!(
            "SELECT * {{ ?s <urn:p> ?a, ?b, ?c FILTER({expression}) }}"
        ))
        .unwrap_or_else(|e| panic!("{expression}: {e}"));
    let text = query.to_string();
    (query, text)
}

#[test]
fn displayed_expressions_parse_back_to_the_same_algebra() {
    let mut expressions: Vec<String> = [
        "-(-?a)",
        "+(-?a)",
        "-(!?a)",
        "-(+?a)",
        "!(-?a)",
        "!!?a",
        "!(?a + ?b)",
        "!(?a = ?b)",
        "-(?a + ?b)",
        "-(?a * ?b)",
        "-?a * ?b",
        "-(?a) - -?b",
        "?a - (-1)",
        "-(-1)",
        "(?a + ?b) IN (?a * (?b + ?c), -(?a - ?b))",
        "(?a + ?b) * ?c = ?a - (?b - ?c)",
        "(?a = ?b) + ?c",
        "(?a || ?b) * ?c",
        "(?a && ?b) || !(?a || ?b)",
        "-(ABS(?a - (?b - ?c)))",
        "!EXISTS { ?s ?p ?o }",
        "!(NOT EXISTS { ?s ?p ?o })",
        "IF(?a, (?a + ?b) * ?c, -(?a / ?b)) + 1",
    ]
    .map(String::from)
    .into();
    // every way to nest two arithmetic operators
    for f in ["+", "-", "*", "/"] {
        for g in ["+", "-", "*", "/"] {
            expressions.push(format!("(?a {f} ?b) {g} ?c"));
            expressions.push(format!("?a {f} (?b {g} ?c)"));
            expressions.push(format!("(?a {f} ?b) {g} (?c {f} ?a)"));
        }
    }
    for expression in expressions {
        let (query, text) = reformatted(&expression);
        let again = SparqlParser::new()
            .parse_query(&text)
            .unwrap_or_else(|e| panic!("{expression} was written as {text}: {e}"));
        assert_eq!(query, again, "{expression} was written as {text}");
    }
}

/// SPARQL 1.1 takes only a `PrimaryExpression` after `!` and a sign, so an endpoint may
/// refuse `!-?a` and `!!?a`, which this parser reads.
#[test]
fn displayed_unary_operands_follow_the_sparql_1_1_grammar() {
    for (expression, written) in [
        ("!(-?a)", "!(-?a)"),
        ("!-?a", "!(-?a)"),
        ("!(!?a)", "!(!?a)"),
        ("!!?a", "!(!?a)"),
        ("-(!?a)", "-(!?a)"),
        ("-(-?a)", "-(-?a)"),
        ("!?a", "!?a"),
        ("!BOUND(?a)", "!BOUND(?a)"),
        ("!(?a + ?b)", "!(?a + ?b)"),
        ("!(?a = ?b)", "!(?a = ?b)"),
    ] {
        let (_, text) = reformatted(expression);
        assert!(
            text.contains(&format!("FILTER({written})")),
            "{expression}: {text}"
        );
    }
}

/// A remote endpoint may refuse deep brackets, as Sparkles does, so a chain that needs no
/// parentheses gets none.
#[test]
fn displayed_arithmetic_chains_stay_flat() {
    for chain in [
        "?a + ?b - ?c + ?a",
        "?a * ?b / ?c * ?a",
        "?a * ?b + ?b / ?c",
    ] {
        let (_, text) = reformatted(chain);
        assert!(text.contains(&format!("FILTER({chain})")), "{text}");
    }
}
