use super::*;

fn owned_page(
    page: &QueryPage<'_>,
    prefixes: &Prefixes,
    json: bool,
    budget: &NativeBudget,
) -> Result<CompactPage> {
    super::owned_page(page, prefixes, json, budget).map(|(response, _)| response)
}
use sparkles::{
    access::Preparation,
    sparql::{self, QueryKind, QueryOptions, pool::QueryPool},
    store::{Store, StoreOptions},
    task::Control,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[test]
fn owned_compact_pages_match_legacy_wire_caps_and_zero_width_shape() {
    let store = Store::in_memory(StoreOptions::default());
    let prefixes = Prefixes::new(&BTreeMap::from([
        ("ex".into(), "http://ex.org/".into()),
        ("exa".into(), "http://ex.org/a/".into()),
        ("xsd".into(), "http://www.w3.org/2001/XMLSchema#".into()),
    ]));
    for query in [
        "PREFIX ex:<http://ex.org/> PREFIX exa:<http://ex.org/a/> SELECT ?s ?n ?u WHERE { VALUES (?s ?n ?u) { (ex:a 42 UNDEF) (exa:b 5 \"long λ value\\nline\") (<http://ex.org/a.> 1.5 \"last\"@en) } }",
        "SELECT * WHERE {}",
        "SELECT * WHERE { FILTER(false) }",
        "CONSTRUCT { ?s <http://ex.org/p> ?o } WHERE { VALUES (?s ?o) { (<http://ex.org/alice> \"λ long value\") (<http://ex.org/a/b> 42) } }",
    ] {
        let result = sparql::query(store.snapshot(), query, &QueryOptions::default()).unwrap();
        let budget = result.output_budget().native_budget().unwrap();
        for reasoning in [None, Some("demand; derived=2")] {
            for limit in [0, 1, 2, 100] {
                for maximum in [0, 1, 16, 500] {
                    for cap in [1, 100, 250, 512, 4096] {
                        for lower in [false, true] {
                            let end = result.len().min(limit);
                            let page = QueryPage {
                                paging: Paging::Legacy,
                                dataset: "actual",
                                commit: Some(9),
                                query_type: if result.kind == QueryKind::Select {
                                    "SELECT"
                                } else {
                                    "CONSTRUCT"
                                },
                                vars: (result.kind == QueryKind::Select)
                                    .then(|| result.variables()),
                                rows: if result.kind == QueryKind::Select {
                                    RowSource::Solutions(&result, 0..end)
                                } else {
                                    RowSource::Triples(&result.triples()[..end])
                                },
                                more_beyond: result.len() > end,
                                total: Some(result.len()),
                                total_is_lower_bound: lower,
                                offset: 17,
                                max_rows: limit,
                                max_bytes: cap,
                                max_chars: maximum,
                                elapsed_ms: Some(0.125),
                                reasoning,
                            };
                            for json in [false, true] {
                                let expected = if json {
                                    super::super::json(&page, &prefixes)
                                } else {
                                    super::super::table(&page, &prefixes)
                                };
                                let actual = owned_page(&page, &prefixes, json, &budget).unwrap();
                                assert_eq!(
                                    actual.as_str(),
                                    expected,
                                    "json={json} reasoning={reasoning:?} cap={cap} maxChars={maximum} limit={limit} lower={lower} query={query}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    let prep = Preparation::new(Control::default(), 4 << 20).unwrap();
    let budget = NativeBudget::from_preparation(&prep).unwrap();
    for reasoning in [None, Some("demand; derived=1")] {
        for boolean in [false, true] {
            assert_eq!(
                owned_ask(
                    "ds",
                    Some(4),
                    boolean,
                    Some(0.25),
                    reasoning,
                    false,
                    &budget
                )
                .unwrap()
                .as_str(),
                super::super::ask_table(Some(4), boolean, reasoning)
            );
            assert_eq!(
                owned_ask("ds", Some(4), boolean, Some(0.25), reasoning, true, &budget)
                    .unwrap()
                    .as_str(),
                super::super::ask_json("ds", Some(4), boolean, Some(0.25), reasoning)
            );
        }
    }
}

#[test]
fn compact_page_real_refusal_and_final_clone_preserve_original_receiver() {
    let store = Store::in_memory(StoreOptions::default());
    let query = format!(
        "SELECT ?v WHERE {{ VALUES ?v {{ \"{}\" }} }}",
        "λ".repeat(64 << 10)
    );
    let result = sparql::query(store.snapshot(), &query, &QueryOptions::default()).unwrap();
    let page = QueryPage {
        paging: Paging::Legacy,
        dataset: "physical",
        commit: Some(3),
        query_type: "SELECT",
        vars: Some(result.variables()),
        rows: RowSource::Solutions(&result, 0..result.len()),
        more_beyond: false,
        total: Some(1),
        total_is_lower_bound: false,
        offset: 0,
        max_rows: 1,
        max_bytes: 1 << 20,
        max_chars: usize::MAX,
        elapsed_ms: Some(0.0),
        reasoning: None,
    };
    let prefixes = Prefixes::new(&BTreeMap::new());
    let pool = QueryPool::new(16 << 20);
    let grant = Arc::new(pool.empty_grant());
    let cancel = Arc::new(AtomicBool::new(false));
    let preparation =
        Preparation::with_grant(Control::with_cancel(cancel.clone()), 4 << 20, grant.clone())
            .unwrap();
    let budget = NativeBudget::from_preparation(&preparation).unwrap();
    let before = grant.used();
    let compact = owned_page(&page, &prefixes, true, &budget).unwrap();
    let CompactPage::Json(json) = compact else {
        panic!("compact JSON owner");
    };
    let last = json.clone();
    assert_eq!(json.as_str().as_ptr(), last.as_str().as_ptr());
    let held = grant.used();
    assert!(held >= before + json.as_str().len() as u64);
    drop(json);
    cancel.store(true, Ordering::SeqCst);
    assert!(matches!(
        owned_page(&page, &prefixes, false, &budget),
        Err(Error::Cancelled)
    ));
    assert_eq!(grant.used(), held);
    drop(budget);
    drop(preparation);
    assert!(grant.used() >= last.as_str().len() as u64);
    assert!(last.as_str().contains("λλλλ"));
    drop(last);
    assert_eq!(grant.used(), 0);
    drop(grant);
    assert_eq!(pool.granted(), 0);
    let small = Preparation::new(Control::default(), 4096).unwrap();
    let small = NativeBudget::from_preparation(&small).unwrap();
    for json in [false, true] {
        assert!(
            matches!(owned_page(&page, &prefixes, json, &small), Err(Error::BudgetExceeded(b))
                if b.kind == sparkles::BudgetKind::Memory && b.limit == 4096)
        );
    }
}

#[test]
fn compact_triple_page_walks_deep_borrowed_terms_on_small_stack() {
    use oxrdf::{Literal, NamedNode, NamedOrBlankNode, Triple};
    let mut object = Term::Literal(Literal::new_simple_literal("leaf"));
    for _ in 0..512 {
        object = Term::Triple(Box::new(Triple {
            subject: NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("urn:s")),
            predicate: NamedNode::new_unchecked("urn:p"),
            object,
        }));
    }
    let triples = [Triple {
        subject: NamedOrBlankNode::NamedNode(NamedNode::new_unchecked("urn:s")),
        predicate: NamedNode::new_unchecked("urn:p"),
        object,
    }];
    let prefixes = Prefixes::new(&BTreeMap::new());
    let preparation = Preparation::new(Control::default(), 4 << 20).unwrap();
    let budget = NativeBudget::from_preparation(&preparation).unwrap();
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(128 << 10)
            .spawn_scoped(scope, || {
                let page = QueryPage {
                    paging: Paging::Legacy,
                    dataset: "deep",
                    commit: Some(1),
                    query_type: "CONSTRUCT",
                    vars: None,
                    rows: RowSource::Triples(&triples),
                    more_beyond: false,
                    total: Some(1),
                    total_is_lower_bound: false,
                    offset: 0,
                    max_rows: 1,
                    max_bytes: 1 << 20,
                    max_chars: usize::MAX,
                    elapsed_ms: Some(0.0),
                    reasoning: None,
                };
                for json in [false, true] {
                    let output = owned_page(&page, &prefixes, json, &budget).unwrap();
                    assert!(output.as_str().contains("leaf"));
                    assert!(output.as_str().len() > 256 * 20);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    });
}

#[test]
fn owned_table_fits_exact_max_bytes_and_truncates_one_byte_below() {
    let store = Store::in_memory(StoreOptions::default());
    let prefixes = Prefixes::new(&BTreeMap::from([("ex".into(), "http://ex.org/".into())]));
    let result = sparql::query(
        store.snapshot(),
        "PREFIX ex:<http://ex.org/> SELECT ?s WHERE { VALUES ?s { ex:a } }",
        &QueryOptions::default(),
    )
    .unwrap();
    let budget = result.output_budget().native_budget().unwrap();
    let make_page = |cap: usize| QueryPage {
        paging: Paging::Legacy,
        dataset: "actual",
        commit: Some(1),
        query_type: "SELECT",
        vars: Some(result.variables()),
        rows: RowSource::Solutions(&result, 0..result.len()),
        more_beyond: false,
        total: Some(result.len()),
        total_is_lower_bound: false,
        offset: 0,
        max_rows: 100,
        max_bytes: cap,
        max_chars: 200,
        elapsed_ms: Some(0.1),
        reasoning: None,
    };
    let full = owned_page(&make_page(4096), &prefixes, false, &budget).unwrap();
    let exact_len = full.as_str().len();
    assert!(!full.as_str().contains("TRUNCATED"));

    // Exact final byte length fits in `owned_page` (the legacy `render::table` oracle
    // counted one spare byte for the trailing newline it later popped, so it truncated here).
    let at_exact = owned_page(&make_page(exact_len), &prefixes, false, &budget).unwrap();
    assert_eq!(at_exact.as_str(), full.as_str());
    assert_eq!(at_exact.as_str().len(), exact_len);
    let legacy_at_exact = super::super::table(&make_page(exact_len), &prefixes);
    assert!(legacy_at_exact.contains("TRUNCATED: maxBytes="));

    let one_below = owned_page(&make_page(exact_len - 1), &prefixes, false, &budget).unwrap();
    assert!(
        one_below.as_str().contains("TRUNCATED: maxBytes="),
        "expected truncation at exact_len - 1 ({}), got:\n{}",
        exact_len - 1,
        one_below.as_str()
    );
}

#[test]
fn table_and_json_omit_commit_and_elapsed_ms_when_none() {
    let store = Store::in_memory(StoreOptions::default());
    let prefixes = Prefixes::new(&BTreeMap::new());
    let result = sparql::query(
        store.snapshot(),
        "SELECT ?s WHERE { VALUES ?s { <urn:a> <urn:b> } }",
        &QueryOptions::default(),
    )
    .unwrap();
    let budget = result.output_budget().native_budget().unwrap();
    let page = QueryPage {
        paging: Paging::Legacy,
        dataset: "ds",
        commit: None,
        query_type: "SELECT",
        vars: Some(result.variables()),
        rows: RowSource::Solutions(&result, 0..1),
        more_beyond: true,
        total: Some(2),
        total_is_lower_bound: false,
        offset: 0,
        max_rows: 1,
        max_bytes: 4096,
        max_chars: 200,
        elapsed_ms: None,
        reasoning: None,
    };
    let tbl = owned_page(&page, &prefixes, false, &budget).unwrap();
    assert!(
        !tbl.as_str().contains("commit"),
        "table header must omit commit: {}",
        tbl.as_str()
    );
    assert!(
        !tbl.as_str().contains("atCommit"),
        "table truncation trailer must omit atCommit: {}",
        tbl.as_str()
    );
    assert!(tbl.as_str().contains("offset=1"), "{}", tbl.as_str());

    let js = owned_page(&page, &prefixes, true, &budget).unwrap();
    let doc: serde_json::Value = serde_json::from_str(js.as_str()).unwrap();
    assert!(doc.get("commit").is_none(), "{doc}");
    assert!(doc.get("elapsedMs").is_none(), "{doc}");
    assert!(doc["truncated"]["next"].get("atCommit").is_none(), "{doc}");

    let ask_tbl = owned_ask("ds", None, true, None, None, false, &budget).unwrap();
    assert!(!ask_tbl.as_str().contains("commit"), "{}", ask_tbl.as_str());
    let ask_js = owned_ask("ds", None, true, None, None, true, &budget).unwrap();
    let ask_doc: serde_json::Value = serde_json::from_str(ask_js.as_str()).unwrap();
    assert!(ask_doc.get("commit").is_none(), "{ask_doc}");
    assert!(ask_doc.get("elapsedMs").is_none(), "{ask_doc}");
}

#[test]
fn compact_select_decodes_only_the_visible_range_and_one_row_at_a_time() {
    let store = Store::in_memory(StoreOptions::default());
    let value = "z".repeat(32 << 10);
    let query = format!(
        "SELECT ?s WHERE {{ VALUES ?i {{ 0 {} }} BIND(IF(?i = 0, <urn:skip>, \"{value}\") AS ?s) }}",
        "1 ".repeat(128)
    );
    let pool = QueryPool::new(64 << 20);
    let result = sparql::query(
        store.snapshot(),
        &query,
        &QueryOptions {
            pool: Some(pool.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let budget = result.output_budget();
    let native = budget.native_budget().unwrap();
    let page = QueryPage {
        paging: Paging::Legacy,
        dataset: "ds",
        commit: None,
        query_type: "SELECT",
        vars: Some(result.variables()),
        rows: RowSource::Solutions(&result, 1..result.len()),
        more_beyond: false,
        total: None,
        total_is_lower_bound: false,
        offset: 1,
        max_rows: 128,
        max_bytes: 512,
        max_chars: 24,
        elapsed_ms: None,
        reasoning: None,
    };
    let prefixes = Prefixes::new(&BTreeMap::new());
    // Leave the result its original grant. A decoded page would need an
    // additional granule while a single decoded row fits the existing one.
    let blocker = pool.try_grant(pool.capacity() - pool.granted()).unwrap();
    for json in [false, true] {
        let compact = owned_page(&page, &prefixes, json, &native).unwrap();
        assert!(!compact.as_str().contains("urn:skip"));
        assert!(compact.as_str().contains("zzzz"));
        assert!(compact.as_str().len() <= 512);
    }
    assert!(matches!(
        result.rows_range(1..result.len()),
        Err(Error::BudgetExceeded(_))
    ));
    drop((blocker, native, budget, result));
    assert_eq!(pool.granted(), 0);
}
