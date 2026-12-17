//! SELECT previews and continuation contracts over the real tools/call adapter.
use super::*;

async fn page(c: &mut Client, args: Value) -> Value {
    serde_json::from_str(&c.text("sparql_query", args).await).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_lookahead_and_explicit_count_respect_the_inner_slice() {
    let mut c = Client::start(server_with(
        &[("t", &[&numbers(200)])],
        McpConfig::default(),
    ));
    let q = "SELECT ?v { ?s ex:v ?v } ORDER BY ?v LIMIT 150 OFFSET 3";
    let preview = page(&mut c, json!({"query":q, "format":"json"})).await;
    assert_eq!(preview["returned"], 100);
    assert_eq!(preview["rows"][0][0], "3");
    assert!(preview["total"].is_null());
    let exact = page(
        &mut c,
        json!({"query":q, "format":"json", "exactTotal":true}),
    )
    .await;
    assert_eq!(exact["total"], 150);
    assert_eq!(exact["rows"], preview["rows"]);
    let tail = page(
        &mut c,
        json!({"query":q, "format":"json", "cursor":preview["truncated"]["next"]["cursor"]}),
    )
    .await;
    assert_eq!(tail["offset"], 100);
    assert_eq!(tail["rows"][0][0], "103");
    assert_eq!(tail["total"], 150);
    assert_eq!(tail["returned"], 50);
    assert!(tail["truncated"].is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_page_pins_commit_order_options_and_caller_and_survives_cancellation() {
    let server = fixture_server();
    let ds = server.state.get("t").unwrap();
    let mut c = Client::start(server.clone());
    let q = "SELECT ?p WHERE { ?p a ex:Person } ORDER BY ?p";
    let mut args = json!({"query":q, "format":"json", "maxRows":1, "reasoning":false});
    let first = page(&mut c, args.clone()).await;
    let next = &first["truncated"]["next"];
    assert_eq!(next["atCommit"], 1);
    assert_eq!(next["offset"], 1);
    assert!(next["cursor"].is_string());
    args["cursor"] = next["cursor"].clone();
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { <http://ex.org/aaron> a <http://ex.org/Person> }",
        &sparkles::sparql::QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(head(&server, "t"), 2);
    for (key, change) in [
        ("atCommit", json!(2)),
        ("at", json!("head")),
        ("offset", json!(2)),
        (
            "query",
            json!("SELECT ?p WHERE { ?p a ex:Person } ORDER BY DESC(?p)"),
        ),
        ("reasoning", json!(true)),
        ("exactTotal", json!(true)),
        ("maxRows", json!(2)),
        ("maxBytes", json!(4096)),
        ("maxTermChars", json!(40)),
        ("format", json!("table")),
        ("timeoutSeconds", json!(2)),
    ] {
        let mut changed = args.clone();
        changed[key] = change;
        let (_, e) = c.error("sparql_query", changed).await;
        assert_eq!(e["code"], "cursor-mismatch", "{key}: {e}");
    }
    let rejected = |principal, cancelled| {
        let mut call = Call {
            arrived: Instant::now(),
            cancel: Arc::new(AtomicBool::new(cancelled)),
            request_id: "paging".into(),
            principal,
            headers: None,
            held: None,
            grant: None,
            preparation: None,
            stored_writes: None,
        };
        server
            .run_now("sparql_query", args.as_object().unwrap().clone(), &mut call)
            .err()
            .unwrap()
    };
    assert_eq!(
        rejected(Principal::local(), true).code.as_ref(),
        "cancelled"
    );
    assert_eq!(
        rejected(
            Principal::local().hiding_graphs(&["urn:other".into()]),
            false
        )
        .code
        .as_ref(),
        "cursor-mismatch"
    );
    args["exactTotal"] = false.into();
    args["maxBytes"] = 65536.into();
    let resumed = page(&mut c, args.clone()).await;
    assert_eq!(resumed["commit"], 1);
    assert_eq!(resumed["rows"], json!([["ex:bob"]]));
    let live = page(&mut c, json!({"query":q,"format":"json"})).await;
    assert_eq!(live["rows"][0][0], "ex:aaron");
    server.shared.pins.advance(pins::IDLE);
    let (_, e) = c.error("sparql_query", args).await;
    assert_eq!(e, json!({"code":"cursor-expired","status":410}));
}

#[tokio::test(flavor = "multi_thread")]
async fn unstable_or_nonadvancing_previews_do_not_offer_a_next_page() {
    let mut c = Client::start(fixture_server());
    for q in [
        "SELECT ?p { ?p a ex:Person }",
        "SELECT ?p { ?p a ex:Person } ORDER BY RAND() ?p",
        "SELECT ?p { { SELECT ?p { ?p a ex:Person } ORDER BY ?p } }",
        "SELECT ?p ?age { ?p ex:age ?age } ORDER BY ?age",
    ] {
        let result = page(&mut c, json!({"query":q,"maxRows":1,"format":"json"})).await;
        assert_eq!(
            result["truncated"]["unavailable"], "unstable-order",
            "{q}: {result}"
        );
        assert!(result["truncated"]["next"].is_null());
        let (_, error) = c
            .error("sparql_query", json!({"query":q, "offset":1}))
            .await;
        assert_eq!(error["code"], "unstable-order");
    }
    let big = format!(
        "SELECT ?v {{ VALUES ?v {{ \"{}\" }} }} ORDER BY ?v",
        "x".repeat(2000)
    );
    let result = page(
        &mut c,
        json!({"query":big, "format":"json","maxBytes":1024,"maxTermChars":3000}),
    )
    .await;
    assert_eq!(result["returned"], 0);
    assert_eq!(result["truncated"]["unavailable"], "row-too-large");
    assert!(result["truncated"]["next"].is_null());
    let wide = format!("SELECT ?{} WHERE {{}}", "x".repeat(1500));
    for format in ["json", "table"] {
        let (_, error) = c
            .error(
                "sparql_query",
                json!({"query":wide,"format":format,"maxBytes":1024}),
            )
            .await;
        assert_eq!(error["code"], "budget-result-bytes");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn byte_truncation_advances_by_rendered_rows_and_cursor_capacity_is_bounded() {
    let server = server_with(&[("t", &[&numbers(100)])], McpConfig::default());
    let mut c = Client::start(server.clone());
    let mut args = json!({"query":"SELECT ?v ?s { ?s ex:v ?v } ORDER BY ?v ?s", "maxBytes":1024,"format":"json"});
    let first = page(&mut c, args.clone()).await;
    assert_eq!(first["truncated"]["reason"], "maxBytes");
    let n = first["returned"].as_u64().unwrap();
    assert!(n > 0 && n < 100);
    let token = &first["truncated"]["next"]["cursor"];
    args["cursor"] = token.clone();
    let second = page(&mut c, args.clone()).await;
    assert_eq!(second["rows"][0][0], n.to_string());
    assert_eq!(second["offset"], n);
    for _ in 0..pins::CURSORS_PER_PIN {
        let _ = page(&mut c, json!({"query":"SELECT ?v { VALUES ?v {1 2} } ORDER BY ?v","maxRows":1,"format":"json"})).await;
    }
    let (_, e) = c.error("sparql_query", args).await;
    assert_eq!(e["code"], "cursor-expired");
}

#[tokio::test(flavor = "multi_thread")]
async fn stored_page_requires_the_same_tool_and_bound_list() {
    let server = fixture_server();
    let ds = server.state.get("t").unwrap();
    for name in ["people", "others"] {
        let definition = serde_json::from_value(json!({
            "query":"PREFIX ex: <http://ex.org/> SELECT ?who WHERE { ?who a ex:Person } ORDER BY ?who",
            "parameters":{"who":{"type":"iri","list":true}}
        })).unwrap();
        ds.queries
            .put(
                name,
                definition,
                sparkles::stored::Change::default(),
                sparkles::stored::Viewer::TRUSTED,
            )
            .unwrap();
    }
    let mut c = Client::start(server);
    let mut args = json!({"who":["<http://ex.org/alice>", "<http://ex.org/bob>"], "maxRows":1, "format":"json", "exactTotal":true});
    let first: Value = serde_json::from_str(&c.text("t__people", args.clone()).await).unwrap();
    assert_eq!(first["total"], 2);
    args["cursor"] = first["truncated"]["next"]["cursor"].clone();
    assert!(args["cursor"].is_string(), "{first}");
    let (_, e) = c.error("t__others", args.clone()).await;
    assert_eq!(e["code"], "cursor-mismatch");
    let mut changed = args.clone();
    changed["who"] = json!(["<http://ex.org/alice>"]);
    let (_, e) = c.error("t__people", changed).await;
    assert_eq!(e["code"], "cursor-mismatch");
    let last: Value = serde_json::from_str(&c.text("t__people", args).await).unwrap();
    assert_eq!(last["rows"], json!([["ex:bob"]]));
}

#[tokio::test(flavor = "multi_thread")]
async fn registering_a_page_after_pin_eviction_restores_its_snapshot() {
    let server = fixture_server();
    let ds = server.state.get("t").unwrap();
    let pins = &server.shared.pins;
    let mut c = Client::start(server.clone());
    let mut args =
        json!({"query":"SELECT ?p { ?p a ex:Person } ORDER BY ?p", "format":"json", "maxRows":1});
    let first = page(&mut c, args.clone()).await;
    assert_eq!(first["rows"], json!([["ex:alice"]]));
    let token = first["truncated"]["next"]["cursor"].as_str().unwrap();
    // Hold the same snapshot and continuation metadata as an in-flight query
    // that has rendered the page but has not registered its cursor yet.
    let (held, mut cursor) = pins.resume(&ds, token).unwrap();
    cursor.id = uuid::Uuid::new_v4();
    for i in 0..pins::PER_DATASET {
        sparkles::sparql::update::update(
            &ds.store,
            &format!("INSERT DATA {{ <http://ex.org/a{i}> a <http://ex.org/Person> }}"),
            &sparkles::sparql::QueryOptions::default(),
        )
        .unwrap();
        resolve(pins, &ds, None).unwrap();
    }
    assert!(!pins.holds(&ds, 1));
    pins.remember(&ds, held, cursor);
    assert!(pins.holds(&ds, 1));
    assert!(!pins.holds(&ds, 2));
    assert!(pins.resume(&ds, token).is_err());
    args["cursor"] = json!(cursor.id);
    let last = page(&mut c, args).await;
    assert_eq!(last["commit"], 1);
    assert_eq!(last["rows"], json!([["ex:bob"]]));
}
