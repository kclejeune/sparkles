//! Catalog grants (spec C30, phase 3B): every catalog and source route at each tier.

use super::*;
use sha2::{Digest, Sha256};

const TRIPLE: &str = "<urn:a> <urn:p> <urn:b> .\n";

fn sha256(bytes: &str) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn source(id: &str, url: &str) -> J {
    json!({"id": id, "kind": "source", "title": format!("Title of {id}"),
        "license": "CC-BY-4.0", "attribution": format!("Attribution of {id}"),
        "versions": [{"version": "1", "distributions": [
            {"url": url, "sha256": sha256(TRIPLE), "byteSize": TRIPLE.len()}]}]})
}

fn recipe(id: &str) -> J {
    json!({"format": 1, "kind": "recipe", "inputs": [
        {"source": {"resource": id, "version": "1"}, "graph": "urn:g"}]})
}

async fn send(s: &AuthServer, user: &str, method: &str, uri: &str, body: Option<&J>) -> R {
    let body = body.map_or_else(String::new, J::to_string);
    call_json_user(&s.app, method, uri, user, &body).await
}

async fn add(s: &AuthServer, body: J) {
    let r = send(s, "alice", "POST", "/$/resources", Some(&body)).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
}

async fn grant(s: &AuthServer, grants: &[(&str, &str, &str)]) {
    let grants: Vec<J> = grants
        .iter()
        .map(|(subject, scope, tier)| json!({"subject": subject, "scope": scope, "tier": tier}))
        .collect();
    let body = json!({ "grants": grants });
    let r = send(s, "alice", "PUT", "/$/source-grants", Some(&body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

/// Each route of one resource, with a body that would succeed or fail on its own merits.
fn routes(id: &str) -> Vec<(&'static str, String, Option<J>)> {
    let r = format!("/$/resources/{id}");
    let v = format!("{r}/versions/1");
    let lock = json!({"format": 1, "kind": "import-lock",
        "root": {"pin": {"resource": id, "version": "1"}, "sha256": "0".repeat(64)},
        "imports": []});
    vec![
        ("GET", r.clone(), None),
        ("GET", format!("{r}?format=turtle"), None),
        ("GET", format!("{r}/license"), None),
        ("GET", format!("{r}/notice"), None),
        ("GET", format!("{r}/header"), None),
        ("GET", format!("{r}/recipes"), None),
        ("GET", format!("{v}/recipe"), None),
        ("GET", format!("{v}/lock"), None),
        ("POST", format!("{v}/lock"), Some(lock)),
        ("POST", "/$/sources/plan".into(), Some(recipe(id))),
        (
            "PUT",
            r.clone(),
            Some(json!({"kind": "source", "title": "t"})),
        ),
        ("DELETE", r.clone(), None),
        (
            "POST",
            format!("{r}/versions"),
            Some(json!({"version": "2"})),
        ),
        ("DELETE", v.clone(), None),
        ("POST", format!("{r}/acceptance"), None),
        ("DELETE", format!("{r}/acceptance"), None),
        ("POST", format!("{r}/install/wiki"), None),
        ("POST", format!("{r}/mint/wiki"), Some(json!({}))),
        ("POST", format!("{v}/bundle/wiki"), None),
        ("POST", "/$/sources/wiki/load".into(), Some(recipe(id))),
    ]
}

/// The status and body of an answer, with `id` replaced.
fn masked(r: &R, id: &str) -> (StatusCode, String) {
    let body = match serde_json::from_slice::<J>(&r.body) {
        Ok(mut j) => {
            if let Some(o) = j.as_object_mut() {
                o.remove("requestId");
            }
            j.to_string()
        }
        Err(_) => r.text(),
    };
    (r.status, body.replace(id, "ID"))
}

/// `carol` administers `wiki`, so only the catalog grants decide her answers.
#[tokio::test]
async fn a_hidden_resource_answers_like_an_unknown_one_on_every_route() {
    let s = auth_server();
    add(&s, source("secret-src", "https://origin.example/a.nt")).await;
    add(&s, source("open-src", "https://origin.example/b.nt")).await;
    grant(&s, &[("user:carol", "open-src", "read-write")]).await;
    let before = send(&s, "alice", "GET", "/$/resources/secret-src", None).await;
    let hidden = routes("secret-src");
    let unknown = routes("absent-src");
    for ((method, uri, body), (_, absent, other)) in hidden.iter().zip(&unknown) {
        for user in ["bob", "carol"] {
            let a = send(&s, user, method, uri, body.as_ref()).await;
            let b = send(&s, user, method, absent, other.as_ref()).await;
            assert_eq!(
                masked(&a, "secret-src"),
                masked(&b, "absent-src"),
                "{user} {method} {uri}"
            );
            // bob writes wiki without administering it, so the install stops earlier
            if user == "carol" {
                assert_eq!(
                    a.status,
                    StatusCode::NOT_FOUND,
                    "{method} {uri}: {}",
                    a.text()
                );
                assert_eq!(a.json()["code"], "no-such-resource", "{method} {uri}");
            }
        }
    }
    let after = send(&s, "alice", "GET", "/$/resources/secret-src", None).await;
    assert_eq!(before.header("etag"), after.header("etag"));

    // lists and the lists' form in RDF hold only what the caller sees
    for uri in ["/$/resources", "/$/sources", "/$/resources?format=turtle"] {
        let list = send(&s, "carol", "GET", uri, None).await;
        assert_eq!(list.status, StatusCode::OK, "{}", list.text());
        assert!(list.text().contains("open-src"), "{}", list.text());
        assert!(!list.text().contains("secret-src"), "{}", list.text());
        // without any grant, the catalog itself is absent
        let none = send(&s, "bob", "GET", uri, None).await;
        assert_eq!(none.status, StatusCode::NOT_FOUND, "{}", none.text());
    }
    let list = send(&s, "carol", "GET", "/$/sources", None).await.json();
    assert_eq!(list["access"]["admin"], false);
    assert_eq!(list["access"]["create"], json!(["open-src"]));
}

#[tokio::test]
async fn a_read_only_grant_reads_everything_and_changes_nothing() {
    let s = auth_server();
    add(&s, source("src", "https://origin.example/a.nt")).await;
    grant(&s, &[("user:carol", "*", "read-only")]).await;
    let etag = send(&s, "alice", "GET", "/$/resources/src", None)
        .await
        .header("etag");
    let record = send(&s, "carol", "GET", "/$/resources/src", None).await;
    assert_eq!(record.status, StatusCode::OK, "{}", record.text());
    assert_eq!(
        record.json()["access"],
        json!({"tier": "read-only", "actions": []})
    );
    for (method, uri, body) in routes("src") {
        let r = send(&s, "carol", method, &uri, body.as_ref()).await;
        let changes = !matches!(method, "GET")
            && !uri.ends_with("/plan")
            && !uri.ends_with("/lock")
            // these change a dataset under its own grants, and a source has no namespaces
            && !uri.contains("/install/")
            && !uri.contains("/mint/");
        if changes {
            assert_eq!(
                r.status,
                StatusCode::FORBIDDEN,
                "{method} {uri}: {}",
                r.text()
            );
            assert_eq!(r.json()["code"], "forbidden", "{method} {uri}");
        } else {
            assert_ne!(
                r.status,
                StatusCode::FORBIDDEN,
                "{method} {uri}: {}",
                r.text()
            );
        }
    }
    let harvest = json!({"kind": "dcat", "document": ""});
    let r = send(&s, "carol", "POST", "/$/sources/harvest", Some(&harvest)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let now = send(&s, "alice", "GET", "/$/resources/src", None).await;
    assert_eq!(now.header("etag"), etag);
}

#[tokio::test]
async fn creation_does_not_tell_a_hidden_id_from_a_free_one() {
    let s = auth_server();
    let mut hidden = source("vault-x", "https://origin.example/a.nt");
    hidden["kind"] = json!("vocabulary");
    hidden["namespaces"] = json!([{"prefix": "vx", "iri": "http://vault/x#"}]);
    add(&s, hidden).await;
    grant(&s, &[("user:bob", "lab-*", "read-write")]).await;

    let url = "https://origin.example/b.nt";
    let taken = send(
        &s,
        "bob",
        "POST",
        "/$/resources",
        Some(&source("vault-x", url)),
    )
    .await;
    let free = send(
        &s,
        "bob",
        "POST",
        "/$/resources",
        Some(&source("vault-y", url)),
    )
    .await;
    assert_eq!(taken.status, StatusCode::FORBIDDEN, "{}", taken.text());
    assert_eq!(masked(&taken, "vault-x"), masked(&free, "vault-y"));

    // inside the scope a conflict is reported
    let made = send(
        &s,
        "bob",
        "POST",
        "/$/resources",
        Some(&source("lab-a", url)),
    )
    .await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.text());
    assert_eq!(made.json()["access"]["tier"], "read-write");
    let again = send(
        &s,
        "bob",
        "POST",
        "/$/resources",
        Some(&source("lab-a", url)),
    )
    .await;
    assert_eq!(again.json()["code"], "resource-exists", "{}", again.text());

    // a claim on a hidden vocabulary's namespace, or a pin of one, names nothing hidden
    let mut claim = source("lab-b", url);
    claim["kind"] = json!("vocabulary");
    claim["namespaces"] = json!([{"prefix": "vx", "iri": "http://lab/b#"}]);
    let r = send(&s, "bob", "POST", "/$/resources", Some(&claim)).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert!(!r.text().contains("vault"), "{}", r.text());
    let pin = |id: &str| json!({"version": "2", "imports": [{"resource": id, "version": "1"}]});
    let uri = "/$/resources/lab-a/versions";
    let a = send(&s, "bob", "POST", uri, Some(&pin("vault-x"))).await;
    let b = send(&s, "bob", "POST", uri, Some(&pin("vault-z"))).await;
    assert_eq!(a.status, StatusCode::NOT_FOUND, "{}", a.text());
    assert_eq!(masked(&a, "vault-x"), masked(&b, "vault-z"));
}

#[tokio::test]
async fn a_visible_record_does_not_name_what_is_hidden() {
    let s = auth_server();
    add(&s, source("dep", "https://origin.example/a.nt")).await;
    let mut top = source("top", "https://origin.example/b.nt");
    top["versions"][0]["imports"] = json!([{"resource": "dep", "version": "1"}]);
    add(&s, top).await;
    grant(&s, &[("user:bob", "top", "read-write")]).await;
    let r = send(&s, "bob", "GET", "/$/resources/top", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(!r.text().contains("dep"), "{}", r.text());
    // the lock of the version would hide a dependency, so it is refused
    let r = send(&s, "bob", "GET", "/$/resources/top/versions/1/lock", None).await;
    assert_eq!(r.json()["code"], "hidden-dependency", "{}", r.text());
    assert!(!r.text().contains("\"dep"), "{}", r.text());
    // and a hidden reference still protects the version it pins
    grant(&s, &[("user:bob", "dep", "read-write")]).await;
    let r = send(&s, "bob", "DELETE", "/$/resources/dep", None).await;
    assert_eq!(r.json()["code"], "resource-in-use", "{}", r.text());
    assert!(!r.text().contains("top"), "{}", r.text());
}

#[tokio::test]
async fn a_writer_registers_only_public_urls_and_its_own_datasets() {
    let s = auth_server();
    let secret = "https://origin.example/credentialed.nt";
    let dir = s.dir.path().join(".source-credentials");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{}.bearer", sha256(secret))), "token").unwrap();
    grant(&s, &[("user:bob", "*", "read-write")]).await;
    for url in [
        "file:///srv/data/a.nt",
        "s3://bucket/a.nt",
        "https://user:pw@origin.example/a.nt",
        secret,
    ] {
        let r = send(&s, "bob", "POST", "/$/resources", Some(&source("a", url))).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{url}: {}", r.text());
    }
    let r = send(
        &s,
        "bob",
        "POST",
        "/$/resources",
        Some(&source("a", "https://origin.example/a.nt")),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    // terms are accepted for the server
    let r = send(&s, "bob", "POST", "/$/resources/a/acceptance", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // a dataset that does not exist and one that is not granted answer alike
    let names = |ds: &str| json!({"id": "d", "kind": "dataset", "title": "D", "dataset": ds});
    let a = send(&s, "bob", "POST", "/$/resources", Some(&names("secret"))).await;
    let b = send(&s, "bob", "POST", "/$/resources", Some(&names("nowhere"))).await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text());
    assert_eq!(masked(&a, "secret"), masked(&b, "nowhere"));
    let r = send(&s, "bob", "POST", "/$/resources", Some(&names("wiki"))).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
}

/// The licence of a graph applies to its readers, so they learn the source's id, version,
/// licence and digest, and nothing else about it.
#[tokio::test]
async fn a_graph_reader_gets_the_notice_of_a_hidden_source_without_its_url() {
    let s = auth_server();
    add(&s, source("src", "https://origin.example/private/a.nt")).await;
    let built = json!({"id": "built", "kind": "dataset", "title": "Built", "dataset": "wiki",
        "license": "CC0-1.0", "versions": [{"version": "1", "graphs": [
            {"graph": "urn:g", "sources": [{"resource": "src", "version": "1"}]}]}]});
    add(&s, built).await;
    for path in ["license", "notice"] {
        let r = send(
            &s,
            "bob",
            "GET",
            &format!("/$/resources/built/{path}"),
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let text = r.text();
        assert!(text.contains("src") && text.contains("CC-BY-4.0"), "{text}");
        assert!(text.contains(&sha256(TRIPLE)), "{text}");
        for hidden in ["origin.example", "Title of src", "Attribution of src"] {
            assert!(!text.contains(hidden), "{hidden}: {text}");
        }
        // the source has no dataset of its own to read
        let r = send(&s, "bob", "GET", &format!("/$/resources/src/{path}"), None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    }
    // `secret` is not granted to bob
    let other = json!({"id": "other", "kind": "dataset", "title": "Other",
        "dataset": "secret", "versions": [{"version": "1"}]});
    add(&s, other).await;
    let r = send(&s, "bob", "GET", "/$/resources/other/notice", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

/// An origin that sends the headers and then waits for `release` before the body.
async fn withheld() -> (String, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/a.nt", listener.local_addr().unwrap());
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (begun, go) = (started.clone(), release.clone());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            TRIPLE.len()
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        begun.notify_one();
        go.notified().await;
        socket.write_all(TRIPLE.as_bytes()).await.unwrap();
    });
    (url, started, release)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoking_a_grant_during_a_transfer_ends_the_load_without_a_commit() {
    let s = auth_server();
    let (url, started, release) = withheld().await;
    add(&s, source("src", &url)).await;
    grant(&s, &[("user:bob", "src", "read-write")]).await;
    let before = head(&s.state, "wiki");
    let app = s.app.clone();
    let load = tokio::spawn(async move {
        let body = recipe("src").to_string();
        call_json_user(&app, "POST", "/$/sources/wiki/load", "bob", &body).await
    });
    tokio::time::timeout(Duration::from_secs(20), started.notified())
        .await
        .unwrap();
    grant(&s, &[]).await;
    release.notify_one();
    let r = load.await.unwrap();
    assert!(r.status.is_client_error(), "{} {}", r.status, r.text());
    assert_eq!(head(&s.state, "wiki"), before);
}

#[tokio::test]
async fn unreadable_grants_hide_the_catalog_until_an_administrator_replaces_them() {
    let s = auth_server();
    add(&s, source("src", "https://origin.example/a.nt")).await;
    grant(&s, &[("user:bob", "*", "read-only")]).await;
    let r = send(&s, "bob", "GET", "/$/sources", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let path = s.dir.path().join("source-grants.json");
    let newer =
        r#"{"format": 9, "grants": [{"subject": "user:bob", "scope": "*", "tier": "read-write"}]}"#;
    std::fs::write(&path, newer).unwrap();
    let s = s.restart();
    let r = send(&s, "bob", "GET", "/$/sources", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = send(&s, "alice", "GET", "/$/sources", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(&s, "alice", "GET", "/$/source-grants", None).await;
    assert_eq!(r.json()["code"], "source-grants-unreadable", "{}", r.text());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
    grant(&s, &[("user:bob", "*", "read-only")]).await;
    let r = send(&s, "bob", "GET", "/$/sources", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // only administrators read or write the grants, and a stale tag is refused
    let r = send(&s, "bob", "GET", "/$/source-grants", None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let alice = b("alice");
    let headers = [
        ("authorization", alice.as_str()),
        ("content-type", "application/json"),
        ("if-match", "\"stale\""),
    ];
    let r = call(
        &s.app,
        "PUT",
        "/$/source-grants",
        &headers,
        r#"{"grants": []}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED, "{}", r.text());
}

#[tokio::test]
async fn storage_is_no_name_for_a_new_dataset() {
    let s = auth_server();
    let body = json!({"dbName": "storage", "dbType": "mem"});
    let r = send(&s, "alice", "POST", "/$/datasets", Some(&body)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert!(s.state.rename("wiki", "storage").is_err());
    assert!(s.state.get("wiki").is_some());
}
