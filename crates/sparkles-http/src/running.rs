//! Query inventory and cancellation (U04). Never retain query text or bindings.
use super::*;
use sparkles_runtime::state::running::Query;
use std::sync::atomic::Ordering;

fn snapshot(q: &Query) -> J {
    let mut j = json!({
        "registration": q.registration,
        "id": q.id, "dataset": q.dataset, "branch": q.branch, "principal": q.principal,
        "startedAt": q.started_at, "elapsedMs": q.started.elapsed().as_millis(),
        "state": if q.cancel.load(Ordering::Relaxed) { "cancelling" } else { "running" },
        "phase": q.telemetry.phase().as_str(),
        "rowsEmitted": q.telemetry.rows_emitted(),
        "memoryBytes": q.telemetry.memory_bytes(),
    });
    if let Some(limit) = q.memory_limit {
        j["memoryLimitBytes"] = limit.into();
    }
    if let Some(timeout) = q.timeout {
        j["timeoutMs"] = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .into();
    }
    j
}

pub(super) async fn list(State(st): St, Extension(p): Extension<Principal>, uri: Uri) -> Json<J> {
    let params = Params::from_query(&uri);
    Json(J::Array(
        st.running
            .visible(&p)
            .iter()
            .filter(|q| params.get("dataset").is_none_or(|name| q.dataset == name))
            .map(|q| snapshot(q))
            .collect(),
    ))
}

pub(super) async fn one(
    State(st): St,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
) -> ApiResult {
    let params = Params::from_query(&uri);
    let mut matches = st.running.visible(&p).into_iter().filter(|q| {
        q.id == id
            && params
                .get("registration")
                .is_none_or(|key| q.registration == key)
            && params
                .get("principal")
                .is_none_or(|owner| q.principal == owner)
    });
    let Some(q) = matches.next() else {
        return Err(err(StatusCode::NOT_FOUND, "no such running query"));
    };
    if matches.next().is_some() {
        return Err(err(
            StatusCode::CONFLICT,
            "several active queries use this id, specify registration",
        ));
    }
    if method == Method::DELETE {
        q.cancel.store(true, Ordering::Relaxed);
        return Ok((StatusCode::ACCEPTED, Json(snapshot(&q))).into_response());
    }
    Ok(Json(snapshot(&q)).into_response())
}
