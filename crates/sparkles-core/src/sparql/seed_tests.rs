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

/// The first column of `r` as a seed for `?s`.
fn seed(snap: &Snapshot, r: &QueryResult) -> Option<Seed> {
    let opts = QueryOptions::default();
    Seed::new(snap, "s", ids(r), &Controls::new(&opts, None)).unwrap()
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
    let seed = seed(&snap, &first).unwrap();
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
    let seed = seed(&snap, &first).unwrap();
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
        assert!(seed(&snap, &r).is_none(), "{q}");
    }
}

#[test]
fn a_seeded_query_keeps_the_view_and_the_budgets() {
    let s = store();
    let snap = s.snapshot();
    let first = query(snap.clone(), SUBJECTS, &Default::default()).unwrap();
    let seed = seed(&snap, &first).unwrap();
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

/// Stored-looking ids in descending order, each twice.
fn many(n: u64) -> impl Iterator<Item = Id> {
    (0..n).rev().flat_map(|i| [Id::new(Tag::Vocab, i); 2])
}

#[test]
fn the_ids_of_a_seed_are_admitted_and_given_back() {
    let snap = store().snapshot();
    let n = 100_000;
    let pool = crate::sparql::pool::QueryPool::new(1 << 30);
    let grant = Arc::new(pool.empty_grant());
    let opts = QueryOptions {
        grant: Some(grant.clone()),
        ..Default::default()
    };
    let s = Seed::new(&snap, "s", many(n), &Controls::new(&opts, None))
        .unwrap()
        .unwrap();
    let held = s.ids.held.bytes;
    assert_eq!(s.len() as u64, n);
    assert!(s.ids.ids.is_sorted());
    assert_eq!(held, id_bytes(s.ids.ids.capacity()));
    assert_eq!(grant.used(), held);

    // every placeholder of a query reads one table, which the query's account holds
    // together with the seed's own ids
    let mut ctx = Ctx::new(snap.clone());
    let before = ctx.budget_bytes();
    let var = [Variable::new_unchecked("s")];
    let tables: Vec<_> = (0..20)
        .map(|_| match s.leaf(&ctx, &var).unwrap().unwrap().kind {
            Kind::SharedValues(t) => t,
            _ => panic!("a shared table"),
        })
        .collect();
    assert!(tables.iter().all(|t| Arc::ptr_eq(t, &tables[0])));
    assert_eq!(ctx.budget_bytes() - before, id_bytes(s.len()) + held);
    // a budget that the one table fills serves every placeholder, and a byte less none
    let need = id_bytes(s.len()) + held;
    ctx = Ctx::new(snap.clone());
    ctx.mem_limit = ctx.budget_bytes() + need;
    for _ in 0..20 {
        assert!(s.leaf(&ctx, &var).unwrap().is_some());
    }
    ctx = Ctx::new(snap.clone());
    ctx.mem_limit = ctx.budget_bytes() + need - 1;
    let e = s.leaf(&ctx, &var).err().unwrap();
    assert!(matches!(e, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory));

    drop(s);
    assert_eq!(grant.used(), 0);
    // a refusal while the ids are read or sorted gives back what was admitted
    for limit in [1 << 10, held + 1024] {
        let tight = QueryOptions {
            max_memory_bytes: Some(limit),
            ..opts.clone()
        };
        let e = Seed::new(&snap, "s", many(n), &Controls::new(&tight, None)).unwrap_err();
        assert!(
            matches!(e, Error::BudgetExceeded(b) if b.kind == BudgetKind::Memory && b.limit == limit)
        );
        assert_eq!(grant.used(), 0);
    }
}

#[test]
fn a_seed_is_built_under_the_controls_of_its_request() {
    use std::sync::atomic::AtomicUsize;
    let snap = store().snapshot();
    let build = |stop_at: usize| {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let opts = QueryOptions {
            cancellation: Some(crate::task::Cancellation::from_check(move || {
                count.fetch_add(1, Ordering::Relaxed) + 1 >= stop_at
            })),
            ..Default::default()
        };
        let r = Seed::new(&snap, "s", many(50_000), &Controls::new(&opts, None));
        (r, asked.load(Ordering::Relaxed))
    };
    let (seed, checks) = build(usize::MAX);
    assert_eq!(seed.unwrap().unwrap().len(), 50_000);
    // the read, the merges and the removal of duplicates each check every 1,024 ids
    assert!(checks > 400, "{checks}");
    // whichever check asks to stop is the last one
    for at in [1, 50, 101, 110, 300, checks] {
        let (r, asked) = build(at);
        assert!(matches!(r, Err(Error::Cancelled)), "{at}");
        assert_eq!(asked, at);
    }
    let opts = QueryOptions::default();
    let late = Controls::new(&opts, Some(Instant::now()));
    assert!(matches!(
        Seed::new(&snap, "s", many(1), &late),
        Err(Error::Timeout)
    ));
}
