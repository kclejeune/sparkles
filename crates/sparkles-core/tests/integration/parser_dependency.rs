//! The local parser's safety and registration APIs survive dependency refreshes.

use oxrdf::NamedNode;
use spargebra::{GraphUpdateOperation, SparqlParser};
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

/// Whether two operations are the same. The text of a WHERE clause is a `SELECT *`, so the
/// pattern that is read back may have a projection around it.
fn same_operation(a: &GraphUpdateOperation, b: &GraphUpdateOperation) -> bool {
    use spargebra::algebra::GraphPattern;
    let (
        GraphUpdateOperation::DeleteInsert {
            delete,
            insert,
            using,
            pattern,
        },
        GraphUpdateOperation::DeleteInsert {
            delete: d,
            insert: i,
            using: u,
            pattern: p,
        },
    ) = (a, b)
    else {
        return a == b;
    };
    let same_pattern =
        p == pattern || matches!(&**p, GraphPattern::Project { inner, .. } if **inner == **pattern);
    (delete, insert, using) == (d, i, u) && same_pattern
}

/// The text of a parsed update parses back to the same operations.
#[test]
fn update_text_parses_back_to_the_same_update() {
    let parse = |text: &str| {
        SparqlParser::new()
            .parse_update(text)
            .unwrap_or_else(|e| panic!("{e}\n{text}"))
    };
    let check = |text: &str| {
        let update = parse(text);
        let shown = update.to_string();
        let again = parse(&shown);
        assert!(
            update.operations.len() == again.operations.len()
                && update
                    .operations
                    .iter()
                    .zip(&again.operations)
                    .all(|(a, b)| same_operation(a, b)),
            "{text}\n{shown}\n{update:?}\n{again:?}"
        );
    };
    let clauses = [
        "DELETE {}",
        "INSERT {}",
        "DELETE {} INSERT {}",
        "DELETE { ?s ?p ?o }",
        "INSERT { ?s ?p ?o }",
        "DELETE { ?s ?p ?o } INSERT {}",
        "DELETE {} INSERT { ?s ?p ?o }",
        "DELETE { ?s ?p ?o . GRAPH ?x { ?s ?p ?o } } INSERT { GRAPH <urn:h> { ?s ?p ?o } ?o ?p _:b }",
    ];
    let datasets = [
        "",
        "USING <urn:u>",
        "USING NAMED <urn:n>",
        "USING <urn:u> USING <urn:v> USING NAMED <urn:n>",
    ];
    let patterns = [
        "{}",
        "{ ?s ?p ?o }",
        "{ GRAPH ?x { ?s ?p ?o } }",
        "{ ?s ?p ?o OPTIONAL { ?s <urn:q> ?x } FILTER(?o > 1) }",
        "{ SELECT ?s ?p ?o ?x { ?s ?p ?o BIND(1 AS ?x) } LIMIT 3 }",
    ];
    for with in ["", "WITH <urn:g>"] {
        for clause in clauses {
            for dataset in datasets {
                for pattern in patterns {
                    check(&format!("{with} {clause} {dataset} WHERE {pattern}"));
                }
            }
        }
    }
    for text in [
        "DELETE WHERE { ?s ?p ?o . GRAPH <urn:g> { ?s ?p ?x } }",
        "INSERT DATA { <urn:a> <urn:b> 1 . GRAPH <urn:g> { <urn:a> <urn:b> _:c } }",
        "DELETE DATA { <urn:a> <urn:b> \"x\"@en . GRAPH <urn:g> { <urn:a> <urn:b> <urn:c> } }",
        "LOAD SILENT <urn:a> INTO GRAPH <urn:g> ; LOAD <urn:a>",
        "CLEAR SILENT GRAPH <urn:g> ; CLEAR DEFAULT ; DROP NAMED ; DROP SILENT ALL",
        "CREATE SILENT GRAPH <urn:g> ; CREATE GRAPH <urn:h>",
        "COPY <urn:a> TO <urn:b> ; MOVE DEFAULT TO <urn:b> ; ADD <urn:a> TO DEFAULT",
    ] {
        check(text);
    }
}

/// `WITH` leaves the named graphs as they are, and `USING` hides them.
#[test]
fn with_is_written_as_with() {
    let update = SparqlParser::new()
        .parse_update("WITH <urn:g> DELETE { ?s ?p ?o } WHERE { GRAPH ?x { ?s ?p ?o } }")
        .unwrap();
    let shown = update.to_string();
    let again = SparqlParser::new().parse_update(&shown).unwrap();
    assert!(
        same_operation(&update.operations[0], &again.operations[0]),
        "{shown}"
    );
    assert!(!shown.contains("USING"), "{shown}");
}

/// `WITH` would move a quad of the default graph, so a dataset built by hand that has one
/// keeps `USING`.
#[test]
fn a_default_graph_quad_is_never_written_under_with() {
    let mut update = SparqlParser::new()
        .parse_update("INSERT { <urn:a> <urn:b> 1 } WHERE {}")
        .unwrap();
    let GraphUpdateOperation::DeleteInsert { using, .. } = &mut update.operations[0] else {
        panic!("a DELETE/INSERT");
    };
    *using = Some(spargebra::algebra::QueryDataset {
        default: vec![NamedNode::new_unchecked("urn:g")],
        named: None,
    });
    let shown = update.to_string();
    assert!(!shown.contains("WITH"), "{shown}");
    assert!(shown.contains("USING <urn:g>"), "{shown}");
}
