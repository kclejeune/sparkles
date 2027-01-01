//! Runs of governed metrics over HTTP (item 1328): `/api/v1/datasets/{ds}/stored-queries/{name}/run` of a definition
//! with a metric answers one JSON document with the values, the version of the definition
//! and the commit they were computed on. A dashboard panel gets the same values as the rows
//! of a SELECT result.

use super::{J, with_definition};
use crate::{ApiError, ApiResult, Params, blocking, err, history};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::IntoResponse;
use serde_json::json;
use sparkles::stored::Stored;
use sparkles::stored::metric::{BY, FACTS, VALUE};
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

/// How a run answers.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Form {
    /// the JSON document of the metrics API
    Document,
    /// `application/x-sparkles+json` with a column for each dimension, the value and the
    /// number of facts, and at most `limit` rows
    Table { limit: usize },
}

/// The values of the metrics document `answer` as a SELECT result. The columns are named as
/// in the compiled query, whose reserved names no dimension can have.
fn table(answer: &J) -> J {
    let list = |v: &J| v.as_array().cloned().unwrap_or_default();
    let by = list(&answer["by"]);
    let rows: Vec<J> = list(&answer["rows"])
        .iter()
        .map(|row| {
            let mut cells: Vec<J> = by
                .iter()
                .filter_map(J::as_str)
                .map(|d| row["dimensions"][d].clone())
                .collect();
            cells.push(match &row["value"] {
                J::Null => J::Null,
                value => json!({"type": "literal", "value": value, "datatype": row["datatype"]}),
            });
            cells.push(json!({
                "type": "literal",
                "value": row["facts"].to_string(),
                "datatype": oxrdf::vocab::xsd::INTEGER.as_str(),
            }));
            J::Array(cells)
        })
        .collect();
    let mut vars = by;
    vars.extend([VALUE.into(), FACTS.into()]);
    let truncated = answer["truncated"] == true;
    let mut meta = json!({
        "commit": answer["commit"],
        "sentRows": rows.len(),
        "totalRows": (!truncated).then_some(rows.len()),
        "status": if truncated { "stopped" } else { "complete" },
    });
    meta["metric"] = [
        "metric",
        "version",
        "digest",
        "status",
        "aggregate",
        "unit",
        "restricted",
    ]
    .iter()
    .map(|k| ((*k).to_string(), answer[*k].clone()))
    .collect::<serde_json::Map<_, _>>()
    .into();
    json!({"queryType": "SELECT", "vars": vars, "rows": rows, "meta": meta})
}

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
pub(crate) async fn run(
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    p: Principal,
    uri: Uri,
    headers: HeaderMap,
    params: Params,
    name: String,
    stored: Stored,
    mut given: BTreeMap<String, J>,
    form: Form,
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
    let asked = crate::budgets::Overrides::parse(&params)?;
    asked.apply(&mut opts);
    let max_bytes = asked.result_limit(st.limits.max_result_bytes);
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
                limit: match form {
                    Form::Document => sparkles::metric::MAX_ROWS,
                    Form::Table { limit } => limit,
                },
            },
            &opts,
        )?;
        let mut body = answer.json;
        let media = match form {
            Form::Document => {
                body["dataset"] = ds.name.clone().into();
                "application/json"
            }
            Form::Table { .. } => {
                body = table(&body);
                "application/x-sparkles+json"
            }
        };
        // the answer is held to the result-byte limit of a query's
        let body = serde_json::to_vec(&body)
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if let Some(limit) = max_bytes
            && body.len() as u64 > limit
        {
            return Err(sparkles::Error::BudgetExceeded(sparkles::Budget {
                kind: sparkles::BudgetKind::ResultBytes,
                limit,
                requested: body.len() as u64,
            })
            .into());
        }
        let r = ([(header::CONTENT_TYPE, media)], body).into_response();
        let r = crate::with_commit(with_definition(r, &stored), &ds, commit);
        let r = if resolved.is_none() {
            crate::with_inferences(r, &ds, !opts.default_graph_extra.is_empty(), commit)
        } else {
            r
        };
        Ok(history::history_headers(r, resolved.as_ref(), &uri))
    })
    .await
}
