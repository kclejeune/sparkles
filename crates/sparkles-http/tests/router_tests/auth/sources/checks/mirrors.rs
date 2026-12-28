//! Mirrors, their promotions, and retired versions.

use super::*;
use sparkles_runtime::resources::mirror;
use std::sync::atomic::Ordering;

const GRAPH: &str = "urn:mirror";

/// `open` with the versions 1 and 2, which `carol` may change. She administers `wiki-db`.
async fn versions(origin: &Origin, first: &str, second: &str) -> AuthServer {
    versions_with("", origin, first, second).await
}

/// [`versions`] with more access policy.
async fn versions_with(extra: &str, origin: &Origin, first: &str, second: &str) -> AuthServer {
    let s = persistent(extra);
    origin.serve("/1.nt", file("\"one\"", first));
    origin.serve("/2.nt", file("\"two\"", second));
    add(&s, source_of("open", &origin.at("/1.nt"), first)).await;
    let next = json!({"version": "2", "distributions": [
        {"url": origin.at("/2.nt"), "sha256": sha256(second)}]});
    let uri = "/api/v1/server/catalog/resources/open/versions";
    let r = send(&s, "alice", "POST", uri, Some(&next)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    grant(
        &s,
        &[
            ("user:carol", "open", "read-write"),
            ("user:bob", "open", "read-write"),
        ],
    )
    .await;
    s
}

fn target(dataset: &str, graph: &str) -> J {
    json!({"dataset": dataset, "graph": graph})
}

async fn mirrored(s: &AuthServer, user: &str, version: &str, to: &J) -> R {
    let uri = format!("/api/v1/server/catalog/resources/open/versions/{version}/mirror");
    send(s, user, "POST", &uri, Some(to)).await
}

/// The bindings of `open`, as the graph, the version and whether it is a mirror.
async fn bindings(s: &AuthServer) -> Vec<(String, String, bool)> {
    let r = send(
        s,
        "carol",
        "GET",
        "/api/v1/server/catalog/resources/open/usage",
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let text = |j: &J| j.as_str().unwrap().to_owned();
    r.json()["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (text(&b["graph"]), text(&b["version"]), b["mirror"] == true))
        .collect()
}

fn holds(version: &str) -> Vec<(String, String, bool)> {
    vec![(GRAPH.into(), version.into(), true)]
}

async fn update(s: &AuthServer, query: &str) -> R {
    let carol = b("carol");
    let headers = [
        ("authorization", carol.as_str()),
        ("content-type", "application/sparql-update"),
    ];
    call(&s.app, "POST", "/wiki-db/update", &headers, query).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_promotion_changes_a_mirror_and_repeating_it_commits_nothing() {
    let origin = Origin::new().await;
    let s = versions(&origin, TRIPLE, &triples(0..3)).await;
    let to = target("wiki-db", GRAPH);
    let first = mirrored(&s, "carol", "1", &to).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    assert_eq!(first.json()["changed"], true);
    assert_eq!(bindings(&s).await, holds("1"));

    let before = head(&s.state, "wiki-db");
    let again = mirrored(&s, "carol", "1", &to).await;
    assert_eq!(again.json()["changed"], false, "{}", again.text());
    assert_eq!(again.json()["commit"], first.json()["commit"]);
    assert_eq!(head(&s.state, "wiki-db"), before);

    let write = format!("INSERT DATA {{ GRAPH <{GRAPH}> {{ <urn:x> <urn:p> 1 }} }}");
    let refused = update(&s, &write).await;
    assert_eq!(
        refused.json()["code"],
        "profile-managed-graph",
        "{}",
        refused.text()
    );
    let load = json!({"format": 1, "kind": "recipe", "inputs": [
        {"source": {"resource": "open", "version": "2"}, "graph": GRAPH}]});
    let uri = "/api/v1/datasets/wiki-db/catalog/load";
    let refused = send(&s, "carol", "POST", uri, Some(&load)).await;
    assert_eq!(
        refused.json()["code"],
        "profile-managed-graph",
        "{}",
        refused.text()
    );
    assert_eq!(head(&s.state, "wiki-db"), before);
    let other = "INSERT DATA { GRAPH <urn:own> { <urn:x> <urn:p> 1 } }";
    let r = update(&s, other).await;
    assert!(r.status.is_success(), "{}", r.text());

    let second = mirrored(&s, "carol", "2", &to).await;
    assert_eq!(second.json()["changed"], true, "{}", second.text());
    assert_eq!(bindings(&s).await, holds("2"));
    let s = s.restart();
    assert_eq!(bindings(&s).await, holds("2"));
    let refused = update(&s, &write).await;
    assert_eq!(refused.json()["code"], "profile-managed-graph");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mirror_needs_an_empty_graph_and_an_administrator_of_its_dataset() {
    let origin = Origin::new().await;
    let s = versions(&origin, TRIPLE, &triples(0..3)).await;
    let r = update(&s, "INSERT DATA { GRAPH <urn:own> { <urn:x> <urn:p> 1 } }").await;
    assert!(r.status.is_success(), "{}", r.text());
    let taken = mirrored(&s, "carol", "1", &target("wiki-db", "urn:own")).await;
    assert_eq!(
        taken.json()["code"],
        "mirror-graph-in-use",
        "{}",
        taken.text()
    );
    let r = mirrored(&s, "carol", "1", &target("wiki-db", GRAPH)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let moved = mirrored(&s, "carol", "1", &target("wiki-db", "urn:other")).await;
    assert_eq!(moved.json()["code"], "mirror-exists", "{}", moved.text());

    // bob writes `wiki` without administering it, and `secret` is not granted to him
    let a = mirrored(&s, "bob", "1", &target("wiki", GRAPH)).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text());
    let b = mirrored(&s, "bob", "1", &target("secret", GRAPH)).await;
    let c = mirrored(&s, "bob", "1", &target("nowhere", GRAPH)).await;
    assert_eq!(masked(&b, "secret"), masked(&c, "nowhere"));
}

/// Let the background worker look for runs until one that a restart interrupted is due,
/// which is about a second after the first look.
async fn background(s: &AuthServer) {
    for _ in 0..40 {
        mirror::tick(&s.state, &tokio::runtime::Handle::current());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Start a promotion of version 2 whose origin stops after the first block.
async fn stalled(s: &AuthServer, origin: &Origin, body: &str) -> J {
    let stalled = Served {
        stall: true,
        ..file("\"two\"", body)
    };
    origin.serve("/2.nt", stalled);
    let uri = "/api/v1/server/catalog/resources/open/versions/2/mirror?async=true";
    let r = send(s, "carol", "POST", uri, Some(&target("wiki-db", GRAPH))).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json();
    assert_eq!(task["kind"], "source-mirror");
    assert_eq!(task["dataset"], "wiki-db");
    until(s, "carol", &task, |t| {
        t["detail"]["progress"]["receivedBytes"].as_u64() >= Some(BLOCK as u64)
    })
    .await;
    task
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_during_a_promotion_keeps_the_old_snapshot_until_the_new_one() {
    let origin = Origin::new().await;
    let body = triples(0..5_000);
    let s = versions(&origin, TRIPLE, &body).await;
    let r = mirrored(&s, "carol", "1", &target("wiki-db", GRAPH)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let task = stalled(&s, &origin, &body).await;
    s.state.resources.stop.store(true, Ordering::Relaxed);
    let stopped = until(&s, "carol", &task, ended).await;
    assert_ne!(stopped["state"], "done", "{stopped}");
    // the task's thread lets go of the dataset
    tokio::time::sleep(Duration::from_millis(300)).await;

    let s = s.restart();
    assert_eq!(bindings(&s).await, holds("1"));
    origin.requests();
    let mut now = Vec::new();
    for _ in 0..2_000 {
        // the interrupted run waits before its next attempt
        mirror::tick(&s.state, &tokio::runtime::Handle::current());
        now = bindings(&s).await;
        if now == holds("2") {
            break;
        }
        assert_eq!(now, holds("1"));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(now, holds("2"));
    let requests = origin.requests();
    assert!(
        requests
            .iter()
            .any(|r| r.starts_with(&format!("/2.nt bytes={BLOCK}-"))),
        "{requests:?}"
    );
    // Running it again finds the commit, also while the resumed run has not recorded its
    // end. The loop above stops at the commit, so the request often joins that run.
    let r = mirrored(&s, "carol", "2", &target("wiki-db", GRAPH)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["changed"], false, "{}", r.text());
    let usage = send(
        &s,
        "carol",
        "GET",
        "/api/v1/server/catalog/resources/open/usage",
        None,
    )
    .await;
    assert_eq!(r.json()["commit"], usage.json()["bindings"][0]["commit"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_promotion_ends_its_run_and_keeps_the_mirror() {
    let origin = Origin::new().await;
    let body = triples(0..5_000);
    let s = versions(&origin, TRIPLE, &body).await;
    let r = mirrored(&s, "carol", "1", &target("wiki-db", GRAPH)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let task = stalled(&s, &origin, &body).await;
    let uri = format!("/api/v1/server/tasks/{}", task["id"].as_str().unwrap());
    send(&s, "carol", "POST", &format!("{uri}/cancel"), None).await;
    let cancelled = until(&s, "carol", &task, ended).await;
    assert_eq!(cancelled["state"], "cancelled", "{cancelled}");
    assert_eq!(bindings(&s).await, holds("1"));

    // no run is left for the background worker
    origin.requests();
    background(&s).await;
    assert!(origin.requests().is_empty());
    let r = mirrored(&s, "carol", "2", &target("wiki-db", GRAPH)).await;
    assert_eq!(r.json()["changed"], true, "{}", r.text());
}

async fn pinned(s: &AuthServer) -> J {
    let r = send(
        s,
        "alice",
        "GET",
        "/api/v1/server/catalog/sources/storage",
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["store"]["pinnedObjects"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retired_version_keeps_its_provenance_and_is_pinned_until_nothing_uses_it() {
    let origin = Origin::new().await;
    let s = versions(&origin, TRIPLE, &triples(0..3)).await;
    let load = |version: &str| {
        json!({"format": 1, "kind": "recipe", "inputs": [
            {"source": {"resource": "open", "version": version}, "graph": "urn:g"}]})
    };
    let route = "/api/v1/datasets/wiki-db/catalog/load";
    let r = send(&s, "carol", "POST", route, Some(&load("1"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let commit = r.json()["receipt"]["commit"]["seq"].clone();
    assert_eq!(pinned(&s).await, 0);

    let retire = "/api/v1/server/catalog/resources/open/versions/1/retire";
    let r = send(&s, "carol", "POST", retire, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["versions"][0]["retired"]["by"], "user:carol");
    let again = send(&s, "carol", "POST", retire, None).await;
    assert_eq!(again.json(), r.json());
    let catalog = std::fs::read_to_string(s.dir.path().join("resources.json")).unwrap();
    assert_eq!(serde_json::from_str::<J>(&catalog).unwrap()["format"], 4);
    // the graph still depends on the retained file
    assert_eq!(pinned(&s).await, 1);

    for (uri, body) in [
        (route, load("1")),
        ("/api/v1/server/catalog/sources/plan", load("1")),
        (
            "/api/v1/server/catalog/resources/open/versions/1/fetch",
            J::Null,
        ),
        (
            "/api/v1/server/catalog/resources/open/versions/1/mirror",
            target("wiki-db", GRAPH),
        ),
    ] {
        let r = send(&s, "carol", "POST", uri, Some(&body)).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{uri}: {}", r.text());
        assert_eq!(r.json()["code"], "version-retired", "{uri}");
    }
    // its provenance stays, and an earlier load can be repeated
    let manifest = format!("/api/v1/datasets/wiki-db/catalog/manifests/{commit}");
    let r = send(&s, "carol", "GET", &manifest, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(&s, "carol", "POST", &format!("{manifest}/reload"), None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    let s = s.restart();
    assert_eq!(pinned(&s).await, 1);
    // the last graph moves on
    let r = send(&s, "carol", "POST", route, Some(&load("2"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(pinned(&s).await, 0);

    // a mirror pins the version that it holds
    let r = mirrored(&s, "carol", "2", &target("wiki-db", GRAPH)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(pinned(&s).await, 1);
}

#[tokio::test]
async fn a_catalog_with_a_retired_version_needs_format_4() {
    let s = auth_server();
    add(&s, source("open", "https://origin.example/a.nt")).await;
    let r = send(
        &s,
        "alice",
        "POST",
        "/api/v1/server/catalog/resources/open/versions/1/retire",
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let path = s.dir.path().join("resources.json");
    let mut catalog: J = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    catalog["format"] = json!(3);
    let older = catalog.to_string();
    std::fs::write(&path, &older).unwrap();
    let s = s.restart();
    let r = send(
        &s,
        "alice",
        "GET",
        "/api/v1/server/catalog/resources/open",
        None,
    )
    .await;
    assert_eq!(r.json()["code"], "catalog-unreadable", "{}", r.text());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), older);
}

/// Stop the server during the promotion of version 2 and start it again.
async fn interrupted(s: AuthServer, origin: &Origin, body: &str) -> AuthServer {
    let task = stalled(&s, origin, body).await;
    s.state.resources.stop.store(true, Ordering::Relaxed);
    until(&s, "carol", &task, ended).await;
    // the task's thread lets go of the dataset
    tokio::time::sleep(Duration::from_millis(300)).await;
    let s = s.restart();
    origin.requests();
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_for_the_held_version_ends_an_older_promotion() {
    let origin = Origin::new().await;
    let body = triples(0..5_000);
    let s = versions(&origin, TRIPLE, &body).await;
    let to = target("wiki-db", GRAPH);
    let r = mirrored(&s, "carol", "1", &to).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let s = interrupted(s, &origin, &body).await;
    let r = mirrored(&s, "carol", "1", &to).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["changed"], false);
    // the promotion that the earlier process left does not come back
    background(&s).await;
    assert!(origin.requests().is_empty());
    assert_eq!(bindings(&s).await, holds("1"));
}

/// Remove a version of `open` and add it again with the file at `path`.
async fn replaced(s: &AuthServer, origin: &Origin, version: &str, path: &'static str, body: &str) {
    origin.serve(path, file(&format!("\"{path}\""), body));
    let uri = format!("/api/v1/server/catalog/resources/open/versions/{version}");
    let r = send(s, "carol", "DELETE", &uri, None).await;
    assert!(r.status.is_success(), "{}", r.text());
    let new = json!({"version": version, "distributions": [
        {"url": origin.at(path), "sha256": sha256(body)}]});
    let uri = "/api/v1/server/catalog/resources/open/versions";
    let r = send(s, "carol", "POST", uri, Some(&new)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_that_names_other_files_is_another_promotion() {
    let origin = Origin::new().await;
    let body = triples(0..5_000);
    let s = versions(&origin, TRIPLE, &body).await;
    let to = target("wiki-db", GRAPH);
    let r = mirrored(&s, "carol", "1", &to).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let new = triples(0..3);
    replaced(&s, &origin, "1", "/3.nt", &new).await;
    let r = mirrored(&s, "carol", "1", &to).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["changed"], true);
    let usage = send(
        &s,
        "carol",
        "GET",
        "/api/v1/server/catalog/resources/open/usage",
        None,
    )
    .await;
    assert_eq!(usage.json()["bindings"][0]["sha256"], sha256(&new));

    // a promotion that continues after a restart takes only the files it was asked for
    let s = interrupted(s, &origin, &body).await;
    replaced(&s, &origin, "2", "/4.nt", &triples(0..4)).await;
    background(&s).await;
    assert!(origin.requests().is_empty());
    assert_eq!(bindings(&s).await, holds("1"));
    let r = mirrored(&s, "carol", "2", &to).await;
    assert_eq!(r.json()["changed"], true, "{}", r.text());
    assert_eq!(bindings(&s).await, holds("2"));
}

/// A server whose store holds `BYTES`. `carol` administers its dataset `wiki-db`.
fn bounded<const BYTES: u64>() -> AuthServer {
    let s = AuthServer::build(Fixture::default(), |d, c, f| {
        configured(d, c, f, |st, _| {
            st.source_store.source_store_bytes = BYTES;
        })
    });
    s.state.attach("wiki-db", DbType::Persistent, None).unwrap();
    s
}

/// About half of the size of `triples` is incompressible, so 2,000 of them store between
/// 125 and 200 KB.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_that_does_not_fit_evicts_none_of_its_own_files() {
    let s = bounded::<250_000>();
    let origin = Origin::new().await;
    let (a, b) = (triples(0..2_000), triples(2_000..4_000));
    origin.serve("/1.nt", file("\"a\"", &a));
    origin.serve("/2.nt", file("\"b\"", &b));
    let mut two = source("open", &origin.at("/1.nt"));
    two["versions"][0]["distributions"] = json!([
        {"url": origin.at("/1.nt"), "sha256": sha256(&a)},
        {"url": origin.at("/2.nt"), "sha256": sha256(&b)}]);
    add(&s, two).await;
    grant(&s, &[("user:carol", "open", "read-write")]).await;
    let r = mirrored(&s, "carol", "1", &target("wiki-db", GRAPH)).await;
    assert_eq!(r.status, StatusCode::INSUFFICIENT_STORAGE, "{}", r.text());
    assert_eq!(r.json()["code"], "source-quota");
    assert!(bindings(&s).await.is_empty());
    // an ordinary load keeps no file, so the second one replaces the first
    let uri = "/api/v1/datasets/wiki-db/catalog/load";
    let r = send(&s, "carol", "POST", uri, Some(&recipe("open"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transfer_does_not_evict_what_a_mirror_got_meanwhile() {
    // the big file fits alone and not beside the mirror
    let s = bounded::<500_000>();
    let origin = Origin::new().await;
    let (kept, big) = (triples(0..4_000), triples(4_000..9_000));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let held = Served {
        gate: Some(gate.clone()),
        ..file("\"big\"", &big)
    };
    origin.serve("/1.nt", file("\"kept\"", &kept));
    origin.serve("/big.nt", held);
    add(&s, source_of("open", &origin.at("/1.nt"), &kept)).await;
    add(&s, source_of("big", &origin.at("/big.nt"), &big)).await;
    grant(&s, &[("user:carol", "*", "read-write")]).await;
    let uri = "/api/v1/datasets/wiki-db/catalog/load?async=true";
    let r = send(&s, "carol", "POST", uri, Some(&recipe("big"))).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json();
    until(&s, "carol", &task, |t| {
        t["detail"]["progress"]["receivedBytes"].as_u64() >= Some(BLOCK as u64)
    })
    .await;
    let r = mirrored(&s, "carol", "1", &target("wiki-db", GRAPH)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    gate.add_permits(100);
    let end = until(&s, "carol", &task, ended).await;
    assert_eq!(end["state"], "failed", "{end}");
    assert_eq!(pinned(&s).await, 1);
    let usage = send(
        &s,
        "carol",
        "GET",
        "/api/v1/server/catalog/resources/open/usage",
        None,
    )
    .await;
    assert!(usage.json()["storedBytes"].as_u64() > Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_needs_the_source_roles_of_its_requester_when_it_publishes() {
    let origin = Origin::new().await;
    let body = triples(0..5_000);
    let s = versions_with(&curator(true), &origin, TRIPLE, &body).await;
    let grants = [
        ("role:curators", "open", "read-write"),
        ("user:carol", "open", "read-only"),
    ];
    grant(&s, &grants).await;
    let to = target("wiki-db", GRAPH);
    let r = mirrored(&s, "dan", "1", &to).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let held = Served {
        gate: Some(gate.clone()),
        ..file("\"two\"", &body)
    };
    origin.serve("/2.nt", held);
    let uri = "/api/v1/server/catalog/resources/open/versions/2/mirror?async=true";
    let r = send(&s, "dan", "POST", uri, Some(&to)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json();
    until(&s, "alice", &task, |t| {
        t["detail"]["progress"]["receivedBytes"].as_u64() >= Some(BLOCK as u64)
    })
    .await;
    // dan still administers the dataset
    s.write_config(&Fixture {
        extra: curator(false),
        ..Default::default()
    });
    s.auth().reload().unwrap();
    gate.add_permits(100);
    let end = until(&s, "alice", &task, ended).await;
    assert_eq!(end["state"], "failed", "{end}");
    assert_eq!(bindings(&s).await, holds("1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mirror_of_an_empty_version_is_held_and_pinned() {
    let origin = Origin::new().await;
    let s = versions(&origin, "# nothing\n", TRIPLE).await;
    let to = target("wiki-db", GRAPH);
    let first = mirrored(&s, "carol", "1", &to).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    assert_eq!(first.json()["changed"], true);
    let s = s.restart();
    let before = head(&s.state, "wiki-db");
    let again = mirrored(&s, "carol", "1", &to).await;
    assert_eq!(again.json()["changed"], false, "{}", again.text());
    assert_eq!(again.json()["commit"], first.json()["commit"]);
    assert_eq!(head(&s.state, "wiki-db"), before);
    assert_eq!(pinned(&s).await, 1);
    assert_eq!(bindings(&s).await, holds("1"));
    // no request moves it to another graph, although its graph has no triples
    let moved = mirrored(&s, "carol", "2", &target("wiki-db", "urn:other")).await;
    assert_eq!(moved.json()["code"], "mirror-exists", "{}", moved.text());
    assert_eq!(pinned(&s).await, 1);
    assert_eq!(bindings(&s).await, holds("1"));
    // it moves on like any other
    let r = mirrored(&s, "carol", "2", &to).await;
    assert_eq!(r.json()["changed"], true, "{}", r.text());
    let r = mirrored(&s, "carol", "1", &to).await;
    assert_eq!(r.json()["changed"], true, "{}", r.text());
    assert_eq!(bindings(&s).await, holds("1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ordinary_load_before_the_mirror_is_no_promotion() {
    let origin = Origin::new().await;
    let s = versions(&origin, TRIPLE, &triples(0..3)).await;
    let load = json!({"format": 1, "kind": "recipe", "inputs": [
        {"source": {"resource": "open", "version": "1"}, "graph": GRAPH}]});
    let r = send(
        &s,
        "carol",
        "POST",
        "/api/v1/datasets/wiki-db/catalog/load",
        Some(&load),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = update(&s, &format!("CLEAR GRAPH <{GRAPH}>")).await;
    assert!(r.status.is_success(), "{}", r.text());
    // the graph is empty, and its newest manifest names the version
    let r = mirrored(&s, "carol", "1", &target("wiki-db", GRAPH)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["changed"], true);
    assert_eq!(bindings(&s).await, holds("1"));
}
