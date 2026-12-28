//! Auth and runtime-hook router tests that live in `sparkles-http` so auth test hooks
//! remain strictly `#[cfg(test)]`.

use super::*;
#[allow(unused_imports)]
pub(super) use crate::auth_test_support::{
    self, ASK, AuthServer, Buf, Fixture, INSERT, R, audit_records, b, basic, bearer, call,
    call_from, call_json_auth, call_json_user, capture_audit, config_text, csrf_of, default_peer,
    delete_as, get_as, head, metric, mock_models, names, password_session, patch_json_user,
    post_json_user, put_json_user, pw_hash, replace_declared_settings, sparql_csv_rows,
    sparql_post_json, t_etl, t_old, t_prom, tok, update_as, user_pw,
};
use axum::extract::ConnectInfo;
use axum::http::HeaderMap;
use base64::Engine;
use sparkles_runtime::auth::{Auth, Peer, hash_password_with, token_hash};
use std::sync::atomic::Ordering;

async fn cancel_task_as(app: &Router, uri: &str, auth: &str) -> R {
    call(
        app,
        "POST",
        &format!("{uri}/cancel"),
        &[("authorization", auth)],
        "",
    )
    .await
}

#[cfg(feature = "auth")]
mod acl_canary;
mod algo_view;
mod audit;
mod branches;
mod certs;
mod cli_grants;
#[cfg(feature = "cypher")]
mod cypher;
#[cfg(feature = "reasoning")]
mod derived_table_cache;
#[cfg(feature = "reasoning")]
mod explain;
#[cfg(feature = "shacl")]
mod forms;
mod generation;
#[cfg(feature = "graphql")]
mod graphql;
pub(super) mod graphs;
mod idp;
mod io_profile;
mod limits;
mod oidc;
#[cfg(feature = "ontology")]
mod ontology;
mod overview;
mod paths;
mod progress;
mod proxy;
#[cfg(feature = "reasoning")]
mod read_receipt;
mod refused;
mod rename;
mod sessions;
mod sources;
mod startup;
mod stored_queries;
mod tasks;
mod tokens;
pub(super) mod triples;
mod views;

/// Make every write of the session store fail until the returned directory, which takes
/// the name of its temporary file, is removed.
fn block_session_writes(s: &AuthServer) -> std::path::PathBuf {
    let blocker = s.dir.path().join("auth/sessions.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    blocker
}

fn open_state(
    dir: &std::path::Path,
    config: &std::path::Path,
    f: &Fixture,
) -> (Arc<AppState>, Router) {
    auth_test_support::open_state_with(
        dir,
        config,
        f,
        |d| auth_test_support::default_app_state(d, StoreOptions::default()),
        |_, _| {},
        router,
    )
}

pub(super) fn build(f: Fixture) -> AuthServer {
    AuthServer::build(f, open_state)
}

pub(super) fn auth_server() -> AuthServer {
    build(Fixture::default())
}

pub(super) fn build_extra(extra: impl Into<String>) -> AuthServer {
    auth_test_support::build_extra_with(extra, open_state)
}

pub(super) fn build_with_dataset(
    extra: impl Into<String>,
    ds_name: &str,
    kind: DbType,
    data: &str,
    format: oxrdfio::RdfFormat,
) -> AuthServer {
    auth_test_support::build_with_dataset_and(extra, ds_name, kind, data, format, open_state)
}

pub(super) fn build_custom_auth(
    extra: impl Into<String>,
    opts: StoreOptions,
    ds_name: &str,
    data: &str,
    format: oxrdfio::RdfFormat,
) -> (tempfile::TempDir, Arc<AppState>, Router) {
    auth_test_support::build_custom_auth_with(
        extra,
        opts,
        ds_name,
        data,
        format,
        auth_test_support::default_app_state,
        router,
    )
}

pub(super) async fn wait_task(st: &AppState, id: &str) -> sparkles_runtime::state::Task {
    wait_task_done(st, id, Duration::from_secs(30), Duration::from_millis(20)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn login_cost_is_bounded() {
    let s = auth_server();
    let auth = s.state.auth.clone().unwrap();
    let verifications = || auth.metrics.password_verifications.load(Ordering::Relaxed);
    let before = verifications();
    let mut handles = Vec::new();
    for _ in 0..50 {
        let app = s.app.clone();
        handles.push(tokio::spawn(async move {
            get_as(&app, &format!("/wiki{ASK}"), Some(&b("bob")))
                .await
                .status
        }));
    }
    for h in handles {
        assert_eq!(h.await.unwrap(), StatusCode::OK);
    }
    assert_eq!(verifications() - before, 1);

    // a failure costs every request a verification of its own; one client has at most
    // its share of the verification queue, so the guesses go in waves of that size (more
    // at once would be refused as busy, which `one_network_cannot_fill_the_verification_queue`
    // covers)
    let before = verifications();
    let wave = auth.verifications_per_client();
    for _ in 0..50usize.div_ceil(wave) {
        let mut handles = Vec::new();
        for _ in 0..wave {
            let app = s.app.clone();
            handles.push(tokio::spawn(async move {
                get_as(&app, &format!("/wiki{ASK}"), Some(&basic("nobody", "x")))
                    .await
                    .status
            }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap(), StatusCode::UNAUTHORIZED);
        }
    }
    assert_eq!(
        verifications() - before,
        (50usize.div_ceil(wave) * wave) as u64
    );
}

#[tokio::test]
async fn resolved_settings_dispatch_errors_preserve_dataset_visibility() {
    let s = auth_server();
    for (method, kind, status) in [
        ("GET", "unknown", StatusCode::NOT_FOUND),
        ("PATCH", "quota", StatusCode::METHOD_NOT_ALLOWED),
        ("POST", "quota", StatusCode::METHOD_NOT_ALLOWED),
        ("PUT", "quota", StatusCode::FORBIDDEN),
    ] {
        let r = call(
            &s.app,
            method,
            &format!("/api/v1/datasets/wiki/settings/{kind}"),
            &[("authorization", &b("bob"))],
            "",
        )
        .await;
        assert_eq!(r.status, status, "{method} {kind} {}", r.text());
    }
    let r = get_as(
        &s.app,
        "/api/v1/datasets/secret/settings/unknown",
        Some(&b("bob")),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}
