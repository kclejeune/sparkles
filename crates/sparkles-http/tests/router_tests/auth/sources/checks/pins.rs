//! Source registries, the size probe and pins on first use.

use super::*;

const REGISTRIES: &str = "/api/v1/server/catalog/registries";
const HARVEST: &str = "/api/v1/server/catalog/sources/harvest";
const PROBE: &str = "/api/v1/server/catalog/sources/probe";
const RECORD: &str = "/api/v1/server/catalog/resources/open";
const PIN: &str = "/api/v1/server/catalog/resources/open/versions/1/pin";

/// Registers `open` with files that have no digest, which bob may change.
async fn unpinned(s: &AuthServer, files: J) {
    let mut body = source("open", "https://origin.example/a.nt");
    body["versions"][0]["distributions"] = files;
    add(s, body).await;
    grant(
        s,
        &[
            ("user:bob", "open", "read-write"),
            ("user:carol", "open", "read-only"),
        ],
    )
    .await;
}

/// A server whose restart reads the runtime settings back.
fn with_settings() -> AuthServer {
    AuthServer::build(Fixture::default(), |d, c, f| {
        configured(d, c, f, |st, _| {
            let args = Default::default();
            sparkles_runtime::settings::server::start(st, None, &args).unwrap();
        })
    })
}

async fn files_of(s: &AuthServer) -> J {
    let r = send(s, "bob", "GET", RECORD, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["versions"][0]["distributions"].clone()
}

async fn patch(s: &AuthServer, kind: &str, body: J) -> R {
    let uri = format!("/api/v1/server/settings/{kind}");
    send(s, "alice", "PATCH", &uri, Some(&body)).await
}

fn refusal(r: &R) -> (StatusCode, String) {
    (
        r.status,
        r.json()["code"].as_str().unwrap_or_default().into(),
    )
}

/// The answer is what the OpenAPI document says that `POST path` answers.
fn conforms(path: &str, r: &R) {
    let doc = sparkles_runtime::openapi::build("0.0.0");
    let status = r.status.as_u16().to_string();
    let declared = &doc["paths"][path]["post"]["responses"][&status];
    let name = |v: &J| v["$ref"].as_str()?.rsplit('/').next().map(str::to_owned);
    let declared = match name(declared) {
        Some(shared) => &doc["components"]["responses"][shared],
        None => declared,
    };
    let schema = &declared["content"]["application/json"]["schema"];
    assert!(schema.is_object(), "POST {path} declares no {status}");
    let wrong = sparkles_openapi::mismatch(&doc, schema, &r.json(), "$");
    assert_eq!(wrong, None, "POST {path} {status}: {}", r.text());
}

const PIN_ROUTE: &str = "/api/v1/server/catalog/resources/{id}/versions/{version}/pin";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pin_on_first_use_binds_every_later_load() {
    let s = auth_server();
    let origin = Origin::new().await;
    origin.serve("/a.nt", file("\"one\"", TRIPLE));
    let pinned = "https://origin.example/pinned.nt";
    unpinned(
        &s,
        json!([
            {"url": origin.at("/a.nt"), "mediaType": "application/n-triples"},
            {"url": pinned, "sha256": sha256("else")},
        ]),
    )
    .await;
    let load = "/api/v1/datasets/wiki/catalog/load";
    // a load never pins a file by itself
    let mut only = recipe("open");
    only["inputs"][0]["files"] = json!("a.nt");
    let r = send(&s, "bob", "POST", load, Some(&only)).await;
    assert!(r.status.is_client_error(), "{}", r.text());
    assert!(origin.requests().is_empty());
    let r = send(&s, "carol", "POST", PIN, None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());

    let etag = send(&s, "bob", "GET", RECORD, None).await.header("etag");
    let r = send(&s, "bob", "POST", PIN, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let expected = json!({
        "url": origin.at("/a.nt"), "mediaType": "application/n-triples",
        "byteSize": TRIPLE.len(), "sha256": sha256(TRIPLE)});
    assert_eq!(r.json()["files"], json!([expected]));
    conforms(PIN_ROUTE, &r);
    assert_eq!(
        files_of(&s).await,
        json!([expected, {"url": pinned, "sha256": sha256("else")}])
    );
    let now = send(&s, "bob", "GET", RECORD, None).await.header("etag");
    assert_ne!(etag, now);

    // the store has the file, and a second request has nothing left to pin
    origin.requests();
    origin.serve("/a.nt", file("\"two\"", &triples(0..3)));
    let r = send(&s, "bob", "POST", load, Some(&only)).await;
    assert!(r.status.is_success(), "{}", r.text());
    let r = send(&s, "bob", "POST", PIN, None).await;
    assert_eq!(r.json()["files"], json!([]), "{}", r.text());
    assert!(origin.requests().is_empty());

    // without the store, the changed file does not pass for the pinned one
    std::fs::remove_dir_all(s.dir.path().join(".source-store")).unwrap();
    let s = s.restart();
    let r = send(&s, "bob", "POST", load, Some(&only)).await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.text());
    assert_eq!(files_of(&s).await[0], expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pin_runs_as_a_task() {
    let s = auth_server();
    let origin = Origin::new().await;
    origin.serve("/a.nt", file("\"one\"", TRIPLE));
    let file = json!({"url": origin.at("/a.nt"), "mediaType": "application/n-triples"});
    unpinned(&s, json!([file])).await;
    let r = send(&s, "bob", "POST", &format!("{PIN}?async=true"), None).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    conforms(PIN_ROUTE, &r);
    let done = until(&s, "bob", &r.json(), ended).await;
    let doc = sparkles_runtime::openapi::build("0.0.0");
    let schema = &doc["components"]["schemas"]["SourcePinTask"];
    assert_eq!(sparkles_openapi::mismatch(&doc, schema, &done, "$"), None);
    assert_eq!(done["state"], "done", "{done}");
    assert_eq!(done["kind"], "source-pin", "{done}");
    let pinned = &done["detail"]["result"]["files"][0];
    assert_eq!(pinned["sha256"], sha256(TRIPLE), "{done}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_file_pins_nothing() {
    let s = auth_server();
    let origin = Origin::new().await;
    origin.serve("/a.nt", file("\"one\"", TRIPLE));
    origin.serve("/b.nt", file("\"one\"", TRIPLE));
    let files = json!([
        {"url": origin.at("/a.nt")},
        {"url": origin.at("/b.nt"), "byteSize": TRIPLE.len() + 1},
    ]);
    unpinned(&s, files.clone()).await;
    let r = send(&s, "bob", "POST", PIN, None).await;
    let expected = (StatusCode::CONFLICT, "source-size-mismatch".to_owned());
    assert_eq!(refusal(&r), expected, "{}", r.text());
    assert_eq!(files_of(&s).await, files);
}

/// Answers every name with a loopback address, so that a test server has a public name.
struct Loopback;

impl sparkles::outbound::Resolver for Loopback {
    fn resolve(&self, _: &str) -> std::io::Result<Vec<std::net::IpAddr>> {
        Ok(vec![std::net::Ipv4Addr::LOCALHOST.into()])
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pin_needs_https_at_every_hop() {
    for allowed in [false, true] {
        // the server builder takes a function without captures
        let s = if allowed {
            AuthServer::build(Fixture::default(), |d, c, f| {
                configured(d, c, f, |st, _| {
                    st.outbound.resolver = Arc::new(Loopback);
                    st.source_store.source_insecure_promotion = vec!["open".into()];
                })
            })
        } else {
            AuthServer::build(Fixture::default(), |d, c, f| {
                configured(d, c, f, |st, _| st.outbound.resolver = Arc::new(Loopback))
            })
        };
        let origin = Origin::new().await;
        origin.serve("/a.nt", file("\"one\"", TRIPLE));
        let named = origin.at("/a.nt").replace("127.0.0.1", "files.test");
        origin.redirect("/hop.nt", &named);
        unpinned(&s, json!([{"url": origin.at("/hop.nt")}])).await;
        let r = send(&s, "bob", "POST", PIN, None).await;
        if allowed {
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            assert_eq!(files_of(&s).await[0]["sha256"], sha256(TRIPLE));
        } else {
            let expected = (StatusCode::BAD_GATEWAY, "source-insecure".to_owned());
            assert_eq!(refusal(&r), expected, "{}", r.text());
            assert_eq!(files_of(&s).await[0]["sha256"], J::Null);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_probe_reports_each_size_under_the_outbound_policy() {
    let s = auth_server();
    let origin = Origin::new().await;
    origin.serve("/a.nt", file("\"one\"", TRIPLE));
    unpinned(&s, json!([{"url": origin.at("/a.nt")}])).await;
    let urls = json!({"urls": [
        origin.at("/a.nt"),
        "http://169.254.169.254/latest",
        "file:///etc/passwd",
    ]});
    let r = send(&s, "carol", "POST", PROBE, Some(&urls)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = send(&s, "bob", "POST", PROBE, Some(&urls)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    conforms(PROBE, &r);
    let files = &r.json()["files"];
    assert_eq!(
        files[0],
        json!({"url": origin.at("/a.nt"), "byteSize": TRIPLE.len()})
    );
    for i in [1, 2] {
        assert_eq!(files[i]["byteSize"], J::Null, "{files}");
        assert!(files[i]["error"].is_string(), "{files}");
    }
    for urls in [vec![], vec!["https://a.example/"; 65]] {
        let r = send(&s, "bob", "POST", PROBE, Some(&json!({"urls": urls}))).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    }
}

fn entry<'a>(list: &'a J, name: &str) -> &'a J {
    let all = list["registries"].as_array().unwrap();
    all.iter().find(|r| r["name"] == name).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_administrator_mirrors_and_disables_registries() {
    let s = with_settings();
    unpinned(&s, json!([{"url": "https://origin.example/a.nt"}])).await;
    let origin = Origin::new().await;
    let document = json!({"ontologies": [
        {"id": "go", "title": "Gene Ontology", "ontology_purl": "https://origin.example/go.owl"}]});
    origin.serve("/obo.jsonld", file("\"one\"", &document.to_string()));
    // the operator's credential goes to the endpoint that it belongs to
    let mirror = origin.at("/obo.jsonld");
    let keys = s.dir.path().join(".source-credentials");
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::write(keys.join(format!("{}.bearer", sha256(&mirror))), "token").unwrap();

    let change = json!({"registries": {
        "obo-foundry": {"endpoint": mirror},
        "lov": {"enabled": false}}});
    let r = send(
        &s,
        "bob",
        "PATCH",
        "/api/v1/server/settings/registries",
        Some(&change),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = patch(&s, "registries", change).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    let all = send(&s, "alice", "GET", REGISTRIES, None).await.json();
    let obo = entry(&all, "obo-foundry");
    assert_eq!(obo["endpoint"], mirror.as_str());
    let public = "https://obofoundry.org/registry/ontologies.jsonld";
    assert_eq!(obo["defaultEndpoint"], public);
    assert_eq!(entry(&all, "lov")["enabled"], false);
    // a mirror can be an internal address
    let r = send(&s, "carol", "GET", REGISTRIES, None).await;
    assert!(!r.text().contains(&origin.url), "{}", r.text());
    let named = send(
        &s,
        "carol",
        "GET",
        "/api/v1/server/catalog/sources?registries=true",
        None,
    )
    .await
    .json();
    let names = named["registries"].as_array().unwrap();
    assert!(names.contains(&json!("core")) && !names.contains(&json!("lov")));

    let browse = |name: &str| json!({"registry": name, "query": "gene"});
    let r = send(&s, "bob", "POST", HARVEST, Some(&browse("obo-foundry"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["candidates"][0]["title"], "Gene Ontology");
    let r = send(&s, "bob", "POST", HARVEST, Some(&browse("lov"))).await;
    let expected = (StatusCode::CONFLICT, "registry-disabled".to_owned());
    assert_eq!(refusal(&r), expected, "{}", r.text());

    // a reset restores the public address, and a restart keeps the other change
    let uri = "/api/v1/server/settings/registries?field=registries.obo-foundry.endpoint";
    let r = send(&s, "alice", "DELETE", uri, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let s = s.restart();
    let all = send(&s, "alice", "GET", REGISTRIES, None).await.json();
    assert_eq!(entry(&all, "obo-foundry")["endpoint"], public);
    assert_eq!(entry(&all, "lov")["enabled"], false);

    for bad in [
        json!({"mine": {"endpoint": "https://a.example"}}),
        json!({"mine": {"kind": "zenodo", "endpoint": "https://u:p@a.example"}}),
        json!({"lov": {"kind": "zenodo"}}),
        json!({"mine": {"kind": "bundled"}}),
    ] {
        let r = patch(&s, "registries", json!({"registries": bad})).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.text());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_offline_server_browses_only_the_bundled_vocabularies() {
    let s = with_settings();
    let origin = Origin::new().await;
    origin.serve("/a.nt", file("\"one\"", TRIPLE));
    unpinned(&s, json!([{"url": origin.at("/a.nt")}])).await;
    let r = patch(&s, "outbound", json!({"disabled": true})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let list = send(&s, "bob", "GET", REGISTRIES, None).await.json();
    assert_eq!(list["offline"], true);

    let browse = |name: &str| json!({"registry": name, "query": "skos"});
    let r = send(&s, "bob", "POST", HARVEST, Some(&browse("core"))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let found = &r.json()["candidates"][0];
    assert_eq!(
        found["distributions"][0]["sha256"].as_str().unwrap().len(),
        64
    );

    let refused = (StatusCode::CONFLICT, "outbound-disabled".to_owned());
    let urls = json!({"urls": [origin.at("/a.nt")]});
    for (uri, body) in [
        (HARVEST, Some(browse("lov"))),
        (PROBE, Some(urls)),
        (PIN, None),
    ] {
        let r = send(&s, "bob", "POST", uri, body.as_ref()).await;
        assert_eq!(refusal(&r), refused, "{uri}: {}", r.text());
        conforms(if uri == PIN { PIN_ROUTE } else { uri }, &r);
        assert!(r.text().contains("offline mode"), "{}", r.text());
    }
    assert!(origin.requests().is_empty());

    // the switch survives a restart, and the next request after it is turned back works
    let s = s.restart();
    assert!(s.state.outbound.switches.offline());
    let uri = "/api/v1/server/settings/outbound?field=disabled";
    let r = send(&s, "alice", "DELETE", uri, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(&s, "bob", "POST", PIN, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

/// The answer of an offline server to a fetch and to a load of `open`.
async fn offline_reads(s: &AuthServer) -> [R; 2] {
    let fetch = format!("{RECORD}/versions/1/fetch");
    let load = "/api/v1/datasets/wiki/catalog/load";
    [
        send(s, "bob", "POST", &fetch, None).await,
        send(s, "bob", "POST", load, Some(&recipe("open"))).await,
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_offline_server_reads_the_files_that_its_store_holds() {
    let s = with_settings();
    let origin = Origin::new().await;
    origin.serve("/a.nt", file("\"one\"", TRIPLE));
    let url = origin.at("/a.nt");
    unpinned(&s, json!([{"url": url, "sha256": sha256(TRIPLE)}])).await;
    let fetch = format!("{RECORD}/versions/1/fetch");
    let r = send(&s, "bob", "POST", &fetch, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(!origin.requests().is_empty());

    let r = patch(&s, "outbound", json!({"disabled": true})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    for r in offline_reads(&s).await {
        assert!(r.status.is_success(), "{}", r.text());
    }
    let s = s.restart();
    assert!(s.state.outbound.switches.offline());
    for r in offline_reads(&s).await {
        assert!(r.status.is_success(), "{}", r.text());
    }

    // a file that the store lacks needs the origin
    std::fs::remove_dir_all(s.dir.path().join(".source-store")).unwrap();
    let s = s.restart();
    let refused = (StatusCode::CONFLICT, "outbound-disabled".to_owned());
    for r in offline_reads(&s).await {
        assert_eq!(refusal(&r), refused, "{}", r.text());
    }
    // so does a check of what upstream serves now
    let r = check(&s, "open").await;
    assert_eq!(refusal(&r), refused, "{}", r.text());
    assert!(origin.requests().is_empty());

    let r = patch(&s, "outbound", json!({"disabled": false})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    for r in offline_reads(&s).await {
        assert!(r.status.is_success(), "{}", r.text());
    }
}

/// Another write of the catalog can hold its lock after the download ended. A
/// cancellation that arrives during that wait leaves the version as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pin_that_is_cancelled_while_it_waits_for_the_catalog_changes_nothing() {
    let s = auth_server();
    let origin = Origin::new().await;
    let body = triples(0..5_000);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let held = Served {
        gate: Some(gate.clone()),
        ..file("\"one\"", &body)
    };
    // the `HEAD` request precedes the download
    origin.serve("/a.nt", file("\"one\"", &body));
    let files = json!([{"url": origin.at("/a.nt")}]);
    unpinned(&s, files.clone()).await;
    origin.files.lock().get_mut("/a.nt").unwrap().next = Some(Box::new(held));
    let r = send(&s, "bob", "POST", &format!("{PIN}?async=true"), None).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json();
    until(&s, "bob", &task, |t| {
        t["detail"]["progress"]["receivedBytes"].as_u64() >= Some(BLOCK as u64)
    })
    .await;

    let (locked, is_locked) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let state = s.state.clone();
    let writer = std::thread::spawn(move || {
        state
            .resources
            .update(|_| {
                locked.send(()).unwrap();
                let _ = released.recv_timeout(std::time::Duration::from_secs(20));
                Ok(())
            })
            .unwrap();
    });
    is_locked.recv().unwrap();
    gate.add_permits(100);
    let waiting = until(&s, "bob", &task, |t| t["phase"] == "publishing").await;
    assert_eq!(waiting["cancellable"], true, "{waiting}");
    // the phase precedes the wait for the lock by a few instructions
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let uri = format!("/api/v1/server/tasks/{}", task["id"].as_str().unwrap());
    let r = send(&s, "bob", "POST", &format!("{uri}/cancel"), None).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    release.send(()).unwrap();
    writer.join().unwrap();

    let ended = until(&s, "bob", &task, ended).await;
    assert_eq!(ended["state"], "cancelled", "{ended}");
    assert_eq!(files_of(&s).await, files);
}
