//! In-process HTTP router tests exercising `sparkles-mcp` routes and internal test hooks.

use super::router;
use crate::state::{AppState, DbType};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value as J;
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

#[cfg(feature = "auth")]
pub(crate) mod auth;
mod mcp;

struct Server {
    _dir: tempfile::TempDir,
    #[allow(dead_code)]
    state: Arc<AppState>,
    app: Router,
}

#[allow(dead_code)]
fn server() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    };
    let state = Arc::new(
        crate::configure_builder(crate::state::AppStateBuilder::new(
            dir.path(),
            opts,
            Duration::from_secs(30),
        ))
        .build()
        .unwrap(),
    );
    let _ = state.attach("ds", DbType::Mem, None).unwrap();
    let app = router(state.clone());
    Server {
        _dir: dir,
        state,
        app,
    }
}

#[allow(dead_code)]
struct Resp {
    status: StatusCode,
    content_type: String,
    body: Vec<u8>,
}

#[allow(dead_code)]
impl Resp {
    fn json(&self) -> J {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[allow(dead_code)]
async fn send(app: &Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        content_type,
        body,
    }
}
