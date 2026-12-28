//! JSON-LD forms selected with `Accept` or with URL parameters.

use super::*;
use serde_json::json;

const PEOPLE: &str = "/ds/sparql?query=CONSTRUCT%20WHERE%20%7B%3Fs%20%3Chttp%3A%2F%2Fxmlns.com%2Ffoaf%2F0.1%2Fname%3E%20%3Fn%7D";
const CONTEXT: &str = "%7B%22name%22%3A%22http%3A%2F%2Fxmlns.com%2Ffoaf%2F0.1%2Fname%22%7D";

fn profile(form: &str) -> String {
    format!("application/ld+json;profile=\"http://www.w3.org/ns/json-ld#{form}\"")
}

fn with_contexts() -> Server {
    let s = server_with(
        StoreOptions::default(),
        |state| {
            let mut documents = sparkles::jsonld::MapLoader::new();
            documents
                .insert(
                    "http://ctx.test/people",
                    json!({"@context": {"@vocab": "http://xmlns.com/foaf/0.1/"}}),
                )
                .insert(
                    "http://ctx.test/frame",
                    json!({
                        "@context": "http://ctx.test/people",
                        "@id": "http://example.org/alice"
                    }),
                );
            state.jsonld_contexts = Arc::new(documents);
        },
        Some(("ds", DbType::Mem)),
    );
    let ds = s.state.get("ds").unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    s
}

#[tokio::test]
async fn the_accept_profile_selects_the_form() {
    let s = server();
    let r = get_accept(&s.app, PEOPLE, Some(&profile("expanded"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.content_type, profile("expanded"));
    assert_eq!(
        r.json(),
        json!([
            {
                "@id": "http://example.org/alice",
                "http://xmlns.com/foaf/0.1/name": [{"@value": "Alice"}]
            },
            {
                "@id": "http://example.org/bob",
                "http://xmlns.com/foaf/0.1/name": [{"@value": "Bob"}]
            }
        ])
    );
    let r = get_accept(&s.app, PEOPLE, Some(&profile("compacted"))).await;
    assert_eq!(r.content_type, profile("compacted"));
    assert_eq!(r.json()["@graph"].as_array().unwrap().len(), 2);
    // without a profile the response is as before, and other syntaxes are left alone
    let r = get_accept(&s.app, PEOPLE, Some("application/ld+json")).await;
    assert_eq!(r.content_type, "application/ld+json");
    let both = format!("text/turtle, {};q=0.5", profile("expanded"));
    let r = get_accept(&s.app, PEOPLE, Some(&both)).await;
    assert!(r.content_type.starts_with("text/turtle"), "{}", r.text());
    // a frame has to come with the request
    let r = get_accept(&s.app, PEOPLE, Some(&profile("framed"))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn parameters_select_the_form_context_and_frame() {
    let s = with_contexts();
    let uri = format!("{PEOPLE}&jsonld=compact&jsonld-context={CONTEXT}");
    let r = get_accept(&s.app, &uri, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.content_type, profile("compacted"));
    assert_eq!(
        r.json(),
        json!({
            "@context": {"name": "http://xmlns.com/foaf/0.1/name"},
            "@graph": [
                {"@id": "http://example.org/alice", "name": "Alice"},
                {"@id": "http://example.org/bob", "name": "Bob"}
            ]
        })
    );

    let uri = format!("{PEOPLE}&jsonld-frame=http://ctx.test/frame");
    let r = get_accept(&s.app, &uri, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.content_type, profile("framed"));
    assert_eq!(
        r.json(),
        json!({
            "@context": "http://ctx.test/people",
            "@id": "http://example.org/alice",
            "name": "Alice"
        })
    );

    // a query sent as a body takes the parameters of the URL
    let r = send(
        &s.app,
        req(
            "POST",
            "/ds/sparql?jsonld=expand",
            Some("application/sparql-query"),
            "DESCRIBE <http://example.org/carol>",
        ),
    )
    .await;
    assert_eq!(r.content_type, profile("expanded"), "{}", r.text());
    assert_eq!(r.json()[0]["@id"], "http://example.org/carol");
}

#[tokio::test]
async fn nothing_outside_the_registered_documents_is_loaded() {
    let s = with_contexts();
    for parameters in [
        "jsonld=compact&jsonld-context=http://127.0.0.1:1/context",
        "jsonld-frame=file:///etc/passwd",
        // a remote context inside an inline one
        "jsonld=compact&jsonld-context=%7B%22%40context%22%3A%22http%3A%2F%2F127.0.0.1%3A1%2F%22%7D",
        "jsonld=tree",
        "jsonld=frame",
        "jsonld=expand&jsonld-context=%7B%7D",
        "jsonld=compact&jsonld-context=%7B",
    ] {
        let r = get_accept(&s.app, &format!("{PEOPLE}&{parameters}"), None).await;
        assert_eq!(
            r.status,
            StatusCode::BAD_REQUEST,
            "{parameters}: {}",
            r.text()
        );
        assert_eq!(r.json()["code"], "invalid-jsonld", "{parameters}");
    }
}

#[tokio::test]
async fn graph_store_reads_take_a_form_and_lose_the_tag_of_the_plain_document() {
    let s = server();
    let plain = Request::get("/ds/data?default")
        .header(header::ACCEPT, "application/ld+json")
        .body(Body::empty())
        .unwrap();
    let (r, headers) = send_h(&s.app, plain).await;
    assert_eq!(r.status, StatusCode::OK);
    let tag = headers[header::ETAG].clone();
    let selected = |method: &str| {
        Request::builder()
            .method(method)
            .uri("/ds/data?graph=http://example.org/g1")
            .header(header::ACCEPT, profile("flattened"))
            .header(header::IF_NONE_MATCH, tag.clone())
            .body(Body::empty())
            .unwrap()
    };
    let (r, headers) = send_h(&s.app, selected("GET")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.content_type, profile("flattened"));
    assert!(!headers.contains_key(header::ETAG));
    assert!(headers.contains_key("sparkles-commit"));
    assert_eq!(
        r.json(),
        json!([
            {
                "@id": "http://example.org/dave",
                "@type": ["http://example.org/Person"],
                "http://xmlns.com/foaf/0.1/age": [{"@value": "unknown"}]
            }
        ])
    );
    let (r, headers) = send_h(&s.app, selected("HEAD")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], profile("flattened"));
    assert!(r.body.is_empty());
    // the whole dataset keeps its graphs
    let r = get_accept(&s.app, "/ds/data?jsonld=expand", None).await;
    let graphs = r.json();
    let named = graphs
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["@id"] == "http://example.org/g1")
        .unwrap();
    assert_eq!(named["@graph"][0]["@id"], "http://example.org/dave");
}

#[tokio::test]
async fn a_result_past_the_response_budget_is_refused() {
    let s = server_with(
        StoreOptions::default(),
        |state| state.limits.max_result_bytes = Some(64),
        Some(("ds", DbType::Mem)),
    );
    let query = "CONSTRUCT { ?s <http://example.org/p> ?o } \
                 WHERE { VALUES (?s ?o) { (<http://example.org/a> \"a long enough value\") } }";
    let r = send(
        &s.app,
        req(
            "POST",
            "/ds/sparql?jsonld=expand",
            Some("application/sparql-query"),
            query,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
}

#[tokio::test]
async fn a_query_that_fails_late_answers_with_its_status() {
    // the answer passes the size after which it streams, and then the budget
    let s = server_with(
        StoreOptions::default(),
        |state| state.limits.max_result_bytes = Some(2 << 20),
        Some(("ds", DbType::Mem)),
    );
    let text = "x".repeat(64 << 10);
    let data: String = (0..48)
        .map(|i| format!("<http://example.org/{i}> <http://example.org/p> \"{text}\" .\n"))
        .collect();
    let ds = s.state.get("ds").unwrap();
    load_rdf(&ds.store, &data, oxrdfio::RdfFormat::NTriples);
    let query = "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }";
    for params in ["jsonld=expand", "jsonld=expand&execution=streaming"] {
        let uri = format!("/ds/sparql?{params}");
        let kind = Some("application/sparql-query");
        let r = send(&s.app, req("POST", &uri, kind, query)).await;
        assert_eq!(
            r.status,
            StatusCode::INSUFFICIENT_STORAGE,
            "{params}: {}",
            r.text()
        );
        assert_eq!(r.json()["budget"], "result-bytes", "{params}");
    }
}

const SMALL: &str = "CONSTRUCT { ?s <http://example.org/p> ?o } \
                     WHERE { VALUES (?s ?o) { (<http://example.org/a> 1) } }";

async fn small_query(s: &Server, params: &str) -> Resp {
    let uri = format!("/ds/sparql?{params}");
    let kind = Some("application/sparql-query");
    send(&s.app, req("POST", &uri, kind, SMALL)).await
}

#[tokio::test]
async fn a_small_document_fits_a_small_memory_budget() {
    let s = server_with(
        StoreOptions::default(),
        |state| state.limits.query_memory_bytes = Some(8 << 20),
        Some(("ds", DbType::Mem)),
    );
    let r = small_query(&s, "jsonld=expand").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()[0]["@id"], "http://example.org/a");
}

#[tokio::test]
async fn the_budgets_of_the_request_hold_for_the_form() {
    // the context makes a large document of a small answer, so only the form can exceed
    // the budgets
    let s = server_with(
        StoreOptions::default(),
        |state| {
            let mut documents = sparkles::jsonld::MapLoader::new();
            let iri = format!("http://example.org/{}", "x".repeat(1100 << 10));
            documents.insert("http://ctx.test/large", json!({"@context": {"t": iri}}));
            state.jsonld_contexts = Arc::new(documents);
        },
        Some(("ds", DbType::Mem)),
    );
    let form = "jsonld=compact&jsonld-context=http%3A%2F%2Fctx.test%2Flarge";
    let r = small_query(&s, form).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    for budget in ["memory-mb=1", "max-result-mb=1"] {
        let r = small_query(&s, &format!("{form}&{budget}")).await;
        assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{budget}");
        let r = small_query(&s, &format!("jsonld=expand&{budget}")).await;
        assert_eq!(r.status, StatusCode::OK, "{budget}: {}", r.text());
    }
    // the live progress of the query ends as the response does, although its own answer
    // was complete in each case
    let invalid = "jsonld=compact&jsonld-context=%7B%22a%22%3A1%7D";
    let (full, bad) = (StatusCode::INSUFFICIENT_STORAGE, StatusCode::BAD_REQUEST);
    for (n, (params, status, outcome)) in [
        (form.to_owned(), StatusCode::OK, "ok"),
        (format!("{form}&max-result-mb=1"), full, "budget"),
        (format!("{form}&memory-mb=1"), full, "budget"),
        (invalid.to_owned(), bad, "error"),
    ]
    .into_iter()
    .enumerate()
    {
        for execution in ["auto", "streaming"] {
            let id = format!("form-{execution}-{n}");
            let uri = format!("/ds/sparql?{params}&execution={execution}");
            let kind = Some("application/sparql-query");
            let mut watched = req("POST", &uri, kind, SMALL);
            let headers = watched.headers_mut();
            headers.insert("sparkles-progress", "true".parse().unwrap());
            headers.insert("x-request-id", id.parse().unwrap());
            let r = send(&s.app, watched).await;
            assert_eq!(r.status, status, "{id}: {}", r.text());
            let r = get_accept(
                &s.app,
                &format!("/api/v1/server/queries/{id}"),
                Some("application/json"),
            )
            .await;
            assert_eq!(r.status, StatusCode::OK, "{id}: {}", r.text());
            let end = r.json();
            assert_eq!(end["state"], "ended", "{id}: {end:#}");
            assert_eq!(end["outcome"], outcome, "{id}: {end:#}");
        }
    }
}

/// Compare to the middleware's byte-body fallback, including its lenient parser.
/// Both requests run through negotiation, the route, admission and final encoding.
async fn compare_forms(s: &Server, path: &str) {
    let context = enc(r#"{"name":"http://ex/name","ex":"http://ex/"}"#);
    let frame = enc(r#"{"@context":{"ex":"http://ex/"},"@id":"http://ex/a"}"#);
    for params in [
        "jsonld=expand".to_owned(),
        "jsonld=compact".to_owned(),
        format!("jsonld=compact&jsonld-context={context}"),
        "jsonld=flatten".to_owned(),
        format!("jsonld=flatten&jsonld-context={context}"),
        format!("jsonld-frame={frame}"),
    ] {
        let uri = format!("{path}&{params}");
        let get = || get_accept(&s.app, &uri, None);
        let plain = crate::jsonld::EXPECT_DIRECT.scope(false, get()).await;
        let direct = crate::jsonld::EXPECT_DIRECT.scope(true, get()).await;
        assert_eq!(plain.status, StatusCode::OK, "{uri}: {}", plain.text());
        assert_eq!(direct.status, plain.status, "{uri}: {}", direct.text());
        assert_eq!(direct.content_type, plain.content_type);
        assert_eq!(direct.json(), plain.json(), "{uri}");
    }
}

#[tokio::test]
async fn direct_forms_match_plain_jsonld_for_graphs_datasets_and_cursors() {
    let s = server_with(StoreOptions::default(), |_| {}, Some(("ds", DbType::Mem)));
    compare_forms(&s, "/ds/data?default").await;
    let data = r#"
        @prefix ex: <http://ex/> .
        ex:a a ex:Person ; ex:name "Café"@fr-CA, "A\nB" ; ex:other _:b ;
             ex:list ("one" "two") ; ex:typed "007"^^ex:code .
        _:b ex:name "مرحبا"@ar--rtl .
        GRAPH ex:g { _:b ex:knows ex:a ; ex:value 23 . }
        GRAPH ex:h { _:b ex:knows ex:a . }
    "#;
    load_rdf(
        &s.state.get("ds").unwrap().store,
        data,
        oxrdfio::RdfFormat::TriG,
    );
    for path in [
        "/ds/data?format=jsonld",
        "/ds/data?graph=http://ex/g",
        "/ds/data?graph=union",
    ] {
        compare_forms(&s, path).await;
    }
    let query = enc("CONSTRUCT WHERE { ?s ?p ?o }");
    for execution in ["auto", "streaming"] {
        compare_forms(
            &s,
            &format!("/ds/sparql?execution={execution}&query={query}"),
        )
        .await;
    }
    s.state
        .get("ds")
        .unwrap()
        .dataset
        .reasoning()
        .rdfs()
        .set(sparkles::reasoning::rdfs::NewSchema::Graph(
            "default".into(),
        ))
        .unwrap();
    compare_forms(&s, "/ds/data?default&rdfs=true").await;
}

#[tokio::test]
async fn direct_form_errors_match_plain_jsonld() {
    let s = server();
    for params in [
        format!("jsonld-context={}", enc(r#"{"name":1}"#)),
        format!("jsonld-frame={}", enc(r#"{"@id":42}"#)),
    ] {
        let uri = format!("{PEOPLE}&{params}");
        let get = || get_accept(&s.app, &uri, None);
        let plain = crate::jsonld::EXPECT_DIRECT.scope(false, get()).await;
        let direct = crate::jsonld::EXPECT_DIRECT.scope(true, get()).await;
        assert_eq!(plain.status, StatusCode::BAD_REQUEST, "{}", plain.text());
        assert_eq!(direct.status, plain.status);
        assert_eq!(direct.json()["code"], "invalid-jsonld");
        assert_eq!(direct.json()["error"], plain.json()["error"]);
    }
    load_rdf(
        &s.state.get("ds").unwrap().store,
        "<http://ex/s> <http://ex/p> <<( <http://ex/a> <http://ex/p> <http://ex/b> )>> .",
        oxrdfio::RdfFormat::NTriples,
    );
    for path in [
        "/ds/data?default",
        "/ds/sparql?query=CONSTRUCT%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D",
    ] {
        let uri = format!("{path}&jsonld=expand");
        let plain = crate::jsonld::EXPECT_DIRECT
            .scope(false, get_accept(&s.app, &uri, None))
            .await;
        let direct = get_accept(&s.app, &uri, None).await;
        assert!(plain.status.is_server_error() || plain.status.is_client_error());
        assert_eq!(direct.status, plain.status);
        assert_eq!(direct.json()["code"], plain.json()["code"]);
    }
}

#[tokio::test]
async fn a_small_frame_cannot_bypass_the_plain_response_byte_limits() {
    for export in [false, true] {
        let s = server_with(
            StoreOptions::default(),
            |st| {
                if export {
                    st.limits.max_export_bytes = Some(256);
                } else {
                    st.limits.max_result_bytes = Some(256);
                }
            },
            Some(("ds", DbType::Mem)),
        );
        let data = format!("<http://ex/s> <http://ex/p> \"{}\" .", "x".repeat(500));
        load_rdf(
            &s.state.get("ds").unwrap().store,
            &data,
            oxrdfio::RdfFormat::NTriples,
        );
        let uri = format!(
            "/ds/data?default&jsonld-frame={}",
            enc(r#"{"@id":"http://ex/missing"}"#)
        );
        let r = get_accept(&s.app, &uri, None).await;
        assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
        assert_eq!(r.json()["budget"], "result-bytes");
    }
}

#[tokio::test]
async fn force_accept_keeps_the_plain_jsonld_body() {
    let s = server();
    for execution in ["auto", "streaming"] {
        let params = format!("execution={execution}&force-accept");
        let plain = small_query(&s, &format!("{params}&format=jsonld")).await;
        let form = small_query(&s, &format!("{params}&jsonld=compact")).await;
        assert_eq!(plain.status, StatusCode::OK, "{}", plain.text());
        assert_eq!(form.status, StatusCode::OK, "{}", form.text());
        assert!(form.content_type.starts_with("text/plain"));
        assert_eq!(plain.json()[0]["@id"], "http://example.org/a");
        assert_eq!(form.body, plain.body, "{execution}");
    }
}

#[tokio::test]
async fn a_held_form_retains_only_the_encoded_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::with_memory(
        dir.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
        Some(64 << 20),
    )
    .unwrap();
    // This bounds even the spare capacity of the encoded buffer.
    state.limits.max_result_bytes = Some(256);
    let state = Arc::new(state);
    state.attach("ds", DbType::Mem, None).unwrap();
    let pool = state.catalog.pool().unwrap();
    let request = req(
        "POST",
        "/ds/sparql?execution=streaming&jsonld=expand",
        Some("application/sparql-query"),
        SMALL,
    );
    let response = router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let held = pool.granted();
    let bytes = axum::body::to_bytes(response.into_body(), 256)
        .await
        .unwrap();
    assert!(!bytes.is_empty());
    assert!(
        (bytes.len() as u64..=256).contains(&held),
        "held {held} bytes"
    );
    drop(bytes);
    assert_eq!(pool.granted(), 0);
}
