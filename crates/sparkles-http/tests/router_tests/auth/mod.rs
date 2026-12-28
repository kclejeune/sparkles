//! Authenticated requests through the public router.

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
use sparkles_runtime::auth::{Auth, Peer, hash_password_with, token_hash};
use std::sync::atomic::Ordering;

#[path = "../../../src/router_tests/auth/fixtures.rs"]
mod fixtures;
use fixtures::*;

#[cfg(feature = "auth")]
mod acl_canary;
mod certs;
#[cfg(feature = "cypher")]
mod cypher;
#[cfg(feature = "reasoning")]
mod derived_table_cache;
#[cfg(feature = "reasoning")]
mod explain;
#[cfg(feature = "shacl")]
mod forms;
#[cfg(feature = "graphql")]
mod graphql;
mod io_profile;
mod limits;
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
