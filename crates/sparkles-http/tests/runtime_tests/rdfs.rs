use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use serde_json::Value as J;
use sparkles::store::StoreOptions;
use sparkles_runtime::state::{AppState, DbType};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

async fn call(app: &axum::Router, req: Request<Body>) -> (StatusCode, J) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&body)
            .unwrap_or_else(|_| J::String(String::from_utf8_lossy(&body).into_owned())),
    )
}

fn put(uri: &str, ct: &str, body: &str) -> Request<Body> {
    Request::put(uri)
        .header("content-type", ct)
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn get(uri: &str) -> Request<Body> {
    Request::get(uri).body(Body::empty()).unwrap()
}

const DATA: &str = "@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:tom a ex:Cat .
ex:ann ex:owns ex:rex .
";
const SCHEMA: &str = "@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:Cat rdfs:subClassOf ex:Animal .
ex:owns rdfs:range ex:Pet .
";
const ANIMALS: &str =
    "/d/sparql?query=SELECT%20%3Fx%20%7B%20%3Fx%20a%20%3Chttp%3A%2F%2Fex.org%2FAnimal%3E%20%7D";

fn rows(j: &J) -> usize {
    j["results"]["bindings"].as_array().unwrap().len()
}

#[tokio::test]
async fn rdfs_setting_answers_queries_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        )
    };
    let st = open();
    st.create("d", DbType::Persistent).unwrap();
    st.get("d")
        .unwrap()
        .store
        .load(&[sparkles::io::Source::from_bytes(
            DATA.as_bytes().to_vec(),
            sparkles::io::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let app = crate::router(st.clone());
    let (s, j) = call(&app, get("/api/v1/datasets/d/settings/rdfs")).await;
    assert_eq!((s, &j["enabled"]), (StatusCode::OK, &J::Bool(false)));
    let (_, j) = call(&app, get(ANIMALS)).await;
    assert_eq!(rows(&j), 0);

    // an uploaded schema
    let (s, j) = call(
        &app,
        put("/api/v1/datasets/d/settings/rdfs", "text/turtle", SCHEMA),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["source"], "upload");
    assert_eq!(j["schema"]["classesWithSuperclasses"], 1);
    assert_eq!(j["schema"]["propertiesWithRanges"], 1);
    let (_, j) = call(&app, get(ANIMALS)).await;
    assert_eq!(rows(&j), 1, "{j}");
    let (_, j) = call(&app, get("/$/datasets/d")).await;
    assert_eq!(j["rdfs"]["source"], "upload", "{j}");
    let root = st.get("d").unwrap().store.root().unwrap().to_path_buf();
    assert!(root.join(sparkles_runtime::rdfs::SETTING_FILE).exists());
    assert!(root.join(sparkles_runtime::rdfs::SCHEMA_FILE).exists());

    // kept across a restart
    drop(app);
    drop(st);
    let st = open();
    let app = crate::router(st.clone());
    let (_, j) = call(&app, get(ANIMALS)).await;
    assert_eq!(rows(&j), 1, "{j}");

    // a schema graph, read as it is now
    let (s, j) = call(
        &app,
        put(
            "/api/v1/datasets/d/settings/rdfs",
            "application/json",
            r#"{"graph": "http://ex.org/schema"}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["graph"], "http://ex.org/schema");
    let (_, j) = call(&app, get(ANIMALS)).await;
    assert_eq!(rows(&j), 0);
    let update = Request::post("/d/update")
            .header("content-type", "application/sparql-update")
            .body(Body::from(
                "INSERT DATA { GRAPH <http://ex.org/schema> { <http://ex.org/Cat> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/Animal> } }",
            ))
            .unwrap();
    let (s, _) = call(&app, update).await;
    assert!(s.is_success());
    let (_, j) = call(&app, get(ANIMALS)).await;
    assert_eq!(rows(&j), 1, "{j}");

    // errors, then removal
    let (s, _) = call(
        &app,
        put(
            "/api/v1/datasets/d/settings/rdfs",
            "application/json",
            r#"{"graph": 1}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = call(
        &app,
        put("/api/v1/datasets/d/settings/rdfs", "text/x-unknown", "x"),
    )
    .await;
    assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let req = Request::delete("/api/v1/datasets/d/settings/rdfs")
        .body(Body::empty())
        .unwrap();
    let (s, j) = call(&app, req).await;
    assert_eq!((s, &j["enabled"]), (StatusCode::OK, &J::Bool(false)));
    let (_, j) = call(&app, get(ANIMALS)).await;
    assert_eq!(rows(&j), 0);
    assert!(!root.join(sparkles_runtime::rdfs::SETTING_FILE).exists());
}
