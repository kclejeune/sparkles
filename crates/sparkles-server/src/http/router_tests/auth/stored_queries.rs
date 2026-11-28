//! Stored updates, list parameters and private stored queries over HTTP with
//! authentication (C16 item 39): the write grant a stored update needs, the write path it
//! shares with `/{ds}/update`, and the visibility of private definitions.

use super::*;

/// The fixture with `dave`, who reads `wiki`, and `upd`, whose write grant on `wiki`
/// covers the update endpoint only.
fn server_with(rate_limits: Vec<&'static str>) -> AuthServer {
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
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
"#,
            dave = h("dave-pw"),
            upd = h("upd-pw"),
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
    let r = put(&s.app, "/$/queries/wiki/mark", "carol", MARK, &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
}

#[tokio::test]
async fn stored_updates_need_write_through_the_update_endpoint() {
    let s = server();
    define_mark(&s).await;
    let form = "application/x-www-form-urlencoded";
    let before = head(&s.state, "wiki");
    // a reader of the dataset may not run the update, and nothing is written
    let r = post(&s.app, "/wiki/queries/mark", "dave", form, ITEM).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before);
    // a GET of a stored update answers 405, before its parameters are checked
    let r = get_as(&s.app, "/wiki/queries/mark", Some(&b("bob"))).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED, "{}", r.text());
    // a writer runs it
    let r = post(&s.app, "/wiki/queries/mark", "bob", form, ITEM).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before + 1);
    // and so does a caller whose write grant covers the update endpoint only
    let r = post(&s.app, "/wiki/queries/mark", "upd", form, ITEM).await;
    assert!(r.status.is_success(), "{}: {}", r.status, r.text());
    // that caller runs no stored query, which needs the query endpoint
    let q = r#"{"query": "SELECT * WHERE { ?s ?p ?o }"}"#;
    let r = put(&s.app, "/$/queries/wiki/all", "carol", q, &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = post(&s.app, "/wiki/queries/all", "upd", form, "").await;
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
        "/wiki/queries/mark",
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
        &format!("/wiki/queries/mark?dryRun=true&{ITEM}"),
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
        &format!("/wiki/queries/mark?ifHead={}&{ITEM}", before + 7),
        "bob",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
    assert_eq!(head(&s.state, "wiki"), before);
    let r = post(
        &s.app,
        &format!("/wiki/queries/mark?ifHead=x&{ITEM}"),
        "bob",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    let r = post(
        &s.app,
        &format!("/wiki/queries/mark?ifHead={before}&{ITEM}"),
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
        &format!("/wiki/queries/mark?at=1&{ITEM}"),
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
    let r = put(&s.app, "/$/queries/wiki/load", "carol", &def, &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let before = head(&s.state, "wiki");
    // even the server admin, whom the LOAD capability check admits, meets the server's
    // file-load policy, which refuses local files by default
    for who in ["alice", "bob"] {
        let r = post(
            &s.app,
            "/wiki/queries/load",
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
    let r = put(&s.app, "/$/queries/wiki/drop", "carol", def, &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let r = post(
        &s.app,
        "/wiki/queries/drop",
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
    let r = post(&s.app, "/wiki/queries/mark", "bob", form, ITEM).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post(&s.app, "/wiki/queries/mark", "bob", form, ITEM).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text());
}

#[tokio::test]
async fn readers_keep_private_queries() {
    let s = server();
    let private = r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "visibility": "private"}"#;
    // a reader of the dataset keeps a private query of its own
    let r = put(&s.app, "/$/queries/wiki/mine", "dave", private, &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["owner"], "dave");
    // an owner in the body is ignored
    let spoof =
        r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "visibility": "private", "owner": "bob"}"#;
    let r = put(&s.app, "/$/queries/wiki/spoof", "dave", spoof, &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["owner"], "dave");
    // another reader sees nothing of it
    let r = get_as(&s.app, "/$/queries/wiki/mine", Some(&b("bob"))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(&s.app, "/$/queries/wiki/mine/versions", Some(&b("bob"))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(&s.app, "/$/queries/wiki", Some(&b("bob"))).await;
    assert!(!r.text().contains("mine"), "{}", r.text());
    let r = post(
        &s.app,
        "/wiki/queries/mine",
        "bob",
        "application/x-www-form-urlencoded",
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    // the same name is free for bob, even with If-None-Match, so it reveals nothing
    let r = put(
        &s.app,
        "/$/queries/wiki/mine",
        "bob",
        private,
        &[("if-none-match", "*")],
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.json()["owner"], "bob");
    // naming another owner needs an admin
    let r = get_as(&s.app, "/$/queries/wiki/mine?owner=dave", Some(&b("bob"))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(&s.app, "/$/queries/wiki/mine?owner=dave", Some(&b("carol"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["owner"], "dave");
    // dataset-visible definitions and updates need an admin
    let shared = r#"{"query": "SELECT * WHERE { ?s ?p ?o }"}"#;
    let r = put(&s.app, "/$/queries/wiki/shared", "dave", shared, &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let upd = r#"{"kind": "update", "query": "INSERT DATA { <a:a> <a:b> <a:c> }", "visibility": "private"}"#;
    let r = put(&s.app, "/$/queries/wiki/upd", "dave", upd, &[]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // the anonymous caller has no identity to own a query
    let r = call(
        &s.app,
        "PUT",
        "/$/queries/public/anon",
        &[("content-type", "application/json")],
        private,
    )
    .await;
    assert!(r.status.is_client_error(), "{}: {}", r.status, r.text());
    assert!(r.status != StatusCode::CREATED);
    // the owner deletes its own, and bob's stays
    let a = b("dave");
    let r = call(
        &s.app,
        "DELETE",
        "/$/queries/wiki/mine",
        &[("authorization", a.as_str())],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    let r = get_as(&s.app, "/$/queries/wiki/mine", Some(&b("bob"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

#[tokio::test]
async fn a_published_query_keeps_its_private_past() {
    let s = server();
    let private = r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "visibility": "private", "description": "draft"}"#;
    let r = put(&s.app, "/$/queries/wiki/h", "carol", private, &[]).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let public = r#"{"query": "SELECT * WHERE { ?s ?p ?o }", "description": "published"}"#;
    let r = put(&s.app, "/$/queries/wiki/h", "carol", public, &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["version"]["version"], 2);
    let r = get_as(&s.app, "/$/queries/wiki/h", Some(&b("dave"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get_as(&s.app, "/$/queries/wiki/h?version=1", Some(&b("dave"))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(&s.app, "/$/queries/wiki/h/versions", Some(&b("dave"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["versions"].as_array().unwrap().len(), 1);
    let r = post(
        &s.app,
        "/wiki/queries/h?version=1",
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
    let r = get_as(&s.app, "/$/queries/wiki/mark", Some(&b("carol"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["kind"], "UPDATE");
    let r = put(&s.app, "/$/queries/wiki/mark", "carol", &r.text(), &[]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["changed"], false);
    let bad = r#"{"kind": "bogus", "query": "SELECT * WHERE { ?s ?p ?o }"}"#;
    let r = put(&s.app, "/$/queries/wiki/bad", "carol", bad, &[]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}
