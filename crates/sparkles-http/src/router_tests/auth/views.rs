//! Who reads an incremental view through the server (spec F13 §6.1): containment of
//! grant sets, the `view:{name}` grant that declassifies a view, and the audit records.

use super::graphs::DATA;
use super::*;
use sparkles_runtime::auth::Endpoint;

/// The view principal `vsec` reads the default graph and the secret graph
/// `http://ex/b/1`. Its view `secret-count` counts the secret graph's triples.
/// * `vwide` reads every graph of the dataset by name, which contains `vsec`'s grants;
/// * `vnarrow` reads the default graph and `http://ex/a/*`;
/// * `vnamed` has `vnarrow`'s grants and a grant that names `secret-count`;
/// * `vonly` has only the grant that names `secret-count`.
fn users() -> String {
    let h = |pw: &str| hash_password_with(pw, 8, 1, 1).unwrap();
    format!(
        r#"
[[users]]
name = "vsec"
password = "{vsec}"
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["urn:x-arq:DefaultGraph", "http://ex/b/1"]

[[users]]
name = "vwide"
password = "{vwide}"
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["urn:x-arq:DefaultGraph", "http://ex/*"]

[[users]]
name = "vnarrow"
password = "{vnarrow}"
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["urn:x-arq:DefaultGraph", "http://ex/a/*"]

[[users]]
name = "vnamed"
password = "{vnamed}"
[[users.grants]]
dataset = "graphs"
level = "read"
graphs = ["urn:x-arq:DefaultGraph", "http://ex/a/*"]
[[users.grants]]
dataset = "graphs"
level = "read"
endpoints = ["view:secret-count"]

[[users]]
name = "vonly"
password = "{vonly}"
[[users.grants]]
dataset = "graphs"
level = "read"
endpoints = ["view:secret-count"]
"#,
        vsec = h("vsec-pw"),
        vwide = h("vwide-pw"),
        vnarrow = h("vnarrow-pw"),
        vnamed = h("vnamed-pw"),
        vonly = h("vonly-pw"),
    )
}

const SECRET: &str = "http://ex/b/1";
const READ: &str = "PREFIX view: <urn:x-sparkles:view#> SELECT ?n WHERE { SERVICE view:read { [] view:name \"secret-count\" ; view:bind ?n } }";
/// The view's rows joined with a count of what the caller reads, so that a node above
/// the view read is the query's root.
const JOINED: &str = "PREFIX view: <urn:x-sparkles:view#> SELECT ?n ?c WHERE { SERVICE view:read { [] view:name \"secret-count\" ; view:bind ?n } { SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o } } }";

fn enc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn server() -> AuthServer {
    let s = build(Fixture {
        extra: users(),
        ..Default::default()
    });
    let ds = s.state.attach("graphs", DbType::Memory, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            DATA.as_bytes().to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let body = serde_json::json!({
        "query": format!("SELECT (COUNT(*) AS ?n) WHERE {{ GRAPH <{SECRET}> {{ ?s ?p ?o }} }}"),
        "principal": "vsec",
    });
    let r = call(
        &s.app,
        "PUT",
        "/api/v1/datasets/graphs/views/secret-count",
        &[
            ("authorization", &b("alice")),
            ("content-type", "application/json"),
        ],
        &body.to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    s.state
        .get("graphs")
        .unwrap()
        .dataset
        .views()
        .wait_built("secret-count", Duration::from_secs(30))
        .unwrap();
    s
}

async fn read_as(s: &AuthServer, user: &str) -> R {
    query_as(s, user, READ).await
}

async fn query_as(s: &AuthServer, user: &str, q: &str) -> R {
    call(
        &s.app,
        "GET",
        &format!("/graphs/sparql?query={}", enc(q)),
        &[("authorization", &b(user)), ("accept", "text/csv")],
        "",
    )
    .await
}

/// A caller whose grants contain the principal's reads the view, a caller with a
/// grant that names it reads it, and a narrower caller gets `403 view-access` without
/// the name of the graph it may not read.
#[tokio::test]
async fn view_reads_follow_containment_and_named_grants() {
    let s = server().await;
    for user in ["alice", "vsec", "vwide", "vnamed"] {
        let r = read_as(&s, user).await;
        assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.text());
        assert_eq!(r.text().lines().nth(1), Some("3"), "{user}: {}", r.text());
    }
    let r = read_as(&s, "vnarrow").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(r.text().contains("view-access"), "{}", r.text());
    assert!(!r.text().contains(SECRET), "{}", r.text());
    // a grant that only names a view opens nothing, so the dataset stays hidden
    let r = read_as(&s, "vonly").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = get_as(&s.app, "/api/v1/datasets/graphs/views", Some(&b("vonly"))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    // the result cache never answers a narrower caller with a granted caller's rows,
    // also when the view read sits below a join; both callers read the same graphs
    for _ in 0..2 {
        let r = query_as(&s, "vnamed", JOINED).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let r = query_as(&s, "vnarrow", JOINED).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    }
}

/// A grant that names a view adds no graph, no protection and no write.
#[tokio::test]
async fn a_grant_that_names_a_view_reads_nothing_else() {
    let s = server().await;
    let auth = s.state.auth.clone().unwrap();
    let only = auth.user_principal("vonly").unwrap();
    assert!(only.level("graphs").is_none());
    assert!(only.level_any_branch("graphs").is_none());
    for e in Endpoint::ALL {
        assert!(
            !only.can_at("graphs", e, sparkles_runtime::auth::Level::Read),
            "{e:?}"
        );
    }
    let named = auth
        .user_principal("vnamed")
        .unwrap()
        .view("graphs", Endpoint::Query)
        .unwrap();
    let narrow = auth
        .user_principal("vnarrow")
        .unwrap()
        .view("graphs", Endpoint::Query)
        .unwrap();
    assert_eq!(named.read, narrow.read);
    assert_eq!(named.write, narrow.write);
    assert!(named.views.grants("secret-count"));
    assert!(!narrow.views.grants("secret-count"));
    assert!(!named.views.grants("other"));
}

/// Listings show a view's row count to the callers who may read it, including one
/// that a grant names, and to no one else.
#[tokio::test]
async fn view_metadata_follows_the_decision() {
    let s = server().await;
    for (user, sees) in [("vwide", true), ("vnamed", true), ("vnarrow", false)] {
        let r = get_as(
            &s.app,
            "/api/v1/datasets/graphs/views/secret-count",
            Some(&b(user)),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.text());
        assert_eq!(r.json().get("rows").is_some(), sees, "{user}: {}", r.text());
    }
}

/// Grants name views exactly, by a valid name.
#[test]
fn view_grants_need_a_view_name() {
    let base = r#"version = 1
[[users]]
name = "u"
password = "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNo"
[[users.grants]]
dataset = "ds"
level = "read"
"#;
    let parse = |endpoints: &str| {
        sparkles_runtime::auth::config::FileConfig::parse(&format!(
            "{base}endpoints = {endpoints}\n"
        ))
    };
    for bad in ["view:*", "view:", "view:no spaces", "view:a/b"] {
        let e = format!("{:#}", parse(&format!("[\"{bad}\"]")).unwrap_err());
        assert!(e.contains("not a view name"), "{bad}: {e}");
    }
    parse(r#"["query", "view:team-sizes"]"#).unwrap();
    parse(r#"["view:team-sizes"]"#).unwrap();
    // a grant that names only views declassifies them and grants nothing else
    let only = |extra: &str| {
        sparkles_runtime::auth::config::FileConfig::parse(&format!(
            "{}{extra}\nendpoints = [\"view:team-sizes\"]\n",
            base.replace("level = \"read\"\n", "")
        ))
    };
    only("level = \"read\"").unwrap();
    for bad in [
        "level = \"write\"",
        "level = \"read\"\ngraphs = [\"http://ex/*\"]",
        "level = \"read\"\nserver_models = true",
    ] {
        let e = format!("{:#}", only(bad).unwrap_err());
        assert!(e.contains("names only views"), "{bad}: {e}");
    }
}

/// A grant that names a view beside `datasets` access to its dataset declassifies the
/// view over the protections `datasets` keeps in force, so it draws no warning that it
/// has no effect, while a restricted grant that adds nothing still does.
#[test]
fn a_view_grant_beside_dataset_access_is_not_called_useless() {
    let parse = |grant: &str| {
        sparkles_runtime::auth::config::FileConfig::parse(&format!(
            r#"version = 1
[[users]]
name = "u"
password = "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNo"
datasets = {{ ds = "read" }}
[[users.grants]]
dataset = "ds"
level = "read"
{grant}
"#
        ))
        .unwrap()
    };
    let useless = |cfg: &sparkles_runtime::auth::config::FileConfig| {
        cfg.warnings().iter().any(|w| w.contains("has no effect"))
    };
    assert!(!useless(&parse("endpoints = [\"view:salary-summary\"]")));
    assert!(useless(&parse("endpoints = [\"query\"]")));
}

/// The audit log names the dataset, the view, the decision and the caller, and never
/// the graphs of either grant set.
#[test]
fn view_decisions_are_audited_without_graph_names() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = rt.block_on(server());
    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::INFO)
        .with_writer(buf.clone())
        .finish();
    let auth = s.state.auth.clone().unwrap();
    let views = s.state.get("graphs").unwrap().dataset.views();
    tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        for user in ["vnarrow", "vnamed", "vwide"] {
            let p = auth.user_principal(user).unwrap();
            let access = p.view("graphs", Endpoint::Query);
            views
                .authorize(
                    "secret-count",
                    access.as_ref(),
                    sparkles::incr::ViewOp::Read,
                )
                .unwrap();
        }
        let p = auth.user_principal("vnarrow").unwrap();
        views
            .authorize(
                "secret-count",
                p.view("graphs", Endpoint::Query).as_ref(),
                sparkles::incr::ViewOp::Watch,
            )
            .unwrap();
    });
    let text = String::from_utf8(buf.0.lock().clone()).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|j: &serde_json::Value| j["fields"]["event"] == "view_access")
        .collect();
    let seen: Vec<(String, String, String, String)> = lines
        .iter()
        .map(|j| {
            let f = &j["fields"];
            assert_eq!(f["dataset"], "graphs", "{j}");
            assert_eq!(f["view"], "secret-count", "{j}");
            (
                f["principal"].as_str().unwrap().to_string(),
                f["op"].as_str().unwrap().to_string(),
                f["decision"].as_str().unwrap().to_string(),
                f["reason"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expect = |u: &str, op: &str, d: &str, r: &str| {
        seen.iter()
            .any(|(p, o, dd, rr)| p.contains(u) && o == op && dd == d && rr == r)
    };
    assert!(expect("vnarrow", "read", "deny", "graphs"), "{seen:?}");
    assert!(
        expect("vnamed", "read", "allow", "declassified"),
        "{seen:?}"
    );
    assert!(expect("vwide", "read", "allow", "contained"), "{seen:?}");
    assert!(expect("vnarrow", "watch", "deny", "graphs"), "{seen:?}");
    assert!(!text.contains(SECRET), "{text}");
    assert!(!text.contains("http://ex/a/"), "{text}");
    assert!(!text.contains("vnarrow-pw"), "{text}");
}

/// The view grants follow the dataset, the branch and token scopes of their grant, and a
/// principal whose reads hide graphs whatever its grants say reads no view by name but
/// is still named in audit records.
#[tokio::test]
async fn view_grants_follow_their_scope() {
    use sparkles_runtime::auth::{Access, Grants, Level, Restricted, Scope};
    let grant = |dataset: &str, branches: Option<Vec<String>>| Restricted {
        dataset: dataset.into(),
        level: Level::Read,
        graphs: None,
        endpoints: Some(Vec::new()),
        lifts: Vec::new(),
        branches,
        server_models: false,
        views: vec!["v".into()],
    };
    let grants = Grants {
        restricted: vec![
            grant("graphs", None),
            grant("dev-only", Some(vec!["dev".into()])),
        ],
        ..Default::default()
    };
    let a = Access::of(grants.clone());
    assert_eq!(a.views("graphs"), ["v"]);
    assert!(a.views("other").is_empty(), "another dataset");
    assert!(
        a.views("dev-only").is_empty(),
        "a branch the grant does not cover"
    );
    assert_eq!(a.views("dev-only@dev"), ["v"]);
    let scoped = |ds: &str| Access {
        grants: grants.clone(),
        scopes: vec![Scope {
            datasets: [(ds.to_string(), Level::Read)].into(),
            server: Vec::new(),
        }],
    };
    assert_eq!(scoped("graphs").views("graphs"), ["v"]);
    assert!(
        scoped("other").views("graphs").is_empty(),
        "a scope that does not reach it"
    );
    // a grant that names only views grants no level
    assert!(a.level("graphs").is_none());
    assert!(grants.every_branch_level("graphs").is_none());

    let s = server().await;
    let auth = s.state.auth.clone().unwrap();
    let hidden = auth
        .user_principal("vnamed")
        .unwrap()
        .hiding_graphs(&["http://ex/zzz/*".into()])
        .view("graphs", Endpoint::Query)
        .unwrap();
    assert!(!hidden.views.grants("secret-count"));
    assert!(
        hidden
            .views
            .audit_id()
            .is_some_and(|id| id.contains("vnamed"))
    );
    let admin = auth
        .user_principal("alice")
        .unwrap()
        .hiding_graphs(&["http://ex/zzz/*".into()])
        .view("graphs", Endpoint::Query)
        .unwrap();
    assert!(
        admin
            .views
            .audit_id()
            .is_some_and(|id| id.contains("alice"))
    );
}

/// The audit records the server writes to `sparkles::audit` while `f` runs on this
/// thread, as JSON.
fn audited(f: impl FnOnce()) -> Vec<serde_json::Value> {
    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::INFO)
        .with_writer(buf.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        f();
    });
    let text = String::from_utf8(buf.0.lock().clone()).unwrap();
    text.lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|j: &serde_json::Value| j["target"] == "sparkles::audit")
        .collect()
}

fn audit_fields(lines: &[serde_json::Value], event: &str) -> Vec<serde_json::Value> {
    lines
        .iter()
        .filter(|j| j["fields"]["event"] == event)
        .map(|j| j["fields"].clone())
        .collect()
}

/// Defining, rebuilding and removing a view are recorded as allowed management, and a
/// caller who sees the dataset but may not manage its views, or a read-only server,
/// is recorded as refused management of the view.
#[test]
fn view_management_is_audited() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = rt.block_on(server());
    let body =
        serde_json::json!({ "query": "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }" }).to_string();
    let send = |method: &str, path: &str, user: &str| {
        rt.block_on(call(
            &s.app,
            method,
            path,
            &[
                ("authorization", &b(user)),
                ("content-type", "application/json"),
            ],
            if method == "PUT" { &body } else { "" },
        ))
    };
    let lines = audited(|| {
        let r = send("PUT", "/api/v1/datasets/graphs/views/managed", "alice");
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
        s.state
            .get("graphs")
            .unwrap()
            .dataset
            .views()
            .wait_built("managed", Duration::from_secs(30))
            .unwrap();
        let r = send(
            "POST",
            "/api/v1/datasets/graphs/views/managed/rebuild",
            "alice",
        );
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        for (method, path) in [
            ("PUT", "/api/v1/datasets/graphs/views/managed"),
            ("POST", "/api/v1/datasets/graphs/views/managed/rebuild"),
            ("DELETE", "/api/v1/datasets/graphs/views/managed"),
        ] {
            let r = send(method, path, "vwide");
            assert_eq!(
                r.status,
                StatusCode::FORBIDDEN,
                "{method} {path}: {}",
                r.text()
            );
        }
        // a caller who does not see the dataset is answered as if it did not exist,
        // and nothing names the view for it
        let r = send("DELETE", "/api/v1/datasets/graphs/views/managed", "vonly");
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
        let r = send("DELETE", "/api/v1/datasets/graphs/views/managed", "alice");
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    });
    for event in ["view_defined", "view_rebuilt", "view_deleted"] {
        let f = audit_fields(&lines, event);
        assert_eq!(f.len(), 1, "{event}: {lines:?}");
        assert_eq!(f[0]["op"], "manage", "{event}");
        assert_eq!(f[0]["decision"], "allow", "{event}");
        assert_eq!(f[0]["dataset"], "graphs", "{event}");
        assert_eq!(f[0]["view"], "managed", "{event}");
        assert!(
            f[0]["principal"].as_str().unwrap().contains("alice"),
            "{event}"
        );
    }
    let denied: Vec<_> = audit_fields(&lines, "view_access")
        .into_iter()
        .filter(|f| f["op"] == "manage")
        .collect();
    assert_eq!(denied.len(), 3, "{denied:?}");
    for f in &denied {
        assert_eq!(f["decision"], "deny", "{f}");
        assert_eq!(f["reason"], "level", "{f}");
        assert_eq!(f["dataset"], "graphs", "{f}");
        assert_eq!(f["view"], "managed", "{f}");
        assert!(f["principal"].as_str().unwrap().contains("vwide"), "{f}");
    }

    // a read-only server refuses every change, and records each refusal
    let ro = build(Fixture {
        extra: users(),
        read_only: true,
        ..Default::default()
    });
    ro.state.attach("graphs", DbType::Memory, None).unwrap();
    let lines = audited(|| {
        for (method, path) in [
            ("PUT", "/api/v1/datasets/graphs/views/managed"),
            ("POST", "/api/v1/datasets/graphs/views/managed/rebuild"),
            ("DELETE", "/api/v1/datasets/graphs/views/managed"),
        ] {
            let r = rt.block_on(call(
                &ro.app,
                method,
                path,
                &[
                    ("authorization", &b("alice")),
                    ("content-type", "application/json"),
                ],
                if method == "PUT" { &body } else { "" },
            ));
            assert_eq!(
                r.status,
                StatusCode::CONFLICT,
                "{method} {path}: {}",
                r.text()
            );
        }
    });
    let denied = audit_fields(&lines, "view_access");
    assert_eq!(denied.len(), 3, "{lines:?}");
    for f in &denied {
        assert_eq!(f["op"], "manage", "{f}");
        assert_eq!(f["decision"], "deny", "{f}");
        assert_eq!(f["reason"], "read-only", "{f}");
        assert_eq!(f["view"], "managed", "{f}");
    }
}

/// The metadata routes report a view's state with the decision on that same
/// definition: a replacement between the two, by a definition the caller may read,
/// leaves the old definition's numbers out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn view_metadata_decides_on_the_state_it_reports() {
    let s = server().await;
    let ds = s.state.get("graphs").unwrap();
    let key = ds.dataset.store().dataset_id().to_string();
    let dataset = ds.dataset.clone();
    let replace = move || {
        let dataset = dataset.clone();
        let once = std::sync::atomic::AtomicBool::new(false);
        let hook: crate::views::hooks::Hook = Arc::new(move || {
            if once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let mut def = sparkles::incr::ViewDef::table(
                "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }".to_string(),
            );
            def.principal = Some("vnarrow".into());
            dataset.views().put("secret-count", def).unwrap();
            dataset
                .views()
                .wait_built("secret-count", Duration::from_secs(30))
                .unwrap();
        });
        hook
    };
    let restore = |s: &AuthServer| {
        let body = serde_json::json!({
            "query": format!("SELECT (COUNT(*) AS ?n) WHERE {{ GRAPH <{SECRET}> {{ ?s ?p ?o }} }}"),
            "principal": "vsec",
        });
        let views = s.state.get("graphs").unwrap().dataset.views();
        let def: sparkles::incr::ViewDef = serde_json::from_value(body).unwrap();
        views.put("secret-count", def).unwrap();
        views
            .wait_built("secret-count", Duration::from_secs(30))
            .unwrap();
    };

    crate::views::hooks::set_after_capture(&key, Some(replace()));
    let r = get_as(
        &s.app,
        "/api/v1/datasets/graphs/views/secret-count",
        Some(&b("vnarrow")),
    )
    .await;
    crate::views::hooks::set_after_capture(&key, None);
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["definition"]["principal"], "vsec", "{j}");
    assert!(j.get("rows").is_none(), "{j}");
    assert!(j.get("stateBytes").is_none(), "{j}");
    // the replacement itself is readable
    let r = get_as(
        &s.app,
        "/api/v1/datasets/graphs/views/secret-count",
        Some(&b("vnarrow")),
    )
    .await;
    assert!(r.json().get("rows").is_some(), "{}", r.text());

    restore(&s);
    crate::views::hooks::set_after_capture(&key, Some(replace()));
    let r = get_as(&s.app, "/api/v1/datasets/graphs/views", Some(&b("vnarrow"))).await;
    crate::views::hooks::set_after_capture(&key, None);
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    let v = j["views"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "secret-count")
        .unwrap();
    assert_eq!(v["definition"]["principal"], "vsec", "{j}");
    assert!(v.get("rows").is_none(), "{j}");
    assert!(v.get("stateBytes").is_none(), "{j}");
}

/// A suspended view's reason names the size of its state, so a caller who may not
/// read the view sees the reason's code only.
#[tokio::test]
async fn a_suspended_view_hides_its_size_from_other_readers() {
    let s = server().await;
    let views = s.state.get("graphs").unwrap().dataset.views();
    let body = serde_json::json!({
        "query": format!("SELECT ?s WHERE {{ GRAPH <{SECRET}> {{ ?s ?p ?o }} }}"),
        "principal": "vsec",
        "memoryBytes": 1,
    });
    let def: sparkles::incr::ViewDef = serde_json::from_value(body).unwrap();
    views.put("tiny", def).unwrap();
    let info = views.wait_built("tiny", Duration::from_secs(30)).unwrap();
    assert!(
        matches!(&info.state, sparkles::incr::ViewState::Suspended { reason } if reason.starts_with("over-budget: ")),
        "{:?}",
        info.state
    );
    for (user, full) in [("vwide", true), ("vnarrow", false)] {
        let r = get_as(&s.app, "/api/v1/datasets/graphs/views/tiny", Some(&b(user))).await;
        assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.text());
        let j = r.json();
        assert_eq!(j["state"], "suspended", "{user}: {j}");
        let reason = j["reason"].as_str().unwrap();
        if full {
            assert!(reason.starts_with("over-budget: "), "{user}: {j}");
        } else {
            assert_eq!(reason, "over-budget", "{user}: {j}");
        }
    }
}

/// An anonymous reader with visibility on a dataset gets a `view_access` audit record
/// with `op=manage, decision=deny, reason=level` when refused PUT, DELETE or rebuild,
/// while a hidden dataset produces no record.
#[test]
fn anonymous_manage_refusal_is_audited() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = build(Fixture::default());
    s.state.attach("graphs", DbType::Memory, None).unwrap();
    let body =
        serde_json::json!({ "query": "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }" }).to_string();
    let anon = |method: &str, path: &str| {
        rt.block_on(call(
            &s.app,
            method,
            path,
            &[("content-type", "application/json")],
            if method == "PUT" { &body } else { "" },
        ))
    };
    let lines = audited(|| {
        for (method, path) in [
            ("PUT", "/api/v1/datasets/public/views/anon-v"),
            ("POST", "/api/v1/datasets/public/views/anon-v/rebuild"),
            ("DELETE", "/api/v1/datasets/public/views/anon-v"),
        ] {
            let r = anon(method, path);
            assert_eq!(
                r.status,
                StatusCode::UNAUTHORIZED,
                "{method} {path} visible: {}",
                r.text()
            );
        }
        for (method, path) in [
            ("PUT", "/api/v1/datasets/graphs/views/anon-v"),
            ("DELETE", "/api/v1/datasets/graphs/views/anon-v"),
            ("POST", "/api/v1/datasets/graphs/views/anon-v/rebuild"),
        ] {
            let r = anon(method, path);
            assert_eq!(
                r.status,
                StatusCode::UNAUTHORIZED,
                "{method} {path} hidden: {}",
                r.text()
            );
        }
    });
    let denied: Vec<_> = audit_fields(&lines, "view_access")
        .into_iter()
        .filter(|f| f["op"] == "manage")
        .collect();
    assert_eq!(
        denied.len(),
        3,
        "three records for the visible dataset: {denied:?}"
    );
    for f in &denied {
        assert_eq!(f["decision"], "deny", "{f}");
        assert_eq!(f["reason"], "level", "{f}");
        assert_eq!(f["dataset"], "public", "{f}");
        assert_eq!(f["view"], "anon-v", "{f}");
    }
}

#[tokio::test]
async fn branch_views_require_authority_on_old_and_new_selectors_and_keep_the_definer() {
    let s = build(Fixture {
        extra: format!(
            r#"
[[users]]
name = "mainadmin"
password = "{}"
[[users.grants]]
dataset = "graphs"
level = "admin"
branches = ["main"]
[[users]]
name = "both"
password = "{}"
[[users.grants]]
dataset = "graphs"
level = "admin"
branches = ["main"]
[[users.grants]]
dataset = "graphs"
level = "admin"
branches = ["dev"]
[[users]]
name = "reader"
password = "{}"
[[users.grants]]
dataset = "graphs"
level = "read"
branches = ["main"]
[[users.grants]]
dataset = "graphs"
level = "read"
branches = ["dev"]
graphs = ["http://ex/a/*"]
"#,
            user_pw("mainadmin"),
            user_pw("both"),
            user_pw("reader")
        ),
        ..Default::default()
    });
    let ds = s.state.attach("graphs", DbType::Memory, None).unwrap();
    ds.dataset
        .create_branch("dev", &Default::default())
        .unwrap();
    let uri = "/api/v1/datasets/graphs/views/scoped";
    let definition = |branches: &[&str]| {
        serde_json::json!({"query":"SELECT ?s WHERE { GRAPH ?g { ?s ?p ?o } }","branches":branches})
            .to_string()
    };
    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(buf.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
    for branches in [vec!["*"], vec!["dev"], vec!["main", "dev"]] {
        let r = call(
            &s.app,
            "PUT",
            uri,
            &[
                ("authorization", &b("mainadmin")),
                ("content-type", "application/json"),
            ],
            &definition(&branches),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    }
    drop(guard);
    let denied = audit_fields(&audit_records(&buf), "view_access");
    assert_eq!(denied.len(), 3, "{denied:?}");
    for record in denied {
        assert_eq!(record["op"], "manage");
        assert_eq!(record["decision"], "deny");
        assert_eq!(record["reason"], "level");
        assert_eq!(record["view"], "scoped");
        assert_eq!(record["dataset"], "graphs");
        assert!(record["principal"].as_str().unwrap().contains("mainadmin"));
    }
    let r = call(
        &s.app,
        "PUT",
        uri,
        &[
            ("authorization", &b("both")),
            ("content-type", "application/json"),
        ],
        &definition(&["main", "dev"]),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        ds.dataset
            .views()
            .get("scoped")
            .unwrap()
            .definition
            .principal
            .as_deref(),
        Some("both")
    );
    let mut restricted = ds.dataset.views().get("scoped").unwrap().definition;
    restricted.principal = Some("reader".into());
    ds.dataset.views().put("restricted", restricted).unwrap();
    let branch = s.state.branch_dataset(&ds, "dev").unwrap();
    branch.dataset.update("INSERT DATA { GRAPH <http://ex/a/1> { <urn:a> <urn:p> 1 } GRAPH <http://ex/b/1> { <urn:b> <urn:p> 2 } }").unwrap();
    assert_eq!(branch.dataset.views().read("scoped").unwrap().rows.len(), 2);
    assert_eq!(
        branch
            .dataset
            .views()
            .read("restricted")
            .unwrap()
            .rows
            .len(),
        1
    );
    for (method, path, body) in [
        ("PUT", uri, definition(&["main"])),
        (
            "POST",
            "/api/v1/datasets/graphs/views/scoped/rebuild",
            String::new(),
        ),
        ("DELETE", uri, String::new()),
    ] {
        let r = call(
            &s.app,
            method,
            path,
            &[
                ("authorization", &b("mainadmin")),
                ("content-type", "application/json"),
            ],
            &body,
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    }
}

/// Dropping the graph changes every branch, so an administrator of the selected branch
/// alone deletes the view and not its triples.
#[tokio::test]
async fn dropping_a_view_graph_needs_admin_on_every_branch() {
    let s = build(Fixture {
        extra: format!(
            r#"
[[users]]
name = "mainadmin"
password = "{}"
[[users.grants]]
dataset = "graphs"
level = "admin"
branches = ["main"]
"#,
            user_pw("mainadmin"),
        ),
        ..Default::default()
    });
    let ds = s.state.attach("graphs", DbType::Memory, None).unwrap();
    ds.dataset
        .update("INSERT DATA { <urn:a> <urn:p> 1 }")
        .unwrap();
    let out = "urn:x-sparkles:view:scoped";
    let as_main = async |method: &str, path: &str, body: &str| {
        call(
            &s.app,
            method,
            path,
            &[
                ("authorization", &b("mainadmin")),
                ("content-type", "application/json"),
            ],
            body,
        )
        .await
    };
    let def = serde_json::json!({
        "query": "CONSTRUCT { ?s <urn:copied> ?o } WHERE { ?s <urn:p> ?o }",
        "mode": "graph",
        "declassify": true,
        "branches": ["main"],
    });
    let uri = "/api/v1/datasets/graphs/views/scoped";
    let r = as_main("PUT", uri, &def.to_string()).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let task = super::wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{:?}", task.message);
    ds.dataset
        .create_branch("dev", &Default::default())
        .unwrap();
    let held = |store: &sparkles::store::Store| store.snapshot().lookup_iri(out).is_some();
    let dev = s.state.branch_dataset(&ds, "dev").unwrap();
    assert!(held(&dev.store));
    let head = dev.store.head_commit().seq;

    let r = as_main("DELETE", &format!("{uri}?dropGraph=true"), "").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert!(ds.dataset.views().get("scoped").is_some());
    assert_eq!(dev.store.head_commit().seq, head);
    let r = as_main("DELETE", uri, "").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    assert_eq!(dev.store.head_commit().seq, head);
}

const PAY: &str = r#"
@prefix ex: <http://ex/> .
ex:ann ex:salary 10 . ex:bea ex:salary 20 . ex:ann ex:name "Ann" .
"#;
const PAY_OUT: &str = "urn:x-sparkles:view:pay";

/// `payreader` reads the whole dataset `pay`, and with `restricted` a protection hides
/// `ex:salary` from everyone below `admin`.
fn pay_users(restricted: bool) -> String {
    let protection = if restricted {
        r#"
[[protections]]
name = "salaries"
dataset = "pay"
predicates = ["http://ex/salary"]
"#
    } else {
        ""
    };
    format!(
        r#"{protection}
[[users]]
name = "payreader"
password = "{}"
datasets = {{ pay = "write" }}
"#,
        super::user_pw("payreader")
    )
}

fn pay_fixture(restricted: bool) -> Fixture {
    Fixture {
        extra: pay_users(restricted),
        ..Default::default()
    }
}

/// A server whose registry holds the dataset `pay`, so that a restart opens it again.
fn pay_server(restricted: bool) -> AuthServer {
    let s = super::build_extra(pay_users(restricted));
    let ds = s.state.create("pay", DbType::Persistent).unwrap();
    super::auth_test_support::load_rdf(&ds.store, PAY, oxrdfio::RdfFormat::Turtle);
    s
}

/// The number of triples of the output graph that `user` reads, now or at commit `at`.
async fn pay_rows(s: &AuthServer, user: &str, at: Option<u64>) -> usize {
    let q = enc(&format!(
        "SELECT ?s ?o WHERE {{ GRAPH <{PAY_OUT}> {{ ?s ?p ?o }} }}"
    ));
    let at = at.map(|c| format!("&at=commit:{c}")).unwrap_or_default();
    let r = call(
        &s.app,
        "GET",
        &format!("/pay/sparql?query={q}{at}"),
        &[("authorization", &b(user)), ("accept", "text/csv")],
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{user} {at}: {}", r.text());
    r.text().lines().count() - 1
}

async fn pay_admin(s: &AuthServer, method: &str, path: &str, body: serde_json::Value) -> R {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    call(
        &s.app,
        method,
        path,
        &[
            ("authorization", &b("alice")),
            ("content-type", "application/json"),
        ],
        &body,
    )
    .await
}

fn pay_view(predicate: &str) -> serde_json::Value {
    serde_json::json!({
        "query": format!("CONSTRUCT {{ ?s <http://ex/copied> ?o }} WHERE {{ ?s <http://ex/{predicate}> ?o }}"),
        "mode": "graph",
    })
}

async fn define(s: &AuthServer, name: &str, def: serde_json::Value) {
    let r = pay_admin(s, "PUT", &format!("/api/v1/datasets/pay/views/{name}"), def).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let task = super::wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{:?}", task.message);
}

/// A protection that hides an input triple also hides what an undeclassified view
/// copied from it, at the head and in the past, with the view and after it is deleted
/// with or without its graph. Installing the protection suspends the views first, also
/// one that has written nothing.
#[tokio::test]
async fn a_new_protection_hides_undeclassified_view_graphs() {
    for drop_graph in [false, true] {
        let s = pay_server(false);
        define(&s, "pay", pay_view("salary")).await;
        define(&s, "bonus", pay_view("bonus")).await;
        let written = super::head(&s.state, "pay");
        assert_eq!(pay_rows(&s, "payreader", None).await, 2);

        s.write_config(&pay_fixture(true));
        s.auth().reload().unwrap();
        for view in ["pay", "bonus"] {
            let r = pay_admin(
                &s,
                "GET",
                &format!("/api/v1/datasets/pay/views/{view}"),
                J::Null,
            )
            .await;
            assert_eq!(r.json()["state"], "suspended", "{}", r.text());
            let reason = r.json()["reason"].as_str().unwrap().to_string();
            assert!(reason.starts_with("declassify-required"), "{reason}");
        }
        let hidden = async |stage: &str| {
            for at in [None, Some(written)] {
                assert_eq!(pay_rows(&s, "payreader", at).await, 0, "{stage} {at:?}");
            }
            assert_eq!(pay_rows(&s, "alice", Some(written)).await, 2, "{stage}");
        };
        hidden("restricted").await;
        let gsp = format!("/pay/data?graph={}", enc(PAY_OUT));
        let r = get_as(&s.app, &gsp, Some(&b("payreader"))).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());

        // neither view writes the rows of a later commit
        let r = update_as(
            &s.app,
            "pay",
            &b("alice"),
            "INSERT DATA { <http://ex/cyd> <http://ex/salary> 30 ; <http://ex/bonus> 1 }",
        )
        .await;
        assert!(r.status.is_success(), "{}", r.text());
        for view in ["pay", "bonus"] {
            let path = format!("/api/v1/datasets/pay/views/{view}/rebuild");
            let r = pay_admin(&s, "POST", &path, J::Null).await;
            assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
            let task = super::wait_task(&s.state, r.json()["task"].as_str().unwrap()).await;
            assert_eq!(task.state, "failed", "{:?}", task.message);
        }
        assert_eq!(pay_rows(&s, "alice", None).await, 2);

        let path = format!("/api/v1/datasets/pay/views/pay?dropGraph={drop_graph}");
        let r = pay_admin(&s, "DELETE", &path, J::Null).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
        hidden("deleted").await;
        let current = if drop_graph { 0 } else { 2 };
        assert_eq!(pay_rows(&s, "alice", None).await, current);
        // the mark survives a restart under the same policy
        let s = s.restart();
        assert_eq!(pay_rows(&s, "payreader", Some(written)).await, 0);

        let body = serde_json::json!({ "graph": PAY_OUT });
        let r = call(
            &s.app,
            "POST",
            "/api/v1/datasets/pay/view-graphs/declassify",
            &[
                ("authorization", &b("payreader")),
                ("content-type", "application/json"),
            ],
            &body.to_string(),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
        let r = pay_admin(
            &s,
            "POST",
            "/api/v1/datasets/pay/view-graphs/declassify",
            body,
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(pay_rows(&s, "payreader", None).await, current);
        assert_eq!(pay_rows(&s, "payreader", Some(written)).await, 2);
    }
}

/// Under a restricting policy a graph view needs `declassify: true`, and both that
/// definition and the later release of a marked graph are recorded in the audit log.
#[test]
fn declassification_is_required_and_audited() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let s = pay_server(true);
    let r = rt.block_on(pay_admin(
        &s,
        "PUT",
        "/api/v1/datasets/pay/views/pay",
        pay_view("salary"),
    ));
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    assert_eq!(r.json()["code"], "declassify-required", "{}", r.text());
    let mut def = pay_view("salary");
    def["declassify"] = true.into();
    let lines = audited(|| rt.block_on(define(&s, "pay", def)));
    let f = audit_fields(&lines, "view_declassified");
    assert_eq!(f.len(), 1, "{lines:?}");
    assert_eq!(f[0]["dataset"], "pay");
    assert_eq!(f[0]["view"], "pay");
    assert_eq!(f[0]["graph"], PAY_OUT);
    assert!(f[0]["query"].as_str().unwrap().contains("salary"));
    assert!(f[0]["principal"].as_str().unwrap().contains("alice"));
    // the released graph is read like any other
    assert_eq!(rt.block_on(pay_rows(&s, "payreader", None)), 2);

    // a graph that was marked before is released by its own request
    let s = pay_server(false);
    rt.block_on(define(&s, "pay", pay_view("salary")));
    let r = rt.block_on(pay_admin(
        &s,
        "DELETE",
        "/api/v1/datasets/pay/views/pay",
        J::Null,
    ));
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text());
    s.write_config(&pay_fixture(true));
    s.auth().reload().unwrap();
    assert_eq!(rt.block_on(pay_rows(&s, "payreader", None)), 0);
    let lines = audited(|| {
        let body = serde_json::json!({ "graph": PAY_OUT });
        let r = rt.block_on(pay_admin(
            &s,
            "POST",
            "/api/v1/datasets/pay/view-graphs/declassify",
            body,
        ));
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    });
    let f = audit_fields(&lines, "view_graph_declassified");
    assert_eq!(f.len(), 1, "{lines:?}");
    assert_eq!(f[0]["graph"], PAY_OUT);
    assert!(f[0]["principal"].as_str().unwrap().contains("alice"));
    assert_eq!(rt.block_on(pay_rows(&s, "payreader", None)), 2);
}
