//! Shared point-in-time snapshot resolution, history headers, 410 body, and Prometheus metrics.

use super::*;
use sparkles::history::{At, HistoryOptions, Resolved};
use sparkles::store::Snapshot;

pub const SPARKLES_AT: &str = "sparkles-at";
pub const SPARKLES_HEAD: &str = "sparkles-head";

fn code_err(status: StatusCode, code: &str, msg: impl Into<String>) -> ApiError {
    ApiError(status, json!({ "error": msg.into(), "code": code }))
}

/// The `at` selector of a read (`None`: the head). Repeated with different values
/// (query string and form body) is an error.
pub fn at_param(params: &Params) -> ApiResult<Option<At>> {
    let vals: Vec<&str> = params
        .0
        .iter()
        .filter(|(k, _)| k == "at")
        .map(|(_, v)| v.as_str())
        .collect();
    let Some(first) = vals.first() else {
        return Ok(None);
    };
    if vals.iter().any(|v| v != first) {
        return Err(code_err(
            StatusCode::BAD_REQUEST,
            "invalid-at",
            "at is given more than once with different values",
        ));
    }
    first
        .parse::<At>()
        .map(Some)
        .map_err(|e| code_err(StatusCode::BAD_REQUEST, "invalid-at", e.to_string()))
}

/// Writes always apply to the head; `at` on one is a mistake worth reporting.
pub fn reject_at(params: &Params) -> ApiResult<()> {
    match params.get("at") {
        Some(a) => Err(code_err(
            StatusCode::BAD_REQUEST,
            "at-on-write",
            format!("writes cannot target a past state (at={a})"),
        )),
        None => Ok(()),
    }
}

/// The snapshot a read uses: the live one, or the state `at` selects.
pub fn snapshot_for(
    ds: &Dataset,
    at: Option<&At>,
    opts: &QueryOptions,
) -> sparkles::Result<(Arc<Snapshot>, Option<Resolved>)> {
    let (snap, resolved, _) = snapshot_for_limited(ds, at, opts, None)?;
    Ok((snap, resolved))
}

/// Like [`snapshot_for`], bounding historical replay memory to `max_memory_bytes` when
/// given and returning the snapshot's retained byte charge (`0` for live or unbounded
/// snapshots).
pub fn snapshot_for_limited(
    ds: &Dataset,
    at: Option<&At>,
    opts: &QueryOptions,
    max_memory_bytes: Option<u64>,
) -> sparkles::Result<(Arc<Snapshot>, Option<Resolved>, u64)> {
    let Some(at) = at else {
        return Ok((ds.store.snapshot(), None, 0));
    };
    let o = HistoryOptions {
        cancel: opts.cancel.clone(),
        // the earlier of the request's own deadline and its timeout from now
        deadline: opts
            .timeout
            .and_then(|t| std::time::Instant::now().checked_add(t))
            .into_iter()
            .chain(opts.deadline)
            .min(),
    };
    let (snap, r, retained) = match max_memory_bytes {
        Some(cap) => match ds.store.snapshot_at_limited_bytes(at, &o, cap) {
            // a commit a branch shares with its upstream is read there under the same cap
            Err(e) if sparkles::branch::inherited_commit(&e).is_some() => match ds.main() {
                Some(main) => {
                    let (snap, r, _, retained) = main
                        .store
                        .snapshot_at_with_branch_limited_bytes(&ds.store, at, &o, cap)?;
                    (snap, r, retained)
                }
                None => return Err(e),
            },
            r => r?,
        },
        None => match ds.store.snapshot_at(at, &o) {
            Err(e) if sparkles::branch::inherited_commit(&e).is_some() => match ds.main() {
                Some(main) => {
                    let (snap, r) = main.store.branch_snapshot_at(&ds.branch_name(), at, &o)?;
                    (snap, r, 0)
                }
                None => return Err(e),
            },
            r => {
                let (snap, r) = r?;
                (snap, r, 0)
            }
        },
    };
    Ok((snap, Some(r), retained))
}

/// Like [`snapshot_for`], for a read under `opts` that shares its timeout and its memory
/// budget with the replay of the state: the snapshot keeps its bytes charged while it is
/// held, and `opts` is left with the time and the memory that remain.
pub fn snapshot_for_read(
    ds: &Dataset,
    at: Option<&At>,
    opts: &mut QueryOptions,
) -> sparkles::Result<(Arc<Snapshot>, Option<Resolved>)> {
    let Some(at) = at else {
        return Ok((ds.store.snapshot(), None));
    };
    let main = ds.main();
    let main = main.as_ref().map(|main| &*main.store);
    let (snap, resolved) = ds.store.snapshot_for_read(main, at, opts)?;
    Ok((snap, Some(resolved)))
}

/// Like [`snapshot_for`] on the memory account and the stop controls of a request. The
/// charge of a past state stays with the snapshot and returns when its last copy drops,
/// and `preparation.used()` says what it took.
pub fn snapshot_for_controlled(
    ds: &Dataset,
    at: Option<&At>,
    preparation: &sparkles::access::Preparation,
) -> sparkles::Result<(Arc<Snapshot>, Option<Resolved>)> {
    let Some(at) = at else {
        return Ok((ds.store.snapshot(), None));
    };
    let main = ds.main();
    let main = main.as_ref().map(|main| &*main.store);
    let (snap, resolved) = ds.store.resolve_controlled(main, at, preparation)?;
    Ok((snap, Some(resolved)))
}

/// `Sparkles-At`, `Sparkles-Head`, and for a past state the Memento headers:
/// `Memento-Datetime` and `Link: <original>; rel="original"` (RFC 7089).
pub fn history_headers(mut resp: Response, r: Option<&Resolved>, uri: &Uri) -> Response {
    let Some(r) = r else { return resp };
    let h = resp.headers_mut();
    if let Ok(v) = header::HeaderValue::from_str(&r.at.to_string()) {
        h.insert(SPARKLES_AT, v);
    }
    h.insert(SPARKLES_HEAD, r.head.into());
    if r.historical {
        let t = std::time::UNIX_EPOCH
            + std::time::Duration::from_millis(r.commit.timestamp_ms.max(0) as u64);
        if let Ok(v) = header::HeaderValue::from_str(&httpdate::fmt_http_date(t)) {
            h.insert("memento-datetime", v);
        }
        let query: Vec<String> = uri
            .query()
            .unwrap_or("")
            .split('&')
            .filter(|kv| !kv.is_empty() && kv.split('=').next() != Some("at"))
            .map(str::to_string)
            .collect();
        let original = if query.is_empty() {
            uri.path().to_string()
        } else {
            format!("{}?{}", uri.path(), query.join("&"))
        };
        if let Ok(v) = header::HeaderValue::from_str(&format!("<{original}>; rel=\"original\"")) {
            h.insert(header::LINK, v);
        }
    }
    resp
}

pub fn ranges(r: &[(u64, u64)]) -> J {
    json!(
        r.iter()
            .map(|(a, b)| json!({ "from": a, "to": b }))
            .collect::<Vec<_>>()
    )
}

/// The 410 body of a commit whose data is gone.
pub fn gone_body(g: &sparkles::history::HistoryGone) -> J {
    let mut j = json!({
        "error": g.message,
        "code": "history-gone",
        "head": g.head,
        "oldestReconstructable": g.reconstructable.first().map(|r| r.0),
        "reconstructable": ranges(&g.reconstructable),
        "metadata": g.metadata,
    });
    if let Some(seq) = g.seq {
        j["commit"] = json!(seq);
    }
    if let Some(at) = &g.at {
        j["at"] = json!(at.to_string());
    }
    if let Some(s) = &g.snapshot {
        j["snapshot"] = json!(s);
    }
    j
}

/// History metrics in the Prometheus text format: retained bytes, named snapshots,
/// cache hits and misses, and materializations with their time.
pub fn metrics(st: &AppState, out: &mut String) {
    use std::fmt::Write;
    let datasets: Vec<Arc<Dataset>> = st.datasets().values().cloned().collect();
    if datasets.is_empty() {
        return;
    }
    // by dataset label: datasets beyond the label cap are summed under one
    let mut all: std::collections::BTreeMap<String, [f64; 7]> = Default::default();
    for ds in datasets {
        let h = ds.dataset.history().status();
        let e = all
            .entry(st.metrics.existing_dataset_label(&ds.name))
            .or_default();
        let v = [
            h.bytes as f64,
            h.snapshots as f64,
            h.cache_entries as f64,
            h.hits as f64,
            h.misses as f64,
            h.materializations as f64,
            h.materialize_seconds,
        ];
        for (x, y) in e.iter_mut().zip(v) {
            *x += y;
        }
    }
    let label = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    };
    let families: [(&str, &str, &str); 7] = [
        (
            "sparkles_history_bytes",
            "gauge",
            "Disk used by retained past generations.",
        ),
        ("sparkles_history_snapshots", "gauge", "Named snapshots."),
        (
            "sparkles_history_cache_entries",
            "gauge",
            "Past states held in memory.",
        ),
        (
            "sparkles_history_cache_hits_total",
            "counter",
            "Past-state reads served from memory.",
        ),
        (
            "sparkles_history_cache_misses_total",
            "counter",
            "Past-state reads that had to be materialized.",
        ),
        (
            "sparkles_history_materialize_seconds_count",
            "counter",
            "Past states materialized by replaying a write-ahead log.",
        ),
        (
            "sparkles_history_materialize_seconds_sum",
            "counter",
            "Time spent materializing past states.",
        ),
    ];
    for (i, (name, kind, help)) in families.into_iter().enumerate() {
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} {kind}");
        for (ds, v) in &all {
            let _ = writeln!(out, "{name}{{dataset=\"{}\"}} {}", label(ds), v[i]);
        }
    }
}
