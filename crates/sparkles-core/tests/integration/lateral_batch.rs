//! Integration tests for batched `LATERAL` top-K and correlated `EXISTS` execution
//! across eager and streaming cursor execution paths.

use sparkles_core::error::Error;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::pool::QueryPool;
use sparkles_core::sparql::{
    CursorOptions, Optimizations, PlanInfo, QueryOptions, QueryResult, query, select_cursor,
};
use sparkles_core::store::{Store, StoreOptions};

const PREFIXES: &str =
    "PREFIX ex: <http://ex.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

fn load_ttl(ttl: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        ttl.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn load_trig(trig: &str) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        trig.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    s
}

fn format_result(r: &QueryResult) -> Vec<String> {
    let mut rows: Vec<String> = r
        .test_application_rows()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|t| t.map_or("-".to_string(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    rows.sort();
    rows
}

fn collect_cursor(s: &Store, q: &str, batch_rows: usize) -> Vec<String> {
    let query_opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let cursor_opts = CursorOptions {
        batch_rows,
        ..Default::default()
    };
    let mut cursor = select_cursor(s.snapshot(), q, &query_opts, &cursor_opts).unwrap();
    let mut out = Vec::new();
    while let Some(batch) = cursor.next_batch().unwrap() {
        for r in 0..batch.len() {
            let mut cols = Vec::with_capacity(batch.width());
            for c in 0..batch.width() {
                let term = batch.term(r, c).unwrap();
                cols.push(term.map_or("-".to_string(), |t| t.to_string()));
            }
            out.push(cols.join(" "));
        }
    }
    out.sort();
    out
}

fn find_counter(plan: &PlanInfo, key: &str) -> Option<u64> {
    if let Some(v) = plan
        .counters
        .as_ref()
        .and_then(|c| c.get(key))
        .and_then(|v| v.as_u64())
    {
        return Some(v);
    }
    plan.children.iter().find_map(|c| find_counter(c, key))
}

#[test]
fn lateral_500_keys_topk_eager_and_cursor_parity() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for k in 0..500usize {
        ttl.push_str(&format!("ex:k{k} a ex:Bucket .\n"));
        for j in 0..6usize {
            let v = (k * 17 + j * 11) % 89;
            ttl.push_str(&format!(
                "ex:k{k} ex:entry ex:e_{k}_{j} .\nex:e_{k}_{j} ex:val {v} .\n"
            ));
        }
    }
    let s = load_ttl(&ttl);
    let q = format!(
        "{PREFIXES}SELECT ?k ?e ?v {{ \
            ?k a ex:Bucket . \
            LATERAL {{ \
                SELECT ?k ?e ?v {{ ?k ex:entry ?e . ?e ex:val ?v }} \
                ORDER BY DESC(?v) ASC(?e) LIMIT 3 \
            }} \
        }}"
    );
    let eager = query(
        s.snapshot(),
        &q,
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(eager.len(), 1500);
    assert_eq!(find_counter(eager.plan(), "lateralPlans"), Some(1));
    assert_eq!(find_counter(eager.plan(), "lateralGroups"), Some(500));
    assert_eq!(find_counter(eager.plan(), "lateralBatched"), Some(1));

    // Streaming cursor execution with small batches must produce identical answers.
    let streamed = collect_cursor(&s, &q, 64);
    assert_eq!(format_result(&eager), streamed);
}

#[test]
fn lateral_optional_offset_graph_and_pool_refusal() {
    let trig = r#"
@prefix ex: <http://ex.org/> .
ex:g1 {
    ex:a ex:v 10, 20, 30, 40 .
    ex:b ex:v 5 .
}
ex:g2 {
    ex:a ex:v 100, 200 .
    ex:c ex:v 7, 8, 9 .
}
"#;
    let s = load_trig(trig);
    let q = format!(
        "{PREFIXES}SELECT ?g ?x ?v {{ \
            VALUES ?g {{ ex:g1 ex:g2 ex:empty }} \
            LATERAL {{ OPTIONAL {{ \
                SELECT ?g ?x ?v {{ GRAPH ?g {{ ?x ex:v ?v }} }} \
                ORDER BY DESC(?v) ASC(?x) LIMIT 2 OFFSET 1 \
            }} }} \
        }}"
    );
    let eager = query(
        s.snapshot(),
        &q,
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .unwrap();
    // g1 sorted: (a,40), (a,30), (a,20), (a,10), (b,5) -> skip 1, take 2 => (a,30), (a,20)
    // g2 sorted: (a,200), (a,100), (c,9), (c,8), (c,7) -> skip 1, take 2 => (a,100), (c,9)
    // empty: unmatched -> 1 row with UNDEF
    let rows = format_result(&eager);
    assert_eq!(
        rows,
        vec![
            "<http://ex.org/empty> - -",
            "<http://ex.org/g1> <http://ex.org/a> \"20\"^^<http://www.w3.org/2001/XMLSchema#integer>",
            "<http://ex.org/g1> <http://ex.org/a> \"30\"^^<http://www.w3.org/2001/XMLSchema#integer>",
            "<http://ex.org/g2> <http://ex.org/a> \"100\"^^<http://www.w3.org/2001/XMLSchema#integer>",
            "<http://ex.org/g2> <http://ex.org/c> \"9\"^^<http://www.w3.org/2001/XMLSchema#integer>",
        ]
    );
    assert_eq!(rows, collect_cursor(&s, &q, 2));

    // Tiny QueryPool must fail cleanly with BudgetExceeded.
    let err = match query(
        s.snapshot(),
        &q,
        &QueryOptions {
            no_cache: true,
            pool: Some(QueryPool::new(512)),
            ..Default::default()
        },
    ) {
        Err(e) => e,
        Ok(r) => panic!(
            "expected BudgetExceeded under tiny QueryPool, got {} rows",
            r.len()
        ),
    };
    assert!(matches!(err, Error::BudgetExceeded(_)), "{err:?}");
}

#[test]
fn correlated_inequality_not_exists_matches_unoptimized() {
    let mut ttl = String::from("@prefix ex: <http://ex.org/> .\n");
    for g in 0..200usize {
        for j in 0..4usize {
            let v = (g * 3 + j * 19) % 50;
            ttl.push_str(&format!("ex:n_{g}_{j} ex:grp ex:g{g} ; ex:v {v} .\n"));
        }
    }
    let s = load_ttl(&ttl);
    let q = format!(
        "{PREFIXES}SELECT ?g ?n ?v {{ \
            ?n ex:grp ?g ; ex:v ?v . \
            FILTER NOT EXISTS {{ ?n2 ex:grp ?g ; ex:v ?v2 . FILTER(?v2 > ?v) }} \
        }}"
    );
    let on = query(
        s.snapshot(),
        &q,
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .unwrap();
    let off = query(
        s.snapshot(),
        &q,
        &QueryOptions {
            no_cache: true,
            optimizations: Some(Optimizations::ALL.disable("decorrelate_exists").unwrap()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(format_result(&on), format_result(&off));
    assert_eq!(format_result(&on), collect_cursor(&s, &q, 32));
}

#[test]
fn lateral_large_local_groups_keep_left_order() {
    let store = Store::in_memory(Default::default());
    let values = (0..1024)
        .rev()
        .map(|i| format!("<urn:key:{i}>"))
        .collect::<Vec<_>>()
        .join(" ");
    let q = format!(
        "SELECT ?k ?v WHERE {{ VALUES ?k {{ {values} }} LATERAL {{ SELECT ?k (STR(?k) AS ?v) WHERE {{}} LIMIT 1 }} }}"
    );
    let run = |n| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .build()
            .unwrap()
            .install(|| {
                let r = query(
                    store.snapshot(),
                    &q,
                    &QueryOptions {
                        no_cache: true,
                        ..Default::default()
                    },
                )
                .unwrap();
                assert_eq!(r.len(), 1024);
                r.test_application_rows()
            })
    };
    assert_eq!(run(1), run(4));
}
