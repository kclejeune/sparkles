//! CSV and TSV tables in `POST /{ds}/upload` (spec C05 §7).

use super::{multipart, req, select_rows, send, server, server_with};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use sparkles::store::StoreOptions;
use sparkles_runtime::state::DbType;

const PEOPLE: &str = "id,name\n7,Ann\n8,Bob\n";

fn plain(uri: &str, ct: &str, body: &str) -> Request<Body> {
    req("POST", uri, Some(ct), body)
}

#[tokio::test]
async fn csvw_warn_keeps_bad_cells_and_reports_them() {
    let s = server();
    let mapping = r#"{"@context":"http://www.w3.org/ns/csvw","tableSchema":{"columns":[{"name":"id","datatype":"integer","propertyUrl":"urn:id"}]}}"#;
    for (mode, expected) in [
        ("strict", StatusCode::BAD_REQUEST),
        ("oops", StatusCode::BAD_REQUEST),
        ("warn", StatusCode::OK),
    ] {
        let url = format!("/ds/upload?base=http://example.org/&csvwErrors={mode}");
        let r = send(
            &s.app,
            multipart(
                &url,
                &[
                    ("mapping", None, mapping),
                    ("file", Some("bad.csv"), "id\nabc\n"),
                ],
            ),
        )
        .await;
        assert_eq!(r.status, expected, "{}", r.text());
        if mode == "warn" {
            assert!(
                !r.json()["tables"][0]["warnings"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
    }
}

#[tokio::test]
async fn csvw_warnings_name_the_file_as_the_client_may_see_it() {
    let s = server();
    let mapping = r#"{"@context":"http://www.w3.org/ns/csvw","tableSchema":{"columns":[{"name":"id","datatype":"integer","propertyUrl":"urn:id"}]}}"#;
    // More bad cells than are listed, so that the note about the rest is there too.
    let table = format!("id\n{}", "abc\n".repeat(200));
    for (file, shown) in [
        ("bad.csv", "bad.csv"),
        ("C:\\data\\bad.csv", "bad.csv"),
        ("bad\u{202e}.csv", "bad?.csv"),
    ] {
        let parts = [("mapping", None, mapping), ("file", Some(file), &*table)];
        let url = "/ds/upload?base=http://example.org/&csvwErrors=warn";
        let r = send(&s.app, multipart(url, &parts)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let report = &r.json()["tables"][0];
        assert_eq!(report["file"], shown);
        let warnings = report["warnings"].as_array().unwrap();
        let has = |start: &str, end: &str| {
            let mut texts = warnings.iter().filter_map(|w| w.as_str());
            texts.any(|w| w.starts_with(start) && w.ends_with(end))
        };
        assert!(has(&format!("{shown}: row "), ""), "{report}");
        assert!(
            has(&format!("{shown}: column "), "are not listed"),
            "{report}"
        );
        for hidden in ["C:", "\u{202e}", "sparkles-upload-"] {
            assert!(!r.text().contains(hidden), "{file:?}: {report}");
        }
    }
}

#[tokio::test]
async fn csv_bodies_use_the_default_mapping() {
    let s = server();
    let r = send(
        &s.app,
        plain(
            "/ds/upload?base=http%3A%2F%2Fexample.org%2Fp%2F&key=id&graph=urn:people",
            "text/csv",
            PEOPLE,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["count"], 4);
    assert_eq!(j["tables"][0]["file"], "body.csv");
    assert_eq!(j["tables"][0]["rows"], 2);
    assert_eq!(
        select_rows(
            &s.app,
            "SELECT * { GRAPH <urn:people> { <http://example.org/p/7> <http://example.org/p/name> \"Ann\" } }"
        )
        .await,
        1
    );
    // TSV, and no base: the server has no file URL to name things with
    let r = send(
        &s.app,
        plain(
            "/ds/upload?base=http://e/",
            "text/tab-separated-values",
            "a\tb\n1\t\"2\n",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        select_rows(&s.app, "SELECT * { ?s <http://e/b> \"\\\"2\" }").await,
        1
    );
    let r = send(&s.app, plain("/ds/upload", "text/csv", PEOPLE)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(r.text().contains("needs a base IRI"), "{}", r.text());
}

#[tokio::test]
async fn multipart_uploads_take_mappings_and_templates() {
    let s = server();
    let mapping = r#"{"@context": "http://www.w3.org/ns/csvw",
        "tableSchema": {"aboutUrl": "http://example.org/person/{id}", "columns": [
            {"name": "id", "datatype": "integer", "propertyUrl": "http://example.org/id"},
            {"name": "name", "propertyUrl": "http://schema.org/name", "lang": "en"}]}}"#;
    let r = send(
        &s.app,
        multipart(
            "/ds/upload",
            &[
                ("mapping", None, mapping),
                ("file", Some("people.csv"), PEOPLE),
                ("file", Some("more.ttl"), "<http://example.org/person/7> <http://example.org/knows> <http://example.org/person/8> ."),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["count"], 5);
    assert_eq!(r.json()["tables"][0]["file"], "people.csv");
    assert_eq!(
        select_rows(
            &s.app,
            "SELECT * { <http://example.org/person/8> <http://schema.org/name> \"Bob\"@en ; <http://example.org/id> 8 }"
        )
        .await,
        1
    );
    let template = "CONSTRUCT { ?s <http://example.org/label> ?name } WHERE { BIND(IRI(CONCAT('http://example.org/t/', ?id)) AS ?s) }";
    let r = send(
        &s.app,
        multipart(
            "/ds/upload",
            &[
                ("template", None, template),
                ("file", Some("people.csv"), PEOPLE),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        select_rows(&s.app, "SELECT * { ?s <http://example.org/label> ?n }").await,
        2
    );
    // refused: a key with a mapping, a mapping without a table, a template with SERVICE
    let r = send(
        &s.app,
        multipart(
            "/ds/upload?key=id",
            &[
                ("mapping", None, mapping),
                ("file", Some("people.csv"), PEOPLE),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = send(
        &s.app,
        multipart(
            "/ds/upload",
            &[
                ("mapping", None, mapping),
                ("file", Some("a.ttl"), "<urn:a> <urn:b> <urn:c> ."),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = send(
        &s.app,
        multipart(
            "/ds/upload",
            &[
                (
                    "template",
                    None,
                    "CONSTRUCT { ?s ?p ?o } WHERE { SERVICE <http://e/q> { ?s ?p ?o } }",
                ),
                ("file", Some("people.csv"), PEOPLE),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn bad_tables_commit_nothing() {
    let s = server();
    let before = s.state.get("ds").unwrap().store.head_commit().seq;
    let mapping = r#"{"@context": "http://www.w3.org/ns/csvw",
        "tableSchema": {"aboutUrl": "http://e/{id}", "columns": [
            {"name": "id", "datatype": "integer", "propertyUrl": "http://e/id"},
            {"name": "name", "propertyUrl": "http://e/name"}]}}"#;
    let r = send(
        &s.app,
        multipart(
            "/ds/upload",
            &[
                ("mapping", None, mapping),
                ("file", Some("good.ttl"), "<urn:a> <urn:b> <urn:c> ."),
                ("file", Some("people.csv"), "id,name\n7,Ann\nx,Bob\n"),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(
        r.json()["error"]
            .as_str()
            .unwrap()
            .contains("people.csv: row 3, column 1 (id): \"x\" is not a valid integer"),
        "{}",
        r.text()
    );
    assert_eq!(s.state.get("ds").unwrap().store.head_commit().seq, before);
}

#[tokio::test]
async fn converted_tables_count_against_the_decompressed_limit() {
    let s = server_with(
        StoreOptions::default(),
        |st| st.limits.max_decompressed_bytes = Some(200),
        Some(("ds", DbType::Mem)),
    );
    let mut big = String::from("id,name\n");
    for i in 0..100 {
        big.push_str(&format!("{i},name {i}\n"));
    }
    let r = send(&s.app, plain("/ds/upload?base=http://e/", "text/csv", &big)).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.text());
    assert_eq!(s.state.get("ds").unwrap().store.snapshot().len(), 0);
}
