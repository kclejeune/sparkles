//! Catalog grants (spec C30, phase 3B): every catalog and source route at each tier.

use super::*;
use sha2::{Digest, Sha256};

mod checks;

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
    let r = send(
        s,
        "alice",
        "POST",
        "/api/v1/server/catalog/resources",
        Some(&body),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
}

async fn grant(s: &AuthServer, grants: &[(&str, &str, &str)]) {
    let grants: Vec<J> = grants
        .iter()
        .map(|(subject, scope, tier)| json!({"subject": subject, "scope": scope, "tier": tier}))
        .collect();
    let body = json!({ "grants": grants });
    let r = send(
        s,
        "alice",
        "PUT",
        "/api/v1/server/catalog/grants",
        Some(&body),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

/// Each route of one resource, with a body that would succeed or fail on its own merits.
fn routes(id: &str) -> Vec<(&'static str, String, Option<J>)> {
    let r = format!("/api/v1/server/catalog/resources/{id}");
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
        ("GET", format!("{r}/usage"), None),
        ("GET", format!("{r}/schedule"), None),
        ("PUT", format!("{r}/schedule"), Some(json!({}))),
        ("POST", format!("{r}/check"), None),
        ("POST", format!("{r}/check?async=true"), None),
        ("POST", format!("{v}/fetch"), None),
        ("POST", format!("{v}/pin"), None),
        (
            "POST",
            format!("{v}/mirror"),
            Some(json!({"dataset": "wiki", "graph": "urn:m"})),
        ),
        ("POST", format!("{v}/retire"), None),
        ("GET", format!("{r}/recipes"), None),
        ("GET", format!("{v}/recipe"), None),
        ("GET", format!("{v}/lock"), None),
        ("POST", format!("{v}/lock"), Some(lock)),
        (
            "POST",
            "/api/v1/server/catalog/sources/plan".into(),
            Some(recipe(id)),
        ),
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
        (
            "POST",
            format!("/api/v1/datasets/wiki/catalog/resources/{id}/install"),
            None,
        ),
        (
            "POST",
            format!("/api/v1/datasets/wiki/catalog/resources/{id}/mint"),
            Some(json!({})),
        ),
        (
            "POST",
            format!("/api/v1/datasets/wiki/catalog/resources/{id}/versions/1/bundle"),
            None,
        ),
        (
            "POST",
            "/api/v1/datasets/wiki/catalog/load".into(),
            Some(recipe(id)),
        ),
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
    let before = send(
        &s,
        "alice",
        "GET",
        "/api/v1/server/catalog/resources/secret-src",
        None,
    )
    .await;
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
    let after = send(
        &s,
        "alice",
        "GET",
        "/api/v1/server/catalog/resources/secret-src",
        None,
    )
    .await;
    assert_eq!(before.header("etag"), after.header("etag"));

    // lists and the lists' form in RDF hold only what the caller sees
    for uri in [
        "/api/v1/server/catalog/resources",
        "/api/v1/server/catalog/sources",
        "/api/v1/server/catalog/resources?format=turtle",
    ] {
        let list = send(&s, "carol", "GET", uri, None).await;
        assert_eq!(list.status, StatusCode::OK, "{}", list.text());
        assert!(list.text().contains("open-src"), "{}", list.text());
        assert!(!list.text().contains("secret-src"), "{}", list.text());
        // without any grant, the catalog itself is absent
        let none = send(&s, "bob", "GET", uri, None).await;
        assert_eq!(none.status, StatusCode::NOT_FOUND, "{}", none.text());
    }
    let list = send(&s, "carol", "GET", "/api/v1/server/catalog/sources", None)
        .await
        .json();
    assert_eq!(list["access"]["admin"], false);
    assert_eq!(list["access"]["create"], json!(["open-src"]));
}

#[tokio::test]
async fn a_read_only_grant_reads_everything_and_changes_nothing() {
    let s = auth_server();
    add(&s, source("src", "https://origin.example/a.nt")).await;
    grant(&s, &[("user:carol", "*", "read-only")]).await;
    let etag = send(
        &s,
        "alice",
        "GET",
        "/api/v1/server/catalog/resources/src",
        None,
    )
    .await
    .header("etag");
    let record = send(
        &s,
        "carol",
        "GET",
        "/api/v1/server/catalog/resources/src",
        None,
    )
    .await;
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
            // Minting checks the dataset grant and hides inaccessible vocabularies.
            && !uri.ends_with("/mint");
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
    let r = send(
        &s,
        "carol",
        "POST",
        "/api/v1/server/catalog/sources/harvest",
        Some(&harvest),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let now = send(
        &s,
        "alice",
        "GET",
        "/api/v1/server/catalog/resources/src",
        None,
    )
    .await;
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
        "/api/v1/server/catalog/resources",
        Some(&source("vault-x", url)),
    )
    .await;
    let free = send(
        &s,
        "bob",
        "POST",
        "/api/v1/server/catalog/resources",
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
        "/api/v1/server/catalog/resources",
        Some(&source("lab-a", url)),
    )
    .await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.text());
    assert_eq!(made.json()["access"]["tier"], "read-write");
    let again = send(
        &s,
        "bob",
        "POST",
        "/api/v1/server/catalog/resources",
        Some(&source("lab-a", url)),
    )
    .await;
    assert_eq!(again.json()["code"], "resource-exists", "{}", again.text());

    // a claim on a hidden vocabulary's namespace, or a pin of one, names nothing hidden
    let mut claim = source("lab-b", url);
    claim["kind"] = json!("vocabulary");
    claim["namespaces"] = json!([{"prefix": "vx", "iri": "http://lab/b#"}]);
    let r = send(
        &s,
        "bob",
        "POST",
        "/api/v1/server/catalog/resources",
        Some(&claim),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert!(!r.text().contains("vault"), "{}", r.text());
    let pin = |id: &str| json!({"version": "2", "imports": [{"resource": id, "version": "1"}]});
    let uri = "/api/v1/server/catalog/resources/lab-a/versions";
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
    let r = send(
        &s,
        "bob",
        "GET",
        "/api/v1/server/catalog/resources/top",
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(!r.text().contains("dep"), "{}", r.text());
    // the lock of the version would hide a dependency, so it is refused
    let r = send(
        &s,
        "bob",
        "GET",
        "/api/v1/server/catalog/resources/top/versions/1/lock",
        None,
    )
    .await;
    assert_eq!(r.json()["code"], "hidden-dependency", "{}", r.text());
    assert!(!r.text().contains("\"dep"), "{}", r.text());
    // and a hidden reference still protects the version it pins
    grant(&s, &[("user:bob", "dep", "read-write")]).await;
    let r = send(
        &s,
        "bob",
        "DELETE",
        "/api/v1/server/catalog/resources/dep",
        None,
    )
    .await;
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
        let r = send(
            &s,
            "bob",
            "POST",
            "/api/v1/server/catalog/resources",
            Some(&source("a", url)),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{url}: {}", r.text());
    }
    let r = send(
        &s,
        "bob",
        "POST",
        "/api/v1/server/catalog/resources",
        Some(&source("a", "https://origin.example/a.nt")),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    // terms are accepted for the server
    let r = send(
        &s,
        "bob",
        "POST",
        "/api/v1/server/catalog/resources/a/acceptance",
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // a dataset that does not exist and one that is not granted answer alike
    let names = |ds: &str| json!({"id": "d", "kind": "dataset", "title": "D", "dataset": ds});
    let a = send(
        &s,
        "bob",
        "POST",
        "/api/v1/server/catalog/resources",
        Some(&names("secret")),
    )
    .await;
    let b = send(
        &s,
        "bob",
        "POST",
        "/api/v1/server/catalog/resources",
        Some(&names("nowhere")),
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text());
    assert_eq!(masked(&a, "secret"), masked(&b, "nowhere"));
    let r = send(
        &s,
        "bob",
        "POST",
        "/api/v1/server/catalog/resources",
        Some(&names("wiki")),
    )
    .await;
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
            &format!("/api/v1/server/catalog/resources/built/{path}"),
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
        let r = send(
            &s,
            "bob",
            "GET",
            &format!("/api/v1/server/catalog/resources/src/{path}"),
            None,
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    }
    // `secret` is not granted to bob
    let other = json!({"id": "other", "kind": "dataset", "title": "Other",
        "dataset": "secret", "versions": [{"version": "1"}]});
    add(&s, other).await;
    let r = send(
        &s,
        "bob",
        "GET",
        "/api/v1/server/catalog/resources/other/notice",
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

/// A grant can cover one endpoint alone. The licences of a graph that it shows still apply,
/// and a catalog grant takes none of them away.
#[tokio::test]
async fn a_catalog_grant_leaves_out_no_licence_of_a_graph_the_caller_reads() {
    let user = |name: &str, grants: &[(&str, &str)]| {
        let password = user_pw(name);
        let grants: String = grants
            .iter()
            .map(|(endpoint, graph)| {
                format!(
                    "[[users.grants]]\ndataset = \"wiki\"\nlevel = \"read\"\n\
                     endpoints = [\"{endpoint}\"]\ngraphs = [\"{graph}\"]\n"
                )
            })
            .collect();
        format!("[[users]]\nname = \"{name}\"\npassword = \"{password}\"\n{grants}\n")
    };
    let s = build_extra(
        [
            user("lquery", &[("query", "urn:g1")]),
            user("lgsp", &[("gsp-r", "urn:g1")]),
            user("lgsprw", &[("gsp-rw", "urn:g1")]),
            user("lsplit", &[("query", "urn:g1"), ("gsp-r", "urn:g2")]),
            user("linfo", &[("info", "urn:g1")]),
            user("lboth", &[("query", "urn:g1"), ("info", "urn:g2")]),
            user("lshacl", &[("shacl", "urn:g1")]),
        ]
        .concat(),
    );
    for id in ["src1", "src2"] {
        add(&s, source(id, &format!("https://origin.example/{id}.nt"))).await;
    }
    let of = |n: u8| {
        json!({"graph": format!("urn:g{n}"),
            "sources": [{"resource": format!("src{n}"), "version": "1"}]})
    };
    let built = json!({"id": "built", "kind": "dataset", "title": "Built", "dataset": "wiki",
        "license": "CC0-1.0", "versions": [{"version": "1", "graphs": [of(1), of(2)]}]});
    add(&s, built).await;
    let vocabulary = json!({"id": "voc", "kind": "vocabulary", "title": "Voc", "graphs": [
        {"dataset": "wiki", "graph": "urn:g1"}, {"dataset": "wiki", "graph": "urn:g2"}]});
    add(&s, vocabulary).await;
    let graphs = |list: &J| -> Vec<String> {
        let list = list.as_array().into_iter().flatten();
        list.map(|g| g["graph"].as_str().unwrap().to_string())
            .collect()
    };
    let get = async |user: &str, path: &str| {
        send(
            &s,
            user,
            "GET",
            &format!("/api/v1/server/catalog/resources/{path}"),
            None,
        )
        .await
    };
    type Graphs = &'static [&'static str];
    // the graphs of the licence report without a catalog grant, those with one, and those
    // whose header is read, which takes a query
    let none: Graphs = &[];
    let cases: [(&str, Option<Graphs>, Graphs, Graphs); 7] = [
        ("lquery", Some(&["urn:g1"]), &["urn:g1"], &["urn:g1"]),
        ("lgsp", Some(&["urn:g1"]), &["urn:g1"], none),
        ("lgsprw", Some(&["urn:g1"]), &["urn:g1"], none),
        (
            "lsplit",
            Some(&["urn:g1", "urn:g2"]),
            &["urn:g1", "urn:g2"],
            &["urn:g1"],
        ),
        ("linfo", None, &["urn:g1"], none),
        (
            "lboth",
            Some(&["urn:g1"]),
            &["urn:g1", "urn:g2"],
            &["urn:g1"],
        ),
        ("lshacl", None, none, none),
    ];
    let reported = |r: &R| -> (Vec<String>, Vec<String>) {
        let r = r.json();
        let sources = r["obligations"].as_array().unwrap().iter();
        let sources = sources.map(|o| o["resource"].as_str().unwrap().to_string());
        let sources = sources.filter(|id| id != "built").collect();
        (graphs(&r["graphs"]), sources)
    };
    let sources = |graphs: &[&str]| -> Vec<String> {
        graphs.iter().map(|g| g.replace("urn:g", "src")).collect()
    };
    for (user, want, _, _) in &cases {
        for path in ["license", "notice"] {
            let r = get(user, &format!("built/{path}")).await;
            let status = want.map_or(StatusCode::NOT_FOUND, |_| StatusCode::OK);
            assert_eq!(r.status, status, "{user} {path}: {}", r.text());
        }
        if let Some(want) = want {
            let (graphs, srcs) = reported(&get(user, "built/license").await);
            assert_eq!(graphs, *want, "{user}");
            assert_eq!(srcs, sources(want), "{user}");
            let notice = get(user, "built/notice").await.text();
            for n in 1..=2 {
                let there = want.contains(&format!("urn:g{n}").as_str());
                assert_eq!(
                    notice.contains(&format!("src{n}")),
                    there,
                    "{user}: {notice}"
                );
            }
        }
    }
    let grants: Vec<(String, &str)> = cases
        .iter()
        .flat_map(|c| ["built", "voc"].map(|id| (format!("user:{}", c.0), id)))
        .collect();
    let grants: Vec<(&str, &str, &str)> = grants
        .iter()
        .map(|(user, id)| (user.as_str(), *id, "read-only"))
        .collect();
    grant(&s, &grants).await;
    for (user, _, want, headers) in &cases {
        let (graphs_of, srcs) = reported(&get(user, "built/license").await);
        assert_eq!(graphs_of, *want, "{user}");
        assert_eq!(srcs, sources(want), "{user}");
        let notice = get(user, "built/notice").await.text();
        for n in 1..=2 {
            let there = want.contains(&format!("urn:g{n}").as_str());
            assert_eq!(
                notice.contains(&format!("src{n}")),
                there,
                "{user}: {notice}"
            );
        }
        let r = get(user, "built").await.json();
        assert_eq!(graphs(&r["versions"][0]["graphs"]), *want, "{user}: {r}");
        let r = get(user, "voc").await.json();
        assert_eq!(graphs(&r["graphs"]), *want, "{user}: {r}");
        let r = get(user, "voc/header").await.json();
        assert_eq!(graphs(&r["graphs"]), *headers, "{user}: {r}");
    }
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
        call_json_user(
            &app,
            "POST",
            "/api/v1/datasets/wiki/catalog/load",
            "bob",
            &body,
        )
        .await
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
    let r = send(&s, "bob", "GET", "/api/v1/server/catalog/sources", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let path = s.dir.path().join("source-grants.json");
    let newer =
        r#"{"format": 9, "grants": [{"subject": "user:bob", "scope": "*", "tier": "read-write"}]}"#;
    std::fs::write(&path, newer).unwrap();
    let s = s.restart();
    let r = send(&s, "bob", "GET", "/api/v1/server/catalog/sources", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = send(&s, "alice", "GET", "/api/v1/server/catalog/sources", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(&s, "alice", "GET", "/api/v1/server/catalog/grants", None).await;
    assert_eq!(r.json()["code"], "source-grants-unreadable", "{}", r.text());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
    grant(&s, &[("user:bob", "*", "read-only")]).await;
    let r = send(&s, "bob", "GET", "/api/v1/server/catalog/sources", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // only administrators read or write the grants, and a stale tag is refused
    let r = send(&s, "bob", "GET", "/api/v1/server/catalog/grants", None).await;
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
        "/api/v1/server/catalog/grants",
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

/// Triples whose literals do not compress into each other.
fn triples(range: std::ops::Range<u32>) -> String {
    range
        .map(|i| {
            let noise = sha256(&i.to_string());
            format!("<urn:s{i}> <urn:p> \"{noise}{}\" .\n", sha256(&noise))
        })
        .collect()
}

fn source_of(id: &str, url: &str, bytes: &str) -> J {
    let mut s = source(id, url);
    s["versions"][0]["distributions"] = json!([{"url": url, "sha256": sha256(bytes)}]);
    s
}

/// An origin that answers every request with the file of its path.
async fn origin(files: Vec<(&'static str, String)>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                match socket.read_u8().await {
                    Ok(byte) => request.push(byte),
                    Err(_) => break,
                }
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let path = request.split(' ').nth(1).unwrap_or_default();
            let Some((_, body)) = files.iter().find(|(p, _)| *p == path) else {
                continue;
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(body.as_bytes()).await;
        }
    });
    url
}

/// A server with the dataset `wiki-db`, which is registered, so a restart opens it again.
fn persistent(extra: &str) -> AuthServer {
    let s = build_extra(extra);
    let ds = s.state.create("wiki-db", DbType::Persistent).unwrap();
    auth_test_support::load_rdf(&ds.store, TRIPLE, oxrdfio::RdfFormat::NTriples);
    s
}

fn disk_usage(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                disk_usage(&path)
            } else if path
                .extension()
                .is_some_and(|e| e == "zst" || e == "manifest")
            {
                std::fs::metadata(path).unwrap().len()
            } else {
                0
            }
        })
        .sum()
}

/// `carol` administers `wiki-db` and sees `open`. The hidden source shares its chunks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn usage_counts_each_binding_and_no_figure_shows_a_hidden_source() {
    let s = persistent("");
    let open = triples(0..8_000);
    let hidden = triples(0..10_000);
    let url = origin(vec![("/a.nt", open.clone()), ("/b.nt", hidden.clone())]).await;
    add(&s, source_of("open", &format!("{url}/a.nt"), &open)).await;
    add(&s, source_of("hidden", &format!("{url}/b.nt"), &hidden)).await;
    grant(
        &s,
        &[
            ("user:carol", "open", "read-write"),
            ("user:bob", "open", "read-only"),
        ],
    )
    .await;
    let load = |id: &str, graphs: &[&str]| {
        let inputs: Vec<J> = graphs
            .iter()
            .map(|g| json!({"source": {"resource": id, "version": "1"}, "graph": g}))
            .collect();
        json!({"format": 1, "kind": "recipe", "inputs": inputs})
    };
    let usage = "/api/v1/server/catalog/resources/open/usage";
    let r = send(&s, "carol", "GET", usage, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["bindings"], json!([]));
    assert_eq!(r.json()["versions"][0]["files"][0]["storedBytes"], J::Null);

    let route = "/api/v1/datasets/wiki-db/catalog/load";
    let body = load("open", &["urn:g1", "urn:g2"]);
    let r = send(&s, "carol", "POST", route, Some(&body)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let one = send(&s, "carol", "GET", usage, None).await.json();
    let graphs: Vec<&str> = one["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["graph"].as_str().unwrap())
        .collect();
    assert_eq!(graphs, ["urn:g1", "urn:g2"]);
    assert_eq!(one["logicalBytes"], 2 * open.len());
    assert_eq!(one["complete"], true);
    let stored = &one["versions"][0]["files"][0]["storedBytes"];
    assert!(stored.as_u64().is_some_and(|n| n > 0), "{one}");
    assert_eq!(&one["storedBytes"], stored, "one digest is stored once");

    let r = send(
        &s,
        "alice",
        "POST",
        route,
        Some(&load("hidden", &["urn:h"])),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let two = send(&s, "carol", "GET", usage, None).await;
    assert_eq!(two.json(), one, "a hidden source changed a visible figure");
    // a dataset that the caller may not read is not named
    let bob = send(&s, "bob", "GET", usage, None).await;
    assert_eq!(bob.json()["bindings"], json!([]), "{}", bob.text());

    let totals = "/api/v1/server/catalog/sources/storage";
    let r = send(&s, "carol", "GET", totals, None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = send(&s, "alice", "GET", totals, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let store = r.json()["store"].clone();
    assert_eq!(store["objects"], 2);
    assert_eq!(store["logicalBytes"], open.len() + hidden.len());
    assert_eq!(
        store["storedBytes"],
        disk_usage(&s.dir.path().join(".source-store"))
    );
    assert!(store["savedBytes"].as_u64().unwrap() > 0, "{store}");

    let s = s.restart();
    assert_eq!(send(&s, "carol", "GET", usage, None).await.json(), one);
    let again = send(&s, "alice", "GET", totals, None).await.json();
    assert_eq!(again["store"], store);
    // another load of a graph ends its earlier binding
    let r = send(
        &s,
        "alice",
        "POST",
        route,
        Some(&load("hidden", &["urn:g2"])),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let last = send(&s, "carol", "GET", usage, None).await;
    assert_eq!(last.json()["bindings"].as_array().unwrap().len(), 1);
    assert!(!last.text().contains("hidden"), "{}", last.text());
}

/// An origin whose first answer stops inside the second block and stays open. A later
/// request gets the suffix that it asks for.
async fn stalling(body: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/slow.nt", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                match socket.read_u8().await {
                    Ok(byte) => request.push(byte),
                    Err(_) => break,
                }
            }
            let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
            let from = request
                .split_once("range: bytes=")
                .and_then(|(_, r)| r.split_once('-')?.0.parse::<usize>().ok());
            let (status, rest) = match from {
                None => ("200 OK".to_owned(), &body[..BLOCK + 10]),
                Some(n) => (
                    format!(
                        "206 Partial Content\r\nContent-Range: bytes {n}-{}/{}",
                        body.len() - 1,
                        body.len()
                    ),
                    &body[n..],
                ),
            };
            let len = body.len() - from.unwrap_or(0);
            let head =
                format!("HTTP/1.1 {status}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n");
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(rest.as_bytes()).await;
            if from.is_none() {
                open.push(socket);
            }
        }
    });
    url
}

/// The length of the blocks that a saved prefix keeps.
const BLOCK: usize = 512 << 10;

/// Poll a task as `user` until `done` accepts it.
async fn until(s: &AuthServer, user: &str, task: &J, done: impl Fn(&J) -> bool) -> J {
    let uri = format!("/api/v1/server/tasks/{}", task["id"].as_str().unwrap());
    for _ in 0..2_000 {
        let r = send(s, user, "GET", &uri, None).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let task = r.json();
        if done(&task) {
            return task;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the task did not get there");
}

fn ended(task: &J) -> bool {
    !task["finishedAt"].is_null()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_load_task_leaves_no_commit_and_its_retry_reports_the_resumed_offset() {
    let s = auth_server();
    let body = triples(0..5_000);
    assert!((BLOCK + 10..2 * BLOCK).contains(&body.len()));
    let url = stalling(body.clone()).await;
    add(&s, source_of("open", &url, &body)).await;
    grant(
        &s,
        &[
            ("user:bob", "open", "read-write"),
            ("user:carol", "open", "read-only"),
        ],
    )
    .await;
    let before = head(&s.state, "wiki");
    let route = "/api/v1/datasets/wiki/catalog/load?async=true";
    let refused = send(&s, "carol", "POST", route, Some(&recipe("open"))).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text());
    let bad = "/api/v1/datasets/wiki/catalog/load?async=later";
    let r = send(&s, "bob", "POST", bad, Some(&recipe("open"))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());

    let r = send(&s, "bob", "POST", route, Some(&recipe("open"))).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = r.json();
    let running = until(&s, "bob", &task, |t| {
        t["detail"]["progress"]["receivedBytes"].as_u64() >= Some(BLOCK as u64)
    })
    .await;
    assert_eq!(running["phase"], "transferring");
    let at = &running["detail"]["progress"];
    assert_eq!((&at["source"], &at["sources"]), (&json!(1), &json!(1)));
    assert_eq!(
        (&at["resource"], &at["version"]),
        (&json!("open"), &json!("1"))
    );
    assert_eq!(at["resumedFrom"], J::Null);

    // only the caller that started it and server administrators know of the task
    let uri = format!("/api/v1/server/tasks/{}", task["id"].as_str().unwrap());
    for (method, url) in [("GET", uri.clone()), ("POST", format!("{uri}/cancel"))] {
        let r = send(&s, "carol", method, &url, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    }
    let r = send(&s, "carol", "GET", "/$/tasks", None).await;
    assert!(!r.text().contains("source-load"), "{}", r.text());
    let r = send(&s, "alice", "GET", &uri, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    let r = send(&s, "bob", "POST", &format!("{uri}/cancel"), None).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let cancelled = until(&s, "bob", &task, ended).await;
    assert_eq!(cancelled["state"], "cancelled", "{cancelled}");
    assert_eq!(head(&s.state, "wiki"), before);

    let r = send(&s, "bob", "POST", route, Some(&recipe("open"))).await;
    let task = r.json();
    let done = until(&s, "bob", &task, ended).await;
    assert_eq!(done["state"], "done", "{done}");
    let detail = &done["detail"];
    assert_eq!(detail["progress"]["resumedFrom"], BLOCK);
    assert_eq!(detail["progress"]["receivedBytes"], body.len());
    assert_eq!(detail["result"]["receipt"]["commit"]["seq"], before + 1);
    assert_eq!(head(&s.state, "wiki"), before + 1);

    // the task names a resource that the caller no longer sees
    grant(&s, &[]).await;
    let uri = format!("/api/v1/server/tasks/{}", task["id"].as_str().unwrap());
    let r = send(&s, "bob", "GET", &uri, None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
}

#[tokio::test]
async fn catalog_search_pages_only_visible_matches() {
    let s = auth_server();
    for id in ["a-secret", "lab-one", "lab-two"] {
        add(&s, source(id, "https://origin.example/data.nt")).await;
    }
    grant(&s, &[("user:carol", "lab-*", "read-only")]).await;
    let path = "/api/v1/server/catalog/resources";
    for (filter, expected) in [
        ("q=TITLE+source&limit=1&offset=1", vec!["lab-two"]),
        ("registry=LAB&license=cc-by&q=TWO", vec!["lab-two"]),
        ("registry=origin.example&limit=1", vec!["lab-one"]),
        ("q=secret", vec![]),
        ("license=MIT", vec![]),
        ("limit=0", vec![]),
    ] {
        let r = send(&s, "carol", "GET", &format!("{path}?{filter}"), None).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let list = r.json();
        assert_eq!(
            list["resources"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
    }
    let r = send(&s, "carol", "GET", &format!("{path}?limit=-1"), None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let path = "/api/v1/server/catalog/sources/harvest";
    let body = json!({"kind":"obo-foundry","document":json!({"ontologies":[
        {"id":"z","description":"BRAIN","keywords":["cell"]},{"id":"a","title":"Brain cell"},{"id":"b"}
    ]}).to_string(),"query":"brain CELL","limit":1,"offset":1});
    assert_eq!(
        send(&s, "carol", "POST", path, Some(&body)).await.status,
        StatusCode::FORBIDDEN
    );
    let reply = send(&s, "alice", "POST", path, Some(&body)).await.json();
    assert_eq!(reply["candidates"][0]["id"], "z", "{reply}");
    assert!(reply["candidates"][0].get("metadata").is_none());
}
