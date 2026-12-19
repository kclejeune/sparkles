//! C27 §4.2. Stream a read-only join over one caller-bound, retained snapshot.
use super::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sparkles::access::{
    GraphAccess, Preparation, Reservation,
    contract::{ValidTimeSelection, VerdictPolicy, parse_rfc3339_ms},
    preparation::term_heap_bytes,
};
use sparkles::history::At;
use sparkles::sparql::{CursorOptions, select_source_cursor};
use sparkles_runtime::auth::Endpoint;
use sparkles_runtime::settings::{
    self,
    temporal::{Candidate, TEMPORAL, TemporalSettings},
};
use std::collections::BTreeMap;
use std::time::Instant;
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    dataset_id: Uuid,
    branch_id: Uuid,
    at: String,
    profile: u32,
    candidate: Candidate,
    #[serde(default)]
    parameters: BTreeMap<String, J>,
    valid_at: Option<String>,
    valid_between: Option<[String; 2]>,
    // Without a filter the caller sees all four verdicts, including unknown.
    verdict_policy: Option<VerdictPolicy>,
}

fn invalid() -> ApiError {
    err_code(
        StatusCode::BAD_REQUEST,
        "temporal-selector-invalid",
        "invalid recorded or valid-time selector",
    )
}

impl Request {
    fn selectors(&self, max_span: u64) -> ApiResult<(At, ValidTimeSelection)> {
        let at = self.at.parse().map_err(|_| invalid())?;
        let parse = |s: &str| parse_rfc3339_ms(s).ok_or_else(invalid);
        let selection = match (&self.valid_at, &self.valid_between) {
            (Some(s), None) => ValidTimeSelection::At {
                instant_ms: parse(s)?,
            },
            (None, Some([a, b])) => {
                let (start_ms, end_ms) = (parse(a)?, parse(b)?);
                if start_ms.abs_diff(end_ms) > max_span {
                    return Err(invalid());
                }
                ValidTimeSelection::Between { start_ms, end_ms }
            }
            _ => return Err(invalid()),
        };
        selection.validate().map_err(|_| invalid())?;
        Ok((at, selection))
    }
}

fn profile_digest(version: u32) -> ApiResult<String> {
    let profile = sparkles::valid_time::profile(version).ok_or_else(invalid)?;
    Ok(format!(
        "sha256:{}",
        sparkles::replication::hex_encode(&Sha256::digest(profile.vocabulary.as_bytes()))
    ))
}

// The bounded channel retains the grant for each outstanding frame. A stalled
// consumer cannot keep the worker and its pinned snapshot past the deadline.
struct Output {
    tx: mpsc::Sender<(Bytes, Reservation)>,
    deadline: Instant,
    bytes: u64,
}

impl Output {
    fn send(&mut self, frame: J, held: Reservation) -> ApiResult<()> {
        let mut line = frame.to_string();
        line.push('\n');
        self.bytes = self.bytes.checked_sub(line.len() as u64).ok_or_else(|| {
            err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "temporal result byte limit exceeded",
            )
        })?;
        tokio::runtime::Handle::current().block_on(async {
            tokio::time::timeout_at(self.deadline.into(), self.tx.send((line.into(), held)))
                .await
                .map_err(|_| err(StatusCode::REQUEST_TIMEOUT, "temporal response timed out"))?
                .map_err(|_| err(StatusCode::REQUEST_TIMEOUT, "temporal response cancelled"))
        })
    }
}

fn project(
    ds: Arc<Dataset>,
    p: Principal,
    request: Request,
    config: TemporalSettings,
    opts: QueryOptions,
    mut output: Output,
) -> ApiResult<()> {
    let (at, selection) = request.selectors(config.max_span_ms)?;
    let digest = profile_digest(request.profile)?;
    if ds.store.owner_dataset_id() != request.dataset_id
        || ds.store.branch_id() != request.branch_id
    {
        return Err(err(StatusCode::GONE, "recorded identity is unavailable"));
    }
    let denied = || err(StatusCode::NOT_FOUND, "temporal projection unavailable");
    if !config.enabled
        || !config.profile_digests.contains(&digest)
        || !config.candidates.contains(&request.candidate)
    {
        return Err(denied());
    }
    let prep = Preparation::for_request(&opts)?;
    let mut binding_credit = prep.reserve(0)?;
    let mut opts = opts;
    let queries = ds.dataset.queries();
    let stored = queries
        .get_visible(
            &request.candidate.name,
            Some(request.candidate.version),
            p.viewer(&ds.name, None),
        )
        .filter(|s| s.version.digest == request.candidate.digest)
        .ok_or_else(denied)?;
    // Rechecking the full installed definition would expand every default
    // and enum outside admission. Only the query form needs checking here.
    if !stored.definition.kind.is_query()
        || !matches!(
            sparkles::stored::parse(&stored.definition.query)?,
            spargebra::Query::Select { .. }
        )
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "temporal candidate must be a SELECT",
        ));
    }
    let bindings =
        stored
            .definition
            .bind_prepared(&request.parameters, &ds.store, &mut binding_credit)?;
    opts.initial_bindings = bindings.initial;
    opts.list_bindings = bindings.lists;
    opts.allow_service = false;
    opts.forbid_service = true;
    opts.service_cache_mgmt = false;
    let policy = opts
        .graphs
        .get_or_insert_with(|| Arc::new(GraphAccess::all()))
        .clone();
    let main = ds.main();
    let (view, resolved, _) = sparkles::access::prepare_bounded_view(
        &main.as_ref().unwrap_or(&ds).store,
        &ds.store,
        &at,
        policy,
        &prep,
    )?;
    let mut cursor = select_source_cursor(
        view.read_source(),
        &ds.store,
        &stored.definition.query,
        &opts,
        &CursorOptions {
            batch_rows: 64,
            ..Default::default()
        },
    )?;
    let claim = cursor
        .variables()
        .iter()
        .position(|v| v == "claim")
        .ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                "temporal candidate must return ?claim",
            )
        })?;
    let header = prep.reserve(4096 + 16 * request.candidate.name.len() as u64)?;
    output.send(json!({"datasetId":request.dataset_id, "branchId":request.branch_id, "commit":view.commit(),
        "profile":request.profile, "profileDigest":digest, "candidate":request.candidate,
        "candidateDigest":request.candidate.digest, "validTime":selection, "verdictPolicy":request.verdict_policy}),header)?;
    let mut remaining = opts.max_rows_produced.unwrap_or(1_000_000);
    let mut rows = opts.max_rows.unwrap_or(100_000);
    while let Some(batch) = cursor.next_batch()? {
        for i in 0..batch.len() {
            rows = rows.checked_sub(1).ok_or_else(|| {
                err(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "temporal candidate row limit exceeded",
                )
            })?;
            let row = batch.row(i)?;
            let projection = view.project_validity(
                &ds.store,
                &resolved,
                row.values()[claim].as_ref(),
                &config.claim_graphs,
                &selection,
                &mut remaining,
            )?;
            if request
                .verdict_policy
                .is_some_and(|policy| !projection.verdict.matches(policy))
            {
                continue;
            }
            let terms = cursor.variables().iter().zip(row.values());
            let size = terms
                .clone()
                .map(|(k, t)| 128 + k.len() + t.as_ref().map_or(0, term_heap_bytes))
                .sum::<usize>()
                + projection.interval.as_ref().map_or(0, |i| i.as_str().len())
                + projection.revision.as_ref().map_or(0, |r| r.as_str().len());
            let held = prep.reserve(2048 + 16 * size as u64)?;
            let bindings: BTreeMap<_, _> = terms
                .map(|(k, t)| (k, t.as_ref().map(ToString::to_string)))
                .collect();
            output.send(json!({"bindings":bindings,"temporalVerdict":projection.verdict,
                "sourceRevision":projection.revision.as_ref().map(|r|r.as_str()),
                "interval":projection.interval.as_ref().map(|i|i.as_str()),"reason":projection.reason}),held)?;
        }
    }
    Ok(())
}

pub(super) async fn select(
    st: St,
    Path(name): Path<String>,
    Extension(p): Extension<Principal>,
    body: axum::body::Body,
) -> ApiResult {
    let ds = dataset(&st, &name)?;
    let bytes = read_body(body, st.limits.max_query_body_bytes, "--max-query-body-mb").await?;
    let request: Request = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let config =
        settings::try_effective::<TemporalSettings>(&st, &ds, &TEMPORAL).map_err(|_| {
            err(
                StatusCode::SERVICE_UNAVAILABLE,
                "temporal settings unavailable",
            )
        })?;
    let mut opts =
        CallerContext::for_caller(&st, &ds, &p).options(&Params::default(), Endpoint::Query);
    let deadline = opts
        .deadline
        .unwrap_or_else(|| Instant::now() + opts.timeout.unwrap_or(Duration::from_secs(30)));
    opts.deadline = Some(deadline);
    opts.timeout = None;
    let (cancel, guard) = cancel_on_drop();
    opts.cancel = Some(cancel);
    let (tx, mut rx) = mpsc::channel(1);
    let output = Output {
        tx,
        deadline,
        bytes: st.limits.max_result_bytes.unwrap_or(64 << 20),
    };
    let permit = sparkles_runtime::ratelimit::hold();
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        project(ds, p, request, config, opts, output)
    });
    let finish = async move {
        worker
            .await
            .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "temporal worker failed"))?
    };
    let Some(first) = rx.recv().await else {
        finish.await?;
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "missing temporal header",
        ));
    };
    let stream = futures_util::stream::unfold(
        (Some(first), rx, Some(finish), guard),
        |(first, mut rx, mut finish, guard)| async move {
            let frame = match first {
                Some(frame) => Some(frame),
                None => rx.recv().await,
            };
            let bytes = match frame {
                Some((bytes, _held)) => bytes,
                None => {
                    let error = finish.take()?.await.err()?;
                    let (status, body) = error.into_parts();
                    format!("{}\n", json!({"error":body,"status":status.as_u16()})).into()
                }
            };
            Some((
                Ok::<_, std::convert::Infallible>(bytes),
                (None, rx, finish, guard),
            ))
        },
    );
    Ok((
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        axum::body::Body::from_stream(stream),
    )
        .into_response())
}
