//! Automatic execution streams every plan (X14 stage 6), without spill as with it. A
//! cursor holds what its operators keep, so a plan whose state does not fit fails with a
//! memory refusal, before or after it has yielded rows, and a plan whose state fits
//! answers within a budget that its eager form outgrows. Automatic execution used to
//! admit a cursor without spill only when its estimated state fit (roadmap item 96), and
//! that admission is gone with the choice between executors.

use oxrdf::Term;
use oxrdfio::RdfFormat;
use sparkles_core::io::Source;
use sparkles_core::sparql::pool::QueryPool;
use sparkles_core::sparql::{
    CursorOptions, ExecutionMode, QueryExecution, QueryOptions, query, query_execution,
};
use sparkles_core::store::{Store, StoreOptions};

fn store(data: String) -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        data.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn budget(bytes: u64) -> QueryOptions {
    QueryOptions {
        max_memory_bytes: Some(bytes),
        ..Default::default()
    }
}

/// A query budget of 64 MiB in a server pool of `bytes`, as the reviewer measured.
fn pooled(bytes: u64) -> QueryOptions {
    QueryOptions {
        max_memory_bytes: Some(64 << 20),
        pool: Some(QueryPool::new(bytes)),
        ..Default::default()
    }
}

/// How automatic execution of `q` went.
#[derive(Debug)]
enum Auto {
    /// It chose eager execution, which answered these rows.
    Eager(Vec<Vec<Option<Term>>>),
    /// It chose a cursor, which answered these rows.
    Streamed(Vec<Vec<Option<Term>>>),
    /// It refused the query before opening a cursor, with this error.
    Refused(sparkles_core::Error),
    /// It opened a cursor, which failed after yielding this many rows with this error.
    CursorFailed(usize, sparkles_core::Error),
}

fn automatic(s: &Store, q: &str, opts: &QueryOptions) -> Auto {
    match query_execution(
        s.snapshot(),
        q,
        opts,
        &CursorOptions::default(),
        ExecutionMode::Auto,
    ) {
        Ok(QueryExecution::Select(mut c)) => {
            let mut rows = Vec::new();
            loop {
                match c.next_batch() {
                    Ok(Some(batch)) => {
                        for row in 0..batch.len() {
                            rows.push(batch.row(row).unwrap().values().to_vec());
                        }
                    }
                    Ok(None) => return Auto::Streamed(rows),
                    Err(e) => return Auto::CursorFailed(rows.len(), e),
                }
            }
        }
        Ok(QueryExecution::Eager(r)) => Auto::Eager(
            r.into_result()
                .rows()
                .unwrap()
                .iter()
                // Independent assertion rows, matching the cursor fixture branch.
                .map(|row| row.values().to_vec())
                .collect(),
        ),
        Ok(_) => panic!("{q}: not a SELECT"),
        Err(e) => Auto::Refused(e),
    }
}

/// Whether `e` refuses the query's memory budget or the server pool's.
fn refused_for_memory(e: &sparkles_core::Error) -> bool {
    use sparkles_core::BudgetKind::{Memory, ServerMemory};
    matches!(e, sparkles_core::Error::BudgetExceeded(b) if matches!(b.kind, Memory | ServerMemory))
}

/// A query whose state does not fit fails with a memory refusal, before its first row or
/// after some, and never with another error or a wrong answer.
fn assert_answered_or_refused_for_memory(outcome: Auto, rows: usize) {
    match outcome {
        Auto::Eager(r) | Auto::Streamed(r) => assert_eq!(r.len(), rows),
        Auto::Refused(e) => assert!(refused_for_memory(&e), "{e}"),
        Auto::CursorFailed(n, e) => assert!(refused_for_memory(&e), "{e} after {n} rows"),
    }
}

/// A hash join keeps its build rows and a hash index over them, whose buckets and row
/// arrays outweigh the rows. A LIMIT pulls its input in both modes (item 827), so both
/// hold the index of one whole input: neither answers within a pool too small for it,
/// and both answer within one that holds it.
#[test]
fn a_hash_join_whose_index_does_not_fit_fails_for_memory_without_spill() {
    let mut data = String::new();
    // each UNION below has 65,537 rows, four to a key
    for i in 0..65_537 {
        let k = i / 4;
        let p = if i % 2 == 0 { "p" } else { "q" };
        data.push_str(&format!("<urn:a:{i}> <urn:{p}> <urn:k:{k}> .\n"));
    }
    let s = store(data);
    let q = "SELECT * {
        { { ?x <urn:p> ?k } UNION { ?x <urn:q> ?k } }
        { { ?y <urn:p> ?k } UNION { ?y <urn:q> ?k } }
        VALUES ?v { 1 2 3 4 5 6 7 8 9 10 } } LIMIT 1";
    // the index of one 65,537-row input alone takes about 4 MiB
    let small = pooled(4 << 20);
    assert!(query(s.snapshot(), q, &small).is_err());
    assert_answered_or_refused_for_memory(automatic(&s, q, &small), 1);
    let opts = pooled(10 << 20);
    // the eager result holds its pool memory until it drops
    let eager = query(s.snapshot(), q, &opts)
        .unwrap_or_else(|e| panic!("eager: {e}"))
        .len();
    assert_eq!(eager, 1);
    match automatic(&s, q, &opts) {
        Auto::Eager(rows) | Auto::Streamed(rows) => assert_eq!(rows.len(), 1),
        other => panic!("automatic execution failed a query that eager answers: {other:?}"),
    }
}

/// A cross product holds one input whole and streams the other, so a LIMIT over it holds
/// the smaller input, here ten VALUES rows, rather than the whole of a 262,145-row join.
#[test]
fn a_limited_cross_product_holds_its_smaller_input() {
    use sparkles_core::sparql::{PlanInfo, query_with_plan};
    let mut data = String::new();
    for i in 0..65_537 {
        let k = i / 4;
        let p = if i % 2 == 0 { "p" } else { "q" };
        data.push_str(&format!("<urn:a:{i}> <urn:{p}> <urn:k:{k}> .\n"));
    }
    let s = store(data);
    let q = "SELECT * {
        { { ?x <urn:p> ?k } UNION { ?x <urn:q> ?k } }
        { { ?y <urn:p> ?k } UNION { ?y <urn:q> ?k } }
        VALUES ?v { 1 2 3 4 5 6 7 8 9 10 } } LIMIT 1";
    let r = query_with_plan(s.snapshot(), q, &budget(64 << 20)).unwrap();
    assert_eq!(r.len(), 1);
    fn find<'a>(p: &'a PlanInfo, operator: &str) -> Option<&'a PlanInfo> {
        if p.operator == operator {
            return Some(p);
        }
        p.children.iter().find_map(|c| find(c, operator))
    }
    let plan = r.plan();
    let cross = find(plan, "CartesianProduct").expect("a cross product with the VALUES");
    let join = find(cross, "HashJoin").expect("the join of the two unions");
    assert!(
        join.actual_rows < 1000,
        "{}",
        serde_json::to_string(plan).unwrap()
    );
    // the join's build input and index, not its 262,145 output rows
    assert!(r.mem_peak_bytes < 12 << 20, "{}", r.mem_peak_bytes);
}

/// A LIMIT pulls its input through cursor operators, which keep a copy of the plan,
/// such as its table of values. The copy is charged in eager execution as a cursor's
/// plan is in streaming execution, so both refuse a budget that the table outgrows and
/// both answer within one that holds it.
#[test]
fn a_pulled_limit_charges_its_copy_of_the_plan() {
    let s = store("<urn:s> <urn:p> 99999 .\n".into());
    let values: String = (0..100_000).map(|i| format!("{i} ")).collect();
    // the table of values holds 800 KB
    let q = format!("SELECT ?s {{ VALUES ?x {{ {values} }} ?s <urn:p> ?x }} LIMIT 1");
    for mode in [ExecutionMode::Eager, ExecutionMode::Streaming] {
        let refused = query_execution(
            s.snapshot(),
            &q,
            &budget(512 << 10),
            &CursorOptions::default(),
            mode,
        );
        assert!(
            matches!(&refused, Err(sparkles_core::Error::BudgetExceeded(b)) if b.kind == sparkles_core::BudgetKind::Memory),
            "{mode:?}: {:?}",
            refused.as_ref().err()
        );
        let answered = match query_execution(
            s.snapshot(),
            &q,
            &budget(16 << 20),
            &CursorOptions::default(),
            mode,
        )
        .unwrap()
        {
            QueryExecution::Select(mut c) => {
                let mut n = 0;
                while let Some(b) = c.next_batch().unwrap() {
                    n += b.len();
                }
                n
            }
            QueryExecution::Eager(r) => r.result().len(),
            _ => unreachable!("a SELECT"),
        };
        assert_eq!(answered, 1, "{mode:?}");
    }
}

/// A COUNT(DISTINCT *) keeps every distinct input row although it answers one row, so a
/// million-row input does not fit a small pool whether it streams or not.
#[test]
fn a_distinct_aggregate_over_a_large_input_fails_for_memory_without_spill() {
    let mut data = String::new();
    for i in 0..1_000 {
        data.push_str(&format!("<urn:s:{i}> <urn:p> {i} .\n"));
    }
    let s = store(data);
    let q = "SELECT ?n {
        { SELECT (COUNT(DISTINCT *) AS ?n) { ?a <urn:p> ?b . ?c <urn:p> ?d } }
        UNION { VALUES ?n { 0 } } }";
    assert_answered_or_refused_for_memory(automatic(&s, q, &pooled(16 << 20)), 2);
}

/// GROUP_CONCAT keeps text whose length the row estimates do not tell, and a
/// concatenation that outgrows the pool fails for memory.
#[test]
fn a_group_concat_over_a_large_input_fails_for_memory_without_spill() {
    let mut data = String::new();
    for i in 0..1_000 {
        data.push_str(&format!(
            "<urn:s:{i}> <urn:p> \"a value long enough to outgrow the pool, number {i}\" .\n"
        ));
    }
    let s = store(data);
    let q = "SELECT ?all {
        { SELECT (GROUP_CONCAT(?b) AS ?all) { ?a <urn:p> ?b . ?c <urn:p> ?d } }
        UNION { VALUES ?all { 0 } } }";
    assert_answered_or_refused_for_memory(automatic(&s, q, &pooled(16 << 20)), 2);
}

/// A BIND that generates a new term for every row grows the query-local vocabulary by a
/// term per row, which the query keeps until it ends. A million such rows do not fit a
/// small budget, so the cursor fails for memory once the vocabulary outgrows it.
#[test]
fn a_bind_that_generates_a_term_per_row_fails_for_memory_without_spill() {
    let mut data = String::new();
    for i in 0..1_000 {
        data.push_str(&format!("<urn:s:{i}> <urn:p> <urn:o:{i}> .\n"));
    }
    let s = store(data);
    let q = "SELECT (STRUUID() AS ?u) { ?a <urn:p> ?b . ?c <urn:p> ?d }";
    assert_answered_or_refused_for_memory(automatic(&s, q, &pooled(16 << 20)), 1_000_000);
}

/// A BIND of a variable generates no term, so the product it extends still streams
/// within a budget that its eager form outgrows.
#[test]
fn a_bind_of_a_variable_over_a_large_product_still_streams() {
    let mut data = String::new();
    for i in 0..1_000 {
        data.push_str(&format!("<urn:s:{i}> <urn:p> <urn:o:{i}> .\n"));
    }
    let s = store(data);
    let q = "SELECT (COUNT(*) AS ?n) {
        { ?a <urn:p> ?b . ?c <urn:p> ?d BIND(?b AS ?e) } UNION { ?a <urn:p> ?b } }";
    match automatic(&s, q, &budget(16 << 20)) {
        Auto::Streamed(rows) | Auto::Eager(rows) => {
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0][0],
                Some(Term::Literal(oxrdf::Literal::from(1_001_000i64)))
            );
        }
        other => panic!("{other:?}"),
    }
}

/// A Cartesian product has no key, so it builds no hash index, and counting one would
/// keep a count over the product eager, where it does not fit.
#[test]
fn a_count_over_a_keyless_product_still_streams() {
    let mut data = String::new();
    for i in 0..1_000 {
        data.push_str(&format!("<urn:a:{i}> <urn:p> {i} .\n"));
    }
    for i in 0..80_000 {
        data.push_str(&format!("<urn:c:{i}> <urn:q> {i} .\n"));
    }
    let s = store(data);
    let q = "SELECT ?n {
        { SELECT (COUNT(*) AS ?n) { ?a <urn:p> ?b . ?c <urn:q> ?d } }
        UNION { VALUES ?n { 0 } } }";
    match automatic(&s, q, &budget(8 << 20)) {
        Auto::Streamed(rows) => {
            assert_eq!(rows.len(), 2);
            assert!(
                rows.iter()
                    .any(|r| r[0] == Some(Term::Literal(oxrdf::Literal::from(80_000_000i64))))
            );
        }
        other => panic!("not streamed: {other:?}"),
    }
}
