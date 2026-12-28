//! `POST /api/v1/datasets/{ds}/algorithms/export`: a projection as Arrow IPC streams.
use super::*;
use sparkles::sparql::algoexport::{ExportRequest, ExportTable, MEDIA_TYPE};

const BODY: &str = r#"{"projection":{"predicates":["http://ex/p"]}}"#;

/// Take the UUIDs of the export out of the schemas in `body`, so that two exports can be
/// compared. Returns the UUIDs.
fn take_ids(body: &mut [u8]) -> Vec<String> {
    // the key with its final zero, and the length of the value
    const KEY: &[u8] = b"sparkles.export\0\x24\0\0\0";
    let starts: Vec<usize> = body
        .windows(KEY.len())
        .enumerate()
        .filter(|(_, window)| *window == KEY)
        .map(|(at, _)| at + KEY.len())
        .collect();
    let take = |at: usize| {
        let value = &mut body[at..at + 36];
        let id = String::from_utf8(value.to_vec()).unwrap();
        value.fill(b'-');
        id
    };
    starts.into_iter().map(take).collect()
}

/// What the library writes for `body` on the head of dataset `name`, without its UUID.
fn expected(s: &Server, name: &str, body: &str) -> Vec<u8> {
    let ds = s.state.get(name).unwrap();
    let req = ExportRequest::from_json(serde_json::from_str(body).unwrap()).unwrap();
    let export = ds
        .dataset
        .algorithms()
        .export(&req, &Default::default())
        .unwrap();
    let mut out = Vec::new();
    for table in ExportTable::ALL {
        export.write_ipc(table, &mut out).unwrap();
    }
    let id = &export.info().export;
    assert_eq!(take_ids(&mut out), [id.clone(), id.clone()]);
    out
}

async fn export(s: &Server, query: &str, body: &str) -> (Resp, axum::http::HeaderMap) {
    let path = format!("/api/v1/datasets/g/algorithms/export{query}");
    let (mut r, headers) = send_h(&s.app, json_req("POST", &path, body)).await;
    if r.status == StatusCode::OK {
        let ids = take_ids(&mut r.body);
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], ids[1], "both tables are of one export");
    }
    (r, headers)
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
async fn both_tables_are_sent_together() {
    let s = algo_server();
    // an empty object exports every predicate but rdf:type
    for body in [BODY, "{}"] {
        let (r, headers) = export(&s, "", body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.content_type, MEDIA_TYPE);
        assert_eq!(r.body, expected(&s, "g", body));
        let head = s.state.get("g").unwrap().store.snapshot().commit;
        assert_eq!(commit_header(&headers), head);
    }
}

#[tokio::test]
async fn a_named_projection_and_invalid_requests() {
    let s = algo_server();
    let r = send(
        &s.app,
        json_req(
            "PUT",
            "/api/v1/datasets/g/algorithms/projections/links",
            r#"{"predicates": ["http://ex/p"], "direction": "undirected"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let named = r#"{"projection": "links"}"#;
    let (r, _) = export(&s, "", named).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.body, expected(&s, "g", named));
    for (query, body) in [
        ("", r#"{"projection": "missing"}"#),
        ("", r#"{"projection": {"direction": "sideways"}}"#),
        ("", r#"{"algorithm": "wcc"}"#),
        ("", "not json"),
        ("?memory-mb=none", BODY),
    ] {
        let (r, _) = export(&s, query, body).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{query} {body}");
        assert!(r.json()["error"].is_string());
    }
    let r = send(
        &s.app,
        json_req("POST", "/api/v1/datasets/none/algorithms/export", BODY),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

#[tokio::test]
async fn a_branch_is_exported() {
    let s = algo_server();
    let main = expected(&s, "g", BODY);
    let r = send(
        &s.app,
        json_req("POST", "/api/v1/datasets/g/branches", r#"{"name": "dev"}"#),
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
    let before = expected(&s, "g", BODY);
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
    assert!(r.body == expected(&s, "g", BODY));
}

#[tokio::test]
async fn an_export_past_its_size_limit_is_refused() {
    let s = algo_server();
    let data: String = (0..20_000)
        .map(|i| format!("<http://ex/hub> <http://ex/p> <http://ex/{i:0100}> .\n"))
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
    let (r, _) = export(&s, "?max-result-mb=1", BODY).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.json()["budget"], "result-bytes");
    assert_eq!(r.json()["limit"], 1 << 20);
    let (r, _) = export(&s, "?max-result-mb=8", BODY).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.len() > 2 << 20);
}

/// The replay of a past state is charged to the request like its projection.
#[tokio::test]
async fn a_past_state_counts_against_the_memory_of_the_export() {
    let s = algo_server();
    // triples of the past state that the projection does not read
    let noise: String = (0..60_000)
        .map(|i| format!("<http://ex/s{i}> <http://ex/noise> \"{i:0100}\" . "))
        .collect();
    insert(&s, "/g/update", &noise).await;
    let past = s.state.get("g").unwrap().store.snapshot().commit;
    insert(&s, "/g/update", "<http://ex/e> <http://ex/p> <http://ex/f>").await;
    let (r, _) = export(&s, &format!("?at={past}&memory-mb=4"), BODY).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.json()["budget"], "memory");
    // the projection alone fits, and the past state fits in more memory
    let (r, _) = export(&s, "?memory-mb=4", BODY).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let (r, headers) = export(&s, &format!("?at={past}&memory-mb=256"), BODY).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(commit_header(&headers), past);
}

/// A commit that a branch shares with its upstream is read there within the same limits.
#[tokio::test]
async fn an_inherited_commit_is_exported_from_a_branch() {
    let s = algo_server();
    let shared = s.state.get("g").unwrap().store.snapshot().commit;
    let before = expected(&s, "g", BODY);
    insert(&s, "/g/update", "<http://ex/e> <http://ex/p> <http://ex/f>").await;
    let r = send(
        &s.app,
        json_req("POST", "/api/v1/datasets/g/branches", r#"{"name": "dev"}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let query = format!("?branch=dev&at={shared}&memory-mb=64&timeout=60");
    let (r, headers) = export(&s, &query, BODY).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.body, before);
    assert_eq!(commit_header(&headers), shared);
}

/// `Sparkles-Inferences` follows what the export could read, as that of a query does.
#[cfg(feature = "reasoning")]
#[tokio::test]
async fn an_export_reports_stale_inferences() {
    let s = algo_server();
    let property = "<http://www.w3.org/2000/01/rdf-schema#subPropertyOf>";
    insert(
        &s,
        "/g/update",
        &format!("<http://ex/p> {property} <http://ex/q>"),
    )
    .await;
    let ds = s.state.get("g").unwrap();
    let request = sparkles::reasoning::ReasonRequest::default();
    ds.dataset.reasoning().run(&request).unwrap();
    let inferred = r#"{"graph":"urn:x-sparkles:inferred"}"#;
    let check = async |query: &str, body: &str, header: Option<&str>| {
        let (r, h) = export(&s, query, body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let sent = h.get("sparkles-inferences").map(|v| v.to_str().unwrap());
        assert_eq!(sent, header, "{query} {body}");
    };
    check("", BODY, None).await;
    let fresh = ds.store.snapshot().commit;

    insert(&s, "/g/update", "<http://ex/e> <http://ex/p> <http://ex/f>").await;
    let stale = Some("stale; commits-since=1");
    check("", BODY, stale).await;
    check("?reasoning=false", BODY, None).await;
    // the export names the graph itself
    check("?reasoning=false", inferred, stale).await;
    check(&format!("?at={fresh}"), BODY, None).await;

    // the record outlives the graph's quads
    ds.dataset
        .update("CLEAR GRAPH <urn:x-sparkles:inferred>")
        .unwrap();
    assert!(ds.dataset.reasoning().record().is_some());
    check("", BODY, None).await;
}
