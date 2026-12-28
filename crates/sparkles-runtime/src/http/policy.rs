//! Mutability decisions for operations whose effects are known before body extraction.
//! Classification uses Axum's matched template, never a caller-controlled path prefix.
use crate::config::{AuthOperation, Domain, Operation, Operational, Registry};
use crate::http::ApiError;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{Method, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

fn mutation(route: &str, method: &Method, uri: &Uri) -> Option<Operation> {
    use Operation::{Auth, Config, Data, Operational as Admin};
    use Operational::*;
    Some(match (method.as_str(), route) {
        ("POST", "/$/auth/tokens") => Auth(AuthOperation::Mint),
        ("DELETE", "/$/auth/tokens" | "/$/auth/tokens/{id}") => Auth(AuthOperation::Revoke),
        ("POST", "/$/auth/login" | "/$/auth/logout" | "/$/auth/oidc/backchannel-logout")
        | (
            "GET",
            "/$/auth/oidc/login" | "/$/auth/oidc/callback" | "/$/auth/oidc/frontchannel-logout",
        ) => Auth(AuthOperation::Session),
        (
            "POST",
            "/$/auth/device"
            | "/$/auth/device/{user_code}/approve"
            | "/$/auth/device/{user_code}/deny",
        ) => Auth(AuthOperation::DeviceLogin),
        ("POST", "/$/auth/cli/authorize" | "/$/auth/token") => Auth(AuthOperation::CliLogin),
        ("POST", "/api/v1/datasets/{ds}/replication/promote") => Admin(Promote),
        ("POST", "/api/v1/datasets/{ds}/replication/demote") => Admin(Demote),
        ("POST", "/api/v1/datasets/{ds}/replication/pause") => Admin(Pause),
        ("POST", "/api/v1/datasets/{ds}/replication/resume") => Admin(Resume),
        ("POST", "/api/v1/datasets/{ds}/replication/reseed") => Admin(Reseed),
        ("POST", "/api/v1/datasets/{ds}/replication/follow") => Config(Domain::Replication),
        ("PUT" | "DELETE", "/api/v1/server/secrets/{name}") => Config(Domain::Secrets),
        ("PUT" | "PATCH" | "DELETE", "/api/v1/server/settings/{kind}") => {
            let kind = uri.path().rsplit('/').next()?;
            Config(
                match percent_encoding::percent_decode_str(kind)
                    .decode_utf8_lossy()
                    .as_ref()
                {
                    "models" => Domain::Models,
                    "connections" => Domain::Connections,
                    _ => Domain::Settings,
                },
            )
        }
        ("PUT" | "PATCH" | "DELETE", "/api/v1/datasets/{ds}/settings/{kind}") => {
            Config(Domain::Settings)
        }
        (
            "POST" | "PATCH",
            "/api/v1/datasets/{ds}/merge-requests"
            | "/api/v1/datasets/{ds}/change-requests"
            | "/api/v1/datasets/{ds}/merge-requests/{id}"
            | "/api/v1/datasets/{ds}/change-requests/{id}"
            | "/api/v1/datasets/{ds}/merge-requests/{id}/reviews"
            | "/api/v1/datasets/{ds}/change-requests/{id}/reviews"
            | "/api/v1/datasets/{ds}/merge-requests/{id}/merge"
            | "/api/v1/datasets/{ds}/change-requests/{id}/merge",
        ) => Data,
        (
            "POST",
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore"
            | "/$/repositories/{repo}/protected/{backup}/restore",
        ) => Config(Domain::Datasets),
        ("POST", "/$/backup-policies/{policy}/run") => Data,
        ("POST", "/$/repositories" | "/$/backup-policies")
        | ("PUT" | "DELETE", "/$/repositories/{repo}" | "/$/backup-policies/{policy}") => {
            Config(Domain::Backup)
        }
        _ => return None,
    })
}

/// Runs after authorization, so a caller cannot discover a hidden dataset from
/// its lock state, and before admission or acquisition of a restore lease.
pub async fn guard(State(registry): State<Arc<Registry>>, req: Request, next: Next) -> Response {
    if let Some(route) = req.extensions().get::<MatchedPath>()
        && let Some(op) = mutation(route.as_str(), req.method(), req.uri())
        && let Err(refusal) = registry.check(op)
    {
        let mut response = ApiError::from(refusal).into_response();
        let id = req
            .headers()
            .get(&crate::obs::X_REQUEST_ID)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        crate::http::add_request_id(&mut response, id);
        return response;
    }
    next.run(req).await
}
