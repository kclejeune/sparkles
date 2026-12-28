//! `POST /api/v1/tools/format` through the router: both body forms, the error shapes, the body
//! limit, `--format-endpoint`, CORS.

use super::*;
use serde_json::json;
use sparkles_runtime::state::FormatEndpoint;

fn fmt_server(conf: impl FnOnce(&mut AppState)) -> (tempfile::TempDir, Router) {
    let s = server_with(StoreOptions::default(), conf, None);
    (s._dir, s.app)
}

async fn post_as(app: &Router, uri: &str, content_type: &str, body: &str) -> Resp {
    send_req(app, "POST", uri, Some(content_type), body).await
}

async fn post_json(app: &Router, uri: &str, body: J) -> Resp {
    post_json_body(app, uri, body.to_string()).await
}

#[tokio::test]
async fn formats_json_bodies() {
    let (_d, app) = fmt_server(|_| {});
    // the cursor counts UTF-16 code units: after the emoji (two units) is 11
    let text = "SELECT (\"😀\" AS ?x)\nWHERE {}\n";
    let r = post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": text, "language": "sparql", "cursorOffset": 11 }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.content_type, "application/json");
    assert_eq!(
        r.json(),
        json!({
            "text": text,
            "changed": false,
            "language": "sparql",
            "cursorOffset": 11,
            "warnings": [],
        })
    );
    // no language: sniffed; an undeclared prefix is a warning with its position
    let r = post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "ASK { ?s ex:p ?o }" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["language"], "sparql");
    assert_eq!(j["cursorOffset"], J::Null);
    assert_eq!(j["warnings"][0]["code"], "undeclared-prefix");
    assert_eq!(j["warnings"][0]["line"], 1);
    assert_eq!(j["warnings"][0]["column"], 10);
    // options from the body and the query string
    let r = post_json(
        &app,
        "/api/v1/tools/format?operatorPosition=trailing&prefixGroup=rdf,rdfs&prefixGroup=%22%22,ex",
        json!({ "text": "ASK {}", "options": { "lineWidth": 80, "typeShorthand": false } }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

#[tokio::test]
async fn syntax_errors_have_the_query_error_shape() {
    let (_d, app) = fmt_server(|_| {});
    let r = post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "select * {", "language": "sparql" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let j = r.json();
    assert_eq!(j["code"], "syntax");
    assert_eq!(j["language"], "sparql");
    assert_eq!(j["line"], 1);
    assert_eq!(j["column"], 11);
    assert!(
        j["error"]
            .as_str()
            .unwrap()
            .starts_with("SPARQL syntax error at line 1, column 11: expected"),
        "{j}"
    );
    assert!(j["detail"].is_string(), "{j}");
    assert!(j["requestId"].is_string(), "{j}");
}

#[tokio::test]
async fn bad_requests() {
    let (_d, app) = fmt_server(|_| {});
    let bad = |r: Resp| {
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
        let j = r.json();
        assert_eq!(j["code"], "bad-request", "{j}");
        assert!(j["requestId"].is_string(), "{j}");
        j
    };
    let j = bad(post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "ASK {}", "options": { "lineWidth": 1000 } }),
    )
    .await);
    assert_eq!(j["option"], "lineWidth");
    assert_eq!(
        j["error"],
        "lineWidth: expected an integer from 40 to 400, got 1000"
    );
    let j = bad(post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "ASK {}", "options": { "line-width": 80 } }),
    )
    .await);
    assert_eq!(j["option"], "line-width");
    let j = bad(post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "ASK {}", "options": { "quoteStyle": "single" } }),
    )
    .await);
    assert_eq!(j["option"], "quoteStyle");
    let j = bad(post_json(
        &app,
        "/api/v1/tools/format?indentWidth=x",
        json!({ "text": "ASK {}" }),
    )
    .await);
    assert_eq!(j["option"], "indentWidth");
    let j = bad(post_json(
        &app,
        "/api/v1/tools/format?prefixGroup=rdf,rdf",
        json!({ "text": "ASK {}" }),
    )
    .await);
    assert_eq!(j["option"], "prefixGroups");
    bad(post_json(
        &app,
        "/api/v1/tools/format?sort=yes",
        json!({ "text": "ASK {}" }),
    )
    .await);
    bad(post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "ASK {}", "cursorOffset": 7 }),
    )
    .await);
    bad(post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "ASK {}", "language": "cobol" }),
    )
    .await);
    bad(post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "language": "sparql" }),
    )
    .await);
    bad(post_as(&app, "/api/v1/tools/format", "application/json", "{").await);
    // the query string's options are checked even where the body's override them
    let r = post_json(
        &app,
        "/api/v1/tools/format?lineWidth=10",
        json!({ "text": "ASK {}", "options": { "lineWidth": 80 } }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn unsupported_languages() {
    let (_d, app) = fmt_server(|_| {});
    let r = post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "x", "language": "rdfxml" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(r.json()["error"], sparkles_fmt::RDF_XML_MESSAGE);
    let r = post_as(
        &app,
        "/api/v1/tools/format",
        "application/rdf+xml",
        "<rdf:RDF/>",
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(r.json()["error"], sparkles_fmt::RDF_XML_MESSAGE);
    let r = post_as(&app, "/api/v1/tools/format", "image/png", "x").await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn raw_bodies() {
    let (_d, app) = fmt_server(|_| {});
    let req = Request::post("/api/v1/tools/format")
        .header(header::CONTENT_TYPE, "application/sparql-update")
        .body(Body::from("CLEAR ALL\n"))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()[header::CONTENT_TYPE],
        "application/sparql-update"
    );
    assert_eq!(res.headers()["sparkles-format-changed"], "false");
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"CLEAR ALL\n");
    // text/plain needs the language
    let r = post_as(&app, "/api/v1/tools/format", "text/plain", "ASK {}").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = post_as(
        &app,
        "/api/v1/tools/format?language=sparql",
        "text/plain",
        "ASK {}",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.text(), "ASK {}\n");
    // errors stay JSON
    let r = post_as(
        &app,
        "/api/v1/tools/format",
        "application/sparql-query",
        "ASK {",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "syntax");
}

#[tokio::test]
async fn formats_shaclc_in_both_body_forms() {
    let (_d, app) = fmt_server(|_| {});
    let text = "prefix ex: <http://example.org/>\nshape   ex:S -> ex:C {ex:p IRI [1..1].}\n";
    let want = "PREFIX ex: <http://example.org/>\n\nshape ex:S -> ex:C {\n  ex:p IRI [1..1] .\n}\n";
    let r = post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": text, "language": "shaclc" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["language"], "shaclc");
    assert_eq!(j["changed"], true);
    assert_eq!(j["text"], want);
    // the media type names the language of a raw body, and the output is a fixpoint
    let r = post_as(&app, "/api/v1/tools/format", "text/shaclc", text).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.content_type, "text/shaclc");
    assert_eq!(r.text(), want);
    let r = post_as(&app, "/api/v1/tools/format", "text/shaclc", want).await;
    assert_eq!(r.text(), want);
    // a syntax error keeps the JSON error shape and its position
    let r = post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "shape ex:S {", "language": "shaclc" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "syntax");
}

#[tokio::test]
async fn body_limit_and_endpoint_switch() {
    let (_d, app) = fmt_server(|st| st.format.max_bytes = Some(64));
    let text = format!("ASK {{}} # {}", "x".repeat(100));
    let r = post_json(&app, "/api/v1/tools/format", json!({ "text": text })).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        r.json()["error"]
            .as_str()
            .unwrap()
            .contains("--format-max-mb")
    );
    let r = post_json(&app, "/api/v1/tools/format", json!({ "text": "ASK {}" })).await;
    assert_eq!(r.status, StatusCode::OK);

    let (_d, app) = fmt_server(|st| st.format.endpoint = FormatEndpoint::Off);
    let r = post_json(&app, "/api/v1/tools/format", json!({ "text": "ASK {}" })).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // without auth there is no anonymous caller: `authenticated` admits everyone
    let (_d, app) = fmt_server(|st| st.format.endpoint = FormatEndpoint::Authenticated);
    let r = post_json(&app, "/api/v1/tools/format", json!({ "text": "ASK {}" })).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn the_cursor_counts_utf16_units_both_ways() {
    let (_d, app) = fmt_server(|_| {});
    // astral characters (two UTF-16 units each) before the cursor, in a document that
    // changes (formatting drops the byte order mark, one unit)
    let text = "\u{feff}SELECT ('😀𝔸' AS ?x) {}";
    let before = "\u{feff}SELECT ('😀𝔸";
    let units = before.encode_utf16().count();
    let r = post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": text, "cursorOffset": units }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["changed"], true);
    // still right after the same characters in the output
    let out = j["text"].as_str().unwrap();
    let end = out.find("𝔸").unwrap() + "𝔸".len();
    assert_eq!(j["cursorOffset"], out[..end].encode_utf16().count(), "{j}");
    // past the end, by one unit
    let r = post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": text, "cursorOffset": text.encode_utf16().count() + 1 }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn default_body_limit_and_deadline() {
    // the default limit is 16 MiB
    let (_d, app) = fmt_server(|_| {});
    let big = format!("ASK {{}} # {}", "x".repeat(17 << 20));
    let r = post_as(
        &app,
        "/api/v1/tools/format",
        "application/sparql-query",
        &big,
    )
    .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        r.json()["error"],
        "request body exceeds 16.0 MiB (--format-max-mb)"
    );
    // a deadline that has passed
    let (_d, app) = fmt_server(|st| st.format.timeout = Duration::ZERO);
    let r = post_json(&app, "/api/v1/tools/format", json!({ "text": "ASK {}" })).await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.text());
    assert!(r.json()["requestId"].is_string());
}

#[tokio::test]
async fn long_syntax_errors_are_cut() {
    let (_d, app) = fmt_server(|_| {});
    let r = post_json(
        &app,
        "/api/v1/tools/format",
        json!({ "text": "SELECT * {\n  FILTER(?o > )\n}", "language": "sparql" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let j = r.json();
    let error = j["error"].as_str().unwrap();
    assert!(error.starts_with("SPARQL syntax error at line "), "{j}");
    assert!(error.ends_with(", …") && !error.contains('\n'), "{j}");
    let detail = j["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("expected one of ") && !error.contains(detail),
        "{j}"
    );
}

#[tokio::test]
async fn cors_exposes_the_changed_header() {
    let (_d, app) = fmt_server(|st| st.cors_origins = vec!["https://app.example".into()]);
    let req = Request::post("/api/v1/tools/format")
        .header(header::CONTENT_TYPE, "application/sparql-query")
        .header(header::ORIGIN, "https://app.example")
        .body(Body::from("ASK {}"))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let exposed = res.headers()[header::ACCESS_CONTROL_EXPOSE_HEADERS]
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(exposed.contains("sparkles-format-changed"), "{exposed}");
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn authenticated_mode_refuses_anonymous_callers() {
    use super::auth::{Fixture, b, call_from, config_text, default_peer};
    for (mode, anonymous) in [
        (FormatEndpoint::On, StatusCode::OK),
        (FormatEndpoint::Authenticated, StatusCode::UNAUTHORIZED),
        (FormatEndpoint::Off, StatusCode::NOT_FOUND),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("auth.toml");
        std::fs::write(&config, config_text(&Fixture::default())).unwrap();
        let mut st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        st.auth = Some(Arc::new(
            sparkles_runtime::auth::Auth::open(&config, dir.path())
                .unwrap()
                .0,
        ));
        st.format.endpoint = mode;
        let st = Arc::new(st);
        st.set_phase(sparkles_runtime::obs::Phase::Ready);
        let app = router(st);
        let ct = ("content-type", "application/json");
        let body = r#"{"text": "ASK {}"}"#;
        let r = call_from(
            &app,
            default_peer(),
            "POST",
            "/api/v1/tools/format",
            &[ct],
            body,
        )
        .await;
        assert_eq!(r.status, anonymous, "{mode:?}: {}", r.text());
        let alice = b("alice");
        let signed_in = [ct, ("authorization", alice.as_str())];
        let r = call_from(
            &app,
            default_peer(),
            "POST",
            "/api/v1/tools/format",
            &signed_in,
            body,
        )
        .await;
        let expected = match mode {
            FormatEndpoint::Off => StatusCode::NOT_FOUND,
            _ => StatusCode::OK,
        };
        assert_eq!(r.status, expected, "{mode:?}: {}", r.text());
    }
}

/// `POST /api/v1/tools/lint`: findings with UTF-16 ranges and safe fixes, `fix`, rule levels, the
/// error shapes and `--format-endpoint`.
#[tokio::test]
async fn lints_json_bodies() {
    let (_d, app) = fmt_server(|_| {});
    let text = "PREFIX ex: <http://x/>\nSELECT ?s { ?s ?p \"\u{1F600}\"@en-us }";
    let r = post_json(
        &app,
        "/api/v1/tools/lint",
        json!({ "text": text, "rules": { "single-use-variable": "off" } }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["language"], "sparql");
    let d = j["diagnostics"].as_array().unwrap();
    assert_eq!(d.len(), 2, "{j}");
    assert_eq!(d[0]["rule"], "unused-prefix");
    assert_eq!(
        (d[0]["line"].as_u64(), d[0]["column"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(
        (d[0]["from"].as_u64(), d[0]["to"].as_u64()),
        (Some(0), Some(22))
    );
    let tag = text[..text.find("@en-us").unwrap()].encode_utf16().count() as u64;
    assert_eq!(d[1]["from"].as_u64(), Some(tag));
    assert_eq!(d[1]["fix"]["title"], "Write @en-US");
    let r = post_json(
        &app,
        "/api/v1/tools/lint",
        json!({ "text": text, "fix": true }),
    )
    .await;
    let j = r.json();
    assert_eq!(j["applied"], 2, "{j}");
    assert_eq!(j["text"], "SELECT ?s { ?s ?p \"\u{1F600}\"@en-US }");
    // a syntax error is a finding, not an error
    let r = post_json(
        &app,
        "/api/v1/tools/lint",
        json!({ "text": "SELECT * {", "language": "sparql" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["diagnostics"][0]["rule"], "syntax");
    // errors
    let r = post_json(
        &app,
        "/api/v1/tools/lint",
        json!({ "text": "<a> <b> <c> .", "language": "rdfxml" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(r.json()["code"], "unsupported-language");
    // and so is RDF/XML that the language is detected from
    let r = post_json(
        &app,
        "/api/v1/tools/lint",
        json!({ "text": "<?xml version=\"1.0\"?><rdf:RDF/>" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(r.json()["code"], "unsupported-language");
    // a name the server does not know is a bad request
    let r = post_json(
        &app,
        "/api/v1/tools/lint",
        json!({ "text": "<a> <b> <c> .", "language": "cobol" }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["code"], "bad-request");
    assert!(
        r.json()["error"]
            .as_str()
            .unwrap()
            .contains("unknown language")
    );
    let r = post_json(
        &app,
        "/api/v1/tools/lint",
        json!({ "text": "ASK {}", "rules": { "nope": "off" } }),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = post_as(
        &app,
        "/api/v1/tools/lint",
        "application/sparql-query",
        "ASK {}",
    )
    .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let (_d, app) = fmt_server(|st| st.format.endpoint = FormatEndpoint::Off);
    let r = post_json(&app, "/api/v1/tools/lint", json!({ "text": "ASK {}" })).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn format_and_lint_memory_is_independent_of_body_limit() {
    let (_d, app) = fmt_server(|st| {
        st.format.max_bytes = None;
        st.format.memory_bytes = Some(16);
    });
    for uri in ["/api/v1/tools/format", "/api/v1/tools/lint"] {
        let r = post_json(&app, uri, json!({"text":"ASK {}","language":"sparql"})).await;
        assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
        assert_eq!(r.json()["budget"], "memory");
    }
}

#[tokio::test]
async fn format_and_lint_wire_contract() {
    let (_d, app) = fmt_server(|_| {});
    let cases: Vec<J> = serde_json::from_str(include_str!(
        "../../../../testsuite/consolidation/format-lint.json"
    ))
    .unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let uri = format!("/api/v1/tools/{}", case["route"].as_str().unwrap());
        let req = &case["request"];
        let r = post_json(&app, &uri, req.clone()).await;
        assert_eq!(case["status"], r.status.as_u16(), "{uri} {req}");
        let mut body = r.json();
        if !r.status.is_success() {
            assert!(body["requestId"].is_string(), "{body}");
            body.as_object_mut().unwrap().remove("requestId");
        }
        assert_eq!(
            &body,
            case.get("httpBody").unwrap_or(&case["body"]),
            "{uri} {req}"
        );
    }
}

#[tokio::test]
async fn json_overrides_query_defaults_and_preserves_error_order() {
    let (_d, app) = fmt_server(|_| {});
    let uri = "/api/v1/tools/format?language=turtle&indentWidth=2";
    let r = post_json(
        &app,
        uri,
        json!({
            "text": "SELECT ?s WHERE { ?s ?p ?o }",
            "language": "sparql", "options": {"indentWidth": 4}
        }),
    )
    .await;
    assert_eq!(r.json()["text"], "SELECT ?s\nWHERE {\n    ?s ?p ?o .\n}\n");
    let r = post_json(
        &app,
        uri,
        json!({
            "text": "ASK {}", "language": 1, "options": {"bogus": null}, "cursorOffset": -1
        }),
    )
    .await;
    assert_eq!(r.json()["option"], "bogus");
    let r = post_json(
        &app,
        "/api/v1/tools/format?language=sparql",
        json!({
            "text": "ASK {}", "language": null
        }),
    )
    .await;
    assert_eq!(r.json()["language"], "sparql");
}
