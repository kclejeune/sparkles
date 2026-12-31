//! Parity, plan, cancellation, and memory-budget tests for cursor `LeftJoin`
//! optional-probe (and narrow `ORDER BY ?sub LIMIT k` pushdown over `LeftJoin`).

use sparkles_core::error::{BudgetKind, Error};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::update::update;
use sparkles_core::sparql::{
    CursorOptions, CursorPlan, ExecutionMode, PlanInfo, QueryExecution, QueryOptions, query,
    query_cursor, query_execution,
};
use sparkles_core::store::{Store, StoreOptions};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const P: &str = "PREFIX ex: <http://example.org/> \
    PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> ";

fn load(s: &Store, ttl: &str) {
    s.load(&[Source::from_bytes(
        ttl.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
}

fn cursor_plan_to_info(p: &CursorPlan) -> PlanInfo {
    let mut info = p.operator.clone();
    info.children = p.children.iter().map(cursor_plan_to_info).collect();
    info
}

fn run_mode(s: &Store, q: &str, mode: ExecutionMode, batch_rows: usize) -> (Vec<String>, PlanInfo) {
    let opts = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let copts = CursorOptions {
        batch_rows,
        ..Default::default()
    };
    let full = format!("{P}{q}");
    match query_execution(s.snapshot(), &full, &opts, &copts, mode)
        .unwrap_or_else(|e| panic!("{full} ({mode:?}): {e}"))
    {
        QueryExecution::Eager(res) => {
            let qr = res.result();
            let rows = qr
                .rows()
                .unwrap()
                .iter()
                .map(|row| {
                    row.values()
                        .iter()
                        .map(|t| t.as_ref().map_or("UNDEF".to_string(), ToString::to_string))
                        .collect::<Vec<_>>()
                        .join(" | ")
                })
                .collect();
            let plan = qr.plan().clone();
            (rows, plan)
        }
        QueryExecution::Select(mut cur) => {
            let mut rows = Vec::new();
            while let Some(batch) = cur.next_batch().unwrap() {
                for i in 0..batch.len() {
                    let row = batch.row(i).unwrap();
                    rows.push(
                        row.values()
                            .iter()
                            .map(|t| t.as_ref().map_or("UNDEF".to_string(), ToString::to_string))
                            .collect::<Vec<_>>()
                            .join(" | "),
                    );
                }
            }
            let plan = cursor_plan_to_info(cur.plan());
            (rows, plan)
        }
        other => panic!("expected Select/Eager, got {:?}", other.kind()),
    }
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn has_desc(p: &PlanInfo, needle: &str) -> bool {
    p.description.contains(needle) || p.children.iter().any(|c| has_desc(c, needle))
}

fn build_yago_like_store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         # Diamond + cycle under rdfs:subClassOf+\n\
         ex:SubA rdfs:subClassOf ex:Mid1, ex:Mid2 .\n\
         ex:Mid1 rdfs:subClassOf ex:Root .\n\
         ex:Mid2 rdfs:subClassOf ex:Root .\n\
         ex:Cycle1 rdfs:subClassOf ex:Cycle2 .\n\
         ex:Cycle2 rdfs:subClassOf ex:Cycle1, ex:Root .\n\
         ex:MissingLabel rdfs:subClassOf ex:Root .\n\
         ex:MultiLabel rdfs:subClassOf ex:Root .\n\
         ex:Ümlaut_αβγ rdfs:subClassOf ex:Root .\n\
         # Labels: missing, single, multiple English, non-English only, non-ASCII\n\
         ex:SubA rdfs:label \"Sub A\"@en, \"Sous A\"@fr .\n\
         ex:Mid1 rdfs:label \"Mid 1\"@en .\n\
         ex:Mid2 rdfs:label \"Milieu 2\"@fr .\n\
         ex:Cycle1 rdfs:label \"Cycle One\"@en .\n\
         ex:MultiLabel rdfs:label \"Multi One\"@en, \"Multi Two\"@en, \"Multi Drei\"@de .\n\
         ex:Ümlaut_αβγ rdfs:label \"Unicode Base\"@en .\n",
    );
    // 5000 unrelated entities with labels so scanning all rdfs:label is much dearer
    // than probing the handful of subclasses of ex:Root.
    for i in 0..5000 {
        ttl.push_str(&format!(
            "ex:noise{i:04} rdfs:label \"Noise {i}\"@en, \"Bruit {i}\"@fr .\n"
        ));
    }
    load(&s, &ttl);
    // Add delta rows (including non-ASCII IRIs and extra English labels) so both base
    // and delta vocabularies are exercised.
    update(
        &s,
        &format!(
            "{P}INSERT DATA {{ \
             ex:Δelta_日本語 rdfs:subClassOf ex:Root ; \
             rdfs:label \"Delta JP 1\"@en, \"Delta JP 2\"@en, \"デルタ\"@ja . \
             ex:SubA rdfs:label \"Sub A Alt\"@en . \
             }}"
        ),
        &QueryOptions::default(),
    )
    .unwrap();
    s
}

#[test]
fn cursor_left_join_optional_probe_matches_eager_on_yago_shapes() {
    let s = build_yago_like_store();

    // Classic yago-q02 shapes: diamond & cycle under +, missing & multiple English
    // labels, non-ASCII IRIs across base & delta, ORDER BY ?sub ?label + OFFSET + LIMIT.
    let ordered_queries = [
        "SELECT ?sub ?label WHERE { \
         ?sub rdfs:subClassOf+ ex:Root . \
         OPTIONAL { ?sub rdfs:label ?label . FILTER(LANG(?label) = \"en\") } \
         } ORDER BY ?sub ?label LIMIT 50",
        "SELECT ?sub ?label WHERE { \
         ?sub rdfs:subClassOf+ ex:Root . \
         OPTIONAL { ?sub rdfs:label ?label . FILTER(LANG(?label) = \"en\") } \
         } ORDER BY ?sub ?label OFFSET 3 LIMIT 4",
        "SELECT ?sub ?label WHERE { \
         ?sub rdfs:subClassOf+ ex:Root . \
         OPTIONAL { ?sub rdfs:label ?label . FILTER(LANG(?label) = \"en\") } \
         } ORDER BY DESC(?sub) ?label OFFSET 2 LIMIT 5",
        "SELECT ?sub ?label WHERE { \
         ?sub rdfs:subClassOf+ ex:Root . \
         OPTIONAL { ?sub rdfs:label ?label . FILTER(LANG(?label) = \"en\") } \
         } ORDER BY ?sub LIMIT 5",
    ];
    for batch_rows in [2, 64, 4096] {
        for q in ordered_queries {
            let (auto_rows, _) = run_mode(&s, q, ExecutionMode::Auto, batch_rows);
            let (stream_rows, stream_plan) = run_mode(&s, q, ExecutionMode::Streaming, batch_rows);
            let (eager_rows, _) = run_mode(&s, q, ExecutionMode::Eager, batch_rows);
            assert_eq!(
                stream_rows, eager_rows,
                "streaming vs eager (batch={batch_rows}): {q}"
            );
            assert_eq!(
                auto_rows, eager_rows,
                "auto vs eager (batch={batch_rows}): {q}"
            );
            assert!(
                has_desc(&stream_plan, "probed for the left side's keys"),
                "cursor should optional-probe right-hand label scan: {stream_plan:#?}"
            );
        }
    }

    // Verify specific expected rows: MultiLabel has 2 English labels, MissingLabel and
    // Mid2 (French-only) emit 1 UNDEF row, and Unicode base + delta IRIs are present.
    let (out, _) = run_mode(&s, ordered_queries[0], ExecutionMode::Streaming, 3);
    assert!(
        out.iter()
            .any(|r| r.contains("MultiLabel") && r.contains("\"Multi One\"@en"))
    );
    assert!(
        out.iter()
            .any(|r| r.contains("MultiLabel") && r.contains("\"Multi Two\"@en"))
    );
    assert_eq!(out.iter().filter(|r| r.contains("MissingLabel")).count(), 1);
    assert!(
        out.iter()
            .any(|r| r.contains("MissingLabel") && r.ends_with("UNDEF"))
    );
    assert!(
        out.iter()
            .any(|r| r.contains("Mid2") && r.ends_with("UNDEF"))
    );
    assert!(
        out.iter()
            .any(|r| r.contains("Ümlaut_αβγ") && r.contains("Unicode Base"))
    );
    assert!(
        out.iter()
            .any(|r| r.contains("Δelta_日本語") && r.contains("Delta JP 1"))
    );
    assert!(
        out.iter()
            .any(|r| r.contains("Δelta_日本語") && r.contains("Delta JP 2"))
    );
}

#[test]
fn cursor_left_join_optional_probe_handles_duplicates_undef_and_observable() {
    let s = build_yago_like_store();

    // 1. Duplicate left rows (VALUES with repeated subjects + missing + multi-label).
    let q_dups = "SELECT ?sub ?tag ?label WHERE { \
                  VALUES (?sub ?tag) { \
                    (ex:MultiLabel 1) (ex:MultiLabel 2) \
                    (ex:MissingLabel 1) (ex:MissingLabel 2) \
                    (ex:SubA 1) \
                  } \
                  OPTIONAL { ?sub rdfs:label ?label . FILTER(LANG(?label) = \"en\") } \
                  } ORDER BY ?sub ?tag ?label LIMIT 20";
    for batch_rows in [1, 2, 64] {
        let (stream_rows, stream_plan) = run_mode(&s, q_dups, ExecutionMode::Streaming, batch_rows);
        let (eager_rows, _) = run_mode(&s, q_dups, ExecutionMode::Eager, batch_rows);
        assert_eq!(stream_rows, eager_rows, "batch={batch_rows}");
        assert!(
            has_desc(&stream_plan, "probed for the left side's keys"),
            "cursor should optional-probe duplicate bound left keys: {stream_plan:#?}"
        );
    }

    // 2. UNDEF left keys must retain generic hash LeftJoin (compatible with every right row).
    let q_undef = "SELECT ?sub ?label WHERE { \
                   VALUES ?sub { ex:Mid1 UNDEF } \
                   OPTIONAL { ?sub rdfs:label ?label . FILTER(LANG(?label) = \"en\" && STRSTARTS(?label, \"Mid\")) } \
                   }";
    let (stream_u, plan_u) = run_mode(&s, q_undef, ExecutionMode::Streaming, 64);
    let (eager_u, _) = run_mode(&s, q_undef, ExecutionMode::Eager, 64);
    assert_eq!(sorted(stream_u), sorted(eager_u));
    assert!(
        !has_desc(&plan_u, "probed for the left side's keys"),
        "UNDEF left key must fall back to generic hash LeftJoin: {plan_u:#?}"
    );

    // 3. Observable expression inside OPTIONAL must retain generic hash LeftJoin.
    let q_obs = "SELECT ?sub ?label WHERE { \
                 VALUES ?sub { ex:Mid1 ex:MissingLabel } \
                 OPTIONAL { ?sub rdfs:label ?label . FILTER(RAND() >= 0.0) } \
                 }";
    let (stream_o, plan_o) = run_mode(&s, q_obs, ExecutionMode::Streaming, 64);
    let (eager_o, _) = run_mode(&s, q_obs, ExecutionMode::Eager, 64);
    assert_eq!(sorted(stream_o), sorted(eager_o));
    assert!(
        !has_desc(&plan_o, "probed for the left side's keys"),
        "observable OPTIONAL filter must not optional-probe: {plan_o:#?}"
    );

    // 4. Plain `query()` (auto mode) agrees with eager on a non-limited query too.
    let auto_direct = query(
        s.snapshot(),
        &format!("{P}{q_dups}"),
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .unwrap();
    let (eager_rows, _) = run_mode(&s, q_dups, ExecutionMode::Eager, 64);
    let auto_rows: Vec<String> = auto_direct
        .rows()
        .unwrap()
        .iter()
        .map(|row| {
            row.values()
                .iter()
                .map(|t| t.as_ref().map_or("UNDEF".to_string(), ToString::to_string))
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect();
    assert_eq!(auto_rows, eager_rows);
}

#[test]
fn cursor_left_join_optional_probe_respects_cancellation_and_memory_budget() {
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         ex:Hot rdfs:subClassOf ex:Root .\n",
    );
    // Give ex:Hot 2000 labels so probing ex:Hot grows the batch buffer significantly,
    // plus 4000 noise labels so optional-probe is chosen over a full scan.
    for i in 0..2000 {
        ttl.push_str(&format!("ex:Hot rdfs:label \"Hot label {i:04}\"@en .\n"));
    }
    for i in 0..4000 {
        ttl.push_str(&format!("ex:other{i:04} rdfs:label \"Other {i}\"@en .\n"));
    }
    load(&s, &ttl);

    let q = format!(
        "{P}SELECT ?sub ?label WHERE {{ \
         ?sub rdfs:subClassOf+ ex:Root . \
         OPTIONAL {{ ?sub rdfs:label ?label . FILTER(LANG(?label) = \"en\") }} \
         }} LIMIT 2500"
    );

    // 1. Mid-scan cancellation refusal: start uncancelled, enter optional-probe and yield
    // a first batch, then trigger cancellation before the probe continues.
    let cancel = Arc::new(AtomicBool::new(false));
    let sparkles_core::sparql::QueryExecution::Select(mut cur) = query_cursor(
        s.snapshot(),
        &q,
        &QueryOptions {
            cancel: Some(cancel.clone()),
            no_cache: true,
            ..Default::default()
        },
        &CursorOptions {
            batch_rows: 16,
            ..Default::default()
        },
    )
    .unwrap() else {
        panic!("expected Select cursor");
    };
    let first = cur
        .next_batch()
        .expect("first batch before cancellation")
        .expect("at least one batch");
    assert!(!first.is_empty());
    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    let cancel_err = loop {
        match cur.next_batch() {
            Err(e) => break e,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("expected Cancelled error, cursor completed"),
        }
    };
    assert!(
        matches!(cancel_err, Error::Cancelled),
        "expected Cancelled, got {cancel_err:?}"
    );

    // 2. Tight memory budget refusal during optional-probe batch growth (without spill).
    let mem_err = match query_cursor(
        s.snapshot(),
        &q,
        &QueryOptions {
            max_memory_bytes: Some(8 * 1024),
            no_cache: true,
            ..Default::default()
        },
        &CursorOptions::default(),
    ) {
        Err(e) => e,
        Ok(QueryExecution::Select(mut cur)) => loop {
            match cur.next_batch() {
                Err(e) => break e,
                Ok(Some(_)) => continue,
                Ok(None) => panic!("expected Memory BudgetExceeded, cursor completed"),
            }
        },
        Ok(other) => panic!("expected Select cursor, got {:?}", other.kind()),
    };
    match mem_err {
        Error::BudgetExceeded(b) => {
            assert_eq!(
                b.kind,
                BudgetKind::Memory,
                "expected Memory budget error: {b:?}"
            );
        }
        other => panic!("expected Memory BudgetExceeded, got {other:?}"),
    }
}

#[test]
fn cursor_optional_probe_enforces_tight_budget_and_spills_during_filter_probes() {
    // Regression (P1-4): optional-probe must keep a live OwnedCharge covering actual Vec
    // capacities in the query memory ledger THROUGH `filter_probes`, so a hot probe key
    // whose raw table + filter scratch exceeds `max_memory_bytes` either refuses (without
    // spill) or falls back cleanly to a spilling hash LeftJoin (with spill enabled).
    let s = Store::in_memory(StoreOptions::default());
    let mut ttl = String::from(
        "@prefix ex: <http://example.org/> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         ex:Hot rdfs:subClassOf ex:Root .\n",
    );
    // Give ex:Hot 1500 non-matching French labels (1500 * 2 * 8 = 24 KB raw columns,
    // capacity = 2048 * 16 = 32 KB) plus 5 matching English labels, and 4000 noise labels
    // so optional-probe is planned. The filter `FILTER(LANG(?label) = "en")` decodes the
    // distinct labels on top of the live probe table charge.
    for i in 0..1500 {
        ttl.push_str(&format!(
            "ex:Hot rdfs:label \"Etiquette longue numero {i:05} pour tester le budget\"@fr .\n"
        ));
    }
    for i in 0..5 {
        ttl.push_str(&format!("ex:Hot rdfs:label \"English {i}\"@en .\n"));
    }
    for i in 0..4000 {
        ttl.push_str(&format!("ex:other{i:04} rdfs:label \"Other {i}\"@en .\n"));
    }
    load(&s, &ttl);

    let q = format!(
        "{P}SELECT ?sub ?label WHERE {{ \
         ?sub rdfs:subClassOf+ ex:Root . \
         OPTIONAL {{ ?sub rdfs:label ?label . FILTER(LANG(?label) = \"en\") }} \
         }} ORDER BY ?sub ?label"
    );
    let (eager_rows, _) = run_mode(
        &s,
        "SELECT ?sub ?label WHERE { \
         ?sub rdfs:subClassOf+ ex:Root . \
         OPTIONAL { ?sub rdfs:label ?label . FILTER(LANG(?label) = \"en\") } \
         } ORDER BY ?sub ?label",
        ExecutionMode::Eager,
        64,
    );
    assert_eq!(eager_rows.len(), 5);

    // Tight budget (48 KB): enough for the raw 32 KB probe table capacity, too tight once
    // `filter_probes` decodes the 1505 distinct label strings on top of the live charge!
    // Without spill, must refuse with Memory BudgetExceeded.
    let no_spill_err = match query_cursor(
        s.snapshot(),
        &q,
        &QueryOptions {
            max_memory_bytes: Some(48 * 1024),
            no_cache: true,
            ..Default::default()
        },
        &CursorOptions {
            batch_rows: 16,
            ..Default::default()
        },
    ) {
        Err(e) => e,
        Ok(QueryExecution::Select(mut cur)) => loop {
            match cur.next_batch() {
                Err(e) => break e,
                Ok(Some(_)) => continue,
                Ok(None) => panic!("expected Memory BudgetExceeded during filter_probes"),
            }
        },
        Ok(other) => panic!("expected Select cursor, got {:?}", other.kind()),
    };
    assert!(
        matches!(
            no_spill_err,
            Error::BudgetExceeded(ref b) if b.kind == BudgetKind::Memory
        ),
        "expected Memory BudgetExceeded without spill, got {no_spill_err:?}"
    );

    // With spill enabled at the same tight budget (enough for spill buffers, tighter than
    // in-memory optional-probe + filter_probes), must fall back cleanly and match eager.
    let spill_dir = tempfile::tempdir().unwrap();
    let spill = sparkles_core::spill::Spill::open(&sparkles_core::spill::SpillOptions {
        dir: spill_dir.path().to_path_buf(),
        max_bytes: 64 << 20,
        query_bytes: 64 << 20,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap();
    let cur = query_cursor(
        s.snapshot(),
        &q,
        &QueryOptions {
            max_memory_bytes: Some(96 * 1024),
            spill: Some(spill.clone()),
            no_cache: true,
            ..Default::default()
        },
        &CursorOptions {
            batch_rows: 16,
            ..Default::default()
        },
    )
    .unwrap();
    let QueryExecution::Select(mut cur) = cur else {
        panic!("expected Select cursor");
    };
    let mut got = Vec::new();
    while let Some(batch) = cur.next_batch().unwrap() {
        for i in 0..batch.len() {
            let row = batch.row(i).unwrap();
            got.push(
                row.values()
                    .iter()
                    .map(|t| t.as_ref().map_or("UNDEF".to_string(), ToString::to_string))
                    .collect::<Vec<_>>()
                    .join(" | "),
            );
        }
    }
    assert_eq!(got, eager_rows);
    assert_eq!(spill.reserved_bytes(), 0);
}

#[test]
fn topk_left_join_pushdown_skips_observable_secondary_sort_key() {
    // Regression (P1-3): `push_topk_into_left_join` must not push TopK below `LeftJoin`
    // when a secondary sort key contains an observable expression like `se:cacheRm(...)`.
    use oxrdf::{Literal, Term};
    use sparkles_core::sparql::svccache::{Parts, Rows, Slice, key};

    let s = Store::in_memory(StoreOptions::default());
    let snap0 = s.snapshot();
    let cache_key = key("", "http://example.org/sparql", "?s ?p ?o .", &[]);
    snap0.results.service.put(
        cache_key.clone(),
        Parts::of("", "http://example.org/sparql", "?s ?p ?o ."),
        Slice::ALL,
        Arc::new(Rows {
            vars: vec!["x".into()],
            rows: vec![vec![Some(Term::Literal(Literal::from(1i64)))]],
        }),
    );
    let entry_id = snap0
        .results
        .service
        .list("")
        .into_iter()
        .next()
        .expect("seeded service cache entry")
        .id;
    assert!(snap0.results.service.get(&cache_key, Slice::ALL).is_some());

    // Subjects A..E under ex:Root; under DESC(?sub) LIMIT 2, ex:A is OUTSIDE top 2,
    // so pushing TopK into the left side would drop ex:A before evaluating `se:cacheRm(?id)`.
    let ttl = format!(
        "@prefix ex: <http://example.org/> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
         ex:A rdfs:subClassOf ex:Root ; ex:cid {entry_id} .\n\
         ex:B rdfs:subClassOf ex:Root ; ex:cid 999999 .\n\
         ex:C rdfs:subClassOf ex:Root ; ex:cid 999999 .\n\
         ex:D rdfs:subClassOf ex:Root ; ex:cid 999999 .\n\
         ex:E rdfs:subClassOf ex:Root ; ex:cid 999999 .\n"
    );
    load(&s, &ttl);
    let snap = s.snapshot();

    let q = format!(
        "{P}PREFIX se: <http://jena.apache.org/service-enhancer#> \
         SELECT ?sub ?cid WHERE {{ \
           ?sub rdfs:subClassOf+ ex:Root . \
           OPTIONAL {{ ?sub ex:cid ?cid }} \
         }} ORDER BY DESC(?sub) se:cacheRm(?cid) LIMIT 2"
    );
    let res = query(
        snap.clone(),
        &q,
        &QueryOptions {
            no_cache: true,
            service_cache_mgmt: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res.table().len(), 2);
    // Verify no pushed TopK/OrderBy sits inside the LeftJoin's left child.
    fn count_order_by(p: &PlanInfo) -> usize {
        usize::from(matches!(p.operator.as_str(), "OrderBy" | "TopK"))
            + p.children.iter().map(count_order_by).sum::<usize>()
    }
    assert_eq!(
        count_order_by(res.plan()),
        1,
        "must not push TopK into LeftJoin when secondary sort key calls se:cacheRm: {:#?}",
        res.plan()
    );
    assert!(
        snap.results.service.get(&cache_key, Slice::ALL).is_none(),
        "se:cacheRm(?cid) in secondary sort key must execute for rows outside top-k"
    );
}
