//! Fixtures shared by unit and integration tests.

use super::*;

pub(super) const DATA: &str = r#"
@prefix ex: <http://example.org/> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

ex:Student rdfs:subClassOf ex:Person .
ex:worksFor rdfs:domain ex:Employee .
ex:alice a ex:Student ; foaf:name "Alice" ; foaf:age 30 .
ex:bob a ex:Person ; foaf:name "Bob" ; foaf:age 200 .
ex:carol ex:worksFor ex:acme .

GRAPH ex:g1 {
  ex:dave a ex:Person ; foaf:age "unknown" .
}
"#;

pub(super) struct Server {
    pub(super) _dir: tempfile::TempDir,
    pub(super) state: Arc<AppState>,
    pub(super) app: Router,
}

pub(super) fn server() -> Server {
    server_with_type(DbType::Mem)
}

pub(super) fn server_with_type(kind: DbType) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    };
    let state = Arc::new(AppState::new(dir.path(), opts, Duration::from_secs(30)).unwrap());
    let ds = state.attach("ds", kind, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let app = router(state.clone());
    Server {
        _dir: dir,
        state,
        app,
    }
}

pub(super) struct Resp {
    pub(super) status: StatusCode,
    pub(super) content_type: String,
    pub(super) body: Vec<u8>,
}

impl Resp {
    pub(super) fn json(&self) -> J {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    pub(super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub(super) async fn send(app: &Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        content_type,
        body,
    }
}

pub(super) async fn select_rows(app: &Router, query: &str) -> usize {
    let r = send(
        app,
        Request::post("/ds/sparql")
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .header(header::ACCEPT, "application/sparql-results+json")
            .body(Body::from(query.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["results"]["bindings"].as_array().unwrap().len()
}

pub(super) async fn send_h(app: &Router, req: Request<Body>) -> (Resp, axum::http::HeaderMap) {
    let res = app.clone().oneshot(req).await.unwrap();
    let headers = res.headers().clone();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    (
        Resp {
            status,
            content_type,
            body,
        },
        headers,
    )
}

pub(super) fn commit_header(h: &axum::http::HeaderMap) -> u64 {
    h.get("sparkles-commit")
        .expect("Sparkles-Commit header")
        .to_str()
        .unwrap()
        .parse()
        .unwrap()
}

pub(super) async fn sparql_update(
    app: &Router,
    text: &str,
    accept: Option<&str>,
) -> (Resp, axum::http::HeaderMap) {
    let mut req =
        Request::post("/ds/update").header(header::CONTENT_TYPE, "application/sparql-update");
    if let Some(a) = accept {
        req = req.header(header::ACCEPT, a);
    }
    send_h(app, req.body(Body::from(text.to_string())).unwrap()).await
}

pub(super) async fn get_uri(app: &Router, uri: &str) -> Resp {
    send(app, empty_req("GET", uri)).await
}

pub(super) async fn get_json(app: &Router, uri: &str) -> J {
    let r = get_uri(app, uri).await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text());
    r.json()
}
