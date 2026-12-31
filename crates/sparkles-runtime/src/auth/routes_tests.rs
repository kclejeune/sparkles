use super::*;

fn h(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut m = HeaderMap::new();
    for (k, v) in pairs {
        m.insert(
            axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
            HeaderValue::from_str(v).unwrap(),
        );
    }
    m
}

#[test]
fn dataset_root_classification() {
    let n = |m: Method, uri: &str, ct: &str| {
        need(
            "/{ds}",
            &m,
            &uri.parse().unwrap(),
            &h(&[("content-type", ct)]),
        )
        .unwrap()
    };
    let r = Need::Dataset(Level::Read);
    let w = Need::Dataset(Level::Write);
    assert_eq!(n(Method::GET, "/ds?query=x", ""), r);
    assert_eq!(n(Method::GET, "/ds?update=x", ""), w);
    assert_eq!(n(Method::POST, "/ds", "application/sparql-update"), w);
    assert_eq!(n(Method::POST, "/ds", "application/sparql-query"), r);
    assert_eq!(n(Method::GET, "/ds", ""), r);
    assert_eq!(
        n(Method::POST, "/ds", "application/x-www-form-urlencoded"),
        r
    );
    assert_eq!(n(Method::POST, "/ds", "text/turtle"), w);
    assert_eq!(n(Method::PUT, "/ds", "text/turtle"), w);
    assert_eq!(n(Method::DELETE, "/ds", ""), w);
}

#[test]
fn an_ontology_summary_that_fetches_imports_is_a_gated_write() {
    let n = |m: Method, uri: &str| {
        need(
            "/api/v1/datasets/{ds}/ontology",
            &m,
            &uri.parse().unwrap(),
            &h(&[]),
        )
        .unwrap()
    };
    let r = Need::Dataset(Level::Read);
    let a = Need::Dataset(Level::Admin);
    assert_eq!(n(Method::GET, "/api/v1/datasets/ds/ontology"), r);
    assert_eq!(
        n(Method::GET, "/api/v1/datasets/ds/ontology?imports=dataset"),
        r
    );
    assert_eq!(
        n(Method::GET, "/api/v1/datasets/ds/ontology?imports=fetch"),
        a
    );
    assert_eq!(
        n(Method::HEAD, "/api/v1/datasets/ds/ontology?imports=fetch"),
        a
    );
    // a repeated parameter cannot hide the fetch from the gates
    assert_eq!(
        n(
            Method::GET,
            "/api/v1/datasets/ds/ontology?imports=dataset&imports=fetch"
        ),
        a
    );
    assert!(origin_gated(&Method::GET, a));
    let fetching: Uri = "/api/v1/datasets/ds/ontology?view=head&imports=fetch"
        .parse()
        .unwrap();
    assert!(writes_on_read("/api/v1/datasets/{ds}/ontology", &fetching));
    for suffix in [
        "axioms",
        "entities",
        "entity",
        "hierarchy",
        "classification",
        "individuals",
        "term",
        "search",
    ] {
        let route = format!("/api/v1/datasets/{{ds}}/ontology/{suffix}");
        assert!(writes_on_read(&route, &fetching));
        assert_eq!(need(&route, &Method::GET, &fetching, &h(&[])), Some(a));
    }
    assert!(!writes_on_read(
        "/api/v1/datasets/{ds}/ontology",
        &"/api/v1/datasets/ds/ontology?imports=true".parse().unwrap()
    ));
}

#[test]
fn validation_routes_read_the_dataset() {
    for route in ["/{ds}/shacl", "/api/v1/datasets/{ds}/validation/shex"] {
        let n = need(route, &Method::POST, &"/ds/x".parse().unwrap(), &h(&[]));
        assert_eq!(n, Some(Need::Dataset(Level::Read)), "{route}");
    }
}

#[test]
fn the_quality_record_is_read_by_readers_of_every_graph() {
    let n = |m: &Method, r: &str| need(r, m, &"/x".parse().unwrap(), &h(&[]));
    for (m, route, level) in [
        (
            Method::GET,
            "/api/v1/datasets/{ds}/validation/timeline",
            Level::Read,
        ),
        (
            Method::GET,
            "/api/v1/datasets/{ds}/validation/results",
            Level::Read,
        ),
        (
            Method::POST,
            "/api/v1/datasets/{ds}/validation/results",
            Level::Read,
        ),
        (
            Method::POST,
            "/api/v1/datasets/{ds}/validation/introduced",
            Level::Read,
        ),
        (
            Method::POST,
            "/api/v1/datasets/{ds}/validation/backfill",
            Level::Admin,
        ),
    ] {
        assert_eq!(n(&m, route), Some(Need::Dataset(level)), "{m} {route}");
        assert!(whole_dataset(route, &m), "{m} {route}");
    }
}

#[test]
fn a_quota_is_read_by_readers_and_set_by_server_admins() {
    let n = |m: Method| {
        need(
            "/api/v1/datasets/{ds}/settings/quota",
            &m,
            &"/x".parse().unwrap(),
            &h(&[]),
        )
    };
    assert_eq!(n(Method::GET), Some(Need::Dataset(Level::Read)));
    for m in [Method::PUT, Method::DELETE] {
        assert_eq!(n(m), Some(Need::Server(ServerPerm::ServerAdmin)));
    }
}

#[test]
fn backup_route_needs() {
    let n = |m: Method, route: &str| need(route, &m, &"/x".parse().unwrap(), &h(&[]));
    let admin = Some(Need::Server(ServerPerm::ServerAdmin));
    assert_eq!(
        n(Method::GET, "/api/v1/server/backups/repositories"),
        Some(Need::Caller)
    );
    assert_eq!(
        n(Method::POST, "/api/v1/server/backups/repositories"),
        admin
    );
    for route in [
        "/api/v1/server/backups/repositories/{repo}",
        "/api/v1/server/backups/repositories/{repo}/backups",
        "/api/v1/server/backups/repositories/{repo}/protected/{backup}",
        "/api/v1/server/backups/repositories/{repo}/locks",
        "/api/v1/server/backups/policies",
        "/api/v1/server/backups/policies/{policy}/runs",
    ] {
        assert_eq!(n(Method::GET, route), admin, "{route}");
    }
    for route in [
        "/api/v1/server/backups/repositories/{repo}/protected/{backup}/check",
        "/api/v1/server/backups/repositories/{repo}/protected/{backup}/restore",
        "/api/v1/server/backups/repositories/{repo}/test",
        "/api/v1/server/backups/repositories/{repo}/verify",
        "/api/v1/server/backups/repositories/{repo}/gc",
        "/api/v1/server/backups/policies/preview",
        "/api/v1/server/backups/policies/{policy}/run",
        "/api/v1/server/backups/policies/{policy}/retention",
    ] {
        assert_eq!(n(Method::POST, route), admin, "{route}");
    }
    assert_eq!(
        n(
            Method::DELETE,
            "/api/v1/server/backups/repositories/{repo}/locks/{id}"
        ),
        admin
    );
    let read = Some(Need::Dataset(Level::Read));
    let adm = Some(Need::Dataset(Level::Admin));
    assert_eq!(n(Method::GET, "/api/v1/datasets/{ds}/backups"), read);
    assert_eq!(n(Method::POST, "/api/v1/datasets/{ds}/backups"), adm);
    assert_eq!(
        n(Method::GET, "/api/v1/datasets/{ds}/backups/{repo}/{backup}"),
        read
    );
    assert_eq!(
        n(
            Method::DELETE,
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}"
        ),
        adm
    );
    assert_eq!(
        n(
            Method::POST,
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore"
        ),
        adm
    );
    assert_eq!(
        n(
            Method::POST,
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}/verify"
        ),
        adm
    );
    // the dataset of a backup route is its first parameter
    let uri: Uri = "/api/v1/datasets/wiki/backups/local/b1/restore"
        .parse()
        .unwrap();
    assert_eq!(
        ds_of(
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore",
            &uri
        )
        .as_deref(),
        Some("wiki")
    );
    // cancelling is checked by the handler
    assert_eq!(
        n(Method::POST, "/api/v1/server/tasks/{id}/cancel"),
        Some(Need::Caller)
    );
    // formatting and linting read no dataset
    assert_eq!(n(Method::POST, "/api/v1/tools/format"), Some(Need::Caller));
    assert_eq!(n(Method::POST, "/api/v1/tools/lint"), Some(Need::Caller));
}

#[test]
fn geo_route_needs() {
    let n = |m: Method, route: &str| need(route, &m, &"/x".parse().unwrap(), &h(&[]));
    let read = Some(Need::Dataset(Level::Read));
    let adm = Some(Need::Dataset(Level::Admin));
    assert_eq!(n(Method::GET, "/api/v1/datasets/{ds}/indexes/geo"), read);
    assert_eq!(n(Method::PUT, "/api/v1/datasets/{ds}/indexes/geo"), adm);
    assert_eq!(n(Method::DELETE, "/api/v1/datasets/{ds}/indexes/geo"), adm);
    assert_eq!(
        n(Method::POST, "/api/v1/datasets/{ds}/indexes/geo/rebuild"),
        adm
    );
    assert_eq!(n(Method::GET, "/api/v1/datasets/{ds}/search/geo"), read);
    assert_eq!(
        n(Method::POST, "/api/v1/tools/geo/convert"),
        Some(Need::Caller)
    );
    let uri: Uri = "/api/v1/datasets/places/indexes/geo/rebuild"
        .parse()
        .unwrap();
    assert_eq!(
        ds_of("/api/v1/datasets/{ds}/indexes/geo/rebuild", &uri).as_deref(),
        Some("places")
    );
}

#[test]
fn origins() {
    let allowed = |o: &str| o == "https://yasgui.example";
    let x = |pairs: &[(&str, &str)]| cross_origin(&h(pairs), allowed, None);
    assert!(!x(&[("host", "a:3030")]));
    assert!(!x(&[("host", "a:3030"), ("origin", "http://a:3030")]));
    assert!(x(&[("host", "a:3030"), ("origin", "https://evil.example")]));
    assert!(!x(&[
        ("host", "a:3030"),
        ("origin", "https://yasgui.example")
    ]));
    assert!(x(&[
        ("host", "a"),
        ("origin", "http://a"),
        ("x-forwarded-proto", "https")
    ]));
    assert!(x(&[("host", "a:3030"), ("sec-fetch-site", "cross-site")]));
    // an allowed origin's pages are cross-site
    assert!(!x(&[
        ("host", "a:3030"),
        ("origin", "https://yasgui.example"),
        ("sec-fetch-site", "cross-site")
    ]));
    assert!(x(&[
        ("host", "a:3030"),
        ("origin", "http://a:3030"),
        ("sec-fetch-site", "cross-site")
    ]));
    assert!(!x(&[("host", "a:3030"), ("sec-fetch-site", "same-origin")]));
    // with a public URL, Host does not matter
    let pu = Some("https://sparql.example.org");
    assert!(!cross_origin(
        &h(&[("host", "evil"), ("origin", "https://sparql.example.org")]),
        allowed,
        pu
    ));
    assert!(cross_origin(
        &h(&[("host", "a:3030"), ("origin", "http://a:3030")]),
        allowed,
        pu
    ));
}
