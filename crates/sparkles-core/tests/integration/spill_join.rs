//! Hash joins that partition their inputs to disk when the build input outgrows memory,
//! and merge joins that spool long runs of equal keys (X08 §6.3), checked against eager
//! execution and in-memory cursors.
use oxrdfio::RdfFormat;
use sparkles_core::io::Source;
use sparkles_core::sparql::{
    CursorOptions, CursorStatus, FallbackPolicy, Optimizations, QueryOptions, QueryResult, query,
    select_cursor,
};
use sparkles_core::spill::{Fault, Spill, SpillOptions};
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

/// `n` subjects `a` and `n` subjects `b`. Each `a` has a value `v` and, unless it is one
/// of every twenty, a key `p`. Each `b` has a value `w`, a label `l` and, unless it is
/// one of every twenty, a key `q`. With `heavy`, all keys are bound and exactly nine
/// keys in ten are one key on both sides; otherwise each key has about three subjects
/// on each side.
fn store(n: usize, heavy: bool) -> Store {
    let s = Store::in_memory(uncached());
    let key = |i: usize| {
        if heavy {
            if i.is_multiple_of(10) { i + 1 } else { 0 }
        } else {
            (i * 7919) % (n / 3).max(1)
        }
    };
    let mut data = String::new();
    for i in 0..n {
        let a = (i * 104_729) % n;
        data.push_str(&format!("<urn:a:{a}> <urn:v> {} .\n", a % 13));
        if heavy || !a.is_multiple_of(20) {
            data.push_str(&format!("<urn:a:{a}> <urn:p> <urn:k:{}> .\n", key(a)));
        }
        let b = (i * 15_485_863) % n;
        data.push_str(&format!("<urn:b:{b}> <urn:w> {} .\n", b % 11));
        data.push_str(&format!("<urn:b:{b}> <urn:l> \"label {b}\" .\n"));
        for x in 1..=3 {
            data.push_str(&format!("<urn:b:{b}> <urn:x{x}> {} .\n", b * x));
        }
        if heavy || b % 20 != 3 {
            data.push_str(&format!("<urn:b:{b}> <urn:q> <urn:k:{}> .\n", key(b * 7)));
        }
    }
    s.load(&[Source::from_bytes(
        data.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn spill_with(dir: &std::path::Path, encrypted: bool) -> Arc<Spill> {
    Spill::open(&SpillOptions {
        dir: dir.to_path_buf(),
        max_bytes: 4 << 30,
        query_bytes: 4 << 30,
        min_free_bytes: 0,
        encrypted,
    })
    .unwrap()
}

fn spill(dir: &std::path::Path) -> Arc<Spill> {
    spill_with(dir, false)
}

struct Run {
    rows: Vec<String>,
    /// The first column of each row, which holds the probe input's order.
    firsts: Vec<String>,
    plan: String,
    peak: u64,
}

/// The rows of `q` in the cursor's order, its plan and its memory peak.
fn run(
    s: &Store,
    q: &str,
    memory: u64,
    spill: Option<Arc<Spill>>,
    batch_rows: usize,
) -> Result<Run, Error> {
    let opts = QueryOptions {
        max_memory_bytes: Some(memory),
        spill,
        ..Default::default()
    };
    let cursor = CursorOptions {
        batch_rows,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };
    let mut c = select_cursor(s.snapshot(), q, &opts, &cursor)?;
    let mut rows = Vec::new();
    let mut firsts = Vec::new();
    while let Some(b) = c.next_batch()? {
        assert!(b.len() <= batch_rows);
        for i in 0..b.len() {
            let row = b.row(i).unwrap().values().to_vec();
            firsts.push(format!("{:?}", row[0]));
            rows.push(format!("{row:?}"));
        }
    }
    assert_eq!(c.status(), CursorStatus::Complete);
    Ok(Run {
        rows,
        firsts,
        plan: c.plan_json()?,
        peak: c.stats().mem_peak_bytes,
    })
}

fn sorted(mut rows: Vec<String>) -> Vec<String> {
    rows.sort();
    rows
}

fn eager(s: &Store, q: &str) -> Vec<String> {
    sorted(
        query(s.snapshot(), q, &Default::default())
            .unwrap()
            .rows()
            .unwrap()
            .into_iter()
            .map(|r| format!("{r:?}"))
            .collect(),
    )
}

/// This helper decodes the rows of the eager result `r` a thousand rows at a time and
/// returns them sorted. A decoded page is charged to the query's memory budget, so a
/// budget that holds the result's table need not hold its whole decoded answer at once.
/// A page that the budget refuses fails the test instead of leaving its rows out.
fn decoded(r: &QueryResult) -> Vec<String> {
    let mut rows = Vec::with_capacity(r.len());
    for start in (0..r.len()).step_by(1000) {
        let page = r
            .rows_range(start..(start + 1000).min(r.len()))
            .unwrap_or_else(|e| panic!("rows {start}.. of {}: {e:?}", r.len()));
        rows.extend(page.into_iter().map(|row| format!("{row:?}")));
    }
    sorted(rows)
}

/// The names in `dir`'s process directories other than their markers.
fn leftovers(dir: &std::path::Path) -> Vec<String> {
    let mut names = Vec::new();
    for process in std::fs::read_dir(dir).unwrap() {
        let process = process.unwrap().path();
        if process.is_dir() {
            for f in std::fs::read_dir(&process).unwrap() {
                let name = f.unwrap().file_name().to_string_lossy().into_owned();
                if name != "SPARKLES-SPILL" {
                    names.push(name);
                }
            }
        }
    }
    names
}

/// A counter of the hash join in a plan.
fn counter(plan: &str, name: &str) -> Option<u64> {
    let at = plan.find(&format!("\"{name}\":"))? + name.len() + 3;
    plan[at..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

const MEMORY: u64 = 1 << 20;

/// The named/default-graph shape of W3C dawg-optional-complex-3 has two rows,
/// but speculative output buffers of nested merges used to exhaust 1 MiB.
#[test]
fn nested_optional_with_a_named_graph_fits_a_small_budget_at_large_batch_caps() {
    let s = Store::in_memory(uncached());
    let data = r#"
        @prefix foaf: <http://xmlns.com/foaf/0.1/> .
        @prefix ex: <http://example.org/things#> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        _:a a foaf:Person; foaf:name "Eve"; ex:empId "9"^^xsd:integer .
        _:b a foaf:Person; foaf:name "Alice"; ex:empId "29"^^xsd:integer;
            ex:healthplan ex:HealthPlanD .
        _:c a foaf:Person; foaf:name "Fred"; ex:empId "27"^^xsd:integer .
        _:e foaf:name "Bob"; ex:empId "23"^^xsd:integer; ex:healthplan ex:HealthPlanC .
        _:f foaf:name "Bob"; ex:empId "30"^^xsd:integer; ex:healthplan ex:HealthPlanB .
        _:g a foaf:Person; ex:ssn "000000000"; foaf:name "Bert";
            ex:department "DeptA"; ex:healthplan ex:HealthPlanA .
        <urn:contacts> {
            <tag:alice@example:foafUri> foaf:mbox <mailto:alice@example.net>;
                foaf:name "Alice"; foaf:nick "WhoMe?";
                foaf:depiction <http://example.com/alice.png> .
            <tag:bert@example:foafUri> foaf:mbox <mailto:bert@example.net>;
                foaf:nick "BigB"; foaf:name "Bert" .
            <tag:eve@example:foafUri> foaf:mbox <mailto:eve@example.net>;
                foaf:firstName "Eve" .
            <tag:john@example:foafUri> foaf:mbox <mailto:john@example.net>;
                foaf:nick "jDoe"; foaf:isPrimaryTopicOf <http://example.com/people/johnDoe> .
        }
    "#;
    s.load(&[Source::from_bytes(
        data.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let q = "PREFIX foaf: <http://xmlns.com/foaf/0.1/> \
             PREFIX ex: <http://example.org/things#> \
             SELECT ?name ?nick ?plan ?dept { \
               ?person a foaf:Person; foaf:name ?name . \
               GRAPH ?x { [] foaf:name ?name; foaf:nick ?nick } \
               OPTIONAL { ?person ex:healthplan ?plan \
                          OPTIONAL { ?person ex:department ?dept } } }";
    let expected = eager(&s, q);
    assert_eq!(expected.len(), 2);
    for encrypted in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let spill = spill_with(tmp.path(), encrypted);
        for batch in [1, 7, 4096] {
            let result = run(&s, q, MEMORY, Some(spill.clone()), batch).unwrap();
            assert_eq!(
                sorted(result.rows),
                expected,
                "encrypted={encrypted}, batch={batch}"
            );
            assert!(result.peak <= MEMORY);
            assert_eq!(spill.reserved_bytes(), 0);
            assert!(leftovers(tmp.path()).is_empty());
        }
    }
}

/// Joins on `?k` whose inputs come in no order of the key, so the cursor joins them by
/// hash. The probe input of the first is ordered on `?a`, so a spilled join restores
/// that order; the UNION of the second has no order to keep.
const INNER: &str = "SELECT ?a ?v ?b ?w ?k { ?a <urn:v> ?v . ?a <urn:p> ?k . \
                     ?b <urn:q> ?k . ?b <urn:w> ?w . ?b <urn:l> ?l }";
/// The join of INNER under a grouping whose SAMPLE depends on the order of its rows, so
/// that a spilled join keeps the probe input's order.
const INNER_ORDERED: &str = "SELECT ?a (COUNT(*) AS ?n) (SAMPLE(?v) AS ?sv) { ?a <urn:v> ?v . \
                             ?a <urn:p> ?k . ?b <urn:q> ?k . ?b <urn:w> ?w . ?b <urn:l> ?l } \
                             GROUP BY ?a";
/// The join of INNER under a grouping whose aggregates do not depend on the order of
/// their rows, so that a spilled join need not restore the probe input's order.
const INNER_GROUPED: &str = "SELECT ?a (COUNT(*) AS ?n) (SUM(?w) AS ?ws) { ?a <urn:v> ?v . \
                             ?a <urn:p> ?k . ?b <urn:q> ?k . ?b <urn:w> ?w . ?b <urn:l> ?l } \
                             GROUP BY ?a";
const INNER_UNORDERED: &str = "SELECT ?a ?v ?b ?k ?l { { ?a <urn:v> ?v . ?a <urn:p> ?k } \
                               UNION { ?a <urn:v> ?v . ?a <urn:p> ?k FILTER(?v = 3) } \
                               ?b <urn:q> ?k . ?b <urn:w> ?w . ?b <urn:l> ?l }";

/// The checks of one query of the spilled hash joins. Each query is its own test, with
/// its own store and spill directory, so that the four run in parallel.
fn spilled_hash_join_matches_eager_at_every_batch_size(q: &str) {
    let s = store(30_000, false);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let expected = eager(&s, q);
    let memory = run(&s, q, 256 << 20, None, 4096).unwrap();
    assert_eq!(sorted(memory.rows.clone()), expected, "{q}");
    assert!(memory.plan.contains("HashJoin"), "{q}: {}", memory.plan);
    // A8: the build input is several times the budget. The scans charge no decoded
    // block (item 1039), so the peak is the join's own state.
    assert!(
        memory.peak > 2 * MEMORY,
        "{q}: an unlimited join peaks at {} bytes",
        memory.peak
    );
    match run(&s, q, MEMORY, None, 4096) {
        Err(Error::BudgetExceeded(b)) => assert_eq!(b.kind, BudgetKind::Memory, "{q}"),
        other => panic!(
            "{q}: expected a memory budget error, got {:?}",
            other.map(|r| r.rows.len())
        ),
    }
    for batch in [1, 7, 4096] {
        let spilled = run(&s, q, MEMORY, Some(spill.clone()), batch).unwrap();
        assert!(spilled.peak <= MEMORY, "{q}: peak {}", spilled.peak);
        assert!(
            counter(&spilled.plan, "spillPartitions").is_some_and(|p| p >= 8),
            "{q}: {}",
            spilled.plan
        );
        assert!(counter(&spilled.plan, "spillLevels").is_some(), "{q}");
        assert!(
            counter(&spilled.plan, "spilledBytes").is_some_and(|b| b > 0),
            "{q}"
        );
        if q == INNER_ORDERED {
            // The grouping may rely on the probe input's order, so the spilled join
            // merges its output back into that order. The unit tests of the join
            // check the order itself.
            assert!(spilled.plan.contains("spillMergePasses"), "{q}");
        } else {
            // Nothing relies on the order, so the join emits partition by partition.
            assert!(!spilled.plan.contains("spillMergePasses"), "{q}");
        }
        // A grouping above the join groups many rows in each pass once the join
        // and its scans have given their memory back (item 93). It used to take
        // one group per pass.
        if let Some(passes) = counter(&spilled.plan, "spillPasses") {
            assert!(
                passes as usize * 20 < expected.len(),
                "{q}: {passes} passes for {} groups",
                expected.len()
            );
        }
        assert_eq!(sorted(spilled.rows), expected, "{q} at batch size {batch}");
        assert_eq!(spill.reserved_bytes(), 0, "{q}");
    }
    assert!(leftovers(tmp.path()).is_empty());
}

#[test]
fn spilled_hash_joins_match_eager_at_every_batch_size_ordered() {
    spilled_hash_join_matches_eager_at_every_batch_size(INNER_ORDERED);
}

#[test]
fn spilled_hash_joins_match_eager_at_every_batch_size_grouped() {
    spilled_hash_join_matches_eager_at_every_batch_size(INNER_GROUPED);
}

#[test]
fn spilled_hash_joins_match_eager_at_every_batch_size_inner() {
    spilled_hash_join_matches_eager_at_every_batch_size(INNER);
}

#[test]
fn spilled_hash_joins_match_eager_at_every_batch_size_unordered() {
    spilled_hash_join_matches_eager_at_every_batch_size(INNER_UNORDERED);
}

/// A9: OPTIONAL with a condition and MINUS, where one build row and one probe row in
/// twenty leave the key unbound. Every probe row's unbound extension appears exactly when
/// none of its candidates passes.
/// With `minus` false it checks the OPTIONAL query and with `minus` true the MINUS query.
/// Each is its own test, with its own store and spill directory, so that the two run in
/// parallel.
fn spilled_optional_or_minus_handles_unbound_keys(minus: bool) {
    let s = store(6_000, false);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let left = "{ ?a <urn:v> ?v OPTIONAL { ?a <urn:p> ?k } }";
    let right = "?b <urn:w> ?w . ?b <urn:l> ?l . ?b <urn:x1> ?x1 . ?b <urn:x2> ?x2 . \
                 ?b <urn:x3> ?x3 OPTIONAL { ?b <urn:q> ?k }";
    let [optional_query, minus_query] = [
        format!(
            "SELECT ?a ?v ?k ?b ?w {{ {left} OPTIONAL {{ {right} FILTER(?w < 3 && ?v != 4) }} }}"
        ),
        format!("SELECT ?a ?v ?k {{ {left} MINUS {{ {right} FILTER(?w != 3) }} }}"),
    ];
    let q = if minus { minus_query } else { optional_query };
    let expected = eager(&s, &q);
    let memory = run(&s, &q, 1 << 30, None, 4096).unwrap();
    assert_eq!(sorted(memory.rows.clone()), expected, "{q}");
    for (budget, batch) in [(768 << 10, 1000), (1 << 20, 7)] {
        let spilled = match run(&s, &q, budget, Some(spill.clone()), batch) {
            Ok(r) => r,
            Err(e) => panic!("{q} under {budget}: {e}"),
        };
        assert_eq!(sorted(spilled.rows.clone()), expected, "{q} under {budget}");
        if spilled.plan.contains("spillPartitions") && spilled.plan.contains("spillMergePasses") {
            assert_eq!(spilled.firsts, memory.firsts, "{q}: the order changed");
        }
        assert_eq!(spill.reserved_bytes(), 0, "{q}");
    }
    let spilled = run(&s, &q, 768 << 10, Some(spill.clone()), 1000).unwrap();
    assert!(
        spilled.plan.contains("spillPartitions"),
        "{q}: {}",
        spilled.plan
    );
    assert!(leftovers(tmp.path()).is_empty());
}

#[test]
fn spilled_optional_and_minus_handle_unbound_keys_optional() {
    spilled_optional_or_minus_handles_unbound_keys(false);
}

#[test]
fn spilled_optional_and_minus_handle_unbound_keys_minus() {
    spilled_optional_or_minus_handles_unbound_keys(true);
}

const HEAVY_MEMORY: u64 = 320 << 10;

/// A10: a key that holds nine tenths of both inputs joins as a block nested loop within
/// the budget. Part 0 checks the store and the join, part 1 the MINUS and part 2 the
/// OPTIONAL. Each part is its own test, with its own store and spill directory, so that
/// the three run in parallel.
fn heavy_key_part(part: usize) {
    let (n, heavy_count, budget) = if part == 0 {
        // At 224 KiB the build fits. Leave room for the partition writers
        // while still forcing the heavy key through multiple chunks.
        (1_500, 1_350, 200 << 10)
    } else {
        (3_000, 2_700, HEAVY_MEMORY)
    };
    let s = store(n, true);
    let properties: &[&str] = if part == 0 { &["p", "q"] } else { &[] };
    for property in properties {
        let all = format!("SELECT ?s {{ ?s <urn:{property}> ?k }}");
        let heavy = format!("SELECT ?s {{ ?s <urn:{property}> <urn:k:0> }}");
        assert_eq!(
            query(s.snapshot(), &all, &Default::default())
                .unwrap()
                .len(),
            n
        );
        assert_eq!(
            query(s.snapshot(), &heavy, &Default::default())
                .unwrap()
                .len(),
            heavy_count
        );
    }
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    // Wide build rows, so that a few thousand of them outgrow the budget.
    let right = "?b <urn:q> ?k . ?b <urn:w> ?w . ?b <urn:l> ?l . ?b <urn:x1> ?x1 . \
                 ?b <urn:x2> ?x2 . ?b <urn:x3> ?x3";
    if part == 0 {
        let q = format!("SELECT ?a ?b {{ ?a <urn:v> ?v . ?a <urn:p> ?k . {right} }}");
        let parse_pair = |row: &[Option<oxrdf::Term>]| -> (u32, u32) {
            let id = |t: &Option<oxrdf::Term>, prefix: &str| -> u32 {
                let Some(oxrdf::Term::NamedNode(n)) = t else {
                    panic!("expected IRI with prefix {prefix}, got {t:?}");
                };
                n.as_str()
                    .strip_prefix(prefix)
                    .unwrap_or_else(|| panic!("unexpected IRI {}", n.as_str()))
                    .parse()
                    .unwrap()
            };
            (id(&row[0], "urn:a:"), id(&row[1], "urn:b:"))
        };
        let mut expected: Vec<(u32, u32)> = query(s.snapshot(), &q, &Default::default())
            .unwrap()
            .rows()
            .unwrap()
            .into_iter()
            .map(|r| parse_pair(r.values()))
            .collect();
        expected.sort_unstable();
        assert!(expected.len() > 1_500_000, "got {}", expected.len());
        let opts = QueryOptions {
            max_memory_bytes: Some(budget),
            spill: Some(spill.clone()),
            ..Default::default()
        };
        let cursor = CursorOptions {
            batch_rows: 100,
            fallback: FallbackPolicy::RejectMaterialization,
            ..Default::default()
        };
        let mut c = select_cursor(s.snapshot(), &q, &opts, &cursor).unwrap();
        let mut got = Vec::with_capacity(expected.len());
        while let Some(b) = c.next_batch().unwrap() {
            assert!(b.len() <= 100);
            for i in 0..b.len() {
                got.push(parse_pair(b.row(i).unwrap().values()));
            }
        }
        assert_eq!(c.status(), CursorStatus::Complete);
        let peak = c.stats().mem_peak_bytes;
        let plan = c.plan_json().unwrap();
        assert!(peak <= budget, "peak {peak}");
        got.sort_unstable();
        assert_eq!(got, expected);
        assert!(
            counter(&plan, "spillChunks").is_some_and(|c| c > 1),
            "{plan}"
        );
    }
    for (i, q) in [
        format!("SELECT ?a ?k {{ ?a <urn:v> ?v . ?a <urn:p> ?k MINUS {{ {right} }} }}"),
        format!(
            "SELECT ?a ?k ?b {{ ?a <urn:v> ?v . ?a <urn:p> ?k OPTIONAL {{ {right} \
             FILTER(?w = 3 && ?v = 2) }} }}"
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if i + 1 != part {
            continue;
        }
        let q = q.as_str();
        let expected = eager(&s, q);
        let spilled = run(&s, q, HEAVY_MEMORY, Some(spill.clone()), 100).unwrap();
        assert!(
            counter(&spilled.plan, "spillChunks").is_some_and(|c| c > 1),
            "{q}: {}",
            spilled.plan
        );
        assert_eq!(sorted(spilled.rows), expected, "{q}");
    }
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(leftovers(tmp.path()).is_empty());
}

#[test]
fn a_heavy_key_joins_as_a_block_nested_loop() {
    heavy_key_part(0);
}

#[test]
fn a_heavy_key_joins_as_a_block_nested_loop_in_minus() {
    heavy_key_part(1);
}

#[test]
fn a_heavy_key_joins_as_a_block_nested_loop_in_optional() {
    heavy_key_part(2);
}

#[test]
fn hash_joins_that_fit_never_spill() {
    let s = store(3_000, false);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let spilled = run(&s, INNER, 256 << 20, Some(spill.clone()), 4096).unwrap();
    assert_eq!(sorted(spilled.rows), eager(&s, INNER));
    assert!(
        !spilled.plan.contains("spillPartitions"),
        "{}",
        spilled.plan
    );
    assert_eq!(spill.written_bytes(), 0);
}

#[test]
fn encrypted_spilled_joins_match_eager() {
    let s = store(30_000, false);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill_with(tmp.path(), true);
    for q in [INNER, INNER_UNORDERED] {
        let spilled = run(&s, q, MEMORY, Some(spill.clone()), 4096).unwrap();
        assert_eq!(sorted(spilled.rows), eager(&s, q), "{q}");
        assert!(spilled.plan.contains("spillPartitions"), "{q}");
    }
    assert!(spill.written_bytes() > 0);
    assert!(leftovers(tmp.path()).is_empty());
}

/// The contents of this process's open spill files under `dir`, read through
/// `/proc/self/fd` while a query holds them, as A14 reads them.
#[cfg(target_os = "linux")]
fn open_spill_files(dir: &std::path::Path) -> Vec<Vec<u8>> {
    let dir = dir.canonicalize().unwrap();
    let mut files = Vec::new();
    for fd in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
        let Ok(target) = std::fs::read_link(fd.path()) else {
            continue;
        };
        if target.starts_with(&dir)
            && !target.ends_with("SPARKLES-SPILL")
            && let Ok(bytes) = std::fs::read(fd.path())
            && bytes.starts_with(b"SPKSPL01")
        {
            files.push(bytes);
        }
    }
    files
}

/// A14: with encryption, no spill file holds a 16-byte stretch of the plain frames that
/// the same query writes without it, nor the bytes of a known inline value.
#[cfg(target_os = "linux")]
#[test]
fn encrypted_spill_files_hold_no_plain_bytes() {
    let s = store(30_000, false);
    let read = |encrypted: bool| {
        let tmp = tempfile::tempdir().unwrap();
        let spill = spill_with(tmp.path(), encrypted);
        let opts = QueryOptions {
            max_memory_bytes: Some(MEMORY),
            spill: Some(spill.clone()),
            ..Default::default()
        };
        let cursor = CursorOptions {
            batch_rows: 1000,
            fallback: FallbackPolicy::RejectMaterialization,
            ..Default::default()
        };
        let mut c = select_cursor(s.snapshot(), INNER_UNORDERED, &opts, &cursor).unwrap();
        // Both inputs are partitioned before the first output.
        assert!(c.next_batch().unwrap().is_some());
        let files = open_spill_files(tmp.path());
        drop(c);
        assert!(leftovers(tmp.path()).is_empty());
        files
    };
    let plain = read(false);
    let sealed = read(true);
    assert!(!plain.is_empty() && !sealed.is_empty());
    let sealed_bytes: Vec<u8> = sealed.concat();
    // Stretches of the plain frames, after the file header.
    let stretches: std::collections::HashSet<&[u8]> = plain
        .iter()
        .flat_map(|file| file[32..].as_chunks::<16>().0.iter().map(|c| &c[..]))
        .filter(|w| w.iter().any(|&b| b != 0))
        .collect();
    assert!(stretches.len() > 100, "{} stretches", stretches.len());
    assert!(
        !sealed_bytes.windows(16).any(|w| stretches.contains(w)),
        "a plain stretch in an encrypted spill file"
    );
    // The inline integers of the input, as ids.
    for value in [7i64, 12, 9973] {
        let id = sparkles_core::id::Id::from_i64(value)
            .unwrap()
            .0
            .to_le_bytes();
        assert!(!sealed_bytes.windows(8).any(|w| w == id), "{value}");
    }
}

/// Cancellation, a deadline, a refused reservation, a full disk and a damaged frame in
/// the middle of a spilled join each fail the query with the right error and leave no
/// file and no reservation behind.
#[test]
fn failures_in_a_spilled_join_leave_nothing_behind() {
    let s = store(30_000, false);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let cursor = CursorOptions {
        batch_rows: 1000,
        fallback: FallbackPolicy::RejectMaterialization,
        ..Default::default()
    };
    // Cancelled after the first output.
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opts = QueryOptions {
        max_memory_bytes: Some(MEMORY),
        spill: Some(spill.clone()),
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let mut c = select_cursor(s.snapshot(), INNER_UNORDERED, &opts, &cursor).unwrap();
    assert!(c.next_batch().unwrap().is_some());
    assert!(spill.reserved_bytes() > 0);
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(c.next_batch(), Err(Error::Cancelled)));
    drop(c);
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(leftovers(tmp.path()).is_empty());
    // Dropped early, before the output merge of an ordered join ends.
    let opts = QueryOptions {
        max_memory_bytes: Some(MEMORY),
        spill: Some(spill.clone()),
        ..Default::default()
    };
    let mut c = select_cursor(s.snapshot(), INNER, &opts, &cursor).unwrap();
    assert!(c.next_batch().unwrap().is_some());
    drop(c);
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(leftovers(tmp.path()).is_empty());
    // A deadline while the partitions join.
    let opts = QueryOptions {
        max_memory_bytes: Some(MEMORY),
        spill: Some(spill.clone()),
        timeout: Some(std::time::Duration::from_millis(1)),
        ..Default::default()
    };
    let result = (|| -> Result<(), Error> {
        let mut c = select_cursor(s.snapshot(), INNER, &opts, &cursor)?;
        while c.next_batch()?.is_some() {}
        Ok(())
    })();
    assert!(matches!(result, Err(Error::Timeout)), "{result:?}");
    assert_eq!(spill.reserved_bytes(), 0);
    // The disk reservation of the query, a refused extent and a full disk.
    let drain = |opts: &QueryOptions| -> Result<(), Error> {
        let mut c = select_cursor(s.snapshot(), INNER, opts, &cursor)?;
        while c.next_batch()?.is_some() {}
        Ok(())
    };
    let small = QueryOptions {
        max_memory_bytes: Some(MEMORY),
        spill: Some(spill.clone()),
        max_spill_bytes: Some(64 << 10),
        ..Default::default()
    };
    let error = drain(&small).unwrap_err();
    assert!(
        matches!(&error, Error::BudgetExceeded(b) if b.kind == BudgetKind::Spill),
        "{error:?}"
    );
    let opts = QueryOptions {
        max_memory_bytes: Some(MEMORY),
        spill: Some(spill.clone()),
        ..Default::default()
    };
    for (fault, after) in [(Fault::Reserve, 1), (Fault::Write, 40)] {
        spill.inject_fault(fault, after);
        let error = drain(&opts).unwrap_err();
        assert!(
            matches!(&error, Error::BudgetExceeded(b) if b.kind == BudgetKind::Spill),
            "{fault:?}: {error:?}"
        );
        assert_eq!(spill.reserved_bytes(), 0, "{fault:?}");
    }
    spill.inject_fault(Fault::Read, 20);
    let error = drain(&opts).unwrap_err();
    assert!(matches!(&error, Error::Corrupt(_)), "{error:?}");
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(leftovers(tmp.path()).is_empty());
}

/// A grouping above a hash join whose probe input is a merge join of two scans, the
/// shape of a GROUP BY over a subquery's join. Once the joins end, their scans give back
/// the charge of their decoded blocks, about a megabyte each, so that the grouping's
/// later passes have the budget's room. They used to keep it, and under 4 MiB every
/// later pass took one group (item 93).
#[test]
fn a_grouping_above_finished_joins_has_their_room_for_its_passes() {
    let s = store(60_000, false);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let q = "SELECT ?b (COUNT(*) AS ?n) (SUM(?v) AS ?vs) { ?a <urn:v> ?v . \
             { SELECT ?a ?b { ?a <urn:p> ?k . ?b <urn:q> ?k } } } GROUP BY ?b";
    let expected = eager(&s, q);
    let spilled = run(&s, q, 4 << 20, Some(spill.clone()), 4096).unwrap();
    assert_eq!(sorted(spilled.rows), expected);
    let passes = counter(&spilled.plan, "spillPasses").expect("the grouping spills");
    assert!(
        passes as usize * 20 < expected.len(),
        "{passes} passes for {} groups: {}",
        expected.len(),
        spilled.plan
    );
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(leftovers(tmp.path()).is_empty());
}

/// A LIMIT chooses its rows by their order even when nothing above it relies on the
/// order of its output. The spilled OPTIONAL below this one keeps its left input's value
/// order, so the LIMIT picks the rows with the largest values as it does in memory.
#[test]
fn a_limit_below_an_order_free_grouping_keeps_its_input_order() {
    let s = store(60_000, false);
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let q = "SELECT (SUM(?v) AS ?vs) (COUNT(DISTINCT ?a) AS ?n) { SELECT ?a ?v { \
             { SELECT ?a ?k ?v { ?a <urn:v> ?v . ?a <urn:p> ?k } ORDER BY DESC(?v) ?a } \
             OPTIONAL { ?b <urn:q> ?k . ?b <urn:w> ?w . ?b <urn:l> ?l } } LIMIT 3000 }";
    let memory = run(&s, q, 256 << 20, None, 4096).unwrap();
    let spilled = run(&s, q, 4 << 20, Some(spill.clone()), 4096).unwrap();
    assert!(
        counter(&spilled.plan, "spilledBytes").is_some_and(|b| b > 0),
        "{}",
        spilled.plan
    );
    assert_eq!(spilled.rows, memory.rows, "{}", spilled.plan);
    assert!(
        memory.rows[0].contains("\"36000\""),
        "{:?} {}",
        memory.rows,
        memory.plan
    );
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(leftovers(tmp.path()).is_empty());
}

/// UNION leaves neither input ordered on ?v. The inputs fit together, but
/// building the fused anti-join's key set alongside them exceeds the limit.
#[test]
fn count_minus_spills_when_the_fused_key_set_does_not_fit() {
    let s = store(30_000, false);
    let q = "SELECT (COUNT(*) AS ?n) WHERE {
        { { ?a <urn:x1> ?v } UNION { ?a <urn:x2> ?v } }
        MINUS { { ?b <urn:x2> ?v } UNION { ?b <urn:x3> ?v } }
    }";
    let reference = query(s.snapshot(), q, &Default::default()).unwrap();
    let plan = serde_json::to_string(reference.plan()).unwrap();
    assert!(
        plan.contains("CountAntiJoin") && plan.contains("key set"),
        "{plan}"
    );
    let options = |spill| QueryOptions {
        max_memory_bytes: Some(2900 << 10),
        spill,
        no_cache: true,
        ..Default::default()
    };
    assert!(matches!(
        query(s.snapshot(), q, &options(None)),
        Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory
    ));
    let tmp = tempfile::tempdir().unwrap();
    let spill = spill(tmp.path());
    let result = query(s.snapshot(), q, &options(Some(spill.clone()))).unwrap();
    assert_eq!(decoded(&result), decoded(&reference));
    let plan = serde_json::to_string(result.plan()).unwrap();
    assert!(plan.contains("partitioned to disk"), "{plan}");
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(leftovers(tmp.path()).is_empty());
}

/// An eager join whose build does not fit the memory budget of a query that may spill
/// partitions its inputs to disk through the cursor's join and gives the eager answer,
/// where without spill the same budget fails it. The output's table fits the budget,
/// so the build alone decides, and the answer is decoded a page at a time.
#[test]
fn an_eager_join_whose_build_does_not_fit_spills_instead_of_failing() {
    let s = store(30_000, false);
    let tmp = tempfile::tempdir().unwrap();
    let q = "SELECT ?a ?v { ?a <urn:x1> ?v MINUS { { ?b <urn:x2> ?v } UNION { ?b <urn:x3> ?v } } }";
    let expected = eager(&s, q);
    assert!(expected.len() > 1000, "{}", expected.len());
    let options = |spill| QueryOptions {
        max_memory_bytes: Some(EAGER_BUILD_MEMORY),
        spill,
        no_cache: true,
        optimizations: Some(row_index_builds()),
        ..Default::default()
    };
    let failed = query(s.snapshot(), q, &options(None));
    assert!(
        matches!(&failed, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
        "{:?}",
        failed.err()
    );
    let spill = spill(tmp.path());
    let work = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let spilled = QueryOptions {
        work: Some(work.clone()),
        ..options(Some(spill.clone()))
    };
    let r = query(s.snapshot(), q, &spilled).unwrap();
    assert_eq!(decoded(&r), expected);
    assert!(
        r.mem_peak_bytes <= EAGER_BUILD_MEMORY,
        "{}",
        r.mem_peak_bytes
    );
    let plan = serde_json::to_string(r.plan()).unwrap();
    assert!(plan.contains("partitioned to disk"), "{plan}");
    assert_eq!(spill.reserved_bytes(), 0);
    assert!(leftovers(tmp.path()).is_empty());
    // The spilled join produces the rows the eager join produces, once: its inputs and
    // its output are the eager operators', and the cursor tree that runs it counts none.
    let unspilled = Arc::new(std::sync::atomic::AtomicU64::new(0));
    query(
        s.snapshot(),
        q,
        &QueryOptions {
            work: Some(unspilled.clone()),
            no_cache: true,
            optimizations: Some(row_index_builds()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        work.load(std::sync::atomic::Ordering::Relaxed),
        unspilled.load(std::sync::atomic::Ordering::Relaxed)
    );
}

/// This budget does not fit the hash table of the MINUS's right input, 60,000 rows of
/// about 50,000 keys, beside the two inputs of about 1.4 MiB, while it fits the table of
/// the output's 10,000 rows. The decoded terms of those rows do not fit it all at once.
const EAGER_BUILD_MEMORY: u64 = 3 << 20;

/// The optimizations without the compact key set, which fits a MINUS's right input in
/// [`EAGER_BUILD_MEMORY`]. The MINUS then builds the row index that these tests spill.
fn row_index_builds() -> Optimizations {
    Optimizations::ALL.disable("keyset_filter").unwrap()
}

/// An inner join, an OPTIONAL with and without a filter, and a MINUS whose right input
/// is a join each fail [`EAGER_BUILD_MEMORY`] without spill, because their builds do not
/// fit it, and each gives the eager answer through the partitioned join with spill. The
/// right inputs of the first three are a UNION, which keeps them out of key order, so
/// that the join hashes them.
#[test]
fn other_eager_joins_whose_build_does_not_fit_spill_to_their_answers() {
    let s = store(30_000, false);
    let tmp = tempfile::tempdir().unwrap();
    let union = "{ ?b <urn:x2> ?v } UNION { ?b <urn:x3> ?v }";
    let queries = [
        format!("SELECT ?a ?v ?b {{ ?a <urn:x1> ?v {{ {union} }} }}"),
        format!("SELECT ?a ?v ?b {{ ?a <urn:x1> ?v OPTIONAL {{ {union} }} }}"),
        format!("SELECT ?a ?v ?b {{ ?a <urn:x1> ?v OPTIONAL {{ {union} FILTER(?b != ?a) }} }}"),
        "SELECT ?a ?v { ?a <urn:x1> ?v MINUS { ?b <urn:x2> ?v . ?b <urn:w> ?w } }".to_string(),
    ];
    let options = |spill| QueryOptions {
        max_memory_bytes: Some(EAGER_BUILD_MEMORY),
        spill,
        no_cache: true,
        optimizations: Some(row_index_builds()),
        ..Default::default()
    };
    for q in &queries {
        let expected = eager(&s, q);
        assert!(expected.len() > 1000, "{q}: {}", expected.len());
        let failed = query(s.snapshot(), q, &options(None));
        assert!(
            matches!(&failed, Err(Error::BudgetExceeded(b)) if b.kind == BudgetKind::Memory),
            "{q}: {:?}",
            failed.err()
        );
        let spill = spill(tmp.path());
        let r = query(s.snapshot(), q, &options(Some(spill.clone()))).unwrap();
        assert_eq!(decoded(&r), expected, "{q}");
        assert!(
            r.mem_peak_bytes <= EAGER_BUILD_MEMORY,
            "{q}: {}",
            r.mem_peak_bytes
        );
        let plan = serde_json::to_string(r.plan()).unwrap();
        assert!(plan.contains("partitioned to disk"), "{q}: {plan}");
        drop(r);
        assert_eq!(spill.reserved_bytes(), 0, "{q}");
        assert!(leftovers(tmp.path()).is_empty(), "{q}");
    }
}
