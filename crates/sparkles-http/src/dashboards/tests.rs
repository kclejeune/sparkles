use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

fn board() -> J {
    json!({"version":1,"id":"ops","title":"Operations","scope":"dataset","defaultDataset":"ds","panels":[]})
}

#[test]
fn dashboard_schema() {
    let mut d = board();
    schema::validate(&d, false).unwrap();
    for (k, v) in [
        ("version", json!(2)),
        ("unknown", json!(0)),
        ("time", json!({"from":"tomorrow","to":"now"})),
        ("id", json!("Bad")),
    ] {
        let mut bad = d.clone();
        bad[k] = v;
        assert!(schema::validate(&bad, false).is_err());
    }
    d["visibility"] = "private".into();
    assert!(schema::validate(&d, true).is_err());
    assert!(schema::target(&json!({"kind":"sparql","query":"DELETE WHERE { ?s ?p ?o }"})).is_err());
    let mut h = HeaderMap::new();
    assert!(
        parse(
            &h,
            br#"{"version":1,"version":1,"id":"a","title":"A","scope":"server","panels":[]}"#
        )
        .is_err()
    );
    h.insert(header::CONTENT_TYPE, "application/yaml".parse().unwrap());
    parse(
        &h,
        b"version: 1\nid: a\ntitle: A\nscope: server\npanels: []",
    )
    .unwrap_or_else(|e| panic!("{}", e.message()));
    assert!(
        parse(
            &h,
            b"version: 1\nid: &a a\ntitle: *a\nscope: server\npanels: []"
        )
        .is_err()
    );
}
#[test]
fn dashboard_storage() {
    let mut catalog = Catalog::default();
    let route = Route {
        ds: Some("ds".into()),
        id: Some("ops".into()),
    };
    let operation = |c: &mut Catalog, user: &str, doc: Option<J>, versions: bool| {
        let a = Access {
            owner: Some(user.into()),
            author: user.into(),
            explicit: false,
            admin: false,
            write: true,
            server_admin: false,
        };
        let method = if doc.is_some() {
            Method::PUT
        } else {
            Method::GET
        };
        operate(
            c,
            &Default::default(),
            &a,
            &route,
            &method,
            &HeaderMap::new(),
            doc,
            versions,
            None,
        )
    };
    let mut d = board();
    d["visibility"] = "private".into();
    operation(&mut catalog, "a", Some(d), false).unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(
        operation(&mut catalog, "b", None, false)
            .unwrap_err()
            .status(),
        S::NOT_FOUND
    );
    assert_eq!(
        operation(&mut catalog, "b", Some(board()), false)
            .unwrap_err()
            .status(),
        S::CONFLICT
    );
    operation(&mut catalog, "a", Some(board()), false)
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("dashboards.json");
    std::fs::write(&file, serde_json::to_vec(&catalog).unwrap()).unwrap();
    assert_eq!(
        Catalog::read(&file)
            .unwrap_or_else(|e| panic!("{}", e.message()))
            .dashboards["ops"]
            .len(),
        2
    );
    std::fs::write(&file, r#"{"version":2}"#).unwrap();
    assert!(Catalog::read(&file).is_err());
}
/// A dashboard of almost 2 MiB, private when it has an `owner`.
fn large(id: &str, owner: Option<&str>) -> J {
    let mut d = board();
    d["id"] = id.into();
    d["description"] = "x".repeat((2 << 20) - 4096).into();
    if let Some(owner) = owner {
        d["visibility"] = "private".into();
        d["owner"] = owner.into();
    }
    d
}
fn history(d: &J, versions: std::ops::RangeInclusive<u64>) -> Revisions {
    versions
        .map(|n| revision(d.clone(), n, "a", None))
        .collect()
}
fn versions(rows: &Revisions) -> Vec<u64> {
    rows.iter()
        .map(|r| r["version"].as_u64().unwrap())
        .collect()
}
/// Write the [`large`] dashboard `id` as the user "a".
fn save(c: &mut Catalog, id: &str, private: bool) -> ApiResult {
    let access = Access {
        owner: Some("a".into()),
        author: "a".into(),
        explicit: false,
        admin: false,
        write: true,
        server_admin: false,
    };
    let route = Route {
        ds: Some("ds".into()),
        id: Some(id.into()),
    };
    operate(
        c,
        &Default::default(),
        &access,
        &route,
        &Method::PUT,
        &HeaderMap::new(),
        Some(large(id, private.then_some("a"))),
        false,
        None,
    )
}
/// A catalog filled with the largest dashboards gives up its oldest superseded revisions,
/// so that the file it is saved as never stops the dataset from being cloned.
#[test]
fn dashboard_full_catalog_still_clones() {
    let mut c = Catalog::default();
    // Each half holds 16 of these revisions.
    // "old" is superseded before "ops", and the revisions of "b" belong to another owner
    for (id, versions) in [("old", 1..=8), ("ops", 1..=20)] {
        c.dashboards
            .insert(id.into(), history(&large(id, None), versions));
    }
    save(&mut c, "ops", false).unwrap_or_else(|e| panic!("{}", e.message()));
    for (owner, id, versions) in [("b", "theirs", 1..=3), ("a", "mine", 1..=20)] {
        c.private
            .entry(owner.into())
            .or_default()
            .insert(id.into(), history(&large(id, Some(owner)), versions));
    }
    save(&mut c, "mine", true).unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(versions(&c.dashboards["old"]), [8]);
    assert_eq!(versions(&c.dashboards["ops"]), Vec::from_iter(7..=21));
    assert_eq!(versions(&c.private["b"]["theirs"]), [1, 2, 3]);
    assert_eq!(versions(&c.private["a"]["mine"]), Vec::from_iter(9..=21));

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("persisted");
    let store = sparkles::store::Store::open(&root, Default::default()).unwrap();
    let bytes = serde_json::to_vec(&c).unwrap();
    let limit = sparkles::formats::MAX_SETTINGS_BYTES as usize;
    assert!(bytes.len() < limit && bytes.len() > limit - (8 << 20));
    sparkles::fsutil::write_setting(&root.join("dashboards.json"), &bytes).unwrap();
    let copy = dir.path().join("copy");
    store.clone_to(&copy, &Default::default()).unwrap();
    let copied =
        Catalog::read(&copy.join("dashboards.json")).unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(copied.dashboards["ops"].len(), 15);

    // current revisions alone can fill the space, and no write may drop one of them
    for rows in c.dashboards.values_mut() {
        rows.drain(..rows.len() - 1);
    }
    for n in 0..14 {
        save(&mut c, &format!("more-{n}"), false).unwrap_or_else(|e| panic!("{}", e.message()));
    }
    let refused = save(&mut c, "one-more", false).unwrap_err();
    assert_eq!(refused.status(), S::PAYLOAD_TOO_LARGE);
    // the shared dashboards leave the space of the private ones alone
    save(&mut c, "mine", true).unwrap_or_else(|e| panic!("{}", e.message()));
}
/// A file from elsewhere can hold more than half of the space in the dashboards that a write
/// leaves alone. The write still keeps the whole file within what a clone copies.
#[test]
fn dashboard_oversized_half_counts_against_writes() {
    for private in [true, false] {
        let mut c = Catalog::default();
        let untouched = |c: &Catalog| {
            let entries = if private {
                &c.dashboards
            } else {
                &c.private["b"]
            };
            assert_eq!(entries.len(), 20);
            assert!(entries.values().all(|rows| versions(rows) == [1]));
            encoded_bytes(entries).unwrap_or_else(|e| panic!("{}", e.message()))
        };
        fn written(c: &mut Catalog, private: bool) -> &mut Entries {
            if private {
                c.private.entry("a".into()).or_default()
            } else {
                &mut c.dashboards
            }
        }
        // 40 MiB in the half that no write below changes, and 24 MiB in the other
        for n in 0..20 {
            let id = format!("other-{n}");
            let rows = history(&large(&id, (!private).then_some("b")), 1..=1);
            if private {
                c.dashboards.insert(id, rows);
            } else {
                c.private.entry("b".into()).or_default().insert(id, rows);
            }
        }
        let owner = private.then_some("a");
        written(&mut c, private).insert("mine".into(), history(&large("mine", owner), 1..=12));
        let other = untouched(&c);
        assert!(other > MAX_HALF_BYTES);
        let size = |c: &Catalog| serde_json::to_vec(c).unwrap().len();
        assert!(size(&c) <= MAX_CATALOG_BYTES && size(&c) > MAX_CATALOG_BYTES - (1 << 20));

        // superseded revisions of the writer make room
        save(&mut c, "mine", private).unwrap_or_else(|e| panic!("{}", e.message()));
        assert_eq!(
            versions(&written(&mut c, private)["mine"]),
            Vec::from_iter(2..=13)
        );
        assert!(size(&c) <= MAX_CATALOG_BYTES);
        assert_eq!(untouched(&c), other);

        // current revisions do not, although their half has space left
        let entries = written(&mut c, private);
        entries.get_mut("mine").unwrap().drain(..11);
        for n in 0..11 {
            let id = format!("more-{n}");
            let rows = history(&large(&id, owner), 1..=1);
            entries.insert(id, rows);
        }
        assert!(size(&c) <= MAX_CATALOG_BYTES);
        let refused = save(&mut c, "one-more", private).unwrap_err();
        assert_eq!(refused.status(), S::PAYLOAD_TOO_LARGE);
        let half = encoded_bytes(written(&mut c, private));
        assert!(half.unwrap_or_else(|e| panic!("{}", e.message())) < MAX_HALF_BYTES);
        assert_eq!(untouched(&c), other);
    }
}
#[test]
fn dashboard_invalid_provisioning_keeps_previous_generation() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("ops.jsonc");
    std::fs::write(&path, format!("// provisioned\n{}", board())).unwrap();
    let mut storage = Storage {
        roots: vec![root.path().to_owned()],
        ..Default::default()
    };
    let key = (Some(String::from("ds")), String::from("ops"));
    assert_eq!(
        storage
            .provisioned()
            .unwrap_or_else(|e| panic!("{}", e.message()))[&key],
        board()
    );
    std::fs::write(&path, "{").unwrap();
    std::fs::write(
        root.path().join("new.yaml"),
        "version: 1\nscope: server\nid: new\ntitle: New\npanels: []",
    )
    .unwrap();
    let boards = storage
        .provisioned()
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(boards.len(), 1);
    assert_eq!(boards[&key], board());
    std::fs::remove_file(path).unwrap();
    assert!(
        storage
            .provisioned()
            .unwrap_or_else(|e| panic!("{}", e.message()))
            .contains_key(&(None, "new".into()))
    );
}

#[tokio::test]
async fn dashboards_of_the_state_directories_are_served_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let boards = dir.path().join("boards");
    std::fs::create_dir(&boards).unwrap();
    std::fs::write(boards.join("ops.json"), board().to_string()).unwrap();
    let mut state = AppState::new(
        dir.path(),
        Default::default(),
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    state.dashboard_dirs = vec![boards];
    state
        .attach("ds", sparkles_runtime::state::DbType::Mem, None)
        .unwrap();
    let app = crate::router(Arc::new(state));
    let (status, _, body) = call(&app, "GET", "dashboards/ops", J::Null, None).await;
    assert_eq!((status, body), (S::OK, board()));
    let (status, _, body) = call(&app, "PUT", "dashboards/ops", board(), None).await;
    assert!(status.is_client_error(), "{status} {body}");
}

#[cfg(unix)]
#[test]
fn dashboard_provisioning_refuses_escape() {
    let root = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("outside.json");
    std::fs::write(&file, board().to_string()).unwrap();
    std::os::unix::fs::symlink(file, root.path().join("ops.json")).unwrap();
    assert!(provision::load(&[root.path().into()]).is_err());
}
fn server() -> (tempfile::TempDir, Router) {
    let (dir, _, app) = server_with_state();
    (dir, app)
}
fn server_with_state() -> (tempfile::TempDir, Arc<AppState>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::new(
            dir.path(),
            Default::default(),
            std::time::Duration::from_secs(30),
        )
        .unwrap(),
    );
    state
        .attach("ds", sparkles_runtime::state::DbType::Mem, None)
        .unwrap();
    (dir, state.clone(), crate::router(state))
}
async fn call(
    app: &Router,
    method: &str,
    path: &str,
    body: J,
    condition: Option<(&str, &str)>,
) -> (S, HeaderMap, J) {
    let mut req = Request::builder()
        .method(method)
        .uri(format!("/api/v1/datasets/ds/{path}"))
        .header("content-type", "application/json");
    if let Some((k, v)) = condition {
        req = req.header(k, v);
    }
    let b = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let response = app.clone().oneshot(req.body(b).unwrap()).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1 << 20).await.unwrap();
    (
        parts.status,
        parts.headers,
        serde_json::from_slice(&bytes).unwrap_or_default(),
    )
}
#[tokio::test]
async fn dashboard_routes() {
    let (_dir, app) = server();
    let path = "dashboards/ops";
    let (s, h, v) = call(&app, "PUT", path, board(), Some(("if-none-match", "*"))).await;
    assert_eq!(s, S::OK, "{v}");
    let tag = h[header::ETAG].to_str().unwrap();
    assert_eq!(call(&app, "GET", path, J::Null, None).await.2, board());
    assert_eq!(
        call(&app, "PUT", path, board(), Some(("if-match", "bad")))
            .await
            .0,
        S::PRECONDITION_FAILED
    );
    assert_eq!(
        call(&app, "DELETE", path, J::Null, Some(("if-match", tag)))
            .await
            .0,
        S::NO_CONTENT
    );
    let query = "SELECT ?v WHERE { ?s ?p ?v }";
    let (s, _, v) = call(&app, "POST", "view-explain", json!({"query":query}), None).await;
    assert_eq!(s, S::OK, "{v}");
    assert_eq!(
        call(
            &app,
            "POST",
            "view-explain",
            json!({"query":"ASK {}"}),
            None
        )
        .await
        .0,
        S::BAD_REQUEST
    );
    let put = || {
        call(
            &app,
            "PUT",
            "views/counts",
            json!({"query":query}),
            Some(("if-none-match", "*")),
        )
    };
    let (left, right) = tokio::join!(put(), put());
    let mut statuses = [left.0, right.0];
    statuses.sort();
    assert_eq!(
        statuses,
        [S::CREATED, S::PRECONDITION_FAILED],
        "{left:?} {right:?}"
    );
}
#[tokio::test]
async fn dashboard_parameters_are_terms() {
    let (_dir, app) = server();
    for list in [false, true] {
        for value in [
            "\" } UNION { ?s ?p ?o } #",
            "'} SERVICE <urn:example> { #",
            "VALUES ?v { UNDEF }",
            "line\nbreak",
        ] {
            let body = json!({
                "target": {"kind": "sparql", "query": "SELECT ?v WHERE {}"},
                "parameters": {"v": {"type": "string", "list": list}},
                "values": {"v": if list { json!([value]) } else { json!(value) }}
            });
            let (s, _, result) = call(&app, "POST", "dashboard-query", body, None).await;
            assert_eq!(s, S::OK, "{result}");
            assert_eq!(result["rows"][0][0]["value"], value, "{result}");
        }
    }
}

/// A governed metric answers the value of its evaluator and never the facts of its query.
#[tokio::test]
async fn dashboard_metrics_are_aggregated() {
    let (_dir, state, app) = server_with_state();
    let data = state.get("ds").unwrap().dataset.clone();
    data.update(
        "PREFIX : <urn:> INSERT DATA {
            :a :amount 10 ; :country \"DE\" . :b :amount 20 ; :country \"DE\" .
            :c :amount 5 ; :country \"FR\" }",
    )
    .unwrap();
    let earlier = data.store().head_commit().seq;
    let define = |status: &str| {
        json!({
            "query": "PREFIX : <urn:> SELECT ?order ?amount ?country WHERE { ?order :amount ?amount ; :country ?country }",
            "metric": {"aggregate": "sum", "measure": "amount", "unit": "EUR", "grain": ["order"],
                "dimensions": ["country"], "status": status}
        })
    };
    let run = |values: J, rows: u64| {
        let body = json!({"target": {"kind": "storedQuery", "name": "revenue"}, "maxRows": rows,
            "parameters": {"__from": {"type": "dateTime"}, "team": {"type": "string"}},
            "values": values});
        let app = app.clone();
        async move { call(&app, "POST", "dashboard-query", body, None).await }
    };
    let path = "stored-queries/revenue";
    let (s, _, v) = call(&app, "PUT", path, define("draft"), None).await;
    assert_eq!(s, S::CREATED, "{v}");
    let (s, _, v) = run(json!({}), 100).await;
    assert_eq!(
        (s, &v["code"]),
        (S::CONFLICT, &json!("metric-not-approved"))
    );
    call(&app, "PUT", path, define("approved"), None).await;

    // controls that the metric does not declare leave it alone
    let other = json!({"__from": "2026-01-01T00:00:00Z", "team": "red"});
    let (s, h, v) = run(other, 100).await;
    assert_eq!(s, S::OK, "{v}");
    assert_eq!(h[header::CONTENT_TYPE], "application/x-sparkles+json");
    assert_eq!(h["sparkles-query-version"], "2");
    assert_eq!(v["vars"], json!(["metric_value", "metric_facts"]));
    assert_eq!(v["rows"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["rows"][0][0]["value"], "35");
    assert_eq!(v["rows"][0][1]["value"], "3");
    assert_eq!(v["meta"]["commit"], earlier);
    assert_eq!(v["meta"]["metric"]["unit"], "EUR");

    let (s, _, v) = run(json!({"by": ["country"]}), 100).await;
    assert_eq!(s, S::OK, "{v}");
    assert_eq!(
        v["vars"],
        json!(["country", "metric_value", "metric_facts"])
    );
    let (_, _, canonical) = call(
        &app,
        "GET",
        &format!("{path}/run?by=country"),
        J::Null,
        None,
    )
    .await;
    let expected = canonical["rows"].as_array().unwrap();
    assert_eq!(expected.len(), 2);
    for (row, expected) in v["rows"].as_array().unwrap().iter().zip(expected) {
        assert_eq!(row[0], expected["dimensions"]["country"]);
        assert_eq!(row[1]["value"], expected["value"]);
        assert_eq!(row[1]["datatype"], expected["datatype"]);
        assert_eq!(row[2]["value"], expected["facts"].to_string());
    }
    let (_, _, v) = run(json!({"by": "country"}), 1).await;
    assert_eq!(v["rows"].as_array().unwrap().len(), 1);
    assert_eq!(
        (&v["meta"]["status"], &v["meta"]["totalRows"]),
        (&json!("stopped"), &J::Null)
    );
    let (s, _, v) = run(json!({"by": "order"}), 100).await;
    assert_eq!(
        (s, &v["code"]),
        (S::BAD_REQUEST, &json!("metric-dimension"))
    );

    // an order in two countries would count twice, which only the evaluator refuses
    data.update("PREFIX : <urn:> INSERT DATA { :a :country \"FR\" }")
        .unwrap();
    let (s, _, v) = run(json!({"by": "country"}), 100).await;
    assert_eq!(
        (s, &v["code"]),
        (S::UNPROCESSABLE_ENTITY, &json!("metric-fan-out"))
    );
    let body = json!({"target": {"kind": "storedQuery", "name": "revenue"}});
    let pinned = format!("dashboard-query?at=commit:{earlier}");
    let (s, _, v) = call(&app, "POST", &pinned, body, None).await;
    assert_eq!(s, S::OK, "{v}");
    assert_eq!(
        (&v["rows"][0][0]["value"], &v["meta"]["commit"]),
        (&json!("35"), &json!(earlier))
    );
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn dashboard_viewers_keep_their_own_grants() {
    use crate::auth_test_support as fixture;
    let extra = format!(
        r#"
[[users]]
name = "reader"
password = "{}"
[[users.grants]]
dataset = "wiki"
level = "read"
graphs = ["urn:visible"]
[[users]]
name = "publisher"
password = "{}"
server = ["dashboard:write"]
"#,
        fixture::user_pw("reader"),
        fixture::user_pw("publisher")
    );
    let s = fixture::build_extra_with(extra, |dir, config, f| {
        fixture::open_state_with(
            dir,
            config,
            f,
            |d| fixture::default_app_state(d, Default::default()),
            |_, _| {},
            crate::router,
        )
    });
    let identity = fixture::get_as(&s.app, "/api/v1/auth/me", Some(&fixture::b("publisher"))).await;
    assert_eq!(identity.status, S::OK);
    assert_eq!(identity.json()["server"], json!([]));
    let server_board =
        json!({"scope":"server","version":1,"id":"summary","title":"Summary","panels":[]});
    let path = "/api/v1/dashboards/summary";
    let denied = fixture::put_json_user(&s.app, "reader", path, &server_board.to_string()).await;
    assert_eq!(denied.status, S::FORBIDDEN, "{}", denied.text());
    let saved = fixture::put_json_user(&s.app, "publisher", path, &server_board.to_string()).await;
    assert_eq!(saved.status, S::OK, "{}", saved.text());
    let list = fixture::get_as(&s.app, "/api/v1/dashboards", Some(&fixture::b("reader"))).await;
    assert_eq!(list.status, S::OK, "{}", list.text());
    assert_eq!(list.json()["dashboards"][0]["id"], "summary");
    assert_eq!(list.json()["canWrite"], false);
    let wiki = s.state.get("wiki").unwrap();
    wiki.dataset
        .update(
            "INSERT DATA {
            GRAPH <urn:visible> { <urn:ok> <urn:p> 1 }
            GRAPH <urn:hidden> { <urn:secret> <urn:p> 2 }
        }",
        )
        .unwrap();
    let query = "SELECT ?s WHERE { GRAPH ?g { ?s ?p ?o } }";
    let run = "/api/v1/datasets/wiki/dashboard-query";
    let target = json!({"target":{"kind":"sparql","query":query},"parameters":{"__from":{"type":"dateTime"}}});
    let result = fixture::post_json_user(&s.app, "reader", run, &target.to_string()).await;
    assert_eq!(result.status, S::OK, "{}", result.text());
    assert_eq!(result.json()["rows"].as_array().unwrap().len(), 1);
    assert_eq!(result.json()["rows"][0][0]["value"], "urn:ok");
    let stored = fixture::put_json_user(
        &s.app,
        "alice",
        "/api/v1/datasets/wiki/stored-queries/visible",
        &json!({"query":query}).to_string(),
    )
    .await;
    assert!(stored.status.is_success(), "{}", stored.text());
    let request = json!({"target":{"kind":"storedQuery","name":"visible"}});
    let rows = fixture::post_json_user(&s.app, "reader", run, &request.to_string()).await;
    assert_eq!(rows.status, S::OK, "{}", rows.text());
    assert_eq!(rows.json()["rows"], result.json()["rows"]);
    let view = fixture::put_json_user(
        &s.app,
        "alice",
        "/api/v1/datasets/wiki/views/all",
        &json!({"query":query}).to_string(),
    )
    .await;
    assert_eq!(view.status, S::CREATED, "{}", view.text());
    s.state
        .get("wiki")
        .unwrap()
        .dataset
        .views()
        .wait_built("all", std::time::Duration::from_secs(30))
        .unwrap();
    let request = json!({"target":{"kind":"view","name":"all"}});
    let rows = fixture::post_json_user(&s.app, "alice", run, &request.to_string()).await;
    assert_eq!(rows.status, S::OK, "{}", rows.text());
    assert_eq!(rows.json()["rows"].as_array().unwrap().len(), 2);
    let restricted = fixture::post_json_user(&s.app, "reader", run, &request.to_string()).await;
    assert!(
        matches!(restricted.status, S::FORBIDDEN | S::NOT_FOUND),
        "{}",
        restricted.text()
    );
    let preview = fixture::post_json_user(
        &s.app,
        "reader",
        "/api/v1/datasets/wiki/view-explain",
        &json!({"query":query}).to_string(),
    )
    .await;
    assert_eq!(preview.status, S::OK, "{}", preview.text());
    assert_eq!(preview.json()["canManage"], false);
    let hidden = fixture::post_json_user(
        &s.app,
        "reader",
        "/api/v1/datasets/secret/view-explain",
        "{}",
    )
    .await;
    assert_eq!(hidden.status, S::NOT_FOUND);
    let path = "/api/v1/datasets/wiki/dashboards/ops";
    let mut d = board();
    d["defaultDataset"] = "wiki".into();
    d["visibility"] = "private".into();
    let result = fixture::put_json_user(&s.app, "bob", path, &d.to_string()).await;
    assert_eq!(result.status, S::OK, "{}", result.text());
    assert_eq!(
        fixture::get_as(&s.app, path, Some(&fixture::b("reader")))
            .await
            .status,
        S::NOT_FOUND
    );
    d["visibility"] = "dataset".into();
    assert_eq!(
        fixture::put_json_user(&s.app, "bob", path, &d.to_string())
            .await
            .status,
        S::OK
    );
    let history = fixture::get_as(
        &s.app,
        &format!("{path}/versions"),
        Some(&fixture::b("reader")),
    )
    .await;
    assert_eq!(history.json()["versions"].as_array().unwrap().len(), 1);
}
