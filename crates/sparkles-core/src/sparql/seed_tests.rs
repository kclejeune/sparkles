use super::*;
use crate::access::{GraphAccess, GraphRule, Graphs};
use crate::io::{RdfFormat, Source};
use crate::sparql::{QueryOptions, QueryResult, execute_query, query};
use crate::store::{Store, StoreOptions};
use spargebra::Query;

const DATA: &str = r#"
@prefix ex: <http://ex.org/> .
ex:g { ex:a ex:p ex:b , ex:c . _:x ex:p ex:c . ex:d ex:p ex:e . }
"#;

fn store() -> Store {
    let s = Store::in_memory(StoreOptions {
        union_default_graph: true,
        ..Default::default()
    });
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    s
}

fn reads(graph: &str) -> GraphAccess {
    GraphAccess::graphs(Graphs::Only(GraphRule::new([graph], &[])), Graphs::none())
}

fn ids(r: &QueryResult) -> Vec<Id> {
    (0..r.table().len())
        .map(|i| r.table().get(i, 0).unwrap())
        .collect()
}

/// `?s ex:p ?o` joined with the placeholder for `?s`.
fn seeded() -> Query {
    let parsed = crate::sparql::parse_query("SELECT ?s ?o { ?s <http://ex.org/p> ?o }", None, &[]);
    let Query::Select {
        pattern: GraphPattern::Project { inner, variables },
        dataset,
        base_iri,
    } = parsed.unwrap()
    else {
        panic!("a projection")
    };
    Query::Select {
        dataset,
        base_iri,
        pattern: GraphPattern::Project {
            inner: Box::new(GraphPattern::Join {
                left: Box::new(Seed::placeholder(Variable::new_unchecked("s"))),
                right: inner,
            }),
            variables,
        },
    }
}

fn with_seed(seed: Option<Seed>) -> QueryOptions {
    QueryOptions {
        seed: seed.map(Arc::new),
        ..Default::default()
    }
}

const SUBJECTS: &str = "SELECT ?s { ?s <http://ex.org/p> ?o . FILTER(?s != <http://ex.org/d>) }";

#[test]
fn a_seed_joins_stored_iris_and_blank_nodes_by_id() {
    let s = store();
    let snap = s.snapshot();
    let first = query(snap.clone(), SUBJECTS, &Default::default()).unwrap();
    let seed = Seed::new(&snap, "s", ids(&first)).unwrap();
    assert_eq!(seed.len(), 2, "duplicates are dropped");
    let r = execute_query(snap.clone(), &seeded(), &with_seed(Some(seed)), 0.0).unwrap();
    assert_eq!(r.len(), 3);
    assert!(ids(&r).iter().any(|id| id.tag() == Tag::BNode));
    // without a seed the placeholder is the empty table it is in SPARQL
    let r = execute_query(snap, &seeded(), &with_seed(None), 0.0).unwrap();
    assert_eq!(r.len(), 0);
}

#[test]
fn a_seed_is_bound_to_its_snapshot() {
    let s = store();
    let snap = s.snapshot();
    let first = query(snap.clone(), SUBJECTS, &Default::default()).unwrap();
    let seed = Seed::new(&snap, "s", ids(&first)).unwrap();
    crate::sparql::update::update(
        &s,
        "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> <urn:o> } }",
        &Default::default(),
    )
    .unwrap();
    let e = execute_query(s.snapshot(), &seeded(), &with_seed(Some(seed)), 0.0)
        .err()
        .unwrap();
    assert!(e.to_string().contains("another snapshot"), "{e}");
}

#[test]
fn ids_of_one_query_make_no_seed() {
    let s = store();
    let snap = s.snapshot();
    for q in [
        "SELECT (BNODE() AS ?b) {}",
        "SELECT (IRI(\"http://ex.org/nowhere\") AS ?b) {}",
        "SELECT (1 AS ?b) {}",
        "SELECT ?b { OPTIONAL { <urn:none> <urn:none> ?b } }",
    ] {
        let r = query(snap.clone(), q, &Default::default()).unwrap();
        assert_eq!(r.len(), 1, "{q}");
        assert!(Seed::new(&snap, "s", ids(&r)).is_none(), "{q}");
    }
}

#[test]
fn a_seeded_query_keeps_the_view_and_the_budgets() {
    let s = store();
    let snap = s.snapshot();
    let first = query(snap.clone(), SUBJECTS, &Default::default()).unwrap();
    let seed = Seed::new(&snap, "s", ids(&first)).unwrap();
    // a caller who may read no graph gets no rows for ids it is given
    let hidden = QueryOptions {
        graphs: Some(Arc::new(reads("urn:other"))),
        max_memory_bytes: Some(4 << 20),
        ..with_seed(Some(seed.clone()))
    };
    let r = execute_query(snap.clone(), &seeded(), &hidden, 0.0).unwrap();
    assert_eq!(r.len(), 0);
    let visible = QueryOptions {
        graphs: Some(Arc::new(reads("http://ex.org/g"))),
        max_memory_bytes: Some(4 << 20),
        ..with_seed(Some(seed.clone()))
    };
    let r = execute_query(snap.clone(), &seeded(), &visible, 0.0).unwrap();
    assert_eq!(r.len(), 3);
    let tight = QueryOptions {
        max_rows: Some(1),
        ..with_seed(Some(seed))
    };
    let e = execute_query(snap, &seeded(), &tight, 0.0).err().unwrap();
    assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
}
