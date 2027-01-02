//! Checks of upstream, their schedules and fetches that only fill the store.

use super::*;

mod mirrors;
mod pins;

use sparkles_runtime::resources::monitor;
use std::collections::BTreeMap;

/// What an origin serves at one path.
#[derive(Clone, Default)]
struct Served {
    status: Option<&'static str>,
    headers: String,
    etag: String,
    body: String,
    /// Send only the first bytes of a whole answer and keep the connection open.
    stall: bool,
    /// Accept the request and never answer.
    silent: bool,
    /// Send the rest of a whole answer once this has a permit.
    gate: Option<Arc<tokio::sync::Semaphore>>,
    /// What the path serves after this answer.
    next: Option<Box<Served>>,
}

fn file(etag: &str, body: &str) -> Served {
    Served {
        etag: etag.into(),
        body: body.into(),
        ..Default::default()
    }
}

/// An origin whose files change, with the requests that it received.
#[derive(Clone)]
struct Origin {
    url: String,
    files: Arc<parking_lot::Mutex<BTreeMap<&'static str, Served>>>,
    seen: Arc<parking_lot::Mutex<Vec<String>>>,
}

impl Origin {
    async fn new() -> Origin {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = Origin {
            url: format!("http://{}", listener.local_addr().unwrap()),
            files: Arc::default(),
            seen: Arc::default(),
        };
        let served = origin.clone();
        tokio::spawn(async move {
            let mut open = Vec::new();
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                open.extend(served.answer(socket).await);
            }
        });
        origin
    }

    /// Answer one request, and return the socket when it has to stay open.
    async fn answer(&self, mut socket: tokio::net::TcpStream) -> Option<tokio::net::TcpStream> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.ok()?);
        }
        let request = String::from_utf8_lossy(&request).into_owned();
        let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
        let header = |name: &str| {
            request.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
        };
        let served = {
            let mut files = self.files.lock();
            let entry = files.get_mut(path.as_str())?;
            let served = entry.clone();
            if let Some(next) = entry.next.take() {
                *entry = *next;
            }
            served
        };
        let range = header("range").unwrap_or_default();
        self.seen.lock().push(format!("{path} {range}"));
        if served.silent {
            return Some(socket);
        }
        let from = range
            .strip_prefix("bytes=")
            .and_then(|r| r.split_once('-')?.0.parse::<usize>().ok());
        let total = served.body.len();
        let (status, body) = match (served.status, from) {
            (Some(status), _) => (status.to_owned(), served.body.as_str()),
            (None, _) if header("if-none-match") == Some(served.etag.as_str()) => {
                ("304 Not Modified".to_owned(), "")
            }
            (None, Some(n)) => (
                format!(
                    "206 Partial Content\r\nContent-Range: bytes {n}-{}/{total}",
                    total - 1
                ),
                &served.body[n..],
            ),
            (None, None) => ("200 OK".to_owned(), served.body.as_str()),
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nETag: {}\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n",
            served.etag,
            body.len(),
            served.headers
        );
        let gate = served.gate.clone().filter(|_| from.is_none());
        let stalled = from.is_none() && (served.stall || gate.is_some());
        let sent = if stalled { &body[..BLOCK + 10] } else { body };
        socket.write_all(head.as_bytes()).await.ok()?;
        socket.write_all(sent.as_bytes()).await.ok()?;
        if let Some(gate) = gate {
            let rest = body[sent.len()..].to_owned();
            tokio::spawn(async move {
                let _permit = gate.acquire().await;
                let _ = socket.write_all(rest.as_bytes()).await;
            });
            return None;
        }
        stalled.then_some(socket)
    }

    fn serve(&self, path: &'static str, served: Served) {
        self.files.lock().insert(path, served);
    }

    fn redirect(&self, path: &'static str, to: &str) {
        self.serve(
            path,
            Served {
                status: Some("302 Found"),
                headers: format!("Location: {to}\r\n"),
                ..file("\"none\"", "")
            },
        );
    }

    fn at(&self, path: &str) -> String {
        format!("{}{path}", self.url)
    }

    /// The requests since the last call.
    fn requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock())
    }
}

fn configured(
    dir: &std::path::Path,
    config: &std::path::Path,
    f: &Fixture,
    after: impl FnOnce(&mut AppState, &Fixture),
) -> (Arc<AppState>, Router) {
    auth_test_support::open_state_with(
        dir,
        config,
        f,
        |d| auth_test_support::default_app_state(d, StoreOptions::default()),
        after,
        router,
    )
}

async fn check(s: &AuthServer, id: &str) -> R {
    send(
        s,
        "bob",
        "POST",
        &format!("/api/v1/server/catalog/resources/{id}/check"),
        None,
    )
    .await
}

async fn checked(s: &AuthServer, id: &str) -> J {
    let r = check(s, id).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()
}

async fn schedule(s: &AuthServer, id: &str, body: J) -> R {
    let uri = format!("/api/v1/server/catalog/resources/{id}/schedule");
    send(s, "bob", "PUT", &uri, Some(&body)).await
}

async fn state(s: &AuthServer, id: &str) -> J {
    let uri = format!("/api/v1/server/catalog/resources/{id}/schedule");
    let r = send(s, "bob", "GET", &uri, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()
}

/// A server whose source `open` was registered with `url` and the digest of `TRIPLE`.
async fn monitored(s: &AuthServer, url: &str) {
    add(s, source("open", url)).await;
    grant(s, &[("user:bob", "open", "read-write")]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_proposes_one_version_for_each_digest() {
    let s = auth_server();
    let origin = Origin::new().await;
    origin.redirect("/purl", "/v1.nt");
    origin.serve("/v1.nt", file("\"one\"", TRIPLE));
    monitored(&s, &origin.at("/purl")).await;

    let first = checked(&s, "open").await;
    assert_eq!(first["result"], "unchanged", "{first}");
    assert_eq!(first["proposal"], J::Null);
    // the validators answer the second check without a transfer
    let second = checked(&s, "open").await;
    assert_eq!(
        (&second["result"], &second["receivedBytes"]),
        (&json!("unchanged"), &json!(0))
    );

    let new = triples(0..3);
    origin.serve("/v2.nt", file("\"two\"", &new));
    origin.redirect("/purl", "/v2.nt");
    let changed = checked(&s, "open").await;
    assert_eq!(changed["result"], "proposed", "{changed}");
    assert_eq!(changed["receivedBytes"], new.len());
    let proposal = &changed["proposal"];
    let file_found = &proposal["version"]["distributions"][0];
    assert_eq!(file_found["sha256"], sha256(&new));
    assert_eq!(file_found["url"], origin.at("/purl"));
    assert_eq!(
        proposal["hops"][origin.at("/purl")],
        json!([origin.at("/purl"), origin.at("/v2.nt")])
    );

    // the same bytes under another validator, or a repeated check, change nothing
    origin.serve("/v2.nt", file("\"three\"", &new));
    for _ in 0..2 {
        assert_eq!(&checked(&s, "open").await["proposal"], proposal);
    }
    let r = send(
        &s,
        "bob",
        "GET",
        "/api/v1/server/catalog/resources/open",
        None,
    )
    .await;
    assert_eq!(r.json()["versions"].as_array().unwrap().len(), 1);

    let uri = "/api/v1/server/catalog/resources/open/versions";
    let r = send(&s, "bob", "POST", uri, Some(&proposal["version"])).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(state(&s, "open").await["proposal"], J::Null);
    assert_eq!(checked(&s, "open").await["proposal"], J::Null);
    // an origin that goes back serves a version that the catalog already has
    origin.redirect("/purl", "/v1.nt");
    let back = checked(&s, "open").await;
    assert_eq!(back["result"], "known", "{back}");
    assert_eq!(back["proposal"], J::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_registry_entry_names_the_proposed_version_and_its_files_are_checked_alone() {
    let s = auth_server();
    let origin = Origin::new().await;
    let dcat = |version: &str| {
        format!(
            "@prefix d: <http://www.w3.org/ns/dcat#> .
             <urn:entry> d:distribution <urn:file> ; d:version \"{version}\" .
             <urn:file> d:downloadURL <{}> .
             <urn:other> d:distribution <urn:gone> ; d:version \"9\" .
             <urn:gone> d:downloadURL <{}> .",
            origin.at("/data.nt"),
            origin.at("/absent.nt")
        )
    };
    origin.serve("/catalog.ttl", file("\"a\"", &dcat("1")));
    origin.serve("/data.nt", file("\"one\"", TRIPLE));
    monitored(&s, &origin.at("/data.nt")).await;
    let watch = json!({"url": origin.at("/catalog.ttl"), "kind": "dcat", "entry": "urn:entry"});
    let r = schedule(&s, "open", json!({ "watch": watch })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["nextCheck"], J::Null);
    assert_eq!(checked(&s, "open").await["result"], "unchanged");

    let (two, three) = (triples(0..2), triples(0..3));
    origin.serve("/catalog.ttl", file("\"b\"", &dcat("2.0")));
    origin.serve("/data.nt", file("\"two\"", &two));
    let changed = checked(&s, "open").await;
    assert_eq!(changed["proposal"]["version"]["version"], "2.0");

    // the file changes while the document does not
    let r = send(
        &s,
        "bob",
        "POST",
        "/api/v1/server/catalog/resources/open/versions",
        Some(&changed["proposal"]["version"]),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    origin.serve("/data.nt", file("\"three\"", &three));
    let changed = checked(&s, "open").await;
    let version = changed["proposal"]["version"]["version"].as_str().unwrap();
    assert!(version.starts_with("auto-"), "{version}");
    assert!(version.ends_with(&sha256(&three)[..8]), "{version}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_origin_that_asks_for_a_pause_gets_no_request_before_it() {
    let s = auth_server();
    let origin = Origin::new().await;
    let busy = Served {
        status: Some("429 Too Many Requests"),
        headers: "Retry-After: 3600\r\n".into(),
        ..file("\"none\"", "")
    };
    origin.serve("/a.nt", busy);
    monitored(&s, &origin.at("/a.nt")).await;
    let r = check(&s, "open").await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.text());
    assert_eq!(origin.requests().len(), 1);
    let failed = state(&s, "open").await;
    assert_eq!(failed["lastCheck"]["result"], "failed", "{failed}");
    assert_eq!(failed["failures"], 1);

    let s = s.restart();
    let r = check(&s, "open").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text());
    assert_eq!(r.json()["code"], "source-retry-later");
    // a new schedule waits as well
    let r = schedule(&s, "open", json!({"intervalSeconds": 900})).await;
    assert_eq!(r.json()["nextCheck"], failed["retryAt"], "{}", r.text());
    monitor::tick(&s.state, &tokio::runtime::Handle::current());
    assert!(origin.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_origin_and_a_redirect_to_a_private_address_fail_the_check() {
    let s = AuthServer::build(Fixture::default(), |d, c, f| {
        configured(d, c, f, |st, _| {
            st.outbound.timeout = std::time::Duration::from_millis(500);
        })
    });
    let origin = Origin::new().await;
    let silent = Served {
        silent: true,
        ..Default::default()
    };
    origin.serve("/a.nt", silent);
    monitored(&s, &origin.at("/a.nt")).await;
    let r = check(&s, "open").await;
    assert!(!r.status.is_success(), "{}", r.text());
    assert_eq!(state(&s, "open").await["failures"], 1);

    // the test server may call private networks, and never the metadata address
    origin.redirect("/a.nt", "http://169.254.169.254/latest");
    let r = check(&s, "open").await;
    assert!(!r.status.is_success(), "{}", r.text());
    let failed = state(&s, "open").await;
    assert_eq!(failed["failures"], 2, "{failed}");
    assert_eq!(failed["proposal"], J::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupted_check_resumes_after_a_restart() {
    let s = auth_server();
    let origin = Origin::new().await;
    let body = triples(0..5_000);
    let stalled = Served {
        stall: true,
        ..file("\"big\"", &body)
    };
    origin.serve("/a.nt", stalled);
    monitored(&s, &origin.at("/a.nt")).await;
    let route = "/api/v1/server/catalog/resources/open/check?async=true";
    let r = send(&s, "bob", "POST", route, None).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json();
    assert_eq!(task["kind"], "source-check");
    until(&s, "bob", &task, |t| {
        t["detail"]["progress"]["receivedBytes"].as_u64() >= Some(BLOCK as u64)
    })
    .await;
    // a source has one check at a time
    let r = check(&s, "open").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    let uri = format!("/api/v1/server/tasks/{}", task["id"].as_str().unwrap());
    send(&s, "bob", "POST", &format!("{uri}/cancel"), None).await;
    let cancelled = until(&s, "bob", &task, ended).await;
    assert_eq!(cancelled["state"], "cancelled", "{cancelled}");
    // a cancelled check says nothing about the origin
    assert_eq!(state(&s, "open").await["lastCheck"], J::Null);

    let s = s.restart();
    origin.requests();
    let done = checked(&s, "open").await;
    assert_eq!(done["result"], "proposed", "{done}");
    assert_eq!(
        done["proposal"]["version"]["distributions"][0]["sha256"],
        sha256(&body)
    );
    let requests = origin.requests();
    assert!(
        requests
            .iter()
            .any(|r| r.starts_with(&format!("/a.nt bytes={BLOCK}-"))),
        "{requests:?}"
    );
}

/// Run the scheduled checks that are due and wait for the one of `open`.
async fn scheduled(s: &AuthServer) -> J {
    monitor::tick(&s.state, &tokio::runtime::Handle::current());
    for _ in 0..2_000 {
        let now = state(s, "open").await;
        // a schedule that was just written is due at once
        let next = now["nextCheck"].as_str().unwrap();
        if chrono::DateTime::parse_from_rfc3339(next).unwrap() > chrono::Utc::now() {
            return now;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the scheduled check did not end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_schedule_acts_with_the_grants_that_its_creator_has_now() {
    let s = AuthServer::build(Fixture::default(), |d, c, f| {
        configured(d, c, f, |st, _| {
            st.source_store.source_insecure_promotion = vec!["open".into()];
        })
    });
    let origin = Origin::new().await;
    let new = triples(0..3);
    origin.serve("/a.nt", file("\"two\"", &new));
    monitored(&s, &origin.at("/a.nt")).await;
    let plan = json!({"intervalSeconds": 900, "promote": true});
    let short = json!({"intervalSeconds": 60});
    assert_eq!(
        schedule(&s, "open", short).await.status,
        StatusCode::BAD_REQUEST
    );
    let r = schedule(&s, "open", plan.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["creator"], "user:bob");

    grant(&s, &[("user:bob", "open", "read-only")]).await;
    let skipped = scheduled(&s).await;
    assert_eq!(skipped["lastCheck"]["result"], "skipped", "{skipped}");
    assert!(origin.requests().is_empty());

    grant(&s, &[("user:bob", "open", "read-write")]).await;
    schedule(&s, "open", plan).await;
    let done = scheduled(&s).await;
    assert_eq!(done["lastCheck"]["result"], "promoted", "{done}");
    assert_eq!(done["proposal"], J::Null);
    let r = send(
        &s,
        "bob",
        "GET",
        "/api/v1/server/catalog/resources/open",
        None,
    )
    .await;
    let added = &r.json()["versions"][1];
    assert_eq!(added["distributions"][0]["sha256"], sha256(&new));
    assert_eq!(added["added"]["by"], "user:bob", "{added}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_reached_without_https_waits_for_a_person() {
    let s = auth_server();
    let origin = Origin::new().await;
    origin.serve("/a.nt", file("\"two\"", &triples(0..3)));
    monitored(&s, &origin.at("/a.nt")).await;
    schedule(&s, "open", json!({"intervalSeconds": 900, "promote": true})).await;
    let done = scheduled(&s).await;
    assert_eq!(done["lastCheck"]["result"], "proposed", "{done}");
    let blocked = done["proposal"]["blocked"].as_str().unwrap();
    assert!(blocked.contains("HTTPS"), "{blocked}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_state_format_disables_checks_and_is_not_rewritten() {
    let s = auth_server();
    let origin = Origin::new().await;
    origin.serve("/a.nt", file("\"one\"", TRIPLE));
    monitored(&s, &origin.at("/a.nt")).await;
    let path = s.dir.path().join(monitor::FILE);
    let future = br#"{"format": 99, "sources": {"open": {"news": true}}}"#;
    std::fs::write(&path, future).unwrap();
    let s = s.restart();
    for r in [
        check(&s, "open").await,
        schedule(&s, "open", json!({"intervalSeconds": 900})).await,
    ] {
        assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
        assert_eq!(r.json()["code"], "source-state-unreadable");
    }
    monitor::tick(&s.state, &tokio::runtime::Handle::current());
    assert!(origin.requests().is_empty());
    // what the catalog holds stays available
    let r = send(
        &s,
        "bob",
        "GET",
        "/api/v1/server/catalog/resources/open",
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(
        &s,
        "bob",
        "DELETE",
        "/api/v1/server/catalog/resources/open",
        None,
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    // the file can hold the state of an earlier resource with the id of a new one
    let body = source("open", &origin.at("/a.nt"));
    let r = send(
        &s,
        "alice",
        "POST",
        "/api/v1/server/catalog/resources",
        Some(&body),
    )
    .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.json()["code"], "source-state-unreadable");
    assert_eq!(std::fs::read(&path).unwrap(), future);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pinned_fetch_fills_the_store_without_a_commit() {
    let s = auth_server();
    let origin = Origin::new().await;
    origin.serve("/a.nt", file("\"one\"", TRIPLE));
    monitored(&s, &origin.at("/a.nt")).await;
    let before = head(&s.state, "wiki");
    let uri = "/api/v1/server/catalog/resources/open/versions/1/fetch";
    let r = send(&s, "bob", "POST", uri, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["files"][0]["byteSize"], TRIPLE.len());
    assert_eq!(head(&s.state, "wiki"), before);
    assert!(!origin.requests().is_empty());

    let load = "/api/v1/datasets/wiki/catalog/load";
    let r = send(&s, "bob", "POST", load, Some(&recipe("open"))).await;
    assert!(r.status.is_success(), "{}", r.text());
    assert!(origin.requests().is_empty());

    // a file that no longer has the pinned digest is refused
    add(&s, source_of("other", &origin.at("/a.nt"), "else")).await;
    grant(&s, &[("user:bob", "*", "read-write")]).await;
    let uri = "/api/v1/server/catalog/resources/other/versions/1/fetch";
    let r = send(&s, "bob", "POST", uri, None).await;
    assert!(!r.status.is_success(), "{}", r.text());
}

/// Wait until the check of `open` that runs now has ended, and check again.
async fn after_the_running_check(s: &AuthServer) -> J {
    for _ in 0..2_000 {
        let r = check(s, "open").await;
        if r.json()["code"] != "source-check-running" {
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            return r.json();
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the check did not end");
}

async fn version_count(s: &AuthServer) -> usize {
    let r = send(
        s,
        "bob",
        "GET",
        "/api/v1/server/catalog/resources/open",
        None,
    )
    .await;
    r.json()["versions"].as_array().unwrap().len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replaced_schedule_ends_the_check_of_the_earlier_one() {
    let s = AuthServer::build(Fixture::default(), |d, c, f| {
        configured(d, c, f, |st, _| {
            st.source_store.source_insecure_promotion = vec!["open".into()];
        })
    });
    let origin = Origin::new().await;
    let body = triples(0..5_000);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let held = Served {
        gate: Some(gate.clone()),
        ..file("\"two\"", &body)
    };
    origin.serve("/a.nt", held);
    origin.serve("/b.nt", file("\"one\"", TRIPLE));
    monitored(&s, &origin.at("/a.nt")).await;
    let plan = json!({"intervalSeconds": 900, "promote": true});
    schedule(&s, "open", plan).await;
    monitor::tick(&s.state, &tokio::runtime::Handle::current());
    // the probe and the transfer
    let mut requests = 0;
    for _ in 0..2_000 {
        requests += origin.requests().len();
        if requests >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(requests, 2);
    let watch = json!({"url": origin.at("/b.nt")});
    let r = schedule(&s, "open", json!({"watch": watch, "promote": false})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    gate.add_permits(100);

    let next = after_the_running_check(&s).await;
    assert_eq!(next["result"], "unchanged", "{next}");
    assert_eq!(version_count(&s).await, 1, "the old schedule promoted");
    let now = state(&s, "open").await;
    assert_eq!(now["proposal"], J::Null, "{now}");
    // the bytes of the superseded check still count
    assert_eq!(now["fetchedToday"], body.len() + TRIPLE.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_records_nothing_once_its_schedule_or_resource_changed() {
    let s = auth_server();
    let origin = Origin::new().await;
    let body = triples(0..5_000);
    monitored(&s, &origin.at("/a.nt")).await;
    for change in ["schedule", "schedule and back", "resource"] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let held = Served {
            gate: Some(gate.clone()),
            ..file("\"two\"", &body)
        };
        origin.serve("/a.nt", held);
        let route = "/api/v1/server/catalog/resources/open/check?async=true";
        let r = send(&s, "bob", "POST", route, None).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        let task = r.json();
        until(&s, "bob", &task, |t| {
            t["detail"]["progress"]["receivedBytes"].as_u64() >= Some(BLOCK as u64)
        })
        .await;
        if change == "schedule" {
            schedule(&s, "open", json!({"intervalSeconds": 900})).await;
        } else if change == "schedule and back" {
            for plan in [json!({}), json!({"intervalSeconds": 900})] {
                let r = schedule(&s, "open", plan).await;
                assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            }
        } else {
            let version = json!({"version": "2", "distributions": [
                {"url": origin.at("/b.nt"), "sha256": sha256("else")}]});
            let uri = "/api/v1/server/catalog/resources/open/versions";
            let r = send(&s, "bob", "POST", uri, Some(&version)).await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        }
        gate.add_permits(100);
        let end = until(&s, "bob", &task, ended).await;
        assert_eq!(end["state"], "failed", "{change}: {end}");
        let now = state(&s, "open").await;
        assert_eq!(now["lastCheck"], J::Null, "{change}: {now}");
        assert_eq!(now["proposal"], J::Null, "{change}: {now}");
        assert_eq!(now["failures"], 0, "{change}: {now}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_transfer_keeps_the_pause_that_the_origin_asked_for() {
    let s = auth_server();
    let origin = Origin::new().await;
    let busy = Served {
        status: Some("429 Too Many Requests"),
        headers: "Retry-After: 3600\r\n".into(),
        ..file("\"none\"", "")
    };
    // the check itself is answered, and the transfer is not
    let first = Served {
        next: Some(Box::new(busy)),
        ..file("\"two\"", &triples(0..3))
    };
    origin.serve("/a.nt", first);
    monitored(&s, &origin.at("/a.nt")).await;
    let r = check(&s, "open").await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY, "{}", r.text());
    assert_eq!(origin.requests().len(), 2);
    let failed = state(&s, "open").await;
    let retry = failed["retryAt"].as_str().expect("the origin's pause");
    let retry = chrono::DateTime::parse_from_rfc3339(retry).unwrap();
    assert!(retry > chrono::Utc::now() + chrono::Duration::minutes(50));
    let r = check(&s, "open").await;
    assert_eq!(r.json()["code"], "source-retry-later", "{}", r.text());
    assert!(origin.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_check_counts_the_files_that_it_completed() {
    let s = auth_server();
    let origin = Origin::new().await;
    let small = triples(0..3);
    let stalled = Served {
        stall: true,
        ..file("\"big\"", &triples(0..5_000))
    };
    origin.serve("/a.nt", file("\"small\"", &small));
    origin.serve("/b.nt", stalled);
    let mut two = source("open", &origin.at("/a.nt"));
    two["versions"][0]["distributions"] = json!([
        {"url": origin.at("/a.nt"), "sha256": sha256("a")},
        {"url": origin.at("/b.nt"), "sha256": sha256("b")}]);
    add(&s, two).await;
    grant(&s, &[("user:bob", "open", "read-write")]).await;
    let route = "/api/v1/server/catalog/resources/open/check?async=true";
    let r = send(&s, "bob", "POST", route, None).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json();
    until(&s, "bob", &task, |t| {
        t["detail"]["progress"]["receivedBytes"].as_u64() >= Some(BLOCK as u64)
    })
    .await;
    let uri = format!("/api/v1/server/tasks/{}", task["id"].as_str().unwrap());
    send(&s, "bob", "POST", &format!("{uri}/cancel"), None).await;
    let cancelled = until(&s, "bob", &task, ended).await;
    assert_eq!(cancelled["state"], "cancelled", "{cancelled}");
    let s = s.restart();
    let now = state(&s, "open").await;
    assert_eq!(now["fetchedToday"], small.len(), "{now}");
    assert_eq!(now["lastCheck"], J::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_of_a_removed_resource_leaves_nothing_to_a_new_one_with_its_id() {
    let s = auth_server();
    let origin = Origin::new().await;
    let url = origin.at("/a.nt");
    monitored(&s, &url).await;
    for early in [false, true] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let held = Served {
            gate: Some(gate.clone()),
            ..file("\"two\"", &triples(0..5_000))
        };
        origin.serve("/a.nt", held);
        let route = "/api/v1/server/catalog/resources/open/check?async=true";
        let r = send(&s, "bob", "POST", route, None).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        let task = r.json();
        until(&s, "alice", &task, |t| {
            t["detail"]["progress"]["receivedBytes"].as_u64() >= Some(BLOCK as u64)
        })
        .await;
        let r = send(
            &s,
            "alice",
            "DELETE",
            "/api/v1/server/catalog/resources/open",
            None,
        )
        .await;
        assert!(r.status.is_success(), "{}", r.text());
        if early {
            add(&s, source("open", &url)).await;
        }
        gate.add_permits(100);
        let end = until(&s, "alice", &task, ended).await;
        assert_eq!(end["state"], "failed", "{early}: {end}");
        if !early {
            add(&s, source("open", &url)).await;
        }
        assert_eq!(state(&s, "open").await["fetchedToday"], 0, "{early}");

        origin.serve("/a.nt", file("\"one\"", TRIPLE));
        assert_eq!(checked(&s, "open").await["result"], "unchanged", "{early}");
        let now = state(&s, "open").await;
        assert_eq!(now["fetchedToday"], TRIPLE.len(), "{early}: {now}");
        assert_eq!(now["lastCheck"]["result"], "unchanged", "{early}: {now}");
    }
}

/// The user `dan`, who administers `wiki-db` and has the role `curators` or not.
fn curator(member: bool) -> String {
    let password = hash_password_with("dan-pw", 8, 1, 1).unwrap();
    let roles = if member {
        "roles = [\"curators\"]\n"
    } else {
        ""
    };
    format!(
        "[roles.curators]\ndatasets = {{ wiki = \"read\" }}\n\n[[users]]\nname = \"dan\"\n\
         password = \"{password}\"\n{roles}datasets = {{ \"wiki-*\" = \"admin\" }}\n"
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduled_check_needs_the_roles_of_its_creator_when_it_adds_a_version() {
    let fixture = |member| Fixture {
        extra: curator(member),
        ..Default::default()
    };
    let s = AuthServer::build(fixture(true), |d, c, f| {
        configured(d, c, f, |st, _| {
            st.source_store.source_insecure_promotion = vec!["open".into()];
        })
    });
    let origin = Origin::new().await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let held = Served {
        gate: Some(gate.clone()),
        ..file("\"two\"", &triples(0..5_000))
    };
    origin.serve("/a.nt", held);
    add(&s, source("open", &origin.at("/a.nt"))).await;
    let grants = [
        ("role:curators", "open", "read-write"),
        ("user:bob", "open", "read-write"),
    ];
    grant(&s, &grants).await;
    let uri = "/api/v1/server/catalog/resources/open/schedule";
    let plan = json!({"intervalSeconds": 900, "promote": true});
    let r = send(&s, "dan", "PUT", uri, Some(&plan)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    monitor::tick(&s.state, &tokio::runtime::Handle::current());
    // the probe and the transfer
    let mut requests = 0;
    for _ in 0..2_000 {
        requests += origin.requests().len();
        if requests >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(requests, 2);
    s.write_config(&fixture(false));
    s.auth().reload().unwrap();
    gate.add_permits(100);
    let done = scheduled(&s).await;
    assert_eq!(done["lastCheck"]["result"], "proposed", "{done}");
    assert_eq!(version_count(&s).await, 1);
}
