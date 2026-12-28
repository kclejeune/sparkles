//! Router-level HTTP middleware guards (`security_headers`, `restoring_guard`), re-exporting
//! the shared error types and request/dataset helpers from [`sparkles_runtime::http::errors`].

use super::*;
pub use sparkles_runtime::http::errors::*;

/// Headers of every response: `nosniff`, and never in a frame. A response without a
/// policy of its own (all but the UI's pages, `ui::page_csp`) also gets
/// `default-src 'none'`: API responses are data, never a page that runs anything.
pub(crate) async fn security_headers(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use header::HeaderValue;
    // Outside authentication/admission too: an availability read can change at
    // the same data commit, including a previously denied or failed request. An axiom
    // or entity read that names `classification` reads the kept result too, and its
    // refusals by authentication, the rate limiter and the pool are not cached either,
    // while the asserted reads of those routes keep their own caching.
    let kept_read = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|p| kept_route(p.as_str(), req.method(), req.uri()));
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    if kept_read {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.entry(header::X_FRAME_OPTIONS)
        .or_insert(HeaderValue::from_static("DENY"));
    h.entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(
            "default-src 'none'; frame-ancestors 'none'",
        ));
    resp
}

/// The route of graph algorithm runs, which has its own admission and restore guard.
const ALGO_RUN: &str = "/api/v1/datasets/{ds}/algorithms/runs";

/// [`restoring_guard`] for every route but [`ALGO_RUN`], which has its own.
pub(crate) async fn global_restoring_guard(
    st: St,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|m| m.as_str() == ALGO_RUN)
    {
        return next.run(req).await;
    }
    restoring_guard(st, req, next).await
}

/// Answer `503` with `Retry-After: 5` to any request whose `{ds}` is being replaced in
/// place (an in-place restore takes the dataset out of service for the swap), so
/// clients see the old state, the new one, or a retryable error, never a 404.
///
/// A request that passes holds the dataset until its handler answers: the swap waits
/// for such requests before it takes the dataset out of the map, so a handler never
/// looks up a dataset that went missing after this check.
pub(crate) async fn restoring_guard(
    State(st): St,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|m| m.as_str());
    let Some(ds) = sparkles_runtime::obs::ds_param(route, req.uri()) else {
        return next.run(req).await;
    };
    // A rename, delete or replication reseed must close/replace the dataset, so this
    // request cannot retain its handle. The catalog checks reservations and live handles
    // atomically.
    if route
        .and_then(|r| sparkles_runtime::http::catalog::action(r, req.method(), req.uri()))
        .is_some_and(|a| {
            use sparkles_runtime::http::catalog::RestoreLease;
            matches!(
                a.restore_lease,
                RestoreLease::Exclusive | RestoreLease::ByCase
            )
        })
    {
        // A dataset that is opening cannot be renamed or deleted, and one that failed to
        // open cannot be renamed. Once startup has run its steps, which name datasets,
        // deleting one that failed to open frees its name. Only a server that finished
        // startup allows it, since one that drains from `Starting` never ran them. The
        // catalog refuses that delete while the dataset is closed for recovery.
        let deleting = req.method() == axum::http::Method::DELETE
            && st.phase() == sparkles_runtime::obs::Phase::Ready;
        if let sparkles_runtime::state::Lookup::Unavailable(u) = st.lookup(&ds)
            && !(deleting && matches!(u, sparkles_runtime::state::Unavailable::Failed(_)))
        {
            return unavailable_error(&ds, &u).into_response();
        }
        return next.run(req).await;
    }
    #[cfg(test)]
    algo::probe::event(req.extensions(), "restore");
    let checked = st
        .catalog
        .get_for_request(&ds)
        .map(|held| (st.get(&ds), held));
    match checked {
        // a dataset taken offline (Fuseki's `?state=offline`) refuses its services, not
        // the admin routes that name it
        Ok((Some(d), _))
            if d.offline.load(std::sync::atomic::Ordering::Relaxed)
                && route.is_some_and(|r| r.starts_with("/{ds}")) =>
        {
            fuseki::offline_response(&ds)
        }
        // a dataset that startup has not opened, or that failed to open, answers 503
        // (its readiness route reports the state itself)
        Ok((None, _))
            if route != Some("/api/v1/datasets/{ds}/ready")
                && let sparkles_runtime::state::Lookup::Unavailable(u) = st.lookup(&ds) =>
        {
            unavailable_error(&ds, &u).into_response()
        }
        Ok(held) => {
            let resp = next.run(req).await;
            use axum::body::HttpBody;
            if resp.body().size_hint().exact().is_some() {
                resp
            } else {
                sparkles_runtime::state::hold_response(resp, held)
            }
        }
        Err(task) => {
            let body = json!({
                "error": format!("dataset /{ds} is being restored (task {task})"),
                "code": "dataset-restoring",
            });
            let mut r = (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "5")],
                Json(body.clone()),
            )
                .into_response();
            r.extensions_mut().insert(ErrorJson(body));
            r
        }
    }
}
