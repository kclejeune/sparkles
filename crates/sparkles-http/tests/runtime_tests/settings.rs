//! Layered settings (spec C19): the resolution of §4 and the routes of §6, with the
//! acceptance examples that run in the process. `tests/cli_settings.rs` runs the ones
//! that need a server process: the start, SIGHUP and a dataset of `--loc`.

#[allow(unused_imports)]
mod parent_imports {
    pub use anyhow::Context;
    pub use arc_swap::ArcSwap;
    pub use parking_lot::{ArcRwLockReadGuard, Mutex, RawRwLock, RwLock};
    pub use serde::de::DeserializeOwned;
    pub use serde::{Deserialize, Serialize};
    pub use serde_json::{Map, Value, json};
    pub use sparkles_runtime::models::Models;
    pub use sparkles_runtime::settings::merge::{
        at, forbidden_member, leaves, merged, parse_path, path_string, starts_with,
    };
    pub use sparkles_runtime::state::{AppState, Dataset};
    pub use std::collections::{BTreeMap, HashMap};
    pub use std::path::{Path, PathBuf};
    pub use std::sync::Arc;
}
#[allow(unused_imports)]
use parent_imports::*;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sparkles_runtime::settings::*;
use sparkles_runtime::state::DbType;
use tower::ServiceExt;

fn p(s: &str) -> Vec<String> {
    merge::parse_path(s).unwrap()
}

fn declared(v: Value) -> Declared {
    Declared::parse(&v.to_string(), Providers::Unchecked).unwrap()
}

fn src(r: &Resolved, field: &str) -> &'static str {
    r.sources[&p(field)]
}

#[test]
fn layers_and_sources() {
    let d = declared(json!({
        "defaults": {"assistant": {"send": "rows", "budget": {"perRequest": 1000}}},
        "datasets": {"slurp": {"assistant": {"enabled": true, "historyDays": 30}}}
    }));
    let rt = json!({"historyDays": 7, "budget": {"perPrincipalPerDay": 5}});
    let r = resolve(&ASSISTANT, &d, "slurp", rt, Providers::Unchecked);
    assert_eq!(r.status, Ok(()));
    assert_eq!(r.effective["enabled"], true);
    assert_eq!(r.effective["send"], "rows");
    assert_eq!(r.effective["historyDays"], 7);
    assert_eq!(
        r.effective["budget"],
        json!({"perRequest": 1000, "perPrincipalPerDay": 5})
    );
    assert_eq!(src(&r, "enabled"), "declared");
    assert_eq!(src(&r, "send"), "declared");
    assert_eq!(src(&r, "historyDays"), "runtime");
    assert_eq!(src(&r, "budget.perRequest"), "declared");
    assert_eq!(src(&r, "budget.perPrincipalPerDay"), "runtime");
    assert_eq!(src(&r, "ask"), "default");
    assert_eq!(
        r.declared,
        json!({"send": "rows", "budget": {"perRequest": 1000}, "enabled": true, "historyDays": 30})
    );
    // another dataset gets the defaults only
    let r = resolve(&ASSISTANT, &d, "other", json!({}), Providers::Unchecked);
    assert_eq!(r.effective["enabled"], false);
    assert_eq!(r.effective["send"], "rows");
}

#[test]
fn locks_fix_fields_and_mark_runtime_values() {
    let d = declared(json!({
        "defaults": {"assistant": {"send": "schema"}, "locked": ["assistant.send"]},
        "datasets": {"slurp": {"assistant": {"send": "rows"}}}
    }));
    // a dataset entry that sets a locked field keeps it locked at its value
    let r = resolve(
        &ASSISTANT,
        &d,
        "slurp",
        json!({"send": "documents"}),
        Providers::Unchecked,
    );
    assert_eq!(r.effective["send"], "rows");
    assert_eq!(src(&r, "send"), "locked");
    assert_eq!(r.overridden, vec![p("send")]);
    let r = resolve(&ASSISTANT, &d, "x", json!({}), Providers::Unchecked);
    assert_eq!(r.effective["send"], "schema");
    assert!(r.overridden.is_empty());
}

/// `overrides` names each runtime value that is used in place of a different declared
/// value, and leaves out values equal to the declared one, values with no declared
/// value beneath them and locked fields.
#[test]
fn overrides_name_the_declared_values_a_runtime_value_replaces() {
    let d = declared(json!({
        "defaults": {
            "assistant": {"send": "schema", "budget": {"perRequest": 1000}, "historyDays": 30},
            "locked": ["assistant.send"]
        },
        "datasets": {"slurp": {"assistant": {"sendByProvider": {"claude": "schema"}}}}
    }));
    let rt = json!({
        "historyDays": 7,
        "send": "rows",
        "explain": true,
        "budget": {"perRequest": 1000, "perPrincipalPerDay": 5},
        "sendByProvider": {"claude": "rows", "local": "rows"}
    });
    let r = resolve(&ASSISTANT, &d, "slurp", rt, Providers::Unchecked);
    let got: Vec<(String, Value, Value)> = r
        .overrides
        .iter()
        .map(|o| {
            (
                merge::path_string(&o.path),
                o.declared.clone(),
                o.runtime.clone(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("historyDays".into(), json!(30), json!(7)),
            (
                "sendByProvider.claude".into(),
                json!("schema"),
                json!("rows")
            ),
        ]
    );
    let j = r.json("slurp");
    assert_eq!(
        j["overrides"][0],
        json!({"path": "historyDays", "declared": 30, "runtime": 7})
    );
    // the sources are unchanged
    assert_eq!(j["sources"]["historyDays"], "runtime");
    // nothing at runtime, nothing overridden
    let r = resolve(&ASSISTANT, &d, "slurp", json!({}), Providers::Unchecked);
    assert!(r.overrides.is_empty());
    assert_eq!(r.json("slurp")["overrides"], json!([]));
    // a runtime object in place of a declared scalar is reported at the scalar
    let o = overrides_of(&json!({"a": 5}), &json!({"a": {"x": 1}}), &[]);
    assert_eq!(
        o,
        vec![Override {
            path: p("a"),
            declared: json!(5),
            runtime: json!({"x": 1})
        }]
    );
}

/// A6: a file written before layering is a complete runtime layer and gives the same
/// effective object as before.
#[test]
fn a_legacy_file_reads_as_before() {
    let legacy = AssistantSettings {
        enabled: true,
        ingest: true,
        history_days: Some(9),
        ..Default::default()
    };
    let v = serde_json::to_value(&legacy).unwrap();
    let r = resolve(
        &ASSISTANT,
        &Declared::default(),
        "a",
        v,
        Providers::Unchecked,
    );
    let back: AssistantSettings = r.typed("a");
    assert_eq!(back, legacy);
    assert!(
        r.sources.values().all(|s| *s == "runtime"),
        "{:?}",
        r.sources
    );
    let m = sparkles_runtime::assist::MemorySettings {
        agent_graphs: vec!["urn:x:*".into()],
        ..Default::default()
    };
    let r = resolve(
        &MEMORY,
        &Declared::default(),
        "a",
        serde_json::to_value(&m).unwrap(),
        Providers::Unchecked,
    );
    assert_eq!(r.typed::<sparkles_runtime::assist::MemorySettings>("a"), m);
}

use sparkles_runtime::assistant::AssistantSettings;

/// A4 offline: a value the kind does not take, members that name endpoints or keys,
/// unknown kinds and malformed locks fail the file.
#[test]
fn the_settings_file_is_checked() {
    let bad = |v: Value| Declared::parse(&v.to_string(), Providers::Unchecked).unwrap_err();
    let e = bad(json!({"datasets": {"slurp": {"assistant": {"send": "everything"}}}}));
    assert!(e.starts_with("datasets.slurp.assistant:"), "{e}");
    assert!(bad(json!({"defaults": {"assistant": {"roles": {"draft": [{"provider": "a", "model": "m", "endpoint": "http://x"}]}}}})).contains("endpoint"));
    assert!(bad(json!({"defaults": {"apiKey": "k"}})).contains("apiKey"));
    assert!(bad(json!({"defaults": {"assistent": {}}})).contains("unknown settings kind"));
    assert!(bad(json!({"defaults": {"locked": ["assistant"]}})).contains("locked"));
    assert!(bad(json!({"defaults": {"locked": ["assistant.sned"]}})).contains("no member"));
    assert!(
        bad(json!({"defaults": {"memory": {"agentGraphs": ["not an iri"]}}}))
            .contains("defaults.memory")
    );
    assert!(bad(json!({"other": {}})).contains("unknown member"));
    assert!(bad(json!({"server": {"locked": ["assistant.send"]}})).contains("server"));
    // locks of server-wide settings are kept for their kinds
    let d = declared(
        json!({"server": {"locked": ["models.providers.claude.endpoint", "secrets.anthropic"]}}),
    );
    assert_eq!(d.server_locked.len(), 2);
    // with a model configuration, roles must name its providers
    assert!(
        Declared::parse(
            &json!({"defaults": {"assistant": {"roles": {"draft": [{"provider": "nope", "model": "m"}]}}}}).to_string(),
            Providers::Checked(None)
        )
        .is_err()
    );
    assert!(
        Declared::parse(
            &json!({"defaults": {"assistant": {"roles": {"draft": [{"provider": "nope", "model": "m"}]}}}}).to_string(),
            Providers::Unchecked
        )
        .is_ok()
    );
}

// ------------------------------------------------------------------ routes ------

async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value, Option<String>) {
    let res = app.clone().oneshot(req).await.unwrap();
    let s = res.status();
    let etag = res
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let b = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null), etag)
}

fn req(method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    let b = Request::builder().method(method).uri(uri);
    match body {
        Some(v) => b
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

fn state(dir: &std::path::Path, settings: Option<&std::path::Path>) -> Arc<AppState> {
    let mut st = AppState::new(
        dir,
        sparkles::store::StoreOptions::default(),
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    if let Some(f) = settings {
        st.settings = Settings::load(f, None).unwrap();
    }
    Arc::new(st)
}

/// A1 and A5: a declared entry applies to a dataset created later, persistent or in
/// memory, without a restart.
#[tokio::test(flavor = "multi_thread")]
async fn declared_entries_apply_to_new_datasets() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({"datasets": {
            "slurp": {"assistant": {"enabled": true}},
            "scratch": {"memory": {"agentGraphs": ["urn:x-sparkles:agents/*"]}}
        }})
        .to_string(),
    )
    .unwrap();
    let st = state(&dir.path().join("data"), Some(&f));
    let app = crate::router(st.clone());
    let (s, v, _) = send(&app, req("GET", "/api/v1/server/settings", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["unmatched"], json!(["scratch", "slurp"]));
    for (name, kind) in [("slurp", "tdb2"), ("scratch", "mem")] {
        let (s, v, _) = send(
            &app,
            req(
                "POST",
                &format!("/$/datasets?dbName={name}&dbType={kind}"),
                None,
            ),
        )
        .await;
        assert!(s.is_success(), "{s} {v}");
    }
    let (s, v, etag) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/assistant", None),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["effective"]["enabled"], true);
    assert_eq!(v["sources"]["enabled"], "declared");
    assert_eq!(v["runtime"], json!({}));
    assert_eq!(etag.as_deref(), v["etag"].as_str());
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/scratch/settings/memory", None),
    )
    .await;
    assert_eq!(
        v["effective"]["agentGraphs"],
        json!(["urn:x-sparkles:agents/*"])
    );
    assert_eq!(v["sources"]["agentGraphs"], "declared");
    let ds = st.get("scratch").unwrap();
    assert!(
        sparkles_runtime::assist::memory_settings(&st, &ds)
            .is_agent_graph("urn:x-sparkles:agents/a")
    );
    // the older route answers the effective object in its shape
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/assistant", None),
    )
    .await;
    assert_eq!(v["enabled"], true);
    assert!(v["status"].is_object());
    let (_, v, _) = send(&app, req("GET", "/api/v1/server/settings", None)).await;
    assert_eq!(v["unmatched"], json!([]));
    let (s, v, _) = send(&app, req("GET", "/api/v1/datasets/slurp/settings", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["kinds"]["ingest"]["effective"], json!({"keepText": true}));
    let (s, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/other", None),
    )
    .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("unknown-kind"))
    );
}

/// A2: a runtime value outlives a restart and a reload, and clearing it brings back the
/// declared value.
#[tokio::test(flavor = "multi_thread")]
async fn runtime_values_persist_and_reset() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({"datasets": {"slurp": {"assistant": {"historyDays": 30}}}}).to_string(),
    )
    .unwrap();
    {
        let st = state(&data, Some(&f));
        st.create("slurp", DbType::Persistent).unwrap();
        let app = crate::router(st.clone());
        let (s, v, _) = send(
            &app,
            req(
                "PATCH",
                "/api/v1/datasets/slurp/settings/assistant",
                Some(json!({"historyDays": 7})),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["runtime"], json!({"historyDays": 7}));
        // the runtime file holds only the change
        let ds = st.get("slurp").unwrap();
        let file: Value = serde_json::from_slice(
            &std::fs::read(ds.store.root().unwrap().join("assistant.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(file, json!({"format": 1, "historyDays": 7}));
    }
    // a restart
    let st = state(&data, Some(&f));
    let app = crate::router(st.clone());
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/assistant", None),
    )
    .await;
    assert_eq!(v["effective"]["historyDays"], 7);
    assert_eq!(v["sources"]["historyDays"], "runtime");
    // a reload with a changed file
    std::fs::write(
        &f,
        json!({"datasets": {"slurp": {"assistant": {"historyDays": 40, "explain": true}}}})
            .to_string(),
    )
    .unwrap();
    st.settings.reload(None).unwrap();
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/assistant", None),
    )
    .await;
    assert_eq!(v["effective"]["historyDays"], 7);
    assert_eq!(v["effective"]["explain"], true);
    let (s, v, _) = send(
        &app,
        req(
            "DELETE",
            "/api/v1/datasets/slurp/settings/assistant?field=historyDays",
            None,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["effective"]["historyDays"], 40);
    assert_eq!(v["sources"]["historyDays"], "declared");
    let ds = st.get("slurp").unwrap();
    assert!(!ds.store.root().unwrap().join("assistant.json").exists());
    assert_eq!(
        sparkles_runtime::assistant::settings(&st, &ds).history_days,
        Some(40)
    );

    // A4 on a reload: the previous file stays, and the status says why
    std::fs::write(
        &f,
        json!({"datasets": {"slurp": {"assistant": {"send": "everything"}}}}).to_string(),
    )
    .unwrap();
    assert!(st.settings.reload(None).is_err());
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/assistant", None),
    )
    .await;
    assert_eq!(v["effective"]["historyDays"], 40);
    let (_, v, _) = send(&app, req("GET", "/api/v1/server/settings", None)).await;
    assert!(v["error"].as_str().unwrap().contains("everything"), "{v}");
    assert!(v["readAt"].is_string());
}

/// A lock on a field the settings file leaves out holds its default, and restating
/// that default is not a change.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_on_an_implied_default_accepts_restating_it() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({
            "defaults": {"locked": ["memory.retention.requireConsolidated"]},
            "datasets": {"slurp": {"memory": {
                "agentGraphs": ["urn:x:a/*"], "retention": {"after": "365d"}
            }}}
        })
        .to_string(),
    )
    .unwrap();
    let st = state(&dir.path().join("data"), Some(&f));
    st.create("slurp", DbType::Persistent).unwrap();
    let app = crate::router(st.clone());
    let u = "/api/v1/datasets/slurp/settings/memory";
    let (_, v, _) = send(&app, req("GET", u, None)).await;
    assert_eq!(
        v["effective"]["retention"]["requireConsolidated"], true,
        "{v}"
    );
    let body = json!({"retention": {"requireConsolidated": true}});
    let (s, v, _) = send(&app, req("PATCH", u, Some(body))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["runtime"], json!({}), "{v}");
    let body = json!({"retention": {"requireConsolidated": false}});
    let (s, v, _) = send(&app, req("PATCH", u, Some(body))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["code"], "locked-by-config");
}

/// A3, A7 and the semantics of `PUT`.
#[tokio::test(flavor = "multi_thread")]
async fn locks_preconditions_and_put() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({
            "defaults": {"assistant": {"send": "schema"}, "locked": ["assistant.send"]},
            "datasets": {"slurp": {"assistant": {"enabled": true, "budget": {"perRequest": 900}}}}
        })
        .to_string(),
    )
    .unwrap();
    let st = state(&dir.path().join("data"), Some(&f));
    st.create("slurp", DbType::Persistent).unwrap();
    let app = crate::router(st.clone());
    let u = "/api/v1/datasets/slurp/settings/assistant";
    let (s, v, _) = send(&app, req("PATCH", u, Some(json!({"send": "documents"})))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(v["code"], "locked-by-config");
    assert_eq!(v["fields"], json!(["send"]));
    // restating the locked value stores nothing for it
    let (s, v, _) = send(
        &app,
        req(
            "PUT",
            u,
            Some(json!({"enabled": true, "send": "schema", "ingest": true})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // the PUT made the effective object equal to the body: the declared budget is gone
    assert_eq!(
        v["runtime"],
        json!({"ingest": true, "budget": {"perRequest": null}})
    );
    assert_eq!(v["effective"]["budget"], json!({}));
    assert_eq!(v["sources"]["send"], "locked");
    // a PUT that leaves a locked field out keeps its value
    let (s, v, _) = send(&app, req("PUT", u, Some(json!({"enabled": true})))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["runtime"], json!({"budget": {"perRequest": null}}));
    // A7
    let (_, v, etag) = send(&app, req("GET", u, None)).await;
    let etag = etag.unwrap();
    assert_eq!(v["etag"], etag.as_str());
    let patch = |body: Value| {
        Request::builder()
            .method("PATCH")
            .uri(u)
            .header("content-type", "application/json")
            .header("if-match", etag.as_str())
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let (s, v, new) = send(&app, patch(json!({"explain": true}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_ne!(new.as_deref(), Some(etag.as_str()));
    let (s, v, _) = send(&app, patch(json!({"optimize": true}))).await;
    assert_eq!(s, StatusCode::PRECONDITION_FAILED);
    assert_eq!(v["code"], "precondition-failed");
    // invalid values and keys are refused
    let (s, v, _) = send(&app, req("PATCH", u, Some(json!({"rowsForSummary": 0})))).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad-settings"))
    );
    let (s, _, _) = send(&app, req("PATCH", u, Some(json!({"sned": "rows"})))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v, _) = send(
        &app,
        req(
            "PATCH",
            u,
            Some(json!({"roles": {"draft": [{"provider": "p", "model": "m", "apiKey": "k"}]}})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("apiKey"));
    // a role that names no provider of the server
    let (s, _, _) = send(
        &app,
        req(
            "PATCH",
            u,
            Some(json!({"roles": {"draft": [{"provider": "p", "model": "m"}]}})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // DELETE clears the runtime layer
    let (s, v, _) = send(&app, req("DELETE", u, None)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["runtime"], json!({}));
    assert_eq!(v["effective"]["budget"]["perRequest"], 900);
    // The removed legacy PUT route is rejected; canonical PUT enforces locks and updates settings.
    let (legacy_s, _, _) = send(
        &app,
        req(
            "PUT",
            "/$/assistant/slurp",
            Some(json!({"enabled": true, "send": "rows"})),
        ),
    )
    .await;
    assert_eq!(legacy_s, StatusCode::NOT_FOUND);
    let (s, v, _) = send(
        &app,
        req("PUT", u, Some(json!({"enabled": true, "send": "rows"}))),
    )
    .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("locked-by-config"))
    );
    let (s, v, _) = send(
        &app,
        req("PUT", u, Some(json!({"enabled": true, "explain": true}))),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["effective"]["explain"], true);
}

/// A lock added while a runtime value exists ignores the value and reports it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_lock_overrides_a_runtime_value() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(&f, "{}").unwrap();
    let st = state(&dir.path().join("data"), Some(&f));
    st.create("slurp", DbType::Persistent).unwrap();
    let app = crate::router(st.clone());
    let u = "/api/v1/datasets/slurp/settings/assistant";
    let (s, _, _) = send(&app, req("PATCH", u, Some(json!({"send": "rows"})))).await;
    assert_eq!(s, StatusCode::OK);
    std::fs::write(
        &f,
        json!({"defaults": {"locked": ["assistant.send"]}}).to_string(),
    )
    .unwrap();
    st.settings.reload(None).unwrap();
    let (_, v, _) = send(&app, req("GET", u, None)).await;
    assert_eq!(v["effective"]["send"], "schema");
    assert_eq!(v["runtime"], json!({"send": "rows"}));
    assert_eq!(v["overridden"], json!(["send"]));
    assert_eq!(v["sources"]["send"], "locked");
    // another field can still change, and the ignored value stays
    let (s, v, _) = send(&app, req("PATCH", u, Some(json!({"ingest": true})))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["runtime"], json!({"send": "rows", "ingest": true}));
    let ds = st.get("slurp").unwrap();
    assert_eq!(
        sparkles_runtime::assistant::settings(&st, &ds).send,
        sparkles_runtime::assistant::Send::Schema
    );
}

/// A9 in the process: a dataset of `--loc` or `--mem` is declared, and the catalog API
/// does not delete it.
#[tokio::test(flavor = "multi_thread")]
async fn declared_datasets_are_not_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(&dir.path().join("data"), None);
    let loc = dir.path().join("demo");
    st.attach("demo", DbType::Persistent, Some(&loc)).unwrap();
    st.attach("m", DbType::Mem, None).unwrap();
    st.create("made", DbType::Persistent).unwrap();
    let app = crate::router(st.clone());
    let (_, v, _) = send(&app, req("GET", "/$/datasets", None)).await;
    let declared: BTreeMap<String, bool> = v["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["name"].as_str().unwrap().to_string(),
                d["declared"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        declared,
        BTreeMap::from([
            ("demo".into(), true),
            ("m".into(), true),
            ("made".into(), false)
        ])
    );
    let before: Vec<_> = std::fs::read_dir(&loc)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    for name in ["demo", "m"] {
        let (s, v, _) = send(&app, req("DELETE", &format!("/$/datasets/{name}"), None)).await;
        assert_eq!(
            (s, v["code"].as_str()),
            (StatusCode::CONFLICT, Some("declared-dataset"))
        );
        assert!(st.get(name).is_some());
    }
    let after: Vec<_> = std::fs::read_dir(&loc)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(before, after);
    let (s, _, _) = send(&app, req("DELETE", "/$/datasets/made", None)).await;
    assert_eq!(s, StatusCode::OK);
}

/// The model configuration that SIGHUP reads again replaces the one requests start
/// with, and one that does not load leaves the previous in place.
#[tokio::test(flavor = "multi_thread")]
async fn models_reload() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("models.json");
    let write = |role_model: &str| {
        std::fs::write(
            &cfg,
            json!({"models": {
                "providers": {"local": {"kind": "openai", "endpoint": "http://127.0.0.1:9/v1"}},
                "roles": {"draft": [{"provider": "local", "model": role_model}]}
            }})
            .to_string(),
        )
        .unwrap();
    };
    write("a");
    let args = sparkles_runtime::models::ModelArgs {
        model_config: Some(cfg.clone()),
        model_secret: Vec::new(),
        ..Default::default()
    };
    let mut st = AppState::new(
        &dir.path().join("data"),
        sparkles::store::StoreOptions::default(),
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    st.set_models(args.load(Default::default()).unwrap());
    st.settings.set_models_file(Some(cfg.clone()));
    let st = Arc::new(st);
    let held = st.models().unwrap();
    write("b");
    reload(&st, &args);
    let now = st.models().unwrap();
    assert_eq!(
        now.pairs(sparkles_runtime::models::Role::Draft)[0].model,
        "b"
    );
    // a request that started before keeps its configuration
    assert_eq!(
        held.pairs(sparkles_runtime::models::Role::Draft)[0].model,
        "a"
    );
    std::fs::write(&cfg, "{").unwrap();
    reload(&st, &args);
    assert_eq!(
        st.models()
            .unwrap()
            .pairs(sparkles_runtime::models::Role::Draft)[0]
            .model,
        "b"
    );
    let v = st.settings.status_json(&st);
    assert!(v["models"]["error"].is_string(), "{v}");
}

/// The `paths` kind (U09): the path finder's skipped predicates, declared per dataset,
/// changed at runtime, kept in `paths.json` with its format member, and checked.
#[tokio::test(flavor = "multi_thread")]
async fn path_finder_defaults_are_a_dataset_setting() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    let subject = "http://purl.org/dc/terms/subject";
    std::fs::write(
        &f,
        json!({"datasets": {"dbp": {"paths": {"excludedPredicates": [subject]}}}}).to_string(),
    )
    .unwrap();
    let st = state(&dir.path().join("data"), Some(&f));
    st.create("dbp", DbType::Persistent).unwrap();
    st.create("plain", DbType::Persistent).unwrap();
    let app = crate::router(st.clone());
    let (s, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/plain/settings/paths", None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        v["effective"]["excludedPredicates"],
        json!([
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
            "http://www.w3.org/2002/07/owl#sameAs"
        ])
    );
    assert_eq!(v["sources"]["excludedPredicates"], "default");
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/dbp/settings/paths", None),
    )
    .await;
    assert_eq!(v["effective"]["excludedPredicates"], json!([subject]));
    assert_eq!(v["sources"]["excludedPredicates"], "declared");
    // a runtime change, kept in paths.json with its format member
    let both = json!(["http://www.w3.org/1999/02/22-rdf-syntax-ns#type", subject]);
    let (s, v, _) = send(
        &app,
        req(
            "PATCH",
            "/api/v1/datasets/dbp/settings/paths",
            Some(json!({"excludedPredicates": both})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["effective"]["excludedPredicates"], both);
    let ds = st.get("dbp").unwrap();
    let file: Value = serde_json::from_slice(
        &std::fs::read(ds.store.root().unwrap().join("paths.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(file, json!({"format": 1, "excludedPredicates": both}));
    // a value that is not an IRI is refused
    let (s, v, _) = send(
        &app,
        req(
            "PATCH",
            "/api/v1/datasets/dbp/settings/paths",
            Some(json!({"excludedPredicates": ["dc subject"]})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v.to_string().contains("not an absolute IRI"), "{v}");
}

/// The `backup` kind (C21 §5.4): the failures after which a repository is reported,
/// declared for every dataset, changed at runtime, kept in `backup.json` and checked.
#[tokio::test(flavor = "multi_thread")]
async fn the_refresh_threshold_is_a_dataset_setting() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({
            "defaults": {"backup": {"refresh": {"notifyAfterFailures": 5}}},
            "datasets": {"fixed": {"locked": ["backup.refresh.notifyAfterFailures"]}}
        })
        .to_string(),
    )
    .unwrap();
    let st = state(&dir.path().join("data"), Some(&f));
    st.create("wiki", DbType::Persistent).unwrap();
    st.create("fixed", DbType::Persistent).unwrap();
    let app = crate::router(st.clone());
    let (s, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/wiki/settings/backup", None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        v["effective"],
        json!({"refresh": {"notifyAfterFailures": 5}})
    );
    assert_eq!(v["sources"]["refresh.notifyAfterFailures"], "declared");
    let patch = |ds: &str, n: Value| {
        req(
            "PATCH",
            &format!("/api/v1/datasets/{ds}/settings/backup"),
            Some(json!({"refresh": {"notifyAfterFailures": n}})),
        )
    };
    let (s, v, _) = send(&app, patch("wiki", json!(2))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["effective"]["refresh"]["notifyAfterFailures"], 2);
    let ds = st.get("wiki").unwrap();
    let file: Value = serde_json::from_slice(
        &std::fs::read(ds.store.root().unwrap().join("backup.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        file,
        json!({"format": 1, "refresh": {"notifyAfterFailures": 2}})
    );
    for bad in [json!(0), json!(1001), json!(1.5), json!("3")] {
        let (s, v, _) = send(&app, patch("wiki", bad.clone())).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {v}");
    }
    // an array of the members in order is not the object of the schema
    for method in ["PATCH", "PUT"] {
        for bad in [json!([3]), json!([]), json!(3)] {
            let body = json!({ "refresh": bad });
            let (s, v, _) = send(
                &app,
                req(
                    method,
                    "/api/v1/datasets/wiki/settings/backup",
                    Some(body.clone()),
                ),
            )
            .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{method} {body}: {v}");
        }
    }
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/wiki/settings/backup", None),
    )
    .await;
    assert_eq!(v["effective"]["refresh"]["notifyAfterFailures"], 2, "{v}");
    for declared in [
        json!({"defaults": {"backup": {"refresh": [3]}}}),
        json!({"datasets": {"wiki": {"backup": {"refresh": [3]}}}}),
    ] {
        let e = sparkles_runtime::settings::Declared::parse(
            &declared.to_string(),
            sparkles_runtime::settings::Providers::Unchecked,
        )
        .map(|_| ())
        .unwrap_err();
        assert!(e.to_string().contains("refresh: an object"), "{e}");
    }
    let (s, v, _) = send(&app, patch("fixed", json!(2))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
}

/// `memory.scratchBranches.ttl` (item 57): declared or changed at runtime, validated,
/// and kept in `memory.json`, whose format member is 2 only while the file holds it.
#[tokio::test(flavor = "multi_thread")]
async fn scratch_branch_ttl_is_a_dataset_setting() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({"datasets": {"wiki": {"memory": {"scratchBranches": {"ttl": "12h"}}}}}).to_string(),
    )
    .unwrap();
    let st = state(&dir.path().join("data"), Some(&f));
    st.create("wiki", DbType::Persistent).unwrap();
    st.create("plain", DbType::Persistent).unwrap();
    let app = crate::router(st.clone());
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/wiki/settings/memory", None),
    )
    .await;
    assert_eq!(v["effective"]["scratchBranches"]["ttl"], "12h", "{v}");
    assert_eq!(v["sources"]["scratchBranches.ttl"], "declared", "{v}");
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/plain/settings/memory", None),
    )
    .await;
    assert!(v["effective"].get("scratchBranches").is_none(), "{v}");
    // values out of range, in the wrong unit or not durations are refused
    for bad in ["", "0s", "30s", "3651d", "abc", "-1h", "1.5", "12 parsecs"] {
        let (s, v, _) = send(
            &app,
            req(
                "PATCH",
                "/api/v1/datasets/plain/settings/memory",
                Some(json!({"scratchBranches": {"ttl": bad}})),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad:?}: {v}");
        assert!(
            v.to_string().contains("scratchBranches.ttl"),
            "{bad:?}: {v}"
        );
    }
    let (s, v, _) = send(
        &app,
        req(
            "PATCH",
            "/api/v1/datasets/plain/settings/memory",
            Some(json!({"scratchBranches": {"ttl": 3600}})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, v, _) = send(
        &app,
        req(
            "PATCH",
            "/api/v1/datasets/plain/settings/memory",
            Some(json!({"scratchBranches": {"limit": "1h"}})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let plain = st.get("plain").unwrap();
    let file = plain.store.root().unwrap().join("memory.json");
    assert!(!file.exists(), "a refused write stores nothing");
    // a good value is kept in the file as format 2
    for ok in ["1m", "24h", "3650d", "2w", "off"] {
        let (s, v, _) = send(
            &app,
            req(
                "PATCH",
                "/api/v1/datasets/plain/settings/memory",
                Some(json!({"scratchBranches": {"ttl": ok}})),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{ok}: {v}");
        assert_eq!(v["effective"]["scratchBranches"]["ttl"], ok, "{v}");
    }
    let stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        stored,
        json!({"format": 2, "scratchBranches": {"ttl": "off"}})
    );
    // a release that reads format 1 only refuses the file by its version
    sparkles::formats::check_settings("memory.json", &stored).unwrap();
    // without the member the file goes back to format 1, which older releases read
    let (s, v, _) = send(
        &app,
        req(
            "PATCH",
            "/api/v1/datasets/plain/settings/memory",
            Some(json!({"scratchBranches": null, "agentGraphs": ["urn:x:a/*"]})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(stored["format"], 1, "{stored}");
    assert!(stored.get("scratchBranches").is_none(), "{stored}");
}

/// Item 435: `maxPerPrincipal` and `notifyBefore` validate at their bounds, follow the
/// layers and their locks, and make `memory.json` format 3.
#[tokio::test(flavor = "multi_thread")]
async fn scratch_branch_limits_are_layered_settings() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(
        &f,
        json!({
            "defaults": {
                "memory": {"scratchBranches": {"maxPerPrincipal": 5, "notifyBefore": "6h"}},
                "locked": ["memory.scratchBranches.maxPerPrincipal"],
            },
        })
        .to_string(),
    )
    .unwrap();
    let st = state(&dir.path().join("data"), Some(&f));
    st.create("wiki", DbType::Persistent).unwrap();
    let app = crate::router(st.clone());
    let u = "/api/v1/datasets/wiki/settings/memory";
    let (_, v, _) = send(&app, req("GET", u, None)).await;
    assert_eq!(
        v["effective"]["scratchBranches"]["maxPerPrincipal"], 5,
        "{v}"
    );
    assert_eq!(
        v["effective"]["scratchBranches"]["notifyBefore"], "6h",
        "{v}"
    );
    assert_eq!(
        v["sources"]["scratchBranches.maxPerPrincipal"], "locked",
        "{v}"
    );
    // the locked limit refuses a change, the unlocked window takes one
    let patch = |body: Value| req("PATCH", u, Some(body));
    let (s, v, _) = send(
        &app,
        patch(json!({"scratchBranches": {"maxPerPrincipal": 6}})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["code"], "locked-by-config");
    let (s, v, _) = send(
        &app,
        patch(json!({"scratchBranches": {"notifyBefore": "1d"}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        v["effective"]["scratchBranches"]["notifyBefore"], "1d",
        "{v}"
    );
    assert_eq!(
        v["effective"]["scratchBranches"]["maxPerPrincipal"], 5,
        "{v}"
    );
    let ds = st.get("wiki").unwrap();
    let file = ds.store.root().unwrap().join("memory.json");
    let stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(stored["format"], 3, "{stored}");
    sparkles::formats::check_settings("memory.json", &stored).unwrap();
    assert_eq!(
        sparkles_runtime::assist::memory_settings(&st, &ds)
            .scratch_branches
            .and_then(|s| s.max_per_principal),
        Some(5)
    );
    // the bounds, on a dataset whose layers lock nothing of the window
    let checks = |m: &sparkles_runtime::assist::MemorySettings| m.validate();
    let sb = |v: Value| -> sparkles_runtime::assist::MemorySettings {
        serde_json::from_value(json!({"scratchBranches": v})).unwrap()
    };
    for ok in [
        json!({"maxPerPrincipal": 1}),
        json!({"maxPerPrincipal": 65535}),
    ] {
        assert!(checks(&sb(ok.clone())).is_ok(), "{ok}");
    }
    for bad in [
        json!({"maxPerPrincipal": 0}),
        json!({"maxPerPrincipal": 65536}),
    ] {
        let e = checks(&sb(bad.clone())).unwrap_err();
        assert!(e.contains("scratchBranches.maxPerPrincipal"), "{bad}: {e}");
    }
    for ok in ["1m", "6h", "3650d"] {
        assert!(checks(&sb(json!({"notifyBefore": ok}))).is_ok(), "{ok}");
    }
    for bad in ["59s", "3651d", "off", "", "6 hours"] {
        let e = checks(&sb(json!({"notifyBefore": bad}))).unwrap_err();
        assert!(e.contains("scratchBranches.notifyBefore"), "{bad}: {e}");
    }
    // a negative or fractional limit is not a number of branches
    for bad in [json!(-1), json!(1.5), json!("2")] {
        let v = json!({"scratchBranches": {"maxPerPrincipal": bad}});
        assert!(serde_json::from_value::<sparkles_runtime::assist::MemorySettings>(v).is_err());
    }
}

#[test]
fn a_repair_setting_can_be_locked() {
    let d = declared(json!({
        "defaults": {"assistant": {"repairs": {"drafts": 1}}, "locked": ["assistant.repairs.drafts"]},
    }));
    let r = resolve(
        &ASSISTANT,
        &d,
        "slurp",
        json!({"repairs": {"drafts": 3, "shapeCheck": true}}),
        Providers::Unchecked,
    );
    assert_eq!(r.effective["repairs"]["drafts"], 1);
    assert_eq!(r.effective["repairs"]["shapeCheck"], true);
}

#[cfg(feature = "reasoning")]
#[tokio::test]
async fn query_reasoning_lock_protects_the_saved_policy_across_reload() {
    use sparkles_runtime::reasoning::configure_query;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    std::fs::write(&file, "{}").unwrap();
    let st = state(&dir.path().join("data"), Some(&file));
    st.create("one", DbType::Persistent).unwrap();
    st.create("two", DbType::Mem).unwrap();
    let app = crate::router(st.clone());
    let path = "/api/v1/datasets/one/settings/reason-query";
    let policy = json!({"default": "demand", "profile": "rdfs-simple"});
    let (status, _, _) = send(&app, req("PUT", path, Some(policy.clone()))).await;
    assert_eq!(status, StatusCode::OK);
    let ds = st.get("one").unwrap();
    let revision = ds.dataset.query_config_revision();
    let reload = |v: Value| {
        std::fs::write(&file, v.to_string()).unwrap();
        st.settings.reload(None)
    };
    reload(json!({"datasets":{"one":{"locked":["queryReasoning"]}}})).unwrap();
    configure_query(&st, "two=rdfs").unwrap();
    configure_query(&st, "one=rdfs-simple").unwrap();
    // The saved file adds the format field that a fresh HTTP policy omits.
    let saved = sparkles::reasoning::setting::read(ds.store.root().unwrap()).unwrap();
    for identical in [policy.clone(), json!(saved)] {
        let (status, body, _) = send(&app, req("PUT", path, Some(identical))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    for request in [
        req("PUT", path, Some(json!({"default":"false"}))),
        req("DELETE", path, None),
    ] {
        let (status, body, _) = send(&app, request).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "locked-by-config");
        assert!(body["error"].as_str().unwrap().ends_with("for /one"));
    }
    assert!(
        configure_query(&st, "one=owl-rl")
            .unwrap_err()
            .to_string()
            .contains("queryReasoning")
    );
    assert_eq!(ds.dataset.query_config_revision(), revision);
    let (status, body, _) = send(&app, req("GET", path, None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["default"], policy["default"]);
    assert_eq!(body["profile"], policy["profile"]);
    reload(json!({"defaults":{"locked":["queryReasoning"]}})).unwrap();
    assert!(reload(json!({"defaults":{"locked":["queryReasoning.profile"]}})).is_err());
    assert!(configure_query(&st, "two=owl-rl").is_err());
    let bad_lock = reload(json!({"defaults":{"locked":["missing.field"]}})).unwrap_err();
    assert!(bad_lock.contains("queryReasoning"));
    reload(json!({})).unwrap();
    assert_eq!(
        send(&app, req("DELETE", path, None)).await.0,
        StatusCode::OK
    );
    assert!(ds.dataset.query_reasoning().is_none());
}

/// Item 52: each runtime change is recorded with its author, fields and values, newest
/// first, across a restart, and an unchanged value records nothing.
#[tokio::test(flavor = "multi_thread")]
async fn settings_changes_are_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    {
        let st = state(&data, None);
        st.create("slurp", DbType::Persistent).unwrap();
        let app = crate::router(st);
        let (s, v, _) = send(
            &app,
            req("GET", "/api/v1/datasets/slurp/settings/history", None),
        )
        .await;
        assert_eq!((s, &v["entries"]), (StatusCode::OK, &json!([])), "{v}");
        for (method, uri, body) in [
            (
                "PATCH",
                "/api/v1/datasets/slurp/settings/assistant",
                json!({"historyDays": 7}),
            ),
            (
                "PATCH",
                "/api/v1/datasets/slurp/settings/assistant",
                json!({"historyDays": 7}),
            ),
            (
                "PATCH",
                "/api/v1/datasets/slurp/settings/assistant",
                json!({"historyDays": 9, "send": "rows"}),
            ),
            (
                "PUT",
                "/api/v1/datasets/slurp/settings/reason-query",
                json!({"default": "demand", "profile": "rdfs-simple"}),
            ),
        ] {
            let (s, v, _) = send(&app, req(method, uri, Some(body))).await;
            assert_eq!(s, StatusCode::OK, "{uri}: {v}");
        }
        let (s, _, _) = send(
            &app,
            req(
                "POST",
                "/slurp/prefixes?prefix=ex&uri=http%3A%2F%2Fe%2F",
                Some(json!({})),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        // a refused change is not one
        let (s, _, _) = send(
            &app,
            req(
                "PATCH",
                "/api/v1/datasets/slurp/settings/assistant",
                Some(json!({"send": "everything"})),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
    let st = state(&data, None);
    let app = crate::router(st.clone());
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/history", None),
    )
    .await;
    let entries = v["entries"].as_array().unwrap();
    let kinds: Vec<_> = entries
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["prefixes", "queryReasoning", "assistant", "assistant"],
        "{v}"
    );
    assert_eq!(
        entries[0]["changes"],
        json!([{"key": "ex", "new": "http://e/"}])
    );
    assert_eq!(
        entries[2]["changes"],
        json!([
            {"key": "historyDays", "old": 7, "new": 9},
            {"key": "send", "new": "rows"},
        ])
    );
    assert_eq!(
        entries[3]["changes"],
        json!([{"key": "historyDays", "new": 7}])
    );
    for e in entries {
        assert_eq!(e["layer"], "runtime");
        assert!(e["author"].is_string() && e["time"].is_string(), "{e}");
    }
    let (_, v, _) = send(
        &app,
        req(
            "GET",
            "/api/v1/datasets/slurp/settings/history?kind=assistant&limit=1",
            None,
        ),
    )
    .await;
    assert_eq!(v["entries"], json!([entries[2]]));
    assert_eq!(v["truncated"], true);
    for bad in ["limit=0", "limit=1001", "kind=nope", "other=1"] {
        let (s, _, _) = send(
            &app,
            req(
                "GET",
                &format!("/api/v1/datasets/slurp/settings/history?{bad}"),
                None,
            ),
        )
        .await;
        assert!(s.is_client_error(), "{bad}: {s}");
    }

    // a log of a newer release is refused, and so is the change it would have to record
    let ds = st.get("slurp").unwrap();
    let file = ds.store.root().unwrap().join("settings-log.jsonl");
    std::fs::write(&file, "{\"format\":2}\n").unwrap();
    let (s, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/history", None),
    )
    .await;
    assert!(s.is_server_error(), "{s} {v}");
    assert!(
        v["error"].as_str().unwrap().contains("newer release"),
        "{v}"
    );
    let (s, v, _) = send(
        &app,
        req(
            "PATCH",
            "/api/v1/datasets/slurp/settings/assistant",
            Some(json!({"historyDays": 1})),
        ),
    )
    .await;
    assert!(!s.is_success(), "{v}");
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/assistant", None),
    )
    .await;
    assert_eq!(v["effective"]["historyDays"], 9);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"format\":2}\n");
}

/// The user information of a URL that names a member is on neither the disk nor the wire.
#[tokio::test(flavor = "multi_thread")]
async fn the_settings_history_redacts_user_information_in_names() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path(), None);
    let app = crate::router(st.clone());
    st.create("slurp", DbType::Persistent).unwrap();
    for password in ["pa55", "0ther"] {
        let agent = format!("https://me:{password}@agents.example/x");
        let (s, v, _) = send(
            &app,
            req(
                "PUT",
                "/api/v1/datasets/slurp/settings/memory",
                Some(json!({"agents": {agent: {"sparqlUpdates": "review"}}})),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    let (s, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/slurp/settings/history", None),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["entries"].as_array().unwrap().len(), 2, "{v}");
    let ds = st.get("slurp").unwrap();
    let file = ds.store.root().unwrap().join("settings-log.jsonl");
    let disk = std::fs::read_to_string(file).unwrap();
    for text in [v.to_string(), disk] {
        assert!(text.contains("https://[redacted]@agents"), "{text}");
        for secret in ["me:", "pa55", "0ther"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
}

/// An in-memory dataset keeps its settings history in memory, and a new dataset under
/// its name starts an empty one.
#[tokio::test(flavor = "multi_thread")]
async fn an_in_memory_dataset_has_a_settings_history() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path(), None);
    st.create("m", DbType::Mem).unwrap();
    let app = crate::router(st.clone());
    let (s, v, _) = send(
        &app,
        req(
            "PATCH",
            "/api/v1/datasets/m/settings/assistant",
            Some(json!({"historyDays": 3})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, v, _) = send(
        &app,
        req("GET", "/api/v1/datasets/m/settings/history", None),
    )
    .await;
    assert_eq!(v["entries"][0]["changes"][0]["new"], 3, "{v}");
}
