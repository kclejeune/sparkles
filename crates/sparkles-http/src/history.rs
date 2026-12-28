//! Point-in-time reads (`?at=`) and the named snapshot and history endpoints.

use super::*;
use sparkles::history::{
    At, CatalogHorizon, HistoryOptions, NamedSnapshot, Resolved, Retention, Schedule,
};

pub use sparkles_runtime::http::history_ctx::{
    SPARKLES_AT, SPARKLES_HEAD, at_param, gone_body, history_headers, metrics, ranges, reject_at,
    snapshot_for, snapshot_for_controlled, snapshot_for_limited, snapshot_for_read,
};

fn code_err(status: StatusCode, code: &str, msg: impl Into<String>) -> ApiError {
    ApiError(status, json!({ "error": msg.into(), "code": code }))
}

/// [`snapshot_json`] without the pinned commit's counts, which cover every graph, for a
/// caller whose grants cover only some graphs.
fn snapshot_json_for(s: &NamedSnapshot, restricted: bool) -> J {
    let mut j = snapshot_json(s);
    if restricted && let Some(c) = j.get_mut("commit") {
        super::redact_commit_json(c);
    }
    j
}

fn snapshot_json(s: &NamedSnapshot) -> J {
    let mut json = json!({
        "name": s.name,
        "ref": format!("snapshot:{}", s.name),
        "seq": s.seq,
        "commit": s.commit,
        "created": sparkles::commit::rfc3339_ms(s.created_ms),
        "expires": s.expires_ms.map(sparkles::commit::rfc3339_ms),
        "note": s.note,
        "generation": s.generation,
        "reconstructable": s.reconstructable,
        "warm": s.warm,
    });
    if s.text_bytes != 0 {
        json["textBytes"] = s.text_bytes.into();
    }
    json
}

/// The ranges of expired commits that the change log can reconstruct, null when its index
/// cannot be read.
fn from_log(ds: &Dataset) -> J {
    match ds.dataset.history().reconstructable_from_log() {
        Ok(r) => ranges(&r),
        Err(e) => {
            tracing::warn!(dataset = %ds.name, error = %e, "cannot read the change log's index");
            J::Null
        }
    }
}

fn history_json(name: &str, ds: &Dataset, h: &sparkles::history::HistoryStatus) -> J {
    json!({
        "dataset": name,
        "datasetId": ds.store.owner_dataset_id(),
        "head": h.head,
        "oldestReconstructable": h.oldest_reconstructable(),
        "reconstructable": ranges(&h.reconstructable),
        "reconstructableFromLog": from_log(ds),
        "bytes": h.bytes,
        "generations": h.generations.iter().map(|g| json!({
            "name": g.name,
            "baseSeq": g.base_seq,
            "endSeq": g.end_seq,
            "bytes": g.bytes,
            "current": g.current,
            "heldBy": g.held_by.iter().map(|h| h.to_string()).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "retention": retention_json(h.retention),
        "schedules": ds.dataset.settings().retention().get().schedules.iter().map(schedule_json).collect::<Vec<_>>(),
        "catalog": {
            "keepCommits": h.catalog.keep_commits,
            "keepAge": h.catalog.keep_age_ms.map(|ms| format!("{}s", ms / 1000)),
            "firstRetained": h.first_commit,
        },
        "snapshots": h.snapshots,
        "changeLog": ds.dataset.settings().change_log().status().map(|s| change_log_json(&s)),
        "cache": {
            "entries": h.cache_entries,
            "bytes": h.cache_bytes,
            "hits": h.hits,
            "misses": h.misses,
            "materializations": h.materializations,
        },
    })
}

/// The change log's state and settings.
pub(super) fn change_log_json(s: &sparkles::store::ChangeLogStatus) -> J {
    json!({
        "enabled": s.enabled,
        "first": s.first,
        "last": s.last,
        "segments": s.segments,
        "bytes": s.bytes,
        "pending": s.pending,
        "maxBytes": s.max_bytes,
        "settings": {
            "enabled": s.settings.enabled,
            "keepCommits": s.settings.keep_commits,
            "keepAge": s.settings.keep_age_ms.map(|ms| format!("{}s", ms / 1000)),
            "maxBytes": s.settings.max_bytes,
        },
        "error": s.error,
    })
}

/// The `changeLog` member of a `PUT /api/v1/datasets/{ds}/settings/retention` body: every field it leaves out
/// takes the server's default.
fn change_log_param(v: &J) -> ApiResult<sparkles::store::ChangeLogSettings> {
    let bad = |m: &str| err(StatusCode::BAD_REQUEST, format!("changeLog.{m}"));
    let J::Object(o) = v else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "changeLog must be an object or null",
        ));
    };
    let mut s = sparkles::store::ChangeLogSettings::default();
    for (k, v) in o {
        if v.is_null() {
            continue;
        }
        match k.as_str() {
            "enabled" => {
                s.enabled = Some(
                    v.as_bool()
                        .ok_or_else(|| bad("enabled must be true or false"))?,
                )
            }
            "keepCommits" => {
                s.keep_commits = Some(
                    v.as_u64()
                        .ok_or_else(|| bad("keepCommits must be a number"))?,
                )
            }
            "keepAge" => {
                s.keep_age_ms = Some(parse_age(v).ok_or_else(|| {
                    bad("keepAge must be seconds or a duration like 90s, 30m, 12h, 7d, 2w")
                })?)
            }
            "maxBytes" => {
                s.max_bytes = Some(parse_size(v).ok_or_else(|| {
                    bad("maxBytes must be a number of bytes or a size like 512MiB, 10GiB")
                })?)
            }
            other => return Err(bad(&format!("{other} is not a setting"))),
        }
    }
    Ok(s)
}

fn retention_json(r: Retention) -> J {
    json!({
        "keepCommits": r.keep_commits,
        "keepAge": r.keep_age_ms.map(|ms| format!("{}s", ms / 1000)),
        "maxBytes": r.max_bytes,
    })
}

fn schedule_json(s: &Schedule) -> J {
    json!({
        "prefix": s.prefix,
        "every": format!("{}s", s.every_ms / 1000),
        "keepLast": s.keep_last,
    })
}

/// A size in bytes: a number, or a string with a binary suffix (`512MiB`, `10GiB`,
/// `K`, `M`, `G`, `T`).
pub fn parse_size(v: &J) -> Option<u64> {
    match v {
        J::Number(n) => n.as_u64(),
        J::String(s) => {
            let s = s.trim();
            let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let n: u64 = s[..digits].parse().ok()?;
            let shift = match s[digits..].trim().to_ascii_lowercase().as_str() {
                "" | "b" => 0,
                "k" | "kib" => 10,
                "m" | "mib" => 20,
                "g" | "gib" => 30,
                "t" | "tib" => 40,
                _ => return None,
            };
            n.checked_mul(1 << shift)
        }
        _ => None,
    }
}

/// `"7d"`, `"12h"`, `"30m"`, `"90s"`, `"2w"`, or a number of seconds.
/// History cutoffs and schedule intervals use signed milliseconds.
pub fn parse_age(v: &J) -> Option<u64> {
    match v {
        J::Number(n) => n.as_u64().and_then(|s| s.checked_mul(1000)),
        J::String(s) => {
            sparkles::duration::parse_duration(s).and_then(|d| u64::try_from(d.as_millis()).ok())
        }
        _ => None,
    }
    .filter(|&ms| ms <= i64::MAX as u64)
}

pub(super) async fn list_snapshots(
    State(st): St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    let restricted = p.restricted(&ds.name);
    let snaps: Vec<J> = ds
        .dataset
        .snapshots()
        .list()
        .iter()
        .map(|s| snapshot_json_for(s, restricted))
        .collect();
    Ok(Json(json!({
        "dataset": name,
        "datasetId": ds.store.owner_dataset_id(),
        "head": ds.store.head_commit().seq,
        "snapshots": snaps,
    })))
}

pub(super) async fn rebase_snapshot(
    State(st): St,
    Path((dataset_name, name)): Path<(String, String)>,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &dataset_name)?;
    if ds.dataset.snapshots().get(&name).is_none() {
        return Err(err(StatusCode::NOT_FOUND, "snapshot does not exist"));
    }
    task_start_check(&st, None, &dataset_name)?;
    let task = st.start_task_on(
        st.next_task_id(),
        "rebase",
        &dataset_name,
        sparkles_runtime::state::BranchScope::of(&ds),
        None,
        true,
        move |h| {
            let snapshot = ds.dataset.snapshots().rebase(&name, &h.control())?;
            h.set_detail(snapshot_json(&snapshot));
            Ok(format!(
                "rebased snapshot {name} at commit {}",
                snapshot.seq
            ))
        },
    );
    Ok((
        StatusCode::ACCEPTED,
        [(
            header::LOCATION,
            format!("/api/v1/server/tasks/{}", task.id),
        )],
        Json(task),
    )
        .into_response())
}

pub(super) async fn rebuild_snapshot_text(
    State(st): St,
    Path((dataset_name, name)): Path<(String, String)>,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &dataset_name)?;
    let (cancel, _cancel_on_drop) = super::cancel_on_drop();
    let controls = HistoryOptions {
        cancel: Some(cancel),
        deadline: std::time::Instant::now().checked_add(st.default_timeout),
    };
    blocking(move || {
        let snapshot = ds.dataset.snapshots().rebuild_text(&name, &controls)?;
        Ok(Json(snapshot_json(&snapshot)).into_response())
    })
    .await
}

pub(super) async fn drop_snapshot_text(
    State(st): St,
    Path((dataset_name, name)): Path<(String, String)>,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &dataset_name)?;
    blocking(move || {
        if ds.dataset.snapshots().drop_text(&name)? {
            Ok(StatusCode::NO_CONTENT.into_response())
        } else {
            Err(err(StatusCode::NOT_FOUND, "snapshot does not exist"))
        }
    })
    .await
}

pub(super) async fn create_snapshot(
    State(st): St,
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    match content_type(&headers).as_str() {
        "application/json" => {
            let j: J = serde_json::from_slice(&body)
                .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
            for k in ["name", "at", "note", "expires", "warm", "text"] {
                match j.get(k) {
                    Some(J::String(v)) => params.0.push((k.to_string(), v.clone())),
                    Some(J::Number(n)) => params.0.push((k.to_string(), n.to_string())),
                    Some(J::Bool(b)) => params.0.push((k.to_string(), b.to_string())),
                    _ => {}
                }
            }
        }
        _ => params.extend_form(&body),
    }
    let snap_name = params
        .get("name")
        .ok_or_else(|| err(StatusCode::BAD_REQUEST, "missing 'name'"))?
        .to_string();
    let at = at_param(&params)?.unwrap_or(At::Head);
    let note = params.get("note").map(str::to_string);
    // an RFC 3339 instant, or a duration from now
    let expires = match params.get("expires") {
        None => None,
        Some(e) => Some(
            match format!("time:{e}").parse::<At>() {
                Ok(At::Time(ms)) => Some(ms),
                _ => None,
            }
            .or_else(|| {
                parse_age(&J::String(e.to_string()))
                    .or_else(|| e.parse::<u64>().ok()?.checked_mul(1000))
                    .and_then(|ms| now_ms().checked_add(i64::try_from(ms).ok()?))
            })
            .ok_or_else(|| {
                err(
                    StatusCode::BAD_REQUEST,
                    "expires must be an RFC 3339 time or a duration like 90s, 30m, 12h, 7d, 2w",
                )
            })?,
        ),
    };
    let warm = params.get("warm").is_some_and(truthy);
    let text = params.get("text").is_some_and(truthy);
    let (cancel, _cancel_on_drop) = super::cancel_on_drop();
    let controls = HistoryOptions {
        cancel: Some(cancel),
        deadline: std::time::Instant::now().checked_add(st.default_timeout),
    };
    blocking(move || {
        let options = sparkles::history::SnapshotOptions {
            note,
            expires_ms: expires,
            warm,
        };
        let snapshots = ds.dataset.snapshots();
        let (snap, created) = if text {
            snapshots.create_with_text(&snap_name, &at, &options, &controls)?
        } else {
            snapshots.create(&snap_name, &at, &options)?
        };
        let status = if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        let mut resp = (status, Json(snapshot_json(&snap))).into_response();
        if created
            && let Ok(v) = header::HeaderValue::from_str(&format!(
                "/api/v1/datasets/{}/snapshots/{}",
                ds.name, snap_name
            ))
        {
            resp.headers_mut().insert(header::LOCATION, v);
        }
        Ok(resp)
    })
    .await
}

pub(super) async fn get_snapshot(
    State(st): St,
    Path((name, snap)): Path<(String, String)>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    let s = ds.dataset.snapshots().get(&snap).ok_or_else(|| {
        code_err(
            StatusCode::NOT_FOUND,
            "no-such-snapshot",
            format!("no snapshot '{snap}' in dataset {name}"),
        )
    })?;
    Ok(Json(snapshot_json_for(&s, p.restricted(&ds.name))))
}

pub(super) async fn delete_snapshot(
    State(st): St,
    Path((name, snap)): Path<(String, String)>,
) -> ApiResult {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    blocking(move || {
        if ds.dataset.snapshots().delete(&snap)? {
            Ok(StatusCode::NO_CONTENT.into_response())
        } else {
            Err(code_err(
                StatusCode::NOT_FOUND,
                "no-such-snapshot",
                format!("no snapshot '{snap}' in dataset {}", ds.name),
            ))
        }
    })
    .await
}

pub(super) async fn get_history(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    blocking(move || {
        let h = ds.dataset.history().status();
        Ok(Json(history_json(&name, &ds, &h)))
    })
    .await
}

pub(super) async fn put_history(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let j: J = serde_json::from_slice(&body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
    if !j.is_object() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "history settings must be an object",
        ));
    }
    let keep_commits = match j.get("keepCommits") {
        None | Some(J::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "keepCommits must be a number or null",
            )
        })?),
    };
    let keep_age_ms = match j.get("keepAge") {
        None | Some(J::Null) => None,
        Some(v) => Some(parse_age(v).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "keepAge must be seconds or a duration like 90s, 30m, 12h, 7d, 2w",
            )
        })?),
    };
    let max_bytes = match j.get("maxBytes") {
        None | Some(J::Null) => None,
        Some(v) => Some(parse_size(v).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "maxBytes must be a number of bytes or a size like 512MiB, 10GiB",
            )
        })?),
    };
    let r = Retention {
        keep_commits,
        keep_age_ms,
        max_bytes,
    };
    // `schedules` replaces the pin schedules when present
    let schedules = match j.get("schedules") {
        None => None,
        Some(J::Null) => Some(Vec::new()),
        Some(J::Array(a)) => Some(
            a.iter()
                .map(schedule_param)
                .collect::<ApiResult<Vec<_>>>()?,
        ),
        Some(_) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "schedules must be an array or null",
            ));
        }
    };
    // `catalog` replaces the catalog horizon when present
    let catalog = match j.get("catalog") {
        None => None,
        Some(J::Null) => Some(CatalogHorizon::default()),
        Some(J::Object(o)) => {
            let bad = || {
                err(
                    StatusCode::BAD_REQUEST,
                    "catalog is {\"keepCommits\": number, \"keepAge\": duration}",
                )
            };
            let keep_commits = match o.get("keepCommits") {
                None | Some(J::Null) => None,
                Some(v) => Some(v.as_u64().ok_or_else(bad)?),
            };
            let keep_age_ms = match o.get("keepAge") {
                None | Some(J::Null) => None,
                Some(v) => Some(parse_age(v).ok_or_else(bad)?),
            };
            Some(CatalogHorizon {
                keep_commits,
                keep_age_ms,
            })
        }
        Some(_) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "catalog must be an object or null",
            ));
        }
    };
    // `changeLog` replaces the change log settings when present
    let change_log = match j.get("changeLog") {
        None => None,
        Some(J::Null) => Some(sparkles::store::ChangeLogSettings::default()),
        Some(v) => Some(change_log_param(v)?),
    };
    blocking(move || {
        let settings = ds.dataset.settings();
        if let Some(c) = change_log {
            settings.change_log().set(c)?;
        }
        let h = settings.retention().set(sparkles::handles::HistoryUpdate {
            retention: Some(r),
            schedules,
            catalog,
        })?;
        Ok(Json(history_json(&ds.name, &ds, &h)))
    })
    .await
}

/// The wall clock in milliseconds since the epoch.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A schedule of a `PUT /api/v1/datasets/{ds}/settings/retention` body.
fn schedule_param(s: &J) -> ApiResult<Schedule> {
    let bad = || {
        err(
            StatusCode::BAD_REQUEST,
            r#"a schedule is {"prefix": string, "every": duration, "keepLast": number}"#,
        )
    };
    Ok(Schedule {
        prefix: s
            .get("prefix")
            .and_then(J::as_str)
            .ok_or_else(bad)?
            .to_string(),
        every_ms: s.get("every").and_then(parse_age).ok_or_else(bad)?,
        keep_last: s
            .get("keepLast")
            .and_then(J::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(bad)?,
    })
}

/// `reconstructable` ranges and per-commit flags for the commit listing.
pub(super) fn commit_list_extras(
    ds: &Dataset,
    commits: &[sparkles::commit::CommitInfo],
) -> (J, J, Vec<J>) {
    let h = ds.dataset.history().status();
    let pins = ds.dataset.snapshots().list();
    let inside = |s: u64| h.reconstructable.iter().any(|&(a, b)| a <= s && s <= b);
    let list = commits
        .iter()
        .map(|c| {
            let note = ds.dataset.history().annotation(c.seq);
            let commit = sparkles::commit::AnnotatedCommit {
                commit: c,
                annotation: note.as_ref(),
            };
            let mut j = serde_json::to_value(commit).unwrap_or(J::Null);
            j["reconstructable"] = json!(inside(c.seq));
            let names: Vec<&str> = pins
                .iter()
                .filter(|p| p.seq == c.seq)
                .map(|p| p.name.as_str())
                .collect();
            if !names.is_empty() {
                j["snapshots"] = json!(names);
            }
            j
        })
        .collect();
    (
        json!(h.oldest_reconstructable()),
        ranges(&h.reconstructable),
        list,
    )
}

/// Run [`Store::history_tick`](sparkles::store::Store::history_tick) on every dataset
/// every `every`: pin expiry, scheduled pins, and collection of history that aged out.
pub fn spawn_tick(st: Arc<AppState>, every: std::time::Duration) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            let all: Vec<Arc<Dataset>> = st.datasets_and_branches();
            for ds in all {
                let name = ds.key();
                match tokio::task::spawn_blocking(move || ds.dataset.history().tick()).await {
                    Ok(Ok(r)) => {
                        for n in &r.created {
                            tracing::info!(target: "sparkles::http::history", "dataset {name}: scheduled snapshot {n}");
                        }
                        for n in r.expired.iter().chain(&r.rotated) {
                            tracing::info!(target: "sparkles::http::history", "dataset {name}: removed snapshot {n}");
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(target: "sparkles::http::history", "dataset {name}: history upkeep failed: {e}")
                    }
                    Err(e) => {
                        tracing::warn!(target: "sparkles::http::history", "dataset {name}: history upkeep panicked: {e}")
                    }
                }
            }
        }
    });
}

/// The instant of an `Accept-Datetime` request header (RFC 7089 §2.1.1), in
/// milliseconds. `None` without the header; `400` for a malformed one.
pub(super) fn accept_datetime(headers: &HeaderMap) -> ApiResult<Option<i64>> {
    let Some(v) = headers.get("accept-datetime") else {
        return Ok(None);
    };
    let t = v
        .to_str()
        .ok()
        .and_then(|s| httpdate::parse_http_date(s.trim()).ok())
        .ok_or_else(|| {
            code_err(
                StatusCode::BAD_REQUEST,
                "invalid-accept-datetime",
                "Accept-Datetime must be an HTTP date, like Wed, 30 Sep 2026 14:03:11 GMT",
            )
        })?;
    let ms = t
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    // an HTTP date has whole seconds: the state as of the end of that second
    Ok(Some(ms + 999))
}

/// TimeGate negotiation (RFC 7089 §4.1.2, a 200-style one where the original resource is
/// its own TimeGate): the readable commit that best matches instant `ms`, the last one
/// at or before it, clamped to the oldest readable commit.
pub(super) fn negotiate_datetime(ds: &Dataset, ms: i64) -> sparkles::Result<At> {
    let h = ds.dataset.history().status();
    let wanted = match ds.store.resolve(&At::Time(ms)) {
        Ok(r) => r.commit.seq,
        // before the first commit the catalog has
        Err(sparkles::Error::NotFound(_)) => 0,
        Err(e) => return Err(e),
    };
    let mut readable = h.reconstructable;
    if !readable.iter().any(|&(a, b)| (a..=b).contains(&wanted)) {
        // disjoint from the ranges of the retained states
        readable.extend(ds.dataset.history().reconstructable_from_log()?);
        readable.sort_unstable();
    }
    let seq = readable
        .iter()
        .rev()
        .find_map(|&(a, b)| (a <= wanted).then_some(wanted.min(b)))
        .or_else(|| readable.first().map(|r| r.0))
        .unwrap_or(h.head);
    Ok(At::Commit(seq))
}

/// The headers of a memento chosen by `Accept-Datetime`: `Memento-Datetime`,
/// `Content-Location` (the URI of the memento itself, with `at`), `Vary` and a `Link` to
/// the original resource, which is also the TimeGate.
pub(super) fn memento_headers(mut resp: Response, r: &Resolved, uri: &Uri) -> Response {
    let h = resp.headers_mut();
    let t = std::time::UNIX_EPOCH
        + std::time::Duration::from_millis(r.commit.timestamp_ms.max(0) as u64);
    if let Ok(v) = header::HeaderValue::from_str(&httpdate::fmt_http_date(t)) {
        h.insert("memento-datetime", v);
    }
    if let Ok(v) = header::HeaderValue::from_str(&r.at.to_string()) {
        h.insert(SPARKLES_AT, v);
    }
    h.insert(SPARKLES_HEAD, r.head.into());
    let path = uri.path();
    let query = uri.query().unwrap_or("");
    let sep = if query.is_empty() { "" } else { "&" };
    let memento = format!("{path}?{query}{sep}at=commit:{}", r.commit.seq);
    if let Ok(v) = header::HeaderValue::from_str(&memento) {
        h.insert(header::CONTENT_LOCATION, v);
    }
    let original = if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    };
    if let Ok(v) =
        header::HeaderValue::from_str(&format!("<{original}>; rel=\"original timegate\""))
    {
        h.insert(header::LINK, v);
    }
    h.append(
        header::VARY,
        header::HeaderValue::from_static("accept-datetime"),
    );
    resp
}
