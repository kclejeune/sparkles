//! Shared fixtures, authenticated request helpers, model wiring, and audit capture for
//! `http::router_tests::auth`.
#![allow(dead_code)]

use super::{AuthServer, Buf, Fixture, R, b, build, call, config_text, hash_password_with};
use crate::auth::Auth;
use crate::http::router;
use crate::http::router_tests::{enc, load_rdf};
use crate::state::{AppState, DbType};
use axum::Router;
use axum::http::StatusCode;
use serde_json::{Value as J, json};
use sparkles::store::StoreOptions;
use std::sync::Arc;
use std::time::Duration;

/// Fast argon2id password hash for test fixtures.
pub(super) fn pw_hash(pw: &str) -> String {
    hash_password_with(pw, 8, 1, 1).unwrap()
}

/// Fast argon2id hash for the conventional test password `"{name}-pw"`.
pub(super) fn user_pw(name: &str) -> String {
    pw_hash(&format!("{name}-pw"))
}

/// Build an [`AuthServer`] with the default fixture plus `extra` TOML configuration.
pub(super) fn build_extra(extra: impl Into<String>) -> AuthServer {
    build(Fixture {
        extra: extra.into(),
        ..Default::default()
    })
}

/// Build an [`AuthServer`] with `extra` TOML, attach `ds_name` of type `kind`, and load RDF `data`.
pub(super) fn build_with_dataset(
    extra: impl Into<String>,
    ds_name: &str,
    kind: DbType,
    data: &str,
    format: oxrdfio::RdfFormat,
) -> AuthServer {
    let s = build_extra(extra);
    let ds = s.state.attach(ds_name, kind, None).unwrap();
    load_rdf(&ds.store, data, format);
    s
}

/// Build an authenticated server with custom [`StoreOptions`] and only `ds_name` attached
/// (without the default `wiki`/`team-a`/`secret`/`public` datasets).
pub(super) fn build_custom_auth(
    extra: impl Into<String>,
    opts: StoreOptions,
    ds_name: &str,
    data: &str,
    format: oxrdfio::RdfFormat,
) -> (tempfile::TempDir, Arc<AppState>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture {
        extra: extra.into(),
        ..Default::default()
    };
    let config = dir.path().join("auth.toml");
    std::fs::write(&config, config_text(&f)).unwrap();
    let builder = crate::state::AppStateBuilder::new(dir.path(), opts, Duration::from_secs(30));
    #[cfg(feature = "mcp")]
    let builder = sparkles_assist::configure_builder(builder);
    let mut st = builder.build().unwrap();
    st.auth = Some(Arc::new(Auth::open(&config, dir.path()).unwrap().0));
    let st = Arc::new(st);
    let ds = st.attach(ds_name, DbType::Mem, None).unwrap();
    load_rdf(&ds.store, data, format);
    st.set_phase(crate::obs::Phase::Ready);
    let app = router(st.clone());
    (dir, st, app)
}

/// Send an `application/json` request with an optional raw `Authorization` header value.
pub(super) async fn call_json_auth(
    app: &Router,
    method: &str,
    uri: &str,
    auth: Option<&str>,
    body: &str,
) -> R {
    match auth {
        Some(a) => {
            call(
                app,
                method,
                uri,
                &[("authorization", a), ("content-type", "application/json")],
                body,
            )
            .await
        }
        None => {
            call(
                app,
                method,
                uri,
                &[("content-type", "application/json")],
                body,
            )
            .await
        }
    }
}

/// Send an `application/json` request authenticated as Basic user `user` (`"{user}-pw"`).
pub(super) async fn call_json_user(
    app: &Router,
    method: &str,
    uri: &str,
    user: &str,
    body: &str,
) -> R {
    call_json_auth(app, method, uri, Some(&b(user)), body).await
}

pub(super) async fn post_json_user(app: &Router, user: &str, uri: &str, body: &str) -> R {
    call_json_user(app, "POST", uri, user, body).await
}

pub(super) async fn put_json_user(app: &Router, user: &str, uri: &str, body: &str) -> R {
    call_json_user(app, "PUT", uri, user, body).await
}

pub(super) async fn patch_json_user(app: &Router, user: &str, uri: &str, body: &str) -> R {
    call_json_user(app, "PATCH", uri, user, body).await
}

pub(super) async fn delete_as(app: &Router, uri: &str, auth: &str) -> R {
    call(app, "DELETE", uri, &[("authorization", auth)], "").await
}

/// Execute `GET /{ds}/sparql?query=...` as `user` with `Accept: text/csv`, returning sorted
/// data rows (excluding the CSV header).
pub(super) async fn sparql_csv_rows(
    app: &Router,
    ds: &str,
    user: &str,
    query: &str,
) -> Result<Vec<String>, (StatusCode, String)> {
    let r = call(
        app,
        "GET",
        &format!("/{ds}/sparql?query={}", enc(query)),
        &[("authorization", &b(user)), ("accept", "text/csv")],
        "",
    )
    .await;
    if r.status != StatusCode::OK {
        return Err((r.status, r.text()));
    }
    let mut v: Vec<String> = r.text().lines().skip(1).map(str::to_string).collect();
    v.sort();
    Ok(v)
}

/// Execute `POST {uri}` with `Content-Type: application/sparql-query` and
/// `Accept: application/sparql-results+json` as Basic user `user`.
pub(super) async fn sparql_post_json(app: &Router, uri: &str, user: &str, query: &str) -> R {
    call(
        app,
        "POST",
        uri,
        &[
            ("authorization", &b(user)),
            ("content-type", "application/sparql-query"),
            ("accept", "application/sparql-results+json"),
        ],
        query,
    )
    .await
}

/// Parse all `sparkles::audit` JSON log lines recorded in `buf`.
pub(super) fn audit_records(buf: &Buf) -> Vec<J> {
    String::from_utf8(buf.0.lock().clone())
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<J>(line).ok())
        .filter(|record| record["target"] == "sparkles::audit")
        .collect()
}

/// Run `run` under a JSON tracing subscriber and return its result with captured
/// `sparkles::audit` records.
pub(super) fn capture_audit<T>(run: impl FnOnce() -> T) -> (T, Vec<J>) {
    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_current_span(true)
        .with_span_list(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(buf.clone())
        .finish();
    let result = tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        run()
    });
    (result, audit_records(&buf))
}

/// Build a [`crate::models::Models`] wired to a local mock OpenAI endpoint with private
/// outbound access enabled for the requested `roles`.
pub(super) fn mock_models(
    url: &str,
    provider: &str,
    roles: &[&str],
    structured_output: bool,
) -> Arc<crate::models::Models> {
    let mut prov = json!({
        "kind": "openai",
        "endpoint": url,
        "requestTimeoutSecs": 5,
        "allowedModels": ["m"]
    });
    if structured_output {
        prov["structuredOutput"] = json!("json-schema");
    }
    let pair = json!({ "provider": provider, "model": "m" });
    let mut role_map = serde_json::Map::new();
    for role in roles {
        role_map.insert((*role).to_string(), json!([pair]));
    }
    let cfg = json!({
        "providers": { provider: prov },
        "roles": role_map,
    });
    Arc::new(crate::models::Models::new(
        crate::models::ModelsConfig::parse(&cfg.to_string()).unwrap(),
        Default::default(),
        sparkles::outbound::OutboundPolicy {
            allow_private: true,
            ..Default::default()
        },
    ))
}

/// Write `settings_json` to a temporary `settings.json`, load its declared settings, and
/// install them on `state` for test drift scenarios.
pub(super) fn replace_declared_settings(state: &AppState, settings_json: &J) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("settings.json");
    std::fs::write(&f, settings_json.to_string()).unwrap();
    let declared = crate::settings::Settings::load(&f, None)
        .unwrap()
        .declared();
    state.settings.replace_declared_for_test(declared);
    dir
}
