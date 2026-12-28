//! Stored updates, list parameters and private stored queries over HTTP with
//! authentication (C16 item 39): the write grant a stored update needs, the write path it
//! shares with `/{ds}/update`, and the visibility of private definitions.

use super::*;

/// The fixture with `dave`, who reads `wiki`, and `upd`, whose write grant on `wiki`
/// covers the update endpoint only.
fn server_with(rate_limits: Vec<&'static str>) -> AuthServer {
    build(Fixture {
        extra: format!(
            r#"
[[users]]
name = "dave"
password = "{dave}"
datasets = {{ wiki = "read", public = "read" }}

[[users]]
name = "upd"
password = "{upd}"
[[users.grants]]
dataset = "wiki"
level = "write"
endpoints = ["update"]

[[users]]
name = "devw"
password = "{devw}"
[[users.grants]]
dataset = "wiki"
level = "write"
branches = ["dev"]
"#,
            dave = user_pw("dave"),
            upd = user_pw("upd"),
            devw = user_pw("devw"),
        ),
        rate_limits,
        ..Default::default()
    })
}

fn server() -> AuthServer {
    server_with(Vec::new())
}

const MARK: &str = r#"{
  "kind": "update",
  "query": "DELETE { ?s <http://ex.org/p> ?o } INSERT { ?s <http://ex.org/p> \"done\" } WHERE { ?s <http://ex.org/p> ?o FILTER(?s = ?item) }",
  "parameters": { "item": { "type": "iri" } }
}"#;

const ITEM: &str = "item=%3Chttp%3A%2F%2Fex.org%2Fwiki%3E";

async fn put(app: &Router, uri: &str, who: &str, body: &str, extra: &[(&str, &str)]) -> R {
    let a = b(who);
    let mut h = vec![
        ("authorization", a.as_str()),
        ("content-type", "application/json"),
    ];
    h.extend_from_slice(extra);
    call(app, "PUT", uri, &h, body).await
}

async fn post(app: &Router, uri: &str, who: &str, ct: &str, body: &str) -> R {
    let a = b(who);
    call(
        app,
        "POST",
        uri,
        &[("authorization", a.as_str()), ("content-type", ct)],
        body,
    )
    .await
}

async fn define_mark(s: &AuthServer) {
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark",
        "carol",
        MARK,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
}

#[tokio::test]
async fn stored_updates_need_write_through_the_update_endpoint() {
    let s = server();
    define_mark(&s).await;
    let form = "application/x-www-form-urlencoded";
    let before = head(&s.state, "wiki");
    // a reader of the dataset may not run the update, and nothing is written
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        "dave",
        form,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before);
    // a GET of a stored update answers 405, before its parameters are checked
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        Some(&b("bob")),
    )
    .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED, "{}", r.text());
    // a writer runs it
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        "bob",
        form,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before + 1);
    // and so does a caller whose write grant covers the update endpoint only
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        "upd",
        form,
        ITEM,
    )
    .await;
    assert!(r.status.is_success(), "{}: {}", r.status, r.text());
    // that caller runs no stored query, which needs the query endpoint
    let q = r#"{"query": "SELECT * WHERE { ?s ?p ?o }"}"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/all",
        "carol",
        q,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/all/run",
        "upd",
        form,
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = call(
        &s.app,
        "GET",
        "/api/v1/datasets/wiki/stored-queries/all/run",
        &[("authorization", &b("upd"))],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
}

#[tokio::test]
async fn stored_update_write_controls_are_checked() {
    let s = server();
    define_mark(&s).await;
    let before = head(&s.state, "wiki");
    // a write control in a JSON body is refused, never dropped
    let body = r#"{"item": "<http://ex.org/wiki>", "dryRun": true}"#;
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        "bob",
        "application/json",
        body,
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before);
    // a dry run writes nothing
    let r = post(
        &s.app,
        &format!("/api/v1/datasets/wiki/stored-queries/mark/run?dryRun=true&{ITEM}"),
        "bob",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before);
    // ifHead names the head the write expects
    let r = post(
        &s.app,
        &format!(
            "/api/v1/datasets/wiki/stored-queries/mark/run?ifHead={}&{ITEM}",
            before + 7
        ),
        "bob",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before);
    let r = post(
        &s.app,
        &format!("/api/v1/datasets/wiki/stored-queries/mark/run?ifHead=x&{ITEM}"),
        "bob",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // an `If-Match` holds beside a matching ifHead
    let id = s.state.get("wiki").unwrap().store.dataset_id();
    let r = call(
        &s.app,
        "POST",
        &format!("/api/v1/datasets/wiki/stored-queries/mark/run?ifHead={before}&{ITEM}"),
        &[
            ("authorization", &b("bob")),
            ("content-type", "application/x-www-form-urlencoded"),
            ("if-match", &format!("W/\"{id}:{}:ttl\"", before + 7)),
        ],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before);
    let r = post(
        &s.app,
        &format!("/api/v1/datasets/wiki/stored-queries/mark/run?ifHead={before}&{ITEM}"),
        "bob",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before + 1);
    // `at` is refused on a write, as on `/{ds}/update`
    let r = post(
        &s.app,
        &format!("/api/v1/datasets/wiki/stored-queries/mark/run?at=1&{ITEM}"),
        "bob",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn stored_updates_follow_the_file_load_policy() {
    let s = server();
    let file = s.dir.path().join("data.nt");
    std::fs::write(&file, "<http://ex.org/x> <http://ex.org/p> \"x\" .\n").unwrap();
    let def = serde_json::json!({
        "kind": "update",
        "query": format!("LOAD <file://{}>", file.display()),
    })
    .to_string();
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/load",
        "carol",
        &def,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let before = head(&s.state, "wiki");
    // even the server admin, whom the LOAD capability check admits, meets the server's
    // file-load policy, which refuses local files by default
    for who in ["alice", "bob"] {
        let r = post(
            &s.app,
            "/api/v1/datasets/wiki/stored-queries/load/run",
            who,
            "application/x-www-form-urlencoded",
            "",
        )
        .await;
        assert!(!r.status.is_success(), "{who}: {}: {}", r.status, r.text());
        assert_eq!(head(&s.state, "wiki"), before, "{who}");
    }
}

#[tokio::test]
async fn an_empty_list_changes_nothing() {
    let s = server();
    let def = r#"{
      "kind": "update",
      "query": "DELETE { ?s ?p ?o } WHERE { ?s ?p ?o }",
      "parameters": { "s": { "type": "iri", "list": true } }
    }"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/drop",
        "carol",
        def,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/drop/run",
        "bob",
        "application/json",
        r#"{"s": []}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let ask = get_as(
        &s.app,
        "/wiki/sparql?query=ASK%7B%3Fs%20%3Fp%20%3Fo%7D",
        Some(&b("bob")),
    )
    .await;
    assert!(ask.text().contains("true"), "{}", ask.text());
}

#[tokio::test]
async fn stored_updates_are_charged_as_updates() {
    let s = server_with(vec!["update@wiki=1/min"]);
    define_mark(&s).await;
    let form = "application/x-www-form-urlencoded";
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        "bob",
        form,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        "bob",
        form,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text());
}

#[tokio::test]
async fn readers_keep_private_queries() {
    let s = server();
    let private = r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "visibility": "private"}"#;
    // a reader of the dataset keeps a private query of its own
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine",
        "dave",
        private,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["owner"], "user:dave");
    // an owner in the body is ignored
    let spoof =
        r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "visibility": "private", "owner": "bob"}"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/spoof",
        "dave",
        spoof,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["owner"], "user:dave");
    // another reader sees nothing of it
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine",
        Some(&b("bob")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine/versions",
        Some(&b("bob")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries",
        Some(&b("bob")),
    )
    .await;
    assert!(!r.text().contains("mine"), "{}", r.text());
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine/run",
        "bob",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    // the same name is free for bob, even with If-None-Match, so it reveals nothing
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine",
        "bob",
        private,
        &[("if-none-match", "*")],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["owner"], "user:bob");
    // naming another owner needs an admin, and names the owner with its kind
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine?owner=user:dave",
        Some(&b("bob")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine?owner=dave",
        Some(&b("carol")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine?owner=user:dave",
        Some(&b("carol")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["owner"], "user:dave");
    // dataset-visible definitions and updates need an admin
    let shared = r#"{"query": "SELECT * WHERE { ?s ?p ?o }"}"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/shared",
        "dave",
        shared,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let upd = r#"{"kind": "update", "query": "INSERT DATA { <a:a> <a:b> <a:c> }", "visibility": "private"}"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/upd",
        "dave",
        upd,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // the anonymous caller has no identity to own a query
    let r = call(
        &s.app,
        "PUT",
        "/api/v1/datasets/public/stored-queries/anon",
        &[("content-type", "application/json")],
        private,
    )
    .await;
    assert!(r.status.is_client_error(), "{}: {}", r.status, r.text());
    // the owner deletes its own, and bob's stays
    let a = b("dave");
    let r = call(
        &s.app,
        "DELETE",
        "/api/v1/datasets/wiki/stored-queries/mine",
        &[("authorization", a.as_str())],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine",
        Some(&b("bob")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

#[tokio::test]
async fn a_published_query_keeps_its_private_past() {
    let s = server();
    let private = r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "visibility": "private", "description": "draft"}"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/h",
        "carol",
        private,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let public = r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "description": "published"}"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/h",
        "carol",
        public,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["version"]["version"], 2);
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/h",
        Some(&b("dave")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/h?version=1",
        Some(&b("dave")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/h/versions",
        Some(&b("dave")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["versions"].as_array().unwrap().len(), 1);
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/h/run?version=1",
        "dave",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

#[tokio::test]
async fn a_stored_update_round_trips_through_get_and_put() {
    let s = server();
    define_mark(&s).await;
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark",
        Some(&b("carol")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["kind"], "UPDATE");
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark",
        "carol",
        &r.text(),
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["changed"], false);
    let bad = r#"{"kind": "bogus", "query": "SELECT * WHERE { ?s ?p ?o }"}"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/bad",
        "carol",
        bad,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn a_session_and_basic_auth_share_an_owner() {
    let s = server();
    let private = r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "visibility": "private"}"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mine",
        "dave",
        private,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let (cookie, _) = password_session(&s, "dave").await;
    let r = call(
        &s.app,
        "GET",
        "/api/v1/datasets/wiki/stored-queries/mine",
        &[("cookie", cookie.as_str())],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["owner"], "user:dave");
}

#[tokio::test]
async fn naming_an_owner_without_the_query_changes_nothing() {
    let s = server();
    let shared = r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "description": "shared"}"#;
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/h",
        "carol",
        shared,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let other = r#"{"query": "ASK { ?s ?p ?o }", "description": "other"}"#;
    for extra in [&[("if-none-match", "*")][..], &[][..]] {
        let r = put(
            &s.app,
            "/api/v1/datasets/wiki/stored-queries/h?owner=user:bob",
            "carol",
            other,
            extra,
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    }
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/h",
        Some(&b("dave")),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.header("etag"), "\"v1\"");
    assert_eq!(r.json()["description"], "shared");
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/h/versions",
        Some(&b("dave")),
    )
    .await;
    assert_eq!(
        r.json()["versions"].as_array().unwrap().len(),
        1,
        "{}",
        r.text()
    );
    // a private body on a free name creates nothing for the owner named either
    let private = r#"{"query": "ASK { ?s ?p ?o }", "visibility": "private"}"#;
    for extra in [&[("if-none-match", "*")][..], &[][..]] {
        let r = put(
            &s.app,
            "/api/v1/datasets/wiki/stored-queries/free?owner=user:bob",
            "carol",
            private,
            extra,
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    }
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/free?owner=user:bob",
        Some(&b("carol")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/free",
        Some(&b("bob")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

/// Define `flip` as a stored update at version 1 and a query at version 2, or the reverse.
async fn define_flip(s: &AuthServer, update_first: bool) {
    let query = r#"{"query": "SELECT * WHERE { ?s ?p ?o FILTER(?s = ?item) }", "parameters": { "item": { "type": "iri" } }}"#;
    let (first, second) = if update_first {
        (MARK, query)
    } else {
        (query, MARK)
    };
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/flip",
        "carol",
        first,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/flip",
        "carol",
        second,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["version"]["version"], 2);
}

#[tokio::test]
async fn a_historical_version_is_charged_as_its_own_kind() {
    let form = "application/x-www-form-urlencoded";
    // version 1 is an update and the latest a query: the run of version 1 is charged as
    // an update
    let s = server_with(vec!["update@wiki=1/min"]);
    define_flip(&s, true).await;
    let uri = format!("/api/v1/datasets/wiki/stored-queries/flip/run?version=1&{ITEM}");
    let r = post(&s.app, &uri, "bob", form, "").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post(&s.app, &uri, "bob", form, "").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text());
    // version 1 is a query and the latest an update: the run of version 1 is a query,
    // which the update limit does not count
    let s = server_with(vec!["update@wiki=1/min"]);
    define_flip(&s, false).await;
    let uri = format!("/api/v1/datasets/wiki/stored-queries/flip/run?version=1&{ITEM}");
    for _ in 0..3 {
        let r = post(&s.app, &uri, "bob", form, "").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
}

#[tokio::test]
async fn a_body_version_of_the_other_kind_is_refused() {
    let form = "application/x-www-form-urlencoded";
    for update_first in [true, false] {
        let s = server();
        define_flip(&s, update_first).await;
        let before = head(&s.state, "wiki");
        let body = format!("version=1&{ITEM}");
        let r = post(
            &s.app,
            "/api/v1/datasets/wiki/stored-queries/flip/run",
            "bob",
            form,
            &body,
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::CONFLICT,
            "{update_first}: {}",
            r.text()
        );
        assert_eq!(head(&s.state, "wiki"), before);
        // the same version in the URI runs
        let r = post(
            &s.app,
            &format!("/api/v1/datasets/wiki/stored-queries/flip/run?version=1&{ITEM}"),
            "bob",
            form,
            "",
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{update_first}: {}", r.text());
    }
}

#[tokio::test]
async fn a_blank_owner_header_is_ignored_at_admission() {
    let s = server_with(vec!["update@wiki=1/min"]);
    define_mark(&s).await;
    let a = b("carol");
    let headers = [
        ("authorization", a.as_str()),
        ("content-type", "application/x-www-form-urlencoded"),
        ("sparkles-query-owner", "  "),
    ];
    let r = call(
        &s.app,
        "POST",
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        &headers,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = call(
        &s.app,
        "POST",
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        &headers,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text());
}

/// Branch `dev` of `wiki`, whose catalog has the stored update `tick` and the stored query
/// `flip`, while main's `flip` is a stored update and main has no `tick`.
fn branch_catalog(s: &AuthServer) {
    let main = s.state.get("wiki").unwrap();
    main.store
        .create_branch("dev", &Default::default())
        .unwrap();
    let def = |j: &str| -> sparkles::stored::Definition { serde_json::from_str(j).unwrap() };
    let query = r#"{"query": "SELECT * WHERE { ?s ?p ?o FILTER(?s = ?item) }", "parameters": { "item": { "type": "iri" } }}"#;
    main.dataset
        .queries()
        .put("flip", def(MARK), Default::default())
        .unwrap();
    let dev = s.state.branch_dataset(&main, "dev").unwrap();
    dev.dataset
        .queries()
        .put("flip", def(query), Default::default())
        .unwrap();
    dev.dataset
        .queries()
        .put("tick", def(MARK), Default::default())
        .unwrap();
}

#[tokio::test]
async fn a_branch_run_is_admitted_from_the_branch_catalog() {
    let form = "application/x-www-form-urlencoded";
    let s = server_with(vec!["update@wiki=1/min"]);
    branch_catalog(&s);
    // a branch query whose name is an update on main is a query, which the update
    // limit does not count
    for _ in 0..3 {
        let r = post(
            &s.app,
            &format!("/api/v1/datasets/wiki/stored-queries/flip/run?branch=dev&{ITEM}"),
            "bob",
            form,
            "",
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    // a branch update that main does not have runs, and is charged as an update
    let before = head(&s.state, "wiki");
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/tick/run?branch=dev",
        "bob",
        form,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before, "main is untouched");
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/tick/run?branch=dev",
        "bob",
        form,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text());
}

#[tokio::test]
async fn a_caller_granted_only_the_branch_runs_its_update() {
    let form = "application/x-www-form-urlencoded";
    let s = server();
    branch_catalog(&s);
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/tick/run?branch=dev",
        "devw",
        form,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post(
        &s.app,
        &format!("/api/v1/datasets/wiki/stored-queries/flip/run?branch=dev&{ITEM}"),
        "devw",
        form,
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // main is outside the grant
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/flip/run",
        "devw",
        form,
        ITEM,
    )
    .await;
    assert!(r.status.is_client_error(), "{}: {}", r.status, r.text());
}

#[tokio::test]
async fn preconditions_need_a_view_of_the_whole_dataset() {
    let s = build(Fixture {
        extra: format!(
            r#"
[[users]]
name = "part"
password = "{}"
[[users.grants]]
dataset = "wiki"
level = "write"
graphs = ["http://ex.org/g"]
"#,
            user_pw("part")
        ),
        ..Default::default()
    });
    let guarded = MARK.replacen(
        '{',
        r#"{ "preconditions": [{ "ask": "ASK { ?item ?p ?o }", "message": "no such item" }],"#,
        1,
    );
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark",
        "carol",
        &guarded,
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let form = "application/x-www-form-urlencoded";
    let before = head(&s.state, "wiki");
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        "part",
        form,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(!r.text().contains("no such item"), "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before);
    // an unrestricted writer runs it, and a missing item gets the definition's message
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        "bob",
        form,
        ITEM,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let none = "item=%3Chttp%3A%2F%2Fex.org%2Fnone%3E";
    let r = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/mark/run",
        "bob",
        form,
        none,
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    assert!(r.text().contains("no such item"), "{}", r.text());
}

#[test]
fn a_governed_update_is_audited_without_its_values() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (_, records) = crate::auth_test_support::capture_audit(|| {
        rt.block_on(async {
            let s = server();
            let guarded = MARK.replacen(
                '{',
                r#"{ "preconditions": [{ "ask": "ASK { ?item ?p ?o }", "message": "no such item" }],"#,
                1,
            );
            let r = put(&s.app, "/api/v1/datasets/wiki/stored-queries/mark", "carol", &guarded, &[]).await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
            let form = "application/x-www-form-urlencoded";
            for item in [ITEM, "item=%3Chttp%3A%2F%2Fex.org%2Fnone%3E"] {
                post(&s.app, "/api/v1/datasets/wiki/stored-queries/mark/run", "bob", form, item).await;
            }
            post(&s.app, "/api/v1/datasets/wiki/stored-queries/mark/run?dryRun=true", "bob", form, ITEM).await;
        })
    });
    let runs: Vec<&J> = records
        .iter()
        .map(|r| &r["fields"])
        .filter(|f| f["event"] == "stored_update")
        .collect();
    assert_eq!(runs.len(), 2, "{records:?}");
    assert_eq!(runs[0]["result"], "completed");
    assert_eq!(runs[0]["version"], 1);
    assert_eq!(runs[1]["result"], "refused");
    assert_eq!(runs[1]["status"], 412);
    for r in runs {
        assert_eq!(r["query"], "mark");
        assert!(!r.to_string().contains("ex.org"), "{r}");
    }
}

/// The subjects of `wiki`, counted by graph.
fn count(status: &str, review: &str) -> String {
    serde_json::json!({
        "query": "SELECT ?s ?g WHERE { { ?s ?p ?o BIND(\"default\" AS ?g) } UNION { GRAPH ?n { ?s ?p ?o } BIND(STR(?n) AS ?g) } }",
        "metric": {
            "aggregate": "count", "grain": ["s", "g"], "dimensions": ["g"],
            "status": status, "review": review
        }
    })
    .to_string()
}

#[tokio::test]
async fn a_metric_covers_what_its_caller_reads() {
    let s = build(Fixture {
        extra: format!(
            r#"
[[users]]
name = "part"
password = "{}"
[[users.grants]]
dataset = "wiki"
level = "read"
graphs = ["http://ex.org/metric"]
"#,
            user_pw("part")
        ),
        ..Default::default()
    });
    let form = "application/x-www-form-urlencoded";
    s.state.datasets()["wiki"]
        .dataset
        .update("INSERT DATA { GRAPH <http://ex.org/metric> { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 } }")
        .unwrap();
    let r = put(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/subjects",
        "carol",
        &count("approved", "none"),
        &[],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let whole = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/subjects/run",
        "bob",
        form,
        "",
    )
    .await;
    assert_eq!(whole.status, StatusCode::OK, "{}", whole.text());
    let whole: J = serde_json::from_str(&whole.text()).unwrap();
    assert_eq!(whole["restricted"], false);
    let part = post(
        &s.app,
        "/api/v1/datasets/wiki/stored-queries/subjects/run",
        "part",
        form,
        "by=g",
    )
    .await;
    assert_eq!(part.status, StatusCode::OK, "{}", part.text());
    let part: J = serde_json::from_str(&part.text()).unwrap();
    assert_eq!(part["restricted"], true, "{part}");
    assert_eq!(part["rows"].as_array().unwrap().len(), 1, "{part}");
    assert_eq!(part["rows"][0]["value"], "2");
}

#[tokio::test]
async fn an_author_does_not_approve_an_independent_metric() {
    let s = server();
    let uri = "/api/v1/datasets/wiki/stored-queries/subjects";
    let r = put(&s.app, uri, "carol", &count("draft", "independent"), &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = put(&s.app, uri, "carol", &count("approved", "independent"), &[]).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert!(r.text().contains("metric-review"), "{}", r.text());
}

async fn put_with(app: &Router, uri: &str, authorization: &str, body: &str) -> R {
    call(
        app,
        "PUT",
        uri,
        &[
            ("authorization", authorization),
            ("content-type", "application/json"),
        ],
        body,
    )
    .await
}

/// Every credential of one administrator is one identity, whatever name it is logged as.
#[tokio::test]
async fn two_credentials_of_one_administrator_are_one_reviewer() {
    let s = server();
    let uri = "/api/v1/datasets/wiki/stored-queries/subjects";
    let mut tokens = Vec::new();
    for name in ["ci", "laptop"] {
        let r = super::tokens::mint_as(
            &s.app,
            &[("authorization", &b("carol"))],
            &format!(r#"{{"name":"{name}","datasets":{{"wiki":"admin"}},"expiresIn":"7d"}}"#),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        tokens.push(bearer(r.json()["token"].as_str().unwrap()));
    }
    let credentials = [b("carol"), tokens[0].clone(), tokens[1].clone()];
    let approved = count("approved", "independent");
    for (i, author) in credentials.iter().enumerate() {
        // another unit makes each round a new draft
        let unit = |text: &str| {
            let mut j: J = serde_json::from_str(text).unwrap();
            j["metric"]["unit"] = format!("unit {i}").into();
            j.to_string()
        };
        let draft = unit(&count("draft", "independent"));
        let r = put_with(&s.app, uri, author, &draft).await;
        assert!(r.status.is_success(), "{}", r.text());
        assert!(
            r.json()["version"].get("authorIdentity").is_none(),
            "{}",
            r.text()
        );
        for reviewer in &credentials {
            let r = put_with(&s.app, uri, reviewer, &unit(&approved)).await;
            assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
            assert_eq!(r.json()["code"], "metric-review", "{}", r.text());
        }
        // another administrator approves it
        let r = put_with(&s.app, uri, &b("alice"), &unit(&approved)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    // the account behind a token stays on the server
    let r = get_as(&s.app, &format!("{uri}/versions"), Some(&b("bob"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("author"), "{}", r.text());
    assert!(!r.text().contains("authorIdentity"), "{}", r.text());
}

#[test]
fn a_refused_governed_update_is_audited() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (_, records) = crate::auth_test_support::capture_audit(|| {
        rt.block_on(async {
            let s = server();
            let reviewed = MARK.replacen('{', r#"{ "review": true,"#, 1);
            let r = put(
                &s.app,
                "/api/v1/datasets/wiki/stored-queries/mark",
                "carol",
                &reviewed,
                &[],
            )
            .await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
            let form = "application/x-www-form-urlencoded";
            for (who, query, status) in [
                // a grant that covers no write
                ("dave", "", StatusCode::FORBIDDEN),
                // the pins
                ("bob", "?ifVersion=7", StatusCode::PRECONDITION_FAILED),
                ("bob", "?ifDigest=abc", StatusCode::PRECONDITION_FAILED),
                // a control that does not parse
                ("bob", "?ifHead=x", StatusCode::BAD_REQUEST),
                // the review policy on main
                ("bob", "", StatusCode::CONFLICT),
                // a dry-run flag that does not parse is no preview
                ("bob", "?dryRun=maybe", StatusCode::BAD_REQUEST),
            ] {
                let uri = format!("/api/v1/datasets/wiki/stored-queries/mark/run{query}");
                let r = post(&s.app, &uri, who, form, ITEM).await;
                assert_eq!(r.status, status, "{who} {query}: {}", r.text());
            }
            // previews leave no record, whether they are refused or not
            for query in ["?dryRun=true", "?dryRun=true&ifVersion=7"] {
                let uri = format!("/api/v1/datasets/wiki/stored-queries/mark/run{query}");
                post(&s.app, &uri, "bob", form, ITEM).await;
            }
        })
    });
    let runs: Vec<(u64, &str)> = records
        .iter()
        .map(|r| &r["fields"])
        .filter(|f| f["event"] == "stored_update")
        .map(|f| {
            assert_eq!(f["result"], "refused", "{f}");
            assert_eq!(f["query"], "mark");
            assert_eq!(f["branch"], "main");
            assert!(!f.to_string().contains("ex.org"), "{f}");
            (f["status"].as_u64().unwrap(), f["code"].as_str().unwrap())
        })
        .collect();
    assert_eq!(
        runs.iter().map(|r| r.0).collect::<Vec<_>>(),
        [403, 412, 412, 400, 409, 400],
        "{records:?}"
    );
    assert_eq!(runs[1].1, "precondition-failed");
    assert_eq!(runs[4].1, "review-required");
}

#[tokio::test]
async fn resolved_grants_precede_read_only_and_configuration_locks() {
    for read_only in [true, false] {
        let mut s = server();
        s.fixture.read_only = read_only;
        s.fixture.lock_config = !read_only;
        let s = s.restart();
        let ds = s.state.get("wiki").unwrap();
        ds.dataset
            .queries()
            .put(
                "mark",
                serde_json::from_str(MARK).unwrap(),
                Default::default(),
            )
            .unwrap();
        let before = head(&s.state, "wiki");
        for (user, expected) in [
            ("dave", StatusCode::FORBIDDEN),
            ("carol", StatusCode::CONFLICT),
        ] {
            let r = patch_json_user(
                &s.app,
                user,
                "/api/v1/datasets/wiki/branches",
                r#"{"exemptPredicates":[]}"#,
            )
            .await;
            assert_eq!(r.status, expected, "{}", r.text());
            let r = put_json_user(
                &s.app,
                user,
                "/api/v1/datasets/wiki/branches/main/gate",
                r#"{"suites":[]}"#,
            )
            .await;
            assert_eq!(r.status, expected, "{}", r.text());
        }
        let run = "/api/v1/datasets/wiki/stored-queries/mark/run";
        let form = "application/x-www-form-urlencoded";
        let r = post(&s.app, run, "dave", form, ITEM).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
        assert_eq!(head(&s.state, "wiki"), before);
        let r = post(&s.app, run, "upd", form, ITEM).await;
        assert_eq!(
            r.status,
            if read_only {
                StatusCode::CONFLICT
            } else {
                StatusCode::OK
            },
            "{}",
            r.text()
        );
    }
}
