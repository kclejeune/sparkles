//! The live progress of a query (U04): the events and the inventory entry of a query sent
//! with `Sparkles-Progress: true`, who reads them, and how each kind of end is told.

use super::*;
use serde_json::Value;
use std::time::Duration;

/// Every row waits 5 ms, so the filter is the slow operator.
const SLOW: &str =
    "SELECT ?s ?o WHERE { ?s <urn:n> ?o FILTER(<http://jena.apache.org/ARQ/function#wait>(5)) }";

fn server(rows: usize) -> AuthServer {
    filled(auth_server(), rows)
}

fn filled(s: AuthServer, rows: usize) -> AuthServer {
    let data: String = (0..rows)
        .map(|n| format!("<urn:s{n}> <urn:n> {n} ."))
        .collect();
    auth_test_support::load_rdf(
        &s.state.get("wiki").unwrap().store,
        &data,
        oxrdfio::RdfFormat::Turtle,
    );
    s
}

/// Send `query` as bob under `id`.
async fn ask(app: &Router, id: &str, query: &str, more: &[(&str, &str)]) -> R {
    ask_as(app, "bob", id, query, more).await
}

async fn ask_as(app: &Router, user: &str, id: &str, query: &str, more: &[(&str, &str)]) -> R {
    let auth = b(user);
    let mut headers = vec![
        ("authorization", auth.as_str()),
        ("x-request-id", id),
        ("content-type", "application/sparql-query"),
    ];
    if !more.iter().any(|(name, _)| *name == "accept") {
        headers.push(("accept", "application/sparql-results+json"));
    }
    headers.extend_from_slice(more);
    call(app, "POST", "/wiki/sparql", &headers, query).await
}

/// Read the events of the query `id` until the stream ends.
async fn events(app: &Router, id: &str, user: &str) -> Vec<(String, Value)> {
    let auth = b(user);
    let headers = [
        ("authorization", auth.as_str()),
        ("accept", "text/event-stream"),
    ];
    let r = tokio::time::timeout(
        Duration::from_secs(60),
        call(
            app,
            "GET",
            &format!("/api/v1/server/queries/{id}"),
            &headers,
            "",
        ),
    )
    .await
    .expect("the stream ends with its query");
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.headers["content-type"], "text/event-stream");
    r.text()
        .split("\n\n")
        .filter(|e| e.contains("data:"))
        .map(|e| {
            let field = |name: &str| {
                e.lines()
                    .find_map(|l| l.strip_prefix(name))
                    .unwrap_or_else(|| panic!("no {name} in {e}"))
                    .trim()
            };
            (
                field("event:").to_string(),
                serde_json::from_str(field("data:")).unwrap(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_opened_first_follows_the_query_to_its_end() {
    let s = server(200);
    let app = s.app.clone();
    let stream = tokio::spawn(async move { events(&app, "live-1", "bob").await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let r = ask(&s.app, "live-1", SLOW, &[("sparkles-progress", "true")]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        r.json()["results"]["bindings"].as_array().unwrap().len(),
        200
    );

    let events = stream.await.unwrap();
    let names: Vec<&str> = events.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names.first(), Some(&"plan"));
    assert_eq!(names.last(), Some(&"end"));
    // one second of work, with an event at the start and every 250 ms
    let progress = &names[1..names.len() - 1];
    assert!(progress.len() >= 2, "{names:?}");
    assert!(progress.iter().all(|name| *name == "progress"), "{names:?}");

    let plan = &events[0].1;
    assert_eq!(plan["id"], "live-1");
    assert_eq!(plan["dataset"], "wiki");
    assert_eq!(plan["plan"]["id"], "0");
    let end = &events.last().unwrap().1;
    assert_eq!(end["outcome"], "ok");
    assert_eq!(end["rowsSent"], 200);
    let nodes = end["nodes"].as_array().unwrap();
    assert_eq!(nodes[0]["id"], "0");
    assert_eq!(nodes[0]["rows"], 200);
    assert!(nodes.iter().all(|n| n["state"] == "done"), "{nodes:#?}");
    // the executed plan has the same counts
    assert_eq!(end["plan"]["operator"]["actualRows"], 200);
    let hot = &end["hotspots"][0];
    assert_eq!(hot["hot"], true, "{end:#}");
    assert!(hot["share"].as_f64().unwrap() > 0.5);
    // counts only grow, and an event has only what changed
    let rows: Vec<u64> = events[1..]
        .iter()
        .map(|(_, e)| e["rowsSent"].as_u64().unwrap())
        .collect();
    assert!(rows.is_sorted(), "{rows:?}");

    // a client that reconnects gets the end again
    let again = self::events(&s.app, "live-1", "bob").await;
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].0, "end");
    assert_eq!(again[0].1["nodes"], end["nodes"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_inventory_shows_progress_to_the_owner_and_administrators_only() {
    let s = server(2000);
    let app = s.app.clone();
    let query =
        tokio::spawn(
            async move { ask(&app, "live-2", SLOW, &[("sparkles-progress", "true")]).await },
        );
    let uri = "/api/v1/server/queries/live-2";
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let running = loop {
        let r = get_as(&s.app, uri, Some(&b("bob"))).await;
        if r.status == StatusCode::OK && r.json()["hotspots"][0]["hot"] == true {
            break r.json();
        }
        assert!(std::time::Instant::now() < deadline, "{}", r.text());
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(running["state"], "running");
    assert_eq!(running["principal"], "user:bob");
    assert!(running["elapsedMs"].is_u64());
    assert!(running.get("outcome").is_none());
    assert_eq!(running["plan"]["id"], "0");
    assert_eq!(running["nodes"][0]["state"], "running");
    // the list names no plan, and others learn nothing
    let list = get_as(&s.app, "/api/v1/server/queries", Some(&b("bob")))
        .await
        .json();
    assert_eq!(list[0]["id"], "live-2");
    assert!(list[0].get("plan").is_none() && list[0].get("nodes").is_none());
    assert_eq!(
        get_as(&s.app, uri, Some(&b("carol"))).await.status,
        StatusCode::NOT_FOUND
    );
    let admin = get_as(&s.app, uri, Some(&b("alice"))).await;
    assert_eq!(admin.status, StatusCode::OK);
    assert!(admin.json()["nodes"].is_array());

    let app = s.app.clone();
    let stream = tokio::spawn(async move { events(&app, "live-2", "alice").await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        delete_as(&s.app, uri, &b("bob")).await.status,
        StatusCode::ACCEPTED
    );
    let events = stream.await.unwrap();
    assert_eq!(events.last().unwrap().0, "end");
    assert_eq!(events.last().unwrap().1["outcome"], "cancelled");
    query.await.unwrap();

    // the ended query stays readable to the same callers, outside the list
    let ended = get_as(&s.app, uri, Some(&b("bob"))).await.json();
    assert_eq!(ended["state"], "ended");
    assert_eq!(ended["outcome"], "cancelled");
    assert_eq!(
        get_as(&s.app, uri, Some(&b("carol"))).await.status,
        StatusCode::NOT_FOUND
    );
    let list = get_as(&s.app, "/api/v1/server/queries", Some(&b("alice")))
        .await
        .json();
    assert_eq!(list, serde_json::json!([]));
    assert_eq!(
        delete_as(&s.app, uri, &b("bob")).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_query_that_did_not_ask_has_no_progress() {
    let s = server(400);
    let app = s.app.clone();
    let query = tokio::spawn(async move { ask(&app, "plain", SLOW, &[]).await });
    let uri = "/api/v1/server/queries/plain";
    let entry = loop {
        let r = get_as(&s.app, uri, Some(&b("bob"))).await;
        if r.status == StatusCode::OK {
            break r.json();
        }
        assert!(!query.is_finished());
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let mut fields: Vec<&str> = entry
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    fields.sort_unstable();
    // The whole query's figures and timeout are always there. The default memory limit
    // follows the host's memory.
    let limited = s.state.limits.query_memory_bytes;
    assert_eq!(entry["memoryLimitBytes"].as_u64(), limited);
    fields.retain(|field| *field != "memoryLimitBytes");
    assert_eq!(
        fields,
        [
            "branch",
            "dataset",
            "elapsedMs",
            "id",
            "memoryBytes",
            "phase",
            "principal",
            "registration",
            "rowsEmitted",
            "startedAt",
            "state",
            "timeoutMs"
        ]
    );
    let auth = b("bob");
    let headers = [
        ("authorization", auth.as_str()),
        ("accept", "text/event-stream"),
    ];
    let r = call(&s.app, "GET", uri, &headers, "").await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["code"], "no-progress");
    assert_eq!(query.await.unwrap().status, StatusCode::OK);
    // it is not kept
    assert_eq!(
        get_as(&s.app, uri, Some(&b("bob"))).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_end_is_told() {
    let s = server(400);
    let watch = [("sparkles-progress", "true")];
    let ends = async |id: &str| {
        let events = events(&s.app, id, "bob").await;
        events.last().unwrap().1.clone()
    };
    // a timeout
    let auth = b("bob");
    let r = call(
        &s.app,
        "POST",
        "/wiki/sparql?timeout=0.1",
        &[
            ("authorization", auth.as_str()),
            ("x-request-id", "late"),
            ("content-type", "application/sparql-query"),
            watch[0],
        ],
        &format!("{SLOW} ORDER BY ?o"),
    )
    .await;
    assert_ne!(r.status, StatusCode::OK);
    assert_eq!(ends("late").await["outcome"], "timeout");
    // a query that does not parse is never planned
    let r = ask(&s.app, "broken", "SELECT * {", &watch).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = get_as(&s.app, "/api/v1/server/queries/broken", Some(&b("bob"))).await;
    if r.status == StatusCode::OK {
        assert_eq!(r.json()["outcome"], "error");
        assert!(r.json().get("plan").is_none());
    }
    // ASK and CONSTRUCT
    let r = ask(&s.app, "ask", "ASK { ?s <urn:n> 7 }", &watch).await;
    assert_eq!(r.json()["boolean"], true);
    assert_eq!(ends("ask").await["outcome"], "ok");
    let r = ask(
        &s.app,
        "graph",
        "CONSTRUCT { ?s <urn:m> ?o } WHERE { ?s <urn:n> ?o }",
        &[("sparkles-progress", "true"), ("accept", "text/turtle")],
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let end = ends("graph").await;
    assert_eq!(end["outcome"], "ok");
    assert_eq!(end["nodes"][0]["rows"], 400);
    // a value that is neither true nor false
    let r = ask(&s.app, "odd", "ASK {}", &[("sparkles-progress", "yes")]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

/// The policy with dan, who reads all of `wiki` or only the graph `urn:g`.
fn with_dan(narrow: bool) -> Fixture {
    let grants = if narrow {
        "[[users.grants]]\ndataset = \"wiki\"\nlevel = \"read\"\ngraphs = [\"urn:g\"]\n"
    } else {
        "datasets = { wiki = \"read\" }\n"
    };
    let password = hash_password_with("dan-pw", 8, 1, 1).unwrap();
    Fixture {
        extra: format!("[[users]]\nname = \"dan\"\npassword = \"{password}\"\n{grants}"),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_narrowed_caller_does_not_read_plans_of_wider_queries() {
    let s = filled(build(with_dan(false)), 2000);
    let watch = [("sparkles-progress", "true")];
    let dan = b("dan");
    let small = "SELECT ?s { ?s <urn:n> 7 }";
    let r = ask_as(&s.app, "dan", "before", small, &watch).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get_as(&s.app, "/api/v1/server/queries/before", Some(&dan)).await;
    assert_eq!(r.json()["outcome"], "ok", "{}", r.text());

    let app = s.app.clone();
    let query = tokio::spawn(async move {
        ask_as(&app, "dan", "wide", SLOW, &[("sparkles-progress", "true")]).await
    });
    let uri = "/api/v1/server/queries/wide";
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let r = get_as(&s.app, uri, Some(&dan)).await;
        if r.status == StatusCode::OK && r.json()["plan"].is_object() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{}", r.text());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let app = s.app.clone();
    let stream = tokio::spawn(async move { events(&app, "wide", "dan").await });
    tokio::time::sleep(Duration::from_millis(100)).await;

    s.write_config(&with_dan(true));
    s.auth().reload().unwrap();

    // the open stream ends without another count
    let events = stream.await.unwrap();
    let (name, last) = events.last().unwrap();
    assert_eq!(name, "error", "{last:#}");
    assert_eq!(last["code"], "access-changed");
    // the query is still dan's to see and cancel, without its plan and counts
    let entry = get_as(&s.app, uri, Some(&dan)).await;
    assert_eq!(entry.status, StatusCode::OK, "{}", entry.text());
    let entry = entry.json();
    assert_eq!(entry["state"], "running");
    for field in ["plan", "nodes", "hotspots", "rowsSent"] {
        assert!(entry.get(field).is_none(), "{field} in {entry:#}");
    }
    let headers = [
        ("authorization", dan.as_str()),
        ("accept", "text/event-stream"),
    ];
    let r = call(&s.app, "GET", uri, &headers, "").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.json()["code"], "access-changed");
    let admin = b("alice");
    assert!(get_as(&s.app, uri, Some(&admin)).await.json()["plan"].is_object());
    assert_eq!(
        delete_as(&s.app, uri, &dan).await.status,
        StatusCode::ACCEPTED
    );
    query.await.unwrap();

    // neither query's end is dan's to read, and both are an administrator's
    for id in ["before", "wide"] {
        let uri = format!("/api/v1/server/queries/{id}");
        let r = get_as(&s.app, &uri, Some(&dan)).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{id}: {}", r.text());
        let r = get_as(&s.app, &uri, Some(&admin)).await;
        assert!(r.json()["plan"].is_object(), "{id}: {}", r.text());
    }
    // a query of the narrowed view is
    let r = ask_as(&s.app, "dan", "after", small, &watch).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = get_as(&s.app, "/api/v1/server/queries/after", Some(&dan)).await;
    assert_eq!(r.json()["outcome"], "ok", "{}", r.text());
    assert!(r.json()["plan"].is_object());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_response_is_the_outcome() {
    fn limited(
        dir: &std::path::Path,
        config: &std::path::Path,
        f: &Fixture,
    ) -> (Arc<AppState>, Router) {
        auth_test_support::open_state_with(
            dir,
            config,
            f,
            |d| auth_test_support::default_app_state(d, StoreOptions::default()),
            // less than any answer takes
            |st, _| st.limits.max_result_bytes = Some(16),
            router,
        )
    }
    let s = filled(AuthServer::build(Fixture::default(), limited), 400);
    let all = "SELECT * { ?s <urn:n> ?o }";
    for (id, query, uri) in [
        ("select", all, "/wiki/sparql"),
        ("streamed", all, "/wiki/sparql?execution=streaming"),
        // an ASK has ended when its answer is written
        ("ask", "ASK { ?s <urn:n> 7 }", "/wiki/sparql"),
    ] {
        let auth = b("bob");
        let headers = [
            ("authorization", auth.as_str()),
            ("x-request-id", id),
            ("content-type", "application/sparql-query"),
            ("accept", "application/sparql-results+json"),
            ("sparkles-progress", "true"),
        ];
        call(&s.app, "POST", uri, &headers, query).await;
        let events = events(&s.app, id, "bob").await;
        let (name, end) = events.last().unwrap();
        assert_eq!(name, "end");
        assert_eq!(end["outcome"], "budget", "{id}: {end:#}");
    }
}

#[tokio::test]
async fn provenance_has_no_progress() {
    let s = server(10);
    let auth = b("bob");
    let headers = [
        ("authorization", auth.as_str()),
        ("x-request-id", "why"),
        ("content-type", "application/sparql-query"),
        ("accept", "application/sparql-results+json"),
        ("sparkles-progress", "true"),
    ];
    let query = "SELECT ?s { ?s <urn:n> 7 }";
    let uri = "/wiki/sparql?provenance=why";
    let r = call(&s.app, "POST", uri, &headers, query).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.text().contains("Sparkles-Progress"), "{}", r.text());
    // it was never registered
    let r = get_as(&s.app, "/api/v1/server/queries/why", Some(&auth)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // without the header it answers
    let r = call(&s.app, "POST", uri, &headers[..4], query).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}
