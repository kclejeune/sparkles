//! `POST /$/algo/{ds}/export`: a projection as Arrow IPC streams.
use super::*;
use sparkles::sparql::algoexport::{ExportRequest, ExportTable, MEDIA_TYPE};

const BODY: &str = r#"{"projection":{"predicates":["http://ex/p"]}}"#;

/// What the library writes for `body` on the head of dataset `name`.
fn expected(s: &Server, name: &str, body: &str, tables: &[ExportTable]) -> Vec<u8> {
    let ds = s.state.get(name).unwrap();
    let req = ExportRequest::from_json(serde_json::from_str(body).unwrap()).unwrap();
    let export = ds
        .dataset
        .algorithms()
        .export(&req, &Default::default())
        .unwrap();
    let mut out = Vec::new();
    for &table in tables {
        export.write_ipc(table, &mut out).unwrap();
    }
    out
}

async fn export(s: &Server, query: &str, body: &str) -> (Resp, axum::http::HeaderMap) {
    let path = format!("/$/algo/g/export{query}");
    send_h(&s.app, json_req("POST", &path, body)).await
}

async fn insert(s: &Server, path: &str, triple: &str) {
    let r = send(
        &s.app,
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(format!("INSERT DATA {{ {triple} }}")))
            .unwrap(),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
}

#[tokio::test]
async fn both_tables_or_one_of_them() {
    let s = algo_server();
    for (query, tables) in [
        ("", &ExportTable::ALL[..]),
        ("?table=nodes", &[ExportTable::Nodes]),
        ("?table=edges", &[ExportTable::Edges]),
    ] {
        let (r, headers) = export(&s, query, BODY).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.content_type, MEDIA_TYPE);
        assert_eq!(r.body, expected(&s, "g", BODY, tables), "{query}");
        let head = s.state.get("g").unwrap().store.snapshot().commit;
        assert_eq!(commit_header(&headers), head);
    }
    // an empty object exports every predicate but rdf:type
    let (r, _) = export(&s, "", "{}").await;
    assert_eq!(r.body, expected(&s, "g", "{}", &ExportTable::ALL));
}

#[tokio::test]
async fn a_named_projection_and_invalid_requests() {
    let s = algo_server();
    let r = send(
        &s.app,
        json_req(
            "PUT",
            "/$/algo/g/projections/links",
            r#"{"predicates": ["http://ex/p"], "direction": "undirected"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let named = r#"{"projection": "links"}"#;
    let (r, _) = export(&s, "", named).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.body, expected(&s, "g", named, &ExportTable::ALL));
    for (query, body) in [
        ("", r#"{"projection": "missing"}"#),
        ("", r#"{"projection": {"direction": "sideways"}}"#),
        ("", r#"{"algorithm": "wcc"}"#),
        ("", "not json"),
        ("?table=triples", BODY),
        ("?memory-mb=none", BODY),
    ] {
        let (r, _) = export(&s, query, body).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{query} {body}");
        assert!(r.json()["error"].is_string());
    }
    let r = send(&s.app, json_req("POST", "/$/algo/none/export", BODY)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

#[tokio::test]
async fn a_branch_is_exported() {
    let s = algo_server();
    let main = expected(&s, "g", BODY, &ExportTable::ALL);
    let r = send(
        &s.app,
        json_req("POST", "/$/branches/g", r#"{"name": "dev"}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    insert(
        &s,
        "/g@dev/update",
        "<http://ex/e> <http://ex/p> <http://ex/f>",
    )
    .await;
    let (dev, _) = export(&s, "?branch=dev", BODY).await;
    assert_eq!(dev.status, StatusCode::OK, "{}", dev.text());
    assert_ne!(dev.body, main);
    let (r, _) = export(&s, "", BODY).await;
    assert_eq!(r.body, main);
}

#[tokio::test]
async fn a_past_commit_is_exported() {
    let s = algo_server();
    let seq = s.state.get("g").unwrap().store.snapshot().commit;
    let before = expected(&s, "g", BODY, &ExportTable::ALL);
    insert(&s, "/g/update", "<http://ex/e> <http://ex/p> <http://ex/f>").await;
    let (r, headers) = export(&s, &format!("?at={seq}"), BODY).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.body, before);
    assert_eq!(commit_header(&headers), seq);
    assert!(headers.contains_key("sparkles-at"));
    let (r, _) = export(&s, "?at=soon", BODY).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_larger_export_is_streamed_whole() {
    let s = algo_server();
    // past the 1 MiB that a response is buffered for, and past one batch of rows
    let data: String = (0..70_000)
        .map(|i| format!("<http://ex/hub> <http://ex/p> <http://ex/leaf/number/{i}> .\n"))
        .collect();
    s.state
        .get("g")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    let (r, _) = export(&s, "", BODY).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.len() > 2 << 20);
    assert!(r.body == expected(&s, "g", BODY, &ExportTable::ALL));
}
