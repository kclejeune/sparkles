//! Vector indexes that compute their vectors (F08), against a mock embeddings endpoint:
//! the configuration rules of the API, the worker the server starts, text searches and
//! `reembed`.

use super::*;
use sparkles::vector::embed::mock::MockProvider;
use sparkles::vector::embed::{EmbeddingConfig, Environment, SecretSource};

const DIM: usize = 8;

fn put(name: &str, body: &J) -> Request<Body> {
    json_req(
        "PUT",
        &format!("/api/v1/datasets/ds/indexes/vector/{name}"),
        body.to_string(),
    )
}

/// Poll the index's status until its embedding is idle and caught up.
async fn caught_up(app: &Router, name: &str) -> J {
    let mut last = J::Null;
    for _ in 0..500 {
        last = get_json(app, &format!("/api/v1/datasets/ds/indexes/vector/{name}")).await;
        let e = &last["embedding"];
        if e["state"] == "idle" && e["appliedSeq"] == e["headSeq"] {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the embedding did not catch up: {last}");
}

async fn sparql(app: &Router, q: &str) -> Resp {
    get_uri(
        app,
        &format!(
            "/ds/sparql?query={}",
            percent_encoding::utf8_percent_encode(q, percent_encoding::NON_ALPHANUMERIC)
        ),
    )
    .await
}

#[tokio::test]
async fn embedding_indexes_through_the_api() {
    let mock = MockProvider::start(DIM);
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key");
    std::fs::write(&key, "sk-router\n").unwrap();
    sparkles::vector::embed::set_environment(Environment {
        outbound: sparkles::outbound::OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
        secrets: [("mock".to_string(), SecretSource::File(key))].into(),
        ..Default::default()
    });
    let s = server();
    let mut body = serde_json::json!({
        "predicate": "http://example.org/emb",
        "dimension": DIM,
        "embedding": {
            "url": mock.url(),
            "model": "mock-model",
            "predicates": ["http://xmlns.com/foaf/0.1/name"],
            "apiKey": {"env": "HOME"}
        }
    });
    // keys from the server's environment or files are for the command line
    let r = send(&s.app, put("names", &body)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("apiKey"), "{}", r.text());
    body["embedding"]["apiKey"] = serde_json::json!({"secret": "nope"});
    let r = send(&s.app, put("names", &body)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("no secret named"), "{}", r.text());
    body["embedding"]["apiKey"] = serde_json::json!({"secret": "mock"});
    let r = send(&s.app, put("names", &body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());

    // the worker the server started embeds the names already there
    let st = caught_up(&s.app, "names").await;
    assert_eq!(st["embedding"]["embedded"], 2, "{st}");
    assert_eq!(st["embedding"]["model"], "mock-model");
    assert_eq!(
        mock.state().auth.last().unwrap().as_deref(),
        Some("Bearer sk-router")
    );
    // the configuration keeps the secret's name, never the key
    assert!(!st.to_string().contains("sk-router"));

    // a write is embedded after it commits
    let r = send(
        &s.app,
        Request::post("/ds/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(
                "INSERT DATA { <http://example.org/carol> <http://xmlns.com/foaf/0.1/name> \"Carol\" }",
            ))
            .unwrap(),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let st = caught_up(&s.app, "names").await;
    assert_eq!(st["embedding"]["embedded"], 3, "{st}");

    // the metrics, by dataset and index
    let m = get_uri(&s.app, "/$/metrics").await.text();
    for line in [
        "# TYPE sparkles_embedding_requests_total counter",
        "sparkles_embedding_inputs_total{dataset=\"ds\",index=\"names\"} 3",
        "sparkles_embedding_vectors_total{dataset=\"ds\",index=\"names\"} 3",
        "sparkles_embedding_backlog{dataset=\"ds\",index=\"names\"} 0",
        "sparkles_embedding_lag_commits{dataset=\"ds\",index=\"names\"} 0",
        "sparkles_embedding_failures_total{dataset=\"ds\",index=\"names\",kind=\"transient\"} 0",
        "sparkles_embedding_failures_total{dataset=\"ds\",index=\"names\",kind=\"rejected\"} 0",
    ] {
        assert!(m.lines().any(|l| l == line), "{line} in\n{m}");
    }
    let requests = mock.state().requests;
    assert!(
        m.lines().any(|l| l
            == format!(
                "sparkles_embedding_requests_total{{dataset=\"ds\",index=\"names\"}} {requests}"
            )),
        "{m}"
    );

    // searching with text
    let r = sparql(
        &s.app,
        "SELECT ?s WHERE { (?s ?score) <urn:x-sparkles:vectorSearch> (<http://example.org/emb> \"Carol\" 1) }",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        r.text().contains("http://example.org/carol"),
        "{}",
        r.text()
    );
    let r = sparql(
        &s.app,
        "SELECT ?s WHERE { (?s ?score) <urn:x-sparkles:vectorSearch> (<http://example.org/none> \"Carol\" 1) }",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());

    // re-embedding sends every name again
    let before = mock.state().inputs.len();
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/ds/indexes/vector/names/reembed")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    caught_up(&s.app, "names").await;
    assert_eq!(mock.state().inputs.len(), before + 3);
    let r = send(
        &s.app,
        Request::post("/api/v1/datasets/ds/indexes/vector/nope/reembed")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[test]
fn the_api_checks_endpoints_against_the_outbound_policy() {
    let mut e = EmbeddingConfig::new("http://127.0.0.1:9/v1/embeddings", "m")
        .from_predicates(&["http://x/p"]);
    let strict = Environment::default();
    let m = sparkles_runtime::vector::check_embedding(&strict, &e).unwrap_err();
    assert!(m.starts_with("url:") && m.contains("loopback"), "{m}");
    e.url = "https://api.example.org/v1/embeddings".into();
    assert!(sparkles_runtime::vector::check_embedding(&strict, &e).is_ok());
    e.api_key = Some(sparkles::vector::embed::ApiKey::File("/etc/passwd".into()));
    assert!(sparkles_runtime::vector::check_embedding(&strict, &e).is_err());
}

/// `PUT /api/v1/datasets/{ds}/indexes/vector/{name}` without a `dimension` takes that of the vectors the
/// predicate holds at the head, including ones a SPARQL update inserted that no
/// compaction has folded in. A duplicate member is still refused, with or without a
/// dimension to infer.
#[tokio::test(flavor = "multi_thread")]
async fn vector_put_infers_the_dimension_from_the_live_head() {
    let s = server_with_type(DbType::Persistent);
    let put_raw = |name: &str, body: &str| {
        json_req(
            "PUT",
            &format!("/api/v1/datasets/ds/indexes/vector/{name}"),
            body,
        )
    };
    // no vectors yet, and no model to ask
    let r = send(
        &s.app,
        put_raw("v", r#"{"predicate": "http://example.org/vec"}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(r.json()["code"], "vector-dimension", "{}", r.text());

    let r = send(
        &s.app,
        Request::post("/ds/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(
                "INSERT DATA { <http://example.org/a> <http://example.org/vec> \"[1, 0, 0]\"^^<urn:x-sparkles:vector> }",
            ))
            .unwrap(),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());

    // duplicate members are refused, whether or not the dimension is inferred
    for body in [
        r#"{"predicate": "http://example.org/vec", "dimension": 3, "dimension": 2}"#,
        r#"{"predicate": "http://example.org/vec", "predicate": "http://example.org/other"}"#,
    ] {
        let r = send(&s.app, put_raw("v", body)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.text());
        assert!(r.text().contains("duplicate field"), "{body}: {}", r.text());
    }

    let r = send(
        &s.app,
        put_raw(
            "v",
            r#"{"predicate": "http://example.org/vec", "dimension": null}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["index"]["dimension"], 3, "{}", r.text());
}
