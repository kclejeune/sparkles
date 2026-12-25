//! `LOAD <file:…>` under `--load-dir`, and the prefix cap, over HTTP.

use super::{Server, get_json, send, server, server_with, sparql_update};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use sparkles::sparql::FileLoads;
use sparkles::store::StoreOptions;
use sparkles_runtime::state::DbType;

/// A server with an empty in-memory dataset `ds` whose file loads are `files`.
fn with_file_loads(files: FileLoads) -> Server {
    server_with(
        StoreOptions::default(),
        |st| st.file_loads = files,
        Some(("ds", DbType::Mem)),
    )
}

#[tokio::test]
async fn file_loads_need_a_load_dir() {
    let files = tempfile::tempdir().unwrap();
    let f = files.path().join("a.nt");
    std::fs::write(&f, "<urn:a> <urn:p> <urn:b> .\n").unwrap();
    let load = format!("LOAD <file://{}>", f.display());

    // without --load-dir: refused, also for the local principal
    let s = server();
    let (r, _) = sparql_update(&s.app, &load, None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(
        r.json()["error"],
        "LOAD <file:…> is not enabled: no load directory is configured"
    );
    let (r, _) = sparql_update(&s.app, "LOAD <file:///etc/hostname>", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());

    // with it: files inside only
    let s = with_file_loads(FileLoads::under(files.path()).unwrap());
    let (r, _) = sparql_update(&s.app, &load, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(s.state.get("ds").unwrap().store.snapshot().len(), 1);
    for url in [
        "file:///etc/hostname".to_string(),
        format!("file://{}/../x.nt", files.path().display()),
    ] {
        let (r, _) = sparql_update(&s.app, &format!("LOAD SILENT <{url}>"), None).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{url}: {}", r.text());
        assert!(
            r.text().contains("not a file in the load directory"),
            "{}",
            r.text()
        );
    }
}

#[tokio::test]
async fn preview_representation_uses_file_load_policy_and_rolls_back() {
    let files = tempfile::tempdir().unwrap();
    let f = files.path().join("preview.nt");
    std::fs::write(&f, "<urn:preview> <urn:p> <urn:b> .\n").unwrap();
    let load = format!("LOAD <file://{}>", f.display());
    let request = || {
        Request::post("/ds/update?changes=1")
            .header(header::CONTENT_TYPE, crate::sparql::UPDATE_PREVIEW)
            .body(Body::from(
                serde_json::json!({ "previewUpdate": load }).to_string(),
            ))
            .unwrap()
    };

    let denied = server();
    let r = send(&denied.app, request()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(
        r.json()["error"],
        "LOAD <file:…> is not enabled: no load directory is configured"
    );

    let s = with_file_loads(FileLoads::under(files.path()).unwrap());
    let ds = s.state.get("ds").unwrap();
    let head = ds.store.head_commit().seq;
    let r = send(&s.app, request()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let report = r.json();
    assert_eq!(report["dryRun"], true);
    assert_eq!(report["wouldCommit"], true);
    assert_eq!(report["changes"]["quads"][0]["subject"], "<urn:preview>");
    assert_eq!(ds.store.head_commit().seq, head);
    assert_eq!(ds.store.snapshot().len(), 0);

    let owner = ds.store.owner_dataset_id();
    let apply = || {
        Request::post("/ds/update?receipt=true")
            .header(
                header::CONTENT_TYPE,
                "application/vnd.sparkles.update-apply+json",
            )
            .header(header::IF_MATCH, format!("W/\"{owner}:{head}:ttl\""))
            .body(Body::from(
                serde_json::json!({"applyUpdate": load, "datasetId": owner}).to_string(),
            ))
            .unwrap()
    };
    let r = send(&s.app, apply()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["commit"]["parent"], head);
    let r = send(&s.app, apply()).await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    assert_eq!(r.json()["code"], "precondition-failed");
    assert_eq!(ds.store.head_commit().seq, head + 1);
    assert_eq!(ds.store.snapshot().len(), 1);
}

#[tokio::test]
async fn prefixes_are_capped() {
    let s = server();
    let post = |i: usize| {
        Request::post("/ds/prefixes")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!(
                "prefix=p{i}&uri=http%3A%2F%2Fp{i}.example%2F"
            )))
            .unwrap()
    };
    let have = get_json(&s.app, "/ds/prefixes").await["prefixes"]
        .as_object()
        .unwrap()
        .len();
    let max = sparkles::store::DEFAULT_MAX_PREFIXES;
    for i in have..max {
        let r = send(&s.app, post(i)).await;
        assert_eq!(r.status, StatusCode::OK, "{i}: {}", r.text());
    }
    let r = send(&s.app, post(max)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("remove one first"), "{}", r.text());
    // replacing one is fine
    let r = send(&s.app, post(max - 1)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // a Turtle export with the full map
    let r = send(
        &s.app,
        Request::get("/ds/data?default")
            .header(header::ACCEPT, "text/turtle")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text().contains(&format!("@prefix p{}:", max - 1)));
}

#[tokio::test]
async fn jsonld_streaming_profile_survives_graph_store_and_plain_upload() {
    let media = "application/ld+json; profile=\"http://www.w3.org/ns/json-ld#streaming\"";
    let late = r#"{"@id":"urn:s","p":"value","@context":{"p":"urn:p"}}"#;
    let ordered = r#"{"@context":{"p":"urn:p"},"@id":"urn:s","p":"value"}"#;
    for route in ["/ds/data?default", "/ds/upload"] {
        let server = with_file_loads(FileLoads::default());
        let request = |content_type: &str, body: &str| {
            Request::post(route)
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(body.to_owned()))
                .unwrap()
        };
        let response = send(&server.app, request(media, late)).await;
        assert_eq!(
            response.status,
            StatusCode::BAD_REQUEST,
            "{route}: {}",
            response.text()
        );
        assert_eq!(server.state.get("ds").unwrap().store.snapshot().len(), 0);
        let response = send(&server.app, request(media, ordered)).await;
        assert!(response.status.is_success(), "{route}: {}", response.text());
        assert_eq!(server.state.get("ds").unwrap().store.snapshot().len(), 1);
        // General JSON-LD keeps its unordered-context behavior.
        let response = send(&server.app, request("application/ld+json", late)).await;
        assert!(response.status.is_success(), "{route}: {}", response.text());
    }
}

#[tokio::test]
async fn sparql_load_uses_bulk_plan_over_http_update() {
    const THRESHOLD: u64 = 10;
    const BYTES_PER_QUAD: usize = 80;

    let ntriples = |from: u64, n: u64| -> Vec<u8> {
        let mut out = Vec::new();
        for i in from..from + n {
            let head = format!("<http://ex.org/s{i}> <http://ex.org/p> \"");
            let pad = BYTES_PER_QUAD - head.len() - "\" .\n".len();
            out.extend_from_slice(head.as_bytes());
            out.extend(std::iter::repeat_n(b'x', pad));
            out.extend_from_slice(b"\" .\n");
        }
        out
    };

    let files = tempfile::tempdir().unwrap();
    let small = files.path().join("small.nt");
    let large = files.path().join("large.nt");
    let broken = files.path().join("broken.nt");
    std::fs::write(&small, ntriples(0, THRESHOLD)).unwrap();
    std::fs::write(&large, ntriples(100, THRESHOLD + 2)).unwrap();
    let mut bad = ntriples(200, THRESHOLD + 2);
    bad.extend_from_slice(b"<urn:broken \n");
    std::fs::write(&broken, bad).unwrap();

    let server_with_threshold = || -> Server {
        let store_opts = StoreOptions {
            bulk_threshold: THRESHOLD,
            ..StoreOptions::default()
        };
        server_with(
            store_opts,
            |st| st.file_loads = FileLoads::under(files.path()).unwrap(),
            Some(("ds", DbType::Mem)),
        )
    };

    // Single-op small LOAD stays transactional.
    let s = server_with_threshold();
    let (r, _) = sparql_update(&s.app, &format!("LOAD <file://{}>", small.display()), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inserted"], THRESHOLD);
    assert!(!s.state.get("ds").unwrap().store.snapshot().delta.is_empty());

    // Single-op large LOAD into default graph takes the bulk path, and repeating the same
    // ground LOAD preserves the commit head with committed=false and inserted=0.
    let s = server_with_threshold();
    let (r, _) = sparql_update(&s.app, &format!("LOAD <file://{}>", large.display()), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inserted"], THRESHOLD + 2);
    let head1 = s.state.get("ds").unwrap().store.snapshot().commit;
    let snap = s.state.get("ds").unwrap().store.snapshot();
    assert!(snap.delta.is_empty(), "bulk LOAD leaves an empty delta");
    assert_eq!(snap.len(), THRESHOLD + 2);
    let (r2, _) = sparql_update(&s.app, &format!("LOAD <file://{}>", large.display()), None).await;
    assert_eq!(r2.status, StatusCode::OK, "{}", r2.text());
    assert_eq!(r2.json()["inserted"], 0);
    assert_eq!(
        s.state.get("ds").unwrap().store.snapshot().commit,
        head1,
        "repeat large LOAD must preserve commit head"
    );

    // Single-op large LOAD INTO GRAPH takes the bulk path and places triples in the target graph.
    let s = server_with_threshold();
    let (r, _) = sparql_update(
        &s.app,
        &format!(
            "LOAD <file://{}> INTO GRAPH <http://ex.org/g>",
            large.display()
        ),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inserted"], THRESHOLD + 2);
    let snap = s.state.get("ds").unwrap().store.snapshot();
    assert!(snap.delta.is_empty());
    let ask = send(
        &s.app,
        Request::post("/ds/sparql")
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .header(header::ACCEPT, "application/sparql-results+json")
            .body(Body::from(
                "ASK { GRAPH <http://ex.org/g> { <http://ex.org/s100> ?p ?o } }",
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(ask.status, StatusCode::OK, "{}", ask.text());
    assert_eq!(ask.json()["boolean"], true);

    // Multi-operation update with a large LOAD stays transactional.
    let s = server_with_threshold();
    let multi = format!(
        "INSERT DATA {{ <http://ex.org/seed> <http://ex.org/p> 1 }} ; LOAD <file://{}>",
        large.display()
    );
    let (r, _) = sparql_update(&s.app, &multi, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inserted"], THRESHOLD + 3);
    assert!(!s.state.get("ds").unwrap().store.snapshot().delta.is_empty());

    // LOAD SILENT of a large broken file suppresses the parse error and leaves nothing behind.
    let s = server_with_threshold();
    let (r, _) = sparql_update(
        &s.app,
        &format!("LOAD SILENT <file://{}>", broken.display()),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["inserted"], 0);
    assert_eq!(s.state.get("ds").unwrap().store.snapshot().len(), 0);
}

#[tokio::test]
async fn multipart_graph_field_cannot_redirect_the_target_after_a_file() {
    let s = server_with(StoreOptions::default(), |_| {}, Some(("ds", DbType::Mem)));
    let parts = [
        ("file", Some("a.nt"), "_:same <urn:p> <urn:o> ."),
        ("graph", None, "urn:other"),
        ("file", Some("b.nt"), "_:same <urn:p> <urn:o> ."),
    ];
    let result = send(&s.app, super::multipart("/ds/upload?graph=urn:g", &parts)).await;
    assert_eq!(result.status, StatusCode::BAD_REQUEST, "{}", result.text());
    assert!(result.text().contains("conflicting upload graphs"));
    assert_eq!(s.state.get("ds").unwrap().store.snapshot().len(), 0);
}

#[tokio::test]
async fn duplicate_multipart_bases_fail_before_loading() {
    let s = server_with(StoreOptions::default(), |_| {}, Some(("ds", DbType::Mem)));
    let parts = [
        ("file", Some("a/data.ttl"), "<> <urn:p> <#obj> ."),
        ("file", Some("b/data.ttl"), "<> <urn:p> <#obj> ."),
    ];
    let result = send(&s.app, super::multipart("/ds/upload", &parts)).await;
    assert_eq!(result.status, StatusCode::BAD_REQUEST, "{}", result.text());
    assert!(result.text().contains("duplicate multipart document base"));
    assert_eq!(s.state.get("ds").unwrap().store.snapshot().len(), 0);
}

#[tokio::test]
async fn multipart_document_identity_ignores_fragments_but_keeps_queries() {
    let s = server_with(StoreOptions::default(), |_| {}, Some(("ds", DbType::Mem)));
    for (separator, expected) in [("#", StatusCode::BAD_REQUEST), ("?", StatusCode::OK)] {
        let mut body = String::new();
        for id in ["a", "b"] {
            body.push_str(&format!(
                "--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{id}.ttl\"\r\n\
                 Content-Location: file:///data.ttl{separator}{id}\r\n\r\n<> <urn:p> <#obj> .\r\n"
            ));
        }
        body.push_str("--boundary--\r\n");
        let request = Request::post("/ds/upload")
            .header(
                header::CONTENT_TYPE,
                "multipart/form-data; boundary=boundary",
            )
            .body(Body::from(body))
            .unwrap();
        let result = send(&s.app, request).await;
        assert_eq!(result.status, expected, "{}", result.text());
        if expected == StatusCode::BAD_REQUEST {
            assert!(result.text().contains("duplicate multipart document base"));
            assert_eq!(s.state.get("ds").unwrap().store.snapshot().len(), 0);
        } else {
            assert_eq!(result.json()["count"], 2);
        }
    }
}

#[tokio::test]
async fn multipart_bases_fall_back_to_the_original_filenames() {
    let s = server();
    let parts = [
        ("file", Some("first.ttl"), "<> <urn:p> <#obj> ."),
        ("file", Some("second.ttl"), "<> <urn:p> <#obj> ."),
    ];
    for count in [2, 0] {
        let result = send(&s.app, super::multipart("/ds/upload", &parts)).await;
        assert!(result.status.is_success(), "{}", result.text());
        assert_eq!(result.json()["count"], count);
    }
}

#[tokio::test]
async fn post_and_upload_distinguish_input_from_net_insertions() {
    for route in ["/ds/data?default", "/ds/upload"] {
        for bulk_threshold in [1, u64::MAX] {
            let s = server_with(
                StoreOptions {
                    bulk_threshold,
                    ..Default::default()
                },
                |_| {},
                Some(("ds", DbType::Mem)),
            );
            for added in [1, 0] {
                let req = Request::post(route)
                    .header(header::CONTENT_TYPE, "application/n-triples")
                    .body(Body::from("<urn:s> <urn:p> <urn:o> .\n".repeat(10)))
                    .unwrap();
                let r = send(&s.app, req).await;
                assert!(r.status.is_success(), "{route}: {}", r.text());
                let body = r.json();
                assert_eq!(body["inputCount"], 10, "{route}: {body}");
                for field in ["count", "tripleCount", "quadCount"] {
                    assert_eq!(body[field], added, "{route}: {body}");
                }
            }
        }
    }
}

/// The server's directories say nothing to a client, and a name cannot reorder the text
/// that shows it.
#[tokio::test]
async fn upload_errors_name_the_file_as_the_client_may_see_it() {
    let s = server_with(StoreOptions::default(), |_| {}, Some(("ds", DbType::Mem)));
    let spool = std::env::temp_dir().display().to_string();
    let format = "cannot determine RDF format of";
    for (file, body, start) in [
        ("notes.xyz", "x", format!("{format} notes.xyz")),
        ("/home/ann/notes", "x", format!("{format} notes")),
        ("C:\\data\\notes.xyz", "x", format!("{format} notes.xyz")),
        ("a\u{202e}b.xyz", "x", format!("{format} a?b.xyz")),
        (
            "C:\\data\\bad\u{202e}.nt",
            "<urn:s> .\n",
            "bad?.nt: ".into(),
        ),
        ("bad\u{202e}.csv", "a,b\n1\n", "bad?.csv: row 2 ".into()),
    ] {
        let parts = [
            ("file", Some("good.nt"), "<urn:s> <urn:p> <urn:o> .\n"),
            ("file", Some(file), body),
        ];
        let uri = "/ds/upload?base=http://example.org/";
        let r = send(&s.app, super::multipart(uri, &parts)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{file:?}: {}", r.text());
        let json = r.json();
        let error = json["error"].as_str().unwrap();
        assert!(error.contains(&start), "{file:?}: {error:?}");
        let text = r.text();
        for leaked in ["sparkles-upload-", spool.as_str(), "C:", "home", "\u{202e}"] {
            assert!(!text.contains(leaked), "{file:?}: {text}");
        }
        assert_eq!(s.state.get("ds").unwrap().store.snapshot().len(), 0);
    }
}

/// Only what a client sees of a name changes. The document's base still holds all of it.
#[tokio::test]
async fn an_upload_with_a_windows_path_keeps_its_base() {
    let s = server();
    let parts = [("file", Some("C:\\data\\a.ttl"), "<> <urn:p> <urn:o> .")];
    let r = send(&s.app, super::multipart("/ds/upload", &parts)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let mut base = url::Url::parse("file:///").unwrap();
    base.path_segments_mut().unwrap().push("C:\\data\\a.ttl");
    let ask = format!("SELECT * {{ <{base}> <urn:p> <urn:o> }}");
    assert_eq!(super::select_rows(&s.app, &ask).await, 1);
}
