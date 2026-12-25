//! Runs of governed metrics over HTTP (item 1328): `/{ds}/queries/{name}` of a definition
//! with a metric answers one JSON document with the values, the version of the definition
//! and the commit they were computed on.

use super::{J, SPARKLES_QUERY_DIGEST, SPARKLES_QUERY_VERSION};
use crate::{ApiError, ApiResult, Params, blocking, err, history};
use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use sparkles::stored::Stored;
use sparkles::stored::metric::BY;
use sparkles_runtime::auth::{Endpoint, Principal};
use sparkles_runtime::http::caller::CallerContext;
use sparkles_runtime::state::{AppState, Dataset};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Request parameters of a query that would change what a governed value means.
const REFUSED: &[&str] = &[
    "default-graph-uri",
    "named-graph-uri",
    "reasoning",
    "reasoningProfile",
    "maxDerived",
    "aggregate-errors",
];

fn bad(message: impl Into<String>) -> ApiError {
    err(StatusCode::BAD_REQUEST, message.into())
}

/// The dimensions of a run: `by` once with commas, repeated, or as a JSON array.
fn dimensions(given: Option<J>) -> ApiResult<Vec<String>> {
    let items = match given {
        None | Some(J::Null) => Vec::new(),
        Some(J::Array(a)) => a,
        Some(v) => vec![v],
    };
    let mut out = Vec::new();
    for v in items {
        let J::String(s) = v else {
            return Err(bad("by must name dimensions as strings"));
        };
        out.extend(
            s.split(',')
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map(str::to_string),
        );
    }
    Ok(out)
}

/// Run the metric of `stored` for `p` with the values `given`, which include `by`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    p: Principal,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    name: String,
    stored: Stored,
    mut given: BTreeMap<String, J>,
) -> ApiResult {
    if let Some(k) = REFUSED.iter().find(|k| params.has(k)) {
        return Err(bad(format!(
            "a metric is evaluated under its own definition, so {k} does not apply"
        )));
    }
    if let Some(f) = ["format", "output", "results"]
        .iter()
        .find_map(|k| params.get(k))
        .filter(|f| *f != "json")
    {
        return Err(bad(format!("a metric answers json, not {f}")));
    }
    let by = dimensions(given.remove(BY))?;
    let bindings = ds.dataset.queries().bind_stored(&stored, &given)?;
    let mut opts = CallerContext::for_caller(&st, &ds, &p).options(&params, Endpoint::Query);
    crate::query_reasoning(&st, &ds, &params, &mut opts)?;
    crate::budgets::Overrides::parse(&params)?.apply(&mut opts);
    let at = history::at_param(&params)?;
    // a client that disconnects drops this future, which stops the run
    let (cancel, guard) = crate::cancel_on_drop();
    let id = headers
        .get(&sparkles_runtime::obs::X_REQUEST_ID)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(sparkles_runtime::obs::new_request_id);
    let _running = st.running.register(&p, &ds, id, guard, &mut opts);
    opts.cancel = Some(cancel);
    sparkles_runtime::obs::log_query_text(&stored.definition.query);
    blocking(move || {
        let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &opts)?;
        let commit = snap.commit;
        let answer = sparkles::metric::evaluate(
            &ds.dataset,
            &snap,
            &sparkles::metric::Run {
                name: &name,
                stored: &stored,
                by: &by,
                bindings: &bindings,
                limit: sparkles::metric::MAX_ROWS,
            },
            &opts,
        )?;
        let mut body = answer.json;
        body["dataset"] = ds.name.clone().into();
        let mut r: Response = Json(body).into_response();
        for (header, value) in [
            (SPARKLES_QUERY_VERSION, stored.version.version.to_string()),
            (SPARKLES_QUERY_DIGEST, stored.version.digest.clone()),
        ] {
            if let Ok(v) = HeaderValue::from_str(&value) {
                r.headers_mut().insert(header, v);
            }
        }
        let r = crate::with_commit(r, &ds, commit);
        let r = if resolved.is_none() {
            crate::with_inferences(r, &ds, !opts.default_graph_extra.is_empty(), commit)
        } else {
            r
        };
        Ok(history::history_headers(r, resolved.as_ref(), &uri))
    })
    .await
}
