use super::*;
use crate::ir::{Ir, PairKindInfo, SeId};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};

const EX: &str = "http://ex.org/";

fn ex(s: &str) -> String {
    format!("{EX}{s}")
}

fn iri(s: &str) -> Term {
    NamedNode::new_unchecked(ex(s)).into()
}

fn schema_prefixes() -> PrefixMap {
    vec![
        ("ex".into(), EX.into()),
        ("xsd".into(), "http://www.w3.org/2001/XMLSchema#".into()),
    ]
}

fn assoc(node: NodeSelector, shape: ShapeLabel) -> Association {
    Association { node, shape }
}

fn person() -> ShapeLabel {
    ShapeLabel::Iri(ex("Person"))
}

fn term(t: impl Into<Term>) -> NodeSelector {
    NodeSelector::Term(t.into())
}

#[test]
fn compact_syntax() {
    let text = r#"
            PREFIX ex: <http://ex.org/>
            # a comment
            {FOCUS a ex:Person}@ex:Person,
            ex:alice@ex:Person
            "42"^^xsd:integer@<http://ex.org/Answer>,
            _:b1f@START.
            "chat"@fr@ex:Word , "x"@ex:Word "y"@start {_ ex:knows FOCUS}@ex:Person
            {ex:bob ex:knows focus}@ex:Person {FOCUS ex:age _}@ex:Person
            <alice> @ <Person> 1.5@ex:N -2@ex:N 1e3@ex:N true@ex:B .
        "#;
    let m = parse(text, &schema_prefixes(), Some("http://ex.org/")).unwrap();
    let word = || ShapeLabel::Iri(ex("Word"));
    let n = || ShapeLabel::Iri(ex("N"));
    let knows = NamedNode::new_unchecked(ex("knows"));
    let typed = |l: &str, dt: oxrdf::NamedNodeRef<'_>| term(Literal::new_typed_literal(l, dt));
    let expected = vec![
        assoc(
            NodeSelector::Focus {
                subject: None,
                predicate: rdf::TYPE.into_owned(),
                object: Some(iri("Person")),
                focus_is_subject: true,
            },
            person(),
        ),
        assoc(term(iri("alice")), person()),
        assoc(typed("42", xsd::INTEGER), ShapeLabel::Iri(ex("Answer"))),
        assoc(term(BlankNode::new_unchecked("b1f")), ShapeLabel::Start),
        assoc(
            term(Literal::new_language_tagged_literal("chat", "fr").unwrap()),
            word(),
        ),
        assoc(term(Literal::new_simple_literal("x")), word()),
        assoc(term(Literal::new_simple_literal("y")), ShapeLabel::Start),
        assoc(
            NodeSelector::Focus {
                subject: None,
                predicate: knows.clone(),
                object: None,
                focus_is_subject: false,
            },
            person(),
        ),
        assoc(
            NodeSelector::Focus {
                subject: Some(iri("bob")),
                predicate: knows,
                object: None,
                focus_is_subject: false,
            },
            person(),
        ),
        assoc(
            NodeSelector::Focus {
                subject: None,
                predicate: NamedNode::new_unchecked(ex("age")),
                object: None,
                focus_is_subject: true,
            },
            person(),
        ),
        assoc(term(iri("alice")), person()),
        assoc(typed("1.5", xsd::DECIMAL), n()),
        assoc(typed("-2", xsd::INTEGER), n()),
        assoc(typed("1e3", xsd::DOUBLE), n()),
        assoc(term(Literal::from(true)), ShapeLabel::Iri(ex("B"))),
    ];
    assert_eq!(m.0.len(), expected.len(), "{:#?}", m.0);
    for (a, b) in m.0.iter().zip(&expected) {
        assert_eq!(a, b);
    }
}

#[test]
fn the_benchmark_map() {
    let m = parse(include_str!("../examples/bench.smap"), &vec![], None).unwrap();
    assert_eq!(m.0.len(), 8);
    assert!(m.0.iter().all(|a| matches!(
        &a.shape,
        ShapeLabel::Iri(i) if i.starts_with("http://example.org/")
    )));
}

#[test]
fn directives_and_prefixes() {
    // without directives the schema's prefixes apply; directives add to them
    let m = parse("ex:a@ex:S", &schema_prefixes(), None).unwrap();
    assert_eq!(m.0[0].node, term(iri("a")));
    let m = parse(
        "BASE <http://b.org/> PREFIX ex: <http://other.org/> ex:a@<S> \"1\"^^xsd:int@<S>",
        &schema_prefixes(),
        None,
    )
    .unwrap();
    assert_eq!(
        m.0[0],
        assoc(
            term(NamedNode::new_unchecked("http://other.org/a")),
            ShapeLabel::Iri("http://b.org/S".into())
        )
    );
    assert_eq!(m.0.len(), 2);
    let m = parse("@prefix p: <http://p.org/> . p:x@p:S", &vec![], None).unwrap();
    assert_eq!(m.0[0].shape, ShapeLabel::Iri("http://p.org/S".into()));
    let m = parse(
        "SPARQL '''SELECT ?focus { ?focus a ?c }'''@START",
        &vec![],
        None,
    )
    .unwrap();
    assert_eq!(
        m.0[0].node,
        NodeSelector::Sparql("SELECT ?focus { ?focus a ?c }".into())
    );
}

#[test]
fn syntax_errors_have_positions() {
    let err = |t: &str| parse(t, &schema_prefixes(), None).unwrap_err();
    let e = err("ex:a@ex:S\n  nope:x@ex:S");
    assert_eq!((e.line, e.column), (2, 3), "{e}");
    assert!(e.message.contains("undefined prefix 'nope:'"), "{e}");
    let e = err("ex:a ex:S");
    assert_eq!((e.line, e.column), (1, 6), "{e}");
    assert!(e.message.contains("expected '@'"), "{e}");
    let e = err("{FOCUS a ex:S @ex:S");
    assert!(e.message.contains("'}'"), "{e}");
    assert!(err("").message.contains("expected a shape association"));
    assert!(err("{ex:a ex:p ex:b}@ex:S").message.contains("FOCUS"));
    assert!(err("<a>@ex:S").message.contains("invalid IRI"));
    assert!(err("\"abc@ex:S").message.contains("unterminated string"));
}

#[test]
fn json_maps() {
    let m = from_json(
        r#"[{"node": "http://ex.org/a", "shape": "http://ex.org/S"},
                {"nodeSelector": "<http://ex.org/b>", "shapeLabel": "START"},
                {"node": "{FOCUS <http://ex.org/p> _}", "shape": "<http://ex.org/S>",
                 "status": "conformant"},
                {"node": "\"chat\"@fr", "shape": "_:s"},
                {"node": "\"x\"", "shape": "http://ex.org/S"}]"#,
    )
    .unwrap();
    let s = || ShapeLabel::Iri(ex("S"));
    assert_eq!(m.0[0], assoc(term(iri("a")), s()));
    assert_eq!(m.0[1], assoc(term(iri("b")), ShapeLabel::Start));
    assert!(matches!(
        m.0[2].node,
        NodeSelector::Focus {
            focus_is_subject: true,
            object: None,
            ..
        }
    ));
    assert_eq!(m.0[2].shape, s());
    assert_eq!(
        m.0[3],
        assoc(
            term(Literal::new_language_tagged_literal("chat", "fr").unwrap()),
            ShapeLabel::BNode("s".into())
        )
    );
    assert_eq!(m.0[4].node, term(Literal::new_simple_literal("x")));
    let dup = from_json(
        r#"[{"node": "http://ex.org/a", "shape": "http://ex.org/S"},
                {"node": "<http://ex.org/a>", "shape": "<http://ex.org/S>"}]"#,
    )
    .unwrap_err();
    assert!(dup.message.contains("association 2: duplicate"), "{dup}");
    assert!(from_json("{}").is_err());
    let e = from_json(r#"[{"node": "http://ex.org/a"}]"#).unwrap_err();
    assert!(e.message.contains("shape"), "{e}");
    let e = from_json("[\n{").unwrap_err();
    assert_eq!(e.line, 2);
}

/// A schema that declares ex:Person and ex:Org, with or without a start shape.
fn schema(start: bool) -> CompiledSchema {
    let mut ir = Ir::default();
    for (i, l) in ["Person", "Org"].iter().enumerate() {
        ir.pairs.push(PairKindInfo {
            se: SeId(0),
            label: Some(crate::Label::Iri(ex(l))),
            stratum: 0,
        });
        ir.labels.insert(ex(l), PairKind(i as u32));
    }
    ir.start = start.then_some(PairKind(0));
    CompiledSchema::from_ir(ir, schema_prefixes(), None)
}

fn store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    let trig = r#"
            @prefix ex: <http://ex.org/> .
            ex:alice a ex:Person ; ex:knows ex:bob .
            ex:bob a ex:Person ; ex:knows ex:alice, ex:carol .
            ex:acme a ex:Org .
            ex:g1 { ex:carol a ex:Person ; ex:knows ex:dave . }
        "#;
    s.load(&[Source::from_bytes(
        trig.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    s
}

#[test]
fn focus_scan_admits_base_workspace_before_the_first_association() {
    use sparkles_core::Error;
    use sparkles_core::error::BudgetKind;
    use sparkles_core::sparql::QueryOptions;
    use std::fmt::Write;

    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path(), StoreOptions::default()).unwrap();
    let mut text = String::new();
    for id in 0..4096 {
        writeln!(
            text,
            "<http://ex.org/n{id:04}> <http://ex.org/knows> <urn:o> ."
        )
        .unwrap();
    }
    store
        .load(&[Source::from_bytes(
            text.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    store.compact().unwrap();
    let snap = store.snapshot();
    let data = DataGraph::new(snap, None, &[], &[]).unwrap();
    let schema = schema(false);
    let map = ShapeMap::parse(
        "{ FOCUS ex:knows _ }@ex:Person",
        schema.prefixes(),
        schema.base(),
    )
    .unwrap();
    let limit = 64 << 10;
    let opts = ValidateOptions {
        max_results: Some(0),
        selector_query: Some(QueryOptions {
            max_memory_bytes: Some(limit),
            ..Default::default()
        }),
        ..Default::default()
    };
    // The root and a selected term fit. The scan's decode workspace must be
    // refused before the first row could hit the association limit.
    let root = output_root(&data.snap, &opts, None).unwrap();
    let first = data.snap.lookup_iri("http://ex.org/n0000").unwrap();
    assert!(root.term(first).unwrap().is_some());
    let error = expand_in(&map, &data, &schema, &opts, None, &root, None).unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<Error>(),
            Some(Error::BudgetExceeded(budget)) if budget.kind == BudgetKind::Memory
                && budget.limit == limit && budget.requested == limit + 1
        ),
        "expected scan workspace refusal before the first association, got {error:?}"
    );

    let opts = ValidateOptions {
        max_results: Some(1),
        ..Default::default()
    };
    let limited = expand(&map, &data, &schema, &opts, None);
    assert!(matches!(
        limited
            .err()
            .and_then(|e| e.downcast::<crate::TooManyResults>().ok()),
        Some(crate::TooManyResults { limit: 1 })
    ));
    let opts = ValidateOptions::default();
    let root = output_root(&data.snap, &opts, None).unwrap();
    let report = sparkles_core::validation::ReportBytes::new(0);
    let limited = expand_in(&map, &data, &schema, &opts, None, &root, Some(&report));
    assert!(matches!(
        limited.err().and_then(|e| e.downcast::<Error>().ok()),
        Some(Error::BudgetExceeded(budget)) if budget.kind == BudgetKind::Memory
            && budget.limit == 0
    ));
}

fn names(entries: &[FixedEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|e| match e.node.as_term() {
            Term::NamedNode(n) => n.as_str().trim_start_matches(EX).to_string(),
            t => t.to_string(),
        })
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

/// `focus_map`: each selector checked for the given nodes alone (spec U07 §11.3).
#[test]
fn focus_map_checks_each_node() {
    let store = store();
    let snap = store.snapshot();
    let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let map = parse(
        "{FOCUS a ex:Person}@ex:Person, ex:acme@ex:Org, {ex:bob ex:knows FOCUS}@ex:Knows,
             {_ ex:knows FOCUS}@START, {FOCUS ex:knows _}@ex:Knower, {FOCUS a ex:Person}@ex:Person",
        &schema_prefixes(),
        None,
    )
    .unwrap();
    let pairs = |nodes: &[Term]| -> Vec<(String, String)> {
        focus_map(&map, nodes, &data)
            .unwrap()
            .0
            .into_iter()
            .map(|a| {
                let NodeSelector::Term(Term::NamedNode(n)) = a.node else {
                    panic!("{a:?}")
                };
                let shape = match a.shape {
                    ShapeLabel::Iri(i) => i.trim_start_matches(EX).to_string(),
                    l => format!("{l:?}"),
                };
                (n.as_str().trim_start_matches(EX).to_string(), shape)
            })
            .collect()
    };
    let p = |a: &str, b: &str| (a.to_string(), b.to_string());
    // carol is in ex:g1, outside the default graph, but bob knows her there
    assert_eq!(
        pairs(&[iri("alice"), iri("carol"), iri("acme"), iri("nobody")]),
        vec![
            p("alice", "Person"),
            p("alice", "Knows"),
            p("alice", "Start"),
            p("alice", "Knower"),
            p("carol", "Knows"),
            p("carol", "Start"),
            p("acme", "Org"),
        ]
    );
    // a node given twice appears once per shape
    assert_eq!(pairs(&[iri("acme"), iri("acme")]), vec![p("acme", "Org")]);
    // SPARQL selectors are left out
    let sparql = parse(
        "SPARQL 'SELECT ?x { ?x ?p ?o }'@ex:S",
        &schema_prefixes(),
        None,
    )
    .unwrap();
    assert!(
        focus_map(&sparql, &[iri("alice")], &data)
            .unwrap()
            .0
            .is_empty()
    );
}

#[test]
fn expansion() {
    let store = store();
    let snap = store.snapshot();
    let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let schema = schema(true);
    let map = parse(
        "{FOCUS a ex:Person}@ex:Person, ex:alice@ex:Person, ex:nobody@ex:Org,
             {ex:bob ex:knows FOCUS}@ex:Person, {_ ex:knows FOCUS}@START,
             {FOCUS ex:knows _}@ex:Person, {FOCUS ex:absent _}@ex:Person, _:x@ex:Org",
        &schema_prefixes(),
        None,
    )
    .unwrap();
    let (fixed, warnings) = expand(&map, &data, &schema, &Default::default(), None).unwrap();
    let n = names(&fixed);
    // {FOCUS a ex:Person} in the default graph; ex:alice again is a duplicate
    assert_eq!(sorted(n[..2].to_vec()), ["alice", "bob"]);
    assert_eq!(n[2], "nobody");
    assert_eq!(fixed[2].shape, ShapeLabel::Iri(ex("Org")));
    // {ex:bob ex:knows FOCUS}: alice is there already, carol is new
    assert_eq!(n[3], "carol");
    // {_ ex:knows FOCUS}@START: alice, bob, carol (dave is in another graph);
    // {FOCUS ex:knows _}@ex:Person adds nothing new
    assert_eq!(sorted(n[4..].to_vec()), ["alice", "bob", "carol"]);
    assert!(fixed[4..].iter().all(|e| e.shape == ShapeLabel::Start));
    assert!(fixed[4..].iter().all(|e| e.kind == PairKind(0)));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("_:x"), "{warnings:?}");
    // the absent node has no id; the others do
    assert_eq!((fixed[2].id, fixed[2].kind), (None, PairKind(1)));
    assert!(
        fixed
            .iter()
            .filter(|e| e.node.as_term() != &iri("nobody"))
            .all(|e| e.id.is_some())
    );

    // over a named graph, and the union of all graphs
    let g1 = DataGraph::new(snap.clone(), Some(&ex("g1")), &[], &[]).unwrap();
    let map = parse("{FOCUS a ex:Person}@ex:Person", &schema_prefixes(), None).unwrap();
    let (fixed, _) = expand(&map, &g1, &schema, &Default::default(), None).unwrap();
    assert_eq!(names(&fixed), ["carol"]);
    let all = DataGraph::new(snap.clone(), Some("urn:x-arq:UnionGraph"), &[], &[]).unwrap();
    let (fixed, _) = expand(&map, &all, &schema, &Default::default(), None).unwrap();
    assert_eq!(sorted(names(&fixed)), ["alice", "bob", "carol"]);
    let map = parse("{_ ex:knows FOCUS}@ex:Person", &schema_prefixes(), None).unwrap();
    let (fixed, _) = expand(&map, &g1, &schema, &Default::default(), None).unwrap();
    assert_eq!(names(&fixed), ["dave"]);
}

#[test]
fn stored_blank_nodes_by_label() {
    let store = store();
    let mut txn = store.write();
    let b = txn.new_bnode();
    let p = txn.intern(&iri("knows")).unwrap();
    let alice = txn.intern(&iri("alice")).unwrap();
    txn.insert([b, p, alice, Id::DEFAULT_GRAPH]).unwrap();
    txn.commit().unwrap();
    let snap = store.snapshot();
    let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let label = sparkles_core::store::bnode_for(b);
    let text = format!("_:{}@ex:Person", label.as_str());
    let map = parse(&text, &schema_prefixes(), None).unwrap();
    let (fixed, warnings) = expand(&map, &data, &schema(false), &Default::default(), None).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(fixed[0].id, Some(b));
    // a focus pattern finds the blank node too
    let map = parse(
        "{FOCUS ex:knows ex:alice}@ex:Person",
        &schema_prefixes(),
        None,
    )
    .unwrap();
    let (fixed, _) = expand(&map, &data, &schema(false), &Default::default(), None).unwrap();
    assert!(fixed.iter().any(|e| e.id == Some(b)), "{fixed:?}");
}

#[test]
fn labels_must_be_defined() {
    let store = store();
    let snap = store.snapshot();
    let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let err = |m: &str, start: bool| {
        let map = parse(m, &schema_prefixes(), None).unwrap();
        expand(&map, &data, &schema(start), &Default::default(), None)
            .unwrap_err()
            .downcast::<SchemaError>()
            .unwrap()
            .message
    };
    assert!(err("ex:a@ex:Nope", true).contains("<http://ex.org/Nope>"));
    assert!(err("ex:a@START", false).contains("no start shape"));
    let sparql = err("SPARQL 'SELECT ?focus {}'@ex:Nope", true);
    assert!(sparql.contains("Nope"), "{sparql}");
    // a label is checked even when its selector selects nothing
    assert!(err("{FOCUS ex:absent _}@ex:Nope", true).contains("Nope"));
}

#[test]
fn sparql_selectors_are_checked_when_parsed() {
    let err = |t: &str| parse(t, &schema_prefixes(), None).unwrap_err();
    let e = err("ex:a@ex:S,\n  SPARQL 'ASK {}'@ex:S");
    assert_eq!((e.line, e.column), (2, 3), "{e}");
    assert!(e.message.contains("SELECT query"), "{e}");
    let e = err("SPARQL 'SELECT * {}'@ex:S");
    assert!(e.message.contains("projects no variable"), "{e}");
    let e = err("SPARQL 'SELECT ?x { SERVICE <http://ex.org/sparql> { ?x ?p ?o } }'@ex:S");
    assert!(e.message.contains("SERVICE"), "{e}");
    // the query does not see the map's or the schema's prefixes
    let e = err("PREFIX ex: <http://ex.org/> SPARQL 'SELECT ?x { ?x a ex:Person }'@ex:S");
    assert!(e.message.contains("invalid SPARQL selector query"), "{e}");
    assert_eq!((e.line, e.column), (1, 29), "{e}");
    let e = err("SPARQL 'SELECT ?x { ?x a '@ex:S");
    assert!(e.message.contains("invalid SPARQL selector query"), "{e}");
    // the JSON form too
    let e = from_json(r#"[{"node": "SPARQL 'ASK {}'", "shape": "http://ex.org/S"}]"#).unwrap_err();
    assert!(e.message.contains("association 1"), "{e}");
    let m = from_json(
        r#"[{"node": "SPARQL \"\"\"SELECT ?x { ?x ?p ?o }\"\"\"", "shape": "http://ex.org/S"}]"#,
    )
    .unwrap();
    assert_eq!(
        m.0[0].node,
        NodeSelector::Sparql("SELECT ?x { ?x ?p ?o }".into())
    );
}

#[test]
fn sparql_selectors() {
    let store = store();
    let snap = store.snapshot();
    let data = DataGraph::new(snap.clone(), None, &[], &[]).unwrap();
    let schema = schema(true);
    let run = |m: &str, data: &DataGraph, opts: &ValidateOptions| {
        let map = parse(m, &schema_prefixes(), None).unwrap();
        expand(&map, data, &schema, opts, None).map(|(f, _)| f)
    };
    let ok = |m: &str, data: &DataGraph| run(m, data, &Default::default()).unwrap();
    let person = "SPARQL '''PREFIX ex: <http://ex.org/>
            SELECT ?focus { ?focus a ex:Person } ORDER BY DESC(?focus)'''@ex:Person";
    // the solutions' order; the default graph only
    let fixed = ok(person, &data);
    assert_eq!(names(&fixed), ["bob", "alice"]);
    assert!(fixed.iter().all(|e| e.id.is_some()));
    // deduplicated with the other selectors, in first-seen order
    let fixed = ok(
        &format!("ex:alice@ex:Person, {person}, ex:acme@ex:Org"),
        &data,
    );
    assert_eq!(names(&fixed), ["alice", "bob", "acme"]);
    // the union of all graphs, and a named graph
    let all = DataGraph::new(snap.clone(), Some("urn:x-arq:UnionGraph"), &[], &[]).unwrap();
    assert_eq!(names(&ok(person, &all)), ["carol", "bob", "alice"]);
    let g1 = DataGraph::new(snap.clone(), Some(&ex("g1")), &[], &[]).unwrap();
    assert_eq!(names(&ok(person, &g1)), ["carol"]);
    let empty = DataGraph::new(
        snap.clone(),
        None,
        &[],
        &[sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI.into()],
    )
    .unwrap();
    assert!(ok(person, &empty).is_empty());
    let constant = "SPARQL 'SELECT ?focus { VALUES ?focus { <http://ex.org/alice> } }'@ex:Person";
    assert_eq!(names(&ok(constant, &empty)), ["alice"]);
    // FROM and GRAPH do not reach past the data graph
    let fixed = ok(
        "SPARQL 'SELECT ?x FROM NAMED <http://ex.org/g1> { GRAPH ?g { ?x ?p ?o } }'@ex:Person",
        &data,
    );
    assert!(fixed.is_empty(), "{fixed:?}");
    // ?focus, else the first projected variable; unbound values are skipped, and
    // values the store does not hold are absent nodes
    let fixed = ok(
        "SPARQL 'SELECT ?y ?focus { VALUES (?y ?focus) { (1 <http://ex.org/alice>) \
             (2 UNDEF) (3 <http://ex.org/new>) } }'@ex:Person",
        &data,
    );
    assert_eq!(names(&fixed), ["alice", "new"]);
    assert!(fixed[0].id.is_some() && fixed[1].id.is_none());
    let fixed = ok(
        "SPARQL 'SELECT ?x ?y { VALUES (?x ?y) { (\"a\" 1) } }'@ex:Person",
        &data,
    );
    assert_eq!(
        fixed[0].node.as_term(),
        &Term::Literal(Literal::new_simple_literal("a"))
    );
    // SELECT * takes the variables in the order they appear
    let fixed = ok(
        "SPARQL 'SELECT * { VALUES (?b ?a) { (<http://ex.org/bob> <http://ex.org/alice>) } }'@ex:Person",
        &data,
    );
    assert_eq!(names(&fixed), ["bob"]);

    // budgets, the timeout and failures
    let opts = ValidateOptions {
        selector_query: Some(sparkles_core::sparql::QueryOptions {
            max_rows: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    };
    let e = run(person, &data, &opts).unwrap_err();
    assert!(
        matches!(
            e.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::BudgetExceeded(_))
        ),
        "{e:#}"
    );
    let map = parse(person, &schema_prefixes(), None).unwrap();
    let past = Some(Instant::now() - std::time::Duration::from_secs(1));
    let e = expand(&map, &data, &schema, &Default::default(), past).unwrap_err();
    assert!(
        matches!(
            e.downcast_ref::<sparkles_core::Error>(),
            Some(sparkles_core::Error::Timeout)
        ),
        "{e:#}"
    );
}
#[test]
fn operation_controls_reach_sparql_selector_checks() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let store = store();
    let data = DataGraph::new(store.snapshot(), None, &[], &[]).unwrap();
    let schema = schema(true);
    let map = parse(
        "SPARQL 'SELECT ?focus { ?focus a <http://ex.org/Person> }'@ex:Person",
        &schema_prefixes(),
        None,
    )
    .unwrap();
    for source in 0..5 {
        let flag = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        let opts = ValidateOptions {
            cancel: Some(Arc::new(AtomicBool::new(source == 1))),
            cancellation: Some(sparkles_core::task::Cancellation::from_flags(
                [flag.clone()],
            )),
            deadline: (source == 2).then(Instant::now),
            selector_query: Some(sparkles_core::sparql::QueryOptions {
                deadline: (source == 3).then(Instant::now),
                ..Default::default()
            }),
            ..Default::default()
        };
        if source == 0 {
            flag.store(true, Ordering::Relaxed);
        }
        let parent_bound = if source == 4 {
            Instant::now()
        } else {
            deadline
        };
        let error = expand(&map, &data, &schema, &opts, Some(parent_bound)).unwrap_err();
        assert!(
            if source < 2 {
                matches!(
                    error.downcast_ref::<sparkles_core::Error>(),
                    Some(sparkles_core::Error::Cancelled)
                )
            } else {
                matches!(
                    error.downcast_ref::<sparkles_core::Error>(),
                    Some(sparkles_core::Error::Timeout)
                )
            },
            "{error}"
        );
    }
}

/// Prefixed names at the edges of the grammar: the text after `PREFIX … ex: … a.b: …`, and
/// the IRI it stands for.
const AWKWARD_NAMES: &[(&str, &str)] = &[
    (r"ex:S\.", "http://ex.org/S."),
    (r"ex:S\.\.", "http://ex.org/S.."),
    ("ex:S.x", "http://ex.org/S.x"),
    (r"ex:\-S\,", "http://ex.org/-S,"),
    ("ex:%41b", "http://ex.org/%41b"),
    ("ex:a:b", "http://ex.org/a:b"),
    ("ex:1", "http://ex.org/1"),
    ("ex:\u{e9}\u{b7}", "http://ex.org/\u{e9}\u{b7}"),
    ("ex:", "http://ex.org/"),
    ("a.b:p", "http://ab.org/p"),
    ("a:p", "http://a.org/p"),
    ("true.x:p", "http://true.org/p"),
    ("false:p", "http://false.org/p"),
    ("start.x:p", "http://start.org/p"),
    ("focus.x:p", "http://focus.org/p"),
    ("sparql.x:p", "http://sparql.org/p"),
    ("base.x:p", "http://base.org/p"),
];

const AWKWARD_PREFIXES: &str = "PREFIX ex: <http://ex.org/> PREFIX a.b: <http://ab.org/> \
     PREFIX a: <http://a.org/> PREFIX true.x: <http://true.org/> PREFIX false: <http://false.org/> \
     PREFIX start.x: <http://start.org/> PREFIX focus.x: <http://focus.org/> \
     PREFIX sparql.x: <http://sparql.org/> PREFIX base.x: <http://base.org/>\n";

/// A shape map reads a prefixed name as the ShExC parser does, wherever one may stand.
#[test]
fn prefixed_names_read_as_in_shexc() {
    for (name, iri) in AWKWARD_NAMES {
        let node = || NamedNode::new_unchecked(*iri);
        let schema = crate::Schema::parse_shexc(
            &format!("{AWKWARD_PREFIXES}<http://ex.org/T> {{ {name} . }}"),
            None,
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(
            format!("{schema:?}").contains(&format!("{iri:?}")),
            "{name}: {schema:?}"
        );

        let text = format!(
            "{AWKWARD_PREFIXES}{name} @ex:T, ex:n@{name} . {{FOCUS {name} _}}@ex:T, \
             {{FOCUS ex:p {name}}}@ex:T"
        );
        let map = parse(&text, &PrefixMap::new(), None).unwrap_or_else(|e| panic!("{name}: {e}"));
        let shape = || ShapeLabel::Iri(ex("T"));
        let focus = |predicate, object| NodeSelector::Focus {
            subject: None,
            predicate,
            object,
            focus_is_subject: true,
        };
        assert_eq!(
            map.0,
            [
                assoc(term(node()), shape()),
                assoc(
                    term(NamedNode::new_unchecked(ex("n"))),
                    ShapeLabel::Iri((*iri).into())
                ),
                assoc(focus(node(), None), shape()),
                assoc(
                    focus(NamedNode::new_unchecked(ex("p")), Some(node().into())),
                    shape()
                ),
            ],
            "{name}"
        );
    }
}

/// U+00AA and U+00B5 are alphabetic in Unicode but not name characters in the grammar.
#[test]
fn names_outside_the_grammar_are_refused() {
    for text in [
        "ex:n@ex:\u{b5}",
        "ex:n@ex:a\u{aa}",
        "PREFIX \u{b5}: <http://ex.org/> ex:n@ex:S",
        "_:\u{b5}@ex:S",
        r"ex:n@ex:S\z",
        "ex:n@ex:S%4",
    ] {
        assert!(parse(text, &schema_prefixes(), None).is_err(), "{text}");
    }
}

/// The `@` after a string starts a shape label when a whole prefix and `:` follow it, also
/// where the prefix begins like a language tag.
#[test]
fn a_literal_is_told_from_the_prefix_of_its_shape_label() {
    let plain = || Term::from(Literal::new_simple_literal("x"));
    let tagged = |tag| Term::from(Literal::new_language_tagged_literal("x", tag).unwrap());
    for prefix in [
        "ex\u{e9}",
        "\u{e9}x",
        "e\u{301}x",
        "en-\u{e9}",
        "start\u{e9}",
        "en_x",
        "en.x",
        "en-GB",
        "en",
    ] {
        let shape = || ShapeLabel::Iri("http://p.org/S".into());
        let object = |object| NodeSelector::Focus {
            subject: None,
            predicate: NamedNode::new_unchecked(ex("p")),
            object: Some(object),
            focus_is_subject: true,
        };
        let text = format!(
            "PREFIX ex: <http://ex.org/> PREFIX {prefix}: <http://p.org/>\n\
             \"x\"@{prefix}:S, \"x\"@fr@{prefix}:S, \"x\"@en-GB @{prefix}:S, \
             {{FOCUS ex:p \"x\"@fr}}@{prefix}:S, {{FOCUS ex:p \"x\"}}@{prefix}:S"
        );
        let map = parse(&text, &PrefixMap::new(), None).unwrap_or_else(|e| panic!("{prefix}: {e}"));
        assert_eq!(
            map.0,
            [
                assoc(term(plain()), shape()),
                assoc(term(tagged("fr")), shape()),
                assoc(term(tagged("en-GB")), shape()),
                assoc(object(tagged("fr")), shape()),
                assoc(object(plain()), shape()),
            ],
            "{prefix}"
        );
    }
}
