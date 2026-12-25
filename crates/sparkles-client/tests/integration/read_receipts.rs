//! The read receipt options and the header they read, against a mock server.

use axum::Router;
use axum::http::{Uri, header};
use axum::response::{IntoResponse, Response};
use sparkles_client::{Client, Endpoint, Graph, QueryOptions, ReadOptions, ResponseMeta};

const RECEIPT: &str = r#"{"version":1,"dataset":"caf\u00e9","branch":"main","commit":7}"#;

async fn answer(uri: Uri) -> Response {
    let query = uri.query().unwrap_or_default();
    let (kind, body) = if uri.path().ends_with("/data") {
        ("application/n-triples", "")
    } else {
        (
            "application/sparql-results+json",
            r#"{"head":{},"boolean":true}"#,
        )
    };
    let mut response = ([(header::CONTENT_TYPE, kind)], body).into_response();
    if query.split('&').any(|p| p == "receipt=true") {
        let receipt = header::HeaderValue::from_static(RECEIPT);
        response
            .headers_mut()
            .insert("sparkles-read-receipt", receipt);
    }
    response
}

async fn base() -> String {
    let app = Router::new().fallback(answer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn assert_receipt(meta: &ResponseMeta) {
    let receipt = meta.read_receipt.as_ref().unwrap();
    assert_eq!(receipt["dataset"], "caf\u{e9}");
    assert_eq!(receipt["commit"], 7);
}

#[tokio::test]
async fn a_read_receipt_is_read_when_asked_for() {
    let base = base().await;
    let ds = Client::new(&base).unwrap().dataset("ds");
    let asked = QueryOptions::new().read_receipt(true);
    let plain = ds.query("ASK {}").await.unwrap();
    assert!(plain.meta().read_receipt.is_none());
    let query = ds.query_with("ASK {}", &asked).await.unwrap();
    assert_receipt(query.meta());
    let stored = ds
        .run_stored_with("people", &serde_json::Value::Null, &asked, None)
        .await
        .unwrap();
    assert_receipt(stored.meta());
    let graph = ds
        .get_graph_with(Graph::Default, &ReadOptions::new().read_receipt(true))
        .await
        .unwrap();
    assert_receipt(graph.meta());

    // a plain endpoint has no such parameter
    let plain = Endpoint::new(format!("{base}/ds/sparql")).unwrap();
    assert!(plain.query_with("ASK {}", &asked).await.is_err());
}
