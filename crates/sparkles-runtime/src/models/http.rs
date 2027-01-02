//! `GET /api/v1/server/models` and `POST /api/v1/server/models/{name}/test` (spec C18 §3.4), for server admins
//! (the route table in `auth/routes.rs`). Neither returns a key. The providers are those
//! of the effective model configuration, which `/api/v1/server/settings/models` changes
//! (spec C19 §11, `crate::settings::server`).

use crate::http::{AdminBody, ApiResult, blocking, err, err_code};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

type St = State<Arc<AppState>>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/server/models", get(list))
        .route("/api/v1/server/models/{name}/test", post(test))
}

/// The providers and role lists, which are empty without `--model-config`, and the bundled
/// model catalog (spec C38), which an administrator may pick models from in either case.
/// `enabled` is `false` while AI features are turned off, which hides no provider.
async fn list(State(st): St) -> Json<Value> {
    let mut out = match st.configured_models() {
        Some(m) => {
            let mut v = m.describe();
            v["configured"] = true.into();
            // the local embedding models and their state (spec F12)
            if let Some(l) = &st.local_models {
                v["local"] = l.describe(&m.config);
                v["modelsDir"] = l.dir().display().to_string().into();
            }
            v
        }
        None => json!({ "configured": false, "providers": [], "roles": {} }),
    };
    out["enabled"] = (!st.outbound.switches.ai_disabled()).into();
    out["catalog"] = super::catalog::description().clone();
    Json(out)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TestBody {
    model: Option<String>,
    timeout_seconds: Option<f64>,
}

/// A short prompt to one pair: its latency, its structured-output level and its tokens.
async fn test(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<Value>> {
    let Some(models) = st.models() else {
        if st.outbound.switches.ai_disabled() {
            return Err(err_code(
                StatusCode::CONFLICT,
                "ai-disabled",
                st.no_models(),
            ));
        }
        return Err(err_code(StatusCode::NOT_FOUND, "no-models", st.no_models()));
    };
    let b: TestBody = if body.iter().all(u8::is_ascii_whitespace) {
        TestBody::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?
    };
    let secs = b.timeout_seconds.unwrap_or(60.0);
    if !(secs.is_finite() && secs > 0.0 && secs <= 600.0) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "timeoutSeconds must be > 0 and ≤ 600",
        ));
    }
    if models.provider(&name).is_none() {
        return Err(err_code(
            StatusCode::NOT_FOUND,
            "unknown-provider",
            format!("no provider named {name:?}"),
        ));
    }
    blocking(move || {
        models
            .test(&name, b.model.as_deref(), Duration::from_secs_f64(secs))
            .map(Json)
            .map_err(|m| err(StatusCode::BAD_REQUEST, m))
    })
    .await
}
