//! Router tests with private authorization or execution hooks.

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
use sparkles_runtime::auth::{Auth, Peer, hash_password_with};
use std::sync::atomic::Ordering;

mod fixtures;
pub(super) use fixtures::*;

mod algo_view;
mod audit;
mod branches;
mod cli_grants;
mod generation;
pub(super) mod graphs;
mod idp;
mod oidc;
mod views;

/// Make every write of the session store fail until the returned directory, which takes
/// the name of its temporary file, is removed.
fn block_session_writes(s: &AuthServer) -> std::path::PathBuf {
    let blocker = s.dir.path().join("auth/sessions.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    blocker
}

pub(super) async fn wait_task(st: &AppState, id: &str) -> sparkles_runtime::state::Task {
    wait_task_done(st, id, Duration::from_secs(30), Duration::from_millis(20)).await
}
