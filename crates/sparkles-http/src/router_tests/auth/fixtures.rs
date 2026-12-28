use super::*;

pub(super) async fn cancel_task_as(app: &Router, uri: &str, auth: &str) -> R {
    call(
        app,
        "POST",
        &format!("{uri}/cancel"),
        &[("authorization", auth)],
        "",
    )
    .await
}

pub(super) fn open_state(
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

pub(crate) fn auth_server() -> AuthServer {
    build(Fixture::default())
}

pub(crate) fn build_extra(extra: impl Into<String>) -> AuthServer {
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

/// `POST /api/v1/auth/tokens` with a JSON body as `auth` (an `Authorization` value) or a
/// session (`cookie`, `csrf`).
pub(super) async fn mint_as(app: &Router, creds: &[(&str, &str)], body: &str) -> R {
    let mut h = vec![("content-type", "application/json")];
    h.extend_from_slice(creds);
    call(app, "POST", "/api/v1/auth/tokens", &h, body).await
}
