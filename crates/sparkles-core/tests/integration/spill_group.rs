//! Cursor groupings and DISTINCT that pass the rows that do not fit to later passes
//! through spill files (X08 §6.5).
use oxrdfio::RdfFormat;
use sparkles_core::io::Source;
use sparkles_core::sparql::{CursorOptions, FallbackPolicy, QueryOptions, query, select_cursor};
use sparkles_core::spill::{Spill, SpillOptions};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::{BudgetKind, Error};
use std::sync::Arc;

/// A store without the full-result cache, so that every run of a query in these tests
/// exercises its operators, whichever run came before it.
fn uncached() -> StoreOptions {
    StoreOptions {
        result_cache_bytes: 0,
        ..Default::default()
    }
}

/// `groups` subjects with three values each, written in an order unrelated to the
/// subjects, and a label on every other subject.
fn store(groups: usize) -> Store {
    let s = Store::in_memory(uncached());
    let n = groups * 3;
    let data = (0..n)
        .map(|i| {
            let k = (i * 7919) % n;
            let mut line = format!("<urn:s:{}> <urn:p> {} .\n", k % groups, k % 97);
            if k.is_multiple_of(2) {
                line.push_str(&format!(
                    "<urn:s:{}> <urn:t> \"t{}\" .\n",
                    k % groups,
                    k % 5
                ));
            }
            line
        })
        .collect::<String>();
    s.load(&[Source::from_bytes(
        data.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn spill(dir: &std::path::Path) -> Arc<Spill> {
    Spill::open(&SpillOptions {
        dir: dir.to_path_buf(),
        max_bytes: 4 << 30,
        query_bytes: 4 << 30,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap()
}

/// The rows of `q` as a sorted bag, and the cursor's plan.
fn run(
    s: &Store,
    q: &str,
    memory: u64,
    spill: Option<Arc<Spill>>,
) -> Result<(Vec<String>, String), Error> {
    let opts = QueryOptions {
        max_memory_bytes: Some(memory),
        spill,
        ..Default::default()
    };
    let cursor = CursorOptions {
        batch_rows: 1000,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };
    let mut c = select_cursor(s.snapshot(), q, &opts, &cursor)?;
    let mut rows = Vec::new();
    while let Some(b) = c.next_batch()? {
        for i in 0..b.len() {
            rows.push(format!("{:?}", b.row(i).unwrap().values()));
        }
    }
    rows.sort();
    Ok((rows, c.plan_json()?))
}

fn eager(s: &Store, q: &str) -> Vec<String> {
    let mut rows: Vec<String> = query(s.snapshot(), q, &Default::default())
        .unwrap()
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| format!("{r:?}"))
        .collect();
    rows.sort();
    rows
}

const MEMORY: u64 = 4 << 20;

#[test]
fn spilled_groupings_match_eager_aggregates() {
    let s = store(20_000);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    for (q, memory) in [
        (
            "SELECT ?s (COUNT(*) AS ?n) (SUM(?v) AS ?sum) (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) \
             (AVG(?v * 2) AS ?avg) (SAMPLE(?v) AS ?any) { ?s <urn:p> ?v } GROUP BY ?s",
            MEMORY,
        ),
        (
            "SELECT ?s (GROUP_CONCAT(STR(?v); separator=\",\") AS ?all) \
             (COUNT(DISTINCT ?v) AS ?d) (COUNT(DISTINCT *) AS ?rows) { ?s <urn:p> ?v } GROUP BY ?s",
            MEMORY,
        ),
        (
            "SELECT ?s ?t (COUNT(?v) AS ?n) { ?s <urn:p> ?v OPTIONAL { ?s <urn:t> ?t } } \
             GROUP BY ?s ?t",
            // The compact two-key count fits in 2 MiB without spilling.
            1 << 20,
        ),
    ] {
        let expected = eager(&s, q);
        match run(&s, q, memory, None) {
            Err(Error::BudgetExceeded(b)) => assert_eq!(b.kind, BudgetKind::Memory, "{q}"),
            other => panic!(
                "{q}: expected a memory budget error, got {:?}",
                other.map(|r| r.0.len())
            ),
        }
        let (rows, plan) = run(&s, q, memory, Some(spill.clone())).unwrap();
        assert_eq!(rows.len(), expected.len(), "{q}");
        assert_eq!(rows, expected, "{q}");
        assert!(plan.contains("\"spillPasses\""), "{q}: {plan}");
        assert_eq!(spill.reserved_bytes(), 0, "{q}");
    }
    // Nothing but the marker is left.
    for process in std::fs::read_dir(tmp.path()).unwrap() {
        let names: Vec<_> = std::fs::read_dir(process.unwrap().path())
            .unwrap()
            .map(|f| f.unwrap().file_name())
            .collect();
        assert_eq!(names, ["SPARKLES-SPILL"]);
    }
}

/// An eager grouping whose groups do not fit the memory budget of a query that may spill
/// runs again as the cursor's grouping over its input, which spills in partitions, and
/// returns the cursor's answer.
#[test]
fn an_eager_grouping_whose_groups_do_not_fit_spills_in_partitions() {
    use sparkles_core::sparql::{ExecutionMode, QueryExecution, query_execution};
    let s = store(20_000);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    // The outer aggregates sum up the groups, so that the answer is small.
    // Bind `?k` so the grouping key is unsorted and exercises hash-table spill rather than
    // the O(1)-state sorted-run grouping fast path.
    let q = "SELECT (COUNT(*) AS ?groups) (SUM(?n) AS ?rows) (SUM(?sum) AS ?total) \
             (SUM(?hi) AS ?his) (SUM(STRLEN(?all)) AS ?text) (SUM(?any) AS ?samples) { \
             SELECT ?k (COUNT(*) AS ?n) (SUM(?v) AS ?sum) (MAX(?v) AS ?hi) \
             (GROUP_CONCAT(STR(?v); separator=\",\") AS ?all) (SAMPLE(?v) AS ?any) \
             { ?s <urn:p> ?v BIND(?s AS ?k) } GROUP BY ?k }";
    let opts = QueryOptions {
        max_memory_bytes: Some(MEMORY),
        spill: Some(spill.clone()),
        no_cache: true,
        ..Default::default()
    };
    let cursor = CursorOptions::default();
    let execution = query_execution(s.snapshot(), q, &opts, &cursor, ExecutionMode::Eager).unwrap();
    let plan = execution.plan_json().unwrap();
    let QueryExecution::Eager(r) = execution else {
        panic!("an eager result: {plan}");
    };
    let rows: Vec<String> = r
        .result()
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| format!("{r:?}"))
        .collect();
    assert_eq!(rows, eager(&s, q));
    assert!(rows[0].contains("20000"), "{rows:?}");
    assert!(plan.contains("partitioned to disk"), "{plan}");
    assert_eq!(spill.reserved_bytes(), 0);
}

#[test]
fn groupings_that_fit_never_spill() {
    let s = store(500);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let q = "SELECT ?s (COUNT(*) AS ?n) { ?s <urn:p> ?v } GROUP BY ?s";
    let (rows, plan) = run(&s, q, 64 << 20, Some(spill.clone())).unwrap();
    assert_eq!(rows, eager(&s, q));
    assert!(!plan.contains("spillPasses"), "{plan}");
    assert_eq!(spill.written_bytes(), 0);
}

#[test]
fn a_grouping_without_keys_never_spills() {
    let s = store(20_000);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let q = "SELECT (COUNT(*) AS ?n) (SUM(?v) AS ?sum) { ?s <urn:p> ?v }";
    let (rows, _) = run(&s, q, MEMORY, Some(spill.clone())).unwrap();
    assert_eq!(rows, eager(&s, q));
    assert_eq!(spill.written_bytes(), 0);
}

#[test]
fn spilled_distinct_emits_each_row_once() {
    let s = store(20_000);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    for q in [
        // UNION concatenates its arms, so the input has no order to keep
        "SELECT DISTINCT ?s { { ?s <urn:p> ?v } UNION { ?s <urn:t> ?t } }",
        "SELECT DISTINCT ?s ?v { { ?s <urn:p> ?v } UNION { ?s <urn:p> ?v } }",
        "SELECT DISTINCT ?s ?x { { ?s <urn:p> ?x } UNION { ?s <urn:t> ?x } }",
    ] {
        let expected = eager(&s, q);
        let memory = 256 << 10;
        if let Ok((rows, plan)) = run(&s, q, memory, None) {
            panic!(
                "{q}: expected a memory budget error, got {} rows: {plan}",
                rows.len()
            );
        }
        let (rows, plan) = run(&s, q, memory, Some(spill.clone())).unwrap();
        assert_eq!(rows, expected, "{q}");
        assert!(plan.contains("\"spillPasses\""), "{q}: {plan}");
        assert_eq!(spill.reserved_bytes(), 0, "{q}");
    }
}

/// The rows of `q` in the order the cursor gives them.
fn run_in_order(
    s: &Store,
    q: &str,
    memory: u64,
    spill: Option<Arc<Spill>>,
) -> Result<Vec<String>, Error> {
    let opts = QueryOptions {
        max_memory_bytes: Some(memory),
        spill,
        ..Default::default()
    };
    let cursor = CursorOptions {
        batch_rows: 1000,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };
    let mut c = select_cursor(s.snapshot(), q, &opts, &cursor)?;
    let mut rows = Vec::new();
    while let Some(b) = c.next_batch()? {
        for i in 0..b.len() {
            rows.push(format!("{:?}", b.row(i).unwrap().values()));
        }
    }
    Ok(rows)
}

/// A DISTINCT above an ORDER BY keeps the order. With spill on it is moved below the sort
/// and may spill there. A DISTINCT that stays above the sort never sends rows to a later
/// pass, since rows read back from disk would come after rows that sort after them, and
/// it fails on memory when its set does not fit rather than answer out of order.
#[test]
fn distinct_over_order_by_keeps_the_order_or_fails() {
    let s = store(20_000);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    for q in [
        "SELECT DISTINCT ?s { { ?s <urn:p> ?v } UNION { ?s <urn:t> ?t } } ORDER BY ?s",
        "SELECT DISTINCT ?s ?v { { ?s <urn:p> ?v } UNION { ?s <urn:p> ?v } } \
         ORDER BY DESC(?v) ?s",
        "SELECT DISTINCT ?s ?v { { ?s <urn:p> ?v } UNION { ?s <urn:p> ?v } } \
         ORDER BY DESC(?v) ?s LIMIT 5 OFFSET 30000",
        "SELECT ?s { { SELECT DISTINCT ?s { { ?s <urn:p> ?v } UNION { ?s <urn:t> ?t } } \
         ORDER BY ?s LIMIT 10 OFFSET 15000 } }",
    ] {
        let expected: Vec<String> = query(s.snapshot(), q, &Default::default())
            .unwrap()
            .rows()
            .unwrap()
            .into_iter()
            .map(|r| format!("{r:?}"))
            .collect();
        for memory in [256 << 10, 64 << 20] {
            match run_in_order(&s, q, memory, Some(spill.clone())) {
                Ok(rows) => {
                    let first = rows.iter().zip(&expected).position(|(a, b)| a != b);
                    assert_eq!(
                        (rows.len(), first),
                        (expected.len(), None),
                        "{q} under {memory} bytes"
                    );
                }
                Err(Error::BudgetExceeded(b)) => {
                    assert_eq!(b.kind, BudgetKind::Memory, "{q}");
                    assert!(memory < 64 << 20, "{q} fails with room to spare");
                }
                Err(e) => panic!("{q}: {e}"),
            }
        }
        assert_eq!(spill.reserved_bytes(), 0, "{q}");
    }
}

/// `SELECT DISTINCT … ORDER BY` whose sort keys are projected deduplicates below the
/// sort when the query may spill, so the DISTINCT spills and the rows keep the order an
/// in-memory run gives, ties included. A key that is not projected keeps the DISTINCT
/// above the sort, which still keeps the order or fails on memory.
#[test]
fn distinct_below_order_by_spills_and_keeps_the_order() {
    let s = store(20_000);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let opts = |memory: u64, spill: Option<Arc<Spill>>| QueryOptions {
        max_memory_bytes: Some(memory),
        spill,
        ..Default::default()
    };
    let ordered = |q: &str, memory: u64, spill: Option<Arc<Spill>>| {
        let cursor = CursorOptions {
            batch_rows: 1000,
            fallback: FallbackPolicy::RejectMaterialization,
            ..Default::default()
        };
        let mut c = select_cursor(s.snapshot(), q, &opts(memory, spill), &cursor)?;
        let mut rows = Vec::new();
        while let Some(b) = c.next_batch()? {
            for i in 0..b.len() {
                rows.push(format!("{:?}", b.row(i).unwrap().values()));
            }
        }
        Ok::<_, Error>((rows, c.plan_json()?))
    };
    for q in [
        "SELECT DISTINCT ?s { { ?s <urn:p> ?v } UNION { ?s <urn:t> ?t } } ORDER BY ?s",
        // Many ties on the first key, decided by the second or by input order.
        "SELECT DISTINCT ?s ?v { { ?s <urn:p> ?v } UNION { ?s <urn:p> ?v } } \
         ORDER BY DESC(?v)",
        "SELECT DISTINCT ?s ?v { { ?s <urn:p> ?v } UNION { ?s <urn:p> ?v } } \
         ORDER BY (?v * 2) STR(?s) LIMIT 50 OFFSET 30000",
        "SELECT ?s { { SELECT DISTINCT ?s { { ?s <urn:p> ?v } UNION { ?s <urn:t> ?t } } \
         ORDER BY ?s LIMIT 10 OFFSET 15000 } }",
    ] {
        let (expected, _) = ordered(q, 256 << 20, None).unwrap();
        let eager: Vec<String> = query(s.snapshot(), q, &Default::default())
            .unwrap()
            .rows()
            .unwrap()
            .into_iter()
            .map(|r| format!("{r:?}"))
            .collect();
        assert_eq!(expected, eager, "{q}");
        let (rows, plan) =
            ordered(q, 512 << 10, Some(spill.clone())).unwrap_or_else(|e| panic!("{q}: {e}"));
        let first = rows.iter().zip(&expected).position(|(a, b)| a != b);
        assert_eq!((rows.len(), first), (expected.len(), None), "{q}");
        assert!(plan.contains("below the ORDER BY"), "{q}: {plan}");
        assert!(plan.contains("\"spillPasses\""), "{q}: {plan}");
        assert_eq!(spill.reserved_bytes(), 0, "{q}");
    }
    // A key that is not projected: the DISTINCT stays above the sort.
    let q = "SELECT DISTINCT ?s { ?s <urn:p> ?v } ORDER BY ?v ?s";
    let (expected, _) = ordered(q, 256 << 20, None).unwrap();
    match ordered(q, 512 << 10, Some(spill.clone())) {
        Ok((rows, plan)) => {
            assert_eq!(rows, expected, "{q}");
            assert!(!plan.contains("below the ORDER BY"), "{q}: {plan}");
        }
        Err(Error::BudgetExceeded(b)) => assert_eq!(b.kind, BudgetKind::Memory),
        Err(e) => panic!("{q}: {e}"),
    }
}

/// GROUP_CONCAT joins a group's values in the order its input gives them, so an ordered
/// subquery orders the concatenation, as in Jena. A streamed grouping keeps that order
/// whether it fits in memory or passes groups to later passes.
#[test]
fn group_concat_follows_an_ordered_subquery_in_every_mode() {
    let s = store(20_000);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    for q in [
        "SELECT ?s (GROUP_CONCAT(STR(?v); separator=\",\") AS ?all) \
         { { SELECT ?s ?v { ?s <urn:p> ?v } ORDER BY DESC(?v) } } GROUP BY ?s",
        "SELECT ?s (GROUP_CONCAT(STR(?v); separator=\",\") AS ?all) \
         { { SELECT ?s ?v { ?s <urn:p> ?v } ORDER BY ?v } } GROUP BY ?s",
    ] {
        let expected = eager(&s, q);
        // Every concatenation of the eager answer is in the subquery's order.
        let descending = q.contains("DESC");
        let mut checked = 0;
        for row in &expected {
            let start =
                row.find("String(\"").unwrap_or_else(|| panic!("{row}")) + "String(\"".len();
            let all = &row[start..start + row[start..].find('"').unwrap()];
            let values: Vec<i64> = all.split(',').map(|v| v.parse().unwrap()).collect();
            let mut sorted = values.clone();
            sorted.sort_unstable();
            if descending {
                sorted.reverse();
            }
            assert_eq!(values, sorted, "{q}: {row}");
            checked += usize::from(values.len() > 1 && values[0] != values[values.len() - 1]);
        }
        assert!(checked > 1000, "{q}");
        // At 4 MiB only ORDER BY spills. Force the grouping to partition too.
        for (memory, spill) in [(64 << 20, None), (2 << 20, Some(spill.clone()))] {
            let spills = spill.is_some();
            let (rows, plan) = run(&s, q, memory, spill).unwrap();
            assert_eq!(rows, expected, "{q} under {memory} bytes");
            assert_eq!(plan.contains("\"spillPasses\""), spills, "{q}: {plan}");
        }
    }
}

/// A DISTINCT never spills above an ORDER BY that reaches it through a join, MINUS,
/// OPTIONAL or EXISTS that passes its first input's order on, so a spilled cursor gives
/// the rows in the order the same cursor gives them in memory.
#[test]
fn distinct_over_a_join_of_an_ordered_subquery_keeps_the_order_or_fails() {
    let s = store(20_000);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let ordered = "{ SELECT ?s ?v { ?s <urn:p> ?v } ORDER BY DESC(?v) ?s }";
    for q in [
        format!("SELECT DISTINCT ?s ?v ?t {{ {ordered} ?s <urn:t> ?t }}"),
        format!("SELECT DISTINCT ?s ?v ?t {{ {ordered} OPTIONAL {{ ?s <urn:t> ?t }} }}"),
        format!("SELECT DISTINCT ?s ?v {{ {ordered} MINUS {{ ?s <urn:t> \"t1\" }} }}"),
        format!("SELECT DISTINCT ?s ?v {{ {ordered} FILTER EXISTS {{ ?s <urn:t> ?t }} }}"),
        "SELECT DISTINCT ?s ?l { { SELECT ?s { ?s <urn:p> ?v } ORDER BY ?s LIMIT 100 } \
         ?s <urn:t> ?l }"
            .to_string(),
    ] {
        let expected = run_in_order(&s, &q, 256 << 20, None).unwrap();
        for memory in [512 << 10, 2 << 20, 8 << 20] {
            let r = run_in_order(&s, &q, memory, Some(spill.clone()));
            match r {
                Ok(rows) => {
                    let first = rows.iter().zip(&expected).position(|(a, b)| a != b);
                    assert_eq!((rows.len(), first), (expected.len(), None), "{q}");
                }
                Err(Error::BudgetExceeded(b)) => assert_eq!(b.kind, BudgetKind::Memory, "{q}"),
                Err(e) => panic!("{q}: {e}"),
            }
        }
        assert_eq!(spill.reserved_bytes(), 0, "{q}");
    }
}

/// A DISTINCT over input ordered on some of its columns holds the rows of one run of the
/// first order column at a time (item 93). Its set no longer grows with the whole input,
/// so it fits a budget that the whole set exceeds, without spill, and keeps the order.
#[test]
fn distinct_over_partly_ordered_input_holds_one_run() {
    let s = store(60_000);
    // The merge join on ?s comes ordered on ?s, and ?t is not in that order. Each pair
    // comes once for each of the subject's three values.
    let q = "SELECT DISTINCT ?s ?t { ?s <urn:p> ?v . ?s <urn:t> ?t }";
    let expected = eager(&s, q);
    assert_eq!(expected.len(), 30_000);
    let unlimited = run_in_order(&s, q, 256 << 20, None).unwrap();
    assert_eq!(sorted(unlimited.clone()), expected);
    // The set of all 30,000 pairs takes more than 256 KiB, and the set of one subject's
    // pairs a few hundred bytes.
    let small = run_in_order(&s, q, 256 << 10, None).unwrap();
    assert_eq!(small, unlimited);
}

fn sorted(mut rows: Vec<String>) -> Vec<String> {
    rows.sort();
    rows
}

/// A SUM or AVG of integers is found in every row order when its result fits an
/// `xsd:integer`, and adding a decimal to a sum past that range does not fail in one
/// order only. A grouping that no aggregate's order matters to lets a spilled join below
/// it emit its rows in another order than in memory (item 93), so such a sum used to be
/// unbound in one order and 1 in another.
#[test]
fn integer_sums_do_not_depend_on_the_order_of_their_rows() {
    let s = Store::in_memory(uncached());
    let max = i64::MAX;
    let orders = [
        format!("-{max} {max} 1"),
        format!("{max} 1 -{max}"),
        format!("1 {max} -{max}"),
    ];
    let mut answers = Vec::new();
    for values in &orders {
        for q in [
            format!("SELECT (SUM(?x) AS ?s) (AVG(?x) AS ?a) {{ VALUES ?x {{ {values} }} }}"),
            format!("SELECT (SUM(?x) AS ?s) {{ VALUES ?x {{ {values} {max} 1.5 }} }}"),
            format!("SELECT (SUM(?x) AS ?s) {{ VALUES ?x {{ 1.5 {max} {values} }} }}"),
        ] {
            answers.push(eager(&s, &q));
        }
    }
    assert!(
        answers[0][0].starts_with("[Some(Literal(Literal(TypedLiteral { value: \"1\","),
        "{:?}",
        answers[0]
    );
    for (i, a) in answers.iter().enumerate() {
        assert_eq!(a, &answers[i % 3], "order {}", i / 3);
    }
    assert_eq!(answers[1], answers[2]);
    assert!(
        answers[1][0].contains("9223372036854775809.5"),
        "{:?}",
        answers[1]
    );
}

/// A group whose rows take more than the whole memory budget lands, with all of its rows,
/// in one partition, and the pass that reads that partition takes it whole. Its running
/// state stays small, so the answer is the eager one. A group whose own state, such as a
/// DISTINCT set or a GROUP_CONCAT text, exceeds the budget cannot be split and fails.
#[test]
fn a_group_larger_than_its_partition_is_aggregated_whole() {
    let s = Store::in_memory(uncached());
    let small = 20_000;
    let big = 300_000;
    let n = small * 3 + big;
    let data = (0..n)
        .map(|i| {
            let k = (i * 7919) % n;
            if k < big {
                format!("<urn:s:{}> <urn:p> {} .\n", small / 2, 1000 + k)
            } else {
                let k = k - big;
                format!("<urn:s:{}> <urn:p> {} .\n", k % small, k % 97)
            }
        })
        .collect::<String>();
    s.load(&[Source::from_bytes(
        data.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let q = "SELECT ?s (COUNT(*) AS ?n) (SUM(?v) AS ?sum) (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) \
             (AVG(?v) AS ?avg) (SAMPLE(?v) AS ?any) { ?s <urn:p> ?v } GROUP BY ?s";
    let expected = eager(&s, q);
    assert_eq!(expected.len(), small);
    let count = format!("value: \"{}\"", big + 3);
    assert!(
        expected.iter().any(|r| r.contains(&count)),
        "the large group's count {count}"
    );
    match run(&s, q, MEMORY, None) {
        Err(Error::BudgetExceeded(b)) => assert_eq!(b.kind, BudgetKind::Memory),
        other => panic!(
            "expected a memory budget error, got {:?}",
            other.map(|r| r.0.len())
        ),
    }
    let (rows, plan) = run(&s, q, MEMORY, Some(spill.clone())).unwrap();
    assert_eq!(rows, expected);
    assert!(plan.contains("\"spillPasses\""), "{plan}");
    assert_eq!(spill.reserved_bytes(), 0);
}

/// An eager parallel grouping (`>= PAR_THRESHOLD` rows on multiple threads) whose charged
/// state or non-inline double finalization exceeds the memory budget must hand off cleanly
/// through `group_or_spill` without latching `ctx.memory_failure`.
#[test]
fn parallel_eager_grouping_hands_off_cleanly_to_spill() {
    use sparkles_core::sparql::{ExecutionMode, QueryExecution, query_execution};
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();

    // 1. High-cardinality eager grouping (60,000 rows, 20,000 groups) on 4 threads.
    // Bind `?k` so the input is unsorted on the group key and enters `par::whole`.
    let s = store(20_000);
    let tmp = tempfile::tempdir().unwrap();
    let sp = spill(tmp.path());
    let q = "SELECT (COUNT(*) AS ?groups) (SUM(?n) AS ?rows) (SUM(?sum) AS ?total) { \
             SELECT ?k (COUNT(*) AS ?n) (SUM(?v) AS ?sum) { ?s <urn:p> ?v BIND(?s AS ?k) } GROUP BY ?k }";
    let expected = eager(&s, q);
    let opts = QueryOptions {
        // A whole input with exact column credit can fit at 4 MiB.
        // Exercise the partitioner with less room for the group table.
        max_memory_bytes: Some(3 << 20),
        spill: Some(sp.clone()),
        no_cache: true,
        ..Default::default()
    };
    let cursor = CursorOptions::default();
    let (rows, plan) = pool.install(|| {
        let execution =
            query_execution(s.snapshot(), q, &opts, &cursor, ExecutionMode::Eager).unwrap();
        let plan = execution.plan_json().unwrap();
        let QueryExecution::Eager(r) = execution else {
            panic!("expected eager result: {plan}");
        };
        let rows: Vec<String> = r
            .result()
            .rows()
            .unwrap()
            .into_iter()
            .map(|r| format!("{r:?}"))
            .collect();
        (rows, plan)
    });
    assert_eq!(rows, expected);
    assert!(plan.contains("partitioned to disk"), "{plan}");
    assert_eq!(sp.reserved_bytes(), 0);

    // 2. Non-inline tiny-double AVG(?v) eager grouping (8,192 groups × 2 rows = 16,384 rows):
    // tight memory forces `group_or_spill` retry; unlatched fallible interning lets spill
    // complete cleanly and match the unconstrained eager result.
    let ds = Store::in_memory(uncached());
    let tiny_base = (1e-250_f64).to_bits();
    let mut data = String::new();
    for k in 0..8_192usize {
        let x = f64::from_bits(tiny_base + ((k as u64) << 4) + 1);
        data.push_str(&format!(
            "<urn:d:{k}> <urn:v> \"{x}\"^^<http://www.w3.org/2001/XMLSchema#double> .\n"
        ));
        data.push_str(&format!(
            "<urn:d:{k}> <urn:v> \"0.0\"^^<http://www.w3.org/2001/XMLSchema#double> .\n"
        ));
    }
    ds.load(&[Source::from_bytes(
        data.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let q_avg = "SELECT (COUNT(*) AS ?groups) { \
                 SELECT ?k (AVG(?v) AS ?avg) { ?s <urn:v> ?v BIND(?s AS ?k) } GROUP BY ?k }";
    let expected_avg = eager(&ds, q_avg);
    let opts_avg = QueryOptions {
        max_memory_bytes: Some(4 << 20),
        spill: Some(sp.clone()),
        no_cache: true,
        ..Default::default()
    };
    let (rows_avg, plan_avg) = pool.install(|| {
        let execution = query_execution(
            ds.snapshot(),
            q_avg,
            &opts_avg,
            &cursor,
            ExecutionMode::Eager,
        )
        .unwrap();
        let plan = execution.plan_json().unwrap();
        let QueryExecution::Eager(r) = execution else {
            panic!("expected eager result: {plan}");
        };
        let rows: Vec<String> = r
            .result()
            .rows()
            .unwrap()
            .into_iter()
            .map(|r| format!("{r:?}"))
            .collect();
        (rows, plan)
    });
    assert_eq!(rows_avg, expected_avg);
    assert!(plan_avg.contains("partitioned to disk"), "{plan_avg}");
    assert_eq!(sp.reserved_bytes(), 0);
}

#[test]
fn ordered_distinct_runs_keep_equal_numeric_ids_across_batches() {
    let s = Store::in_memory(uncached());
    let q = "SELECT DISTINCT ?k ?a WHERE {
        { SELECT ?k ?a ?n WHERE { VALUES (?k ?a ?n) {
            (1 7 1) (1.0 9 2) (1 7 3) (1.0 9 4) (2 7 5) (2 7 6)
        } } ORDER BY ?k ?n }
    }";
    let expected: Vec<_> = query(s.snapshot(), q, &Default::default())
        .unwrap()
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| format!("{r:?}"))
        .collect();
    assert_eq!(expected.len(), 3);
    let mut c = select_cursor(
        s.snapshot(),
        q,
        &QueryOptions::default(),
        &CursorOptions {
            batch_rows: 1,
            fallback: FallbackPolicy::RejectMaterialization,
            ..Default::default()
        },
    )
    .unwrap();
    let mut got = Vec::new();
    while let Some(batch) = c.next_batch().unwrap() {
        for i in 0..batch.len() {
            got.push(format!("{:?}", batch.row(i).unwrap().values()));
        }
    }
    assert_eq!(got, expected);
}
