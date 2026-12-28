//! Dataset administration of the in-memory and persistent SERVICE cache.
use super::*;
use sparkles::store::{ServiceCacheSettings, ServiceCacheStatus};

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/v1/datasets/{ds}/settings/service-cache",
        get(status).put(replace).delete(reset),
    )
}

async fn status(State(st): St, Path(name): Path<String>) -> ApiResult<Json<ServiceCacheStatus>> {
    let ds = dataset(&st, &name)?;
    blocking(move || Ok(Json(ds.store.service_cache_status()?))).await
}

async fn replace(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<ServiceCacheStatus>> {
    let setting = serde_json::from_slice(&body).map_err(|e| {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid SERVICE cache setting: {e}"),
        )
    })?;
    change(st, name, Some(setting)).await
}

async fn reset(State(st): St, Path(name): Path<String>) -> ApiResult<Json<ServiceCacheStatus>> {
    change(st, name, None).await
}

async fn change(
    st: Arc<AppState>,
    name: String,
    setting: Option<ServiceCacheSettings>,
) -> ApiResult<Json<ServiceCacheStatus>> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    blocking(move || {
        ds.store.set_service_cache_settings(setting)?;
        Ok(Json(ds.store.service_cache_status()?))
    })
    .await
}
