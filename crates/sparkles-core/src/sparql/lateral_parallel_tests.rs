//! The parallel groups of an eager `LATERAL` against a sequential run: the same rows in
//! the same order, the same refusals, and no memory left behind on any path.

use super::BATCH_HOOK;
use crate::error::Error;
use crate::io::{RdfFormat, Source};
use crate::sparql::ctx::TEST_DEADLINE_EXPIRED;
use crate::sparql::lateral_batch::FORCE_PER_KEY;
use crate::sparql::pool::QueryPool;
use crate::sparql::{CursorOptions, QueryOptions, query, select_cursor};
use crate::store::{Store, StoreOptions};
use std::cell::Cell;
use std::fmt::Write;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const KEYS: usize = 1200;

/// `KEYS` keys in one class. Every third key has no value, and the others have two or
/// three. Every fifth key has a label, and each key links to the next one.
fn store() -> Store {
    let mut ttl = String::new();
    for k in 0..KEYS {
        let next = k + 1;
        writeln!(ttl, "<urn:k{k}> a <urn:Key> ; <urn:next> <urn:k{next}> .").unwrap();
        if k % 3 != 0 {
            for v in 0..2 + k % 2 {
                writeln!(ttl, "<urn:k{k}> <urn:v> {} .", (k * 7 + v * 5) % 97).unwrap();
            }
        }
        if k % 5 == 0 {
            writeln!(ttl, "<urn:k{k}> <urn:label> \"key {k}\" .").unwrap();
        }
    }
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
}

/// Restores the thread's test switches, also when an assertion unwinds.
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        FORCE_PER_KEY.set(false);
        TEST_DEADLINE_EXPIRED.set(false);
        BATCH_HOOK.set(None);
    }
}

fn options() -> QueryOptions {
    QueryOptions {
        no_cache: true,
        ..Default::default()
    }
}

/// Run `f` on a pool of `threads` workers, with one group per plan, and return its result
/// with the number of parallel batches it merged. `after` is called after each batch.
fn on_pool<T: Send>(
    threads: usize,
    after: impl Fn(usize) + Send + 'static,
    f: impl FnOnce() -> T + Send,
) -> (T, usize) {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    pool.install(|| {
        let _reset = Reset;
        let batches = Rc::new(Cell::new(0));
        let seen = batches.clone();
        BATCH_HOOK.set(Some(Box::new(move |rows| {
            seen.set(seen.get() + 1);
            after(rows);
        })));
        FORCE_PER_KEY.set(true);
        let out = f();
        (out, batches.get())
    })
}

fn rows(store: &Store, q: &str) -> Vec<String> {
    query(store.snapshot(), q, &options())
        .unwrap_or_else(|e| panic!("{q}: {e}"))
        .test_application_rows()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|t| t.map_or("-".to_string(), |t| t.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn cursor_rows(store: &Store, q: &str) -> Vec<String> {
    let cursor = CursorOptions {
        batch_rows: 100,
        ..Default::default()
    };
    let mut cursor = select_cursor(store.snapshot(), q, &options(), &cursor).unwrap();
    let mut out = Vec::new();
    while let Some(batch) = cursor.next_batch().unwrap() {
        for r in 0..batch.len() {
            let row: Vec<_> = (0..batch.width())
                .map(|c| {
                    let term = batch.term(r, c).unwrap();
                    term.map_or("-".to_string(), |t| t.to_string())
                })
                .collect();
            out.push(row.join(" "));
        }
    }
    out
}

/// The keys in an order that is not that of their identifiers.
fn values() -> String {
    let keys: String = (0..KEYS)
        .map(|i| format!("<urn:k{}> ", (i * 7) % KEYS))
        .collect();
    format!("VALUES ?k {{ {keys} }}")
}

#[test]
fn parallel_groups_match_a_sequential_run_in_rows_and_order() {
    let store = store();
    let values = values();
    for right in [
        // groups with no solution, with one and with several
        "SELECT ?k ?v { ?k <urn:v> ?v } ORDER BY DESC(?v) LIMIT 2",
        "SELECT ?k (COUNT(?v) AS ?n) (SUM(?v) AS ?sum) { ?k <urn:v> ?v } GROUP BY ?k",
        "SELECT DISTINCT ?k ?p { ?k ?p ?o } ORDER BY ?p LIMIT 3 OFFSET 1",
        // OPTIONAL and FILTER over the substituted key
        "OPTIONAL { ?k <urn:v> ?v FILTER(?v > 40) } FILTER(!BOUND(?v) || ?v < 90)",
        "?k <urn:next> ?n OPTIONAL { ?n <urn:label> ?l FILTER(CONTAINS(STR(?k), \"1\")) }",
        // EXISTS and MINUS see the key
        "OPTIONAL { ?k <urn:next> ?n FILTER NOT EXISTS { ?k <urn:label> ?l } }",
        "SELECT ?k ?v { ?k <urn:v> ?v FILTER EXISTS { ?k <urn:v> ?w FILTER(?w > ?v) } } LIMIT 9",
        "?k <urn:next> ?n MINUS { ?k <urn:label> ?l }",
        // a LATERAL inside the right side, and one that is empty for most keys
        "?k <urn:next> ?n LATERAL { SELECT ?n ?v { ?n <urn:v> ?v } ORDER BY ?v LIMIT 1 }",
        "OPTIONAL { ?k <urn:next> ?n LATERAL { SELECT ?n ?l { ?n <urn:label> ?l } LIMIT 1 } }",
        // no solution for any key
        "SELECT ?k ?v { ?k <urn:absent> ?v } LIMIT 1",
    ] {
        let q = format!("SELECT * {{ {values} LATERAL {{ {right} }} }}");
        let (one, batches) = on_pool(1, |_| (), || rows(&store, &q));
        assert_eq!(batches, 0, "one thread runs the groups in turn: {right}");
        let (four, batches) = on_pool(4, |_| (), || rows(&store, &q));
        assert_eq!(batches, KEYS.div_ceil(256), "{right}");
        assert_eq!(one, four, "{right}");
        let (mut streamed, _) = on_pool(4, |_| (), || cursor_rows(&store, &q));
        let mut eager = four;
        streamed.sort();
        eager.sort();
        assert_eq!(streamed, eager, "cursor: {right}");
    }
}

/// Rows of the left side that share a key are one group, and a key that is unbound is not
/// substituted. The rows of a group come together, at the place of its first row.
#[test]
fn parallel_groups_keep_duplicate_and_unbound_keys() {
    let store = store();
    let tuples: String = (0..KEYS)
        .map(|i| match i % 4 {
            0 => format!("(UNDEF {i}) "),
            _ => format!("(<urn:k{}> {i}) ", i / 2),
        })
        .collect();
    let q = format!(
        "SELECT * {{ VALUES (?k ?i) {{ {tuples} }}
         LATERAL {{ SELECT ?k ?l {{ ?k <urn:label> ?l }} ORDER BY ?l LIMIT 2 }} }}"
    );
    let (one, _) = on_pool(1, |_| (), || rows(&store, &q));
    let (four, batches) = on_pool(4, |_| (), || rows(&store, &q));
    assert!(batches > 0);
    assert!(!one.is_empty());
    assert_eq!(one, four);
}

#[test]
fn cancellation_and_the_deadline_stop_the_next_batch() {
    let store = store();
    let q = format!(
        "SELECT * {{ {} LATERAL {{ SELECT ?k ?p {{ ?k ?p ?o }} LIMIT 2 }} }}",
        values()
    );
    for timeout in [false, true] {
        let pool = QueryPool::new(256 << 20);
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            cancel: Some(cancel.clone()),
            timeout: Some(Duration::from_secs(3600)),
            ..options()
        };
        let stop = move |_| {
            if timeout {
                TEST_DEADLINE_EXPIRED.set(true);
            } else {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let (error, batches) = on_pool(4, stop, || {
            query(store.snapshot(), &q, &opts).map(|r| r.len())
        });
        assert_eq!(batches, 1, "no batch runs after the stop");
        match error {
            Err(Error::Timeout) if timeout => {}
            Err(Error::Cancelled) if !timeout => {}
            other => panic!("timeout {timeout}: {other:?}"),
        }
        assert_eq!(pool.granted(), 0);
    }
}

#[test]
fn a_refused_budget_returns_every_workers_credit() {
    let store = store();
    let q = format!(
        "SELECT * {{ {} LATERAL {{ SELECT ?k ?p ?o {{ ?k ?p ?o }} ORDER BY ?o LIMIT 4 }} }}",
        values()
    );
    let (want, _) = on_pool(1, |_| (), || rows(&store, &q).len());
    let run = |opts: QueryOptions| {
        let pool = QueryPool::new(256 << 20);
        let opts = QueryOptions {
            pool: Some(pool.clone()),
            ..opts
        };
        let count = || query(store.snapshot(), &q, &opts).map(|r| r.len());
        let (result, _) = on_pool(4, |_| (), count);
        assert_eq!(pool.granted(), 0, "{result:?}");
        result
    };
    // From a budget that the keys alone exceed to one that holds everything. In between,
    // a worker or the merge is refused, and either way the answer is whole or an error.
    let mut refused = 0;
    for shift in (12..=26).step_by(2) {
        match run(QueryOptions {
            max_memory_bytes: Some(1 << shift),
            ..options()
        }) {
            Ok(rows) => assert_eq!(rows, want, "2^{shift} bytes"),
            Err(Error::BudgetExceeded(_)) => refused += 1,
            Err(e) => panic!("2^{shift} bytes: {e:?}"),
        }
    }
    assert!((1..8).contains(&refused), "{refused} budgets refused");
    for opts in [
        QueryOptions {
            max_rows: Some(want - 1),
            ..options()
        },
        QueryOptions {
            max_rows_produced: Some(want as u64),
            ..options()
        },
    ] {
        assert!(matches!(run(opts), Err(Error::BudgetExceeded(_))));
    }
}

/// Groups without a solution hold nothing for the merge, however wide the right side is.
#[test]
fn wide_groups_without_solutions_merge_to_nothing() {
    let store = store();
    let columns: String = (0..300).map(|i| format!("?a{i} ")).collect();
    let cells = "1 ".repeat(300);
    let q = format!(
        "SELECT * {{ {} LATERAL {{
           SELECT ?k ?v {columns} {{ ?k <urn:absent> ?v VALUES ({columns}) {{ ({cells}) }} }}
           LIMIT 1 }} }}",
        values()
    );
    let pool = QueryPool::new(256 << 20);
    let opts = QueryOptions {
        pool: Some(pool.clone()),
        max_memory_bytes: Some(64 << 20),
        ..options()
    };
    let count = || query(store.snapshot(), &q, &opts).map(|r| r.len());
    let (result, batches) = on_pool(4, |rows| assert_eq!(rows, 0), count);
    assert_eq!(result.unwrap(), 0);
    assert_eq!(batches, KEYS.div_ceil(256));
    assert_eq!(pool.granted(), 0);
}

/// An error of one group fails the query, whatever its siblings return.
#[test]
fn an_error_in_one_group_fails_the_query() {
    let store = store();
    // More rows than the limit come from one key alone, on whichever worker runs it.
    let mut ttl = String::new();
    for i in 0..3000 {
        writeln!(ttl, "<urn:k700> <urn:many> {i} .").unwrap();
    }
    store
        .load(&[Source::from_bytes(
            ttl.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let q = format!(
        "SELECT * {{ {} LATERAL {{ SELECT ?k ?o {{ ?k <urn:many> ?o }} LIMIT 2900 }} }}",
        values()
    );
    let opts = QueryOptions {
        max_rows: Some(2000),
        ..options()
    };
    let count = || query(store.snapshot(), &q, &opts).map(|r| r.len());
    let (result, _) = on_pool(4, |_| (), count);
    assert!(
        matches!(result, Err(Error::BudgetExceeded(_))),
        "{result:?}"
    );
}

/// A worker's stack is 2 MiB by default, which holds far fewer levels than a right side
/// can have. A debug build overflows it well before 60 levels.
#[test]
fn a_deep_right_side_runs_on_a_worker() {
    let store = store();
    let levels = 60;
    let binds: String = (0..levels)
        .map(|i| format!("OPTIONAL {{ BIND(\"{i}\" AS ?a{i}) }} "))
        .collect();
    let q = format!(
        "SELECT ?k ?last {{ {} LATERAL {{
           SELECT ?k (CONCAT(STR(?k), ?a{}) AS ?last) {{ {binds} }} LIMIT 1 }} }}",
        values(),
        levels - 1
    );
    let (got, batches) = on_pool(4, |_| (), || rows(&store, &q));
    assert!(batches > 0);
    assert_eq!(got.len(), KEYS);
    assert!(got[1].contains("urn:k759"), "{}", got[1]);
}
